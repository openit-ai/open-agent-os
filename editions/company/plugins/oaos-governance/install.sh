#!/usr/bin/env bash
# SPDX-License-Identifier: BUSL-1.1
# Company edition: see LICENSE-COMPANY at the repository root.
# Pinned-hash install of the oaos-governance Hermes plugin into one profile (ADR 0001 §5).
#
#   bash install.sh [--enable] HERMES_HOME   copy the pinned files into HERMES_HOME/plugins
#   bash install.sh --check HERMES_HOME      read-back: the installed copy is exactly the pin
#
# SHA256SUMS next to this script is the pin: the source files must match it before anything
# is copied, and the installed copy (0700 directory, 0600 files, no other file) must match
# it afterwards. Exit codes: 0 done · 1 hash, mode or file mismatch · 3 missing tool or
# HERMES_HOME · 2 usage.
set -Eeuo pipefail
plugin_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
name=oaos-governance
files='plugin.yaml __init__.py'

usage() { printf 'Usage: bash %s [--enable|--check] HERMES_HOME\n' "$0" >&2; exit 2; }
mode=install enable=0
case ${1:-} in
  --check) mode=check; shift ;;
  --enable) enable=1; shift ;;
  -h|--help) usage ;;
esac
[[ $# -eq 1 && -n $1 ]] || usage
hermes_home=$1
[[ -d $hermes_home ]] || { printf 'BLOCKED: HERMES_HOME %s does not exist.\n' "$hermes_home" >&2; exit 3; }
command -v python3 >/dev/null 2>&1 || { printf 'BLOCKED: python3 is required.\n' >&2; exit 3; }

file_hash() {
  python3 -c 'import hashlib,sys; print(hashlib.sha256(open(sys.argv[1],"rb").read()).hexdigest())' "$1"
}
pinned_hash() {
  awk -v f="$1" 'NF == 2 && $2 == f { print $1 }' "$plugin_dir/SHA256SUMS"
}
# matches_pin DIR: every pinned file is a regular file (no symlink) with the pinned SHA-256.
matches_pin() {
  local dir=$1 file pin
  for file in $files; do
    pin=$(pinned_hash "$file")
    [[ $pin =~ ^[0-9a-f]{64}$ ]] || return 1
    [[ -f $dir/$file && ! -L $dir/$file ]] || return 1
    [[ $(file_hash "$dir/$file") == "$pin" ]] || return 1
  done
}
mode_of() { stat -c %a "$1" 2>/dev/null || stat -f %Lp "$1"; }

target="$hermes_home/plugins/$name"
check_installed() {
  local entry base extra=0
  [[ -d $target && ! -L $target && $(mode_of "$target") == 700 ]] || return 1
  matches_pin "$target" || return 1
  for entry in "$target"/* "$target"/.[!.]*; do
    [[ -e $entry || -L $entry ]] || continue
    base=${entry##*/}
    if [[ " $files " == *" $base "* ]]; then
      [[ $(mode_of "$entry") == 600 ]] || return 1
    elif [[ $base == __pycache__ && -d $entry && ! -L $entry ]]; then
      # Python writes bytecode next to the imported plugin; it is not code we ship.
      :
    else
      extra=1
    fi
  done
  ((extra == 0))
}

if [[ $mode == check ]]; then
  if check_installed; then
    printf '%s installed copy matches the pinned SHA-256 (%s).\n' "$name" "$target"
    exit 0
  fi
  printf '%s installed copy is missing or differs from the pinned SHA-256 (%s).\n' "$name" "$target" >&2
  exit 1
fi

matches_pin "$plugin_dir" || {
  printf 'Source files of %s do not match SHA256SUMS; refusing to install.\n' "$name" >&2
  exit 1
}
mkdir -p "$hermes_home/plugins"
if [[ -L $target ]]; then printf 'Refusing a symlinked plugin directory.\n' >&2; exit 1; fi
install -d -m 700 "$target"
chmod 700 "$target"
for file in $files; do
  tmp=$(mktemp "$target/.$file.XXXXXX")
  cp -- "$plugin_dir/$file" "$tmp"
  chmod 600 "$tmp"
  mv -f -- "$tmp" "$target/$file"
done
check_installed || { printf 'Installed copy failed the pinned SHA-256 read-back.\n' >&2; exit 1; }
printf '%s installed into %s (pinned SHA-256 verified).\n' "$name" "$target"
if ((enable)); then
  if command -v hermes >/dev/null 2>&1; then
    HERMES_HOME=$hermes_home hermes plugins enable "$name"
  else
    printf 'BLOCKED: hermes is not on PATH; run: HERMES_HOME=%s hermes plugins enable %s\n' "$hermes_home" "$name" >&2
    exit 3
  fi
fi
