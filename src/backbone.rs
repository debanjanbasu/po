//! Typed notification channel from backbone (domain) code to the GUI.
//!
//! Domain slices call `emit()` instead of writing GUI signals directly;
//! the installed `GuiEventSink` projects each event onto the existing
//! signals. Emits before a sink is installed are no-ops.

use std::sync::{Arc, OnceLock};

use crate::{chat::conversation::ConversationMetaSnapshot, veilid::network::NetworkStatus};

/// State change in the backbone, projected onto GUI signals by the sink.
pub enum BackboneEvent {
    NetworkChanged,
    NetworkStatus(NetworkStatus),
    ConversationMeta(Arc<str>, ConversationMetaSnapshot),
    ConversationMetaRemoved(Arc<str>),
    ConversationMetaCleared,
    SessionChanged,
    TypingGenerationBumped,
    // Payloads reserved for non-GUI sinks (e.g. worker MessagePort);
    // the GUI sink currently ignores them (see sink arms below).
    #[allow(dead_code)]
    PendingOpsChanged { pending: u32, dead_letter: u32 },
    #[allow(dead_code)]
    DictUpdated(Option<String>),
}

/// Receiver of `BackboneEvent`s installed by the app shell.
pub trait EventSink: Send + Sync {
    fn emit(&self, event: BackboneEvent);
}

/// Default sink: projects events onto the existing GUI signals.
pub struct GuiEventSink;

impl EventSink for GuiEventSink {
    fn emit(&self, event: BackboneEvent) {
        match event {
            BackboneEvent::NetworkChanged => {
                crate::sync::NETWORK_CHANGED.notify_waiters();
            }
            BackboneEvent::NetworkStatus(status) => {
                *crate::global_state::network_status().write() = status;
            }
            BackboneEvent::ConversationMeta(key, snapshot) => {
                crate::global_state::conversation_meta()
                    .write()
                    .insert(key, snapshot);
            }
            BackboneEvent::ConversationMetaRemoved(key) => {
                crate::global_state::conversation_meta()
                    .write()
                    .remove(&key);
            }
            BackboneEvent::ConversationMetaCleared => {
                crate::global_state::conversation_meta().write().clear();
            }
            BackboneEvent::SessionChanged => {
                // Re-write the current phase so subscribers re-read it; the
                // session slice remains the sole writer of phase values.
                crate::session::phase::SESSION.with_mut(|phase| *phase = phase.clone());
            }
            BackboneEvent::TypingGenerationBumped => {
                crate::chat::conversation::TYPING_GENERATION
                    .with_mut(|g| *g = g.wrapping_add(1));
            }
            // Pending-ops phase (`SYNC_STATUS`) is projected by its single
            // funnel writer `storage::sync_status::refresh_sync_status`,
            // which already runs at the same transitions; the activity
            // panel reads pending ops on open. Dict truth lives in the
            // compression registry. No-op here until a sink-owned signal
            // exists.
            BackboneEvent::PendingOpsChanged { .. } | BackboneEvent::DictUpdated(_) => {}
        }
    }
}

static SINK: OnceLock<Arc<dyn EventSink>> = OnceLock::new();

/// Installs the event sink. Only the first call takes effect.
pub fn set_event_sink(sink: Arc<dyn EventSink>) {
    let _ = SINK.set(sink);
}

/// Forwards event to the installed sink; no-op before installation.
pub fn emit(event: BackboneEvent) {
    if let Some(sink) = SINK.get() {
        sink.emit(event);
    }
}
