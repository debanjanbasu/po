//! `use_transient_message`: a timed transient message signal with
//! stale-timer cancellation.
//!
//! Each `set` cancels any pending dismiss timer before starting a new one, so
//! a stale timer can never cut a newer message's display time short. Backed by
//! [`dioxus::timers::use_debounce`], which reschedules (and cancels) the
//! underlying [`dioxus::timers::use_timeout`] on every `action`.

use std::time::Duration;

use dioxus::prelude::*;
use dioxus::timers::{UseDebounce, use_debounce};

/// Handle for arming/clearing a [`use_transient_message`] signal.
#[derive(Clone, Copy)]
pub struct TransientSetter {
    message: Signal<Option<String>>,
    dismiss: UseDebounce<()>,
}

impl TransientSetter {
    /// Show `text` for the configured duration, restarting any pending timer.
    pub fn set(&mut self, text: impl Into<String>) {
        self.message.set(Some(text.into()));
        // `use_debounce` cancels a pending dismiss before rescheduling it,
        // matching the previous stale-generation guard.
        self.dismiss.action(());
    }

    /// Hide the message immediately and invalidate any pending timer.
    pub fn clear(&mut self) {
        self.dismiss.cancel();
        self.message.set(None);
    }
}

/// Timed transient message state: `(message, setter)` with stale-timer
/// cancellation for dismissal.
#[must_use]
pub fn use_transient_message(duration_ms: u64) -> (Signal<Option<String>>, TransientSetter) {
    let mut message = use_signal(|| None::<String>);
    let dismiss = use_debounce(Duration::from_millis(duration_ms), move |()| {
        message.set(None);
    });
    (message, TransientSetter { message, dismiss })
}
