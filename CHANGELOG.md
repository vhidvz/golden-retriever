# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Life simulation (`buddy-core`): the previous behaviour, file paths from the host. @vhidvz
- Tauri 2 app: panel, click-through overlay and tray; English and Persian, RTL and Persian digits. @vhidvz
- Local models: free, no account, payment or credit; the runtime's cloud models stay off the route. @vhidvz
- Model gateway client: model list, streamed answers with usage and cost, error codes, pass and credit. @vhidvz
- Tool calling on both routes: read-only `buddy_state`; capped, validated, failures returned to the model. @vhidvz
- A usage record per request round and the Recent use list; no text; stopped and cut rounds reconciled. @vhidvz
- Payment gateway client: hosted checkout, one idempotency key per attempt, forward-only payment state. @vhidvz
- Account model: cents and micro-dollars; the $5/$10/$20 passes; top-ups in Latin, Persian and Arabic-Indic digits. @vhidvz
- The activity list: pass purchases, top-ups, usage, refunds and disputes, cursor-paged, unknown on failure. @vhidvz
- Connection settings from `gateways.json`; no built-in addresses; placeholder hosts refused. @vhidvz
- Signing in through the system browser: PKCE, the session kept in the OS credential store, sign-out. @vhidvz
- Repository checks: CI on Windows and Linux; a vendor-name guard; an opt-in live local-runtime test. @vhidvz
- The panel gains Talk, Train and Journal: conversation, learning, memories and a JSON export. @vhidvz
- Nine built-in skills with Allow/Ask/Deny policies, approved folders and an undo for a move or a note. @vhidvz
- Approved commands are kept word for word and can be revoked; a sensitive skill always asks first. @vhidvz
- Owner-written helpers run as separate arguments, dry-run first, and every run asks. @vhidvz
- A Notices page with need, offer and proposal cards, an unread count and quiet mode. @vhidvz
- A spoken request in Talk runs a look, asks before a change, or waits as a card on Notices. @vhidvz
- The MCP client crate connects to a local server over stdio and lists and calls its tools. @vhidvz
- `mcp.json` is validated: unknown transports, documentation hosts, plain HTTP and URL credentials are refused. @vhidvz
- Settings tell the other applications' server file as set up or invalid, never connected. @vhidvz
- A Connected apps page shows each server's tools; one you allow joins the model in chat and Talk. @vhidvz
- A connected app's calls are logged by server, tool, time and outcome; disconnecting stops a call at once. @vhidvz
- A remote server in the server file reads not available in this version, never as a passing outage. @vhidvz
- A server can be added from the page, saved off until you connect it, and removed with a second press. @vhidvz
- A server's own error output goes to the log with its name, so a failure can be read afterward. @vhidvz
- The server file is limited to 20 servers and 200 tools each; a bigger list is refused, never cut. @vhidvz
- A Senses page: screen and camera looks, microphone level, model choices and privacy controls. @vhidvz
- Desktop control: a vision-guided agent plans from the screen and acts as mouse and keyboard. @vhidvz
- Desktop safety: sensitive windows blocked, risky plans re-confirmed, Stop and privacy cancel. @vhidvz
- Voice: local VAD and transcription through the selected audio model; nothing is stored. @vhidvz
- Camera frames join a desktop task only when camera vision is enabled. @vhidvz
- A tray Stop item and Escape twice on the Senses page cancel a running desktop task. @vhidvz
- He notices the apps you switch between and offers to open the one that usually comes next. @vhidvz
- An offer card has Yes, Always, Not now and Don't ask again, and can open the suggested app. @vhidvz
- The Senses page notes that the desktop focus sense is unavailable on Wayland-native sessions. @vhidvz

### Changed

- The desktop interface is Nuxt 4 + Tailwind, statically generated; React and Vite are gone. @vhidvz
- Plan prices come from the payment gateway by lookup key; a plan is offered only at the owner's price. @vhidvz
- An old settings file with `plan_prices` or `top_up_product` is invalid, with the reason in both languages. @vhidvz
- The cloud pass shows the allowance share used and the reset date; a refusal says why, and a credit one its minimum. @vhidvz
- A plan that is not on sale reads "not offered", and a model the gateway no longer offers says so. @vhidvz
- A negative credit balance reads with its minus and a top-up hint; only metered models are blocked. @vhidvz
- A failed delayed payment is recognised, and pressing Buy again resumes the open checkout. @vhidvz
- Dog sounds rise slightly in pitch with intensity; puppy recordings stay as recorded. @vhidvz
- The desktop dog is off by default; the panel and his life keep working, and the setting brings him back. @vhidvz
- Model messages can carry inline images; local transcription posts WAV to the local runtime. @vhidvz

### Removed

- The React 19 front end and the Vite front-end project. @vhidvz

### Fixed

- The overlay window loads its own generated document, so the canvas opens on first load. @vhidvz
- Scratching and tail-chasing repeat, and stretches, shakes, rolls and turns span the activity. @vhidvz
- A release without baked pictures draws the vector dog; the development fixture is not drawn. @vhidvz
- Stale look events no longer replay after the overlay wakes from hidden or ducked. @vhidvz
- The Talk strip shows a built-in cue by its friendly name, never its internal token. @vhidvz
- Praise and corrections train the cue just taught, and say when there is nothing to train. @vhidvz
- A long command or helper output no longer waits for the timeout; it is read and cut to 4,000 characters. @vhidvz
- Notes are written atomically and survive a locked or unreadable notes file instead of being replaced. @vhidvz
- A look no longer erases the last change's undo; the Skills page offers the last change to take back. @vhidvz

### Security

- An export never carries the permissions, an approved command or a notice card. @vhidvz
- Setting a skill to Deny stops an open confirmation and a waiting card at once. @vhidvz
- A helper edited after its preview is refused; the approval is bound to the exact argv shown. @vhidvz
- Senses and the desktop agent journal only action kinds, counts and outcomes, never text or frames. @vhidvz

[unreleased]: https://github.com/vhidvz/golden-retriever/commits/main
