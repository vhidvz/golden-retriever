//! Golden Retriever's desktop shell: one process that hosts his life, the panel, the overlay
//! and the tray, and is the only thing that talks to the network.
//!
//! The simulation runs on its own thread from start to quit, whatever the windows do. The
//! webviews hold no secrets and reach nothing but these commands; the overlay may call only
//! `life_status` and `dog_assets_base` (see capabilities/).

mod account;
mod assets;
mod chat;
mod error;
mod identity;
mod life;
mod log;
mod marketplace;
mod mcp;
mod mind;
mod models;
mod notices;
mod overlay;
mod paths;
mod pet_talk;
mod ports;
mod purchase;
mod reconcile;
mod reflection;
mod roles;
mod runtime;
mod senses;
mod session_end;
mod settings;
pub mod skills;
mod spending;
mod talk;
mod tools;
mod tray;
mod update;
mod watch;
mod workflows;

use buddy_account::AccountSession;
use buddy_ai::SignInState;
use buddy_identity::RefreshStore;
use buddy_usage::UsageStore;
use error::CmdError;
use identity::Identity;
use life::{Life, LifeStatus};
use log::{info, warning};
use paths::Paths;
use ports::{Clock, SystemClock};
use serde::Serialize;
use settings::{Connections, Setup};
use std::sync::{Arc, RwLock};
use tauri::{AppHandle, Manager, RunEvent, State, WindowEvent};

/// Everything the commands share. Built once in `setup`.
pub struct AppState {
    pub paths: Paths,
    pub life: Arc<Life>,
    /// The signed-in account, if any. The access token lives only in memory and reaches the
    /// gateways as a header; the refresh token's home is the credential store (D-015).
    pub session: RwLock<Option<AccountSession>>,
    /// Sign-in, refresh and sign-out, and the state SC-62 reads.
    pub identity: Identity,
    connections: RwLock<Arc<Connections>>,
    pub ai: models::Ai,
    pub account: account::Account,
    /// Other applications' MCP servers and their live clients (T9.3/T9.4).
    pub mcp: mcp::McpHost,
    /// Where every request round is recorded (D-017). `None` when the file could not be
    /// opened; a chat then runs unrecorded instead of failing.
    pub usage: Option<UsageStore>,
    /// The skills host: the one-at-a-time run, the pending approval, the last result and the
    /// way back. The page only sends names and arguments.
    pub skills: skills::Skills,
    /// The marketplace shelf's last reachability observation (in memory only).
    pub marketplace: marketplace::MarketplaceHost,
    /// Desktop senses, voice capture and the vision-guided desktop agent (D-042).
    pub senses: Arc<senses::SensesHost>,
    /// Workflow recording and replay state (FR-WORK).
    pub workflows: workflows::WorkflowsHost,
    /// Whether a nightly reflection is running now (D-063).
    pub reflection: reflection::ReflectionHost,
    /// The in-memory observer of accessible actions for routine shapes (D-066).
    pub watch: std::sync::Mutex<watch::Tracker>,
    /// Update check state (FR-UPD-1): checked only when asked, never polled or installed silently.
    pub updates: update::Updates,
    /// Managed local runtime state (FR-AI-8): its files and licence live under the data folder.
    pub runtime: runtime::RuntimeHost,
    clock: Arc<dyn Clock>,
}

impl AppState {
    /// Builds the shared state without a Tauri handle, so everything below it can be driven
    /// by tests (D-020).
    pub fn new(paths: Paths, session: Option<AccountSession>) -> anyhow::Result<AppState> {
        Self::with_ai(paths, session, models::Ai::new(), Arc::new(SystemClock::new()))
    }

    /// The same state with an explicit model-access client and clock. `new` passes the app's
    /// client and the system clock; a test can point the local runtime at a stub and move the
    /// clock by hand, without a process-wide environment variable.
    pub(crate) fn with_ai(paths: Paths, session: Option<AccountSession>, ai: models::Ai, clock: Arc<dyn Clock>) -> anyhow::Result<AppState> {
        Self::with_identity(paths, session, ai, clock, Arc::new(buddy_identity::KeyringStore))
    }

