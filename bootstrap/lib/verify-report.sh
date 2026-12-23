#!/usr/bin/env bash
# Verify judging engine shared by every Shell verifier (docs/spec/oaos-cli.md C-80..C-86).
# A verifier calls `record` / `manual_or_confirmed` for each check and ends with
# `verify_report "$json"; exit $?`. With a verified oaos binary, `oaos verify report` prints the
# table or JSON and decides the exit code; otherwise the Shell fallback below does the same.
# Keep syntax compatible with macOS Bash 3.2.
#
# Exit: 0 every check PASS (SKIP allowed) · 2 no FAIL but MANUAL pending · 1 any FAIL.

labels=()
statuses=()
evidence=()
# Space-separated items confirmed with --confirm (each surrounded by spaces).
confirmed=${confirmed:-' '}

record() {
  local text=$3
  # Rows are tab-separated, one per line: evidence never carries a tab or a newline.
  text=${text//$'\t'/ }
  text=${text//$'\n'/ }
  labels+=("$1"); statuses+=("$2"); evidence+=("$text")
}

# manual_or_confirmed LABEL ITEM CONFIRMED_EVIDENCE MANUAL_EVIDENCE
manual_or_confirmed() {
  if [[ $confirmed == *" $2 "* ]]; then record "$1" PASS "Owner confirmed: $3"
  else record "$1" MANUAL "$4"; fi
}

verify_rows() {
  local i
  for i in "${!labels[@]}"; do
    printf '%s\t%s\t%s\n' "${labels[$i]}" "${statuses[$i]}" "${evidence[$i]}"
  done
}

# verify_report JSON(0|1)
verify_report() {
  local json=${1:-0} bin
  if declare -F oaos_bin_for >/dev/null 2>&1 && bin=$(oaos_bin_for verify report); then
    if ((json)); then verify_rows | "$bin" verify report --json; else verify_rows | "$bin" verify report; fi
    return
  fi
  verify_report_shell "$json"
}

verify_report_shell() {
  local json=${1:-0} pass=0 fail=0 manual=0 skip=0 status i
  for status in "${statuses[@]}"; do
    case $status in PASS) ((pass+=1));; FAIL) ((fail+=1));; MANUAL) ((manual+=1));; SKIP) ((skip+=1));; esac
  done
  if ((json)) && ! platform_python >/dev/null 2>&1; then
    printf 'Python 3 unavailable; --json output fell back to the table.\n' >&2
    json=0
  fi
  if ((json)); then
    for i in "${!labels[@]}"; do
      printf '%s\t%s\t%s\t%s\n' "$((i+1))" "${labels[$i]}" "${statuses[$i]}" "${evidence[$i]}"
    done | oaos_python -c '
import json, sys
rows = []
for line in sys.stdin:
    number, label, status, evidence = line.rstrip("\n").split("\t", 3)
    rows.append(dict(number=int(number), check=label, status=status, evidence=evidence))
summary = {key: sum(row["status"] == key for row in rows) for key in ("PASS", "FAIL", "MANUAL", "SKIP")}
print(json.dumps({"checks": rows, "summary": summary}, ensure_ascii=False))
'
  else
    printf '%-3s %-22s %-7s %s\n' '#' CHECK RESULT EVIDENCE
    for i in "${!labels[@]}"; do
      printf '%-3s %-22s %-7s %s\n' "$((i+1))" "${labels[$i]}" "${statuses[$i]}" "${evidence[$i]}"
    done
    printf 'Summary: PASS=%s FAIL=%s MANUAL=%s SKIP=%s\n' "$pass" "$fail" "$manual" "$skip"
    if ((fail == 0 && manual > 0)); then
      printf 'MANUAL pending: %s check(s) need human evidence; installation is not complete until they pass.\n' "$manual"
    fi
  fi
  if ((fail > 0)); then return 1; fi
  if ((manual > 0)); then return 2; fi
  return 0
}
