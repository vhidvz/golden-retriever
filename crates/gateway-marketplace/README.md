# gateway-marketplace

Client foundation for the shared server's marketplace surface. It is a library only: no Tauri,
Nuxt, app command or storage wiring yet (that is T8.2b/T8.4).

## Sources read (2026-12-25)

- `docs/golden-retriever/contracts/marketplace.md` (draft, 2026-12-25)
- `server/marketplace/services.py`, `api_views.py`, `crypto.py`, `errors.py`, `models.py`
- `server/marketplace/tests/test_marketplace.py`
- `server/payments/api_views.py` and `server/api/urls.py`
- `server/api/auth.py` and `server/api/errors.py` for the bearer refusal and error envelope

Dependencies:

- `reqwest` 0.13.5, `url` 2.5.9, `serde` 1.0.230, `serde_json` 1.0.157, `uuid` 1.29.3 from the
  workspace.
- `gateway-models` for `validate_base_url`, so the marketplace uses the shared model-gateway
  address and the exact same URL rule (HTTPS, or loopback HTTP only; placeholders refused).
- `ring` 0.17.14 (local crates.io source, cached) for Ed25519 verification
  (`ring::signature::ED25519`).
- `hmac` 0.13.0 and `sha2` 0.11.3 (RustCrypto, local crate sources) for HMAC-SHA256 and SHA-256.
- `base64` 0.23.1 for the wrapped key and device public key.
- `zeroize` 1.9.2 (already in the workspace lock graph) for dropping plaintext and keys.
- X25519: `ring` 0.17.14's agreement API cannot construct a private key from a raw 32-byte
  device key (only `generate`), so the RFC 7748 Montgomery ladder and field arithmetic are
  implemented in `src/crypto.rs` following RFC 7748 and the server's pure-Python `x25519`.
  Tests pin it to the RFC 7748 Alice/Bob shared secret and the server's fixture vectors.
  Replacing it with a raw-key-capable vetted crate is possible when one is in the dependency
  graph.
- Device key pair generation (`DeviceKeyPair::generate`, 2026-12-25): 32 random bytes from
  `ring::rand::SystemRandom` via `SecureRandom::fill` (ring 0.17.14 local crate source), with
  the public key derived from the private key through the RFC 7748 base point. Tests prove two
  draws differ, the RFC 7748 fixture key derives the server's public key, and base64 round-trips
  through the credential-store representation. `Debug` redacts both keys and the private key
  zeroizes on drop.

## Wire protocol

The base URL is the shared `model_gateway.base_url`; paths below are appended to it (a base
path such as `/api/v1` is kept). Every personal request carries
`Authorization: Bearer <token>` from the account session. Without a token, personal calls fail
locally with `not_signed_in` and send nothing. The public catalog works anonymously.

| Method | Path | Auth | Response `data` |
| --- | --- | --- | --- |
| GET | `marketplace/catalog?buddy=golden-retriever[&pricing&publisher_kind&q]` | public | `[CatalogRow]` |
| GET | `marketplace/listings[?pricing&publisher_kind&q]` | Bearer | `[CatalogRow]` |
| GET | `marketplace/listings/{listing_id}` | Bearer | `ListingDetail` (row + `versions`) |
| GET | `marketplace/listings/{listing_id}/versions/{version}` | Bearer | `VersionPublic` |
| POST | `marketplace/listings/{listing_id}/entitlement` (no body) | Bearer | free `Entitlement` subset |
| GET | `marketplace/entitlements` | Bearer | `[Entitlement]` |
| POST | `marketplace/devices` (`{"public_key": "<base64>"}`) | Bearer | `Device` |
| GET | `marketplace/entitlements/{id}/versions/{version}/key?device_id=<uuid>` | Bearer | `WrappedKey` |
| GET | `marketplace/listings/{id}/versions/{version}/artifact` | Bearer | raw `application/octet-stream` encrypted bytes |
| POST | `marketplace/publisher/apply` | Bearer | `PublisherApplication` |
| GET | `marketplace/publisher/applications` | Bearer | `[PublisherApplication]` |
| GET | `marketplace/publisher/earnings` | Bearer | `Earnings` |

All JSON responses are `{"data": ...}`. Parsing ignores unknown fields, defaults optional
fields (for example `published_at: null`, nullable approved prices), and maps unknown enum
values to `Other`. `VersionPublic.manifest` stays a raw `serde_json::Value` because the
signature covers its exact canonical bytes.

Errors come from `{"error":{"code","message","metadata"?}}` and map to stable kinds/codes:
`not_signed_in` (local), `unauthorized` (401), `forbidden` (403, with
`reason = entitlement_required` / `user_publishers_disabled`), `unavailable` (5xx, with
`reason = artifact_verification_failed` for tampering), `not_found` (404), `invalid_request`
(400/409 lifecycle), `idempotency_conflict` (409), `unreachable` (transport/timeout) and
`invalid` (malformed/contract-breaking answer). The raw server message, token and plaintext
never enter an error, view or log.

