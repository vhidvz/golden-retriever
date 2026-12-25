//! The accessibility sense and the memory-only typing context (FR-SENSE-6, FR-WORK-1/2).
//!
//! The OS edge is an accessibility tree: AT-SPI on Linux and UI Automation on Windows. This
//! module holds the platform-neutral rules: how a semantic locator matches a control, which
//! targets are refused, how the bounded context text is classified, and the shared types the
//! rest of the shell uses. Pure rules are unit-tested here; the platform adapters live in
//! `accessibility_linux.rs` and `accessibility_windows.rs`.

use super::plan::{self, Sensitivity};
use serde::Serialize;

/// The most text read from one focused editable control (FR-SENSE-6).
pub const MAX_TEXT_CHARS: usize = 2_000;
/// Bounds for a semantic workflow locator.
pub const MAX_APP_CHARS: usize = 120;
pub const MAX_FRAME_CHARS: usize = 120;
pub const MAX_ROLE_CHARS: usize = 60;
pub const MAX_NAME_CHARS: usize = 240;

/// A semantic locator for one control, matching `WorkflowStep::{Activate,TypeText}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ControlTarget {
    pub app: String,
    pub frame: String,
    pub role: String,
    pub name: String,
}

/// A focused or found control, reduced to semantic facts. `text` is read only for the typing
/// context (editable, non-secure fields) and is never put in a view, a log or the journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessibleControl {
    pub app: String,
    pub frame: String,
    pub role: String,
    pub name: String,
    pub editable: bool,
    pub secure: bool,
    pub text: Option<String>,
}

/// The semantic event observed after an accessible action: `activated` or `text_set`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ControlOutcome {
    pub event: &'static str,
}

pub type AccessResult<T> = Result<T, &'static str>;

/// The focused application through the accessibility tree, used as the Wayland-native focus
/// fallback only while the accessibility sense is on. Other platforms already have a focus
/// source, so this returns `None` there.
pub fn focused_app() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        platform::focused_app()
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// A control's role as the semantic vocabulary names it. OS role names vary ("push button",
/// "text box", "check box"); the workflow steps use one plain name per kind.
pub fn normalise_role(raw: &str) -> String {
    let role = raw.trim().to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ");
    match role.as_str() {
        "push button" | "pushbutton" | "button" => "button",
        "toggle button" | "togglebutton" => "togglebutton",
        "check box" | "checkbox" => "checkbox",
        "radio button" | "radiobutton" | "radio" => "radiobutton",
        "text box" | "text field" | "textfield" | "entry" | "edit" | "text" => "text",
        "password text" | "password field" | "password" => "password",
        "menu item" | "menuitem" => "menuitem",
        "page tab" | "tab item" | "tab" => "tab",
        "combo box" | "combobox" => "combobox",
        "list item" | "listitem" => "listitem",
        "link" | "hyperlink" => "link",
        "slider" | "spin button" | "spinbutton" => "slider",
        "document" | "web document" => "document",
        "dialog" | "window" | "frame" => "window",
        "label" | "static text" => "label",
        _ => return role,
    }
    .to_string()
}

pub fn role_matches(wanted: &str, control_role: &str) -> bool {
    let wanted = normalise_role(wanted);
    let control = normalise_role(control_role);
    wanted == control
}

/// Application names match as whole tokens ("editor" matches "gnome-text-editor", but "edit"
/// does not match "gedit" and "code" does not match "vscode").
pub fn app_matches(expected: &str, found: &str) -> bool {
    let expected = expected.trim().to_lowercase();
    let found = found.trim().to_lowercase();
    if expected.is_empty() || found.is_empty() {
        return false;
    }
    if expected == found {
        return true;
    }
    let tokens =
        |text: &str| -> Vec<String> { text.split(|c: char| !c.is_alphanumeric()).filter(|token| !token.is_empty()).map(str::to_string).collect() };
    tokens(&expected).contains(&found) || tokens(&found).contains(&expected)
}

/// The frame part of a locator may carry a document name or a suffix ("Save As — editor") that
/// the routine did not record, but a target frame must not match an unknown (empty) window.
pub fn frame_matches(wanted: &str, found: &str) -> bool {
    let wanted = wanted.trim().to_lowercase();
    let found = found.trim().to_lowercase();
    if wanted.is_empty() {
        return true;
    }
    if found.is_empty() {
        return false;
    }
    wanted == found || wanted.contains(&found) || found.contains(&wanted)
}

#[cfg(any(target_os = "linux", test))]
pub fn name_matches(wanted: &str, found: &str) -> bool {
    wanted.trim().eq_ignore_ascii_case(found.trim())
}