    /// The same with an explicit refresh-token store. The app passes [`buddy_identity::KeyringStore`];
    /// the scenario suite passes an in-memory store so no test opens the machine's real one.
    /// An explicit session is the developer override, as `BUDDY_ACCOUNT_*` is: sign-in cannot
    /// replace it.
    pub(crate) fn with_identity(
        paths: Paths,
        session: Option<AccountSession>,
        ai: models::Ai,
        clock: Arc<dyn Clock>,
        store: Arc<dyn RefreshStore>,
    ) -> anyhow::Result<AppState> {
        Self::with_stores(paths, session, ai, clock, store, Arc::new(marketplace::KeyringDeviceStore))
    }

    /// The same with both credential stores injected: the refresh token's and the marketplace
    /// device private key's. Tests pass in-memory stores so no real keyring is touched.
    pub(crate) fn with_stores(
        paths: Paths,
        session: Option<AccountSession>,
        ai: models::Ai,
        clock: Arc<dyn Clock>,
        store: Arc<dyn RefreshStore>,
        device_store: Arc<dyn marketplace::DeviceKeyStore>,
    ) -> anyhow::Result<AppState> {
        let developer = session.is_some();
        let update_file = paths.update_file();
        let update_download_dir = paths.update_download_dir();
        let life = Arc::new(Life::open(&paths.database(), paths.data_dir.display().to_string())?);
        let senses = senses::SensesHost::new(Arc::clone(&life), Arc::new(senses::RealPlatform));
        let skills = skills::Skills::new(paths.data_dir.clone(), Arc::clone(&life) as Arc<dyn skills::UndoArchive>);
        let mcp = mcp::McpHost::new();
        let connections = Connections::load(&paths.settings_file(), session.as_ref());
        let account = account::Account::open(paths.purchases());
        let usage_path = paths.usage_database();
        let usage = match UsageStore::open(&usage_path) {
            Ok(store) => Some(store),
            Err(e) => {
                warning!("usage store unavailable at {} ({e}); answers will not be recorded", usage_path.display());
                None
            }
        };
        Ok(AppState {
            paths,
            life,
            session: RwLock::new(session),
            identity: Identity::new(store, developer),
            connections: RwLock::new(Arc::new(connections)),
            ai,
            account,
            mcp,
            usage,
            skills,
            marketplace: marketplace::MarketplaceHost::new(device_store),
            senses,
            workflows: workflows::WorkflowsHost::new(),
            reflection: reflection::ReflectionHost::default(),
            watch: std::sync::Mutex::new(watch::Tracker::default()),
            updates: update::Updates::new(env!("CARGO_PKG_VERSION"), update_file, update_download_dir),
            runtime: runtime::RuntimeHost::default(),
            clock,
        })
    }

    /// Seconds on a clock that never jumps, for anything measured against the server's time.
    pub fn mono(&self) -> f64 {
        self.clock.mono()
    }

    /// Unix seconds, for the timestamps the server records. A scenario's clock decides them.
    pub fn now_unix(&self) -> i64 {
        self.clock.now_unix()
    }

    /// The signed-in account, if one is held. Cloned out of the lock so no guard is held
    /// across an await point.
    pub fn session(&self) -> Option<AccountSession> {
        self.session.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn signed_in(&self) -> bool {
        self.session.read().unwrap_or_else(|p| p.into_inner()).is_some()
    }

    /// How the paid routes see the account: signed out, signed in, or held but not usable
    /// because the identity service could not be reached for the last refresh (SC-62). A
    /// stored session that could not be resumed at launch reads the same way, so the outage
    /// is visible instead of looking like no account at all.
    pub fn sign_in_state(&self) -> SignInState {
        if self.signed_in() {
            if self.identity.sign_in_unreachable() { SignInState::Unreachable } else { SignInState::SignedIn }
        } else if self.identity.sign_in_unreachable() && self.identity.holds_refresh_token() {
            SignInState::Unreachable
        } else {
            SignInState::SignedOut
        }
    }

    pub fn connections(&self) -> Arc<Connections> {
        Arc::clone(&self.connections.read().unwrap_or_else(|p| p.into_inner()))
    }

    /// Reads the settings file again, so an edit takes effect on the next refresh.
    pub fn reload_connections(&self) {
        let session = self.session();
        let fresh = Arc::new(Connections::load(&self.paths.settings_file(), session.as_ref()));
        *self.connections.write().unwrap_or_else(|p| p.into_inner()) = fresh;
    }

    /// Startup upkeep of the usage store (D-017): records a previous run left open become
    /// `Abandoned`, then settled records older than 400 days are forgotten. A failure is
    /// logged and never stops startup.
    pub fn startup_maintenance(&self, now: i64) {
        let Some(usage) = &self.usage else { return };
        match usage.abandon_open(now) {
            Ok(n) if n > 0 => info!("abandoned {n} usage record(s) left open by a previous run"),
            Ok(_) => {}
            Err(e) => warning!("could not close open usage records: {e}"),
        }
        match usage.prune(now) {
            Ok(n) if n > 0 => info!("pruned {n} settled usage record(s) older than 400 days"),
            Ok(_) => {}
            Err(e) => warning!("could not prune old usage records: {e}"),
        }
    }
}

pub fn show_panel(app: &AppHandle) {
    if let Some(panel) = app.get_webview_window("panel") {
        let _ = panel.unminimize();
        let _ = panel.show();
        let _ = panel.set_focus();
    }
}

/// Brings the panel forward on one of its own pages, for a tray item such as Settings. The
/// route is always one of this app's fixed paths; the hash keeps the bundled document.
pub fn show_panel_at(app: &AppHandle, route: &str) {
    show_panel(app);
    if let Some(panel) = app.get_webview_window("panel") {
        let safe: String = route.chars().filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '-' | '_')).collect();
        let _ = panel.eval(format!("window.location.hash = '#{safe}'"));
    }
}

