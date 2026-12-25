//! Owner-written helpers: a JSON manifest, run as argv entries only.
//!
//! A helper never passes through a shell: every `{placeholder}` becomes one argument, the
//! program must resolve to a real file, and the working folder stays inside the manifest's
//! folder or an approved one. A run always asks; the command layer holds that rule.

use super::{Permissions, SkillFailure, platform};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_TIMEOUT_SECS: u64 = 600;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Helper {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub arguments: Vec<String>,
    pub command: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    #[serde(default = "default_risk")]
    pub risk: String,
    #[serde(default)]
    pub dry_run: Option<Vec<String>>,
    #[serde(default)]
    pub sandbox: bool,
    #[serde(default)]
    pub verify: Option<Vec<String>>,
    /// The manifest's own path; never written back.
    #[serde(skip)]
    pub source: PathBuf,
}

fn default_timeout() -> u64 {
    120
}

fn default_risk() -> String {
    "changes".into()
}

/// What the page lists: a valid helper, or the file and why it is not.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct HelperView {
    pub name: String,
    pub description: String,
    pub arguments: Vec<String>,
    pub risk: String,
    pub sandbox: bool,
    pub sandbox_available: bool,
    pub file: String,
    pub error: Option<String>,
}

/// Exactly what a dry run would execute.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct HelperPreview {
    pub helper: String,
    pub argv: Vec<String>,
    pub cwd: String,
    pub sandbox: bool,
    pub risk: String,
    pub verify: Option<Vec<String>>,
}

/// A sandbox is bubblewrap on Linux; no other platform in scope provides one.
pub fn sandbox_available() -> bool {
    #[cfg(unix)]
    {
        which("bwrap").is_some()
    }
    #[cfg(not(unix))]
    {
        false
    }
}

#[cfg(unix)]
fn which(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|paths| std::env::split_paths(&paths).map(|dir| dir.join(name)).find(|candidate| candidate.is_file()))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 60 && name.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

fn placeholders(value: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = value;
    while let Some(start) = rest.find('{') {
        rest = &rest[start + 1..];
        let Some(end) = rest.find('}') else { break };
        let name = &rest[..end];
        if !name.is_empty() && !found.iter().any(|item| item == name) {
            found.push(name.to_string());
        }
        rest = &rest[end + 1..];
    }
    found
}

fn resolve_program(source: &Path, program: &str) -> Result<PathBuf, SkillFailure> {
    let path = Path::new(program);
    let joined = if path.is_absolute() { path.to_path_buf() } else { source.join(path) };
    let real = joined.canonicalize().map_err(|_| SkillFailure::new("missing_program", joined.display().to_string()))?;
    if !real.is_file() {
        return Err(SkillFailure::new("missing_program", real.display().to_string()));
    }
    Ok(real)
}

fn validate(helper: &Helper, source_dir: &Path) -> Result<(), &'static str> {
    if !valid_name(&helper.name) {
        return Err("bad_name");
    }
    if helper.description.trim().is_empty() {
        return Err("no_description");
    }
    if helper.command.is_empty() || helper.command.iter().any(|word| word.trim().is_empty()) {
        return Err("no_command");
    }
    if helper.timeout_secs == 0 || helper.timeout_secs > MAX_TIMEOUT_SECS {
        return Err("bad_timeout");
    }
    if !matches!(helper.risk.as_str(), "looks" | "changes" | "sensitive") {
        return Err("bad_risk");
    }
    let unique: BTreeSet<&String> = helper.arguments.iter().collect();
    if unique.len() != helper.arguments.len() || helper.arguments.iter().any(|arg| !valid_name(arg)) {
        return Err("bad_arguments");
    }
    for word in helper.command.iter().chain(helper.dry_run.iter().flatten()).chain(helper.verify.iter().flatten()).chain(helper.cwd.iter()) {
        for name in placeholders(word) {
            if !helper.arguments.contains(&name) {
                return Err("undeclared_argument");
            }
        }
    }
    if helper.dry_run.as_ref().is_some_and(Vec::is_empty) {
        return Err("no_dry_run");
    }
    if helper.verify.as_ref().is_some_and(Vec::is_empty) {
        return Err("no_verify");
    }
    resolve_program(source_dir, &helper.command[0]).map_err(|error| error.code)?;
    if let Some(verify) = &helper.verify {
        resolve_program(source_dir, &verify[0]).map_err(|error| error.code)?;
    }
    if helper.sandbox && !sandbox_available() {
        return Err("sandbox_unavailable");
    }
    Ok(())
}

