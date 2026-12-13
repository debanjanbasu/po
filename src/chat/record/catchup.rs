//! Login-time conversation watch arming and catch-up sweep.
//!
//! The session owns conversation watches, tiered (F2/F4): the open
//! conversation, every unread conversation, and the top-K most recent arm
//! eagerly at login; the remainder arm on the deferred pass or when a
//! nudge/sweep promotes them. Remote writes arrive as `ValueChanged` for
//! watched conversations; unwatched ones are covered by
//! `sweep_advanced_conversations` + nudges. Veilid keeps watches honest.
//!
//! Ordering is subscribe-then-snapshot: watches are armed first, then a
//! one-shot sweep inspects each conversation (`DHTReportScope::SyncGet`,
//! one RPC per conversation) for subkeys that are newer on the network than
//! the local cache and routes only those through the normal change pipeline.
//! Anything written during the sweep is caught by the just-armed watches.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

use veilid_core::DHTReportScope;

use crate::{
    chat::{
        contact::{ContactList, ContactStatus},
        conversation::ConversationIndex,
        feed::MessageStatus,
        manager,
        session_flow::retry_pending_contact,
        storage,
        watcher::handle_conversation_change,
    },
    config,
    helpers::concurrency,
    helpers::{async_utils::retry_after_session_stable_delay, store_lock::recover_poison},
    models::pending_operation::{OpType, PendingOperation},
    session::epoch as session,
    storage::{background_errors::report_nonfatal, store_trait::load_local},
    sync::pending_ops::{list_dead_letter, list_pending},
    user::ctx::UserCtx,
    veilid::{core::parse_record_key, store},
};

use super::{
    HydrationScope, full_conversation_subkeys, hydrate_conversation, mark_archive_pending,
};

/// Arms watches for every indexed conversation, hydrates any the local store
/// doesn't know yet, then sweeps known ones for missed writes.
///
/// `sweep_all` selects the login pass (hydrate + sweep everything, once per
/// login after identity resync) from the incremental reconcile pass (arm new
/// keys, unwatch removed ones, sweep only the newly armed ones). Both are the
/// same pass — the bool only feeds `sync_watch_set` — so they live in one
/// function instead of two byte-identical wrappers.
pub async fn arm_and_catch_up(sweep_all: bool) {
    if sweep_all {
        // F2: pending reconciliation is a serial storage scan — off the
        // login critical path entirely. It runs deferred (queue-filtered,
        // see below); watches arm and sweep without waiting for it.
        session::spawn_session_scoped(reconcile_pending_local_work());
    }
    let Some((ctx, guard, sweep_keys)) = sync_watch_set(sweep_all).await else {
        return;
    };
    sweep_known(&ctx, guard, sweep_keys).await;
}

/// Message IDs already covered by queued/dead-letter `ConvFeedSync` ops,
/// keyed by conversation. Reconcile only enqueues IDs missing here — the
/// crash-between-commit-and-enqueue residue this pass exists for.
async fn queued_conv_feed_ids() -> HashMap<String, HashSet<String>> {
    let mut queued: HashMap<String, HashSet<String>> = HashMap::new();
    let ops = list_pending().await.unwrap_or_default();
    let dead = list_dead_letter().await.unwrap_or_default();
    for op in ops.into_iter().chain(dead) {
        if op.op_type != OpType::ConvFeedSync {
            continue;
        }
        let Some(target) = op.target_key.clone() else {
            continue;
        };
        if let Ok(ids) = op.conv_feed_message_ids() {
            queued
                .entry(target.to_string())
                .or_default()
                .extend(ids.map(str::to_owned));
        }
    }
    queued
}

