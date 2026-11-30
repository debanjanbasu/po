# `e2e.yml` — status and what to fix before it gates PRs

`e2e.yml` runs the tandem harness ([docs/device-testing.md](../../docs/device-testing.md),
[test/README.md](../../test/README.md)) on GitHub-hosted runners. The harness itself is
verified locally; the runner configurations are being brought up by manual dispatch
(`workflow_dispatch` only, on purpose: macOS minutes bill at $0.062/min on this private
repo — Linux x64 $0.006, Linux arm64 $0.005).

**Exact PR-gate criterion:** `web` becomes eligible only after **two consecutive green
`main` runs**, meaning two consecutive completed `workflow_dispatch` runs of `e2e.yml` on
the `main` branch in which the `Web tandem (ARM64)` job succeeds. A failed or cancelled
`web` job in a `main` run resets the count to zero; local runs and runs on other branches
do not count. Only after those two runs should the workflow add a `pull_request` trigger
and the branch protection rule require `Web tandem (ARM64)`. The `web` job has no
`continue-on-error`, so its failure will fail that future PR gate. There is deliberately
no `pull_request` trigger yet; `apple` and `android` remain non-gating.

## Fixed on the runner

Each of these cost a full dispatch to find, and each failed all three jobs at once:

| Symptom | Cause | Fix |
|---|---|---|
| `dx: command not found` (exit 127) after a successful 12m49s `cargo install` | `$GITHUB_PATH` only affects **later** steps, and `dx` was invoked bare in the same step that installed it | `scripts/ci-setup-dx.sh` resolves it by path, asserts it reports the locked revision, and is the one copy all three jobs call |
| `Path …/assets/tailwind.css not found` during `dx build` | `src/main.rs` embeds that file via `asset!`, and it is generated (gitignored), so a fresh checkout has none. `quality.yml` had a `stylesheet` job; `e2e.yml` had none | `.github/workflows/stylesheet.yml` is now a reusable workflow both call, and each dependent job keeps its `needs:` + download step |
| apple job: `wasm32-unknown-unknown` build failure | it builds the **web anchor**, but only the two Apple triples were installed | added `--target wasm32-unknown-unknown` |

**Why the first two are single-sourced now.** Each of those mistakes existed in three
places (dx) or two (stylesheet), so each had to be found and fixed once per copy — the
first symptom above was fixed three times in one sitting. A correction applied to one
copy and not the others is invisible until that job fails in turn.

## Verified locally (2026-11-01)

| Run | Result |
|---|---|
| `node test/run.ts --scenario S1 --surfaces web,macos,ios-sim` | PASS |
| `node test/run.ts --scenario S1 --surfaces web,ios-sim` | PASS |
| `node test/run.ts --scenario S1 --surfaces web` | PASS |
| `node test/run.ts --scenario smoke --surfaces web,macos,ios-sim` | PASS |

## Verified on the runners (2026-11-07)

