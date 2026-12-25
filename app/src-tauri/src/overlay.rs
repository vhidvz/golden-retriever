//! The overlay: a transparent strip along the bottom of the primary screen's work area (above
//! the Windows taskbar), always on top and click-through, where he lives.
//!
//! He can be petted (a click), dragged (a drag) and right-clicked on the desktop. The window
//! stays click-through everywhere except a hit box around his visible body: on Linux the GTK
//! window input shape is that box (which works on X11 and Wayland alike), and on Windows the
//! pointer is polled and ignore-cursor-events is toggled over the same box. The panel still
//! offers every interaction and works if the platform cannot report the pointer position.
//!
//! Linux and Windows are both supported platforms, equally (D-043). Windows places the strip
//! exactly; Wayland lets no client choose its own position, so on a Wayland session the
//! compositor decides where the strip goes; the previous project's layer-shell placement is
//! not ported (status.md).

use crate::AppState;
use crate::error::CmdError;
use crate::log::info;
use anyhow::{Context, Result};
use buddy_core::{Activity, Command, Settings, StateMsg};
use serde::Serialize;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tauri::{AppHandle, Manager, Monitor, PhysicalPosition, PhysicalSize, State, WebviewWindow, WebviewWindowBuilder};

/// The strip's height in standing heights: a tail raised in a bow reaches 1.23 above the ground, and
/// the paws nearest to the person come 0.08 below it.
const STRIP_HEIGHTS: f64 = 1.31;
/// The room under the ground line, in standing heights and pixels, as the page draws it
/// (`app/lib/frame.ts`).
const BELOW_GROUND: f64 = 0.042;
/// How often the displays are looked at: a monitor may come, go or change its scale, and a taskbar
/// may move, and none of the three platforms' windowing layers reports all of it.
const DISPLAY_POLL: Duration = Duration::from_secs(2);
/// Where the strip was last put, so that it moves only when the displays did.
static PLACED: Mutex<Option<Strip>> = Mutex::new(None);
/// Whether the overlay was prepared as a Wayland layer surface (Linux only).
#[cfg(target_os = "linux")]
static LAYER_SHELL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// How often the Windows interaction loop checks whether the pointer is over him.
#[cfg(not(target_os = "linux"))]
const POINTER_POLL: Duration = Duration::from_millis(50);

/// The body hit box in window-local CSS pixels: `(left, top, right, bottom)`, or `None` when
/// the dog is hidden or ducked. Shared by the Windows pointer test and the Linux input shape,
/// so both interaction paths agree.
pub fn hit_box(width_css: f64, height_css: f64, state: &StateMsg) -> Option<(f64, f64, f64, f64)> {
    if state.hidden || state.ducked || state.at_park || width_css <= 0.0 || height_css <= 0.0 {
        return None;
    }
    let body = (state.size_px * state.scale).max(24.0);
    let length = body * 1.35;
    let margin = length * 0.6;
    let center = margin + state.x_frac * (width_css - 2.0 * margin).max(1.0);
    let ground = height_css - 2.0 - BELOW_GROUND * body;
    let (top, half_width) = match state.activity {
        Activity::Sleep | Activity::Lie => (ground - body * 0.62, body * 0.72),
        Activity::Sit => (ground - body * 0.88, body * 0.62),
        _ => (ground - body * 1.08, body * 0.64),
    };
    Some((center - half_width, top, center + half_width, height_css))
}

/// Whether a pointer at `(cursor_x, cursor_y)` in physical screen coordinates is over the dog.
/// The window's top-left is `(window_x, window_y)` in the same coordinates; `scale` converts
/// physical pixels to the window's logical/CSS pixels. A hidden or ducked dog is never hit.
#[cfg(any(not(target_os = "linux"), test))]
#[allow(clippy::too_many_arguments)]
pub fn screen_hit(cursor_x: f64, cursor_y: f64, window_x: f64, window_y: f64, scale: f64, width_css: f64, height_css: f64, state: &StateMsg) -> bool {
    if scale <= 0.0 {
        return false;
    }
    let Some((left, top, right, bottom)) = hit_box(width_css, height_css, state) else {
        return false;
    };
    let local_x = (cursor_x - window_x) / scale;
    let local_y = (cursor_y - window_y) / scale;
    if local_x < 0.0 || local_y < 0.0 || local_x > width_css || local_y > height_css {
        return false;
    }
    local_x >= left && local_x <= right && local_y >= top && local_y <= bottom
}

