# AI Intent Design

**Status:** The vocabulary, confidence policy, and dispatcher are implemented in
`src/ai/`. The classifier (TypeSafe function calling) and the `Ai` screen that
hosts it are still future work — the screen remains a Coming soon placeholder.
This document is the contract: the vocabulary, safety classification, and
TypeSafe mapping are fixed before the model lands.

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
    AddContact { username: String },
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

`po` already has a proto-intent pattern: `DeepLinkAction` + `PENDING_ACTION`
in `src/platform/deep_link/mod.rs`, consumed by an owner screen. The AI
`Intent` enum is the generalization of that pattern across the whole app:

- `dispatch(Intent)` applies the confidence policy, spawns durable work via
  `spawn_session_scoped` (epoch fencing), and routes failures to
  `BACKGROUND_ERRORS` through `report_nonfatal` — the same path the deep-link
  consumer uses. Destructive intents resolve to
  `IntentOutcome::NeedsConfirmation` before any action runs.
- The typed `Overlay` stack (`ACTIVE_OVERLAY` + `open_overlay`) is the intended
  presentation target for `OpenActivity`, `OpenQrScanner`, and `ShowToast`;
  those read-only intents currently resolve without an action until that
  wiring lands with the AI screen.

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
