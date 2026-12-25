//! The Linux accessibility adapter: AT-SPI2 over D-Bus.
//!
//! The session bus names the accessibility bus (`org.a11y.Bus.GetAddress`); applications
//! register their roots under `org.a11y.atspi.Registry`. Controls are read and operated
//! through the standard `org.a11y.atspi.Accessible`, `Text`, `EditableText` and `Action`
//! interfaces. Each operation opens its own accessibility-bus connection from the cached
//! address, so a slow provider never blocks another command and a restarted bus is picked up
//! on the next call.

use super::{
    AccessResult, AccessibleControl, ControlOutcome, ControlTarget, MAX_TEXT_CHARS, app_matches, bounded_text, frame_matches, guard_target,
    is_password_role, name_matches, normalise_role, role_matches,
};
use crate::senses::capture;
use dbus::Path;
use dbus::arg::messageitem::MessageItem;
use dbus::blocking::{BlockingSender, Connection};
use dbus::message::Message;
use dbus::strings::{BusName, Interface, Member};
use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const CONNECT_TIMEOUT: Duration = Duration::from_millis(700);
const CALL_TIMEOUT: Duration = Duration::from_millis(400);
const MAX_NODES: usize = 600;
const MAX_DEPTH: usize = 16;
/// A context poll walks for at most this long; the check closure may stop it earlier.
const FOCUS_WALK_BUDGET: Duration = Duration::from_millis(1500);
/// AT-SPI StateType bits (confirmed against AT-SPI2 2.52 on this platform: a focused entry
/// reports EDITABLE and FOCUSED).
const STATE_EDITABLE: u32 = 1 << 7;
const STATE_FOCUSED: u32 = 1 << 12;
/// The actions a workflow step may use. Gtk names a button's default action "Click", Qt
/// "Press"; both are semantic actions, never pointer coordinates.
const ALLOWED_ACTIONS: [&str; 5] = ["activate", "press", "click", "toggle", "select"];

struct Bus {
    a11y: Connection,
}

#[derive(Clone, Debug)]
struct Node {
    dest: String,
    path: String,
}

static ADDRESS: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static LAST_FOCUSED: OnceLock<Mutex<Option<(Instant, Node, String)>>> = OnceLock::new();

