//! The desktop agent's action vocabulary, parsing, validation and safety rules.
//!
//! Pure: no OS calls, no window or model access. The model answers one JSON object
//! (`{"say": "...", "actions": [...]}`); [`validate_plan`] strips fences, parses tolerantly,
//! bounds every value and maps image coordinates to screen coordinates. The action kinds are
//! the ones Skydive uses (move, click, drag, scroll, press/type, hotkey, wait, done, ask).

use serde::{Deserialize, Serialize};

/// The most actions one model round may carry.
pub const MAX_ACTIONS: usize = 4;
/// The longest text a `type` action may enter.
pub const MAX_TEXT_CHARS: usize = 2_000;
/// The longest wait one action may ask for.
pub const MAX_WAIT_MS: u64 = 5_000;
/// The most model/action rounds one task may take.
pub const MAX_ROUNDS: u32 = 8;
/// The longest `say`/`ask` string shown to the person.
pub const MAX_SAY_CHARS: usize = 500;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClickButton {
    #[default]
    Left,
    Middle,
    Right,
}

fn one() -> u8 {
    1
}

/// One action the model asked for. Coordinates are screen pixels after validation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum DesktopAction {
    Move {
        x: f64,
        y: f64,
    },
    Click {
        x: f64,
        y: f64,
        #[serde(default)]
        button: ClickButton,
        #[serde(default = "one")]
        count: u8,
    },
    #[serde(alias = "doubleclick", alias = "double-click", alias = "dblclick")]
    DoubleClick {
        x: f64,
        y: f64,
    },
    #[serde(alias = "rightclick", alias = "right-click")]
    RightClick {
        x: f64,
        y: f64,
    },
    Drag {
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        #[serde(default)]
        button: ClickButton,
    },
    Scroll {
        #[serde(default)]
        x: Option<f64>,
        #[serde(default)]
        y: Option<f64>,
        #[serde(default)]
        dx: i32,
        #[serde(default)]
        dy: i32,
    },
    Type {
        text: String,
    },
    Key {
        key: String,
    },
    Hotkey {
        keys: Vec<String>,
    },
    Wait {
        ms: u64,
    },
    Done {
        #[serde(default)]
        say: Option<String>,
    },
    Ask {
        question: String,
    },
}

/// The planner's plain confidence word (FR-SKILL-7): "sure" or "not sure", never a made-up
/// percentage. Missing or unrecognised answers read "not sure", the cautious word.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanConfidence {
    Sure,
    #[default]
    NotSure,
}

/// A validated plan: optional words for the person, the planner's confidence word, and at
/// most [`MAX_ACTIONS`] actions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    #[serde(default)]
    pub say: Option<String>,
    #[serde(default)]
    pub confidence: PlanConfidence,
    pub actions: Vec<DesktopAction>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanError {
    pub code: &'static str,
    pub detail: String,
}

impl PlanError {
    fn new(code: &'static str, detail: impl Into<String>) -> Self {
        PlanError { code, detail: detail.into() }
    }
}

#[derive(Deserialize)]
struct RawPlan {
    #[serde(default)]
    say: Option<String>,
    /// Any JSON value is accepted, so a number like `0.9` still parses as a plan and simply
    /// reads `not_sure`; only the exact string `sure` is trusted.
    #[serde(default)]
    confidence: Option<serde_json::Value>,
    #[serde(default)]
    actions: Vec<DesktopAction>,
}

