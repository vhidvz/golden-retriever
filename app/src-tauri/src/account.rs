//! What the person has paid for, and buying more.
//!
//! The app never grants access. It shows the server's last word (the cloud pass and the
//! credit balance, fetched from the model gateway) and starts purchases at the payment
//! gateway. A purchase completes when the server receives the payment gateway's signed event
//! and fulfils the order; the app only watches for that. Returning from the payment page
//! proves nothing and changes nothing.

use crate::AppState;
use crate::error::CmdError;
use crate::log::{info, warning};
use crate::paths::write_atomically;
use crate::settings::Setup;
use buddy_account::{CLOUD_PASS_PLANS, CreditState, Entitlements, MicroUsd, PlanKey, TimePassState};
use gateway_payments::{AttemptState, PaymentError, PaymentGateway, Purchase, PurchaseAttempt, safe_checkout_url};
use serde::{Deserialize, Serialize};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, State};
use tauri_plugin_opener::OpenerExt;

/// Attempts kept on disk. Closed ones beyond this are forgotten oldest first; open ones never.
const KEEP_ATTEMPTS: usize = 50;
/// Transient failures retried once each, with the same idempotency key, before giving up.
const CREATE_TRIES: usize = 3;

pub struct Account {
    entitlements: Mutex<Entitlements>,
    /// Held across a network call so two polls of one attempt cannot interleave.
    attempts: tokio::sync::Mutex<Vec<PurchaseAttempt>>,
    file: PathBuf,
    /// False when the file could not be read safely: never overwrite it in that case.
    writable: AtomicBool,
}

#[derive(Serialize, Deserialize)]
struct AttemptsFile {
    version: u32,
    attempts: Vec<PurchaseAttempt>,
}

/// Read before the full file: a newer version may hold an attempt state this build cannot
/// parse, and must be kept untouched rather than treated as corruption.
#[derive(Deserialize)]
struct VersionOnly {
    version: u32,
}

#[derive(Serialize)]
pub struct PlanView {
    key: &'static str,
    months: u32,
    price_cents: i64,
    offered: bool,
}

#[derive(Serialize)]
pub struct TopUpView {
    min_cents: i64,
    max_cents: i64,
    offered: bool,
}

#[derive(Serialize)]
pub struct EntitlementsView {
    time_pass: TimePassState,
    pass_seconds_left: Option<i64>,
    credits: CreditState,
    age_secs: Option<f64>,
}

/// An attempt as the interface sees it: no idempotency key, no account id.
#[derive(Serialize)]
pub struct AttemptView {
    id: String,
    purchase: Purchase,
    created_at: i64,
    #[serde(flatten)]
    state: AttemptState,
}

#[derive(Serialize)]
pub struct AccountOverview {
    signed_in: bool,
    account_id: Option<String>,
    payments: Setup,
    plans: Vec<PlanView>,
    top_up: TopUpView,
    entitlements: EntitlementsView,
    attempts: Vec<AttemptView>,
}

impl From<&PurchaseAttempt> for AttemptView {
    fn from(a: &PurchaseAttempt) -> Self {
        AttemptView { id: a.id.clone(), purchase: a.purchase.clone(), created_at: a.created_at, state: a.state.clone() }
    }
}

