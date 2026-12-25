use gateway_marketplace::LocalizedText;
use gateway_marketplace::executable::{
    COMPONENT_FORMAT, COMPONENT_WORLD, ComponentDescriptor, EXECUTABLE_MANIFEST_VERSION, EXECUTABLE_RUNTIME, ExecutableAction, ExecutableLimits,
    ExecutableManifest,
};
use sha2::{Digest, Sha256};
use skill_runtime::policy::permission;
use skill_runtime::{
    CapabilityPolicy, Config, ControlTarget, HostError, PermissionDecision, ReadFileResult, RunRequest, SkillHost, SkillRuntime, StopToken,
};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const NORMAL: &[u8] = include_bytes!("fixtures/normal.wasm");
const ALL_HOSTS: &[u8] = include_bytes!("fixtures/all_hosts.wasm");
const FILES_IO: &[u8] = include_bytes!("fixtures/files_io.wasm");
const READ_MANY: &[u8] = include_bytes!("fixtures/read_many.wasm");
const WRITE_BIG: &[u8] = include_bytes!("fixtures/write_big.wasm");
const NOTIFY_MANY: &[u8] = include_bytes!("fixtures/notify_many.wasm");
const NOTIFY_LONG: &[u8] = include_bytes!("fixtures/notify_long.wasm");
const CALL_MANY: &[u8] = include_bytes!("fixtures/call_many.wasm");
const LOOP_GUEST: &[u8] = include_bytes!("fixtures/loop_guest.wasm");
const MEMORY_BOMB: &[u8] = include_bytes!("fixtures/memory_bomb.wasm");
const STACK_TRAP: &[u8] = include_bytes!("fixtures/stack_trap.wasm");
const OUTPUT_LARGE: &[u8] = include_bytes!("fixtures/output_large.wasm");
const CONTROL_RESULT: &[u8] = include_bytes!("fixtures/control_result.wasm");
const INVALID_RESULT: &[u8] = include_bytes!("fixtures/invalid_result.wasm");
const FORBIDDEN_EXTRA: &[u8] = include_bytes!("fixtures/forbidden_extra.wasm");
const FORBIDDEN_WASI: &[u8] = include_bytes!("fixtures/forbidden_wasi.wasm");
const MISSING_RUN: &[u8] = include_bytes!("fixtures/missing_run.wasm");

const ALL_PERMISSIONS: [&str; 7] = [
    permission::APPS_OPEN,
    permission::NOTIFY,
    permission::ACCESSIBILITY_ACTIVATE,
    permission::ACCESSIBILITY_TYPE,
    permission::WORKFLOWS_RUN,
    permission::FILES_READ,
    permission::FILES_WRITE,
];

fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn manifest_for(component: &[u8], permissions: &[&str], limits: ExecutableLimits) -> ExecutableManifest {
    ExecutableManifest {
        manifest_version: EXECUTABLE_MANIFEST_VERSION,
        runtime: EXECUTABLE_RUNTIME.to_owned(),
        skill_id: "test-skill".to_owned(),
        entry: "main".to_owned(),
        permissions: permissions.iter().map(|permission| (*permission).to_owned()).collect(),
        limits,
        actions: vec![ExecutableAction {
            id: "main".to_owned(),
            label: LocalizedText { en: "Run".to_owned(), fa: "اجرا".to_owned() },
            inputs: Vec::new(),
        }],
        component: ComponentDescriptor {
            format: COMPONENT_FORMAT.to_owned(),
            world: COMPONENT_WORLD.to_owned(),
            sha256: sha256_hex(component),
            size: component.len() as u64,
        },
    }
}

fn policy_for(permissions: &[&str]) -> CapabilityPolicy {
    permissions.iter().fold(CapabilityPolicy::deny_all(), |policy, permission| policy.allow(*permission))
}

fn runtime_with_config(config: Config) -> SkillRuntime {
    SkillRuntime::new(config).expect("engine builds")
}

fn runtime() -> SkillRuntime {
    runtime_with_config(Config::default())
}

