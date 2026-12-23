#!/usr/bin/env bash
# SPDX-License-Identifier: BUSL-1.1
# Company edition: see LICENSE-COMPANY at the repository root.
# ADR 0001 R4 LLM gateway smoke (docs/spec/company-service.md §13, company-stages.md C20):
#   `oaos-company llm-gateway` against two local fake providers (a flat standard model without a
#   key, a usage-billed premium model with a key and a price): authentication (token, envelope,
#   actor binding, revocation), the default route, the premium route with and without G13, the
#   usage-billing approval by a different administrator (self-approval and unapproved rows
#   refused, a tampered approval or a reached cap fall back), the provider-failure fallback,
#   streams and usage accounting, sensitive work, model mismatch, the oaos-governance middleware
#   end to end (real /route over the socket -> gateway -> provider), member profiles pointed at
#   the gateway, and the C20 stage and read-back on both implementations.
# Run with: SMOKE_OAOS_COMPANY_BIN=target/release/oaos-company \
#   pg_virtualenv bash -e -o pipefail bootstrap/tests/company-c20-smoke.sh
set -Eeuo pipefail
repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
[[ -n ${PGPORT:-} ]] || { printf 'Temporary PostgreSQL (pg_virtualenv) is required.\n' >&2; exit 3; }
bin=${SMOKE_OAOS_COMPANY_BIN:-$repo_root/target/release/oaos-company}
[[ -x $bin ]] || { printf 'BLOCKED: build oaos-company or set SMOKE_OAOS_COMPANY_BIN.\n' >&2; exit 3; }
temp_root=$(mktemp -d)
pids=()
gateway_pid='' app_pid=''
stop_gateway() {
  if [[ -n $gateway_pid ]]; then kill "$gateway_pid" 2>/dev/null || true; wait "$gateway_pid" 2>/dev/null || true; gateway_pid=''; fi
}
stop_app() {
  if [[ -n $app_pid ]]; then kill "$app_pid" 2>/dev/null || true; wait "$app_pid" 2>/dev/null || true; app_pid=''; fi
}
cleanup() {
  stop_gateway; stop_app
  local pid
  for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null || true; done
  rm -rf -- "$temp_root"
}
trap cleanup EXIT
fail() { printf 'FAIL: %s\n' "$1" >&2; exit 1; }
free_port() { python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()'; }

mkdir -p "$temp_root/home/.config/oaos-company" "$temp_root/bin" "$temp_root/llm"
chmod 700 "$temp_root/home/.config/oaos-company"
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
install -m 700 "$repo_root/bootstrap/tests/fixtures/mock_hermes.py" "$temp_root/bin/hermes"
chmod 700 "$temp_root/bin/"*
export PATH="$temp_root/bin:$PATH" OAOS_NO_LOG_FILE=1 OAOS_BIN_OFFLINE=1 PYTHONDONTWRITEBYTECODE=1
export PGHOST=localhost PGHOSTADDR=127.0.0.1 OAOS_COMPANY_PG_SOCKET_DIR=/tmp
super_psql() { env -u PGOPTIONS psql -X -q -A -t -v ON_ERROR_STOP=1 "$@"; }
psql_rt() { psql -X -q -A -t -v ON_ERROR_STOP=1 "$@"; }
as_member() {
  psql_rt -c "DO \$\$BEGIN PERFORM set_config('company.org_id', '$org', false);
    PERFORM set_config('company.member_id', '$1', false); END\$\$" -c "$2"
}

# --- 1. Schema, organization, two administrators, two members -------------------------------
super_psql -c 'CREATE ROLE c20_runtime NOSUPERUSER NOBYPASSRLS' >/dev/null
super_psql -c "GRANT CREATE ON DATABASE \"$PGDATABASE\" TO c20_runtime" >/dev/null
export PGOPTIONS='-c role=c20_runtime'
OAOS_COMPANY_DB_OWNER=oaos_company_owner bash "$repo_root/editions/company/lib/migrate.sh" --through 12 \
  > "$temp_root/migrate.log" 2>&1 || { cat "$temp_root/migrate.log" >&2; fail 'migrations'; }
psql_rt -c "SELECT decision FROM company.console_start_setup('company', 'project-admin-a', repeat('1', 64), interval '10 minutes')" >/dev/null
org=$(super_psql -c "SELECT id FROM company.organizations WHERE slug = 'company'")
[[ $(psql_rt -c "SELECT decision FROM company.console_confirm_admin('$org', 'project-admin-a', repeat('1', 64))") == admin_created ]] || fail 'administrator'
admin_a=$(super_psql -c "SELECT id FROM company.members WHERE project_user_id = 'project-admin-a'")
as_member "$admin_a" "SELECT decision FROM company.console_add_member('$org', '$admin_a', 'project-admin-b');
  SELECT decision FROM company.console_add_member('$org', '$admin_a', 'project-member-1');
  SELECT decision FROM company.console_add_member('$org', '$admin_a', 'project-member-2');
  SELECT decision FROM company.console_complete_setup('$org', '$admin_a');" >/dev/null || fail 'G10 fixture'
super_psql -c "SET session_replication_role = replica; UPDATE company.members SET role = 'admin' WHERE project_user_id = 'project-admin-b'" >/dev/null
admin_b=$(super_psql -c "SELECT id FROM company.members WHERE project_user_id = 'project-admin-b'")
member_1=$(super_psql -c "SELECT id FROM company.members WHERE project_user_id = 'project-member-1'")
[[ $(as_member "$admin_a" 'SELECT decision FROM company.install_default_policies()') == installed ]] || fail 'default bundle'
standard=$(as_member "$admin_a" "SELECT model_id FROM company.configure_llm_model('localfake', 'company-standard', 'standard', 'flat', 0, false)")
[[ $(as_member "$admin_a" "SELECT decision FROM company.set_llm_route('default', '$standard', NULL)") == configured ]] || fail 'default route'
# Usage billing needs a consumed llm.billing.usage approval decided by another administrator.
[[ $(as_member "$admin_a" "SELECT decision FROM company.configure_llm_model('paidfake', 'company-premium', 'premium', 'usage', 1, false)") == approval_required ]] ||
  fail 'usage billing without approval must be refused'
usage_model() {  # REQUESTER APPROVER -> decision|model_id
  psql_rt -v org="$org" -v requester="$1" -v approver="$2" <<'SQL' | grep '^__C20__' | sed 's/^__C20__//'
BEGIN;
SELECT set_config('company.org_id', :'org', true) AS o \gset
SELECT set_config('company.member_id', :'requester', true) AS m \gset
SELECT company.g13_billing_digest('paidfake', 'company-premium', 1) AS digest \gset
SELECT COALESCE(r.approval_id::text, '') AS approval FROM company.request_approval('llm.billing.usage', :'digest', 'g13') r \gset
SELECT set_config('company.member_id', :'approver', true) AS m \gset
SELECT r.decision AS decided FROM company.decide_approval(NULLIF(:'approval', '')::uuid, true) r \gset
SELECT set_config('company.member_id', :'requester', true) AS m \gset
SELECT r.decision AS gate FROM company.authorize_action('llm.billing.usage', :'digest', 'g13', NULLIF(:'approval', '')::uuid) r \gset
SELECT '__C20__' || :'decided' || '|' || r.decision || '|' || COALESCE(r.model_id::text, '')
  FROM company.configure_llm_model('paidfake', 'company-premium', 'premium', 'usage', 1, true) r;
COMMIT;
SQL
}
out=$(usage_model "$admin_a" "$admin_a" 2>/dev/null || true)
[[ $out != *'|created|'* && $out != *'|configured|'* ]] || fail "self-approved usage billing: $out"
[[ $(super_psql -c "SELECT count(*) FROM company.llm_models WHERE billing_mode = 'usage'") == 0 ]] || fail 'self-approval stored a usage model'
out=$(usage_model "$admin_a" "$admin_b")
premium=${out##*|}
[[ $out == approved\|*\|* && -n $premium ]] || fail "usage billing approved by another administrator: $out"
[[ $(as_member "$admin_a" "SELECT company.set_llm_g13_state('selected', 'smoke')") == configured ]] || fail 'G13 selected'
[[ $(as_member "$admin_a" "SELECT decision FROM company.set_llm_route('premium', '$premium', '$standard')") == configured ]] || fail 'premium route'
# Premium routes exist; G13 is switched off again for the first gateway rounds.
[[ $(as_member "$admin_a" "SELECT company.set_llm_g13_state('skip', 'smoke')") == configured ]] || fail 'G13 skip'
printf 'PASS: usage billing exists only after a different administrator approved it (no row without approval or on self-approval)\n'

# --- 2. Fake providers, EnvironmentFile, tokens, gateway --------------------------------------
export HOME="$temp_root/home"
env_file="$HOME/.config/oaos-company/.env"
local_port=$(free_port); paid_port=$(free_port); gw_port=$(free_port)
python3 "$repo_root/bootstrap/tests/fixtures/fake_llm.py" localfake "$local_port" "$temp_root/llm" & pids+=($!)
python3 "$repo_root/bootstrap/tests/fixtures/fake_llm.py" paidfake "$paid_port" "$temp_root/llm" & pids+=($!)
paid_key="sk-paid-$(python3 -c 'import secrets; print(secrets.token_hex(16))')"
cat > "$env_file" <<EOF
PGDATABASE=$PGDATABASE
OAOS_COMPANY_ORG_SLUG=company
OAOS_COMPANY_LLM_LOCALFAKE_BASE_URL=http://127.0.0.1:$local_port/v1
OAOS_COMPANY_LLM_PAIDFAKE_BASE_URL=http://127.0.0.1:$paid_port/v1
PAIDFAKE_API_KEY=$paid_key
OAOS_COMPANY_LLM_PAIDFAKE_USD_PER_1K_TOKENS=2
EOF
chmod 600 "$env_file"
mkdir -p "$temp_root/tokens"; chmod 700 "$temp_root/tokens"
"$bin" governance issue "$env_file" --profile p-member-1 --member project-member-1 --out "$temp_root/tokens/m1" >/dev/null || fail 'token 1'
"$bin" governance issue "$env_file" --profile p-member-2 --member project-member-2 --out "$temp_root/tokens/m2" >/dev/null || fail 'token 2'
start_gateway() {
  local -a settings=()
  local line
  while IFS= read -r line; do [[ -n $line ]] && settings+=("$line"); done < "$env_file"
  env "${settings[@]}" OAOS_COMPANY_LLM_GATEWAY_PORT="$gw_port" \
    "$bin" llm-gateway > "$temp_root/gateway.log" 2>&1 &
  gateway_pid=$!
  for _ in $(seq 1 100); do
    [[ $(curl --silent --max-time 1 "http://127.0.0.1:$gw_port/health" 2>/dev/null || true) == '{"status":"ok"}' ]] && return 0
    sleep 0.05
  done
  cat "$temp_root/gateway.log" >&2
  fail 'gateway start'
}
start_gateway
# chat TOKEN_FILE PROFILE ACTOR MODEL [TASK] [EXTRA_HEADER] [STREAM] -> "status model|content"
cat > "$temp_root/chat.py" <<'PY'
import json, sys, urllib.request, urllib.error
port, token_file, profile, actor, model, task, extra, stream = sys.argv[1:9]
headers = {'Content-Type': 'application/json'}
if token_file != '-':
    headers['Authorization'] = 'Bearer ' + open(token_file).read().strip()
if profile != '-':
    headers['X-OAOS-Profile'] = profile
if actor != '-':
    headers['X-OAOS-Actor'] = actor
if task != '-':
    headers['X-OAOS-Task-Class'] = task
if extra != '-':
    k, v = extra.split(':', 1)
    headers[k] = v
body = {'model': model, 'messages': [{'role': 'user', 'content': 'private prompt text'}]}
if stream == 'stream':
    body['stream'] = True
req = urllib.request.Request('http://127.0.0.1:%s/v1/chat/completions' % port,
                             data=json.dumps(body).encode(), headers=headers, method='POST')
try:
    with urllib.request.urlopen(req, timeout=30) as resp:
        raw = resp.read().decode()
        routed = resp.headers.get('X-OAOS-Model', '')
        if stream == 'stream':
            text = ''.join(json.loads(l[5:])['choices'][0]['delta']['content'] for l in raw.splitlines()
                           if l.startswith('data: {') and json.loads(l[5:]).get('choices'))
        else:
            text = json.loads(raw)['choices'][0]['message']['content']
        print(resp.status, routed + '|' + text)
except urllib.error.HTTPError as e:
    print(e.code, json.loads(e.read().decode())['error']['code'])
PY
chat() { python3 "$temp_root/chat.py" "$gw_port" "$1" "$2" "$3" "$4" "${5:--}" "${6:--}" "${7:--}"; }
m1="$temp_root/tokens/m1"; m2="$temp_root/tokens/m2"
calls() { [[ -f $temp_root/llm/$1.log ]] && wc -l < "$temp_root/llm/$1.log" || printf '0\n'; }
usage_rows() { super_psql -c "SELECT string_agg(u.outcome || ':' || m.model_name || ':' || u.units || ':' || u.cost_usd, ',' ORDER BY u.at, u.id) FROM company.llm_usage u JOIN company.llm_models m ON m.id = u.model_id WHERE u.request_id = '$1'"; }

# --- 3. Authentication -----------------------------------------------------------------------
[[ $(chat - p-member-1 project-member-1 company-standard) == '401 invalid_token' ]] || fail 'no token'
[[ $(chat "$m1" - project-member-1 company-standard) == '401 envelope' ]] || fail 'no profile header'
[[ $(chat "$m1" p-member-1 - company-standard) == '401 envelope' ]] || fail 'no actor header'
[[ $(chat "$m1" p-member-2 project-member-1 company-standard) == '401 invalid_token' ]] || fail 'token of another profile'
[[ $(chat "$m1" p-member-1 project-member-2 company-standard) == '403 actor_mismatch' ]] || fail 'member 2 on member 1 profile token'
[[ $(chat "$m1" p-member-1 project-ghost company-standard) == '403 unregistered_actor' ]] || fail 'unregistered actor'
[[ $(calls localfake) == 0 && $(calls paidfake) == 0 ]] || fail 'a refused request reached a provider'
printf 'PASS: gateway refuses missing/foreign tokens, missing envelope, another member and unregistered actors before any provider call\n'

# --- 4. Default, premium, fallback and billing paths ------------------------------------------
[[ $(chat "$m1" p-member-1 project-member-1 company-standard) == '200 company-standard|hello from localfake' ]] || fail 'default route'
python3 - "$temp_root/llm/localfake.log" <<'PY' || fail 'provider request is clean'
import json, sys
r = json.loads(open(sys.argv[1]).read().splitlines()[-1])
assert r['model'] == 'company-standard' and r['authorization'] is None and r['oaos_headers'] == [], r
PY
for bad in company-premium gpt-anything oaos-route-denied ''; do
  [[ $(chat "$m1" p-member-1 project-member-1 "$bad") == '403 model_not_routed' ]] || fail "model not routed: $bad"
done
[[ $(calls localfake) == 1 ]] || fail 'model mismatch reached a provider'
# G13 SKIP: the premium task falls back to the standard model in the database decision.
[[ $(chat "$m1" p-member-1 project-member-1 company-premium premium) == '403 model_not_routed' ]] || fail 'premium under G13 skip'
[[ $(chat "$m1" p-member-1 project-member-1 company-standard premium) == '200 company-standard|hello from localfake' ]] || fail 'G13 skip fallback'
[[ $(as_member "$admin_a" "SELECT company.set_llm_g13_state('selected', 'smoke')") == configured ]] || fail 'G13 selected'
rid=$(python3 -c 'import uuid; print(uuid.uuid4())')
[[ $(chat "$m1" p-member-1 project-member-1 company-premium premium "X-OAOS-Request-Id:$rid") == '200 company-premium|hello from paidfake' ]] || fail 'premium route'
python3 - "$temp_root/llm/paidfake.log" "$paid_key" <<'PY' || fail 'premium provider got the Company key only'
import json, sys
r = json.loads(open(sys.argv[1]).read().splitlines()[-1])
assert r['authorization'] == 'Bearer ' + sys.argv[2] and r['oaos_headers'] == [], r
PY
[[ $(usage_rows "$rid") == 'success:company-premium:15:0.0300' ]] || fail "premium usage and price: $(usage_rows "$rid")"
[[ $(super_psql -c "SELECT spend_usd FROM company.llm_budget_counters WHERE model_id = '$premium'") == 0.0300 ]] || fail 'budget counter'
# Sensitive work never goes to premium.
[[ $(chat "$m1" p-member-1 project-member-1 company-premium premium 'X-OAOS-Sensitivity:sensitive') == '403 sensitivity_tier' ]] || fail 'sensitive premium'
# Provider failure: one retry on the usable fallback, both attempts accounted.
printf '503' > "$temp_root/llm/paidfake.mode"
rid=$(python3 -c 'import uuid; print(uuid.uuid4())')
[[ $(chat "$m1" p-member-1 project-member-1 company-premium premium "X-OAOS-Request-Id:$rid") == '200 company-standard|hello from localfake' ]] || fail 'fallback on provider failure'
[[ $(usage_rows "$rid") == 'failure:company-premium:0:0.0000,fallback:company-standard:15:0.0000' ]] || fail "fallback accounting: $(usage_rows "$rid")"
printf '429' > "$temp_root/llm/paidfake.mode"
[[ $(chat "$m1" p-member-1 project-member-1 company-premium premium) == '200 company-standard|hello from localfake' ]] || fail 'fallback on 429'
# Streams: relayed as server-sent events; usage of a usage-billed model is requested and counted.
printf 'stream' > "$temp_root/llm/paidfake.mode"
rid=$(python3 -c 'import uuid; print(uuid.uuid4())')
[[ $(chat "$m1" p-member-1 project-member-1 company-premium premium "X-OAOS-Request-Id:$rid" stream) == '200 company-premium|hello from paidfake' ]] || fail 'stream relay'
tail -n 1 "$temp_root/llm/paidfake.log" | grep -Fq '"include_usage": true' || fail 'include_usage forced for usage billing'
for _ in $(seq 1 40); do [[ -n $(usage_rows "$rid") ]] && break; sleep 0.05; done
[[ $(usage_rows "$rid") == 'success:company-premium:30:0.0600' ]] || fail "stream usage: $(usage_rows "$rid")"
rm -f "$temp_root/llm/paidfake.mode"
# A tampered approval (approver removed behind the functions) or a reached cap: the database
# decision falls back to the standard model and the gateway refuses the premium model.
super_psql -c "SET session_replication_role = replica; UPDATE company.llm_models SET billing_approved_by = NULL WHERE id = '$premium'" >/dev/null
[[ $(chat "$m1" p-member-1 project-member-1 company-premium premium) == '403 model_not_routed' ]] || fail 'unapproved usage model'
[[ $(chat "$m1" p-member-1 project-member-1 company-standard premium) == '200 company-standard|hello from localfake' ]] || fail 'unapproved falls back'
super_psql -c "SET session_replication_role = replica; UPDATE company.llm_models SET billing_approved_by = '$admin_b' WHERE id = '$premium'" >/dev/null
super_psql -c "UPDATE company.llm_budget_counters SET spend_usd = 1 WHERE model_id = '$premium'" >/dev/null
[[ $(chat "$m1" p-member-1 project-member-1 company-premium premium) == '403 model_not_routed' ]] || fail 'cap reached'
super_psql -c "UPDATE company.llm_budget_counters SET spend_usd = 0.09 WHERE model_id = '$premium'" >/dev/null
[[ $(chat "$m1" p-member-1 project-member-1 company-premium premium) == '200 company-premium|hello from paidfake' ]] || fail 'premium after the cap check'
# No provider for the route: unavailable, no other provider tried.
printf '503' > "$temp_root/llm/localfake.mode"
[[ $(chat "$m1" p-member-1 project-member-1 company-standard) == '502 provider_unavailable' ]] || fail 'provider down without fallback'
rm -f "$temp_root/llm/localfake.mode"
! grep -rFq 'private prompt text' <(super_psql -c "SELECT metadata::text FROM company.audit_events") || fail 'prompt text in audit'
! grep -Fq -- "$paid_key" <(super_psql -c "SELECT metadata::text FROM company.audit_events") "$temp_root/gateway.log" || fail 'provider key leaked'
[[ $(super_psql -c "SELECT count(*) FROM company.audit_events WHERE action = 'llm_gateway' AND decision = 'allow' AND actor_id = '$member_1'") -ge 5 ]] || fail 'gateway audit rows'
# Revocation is immediate.
"$bin" governance revoke "$env_file" --profile p-member-2 >/dev/null
[[ $(chat "$m2" p-member-2 project-member-2 company-standard) == '401 invalid_token' ]] || fail 'revoked token'
"$bin" governance issue "$env_file" --profile p-member-2 --member project-member-2 --out "$m2" >/dev/null
printf 'PASS: default, G13 skip fallback, approved premium with key and price, sensitive refusal, provider-failure fallback (503/429), streams with usage, tampered approval and cap fall back, no prompt or key in audit\n'

# --- 5. The plugin middleware end to end: /route over the socket -> gateway -> provider --------
secret_c=$(python3 -c 'import base64,os; print(base64.b64encode(os.urandom(32)).decode("ascii"))')
socket="$HOME/.config/oaos-company/governance.sock"
env OAOS_COMPANY_CONSOLE_SECRET="$secret_c" OAOS_COMPANY_HTTPS_ORIGIN=https://e.example.test \
  OAOS_COMPANY_COOKIE_SECURE=0 OAOS_COMPANY_CONSOLE_TEST=1 PGDATABASE="$PGDATABASE" "$bin" serve > "$temp_root/app.log" 2>&1 &
app_pid=$!
for _ in $(seq 1 100); do [[ -S $socket ]] && break; sleep 0.05; done
[[ -S $socket ]] || { cat "$temp_root/app.log" >&2; fail 'service start'; }
python3 - "$repo_root/editions/company/plugins/oaos-governance/__init__.py" "$socket" "$m1" "$gw_port" <<'PY' || fail 'plugin middleware end to end'
import importlib.util, json, os, sys, types, urllib.request
plugin_path, socket_path, token_file, port = sys.argv[1:5]
session = types.ModuleType('gateway.session_context')
session.get_session_env = lambda name, default='': {'HERMES_SESSION_ACTOR_ID': 'project-member-1'}.get(name, default)
sys.modules['gateway'] = types.ModuleType('gateway')
sys.modules['gateway.session_context'] = session
os.environ.update(OAOS_GOVERNANCE_SOCKET=socket_path, OAOS_GOVERNANCE_TOKEN_FILE=token_file,
                  OAOS_GOVERNANCE_PROFILE='p-member-1', OAOS_GOVERNANCE_TASK_CLASS='premium')
spec = importlib.util.spec_from_file_location('oaos_governance', plugin_path)
plugin = importlib.util.module_from_spec(spec)
spec.loader.exec_module(plugin)
out = plugin.llm_request(request={'model': 'oaos-routed', 'messages': [{'role': 'user', 'content': 'hi'}],
                                  'extra_headers': {'X-Other': '1'}}, session_id='s1')
req = out['request']
headers = req['extra_headers']
assert req['model'] == 'company-premium', req
assert headers['X-OAOS-Profile'] == 'p-member-1' and headers['X-OAOS-Actor'] == 'project-member-1'
assert headers['X-OAOS-Task-Class'] == 'premium' and headers['X-Other'] == '1' and len(headers['X-OAOS-Request-Id']) == 36
# What the OpenAI client does with api_kwargs: extra_headers become HTTP headers, the key is the token.
send = dict(headers, **{'Content-Type': 'application/json',
                        'Authorization': 'Bearer ' + open(token_file).read().strip()})
body = {k: v for k, v in req.items() if k != 'extra_headers'}
r = urllib.request.urlopen(urllib.request.Request('http://127.0.0.1:%s/v1/chat/completions' % port,
                           data=json.dumps(body).encode(), headers=send, method='POST'), timeout=30)
assert json.loads(r.read())['choices'][0]['message']['content'] == 'hello from paidfake'
# Middleware failure (socket gone): the sentinel model, which the gateway refuses.
os.environ['OAOS_GOVERNANCE_SOCKET'] = socket_path + '.missing'
out = plugin.llm_request(request={'model': 'oaos-routed'}, session_id='s1')
assert out['request']['model'] == plugin.DENIED_MODEL and 'extra_headers' not in out['request'], out
PY
stop_app
printf 'PASS: oaos-governance llm_request -> real /route -> gateway headers -> provider; a failed route yields the refused sentinel\n'

# --- 6. Member profiles on the gateway (C19 provisioning with the gateway URL) ----------------
hermes_home="$HOME/.hermes"; mkdir -p "$hermes_home"
export OAOS_COMPANY_HERMES_HOME="$hermes_home" OAOS_COMPANY_HERMES_BIN="$temp_root/bin/hermes"
export OAOS_COMPANY_PLUGIN_DIR="$repo_root/editions/company/plugins/oaos-governance"
code=0; OAOS_COMPANY_LLM_GATEWAY_URL=http://10.0.0.1:8766/v1 "$bin" profile sync "$env_file" >/dev/null 2>&1 || code=$?
[[ $code == 1 ]] || fail 'a non-loopback gateway URL is refused'
printf 'OAOS_COMPANY_LLM_GATEWAY_URL=http://127.0.0.1:%s/v1\n' "$gw_port" >> "$env_file"
"$bin" profile provision "$env_file" --member project-member-1 > "$temp_root/prov.out" 2>&1 || { cat "$temp_root/prov.out" >&2; fail 'provision on the gateway'; }
p1="$hermes_home/profiles/oaos-project-member-1"
python3 - "$p1/mock-config.json" "$gw_port" <<'PY' || fail 'profile provider is the gateway'
import json, sys
model = json.load(open(sys.argv[1]))['model']
assert model == {'provider': 'custom', 'base_url': 'http://127.0.0.1:%s/v1' % sys.argv[2],
                 'key_env': 'OAOS_LLM_GATEWAY_KEY', 'default': 'oaos-routed'}, model
PY
token=$(< "$p1/oaos-governance.token")
grep -Fxq "OAOS_LLM_GATEWAY_KEY=$token" "$p1/.env" || fail 'gateway key is the profile token'
[[ $(grep -c '^OAOS_LLM_GATEWAY_KEY=' "$p1/.env") == 1 ]] || fail 'one gateway key'
! grep -Fq -- "$paid_key" "$p1/.env" || fail 'provider key in a profile'
"$bin" profile check "$env_file" > "$temp_root/check.out" 2>&1 || { cat "$temp_root/check.out" >&2; fail 'profile check with the gateway'; }
HERMES_HOME="$hermes_home" "$temp_root/bin/hermes" -p oaos-project-member-1 config set model.base_url https://api.example.com/v1 >/dev/null
code=0; "$bin" profile check "$env_file" > "$temp_root/check2.out" 2>&1 || code=$?
[[ $code == 1 ]] && grep -Fq '(LLM gateway provider)' "$temp_root/check2.out" || fail 'check finds a profile off the gateway'
"$bin" profile provision "$env_file" --member project-member-1 >/dev/null 2>&1 || fail 'provision repairs the provider'
"$bin" profile check "$env_file" >/dev/null 2>&1 || fail 'check after repair'
! grep -Fq -- "$token" "$temp_root/prov.out" "$temp_root/check.out" "$temp_root/check2.out" || fail 'token printed'
printf 'PASS: provisioned profiles use the gateway (custom provider, key_env = profile token), no provider key in a profile, drift detected and repaired\n'
"$bin" profile revoke "$env_file" --profile oaos-project-member-1 >/dev/null || fail 'reset'

# --- 7. C20 stage and read-back, both implementations -----------------------------------------
cat > "$temp_root/bin/systemctl" <<'MOCK'
#!/usr/bin/env bash
if [[ ${1:-} == --user ]]; then
  case ${2:-} in
    show-environment|daemon-reload|list-unit-files) exit 0 ;;
    enable|restart) printf '%s %s\n' "$2" "${3:-}${4:+ $4}" >> "$C20_CALLS"; exit 0 ;;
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
export C20_CALLS="$temp_root/c20-calls"
mkdir -p "$temp_root/c20/backup" "$temp_root/c20/key-backup" "$temp_root/c20/rollback" \
  "$HOME/.oaos-install" "$HOME/.config/systemd/user" "$HOME/.local/lib/oaos-company"
