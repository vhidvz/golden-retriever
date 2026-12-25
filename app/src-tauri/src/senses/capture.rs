//! Screen, window and camera capture, all local and in-memory.
//!
//! Screen and window information come from xcap (DXGI/GDI on Windows, X11/Wayland on Linux);
//! camera frames come from nokhwa (Media Foundation on Windows, V4L2 on Linux). Frames are
//! scaled and JPEG-encoded in memory for the vision model and dropped with their buffer; no
//! capture is ever written to disk.

use base64::Engine;
use image::{DynamicImage, RgbaImage};

/// A screen capture prepared for the vision model. `screen_*` are the real screen pixels the
/// model's image coordinates are mapped back to; `image_*` are the scaled JPEG dimensions.
#[derive(Clone, Debug)]
pub struct ScreenFrame {
    pub jpeg_base64: String,
    pub image_width: u32,
    pub image_height: u32,
    pub screen_width: u32,
    pub screen_height: u32,
}

/// One camera frame prepared for the vision model.
#[derive(Clone, Debug)]
pub struct CameraFrame {
    pub jpeg_base64: String,
    pub width: u32,
    pub height: u32,
}

/// The focused window, as the safety classifier sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Foreground {
    pub app: String,
    pub title: String,
}

/// The scaled dimensions of an image within the given box, never upscaling.
fn fitted(width: u32, height: u32, max_width: u32, max_height: u32) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (0, 0);
    }
    let scale = (f64::from(max_width) / f64::from(width)).min(f64::from(max_height) / f64::from(height)).min(1.0);
    (((f64::from(width) * scale).round() as u32).max(1), ((f64::from(height) * scale).round() as u32).max(1))
}

fn encode_rgba(image: RgbaImage, max_width: u32, max_height: u32) -> Result<(String, u32, u32), String> {
    let (width, height) = (image.width(), image.height());
    if width == 0 || height == 0 {
        return Err("the capture is empty".into());
    }
    let (new_width, new_height) = fitted(width, height, max_width, max_height);
    let resized = if (new_width, new_height) == (width, height) {
        image
    } else {
        image::imageops::resize(&image, new_width, new_height, image::imageops::FilterType::Triangle)
    };
    let rgb = DynamicImage::ImageRgba8(resized).to_rgb8();
    let mut bytes = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 72);
    encoder.encode_image(&DynamicImage::ImageRgb8(rgb)).map_err(|e| format!("could not encode the frame: {e}"))?;
    Ok((base64::engine::general_purpose::STANDARD.encode(&bytes), new_width, new_height))
}

/// Captures the primary monitor (or the first monitor xcap lists) and prepares a scaled JPEG.
pub fn capture_screen() -> Result<ScreenFrame, String> {
    let monitors = xcap::Monitor::all().map_err(|e| format!("screen capture unavailable: {e}"))?;
    let monitor = monitors
        .iter()
        .find(|monitor| monitor.is_primary().unwrap_or(false))
        .or_else(|| monitors.first())
        .ok_or_else(|| "no display was found".to_string())?;
    let screen_width = monitor.width().map_err(|e| format!("screen size unavailable: {e}"))?;
    let screen_height = monitor.height().map_err(|e| format!("screen size unavailable: {e}"))?;
    let image = monitor.capture_image().map_err(|e| format!("screen capture failed: {e}"))?;
    let (jpeg_base64, image_width, image_height) = encode_rgba(image, 1280, 720)?;
    Ok(ScreenFrame {
        jpeg_base64,
        image_width,
        image_height,
        screen_width: screen_width.max(image_width),
        screen_height: screen_height.max(image_height),
    })
}

/// Whether a screen can be captured right now. Cheap enough for a state read; it lists displays
/// without grabbing a frame.
pub fn screen_available() -> bool {
    xcap::Monitor::all().map(|monitors| !monitors.is_empty()).unwrap_or(false)
}

