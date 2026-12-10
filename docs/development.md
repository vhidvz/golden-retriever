# Development

This guide covers how to build, run and test Golden Retriever. Requirements, decisions and the
gateway contracts are in the superrepo, under `docs/golden-retriever/`.

## Prerequisites

| | Windows 10/11 (required platform) | Linux |
| --- | --- | --- |
| C/C++ toolchain | Visual Studio Build Tools with **Desktop development with C++** (MSVC and a Windows SDK) | `build-essential` |
| Webview | WebView2: preinstalled on Windows 11 and current Windows 10. The installer fetches it where missing | `libwebkit2gtk-4.1-dev` |
| Other system libraries | none | `libxdo-dev libssl-dev libayatana-appindicator3-dev librsvg2-dev file` |
| Rust | 1.94 or newer via rustup, with the default `x86_64-pc-windows-msvc` host | 1.94 or newer via rustup |
| Node | 22.12 or newer | same |
| pnpm | `corepack enable` installs the version `app/package.json` names | same |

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

`tauri dev` starts the Vite dev server on port 1420 and the app against it. The panel window
opens, he appears along the bottom of the primary screen, and the tray icon gives the way back
after the panel is closed. Closing the panel does not quit: use **Quit** in the tray.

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
    "plan_prices": { "cloud_pass_1m": "<price id>", "cloud_pass_3m": "<price id>", "cloud_pass_9m": "<price id>" },
    "top_up_product": "<product id for credit top-ups>",
    "top_up_min_cents": 500,
    "top_up_max_cents": 50000
  }
}
```

Addresses must use `https`, or `http` to this computer only. Documentation hosts such as
`example.com`, `*.test` and `*.invalid` are refused, so a sample file cannot pass for a real
connection. A well-formed file makes a gateway **set up**, not connected. Reachability is
checked and shown separately. Credentials never go in this file. The superrepo's
`contracts/` documents define what each field means.

## Test

```sh
cargo test --workspace                        # every Rust crate, including the app shell
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
cd app && pnpm typecheck && pnpm test         # front end
node scripts/check-ui-brands.mjs              # no vendor names in the interface
```

CI runs all of these on Windows and Linux for every push and pull request
(`.github/workflows/ci.yml`).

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
- **On Linux:** `.deb` and AppImage.

Build Windows installers on Windows. Cross-building them from Linux is possible for NSIS
only, and the Tauri documentation calls it a last resort.

The installers are not code-signed yet, so Windows SmartScreen warns on first run. Signing
is on the roadmap.
