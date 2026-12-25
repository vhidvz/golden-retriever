//! Guest result protocol and output sanitizing.
//!
//! The guest's `run` function returns a JSON string described by `wit/skill.wit`:
//!
//! ```text
//! {"ok": true,  "message"?: {"en": "...", "fa": "..."}, "data"?: "<bounded text>"}
//! {"ok": false, "code": "<stable code>", "message"?: {"en": "...", "fa": "..."}}
//! ```
//!
//! Parsing is strict about shape and duplicate keys, bounds the raw bytes against the manifest's
//! `output_bytes`, validates the stable code and strips ANSI/control characters from every
//! user-visible string. Raw HTML is never interpreted: the result is plain text.

use crate::error::RuntimeError;
use serde::Deserialize;
use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use std::fmt;

pub const MAX_CODE_CHARS: usize = 64;

/// A bilingual message, shown as plain text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalizedText {
    pub en: String,
    pub fa: String,
}

/// The parsed result of a successful guest call. `ok: false` is a guest-declared failure, not a
/// runtime error: the app decides how to display its stable code and optional message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillResult {
    pub ok: bool,
    pub code: Option<String>,
    pub message: Option<LocalizedText>,
    pub data: Option<String>,
}

impl SkillResult {
    /// Parse and sanitize the guest's returned JSON, enforcing the raw output byte cap.
    pub fn parse(raw: &str, output_bytes: usize) -> Result<Self, RuntimeError> {
        if raw.len() > output_bytes {
            return Err(RuntimeError::new("output_too_large"));
        }
        let value = parse_strict_json(raw).map_err(|_| RuntimeError::new("skill_invalid"))?;
        let map = value.as_object().ok_or_else(|| RuntimeError::new("skill_invalid"))?;
        let ok = map.get("ok").and_then(Value::as_bool).ok_or_else(|| RuntimeError::new("skill_invalid"))?;
        if ok {
            allowed_keys(map, &["ok", "message", "data"])?;
            let message = parse_message(map.get("message"))?;
            let data = match map.get("data") {
                None => None,
                Some(value) => {
                    let text = value.as_str().ok_or_else(|| RuntimeError::new("skill_invalid"))?;
                    Some(sanitize_text(text))
                }
            };
            Ok(Self { ok: true, code: None, message, data })
        } else {
            allowed_keys(map, &["ok", "code", "message"])?;
            let code = map.get("code").and_then(Value::as_str).ok_or_else(|| RuntimeError::new("skill_invalid"))?;
            if !valid_code(code) {
                return Err(RuntimeError::new("skill_invalid"));
            }
            let message = parse_message(map.get("message"))?;
            Ok(Self { ok: false, code: Some(code.to_owned()), message, data: None })
        }
    }
}

/// Remove ANSI escape sequences and control characters from text shown to a person.
pub fn sanitize_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            match chars.peek().copied() {
                // CSI: ESC [ parameters final-byte (0x40..=0x7e).
                Some('[') => {
                    chars.next();
                    for next in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&next) {
                            break;
                        }
                    }
                }
                // OSC: ESC ] ... BEL or ESC \.
                Some(']') => {
                    chars.next();
                    while let Some(next) = chars.next() {
                        if next == '\u{7}' {
                            break;
                        }
                        if next == '\u{1b}' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                // Two-character escape or lone ESC.
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
            continue;
        }
        if ch.is_control() {
            continue;
        }
        out.push(ch);
    }
    out
}

fn allowed_keys(map: &Map<String, Value>, allowed: &[&str]) -> Result<(), RuntimeError> {
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(RuntimeError::new("skill_invalid"));
        }
    }
    Ok(())
}

fn parse_message(value: Option<&Value>) -> Result<Option<LocalizedText>, RuntimeError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let map = value.as_object().ok_or_else(|| RuntimeError::new("skill_invalid"))?;
    if map.len() != 2 || !map.contains_key("en") || !map.contains_key("fa") {
        return Err(RuntimeError::new("skill_invalid"));
    }
    let field = |name: &str| -> Result<String, RuntimeError> {
        let raw = map.get(name).and_then(Value::as_str).ok_or_else(|| RuntimeError::new("skill_invalid"))?;
        if raw.is_empty() {
            return Err(RuntimeError::new("skill_invalid"));
        }
        Ok(sanitize_text(raw))
    };
    Ok(Some(LocalizedText { en: field("en")?, fa: field("fa")? }))
}

fn valid_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= MAX_CODE_CHARS
        && code.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'-')
}

/// A JSON value parsed without duplicate object keys.
struct StrictValue(Value);

struct StrictVisitor;

impl<'de> Visitor<'de> for StrictVisitor {
    type Value = StrictValue;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value without duplicate object keys")
    }

    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Self::Value, E> {
        Ok(StrictValue(Value::Bool(value)))
    }

    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
        Ok(StrictValue(Value::Number(value.into())))
    }

    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
        Ok(StrictValue(Value::Number(value.into())))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
        serde_json::Number::from_f64(value).map(|number| StrictValue(Value::Number(number))).ok_or_else(|| E::custom("invalid JSON number"))
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
        Ok(StrictValue(Value::String(value.to_owned())))
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
        Ok(StrictValue(Value::String(value)))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(StrictValue(Value::Null))
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(StrictValue(Value::Null))
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        StrictValue::deserialize(deserializer)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut values = Vec::new();
        while let Some(StrictValue(value)) = seq.next_element()? {
            values.push(value);
        }
        Ok(StrictValue(Value::Array(values)))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut fields = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if fields.contains_key(&key) {
                return Err(de::Error::custom("duplicate object key"));
            }
            let StrictValue(value) = map.next_value()?;
            fields.insert(key, value);
        }
        Ok(StrictValue(Value::Object(fields)))
    }
}

impl<'de> Deserialize<'de> for StrictValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(StrictVisitor)
    }
}

fn parse_strict_json(raw: &str) -> Result<Value, ()> {
    serde_json::from_str::<StrictValue>(raw).map(|StrictValue(value)| value).map_err(|_| ())
}

/// Counters recorded for the run's audit record. They contain no guest text or file contents.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RunAudit {
    pub host_calls: u32,
    pub notify_count: u32,
    pub read_bytes: usize,
    pub write_bytes: usize,
    pub output_bytes: usize,
}

/// The result of one completed run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunOutcome {
    pub result: SkillResult,
    pub audit: RunAudit,
}
