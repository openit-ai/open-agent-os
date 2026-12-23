#!/usr/bin/env bash
# Release binaries of the Rust tools (docs/spec/oaos-cli.md §11, ADR 0003 R2 step 0).
# Keep syntax compatible with macOS Bash 3.2. Needs platform.sh (os_detect, platform_sha256).
#
#   oaos_bin_path NAME     prints the path of a verified binary (NAME: oaos | oaos-portal |
#                          oaos-company — the BUSL-1.1 Company tool, Linux only)
#   oaos_bin_supports BIN WORDS...
#                          0 when BIN's help lists "oaos WORDS" — the repository may call
#                          commands newer than the release pinned in the lock
#
# Exit codes: 0 found and verified · 3 BLOCKED (checksum mismatch, insecure source) ·
# 4 no binary for this platform or release (callers keep the Shell implementation).
#
# Trust: bootstrap/oaos-bin.lock is committed with the repository and pins the release tag and
# the SHA-256 of every asset; a downloaded file is used only when it matches the lock.
# Overrides: OAOS_BIN (path of an oaos binary to use as is), OAOS_COMPANY_BIN (the same for
# oaos-company), OAOS_PORTAL_BIN (the same for oaos-portal), OAOS_BIN_LOCK, OAOS_BIN_CACHE
# (default ~/.oaos/cache/bin), OAOS_BIN_OFFLINE=1 (never download), OAOS_BIN_BASE_URL (test mode
# may use http://127.0.0.1). OAOS_TEST_MODE=1 never downloads unless OAOS_BIN_BASE_URL is set,
# so smoke tests stay hermetic.

oaos_bin_repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)

oaos_bin_target() {
  local arch
  case $(uname -m) in
    x86_64|amd64) arch=x86_64 ;;
    aarch64|arm64) arch=aarch64 ;;
    *) return 4 ;;
  esac
  case ${OAOS_PLATFORM:-} in
    linux) printf '%s-unknown-linux-musl\n' "$arch" ;;
    macos) [[ $arch == aarch64 ]] && printf 'aarch64-apple-darwin\n' || return 4 ;;
    windows-gitbash) [[ $arch == x86_64 ]] && printf 'x86_64-pc-windows-msvc\n' || return 4 ;;
    *) return 4 ;;
  esac
}

oaos_bin_asset() {
  local target
  target=$(oaos_bin_target) || return 4
  case $1 in
    oaos) ;;
    oaos-portal|oaos-company) [[ $target == *-linux-musl ]] || return 4 ;;
    *) printf 'oaos_bin_asset: unknown tool %s\n' "$1" >&2; return 4 ;;
  esac
  if [[ $target == *-windows-* ]]; then
    printf '%s-%s.exe\n' "$1" "$target"
  else
    printf '%s-%s\n' "$1" "$target"
  fi
}

# Lock lines: "# version <tag>" then "<sha256>  <asset>" (SHA256SUMS format).
oaos_bin_lock_version() { sed -n 's/^# version \([A-Za-z0-9._-]*\)$/\1/p' "$1" | head -n 1; }
# BSD awk (macOS) has no {n} intervals: check the length instead.
oaos_bin_lock_sha() { awk -v asset="$2" '$2 == asset && length($1) == 64 && $1 ~ /^[0-9a-f]+$/ {print $1; exit}' "$1"; }

oaos_bin_matches() {
  local actual
  actual=$(platform_sha256 "$1" 2>/dev/null) || return 1
  [[ $actual == "$2" ]]
}

