//! Overlay components: toasts, banners, modals, post-registration.
//! See also: docs/debugging.md.

use dioxus::prelude::*;

// `deep_link_toast` stays a public module: session::phase (outside
// `components`) consumes its items by full path.
pub mod deep_link_toast;

mod activity_bar;
mod activity_modal;
mod activity_panels;
mod activity_timeline_row;
mod error_toast;
mod post_register;
mod window_chrome;

pub use activity_bar::{ActivityBar, TOP_STRIP_PADDING};
pub use activity_modal::ActivityModal;
pub use error_toast::ErrorToast;
pub use post_register::PostRegister;
pub use window_chrome::{WINDOW_FULLSCREEN, WindowChrome};

/// Typed overlay currently presented on top of the app shell.
///
/// Replaces the previous `SHOW_ACTIVITY_MODAL: bool` with an extensible enum so
/// additional overlays (toasts, confirmations) can share one presentation stack
/// instead of each owning its own boolean signal.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Overlay {
    Activity,
}

pub static ACTIVE_OVERLAY: GlobalSignal<Option<Overlay>> = Signal::global(|| None);

/// Present `overlay` on top of the app shell.
pub fn open_overlay(overlay: Overlay) {
    *ACTIVE_OVERLAY.write() = Some(overlay);
}

/// Dismiss whatever overlay is currently presented.
pub fn close_overlay() {
    *ACTIVE_OVERLAY.write() = None;
}