/// The input region rectangle for the Linux GTK window, in widget-local pixels. While a drag
/// is active the whole strip accepts moves so a fast pointer cannot leave the shaped region;
/// otherwise only the body box does, and a hidden or ducked dog leaves a 1×1 empty region.
#[cfg(any(target_os = "linux", test))]
fn input_region(rect: Option<(f64, f64, f64, f64)>, width_css: f64, height_css: f64, dragging: bool) -> (i32, i32, i32, i32) {
    if dragging {
        return (0, 0, width_css.ceil().max(1.0) as i32, height_css.ceil().max(1.0) as i32);
    }
    let Some((left, top, right, bottom)) = rect else {
        return (0, 0, 1, 1);
    };
    let pad = 4.0;
    let x = (left - pad).max(0.0).floor() as i32;
    let y = (top - pad).max(0.0).floor() as i32;
    let w = ((right - left) + 2.0 * pad).ceil().max(1.0) as i32;
    let h = ((bottom - top) + 2.0 * pad).ceil().max(1.0) as i32;
    (x, y, w, h)
}

/// Keeps the overlay click-through everywhere except over the dog.
///
/// On Linux the window's own input shape is a rectangle around the rendered body (GTK input
/// shapes work on both X11 and Wayland): pointer events arrive only inside that region and the
/// rest of the strip stays click-through, without needing a global pointer position — which
/// Wayland does not expose. On Windows, and any platform without GTK shapes, the pointer is
/// polled and ignore-cursor-events toggled over the same hit box.
pub async fn interaction_loop(app: AppHandle) {
    #[cfg(target_os = "linux")]
    {
        let mut last_region: Option<(i32, i32, i32, i32)> = None;
        loop {
            tokio::time::sleep(Duration::from_millis(80)).await;
            let Some(window) = app.get_webview_window("overlay") else {
                last_region = None;
                continue;
            };
            let state = Arc::clone(app.state::<Arc<AppState>>().inner());
            let status = state.life.status();
            let Ok(size) = window.inner_size() else { continue };
            let scale = window.scale_factor().unwrap_or(1.0);
            let width_css = f64::from(size.width) / scale;
            let height_css = f64::from(size.height) / scale;
            let rect = hit_box(width_css, height_css, &status.state);
            let region = input_region(rect, width_css, height_css, status.state.being_dragged);
            if last_region == Some(region) {
                continue;
            }
            let was_empty = last_region.is_none_or(|r| r.2 <= 1 && r.3 <= 1);
            let now_empty = region.2 <= 1 && region.3 <= 1;
            if was_empty != now_empty {
                info!(
                    "overlay input region {} at {:?} (window {}x{} css, scale {})",
                    if now_empty { "empty" } else { "dog" },
                    region,
                    width_css,
                    height_css,
                    scale
                );
            }
            last_region = Some(region);
            let (x, y, w, h) = region;
            let target = window.clone();
            let _ = window.run_on_main_thread(move || {
                use gtk::prelude::WidgetExt;
                if let Ok(gtk_window) = target.gtk_window() {
                    let area = gtk::cairo::RectangleInt::new(x, y, w, h);
                    let clip = gtk::cairo::Region::create_rectangle(&area);
                    gtk_window.input_shape_combine_region(Some(&clip));
                }
            });
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut ignoring = true;
        loop {
            tokio::time::sleep(POINTER_POLL).await;
            let Some(window) = app.get_webview_window("overlay") else {
                ignoring = true;
                continue;
            };
            let state = Arc::clone(app.state::<Arc<AppState>>().inner());
            let status = state.life.status();
            let over = (|| -> Option<bool> {
                let position = window.outer_position().ok()?;
                let scale = window.scale_factor().ok()?;
                let size = window.inner_size().ok()?;
                let cursor = window.cursor_position().ok()?;
                Some(screen_hit(
                    cursor.x,
                    cursor.y,
                    f64::from(position.x),
                    f64::from(position.y),
                    scale,
                    f64::from(size.width) / scale,
                    f64::from(size.height) / scale,
                    &status.state,
                ))
            })()
            .unwrap_or(false);
            let want_ignore = !over;
            if want_ignore != ignoring && window.set_ignore_cursor_events(want_ignore).is_ok() {
                ignoring = want_ignore;
            }
        }
    }
}

/// A click on the desktop dog: the same pet action as the Home page and the tray. A single
/// pet while a pet-to-talk window is open cancels the window first (D-064).
#[tauri::command]
pub fn overlay_pet(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), CmdError> {
    info!("overlay pet");
    if state.senses.pet_talk_open() {
        state.senses.cancel_pet_talk();
        crate::life::pet_talk_listening(&app, 0.0);
    }
    state.life.apply(&app, Command::Pet);
    Ok(())
}

/// A double pet on the desktop dog opens (or cancels) the one-utterance pet-to-talk window.
/// A refusal is one plain line in the panel's notices (D-064).
#[tauri::command]
pub fn overlay_listen(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), CmdError> {
    info!("overlay listen");
    crate::pet_talk::request(&state, &app);
    Ok(())
}

/// Moves him with the pointer while dragging; the value is his position on the strip (0..1).
#[tauri::command]
pub fn overlay_drag(app: AppHandle, state: State<'_, Arc<AppState>>, x_frac: f64) -> Result<(), CmdError> {
    if !x_frac.is_finite() {
        return Err(CmdError::new("invalid_request"));
    }
    state.life.apply(&app, Command::DragTo { x_frac: x_frac.clamp(0.0, 1.0) });
    Ok(())
}

/// Opens the desktop dog's right-click menu at the pointer.
#[tauri::command]
pub fn overlay_context_menu(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), CmdError> {
    let window = app.get_webview_window("overlay").ok_or_else(|| CmdError::new("internal"))?;
    let menu = crate::tray::context_menu(&app, &state).map_err(|error| {
        crate::log::warning!("could not build the dog menu: {error}");
        CmdError::new("internal")
    })?;
    window.popup_menu(&menu).map_err(|error| {
        crate::log::warning!("could not open the dog menu: {error}");
        CmdError::new("internal")
    })
}

/// Ends a drag on the desktop, letting him settle where he was put.
#[tauri::command]
pub fn overlay_drop(app: AppHandle, state: State<'_, Arc<AppState>>) -> Result<(), CmdError> {
    state.life.apply(&app, Command::DragEnd);
    Ok(())
}

/// Whether the desktop dog exists this run (D-039). The setting is the only input; it is
/// read at launch, so a change takes effect on the next start.
pub fn wanted(settings: &Settings) -> bool {
    settings.show_desktop_dog
}

/// Builds the overlay window from its `tauri.conf.json` entry and places it. The entry has
/// `"create": false`, so Tauri does not build it at startup; when the desktop dog is off
/// this is never called and no window, page or drawing loop exists at all.
pub fn spawn(app: &AppHandle) -> Result<()> {
    if app.get_webview_window("overlay").is_some() {
        return place_inner(app, false);
    }
    let config = app.config().app.windows.iter().find(|w| w.label == "overlay").cloned().context("the overlay window is not configured")?;
    let builder = WebviewWindowBuilder::from_config(app, &config).context("the overlay window could not be created")?;
    let window = builder.build().context("the overlay window could not be created")?;
    let layer = {
        #[cfg(target_os = "linux")]
        {
            let active = layer_shell::prepare(&window);
            if active {
                LAYER_SHELL.store(true, std::sync::atomic::Ordering::Relaxed);
                info!("overlay uses Wayland layer-shell placement");
            }
            active
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &window;
            false
        }
    };
    place_inner(app, layer)
}

/// Removes the overlay window (the settings switch turned the desktop dog off).
pub fn remove(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("overlay") {
        let _ = window.destroy();
    }
}

/// A monitor as the Settings page chooses from. `id` is stable across polls and launches:
/// its platform name, or its work-area geometry when the platform gives no name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MonitorOption {
    pub id: String,
    pub name: Option<String>,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct Screen {
    id: String,
    name: Option<String>,
    /// Work area: the monitor minus taskbars and docks.
    position: PhysicalPosition<i32>,
    size: PhysicalSize<u32>,
    /// The full monitor output; used for layer-shell margins.
    output_position: PhysicalPosition<i32>,
    output_size: PhysicalSize<u32>,
    scale: f64,
    primary: bool,
}

/// How far the work area sits inside the monitor output: left, right and bottom insets. A
/// layer-shell surface anchored to the output edges uses these as margins to stay above a
/// taskbar or beside a dock.
#[cfg(any(target_os = "linux", test))]
fn layer_margins(screen: &Screen) -> (i32, i32, i32) {
    let left = (screen.position.x - screen.output_position.x).max(0);
    let right = (screen.output_position.x + i32::try_from(screen.output_size.width).unwrap_or(i32::MAX)
        - (screen.position.x + i32::try_from(screen.size.width).unwrap_or(i32::MAX)))
    .max(0);
    let bottom = (screen.output_position.y + i32::try_from(screen.output_size.height).unwrap_or(i32::MAX)
        - (screen.position.y + i32::try_from(screen.size.height).unwrap_or(i32::MAX)))
    .max(0);
    (left, right, bottom)
}

fn monitor_name(monitor: &Monitor) -> Option<String> {
    monitor.name().filter(|name| !name.is_empty()).cloned()
}

fn monitor_id(monitor: &Monitor) -> String {
    if let Some(name) = monitor_name(monitor) {
        return format!("name:{name}");
    }
    let area = monitor.work_area();
    format!("area:{}x{}@{},{}", area.size.width, area.size.height, area.position.x, area.position.y)
}

fn screen_from(monitor: &Monitor, primary: bool) -> Screen {
    let area = monitor.work_area();
    Screen {
        id: monitor_id(monitor),
        name: monitor_name(monitor),
        position: area.position,
        size: area.size,
        output_position: *monitor.position(),
        output_size: *monitor.size(),
        scale: monitor.scale_factor(),
        primary,
    }
}

/// The monitors the app can see, with the effective main screen marked. Wayland names no
/// primary monitor, so the current one (or the first) stands in as before.
fn screens(app: &AppHandle, window: Option<&WebviewWindow>) -> Vec<Screen> {
    let primary_monitor = app.primary_monitor().ok().flatten().or_else(|| window.and_then(|window| window.current_monitor().ok().flatten()));
    let primary_id = primary_monitor.as_ref().map(monitor_id);
    let mut monitors = app.available_monitors().unwrap_or_default();
    if monitors.is_empty()
        && let Some(primary) = &primary_monitor
    {
        monitors.push(primary.clone());
    }
    let mut list: Vec<Screen> = monitors
        .iter()
        .map(|monitor| {
            let id = monitor_id(monitor);
            let primary = primary_id.as_deref().is_some_and(|wanted| wanted == id);
            screen_from(monitor, primary)
        })
        .collect();
    if let Some(primary) = &primary_monitor
        && !list.iter().any(|screen| Some(screen.id.as_str()) == primary_id.as_deref())
    {
        list.push(screen_from(primary, true));
    }
    list
}

/// The monitor the person picked, else the main screen, else the first one available. A
/// chosen monitor that is gone falls back instead of failing, so unplugging it never breaks him.
fn choose_screen<'a>(screens: &'a [Screen], wanted: &str) -> Option<&'a Screen> {
    if !wanted.is_empty()
        && let Some(chosen) = screens.iter().find(|screen| screen.id == wanted)
    {
        return Some(chosen);
    }
    screens.iter().find(|screen| screen.primary).or_else(|| screens.first())
}

