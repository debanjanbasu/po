// S20 — Profile: the date-of-birth field validates and persists.
//
// Observable: an invalid date (under 13 years old) is refused by the form's
// own validation, and a valid one persists across a reload — the profile
// reads back the saved value, not the one typed a moment ago.
//
// Why both halves: the DOB is the profile's only editable field, and it is
// the one the app validates (the user must be ≥13). A field that accepted an
// under-age date, or one that saved without persisting, would be invisible to
// every other scenario. The reload IS the persistence assertion: a fresh
// document reads the stored value, not in-memory form state.

import type { RunContext } from '../lib/run.ts';
import type { Surface } from '../lib/types.ts';
import { sleep } from '../lib/wait.ts';
import { BUDGET, PASSWORD, skip } from './support.ts';

export const name = 'S20';
export const description = 'Profile: an under-age DOB is refused; a valid DOB persists across a reload';

const USERNAME = 'e2e-s20-account';
const PIN = '123456';
/** A valid date: someone well over 13. */
const VALID_DOB = '1990-04-15';
/** An invalid date: under 13, so the app's own validation must refuse it. */
const UNDERAGE_DOB = '2020-01-01';
/** The profile write needs to reach persistent storage before a reload reads it. */
const SAVE_FLUSH_MS = 5_000;

export async function run(ctx: RunContext, surfaces: Surface[]): Promise<void> {
  if (surfaces.length === 0 || !surfaces[0].peerIds[0]) {
    throw new Error('S20 needs at least one surface with one peer');
  }
  const surface = surfaces[0];
  const peerId = surface.peerIds[0];
  const ref = { surface, peer: peerId };
  const dom = surface.dom?.bind(surface);
  if (!dom || !surface.signIn) {
    skip(ctx, ref, 'signIn/dom', `${surface.name} cannot sign in and drive the profile screen`);
    return;
  }

  await surface.signIn(peerId, USERNAME, PASSWORD, BUDGET);

  const openProfile = async (): Promise<void> => {
    await dom(peerId, [{ waitFor: ['#po-main-dock', BUDGET] }]);
    await dom(peerId, [
      { click: '#po-dock-Account' },
      { waitFor: ['#settings-link-profile', BUDGET] },
      { click: '#settings-link-profile' },
      { waitFor: ['input[type="date"]', BUDGET] },
    ]);
  };
  /** The checkbox is the save trigger; it is disabled until the date is valid. */
  const confirmCheckbox = async (): Promise<void> => {
    await dom(peerId, [{ click: 'input[type="checkbox"]' }]);
  };

  await openProfile();

  // ── An under-age date is refused ────────────────────────────────────────
  await dom(peerId, [{ fill: ['input[type="date"]', UNDERAGE_DOB] }]);
  // The confirm checkbox must stay disabled for an invalid date: the app's
  // validator (≥13) drives `disabled: !dob.is_valid`. A checkbox that enabled
  // for an under-age date would let the save through.
  const underage = await dom(peerId, [
    { readCount: ['enabled', 'input[type="checkbox"]:not([disabled])'] },
  ]);
  if (Number(underage.enabled) !== 0) {
    throw new Error(
      `S20: an under-age DOB (${UNDERAGE_DOB}) enabled the confirm checkbox — the ≥13 validator did not fire`,
    );
  }
  ctx.record({
    surface: surface.name,
    peer: peerId,
    kind: 'log',
    label: 'under-age refused',
    line: `${UNDERAGE_DOB} left the confirm checkbox disabled`,
  });

  // ── A valid date persists across a reload ───────────────────────────────
  await dom(peerId, [{ fill: ['input[type="date"]', VALID_DOB] }]);
  const valid = await dom(peerId, [
    { readCount: ['enabled', 'input[type="checkbox"]:not([disabled])'] },
  ]);
  if (Number(valid.enabled) !== 1) {
    throw new Error(`S20: a valid DOB (${VALID_DOB}) did not enable the confirm checkbox`);
  }
  await confirmCheckbox();
  // Saving navigates back to the account page; wait for that navigation.
  await dom(peerId, [{ waitFor: ['#account-logout-button', BUDGET] }]);
  // Let the write reach persistent storage before the reload reads it back.
  await sleep(SAVE_FLUSH_MS);

  await dom(peerId, [{ reload: true }]);
  const gated = await dom(peerId, [
    { readCount: ['pin', '#pin-gate-input'] },
    { readCount: ['dock', '#po-main-dock'] },
  ]);
  if (gated.pin === 1) {
    await dom(peerId, [{ fill: ['#pin-gate-input', PIN] }]);
  }
  await openProfile();
  const readback = await dom(peerId, [{ readValue: ['dob', 'input[type="date"]'] }]);
  // The date input's displayed value is what was read back from the store:
  // an <input type="date"> holds its value in the `value` property, which
  // `readValue` reads — `readText` would return "" (an input has no inner text).
  const shown = String(readback['dob'] ?? '').trim();
  if (shown !== VALID_DOB) {
    throw new Error(
      `S20: the DOB did not persist — set ${VALID_DOB}, reloaded, read back "${shown}"`,
    );
  }

  ctx.record({
    surface: surface.name,
    peer: peerId,
    kind: 'log',
    label: 'DOB persisted',
    line: `${VALID_DOB} survived a reload; the under-age date was refused`,
  });
  ctx.note(`S20 OK on ${surface.name}: validation refused the under-age date, the valid one persisted`);
}
