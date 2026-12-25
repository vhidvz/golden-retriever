//! End-to-end tests of the `skill-tool` binary.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

const BIN: &str = env!("CARGO_BIN_EXE_skill-tool");
const COMPONENT: &[u8] = b"\x00asm\x01\x00\x00\x00skill-tool-fixture-component-v1";

struct Temp {
    path: PathBuf,
}

impl Temp {
    fn new(name: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("skill-tool-test-{name}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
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

fn valid_manifest(component: &[u8]) -> Value {
    json!({
        "manifest_version": 2,
        "runtime": "wasm-component",
        "skill_id": "notes-summary",
        "entry": "summarize",
        "permissions": ["files.read", "notify"],
        "limits": {"timeout_ms": 10000, "memory_mib": 64, "output_bytes": 65536},
        "actions": [{
            "id": "summarize",
            "label": {"en": "Summarize a file", "fa": "خلاصه کردن یک فایل"},
            "inputs": [{
                "id": "path",
                "label": {"en": "File", "fa": "فایل"},
                "kind": "text",
                "required": true,
                "max_chars": 500
            }]
        }],
        "component": {
            "format": "gr-wasm-component-v1",
            "world": "buddy:skill/run@1.0.0",
            "sha256": sha256_hex(component),
            "size": component.len()
        }
    })
}

fn write_case(temp: &Temp, manifest: &Value, component: &[u8]) -> (PathBuf, PathBuf) {
    let manifest_path = temp.join("manifest.json");
    let component_path = temp.join("component.wasm");
    fs::write(&manifest_path, serde_json::to_vec_pretty(manifest).unwrap()).unwrap();
    fs::write(&component_path, component).unwrap();
    (manifest_path, component_path)
}

fn run(args: &[&str]) -> Output {
    Command::new(BIN).args(args).output().unwrap()
}

fn stderr_json(output: &Output) -> Value {
    let stderr = String::from_utf8_lossy(&output.stderr);
    serde_json::from_str(stderr.trim()).unwrap_or_else(|_| panic!("stderr is not one JSON line: {stderr}"))
}

fn arg(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn check_validates_and_states_import_inspection_is_unavailable() {
    let temp = Temp::new("check");
    let manifest = valid_manifest(COMPONENT);
    let (manifest_path, component_path) = write_case(&temp, &manifest, COMPONENT);
    let output = run(&["check", "--manifest", arg(&manifest_path), "--component", arg(&component_path)]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let summary: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(summary["ok"], true);
    assert_eq!(summary["skill_id"], "notes-summary");
    assert_eq!(summary["manifest_version"], 2);
    assert_eq!(summary["runtime"], "wasm-component");
    assert_eq!(summary["entry"], "summarize");
    assert_eq!(summary["permissions"], json!(["files.read", "notify"]));
    assert_eq!(summary["limits"], json!({"timeout_ms": 10000, "memory_mib": 64, "output_bytes": 65536}));
    assert_eq!(summary["component"]["format"], "gr-wasm-component-v1");
    assert_eq!(summary["component"]["world"], "buddy:skill/run@1.0.0");
    assert_eq!(summary["component"]["sha256"], sha256_hex(COMPONENT));
    assert_eq!(summary["component"]["size"], COMPONENT.len());
    assert_eq!(summary["container"]["magic"], "GRSK2");
    assert_eq!(summary["container"]["roundtrip"], "ok");
    assert_eq!(summary["imports"], Value::Null);
    assert_eq!(summary["exports"], Value::Null);
    assert_eq!(summary["import_export_inspection"], "unavailable");

    let text = String::from_utf8_lossy(&output.stdout);
    assert!(!text.contains("PRIVATE KEY"), "summary never contains key material");
    let mut keys: Vec<&str> = summary.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "actions",
            "component",
            "container",
            "entry",
            "exports",
            "import_export_inspection",
            "imports",
            "limits",
            "manifest_version",
            "ok",
            "permissions",
            "runtime",
            "skill_id"
        ]
    );
}

#[test]
fn pack_is_deterministic_emits_canonical_manifest_and_refuses_existing_output() {
    let temp = Temp::new("pack");
    let manifest = valid_manifest(COMPONENT);
    let (manifest_path, component_path) = write_case(&temp, &manifest, COMPONENT);
    let package = temp.join("package.grsk2");
    let public_manifest = temp.join("manifest.public.json");

    let output = run(&[
        "pack",
        "--manifest",
        arg(&manifest_path),
        "--component",
        arg(&component_path),
        "--out",
        arg(&package),
        "--public-manifest",
        arg(&public_manifest),
    ]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let summary: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(summary["ok"], true);
    assert_eq!(summary["package"]["path"], arg(&package));
    let package_bytes = fs::read(&package).unwrap();
    assert_eq!(summary["package"]["sha256"], sha256_hex(&package_bytes));
    assert_eq!(summary["package"]["size"], package_bytes.len());
    assert_eq!(summary["component"]["sha256"], sha256_hex(COMPONENT));
    assert_eq!(summary["component"]["size"], COMPONENT.len());
    assert_eq!(summary["manifest"]["path"], arg(&public_manifest));
    assert_eq!(&package_bytes[..6], b"GRSK2\0");
    let header_len = u32::from_be_bytes(package_bytes[6..10].try_into().unwrap()) as usize;
    let header = &package_bytes[10..10 + header_len];
    let public_bytes = fs::read(&public_manifest).unwrap();
    assert_eq!(header, public_bytes.as_slice());
    assert_eq!(summary["manifest"]["sha256"], sha256_hex(&public_bytes));
    let header_text = std::str::from_utf8(header).unwrap();
    assert!(header_text.starts_with("{\"actions\":"), "header keys are sorted and compact: {header_text}");
    assert!(!header_text.contains(": "), "header JSON is compact");
    let parsed: Value = serde_json::from_slice(header).unwrap();
    assert_eq!(parsed["skill_id"], "notes-summary");
    assert_eq!(parsed["component"]["sha256"], sha256_hex(COMPONENT));
    assert_eq!(&package_bytes[10 + header_len..], COMPONENT);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("PRIVATE KEY"));

    // A second pack of the same inputs produces identical bytes.
    let package_two = temp.join("package-two.grsk2");
    let output = run(&["pack", "--manifest", arg(&manifest_path), "--component", arg(&component_path), "--out", arg(&package_two)]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(fs::read(&package_two).unwrap(), package_bytes);

    // Existing output is refused unless --force is given, and the existing file is untouched.
    fs::write(&package, b"keep me").unwrap();
    let refused = run(&["pack", "--manifest", arg(&manifest_path), "--component", arg(&component_path), "--out", arg(&package)]);
    assert!(!refused.status.success());
    assert_eq!(stderr_json(&refused)["code"], "output_exists");
    assert_eq!(fs::read(&package).unwrap(), b"keep me");

    let forced = run(&["pack", "--manifest", arg(&manifest_path), "--component", arg(&component_path), "--out", arg(&package), "--force"]);
    assert!(forced.status.success(), "{}", String::from_utf8_lossy(&forced.stderr));
    assert_eq!(fs::read(&package).unwrap(), package_bytes);

    // An existing public manifest is also refused, and no package is written before the check.
    let untouched_package = temp.join("untouched.grsk2");
    let refused = run(&[
        "pack",
        "--manifest",
        arg(&manifest_path),
        "--component",
        arg(&component_path),
        "--out",
        arg(&untouched_package),
        "--public-manifest",
        arg(&public_manifest),
    ]);
    assert!(!refused.status.success());
    assert_eq!(stderr_json(&refused)["code"], "output_exists");
    assert!(!untouched_package.exists());
}

#[test]
fn pack_rejects_mismatched_oversized_and_invalid_manifests_without_writing_output() {
    let temp = Temp::new("reject");

    // Component differs from the declared hash.
    let manifest = valid_manifest(COMPONENT);
    let (manifest_path, component_path) = write_case(&temp, &manifest, COMPONENT);
    fs::write(&component_path, b"\x00asm\x01\x00\x00\x00different").unwrap();
    let out = temp.join("hash-mismatch.grsk2");
    let output = run(&["pack", "--manifest", arg(&manifest_path), "--component", arg(&component_path), "--out", arg(&out)]);
    assert!(!output.status.success());
    assert_eq!(stderr_json(&output)["code"], "skill_invalid");
    assert!(!out.exists());

    // Oversized declared component.
    let mut oversized = valid_manifest(COMPONENT);
    oversized["component"]["size"] = json!(4 * 1024 * 1024 + 1);
    let (manifest_path, component_path) = write_case(&temp, &oversized, COMPONENT);
    let out = temp.join("oversized.grsk2");
    let output = run(&["pack", "--manifest", arg(&manifest_path), "--component", arg(&component_path), "--out", arg(&out)]);
    assert!(!output.status.success());
    assert_eq!(stderr_json(&output)["code"], "artifact_invalid");
    assert!(!out.exists());

    // Unknown permission.
    let mut permission = valid_manifest(COMPONENT);
    permission["permissions"] = json!(["files.read", "shell.exec"]);
    let (manifest_path, component_path) = write_case(&temp, &permission, COMPONENT);
    let out = temp.join("permission.grsk2");
    let output = run(&["pack", "--manifest", arg(&manifest_path), "--component", arg(&component_path), "--out", arg(&out)]);
    assert!(!output.status.success());
    assert_eq!(stderr_json(&output)["code"], "permission_unknown");
    assert!(!out.exists());

    // Wrong WIT world.
    let mut world = valid_manifest(COMPONENT);
    world["component"]["world"] = json!("buddy:skill/other@1.0.0");
    let (manifest_path, component_path) = write_case(&temp, &world, COMPONENT);
    let out = temp.join("world.grsk2");
    let output = run(&["pack", "--manifest", arg(&manifest_path), "--component", arg(&component_path), "--out", arg(&out)]);
    assert!(!output.status.success());
    assert_eq!(stderr_json(&output)["code"], "artifact_invalid");
    assert!(!out.exists());

    // Unknown manifest field.
    let mut extra = valid_manifest(COMPONENT);
    extra["script"] = json!("nope");
    let (manifest_path, component_path) = write_case(&temp, &extra, COMPONENT);
    let out = temp.join("extra.grsk2");
    let output = run(&["pack", "--manifest", arg(&manifest_path), "--component", arg(&component_path), "--out", arg(&out)]);
    assert!(!output.status.success());
    assert_eq!(stderr_json(&output)["code"], "artifact_invalid");
    assert!(!out.exists());

    // The same refusals apply to check.
    let check = run(&["check", "--manifest", arg(&manifest_path), "--component", arg(&component_path)]);
    assert!(!check.status.success());
    assert_eq!(stderr_json(&check)["code"], "artifact_invalid");
}

#[test]
fn usage_and_missing_files_fail_with_stable_codes() {
    let no_args = run(&[]);
    assert!(!no_args.status.success());
    assert_eq!(stderr_json(&no_args)["code"], "usage");

    let temp = Temp::new("usage");
    let missing = temp.join("missing.json");
    let output = run(&["check", "--manifest", arg(&missing), "--component", arg(&missing)]);
    assert!(!output.status.success());
    let error = stderr_json(&output);
    assert_eq!(error["code"], "io_error");
    assert_eq!(error.as_object().unwrap().len(), 3, "error line has only ok, code and message");

    let output = run(&["pack", "--manifest", arg(&missing), "--component", arg(&missing)]);
    assert!(!output.status.success());
    assert_eq!(stderr_json(&output)["code"], "usage");

    let help = run(&["--help"]);
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("USAGE:"));
}
