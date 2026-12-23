#!/usr/bin/env bash
# Shared functions for edition installers and verification runners.

oaos_home() { printf '%s' "${HOME:?HOME is required}"; }
oaos_state_file() { printf '%s' "${OAOS_STATE_FILE:-$(oaos_home)/.oaos-install/state.json}"; }
oaos_log_file() { printf '%s/.oaos/logs/%s-%s.log' "$(oaos_home)" "${OAOS_LOG_NAME:-install}" "$(date +%Y%m%d)"; }

# Secret-like value patterns live in one place: `oaos redact` / `oaos scan-secrets`
# (crates/oaos-shared/src/secrets.rs). The sed fallback below is used only without a verified binary
# (or before oaos-bin.sh is loaded) and is compared with the binary by bootstrap/tests/secrets-diff.sh.
redact() {
  local bin
  # Only a binary already resolved in this shell is used here: resolving per log line would
  # hash the binary every time.
  if [[ -n ${OAOS_BIN_RESOLVED:-} ]] && declare -F oaos_bin_for >/dev/null 2>&1 &&
     bin=$(oaos_bin_for redact); then
    "$bin" redact
    return
  fi
  redact_shell
}
redact_shell() {
  sed -E \
    -e 's/(sk-|ghp_|nous_|AIza|xoxb-|AKIA|vck_)[A-Za-z0-9_-]+/[REDACTED]/g' \
    -e 's/[0-9]{8,10}:[A-Za-z0-9_-]{35,}/[REDACTED]/g' \
    -e 's/Bearer[[:space:]]+[A-Za-z0-9._~+\/=\-]+/Bearer [REDACTED]/Ig' \
    -e "s/((api[_-]?key|token|secret|password)[\"']?[[:space:]]*[:=][[:space:]]*[\"'])[^\"']*([\"'])/\\1[REDACTED]\\3/Ig" \
    -e "s/((api[_-]?key|token|secret|password)[\"']?[[:space:]]*[:=][[:space:]]*)[^[:space:]\"']+/\\1[REDACTED]/Ig"
}

# oaos_secret_scan [--ignore-comments] [--exclude DIR]... PATH...: number of secret-like values
# (never the values). Prints the count; returns 0 when it could run, 3 when it could not.
oaos_secret_scan() {
  local bin
  if declare -F oaos_bin_for >/dev/null 2>&1 && bin=$(oaos_bin_for scan-secrets); then
    local out code=0
    out=$("$bin" scan-secrets "$@" 2>/dev/null) || code=$?
    ((code == 0 || code == 1)) || return 3
    printf '%s\n' "$out"
    return 0
  fi
  return 4
}

log_line() {
  local level=$1 message=$2 line
  line="$(date '+%Y-%m-%dT%H:%M:%S%z') [$level] $message"
  if [[ ${OAOS_NO_LOG_FILE:-0} == 1 || ${OAOS_DRY_RUN:-0} == 1 ]]; then
    printf '%s\n' "$line" | redact
  else
    mkdir -p "$(dirname "$(oaos_log_file)")"
    (umask 077; touch "$(oaos_log_file)")
    if [[ ${OAOS_PLATFORM:-} == windows-gitbash ]] && declare -F platform_secret_protect >/dev/null; then
      platform_secret_protect "$(oaos_log_file)" || { printf 'BLOCKED: Cannot restrict install log ACL.\n' >&2; return 3; }
    else
      chmod 600 "$(oaos_log_file)" 2>/dev/null || true
    fi
    printf '%s\n' "$line" | redact | tee -a "$(oaos_log_file)"
  fi
}
info() { log_line INFO "$*"; }
warn() { log_line WARN "$*" >&2; }
die() { log_line ERROR "$*" >&2; exit 1; }
have_cmd() { command -v "$1" >/dev/null 2>&1; }
# The official Hermes installers add their command directory to PATH only for shells started
# later: install.sh edits ~/.bashrc, ~/.profile or ~/.zshrc (Linux, macOS), and install.ps1
# run with -File edits the User PATH in the registry (Windows). A non-login or already-open
# bash would not find hermes, so add the known directory for this process when hermes is there.
oaos_hermes_path() {
  have_cmd hermes && return 0
  local dir home=''
  if declare -F platform_hermes_home >/dev/null; then home=$(platform_hermes_home 2>/dev/null || true); fi
  for dir in "$HOME/.local/bin" ${home:+"$home/bin"}; do
    if [[ -x $dir/hermes || -x $dir/hermes.exe ]]; then
      PATH="$dir:$PATH"; export PATH; hash -r
      return 0
    fi
  done
}