fn run_with(
    runtime: &SkillRuntime,
    component: &[u8],
    manifest: &ExecutableManifest,
    policy: &CapabilityPolicy,
    host: TestHost,
) -> (Result<skill_runtime::RunOutcome, skill_runtime::RuntimeError>, Arc<Mutex<MockState>>) {
    let stop = StopToken::new();
    let request = RunRequest::new(manifest, component, policy, r#"{"action":"main","inputs":{}}"#, &stop);
    let state = host.state.clone();
    let outcome = runtime.run(&request, host);
    (outcome, state)
}

#[derive(Clone, Default)]
struct TestHost {
    state: Arc<Mutex<MockState>>,
}

#[derive(Debug, Clone, Default)]
struct MockState {
    notifications: Vec<String>,
    opens: Vec<String>,
    activations: Vec<ControlTarget>,
    typings: Vec<(ControlTarget, String)>,
    workflows: Vec<String>,
    reads: Vec<String>,
    writes: Vec<(String, String)>,
    read_contents: String,
    fail_method: Option<String>,
    fail_code: String,
    fail_fatal: bool,
    calls: usize,
}

impl TestHost {
    fn new() -> Self {
        let state = MockState { read_contents: "hello from file".to_owned(), ..MockState::default() };
        Self { state: Arc::new(Mutex::new(state)) }
    }

    fn with(self, configure: impl FnOnce(&mut MockState)) -> Self {
        configure(&mut self.state.lock().expect("host state"));
        self
    }

    fn fail(self, method: &str, code: &str, fatal: bool) -> Self {
        self.with(|state| {
            state.fail_method = Some(method.to_owned());
            state.fail_code = code.to_owned();
            state.fail_fatal = fatal;
        })
    }

    fn take_error(&self, method: &str) -> Result<(), HostError> {
        let state = self.state.lock().expect("host state");
        if state.fail_method.as_deref() == Some(method) {
            return Err(HostError::new(state.fail_code.clone(), state.fail_fatal));
        }
        Ok(())
    }

    fn record(&self, f: impl FnOnce(&mut MockState)) {
        let mut state = self.state.lock().expect("host state");
        state.calls += 1;
        f(&mut state);
    }
}

impl SkillHost for TestHost {
    fn notify(&mut self, message: &str) -> Result<(), HostError> {
        self.record(|state| state.notifications.push(message.to_owned()));
        self.take_error("notify")
    }

    fn open_app(&mut self, app: &str) -> Result<(), HostError> {
        self.record(|state| state.opens.push(app.to_owned()));
        self.take_error("open_app")
    }

    fn activate_control(&mut self, target: &ControlTarget) -> Result<(), HostError> {
        self.record(|state| state.activations.push(target.clone()));
        self.take_error("activate_control")
    }

    fn type_text(&mut self, target: &ControlTarget, field_id: &str) -> Result<(), HostError> {
        self.record(|state| state.typings.push((target.clone(), field_id.to_owned())));
        self.take_error("type_text")
    }

    fn run_workflow(&mut self, name: &str) -> Result<(), HostError> {
        self.record(|state| state.workflows.push(name.to_owned()));
        self.take_error("run_workflow")
    }

    fn read_file(&mut self, path: &str) -> Result<ReadFileResult, HostError> {
        self.record(|state| state.reads.push(path.to_owned()));
        self.take_error("read_file")?;
        let contents = self.state.lock().expect("host state").read_contents.clone();
        Ok(ReadFileResult { path: path.to_owned(), contents })
    }

    fn write_file(&mut self, path: &str, contents: &str) -> Result<(), HostError> {
        self.record(|state| state.writes.push((path.to_owned(), contents.to_owned())));
        self.take_error("write_file")
    }
}

fn assert_code<T: std::fmt::Debug>(result: Result<T, skill_runtime::RuntimeError>, expected: &str) {
    match result {
        Ok(value) => panic!("expected error code {expected}, got Ok({value:?})"),
        Err(error) => assert_eq!(error.code(), expected, "unexpected stable runtime code"),
    }
}

#[test]
fn normal_run_calls_notify_and_returns_parsed_result() {
    let manifest = manifest_for(NORMAL, &[permission::NOTIFY], ExecutableLimits::default());
    let policy = policy_for(&[permission::NOTIFY]);
    let host = TestHost::new();
    let (outcome, state) = run_with(&runtime(), NORMAL, &manifest, &policy, host);
    let outcome = outcome.expect("normal run succeeds");
    assert!(outcome.result.ok);
    assert_eq!(outcome.result.code, None);
    let message = outcome.result.message.expect("bilingual message");
    assert_eq!(message.en, "Done");
    assert_eq!(message.fa, "انجام شد");
    assert_eq!(outcome.result.data.as_deref(), Some("result"));
    assert_eq!(outcome.audit.host_calls, 1);
    assert_eq!(outcome.audit.notify_count, 1);
    assert!(outcome.audit.output_bytes > 0);
    let state = state.lock().expect("host state");
    assert_eq!(state.notifications, vec!["hello from skill".to_owned()]);
    assert_eq!(state.calls, 1);
}

#[test]
fn all_host_interfaces_are_wired_with_simple_types() {
    let manifest = manifest_for(ALL_HOSTS, &ALL_PERMISSIONS, ExecutableLimits::default());
    let policy = policy_for(&ALL_PERMISSIONS);
    let host = TestHost::new().with(|state| state.read_contents = "abc".to_owned());
    let (outcome, state) = run_with(&runtime(), ALL_HOSTS, &manifest, &policy, host);
    let outcome = outcome.expect("all host calls succeed");
    assert!(outcome.result.ok);
    assert_eq!(outcome.result.data.as_deref(), Some("hosts"));
    assert_eq!(outcome.audit.host_calls, 7);
    assert_eq!(outcome.audit.notify_count, 1);
    assert_eq!(outcome.audit.read_bytes, 3);
    assert_eq!(outcome.audit.write_bytes, 3);
    let state = state.lock().expect("host state");
    assert_eq!(state.notifications, vec!["hello from all hosts".to_owned()]);
    assert_eq!(state.opens, vec!["notes".to_owned()]);
    let target = ControlTarget { app: "notes".to_owned(), frame: "main".to_owned(), role: "button".to_owned(), name: "Save".to_owned() };
    assert_eq!(state.activations, vec![target.clone()]);
    assert_eq!(state.typings, vec![(target, "title".to_owned())]);
    assert_eq!(state.workflows, vec!["daily".to_owned()]);
    assert_eq!(state.reads, vec!["notes.txt".to_owned()]);
    assert_eq!(state.writes, vec![("copy.txt".to_owned(), "abc".to_owned())]);
}

#[test]
fn ask_policy_is_linked_for_host_approval() {
    let manifest = manifest_for(NORMAL, &[permission::NOTIFY], ExecutableLimits::default());
    let policy = CapabilityPolicy::deny_all().ask(permission::NOTIFY);
    assert_eq!(policy.decision(permission::NOTIFY), PermissionDecision::Ask);
    let host = TestHost::new();
    let (outcome, state) = run_with(&runtime(), NORMAL, &manifest, &policy, host);
    assert!(outcome.expect("Ask is linked").result.ok);
    assert_eq!(state.lock().expect("host state").calls, 1);
}

#[test]
fn declared_but_denied_policy_refuses_before_run() {
    let manifest = manifest_for(NORMAL, &[permission::NOTIFY], ExecutableLimits::default());
    let policy = CapabilityPolicy::deny_all();
    let host = TestHost::new();
    let (outcome, state) = run_with(&runtime(), NORMAL, &manifest, &policy, host);
    assert_code(outcome, "permission_denied");
    assert_eq!(state.lock().expect("host state").calls, 0);
}

#[test]
fn undeclared_permission_import_is_refused() {
    let manifest = manifest_for(NORMAL, &[], ExecutableLimits::default());
    let policy = CapabilityPolicy::deny_all();
    let host = TestHost::new();
    let (outcome, state) = run_with(&runtime(), NORMAL, &manifest, &policy, host);
    assert_code(outcome, "runtime_import_refused");
    assert_eq!(state.lock().expect("host state").calls, 0);
}

#[test]
fn fine_grained_file_permission_is_checked_at_call_time() {
    // The component imports the `files` interface (which includes write-file), but the manifest
    // declares only files.read. Linking is allowed for read; write-file is refused when called.
    let manifest = manifest_for(FILES_IO, &[permission::FILES_READ], ExecutableLimits::default());
    let policy = policy_for(&[permission::FILES_READ]);
    let host = TestHost::new();
    let (outcome, state) = run_with(&runtime(), FILES_IO, &manifest, &policy, host);
    assert_code(outcome, "permission_denied");
    let state = state.lock().expect("host state");
    assert_eq!(state.reads, vec!["notes.txt".to_owned()]);
    assert!(state.writes.is_empty());
}

#[test]
fn forbidden_extra_interface_import_is_refused() {
    let manifest = manifest_for(FORBIDDEN_EXTRA, &[permission::NOTIFY], ExecutableLimits::default());
    let policy = policy_for(&[permission::NOTIFY]);
    let host = TestHost::new();
    let (outcome, state) = run_with(&runtime(), FORBIDDEN_EXTRA, &manifest, &policy, host);
    assert_code(outcome, "runtime_import_refused");
    assert_eq!(state.lock().expect("host state").calls, 0);
}

#[test]
fn forbidden_wasi_import_is_refused() {
    let manifest = manifest_for(FORBIDDEN_WASI, &[], ExecutableLimits::default());
    let policy = CapabilityPolicy::deny_all();
    let host = TestHost::new();
    let (outcome, state) = run_with(&runtime(), FORBIDDEN_WASI, &manifest, &policy, host);
    assert_code(outcome, "runtime_import_refused");
    assert_eq!(state.lock().expect("host state").calls, 0);
}

#[test]
fn read_file_per_call_cap_is_enforced() {
    let manifest = manifest_for(FILES_IO, &[permission::FILES_READ, permission::FILES_WRITE], ExecutableLimits::default());
    let policy = policy_for(&[permission::FILES_READ, permission::FILES_WRITE]);
    let host = TestHost::new().with(|state| state.read_contents = "x".repeat(20_001));
    let (outcome, state) = run_with(&runtime(), FILES_IO, &manifest, &policy, host);
    assert_code(outcome, "call_limit");
    let state = state.lock().expect("host state");
    assert_eq!(state.reads.len(), 1);
    assert!(state.writes.is_empty());
}

#[test]
fn read_file_cumulative_cap_is_enforced() {
    let manifest = manifest_for(READ_MANY, &[permission::FILES_READ], ExecutableLimits::default());
    let policy = policy_for(&[permission::FILES_READ]);
    let host = TestHost::new().with(|state| state.read_contents = "x".repeat(20_000));
    let (outcome, state) = run_with(&runtime(), READ_MANY, &manifest, &policy, host);
    assert_code(outcome, "call_limit");
    // 6 × 20,000 = 120,000 bytes pass; the 7th call pushes the total over 128 KiB.
    assert_eq!(state.lock().expect("host state").reads.len(), 7);
}

#[test]
fn write_file_cap_is_enforced_before_host_call() {
    let manifest = manifest_for(WRITE_BIG, &[permission::FILES_WRITE], ExecutableLimits::default());
    let policy = policy_for(&[permission::FILES_WRITE]);
    let host = TestHost::new();
    let (outcome, state) = run_with(&runtime(), WRITE_BIG, &manifest, &policy, host);
    assert_code(outcome, "call_limit");
    assert!(state.lock().expect("host state").writes.is_empty());
}

#[test]
fn notify_count_cap_is_enforced() {
    let manifest = manifest_for(NOTIFY_MANY, &[permission::NOTIFY], ExecutableLimits::default());
    let policy = policy_for(&[permission::NOTIFY]);
    let host = TestHost::new();
    let (outcome, state) = run_with(&runtime(), NOTIFY_MANY, &manifest, &policy, host);
    assert_code(outcome, "call_limit");
    assert_eq!(state.lock().expect("host state").notifications.len(), 8);
}

#[test]
fn notify_length_cap_is_enforced_before_host_call() {
    let manifest = manifest_for(NOTIFY_LONG, &[permission::NOTIFY], ExecutableLimits::default());
    let policy = policy_for(&[permission::NOTIFY]);
    let host = TestHost::new();
    let (outcome, state) = run_with(&runtime(), NOTIFY_LONG, &manifest, &policy, host);
    assert_code(outcome, "call_limit");
    assert!(state.lock().expect("host state").notifications.is_empty());
}

#[test]
fn total_host_call_cap_is_enforced() {
    let manifest = manifest_for(CALL_MANY, &[permission::APPS_OPEN], ExecutableLimits::default());
    let policy = policy_for(&[permission::APPS_OPEN]);
    let host = TestHost::new();
    let (outcome, state) = run_with(&runtime(), CALL_MANY, &manifest, &policy, host);
    assert_code(outcome, "call_limit");
    assert_eq!(state.lock().expect("host state").opens.len(), 64);
}

#[test]
fn infinite_loop_exhausts_fuel_with_exact_code() {
    let manifest = manifest_for(LOOP_GUEST, &[], ExecutableLimits::default());
    let policy = CapabilityPolicy::deny_all();
    // One fuel unit per millisecond makes the deterministic fuel cap hit long before the epoch.
    let runtime = runtime_with_config(Config { fuel_per_millisecond: 1, ..Config::default() });
    let host = TestHost::new();
    let (outcome, state) = run_with(&runtime, LOOP_GUEST, &manifest, &policy, host);
    // Negative control: without fuel, this loop would time out or hang instead of this code.
    assert_code(outcome, "fuel_exhausted");
    assert_eq!(state.lock().expect("host state").calls, 0);
}

#[test]
fn infinite_loop_times_out_with_exact_code() {
    let limits = ExecutableLimits { timeout_ms: 500, memory_mib: 16, output_bytes: 1024 };
    let manifest = manifest_for(LOOP_GUEST, &[], limits);
    let policy = CapabilityPolicy::deny_all();
    // Plenty of fuel so the wall-clock epoch supervisor is what stops the guest.
    let runtime = runtime_with_config(Config { fuel_per_millisecond: 1_000_000_000, ..Config::default() });
    let host = TestHost::new();
    let started = Instant::now();
    let (outcome, _) = run_with(&runtime, LOOP_GUEST, &manifest, &policy, host);
    // Negative control: without the epoch deadline this loop would never return this code.
    assert_code(outcome, "skill_timeout");
    assert!(started.elapsed() >= Duration::from_millis(400));
}

#[test]
fn stop_token_stops_a_running_loop_with_exact_code() {
    let limits = ExecutableLimits { timeout_ms: 10_000, memory_mib: 16, output_bytes: 1024 };
    let manifest = manifest_for(LOOP_GUEST, &[], limits);
    let policy = CapabilityPolicy::deny_all();
    let runtime = runtime_with_config(Config { fuel_per_millisecond: 1_000_000_000, ..Config::default() });
    let stop = StopToken::new();
    let stopper = stop.clone();
    let stopper_thread = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        stopper.stop();
    });
    let request = RunRequest::new(&manifest, LOOP_GUEST, &policy, r#"{"action":"main","inputs":{}}"#, &stop);
    let started = Instant::now();
    let outcome = runtime.run(&request, TestHost::new());
    stopper_thread.join().expect("stopper thread");
    // Negative control: without Stop/epoch handling this would run until the 10 s timeout.
    assert_code(outcome, "stopped_by_person");
    assert!(started.elapsed() < Duration::from_secs(4));
}

