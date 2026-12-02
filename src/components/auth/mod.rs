//! Authentication components: login, PIN gate, device pairing.

mod biometric_gate;
mod login_signup;
mod pairing;
mod pin_gate;

use std::time::Duration;

use dioxus::prelude::*;
use dioxus::timers::use_interval;

use crate::{
    components::shared::{CenteredPage, Spinner, SpinnerSize},
    storage::background_errors::report_nonfatal,
    user::{User, admit_user, clear_pending_admission_effects},
};

pub use biometric_gate::BiometricGate;
pub use login_signup::LoginSignup;
pub use pairing::Pairing;
pub use pin_gate::PinGate;

/// A simple countdown timer that decrements every second.
///
/// Returns a `Signal<u64>` with the remaining seconds.
/// When the countdown reaches zero, the signal stays at 0 and the timer pauses.
/// Setting the signal to a non-zero value resumes the countdown.
///
/// Backed by [`dioxus::timers::use_interval`]: a single 1-second interval
/// replaces the hand-rolled `sleep_ms(1000)` polling loop. The interval fires
/// at most once per second, is a no-op while the countdown is inactive
/// (`remaining == 0`), never decrements below zero, and is cancelled when the
/// hook's scope drops. On non-wasm targets `use_interval` emits one immediate
/// tick on creation; that leading tick is skipped so the first decrement still
/// lands one second in, exactly as before.
pub fn use_seconds_countdown(initial_secs: u64) -> Signal<u64> {
    let mut remaining = use_signal(|| initial_secs);
    // `use_interval` fires immediately once on non-wasm targets; skip that
    // leading tick so the first decrement happens one second in. On wasm the
    // first tick already waits a full period.
    let mut skip_leading_tick = use_signal(|| !cfg!(target_arch = "wasm32"));
    use_interval(Duration::from_secs(1), move |()| {
        if *skip_leading_tick.peek() {
            skip_leading_tick.set(false);
            return;
        }
        let current = *remaining.peek();
        if current == 0 {
            return;
        }
        remaining.set(current.saturating_sub(1));
    });
    remaining
}

/// Neutral boot splash rendered while startup restores a remembered session.
///
/// Shown for the `SessionPhase::Restoring` phase so the login form never
/// flashes (and is never interactable) before local init decides whether a
/// remembered user will be admitted.
#[component]
pub fn RestoreSplash() -> Element {
    rsx! {
        CenteredPage {
            // The spinner is an inline-block, so `mx-auto` alone leaves it at
            // the left edge of the content column — the parent centres it.
            div { class: "text-center",
                Spinner { size: SpinnerSize::Lg, label: "Starting up" }
            }
        }
    }
}

/// Outcome of [`finalize_admission_ui`].
pub enum AdmissionUi {
    /// User admitted; the session signal takes over from here.
    Admitted,
    /// Attempt superseded — staged effects cleared; caller should bail out.
    Superseded,
    /// Admission failed (already reported); caller shows its own error UI.
    Failed,
}

/// Shared tail of every login/signup/pairing flow: bail out (clearing staged
/// admission effects) when the attempt was superseded, otherwise admit the
/// staged user and funnel failures through the nonfatal reporter.
pub async fn finalize_admission_ui(
    user: User,
    is_current: bool,
    domain: &'static str,
    context: &'static str,
) -> AdmissionUi {
    if !is_current {
        clear_pending_admission_effects();
        return AdmissionUi::Superseded;
    }
    match Box::pin(admit_user(user)).await {
        Ok(()) => AdmissionUi::Admitted,
        Err(error) => {
            report_nonfatal(domain, context, error);
            AdmissionUi::Failed
        }
    }
}
