//! In-memory index over the persisted pending-op rows.
//!
//! Built once at first load from the `super::storage` bulk loader (the
//! existing first-load crash-residue prune path), then kept current by the
//! storage primitives: every successful `store_op` / `store_op_replacing` /
//! `delete_op` / `delete_both_rows` call applies the matching delta here
//! under a brief write lock, after the atomic batch lands on disk. Queries
//! (counts, ready prefix, dedup siblings, single-row ownership) are O(1) or
//! O(result) index lookups instead of a full two-column rescan+decode.
//!
//! Invariants mirror the prune rules in `storage`:
//! - one live row per op id across both lanes (dead-letter shadows pending),
//! - marker rows (completion / row-cleanup) are never live ops: storing one
//!   evicts that id from the index,
//! - the ready set holds pending rows keyed by (`scheduled_at`,
//!   `sequence_number`, id) — the exact order `list_ready_pending` returns.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{
        LazyLock, RwLock,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::Result;
use tokio::sync::Mutex as AsyncMutex;

use crate::{
    backbone::{BackboneEvent, emit},
    helpers::{capnp::capnp_u32, store_lock::recover_poison},
    models::pending_operation::PendingOperation,
};

use super::{
    COL_DEAD_LETTER, COL_PENDING, DedupKey, dedup_key_for, is_completion_marker,
    is_row_cleanup_marker,
};

/// (`scheduled_at`, `sequence_number`, id) — the `list_ready_pending` order.
type ReadyKey = (u64, u64, u64);

#[derive(Default)]
pub(super) struct PendingIndex {
    pending: BTreeMap<u64, PendingOperation>,
    dead: BTreeMap<u64, PendingOperation>,
    by_dedup: HashMap<DedupKey, BTreeSet<(u32, u64)>>,
    seq_owner: HashMap<u64, u64>,
    ready: BTreeSet<ReadyKey>,
}

impl PendingIndex {
    fn build(pending: &[PendingOperation], dead: &[PendingOperation]) -> Self {
        let mut index = Self::default();
        for op in pending {
            index.insert(COL_PENDING, op);
        }
        for op in dead {
            index.insert(COL_DEAD_LETTER, op);
        }
        index
    }

    const fn lane_mut(&mut self, column: u32) -> &mut BTreeMap<u64, PendingOperation> {
        if column == COL_PENDING {
            &mut self.pending
        } else {
            &mut self.dead
        }
    }

    const fn lane(&self, column: u32) -> &BTreeMap<u64, PendingOperation> {
        if column == COL_PENDING {
            &self.pending
        } else {
            &self.dead
        }
    }

    fn remove(&mut self, column: u32, id: u64) -> Option<PendingOperation> {
        let op = self.lane_mut(column).remove(&id)?;
        let key = dedup_key_for(&op);
        let empty_dedup = self.by_dedup.get_mut(&key).is_some_and(|ids| {
            ids.remove(&(column, id));
            ids.is_empty()
        });
        if empty_dedup {
            self.by_dedup.remove(&key);
        }
        if self.seq_owner.get(&op.sequence_number) == Some(&id) {
            self.seq_owner.remove(&op.sequence_number);
        }
        if column == COL_PENDING {
            self.ready
                .remove(&(op.scheduled_at, op.sequence_number, op.id));
        }
        Some(op)
    }

    fn remove_id(&mut self, id: u64) {
        self.remove(COL_PENDING, id);
        self.remove(COL_DEAD_LETTER, id);
    }

    /// Inserts `op` in `column`, evicting any same-id row in either lane
    /// (one live row per id; dead-letter shadows pending, matching prune).
    fn insert(&mut self, column: u32, op: &PendingOperation) {
        self.remove_id(op.id);
        self.lane_mut(column).insert(op.id, op.clone());
        self.by_dedup
            .entry(dedup_key_for(op))
            .or_default()
            .insert((column, op.id));
        self.seq_owner.insert(op.sequence_number, op.id);
        if column == COL_PENDING {
            self.ready
                .insert((op.scheduled_at, op.sequence_number, op.id));
        }
    }

    fn get(&self, column: u32, id: u64) -> Option<&PendingOperation> {
        self.lane(column).get(&id)
    }

