#!/usr/bin/env bash
# SPDX-License-Identifier: BUSL-1.1
# Company edition: see LICENSE-COMPANY at the repository root.
# ADR 0001 R1/R2 governance smoke (docs/spec/company-service.md §11):
#   migrations 025/026 through the owner path, the C18 read-back SQL as the runtime role,
#   `oaos-company governance issue|revoke|list`, the governance API on the 0600 unix socket
#   (deny, pending, allow, expiry, single use, different-administrator rule in the console,
#   revoked token, socket permissions, fail-closed), D-DB1/D-DB2, and the oaos-governance
#   Hermes plugin against the real API with a mock Hermes context (fail-closed without the
#   socket) plus its pinned-hash install.
# Run with: SMOKE_OAOS_COMPANY_BIN=target/release/oaos-company \
#   pg_virtualenv bash -e -o pipefail bootstrap/tests/company-governance-smoke.sh
set -Eeuo pipefail
repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
[[ -n ${PGPORT:-} ]] || { printf 'Temporary PostgreSQL (pg_virtualenv) is required.\n' >&2; exit 3; }
bin=${SMOKE_OAOS_COMPANY_BIN:-$repo_root/target/release/oaos-company}
[[ -x $bin ]] || { printf 'BLOCKED: build oaos-company or set SMOKE_OAOS_COMPANY_BIN.\n' >&2; exit 3; }
temp_root=$(mktemp -d)
app_pid=''
stop_app() {
  if [[ -n $app_pid ]]; then
    kill "$app_pid" 2>/dev/null || true
    wait "$app_pid" 2>/dev/null || true
    app_pid=''
  fi
}
cleanup() { stop_app; rm -rf -- "$temp_root"; }
trap cleanup EXIT
fail() { printf 'FAIL: %s\n' "$1" >&2; exit 1; }

mkdir -p "$temp_root/home/.config/oaos-company" "$temp_root/bin" "$temp_root/tokens"
chmod 700 "$temp_root/home/.config/oaos-company" "$temp_root/tokens"
cat > "$temp_root/bin/sudo" <<'MOCK'
#!/usr/bin/env bash
[[ ${1:-} == -n ]] || exit 1
shift
"$@"
MOCK
cat > "$temp_root/bin/runuser" <<'MOCK'
#!/usr/bin/env bash
[[ ${1:-} == -u && ${2:-} == postgres && ${3:-} == -- ]] || exit 1
shift 3
"$@"
MOCK
chmod 700 "$temp_root/bin/"*
export PATH="$temp_root/bin:$PATH" OAOS_NO_LOG_FILE=1 OAOS_BIN_OFFLINE=1 PYTHONDONTWRITEBYTECODE=1
export PGHOST=localhost PGHOSTADDR=127.0.0.1 OAOS_COMPANY_PG_SOCKET_DIR=/tmp
super_psql() { env -u PGOPTIONS psql -X -q -A -t -v ON_ERROR_STOP=1 "$@"; }
psql_rt() { psql -X -q -A -t -v ON_ERROR_STOP=1 "$@"; }
# as_member MEMBER SQL: SQL as the runtime role under that member's session context.
as_member() {
  psql_rt -c "SELECT set_config('company.org_id', '$org', false), set_config('company.member_id', '$1', false)" \
    -c "$2" | tail -n 1
}

# --- 1. Migrations 025/026 on the owner path, runtime role without RLS bypass -------------
super_psql -c 'CREATE ROLE gov_runtime NOSUPERUSER NOBYPASSRLS' >/dev/null
super_psql -c "GRANT CREATE ON DATABASE \"$PGDATABASE\" TO gov_runtime" >/dev/null
export PGOPTIONS='-c role=gov_runtime'
OAOS_COMPANY_DB_OWNER=oaos_company_owner bash "$repo_root/editions/company/lib/migrate.sh" --through 12 \
  > "$temp_root/migrate.log" 2>&1 || { cat "$temp_root/migrate.log" >&2; fail 'migrations through 12 with amendments'; }
[[ $(psql_rt -c 'SELECT count(*) FROM company.schema_migrations WHERE version IN (25, 26)') == 2 ]] || fail 'migrations 025/026 recorded'
[[ $(super_psql -c "SELECT count(*) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE n.nspname = 'company' AND p.prosecdef AND p.proname LIKE 'governance\\_%' AND p.proowner = 'oaos_company_definer'::regrole") == 4 ]] ||
  fail 'governance definer functions belong to oaos_company_definer'
OAOS_COMPANY_DB_OWNER=oaos_company_owner bash "$repo_root/editions/company/lib/migrate.sh" --check --through 12 >/dev/null 2>&1 ||
  fail 'migrate --check after 025/026'
printf 'PASS: migrations 025/026 applied through the owner path; governance definers handed over\n'

# --- 2. C18 read-back SQL as the runtime role, and it fails when the boundary regresses ---
psql_rt -f "$repo_root/editions/company/readback/c18-readback.sql" > "$temp_root/readback.log" 2>&1 ||
  { cat "$temp_root/readback.log" >&2; fail 'C18 read-back SQL'; }
super_psql -c 'GRANT INSERT ON company.governance_tokens TO oaos_company_runtime' >/dev/null
if psql_rt -f "$repo_root/editions/company/readback/c18-readback.sql" >/dev/null 2>&1; then
  fail 'read-back must fail when the runtime can write governance tokens'
fi
super_psql -c 'REVOKE INSERT ON company.governance_tokens FROM oaos_company_runtime' >/dev/null
[[ $(psql_rt -c "SELECT count(*) FROM company.organizations WHERE slug LIKE 'c18-%'") == 0 ]] || fail 'read-back fixtures rolled back'
printf 'PASS: C18 read-back (tokens, actor binding, tool bundle, JIT pending/approve/consume/expiry, audit) and its regression\n'

# --- 3. D-DB1/D-DB2: a re-issued code supersedes earlier codes and keeps the request ID ----
rid1=$(python3 -c 'import uuid; print(uuid.uuid4())')
rid2=$(python3 -c 'import uuid; print(uuid.uuid4())')
psql_rt -c "SELECT set_config('company.request_id', '$rid1', false); SELECT decision FROM company.console_start_setup('company', 'project-admin-a', repeat('1', 64), interval '10 minutes')" >/dev/null
psql_rt -c "SELECT set_config('company.request_id', '$rid2', false); SELECT decision FROM company.console_start_setup('company', 'project-admin-a', repeat('2', 64), interval '10 minutes')" >/dev/null
[[ $(super_psql -c "SELECT string_agg(code_hash::text || ':' || (consumed_at IS NOT NULL) || ':' || (superseded_at IS NOT NULL) || ':' || request_id, ',' ORDER BY issued_at, code_hash) FROM company.console_setup_codes") == "$(printf '1%.0s' $(seq 64)):true:true:$rid1,$(printf '2%.0s' $(seq 64)):false:false:$rid2" ]] ||
  fail 'D-DB1/D-DB2: re-issued setup code must supersede the first and carry the HTTP request ID'
