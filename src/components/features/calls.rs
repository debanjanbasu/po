//! Local-only calls view.
//!
//! Event-driven and reactive, but no calls are started, no peers are contacted,
//! and no network is used. Only calls already present in local component state
//! are rendered.

use crate::components::shared::CenteredPage;
use dioxus::prelude::*;

/// Renders a reactive local call list and status.
#[component]
pub fn Calls() -> Element {
    let calls = use_signal(Vec::<String>::new);
    let mut call_status = use_signal(|| "idle".to_string());

    let call_summary = use_memo(move || {
        let call_count = calls.read().len();
        let status = call_status.read().clone();
        format!("{status}; {call_count} local call(s)")
    });

    rsx! {
        CenteredPage {
            contained: true,
            width: "max-w-md",
            div {
                class: "w-full space-y-4 text-center",
                onmounted: move |_| {
                    call_status.set("local call list ready".to_string());
                },

                h2 { class: "text-lg font-semibold", "Calls" }
                p { class: "text-sm text-base-content/70", "Local-only call list. No network." }

                div {
                    class: "text-sm",
                    role: "status",
                    "aria-live": "polite",
                    "aria-atomic": "true",
                    {call_summary.read().clone()}
                }

                ul {
                    class: "mt-4 space-y-2 text-left",
                    "aria-label": "Local calls",
                    "aria-live": "polite",
                    "aria-atomic": "true",
                    for call in calls.read().iter() {
                        li {
                            key: "{call}",
                            class: "rounded-md border border-base-300 px-3 py-2",
                            {call.clone()}
                        }
                    }
                }
            }
        }
    }
}
