# skill-runtime (phase 3)

In-process capability sandbox for executable marketplace skill components: version-2 manifests
and `GRSK2\0` containers from `gateway-marketplace::executable`, run as WebAssembly components
against `wit/skill.wit` (`buddy:skill/run@1.0.0`). It is a workspace member.

The crate performs **no file I/O** and writes no cache, compiled artifact, plaintext container,
JIT image, log or core dump. It links **no WASI** (not even `wasmtime-wasi`): the guest gets only
the `buddy:skill` capability imports the signed manifest and local policy allow. This is stronger
than the design's optional minimal WASI subset; the design document should be updated to record
it. The runtime also pins `wasmtime = "=51.0.1"`, not the design's 52.0.1, because wasmtime 52
requires Rust 1.98 while the workspace floor is Rust 1.97 (local `rustc 1.97.1`); the design
should record this pin.

## Wasmtime features and engine configuration

`wasmtime` is pinned exactly with `default-features = false` and these features only:

- `runtime`, `std`, `cranelift`, `component-model`

Disabled: `cache`, `wat` (binary components only), `profiling`, `coredump`, `debug-builtins`,
`debug`, `parallel-compilation`, `pooling-allocator`, `threads`, `gc*`, `stack-switching`,
`component-model-async`, `addr2line`, `backtrace`, `demangle`, `all-arch`.

One shared `Engine` per `SkillRuntime` is built with:

- `epoch_interruption(true)` and `consume_fuel(true)`
- `max_wasm_stack` bounded (default 512 KiB, clamped to 64 KiB..=8 MiB)
- minimal features: threads/shared-everything/threads-component, memory64 (core and component),
  GC (core and component), SIMD, relaxed SIMD, tail calls, exceptions, custom page sizes, stack
  switching and optional component-model proposals disabled; no cache/coredump/debug/backtrace
- no ambient imports: the linker only defines the imported `buddy:skill` interfaces and an empty
  type-only `buddy:skill/types@1.0.0` instance; no WASI, sockets, filesystem preopens, clocks,
  random, environment, argv, stdin/stdout/stderr or processes exist

Each run takes the runtime's run lock (one run at a time), validates the manifest, applies the
policy, verifies the component size/SHA-256 against the manifest, compiles in memory, checks
imports, and creates a **fresh** `Store` with:

- a `ResourceLimiter`: linear memory at most `memory_mib × 1 MiB`; table elements at most
  `min(memory_bytes / 8, 1_000_000)`; at most 32 instances, 16 tables and 8 memories. Growth past
  the memory limit traps and reports `memory_limit`.
- fresh fuel `timeout_ms × Config::fuel_per_millisecond` (default 1,000,000 per ms)
- an epoch deadline and a supervisor ticker thread (`Config::epoch_tick_ms`, default 5 ms) that
  advances the engine epoch and wakes immediately when the run finishes; it joins before `run`
  returns
- a fresh `StopToken` check; `StopToken::stop()` from another thread traps the guest within a
  tick and returns `stopped_by_person`

## Public API

Re-exported at the crate root:

```rust
SkillRuntime::new(Config) -> Result<SkillRuntime, RuntimeError>
SkillRuntime::run<H: SkillHost + 'static>(&self, &RunRequest<'_>, host: H)
    -> Result<RunOutcome, RuntimeError>
```

```rust
pub struct Config {
    pub max_wasm_stack_bytes: usize,   // default 512 KiB, clamped 64 KiB..=8 MiB
    pub fuel_per_millisecond: u64,     // default 1_000_000
    pub epoch_tick_ms: u64,            // default 5, clamped 1..=1000
    pub host_ceilings: HostCeilings,   // gateway_marketplace::executable::HostCeilings
}

pub struct RunRequest<'a> {
    pub manifest: &'a ExecutableManifest,
    pub component: &'a [u8],
    pub policy: &'a CapabilityPolicy,
    pub input_json: &'a str,
    pub stop: &'a StopToken,
}
RunRequest::new(manifest, component, policy, input_json, stop)

pub struct StopToken; // Clone, Debug, Default; new(), stop(), is_stopped()

pub struct RunOutcome { pub result: SkillResult, pub audit: RunAudit }
pub struct RunAudit {
    pub host_calls: u32,
    pub notify_count: u32,
    pub read_bytes: usize,
    pub write_bytes: usize,
    pub output_bytes: usize,
}

pub struct SkillResult {
    pub ok: bool,
    pub code: Option<String>,
    pub message: Option<LocalizedText>, // { en, fa }
    pub data: Option<String>,
}
SkillResult::parse(raw: &str, output_bytes: usize) -> Result<SkillResult, RuntimeError>
```

