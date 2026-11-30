// oxlint-disable max-lines, max-classes-per-file -- one file per surface: the harness keeps each device driver whole, and the DevTools client is part of this driver (a second file would split the adb→CDP seam it documents)
// Android surface — adb only: install/am start/logcat/screencap.
// One emulator hosts the peer(s); `am start` cannot set environment variables
// for the app it starts, so the harness seams travel as launch-intent extras
// (`--es po_e2e_<KEY> <value>`, stripped by src/platform/native_bridge.rs and
// read as the same names the environment uses) — nothing here types into the
// app (docs/device-testing.md § Harness seams).
//
// The debuggable WebView serves Chrome DevTools on
// `webview_devtools_remote_<pid>`; `queryDom()` forwards it over adb and
// reads the rendered DOM — the channel that distinguishes a working first
// screen from a frozen one (a screenshot cannot).
import { spawn } from 'node:child_process';
import { existsSync, mkdirSync, openSync, closeSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { exec, execBuffer } from '../lib/proc.ts';
import { readIdentityMarker, sleep, waitFor } from '../lib/wait.ts';
import { ensureBuilt, E2E_SEAM_FEATURE } from '../lib/build.ts';
import { surfaceShotPath } from '../lib/run.ts';
import type { Dict, SurfaceOptions } from '../lib/types.ts';

const DX = join(process.env.HOME ?? '', '.cargo', 'bin', 'dx');
const BUNDLE_ID = 'com.debanjanbasu.po';
// The repo's previous bundle id, from before the rename to `po`. It lingers
// on any AVD that was not wiped and holds a second copy of the app's data.
const OLD_BUNDLE_ID = 'com.debanjanbasu.oo';
// The launcher activity lives in the Dioxus-generated package, not the app
// id's package: `MainActivity.kt` declares `package dev.dioxus.main`, so the
// manifest names `dev.dioxus.main.MainActivity` under the `com.debanjanbasu.po`
// app id. `${BUNDLE_ID}/.MainActivity` does not exist.
const ACTIVITY = 'dev.dioxus.main.MainActivity';
const AVD = 'Medium_Phone';

/**
 * The rust target triple matching the attached device's ABI.
 *
 * `dx` pins `abiFilters` to the build triple, so an APK only installs on a
 * device of the same ABI. The CI runner is x64 (the only hosted fleet with
 * KVM), while this machine's own AVD is arm64 — so the triple cannot be a
 * constant. Read it from the device, and fall back to the host's own
 * architecture when no device is up yet (the AVD is about to be booted, and
 * it matches the host).
 */
async function androidTarget(): Promise<string> {
  const devices = await exec('adb', ['devices'], { timeoutMs: 30_000, allowFail: true });
  const attached = devices.stdout
    .split('\n')
    .filter((l) => l.endsWith('\tdevice'))
    .map((l) => l.split('\t')[0]);
  const serial = process.env.ANDROID_SERIAL ?? attached.find((l) => l.startsWith('emulator-')) ?? attached[0];
  if (serial !== undefined) {
    const abi = await exec('adb', ['-s', serial, 'shell', 'getprop', 'ro.product.cpu.abi'], {
      timeoutMs: 30_000,
      allowFail: true,
    });
    const name = abi.stdout.trim();
    if (name === 'x86_64') return 'x86_64-linux-android';
    if (name === 'arm64-v8a') return 'aarch64-linux-android';
    if (name !== '') throw new Error(`android device ${serial} reports an unsupported ABI: ${name}`);
  }
  return process.arch === 'arm64' ? 'aarch64-linux-android' : 'x86_64-linux-android';
}

/**
 * The APK to install.
 *
 * The **release** build is the one to use: `dx build --release` still emits a
 * gradle `debug` variant, but its `libmain.so` is stripped — 28 MB against
 * the debug build's 952 MB (uncompressed), which does not fit on the
 * emulator's /data alongside anything else.
 *
 * `dx` nests the gradle project one level deeper than a plain `dx build`
 * suggests (`android/app/app/...`), and the depth has changed between dx
 * versions — so look for the APK rather than hardcoding one layout, and fail
 * with the paths that were actually found.
 */
function apkPath(): string {
  const root = join(process.cwd(), 'target', 'dx', 'po');
  const candidates = [
    join(root, 'release', 'android', 'app', 'app', 'build', 'outputs', 'apk', 'debug', 'app-debug.apk'),
    join(root, 'release', 'android', 'app', 'build', 'outputs', 'apk', 'debug', 'app-debug.apk'),
    join(root, 'debug', 'android', 'app', 'app', 'build', 'outputs', 'apk', 'debug', 'app-debug.apk'),
    join(root, 'debug', 'android', 'app', 'build', 'outputs', 'apk', 'debug', 'app-debug.apk'),
  ];
  for (const candidate of candidates) {
    if (existsSync(candidate)) return candidate;
  }
  throw new Error(
    `Android APK not found. Looked in:\n${candidates.map((c) => `  ${c}`).join('\n')}\n` +
      'Run `dx build --release --features e2e-seams --platform android` first.',
  );
}

export async function create(
  runCtx: { dir: string; note(m: string): void; rel(p: string): string; mask(t: string): string },
  opts: SurfaceOptions,
): Promise<AndroidSurface> {
  const apk = apkPath();
  await ensureBuilt({
    artifact: apk,
    what: 'Android APK',
    note: runCtx.note.bind(runCtx),
    hint: 'check abiFilters vs emulator ABI',
    build: async () => {
      // Release profile: `dx build --release` still emits a gradle `debug`
      // variant (nothing in-repo configures release signing, so AGP would
      // emit app-release-unsigned.apk, which adb install rejects), but its
      // `libmain.so` is stripped — 28 MB against the debug build's 952 MB
      // uncompressed, which does not fit on the emulator's /data. The seam
      // feature compiles in either way, so the harness gets its seams
      // without signing infra.
      //
      // `dx` pins `abiFilters` to the build triple, so the APK only installs
      // on a device of the same ABI. Build for the device that is actually
      // attached — an arm64 AVD on an arm64 host and an x86_64 AVD on the
      // x64 CI runner are both real cases, and a mismatch fails the install
      // with a message that looks like a signing problem.
      const res = await exec(
        DX,
        ['build', '--release', '--features', E2E_SEAM_FEATURE, '--platform', 'android', '--target', await androidTarget()],
        { cwd: process.cwd(), timeoutMs: 2_400_000 },
      );
      if (res.code !== 0) throw new Error(`dx build android failed:\n${res.stderr}`);
    },
  });
  return new AndroidSurface(apk, opts, runCtx);
}

export class AndroidSurface {
  readonly name = 'android';
  // `env` is true: the seams travel in the launch intent's extras, which the
  // app reads as the same names the environment uses (src/config/e2e.rs).
  readonly caps = { env: true, deepLink: true };
  readonly build: Dict = {};
  private apk: string;
  private opts: SurfaceOptions;
  private runCtx: { dir: string; note(m: string): void; rel(p: string): string; mask(t: string): string };
  private serial?: string;
  private logcat: { lines: string[]; stop(): void; exited: Promise<void> } | null = null;
  // Whether *this* surface started the emulator. CI runs the catalog inside
  // `android-emulator-runner`, which owns its emulator; killing that one
  // would take away the job's device and force every later scenario to
  // spawn its own behind the action's back. Only an emulator this surface
  // started is this surface's to stop.
  private spawnedEmulator = false;
  // The one DevTools page target, connected over adb on demand (see
  // `queryDom`). `null` = not connected yet; a dropped socket goes back to
  // `null`, so the next read re-resolves the pid → socket → port path.
  private page: CdpPage | null = null;

  constructor(
    apk: string,
    opts: SurfaceOptions,
    runCtx: { dir: string; note(m: string): void; rel(p: string): string; mask(t: string): string },
  ) {
    this.apk = apk;
    this.opts = opts;
    this.runCtx = runCtx;
    this.build['apk'] = apk;
  }

  get peerIds(): string[] {
    return this.opts.peers;
  }

  /** `-s <serial>` once a device is resolved, so a second emulator is never hit. */
  private serialArgs(args: string[]): string[] {
    return this.serial === undefined ? args : ['-s', this.serial, ...args];
  }

  private adb(args: string[], timeoutMs = 120_000) {
    return exec('adb', this.serialArgs(args), { timeoutMs });
  }

  /**
   * Install the APK, retrying only the transient device states.
   *
   * A device that is up can still refuse an install transiently — the package
   * manager restarts, the adb transport drops a beat. Anything else
   * (insufficient storage, a signature clash) is a real failure, and
   * retrying it just delays the report.
   */
  private async installApk(): Promise<void> {
    const TRANSIENT_INSTALL =
      /waiting for device|device offline|device unauthorized|closed|broken pipe|error: device/iu;
    /* oxlint-disable no-await-in-loop -- install retries must run one at a time against the device */
    for (let attempt = 1; ; attempt += 1) {
      const install = await exec('adb', this.serialArgs(['install', '--no-streaming', this.apk]), {
        timeoutMs: 900_000,
        allowFail: true,
      });
      if (install.code === 0) return;
      const text = `${install.stdout}\n${install.stderr}`.trim();
      if (attempt >= 3 || !TRANSIENT_INSTALL.test(text)) {
        throw new Error(`adb install failed (exit ${install.code}, attempt ${attempt}):\n${text}`);
      }
      this.runCtx.note(`adb install attempt ${attempt} hit a transient device state; retrying`);
    }
    /* oxlint-enable no-await-in-loop */
  }

  // oxlint-disable-next-line max-lines-per-function -- boot/install readiness is one ordered sequence
  async setup(): Promise<void> {
    // Boot the AVD if no *live* emulator is attached.
    //
    // `adb devices` alone is not a liveness test: after teardown's
    // `adb emu kill`, adb keeps the serial listed as `device` for a while
    // even though the emulator is gone. Gating on that stale entry skips the
    // spawn and runs the scenario against a dead device — which surfaces as
    // an install/launch failure on one scenario and a fast "emulator is not
    // running" on the next, with no connection between them.
    //
    // The probe asks the emulator itself (`adb shell true`), not the host
    // process table: CI runs the catalog inside `android-emulator-runner`,
    // which owns its emulator, and a host-side check that disagrees with the
    // action's own view would make the harness spawn a second emulator behind
    // the action's back.
    const liveEmulator = await liveEmulatorSerial();
    if (liveEmulator === undefined) {
      this.runCtx.note(`no live emulator — booting ${AVD}`);
      await spawnEmulator(AVD, this.runCtx.dir);
      this.spawnedEmulator = true;
    }
    // Readiness is waited for on the device, not sampled from the host.
    //
    // `adb wait-for-device` blocks until adb has it; the two shell loops below
    // then block until the device itself reports the state we need. The
    // previous form was a host-side `getprop` every 3 s against a deadline:
    // it added up to 3 s of latency to every boot, and — because a restored
    // snapshot already answers `sys.boot_completed=1` — it could also pass
    // while the system was still coming up. The deadlines here are guards
    // against a wedged emulator, not the mechanism.
    await exec('adb', ['wait-for-device'], { timeoutMs: 300_000 });
    // Resolve the serial before either shell loop: they must run against the
    // one device this run owns, and a physical phone can be attached while the
    // AVD is used. `wait-for-device` itself takes no target.
    const serials = await this.adb(['devices'], 30_000);
    const attachedLines = serials.stdout.split('\n').filter((l) => l.endsWith('\tdevice'));
    // Same precedence adb itself uses, so the harness and adb cannot disagree:
    // ANDROID_SERIAL, else the emulator (this surface's documented target),
    // else the only attached device. Taking whichever line adb lists first
    // would point uninstall/install/force-stop at a plugged-in physical phone.
    //
    // Among the emulators, take the first that *answers* — adb can list a dead
    // one (a serial left behind by `adb emu kill`) alongside a live one, and
    // picking the dead one would send the whole scenario to a corpse.
    const emulatorSerials = attachedLines
      .filter((l) => l.startsWith('emulator-'))
      .map((l) => l.split('\t')[0]);
    const live = await firstLiveSerial(emulatorSerials);
    const chosen =
      process.env.ANDROID_SERIAL ??
      live ??
      attachedLines.find((l) => !l.startsWith('emulator-'))?.split('\t')[0] ??
      attachedLines[0]?.split('\t')[0];
    this.serial = chosen;
    if (this.serial === undefined) throw new Error(`no adb device attached:\n${serials.stdout}`);
    if (attachedLines.length > 1) {
      this.runCtx.note(`adb devices: ${attachedLines.length} attached — targeting ${this.serial}`);
    }
    this.build['serial'] = this.serial;
    // The device is not usable the moment `adb wait-for-device` returns: an
    // emulator spends the first ~40 s of its boot `offline`, and its adb
    // transport resets again while the system comes up. A shell command
    // issued in that window fails with "device offline" or "error: closed",
    // which is a transport state, not a boot failure — so retry the wait
    // until the device actually answers. One attempt was enough only when
    // the harness happened to attach after the boot window.
    await this.waitForBoot();
    // `sys.boot_completed` is not install-readiness. Ask the package manager
    // that actually serves the install (`pm path android` is the cheapest call
    // that only answers once it is up), and let the device decide when.
    await this.adb(['shell', 'until pm path android >/dev/null 2>&1; do sleep 1; done'], 300_000);
    // The release APK is ~45 MB; an upgrade install needs room for both
    // copies at once, and the emulator's /data cannot always hold them.
    // Uninstall first — the emulator keeps no state worth keeping between
    // runs, and the app's own data dir is isolated per run anyway (see
    // `launch`).
    //
    // The repo's previous bundle id (`…po` → `…oo`) is uninstalled too: it
    // survives every run on an AVD that was not wiped, and it holds a second
    // copy of the app's data on a 6 GB partition.
    await Promise.all(
      [BUNDLE_ID, OLD_BUNDLE_ID].map((pkg) => this.adb(['uninstall', pkg], 120_000).catch(() => {})),
    );

    // A device that is up can still refuse an install transiently — the
    // package manager restarts, the adb transport drops a beat. Retry only
    // those: anything else (insufficient storage, a signature clash) is a real
    // failure and retrying it just delays the report.
    await this.installApk();
    // Prime the LAN grant without a prompt (docs: pm grant). Without it the
    // activity blocks on the permission dialog and the app never starts.
    await this.adb(['shell', 'pm', 'grant', BUNDLE_ID, 'android.permission.ACCESS_LOCAL_NETWORK'], 30_000).catch(() => {});
  }

  /**
   * Wait until the device answers a shell and reports `sys.boot_completed=1`.
   *
   * The wait runs over one long-lived `adb shell` session, so it dies with
   * the transport whenever the emulator re-registers its serial mid-boot —
   * "device offline", "error: closed", "broken pipe". Those are transport
   * states, not boot failures: the device still comes up afterwards. Retry
   * the whole wait, because the loop has to be re-entered on the new
   * transport.
   */
  private async waitForBoot(): Promise<void> {
    const TRANSIENT_TRANSPORT =
      /device offline|device unauthorized|closed|broken pipe|error: device|not found|no devices\/emulators/iu;
    const deadline = Date.now() + 600_000;
    /* oxlint-disable no-await-in-loop -- each retry must reuse the new transport */
    for (let attempt = 1; ; attempt += 1) {
      const wait = await exec(
        'adb',
        this.serialArgs(['shell', 'while [ "$(getprop sys.boot_completed)" != "1" ]; do sleep 1; done']),
        { timeoutMs: 300_000, allowFail: true },
      );
      if (wait.code === 0) return;
      const text = `${wait.stdout}\n${wait.stderr}`.trim();
      // Only a transport reset is retryable. Anything else (the wait itself
      // timing out on a wedged emulator) is a real failure, and retrying it
      // just delays the report.
      if (!TRANSIENT_TRANSPORT.test(text)) {
        throw new Error(`android boot wait failed (exit ${wait.code}, attempt ${attempt}):\n${text}`);
      }
      // A transport reset is only worth retrying while the emulator is still
      // alive. When it has died — killed, or never started because its AVD
      // lock was left behind — no retry can succeed, and spinning to the
      // deadline hides a dead emulator behind ten minutes of "retrying".
      if ((await liveEmulatorSerial()) === undefined) {
        throw new Error(
          `the android emulator is not running (attempt ${attempt}, exit ${wait.code}) — it died or never started:\n${text}`,
        );
      }
      if (Date.now() >= deadline) {
        throw new Error(`android never finished booting (attempt ${attempt}, exit ${wait.code}):\n${text}`);
      }
      this.runCtx.note(`android boot wait attempt ${attempt} hit a transport reset; retrying`);
      // The transport needs a moment to re-register before the next shell.
      await sleep(2_000);
    }
    /* oxlint-enable no-await-in-loop */
  }

  /**
   * The Veilid data dir + namespace for this peer, unique per run.
   *
   * Derived from the run directory's timestamp, so each run gets a fresh
   * identity and a fresh (signed-out) app state.
   */
  private instanceName(peer: string): string {
    const stamp = this.runCtx.dir.split('/').pop() ?? '';
    const suffix = stamp.replace(/[^A-Za-z0-9]/gu, '').slice(-12);
    return `${peer}-${suffix}`;
  }

  async launch(peer: string, env: Dict): Promise<void> {
    // `am start` cannot set environment variables for the app it starts, so
    // the seams travel as intent extras: `--es po_e2e_<KEY> <value>`. The app
    // strips the `po_e2e_` prefix and reads the same names the environment
    // uses (src/config/e2e.rs, native/android/MainActivity.kt).
    //
    // The instance name is unique per run: the emulator keeps the app's data
    // between runs, and a remembered session would restore straight into the
    // signed-in home screen — the pairing form would never appear, and the
    // pairing link would be correctly refused.
    const seams: Dict = { PO_E2E: '1', PO_INSTANCE: this.instanceName(peer), ...env };
    const args = ['shell', 'am', 'start', '-n', `${BUNDLE_ID}/${ACTIVITY}`];
    for (const [key, value] of Object.entries(seams)) {
      if (!key.startsWith('PO_') || value === undefined || value === null) continue;
      args.push('--es', `po_e2e_${key}`, value);
    }
    await this.adb(args, 60_000);
    // A relaunch spawns a fresh reader. Stop the previous one first: each
    // `adb logcat` is its own daemon-side stream, and an un-stopped child
    // outlives the scenario — a 19-scenario catalog left 19 logcat daemons
    // running on the host after every suite had finished.
    this.stopLogcat();
    this.startLogcat();
  }

  /**
   * Force-stop the peer and relaunch it with the same seams — the app reads
   * them from the launch intent, so a relaunch needs them again.
   */
  async restart(peer: string, env: Dict): Promise<void> {
    await this.stop(peer);
    await this.launch(peer, env);
  }

  /**
   * Relaunch with a new set of seams.
   *
   * The native joiner needs the pairing PIN/password at launch time, and
   * Android reads them from the launch intent — so a relaunch carries the
   * new values, not the old ones.
   */
  async relaunch(peer: string, env: Dict): Promise<void> {
    await this.stop(peer);
    await this.launch(peer, env);
  }

  /**
   * The peer's own identity, from the app's marker channel (no DOM here).
   *
   * The `e2e` marker channel is on — the seams travel in the launch intent —
   * so `event=identity` reaches logcat like it does the other native surfaces.
   */
  identity(peer: string): Promise<{ username: string; dhtKey: string }> {
    return readIdentityMarker(this.name, peer, () => this.logs(peer), this.opts.timeoutMs);
  }

  /** Kill the logcat reader, if any. Idempotent, and never throws. */
  private stopLogcat(): void {
    this.logcat?.stop();
    this.logcat = null;
  }

  private startLogcat(): void {
    const lines: string[] = [];
    const child = spawn('adb', this.serialArgs(['logcat', '-v', 'time', 'RustStdoutStderr:D', '*:S']));
    child.stdout?.on('data', (chunk: Buffer) => {
      lines.push(chunk.toString('utf8'));
    });
    child.stderr?.on('data', (chunk: Buffer) => {
      lines.push(chunk.toString('utf8'));
    });
    // The reader dies if the harness process itself goes away: an orphaned
    // logcat is the leak this avoids, and Node detaching it would let it
    // outlive the run.
    const { promise: exited, resolve: exitedResolve } = Promise.withResolvers<void>();
    child.once('close', exitedResolve);
    this.logcat = {
      lines,
      stop: () => {
        // A SIGTERM that the reader ignores is still a leak. Escalate, and
        // let teardown await the exit rather than assuming the kill landed.
        child.kill('SIGTERM');
        const killer = setTimeout(() => {
          child.kill('SIGKILL');
        }, 3_000);
        killer.unref();
        child.once('close', () => {
          clearTimeout(killer);
        });
      },
      exited,
    };
  }

  async ready(peer: string): Promise<string> {
    // A 1 s probe cadence: a pid probe that fails is the device refusing, not a
    // race, so there is nothing to retry faster for.
    const pid = await waitFor(
      async () => {
        const out = await this.adb(['shell', 'pidof', BUNDLE_ID], 15_000).catch(() => null);
        return out && out.stdout.trim() !== '' ? out.stdout.trim() : null;
      },
      { label: `android/${peer} app pid (pidof ${BUNDLE_ID})`, timeoutMs: this.opts.timeoutMs, intervalMs: 1000 },
    );
    // A pid is not a first screen: on a cold-booted emulator it appears while
    // the splash is still painting and before the app's own stdout reaches
    // logcat, so a caller that reads a marker right after `ready` saw nothing
    // (two smoke runs, 2026-11-12T094622Z / T101111Z, both against a boot
    // screenshot). Wait for the app's own first output, like the other native
    // surfaces do — soft budget, caught rather than thrown, because the
    // scenario's own marker waits are what fail loudly.
    const seen = await waitFor(
      () => (/Network state: started=|event=/u.test(this.logs(peer)) ? true : null),
      { label: `android/${peer} first app output in logcat`, timeoutMs: this.opts.timeoutMs, intervalMs: 1000 },
    ).catch(() => null);
    // The screenshot is the first-screen evidence.
    await this.screenshot(peer, 'first-screen');
    return seen === null
      ? `app process running (pid ${pid}); no app output in logcat yet; screenshot captured`
      : `app process running (pid ${pid}); app output logged; screenshot captured`;
  }

  async openUrl(_peer: string, url: string): Promise<void> {
    await this.adb(['shell', 'am', 'start', '-a', 'android.intent.action.VIEW', '-d', url, BUNDLE_ID], 60_000);
  }

  async screenshot(peer: string, label: string): Promise<string | null> {
    const path = surfaceShotPath(this.runCtx.dir, 'android', peer, label);
    const png = await execBuffer('adb', this.serialArgs(['exec-out', 'screencap', '-p']), { timeoutMs: 60_000 });
    writeFileSync(path, png);
    return path;
  }

  logs(_peer: string): string {
    return this.logcat?.lines.join('') ?? '';
  }

  /**
   * What `selector` matched in the WebView's rendered DOM, or null.
   *
   * The WebView here is `debuggable` (gradle `debug` variant), so Android
   * exposes its DevTools socket — `webview_devtools_remote_<pid>`, one per
   * app process. This surface reaches it with nothing but adb:
   *
   * 1. `pidof` the app — the socket's name carries the pid, so a stale pid
   *    (force-stop + relaunch, `restart`/`relaunch`) names a socket that is
   *    gone, and the read re-resolves instead of answering from a corpse;
   * 2. `adb forward tcp:0 localabstract:<socket>` — port 0 makes adb print
   *    the host port it picked, so two surface instances (or a leftover
   *    forward) can never collide;
   * 3. `/json/list` → the `type: "page"` target → its `webSocketDebuggerUrl`;
   * 4. one `Runtime.evaluate` over that WebSocket.
   *
   * This is the channel the marker log cannot be: a permanently frozen
   * splash screenshots exactly like a working screen (the 2026-11-13 render
   * wedge: frame 1 painted, every later batch lost — nodes were created in
   * the page but never attached, and the app kept logging), while the DOM
   * read below distinguishes them. Node's own WebSocket client speaks the
   * protocol, so the harness needs no new dependency.
   */
  async queryDom(peer: string, selector: string): Promise<string | null> {
    // The probe returns a JSON *string*: by-value objects come back loosely
    // typed, and a string is narrowed on the host without any type assertion.
    // querySelectorAll is the count channel (0 = absent, the frozen case);
    // a hit reads back what it was so the run's evidence names the element.
    const expression = `(() => {
      const nodes = document.querySelectorAll(${JSON.stringify(selector)});
      const node = nodes[0];
      const probe = node === undefined
        ? { count: 0 }
        : {
            count: nodes.length,
            id: node.id ?? null,
            ariaLabel: node.getAttribute('aria-label'),
            text: (node.textContent ?? '').trim().slice(0, 80),
            connected: node.isConnected,
          };
      return JSON.stringify(probe);
    })()`;
    const result = await this.cdp(peer, expression);
    if (result.type !== 'string' || typeof result.value !== 'string') {
      throw new Error(
        `android/${peer}: Runtime.evaluate returned ${result.type} (${result.description ?? 'no description'}) for ${selector} — the WebView answered but not with the probe JSON`,
      );
    }
    const value = readDomProbe(JSON.parse(result.value));
    if (value === null) {
      throw new Error(
        `android/${peer}: DevTools probe for ${selector} returned unexpected JSON: ${result.value.slice(0, 200)}`,
      );
    }
    if (value.count === 0) return null;
    const parts = [
      value.id === null || value.id === '' ? null : `#${value.id}`,
      value.ariaLabel === null ? null : `[aria-label="${value.ariaLabel}"]`,
      value.text === '' ? null : JSON.stringify(value.text),
    ].filter((part) => part !== null);
    return parts.join(' ') || `count=${value.count}`;
  }

  /**
   * One CDP `Runtime.evaluate` against the app's WebView.
   *
   * The socket is re-resolved after a drop (force-stop + relaunch invalidate
   * the pid → socket → forward path), and the callers poll through
   * `queryDom`, where one iteration costs one `pidof`, one `forward` and one
   * HTTP GET — cheap enough to drive a readiness wait on.
   */
  private async cdp(peer: string, expression: string): Promise<CdpRemoteObject> {
    this.page ??= await this.connectPage(peer);
    try {
      return await this.page.evaluate(expression);
    } catch (err) {
      this.page = null;
      throw new Error(
        `android/${peer}: DevTools socket dropped before the read (${err instanceof Error ? err.message : String(err)})`,
        { cause: err },
      );
    }
  }

  /**
   * Resolve the pid → socket → forward → page WebSocket once, with the pid
   * resolved inside the readiness loop so the poll cannot answer from a
   * previous process: `waitFor` only treats a truthy return as done, so a
   * launch in flight (no pid, no socket yet) keeps the poll alive.
   */
  private async connectPage(peer: string): Promise<CdpPage> {
    const pid = await waitFor(
      async () => {
        const out = await this.adb(['shell', 'pidof', BUNDLE_ID], 15_000).catch(() => null);
        return out && out.stdout.trim() !== '' ? out.stdout.trim() : null;
      },
      { label: `android/${peer} app pid (pidof ${BUNDLE_ID})`, timeoutMs: this.opts.timeoutMs, intervalMs: 1000 },
    );
    const socket = `webview_devtools_remote_${pid}`;
    const port = await this.forwardDevtools(peer, socket);
    const target = await waitFor(() => pageTarget(port), {
      label: `android/${peer} webview DevTools page on :${port} (${socket})`,
      timeoutMs: this.opts.timeoutMs,
      intervalMs: 1000,
    });
    const page = await openPage(peer, target);
    this.runCtx.note(`android/${peer}: CDP over adb — ${socket} → 127.0.0.1:${port} (${target.title})`);
    return page;
  }

  /**
   * `adb forward tcp:0` for the DevTools socket, printing the host port it
   * picked so two instances can never collide, with any stale forward to the
   * same socket dropped first: a forward whose socket died after an earlier
   * call still lists as taken but serves nothing.
   */
  private async forwardDevtools(peer: string, socket: string): Promise<number> {
    const previous = await this.adb(['forward', '--list'], 15_000).catch(() => null);
    if (previous !== null) {
      const stale = previous.stdout
        .split('\n')
        .map((line) => line.trim().split(/\s+/u))
        .filter((parts) => parts.length === 3 && parts[0] === this.serial && parts[2] === `localabstract:${socket}`)
        .map((parts) => parts[1]);
      /* oxlint-disable no-await-in-loop -- adb forwards are removed one at a time, serially against the device */
      for (const local of stale) {
        await this.adb(['forward', '--remove', local], 15_000).catch(() => {});
      }
      /* oxlint-enable no-await-in-loop */
    }
    const forwarded = await exec('adb', this.serialArgs(['forward', 'tcp:0', `localabstract:${socket}`]), {
      timeoutMs: 30_000,
    });
    const port = Number.parseInt(forwarded.stdout.trim(), 10);
    if (!Number.isInteger(port) || port <= 0) {
      throw new Error(
        `android/${peer}: adb forward tcp:0 → ${socket} printed '${forwarded.stdout.trim()}' (${forwarded.stderr.trim()}), not a port`,
      );
    }
    this.build['devtoolsPort'] = String(port);
    return port;
  }

  async stop(_peer: string): Promise<void> {
    // The socket dies with the process: drop it before `force-stop` so a
    // relaunch re-resolves pid → socket → port instead of reading a corpse.
    this.page?.close();
    this.page = null;
    await this.adb(['shell', 'am', 'force-stop', BUNDLE_ID], 30_000).catch(() => {});
    // The app is gone; its logcat reader must not survive it either.
    this.stopLogcat();
  }

  async teardown(): Promise<void> {
    this.page?.close();
    this.page = null;
    // Await the reader's exit, not just the signal: an un-reaped `adb logcat`
    // keeps streaming after the run's evidence is written, and accumulates
    // one daemon per scenario on the host.
    const exited = this.logcat?.exited;
    this.stopLogcat();
    const { promise: waited, resolve: waitedResolve } = Promise.withResolvers<void>();
    const timer = setTimeout(waitedResolve, 4_000);
    await Promise.race([exited ?? Promise.resolve(), waited]);
    clearTimeout(timer);
    const dir = join(this.runCtx.dir, 'android');
    mkdirSync(dir, { recursive: true });
    writeFileSync(join(dir, 'logcat.log'), this.runCtx.mask(this.logs('a')));
    // Only stop an emulator this surface started. CI runs the catalog inside
    // `android-emulator-runner`, which owns its emulator; killing that one
    // would take the job's device away and leave every later scenario
    // without one.
    if (!this.spawnedEmulator) return;
    await this.adb(['emu', 'kill'], 30_000).catch(() => {});
    // `adb emu kill` asks the emulator to shut down; it does not wait for it.
    // The next scenario's setup then sees a half-dead emulator — still
    // listed by adb, already refusing commands — and fails against it.
    // Wait for the process to actually be gone before returning.
    await waitForEmulatorExit();
  }
}

// ── CDP over adb ─────────────────────────────────────────────────────────────
//
// The Android WebView is Chromium and, in this debuggable build, serves the
// DevTools protocol on a Unix-domain abstract socket. One `Runtime.evaluate`
// per read is the whole protocol this surface needs, so the client below is
// deliberately small: the page-level WebSocket from `/json/list`, requests
// numbered, responses matched by id. Node ships the WebSocket client (global
// since 22), so the harness adds no dependency.

/** One target from `GET /json/list` — only `type: "page"` is used here. */
interface CdpPageTarget {
  id: string;
  type: string;
  title: string;
  url: string;
  webSocketDebuggerUrl: string;
}

/** The `result`/`exceptionDetails` payload of a CDP response message. */
interface CdpRemoteObject {
  type: string;
  value?: unknown;
  description?: string;
}

/** What the in-page probe of `queryDom` reports for one selector. */
interface DomProbe {
  count: number;
  id: string | null;
  ariaLabel: string | null;
  text: string;
  connected: boolean;
}

/**
 * The `type: "page"` target behind a forward's port, or null while the
 * webview is still coming up. Narrowed with a runtime check, so the HTTP
 * response needs no type assertion.
 */
async function pageTarget(port: number): Promise<CdpPageTarget | null> {
  const res = await fetch(`http://127.0.0.1:${port}/json/list`).catch(() => null);
  if (res === null || !res.ok) return null;
  const list: unknown = await res.json().catch(() => null);
  if (!Array.isArray(list)) return null;
  // `Array.isArray` narrows to `any[]` here (unknown → array check), so name
  // the element type once; the guard below does the real narrowing per item.
  const targets = list as unknown[];
  const page = targets.find(
    (target): target is CdpPageTarget =>
      typeof target === 'object' &&
      target !== null &&
      'type' in target &&
      target.type === 'page' &&
      'webSocketDebuggerUrl' in target &&
      typeof target.webSocketDebuggerUrl === 'string',
  );
  return page ?? null;
}

/**
 * Open the page WebSocket and hand back the client. The open wait is
 * event-driven: the surface re-resolves on failure, so a refused socket
 * names its URL in the error and the caller's poll retries.
 */
async function openPage(peer: string, target: CdpPageTarget): Promise<CdpPage> {
  const ws = new WebSocket(target.webSocketDebuggerUrl);
  const { promise: opened, resolve: resolveOpen, reject: rejectOpen } = Promise.withResolvers<void>();
  ws.addEventListener('open', () => {
    resolveOpen();
  }, { once: true });
  ws.addEventListener('error', () => {
    rejectOpen(new Error(`open failed for ${target.webSocketDebuggerUrl}`));
  }, { once: true });
  try {
    await opened;
  } catch (err) {
    throw new Error(
      `android/${peer}: DevTools WebSocket refused (${err instanceof Error ? err.message : String(err)})`,
      { cause: err },
    );
  }
  return new CdpPage(peer, ws);
}

/** The DOM probe's value, narrowed at runtime — or null when it is not one. */
function readDomProbe(value: unknown): DomProbe | null {
  if (typeof value !== 'object' || value === null) return null;
  if ('count' in value && value.count === 0) {
    return { count: 0, id: null, ariaLabel: null, text: '', connected: false };
  }
  if (
    !('count' in value) || typeof value.count !== 'number' ||
    !('id' in value) || typeof value.id !== 'string' && value.id !== null ||
    !('ariaLabel' in value) || typeof value.ariaLabel !== 'string' && value.ariaLabel !== null ||
    !('text' in value) || typeof value.text !== 'string' ||
    !('connected' in value) || typeof value.connected !== 'boolean'
  ) {
    return null;
  }
  return {
    count: value.count,
    id: value.id,
    ariaLabel: value.ariaLabel,
    text: value.text,
    connected: value.connected,
  };
}

/**
 * One connected page-level DevTools socket.
 *
 * `evaluate` serialises its calls on a per-socket queue: CDP answers each
 * request by id, but interleaved sends would pair a caller's await with the
 * wrong response if the caller ever pipelined. The socket never retries — a
 * closed one re-throws and `AndroidSurface.cdp` reconnects from the pid.
 */
class CdpPage {
  private peer: string;
  private ws: WebSocket;
  private nextId = 1;
  private pending = new Map<number, (result: CdpRemoteObject) => void>();
  private closed: Promise<void>;

  constructor(peer: string, ws: WebSocket) {
    this.peer = peer;
    this.ws = ws;
    const { promise, resolve } = Promise.withResolvers<void>();
    this.closed = promise;
    // One close handler per socket: every pending call rejects through
    // `closed` (below), so this does not need the id table.
    ws.addEventListener('close', () => {
      resolve();
    }, { once: true });
    ws.addEventListener('error', () => {
      resolve();
    }, { once: true });
    ws.addEventListener('message', (event: MessageEvent) => {
      if (typeof event.data !== 'string') return;
      const message: unknown = JSON.parse(event.data);
      if (typeof message !== 'object' || message === null) return;
      if (!('id' in message) || !('result' in message)) return;
      const { id, result } = message;
      if (typeof id !== 'number' || typeof result !== 'object' || result === null) return;
      const settle = this.pending.get(id);
      if (typeof settle !== 'function') return;
      this.pending.delete(id);
      if ('exceptionDetails' in result && result.exceptionDetails !== undefined) {
        // The probe itself threw inside the page (a malformed selector): name
        // it — a read that cannot parse is a harness bug, not a null count.
        const detail = result.exceptionDetails;
        const cause =
          typeof detail === 'object' && detail !== null && 'exception' in detail &&
          typeof detail.exception === 'object' && detail.exception !== null && 'description' in detail.exception &&
          typeof detail.exception.description === 'string'
            ? detail.exception.description
            : undefined;
        const text = typeof detail === 'object' && detail !== null && 'text' in detail ? String(detail.text) : '';
        throw new Error(
          `${this.peer}: CDP evaluate failed in the page — ${text}${cause === undefined ? '' : `: ${cause}`}`,
        );
      }
      if (!('result' in result)) return;
      const remote = result.result;
      if (typeof remote !== 'object' || remote === null) return;
      if (!('type' in remote) || typeof remote.type !== 'string') return;
      settle({
        type: remote.type,
        value: 'value' in remote ? remote.value : undefined,
        description: 'description' in remote && typeof remote.description === 'string' ? remote.description : undefined,
      });
    });
  }

  /** One `Runtime.evaluate`, as a by-value object. */
  async evaluate(expression: string): Promise<CdpRemoteObject> {
    const id = this.nextId;
    this.nextId += 1;
    const { promise, resolve } = Promise.withResolvers<CdpRemoteObject>();
    this.pending.set(id, resolve);
    this.ws.send(
      JSON.stringify({
        id,
        method: 'Runtime.evaluate',
        params: { expression, returnByValue: true, awaitPromise: false },
      }),
    );
    const { promise: timedOut, resolve: fireTimeout } = Promise.withResolvers<void>();
    const timer = setTimeout(fireTimeout, 30_000);
    const raced = await Promise.race([
      promise.then((result) => ({ kind: 'result' as const, result })),
      this.closed.then(() => ({ kind: 'closed' as const })),
      timedOut.then(() => {
        return { kind: 'timeout' as const };
      }),
    ]).finally(() => {
      clearTimeout(timer);
    });
    this.pending.delete(id);
    if (raced.kind === 'closed') {
      throw new Error(`${this.peer}: DevTools socket closed before the response arrived`);
    }
    if (raced.kind === 'timeout') {
      // A hung evaluate must not hang the run: a WebView that accepts the
      // socket but never answers Runtime.evaluate, and never closes it,
      // would otherwise wait forever (CI run 46281620395: the CDP note
      // printed, then the job froze for its whole 240-minute budget). Close
      // the socket so the caller's reconnect path re-resolves pid → socket →
      // forward against a live page instead of this wedged one.
      this.close();
      throw new Error(`${this.peer}: DevTools Runtime.evaluate produced no response within 30s`);
    }
    return raced.result;
  }

  /** Drop the socket; idempotent, and safe to call after the peer died. */
  close(): void {
    try {
      this.ws.close();
    } catch {
      // Already closed mid-relaunch — nothing to unwind.
    }
  }
}

async function spawnEmulator(name: string, runDir: string): Promise<void> {
  const emu = join(process.env.ANDROID_HOME ?? join(process.env.HOME ?? '', 'Library/Android/sdk'), 'emulator', 'emulator');
  if ((await liveEmulatorSerial()) === undefined) clearStaleEmulatorState(name);
  // `-no-snapshot`: a restored snapshot already carries
  // `sys.boot_completed=1`, so readiness probes pass while the package manager
  // is still coming up — that is what let `adb install` race the device and
  // fail with "waiting for device". A cold boot costs ~40 s and is the only
  // state the harness can reason about; the emulator holds nothing worth
  // keeping between runs (its app data is per-run, see `launch`).
  //
  // The emulator's own output goes to a run-dir log rather than `ignore`:
  // with stdout discarded, a launch that refuses to start (a stale AVD lock,
  // a missing image) fails with nothing but "no device appeared", and the
  // real reason is in a log nobody can read.
  const logPath = join(runDir, 'emulator.log');
  const log = openSync(logPath, 'a');
  try {
    spawn(
      emu,
      ['-avd', name, '-no-window', '-no-snapshot', '-gpu', 'swiftshader_indirect', '-noaudio', '-no-boot-anim', '-camera-back', 'none'],
      { detached: true, stdio: ['ignore', log, log] },
    ).unref();
  } finally {
    closeSync(log);
  }
}

/**
 * Drop the state a killed emulator leaves behind.
 *
 * The AVD's `multiinstance.lock` file is what a killed emulator leaves: it
 * makes the next launch refuse to start ("already in use") — so no device
 * ever appears and the boot wait has nothing to talk to. The lock holds no
 * live state; it is a file the emulator creates and removes around its
 * lifetime.
 *
 * The stale *adb listing* is handled elsewhere — the serial is resolved by
 * probing which device actually answers, so a dead serial sitting in the
 * listing no longer steals the fresh emulator's port. The adb server is
 * deliberately left alone: CI runs the catalog inside
 * `android-emulator-runner`, which owns its adb server, and restarting it
 * there breaks the emulator the action is holding.
 *
 * Only safe when no emulator process is alive, which the caller checks.
 */
function clearStaleEmulatorState(name: string): void {
  for (const lock of [
    join(process.env.HOME ?? '', '.android', 'avd', `${name}.avd`, 'multiinstance.lock'),
    join(process.env.ANDROID_HOME ?? join(process.env.HOME ?? '', 'Library/Android/sdk'), `avd/${name}.avd`, 'multiinstance.lock'),
  ]) {
    try {
      rmSync(lock, { force: true });
    } catch {
      // A lock we cannot remove is the emulator's problem to report.
    }
  }
}

/**
 * The serial of a live emulator, or `undefined` when there is none.
 *
 * "Live" means the device answers a shell command — not merely that adb
 * lists it. After an `adb emu kill`, adb keeps the serial listed as `device`
 * for a while even though the emulator is gone; asking the device itself is
 * the only way to tell the two apart.
 */
async function liveEmulatorSerial(): Promise<string | undefined> {
  const devices = await exec('adb', ['devices'], { timeoutMs: 30_000, allowFail: true });
  const candidates = devices.stdout
    .split('\n')
    .filter((l) => l.endsWith('\tdevice'))
    .map((l) => l.split('\t')[0])
    .filter((s) => s.startsWith('emulator-'));
  return firstLiveSerial(candidates);
}

/**
 * The first of `serials` that answers a shell command.
 *
 * adb can list a dead device alongside a live one; only the live one answers.
 */
async function firstLiveSerial(serials: string[]): Promise<string | undefined> {
  const probes = await Promise.all(
    serials.map(async (serial) => {
      const probe = await exec('adb', ['-s', serial, 'shell', 'true'], { timeoutMs: 20_000, allowFail: true });
      return probe.code === 0 ? serial : undefined;
    }),
  );
  return probes.find((s) => s !== undefined);
}

/**
 * Wait for the emulator process to exit.
 *
 * `adb emu kill` asks the emulator to shut down; it does not wait for it. The
 * next scenario's setup then sees a half-dead emulator — still listed by adb,
 * already refusing commands — and fails against it.
 */
async function waitForEmulatorExit(): Promise<void> {
  /* oxlint-disable no-await-in-loop -- a poll must observe each state in turn */
  for (let i = 0; i < 60; i += 1) {
    if ((await liveEmulatorSerial()) === undefined) return;
    await sleep(500);
  }
  /* oxlint-enable no-await-in-loop */
}
