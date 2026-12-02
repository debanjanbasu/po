//! AI intent layer: typed intent vocabulary, confidence policy, and dispatcher.

mod dispatch;
mod intent;

pub use dispatch::{IntentOutcomeRendering, dispatch, handle_outcome, render_outcome};
pub use intent::{
    CLARIFY_THRESHOLD, CONFIDENCE_THRESHOLD, Destination, ESCALATE_THRESHOLD, Intent,
    IntentOutcome, ResolvedIntent, Retention, Theme,
};
