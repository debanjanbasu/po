//! The window the OS hands us, per platform.
//!
//! Desktop keeps the platform's native window furniture — title bar,
//! caption buttons / traffic lights, edge resizing, shadow — on every OS.
//! The page draws no window chrome of its own, so there is no custom band,
//! drag strip, or resize edges to keep in sync with the OS.
//!
//! Mobile is the opposite: distraction-free and edge to edge. The system
//! bars are hidden (`native/android/MainActivity.kt`,
//! `native/apple/Info.ios.plist`, and [`ios_window`] below). The phones get
//! no window furniture either, and that is not a gap: Android tablets and
//! iPadOS run the app full screen like a phone (their own multitasking and
//! split-screen windows belong to the OS, not to the app), so the caption
//! buttons exist only on the desktops.

#[cfg(all(
    feature = "desktop",
    any(target_os = "macos", target_os = "windows", target_os = "linux")
))]
use dioxus::desktop::{Config, LogicalSize, WindowBuilder};


/// Native window title.
///
/// This is what the task bar, Alt-Tab and Mission Control show for the
/// window. It matches the bundle name (`CFBundleDisplayName` /
/// `CFBundleName` in the Apple plists), the Android label, and the web
/// bundle's `<title>` (`[web.app].title` in `Dioxus.toml`).
#[cfg(all(
    feature = "desktop",
    any(target_os = "macos", target_os = "windows", target_os = "linux")
))]
const WINDOW_TITLE: &str = "po";

/// The smallest window the shell still lays out in. The layout is
/// mobile-first, so the floor is a phone-shaped window rather than a desktop
/// one.
#[cfg(all(
    feature = "desktop",
    any(target_os = "macos", target_os = "windows", target_os = "linux")
))]
const MIN_INNER_SIZE: LogicalSize<f64> = LogicalSize::new(360.0, 520.0);

/// The desktop app's window: native decorations, with a phone-shaped floor.
///
/// Passed to `LaunchBuilder::with_cfg` in `main`. The app has exactly one
/// window, so this is the only place that builds one.
#[cfg(all(
    feature = "desktop",
    any(target_os = "macos", target_os = "windows", target_os = "linux")
))]
#[must_use]
pub fn desktop_config() -> Config {
    Config::new().with_window(desktop_window())
}

#[cfg(all(
    feature = "desktop",
    any(target_os = "macos", target_os = "windows", target_os = "linux")
))]
fn desktop_window() -> WindowBuilder {
    let window = WindowBuilder::new()
        .with_title(WINDOW_TITLE)
        .with_min_inner_size(MIN_INNER_SIZE);

    // `dx` floats a dev build's window so it stays visible while you work;
    // replacing the builder would drop that, so it is repeated here from the
    // same source (absent from a release bundle, where the default applies).
    #[cfg(debug_assertions)]
    let window = window.with_always_on_top(dioxus::cli_config::always_on_top().unwrap_or(true));



    window
}

#[cfg(all(target_os = "ios", feature = "mobile"))]
use dioxus::mobile::{WindowBuilder, tao::platform::ios::WindowBuilderExtIOS};

/// The iOS window: nothing of the system's is left showing.
///
/// The status bar is the bundle's decision (`UIStatusBarHidden` plus
/// `UIViewControllerBasedStatusBarAppearance=false` in
/// `native/apple/Info.ios.plist`), which is the app-level pair iOS honours
/// under the scene lifecycle. The home indicator has no `Info.plist` key at
/// all — it is a view-controller preference — so it is set on the window tao
/// builds instead. Both are preferences rather than states: the system hides
/// the indicator a moment after the last touch and brings it back on a swipe,
/// and a foldable's inner or cover display follows the same rule.
#[cfg(all(target_os = "ios", feature = "mobile"))]
#[must_use]
pub fn ios_window() -> WindowBuilder {
    WindowBuilder::new().with_prefers_home_indicator_hidden(true)
}
