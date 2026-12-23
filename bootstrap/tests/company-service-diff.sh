#!/usr/bin/env bash
# SPDX-License-Identifier: BUSL-1.1
# Company edition: see LICENSE-COMPANY at the repository root.
# docs/spec/company-service.md §7: the same HTTP requests sent to the Python console
# (editions/company/app/console_app.py, console.py) and to `oaos-company serve` on the same
# database give the same status codes, key headers and bodies, leave the same database state
# and send the same SQL text (PostgreSQL statement log). Tokens, CSRF values, UUIDs, request
# IDs and timestamps are normalised; documented differences (D-S1, D-S2) are checked apart.
#
#   OAOS_COMPANY_BIN=target/release/oaos-company \
#     pg_virtualenv bash -e -o pipefail bootstrap/tests/company-service-diff.sh
#
# Each implementation runs against a fresh copy of one migrated template database named the
# same (diff_c10 / diff_c09), one after the other on the same port.
set -Eeuo pipefail
repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
bin=${OAOS_COMPANY_BIN:-${SMOKE_OAOS_COMPANY_BIN:-}}
[[ -n $bin && -x $bin ]] || { printf 'OAOS_COMPANY_BIN (built oaos-company) is required.\n' >&2; exit 3; }
[[ -n ${PGPORT:-} ]] || { printf 'Temporary PostgreSQL (pg_virtualenv) is required.\n' >&2; exit 3; }
pg_log=${PG_CLUSTER_CONF_ROOT:-}
pg_log=${pg_log%/postgresql}/log
pg_log=$(find "$pg_log" -name 'postgresql-*.log' 2>/dev/null | head -n 1)
[[ -n $pg_log && -f $pg_log ]] || { printf 'pg_virtualenv server log not found.\n' >&2; exit 3; }
temp_root=$(mktemp -d)
service_pid=''
api_pid=''
cleanup() {
  [[ -z $service_pid ]] || kill "$service_pid" 2>/dev/null || true
  [[ -z $api_pid ]] || kill "$api_pid" 2>/dev/null || true
  wait 2>/dev/null || true
  if [[ -n ${OAOS_DIFF_KEEP:-} ]]; then printf 'kept %s\n' "$temp_root" >&2; else rm -rf -- "$temp_root"; fi
}
trap cleanup EXIT
fail() { printf 'FAIL: %s\n' "$1" >&2; exit 1; }
mkdir -p "$temp_root/bin" "$temp_root/home"

# --- Mocks: maintenance path for migrate.sh, systemctl for the C09 status tab ------------------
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
cat > "$temp_root/bin/systemctl" <<'MOCK'
#!/usr/bin/env bash
[[ "$*" == '--user is-active oaos-company.service' ]] && { printf 'active\n'; exit 0; }
exit 1
MOCK
chmod 700 "$temp_root/bin/"*
export HOME="$temp_root/home" PATH="$temp_root/bin:$PATH" OAOS_NO_LOG_FILE=1
export PGHOST=localhost PGHOSTADDR=127.0.0.1 OAOS_COMPANY_PG_SOCKET_DIR=/tmp
super_psql() { env -u PGOPTIONS psql -X -q -A -t -v ON_ERROR_STOP=1 "$@"; }

# --- Template databases: migrations through 10 (C09) and 11 (C10) as the stages apply them -------
super_psql -c 'CREATE ROLE diff_rt NOSUPERUSER NOBYPASSRLS' >/dev/null
super_psql -c 'CREATE DATABASE diff_tpl' >/dev/null
super_psql -c 'GRANT CREATE ON DATABASE diff_tpl TO diff_rt' >/dev/null
migrate() {
  PGDATABASE=diff_tpl PGOPTIONS='-c role=diff_rt' OAOS_COMPANY_DB_OWNER=oaos_company_owner \
    bash "$repo_root/editions/company/lib/migrate.sh" --through "$1" >/dev/null 2>&1 || fail "migrate --through $1"
}
migrate 10
super_psql -c 'CREATE DATABASE diff_t10 TEMPLATE diff_tpl' >/dev/null
migrate 11
super_psql -c 'CREATE DATABASE diff_t11 TEMPLATE diff_tpl' >/dev/null
fresh_db() {
  super_psql -c "DROP DATABASE IF EXISTS $1" >/dev/null
  super_psql -c "CREATE DATABASE $1 TEMPLATE $2" >/dev/null
  super_psql -c "ALTER DATABASE $1 SET log_statement = 'all'" >/dev/null
}
printf 'PASS: template databases at migration 10 and 11\n'

