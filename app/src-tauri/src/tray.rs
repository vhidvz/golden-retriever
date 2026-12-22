//! The tray icon: the way back to the panel, his quick care, privacy and settings.
//! Its words follow the interface language; the menu is rebuilt when the state or language
//! changes, so each toggle reads as the action it will take.

use crate::AppState;
use buddy_core::Activity;
use std::sync::Arc;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};

const TRAY_ID: &str = "main";

struct Words {
    open: &'static str,
    hide: &'static str,
    show: &'static str,
    care: &'static str,
    pet: &'static str,
    praise: &'static str,
    feed: &'static str,
    water: &'static str,
    play: &'static str,
    sleep: &'static str,
    wake: &'static str,
    quiet_on: &'static str,
    quiet_off: &'static str,
    privacy_on: &'static str,
    privacy_off: &'static str,
    stop: &'static str,
    listen: &'static str,
    settings: &'static str,
    quit: &'static str,
}

const EN: Words = Words {
    open: "Open the panel",
    hide: "Hide him",
    show: "Show him",
    care: "Look after him",
    pet: "Pet him",
    praise: "Praise him",
    feed: "Feed him",
    water: "Fresh water",
    play: "Play with him",
    sleep: "Let him sleep",
    wake: "Wake him",
    quiet_on: "Quiet, please",
    quiet_off: "Sounds back on",
    privacy_on: "Privacy mode on",
    privacy_off: "Privacy mode off",
    stop: "Stop desktop control",
    listen: "Talk to him",
    settings: "Settings",
    quit: "Quit",
};

const FA: Words = Words {
    open: "باز کردن پنل",
    hide: "پنهانش کن",
    show: "نشانش بده",
    care: "از او مراقبت کنید",
    pet: "نوازش",
    praise: "تشویق",
    feed: "غذا",
    water: "آب تازه",
    play: "بازی",
    sleep: "بگذارید بخوابد",
    wake: "بیدارش کنید",
    quiet_on: "ساکت باش",
    quiet_off: "صداها روشن",
    privacy_on: "حالت حریم خصوصی روشن",
    privacy_off: "حالت حریم خصوصی خاموش",
    stop: "توقف کنترل دسکتاپ",
    listen: "با او حرف بزن",
    settings: "تنظیمات",
    quit: "خروج",
};

fn words(language: Option<&str>) -> &'static Words {
    if language == Some("fa") { &FA } else { &EN }
}

/// One entry of the tray's menu, apart from Tauri so the layout and both languages can be
/// tested without a running app. `Care` is the submenu of quick care actions.
#[derive(Debug, PartialEq, Eq)]
enum Entry {
    Item(&'static str, &'static str),
    Care(Vec<(&'static str, &'static str)>),
    Separator,
}

/// What the tray offers in this state: open, quick care, hide/show when he can be on the
/// desktop, quiet, privacy, the desktop-control stop, settings and quit. The toggle labels
/// name what pressing them does (FR-UI-4, FR-LIFE-2).
fn entries(language: Option<&str>, quiet: bool, privacy: bool, show_desktop_dog: bool, hidden: bool, asleep: bool) -> Vec<Entry> {
    let w = words(language);
    let mut list = vec![Entry::Item("open", w.open)];
    list.push(Entry::Care(vec![
        ("pet", w.pet),
        ("praise", w.praise),
        ("feed", w.feed),
        ("water", w.water),
        ("play", w.play),
        if asleep { ("wake", w.wake) } else { ("sleep", w.sleep) },
    ]));
    // Pet to talk (D-064): the same one-utterance listening window as a double pet.
    list.push(Entry::Item("listen", w.listen));
    // With the desktop dog off (D-039), hiding or showing him would change nothing on
    // screen, so the item is left out rather than offered as a dead click.
    if show_desktop_dog {
        list.push(if hidden { Entry::Item("show", w.show) } else { Entry::Item("hide", w.hide) });
    }
    list.push(if quiet { Entry::Item("quiet_off", w.quiet_off) } else { Entry::Item("quiet_on", w.quiet_on) });
    list.push(if privacy { Entry::Item("privacy_off", w.privacy_off) } else { Entry::Item("privacy_on", w.privacy_on) });
    list.push(Entry::Item("stop", w.stop));
    list.push(Entry::Separator);
    list.push(Entry::Item("settings", w.settings));
    list.push(Entry::Item("quit", w.quit));
    list
}

