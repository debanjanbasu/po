//! Core queue-row flow: squash-aware enqueue under dedup locks, completion
//! markers, and pending-to-dead-letter transitions.
//!
//! Every sibling lookup is an in-memory filter over `load_all_rows` taken
//! under the dedup lock; the write itself is one atomic batch.

use anyhow::{Result, anyhow};
use veilid_core::bytes::Bytes;

use crate::{
    config,
    models::pending_operation::{OpType, PendingOperation},
    storage::{
        background_errors::{clear_op_errors, report_nonfatal},
        sync_status::refresh_sync_status,
    },
    sync::queue as sync_queue,
};

use super::{
    COL_DEAD_LETTER, COL_PENDING, dedup_key_for, delete_both_rows, list_dead_letter, list_pending,
    load_all_rows, load_op_opt, lock_related_dedup_keys, next_sequence_number,
    persist_completion_marker, store_op, store_op_replacing,
};

/// Rows superseded by one operation, in both queue lanes.
///
/// The dead-letter lane may hold several rows for one dedup key, so the
/// result is sorted and deduplicated before it reaches the atomic batch
/// write.
pub(super) fn removed_queue_rows(ids: impl IntoIterator<Item = u64>) -> Vec<(u32, u64)> {
    let mut removed: Vec<(u32, u64)> = ids
        .into_iter()
        .flat_map(|id| [(COL_PENDING, id), (COL_DEAD_LETTER, id)])
        .collect();
    removed.sort_unstable();
    removed.dedup();
    removed
}

/// Expands a feed operation's covered message ids with those of the rows it
/// supersedes, so one publish still covers every displaced message.
pub(super) fn merged_feed_payload<'a>(
    op: &PendingOperation,
    superseded: impl IntoIterator<Item = &'a PendingOperation>,
) -> Result<Bytes> {
    let mut message_ids: Vec<_> = op.conv_feed_message_ids()?.collect();
    for old in superseded {
        message_ids.extend(old.conv_feed_message_ids()?);
    }
    Ok(PendingOperation::conv_feed_payload(message_ids))
}

/// Whether `op` still owns its stored pending row (same id + sequence).
async fn owns_stored_pending(op: &PendingOperation) -> Result<bool> {
    Ok(load_op_opt(COL_PENDING, op.id)
        .await?
        .is_some_and(|stored| stored.sequence_number == op.sequence_number))
}

pub async fn enqueue(mut op: PendingOperation) -> Result<()> {
    let _guards = lock_related_dedup_keys(&op, None).await;
    let (pending, dead_letter) = load_all_rows().await?;

    // An op minted before the first load seeded the counters can carry an
    // id/sequence a persisted row already owns. Remint both (the dedup key
    // deliberately excludes id/sequence, so the locks above still cover the
    // fresh identity). A re-enqueue of an already-stored row matches itself
    // and is left alone.
    let stale_mint = pending.iter().chain(&dead_letter).any(|row| {
        (row.id == op.id && row.sequence_number != op.sequence_number)
            || (row.sequence_number == op.sequence_number && row.id != op.id)
    });
    if stale_mint {
        let fresh = PendingOperation::new(
            &op.username,
            op.op_type,
            op.payload.clone(),
            next_sequence_number(),
        );
        op.id = fresh.id;
        op.sequence_number = fresh.sequence_number;
    }

    let key = dedup_key_for(&op);
    let existing: Vec<&PendingOperation> = pending
        .iter()
        .filter(|row| dedup_key_for(row) == key)
        .collect();
    let dead_siblings: Vec<&PendingOperation> = dead_letter
        .iter()
        .filter(|row| dedup_key_for(row) == key)
        .collect();

    if op.op_type == OpType::ConvFeedSync {
        // Only a feed squash needs the incumbent row's message ids.
        let existing_op = if let Some(id) = existing {
            load_op_opt(COL_PENDING, id).await?
        } else {
            None
        };
        let payload = merged_feed_payload(&op, existing_op.iter().chain(&dead_letters))?;
        op.payload = payload;
    }

    let removed = removed_queue_rows(
        existing
            .iter()
            .map(|old| old.id)
            .filter(|old_id| *old_id != op.id)
            .chain(dead_siblings.iter().map(|old| old.id)),
    );
    store_op_replacing(COL_PENDING, &op, &removed).await?;
    refresh_sync_status().await;

    for &(column, id) in &removed {
        if column == COL_DEAD_LETTER {
            clear_op_errors(id);
        }
    }
    sync_queue::get_sync_queue().notify_enqueue();
    Ok(())
}

