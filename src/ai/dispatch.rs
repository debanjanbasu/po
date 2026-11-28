//! Dispatches intents onto the app's action layer.

use std::sync::Arc;

use anyhow::Result;
use dioxus::logger::tracing::warn;

use super::intent::{CONFIDENCE_THRESHOLD, Intent, IntentOutcome, ResolvedIntent};
use crate::{
    chat::hooks::send_from_deep_link, session::epoch::spawn_session_scoped,
    storage::background_errors::report_nonfatal, user,
};

/// Dispatches a user intent through the same execution path a button click
/// takes.
///
/// The intent is resolved against the confidence policy: confident intents
/// dispatch, mid-confidence ones ask a clarifying question, and low-confidence
/// ones refuse. Destructive intents therefore surface as
/// [`IntentOutcome::NeedsConfirmation`] instead of dispatching.
pub fn dispatch(intent: Intent) {
    let resolved = ResolvedIntent {
        intent,
        confidence: CONFIDENCE_THRESHOLD,
    };
    let outcome = resolved.clone().outcome();
    if !matches!(outcome, IntentOutcome::Done) {
        handle_outcome(outcome);
        return;
    }
    let intent = resolved.intent;
    spawn_session_scoped(async move {
        let outcome = execute(intent).await;
        match outcome {
            Ok(outcome) => handle_outcome(outcome),
            Err(error) => report_nonfatal("ai.intent", "Intent action failed", error),
        }
    });
}

/// Maps a resolved intent onto the typed action that carries it out.
///
/// Intents whose typed actions land with the AI capability integration are
/// resolved here as no-ops until then; the ones with existing typed actions
/// (account lifecycle, chat send) dispatch through them today.
async fn execute(intent: Intent) -> Result<IntentOutcome> {
    if intent.is_read_only() {
        // Navigation, lookup, and pure UI-state intents need no durable action;
        // their outcome is final.
        return Ok(IntentOutcome::Done);
    }
    let outcome = match intent {
        Intent::SendMessage { to, text } => {
            send_from_deep_link(&to, Arc::from(text.as_str())).await;
            IntentOutcome::Done
        }
        Intent::LogOut => {
            user::log_out().await?;
            IntentOutcome::Done
        }
        Intent::DeleteAccount => {
            user::delete_current_account().await?;
            IntentOutcome::Done
        }
        _ => IntentOutcome::Done,
    };
    Ok(outcome)
}

/// Reports the resolved outcome back to the intent-driven UI surface.
fn handle_outcome(outcome: IntentOutcome) {
    match outcome {
        IntentOutcome::Done => {}
        IntentOutcome::NeedsConfirmation(intent) => {
            warn!("ai.intent: destructive intent queued for confirmation: {intent:?}");
        }
        IntentOutcome::Clarification(question) => {
            warn!("ai.intent: intent needs clarification: {question}");
        }
        IntentOutcome::NotSupported => warn!("ai.intent: intent not supported"),
    }
}
