//! Local-first, event-driven AI intent surface.
//!
//! This component is deliberately **local-only**: typing updates a reactive
//! signal, a deterministic local resolver (see [`resolve_local_intent`]) maps
//! the text to an [`Intent`], the pure [`ResolvedIntent::outcome`] policy maps
//! that to an [`IntentOutcome`], and [`render_outcome`] renders it inside an
//! `aria-live` region.
//!
//! * No network access; nothing is sent anywhere.
//! * No external classifier; resolution is a small deterministic keyword match.
//! * No `TypeSafe` classifier is implemented or claimed here; this is a local
//!   stand-in, not a call into any AI model.
//! * No silent no-op; every input produces an explicit rendered outcome, and
//!   unrecognized input renders [`IntentOutcome::NotSupported`].
//! * No dispatch; this surface never calls `handle_outcome`/`dispatch` and
//!   never executes an intent. Destructive intents are surfaced as
//!   [`IntentOutcome::NeedsConfirmation`] and are never performed.

use crate::ai::{Destination, Intent, IntentOutcome, ResolvedIntent, render_outcome};
use crate::components::shared::CenteredPage;
use dioxus::prelude::*;

/// Confidence assigned to a locally recognized, non-destructive intent.
///
/// High enough to satisfy [`ResolvedIntent::outcome`]'s `CONFIDENCE_THRESHOLD`
/// while keeping resolution fully local; it never implies execution.
const LOCAL_MATCH_CONFIDENCE: f64 = 0.9;

/// Confidence for explicitly recognized destructive intents.
///
/// Destructive intents are surfaced for confirmation only; they are never
/// dispatched from this component.
const DESTRUCTIVE_MATCH_CONFIDENCE: f64 = 1.0;

