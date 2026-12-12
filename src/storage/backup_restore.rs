//! Backup restore engine and export packing: builds a fully checked plan
//! from decrypted backup sections and applies it in Replace or Merge mode,
//! and packs local models into backup sections for export. The settings
//! screens own the UI state and call in here.

use std::collections::HashMap;

use anyhow::{Context, Result, anyhow, bail, ensure};
use dioxus::prelude::*;

use crate::{
    chat::{contact::ContactList, conversation::ConversationIndex, storage::import_all_raw},
    models::totp::TotpTokenList,
    session::phase::SESSION,
    sync::mutate::{MutationResult, mutate},
    user::ctx::UserCtx,
};

use super::{
    backup::{self, BackupSection},
    store_trait::{CrdtModel, SyncSurface, decode_snapshot, load_local, replace_local},
};

/// Decrypted backup sections awaiting merge/replace decision.
pub type BackupSections = Vec<(String, Vec<u8>)>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RestoreMode {
    Replace,
    Merge,
}

/// Everything a restore will apply — fully decoded and cross-checked before
/// any state mutates. A malformed or mislabeled backup fails here, with the
/// local store untouched.
#[derive(Default)]
pub struct RestorePlan {
    pub identity: Option<backup::IdentityBackup>,
    pub totp: Option<TotpTokenList>,
    pub contacts: Option<ContactList>,
    pub index: Option<ConversationIndex>,
    pub conversations: Option<Vec<(String, Vec<u8>)>>,
}

/// Decode every section up front and enforce structural invariants:
/// unknown/duplicate sections fail, and conversation data may only travel
/// with the index it must stay coherent with.
pub fn build_plan(sections: &BackupSections) -> Result<RestorePlan> {
    let mut plan = RestorePlan::default();
    for (model_id, data) in sections {
        let duplicate = match model_id.as_str() {
            backup::IDENTITY_SECTION_ID => plan
                .identity
                .replace(backup::IdentityBackup::decode(data).context("identity section")?)
                .is_some(),
            TotpTokenList::ID => {
                let value = decode_snapshot::<TotpTokenList>(data).context("totp section")?;
                plan.totp.replace(value).is_some()
            }
            ContactList::ID => {
                let value = decode_snapshot::<ContactList>(data).context("contacts section")?;
                plan.contacts.replace(value).is_some()
            }
            ConversationIndex::ID => {
                let value =
                    decode_snapshot::<ConversationIndex>(data).context("conversations section")?;
                plan.index.replace(value).is_some()
            }
            backup::CONVERSATIONS_DATA_SECTION_ID => {
                let items = backup::decode_kv_list(data).context("conversations_data section")?;
                // Row-level Cap'n Proto validation runs inside `import_all_raw`
                // on `spawn_blocking` before any lock or write takes place.
                plan.conversations.replace(items).is_some()
            }
            other => bail!("Unknown section: {other}"),
        };
        ensure!(!duplicate, "Backup has duplicate section: {model_id}");
    }
    ensure!(
        plan.conversations.is_none() || plan.index.is_some(),
        "Backup contains conversation data but no conversation index"
    );
    Ok(plan)
}

/// Strict account binding — runs before **any** section is applied.
///
/// A backup carrying an identity section may only restore into the session it
/// was exported from: username and account ID must be non-empty and match
/// exactly (blank or malformed fields fail closed). Partial exports
/// (TOTP/contacts/index) carry no identity section and restore into the
/// current session, except conversations-data, which requires identity.
/// The identity section's keypair must also verify against the session —
/// identity.toml is the same encrypted blob `po_session` already holds, so
/// this check is a decryption oracle (AEAD error means "wrong account"), not
/// a plaintext secret comparison.
pub fn verify_account_binding(ctx: &UserCtx, plan: &RestorePlan) -> Result<()> {
    let Some(identity) = &plan.identity else {
        ensure!(
            plan.conversations.is_none(),
            "Backup contains conversation data but no identity section"
        );
        return Ok(());
    };

    let matches = |field: &str, expected: &str| !field.is_empty() && field == expected;
    ensure!(
        matches(&identity.username, &ctx.username)
            && matches(&identity.account_id, &ctx.account_id)
            && (identity.dht_key.is_empty() || identity.dht_key == *ctx.dht_key),
        "This backup belongs to a different account"
    );
    Ok(())
}

/// Union `backup`'s missing items into `current` and advance its timestamp.
fn merge_backup<T: Clone>(
    current: &mut HashMap<String, T>,
    backup: &HashMap<String, T>,
    current_updated: &mut u64,
    backup_updated: u64,
) {
    for (key, value) in backup {
        current.entry(key.clone()).or_insert_with(|| value.clone());
    }
    *current_updated = (*current_updated).max(backup_updated);
}