/// The monitors the Settings page offers, in platform order.
pub fn monitor_options(app: &AppHandle, window: Option<&WebviewWindow>) -> Vec<MonitorOption> {
    screens(app, window)
        .into_iter()
        .map(|screen| MonitorOption {
            id: screen.id,
            name: screen.name,
            width: screen.size.width,
            height: screen.size.height,
            primary: screen.primary,
        })
        .collect()
}

/// Wayland placement through the layer-shell protocol, where the compositor supports it.
/// GNOME does not implement zwlr_layer_shell_v1, so it falls back to the compositor's own
/// placement; X11 and Windows are unaffected. The C library is linked only on Linux.
#[cfg(target_os = "linux")]
mod layer_shell {
    use super::{Screen, WebviewWindow, layer_margins};
    use gtk::glib::object::ObjectType as _;
    use std::ffi::{CString, c_char, c_int, c_void};

    const LAYER_TOP: c_int = 2;
    const EDGE_LEFT: c_int = 0;
    const EDGE_RIGHT: c_int = 1;
    const EDGE_BOTTOM: c_int = 3;
    const KEYBOARD_NONE: c_int = 0;

    #[link(name = "gtk-layer-shell")]
    unsafe extern "C" {
        fn gtk_layer_is_supported() -> c_int;
        fn gtk_layer_is_layer_window(window: *mut c_void) -> c_int;
        fn gtk_layer_init_for_window(window: *mut c_void);
        fn gtk_layer_set_namespace(window: *mut c_void, name_space: *const c_char);
        fn gtk_layer_set_layer(window: *mut c_void, layer: c_int);
        fn gtk_layer_set_monitor(window: *mut c_void, monitor: *mut c_void);
        fn gtk_layer_set_anchor(window: *mut c_void, edge: c_int, anchor: c_int);
        fn gtk_layer_set_margin(window: *mut c_void, edge: c_int, margin: c_int);
        fn gtk_layer_set_exclusive_zone(window: *mut c_void, zone: c_int);
        fn gtk_layer_set_keyboard_mode(window: *mut c_void, mode: c_int);
    }