chmod 700 "$temp_root/c20/backup" "$temp_root/c20/key-backup" "$temp_root/c20/rollback"
printf 'server { listen 443 ssl; }\n' > "$temp_root/c20/vhost.conf"
export OAOS_COMPANY_USER OAOS_COMPANY_E_ID=E-c20-test OAOS_COMPANY_HTTPS_ORIGIN=https://e.example.test
OAOS_COMPANY_USER=$(id -un)
export OAOS_COMPANY_BACKUP_DIR="$temp_root/c20/backup" OAOS_COMPANY_KEY_BACKUP_DIR="$temp_root/c20/key-backup"
export OAOS_COMPANY_ROLLBACK_DIR="$temp_root/c20/rollback" OAOS_COMPANY_NGINX_VHOST="$temp_root/c20/vhost.conf"
printf 'OAOS_COMPANY_USER=%s\nOAOS_COMPANY_E_ID=%s\nPGDATABASE=%s\nPGHOST=%s\nPGUSER=%s\nOAOS_COMPANY_HTTPS_ORIGIN=%s\nOAOS_COMPANY_NGINX_VHOST=%s\nOAOS_COMPANY_BACKUP_DIR=%s\nOAOS_COMPANY_KEY_BACKUP_DIR=%s\nOAOS_COMPANY_ROLLBACK_DIR=%s\n' \
  "$OAOS_COMPANY_USER" "$OAOS_COMPANY_E_ID" "$PGDATABASE" "$PGHOST" "${PGUSER:-}" \
  "$OAOS_COMPANY_HTTPS_ORIGIN" "$OAOS_COMPANY_NGINX_VHOST" "$OAOS_COMPANY_BACKUP_DIR" \
  "$OAOS_COMPANY_KEY_BACKUP_DIR" "$OAOS_COMPANY_ROLLBACK_DIR" > "$HOME/.config/oaos-company/deployment.conf"