#[tauri::command]
fn life_status(state: State<'_, Arc<AppState>>) -> LifeStatus {
    state.life.status()
}

#[tauri::command]
fn life_action(app: AppHandle, state: State<'_, Arc<AppState>>, action: String) -> Result<LifeStatus, CmdError> {
    let status = state.life.apply(&app, life::command_for(&action)?);
    tray::refresh(&app);
    Ok(status)
}

#[tauri::command]
fn life_rename(app: AppHandle, state: State<'_, Arc<AppState>>, name: String) -> Result<LifeStatus, CmdError> {
    let name = life::clean_name(&name)?;
    Ok(state.life.apply(&app, buddy_core::Command::Rename(name)))
}

#[derive(Serialize)]
struct SetupInfo {
    settings_file: String,
    settings_file_exists: bool,
    model_gateway: Setup,
    payment_gateway: Setup,
    identity: Setup,
    /// The other applications' server file (D-028): configured is not connected.
    mcp: Setup,
    mcp_file: String,
    mcp_file_exists: bool,
    language: String,
    show_desktop_dog: bool,
    dog_monitor: String,
    monitors: Vec<overlay::MonitorOption>,
}

#[tauri::command]
fn setup_info(app: AppHandle, state: State<'_, Arc<AppState>>) -> SetupInfo {
    let c = state.connections();
    let mcp = settings::mcp_setup(&state.paths.mcp_file());
    let settings = state.life.settings();
    let panel = app.get_webview_window("panel");
    SetupInfo {
        settings_file: c.file.display().to_string(),
        settings_file_exists: c.file_exists,
        model_gateway: c.models.clone(),
        payment_gateway: c.payments.clone(),
        identity: c.identity.clone(),
        mcp: mcp.state,
        mcp_file: mcp.file.display().to_string(),
        mcp_file_exists: mcp.file_exists,
        language: state.life.language().filter(|l| l == "fa" || l == "en").unwrap_or_else(|| "en".into()),
        show_desktop_dog: settings.show_desktop_dog,
        dog_monitor: settings.dog_monitor,
        monitors: overlay::monitor_options(&app, panel.as_ref()),
    }
}

/// Turns the desktop dog on or off now, creating or removing the overlay window. The setting
/// is saved first so a failed window creation is visible and the next launch tries again.
#[tauri::command]
fn set_show_desktop_dog(app: AppHandle, state: State<'_, Arc<AppState>>, on: bool) -> Result<bool, CmdError> {
    state.life.update_settings(|settings| settings.show_desktop_dog = on).map_err(|error| {
        warning!("could not save the desktop dog setting: {error:#}");
        CmdError::new("internal")
    })?;
    if on {
        if let Err(error) = overlay::spawn(&app) {
            warning!("overlay unavailable: {error:#}");
            return Err(CmdError::new("internal"));
        }
    } else {
        overlay::remove(&app);
    }
    tray::refresh(&app);
    Ok(on)
}