#[test]
fn memory_growth_over_manifest_limit_reports_memory_limit() {
    let limits = ExecutableLimits { timeout_ms: 10_000, memory_mib: 16, output_bytes: 1024 };
    let manifest = manifest_for(MEMORY_BOMB, &[], limits);
    let policy = CapabilityPolicy::deny_all();
    let host = TestHost::new();
    let (outcome, _) = run_with(&runtime(), MEMORY_BOMB, &manifest, &policy, host);
    // Negative control: without the ResourceLimiter memory.grow succeeds and the run returns Ok.
    assert_code(outcome, "memory_limit");
}

#[test]
fn stack_overflow_reports_skill_crashed() {
    let manifest = manifest_for(STACK_TRAP, &[], ExecutableLimits::default());
    let policy = CapabilityPolicy::deny_all();
    let host = TestHost::new();
    let (outcome, _) = run_with(&runtime(), STACK_TRAP, &manifest, &policy, host);
    assert_code(outcome, "skill_crashed");
}

#[test]
fn oversized_guest_output_reports_output_too_large() {
    let limits = ExecutableLimits { timeout_ms: 10_000, memory_mib: 64, output_bytes: 1024 };
    let manifest = manifest_for(OUTPUT_LARGE, &[], limits);
    let policy = CapabilityPolicy::deny_all();
    let host = TestHost::new();
    let (outcome, _) = run_with(&runtime(), OUTPUT_LARGE, &manifest, &policy, host);
    // Negative control: without the output cap the parsed result would be Ok or shape-invalid.
    assert_code(outcome, "output_too_large");
}