# --- Project API mock (as company-c10-smoke.sh, plus a deleted and an unknown account) -----------
api_port=18766
cat > "$temp_root/mock_project_api.py" <<'PY'
import json, os, sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
LOG = os.environ['MOCK_DM_LOG']
USERS = {'project-admin': 'system_admin system_user', 'project-member-1': 'system_user',
         'project-member-2': 'system_user', 'project-deleted': 'system_user'}
class Handler(BaseHTTPRequestHandler):
    def log_message(self, _format, *_args):
        pass
    def _json(self, status, payload):
        body = json.dumps(payload).encode('utf-8')
        self.send_response(status)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def do_GET(self):
        user = self.path[len('/users/'):] if self.path.startswith('/users/') else None
        if self.headers.get('Authorization') != 'Bearer test-project-token-0123456789' or user not in USERS:
            self._json(404, {'error': 'not found'})
            return
        self._json(200, {'id': user, 'delete_at': 1 if user == 'project-deleted' else 0, 'roles': USERS[user]})
    def do_POST(self):
        payload = json.loads(self.rfile.read(int(self.headers.get('Content-Length', '0'))) or b'{}')
        if self.path == '/channels/direct':
            self._json(200, {'id': 'dm-' + '-'.join(payload)})
        elif self.path == '/posts':
            with open(LOG, 'a', encoding='utf-8') as out:
                out.write(json.dumps(payload) + '\n')
            self._json(200, {'id': 'post-1'})
        else:
            self._json(404, {'error': 'not found'})
ThreadingHTTPServer(('127.0.0.1', int(sys.argv[1])), Handler).serve_forever()
PY
export MOCK_DM_LOG="$temp_root/dm.log"
python3 "$temp_root/mock_project_api.py" "$api_port" > "$temp_root/api.log" 2>&1 &
api_pid=$!

# --- Request driver --------------------------------------------------------------------------
cat > "$temp_root/driver.py" <<'PY'
"""Send one scripted request sequence; write a normalised transcript and known differences."""
import http.client, json, os, re, sys, time
suite, out_dir, port = sys.argv[1], sys.argv[2], int(sys.argv[3])
DM_LOG = os.environ.get('MOCK_DM_LOG', '')
KEY = ('Content-Type', 'Cache-Control', 'X-Content-Type-Options', 'X-Frame-Options',
       'Referrer-Policy', 'Content-Security-Policy', 'Location', 'Set-Cookie')
transcript, known = [], []
cookies = {}

def norm(text):
    text = re.sub(r'oaos_company_session=[A-Za-z0-9_-]{43}', 'oaos_company_session=<token>', text)
    text = re.sub(r'\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b', '<uuid>', text)
    text = re.sub(r'\b[0-9a-f]{64}\b', '<hex64>', text)
    text = re.sub(r'\d{4}-\d\d-\d\d[ T]\d\d:\d\d:\d\d(\.\d+)?([+-]\d\d(:\d\d)?)?', '<ts>', text)
    return re.sub(r'"(expires_at|created_at|last_seen_at|at)": \d+(\.\d+)?', r'"\1": <epoch>', text)

def request(name, method, path, headers=None, body=None, cookie=None, keep=True, known_headers=()):
    conn = http.client.HTTPConnection('127.0.0.1', port, timeout=20)
    hdrs = dict(headers or {})
    if cookie:
        hdrs['Cookie'] = cookie
    data = body.encode('utf-8') if isinstance(body, str) else body
    conn.putrequest(method, path, skip_accept_encoding=True)
    for k, v in hdrs.items():
        conn.putheader(k, v)
    if data is not None and 'Content-Length' not in hdrs:
        conn.putheader('Content-Length', str(len(data)))
    conn.endheaders(data)
    resp = conn.getresponse()
    payload = resp.read() if method != 'HEAD' else b''
    got = resp.getheaders()
    conn.close()
    lines = ['## ' + name, 'status %d' % resp.status]
    for k, v in got:
        if k in known_headers or (k == 'Set-Cookie' and 'Set-Cookie' in known_headers):
            known.append('%s %s: %s' % (name, k, norm(v)))
        elif k in KEY:
            lines.append('%s: %s' % (k, norm(v)))
    lines.append('body ' + (norm(payload.decode('utf-8', 'replace')) if keep else '<not compared>'))
    transcript.append('\n'.join(lines))
    return resp.status, got, payload.decode('utf-8', 'replace')

def set_cookie(got):
    for k, v in got:
        if k == 'Set-Cookie' and v.startswith('oaos_company_session='):
            return v.split(';', 1)[0]
    return None