/// Captures one frame from the first camera and prepares a scaled JPEG for the vision model.
/// The camera is opened for this look and dropped (stopped) before returning.
pub fn capture_camera() -> Result<CameraFrame, String> {
    use nokhwa::Camera;
    use nokhwa::pixel_format::RgbFormat;
    use nokhwa::utils::{ApiBackend, CameraIndex, RequestedFormat, RequestedFormatType};
    let devices = nokhwa::query(ApiBackend::Auto).map_err(|e| format!("camera unavailable: {e}"))?;
    if devices.is_empty() {
        return Err("no camera was found".into());
    }
    let requested = RequestedFormat::new::<RgbFormat>(RequestedFormatType::AbsoluteHighestFrameRate);
    let mut camera = Camera::new(CameraIndex::Index(0), requested).map_err(|e| format!("camera unavailable: {e}"))?;
    camera.open_stream().map_err(|e| format!("camera could not start: {e}"))?;
    // A short settle gives UVC cameras a frame after opening; the stream is closed right after.
    std::thread::sleep(std::time::Duration::from_millis(120));
    let frame = camera.frame().map_err(|e| format!("camera capture failed: {e}"))?;
    let rgb = frame.decode_image::<RgbFormat>().map_err(|e| format!("camera frame could not be decoded: {e}"))?;
    let rgba =
        DynamicImage::ImageRgb8(image::RgbImage::from_raw(rgb.width(), rgb.height(), rgb.into_raw()).ok_or_else(|| "bad camera frame".to_string())?)
            .to_rgba8();
    let (jpeg_base64, width, height) = encode_rgba(rgba, 640, 480)?;
    Ok(CameraFrame { jpeg_base64, width, height })
}

/// Captures one camera frame and reduces it to the tiny luminance grid used for movement-only
/// presence. No frame is encoded, stored or returned; the camera stream is closed before this
/// returns.
pub fn capture_camera_grid() -> Result<Vec<f32>, String> {
    use nokhwa::Camera;
    use nokhwa::pixel_format::RgbFormat;
    use nokhwa::utils::{ApiBackend, CameraIndex, RequestedFormat, RequestedFormatType};
    let devices = nokhwa::query(ApiBackend::Auto).map_err(|e| format!("camera unavailable: {e}"))?;
    if devices.is_empty() {
        return Err("no camera was found".into());
    }
    let requested = RequestedFormat::new::<RgbFormat>(RequestedFormatType::AbsoluteHighestFrameRate);
    let mut camera = Camera::new(CameraIndex::Index(0), requested).map_err(|e| format!("camera unavailable: {e}"))?;
    camera.open_stream().map_err(|e| format!("camera could not start: {e}"))?;
    std::thread::sleep(std::time::Duration::from_millis(120));
    let frame = camera.frame().map_err(|e| format!("camera capture failed: {e}"))?;
    let rgb = frame.decode_image::<RgbFormat>().map_err(|e| format!("camera frame could not be decoded: {e}"))?;
    let (width, height) = (rgb.width(), rgb.height());
    let grid = super::presence::luma_grid(rgb.as_raw(), width, height);
    drop(camera);
    Ok(grid)
}

/// Whether a camera is present. On Linux the V4L2 device nodes are checked directly: opening
/// every `/dev/video*` through the capture backend can stall for many seconds on a virtual or
/// busy device, which used to leave the Senses page loading. Windows asks the capture backend.
#[cfg(target_os = "linux")]
pub fn camera_available() -> bool {
    std::fs::read_dir("/dev").map(|entries| entries.flatten().any(|entry| entry.file_name().to_string_lossy().starts_with("video"))).unwrap_or(false)
}

#[cfg(not(target_os = "linux"))]
pub fn camera_available() -> bool {
    use nokhwa::utils::ApiBackend;
    nokhwa::query(ApiBackend::Auto).map(|devices| !devices.is_empty()).unwrap_or(false)
}

/// Filters one focused-window sample: our own process and blank names are not a user app.
pub fn pick_focused(app: &str, pid: u32, own_pid: u32) -> Option<String> {
    if pid == own_pid {
        return None;
    }
    let app = app.trim();
    (!app.is_empty()).then(|| app.to_string())
}

/// A rectangular window or monitor in the display's coordinate space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Whether a focused window covers its monitor like a full-screen application. A maximized
/// window leaves the panel or taskbar visible, so its height is smaller and it does not cover
/// the monitor; a full-screen window does. The two-pixel tolerance absorbs border rounding.
pub fn covers_monitor(window: Bounds, monitor: Bounds) -> bool {
    const TOLERANCE: i64 = 2;
    if monitor.width == 0 || monitor.height == 0 {
        return false;
    }
    let left = i64::from(window.x) - i64::from(monitor.x);
    let top = i64::from(window.y) - i64::from(monitor.y);
    let right = i64::from(window.x) + i64::from(window.width) - (i64::from(monitor.x) + i64::from(monitor.width));
    let bottom = i64::from(window.y) + i64::from(window.height) - (i64::from(monitor.y) + i64::from(monitor.height));
    left.abs() <= TOLERANCE && top.abs() <= TOLERANCE && right.abs() <= TOLERANCE && bottom.abs() <= TOLERANCE
}

