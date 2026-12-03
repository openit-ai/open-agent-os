#!/usr/bin/env bash
# SPDX-License-Identifier: BUSL-1.1
# Company edition: see LICENSE-COMPANY at the repository root.
# ADR 0001 R5 smoke (docs/spec/company-service.md §14): migration 028 and its SQL contract (and
# a regression), the console OAuth consent flow against a local fake provider (session-bound
# HMAC state, PKCE, code exchange, user info round trip, Workspace domain, the member's own
# AES-GCM Vault row and delegation, integration/external_roundtrip, replay, cross-session,
# expiry, subject already bound, SameSite relay), the profile sync renewing an expiring access
# token with the Vault refresh token, and /company/slack/events (signature, replay window,
# url_verification, routing, dedup, denial, Hermes generic-V2 forward, retry after a failed
# forward, member without profile). Real Google/Microsoft/Slack are V3 (not here).
# Run with: SMOKE_OAOS_COMPANY_BIN=target/release/oaos-company \
#   pg_virtualenv bash -e -o pipefail bootstrap/tests/company-oauth-slack-smoke.sh
set -Eeuo pipefail
repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
[[ -n ${PGPORT:-} ]] || { printf 'Temporary PostgreSQL (pg_virtualenv) is required.\n' >&2; exit 3; }
bin=${SMOKE_OAOS_COMPANY_BIN:-$repo_root/target/release/oaos-company}
[[ -x $bin ]] || { printf 'BLOCKED: build oaos-company or set SMOKE_OAOS_COMPANY_BIN.\n' >&2; exit 3; }
python3 -c 'import cryptography' 2>/dev/null || { printf 'BLOCKED: python3-cryptography is required.\n' >&2; exit 3; }
temp_root=$(mktemp -d)
app_pid='' fake_pid=''
stop_app() { if [[ -n $app_pid ]]; then kill "$app_pid" 2>/dev/null || true; wait "$app_pid" 2>/dev/null || true; app_pid=''; fi; }
cleanup() { stop_app; [[ -z $fake_pid ]] || kill "$fake_pid" 2>/dev/null || true; rm -rf -- "$temp_root"; }
trap cleanup EXIT
fail() { printf 'FAIL: %s\n' "$1" >&2; exit 1; }

mkdir -p "$temp_root/home/.config/oaos-company" "$temp_root/bin" "$temp_root/fake"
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

# --- 1. Migration 028, definers, SQL contract and a regression --------------------------------
super_psql -c 'CREATE ROLE r5_runtime NOSUPERUSER NOBYPASSRLS' >/dev/null
super_psql -c "GRANT CREATE ON DATABASE \"$PGDATABASE\" TO r5_runtime" >/dev/null
export PGOPTIONS='-c role=r5_runtime'
OAOS_COMPANY_DB_OWNER=oaos_company_owner bash "$repo_root/editions/company/lib/migrate.sh" --through 12 \
  > "$temp_root/migrate.log" 2>&1 || { cat "$temp_root/migrate.log" >&2; fail 'migrations'; }
[[ $(psql_rt -c 'SELECT count(*) FROM company.schema_migrations WHERE version = 28') == 1 ]] || fail 'migration 028 recorded'
[[ $(super_psql -c "SELECT count(*) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE n.nspname = 'company' AND p.prosecdef AND (p.proname LIKE 'runtime\\_oauth\\_%' OR p.proname LIKE 'runtime\\_slack\\_%') AND p.proowner = 'oaos_company_definer'::regrole") == 5 ]] ||
  fail 'R5 definer functions belong to oaos_company_definer'
readback="$repo_root/editions/company/readback/integration-runtime-readback.sql"
psql_rt -f "$readback" > "$temp_root/readback.log" 2>&1 || { cat "$temp_root/readback.log" >&2; fail 'R5 SQL contract'; }
super_psql -c 'GRANT SELECT ON company.oauth_states TO oaos_company_runtime' >/dev/null
if psql_rt -f "$readback" >/dev/null 2>&1; then fail 'contract must fail when the runtime can read OAuth states'; fi
super_psql -c 'REVOKE SELECT ON company.oauth_states FROM oaos_company_runtime' >/dev/null
printf 'PASS: migration 028 (OAuth states, Slack events, runtime definers) and its SQL contract with a regression\n'