## Crypto shapes

- **Artifact blob (`hmac-ctr-v1`)**:
  `nonce(16) || tag(32) || ciphertext`.
  `tag = HMAC-SHA256(content_key, b"tag" || nonce || ciphertext)`.
  Keystream block `i = HMAC-SHA256(content_key, b"stream" || nonce || u64_be(i))`, XORed with
  the ciphertext. The tag is verified before decryption (`verify_slice`).
- **Key wrap (`x25519-hmac-ctr-v1`)**:
  `wrapped = ephemeral_public(32) || encrypt(wrap_key, content_key(32))`.
  `shared = X25519(device_private, ephemeral_public)`; all-zero shared is refused.
  `wrap_key = HMAC-SHA256(shared, b"wrap" || ephemeral_public || device_public)`.
  Unwrapping requires the result to be exactly 32 bytes.
- **Signature**: Ed25519 over compact JSON with sorted keys and no spaces:
  `{"artifact_hash","manifest","skill_id","version"}`. The server builds this with Python
  `json.dumps(..., sort_keys=True, separators=(",", ":"))`, whose default `ensure_ascii=True`
  escapes non-ASCII characters as `\uXXXX` (surrogate pairs for astral characters) and escapes
  `0x7f`. `canonical_signing_bytes` matches those exact bytes (fixtures cover ASCII and
  Persian/emoji manifests). `signing_key` is the public key.
- **Order**: `verify_version` checks the encryption algorithm, `artifact_hash` (SHA-256 of the
  blob), then the signature; `decrypt_version` checks the wrapped key's `algorithm`/`key_id`/
  `version` against the version, unwraps, and only then decrypts. Plaintext and content keys
  are redacted from `Debug` and zeroized on drop. `WrappedKey` and `Device` redact their key
  strings in `Debug`.

Test vectors in `tests/fixtures/crypto_vectors.json` were generated with the server's pure
Python `marketplace/crypto.py` functions (fixed test keys, nonce and plaintext) plus RFC 7748
vectors. Tests cover valid decrypt, wrong device key, tampered ciphertext/tag, wrong
signature/manifest/version/skill/hash, malformed input, canonical Unicode JSON and redacted
`Debug`.

## Executable skills (manifest version 2, phase 1)

`src/executable.rs` adds the strict `manifest_version: 2` manifest and `GRSK2\0` container
parser/validator from the executable skill sandbox design (2026-12-25). Declarative version 1
in `src/artifact.rs` is unchanged. Public API: `parse_executable_manifest`,
`parse_executable_manifest_value`, `ExecutableManifest::validate`, `::canonical_json`,
`::validate_for_listing`, `verify_component_bytes`, `build_executable_container`,
`parse_executable_container` (takes decrypted container bytes, the signed listing manifest
`Value` and the expected skill id; call it after signature/hash verification), and
`ExecutableContainer` whose component bytes are zeroized on drop and redacted from `Debug`.
Stable error codes live in `ExecutableError::code` (`artifact_invalid`,
`manifest_version_unsupported`, `runtime_unavailable`, `permission_unknown`,
`permission_not_declared`, `artifact_skill_mismatch`, `skill_invalid`, `manifest_invalid`).
JSON objects are parsed without duplicate keys. The container header must parse as the strict
manifest and equal the signed listing manifest; `pack` emits it compact with sorted keys.
Test vectors are in `tests/fixtures/executable_vectors.json` with the negative controls in
`tests/executable.rs`.

## Remaining

- **T8.2b/T8.4**: manifest/action vocabulary and local execution/permission checks (T8.4).
  The app layer now owns the OS credential store for the device private key, device
  registration, the encrypted artifact + wrapped-key cache tied to `granted` entitlement state,
  localized error sentences and the minimal Skills interface view; checkout
  (`/v1/checkout/sessions`) is outside this crate and the payment gateway client owns the
  payment flow.
- **Server contract gaps confirmed in the code**: the apply request has no free/paid field and
  approving always creates a paid listing; applications expose no rejection reason; payout rows
  omit `created_at`/`paid_at` and skill/listing identity; catalog rows carry no `review_status`
  (use the version's); the free-grant response is a subset of `Entitlement`; the earnings
  endpoint wraps its object in `{"data": ...}` although the contract prose shows it bare; and
  `listing_get`/`version_get` require Bearer although the contract only explicitly says public
  catalog browsing may work without a session (server wins). The contract's signature wording
  should also mention the server's ASCII escaping of non-ASCII JSON strings.
