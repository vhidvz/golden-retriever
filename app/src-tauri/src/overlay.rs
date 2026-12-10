//! The overlay: a transparent strip along the bottom of the primary screen's work area (above
//! the Windows taskbar), always on top and click-through, where he lives.
//!
//! Click-through is whole-window for now: he cannot be petted or dragged on the desktop
//! until per-pixel hit testing is designed (status.md). The panel offers every interaction.
//!
//! Windows is the required platform and places the strip exactly. Wayland lets no client
//! choose its own position, so on a Wayland session the compositor decides where the strip
//! goes; the previous project's layer-shell placement is not ported (status.md).

use crate::AppState;
use anyhow::{Context, Result};
use std::sync::Arc;
use tauri::{AppHandle, Manager, PhysicalPosition, PhysicalSize};

/// Room above his standing height, in logical pixels, for ears, jumps and a raised tail.
const HEADROOM: f64 = 80.0;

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