#[cfg(any(target_os = "linux", test))]
pub fn target_matches(control: &AccessibleControl, target: &ControlTarget) -> bool {
    app_matches(&target.app, &control.app)
        && frame_matches(&target.frame, &control.frame)
        && role_matches(&target.role, &control.role)
        && name_matches(&target.name, &control.name)
}

/// Whether a role names a password or secure field; passwords are always refused (FR-WORK-1).
pub fn is_password_role(role: &str) -> bool {
    let normal = normalise_role(role);
    let lower = role.to_lowercase();
    normal == "password" || lower.contains("password") || lower.contains("passwd")
}

/// Validates a locator from the Workflows page. Returns a stable error code.
pub fn validate_target(target: &ControlTarget, for_typing: bool) -> Result<(), &'static str> {
    let field = |value: &str, max: usize| {
        let value = value.trim();
        !value.is_empty() && value.chars().count() <= max && !value.chars().any(char::is_control)
    };
    if !field(&target.app, MAX_APP_CHARS)
        || !field(&target.frame, MAX_FRAME_CHARS)
        || !field(&target.role, MAX_ROLE_CHARS)
        || !field(&target.name, MAX_NAME_CHARS)
    {
        return Err("invalid_request");
    }
    if is_password_role(&target.role) {
        return Err("invalid_request");
    }
    let _ = for_typing;
    Ok(())
}

/// Whether the foreground application is refused for accessibility and context: password
/// managers, terminals/shells, login and consent screens, Golden Retriever's own windows and
/// the risky (money, account, credential) windows the desktop agent treats cautiously.
pub fn guard_target(app: &str, title: &str) -> Result<(), &'static str> {
    let text = format!("{} {}", app.to_lowercase(), title.to_lowercase());
    let own = text.contains("golden retriever") || text.contains("golden-retriever") || text.contains("io.github.vhidvz.golden-retriever");
    if own || !matches!(plan::classify_target(app, title), Sensitivity::Normal) {
        return Err("blocked_target");
    }
    Ok(())
}

/// Trims the text to the context bound, keeping whole characters.
pub fn bounded_text(raw: &str) -> String {
    raw.chars().take(MAX_TEXT_CHARS).collect()
}

/// Classifies the focused editable text without keeping it. Returns the semantic kind
/// (`empty`, `url`, `email`, `code`, `search`, `form`, `prose`), the word count and the
/// character count of the bounded text.
pub fn classify_context(text: &str, role: &str, name: &str) -> (&'static str, u32, u32) {
    let text = bounded_text(text);
    let chars = text.chars().count() as u32;
    let words = text.split_whitespace().count() as u32;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return ("empty", 0, chars);
    }
    let lower = trimmed.to_lowercase();
    let single = !trimmed.chars().any(|c| c.is_whitespace());
    if single
        && (lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("ftp://")
            || lower.starts_with("file://")
            || lower.starts_with("www.")
            || (lower.contains('.') && lower.contains('/')))
    {
        return ("url", words, chars);
    }
    if single && is_email(&lower) {
        return ("email", words, chars);
    }
    let code = code_score(trimmed);
    if code >= 2 {
        return ("code", words, chars);
    }
    let label = format!("{} {}", role.to_lowercase(), name.to_lowercase());
    let search_hint = ["search", "find", "جستجو", "جست‌وجو"].iter().any(|word| label.contains(word));
    let lines: Vec<&str> = trimmed.lines().collect();
    let sentence_end = trimmed.ends_with(['.', '!', '?', '؟', '。']);
    if search_hint || (lines.len() == 1 && chars <= 80 && words <= 8 && !sentence_end) {
        return ("search", words, chars);
    }
    if lines.len() >= 2 && lines.len() <= 8 && lines.iter().all(|line| line.chars().count() <= 80) && !sentence_end {
        return ("form", words, chars);
    }
    ("prose", words, chars)
}

fn is_email(token: &str) -> bool {
    let mut parts = token.split('@');
    let (Some(local), Some(domain), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !local.contains(char::is_whitespace)
        && !domain.contains('/')
        && !domain.contains('@')
}

/// A small heuristic for code, independent of language and locale.
fn code_score(text: &str) -> u32 {
    let mut score = 0;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if line.starts_with("  ") || line.starts_with('\t') {
            score += 1;
        }
        if trimmed.ends_with(';') || trimmed.ends_with('{') || trimmed.ends_with('}') {
            score += 1;
        }
    }
    for signal in ["=>", "->", "::", ":::", "</", "/>", "#!/", "()", "{", "}", ";"] {
        if text.contains(signal) {
            score += 1;
        }
    }
    for keyword in ["fn ", "def ", "function ", "class ", "import ", "#include", "const ", "let ", "SELECT ", "FROM ", "return "] {
        if text.lines().any(|line| line.trim_start().starts_with(keyword)) {
            score += 1;
        }
    }
    score
}

