//! Dispatches intents onto the app's action layer and surfaces the resolved
//! outcome to the user.

use std::sync::Arc;

use crate::{
    chat::{contact::ContactList, hooks::send_from_deep_link, session_flow::retry_pending_contact},
    components::overlays::deep_link_toast::show_deep_link_notice,
    session::epoch::{SessionGuard, spawn_session_scoped},
    storage::{
        background_errors::report_nonfatal,
        store_trait::{self},
    },
    sync::pending_ops,
    user,
};
use anyhow::{Context, Result};

use super::intent::{CONFIDENCE_THRESHOLD, Intent, IntentOutcome, ResolvedIntent};

/// Human-readable verb phrase for a destructive intent awaiting confirmation.
///
/// Used only to phrase the confirmation notice shown to the user; the intent
/// itself is carried alongside in [`IntentOutcomeRendering::intent`].
#[must_use]
fn describe_intent(intent: &Intent) -> String {
    match intent {
        Intent::LogOut => "log out".to_string(),
        Intent::DeleteAccount => "delete this account and all of its data".to_string(),
        Intent::DeleteTotp { name } => format!("delete the authenticator entry '{name}'"),
        Intent::DismissAllDeadLetters => "dismiss all dead-lettered operations".to_string(),
        Intent::RejectInvite { key } => format!("reject the invitation from {key}"),
        other => format!("{other:?}"),
    }
}

/// Renderable presentation of an [`IntentOutcome`].
///
/// This is not a shared button or route; it is the display data produced by the
/// intent dispatcher for any intent-driven surface that wants to render the
/// result. Every [`IntentOutcome`] variant produces a non-empty `message`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntentOutcomeRendering {
    /// User-facing message for this outcome.
    pub message: String,
    /// Whether the user must explicitly confirm before any destructive action.
    pub requires_confirmation: bool,
    /// The intent awaiting confirmation, when applicable.
    pub intent: Option<Intent>,
}

/// Dispatches a user intent through the same execution path a button click
/// takes.
///
/// The intent is resolved against the confidence policy: confident intents
/// dispatch, mid-confidence ones ask a clarifying question, and low-confidence
/// ones refuse. Destructive intents therefore surface as
/// [`IntentOutcome::NeedsConfirmation`] instead of dispatching. The resolved
/// [`IntentOutcome`] is passed to [`handle_outcome`], and the resulting
/// rendering is surfaced through [`surface_outcome`]: `Done` stays silent so
/// plain deep-link sends see no new toast, while every other variant shows a
/// notice instead of being dropped.
pub fn dispatch(intent: Intent) {
    let guard = SessionGuard::capture();
    let resolved = ResolvedIntent {
        intent,
        confidence: CONFIDENCE_THRESHOLD,
    };
    let outcome = resolved.clone().outcome();
    if !matches!(outcome, IntentOutcome::Done) {
        guard.commit(|| {
            surface_outcome(&outcome, &handle_outcome(&outcome));
        });
        return;
    }
    let intent = resolved.intent;
    spawn_session_scoped(async move {
        match execute(intent).await {
            Ok(outcome) => {
                guard.commit(|| {
                    surface_outcome(&outcome, &handle_outcome(&outcome));
                });
            }
            Err(error) => {
                report_nonfatal("ai.intent", "Intent action failed", error);
                guard.commit(|| {
                    let not_supported = IntentOutcome::NotSupported;
                    surface_outcome(&not_supported, &handle_outcome(&not_supported));
                });
            }
        }
    });
}

