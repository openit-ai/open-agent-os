#!/usr/bin/env bash
# SPDX-License-Identifier: BUSL-1.1
# Company edition: see LICENSE-COMPANY at the repository root.
# ADR 0001 R3 member profile smoke (docs/spec/company-service.md §12, company-stages.md C19):
#   migration 027 through the owner path, the C19 read-back SQL as the runtime role (and its
#   regression), `oaos-company profile provision|sync|check|revoke` against a mock Hermes CLI
#   (profile create, config get/set, plugins enable — the commands the binary calls), the
#   member's own short-lived access tokens from AES-GCM Vault rows in the profile .env, the
#   cross-member read-back (files, API actor binding, the plugin under a multiplexed profile
#   scope), expiry, tampering, member suspension and revocation, and the C19 stage and read-back
#   on both implementations.
# Run with: SMOKE_OAOS_COMPANY_BIN=target/release/oaos-company \
#   pg_virtualenv bash -e -o pipefail bootstrap/tests/company-c19-smoke.sh
set -Eeuo pipefail
repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
[[ -n ${PGPORT:-} ]] || { printf 'Temporary PostgreSQL (pg_virtualenv) is required.\n' >&2; exit 3; }
bin=${SMOKE_OAOS_COMPANY_BIN:-$repo_root/target/release/oaos-company}
[[ -x $bin ]] || { printf 'BLOCKED: build oaos-company or set SMOKE_OAOS_COMPANY_BIN.\n' >&2; exit 3; }
python3 -c 'import cryptography' 2>/dev/null || { printf 'BLOCKED: python3-cryptography is required.\n' >&2; exit 3; }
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

mkdir -p "$temp_root/home/.config/oaos-company" "$temp_root/bin"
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
# Mock Hermes CLI: the commands oaos-company calls, with the documented effects on HERMES_HOME
# (profiles/<name>/, the default profile's config, plugins.enabled). Calls are logged.
cat > "$temp_root/bin/hermes" <<'MOCK'
#!/usr/bin/env python3
import json, os, re, sys
home = os.environ['HERMES_HOME']
args = sys.argv[1:]
with open(os.path.join(home, 'calls.log'), 'a') as log:
    log.write(' '.join(a if not a.startswith('[') else '<json>' for a in args) + '\n')
if os.environ.get('MOCK_HERMES_FAIL') and os.environ['MOCK_HERMES_FAIL'] in ' '.join(args):
    sys.exit(1)
profile = None
if args[:1] == ['-p']:
    profile, args = args[1], args[2:]
root = home if profile in (None, 'default') else os.path.join(home, 'profiles', profile)
config = os.path.join(root, 'mock-config.json')
def load():
    return json.load(open(config)) if os.path.exists(config) else {}
def walk(data, key):
    for part in key.split('.'):
        if not isinstance(data, dict):
            return None
        data = data.get(part)
    return data