def last_code():
    time.sleep(0.05)
    lines = open(DM_LOG, encoding='utf-8').read().splitlines() if os.path.exists(DM_LOG) else []
    m = re.search(r': ([A-Z2-9]{12}) \(10', json.loads(lines[-1])['message']) if lines else None
    return m.group(1) if m else 'ZZZZZZZZZZZZ'

FORM = {'Content-Type': 'application/x-www-form-urlencoded'}
ORIGIN = 'https://e.example.test'

def post(name, path, fields, cookie=None, extra=None):
    from urllib.parse import urlencode
    h = dict(FORM); h.update(extra or {})
    return request(name, 'POST', path, h, urlencode(fields), cookie)

def csrf_of(html):
    m = re.search(r'name="csrf_token" value="([0-9a-f]{64})"', html)
    return m.group(1) if m else ''

if suite == 'c10':
    request('health', 'GET', '/company/health')
    request('health query', 'GET', '/company/health?probe=1')
    request('health double slash', 'GET', '//company/health')
    request('unknown', 'GET', '/company/nope')
    request('api v1 reserved', 'GET', '/company/api/v1/actions')
    request('setup initial', 'GET', '/company/setup')
    request('setup status', 'GET', '/company/setup/status')
    request('login page', 'GET', '/company/login')
    request('console anonymous', 'GET', '/company/console')
    request('PUT', 'PUT', '/company/health', keep=False)
    request('HEAD', 'HEAD', '/company/health', keep=False)
    post('bad origin', '/company/setup/start', {'project_user_id': 'project-admin'}, extra={'Origin': 'https://evil.test'})
    post('good origin slash', '/company/login/start', {'project_user_id': 'bad id!'}, extra={'Origin': ORIGIN + '/'})
    request('no body', 'POST', '/company/setup/start', FORM, '')
    request('wrong type', 'POST', '/company/setup/start', {'Content-Type': 'text/plain'}, 'project_user_id=x')
    request('type with charset', 'POST', '/company/login/start', {'Content-Type': 'application/x-www-form-urlencoded; charset=utf-8'}, 'project_user_id=bad%20id')
    request('too big', 'POST', '/company/setup/start', FORM, 'a=' + 'x' * 70000)
    request('bad length', 'POST', '/company/setup/start', dict(FORM, **{'Content-Length': 'x'}), 'a=1')
    post('unknown post', '/company/whatever', {'a': '1'})
    post('setup start invalid', '/company/setup/start', {'project_user_id': 'bad id'})
    post('setup start unknown', '/company/setup/start', {'project_user_id': 'project-ghost'})
    post('setup start not admin', '/company/setup/start', {'project_user_id': 'project-member-1'})
    post('setup start deleted', '/company/setup/start', {'project_user_id': 'project-deleted'})
    post('setup confirm before start', '/company/setup/confirm', {'project_user_id': 'project-admin', 'code': 'ABCD-EFGH-JKMN'})
    post('setup start admin', '/company/setup/start', {'project_user_id': 'project-admin'})
    first_code = last_code()
    post('setup start again', '/company/setup/start', {'project_user_id': 'project-admin'})
    code = last_code()
    post('setup confirm bad format', '/company/setup/confirm', {'project_user_id': 'project-admin', 'code': 'abc'})
    post('setup confirm no id', '/company/setup/confirm', {'code': code})
    post('setup confirm wrong', '/company/setup/confirm', {'project_user_id': 'project-admin', 'code': 'ABCDEFGHJKMN'})
    _, got, _ = post('setup confirm', '/company/setup/confirm', {'project_user_id': 'project-admin', 'code': code.lower()[:4] + '-' + code[4:]})
    admin = set_cookie(got) or ''
    post('setup confirm stale code after admin', '/company/setup/confirm', {'project_user_id': 'project-admin', 'code': first_code})
    _, _, page = request('setup mapping page', 'GET', '/company/setup', cookie=admin)
    csrf = csrf_of(page)
    request('setup page anonymous', 'GET', '/company/setup')
    request('setup status admin created', 'GET', '/company/setup/status')
    post('mappings bad csrf', '/company/setup/mappings', {'csrf_token': 'wrong', 'project_user_ids': 'project-member-1'}, cookie=admin)
    post('mappings no session', '/company/setup/mappings', {'csrf_token': csrf, 'project_user_ids': 'project-member-1'})
    post('mappings partial', '/company/setup/mappings', {'csrf_token': csrf, 'project_user_ids': 'project-member-1, project-ghost\nbad id\n\n'}, cookie=admin)
    post('mappings repeat', '/company/setup/mappings', {'csrf_token': csrf, 'project_user_ids': 'project-member-1'}, cookie=admin)
    post('mappings complete', '/company/setup/mappings', {'csrf_token': csrf, 'project_user_ids': 'project-member-2'}, cookie=admin)
    request('setup complete', 'GET', '/company/setup', cookie=admin)
    request('setup status complete', 'GET', '/company/setup/status')
    request('console admin', 'GET', '/company/console', cookie=admin)
    request('console admin tab', 'GET', '/company/console?tab=policies', cookie=admin)
    request('console admin extra cookies', 'GET', '/company/console', cookie='a=b; ' + admin + '; oaos_company_session=other')
    post('setup start after complete', '/company/setup/start', {'project_user_id': 'project-admin'})
    post('login start invalid', '/company/login/start', {'project_user_id': '-x'})
    post('login start unregistered', '/company/login/start', {'project_user_id': 'project-ghost'})
    post('login confirm before start', '/company/login/confirm', {'project_user_id': 'project-member-1', 'code': 'ABCDEFGHJKMN'})
    post('login start member', '/company/login/start', {'project_user_id': 'project-member-1'})
    stale = last_code()
    post('login start member again', '/company/login/start', {'project_user_id': 'project-member-1'})
    code = last_code()
    post('login confirm bad format', '/company/login/confirm', {'project_user_id': 'project-member-1', 'code': '1234'})
    post('login confirm no id', '/company/login/confirm', {'code': code})
    # Probe: is the first of two issued codes still accepted? (docs/spec D-DB1)
    _, got, _ = post('login confirm stale code', '/company/login/confirm', {'project_user_id': 'project-member-1', 'code': stale})
    known.append('stale login code status %d' % (303 if set_cookie(got) else 0))
    _, got2, _ = post('login confirm', '/company/login/confirm', {'project_user_id': 'project-member-1', 'code': code})
    member = set_cookie(got2) or set_cookie(got) or ''
    _, _, page = request('console member', 'GET', '/company/console', cookie=member)
    m = re.search(r'name="csrf_token" value="([0-9a-f]{64})"', page)
    member_csrf = m.group(1) if m else ''
    post('mappings as member', '/company/setup/mappings', {'csrf_token': member_csrf, 'project_user_ids': 'project-member-2'}, cookie=member)
    post('logout wrong csrf', '/company/logout', {'csrf_token': 'wrong'}, cookie=member)
    request('console member still', 'GET', '/company/console', cookie=member)
    post('logout bad origin', '/company/logout', {'csrf_token': member_csrf}, cookie=member, extra={'Origin': 'https://e.example.test.evil'})
    post('logout', '/company/logout', {'csrf_token': member_csrf}, cookie=member)
    request('console after logout', 'GET', '/company/console', cookie=member)
    request('console garbage cookie', 'GET', '/company/console', cookie='oaos_company_session=garbage')
    for attempt in range(6):
        post('lockout confirm %d' % attempt, '/company/login/confirm', {'project_user_id': 'project-member-2', 'code': 'ABCDEFGHJKMN'})
    post('lockout start', '/company/login/start', {'project_user_id': 'project-member-2'})
    post('admin login start', '/company/login/start', {'project_user_id': 'project-admin'})
    code = last_code()
    _, got, _ = post('admin login confirm', '/company/login/confirm', {'project_user_id': 'project-admin', 'code': code})
    request('console admin after lockout', 'GET', '/company/console', cookie=set_cookie(got) or '')