#[test]
fn guest_result_control_and_ansi_sequences_are_stripped() {
    let manifest = manifest_for(CONTROL_RESULT, &[], ExecutableLimits::default());
    let policy = CapabilityPolicy::deny_all();
    let host = TestHost::new();
    let (outcome, _) = run_with(&runtime(), CONTROL_RESULT, &manifest, &policy, host);
    let outcome = outcome.expect("control fixture returns a valid result");
    assert!(outcome.result.ok);
    let message = outcome.result.message.expect("bilingual message");
    assert_eq!(message.en, "Done");
    assert_eq!(message.fa, "انجام شد");
    assert_eq!(outcome.result.data.as_deref(), Some("abc"));
    for text in [&message.en, &message.fa, outcome.result.data.as_ref().expect("data")] {
        assert!(!text.chars().any(char::is_control), "control character leaked: {text:?}");
        assert!(!text.contains('\u{1b}'));
    }
}

#[test]
fn malformed_guest_result_is_skill_invalid() {
    let manifest = manifest_for(INVALID_RESULT, &[], ExecutableLimits::default());
    let policy = CapabilityPolicy::deny_all();
    let host = TestHost::new();
    let (outcome, _) = run_with(&runtime(), INVALID_RESULT, &manifest, &policy, host);
    assert_code(outcome, "skill_invalid");
}

