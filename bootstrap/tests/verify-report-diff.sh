#!/usr/bin/env bash
# Differential test for the shared verify judging engine (docs/spec/oaos-cli.md C-80..C-86):
# `oaos verify report` against the Shell fallback (bootstrap/lib/verify-report.sh) on generated
# rows — byte-identical table and JSON, same exit code. Needs OAOS_BIN (a built oaos).
set -Eeuo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
[[ -x ${OAOS_BIN:-} ]] || { printf 'FAIL: OAOS_BIN is not an executable\n' >&2; exit 1; }
bin=$OAOS_BIN
temp_root=$(mktemp -d)
trap 'rm -rf -- "$temp_root"' EXIT
for name in ${!OAOS_@}; do unset "$name"; done
# shellcheck source=bootstrap/lib/common.sh
. "$repo_root/bootstrap/lib/common.sh"
# shellcheck source=bootstrap/lib/platform.sh
. "$repo_root/bootstrap/lib/platform.sh"
os_detect >/dev/null
fail() { printf 'FAIL: %s\n' "$1" >&2; exit 1; }

statuses_pool=(PASS PASS PASS FAIL MANUAL SKIP)
evidence_pool=('doctor ok' 'say "hi" \ back' 'Owner confirmed: gateway answered' '0 secret-like matches' '한글 근거' 'path C:\Users\x' '')
runs=0
for seed in $(seq 1 60); do
  RANDOM=$seed
  # shellcheck source=bootstrap/lib/verify-report.sh
  . "$repo_root/bootstrap/lib/verify-report.sh"
  n=$((RANDOM % 22))
  for ((i = 0; i < n; i++)); do
    record "Check $i" "${statuses_pool[$((RANDOM % ${#statuses_pool[@]}))]}" "${evidence_pool[$((RANDOM % ${#evidence_pool[@]}))]}"
  done
  for json in 0 1; do
    s=0; r=0
    verify_report_shell "$json" > "$temp_root/shell" || s=$?
    if ((json)); then verify_rows | "$bin" verify report --json > "$temp_root/rust" || r=$?
    else verify_rows | "$bin" verify report > "$temp_root/rust" || r=$?; fi
    [[ $s == "$r" ]] || fail "seed $seed json=$json: exit Shell $s, oaos $r"
    cmp -s "$temp_root/shell" "$temp_root/rust" || { diff "$temp_root/shell" "$temp_root/rust" | head -5 >&2; fail "seed $seed json=$json: output differs"; }
    runs=$((runs + 1))
  done
done

# Evidence is masked and rows are well-formed; a malformed row is 3 (the verifier is broken).
leak=$(printf 'Leak\tFAIL\ttoken=abcdefghijkl\n' | "$bin" verify report || true)
grep -Fq 'token=[REDACTED]' <<< "$leak" || fail 'evidence not masked'
code=0; printf 'x\tMAYBE\ty\n' | "$bin" verify report >/dev/null 2>&1 || code=$?
[[ $code == 3 ]] || fail "unknown status: exit $code (want 3)"
# shellcheck source=bootstrap/lib/verify-report.sh
. "$repo_root/bootstrap/lib/verify-report.sh"
record 'Tabs' PASS $'a\tb\nc'
[[ $(verify_rows) == $'Tabs\tPASS\ta b c' ]] || fail 'record must flatten tabs and newlines'

printf 'PASS: oaos verify report matches the Shell engine byte for byte on %s generated reports (table and JSON, exit 0/1/2); evidence masked; malformed rows exit 3\n' "$runs"