/// Saves which monitor the desktop dog lives on and moves an open overlay there at once.
/// Empty means the main screen; a monitor id must be one the platform reports now.
#[tauri::command]
fn set_dog_monitor(app: AppHandle, state: State<'_, Arc<AppState>>, monitor: String) -> Result<String, CmdError> {
    let monitor = monitor.trim().to_string();
    if monitor.chars().count() > 300 {
        return Err(CmdError::new("invalid_request"));
    }
    let panel = app.get_webview_window("panel");
    let available = overlay::monitor_options(&app, panel.as_ref());
    if !monitor.is_empty() && !available.iter().any(|choice| choice.id == monitor) {
        return Err(CmdError::new("unknown_monitor"));
    }
    state.life.update_settings(|settings| settings.dog_monitor = monitor.clone()).map_err(|error| {
        warning!("could not save the desktop dog monitor: {error:#}");
        CmdError::new("internal")
    })?;
    if app.get_webview_window("overlay").is_some()
        && let Err(error) = overlay::place(&app)
    {
        warning!("the overlay could not move to the chosen monitor: {error:#}");
        return Err(CmdError::new("internal"));
    }
    Ok(monitor)
}

/// Signs in through the system browser and answers the account as it now stands. A refused,
/// interrupted or unreachable attempt leaves the session as it was; the interface words the
/// code.
#[tauri::command]
async fn sign_in(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<account::AccountOverview, CmdError> {
    let opener = ports::AppOpener::new(app);
    state.identity.sign_in(&state, &opener, identity::SIGN_IN_TIMEOUT, 0).await.map_err(|error| CmdError::new(error.code()))?;
    state.account.refresh_entitlements(&state).await;
    Ok(state.account.overview(&state).await)
}

/// Ends a waiting sign-in attempt: its loopback listener closes and the attempt reads as
/// interrupted. The account page's Cancel button uses it, so a closed browser need not wait
/// for the attempt's bound.
#[tauri::command]
fn sign_in_cancel(state: State<'_, Arc<AppState>>) {
    state.identity.cancel_sign_in();
}

/// Signs out: the local session ends first, then the refresh token is revoked on the server
/// when it can be reached. Never touches a developer session.
#[tauri::command]
async fn sign_out(state: State<'_, Arc<AppState>>) -> Result<account::AccountOverview, CmdError> {
    state.identity.sign_out(&state).await;
    Ok(state.account.overview(&state).await)
}

#[tauri::command]
fn set_language(app: AppHandle, state: State<'_, Arc<AppState>>, language: String) -> Result<(), CmdError> {
    if language != "en" && language != "fa" {
        return Err(CmdError::new("internal"));
    }
    state.life.set_language(&language).map_err(|e| {
        warning!("could not save the language: {e:#}");
        CmdError::new("internal")
    })?;
    tray::refresh(&app);
    Ok(())
}

fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let handle = app.handle().clone();
    let paths = Paths::resolve(&handle)?;
    log::init(paths.log_dir());
    info!("starting {} with data in {}", env!("CARGO_PKG_VERSION"), paths.data_dir.display());
    let session = settings::session_from_env();
    let state = Arc::new(AppState::new(paths, session)?);
    // A previous run may have left usage records open (D-017); close them, then forget the
    // settled ones past their keep.
    state.startup_maintenance(state.now_unix());
    state.life.attach_app(handle.clone());
    state.life.spawn(handle.clone());
    tauri::async_runtime::spawn(senses::commands::supervisor(Arc::clone(&state), handle.clone()));
    tauri::async_runtime::spawn(senses::commands::voice_loop(Arc::clone(&state), handle.clone()));
    tauri::async_runtime::spawn(senses::commands::focus_loop(Arc::clone(&state), handle.clone()));
    tauri::async_runtime::spawn(senses::commands::signals_loop(Arc::clone(&state), handle.clone()));
    tauri::async_runtime::spawn(senses::commands::system_loop(Arc::clone(&state), handle.clone()));
    tauri::async_runtime::spawn(senses::commands::glance_loop(Arc::clone(&state), handle.clone()));
    tauri::async_runtime::spawn(senses::commands::presence_loop(Arc::clone(&state), handle.clone()));
    tauri::async_runtime::spawn(senses::commands::accessibility_loop(Arc::clone(&state)));
    tauri::async_runtime::spawn(reflection::reflection_loop(Arc::clone(&state)));
    // Connect the enabled MCP servers in the background; a server that is down never delays
    // the panel, his life or a local answer.
    let mcp_state = Arc::clone(&state);
    tauri::async_runtime::spawn(async move {
        let path = mcp_state.paths.mcp_file();
        match buddy_mcp::McpFile::load(&path) {
            Ok(Some(file)) => mcp_state.mcp.refresh(&file.servers).await,
            Ok(None) => mcp_state.mcp.refresh(&[]).await,
            Err(error) => warning!("the MCP settings are invalid (code {})", error.code),
        }
    });
    // D-015: a stored refresh token resumes the session on launch. A developer session skips
    // the store entirely; a failed resume leaves the person signed out with the reason shown.
    let resume_state = Arc::clone(&state);
    tauri::async_runtime::spawn(async move {
        if resume_state.identity.resume(&resume_state).await {
            info!("session resumed");
        }
    });
    // Once a minute, settle the cost of finished answers from the gateway's own record
    // (D-017). A failed tick is logged by the reconciler and never stops the loop; `Delay`
    // keeps a slow tick from being followed by a burst of catch-up ticks.
    let reconciler_state = Arc::clone(&state);
    // D-039: the desktop dog is a setting, read once at launch. Off, the overlay window is
    // never built; his life, the panel and the tray continue without a body on screen.
    let show_desktop_dog = overlay::wanted(&state.life.settings());
    app.manage(state);
    handle.on_menu_event(|app, event| {
        let id = event.id().as_ref();
        let Some(action) = id.strip_prefix("ctx_") else { return };
        if action == "quit" {
            app.exit(0);
            return;
        }
        let state = Arc::clone(app.state::<Arc<AppState>>().inner());
        if action == "listen" {
            pet_talk::request(&state, app);
            tray::refresh(app);
            return;
        }
        if let Ok(command) = life::command_for(action) {
            state.life.apply(app, command);
            tray::refresh(app);
        }
    });
    tauri::async_runtime::spawn(overlay::interaction_loop(handle.clone()));
    tauri::async_runtime::spawn(overlay::follow_displays(handle.clone()));
    session_end::watch(&handle);
    tauri::async_runtime::spawn(async move {
        let mut every_minute = tokio::time::interval(std::time::Duration::from_secs(60));
        every_minute.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            every_minute.tick().await;
            let settled = reconcile::reconcile_due(&reconciler_state, reconciler_state.now_unix()).await;
            if settled > 0 {
                info!("settled {settled} usage record(s)");
            }
        }
    });
    tray::create(&handle)?;
    if show_desktop_dog {
        if let Err(e) = overlay::spawn(&handle) {
            // He keeps living without a body on screen; the panel still works.
            warning!("overlay unavailable: {e:#}");
        }
    } else {
        info!("the desktop dog is off; the overlay window is not created");
    }
    Ok(())
}

