//! The Linux accessibility adapter: AT-SPI2 over D-Bus.
//!
//! The session bus names the accessibility bus (`org.a11y.Bus.GetAddress`); applications
//! register their roots under `org.a11y.atspi.Registry`. Controls are read and operated
//! through the standard `org.a11y.atspi.Accessible`, `Text`, `EditableText` and `Action`
//! interfaces. The connection is cached and dropped on a transport failure, so a restarted
//! accessibility bus is picked up on the next call.

use super::{
    AccessResult, AccessibleControl, ControlOutcome, ControlTarget, MAX_TEXT_CHARS, app_matches, bounded_text, frame_matches, guard_target,
    is_password_role, name_matches, normalise_role, role_matches,
};
use crate::senses::capture;
use dbus::Message;
use dbus::Path;
use dbus::arg::messageitem::MessageItem;
use dbus::blocking::{BlockingSender, Connection};
use dbus::strings::{BusName, Interface, Member};
use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const CONNECT_TIMEOUT: Duration = Duration::from_millis(700);
const CALL_TIMEOUT: Duration = Duration::from_millis(400);
const MAX_NODES: usize = 600;
const MAX_DEPTH: usize = 16;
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

static BUS: OnceLock<Mutex<Option<Bus>>> = OnceLock::new();
static LAST_FOCUSED: OnceLock<Mutex<Option<(Instant, Node, String)>>> = OnceLock::new();

fn connect() -> AccessResult<Bus> {
    let session = Connection::new_session().map_err(|_| "accessibility_unavailable")?;
    let proxy = session.with_proxy("org.a11y.Bus", "/org/a11y/bus", CONNECT_TIMEOUT);
    let (address,): (String,) = proxy.method_call("org.a11y.Bus", "GetAddress", ()).map_err(|_| "accessibility_unavailable")?;
    let a11y = Connection::new_address(address.trim_end_matches('\0')).map_err(|_| "accessibility_unavailable")?;
    Ok(Bus { a11y })
}

/// Runs a call against the cached accessibility bus. A transport/bus failure drops the cached
/// connection so the next call reconnects after an accessibility-bus restart.
fn with_bus<T>(work: impl FnOnce(&Bus) -> AccessResult<T>) -> AccessResult<T> {
    let cell = BUS.get_or_init(|| Mutex::new(None));
    let mut guard = cell.lock().unwrap_or_else(|p| p.into_inner());
    if guard.is_none() {
        *guard = Some(connect()?);
    }
    let result = work(guard.as_ref().expect("connected above"));
    if matches!(result, Err("accessibility_unavailable")) {
        *guard = None;
    }
    result
}

