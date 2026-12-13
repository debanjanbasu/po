//! Pending operations queue for offline-first sync.
//!
//! Operations are persisted to `TableDB` when offline and processed when network
//! becomes available. Failed operations after max retries move to dead-letter queue.
//! `TableDB` is the durable store; an in-memory index (see `index` module)
//! is built once at first load via the existing crash-residue prune path in
//! `storage` and then kept current by the storage primitives, so enqueue /
//! count / list-ready / drain paths are O(1) index deltas with no per-call
//! full decode. The two-column persistence format is unchanged.
//! See also: docs/sync-pipeline.md.

mod dead_letter;
mod flow;
#[allow(clippy::redundant_pub_crate)]
// effective vis capped by private `sync`; `crate::storage` consumes via re-export
pub(crate) mod index;
mod storage;

use std::{
    sync::Arc,
    sync::atomic::{AtomicU64, Ordering},
};

use anyhow::{Result, anyhow};
use tokio::sync::OwnedMutexGuard;

use crate::{
    helpers::{framing, store_lock::lock_store},
    models::pending_operation::{DedupTarget, OpType, PendingOperation},
    storage::{
        background_errors::{clear_op_errors, report_nonfatal},
        sync_status::refresh_sync_status,
    },
};

pub use dead_letter::{
    dismiss_all_dead_letters, dismiss_from_dead_letter, retry_all_dead_letters,
    retry_from_dead_letter, schedule_dead_letter_reconnect_retries,
};
pub use flow::{complete, complete_matching, enqueue, move_to_dead_letter, update_op};
#[allow(clippy::redundant_pub_crate)]
pub(crate) use index::{counts_cached, is_loaded, load_op_opt};
use storage::{delete_both_rows, delete_op, store_op, store_op_replacing};

pub const PENDING_OPS_TABLE: &str = "po_pending_ops";
pub const PENDING_OPS_COLS: u32 = 2;
pub const COL_PENDING: u32 = 0;
pub const COL_DEAD_LETTER: u32 = 1;

const COMPLETION_MARKER_PREFIX: &str = "[completed-op]";
const COMPLETION_MARKER_MESSAGE: &str =
    "[completed-op] Completed successfully before queue-row cleanup finished";
const ROW_CLEANUP_MARKER_PREFIX: &str = "[cleanup-row]";
const ROW_CLEANUP_MARKER_MESSAGE: &str =
    "[cleanup-row] Removing stale queue residue after partial cleanup failure";

// ---------------------------------------------------------------------------
// Key helpers
// ---------------------------------------------------------------------------

pub const fn id_to_key(id: u64) -> [u8; 8] {
    id.to_le_bytes()
}

pub fn key_to_id(key: &[u8]) -> Option<u64> {
    <[u8; 8]>::try_from(key).map_or_else(
        |_| {
            report_nonfatal(
                "sync.pending_ops",
                "Malformed op key (expected 8 bytes)",
                format!("len={}", key.len()),
            );
            None
        },
        |arr| Some(u64::from_le_bytes(arr)),
    )
}

/// Dedup key: `(account_id, op_type, target)`. The target prevents
/// conversation ops for different records from squashing each other.
pub(super) type DedupKey = (Arc<str>, OpType, Option<DedupTarget>);

pub(super) fn dedup_key_for(op: &PendingOperation) -> DedupKey {
    (op.identity_key.clone(), op.op_type, op.dedup_target())
}

fn dedup_lock_key(dedup_key: &DedupKey) -> Vec<u8> {
    let mut key = Vec::from(&b"sync.pending_ops.dedup\0"[..]);
    key.extend_from_slice(dedup_key.0.as_ref().as_bytes());
    key.push(0);
    // Small-integer OpType discriminant instead of `format!("{:?}")`: this
    // runs per squashable op on both enqueue and completion (hot path).
    key.push(dedup_key.1.discriminant());
    key.push(0);
    // Length-prefix each string so no pair of keys can serialize to the same
    // bytes (a peer key ending in the same bytes as a manifest key).
    match dedup_key.2.as_ref() {
        Some(DedupTarget::Target(target)) => {
            key.push(0);
            framing::push_str(&mut key, target);
        }
        Some(DedupTarget::Invite { peer, manifest }) => {
            key.push(1);
            framing::push_str(&mut key, peer);
            framing::push_str(&mut key, manifest);
        }
        None => {}
    }
    key
}