# --- 2. Fixture: G11 Google Workspace and G12 Slack selected, two members ----------------------
psql_rt -c "SELECT decision FROM company.console_start_setup('company', 'project-admin-a', repeat('1', 64), interval '10 minutes')" >/dev/null
org=$(super_psql -c "SELECT id FROM company.organizations WHERE slug = 'company'")
[[ $(psql_rt -c "SELECT decision FROM company.console_confirm_admin('$org', 'project-admin-a', repeat('1', 64))") == admin_created ]] || fail 'administrator'
admin_a=$(super_psql -c "SELECT id FROM company.members WHERE project_user_id = 'project-admin-a'")
as_member "$admin_a" "SELECT decision FROM company.console_add_member('$org', '$admin_a', 'project-member-1');
  SELECT decision FROM company.console_add_member('$org', '$admin_a', 'project-member-2');
  SELECT decision FROM company.console_complete_setup('$org', '$admin_a');" >/dev/null || fail 'G10 fixture'
member_1=$(super_psql -c "SELECT id FROM company.members WHERE project_user_id = 'project-member-1'")
member_2=$(super_psql -c "SELECT id FROM company.members WHERE project_user_id = 'project-member-2'")
for m in "$admin_a" "$member_1" "$member_2"; do
  [[ $(as_member "$m" 'SELECT decision FROM company.register_personal_assistant()') == created ]] || fail 'assistant'
done
origin=https://e.example.test
[[ $(as_member "$admin_a" "SELECT company.set_integration_state('google_workspace', 'selected', 'smoke')") == configured ]] || fail 'G11'
[[ $(as_member "$admin_a" "SELECT decision FROM company.configure_integration_app('google_workspace', 'example.test', NULL, '$origin/company/oauth/callback', ARRAY['https://www.googleapis.com/auth/gmail.readonly'])") == configured ]] || fail 'G11 app'
[[ $(as_member "$admin_a" "SELECT company.set_integration_state('slack', 'selected', 'smoke')") == configured ]] || fail 'G12'
[[ $(as_member "$admin_a" "SELECT decision FROM company.configure_integration_app('slack', 'T0SMOKE', NULL, NULL, '{}'::text[])") == configured ]] || fail 'G12 app'
[[ $(as_member "$admin_a" "SELECT decision FROM company.bind_external_account('$member_1', 'slack', 'T0SMOKE', 'U111')") == created ]] || fail 'slack account 1'
[[ $(as_member "$admin_a" "SELECT decision FROM company.bind_external_account('$member_2', 'slack', 'T0SMOKE', 'U222')") == created ]] || fail 'slack account 2'

