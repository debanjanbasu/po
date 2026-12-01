// S21 — LAN locality across a real pairing: do two native devices of ONE
// account, paired from one web anchor, ever end up with a direct LAN flow?
//
// S18 asserts a lone node can reach its own LocalNetwork routing domain. This
// scenario asks the harder question the docs leave unverified (docs/
// device-testing.md § "Does same network mean the peers find each other?"):
// once two Apple-surface devices of one account are paired and syncing, do
// their `net_locality` markers ever name each other on a LAN address?
//
// The premise under test: Veilid's LocalNetwork domain is address-based, and a
// peer's LocalNetwork peer info only reaches us over a connection in that
// domain. Whether two same-LAN devices of one account ever form that
// connection (signal fan-out rides public-internet private routes, so it is
// NOT given) is exactly what this scenario measures — on real hardware, where
// both surfaces share one Wi-Fi.
//
// The verdict is RECORDED, not asserted: a `local_peers=0` is an observation
// (S18's rule), because a zero means "no LAN flow formed during the run",
// which may be correct Veilid behavior on this network shape rather than a
// defect. The evidence the verdict lands in — run.log, result.json timeline —
// is what answers the question; a hard assert would make the scenario flaky
// for reasons Veilid owns, not the app.

import type { RunContext } from '../lib/run.ts';
import type { Surface } from '../lib/types.ts';
import {
  BUDGET,
  PASSWORD,
  assertDhtReady,
  joinPairedDevice,
  recordIdentity,
  recordObservation,
  waitMarkerField,
} from './support.ts';
import { sleep, waitForSignal } from '../lib/wait.ts';

export const name = 'S21';
export const description =
  'LAN locality across a pairing: two native joiners (same Wi-Fi) of one web-anchored account, then each native peer reports its observed LAN peers';

const MARKER = 'net_locality';

export async function run(ctx: RunContext, surfaces: Surface[]): Promise<void> {
  if (surfaces.length < 2) throw new Error('S21 needs an anchor and at least one native joiner');
  const anchor = surfaces[0];
  const native = surfaces.slice(1).filter((s) => s.name !== 'web');
  if (native.length === 0) {
    ctx.note('S21: no native joiner in the surface list — a web joiner shares the host stack and proves nothing about LAN; nothing to run');
    return;
  }
  const anchorPeer = anchor.peerIds[0];
  if (!anchorPeer) throw new Error('S21: anchor surface hosts no peer');
  const username = 'e2e-s21-account';

  // ── 1. Anchor: sign in and open the share screen once ───────────────────
  const signIn = anchor.signIn?.bind(anchor);
  const openShareScreen = anchor.openShareScreen?.bind(anchor);
  const readShare = anchor.readShare?.bind(anchor);
  if (!signIn || !openShareScreen || !readShare) {
    throw new Error(
      `S21: ${anchor.name} cannot sign in and open the share screen ` +
        `(signIn=${Boolean(signIn)} openShareScreen=${Boolean(openShareScreen)} readShare=${Boolean(readShare)})`,
    );
  }
  await signIn(anchorPeer, username, PASSWORD, BUDGET);
  await openShareScreen(anchorPeer, PASSWORD, BUDGET);
  const share = await readShare(anchorPeer, BUDGET);
  ctx.record({
    surface: anchor.name,
    peer: anchorPeer,
    kind: 'log',
    label: 'pairing share (one payload, two joiners)',
    line: ctx.mask(`pin=${share.pin} deep_link=${share.deepLink}`),
  });
  await recordIdentity(ctx, { surface: anchor, peer: anchorPeer });

  // ── 2. Pair each native joiner from the SAME share, serially ────────────
  // One run per joiner is the harness's own rule for two *different* joiners
  // (test/README.md § one joiner per run) — but that rule is about the S1
  // anchor flow, not a harness limit: `joinPairedDevice` drives each surface
  // independently, and the surfaces come up one at a time (test/run.ts
  // setupSurfaces). Serial joins in one run keep one evidence bundle and one
  // `net_locality` timeline per device, which is what the verdict reads.
  const joined: { surface: Surface; peer: string }[] = [];
  for (const surface of native) {
    const peer = surface.peerIds[0];
    if (!peer) continue;
    // oxlint-disable no-await-in-loop -- peers share one device/context, so launches and joins are serial (test/README.md)
    const joiner = { surface, peer };
    await joinPairedDevice(ctx, joiner, share, PASSWORD, BUDGET);
    // The joining path is the only one that emits `dht_ready`; assert the gate
    // on each joiner so a lapsed wait names itself (support.ts).
    await assertDhtReady(ctx, joiner, BUDGET);
    await waitForSignal(ctx, surface, peer, { label: 'pairing complete (joiner)', marker: 'paired' }, BUDGET);
    // No `recordIdentity` on the joiner: `event=identity` is emitted only by
    // the add-contact dialog's render (src/components/features/chat/
    // add_contact.rs § share_data), which needs a DOM a native surface lacks
    // — the same reason S1/S17 never record identity on their native peers.
    // oxlint-enable no-await-in-loop
    joined.push(joiner);
  }
  if (joined.length === 0) throw new Error('S21: no native joiner could be paired');

  // ── 3. Let the account converge: both devices now hold the same account ──
  // The route heartbeat (45 s) and the sync queue's sibling nudges need wall
  // time to cross before a direct flow, if one forms at all. One full
  // heartbeat plus margin, bounded by the marker reads below anyway.
  await sleep(50_000);

  // ── 4. The verdict per native peer ──────────────────────────────────────
  // `local_network_ready=true` first (the node can see its own LAN — the S18
  // assertion), then the OBSERVED LAN-peer count as a recorded observation.
  for (const { surface, peer } of joined) {
    // oxlint-disable-next-line no-await-in-loop -- peers share one device, so locality reads are serial like their launches
    await waitMarkerField(
      ctx,
      { surface, peer },
      MARKER,
      'local_network_ready',
      'true',
      'local-network routing domain ready (joiner)',
      BUDGET,
    );
    const line = lastNetLocality(surface, peer);
    const localPeers = line?.match(/local_peers=(\d+)/u)?.[1];
    const peers = line?.match(/ peers=(\d+)/u)?.[1];
    if (localPeers === undefined) {
      recordObservation(
        ctx,
        { surface, peer },
        'observed LAN peers after pairing',
        `no ${MARKER} line with peers yet (locality seam silent)`,
      );
      continue;
    }
    const lanFlow = localPeers !== '0';
    recordObservation(
      ctx,
      { surface, peer },
      'observed LAN peers after pairing',
      `${peers ?? '?'} recently-accessed peer(s), ${localPeers} on a LAN address — ` +
        (lanFlow
          ? 'a DIRECT LAN FLOW formed between paired devices'
          : 'no LAN flow formed during this run (an observation, not a failure)'),
    );
    ctx.note(
      `${surface.name}/${peer}: local_peers=${localPeers} peers=${peers ?? '?'}` +
        (lanFlow ? ' — LAN DIRECT FLOW confirmed' : ''),
    );
  }
}

/** The newest `event=net_locality` line on a peer's log, if any. */
function lastNetLocality(surface: Surface, peer: string): string | undefined {
  const lines = surface.logs(peer).split('\n').filter((l) => /event="net_locality"/u.test(l));
  return lines.length > 0 ? lines[lines.length - 1] : undefined;
}
