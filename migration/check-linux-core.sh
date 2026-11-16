#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
if ! command -v rustup >/dev/null 2>&1; then
  if [[ -r "$HOME/.local/opt/rust/activate.sh" ]]; then
    source "$HOME/.local/opt/rust/activate.sh"
  else
    printf 'Rust 1.96.0 is required. Activate its toolchain first.\n' >&2
    exit 1
  fi
fi
# Without --install, rustup fails if 1.96.0 is missing instead of downloading it.
# Dependencies must already be cached; this script never installs packages.
# Normal tests use synthetic data and a fake localhost OBS server. The
# explicit OSC transport test remains ignored; no real audio device is opened.
rustup run 1.96.0 cargo fmt --all -- --check
rustup run 1.96.0 cargo test --locked --offline --release -p vsm-core -p vsm-live -p vsm-video