#[test]
fn missing_run_export_is_skill_invalid() {
    let manifest = manifest_for(MISSING_RUN, &[], ExecutableLimits::default());
    let policy = CapabilityPolicy::deny_all();
    let host = TestHost::new();
    let (outcome, _) = run_with(&runtime(), MISSING_RUN, &manifest, &policy, host);
    assert_code(outcome, "skill_invalid");
}

#[test]
fn bad_component_bytes_are_skill_invalid() {
    let component = b"not a wasm component";
    let manifest = manifest_for(component, &[], ExecutableLimits::default());
    let policy = CapabilityPolicy::deny_all();
    let host = TestHost::new();
    let (outcome, _) = run_with(&runtime(), component, &manifest, &policy, host);
    assert_code(outcome, "skill_invalid");
}

#[test]
fn fatal_host_errors_stop_the_run_with_their_stable_code() {
    for (method, code) in [("notify", "blocked_target"), ("notify", "approval_declined"), ("notify", "approval_timeout")] {
        let manifest = manifest_for(ALL_HOSTS, &ALL_PERMISSIONS, ExecutableLimits::default());
        let policy = policy_for(&ALL_PERMISSIONS);
        let host = TestHost::new().fail(method, code, true);
        let (outcome, state) = run_with(&runtime(), ALL_HOSTS, &manifest, &policy, host);
        assert_code(outcome, code);
        let state = state.lock().expect("host state");
        // The guest calls notify first and would continue to open_app if it were not trapped.
        assert_eq!(state.notifications.len(), 1);
        assert!(state.opens.is_empty(), "fatal host error must stop before the next call");
    }
}

