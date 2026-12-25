//! The shared Wasmtime engine and one-run sandbox.
//!
//! No filesystem, network, WASI or ambient host interface is linked. The linker binds only the
//! `buddy:skill` capability interfaces present in the component's imports whose permissions were
//! both declared in the signed manifest and allowed by the local policy, and each host call
//! checks its own permission and bound again at call time.

use crate::bindings::RunPre;
use crate::bindings::buddy::skill::types::{CapabilityError, ControlTarget as WitControlTarget, ReadResult as WitReadResult};
use crate::error::{RuntimeError, codes};
use crate::host::{ControlTarget, HostError, ReadFileResult, SkillHost};
use crate::policy::{CapabilityPolicy, PermissionDecision, interface, permission};
use crate::result::{RunAudit, RunOutcome, SkillResult, sanitize_text};
use gateway_marketplace::executable::{ExecutableManifest, HostCeilings, verify_component_bytes};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use wasmtime::StoreContextMut;
use wasmtime::component::{Component, Linker};
use wasmtime::{Config as WasmConfig, Engine, ResourceLimiter, Store, Trap};

/// Notify message cap in Unicode scalar values (characters).
pub const MAX_NOTIFY_CHARS: usize = 500;
/// At most this many `notify` calls per run.
pub const MAX_NOTIFY_PER_RUN: u32 = 8;
/// At most this many host calls of any kind per run.
pub const MAX_HOST_CALLS: u32 = 64;
/// At most this many UTF-8 bytes returned by one `read-file` call.
pub const MAX_READ_FILE_BYTES: usize = 20_000;
/// At most this many UTF-8 bytes read over the whole run.
pub const MAX_READ_TOTAL_BYTES: usize = 128 * 1024;
/// At most this many UTF-8 bytes accepted by one `write-file` call.
pub const MAX_WRITE_FILE_BYTES: usize = 64 * 1024;
/// Bound on the JSON input string passed to the guest's `run` export.
pub const MAX_INPUT_JSON_BYTES: usize = 128 * 1024;

/// Fixed limits for a store beyond linear memory.
const MAX_INSTANCES: usize = 32;
const MAX_TABLES: usize = 16;
const MAX_MEMORIES: usize = 8;
const MIN_WASM_STACK_BYTES: usize = 64 * 1024;
const MAX_WASM_STACK_BYTES: usize = 8 * 1024 * 1024;

/// Engine and host ceilings shared by every run of one [`SkillRuntime`].
#[derive(Clone, Debug)]
pub struct Config {
    /// Guest stack bound passed to `Config::max_wasm_stack`, clamped to 64 KiB..=8 MiB.
    pub max_wasm_stack_bytes: usize,
    /// Deterministic fuel poured per manifest millisecond of timeout.
    pub fuel_per_millisecond: u64,
    /// Supervisor epoch tick interval in milliseconds (1..=1000).
    pub epoch_tick_ms: u64,
    /// The host's hard ceilings; manifest limits are capped by these.
    pub host_ceilings: HostCeilings,
}

impl Default for Config {
    fn default() -> Self {
        Self { max_wasm_stack_bytes: 512 * 1024, fuel_per_millisecond: 1_000_000, epoch_tick_ms: 5, host_ceilings: HostCeilings::default() }
    }
}

/// Cooperative cancellation flag. Set it from another thread; the supervisor advances the epoch
/// and the run returns `stopped_by_person`.
#[derive(Clone, Debug, Default)]
pub struct StopToken {
    stopped: Arc<AtomicBool>,
}

impl StopToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }
}

/// One run request. The caller has already verified entitlement, signature, decryption and the
/// container; the runtime re-verifies the component size/SHA-256 against the manifest.
pub struct RunRequest<'a> {
    pub manifest: &'a ExecutableManifest,
    pub component: &'a [u8],
    pub policy: &'a CapabilityPolicy,
    pub input_json: &'a str,
    pub stop: &'a StopToken,
}

impl<'a> RunRequest<'a> {
    pub fn new(
        manifest: &'a ExecutableManifest,
        component: &'a [u8],
        policy: &'a CapabilityPolicy,
        input_json: &'a str,
        stop: &'a StopToken,
    ) -> Self {
        Self { manifest, component, policy, input_json, stop }
    }
}

