//! Child-record pulls (TOTP, contacts, conversations): a typed puller
//! registry behind the single-feature and joined resync variants, with
//! inspect-first freshness checks, change notification, and stale-copy
//! re-publication.
use std::{future::Future, pin::Pin};

use anyhow::Result;
use veilid_core::{DHTReportScope, KeyPair, RecordKey, SharedSecret, ValueSubkeyRangeSet};

use crate::{
    chat::{
        contact::ContactList, conversation::ConversationIndex, record::sweep_advanced_conversations,
    },
    helpers::{concurrency, spawn},
    models::{pending_operation::OpType, totp::TotpTokenList},
    nonfatal,
    session::epoch as session,
    storage::{
        background_errors::{push_background_error, report_nonfatal},
        store_trait::{CrdtModel, PullOutcome, SyncSurface, load_local, pull_and_merge},
        sync_status::refresh_sync_status,
    },
    user::{
        ctx::UserCtx,
        identity_context::{IdentityContext, apply_schema_fallback, is_merge_schema_error},
        record::resolve_child_key_for_id,
    },
    veilid::{core::parse_record_key, store},
};

use super::shared::{current_identity, prepare_pull};

/// Pulls one registered child model via [`pull_child`].
type ChildPullFn = for<'a> fn(
    &'a UserCtx,
    &'a RecordKey,
    &'a SharedSecret,
    &'a KeyPair,
    &'a session::SessionGuard,
    &'static str,
) -> Pin<Box<dyn Future<Output = PullOutcome> + 'a>>;

/// Inspect-first freshness verdict for one registered child model; see
/// [`child_newer_online`].
type ChildInspectFn = for<'a> fn(
    &'a RecordKey,
    &'a SharedSecret,
    &'a KeyPair,
) -> Pin<Box<dyn Future<Output = Option<bool>> + 'a>>;

/// Dispatch row for one child-record feature.
pub(super) struct ChildPuller {
    /// Feature id — the model's [`SyncSurface::ID`], also its child-pointer key.
    pub id: &'static str,
    /// User-facing name used in pull-failure messages.
    pub what: &'static str,
    /// Pull via [`pull_child`] with this row's concrete model type.
    pull: ChildPullFn,
    /// Inspect-first freshness check with this row's concrete model type.
    inspect_newer: ChildInspectFn,
    /// Snapshot the conversation index before a single-feature pull and
    /// sweep entries whose `last_message_at` advanced afterwards.
    pub sweep_advanced: bool,
    /// Re-arm conversation watches after a joined pull changed the index.
    pub rearm_on_change: bool,
    /// Excluded from joined resync pulls; pulled on demand instead (TOTP).
    pub defer_from_resync: bool,
}

fn pull_typed<'a, T: CrdtModel>(
    ctx: &'a UserCtx,
    user_key: &'a RecordKey,
    secret: &'a SharedSecret,
    keypair: &'a KeyPair,
    guard: &'a session::SessionGuard,
    what: &'static str,
) -> Pin<Box<dyn Future<Output = PullOutcome> + 'a>> {
    Box::pin(pull_child::<T>(ctx, user_key, secret, keypair, guard, what))
}

fn inspect_typed<'a, T: CrdtModel>(
    user_key: &'a RecordKey,
    secret: &'a SharedSecret,
    keypair: &'a KeyPair,
) -> Pin<Box<dyn Future<Output = Option<bool>> + 'a>> {
    Box::pin(child_newer_online::<T>(user_key, secret, keypair))
}

/// Every child-record feature, in joined-pull order.
pub(super) const CHILD_PULLERS: &[ChildPuller] = &[
    ChildPuller {
        id: TotpTokenList::ID,
        what: "authenticator entries",
        pull: pull_typed::<TotpTokenList>,
        inspect_newer: inspect_typed::<TotpTokenList>,
        sweep_advanced: false,
        rearm_on_change: false,
        defer_from_resync: true,
    },
    ChildPuller {
        id: ConversationIndex::ID,
        what: "conversation index",
        pull: pull_typed::<ConversationIndex>,
        inspect_newer: inspect_typed::<ConversationIndex>,
        sweep_advanced: true,
        rearm_on_change: true,
        defer_from_resync: false,
    },
    ChildPuller {
        id: ContactList::ID,
        what: "contacts",
        pull: pull_typed::<ContactList>,
        inspect_newer: inspect_typed::<ContactList>,
        sweep_advanced: false,
        rearm_on_change: false,
        defer_from_resync: false,
    },
];

