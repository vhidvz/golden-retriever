//! The declarative skill artifact (manifest version 1).
//!
//! The decrypted artifact is a JSON document whose exact bytes are covered by the version
//! signature. This module parses and validates it in memory against the contract's allowlist
//! and step vocabulary. It never executes anything and never reads or writes a file: the app
//! layer checks the local permission model and runs the steps through existing primitives.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;

pub const ARTIFACT_MANIFEST_VERSION: u32 = 1;
pub const MAX_ACTIONS: usize = 32;
pub const MAX_STEPS: usize = 16;
pub const MAX_WAIT_MS: u64 = 5_000;
pub const MAX_TEXT_CHARS: usize = 2_000;
pub const MAX_ID_CHARS: usize = 128;
pub const MAX_LABEL_CHARS: usize = 240;
pub const MAX_APP_CHARS: usize = 120;
pub const MAX_FRAME_CHARS: usize = 120;
pub const MAX_ROLE_CHARS: usize = 60;
pub const MAX_NAME_CHARS: usize = 240;
pub const MAX_WORKFLOW_CHARS: usize = 120;

/// Every permission a version-1 artifact may declare.
pub const PERMISSION_ALLOWLIST: [&str; 7] =
    ["apps.open", "notify", "accessibility.activate", "accessibility.type", "workflows.run", "files.read", "files.write"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalizedText {
    pub en: String,
    pub fa: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlLocator {
    pub app: String,
    pub frame: String,
    pub role: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactAction {
    pub id: String,
    pub label: LocalizedText,
    pub steps: Vec<ArtifactStep>,
}

/// One declarative step. `TypeText` deliberately carries no value: a typed value is supplied
/// by the person in the Run form and never read from the artifact or disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ArtifactStep {
    OpenApp { app: String },
    Notify { text: LocalizedText },
    ActivateControl { app: String, frame: String, role: String, name: String },
    TypeText { app: String, frame: String, role: String, name: String },
    RunWorkflow { name: String },
    Wait { ms: u64 },
    Done { text: Option<LocalizedText> },
}

impl ArtifactStep {
    pub fn kind(&self) -> &'static str {
        match self {
            ArtifactStep::OpenApp { .. } => "open_app",
            ArtifactStep::Notify { .. } => "notify",
            ArtifactStep::ActivateControl { .. } => "activate_control",
            ArtifactStep::TypeText { .. } => "type_text",
            ArtifactStep::RunWorkflow { .. } => "run_workflow",
            ArtifactStep::Wait { .. } => "wait",
            ArtifactStep::Done { .. } => "done",
        }
    }

    pub fn required_permission(&self) -> &'static str {
        match self {
            ArtifactStep::OpenApp { .. } => "apps.open",
            ArtifactStep::Notify { .. } => "notify",
            ArtifactStep::ActivateControl { .. } => "accessibility.activate",
            ArtifactStep::TypeText { .. } => "accessibility.type",
            ArtifactStep::RunWorkflow { .. } => "workflows.run",
            ArtifactStep::Wait { .. } | ArtifactStep::Done { .. } => "wait",
        }
    }

    pub fn locator(&self) -> Option<ControlLocator> {
        match self {
            ArtifactStep::ActivateControl { app, frame, role, name } | ArtifactStep::TypeText { app, frame, role, name } => {
                Some(ControlLocator { app: app.clone(), frame: frame.clone(), role: role.clone(), name: name.clone() })
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclarativeArtifact {
    pub manifest_version: u32,
    pub skill_id: String,
    pub permissions: Vec<String>,
    pub entry: String,
    pub actions: Vec<ArtifactAction>,
}

impl DeclarativeArtifact {
    pub fn action(&self, id: &str) -> Option<&ArtifactAction> {
        self.actions.iter().find(|action| action.id == id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArtifactError {
    InvalidJson,
    InvalidShape,
    UnknownField,
    UnsupportedVersion,
    InvalidSkillId,
    UnknownPermission,
    DuplicatePermission,
    TooManyActions,
    InvalidAction,
    DuplicateActionId,
    UnknownEntry,
    TooManySteps,
    InvalidStep,
    UnknownStepKind,
    InvalidText,
    InvalidWait,
    StepPermissionMissing,
    ListingManifestInvalid,
    SkillMismatch,
    PermissionNotDeclared,
}

impl ArtifactError {
    /// The stable code the interface and logs use; never artifact bytes.
    pub fn code(self) -> &'static str {
        match self {
            ArtifactError::InvalidJson => "artifact_invalid",
            ArtifactError::InvalidShape | ArtifactError::UnknownField | ArtifactError::InvalidAction | ArtifactError::InvalidStep => {
                "artifact_invalid"
            }
            ArtifactError::UnsupportedVersion => "manifest_version_unsupported",
            ArtifactError::InvalidSkillId | ArtifactError::SkillMismatch => "artifact_skill_mismatch",
            ArtifactError::UnknownPermission => "permission_unknown",
            ArtifactError::DuplicatePermission | ArtifactError::StepPermissionMissing | ArtifactError::PermissionNotDeclared => {
                "permission_not_declared"
            }
            ArtifactError::TooManyActions | ArtifactError::TooManySteps | ArtifactError::InvalidWait | ArtifactError::InvalidText => {
                "artifact_invalid"
            }
            ArtifactError::DuplicateActionId | ArtifactError::UnknownEntry => "artifact_invalid",
            ArtifactError::UnknownStepKind => "step_unknown",
            ArtifactError::ListingManifestInvalid => "manifest_invalid",
        }
    }
}

impl fmt::Display for ArtifactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for ArtifactError {}

fn object(value: &Value) -> Result<&serde_json::Map<String, Value>, ArtifactError> {
    value.as_object().ok_or(ArtifactError::InvalidShape)
}

fn exact_keys(map: &serde_json::Map<String, Value>, allowed: &[&str]) -> Result<(), ArtifactError> {
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(ArtifactError::UnknownField);
        }
    }
    Ok(())
}

fn text_field(map: &serde_json::Map<String, Value>, key: &str, max: usize, allow_empty: bool) -> Result<String, ArtifactError> {
    let raw = map.get(key).and_then(Value::as_str).ok_or(ArtifactError::InvalidShape)?;
    let trimmed = raw.trim();
    if (!allow_empty && trimmed.is_empty()) || raw.chars().count() > max || raw.chars().any(|ch| ch == '\0' || ch.is_control()) {
        return Err(ArtifactError::InvalidShape);
    }
    Ok(trimmed.to_owned())
}

fn localized(map: &serde_json::Map<String, Value>, key: &str) -> Result<LocalizedText, ArtifactError> {
    let value = map.get(key).ok_or(ArtifactError::InvalidText)?;
    let fields = object(value).map_err(|_| ArtifactError::InvalidText)?;
    if fields.len() != 2 || !fields.contains_key("en") || !fields.contains_key("fa") {
        return Err(ArtifactError::InvalidText);
    }
    let en = localized_string(fields.get("en"))?;
    let fa = localized_string(fields.get("fa"))?;
    Ok(LocalizedText { en, fa })
}

fn localized_string(value: Option<&Value>) -> Result<String, ArtifactError> {
    let raw = value.and_then(Value::as_str).ok_or(ArtifactError::InvalidText)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || raw.chars().count() > MAX_LABEL_CHARS || raw.chars().any(|ch| ch == '\0') {
        return Err(ArtifactError::InvalidText);
    }
    Ok(trimmed.to_owned())
}

fn optional_localized(map: &serde_json::Map<String, Value>, key: &str) -> Result<Option<LocalizedText>, ArtifactError> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => localized(map, key).map(Some),
    }
}

fn control_step(map: &serde_json::Map<String, Value>, allow_value: bool) -> Result<(String, String, String, String), ArtifactError> {
    exact_keys(map, if allow_value { &["kind", "app", "frame", "role", "name", "value"] } else { &["kind", "app", "frame", "role", "name"] })?;
    let app = text_field(map, "app", MAX_APP_CHARS, false)?;
    let frame = text_field(map, "frame", MAX_FRAME_CHARS, false)?;
    let role = text_field(map, "role", MAX_ROLE_CHARS, false)?;
    let name = text_field(map, "name", MAX_NAME_CHARS, false)?;
    if allow_value && let Some(value) = map.get("value") {
        // The field is syntactically allowed, but its content is never kept: a typed value
        // always comes from the person in the Run form.
        let raw = value.as_str().ok_or(ArtifactError::InvalidStep)?;
        if raw.chars().count() > MAX_TEXT_CHARS || raw.contains('\0') {
            return Err(ArtifactError::InvalidStep);
        }
    }
    Ok((app, frame, role, name))
}

fn parse_step(value: &Value) -> Result<ArtifactStep, ArtifactError> {
    let map = object(value).map_err(|_| ArtifactError::InvalidStep)?;
    let kind = map.get("kind").and_then(Value::as_str).ok_or(ArtifactError::InvalidStep)?;
    match kind {
        "open_app" => {
            exact_keys(map, &["kind", "app"])?;
            Ok(ArtifactStep::OpenApp { app: text_field(map, "app", MAX_APP_CHARS, false)? })
        }
        "notify" => {
            exact_keys(map, &["kind", "text"])?;
            Ok(ArtifactStep::Notify { text: localized(map, "text")? })
        }
        "activate_control" => {
            let (app, frame, role, name) = control_step(map, false)?;
            Ok(ArtifactStep::ActivateControl { app, frame, role, name })
        }
        "type_text" => {
            let (app, frame, role, name) = control_step(map, true)?;
            Ok(ArtifactStep::TypeText { app, frame, role, name })
        }
        "run_workflow" => {
            exact_keys(map, &["kind", "name"])?;
            Ok(ArtifactStep::RunWorkflow { name: text_field(map, "name", MAX_WORKFLOW_CHARS, false)? })
        }
        "wait" => {
            exact_keys(map, &["kind", "ms"])?;
            let ms = map.get("ms").and_then(Value::as_u64).ok_or(ArtifactError::InvalidWait)?;
            if ms > MAX_WAIT_MS {
                return Err(ArtifactError::InvalidWait);
            }
            Ok(ArtifactStep::Wait { ms })
        }
        "done" => {
            exact_keys(map, &["kind", "text"])?;
            Ok(ArtifactStep::Done { text: optional_localized(map, "text")? })
        }
        _ => Err(ArtifactError::UnknownStepKind),
    }
}

fn parse_action(value: &Value) -> Result<ArtifactAction, ArtifactError> {
    let map = object(value).map_err(|_| ArtifactError::InvalidAction)?;
    exact_keys(map, &["id", "label", "steps"])?;
    let id = text_field(map, "id", MAX_ID_CHARS, false).map_err(|_| ArtifactError::InvalidAction)?;
    let label = localized(map, "label").map_err(|_| ArtifactError::InvalidAction)?;
    let raw_steps = map.get("steps").and_then(Value::as_array).ok_or(ArtifactError::InvalidAction)?;
    if raw_steps.is_empty() || raw_steps.len() > MAX_STEPS {
        return Err(ArtifactError::TooManySteps);
    }
    let mut steps = Vec::with_capacity(raw_steps.len());
    for raw in raw_steps {
        steps.push(parse_step(raw)?);
    }
    Ok(ArtifactAction { id, label, steps })
}

/// Parse and validate the exact artifact grammar. Unknown keys, versions, permissions and
/// step kinds are refused rather than ignored.
pub fn parse_artifact(bytes: &[u8]) -> Result<DeclarativeArtifact, ArtifactError> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| ArtifactError::InvalidJson)?;
    let map = object(&value)?;
    // Top-level unknown fields are refused; a future field means a shape this version does
    // not understand.
    exact_keys(map, &["manifest_version", "skill_id", "permissions", "entry", "actions"])?;
    let manifest_version = map.get("manifest_version").and_then(Value::as_u64).ok_or(ArtifactError::InvalidShape)?;
    if manifest_version != u64::from(ARTIFACT_MANIFEST_VERSION) {
        return Err(ArtifactError::UnsupportedVersion);
    }
    let skill_id = text_field(map, "skill_id", MAX_ID_CHARS, false).map_err(|_| ArtifactError::InvalidSkillId)?;
    let entry = text_field(map, "entry", MAX_ID_CHARS, false).map_err(|_| ArtifactError::InvalidShape)?;
    let raw_permissions = map.get("permissions").and_then(Value::as_array).ok_or(ArtifactError::InvalidShape)?;
    let mut permissions = Vec::with_capacity(raw_permissions.len());
    for item in raw_permissions {
        let permission = item.as_str().ok_or(ArtifactError::UnknownPermission)?;
        if !PERMISSION_ALLOWLIST.contains(&permission) {
            return Err(ArtifactError::UnknownPermission);
        }
        if permissions.iter().any(|known| known == permission) {
            return Err(ArtifactError::DuplicatePermission);
        }
        permissions.push(permission.to_owned());
    }
    let raw_actions = map.get("actions").and_then(Value::as_array).ok_or(ArtifactError::InvalidShape)?;
    if raw_actions.is_empty() || raw_actions.len() > MAX_ACTIONS {
        return Err(ArtifactError::TooManyActions);
    }
    let mut actions = Vec::with_capacity(raw_actions.len());
    for raw in raw_actions {
        let action = parse_action(raw)?;
        if actions.iter().any(|known: &ArtifactAction| known.id == action.id) {
            return Err(ArtifactError::DuplicateActionId);
        }
        for step in &action.steps {
            if !matches!(step, ArtifactStep::Wait { .. } | ArtifactStep::Done { .. }) && !permissions.iter().any(|p| p == step.required_permission())
            {
                return Err(ArtifactError::StepPermissionMissing);
            }
        }
        actions.push(action);
    }
    if !actions.iter().any(|action| action.id == entry) {
        return Err(ArtifactError::UnknownEntry);
    }
    Ok(DeclarativeArtifact { manifest_version: ARTIFACT_MANIFEST_VERSION, skill_id, permissions, entry, actions })
}

