//! User domain — authentication, identity, credentials, and DHT sync.
//!
//! Consolidates user-related code into a single domain module following
//! the `chat/` pattern.
//!
//! # Dual-Format Architecture
//!
//! User data exists in two parallel representations:
//!
//! | Layer | Format | Purpose |
//! |-------|--------|---------|
//! | **Local storage** | Cap'n Proto (`User` struct) | Fast local reads, keyed by username |
//! | **DHT sync** | Automerge (`SyncProfile`, `SyncSecurity`) | CRDT merge across devices |
//!
//! This is architecturally intentional: autosurgeon requires `String` fields
//! for `Reconcile`/`Hydrate`, while local storage uses `Arc<str>` for cheap
//! cloning. The `From<&User>` impls on `SyncProfile`/`SyncSecurity` bridge
//! the two representations.
//!
//! # Relationship to `CrdtModel`
//!
//! Unlike `TotpTokenList`, `ContactList`, and `ConversationIndex`, the `User`
//! model does **not** implement `CrdtModel`. This is because:
//! - User records are keyed by username (not account ID)
//! - The keypair blob requires AEAD encryption (not generic compression)
//! - Multi-device pairing has unique hydration flows
//!
//! Instead, [`mutate_user`] provides equivalent concurrency safety (load →
//! lock → mutate → save) for the bespoke User storage path.
//!
//! Passwords are hashed via Veilid's crypto API (Argon2id, salted with the
//! account ID). The hash is then used to derive a shared secret under a
//! constant domain key that encrypts/decrypts the user's Veilid `KeyPair`
//! using AEAD — no build-time secret is involved.

use anyhow::{Context, Result, ensure};
use dioxus::prelude::ReadableExt;
use tokio::select;
use veilid_core::CryptoSystem;

use crate::{
    chat::{record::arm_and_catch_up, signal::publish_local_route},
    global_state::network_status,
    helpers::{async_utils::sleep_ms, encryption::account_id_string, store_lock::lock_store},
    nonfatal,
    session::{
        epoch::{SessionGuard, spawn_session_detached},
        phase::mutate_authenticated_user,
    },
    sync::NETWORK_CHANGED,
};

mod auth;
pub mod biometric;
pub mod ctx;
pub mod identity_context;
mod identity_doc;
pub mod identity_layout;
mod model;
mod pairing;
pub mod pairing_beacon;
mod pairing_crypto;
pub mod password;
mod password_rotation;
pub mod record;
pub mod store;
pub mod sync_models;
pub mod sync_ops;
pub mod validation;
pub mod watch_manager;
pub mod watcher;

// Re-export model types so `crate::user::User` etc. still resolve.
pub use model::{CURRENT_CRYPTO_VERSION, MalformedUserRow, User};
use model::{EncryptedKeypair, NONCE_LEN};
use store::store_user;

// Re-export public API
pub use auth::{
    AuthOutcome, GatedOutcome, SecurityUpdateError, admit_user, check_credentials_gated,
    delete_current_account, hydrate_remembered_user, log_out, signup, stage_local_auth, update_dob,
    update_onboarding, update_security, verify_backup_keypair, verify_password,
};
// Cross-module: backup restore re-encrypts the recovered keypair under the
// fresh session secret (components/settings/snapshots).
pub use pairing::{
    IdentitySeedDocs, NewDeviceLoginError, PairingRun, new_device_login, stage_device_login,
};
pub use pairing_crypto::{
    PairingError, decrypt_pairing_payload, extract_pairing_payload, generate_pairing_payload,
};
pub use password::{change_password, verify_pin, verify_pin_for_account};
pub use store::{load_guest_theme_opt, store_guest_theme};
pub use sync_ops::dht_secret_for_username;

pub fn clear_pending_admission_effects() {
    auth::clear_staged_admission();
}
/// Applies staged admission effects (remember-me, pairing) for the user being admitted.
///
/// Called from `complete_admission` BEFORE setting the `SESSION` signal to avoid
/// component-scoped task cancellation: setting that signal triggers router navigation
/// which unmounts the login component and drops its spawned tasks.
///
/// Uses epoch-only guard (SESSION is not yet set at call time).
///
/// Returns `true` when the admission consumed a staged pairing (device-login)
/// commit — pairing hydration then covers the initial identity pull, so the
/// caller can skip the redundant post-admission resync.
pub async fn apply_pending_admission_effects(user: &User, guard: &SessionGuard) -> Result<bool> {
    if !guard.is_current() {
        return Ok(false);
    }
    auth::apply_pending_local_auth(user, guard).await;
    if !guard.is_current() {
        return Ok(false);
    }
    Box::pin(pairing::apply_pending_device_login(user, guard)).await
}

/// Settle delay after the DHT-ready latch opens before the deferred Full
/// resync runs: keeps it off the login critical path even on a warm
/// session where DHT readiness is already true at admission.
const DEFERRED_RESYNC_SETTLE_MS: u64 = 5_000;