/// Inspect-first freshness verdict for one child record, mirroring the
/// identity pull's `newer_online_subkeys` check: `Some(true)` when the
/// network holds a newer subkey than this device's local record store,
/// `Some(false)` when unchanged (the caller skips the forced read+merge),
/// `None` when resolution or the inspect failed (the caller force-pulls —
/// the inspect is an optimization, never a correctness gate).
async fn child_newer_online<T: CrdtModel>(
    user_key: &RecordKey,
    secret: &SharedSecret,
    keypair: &KeyPair,
) -> Option<bool> {
    let (child_key, _owner) =
        resolve_child_key_for_id(user_key.clone(), secret, keypair, T::ID, T::CHILD_SUBKEYS)
            .await
            .ok()?;
    let range: ValueSubkeyRangeSet = std::iter::once(T::SUBKEY).collect();
    let report = store::with_record(&child_key, None::<&KeyPair>, |key| async move {
        store::inspect_record(&key, Some(range), DHTReportScope::SyncGet).await
    })
    .await
    .ok()?;
    Some(report.newer_online_subkeys().contains(T::SUBKEY))
}

/// Pulls one registered child with its prepared identity, applying the
/// conversations sweep special-case when the row calls for it.
async fn pull_entry(
    entry: &ChildPuller,
    ctx: &UserCtx,
    user_key: &RecordKey,
    identity: &IdentityContext,
    guard: &session::SessionGuard,
) -> PullOutcome {
    // Snapshot the index so a landing conversations pull can sweep only the
    // conversations whose `last_message_at` actually advanced.
    let index_before = if entry.sweep_advanced {
        load_local::<ConversationIndex>(ctx.account_id.as_bytes())
            .await
            .ok()
    } else {
        None
    };
    let outcome = (entry.pull)(
        ctx,
        user_key,
        &identity.secret,
        &identity.keypair,
        guard,
        entry.what,
    )
    .await;
    // A nudge/poll names the index, but the message that moved it lives in a
    // conversation record whose own `ValueChange` may have been lost; sweep
    // exactly the entries the index pull showed advancing.
    if entry.sweep_advanced
        && outcome.changed
        && guard.is_current()
        && let Ok(index_after) = load_local::<ConversationIndex>(ctx.account_id.as_bytes()).await
    {
        sweep_advanced_conversations(ctx, index_before.as_ref(), &index_after, *guard).await;
    }
    outcome
}

/// Pulls one child feature's model from the DHT and merges it into local
/// state, refreshing sync status when anything changed.
/// Returns whether the pull produced local changes.
pub(super) async fn pull_child_for_feature(feature: &str) -> bool {
    let Some(entry) = CHILD_PULLERS.iter().find(|entry| entry.id == feature) else {
        return false;
    };
    let guard = session::SessionGuard::capture();
    let Some((user_key, ctx)) = current_identity() else {
        return false;
    };
    let Some((identity, _crypto_lease)) = prepare_pull(&ctx, guard).await else {
        return false;
    };
    let outcome = pull_entry(entry, &ctx, &user_key, &identity, &guard).await;
    if outcome.changed && guard.is_current() {
        refresh_sync_status().await;
    }
    outcome.changed
}

/// Pulls the TOTP child record on demand. Joined resync pulls defer TOTP
/// (see [`ChildPuller::defer_from_resync`]); the authenticator route calls
/// this on mount so entries load when the user actually opens them.
/// Returns whether the pull produced local changes.
pub async fn pull_totp_now(ctx: &UserCtx) -> bool {
    let Some(entry) = CHILD_PULLERS
        .iter()
        .find(|entry| entry.id == TotpTokenList::ID)
    else {
        return false;
    };
    let Ok(user_key) = parse_record_key(&ctx.dht_key) else {
        return false;
    };
    let guard = session::SessionGuard::capture();
    let Some((identity, _crypto_lease)) = prepare_pull(ctx, guard).await else {
        return false;
    };
    let outcome = pull_entry(entry, ctx, &user_key, &identity, &guard).await;
    if outcome.changed && guard.is_current() {
        refresh_sync_status().await;
    }
    outcome.changed
}

/// Pulls one child model, funnels errors, notifies the UI on change, and
/// re-publishes local state over a stale network copy.
async fn republish_stale_ops(ctx: &UserCtx, guard: session::SessionGuard, ops: &[OpType]) {
    if ops.is_empty() || !guard.is_current() {
        return;
    }
    match ctx.lock_for_account_commit(guard).await {
        Ok(Some(_user_lock)) => {
            for &op in ops {
                if !guard.is_current() {
                    break;
                }
                nonfatal!(
                    "identity.watcher",
                    "Failed to re-publish child record over stale DHT copy",
                    ctx.enqueue_touch(op).await
                );
            }
        }
        Ok(None) => {}
        Err(error) => report_nonfatal(
            "identity.watcher",
            "Failed to verify account before re-publishing stale child records",
            error,
        ),
    }
}

