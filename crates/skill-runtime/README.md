# skill-runtime (phase 2: WIT world only)

This folder currently holds only the published WIT world for executable marketplace skills,
`wit/skill.wit`, matching `buddy:skill/run@1.0.0` in
`docs/golden-retriever/design/2026-12-25-executable-skill-sandbox.md`. No Rust crate, runtime,
`wasmtime` dependency or host implementation exists yet; phase 3 adds the crate with pinned
`wasmtime = "=52.0.1"`, trimmed features and hostile fixtures. It is not a workspace member.

## World shape

- `world run` in package `buddy:skill@1.0.0` exports `run: func(input: string) -> string`.
  The request is the JSON object `{"action": "<action-id>", "inputs": {"<input-id>": "<value>"}}`
  and the result is JSON with `ok`, an optional bilingual `message` and bounded `data`, or
  `ok: false` with a stable `code`.
- Capability imports are separate interfaces so the host linker can bind only the permissions
  declared in the signed manifest and not locally Denied:
  `notify` (`notify`), `apps` (`open-app`), `accessibility` (`activate-control`,
  `type-text`), `workflows` (`run-workflow`) and `files` (`read-file`, `write-file`).
- No network, socket, WASI filesystem/socket, environment, process, shell, money, credential,
  sense or arbitrary UI interface is declared. A component importing anything outside this
  world and the minimal WASI Preview 2 subset is refused with `runtime_import_refused` in phase 3.
- `type-text` takes a Run-form field id and the control target; the host inserts the person's
  exact value and never accepts guest text. `activate-control` and `type-text` run the target
  classifier and password-role refusal on every call.