    fn pending_snapshot(&self) -> Vec<PendingOperation> {
        self.ready
            .iter()
            .filter_map(|&(_, _, id)| self.pending.get(&id).cloned())
            .collect()
    }

    fn dead_snapshot(&self) -> Vec<PendingOperation> {
        self.dead.values().cloned().collect()
    }

    /// Live rows sharing `key`, split by lane; each lane id-sorted.
    fn siblings(&self, key: &DedupKey) -> (Vec<PendingOperation>, Vec<PendingOperation>) {
        let mut pending = Vec::new();
        let mut dead = Vec::new();
        if let Some(rows) = self.by_dedup.get(key) {
            for &(column, id) in rows {
                if let Some(op) = self.lane(column).get(&id) {
                    if column == COL_PENDING {
                        pending.push(op.clone());
                    } else {
                        dead.push(op.clone());
                    }
                }
            }
        }
        (pending, dead)
    }

    fn has_ready(&self, now: u64) -> bool {
        self.ready
            .first()
            .is_some_and(|&(scheduled_at, _, _)| scheduled_at <= now)
    }

    /// Ready prefix in (`scheduled_at`, `sequence_number`, id) order plus
    /// the earliest future `scheduled_at`, if any — the exact
    /// `list_ready_pending` contract.
    fn ready(&self, now: u64) -> (Vec<PendingOperation>, Option<u64>) {
        let mut ready = Vec::new();
        let mut next_wake_at = None;
        for &(scheduled_at, _, id) in &self.ready {
            if scheduled_at > now {
                next_wake_at = Some(scheduled_at);
                break;
            }
            if let Some(op) = self.pending.get(&id) {
                ready.push(op.clone());
            }
        }
        (ready, next_wake_at)
    }

    fn owns_pending(&self, id: u64, sequence_number: u64) -> bool {
        self.pending
            .get(&id)
            .is_some_and(|op| op.sequence_number == sequence_number)
    }

    /// `true` when a live row already owns `id` under a different sequence
    /// (or `sequence_number` under a different id): the pre-first-load
    /// stale-mint shape `enqueue` remints against.
    fn mint_collision(&self, id: u64, sequence_number: u64) -> bool {
        let id_clash = self
            .pending
            .get(&id)
            .is_some_and(|op| op.sequence_number != sequence_number)
            || self
                .dead
                .get(&id)
                .is_some_and(|op| op.sequence_number != sequence_number);
        let seq_clash = self
            .seq_owner
            .get(&sequence_number)
            .is_some_and(|&owner| owner != id);
        id_clash || seq_clash
    }
}

// ---------------------------------------------------------------------------
// Global index state
// ---------------------------------------------------------------------------

static INDEX: LazyLock<RwLock<Option<PendingIndex>>> = LazyLock::new(|| RwLock::new(None));
static LOAD_LOCK: LazyLock<AsyncMutex<()>> = LazyLock::new(|| AsyncMutex::new(()));
static PENDING_COUNT: AtomicU64 = AtomicU64::new(0);
static DEAD_COUNT: AtomicU64 = AtomicU64::new(0);

fn sync_counts(index: &PendingIndex) {
    PENDING_COUNT.store(index.pending.len() as u64, Ordering::Release);
    DEAD_COUNT.store(index.dead.len() as u64, Ordering::Release);
}

/// Builds the index once from the persisted rows (first-load prune path in
/// `storage`); later calls return immediately. Concurrent first callers
/// queue on the load lock and reuse the winner's index.
pub(super) async fn ensure_loaded() -> Result<()> {
    if recover_poison(INDEX.read()).is_some() {
        return Ok(());
    }
    let _load_guard = LOAD_LOCK.lock().await;
    if recover_poison(INDEX.read()).is_some() {
        return Ok(());
    }
    let (pending, dead) = super::storage::load_all_rows_from_db().await?;
    let index = PendingIndex::build(&pending, &dead);
    sync_counts(&index);
    *recover_poison(INDEX.write()) = Some(index);
    let (pending, dead_letter) = counts_cached();
    emit(BackboneEvent::PendingOpsChanged {
        pending,
        dead_letter,
    });
    Ok(())
}

pub(crate) fn is_loaded() -> bool {
    recover_poison(INDEX.read()).is_some()
}

