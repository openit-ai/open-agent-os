#!/usr/bin/env bash
# SPDX-License-Identifier: BUSL-1.1
# Company edition: see LICENSE-COMPANY at the repository root.
# Sourced by install.sh. C18 connects the runtime governance API (ADR 0001 R1/R2,
# docs/spec/company-service.md §11, docs/spec/company-stages.md) on the C02 E host:
# governance migrations 025/026, the C10 console unit on `oaos-company serve` and its 0600
# unix socket. Profile tokens are issued by the operator per Hermes profile and never printed.
repo_root=${repo_root:-$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)}
# shellcheck source=editions/company/lib/stage.sh
. "$repo_root/editions/company/lib/stage.sh"

company_c18_socket() { printf '%s' "$HOME/.config/oaos-company/governance.sock"; }

# The governance API exists only in `oaos-company serve`: the console unit C10 wrote must run
# the binary copy next to the Python app, and that copy must list the token commands.
company_c18_service_bin_ok() {
  local unit="$HOME/.config/systemd/user/oaos-company.service"
  local bin="$HOME/.local/lib/oaos-company/oaos-company"
  grep -Fxq "ExecStart=$bin serve" "$unit" 2>/dev/null && [[ -x $bin ]] &&
    "$bin" help 2>/dev/null | grep -Fq 'oaos-company governance issue'
}

# A 0600 socket of this account (not a link or another file) at the default path.
company_c18_socket_ok() {
  local socket
  socket=$(company_c18_socket)
  [[ -S $socket && ! -L $socket && $(stat -c %a "$socket" 2>/dev/null) == 600 &&
     $(stat -c %U "$socket" 2>/dev/null) == "$(id -un)" ]]
}

company_c18_apply() {
  local org='' admin='' waited=0 env_file="$HOME/.config/oaos-company/.env"
  company_stage_ready c18 c07 c10 || return $?
  read -r org admin < <(company_admin_context) || true
  [[ -n $org && -n $admin ]] || {
    warn 'C18 BLOCKED: a single organization with an active G10 administrator is required.'; return 3;
  }
  company_c18_service_bin_ok || {
    warn 'C18 BLOCKED: the C10 console unit must run a verified oaos-company serve (the governance API); rerun C10 with the binary.'
    return 3
  }
  # 025/026 amend version 11, so any phase through 11 applies them; C18 confirms or applies.
  company_stage_migrate c18 11 || return $?
  if ! company_c18_socket_ok; then
    # A console started before C18 (or one that refused the socket) opens it on restart.
    systemctl --user restart oaos-company.service >/dev/null 2>&1 || {
      warn 'C18 console service restart failed.'; return 1;
    }
    while ! company_c18_socket_ok && ((waited < 50)); do
      sleep 0.1
      waited=$((waited + 1))
    done
  fi
  [[ $(systemctl --user is-active oaos-company.service 2>/dev/null || true) == active ]] || {
    warn 'C18 console service is not active.'; return 1;
  }
  company_c18_socket_ok || {
    warn 'C18 governance socket is missing or not a 0600 socket of this account.'; return 1;
  }
  info 'C18 governance API is on the 0600 unix socket. Issue one token per Hermes profile (written to a 0600 file, never printed):'
  info "  oaos-company governance issue $env_file --profile NAME [--member PROJECT_USER_ID] --out HERMES_HOME/oaos-governance.token"
  info '  bash editions/company/plugins/oaos-governance/install.sh --enable HERMES_HOME'
  info 'Then run an assistant read, a write that waits for a different administrator in the console approvals screen and its single approved run, and run the E read-back.'
}
