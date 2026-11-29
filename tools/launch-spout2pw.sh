#!/usr/bin/env bash
# VSM's launcher only; Spout2PW remains an independently installed dependency.
# SPDX-License-Identifier: MIT
set -euo pipefail
vsm_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
vsm_bridge=${VSM_SPOUT2PW_DIR:-"$vsm_root/.deps/spout2pw"}
if [[ ${1:-} == --print-launch-option ]]; then
  printf 'bash "%s/tools/launch-spout2pw.sh" %%command%%\n' "$vsm_root"
  exit 0
fi
if [[ ! -x "$vsm_bridge/spout2pw.sh" ]]; then
  printf 'Spout2PW is missing: %s/spout2pw.sh\nSee docs/linux.md or set VSM_SPOUT2PW_DIR.\n' "$vsm_bridge" >&2
  exit 1
fi
if [[ $# == 0 ]]; then
  printf 'Set this Steam launch option:\n' >&2
  printf 'bash "%s/tools/launch-spout2pw.sh" %%command%%\n' "$vsm_root" >&2
  exit 1
fi
# Upstream installs/updates may stop the prefix's Wine server. Never allow that
# operation to terminate an already-running VRChat session.
if [[ -n ${STEAM_COMPAT_DATA_PATH:-} ]]; then
  vsm_prefix=$(realpath -m -- "$STEAM_COMPAT_DATA_PATH/pfx")
  for vsm_proc in /proc/[0-9]*; do
    if ! IFS= read -r vsm_name < "$vsm_proc/comm" 2>/dev/null || [[ $vsm_name != VRChat.exe ]]; then
      continue
    fi
    while IFS= read -r -d '' vsm_entry; do
      if [[ $vsm_entry == WINEPREFIX=* ]] && [[ $(realpath -m -- "${vsm_entry#WINEPREFIX=}") == "$vsm_prefix" ]]; then
        printf 'VRChat is already running in this prefix. Close VRChat before the initial Spout2PW setup.\n' >&2
        exit 1
      fi
    done < "$vsm_proc/environ" 2>/dev/null || true
  done
fi
exec "$vsm_bridge/spout2pw.sh" "$@"