[[ $(psql_rt -c "SELECT decision FROM company.console_confirm_admin('$(super_psql -c "SELECT id FROM company.organizations WHERE slug = 'company'")', 'project-admin-a', repeat('1', 64))") == invalid ]] ||
  fail 'D-DB1: superseded setup code created the administrator'
org=$(super_psql -c "SELECT id FROM company.organizations WHERE slug = 'company'")
[[ $(psql_rt -c "SELECT decision FROM company.console_confirm_admin('$org', 'project-admin-a', repeat('2', 64))") == admin_created ]] ||
  fail 'latest setup code creates the administrator'
admin_a=$(super_psql -c "SELECT id FROM company.members WHERE project_user_id = 'project-admin-a'")
# Second administrator and two members; G10 complete; default bundle with tool rules; one route.
psql_rt -c "SELECT set_config('company.org_id', '$org', false), set_config('company.member_id', '$admin_a', false);
  SELECT decision FROM company.console_add_member('$org', '$admin_a', 'project-admin-b');
  SELECT decision FROM company.console_add_member('$org', '$admin_a', 'project-member-1');
  SELECT decision FROM company.console_add_member('$org', '$admin_a', 'project-member-2');
  SELECT decision FROM company.console_complete_setup('$org', '$admin_a');" > "$temp_root/setup.log" ||
  fail 'G10 fixture'
super_psql -c "SET session_replication_role = replica; UPDATE company.members SET role = 'admin' WHERE project_user_id = 'project-admin-b'" >/dev/null
admin_b=$(super_psql -c "SELECT id FROM company.members WHERE project_user_id = 'project-admin-b'")
member_1=$(super_psql -c "SELECT id FROM company.members WHERE project_user_id = 'project-member-1'")
[[ $(as_member "$admin_a" 'SELECT decision FROM company.install_default_policies()') == installed ]] || fail 'default bundle with tool rules'
model=$(as_member "$admin_a" "SELECT model_id FROM company.configure_llm_model('local', 'company-standard', 'standard', 'flat', 0, false)")
[[ $(as_member "$admin_a" "SELECT decision FROM company.set_llm_route('default', '$model', NULL)") == configured ]] || fail 'default route'
for code_round in 1 2; do
  psql_rt -c "SELECT set_config('company.request_id', '$( [[ $code_round == 1 ]] && printf '%s' "$rid1" || printf '%s' "$rid2")', false); SELECT decision FROM company.console_begin_login('project-member-1', repeat('$code_round', 64), interval '10 minutes')" >/dev/null
done
[[ $(super_psql -c "SELECT string_agg((consumed_at IS NOT NULL) || ':' || (superseded_at IS NOT NULL) || ':' || request_id, ',' ORDER BY issued_at, code_hash) FROM company.console_login_codes") == "true:true:$rid1,false:false:$rid2" ]] ||
  fail 'D-DB1/D-DB2: re-issued login code must supersede the first and carry the request ID'
[[ $(psql_rt -c "SELECT decision FROM company.console_consume_login_code('project-member-1', repeat('1', 64), repeat('a', 64), repeat('b', 64), interval '8 hours')") == invalid ]] ||
  fail 'D-DB1: superseded login code was accepted'
printf 'PASS: D-DB1 re-issued setup/login codes supersede earlier codes; D-DB2 code rows carry the request ID\n'