pub fn run() {
    let builder = tauri::Builder::default();
    // Registered first, as the plugin requires: a second launch focuses the first.
    #[cfg(desktop)]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show_panel(app)));
    let app = builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(setup)
        .on_window_event(|window, event| {
            // Closing the panel hides it; he lives on in the tray and on the desktop.
            if let WindowEvent::CloseRequested { api, .. } = event
                && window.label() == "panel"
            {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            life_status,
            life_action,
            life_rename,
            setup_info,
            set_language,
            set_show_desktop_dog,
            set_dog_monitor,
            update::update_state,
            update::update_check,
            update::update_download,
            update::update_open_installer,
            runtime::runtime_state,
            runtime::runtime_accept_license,
            runtime::runtime_accept_model,
            runtime::runtime_setup,
            runtime::runtime_start,
            runtime::runtime_stop,
            runtime::runtime_remove,
            runtime::runtime_pull_model,
            runtime::runtime_prune_model,
            sign_in,
            sign_in_cancel,
            sign_out,
            assets::dog_assets_base,
            overlay::overlay_pet,
            overlay::overlay_listen,
            overlay::overlay_drag,
            overlay::overlay_drop,
            overlay::overlay_context_menu,
            models::ai_overview,
            models::ai_refresh,
            models::ai_chat,
            models::ai_cancel,
            models::usage_recent,
            spending::spending_state,
            spending::spending_set_ceiling,
            spending::spending_quote,
            mind::training_state,
            mind::training_teach,
            mind::training_forget,
            mind::training_hear,
            mind::training_feedback,
            mind::memories_list,
            mind::memory_forget,
            mind::about_you,
            reflection::reflection_state,
            reflection::reflection_set_enabled,
            reflection::reflection_set_model,
            reflection::reflection_run,
            reflection::reflection_forget_note,
            reflection::reflection_edit_note,
            mind::journal_list,
            mind::journal_daily,
            mind::export_data,
            talk::talk,
            skills::commands::skills_state,
            skills::commands::private_skill_save,
            skills::commands::private_skill_delete,
            skills::commands::skill_policy,
            skills::commands::skill_folder_add,
            skills::commands::skill_folder_remove,
            skills::commands::skill_command_revoke,
            skills::commands::habit_revoke,
            skills::commands::skill_run,
            skills::commands::skill_confirm,
            skills::commands::skill_approval_revoke,
            skills::commands::skill_undo,
            skills::commands::helper_dry_run,
            skills::commands::helper_run,
            marketplace::marketplace_state,
            marketplace::marketplace_catalog,
            marketplace::marketplace_listing,
            marketplace::marketplace_entitlements,
            marketplace::marketplace_grant_free,
            marketplace::marketplace_buy,
            marketplace::marketplace_purchase_attempts,
            marketplace::marketplace_publish_apply,
            marketplace::marketplace_publish_version,
            marketplace::marketplace_publisher_versions,
            marketplace::marketplace_publisher_applications,
            marketplace::marketplace_publisher_earnings,
            marketplace::marketplace_prepare,
            marketplace::marketplace_run_plan,
            marketplace::marketplace_run,
            marketplace::marketplace_run_stop,
            workflows::workflows_state,
            workflows::workflow_record_start,
            workflows::workflow_record_stop,
            workflows::workflow_record_cancel,
            workflows::workflow_save,
            workflows::workflow_update,
            workflows::workflow_delete,
            workflows::workflow_replay,
            workflows::workflow_replay_continue,
            workflows::workflow_replay_abort,
            workflows::workflow_dry_run,
            workflows::workflow_draft_dismiss,
            mcp::mcp_state,
            mcp::mcp_refresh,
            mcp::mcp_set_enabled,
            mcp::mcp_set_tool,
            mcp::mcp_add_server,
            mcp::mcp_remove_server,
            mcp::mcp_disconnect,
            mcp::mcp_pending_calls,
            mcp::mcp_answer_call,
            notices::notices_list,
            notices::notices_action,
            notices::notices_seen,
            senses::commands::senses_state,
            senses::commands::senses_refresh,
            senses::commands::senses_set,
            senses::commands::senses_set_model,
            senses::commands::senses_set_control,
            senses::commands::senses_set_listen,
            senses::commands::senses_set_camera_vision,
            senses::commands::senses_clear_observations,
            senses::commands::senses_signal_revoke,
            senses::commands::senses_focus_helper_install,
            senses::commands::senses_look_screen,
            senses::commands::senses_look_camera,
            senses::commands::desktop_command,
            senses::commands::desktop_approve,
            senses::commands::desktop_cancel,
            senses::commands::desktop_stop,
            senses::commands::desktop_voice,
            senses::commands::desktop_rewind,
            senses::commands::pet_talk_toggle,
            account::account_overview,
            account::account_refresh,
            account::account_activity,
            account::purchase_plan,
            account::purchase_top_up,
            account::purchase_poll,
            account::purchase_resume,
        ])
        .build(tauri::generate_context!())
        .expect("building the app");

    app.run(|app, event| match event {
        // Every window closing is not a reason to stop living; only Quit (an explicit exit
        // code) is.
        RunEvent::ExitRequested { code: None, api, .. } => api.prevent_exit(),
        RunEvent::Exit => {
            if let Some(state) = app.try_state::<Arc<AppState>>() {
                state.senses.shutdown();
                state.life.shut_down();
            }
        }
        _ => {}
    });
}

#[cfg(feature = "scenarios")]
pub mod testing {
    //! The seam the scenario suite drives (P3): the app's own entry points, with the shell's
    //! ports replaceable and no Tauri handle anywhere. Compiled only under
    //! `--features scenarios`. A scenario builds a state in a temp directory, points it at the
    //! simulated gateways and a stub local runtime, and moves its clock by hand.

    pub use crate::AppState;
    pub use crate::chat::{ChatTurn, run_turn};
    pub use crate::identity::{RefreshOutcome, SignInError};
    pub use crate::log::current_path as log_path;
    pub use crate::log::init as init_log;
    pub use crate::log::redirect as redirect_log;
    pub use crate::log::test_guard as log_test_guard;
    pub use crate::models::{Ai, RemoteModel};
    pub use crate::paths::Paths;
    pub use crate::ports::{Clock, FakeClock, Opener, SystemClock, TestOpener};
    pub use crate::purchase::{advance_purchase, start_purchase};
    pub use crate::reconcile::reconcile_due;
    // The functions above take these types; re-exporting them keeps a scenario free of extra
    // crates of its own.
    pub use buddy_account::{AccountSession, CreditState, MicroUsd, PassAllowance, SecretToken, TimePassState};
    pub use buddy_ai::{FailureCode, ModelEvent, Route, SignInState};
    pub use buddy_identity::RefreshStore;
    pub use buddy_usage::{CheckResult, NewRecord, Observed, RequestState, Settlement, UsageRecord, UsageRoute};
    pub use gateway_models::ChatMessage;
    pub use gateway_payments::Purchase;

    use std::path::Path;
    use std::sync::Arc;

    /// Refreshes the model lists (the local runtime and the remote catalogue), as the
    /// overview command does. A scenario reads the cached lists through [`remote_models`].
    pub async fn refresh_models(state: &AppState) {
        crate::models::refresh(state).await;
    }

    /// The remote catalogue as the last refresh left it.
    pub fn remote_models(state: &AppState) -> Vec<RemoteModel> {
        state.ai.cached_remote_models()
    }

    /// The model overview as the Models page receives it.
    pub fn ai_overview(state: &AppState) -> serde_json::Value {
        serde_json::to_value(crate::models::overview(state)).expect("a model overview is JSON")
    }

    /// `Paths` under `root`, with an explicit settings file so a scenario never reads the
    /// machine's own gateways file.
    pub fn paths_in(root: &Path) -> std::io::Result<Paths> {
        let data_dir = root.join("data");
        let config_dir = root.join("config");
        std::fs::create_dir_all(&data_dir)?;
        std::fs::create_dir_all(&config_dir)?;
        let settings = config_dir.join("gateways.json");
        Ok(Paths::with_settings_file(data_dir, config_dir, settings))
    }

    /// An `Ai` whose local runtime is the stub at `url`.
    pub fn ai_at(url: &str) -> Ai {
        Ai::with_local_url(url)
    }

    /// The state a scenario drives: the app's own constructor with the clock and the local
    /// runtime chosen by the test.
    pub fn state_with(paths: Paths, session: Option<AccountSession>, ai: Ai, clock: Arc<dyn Clock>) -> anyhow::Result<AppState> {
        AppState::with_ai(paths, session, ai, clock)
    }

    /// The state with an explicit refresh-token store: the scenario suite keeps it in memory
    /// so no test touches the machine's credential store (D-015).
    pub fn state_with_store(
        paths: Paths,
        session: Option<AccountSession>,
        ai: Ai,
        clock: Arc<dyn Clock>,
        store: Arc<dyn RefreshStore>,
    ) -> anyhow::Result<AppState> {
        AppState::with_identity(paths, session, ai, clock, store)
    }

    /// The app's real sign-in flow, with the browser substituted by the opener the scenario
    /// gives and a short timeout where the scenario needs one. `port` 0 is ephemeral.
    pub async fn sign_in(state: &AppState, opener: &dyn Opener, timeout: std::time::Duration, port: u16) -> Result<(), SignInError> {
        state.identity.sign_in(state, opener, timeout, port).await
    }

    /// Resumes the session from the store, as launch does. `true` when a session was signed
    /// in from it.
    pub async fn resume_session(state: &AppState) -> bool {
        state.identity.resume(state).await
    }

    /// The account overview as the interface receives it, for the scenarios that check what a
    /// signed-out or refused session reads (SC-52).
    pub async fn account_overview(state: &AppState) -> serde_json::Value {
        serde_json::to_value(state.account.overview(state).await).expect("an account overview is JSON")
    }
}
