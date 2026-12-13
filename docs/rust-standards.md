# Rust & Dioxus Standards

Authoritative deep dive; AGENTS.md links here. Rules here are binding.

## Module Export Conventions

Prefer **retail exports** (`mod` + `pub use`) over **wholesale exports** (`pub mod`):

```rust
// Preferred: module private, items selectively exposed
mod internal_module;
pub use internal_module::{Item1, Item2};

// Avoid: both pub mod AND pub use (redundant)
pub mod internal_module;
pub use internal_module::{Item1, Item2};  // redundant
```

**Rule**: Hide internal module structure. Only use `pub mod` when the module path itself is the intended user-facing API (e.g., `auth::login_signup::LoginSignup`).

**Canonical import paths** are defined in each module's `pub use` statements. Consumers should import from the canonical path (e.g., `components::shared::AutoSubmitGate`) rather than the internal module path.

* Hoist all `use` statements to the top of the file. No nested full paths (e.g., `std::mem::replace` or `crate::foo::bar()`) allowed inside functions or components.
* Merge `use` statements from the same root using curly braces (e.g., `use std::{iter::repeat_with, mem};`).
* Minimize variable declarations. Avoid declaring additional variables unless absolutely necessary.
* Prefer concise, idiomatic Rust.
* Leverage modern Dioxus error handling: Use `?` with `Ok(())` in closures (event handlers, async tasks) and `?` in component bodies to bubble errors to the nearest `ErrorBoundary`. Prefer a global `ErrorBoundary` for generic error handling to keep child components clean.
* **Inline error signals for user-facing validation**: For predictable failures (wrong password, no QR found, invalid input), use a local `use_signal` with inline `text-error` display — do not bubble these to `ErrorBoundary`. Reserve `ErrorBoundary` / `throw_error` for unexpected or unrecoverable errors only.
* **`ErrorBoundary` never sees a panic**: `panic = "immediate-abort"` (with `panic_abort` std, both profiles) aborts before the vdom's `catch_unwind` can turn a panic into the `CapturedPanic` a boundary consumes. Only the `Result`/`?`/`throw_error` path above reaches a boundary.
* **Interactive internal failures** (submit/click/typing flows) should surface immediately near the active input/control with a user-safe message; keep full technical detail in logs.
* **Background non-fatal failures** should use `storage::background_errors::{spawn_report, report_nonfatal}` so they become visible in the Activity modal (`BACKGROUND_ERRORS`) and not logs-only.
* **`thiserror` vs `anyhow` split**: Use `thiserror` enums in domain modules when callers branch on error kinds (validation/auth/pairing/schema-fallback paths). Use `anyhow` at orchestration boundaries where errors are only propagated with context.
* **No error-string control flow**: Do not branch on `e.to_string().contains(...)`. Prefer matching typed error variants; convert typed errors to user-safe strings only at UI boundaries.

## Clippy Strictness

This project enforces very strict clippy lints. All new code must comply:

* `nursery` and `pedantic` = **deny** (priority -1)
* `unwrap_used`, `expect_used`, `panic`, `string_slice` = **deny**
* `unsafe_code` = **deny** (Rust-level)
* Allowed exceptions live in `[lints.rust]`/`[lints.clippy]` in `Cargo.toml`, and
  each carries its measured rationale as a comment beside it — read there, never
  a copy. They are crate-wide because the alternative is not narrower: the two
  macro-generated-code lints fire on derive output, `manganis` drops attributes
  written on `extern` declarations, and the others cover the single-threaded
  runtime and volatile access inside Veilid's monomorphized cryptographic
  generics. `large_futures` is enforced through `pedantic`: box large futures at
  their boundaries or await sites rather than restoring a crate-wide allowance.
  Fixing generated-code exceptions properly means patching the generator, not
  adding inline `#[allow]`s here.

## Verification Policy

