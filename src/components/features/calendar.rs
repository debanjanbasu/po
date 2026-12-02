use chrono::{Local, NaiveDate};
use dioxus::prelude::*;

use crate::components::shared::CenteredPage;

/// A local-only calendar entry. This is not a DHT record or CRDT model.
#[derive(Clone, PartialEq, Eq)]
pub struct CalendarEvent {
    /// ISO day (`YYYY-MM-DD`) matching the selected date input.
    pub day: String,
    pub title: String,
}

#[component]
pub fn Calendar(#[props(default)] events: Vec<CalendarEvent>) -> Element {
    let mut selected_day = use_signal(|| Local::now().date_naive().format("%Y-%m-%d").to_string());

    let selected_label = use_memo(move || {
        let value = selected_day.read().clone();
        NaiveDate::parse_from_str(&value, "%Y-%m-%d")
            .map_or(value, |day| day.format("%A, %B %d, %Y").to_string())
    });

    let selected_events = use_memo(move || {
        let selected = selected_day.read().clone();
        events
            .iter()
            .filter(|event| event.day == selected)
            .cloned()
            .collect::<Vec<_>>()
    });

    let announcement = use_memo(move || {
        let event_count = selected_events.read().len();
        format!(
            "Selected {}. {} local event{}.",
            selected_label.read().clone(),
            event_count,
            if event_count == 1 { "" } else { "s" }
        )
    });

    let selected_day_value = selected_day.read().clone();
    let selected_label_value = selected_label.read().clone();
    let selected_events_value = selected_events.read().clone();
    let announcement_value = announcement.read().clone();

    rsx! {
        CenteredPage { width: "max-w-md",
            section { class: "w-full space-y-4", aria_label: "Calendar",
                header { class: "space-y-1",
                    h2 { class: "text-xl font-semibold", "Calendar" }
                    p { class: "text-sm opacity-70", "Local events only" }
                }

                label { class: "form-control w-full",
                    span { class: "label-text mb-1", "Selected day" }
                    input {
                        class: "input input-bordered w-full",
                        r#type: "date",
                        value: selected_day_value,
                        aria_label: "Selected day",
                        oninput: move |event| selected_day.set(event.value()),
                    }
                }

                div {
                    class: "rounded-lg border border-base-300 p-3",
                    role: "status",
                    aria_live: "polite",
                    aria_atomic: true,
                    p { class: "font-medium", "{selected_label_value}" }
                    p { class: "text-sm opacity-70", "{announcement_value}" }
                }

                section { class: "space-y-2", aria_label: "Events for selected day",
                    h3 { class: "text-sm font-semibold uppercase tracking-wide opacity-70", "Events" }
                    if selected_events_value.is_empty() {
                        p { class: "text-sm opacity-70", "No local events for this day." }
                    } else {
                        ul { class: "space-y-2",
                            for event in selected_events_value {
                                li {
                                    key: "{event.day}-{event.title}",
                                    class: "rounded-lg bg-base-200 px-3 py-2 text-sm",
                                    "{event.title}"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
