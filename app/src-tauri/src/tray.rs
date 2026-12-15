//! The tray icon: the way back to the panel, and the few things worth one click.
//! Its words follow the interface language; the menu is rebuilt when either changes.

use crate::AppState;
use buddy_core::Command;
use std::sync::Arc;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};

const TRAY_ID: &str = "main";

struct Words {
    open: &'static str,
    hide: &'static str,
    show: &'static str,
    quiet_on: &'static str,
    quiet_off: &'static str,
    stop: &'static str,
    quit: &'static str,
}

const EN: Words = Words {
    open: "Open the panel",
    hide: "Hide him",
    show: "Show him",
    quiet_on: "Quiet, please",
    quiet_off: "Sounds back on",
    stop: "Stop desktop control",
    quit: "Quit",
};

const FA: Words = Words {
    open: "باز کردن پنل",
    hide: "پنهانش کن",
    show: "نشانش بده",
    quiet_on: "ساکت باش",
    quiet_off: "صداها روشن",
    stop: "توقف کنترل دسکتاپ",
    quit: "خروج",
};

fn words(language: Option<&str>) -> &'static Words {
    if language == Some("fa") { &FA } else { &EN }
}

fn menu(app: &AppHandle, state: &AppState) -> tauri::Result<Menu<tauri::Wry>> {
    let w = words(state.life.language().as_deref());
    let status = state.life.status();
    let open = MenuItem::with_id(app, "open", w.open, true, None::<&str>)?;
    let quiet = if status.state.quiet {
        MenuItem::with_id(app, "quiet_off", w.quiet_off, true, None::<&str>)?
    } else {
        MenuItem::with_id(app, "quiet_on", w.quiet_on, true, None::<&str>)?
    };
    let stop = MenuItem::with_id(app, "stop", w.stop, true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", w.quit, true, None::<&str>)?;
    // With the desktop dog off (D-039), hiding or showing him would change nothing on
    // screen, so the item is left out rather than offered as a dead click.
    if !status.show_desktop_dog {
        return Menu::with_items(app, &[&open, &quiet, &stop, &separator, &quit]);
    }
    let visible = if status.state.hidden {
        MenuItem::with_id(app, "show", w.show, true, None::<&str>)?
    } else {
        MenuItem::with_id(app, "hide", w.hide, true, None::<&str>)?
    };
    Menu::with_items(app, &[&open, &visible, &quiet, &stop, &separator, &quit])
}

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let state = Arc::clone(app.state::<Arc<AppState>>().inner());
    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("Golden Retriever")
        .menu(&menu(app, &state)?)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| {
            let state = Arc::clone(app.state::<Arc<AppState>>().inner());
            let command = match event.id().as_ref() {
                "open" => {
                    crate::show_panel(app);
                    return;
                }
                "quit" => {
                    app.exit(0);
                    return;
                }
                "hide" => Command::Hide { minutes: None },
                "show" => Command::Show,
                "quiet_on" => Command::Quiet(true),
                "quiet_off" => Command::Quiet(false),
                "stop" => {
                    state.senses.stop();
                    let _ = state.life.update_settings(|settings| settings.desktop_listen = false);
                    state.senses.set_listening(false);
                    refresh(app);
                    return;
                }
                _ => return,
            };
            state.life.apply(app, command);
            refresh(app);
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                crate::show_panel(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

/// Rebuilds the menu after a change of state or language.
pub fn refresh(app: &AppHandle) {
    let state = Arc::clone(app.state::<Arc<AppState>>().inner());
    if let (Some(tray), Ok(menu)) = (app.tray_by_id(TRAY_ID), menu(app, &state)) {
        let _ = tray.set_menu(Some(menu));
    }
}