/// The shared engine and its run lock. Runs are serialized so the engine's global epoch is
/// supervised for exactly one store at a time (the design's one executable run at a time).
pub struct SkillRuntime {
    engine: Engine,
    config: Config,
    run_lock: Mutex<()>,
}

impl SkillRuntime {
    pub fn new(config: Config) -> Result<Self, RuntimeError> {
        let engine = build_engine(&config).map_err(|_| RuntimeError::new(codes::RUNTIME_UNAVAILABLE))?;
        Ok(Self { engine, config, run_lock: Mutex::new(()) })
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Compile, instantiate and call the component's exported `run(input_json)` once.
    pub fn run<H: SkillHost + 'static>(&self, request: &RunRequest<'_>, host: H) -> Result<RunOutcome, RuntimeError> {
        let _guard = self.run_lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());

        let manifest = request.manifest;
        manifest.validate().map_err(|_| RuntimeError::new(codes::SKILL_INVALID))?;

        // Deny wins before decoding or linking anything. Ask is linked and the host handles the
        // per-call approval; Default for a missing decision is Deny.
        for declared in &manifest.permissions {
            if request.policy.decision(declared) == PermissionDecision::Deny {
                return Err(RuntimeError::new(codes::PERMISSION_DENIED));
            }
        }
        let limits = manifest.limits.capped_by(&self.config.host_ceilings);
        if limits.timeout_ms == 0 || limits.memory_mib == 0 || limits.output_bytes == 0 {
            return Err(RuntimeError::new(codes::SKILL_INVALID));
        }
        if request.stop.is_stopped() {
            return Err(RuntimeError::new(codes::STOPPED_BY_PERSON));
        }
        if request.input_json.len() > MAX_INPUT_JSON_BYTES {
            return Err(RuntimeError::new(codes::INPUT_TOO_LARGE));
        }

        verify_component_bytes(manifest, request.component).map_err(|_| RuntimeError::new(codes::SKILL_INVALID))?;
        let component = Component::new(&self.engine, request.component).map_err(|_| RuntimeError::new(codes::SKILL_INVALID))?;

        let declared_permissions: BTreeSet<String> = manifest.permissions.iter().cloned().collect();
        let imported = inspect_imports(&component, &self.engine, &declared_permissions)?;

        let memory_limit_bytes = usize::try_from(limits.memory_mib)
            .ok()
            .and_then(|mib| mib.checked_mul(1024 * 1024))
            .ok_or_else(|| RuntimeError::new(codes::SKILL_INVALID))?;
        let memory_limit_hit = Arc::new(AtomicBool::new(false));
        let table_elements_limit = (memory_limit_bytes / 8).clamp(1024, 1_000_000);
        let limiter = RunLimiter {
            memory_limit: memory_limit_bytes,
            table_elements_limit,
            instance_limit: MAX_INSTANCES,
            table_limit: MAX_TABLES,
            memory_limit_count: MAX_MEMORIES,
            hit: memory_limit_hit.clone(),
        };

        let mut store = Store::new(
            &self.engine,
            HostState {
                host: Box::new(host),
                permissions: declared_permissions,
                policy: request.policy.clone(),
                stop: request.stop.clone(),
                limiter,
                abort_code: None,
                host_calls: 0,
                notify_count: 0,
                read_bytes: 0,
                write_bytes: 0,
            },
        );
        store.limiter(|state| &mut state.limiter);
        let fuel = limits.timeout_ms.saturating_mul(self.config.fuel_per_millisecond);
        store.set_fuel(fuel).map_err(|_| RuntimeError::new(codes::SKILL_INVALID))?;
        let tick_ms = self.config.epoch_tick_ms.clamp(1, 1000);
        let deadline = Instant::now() + Duration::from_millis(limits.timeout_ms);
        let ticks = limits.timeout_ms.div_ceil(tick_ms).max(1);
        store.set_epoch_deadline(ticks);
        let ticker = Ticker::start(self.engine.clone(), request.stop.clone(), deadline, tick_ms, ticks);

