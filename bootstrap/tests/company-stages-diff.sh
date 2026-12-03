#!/usr/bin/env bash
# SPDX-License-Identifier: BUSL-1.1
# Company edition: see LICENSE-COMPANY at the repository root.
# Differential test (ADR 0003 R3-d, docs/spec/company-stages.md §10): the same Company
# install/verify scenario through the Shell (OAOS_COMPANY_SHELL=1) and through `oaos-company`
# (OAOS_COMPANY_BIN), each on a fresh database, fresh roles and the same HOME path. Every step
# compares stdout, stderr, the exit code, the state file, the evidence JSON and the external
# calls (psql, pg_dump, pg_restore, createdb, dropdb, runuser, sudo, systemctl, loginctl,
# nginx, openssl, curl, ss, getent — arguments in order) after normalizing time stamps and
# random names; the end of each run also compares the migration history and object owners.
# Run with: OAOS_COMPANY_BIN=target/release/oaos-company \
#   pg_virtualenv bash -e -o pipefail bootstrap/tests/company-stages-diff.sh
set -Eeuo pipefail
[[ -z ${DIFF_TRACE:-} ]] || set -x
repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
[[ -n ${PGPORT:-} ]] || { printf 'Temporary PostgreSQL (pg_virtualenv) is required.\n' >&2; exit 3; }
bin=${OAOS_COMPANY_BIN:-${SMOKE_OAOS_COMPANY_BIN:-}}
[[ -n $bin && -x $bin ]] || { printf 'OAOS_COMPANY_BIN (built oaos-company) is required.\n' >&2; exit 3; }
unset OAOS_COMPANY_BIN OAOS_COMPANY_BIN_RESOLVED OAOS_COMPANY_BIN_HELP OAOS_COMPANY_SHELL
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
fail() { printf 'FAIL: %s\n' "$1" >&2; exit 1; }

# --- Host mocks (as in the phase smokes) and call-logging wrappers ---------------------------
mkdir -p "$work/mock" "$work/wrap"
cat > "$work/mock/systemctl" <<'MOCK'
#!/usr/bin/env bash
if [[ ${1:-} == --user ]]; then
  case ${2:-} in
    show-environment|list-unit-files|daemon-reload|enable|restart|start) exit 0 ;;
    is-enabled) printf 'enabled\n'; exit 0 ;;
    is-active) printf 'active\n'; exit 0 ;;
    show) printf 'success\n'; exit 0 ;;
  esac
  exit 1
fi
case ${1:-} in
  is-enabled) printf 'enabled\n' ;;
  is-active) printf 'active\n' ;;
  *) exit 1 ;;
esac
MOCK
for tool in loginctl nginx openssl; do printf '#!/usr/bin/env bash\nexit 0\n' > "$work/mock/$tool"; done
cat > "$work/mock/ss" <<'MOCK'
#!/usr/bin/env bash
printf 'State Recv-Q Send-Q Local Address:Port Peer Address:Port\nLISTEN 0 5 127.0.0.1:8765 0.0.0.0:*\n'
MOCK
cat > "$work/mock/sudo" <<'MOCK'
#!/usr/bin/env bash
[[ ${1:-} == -n ]] || exit 1
shift
"$@"
MOCK
cat > "$work/mock/getent" <<'MOCK'
#!/usr/bin/env bash
if [[ ${1:-} == passwd ]]; then printf '%s:x:1000:1000::%s:/bin/bash\n' "$2" "$HOME"; else /usr/bin/getent "$@"; fi
MOCK
cat > "$work/mock/runuser" <<'MOCK'
#!/usr/bin/env bash
[[ ${1:-} == -u && ${2:-} == postgres && ${3:-} == -- ]] || exit 1
shift 3
"$@"
MOCK
for name in psql pg_dump pg_restore createdb dropdb runuser sudo systemctl loginctl nginx openssl curl ss getent; do
  cat > "$work/wrap/$name" <<WRAP