# Called after platform.sh is loaded by Personal entrypoints. Other editions
# keep their POSIX paths and do not need the platform boundary.
oaos_native_path() {
  if [[ ${OAOS_PLATFORM:-} == windows-gitbash ]]; then
    declare -F platform_windows_convert_path >/dev/null || return 3
    platform_windows_convert_path to-native "$1"
  else
    printf '%s\n' "$1"
  fi
}

oaos_python() {
  local executable=python3
  if declare -F platform_python >/dev/null; then
    executable=$(platform_python) || return 3
  elif ! have_cmd python3; then
    die 'python3 is required for JSON and HTTP checks.'
  fi
  "$executable" "$@"
}

# Stage state is scoped per edition so Personal, Project and Company on one host
# never read each other's checkpoints. Layout of the state file:
#   { "edition": "<last writer>", "updated_at": "...",
#     "editions": { "<edition>": { "updated_at": "...", "stages": { "<stage>": {...} } } },
#     "stages": { ... } }   <- flat view of the last writer's (.edition) stages, kept
#                              for older readers; never read across editions.
# A reader uses the flat .stages only when .edition is its own edition (this also
# honours files written before scoping and direct edits of the flat view), and
# otherwise .editions[<edition>].stages. Every write first folds the flat view back
# into .editions[<previous .edition>], so no edition's checkpoints are lost.
oaos_state_edition() { printf '%s' "${OAOS_STATE_EDITION:-personal}"; }

# A verified oaos binary (bootstrap/lib/oaos-bin.sh, loaded with secret.sh) handles the state
# file when available; the jq / Python versions below stay as the fallback (spec C-01..C-07).
oaos_state_bin() {
  local bin
  declare -F oaos_bin_path >/dev/null 2>&1 || return 4
  bin=$(oaos_bin_path oaos 2>/dev/null) || return 4
  # The pinned release may predate `oaos state` (v2.3.0 does): then keep jq / Python.
  oaos_bin_supports "$bin" state mark || return 4
  printf '%s\n' "$bin"
}
oaos_state_bin_path() {
  if [[ ${OAOS_PLATFORM:-} == windows-gitbash ]] && declare -F platform_windows_convert_path >/dev/null; then
    platform_windows_convert_path to-native "$1" || printf '%s' "$1"
  else printf '%s' "$1"; fi
}