/// Whether the focused application window is full-screen on its monitor. `None` when there is
/// no display information to read; never a guessed reading.
pub fn fullscreen() -> Option<bool> {
    let windows = xcap::Window::all().ok()?;
    if windows.is_empty() {
        return None;
    }
    for window in windows {
        if !window.is_focused().unwrap_or(false) || window.is_minimized().unwrap_or(false) {
            continue;
        }
        let pid = window.pid().unwrap_or(0);
        if pid == std::process::id() {
            return Some(false);
        }
        let (Ok(x), Ok(y), Ok(width), Ok(height)) = (window.x(), window.y(), window.width(), window.height()) else {
            return None;
        };
        let Ok(monitor) = window.current_monitor() else {
            return None;
        };
        let (Ok(mx), Ok(my), Ok(mw), Ok(mh)) = (monitor.x(), monitor.y(), monitor.width(), monitor.height()) else {
            return None;
        };
        return Some(covers_monitor(Bounds { x, y, width, height }, Bounds { x: mx, y: my, width: mw, height: mh }));
    }
    Some(false)
}

/// Compositor-specific active-window readers for Wayland-native Linux sessions (OQ-31).
///
/// Only the compositor's own IPC socket is read, never an external command, a title or window
/// content. Sway/wlroots speaks i3-ipc (`GET_TREE`); Hyprland answers `activewindow` on its
/// instance socket. KDE/KWin and GNOME expose no small, standard active-window API without a
/// separate extension or helper tool, so they return `None` and the AT-SPI fallback remains.
#[cfg(target_os = "linux")]
mod compositor {
    use std::io::{Read, Write};
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    /// A slow or wedged compositor socket must never stall the focus loop.
    const IO_TIMEOUT: Duration = Duration::from_millis(250);
    /// Bound what one socket reply can allocate; a tree is far smaller than this.
    const MAX_REPLY: usize = 8 * 1024 * 1024;

    /// i3-ipc `GET_TREE` message type.
    const I3_GET_TREE: u32 = 4;

    fn with_timeouts(stream: UnixStream) -> Option<UnixStream> {
        stream.set_read_timeout(Some(IO_TIMEOUT)).ok()?;
        stream.set_write_timeout(Some(IO_TIMEOUT)).ok()?;
        Some(stream)
    }

    /// Reads the focused node from a Sway i3-ipc `GET_TREE` reply. The focused window's
    /// `app_id` wins; an XWayland window has a null `app_id`, so `window_properties.class` is
    /// the fallback. Node `name` is the window title and is deliberately never read.
    pub(super) fn parse_sway_focus(payload: &str) -> Option<(String, u32)> {
        let tree: serde_json::Value = serde_json::from_str(payload).ok()?;
        focused_node(&tree)
    }

