#!/usr/bin/env bash
# SPDX-License-Identifier: BUSL-1.1
# Company edition: see LICENSE-COMPANY at the repository root.
# Sourced by company-verify.sh. C20 LLM gateway read-back (ADR 0001 R4,
# docs/spec/company-stages.md): the loopback gateway unit, health, refusal without a profile
# token, every member profile on the gateway, and the billing boundary (a usage-billed model
# exists only with a consumed approval decided by a different administrator). Never prints
# tokens, keys or EnvironmentFile values.
repo_root=${repo_root:-$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)}
# shellcheck source=editions/company/verify/c19-verify.sh
. "$repo_root/editions/company/verify/c19-verify.sh"
# shellcheck source=editions/company/stages/c20.sh
. "$repo_root/editions/company/stages/c20.sh"

company_c20_check() {
  local label=$1
  shift
  if "$@"; then
    printf '%-30s PASS\n' "$label"; pass=$((pass + 1))
  else
    printf '%-30s FAIL\n' "$label"; fail=$((fail + 1))
  fi
}
company_c20_unit_ok() {
  local unit="$HOME/.config/systemd/user/oaos-company-llm.service"
  company_c20_bin_ok &&
    grep -Fxq "ExecStart=$(company_c19_bin) llm-gateway" "$unit" 2>/dev/null &&
    grep -Fxq 'ProtectSystem=strict' "$unit" &&
    [[ $(systemctl --user is-active oaos-company-llm.service 2>/dev/null || true) == active ]]
}
company_c20_refuses_anonymous() {
  [[ $(curl --silent --noproxy '*' --max-time 8 --output /dev/null --write-out '%{http_code}' \
    -H 'Content-Type: application/json' --data '{"model":"x","messages":[]}' \
    "http://127.0.0.1:$(company_c20_port)/v1/chat/completions" 2>/dev/null || true) == 401 ]]
}
company_c20_profiles_ok() {
  grep -Fxq "OAOS_COMPANY_LLM_GATEWAY_URL=$(company_c20_url)" "$HOME/.config/oaos-company/.env" 2>/dev/null &&
    company_c19_files_ok
}
company_c20_billing_boundary() {
  [[ $(company_maint_query "SELECT count(*) FROM company.llm_models m
       LEFT JOIN company.approvals a ON a.id = m.billing_approval_id
      WHERE m.org_id = '$1'::uuid AND m.state = 'active' AND m.billing_mode = 'usage'
        AND (a.id IS NULL OR a.action <> 'llm.billing.usage' OR a.state <> 'consumed'
             OR a.approver_id IS NULL OR a.approver_id = a.requester_id
             OR m.billing_approved_by IS DISTINCT FROM a.approver_id OR m.monthly_cap_usd <= 0)") == 0 ]]
}

company_c20_verify() {
  local role_safe result=0 org='' admin='' calls='' pass=0 fail=0
  [[ $(stage_status c19) == verified && \
     ( $(stage_status c16) == verified || $(stage_status c16) == SKIP ) ]] || {
    warn 'C20 read-back needs C19 verified and C16 verified or SKIP on E.'; return 3;
  }
  [[ $(stage_status c20) == applied || $(stage_status c20) == verified ]] || {
    warn 'C20 has not been applied.'; return 3;
  }
  company_c02_load_settings || { warn 'C02 E deployment settings are invalid.'; return 3; }
  [[ $PGHOST == 127.0.0.1 || $PGHOST == localhost ]] || {
    warn 'C20 read-back requires loopback PostgreSQL.'; return 3;
  }
  have_cmd curl || { warn 'psql and curl are required for C20 read-back.'; return 3; }
  export PGHOSTADDR=127.0.0.1 PGCONNECT_TIMEOUT=${PGCONNECT_TIMEOUT:-5}
  have_cmd psql || { warn 'psql and curl are required for C20 read-back.'; return 3; }
  psql -X -q -A -t -v ON_ERROR_STOP=1 -c 'SELECT 1' >/dev/null 2>&1 || {
    warn 'E database connection failed.'; return 3;
  }
  role_safe=$(psql -X -q -A -t -v ON_ERROR_STOP=1 -c \
    'SELECT NOT (rolsuper OR rolbypassrls) FROM pg_roles WHERE rolname = current_user' 2>/dev/null) || {
    warn 'C20 database role check failed.'; return 3;
  }
  [[ $role_safe == t ]] || { warn 'C20 read-back needs a non-BYPASSRLS role.'; return 3; }
  bash "$repo_root/editions/company/lib/migrate.sh" --check --through 11 >/dev/null 2>&1 || result=$?
  if ((result)); then
    if ((result == 3)); then warn 'C20 migration is pending.'; return 3; fi
    warn 'C20 migration checksum or version read-back failed.'; return 1
  fi
  read -r org admin < <(company_admin_context) || true
  [[ -n $org && -n $admin ]] || {
    warn 'C20 read-back needs a single organization with an active administrator.'; return 3;
  }
  company_c20_check 'Runtime role boundary' company_db_runtime_boundary
  company_c20_check 'LLM gateway unit' company_c20_unit_ok
  company_c20_check 'Gateway health on loopback' company_c20_health
  company_c20_check 'No call without a token' company_c20_refuses_anonymous
  company_c20_check 'Profiles use the gateway' company_c20_profiles_ok
  company_c20_check 'Usage billing approved' company_c20_billing_boundary "$org"
  if ((fail)); then printf 'Summary: PASS=%s FAIL=%s MANUAL=0 SKIP=0\n' "$pass" "$fail"; return 1; fi
  calls=$(company_maint_query "SELECT count(*) FROM company.audit_events
     WHERE org_id = '$org'::uuid AND event_type = 'routing' AND action = 'llm_gateway'
       AND decision = 'allow' AND actor_id IS NOT NULL") || calls=''
  if [[ ! ${calls%%$'\n'*} =~ ^[1-9][0-9]*$ ]]; then
    printf '%-30s MANUAL\n' 'Routed assistant LLM call'
    printf 'Summary: PASS=%s FAIL=0 MANUAL=1 SKIP=0\n' "$pass"
    info 'Run an assistant turn through a member profile (the gateway records it), then rerun the read-back.'
    return 2  # MANUAL: waiting for a person (ADR 0003 §4)
  fi
  printf '%-30s PASS\n' 'Routed assistant LLM call'; pass=$((pass + 1))
  printf 'Summary: PASS=%s FAIL=0 MANUAL=0 SKIP=0\n' "$pass"
  stage_mark c20 verified 'C20 E LLM gateway read-back passed: loopback unit, token refusal, profiles on the gateway, billing boundary and a routed assistant call'
}
