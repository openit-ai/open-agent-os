#!/usr/bin/env bash
# SPDX-License-Identifier: BUSL-1.1
# Company edition: see LICENSE-COMPANY at the repository root.
# Run with: pg_virtualenv bash -e -o pipefail bootstrap/tests/company-c03-smoke.sh
set -Eeuo pipefail
repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
# SMOKE_OAOS_COMPANY_BIN=<built oaos-company> runs the same smoke on the binary path: install.sh,
# company-verify.sh and migrate.sh delegate to `oaos-company` (docs/spec/company-stages.md §9).
if [[ -n ${SMOKE_OAOS_COMPANY_BIN:-} ]]; then OAOS_COMPANY_BIN=$SMOKE_OAOS_COMPANY_BIN; export OAOS_COMPANY_BIN; fi
[[ -n ${PGPORT:-} ]] || { printf 'Temporary PostgreSQL (pg_virtualenv) is required.\n' >&2; exit 3; }
temp_root=$(mktemp -d)
trap 'rm -rf -- "$temp_root"' EXIT
fail() { printf 'FAIL: %s\n' "$1" >&2; exit 1; }
mkdir -p "$temp_root/home/.oaos-install" "$temp_root/home/.config/oaos-company" \
  "$temp_root/bin" "$temp_root/backup" "$temp_root/key-backup" "$temp_root/rollback"
chmod 700 "$temp_root/backup" "$temp_root/key-backup" "$temp_root/rollback"
# C02 creates the Company config directory 0700 (the job password file lives there).
chmod 700 "$temp_root/home/.config/oaos-company"
printf 'server { listen 443 ssl; }\n' > "$temp_root/vhost.conf"
python3 - "$temp_root/home/.oaos-install/company-state.json" <<'PY'
import json, sys
with open(sys.argv[1], 'w', encoding='utf-8') as out:
    json.dump({'edition': 'company', 'stages': {'c01': {'status': 'verified'}}}, out)
PY
cat > "$temp_root/bin/systemctl" <<'MOCK'
#!/usr/bin/env bash
case ${1:-} in
  --user) case ${2:-} in
    show-environment) [[ ${OAOS_C03_NO_USER_MANAGER:-0} != 1 ]]; exit $? ;;
    list-unit-files) exit 0 ;;
  esac ;;
  is-enabled) printf 'enabled\n'; exit 0 ;;
  is-active) printf 'active\n'; exit 0 ;;
esac
exit 1
MOCK
cat > "$temp_root/bin/loginctl" <<'MOCK'
#!/usr/bin/env bash
exit 0
MOCK
cat > "$temp_root/bin/nginx" <<'MOCK'
#!/usr/bin/env bash
exit 0
MOCK
cat > "$temp_root/bin/openssl" <<'MOCK'
#!/usr/bin/env bash
exit 0
MOCK
cat > "$temp_root/bin/ss" <<'MOCK'
#!/usr/bin/env bash
printf 'State Recv-Q Send-Q Local Address:Port Peer Address:Port\nLISTEN 0 5 127.0.0.1:8765 0.0.0.0:*\n'
MOCK
cat > "$temp_root/bin/sudo" <<'MOCK'
#!/usr/bin/env bash
[[ ${1:-} == -n ]] || exit 1
shift
"$@"
MOCK
cat > "$temp_root/bin/getent" <<'MOCK'
#!/usr/bin/env bash
if [[ ${1:-} == passwd ]]; then
  printf '%s:x:1000:1000::%s:/bin/bash\n' "$2" "$HOME"
else
  /usr/bin/getent "$@"
fi
MOCK
cat > "$temp_root/bin/runuser" <<'MOCK'
#!/usr/bin/env bash
[[ ${1:-} == -u && ${2:-} == postgres && ${3:-} == -- ]] || exit 1
shift 3
"$@"
MOCK
chmod 700 "$temp_root/bin/"*

