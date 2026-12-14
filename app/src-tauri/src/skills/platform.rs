//! The operating system's edge of the skills: finding and opening an application, and running
//! a command. A skill decides what to do; this file is the only place a program is started.

use super::SkillFailure;
use buddy_core::language::normalise;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// An installed application, as the Start Menu or a desktop entry describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launcher {
    pub path: PathBuf,
    pub name: String,
    /// The normalised text a person's word is matched against.
    pub searchable: String,
}

/// Common Persian names for kinds of application, mapped to the words a launcher carries.
const PERSIAN_APP_WORDS: [(&str, &str); 8] = [
    ("ماشین حساب", "calculator"),
    ("ماشین‌حساب", "calculator"),
    ("مرورگر", "browser"),
    ("ترمینال", "terminal"),
    ("فایل ها", "files"),
    ("پرونده ها", "files"),
    ("تنظیمات", "settings"),
    ("ویرایشگر متن", "text editor"),
];

/// The folders the platform keeps application launchers in.
pub fn launcher_dirs() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let mut dirs = Vec::new();
        for variable in ["APPDATA", "PROGRAMDATA"] {
            if let Some(base) = std::env::var_os(variable) {
                dirs.push(PathBuf::from(base).join("Microsoft").join("Windows").join("Start Menu").join("Programs"));
            }
        }
        dirs
    }
    #[cfg(not(windows))]
    {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
        let mut dirs = vec![PathBuf::from("/usr/share/applications"), home.join(".local").join("share").join("applications")];
        dirs.push(PathBuf::from("/var/lib/flatpak/exports/share/applications"));
        dirs
    }
}

/// The launcher that best fits the person's word, if one does.
pub fn find_app(wanted: &str) -> Option<Launcher> {
    find_app_in(wanted, &launcher_dirs())
}

/// The same lookup with explicit folders, so a test never reads the machine's applications.
pub fn find_app_in(wanted: &str, dirs: &[PathBuf]) -> Option<Launcher> {
    let mut wanted_text = normalise(wanted);
    for (persian, english) in PERSIAN_APP_WORDS {
        if wanted_text.contains(&normalise(persian)) {
            wanted_text = english.to_string();
        }
    }
    let all = launchers_in(dirs);
    // A launcher's own id ("org.gnome.Nautilus") settles it at once.
    let id = wanted.trim().trim_end_matches(".desktop").to_lowercase();
    if let Some(found) = all.iter().find(|l| l.path.file_stem().is_some_and(|stem| stem.to_string_lossy().to_lowercase() == id)) {
        return Some(found.clone());
    }
    let words: Vec<&str> =
        wanted_text.split(' ').filter(|word| !word.is_empty() && !matches!(*word, "the" | "app" | "application" | "برنامه")).collect();
    if words.is_empty() {
        return None;
    }
    all.into_iter()
        .filter(|launcher| words.iter().all(|word| launcher.searchable.split(' ').any(|part| part.starts_with(word))))
        // An exact name beats a longer one that merely contains the word.
        .min_by_key(|launcher| (normalise(&launcher.name) != wanted_text, launcher.name.len()))
}

fn launchers_in(dirs: &[PathBuf]) -> Vec<Launcher> {
    #[cfg(windows)]
    {
        launchers_windows(dirs)
    }
    #[cfg(unix)]
    {
        launchers_unix(dirs)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = dirs;
        Vec::new()
    }
}

#[cfg(unix)]
fn launchers_unix(dirs: &[PathBuf]) -> Vec<Launcher> {
    let mut all = Vec::new();
    for dir in dirs {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("desktop") {
                continue;
            }
            let Ok(content) = fs::read_to_string(&path) else { continue };
            let field = |key: &str| content.lines().find_map(|line| line.strip_prefix(key)).map(str::to_string);
            if field("NoDisplay=").as_deref() == Some("true") || field("Exec=").is_none() {
                continue;
            }
            let Some(name) = field("Name=") else { continue };
            let searchable = normalise(&format!(
                "{name} {} {} {}",
                field("GenericName=").unwrap_or_default(),
                field("Keywords=").unwrap_or_default(),
                field("Name[fa]=").unwrap_or_default()
            ));
            all.push(Launcher { path, name, searchable });
        }
    }
    all
}

#[cfg(windows)]
fn launchers_windows(dirs: &[PathBuf]) -> Vec<Launcher> {
    let mut all = Vec::new();
    for dir in dirs {
        let mut stack = vec![dir.clone()];
        while let Some(current) = stack.pop() {
            for entry in fs::read_dir(&current).into_iter().flatten().flatten() {
                let path = entry.path();
                let Ok(kind) = entry.file_type() else { continue };
                if kind.is_dir() {
                    stack.push(path);
                    continue;
                }
                if path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("lnk")) {
                    let Some(stem) = path.file_stem() else { continue };
                    let name = stem.to_string_lossy().into_owned();
                    let searchable = normalise(&name);
                    all.push(Launcher { path, name, searchable });
                }
            }
        }
    }
    all
}

/// Starts an installed application.
pub fn launch_app(launcher: &Launcher) -> Result<(), SkillFailure> {
    #[cfg(windows)]
    {
        Command::new("cmd")
            .args(["/C", "start", ""])
            .arg(&launcher.path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|e| SkillFailure::new("open_failed", e.to_string()))
    }
    #[cfg(unix)]
    {
        Command::new("gio")
            .arg("launch")
            .arg(&launcher.path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|e| SkillFailure::new("open_failed", e.to_string()))
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = launcher;
        Err(SkillFailure::new("open_failed", "this platform cannot launch an application"))
    }
}

