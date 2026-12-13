//! Dead-letter queue actions: retry/dismiss individual or all ops.
//!
//! Per-op retry/dismiss stay as thin wrappers (the activity timeline and
//! AI dispatch call them by id): retry re-enqueues the row — resetting its
//! budget and, for feed ops, unioning the displaced siblings' message IDs —
//! and dismiss deletes the row. There is no ownership arbitration: a retry
//! squashes whatever pending row currently holds the dedup key, in the same
//! atomic batch, exactly like a fresh `enqueue`.

use std::iter;

use anyhow::Result;

use crate::{
    chat::{feed::MessageStatus, mark_delivery_status},
    config,
    helpers::async_utils::now_epoch_millis,
    helpers::concurrency::map_concurrent,
    models::pending_operation::{OpType, PendingOperation},
    nonfatal,
    storage::{
        background_errors::{clear_op_errors, report_nonfatal},
        sync_status::refresh_sync_status,
    },
    sync::queue::notify_sync,
    user::{ctx::UserCtx, store::load_matching_user},
};

use super::{
    COL_DEAD_LETTER, COL_PENDING, dedup_key_for, delete_row_or_mark_cleanup,
    flow::{complete_locked, merged_feed_payload, removed_queue_rows},
    list_dead_letter, load_op_opt, lock_related_dedup_keys, store_op_replacing,
};

async fn mark_retried_feed_messages(op: &PendingOperation) -> Result<()> {
    if op.op_type == OpType::ConvFeedSync
        && let Some(target) = op.target_key.as_deref()
    {
        let message_ids: Vec<_> = op.conv_feed_message_ids()?.collect();
        if !message_ids.is_empty()
            && let Some(user) = load_matching_user(&op.username, &op.identity_key).await?
        {
            let user_ctx = UserCtx::from_user(&user);
            let user_lock = user_ctx.lock_for_persisted_account().await?;
            if user_lock.is_some() {
                nonfatal!(
                    "sync.pending_ops",
                    "Failed to reset dead-lettered messages to pending on retry",
                    mark_delivery_status(
                        &op.identity_key,
                        target,
                        &message_ids,
                        MessageStatus::Failed,
                        MessageStatus::Pending,
                    )
                    .await
                );
            }
        }
    }
    Ok(())
}

async fn retry_from_dead_letter_inner(
    id: u64,
    refresh_status: bool,
    notify_queue: bool,
    scheduled_at: u64,
) -> Result<bool> {
    let mut retried = false;
    if let Some(initial) = load_op_opt(COL_DEAD_LETTER, id).await? {
        let guards = lock_related_dedup_keys(&initial, None).await;
        if let Some(mut op) = load_op_opt(COL_DEAD_LETTER, id).await? {
            let key = dedup_key_for(&op);
            let (pending_owned, dead_owned) = super::index::siblings(&key);
            let best_pending = pending_owned
                .iter()
                .max_by_key(|row| (row.sequence_number, row.id));
            let dead_siblings: Vec<&PendingOperation> = dead_owned.iter().collect();

            if op.op_type == OpType::ConvFeedSync {
                let payload = merged_feed_payload(
                    &op,
                    best_pending
                        .into_iter()
                        .chain(dead_siblings.iter().copied()),
                )?;
                op.payload = payload;
            }
            let removed = removed_queue_rows(
                iter::once(id)
                    .chain(best_pending.map(|owner| owner.id))
                    .chain(dead_siblings.iter().map(|old| old.id)),
            );

            op.attempts = 0;
            op.last_error.clear();
            op.scheduled_at = scheduled_at;
            store_op_replacing(COL_PENDING, &op, &removed).await?;
            retried = true;
            drop(guards);
            for &(column, old_id) in &removed {
                if column == COL_DEAD_LETTER {
                    clear_op_errors(old_id);
                }
            }
            mark_retried_feed_messages(&op).await?;
        }
    }
    if refresh_status {
        refresh_sync_status().await;
    }
    if notify_queue && retried {
        notify_sync();
    }
    Ok(retried)
}

pub async fn retry_from_dead_letter(id: u64) -> Result<()> {
    retry_from_dead_letter_inner(id, true, true, 0)
        .await
        .map(|_| ())
}

