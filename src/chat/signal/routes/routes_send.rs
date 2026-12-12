//! Outbound signal sending: sender-proof preparation, one fresh DHT
//! route resolve per attempt, concurrent send over the imported routes,
//! and release of those imports when the attempt ends.
//!
//! There is no remote-route cache: every attempt re-reads the peer's
//! route subkey from DHT and imports the blobs it finds, so a peer that
//! restarted and republished is reached on the next send without any
//! expiry/eviction machinery. Durable signals get one re-resolve +
//! re-send; presence signals stay single-shot.

use std::{sync::Arc, time::Duration};

use anyhow::{Result, bail};
use dioxus::logger::tracing::warn;
use futures_util::{StreamExt, stream::FuturesUnordered};
use veilid_core::{KeyPair, RecordKey, RouteId, RoutingContext, Target};

use crate::{
    chat::signal::PeerSignal,
    config,
    helpers::async_utils::timeout,
    storage::background_errors::report_nonfatal,
    user::ctx::UserCtx,
    veilid::core::{get_veilid_api, parse_record_key},
};

use super::routes_dht::load_routes_from_dht;

async fn prepare_outbound_signal_for_sender(
    signal: &PeerSignal,
    sender_identity: &RecordKey,
    keypair: &KeyPair,
) -> Result<Vec<u8>> {
    if signal.has_sender_proof() {
        return Ok(signal.to_bytes());
    }
    if signal.sender_identity() != sender_identity {
        bail!("mismatched sender identity");
    }
    signal.to_signed_bytes(keypair).await
}

pub async fn prepare_signal_bytes(signal: &PeerSignal) -> Option<Arc<Vec<u8>>> {
    if signal.has_sender_proof() {
        return Some(Arc::new(signal.to_bytes()));
    }
    let Some(ctx) = UserCtx::try_current() else {
        warn!(
            "Cannot send {} signal without an active user context",
            signal.kind_name(),
        );
        return None;
    };
    let keypair_owned = ctx.keypair();
    let Some(keypair) = keypair_owned.as_ref() else {
        warn!(
            "Cannot send {} signal without a local keypair",
            signal.kind_name(),
        );
        return None;
    };
    let Ok(sender_identity) = parse_record_key(ctx.dht_key.as_ref()) else {
        warn!(
            "Cannot send {} signal with an invalid local sender identity",
            signal.kind_name(),
        );
        return None;
    };
    prepare_signal_bytes_as(signal, &sender_identity, keypair).await
}

pub(in crate::chat::signal) async fn prepare_signal_bytes_as(
    signal: &PeerSignal,
    sender_identity: &RecordKey,
    keypair: &KeyPair,
) -> Option<Arc<Vec<u8>>> {
    match prepare_outbound_signal_for_sender(signal, sender_identity, keypair).await {
        Ok(message) => Some(Arc::new(message)),
        Err(e) => {
            warn!(
                "Cannot send {} signal with the requested sender identity: {e}",
                signal.kind_name(),
            );
            None
        }
    }
}

pub async fn send_signal_as(
    identity_key: &str,
    signal: &PeerSignal,
    sender_identity: &RecordKey,
    keypair: &KeyPair,
) -> bool {
    let Some(message) = prepare_signal_bytes_as(signal, sender_identity, keypair).await else {
        return false;
    };
    send_prepared_signal(identity_key, message, None, signal.is_durable()).await
}

/// Resolves `identity_key`'s current route entries from DHT, imports the
/// blobs (skipping `exclude_device`), sends to all of them concurrently,
/// and releases the imports. Returns whether any route accepted the send.
async fn resolve_import_and_send(
    rc: &Arc<RoutingContext>,
    identity_key: &str,
    message: &Arc<Vec<u8>>,
    exclude_device: Option<&str>,
) -> bool {
    let entries = match load_routes_from_dht(identity_key).await {
        Ok(entries) => entries,
        Err(e) => {
            warn!("Route lookup failed for {identity_key}: {e:#}");
            return false;
        }
    };
    let Ok(api) = get_veilid_api().await else {
        return false;
    };
    let mut route_ids = Vec::with_capacity(entries.len());
    for entry in entries {
        if exclude_device == Some(entry.device_id.as_ref()) {
            continue;
        }
        match api.import_remote_private_route(entry.blob) {
            Ok(route_id) => route_ids.push(route_id),
            Err(e) => report_nonfatal(
                "chat.signal.routes",
                "Failed to import remote private route (stale or corrupt blob)",
                e,
            ),
        }
    }
    if route_ids.is_empty() {
        warn!("Signal undeliverable: no live routes for {identity_key}");
        return false;
    }
    let delivered = send_over_routes(rc, &route_ids, message).await;
    for route_id in route_ids {
        if let Err(e) = api.release_private_route(route_id) {
            report_nonfatal(
                "chat.signal.routes",
                "Failed to release imported private route (may leak until expiry)",
                e,
            );
        }
    }
    delivered
}

/// Sends a prepared signal while skipping one device's route — `Some` for
/// same-account sync nudges so the sending device does not signal itself.
/// `retryable` (durable signals) earns one re-resolve + re-send after a
/// fully failed attempt; presence signals stay single-shot.
pub(in crate::chat::signal) async fn send_prepared_signal(
    identity_key: &str,
    message: Arc<Vec<u8>>,
    exclude_device: Option<&str>,
    retryable: bool,
) -> bool {
    let Ok(api) = get_veilid_api().await else {
        return false;
    };
    let Ok(rc) = api.routing_context() else {
        return false;
    };
    let rc = Arc::new(rc);
    let mut remaining_attempts = if retryable { 2 } else { 1 };
    loop {
        remaining_attempts -= 1;
        if resolve_import_and_send(&rc, identity_key, &message, exclude_device).await {
            return true;
        }
        if remaining_attempts == 0 {
            return false;
        }
    }
}

/// Sends `message` to every route, concurrently, and returns whether at
/// least one route accepted it.
async fn send_over_routes(
    rc: &Arc<RoutingContext>,
    routes: &[RouteId],
    message: &Arc<Vec<u8>>,
) -> bool {
    let send_timeout = Duration::from_millis(config::route::SEND_TIMEOUT_MS);
    let mut sends = FuturesUnordered::new();
    for route_id in routes {
        let route_id = route_id.clone();
        let message = Arc::clone(message);
        let rc = Arc::clone(rc);
        sends.push(async move {
            match timeout(
                send_timeout,
                rc.app_message(Target::RouteId(route_id), message.as_ref().clone()),
            )
            .await
            {
                Ok(Ok(())) => true,
                Ok(Err(e)) => {
                    warn!("Route send failed: {e}");
                    false
                }
                Err(_) => {
                    warn!("Route send timed out");
                    false
                }
            }
        });
    }
    let mut any_ok = false;
    while let Some(delivered) = sends.next().await {
        any_ok |= delivered;
    }
    any_ok
}