/// Runs a command with the platform's shell and returns what it said. A timeout stops it.
pub fn run_command(command: &str, timeout: Duration) -> Result<String, SkillFailure> {
    #[cfg(windows)]
    let mut shell = Command::new("cmd");
    #[cfg(windows)]
    shell.args(["/C", command]);
    #[cfg(unix)]
    let mut shell = Command::new("sh");
    #[cfg(unix)]
    shell.args(["-c", command]);
    #[cfg(not(any(windows, unix)))]
    {
        let _ = command;
        return Err(SkillFailure::new("command_failed", "this platform has no shell"));
    }
    let child = shell
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| SkillFailure::new("command_failed", e.to_string()))?;
    let pid = child.id();
    // `wait_with_output` reads both pipes while the child runs, so a busy child cannot block on
    // a full pipe. The wait lives on its own thread; the timer kills the process by its id.
    let (tx, rx) = std::sync::mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    let output = match rx.recv_timeout(timeout) {
        Ok(Ok(output)) => {
            let _ = waiter.join();
            output
        }
        Ok(Err(e)) => {
            let _ = waiter.join();
            return Err(SkillFailure::new("command_failed", e.to_string()));
        }
        Err(_) => {
            // On Windows this kills the tree; on Linux the shell. A grandchild holding the pipe
            // may keep the waiter alive; the app continues, and the timeout is still reported.
            stop_by_pid(pid);
            let _ = rx.recv_timeout(Duration::from_secs(1));
            return Err(SkillFailure::new("command_timeout", String::new()));
        }
    };
    let mut said = String::from_utf8_lossy(&output.stdout).into_owned();
    said.push_str(&String::from_utf8_lossy(&output.stderr));
    let said = cut(&said, 4_000);
    if output.status.success() {
        Ok(said)
    } else {
        let code = output.status.code().map_or_else(|| "?".to_string(), |code| code.to_string());
        Err(SkillFailure::new("command_failed", format!("exit {code}: {said}")))
    }
}

/// Stops a process, and on Windows the tree it started under the shell, by its id.
pub(crate) fn stop_by_pid(pid: u32) {
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(unix)]
    {
        let _ = Command::new("kill").args(["-9", &pid.to_string()]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = pid;
    }
}

/// Cuts text to `max` characters, with the marker the interface shows.
pub fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut short: String = text.chars().take(max).collect();
    short.push_str("\n… (cut short)");
    short
}

/// Whether a path is a directory; a person adding a folder sees a plain answer.
pub fn is_directory(path: &Path) -> bool {
    path.is_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("gr-platform-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn an_app_is_found_by_its_displayed_persian_name() {
        let dir = temp("launchers");
        fs::write(
            dir.join("calculator.desktop"),
            "[Desktop Entry]\nType=Application\nName=Calculator\nName[fa]=ماشین‌حساب\nGenericName=Calculator\nKeywords=calc;\nExec=gnome-calculator\n",
        )
        .unwrap();
        fs::write(dir.join("browser.desktop"), "[Desktop Entry]\nType=Application\nName=Web Browser\nName[fa]=مرورگر\nExec=firefox\n").unwrap();
        fs::write(dir.join("hidden.desktop"), "[Desktop Entry]\nName=Hidden\nNoDisplay=true\nExec=nothing\n").unwrap();

        let found = find_app_in("ماشین حساب", std::slice::from_ref(&dir)).expect("the calculator");
        assert_eq!(found.name, "Calculator");
        assert_eq!(find_app_in("browser", std::slice::from_ref(&dir)).unwrap().name, "Web Browser");
        assert!(find_app_in("hidden", std::slice::from_ref(&dir)).is_none(), "NoDisplay entries are not offered");
        assert!(find_app_in("nothing here", std::slice::from_ref(&dir)).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_command_says_what_it_did_and_a_failure_keeps_its_state() {
        assert_eq!(run_command("printf hello", Duration::from_secs(5)).unwrap(), "hello");
        let error = run_command("echo nope >&2; exit 3", Duration::from_secs(5)).unwrap_err();
        assert_eq!(error.code, "command_failed");
        assert!(error.detail.contains("nope"), "{}", error.detail);
        assert!(error.detail.contains('3'), "the exit state is in the detail: {}", error.detail);
    }

    #[cfg(unix)]
    #[test]
    fn a_command_that_runs_too_long_is_stopped() {
        let started = std::time::Instant::now();
        let error = run_command("sleep 5", Duration::from_millis(100)).unwrap_err();
        assert_eq!(error.code, "command_timeout");
        assert!(started.elapsed() < Duration::from_secs(3), "it did not wait for the sleep to end");
    }

    #[cfg(unix)]
    #[test]
    fn a_large_output_does_not_deadlock() {
        // Far more than a pipe buffer; a read-after-exit would block until the timeout.
        let said = run_command("yes x | head -c 200000", Duration::from_secs(5)).unwrap();
        assert!(said.ends_with("… (cut short)"), "the output is read and then cut");
    }

    #[test]
    fn output_is_cut_at_the_character_count() {
        let long = "گ".repeat(5_000);
        let short = cut(&long, 4_000);
        assert!(short.ends_with("… (cut short)"));
        assert_eq!(short.chars().count(), 4_000 + "\n… (cut short)".chars().count(), "characters, not bytes");
        assert_eq!(cut(&"x".repeat(3_999), 4_000), "x".repeat(3_999), "short text is untouched");
    }

    #[test]
    fn a_directory_is_recognised() {
        let dir = temp("directory");
        assert!(is_directory(&dir));
        assert!(!is_directory(&dir.join("missing")));
        let _ = fs::remove_dir_all(dir);
    }
}
