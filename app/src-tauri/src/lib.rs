//! Golden Retriever's desktop shell: one process that hosts his life, the panel, the overlay
//! and the tray, and is the only thing that talks to the network.
//!
//! The simulation runs on its own thread from start to quit, whatever the windows do. The
//! webviews hold no secrets and reach nothing but these commands; the overlay may call only
//! `life_status` (see capabilities/).

mod account;
mod chat;
mod error;
mod life;
mod log;
mod models;
mod overlay;
mod paths;
mod ports;
mod purchase;
mod reconcile;
mod settings;
mod tools;
mod tray;

use buddy_account::AccountSession;
use buddy_usage::UsageStore;
use error::CmdError;
use life::{Life, LifeStatus};
use log::{info, warning};
use paths::Paths;
use serde::Serialize;
use settings::{Connections, Setup};
use std::sync::{Arc, RwLock};
use std::time::Instant;
use tauri::{AppHandle, Manager, RunEvent, State, WindowEvent};

/// Everything the commands share. Built once in `setup`.
pub struct AppState {
    pub paths: Paths,
    pub life: Arc<Life>,
    /// Fixed for the run until sign-in exists (requirements OQ-1).
    pub session: Option<AccountSession>,
    connections: RwLock<Arc<Connections>>,
    pub ai: models::Ai,
    pub account: account::Account,
    /// Where every request round is recorded (D-017). `None` when the file could not be
    /// opened; a chat then runs unrecorded instead of failing.
    pub usage: Option<UsageStore>,
    started: Instant,
}

impl AppState {
    /// Builds the shared state without a Tauri handle, so everything below it can be driven
    /// by tests (D-020).
    pub fn new(paths: Paths, session: Option<AccountSession>) -> anyhow::Result<AppState> {
        Self::with_ai(paths, session, models::Ai::new())
    }

    /// The same state with an explicit model-access client. `new` passes the app's client; a
    /// test can point the local runtime at a stub without a process-wide environment variable.
    pub(crate) fn with_ai(paths: Paths, session: Option<AccountSession>, ai: models::Ai) -> anyhow::Result<AppState> {
        let life = Arc::new(Life::open(&paths.database(), paths.data_dir.display().to_string())?);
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
        Ok(AppState { paths, life, session, connections: RwLock::new(Arc::new(connections)), ai, account, usage, started: Instant::now() })
    }

    /// Seconds on a clock that never jumps, for anything measured against the server's time.
    pub fn mono(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    pub fn connections(&self) -> Arc<Connections> {
        Arc::clone(&self.connections.read().unwrap_or_else(|p| p.into_inner()))
    }

    /// Reads the settings file again, so an edit takes effect on the next refresh.
    pub fn reload_connections(&self) {
        let fresh = Arc::new(Connections::load(&self.paths.settings_file(), self.session.as_ref()));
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
    language: String,
}

#[tauri::command]
fn setup_info(state: State<'_, Arc<AppState>>) -> SetupInfo {
    let c = state.connections();
    SetupInfo {
        settings_file: c.file.display().to_string(),
        settings_file_exists: c.file_exists,
        model_gateway: c.models.clone(),
        payment_gateway: c.payments.clone(),
        language: state.life.language().filter(|l| l == "fa" || l == "en").unwrap_or_else(|| "en".into()),
    }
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
    state.startup_maintenance(life::now() as i64);
    state.life.spawn(handle.clone());
    // Once a minute, settle the cost of finished answers from the gateway's own record
    // (D-017). A failed tick is logged by the reconciler and never stops the loop; `Delay`
    // keeps a slow tick from being followed by a burst of catch-up ticks.
    let reconciler_state = Arc::clone(&state);
    app.manage(state);
    tauri::async_runtime::spawn(async move {
        let mut every_minute = tokio::time::interval(std::time::Duration::from_secs(60));
        every_minute.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            every_minute.tick().await;
            let settled = reconcile::reconcile_due(&reconciler_state, life::now() as i64).await;
            if settled > 0 {
                info!("settled {settled} usage record(s)");
            }
        }
    });
    tray::create(&handle)?;
    if let Err(e) = overlay::place(&handle) {
        // He keeps living without a body on screen; the panel still works.
        warning!("overlay unavailable: {e:#}");
    }
    Ok(())
}

pub fn run() {
    let builder = tauri::Builder::default();
    // Registered first, as the plugin requires: a second launch focuses the first.
    #[cfg(desktop)]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show_panel(app)));
    let app = builder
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
            models::ai_overview,
            models::ai_refresh,
            models::ai_chat,
            models::ai_cancel,
            models::usage_recent,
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
                state.life.shut_down();
            }
        }
        _ => {}
    });
}
