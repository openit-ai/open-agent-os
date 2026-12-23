#!/usr/bin/env bash
# Differential test for the read-only platform decisions (docs/spec/oaos-cli.md C-43..C-51):
# `oaos platform file-check / loopback-only / path / hermes-home` against the Shell fallback
# of the host lane (Linux or macOS). Needs OAOS_BIN (a built oaos for this host).
set -Eeuo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
[[ -x ${OAOS_BIN:-} ]] || { printf 'FAIL: OAOS_BIN is not an executable\n' >&2; exit 1; }
bin=$OAOS_BIN
temp_root=$(mktemp -d)
trap 'chmod -R u+rwx "$temp_root" 2>/dev/null; rm -rf -- "$temp_root"' EXIT
for name in ${!OAOS_@}; do unset "$name"; done
# shellcheck source=bootstrap/lib/common.sh
. "$repo_root/bootstrap/lib/common.sh"
# shellcheck source=bootstrap/lib/platform.sh
. "$repo_root/bootstrap/lib/platform.sh"
fail() { printf 'FAIL: %s\n' "$1" >&2; exit 1; }
os_detect >/dev/null || fail "host lane not supported"; lane=$OAOS_PLATFORM
[[ $lane == linux || $lane == macos ]] || { printf 'SKIP: platform-diff runs on Linux and macOS\n'; exit 0; }
# oaos-bin.sh is not loaded, so the Shell checks below are the fallback implementations.
declare -F oaos_bin_for >/dev/null && fail 'fallback expected (oaos-bin.sh must not be loaded)'

cases=0
check_case() {
  local label=$1 file=$2 rust=0 shell=0
  "$bin" platform file-check "$file" 2>/dev/null || rust=$?
  "platform_${lane}_secret_check" "$file" 2>/dev/null || shell=$?
  ((rust == 0)) && rust=PASS || rust=FAIL
  ((shell == 0)) && shell=PASS || shell=FAIL
  [[ $rust == "$shell" ]] || fail "file-check $label: oaos $rust, Shell $shell"
  cases=$((cases + 1))
}
for dmode in 700 711 750 755 770 775 777 1777; do
  dir="$temp_root/d$dmode"; mkdir -p "$dir"
  for fmode in 600 400 640 644 666 700; do
    printf 'x\n' > "$dir/f$fmode"; chmod "$fmode" "$dir/f$fmode"
  done
  ln -s "$dir/f600" "$dir/link600"; ln -s "$dir/f644" "$dir/link644"
  chmod "$dmode" "$dir"
  for f in f600 f400 f640 f644 f666 f700 link600 link644 missing; do check_case "dir $dmode/$f" "$dir/$f"; done
done
mkdir -p "$temp_root/sub"; check_case 'a directory' "$temp_root/sub"
# The macOS fallback used to skip the parent directory's write bits (C-46); both agree now.
dir="$temp_root/open"; mkdir -p "$dir"; printf 'x\n' > "$dir/s"; chmod 600 "$dir/s"; chmod 777 "$dir"
"$bin" platform file-check "$dir/s" 2>/dev/null && fail 'oaos accepted a secret in a world-writable directory'
"platform_${lane}_secret_check" "$dir/s" && fail 'Shell accepted a secret in a world-writable directory'

for a in 127.0.0.1:9119 '[::1]:9119' ::1:9119 localhost:9119 '[::ffff:127.0.0.1]:9119' 0.0.0.0:9119 '*:9119' '[::]:9119' 192.168.0.2:9119; do
  r=0; s=0
  "$bin" platform loopback-only "$a" || r=$?
  platform_listeners_loopback_only "$a" || s=$?
  [[ $r == "$s" ]] || fail "loopback-only $a: oaos $r, Shell $s"
  cases=$((cases + 1))
done
"$bin" platform loopback-only 127.0.0.1:1 0.0.0.0:1 && fail 'one non-loopback address must fail the list'

for name in state logs backups cache wiki relay himalaya scripts bin; do
  [[ $("$bin" platform path "$name") == "$(platform_path "$name")" ]] || fail "path $name differs"
  cases=$((cases + 1))
done
[[ $("$bin" platform hermes-home) == "$(platform_hermes_home)" ]] || fail 'hermes-home differs'
[[ $(HERMES_HOME=/x "$bin" platform hermes-home) == /x ]] || fail 'HERMES_HOME override'
[[ $("$bin" platform detect) == "$lane" ]] || fail 'detect differs from os_detect'
[[ $("$bin" platform arch) == "$(platform_arch)" ]] || fail 'arch differs'
printf 'x' > "$temp_root/h"; [[ $("$bin" platform sha256 "$temp_root/h") == "$(platform_sha256 "$temp_root/h")" ]] || fail 'sha256 differs'

printf 'PASS: oaos platform agrees with the %s Shell fallback on %s cases (file-check modes, links, world-writable parent, loopback, paths, hermes-home, detect, arch, sha256)\n' "$lane" "$cases"