/// Reconnect-retry stagger step: dead-lettered op `i` (id order) is
/// re-enqueued with `scheduled_at = now + (i + 1) * DLQ_RECONNECT_STAGGER_MS`
/// (capped at [`config::sync::MAX_BACKOFF_MS`]), so one DHT-ready edge moves
/// the whole lane back to pending but only the first few become execution-
/// ready immediately; the rest trickle through the ordinary wake-scheduler
/// chain instead of instantly re-burning their (already spent) retry budget
/// in one unbounded reconnect burst. Config-promotion candidate.
pub const DLQ_RECONNECT_STAGGER_MS: u64 = config::sync::BACKOFF_BASE_MS;

/// Moves ALL dead-lettered ops back to the pending queue for retry.
/// Manual (UI/AI) path: ops become ready immediately. The reconnect path is
/// [`schedule_dead_letter_reconnect_retries`].
///
/// Eligibility is deliberately not derived from `last_error`: identical text
/// can hide a resolved cause (the peer came back online), so every row is
/// re-enqueued with `attempts = 0`. What bounds the cost of a lane full of
/// permanently failing ops is [`config::sync::MAX_DEAD_LETTERS`] — one
/// retry-all re-reads, re-enqueues and re-budgets at most that many rows, not
/// one per row ever dead-lettered. Fan-out is chunk-bounded (see
/// `bulk_dead_letter_op`).
pub async fn retry_all_dead_letters() -> Result<u32> {
    let ids: Vec<u64> = list_dead_letter().await?.iter().map(|op| op.id).collect();
    let had_ids = !ids.is_empty();
    let retried = if had_ids {
        bulk_dead_letter_op(ids, "Failed to retry dead-lettered op", |id| {
            retry_from_dead_letter_inner(id, false, false, 0)
        })
        .await
    } else {
        0
    };
    if had_ids {
        refresh_sync_status().await;
        if retried > 0 {
            notify_sync();
        }
    }
    Ok(retried)
}

/// Reconnect-path dead-letter retry (DHT-ready edge): re-enqueues every
/// dead-lettered op with a fresh budget but a staggered `scheduled_at`
/// backoff (see [`DLQ_RECONNECT_STAGGER_MS`]), then arms the existing wake
/// scheduler at the earliest staggered time. Sequential per-id moves (lane
/// is capped at [`config::sync::MAX_DEAD_LETTERS`]) keep the edge bounded;
/// a per-id failure is reported and skipped, never aborting the batch.
pub async fn schedule_dead_letter_reconnect_retries() -> Result<u32> {
    let ids: Vec<u64> = list_dead_letter().await?.iter().map(|op| op.id).collect();
    if ids.is_empty() {
        return Ok(0);
    }
    let now = now_epoch_millis();
    let mut earliest: Option<u64> = None;
    let mut scheduled = 0u32;
    for (index, id) in ids.iter().enumerate() {
        let step = (index as u64).saturating_add(1);
        let delay_ms = step
            .saturating_mul(DLQ_RECONNECT_STAGGER_MS)
            .min(config::sync::MAX_BACKOFF_MS);
        let scheduled_at = now.saturating_add(delay_ms);
        match retry_from_dead_letter_inner(*id, false, false, scheduled_at).await {
            Ok(true) => {
                scheduled = scheduled.saturating_add(1);
                earliest = Some(earliest.map_or(scheduled_at, |e| e.min(scheduled_at)));
            }
            Ok(false) => {}
            Err(error) => {
                report_nonfatal(
                    "sync.pending_ops",
                    "Failed to schedule dead-lettered op for reconnect retry",
                    error,
                );
            }
        }
    }
    if scheduled > 0 {
        refresh_sync_status().await;
        if let Some(at) = earliest {
            crate::sync::queue::get_sync_queue().schedule_wake_if_earlier_inner(at);
        }
        notify_sync();
    }
    Ok(scheduled)
}