/// Local-first, event-driven AI intent component.
///
/// Reactivity comes from `use_signal` + `use_memo`; input is handled with
/// `oninput`. Everything is derived locally with no network and no external
/// classifier, and nothing is dispatched.
#[component]
pub fn Ai() -> Element {
    // Raw, event-driven local state. The only thing the user controls.
    let mut input = use_signal(String::new);

    // Reactive derivation: re-resolve the intent whenever `input` changes and
    // map the local `ResolvedIntent` to an `IntentOutcome` via the shared
    // confidence policy. Pure and local; no I/O, no classifier, no network.
    // `use_memo` requires `PartialEq`; `IntentOutcome` provides it, while
    // `ResolvedIntent` does not, so memoize the outcome (not the candidate).
    let outcome: Memo<IntentOutcome> =
        use_memo(move || resolve_local_intent(input.read().as_str()).outcome());

    // Pure rendering data for every outcome; no variant is silently dropped.
    let rendering = render_outcome(&outcome.read());

    rsx! {
        CenteredPage { contained: true, width: "max-w-md",
            div { class: "w-full space-y-4",
                h2 { class: "text-lg font-semibold", "AI" }
                p { class: "text-sm text-base-content/70",
                    "Local-first intent preview. No network, no external classifier, nothing is dispatched."
                }

                label { r#for: "ai-intent-input", class: "text-sm font-medium", "Intent" }
                textarea {
                    id: "ai-intent-input",
                    class: "textarea textarea-bordered w-full",
                    placeholder: "Type an intent, e.g. find contact ada",
                    value: input.read().clone(),
                    oninput: move |ev: FormEvent| input.set(ev.value()),
                    "aria-label": "Intent input",
                }

                // Accessible live region: every state change is announced; no
                // outcome is silent. Nothing here performs any action.
                div {
                    class: "rounded-md border border-base-300 px-3 py-2 text-sm",
                    role: "status",
                    "aria-live": "polite",
                    "aria-atomic": "true",
                    "aria-label": "Intent outcome",
                    p { class: "font-medium", "{rendering.message}" }
                    if rendering.requires_confirmation {
                        p { class: "text-warning",
                            "Confirmation would be required, but nothing is executed on this surface."
                        }
                    }
                    p { class: "text-xs text-base-content/60",
                        "Local preview only; this component does not dispatch or perform any action."
                    }
                }
            }
        }
    }
}

/// Resolve raw input into a [`ResolvedIntent`] using only local, deterministic
/// rules. No network, no external classifier, no `TypeSafe` classifier.
///
/// Recognition is intentionally small and conservative; anything not matched
/// becomes [`Intent::Unknown`] with zero confidence, which
/// [`ResolvedIntent::outcome`] renders as [`IntentOutcome::NotSupported`].
/// Destructive intents are recognized only to surface
/// [`IntentOutcome::NeedsConfirmation`]; they are never dispatched here.
#[must_use]
pub fn resolve_local_intent(raw: &str) -> ResolvedIntent {
    let text = raw.trim();
    let lower = text.to_lowercase();

    let (intent, confidence) = classify_local(&lower);
    ResolvedIntent { intent, confidence }
}

/// Map already-lowercased, trimmed input to `(Intent, confidence)`.
fn classify_local(lower: &str) -> (Intent, f64) {
    if lower.is_empty() {
        return (Intent::Unknown, 0.0);
    }

    // Destructive intents: high confidence so the shared policy surfaces
    // `NeedsConfirmation`, but this surface never dispatches them.
    if matches!(lower, "delete account" | "delete my account") {
        return (Intent::DeleteAccount, DESTRUCTIVE_MATCH_CONFIDENCE);
    }
    if matches!(lower, "log out" | "logout" | "sign out") {
        return (Intent::LogOut, DESTRUCTIVE_MATCH_CONFIDENCE);
    }

    // Read-only navigation.
    if let Some(rest) = strip_any(lower, &["go to ", "navigate to ", "open "])
        && let Some(destination) = parse_destination(rest.trim())
    {
        return (Intent::GoTo { destination }, LOCAL_MATCH_CONFIDENCE);
    }

    // Read-only queries (no side effects).
    if let Some(query) = strip_any(lower, &["find contact ", "search contact "]) {
        return (
            Intent::FindContact {
                query: query.to_string(),
            },
            LOCAL_MATCH_CONFIDENCE,
        );
    }
    if let Some(query) = strip_any(lower, &["find message ", "search message "]) {
        return (
            Intent::FindMessage {
                query: query.to_string(),
            },
            LOCAL_MATCH_CONFIDENCE,
        );
    }
    if let Some(key) = strip_any(
        lower,
        &["summarize conversation ", "summarise conversation "],
    ) {
        return (
            Intent::SummarizeConversation {
                key: key.to_string(),
            },
            LOCAL_MATCH_CONFIDENCE,
        );
    }

    // No silent no-op: unrecognized input is explicitly `Unknown`, which the
    // policy renders as `NotSupported`.
    (Intent::Unknown, 0.0)
}

/// Return `haystack` with the first matching `prefix` removed, trimmed, when
/// the remainder is non-empty. No string slicing.
fn strip_any<'a>(haystack: &'a str, prefixes: &[&str]) -> Option<&'a str> {
    prefixes
        .iter()
        .find_map(|prefix| haystack.strip_prefix(prefix))
        .map(str::trim)
        .filter(|rest| !rest.is_empty())
}

/// Parse a [`Destination`] keyword. Returns `None` for unknown destinations,
/// which fall through to `Intent::Unknown`.
fn parse_destination(value: &str) -> Option<Destination> {
    Some(match value {
        "chat" => Destination::Chat,
        "totp" | "2fa" => Destination::Totp,
        "account" => Destination::Account,
        "profile" => Destination::Profile,
        "security" => Destination::Security,
        "snapshots" => Destination::Snapshots,
        "pairing" => Destination::Pairing,
        "ai" => Destination::Ai,
        _ => return None,
    })
}
