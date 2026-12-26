# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Senses can install the GNOME or KDE focus helper on Wayland; it sends only the app name and pid. @vhidvz
- Senses shows content-free learned desktop patterns, standing answers and safe auto-run eligibility. @vhidvz
- The Skills page shows the marketplace catalog with free/paid and official/unofficial badges and details. @vhidvz
- Paid marketplace skills buy through server checkout and show their entitlement, refund and update state. @vhidvz
- The Skills page fetches an entitled encrypted skill into a verified encrypted cache without exposing plaintext. @vhidvz
- The Skills page publishes private skills for review and shows the server's creator earnings and payouts. @vhidvz
- A published skill owner can submit an edited private skill as a new version request from Skills. @vhidvz
- Run marketplace skills locally as declarative actions after entitlement, permission checks and approval. @vhidvz
- Executable marketplace skills can be planned and run with typed inputs, approval, Stop and bilingual outcomes. @vhidvz
- His body now answers the same events as the panel: cue looks, task looks and a small ear-drop after a failure. @vhidvz
- Every card says why in one tap with Don't offer this here; a desktop task can be rewound where possible. @vhidvz
- Set a weekly or monthly pocket-money ceiling for paid models; he warns with the cost and offers the free local model. @vhidvz
- He feeds and waters himself, visits the park, and writes a daily line in his own words. @vhidvz
- He can watch repeated app switches and typed fields, offer a workflow draft, and dry-run it. @vhidvz
- The welcome-back card now sums up what waited while you were away, by kind and count. @vhidvz
- Pet him twice, or choose Talk to him, to speak one sentence; his cues and a local model answer. @vhidvz
- About you now reflects on the day with a local model and keeps editable, forgettable notes. @vhidvz
- About you: see and forget what he has learned about you — memories, routines and taught words. @vhidvz
- Remote MCP servers connect over Streamable HTTP; Connect signs you in through your browser. @vhidvz
- Accessibility and typing context: a focused control, a memory-only note, and Linux and Windows readers. @vhidvz
- Workflows can activate a control or type into a field, and confirm each action on replay. @vhidvz
- Home is a portrait of him: his name large, needs in plain words, three sidebar groups and his face as the mark. @vhidvz
- The last undo is kept across restarts, so a move or note can be taken back after reopening the app. @vhidvz
- Talk lets a local model propose one of your helpers, shows its exact command, and runs it only on your Run. @vhidvz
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
- The Connected apps page offers Ask tools; an Ask or destructive call shows its arguments for Allow once or Deny. @vhidvz
- A waiting MCP call appears as an approval card on every panel page, in English and Persian. @vhidvz
- The tray gains quick care (pet, praise, feed, water, play, sleep/wake), privacy, Settings and quit. @vhidvz
- The system sense reads idle time, screen lock and load; the Senses page shows the current reading. @vhidvz
- Automatic screen glances with the local vision model keep a short summary for five minutes at most. @vhidvz
- The Skills page gains Private skills: create, edit, list and delete your own local skills. @vhidvz
- A Workflows page records app routines, builds typed app/manual routines and lists them with runs. @vhidvz
- Routine replay confirms each app reaches the front, waits for manual steps and can be stopped. @vhidvz
- The desktop dog uses a free CC0 rigged Golden Retriever body with a soft contact shadow. @vhidvz
- He ducks aside for a full-screen app and returns when it closes. @vhidvz
- Settings shows the dog body credit and turns the desktop dog off and on at once. @vhidvz
- He can be petted, dragged and right-clicked on the desktop; the rest of the strip stays click-through. @vhidvz
- The Workflows page edits routines and shows their start/end apps and recent replay history. @vhidvz
- Routine replay checks the intended final app, and the replay skill asks before starting it. @vhidvz
- The camera sense shows movement-only presence without storing, sending or showing frames. @vhidvz
- Talk's local interpreter maps new wording to a trick or a skill under your permissions. @vhidvz
- Linux packages: an amd64 .deb and a user-local AppImage include the dog set. @vhidvz
- A warmer, modern panel design: token-driven cards, forms, lists, chat bubbles, meters and an icon sidebar. @vhidvz
- The desktop dog can be petted and dragged on Wayland, with the rest of the strip staying click-through. @vhidvz

### Changed

- He grows up: a small puppy, a lanky youngster and the grown dog each have their own shape. @vhidvz
- He moves with weight: planted paws, a real walk, soft flesh, limp legs asleep, eyes that close and a mouth that opens. @vhidvz
- The card that asks before a connected app acts now says in plain words what will be sent, and refusing looks different. @vhidvz
- Every field keeps a label after you start typing, and fields, switches and buttons no longer touch. @vhidvz
- The desktop interface is Nuxt 4 + Tailwind, statically generated; React and Vite are gone. @vhidvz
- Plan prices come from the payment gateway by lookup key; a plan is offered only at the owner's price. @vhidvz
- An old settings file with `plan_prices` or `top_up_product` is invalid, with the reason in both languages. @vhidvz
- The cloud pass shows the allowance share used and the reset date; a refusal says why, and a credit one its minimum. @vhidvz
- A plan that is not on sale reads "not offered", and a model the gateway no longer offers says so. @vhidvz
- A negative credit balance reads with its minus and a top-up hint; only metered models are blocked. @vhidvz
- A failed delayed payment is recognised, and pressing Buy again resumes the open checkout. @vhidvz
- Dog sounds rise slightly in pitch with intensity; puppy recordings stay as recorded. @vhidvz
- The desktop dog is shown by default; Settings hides the overlay without stopping his life. @vhidvz
- Replaying a routine records a bounded history and fails if it does not end in the intended app. @vhidvz
- Walking and running now bend the lower joints and sway the body; posture transitions are staged. @vhidvz
- Scratching folds the hind leg to reach the shoulder; sitting, lying and standing keep ground contact. @vhidvz
- The Senses page loads without waiting on slow camera probes and fetches model capabilities at once. @vhidvz
- Model messages can carry inline images; local transcription posts WAV to the local runtime. @vhidvz
- The panel, tray and sign-in pages now speak only English; Persian input and memories still work. @vhidvz

