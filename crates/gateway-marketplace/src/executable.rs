//! Executable marketplace skill artifacts (manifest version 2).
//!
//! This module parses and validates the strict `manifest_version: 2` manifest and the
//! deterministic `GRSK2\0` container described by
//! `docs/golden-retriever/design/2026-12-25-executable-skill-sandbox.md`. It never executes or
//! compiles anything and never reads or writes a file. Declarative version 1 artifacts stay in
//! [`crate::artifact`] untouched.
//!
//! The caller verifies the version signature, artifact hash and decryption in memory first
//! (see [`crate::crypto`]); only then should it hand the decrypted container bytes and the
//! signed listing manifest to [`parse_executable_container`].

use crate::artifact::{LocalizedText, MAX_ID_CHARS, MAX_LABEL_CHARS, MAX_TEXT_CHARS, PERMISSION_ALLOWLIST};
use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::ser::{SerializeMap, Serializer};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::fmt;
use zeroize::Zeroizing;

pub const EXECUTABLE_MANIFEST_VERSION: u32 = 2;
pub const EXECUTABLE_RUNTIME: &str = "wasm-component";
pub const COMPONENT_FORMAT: &str = "gr-wasm-component-v1";
pub const COMPONENT_WORLD: &str = "buddy:skill/run@1.0.0";

/// The `GRSK2\0` container magic.
pub const CONTAINER_MAGIC: &[u8; 6] = b"GRSK2\0";
pub const HEADER_LENGTH_BYTES: usize = 4;
pub const MAX_HEADER_BYTES: usize = 16 * 1024;
pub const MAX_COMPONENT_BYTES: u64 = 4 * 1024 * 1024;

pub const MAX_EXEC_ACTIONS: usize = 32;
pub const MAX_EXEC_INPUTS: usize = 16;
pub const MAX_CHOICE_VALUES: usize = 16;
pub const MAX_INPUT_CHARS: u32 = MAX_TEXT_CHARS as u32;

pub const MIN_TIMEOUT_MS: u64 = 500;
pub const MAX_TIMEOUT_MS: u64 = 60_000;
pub const DEFAULT_TIMEOUT_MS: u64 = 10_000;
pub const MIN_MEMORY_MIB: u32 = 16;
pub const MAX_MEMORY_MIB: u32 = 128;
pub const DEFAULT_MEMORY_MIB: u32 = 64;
pub const MIN_OUTPUT_BYTES: u32 = 1_024;
pub const MAX_OUTPUT_BYTES: u32 = 65_536;
pub const DEFAULT_OUTPUT_BYTES: u32 = 65_536;

/// The host's hard ceilings. The defaults equal the manifest bounds; a later host may lower
/// them, and the run then stops at `min(manifest, ceiling)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostCeilings {
    pub timeout_ms: u64,
    pub memory_mib: u32,
    pub output_bytes: u32,
}

