//! AI intent layer: typed intent vocabulary, confidence policy, and dispatcher.

mod dispatch;
mod intent;

pub use dispatch::dispatch;
pub use intent::{
    CLARIFY_THRESHOLD, CONFIDENCE_THRESHOLD, Destination, ESCALATE_THRESHOLD, Intent,
    IntentOutcome, ResolvedIntent, Retention, Theme,
};
