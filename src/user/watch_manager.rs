//! Session-owned watches on the identity record and its child records.
//!
//! One manager owns both watch families under a single lifecycle lock:
//! the identity record stays pinned open with the session writer keypair
//! and carries one whole-record watch, and each existing child record
//! (TOTP, contacts, conversation index) is pinned and watched so changes
//! from another device arrive push-style. Scoped `with_record`
//! operations borrow the pinned opens (see [`store::pin_record`]), so
//! sync-queue writes and the watches coexist on the same records without
//! open/close races.
//!
//! Lifecycle: [`start_identity`] after admission and on first identity
//! creation; network
//! reattach needs nothing — veilid-core reconciles armed watches itself.
//! [`sync_children`] runs after admission/identity resyncs (pointers may
//! have appeared or migrated) and after reconnect to retry child records
//! that never pinned. [`stop_all`] on logout / account deletion runs
//! under [`begin_teardown`], held across epoch-advance → stop →
//! session-clear so no concurrent start can re-pin a logged-out account.
//! Veilid shutdown drops pin state via [`store::clear_pins`].

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
};

use anyhow::Result;
use dioxus::prelude::ReadableExt;
use tokio::sync::{Mutex as AsyncMutex, MutexGuard};
use veilid_core::{KeyPair, RecordKey};

use crate::{
    helpers::store_lock::recover_poison,
    session::{epoch as session_epoch, phase::SESSION},
    storage::background_errors::report_nonfatal,
    user::{record::child_owner_keypair, sync_models::FeatureId},
    veilid::{core::parse_record_key, store},
};

/// Serializes every identity/child watch lifecycle transition. Starts
/// validate the session *inside* this lock; teardown holds it across the
/// whole logout sequence.
static LIFECYCLE: AsyncMutex<()> = AsyncMutex::const_new(());

/// Proof the watch lifecycle is locked for session teardown. Obtain via
/// [`begin_teardown`] **before** advancing the session epoch and hold
/// until the session phase is cleared.
pub struct TeardownGuard {
    _guard: MutexGuard<'static, ()>,
}

/// Locks the lifecycle for session teardown. While held, no
/// [`start_identity`] / [`sync_children`] can run — so none can re-pin a
/// record between the epoch advance and the session clear.
pub async fn begin_teardown() -> TeardownGuard {
    TeardownGuard {
        _guard: LIFECYCLE.lock().await,
    }
}

/// Pins the identity record open with the session writer keypair and
/// installs a whole-record watch. Idempotent — re-pinning refreshes the
/// writer and re-issuing the watch updates it in place. No-op when there
/// is no authenticated session, no published identity key, or no keypair
/// (a read-only pin would strip write credentials from scoped
/// operations).
pub async fn start_identity() -> Result<()> {
    let _lifecycle = LIFECYCLE.lock().await;
    let epoch = session_epoch::SessionGuard::capture();
    let Some((key, keypair)) = session_identity() else {
        return Ok(());
    };
    store::pin_record(&key, Some(keypair)).await?;
    let watch = store::watch_record(&key, None).await;
    // Teardown advances the epoch only under `begin_teardown`, which
    // waits on this lock — but verify anyway so a future teardown path
    // that skips the guard can never leave a logged-out identity pinned.
    if !epoch.is_current() {
        rollback_identity(&key).await;
        return Ok(());
    }
    // A pin without a live watch would hold the record open while
    // missing change notifications — undo the pin so the retry path
    // (reestablish / first-connectivity resync) re-establishes both.
    if watch.is_err() {
        rollback_identity(&key).await;
    }
    watch
}

async fn rollback_identity(key: &RecordKey) {
    crate::nonfatal!(
        "user.watch_manager",
        "Failed to unpin stale identity record",
        store::unpin_record(key).await
    );
}

/// Cancels every watch this manager owns: all tracked child records,
/// then the identity record (derived from the still-authenticated
/// session user). Call under the [`TeardownGuard`] from
/// [`begin_teardown`], before the session phase is cleared.
/// Best-effort: unpinning closes the record, which also cancels its
/// outbound watch; failures are reported, never propagated.
pub async fn stop_all(_teardown: &TeardownGuard) {
    let identity_key = {
        let session = SESSION.peek();
        session
            .authenticated_user()
            .and_then(|user| parse_record_key(user.dht_key()).ok())
    };
    let entries: Vec<(String, RecordKey)> = recover_poison(WATCHED.lock())
        .iter()
        .map(|(key_str, (key, _))| (key_str.clone(), key.clone()))
        .collect();
    for (key_str, key) in entries {
        match store::unpin_record(&key).await {
            Ok(_) => {
                recover_poison(WATCHED.lock()).remove(&key_str);
            }
            Err(error) => report_nonfatal(
                "user.watch_manager",
                "Failed to unpin child record during teardown",
                error,
            ),
        }
    }
    if let Some(key) = &identity_key {
        crate::nonfatal!(
            "user.watch_manager",
            "Failed to unpin identity record",
            store::unpin_record(key).await
        );
    }
}