# --- 3. Console with the fake provider and the fake Hermes webhook ---------------------------
export HOME="$temp_root/home"
env_file="$HOME/.config/oaos-company/.env"
fake_port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()')
client_secret="gws-secret-$(python3 -c 'import secrets; print(secrets.token_hex(12))')"
signing="slack-signing-$(python3 -c 'import secrets; print(secrets.token_hex(12))')"
forward_secret="hermes-route-$(python3 -c 'import secrets; print(secrets.token_hex(12))')"
console_secret=$(python3 -c 'import base64,os; print(base64.b64encode(os.urandom(32)).decode("ascii"))')
cat > "$env_file" <<EOF
PGDATABASE=$PGDATABASE
OAOS_COMPANY_ORG_SLUG=company
OAOS_COMPANY_CONSOLE_SECRET=$console_secret
OAOS_COMPANY_HTTPS_ORIGIN=$origin
GOOGLE_WORKSPACE_CLIENT_ID=gws-client
GOOGLE_WORKSPACE_CLIENT_SECRET=$client_secret
OAOS_COMPANY_OAUTH_GOOGLE_WORKSPACE_AUTHORIZE_URL=http://127.0.0.1:$fake_port/authorize
OAOS_COMPANY_OAUTH_GOOGLE_WORKSPACE_TOKEN_URL=http://127.0.0.1:$fake_port/token
OAOS_COMPANY_OAUTH_GOOGLE_WORKSPACE_USERINFO_URL=http://127.0.0.1:$fake_port/userinfo
SLACK_SIGNING_SECRET=$signing
OAOS_COMPANY_SLACK_FORWARD_URL=http://127.0.0.1:$fake_port/p/{profile}/webhooks/oaos-slack
OAOS_COMPANY_SLACK_FORWARD_SECRET=$forward_secret
EOF
chmod 600 "$env_file"
"$bin" vault ensure-key "$env_file" >/dev/null || fail 'vault key'
python3 "$repo_root/bootstrap/tests/fixtures/fake_oauth_hermes.py" "$fake_port" "$temp_root/fake" gws-client "$client_secret" "$forward_secret" &
fake_pid=$!
start_app() {
  local -a settings=()
  local line
  while IFS= read -r line; do [[ -n $line ]] && settings+=("$line"); done < "$env_file"
  env "${settings[@]}" OAOS_COMPANY_COOKIE_SECURE=0 OAOS_COMPANY_CONSOLE_TEST=1 "$bin" serve > "$temp_root/app.log" 2>&1 &
  app_pid=$!
  for _ in $(seq 1 100); do
    [[ $(curl --silent --max-time 1 http://127.0.0.1:8765/company/health 2>/dev/null || true) == ok ]] && return 0
    sleep 0.05
  done
  cat "$temp_root/app.log" >&2
  fail 'console start'
}
start_app
for _ in $(seq 1 100); do curl --silent --max-time 1 "http://127.0.0.1:$fake_port/x" >/dev/null 2>&1 && break; sleep 0.05; done
session_cookie() {
  local member=$1 token csrf
  token=$(python3 -c 'import secrets; print(secrets.token_urlsafe(32))')
  csrf=$(python3 -c 'import base64,hashlib,hmac,sys; print(hmac.new(base64.b64decode(sys.argv[1]), b"csrf:" + sys.argv[2].encode(), hashlib.sha256).hexdigest())' "$console_secret" "$token")
  super_psql -c "SELECT set_config('company.org_id', '$org', false), set_config('company.member_id', '$member', false)" \
    -c "INSERT INTO company.console_sessions(org_id, member_id, token_hash, csrf_hash, expires_at) VALUES ('$org', '$member', encode(sha256(convert_to('$token', 'UTF8')), 'hex'), encode(sha256(convert_to('$csrf', 'UTF8')), 'hex'), now() + interval '1 hour')" >/dev/null
  printf '%s' "$token"
}
s1=$(session_cookie "$member_1")
s2=$(session_cookie "$member_2")
base=http://127.0.0.1:8765
# start COOKIE PROVIDER -> "status location"
start() { curl --silent --output /dev/null --write-out '%{http_code} %{redirect_url}' ${1:+-b "oaos_company_session=$1"} "$base/company/oauth/start?provider=$2"; }
param() { python3 -c 'import sys; from urllib.parse import urlsplit, parse_qs; print(parse_qs(urlsplit(sys.argv[1]).query).get(sys.argv[2], [""])[0])' "$1" "$2"; }
# consent LOCATION SUB HD [EXPIRES_IN]: the provider's consent screen -> a code for this challenge
consent() {
  local code
  code="code-$(python3 -c 'import secrets; print(secrets.token_hex(8))')"
  curl --silent --output /dev/null -H 'Content-Type: application/json' \
    --data "{\"code\":\"$code\",\"challenge\":\"$(param "$1" code_challenge)\",\"sub\":\"$2\",\"hd\":\"$3\",\"expires_in\":${4:-3599}}" \
    "http://127.0.0.1:$fake_port/admin/code"
  printf '%s' "$code"
}
callback() {  # COOKIE QUERY -> status
  curl --silent --output "$temp_root/callback.html" --dump-header "$temp_root/callback.headers" \
    --write-out '%{http_code}' ${1:+-b "oaos_company_session=$1"} "$base/company/oauth/callback?$2"
}
urlq() { python3 -c 'import sys; from urllib.parse import quote; print(quote(sys.argv[1], safe=""))' "$1"; }

# --- 4. OAuth consent ---------------------------------------------------------------------------
[[ $(start '' google_workspace) == "303 $base/company/login" ]] || fail 'no session -> login'
[[ $(start "$s1" microsoft_365 | cut -d' ' -f1) == 409 ]] || fail 'suite not selected'
[[ $(start "$s1" slack | cut -d' ' -f1) == 400 ]] || fail 'not an OAuth suite'
read -r code location <<< "$(start "$s1" google_workspace)"
[[ $code == 303 && $location == "http://127.0.0.1:$fake_port/authorize?"* ]] || fail "consent redirect: $code $location"
[[ $(param "$location" redirect_uri) == "$origin/company/oauth/callback" && $(param "$location" client_id) == gws-client &&
   $(param "$location" code_challenge_method) == S256 && $(param "$location" access_type) == offline ]] || fail 'consent parameters'
[[ $(param "$location" scope) == 'https://www.googleapis.com/auth/gmail.readonly openid email' ]] || fail 'consent scopes'
state=$(param "$location" state)
nonce=${state%%.*}
[[ $(super_psql -c "SELECT count(*) FROM company.oauth_states WHERE member_id = '$member_1' AND consumed_at IS NULL AND state_hash = encode(sha256(convert_to('$nonce', 'UTF8')), 'hex')") == 1 ]] || fail 'state stored as a hash'
[[ $(super_psql -c "SELECT count(*) FROM company.oauth_states WHERE state_hash = '$nonce'") == 0 ]] || fail 'nonce stored in clear'
! grep -Fq -- "$client_secret" <<< "$location" || fail 'client secret in the consent URL'
# Another member's session, a tampered or expired state: refused (and nothing consumed).
code1=$(consent "$location" 1000001 example.test)
[[ $(callback "$s2" "code=$code1&state=$(urlq "$state")") == 400 ]] || fail 'state of another session'
[[ $(callback "$s1" "code=$code1&state=$(urlq "${state%?}x")") == 400 ]] || fail 'tampered state'
expired=$(python3 -c '
import hashlib, hmac, base64, sys, time
secret, nonce, token = base64.b64decode(sys.argv[1]), sys.argv[2], sys.argv[3]
exp = int(time.time()) - 1
mac = hmac.new(secret, ("oauth-state|%s|%d|g|%s" % (nonce, exp, hashlib.sha256(token.encode()).hexdigest())).encode(), hashlib.sha256).hexdigest()
print("%s.%d.g.%s" % (nonce, exp, mac))' "$console_secret" "$nonce" "$s1")
[[ $(callback "$s1" "code=$code1&state=$(urlq "$expired")") == 400 ]] || fail 'expired state'
# SameSite=Strict: the provider redirect carries no cookie; one same-site step resumes it.
[[ $(callback '' "code=$code1&state=$(urlq "$state")") == 200 ]] && grep -qi '^Refresh: 0;url=.*resume=1' "$temp_root/callback.headers" || fail 'cookie-less relay page'
[[ $(callback '' "code=$code1&state=$(urlq "$state")&resume=1") == 303 ]] && grep -qi "^Location: /company/login" "$temp_root/callback.headers" || fail 'no session after resume'
# The real round trip.
[[ $(callback "$s1" "code=$code1&state=$(urlq "$state")") == 303 ]] && grep -qi '^Location: /company/console' "$temp_root/callback.headers" ||
  { cat "$temp_root/callback.html" >&2; fail 'callback stores the delegation'; }
grep -Fq '"grant_type": "authorization_code"' "$temp_root/fake/calls.log" && grep -Fq '"pkce_ok": true' "$temp_root/fake/calls.log" &&
  grep -Fq '"known_token": true' "$temp_root/fake/calls.log" || fail 'code exchange with PKCE and user info round trip'
[[ $(callback "$s1" "code=$code1&state=$(urlq "$state")") == 400 ]] || fail 'replayed callback'
[[ $(super_psql -c "SELECT d.subject_id || '|' || d.workspace_id || '|' || d.state || '|' || s.state || '|' || s.owner_id FROM company.integration_delegations d JOIN company.secrets s ON s.id = d.secret_id WHERE d.member_id = '$member_1'") == "1000001|example.test|active|active|$member_1" ]] || fail 'delegation bound to the member Vault row'
[[ $(super_psql -c "SELECT count(*) FROM company.audit_events WHERE event_type = 'integration' AND action = 'external_roundtrip' AND resource_ref = 'google_workspace' AND decision = 'allow' AND actor_id = '$member_1'") == 1 ]] || fail 'round-trip audit (C13 evidence)'
issued=$(tail -n 1 "$temp_root/fake/issued.log")
access=$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["access"])' "$issued")
refresh_tok=$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["refresh"])' "$issued")
! super_psql -c "SELECT metadata::text FROM company.audit_events" | grep -Fq -e "$access" -e "$refresh_tok" -e "$code1" || fail 'token or code in audit'
! grep -Fq -e "$access" -e "$refresh_tok" -e "$client_secret" "$temp_root/app.log" "$temp_root/callback.html" || fail 'token in output'
# The Vault row opens only with member 1's binding and holds what the profile sync needs.
super_psql -c "SELECT encode(ciphertext, 'base64') || '|' || encode(nonce, 'base64') || '|' || key_version FROM company.secrets WHERE owner_id = '$member_1' AND state = 'active'" | tr -d '\n' > "$temp_root/envelope"
python3 - "$repo_root/editions/company/app" "$env_file" "$org" "$member_1" "$member_2" "$temp_root/envelope" "$access" "$refresh_tok" <<'PY' || fail 'Vault row binding'
import base64, json, sys
sys.path.insert(0, sys.argv[1])
import vault
env, org, m1, m2, path, access, refresh = sys.argv[2:9]
ct, nonce, version = open(path).read().split('|')
current, keys = vault.load_store(env)
plain = json.loads(vault.open_envelope(base64.b64decode(ct), base64.b64decode(nonce), keys[int(version)],
                                       org, m1, 'google_workspace', 'oauth_delegation', int(version)))
assert plain['access_token'] == access and plain['refresh_token'] == refresh and plain['expires_at'] > 0, plain
try:
    vault.open_envelope(base64.b64decode(ct), base64.b64decode(nonce), keys[int(version)],
                        org, m2, 'google_workspace', 'oauth_delegation', int(version))
except Exception:
    pass
else:
    raise SystemExit('opened with another member binding')
PY
printf 'PASS: OAuth consent: session-bound HMAC state, PKCE exchange, user info round trip, owner-bound Vault row and delegation, C13 evidence; replay, other session, tampering, expiry refused; SameSite relay\n'
# Workspace domain and a subject already bound to another member.
read -r code location <<< "$(start "$s2" google_workspace)"
code2=$(consent "$location" 2000002 personal.example)
[[ $(callback "$s2" "code=$code2&state=$(urlq "$(param "$location" state)")") == 403 ]] || fail 'other Workspace domain'
read -r code location <<< "$(start "$s2" google_workspace)"
code3=$(consent "$location" 1000001 example.test)
[[ $(callback "$s2" "code=$code3&state=$(urlq "$(param "$location" state)")") == 409 ]] || fail 'subject bound to another member'
[[ $(super_psql -c "SELECT count(*) FROM company.secrets WHERE owner_id = '$member_2' AND state = 'active'") == 0 ]] || fail 'refused consent leaves no live credential'
[[ $(super_psql -c "SELECT string_agg(reason_code, ',' ORDER BY at) FROM company.audit_events WHERE action = 'oauth_failed' AND actor_id = '$member_2'") == 'workspace_mismatch,duplicate' ]] || fail 'refused consents audited'
read -r code location <<< "$(start "$s2" google_workspace)"
[[ $(callback "$s2" "error=access_denied&state=$(urlq "$(param "$location" state)")") == 400 ]] || fail 'consent cancelled'
printf 'PASS: Workspace domain enforced, one subject per member, cancelled consent; refusals audited without a credential\n'

# --- 5. Profile sync renews an expiring access token (refresh token stays in the Vault) --------
hermes_home="$HOME/.hermes"; mkdir -p "$hermes_home"
export OAOS_COMPANY_HERMES_HOME="$hermes_home" OAOS_COMPANY_HERMES_BIN="$temp_root/bin/hermes"
export OAOS_COMPANY_PLUGIN_DIR="$repo_root/editions/company/plugins/oaos-governance"
read -r code location <<< "$(start "$s1" google_workspace)"
code4=$(consent "$location" 1000001 example.test 30)
[[ $(callback "$s1" "code=$code4&state=$(urlq "$(param "$location" state)")") == 303 ]] || fail 're-consent with a short-lived token'
short=$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["access"])' "$(tail -n 1 "$temp_root/fake/issued.log")")
generation=$(super_psql -c "SELECT generation FROM company.secrets WHERE owner_id = '$member_1' AND state = 'active'")
"$bin" profile provision "$env_file" --member project-member-1 > "$temp_root/prov.out" 2>&1 || { cat "$temp_root/prov.out" >&2; fail 'provision'; }
renewed=$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["access"])' "$(tail -n 1 "$temp_root/fake/issued.log")")
[[ $renewed != "$short" ]] || fail 'no renewal happened'
grep -Fq '"grant_type": "refresh_token"' "$temp_root/fake/calls.log" || fail 'refresh grant'
p1env="$hermes_home/profiles/oaos-project-member-1/.env"
grep -Fxq "OAOS_CRED_GOOGLE_WORKSPACE_ACCESS_TOKEN=$renewed" "$p1env" || fail 'renewed token in the profile'
! grep -Fq "$short" "$p1env" || fail 'expiring token exported'
! grep -Fq '1//' "$p1env" || fail 'refresh token left the Vault'
[[ $(super_psql -c "SELECT generation FROM company.secrets WHERE owner_id = '$member_1' AND state = 'active'") -gt $generation ]] || fail 'Vault row rotated'
"$bin" profile check "$env_file" >/dev/null 2>&1 || fail 'profile check after renewal'
printf 'PASS: profile sync renews an expiring access token with the Vault refresh token and rotates the row; the profile gets only the new short-lived token\n'