    /// Turns the overlay into a layer surface before it is realized, when the running Wayland
    /// compositor speaks the protocol. Returns whether layer-shell placement is active.
    pub fn prepare(window: &WebviewWindow) -> bool {
        if unsafe { gtk_layer_is_supported() } == 0 {
            return false;
        }
        let Ok(gtk_window) = window.gtk_window() else { return false };
        let raw = gtk_window.as_ptr() as *mut c_void;
        unsafe {
            if gtk_layer_is_layer_window(raw) == 0 {
                gtk_layer_init_for_window(raw);
            }
            let namespace = CString::new("golden-retriever").expect("a static C string");
            gtk_layer_set_namespace(raw, namespace.as_ptr());
            gtk_layer_set_layer(raw, LAYER_TOP);
            gtk_layer_set_keyboard_mode(raw, KEYBOARD_NONE);
            // The dog is decorative: he never reserves space or changes the work area.
            gtk_layer_set_exclusive_zone(raw, 0);
        }
        true
    }

    /// Anchors the layer surface along the bottom of the chosen monitor's work area. Called on
    /// the main thread, before the first show when possible and again on every display change.
    pub fn configure(window: &WebviewWindow, screen: &Screen) {
        let Ok(gtk_window) = window.gtk_window() else { return };
        let raw = gtk_window.as_ptr() as *mut c_void;
        if unsafe { gtk_layer_is_layer_window(raw) } == 0 {
            return;
        }
        let monitor = matching_monitor(&gtk_window, screen);
        let (left, right, bottom) = layer_margins(screen);
        unsafe {
            gtk_layer_set_anchor(raw, EDGE_LEFT, 1);
            gtk_layer_set_anchor(raw, EDGE_RIGHT, 1);
            gtk_layer_set_anchor(raw, EDGE_BOTTOM, 1);
            gtk_layer_set_margin(raw, EDGE_LEFT, left);
            gtk_layer_set_margin(raw, EDGE_RIGHT, right);
            gtk_layer_set_margin(raw, EDGE_BOTTOM, bottom);
            if let Some(monitor) = monitor {
                gtk_layer_set_monitor(raw, monitor.as_ptr() as *mut c_void);
            }
        }
    }

