#!/usr/bin/env bash
# Differential test for the single secret-pattern list (docs/spec/oaos-cli.md C-11, C-12):
# `oaos redact` / `oaos scan-secrets` (crates/oaos-shared/src/secrets.rs) against the Shell sed
# fallback (redact_shell) and the verifiers' Python scan, on generated lines.
# Needs OAOS_BIN (a built oaos). Prints only counts; never prints a secret-like sample.
set -Eeuo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
[[ -x ${OAOS_BIN:-} ]] || { printf 'FAIL: OAOS_BIN is not an executable\n' >&2; exit 1; }
temp_root=$(mktemp -d)
trap 'rm -rf -- "$temp_root"' EXIT
# shellcheck source=bootstrap/lib/common.sh
. "$repo_root/bootstrap/lib/common.sh"
fail() { printf 'FAIL: %s\n' "$1" >&2; exit 1; }

corpus="$temp_root/corpus.txt"
python3 - "$corpus" <<'PY'
import random, string, sys
random.seed(20261202)
alnum = string.ascii_letters + string.digits + '_-'
def tok(n): return ''.join(random.choice(alnum) for _ in range(n))
prefixes = ['sk-', 'ghp_', 'nous_', 'AIza', 'xoxb-', 'AKIA', 'vck_']
keys = ['api_key', 'API-KEY', 'apikey', 'token', 'Secret', 'PASSWORD', 'OPENAI_API_KEY', 'TELEGRAM_BOT_TOKEN']
lines = []
for _ in range(400):
    kind = random.randrange(8)
    if kind == 0: lines.append(f'log {random.choice(prefixes)}{tok(random.randint(8, 40))} end')
    elif kind == 1: lines.append(f'bot {random.randint(10**7, 10**10 - 1)}:{tok(random.randint(35, 45))}')
    elif kind == 2: lines.append(f'Authorization: Bearer {tok(random.randint(8, 30))}')
    elif kind == 3: lines.append(f'{random.choice(keys)}={tok(random.randint(8, 30))}')
    elif kind == 4: lines.append(f'{random.choice(keys)}: "{tok(random.randint(8, 20))}"')
    elif kind == 5: lines.append(f"{random.choice(keys)} = '{tok(random.randint(8, 20))}'")
    elif kind == 6: lines.append(f'{random.choice(keys)}: ${{{random.choice(keys).upper().replace("-", "_")}}}')
    else: lines.append(random.choice(['model: default', 'max_tokens: 4096', 'nothing here', '# comment line', 'tokens used 42']))
open(sys.argv[1], 'w').write('\n'.join(lines) + '\n')
PY
total=$(wc -l < "$corpus" | tr -d ' ')

# 1. Masking: neither implementation leaves a secret-like value that the detector still sees.
for impl in rust shell; do
  if [[ $impl == rust ]]; then "$OAOS_BIN" redact < "$corpus" > "$temp_root/$impl.out"
  else redact_shell < "$corpus" > "$temp_root/$impl.out"; fi
  [[ $(wc -l < "$temp_root/$impl.out" | tr -d ' ') == "$total" ]] || fail "$impl redact changed the line count"
  left=$("$OAOS_BIN" scan-secrets "$temp_root/$impl.out" || true)
  [[ $left == 0 ]] || fail "$impl redact left $left secret-like value(s)"
done
# Both mask the same lines, except `${NAME}` references: sed masks them, the single list keeps
# them (a reference names a variable; config.yaml uses them on purpose) and masks only a default.
# macOS Bash 3.2 cannot parse a quoted `${` inside $(...), so the literals live in variables.
ref_text='$''{'
ref_re='\$\{'
ref_awk='index($1, ref) == 0 && $2 != $3 {n++} END {print n + 0}'
ref_in='api_key: $''{KEY:-abcdefgh}'
ref_out='api_key: $''{KEY:-[REDACTED]}'
differ=$(paste -d '\t' "$corpus" "$temp_root/rust.out" "$temp_root/shell.out" | awk -F'\t' -v ref="$ref_text" "$ref_awk")
[[ $differ == 0 ]] || fail "rust and shell redact differ on $differ line(s) without references"
refs=$(grep -c -- "$ref_re" "$corpus" || true)
[[ $(grep -c -- "$ref_re" "$temp_root/rust.out" || true) == "$refs" ]] || fail 'rust redact masked a NAME reference'
[[ $(printf '%s\n' "$ref_in" | "$OAOS_BIN" redact) == "$ref_out" ]] || fail 'reference default not masked'

# 2. Detection: oaos scan-secrets counts the same lines as the verifiers' Python scan.
rust_lines=$({ "$OAOS_BIN" scan-secrets --list "$corpus" || true; } | tail -n +2 | wc -l | tr -d ' ')
# The Python program is read outside $(...): macOS Bash 3.2 miscounts the quotes of a heredoc
# inside a command substitution, so no $(...) is involved here.
IFS= read -r -d '' py_prog <<'PY' || true
import re, sys
pattern = re.compile(
    rb'''(?:sk-|ghp_|nous_|AIza|xoxb-|AKIA|vck_)[A-Za-z0-9_-]{8,}
       |[0-9]{8,10}:[A-Za-z0-9_-]{35,}
       |Bearer[ \t]+[A-Za-z0-9._~+/=-]{8,}
       |(?:api[_-]?key|token|secret|password)["']?[ \t]*[:=][ \t]*["']?(?!\[REDACTED\])[^\s"'$][^\s"']{7,}''',
    re.I | re.X,
)
print(sum(1 for line in open(sys.argv[1], 'rb') if pattern.search(line)))
PY
py_lines=$(python3 -c "$py_prog" "$corpus")
[[ $rust_lines == "$py_lines" ]] || fail "scan-secrets matched $rust_lines line(s), Python $py_lines"

# 3. Documented differences (fixed in the single list): words that merely contain a prefix.
[[ $(printf 'task-list ready\n' | "$OAOS_BIN" redact) == 'task-list ready' ]] || fail 'redact masked a word containing sk-'
[[ $(printf 'max_tokens: 4096\n' | "$OAOS_BIN" redact) == 'max_tokens: 4096' ]] || fail 'redact masked max_tokens'

# 4. Comments and exit codes: 0 clean, 1 found, 3 unreadable; count only, never the value.
printf '# api_key: "your-api-key-here"\nmodel: x\n' > "$temp_root/config.yaml"
[[ $("$OAOS_BIN" scan-secrets --ignore-comments "$temp_root/config.yaml") == 0 ]] || fail 'commented example counted'
code=0; out=$("$OAOS_BIN" scan-secrets "$corpus") || code=$?
[[ $code == 1 && $out =~ ^[0-9]+$ ]] || fail "found: exit $code"
if [[ $(id -u) != 0 ]]; then
  printf 'x\n' > "$temp_root/locked"; chmod 000 "$temp_root/locked"
  code=0; "$OAOS_BIN" scan-secrets "$temp_root/locked" >/dev/null 2>&1 || code=$?
  chmod 600 "$temp_root/locked"
  [[ $code == 3 ]] || fail "unreadable input: exit $code (want 3 BLOCKED)"
fi
if { "$OAOS_BIN" scan-secrets --list "$corpus" || true; } | grep -Eq 'sk-|ghp_|Bearer [A-Za-z]'; then fail 'scan-secrets printed a value'; fi

printf 'PASS: one secret-pattern list — %s generated lines: rust and shell redact agree and leave nothing; scan-secrets matches the Python scan (%s lines); comments, exit codes 0/1/3, no value printed\n' "$total" "$rust_lines"