#[test]
fn nonfatal_host_error_is_returned_as_capability_error() {
    let manifest = manifest_for(NORMAL, &[permission::NOTIFY], ExecutableLimits::default());
    let policy = policy_for(&[permission::NOTIFY]);
    let host = TestHost::new().fail("notify", "temporary_failure", false);
    let (outcome, state) = run_with(&runtime(), NORMAL, &manifest, &policy, host);
    let outcome = outcome.expect("non-fatal host error does not stop the guest");
    assert!(outcome.result.ok);
    assert_eq!(state.lock().expect("host state").notifications.len(), 1);
}

#[test]
fn runtime_writes_no_cache_core_or_plaintext_files_in_temp_cwd() {
    static CWD_LOCK: Mutex<()> = Mutex::new(());
    let _guard = CWD_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let original = std::env::current_dir().expect("cwd");
    let dir = std::env::temp_dir().join(format!(
        "skill-runtime-cwd-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("time").as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("temp cwd");
    std::env::set_current_dir(&dir).expect("enter temp cwd");
    let manifest = manifest_for(NORMAL, &[permission::NOTIFY], ExecutableLimits::default());
    let policy = policy_for(&[permission::NOTIFY]);
    let host = TestHost::new();
    let (outcome, _) = run_with(&runtime(), NORMAL, &manifest, &policy, host);
    let entries: BTreeMap<String, ()> =
        std::fs::read_dir(&dir).expect("read temp cwd").map(|entry| (entry.expect("entry").file_name().to_string_lossy().into_owned(), ())).collect();
    std::env::set_current_dir(&original).expect("restore cwd");
    std::fs::remove_dir_all(&dir).expect("clean temp cwd");
    assert!(outcome.expect("run succeeds").result.ok);
    assert!(entries.is_empty(), "runtime created files in cwd: {entries:?}");
}

#[test]
fn result_parser_enforces_shape_and_stable_codes() {
    let parsed = skill_runtime::SkillResult::parse(r#"{"ok":true,"data":"<b>plain</b>\u001b[31m"}"#, 1024).expect("valid result");
    assert_eq!(parsed.data.as_deref(), Some("<b>plain</b>"));
    assert_code(skill_runtime::SkillResult::parse(r#"{"ok":true}"#, 3), "output_too_large");
    assert_code(skill_runtime::SkillResult::parse(r#"{"ok":true,"unknown":1}"#, 1024), "skill_invalid");
    assert_code(skill_runtime::SkillResult::parse(r#"{"ok":true,"ok":true}"#, 1024), "skill_invalid");
    assert_code(skill_runtime::SkillResult::parse(r#"{"ok":false,"code":"Bad Code"}"#, 1024), "skill_invalid");
    assert_code(skill_runtime::SkillResult::parse(r#"{"ok":false}"#, 1024), "skill_invalid");
    let failed =
        skill_runtime::SkillResult::parse(r#"{"ok":false,"code":"guest_failed","message":{"en":"No","fa":"نه"}}"#, 1024).expect("valid failure");
    assert!(!failed.ok);
    assert_eq!(failed.code.as_deref(), Some("guest_failed"));
}

#[test]
fn stop_flag_set_before_run_returns_immediately() {
    let manifest = manifest_for(NORMAL, &[permission::NOTIFY], ExecutableLimits::default());
    let policy = policy_for(&[permission::NOTIFY]);
    let stop = StopToken::new();
    stop.stop();
    let request = RunRequest::new(&manifest, NORMAL, &policy, r#"{"action":"main","inputs":{}}"#, &stop);
    let outcome = runtime().run(&request, TestHost::new());
    assert_code(outcome, "stopped_by_person");
}
