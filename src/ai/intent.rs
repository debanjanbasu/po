//! AI intent vocabulary, safety classification, and confidence policy.
//!
//! `po` is local-first and action-oriented: every user-facing capability is
//! already a typed Rust function (see `docs/ai-intent.md`). The AI layer does
//! not generate text or reasoning; it classifies a free-text utterance into one
//! of those capabilities plus typed arguments, then dispatches it through the
//! same path a button click takes (`crate::ai::dispatch`).

/// Navigation destination an [`Intent::GoTo`] points at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Destination {
    Chat,
    Totp,
    Account,
    Profile,
    Security,
    Snapshots,
    Pairing,
    Ai,
}

/// Visual theme override an intent may request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Theme {
    System,
    Light,
    Dark,
}

/// Snapshot retention policy an intent may request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Retention {
    Days30,
    Days90,
    Forever,
}

/// The typed vocabulary of user intents po's AI layer can act on.
///
/// Intents are the AI counterpart of a button: each one maps onto a typed
/// action the app already owns, so a natural-language request and a UI gesture
/// converge on the same execution path.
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

impl Intent {
    /// Destructive intents require explicit user confirmation before dispatch.
    #[must_use]
    pub const fn is_destructive(&self) -> bool {
        matches!(
            self,
            Self::LogOut
                | Self::DeleteAccount
                | Self::DeleteTotp { .. }
                | Self::DismissAllDeadLetters
                | Self::RejectInvite { .. }
        )
    }

    /// Read-only intents have no side effects and need no confirmation.
    #[must_use]
    pub const fn is_read_only(&self) -> bool {
        matches!(
            self,
            Self::GoTo { .. }
                | Self::FindContact { .. }
                | Self::FindMessage { .. }
                | Self::SummarizeConversation { .. }
                | Self::OpenActivity
                | Self::OpenQrScanner
        )
    }

    /// Follow-up question asked when confidence is too low to act on safely.
    #[must_use]
    pub const fn clarification_question(&self) -> &'static str {
        match self {
            Self::Unknown => "Sorry, I didn't understand that. Could you rephrase it?",
            _ => "I wasn't confident enough to act on that. Could you be more specific?",
        }
    }
}

/// A classifier's candidate for the user's intent, plus its confidence.
#[derive(Clone, Debug)]
pub struct ResolvedIntent {
    pub intent: Intent,
    pub confidence: f64,
}

/// Outcome of resolving an intent against the confidence policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IntentOutcome {
    /// The intent was satisfied (dispatched, or a read-only query answered).
    Done,
    /// A destructive intent awaits explicit user confirmation before dispatch.
    NeedsConfirmation(Intent),
    /// The intent was too weak to act on; ask a follow-up instead.
    Clarification(String),
    /// The intent could not be resolved safely yet.
    NotSupported,
}

/// Minimum confidence to dispatch without asking.
pub const CONFIDENCE_THRESHOLD: f64 = 0.75;

/// Minimum confidence to ask a clarifying question instead of acting.
pub const CLARIFY_THRESHOLD: f64 = 0.5;

/// Below this confidence the intent is refused until re-resolved.
pub const ESCALATE_THRESHOLD: f64 = 0.3;

impl ResolvedIntent {
    /// Resolve a candidate into the outcome the caller should produce.
    ///
    /// Confidence policy:
    /// - `>= CONFIDENCE_THRESHOLD` (0.75): dispatch; destructive intents first
    ///   surface as [`IntentOutcome::NeedsConfirmation`].
    /// - `>= CLARIFY_THRESHOLD` (0.5): ask a clarifying question instead of
    ///   risking a wrong action.
    /// - `< ESCALATE_THRESHOLD` (0.3): refuse until the intent is re-resolved.
    #[must_use]
    pub fn outcome(self) -> IntentOutcome {
        if self.confidence >= CONFIDENCE_THRESHOLD {
            if self.intent.is_destructive() {
                return IntentOutcome::NeedsConfirmation(self.intent);
            }
            return IntentOutcome::Done;
        }
        if self.confidence >= CLARIFY_THRESHOLD {
            // Mid-confidence: ask a follow-up rather than risk a wrong action.
            return IntentOutcome::Clarification(self.intent.clarification_question().to_string());
        }
        if self.confidence < ESCALATE_THRESHOLD {
            // Below the refuse bar: do not act on the guess.
            return IntentOutcome::NotSupported;
        }
        // Between the refuse and ask bands the candidate is too weak to
        // dispatch but worth one clarification round.
        IntentOutcome::Clarification(self.intent.clarification_question().to_string())
    }
}