    fn focused_node(node: &serde_json::Value) -> Option<(String, u32)> {
        if node.get("focused").and_then(serde_json::Value::as_bool) == Some(true) {
            let app_id = node.get("app_id").and_then(serde_json::Value::as_str).map(str::trim).filter(|app| !app.is_empty());
            let class = node
                .get("window_properties")
                .and_then(|properties| properties.get("class"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|class| !class.is_empty());
            if let Some(app) = app_id.or(class) {
                let pid = node.get("pid").and_then(serde_json::Value::as_u64).and_then(|pid| u32::try_from(pid).ok()).unwrap_or(0);
                return Some((app.to_string(), pid));
            }
        }
        for key in ["nodes", "floating_nodes"] {
            if let Some(children) = node.get(key).and_then(serde_json::Value::as_array) {
                for child in children {
                    if let Some(found) = focused_node(child) {
                        return Some(found);
                    }
                }
            }
        }
        None
    }

    fn read_i3_reply(stream: &mut UnixStream) -> Option<String> {
        let mut header = [0u8; 14];
        stream.read_exact(&mut header).ok()?;
        if &header[..6] != b"i3-ipc" {
            return None;
        }
        let length = u32::from_le_bytes(header[6..10].try_into().ok()?) as usize;
        let kind = u32::from_le_bytes(header[10..14].try_into().ok()?);
        if kind != I3_GET_TREE || length == 0 || length > MAX_REPLY {
            return None;
        }
        let mut payload = vec![0u8; length];
        stream.read_exact(&mut payload).ok()?;
        String::from_utf8(payload).ok()
    }

    pub(super) fn sway_focus_app() -> Option<(String, u32)> {
        let path = std::env::var_os("SWAYSOCK")?;
        if path.is_empty() {
            return None;
        }
        let mut stream = with_timeouts(UnixStream::connect(path).ok()?)?;
        let mut request = Vec::with_capacity(14);
        request.extend_from_slice(b"i3-ipc");
        request.extend_from_slice(&0u32.to_le_bytes());
        request.extend_from_slice(&I3_GET_TREE.to_le_bytes());
        stream.write_all(&request).ok()?;
        let payload = read_i3_reply(&mut stream)?;
        parse_sway_focus(&payload)
    }

    /// Parses the line-oriented `activewindow` reply from Hyprland's IPC socket. The window
    /// `title` and `initialTitle` lines are ignored; only the application's class and pid are
    /// read. `class` is preferred and `initialClass` is the fallback.
    pub(super) fn parse_hyprland_activewindow(reply: &str) -> Option<(String, u32)> {
        let mut class: Option<&str> = None;
        let mut initial_class: Option<&str> = None;
        let mut pid = 0u32;
        for line in reply.lines() {
            let Some((key, value)) = line.split_once(':') else { continue };
            let value = value.trim();
            match key.trim() {
                "class" if !value.is_empty() => class = Some(value),
                "initialClass" if !value.is_empty() => initial_class = Some(value),
                "pid" => pid = value.parse().unwrap_or(0),
                _ => {}
            }
        }
        Some((class.or(initial_class)?.to_string(), pid))
    }

    pub(super) fn hyprland_focus_app() -> Option<(String, u32)> {
        let signature = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
        if signature.trim().is_empty() || runtime.is_empty() {
            return None;
        }
        let path = std::path::PathBuf::from(runtime).join("hypr").join(&signature).join(".socket.sock");
        let mut stream = with_timeouts(UnixStream::connect(path).ok()?)?;
        stream.write_all(b"activewindow\n").ok()?;
        let _ = stream.shutdown(Shutdown::Write);
        let mut reply = Vec::new();
        stream.take((MAX_REPLY + 1) as u64).read_to_end(&mut reply).ok()?;
        if reply.len() > MAX_REPLY {
            return None;
        }
        parse_hyprland_activewindow(&String::from_utf8_lossy(&reply))
    }
}

/// Session-bus helper for GNOME Shell and KDE KWin: both small extensions send only the
/// focused application's class/name and pid to `org.goldenretriever.Focus.Update`. A GNOME
/// Shell extension and a KWin script are shipped as embedded installable helpers; the app
/// registers the bus name and remembers the last value in memory only. Unavailable when the
/// session bus or the helper is absent.
#[cfg(target_os = "linux")]
mod focus_helper {
    use super::pick_focused;
    use dbus::blocking::Connection;
    use dbus::message::{MatchRule, Message};
    use std::path::PathBuf;
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;

    const BUS_NAME: &str = "org.goldenretriever.Focus";
    const OBJECT_PATH: &str = "/org/goldenretriever/Focus";
    const INTERFACE: &str = "org.goldenretriever.Focus";
    const GNOME_UUID: &str = "golden-retriever-focus@vhidvz";
    const GNOME_METADATA: &str = include_str!("../../helpers/gnome-focus/metadata.json");
    const GNOME_EXTENSION: &str = include_str!("../../helpers/gnome-focus/extension.js");
    const KWIN_METADATA: &str = include_str!("../../helpers/kwin-focus/metadata.json");
    const KWIN_SCRIPT: &str = include_str!("../../helpers/kwin-focus/contents/code/main.js");

    static FOCUS: Mutex<Option<(String, u32)>> = Mutex::new(None);
    static STARTED: OnceLock<()> = OnceLock::new();

