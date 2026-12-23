#!/usr/bin/env bash
# SPDX-License-Identifier: BUSL-1.1
# Company edition: see LICENSE-COMPANY at the repository root.
# Delegation of the Company entry points to the Rust tool (ADR 0003 R3-d,
# docs/spec/company-stages.md §9), the same pattern as oaos_install_delegate:
#
#   company_delegate 'CHECK WORDS' 'COMMAND WORDS' ARGS...
#
# execs `oaos-company COMMAND WORDS ARGS...` with OAOS_REPO_ROOT when a verified binary's help
# lists "oaos-company CHECK WORDS"; otherwise returns and the Shell below runs (kept as the
# fallback until R4). OAOS_COMPANY_SHELL=1 always keeps the Shell (comparison tests);
# OAOS_COMPANY_BIN names a binary. --dry-run, --status and --help never download one.
# Keep syntax compatible with macOS Bash 3.2 (no "${" inside quotes within $(...)).
company_delegate() {
  local check=$1 command=$2 arg bin offline=${OAOS_BIN_OFFLINE:-0}
  shift 2
  [[ ${OAOS_COMPANY_SHELL:-0} != 1 ]] || return 0
  for arg in ${1+"$@"}; do
    case $arg in --dry-run|--status|--help|-h) offline=1 ;; esac
  done
  # shellcheck disable=SC1091,SC2154 # repo_root is set by the sourcing entry point
  bin=$(
    . "$repo_root/bootstrap/lib/platform.sh" && . "$repo_root/bootstrap/lib/oaos-bin.sh" &&
      os_detect >/dev/null 2>&1 && OAOS_BIN_OFFLINE=$offline oaos_company_bin_for $check
  ) 2>/dev/null || return 0
  [[ -n $bin ]] || return 0
  OAOS_REPO_ROOT=$repo_root
  export OAOS_REPO_ROOT
  # shellcheck disable=SC2086 # fixed command words
  exec "$bin" $command ${1+"$@"}
}
