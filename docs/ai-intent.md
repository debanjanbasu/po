# AI Intent Design

**Status:** The vocabulary, confidence policy, dispatcher, and renderable
outcomes are implemented in `src/ai/`. The `Ai` screen
(`src/components/features/ai.rs`) is a **local-only** surface: it resolves text
with a small deterministic keyword matcher and renders the resulting outcome —
it never calls a model and never dispatches. The TypeSafe classifier (function
calling) is still future work. This document is the contract: the vocabulary,
safety classification, and TypeSafe mapping are fixed before the model lands.

**Owns:** the `Intent` vocabulary and its TypeSafe function-calling mapping.
`src/ai/intent.rs` holds the vocabulary and policy; `src/ai/dispatch.rs` maps a
resolved intent onto the app's typed actions. The deep-link send path is the
first live consumer; the other intents resolve as no-ops until their typed
actions land with the AI capability.

## Programming model

po is local-first and action-oriented: every user-facing capability is already a
typed Rust function (`log_out`, `delete_current_account`, `user::update_dob`,
`mutate::<AppState, _>`, …). The AI layer does **not** generate text or
reasoning; it classifies a free-text utterance into one of those capabilities
plus typed arguments, then dispatches it through the same path a button click
would take.

This is the TypeSafe [function-calling](https://docs.typesafe.ai/cookbooks/function_calling.md)
pattern:

1. A top-level `__tool__` **Choice** over intent names (the `Intent` variants).
2. Per-intent **closed-set arguments**: enums → Choice, `Vec<String>` → Set,
   `bool` → Flag, free text → verbatim `String`.
3. Optional arguments get a `stated` Noul so an omitted value leaves the
   function default in place.
4. Confidence = minimum probability across the chosen variant and its stated
   arguments. One wrong argument spoils the result.

## Confidence policy

| Range | Behavior |
|---|---|
| `>= 0.75` (`CONFIDENCE_THRESHOLD`) | Dispatch without asking. |
| `0.50 .. 0.75` (`CLARIFY_THRESHOLD`) | Ask a clarifying question (`Intent::Clarify`). |
| `< 0.50` (`ESCALATE_THRESHOLD`) | Escalate to a reasoning model or refuse. |

Low confidence is an explicit, renderable state — never a silently wrong action.

## The `Intent` enum

```rust
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Intent {
    // Navigation
    GoTo { destination: Destination },

    // Chat
    SendMessage { to: String, text: String },
    OpenConversation { key: String },
    AddContact { username: String, dht_key: String },
    AcceptInvite { key: String },
    RejectInvite { key: String },
    RetryContact { key: String },

    // TOTP
    AddTotp { name: String, secret: String },
    CopyTotp { name: String },
    DeleteTotp { name: String },

    // Account / settings
    ChangeTheme { theme: Theme },
    ChangeRetention { policy: Retention },
    LogOut,
    DeleteAccount,

    // Sync
    RetryAllDeadLetters,
    DismissAllDeadLetters,
    RetryOperation { id: String },

    // Overlay / UI
    OpenActivity,
    OpenQrScanner,
    ShowToast { message: String },

    // Pairing
    StartPairing,
    AcceptPairing { payload: String },

    // Read-only queries (no side effect)
    FindContact { query: String },
    FindMessage { query: String },
    SummarizeConversation { key: String },

    // Escalation / no-op
    Clarify { question: String },
    Unknown,
}

pub enum Destination { Chat, Totp, Account, Profile, Security, Snapshots, Pairing, Ai }
pub enum Theme { System, Light, Dark }
pub enum Retention { Days30, Days90, Forever }
```

Supporting types (implemented in `src/ai/intent.rs`):

```rust
pub struct ResolvedIntent { pub intent: Intent, pub confidence: f64 }
// act / clarify / escalate helpers live here.

pub enum IntentOutcome { Done, NeedsConfirmation(Intent), Clarification(String), NotSupported }
```

## Safety classification

Destructive intents (require explicit confirmation before dispatch):

- `DeleteAccount`, `DeleteTotp`, `LogOut`, `DismissAllDeadLetters`, `RejectInvite`.

Read-only intents (no side effects): `FindContact`, `FindMessage`,
`SummarizeConversation`, `OpenActivity`, `OpenQrScanner`, plus `GoTo`.

Everything else mutates state and is dispatched directly when confidence is high
enough.

## Mapping to the existing intent layer

`po` has a proto-intent pattern in `src/platform/deep_link/mod.rs`, consumed
by an owner screen. `DeepLinkAction` is unified with `Intent`: `PENDING_ACTION`
holds `Option<Intent>`, deep links parse into typed intents
(pairing link → `Intent::AcceptPairing`, contact link → `Intent::AddContact`,
`po://send` link → `Intent::SendMessage`; `Intent::StartPairing` is the
no-payload pairing counterpart), and the designated `DeepLinkOwner`
(`NavLayout` / `Pairing`) claims the pending intent. The AI `Intent` enum is
the generalization of that pattern across the whole app:

- `dispatch(Intent)` applies the confidence policy, spawns durable work via
  `spawn_session_scoped` (epoch fencing), and routes failures to
  `BACKGROUND_ERRORS` through `report_nonfatal` — the same path the deep-link
  consumer uses. Destructive intents resolve to
  `IntentOutcome::NeedsConfirmation` before any action runs, and every
  non-`Done` outcome is surfaced as a toast via the shared
  `show_deep_link_notice` helper (see "Renderable outcomes" below).
- The activity modal is presented through the plain
  `ACTIVITY_MODAL_OPEN: GlobalSignal<bool>` signal
  (`components/overlays/mod.rs`); setting it is the presentation target for
  `OpenActivity`. `OpenQrScanner` and `ShowToast` currently resolve without
  an action until that wiring lands with the AI screen.

## Integration with the intent-driven UI

The AI screen will feed the same `Intent` into the same dispatcher the buttons
use, so a typed button click and a natural-language request are indistinguishable
downstream. Confidence drives whether the UI acts, asks, or escalates; the
`Clarify` variant lets the model ask a follow-up question as a first-class
action rather than a failure.

## Thresholds

```rust
pub const CONFIDENCE_THRESHOLD: f64 = 0.75;
pub const CLARIFY_THRESHOLD: f64 = 0.5;
pub const ESCALATE_THRESHOLD: f64 = 0.3;
```

## Implementation status

`src/ai/intent.rs` lands the vocabulary above plus `ResolvedIntent`,
`IntentOutcome`, the three thresholds, and the safety classification.
`src/ai/dispatch.rs` applies the policy, gates destructive intents behind
confirmation, spawns session-scoped work, and routes failures to
`BACKGROUND_ERRORS`. The deep-link send path dispatches through this layer;
chat-send and account-lifecycle intents map to their existing typed actions.
Classifier output, the remaining per-intent action mappings, and the `Ai`
screen integration land with the AI capability itself.

### Renderable outcomes (P0.8)

`dispatch` resolves every intent through `ResolvedIntent::outcome` and passes
the resulting `IntentOutcome` to `handle_outcome`. Every variant is then
surfaced to the user through `show_deep_link_notice` (the same toast surface
the deep-link path uses), with one deliberate exception: `Done` is silent,
because the only dispatched path today is the harness-only deep-link send,
and a toast on every send would be noise. All four variants are renderable
through `src/ai/dispatch.rs`; none is `warn!`-only and no intent is silently
dropped:

- `IntentOutcome::Done` → rendered as `"Done."`; deliberately not toasted by
  `dispatch` (the deep-link send path stays silent).
- `IntentOutcome::NeedsConfirmation(intent)` → toasted notice naming the
  destructive action that would run, e.g. "Confirmation required: this would
  delete this account and all of its data. Nothing happens until you confirm.";
  `requires_confirmation` is `true` and `intent` is returned for a surface to
  display. Destructive intents are never auto-dispatched.
- `IntentOutcome::Clarification(question)` → the follow-up question, toasted.
- `IntentOutcome::NotSupported` → renderable `"Not supported."`, toasted;
  unimplemented intents resolve here instead of a silent no-op.

`render_outcome(&IntentOutcome) -> IntentOutcomeRendering` produces the display
data; `handle_outcome(&IntentOutcome) -> IntentOutcomeRendering` returns it.
`IntentOutcomeRendering` has `message`, `requires_confirmation`, and `intent`.
`dispatch` consumes the rendering: it passes it to `surface_outcome`, which
shows everything except `Done` through `show_deep_link_notice` (the
`ToastKind::Info` toast rendered by `DeepLinkToast`). No shared buttons or
routes are edited to render this.

Confidence policy is unchanged: `CONFIDENCE_THRESHOLD` (`0.75`),
`CLARIFY_THRESHOLD` (`0.5`), `ESCALATE_THRESHOLD` (`0.3`), `is_destructive`,
and `is_read_only` are kept. Dispatch captures a `SessionGuard` before async
work, spawns durable work with `spawn_session_scoped`, checks `guard.commit`
before rendering, and routes action failures to `report_nonfatal` (rendered as
`NotSupported`); stale-session work is dropped rather than written.

### Destructive intents

`LogOut`, `DeleteAccount`, `DeleteTotp`, `DismissAllDeadLetters`, and
`RejectInvite` require explicit user confirmation before any action. They
surface as `IntentOutcome::NeedsConfirmation` before any action runs and are
not auto-dispatched. `is_destructive` lists exactly these intents.

### Event-driven retries

`RetryContact`, `RetryOperation`, and `RetryAllDeadLetters` are not destructive
and are not read-only. They are event-driven:

- `RetryContact { key }` retries a pending contact through
  `chat::session_flow::retry_pending_contact` (`spawn_session_scoped`,
  `SessionGuard`-fenced); a missing contact resolves as `NotSupported`.
- `RetryOperation { id }` calls `sync::pending_ops::retry_from_dead_letter`,
  notifying the event-driven sync queue; a non-numeric id resolves as
  `NotSupported`.
- `RetryAllDeadLetters` calls `sync::pending_ops::retry_all_dead_letters`,
  notifying the event-driven sync queue.

### Unified (P0.9)

`DeepLinkAction` in `src/platform/deep_link/mod.rs` is removed; deep links
parse into `Intent`, `PENDING_ACTION` holds `Option<Intent>`, and the owning
screen consumes it via `consume_pending_action`, `has_pending_pairing`,
`take_pending_action`, and `use_claimed_action`. `DeepLinkOwner`, `po://`,
`https://po-ai.pages.dev`, Apple launch handlers, `send_from_deep_link`, the
renderable outcomes (P0.8), and `SessionGuard` fencing (P0.4) are unchanged.
Shared buttons/routes are not edited.