/// The model's text as a plan: strips code fences, finds the first JSON object, validates and
/// maps image coordinates to screen coordinates. One tolerant retry is the agent's job; this
/// function either returns a safe plan or an error with a short reason for the model.
pub fn validate_plan(text: &str, image_w: u32, image_h: u32, screen_w: u32, screen_h: u32) -> Result<Plan, PlanError> {
    if image_w == 0 || image_h == 0 || screen_w == 0 || screen_h == 0 {
        return Err(PlanError::new("bad_plan", "the screen or image size is zero"));
    }
    let json = extract_object(text).ok_or_else(|| PlanError::new("bad_plan", "no JSON object in the answer"))?;
    let raw: RawPlan = serde_json::from_str(json).map_err(|e| PlanError::new("bad_plan", format!("invalid plan JSON: {e}")))?;
    if raw.actions.is_empty() {
        return Err(PlanError::new("bad_plan", "the plan has no actions"));
    }
    if raw.actions.len() > MAX_ACTIONS {
        return Err(PlanError::new("bad_plan", format!("at most {MAX_ACTIONS} actions are allowed in one round")));
    }
    let say = raw.say.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    if say.as_ref().is_some_and(|s| s.chars().count() > MAX_SAY_CHARS) {
        return Err(PlanError::new("bad_plan", "the note is too long"));
    }
    let confidence = match raw.confidence.as_ref().and_then(serde_json::Value::as_str).map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("sure") => PlanConfidence::Sure,
        _ => PlanConfidence::NotSure,
    };
    let scale = |x: f64, y: f64, what: &str| -> Result<(f64, f64), PlanError> {
        if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 || x > f64::from(image_w) || y > f64::from(image_h) {
            return Err(PlanError::new("out_of_bounds", format!("{what} is outside the image ({x}, {y})")));
        }
        let sx = (x / f64::from(image_w) * f64::from(screen_w)).clamp(0.0, f64::from(screen_w.saturating_sub(1)));
        let sy = (y / f64::from(image_h) * f64::from(screen_h)).clamp(0.0, f64::from(screen_h.saturating_sub(1)));
        Ok((sx, sy))
    };
    let mut actions = Vec::with_capacity(raw.actions.len());
    for action in raw.actions {
        let mapped = match action {
            DesktopAction::Move { x, y } => {
                let (x, y) = scale(x, y, "move")?;
                DesktopAction::Move { x, y }
            }
            DesktopAction::Click { x, y, button, count } => {
                if count == 0 || count > 2 {
                    return Err(PlanError::new("bad_plan", "click count must be 1 or 2"));
                }
                let (x, y) = scale(x, y, "click")?;
                DesktopAction::Click { x, y, button, count }
            }
            DesktopAction::DoubleClick { x, y } => {
                let (x, y) = scale(x, y, "double_click")?;
                DesktopAction::DoubleClick { x, y }
            }
            DesktopAction::RightClick { x, y } => {
                let (x, y) = scale(x, y, "right_click")?;
                DesktopAction::RightClick { x, y }
            }
            DesktopAction::Drag { from_x, from_y, to_x, to_y, button } => {
                let (from_x, from_y) = scale(from_x, from_y, "drag start")?;
                let (to_x, to_y) = scale(to_x, to_y, "drag end")?;
                DesktopAction::Drag { from_x, from_y, to_x, to_y, button }
            }
            DesktopAction::Scroll { x, y, dx, dy } => {
                let point = match (x, y) {
                    (Some(x), Some(y)) => {
                        let (x, y) = scale(x, y, "scroll")?;
                        (Some(x), Some(y))
                    }
                    (None, None) => (None, None),
                    _ => return Err(PlanError::new("bad_plan", "scroll needs both x and y or neither")),
                };
                if dx == 0 && dy == 0 {
                    return Err(PlanError::new("bad_plan", "scroll needs dx or dy"));
                }
                if dx.abs() > 2_000 || dy.abs() > 2_000 {
                    return Err(PlanError::new("bad_plan", "scroll amount is too large"));
                }
                DesktopAction::Scroll { x: point.0, y: point.1, dx, dy }
            }
            DesktopAction::Type { text } => {
                let text = text.trim_end_matches(['\r', '\n']).to_string();
                if text.is_empty() || text.chars().count() > MAX_TEXT_CHARS {
                    return Err(PlanError::new("bad_plan", "type text must be 1 to 2000 characters"));
                }
                if text.contains('\0') {
                    return Err(PlanError::new("bad_plan", "type text contains a NUL character"));
                }
                DesktopAction::Type { text }
            }
            DesktopAction::Key { key } => {
                if !known_key(&key) {
                    return Err(PlanError::new("unknown_key", format!("unknown key {key:?}")));
                }
                DesktopAction::Key { key: key.to_ascii_lowercase() }
            }
            DesktopAction::Hotkey { keys } => {
                if keys.len() < 2 || keys.len() > 4 {
                    return Err(PlanError::new("bad_plan", "a hotkey needs 2 to 4 keys"));
                }
                if !keys.iter().all(|k| known_key(k)) {
                    return Err(PlanError::new("unknown_key", "a hotkey names an unknown key"));
                }
                let normalized: Vec<String> = keys.iter().map(|k| k.to_ascii_lowercase()).collect();
                if normalized.len() != 1 && normalized[..normalized.len() - 1].iter().any(|k| !is_modifier(k)) {
                    return Err(PlanError::new("bad_plan", "a hotkey starts with modifiers and ends with one key"));
                }
                if is_modifier(normalized.last().map(String::as_str).unwrap_or("")) {
                    return Err(PlanError::new("bad_plan", "a hotkey ends with a non-modifier key"));
                }
                DesktopAction::Hotkey { keys: normalized }
            }
            DesktopAction::Wait { ms } => {
                if ms == 0 || ms > MAX_WAIT_MS {
                    return Err(PlanError::new("bad_plan", format!("wait must be 1 to {MAX_WAIT_MS} ms")));
                }
                DesktopAction::Wait { ms }
            }
            DesktopAction::Done { say } => {
                let say = say.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
                if say.as_ref().is_some_and(|s| s.chars().count() > MAX_SAY_CHARS) {
                    return Err(PlanError::new("bad_plan", "the closing note is too long"));
                }
                DesktopAction::Done { say }
            }
            DesktopAction::Ask { question } => {
                let question = question.trim().to_string();
                if question.is_empty() || question.chars().count() > MAX_SAY_CHARS {
                    return Err(PlanError::new("bad_plan", "ask needs a short question"));
                }
                DesktopAction::Ask { question }
            }
        };
        actions.push(mapped);
    }
    Ok(Plan { say, confidence, actions })
}