elif suite == 'c10-cookie':
    post('setup start admin', '/company/setup/start', {'project_user_id': 'project-admin'})
    post('setup confirm', '/company/setup/confirm', {'project_user_id': 'project-admin', 'code': last_code()})
elif suite == 'c10-db-down':
    request('health', 'GET', '/company/health')
    request('setup', 'GET', '/company/setup')
    request('setup status', 'GET', '/company/setup/status')
    request('console', 'GET', '/company/console', cookie='oaos_company_session=garbage')
    post('login start', '/company/login/start', {'project_user_id': 'project-member-1'})
    post('setup start invalid', '/company/setup/start', {'project_user_id': 'bad id'})
    post('logout', '/company/logout', {'csrf_token': 'x'}, cookie='oaos_company_session=garbage')
elif suite == 'c10-api-down':
    post('setup start', '/company/setup/start', {'project_user_id': 'project-admin'})
    post('login start', '/company/login/start', {'project_user_id': 'project-member-1'})
    request('setup status', 'GET', '/company/setup/status')
elif suite == 'c10-non-ascii':
    # D-S2: a non-ASCII CSRF form value makes Python raise TypeError in hmac.compare_digest
    # (no response); the binary treats it as a failed CSRF check. A non-ASCII cookie byte is
    # dropped by both (Python UnicodeEncodeError, tiny_http rejects non-ASCII header values).
    def probe(label, path, body, cookie):
        try:
            conn = http.client.HTTPConnection('127.0.0.1', port, timeout=10)
            conn.putrequest('POST' if body is not None else 'GET', path)
            conn.putheader('Cookie', cookie)
            if body is not None:
                conn.putheader('Content-Type', 'application/x-www-form-urlencoded')
                conn.putheader('Content-Length', str(len(body)))
            conn.endheaders(body.encode('ascii') if body is not None else None)
            known.append('%s status %d' % (label, conn.getresponse().status))
        except Exception as exc:  # noqa: BLE001 - the Python service drops the connection
            known.append('%s no response (%s)' % (label, type(exc).__name__))
    probe('non-ascii csrf', '/company/logout', 'csrf_token=%C3%A9', 'oaos_company_session=garbage')
    probe('non-ascii cookie', '/company/console', None, 'oaos_company_session=caf\xe9'.encode('latin-1'))