#!/usr/bin/env bash
{ printf '%s' '$name'; printf ' %q' "\$@"; printf '\n'; } >> "\${DIFF_CALLS:-/dev/null}"
IFS=: read -r -a dirs <<< "\$PATH"
for dir in "\${dirs[@]}"; do
  [[ \$dir == '$work/wrap' ]] && continue
  [[ -x \$dir/$name ]] && exec "\$dir/$name" "\$@"
done
exit 127
WRAP
done
chmod 700 "$work/mock/"* "$work/wrap/"*

# --- Fixed paths shared by both runs ----------------------------------------------------------
run="$work/run"
export HOME="$run/home" PATH="$work/wrap:$work/mock:$PATH" OAOS_NO_LOG_FILE=1 OAOS_BIN_OFFLINE=1
export OAOS_COMPANY_USER OAOS_COMPANY_E_ID=E-diff-test
OAOS_COMPANY_USER=$(id -un)
export PGHOST=localhost PGHOSTADDR=127.0.0.1 OAOS_COMPANY_PG_SOCKET_DIR=/tmp
export OAOS_COMPANY_NGINX_VHOST="$run/vhost.conf" OAOS_COMPANY_BACKUP_DIR="$run/backup"
export OAOS_COMPANY_KEY_BACKUP_DIR="$run/key-backup" OAOS_COMPANY_ROLLBACK_DIR="$run/rollback"
export OAOS_COMPANY_HTTPS_ORIGIN=https://e.example.test
export OAOS_COMPANY_DEFAULT_PROVIDER=opencode-go OAOS_COMPANY_DEFAULT_MODEL=kimi-k2
database=company_diff
super_psql() { env -u PGOPTIONS PGDATABASE=postgres psql -X -q -A -t -v ON_ERROR_STOP=1 "$@"; }

fresh() {
  rm -rf -- "$run"
  mkdir -p "$HOME/.oaos-install" "$HOME/.config/oaos-company" "$run/backup" "$run/key-backup" "$run/rollback"
  chmod 700 "$run/backup" "$run/key-backup" "$run/rollback" "$HOME/.config/oaos-company"
  printf 'server { listen 443 ssl; }\n' > "$run/vhost.conf"
  super_psql -c "DROP DATABASE IF EXISTS $database" >/dev/null
  for role in diff_rt oaos_company_runtime oaos_company_backup oaos_company_maint \
              oaos_company_maintenance oaos_company_definer oaos_company_owner; do
    super_psql -c "DROP ROLE IF EXISTS $role" >/dev/null
  done
  super_psql -c "CREATE DATABASE $database" >/dev/null
  super_psql -c 'CREATE ROLE diff_rt NOSUPERUSER NOBYPASSRLS' >/dev/null
  super_psql -c "GRANT CREATE ON DATABASE $database TO diff_rt" >/dev/null
  export PGDATABASE=$database PGOPTIONS='-c role=diff_rt'
  printf 'OAOS_COMPANY_USER=%s\nOAOS_COMPANY_E_ID=%s\nPGDATABASE=%s\nPGHOST=%s\nPGUSER=%s\nOAOS_COMPANY_HTTPS_ORIGIN=%s\nOAOS_COMPANY_NGINX_VHOST=%s\nOAOS_COMPANY_BACKUP_DIR=%s\nOAOS_COMPANY_KEY_BACKUP_DIR=%s\nOAOS_COMPANY_ROLLBACK_DIR=%s\n' \
    "$OAOS_COMPANY_USER" "$OAOS_COMPANY_E_ID" "$database" "$PGHOST" "${PGUSER:-}" \
    "$OAOS_COMPANY_HTTPS_ORIGIN" "$OAOS_COMPANY_NGINX_VHOST" "$OAOS_COMPANY_BACKUP_DIR" \
    "$OAOS_COMPANY_KEY_BACKUP_DIR" "$OAOS_COMPANY_ROLLBACK_DIR" > "$HOME/.config/oaos-company/deployment.conf"
  chmod 600 "$HOME/.config/oaos-company/deployment.conf"
  printf 'PGDATABASE=%s\n' "$database" > "$HOME/.config/oaos-company/.env"
  chmod 600 "$HOME/.config/oaos-company/.env"
}