/// Re-queues durable local work whose process stopped between its local commit
/// and queue enqueue. Queue squashing folds these IDs into any existing feed op.
async fn reconcile_pending_local_work() {
    let Some(ctx) = UserCtx::try_current() else {
        return;
    };
    let guard = session::SessionGuard::capture();
    let queued_ids = queued_conv_feed_ids().await;

    match storage::list_manifest_keys(&ctx.account_id).await {
        Ok(keys) => {
            for key in keys {
                if !guard.is_current() {
                    return;
                }
                if key.is_empty() {
                    continue;
                }
                let conv = match storage::load_for_account(&ctx.account_id, &key).await {
                    Ok(conv) => conv,
                    Err(error) => {
                        report_nonfatal(
                            "chat.catchup",
                            "Failed to load conversation for pending reconciliation",
                            error,
                        );
                        continue;
                    }
                };
                let already_queued = queued_ids.get(&key);
                let message_ids: Vec<_> = conv
                    .messages
                    .iter()
                    .filter(|message| message.status == MessageStatus::Pending)
                    .filter(|message| {
                        !already_queued.is_some_and(|ids| ids.contains(message.msg_id.as_ref()))
                    })
                    .map(|message| message.msg_id.as_ref())
                    .collect();
                if message_ids.is_empty() {
                    continue;
                }
                if let Err(error) = ctx
                    .enqueue_for_target(
                        OpType::ConvFeedSync,
                        PendingOperation::conv_feed_payload(message_ids),
                        &key,
                    )
                    .await
                {
                    report_nonfatal(
                        "chat.catchup",
                        "Failed to reconcile pending conversation feed",
                        error,
                    );
                }
            }
        }
        Err(error) => report_nonfatal(
            "chat.catchup",
            "Failed to enumerate conversations for pending reconciliation",
            error,
        ),
    }

    let contacts = match load_local::<ContactList>(ctx.storage_key()).await {
        Ok(contacts) => contacts,
        Err(error) => {
            report_nonfatal(
                "chat.catchup",
                "Failed to load contacts for pending reconciliation",
                error,
            );
            return;
        }
    };
    for contact in contacts.contacts.values().filter(|contact| {
        contact.status == ContactStatus::Pending && contact.conversation_record_key.is_empty()
    }) {
        if !guard.is_current() {
            return;
        }
        if let Err(error) = retry_pending_contact(contact).await {
            report_nonfatal(
                "chat.catchup",
                "Failed to reconcile pending contact setup",
                error,
            );
        }
    }
}

/// Sweeps one already-local conversation after its DHT watch is re-armed.
pub async fn sweep_rearmed_conversation(key: Arc<str>, guard: session::SessionGuard) {
    let Some(ctx) = UserCtx::try_current() else {
        return;
    };
    if !guard.is_current() {
        return;
    }
    sweep_conversation(&ctx, &key, guard).await;
}

/// Sweeps the conversations whose index `last_message_at` advanced in a pull
/// that just landed. A nudge/poll reports on the *index*, but a message lives
/// in the conversation record: if that record's `ValueChange` was lost, only
/// this sweep sees the write. Scoping to advanced entries keeps the cost at
/// one `SyncGet` per message instead of one per watched conversation.
pub async fn sweep_advanced_conversations(
    ctx: &UserCtx,
    index_before: Option<&ConversationIndex>,
    index_after: &ConversationIndex,
    guard: session::SessionGuard,
) {
    let advanced: Vec<String> = index_after
        .conversations
        .iter()
        .filter(|(key, entry)| {
            index_before
                .and_then(|before| before.conversations.get(key.as_str()))
                .is_none_or(|before| entry.last_message_at > before.last_message_at)
        })
        .map(|(key, _)| key.clone())
        .collect();
    sweep_known(ctx, guard, advanced).await;
}

async fn sweep_known(ctx: &UserCtx, guard: session::SessionGuard, known: Vec<String>) {
    // Unbounded: each sweep serialises on its own conversation lifecycle lock,
    // so the fan-out adds no shared contention — it just stops being waves.
    concurrency::map_concurrent(known, async |key: String| {
        if guard.is_current() {
            sweep_conversation(ctx, &key, guard).await;
        }
    })
    .await;
}

