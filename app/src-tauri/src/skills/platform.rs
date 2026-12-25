//! The operating system's edge of the skills: finding and opening an application, and running
//! a command. A skill decides what to do; this file is the only place a program is started.

use super::SkillFailure;
use buddy_core::language::normalise;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How much of one pipe is kept before the rest is read and thrown away. A command cannot make
/// the app hold more than this, however much it writes.
const OUTPUT_PER_PIPE: usize = 16_384;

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
    let original = normalise(wanted);
    let mut wanted_texts = vec![original.clone()];
    for (persian, english) in PERSIAN_APP_WORDS {
        if original.contains(&normalise(persian)) {
            let rewritten = english.to_string();
            if !wanted_texts.contains(&rewritten) {
                wanted_texts.push(rewritten);
            }
            break;
        }
    }
    let all = launchers_in(dirs);
    // A launcher's own id ("org.gnome.Nautilus") settles it at once.
    let id = wanted.trim().trim_end_matches(".desktop").to_lowercase();
    if let Some(found) = all.iter().find(|l| l.path.file_stem().is_some_and(|stem| stem.to_string_lossy().to_lowercase() == id)) {
        return Some(found.clone());
    }
    best_launcher(&wanted_texts, &all)
}

/// The launcher that best fits any of the wording forms. The original person's word is tried
/// alongside the English alias, so a program named only in Persian is still found.
fn best_launcher(wanted_texts: &[String], all: &[Launcher]) -> Option<Launcher> {
    let word_lists: Vec<Vec<&str>> = wanted_texts
        .iter()
        .map(|text| {
            text.split(' ').filter(|word| !word.is_empty() && !matches!(*word, "the" | "app" | "application" | "برنامه")).collect()
        })
        .filter(|words: &Vec<&str>| !words.is_empty())
        .collect();
    if word_lists.is_empty() {
        return None;
    }
    all.iter()
        .filter(|launcher| {
            word_lists
                .iter()
                .any(|words| words.iter().all(|word| launcher.searchable.split(' ').any(|part| part.starts_with(word))))
        })
        // An exact name beats a longer one that merely contains the word; an exact match to
        // the person's own words beats an exact match only through an alias.
        .min_by_key(|launcher| {
            let exact = wanted_texts.iter().position(|text| normalise(&launcher.name) == *text);
            (exact.is_none(), exact.unwrap_or(usize::MAX), launcher.name.len())
        })
        .cloned()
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
    let mut child = shell
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| SkillFailure::new("command_failed", e.to_string()))?;
    let stdout = child.stdout.take().ok_or_else(|| SkillFailure::new("command_failed", "no stdout pipe"))?;
    let stderr = child.stderr.take().ok_or_else(|| SkillFailure::new("command_failed", "no stderr pipe"))?;
    let out = Arc::new(Mutex::new(Vec::new()));
    let err = Arc::new(Mutex::new(Vec::new()));
    let out_thread = spawn_reader(stdout, Arc::clone(&out));
    let err_thread = spawn_reader(stderr, Arc::clone(&err));
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => {
                stop_child(&mut child);
                return Err(SkillFailure::new("command_failed", e.to_string()));
            }
        }
        if started.elapsed() > timeout {
            // The child is still alive here, so the kill names a live process, never a reused id.
            stop_child(&mut child);
            let _ = collected(&out, &err, &out_thread, &err_thread);
            return Err(SkillFailure::new("command_timeout", String::new()));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let (stdout, stderr) = collected(&out, &err, &out_thread, &err_thread);
    let mut said = String::from_utf8_lossy(&stdout).into_owned();
    said.push_str(&String::from_utf8_lossy(&stderr));
    let said = cut(&said, 4_000);
    if status.success() {
        Ok(said)
    } else {
        let code = status.code().map_or_else(|| "?".to_string(), |code| code.to_string());
        Err(SkillFailure::new("command_failed", format!("{code}: {said}")))
    }
}