`Tandem e2e` run [42418495166](https://github.com/debanjanbasu/po/actions/runs/42418495166)
finished **success**, the first time any of these configurations ran:

| Job | Result |
|---|---|
| `stylesheet` | success |
| `web` | success — **all 14 scenarios pass** (799 s of scenario time) |
| `apple` | success — `S1` (199 s) on `web` + `macos` + `ios-sim`. Only the first two surfaces **pair**: `S1` drives `surfaces[0]` as the anchor and `surfaces[1]` as its one joiner, so the simulator was launched and then idled (see test/README.md § one joiner per run). The pairing that this run actually proves is web ↔ macOS |
| `android` | failure — it was still the x86_64 job; see the arm64 rewrite below |

The four defects that had to be fixed to get there, in the order they surfaced, are in
[Fixed on the runner](#fixed-on-the-runner) — each one failed **all three** jobs, so each
cost a dispatch. (A fifth, a missing build-time pepper that signup derived its keys from,
has since been removed entirely: key derivation no longer needs any build-time secret.)

**Android is the one job still unverified in CI.** It now runs on an x86_64 runner and
image (see below); the local surface is exercised on this machine's own arm64 AVD.

### Android on x86_64

**The job runs on `ubuntu-latest` (x64), because that is the only hosted fleet with
KVM.** GitHub's hosted arm64 runners never expose `/dev/kvm` at all — it is a
host/hypervisor limitation, not an image gap:

> the ARM64 hosted fleet doesn't surface a nested KVM device — so it never appears in the
> VM (or in a container on it) … nested virtualization isn't officially supported on
> GitHub-hosted runners in general

— [actions/runner-images#14062](https://github.com/actions/runner-images/issues/14062),
closed *not planned* 2026-08-20. Two consequences follow, and both invalidate the
"just retarget at an earlier LTS arm64 image" workaround this file used to recommend:

* No arm64 image can help — the device is absent on every arm64 image, not just one.
* x64 cannot accelerate an arm64 guest either: KVM only accelerates a same-architecture
  guest, so `qemu-system-aarch64` on x64 falls back to TCG emulation.

So the job is x86_64 end to end: `dx` pins `abiFilters` to the build triple, so the APK
is built with `--target x86_64-linux-android` to match the x86_64 AVD, and the harness
reads the attached device's ABI (`ro.product.cpu.abi`) when it has to build the APK
itself, so its fallback build can never mismatch the device. `google_apis_ps16k` is the
non-Play-Store image for API 37.2 — Play **services** are what the QR scanner needs
(`GmsBarcodeScanning`'s implementation lives in GMS), while the Play **Store** app is only
needed for install-time module download. The `ps16k` (16 KB page size) family is what
this machine's own AVD runs, so local and CI stay comparable; switch to
`google_apis_playstore_ps16k` only if a scenario ever exercises Play itself (in-app
updates, install-time module download).

The job still checks for `/dev/kvm` up front rather than degrading to full QEMU
emulation, which would fail on timeouts that look like app bugs.

The Android job uses one emulator for two serial, disjoint partitions from the
registry-derived catalog: `smoke` runs alone as the fail-fast partition, then every other
scenario runs once in the remaining partition. A smoke failure skips the remainder; the
remaining partition collects its scenario failures before failing the job. There are no
parallel emulators or duplicated scenario runs.

### Seven traps the x86_64 move exposed

**The `dx` CLI cache key needs the architecture, not just the OS.** The three jobs run on
three architectures (ARM64 web, Apple silicon, x86_64 android). The cache key was
`dx-${{ runner.os }}-…`, so the web job's ARM64 `dx` binary was restored into the x86_64
android job and died with `cannot execute binary file: Exec format error` — the job
failed *before the emulator ever started*, which reads like an Android problem and is
not one. The key now folds in `runner.arch`, and `scripts/ci-setup-dx.sh` guards its
version probe, so a foreign-architecture binary is reported and reinstalled instead of
killing the step under `set -e`.

**Maven Central rate-limits the shared runner IPs.** The first cold x86_64 run fetched
the whole Gradle dependency tree from scratch and got 33 HTTP 429 "Too Many Requests",
which Gradle reports as `Repository Google is disabled due to earlier error below` and
then fails the build on. That is a transient condition of GitHub's shared IP, not a
defect in the project, so the job now caches the Gradle tree (`gradle/actions/setup-gradle`)
and retries the APK build with a backoff.

**The catalog script is one line, and it lives in a file.** `android-emulator-runner`
splits its `script:` input into one `sh -c` call per **line** (its own `parseScript`),
so a multi-line shell block there is shredded into fragments: a `|| {` on one line and
its `}` on another become two independent commands, and the job dies with
`Syntax error: end of file unexpected (expecting "}")` — after the emulator booted and
the APK was built, but before it ran a single scenario. The web job's copy of the same
loop is a `run:` step, which GitHub runs as one bash script, so it was unaffected and
the trap stayed invisible until the android job ran it.

So the android job's `script:` is one line, `bash scripts/ci-android-catalog.sh`, and
the logic lives in that file — which is also where it can be tested. The script is
POSIX shell, because the action runs it with `/usr/bin/sh` (dash), where a bash
herestring (`<<<`) is parsed as a here-document and swallows the rest of the script.

Two details in it are load-bearing:

* A temp file and a redirect, not a pipe: POSIX shells do not propagate a subshell's
  variable assignments back to the parent, so `printf … | while …` would leave the
  failed-scenario list empty and the job would pass *with* failures in it.
* `ANDROID_SERIAL` is set by the action to the emulator it owns, so the harness
  targets that emulator instead of spawning one behind the action's back.

The script is checked under dash for all four paths — a mid-catalog failure, smoke
failure skipping the remainder, all-pass, and an empty catalog.

**The android job needs the npm packages, but not a browser.** `test/run.ts` loads
*every* surface module — `./surfaces/web.ts` alongside the android one — and
`web.ts` statically imports `playwright`. Without the package on the module path the
import throws `ERR_MODULE_NOT_FOUND`, the catalog never lists, and the job dies before
it runs a single scenario. So the android job runs `npm ci`.

What it does *not* need is `playwright install`: importing Playwright does not require
the browser binary (only launching Chromium does), and the android job never launches
one. The `npx playwright install --with-deps chromium` line stays in the web and apple
jobs, which do launch a browser.

**The cache save needs its own step.** GitHub skips the restore step's post-action when
the job fails early — verified in two failed run logs, where neither `Post Restore the
locked Dioxus CLI` nor `Post Cache Cargo build artifacts` ever ran. So a job that failed
downstream never cached the CLI it had just built, and every run rebuilt it from scratch
(~10 min each). The three tandem jobs now save it explicitly with `actions/cache/save`,
keyed exactly as the restore, right after the build step. `if: success()` rather than
`always()`: a *failed* build must not publish a cache. When both the explicit save and
the restore's post-action try the same key, the action logs a benign race warning and
skips — it does not fail the job.

**The CDP evaluate wait needs a timeout.** Run
[46281620395](https://github.com/debanjanbasu/po/actions/runs/46281620395) froze for the
job's whole 240-minute budget. Its log shows the CDP note
(`webview_devtools_remote_2610 → 127.0.0.1:36357 ()`) and then 3.5 hours of silence: a
WebView that accepted the DevTools WebSocket but never answered `Runtime.evaluate`, and
never closed it. `CdpPage.evaluate` raced only the response against the socket's
close/error events, so that case awaited forever. The race now includes a 30 s timeout;
on expiry the socket is closed and an error is thrown, which drops `this.page` so the
next read re-resolves pid → socket → forward against a live page. Verified against a
local server that accepts the WebSocket and never answers.

**A catalog scenario needs its own wall-clock bound too.** The same run spent those
hours in one scenario, and the job's only report was "cancelled" at its timeout — no
naming of which scenario hung. Each catalog invocation now runs under `timeout 600`
(10 min: above the slowest observed scenario, far below the job budget), so a hang
surfaces as a named failure in the failed-scenario list instead of an anonymous job
timeout.

## Verified locally (2026-11-08) — the web catalog

The `web` job's catalog is the registry's, one process per scenario: its step asks the
harness which scenarios a web run carries (`node test/run.ts --list --names --surfaces
web`) instead of restating them, so `test/scenarios/registry.ts` is the one file that
declares the catalog, and a scenario added there is swept with no workflow edit. A
native-only scenario drops out of that list; `--list` names what each remaining one still
cannot cover.

On 2026-11-08 the whole catalog registered at that date passed here, and the scenarios
registered since (`S14`–`S17`) have each passed locally too — `test/runs/` holds the
evidence for both.

That is the only surface with no hardware dependency, which is why it carries the whole
catalog: the scenarios that need a second real device, a camera, or an OS prompt still
record a SKIP rather than a result.

The anchor is always the **web** surface: it is the only one with a DOM to type the
account password into. `macos`, `ios-sim` and `ios-device` are joiners, which take the
pairing payload, PIN and password from their launch environment (`PO_E2E_PAIR_*`).

### The native catalogs, locally (2026-11-29)

All four native surfaces ran the full 19-scenario registry catalog on this machine:

| Surface | Result | The two that do not pass, and why |
|---|---|---|
| `macos` | 18/19 | `S1` alone cannot run — see below |
| `ios-sim` | 18/19 | `S1` alone cannot run — see below |
| `android` | 17/19 | `S1` alone cannot run; `S18` cannot run — see below |
| `ios-device` | 18/19 | `S1` alone cannot run — see below |

**`S1` needs the web surface as its anchor.** Pairing requires an account password to be
typed into the share screen, and only the web surface has a DOM to type it into; the
native drivers have no typing channel. So `S1` is a *web-anchored* scenario, run as
`node test/run.ts --scenario S1 --surfaces web,macos` (and the same for `ios-sim` and
`ios-device`) — one joiner per run (test/README.md § one joiner per run). Run alone, it
fails with "the anchor must sign in and type its account password on the share screen".
Those anchored runs pass: `web,macos` and `web,ios-sim` are both green.

**`S18` cannot run on the Android emulator.** The AVD is NAT'd (`10.0.2.x`), so its
interface is not a private address of the host's LAN and the LocalNetwork routing domain
never becomes ready — the marker reports `local_network_ready=false … peers=64` against
a fully bootstrapped node. The docs already call this out: *"Android emulator — the AVD
is NAT'd (10.0.2.x) … expect the **internet path**, and treat any local verdict as
meaningless"* (docs/device-testing.md § Local network). The scenario is unchanged; it
is asserted on the surfaces that can answer it.

## Per job

| Job | Runner | State | What to fix before trusting it |
|---|---|---|---|
| `web` | ARM64 Ubuntu (see the workflow) | green on the runner — run [46281620395](https://github.com/debanjanbasu/po/actions/runs/46281620395), 2026-11-29: all 18 web scenarios passed, 0 failed — and green on [46243446159](https://github.com/debanjanbasu/po/actions/runs/46243446159) the same day, plus locally | Nothing in the job itself. Before it gates PRs it must meet the exact criterion above: two consecutive `workflow_dispatch` runs on `main` with this job green |
| `apple` | ARM64 macOS/Xcode image (see the workflow) | the pairing scenario is green on the runner for `S1` on `web` + `macos` and on `web` + `ios-sim` — run [46281620395](https://github.com/debanjanbasu/po/actions/runs/46281620395), 2026-11-29: "S1 OK on web(anchor)+macos(joiner)" and "S1 OK on web(anchor)+ios-sim(joiner)", both PASS; the same pairing was green on [46243446159](https://github.com/debanjanbasu/po/actions/runs/46243446159) the same day | The only failing step is the `S18` LAN-locality one: it does not survive a windowless runner — see the note under [Per job](#per-job). `simctl openurl` has been seen to hang its full 30 s timeout on the runner and die with an empty stderr (run [46266584552](https://github.com/debanjanbasu/po/actions/runs/46266584552), 2026-11-29 — while the app it targeted was healthy and had logged `app_started` 36 s before); the surface now retries the one-shot call once, and the pairing passed with it |
| `android` | x86_64 Ubuntu (see the workflow) | the local surface passes the full 19-scenario registry catalog on this machine's arm64 AVD (17/19 — `S1` and `S18` cannot run there, see above). On CI the job runs the **whole 19-scenario catalog** on the x86_64 AVD — run [46325718407](https://github.com/debanjanbasu/po/actions/runs/46325718407), 2026-11-29: 17 pass, and the two failures are the same documented ones (`S1` needs a web anchor; `S18` cannot survive a windowless runner). The catalog completes in **~4 minutes** | The job is `continue-on-error` while it is being trusted. Its own remaining gap is that it runs the catalog with **no web anchor**, so `S1` cannot pass there — the pairing scenario is asserted by the `apple` job on `web,macos` and `web,ios-sim`, which have the web anchor it needs |

### `S18` does not survive a windowless runner

`S18` (LAN locality) is the one scenario whose precondition the CI runner does not meet.
It asserts `local_network_ready=true`, which the app only reports once its node has a
peer table — the `net_locality` marker is emitted from a `Network` update, and the
seam emits nothing at all until the first one arrives
(`src/veilid/core/updates.rs` § `emit`).

On the runner the node never reached its bootstrap peers, so no `Network` update
arrived, so no marker was emitted, so the wait timed out after 120 s:

```
[09:54:32] FAILED: timeout after 120000ms waiting for local-network routing domain ready
```

On this machine the same scenario passes in under 4 s and the marker shows the peer
table filling in and the local-network domain becoming ready:

```
event="net_locality" local_network_ready=false public_internet_ready=false peers=0 local_peers=0
event="net_locality" local_network_ready=false public_internet_ready=false peers=2 local_peers=0
event="net_locality" local_network_ready=true  public_internet_ready=false peers=2 local_peers=0
```

So this is the runner's network, not the app: the macOS build never even logged an
`e2e:` event. The `apple` job stays `continue-on-error` for this reason — it is the one
step in that job whose precondition a windowless runner cannot satisfy, and it is
asserted locally instead. The scenario is unchanged; nothing about it is weakened for
CI.

## Known-bad commands that were fixed

* `node test/run.ts --scenario S1 --surfaces macos,ios-sim` — neither surface can sign
  in as the anchor. The web surface is the anchor.
* `dx build --platform ios --device` — selects the device triple and then demands an
  Xcode-managed signing identity this repo deliberately does not use (xtool is the
  signer). Use `--target aarch64-apple-ios-sim` for the simulator, and the
  `ios-device` surface for real hardware.

## A trap worth knowing

`otool -l` on a **simulator** binary reports `platform 7`, which reads like a device
build at a glance. It is not: `PLATFORM_IOSSIMULATOR` is 7, `PLATFORM_IOS` is 2. Use
`vtool -show-build` (it prints `platform IOSSIMULATOR`) when checking which one you have.

## The physical iPhone is not a CI surface

`ios-device` needs a signed build and a real phone, and the install step needs USB —
xtool reaches devices through usbmuxd, and macOS 15+'s usbmuxd has no lockdown
pair-record store, so a Wi-Fi-only install is not possible. No hosted runner has
either. The `apple` job covers the simulator instead; the phone stays a local
release gate (docs/device-testing.md § "iPhone: USB for the install, Wi-Fi for the run").