/// Every manifest in the folder, in file-name order; an invalid file is a row, not a failure.
pub fn load_all(dir: &Path) -> Vec<HelperView> {
    let mut views = Vec::new();
    let mut names: BTreeSet<String> = BTreeSet::new();
    let mut paths: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .collect();
    paths.sort();
    for path in paths {
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(_) => {
                views.push(broken(&path, "unreadable"));
                continue;
            }
        };
        let mut helper: Helper = match serde_json::from_str(&text) {
            Ok(helper) => helper,
            Err(_) => {
                views.push(broken(&path, "unreadable"));
                continue;
            }
        };
        helper.source = path.clone();
        let source_dir = path.parent().unwrap_or(dir).to_path_buf();
        let error = validate(&helper, &source_dir).err();
        let error = match (error, names.contains(&helper.name)) {
            (Some(code), _) => Some(code),
            (None, true) => Some("duplicate_name"),
            (None, false) => {
                names.insert(helper.name.clone());
                None
            }
        };
        views.push(HelperView {
            name: helper.name,
            description: helper.description,
            arguments: helper.arguments,
            risk: helper.risk,
            sandbox: helper.sandbox,
            sandbox_available: sandbox_available(),
            file: path.display().to_string(),
            error: error.map(str::to_string),
        });
    }
    views
}

fn broken(path: &Path, code: &str) -> HelperView {
    HelperView {
        name: path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default(),
        description: String::new(),
        arguments: Vec::new(),
        risk: default_risk(),
        sandbox: false,
        sandbox_available: sandbox_available(),
        file: path.display().to_string(),
        error: Some(code.to_string()),
    }
}

/// The named helper, or the reason it cannot run.
pub fn find(dir: &Path, name: &str) -> Result<Helper, SkillFailure> {
    let mut found = None;
    for view in load_all(dir) {
        if view.name != name {
            continue;
        }
        if let Some(error) = view.error {
            return Err(SkillFailure::new("helper_invalid", format!("{}: {error}", view.file)));
        }
        if found.is_some() {
            return Err(SkillFailure::new("duplicate_name", name));
        }
        let path = PathBuf::from(&view.file);
        let mut helper: Helper =
            serde_json::from_str(&fs::read_to_string(&path).map_err(|error| SkillFailure::new("unreadable", error.to_string()))?)
                .map_err(|error| SkillFailure::new("unreadable", error.to_string()))?;
        helper.source = path;
        found = Some(helper);
    }
    found.ok_or_else(|| SkillFailure::new("no_helper", name))
}

fn values_for(helper: &Helper, values: &BTreeMap<String, String>) -> Result<(), SkillFailure> {
    for argument in &helper.arguments {
        if values.get(argument).is_none_or(|value| value.is_empty()) {
            return Err(SkillFailure::new("missing_argument", argument));
        }
    }
    for key in values.keys() {
        if !helper.arguments.contains(key) {
            return Err(SkillFailure::new("undeclared_argument", key));
        }
    }
    Ok(())
}

fn substitute(value: &str, values: &BTreeMap<String, String>) -> String {
    let mut result = value.to_string();
    for (name, value) in values {
        result = result.replace(&format!("{{{name}}}"), value);
    }
    result
}

fn argv_for(
    helper: &Helper,
    raw: &[String],
    values: &BTreeMap<String, String>,
    permissions: &Permissions,
) -> Result<(PathBuf, Vec<String>, PathBuf), SkillFailure> {
    values_for(helper, values)?;
    if raw.is_empty() {
        return Err(SkillFailure::new("no_command", helper.name.clone()));
    }
    let source = helper.source.parent().unwrap_or(Path::new("."));
    // Compare canonical paths on both sides: on Windows canonicalize adds a `\\?\` prefix
    // that a plain manifest path does not carry, and a linked folder differs on Unix.
    let source = source.canonicalize().unwrap_or_else(|_| source.to_path_buf());
    let program = resolve_program(&source, &raw[0])?;
    let mut argv: Vec<String> = raw.iter().map(|word| substitute(word, values)).collect();
    argv[0] = program.to_string_lossy().into_owned();
    let cwd = match &helper.cwd {
        Some(cwd) => {
            let path = PathBuf::from(substitute(cwd, values));
            let path = if path.is_absolute() { path } else { source.join(path) };
            let real = path.canonicalize().map_err(|_| SkillFailure::new("bad_cwd", path.display().to_string()))?;
            let allowed = real.starts_with(source)
                || permissions.folders.iter().filter_map(|folder| folder.canonicalize().ok()).any(|folder| real.starts_with(folder));
            if !allowed {
                return Err(SkillFailure::new("cwd_outside", real.display().to_string()));
            }
            real
        }
        None => source.to_path_buf(),
    };
    Ok((program, argv, cwd))
}

