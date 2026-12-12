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
    list_dead_letter, load_all_rows, load_op_opt, lock_related_dedup_keys, store_op_replacing,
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
) -> Result<bool> {
    let mut retried = false;
    if let Some(initial) = load_op_opt(COL_DEAD_LETTER, id).await? {
        let guards = lock_related_dedup_keys(&initial, None).await;
        if let Some(mut op) = load_op_opt(COL_DEAD_LETTER, id).await? {
            let (pending, dead_letter) = load_all_rows().await?;
            let key = dedup_key_for(&op);
            let pending_owner = pending
                .iter()
                .filter(|row| dedup_key_for(row) == key)
                .max_by_key(|row| (row.sequence_number, row.id));
            let dead_siblings: Vec<&PendingOperation> = dead_letter
                .iter()
                .filter(|row| dedup_key_for(row) == key)
                .collect();

            if op.op_type == OpType::ConvFeedSync {
                let payload = merged_feed_payload(
                    &op,
                    pending_owner
                        .into_iter()
                        .chain(dead_siblings.iter().copied()),
                )?;
                op.payload = payload;
            }
            let removed = removed_queue_rows(
                iter::once(id)
                    .chain(pending_owner.map(|owner| owner.id))
                    .chain(dead_siblings.iter().map(|old| old.id)),
            );

            op.attempts = 0;
            op.last_error.clear();
            op.scheduled_at = 0;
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
    retry_from_dead_letter_inner(id, true, true)
        .await
        .map(|_| ())
}

/// Moves ALL dead-lettered ops back to the pending queue for retry.
/// Called on network reconnect so stale failures get a fresh chance.
///
/// Eligibility is deliberately not derived from `last_error`: identical text
/// can hide a resolved cause (the peer came back online), so every row is
/// re-enqueued with `attempts = 0`. What bounds the cost of a lane full of
/// permanently failing ops is [`config::sync::MAX_DEAD_LETTERS`] — one
/// reconnect re-reads, re-enqueues and re-budgets at most that many rows, not
/// one per row ever dead-lettered.
pub async fn retry_all_dead_letters() -> Result<u32> {
    run_bulk_session(retry_all_dead_letters_inner()).await
}

async fn retry_all_dead_letters_inner() -> Result<u32> {
    let snapshot_rows = list_dead_letter().await?;
    let ids: Vec<_> = snapshot_rows.iter().map(|op| op.id).collect();
    let snapshot = Arc::new(
        snapshot_rows
            .into_iter()
            .map(|op| (op.id, op))
            .collect::<HashMap<_, _>>(),
    );
    let had_ids = !ids.is_empty();
    let retried = if had_ids {
        bulk_dead_letter_op(ids, "Failed to retry dead-lettered op", |id| {
            retry_from_dead_letter_inner(id, false, false)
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
    run_bulk_session(dismiss_all_dead_letters_inner()).await
}

async fn dismiss_all_dead_letters_inner() -> Result<u32> {
    let ids: Vec<u64> = indexes()
        .read()
        .await
        .dead_letter
        .entries
        .iter()
        .copied()
        .collect();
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

/// Fans out a per-id async operation over all dead-letter ids, unbounded.
/// Returns the count of successful operations.
async fn bulk_dead_letter_op<F>(ids: Vec<u64>, failure_context: &'static str, per_id_fn: F) -> u32
where
    F: AsyncFn(u64) -> Result<bool> + Clone + 'static,
{
    if ids.is_empty() {
        return 0;
    }
    let results = map_concurrent(ids, per_id_fn).await;
    let mut succeeded = 0u32;
    for result in results {
        match result {
            Ok(true) => succeeded = succeeded.saturating_add(1),
            Ok(false) => {}
            Err(error) => {
                report_nonfatal("sync.pending_ops", failure_context, error);
            }
        }
    }

    succeeded
}
