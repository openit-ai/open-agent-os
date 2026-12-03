#!/usr/bin/env bash
# SPDX-License-Identifier: BUSL-1.1
# Company edition: see LICENSE-COMPANY at the repository root.
# Sourced by install.sh. C19 automates one Hermes profile per member (ADR 0001 R3,
# docs/spec/company-service.md §12, docs/spec/company-stages.md): migration 027, the pinned
# oaos-governance plugin copy, `oaos-company profile provision` for every active member and the
# profile sync timer. Tokens and credentials are written to 0600 files only, never printed.
repo_root=${repo_root:-$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)}
# shellcheck source=editions/company/lib/stage.sh
. "$repo_root/editions/company/lib/stage.sh"

company_c19_bin() { printf '%s' "$HOME/.local/lib/oaos-company/oaos-company"; }
company_c19_plugin_dir() { printf '%s' "$HOME/.local/lib/oaos-company/plugins/oaos-governance"; }
company_c19_hermes_home() { printf '%s' "${OAOS_COMPANY_HERMES_HOME:-$HOME/.hermes}"; }

# The console binary C10 copied must provide the profile commands.
company_c19_bin_ok() {
  local bin
  bin=$(company_c19_bin)
  [[ -x $bin && -f $bin ]] && "$bin" help 2>/dev/null | grep -Fq 'oaos-company profile provision'
}

# Absolute path of the Hermes CLI (systemd user units do not search the login PATH).
company_c19_hermes_bin() {
  local path
  path=$(command -v "${OAOS_COMPANY_HERMES_BIN:-hermes}" 2>/dev/null) || return 1
  [[ $path == /* && -x $path ]] || return 1
  printf '%s' "$path"
}

company_c19_hermes_ok() {
  company_c19_hermes_bin >/dev/null && [[ -d $(company_c19_hermes_home) ]]
}

# Copy the plugin next to the console binary when its files match the pinned SHA256SUMS.
company_c19_copy_plugin() {
  local source="$repo_root/editions/company/plugins/oaos-governance" target file
  target=$(company_c19_plugin_dir)
  (cd "$source" && sha256sum --quiet -c SHA256SUMS >/dev/null 2>&1) || return 1
  install -d -m 700 "$HOME/.local/lib/oaos-company/plugins" "$target" || return 1
  for file in install.sh plugin.yaml __init__.py SHA256SUMS; do
    install -m 600 "$source/$file" "$target/$file" || return 1
  done
  chmod 700 "$target/install.sh" || return 1
  (cd "$target" && sha256sum --quiet -c SHA256SUMS >/dev/null 2>&1)
}

company_c19_members() {
  company_maint_query "SELECT m.project_user_id FROM company.members m
     WHERE m.org_id = '$1'::uuid AND m.state = 'active' ORDER BY m.created_at, m.id"
}

company_c19_install_sync() {
  local unit_dir="$HOME/.config/systemd/user" env_file="$HOME/.config/oaos-company/.env" unit
  install -d -m 700 "$unit_dir" || return 1
  cat > "$unit_dir/oaos-company-profile-sync.service" <<EOF
[Unit]
Description=OAOS Company member profile sync (short-lived access tokens, revocation)

[Service]
Type=oneshot
EnvironmentFile=$env_file
Environment=OAOS_COMPANY_PLUGIN_DIR=$(company_c19_plugin_dir)
Environment=OAOS_COMPANY_HERMES_BIN=$(company_c19_hermes_bin)
Environment=OAOS_COMPANY_HERMES_HOME=$(company_c19_hermes_home)
ExecStart=$(company_c19_bin) profile sync $env_file
UMask=0077
$(company_job_unit_hardening "$(company_c19_hermes_home)")
EOF
  cat > "$unit_dir/oaos-company-profile-sync.timer" <<'EOF'
[Unit]
Description=OAOS Company member profile sync timer

[Timer]
OnBootSec=1min
OnUnitActiveSec=5min
Unit=oaos-company-profile-sync.service

[Install]
WantedBy=timers.target
EOF
  chmod 600 "$unit_dir/oaos-company-profile-sync.service" "$unit_dir/oaos-company-profile-sync.timer"
  systemctl --user daemon-reload || return 1
  systemctl --user enable --now oaos-company-profile-sync.timer >/dev/null || return 1
  unit=oaos-company-profile-sync.timer
  [[ $(systemctl --user is-enabled "$unit" 2>/dev/null) == enabled &&
     $(systemctl --user is-active "$unit" 2>/dev/null) == active ]]
}

company_c19_apply() {
  local org='' admin='' member count=0 env_file="$HOME/.config/oaos-company/.env" members
  company_stage_ready c19 c05 c10 c18 || return $?
  read -r org admin < <(company_admin_context) || true
  [[ -n $org && -n $admin ]] || {
    warn 'C19 BLOCKED: a single organization with an active G10 administrator is required.'; return 3;
  }
  company_c19_bin_ok || {
    warn 'C19 BLOCKED: the console binary must provide oaos-company profile; rerun C10 with the current binary.'
    return 3
  }
  company_c19_hermes_ok || {
    warn 'C19 BLOCKED: the Hermes CLI and its home (OAOS_COMPANY_HERMES_BIN, OAOS_COMPANY_HERMES_HOME) are required on this account.'
    return 3
  }
  # 027 amends version 11, so any phase through 11 applies it; C19 confirms or applies.
  company_stage_migrate c19 11 || return $?
  company_c19_copy_plugin || { warn 'C19 pinned oaos-governance plugin copy failed.'; return 1; }
  members=$(company_c19_members "$org") || { warn 'C19 member list failed.'; return 1; }
  while IFS= read -r member; do
    [[ -n $member ]] || continue
    OAOS_COMPANY_PLUGIN_DIR=$(company_c19_plugin_dir) OAOS_COMPANY_HERMES_BIN=$(company_c19_hermes_bin) \
      OAOS_COMPANY_HERMES_HOME=$(company_c19_hermes_home) "$(company_c19_bin)" profile provision \
      "$env_file" --member "$member" >/dev/null || {
      warn 'C19 member profile provisioning failed.'; return 1;
    }
    count=$((count + 1))
  done <<< "$members"
  company_c19_install_sync || { warn 'C19 profile sync timer could not be installed.'; return 1; }
  info "C19 provisioned $count member profile(s): pinned oaos-governance, member-bound token file, gateway.profile_routes; profile sync timer enabled."
  info 'Run the Hermes multiplexing gateway for these profiles on this account (not as hermes-gateway.service), let two members each use their assistant, then run the E read-back.'
}