        let mut linker = Linker::<HostState>::new(&self.engine);
        let linked = link_imports(&mut linker, &imported);
        if linked.is_err() {
            drop(ticker);
            return Err(RuntimeError::new(codes::SKILL_INVALID));
        }

        let pre = match linker.instantiate_pre(&component) {
            Ok(pre) => pre,
            Err(_) => {
                drop(ticker);
                return Err(RuntimeError::new(codes::RUNTIME_IMPORT_REFUSED));
            }
        };
        let run_pre = match RunPre::new(pre) {
            Ok(run_pre) => run_pre,
            Err(_) => {
                drop(ticker);
                return Err(RuntimeError::new(codes::SKILL_INVALID));
            }
        };
        if request.stop.is_stopped() {
            drop(ticker);
            return Err(RuntimeError::new(codes::STOPPED_BY_PERSON));
        }

        let run = match run_pre.instantiate(&mut store) {
            Ok(run) => run,
            Err(error) => {
                drop(ticker);
                return Err(classify_error(store.data(), &memory_limit_hit, &error, request.stop, deadline, codes::SKILL_INVALID));
            }
        };

        let call_result = run.call_run(&mut store, request.input_json);
        drop(ticker);

        match call_result {
            Ok(raw) => {
                let data = store.data();
                let audit = RunAudit {
                    host_calls: data.host_calls,
                    notify_count: data.notify_count,
                    read_bytes: data.read_bytes,
                    write_bytes: data.write_bytes,
                    output_bytes: raw.len(),
                };
                let result = SkillResult::parse(&raw, limits.output_bytes as usize)?;
                Ok(RunOutcome { result, audit })
            }
            Err(error) => Err(classify_error(store.data(), &memory_limit_hit, &error, request.stop, deadline, codes::SKILL_CRASHED)),
        }
    }
}

fn build_engine(config: &Config) -> wasmtime::Result<Engine> {
    let mut wasm = WasmConfig::new();
    wasm.epoch_interruption(true);
    wasm.consume_fuel(true);
    wasm.max_wasm_stack(config.max_wasm_stack_bytes.clamp(MIN_WASM_STACK_BYTES, MAX_WASM_STACK_BYTES));
    wasm.debug_info(false);
    wasm.debug_symbols(false);
    wasm.wasm_backtrace_max_frames(None);

    // Minimal core features: no threads/shared memory, no memory64, no GC, no SIMD/relaxed SIMD,
    // no exceptions/tail calls/custom page sizes. Standard component-model lowering features
    // (bulk memory, reference types, multi-value) stay at their defaults so ordinary toolchains
    // can emit components against our WIT world.
    wasm.wasm_shared_everything_threads(false);
    wasm.wasm_memory64(false);
    wasm.wasm_gc(false);
    wasm.wasm_simd(false);
    wasm.wasm_relaxed_simd(false);
    wasm.wasm_tail_call(false);
    wasm.wasm_custom_page_sizes(false);
    wasm.wasm_stack_switching(false);

    // Component model enabled, optional proposals disabled. No WASI is linked by this crate.
    wasm.wasm_component_model(true);
    wasm.wasm_component_model_error_context(false);
    wasm.wasm_component_model_gc(false);
    wasm.wasm_component_model_map(false);
    wasm.wasm_component_model_memory64(false);
    wasm.wasm_component_model_fixed_length_lists(false);
    wasm.wasm_component_model_implements(false);
    wasm.wasm_component_model_canonical_names(false);
    wasm.wasm_component_model_accessors(false);

    // No cache, wat, profiling, coredump or debug-builtins features are compiled in.
    Engine::new(&wasm)
}

#[derive(Default)]
struct ImportedInterfaces {
    types: bool,
    notify: bool,
    apps: bool,
    accessibility: bool,
    workflows: bool,
    files: bool,
}