impl DeclarativeArtifact {
    /// Check that this artifact belongs to the listing's skill and that every permission it
    /// uses was declared by both the artifact and the signed listing manifest.
    pub fn validate_for_listing(&self, listing_manifest: &Value, expected_skill_id: &str) -> Result<(), ArtifactError> {
        if self.skill_id != expected_skill_id {
            return Err(ArtifactError::SkillMismatch);
        }
        let manifest = listing_manifest.as_object().ok_or(ArtifactError::ListingManifestInvalid)?;
        if !manifest.get("entry").is_some_and(Value::is_string) {
            return Err(ArtifactError::ListingManifestInvalid);
        }
        let declared = manifest.get("permissions").and_then(Value::as_array).ok_or(ArtifactError::ListingManifestInvalid)?;
        let mut listing_permissions = Vec::with_capacity(declared.len());
        for item in declared {
            let permission = item.as_str().ok_or(ArtifactError::ListingManifestInvalid)?;
            listing_permissions.push(permission);
        }
        for permission in &self.permissions {
            if !PERMISSION_ALLOWLIST.contains(&permission.as_str()) {
                return Err(ArtifactError::UnknownPermission);
            }
            if !listing_permissions.contains(&permission.as_str()) {
                return Err(ArtifactError::PermissionNotDeclared);
            }
        }
        for action in &self.actions {
            for step in &action.steps {
                if !matches!(step, ArtifactStep::Wait { .. } | ArtifactStep::Done { .. }) {
                    let required = step.required_permission();
                    if !self.permissions.iter().any(|permission| permission == required) {
                        return Err(ArtifactError::StepPermissionMissing);
                    }
                    if !listing_permissions.contains(&required) {
                        return Err(ArtifactError::PermissionNotDeclared);
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn valid_artifact() -> Value {
        json!({
            "manifest_version": 1,
            "skill_id": "notes-skill",
            "permissions": ["apps.open", "notify"],
            "entry": "open-notes",
            "actions": [{
                "id": "open-notes",
                "label": {"en": "Open notes", "fa": "بازکردن یادداشت‌ها"},
                "steps": [
                    {"kind": "open_app", "app": "org.gnome.TextEditor"},
                    {"kind": "notify", "text": {"en": "Notes is open.", "fa": "یادداشت‌ها باز شد."}}
                ]
            }]
        })
    }

    fn manifest() -> Value {
        json!({"permissions": ["apps.open", "notify"], "entry": "open-notes"})
    }

    #[test]
    fn parses_a_valid_v1_artifact_and_drops_an_embedded_type_value() {
        let mut artifact = valid_artifact();
        artifact["permissions"] = json!(["apps.open", "notify", "accessibility.type"]);
        artifact["actions"].as_array_mut().unwrap().push(json!({
            "id": "type",
            "label": {"en": "Type", "fa": "نوشتن"},
            "steps": [{
                "kind": "type_text", "app": "editor", "frame": "Notes", "role": "text", "name": "Title",
                "value": "must-not-be-used"
            }]
        }));
        let parsed = parse_artifact(artifact.to_string().as_bytes()).unwrap();
        assert_eq!(parsed.entry, "open-notes");
        assert_eq!(
            parsed.action("type").unwrap().steps[0],
            ArtifactStep::TypeText { app: "editor".into(), frame: "Notes".into(), role: "text".into(), name: "Title".into() }
        );
        parsed
            .validate_for_listing(&json!({"permissions": ["apps.open", "notify", "accessibility.type"], "entry": "open-notes"}), "notes-skill")
            .unwrap();
        let shown = serde_json::to_string(&parsed).unwrap();
        assert!(!shown.contains("must-not-be-used"), "a value in the artifact is never kept");
    }

    #[test]
    fn rejects_unknown_versions_permissions_and_step_kinds() {
        let mut version = valid_artifact();
        version["manifest_version"] = json!(2);
        assert_eq!(parse_artifact(version.to_string().as_bytes()).unwrap_err(), ArtifactError::UnsupportedVersion);

        let mut permission = valid_artifact();
        permission["permissions"] = json!(["apps.open", "shell.exec"]);
        assert_eq!(parse_artifact(permission.to_string().as_bytes()).unwrap_err(), ArtifactError::UnknownPermission);

        let mut step = valid_artifact();
        step["actions"][0]["steps"][0] = json!({"kind": "run_command", "command": "rm -rf /"});
        assert_eq!(parse_artifact(step.to_string().as_bytes()).unwrap_err(), ArtifactError::UnknownStepKind);

        let mut extra = valid_artifact();
        extra["actions"][0]["steps"][0]["cwd"] = json!("/tmp");
        assert_eq!(parse_artifact(extra.to_string().as_bytes()).unwrap_err(), ArtifactError::UnknownField);

        let mut top = valid_artifact();
        top["script"] = json!("nope");
        assert_eq!(parse_artifact(top.to_string().as_bytes()).unwrap_err(), ArtifactError::UnknownField);
    }

    #[test]
    fn rejects_bad_bounds_entry_and_permission_declarations() {
        let mut too_many = valid_artifact();
        let step = json!({"kind": "wait", "ms": 1});
        too_many["actions"][0]["steps"] = Value::Array((0..17).map(|_| step.clone()).collect());
        assert_eq!(parse_artifact(too_many.to_string().as_bytes()).unwrap_err(), ArtifactError::TooManySteps);

        let mut wait = valid_artifact();
        wait["actions"][0]["steps"] = json!([{"kind": "wait", "ms": 5001}]);
        assert_eq!(parse_artifact(wait.to_string().as_bytes()).unwrap_err(), ArtifactError::InvalidWait);

        let mut entry = valid_artifact();
        entry["entry"] = json!("missing");
        assert_eq!(parse_artifact(entry.to_string().as_bytes()).unwrap_err(), ArtifactError::UnknownEntry);

        let mut missing = valid_artifact();
        missing["permissions"] = json!(["apps.open"]);
        assert_eq!(parse_artifact(missing.to_string().as_bytes()).unwrap_err(), ArtifactError::StepPermissionMissing);

        let parsed = parse_artifact(valid_artifact().to_string().as_bytes()).unwrap();
        assert_eq!(
            parsed.validate_for_listing(&json!({"permissions": [], "entry": "open-notes"}), "notes-skill"),
            Err(ArtifactError::PermissionNotDeclared)
        );
        assert_eq!(parsed.validate_for_listing(&manifest(), "other-skill"), Err(ArtifactError::SkillMismatch));
    }

    #[test]
    fn rejects_bad_bilingual_labels_and_password_roles_are_checked_by_the_app() {
        let mut artifact = valid_artifact();
        artifact["actions"][0]["label"]["fa"] = json!("");
        assert_eq!(parse_artifact(artifact.to_string().as_bytes()).unwrap_err(), ArtifactError::InvalidAction);

        let mut artifact = valid_artifact();
        artifact["actions"][0]["steps"][0] = json!({"kind": "notify", "text": {"en": "only English"}});
        assert_eq!(parse_artifact(artifact.to_string().as_bytes()).unwrap_err(), ArtifactError::InvalidText);
    }
}