    /// The GDK monitor whose physical output geometry matches the chosen screen. GDK reports
    /// application pixels, so its geometry is scaled before comparing with Tauri's physical
    /// monitor rectangle. Falls back to the primary monitor when the chosen screen is primary
    /// and the match was not exact.
    fn matching_monitor(gtk_window: &gtk::ApplicationWindow, screen: &Screen) -> Option<gtk::gdk::Monitor> {
        use gtk::gdk::prelude::MonitorExt;
        use gtk::prelude::WidgetExt;
        let display = gtk_window.display();
        let near = |a: f64, b: i32| (a - f64::from(b)).abs() <= 8.0;
        let mut primary: Option<gtk::gdk::Monitor> = None;
        for index in 0..display.n_monitors() {
            let Some(monitor) = display.monitor(index) else { continue };
            if monitor.is_primary() {
                primary = Some(monitor.clone());
            }
            let geometry = monitor.geometry();
            let scale = f64::from(monitor.scale_factor().max(1));
            if near(f64::from(geometry.x()) * scale, screen.output_position.x)
                && near(f64::from(geometry.y()) * scale, screen.output_position.y)
                && near(f64::from(geometry.width()) * scale, i32::try_from(screen.output_size.width).unwrap_or(i32::MAX))
                && near(f64::from(geometry.height()) * scale, i32::try_from(screen.output_size.height).unwrap_or(i32::MAX))
            {
                return Some(monitor);
            }
        }
        if screen.primary {
            return primary.or_else(|| display.primary_monitor());
        }
        None
    }
}

