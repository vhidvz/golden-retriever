//! Synthetic mouse and keyboard input: the executor behind a validated desktop plan.
//!
//! enigo injects events through the platform's own API (SendInput on Windows, XTest/X11 on
//! Linux, CGEvent on macOS). Every path releases held buttons and modifiers, checks the stop
//! flag before each step and during waits, and reports failures as a short message. This is
//! the only file that moves the real pointer or presses a real key.

use super::plan::DesktopAction;
use enigo::{Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use std::thread::sleep;
use std::time::Duration;

/// Maps one of the plan's normalised key names to an enigo key.
pub fn key_for(name: &str) -> Option<Key> {
    let lower = name.to_ascii_lowercase();
    Some(match lower.as_str() {
        "enter" | "return" => Key::Return,
        "tab" => Key::Tab,
        "esc" | "escape" => Key::Escape,
        "space" => Key::Space,
        "backspace" => Key::Backspace,
        "delete" => Key::Delete,
        "insert" => Key::Insert,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" => Key::PageUp,
        "pagedown" => Key::PageDown,
        "up" => Key::UpArrow,
        "down" => Key::DownArrow,
        "left" => Key::LeftArrow,
        "right" => Key::RightArrow,
        "ctrl" | "control" => Key::Control,
        "alt" => Key::Alt,
        "shift" => Key::Shift,
        "meta" | "cmd" | "win" | "super" => Key::Meta,
        "f1" => Key::F1,
        "f2" => Key::F2,
        "f3" => Key::F3,
        "f4" => Key::F4,
        "f5" => Key::F5,
        "f6" => Key::F6,
        "f7" => Key::F7,
        "f8" => Key::F8,
        "f9" => Key::F9,
        "f10" => Key::F10,
        "f11" => Key::F11,
        "f12" => Key::F12,
        other => {
            let mut chars = other.chars();
            let ch = chars.next()?;
            if chars.next().is_some() || !ch.is_ascii_alphanumeric() {
                return None;
            }
            Key::Unicode(ch)
        }
    })
}

fn button_for(button: super::plan::ClickButton) -> Button {
    match button {
        super::plan::ClickButton::Left => Button::Left,
        super::plan::ClickButton::Middle => Button::Middle,
        super::plan::ClickButton::Right => Button::Right,
    }
}

fn sleep_cancellable(ms: u64, cancel: &(dyn Fn() -> bool + Send + Sync)) -> Result<(), String> {
    let mut remaining = ms;
    while remaining > 0 {
        if cancel() {
            return Err("stopped".into());
        }
        let step = remaining.min(50);
        sleep(Duration::from_millis(step));
        remaining -= step;
    }
    Ok(())
}

/// The current pointer position, or `None` where the platform cannot read it.
pub fn pointer_position() -> Option<(i32, i32)> {
    let enigo = Enigo::new(&Settings::default()).ok()?;
    enigo.location().ok()
}

/// Releases modifiers and mouse buttons. Called on stop, on every error path and at task end.
pub fn release_all() {
    let Ok(mut enigo) = Enigo::new(&Settings::default()) else { return };
    for key in [Key::Control, Key::Alt, Key::Shift, Key::Meta] {
        let _ = enigo.key(key, Direction::Release);
    }
    for button in [Button::Left, Button::Middle, Button::Right] {
        let _ = enigo.button(button, Direction::Release);
    }
}

/// Runs one validated action. `Wait`, `Done` and `Ask` are the agent's business and are a
/// no-op here. `cancel` is polled before every step and inside every sleep.
pub fn execute(action: &DesktopAction, cancel: &(dyn Fn() -> bool + Send + Sync)) -> Result<(), String> {
    if cancel() {
        return Err("stopped".into());
    }
    match action {
        DesktopAction::Wait { .. } | DesktopAction::Done { .. } | DesktopAction::Ask { .. } => Ok(()),
        DesktopAction::Move { x, y } => {
            let mut enigo = new_enigo()?;
            enigo.move_mouse(*x as i32, *y as i32, Coordinate::Abs).map_err(|e| e.to_string())
        }
        DesktopAction::Click { x, y, button, count } => {
            let mut enigo = new_enigo()?;
            enigo.move_mouse(*x as i32, *y as i32, Coordinate::Abs).map_err(|e| e.to_string())?;
            if cancel() {
                return Err("stopped".into());
            }
            for i in 0..(*count).max(1) {
                if i > 0 {
                    sleep_cancellable(80, cancel)?;
                }
                enigo.button(button_for(*button), Direction::Click).map_err(|e| e.to_string())?;
            }
            Ok(())
        }
        DesktopAction::DoubleClick { x, y } => {
            let mut enigo = new_enigo()?;
            enigo.move_mouse(*x as i32, *y as i32, Coordinate::Abs).map_err(|e| e.to_string())?;
            for i in 0..2 {
                if i > 0 {
                    sleep_cancellable(80, cancel)?;
                }
                enigo.button(Button::Left, Direction::Click).map_err(|e| e.to_string())?;
            }
            Ok(())
        }
        DesktopAction::RightClick { x, y } => {
            let mut enigo = new_enigo()?;
            enigo.move_mouse(*x as i32, *y as i32, Coordinate::Abs).map_err(|e| e.to_string())?;
            enigo.button(Button::Right, Direction::Click).map_err(|e| e.to_string())
        }
        DesktopAction::Drag { from_x, from_y, to_x, to_y, button } => {
            let mut enigo = new_enigo()?;
            let button = button_for(*button);
            enigo.move_mouse(*from_x as i32, *from_y as i32, Coordinate::Abs).map_err(|e| e.to_string())?;
            if cancel() {
                return Err("stopped".into());
            }
            enigo.button(button, Direction::Press).map_err(|e| e.to_string())?;
            let result = (|| -> Result<(), String> {
                let steps = 12;
                for step in 1..=steps {
                    if cancel() {
                        return Err("stopped".into());
                    }
                    let x = *from_x + (*to_x - *from_x) * f64::from(step) / f64::from(steps);
                    let y = *from_y + (*to_y - *from_y) * f64::from(step) / f64::from(steps);
                    enigo.move_mouse(x as i32, y as i32, Coordinate::Abs).map_err(|e| e.to_string())?;
                    sleep_cancellable(12, cancel)?;
                }
                Ok(())
            })();
            let release = enigo.button(button, Direction::Release).map_err(|e| e.to_string());
            result.and(release)
        }
        DesktopAction::Scroll { x, y, dx, dy } => {
            let mut enigo = new_enigo()?;
            if let (Some(x), Some(y)) = (x, y) {
                enigo.move_mouse(*x as i32, *y as i32, Coordinate::Abs).map_err(|e| e.to_string())?;
            }
            let lines = |pixels: i32| -> i32 {
                if pixels == 0 {
                    return 0;
                }
                let magnitude = ((pixels.unsigned_abs() as f32) / 100.0).ceil().max(1.0) as i32;
                if pixels < 0 { -magnitude } else { magnitude }
            };
            let vertical = lines(*dy);
            let horizontal = lines(*dx);
            if vertical != 0 {
                enigo.scroll(vertical, Axis::Vertical).map_err(|e| e.to_string())?;
            }
            if horizontal != 0 && !cancel() {
                enigo.scroll(horizontal, Axis::Horizontal).map_err(|e| e.to_string())?;
            }
            Ok(())
        }
        DesktopAction::Type { text } => {
            let mut enigo = new_enigo()?;
            if cancel() {
                return Err("stopped".into());
            }
            enigo.text(text).map_err(|e| e.to_string())
        }
        DesktopAction::Key { key } => {
            let parsed = key_for(key).ok_or_else(|| format!("unknown key {key:?}"))?;
            let mut enigo = new_enigo()?;
            enigo.key(parsed, Direction::Click).map_err(|e| e.to_string())
        }
        DesktopAction::Hotkey { keys } => {
            let parsed: Vec<Key> = keys.iter().map(|key| key_for(key)).collect::<Option<Vec<_>>>().ok_or_else(|| "unknown hotkey key".to_string())?;
            let (last, modifiers) = parsed.split_last().ok_or_else(|| "empty hotkey".to_string())?;
            let mut enigo = new_enigo()?;
            let mut pressed: Vec<Key> = Vec::new();
            for modifier in modifiers {
                if let Err(error) = enigo.key(*modifier, Direction::Press) {
                    release_keys(&mut enigo, &pressed);
                    return Err(error.to_string());
                }
                pressed.push(*modifier);
            }
            let result = enigo.key(*last, Direction::Click).map_err(|e| e.to_string());
            release_keys(&mut enigo, &pressed);
            result
        }
    }
}

fn release_keys(enigo: &mut Enigo, keys: &[Key]) {
    for key in keys.iter().rev() {
        let _ = enigo.key(*key, Direction::Release);
    }
}

fn new_enigo() -> Result<Enigo, String> {
    Enigo::new(&Settings::default()).map_err(|e| format!("input is unavailable: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_plan_key_maps_to_an_enigo_key() {
        for key in crate::senses::plan::KNOWN_KEYS {
            assert!(key_for(key).is_some(), "{key}");
        }
        assert!(key_for("z").is_some());
        assert!(key_for("hyper").is_none());
        assert!(key_for("").is_none());
    }

    #[test]
    fn non_input_actions_are_noops_and_a_cancelled_executor_does_nothing() {
        let action = DesktopAction::Wait { ms: 10 };
        assert!(execute(&action, &|| false).is_ok());
        let click = DesktopAction::Click { x: 1.0, y: 1.0, button: super::super::plan::ClickButton::Left, count: 1 };
        assert_eq!(execute(&click, &|| true).unwrap_err(), "stopped");
    }
}