fn preview_of(helper: &Helper, raw: &[String], values: &BTreeMap<String, String>, permissions: &Permissions) -> Result<HelperPreview, SkillFailure> {
    let (_program, argv, cwd) = argv_for(helper, raw, values, permissions)?;
    Ok(HelperPreview {
        helper: helper.name.clone(),
        argv,
        cwd: cwd.display().to_string(),
        sandbox: helper.sandbox,
        risk: helper.risk.clone(),
        verify: helper.verify.clone(),
    })
}

/// The manifest's dry-run command, or its command when it names none.
pub fn dry_run(helper: &Helper, values: &BTreeMap<String, String>, permissions: &Permissions) -> Result<HelperPreview, SkillFailure> {
    preview_of(helper, helper.dry_run.as_ref().unwrap_or(&helper.command), values, permissions)
}

/// The argv that the approval sheet shows and the run must execute; a dry run may differ.
pub fn command_preview(helper: &Helper, values: &BTreeMap<String, String>, permissions: &Permissions) -> Result<HelperPreview, SkillFailure> {
    preview_of(helper, &helper.command, values, permissions)
}

/// Runs the helper, then its verification; the output is the detail the page shows.
pub fn run(helper: &Helper, values: &BTreeMap<String, String>, permissions: &Permissions) -> Result<String, SkillFailure> {
    let mut detail = execute(helper, &helper.command, values, permissions, "command")?;
    if let Some(verify) = &helper.verify {
        let verified = execute(helper, verify, values, permissions, "verify")?;
        if !verified.trim().is_empty() {
            if !detail.is_empty() {
                detail.push('\n');
            }
            detail.push_str(verified.trim());
        }
    }
    Ok(detail)
}

fn execute(
    helper: &Helper,
    raw: &[String],
    values: &BTreeMap<String, String>,
    permissions: &Permissions,
    label: &str,
) -> Result<String, SkillFailure> {
    let (program, argv, cwd) = argv_for(helper, raw, values, permissions)?;
    let source = helper.source.parent().unwrap_or(Path::new("."));
    let mut command = if helper.sandbox {
        sandboxed(&program, &argv, &cwd, source, permissions)?
    } else {
        let mut command = Command::new(&program);
        command.args(&argv[1..]).current_dir(&cwd);
        command
    };
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| SkillFailure::new("helper_failed", format!("{label}: {error}")))?;
    let stdout = child.stdout.take().ok_or_else(|| SkillFailure::new("helper_failed", "no stdout pipe"))?;
    let stderr = child.stderr.take().ok_or_else(|| SkillFailure::new("helper_failed", "no stderr pipe"))?;
    let out = Arc::new(Mutex::new(Vec::new()));
    let err = Arc::new(Mutex::new(Vec::new()));
    let out_thread = platform::spawn_reader(stdout, Arc::clone(&out));
    let err_thread = platform::spawn_reader(stderr, Arc::clone(&err));
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                platform::stop_child(&mut child);
                return Err(SkillFailure::new("helper_failed", error.to_string()));
            }
        }
        if started.elapsed() > Duration::from_secs(helper.timeout_secs) {
            platform::stop_child(&mut child);
            let _ = platform::collected(&out, &err, &out_thread, &err_thread);
            return Err(SkillFailure::new("helper_timeout", label));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let (stdout, stderr) = platform::collected(&out, &err, &out_thread, &err_thread);
    let mut text = String::from_utf8_lossy(&stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&stderr));
    let text = platform::cut(&text, 4_000);
    if status.success() {
        Ok(text)
    } else {
        let code = if label == "verify" { "helper_verify_failed" } else { "helper_failed" };
        let exit = status.code().map_or_else(|| "?".to_string(), |code| code.to_string());
        Err(SkillFailure::new(code, format!("{exit}: {text}")))
    }
}