`host` is owned (`'static`) because Wasmtime's `Store<T>` requires a `'static` data type; tests
and the app keep shared state with `Arc<Mutex<...>>` inside their `SkillHost` implementation.

### Host trait and policy

```rust
pub trait SkillHost {
    fn notify(&mut self, message: &str) -> Result<(), HostError>;
    fn open_app(&mut self, app: &str) -> Result<(), HostError>;
    fn activate_control(&mut self, target: &ControlTarget) -> Result<(), HostError>;
    fn type_text(&mut self, target: &ControlTarget, field_id: &str) -> Result<(), HostError>;
    fn run_workflow(&mut self, name: &str) -> Result<(), HostError>;
    fn read_file(&mut self, path: &str) -> Result<ReadFileResult, HostError>;
    fn write_file(&mut self, path: &str, contents: &str) -> Result<(), HostError>;
}
```

`ControlTarget { app, frame, role, name }`, `ReadFileResult { path, contents }` and
`HostError { code: String, fatal: bool }` are simple owned types. A non-fatal `HostError` is
returned to the guest as the WIT `capability-error`; a fatal error stops the run immediately and
its `code` (for example `blocked_target`, `approval_declined`, `approval_timeout`) is returned as
the runtime error.

`CapabilityPolicy` is deny-by-default: `CapabilityPolicy::deny_all()`, `allow_all()`, `allow`,
`ask`, `deny`, `decision`, `allows`; `PermissionDecision` is `Allow`, `Ask`, `Deny`. `Ask` is
linked and the host performs the per-call approval. Any permission declared in the signed manifest
whose policy is `Deny` refuses the run before decoding or linking (`permission_denied`). The
permission vocabulary is `apps.open`, `notify`, `accessibility.activate`, `accessibility.type`,
`workflows.run`, `files.read`, `files.write` (`skill_runtime::policy::permission`).

Import and call enforcement:

- A component import outside the five capability interfaces and the type-only `types` interface
  (any `wasi:*`, socket, filesystem, clock, extra or unknown interface) is refused with
  `runtime_import_refused` before linking.
- A capability interface whose permissions are all absent from the signed manifest is refused with
  `runtime_import_refused`. An interface with at least one declared and allowed permission (for
  example `files` with only `files.read`) is linked because WIT interfaces are imported whole, but
  every host function checks its own permission at call time: a call to an undeclared or denied
  permission (for example `write-file` with only `files.read`) traps and returns
  `permission_denied`. This is required so the design's `files.read`-only manifest can import the
  `files` interface.
- `notify` accepts at most 500 Unicode scalar values and at most 8 calls per run; all host calls
  share a cap of 64 per run. Messages are sanitized to plain text (ANSI/control stripped) before
  the host sees them.
- `read_file` results must be at most 20,000 UTF-8 bytes per call and 128 KiB cumulative per run;
  `write_file` contents must be at most 64 KiB. All of these host-call bound violations return
  `call_limit` and stop the run.
- Guest output is bounded by the manifest's `output_bytes`; exceeding it is `output_too_large`.
  The returned JSON is parsed strictly (duplicate keys and unknown keys rejected, `ok` shape
  checked, `ok:false` requires a stable lowercase code); malformed JSON or shape is `skill_invalid`.
  All message and data strings are stripped of ANSI escape sequences and control characters.
- `input_json` is passed unchanged to the exported `run(&str) -> String`; it is bounded to 128 KiB
  (`input_too_large`). Action-input validation belongs to the app that builds the JSON.
- Errors: `runtime_import_refused`, `permission_denied`, `skill_timeout`, `fuel_exhausted`,
  `memory_limit`, `skill_crashed`, `skill_invalid`, `output_too_large`, `call_limit`,
  `stopped_by_person`, `input_too_large`, `runtime_unavailable`; fatal host codes pass through.
  `RuntimeError::code()` returns the stable code and `Display` prints only that code.

## Fixtures

Committed components live in `tests/fixtures/*.wasm`; sources and the optional regeneration script
are in `tests/fixtures/guests/`. Tests embed them with `include_bytes!` and need no build tooling,
no network and no filesystem access.

| Fixture | Behaviour / guard |
| --- | --- |
| `normal.wasm` | exports `run`, calls `notify("hello from skill")`, returns bilingual JSON result |
| `all_hosts.wasm` | calls all seven host methods once with simple values |
| `files_io.wasm` | `read-file` then `write-file` |
| `read_many.wasm` | 8 reads (cumulative 128 KiB guard) |
| `write_big.wasm` | sends 65,537 bytes to `write-file` (64 KiB guard) |
| `notify_many.wasm` | 9 notifies (8-per-run guard) |
| `notify_long.wasm` | one 501-character notify (500-character guard) |
| `call_many.wasm` | 65 `open-app` calls (64 host-call guard) |
| `loop_guest.wasm` | infinite loop (fuel and epoch timeout) |
| `memory_bomb.wasm` | `memory.grow` 1024 pages over a 16 MiB manifest limit |
| `stack_trap.wasm` | unchecked recursion (stack overflow trap) |
| `output_large.wasm` | returns ~2 KiB of JSON against a 1,024-byte output limit |
| `control_result.wasm` | JSON with ANSI CSI and BEL control characters in message/data |
| `invalid_result.wasm` | malformed result JSON (`ok` is a string) |
| `forbidden_extra.wasm` | imports `evil:extra/ping@1.0.0` |
| `forbidden_wasi.wasm` | std wasm32-wasip2 guest importing WASI Preview 2 interfaces |
| `missing_run.wasm` | valid empty component with no `run` export (`missing_run.wat`) |

The no_std guests use `wit-bindgen = "=0.57.1"`, a bump allocator and a manual `cabi_realloc`
export; `forbidden_wasi.wasm` uses the normal std `wasm32-wasip2` target and is about 41 KiB.
Regenerate with:

```sh
rustup target add wasm32-wasip2
crates/skill-runtime/tests/fixtures/guests/build-fixtures.sh
wasm-tools parse \
    crates/skill-runtime/tests/fixtures/missing_run.wat \
    -o crates/skill-runtime/tests/fixtures/missing_run.wasm
```

`tests/runtime.rs` covers every fixture and asserts exact stable codes plus absence of host calls
on refusal/fatal/bound paths. Those exact-code assertions are the negative controls: removing the
fuel/epoch supervisor, memory limiter, output cap, Stop check or permission/import checks makes the
normal path return `Ok`, a different code or hang instead of the asserted code. The temp-cwd test
runs the runtime after changing into an empty directory and asserts no file appears.

## Follow-ups for phase 4 (app integration)

- Map a verified `ExecutableManifest` and decrypted component bytes into `RunRequest`; the
  runtime re-verifies component size/SHA-256 but still relies on the app for entitlement,
  signature, decryption, yank/revoke and container checks.
- Keep approval waits out of synchronous `SkillHost` methods (or add an async host bridge later);
  current host calls are synchronous and each call should be quick. The design's approval wait and
  timeout belong to the app before it answers a call or returns `approval_declined` /
  `approval_timeout` as a fatal `HostError`. Stop is already checked at each host-call entry and by
  the epoch ticker, but a host call that blocks cannot be interrupted mid-call in phase 3.
- Wire `RunOutcome.audit` into the life journal and map every `RuntimeError::code()` to the
  bilingual UI strings in the design table.
- Correct the design's runtime facts: wasmtime is pinned to 51.0.1 for Rust 1.97 (52.0.1 needs
  1.98), and no WASI surface is linked at all rather than an optional minimal WASI Preview 2
  subset.