/// Finds the first balanced JSON object in the model's answer, tolerating code fences and
/// prose around it. Strings and escapes are respected so a brace inside a string does not end
/// the object early.
fn extract_object(text: &str) -> Option<&str> {
    let start = text.find('{')?;
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, &byte) in bytes[start..].iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return text.get(start..=start + offset);
                }
            }
            _ => {}
        }
    }
    None
}

/// The key names the model may use. The input executor maps the same table to enigo.
pub const KNOWN_KEYS: [&str; 46] = [
    "enter",
    "return",
    "tab",
    "esc",
    "escape",
    "space",
    "backspace",
    "delete",
    "insert",
    "home",
    "end",
    "pageup",
    "pagedown",
    "up",
    "down",
    "left",
    "right",
    "f1",
    "f2",
    "f3",
    "f4",
    "f5",
    "f6",
    "f7",
    "f8",
    "f9",
    "f10",
    "f11",
    "f12",
    "ctrl",
    "control",
    "alt",
    "shift",
    "meta",
    "cmd",
    "win",
    "super",
    "a",
    "c",
    "v",
    "x",
    "z",
    "s",
    "q",
    "w",
    "e",
];

pub fn known_key(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    KNOWN_KEYS.contains(&lower.as_str()) || (lower.len() == 1 && lower.chars().all(|c| c.is_ascii_alphanumeric()))
}

pub fn is_modifier(name: &str) -> bool {
    matches!(name, "ctrl" | "control" | "alt" | "shift" | "meta" | "cmd" | "win" | "super")
}