elif suite == 'c09':
    admin, member = 'oaos_company_session=admin-token', 'oaos_company_session=member-token'
    both = admin + '; oaos_company_csrf=csrf-token'
    request('health', 'GET', '/company/health')
    request('root', 'GET', '/company')
    request('root slash', 'GET', '/company/')
    request('console', 'GET', '/company/console')
    request('login', 'GET', '/company/console/login')
    request('api anonymous', 'GET', '/company/console/api/members')
    for tab in ('members', 'integrations', 'policies', 'status'):
        request('api admin ' + tab, 'GET', '/company/console/api/' + tab, cookie=admin)
        request('api member ' + tab, 'GET', '/company/console/api/' + tab, cookie=member)
        request('page admin ' + tab, 'GET', '/company/console/' + tab, cookie=both)
        request('page member ' + tab, 'GET', '/company/console/' + tab, cookie=member + '; oaos_company_csrf="x<y"')
    request('api unknown tab', 'GET', '/company/console/api/unknown', cookie=admin)
    request('api nested tab', 'GET', '/company/console/api/x/members', cookie=admin)
    request('page unknown tab', 'GET', '/company/console/unknown', cookie=admin)
    request('page anonymous', 'GET', '/company/console/members')
    request('page bad cookie header', 'GET', '/company/console/members', cookie='bogus; ' + admin)
    request('other path', 'GET', '/elsewhere')
    request('post login', 'POST', '/company/console/login', FORM, 'a=1')
    request('post other', 'POST', '/company/other', FORM, 'a=1')
    for method in ('PUT', 'DELETE', 'PATCH'):
        request(method, method, '/company/health')
    request('HEAD', 'HEAD', '/company/health', keep=False)
    request('OPTIONS', 'OPTIONS', '/company/health', keep=False)
    request('logout anonymous', 'POST', '/company/console/logout', FORM, 'csrf=csrf-token')
    request('logout bad csrf', 'POST', '/company/console/logout', FORM, 'csrf=nope', cookie=both)
    request('logout cookie csrf missing', 'POST', '/company/console/logout', FORM, 'csrf=csrf-token', cookie=admin)
    request('logout too big', 'POST', '/company/console/logout', FORM, 'csrf=' + 'x' * 5000, cookie=both)
    request('logout', 'POST', '/company/console/logout', FORM, 'csrf=csrf-token', cookie=both,
            known_headers=('Set-Cookie', 'oaos_company_session', 'oaos_company_csrf'))
    request('api after logout', 'GET', '/company/console/api/members', cookie=admin)
elif suite == 'c09-db-down':
    request('health', 'GET', '/company/health')
    request('api', 'GET', '/company/console/api/members', cookie='oaos_company_session=admin-token')
    request('page', 'GET', '/company/console/members', cookie='oaos_company_session=admin-token')
with open(os.path.join(out_dir, 'transcript'), 'w', encoding='utf-8') as out:
    out.write('\n\n'.join(transcript) + '\n')
with open(os.path.join(out_dir, 'known'), 'w', encoding='utf-8') as out:
    out.write('\n'.join(known) + '\n')
PY

