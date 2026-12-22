//! Pocket money (D-068): a local, courtesy spending ceiling for paid model requests.
//!
//! The person sets a weekly or monthly limit in the server's currency, kept on this computer
//! with the rest of his state. Before a metered request would cross it, the shell refuses it
//! with `spending_ceiling` so the panel can say so in one plain sentence, show the estimate
//! in the reader's digits, offer the free local route first, and let the person raise the
//! ceiling in one tap. It is not access control: the server still owns the balance, the pass
//! and the real bill, and the local route never consults this module.
//!
//! The estimate uses the model list's prices (USD per million tokens) and the request's text:
//! a rough prompt-token count plus one maximum-length answer. It is labelled "about"; the
//! settled usage records remain the record of what was actually spent.

use crate::AppState;
use crate::error::CmdError;
use crate::log::warning;
use buddy_ai::Route;
use chrono::{Datelike, Days, Local, NaiveDate, TimeZone};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tauri::State;

/// The largest ceiling accepted, in cents ($10,000). A typo above it is refused.
const MAX_CEILING_CENTS: i64 = 1_000_000;
/// The same cap in micro-dollars, used to keep a one-tap raise inside what the setter accepts.
const MAX_CEILING_MICRO: i64 = MAX_CEILING_CENTS * 10_000;
/// One answer's estimated tokens: the chat's per-round maximum (1024).
const ESTIMATE_COMPLETION_TOKENS: f64 = 1024.0;
/// Fixed prompt overhead, in tokens, for message framing and tool instructions.
const ESTIMATE_PROMPT_OVERHEAD: f64 = 96.0;
/// Conservative characters per token for mixed English/Persian text.
const ESTIMATE_CHARS_PER_TOKEN: f64 = 3.0;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SpendingPeriod {
    #[default]
    Weekly,
    Monthly,
}

impl SpendingPeriod {
    pub fn parse(value: &str) -> Option<SpendingPeriod> {
        match value {
            "weekly" => Some(SpendingPeriod::Weekly),
            "monthly" => Some(SpendingPeriod::Monthly),
            _ => None,
        }
    }
}

