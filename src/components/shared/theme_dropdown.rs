//! Reusable theme selector: 1-click cycle button (compact) or segmented join (settings).

use dioxus::prelude::*;

use crate::global_state::{Theme, theme};

fn apply_theme(value: Theme) {
    // `set_if_changed` convention: only take a write lock when the value changes,
    // so subscribers aren't notified on a no-op set.
    let signal = theme();
    if *signal.peek() != value {
        *signal.write() = value;
    }
}

/// Theme selector with three options: System, Light, Dark.
///
/// When `compact` is true, renders a single 1-click button that cycles
/// `system -> light -> dark -> system` (for tight spaces like the activity bar).
/// When false, renders an inline 3-item segmented join (for settings pages).
#[component]
pub fn ThemeSelector(#[props(default = false)] compact: bool) -> Element {
    let active = theme().read();
    if compact {
        let next_theme = active.next();
        let (theme_icon, theme_label) = match *active {
            Theme::Light => (
                "icon-[line-md--sunny-twotone] text-warning",
                "Theme: Light (click for Dark)",
            ),
            Theme::Dark => (
                "icon-[line-md--moon-twotone] text-secondary",
                "Theme: Dark (click for System)",
            ),
            Theme::System => (
                "icon-[line-md--laptop-twotone] text-base-content/60",
                "Theme: System (click for Light)",
            ),
        };
        return rsx! {
            button {
                r#type: "button",
                class: "btn btn-ghost btn-xs btn-circle",
                title: "{theme_label}",
                "aria-label": "{theme_label}",
                onclick: move |_| apply_theme(next_theme),
                span { class: "{theme_icon}", "aria-hidden": "true" }
            }
        };
    }

    rsx! {
        div { class: "join", role: "group", "aria-label": "Theme",
            for (value, icon, label) in [
                (Theme::System, "icon-[line-md--laptop-twotone]", "System"),
                (Theme::Light, "icon-[line-md--sunny-twotone]", "Light"),
                (Theme::Dark, "icon-[line-md--moon-twotone]", "Dark"),
            ] {
                button {
                    id: "theme-option-{value.as_str()}",
                    r#type: "button",
                    class: "btn btn-xs join-item gap-1",
                    class: if *active == value { "btn-active" } else { "btn-ghost" },
                    "aria-pressed": if *active == value { "true" } else { "false" },
                    onclick: move |_| apply_theme(value),
                    span { class: "{icon}", "aria-hidden": "true" }
                    "{label}"
                }
            }
        }
    }
}