oaos_bin_path() {
  local name=$1 lock asset version sha cache_dir cached base url tmp
  if [[ $name == oaos && -n ${OAOS_BIN:-} ]]; then
    [[ -x $OAOS_BIN ]] || { printf 'BLOCKED: OAOS_BIN is not an executable: %s\n' "$OAOS_BIN" >&2; return 3; }
    printf '%s\n' "$OAOS_BIN"; return 0
  fi
  if [[ $name == oaos-company && -n ${OAOS_COMPANY_BIN:-} ]]; then
    [[ -x $OAOS_COMPANY_BIN ]] || { printf 'BLOCKED: OAOS_COMPANY_BIN is not an executable: %s\n' "$OAOS_COMPANY_BIN" >&2; return 3; }
    printf '%s\n' "$OAOS_COMPANY_BIN"; return 0
  fi
  if [[ $name == oaos-portal && -n ${OAOS_PORTAL_BIN:-} ]]; then
    [[ -x $OAOS_PORTAL_BIN ]] || { printf 'BLOCKED: OAOS_PORTAL_BIN is not an executable: %s\n' "$OAOS_PORTAL_BIN" >&2; return 3; }
    printf '%s\n' "$OAOS_PORTAL_BIN"; return 0
  fi
  lock=${OAOS_BIN_LOCK:-$oaos_bin_repo_root/bootstrap/oaos-bin.lock}
  [[ -f $lock ]] || return 4
  asset=$(oaos_bin_asset "$name") || return 4
  version=$(oaos_bin_lock_version "$lock")
  sha=$(oaos_bin_lock_sha "$lock" "$asset")
  [[ -n $version && -n $sha ]] || return 4
  cache_dir=${OAOS_BIN_CACHE:-${HOME:?}/.oaos/cache/bin}/$version
  cached=$cache_dir/$asset
  if [[ -f $cached ]]; then
    if oaos_bin_matches "$cached" "$sha"; then printf '%s\n' "$cached"; return 0; fi
    rm -f -- "$cached"   # damaged or replaced cache entry: fetch again and verify
  fi
  [[ ${OAOS_BIN_OFFLINE:-0} == 1 ]] && return 4
  [[ ${OAOS_TEST_MODE:-0} == 1 && -z ${OAOS_BIN_BASE_URL:-} ]] && return 4
  base=${OAOS_BIN_BASE_URL:-https://github.com/openit-ai/open-agent-os/releases/download/$version}
  case $base in
    https://*) ;;
    http://127.0.0.1:*|http://localhost:*) [[ ${OAOS_TEST_MODE:-0} == 1 ]] || {
      printf 'BLOCKED: plain HTTP binary source outside test mode: %s\n' "$base" >&2; return 3; } ;;
    *) printf 'BLOCKED: binary source must be https: %s\n' "$base" >&2; return 3 ;;
  esac
  url=${base%/}/$asset
  mkdir -p -- "$cache_dir" && chmod 700 "${OAOS_BIN_CACHE:-$HOME/.oaos/cache/bin}" "$cache_dir" 2>/dev/null || true
  tmp=$cache_dir/.$asset.$$
  if ! curl -fsSL --retry 2 --max-time 120 -o "$tmp" "$url"; then
    rm -f -- "$tmp"
    printf 'WARN: could not download %s; keeping the Shell implementation.\n' "$url" >&2
    return 4
  fi
  if ! oaos_bin_matches "$tmp" "$sha"; then
    rm -f -- "$tmp"
    printf 'BLOCKED: %s does not match the SHA-256 pinned in %s.\n' "$asset" "$lock" >&2
    return 3
  fi
  if ! { chmod 700 "$tmp" && mv -f -- "$tmp" "$cached"; }; then
    rm -f -- "$tmp"; return 3
  fi
  printf '%s\n' "$cached"
}

oaos_bin_supports() {
  local bin=$1; shift
  # Reuse the help text oaos_bin_for already read for this binary (no extra process).
  if [[ -n ${OAOS_BIN_HELP:-} && $bin == "${OAOS_BIN_RESOLVED:-}" ]]; then
    grep -Fq "oaos $*" <<< "$OAOS_BIN_HELP"
    return
  fi
  "$bin" help 2>/dev/null | grep -Fq "oaos $*"
}

# oaos_bin_for WORDS...: path of the verified oaos binary when it supports the command WORDS
# (for example `redact`, `scan-secrets`), else return 4 (keep the Shell implementation).
# The binary and its help text are resolved once per shell and remembered, so per-line callers
# (log masking) do not hash the binary or run `help` again. Exported so that subshells and
# pipelines started later reuse the result instead of resolving again.
oaos_bin_for() {
  if [[ -z ${OAOS_BIN_RESOLVED+x} ]]; then
    OAOS_BIN_RESOLVED=$(oaos_bin_path oaos 2>/dev/null || true)
    OAOS_BIN_HELP=''
    [[ -n $OAOS_BIN_RESOLVED ]] && OAOS_BIN_HELP=$("$OAOS_BIN_RESOLVED" help 2>/dev/null || true)
    export OAOS_BIN_RESOLVED OAOS_BIN_HELP
  fi
  [[ -n $OAOS_BIN_RESOLVED ]] || return 4
  grep -Fq "oaos $*" <<< "$OAOS_BIN_HELP" || return 4
  printf '%s\n' "$OAOS_BIN_RESOLVED"
}

# oaos_company_bin_for WORDS...: path of the verified oaos-company binary (Company edition,
# BUSL-1.1, docs/spec/company-vault.md) when its help lists "oaos-company WORDS", else return 4
# (callers keep vault.py or the Shell script). Resolved once per shell and exported, like
# oaos_bin_for. Needs OAOS_PLATFORM (os_detect) for the release asset name.
oaos_company_bin_for() {
  if [[ -z ${OAOS_COMPANY_BIN_RESOLVED+x} ]]; then
    OAOS_COMPANY_BIN_RESOLVED=$(oaos_bin_path oaos-company 2>/dev/null || true)
    OAOS_COMPANY_BIN_HELP=''
    [[ -n $OAOS_COMPANY_BIN_RESOLVED ]] && OAOS_COMPANY_BIN_HELP=$("$OAOS_COMPANY_BIN_RESOLVED" help 2>/dev/null || true)
    export OAOS_COMPANY_BIN_RESOLVED OAOS_COMPANY_BIN_HELP
  fi
  [[ -n $OAOS_COMPANY_BIN_RESOLVED ]] || return 4
  grep -Fq "oaos-company $*" <<< "$OAOS_COMPANY_BIN_HELP" || return 4
  printf '%s\n' "$OAOS_COMPANY_BIN_RESOLVED"
}