#[cfg(unix)]
fn sandboxed(program: &Path, argv: &[String], cwd: &Path, source: &Path, permissions: &Permissions) -> Result<Command, SkillFailure> {
    let bwrap = which("bwrap").ok_or_else(|| SkillFailure::new("sandbox_unavailable", ""))?;
    let mut command = Command::new(bwrap);
    for arg in ["--die-with-parent", "--new-session", "--unshare-all", "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"] {
        command.arg(arg);
    }
    for path in ["/usr", "/bin", "/lib", "/lib64", "/etc"] {
        if Path::new(path).exists() {
            command.args(["--ro-bind", path, path]);
        }
    }
    command.args(["--ro-bind", &source.to_string_lossy(), &source.to_string_lossy()]);
    command.args(["--bind", &cwd.to_string_lossy(), &cwd.to_string_lossy()]);
    for folder in permissions.folders.iter().filter_map(|folder| folder.canonicalize().ok()) {
        if folder != cwd && folder != source && !cwd.starts_with(&folder) {
            command.args(["--ro-bind", &folder.to_string_lossy(), &folder.to_string_lossy()]);
        }
    }
    command
        .args(["--chdir", &cwd.to_string_lossy()])
        .args(["--clearenv", "--setenv", "PATH", "/usr/bin:/bin", "--setenv", "HOME", "/tmp", "--setenv", "TMPDIR", "/tmp"])
        .arg("--")
        .arg(program)
        .args(&argv[1..]);
    Ok(command)
}

#[cfg(not(unix))]
fn sandboxed(_program: &Path, _argv: &[String], _cwd: &Path, _source: &Path, _permissions: &Permissions) -> Result<Command, SkillFailure> {
    Err(SkillFailure::new("sandbox_unavailable", ""))
}