/// Pulls one child model, funnels errors, notifies the UI on change, and
/// re-publishes local state over a stale network copy.
async fn pull_child<T: CrdtModel>(
    ctx: &UserCtx,
    user_key: &RecordKey,
    secret: &SharedSecret,
    keypair: &KeyPair,
    guard: &session::SessionGuard,
    what: &str,
) -> PullOutcome {
    let outcome = child_pull_outcome::<T>(
        pull_and_merge::<T>(ctx, *guard, user_key, secret, keypair).await,
        what,
        ctx,
        *guard,
    )
    .await;
    if outcome.remote_stale {
        republish_stale_ops(ctx, *guard, &[T::OP_TYPE]).await;
    }
    outcome
}

/// Joined pull of every child record (pairing/onboarding): inspect-first
/// per child, deferred children included.
pub(in crate::user) async fn pull_identity_children(
    ctx: &UserCtx,
    user_key: &RecordKey,
    secret: &SharedSecret,
    keypair: &KeyPair,
    guard: session::SessionGuard,
) -> bool {
    pull_children(ctx, user_key, secret, keypair, guard, true).await
}

/// Joined pull for identity resyncs: inspect-first per child, with
/// deferred children (TOTP) left for their on-demand pull.
pub(super) async fn pull_identity_children_for_resync(
    ctx: &UserCtx,
    user_key: &RecordKey,
    secret: &SharedSecret,
    keypair: &KeyPair,
    guard: session::SessionGuard,
) -> bool {
    pull_children(ctx, user_key, secret, keypair, guard, false).await
}

async fn pull_children(
    ctx: &UserCtx,
    user_key: &RecordKey,
    secret: &SharedSecret,
    keypair: &KeyPair,
    guard: session::SessionGuard,
    include_deferred: bool,
) -> bool {
    let entries: Vec<&ChildPuller> = CHILD_PULLERS
        .iter()
        .filter(|entry| include_deferred || !entry.defer_from_resync)
        .collect();
    let outcomes = concurrency::map_concurrent(
        entries.iter().copied(),
        |entry: &'static ChildPuller| async move {
            match (entry.inspect_newer)(user_key, secret, keypair).await {
                // Unchanged online: inspect only, no forced read or merge.
                Some(false) => PullOutcome {
                    changed: false,
                    remote_stale: false,
                },
                _ => (entry.pull)(ctx, user_key, secret, keypair, &guard, entry.what).await,
            }
        },
    )
    .await;
    for (entry, outcome) in entries.iter().zip(&outcomes) {
        if entry.rearm_on_change && outcome.changed && guard.is_current() {
            // Reconcile session watches after the index gains or loses entries.
            spawn(async move {
                crate::chat::record::arm_and_catch_up(false).await;
            });
        }
    }
    outcomes.iter().any(|outcome| outcome.changed)
}

/// Unwrap a child pull result, reporting failures through the standard
/// funnel and treating them as "nothing changed, nothing stale".
async fn child_pull_outcome<T: CrdtModel>(
    result: Result<PullOutcome>,
    what: &str,
    ctx: &UserCtx,
    guard: session::SessionGuard,
) -> PullOutcome {
    match result {
        Ok(outcome) => outcome,
        Err(error) => {
            if !guard.is_current() {
                return PullOutcome {
                    changed: false,
                    remote_stale: false,
                };
            }
            // Schema-corruption fallback policy, applied consistently on
            // pull and publish: a stale child record clears its sync pointer.
            apply_schema_fallback::<T>(
                &ctx.account_id,
                Some(&ctx.username),
                Some(guard),
                is_merge_schema_error(&error),
            )
            .await;
            if !guard.is_current() {
                return PullOutcome {
                    changed: false,
                    remote_stale: false,
                };
            }
            let error = error.context(T::DISPLAY_NAME);
            if store::report_nonfatal_unless_network(
                "identity.watcher",
                "Failed to pull child record",
                &error,
            ) {
                push_background_error(
                    "identity.watcher",
                    format!("Failed to refresh {what} from network."),
                );
            }
            PullOutcome {
                changed: false,
                remote_stale: false,
            }
        }
    }
}