fn call(bus: &Bus, dest: &str, path: &str, iface: &str, method: &str, args: &[MessageItem]) -> Result<Vec<MessageItem>, ()> {
    let dest = BusName::new(dest).map_err(|_| ())?;
    let path = Path::new(path).map_err(|_| ())?;
    let iface = Interface::new(iface).map_err(|_| ())?;
    let member = Member::new(method).map_err(|_| ())?;
    let mut msg = Message::method_call(&dest, &path, &iface, &member);
    if !args.is_empty() {
        msg.append_items(args);
    }
    let mut reply = bus.a11y.send_with_reply_and_block(msg, CALL_TIMEOUT).map_err(|_| ())?;
    Ok(reply.as_result().map_err(|_| ())?.get_items())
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
    let items = call(bus, &node.dest, &node.path, "org.a11y.atspi.Accessible", "GetChildren", &[]).map_err(|_| "accessibility_unavailable")?;
    let Some(MessageItem::Array(items)) = items.first() else { return Ok(Vec::new()) };
    Ok(items.iter().filter_map(node_from_item).collect())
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

fn control_from(bus: &Bus, node: &Node, app: &str, frame: &str) -> AccessibleControl {
    let raw_role = role_raw(bus, node).unwrap_or_default();
    let role = normalise_role(&raw_role);
    let name = property_string(bus, node, "Name").unwrap_or_default();
    let state = state_word(bus, node);
    let secure = role == "password" || is_password_role(&raw_role);
    let editable = !secure && (role == "text" || state & STATE_EDITABLE != 0);
    let text = if editable { read_text(bus, node) } else { None };
    AccessibleControl { app: app.to_string(), frame: frame.to_string(), role, name, editable, secure, text }
}

/// Finds one control in an application's tree by its semantic locator. BFS order keeps
/// shallow controls (a window's toolbar) ahead of deep document nodes.
fn find_in_app(bus: &Bus, app_node: &Node, app: &str, target: &ControlTarget) -> AccessResult<Option<(Node, AccessibleControl)>> {
    let mut queue: VecDeque<(Node, String, usize)> = VecDeque::new();
    queue.push_back((app_node.clone(), String::new(), 0));
    let mut seen = 0usize;
    while let Some((node, frame, depth)) = queue.pop_front() {
        if seen >= MAX_NODES {
            break;
        }
        seen += 1;
        let raw_role = role_raw(bus, &node).unwrap_or_default();
        let role = normalise_role(&raw_role);
        let name = property_string(bus, &node, "Name").unwrap_or_default();
        let here_frame = if depth == 1 || (depth > 1 && role == "window" && !name.is_empty()) { name.clone() } else { frame.clone() };
        if depth > 0 && role_matches(&target.role, &role) && name_matches(&target.name, &name) && frame_matches(&target.frame, &here_frame) {
            let control = control_from(bus, &node, app, &here_frame);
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

fn focused_node(bus: &Bus, root: &Node) -> AccessResult<Option<(Node, String)>> {
    let cache = LAST_FOCUSED.get_or_init(|| Mutex::new(None));
    if let Some((at, node, frame)) = cache.lock().unwrap_or_else(|p| p.into_inner()).clone()
        && at.elapsed() < Duration::from_secs(5)
        && state_word(bus, &node) & STATE_FOCUSED != 0
    {
        return Ok(Some((node, frame)));
    }
    let mut queue: VecDeque<(Node, String, usize)> = VecDeque::new();
    for child in children(bus, root)? {
        let frame = property_string(bus, &child, "Name").unwrap_or_default();
        queue.push_back((child, frame, 1));
    }
    let mut seen = 0usize;
    while let Some((node, frame, depth)) = queue.pop_front() {
        if seen >= MAX_NODES {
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

pub fn available() -> bool {
    let registry = Node { dest: "org.a11y.atspi.Registry".into(), path: "/org/a11y/atspi/accessible/root".into() };
    with_bus(|bus| children(bus, &registry).map(|_| ())).is_ok()
}

pub fn focused_control() -> AccessResult<Option<AccessibleControl>> {
    let Some(foreground) = capture::foreground() else { return Ok(None) };
    guard_target(&foreground.app, &foreground.title)?;
    with_bus(|bus| {
        let Some(root) = find_app(bus, &foreground.app)? else { return Ok(None) };
        let Some((node, frame)) = focused_node(bus, &root)? else { return Ok(None) };
        let frame = if frame.is_empty() { foreground.title.clone() } else { frame };
        Ok(Some(control_from(bus, &node, &foreground.app, &frame)))
    })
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

pub fn find_control(target: &ControlTarget) -> AccessResult<Option<AccessibleControl>> {
    foreground_check(target)?;
    with_bus(|bus| {
        let Some(root) = find_app(bus, &target.app)? else { return Ok(None) };
        let found = find_in_app(bus, &root, &target.app, target)?.map(|(_, control)| control);
        Ok(found.filter(|control| super::target_matches(control, target)))
    })
}

fn locate(target: &ControlTarget) -> AccessResult<(Node, AccessibleControl)> {
    foreground_check(target)?;
    with_bus(|bus| {
        let Some(root) = find_app(bus, &target.app)? else { return Err("control_not_found") };
        match find_in_app(bus, &root, &target.app, target)? {
            Some((node, control)) if super::target_matches(&control, target) => Ok((node, control)),
            _ => Err("control_not_found"),
        }
    })
}

pub fn activate(target: &ControlTarget) -> AccessResult<ControlOutcome> {
    let (node, control) = locate(target)?;
    if control.secure || is_password_role(&control.role) {
        return Err("secure_field");
    }
    let actions = with_bus(|bus| call(bus, &node.dest, &node.path, "org.a11y.atspi.Action", "GetActions", &[]).map_err(|_| "action_failed"))?;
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
    let args = [MessageItem::Int32(index)];
    let reply = with_bus(|bus| call(bus, &node.dest, &node.path, "org.a11y.atspi.Action", "DoAction", &args).map_err(|_| "action_failed"))?;
    match reply.first() {
        Some(MessageItem::Bool(true)) => Ok(ControlOutcome { event: "activated" }),
        _ => Err("action_failed"),
    }
}

pub fn set_text(target: &ControlTarget, text: &str) -> AccessResult<ControlOutcome> {
    if text.is_empty() || text.chars().count() > MAX_TEXT_CHARS {
        return Err("invalid_request");
    }
    let (node, control) = locate(target)?;
    if control.secure || is_password_role(&control.role) {
        return Err("secure_field");
    }
    if !control.editable && control.role != "text" {
        return Err("not_editable");
    }
    let args = [MessageItem::Str(text.to_string())];
    let reply =
        with_bus(|bus| call(bus, &node.dest, &node.path, "org.a11y.atspi.EditableText", "SetTextContents", &args).map_err(|_| "action_failed"))?;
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
