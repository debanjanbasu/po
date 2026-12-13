//! Static definition of navigation items shown in the dock.

use std::str::FromStr;

use crate::router::Route;

/// Typed identifier for navigation items — replaces string-based label matching.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NavItemId {
    #[default]
    Chat,
    Totp,
    Calendar,
    Calls,
    Account,
}

impl NavItemId {
    /// Persisted string form. Single source: derived from the variant by
    /// exhaustive match, so reordering variants cannot corrupt stored nav
    /// order the way a parallel names array could.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "Chat",
            Self::Totp => "TOTP",
            Self::Calendar => "Calendar",
            Self::Calls => "Calls",
            Self::Account => "Account",
        }
    }

    /// The dock route for this item.
    pub const fn route(self) -> Route {
        match self {
            Self::Chat => Route::Chat,
            Self::Totp => Route::Totp,
            Self::Calendar => Route::Calendar,
            Self::Calls => Route::Calls,
            Self::Account => Route::Account,
        }
    }
}

impl FromStr for NavItemId {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, ()> {
        NAV_ITEMS
            .iter()
            .find(|item| item.id.as_str() == s)
            .map(|item| item.id)
            .ok_or(())
    }
}

/// Icon, label, and route for a single navigation entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NavItemData {
    pub id: NavItemId,
    pub icon: &'static str,
    pub label: &'static str,
    pub route: Route,
    /// Feature gate: disabled rows stay routable and keep their persisted
    /// nav-order slot, but the dock does not render them. Flip to `true`
    /// when the backing store lands — no table surgery needed.
    pub enabled: bool,
}

/// Canonical navigation items in their default display order.
pub static NAV_ITEMS: [NavItemData; 5] = [
    NavItemData {
        id: NavItemId::Chat,
        icon: "icon-[line-md--chat-twotone]",
        label: "Chat",
        route: NavItemId::Chat.route(),
        enabled: true,
    },
    NavItemData {
        id: NavItemId::Totp,
        icon: "icon-[line-md--security-twotone]",
        label: "TOTP",
        route: NavItemId::Totp.route(),
        enabled: true,
    },
    NavItemData {
        id: NavItemId::Calendar,
        icon: "icon-[line-md--calendar]",
        label: "Calendar",
        route: NavItemId::Calendar.route(),
        enabled: false,
    },
    NavItemData {
        id: NavItemId::Calls,
        icon: "icon-[line-md--phone-call-twotone]",
        label: "Calls",
        route: NavItemId::Calls.route(),
        enabled: false,
    },
    NavItemData {
        id: NavItemId::Account,
        icon: "icon-[line-md--account]",
        label: "Account",
        route: NavItemId::Account.route(),
        enabled: true,
    },
];

const _: () = assert!(NAV_ITEMS.len() == 5 && NAV_ITEMS[4].id as usize == 4);