async fn lock_dedup_keys(keys: Vec<DedupKey>) -> Vec<OwnedMutexGuard<()>> {
    let mut serialized: Vec<Vec<u8>> = keys.iter().map(dedup_lock_key).collect();
    serialized.sort();
    serialized.dedup();

    let mut guards = Vec::with_capacity(serialized.len());
    for key in serialized {
        guards.push(lock_store(&key).await);
    }
    guards
}

async fn lock_related_dedup_keys(
    op: &PendingOperation,
    old_op: Option<&PendingOperation>,
) -> Vec<OwnedMutexGuard<()>> {
    let mut keys = vec![dedup_key_for(op)];
    if let Some(old) = old_op {
        keys.push(dedup_key_for(old));
    }
    let mut guards = lock_dedup_keys(keys).await;
    let mut row_key = Vec::from(&b"sync.pending_ops.op\0"[..]);
    row_key.extend_from_slice(&id_to_key(op.id));
    guards.push(lock_store(&row_key).await);
    guards
}

const fn column_name(column: u32) -> &'static str {
    if column == COL_PENDING {
        "pending"
    } else {
        "dead-letter"
    }
}

fn completion_marker(op: &PendingOperation) -> PendingOperation {
    let mut marker = op.clone();
    marker.last_error = COMPLETION_MARKER_MESSAGE.to_string();
    marker.scheduled_at = u64::MAX;
    marker
}

fn row_cleanup_marker(op: &PendingOperation, column: u32) -> PendingOperation {
    let mut marker = op.clone();
    marker.last_error = format!("{ROW_CLEANUP_MARKER_MESSAGE} ({})", column_name(column));
    marker.scheduled_at = u64::MAX;
    marker
}

fn is_completion_marker(op: &PendingOperation) -> bool {
    op.scheduled_at == u64::MAX && op.last_error.starts_with(COMPLETION_MARKER_PREFIX)
}

fn is_row_cleanup_marker(op: &PendingOperation) -> bool {
    op.scheduled_at == u64::MAX && op.last_error.starts_with(ROW_CLEANUP_MARKER_PREFIX)
}

async fn persist_completion_marker(op: &PendingOperation) -> Result<()> {
    let marker = completion_marker(op);
    match store_op(COL_PENDING, &marker).await {
        Ok(()) => Ok(()),
        Err(pending_error) => store_op(COL_DEAD_LETTER, &marker).await.map_err(|dead_letter_error| {
            anyhow!(
                "failed to persist completion marker: pending={pending_error:#}; dead_letter={dead_letter_error:#}"
            )
        }),
    }
}

async fn persist_row_cleanup_marker(column: u32, op: &PendingOperation) -> Result<()> {
    store_op(column, &row_cleanup_marker(op, column)).await
}

async fn delete_row_or_mark_cleanup(
    column: u32,
    op: &PendingOperation,
    marked_context: &'static str,
    failure_context: &'static str,
) -> Result<()> {
    match delete_op(column, op.id).await {
        Ok(()) => Ok(()),
        Err(delete_error) => match persist_row_cleanup_marker(column, op).await {
            Ok(()) => {
                report_nonfatal(
                    "sync.pending_ops",
                    marked_context,
                    format!("id={}: {delete_error:#}", op.id),
                );
                Ok(())
            }
            Err(marker_error) => Err(anyhow!(
                "{failure_context}: id={}: delete={delete_error:#}; marker={marker_error:#}",
                op.id
            )),
        },
    }
}

// ---------------------------------------------------------------------------
// Sequence counter
// ---------------------------------------------------------------------------

/// Safety gap added to the persisted max sequence number on the first load
/// after restart. Prevents duplicate sequence numbers if ops were enqueued
/// but not fully persisted before a crash.
///
/// Combined with the `+1` offset in `next_sequence_number`, the first
/// sequence number issued after seeding is at least `max_persisted + 101`,
/// providing ≥101 slots of crash safety.
pub(super) const SEQ_RESTART_GAP: u64 = 100;

