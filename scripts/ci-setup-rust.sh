#!/usr/bin/env bash
# CI-only setup: rust-toolchain.toml is the single source of the rolling channel.
#
# Usage:
#   ci-setup-rust.sh [--target <triple>]...   install the Rust toolchain
#   ci-setup-rust.sh --apt <variant>          install Linux C/capnp deps only
#
# `--apt` variants: desktop | web | android (package sets differ per job;
# see the case below). An apt-only call skips the toolchain install, so a
# workflow can invoke it as its own step after the toolchain step. Passing
# both installs apt deps first, then the toolchain.

set -euo pipefail

: "${GITHUB_ENV:?Run this setup only inside GitHub Actions}"
: "${GITHUB_STEP_SUMMARY:?GitHub Actions step summary is required}"

apt_variant=""
rustup_args=()
while (($#)); do
  case "$1" in
    --apt)
      [[ $# -ge 2 ]] || { echo "ERROR: --apt requires a variant (desktop|web|android)" >&2; exit 1; }
      apt_variant="$2"; shift 2 ;;
    --apt=*) apt_variant="${1#--apt=}"; shift ;;
    *) rustup_args+=("$1"); shift ;;
  esac
done

if [[ -n "$apt_variant" ]]; then
  case "$apt_variant" in
    desktop) pkgs=(clang lld llvm libclang-dev pkg-config capnproto libdbus-1-dev
                   libwebkit2gtk-4.1-dev libgtk-3-dev libxdo-dev
                   libayatana-appindicator3-dev librsvg2-dev libssl-dev) ;;
    web)     pkgs=(clang lld llvm capnproto) ;;
    android) pkgs=(clang lld llvm libclang-dev pkg-config capnproto) ;;
    *) echo "ERROR: unknown --apt variant '$apt_variant' (want desktop|web|android)" >&2; exit 1 ;;
  esac
  sudo apt-get update
  sudo apt-get install -y "${pkgs[@]}"
  capnp --version
  # Apt-only invocation: the toolchain step already ran (or is not needed).
  if ((${#rustup_args[@]} == 0)); then
    exit 0
  fi
fi

cd "$(dirname "$0")/.."
channel="$(sed -n 's/^channel = "\([^"]*\)"$/\1/p' rust-toolchain.toml)"
[[ "$channel" == "nightly" ]] || {
  echo "ERROR: rust-toolchain.toml must declare the rolling nightly channel" >&2
  exit 1
}

rustup toolchain install "$channel" --profile minimal --no-self-update \
  --component rust-src,rustfmt,clippy "${rustup_args[@]}"
echo "RUSTUP_TOOLCHAIN=$channel" >> "$GITHUB_ENV"
{
  echo "### Rust: $channel"
  rustup run "$channel" rustc --version --verbose
  rustup run "$channel" cargo --version
} | tee -a "$GITHUB_STEP_SUMMARY"
