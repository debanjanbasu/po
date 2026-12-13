# Tooling, Platform & Source Lookup

Authoritative deep dive; AGENTS.md links here. Rules binding.

## Latest version, always

**Latest version, always — for every tool, dependency, and library.** This applies
to what is already in the tree, not only to new installs:

- Adding a dependency: search the internet for the current release first. Never
  rely on a stale snippet or outdated documentation.
- Touching anything versioned (a manifest, a workflow pin, a toolchain file):
  check it against the current release and bump it in the same change. A bump
  that needs a companion step — Playwright's browser download, a refreshed lock
  file — is part of that change, not a follow-up.
- Never restate a version number in prose or docs. Read the file that declares it
  (see [Project and Component Maps](#project-and-component-maps)); a copy in prose
  only drifts.

## Documentation & Code Lookup Preference

**ALWAYS prefer checking LOCAL source code first** when understanding APIs or behavior. If a crate is already in `Cargo.toml`, its source is available locally — **never** search the web or fetch from GitHub when you can read the actual code from the cargo cache.

### Local Source Lookup (MANDATORY)

1. **Git dependencies** (e.g., `dioxus`, `veilid-core`, `recapn`): Source lives in `~/.cargo/git/checkouts/`. Find the correct checkout dir and revision:
   ```
   # Find the checkout directory
   find ~/.cargo/git/checkouts -maxdepth 2 -name "<crate>*" -type d
   # Find the active revision from Cargo.lock
   grep -A3 'name = "<crate>"' Cargo.lock
   ```
2. **crates.io dependencies**: Source lives in `~/.cargo/registry/src/`. Find by crate name + version:
   ```
   find ~/.cargo/registry/src -maxdepth 1 -name "<crate>-<version>" -type d
   ```
3. **Only fall back to web** if the crate is NOT in `Cargo.toml` / `Cargo.lock` (i.e., you're evaluating a new dependency).

When docs conflict with code, **code wins**. Local source is always more accurate than web documentation.

# Project & Platform Rules

See [README.md](../README.md) for the user-facing overview, architecture stack, and data directories; [docs/dht-architecture.md](dht-architecture.md) is authoritative for DHT record layouts and wire/storage behavior.

**Veilid coding rules:** Follow the per-subkey encryption, compression, ownership, and allocation rules in [docs/dht-architecture.md](dht-architecture.md); do not assume all slots share one format. Features resolve child record keys via `user::record::resolve_child_key_for_id()`. `FeatureId` is a string-based newtype (`struct FeatureId(pub Arc<str>)`) — not an enum. Never allocate a per-device numeric dictionary version: trained dictionaries are identified by their content digest (`b3:<digest>`), and retired subkey 7 remains unused.
`veilid-core` tracks the fork's `0.6.0-pre` pre-release branch (native WSS/WebTransport, outbound-only on wasm; no legacy bootstrap or protocol support). `Cargo.lock` pins the exact revision — when the branch advances, re-pin deliberately and re-verify every target (host, wasm32, iOS, Android) before committing.

## Project and Component Maps
Use [README.md § Project Structure](../README.md#project-structure) as the authoritative directory and component map.

Brand asset generation and output maps live in [README.md § Brand Assets](../README.md#brand-assets); edit the generator, not generated files.

Platform metadata (display name, bundle ID `com.debanjanbasu.po`, permissions) lives in `native/apple/Info.ios.plist`, `native/apple/Info.macos.plist`, and `native/android/AndroidManifest.app.xml`, wired via `[application]` in `Dioxus.toml`. Entitlements have no file here: dx's signing path reads none of `[application]`'s entitlements keys, so declare them under `[ios.entitlements]`/`[macos.entitlements]` if the app ever needs one. The visible app name is lowercase `po` on every platform — never Pascal-case it. Keep Apple `CFBundleShortVersionString` and `CFBundleVersion` in sync with `Cargo.toml`.

Version numbers are never restated in this file — a prose copy drifts from the
config that actually builds. Read the source instead:

| What | Where it is declared |
|---|---|
| Android SDK levels (min/target/compile) | `[android]` in `Dioxus.toml` |
| Apple deployment targets | `.cargo/config.toml`, `native/apple/Info.*.plist` |
| Rust channel and installed targets | `rust-toolchain.toml` |
| Node version | `.nvmrc`, `engines.node` in `package.json` |
| Crate versions, `dioxus`/`manganis`/`veilid-core` revisions | `Cargo.toml`, `Cargo.lock` |
| Which CI runner each job uses | `.github/workflows/*.yml` |

Keep each of those at its latest working release (see the rule at the top of this
file). A pin that only exists because nobody re-checked it is drift, not a
compatibility target.

**Native architecture policy:** Linux and Windows support x86_64 and ARM64;
macOS, iOS, and Android are ARM64-only. Name the image generation explicitly
(`ubuntu-26.04-arm`, `xcode-27`) and bump it deliberately; never `-latest`. The
floating alias lags the release the job builds against — `ubuntu-latest` still
resolves to 24.04 — and cannot express the architecture a job needs, while an
Apple job's image must carry the Xcode generation the app's deployment target
requires. Android compiles against the newest installed platform and
build-tools for the `[android]` SDK level; native modules inherit `compileSdk`,
`compileSdkMinor`, `buildToolsVersion`, and `minSdk` from `:app`. Native Android modules
rely on AGP's built-in Kotlin; do not apply `org.jetbrains.kotlin.android` or
set `kotlinOptions`. Use `jniLibs.useLegacyPackaging` for native libraries; do
not set `android:extractNativeLibs` in manifests.

**Android:** requests ACCESS_LOCAL_NETWORK for LAN peers; denial must not gate Internet
network attachment. Android QR scanning uses Google Play Services Code Scanner, which handles camera access without an app `CAMERA` permission. Add that permission only if a direct camera API is introduced.

**iOS:** uses Tao's scene lifecycle:
construct its event loop before installing the launch bridge, then run that same
loop. `DeepLinkPlugin.swift` hooks only Tao's app/scene delegates and captures
cold/warm URLs and user activities. `ScenePresentation.swift` supplies foreground
key-window presenters for sharing and QR capture; never select a background scene
as a fallback. Camera start/stop stays serialized off the main actor.

## Import Paths

All internal imports use canonical paths defined by `pub use` statements in each module. Use: `session::`, `storage::`, `platform::`, `user::identity_context`, `user::sync_models`.

## Node Tooling

- Use the root `package.json` and `package-lock.json` for all Node tooling; run `npm ci` from the repository root. The Astro site uses the root scripts `npm run landing:dev`, `npm run landing:build`, and `npm run landing:preview`.
- Do not pin an exact Node release. `.nvmrc` contains `node` (nvm's latest
  alias); run `nvm install` locally to refresh it. CI uses `latest`, and
  Cloudflare Pages reads `.nvmrc`. Keep `engines.node` in `package.json` at the
  minimum the native TypeScript scripts need — that file is the only place the
  floor is written.
- Keep directly executed `.ts` files within Node's erasable TypeScript syntax; avoid enums, namespaces, parameter properties, decorators, or TypeScript features that require runtime transforms.
- Always invoke the Dioxus CLI by its absolute path `~/.cargo/bin/dx`; keep
  `~/.cargo/bin` first on `PATH` — see
  [README.md § Quick Start](../README.md#quick-start) for the Homebrew `dx`
  shadow fix.

### Linting (all JS/TS)

`npm run check` must pass for every `.ts`, `.tsx`, `.js`, `.mjs` and `.astro`
file — the harness, `scripts/` and the landing page alike. It runs `npm run lint`
(oxlint + `oxlint-tsgolint`, config in `.oxlintrc.json`) followed by
`npm run typecheck` (`tsc --noEmit`). `npm run lint:fix` applies mechanical lint
fixes only; it does not replace type checking.

- **Fix the code, never silence the rule.** A new `oxlint-disable` needs a
  one-line reason naming the requirement it protects, and it must be as narrow
  as the file/line allows. Blanket `allow`s in the config are not a fix.
- Type information comes from `tsgolint` (a Go implementation using
  `typescript-go`), so the lint needs no build step and works on the latest
  TypeScript. `typescript` is a dependency for that reason — do not pin it back.
- Categories enabled are `correctness`, `suspicious`, `pedantic` and `perf`.
  `style` and `restriction` are deliberately not enabled: they are opinionated
  formatting/feature-banning sets (`sort-keys`, `capitalized-comments`,
  `no-ternary`, `no-optional-chaining`, `no-async-await`) that contradict this
  codebase's conventions, and enabling them would mean hundreds of disables.
- `.astro` frontmatter is linted; unused-variable analysis is suppressed there on
  purpose, because a frontmatter binding may only be referenced from the
  template. `.astro` **type checking** is not available yet: `astro check`
  refuses TypeScript 7. Revisit when Astro supports it.
- Two rules are scoped off by the config's `overrides` (oxlint rejects comments
  in that file, so the reasons live here):
  - `typescript/prefer-readonly-parameter-types` for `test/**` and `scripts/**`.
    Device surfaces, run contexts, capability maps and operation lists are
    mutable handles whose mutation happens through methods; `Readonly<>` on those
    parameters would satisfy the rule without preventing a single write. It
    stays enabled for `landing/`.
  - `eslint/max-lines-per-function` for `test/scenarios/**`. A scenario's `run`
    is its linear script in step order and `ScenarioEntry` needs one entry point
    per scenario; splitting it would hide the sequence the file exists to show.