fn inspect_imports(component: &Component, engine: &Engine, declared: &BTreeSet<String>) -> Result<ImportedInterfaces, RuntimeError> {
    let mut imported = ImportedInterfaces::default();
    for (name, _item) in component.component_type().imports(engine) {
        let required: &[&str] = match name {
            interface::TYPES => {
                imported.types = true;
                continue;
            }
            interface::NOTIFY => {
                imported.notify = true;
                interface::NOTIFY_PERMISSIONS
            }
            interface::APPS => {
                imported.apps = true;
                interface::APPS_PERMISSIONS
            }
            interface::ACCESSIBILITY => {
                imported.accessibility = true;
                interface::ACCESSIBILITY_PERMISSIONS
            }
            interface::WORKFLOWS => {
                imported.workflows = true;
                interface::WORKFLOWS_PERMISSIONS
            }
            interface::FILES => {
                imported.files = true;
                interface::FILES_PERMISSIONS
            }
            _ => return Err(RuntimeError::new(codes::RUNTIME_IMPORT_REFUSED)),
        };
        if !required.iter().any(|permission| declared.contains(*permission)) {
            return Err(RuntimeError::new(codes::RUNTIME_IMPORT_REFUSED));
        }
    }
    Ok(imported)
}

fn link_imports(linker: &mut Linker<HostState>, imported: &ImportedInterfaces) -> wasmtime::Result<()> {
    if imported.types {
        link_empty(linker, interface::TYPES)?;
    }
    if imported.notify {
        link_notify(linker)?;
    }
    if imported.apps {
        link_apps(linker)?;
    }
    if imported.accessibility {
        link_accessibility(linker)?;
    }
    if imported.workflows {
        link_workflows(linker)?;
    }
    if imported.files {
        link_files(linker)?;
    }
    Ok(())
}

fn link_empty(linker: &mut Linker<HostState>, name: &str) -> wasmtime::Result<()> {
    let mut root = linker.root();
    let _instance = root.instance(name)?;
    Ok(())
}

fn link_notify(linker: &mut Linker<HostState>) -> wasmtime::Result<()> {
    let mut root = linker.root();
    let mut inst = root.instance(interface::NOTIFY)?;
    inst.func_wrap(
        "notify",
        |mut caller: StoreContextMut<'_, HostState>, (message,): (String,)| -> wasmtime::Result<(Result<(), CapabilityError>,)> {
            invoke_host(&mut caller, permission::NOTIFY, move |state| {
                state.notify_count = state.notify_count.saturating_add(1);
                if state.notify_count > MAX_NOTIFY_PER_RUN || message.chars().count() > MAX_NOTIFY_CHARS {
                    state.abort(codes::CALL_LIMIT);
                    return Err(wasmtime::Error::msg(codes::CALL_LIMIT));
                }
                let plain = sanitize_text(&message);
                call_host(state, |host| host.notify(&plain))
            })
        },
    )?;
    Ok(())
}

fn link_apps(linker: &mut Linker<HostState>) -> wasmtime::Result<()> {
    let mut root = linker.root();
    let mut inst = root.instance(interface::APPS)?;
    inst.func_wrap(
        "open-app",
        |mut caller: StoreContextMut<'_, HostState>, (app,): (String,)| -> wasmtime::Result<(Result<(), CapabilityError>,)> {
            invoke_host(&mut caller, permission::APPS_OPEN, move |state| call_host(state, |host| host.open_app(&app)))
        },
    )?;
    Ok(())
}

fn link_accessibility(linker: &mut Linker<HostState>) -> wasmtime::Result<()> {
    let mut root = linker.root();
    let mut inst = root.instance(interface::ACCESSIBILITY)?;
    inst.func_wrap(
        "activate-control",
        |mut caller: StoreContextMut<'_, HostState>, (target,): (WitControlTarget,)| -> wasmtime::Result<(Result<(), CapabilityError>,)> {
            let target = ControlTarget { app: target.app, frame: target.frame, role: target.role, name: target.name };
            invoke_host(&mut caller, permission::ACCESSIBILITY_ACTIVATE, move |state| call_host(state, |host| host.activate_control(&target)))
        },
    )?;
    inst.func_wrap(
        "type-text",
        |mut caller: StoreContextMut<'_, HostState>,
         (target, field_id): (WitControlTarget, String)|
         -> wasmtime::Result<(Result<(), CapabilityError>,)> {
            let target = ControlTarget { app: target.app, frame: target.frame, role: target.role, name: target.name };
            invoke_host(&mut caller, permission::ACCESSIBILITY_TYPE, move |state| call_host(state, |host| host.type_text(&target, &field_id)))
        },
    )?;
    Ok(())
}

