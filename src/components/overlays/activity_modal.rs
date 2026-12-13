//! Activity modal: overview, queue, dead-letter queue, and background tasks.

use crate::{
    components::shared::{
        ConfirmModal, FeedbackKind, FormFeedback, ModalDialog, use_modal_dialog_id,
    },
    helpers::{async_utils::now_epoch_millis, capnp::capnp_u32},
    models::pending_operation::PendingOperation,
    nonfatal,
    storage::{
        background_errors::BACKGROUND_ERRORS,
        hydration_status::HYDRATION_STATUS,
        pairing_sync_status::PAIRING_SYNC_STATUS,
        sync_status::{PENDING_OPS_REVISION, SYNC_STATUS},
        training_status::TRAINING_STATUS,
        upgrade_status::UPGRADE_STATUS,
    },
    sync::pending_ops,
};
use dioxus::prelude::*;
use tokio::join;

use super::{
    ACTIVITY_MODAL_OPEN,
    activity_bar::{pairing_banner_text, share_sync_banner},
    activity_panels::{ActivityStats, BackgroundErrorsPanel, BackgroundTasks},
    activity_timeline_row::{DeadLetterTimelineRow, PendingTimelineRow},
};

#[component]
pub fn ActivityModal() -> Element {
    let dialog_id = use_modal_dialog_id("activity-modal");
    let modal_open = use_memo(|| *ACTIVITY_MODAL_OPEN.read());
    let dismiss_dialog_id = use_modal_dialog_id("activity-dlq-dismiss-dialog");
    // Dismiss target awaiting confirmation: outer `Some` = dialog open,
    // inner `None` = dismiss all, `Some(id)` = one row. Dismissal deletes
    // the queued op with no retained payload, so confirm (not undo).
    let mut pending_dismiss = use_signal(|| None::<Option<u64>>);
    let mut dlq_busy = use_signal(|| false);
    let queue_data = use_resource(move || {
        let open = modal_open();
        if open {
            // Both subscriptions: the phase for open/close transitions, the
            // revision for same-count mutations (feed squash, retry) that
            // leave `SYNC_STATUS` untouched but change row contents.
            let _phase = SYNC_STATUS();
            let _revision = PENDING_OPS_REVISION();
        }
        async move {
            if !open {
                return None;
            }
            let (pending, dead_letter) =
                join!(pending_ops::list_pending(), pending_ops::list_dead_letter(),);
            Some(match (pending, dead_letter) {
                (Ok(pending_items), Ok(dead_letter_items)) => {
                    Ok((pending_items, dead_letter_items))
                }
                (pending_res, dead_letter_res) => {
                    let pending_msg = pending_res
                        .err()
                        .map_or_else(String::new, |e| format!("pending: {e}"));
                    let dead_msg = dead_letter_res
                        .err()
                        .map_or_else(String::new, |e| format!("dead-letter: {e}"));
                    let separator = if !pending_msg.is_empty() && !dead_msg.is_empty() {
                        "; "
                    } else {
                        ""
                    };
                    Err(format!(
                        "Failed to load queue data ({pending_msg}{separator}{dead_msg})"
                    ))
                }
            })
        }
    });

    if !modal_open() {
        return rsx! {};
    }

    let data = queue_data.read();
    let queue_state = data.as_ref().and_then(Option::as_ref);
    let loaded = queue_state.is_some();
    let (pending_items, dl_items): (&[PendingOperation], &[PendingOperation]) = match queue_state {
        Some(Ok((pending, dead_letter))) => (pending.as_slice(), dead_letter.as_slice()),
        None | Some(Err(_)) => (&[], &[]),
    };
    let pending_count = capnp_u32(pending_items.len());
    let dead_letter_count = capnp_u32(dl_items.len());
    let has_items = !pending_items.is_empty() || !dl_items.is_empty();
    let queue_failed = matches!(queue_state, Some(Err(_)));
    rsx! {
        ModalDialog {
            dialog_id,
            title: "Activity",
            panel_class: "max-w-lg",
            show_close_button: true,
            close_button_autofocus: true,
            close_button_label: "Close activity status",
            on_close: move |()| *ACTIVITY_MODAL_OPEN.write() = false,

            ActivityStats { pending_count, dead_letter_count }

            if queue_state.is_none() {
                div { class: "mb-4 text-sm text-base-content/60", "Loading queue activity…" }
            }

            if let Some(Err(err)) = queue_state {
                FormFeedback {
                    kind: FeedbackKind::Error,
                    message: err.clone(),
                    class: "mb-4",
                    icon_class: "icon-[line-md--alert-circle-twotone-loop]",
                }
            }
            if has_items {
                div { class: "mb-4",
                    h3 { class: "mb-3 text-base-content/70", "Timeline" }
                    if !pending_items.is_empty() {
                        h4 { class: "uppercase text-base-content/60 mb-2", "Queued" }
                        ul { class: "timeline timeline-vertical timeline-compact timeline-snap-icon mb-3",
                            for op in pending_items {
                                PendingTimelineRow {
                                    key: "{op.id}",
                                    op_type: op.op_type,
                                    attempts: op.attempts,
                                    scheduled_at: op.scheduled_at,
                                }
                            }
                        }
                    }
                    if !dl_items.is_empty() {
                        div { class: "flex items-center justify-between mb-2",
                            h4 { class: "uppercase text-error", "Failed (DLQ)" }
                            div { class: "flex gap-1",
                                button {
                                    class: "btn btn-xs btn-secondary",
                                    disabled: dlq_busy(),
                                    onclick: move |_| {
                                        if *dlq_busy.peek() {
                                            return;
                                        }
                                        dlq_busy.set(true);
                                        spawn(async move {
                                            nonfatal!(
                                                "components.activity_modal",
                                                "Failed to retry all dead-letter ops",
                                                pending_ops::retry_all_dead_letters().await
                                            );
                                            dlq_busy.set(false);
                                        });
                                    },
                                    if dlq_busy() { "Retrying…" } else { "Retry all" }
                                }
                                button {
                                    class: "btn btn-xs btn-ghost",
                                    disabled: dlq_busy(),
                                    onclick: move |_| pending_dismiss.set(Some(None)),
                                    "Dismiss all"
                                }
                            }
                        }
                        ul { class: "timeline timeline-vertical timeline-compact timeline-snap-icon",
                            {
                                let now_ms = now_epoch_millis();
                                rsx! {
                                    for op in dl_items {
                                        DeadLetterTimelineRow {
                                            key: "{op.id}",
                                            id: op.id,
                                            op_type: op.op_type,
                                            created_at: op.created_at,
                                            last_error: op.last_error.clone(),
                                            now_ms,
                                            on_dismiss_request: move |id: u64| {
                                                pending_dismiss.set(Some(Some(id)));
                                            },
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            BackgroundTasks {}
            BackgroundErrorsPanel {}
            QueueEmptyState { has_items, loaded, queue_failed }
            if pending_dismiss().is_some() {
                ConfirmModal {
                    dialog_id: dismiss_dialog_id,
                    title: "Dismiss failed operations?",
                    title_class: "text-error",
                    confirm_label: "Dismiss",
                    confirm_class: "btn-error",
                    confirm_disabled: dlq_busy(),
                    close_disabled: dlq_busy(),
                    on_close: move |()| pending_dismiss.set(None),
                    on_confirm: move |()| {
                        let target = *pending_dismiss.peek();
                        if target.is_none() || *dlq_busy.peek() {
                            return;
                        }
                        pending_dismiss.set(None);
                        dlq_busy.set(true);
                        spawn(async move {
                            match target {
                                Some(Some(id)) => {
                                    nonfatal!(
                                        "components.activity_modal",
                                        "Failed to dismiss dead-letter operation",
                                        pending_ops::dismiss_from_dead_letter(id).await
                                    );
                                }
                                Some(None) => {
                                    nonfatal!(
                                        "components.activity_modal",
                                        "Failed to dismiss all dead-letter ops",
                                        pending_ops::dismiss_all_dead_letters().await
                                    );
                                }
                                None => {}
                            }
                            dlq_busy.set(false);
                        });
                    },
                    p { class: "py-1",
                        "Dismissed operations are removed from the queue permanently "
                        "and cannot be restored from here."
                    }
                }
            }
        }
    }
}

/// Whether any background task (upgrade/training/hydration/pairing) is
/// active. Read only by [`QueueEmptyState`] so the modal root stays off
/// these subscriptions.
fn background_activity_active() -> bool {
    UPGRADE_STATUS.read().is_upgrading()
        || TRAINING_STATUS.read().is_training()
        || HYDRATION_STATUS.read().is_active()
        || pairing_banner_text(PAIRING_SYNC_STATUS.read().stage, None).is_some()
        || share_sync_banner().is_some()
}

/// All-clear empty state; subscribes to background globals itself.
#[component]
fn QueueEmptyState(has_items: bool, loaded: bool, queue_failed: bool) -> Element {
    let has_background_errors = !BACKGROUND_ERRORS.read().is_empty();
    if !loaded || queue_failed || has_items || has_background_errors || background_activity_active()
    {
        return rsx! {};
    }
    rsx! {
        div { class: "text-center py-6 text-base-content/60",
            span { class: "icon-[line-md--confirm-circle-twotone] size-5 text-secondary" }
            p { class: "mt-2", "All clear — nothing in the queue" }
        }
    }
}