/// Reads one pipe into `sink`, keeping at most [`OUTPUT_PER_PIPE`] bytes and discarding the
/// rest while draining: the child never blocks on a full pipe, and the app never holds more.
pub(crate) fn read_into<R: Read>(mut pipe: R, sink: Arc<Mutex<Vec<u8>>>) {
    let mut buffer = [0u8; 8_192];
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                let mut sink = sink.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                let room = OUTPUT_PER_PIPE.saturating_sub(sink.len());
                if room > 0 {
                    sink.extend_from_slice(&buffer[..read.min(room)]);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

/// Spawns the reader for one pipe.
pub(crate) fn spawn_reader<R: Read + Send + 'static>(pipe: R, sink: Arc<Mutex<Vec<u8>>>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || read_into(pipe, sink))
}

/// Gives the readers a moment to finish, then takes what they kept. A descendant that holds
/// the pipe open may keep them alive; the app continues and the partial output is used.
pub(crate) fn collected(
    out: &Arc<Mutex<Vec<u8>>>,
    err: &Arc<Mutex<Vec<u8>>>,
    out_thread: &std::thread::JoinHandle<()>,
    err_thread: &std::thread::JoinHandle<()>,
) -> (Vec<u8>, Vec<u8>) {
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline && (!out_thread.is_finished() || !err_thread.is_finished()) {
        std::thread::sleep(Duration::from_millis(10));
    }
    let out = out.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
    let err = err.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
    (out, err)
}

/// Stops a live process and, on Windows, the tree it started under the shell.
pub(crate) fn stop_child(child: &mut Child) {
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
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

    /// Windows shows a shortcut by its file name, and the Start Menu keeps shortcuts in folders.
    #[cfg(windows)]
    #[test]
    fn an_app_is_found_by_its_persian_word_among_shortcuts() {
        let dir = temp("launchers");
        fs::create_dir_all(dir.join("Internet")).unwrap();
        fs::write(dir.join("Calculator.lnk"), "").unwrap();
        fs::write(dir.join("Internet").join("Web Browser.LNK"), "").unwrap();
        fs::write(dir.join("Read me.txt"), "").unwrap();

        assert_eq!(find_app_in("ماشین حساب", std::slice::from_ref(&dir)).expect("the calculator").name, "Calculator");
        assert_eq!(find_app_in("مرورگر", std::slice::from_ref(&dir)).expect("a shortcut in a folder").name, "Web Browser");
        assert!(find_app_in("read me", std::slice::from_ref(&dir)).is_none(), "only shortcuts are offered");
        let _ = fs::remove_dir_all(&dir);
    }

    /// The same promise on Linux, where the name is in the `.desktop` file.
    #[cfg(unix)]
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

    /// A launcher whose own displayed name is Persian is found by the Persian word itself,
    /// not only by its English alias (status.md known gap, 2026-12-24).
    #[cfg(unix)]
    #[test]
    fn an_app_whose_own_name_is_persian_is_found_by_that_word() {
        let dir = temp("persian-launchers");
        fs::write(
            dir.join("calculator.desktop"),
            "[Desktop Entry]\nType=Application\nName=ماشین حساب\nExec=gnome-calculator\n",
        )
        .unwrap();

        let found = find_app_in("ماشین حساب", std::slice::from_ref(&dir)).expect("the Persian name itself matches");
        assert_eq!(found.name, "ماشین حساب");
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

    #[cfg(unix)]
    #[test]
    fn a_huge_output_is_discarded_beyond_the_cap() {
        // The readers keep 16 KiB and drain the rest; the command finishes and the detail is cut.
        let said = run_command("yes x | head -c 5000000", Duration::from_secs(5)).unwrap();
        assert!(said.ends_with("… (cut short)"));
        assert!(said.chars().count() <= 4_000 + "\n… (cut short)".chars().count());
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