/// Whether the person must approve this plan before any of it runs. A plan that only says
/// something (`done`/`ask`) or waits changes nothing and needs no approval.
pub fn needs_approval(plan: &Plan) -> bool {
    plan.actions.iter().any(|action| !matches!(action, DesktopAction::Done { .. } | DesktopAction::Ask { .. } | DesktopAction::Wait { .. }))
}

/// A stable kind name for the journal and the UI; never the arguments or typed text.
pub fn action_kind(action: &DesktopAction) -> &'static str {
    match action {
        DesktopAction::Move { .. } => "move",
        DesktopAction::Click { .. } => "click",
        DesktopAction::DoubleClick { .. } => "double_click",
        DesktopAction::RightClick { .. } => "right_click",
        DesktopAction::Drag { .. } => "drag",
        DesktopAction::Scroll { .. } => "scroll",
        DesktopAction::Type { .. } => "type",
        DesktopAction::Key { .. } => "key",
        DesktopAction::Hotkey { .. } => "hotkey",
        DesktopAction::Wait { .. } => "wait",
        DesktopAction::Done { .. } => "done",
        DesktopAction::Ask { .. } => "ask",
    }
}

/// Whether the plan has a final answer (`done` or `ask`) that ends the task.
#[cfg(test)]
pub fn plan_stops(plan: &Plan) -> bool {
    plan.actions.iter().any(|action| matches!(action, DesktopAction::Done { .. } | DesktopAction::Ask { .. }))
}

/// How a foreground target is treated by the safety gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sensitivity {
    /// Ordinary application: the person's plan approval is enough.
    Normal,
    /// Money, accounts or credentials are involved: a fresh approval is needed even in an
    /// already-approved task.
    Risky,
    /// Password managers, terminals/shells, login/consent screens and our own windows: no
    /// action is injected at all.
    Blocked,
}