# --- 4. Service on the unix socket -----------------------------------------------------------
export HOME="$temp_root/home"
secret=$(python3 -c 'import base64,os; print(base64.b64encode(os.urandom(32)).decode("ascii"))')
env_file="$HOME/.config/oaos-company/.env"
printf 'PGDATABASE=%s\nOAOS_COMPANY_ORG_SLUG=company\n' "$PGDATABASE" > "$env_file"
chmod 600 "$env_file"
socket="$HOME/.config/oaos-company/governance.sock"
start_app() {
  env OAOS_COMPANY_CONSOLE_SECRET="$secret" OAOS_COMPANY_HTTPS_ORIGIN=https://e.example.test \
    OAOS_COMPANY_COOKIE_SECURE=0 OAOS_COMPANY_CONSOLE_TEST=1 "$@" "$bin" serve > "$temp_root/app.log" 2>&1 &
  app_pid=$!
  for _ in $(seq 1 100); do
    [[ -S $socket && $(curl --silent --max-time 1 http://127.0.0.1:8765/company/health 2>/dev/null || true) == ok ]] && return 0
    sleep 0.05
  done
  cat "$temp_root/app.log" >&2
  fail 'service start'
}
start_app
[[ $(stat -c %a "$socket") == 600 && $(stat -c %U "$socket") == "$(id -un)" ]] || fail 'socket must be 0600 and owned by the service account'
[[ $(curl --silent --output /dev/null --write-out '%{http_code}' http://127.0.0.1:8765/company/api/v1/health) == 404 ]] || fail 'governance API must not answer on TCP'
[[ $(curl --silent --output /dev/null --write-out '%{http_code}' --data 'action=x' http://127.0.0.1:8765/company/api/v1/authorize) == 404 ]] || fail 'TCP authorize must be 404'

# Tokens: issue writes 0600 files and never prints the token; the database holds the hash.
"$bin" governance issue "$env_file" --profile p-member-1 --member project-member-1 --out "$temp_root/tokens/m1.token" > "$temp_root/issue.out" || fail 'issue personal token'
"$bin" governance issue "$env_file" --profile p-shared --out "$temp_root/tokens/shared.token" >> "$temp_root/issue.out" || fail 'issue shared token'
"$bin" governance issue "$env_file" --profile p-admin-b --member project-admin-b --out "$temp_root/tokens/b.token" >> "$temp_root/issue.out" || fail 'issue admin token'
code=0; "$bin" governance issue "$env_file" --profile p-ghost --member project-ghost --out "$temp_root/tokens/ghost.token" >/dev/null 2>&1 || code=$?
[[ $code == 3 && ! -e $temp_root/tokens/ghost.token ]] || fail 'unregistered member token must be blocked (3) without a file'
code=0; "$bin" governance issue "$env_file" --profile BAD --out "$temp_root/tokens/bad.token" >/dev/null 2>&1 || code=$?
[[ $code == 1 ]] || fail 'invalid profile is a usage error'
for token_file in "$temp_root"/tokens/*.token; do
  [[ $(stat -c %a "$token_file") == 600 ]] || fail 'token file mode'
  token=$(cat "$token_file")
  [[ $token =~ ^[A-Za-z0-9_-]{43}$ ]] || fail 'token format'
  ! grep -Fq -- "$token" "$temp_root/issue.out" || fail 'token printed by issue'
  [[ $(super_psql -c "SELECT count(*) FROM company.governance_tokens WHERE token_hash = encode(sha256(convert_to('$token', 'UTF8')), 'hex') AND state = 'active'") == 1 ]] || fail 'token hash stored'
  [[ $(super_psql -c "SELECT count(*) FROM company.governance_tokens WHERE token_hash = '$token'") == 0 ]] || fail 'token stored in clear'
done
"$bin" governance list "$env_file" > "$temp_root/list.out" || fail 'list tokens'
grep -Eq '^p-member-1	project-member-1	active	' "$temp_root/list.out" || fail 'list shows the bound profile'
grep -Eq '^p-shared	-	active	' "$temp_root/list.out" || fail 'list shows the shared profile'
printf 'PASS: governance CLI issues 0600 token files, stores SHA-256 only, refuses unregistered members\n'

# Minimal API client over the socket (status + JSON on stdout).
cat > "$temp_root/api.py" <<'PY'
import http.client, json, socket, sys, uuid
from urllib.parse import urlencode

class Conn(http.client.HTTPConnection):
    def __init__(self, path):
        super().__init__('localhost', timeout=10)
        self.path_ = path
    def connect(self):
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.connect(self.path_)
        self.sock = s

def call(sock, method, route, token, fields, raw=None, ctype='application/json'):
    conn = Conn(sock)
    headers = {}
    if token is not None:
        headers['Authorization'] = 'Bearer ' + token
    path = '/company/api/v1/' + route
    if method == 'GET':
        conn.request('GET', path + ('?' + urlencode(fields) if fields else ''), headers=headers)
    else:
        body = raw if raw is not None else json.dumps(fields).encode()
        headers['Content-Type'] = ctype
        conn.request(method, path, body=body, headers=headers)
    resp = conn.getresponse()
    return resp.status, json.loads(resp.read() or b'{}')

if __name__ == '__main__':
    sock, method, route, token_file, actor, profile = sys.argv[1:7]
    extra = json.loads(sys.argv[7]) if len(sys.argv) > 7 else {}
    token = open(token_file).read().strip() if token_file != '-' else None
    fields = {'actor_id': actor, 'profile': profile, 'session_key': 'agent:main:mattermost:dm:x',
              'request_id': extra.pop('request_id', str(uuid.uuid4()))}
    fields.update(extra)
    status, body = call(sock, method, route, token, fields)
    print(status, json.dumps(body, sort_keys=True))
PY
api() { python3 "$temp_root/api.py" "$socket" "$@"; }
field() { python3 -c 'import json,sys; d=json.loads(sys.argv[1].split(" ",1)[1]); v=d; [v:=v.get(k) for k in sys.argv[2].split(".")]; print("" if v is None else v)' "$1" "$2"; }
status_of() { printf '%s' "${1%% *}"; }
digest_w=$(python3 -c 'import hashlib; print(hashlib.sha256(b"write").hexdigest())')
digest_o=$(python3 -c 'import hashlib; print(hashlib.sha256(b"other").hexdigest())')
m1="$temp_root/tokens/m1.token"

out=$(api GET health - nobody default)
[[ $(status_of "$out") == 200 ]] || fail 'socket health'
out=$(api POST authorize - project-member-1 p-member-1 "{\"action\":\"tool.file.read_file\",\"digest\":\"$digest_w\"}")
[[ $(status_of "$out") == 401 && $(field "$out" decision) == deny ]] || fail 'missing token is 401 deny'
printf 'x%.0s' $(seq 43) > "$temp_root/tokens/forged"
out=$(api POST authorize "$temp_root/tokens/forged" project-member-1 p-member-1 "{\"action\":\"tool.file.read_file\",\"digest\":\"$digest_w\"}")
[[ $(status_of "$out") == 401 ]] || fail 'unknown token is 401'
out=$(api POST authorize "$m1" project-member-1 p-shared "{\"action\":\"tool.file.read_file\",\"digest\":\"$digest_w\"}")
[[ $(status_of "$out") == 401 ]] || fail 'token for another profile is 401'
out=$(api POST authorize "$m1" project-member-2 p-member-1 "{\"action\":\"tool.file.read_file\",\"digest\":\"$digest_w\"}")
[[ $(status_of "$out") == 403 && $(field "$out" reason) == actor_mismatch ]] || fail 'another member on a personal profile is 403'
out=$(api POST authorize "$temp_root/tokens/shared.token" project-ghost p-shared "{\"action\":\"tool.file.read_file\",\"digest\":\"$digest_w\"}")
[[ $(status_of "$out") == 403 && $(field "$out" reason) == unregistered_actor ]] || fail 'unregistered actor is 403'
out=$(api POST authorize "$m1" project-member-1 p-member-1 '{"action":"tool.file.read_file","digest":"nothex"}')
[[ $(status_of "$out") == 400 ]] || fail 'bad digest is 400'
out=$(api POST authorize "$m1" project-member-1 p-member-1 "{\"action\":\"tool.file.read_file\",\"digest\":\"$digest_w\",\"request_id\":\"not-a-uuid\"}")
[[ $(status_of "$out") == 400 ]] || fail 'bad request_id is 400'

# allow / deny / default deny
rid=$(python3 -c 'import uuid; print(uuid.uuid4())')
out=$(api POST authorize "$m1" project-member-1 p-member-1 "{\"action\":\"tool.file.read_file\",\"digest\":\"$digest_w\",\"request_id\":\"$rid\"}")
[[ $(field "$out" decision) == allow && $(field "$out" reason) == policy_allow && $(field "$out" request_id) == "$rid" ]] || fail "read tool allow: $out"
[[ $(super_psql -c "SELECT count(*) FROM company.audit_events WHERE request_id = '$rid' AND action = 'action_allowed' AND actor_id = '$member_1'") == 1 ]] || fail 'allow audited with the request ID and actor'
out=$(api POST authorize "$m1" project-member-1 p-member-1 "{\"action\":\"tool.browser.browser_vault\",\"digest\":\"$digest_w\"}")
[[ $(field "$out" decision) == deny && $(field "$out" reason) == policy_deny ]] || fail 'credential tool deny'
out=$(api POST authorize "$m1" project-member-1 p-member-1 "{\"action\":\"mcp.github.create_issue\",\"digest\":\"$digest_w\"}")
[[ $(field "$out" decision) == deny && $(field "$out" reason) == default_deny ]] || fail 'MCP default deny'
out=$(api POST authorize "$m1" project-member-1 p-member-1 "{\"action\":\"tool.file.read_file\",\"digest\":\"$digest_w\",\"identity\":{\"assistant_id\":\"$rid\",\"secret_id\":\"$rid\",\"provider\":\"google\",\"output_id\":\"$rid\"}}")
[[ $(field "$out" decision) == deny && $(field "$out" reason) == identity_denied ]] || fail 'C06 identity check denies a foreign binding'

# pending -> same request on retry -> GET status
out=$(api POST authorize "$m1" project-member-1 p-member-1 "{\"action\":\"tool.terminal.terminal\",\"digest\":\"$digest_w\"}")
[[ $(field "$out" decision) == pending ]] || fail "approval tool pending: $out"
approval=$(field "$out" approval_id)
[[ $(field "$out" message) == "관리자 승인 대기(요청 #${approval:0:8}, 10분) — 승인 후 다시 요청하세요" ]] || fail 'ADR 3.4 pending message'
out=$(api POST authorize "$m1" project-member-1 p-member-1 "{\"action\":\"tool.terminal.terminal\",\"digest\":\"$digest_w\"}")
[[ $(field "$out" decision) == pending && $(field "$out" approval_id) == "$approval" ]] || fail 'retry returns the same pending request'
out=$(api GET "approvals/$approval" "$m1" project-member-1 p-member-1)
[[ $(field "$out" state) == pending && $(field "$out" action) == tool.terminal.terminal ]] || fail 'GET approval status'
out=$(api GET "approvals/$approval" "$temp_root/tokens/b.token" project-admin-b p-admin-b)
[[ $(status_of "$out") == 404 ]] || fail "another caller cannot read someone else's request through the API"
out=$(api POST approvals "$m1" project-member-1 p-member-1 "{\"action\":\"tool.terminal.terminal\",\"digest\":\"$digest_w\"}")
[[ $(field "$out" reason) == existing && $(field "$out" approval_id) == "$approval" ]] || fail 'POST approvals returns the live request'
out=$(api POST approvals "$m1" project-member-1 p-member-1 "{\"action\":\"tool.file.read_file\",\"digest\":\"$digest_w\"}")
[[ $(field "$out" decision) == deny && $(field "$out" reason) == not_required ]] || fail 'POST approvals refuses an allow action'

# Console: only a different administrator decides (session rows as the console would write them).
session_cookie() {
  local member=$1 token csrf
  token=$(python3 -c 'import secrets; print(secrets.token_urlsafe(32))')
  csrf=$(python3 -c 'import base64,hashlib,hmac,sys; print(hmac.new(base64.b64decode(sys.argv[1]), b"csrf:" + sys.argv[2].encode(), hashlib.sha256).hexdigest())' "$secret" "$token")
  super_psql -c "SELECT set_config('company.org_id', '$org', false), set_config('company.member_id', '$member', false)" \
    -c "INSERT INTO company.console_sessions(org_id, member_id, token_hash, csrf_hash, expires_at) VALUES ('$org', '$member', encode(sha256(convert_to('$token', 'UTF8')), 'hex'), encode(sha256(convert_to('$csrf', 'UTF8')), 'hex'), now() + interval '1 hour')" >/dev/null
  printf '%s %s' "$token" "$csrf"
}
read -r a_token a_csrf <<< "$(session_cookie "$admin_a")"
read -r m_token m_csrf <<< "$(session_cookie "$member_1")"
base=http://127.0.0.1:8765
[[ $(curl --silent --output /dev/null --write-out '%{http_code}' -b "oaos_company_session=$m_token" "$base/company/console/approvals") == 403 ]] || fail 'member cannot open the approval page'
[[ $(curl --silent --output /dev/null --write-out '%{http_code}' "$base/company/console/approvals") == 303 ]] || fail 'anonymous approval page redirects to login'
curl --silent -b "oaos_company_session=$a_token" "$base/company/console/approvals" > "$temp_root/approvals.html"
grep -Fq "#${approval:0:8}" "$temp_root/approvals.html" || fail 'admin sees the pending request'
grep -Fq 'tool.terminal.terminal' "$temp_root/approvals.html" || fail 'admin sees the pending action'
grep -Fq "value=\"$approval\"" "$temp_root/approvals.html" || fail 'decision form for another member'
decide() {
  curl --silent --output "$temp_root/decide.html" --write-out '%{http_code}' -b "oaos_company_session=$1" \
    --data-urlencode "csrf_token=$2" --data-urlencode "approval_id=$3" --data-urlencode "decision=$4" \
    "$base/company/console/approvals/decide"
}
[[ $(decide "$a_token" wrong "$approval" approve) == 403 ]] || fail 'decision with a wrong CSRF token'
[[ $(decide "$m_token" "$m_csrf" "$approval" approve) == 403 ]] || fail 'member decision refused'
[[ $(super_psql -c "SELECT state FROM company.approvals WHERE id = '$approval'") == pending ]] || fail 'refused decisions left the request pending'
# Administrator B's own request: B cannot approve it, A can.
out=$(api POST authorize "$temp_root/tokens/b.token" project-admin-b p-admin-b "{\"action\":\"tool.file.write_file\",\"digest\":\"$digest_w\"}")
b_approval=$(field "$out" approval_id)
[[ $(field "$out" decision) == pending && -n $b_approval ]] || fail 'admin B request pending'
read -r b_token b_csrf <<< "$(session_cookie "$admin_b")"
curl --silent -b "oaos_company_session=$b_token" "$base/company/console/approvals" > "$temp_root/approvals-b.html"
! grep -Fq "value=\"$b_approval\"" "$temp_root/approvals-b.html" || fail 'no decision form for the own request'
[[ $(decide "$b_token" "$b_csrf" "$b_approval" approve) == 200 ]] || fail 'self approval answer'
grep -Fq '본인 요청은 다른 관리자만' "$temp_root/decide.html" || fail 'self approval refused in the console'
[[ $(super_psql -c "SELECT state FROM company.approvals WHERE id = '$b_approval'") == pending ]] || fail 'self approval left the request pending'
[[ $(decide "$a_token" "$a_csrf" "$approval" approve) == 200 ]] || fail 'admin A decision answer'
grep -Fq '승인했습니다' "$temp_root/decide.html" || fail 'admin A approves member 1'
[[ $(super_psql -c "SELECT state || ':' || approver_id FROM company.approvals WHERE id = '$approval'") == "approved:$admin_a" ]] || fail 'approval recorded with the deciding administrator'

# allow once, with the same digest only; then single use
out=$(api POST authorize "$m1" project-member-1 p-member-1 "{\"action\":\"tool.terminal.terminal\",\"digest\":\"$digest_o\"}")
[[ $(field "$out" decision) == pending && $(field "$out" approval_id) != "$approval" ]] || fail 'other arguments never use the approval'
out=$(api POST authorize "$m1" project-member-1 p-member-1 "{\"action\":\"tool.terminal.terminal\",\"digest\":\"$digest_w\",\"target\":\"other-target\"}")
[[ $(field "$out" decision) == pending && $(field "$out" approval_id) != "$approval" ]] || fail 'other target never uses the approval'
out=$(api POST authorize "$m1" project-member-1 p-member-1 "{\"action\":\"tool.terminal.terminal\",\"digest\":\"$digest_w\"}")
[[ $(field "$out" decision) == allow && $(field "$out" reason) == approval_consumed && $(field "$out" approval_id) == "$approval" ]] || fail "approved retry allowed once: $out"
out=$(api POST authorize "$m1" project-member-1 p-member-1 "{\"action\":\"tool.terminal.terminal\",\"digest\":\"$digest_w\"}")
[[ $(field "$out" decision) == pending && $(field "$out" approval_id) != "$approval" ]] || fail 'single use: the next call needs a new approval'
out=$(api POST authorize "$m1" project-member-1 p-member-1 "{\"action\":\"tool.terminal.terminal\",\"digest\":\"$digest_w\",\"approval_id\":\"$approval\"}")
[[ $(field "$out" decision) == deny && $(field "$out" reason) == reused ]] || fail 'explicit reuse denied'
# expiry: an approved request past its deadline is denied and not reused
expiring=$(field "$(api POST authorize "$m1" project-member-1 p-member-1 "{\"action\":\"tool.file.patch\",\"digest\":\"$digest_w\"}")" approval_id)
[[ $(decide "$a_token" "$a_csrf" "$expiring" approve) == 200 ]] || fail 'approve the expiring request'
super_psql -c "SET session_replication_role = replica; UPDATE company.approvals SET expires_at = now() - interval '1 second' WHERE id = '$expiring'" >/dev/null
out=$(api POST authorize "$m1" project-member-1 p-member-1 "{\"action\":\"tool.file.patch\",\"digest\":\"$digest_w\",\"approval_id\":\"$expiring\"}")
[[ $(field "$out" decision) == deny && $(field "$out" reason) == expired ]] || fail "expired approval denied: $out"
out=$(api POST authorize "$m1" project-member-1 p-member-1 "{\"action\":\"tool.file.patch\",\"digest\":\"$digest_w\"}")
[[ $(field "$out" decision) == pending && $(field "$out" approval_id) != "$expiring" ]] || fail 'expired approval not reused'
out=$(api GET "approvals/$expiring" "$m1" project-member-1 p-member-1)
[[ $(field "$out" state) == expired ]] || fail 'GET shows the expired request'
printf 'PASS: API deny/pending/allow, different-administrator console decision, single use, digest/target binding, expiry\n'

# route and audit
out=$(api POST route "$m1" project-member-1 p-member-1 '{"task_class":"chat"}')
[[ $(field "$out" decision) == allow && $(field "$out" model) == company-standard ]] || fail "route to the default model: $out"
out=$(api POST route "$m1" project-member-1 p-member-1 '{"task_class":"Bad Task"}')
[[ $(status_of "$out") == 400 ]] || fail 'invalid task class'
rid=$(python3 -c 'import uuid; print(uuid.uuid4())')
out=$(api POST audit "$m1" project-member-1 p-member-1 "{\"event\":\"tool_call\",\"outcome\":\"ok\",\"action\":\"tool.file.read_file\",\"metadata\":{\"duration_ms\":4},\"request_id\":\"$rid\"}")
[[ $(field "$out" decision) == recorded ]] || fail 'audit recorded'
[[ $(super_psql -c "SELECT count(*) FROM company.audit_events WHERE request_id = '$rid' AND event_type = 'runtime' AND action = 'tool_call' AND metadata->>'profile' = 'p-member-1' AND actor_id = '$member_1'") == 1 ]] || fail 'audit row with request ID, profile and actor'
out=$(api POST audit "$m1" project-member-1 p-member-1 '{"event":"tool_call","outcome":"ok","metadata":{"args":{"refresh_token":"x"}}}')
[[ $(status_of "$out") == 400 && $(field "$out" reason) == sensitive_metadata ]] || fail 'sensitive audit metadata refused'
out=$(api POST audit "$m1" project-member-1 p-member-1 "{\"event\":\"tool_call\",\"outcome\":\"ok\",\"metadata\":{\"summary\":\"$(printf 'y%.0s' $(seq 600))\"}}")
[[ $(status_of "$out") == 400 ]] || fail 'long audit value refused (summaries only)'
printf 'PASS: route via llm_route_decision + llm_router check; audit summaries with request ID; sensitive keys refused\n'

# Revocation is immediate.
"$bin" governance revoke "$env_file" --profile p-member-1 > /dev/null || fail 'revoke'
out=$(api POST authorize "$m1" project-member-1 p-member-1 "{\"action\":\"tool.file.read_file\",\"digest\":\"$digest_w\"}")
[[ $(status_of "$out") == 401 && $(field "$out" decision) == deny ]] || fail 'revoked token is 401 deny'
"$bin" governance issue "$env_file" --profile p-member-1 --member project-member-1 --out "$m1" > /dev/null || fail 're-issue'
printf 'PASS: revoked token denied immediately\n'

# --- 5. Fail closed: database unavailable, socket gone --------------------------------------
stop_app
# SIGTERM leaves the socket file; nothing answers on it (the plugin then fails closed) and the
# next start replaces it.
if python3 -c 'import socket,sys; s=socket.socket(socket.AF_UNIX); s.settimeout(1); s.connect(sys.argv[1])' "$socket" 2>/dev/null; then
  fail 'a stopped service must not accept governance connections'
fi
start_app PGPORT=1
out=$(api POST authorize "$m1" project-member-1 p-member-1 "{\"action\":\"tool.file.read_file\",\"digest\":\"$digest_w\"}")
[[ $(status_of "$out") == 503 && $(field "$out" decision) == deny ]] || fail 'database outage is 503 deny'
stop_app
# A non-socket file at the socket path is refused (one stderr line), the console still runs.
rm -f "$socket"
printf 'x' > "$socket"
start_app_no_socket() {
  env OAOS_COMPANY_CONSOLE_SECRET="$secret" "$bin" serve > "$temp_root/app.log" 2>&1 &
  app_pid=$!
  for _ in $(seq 1 100); do
    [[ $(curl --silent --max-time 1 http://127.0.0.1:8765/company/health 2>/dev/null || true) == ok ]] && return 0
    sleep 0.05
  done
  fail 'console start without socket'
}
start_app_no_socket
grep -Fq 'Company governance socket unavailable' "$temp_root/app.log" || fail 'refused socket path is reported'
[[ -f $socket && ! -S $socket ]] || fail 'foreign file at the socket path untouched'
stop_app
rm -f "$socket"
printf 'PASS: fail closed (503 deny on database outage, nothing answers after stop), foreign file refused\n'

# --- 6. oaos-governance plugin hooks against the real API (mock Hermes context) -------------
start_app
plugin_dir="$repo_root/editions/company/plugins/oaos-governance"
mkdir -p "$temp_root/hermes/gateway" "$temp_root/hermes/tools" "$temp_root/hermes-home"
: > "$temp_root/hermes/gateway/__init__.py"
: > "$temp_root/hermes/tools/__init__.py"
cat > "$temp_root/hermes/gateway/session_context.py" <<'PY'
SESSION = {}
def get_session_env(name, default=""):
    return SESSION.get(name, default)
PY
cat > "$temp_root/hermes/tools/registry.py" <<'PY'
class _Registry:
    TOOLSETS = {"read_file": "file", "write_file": "file", "terminal": "terminal",
                "browser_vault": "browser", "mcp__github__create_issue": "mcp-github"}
    def get_toolset_for_tool(self, name):
        return self.TOOLSETS.get(name)
registry = _Registry()
PY
cp "$m1" "$temp_root/hermes-home/oaos-governance.token"
chmod 600 "$temp_root/hermes-home/oaos-governance.token"
HERMES_HOME="$temp_root/hermes-home" OAOS_GOVERNANCE_PROFILE=p-member-1 OAOS_GOVERNANCE_TIMEOUT=3 \
  SMOKE_SOCKET="$socket" SMOKE_PGOPTIONS="$PGOPTIONS" SMOKE_ADMIN_A="$admin_a" SMOKE_ORG="$org" \
  python3 - "$temp_root/hermes" "$plugin_dir" <<'PY' || fail 'plugin hooks against the real API'
import importlib.util, os, subprocess, sys
sys.path.insert(0, sys.argv[1])
from gateway import session_context
spec = importlib.util.spec_from_file_location("oaos_governance", os.path.join(sys.argv[2], "__init__.py"))
plugin = importlib.util.module_from_spec(spec)
spec.loader.exec_module(plugin)

class Ctx:
    def __init__(self):
        self.hooks, self.middleware = {}, {}
    def register_hook(self, name, callback, **_):
        self.hooks[name] = callback
    def register_middleware(self, kind, callback):
        self.middleware[kind] = callback

ctx = Ctx()
plugin.register(ctx)
assert set(ctx.hooks) == {"pre_tool_call", "post_tool_call", "on_session_start", "on_session_end"}, ctx.hooks
assert set(ctx.middleware) == {"llm_request"}
session_context.SESSION.update({"HERMES_SESSION_ACTOR_ID": "project-member-1",
                                "HERMES_SESSION_KEY": "agent:main:mattermost:dm:m1"})
pre = ctx.hooks["pre_tool_call"]

def psql(*sql):
    env = dict(os.environ, PGOPTIONS="")
    command = ["psql", "-X", "-q", "-A", "-t", "-v", "ON_ERROR_STOP=1"]
    for statement in sql:
        command += ["-c", statement]
    out = subprocess.run(command, env=env, check=True, capture_output=True, text=True).stdout
    return out.strip().splitlines()[-1] if out.strip() else ""

# Actions and digests
assert plugin.action_for("read_file") == "tool.file.read_file"
assert plugin.action_for("mcp__github__create_issue") == "mcp.github.create_issue"
assert plugin.action_for("unknown_tool") == "tool.unregistered.unknown_tool"
assert plugin.digest_for({"b": 1, "a": "x"}) == plugin.digest_for({"a": "x", "b": 1})
assert plugin.digest_for({"api_key": "one"}) != plugin.digest_for({"api_key": "two"})
assert "one" not in repr(plugin.normalise({"api_key": "one"}))
assert "z" * 2000 not in repr(plugin.normalise({"content": "z" * 2000}))

# allow, deny, default deny, pending (block with the ADR message, never "approve")
assert pre(tool_name="read_file", args={"path": "/tmp/a"}, session_id="s1") is None
result = pre(tool_name="browser_vault", args={}, session_id="s1")
assert result["action"] == "block" and "policy_deny" in result["message"], result
result = pre(tool_name="mcp__github__create_issue", args={"title": "t"}, session_id="s1")
assert result["action"] == "block" and "default_deny" in result["message"], result
args = {"command": "ls -la", "token": "never-sent"}
result = pre(tool_name="terminal", args=args, session_id="s1")
assert result["action"] == "block" and result["message"].startswith("관리자 승인 대기(요청 #"), result
assert result["message"].endswith("— 승인 후 다시 요청하세요"), result
short = result["message"].split("#", 1)[1][:8]
approval = psql("SELECT id FROM company.approvals WHERE id::text LIKE '%s%%' AND state = 'pending'" % short)
assert approval, "pending request in the database"
assert psql("SELECT count(*) FROM company.audit_events WHERE metadata::text LIKE '%%never-sent%%'") == "0"
# another administrator decides (C07 decide_approval, as the console does), retry runs once
assert psql("SELECT set_config('company.org_id', '%s', false), set_config('company.member_id', '%s', false)"
            % (os.environ["SMOKE_ORG"], os.environ["SMOKE_ADMIN_A"]),
            "SELECT decision FROM company.decide_approval('%s', true)" % approval) == "approved"
assert pre(tool_name="terminal", args=dict(args), session_id="s1") is None
result = pre(tool_name="terminal", args=dict(args), session_id="s1")
assert result["action"] == "block" and "승인 대기" in result["message"], "single use"
# another actor on this personal profile is blocked
session_context.SESSION["HERMES_SESSION_ACTOR_ID"] = "project-member-2"
result = pre(tool_name="read_file", args={"path": "/tmp/a"}, session_id="s1")
assert result["action"] == "block", result
session_context.SESSION["HERMES_SESSION_ACTOR_ID"] = "project-member-1"
assert pre(tool_name="read_file", args={"path": "/tmp/a"}, session_id="s1") is None

# audit hooks and routing middleware
before = int(psql("SELECT count(*) FROM company.audit_events WHERE event_type = 'runtime'"))
ctx.hooks["on_session_start"](session_id="s1", model="m", platform="mattermost")
ctx.hooks["post_tool_call"](tool_name="read_file", args={}, result="secret result text", session_id="s1",
                            duration_ms=12, status="ok")
ctx.hooks["on_session_end"](session_id="s1", completed=True, failed=False, interrupted=False,
                            turn_exit_reason="stop")
after = int(psql("SELECT count(*) FROM company.audit_events WHERE event_type = 'runtime'"))
assert after - before == 3, (before, after)
assert psql("SELECT count(*) FROM company.audit_events WHERE metadata::text LIKE '%secret result text%'") == "0"
out = ctx.middleware["llm_request"](request={"model": "anything", "messages": []}, session_id="s1")
assert out["request"]["model"] == "company-standard" and out["request"]["messages"] == [], out

# fail closed: socket gone; only a recent plain policy allow is cached (<= 60 s)
os.environ["OAOS_GOVERNANCE_SOCKET"] = os.environ["SMOKE_SOCKET"] + ".missing"
result = pre(tool_name="terminal", args={"command": "id"}, session_id="s1")
assert result["action"] == "block" and "거버넌스 확인 실패" in result["message"], result
result = pre(tool_name="write_file", args={"path": "x"}, session_id="s1")
assert result["action"] == "block", result
assert pre(tool_name="read_file", args={"path": "/tmp/a"}, session_id="s1") is None, "cached read allow"
plugin.CACHE_TTL_SECONDS = 0
assert pre(tool_name="read_file", args={"path": "/tmp/a"}, session_id="s1")["action"] == "block"
plugin.CACHE_TTL_SECONDS = 60
out = ctx.middleware["llm_request"](request={"model": "anything"}, session_id="s1")
assert out["request"]["model"] == plugin.DENIED_MODEL, out
# no token, no actor: blocked
os.environ["OAOS_GOVERNANCE_SOCKET"] = os.environ["SMOKE_SOCKET"]
os.environ["OAOS_GOVERNANCE_TOKEN_FILE"] = "/nonexistent/token"
assert pre(tool_name="terminal", args={}, session_id="s1")["action"] == "block"
del os.environ["OAOS_GOVERNANCE_TOKEN_FILE"]
session_context.SESSION.pop("HERMES_SESSION_ACTOR_ID")
assert pre(tool_name="terminal", args={}, session_id="s1")["action"] == "block"
# post hooks never raise without the API
ctx.hooks["post_tool_call"](tool_name="read_file", session_id="s1")
print("plugin ok")
PY
stop_app
# The real socket disappears with the service: the plugin blocks everything not cached.
HERMES_HOME="$temp_root/hermes-home" OAOS_GOVERNANCE_PROFILE=p-member-1 OAOS_GOVERNANCE_TIMEOUT=1 \
  python3 - "$temp_root/hermes" "$plugin_dir" <<'PY' || fail 'plugin fails closed without the service'
import importlib.util, os, sys
sys.path.insert(0, sys.argv[1])
from gateway import session_context
session_context.SESSION["HERMES_SESSION_ACTOR_ID"] = "project-member-1"
spec = importlib.util.spec_from_file_location("oaos_governance", os.path.join(sys.argv[2], "__init__.py"))
plugin = importlib.util.module_from_spec(spec)
spec.loader.exec_module(plugin)
for tool in ("read_file", "terminal", "write_file"):
    result = plugin.pre_tool_call(tool_name=tool, args={}, session_id="s2")
    assert result and result["action"] == "block", (tool, result)
PY
printf 'PASS: plugin hooks (allow, deny, pending block message, approve-once, audit, routing) and fail-closed without the socket\n'

# --- 7. Pinned-hash plugin install ---------------------------------------------------------
(cd "$plugin_dir" && python3 - <<'PY') || fail 'SHA256SUMS pins the plugin files'
import hashlib
pins = dict(reversed(line.split()) for line in open("SHA256SUMS") if line.strip())
assert set(pins) == {"plugin.yaml", "__init__.py"}, pins
for name, pin in pins.items():
    assert hashlib.sha256(open(name, "rb").read()).hexdigest() == pin, name
PY
hermes_home="$temp_root/profile-home"
mkdir -p "$hermes_home"
bash "$plugin_dir/install.sh" "$hermes_home" > /dev/null || fail 'plugin install'
installed="$hermes_home/plugins/oaos-governance"
[[ $(stat -c %a "$installed") == 700 && $(stat -c %a "$installed/__init__.py") == 600 ]] || fail 'installed plugin modes'
bash "$plugin_dir/install.sh" --check "$hermes_home" > /dev/null || fail 'pinned read-back of the installed copy'
mkdir "$installed/__pycache__"
bash "$plugin_dir/install.sh" --check "$hermes_home" > /dev/null || fail 'bytecode cache directory is not a shipped file'
printf '\n# changed\n' >> "$installed/__init__.py"
code=0; bash "$plugin_dir/install.sh" --check "$hermes_home" > /dev/null 2>&1 || code=$?
[[ $code == 1 ]] || fail 'modified installed plugin must fail the pinned read-back'
bash "$plugin_dir/install.sh" "$hermes_home" > /dev/null || fail 'reinstall restores the pinned copy'
printf 'x\n' > "$installed/extra.py"
code=0; bash "$plugin_dir/install.sh" --check "$hermes_home" > /dev/null 2>&1 || code=$?
[[ $code == 1 ]] || fail 'an extra file in the plugin directory fails the read-back'
rm -f "$installed/extra.py"
cp -r "$plugin_dir" "$temp_root/tampered"
printf '\n' >> "$temp_root/tampered/__init__.py"
code=0; bash "$temp_root/tampered/install.sh" "$temp_root/hermes-home" > /dev/null 2>&1 || code=$?
[[ $code == 1 && ! -e $temp_root/hermes-home/plugins/oaos-governance ]] || fail 'tampered source refused before copying'
printf 'PASS: pinned-hash plugin install, read-back and tamper refusal\n'

# --- 8. C18 stage and read-back (docs/spec/company-stages.md) --------------------------------
# install.sh --stage c18 and company-verify.sh --phase c18 on this database and service, with
# the E host commands mocked as in the other phase smokes. Each implementation runs the same
# rounds: gates, apply, read-back MANUAL without a token and without a used token, PASS after
# one real API call, then FAIL and a failed apply when the socket is gone.
cat > "$temp_root/bin/systemctl" <<'MOCK'
#!/usr/bin/env bash
if [[ ${1:-} == --user ]]; then
  case ${2:-} in
    show-environment|daemon-reload|enable|list-unit-files) exit 0 ;;
    restart) printf 'restart %s\n' "${3:-}" >> "$C18_CALLS"; exit 0 ;;
    is-enabled) printf 'enabled\n'; exit 0 ;;
    is-active) printf 'active\n'; exit 0 ;;
  esac
  exit 1
fi
case ${1:-} in
  is-enabled) printf 'enabled\n' ;;
  is-active) printf 'active\n' ;;
  *) exit 1 ;;
esac
MOCK
for tool in loginctl nginx openssl; do printf '#!/usr/bin/env bash\nexit 0\n' > "$temp_root/bin/$tool"; done
cat > "$temp_root/bin/ss" <<'MOCK'
#!/usr/bin/env bash
printf 'State Recv-Q Send-Q Local Address:Port Peer Address:Port\nLISTEN 0 5 127.0.0.1:8765 0.0.0.0:*\n'
MOCK
cat > "$temp_root/bin/getent" <<'MOCK'
#!/usr/bin/env bash
if [[ ${1:-} == passwd ]]; then printf '%s:x:1000:1000::%s:/bin/bash\n' "$2" "$HOME"; else /usr/bin/getent "$@"; fi
MOCK
chmod 700 "$temp_root/bin/"*
export C18_CALLS="$temp_root/c18-calls"
mkdir -p "$temp_root/c18/backup" "$temp_root/c18/key-backup" "$temp_root/c18/rollback" \
  "$HOME/.oaos-install" "$HOME/.config/systemd/user" "$HOME/.local/lib/oaos-company"
chmod 700 "$temp_root/c18/backup" "$temp_root/c18/key-backup" "$temp_root/c18/rollback"
printf 'server { listen 443 ssl; }\n' > "$temp_root/c18/vhost.conf"
export OAOS_COMPANY_USER OAOS_COMPANY_E_ID=E-c18-test OAOS_COMPANY_HTTPS_ORIGIN=https://e.example.test
OAOS_COMPANY_USER=$(id -un)
export OAOS_COMPANY_BACKUP_DIR="$temp_root/c18/backup" OAOS_COMPANY_KEY_BACKUP_DIR="$temp_root/c18/key-backup"
export OAOS_COMPANY_ROLLBACK_DIR="$temp_root/c18/rollback" OAOS_COMPANY_NGINX_VHOST="$temp_root/c18/vhost.conf"
printf 'OAOS_COMPANY_USER=%s\nOAOS_COMPANY_E_ID=%s\nPGDATABASE=%s\nPGHOST=%s\nPGUSER=%s\nOAOS_COMPANY_HTTPS_ORIGIN=%s\nOAOS_COMPANY_NGINX_VHOST=%s\nOAOS_COMPANY_BACKUP_DIR=%s\nOAOS_COMPANY_KEY_BACKUP_DIR=%s\nOAOS_COMPANY_ROLLBACK_DIR=%s\n' \
  "$OAOS_COMPANY_USER" "$OAOS_COMPANY_E_ID" "$PGDATABASE" "$PGHOST" "${PGUSER:-}" \
  "$OAOS_COMPANY_HTTPS_ORIGIN" "$OAOS_COMPANY_NGINX_VHOST" "$OAOS_COMPANY_BACKUP_DIR" \
  "$OAOS_COMPANY_KEY_BACKUP_DIR" "$OAOS_COMPANY_ROLLBACK_DIR" > "$HOME/.config/oaos-company/deployment.conf"
chmod 600 "$HOME/.config/oaos-company/deployment.conf"
state_file="$HOME/.oaos-install/company-state.json"
c18_state() {
  python3 - "$state_file" "$@" <<'PY'
import json, sys
path, verified = sys.argv[1], sys.argv[2:]
json.dump({'edition': 'company', 'stages': {s: {'status': 'verified'} for s in verified}},
          open(path, 'w', encoding='utf-8'))
PY
}
c18_status() {
  python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["stages"].get("c18", {}).get("status", "pending"))' "$state_file"
}
unit_file="$HOME/.config/systemd/user/oaos-company.service"
c18_unit() {
  printf '[Service]\nEnvironmentFile=%s\nExecStart=%s serve\n' "$env_file" \
    "$HOME/.local/lib/oaos-company/oaos-company" > "$unit_file"
  install -m 700 "$bin" "$HOME/.local/lib/oaos-company/oaos-company"
}
c18_revoke_all() {
  local profile
  for profile in $(super_psql -c "SELECT DISTINCT profile FROM company.governance_tokens WHERE state = 'active' ORDER BY 1"); do
    "$bin" governance revoke "$env_file" --profile "$profile" >/dev/null || fail "revoke $profile"
  done
}
c18_round() {
  local impl=$1 code out token
  local -a run=(env)
  if [[ $impl == sh ]]; then run+=(OAOS_COMPANY_SHELL=1); else run+=(OAOS_COMPANY_BIN="$bin"); fi
  start_app
  rm -f "$unit_file" "$HOME/.local/lib/oaos-company/oaos-company" "$C18_CALLS"
  c18_state c01 c02 c03
  code=0; "${run[@]}" bash "$repo_root/editions/company/install.sh" --stage c18 > "$temp_root/c18-gate" 2>&1 || code=$?
  [[ $code == 3 ]] && grep -Fq 'C07 and C10 must be verified on E.' "$temp_root/c18-gate" ||
    { cat "$temp_root/c18-gate" >&2; fail "$impl: C18 dependency gate"; }
  [[ $(c18_status) == blocked ]] || fail "$impl: blocked checkpoint"
  c18_state c01 c02 c03 c07 c10
  code=0; "${run[@]}" bash "$repo_root/editions/company/install.sh" --stage c18 > "$temp_root/c18-nobin" 2>&1 || code=$?
  [[ $code == 3 ]] && grep -Fq 'must run a verified oaos-company serve' "$temp_root/c18-nobin" ||
    { cat "$temp_root/c18-nobin" >&2; fail "$impl: console binary gate"; }
  c18_unit
  "${run[@]}" bash "$repo_root/editions/company/install.sh" --stage c18 > "$temp_root/c18-apply" 2>&1 ||
    { cat "$temp_root/c18-apply" >&2; fail "$impl: C18 apply"; }
  grep -Fq 'oaos-company governance issue' "$temp_root/c18-apply" &&
    grep -Fq 'C18 migration checksum confirmed' "$temp_root/c18-apply" || fail "$impl: C18 guidance"
  [[ $(c18_status) == applied && ! -e $C18_CALLS ]] || fail "$impl: applied without a restart"
  # MANUAL until a profile token exists and has answered a real request.
  c18_revoke_all
  code=0; "${run[@]}" bash "$repo_root/bootstrap/verify/company-verify.sh" --phase c18 --read-back > "$temp_root/c18-v1" 2>&1 || code=$?
  [[ $code == 2 ]] && grep -Eq '^Profile token issued +MANUAL$' "$temp_root/c18-v1" &&
    grep -Fq 'Summary: PASS=6 FAIL=0 MANUAL=1 SKIP=0' "$temp_root/c18-v1" ||
    { cat "$temp_root/c18-v1" >&2; fail "$impl: MANUAL without a profile token"; }
  "$bin" governance issue "$env_file" --profile p-c18 --member project-member-1 \
    --out "$temp_root/tokens/c18-$impl.token" >/dev/null || fail 'issue C18 token'
  code=0; "${run[@]}" bash "$repo_root/bootstrap/verify/company-verify.sh" --phase c18 --read-back > "$temp_root/c18-v2" 2>&1 || code=$?
  [[ $code == 2 ]] && grep -Eq '^Real assistant approval run +MANUAL$' "$temp_root/c18-v2" ||
    { cat "$temp_root/c18-v2" >&2; fail "$impl: MANUAL before the token is used"; }
  [[ $(c18_status) == applied ]] || fail "$impl: MANUAL must not verify"
  out=$(api POST authorize "$temp_root/tokens/c18-$impl.token" project-member-1 p-c18 \
    "{\"action\":\"tool.file.read_file\",\"digest\":\"$(printf 'c%.0s' $(seq 64))\"}")
  [[ $(field "$out" decision) == allow ]] || fail "$impl: C18 token answers: $out"
  "${run[@]}" bash "$repo_root/bootstrap/verify/company-verify.sh" --phase c18 --read-back > "$temp_root/c18-v3" 2>&1 ||
    { cat "$temp_root/c18-v3" >&2; fail "$impl: C18 read-back"; }
  grep -Fq 'Summary: PASS=8 FAIL=0 MANUAL=0 SKIP=0' "$temp_root/c18-v3" && [[ $(c18_status) == verified ]] ||
    fail "$impl: verified checkpoint"
  token=$(< "$temp_root/tokens/c18-$impl.token")
  ! grep -Fq -- "$token" "$temp_root/c18-apply" "$temp_root/c18-v1" "$temp_root/c18-v2" "$temp_root/c18-v3" ||
    fail "$impl: token printed"
  # Socket gone: the read-back fails, and the stage restarts the unit and then fails.
  stop_app
  rm -f "$socket"
  code=0; "${run[@]}" bash "$repo_root/bootstrap/verify/company-verify.sh" --phase c18 --read-back > "$temp_root/c18-v4" 2>&1 || code=$?
  [[ $code == 1 ]] && grep -Eq '^Unix socket 0600 and health +FAIL$' "$temp_root/c18-v4" &&
    grep -Eq '^No TCP governance route +FAIL$' "$temp_root/c18-v4" ||
    { cat "$temp_root/c18-v4" >&2; fail "$impl: read-back without the socket"; }
  code=0; "${run[@]}" bash "$repo_root/editions/company/install.sh" --stage c18 > "$temp_root/c18-nosock" 2>&1 || code=$?
  [[ $code == 1 ]] && grep -Fq 'governance socket is missing' "$temp_root/c18-nosock" &&
    grep -Fxq 'restart oaos-company.service' "$C18_CALLS" ||
    { cat "$temp_root/c18-nosock" >&2; fail "$impl: apply without the socket"; }
  [[ $(c18_status) == failed ]] || fail "$impl: failed checkpoint"
  [[ -n $(find "$HOME/.oaos-install/evidence" -name 'company-c18-*.json') ]] || fail "$impl: C18 evidence JSON"
  printf 'PASS: C18 stage and read-back (%s): gates, apply, MANUAL token/use, PASS, socket failure\n' "$impl"
}
c18_impls=(sh bin)
for impl in "${c18_impls[@]}"; do c18_round "$impl"; done
