//! Snapshot-screen state and per-surface operations for the Data &
//! Backups page. Packing/restore planning lives in
//! `storage::backup_restore`; this module owns only the UI surfaces and
//! the snapshot-history dispatch over them.

use anyhow::Result as AnyhowResult;
use dioxus::prelude::Signal;

use crate::{
    chat::{contact::ContactList, conversation::ConversationIndex},
    models::totp::TotpTokenList,
    storage::{
        backup::BackupSection,
        backup_restore::{BackupSections, load_and_pack},
        snapshots::{self, SnapshotEntry},
        store_trait::{CrdtModel, load_local},
    },
};

/// The three user-data surfaces surfaced by the export and snapshot UIs.
///
/// Single source of truth replacing the former parallel `SnapshotTab` /
/// `ExportMode` enums; dispatch goes through each surface's model type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SyncSurface {
    Totp,
    Contacts,
    Conversations,
}

impl SyncSurface {
    /// All surfaces in UI display order.
    pub(super) const ALL: [Self; 3] = [Self::Totp, Self::Contacts, Self::Conversations];

    /// Tab / button label.
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Totp => "TOTP",
            Self::Contacts => "Contacts",
            Self::Conversations => "Conversations",
        }
    }

    /// Filename for a single-surface backup download.
    pub(super) const fn filename(self) -> &'static str {
        match self {
            Self::Totp => "po-totp.pobk",
            Self::Contacts => "po-contacts.pobk",
            Self::Conversations => "po-chats.pobk",
        }
    }
}

/// List archived snapshots for a surface.
pub(super) async fn list_surface_snapshots(
    surface: SyncSurface,
    key: &[u8],
) -> AnyhowResult<Vec<SnapshotEntry>> {
    match surface {
        SyncSurface::Totp => snapshots::list_snapshots::<TotpTokenList>(key).await,
        SyncSurface::Contacts => snapshots::list_snapshots::<ContactList>(key).await,
        SyncSurface::Conversations => snapshots::list_snapshots::<ConversationIndex>(key).await,
    }
}

/// Restore a surface's model to the snapshot captured at `timestamp`.
///
/// Returns `false` when the device was already at that snapshot.
pub(super) async fn restore_surface_snapshot(
    surface: SyncSurface,
    key: &[u8],
    timestamp: u64,
) -> AnyhowResult<bool> {
    match surface {
        SyncSurface::Totp => snapshots::restore_to_snapshot::<TotpTokenList>(key, timestamp).await,
        SyncSurface::Contacts => {
            snapshots::restore_to_snapshot::<ContactList>(key, timestamp).await
        }
        SyncSurface::Conversations => {
            snapshots::restore_to_snapshot::<ConversationIndex>(key, timestamp).await
        }
    }
}

/// Load a surface's model from local storage and pack it into a backup
/// section (single-surface exports).
pub(super) async fn pack_surface(
    surface: SyncSurface,
    key: &[u8],
) -> Result<BackupSection, String> {
    match surface {
        SyncSurface::Totp => load_and_pack::<TotpTokenList>(key).await,
        SyncSurface::Contacts => load_and_pack::<ContactList>(key).await,
        SyncSurface::Conversations => load_and_pack::<ConversationIndex>(key).await,
    }
}

/// Load a surface's model and create a manual snapshot of it.
pub(super) async fn create_surface_snapshot(
    surface: SyncSurface,
    key: &[u8],
) -> Result<(), String> {
    match surface {
        SyncSurface::Totp => create_model_snapshot::<TotpTokenList>(key).await,
        SyncSurface::Contacts => create_model_snapshot::<ContactList>(key).await,
        SyncSurface::Conversations => create_model_snapshot::<ConversationIndex>(key).await,
    }
}

/// Load a model and create a manual snapshot for it.
async fn create_model_snapshot<T: CrdtModel>(key: &[u8]) -> Result<(), String> {
    let v = load_local::<T>(key)
        .await
        .map_err(|e| format!("Failed to load {}: {e}", T::DISPLAY_NAME))?;
    snapshots::create_manual_snapshot::<T>(key, &v)
        .await
        .map_err(|e| format!("Failed to create snapshot: {e}"))?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct ImportState {
    pub(super) file_bytes: Signal<Option<Vec<u8>>>,
    pub(super) password: Signal<String>,
    pub(super) error: Signal<Option<String>>,
    pub(super) importing: Signal<bool>,
    pub(super) sections: Signal<Option<BackupSections>>,
    pub(super) success: Signal<bool>,
}