/// Poll fallback while waiting for the DHT-ready latch (covers a
/// `NETWORK_CHANGED` notification the waiter missed between checks).
const DEFERRED_RESYNC_POLL_MS: u64 = 5_000;

/// Wait until record operations can succeed and no post-pairing hydration
/// burst owns the identity pull. This is the same edge the initial-resync
/// latch in `veilid::core::updates` retries on; here it only gates *when*
/// the deferred task attempts its one Full resync.
async fn wait_for_deferred_resync() {
    loop {
        let ready = network_status().peek().dht_ready() && !watcher::hydration_burst_active();
        if ready {
            sleep_ms(DEFERRED_RESYNC_SETTLE_MS).await;
            let still_ready =
                network_status().peek().dht_ready() && !watcher::hydration_burst_active();
            if still_ready {
                return;
            }
            continue;
        }
        select! {
            () = NETWORK_CHANGED.notified() => {}
            () = sleep_ms(DEFERRED_RESYNC_POLL_MS) => {}
        }
    }
}

/// Starts the session-scoped services for a fully admitted user.
///
/// Must be called after admission effects are applied and the `SESSION`
/// phase is `Authenticated` (services validate session state themselves).
///
/// Three independent root-owned tasks (detached, not component-scoped:
/// admission's caller unmounts on the SESSION write, and these must
/// survive it — only an epoch change cancels them):
///
/// - identity watch now: route publication + `start_identity` (plus child
///   watch arming for the paired case, whose hydration owns the pulls),
/// - `arm_and_catch_up(false)` immediately, from the local
///   `ConversationIndex` — no identity resync in front of it,
/// - deferred: once the DHT-ready latch opens (and any hydration burst is
///   over) plus a settle delay, the Full `resync_identity`, then
///   `arm_and_catch_up(true)`. The latch (`reset_initial_resync` below,
///   retried on readiness edges in `veilid::core::updates`) still owns
///   retries if that attempt fails; if an edge retry already landed the
///   Full resync, this task observes the cleared latch and goes straight
///   to the `sweep_all` pass.
pub fn start_session_services(paired: bool) {
    // Mark the startup resync pending BEFORE spawning the deferred task:
    // at cold boot the network is often not usable yet, so the deferred
    // attempt waits on the latch instead of failing one-shot, and the
    // first-connectivity edge (updates::workers) retries until one Full
    // resync succeeds.
    watcher::reset_initial_resync();

    spawn_session_detached(async move {
        publish_local_route();
        nonfatal!(
            "user.watch_manager",
            "Failed to start identity watch after admission",
            watch_manager::start_identity().await
        );
        if paired {
            watch_manager::sync_children().await;
        }
    });

    spawn_session_detached(async move {
        arm_and_catch_up(false).await;
    });

    spawn_session_detached(async move {
        wait_for_deferred_resync().await;
        if watcher::initial_resync_pending() {
            watcher::resync_identity().await;
        }
        arm_and_catch_up(true).await;
    });
}

/// Loads a user from local storage by username.
///
/// Load a user or fail with a "user not found" error.
pub async fn require_user(username: &str) -> Result<User> {
    load_user(username)
        .await?
        .context(format!("User not found: {username}"))
}

pub async fn load_user(username: &str) -> Result<Option<User>> {
    let Some(bytes) = store::users_table()
        .await?
        .load_opt(store::COL_USER, username.as_bytes())
        .await?
    else {
        return Ok(None);
    };
    Ok(Some(User::from_packed_capnp(&bytes)?))
}

/// Generates a new account ID: 16 random bytes from Veilid crypto, hex-encoded (32 chars).
pub fn generate_account_id(crypto: &(impl CryptoSystem + ?Sized)) -> String {
    let nonce = crypto.random_nonce();
    let bytes = nonce.bytes();
    let mut account_id = [0; 16];
    account_id.copy_from_slice(&bytes[..16]);
    account_id_string(&account_id)
}

/// Load, lock, mutate, and save a user by username.
///
/// Mirrors [`sync::mutate::mutate`] but for the bespoke `User` storage
/// (Cap'n Proto in `po_users`, keyed by username). Provides the same
/// concurrency safety via [`lock_store`].
///
/// The closure receives `&mut User` and returns an arbitrary value.
/// If it succeeds, the user is re-persisted to local storage.
pub async fn mutate_user<R>(username: &str, f: impl FnOnce(&mut User) -> Result<R>) -> Result<R> {
    let _guard = lock_store(username.as_bytes()).await;
    let mut user = require_user(username).await?;
    ensure!(!user.account_id().is_empty(), "Account ID is unavailable");
    let result = f(&mut user)?;
    store_user(&user).await?;
    mutate_authenticated_user(|active| {
        if active.account_id() == user.account_id() {
            active.identity = user.identity.clone();
            active.profile = user.profile.clone();
            active.security = user.security.clone();
            active.encrypted_keypair = user.encrypted_keypair.clone();
        }
    });
    // Record the mutation in the identity CRDT docs at mutation time so
    // cross-device merges resolve with faithful causal ordering.
    identity_doc::sync_docs_from_user(&user).await;
    Ok(result)
}