/// Child features watched per session. Matches the models pulled by
/// `watcher::pull_identity_children`.
const WATCHED_FEATURES: [&str; 3] = ["totp", "contacts", "conversations"];

/// Tracked child record keys → feature id, for change dispatch. Keys
/// remain tracked while an inactive watch waits for the next re-arm.
static WATCHED: LazyLock<Mutex<HashMap<String, (RecordKey, &'static str)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Returns the feature id when `key` is tracked for the authenticated
/// session.
pub fn feature_for_key(key: &str) -> Option<&'static str> {
    recover_poison(WATCHED.lock())
        .get(key)
        .map(|(_, feature)| *feature)
}

/// Pins and watches every child record that has a pointer on the
/// authenticated user. Idempotent: re-issuing a watch updates it in
/// place, and pointer migrations or removals drop stale watches before
/// re-arming. No-op without an authenticated session or session
/// keypair. Only records with an existing pointer are watched —
/// watching never creates records; creation stays with the normal sync
/// paths.
pub async fn sync_children() {
    let _lifecycle = LIFECYCLE.lock().await;
    let guard = session_epoch::SessionGuard::capture();
    let Some((keypair, pointers)) = ({
        let session = SESSION.peek();
        session
            .authenticated_user()
            .and_then(|user| user.runtime.keypair.as_ref().map(|kp| (kp.clone(), user)))
            .map(|(keypair, user)| {
                (
                    keypair,
                    user.runtime.sync_pointers.clone().unwrap_or_default(),
                )
            })
    }) else {
        return;
    };

    for feature in WATCHED_FEATURES {
        let key = pointers
            .pointers
            .get(&FeatureId::new(feature))
            .and_then(|pointer| match pointer.record_key() {
                Ok(key) => Some(key),
                Err(error) => {
                    report_nonfatal("user.watch_manager", "Invalid child pointer key", error);
                    None
                }
            });
        let key_str = key.as_ref().map(ToString::to_string);

        // Drop stale watches when a pointer moves or disappears.
        let stale: Vec<String> = {
            let map = recover_poison(WATCHED.lock());
            map.iter()
                .filter(|(watched_key, (_, watched_feature))| {
                    *watched_feature == feature && Some(watched_key.as_str()) != key_str.as_deref()
                })
                .map(|(watched_key, _)| watched_key.clone())
                .collect()
        };
        for old in stale {
            remove_child_watch(&old).await;
        }

        let Some(key) = key else {
            continue;
        };
        let Some(key_str) = key_str else {
            continue;
        };

        if !guard.is_current() {
            return;
        }
        let owner = match child_owner_keypair(&keypair, feature).await {
            Ok(kp) => kp,
            Err(error) => {
                report_nonfatal(
                    "user.watch_manager",
                    "Failed to derive child owner keypair",
                    error,
                );
                continue;
            }
        };
        if let Err(error) = store::pin_record(&key, Some(owner)).await {
            report_nonfatal("user.watch_manager", "Failed to pin child record", error);
            continue;
        }
        if !guard.is_current() {
            remove_child_watch(&key_str).await;
            return;
        }
        // Track the key only after pin succeeds; a failed watch setup
        // leaves it tracked so a later reconciliation retries push.
        recover_poison(WATCHED.lock()).insert(key_str.clone(), (key.clone(), feature));
        if let Err(error) = store::watch_record(&key, None).await {
            if !guard.is_current() {
                remove_child_watch(&key_str).await;
                return;
            }
            report_nonfatal("user.watch_manager", "Failed to watch child record", error);
            continue;
        }
        if !guard.is_current() {
            // Lost a race against logout — undo and stop.
            remove_child_watch(&key_str).await;
            return;
        }
    }
}

/// Unpins and forgets a stale child key only after Veilid confirms the
/// close.
async fn remove_child_watch(key_str: &str) {
    let Some(key) = recover_poison(WATCHED.lock())
        .get(key_str)
        .map(|(key, _)| key.clone())
    else {
        return;
    };
    match store::unpin_record(&key).await {
        Ok(_) => {
            recover_poison(WATCHED.lock()).remove(key_str);
        }
        Err(error) => report_nonfatal(
            "user.watch_manager",
            "Failed to unpin stale child record",
            error,
        ),
    }
}

/// The authenticated session's identity key + writer keypair, or `None`
/// when either is unavailable.
fn session_identity() -> Option<(RecordKey, KeyPair)> {
    let guard = SESSION.peek();
    let user = guard.authenticated_user()?;
    if user.dht_key().is_empty() {
        return None;
    }
    let key = parse_record_key(user.dht_key()).ok()?;
    let keypair = user.runtime.keypair.clone()?;
    Some((key, keypair))
}