export HOME="$temp_root/home" PATH="$temp_root/bin:$PATH" OAOS_NO_LOG_FILE=1
export OAOS_COMPANY_USER OAOS_COMPANY_E_ID=E-c03-test
OAOS_COMPANY_USER=$(id -un)
export PGHOST=localhost PGHOSTADDR=127.0.0.1
export OAOS_COMPANY_PG_SOCKET_DIR=/tmp
export OAOS_COMPANY_NGINX_VHOST="$temp_root/vhost.conf"
export OAOS_COMPANY_BACKUP_DIR="$temp_root/backup"
export OAOS_COMPANY_KEY_BACKUP_DIR="$temp_root/key-backup"
export OAOS_COMPANY_ROLLBACK_DIR="$temp_root/rollback"
export OAOS_COMPANY_HTTPS_ORIGIN=https://e.example.test
printf 'OAOS_COMPANY_USER=%s\nOAOS_COMPANY_E_ID=%s\nPGDATABASE=%s\nPGHOST=%s\nPGUSER=%s\nOAOS_COMPANY_HTTPS_ORIGIN=%s\nOAOS_COMPANY_NGINX_VHOST=%s\nOAOS_COMPANY_BACKUP_DIR=%s\nOAOS_COMPANY_KEY_BACKUP_DIR=%s\nOAOS_COMPANY_ROLLBACK_DIR=%s\n' \
  "$OAOS_COMPANY_USER" "$OAOS_COMPANY_E_ID" "$PGDATABASE" "$PGHOST" "$PGUSER" \
  "$OAOS_COMPANY_HTTPS_ORIGIN" "$OAOS_COMPANY_NGINX_VHOST" "$OAOS_COMPANY_BACKUP_DIR" \
  "$OAOS_COMPANY_KEY_BACKUP_DIR" "$OAOS_COMPANY_ROLLBACK_DIR" \
  > "$HOME/.config/oaos-company/deployment.conf"
chmod 600 "$HOME/.config/oaos-company/deployment.conf"

code=0
bash "$repo_root/editions/company/install.sh" --stage c03 > "$temp_root/blocked" 2>&1 || code=$?
[[ $code == 3 ]] || fail 'C02 verified gate'
grep -Fq 'C01 and C02 must be verified' "$temp_root/blocked" || fail 'gate reason'
python3 - "$HOME/.oaos-install/company-state.json" <<'PY'
import json, sys
path = sys.argv[1]
with open(path, encoding='utf-8') as src:
    state = json.load(src)
state['stages']['c02'] = {'status': 'verified'}
with open(path, 'w', encoding='utf-8') as out:
    json.dump(state, out)
PY
code=0
OAOS_C03_NO_USER_MANAGER=1 bash "$repo_root/editions/company/install.sh" --stage c03 > "$temp_root/no-manager" 2>&1 || code=$?
[[ $code == 3 ]] || fail 'systemd user-manager gate'
grep -Fq 'systemd user manager is unavailable' "$temp_root/no-manager" || fail 'systemd gate reason'
code=0
PGPORT=1 bash "$repo_root/editions/company/install.sh" --stage c03 > "$temp_root/no-db" 2>&1 || code=$?
[[ $code == 3 ]] || fail 'database connection gate'
grep -Fq 'E database connection failed' "$temp_root/no-db" || fail 'database gate reason'

# The temporary cluster authenticates its creator; role startup options make
# all Company SQL run as a separate non-superuser without a password argument.
psql -X -q -v ON_ERROR_STOP=1 -c 'CREATE ROLE c03_test NOSUPERUSER NOBYPASSRLS' >/dev/null
psql -X -q -v ON_ERROR_STOP=1 -c "GRANT CREATE ON DATABASE \"$PGDATABASE\" TO c03_test" >/dev/null
export PGOPTIONS='-c role=c03_test'
checksum=$(sha256sum "$repo_root/editions/company/migrations/001_company_schema.sql")
checksum=${checksum%% *}
psql -X -q -v ON_ERROR_STOP=1 --single-transaction \
  -f "$repo_root/editions/company/migrations/001_company_schema.sql" \
  -c "INSERT INTO company.schema_migrations(version, checksum) VALUES (1, '$checksum')" >/dev/null

