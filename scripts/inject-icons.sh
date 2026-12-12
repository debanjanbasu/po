#!/usr/bin/env bash
# Inject the po icons into a dx-built platform bundle/project.
#
# dx build has no icon pipeline for ios/android/macos ([bundle].icon only
# affects `dx bundle`), so the icons the plists/manifest declare are copied
# in post-build. Dispatches on the platform dir's shape:
#   - Android project (contains app/src/main/res): copy the adaptive-icon
#     drawables over dx's defaults and re-assemble with its Gradle wrapper.
#   - Apple bundle (po.app): inject icon.icns (macOS) or the launcher
#     PNGs (iOS). `[application] name = "po"` in Dioxus.toml already makes
#     dx emit the lowercase po.app dir directly (no rename needed).
#
# Usage: inject-icons.sh <platform-dir>
#        e.g. target/dx/po/debug/ios | target/dx/po/release/android

set -euo pipefail

dir="${1:?usage: inject-icons.sh <platform dir>}"
src_root="$(cd "$(dirname "$0")/.." && pwd)/assets/icons"

# --- Android ---------------------------------------------------------------
# dx rewrites app/src/main/res with its default ic_launcher on every build,
# so copying our drawables over the generated ones and re-assembling is the
# only reliable override. min_sdk is 37, so the mipmap-anydpi-v26 adaptive
# icon covers every supported device.
res="$(find "$dir" -type d -path '*/app/src/main/res' 2>/dev/null || true)"
if [[ -n "$res" ]]; then
  [[ "$res" != *$'\n'* ]] || {
    echo "ERROR: expected exactly one app/src/main/res under $dir; pass one dx Android build directory." >&2
    exit 1
  }
  cp "$src_root/android/ic_launcher_foreground.xml" "$res/drawable-v24/ic_launcher_foreground.xml"
  cp "$src_root/android/ic_launcher_background.xml" "$res/drawable/ic_launcher_background.xml"

  root="$(dirname "$(dirname "$(dirname "$(dirname "$res")")")")"
  task=assembleDebug
  case "$dir" in */release/*) task=assembleRelease ;; esac

  echo "==> Icons injected; reassembling ($task) in $root"
  (cd "$root" && ./gradlew --quiet "$task")
  echo "==> Done: APK(s) under $root/app/build/outputs/apk"
  exit 0
fi

# --- Apple -----------------------------------------------------------------
# macOS bundles only: dx build never copies the icon that
# native/apple/Info.macos.plist declares (CFBundleIconFile = icon.icns), so
# inject it post-build. Copy unconditionally so regenerated icons replace
# stale ones. Safe on case-sensitive and case-insensitive filesystems.
res="$dir/po.app/Contents/Resources"
if [ -d "$res" ]; then
  cp -f "$src_root/icon.icns" "$res/icon.icns"
fi

# iOS bundles are flat — no Contents/ — and the same dx gap leaves the
# launcher PNGs that native/apple/Info.ios.plist's CFBundleIcons declares
# uncopied. Copy unconditionally so regenerated icons replace stale ones.
app="$dir/po.app"
if [ ! -d "$app/Contents" ]; then
  if [ ! -d "$app" ]; then
    echo "ERROR: no po.app bundle in $dir" >&2
    exit 1
  fi
  cp -f "$src_root"/ios/AppIcon*.png "$app/"
fi
