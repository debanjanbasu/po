//! Consolidated global application state signals.
//!
//! Groups related `GlobalSignal`s into a single access point to reduce
//! scattered statics and improve discoverability.

use std::{collections::HashMap, str::FromStr, sync::Arc};

use crate::{
    chat::conversation::ConversationMetaSnapshot, router::nav_item::NavItemData,
    veilid::network::NetworkStatus,
};

use dioxus::prelude::*;

/// UI theme preference. Persisted storage stores `as_str()` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Theme {
    /// Follow the platform `prefers-color-scheme`.
    #[default]
    System,
    Light,
    Dark,
}

impl Theme {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    #[must_use]
    pub fn from_persisted(value: &str) -> Self {
        Self::from_str(value).unwrap_or_default()
    }

    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::System => Self::Light,
            Self::Light => Self::Dark,
            Self::Dark => Self::System,
        }
    }
}

impl FromStr for Theme {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "system" => Ok(Self::System),
            "light" => Ok(Self::Light),
            "dark" => Ok(Self::Dark),
            _ => Err(()),
        }
    }
}

static NAV_BAR_ITEMS: GlobalSignal<Vec<NavItemData>> = Signal::global(Vec::new);

static LAST_ACTIVE_ROUTE: GlobalSignal<String> = Signal::global(String::new);

static THEME: GlobalSignal<Theme> = Signal::global(Theme::default);

static NETWORK_STATUS: GlobalSignal<NetworkStatus> = Signal::global(NetworkStatus::default);

static CONVERSATION_META: GlobalSignal<HashMap<Arc<str>, ConversationMetaSnapshot>> =
    Signal::global(HashMap::new);

/// User-reordered navigation bar items.
pub fn nav_bar_items() -> &'static GlobalSignal<Vec<NavItemData>> {
    &NAV_BAR_ITEMS
}

/// Route the user was last viewing, restored on next session.
pub fn last_active_route() -> &'static GlobalSignal<String> {
    &LAST_ACTIVE_ROUTE
}

/// UI theme preference.
pub fn theme() -> &'static GlobalSignal<Theme> {
    &THEME
}

/// Network connectivity status for offline-first behavior.
pub fn network_status() -> &'static GlobalSignal<NetworkStatus> {
    &NETWORK_STATUS
}

/// Latest conversation metadata snapshot for watched records.
/// Updated by `dht_watcher` when `ValueChange` fires for a watched record.
pub fn conversation_meta() -> &'static GlobalSignal<HashMap<Arc<str>, ConversationMetaSnapshot>> {
    &CONVERSATION_META
}
