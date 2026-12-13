//! Peer-route lifecycle: this device's local private route (create,
//! publish to DHT subkey 8 with retry, release, republish on death).
//!
//! Remote routes are not cached or kept fresh: sends resolve the peer's
//! DHT entries on demand (see `routes_send`), so there is no heartbeat,
//! no cache eviction, and no dead-remote bookkeeping. Publication happens
//! on session start, on each DHT-readiness edge, and when the local route
//! dies. `handle_dead_routes` only republishes a dead local route.

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use anyhow::{Context, Error, Result};
use dioxus::logger::tracing::{debug, info};
use tokio::sync::RwLock;
use veilid_core::{KeyPair, PrivateSpec, RecordKey, RouteBlob, RouteId, Sequencing};

use crate::{
    config,
    helpers::async_utils::{sleep_ms, timeout},
    session::epoch::{SessionGuard, spawn_session_scoped},
    storage::background_errors::{push_background_error, report_nonfatal},
    user::ctx::UserCtx,
    veilid::core::{get_veilid_api, parse_record_key},
};

mod routes_dht;
mod routes_send;

pub use routes_send::{prepare_signal_bytes, send_signal_as};
pub(super) use routes_send::{prepare_signal_bytes_as, send_prepared_signal};

static LOCAL_ROUTE_ID: RwLock<Option<RouteId>> = RwLock::const_new(None);

/// Creates a new private route, stores its id, releases the superseded
/// one, and returns the blob for publishing to DHT.
async fn create_local_route() -> Result<Vec<u8>> {
    let api = get_veilid_api().await?;
    // Bounded: on hostile networks route compilation/testing can hang
    // indefinitely, which would wedge the publish in-flight guard and
    // leave subkey 8 unwritten.
    // PreferOrdered (Veilid 0.6 has no `PreferSequential`; PreferOrdered is
    // the ordered preference): this single local route receives every peer
    // signal, and Typing-after-StopTyping / NewData ordering per conversation
    // must not invert. Explicit even though it is currently the default, so
    // it survives a future default change. Sender proofs/durability unchanged.
    let RouteBlob { route_id, blob } = timeout(
        Duration::from_millis(config::route::CREATE_TIMEOUT_MS),
        api.new_custom_private_route(PrivateSpec {
            sequencing: Sequencing::PreferOrdered,
            ..Default::default()
        }),
    )
    .await
    .context("private route allocation timed out")??;

    let old = LOCAL_ROUTE_ID.write().await.replace(route_id);
    if let Some(old) = old
        && let Err(e) = api.release_private_route(old)
    {
        report_nonfatal(
            "chat.signal.routes",
            "Failed to release superseded private route (may leak until expiry)",
            e,
        );
    }
    Ok(blob)
}

/// Releases the current private route (on shutdown/logout).
pub async fn release_local_route() {
    let old = LOCAL_ROUTE_ID.write().await.take();
    if let Some(route_id) = old
        && let Ok(api) = get_veilid_api().await
        && let Err(e) = api.release_private_route(route_id)
    {
        report_nonfatal(
            "chat.signal.routes",
            "Failed to release private route on shutdown (may leak until expiry)",
            e,
        );
    }
}

/// Handles a dead local route reported by Veilid: if ours died, publish a
/// fresh one. Dead remote routes need no handling — nothing is cached, so
/// the next send re-resolves from DHT.
pub async fn handle_dead_routes(dead: &[RouteId], _dead_remote: &[RouteId]) {
    if dead.is_empty() {
        return;
    }
    let local_died = LOCAL_ROUTE_ID
        .read()
        .await
        .as_ref()
        .is_some_and(|route_id| dead.contains(route_id));
    if local_died {
        info!("Local private route died, republishing");
        publish_local_route();
    }
}

/// Guards against overlapping publish attempts; reset by [`InFlightGuard`].
static PUBLISH_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

/// Resets [`PUBLISH_IN_FLIGHT`] even if the retry task is canceled mid-await.
struct InFlightGuard;

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        PUBLISH_IN_FLIGHT.store(false, Ordering::Release);
    }
}