bash "$repo_root/editions/company/install.sh" --stage c03 > "$temp_root/installed" || fail 'C03 install'
[[ $(psql -X -q -A -t -v ON_ERROR_STOP=1 -c 'SELECT max(version) FROM company.schema_migrations WHERE version < 13') == 2 ]] || fail 'migration 2 missing'
[[ $(find "$OAOS_COMPANY_ROLLBACK_DIR" -name company.dump | wc -l) == 1 ]] || fail 'pre-migration backup'
bash "$repo_root/bootstrap/verify/company-verify.sh" --phase c03 --read-back > "$temp_root/verified" || fail 'C03 real DB read-back'
grep -Fq 'Summary: PASS=6 FAIL=0 MANUAL=0 SKIP=0' "$temp_root/verified" || fail 'read-back summary'
[[ $(psql -X -q -A -t -v ON_ERROR_STOP=1 -c "SELECT count(*) FROM company.organizations WHERE slug LIKE 'c03-%'") == 0 ]] || fail 'fixture rollback'
[[ $(python3 - "$HOME/.oaos-install/company-state.json" <<'PY'
import json, sys
print(json.load(open(sys.argv[1], encoding='utf-8'))['stages']['c03']['status'])
PY
) == verified ]] || fail 'verified checkpoint'
bash "$repo_root/editions/company/install.sh" --stage c03 > "$temp_root/rerun" || fail 'C03 idempotent rerun'
[[ $(find "$OAOS_COMPANY_ROLLBACK_DIR" -name company.dump | wc -l) == 1 ]] || fail 'rerun created unnecessary backup'
printf 'PASS: C03 gates, migration 2, backup, SQL responses, rollback, idempotence\n'

# Owner/runtime separation: the schema moved to the NOLOGIN owner, amendment 013
# is recorded, and the runtime role cannot mutate audit rows or alter tables.
[[ $(env -u PGOPTIONS psql -X -q -A -t -v ON_ERROR_STOP=1 -c "SELECT nspowner::regrole FROM pg_namespace WHERE nspname = 'company'") == oaos_company_owner ]] || fail 'schema owner'
[[ $(env -u PGOPTIONS psql -X -q -A -t -v ON_ERROR_STOP=1 -c "SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 'company' AND c.relowner::regrole::text <> 'oaos_company_owner'") == 0 ]] || fail 'table owner'
[[ $(psql -X -q -A -t -v ON_ERROR_STOP=1 -c 'SELECT count(*) FROM company.schema_migrations WHERE version = 13') == 1 ]] || fail 'amendment 13 missing'
for statement in 'TRUNCATE company.audit_events' 'DELETE FROM company.audit_events' \
    'ALTER TABLE company.audit_events DISABLE ROW LEVEL SECURITY' \
    'CREATE TABLE company.c03_planted(id int)' \
    "INSERT INTO company.schema_migrations(version, checksum) VALUES (99, repeat('0', 64))"; do
  if psql -X -q -v ON_ERROR_STOP=1 -c "$statement" >/dev/null 2>&1; then fail "runtime role executed: $statement"; fi
done
printf 'PASS: runtime role owns nothing and cannot truncate, delete or alter audit rows\n'

# A function drift must fail the same real query path even if the file checksum remains valid.
env -u PGOPTIONS psql -X -q -v ON_ERROR_STOP=1 -c \
  "CREATE OR REPLACE FUNCTION company.c03_admin_ready() RETURNS boolean LANGUAGE sql STABLE SECURITY INVOKER AS 'SELECT true'" >/dev/null
code=0
bash "$repo_root/bootstrap/verify/company-verify.sh" --phase c03 --read-back > "$temp_root/drift" 2>&1 || code=$?
[[ $code == 1 ]] || fail 'read-back accepted broken authorization function'
printf 'PASS: real query read-back rejects changed authorization behavior\n'

# Writing migrate runs serialize on a session advisory lock; --check takes none.
psql -X -q -v ON_ERROR_STOP=1 -c "SELECT pg_advisory_lock(hashtext('oaos-company-migrate'))" \
  -c 'SELECT pg_sleep(6)' >/dev/null 2>&1 &
holder=$!
sleep 1
code=0
OAOS_COMPANY_MIGRATE_LOCK_TIMEOUT=1 bash "$repo_root/editions/company/lib/migrate.sh" --through 1 \
  > "$temp_root/locked" 2>&1 || code=$?
[[ $code == 1 ]] && grep -F 'holds the migration lock' "$temp_root/locked" >/dev/null || fail 'concurrent migrate run was not refused'
bash "$repo_root/editions/company/lib/migrate.sh" --check --through 1 >/dev/null 2>&1 || fail 'check blocked by the migration lock'
wait "$holder" || true
bash "$repo_root/editions/company/lib/migrate.sh" --through 1 >/dev/null 2>&1 || fail 'migrate after the lock was released'
printf 'PASS: concurrent migration runs serialize on the advisory lock\n'
