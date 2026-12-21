//! What he can do on the computer, and what he is allowed to.
//!
//! The catalog is static: a skill is a compile-time entry, not a plugin. A policy decides
//! whether a run asks; this module decides what a run does and keeps it inside the folders the
//! person approved. Nothing here opens a window or holds the simulation's lock.

pub mod commands;
pub mod helpers;
pub mod platform;

pub use commands::{SkillOutcome, Skills, SkillsState};

use crate::paths::write_atomically;
use crate::ports::Opener;
use buddy_core::language::normalise;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// A skill the person wrote for their own use (FR-SKILL-12): client-side, never sent to the
/// marketplace, no review or charge. It is kept in the local database as the `private_skills`
/// state document, so the export carries it and the marketplace never sees it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrivateSkill {
    pub id: i64,
    pub title: String,
    pub description: String,
    pub body: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    /// Only reads or shows something.
    Looks,
    /// Changes something, in a way that is small or can be undone.
    Changes,
    /// Could do real damage or send data off the machine. Always asks.
    Sensitive,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Policy {
    Ask,
    Allow,
    Deny,
}

pub struct Skill {
    pub name: &'static str,
    pub risk: Risk,
    /// The names of its arguments, the first being the main one.
    pub arguments: &'static [&'static str],
    /// True for every built-in skill; the shell routes `replay_workflow` to the workflows host.
    pub available: bool,
}

pub const SKILLS: [Skill; 9] = [
    Skill { name: "find_files", risk: Risk::Looks, arguments: &["query"], available: true },
    Skill { name: "read_file", risk: Risk::Looks, arguments: &["path"], available: true },
    Skill { name: "open_app", risk: Risk::Changes, arguments: &["name"], available: true },
    Skill { name: "open_file", risk: Risk::Changes, arguments: &["path"], available: true },
    Skill { name: "make_note", risk: Risk::Changes, arguments: &["text"], available: true },
    Skill { name: "move_file", risk: Risk::Changes, arguments: &["from", "to"], available: true },
    Skill { name: "run_command", risk: Risk::Sensitive, arguments: &["command"], available: true },
    Skill { name: "replay_workflow", risk: Risk::Changes, arguments: &["workflow", "id"], available: true },
    Skill { name: "run_helper", risk: Risk::Sensitive, arguments: &["helper", "args"], available: true },
];

pub fn skill(name: &str) -> Option<&'static Skill> {
    SKILLS.iter().find(|skill| skill.name == name)
}

/// A refusal or a failure, as a code the interface words in either language.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillFailure {
    pub code: &'static str,
    pub detail: String,
}

impl SkillFailure {
    pub fn new(code: &'static str, detail: impl Into<String>) -> Self {
        SkillFailure { code, detail: detail.into() }
    }
}

/// What a run did, structured for the page.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SkillResult {
    pub skill: String,
    pub ok: bool,
    pub code: String,
    pub data: Value,
    /// Raw output: the found paths, the file's text, the command's output. Never a sentence.
    pub detail: String,
    pub can_undo: bool,
}

/// A result and the way to take it back, if there is one.
#[derive(Debug)]
pub struct Executed {
    pub result: SkillResult,
    pub undo: Option<Undo>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum Undo {
    MoveBack { from: PathBuf, to: PathBuf },
    DropNote { file: PathBuf, line: String },
}

/// Where the last change's way back is kept between launches. The store owns the document;
/// a failed read or write is logged and never stops a skill from running (the person simply
/// loses the ability to undo after a restart).
pub trait UndoArchive: Send + Sync {
    fn load(&self) -> Option<Undo>;
    fn save(&self, undo: Option<&Undo>);
}

/// The person's grants. One JSON document in the store; no schema table.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Permissions {
    policies: BTreeMap<String, Policy>,
    /// Folders he may search, read and move files in, as real paths.
    pub folders: Vec<PathBuf>,
    /// Shell commands approved word for word.
    pub commands: Vec<String>,
}

