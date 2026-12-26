# Panel WebDriver smoke tests

P6 task 3: the real app is launched through `tauri-driver` against a scratch data folder and
driven over WebDriver. Plain Node, standard library only; nothing to install for the tests
themselves.

| File | What it is |
| --- | --- |
| `support.mjs` | Starts the simulator (`gateway-sim --config <file>`), a local runtime stub speaking the runtime's NDJSON chat stream, and the app via `tauri-driver`; signs the sim's test account in. |
| `panel.test.mjs` | The four smoke tests: every panel page in English with no language switch; the reasons on disabled Buy buttons; a local chat started and stopped; the allowance and activity views of a paid pass. |

## What the tests prove, and what they do not

They prove the panel pages render in English and stay left to right, the account
page words its disabled Buy reasons, a local chat streams and a Stop keeps the partial answer
and closes the stream, and a paid pass's allowance and activity show. They run the app shell
and the webview for real; the simulator and the local runtime are test stand-ins, so nothing
here proves a live service, the tray, the overlay or the installer.

## Prerequisites

From the repository root:

```sh
cargo build -p golden-retriever --features tauri/custom-protocol --locked
cargo build -p gateway-sim --locked
```

Then `tauri-driver` and the platform's own WebDriver (`https://v2.tauri.app/develop/tests/webdriver/manual-setup/`,
read 2026-12-25):

- **Windows:** `cargo install tauri-driver --locked --version 2.2.0` and a matching
  `msedgedriver.exe`. The version must match the installed Edge/WebView2 runtime: read it from
  `C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe` (or
  `https://msedgedriver.microsoft.com/LATEST_STABLE`) and download
  `https://msedgedriver.microsoft.com/<version>/edgedriver_win64.zip`. Put `msedgedriver.exe`
  on `PATH`, or set `TAURI_NATIVE_DRIVER` to its path. Verified on 2026-12-25 with Edge and
  WebView2 159.0.4402.78 and tauri-driver 2.2.0.
- **Linux:** the `webkit2gtk-driver` package (provides `WebKitWebDriver`) and `xvfb`; run the
  tests under `xvfb-run -a`.

## Run

```sh
node --test e2e/panel.test.mjs          # Windows, or under xvfb-run -a on Linux
```

Run the whole file: the tests share the default tauri-driver port `4444` and run one after
another. Set `E2E_SCREENSHOTS` to a folder to keep a PNG of each page and state:

```sh
E2E_SCREENSHOTS=../.local/p6/screens node --test e2e/panel.test.mjs
```

Overrides: `GOLDEN_RETRIEVER_APP` and `GATEWAY_SIM` name the built binaries; `TAURI_DRIVER`
names the driver binary; `TAURI_NATIVE_DRIVER` passes `--native-driver` to tauri-driver.

CI runs the same command on `windows-latest` and `ubuntu-24.04` (`.github/workflows/ci.yml`).