# Database state after a run (as the superuser, normalised).
db_state() {
  PGDATABASE=$1 super_psql -F '|' -c "
    SELECT 'audit', event_type, action, decision, count(*), count(request_id)
      FROM company.audit_events GROUP BY 2, 3, 4 ORDER BY 2, 3, 4;
    SELECT 'requests', count(DISTINCT request_id) FROM company.audit_events;
    SELECT 'sessions', state, count(*) FROM company.console_sessions GROUP BY 2 ORDER BY 2;
    SELECT 'members', project_user_id, role, state FROM company.members ORDER BY project_user_id;
    SELECT 'organizations', slug FROM company.organizations ORDER BY slug;" 2>&1
  if [[ $2 == c10 ]]; then
    PGDATABASE=$1 super_psql -F '|' -c "
      SELECT 'setup', state FROM company.console_setup;
      SELECT 'setup codes', count(*), count(consumed_at) FROM company.console_setup_codes;
      SELECT 'login codes', count(*), count(consumed_at) FROM company.console_login_codes;
      SELECT 'code request ids in audit', count(*) FROM company.console_login_codes c
        WHERE EXISTS (SELECT 1 FROM company.audit_events e WHERE e.request_id = c.request_id);
      SELECT 'lockouts', project_user_id, failures, locked_until IS NOT NULL FROM company.console_lockouts ORDER BY 2;" 2>&1
  fi
}

# Statements the server received for the run's database (log_statement = all), normalised.
statements() {
  tail -c +"$(($2 + 1))" "$pg_log" | sed -n "s/^.*@$1 LOG:  statement: //p" |
    sed -E -e 's/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/<uuid>/g' \
           -e 's/[0-9a-f]{64}/<hex64>/g'
}

# run IMPL SUITE DB TEMPLATE PORT [ENV…]: start one service, drive it, stop it, record results.
run() {
  local impl=$1 suite=$2 db=$3 template=$4 port=$5 out offset code=0
  shift 5
  out="$temp_root/$suite.$impl"
  mkdir -p "$out"
  [[ $template == none || $template == prepared ]] || fresh_db "$db" "$template"
  : > "$MOCK_DM_LOG"
  offset=$(wc -c < "$pg_log")
  local -a cmd
  case $impl.$suite in
    py.c09*) cmd=(python3 "$repo_root/editions/company/app/console.py") ;;
    py.*) cmd=(python3 "$repo_root/editions/company/app/console_app.py") ;;
    rs.c09*) cmd=("$bin" serve --stage c09) ;;
    rs.*) cmd=("$bin" serve) ;;
  esac
  env PGDATABASE="$db" PGOPTIONS='-c role=diff_rt' OAOS_COMPANY_CONSOLE_PORT="$port" \
    OAOS_COMPANY_HTTPS_ORIGIN=https://e.example.test OAOS_COMPANY_ORG_SLUG=company \
    OAOS_COMPANY_CONSOLE_SECRET="$console_secret" \
    OAOS_COMPANY_PROJECT_API_URL="http://127.0.0.1:$api_port" \
    OAOS_COMPANY_PROJECT_API_TOKEN=test-project-token-0123456789 \
    OAOS_COMPANY_PROJECT_BOT_USER_ID=company-bot "$@" "${cmd[@]}" > "$out/stdout" 2> "$out/stderr" &
  service_pid=$!
  for _ in $(seq 1 100); do
    [[ $(curl --silent --noproxy '*' --max-time 1 "http://127.0.0.1:$port/company/health" 2>/dev/null || true) == ok ]] && break
    sleep 0.05
  done
  python3 "$temp_root/driver.py" "$suite" "$out" "$port" || code=$?
  kill "$service_pid" 2>/dev/null || true
  wait "$service_pid" 2>/dev/null || true
  service_pid=''
  ((code == 0)) || fail "$impl $suite driver"
  sleep 0.2
  if [[ $template != none ]]; then
    statements "$db" "$offset" > "$out/sql"
    db_state "$db" "${suite%%-*}" > "$out/db"
  fi
}

compare() {
  local suite=$1 what
  for what in transcript db sql stderr; do
    [[ -f $temp_root/$suite.py/$what ]] || continue
    if ! diff -u "$temp_root/$suite.py/$what" "$temp_root/$suite.rs/$what" > "$temp_root/$suite.$what.diff"; then
      cat "$temp_root/$suite.$what.diff" >&2
      fail "$suite: $what differs between Python and oaos-company serve"
    fi
  done
  printf 'PASS: %s — %s requests, %s SQL statements identical\n' "$suite" \
    "$(grep -c '^## ' "$temp_root/$suite.py/transcript")" "$(wc -l < "$temp_root/$suite.py/sql" 2>/dev/null || printf 0)"
}