/// Derived lane counts from the atomic mirrors; valid once loaded.
pub(crate) fn counts_cached() -> (u32, u32) {
    (
        capnp_u32(usize::try_from(PENDING_COUNT.load(Ordering::Acquire)).unwrap_or(usize::MAX)),
        capnp_u32(usize::try_from(DEAD_COUNT.load(Ordering::Acquire)).unwrap_or(usize::MAX)),
    )
}

fn with_index_mut(f: impl FnOnce(&mut PendingIndex)) {
    // A store racing the first load lands on disk before the index is
    // built, so the builder's bulk read observes it — no delta needed.
    let applied = {
        let mut guard = recover_poison(INDEX.write());
        guard.as_mut().is_some_and(|index| {
            f(index);
            sync_counts(index);
            true
        })
    };
    if applied {
        let (pending, dead_letter) = counts_cached();
        emit(BackboneEvent::PendingOpsChanged {
            pending,
            dead_letter,
        });
    }
}

/// Applies one persisted store to the index. Marker rows evict their id.
pub(super) fn note_stored(column: u32, op: &PendingOperation) {
    if is_completion_marker(op) || is_row_cleanup_marker(op) {
        note_removed(column, op.id);
        return;
    }
    with_index_mut(|index| index.insert(column, op));
}

/// Applies one persisted replacing-store (destination + retired rows).
pub(super) fn note_replaced(column: u32, op: &PendingOperation, removed: &[(u32, u64)]) {
    with_index_mut(|index| {
        for &(removed_column, id) in removed {
            index.remove(removed_column, id);
        }
        index.insert(column, op);
    });
}

pub(super) fn note_removed(column: u32, id: u64) {
    with_index_mut(|index| {
        index.remove(column, id);
    });
}

pub(super) fn note_removed_both(id: u64) {
    with_index_mut(|index| {
        index.remove_id(id);
    });
}

/// Single-row lookup in the loaded index (callers ensure loaded first;
/// `load_op_opt` below does it for async callers).
pub(super) fn get(column: u32, id: u64) -> Option<PendingOperation> {
    recover_poison(INDEX.read())
        .as_ref()
        .and_then(|index| index.get(column, id).cloned())
}

pub(crate) async fn load_op_opt(column: u32, id: u64) -> Result<Option<PendingOperation>> {
    ensure_loaded().await?;
    Ok(get(column, id))
}

pub(super) async fn pending_snapshot() -> Result<Vec<PendingOperation>> {
    ensure_loaded().await?;
    Ok(recover_poison(INDEX.read())
        .as_ref()
        .map_or_else(Vec::new, PendingIndex::pending_snapshot))
}

pub(super) async fn dead_snapshot() -> Result<Vec<PendingOperation>> {
    ensure_loaded().await?;
    Ok(recover_poison(INDEX.read())
        .as_ref()
        .map_or_else(Vec::new, PendingIndex::dead_snapshot))
}

/// `(pending, dead)` siblings for one dedup key, from the loaded index.
pub(super) fn siblings(key: &DedupKey) -> (Vec<PendingOperation>, Vec<PendingOperation>) {
    let guard = recover_poison(INDEX.read());
    guard
        .as_ref()
        .map_or_else(|| (Vec::new(), Vec::new()), |index| index.siblings(key))
}

pub(super) async fn has_ready(now: u64) -> bool {
    if ensure_loaded().await.is_err() {
        return false;
    }
    recover_poison(INDEX.read())
        .as_ref()
        .is_some_and(|index| index.has_ready(now))
}

pub(super) async fn ready(now: u64) -> Result<(Vec<PendingOperation>, Option<u64>)> {
    ensure_loaded().await?;
    Ok(recover_poison(INDEX.read())
        .as_ref()
        .map_or_else(|| (Vec::new(), None), |index| index.ready(now)))
}

pub(super) fn mint_collision(id: u64, sequence_number: u64) -> bool {
    recover_poison(INDEX.read())
        .as_ref()
        .is_some_and(|index| index.mint_collision(id, sequence_number))
}

pub(super) fn owns_pending(id: u64, sequence_number: u64) -> bool {
    recover_poison(INDEX.read())
        .as_ref()
        .is_some_and(|index| index.owns_pending(id, sequence_number))
}
