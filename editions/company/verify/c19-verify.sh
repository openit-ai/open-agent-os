#!/usr/bin/env bash
# SPDX-License-Identifier: BUSL-1.1
# Company edition: see LICENSE-COMPANY at the repository root.
# Sourced by company-verify.sh. C19 member profile read-back (ADR 0001 R3,
# docs/spec/company-stages.md): migration 027, the SQL contract (two members cannot use each
# other's credentials), the sync timer and `oaos-company profile check` (profile files, token,
# pinned plugin, routes, revocation). Never prints tokens, credentials or EnvironmentFile values.
repo_root=${repo_root:-$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)}
# shellcheck source=editions/company/stages/c19.sh
. "$repo_root/editions/company/stages/c19.sh"

# company_c19_check <label> <command...>: one PASS/FAIL row, counted in pass/fail.
company_c19_check() {
  local label=$1
  shift
  if "$@"; then
    printf '%-30s PASS\n' "$label"; pass=$((pass + 1))
  else
    printf '%-30s FAIL\n' "$label"; fail=$((fail + 1))
  fi
}
company_c19_migration_recorded() {
  [[ $(psql -X -q -A -t -v ON_ERROR_STOP=1 -c \
    'SELECT count(*) FROM company.schema_migrations WHERE version = 27' 2>/dev/null) == 1 ]]
}
company_c19_contract() {
  psql -X -q -v ON_ERROR_STOP=1 -f "$repo_root/editions/company/readback/c19-readback.sql" >/dev/null 2>&1
}
company_c19_timer_ok() {
  local unit="$HOME/.config/systemd/user/oaos-company-profile-sync.service"
  grep -Fxq "ExecStart=$(company_c19_bin) profile sync $HOME/.config/oaos-company/.env" "$unit" 2>/dev/null &&
    grep -Fxq 'ProtectSystem=strict' "$unit" &&
    [[ $(systemctl --user is-enabled oaos-company-profile-sync.timer 2>/dev/null || true) == enabled &&
       $(systemctl --user is-active oaos-company-profile-sync.timer 2>/dev/null || true) == active ]]
}
company_c19_files_ok() {
  if ! company_c19_bin_ok || ! company_c19_hermes_ok; then return 1; fi
  OAOS_COMPANY_PLUGIN_DIR=$(company_c19_plugin_dir) OAOS_COMPANY_HERMES_BIN=$(company_c19_hermes_bin) \
    OAOS_COMPANY_HERMES_HOME=$(company_c19_hermes_home) "$(company_c19_bin)" profile check \
    "$HOME/.config/oaos-company/.env" >/dev/null 2>&1
}

company_c19_verify() {
  local role_safe result=0 org='' admin='' evidence live='' used='' pass=0 fail=0
  [[ $(stage_status c05) == verified && $(stage_status c10) == verified &&
     $(stage_status c18) == verified ]] || {
    warn 'C19 read-back needs C05, C10 and C18 verified on E.'; return 3;
  }
  [[ $(stage_status c19) == applied || $(stage_status c19) == verified ]] || {
    warn 'C19 has not been applied.'; return 3;
  }
  company_c02_load_settings || { warn 'C02 E deployment settings are invalid.'; return 3; }
  [[ $PGHOST == 127.0.0.1 || $PGHOST == localhost ]] || {
    warn 'C19 read-back requires loopback PostgreSQL.'; return 3;
  }
  export PGHOSTADDR=127.0.0.1 PGCONNECT_TIMEOUT=${PGCONNECT_TIMEOUT:-5}
  have_cmd psql || { warn 'psql is required for C19 read-back.'; return 3; }
  psql -X -q -A -t -v ON_ERROR_STOP=1 -c 'SELECT 1' >/dev/null 2>&1 || {
    warn 'E database connection failed.'; return 3;
  }
  role_safe=$(psql -X -q -A -t -v ON_ERROR_STOP=1 -c \
    'SELECT NOT (rolsuper OR rolbypassrls) FROM pg_roles WHERE rolname = current_user' 2>/dev/null) || {
    warn 'C19 database role check failed.'; return 3;
  }
  [[ $role_safe == t ]] || { warn 'C19 read-back needs a non-BYPASSRLS role.'; return 3; }
  bash "$repo_root/editions/company/lib/migrate.sh" --check --through 11 >/dev/null 2>&1 || result=$?
  if ((result)); then
    if ((result == 3)); then warn 'C19 migration is pending.'; return 3; fi
    warn 'C19 migration checksum or version read-back failed.'; return 1
  fi
  read -r org admin < <(company_admin_context) || true
  [[ -n $org && -n $admin ]] || {
    warn 'C19 read-back needs a single organization with an active administrator.'; return 3;
  }
  company_c19_check 'Migration SHA-256/11 + 027' company_c19_migration_recorded
  company_c19_check 'Runtime role boundary' company_db_runtime_boundary
  company_c19_check 'Profile SQL contract' company_c19_contract
  company_c19_check 'Profile sync timer' company_c19_timer_ok
  company_c19_check 'Profile files and routes' company_c19_files_ok
  if ((fail)); then printf 'Summary: PASS=%s FAIL=%s MANUAL=0 SKIP=0\n' "$pass" "$fail"; return 1; fi
  # Real use (maintenance path, read-only counts): live member profiles whose member-bound
  # token answered a request of that member's assistant.
  evidence=$(company_maint_query "SELECT
      (SELECT count(*) FROM company.member_profiles p
        JOIN company.members m ON m.org_id = p.org_id AND m.id = p.member_id
       WHERE p.org_id = '$org'::uuid AND p.state = 'active' AND m.state = 'active')
      || '|' || (SELECT count(DISTINCT p.member_id) FROM company.member_profiles p
        JOIN company.governance_tokens t ON t.org_id = p.org_id AND t.profile = p.profile
         AND t.member_id = p.member_id AND t.state = 'active' AND t.last_used_at IS NOT NULL
       WHERE p.org_id = '$org'::uuid AND p.state = 'active')") || evidence=''
  IFS='|' read -r live used <<< "${evidence%%$'\n'*}"
  if [[ ! $live =~ ^[0-9]+$ || ! $used =~ ^[0-9]+$ ]] || ((live < 2 || used < 2)); then
    printf '%-30s MANUAL\n' 'Two member assistants used'
    printf 'Summary: PASS=%s FAIL=0 MANUAL=1 SKIP=0\n' "$pass"
    info 'Let two members each run their own assistant through the multiplexing gateway, then rerun the read-back.'
    return 2  # MANUAL: waiting for a person (ADR 0003 §4)
  fi
  printf '%-30s PASS\n' 'Two member assistants used'; pass=$((pass + 1))
  printf 'Summary: PASS=%s FAIL=0 MANUAL=0 SKIP=0\n' "$pass"
  stage_mark c19 verified 'C19 E member profile read-back passed: SQL contract, profile files, routes, sync timer and two members using their own assistants'
}
