# skill-tool

Publisher tool for executable marketplace skills. It validates a version-2 manifest and
component through `gateway-marketplace` (no duplicate schema), emits the public manifest and
writes a deterministic `GRSK2\0` container. It holds no signing key, reads no credential and
never prints artifact key material.

## Commands

```sh
skill-tool check --manifest manifest.json --component component.wasm
skill-tool pack --manifest manifest.json --component component.wasm --out package.grsk2 \
    [--public-manifest manifest.public.json] [--force]
```

- `check` parses the strict manifest (exact keys, `manifest_version: 2`, runtime, permissions,
  limits, actions/inputs) and validates the raw component size and SHA-256 against it. It also
  builds and re-parses the `GRSK2` container to prove the exact framing, header equality and
  trailing-byte check, then prints a JSON summary of permissions, limits, component hash/size and
  container header size. Binary import/export inspection is **unavailable** in this phase
  (`"imports": null, "exports": null, "import_export_inspection": "unavailable"`): there is no
  WASM parser in the dependency graph yet and the tool does not guess; phase 3 adds the runtime
  side check.
- `pack` validates the same way, writes the deterministic container and, with
  `--public-manifest`, writes the public manifest JSON. It refuses an existing output (package or
  public manifest) unless `--force` is given, and writes nothing when validation fails. The
  summary prints only paths, sizes and SHA-256 hashes.
- The public manifest file is compact UTF-8 JSON with every object's keys sorted
  (`serde_json`'s map order) and no whitespace, identical to the `GRSK2` container header. It
  carries the full v2 manifest including `component.format`, `component.world`,
  `component.sha256` and `component.size`.
- Errors are one JSON line on stderr: `{"ok":false,"code":"...","message":"..."}` with a stable
  manifest/container code (`artifact_invalid`, `manifest_version_unsupported`,
  `runtime_unavailable`, `permission_unknown`, `permission_not_declared`,
  `artifact_skill_mismatch`, `skill_invalid`, `io_error`, `output_exists`, `usage`).