if args[:2] == ['profile', 'create']:
    name = args[2]
    assert re.fullmatch(r'[a-z0-9][a-z0-9_-]{0,63}', name) and '--no-credentials' in args
    path = os.path.join(home, 'profiles', name)
    os.makedirs(path, mode=0o775)
    os.chmod(path, 0o775)
    fd = os.open(os.path.join(path, '.env'), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    os.write(fd, b'# Hermes profile environment\nHERMES_LANGUAGE=ko\n')
    os.close(fd)
elif args[:2] == ['config', 'get']:
    print('hermes: noise before the value', file=sys.stderr)
    print(json.dumps(walk(load(), args[2]) if walk(load(), args[2]) is not None else ([] if args[2].endswith('routes') else None)))
elif args[:2] == ['config', 'set']:
    data = load()
    node = data
    parts = args[2].split('.')
    for part in parts[:-1]:
        node = node.setdefault(part, {})
    value = args[3]
    node[parts[-1]] = json.loads(value) if value[:1] in '[{' else (value == 'true' if value in ('true', 'false') else value)
    json.dump(data, open(config, 'w'))
elif args[:2] == ['plugins', 'enable']:
    assert profile and os.path.isdir(os.path.join(root, 'plugins', args[2]))
    data = load()
    enabled = data.setdefault('plugins', {}).setdefault('enabled', [])
    if args[2] not in enabled:
        enabled.append(args[2])
    json.dump(data, open(config, 'w'))
else:
    sys.exit(2)
MOCK
chmod 700 "$temp_root/bin/"*
export PATH="$temp_root/bin:$PATH" OAOS_NO_LOG_FILE=1 OAOS_BIN_OFFLINE=1 PYTHONDONTWRITEBYTECODE=1
export PGHOST=localhost PGHOSTADDR=127.0.0.1 OAOS_COMPANY_PG_SOCKET_DIR=/tmp
super_psql() { env -u PGOPTIONS psql -X -q -A -t -v ON_ERROR_STOP=1 "$@"; }
psql_rt() { psql -X -q -A -t -v ON_ERROR_STOP=1 "$@"; }
# as_member MEMBER SQL: SQL as the runtime role in that member's session; prints only its rows.
as_member() {
  psql_rt -c "DO \$\$BEGIN PERFORM set_config('company.org_id', '$org', false);
    PERFORM set_config('company.member_id', '$1', false); END\$\$" -c "$2"
}

# --- 1. Migration 027 on the owner path; definers handed over -------------------------------
super_psql -c 'CREATE ROLE c19_runtime NOSUPERUSER NOBYPASSRLS' >/dev/null
super_psql -c "GRANT CREATE ON DATABASE \"$PGDATABASE\" TO c19_runtime" >/dev/null
export PGOPTIONS='-c role=c19_runtime'
OAOS_COMPANY_DB_OWNER=oaos_company_owner bash "$repo_root/editions/company/lib/migrate.sh" --through 12 \
  > "$temp_root/migrate.log" 2>&1 || { cat "$temp_root/migrate.log" >&2; fail 'migrations through 12 with amendments'; }
[[ $(psql_rt -c 'SELECT count(*) FROM company.schema_migrations WHERE version = 27') == 1 ]] || fail 'migration 027 recorded'
[[ $(super_psql -c "SELECT count(*) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE n.nspname = 'company' AND p.prosecdef AND p.proname LIKE 'runtime\\_profile\\_%' AND p.proowner = 'oaos_company_definer'::regrole") == 6 ]] ||
  fail 'runtime_profile definer functions belong to oaos_company_definer'
printf 'PASS: migration 027 applied through the owner path; runtime_profile definers handed over\n'

# --- 2. C19 read-back SQL and its regression --------------------------------------------------
psql_rt -f "$repo_root/editions/company/readback/c19-readback.sql" > "$temp_root/readback.log" 2>&1 ||
  { cat "$temp_root/readback.log" >&2; fail 'C19 read-back SQL'; }
super_psql -c 'GRANT INSERT ON company.member_profiles TO oaos_company_runtime' >/dev/null
if psql_rt -f "$repo_root/editions/company/readback/c19-readback.sql" >/dev/null 2>&1; then
  fail 'read-back must fail when the runtime can write member profiles'
fi
super_psql -c 'REVOKE INSERT ON company.member_profiles FROM oaos_company_runtime' >/dev/null
super_psql -c 'DROP TRIGGER members_c19_revoke_profiles ON company.members' >/dev/null
if psql_rt -f "$repo_root/editions/company/readback/c19-readback.sql" >/dev/null 2>&1; then
  fail 'read-back must fail when member suspension no longer revokes profiles'
fi
super_psql -c 'CREATE TRIGGER members_c19_revoke_profiles AFTER UPDATE OF state ON company.members FOR EACH ROW EXECUTE FUNCTION company.runtime_profile_member_left()' >/dev/null
psql_rt -f "$repo_root/editions/company/readback/c19-readback.sql" >/dev/null 2>&1 || fail 'read-back after restoring the trigger'
[[ $(psql_rt -c "SELECT count(*) FROM company.organizations WHERE slug LIKE 'c19-%'") == 0 ]] || fail 'read-back fixtures rolled back'
printf 'PASS: C19 read-back (registry, one profile per member, cross-member Vault and token denial, suspension, revocation) and its regressions\n'

# --- 3. Organization, members, assistants, Google Workspace delegation ------------------------
psql_rt -c "SELECT decision FROM company.console_start_setup('company', 'project-admin-a', repeat('1', 64), interval '10 minutes')" >/dev/null
org=$(super_psql -c "SELECT id FROM company.organizations WHERE slug = 'company'")
[[ $(psql_rt -c "SELECT decision FROM company.console_confirm_admin('$org', 'project-admin-a', repeat('1', 64))") == admin_created ]] || fail 'administrator'
admin_a=$(super_psql -c "SELECT id FROM company.members WHERE project_user_id = 'project-admin-a'")
psql_rt -c "SELECT set_config('company.org_id', '$org', false), set_config('company.member_id', '$admin_a', false);
  SELECT decision FROM company.console_add_member('$org', '$admin_a', 'project-member-1');
  SELECT decision FROM company.console_add_member('$org', '$admin_a', 'project-member-2');
  SELECT decision FROM company.console_complete_setup('$org', '$admin_a');" >/dev/null || fail 'G10 fixture'
member_1=$(super_psql -c "SELECT id FROM company.members WHERE project_user_id = 'project-member-1'")
member_2=$(super_psql -c "SELECT id FROM company.members WHERE project_user_id = 'project-member-2'")
for m in "$admin_a" "$member_1" "$member_2"; do
  [[ $(as_member "$m" 'SELECT decision FROM company.register_personal_assistant()') == created ]] || fail 'assistant'
done
[[ $(as_member "$admin_a" "SELECT company.set_integration_state('google_workspace', 'selected', 'smoke')") == configured ]] || fail 'G11 selection'
[[ $(as_member "$admin_a" "SELECT decision FROM company.configure_integration_app('google_workspace', 'example.test', NULL, 'https://e.example.test/company/oauth/callback', ARRAY['https://www.googleapis.com/auth/gmail.readonly'])") == configured ]] || fail 'G11 app'
[[ $(as_member "$admin_a" 'SELECT decision FROM company.install_default_policies()') == installed ]] || fail 'default bundle'

export HOME="$temp_root/home"
env_file="$HOME/.config/oaos-company/.env"
printf 'PGDATABASE=%s\nOAOS_COMPANY_ORG_SLUG=company\n' "$PGDATABASE" > "$env_file"
chmod 600 "$env_file"
"$bin" vault ensure-key "$env_file" >/dev/null || fail 'vault key'
# seal MEMBER_ID TAG EXPIRES_IN: an AES-GCM envelope (python vault module, the C05 contract) of
# {"access_token", "refresh_token", "expires_at"} bound to (org, member, google_workspace,
# oauth_delegation); prints base64 ciphertext and nonce, keeps the plaintext values in files.
seal() {
  python3 - "$repo_root/editions/company/app" "$env_file" "$org" "$1" "$2" "$3" "$temp_root" <<'PY'
import base64, json, os, sys, time
sys.path.insert(0, sys.argv[1])
import vault
env, org, member, tag, expires_in, work = sys.argv[2:8]
current, keys = vault.load_store(env)
access = 'ya29.%s-%s' % (tag, os.urandom(12).hex())
refresh = '1//refresh-%s-%s' % (tag, os.urandom(12).hex())
plain = json.dumps({'access_token': access, 'refresh_token': refresh,
                    'expires_at': int(time.time()) + int(expires_in)}).encode()
ct, nonce = vault.seal(plain, keys[current], org, member, 'google_workspace', 'oauth_delegation', current)
open(os.path.join(work, tag + '.access'), 'w').write(access)
open(os.path.join(work, tag + '.refresh'), 'w').write(refresh)
print(base64.b64encode(ct).decode(), base64.b64encode(nonce).decode(), current)
PY
}
# store MEMBER TAG EXPIRES_IN: a new or rotated envelope plus an active delegation.
store() {
  local member=$1 tag=$2 ct nonce version existing secret_id
  read -r ct nonce version < <(seal "$member" "$tag" "$3")
  existing=$(as_member "$member" "SELECT id FROM company.secrets WHERE owner_id = '$member' AND state = 'active' AND purpose = 'oauth_delegation'")
  if [[ -n $existing ]]; then
    [[ $(as_member "$member" "SELECT decision FROM company.rotate_personal_secret('$existing', decode('$ct', 'base64'), decode('$nonce', 'base64'), $version)") == rotated ]] || fail 'rotate'
    return 0
  fi
  secret_id=$(as_member "$member" "SELECT secret_id FROM company.store_personal_secret('google_workspace', 'oauth_delegation', decode('$ct', 'base64'), decode('$nonce', 'base64'), $version)")
  [[ -n $secret_id ]] || fail 'store envelope'
  [[ $(as_member "$member" "SELECT decision FROM company.bind_delegation('google_workspace', 'subject-$tag', 'example.test', ARRAY['https://www.googleapis.com/auth/gmail.readonly'], '$secret_id')") == created ]] || fail 'delegation'
}
store "$member_1" m1 3000
store "$member_2" m2 3000
printf 'PASS: fixture with two members, their own Vault envelopes and delegations\n'

# --- 4. provision --------------------------------------------------------------------------------
hermes_home="$HOME/.hermes"
mkdir -p "$hermes_home"
export OAOS_COMPANY_HERMES_HOME="$hermes_home" OAOS_COMPANY_HERMES_BIN="$temp_root/bin/hermes"
export OAOS_COMPANY_PLUGIN_DIR="$repo_root/editions/company/plugins/oaos-governance"
p1=oaos-project-member-1
p2=oaos-project-member-2
"$bin" profile provision "$env_file" --member project-member-1 > "$temp_root/prov1.out" 2>&1 ||
  { cat "$temp_root/prov1.out" >&2; fail 'provision member 1'; }
"$bin" profile provision "$env_file" --member project-member-2 > "$temp_root/prov2.out" 2>&1 ||
  { cat "$temp_root/prov2.out" >&2; fail 'provision member 2'; }
grep -Fq "Profile $p1 provisioned" "$temp_root/prov1.out" || fail 'provision output'
"$bin" profile provision "$env_file" --member project-member-1 > "$temp_root/prov1b.out" 2>&1 || fail 'provision is idempotent'
grep -Fq "Profile $p1 confirmed" "$temp_root/prov1b.out" || fail 'second provision confirms'
code=0; "$bin" profile provision "$env_file" --member project-member-2 --profile "$p1" >/dev/null 2>&1 || code=$?
[[ $code == 1 ]] || fail 'a profile name of another member is a conflict'
code=0; "$bin" profile provision "$env_file" --member project-ghost >/dev/null 2>&1 || code=$?
[[ $code == 3 && ! -d $hermes_home/profiles/oaos-project-ghost ]] || fail 'unregistered member is blocked without a profile'
code=0; "$bin" profile provision "$env_file" --member project-member-1 --profile default >/dev/null 2>&1 || code=$?
[[ $code == 1 ]] || fail 'the default profile is never a member profile'
for p in "$p1" "$p2"; do
  dir="$hermes_home/profiles/$p"
  [[ $(stat -c %a "$dir") == 700 ]] || fail "$p directory 0700"
  [[ $(stat -c %a "$dir/.env") == 600 && $(stat -c %a "$dir/oaos-governance.token") == 600 ]] || fail "$p file modes"
  token=$(< "$dir/oaos-governance.token")
  [[ $(super_psql -c "SELECT count(*) FROM company.governance_tokens t JOIN company.members m ON m.id = t.member_id WHERE t.profile = '$p' AND t.state = 'active' AND t.token_hash = encode(sha256(convert_to('$token', 'UTF8')), 'hex') AND m.project_user_id = 'project-${p#oaos-project-}'") == 1 ]] ||
    fail "$p member-bound token"
  bash "$OAOS_COMPANY_PLUGIN_DIR/install.sh" --check "$dir" >/dev/null || fail "$p pinned plugin"
  grep -Fq '"oaos-governance"' "$dir/mock-config.json" || fail "$p plugin enabled through hermes -p"
  grep -Fxq 'HERMES_LANGUAGE=ko' "$dir/.env" || fail "$p keeps its own .env lines"
  grep -Fxq "OAOS_GOVERNANCE_PROFILE=$p" "$dir/.env" || fail "$p managed profile line"
  ! grep -Fq -- "$token" "$temp_root/prov1.out" "$temp_root/prov2.out" || fail 'token printed'
done
python3 - "$hermes_home/mock-config.json" <<'PY' || fail 'profile routes and multiplexing'
import json, sys
config = json.load(open(sys.argv[1]))
routes = {r['name']: r for r in config['gateway']['profile_routes']}
assert config['gateway']['multiplex_profiles'] is True
for n in (1, 2):
    route = routes['oaos-company-oaos-project-member-%d' % n]
    assert route == {'name': route['name'], 'platform': 'mattermost',
                     'user_id': 'project-member-%d' % n, 'profile': 'oaos-project-member-%d' % n}, route
PY
grep -Fxq "profile create $p1 --no-alias --no-credentials" "$hermes_home/calls.log" || fail 'hermes profile create call'
[[ $(grep -c "^profile create $p1 " "$hermes_home/calls.log") == 1 ]] || fail 'profile created once'
# Credentials: each profile holds only its member's short-lived access token, never a refresh
# token or another member's token; nothing is printed.
m1_access=$(< "$temp_root/m1.access"); m2_access=$(< "$temp_root/m2.access")
m1_refresh=$(< "$temp_root/m1.refresh"); m2_refresh=$(< "$temp_root/m2.refresh")
grep -Fxq "OAOS_CRED_GOOGLE_WORKSPACE_ACCESS_TOKEN=$m1_access" "$hermes_home/profiles/$p1/.env" || fail 'member 1 access token'
grep -Fxq "OAOS_CRED_GOOGLE_WORKSPACE_ACCESS_TOKEN=$m2_access" "$hermes_home/profiles/$p2/.env" || fail 'member 2 access token'
! grep -Fq -- "$m2_access" "$hermes_home/profiles/$p1/.env" || fail 'member 2 token in member 1 profile'
! grep -Fq -- "$m1_access" "$hermes_home/profiles/$p2/.env" || fail 'member 1 token in member 2 profile'
! grep -rFq -e "$m1_refresh" -e "$m2_refresh" "$hermes_home" || fail 'refresh token left the Vault'
! grep -Fq -e "$m1_access" -e "$m2_access" "$temp_root/prov1.out" "$temp_root/prov2.out" || fail 'credential printed'
"$bin" profile check "$env_file" > "$temp_root/check1.out" 2>&1 || { cat "$temp_root/check1.out" >&2; fail 'profile check'; }
grep -Eq "^$p1 +live +PASS$" "$temp_root/check1.out" && grep -Fq 'Profiles: live=2 used=0 failed=0' "$temp_root/check1.out" ||
  { cat "$temp_root/check1.out" >&2; fail 'check rows'; }
"$bin" profile list "$env_file" | grep -Fxq "$p1"$'\t'mattermost$'\t'project-member-1$'\t'active$'\t'active$'\t'bound$'\t'yes || fail 'profile list'
printf 'PASS: provision creates the profile, pinned plugin, member-bound token, route and only the member'"'"'s own short-lived token\n'

# --- 5. Two members cannot use each other's credentials (API and plugin) --------------------
secret_c=$(python3 -c 'import base64,os; print(base64.b64encode(os.urandom(32)).decode("ascii"))')
socket="$HOME/.config/oaos-company/governance.sock"
start_app() {
  env OAOS_COMPANY_CONSOLE_SECRET="$secret_c" OAOS_COMPANY_HTTPS_ORIGIN=https://e.example.test \
    OAOS_COMPANY_COOKIE_SECURE=0 OAOS_COMPANY_CONSOLE_TEST=1 "$bin" serve > "$temp_root/app.log" 2>&1 &
  app_pid=$!
  for _ in $(seq 1 100); do
    [[ -S $socket ]] && return 0
    sleep 0.05
  done
  cat "$temp_root/app.log" >&2
  fail 'service start'
}
start_app
# The plugin under a multiplexed gateway: the routed turn's home override and profile secret
# scope (mock hermes_constants / agent.secret_scope) pick the profile's own token file.
mkdir -p "$temp_root/mock/agent" "$temp_root/mock/gateway" "$temp_root/mock/tools"
cat > "$temp_root/mock/hermes_constants.py" <<'PY'
import os
def get_hermes_home():
    return os.environ['MOCK_PROFILE_HOME']
PY
: > "$temp_root/mock/agent/__init__.py"
: > "$temp_root/mock/gateway/__init__.py"
: > "$temp_root/mock/tools/__init__.py"
cat > "$temp_root/mock/agent/secret_scope.py" <<'PY'
import os
def get_secret_str(name, default=''):
    if name == 'OAOS_GOVERNANCE_SOCKET':
        return os.environ['MOCK_SOCKET']
    values = {}
    for line in open(os.path.join(os.environ['MOCK_PROFILE_HOME'], '.env')):
        if '=' in line and not line.startswith('#'):
            key, value = line.rstrip('\n').split('=', 1)
            values[key] = value
    return values.get(name, default)
PY
cat > "$temp_root/mock/gateway/session_context.py" <<'PY'
import os
def get_session_env(name, default=''):
    return os.environ.get('MOCK_' + name, default)
PY
cat > "$temp_root/mock/tools/registry.py" <<'PY'
class _Registry:
    def get_toolset_for_tool(self, name):
        return {'read_file': 'file', 'write_file': 'file'}.get(name, '')
registry = _Registry()
PY
plugin_call() {  # PROFILE ACTOR [TOOL] -> the pre_tool_call result as JSON
  env -u OAOS_GOVERNANCE_PROFILE -u OAOS_GOVERNANCE_TOKEN -u OAOS_GOVERNANCE_ACTOR -u HERMES_HOME \
    MOCK_PROFILE_HOME="$hermes_home/profiles/$1" MOCK_SOCKET="$socket" MOCK_HERMES_SESSION_ACTOR_ID="$2" \
    python3 - "$temp_root/mock" "$repo_root/editions/company/plugins/oaos-governance/__init__.py" "${3:-read_file}" <<'PY'
import importlib.util, json, sys
sys.path.insert(0, sys.argv[1])
spec = importlib.util.spec_from_file_location('oaos_governance', sys.argv[2])
plugin = importlib.util.module_from_spec(spec)
spec.loader.exec_module(plugin)
print(json.dumps(plugin.pre_tool_call(tool_name=sys.argv[3], args={'path': 'a'}, session_id='s'),
                 ensure_ascii=False))
PY
}
# allow (read tool) for the profile's own member; another member on that profile is refused
# (403 actor_mismatch -> the plugin blocks) even for a read tool.
out=$(plugin_call "$p1" project-member-1)
[[ $out == null ]] || fail "member 1 reads through its own profile: $out"
out=$(plugin_call "$p1" project-member-2)
[[ $out == *'거버넌스 확인 실패'* ]] || fail "member 2 must be refused on member 1's profile: $out"
[[ $(super_psql -c "SELECT count(*) FROM company.audit_events WHERE action = 'actor_denied' AND reason_code = 'profile_owner_mismatch' AND resource_ref = '$p1'") -ge 1 ]] ||
  fail 'actor mismatch audited'
out=$(plugin_call "$p2" project-member-2)
[[ $out == null ]] || fail "member 2 reads through its own profile: $out"
out=$(plugin_call "$p2" project-member-1)
[[ $out == *'거버넌스 확인 실패'* ]] || fail "member 1 must be refused on member 2's profile: $out"
[[ $(super_psql -c "SELECT count(*) FROM company.governance_tokens WHERE profile IN ('$p1', '$p2') AND state = 'active' AND last_used_at IS NOT NULL") == 2 ]] ||
  fail 'both member tokens answered their own member'
printf 'PASS: a member-bound profile token refuses the other member (API 403, plugin blocks) under the multiplexed scope\n'

# --- 6. Sync: expiry, long-lived tokens, tampering --------------------------------------------
store "$member_1" m1x -5
"$bin" profile sync "$env_file" > "$temp_root/sync1.out" 2>&1 || { cat "$temp_root/sync1.out" >&2; fail 'sync after expiry'; }
! grep -Fq 'OAOS_CRED_' "$hermes_home/profiles/$p1/.env" || fail 'expired token must be removed'
store "$member_1" m1l 90000
"$bin" profile sync "$env_file" >/dev/null 2>&1 || fail 'sync with a long-lived token'
! grep -Fq "$(< "$temp_root/m1l.access")" "$hermes_home/profiles/$p1/.env" || fail 'long-lived token must stay in the Vault'
store "$member_1" m1n 1800
"$bin" profile sync "$env_file" >/dev/null 2>&1 || fail 'sync after rotation'
grep -Fxq "OAOS_CRED_GOOGLE_WORKSPACE_ACCESS_TOKEN=$(< "$temp_root/m1n.access")" "$hermes_home/profiles/$p1/.env" || fail 'rotated token written'
printf 'OAOS_CRED_GOOGLE_WORKSPACE_ACCESS_TOKEN=%s\n' "$m2_access" >> "$hermes_home/profiles/$p1/.env"
code=0; "$bin" profile check "$env_file" > "$temp_root/check2.out" 2>&1 || code=$?
[[ $code == 1 ]] && grep -Eq "^$p1 +live +FAIL \\(another member's credential\\)$" "$temp_root/check2.out" ||
  { cat "$temp_root/check2.out" >&2; fail 'check finds another member credential'; }
! grep -Fq -- "$m2_access" "$temp_root/check2.out" || fail 'check printed a credential'
"$bin" profile sync "$env_file" >/dev/null 2>&1 || fail 'sync removes a planted managed key'
"$bin" profile check "$env_file" >/dev/null 2>&1 || fail 'check after sync'
printf 'PASS: sync removes expired and planted credentials, keeps long-lived and refresh tokens in the Vault\n'

# --- 7. Revocation: suspension (C05/C17) and explicit revoke ----------------------------------
token_1=$(< "$hermes_home/profiles/$p1/oaos-governance.token")
as_member "$admin_a" "UPDATE company.members SET state = 'suspended' WHERE id = '$member_1'" >/dev/null
[[ $(super_psql -c "SELECT count(*) FROM company.governance_tokens WHERE profile = '$p1' AND state = 'active'") == 0 ]] ||
  fail 'suspension revokes the profile token at once'
out=$(plugin_call "$p1" project-member-1)
[[ $out == *'거버넌스 확인 실패'* ]] || fail "suspended member is blocked before the next sync: $out"
"$bin" profile sync "$env_file" > "$temp_root/sync2.out" 2>&1 || { cat "$temp_root/sync2.out" >&2; fail 'sync after suspension'; }
grep -Fq '1 revoked profile(s) cleared' "$temp_root/sync2.out" || fail 'sync output after suspension'
! grep -Eq '^OAOS_|oaos-company managed' "$hermes_home/profiles/$p1/.env" || fail 'suspended member credentials removed'
[[ ! -e $hermes_home/profiles/$p1/oaos-governance.token ]] || fail 'suspended member token file removed'
! grep -Fq "\"$p1\"" "$hermes_home/mock-config.json" || fail 'suspended member route removed'
grep -Fq "\"$p2\"" "$hermes_home/mock-config.json" || fail 'other member route kept'
"$bin" profile check "$env_file" > "$temp_root/check3.out" 2>&1 || { cat "$temp_root/check3.out" >&2; fail 'check after suspension'; }
grep -Eq "^$p1 +revoked +PASS$" "$temp_root/check3.out" || fail 'revoked row passes'
"$bin" profile revoke "$env_file" --profile "$p2" > "$temp_root/revoke.out" 2>&1 || fail 'revoke member 2'
[[ $(super_psql -c "SELECT state FROM company.member_profiles WHERE profile = '$p2' ORDER BY provisioned_at DESC LIMIT 1") == revoked ]] || fail 'revoked in the registry'
[[ ! -e $hermes_home/profiles/$p2/oaos-governance.token ]] && ! grep -Fq 'OAOS_CRED_' "$hermes_home/profiles/$p2/.env" || fail 'revoke clears files'
"$bin" profile check "$env_file" >/dev/null 2>&1 || fail 'check after revoke'
! grep -rFq -- "$token_1" "$temp_root"/*.out || fail 'token printed'
printf 'PASS: suspension revokes at once in PostgreSQL and the sync clears files and route; revoke clears its profile\n'
stop_app

# --- 8. C19 stage and read-back, both implementations -----------------------------------------
cat > "$temp_root/bin/systemctl" <<'MOCK'
#!/usr/bin/env bash
if [[ ${1:-} == --user ]]; then
  case ${2:-} in
    show-environment|daemon-reload|list-unit-files) exit 0 ;;
    enable) printf 'enable %s\n' "${4:-}" >> "$C19_CALLS"; exit 0 ;;
    restart) exit 0 ;;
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
export C19_CALLS="$temp_root/c19-calls"
mkdir -p "$temp_root/c19/backup" "$temp_root/c19/key-backup" "$temp_root/c19/rollback" \
  "$HOME/.oaos-install" "$HOME/.config/systemd/user" "$HOME/.local/lib/oaos-company"
chmod 700 "$temp_root/c19/backup" "$temp_root/c19/key-backup" "$temp_root/c19/rollback"
printf 'server { listen 443 ssl; }\n' > "$temp_root/c19/vhost.conf"
export OAOS_COMPANY_USER OAOS_COMPANY_E_ID=E-c19-test OAOS_COMPANY_HTTPS_ORIGIN=https://e.example.test
OAOS_COMPANY_USER=$(id -un)
export OAOS_COMPANY_BACKUP_DIR="$temp_root/c19/backup" OAOS_COMPANY_KEY_BACKUP_DIR="$temp_root/c19/key-backup"
export OAOS_COMPANY_ROLLBACK_DIR="$temp_root/c19/rollback" OAOS_COMPANY_NGINX_VHOST="$temp_root/c19/vhost.conf"
printf 'OAOS_COMPANY_USER=%s\nOAOS_COMPANY_E_ID=%s\nPGDATABASE=%s\nPGHOST=%s\nPGUSER=%s\nOAOS_COMPANY_HTTPS_ORIGIN=%s\nOAOS_COMPANY_NGINX_VHOST=%s\nOAOS_COMPANY_BACKUP_DIR=%s\nOAOS_COMPANY_KEY_BACKUP_DIR=%s\nOAOS_COMPANY_ROLLBACK_DIR=%s\n' \
  "$OAOS_COMPANY_USER" "$OAOS_COMPANY_E_ID" "$PGDATABASE" "$PGHOST" "${PGUSER:-}" \
  "$OAOS_COMPANY_HTTPS_ORIGIN" "$OAOS_COMPANY_NGINX_VHOST" "$OAOS_COMPANY_BACKUP_DIR" \
  "$OAOS_COMPANY_KEY_BACKUP_DIR" "$OAOS_COMPANY_ROLLBACK_DIR" > "$HOME/.config/oaos-company/deployment.conf"
chmod 600 "$HOME/.config/oaos-company/deployment.conf"
unset OAOS_COMPANY_PLUGIN_DIR
state_file="$HOME/.oaos-install/company-state.json"
c19_state() {
  python3 - "$state_file" "$@" <<'PY'
import json, sys
path, verified = sys.argv[1], sys.argv[2:]
json.dump({'edition': 'company', 'stages': {s: {'status': 'verified'} for s in verified}},
          open(path, 'w', encoding='utf-8'))
PY
}
c19_status() {
  python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["stages"].get("c19", {}).get("status", "pending"))' "$state_file"
}
# Each round starts from no live profile and provisions every active member (administrator A
# and member 2; member 1 stays suspended).
c19_reset() {
  local p
  for p in $(super_psql -c "SELECT DISTINCT profile FROM company.member_profiles WHERE state = 'active'"); do
    "$bin" profile revoke "$env_file" --profile "$p" >/dev/null 2>&1 || fail "reset revoke $p"
  done
  rm -f "$HOME/.local/lib/oaos-company/oaos-company" "$C19_CALLS"
  rm -rf "$HOME/.local/lib/oaos-company/plugins" "$HOME/.config/systemd/user/oaos-company-profile-sync."*
}
c19_round() {
  local impl=$1 code token
  local -a run=(env)
  if [[ $impl == sh ]]; then run+=(OAOS_COMPANY_SHELL=1); else run+=(OAOS_COMPANY_BIN="$bin"); fi
  c19_reset
  c19_state c01 c02 c03 c05 c10
  code=0; "${run[@]}" bash "$repo_root/editions/company/install.sh" --stage c19 > "$temp_root/c19-gate" 2>&1 || code=$?
  [[ $code == 3 ]] && grep -Fq 'C05, C10 and C18 must be verified on E.' "$temp_root/c19-gate" ||
    { cat "$temp_root/c19-gate" >&2; fail "$impl: C19 dependency gate"; }
  [[ $(c19_status) == blocked ]] || fail "$impl: blocked checkpoint"
  c19_state c01 c02 c03 c05 c10 c18
  code=0; "${run[@]}" bash "$repo_root/editions/company/install.sh" --stage c19 > "$temp_root/c19-nobin" 2>&1 || code=$?
  [[ $code == 3 ]] && grep -Fq 'must provide oaos-company profile' "$temp_root/c19-nobin" ||
    { cat "$temp_root/c19-nobin" >&2; fail "$impl: console binary gate"; }
  install -m 700 "$bin" "$HOME/.local/lib/oaos-company/oaos-company"
  code=0; OAOS_COMPANY_HERMES_BIN=/nonexistent/hermes "${run[@]}" bash "$repo_root/editions/company/install.sh" --stage c19 > "$temp_root/c19-nohermes" 2>&1 || code=$?
  [[ $code == 3 ]] && grep -Fq 'the Hermes CLI and its home' "$temp_root/c19-nohermes" ||
    { cat "$temp_root/c19-nohermes" >&2; fail "$impl: Hermes CLI gate"; }
  "${run[@]}" bash "$repo_root/editions/company/install.sh" --stage c19 > "$temp_root/c19-apply" 2>&1 ||
    { cat "$temp_root/c19-apply" >&2; fail "$impl: C19 apply"; }
  grep -Fq 'C19 provisioned 2 member profile(s)' "$temp_root/c19-apply" &&
    grep -Fq 'C19 migration checksum confirmed' "$temp_root/c19-apply" || { cat "$temp_root/c19-apply" >&2; fail "$impl: C19 output"; }
  [[ $(c19_status) == applied ]] && grep -Fxq 'enable oaos-company-profile-sync.timer' "$C19_CALLS" || fail "$impl: applied with the sync timer"
  grep -Fxq "ExecStart=$HOME/.local/lib/oaos-company/oaos-company profile sync $env_file" "$HOME/.config/systemd/user/oaos-company-profile-sync.service" &&
    grep -Fxq "Environment=OAOS_COMPANY_HERMES_BIN=$temp_root/bin/hermes" "$HOME/.config/systemd/user/oaos-company-profile-sync.service" &&
    grep -Fxq "ReadWritePaths=$hermes_home" "$HOME/.config/systemd/user/oaos-company-profile-sync.service" || fail "$impl: sync unit"
  (cd "$HOME/.local/lib/oaos-company/plugins/oaos-governance" && sha256sum --quiet -c SHA256SUMS) || fail "$impl: pinned plugin copy"
  [[ $(super_psql -c "SELECT count(*) FROM company.member_profiles WHERE state = 'active'") == 2 ]] || fail "$impl: admin and member 2 provisioned"
  # MANUAL until two members' tokens answered their own member.
  code=0; "${run[@]}" bash "$repo_root/bootstrap/verify/company-verify.sh" --phase c19 --read-back > "$temp_root/c19-v1" 2>&1 || code=$?
  [[ $code == 2 ]] && grep -Eq '^Two member assistants used +MANUAL$' "$temp_root/c19-v1" &&
    grep -Fq 'Summary: PASS=5 FAIL=0 MANUAL=1 SKIP=0' "$temp_root/c19-v1" ||
    { cat "$temp_root/c19-v1" >&2; fail "$impl: MANUAL before use"; }
  [[ $(c19_status) == applied ]] || fail "$impl: MANUAL must not verify"
  start_app
  for pair in project-admin-a:oaos-project-admin-a project-member-2:oaos-project-member-2; do
    out=$(plugin_call "${pair#*:}" "${pair%%:*}")
    [[ $out == null ]] || fail "$impl: ${pair%%:*} uses its own profile: $out"
  done
  stop_app
  "${run[@]}" bash "$repo_root/bootstrap/verify/company-verify.sh" --phase c19 --read-back > "$temp_root/c19-v2" 2>&1 ||
    { cat "$temp_root/c19-v2" >&2; fail "$impl: C19 read-back"; }
  grep -Fq 'Summary: PASS=6 FAIL=0 MANUAL=0 SKIP=0' "$temp_root/c19-v2" && [[ $(c19_status) == verified ]] ||
    fail "$impl: verified checkpoint"
  # Member 2's live credential planted in the administrator's profile fails the file read-back.
  token=$(< "$hermes_home/profiles/oaos-project-member-2/oaos-governance.token")
  printf 'LEAK=%s\n' "$m2_access" >> "$hermes_home/profiles/oaos-project-admin-a/.env"
  code=0; "${run[@]}" bash "$repo_root/bootstrap/verify/company-verify.sh" --phase c19 --read-back > "$temp_root/c19-v3" 2>&1 || code=$?
  sed -i '/^LEAK=/d' "$hermes_home/profiles/oaos-project-admin-a/.env"
  [[ $code == 1 ]] && grep -Eq '^Profile files and routes +FAIL$' "$temp_root/c19-v3" ||
    { cat "$temp_root/c19-v3" >&2; fail "$impl: planted credential must fail the read-back"; }
  ! grep -Fq -- "$m2_access" "$temp_root/c19-v3" || fail "$impl: credential printed"
  ! grep -Fq -- "$token" "$temp_root/c19-apply" "$temp_root/c19-v1" "$temp_root/c19-v2" "$temp_root/c19-v3" ||
    fail "$impl: token printed"
  # Hermes failing during provisioning fails the stage.
  c19_state c01 c02 c03 c05 c10 c18
  code=0; MOCK_HERMES_FAIL='plugins enable' "${run[@]}" bash "$repo_root/editions/company/install.sh" --stage c19 > "$temp_root/c19-fail" 2>&1 || code=$?
  [[ $code == 1 && $(c19_status) == failed ]] && grep -Fq 'C19 member profile provisioning failed.' "$temp_root/c19-fail" ||
    { cat "$temp_root/c19-fail" >&2; fail "$impl: failed checkpoint"; }
  [[ -n $(find "$HOME/.oaos-install/evidence" -name 'company-c19-*.json') ]] || fail "$impl: C19 evidence JSON"
  printf 'PASS: C19 stage and read-back (%s): gates, apply, sync timer, MANUAL use, PASS, provisioning failure\n' "$impl"
}
c19_impls=(sh bin)
for impl in "${c19_impls[@]}"; do c19_round "$impl"; done