/// A stable code for a failed D-Bus call: a dead bus is `accessibility_unavailable`, a
/// per-node error (the window or control disappeared) is `fallback`.
fn call_code(error: &dbus::Error, fallback: &'static str) -> &'static str {
    let name = error.name().unwrap_or("");
    if name.is_empty() || name.contains("Disconnected") || name.contains("NoReply") || name.contains("Connection") || name.contains("Timeout") {
        "accessibility_unavailable"
    } else {
        fallback
    }
}

fn address() -> AccessResult<String> {
    let cell = ADDRESS.get_or_init(|| Mutex::new(None));
    let mut guard = cell.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(address) = guard.as_ref() {
        return Ok(address.clone());
    }
    let session = Connection::new_session().map_err(|_| "accessibility_unavailable")?;
    let proxy = session.with_proxy("org.a11y.Bus", "/org/a11y/bus", CONNECT_TIMEOUT);
    let (address,): (String,) = proxy.method_call("org.a11y.Bus", "GetAddress", ()).map_err(|_| "accessibility_unavailable")?;
    let address = address.trim_end_matches('\0').to_string();
    *guard = Some(address.clone());
    Ok(address)
}

fn clear_address() {
    if let Some(cell) = ADDRESS.get() {
        *cell.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }
}

fn open_bus() -> AccessResult<Bus> {
    let address = address()?;
    match Connection::new_address(&address) {
        Ok(a11y) => Ok(Bus { a11y }),
        Err(_) => {
            clear_address();
            Err("accessibility_unavailable")
        }
    }
}

fn with_bus<T>(work: impl FnOnce(&Bus) -> AccessResult<T>) -> AccessResult<T> {
    let bus = open_bus()?;
    let result = work(&bus);
    if matches!(result, Err("accessibility_unavailable")) {
        clear_address();
    }
    result
}

fn call(bus: &Bus, dest: &str, path: &str, iface: &str, method: &str, args: &[MessageItem]) -> Result<Vec<MessageItem>, dbus::Error> {
    let dest = BusName::new(dest).map_err(|_| dbus::Error::new_failed("invalid destination"))?;
    let path = Path::new(path).map_err(|_| dbus::Error::new_failed("invalid path"))?;
    let iface = Interface::new(iface).map_err(|_| dbus::Error::new_failed("invalid interface"))?;
    let member = Member::new(method).map_err(|_| dbus::Error::new_failed("invalid method"))?;
    let mut msg = Message::method_call(&dest, &path, &iface, &member);
    if !args.is_empty() {
        msg.append_items(args);
    }
    let mut reply = bus.a11y.send_with_reply_and_block(msg, CALL_TIMEOUT)?;
    let reply = reply.as_result()?;
    Ok(reply.get_items())
}

fn clean(text: &str) -> String {
    text.trim_end_matches('\0').to_string()
}

fn variant_inner(item: MessageItem) -> MessageItem {
    match item {
        MessageItem::Variant(inner) => variant_inner(*inner),
        other => other,
    }
}

fn property(bus: &Bus, node: &Node, name: &str) -> Option<MessageItem> {
    let args = [MessageItem::Str("org.a11y.atspi.Accessible".into()), MessageItem::Str(name.into())];
    let items = call(bus, &node.dest, &node.path, "org.freedesktop.DBus.Properties", "Get", &args).ok()?;
    items.into_iter().next().map(variant_inner)
}

fn property_string(bus: &Bus, node: &Node, name: &str) -> Option<String> {
    match property(bus, node, name)? {
        MessageItem::Str(text) => Some(clean(&text)),
        _ => None,
    }
}

fn role_raw(bus: &Bus, node: &Node) -> Option<String> {
    let items = call(bus, &node.dest, &node.path, "org.a11y.atspi.Accessible", "GetRoleName", &[]).ok()?;
    match items.first()? {
        MessageItem::Str(text) => Some(clean(text)),
        _ => None,
    }
}

/// The first state word (states 0–31: EDITABLE is 7, FOCUSED is 12).
fn state_word(bus: &Bus, node: &Node) -> u32 {
    let Ok(items) = call(bus, &node.dest, &node.path, "org.a11y.atspi.Accessible", "GetState", &[]) else { return 0 };
    match items.first() {
        Some(MessageItem::Array(array)) => match array.first() {
            Some(MessageItem::UInt32(word)) => *word,
            _ => 0,
        },
        _ => 0,
    }
}

fn node_from_item(item: &MessageItem) -> Option<Node> {
    let MessageItem::Struct(parts) = item else { return None };
    if parts.len() != 2 {
        return None;
    }
    match (&parts[0], &parts[1]) {
        (MessageItem::Str(dest), MessageItem::ObjectPath(path)) => Some(Node { dest: clean(dest), path: path.to_string() }),
        _ => None,
    }
}

fn children(bus: &Bus, node: &Node) -> AccessResult<Vec<Node>> {
    match call(bus, &node.dest, &node.path, "org.a11y.atspi.Accessible", "GetChildren", &[]) {
        Ok(items) => {
            let Some(MessageItem::Array(items)) = items.first() else { return Ok(Vec::new()) };
            Ok(items.iter().filter_map(node_from_item).collect())
        }
        // A node that vanished or refused its children is skipped; a dead bus is reported.
        Err(error) => match call_code(&error, "") {
            "accessibility_unavailable" => Err("accessibility_unavailable"),
            _ => Ok(Vec::new()),
        },
    }
}

fn app_roots(bus: &Bus) -> AccessResult<Vec<(Node, String)>> {
    let registry = Node { dest: "org.a11y.atspi.Registry".into(), path: "/org/a11y/atspi/accessible/root".into() };
    let roots = children(bus, &registry)?;
    Ok(roots
        .into_iter()
        .map(|root| {
            let name = property_string(bus, &root, "Name").unwrap_or_default();
            (root, name)
        })
        .filter(|(_, name)| !name.is_empty())
        .collect())
}

fn find_app(bus: &Bus, app: &str) -> AccessResult<Option<Node>> {
    for (node, name) in app_roots(bus)? {
        if app_matches(app, &name) {
            return Ok(Some(node));
        }
    }
    Ok(None)
}

fn read_text(bus: &Bus, node: &Node) -> Option<String> {
    let args = [MessageItem::Int32(0), MessageItem::Int32(MAX_TEXT_CHARS as i32)];
    let items = call(bus, &node.dest, &node.path, "org.a11y.atspi.Text", "GetText", &args).ok()?;
    match items.first()? {
        MessageItem::Str(text) => Some(bounded_text(&clean(text))),
        _ => None,
    }
}

fn control_from(bus: &Bus, node: &Node, app: &str, frame: &str, read_text_value: bool) -> AccessibleControl {
    let raw_role = role_raw(bus, node).unwrap_or_default();
    let role = normalise_role(&raw_role);
    let name = property_string(bus, node, "Name").unwrap_or_default();
    let state = state_word(bus, node);
    let secure = role == "password" || is_password_role(&raw_role);
    let editable = !secure && (role == "text" || state & STATE_EDITABLE != 0);
    // The field's text is read only when the caller is sampling the context sense.
    let text = if read_text_value && editable { read_text(bus, node) } else { None };
    AccessibleControl { app: app.to_string(), frame: frame.to_string(), role, name, editable, secure, text }
}

/// Finds one control in an application's tree by its semantic locator. BFS order keeps
/// shallow controls (a window's toolbar) ahead of deep document nodes.
fn find_in_app(
    bus: &Bus,
    app_node: &Node,
    app: &str,
    target: &ControlTarget,
    check: super::Check<'_>,
) -> AccessResult<Option<(Node, AccessibleControl)>> {
    let mut queue: VecDeque<(Node, String, usize)> = VecDeque::new();
    queue.push_back((app_node.clone(), String::new(), 0));
    let mut seen = 0usize;
    while let Some((node, frame, depth)) = queue.pop_front() {
        check()?;
        if seen >= MAX_NODES {
            break;
        }
        seen += 1;
        let raw_role = role_raw(bus, &node).unwrap_or_default();
        let role = normalise_role(&raw_role);
        let name = property_string(bus, &node, "Name").unwrap_or_default();
        let here_frame = if depth == 1 || (depth > 1 && role == "window" && !name.is_empty()) { name.clone() } else { frame.clone() };
        if depth > 0 && role_matches(&target.role, &role) && name_matches(&target.name, &name) && frame_matches(&target.frame, &here_frame) {
            let control = control_from(bus, &node, app, &here_frame, false);
            return Ok(Some((node, control)));
        }
        if depth < MAX_DEPTH {
            for child in children(bus, &node)? {
                queue.push_back((child, here_frame.clone(), depth + 1));
            }
        }
    }
    Ok(None)
}

fn focused_node(bus: &Bus, root: &Node, check: super::Check<'_>) -> AccessResult<Option<(Node, String)>> {
    check()?;
    let cache = LAST_FOCUSED.get_or_init(|| Mutex::new(None));
    if let Some((at, node, frame)) = cache.lock().unwrap_or_else(|p| p.into_inner()).clone()
        && at.elapsed() < Duration::from_secs(5)
        && state_word(bus, &node) & STATE_FOCUSED != 0
    {
        return Ok(Some((node, frame)));
    }
    let started = Instant::now();
    let mut queue: VecDeque<(Node, String, usize)> = VecDeque::new();
    for child in children(bus, root)? {
        let frame = property_string(bus, &child, "Name").unwrap_or_default();
        queue.push_back((child, frame, 1));
    }
    let mut seen = 0usize;
    while let Some((node, frame, depth)) = queue.pop_front() {
        check()?;
        if started.elapsed() >= FOCUS_WALK_BUDGET || seen >= MAX_NODES {
            break;
        }
        seen += 1;
        let raw_role = role_raw(bus, &node);
        let role = raw_role.as_deref().map(normalise_role).unwrap_or_default();
        let name = property_string(bus, &node, "Name").unwrap_or_default();
        let here_frame = if depth > 1 && role == "window" && !name.is_empty() { name } else { frame };
        if state_word(bus, &node) & STATE_FOCUSED != 0 {
            *cache.lock().unwrap_or_else(|p| p.into_inner()) = Some((Instant::now(), node.clone(), here_frame.clone()));
            return Ok(Some((node, here_frame)));
        }
        if depth < MAX_DEPTH {
            for child in children(bus, &node)? {
                queue.push_back((child, here_frame.clone(), depth + 1));
            }
        }
    }
    Ok(None)
}

/// The application owning the focused accessible control, found through AT-SPI alone. Used as
/// the Wayland-native focus fallback when the desktop focus sense is on and the accessibility
/// sense is on; sensitive applications are skipped before their name leaves this function.
fn focused_app_in(bus: &Bus, check: super::Check<'_>) -> AccessResult<Option<String>> {
    for (root, name) in app_roots(bus)? {
        check()?;
        if guard_target(&name, "").is_err() {
            continue;
        }
        if focused_node(bus, &root, check)?.is_some() {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

/// The focused application through AT-SPI when the X11 focus source is unavailable.
pub fn focused_app() -> Option<String> {
    with_bus(|bus| focused_app_in(bus, &|| Ok(()))).ok().flatten()
}

pub fn available() -> bool {
    let registry = Node { dest: "org.a11y.atspi.Registry".into(), path: "/org/a11y/atspi/accessible/root".into() };
    with_bus(|bus| children(bus, &registry).map(|_| ())).is_ok()
}

pub fn focused_control(read_text_value: bool, check: super::Check<'_>) -> AccessResult<Option<AccessibleControl>> {
    check()?;
    let control = with_bus(|bus| {
        // X11/XWayland gives the foreground window; on a Wayland-native session the same
        // AT-SPI tree supplies the focused application as the opt-in fallback.
        let (app, title) = match capture::foreground() {
            Some(foreground) => (foreground.app, foreground.title),
            None => {
                let Some(app) = focused_app_in(bus, check)? else { return Ok(None) };
                (app, String::new())
            }
        };
        guard_target(&app, &title)?;
        let Some(root) = find_app(bus, &app)? else { return Ok(None) };
        let Some((node, frame)) = focused_node(bus, &root, check)? else { return Ok(None) };
        let frame = if frame.is_empty() { title } else { frame };
        Ok(Some(control_from(bus, &node, &app, &frame, read_text_value)))
    })?;
    check()?;
    // Focus may have moved while the tree was read; attribute it only while the same allowed
    // application is still in front.
    let now = match capture::foreground() {
        Some(foreground) => Some((foreground.app, foreground.title)),
        None => focused_app().map(|app| (app, String::new())),
    };
    let Some((app, title)) = now else { return Ok(None) };
    guard_target(&app, &title)?;
    Ok(control.filter(|control| app_matches(&control.app, &app)))
}

fn foreground_check(target: &ControlTarget) -> AccessResult<()> {
    match capture::foreground() {
        Some(foreground) => {
            guard_target(&foreground.app, &foreground.title)?;
            if app_matches(&target.app, &foreground.app) { Ok(()) } else { Err("control_not_found") }
        }
        None => Err("unknown_target"),
    }
}

pub fn find_control(target: &ControlTarget, check: super::Check<'_>) -> AccessResult<Option<AccessibleControl>> {
    check()?;
    foreground_check(target)?;
    let found = with_bus(|bus| {
        let Some(root) = find_app(bus, &target.app)? else { return Ok(None) };
        Ok(find_in_app(bus, &root, &target.app, target, check)?.map(|(_, control)| control))
    })?;
    check()?;
    Ok(found.filter(|control| super::target_matches(control, target)))
}

fn locate(target: &ControlTarget, check: super::Check<'_>) -> AccessResult<(Node, AccessibleControl)> {
    check()?;
    foreground_check(target)?;
    let found = with_bus(|bus| {
        let Some(root) = find_app(bus, &target.app)? else { return Err("control_not_found") };
        match find_in_app(bus, &root, &target.app, target, check)? {
            Some((node, control)) if super::target_matches(&control, target) => Ok((node, control)),
            _ => Err("control_not_found"),
        }
    })?;
    check()?;
    foreground_check(target)?;
    Ok(found)
}

pub fn activate(target: &ControlTarget, check: super::Check<'_>) -> AccessResult<ControlOutcome> {
    let (node, control) = locate(target, check)?;
    if control.secure || is_password_role(&control.role) {
        return Err("secure_field");
    }
    let actions = with_bus(|bus| {
        call(bus, &node.dest, &node.path, "org.a11y.atspi.Action", "GetActions", &[]).map_err(|error| call_code(&error, "action_failed"))
    })?;
    let Some(MessageItem::Array(actions)) = actions.first() else { return Err("action_failed") };
    let mut chosen: Option<i32> = None;
    for (index, action) in actions.iter().enumerate() {
        if let MessageItem::Struct(parts) = action
            && let Some(MessageItem::Str(name)) = parts.first()
        {
            let name = clean(name).to_lowercase();
            if ALLOWED_ACTIONS.contains(&name.as_str()) {
                chosen = Some(index as i32);
                break;
            }
        }
    }
    let Some(index) = chosen else { return Err("action_failed") };
    // Recheck the allowed foreground window and cancellation immediately before acting.
    check()?;
    foreground_check(target)?;
    check()?;
    let args = [MessageItem::Int32(index)];
    let reply = with_bus(|bus| {
        call(bus, &node.dest, &node.path, "org.a11y.atspi.Action", "DoAction", &args).map_err(|error| call_code(&error, "action_failed"))
    })?;
    match reply.first() {
        Some(MessageItem::Bool(true)) => Ok(ControlOutcome { event: "activated" }),
        _ => Err("action_failed"),
    }
}

pub fn set_text(target: &ControlTarget, text: &str, check: super::Check<'_>) -> AccessResult<ControlOutcome> {
    if text.chars().count() > MAX_TEXT_CHARS {
        return Err("invalid_request");
    }
    let (node, control) = locate(target, check)?;
    if control.secure || is_password_role(&control.role) {
        return Err("secure_field");
    }
    if !control.editable && control.role != "text" {
        return Err("not_editable");
    }
    check()?;
    foreground_check(target)?;
    check()?;
    let args = [MessageItem::Str(text.to_string())];
    let reply = with_bus(|bus| {
        call(bus, &node.dest, &node.path, "org.a11y.atspi.EditableText", "SetTextContents", &args).map_err(|error| call_code(&error, "action_failed"))
    })?;
    if !matches!(reply.first(), Some(MessageItem::Bool(true))) {
        return Err("action_failed");
    }
    // Confirm insertion: the field must now hold exactly the text that was set.
    let read = with_bus(|bus| Ok(read_text(bus, &node)))?;
    if read.as_deref() != Some(text) {
        return Err("action_failed");
    }
    Ok(ControlOutcome { event: "text_set" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nodes_parse_from_the_atspi_struct_reply() {
        let item = MessageItem::Struct(vec![
            MessageItem::Str(":1.7".into()),
            MessageItem::ObjectPath(Path::new("/org/a11y/atspi/accessible/root").unwrap().into_static()),
        ]);
        let node = node_from_item(&item).expect("a (so) node");
        assert_eq!((node.dest.as_str(), node.path.as_str()), (":1.7", "/org/a11y/atspi/accessible/root"));
        assert!(node_from_item(&MessageItem::Str(":1.7".into())).is_none());
    }

    #[test]
    fn role_normalisation_and_action_names_stay_semantic() {
        assert_eq!(normalise_role("push button"), "button");
        assert_eq!(normalise_role("text box"), "text");
        assert!(ALLOWED_ACTIONS.contains(&"click"));
        assert!(!ALLOWED_ACTIONS.contains(&"jump"));
    }
}