/// The strip in physical screen pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Strip {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    scale: f64,
}

impl Strip {
    /// Along the bottom of a work area, high enough for him and never higher than the screen.
    fn along(position: PhysicalPosition<i32>, size: PhysicalSize<u32>, scale: f64, size_px: f64) -> Self {
        let height = ((size_px * STRIP_HEIGHTS * scale).round() as u32).min(size.height);
        let y = position.y + i32::try_from(size.height - height).unwrap_or(0);
        Self { x: position.x, y, width: size.width, height, scale }
    }
}

/// Follows the displays for as long as the app runs: he stays at the bottom of the primary screen
/// when a monitor is plugged in or out, turned, rescaled, or its taskbar moves.
pub async fn follow_displays(app: AppHandle) {
    loop {
        tokio::time::sleep(DISPLAY_POLL).await;
        let Some(window) = app.get_webview_window("overlay") else {
            continue;
        };
        // For a moment while the displays change there may be none; the next look finds them.
        let Ok((strip, _screen)) = wanted_strip(&app, &window) else { continue };
        if *PLACED.lock().unwrap_or_else(PoisonError::into_inner) == Some(strip) {
            continue;
        }
        info!("the displays changed; placing the overlay again");
        if let Err(e) = place(&app) {
            crate::log::warning!("the overlay could not be placed again: {e:#}");
        }
    }
}

fn wanted_strip(app: &AppHandle, window: &WebviewWindow) -> Result<(Strip, Screen)> {
    let list = screens(app, Some(window));
    let wanted = app.state::<Arc<AppState>>().life.settings().dog_monitor;
    let screen = choose_screen(&list, &wanted).context("no monitor to live on")?.clone();
    let size_px = app.state::<Arc<AppState>>().life.status().state.size_px;
    let strip = Strip::along(screen.position, screen.size, screen.scale, size_px);
    Ok((strip, screen))
}

pub fn place(app: &AppHandle) -> Result<()> {
    place_inner(app, false)
}