/// A program that says its first argument, for the tests that need a real one: `/bin/echo`, or on
/// Windows, which has no such file, a batch file written beside the manifests.
#[cfg(test)]
pub(crate) fn echo_program(dir: &Path) -> &'static str {
    if cfg!(windows) {
        fs::write(dir.join("echo.cmd"), "@echo %~1\r\n").unwrap();
        "echo.cmd"
    } else {
        "/bin/echo"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sandbox(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gr-helpers-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn manifest(dir: &Path, name: &str, command: Vec<&str>) -> Helper {
        let helper = Helper {
            name: name.into(),
            description: "test helper".into(),
            arguments: vec!["word".into()],
            command: command.into_iter().map(str::to_string).collect(),
            cwd: None,
            timeout_secs: 5,
            risk: "changes".into(),
            dry_run: None,
            sandbox: false,
            verify: None,
            source: dir.join(format!("{name}.json")),
        };
        fs::write(&helper.source, serde_json::to_string(&helper).unwrap()).unwrap();
        helper
    }

    #[test]
    fn a_helper_manifest_is_validated() {
        let dir = sandbox("validate");
        let echo = echo_program(&dir);
        let mut helper = manifest(&dir, "echo", vec![echo, "{word}"]);
        assert!(validate(&helper, &dir).is_ok());
        helper.name = "bad name".into();
        assert_eq!(validate(&helper, &dir).unwrap_err(), "bad_name");
        helper.name = "good".into();
        helper.command = vec![echo.into(), "{missing}".into()];
        assert_eq!(validate(&helper, &dir).unwrap_err(), "undeclared_argument");
        helper.command = vec!["/not/a/program".into()];
        assert_eq!(validate(&helper, &dir).unwrap_err(), "missing_program");
        helper.command = vec![echo.into()];
        helper.timeout_secs = 0;
        assert_eq!(validate(&helper, &dir).unwrap_err(), "bad_timeout");
        helper.timeout_secs = 5;
        helper.risk = "whatever".into();
        assert_eq!(validate(&helper, &dir).unwrap_err(), "bad_risk");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn an_invalid_manifest_is_listed_not_fatal() {
        let dir = sandbox("listing");
        manifest(&dir, "good", vec![echo_program(&dir), "{word}"]);
        fs::write(dir.join("bad.json"), "{not json").unwrap();
        let views = load_all(&dir);
        assert_eq!(views.len(), 2);
        assert!(views.iter().any(|view| view.name == "good" && view.error.is_none()));
        assert!(views.iter().any(|view| view.error.as_deref() == Some("unreadable")));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_helper_needs_all_declared_arguments() {
        let dir = sandbox("arguments");
        let helper = manifest(&dir, "echo", vec![echo_program(&dir), "{word}"]);
        let error = dry_run(&helper, &BTreeMap::new(), &Permissions::default()).unwrap_err();
        assert_eq!(error.code, "missing_argument");
        let mut values = BTreeMap::new();
        values.insert("word".into(), "x".into());
        values.insert("other".into(), "x".into());
        assert_eq!(dry_run(&helper, &values, &Permissions::default()).unwrap_err().code, "undeclared_argument");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_dry_run_prints_the_argv_and_executes_nothing() {
        let dir = sandbox("dry");
        let echo = echo_program(&dir);
        let helper = manifest(&dir, "echo", vec![echo, "hello", "{word}"]);
        let mut values = BTreeMap::new();
        values.insert("word".into(), "world; not a command".into());
        let preview = dry_run(&helper, &values, &Permissions::default()).unwrap();
        assert_eq!(preview.argv[0], dir.join(echo).canonicalize().unwrap().display().to_string(), "the program is resolved to its real file");
        assert_eq!(preview.argv[2], "world; not a command", "one argv entry, not a shell string");
        assert_eq!(Path::new(&preview.cwd).canonicalize().unwrap(), dir.canonicalize().unwrap(), "it runs in the helper's own folder");
        assert!(!dir.join("world; not a command").exists(), "nothing ran");
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn placeholders_become_separate_argv_entries() {
        let dir = sandbox("argv");
        let helper = manifest(&dir, "echo", vec!["/bin/echo", "hello", "{word}"]);
        let mut values = BTreeMap::new();
        values.insert("word".into(), "world; not a command".into());
        let detail = run(&helper, &values, &Permissions::default()).unwrap();
        assert_eq!(detail.trim(), "hello world; not a command", "the value is data, never a command");
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_helper_large_output_does_not_deadlock() {
        let dir = sandbox("large");
        let mut helper = manifest(&dir, "large", vec!["/bin/sh", "-c", "yes x | head -c 200000"]);
        helper.arguments = Vec::new();
        let detail = run(&helper, &BTreeMap::new(), &Permissions::default()).unwrap();
        assert!(detail.ends_with("… (cut short)"), "the output is read and then cut");
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_helper_runs_and_its_verify_must_succeed() {
        let dir = sandbox("verify");
        let marker = dir.join("made.txt");
        let mut helper = manifest(&dir, "make", vec!["/bin/touch", "{path}"]);
        helper.arguments = vec!["path".into()];
        helper.verify = Some(vec!["/usr/bin/test".into(), "-f".into(), "{path}".into()]);
        let mut values = BTreeMap::new();
        values.insert("path".into(), marker.to_string_lossy().into_owned());
        run(&helper, &values, &Permissions::default()).unwrap();
        assert!(marker.exists());
        helper.verify = Some(vec!["/usr/bin/test".into(), "-f".into(), "{path}.missing".into()]);
        let error = run(&helper, &values, &Permissions::default()).unwrap_err();
        assert_eq!(error.code, "helper_verify_failed");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_sandbox_is_refused_when_this_platform_has_none() {
        if sandbox_available() {
            return;
        }
        let dir = sandbox("sandbox");
        let mut helper = manifest(&dir, "echo", vec![echo_program(&dir), "{word}"]);
        helper.sandbox = true;
        let mut values = BTreeMap::new();
        values.insert("word".into(), "x".into());
        let error = run(&helper, &values, &Permissions::default()).unwrap_err();
        assert_eq!(error.code, "sandbox_unavailable");
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_cwd_inside_the_helpers_own_folder_is_allowed_through_a_linked_path() {
        // Windows canonicalize returns a `\\?\` path while the manifest folder is plain; a
        // symlinked folder on Unix reproduces the same comparison (status.md hypothesis).
        let real = sandbox("cwd-real");
        fs::create_dir_all(real.join("sub")).unwrap();
        let link = std::env::temp_dir().join(format!("gr-helpers-link-{}", std::process::id()));
        let _ = fs::remove_dir_all(&link);
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let helper = manifest(&link, "echo", vec![echo_program(&real), "{word}"]);
        let mut helper = helper;
        helper.cwd = Some("sub".into());
        let mut values = BTreeMap::new();
        values.insert("word".into(), "x".into());
        let preview = dry_run(&helper, &values, &Permissions::default()).expect("its own folder is allowed");
        assert_eq!(Path::new(&preview.cwd).canonicalize().unwrap(), real.join("sub").canonicalize().unwrap());
        let _ = fs::remove_dir_all(&link);
        let _ = fs::remove_dir_all(&real);
    }

    #[test]
    fn an_undeclared_cwd_is_refused() {
        let dir = sandbox("cwd");
        let outside = std::env::temp_dir().join(format!("gr-helpers-outside-{}", std::process::id()));
        fs::create_dir_all(&outside).unwrap();
        let mut helper = manifest(&dir, "echo", vec![echo_program(&dir), "{word}"]);
        helper.cwd = Some(outside.display().to_string());
        let mut values = BTreeMap::new();
        values.insert("word".into(), "x".into());
        let error = dry_run(&helper, &values, &Permissions::default()).unwrap_err();
        assert_eq!(error.code, "cwd_outside");
        let _ = fs::remove_dir_all(dir);
        let _ = fs::remove_dir_all(outside);
    }
}