/// Persists an updated pending row. `prior` is the row copy the caller
/// already holds (from its own load or an earlier mutation); when `None`,
/// the stored row is loaded here as a fallback. An op that no longer owns
/// its stored row (squashed while executing) is skipped silently.
pub async fn update_op(op: PendingOperation, prior: Option<&PendingOperation>) -> Result<()> {
    let owned_prior;
    let prior = if let Some(prior) = prior {
        Some(prior)
    } else {
        owned_prior = load_op_opt(COL_PENDING, op.id).await?;
        owned_prior.as_ref()
    };
    let _guards = lock_related_dedup_keys(&op, prior).await;
    if !owns_stored_pending(&op).await? {
        return Ok(());
    }
    store_op(COL_PENDING, &op).await
}

pub async fn complete(op: &PendingOperation) -> Result<()> {
    let _guards = lock_related_dedup_keys(op, None).await;
    complete_locked(op).await
}

pub(super) async fn complete_locked(op: &PendingOperation) -> Result<()> {
    complete_locked_inner(op).await?;
    refresh_sync_status().await;
    Ok(())
}

async fn complete_locked_inner(op: &PendingOperation) -> Result<()> {
    if let Err(delete_error) = delete_both_rows(op.id).await {
        persist_completion_marker(op).await.map_err(|marker_error| {
            anyhow!(
                "failed to persist completion marker for id={}: delete={delete_error:#}; marker={marker_error:#}",
                op.id
            )
        })?;
        report_nonfatal(
            "sync.pending_ops",
            "Stored durable completion marker after queue-row cleanup failed",
            format!("id={}: {delete_error:#}", op.id),
        );
    }
    Ok(())
}

/// Completes every queued operation matching `pred`, scanning both the
/// pending queue and the dead-letter queue. Returns the number completed.
pub async fn complete_matching(pred: impl Fn(&PendingOperation) -> bool) -> Result<usize> {
    let mut matching: Vec<PendingOperation> = list_pending()
        .await?
        .into_iter()
        .filter(|op| pred(op))
        .collect();
    matching.extend(list_dead_letter().await?.into_iter().filter(|op| pred(op)));
    matching.sort_unstable_by_key(|op| op.id);
    matching.dedup_by_key(|op| op.id);

    let mut completed = 0;
    for op in &matching {
        let result = {
            let _guards = lock_related_dedup_keys(op, None).await;
            complete_locked_inner(op).await
        };
        if let Err(error) = result {
            // A failed op keeps its queue row and is completed by a later
            // matching pass; don't let one transient cleanup failure block
            // the rest of the batch.
            report_nonfatal(
                "sync.pending_ops",
                "Failed to complete matching queue op; continuing with remaining",
                error,
            );
            continue;
        }
        completed += 1;
    }
    refresh_sync_status().await;
    Ok(completed)
}

/// Moves an op to the dead-letter queue. Returns `true` when the op was
/// actually dead-lettered, `false` when it no longer owns its queue row (a
/// newer op superseded it) — callers must not apply dead-letter side effects
/// (e.g. marking messages failed) in that case.
pub async fn move_to_dead_letter(op: &PendingOperation) -> Result<bool> {
    let guards = lock_related_dedup_keys(op, None).await;
    if !owns_stored_pending(op).await? {
        return Ok(false);
    }

    store_op_replacing(COL_DEAD_LETTER, op, &[(COL_PENDING, op.id)]).await?;
    refresh_sync_status().await;

    // Release this op's dedup locks before evicting: a victim usually has a
    // different dedup key, and acquiring it under these would order two lock
    // sets against each other (see `evict_overflow_dead_letters`).
    drop(guards);
    super::dead_letter::evict_overflow_dead_letters().await;

    // Harness seam: the op really moved to the dead-letter column, so the
    // harness can watch the DLQ grow. The op type and attempt count are
    // not secrets; the payload and error text are never logged here.
    config::e2e::event!(
        "dead_lettered",
        op = op.op_type.display_name(),
        attempts = op.attempts
    );

    Ok(true)
}
