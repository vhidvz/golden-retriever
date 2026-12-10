# Changelog

## Unreleased

The foundation of the Tauri app, the successor to the Linux-only Golden Retriever.

### Added

- **Life simulation (`buddy-core`).** Ported from the previous project. Its behaviour is
  unchanged and all 77 of its tests pass. The host now decides where files live, so the code
  no longer assumes Linux paths.
- **Tauri 2 app** with a panel window (care, models, account, settings), a transparent
  click-through overlay along the bottom of the primary screen's work area, and a tray menu.
  English and Persian are both supported, with right-to-left layout and Persian digits.
- **Local model route.** It is always free and depends on no account, payment or credit.
  Cloud models that a signed-in local runtime lists are kept off this route.
- **Model gateway client (`gateway-models`).** It implements a chat-completions contract:
  model list, streamed answers with usage and cost, errors mapped to codes, a check of the
  cloud time pass, and the credit balance.
- **Tool calling, on both routes.** A remote model whose list entry accepts tools, and a local
  model whose runtime supports them, may use one read-only tool, `buddy_state`: his name, life
  stage, needs (0-100), current activity and the local time. The loop is capped, validates
  each call and returns every failure to the model. Nothing about a person's work or habits
  is exposed.
- **A local record of every request round, and the Recent use list.** Each request round (a
  tool turn is several) is recorded with its tokens, reported and server cost, requested and
  served model, request state and settlement. Stopped or cut answers keep their generation id
  and are settled from the gateway's generation record. The Models page lists the latest
  rounds with the request state and the settlement in words, in English and Persian. No prompt
  or answer text is stored.
- **Payment gateway client (`gateway-payments`).** It creates hosted checkouts, and every
  purchase attempt keeps the same idempotency key for its whole life. Payment state only
  moves forward, and a settled payment always wins.
- **Account model (`buddy-account`).** Prices are held in cents and usage in micro-dollars.
  The three cloud pass plans are $5 for 1 month, $10 for 3 and $20 for 9. Top-up amounts are
  parsed in Latin, Persian and Arabic-Indic digits. Pass time is counted on the server's
  clock.
- **Connection settings** from a `gateways.json` file. There are no built-in addresses, and
  placeholder hosts are refused.
- **Repository checks:**
  - a CI workflow on Windows and Linux;
  - a check that no vendor name reaches the interface;
  - an opt-in test against a real local model runtime.

### Changed

- The desktop interface is Nuxt 4 + Tailwind, statically generated into the panel and overlay
  documents; React and the Vite front-end project are gone. No user-visible feature change.
- Plan prices now come from the payment gateway by lookup key; a plan is offered only at the
  owner's price. A settings file that still has `plan_prices` or `top_up_product` is invalid,
  with the reason shown in the interface in both languages.
- The cloud pass shows the share of its allowance used and the reset date; a refused request
  says why, and a credit refusal says the minimum amount the model needs, in both languages
  with the person's calendar and digits.

### Verification

- P1 (2026-12-10, Linux): 240 Rust tests passed (1 ignored) and 41 Nuxt tests in 7 files; type
  check, static generation and the brand check are clean. No dependency was added. Windows and
  CI have not run.
- T2.1 (2026-12-10, Linux): 250 Rust tests passed (1 ignored) and 43 Nuxt tests in 7 files; the
  lookup-key prices, the owner-price offer states and the old-settings reason in en/fa are
  covered. No dependency was added; Windows and CI have not run.
- T2.2 (2026-12-10, Linux): 261 Rust tests passed (1 ignored) and 47 Nuxt tests in 7 files; the
  allowance parsing/share/exhaustion, the refusal codes and the required credit amount in en/fa
  are covered. No dependency was added; Windows and CI have not run.
