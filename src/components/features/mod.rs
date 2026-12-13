//! Feature pages.

#[allow(dead_code)] // unrouted seam: intent/parse helpers await a dispatch path
pub mod ai;
pub mod calendar;
pub mod calls;
pub(super) mod chat;
pub(super) mod totp;

pub use {calendar::Calendar, calls::Calls};

// `ai` stays an unrouted seam (no dock row, no route) until its confirmation
// path can actually dispatch; see `ai.rs`. Calendar/Calls are routed but
// dock-disabled (`NavItemId` enabled flag) until their backing stores land.