/// Shared arm/unwatch/hydrate pass. Returns the user and session guard that
/// owned the pass, plus keys requiring a catch-up sweep.
async fn sync_watch_set(sweep_all: bool) -> Option<(UserCtx, session::SessionGuard, Vec<String>)> {
    let ctx = UserCtx::try_current()?;
    let guard = session::SessionGuard::capture();

    let Ok(index) = load_local::<ConversationIndex>(ctx.account_id.as_bytes()).await else {
        report_nonfatal(
            "chat.catchup",
            "Failed to load ConversationIndex for watch arming",
            "load_local error",
        );
        return None;
    };

    let desired = desired_watch_keys(&index, sweep_all);
    let watched_before = manager::watched_conversation_keys();

    // Unwatch conversations that vanished from the index (deleted here or on
    // another device) or fell out of the watch cap.
    {
        let desired_set: HashSet<&str> = desired.iter().map(String::as_str).collect();
        for key in &watched_before {
            if !desired_set.contains(key.as_ref()) {
                if !guard.is_current() {
                    return None;
                }
                manager::unwatch_conversation(key).await;
            }
        }
    }

    // Arm first (subscribe-then-snapshot), partitioning known from unknown.
    // Concurrent: each arm is a pin + watch round trip and each first-time key
    // costs a store read, so a serial pass scales login latency with the
    // conversation count. Per-key safety is unchanged — `ensure_watched`
    // serializes on the key's own lifecycle lock and the store read holds only
    // that row's lock.
    let sweep_keys = Mutex::new(Vec::new());
    let unknown = Mutex::new(Vec::new());
    // Unbounded arm pass (helpers::concurrency::map_concurrent): each arm is
    // a pin + watch round trip and each first-time key costs a store read, so
    // a serial pass would scale login latency with the conversation count.
    concurrency::map_concurrent(desired, {
        let sweep_keys = &sweep_keys;
        let unknown = &unknown;
        let watched_before = &watched_before;
        let ctx = &ctx;
        async |key: String| {
            if !guard.is_current() {
                return;
            }
            manager::ensure_watched(&key).await;
            match storage::load_for_account(&ctx.account_id, &key).await {
                Ok(conv) if conv.has_conv_key() => {
                    if sweep_all
                        || !watched_before
                            .iter()
                            .any(|watched| watched.as_ref() == key.as_str())
                    {
                        recover_poison(sweep_keys.lock()).push(key);
                    }
                }
                _ => recover_poison(unknown.lock()).push(key),
            }
        }
    })
    .await;
    if !guard.is_current() {
        return None;
    }
    let sweep_keys = recover_poison(sweep_keys.into_inner());
    let unknown = recover_poison(unknown.into_inner());

    hydrate_unknown(&ctx, &guard, unknown).await;
    Some((ctx, guard, sweep_keys))
}

const fn watch_tier(open: bool, unread: u32) -> u8 {
    if open {
        0
    } else if unread > 0 {
        1
    } else {
        2
    }
}

/// Dynamic watch scope (F4): `{open} ∪ {unread>0} ∪ {top-K recent}`, plus —
/// when `include_deferred` — the remainder up to the
/// `MAX_CONVERSATION_WATCHES` ceiling. Tier-then-recency order doubles as
/// the eviction order: unwatched keys are always the coldest tail. Correctness
/// for unwatched conversations relies on `sweep_advanced_conversations` +
/// nudges, which re-arm through the index pull path.
fn desired_watch_keys(index: &ConversationIndex, include_deferred: bool) -> Vec<String> {
    let mut entries: Vec<(&str, u64, u8)> = index
        .conversations
        .values()
        .map(|e| {
            (
                e.conversation_record_key.as_str(),
                e.last_message_at,
                watch_tier(
                    manager::is_open_conversation(&e.conversation_record_key),
                    e.unread_count,
                ),
            )
        })
        .collect();
    entries.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| b.1.cmp(&a.1)));
    if include_deferred {
        entries.truncate(config::chat::MAX_CONVERSATION_WATCHES);
    } else {
        let mut by_recency: Vec<(&str, u64, u8)> = entries.clone();
        by_recency.sort_by_key(|e| std::cmp::Reverse(e.1));
        let top_k: HashSet<&str> = by_recency
            .iter()
            .take(config::chat::EAGER_WATCH_K)
            .map(|e| e.0)
            .collect();
        entries.retain(|e| e.2 < 2 || top_k.contains(e.0));
    }
    entries.into_iter().map(|(k, _, _)| k.to_owned()).collect()
}