/// Builds the `(kind, words, chars)` note a platform adapter reports for a focused control.
/// A control whose text could not be read is not a context source.
pub fn context_sample(control: &AccessibleControl) -> Option<(&'static str, u32, u32)> {
    if !control.editable || control.secure {
        return None;
    }
    let text = control.text.as_deref()?;
    Some(classify_context(text, &control.role, &control.name))
}

#[cfg(target_os = "linux")]
#[path = "accessibility_linux.rs"]
mod platform;

#[cfg(windows)]
#[path = "accessibility_windows.rs"]
mod platform;

#[cfg(not(any(target_os = "linux", windows)))]
mod platform {
    use super::{AccessResult, AccessibleControl, ControlOutcome, ControlTarget};

    pub fn available() -> bool {
        false
    }
    pub fn focused_control(
        _read_text: bool,
        _check: &(dyn Fn() -> Result<(), &'static str> + Send + Sync),
    ) -> AccessResult<Option<AccessibleControl>> {
        Err("accessibility_unavailable")
    }
    pub fn find_control(
        _target: &ControlTarget,
        _check: &(dyn Fn() -> Result<(), &'static str> + Send + Sync),
    ) -> AccessResult<Option<AccessibleControl>> {
        Err("accessibility_unavailable")
    }
    pub fn activate(_target: &ControlTarget, _check: &(dyn Fn() -> Result<(), &'static str> + Send + Sync)) -> AccessResult<ControlOutcome> {
        Err("accessibility_unavailable")
    }
    pub fn set_text(
        _target: &ControlTarget,
        _text: &str,
        _check: &(dyn Fn() -> Result<(), &'static str> + Send + Sync),
    ) -> AccessResult<ControlOutcome> {
        Err("accessibility_unavailable")
    }
}

/// A check run by an adapter before reading or acting: it returns the stable code to stop with
/// (`stopped`, `step_timeout`, `privacy_on`, `desktop_sense_off`, `accessibility_off`).
pub type Check<'a> = &'a (dyn Fn() -> Result<(), &'static str> + Send + Sync);

pub fn available() -> bool {
    platform::available()
}

pub fn focused_control(read_text: bool, check: Check<'_>) -> AccessResult<Option<AccessibleControl>> {
    platform::focused_control(read_text, check)
}

pub fn find_control(target: &ControlTarget, check: Check<'_>) -> AccessResult<Option<AccessibleControl>> {
    platform::find_control(target, check)
}

pub fn activate(target: &ControlTarget, check: Check<'_>) -> AccessResult<ControlOutcome> {
    platform::activate(target, check)
}

pub fn set_text(target: &ControlTarget, text: &str, check: Check<'_>) -> AccessResult<ControlOutcome> {
    platform::set_text(target, text, check)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control(app: &str, frame: &str, role: &str, name: &str) -> AccessibleControl {
        AccessibleControl {
            app: app.into(),
            frame: frame.into(),
            role: normalise_role(role),
            name: name.into(),
            editable: role.contains("text"),
            secure: role.contains("password"),
            text: None,
        }
    }

    #[test]
    fn roles_are_normalised_across_toolkits() {
        for (raw, want) in [
            ("push button", "button"),
            ("Push Button", "button"),
            ("text box", "text"),
            ("entry", "text"),
            ("password text", "password"),
            ("check box", "checkbox"),
            ("menu item", "menuitem"),
            ("page tab", "tab"),
            ("link", "link"),
        ] {
            assert_eq!(normalise_role(raw), want, "{raw}");
        }
        assert!(role_matches("button", "Push Button"));
        assert!(role_matches("text field", "text box"));
        assert!(role_matches("checkbox", "check box"));
        assert!(!role_matches("button", "label"));
    }

    #[test]
    fn a_locator_matches_app_frame_role_and_name_with_forgiveness_where_needed() {
        let save = control("editor", "notes.txt — editor", "push button", "Save");
        let target = ControlTarget { app: "Editor".into(), frame: "notes.txt".into(), role: "button".into(), name: "save".into() };
        assert!(target_matches(&save, &target));
        let other_name = ControlTarget { name: "Cancel".into(), ..target.clone() };
        assert!(!target_matches(&save, &other_name));
        let other_app = ControlTarget { app: "browser".into(), ..target.clone() };
        assert!(!target_matches(&save, &other_app));
        let unknown_frame = AccessibleControl { frame: "".into(), ..save.clone() };
        assert!(!target_matches(&unknown_frame, &target), "a set frame never matches an unknown window");
        let no_frame = ControlTarget { frame: "".into(), ..target };
        assert!(target_matches(&save, &no_frame), "an empty frame does not block");
        assert!(app_matches("editor", "gnome-text-editor"));
        assert!(!app_matches("edit", "gedit"));
        assert!(!app_matches("code", "vscode"));
    }

    #[test]
    fn password_roles_are_refused_and_locator_fields_are_bounded() {
        let good = ControlTarget { app: "editor".into(), frame: "Notes".into(), role: "button".into(), name: "Save".into() };
        assert!(validate_target(&good, false).is_ok());
        let password = ControlTarget { role: "password text".into(), ..good.clone() };
        assert_eq!(validate_target(&password, true).unwrap_err(), "invalid_request");
        let long = ControlTarget { name: "x".repeat(MAX_NAME_CHARS + 1), ..good.clone() };
        assert_eq!(validate_target(&long, false).unwrap_err(), "invalid_request");
        let empty = ControlTarget { name: " ".into(), ..good };
        assert_eq!(validate_target(&empty, false).unwrap_err(), "invalid_request");
        assert!(is_password_role("Password Text"));
        assert!(!is_password_role("text"));
    }

    #[test]
    fn terminals_password_managers_login_and_own_windows_are_refused() {
        for (app, title) in [
            ("gnome-terminal", "Terminal"),
            ("firefox", "Sign in — example"),
            ("1Password", "Vault"),
            ("Golden Retriever", "Golden Retriever"),
            ("golden-retriever", "Panel"),
        ] {
            assert_eq!(guard_target(app, title).unwrap_err(), "blocked_target", "{app}: {title}");
        }
        for (app, title) in [("terminator", "user@host: ~"), ("Tilix", "bash"), ("seahorse", "Passwords and Keys")] {
            assert_eq!(guard_target(app, title).unwrap_err(), "blocked_target", "{app}: {title}");
        }
        assert!(guard_target("gnome-text-editor", "notes.txt").is_ok());
        assert!(guard_target("firefox", "Wikipedia — article").is_ok());
        assert_eq!(guard_target("firefox", "Checkout — payment").unwrap_err(), "blocked_target", "a money/credential page is refused");
    }

    #[test]
    fn context_text_is_classified_without_keeping_it() {
        assert_eq!(classify_context("", "text", "Search"), ("empty", 0, 0));
        assert_eq!(classify_context("   ", "text", "Notes"), ("empty", 0, 3));
        assert_eq!(classify_context("https://example.com/docs/page", "text", "Address").0, "url");
        assert_eq!(classify_context("www.example.org", "text", "Address").0, "url");
        assert_eq!(classify_context("person@example.org", "text", "To").0, "email");
        assert_eq!(classify_context("fn main() {\n    println!(\"hi\");\n}", "text", "Editor").0, "code");
        assert_eq!(classify_context("def total(items):\n    return len(items)", "text", "Editor").0, "code");
        assert_eq!(classify_context("golden retriever", "text", "Search").0, "search");
        assert_eq!(classify_context("weather today", "text", "Notes").0, "search");
        assert_eq!(classify_context("Name: Ada\nEmail: ada@example.org", "text", "Form").0, "form");
        assert_eq!(classify_context("This is a full sentence about the dog's day.", "text", "Document").0, "prose");
        let (kind, words, chars) = classify_context("one two three", "text", "Notes");
        assert_eq!((kind, words, chars), ("search", 3, 13));
        let long = "a".repeat(MAX_TEXT_CHARS + 50);
        let (_, _, chars) = classify_context(&long, "text", "Notes");
        assert_eq!(chars, MAX_TEXT_CHARS as u32, "bounded before counting");
    }

    #[test]
    fn only_editable_non_secure_controls_make_context() {
        let mut editable = control("editor", "Notes", "text box", "Title");
        editable.text = Some("Some prose sentence here.".into());
        assert_eq!(context_sample(&editable), Some(("prose", 4, 25)));
        let secure = control("app", "Login", "password text", "Password");
        assert_eq!(context_sample(&secure), None);
        let button = control("editor", "Notes", "push button", "Save");
        assert_eq!(context_sample(&button), None);
    }
}
