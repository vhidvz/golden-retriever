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
