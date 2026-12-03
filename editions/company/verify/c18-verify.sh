#!/usr/bin/env bash
# SPDX-License-Identifier: BUSL-1.1
# Company edition: see LICENSE-COMPANY at the repository root.
# Sourced by company-verify.sh. C18 runtime governance read-back (ADR 0001 R1/R2,
# docs/spec/company-stages.md): E loopback PostgreSQL, the console unit and its 0600 unix
# socket. Never prints tokens or EnvironmentFile values.
repo_root=${repo_root:-$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)}
# shellcheck source=editions/company/stages/c18.sh
. "$repo_root/editions/company/stages/c18.sh"

# company_c18_check <label> <command...>: one PASS/FAIL row, counted in pass/fail.
company_c18_check() {
  local label=$1
  shift
  if "$@"; then
    printf '%-30s PASS\n' "$label"; pass=$((pass + 1))
  else
    printf '%-30s FAIL\n' "$label"; fail=$((fail + 1))
  fi
}
company_c18_migrations_recorded() {
  [[ $(psql -X -q -A -t -v ON_ERROR_STOP=1 -c \
    'SELECT count(*) FROM company.schema_migrations WHERE version IN (25, 26)' 2>/dev/null) == 2 ]]
}
company_c18_contract() {
  psql -X -q -v ON_ERROR_STOP=1 -f "$repo_root/editions/company/readback/c18-readback.sql" >/dev/null 2>&1
}
company_c18_service_ok() {
  company_c18_service_bin_ok &&
    [[ $(systemctl --user is-active oaos-company.service 2>/dev/null || true) == active ]]
}
company_c18_socket_health() {
  local body
  company_c18_socket_ok || return 1
  body=$(curl --silent --show-error --noproxy '*' --max-time 8 --unix-socket "$(company_c18_socket)" \
    http://localhost/company/api/v1/health 2>/dev/null) || return 1
  [[ ${body//[$'\r\n']/} == '{"status":"ok"}' ]]
}
company_c18_no_tcp_route() {
  [[ $(curl --silent --noproxy '*' --max-time 8 --output /dev/null --write-out '%{http_code}' \
    http://127.0.0.1:8765/company/api/v1/health 2>/dev/null || true) == 404 ]]
}

company_c18_verify() {
  local role_safe result=0 org='' admin='' evidence tokens='' used='' consumed='' pass=0 fail=0
  [[ $(stage_status c07) == verified && $(stage_status c10) == verified ]] || {
    warn 'C18 read-back needs C07 and C10 verified on E.'; return 3;
  }
  [[ $(stage_status c18) == applied || $(stage_status c18) == verified ]] || {
    warn 'C18 has not been applied.'; return 3;
  }
  company_c02_load_settings || { warn 'C02 E deployment settings are invalid.'; return 3; }
  [[ $PGHOST == 127.0.0.1 || $PGHOST == localhost ]] || {
    warn 'C18 read-back requires loopback PostgreSQL.'; return 3;
  }
  export PGHOSTADDR=127.0.0.1 PGCONNECT_TIMEOUT=${PGCONNECT_TIMEOUT:-5}
  if ! have_cmd psql || ! have_cmd curl; then warn 'psql and curl are required for C18 read-back.'; return 3; fi
  psql -X -q -A -t -v ON_ERROR_STOP=1 -c 'SELECT 1' >/dev/null 2>&1 || {
    warn 'E database connection failed.'; return 3;
  }
  role_safe=$(psql -X -q -A -t -v ON_ERROR_STOP=1 -c \
    'SELECT NOT (rolsuper OR rolbypassrls) FROM pg_roles WHERE rolname = current_user' 2>/dev/null) || {
    warn 'C18 database role check failed.'; return 3;
  }
  [[ $role_safe == t ]] || { warn 'C18 read-back needs a non-BYPASSRLS role.'; return 3; }
  bash "$repo_root/editions/company/lib/migrate.sh" --check --through 11 >/dev/null 2>&1 || result=$?
  if ((result)); then
    if ((result == 3)); then warn 'C18 migration is pending.'; return 3; fi
    warn 'C18 migration checksum or version read-back failed.'; return 1
  fi
  read -r org admin < <(company_admin_context) || true
  [[ -n $org && -n $admin ]] || {
    warn 'C18 read-back needs a single organization with an active administrator.'; return 3;
  }
  company_c18_check 'Migration SHA-256/11 + 025-026' company_c18_migrations_recorded
  company_c18_check 'Runtime role boundary' company_db_runtime_boundary
  company_c18_check 'Governance SQL contract' company_c18_contract
  company_c18_check 'Console unit on oaos-company' company_c18_service_ok
  company_c18_check 'Unix socket 0600 and health' company_c18_socket_health
  company_c18_check 'No TCP governance route' company_c18_no_tcp_route
  if ((fail)); then printf 'Summary: PASS=%s FAIL=%s MANUAL=0 SKIP=0\n' "$pass" "$fail"; return 1; fi
  # Real use (maintenance path, read-only counts): an active profile token, a token that
  # answered a request, and a tool approval a different administrator decided and the
  # assistant consumed once.
  evidence=$(company_maint_query "SELECT
      (SELECT count(*) FROM company.governance_tokens WHERE org_id = '$org'::uuid AND state = 'active')
      || '|' || (SELECT count(*) FROM company.governance_tokens
                  WHERE org_id = '$org'::uuid AND state = 'active' AND last_used_at IS NOT NULL)
      || '|' || (SELECT count(*) FROM company.approvals
                  WHERE org_id = '$org'::uuid AND action LIKE 'tool.%' AND state = 'consumed'
                    AND approver_id IS NOT NULL AND approver_id <> requester_id)") || evidence=''
  IFS='|' read -r tokens used consumed <<< "${evidence%%$'\n'*}"
  if [[ ! $tokens =~ ^[1-9][0-9]*$ ]]; then
    printf '%-30s MANUAL\n' 'Profile token issued'
    printf 'Summary: PASS=%s FAIL=0 MANUAL=1 SKIP=0\n' "$pass"
    info 'Issue a token per Hermes profile and install the oaos-governance plugin, then rerun the read-back.'
    return 2  # MANUAL: waiting for a person (ADR 0003 §4)
  fi
  printf '%-30s PASS\n' 'Profile token issued'; pass=$((pass + 1))
  if [[ ! $used =~ ^[1-9][0-9]*$ || ! $consumed =~ ^[1-9][0-9]*$ ]]; then
    printf '%-30s MANUAL\n' 'Real assistant approval run'
    printf 'Summary: PASS=%s FAIL=0 MANUAL=1 SKIP=0\n' "$pass"
    info 'Run an assistant write that waits, approve it as a different administrator in the console, run it once, then rerun the read-back.'
    return 2  # MANUAL: waiting for a person (ADR 0003 §4)
  fi
  printf '%-30s PASS\n' 'Real assistant approval run'; pass=$((pass + 1))
  printf 'Summary: PASS=%s FAIL=0 MANUAL=0 SKIP=0\n' "$pass"
  stage_mark c18 verified 'C18 E governance read-back passed: socket API, SQL contract, profile token and an approved assistant run'
}