console_secret=$(python3 -c 'import base64,os; print(base64.b64encode(os.urandom(32)).decode("ascii"))')

# --- C10 console: full G10 flow, login, lockout, logout (production cookie flags) -------------
for impl in py rs; do run "$impl" c10 diff_c10 diff_t11 8765; done
compare c10
[[ $(grep -c '^## ' "$temp_root/c10.py/transcript") -ge 70 ]] || fail 'c10 request count'
grep -q '^Set-Cookie: oaos_company_session=<token>; Path=/company; HttpOnly; SameSite=Strict; Max-Age=28800; Secure$' \
  "$temp_root/c10.rs/transcript" || fail 'Secure session cookie outside test mode'
grep -q "^setup|complete$" "$temp_root/c10.rs/db" || fail 'G10 completed in the run'
# D-DB1 (migration 025): a re-issued login code supersedes the earlier one on both paths.
for impl in py rs; do
  grep -qx 'stale login code status 0' "$temp_root/c10.$impl/known" || fail "D-DB1: $impl accepted a superseded login code"
done
# D-DB2 (migration 025): every login code row carries the request ID its issuing call set.
grep -q '^code request ids in audit|[1-9]' "$temp_root/c10.rs/db" || fail 'D-DB2: login code request IDs join audit rows'
[[ $(grep -c "set_config('company.request_id', '<uuid>', false)" "$temp_root/c10.rs/sql") -ge 50 ]] ||
  fail 'request id set on every console connection'
# Database unavailable, Project API unavailable, test-mode cookie and startup failures.
for impl in py rs; do run "$impl" c10-db-down diff_c10 none 8765 PGPORT=1; done
compare c10-db-down
for impl in py rs; do
  run "$impl" c10-api-down diff_c10 diff_t11 8765 OAOS_COMPANY_PROJECT_API_URL=http://127.0.0.1:1
done
compare c10-api-down
for impl in py rs; do
  run "$impl" c10-api-down diff_c10 diff_t11 8765 OAOS_COMPANY_PROJECT_API_TOKEN=
  mv "$temp_root/c10-api-down.$impl" "$temp_root/c10-api-unset.$impl"
done
compare c10-api-unset
startup() {
  local impl=$1 code=0
  shift
  local -a cmd=(python3 "$repo_root/editions/company/app/console_app.py")
  [[ $impl == py ]] || cmd=("$bin" serve)
  env "$@" timeout 2 "${cmd[@]}" > /dev/null 2> "$temp_root/startup.$impl" || code=$?
  printf '%s\n' "$code" >> "$temp_root/startup.$impl"
}
for impl in py rs; do
  : > "$temp_root/startup.$impl.all"
  startup "$impl" OAOS_COMPANY_CONSOLE_SECRET=
  cat "$temp_root/startup.$impl" >> "$temp_root/startup.$impl.all"
  startup "$impl" OAOS_COMPANY_CONSOLE_SECRET=not-base64
  cat "$temp_root/startup.$impl" >> "$temp_root/startup.$impl.all"
  startup "$impl" OAOS_COMPANY_CONSOLE_SECRET="$console_secret" OAOS_COMPANY_COOKIE_SECURE=0 PGDATABASE=diff_c10
  cat "$temp_root/startup.$impl" >> "$temp_root/startup.$impl.all"
done
diff -u "$temp_root/startup.py.all" "$temp_root/startup.rs.all" || fail 'startup messages and exit codes'
grep -qx 'Company console secret is missing.' "$temp_root/startup.rs.all" || fail 'missing secret message'
grep -qx 'OAOS_COMPANY_COOKIE_SECURE=0 ignored outside an explicit local test run.' "$temp_root/startup.rs.all" || fail 'insecure cookie warning'
printf 'PASS: c10 startup — missing/invalid secret exit 3, insecure-cookie warning (same text)\n'
# The binary refuses libpq settings it does not implement (the stage keeps Python for them).
code=0
env OAOS_COMPANY_CONSOLE_SECRET="$console_secret" PGSERVICE=company timeout 2 "$bin" serve > /dev/null 2> "$temp_root/blocked" || code=$?
[[ $code == 3 ]] && grep -q 'BLOCKED: .*PGSERVICE' "$temp_root/blocked" || fail 'unsupported libpq setting must block (3)'
# Test-mode cookie (no Secure) on both.
for impl in py rs; do
  run "$impl" c10-cookie diff_c10 diff_t11 8765 OAOS_COMPANY_CONSOLE_TEST=1 OAOS_COMPANY_COOKIE_SECURE=0