fn link_workflows(linker: &mut Linker<HostState>) -> wasmtime::Result<()> {
    let mut root = linker.root();
    let mut inst = root.instance(interface::WORKFLOWS)?;
    inst.func_wrap(
        "run-workflow",
        |mut caller: StoreContextMut<'_, HostState>, (name,): (String,)| -> wasmtime::Result<(Result<(), CapabilityError>,)> {
            invoke_host(&mut caller, permission::WORKFLOWS_RUN, move |state| call_host(state, |host| host.run_workflow(&name)))
        },
    )?;
    Ok(())
}

fn link_files(linker: &mut Linker<HostState>) -> wasmtime::Result<()> {
    let mut root = linker.root();
    let mut inst = root.instance(interface::FILES)?;
    inst.func_wrap(
        "read-file",
        |mut caller: StoreContextMut<'_, HostState>, (path,): (String,)| -> wasmtime::Result<(Result<WitReadResult, CapabilityError>,)> {
            invoke_host(&mut caller, permission::FILES_READ, move |state| {
                let result = call_host(state, |host| host.read_file(&path))?;
                match result {
                    Err(error) => Ok(Err(error)),
                    Ok(ReadFileResult { path, contents }) => {
                        if contents.len() > MAX_READ_FILE_BYTES {
                            state.abort(codes::CALL_LIMIT);
                            return Err(wasmtime::Error::msg(codes::CALL_LIMIT));
                        }
                        state.read_bytes = state.read_bytes.saturating_add(contents.len());
                        if state.read_bytes > MAX_READ_TOTAL_BYTES {
                            state.abort(codes::CALL_LIMIT);
                            return Err(wasmtime::Error::msg(codes::CALL_LIMIT));
                        }
                        Ok(Ok(WitReadResult { path, contents }))
                    }
                }
            })
        },
    )?;
    inst.func_wrap(
        "write-file",
        |mut caller: StoreContextMut<'_, HostState>, (path, contents): (String, String)| -> wasmtime::Result<(Result<(), CapabilityError>,)> {
            invoke_host(&mut caller, permission::FILES_WRITE, move |state| {
                if contents.len() > MAX_WRITE_FILE_BYTES {
                    state.abort(codes::CALL_LIMIT);
                    return Err(wasmtime::Error::msg(codes::CALL_LIMIT));
                }
                state.write_bytes = state.write_bytes.saturating_add(contents.len());
                call_host(state, |host| host.write_file(&path, &contents))
            })
        },
    )?;
    Ok(())
}