impl Account {
    pub fn open(file: PathBuf) -> Account {
        let mut writable = true;
        let attempts = match std::fs::read(&file) {
            Ok(bytes) => match serde_json::from_slice::<VersionOnly>(&bytes) {
                Ok(v) if v.version > 1 => {
                    warning!("purchase record version {} is newer than this build; keeping it untouched", v.version);
                    writable = false;
                    Vec::new()
                }
                _ => match serde_json::from_slice::<AttemptsFile>(&bytes) {
                    Ok(f) => f.attempts,
                    Err(e) => {
                        // Keep the unreadable file for support instead of overwriting it. If it
                        // cannot be moved aside, refuse to write anything over it.
                        warning!("purchase record unreadable ({e}); keeping it aside");
                        if let Err(rename_error) = std::fs::rename(&file, file.with_extension("unreadable.json")) {
                            warning!("could not set the unreadable purchase record aside ({rename_error}); it will not be overwritten");
                            writable = false;
                        }
                        Vec::new()
                    }
                },
            },
            Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                // A locked or unreadable file is not an empty one. Starting with no attempts and
                // saving would erase the open purchase (and its idempotency key).
                warning!("could not read the purchase record ({e}); it will not be overwritten");
                writable = false;
                Vec::new()
            }
        };
        Account {
            entitlements: Mutex::new(Entitlements::unknown()),
            attempts: tokio::sync::Mutex::new(attempts),
            file,
            writable: AtomicBool::new(writable),
        }
    }

    pub fn entitlements(&self) -> Entitlements {
        *self.entitlements.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn save(&self, attempts: &mut Vec<PurchaseAttempt>) -> Result<(), String> {
        if !self.writable.load(Ordering::Relaxed) {
            return Err("the purchase record could not be read safely and is kept untouched".into());
        }
        // Oldest first, so the first closed ones are the oldest closed ones.
        let mut excess = attempts.len().saturating_sub(KEEP_ATTEMPTS);
        attempts.retain(|a| {
            if excess > 0 && !a.is_open() {
                excess -= 1;
                false
            } else {
                true
            }
        });
        let file = AttemptsFile { version: 1, attempts: attempts.clone() };
        match serde_json::to_vec_pretty(&file) {
            Ok(bytes) => write_atomically(&self.file, &bytes).map_err(|e| format!("could not save the purchase record: {e:#}"))?,
            Err(e) => return Err(format!("could not encode the purchase record: {e}")),
        }
        Ok(())
    }

    /// Asks the model gateway for the pass and the balance. A part that fails becomes
    /// "unknown", never "none": the interface must not say a paid pass is missing because
    /// the network blinked.
    pub async fn refresh_entitlements(&self, state: &AppState) {
        let connections = state.connections();
        let Some(gateway) = connections.model_gateway.clone() else {
            *self.entitlements.lock().unwrap_or_else(|p| p.into_inner()) = Entitlements::unknown();
            return;
        };
        let (pass, credits) = tokio::join!(gateway.time_pass(), gateway.credits());
        let received_at = state.mono();
        let mut server_time = crate::life::now() as i64;
        let time_pass = match pass {
            Ok(p) => {
                server_time = p.server_time;
                match (p.active, p.expires_at) {
                    (true, Some(expires_at)) => TimePassState::Active { expires_at },
                    (false, expired_at) => TimePassState::Inactive { expired_at },
                    (true, None) => {
                        warning!("time pass reported active without an end");
                        TimePassState::Unknown
                    }
                }
            }
            Err(e) => {
                info!("time pass unknown: {:?} {}", e.kind, e.detail);
                TimePassState::Unknown
            }
        };
        let credits = match credits {
            Ok(c) => match MicroUsd::from_usd(c.total_credits - c.total_usage) {
                Some(remaining) => CreditState::Balance { remaining },
                None => {
                    warning!("credit balance out of range");
                    CreditState::Unknown
                }
            },
            Err(e) => {
                info!("credit balance unknown: {:?} {}", e.kind, e.detail);
                CreditState::Unknown
            }
        };
        *self.entitlements.lock().unwrap_or_else(|p| p.into_inner()) = Entitlements { time_pass, credits, server_time, received_at };
    }

    async fn overview(&self, state: &AppState) -> AccountOverview {
        let connections = state.connections();
        let gateway = connections.payment_gateway.as_deref();
        let offered = |p: &Purchase| gateway.is_some_and(|g| g.offers(p));
        let plans = CLOUD_PASS_PLANS
            .iter()
            .map(|p| PlanView {
                key: p.key.as_str(),
                months: p.months,
                price_cents: p.price.0,
                offered: offered(&Purchase::TimePass { plan: p.key.as_str().to_owned() }),
            })
            .collect();
        let limits = connections.top_up;
        let top_up =
            TopUpView { min_cents: limits.min.0, max_cents: limits.max.0, offered: offered(&Purchase::TopUp { amount_cents: limits.min.0 }) };
        let e = self.entitlements();
        let now = state.mono();
        let fetched = e.server_time != 0;
        let entitlements = EntitlementsView {
            time_pass: e.time_pass,
            pass_seconds_left: e.pass_seconds_left(now),
            credits: e.credits,
            age_secs: fetched.then(|| e.age_secs(now)),
        };
        let account_id = state.session.as_ref().map(|s| s.account_id.clone());
        let attempts = self.attempts.lock().await;
        let mut attempts: Vec<AttemptView> = attempts.iter().filter(|a| Some(&a.account_id) == account_id.as_ref()).map(AttemptView::from).collect();
        attempts.sort_by_key(|a| std::cmp::Reverse(a.created_at));
        AccountOverview {
            signed_in: state.session.is_some(),
            account_id,
            payments: connections.payments.clone(),
            plans,
            top_up,
            entitlements,
            attempts,
        }
    }
}

#[tauri::command]
pub async fn account_overview(state: State<'_, Arc<AppState>>) -> Result<AccountOverview, CmdError> {
    if state.session.is_some() && state.account.entitlements().server_time == 0 {
        state.account.refresh_entitlements(&state).await;
    }
    Ok(state.account.overview(&state).await)
}