/// The stored ceiling: `limit_micro: None` means no ceiling (the default).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SpendingCeiling {
    pub period: SpendingPeriod,
    pub limit_micro: Option<i64>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct SpendingStateView {
    pub period: SpendingPeriod,
    pub limit_micro: Option<i64>,
    pub spent_micro: i64,
    /// False when the usage store is unavailable: spend is unknown, never shown as $0.
    pub spend_known: bool,
    pub unknown_count: u32,
    pub window_start: i64,
    pub resets_at: i64,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct SpendingQuoteView {
    pub allowed: bool,
    /// True only for a metered model: local and time-pass requests never consult the ceiling.
    pub metered: bool,
    /// The estimate shown before sending, in micro-dollars; `None` when the model list has no
    /// price for the model.
    pub cost_micro: Option<i64>,
    pub spent_micro: i64,
    pub limit_micro: Option<i64>,
    pub period: SpendingPeriod,
    pub resets_at: i64,
    /// The smallest whole-currency ceiling above what this request needs, for the one-tap
    /// raise shown when the request is blocked; `None` when that target would exceed the cap.
    pub raise_to_micro: Option<i64>,
    pub unknown_count: u32,
    /// False when the usage store is unavailable: the check fails open with spend unknown.
    pub spend_known: bool,
}

/// The first valid local instant on `date` at midnight. A rare zone where midnight is skipped
/// by a daylight-saving change uses the first minute that exists; an ambiguous midnight uses
/// the earlier one. Never a made-up UTC midnight.
fn local_midnight(date: NaiveDate) -> i64 {
    let naive = date.and_hms_opt(0, 0, 0).expect("midnight is a valid time");
    match Local.from_local_datetime(&naive) {
        chrono::LocalResult::Single(at) => at.timestamp(),
        chrono::LocalResult::Ambiguous(first, _) => first.timestamp(),
        chrono::LocalResult::None => {
            for minutes in 1..=180 {
                let Some(next) = naive.checked_add_signed(chrono::Duration::minutes(minutes)) else { break };
                match Local.from_local_datetime(&next) {
                    chrono::LocalResult::Single(at) => return at.timestamp(),
                    chrono::LocalResult::Ambiguous(first, _) => return first.timestamp(),
                    chrono::LocalResult::None => {}
                }
            }
            naive.and_utc().timestamp()
        }
    }
}

/// The local calendar window `[start, end)` holding `now`: Monday 00:00 for a week, the first
/// of the month 00:00 for a month.
pub fn window(period: SpendingPeriod, now: i64) -> (i64, i64) {
    let local = Local
        .timestamp_opt(now, 0)
        .single()
        .unwrap_or_else(|| Local.timestamp_opt(now, 0).earliest().unwrap_or_else(|| Local.timestamp_opt(0, 0).single().expect("epoch")));
    let date = local.date_naive();
    let (start_date, end_date) = match period {
        SpendingPeriod::Weekly => {
            let since_monday = date.weekday().num_days_from_monday();
            let monday = date.checked_sub_days(Days::new(u64::from(since_monday))).unwrap_or(date);
            let next_monday = monday.checked_add_days(Days::new(7)).unwrap_or(monday);
            (monday, next_monday)
        }
        SpendingPeriod::Monthly => {
            let first = NaiveDate::from_ymd_opt(date.year(), date.month(), 1).unwrap_or(date);
            let next = if date.month() == 12 {
                NaiveDate::from_ymd_opt(date.year() + 1, 1, 1).unwrap_or(first)
            } else {
                NaiveDate::from_ymd_opt(date.year(), date.month() + 1, 1).unwrap_or(first)
            };
            (first, next)
        }
    };
    (local_midnight(start_date), local_midnight(end_date))
}

/// About what one request could cost, in integer micro-dollars, from the model list's prices
/// (USD per million tokens, so one token's micro-dollar price is the same number). The prompt
/// is estimated from its characters and one maximum-length answer is added; this is an
/// estimate for the courtesy ceiling, never the bill.
pub fn estimate_micro(prompt_chars: usize, prompt_per_million: f64, completion_per_million: f64) -> Option<i64> {
    if !prompt_per_million.is_finite() || !completion_per_million.is_finite() || prompt_per_million < 0.0 || completion_per_million < 0.0 {
        return None;
    }
    let prompt_tokens = (prompt_chars as f64 / ESTIMATE_CHARS_PER_TOKEN).ceil() + ESTIMATE_PROMPT_OVERHEAD;
    let micro = prompt_tokens * prompt_per_million + ESTIMATE_COMPLETION_TOKENS * completion_per_million;
    if !micro.is_finite() || micro < 0.0 {
        return None;
    }
    Some((micro.ceil() as i64).min(i64::MAX / 2))
}

/// The next whole currency unit (1,000,000 micro) strictly above `needed_micro`, never below
/// the current limit + one unit when the limit was already past the needed amount.
fn raise_target(needed_micro: i64, limit_micro: i64) -> i64 {
    let whole = 1_000_000_i64;
    let rounded = needed_micro.max(0).saturating_add(whole - 1) / whole * whole;
    let above = if rounded <= limit_micro { limit_micro.saturating_add(whole) } else { rounded };
    above.max(whole)
}

/// The window's metered spend, or `None` when the usage store is unavailable. A missing or
/// failing store is reported as unknown, never as a known zero.
fn usage_spend(state: &AppState, from: i64, until: i64) -> Option<(i64, u32)> {
    let usage = state.usage.as_ref()?;
    match usage.spent_between(from, until) {
        Ok(spend) => Some((spend.spent_micro, spend.unknown)),
        Err(error) => {
            warning!("could not read spending for the ceiling: {error}");
            None
        }
    }
}

fn price_for(state: &AppState, model: &str) -> Option<(f64, f64)> {
    crate::models::cached_remote_models(state)
        .into_iter()
        .find(|entry| entry.id == model && entry.route() == Some(Route::Metered))
        .and_then(|entry| Some((entry.prompt_per_million?, entry.completion_per_million?)))
}

fn quote_for(ceiling: &SpendingCeiling, now: i64, spend: Option<(i64, u32)>, cost_micro: Option<i64>) -> SpendingQuoteView {
    let (_, resets_at) = window(ceiling.period, now);
    let Some((spent_micro, unknown_count)) = spend else {
        // The usage store is unavailable: the courtesy ceiling cannot know the period's
        // total, so it fails open and the Account page shows spending as unknown.
        return SpendingQuoteView {
            allowed: true,
            metered: true,
            cost_micro,
            spent_micro: 0,
            limit_micro: ceiling.limit_micro,
            period: ceiling.period,
            resets_at,
            raise_to_micro: None,
            unknown_count: 0,
            spend_known: false,
        };
    };
    let Some(limit) = ceiling.limit_micro else {
        return SpendingQuoteView {
            allowed: true,
            metered: true,
            cost_micro,
            spent_micro,
            limit_micro: None,
            period: ceiling.period,
            resets_at,
            raise_to_micro: None,
            unknown_count,
            spend_known: true,
        };
    };
    let crossing = match cost_micro {
        Some(cost) => spent_micro.saturating_add(cost) > limit,
        // Without a price, only an already-reached ceiling is known to block; a request
        // below it is allowed and the next recorded cost brings the total up to date.
        None => spent_micro >= limit,
    };
    let raise_to_micro =
        crossing.then(|| raise_target(spent_micro.saturating_add(cost_micro.unwrap_or(0)), limit)).filter(|target| *target <= MAX_CEILING_MICRO);
    SpendingQuoteView {
        allowed: !crossing,
        metered: true,
        cost_micro,
        spent_micro,
        limit_micro: Some(limit),
        period: ceiling.period,
        resets_at,
        raise_to_micro,
        unknown_count,
        spend_known: true,
    }
}

/// Whether a request on `route`/`model` may start under the person's local ceiling. A local
/// or time-pass request always may; an unknown route or model is left to `plan_for` to refuse.
pub(crate) fn quote(state: &AppState, route: &str, model: &str, prompt: &str) -> Result<SpendingQuoteView, CmdError> {
    let (plan, _) = crate::models::plan_for(state, route, model)?;
    let ceiling = state.life.spending_ceiling();
    let now = state.now_unix();
    let (start, end) = window(ceiling.period, now);
    // Include a record begun in this second; the window's own end excludes the next period.
    let until = end.min(now.saturating_add(1));
    let spend = usage_spend(state, start, until);
    if plan != Route::Metered {
        return Ok(SpendingQuoteView {
            allowed: true,
            metered: false,
            cost_micro: Some(0),
            spent_micro: spend.map_or(0, |(spent, _)| spent),
            limit_micro: ceiling.limit_micro,
            period: ceiling.period,
            resets_at: end,
            raise_to_micro: None,
            unknown_count: spend.map_or(0, |(_, unknown)| unknown),
            spend_known: spend.is_some(),
        });
    }
    let cost_micro =
        price_for(state, model).and_then(|(prompt_price, completion_price)| estimate_micro(prompt.chars().count(), prompt_price, completion_price));
    Ok(quote_for(&ceiling, now, spend, cost_micro))
}

/// Refuses a request that would cross the ceiling with the stable code the panel words. The
/// check is the same one `spending_quote` reports, so the panel's explanation and the shell's
/// refusal cannot disagree.
pub(crate) fn enforce(state: &AppState, route: &str, model: &str, prompt: &str) -> Result<(), CmdError> {
    let quoted = quote(state, route, model, prompt)?;
    if quoted.allowed { Ok(()) } else { Err(CmdError::new("spending_ceiling")) }
}

/// The per-round check inside a metered chat turn (D-017 records one row per round): the
/// prompt is already resolved to the model and measured in characters, so a tool round's
/// larger conversation is checked before that round is sent.
pub(crate) fn enforce_metered_chars(state: &AppState, model: &str, prompt_chars: usize) -> Result<(), CmdError> {
    let ceiling = state.life.spending_ceiling();
    let Some(_) = ceiling.limit_micro else { return Ok(()) };
    let now = state.now_unix();
    let (start, end) = window(ceiling.period, now);
    let spend = usage_spend(state, start, end.min(now.saturating_add(1)));
    let cost_micro =
        price_for(state, model).and_then(|(prompt_price, completion_price)| estimate_micro(prompt_chars, prompt_price, completion_price));
    if quote_for(&ceiling, now, spend, cost_micro).allowed { Ok(()) } else { Err(CmdError::new("spending_ceiling")) }
}

fn state_view(state: &AppState) -> Result<SpendingStateView, CmdError> {
    let ceiling = state.life.spending_ceiling();
    let now = state.now_unix();
    let (start, end) = window(ceiling.period, now);
    let spend = usage_spend(state, start, end.min(now.saturating_add(1)));
    Ok(SpendingStateView {
        period: ceiling.period,
        limit_micro: ceiling.limit_micro,
        spent_micro: spend.map_or(0, |(spent, _)| spent),
        spend_known: spend.is_some(),
        unknown_count: spend.map_or(0, |(_, unknown)| unknown),
        window_start: start,
        resets_at: end,
    })
}

fn set_ceiling_in(state: &AppState, amount: Option<String>, period: &str) -> Result<SpendingStateView, CmdError> {
    let period = SpendingPeriod::parse(period).ok_or_else(|| CmdError::new("invalid_request"))?;
    let limit_micro = match amount.as_deref().map(str::trim).filter(|text| !text.is_empty()) {
        Some(text) => {
            let cents = buddy_account::parse_amount(text).map_err(CmdError::from)?;
            if cents.0 > MAX_CEILING_CENTS {
                return Err(CmdError::new("amount_above_maximum"));
            }
            Some(cents.to_micro_usd().0)
        }
        None => None,
    };
    state.life.set_spending_ceiling(&SpendingCeiling { period, limit_micro }).map_err(|error| {
        warning!("could not save the spending ceiling: {error:#}");
        CmdError::new("internal")
    })?;
    state_view(state)
}

fn quote_in(state: &AppState, route: &str, model: &str, prompt: &str) -> Result<SpendingQuoteView, CmdError> {
    quote(state, route, model, prompt)
}

#[tauri::command]
pub fn spending_state(state: State<'_, Arc<AppState>>) -> Result<SpendingStateView, CmdError> {
    state_view(&state)
}

/// Sets the weekly/monthly ceiling from the person's dollar text (`None` turns it off). The
/// same amount parser as a top-up accepts Persian and Arabic-Indic digits and `٫`.
#[tauri::command]
pub fn spending_set_ceiling(state: State<'_, Arc<AppState>>, amount: Option<String>, period: String) -> Result<SpendingStateView, CmdError> {
    set_ceiling_in(&state, amount, &period)
}

/// The estimate for one request before it is sent: whether the local ceiling allows it, what
/// it may cost, what this period has spent, and the one-tap raise amount when it is blocked.
#[tauri::command]
pub fn spending_quote(state: State<'_, Arc<AppState>>, route: String, model: String, prompt: String) -> Result<SpendingQuoteView, CmdError> {
    quote_in(&state, &route, &model, &prompt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Ai;
    use crate::paths::Paths;
    use crate::ports::{FakeClock, SystemClock};
    use buddy_usage::{NewRecord, Observed, RequestState, UsageRoute};
    use chrono::{Timelike, Weekday};
    use std::path::PathBuf;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> TempDir {
            let path = std::env::temp_dir().join(format!("gr-spending-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }
        fn paths(&self) -> Paths {
            let data_dir = self.0.join("data");
            let config_dir = self.0.join("config");
            std::fs::create_dir_all(&data_dir).unwrap();
            std::fs::create_dir_all(&config_dir).unwrap();
            let settings = config_dir.join("test-gateways.json");
            Paths::with_settings_file(data_dir, config_dir, settings)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn state_at(now: i64) -> (TempDir, Arc<AppState>) {
        let dir = TempDir::new();
        let state =
            Arc::new(AppState::with_ai(dir.paths(), None, Ai::with_local_url("http://127.0.0.1:9"), Arc::new(FakeClock::new(now, 0.0))).unwrap());
        (dir, state)
    }

    #[test]
    fn the_window_is_local_monday_or_the_first_and_ends_at_the_next() {
        let noon = Local.with_ymd_and_hms(2026, 3, 18, 12, 0, 0).single().expect("a local noon").timestamp();
        let (start, end) = window(SpendingPeriod::Weekly, noon);
        let start_local = Local.timestamp_opt(start, 0).single().unwrap();
        let end_local = Local.timestamp_opt(end, 0).single().unwrap();
        assert_eq!(start_local.weekday(), Weekday::Mon);
        assert_eq!((start_local.hour(), start_local.minute()), (0, 0));
        assert_eq!(end_local.weekday(), Weekday::Mon, "the next week");
        assert!(start <= noon && noon < end);
        let days = f64::from((end - start) as i32) / 86_400.0;
        assert!((days - 7.0).abs() < 0.1, "a week is about seven days even across a DST change: {days}");

        let (month_start, month_end) = window(SpendingPeriod::Monthly, noon);
        let ms = Local.timestamp_opt(month_start, 0).single().unwrap();
        let me = Local.timestamp_opt(month_end, 0).single().unwrap();
        assert_eq!((ms.year(), ms.month(), ms.day()), (2026, 3, 1));
        assert_eq!((me.year(), me.month(), me.day()), (2026, 4, 1));
        assert_eq!((ms.hour(), ms.minute()), (0, 0));
        assert!(month_start <= noon && noon < month_end);
    }

    #[test]
    fn the_estimate_is_integer_micro_dollars_from_the_list_price() {
        // $1.50 and $6.00 per million tokens: 100 chars -> 34+96 = 130 prompt tokens;
        // 130 * 1.5 + 1024 * 6 = 195 + 6144 = 6339 micro-dollars.
        assert_eq!(estimate_micro(100, 1.5, 6.0), Some(6_339));
        assert_eq!(estimate_micro(0, 0.0, 0.0), Some(0));
        assert_eq!(estimate_micro(100, f64::NAN, 1.0), None);
        assert_eq!(estimate_micro(100, -1.0, 1.0), None, "a negative sentinel is not a price");
    }

    #[test]
    fn a_blocked_quote_names_the_next_whole_currency_raise() {
        let ceiling = SpendingCeiling { period: SpendingPeriod::Weekly, limit_micro: Some(5_000_000) };
        let quoted = quote_for(&ceiling, 1_000, Some((4_999_000, 0)), Some(6_000));
        assert!(!quoted.allowed, "4.999 + 0.006 crosses 5.00");
        assert_eq!(quoted.raise_to_micro, Some(6_000_000), "the next whole dollar above the spend");

        let open = quote_for(&ceiling, 1_000, Some((1_000_000, 0)), Some(6_000));
        assert!(open.allowed);
        assert_eq!(open.raise_to_micro, None);

        // No price and already at the ceiling: blocked, and the raise covers one whole unit more.
        let unknown = quote_for(&ceiling, 1_000, Some((5_000_000, 2)), None);
        assert!(!unknown.allowed);
        assert_eq!(unknown.cost_micro, None);
        assert_eq!(unknown.raise_to_micro, Some(6_000_000));

        // No ceiling: never blocked, the estimate is still shown as a courtesy.
        let off = quote_for(&SpendingCeiling::default(), 1_000, Some((9_000_000, 0)), Some(7_000));
        assert!(off.allowed);
        assert_eq!(off.limit_micro, None);
    }

    #[test]
    fn turning_the_ceiling_on_and_off_persists_between_opens() {
        let (dir, state) = state_at(1_800_000_000);
        let view = set_ceiling_in(&state, Some("۱۲٫۵".into()), "monthly").unwrap();
        assert_eq!(view.limit_micro, Some(12_500_000), "Persian digits are read like a top-up");
        assert_eq!(view.period, SpendingPeriod::Monthly);
        drop(state);
        // Reopen with the same data folder: the ceiling is still there.
        let reopened = AppState::with_ai(dir.paths(), None, Ai::with_local_url("http://127.0.0.1:9"), Arc::new(SystemClock::new())).unwrap();
        let saved = reopened.life.spending_ceiling();
        assert_eq!(saved, SpendingCeiling { period: SpendingPeriod::Monthly, limit_micro: Some(12_500_000) });
        let off = set_ceiling_in(&reopened, None, "weekly").unwrap();
        assert_eq!(off.limit_micro, None);
        assert_eq!(off.period, SpendingPeriod::Weekly);
        assert_eq!(set_ceiling_in(&reopened, Some("abc".into()), "weekly").unwrap_err().code, "amount_not_a_number");
        assert_eq!(set_ceiling_in(&reopened, Some("100000".into()), "weekly").unwrap_err().code, "amount_above_maximum");
        assert_eq!(set_ceiling_in(&reopened, Some("5".into()), "daily").unwrap_err().code, "invalid_request");
    }

    #[test]
    fn the_state_counts_only_metered_spend_in_the_current_window_and_marks_unknowns() {
        let noon = Local.with_ymd_and_hms(2026, 3, 18, 12, 0, 0).single().unwrap().timestamp();
        let (start, _end) = window(SpendingPeriod::Weekly, noon);
        let (_dir, state) = state_at(noon);
        let usage = state.usage.as_ref().expect("usage store");
        // Inside this week.
        let metered = usage
            .begin(NewRecord {
                request_id: "metered-1".into(),
                round: 0,
                route: UsageRoute::Metered,
                requested_model: "m".into(),
                started_at: start + 10,
            })
            .unwrap();
        usage.observe(&metered, &Observed { accepted: true, reported_cost_micro: Some(250_000), ..Observed::default() }).unwrap();
        usage.close(&metered, RequestState::Completed, None, start + 20).unwrap();
        let pending = usage
            .begin(NewRecord {
                request_id: "pending-1".into(),
                round: 0,
                route: UsageRoute::Metered,
                requested_model: "m".into(),
                started_at: start + 30,
            })
            .unwrap();
        usage.observe(&pending, &Observed { accepted: true, generation_id: Some("g".into()), ..Observed::default() }).unwrap();
        // Before this week: not counted.
        let old = usage
            .begin(NewRecord { request_id: "old".into(), round: 0, route: UsageRoute::Metered, requested_model: "m".into(), started_at: start - 10 })
            .unwrap();
        usage.observe(&old, &Observed { accepted: true, reported_cost_micro: Some(9_000_000), ..Observed::default() }).unwrap();
        usage.close(&old, RequestState::Completed, None, start - 5).unwrap();
        set_ceiling_in(&state, Some("2".into()), "weekly").unwrap();
        let view = state_view(&state).unwrap();
        assert_eq!(view.spent_micro, 250_000);
        assert!(view.spend_known);
        assert_eq!(view.unknown_count, 1);
        assert_eq!(view.limit_micro, Some(2_000_000));
        assert_eq!(view.window_start, start);
    }

    #[test]
    fn the_quote_allows_local_and_time_pass_and_blocks_a_metered_request_past_the_ceiling() {
        let (_dir, state) = state_at(1_800_000_000);
        crate::models::seed_remote_models_for_test(
            &state,
            &[
                ("cloud-pass", gateway_models::AccessClass::TimePass, None, None),
                ("metered-model", gateway_models::AccessClass::Metered, Some(1.5), Some(6.0)),
            ],
        );
        crate::models::seed_local_models_for_test(&state, &["local-model"]);
        set_ceiling_in(&state, Some("0".into()), "weekly").unwrap();
        // Local and pass requests never consult the ceiling.
        let local = quote_in(&state, "local", "local-model", "hello").unwrap();
        assert!(local.allowed && !local.metered);
        assert!(enforce(&state, "local", "local-model", "hello").is_ok());
        let pass = quote_in(&state, "remote", "cloud-pass", "hello").unwrap();
        assert!(pass.allowed && !pass.metered);
        let metered = quote_in(&state, "remote", "metered-model", "hello").unwrap();
        assert!(metered.metered && metered.cost_micro.is_some());
        assert!(!metered.allowed, "a zero ceiling blocks any paid answer");
        assert_eq!(metered.raise_to_micro, Some(1_000_000));
        assert_eq!(enforce(&state, "remote", "metered-model", "hello").unwrap_err().code, "spending_ceiling");

        // Raising the ceiling in one tap lets the same request through.
        set_ceiling_in(&state, Some("1".into()), "weekly").unwrap();
        assert!(quote_in(&state, "remote", "metered-model", "hello").unwrap().allowed);
        assert!(enforce(&state, "remote", "metered-model", "hello").is_ok());
    }
}