chmod 600 "$HOME/.config/oaos-company/deployment.conf"
unset OAOS_COMPANY_PLUGIN_DIR
export OAOS_COMPANY_LLM_GATEWAY_PORT="$gw_port"
install -m 700 "$bin" "$HOME/.local/lib/oaos-company/oaos-company"
state_file="$HOME/.oaos-install/company-state.json"
c20_state() {
  python3 - "$state_file" "$@" <<'PY'
import json, sys
path, stages = sys.argv[1], sys.argv[2:]
json.dump({'edition': 'company', 'stages': {s.split('=')[0]: {'status': (s.split('=') + ['verified'])[1]} for s in stages}},
          open(path, 'w', encoding='utf-8'))
PY
}
c20_status() {
  python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["stages"].get("c20", {}).get("status", "pending"))' "$state_file"
}
c20_round() {
  local impl=$1 code
  local -a run=(env)
  if [[ $impl == sh ]]; then run+=(OAOS_COMPANY_SHELL=1); else run+=(OAOS_COMPANY_BIN="$bin"); fi
  rm -f "$C20_CALLS" "$HOME/.config/systemd/user/oaos-company-llm.service"
  sed -i '/^OAOS_COMPANY_LLM_GATEWAY_URL=/d; /^OAOS_COMPANY_LLM_GATEWAY_PORT=/d' "$env_file"
  for p in $(super_psql -c "SELECT DISTINCT profile FROM company.member_profiles WHERE state = 'active'"); do
    "$bin" profile revoke "$env_file" --profile "$p" >/dev/null 2>&1 || fail "reset $p"
  done
  super_psql -c "SET session_replication_role = replica; DELETE FROM company.audit_events WHERE action = 'llm_gateway'" >/dev/null
  c20_state c01 c02 c03 c05 c10 c18 c16
  code=0; "${run[@]}" bash "$repo_root/editions/company/install.sh" --stage c20 > "$temp_root/c20-gate" 2>&1 || code=$?
  [[ $code == 3 ]] && grep -Fq 'C19 must be verified and C16 verified or SKIP on E.' "$temp_root/c20-gate" ||
    { cat "$temp_root/c20-gate" >&2; fail "$impl: C20 dependency gate"; }
  [[ $(c20_status) == blocked ]] || fail "$impl: blocked checkpoint"
  c20_state c01 c02 c03 c05 c10 c18 c19 c16=SKIP
  sed -i '/^OAOS_COMPANY_LLM_PAIDFAKE_BASE_URL=/d' "$env_file"
  code=0; "${run[@]}" bash "$repo_root/editions/company/install.sh" --stage c20 > "$temp_root/c20-noup" 2>&1 || code=$?
  [[ $code == 3 ]] && grep -Fq 'every routed provider needs OAOS_COMPANY_LLM_<PROVIDER>_BASE_URL' "$temp_root/c20-noup" ||
    { cat "$temp_root/c20-noup" >&2; fail "$impl: provider URL gate"; }
  printf 'OAOS_COMPANY_LLM_PAIDFAKE_BASE_URL=http://127.0.0.1:%s/v1\n' "$paid_port" >> "$env_file"
  "${run[@]}" bash "$repo_root/editions/company/install.sh" --stage c20 > "$temp_root/c20-apply" 2>&1 ||
    { cat "$temp_root/c20-apply" >&2; fail "$impl: C20 apply"; }
  grep -Fq "C20 LLM gateway on 127.0.0.1:$gw_port; 4 member profile(s) use it" "$temp_root/c20-apply" ||
    { cat "$temp_root/c20-apply" >&2; fail "$impl: C20 output"; }
  [[ $(c20_status) == applied ]] && grep -Fxq 'restart oaos-company-llm.service' "$C20_CALLS" || fail "$impl: applied with the unit"
  grep -Fxq "ExecStart=$HOME/.local/lib/oaos-company/oaos-company llm-gateway" "$HOME/.config/systemd/user/oaos-company-llm.service" &&
    grep -Fxq "OAOS_COMPANY_LLM_GATEWAY_URL=http://127.0.0.1:$gw_port/v1" "$env_file" || fail "$impl: unit and URL"
  ! grep -Fq -- "$paid_key" "$temp_root/c20-apply" || fail "$impl: key printed"
  code=0; "${run[@]}" bash "$repo_root/bootstrap/verify/company-verify.sh" --phase c20 --read-back > "$temp_root/c20-v1" 2>&1 || code=$?
  [[ $code == 2 ]] && grep -Eq '^Routed assistant LLM call +MANUAL$' "$temp_root/c20-v1" &&
    grep -Fq 'Summary: PASS=6 FAIL=0 MANUAL=1 SKIP=0' "$temp_root/c20-v1" ||
    { cat "$temp_root/c20-v1" >&2; fail "$impl: MANUAL before a routed call"; }
  [[ $(chat "$m1" p-member-1 project-member-1 company-standard) == '200 company-standard|hello from localfake' ]] || fail "$impl: routed call"
  "${run[@]}" bash "$repo_root/bootstrap/verify/company-verify.sh" --phase c20 --read-back > "$temp_root/c20-v2" 2>&1 ||
    { cat "$temp_root/c20-v2" >&2; fail "$impl: C20 read-back"; }
  grep -Fq 'Summary: PASS=7 FAIL=0 MANUAL=0 SKIP=0' "$temp_root/c20-v2" && [[ $(c20_status) == verified ]] || fail "$impl: verified checkpoint"
  # A usage model without its consumed approval (written behind the functions; the approvals
  # table itself refuses an approver equal to the requester) fails the billing row.
  approval_id=$(super_psql -c "SELECT billing_approval_id FROM company.llm_models WHERE id = '$premium'")
  super_psql -c "SET session_replication_role = replica; UPDATE company.llm_models SET billing_approval_id = NULL WHERE id = '$premium'" >/dev/null
  code=0; "${run[@]}" bash "$repo_root/bootstrap/verify/company-verify.sh" --phase c20 --read-back > "$temp_root/c20-v3" 2>&1 || code=$?
  super_psql -c "SET session_replication_role = replica; UPDATE company.llm_models SET billing_approval_id = '$approval_id' WHERE id = '$premium'" >/dev/null
  [[ $code == 1 ]] && grep -Eq '^Usage billing approved +FAIL$' "$temp_root/c20-v3" || { cat "$temp_root/c20-v3" >&2; fail "$impl: billing boundary row"; }
  # The gateway gone: health and token rows fail.
  stop_gateway
  code=0; "${run[@]}" bash "$repo_root/bootstrap/verify/company-verify.sh" --phase c20 --read-back > "$temp_root/c20-v4" 2>&1 || code=$?
  [[ $code == 1 ]] && grep -Eq '^Gateway health on loopback +FAIL$' "$temp_root/c20-v4" || { cat "$temp_root/c20-v4" >&2; fail "$impl: gateway down"; }
  code=0; "${run[@]}" bash "$repo_root/editions/company/install.sh" --stage c20 > "$temp_root/c20-down" 2>&1 || code=$?
  [[ $code == 1 && $(c20_status) == failed ]] && grep -Fq 'C20 LLM gateway is not answering on loopback.' "$temp_root/c20-down" ||
    { cat "$temp_root/c20-down" >&2; fail "$impl: failed checkpoint"; }
  start_gateway
  [[ -n $(find "$HOME/.oaos-install/evidence" -name 'company-c20-*.json') ]] || fail "$impl: C20 evidence JSON"
  printf 'PASS: C20 stage and read-back (%s): gates, apply, unit, MANUAL, routed call PASS, billing boundary, gateway down\n' "$impl"
}
c20_impls=(sh bin)
for impl in "${c20_impls[@]}"; do c20_round "$impl"; done
