#!/usr/bin/env bash
set -euo pipefail
if ! command -v pkg-config >/dev/null 2>&1; then
  printf 'Missing: pkg-config\n' >&2
  exit 1
fi
missing=0
for package in gtk+-3.0 webkit2gtk-4.1 javascriptcoregtk-4.1 libsoup-3.0; do
  if version=$(pkg-config --modversion "$package" 2>/dev/null); then
    printf '%s: %s\n' "$package" "$version"
  else
    printf '%s: missing\n' "$package"
    missing=1
  fi
done
exit "$missing"