Do not add or run tests in this pre-release codebase. Use the verification commands in [README.md § Build Verification](../README.md#build-verification) and [README.md § Release Baselines](../README.md#release-baselines); validate platform-truth behavior on target devices before release. Do not claim a change is verified without evidence. Harness runs, when deliberately checking tandem behavior, go through `npm run e2e:locked`; see [docs/device-testing.md](device-testing.md).

Do not use `--locked` for local installs or builds — the repo tracks bleeding-edge git dependencies (`dioxus`/`veilid` forks) where the lock should be refreshed, not enforced. CI workflows are the exception: they pin `--locked` deliberately so a build is reproducible against the committed lockfile, and they fail the job instead of refreshing it.

Prevent regressions on hot paths (sync queue, watchers, compression, chat open/send).

## Import Hoisting Convention

**All `crate::`, `std::`, `dioxus::`, `tokio::` paths referenced inside function/component bodies must be hoisted to the file's top-level `use` block.** Only these may keep fully-qualified paths:
- Macro bodies (`$crate::`, `#[autosurgeon(with = "...")]`)
- `cfg`-gated module-scope uses
- `pub(in crate::...)` visibility syntax
- `crate::nonfatal!` invocations (macro)
- Re-export definitions (`pub use crate::...`)

Replace hand-rolled Poison recovery with the idiomatic helper:
```rust
// Before
lock().unwrap_or_else(std::sync::PoisonError::into_inner)
// After
helpers::store_lock::recover_poison(lock())
```

## Dead Code Policy

When dead code is discovered during code review:

1. **Wire it up** — If the code provides utility (batch operations, optimizations), find places to use it
2. **Delete it** — If the code was added prematurely for optimization that isn't needed, remove it
3. **Never use `#[allow(dead_code)]`** — This hides the problem instead of solving it

**Rationale**: Dead code increases maintenance burden and cognitive load. Either use it or delete it.

## Non-Fatal Error Handling

For secondary operations that should not fail the primary flow, try to see if we can bubble up the error first. Otherwise, use explicit logging instead of silent `let _ =`:

```rust
if let Err(e) = result {
    warn!("Secondary operation failed: {e}");
}
```

Apply to: `save_local`, `persist_and_sync`, `open_dht_record`, `watch_dht_values`, `move_to_dead_letter`, and other non-critical ops. Retain `let _ =` only for true fire-and-forget cleanup (shutdown, delete cascade, platform FFI).

## Cross-Platform Time

`std::time::Instant` and `std::time::SystemTime::now()` **panic on WASM** (`wasm32-unknown-unknown`). Use `now_epoch_millis()`, `now_epoch_secs()`, `sleep_ms()`, and `timeout()` from `helpers/async_utils.rs` instead (see [docs/concurrency.md § Cross-Platform Time](concurrency.md#cross-platform-time)). Only use `Instant` or `SystemTime::now()` inside `#[cfg(not(target_arch = "wasm32"))]` blocks.

All exponential retry schedules use
`helpers::async_utils::exponential_backoff_ms(attempt_index, base_ms, cap_ms)`;
call sites own their attempt indexing, bases, and caps rather than duplicating
shift/multiply formulas.

## Dioxus Dependency

Key deps are git-based: `debanjanbasu/dioxus` `main` provides `dioxus` (with `router`) and `manganis`; `debanjanbasu/veilid` `main` provides `veilid-core`; `recapn` remains upstream. See `Cargo.toml` and `Cargo.lock` for exact revisions.

The fork renamed the VirtualDOM crate `dioxus-core` to `dioxus-vdom`; the
`dioxus-core` name is now a prelude facade. Import vdom items (`spawn_forever`,
`Task`, …) from `dioxus::core::…`, not `dioxus::dioxus_core`.

Rust runs on the rolling channel in `rust-toolchain.toml`; run `rustup update`
locally to refresh it. Always invoke the Dioxus CLI by its absolute path
`~/.cargo/bin/dx`; keep `~/.cargo/bin` first on `PATH` — see
[README.md § Quick Start](../README.md#quick-start) for the Homebrew `dx`
shadow fix. Verify `dx` against the Dioxus/Manganis Git revision in
`Cargo.lock`, not its version string. CI uses `cargo fmt --all -- --check`; the
locked `dx fmt --check` is mutating and is not
an assurance check. Release verification artifacts are verification-only, not
publishable releases; production signing belongs to a separate trusted flow.
Key derivation takes no build-time secret, so release artifacts carry no
provisioning state. CPU baselines in `.cargo/config.toml` apply to local release bundles too.

Platform features: no default (requires `--platform web`, `--platform desktop`, or
`--platform mobile`). `web` uses Dioxus web and Veilid 0.6 capabilities with
B02T bootstrap only (explicit `enable-crypto-vld0`, `rt-wasm-bindgen`, WSS and
WebTransport — no v0/v1 bootstrap answering); `desktop` uses Dioxus desktop;
`mobile` uses Dioxus mobile. The native target dependency mirrors Veilid
`default-tokio` minus v0/v1 answering (`enable-crypto-vld0`, `rt-tokio`,
`debug-api`, `backtrace`, `app-lifecycle`, WSS, WebTransport; including Tokio
for featureless rust-analyzer/Cargo tooling); this does not select a Dioxus
renderer or make featureless app builds supported.
Optional network features stay explicit: `aimd-dht` enables Veilid's experimental adaptive DHT byte gate, while `veilid-stats` emits periodic Veilid NDJSON performance counters. Neither belongs in normal builds without a measured reason.

This project is client-side only. Do not introduce SSR/fullstack/server-function patterns unless explicitly requested.

## Dioxus Practices

Follow current Dioxus patterns used in docs and repo examples:

* Prefer `use_signal`, `use_memo`, `use_effect`, and `use_resource` for state and async data.
* Keep `#[component]` functions simple and use `?` in component bodies when falling through to an `ErrorBoundary`.
* Use `asset!` and `document::Stylesheet` for styles and static assets.
* For async data in this client-only app, prefer `use_resource` and browser/client APIs.
* Queue phase/count readers subscribe to `SYNC_STATUS`; readers that render pending-op
  **row contents** also subscribe to `storage::sync_status::PENDING_OPS_REVISION`.
  `refresh_sync_status()` bumps that revision on every queue mutation, including
  same-count replacements, so row UIs must not rely on a phase change alone.

## Serialization with recapn (Cap'n Proto)

Schemas in `src/schemas/*.capnp`, compiled via `recapnc` in `build.rs`. Generated code included via `include!` from `OUT_DIR` in `src/models/mod.rs`.

Generated modules self-allow `unused`/`unsafe_code`. Their only additional
allow-list is `clippy::module_inception`, `clippy::elidable_lifetime_names`,
`clippy::unreadable_literal`, and `clippy::use_self`; do not restore blanket
`clippy::all`/`pedantic`/`nursery` allowances around generated code.

Models use `pack`/`unpack` from `helpers/capnp.rs`. See `src/user/model.rs` for the canonical pattern. Use packed encoding for storage. Read text with `.get().as_str()?`, set with `.set_str()`.

## Schema Versions

Cap'n Proto messages carry schema versions; keep field ordinals sequential without holes or reuse. `CrdtModel::SCHEMA_VERSION` must be specified by each model. `storage/schema_version.rs` rejects newer stored versions rather than discarding them.

## Nightly Features

The rolling channel in `rust-toolchain.toml` allows unstable features. Required:
```rust
#![feature(try_blocks)]  // try { } blocks across all targets
```

## Logging

Use Dioxus's built-in tracing facade (`dioxus::logger::tracing::{info, warn, error, debug}`) in application code. Native logging is initialized with `tracing-subscriber` in `main.rs`; Web uses Dioxus's logger. Use structured tracing rather than `println!`/`eprintln!` for diagnostics.

## Clone Avoidance Guidelines

**Prefer references over cloning unless ownership transfer is required.** Prefer borrowed strings and slices over owned values. Use shared strings for frequently-cloned identifiers (usernames, IDs); `User::username()` returns a borrowed string, `User::dht_key_arc()` returns an owned shared string. Runtime map keys (`CONVERSATION_META`, `ConversationManager`) should avoid `.to_string()`; prefer `Arc::from(s)` or `.into()`.

When cloning is appropriate: sending across async boundaries (`spawn`), releasing `GlobalSignal` read guards before `.await`, and serialization.

**Crate-specific patterns:**
* **veilid-core**: Use sync `CryptoSystemGuard` (via `crypto!` macro or `crypto_system!`) for AEAD, hashing, key generation — takes `&[u8]` not owned `Bytes`. Only use async guard for operations that may block.
* **bytes**: `Bytes::from(vec)` is zero-copy; `Bytes::copy_from_slice(&[u8])` copies. Prefer `Vec<u8>` → `.into()` when you already own the data.
* **autosurgeon**: scalar strings serialize as strings. `Arc<str>` fields work through the `with="crate::chat::models::arc_str"` `Hydrate`/`Reconcile` adapter (`src/chat/models/arc_str.rs`); plain `Arc<str>` still requires that adapter.
* **zeroize**: Wrap password hashes in `Zeroizing<String>` for auto-zeroization on drop. Manual `.zeroize()` for `Vec<u8>` plaintext buffers.

---

Project-wide guidance entry point: [AGENTS.md](../AGENTS.md).