/// The desktop dog's right-click menu: care, sleep/wake, hide, quiet, privacy and quit. It
/// leaves out the panel and settings entries (those belong to the tray) and uses `ctx_` item
/// ids so the global menu handler only acts on this menu without double-firing the tray's own.
fn context_entries(language: Option<&str>, quiet: bool, privacy: bool, show_desktop_dog: bool, hidden: bool, asleep: bool) -> Vec<Entry> {
    entries(language, quiet, privacy, show_desktop_dog, hidden, asleep)
        .into_iter()
        .filter_map(|entry| match entry {
            Entry::Item("open" | "stop" | "settings", _) => None,
            Entry::Item(id, label) => Some(Entry::Item(id, label)),
            Entry::Care(care) => Some(Entry::Care(care)),
            Entry::Separator => None,
        })
        .collect()
}

pub(crate) fn context_menu(app: &AppHandle, state: &AppState) -> tauri::Result<Menu<tauri::Wry>> {
    let status = state.life.status();
    let asleep = status.asleep_by_user || status.state.activity == Activity::Sleep;
    let list = context_entries(
        state.life.language().as_deref(),
        status.state.quiet,
        status.state.privacy,
        status.show_desktop_dog,
        status.state.hidden,
        asleep,
    );
    let mut items: Vec<Box<dyn tauri::menu::IsMenuItem<tauri::Wry>>> = Vec::new();
    for entry in list {
        match entry {
            Entry::Item(id, label) => {
                items.push(Box::new(MenuItem::with_id(app, format!("ctx_{id}"), label, true, None::<&str>)?));
            }
            Entry::Care(care) => {
                let care_items: Vec<MenuItem<tauri::Wry>> = care
                    .into_iter()
                    .map(|(id, label)| MenuItem::with_id(app, format!("ctx_{id}"), label, true, None::<&str>))
                    .collect::<tauri::Result<_>>()?;
                let refs: Vec<&dyn tauri::menu::IsMenuItem<tauri::Wry>> =
                    care_items.iter().map(|item| item as &dyn tauri::menu::IsMenuItem<tauri::Wry>).collect();
                let title = words(state.life.language().as_deref()).care;
                let submenu = Submenu::with_items(app, title, true, &refs)?;
                items.push(Box::new(submenu));
            }
            Entry::Separator => {}
        }
    }
    let refs: Vec<&dyn tauri::menu::IsMenuItem<tauri::Wry>> = items.iter().map(|item| item.as_ref()).collect();
    Menu::with_items(app, &refs)
}

