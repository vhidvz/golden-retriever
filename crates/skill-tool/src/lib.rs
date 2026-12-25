//! Publisher tool for executable marketplace skills.
//!
//! It reuses the strict version-2 manifest and `GRSK2\0` container code from
//! `gateway-marketplace`; no schema is duplicated here. It holds no signing key and accepts no
//! credential. `check` validates a manifest and component and prints a review summary; `pack`
//! validates, emits the canonical public manifest and writes a deterministic container.
//!
//! Binary imports and exports are not inspected in this phase: there is no WASM parser in the
//! dependency graph yet and the tool does not guess. The summary says so explicitly
//! (`import_export_inspection: "unavailable"`), and phase 3 adds the runtime-side check.

use gateway_marketplace::{
    ExecutableError, ExecutableManifest, build_executable_container, parse_executable_container, parse_executable_manifest, verify_component_bytes,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub enum ToolError {
    Io { operation: &'static str, path: PathBuf, source: io::Error },
    Manifest(ExecutableError),
    Component(ExecutableError),
    Container(ExecutableError),
    OutputExists(PathBuf),
    Usage(String),
}

impl ToolError {
    /// A stable code for the error line; never artifact content or a secret.
    pub fn code(&self) -> &'static str {
        match self {
            ToolError::Io { .. } => "io_error",
            ToolError::Manifest(error) | ToolError::Component(error) | ToolError::Container(error) => error.code(),
            ToolError::OutputExists(_) => "output_exists",
            ToolError::Usage(_) => "usage",
        }
    }

    /// A short human message containing only paths, codes and operating-system errors.
    pub fn message(&self) -> String {
        match self {
            ToolError::Io { operation, path, source } => format!("{operation} {}: {source}", path.display()),
            ToolError::Manifest(error) => format!("manifest is not valid: {}", error.code()),
            ToolError::Component(error) => format!("component does not match the manifest: {}", error.code()),
            ToolError::Container(error) => format!("container is not valid: {}", error.code()),
            ToolError::OutputExists(path) => format!("output already exists (use --force): {}", path.display()),
            ToolError::Usage(message) => message.clone(),
        }
    }
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for ToolError {}

fn read_file(operation: &'static str, path: &Path) -> Result<Vec<u8>, ToolError> {
    fs::read(path).map_err(|source| ToolError::Io { operation, path: path.to_path_buf(), source })
}

fn write_output(path: &Path, bytes: &[u8], force: bool) -> Result<(), ToolError> {
    if force {
        return fs::write(path, bytes).map_err(|source| ToolError::Io { operation: "write", path: path.to_path_buf(), source });
    }
    let mut file = match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => file,
        Err(source) if source.kind() == io::ErrorKind::AlreadyExists => return Err(ToolError::OutputExists(path.to_path_buf())),
        Err(source) => return Err(ToolError::Io { operation: "create", path: path.to_path_buf(), source }),
    };
    file.write_all(bytes).map_err(|source| ToolError::Io { operation: "write", path: path.to_path_buf(), source })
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

fn load_validated(manifest_path: &Path, component_path: &Path) -> Result<(ExecutableManifest, Vec<u8>, Vec<u8>), ToolError> {
    let manifest_bytes = read_file("read manifest", manifest_path)?;
    let manifest = parse_executable_manifest(&manifest_bytes).map_err(ToolError::Manifest)?;
    let component = read_file("read component", component_path)?;
    verify_component_bytes(&manifest, &component).map_err(ToolError::Component)?;
    let container = build_executable_container(&manifest, &component).map_err(ToolError::Container)?;
    // Round-trip through the app's parser so `check` proves the exact `GRSK2` framing, header
    // equality and component size/hash rather than only the pieces.
    let manifest_value = manifest.to_json_value();
    parse_executable_container(&container, &manifest_value, &manifest.skill_id).map_err(ToolError::Container)?;
    Ok((manifest, component, container))
}

/// Validate a manifest and raw component and return the review summary as JSON.
pub fn check(manifest_path: &Path, component_path: &Path) -> Result<Value, ToolError> {
    let (manifest, component, container) = load_validated(manifest_path, component_path)?;
    let actions: Vec<Value> =
        manifest.actions.iter().map(|action| json!({"id": action.id, "label": action.label, "inputs": action.inputs.len()})).collect();
    let header_bytes = container.len() - component.len() - 6 - 4;
    Ok(json!({
        "ok": true,
        "skill_id": manifest.skill_id,
        "manifest_version": manifest.manifest_version,
        "runtime": manifest.runtime,
        "entry": manifest.entry,
        "component": {
            "format": manifest.component.format,
            "world": manifest.component.world,
            "sha256": manifest.component.sha256,
            "size": manifest.component.size,
        },
        "permissions": manifest.permissions,
        "limits": {
            "timeout_ms": manifest.limits.timeout_ms,
            "memory_mib": manifest.limits.memory_mib,
            "output_bytes": manifest.limits.output_bytes,
        },
        "actions": actions,
        "container": {
            "magic": "GRSK2",
            "header_bytes": header_bytes,
            "roundtrip": "ok",
        },
        "imports": Value::Null,
        "exports": Value::Null,
        "import_export_inspection": "unavailable",
    }))
}

pub struct PackOptions {
    pub manifest: PathBuf,
    pub component: PathBuf,
    pub out: PathBuf,
    pub public_manifest: Option<PathBuf>,
    pub force: bool,
}

/// Validate, write the deterministic `GRSK2` container and optionally the canonical public
/// manifest, and return the paths and hashes as JSON.
pub fn pack(options: &PackOptions) -> Result<Value, ToolError> {
    let (manifest, _component, container) = load_validated(&options.manifest, &options.component)?;
    let public_manifest = manifest.canonical_json().map_err(ToolError::Manifest)?;

    if !options.force {
        for path in std::iter::once(&options.out).chain(options.public_manifest.iter()) {
            if path.exists() {
                return Err(ToolError::OutputExists(path.clone()));
            }
        }
    }
    write_output(&options.out, &container, options.force)?;
    if let Some(path) = &options.public_manifest {
        write_output(path, &public_manifest, options.force)?;
    }

    Ok(json!({
        "ok": true,
        "skill_id": manifest.skill_id,
        "package": {
            "path": options.out.display().to_string(),
            "sha256": sha256_hex(&container),
            "size": container.len(),
        },
        "component": {
            "sha256": manifest.component.sha256,
            "size": manifest.component.size,
        },
        "manifest": {
            "sha256": sha256_hex(&public_manifest),
            "path": options.public_manifest.as_ref().map(|path| path.display().to_string()),
        },
    }))
}