# Fixture edits made identically for both runs (not compared).
set_state() {
  python3 - "$HOME/.oaos-install/company-state.json" "$@" <<'PY'
import json, os, sys
path = sys.argv[1]
state = json.load(open(path, encoding='utf-8')) if os.path.exists(path) else {'edition': 'company', 'stages': {}}
for item in sys.argv[2:]:
    stage, status = item.split('=')
    state.setdefault('stages', {})[stage] = {'status': status, 'updated_at': '2026-01-01T00:00:00Z', 'detail': 'fixture'}
json.dump(state, open(path, 'w', encoding='utf-8'), indent=2)
PY
}
project_state() {
  printf '{"edition":"project","stages":{"stack":{"status":"done"},"verify":{"status":"verified"}}}\n' > "$HOME/.oaos-install/state.json"
}
organization() {
  env -u PGOPTIONS psql -X -q -v ON_ERROR_STOP=1 >/dev/null <<'SQL'
INSERT INTO company.organizations(slug) VALUES ('diff-org');
INSERT INTO company.members(org_id, project_user_id, role, state)
  SELECT id, 'diff-admin', 'admin', 'active' FROM company.organizations WHERE slug = 'diff-org';
SQL
}

# step NAME KIND ARGS...: KIND is install, verify or migrate.
step() {
  local name=$1 kind=$2 code=0 dir script
  dir="$work/$impl/$name"
  shift 2
  mkdir -p "$dir"
  case $kind in
    install) script=editions/company/install.sh ;;
    verify) script=bootstrap/verify/company-verify.sh ;;
    migrate) script=editions/company/lib/migrate.sh ;;
  esac
  : > "$work/calls"
  find "$HOME/.oaos-install/evidence" -type f -delete 2>/dev/null || true
  local -a command=(env DIFF_CALLS="$work/calls")
  if [[ $impl == sh ]]; then command+=(OAOS_COMPANY_SHELL=1); else command+=(OAOS_COMPANY_BIN="$bin"); fi
  # shellcheck disable=SC2206 # DIFF_ENV holds NAME=value words without spaces
  command+=(${DIFF_ENV:-})
  "${command[@]}" bash "$repo_root/$script" "$@" > "$dir/out" 2> "$dir/err" || code=$?
  printf '%s\n' "$code" > "$dir/code"
  cp "$work/calls" "$dir/calls"
  if [[ -f $HOME/.oaos-install/company-state.json ]]; then cp "$HOME/.oaos-install/company-state.json" "$dir/state"; fi
  local evidence
  evidence=$(find "$HOME/.oaos-install/evidence" -type f -name '*.json' 2>/dev/null | head -n 1 || true)
  if [[ -n $evidence ]]; then
    cp "$evidence" "$dir/evidence"
    [[ $(stat -c %a "$evidence") == 600 && $(stat -c %a "$HOME/.oaos-install/evidence") == 700 ]] || fail "$impl $name evidence modes"
  fi
}