/// Maps a resolved intent onto the typed action that carries it out.
///
/// Destructive intents are not executed here: [`ResolvedIntent::outcome`]
/// returns [`IntentOutcome::NeedsConfirmation`] before [`execute`] is called,
/// and no automatic destructive dispatch is performed. Unimplemented intents
/// resolve to [`IntentOutcome::NotSupported`] rather than silent no-ops.
async fn execute(intent: Intent) -> Result<IntentOutcome> {
    if intent.is_read_only() {
        // Navigation, lookup, and pure UI-state intents need no durable action;
        // their outcome is final and rendered, not a silent no-op.
        return Ok(IntentOutcome::Done);
    }
    let outcome = match intent {
        Intent::SendMessage { to, text } => {
            send_from_deep_link(&to, Arc::from(text.as_str())).await;
            IntentOutcome::Done
        }
        Intent::RetryContact { key } => retry_contact(&key).await?,
        Intent::RetryOperation { id } => retry_operation(&id).await?,
        Intent::RetryAllDeadLetters => retry_all_dead_letters().await?,
        Intent::Clarify { question } => IntentOutcome::Clarification(question),
        Intent::LogOut => {
            user::log_out().await?;
            IntentOutcome::Done
        }
        Intent::DeleteAccount => {
            user::delete_current_account().await?;
            IntentOutcome::Done
        }
        _ => IntentOutcome::NotSupported,
    };
    Ok(outcome)
}

/// Retries a pending contact through the existing event-driven contact
/// retry/bootstrap path. Missing contacts resolve as
/// [`IntentOutcome::NotSupported`], not a silent no-op.
async fn retry_contact(key: &str) -> Result<IntentOutcome> {
    let ctx = user::ctx::UserCtx::try_current().context("Not logged in")?;
    let contacts = store_trait::load_local::<ContactList>(ctx.storage_key()).await?;
    let Some(contact) = contacts.find_by_dht_key(key) else {
        return Ok(IntentOutcome::NotSupported);
    };
    retry_pending_contact(contact).await?;
    Ok(IntentOutcome::Done)
}

/// Retries one dead-lettered operation by notifying the event-driven sync
/// queue. A non-numeric operation id resolves as
/// [`IntentOutcome::NotSupported`].
async fn retry_operation(id: &str) -> Result<IntentOutcome> {
    let Ok(operation_id) = id.parse::<u64>() else {
        return Ok(IntentOutcome::NotSupported);
    };
    pending_ops::retry_from_dead_letter(operation_id).await?;
    Ok(IntentOutcome::Done)
}

/// Retries all dead-lettered operations by notifying the event-driven sync
/// queue.
async fn retry_all_dead_letters() -> Result<IntentOutcome> {
    pending_ops::retry_all_dead_letters().await?;
    Ok(IntentOutcome::Done)
}

/// Renders a resolved outcome. Every variant has a user-facing message; no
/// outcome is `warn!`-only or silently discarded.
#[must_use]
pub fn render_outcome(outcome: &IntentOutcome) -> IntentOutcomeRendering {
    match outcome {
        IntentOutcome::Done => IntentOutcomeRendering {
            message: "Done.".to_string(),
            requires_confirmation: false,
            intent: None,
        },
        IntentOutcome::NeedsConfirmation(intent) => IntentOutcomeRendering {
            message: format!(
                "Confirmation required: this would {}. Nothing happens until you confirm.",
                describe_intent(intent)
            ),
            requires_confirmation: true,
            intent: Some(intent.clone()),
        },
        IntentOutcome::Clarification(question) => IntentOutcomeRendering {
            message: question.clone(),
            requires_confirmation: false,
            intent: None,
        },
        IntentOutcome::NotSupported => IntentOutcomeRendering {
            message: "Not supported.".to_string(),
            requires_confirmation: false,
            intent: None,
        },
    }
}

/// Reports the resolved outcome back to the intent-driven UI surface by
/// returning renderable output. `Done`, `NeedsConfirmation`, `Clarification`,
/// and `NotSupported` are all represented; nothing is `warn!`-only.
#[must_use]
pub fn handle_outcome(outcome: &IntentOutcome) -> IntentOutcomeRendering {
    render_outcome(outcome)
}

/// Surfaces a rendering through the shared notice toast.
///
/// `Done` is the only silent case: it means a deep-link send or an equivalent
/// background action already happened, and a toast on every send would be
/// noise. Every other variant is user-actionable or a refusal and is shown
/// verbatim so the user knows what happened.
fn surface_outcome(outcome: &IntentOutcome, rendering: &IntentOutcomeRendering) {
    if matches!(outcome, IntentOutcome::Done) {
        return;
    }
    show_deep_link_notice(rendering.message.clone());
}
