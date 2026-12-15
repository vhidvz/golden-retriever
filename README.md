# Golden Retriever

A dog who lives on your desktop. He grows up over a real year, keeps his own routine, and
remembers you. The app is built for Linux and Windows, equally and with no priority between
them.

This version is the successor to the Linux-only Golden Retriever: his life simulation comes
across unchanged. The app around it is new: a single [Tauri](https://tauri.app) process with
a panel window, a transparent desktop overlay and a tray icon. The interface is
[Nuxt](https://nuxt.com) 4 + Vue 3 with Tailwind CSS, generated statically into two documents
(panel and overlay); no Node server runs in the app. It can also use AI models in three ways:

| Way | Cost | Needs |
| --- | --- | --- |
| Local models on this computer | Always free | A local model runtime. No account, payment or credit is involved, ever. |
| Cloud models | A time pass: 1, 3 or 9 months | An account with an active pass |
| Other providers' models | Pay as you go from a credit balance you top up | An account with credit |

The cloud pass and the credit balance are independent of each other. Neither ever affects
local models.

## Status

This is an early foundation; the Golden Retriever status page in the superrepo says what works
and what does not. The front end is one Nuxt app statically generated into `app/dist` as the
panel and overlay documents; on Linux its type check, its app tests and the static build pass.
Linux and Windows are both supported platforms; the Windows runtime remains unverified.

- **Works:** his life (simulation, persistence, backups), the panel (care, local and remote
  model test, account view, settings), the placeholder overlay, the tray, and the local
  model route.
- **Built but not connected:** the clients for the model gateway and the payment gateway.
  No gateway service exists yet, so the app shows both as not set up.
- **Missing:** sign-in, the real dog renderer, some senses and workflow replay.

## Repository layout

```text
app/                 the Tauri app: Nuxt + Tailwind front end and Rust shell
  app/               the Nuxt source: pages, layouts, components, typed command wrappers,
                     English and Persian words
  dist/              the generated static document Tauri embeds (git-ignored)
  src-tauri/         the process: life loop, commands, tray, overlay placement
crates/
  buddy-core/        his life: simulation, needs, mood, memory, store (no I/O but SQLite)
  buddy-account/     money, plans, top-up rules, entitlements (no I/O)
  buddy-ai/          the three routes to a model, and the local runtime client
  gateway-models/    model gateway client (chat-completions protocol, streaming, usage)
  gateway-payments/  payment gateway client (hosted checkout, idempotent creation)
  http-stub/         a scripted HTTP server for the gateway tests
scripts/             repository checks
docs/development.md  how to build, run and test
```

## Documentation

This repository is a submodule of the `buddy` superrepo. The product documents live in that
superrepo, and each is the single authority for its topic: requirements, decisions,
architecture, gateway contracts, Windows and Linux notes, and status.

[docs/development.md](docs/development.md), in this repository, covers building, running and
testing.

## License

MIT. See [LICENSE](LICENSE).
