//! The overlay: a transparent strip along the bottom of the primary screen's work area (above
//! the Windows taskbar), always on top and click-through, where he lives.
//!
//! Click-through is whole-window for now: he cannot be petted or dragged on the desktop
//! until per-pixel hit testing is designed (status.md). The panel offers every interaction.
//!
//! Linux and Windows are both supported platforms, equally (D-043). Windows places the strip
//! exactly; Wayland lets no client choose its own position, so on a Wayland session the
//! compositor decides where the strip goes; the previous project's layer-shell placement is
//! not ported (status.md).

use crate::AppState;
use anyhow::{Context, Result};
use buddy_core::Settings;
use std::sync::Arc;
use tauri::{AppHandle, Manager, PhysicalPosition, PhysicalSize, WebviewWindowBuilder};

/// Room above his standing height, in logical pixels, for ears, jumps and a raised tail.
const HEADROOM: f64 = 80.0;

/// Whether the desktop dog exists this run (D-039). The setting is the only input; it is
/// read at launch, so a change takes effect on the next start.
pub fn wanted(settings: &Settings) -> bool {
    settings.show_desktop_dog
}

/// Builds the overlay window from its `tauri.conf.json` entry and places it. The entry has
/// `"create": false`, so Tauri does not build it at startup; when the desktop dog is off
/// this is never called and no window, page or drawing loop exists at all.
pub fn spawn(app: &AppHandle) -> Result<()> {
    let config = app.config().app.windows.iter().find(|w| w.label == "overlay").cloned().context("the overlay window is not configured")?;
    let builder = WebviewWindowBuilder::from_config(app, &config).context("the overlay window could not be created")?;
    builder.build().context("the overlay window could not be created")?;
    place(app)
}

pub fn place(app: &AppHandle) -> Result<()> {
    let state = Arc::clone(app.state::<Arc<AppState>>().inner());
    let window = app.get_webview_window("overlay").context("the overlay window is missing")?;
    // Wayland names no primary monitor, and a hidden window has no current one.
    let monitor = match window.primary_monitor()? {
        Some(m) => m,
        None => match window.current_monitor()? {
            Some(m) => m,
            None => window.available_monitors()?.into_iter().next().context("no monitor to live on")?,
        },
    };
    let area = *monitor.work_area();
    let scale = monitor.scale_factor();
    let size_px = state.life.status().state.size_px;
    let height = (((size_px + HEADROOM) * scale).round() as u32).min(area.size.height);
    window.set_size(PhysicalSize::new(area.size.width, height))?;
    let top = area.position.y + i32::try_from(area.size.height - height).unwrap_or(0);
    window.set_position(PhysicalPosition::new(area.position.x, top))?;
    // Shown first: on Linux a window that was never shown has no surface to make
    // click-through, and the windowing layer panics (found by the smoke run).
    window.show()?;
    window.set_ignore_cursor_events(true)?;
    state.life.set_walk_width(f64::from(area.size.width) / scale);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // D-039: the only decision behind the overlay window is the setting, and its default
    // (asserted in `buddy-core`) keeps the dog off the desktop.
    #[test]
    fn the_overlay_is_wanted_only_when_the_setting_is_on() {
        assert!(!wanted(&Settings::default()), "off by default (D-039)");
        assert!(wanted(&Settings { show_desktop_dog: true, ..Settings::default() }), "the setting restores him");
    }
}