scenario() {
  fresh
  step help install --help
  step status-empty install --status
  step dry-c03 install --stage c03 --dry-run
  step dry-c18 install --stage c18 --dry-run
  step dry-c19 install --stage c19 --dry-run
  step dry-c20 install --stage c20 --dry-run
  step bad-stage install --stage c21
  step bad-twice install --stage c03 --stage c04
  step verify-usage verify --phase c01
  step verify-help verify --help
  step c01-no-project install --stage c01
  step c01-verify-unapplied verify --phase c01 --read-back
  project_state
  step c01 install --stage c01
  step c01-rerun install --stage c01
  step c01-verify verify --phase c01 --read-back
  step c03-gate install --stage c03
  set_state c02=verified
  step c03 install --stage c03
  step c03-verify verify --phase c03 --read-back
  step c04 install --stage c04
  step c04-verify verify --phase c04 --read-back
  step c05 install --stage c05
  step c05-verify verify --phase c05 --read-back
  step c06 install --stage c06
  step c06-verify verify --phase c06 --read-back
  step c07 install --stage c07
  step c07-verify verify --phase c07 --read-back
  step c08 install --stage c08
  step c08-verify verify --phase c08 --read-back
  step c16-no-org install --stage c16
  organization
  step c16 install --stage c16
  step c16-verify verify --phase c16 --read-back
  step c11 install --stage c11
  step c11-verify verify --phase c11 --read-back
  DIFF_ENV=OAOS_COMPANY_GWS_STATE=bogus step c13-bad-state install --stage c13
  DIFF_ENV=OAOS_COMPANY_G13_STATE=maybe step c16-bad-state install --stage c16
  step c15-gate install --stage c15
  step c18-gate install --stage c18
  step c18-verify-gate verify --phase c18 --read-back
  step c17-gate install --stage c17
  step migrate-check migrate --check --through 12
  step migrate-usage migrate --through 0
  step status-end install --status
  env -u PGOPTIONS psql -X -q -A -t -v ON_ERROR_STOP=1 -c \
    "SELECT string_agg(version || ':' || checksum, ',' ORDER BY version) FROM company.schema_migrations" \
    > "$work/$impl/db-history"
  env -u PGOPTIONS psql -X -q -A -t -v ON_ERROR_STOP=1 -c \
    "SELECT string_agg(DISTINCT c.relowner::regrole::text, ',') FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 'company'" \
    > "$work/$impl/db-owners"
  find "$run/rollback" -name company.dump | sed -E 's/[0-9]{8}T[0-9]{6}Z\.[A-Za-z0-9]+/<SNAPSHOT>/' | sort > "$work/$impl/snapshots"
}

impl='sh'; scenario
impl='rs'; scenario