# --- 6. Slack events ----------------------------------------------------------------------------
# slack BODY [TIMESTAMP] [SECRET] -> "status body"
slack() {
  local stamp=${2:-$(date +%s)} secret=${3:-$signing} sig
  sig="v0=$(printf 'v0:%s:%s' "$stamp" "$1" | python3 -c 'import hashlib,hmac,sys; print(hmac.new(sys.argv[1].encode(), sys.stdin.buffer.read(), hashlib.sha256).hexdigest())' "$secret")"
  curl --silent --write-out ' %{http_code}' -H 'Content-Type: application/json' \
    -H "X-Slack-Request-Timestamp: $stamp" -H "X-Slack-Signature: $sig" --data-binary "$1" "$base/company/slack/events"
}
status() { printf '%s' "${1##* }"; }
event() { printf '{"type":"event_callback","team_id":"%s","event_id":"%s","event":{"type":"message","user":"%s","text":"private slack text"}}' "$1" "$2" "$3"; }
out=$(slack '{"type":"url_verification","challenge":"abc123"}')
[[ $out == '{"challenge":"abc123"}'$'\n'' 200' ]] || fail "url_verification: $out"
[[ $(status "$(slack '{"type":"url_verification","challenge":"abc123"}' "" wrong-secret)") == 401 ]] || fail 'bad signature'
[[ $(status "$(slack '{"type":"url_verification","challenge":"abc123"}' "$(( $(date +%s) - 400 ))")") == 401 ]] || fail 'stale timestamp'
[[ $(curl --silent --output /dev/null --write-out '%{http_code}' -H 'Content-Type: application/json' --data '{}' "$base/company/slack/events") == 401 ]] || fail 'unsigned'
calls_before=$(grep -c '/webhooks/' "$temp_root/fake/calls.log" || true)
out=$(slack "$(event T0SMOKE Ev001 U111)")
[[ $(status "$out") == 200 && $out == *'"forwarded":true'* ]] || fail "routed event: $out"
python3 - "$temp_root/fake/calls.log" <<'PY' || fail 'forward to the member profile with a Hermes V2 signature'
import json, sys
calls = [json.loads(l) for l in open(sys.argv[1]) if '/webhooks/' in l]
c = calls[-1]
assert c['path'] == '/p/oaos-project-member-1/webhooks/oaos-slack' and c['signature_ok'] and c['request_id'] == 'Ev001', c
assert c['body']['oaos'] == {'actor': 'project-member-1', 'profile': 'oaos-project-member-1', 'event_id': 'Ev001', 'team_id': 'T0SMOKE'}, c
assert c['body']['slack']['type'] == 'message'
PY
out=$(slack "$(event T0SMOKE Ev001 U111)")
[[ $(status "$out") == 200 && $out == *'"duplicate":true'* ]] || fail 'duplicate event'
[[ $(grep -c '/webhooks/' "$temp_root/fake/calls.log") == $((calls_before + 1)) ]] || fail 'duplicate not forwarded again'
out=$(slack "$(event T0SMOKE Ev002 U999)")
[[ $(status "$out") == 200 && $out == *'"reason":"unregistered"'* ]] || fail "unknown sender: $out"
out=$(slack "$(event TOTHER Ev003 U111)")
[[ $out == *'"reason":"workspace"'* ]] || fail 'other workspace'
# A failed forward asks Slack to retry; the retry is delivered.
printf '500' > "$temp_root/fake/hermes.status"
[[ $(status "$(slack "$(event T0SMOKE Ev004 U111)")") == 503 ]] || fail 'failed forward -> 503'
[[ $(super_psql -c "SELECT state FROM company.slack_events WHERE event_id = 'Ev004'") == forward_failed ]] || fail 'forward_failed state'
rm -f "$temp_root/fake/hermes.status"
out=$(slack "$(event T0SMOKE Ev004 U111)")
[[ $out == *'"forwarded":true'* ]] || fail "retry delivered: $out"
# Member 2 has no live profile: acknowledged, not forwarded, no retry requested.
out=$(slack "$(event T0SMOKE Ev005 U222)")
[[ $(status "$out") == 200 && $out == *'"reason":"no_profile"'* ]] || fail "member without profile: $out"
[[ $(super_psql -c "SELECT count(*) FROM company.audit_events WHERE event_type = 'integration' AND action = 'external_roundtrip' AND resource_ref = 'slack' AND decision = 'allow'") == 4 ]] || fail 'Slack round-trip audit (C11 evidence)'
[[ $(super_psql -c "SELECT count(*) FROM company.audit_events WHERE action = 'slack_event_denied'") == 2 ]] || fail 'denied events audited'
! super_psql -c "SELECT metadata::text FROM company.audit_events" | grep -Fq 'private slack text' || fail 'message text in audit'
# The C11/C13 read-back counts these rows (adapters.sh company_adapters_roundtrip_count).
for provider in slack google_workspace; do
  [[ $(super_psql -c "SELECT count(*) FROM company.audit_events WHERE org_id = '$org' AND event_type = 'integration' AND action = 'external_roundtrip' AND resource_ref = '$provider' AND decision = 'allow'") -ge 1 ]] ||
    fail "$provider round-trip evidence"
done
printf 'PASS: Slack events: signature and 300 s window, url_verification, routing to the member profile with a Hermes V2 signature, dedup, unknown sender and workspace denied, failed forward retried, member without profile acknowledged; C11 evidence\n'
stop_app
