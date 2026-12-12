//! Retention downgrade ("delete old backups") confirmation modal, split out
//! of the page module (`mod.rs`).

use dioxus::prelude::*;

use crate::{components::shared::ConfirmModal, storage::snapshots::RetentionPolicy};

/// Retention downgrade confirmation modal. Confirming hands the pending
/// policy back to the page, which owns applying it.
#[component]
pub(super) fn RetentionConfirmModal(
    retention_dialog_id: String,
    mut pending_policy: Signal<Option<RetentionPolicy>>,
    retention_busy: Signal<bool>,
    on_confirm: Callback<RetentionPolicy>,
) -> Element {
    if pending_policy().is_none() {
        return rsx! {};
    }

    rsx! {
        ConfirmModal {
            dialog_id: retention_dialog_id,
            title: "Reduce backup retention?",
            title_class: "text-warning",
            confirm_label: "Delete old backups",
            confirm_class: "btn-warning",
            confirm_disabled: retention_busy(),
            on_close: move |()| pending_policy.set(None),
            on_confirm: move |()| {
                if let Some(policy) = pending_policy.take() {
                    on_confirm.call(policy);
                }
            },
            p { class: "py-1",
                "Snapshots older than the new limit will be permanently deleted from this device."
            }
        }
    }
}