impl Permissions {
    pub fn policy(&self, name: &str) -> Policy {
        let Some(skill) = skill(name) else { return Policy::Deny };
        match (self.policies.get(name), skill.risk) {
            // Nothing can make a sensitive skill run without a fresh answer, or an exact grant.
            (Some(Policy::Deny), _) => Policy::Deny,
            (_, Risk::Sensitive) => Policy::Ask,
            (Some(policy), _) => *policy,
            (None, Risk::Looks) => Policy::Allow,
            (None, Risk::Changes) => Policy::Ask,
        }
    }

    pub fn set_policy(&mut self, name: &str, policy: Policy) -> Result<(), SkillFailure> {
        let skill = skill(name).ok_or_else(|| SkillFailure::new("unknown_skill", name))?;
        if skill.risk == Risk::Sensitive && policy == Policy::Allow {
            return Err(SkillFailure::new("sensitive_always_asks", name));
        }
        self.policies.insert(name.to_string(), policy);
        Ok(())
    }

    /// The real path, if it lies inside a folder he may use.
    pub fn within(&self, path: &Path) -> Result<PathBuf, SkillFailure> {
        let real = path.canonicalize().map_err(|_| SkillFailure::new("not_found", path.display().to_string()))?;
        if self.folders.iter().filter_map(|folder| folder.canonicalize().ok()).any(|folder| real.starts_with(folder)) {
            Ok(real)
        } else {
            Err(SkillFailure::new("outside_folders", path.display().to_string()))
        }
    }

    /// Adding a folder is a deliberate permission: the path must be a real directory.
    pub fn add_folder(&mut self, path: &Path) -> Result<(), SkillFailure> {
        let real = path.canonicalize().map_err(|_| SkillFailure::new("not_a_folder", path.display().to_string()))?;
        if !real.is_dir() {
            return Err(SkillFailure::new("not_a_folder", path.display().to_string()));
        }
        if !self.folders.contains(&real) {
            self.folders.push(real);
        }
        Ok(())
    }

    pub fn remove_folder(&mut self, path: &Path) -> bool {
        let real = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let before = self.folders.len();
        self.folders.retain(|folder| *folder != real);
        self.folders.len() != before
    }

    /// A command approved with "always" is stored word for word, never as a pattern.
    pub fn remember_command(&mut self, command: &str) -> bool {
        let command = command.trim();
        if command.is_empty() || self.commands.iter().any(|known| known == command) {
            return false;
        }
        self.commands.push(command.to_string());
        true
    }

    pub fn revoke_command(&mut self, command: &str) -> bool {
        let before = self.commands.len();
        self.commands.retain(|known| known != command);
        self.commands.len() != before
    }

    /// True only for the exact text that was approved.
    pub fn grants_command(&self, command: &str) -> bool {
        let command = command.trim();
        self.commands.iter().any(|known| known == command)
    }
}

fn text<'a>(args: &'a Value, name: &str) -> Result<&'a str, SkillFailure> {
    args.get(name).and_then(Value::as_str).map(str::trim).filter(|value| !value.is_empty()).ok_or_else(|| SkillFailure::new("invalid_request", name))
}

fn done(skill: &str, code: &str, data: Value, detail: String, undo: Option<Undo>) -> Executed {
    let can_undo = undo.is_some();
    Executed { result: SkillResult { skill: skill.to_string(), ok: true, code: code.to_string(), data, detail, can_undo }, undo }
}

/// Carries out a skill. The policy is the caller's business; the scope is checked here.
pub fn execute(name: &str, args: &Value, permissions: &Permissions, data_dir: &Path, opener: &dyn Opener) -> Result<Executed, SkillFailure> {
    let Some(entry) = skill(name) else { return Err(SkillFailure::new("unknown_skill", name)) };
    if !entry.available {
        return Err(SkillFailure::new("workflow_unavailable", name));
    }
    match name {
        "find_files" => find_files(text(args, "query")?, permissions),
        "read_file" => read_file(text(args, "path")?, permissions),
        "open_app" => {
            let wanted = text(args, "name")?;
            let found = platform::find_app(wanted).ok_or_else(|| SkillFailure::new("not_an_application", wanted))?;
            platform::launch_app(&found)?;
            Ok(done("open_app", "opened", json!({ "name": found.name }), String::new(), None))
        }
        "open_file" => {
            let real = permissions.within(Path::new(text(args, "path")?))?;
            opener.open_path(&real).map_err(|error| SkillFailure::new("open_failed", error))?;
            Ok(done("open_file", "opened", json!({ "path": real.display().to_string() }), String::new(), None))
        }
        "make_note" => make_note(text(args, "text")?, data_dir),
        "move_file" => move_file(text(args, "from")?, text(args, "to")?, permissions),
        "run_command" => {
            let command = text(args, "command")?;
            let detail = platform::run_command(command, Duration::from_secs(60))?;
            Ok(done("run_command", "command_ran", json!({}), detail, None))
        }
        "replay_workflow" => Err(SkillFailure::new("workflow_unavailable", name)),
        "run_helper" => Err(SkillFailure::new("helper_not_here", "helpers run through the helper commands")),
        other => Err(SkillFailure::new("unknown_skill", other)),
    }
}