    fn start() {
        STARTED.get_or_init(|| {
            let _ = std::thread::Builder::new().name("gr-focus-helper".into()).spawn(|| {
                let Ok(conn) = Connection::new_session() else { return };
                if conn.request_name(BUS_NAME, false, false, true).is_err() {
                    return;
                }
                let rule = MatchRule::new_method_call().with_interface(INTERFACE).with_member("Update").with_path(OBJECT_PATH).static_clone();
                let registered = conn.add_match(rule, |args: (String, u32), conn: &Connection, msg: &Message| {
                    let (app, pid) = args;
                    if app.chars().count() <= 200 && !app.chars().any(char::is_control) {
                        *FOCUS.lock().unwrap_or_else(|p| p.into_inner()) = Some((app, pid));
                    }
                    if !msg.get_no_reply() {
                        let _ = conn.channel().send(msg.method_return());
                    }
                    true
                });
                if registered.is_err() {
                    return;
                }
                loop {
                    let _ = conn.process(Duration::from_millis(500));
                }
            });
        });
    }

    pub(super) fn current() -> Option<String> {
        start();
        let (app, pid) = FOCUS.lock().unwrap_or_else(|p| p.into_inner()).clone()?;
        pick_focused(&app, pid, std::process::id())
    }

    fn data_home() -> Result<PathBuf, &'static str> {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local").join("share")))
            .ok_or("no_data_home")
    }

    pub fn install(kind: &str) -> Result<String, &'static str> {
        let data = data_home()?;
        match kind {
            "gnome" => {
                let dir = data.join("gnome-shell").join("extensions").join(GNOME_UUID);
                std::fs::create_dir_all(&dir).map_err(|_| "install_failed")?;
                std::fs::write(dir.join("metadata.json"), GNOME_METADATA).map_err(|_| "install_failed")?;
                std::fs::write(dir.join("extension.js"), GNOME_EXTENSION).map_err(|_| "install_failed")?;
                let enabled = std::process::Command::new("gnome-extensions")
                    .args(["enable", GNOME_UUID])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|status| status.success());
                Ok(if enabled { "gnome_enabled" } else { "gnome_installed_enable_manually" }.into())
            }
            "kde" => {
                let dir = data.join("kwin").join("scripts").join("golden-retriever-focus");
                std::fs::create_dir_all(dir.join("contents").join("code")).map_err(|_| "install_failed")?;
                std::fs::write(dir.join("metadata.json"), KWIN_METADATA).map_err(|_| "install_failed")?;
                std::fs::write(dir.join("contents").join("code").join("main.js"), KWIN_SCRIPT).map_err(|_| "install_failed")?;
                let loaded = (|| -> Result<(), dbus::Error> {
                    let conn = Connection::new_session()?;
                    let proxy = conn.with_proxy("org.kde.KWin", "/Scripting", Duration::from_secs(2));
                    let (id,): (i32,) =
                        proxy.method_call("org.kde.KWin.Scripting", "loadScript", (dir.display().to_string(), "golden-retriever-focus"))?;
                    let _: () = proxy.method_call("org.kde.KWin.Scripting", "start", (id,))?;
                    Ok(())
                })();
                Ok(if loaded.is_ok() { "kde_enabled" } else { "kde_installed_enable_manually" }.into())
            }
            _ => Err("unknown_helper"),
        }
    }
}

/// Installs the small GNOME Shell extension or KWin script that forwards the focused
/// application name/pid over the session bus. The files are embedded in the app; the helper
/// never sends window titles or contents and only reports while the app is running.
pub fn install_focus_helper(kind: &str) -> Result<String, &'static str> {
    #[cfg(target_os = "linux")]
    {
        focus_helper::install(kind)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = kind;
        Err("unsupported_platform")
    }
}

/// The focused application's name from the Wayland compositor's IPC socket, when the session
/// exposes one (Sway/wlroots, then Hyprland), or from the small GNOME/KDE session-bus helper.
/// Returns `None` when no source is available. Own-process windows and blank names are
/// filtered exactly like the xcap path; titles and contents are never read.
pub fn compositor_focus_app() -> Option<String> {
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
    #[cfg(target_os = "linux")]
    {
        let (app, pid) =
            compositor::sway_focus_app().or_else(compositor::hyprland_focus_app).or_else(|| focus_helper::current().map(|app| (app, 0)))?;
        pick_focused(&app, pid, std::process::id())
    }
}

