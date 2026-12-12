//! Remembered sessions: staged admission effects and last-active tracking.
//!
//! One slot holds the single staged admission for the next
//! `complete_admission`: either a local credential login's remember-me
//! effect or a device-login (pairing) commit. Staging either overwrites
//! the other — only the latest admission attempt's effects can apply,
//! and only to the username it was staged for.

use crate::{
    helpers::store_lock::recover_poison,
    models::app_state::AppState,
    nonfatal,
    session::epoch::SessionGuard,
    storage::background_errors::report_nonfatal,
    user::{User, store},
};
use anyhow::anyhow;
use std::sync::{Arc, LazyLock, Mutex};
use veilid_core::RecordKey;
use zeroize::Zeroizing;

use super::super::{IdentitySeedDocs, PairingRun};

pub(in crate::user) enum RememberedSessionEffect {
    Store(Zeroizing<Vec<u8>>),
    Delete,
    Skip,
}

/// The one staged admission awaiting `complete_admission`.
pub(in crate::user) enum StagedAdmission {
    /// Local credential login: only the remember-me effect is deferred.
    Remember {
        username: Arc<str>,
        effect: RememberedSessionEffect,
    },
    /// Device-login (pairing) admission: the paired user row, app-state
    /// snapshot, and identity docs commit only once this admission lands.
    /// Boxed: the payload dwarfs the `Remember` variant.
    DeviceLogin(Box<StagedDeviceLogin>),
}

/// Payload of [`StagedAdmission::DeviceLogin`].
pub(in crate::user) struct StagedDeviceLogin {
    pub username: Arc<str>,
    pub dht_key: RecordKey,
    pub app_state: AppState,
    pub identity_docs: IdentitySeedDocs,
    pub effect: RememberedSessionEffect,
    pub run: PairingRun,
}

impl StagedAdmission {
    fn username(&self) -> &str {
        match self {
            Self::Remember { username, .. } => username,
            Self::DeviceLogin(login) => &login.username,
        }
    }
}

static STAGED_ADMISSION: LazyLock<Mutex<Option<StagedAdmission>>> =
    LazyLock::new(|| Mutex::new(None));

pub(in crate::user) fn stage_admission(staged: StagedAdmission) {
    *recover_poison(STAGED_ADMISSION.lock()) = Some(staged);
}

pub(in crate::user) fn clear_staged_admission() {
    *recover_poison(STAGED_ADMISSION.lock()) = None;
}

/// Takes the staged admission when it was staged for `user`'s username.
pub(in crate::user) fn take_staged_admission(user: &User) -> Option<StagedAdmission> {
    let mut guard = recover_poison(STAGED_ADMISSION.lock());
    let matches = guard
        .as_ref()
        .is_some_and(|staged| staged.username() == user.username());
    if matches { guard.take() } else { None }
}

/// Builds the deferred remember-me update for a just-verified admission
/// attempt without mutating persistent state yet.
///
/// The wrapped password hash is bound to this install's persistent device key
/// (`po_device`). Pairing never transfers that wrapped blob across devices.
/// If the app is reinstalled or local device storage is cleared, remembered
/// sessions on this device become invalid until the user signs in again with
/// their password.
pub(in crate::user) fn build_remembered_session_effect(
    password_hash: Option<Zeroizing<String>>,
    remember_me: bool,
) -> RememberedSessionEffect {
    if !remember_me {
        return RememberedSessionEffect::Delete;
    }
    password_hash.map_or_else(
        || {
            report_nonfatal(
                "user.auth",
                "Missing cached password hash for remember-me",
                anyhow!("credential attempt produced no password hash"),
            );
            RememberedSessionEffect::Skip
        },
        |hash| RememberedSessionEffect::Store(Zeroizing::new(hash.as_bytes().to_vec())),
    )
}

pub fn stage_local_auth(user: &User, password_hash: Option<Zeroizing<String>>, remember_me: bool) {
    let effect = build_remembered_session_effect(password_hash, remember_me);
    stage_admission(StagedAdmission::Remember {
        username: user.username_arc(),
        effect,
    });
}

pub(in crate::user) async fn apply_pending_local_auth(user: &User, guard: &SessionGuard) {
    if !guard.is_current() {
        return;
    }
    match take_staged_admission(user) {
        Some(StagedAdmission::Remember { effect, .. }) => {
            apply_remembered_session_effect(user, effect, guard).await;
        }
        // A staged device login is not this path's effect — put it back
        // for `apply_pending_device_login`, which runs right after.
        Some(staged @ StagedAdmission::DeviceLogin(..)) => stage_admission(staged),
        None => {}
    }
}

pub(in crate::user) async fn apply_remembered_session_effect(
    user: &User,
    remember_effect: RememberedSessionEffect,
    guard: &SessionGuard,
) {
    if !guard.is_current() {
        return;
    }
    let username = user.username();
    match remember_effect {
        RememberedSessionEffect::Store(password_hash) => {
            nonfatal!(
                "user.auth",
                "Failed to store password hash for remember-me",
                store::store_password_hash(username, password_hash.as_slice()).await
            );
        }
        RememberedSessionEffect::Delete => {
            nonfatal!(
                "user.auth",
                "Failed to delete password hash",
                store::delete_password_hash(username).await
            );
        }
        RememberedSessionEffect::Skip => {}
    }
    if !guard.is_current() {
        return;
    }
    touch_last_active(username).await;
}

pub(super) async fn touch_last_active(username: &str) {
    nonfatal!(
        "user.auth",
        "Failed to store last active",
        store::store_last_active(username).await
    );
}