normalize() {
  python3 - "$1" "$work" <<'PY'
import hashlib, json, re, sys
path, work = sys.argv[1:3]
text = open(path, encoding='utf-8', errors='replace').read()
text = text.replace(work, '<W>')
text = re.sub(r'\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d[+-]\d{4}', '<TS>', text)
text = re.sub(r'\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ', '<TSZ>', text)
text = re.sub(r'\d{8}T\d{6}Z(\.[A-Za-z0-9]{6})?', '<STAMP>', text)
text = re.sub(r'tmp\.[A-Za-z0-9]{10}', 'tmp.<R>', text)
text = re.sub(r'\.env-[A-Za-z0-9_]{8}', '.env-<R>', text)
text = re.sub(r'[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}', '<UUID>', text)
if path.endswith('/evidence'):
    doc = json.loads(text)
    doc['stdout']['sha256'] = hashlib.sha256(doc['stdout']['redacted'].encode()).hexdigest()
    text = json.dumps(doc, indent=1, sort_keys=True, ensure_ascii=False)
sys.stdout.write(text)
PY
}
steps=0
for dir in "$work/sh"/*/; do
  name=$(basename "$dir")
  [[ -d $work/rs/$name ]] || fail "rs step $name missing"
  for artifact in code out err state evidence calls; do
    [[ -e $dir/$artifact || -e $work/rs/$name/$artifact ]] || continue
    [[ -e $dir/$artifact && -e $work/rs/$name/$artifact ]] || fail "$name: $artifact exists in one implementation only"
    if ! diff -u <(normalize "$dir/$artifact") <(normalize "$work/rs/$name/$artifact") > "$work/diff"; then
      cat "$work/diff" >&2
      fail "$name: $artifact differs between Shell and oaos-company"
    fi
  done
  steps=$((steps + 1))
done
for artifact in db-history db-owners snapshots; do
  diff -u "$work/sh/$artifact" "$work/rs/$artifact" || fail "$artifact differs"
done
[[ -s $work/sh/c01-verify/evidence && -s $work/rs/c16-verify/evidence ]] || fail 'evidence JSON was not written'
grep -q '^psql ' "$work/rs/c03/calls" && grep -q '^runuser ' "$work/rs/c03/calls" || fail 'the binary run made no external calls'
[[ $(< "$work/sh/c16-verify/code") == 0 && $(< "$work/sh/c01-verify/code") == 0 ]] || fail 'scenario did not reach the verified phases'
printf 'PASS: Shell and oaos-company agree on %s steps (stdout, stderr, exit code, state, evidence JSON, external calls) and on the database history, owners and snapshots\n' "$steps"

# --- Evidence JSON byte for byte: python3 evidence.py and oaos-company evidence --------------
ev="$work/evidence-bytes"
mkdir -p "$ev/home/.config/oaos-company" "$ev/home/.oaos-install" "$ev/rollback/c03-20260101T000000Z.abcdef" \
  "$ev/rollback/c03-20260102T000000Z.zzzzzz" "$ev/rollback/c04-20260103T000000Z.qqqqqq"
printf 'OAOS_COMPANY_E_ID=E-evidence-bytes\r\n' > "$ev/home/.config/oaos-company/deployment.conf"
printf 'PGDATABASE=x\nSLACK_BOT_TOKEN=  xoxb-secret-value-123  \nOAOS_COMPANY_CONSOLE_SECRET=c2VjcmV0LXZhbHVlLWZvci1kaWZm\nNOT_SECRET=visible-value\n' \
  > "$ev/home/.config/oaos-company/.env"
printf '127.0.0.1:5432:*:oaos_company_backup:%s\n' "$(printf 'ab%.0s' $(seq 32))" > "$ev/home/.config/oaos-company/db-jobs.pgpass"
printf '{"edition":"company","stages":{"c03":{"status":"applied"}}}\n' > "$ev/home/.oaos-install/company-state.json"
printf '%s\r\n' '#   CHECK                    RESULT  EVIDENCE' \
  '1   Migration checksum       PASS    Version 3 matches SQL SHA-256' \
  'Runtime role boundary        FAIL' 'Safe reboot and recovery     MANUAL' \
  'External round-trip          SKIP' 'CHECK                       RESULT' \
  "xoxb-secret-value-123 api_key = hunter2-long Bearer abc.def password: 'pw-1'" \
  "abcdefg $(printf 'f%.0s' $(seq 44)) SCRAM-SHA-256\$4096:salt AbCdEfGhIjKlMnOpQrStUvWxYz0123456789== é ü 中文 tab	end" \
  'Summary: PASS=1 FAIL=1 MANUAL=1 SKIP=1' > "$ev/out"
printf 'control \001 and \033 chars\rmid-line return\n' >> "$ev/out"
evidence_run() {
  env -i PATH="$PATH" HOME="$ev/home" OAOS_COMPANY_ROLLBACK_DIR="$ev/rollback" API_TOKEN=abcdef \
    OTHER_SECRET=bcdefg OAOS_COMPANY_E_ID=E-ignored "$@" c03 2 2026-01-01T00:00:00Z 2026-01-01T00:00:05Z "$ev/out"
}
py_path=$(evidence_run python3 "$repo_root/editions/company/lib/evidence.py") || fail 'evidence.py'
rs_path=$(evidence_run "$bin" evidence) || fail 'oaos-company evidence'
[[ $py_path != "$rs_path" && -f $py_path && -f $rs_path ]] || fail 'two evidence files'
cmp "$py_path" "$rs_path" || { diff -u "$py_path" "$rs_path" >&2 || true; fail 'evidence JSON differs between evidence.py and oaos-company evidence'; }
[[ $(stat -c %a "$rs_path") == 600 ]] || fail 'evidence file mode'
! grep -Fq 'xoxb-secret-value-123' "$rs_path" || fail 'secret reached the evidence JSON'
code=0; "$bin" evidence c21 0 a b "$ev/out" >/dev/null 2>&1 || code=$?
[[ $code == 2 ]] || fail 'evidence usage exit code'
printf 'PASS: evidence JSON is byte-identical between evidence.py and oaos-company evidence (redaction, rows, rollback reference, state, CRLF, Unicode, control characters)\n'
