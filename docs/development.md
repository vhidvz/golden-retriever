# Development

This guide covers how to build, run and test Golden Retriever. Requirements, decisions and the
gateway contracts are in the superrepo, under `docs/golden-retriever/`.

## Prerequisites

| | Windows 10/11 | Linux |
| --- | --- | --- |
| C/C++ toolchain | Visual Studio Build Tools with **Desktop development with C++** (MSVC and a Windows SDK) | `build-essential` |
| Webview | WebView2: preinstalled on Windows 11 and current Windows 10. The installer fetches it where missing | `libwebkit2gtk-4.1-dev` |
| Other system libraries | none (the VS C++ toolchain builds the bundled MJPEG decoder) | `libxdo-dev libssl-dev libayatana-appindicator3-dev librsvg2-dev file libgtk-layer-shell-dev libasound2-dev libpipewire-0.3-dev libgbm-dev libdrm-dev libegl-dev libdbus-1-dev libxcb1-dev libxcb-randr0-dev libclang-dev` |
| Rust | 1.97 or newer via rustup, with the default `x86_64-pc-windows-msvc` host | 1.97 or newer via rustup |
| Node | 22.22.3 or newer (Nuxt 4.7.1's engine floor; `app/package.json` states it) | same |
| pnpm | `corepack enable` installs the version `app/package.json` names (11.21.0) | same |

Linux and Windows are both supported platforms, equally and with no priority between them.
The Linux package names are for Debian and Ubuntu, and match the Tauri prerequisites guide;
other distributions name them differently.

On Windows, use the MSVC Rust toolchain, not the GNU one. SQLite is compiled in, so you don't
need a system copy. HTTPS uses the system's TLS: SChannel on Windows, OpenSSL on Linux. This
avoids extra native build tools.

## Run

```sh
cd app
pnpm install
pnpm tauri dev
```

`tauri dev` starts the Nuxt dev server on port 3000 and the app against it. The port is pinned
(`pnpm dev` runs `nuxt dev --port 3000 --strictPort`), so if 3000 is taken the server exits
instead of moving to another port and `tauri dev` never loads the wrong server. The panel window
opens at `index.html`; the overlay window loads the URL `overlay`, which Tauri serves from the
generated `overlay/index.html` (the Nuxt dev server serves the same route). The tray icon gives
the way back after the panel is closed. Closing the panel does not quit: use **Quit** in the
tray.

`app/pnpm-workspace.yaml` turns on esbuild's install script (`allowBuilds`), which pnpm 11
otherwise refuses under a strict install. CI installs with `--frozen-lockfile` and needs it.

The Tauri CLI enables the `custom-protocol` feature, which embeds `app/dist` in the binary. A
plain `cargo build` does not: it produces a development build that loads `devUrl` (port 3000).
To run the bundled build directly, pass the feature from the repository root:

```sh
cargo build -p golden-retriever --features tauri/custom-protocol
```

### The front end

The interface is Nuxt 4.7.1 with Vue 3.5 and Tailwind CSS 4.3, generated statically: no Node
server runs inside the app. The source is `app/app/` (`pages/`, `layouts/`, `components/`,
`composables/`, `lib/`), and `app/src-tauri/` stays outside it.

| Command (from `app/`) | Does |
| --- | --- |
| `pnpm dev` | Nuxt dev server on port 3000, pinned with `--strictPort` |
| `pnpm generate` | Writes the static app to `app/dist/` (git-ignored) — the files Tauri embeds |
| `pnpm typecheck` | Nuxt's `vue-tsc` type check |
| `pnpm test` | Vitest: English dictionary strings, number formatting, the frame math and the page tests |
| `pnpm tauri dev` / `pnpm tauri build` | Runs or bundles the app; `build` runs `pnpm generate` first |

`pnpm generate` writes one Nuxt app as two documents: `index.html` for the panel and
`overlay/index.html` for the overlay. The panel keeps hash routing for its internal pages
(`app/app/router.options.ts`); the overlay loads its own document through the Tauri window URL
`overlay`, so the overlay route is the page's pathname on a fresh load. Tauri's asset resolver
serves `overlay/index.html` for that URL (`overlay` → `overlay.html` → `overlay/index.html`).
The window URLs are in `app/src-tauri/tauri.conf.json`.

Why not one document with `index.html#/overlay`? Nuxt 4.7.1 builds the initial route from
`window.location.pathname + search + hash`, so the hash-only URL on the entry document renders
the panel's Home route instead of the overlay. The amendment is recorded in the superrepo's
design and status documents. A panel reload at a deep hash still opens Home.

### Environment overrides

All of these are optional.

| Variable | Effect |
| --- | --- |
| `BUDDY_DATA_DIR` | Where his database, backups, purchase record and log live. Use a scratch folder to run a second, separate dog. |
| `BUDDY_CONFIG_DIR` | Where `gateways.json` is looked for. |
| `BUDDY_GATEWAYS_FILE` | The connection settings file itself. |
| `BUDDY_LOCAL_RUNTIME_URL` | The local model runtime (default `http://127.0.0.1:11434`). |
| `BUDDY_HOUR` | Pins his local hour (0–24), for testing behaviour at night or by day. |
| `BUDDY_ACCOUNT_ID`, `BUDDY_ACCOUNT_TOKEN` | A development account session. This is the only kind until sign-in exists (requirements OQ-1). The token is held in memory and never written anywhere. |

Without overrides, the data folder is `%APPDATA%\io.github.vhidvz.golden-retriever` on
Windows and `~/.local/share/io.github.vhidvz.golden-retriever` on Linux. The settings folder
is the matching config folder. The log is `logs/golden-retriever.log` in the data folder. A
release build on Windows has no console, so the log is the place to look.

### Connection settings

The app ships with no gateway addresses. Until `gateways.json` exists, both gateways show as
**not set up**, and only local models are offered. That is the correct state today, because
no gateway service exists yet.

The file's shape is below. Each section is optional, and unknown keys are refused:

```json
{
  "model_gateway": {
    "base_url": "<https URL of the model gateway, ending in its API root>",
    "contract": "v1",
    "app_url": "<optional: the app's public page, sent as attribution>"
  },
  "payment_gateway": {
    "base_url": "<https URL of the payment gateway>",
    "api_version": "<YYYY-MM-DD.name the gateway was tested with>",
    "success_url": "<page shown after payment>",
    "cancel_url": "<page shown after cancelling>",
    "currency": "usd",
    "top_up_min_cents": 500,
    "top_up_max_cents": 50000
  }
}
```

Prices do not live in this file. The app reads them from the payment gateway by lookup key
(`cloud_pass_1m`, `cloud_pass_3m`, `cloud_pass_9m`, `credit_top_up`) and offers a plan only
when the returned amount equals the owner's table in the configured currency. A file that
still has `plan_prices` or `top_up_product` is invalid, with the reason
`prices_moved_to_gateway`.

Addresses must use `https`, or `http` to this computer only. Documentation hosts such as
`example.com`, `*.test` and `*.invalid` are refused, so a sample file cannot pass for a real
connection. A well-formed file makes a gateway **set up**, not connected. Reachability is
checked and shown separately. Credentials never go in this file. The superrepo's
`contracts/` documents define what each field means.

### Update settings

Updates are manual (FR-UPD-1): the app never polls in the background and never installs
silently. A feed is optional; without `updates.json` in the config folder Settings says no feed
is set up. The file names the manifest and its detached minisign signature and the owner's
public key:

```json
{
  "manifest_url": "https://downloads.buddy.app/updates/latest.json",
  "signature_url": "https://downloads.buddy.app/updates/latest.json.minisig",
  "public_key": "<base64 minisign public key>"
}
```

URLs follow the connection rules: HTTPS, or loopback HTTP for a local fixture; placeholder hosts
are refused. The manifest is signed over its exact bytes. It names one asset per platform
(`linux-x86_64`, `windows-x86_64`) with its URL, SHA-256, size and safe file name; a download is
written beside its final name, checked against the signed size and checksum, and only then kept
for the person to open. No feed, URL, key or installer is built into the repository.

## Test

```sh
cargo test --workspace                        # every Rust crate, including the app shell
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
(cd app && pnpm typecheck && pnpm test)       # front end: typecheck and tests
(cd app && pnpm generate)                     # app/dist: index.html + overlay/index.html
```

`CHANGELOG.md` follows [Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/): one
line per change under the six sections, each entry ending `. @vhidvz` and at most 132 characters,
with the version link references at the foot. The gate is shared in the superrepo
(`.scripts/gates/check-changelog.mjs`) and covers every Buddy and the server: from the superrepo
root run `node .scripts/gates/check-changelog.mjs --repo golden-retriever` (or `--all`). The
rule is in the superrepo's `.claude/rules/git-workflow.md` → *CHANGELOG*.

The brand check is shared the same way: `node .scripts/gates/check-ui-brands.mjs --mount
golden-retriever` from the superrepo root. A standalone clone of this repository does not carry
the superrepo gates.

CI runs the checks above on Windows and Linux for every push and pull request
(`.github/workflows/ci.yml`); the shared gates run from the superrepo before `task-finish`.

The panel's WebDriver smoke tests (P6) live in `e2e/` and run the real app through
`tauri-driver` against the simulator and a local runtime stub:

```sh
cargo build -p golden-retriever --features tauri/custom-protocol --locked
cargo build -p gateway-sim --locked
node --test e2e/panel.test.mjs          # xvfb-run -a on Linux
```

`e2e/README.md` lists the driver prerequisites for each platform.

The gateway clients are tested against `crates/http-stub`, a scripted local HTTP server. The
tests cover streaming cut at every byte, mid-stream errors, timeouts, retries with the same
idempotency key, and refused placeholder addresses. No test calls a real external service.

One opt-in test talks to the real local runtime on this computer:

```sh
cargo test -p buddy-ai --test live_local -- --ignored --nocapture
```

It needs a running local runtime with at least one local model. It skips cloud models that
the runtime lists, and `BUDDY_LIVE_MODEL` picks a specific one.

## Build installers

```sh
cd app
pnpm tauri build
```

The output is in `target/release/bundle/`.

- **On Windows:** an NSIS installer (`.exe`, per-user, no administrator needed) and an MSI.
  Tauri downloads the NSIS and WiX tools on first use.
- **On Linux:** `.deb` and AppImage. `pnpm tauri build --bundles deb,appimage` builds both
  (it also downloads the `linuxdeploy` tools under `target/release/bundle/appimage/tools/` on
  the first AppImage build). The current 0.1.0 outputs are
  `target/release/bundle/deb/Golden Retriever_0.1.0_amd64.deb` (about 71 MiB: `/usr/bin`
  binary, `/usr/lib/Golden Retriever/dog/` set, icon and desktop entry) and
  `target/release/bundle/appimage/Golden Retriever_0.1.0_amd64.AppImage` (about 171 MiB; a
  user-local executable, run `chmod +x` then execute; `--appimage-extract-and-run` works
  without FUSE). Both are git-ignored build output and were smoke-run from scratch data
  folders; package-manager installation and clean-system runs are not yet verified.

Build Windows installers on Windows. Cross-building them from Linux is possible for NSIS
only, and the Tauri documentation calls it a last resort.

The installers are not code-signed yet, so Windows SmartScreen warns on first run. Signing
is on the roadmap.