/// Route-exit eviction (F4): unwatch everything outside the eager scope.
/// Called when a conversation view closes; the open conversation is tier 0,
/// so it is never evicted from under the user.
pub async fn apply_dynamic_watch_scope() {
    let Some(ctx) = UserCtx::try_current() else {
        return;
    };
    let guard = session::SessionGuard::capture();
    let Ok(index) = load_local::<ConversationIndex>(ctx.account_id.as_bytes()).await else {
        return;
    };
    if !guard.is_current() {
        return;
    }
    let desired: HashSet<String> = desired_watch_keys(&index, false).into_iter().collect();
    let evict: Vec<Arc<str>> = manager::watched_conversation_keys()
        .into_iter()
        .filter(|key| !desired.contains(key.as_ref()))
        .collect();
    concurrency::map_concurrent(evict, async |key: Arc<str>| {
        if guard.is_current() {
            manager::unwatch_conversation(&key).await;
        }
    })
    .await;
}

/// Cold-hydrates conversations present in the index but absent (or key-less)
/// in the local store — e.g. created on another device while this one was
/// offline. Runs with unbounded concurrency; failures are non-fatal: the
/// conversation stays locally unknown, so the next login/reconcile sweep
/// re-discovers it here, and any live `ValueChange` for its record
/// re-discovers it through the watcher instead.
async fn hydrate_unknown(ctx: &UserCtx, guard: &session::SessionGuard, keys: Vec<String>) {
    if keys.is_empty() {
        return;
    }

    let session_guard = *guard;
    // Unbounded: every unknown key is cold-hydrated at once.
    concurrency::map_concurrent(keys, {
        let ctx = &ctx;
        async |key: String| {
            if !session_guard.is_current() {
                return;
            }
            let Ok(manifest_key) = parse_record_key(&key) else {
                return;
            };
            match hydrate_conversation(
                ctx,
                &manifest_key,
                &key,
                HydrationScope::HeadsOnly,
                session_guard,
            )
            .await
            {
                Ok(_) => mark_archive_pending(&key),
                Err(e) => {
                    report_nonfatal(
                        "chat.catchup",
                        "Failed to hydrate conversation discovered in index",
                        format!("{key}: {e:#}"),
                    );
                }
            }
        }
    })
    .await;
}

/// Inspects one conversation for subkeys newer on the network than the local
/// cache (one `SyncGet` RPC) and routes them through the normal conversation
/// change pipeline, which force-reads exactly those subkeys.
async fn sweep_conversation(ctx: &UserCtx, key: &str, guard: session::SessionGuard) {
    let Ok(record_key) = parse_record_key(key) else {
        return;
    };
    let Ok(conv) = storage::load_for_account(&ctx.account_id, key).await else {
        return;
    };
    let subkeys = full_conversation_subkeys(conv.roster.members.len());
    // The retry re-runs the inspect after `RETRY_DELAY_MS`; nothing is written
    // from a stale session either way — `handle_conversation_change` re-checks
    // the epoch before it merges anything.
    let report = retry_after_session_stable_delay(guard, || {
        store::inspect_record(&record_key, Some(subkeys.clone()), DHTReportScope::SyncGet)
    })
    .await;
    let Some(report) = report else {
        return; // Session changed during the retry wait.
    };
    match report {
        Ok(report) => {
            let newer = report.newer_online_subkeys();
            if !newer.is_empty() {
                // The inspect reports subkey ranges only — no delivered value
                // to decode — so the load reads the newer subkeys back.
                handle_conversation_change(Arc::from(key), newer, None, guard).await;
            }
        }
        Err(error) => {
            store::report_nonfatal_unless_network(
                "chat.catchup",
                "Catch-up inspect failed",
                &error,
            );
        }
    }
}