fn invoke_host<T, F>(caller: &mut StoreContextMut<'_, HostState>, permission: &str, call: F) -> wasmtime::Result<(Result<T, CapabilityError>,)>
where
    F: FnOnce(&mut HostState) -> wasmtime::Result<Result<T, CapabilityError>>,
{
    let state = caller.data_mut();
    if state.abort_code.is_some() {
        return Err(wasmtime::Error::msg("run aborted"));
    }
    if state.stop.is_stopped() {
        state.abort(codes::STOPPED_BY_PERSON);
        return Err(wasmtime::Error::msg(codes::STOPPED_BY_PERSON));
    }
    state.host_calls = state.host_calls.saturating_add(1);
    if state.host_calls > MAX_HOST_CALLS {
        state.abort(codes::CALL_LIMIT);
        return Err(wasmtime::Error::msg(codes::CALL_LIMIT));
    }
    if !state.permission_allowed(permission) {
        state.abort(codes::PERMISSION_DENIED);
        return Err(wasmtime::Error::msg(codes::PERMISSION_DENIED));
    }
    call(state).map(|result| (result,))
}

fn call_host<T>(
    state: &mut HostState,
    call: impl FnOnce(&mut dyn SkillHost) -> Result<T, HostError>,
) -> wasmtime::Result<Result<T, CapabilityError>> {
    match call(state.host.as_mut()) {
        Ok(value) => Ok(Ok(value)),
        Err(error) if error.fatal => {
            state.abort(error.code);
            Err(wasmtime::Error::msg("host fatal"))
        }
        Err(error) => Ok(Err(CapabilityError { code: error.code })),
    }
}

struct RunLimiter {
    memory_limit: usize,
    table_elements_limit: usize,
    instance_limit: usize,
    table_limit: usize,
    memory_limit_count: usize,
    hit: Arc<AtomicBool>,
}

impl ResourceLimiter for RunLimiter {
    fn memory_growing(&mut self, _current: usize, desired: usize, maximum: Option<usize>) -> wasmtime::Result<bool> {
        if desired > self.memory_limit || maximum.is_some_and(|max| desired > max) {
            self.hit.store(true, Ordering::SeqCst);
            return Err(wasmtime::Error::msg(codes::MEMORY_LIMIT));
        }
        Ok(true)
    }

    fn memory_grow_failed(&mut self, _error: wasmtime::Error) -> wasmtime::Result<()> {
        Ok(())
    }

    fn table_growing(&mut self, _current: usize, desired: usize, maximum: Option<usize>) -> wasmtime::Result<bool> {
        if desired > self.table_elements_limit || maximum.is_some_and(|max| desired > max) {
            self.hit.store(true, Ordering::SeqCst);
            return Err(wasmtime::Error::msg(codes::MEMORY_LIMIT));
        }
        Ok(true)
    }

    fn table_grow_failed(&mut self, _error: wasmtime::Error) -> wasmtime::Result<()> {
        Ok(())
    }

    fn instances(&self) -> usize {
        self.instance_limit
    }

    fn tables(&self) -> usize {
        self.table_limit
    }

    fn memories(&self) -> usize {
        self.memory_limit_count
    }
}

struct HostState {
    host: Box<dyn SkillHost>,
    permissions: BTreeSet<String>,
    policy: CapabilityPolicy,
    stop: StopToken,
    limiter: RunLimiter,
    abort_code: Option<String>,
    host_calls: u32,
    notify_count: u32,
    read_bytes: usize,
    write_bytes: usize,
}

impl HostState {
    fn abort(&mut self, code: impl Into<String>) {
        if self.abort_code.is_none() {
            self.abort_code = Some(code.into());
        }
    }

    fn permission_allowed(&self, permission: &str) -> bool {
        self.permissions.contains(permission) && self.policy.allows(permission)
    }
}

struct Ticker {
    stop_tx: mpsc::Sender<()>,
    handle: Option<JoinHandle<()>>,
}

impl Ticker {
    fn start(engine: Engine, stop: StopToken, deadline: Instant, tick_ms: u64, ticks: u64) -> Self {
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let handle = thread::spawn(move || {
            loop {
                match stop_rx.recv_timeout(Duration::from_millis(tick_ms)) {
                    Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if stop.is_stopped() || Instant::now() >= deadline {
                            // Single run owns the engine epoch while this ticker lives; advance past
                            // the store's deadline so it traps at its next epoch check.
                            for _ in 0..=ticks {
                                engine.increment_epoch();
                            }
                            return;
                        }
                        engine.increment_epoch();
                    }
                }
            }
        });
        Self { stop_tx, handle: Some(handle) }
    }
}

impl Drop for Ticker {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(());
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn classify_error(
    state: &HostState,
    memory_limit_hit: &AtomicBool,
    error: &wasmtime::Error,
    stop: &StopToken,
    _deadline: Instant,
    fallback: &'static str,
) -> RuntimeError {
    if let Some(code) = &state.abort_code {
        return RuntimeError::new(code.clone());
    }
    if stop.is_stopped() {
        return RuntimeError::new(codes::STOPPED_BY_PERSON);
    }
    if memory_limit_hit.load(Ordering::SeqCst) {
        return RuntimeError::new(codes::MEMORY_LIMIT);
    }
    if let Some(trap) = error.downcast_ref::<Trap>() {
        return match trap {
            Trap::Interrupt => RuntimeError::new(codes::SKILL_TIMEOUT),
            Trap::OutOfFuel => RuntimeError::new(codes::FUEL_EXHAUSTED),
            _ => RuntimeError::new(codes::SKILL_CRASHED),
        };
    }
    RuntimeError::new(fallback)
}