#[tauri::command]
pub async fn account_refresh(state: State<'_, Arc<AppState>>) -> Result<AccountOverview, CmdError> {
    state.reload_connections();
    state.account.refresh_entitlements(&state).await;
    Ok(state.account.overview(&state).await)
}

#[tauri::command]
pub async fn purchase_plan(app: AppHandle, state: State<'_, Arc<AppState>>, plan: String) -> Result<AttemptView, CmdError> {
    let key = PlanKey::parse(&plan).ok_or(CmdError::new("internal"))?;
    start(&app, &state, Purchase::TimePass { plan: key.as_str().to_owned() }).await
}

#[tauri::command]
pub async fn purchase_top_up(app: AppHandle, state: State<'_, Arc<AppState>>, amount: String) -> Result<AttemptView, CmdError> {
    ready(&state)?;
    let cents = state.connections().top_up.read(&amount)?;
    start(&app, &state, Purchase::TopUp { amount_cents: cents.0 }).await
}

/// Checks an attempt with the payment gateway and records what it says.
#[tauri::command]
pub async fn purchase_poll(app: AppHandle, state: State<'_, Arc<AppState>>, attempt_id: String) -> Result<AttemptView, CmdError> {
    advance(&app, &state, &attempt_id, false).await
}

/// Opens the payment page of an open attempt again (creating it first if that never finished).
#[tauri::command]
pub async fn purchase_resume(app: AppHandle, state: State<'_, Arc<AppState>>, attempt_id: String) -> Result<AttemptView, CmdError> {
    advance(&app, &state, &attempt_id, true).await
}

fn ready(state: &AppState) -> Result<(String, Arc<PaymentGateway>), CmdError> {
    let session = state.session.as_ref().ok_or(CmdError::new("not_signed_in"))?;
    let gateway = state.connections().payment_gateway.clone().ok_or(CmdError::new("payments_not_configured"))?;
    Ok((session.account_id.clone(), gateway))
}

async fn start(app: &AppHandle, state: &AppState, purchase: Purchase) -> Result<AttemptView, CmdError> {
    let (account_id, gateway) = ready(state)?;
    if !gateway.offers(&purchase) {
        return Err(CmdError::new("not_offered"));
    }
    let mut attempt = PurchaseAttempt::new(purchase, account_id, crate::life::now() as i64);
    let mut attempts = state.account.attempts.lock().await;
    // Recorded before anything is sent: if the app dies mid-request, the same key is reused.
    // If it cannot be recorded, nothing is sent: an in-memory key the app cannot recover is
    // not a durable idempotency key.
    attempts.push(attempt.clone());
    if let Err(e) = state.account.save(&mut attempts) {
        warning!("{e}");
        attempts.retain(|a| a.id != attempt.id);
        return Err(CmdError::new("purchase_not_saved"));
    }
    let result = create(&gateway, &mut attempt).await;
    if let Some(stored) = attempts.iter_mut().find(|a| a.id == attempt.id) {
        *stored = attempt.clone();
    }
    if let Err(e) = state.account.save(&mut attempts) {
        warning!("{e}");
    }
    drop(attempts);
    result?;
    open_checkout(app, &attempt);
    Ok((&attempt).into())
}

async fn advance(app: &AppHandle, state: &AppState, attempt_id: &str, reopen: bool) -> Result<AttemptView, CmdError> {
    let (account_id, gateway) = ready(state)?;
    let mut attempts = state.account.attempts.lock().await;
    let stored = attempts.iter_mut().find(|a| a.id == attempt_id && a.account_id == account_id).ok_or(CmdError::new("unknown_attempt"))?;
    let result = match stored.state.clone() {
        AttemptState::Creating => create(&gateway, stored).await,
        AttemptState::AwaitingPayment { session_id, .. } => match gateway.retrieve_checkout_session(&session_id).await {
            Ok(session) => stored.observe(&session).map_err(|e| failure(&e)),
            Err(e) => Err(failure(&e)),
        },
        AttemptState::Confirmed { .. } | AttemptState::Expired { .. } | AttemptState::Refused { .. } => Ok(()),
    };
    let attempt = stored.clone();
    if let Err(e) = state.account.save(&mut attempts) {
        warning!("{e}");
    }
    drop(attempts);
    result?;
    match &attempt.state {
        AttemptState::AwaitingPayment { .. } if reopen => open_checkout(app, &attempt),
        // Paid: the server fulfils on its signed event; fetch what it now says.
        AttemptState::Confirmed { .. } => state.account.refresh_entitlements(state).await,
        _ => {}
    }
    Ok((&attempt).into())
}