fn find_files(query: &str, permissions: &Permissions) -> Result<Executed, SkillFailure> {
    if permissions.folders.is_empty() {
        return Err(SkillFailure::new("no_folders", ""));
    }
    let words: Vec<String> = normalise(query).split_whitespace().map(str::to_string).collect();
    let mut found: Vec<(SystemTime, PathBuf)> = Vec::new();
    let started = Instant::now();
    let mut stack: Vec<(PathBuf, usize)> = permissions.folders.iter().map(|folder| (folder.clone(), 0)).collect();
    let mut seen = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        // A bounded search: he answers in a few seconds or with what he has.
        if started.elapsed() > Duration::from_secs(4) {
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(kind) = entry.file_type() else { continue };
            if name.starts_with('.') || matches!(name.as_str(), "node_modules" | "target" | "__pycache__") {
                continue;
            }
            if kind.is_dir() && depth < 6 {
                stack.push((entry.path(), depth + 1));
            }
            let plain = normalise(&name);
            if words.iter().all(|word| plain.contains(word.as_str())) {
                found.push((entry.metadata().and_then(|meta| meta.modified()).unwrap_or(UNIX_EPOCH), entry.path()));
            }
            seen += 1;
            if seen > 200_000 {
                break;
            }
        }
    }
    found.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    found.truncate(20);
    let listing: Vec<String> = found.iter().map(|(_, path)| path.display().to_string()).collect();
    let code = if listing.is_empty() { "found_nothing" } else { "found" };
    Ok(done("find_files", code, json!({ "count": listing.len() }), listing.join("\n"), None))
}

fn read_file(path: &str, permissions: &Permissions) -> Result<Executed, SkillFailure> {
    let real = permissions.within(Path::new(path))?;
    let size = fs::metadata(&real).map_err(|error| SkillFailure::new("not_found", format!("{}: {error}", real.display())))?.len();
    if size > 20_000 {
        return Err(SkillFailure::new("too_large", real.display().to_string()));
    }
    let bytes = fs::read(&real).map_err(|error| SkillFailure::new("not_found", format!("{}: {error}", real.display())))?;
    // The metadata check avoids loading a huge file; this one covers a file that grew after it.
    if bytes.len() > 20_000 {
        return Err(SkillFailure::new("too_large", real.display().to_string()));
    }
    let content = String::from_utf8(bytes).map_err(|_| SkillFailure::new("not_a_text_file", real.display().to_string()))?;
    Ok(done("read_file", "read", json!({ "path": real.display().to_string(), "lines": content.lines().count() }), content, None))
}

fn make_note(text: &str, data_dir: &Path) -> Result<Executed, SkillFailure> {
    fs::create_dir_all(data_dir).map_err(|error| SkillFailure::new("note_failed", error.to_string()))?;
    let notes = data_dir.join("notes.md");
    let line = format!("- {} {}", chrono::Local::now().format("%Y-%m-%d %H:%M"), text.replace('\n', " "));
    // A missing file is a new note; any other read error is a file another program holds or
    // wrote in a form he cannot read. Starting over would silently lose every earlier note, so
    // it is a visible failure instead.
    let mut all = match fs::read_to_string(&notes) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(SkillFailure::new("note_failed", error.to_string())),
    };
    all.push_str(&line);
    all.push('\n');
    // Write beside and rename over: a crash or a sharing violation leaves the old file whole.
    write_atomically(&notes, all.as_bytes()).map_err(|error| SkillFailure::new("note_failed", format!("{error:#}")))?;
    Ok(done("make_note", "noted", json!({ "path": notes.display().to_string() }), line.clone(), Some(Undo::DropNote { file: notes, line })))
}

