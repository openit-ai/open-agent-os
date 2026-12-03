#!/usr/bin/env bash
# SPDX-License-Identifier: BUSL-1.1
# Company edition: see LICENSE-COMPANY at the repository root.
# Sourced by install.sh. C20 puts the Company LLM gateway in front of every member profile
# (ADR 0001 R4, docs/spec/company-service.md §13, docs/spec/company-stages.md): the
# `oaos-company llm-gateway` unit on loopback, its URL in the EnvironmentFile and every member
# profile's model provider pointed at it. Provider keys stay in the EnvironmentFile.
repo_root=${repo_root:-$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)}
# shellcheck source=editions/company/stages/c19.sh
. "$repo_root/editions/company/stages/c19.sh"

company_c20_port() { printf '%s' "${OAOS_COMPANY_LLM_GATEWAY_PORT:-8766}"; }
company_c20_url() { printf 'http://127.0.0.1:%s/v1' "$(company_c20_port)"; }

company_c20_bin_ok() {
  local bin
  bin=$(company_c19_bin)
  [[ -x $bin && -f $bin ]] && "$bin" help 2>/dev/null | grep -Fxq '  oaos-company llm-gateway'
}

company_c20_health() {
  local body
  body=$(curl --silent --noproxy '*' --max-time 5 "http://127.0.0.1:$(company_c20_port)/health" 2>/dev/null) || return 1
  [[ ${body//[$'\r\n']/} == '{"status":"ok"}' ]]
}

# Every provider an active model routes to needs its base URL in the EnvironmentFile.
company_c20_upstreams_ok() {
  local org=$1 providers provider name
  providers=$(company_maint_query "SELECT DISTINCT provider FROM company.llm_models
     WHERE org_id = '$org'::uuid AND state = 'active' ORDER BY 1") || return 1
  [[ -n $providers ]] || return 1
  while IFS= read -r provider; do
    [[ -n $provider ]] || continue
    name=$(printf '%s' "$provider" | tr '[:lower:]' '[:upper:]' | tr -c 'A-Z0-9\n' '_')
    grep -Eq "^OAOS_COMPANY_LLM_${name}_BASE_URL=.+" "$HOME/.config/oaos-company/.env" 2>/dev/null || return 1
  done <<< "$providers"
}

company_c20_install_unit() {
  local unit_dir="$HOME/.config/systemd/user" env_file="$HOME/.config/oaos-company/.env"
  install -d -m 700 "$unit_dir" || return 1
  cat > "$unit_dir/oaos-company-llm.service" <<EOF
[Unit]
Description=OAOS Company LLM gateway (loopback, member profiles)
After=network-online.target

[Service]
Type=simple
EnvironmentFile=$env_file
ExecStart=$(company_c19_bin) llm-gateway
Restart=on-failure
RestartSec=2
UMask=0077
$(company_job_unit_hardening)

[Install]
WantedBy=default.target
EOF
  chmod 600 "$unit_dir/oaos-company-llm.service"
  systemctl --user daemon-reload || return 1
  systemctl --user enable oaos-company-llm.service >/dev/null || return 1
  systemctl --user restart oaos-company-llm.service >/dev/null || return 1
}

company_c20_apply() {
  local org='' admin='' members member count=0 waited=0 env_file="$HOME/.config/oaos-company/.env"
  [[ $(stage_status c19) == verified && \
     ( $(stage_status c16) == verified || $(stage_status c16) == SKIP ) ]] || {
    warn 'C20 BLOCKED: C19 must be verified and C16 verified or SKIP on E.'; return 3;
  }
  company_stage_ready c20 || return $?
  read -r org admin < <(company_admin_context) || true
  [[ -n $org && -n $admin ]] || {
    warn 'C20 BLOCKED: a single organization with an active G10 administrator is required.'; return 3;
  }
  company_c20_bin_ok || {
    warn 'C20 BLOCKED: the console binary must provide oaos-company llm-gateway; rerun C10 with the current binary.'
    return 3
  }
  company_c19_hermes_ok || {
    warn 'C20 BLOCKED: the Hermes CLI and its home (OAOS_COMPANY_HERMES_BIN, OAOS_COMPANY_HERMES_HOME) are required on this account.'
    return 3
  }
  [[ $(company_c20_port) =~ ^[0-9]+$ ]] && (($(company_c20_port) >= 1024 && $(company_c20_port) <= 65535)) || {
    warn 'C20 BLOCKED: OAOS_COMPANY_LLM_GATEWAY_PORT must be a TCP port from 1024 to 65535.'; return 3;
  }
  company_stage_migrate c20 11 || return $?
  company_c20_upstreams_ok "$org" || {
    warn 'C20 BLOCKED: every routed provider needs OAOS_COMPANY_LLM_<PROVIDER>_BASE_URL in the Company EnvironmentFile.'
    return 3
  }
  printf '%s' "$(company_c20_port)" | python3 "$repo_root/editions/company/app/env-key.py" "$env_file" OAOS_COMPANY_LLM_GATEWAY_PORT &&
    printf '%s' "$(company_c20_url)" | python3 "$repo_root/editions/company/app/env-key.py" "$env_file" OAOS_COMPANY_LLM_GATEWAY_URL || {
    warn 'C20 gateway settings could not be written.'; return 1;
  }
  company_c20_install_unit || { warn 'C20 LLM gateway unit could not be started.'; return 1; }
  while ! company_c20_health && ((waited < 50)); do
    sleep 0.1
    waited=$((waited + 1))
  done
  [[ $(systemctl --user is-active oaos-company-llm.service 2>/dev/null || true) == active ]] && company_c20_health || {
    warn 'C20 LLM gateway is not answering on loopback.'; return 1;
  }
  company_c19_copy_plugin || { warn 'C20 pinned oaos-governance plugin copy failed.'; return 1; }
  members=$(company_c19_members "$org") || { warn 'C20 member list failed.'; return 1; }
  while IFS= read -r member; do
    [[ -n $member ]] || continue
    OAOS_COMPANY_PLUGIN_DIR=$(company_c19_plugin_dir) OAOS_COMPANY_HERMES_BIN=$(company_c19_hermes_bin) \
      OAOS_COMPANY_HERMES_HOME=$(company_c19_hermes_home) "$(company_c19_bin)" profile provision \
      "$env_file" --member "$member" >/dev/null || {
      warn 'C20 member profile provider update failed.'; return 1;
    }
    count=$((count + 1))
  done <<< "$members"
  info "C20 LLM gateway on 127.0.0.1:$(company_c20_port); $count member profile(s) use it as their model provider (no provider key in any profile)."
  info 'Run one assistant turn per routed task, then run the E read-back.'
}
