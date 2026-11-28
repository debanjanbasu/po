# AGENTS.md — Execution Ruleset

This file is the fast-start ruleset for AI agents. Deep, binding detail lives in
`docs/` — consult the routing matrix below before editing, and follow the
[Documentation Sync Policy](#documentation-sync-policy) after every change.

## Doc Map (authoritative owners)

| Topic | Doc |
|---|---|
| Latest-version / dependency policy, local source lookup, tooling, linting, platform rules | [docs/tooling.md](docs/tooling.md) |
| Rust & Dioxus standards: exports, clippy, verification, error handling, serialization, clone avoidance | [docs/rust-standards.md](docs/rust-standards.md) |
| Form input patterns (`components::shared::form`) | [docs/dioxus-forms.md](docs/dioxus-forms.md) |
| DHT subkeys, records, FeatureId | [docs/dht-architecture.md](docs/dht-architecture.md) |
| Sync pipeline, pending ops, DLQ | [docs/sync-pipeline.md](docs/sync-pipeline.md) |
| Watch lifecycle | [docs/watch-system.md](docs/watch-system.md) |
| Peer signaling | [docs/peer-signaling.md](docs/peer-signaling.md) |
| Concurrency, locks, spawn, time | [docs/concurrency.md](docs/concurrency.md) |
| Compression | [docs/compression.md](docs/compression.md) |
| UI conventions (CSS-first, forms) | [docs/ui-conventions.md](docs/ui-conventions.md) |
| Debugging & triage | [docs/debugging.md](docs/debugging.md) |
| Device / e2e testing | [docs/device-testing.md](docs/device-testing.md) |

# Documentation Sync Policy

**After every code change, update all affected documentation before committing.** Documentation drift is a bug.

Canonical documentation owners:
* **`README.md`** — user-facing overview, Build Verification, architecture navigation, the single Global State Catalog, project structure, and brand asset map.
* **`AGENTS.md`** — this execution ruleset (routing matrix + sync policy only); deep rules live in `docs/`.
* **`docs/`** — authoritative deep dives for their listed domains.

What triggers a doc update:
* Adding/removing/renaming a route, feature, or component
* Changing default behavior (e.g., default landing page, auth flow)
* Adding/removing a global signal or DHT subkey
* Changing the sync pipeline, compression, or security model
* Adding/modifying a coding convention or lint rule

**Rule:** Update the canonical owning document and affected links when behavior or policy changes; update README/AGENTS only when their own content changes. Keep duplicate descriptions out of secondary docs.

# Agent Fast Start

Use this file as the **execution ruleset**. Use linked docs in `docs/` for deep architecture details.

## Task Routing Matrix (read before editing)

| If your task touches... | Read first |
|---|---|
| DHT subkeys, child records, `FeatureId`, SMPL record layout | [docs/dht-architecture.md](docs/dht-architecture.md) |
| Pending operations, drain loop, retries/DLQ, handler dispatch | [docs/sync-pipeline.md](docs/sync-pipeline.md) |
| Watch lifecycle, `ValueChange` handling, conversation watch manager | [docs/watch-system.md](docs/watch-system.md) |
| `app_message`, typing/read signals, route blobs, peer route resolution | [docs/peer-signaling.md](docs/peer-signaling.md) |
| Session guards, spawn patterns, fan-out policy (`map_concurrent`), signal safety, lock usage | [docs/concurrency.md](docs/concurrency.md) |
| zstd dictionary training/recompression/versioning | [docs/compression.md](docs/compression.md) |
| Tailwind/DaisyUI/CSS-first conventions and page sizing | [docs/ui-conventions.md](docs/ui-conventions.md) |
| Debugging a running app, live logs, cross-device (pairing) bugs, error triage | [docs/debugging.md](docs/debugging.md) |
| Tandem/e2e device testing, pairing or sync verification on real hardware | [docs/device-testing.md](docs/device-testing.md) |
| Rust/Dioxus code style, clippy, error handling, serialization, clone rules | [docs/rust-standards.md](docs/rust-standards.md) |
| Dependency/tooling/lint/platform policy, local cargo-cache lookup | [docs/tooling.md](docs/tooling.md) |
| Form inputs, FormFeedback, validated fields | [docs/dioxus-forms.md](docs/dioxus-forms.md) |

# Project & Platform Rules

See [README.md](README.md) for the user-facing overview, architecture stack, and data directories; [docs/dht-architecture.md](docs/dht-architecture.md) is authoritative for DHT record layouts and wire/storage behavior. Version declarations, native architecture policy, Android/iOS platform specifics, Node tooling and linting live in [docs/tooling.md](docs/tooling.md).

**Veilid coding rules:** Follow the per-subkey encryption, compression, ownership, and allocation rules in [docs/dht-architecture.md](docs/dht-architecture.md); do not assume all slots share one format. Features resolve child record keys via `user::record::resolve_child_key_for_id()`. `FeatureId` is a string-based newtype (`struct FeatureId(pub Arc<str>)`) — not an enum. Never allocate a per-device numeric dictionary version: trained dictionaries are identified by their content digest (`b3:<digest>`), and retired subkey 7 remains unused.

## Project and Component Maps
Use [README.md § Project Structure](README.md#project-structure) as the authoritative directory and component map.

Brand asset generation and output maps live in [README.md § Brand Assets](README.md#brand-assets); edit the generator, not generated files.

Platform metadata (display name, bundle ID `com.debanjanbasu.po`, permissions) lives in `native/apple/Info.ios.plist`, `native/apple/Info.macos.plist`, and `native/android/AndroidManifest.app.xml`, wired via `[application]` in `Dioxus.toml`. Entitlements have no file here: dx's signing path reads none of `[application]`'s entitlements keys, so declare them under `[ios.entitlements]`/`[macos.entitlements]` if the app ever needs one. The visible app name is lowercase `po` on every platform — never Pascal-case it. Keep Apple `CFBundleShortVersionString` and `CFBundleVersion` in sync with `Cargo.toml`.

## Module Boundary Rules

### `helpers/` boundary (prevent catch-all growth)

- `src/helpers/` holds cross-domain utilities — today `async_utils`, `capnp`, `concurrency` (the single `map_concurrent` fan-out), `encryption`, `framing` (the single length-prefixed binary framing), and `store_lock`; platform bridges live in `src/platform/`, storage/sync infrastructure in `src/storage/`, and session management in `src/session/`.
- If a helper is primarily used by one domain, keep it in that domain (`src/chat/`, `src/user/`, `src/compression/`). User-specific validation, crypto, and context live in `src/user/`.
- Prefer narrow modules with explicit purpose over broad grab-bag helper files.

### `user/` internal service boundaries

- Keep internal boundaries explicit to reduce fan-out:
  - **Crypto ops** (`biometric/`, `pairing_crypto.rs`): biometric check/enroll, pairing payload encode/decode; session transitions delegated to `session::phase`
  - **Session/auth ops** (`auth/`): login state, pending user, session transitions
  - **Store/sync ops** (`store/mod.rs`): local persistence, pending-op enqueue, hydration handoff
  - **Identity record ops** (`record/`, `sync_ops.rs`): DHT identity record CRUD, child record management, identity sync
  - **Validation** (`validation.rs`): username/password/PIN/DOB validators, pairing validation
- Cross-submodule calls should flow through these boundaries, not via ad-hoc direct calls between unrelated files.
- Orchestrator functions are coordination points only; avoid embedding low-level crypto/storage details directly in orchestration layers.


# Coding Standards (moved to docs/)

The following sections moved to `docs/` and remain binding — read them there:

- **Rust & Dioxus standards** (module exports, clippy, verification policy, import hoisting, dead code, non-fatal errors, cross-platform time, Dioxus dependency/practices, recapn serialization, schema versions, nightly features, logging, clone avoidance): [docs/rust-standards.md](docs/rust-standards.md)
- **Tooling, linting & platform rules** (latest-version policy, local cargo-cache lookup, version-declaration map, native arch policy, Android/iOS specifics, import paths, Node tooling, oxlint config): [docs/tooling.md](docs/tooling.md)
- **Form input patterns**: [docs/dioxus-forms.md](docs/dioxus-forms.md) (also summarized in [docs/ui-conventions.md](docs/ui-conventions.md#forms))
- **UI conventions**: [docs/ui-conventions.md](docs/ui-conventions.md)

