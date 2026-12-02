//! Feature pages.

pub mod ai;
pub mod calendar;
pub mod calls;
pub(super) mod chat;
pub(super) mod totp;

pub use {ai::Ai, calendar::Calendar, calls::Calls};
