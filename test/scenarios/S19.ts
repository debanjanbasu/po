// S19 — Account deletion: the destructive half of the account page.
//
// Observable: cancelling the confirm modal keeps the session, and confirming
// erases the account's local data so the app lands back on the login screen
// and a reload does not restore the session.
//
// Why both halves: S13 covers logout, not deletion. Deletion is the one flow
// that destroys data, so its guard (the confirm modal) must actually gate it —
// a modal that deletes on open, or a cancel that still deletes, would be
// invisible to every other scenario. And a confirmed deletion must really
// forget the session: a reload that restored it would mean the user's data
// survived an action they were told erased it.

import type { RunContext } from '../lib/run.ts';
import type { Surface } from '../lib/types.ts';
import { BUDGET, PASSWORD, skip } from './support.ts';

export const name = 'S19';
export const description = 'Account: cancel then confirm the delete flow; the session is erased, not restored';

const USERNAME = 'e2e-s19-account';

export async function run(ctx: RunContext, surfaces: Surface[]): Promise<void> {
  if (surfaces.length === 0 || !surfaces[0].peerIds[0]) {
    throw new Error('S19 needs at least one surface with one peer');
  }
  const surface = surfaces[0];
  const peerId = surface.peerIds[0];
  const ref = { surface, peer: peerId };
  const dom = surface.dom?.bind(surface);
  if (!dom || !surface.signIn) {
    skip(ctx, ref, 'signIn/dom', `${surface.name} cannot sign in and drive the account screen`);
    return;
  }

  await surface.signIn(peerId, USERNAME, PASSWORD, BUDGET);

  const openAccount = async (): Promise<void> => {
    await dom(peerId, [{ waitFor: ['#po-main-dock', BUDGET] }]);
    await dom(peerId, [
      { click: '#po-dock-Account' },
      { waitFor: ['#account-logout-button', BUDGET] },
    ]);
  };
  /** The Danger Zone is a collapsed disclosure; open it to reach the button. */
  const openDelete = async (): Promise<void> => {
    await dom(peerId, [{ waitFor: ['#danger-zone-summary', BUDGET] }]);
    await dom(peerId, [{ click: '#danger-zone-summary' }]);
    await dom(peerId, [{ waitFor: ['#account-delete-button', BUDGET] }]);
    await dom(peerId, [{ click: '#account-delete-button' }]);
  };

  await openAccount();

  // ── Cancel keeps the session ────────────────────────────────────────────
  await openDelete();
  await dom(peerId, [{ waitFor: ['#account-delete-confirm', BUDGET] }]);
  await dom(peerId, [{ click: '#account-delete-cancel' }]);
  const stillSignedIn = await dom(peerId, [
    { readCount: ['dock', '#po-main-dock'] },
    { readCount: ['login', '#login-username-input'] },
  ]);
  if (stillSignedIn.dock !== 1) {
    throw new Error(
      `S19: cancelling the delete modal lost the session — the shell is gone ` +
        `(#po-main-dock x${stillSignedIn.dock}, login x${stillSignedIn.login})`,
    );
  }
  ctx.record({
    surface: surface.name,
    peer: peerId,
    kind: 'log',
    label: 'delete cancelled',
    line: 'the confirm modal was dismissed and the session survived',
  });

  // ── Confirm erases it ───────────────────────────────────────────────────
  await openDelete();
  await dom(peerId, [{ waitFor: ['#account-delete-confirm', BUDGET] }]);
  await dom(peerId, [{ click: '#account-delete-confirm' }]);
  await dom(peerId, [{ waitFor: ['#login-username-input', BUDGET] }]);

  // A reload must not bring the account back. The login screen is the proof:
  // the session is gone, so there is no gate to clear and no shell to restore.
  await dom(peerId, [{ reload: true }]);
  const restored = await dom(peerId, [
    { readCount: ['dock', '#po-main-dock'] },
    { readCount: ['login', '#login-username-input'] },
    { readCount: ['pin', '#pin-gate-input'] },
  ]);
  if (restored.dock !== 0) {
    throw new Error('S19: a reload after account deletion restored the session — the shell is mounted');
  }
  if (restored.pin !== 0) {
    throw new Error('S19: after deletion a reload reached the PIN gate — the session was still remembered');
  }
  if (restored.login !== 1) {
    throw new Error(
      `S19: after deletion + reload the login form is absent (login x${restored.login})`,
    );
  }

  ctx.record({
    surface: surface.name,
    peer: peerId,
    kind: 'log',
    label: 'account deleted',
    line: 'confirmed deletion returned to login and a reload did not restore the session',
  });
  ctx.note(`S19 OK on ${surface.name}: cancel kept the session, confirm erased it`);
}
