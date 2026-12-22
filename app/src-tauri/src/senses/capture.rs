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

/// The focused application's name, never its title or contents.
///
/// On Linux this reads the X11 `_NET_ACTIVE_WINDOW` and the window's `WM_CLASS` through
/// `xcap`; a Wayland-native session with no X11 active window reports `None`.
pub fn focus_app() -> Option<String> {
    let windows = xcap::Window::all().ok()?;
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
    None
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
    let file = path.rsplit(|c| c == '\\' || c == '/').next().unwrap_or(&path);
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
}