/// Monotonic sequence counter — seeded from the first queue load's persisted
/// maximum, no `TableDB` I/O in the mint itself.
pub(super) static SEQ_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn next_sequence_number() -> u64 {
    SEQ_COUNTER.fetch_add(1, Ordering::Acquire) + 1
}

// ---------------------------------------------------------------------------
// Queries
// ---------------------------------------------------------------------------

/// Queue lengths from the in-memory index's atomic mirrors (built on first
/// load); overflow clamps via `capnp_u32` in `counts_cached`.
pub async fn queue_counts() -> (u32, u32) {
    if let Err(error) = index::ensure_loaded().await {
        report_nonfatal("sync.pending_ops", "Failed to count queue rows", error);
        return (0, 0);
    }
    index::counts_cached()
}

pub async fn list_dead_letter() -> Result<Vec<PendingOperation>> {
    index::dead_snapshot().await
}

pub async fn list_pending() -> Result<Vec<PendingOperation>> {
    index::pending_snapshot().await
}

/// Whether any pending op is ready to run at `now`.
pub async fn has_ready_pending(now: u64) -> bool {
    match index::ensure_loaded().await {
        Ok(()) => index::has_ready(now).await,
        Err(error) => {
            report_nonfatal(
                "sync.pending_ops",
                "Failed to check for ready pending ops",
                error,
            );
            false
        }
    }
}

/// Returns currently ready pending ops (`scheduled_at <= now`) plus the next
/// wake timestamp for the earliest future-scheduled op, if any. Ops come
/// back in (`scheduled_at`, `sequence_number`, id) order.
pub async fn list_ready_pending(now: u64) -> Result<(Vec<PendingOperation>, Option<u64>)> {
    index::ready(now).await
}

/// Returns `true` if this op is still the current owner of its pending queue
/// row: the indexed row exists with the same `id` + `sequence_number`. A
/// squash replaces the row under a fresh id, and the first-load prune
/// removes dedup losers, so the single-row check is the whole test. A failed
/// first load reads as not-owned (the caller skips this dispatch; the op is
/// retried on a later drain).
pub async fn owns_queue_row(op: &PendingOperation) -> bool {
    match index::ensure_loaded().await {
        Ok(()) => index::owns_pending(op.id, op.sequence_number),
        Err(error) => {
            report_nonfatal(
                "sync.pending_ops",
                "Failed to verify queue-row ownership",
                format!("id={}: {error:#}", op.id),
            );
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Account cleanup
// ---------------------------------------------------------------------------

pub async fn delete_all_for_account(_username: &str, account_id: &str) -> Result<()> {
    let pending = list_pending().await?;
    let dead_letter = list_dead_letter().await?;
    // Rows are matched on the persisted identity key alone; ids are globally
    // unique, so no other account's row can be swept in.
    let pending_rows: Vec<PendingOperation> = pending
        .into_iter()
        .filter(|op| op.identity_key.as_ref() == account_id)
        .collect();
    let dead_letter_rows: Vec<PendingOperation> = dead_letter
        .into_iter()
        .filter(|op| op.identity_key.as_ref() == account_id)
        .collect();

    // Pending lane first (matching prior ordering), then dead-letter.
    let pending_removed = purge_lane(
        COL_PENDING,
        pending_rows,
        "Stored durable pending cleanup marker during account cleanup",
        "Failed to durably clean pending row during account cleanup",
    )
    .await?;
    // The account is gone — its dead-letter notices must not outlive it.
    let dead_letter_removed = purge_lane(
        COL_DEAD_LETTER,
        dead_letter_rows,
        "Stored durable dead-letter cleanup marker during account cleanup",
        "Failed to durably clean dead-letter row during account cleanup",
    )
    .await?;

    if pending_removed || dead_letter_removed {
        refresh_sync_status().await;
    }
    Ok(())
}

/// Durably removes one lane's rows for a deleted account and clears per-op
/// error notices for every row actually removed.
async fn purge_lane(
    column: u32,
    rows: Vec<PendingOperation>,
    marked_context: &'static str,
    failure_context: &'static str,
) -> Result<bool> {
    let mut removed_any = false;
    for op in rows {
        let _guards = lock_related_dedup_keys(&op, None).await;
        delete_row_or_mark_cleanup(column, &op, marked_context, failure_context).await?;
        clear_op_errors(op.id);
        removed_any = true;
    }
    Ok(removed_any)
}