done
compare c10-cookie
grep -q '^Set-Cookie: oaos_company_session=<token>; Path=/company; HttpOnly; SameSite=Strict; Max-Age=28800$' \
  "$temp_root/c10-cookie.rs/transcript" || fail 'test-mode cookie without Secure'
printf 'PASS: c10 failure paths — database down, Project API down/unset, unsupported libpq setting\n'
# D-S2: a non-ASCII cookie.
for impl in py rs; do run "$impl" c10-non-ascii diff_c10 none 8765; done
grep -q '^non-ascii csrf no response' "$temp_root/c10-non-ascii.py/known" || fail 'D-S2 Python reference changed'
grep -qx 'non-ascii csrf status 303' "$temp_root/c10-non-ascii.rs/known" || fail 'D-S2 binary must answer a non-ASCII CSRF value'
grep -q '^non-ascii cookie no response' "$temp_root/c10-non-ascii.rs/known" || fail 'non-ASCII cookie bytes are refused'
printf 'PASS: D-S2 non-ASCII CSRF value — Python drops the connection, binary redirects; non-ASCII cookie refused by both\n'

# --- C09 console: four tabs, scopes, masking, CSRF logout ---------------------------------
c09_fixture() {
  local admin_hash member_hash csrf_hash
  admin_hash=$(printf 'admin-token' | sha256sum | cut -d' ' -f1)
  member_hash=$(printf 'member-token' | sha256sum | cut -d' ' -f1)
  csrf_hash=$(printf 'csrf-token' | sha256sum | cut -d' ' -f1)
  PGDATABASE=$1 super_psql -v admin_hash="$admin_hash" -v member_hash="$member_hash" \
    -v csrf_hash="$csrf_hash" >/dev/null <<'SQL'
SELECT set_config('company.org_id', '00000000-0000-0000-0000-000000000001', false);
INSERT INTO company.organizations(id, slug) VALUES ('00000000-0000-0000-0000-000000000001', 'c09-diff-org');
SELECT set_config('company.member_id', '00000000-0000-0000-0000-000000000011', false);
INSERT INTO company.members(id, org_id, project_user_id, role, state) VALUES
  ('00000000-0000-0000-0000-000000000011', '00000000-0000-0000-0000-000000000001', 'c09-diff-admin', 'admin', 'active'),
  ('00000000-0000-0000-0000-000000000012', '00000000-0000-0000-0000-000000000001', 'c09-diff-member', 'member', 'active');
INSERT INTO company.console_sessions(org_id, member_id, token_hash, csrf_hash, expires_at) VALUES
  ('00000000-0000-0000-0000-000000000001', '00000000-0000-0000-0000-000000000011', :'admin_hash', :'csrf_hash', now() + interval '8 hours'),
  ('00000000-0000-0000-0000-000000000001', '00000000-0000-0000-0000-000000000012', :'member_hash', :'csrf_hash', now() + interval '8 hours');
SQL
}
for impl in py rs; do
  fresh_db diff_c09 diff_t10
  c09_fixture diff_c09
  run "$impl" c09 diff_c09 prepared 18765
done
compare c09
for impl in py rs; do run "$impl" c09-db-down diff_c09 none 18765 PGPORT=1; done
compare c09-db-down
# D-S1: console.py sends the cookie-clearing values under the header names
# oaos_company_session/oaos_company_csrf; the binary sends real Set-Cookie headers.
grep -q '^logout oaos_company_session: deleted; Path=/company; Secure; HttpOnly; SameSite=Strict; Max-Age=0$' \
  "$temp_root/c09.py/known" || fail 'D-S1 Python reference changed'
grep -q '^logout Set-Cookie: oaos_company_session=deleted; Path=/company; Secure; HttpOnly; SameSite=Strict; Max-Age=0$' \
  "$temp_root/c09.rs/known" || fail 'D-S1 binary must clear the session cookie'
grep -q '^logout Set-Cookie: oaos_company_csrf=deleted; Path=/company; Secure; HttpOnly; SameSite=Strict; Max-Age=0$' \
  "$temp_root/c09.rs/known" || fail 'D-S1 binary must clear the CSRF cookie'
printf 'PASS: D-S1 C09 logout — binary sends Set-Cookie, Python sends misnamed headers\n'
printf 'PASS: company service differential (Python console vs oaos-company serve)\n'