/// Classifies the foreground application/title. Matching is lowercase and conservative:
/// a password manager, terminal, sign-in screen or Golden Retriever's own window is blocked;
/// banking, payment, checkout, password and verification screens are risky.
pub fn classify_target(app: &str, title: &str) -> Sensitivity {
    let text = format!("{} {}", app.to_lowercase(), title.to_lowercase());
    let any = |words: &[&str]| words.iter().any(|word| text.contains(word));
    const BLOCKED: [&str; 62] = [
        "1password",
        "bitwarden",
        "keepass",
        "dashlane",
        "lastpass",
        "nordpass",
        "proton pass",
        "keychain",
        "password manager",
        "credential manager",
        "seahorse",
        "passwords and keys",
        "gnome-keyring",
        "kwallet",
        "keepassxc",
        "keeper ",
        "enpass",
        "roboform",
        "pinentry",
        "gpg-agent",
        "cmd.exe",
        "powershell",
        "pwsh",
        "windows terminal",
        "wt.exe",
        "gnome-terminal",
        "konsole",
        "xterm",
        "kitty",
        "wezterm",
        "alacritty",
        "iterm",
        "mintty",
        "terminator",
        "tilix",
        "foot ",
        "rxvt",
        "urxvt",
        "ghostty",
        "termite",
        "guake",
        "yakuake",
        "sakura",
        "terminal",
        "login",
        "sign in",
        "sign-in",
        "signin",
        "log in",
        "user account control",
        "uac",
        "consent",
        "credential",
        "authentication",
        "password prompt",
        "ورود",
        "ثبت‌نام",
        "احراز هویت",
        "رمز عبور",
        "golden retriever",
        "golden-retriever",
        "io.github.vhidvz.golden-retriever",
    ];
    if any(&BLOCKED) {
        return Sensitivity::Blocked;
    }
    const RISKY: [&str; 22] = [
        "bank",
        "payment",
        "checkout",
        "purchase",
        "credit card",
        "wallet",
        "billing",
        "invoice",
        "pay ",
        "password",
        "passcode",
        "2fa",
        "two-factor",
        "verification code",
        "security code",
        "delete account",
        "transfer",
        "withdraw",
        "deposit",
        "order",
        "subscribe",
        "subscription",
    ];
    if any(&RISKY) {
        return Sensitivity::Risky;
    }
    Sensitivity::Normal
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image_plan(json: &str) -> Result<Plan, PlanError> {
        validate_plan(json, 1280, 720, 1280, 720)
    }

    #[test]
    fn parses_a_fenced_plan_and_scales_coordinates_to_the_screen() {
        let plan = validate_plan(
            "Sure:\n```json\n{\"say\":\"I will click Save\",\"actions\":[{\"action\":\"click\",\"x\":640,\"y\":360},{\"action\":\"type\",\"text\":\"hello\"}]}\n```",
            1280,
            720,
            2560,
            1440,
        )
        .unwrap();
        assert_eq!(plan.say.as_deref(), Some("I will click Save"));
        assert_eq!(plan.actions[0], DesktopAction::Click { x: 1280.0, y: 720.0, button: ClickButton::Left, count: 1 });
        assert_eq!(plan.actions[1], DesktopAction::Type { text: "hello".into() });
        assert!(needs_approval(&plan));
    }

    #[test]
    fn the_planner_confidence_is_a_plain_word_and_never_a_percentage() {
        let sure = image_plan(r#"{"confidence":"sure","actions":[{"action":"wait","ms":10}]}"#).unwrap();
        assert_eq!(sure.confidence, PlanConfidence::Sure);
        let not_sure = image_plan(r#"{"confidence":"not sure","actions":[{"action":"wait","ms":10}]}"#).unwrap();
        assert_eq!(not_sure.confidence, PlanConfidence::NotSure);
        let missing = image_plan(r#"{"actions":[{"action":"wait","ms":10}]}"#).unwrap();
        assert_eq!(missing.confidence, PlanConfidence::NotSure, "missing reads as the cautious word");
        let percent = image_plan(r#"{"confidence":"0.9","actions":[{"action":"wait","ms":10}]}"#).unwrap();
        assert_eq!(percent.confidence, PlanConfidence::NotSure, "a percentage string is never kept");
        let number =
            image_plan(r#"{"confidence":0.9,"actions":[{"action":"wait","ms":10}]}"#).expect("a numeric confidence still makes a valid plan");
        assert_eq!(number.confidence, PlanConfidence::NotSure, "a numeric percentage never fails the plan");
    }

    #[test]
    fn a_brace_inside_a_string_does_not_cut_the_object() {
        let plan = image_plan(r#"{"actions":[{"action":"type","text":"a } b"}]}"#).unwrap();
        assert_eq!(plan.actions, vec![DesktopAction::Type { text: "a } b".into() }]);
    }

    #[test]
    fn rejects_malformed_out_of_bounds_unknown_and_oversized_actions() {
        assert_eq!(image_plan("not json").unwrap_err().code, "bad_plan");
        assert_eq!(image_plan(r#"{"actions":[]}"#).unwrap_err().code, "bad_plan");
        assert_eq!(image_plan(r#"{"actions":[{"action":"click","x":1281,"y":10}]}"#).unwrap_err().code, "out_of_bounds");
        assert_eq!(image_plan(r#"{"actions":[{"action":"move","x":-1,"y":10}]}"#).unwrap_err().code, "out_of_bounds");
        assert_eq!(image_plan(r#"{"actions":[{"action":"key","key":"hyper"}]}"#).unwrap_err().code, "unknown_key");
        assert_eq!(image_plan(r#"{"actions":[{"action":"hotkey","keys":["ctrl","shift"]}]}"#).unwrap_err().code, "bad_plan");
        assert_eq!(image_plan(r#"{"actions":[{"action":"wait","ms":9000}]}"#).unwrap_err().code, "bad_plan");
        let five = r#"{"actions":[{"action":"wait","ms":10},{"action":"wait","ms":10},{"action":"wait","ms":10},{"action":"wait","ms":10},{"action":"wait","ms":10}]}"#;
        assert_eq!(image_plan(five).unwrap_err().code, "bad_plan");
        let long = format!(r#"{{"actions":[{{"action":"type","text":"{}"}}]}}"#, "x".repeat(MAX_TEXT_CHARS + 1));
        assert_eq!(image_plan(&long).unwrap_err().code, "bad_plan");
    }

    #[test]
    fn click_variants_scroll_and_hotkeys_are_normalised() {
        let plan = image_plan(
            r#"{"actions":[
                {"action":"double_click","x":10,"y":20},
                {"action":"right_click","x":30,"y":40},
                {"action":"scroll","x":50,"y":60,"dy":-3},
                {"action":"hotkey","keys":["Ctrl","C"]}
            ]}"#,
        )
        .unwrap();
        assert!(matches!(plan.actions[0], DesktopAction::DoubleClick { .. }));
        assert!(matches!(plan.actions[1], DesktopAction::RightClick { .. }));
        assert_eq!(plan.actions[2], DesktopAction::Scroll { x: Some(50.0), y: Some(60.0), dx: 0, dy: -3 });
        assert_eq!(plan.actions[3], DesktopAction::Hotkey { keys: vec!["ctrl".into(), "c".into()] });
        let scrolled = image_plan(r#"{"actions":[{"action":"scroll","dy":3}]}"#).unwrap();
        assert_eq!(scrolled.actions[0], DesktopAction::Scroll { x: None, y: None, dx: 0, dy: 3 });
    }

    #[test]
    fn only_changing_actions_need_approval_and_a_done_or_ask_stops() {
        let quiet = image_plan(r#"{"actions":[{"action":"wait","ms":10},{"action":"done","say":"ready"}]}"#).unwrap();
        assert!(!needs_approval(&quiet));
        assert!(plan_stops(&quiet));
        let ask = image_plan(r#"{"actions":[{"action":"ask","question":"which folder?"}]}"#).unwrap();
        assert!(!needs_approval(&ask));
        assert!(plan_stops(&ask));
        let moves = image_plan(r#"{"actions":[{"action":"move","x":1,"y":1}]}"#).unwrap();
        assert!(needs_approval(&moves));
        assert!(!plan_stops(&moves));
    }

    #[test]
    fn action_kinds_never_carry_arguments() {
        let plan = image_plan(r#"{"actions":[{"action":"type","text":"secret"}]}"#).unwrap();
        assert_eq!(action_kind(&plan.actions[0]), "type");
        assert!(!format!("{:?}", action_kind(&plan.actions[0])).contains("secret"));
    }

    #[test]
    fn sensitive_targets_are_blocked_and_risky_targets_are_flagged() {
        assert_eq!(classify_target("1Password.exe", "Vault"), Sensitivity::Blocked);
        assert_eq!(classify_target("WindowsTerminal", "PowerShell"), Sensitivity::Blocked);
        assert_eq!(classify_target("terminator", "user@host: ~"), Sensitivity::Blocked);
        assert_eq!(classify_target("seahorse", "Passwords and Keys"), Sensitivity::Blocked);
        assert_eq!(classify_target("firefox", "ورود به حساب"), Sensitivity::Blocked);
        assert_eq!(classify_target("firefox", "Sign in - example"), Sensitivity::Blocked);
        assert_eq!(classify_target("golden-retriever", "Golden Retriever"), Sensitivity::Blocked);
        assert_eq!(classify_target("chrome", "Checkout - Shop"), Sensitivity::Risky);
        assert_eq!(classify_target("chrome", "Online bank"), Sensitivity::Risky);
        assert_eq!(classify_target("gnome-text-editor", "notes.txt"), Sensitivity::Normal);
        assert_eq!(classify_target("", ""), Sensitivity::Normal);
    }
}