/// Which stage of a publish attempt failed, for stage-specific reporting.
enum PublishFailure {
    CreateRoute(Error),
    /// The session has no identity record yet — the publish has nowhere to
    /// write and must be retried once onboarding creates it.
    NoIdentity,
    WriteDht(Error),
}

/// Creates a private route and publishes it to the user's identity DHT record.
///
/// Fire-and-forget: the work runs in a session-scoped task that retries with
/// backoff, because right after startup or reconnect the DHT usually cannot
/// accept writes yet. Errors are surfaced only after the final attempt.
/// Concurrent calls coalesce into the already-running attempt.
pub fn publish_local_route() {
    if PUBLISH_IN_FLIGHT.swap(true, Ordering::AcqRel) {
        return;
    }
    // Capture the guard before handing the future to the session task, so
    // dropping an unpolled future releases the in-flight flag.
    let in_flight = InFlightGuard;
    spawn_session_scoped(async move {
        let _in_flight = in_flight;
        publish_with_retry().await;
    });
}

async fn publish_with_retry() {
    let session = SessionGuard::capture();
    let max_attempts = config::route::PUBLISH_MAX_ATTEMPTS;

    for attempt in 1..=max_attempts {
        if !session.is_current() {
            return;
        }
        let failure = match try_publish_once().await {
            Ok(()) => return,
            Err(failure) => failure,
        };
        if attempt < max_attempts {
            let delay_ms = crate::helpers::async_utils::exponential_backoff_ms(
                attempt.saturating_sub(1),
                config::route::PUBLISH_RETRY_BASE_MS,
                None,
            );
            match &failure {
                PublishFailure::CreateRoute(e) | PublishFailure::WriteDht(e) => debug!(
                    "Route publish attempt {attempt}/{max_attempts} failed; retrying in {delay_ms}ms: {e:#}"
                ),
                PublishFailure::NoIdentity => debug!(
                    "Route publish attempt {attempt}/{max_attempts} found no identity yet; retrying in {delay_ms}ms"
                ),
            }
            sleep_ms(delay_ms).await;
            continue;
        }
        match failure {
            PublishFailure::CreateRoute(e) => {
                report_nonfatal("chat.signal", "Failed to create local private route", e);
                push_background_error(
                    "chat.signal",
                    "Could not create peer route. Realtime signals may be unavailable.",
                );
            }
            PublishFailure::NoIdentity => {
                // No identity after the full retry budget: the session never
                // completed onboarding, so there was never a route to publish.
                debug!("Route publish gave up: no identity record for this session");
            }
            PublishFailure::WriteDht(e) => {
                report_nonfatal("chat.signal", "Failed to publish route to DHT", e);
                push_background_error(
                    "chat.signal",
                    "Could not publish peer route. Realtime signals may be delayed.",
                );
            }
        }
    }
}

/// One attempt: fresh private route + read-modify-write publish to the
/// identity record.
///
/// "No identity yet" is a **retryable** outcome, not success: at session
/// start the identity is created by an async `CreateIdentity` op, so a
/// publish that runs before it lands has nowhere to write.
async fn try_publish_once() -> Result<(), PublishFailure> {
    let blob = create_local_route()
        .await
        .map_err(PublishFailure::CreateRoute)?;

    let Some((dht_key, keypair)) = current_identity_for_publish() else {
        return Err(PublishFailure::NoIdentity);
    };

    routes_dht::publish_route_to_dht(dht_key, keypair, &blob)
        .await
        .map_err(PublishFailure::WriteDht)
}

/// The authenticated identity record key + writer keypair, or `None` when
/// no session is active (nothing to publish routes for).
fn current_identity_for_publish() -> Option<(RecordKey, Option<KeyPair>)> {
    let ctx = UserCtx::try_current()?;
    let key = parse_record_key(&ctx.dht_key).ok()?;
    Some((key, ctx.keypair()))
}