/// One restorable model surface, borrowed from a [`RestorePlan`].
pub enum BackupModel<'a> {
    Totp(&'a TotpTokenList),
    Contacts(&'a ContactList),
    Conversations(&'a ConversationIndex),
}

async fn apply_typed<T: CrdtModel>(
    ctx: &UserCtx,
    value: &T,
    mode: RestoreMode,
    merge: impl Fn(&mut T, &T) + 'static,
) -> Result<()> {
    match mode {
        RestoreMode::Replace => replace_local::<T>(ctx.storage_key(), value).await?,
        RestoreMode::Merge => {
            return mutate::<T, _>(ctx, move |current| {
                merge(current, value);
                Ok(MutationResult::modified(()))
            })
            .await;
        }
    }
    ctx.enqueue_touch(T::OP_TYPE).await?;
    Ok(())
}

/// Apply a small CRDT model (TOTP, contacts, conversation index) and
/// enqueue it for DHT sync.
///
/// - `Replace`: [`replace_local`] — snapshot plus the restored value
///   reconciled into the automerge doc and its currentness marker, all in
///   one transaction, so entries absent from the backup are deleted by the
///   CRDT and stay deleted on the next sync.
/// - `Merge`: union stable item keys under the account lock. Existing items
///   retain all scalar fields; only missing backup items are added.
pub async fn apply_model(ctx: &UserCtx, value: BackupModel<'_>, mode: RestoreMode) -> Result<()> {
    match value {
        BackupModel::Totp(value) => {
            apply_typed(ctx, value, mode, |current, backup| {
                merge_backup(
                    &mut current.tokens,
                    &backup.tokens,
                    &mut current.last_updated,
                    backup.last_updated,
                );
            })
            .await
        }
        BackupModel::Contacts(value) => {
            apply_typed(ctx, value, mode, |current, backup| {
                merge_backup(
                    &mut current.contacts,
                    &backup.contacts,
                    &mut current.last_updated,
                    backup.last_updated,
                );
            })
            .await
        }
        BackupModel::Conversations(value) => {
            apply_typed(ctx, value, mode, |current, backup| {
                merge_backup(
                    &mut current.conversations,
                    &backup.conversations,
                    &mut current.last_updated,
                    backup.last_updated,
                );
            })
            .await
        }
    }
}

/// Restore the conversation index and per-conversation message data as one
/// coherent unit.
///
/// - `Replace` with data present (full backup): index snapshot + all message
///   rows commit in **one `TableDB` transaction** ([`import_all_raw`] — they
///   share a table), so the index can never point at rows that don't exist.
/// - `Replace`, index only (partial export): the index is replaced; local
///   message rows are kept — the backup doesn't carry them, wiping would be
///   data loss.
/// - `Merge`: union index keys, preserving existing entries; only missing
///   message rows are added.
///
/// [`import_all_raw`]: crate::chat::storage::import_all_raw
pub async fn apply_conversations(
    ctx: &UserCtx,
    index: Option<&ConversationIndex>,
    items: Option<&[(String, Vec<u8>)]>,
    mode: RestoreMode,
) -> Result<()> {
    if index.is_none() && items.is_none() {
        return Ok(());
    }
    let account_id: &str = ctx.account_id.as_ref();
    match (mode, index, items) {
        (RestoreMode::Replace, Some(index), Some(items)) => {
            let packed = index.pack()?;
            import_all_raw(account_id, items, Some(&packed), true).await?;
        }
        (RestoreMode::Replace, Some(index), None) => {
            replace_local::<ConversationIndex>(ctx.storage_key(), index).await?;
        }
        (RestoreMode::Merge, _, _) => {
            if let Some(index) = index {
                apply_model(ctx, BackupModel::Conversations(index), RestoreMode::Merge).await?;
            }
            if let Some(items) = items {
                import_all_raw(account_id, items, None, false).await?;
            }
            return Ok(());
        }
        (RestoreMode::Replace, None, _) => {
            bail!("Cannot restore conversation data without an index");
        }
    }
    ctx.enqueue_touch(ConversationIndex::OP_TYPE).await?;
    Ok(())
}

/// Load a model from local storage and pack it into a backup section.
pub async fn load_and_pack<T: CrdtModel>(key: &[u8]) -> Result<BackupSection, String> {
    let data = load_local::<T>(key)
        .await
        .map_err(|e| e.to_string())?
        .pack()
        .map_err(|e| e.to_string())?;
    Ok(BackupSection {
        model_id: T::ID,
        data,
    })
}

/// Build the identity backup section from the current session's User record.
pub fn build_identity_section(ctx: &UserCtx) -> Result<Vec<u8>> {
    let user = SESSION.read().authenticated_user().cloned();
    let user = user.ok_or_else(|| anyhow!("No user in session"))?;

    ensure!(
        !user.keypair_encrypted().is_empty(),
        "Encrypted keypair not available — user may not be fully authenticated"
    );

    let identity = backup::IdentityBackup {
        username: ctx.username.to_string(),
        dht_key: ctx.dht_key.to_string(),
        account_id: ctx.account_id.to_string(),
        keypair_nonce: user
            .nonce()
            .try_into()
            .map_err(|_| anyhow!("Invalid keypair nonce length"))?,
        keypair_ciphertext: user.keypair_encrypted().to_vec(),
    };
    Ok(identity.encode())
}