fn move_file(from: &str, to: &str, permissions: &Permissions) -> Result<Executed, SkillFailure> {
    let from = permissions.within(Path::new(from))?;
    if !from.is_file() {
        return Err(SkillFailure::new("not_found", from.display().to_string()));
    }
    let target = PathBuf::from(to);
    let target = if target.is_dir() { target.join(from.file_name().ok_or_else(|| SkillFailure::new("invalid_request", "from"))?) } else { target };
    let parent = target.parent().ok_or_else(|| SkillFailure::new("invalid_request", to))?;
    let real_parent = permissions.within(parent)?;
    let target = real_parent.join(target.file_name().ok_or_else(|| SkillFailure::new("invalid_request", to))?);
    if target.exists() {
        return Err(SkillFailure::new("overwrite_refused", target.display().to_string()));
    }
    fs::rename(&from, &target).map_err(|error| SkillFailure::new("move_failed", error.to_string()))?;
    Ok(done(
        "move_file",
        "moved",
        json!({ "from": from.display().to_string(), "to": target.display().to_string() }),
        String::new(),
        Some(Undo::MoveBack { from: target, to: from }),
    ))
}

/// Takes a change back, once. The caller clears its stored undo afterwards.
pub fn undo(what: &Undo) -> Result<SkillResult, SkillFailure> {
    match what {
        Undo::MoveBack { from, to } => {
            if to.exists() {
                return Err(SkillFailure::new("overwrite_refused", to.display().to_string()));
            }
            fs::rename(from, to).map_err(|error| SkillFailure::new("undo_failed", error.to_string()))?;
            Ok(SkillResult {
                skill: "move_file".into(),
                ok: true,
                code: "moved_back".into(),
                data: json!({ "from": from.display().to_string(), "to": to.display().to_string() }),
                detail: String::new(),
                can_undo: false,
            })
        }
        Undo::DropNote { file, line } => {
            let all = fs::read_to_string(file).map_err(|error| SkillFailure::new("not_found", error.to_string()))?;
            let mut lines: Vec<&str> = all.lines().collect();
            let at = lines.iter().rposition(|known| *known == line).ok_or_else(|| SkillFailure::new("note_not_there", ""))?;
            lines.remove(at);
            let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
            write_atomically(file, text.as_bytes()).map_err(|error| SkillFailure::new("undo_failed", format!("{error:#}")))?;
            Ok(SkillResult {
                skill: "make_note".into(),
                ok: true,
                code: "note_taken_back".into(),
                data: json!({ "path": file.display().to_string() }),
                detail: String::new(),
                can_undo: false,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::TestOpener;

    fn sandbox(name: &str) -> (PathBuf, Permissions) {
        let dir = std::env::temp_dir().join(format!("gr-skills-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("allowed").join("reports")).unwrap();
        fs::create_dir_all(dir.join("private")).unwrap();
        fs::write(dir.join("allowed").join("reports").join("tax report 2025.txt"), "numbers").unwrap();
        fs::write(dir.join("allowed").join("گزارش مالیات.txt"), "ارقام").unwrap();
        fs::write(dir.join("private").join("secret.txt"), "do not read").unwrap();
        let folder = dir.join("allowed").canonicalize().unwrap();
        let permissions = Permissions { folders: vec![folder], ..Permissions::default() };
        (dir, permissions)
    }

    #[test]
    fn looks_allow_changes_ask_and_sensitive_always_asks() {
        let permissions = Permissions::default();
        assert_eq!(permissions.policy("find_files"), Policy::Allow);
        assert_eq!(permissions.policy("read_file"), Policy::Allow);
        assert_eq!(permissions.policy("make_note"), Policy::Ask);
        assert_eq!(permissions.policy("move_file"), Policy::Ask);
        assert_eq!(permissions.policy("run_command"), Policy::Ask);
        assert_eq!(permissions.policy("run_helper"), Policy::Ask);
        assert_eq!(permissions.policy("unknown"), Policy::Deny);
    }

    #[test]
    fn a_sensitive_skill_can_never_be_set_to_allow() {
        let mut permissions = Permissions::default();
        assert!(permissions.set_policy("run_command", Policy::Allow).is_err());
        assert!(permissions.set_policy("run_helper", Policy::Allow).is_err());
        assert!(permissions.set_policy("not_a_skill", Policy::Ask).is_err());
        permissions.set_policy("run_command", Policy::Deny).unwrap();
        assert_eq!(permissions.policy("run_command"), Policy::Deny);
        permissions.set_policy("find_files", Policy::Deny).unwrap();
        assert_eq!(permissions.policy("find_files"), Policy::Deny);
    }

    #[test]
    fn an_unknown_skill_is_denied_and_never_runs() {
        let (dir, permissions) = sandbox("unknown");
        let opener = TestOpener::new();
        assert_eq!(execute("nope", &json!({}), &permissions, &dir, &opener).unwrap_err().code, "unknown_skill");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_file_skill_stays_inside_the_approved_folders() {
        let (dir, permissions) = sandbox("contain");
        let inside = dir.join("allowed").join("reports").join("tax report 2025.txt");
        assert!(permissions.within(&inside).is_ok());
        let outside = dir.join("private").join("secret.txt");
        assert_eq!(permissions.within(&outside).unwrap_err().code, "outside_folders");
        let dotdot = dir.join("allowed").join("..").join("private").join("secret.txt");
        assert_eq!(permissions.within(&dotdot).unwrap_err().code, "outside_folders");
        #[cfg(unix)]
        {
            let link = dir.join("allowed").join("link.txt");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            assert_eq!(permissions.within(&link).unwrap_err().code, "outside_folders");
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn finding_files_uses_every_word_and_the_newest_first() {
        let (dir, permissions) = sandbox("find");
        let opener = TestOpener::new();
        let found = execute("find_files", &json!({ "query": "tax report" }), &permissions, &dir, &opener).unwrap();
        assert_eq!(found.result.code, "found");
        assert_eq!(found.result.data["count"], 1);
        assert!(found.result.detail.contains("tax report 2025.txt"));
        let persian = execute("find_files", &json!({ "query": "گزارش" }), &permissions, &dir, &opener).unwrap();
        assert_eq!(persian.result.data["count"], 1, "a Persian file name is matched");
        for n in 0..25 {
            fs::write(dir.join("allowed").join(format!("report-{n:02}.txt")), "x").unwrap();
        }
        let many = execute("find_files", &json!({ "query": "report" }), &permissions, &dir, &opener).unwrap();
        assert_eq!(many.result.data["count"], 20, "the listing is capped");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn reading_a_file_is_capped_and_utf8_only() {
        let (dir, permissions) = sandbox("read");
        let opener = TestOpener::new();
        let inside = dir.join("allowed").join("reports").join("tax report 2025.txt");
        let read = execute("read_file", &json!({ "path": inside.display().to_string() }), &permissions, &dir, &opener).unwrap();
        assert_eq!(read.result.code, "read");
        assert_eq!(read.result.detail, "numbers");
        assert_eq!(read.result.data["lines"], 1);
        let big = dir.join("allowed").join("big.txt");
        fs::write(&big, "x".repeat(20_001)).unwrap();
        assert_eq!(execute("read_file", &json!({ "path": big.display().to_string() }), &permissions, &dir, &opener).unwrap_err().code, "too_large");
        let binary = dir.join("allowed").join("binary.bin");
        fs::write(&binary, [0xff, 0xfe]).unwrap();
        assert_eq!(
            execute("read_file", &json!({ "path": binary.display().to_string() }), &permissions, &dir, &opener).unwrap_err().code,
            "not_a_text_file"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_note_can_be_undone_and_a_move_can_be_moved_back() {
        let (dir, permissions) = sandbox("undo");
        let opener = TestOpener::new();
        let data = dir.join("data");
        let noted = execute("make_note", &json!({ "text": "buy milk" }), &permissions, &data, &opener).unwrap();
        assert!(noted.result.can_undo);
        let notes = data.join("notes.md");
        assert!(fs::read_to_string(&notes).unwrap().contains("buy milk"));
        let undone = undo(noted.undo.as_ref().unwrap()).unwrap();
        assert_eq!(undone.code, "note_taken_back");
        assert!(!fs::read_to_string(&notes).unwrap().contains("buy milk"), "the line is taken back out");

        let from = dir.join("allowed").join("reports").join("tax report 2025.txt");
        let to = dir.join("allowed").join("moved.txt");
        let moved = execute("move_file", &json!({ "from": from.display().to_string(), "to": to.display().to_string() }), &permissions, &dir, &opener)
            .unwrap();
        assert!(to.exists() && !from.exists());
        undo(moved.undo.as_ref().unwrap()).unwrap();
        assert!(from.exists() && !to.exists(), "the move is taken back");
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_notes_file_is_not_replaced() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, permissions) = sandbox("notes");
        let opener = TestOpener::new();
        let data = dir.join("data");
        fs::create_dir_all(&data).unwrap();
        let notes = data.join("notes.md");
        fs::write(&notes, "- old line\n").unwrap();
        let mut mode = fs::metadata(&notes).unwrap().permissions();
        mode.set_mode(0o000);
        fs::set_permissions(&notes, mode).unwrap();

        let error = execute("make_note", &json!({ "text": "new" }), &permissions, &data, &opener).unwrap_err();
        assert_eq!(error.code, "note_failed");

        let mut mode = fs::metadata(&notes).unwrap().permissions();
        mode.set_mode(0o600);
        fs::set_permissions(&notes, mode).unwrap();
        assert_eq!(fs::read_to_string(&notes).unwrap(), "- old line\n", "the earlier notes survive a read failure");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn moving_never_overwrites() {
        let (dir, permissions) = sandbox("overwrite");
        let opener = TestOpener::new();
        let from = dir.join("allowed").join("reports").join("tax report 2025.txt");
        let to = dir.join("allowed").join("target.txt");
        fs::write(&to, "in the way").unwrap();
        let error = execute("move_file", &json!({ "from": from.display().to_string(), "to": to.display().to_string() }), &permissions, &dir, &opener)
            .unwrap_err();
        assert_eq!(error.code, "overwrite_refused");
        assert!(from.exists() && to.exists(), "neither file changed");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn opening_a_file_uses_the_opener_port() {
        let (dir, permissions) = sandbox("open");
        let opener = TestOpener::new();
        let file = dir.join("allowed").join("reports").join("tax report 2025.txt");
        let opened = execute("open_file", &json!({ "path": file.display().to_string() }), &permissions, &dir, &opener).unwrap();
        assert_eq!(opened.result.code, "opened");
        assert_eq!(opener.paths(), vec![file.canonicalize().unwrap()]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn replaying_a_workflow_says_it_is_unavailable() {
        let (dir, permissions) = sandbox("workflow");
        let opener = TestOpener::new();
        let error = execute("replay_workflow", &json!({ "workflow": "x", "id": 1 }), &permissions, &dir, &opener).unwrap_err();
        assert_eq!(error.code, "workflow_unavailable");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn commands_are_granted_exactly_and_can_be_revoked() {
        let mut permissions = Permissions::default();
        assert!(permissions.remember_command("echo hello"));
        assert!(permissions.grants_command("echo hello"));
        assert!(!permissions.grants_command("echo hello && rm -rf /"), "never a pattern");
        assert!(!permissions.grants_command("echo hell"), "never a prefix");
        assert!(permissions.revoke_command("echo hello"));
        assert!(!permissions.grants_command("echo hello"));
    }

    #[test]
    fn a_folder_is_canonical_and_removable() {
        let dir = std::env::temp_dir().join(format!("gr-skills-{}-folders", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("allowed")).unwrap();
        fs::write(dir.join("file.txt"), "x").unwrap();
        let mut permissions = Permissions::default();
        permissions.add_folder(&dir.join("allowed")).unwrap();
        assert_eq!(permissions.folders, vec![dir.join("allowed").canonicalize().unwrap()]);
        assert_eq!(permissions.add_folder(&dir.join("file.txt")).unwrap_err().code, "not_a_folder");
        assert!(permissions.remove_folder(&dir.join("allowed")));
        assert!(permissions.folders.is_empty());
        let _ = fs::remove_dir_all(dir);
    }
}