/// Creates the checkout for an attempt in `Creating`, retrying transient failures with the
/// attempt's own idempotency key. A failure retrying cannot fix closes the attempt.
async fn create(gateway: &PaymentGateway, attempt: &mut PurchaseAttempt) -> Result<(), CmdError> {
    let mut last = None;
    for _ in 0..CREATE_TRIES {
        match gateway.create_checkout_session(attempt).await {
            Ok(session) => return attempt.created(&session).map_err(|e| failure(&e)),
            Err(e) if e.is_transient() => {
                info!("checkout creation will be retried: {:?} {}", e.kind, e.detail);
                last = Some(e);
            }
            Err(e) => {
                let code = failure(&e);
                attempt.refuse(code.code);
                return Err(code);
            }
        }
    }
    // Still `Creating`: the person can retry later and get the same checkout.
    Err(last.as_ref().map_or(CmdError::new("unavailable"), failure))
}

fn failure(e: &PaymentError) -> CmdError {
    warning!("payment gateway: {:?} {}", e.kind, e.detail);
    CmdError::from(e)
}

fn open_checkout(app: &AppHandle, attempt: &PurchaseAttempt) {
    let AttemptState::AwaitingPayment { checkout_url, .. } = &attempt.state else { return };
    match safe_checkout_url(checkout_url) {
        Ok(url) => {
            if let Err(e) = app.opener().open_url(url.as_str(), None::<&str>) {
                warning!("could not open the payment page: {e}");
            }
        }
        Err(e) => warning!("refused to open a payment page: {}", e.detail),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_attempt_view_hides_the_key_and_the_account() {
        let attempt = PurchaseAttempt::new(Purchase::TopUp { amount_cents: 500 }, "acct_1", 10);
        let view = serde_json::to_value(AttemptView::from(&attempt)).unwrap();
        assert_eq!(view["state"], "creating");
        assert_eq!(view["purchase"]["kind"], "top_up");
        assert!(view.get("idempotency_key").is_none() && view.get("account_id").is_none());
    }

    #[test]
    fn an_unreadable_record_is_kept_aside_not_overwritten() {
        let dir = std::env::temp_dir().join(format!("gr-account-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("purchases.json");
        std::fs::write(&file, "{ broken").unwrap();
        let account = Account::open(file.clone());
        assert!(!file.exists());
        assert!(dir.join("purchases.unreadable.json").exists());
        let mut attempts = vec![PurchaseAttempt::new(Purchase::TopUp { amount_cents: 500 }, "a", 1)];
        account.save(&mut attempts).unwrap();
        let again = Account::open(file);
        assert_eq!(again.attempts.try_lock().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_newer_record_is_kept_and_not_overwritten() {
        let dir = std::env::temp_dir().join(format!("gr-account-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("purchases.json");
        let original = r#"{"version":2,"attempts":[]}"#;
        std::fs::write(&file, original).unwrap();
        let account = Account::open(file.clone());
        assert!(!account.writable.load(std::sync::atomic::Ordering::Relaxed));
        let mut attempts = vec![PurchaseAttempt::new(Purchase::TopUp { amount_cents: 500 }, "a", 1)];
        assert!(account.save(&mut attempts).is_err(), "a newer file is never written over");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), original, "the newer file is untouched");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_locked_or_unreadable_file_is_not_overwritten() {
        let dir = std::env::temp_dir().join(format!("gr-account-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("purchases.json");
        std::fs::create_dir_all(&file).unwrap();
        let account = Account::open(file.clone());
        assert!(!account.writable.load(std::sync::atomic::Ordering::Relaxed));
        let mut attempts = vec![PurchaseAttempt::new(Purchase::TopUp { amount_cents: 500 }, "a", 1)];
        assert!(account.save(&mut attempts).is_err(), "a locked file is never written over");
        assert!(file.is_dir(), "the unreadable path is left where it was");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn open_attempts_are_never_pruned() {
        let dir = std::env::temp_dir().join(format!("gr-account-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let account = Account::open(dir.join("purchases.json"));
        let mut attempts: Vec<PurchaseAttempt> = (0..80)
            .map(|i| {
                let mut a = PurchaseAttempt::new(Purchase::TopUp { amount_cents: 500 }, "a", i);
                if i % 2 == 0 {
                    a.refuse("test");
                }
                a
            })
            .collect();
        account.save(&mut attempts).unwrap();
        assert_eq!(attempts.iter().filter(|a| a.is_open()).count(), 40, "every open attempt survives");
        assert!(attempts.len() < 80);
        let _ = std::fs::remove_dir_all(dir);
    }
}