fn place_inner(app: &AppHandle, layer_ready: bool) -> Result<()> {
    let state = Arc::clone(app.state::<Arc<AppState>>().inner());
    let window = app.get_webview_window("overlay").context("the overlay window is missing")?;
    let (strip, screen) = wanted_strip(app, &window)?;
    // Remembered before the attempt: one that fails is logged once, not every two seconds.
    *PLACED.lock().unwrap_or_else(PoisonError::into_inner) = Some(strip);
    // On Wayland a non-resizable toplevel carries fixed min/max hints, so the compositor
    // ignores set_size; lift them for the placement, then restore the fixed strip size.
    let _ = window.set_resizable(true);
    window.set_size(PhysicalSize::new(strip.width, strip.height))?;
    #[cfg(target_os = "linux")]
    let position_set = !LAYER_SHELL.load(std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(target_os = "linux"))]
    let position_set = true;
    if position_set {
        window.set_position(PhysicalPosition::new(strip.x, strip.y))?;
    }
    let _ = window.set_resizable(false);
    // Layer-shell placement is on the main thread; the direct path is for the first build,
    // before the window is shown, and every later display change schedules it.
    #[cfg(target_os = "linux")]
    {
        if layer_ready {
            layer_shell::configure(&window, &screen);
        } else {
            let layer_window = window.clone();
            let layer_screen = screen.clone();
            let _ = window.run_on_main_thread(move || layer_shell::configure(&layer_window, &layer_screen));
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (layer_ready, &screen);
    }
    // Shown first: on Linux a window that was never shown has no surface to make
    // click-through, and the windowing layer panics (found by the smoke run).
    window.show()?;
    window.set_ignore_cursor_events(true)?;
    info!("overlay placed at ({}, {}) {}x{} scale {}", strip.x, strip.y, strip.width, strip.height, strip.scale);
    state.life.set_walk_width(f64::from(strip.width) / strip.scale);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // The only decision behind the overlay window is the setting; the new body is shown by
    // default (D-046) and an explicit false keeps him in the panel only.
    #[test]
    fn the_overlay_is_wanted_only_when_the_setting_is_on() {
        assert!(wanted(&Settings::default()), "shown by default (D-046)");
        assert!(!wanted(&Settings { show_desktop_dog: false, ..Settings::default() }), "the setting hides him");
    }

    #[test]
    fn the_strip_lies_along_the_bottom_of_whichever_screen_is_primary() {
        let at = |x, y, w, h, scale| Strip::along(PhysicalPosition::new(x, y), PhysicalSize::new(w, h), scale, 200.0);
        assert_eq!(at(0, 0, 1920, 1040, 1.0), Strip { x: 0, y: 778, width: 1920, height: 262, scale: 1.0 });
        // A second screen to the left and higher, at another scale.
        assert_eq!(at(-2560, -200, 2560, 1400, 1.5), Strip { x: -2560, y: 807, width: 2560, height: 393, scale: 1.5 });
        // A screen lower than he is tall holds what it can.
        assert_eq!(at(0, 0, 800, 200, 1.0), Strip { x: 0, y: 0, width: 800, height: 200, scale: 1.0 });
        // The taskbar growing is a change; the same screen is none.
        assert_ne!(at(0, 0, 1920, 1040, 1.0), at(0, 0, 1920, 1000, 1.0));
        assert_eq!(at(0, 0, 1920, 1040, 1.0), at(0, 0, 1920, 1040, 1.0));
    }

    #[test]
    fn the_chosen_monitor_wins_and_a_missing_one_falls_back_to_the_main_screen() {
        let screen = |id: &str, x: i32, primary: bool| Screen {
            id: id.into(),
            name: Some(id.trim_start_matches("name:").into()),
            position: PhysicalPosition::new(x, 0),
            size: PhysicalSize::new(1920, 1080),
            output_position: PhysicalPosition::new(x, 0),
            output_size: PhysicalSize::new(1920, 1080),
            scale: 1.0,
            primary,
        };
        let list = vec![screen("name:HDMI-1", 0, true), screen("name:DP-2", 1920, false)];
        assert_eq!(choose_screen(&list, "name:DP-2").expect("the chosen screen").id, "name:DP-2");
        assert_eq!(choose_screen(&list, "").expect("primary by default").id, "name:HDMI-1");
        assert_eq!(choose_screen(&list, "name:GONE").expect("a stale choice falls back").id, "name:HDMI-1");
        let no_primary = vec![screen("name:HDMI-1", 0, false), screen("name:DP-2", 1920, false)];
        assert_eq!(choose_screen(&no_primary, "").expect("first screen when Wayland names none primary").id, "name:HDMI-1");
        assert!(choose_screen(&[], "").is_none());
    }

    #[test]
    fn layer_shell_margins_keep_the_strip_inside_the_work_area() {
        let screen = |area: (i32, i32, u32, u32), output: (i32, i32, u32, u32)| Screen {
            id: "name:HDMI-1".into(),
            name: Some("HDMI-1".into()),
            position: PhysicalPosition::new(area.0, area.1),
            size: PhysicalSize::new(area.2, area.3),
            output_position: PhysicalPosition::new(output.0, output.1),
            output_size: PhysicalSize::new(output.2, output.3),
            scale: 1.0,
            primary: true,
        };
        // A bottom taskbar of 40 px and a left dock of 60 px.
        assert_eq!(layer_margins(&screen((60, 0, 1860, 1040), (0, 0, 1920, 1080))), (60, 0, 40));
        // A monitor to the right with no insets.
        assert_eq!(layer_margins(&screen((1920, 0, 2560, 1440), (1920, 0, 2560, 1440))), (0, 0, 0));
    }

    fn state(activity: Activity, x_frac: f64) -> StateMsg {
        let mut s = StateMsg {
            name: "Rex".into(),
            activity,
            variant: 0,
            intensity: 0.0,
            started: 0.0,
            planned_secs: 0.0,
            seed: 1,
            x_frac,
            speed_px: 0.0,
            facing: 1,
            hidden: false,
            privacy: false,
            quiet: false,
            growth: 1.0,
            scale: 1.0,
            stage: buddy_core::Stage::Mature,
            age_days: 100.0,
            size_px: 200.0,
            valence: 0.0,
            arousal: 0.0,
            sleepiness: 0.0,
            confusion: 0.0,
            being_dragged: false,
            ducked: false,
            user_here: true,
            food_out: false,
            water_out: false,
            at_park: false,
            load: 0.0,
        };
        s.x_frac = x_frac;
        s
    }

    #[test]
    fn the_hit_box_follows_the_dog_and_stays_click_through_around_it() {
        let s = state(Activity::Stand, 0.5);
        let width = 1000.0;
        let height = 300.0;
        // At x_frac 0.5 the body is centred at 500 CSS px, standing on the ground at 289.6.
        assert!(screen_hit(500.0, 200.0, 0.0, 0.0, 1.0, width, height, &s));
        assert!(!screen_hit(20.0, 200.0, 0.0, 0.0, 1.0, width, height, &s), "far to the side is click-through");
        assert!(!screen_hit(500.0, 20.0, 0.0, 0.0, 1.0, width, height, &s), "above his head is click-through");
        // The same window at 2x display scale uses physical pointer coordinates.
        assert!(screen_hit(1000.0, 400.0, 0.0, 0.0, 2.0, width, height, &s));
        assert!(!screen_hit(1700.0, 400.0, 0.0, 0.0, 2.0, width, height, &s));
        // A hidden or ducked dog never takes a click.
        let mut hidden = state(Activity::Stand, 0.5);
        hidden.hidden = true;
        assert!(!screen_hit(500.0, 200.0, 0.0, 0.0, 1.0, width, height, &hidden));
        let mut ducked = state(Activity::Stand, 0.5);
        ducked.ducked = true;
        assert!(!screen_hit(500.0, 200.0, 0.0, 0.0, 1.0, width, height, &ducked));
        let mut at_park = state(Activity::Stand, 0.5);
        at_park.at_park = true;
        assert!(!screen_hit(500.0, 200.0, 0.0, 0.0, 1.0, width, height, &at_park), "a dog at the park takes no click");
        // A lying dog's transparent upper frame is not hit, but his body near the ground is.
        let lying = state(Activity::Lie, 0.5);
        assert!(!screen_hit(500.0, 150.0, 0.0, 0.0, 1.0, width, height, &lying));
        assert!(screen_hit(500.0, 270.0, 0.0, 0.0, 1.0, width, height, &lying));
        // The box moves with his x_frac.
        let left = state(Activity::Stand, 0.1);
        assert!(screen_hit(150.0, 200.0, 0.0, 0.0, 1.0, width, height, &left));
        assert!(!screen_hit(500.0, 200.0, 0.0, 0.0, 1.0, width, height, &left));
    }

    #[test]
    fn the_input_region_is_the_body_box_or_empty_and_full_while_dragging() {
        let s = state(Activity::Stand, 0.5);
        let (left, top, right, bottom) = hit_box(1000.0, 300.0, &s).unwrap();
        let (x, y, w, h) = input_region(Some((left, top, right, bottom)), 1000.0, 300.0, false);
        assert!(x >= 0 && y >= 0 && w > 0 && h > 0);
        assert!(f64::from(x) <= left && f64::from(y) <= top);
        assert!(f64::from(x + w) >= right && f64::from(y + h) >= bottom);
        assert_eq!(input_region(None, 1000.0, 300.0, false), (0, 0, 1, 1), "hidden/ducked leaves a click-through 1x1 region");
        assert_eq!(input_region(Some((left, top, right, bottom)), 1000.0, 300.0, true), (0, 0, 1000, 300), "a drag keeps events even at the edge");
    }
}