async fn dismiss_from_dead_letter_inner(id: u64, refresh_status: bool) -> Result<bool> {
    let mut dismissed = false;
    if let Some(initial) = load_op_opt(COL_DEAD_LETTER, id).await? {
        let guards = lock_related_dedup_keys(&initial, None).await;
        if let Some(op) = load_op_opt(COL_DEAD_LETTER, id).await? {
            // A same-id pending row is a newer owner that happens to share
            // the id space slot: dismissing the dead-letter residue must not
            // delete it, so only the dead-letter row goes. Otherwise both
            // lanes' residue is completed away together.
            if load_op_opt(COL_PENDING, id).await?.is_some() {
                delete_row_or_mark_cleanup(
                    COL_DEAD_LETTER,
                    &op,
                    "Stored durable cleanup marker while dismissing stale dead-letter residue",
                    "Failed to dismiss stale dead-letter residue",
                )
                .await?;
            } else {
                complete_locked(&op).await?;
            }
            clear_op_errors(id);
            dismissed = true;
        }
        drop(guards);
    }
    if refresh_status {
        refresh_sync_status().await;
    }
    Ok(dismissed)
}

pub async fn dismiss_from_dead_letter(id: u64) -> Result<()> {
    dismiss_from_dead_letter_inner(id, true).await.map(|_| ())
}

/// Evicts the oldest dead-letter rows past [`config::sync::MAX_DEAD_LETTERS`].
///
/// Called after a row is dead-lettered, so the lane cannot grow without bound:
/// ids come from a monotonic counter, so id order is creation order and the
/// oldest rows go first. Removal goes through the regular dismiss path — the
/// same per-row locking, row deletion and status refresh as a user pressing
/// Dismiss — so there is only one way a dead-letter row leaves the queue.
/// What that costs the user is spelled out on [`config::sync::MAX_DEAD_LETTERS`].
///
/// Runs outside the dead-lettering caller's dedup locks: a victim usually has
/// a different dedup key, and taking its locks while holding another op's
/// would order two lock sets against each other.
pub(super) async fn evict_overflow_dead_letters() {
    let dead = match list_dead_letter().await {
        Ok(rows) => rows,
        Err(error) => {
            report_nonfatal(
                "sync.pending_ops",
                "Failed to load dead-letter rows for overflow eviction",
                error,
            );
            return;
        }
    };
    // `list_dead_letter` is id-sorted, i.e. creation order.
    let excess = dead.len().saturating_sub(config::sync::MAX_DEAD_LETTERS);
    if excess == 0 {
        return;
    }
    let victims: Vec<u64> = dead.iter().take(excess).map(|op| op.id).collect();
    let evicted = bulk_dead_letter_op(
        victims,
        "Failed to evict an over-cap dead-letter row",
        |id| dismiss_from_dead_letter_inner(id, false),
    )
    .await;
    if evicted > 0 {
        refresh_sync_status().await;
    }
}

pub async fn dismiss_all_dead_letters() -> Result<u32> {
    let ids: Vec<u64> = list_dead_letter().await?.iter().map(|op| op.id).collect();
    let had_ids = !ids.is_empty();
    let dismissed = if had_ids {
        bulk_dead_letter_op(ids, "Failed to dismiss dead-lettered op", |id| {
            dismiss_from_dead_letter_inner(id, false)
        })
        .await
    } else {
        0
    };
    if had_ids {
        refresh_sync_status().await;
    }
    Ok(dismissed)
}

/// Bounded chunk size for bulk dead-letter fan-out.
const BULK_DEAD_LETTER_CHUNK: usize = 8;

/// Fans out a per-id async operation over all dead-letter ids in bounded
/// chunks (never one unbounded `map_concurrent` over the whole lane).
/// Returns the count of successful operations.
async fn bulk_dead_letter_op<F>(ids: Vec<u64>, failure_context: &'static str, per_id_fn: F) -> u32
where
    F: AsyncFn(u64) -> Result<bool> + Clone + 'static,
{
    let mut succeeded = 0u32;
    for chunk in ids.chunks(BULK_DEAD_LETTER_CHUNK) {
        let results = map_concurrent(chunk.to_vec(), per_id_fn.clone()).await;
        for result in results {
            match result {
                Ok(true) => succeeded = succeeded.saturating_add(1),
                Ok(false) => {}
                Err(error) => {
                    report_nonfatal("sync.pending_ops", failure_context, error);
                }
            }
        }
    }
    succeeded
}