impl Default for HostCeilings {
    fn default() -> Self {
        Self { timeout_ms: MAX_TIMEOUT_MS, memory_mib: MAX_MEMORY_MIB, output_bytes: MAX_OUTPUT_BYTES }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ExecutableLimits {
    pub timeout_ms: u64,
    pub memory_mib: u32,
    pub output_bytes: u32,
}

impl Default for ExecutableLimits {
    fn default() -> Self {
        Self { timeout_ms: DEFAULT_TIMEOUT_MS, memory_mib: DEFAULT_MEMORY_MIB, output_bytes: DEFAULT_OUTPUT_BYTES }
    }
}

impl ExecutableLimits {
    /// Checks the fixed manifest bounds and the default host ceilings.
    pub fn validate(&self) -> Result<(), ExecutableError> {
        self.validate_against(&HostCeilings::default())
    }

    /// Checks the fixed manifest bounds and a host's hard ceilings.
    pub fn validate_against(&self, ceilings: &HostCeilings) -> Result<(), ExecutableError> {
        if !(MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(&self.timeout_ms) || self.timeout_ms > ceilings.timeout_ms {
            return Err(ExecutableError::LimitOutOfBounds);
        }
        if !(MIN_MEMORY_MIB..=MAX_MEMORY_MIB).contains(&self.memory_mib) || self.memory_mib > ceilings.memory_mib {
            return Err(ExecutableError::LimitOutOfBounds);
        }
        if !(MIN_OUTPUT_BYTES..=MAX_OUTPUT_BYTES).contains(&self.output_bytes) || self.output_bytes > ceilings.output_bytes {
            return Err(ExecutableError::LimitOutOfBounds);
        }
        Ok(())
    }

    /// The limits a run actually applies: no higher than the manifest or the host ceiling.
    pub fn capped_by(&self, ceilings: &HostCeilings) -> Self {
        Self {
            timeout_ms: self.timeout_ms.min(ceilings.timeout_ms),
            memory_mib: self.memory_mib.min(ceilings.memory_mib),
            output_bytes: self.output_bytes.min(ceilings.output_bytes),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExecutableInputKind {
    Text { max_chars: u32 },
    Choice { values: Vec<String> },
}

impl ExecutableInputKind {
    pub fn name(&self) -> &'static str {
        match self {
            ExecutableInputKind::Text { .. } => "text",
            ExecutableInputKind::Choice { .. } => "choice",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutableInput {
    pub id: String,
    pub label: LocalizedText,
    pub required: bool,
    pub kind: ExecutableInputKind,
}

impl Serialize for ExecutableInput {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(5))?;
        map.serialize_entry("id", &self.id)?;
        map.serialize_entry("label", &self.label)?;
        map.serialize_entry("kind", self.kind.name())?;
        map.serialize_entry("required", &self.required)?;
        match &self.kind {
            ExecutableInputKind::Text { max_chars } => map.serialize_entry("max_chars", max_chars)?,
            ExecutableInputKind::Choice { values } => map.serialize_entry("values", values)?,
        }
        map.end()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExecutableAction {
    pub id: String,
    pub label: LocalizedText,
    pub inputs: Vec<ExecutableInput>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ComponentDescriptor {
    pub format: String,
    pub world: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExecutableManifest {
    pub manifest_version: u32,
    pub runtime: String,
    pub skill_id: String,
    pub entry: String,
    pub permissions: Vec<String>,
    pub limits: ExecutableLimits,
    pub actions: Vec<ExecutableAction>,
    pub component: ComponentDescriptor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutableError {
    InvalidJson,
    InvalidShape,
    UnknownField,
    UnsupportedVersion,
    UnsupportedRuntime,
    InvalidSkillId,
    SkillMismatch,
    UnknownPermission,
    DuplicatePermission,
    PermissionNotDeclared,
    TooManyActions,
    InvalidAction,
    DuplicateActionId,
    UnknownEntry,
    TooManyInputs,
    InvalidInput,
    InvalidText,
    LimitOutOfBounds,
    InvalidComponent,
    InvalidComponentSize,
    InvalidSha256,
    ListingManifestInvalid,
    ContainerTooShort,
    ContainerMagic,
    HeaderTooLarge,
    HeaderLength,
    HeaderInvalid,
    HeaderMismatch,
    ComponentSizeMismatch,
    ComponentHashMismatch,
    TrailingBytes,
}

impl ExecutableError {
    /// The stable code the interface and logs use; never manifest or component bytes.
    pub fn code(self) -> &'static str {
        match self {
            ExecutableError::InvalidJson
            | ExecutableError::InvalidShape
            | ExecutableError::UnknownField
            | ExecutableError::TooManyActions
            | ExecutableError::InvalidAction
            | ExecutableError::DuplicateActionId
            | ExecutableError::UnknownEntry
            | ExecutableError::TooManyInputs
            | ExecutableError::InvalidInput
            | ExecutableError::InvalidText
            | ExecutableError::LimitOutOfBounds
            | ExecutableError::InvalidComponent
            | ExecutableError::InvalidComponentSize
            | ExecutableError::InvalidSha256 => "artifact_invalid",
            ExecutableError::UnsupportedVersion => "manifest_version_unsupported",
            ExecutableError::UnsupportedRuntime => "runtime_unavailable",
            ExecutableError::InvalidSkillId | ExecutableError::SkillMismatch => "artifact_skill_mismatch",
            ExecutableError::UnknownPermission => "permission_unknown",
            ExecutableError::DuplicatePermission | ExecutableError::PermissionNotDeclared => "permission_not_declared",
            ExecutableError::ListingManifestInvalid => "manifest_invalid",
            ExecutableError::ContainerTooShort
            | ExecutableError::ContainerMagic
            | ExecutableError::HeaderTooLarge
            | ExecutableError::HeaderLength
            | ExecutableError::HeaderInvalid
            | ExecutableError::HeaderMismatch
            | ExecutableError::ComponentSizeMismatch
            | ExecutableError::ComponentHashMismatch
            | ExecutableError::TrailingBytes => "skill_invalid",
        }
    }
}

impl fmt::Display for ExecutableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for ExecutableError {}

/// A JSON value parsed without duplicate object keys. `serde_json::Value` alone keeps the last
/// duplicate key silently, which would let two parsers read different manifests.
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

fn parse_strict_json(bytes: &[u8]) -> Result<Value, ExecutableError> {
    serde_json::from_slice::<StrictValue>(bytes).map(|StrictValue(value)| value).map_err(|_| ExecutableError::InvalidJson)
}

fn object(value: &Value, error: ExecutableError) -> Result<&Map<String, Value>, ExecutableError> {
    value.as_object().ok_or(error)
}

fn exact_keys(map: &Map<String, Value>, allowed: &[&str]) -> Result<(), ExecutableError> {
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(ExecutableError::UnknownField);
        }
    }
    Ok(())
}

fn valid_text(raw: &str, max: usize, allow_empty: bool) -> bool {
    let trimmed = raw.trim();
    if (!allow_empty && trimmed.is_empty()) || raw.chars().count() > max || raw.chars().any(|ch| ch == '\0' || ch.is_control()) {
        return false;
    }
    true
}

fn text_field(map: &Map<String, Value>, key: &str, max: usize) -> Result<String, ExecutableError> {
    let raw = map.get(key).and_then(Value::as_str).ok_or(ExecutableError::InvalidShape)?;
    if !valid_text(raw, max, false) {
        return Err(ExecutableError::InvalidShape);
    }
    Ok(raw.trim().to_owned())
}

fn valid_localized(text: &LocalizedText) -> bool {
    let valid = |raw: &str| {
        let trimmed = raw.trim();
        !trimmed.is_empty() && raw.chars().count() <= MAX_LABEL_CHARS && !raw.chars().any(|ch| ch == '\0' || ch.is_control()) && raw == trimmed
    };
    valid(&text.en) && valid(&text.fa)
}

fn localized(map: &Map<String, Value>, key: &str, error: ExecutableError) -> Result<LocalizedText, ExecutableError> {
    let fields = object(map.get(key).ok_or(error)?, error)?;
    if fields.len() != 2 || !fields.contains_key("en") || !fields.contains_key("fa") {
        return Err(error);
    }
    let parse = |field: &str| -> Result<String, ExecutableError> {
        let raw = fields.get(field).and_then(Value::as_str).ok_or(error)?;
        let trimmed = raw.trim();
        if trimmed.is_empty() || raw.chars().count() > MAX_LABEL_CHARS || raw.chars().any(|ch| ch == '\0' || ch.is_control()) {
            return Err(error);
        }
        Ok(trimmed.to_owned())
    };
    Ok(LocalizedText { en: parse("en")?, fa: parse("fa")? })
}

fn valid_sha256_hex(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn parse_permissions(value: Option<&Value>) -> Result<Vec<String>, ExecutableError> {
    let raw = value.and_then(Value::as_array).ok_or(ExecutableError::InvalidShape)?;
    let mut permissions: Vec<String> = Vec::with_capacity(raw.len());
    for item in raw {
        let permission = item.as_str().ok_or(ExecutableError::UnknownPermission)?;
        if !PERMISSION_ALLOWLIST.contains(&permission) {
            return Err(ExecutableError::UnknownPermission);
        }
        if permissions.iter().any(|known| known == permission) {
            return Err(ExecutableError::DuplicatePermission);
        }
        permissions.push(permission.to_owned());
    }
    Ok(permissions)
}

fn parse_limits(value: &Value) -> Result<ExecutableLimits, ExecutableError> {
    let map = object(value, ExecutableError::LimitOutOfBounds)?;
    exact_keys(map, &["timeout_ms", "memory_mib", "output_bytes"])?;
    let timeout_ms = match map.get("timeout_ms") {
        None => DEFAULT_TIMEOUT_MS,
        Some(value) => value.as_u64().ok_or(ExecutableError::LimitOutOfBounds)?,
    };
    let memory_mib = match map.get("memory_mib") {
        None => DEFAULT_MEMORY_MIB,
        Some(value) => value.as_u64().and_then(|v| u32::try_from(v).ok()).ok_or(ExecutableError::LimitOutOfBounds)?,
    };
    let output_bytes = match map.get("output_bytes") {
        None => DEFAULT_OUTPUT_BYTES,
        Some(value) => value.as_u64().and_then(|v| u32::try_from(v).ok()).ok_or(ExecutableError::LimitOutOfBounds)?,
    };
    let limits = ExecutableLimits { timeout_ms, memory_mib, output_bytes };
    limits.validate()?;
    Ok(limits)
}

fn parse_input(value: &Value) -> Result<ExecutableInput, ExecutableError> {
    let map = object(value, ExecutableError::InvalidInput)?;
    let kind_name = map.get("kind").and_then(Value::as_str).ok_or(ExecutableError::InvalidInput)?;
    let allowed: &[&str] = match kind_name {
        "text" => &["id", "label", "kind", "required", "max_chars"],
        "choice" => &["id", "label", "kind", "required", "values"],
        _ => return Err(ExecutableError::InvalidInput),
    };
    exact_keys(map, allowed).map_err(|_| ExecutableError::InvalidInput)?;
    let id = text_field(map, "id", MAX_ID_CHARS).map_err(|_| ExecutableError::InvalidInput)?;
    let label = localized(map, "label", ExecutableError::InvalidText)?;
    let required = map.get("required").and_then(Value::as_bool).ok_or(ExecutableError::InvalidInput)?;
    let kind = match kind_name {
        "text" => {
            let max_chars = map.get("max_chars").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()).ok_or(ExecutableError::InvalidInput)?;
            ExecutableInputKind::Text { max_chars }
        }
        "choice" => {
            let raw_values = map.get("values").and_then(Value::as_array).ok_or(ExecutableError::InvalidInput)?;
            if raw_values.is_empty() || raw_values.len() > MAX_CHOICE_VALUES {
                return Err(ExecutableError::InvalidInput);
            }
            let mut values: Vec<String> = Vec::with_capacity(raw_values.len());
            for raw in raw_values {
                let raw = raw.as_str().ok_or(ExecutableError::InvalidInput)?;
                if !valid_text(raw, MAX_LABEL_CHARS, false) {
                    return Err(ExecutableError::InvalidInput);
                }
                let value = raw.trim().to_owned();
                if values.iter().any(|known| known == &value) {
                    return Err(ExecutableError::InvalidInput);
                }
                values.push(value);
            }
            ExecutableInputKind::Choice { values }
        }
        _ => return Err(ExecutableError::InvalidInput),
    };
    Ok(ExecutableInput { id, label, required, kind })
}

fn parse_action(value: &Value) -> Result<ExecutableAction, ExecutableError> {
    let map = object(value, ExecutableError::InvalidAction)?;
    exact_keys(map, &["id", "label", "inputs"]).map_err(|_| ExecutableError::InvalidAction)?;
    let id = text_field(map, "id", MAX_ID_CHARS).map_err(|_| ExecutableError::InvalidAction)?;
    let label = localized(map, "label", ExecutableError::InvalidText)?;
    let raw_inputs = map.get("inputs").and_then(Value::as_array).ok_or(ExecutableError::InvalidAction)?;
    if raw_inputs.len() > MAX_EXEC_INPUTS {
        return Err(ExecutableError::TooManyInputs);
    }
    let mut inputs: Vec<ExecutableInput> = Vec::with_capacity(raw_inputs.len());
    for raw in raw_inputs {
        let input = parse_input(raw)?;
        if inputs.iter().any(|known| known.id == input.id) {
            return Err(ExecutableError::InvalidInput);
        }
        inputs.push(input);
    }
    Ok(ExecutableAction { id, label, inputs })
}

fn parse_component(value: &Value) -> Result<ComponentDescriptor, ExecutableError> {
    let map = object(value, ExecutableError::InvalidComponent)?;
    exact_keys(map, &["format", "world", "sha256", "size"])?;
    let format = map.get("format").and_then(Value::as_str).ok_or(ExecutableError::InvalidComponent)?;
    let world = map.get("world").and_then(Value::as_str).ok_or(ExecutableError::InvalidComponent)?;
    let sha256 = map.get("sha256").and_then(Value::as_str).ok_or(ExecutableError::InvalidComponent)?;
    let size = map.get("size").and_then(Value::as_u64).ok_or(ExecutableError::InvalidComponent)?;
    Ok(ComponentDescriptor { format: format.to_owned(), world: world.to_owned(), sha256: sha256.to_owned(), size })
}

/// Parse the strict version-2 manifest JSON bytes.
pub fn parse_executable_manifest(bytes: &[u8]) -> Result<ExecutableManifest, ExecutableError> {
    let value = parse_strict_json(bytes)?;
    parse_executable_manifest_value(&value)
}

/// Parse an already-decoded version-2 manifest JSON value (for example the signed listing
/// manifest returned in `VersionPublic.manifest`).
pub fn parse_executable_manifest_value(value: &Value) -> Result<ExecutableManifest, ExecutableError> {
    let map = object(value, ExecutableError::InvalidShape)?;
    exact_keys(map, &["manifest_version", "runtime", "skill_id", "entry", "permissions", "limits", "actions", "component"])?;
    let manifest_version = map.get("manifest_version").and_then(Value::as_u64).ok_or(ExecutableError::InvalidShape)?;
    if manifest_version != u64::from(EXECUTABLE_MANIFEST_VERSION) {
        return Err(ExecutableError::UnsupportedVersion);
    }
    let runtime = map.get("runtime").and_then(Value::as_str).ok_or(ExecutableError::InvalidShape)?;
    if runtime != EXECUTABLE_RUNTIME {
        return Err(ExecutableError::UnsupportedRuntime);
    }
    let skill_id = text_field(map, "skill_id", MAX_ID_CHARS).map_err(|_| ExecutableError::InvalidSkillId)?;
    let permissions = parse_permissions(map.get("permissions"))?;
    let limits = match map.get("limits") {
        None => ExecutableLimits::default(),
        Some(value) => parse_limits(value)?,
    };
    let raw_actions = map.get("actions").and_then(Value::as_array).ok_or(ExecutableError::InvalidShape)?;
    if raw_actions.is_empty() || raw_actions.len() > MAX_EXEC_ACTIONS {
        return Err(ExecutableError::TooManyActions);
    }
    let mut actions: Vec<ExecutableAction> = Vec::with_capacity(raw_actions.len());
    for raw in raw_actions {
        let action = parse_action(raw)?;
        if actions.iter().any(|known| known.id == action.id) {
            return Err(ExecutableError::DuplicateActionId);
        }
        actions.push(action);
    }
    let entry = text_field(map, "entry", MAX_ID_CHARS)?;
    if !actions.iter().any(|action| action.id == entry) {
        return Err(ExecutableError::UnknownEntry);
    }
    let component = parse_component(map.get("component").ok_or(ExecutableError::InvalidComponent)?)?;
    let manifest = ExecutableManifest {
        manifest_version: EXECUTABLE_MANIFEST_VERSION,
        runtime: EXECUTABLE_RUNTIME.to_owned(),
        skill_id,
        entry,
        permissions,
        limits,
        actions,
        component,
    };
    manifest.validate()?;
    Ok(manifest)
}

impl ExecutableManifest {
    /// Validate every schema invariant, including one constructed in code rather than parsed.
    pub fn validate(&self) -> Result<(), ExecutableError> {
        if self.manifest_version != EXECUTABLE_MANIFEST_VERSION {
            return Err(ExecutableError::UnsupportedVersion);
        }
        if self.runtime != EXECUTABLE_RUNTIME {
            return Err(ExecutableError::UnsupportedRuntime);
        }
        if !valid_text(&self.skill_id, MAX_ID_CHARS, false) || self.skill_id.trim() != self.skill_id {
            return Err(ExecutableError::InvalidSkillId);
        }
        if !valid_text(&self.entry, MAX_ID_CHARS, false) || self.entry.trim() != self.entry {
            return Err(ExecutableError::InvalidShape);
        }
        let mut seen_permissions = Vec::with_capacity(self.permissions.len());
        for permission in &self.permissions {
            if !PERMISSION_ALLOWLIST.contains(&permission.as_str()) {
                return Err(ExecutableError::UnknownPermission);
            }
            if seen_permissions.contains(&permission) {
                return Err(ExecutableError::DuplicatePermission);
            }
            seen_permissions.push(permission);
        }
        self.limits.validate()?;
        if self.actions.is_empty() || self.actions.len() > MAX_EXEC_ACTIONS {
            return Err(ExecutableError::TooManyActions);
        }
        let mut seen_actions: Vec<&str> = Vec::with_capacity(self.actions.len());
        for action in &self.actions {
            if !valid_text(&action.id, MAX_ID_CHARS, false) || action.id.trim() != action.id {
                return Err(ExecutableError::InvalidAction);
            }
            if seen_actions.contains(&action.id.as_str()) {
                return Err(ExecutableError::DuplicateActionId);
            }
            seen_actions.push(&action.id);
            if !valid_localized(&action.label) {
                return Err(ExecutableError::InvalidText);
            }
            if action.inputs.len() > MAX_EXEC_INPUTS {
                return Err(ExecutableError::TooManyInputs);
            }
            let mut seen_inputs: Vec<&str> = Vec::with_capacity(action.inputs.len());
            for input in &action.inputs {
                if !valid_text(&input.id, MAX_ID_CHARS, false) || input.id.trim() != input.id {
                    return Err(ExecutableError::InvalidInput);
                }
                if seen_inputs.contains(&input.id.as_str()) {
                    return Err(ExecutableError::InvalidInput);
                }
                seen_inputs.push(&input.id);
                if !valid_localized(&input.label) {
                    return Err(ExecutableError::InvalidText);
                }
                match &input.kind {
                    ExecutableInputKind::Text { max_chars } => {
                        if *max_chars == 0 || *max_chars > MAX_INPUT_CHARS {
                            return Err(ExecutableError::InvalidInput);
                        }
                    }
                    ExecutableInputKind::Choice { values } => {
                        if values.is_empty() || values.len() > MAX_CHOICE_VALUES {
                            return Err(ExecutableError::InvalidInput);
                        }
                        let mut seen_values: Vec<&str> = Vec::with_capacity(values.len());
                        for value in values {
                            if !valid_text(value, MAX_LABEL_CHARS, false) || value.trim() != value || seen_values.contains(&value.as_str()) {
                                return Err(ExecutableError::InvalidInput);
                            }
                            seen_values.push(value);
                        }
                    }
                }
            }
        }
        if !self.actions.iter().any(|action| action.id == self.entry) {
            return Err(ExecutableError::UnknownEntry);
        }
        if self.component.format != COMPONENT_FORMAT || self.component.world != COMPONENT_WORLD {
            return Err(ExecutableError::InvalidComponent);
        }
        if !valid_sha256_hex(&self.component.sha256) {
            return Err(ExecutableError::InvalidSha256);
        }
        if self.component.size == 0 || self.component.size > MAX_COMPONENT_BYTES {
            return Err(ExecutableError::InvalidComponentSize);
        }
        Ok(())
    }

    /// The manifest as a JSON value whose objects are sorted by key (serde_json's map is a
    /// `BTreeMap`), ready for canonical compact serialization.
    pub fn to_json_value(&self) -> Value {
        serde_json::to_value(self).expect("an executable manifest always serializes to JSON")
    }

    /// Compact JSON with sorted keys for every object, matching the container header format.
    pub fn canonical_json(&self) -> Result<Vec<u8>, ExecutableError> {
        serde_json::to_vec(&self.to_json_value()).map_err(|_| ExecutableError::InvalidShape)
    }

    /// Check that this artifact belongs to the listing's skill and that every permission it
    /// declares was also declared in the signed listing manifest.
    pub fn validate_for_listing(&self, listing_manifest: &Value, expected_skill_id: &str) -> Result<(), ExecutableError> {
        if self.skill_id != expected_skill_id {
            return Err(ExecutableError::SkillMismatch);
        }
        let listing = parse_executable_manifest_value(listing_manifest).map_err(|_| ExecutableError::ListingManifestInvalid)?;
        self.validate_against_listing_manifest(&listing, expected_skill_id)
    }

    fn validate_against_listing_manifest(&self, listing: &ExecutableManifest, expected_skill_id: &str) -> Result<(), ExecutableError> {
        if self.skill_id != expected_skill_id || self.skill_id != listing.skill_id {
            return Err(ExecutableError::SkillMismatch);
        }
        for permission in &self.permissions {
            if !PERMISSION_ALLOWLIST.contains(&permission.as_str()) {
                return Err(ExecutableError::UnknownPermission);
            }
            if !listing.permissions.iter().any(|declared| declared == permission) {
                return Err(ExecutableError::PermissionNotDeclared);
            }
        }
        Ok(())
    }
}

/// Check the raw component bytes against the manifest's declared size and SHA-256.
pub fn verify_component_bytes(manifest: &ExecutableManifest, component: &[u8]) -> Result<(), ExecutableError> {
    manifest.validate()?;
    if component.len() as u64 != manifest.component.size {
        return Err(ExecutableError::ComponentSizeMismatch);
    }
    if sha256_hex(component) != manifest.component.sha256 {
        return Err(ExecutableError::ComponentHashMismatch);
    }
    Ok(())
}

/// Build the deterministic `GRSK2\0` container: magic, big-endian header length, compact sorted
/// header JSON, and the raw component bytes.
pub fn build_executable_container(manifest: &ExecutableManifest, component: &[u8]) -> Result<Vec<u8>, ExecutableError> {
    manifest.validate()?;
    if component.len() as u64 != manifest.component.size {
        return Err(ExecutableError::ComponentSizeMismatch);
    }
    if sha256_hex(component) != manifest.component.sha256 {
        return Err(ExecutableError::ComponentHashMismatch);
    }
    let header = manifest.canonical_json()?;
    if header.len() > MAX_HEADER_BYTES {
        return Err(ExecutableError::HeaderTooLarge);
    }
    let header_len = u32::try_from(header.len()).map_err(|_| ExecutableError::HeaderTooLarge)?;
    let mut out = Vec::with_capacity(CONTAINER_MAGIC.len() + HEADER_LENGTH_BYTES + header.len() + component.len());
    out.extend_from_slice(CONTAINER_MAGIC);
    out.extend_from_slice(&header_len.to_be_bytes());
    out.extend_from_slice(&header);
    out.extend_from_slice(component);
    Ok(out)
}

/// A validated executable container. The component bytes are zeroized when dropped and
/// redacted from `Debug`; no plaintext is written to disk by this crate.
pub struct ExecutableContainer {
    pub manifest: ExecutableManifest,
    component: Zeroizing<Vec<u8>>,
}

impl fmt::Debug for ExecutableContainer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExecutableContainer")
            .field("manifest", &self.manifest)
            .field("component_bytes", &format!("<{} bytes redacted>", self.component.len()))
            .finish()
    }
}

impl ExecutableContainer {
    pub fn component_bytes(&self) -> &[u8] {
        &self.component
    }

    /// Consume the container and return the component bytes; they stay zeroized when dropped.
    pub fn into_component_bytes(self) -> Zeroizing<Vec<u8>> {
        self.component
    }
}

/// Parse and validate a decrypted `GRSK2\0` container against the signed listing manifest.
///
/// Call this only after the version signature, artifact hash and in-memory decryption have
/// been verified. `expected_skill_id` is the listing's skill id that the signature covers.
/// The checks cover the magic, header length and JSON, strict header fields, header/signed
/// manifest equality, permissions declared in the listing, skill id, exact component size,
/// component SHA-256 and trailing bytes. The returned component bytes are zeroized on drop.
pub fn parse_executable_container(
    bytes: &[u8],
    signed_listing_manifest: &Value,
    expected_skill_id: &str,
) -> Result<ExecutableContainer, ExecutableError> {
    let signed = parse_executable_manifest_value(signed_listing_manifest)?;
    if signed.skill_id != expected_skill_id {
        return Err(ExecutableError::SkillMismatch);
    }
    if bytes.len() < CONTAINER_MAGIC.len() + HEADER_LENGTH_BYTES {
        return Err(ExecutableError::ContainerTooShort);
    }
    if &bytes[..CONTAINER_MAGIC.len()] != CONTAINER_MAGIC {
        return Err(ExecutableError::ContainerMagic);
    }
    let length_start = CONTAINER_MAGIC.len();
    let header_len = u32::from_be_bytes(bytes[length_start..length_start + HEADER_LENGTH_BYTES].try_into().expect("four bytes")) as usize;
    if header_len > MAX_HEADER_BYTES {
        return Err(ExecutableError::HeaderTooLarge);
    }
    let header_start = CONTAINER_MAGIC.len() + HEADER_LENGTH_BYTES;
    let header_end = header_start.checked_add(header_len).ok_or(ExecutableError::HeaderLength)?;
    if bytes.len() < header_end {
        return Err(ExecutableError::HeaderLength);
    }
    let header_value = parse_strict_json(&bytes[header_start..header_end]).map_err(|_| ExecutableError::HeaderInvalid)?;
    let header = parse_executable_manifest_value(&header_value).map_err(|_| ExecutableError::HeaderInvalid)?;
    header.validate_against_listing_manifest(&signed, expected_skill_id)?;
    if header != signed {
        return Err(ExecutableError::HeaderMismatch);
    }
    let component = &bytes[header_end..];
    let expected_size = usize::try_from(signed.component.size).map_err(|_| ExecutableError::ComponentSizeMismatch)?;
    if component.len() < expected_size {
        return Err(ExecutableError::ComponentSizeMismatch);
    }
    if component.len() > expected_size {
        return Err(ExecutableError::TrailingBytes);
    }
    if sha256_hex(component) != signed.component.sha256 {
        return Err(ExecutableError::ComponentHashMismatch);
    }
    Ok(ExecutableContainer { manifest: signed, component: Zeroizing::new(component.to_vec()) })
}