stage_status() {
  local file edition
  file=$(oaos_state_file)
  edition=$(oaos_state_edition)
  if [[ ! -f $file ]]; then printf 'pending\n'; return; fi
  local bin
  if bin=$(oaos_state_bin); then
    "$bin" state get "$1" --file "$(oaos_state_bin_path "$file")" --edition "$edition"
    return
  fi
  if have_cmd jq; then
    jq -r --arg name "$1" --arg edition "$edition" '
      (if ((.edition // "personal") == $edition and .stages != null) then .stages
       elif ((.editions // {}) | has($edition)) then .editions[$edition].stages
       else {} end) // {} | .[$name].status // "pending"' "$file"
  else
    oaos_python - "$(oaos_native_path "$file")" "$1" "$edition" <<'PY'
import json, sys
with open(sys.argv[1], encoding="utf-8") as f:
    state = json.load(f)
name, edition = sys.argv[2], sys.argv[3]
editions = state.get("editions") or {}
if state.get("edition", "personal") == edition and state.get("stages") is not None:
    stages = state["stages"]
elif edition in editions:
    stages = editions[edition].get("stages") or {}
else:
    stages = {}
print(stages.get(name, {}).get("status", "pending"))
PY
  fi
}

stage_done() {
  local status
  status=$(stage_status "$1")
  if [[ $1 =~ ^c(0[1-9]|1[0-9]|20)$ ]]; then [[ $status == verified ]];
  else [[ $status == 'done' ]]; fi
}

state_valid() {
  local file
  file=$(oaos_state_file)
  [[ -e $file ]] || return 0
  local bin
  if bin=$(oaos_state_bin); then "$bin" state validate --file "$(oaos_state_bin_path "$file")" >/dev/null 2>&1; return; fi
  if have_cmd jq; then jq -e . "$file" >/dev/null 2>&1; return; fi
  if have_cmd python3 || { declare -F platform_python >/dev/null && platform_python >/dev/null 2>&1; }; then
    oaos_python - "$(oaos_native_path "$file")" >/dev/null 2>&1 <<'PY'
import json, sys
with open(sys.argv[1], encoding="utf-8") as f:
    json.load(f)
PY
    return
  fi
  # C-07: nothing can parse JSON here, so the file cannot be judged valid.
  printf 'state_valid: no JSON reader (oaos binary, jq or Python) to check %s\n' "$file" >&2
  return 3
}

stage_mark() {
  local name=$1 status=$2 detail=${3:-} file tmp now edition stages
  edition=$(oaos_state_edition)
  stages=${OAOS_STAGES:-prep hermes llm telegram gateway wiki harness cron mail verify}
  [[ $edition =~ ^[a-z]+$ && $stages =~ ^([a-z]+|c(0[1-9]|1[0-9]|20))(\ ([a-z]+|c(0[1-9]|1[0-9]|20)))*$ ]] || die "Invalid edition stage configuration."
  [[ " $stages " == *" $name "* ]] || die 'Invalid stage name.'
  [[ ${OAOS_DRY_RUN:-0} != 1 ]] || die 'Internal error: state write during dry run.'
  [[ $status == pending || $status == 'done' || $status == applied || $status == verified || $status == SKIP || $status == blocked || $status == failed ]] || die 'Invalid state status.'
  if [[ $edition == personal && $status == SKIP ]]; then
    case $name in
      prep|hermes|llm|telegram|gateway|wiki|harness|cron|verify)
        die 'Required Personal stages cannot be marked SKIP.' ;;
    esac
    [[ -n $detail ]] || die 'SKIP requires a reason.'
  fi
  file=$(oaos_state_file)
  mkdir -p "$(dirname "$file")"
  local bin
  if bin=$(oaos_state_bin); then
    "$bin" state mark "$name" "$status" --detail "$detail" --file "$(oaos_state_bin_path "$file")" \
      --edition "$edition" --stages "$stages" || die 'Failed to write state file.'
    if [[ ${OAOS_PLATFORM:-} == windows-gitbash ]] && declare -F platform_secret_protect >/dev/null; then
      platform_secret_protect "$file" || return 3
      platform_secret_check "$file" || return 3
    fi
    return 0
  fi
  tmp=$(mktemp "${file}.tmp.XXXXXX")
  if [[ ${OAOS_PLATFORM:-} == windows-gitbash ]] && declare -F platform_secret_protect >/dev/null; then
    platform_secret_protect "$tmp" || { rm -f -- "$tmp"; return 3; }
  else chmod 600 "$tmp"; fi
  now=$(date -u '+%Y-%m-%dT%H:%M:%SZ')
  if have_cmd jq; then
    local jq_program='
      ($old.editions // {}) as $eds
      | (if $old.stages != null
         then $eds + {($old.edition // "personal"): {updated_at: ($old.updated_at // $now), stages: $old.stages}}
         else $eds end) as $eds
      | (($eds[$edition].stages // {})
         | reduce ($stages | split(" "))[] as $s (.; .[$s] = (.[$s] // {status:"pending",updated_at:$now,detail:""}))
         | .[$name] = {status:$status,updated_at:$now,detail:$detail}) as $mine
      | $old + {edition:$edition, updated_at:$now, editions:($eds + {($edition): {updated_at:$now, stages:$mine}}), stages:$mine}'
    if [[ -f $file ]]; then
      jq --arg edition "$edition" --arg stages "$stages" --arg name "$name" --arg status "$status" --arg detail "$detail" --arg now "$now" \
        ". as \$old | $jq_program" "$file" > "$tmp" || { rm -f -- "$tmp"; die 'Failed to write state file.'; }
    else
      jq -n --arg edition "$edition" --arg stages "$stages" --arg name "$name" --arg status "$status" --arg detail "$detail" --arg now "$now" \
        "{} as \$old | $jq_program" > "$tmp" || { rm -f -- "$tmp"; die 'Failed to write state file.'; }
    fi
  else
    oaos_python - "$(oaos_native_path "$file")" "$(oaos_native_path "$tmp")" "$name" "$status" "$detail" "$now" "$edition" "$stages" <<'PY' || { rm -f -- "$tmp"; die 'Failed to write state file.'; }
import json, os, sys
source, target, name, status, detail, now, edition, stage_names = sys.argv[1:]
state = {}
if os.path.isfile(source):
    with open(source, encoding="utf-8") as f:
        state = json.load(f)
editions = dict(state.get("editions") or {})
legacy_edition = state.get("edition", "personal")
if state.get("stages") is not None:
    editions[legacy_edition] = dict(updated_at=state.get("updated_at", now), stages=state["stages"])
mine = dict((editions.get(edition) or {}).get("stages") or {})
for stage in stage_names.split():
    mine.setdefault(stage, dict(status="pending", updated_at=now, detail=""))
mine[name] = dict(status=status, updated_at=now, detail=detail)
editions[edition] = dict(updated_at=now, stages=mine)
state.update(edition=edition, updated_at=now, editions=editions, stages=mine)
with open(target, "w", encoding="utf-8") as f:
    json.dump(state, f, indent=2, ensure_ascii=False)
    f.write("\n")
PY
  fi
  mv -f -- "$tmp" "$file"
  if [[ ${OAOS_PLATFORM:-} == windows-gitbash ]] && declare -F platform_secret_check >/dev/null; then
    platform_secret_check "$file" || return 3
  fi
}

run_root() {
  if [[ ${OAOS_DRY_RUN:-0} == 1 ]]; then
    info "Would run as root: $*"
    return 0
  fi
  if (( EUID == 0 )); then "$@"; return; fi
  if have_cmd sudo && sudo -n true >/dev/null 2>&1; then sudo -n "$@"; return; fi
  # Name the command so the owner can run it once with sudo, or ask an administrator.
  warn "Root access unavailable; item blocked: $*"
  return 3
}

check_os() {
  local id='' version=''
  if [[ -r /etc/os-release ]]; then
    # shellcheck disable=SC1091
    . /etc/os-release
    id=${ID:-}
    version=${VERSION_ID:-}
  fi
  if [[ $id != ubuntu || ! $version =~ ^(20\.04|22\.04|24\.04|26\.04)$ ]]; then
    warn "Ubuntu LTS is recommended; detected ${id:-unknown} ${version:-unknown}. Continuing."
  fi
}

# Architecture §6: run only from the official repository unless the owner opts in.
# oaos_repo_owner_check REPO_ROOT -> 0 official origin (or OAOS_ALLOW_FORK=1); 3 otherwise.
# OAOS_TEST_ORIGIN replaces the git read-back only when OAOS_TEST_MODE=1.
OAOS_OFFICIAL_REPO='openit-ai/open-agent-os'
oaos_repo_owner_check() {
  local origin='' path
  if [[ ${OAOS_TEST_MODE:-0} == 1 && -n ${OAOS_TEST_ORIGIN:-} ]]; then
    origin=$OAOS_TEST_ORIGIN
  elif have_cmd git; then
    origin=$(git -C "$1" remote get-url origin 2>/dev/null || true)
  fi
  path=$origin
  path=${path%/}
  path=${path%.git}
  case $path in
    https://github.com/*) path=${path#https://github.com/} ;;
    git@github.com:*) path=${path#git@github.com:} ;;
    ssh://git@github.com/*) path=${path#ssh://git@github.com/} ;;
    *) path='' ;;
  esac
  if [[ $path == "$OAOS_OFFICIAL_REPO" ]]; then return 0; fi
  if [[ ${OAOS_ALLOW_FORK:-0} == 1 ]]; then
    warn "Repository origin is not github.com/$OAOS_OFFICIAL_REPO; continuing because OAOS_ALLOW_FORK=1."
    return 0
  fi
  warn "Repository origin could not be confirmed as github.com/$OAOS_OFFICIAL_REPO. Clone the official repository, or set OAOS_ALLOW_FORK=1 to run a fork you have reviewed."
  return 3
}

# Telegram getMe without the token in argv: curl reads its URL from a config on stdin.
# Prints a short result (valid, HTTP <code>, rejected, network error); 0 only when valid.
oaos_telegram_get_me() {
  local response
  have_cmd curl || { printf 'curl unavailable'; return 1; }
  response=$(printf 'url = "https://api.telegram.org/bot%s/getMe"\n' "$1" |
    curl -sS --proto '=https' --max-time 15 -K - 2>/dev/null) || { printf 'network error'; return 1; }
  if [[ $response =~ \"ok\":[[:space:]]*true ]]; then printf 'valid'; return 0; fi
  if [[ $response =~ \"error_code\":[[:space:]]*([0-9]+) ]]; then printf 'HTTP %s' "${BASH_REMATCH[1]}"; else printf 'rejected'; fi
  return 1
}
# Telegram allowlists are numeric user IDs, comma-separated.
oaos_valid_user_ids() { [[ ${1//[[:space:]]/} =~ ^[0-9]+(,[0-9]+)*$ ]]; }