### Removed

- The React 19 front end and the Vite front-end project. @vhidvz

### Fixed

- On Windows the desktop dog draws the baked pictures instead of the drawn fallback body. @vhidvz
- Apps whose own name is Persian are found by that word, not only by its English alias. @vhidvz
- A helper's folder inside a linked or Windows-prefixed path is no longer refused as outside. @vhidvz
- Moving the mouse during a desktop task stops him instead of letting him keep acting. @vhidvz
- Settings lets you choose which screen the desktop dog lives on; a missing choice falls back to the main screen. @vhidvz
- On Wayland, compositors that support layer-shell now place him along the bottom of the chosen screen. @vhidvz
- Settings checks for updates only when pressed, verifies the signed manifest and checksum, and opens the installer. @vhidvz
- Models sets up a pinned local runtime, accepts licences, downloads models and removes them only on confirmation. @vhidvz
- On Wayland, the focused-app sense falls back to the accessibility tree while that sense is on. @vhidvz
- Apps connected through a local MCP server now start on Windows. @vhidvz
- His paws and his raised tail are no longer cut off at the edge of his strip, and he finishes what he began. @vhidvz
- His last minutes are kept when you sign out, restart or shut down without choosing Quit. @vhidvz
- He finds the bottom of the main screen again when a monitor comes, goes or changes its scale. @vhidvz
- Account opens with what this computer knows when the server is away, and Models and Account offer to try again. @vhidvz
- Latin names, paths and typed amounts read correctly on the Persian pages. @vhidvz
- A failed model-list read keeps the known models and marks the gateway unreachable instead of empty. @vhidvz
- A gone-model message now also points to the connection address in Settings. @vhidvz
- A long greeting, play bow or yawn settles into standing or lying instead of holding its last frame. @vhidvz
- The Train page no longer carries the unreachable "no words yet" empty copy. @vhidvz
- The overlay window loads its own generated document, so the canvas opens on first load. @vhidvz
- Scratching and tail-chasing repeat, and stretches, shakes, rolls and turns span the activity. @vhidvz
- A release without baked pictures draws the vector dog; the development fixture is not drawn. @vhidvz
- Stale look events no longer replay after the overlay wakes from hidden or ducked. @vhidvz
- Starting a routine replay from the Workflows page no longer crashes the application. @vhidvz
- A shaped overlay click no longer pets the dog twice, and the overlay resizes correctly on Wayland. @vhidvz
- The Talk strip shows a built-in cue by its friendly name, never its internal token. @vhidvz
- Praise and corrections train the cue just taught, and say when there is nothing to train. @vhidvz
- A long command or helper output no longer waits for the timeout; it is read and cut to 4,000 characters. @vhidvz
- Notes are written atomically and survive a locked or unreadable notes file instead of being replaced. @vhidvz
- A look no longer erases the last change's undo; the Skills page offers the last change to take back. @vhidvz
- A failed entitlement refresh shows the last successful read's age instead of zero seconds. @vhidvz
- Talk says why no answer came when the chosen model is gone, and drops the stale choice. @vhidvz
- A cue said while he is asleep no longer reads as obeyed; the strip says he is asleep. @vhidvz
- Forget removes a built-in phrase taught for another trick, such as "roll over". @vhidvz
- The Talk polite region clears after its announcement, so the last answer is not announced again. @vhidvz
- The Journal export is announced once and keeps the saved path's left-to-right direction. @vhidvz
- Glance summaries are kept five minutes at most; privacy mode clears them and the typing note. @vhidvz

### Security

- Context reads only a focused editable non-secure field, keeps app/kind/counts only, and refuses sensitive windows. @vhidvz
- An export never carries the permissions, an approved command, a notice card or the last undo. @vhidvz
- A cancelled skill or helper approval is withdrawn at once and can no longer run later. @vhidvz
- Setting a skill to Deny stops an open confirmation and a waiting card at once. @vhidvz
- A helper edited after its preview is refused; the approval is bound to the exact argv shown. @vhidvz
- Senses and the desktop agent journal only action kinds, counts and outcomes, never text or frames. @vhidvz
- Ask and destructive MCP tools require your approval of the exact arguments on every call. @vhidvz
- Private skills stay on this computer and in the export; the marketplace never receives them. @vhidvz
- On Windows a connected app starts without a console window and ends with the app. @vhidvz

[unreleased]: https://github.com/vhidvz/golden-retriever/commits/main