fn menu(app: &AppHandle, state: &AppState) -> tauri::Result<Menu<tauri::Wry>> {
    let status = state.life.status();
    let asleep = status.asleep_by_user || status.state.activity == Activity::Sleep;
    let list =
        entries(state.life.language().as_deref(), status.state.quiet, status.state.privacy, status.show_desktop_dog, status.state.hidden, asleep);
    let mut items: Vec<Box<dyn tauri::menu::IsMenuItem<tauri::Wry>>> = Vec::new();
    for entry in list {
        match entry {
            Entry::Item(id, label) => {
                let item = MenuItem::with_id(app, id, label, true, None::<&str>)?;
                items.push(Box::new(item));
            }
            Entry::Care(care) => {
                let care_items: Vec<MenuItem<tauri::Wry>> =
                    care.into_iter().map(|(id, label)| MenuItem::with_id(app, id, label, true, None::<&str>)).collect::<tauri::Result<_>>()?;
                let refs: Vec<&dyn tauri::menu::IsMenuItem<tauri::Wry>> =
                    care_items.iter().map(|item| item as &dyn tauri::menu::IsMenuItem<tauri::Wry>).collect();
                let title = words(state.life.language().as_deref()).care;
                let submenu = Submenu::with_items(app, title, true, &refs)?;
                items.push(Box::new(submenu));
            }
            Entry::Separator => {
                items.push(Box::new(PredefinedMenuItem::separator(app)?));
            }
        }
    }
    let refs: Vec<&dyn tauri::menu::IsMenuItem<tauri::Wry>> = items.iter().map(|item| item.as_ref()).collect();
    Menu::with_items(app, &refs)
}

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let state = Arc::clone(app.state::<Arc<AppState>>().inner());
    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("Golden Retriever")
        .menu(&menu(app, &state)?)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| {
            let state = Arc::clone(app.state::<Arc<AppState>>().inner());
            match event.id().as_ref() {
                "open" => crate::show_panel(app),
                "settings" => crate::show_panel_at(app, "/settings"),
                "quit" => app.exit(0),
                "stop" => {
                    state.senses.stop();
                    let _ = state.life.update_settings(|settings| settings.desktop_listen = false);
                    state.senses.set_listening(false);
                    refresh(app);
                }
                "listen" => {
                    crate::pet_talk::request(&state, app);
                    refresh(app);
                }
                id => {
                    if let Ok(command) = crate::life::command_for(id) {
                        state.life.apply(app, command);
                        refresh(app);
                    }
                }
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(list: &[Entry]) -> Vec<&'static str> {
        let mut out = Vec::new();
        for entry in list {
            match entry {
                Entry::Item(id, _) => out.push(*id),
                Entry::Care(items) => out.extend(items.iter().map(|(id, _)| *id)),
                Entry::Separator => {}
            }
        }
        out
    }

    #[test]
    fn the_tray_offers_quick_care_privacy_and_settings() {
        let list = entries(Some("en"), false, false, true, false, false);
        let all = ids(&entries(Some("en"), false, false, true, false, false));
        assert_eq!(
            all,
            ["open", "pet", "praise", "feed", "water", "play", "sleep", "listen", "hide", "quiet_on", "privacy_on", "stop", "settings", "quit"]
        );
        assert_eq!(
            list[1],
            Entry::Care(vec![
                ("pet", "Pet him"),
                ("praise", "Praise him"),
                ("feed", "Feed him"),
                ("water", "Fresh water"),
                ("play", "Play with him"),
                ("sleep", "Let him sleep")
            ])
        );
        // Every care and toggle id is a command the shell already applies.
        for id in ["pet", "praise", "feed", "water", "play", "sleep", "wake", "hide", "show", "quiet_on", "quiet_off", "privacy_on", "privacy_off"] {
            assert!(crate::life::command_for(id).is_ok(), "{id}");
        }
    }

    #[test]
    fn the_toggles_and_sleep_item_follow_the_current_state() {
        let quiet_privacy = entries(Some("en"), true, true, true, true, true);
        let all = ids(&quiet_privacy);
        assert!(all.contains(&"quiet_off"));
        assert!(all.contains(&"privacy_off"));
        assert!(all.contains(&"show"));
        assert!(all.contains(&"wake"));
        assert!(!all.contains(&"sleep"));
        // Toggle labels say what pressing them does, not merely the state.
        let labels: Vec<&'static str> = quiet_privacy
            .iter()
            .flat_map(|entry| match entry {
                Entry::Item(_, label) => vec![*label],
                Entry::Care(items) => items.iter().map(|(_, label)| *label).collect(),
                Entry::Separator => Vec::new(),
            })
            .collect();
        assert!(labels.contains(&"Sounds back on"));
        assert!(labels.contains(&"Privacy mode off"));
        assert!(labels.contains(&"Show him"));
    }

    #[test]
    fn a_hidden_desktop_dog_leaves_out_hide_and_show_but_keeps_quick_care() {
        let all = ids(&entries(Some("en"), false, false, false, false, false));
        assert!(!all.contains(&"hide"));
        assert!(!all.contains(&"show"));
        assert!(all.contains(&"pet") && all.contains(&"settings") && all.contains(&"privacy_on"));
    }

    #[test]
    fn the_tray_is_bilingual() {
        let all = ids(&entries(Some("fa"), false, false, true, false, false));
        assert_eq!(
            all,
            ["open", "pet", "praise", "feed", "water", "play", "sleep", "listen", "hide", "quiet_on", "privacy_on", "stop", "settings", "quit"]
        );
        let list = entries(Some("fa"), false, false, true, false, false);
        assert!(matches!(&list[0], Entry::Item("open", label) if label.contains("پنل")));
        assert!(matches!(&list[1], Entry::Care(items) if items[0].1 == "نوازش"));
        assert!(list.iter().any(|entry| matches!(entry, Entry::Item("settings", "تنظیمات"))));
        assert!(list.iter().any(|entry| matches!(entry, Entry::Item("privacy_on", "حالت حریم خصوصی روشن"))));
    }

    #[test]
    fn the_right_click_menu_keeps_care_privacy_and_quit_without_panel_items() {
        let list = context_entries(Some("en"), false, false, true, false, false);
        let all = ids(&list);
        for expected in ["pet", "praise", "feed", "water", "play", "sleep", "listen", "hide", "quiet_on", "privacy_on", "quit"] {
            assert!(all.contains(&expected), "{expected}: {all:?}");
        }
        for absent in ["open", "stop", "settings"] {
            assert!(!all.contains(&absent), "{absent}");
        }
        let fa = context_entries(Some("fa"), true, true, true, false, true);
        let labels: Vec<&'static str> = fa
            .iter()
            .flat_map(|entry| match entry {
                Entry::Item(_, label) => vec![*label],
                Entry::Care(items) => items.iter().map(|(_, label)| *label).collect(),
                Entry::Separator => Vec::new(),
            })
            .collect();
        assert!(labels.contains(&"بیدارش کنید"));
        assert!(labels.contains(&"حالت حریم خصوصی خاموش"));
        assert!(labels.contains(&"خروج"));
    }
}