/// The focused application's name, never its title or contents.
///
/// On Linux this first reads the X11 `_NET_ACTIVE_WINDOW` and window's `WM_CLASS` through
/// `xcap`; when no X11/XWayland window is focused it falls back to the compositor's own IPC
/// socket (Sway, then Hyprland). A session with neither reports `None`.
pub fn focus_app() -> Option<String> {
    if let Ok(windows) = xcap::Window::all() {
        for window in windows {
            if !window.is_focused().unwrap_or(false) || window.is_minimized().unwrap_or(false) {
                continue;
            }
            let pid = window.pid().unwrap_or(0);
            let app = window.app_name().unwrap_or_default();
            if let Some(app) = pick_focused(&app, pid, std::process::id()) {
                return Some(app);
            }
        }
    }
    compositor_focus_app()
}

/// The focused window's application and title, or `None` when it cannot be determined.
pub fn foreground() -> Option<Foreground> {
    let windows = xcap::Window::all().ok()?;
    for window in windows {
        if !window.is_focused().unwrap_or(false) {
            continue;
        }
        if window.is_minimized().unwrap_or(false) {
            continue;
        }
        let app = window.app_name().unwrap_or_default();
        let title = window.title().unwrap_or_default();
        if app.trim().is_empty() && title.trim().is_empty() {
            continue;
        }
        return Some(Foreground { app: app.trim().to_string(), title: title.trim().to_string() });
    }
    None
}

/// Brings the named window back to the front, best effort (D-069). Finds the window by its
/// application and title, then uses the desktop's own activation path: `_NET_ACTIVE_WINDOW`
/// on Linux X11/XWayland (confirmed against the foreground window), `SetForegroundWindow`
/// on Windows from a real HWND found by `EnumWindows` (never reconstructed from a truncated
/// id). Minimized windows are included so the activation can restore them. An unknown window,
/// a Wayland-native session with no X11 windows or a refused activation reports
/// `focus_unavailable`, never a guess.
#[cfg(not(windows))]
pub fn focus_window(app: &str, title: &str) -> Result<(), String> {
    let windows = xcap::Window::all().map_err(|_| "focus_unavailable".to_string())?;
    let wanted_title = title.trim().to_lowercase();
    let mut best: Option<(u8, u32)> = None;
    for window in windows {
        let found_app = window.app_name().unwrap_or_default();
        if !super::accessibility::app_matches(app, &found_app) {
            continue;
        }
        let found_title = window.title().unwrap_or_default().to_lowercase();
        let score = if !wanted_title.is_empty() && found_title == wanted_title {
            3
        } else if !wanted_title.is_empty() && found_title.contains(&wanted_title) {
            2
        } else {
            1
        };
        if let Ok(id) = window.id()
            && best.is_none_or(|(known, _)| score > known)
        {
            best = Some((score, id));
        }
    }
    let (_, id) = best.ok_or_else(|| "focus_unavailable".to_string())?;
    focus_id(id, app, title)
}

#[cfg(target_os = "linux")]
fn focus_id(window: u32, app: &str, title: &str) -> Result<(), String> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ClientMessageEvent, ConnectionExt, EventMask};
    let (connection, screen) = x11rb::connect(None).map_err(|_| "focus_unavailable".to_string())?;
    let root = connection.setup().roots.get(screen).ok_or_else(|| "focus_unavailable".to_string())?.root;
    let atom = connection
        .intern_atom(false, b"_NET_ACTIVE_WINDOW")
        .map_err(|_| "focus_unavailable".to_string())?
        .reply()
        .map_err(|_| "focus_unavailable".to_string())?
        .atom;
    let event = ClientMessageEvent::new(32, window, atom, [1u32, x11rb::CURRENT_TIME, 0, 0, 0]);
    connection
        .send_event(false, root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, event)
        .map_err(|_| "focus_unavailable".to_string())?;
    connection.flush().map_err(|_| "focus_unavailable".to_string())?;
    // The window manager may ignore the request (focus-stealing prevention, a vanished
    // window): confirm the foreground really changed before claiming it came back.
    let wanted = title.trim().to_lowercase();
    for attempt in 0..10 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if let Some(found) = foreground() {
            let found_title = found.title.to_lowercase();
            let title_ok = wanted.is_empty() || found_title == wanted || found_title.contains(&wanted) || wanted.contains(&found_title);
            if super::accessibility::app_matches(app, &found.app) && title_ok {
                return Ok(());
            }
        }
    }
    Err("focus_unavailable".into())
}

#[cfg(not(any(target_os = "linux", windows)))]
fn focus_id(_window: u32, _app: &str, _title: &str) -> Result<(), String> {
    Err("focus_unavailable".into())
}

#[cfg(windows)]
pub fn focus_window(app: &str, title: &str) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SW_RESTORE, SetForegroundWindow,
        ShowWindow,
    };
    struct Search<'a> {
        app: &'a str,
        title: &'a str,
        best: Option<(u8, HWND)>,
    }
    unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> i32 {
        let search = unsafe { &mut *(lparam as *mut Search<'_>) };
        if unsafe { IsWindowVisible(hwnd) } == 0 {
            return 1;
        }
        let length = unsafe { GetWindowTextLengthW(hwnd) };
        if length <= 0 {
            return 1;
        }
        let mut buffer = vec![0u16; (length + 1) as usize];
        let written = unsafe { GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32) };
        if written <= 0 {
            return 1;
        }
        let found_title = String::from_utf16_lossy(&buffer[..written as usize]).to_lowercase();
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        let found_app = unsafe { process_app_name(pid) }.unwrap_or_default();
        if !super::accessibility::app_matches(search.app, &found_app) {
            return 1;
        }
        let wanted = search.title.trim().to_lowercase();
        let score = if !wanted.is_empty() && found_title == wanted {
            3
        } else if !wanted.is_empty() && found_title.contains(&wanted) {
            2
        } else {
            1
        };
        if search.best.is_none_or(|(known, _)| score > known) {
            search.best = Some((score, hwnd));
        }
        1
    }
    let mut search = Search { app, title, best: None };
    unsafe {
        EnumWindows(Some(visit), (&mut search as *mut Search<'_>) as LPARAM);
    }
    let (_, hwnd) = search.best.ok_or_else(|| "focus_unavailable".to_string())?;
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        if SetForegroundWindow(hwnd) != 0 { Ok(()) } else { Err("focus_unavailable".into()) }
    }
}

#[cfg(windows)]
unsafe fn process_app_name(pid: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let mut buffer = [0u16; 1024];
    let mut size = buffer.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut size) };
    unsafe { CloseHandle(handle) };
    if ok == 0 || size == 0 {
        return None;
    }
    let path = String::from_utf16_lossy(&buffer[..size as usize]);
    let file = path.rsplit(['\\', '/']).next().unwrap_or(&path);
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    Some(stem.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fitted_dimensions_preserve_aspect_and_never_upscale() {
        assert_eq!(fitted(3840, 2160, 1280, 720), (1280, 720));
        assert_eq!(fitted(800, 600, 1280, 720), (800, 600));
        assert_eq!(fitted(1000, 1000, 1280, 720), (720, 720));
        assert_eq!(fitted(0, 10, 100, 100), (0, 0));
    }

    #[test]
    fn a_frame_encodes_to_a_jpeg_base64_string_with_its_dimensions() {
        let image = RgbaImage::from_pixel(100, 50, image::Rgba([10, 20, 30, 255]));
        let (encoded, width, height) = encode_rgba(image, 1280, 720).unwrap();
        assert_eq!((width, height), (100, 50));
        assert!(encoded.starts_with("/9j/"), "JPEG base64 magic: {encoded}");
        let bytes = base64::engine::general_purpose::STANDARD.decode(encoded).unwrap();
        assert_eq!(&bytes[..2], &[0xff, 0xd8], "JPEG SOI");
    }

    #[test]
    fn a_fullscreen_window_covers_its_monitor_and_a_maximized_one_does_not() {
        let monitor = Bounds { x: 0, y: 0, width: 1920, height: 1080 };
        assert!(covers_monitor(monitor, monitor));
        assert!(covers_monitor(Bounds { x: -1, y: 0, width: 1922, height: 1081 }, monitor), "small border rounding");
        assert!(!covers_monitor(Bounds { x: 0, y: 0, width: 1920, height: 1040 }, monitor), "taskbar or panel visible");
        assert!(!covers_monitor(Bounds { x: 100, y: 100, width: 1280, height: 720 }, monitor));
        assert!(!covers_monitor(Bounds { x: 0, y: 0, width: 2560, height: 1440 }, monitor), "a larger desktop is not this monitor");
        let secondary = Bounds { x: -1920, y: 0, width: 1920, height: 1080 };
        assert!(covers_monitor(secondary, secondary));
    }

    #[test]
    fn pick_focused_skips_own_process_and_blank_names() {
        assert_eq!(pick_focused("  Firefox ", 42, 7), Some("Firefox".into()));
        assert_eq!(pick_focused("Golden Retriever", 7, 7), None, "our own windows are not a user app");
        assert_eq!(pick_focused("   ", 42, 7), None);
    }

    #[cfg(target_os = "linux")]
    const SWAY_TREE: &str = r#"{
        "type": "root",
        "name": "root",
        "focused": false,
        "nodes": [
            {
                "type": "output",
                "name": "eDP-1",
                "focused": false,
                "nodes": [
                    {
                        "type": "workspace",
                        "name": "1",
                        "focused": false,
                        "nodes": [
                            {
                                "type": "con",
                                "name": "Secret document title",
                                "app_id": null,
                                "pid": 1234,
                                "focused": false,
                                "window_properties": { "class": "firefox", "instance": "Navigator" },
                                "nodes": []
                            },
                            {
                                "type": "con",
                                "name": "Terminal title",
                                "app_id": "Alacritty",
                                "pid": 4242,
                                "focused": true,
                                "window_properties": null,
                                "nodes": []
                            }
                        ],
                        "floating_nodes": []
                    }
                ]
            }
        ],
        "floating_nodes": []
    }"#;

    #[cfg(target_os = "linux")]
    #[test]
    fn sway_tree_parser_reads_the_focused_nodes_app_id_or_xwayland_class() {
        let (app, pid) = compositor::parse_sway_focus(SWAY_TREE).expect("a focused node");
        assert_eq!((app.as_str(), pid), ("Alacritty", 4242), "app_id wins and the title is ignored");

        let mut tree: serde_json::Value = serde_json::from_str(SWAY_TREE).unwrap();
        let workspace = &mut tree["nodes"][0]["nodes"][0]["nodes"];
        workspace[0]["focused"] = serde_json::Value::Bool(true);
        workspace[1]["focused"] = serde_json::Value::Bool(false);
        let (app, pid) = compositor::parse_sway_focus(&tree.to_string()).expect("the xwayland node");
        assert_eq!((app.as_str(), pid), ("firefox", 1234), "window_properties.class is the fallback");

        let none = r#"{"type":"root","focused":false,"nodes":[{"type":"con","app_id":"x","focused":false,"nodes":[]}]}"#;
        assert_eq!(compositor::parse_sway_focus(none), None);
        assert_eq!(compositor::parse_sway_focus("not json"), None);
        let blank = r#"{"type":"con","app_id":"   ","focused":true,"window_properties":{"class":""},"nodes":[]}"#;
        assert_eq!(compositor::parse_sway_focus(blank), None);
        let own = pick_focused("Alacritty", 4242, 4242);
        assert_eq!(own, None, "the compositor pid filters our own window");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn hyprland_activewindow_parser_reads_class_and_initial_class_never_the_title() {
        let reply = "window address: 0x55d0\n at: 10,20\n size: 800,600\n workspace: 1 (1)\n\
class: kitty\ntitle: Hidden title\ninitialClass: kitty-origin\ninitialTitle: Origin\npid: 4242\nxwayland: 0\n";
        let (app, pid) = compositor::parse_hyprland_activewindow(reply).expect("an active window");
        assert_eq!((app.as_str(), pid), ("kitty", 4242));
        assert!(!app.contains("Hidden"), "the title is never read");

        let fallback = "class: \ninitialClass: org.gnome.Calculator\npid: 99\ntitle: Private\n";
        let (app, pid) = compositor::parse_hyprland_activewindow(fallback).expect("the initial class");
        assert_eq!((app.as_str(), pid), ("org.gnome.Calculator", 99));

        assert_eq!(compositor::parse_hyprland_activewindow("Invalid"), None);
        assert_eq!(compositor::parse_hyprland_activewindow("class:   \ninitialClass:  \npid: 1\n"), None);
    }
}
