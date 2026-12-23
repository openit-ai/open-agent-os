#!/usr/bin/env bash
# The Rust Project installer (`oaos install project`, docs/spec/oaos-cli.md §19) against the
# Shell installer (OAOS_INSTALL_SHELL=1, no binary): the same scenario runs once per
# implementation in its own HOME, and exit code, stdout, stderr, the install log, the stage
# states, every file under HOME (including the relocated system root OAOS_TEST_SYSTEM_ROOT and
# its symbolic links) and the external calls the mocks record must be identical after replacing
# the HOME path, log timestamps and the random portal callback secret.
# Runs on a Linux host (GNU stat). Needs OAOS_BIN (a built oaos); KEEP_TEMP=1 keeps the HOMEs.
# Every host command that changes something (sudo, systemctl, apt-get, ufw, certbot, mmctl,
# curl) is mocked; sudo runs only the commands a case lists in MOCK_SUDO_EXEC.
set -Eeuo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
[[ -x ${OAOS_BIN:-} ]] || { printf 'FAIL: OAOS_BIN is not an executable\n' >&2; exit 1; }
bin=$OAOS_BIN
temp_root=$(mktemp -d)
trap '[[ -n ${KEEP_TEMP:-} ]] || rm -rf -- "$temp_root"' EXIT
for name in ${!OAOS_@} ${!MATTERMOST_@} ${!OUTLINE_@}; do unset "$name"; done
export OAOS_BIN_OFFLINE=1 OAOS_ALLOW_FORK=1
unset HERMES_HOME SSH_CONNECTION XDG_CONFIG_HOME
install="$repo_root/editions/project/install.sh"
real_python=$(command -v python3)
cases=0

fail() { printf 'FAIL: %s\n' "$1" >&2; exit 1; }

# --- Mocks ---------------------------------------------------------------------------------
mirror="$temp_root/mirror"
mkdir -p "$mirror"
mocked=' sudo runuser systemctl loginctl ss ufw dpkg-query dpkg apt-get timedatectl hermes himalaya curl getent nginx certbot openssl psql pg_isready redis-cli gpg jq sshd '
for command_path in /usr/bin/* /bin/* /usr/sbin/*; do
  [[ -f $command_path || -L $command_path ]] || continue
  name=${command_path##*/}
  [[ -e $mirror/$name || -L $mirror/$name || $mocked == *" $name "* ]] || ln -s -- "$command_path" "$mirror/$name"
done
mock() { cat > "$mirror/$1"; chmod 700 "$mirror/$1"; }
mock sudo <<'SH'
#!/usr/bin/env bash
[[ $1 == -n ]] && shift
if [[ $1 == true ]]; then [[ ${MOCK_SUDO:-1} == 1 ]]; exit; fi
printf 'sudo %s\n' "$*" >> "$MOCK_LOG"
[[ ${MOCK_SUDO:-1} == 1 ]] || exit 1
case " ${MOCK_SUDO_EXEC:-} " in *" $1 "*) exec "$@" ;; esac
[[ -t 0 ]] || cat > /dev/null
exit 0
SH
mock runuser <<'SH'
#!/usr/bin/env bash
printf 'runuser %s\n' "$*" >> "$MOCK_LOG"
while (($#)) && [[ $1 != -- ]]; do shift; done
shift
exec "$@"
SH
mock systemctl <<'SH'
#!/usr/bin/env bash
printf 'systemctl %s\n' "$*" >> "$MOCK_LOG"
case $* in
  *is-enabled*certbot.timer*) [[ ${MOCK_CERTBOT_TIMER:-0} == 1 ]] ;;
  '--user is-enabled hermes-gateway') exit 0 ;;
  *is-enabled*|*is-active*) exit 1 ;;
  *) exit 0 ;;
esac
SH
mock loginctl <<'SH'
#!/usr/bin/env bash
printf 'yes\n'
SH
mock ss <<'SH'
#!/usr/bin/env bash
[[ -n ${MOCK_PORT:-} && $* == *":$MOCK_PORT"* ]] && printf 'LISTEN 0 4096 0.0.0.0:%s 0.0.0.0:*\n' "$MOCK_PORT"
exit 0
SH
mock ufw <<'SH'
#!/usr/bin/env bash
printf 'ufw %s\n' "$*" >> "$MOCK_LOG"
[[ $1 == status ]] && printf 'Status: inactive\n'
exit 0
SH
mock dpkg-query <<'SH'
#!/usr/bin/env bash
[[ ${MOCK_DPKG_ALL:-0} == 1 ]] || exit 1
case $* in *Version*) printf '10.0.0' ;; *) printf 'install ok installed' ;; esac
SH
mock dpkg <<'SH'
#!/usr/bin/env bash
printf 'amd64\n'
SH
mock apt-get <<'SH'
#!/usr/bin/env bash
printf 'apt-get %s\n' "$*" >> "$MOCK_LOG"
SH
mock timedatectl <<'SH'
#!/usr/bin/env bash
printf 'timedatectl %s\n' "$*" >> "$MOCK_LOG"
[[ $1 == show ]] && printf 'Etc/UTC\n'
exit 0
SH
mock psql <<'SH'
#!/usr/bin/env bash
printf 'psql %s\n' "$*" >> "$MOCK_LOG"
[[ $1 == --version ]] && printf 'psql (PostgreSQL) 16.4 (Ubuntu 16.4-1)\n'
exit 0
SH
mock pg_isready <<'SH'
#!/usr/bin/env bash
exit 0
SH
mock redis-cli <<'SH'
#!/usr/bin/env bash
printf 'PONG\n'
SH
mock gpg <<'SH'
#!/usr/bin/env bash
printf 'gpg %s\n' "$*" >> "$MOCK_LOG"
while (($#)); do [[ $1 == -o ]] && { : > "$2"; break; }; shift; done
SH
mock openssl <<'SH'
#!/usr/bin/env bash
case $1 in
  rand) printf '%064d\n' 7 ;;
  x509) [[ -f ${*: -1} ]] ;;
  *) exit 1 ;;
esac
SH
mock nginx <<'SH'
#!/usr/bin/env bash
printf 'nginx %s\n' "$*" >> "$MOCK_LOG"
SH
mock certbot <<'SH'
#!/usr/bin/env bash
printf 'certbot %s\n' "$*" >> "$MOCK_LOG"
while (($#)); do [[ $1 == -d ]] && domain=$2; shift; done
mkdir -p "$OAOS_TEST_SYSTEM_ROOT/etc/letsencrypt/live/$domain"
: > "$OAOS_TEST_SYSTEM_ROOT/etc/letsencrypt/live/$domain/fullchain.pem"
SH
mock getent <<'SH'
#!/usr/bin/env bash
if [[ ${MOCK_DNS:-} == ok ]]; then printf '203.0.113.10 STREAM %s\n203.0.113.10 DGRAM\n' "$2"; else printf '198.51.100.1 STREAM %s\n' "$2"; fi
SH
mock himalaya <<'SH'
#!/usr/bin/env bash
printf 'himalaya %s\n' "$*" >> "$MOCK_LOG"
[[ $1 == --version ]] && { printf 'himalaya 1.1.0 +imap +smtp\n'; exit 0; }
[[ ${MOCK_HIMALAYA_OK:-0} == 1 ]]
SH
# One Hermes mock for every stage (its own directory: the hermes cases run without it).
hbin="$temp_root/hermes-bin"
mkdir -p "$hbin"
cat > "$hbin/hermes" <<'SH'
#!/usr/bin/env bash
case $1:${2:-} in
  --version:) printf 'Hermes Agent v0\n' ;;
  config:get)
    case ${4:-} in
      model) printf 'configured-model\n' ;;
      TELEGRAM_BOT_TOKEN) printf '%s\n' "${MOCK_TG_TOKEN:-}" ;;
      TELEGRAM_ALLOWED_USERS) printf '%s\n' "${MOCK_TG_USERS:-}" ;;
      approvals.*) [[ -f $HOME/approvals ]] && grep -F "${4}=" "$HOME/approvals" | tail -n 1 | cut -d= -f2 ;;
    esac ;;
  config:set) printf '%s=%s\n' "$3" "$4" >> "$HOME/approvals"; printf 'hermes config set %s %s\n' "$3" "$4" >> "$MOCK_LOG" ;;
  chat:-Q) printf '%s\n' "${MOCK_CHAT_REPLY:-OK}" ;;
  gateway:status) [[ -f $HOME/gw.running ]] && printf '✓ User gateway service is running\n' || { printf '✗ User gateway service is stopped\n'; exit 1; } ;;
  gateway:install) : > "$HOME/gw.running"; printf 'hermes %s\n' "$*" >> "$MOCK_LOG" ;;
  gateway:restart) printf 'hermes gateway restart\n' >> "$MOCK_LOG" ;;
  cron:list) [[ ! -f $HOME/cron.jobs ]] || cat "$HOME/cron.jobs" ;;
  cron:create)
    printf 'hermes %s\n' "$*" >> "$MOCK_LOG"
    shift 2
    while (($#)); do [[ $1 == --name ]] && { printf '%s\n' "$2" >> "$HOME/cron.jobs"; exit 0; }; shift; done
    exit 1 ;;
  *) exit 1 ;;
esac
SH
chmod 700 "$hbin/hermes"
# curl: downloads (-o), Telegram/Mattermost/Outline APIs (config on stdin, -K -), the public
# IP, health endpoints. The token never reaches argv; the log keeps argv only.
mock curl <<'SH'
#!/usr/bin/env bash
printf 'curl %s\n' "$*" >> "$MOCK_LOG"
output='' args=" $* "
while (($#)); do [[ $1 == -o ]] && { output=$2; break; }; shift; done
if [[ -n $output ]]; then
  if [[ ${MOCK_INSTALLS_HERMES:-0} == 1 ]]; then
    printf 'mkdir -p "$HOME/.local/bin" && cp "$MOCK_HERMES" "$HOME/.local/bin/hermes"\n' > "$output"
  else
    printf '# mock download\n' > "$output"
  fi
  exit 0
fi
case $args in
  *api.ipify.org*) printf '203.0.113.10'; exit 0 ;;
  */api/portal/health*) [[ ${MOCK_HEALTH:-0} == 1 ]] && { printf '{"status": "ok", "apply": true}'; exit 0; }; exit 7 ;;
  *' -K - '*) ;;
  *) exit 7 ;;
esac
config=$(cat)
url=$(sed -n 's/^url = "\(.*\)"$/\1/p' <<< "$config")
mode=${MOCK_MODE:-good}
case $url in
  https://api.telegram.org/*) case $config in *"$MOCK_GOOD_TOKEN"*) printf '{"ok":true}' ;; *) printf '{"ok":false,"error_code":401}' ;; esac; exit 0 ;;
  */api/v4/users/me) [[ $mode == human ]] && body='{"is_bot": false}' || { [[ $mode == admin ]] && body='{"is_bot": true, "roles": "system_user system_admin"}' || body='{"is_bot": true, "roles": "system_user"}'; } ;;
  */api/v4/users/ids) [[ $config == *zzzzzzzzzzzzzzzzzzzzzzzzzz* ]] && body='[]' || body="[{\"id\": \"$(printf 'a%.0s' {1..26})\"}]" ;;
  */api/v4/users/me/teams) [[ $mode == teams2 ]] && body='[{"id":"t1"},{"id":"t2"}]' || body="[{\"id\": \"$(printf 't%.0s' {1..26})\"}]" ;;
  */api/auth.info)
    case $mode in
      outline-wrong) body='{"data":{"user":{"email":"other@example.com"}}}' ;;
      outline-admin) body='{"data":{"user":{"email":"bot@example.com","role":"admin"}}}' ;;
      *) body='{"data":{"user":{"email":"Bot@Example.com","role":"editor"}}}' ;;
    esac ;;
  *) exit 7 ;;
esac
printf '%s\n200' "$body"
SH
mmctl="$temp_root/mmctl"
cat > "$mmctl" <<SH
#!/usr/bin/env bash
printf 'mmctl %s\n' "\$*" >> "\$MOCK_LOG"
case "\$*" in
  *'user list'*) [[ \${MOCK_MM_ADMIN:-1} == 1 ]] && printf '[{"id":"$(printf 'm%.0s' {1..26})","is_bot":false},{"id":"$(printf 'b%.0s' {1..26})","is_bot":true}]' || printf '[]' ;;
  *ShowEmailAddress*) printf 'PrivacySettings.ShowEmailAddress: true\n' ;;
  *EnableEmailInvitations*) printf 'ServiceSettings.EnableEmailInvitations: false\n' ;;
esac
SH
chmod 700 "$mmctl"

# --- Runner --------------------------------------------------------------------------------
normalize() {
  "$real_python" -c '
import re, sys
home = sys.argv[1]
text = sys.stdin.read().replace(home, "HOME")
text = re.sub(r"(?m)^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9:]{8}[+-][0-9]{4} ", "", text)
text = re.sub(r"\.tmp\.[A-Za-z0-9]{6}", ".tmp.XXXXXX", text)
text = re.sub(r"corrupt-[0-9]+", "corrupt-N", text)
text = re.sub(r"OAOS_PORTAL_CALLBACK_SECRET=[0-9a-f]{64}", "OAOS_PORTAL_CALLBACK_SECRET=S", text)
sys.stdout.write(text)' "$1"
}
snapshot() {
  local home=$1 out=$2 file rel
  {
    printf 'exit %s\n' "$(cat "$home.code")"
    printf -- '--- stdout\n'; normalize "$home" < "$home.out"
    printf -- '--- stderr\n'; normalize "$home" < "$home.err"
    printf -- '--- mocks\n'; [[ ! -f $home.mock ]] || normalize "$home" < "$home.mock"
    printf -- '--- log\n'
    for file in "$home"/.oaos/logs/*.log; do [[ ! -f $file ]] || normalize "$home" < "$file"; done
    printf -- '--- state\n'
    if [[ -f $home/.oaos-install/state.json ]]; then
      "$real_python" -c 'import json,sys
try:
    s = json.load(open(sys.argv[1]))
except ValueError:
    print("invalid JSON"); sys.exit(0)
print(s.get("edition"), sorted(s.get("editions") or {}))
for k, v in ((s.get("editions") or {}).get("project") or {}).get("stages", {}).items():
    print(k, v.get("status"), v.get("detail"))' "$home/.oaos-install/state.json"
    fi
    printf -- '--- files\n'
    while IFS= read -r file; do
      rel=${file#"$home"/}
      if [[ -L $file ]]; then
        printf '%s -> %s\n' "$rel" "$(readlink "$file" | normalize "$home")"
      elif [[ $rel == *.db ]]; then
        printf '%s %s\n' "$rel" "$(stat -c %a "$file")"
      else
        printf '%s %s %s\n' "$rel" "$(stat -c %a "$file")" "$(normalize "$home" < "$file" | sha256sum | cut -c1-16)"
      fi
    done < <(find "$home" \( -path '*/.git/objects' -o -path '*/.git/logs' -o -path '*/.git/refs' -o -path '*/.oaos/logs' \
      -o -path '*/.oaos-install' -o -name __pycache__ \) -prune \
      -o \( -type f -o -type l \) ! -name index ! -name ORIG_HEAD ! -name COMMIT_EDITMSG ! -name '*.sample' -print | LC_ALL=C sort)
    if [[ -d $home/data/wiki/.git ]]; then
      printf -- '--- git wiki\n'
      git -C "$home/data/wiki" ls-tree -r --name-only HEAD 2>/dev/null || true
      git -C "$home/data/wiki" log --format='%an <%ae> %s' 2>/dev/null || true
    fi
  } > "$out"
}
# invoke NAME ENV... -- ARGS...: runs both implementations in their HOMEs and compares.
invoke() {
  local name=$1 impl home code envs=() mine=() item
  shift
  while (($#)) && [[ $1 != -- ]]; do envs+=("$1"); shift; done
  shift
  for impl in shell rust; do
    home="$temp_root/$impl/$name"
    mine=()
    for item in ${envs[@]+"${envs[@]}"}; do mine+=("${item//HOME\//$home/}"); done
    if [[ $impl == shell ]]; then mine+=(OAOS_INSTALL_SHELL=1); else mine+=(OAOS_BIN="$bin"); fi
    code=0
    env HOME="$home" PATH="$hbin:$mirror" MOCK_LOG="$home.mock" MOCK_HERMES="$hbin/hermes" "${mine[@]}" \
      bash "$install" ${1+"$@"} < /dev/null > "$home.out" 2> "$home.err" || code=$?
    printf '%s\n' "$code" > "$home.code"
    snapshot "$home" "$temp_root/$impl-$name.snap"
  done
  if ! diff -u "$temp_root/shell-$name.snap" "$temp_root/rust-$name.snap" >&2; then
    fail "Rust and Shell installers differ: $name ($*)"
  fi
  cases=$((cases + 1))
}
# run_case NAME SETUP ENV... -- ARGS...: SETUP (a function) prepares each fresh HOME first.
run_case() {
  local name=$1 setup=$2 impl home
  shift 2
  for impl in shell rust; do
    home="$temp_root/$impl/$name"
    mkdir -p "$home"
    chmod 700 "$home"
    HOME=$home "$setup"
  done
  invoke "$name" "$@"
}
again() { invoke "$@"; }  # a later step in the same HOMEs
none() { :; }
corrupt_state() { mkdir -p "$HOME/.oaos-install"; printf 'not JSON {\n' > "$HOME/.oaos-install/state.json"; }
plain_dir_wiki() { mkdir -p "$HOME/data/wiki"; printf 'mine\n' > "$HOME/data/wiki/notes.md"; }
gateway_unit() {
  mkdir -p "$HOME/.config/systemd/user"
  printf '[Service]\n' > "$HOME/.config/systemd/user/hermes-gateway.service"
}
running_gateway() { gateway_unit; : > "$HOME/gw.running"; }
telegram_done() {
  mkdir -p "$HOME/.oaos-install"
  printf '{"edition":"project","stages":{"telegram":{"status":"done"}}}\n' > "$HOME/.oaos-install/state.json"
}
stale_installer() {
  mkdir -p "$HOME/.oaos/cache"
  printf '# stale\n' > "$HOME/.oaos/cache/hermes-install.sh"
  touch -d '3 days ago' "$HOME/.oaos/cache/hermes-install.sh"
}
legacy_backup() {
  mkdir -p "$HOME/.hermes/scripts"
  "$real_python" - "$install" "$HOME/.hermes/scripts/oaos-daily-backup.sh" <<'PY'
import re, sys
text = open(sys.argv[1]).read()
legacy = re.search(r"legacy_backup_script\(\) \{\n  cat <<'EOF'\n(.*?)\nEOF\n", text, re.S).group(1) + "\n"
open(sys.argv[2], "w").write(legacy)
PY
}
operator_backup() { mkdir -p "$HOME/.hermes/scripts"; printf '#!/usr/bin/env bash\necho operator\n' > "$HOME/.hermes/scripts/oaos-daily-backup.sh"; }
hermes_env() { mkdir -p "$HOME/.hermes"; chmod 700 "$HOME/.hermes"; printf '%s\n' "$@" > "$HOME/.hermes/.env"; chmod 600 "$HOME/.hermes/.env"; }
stack_env() { mkdir -p "$HOME/oaos/stack"; chmod 700 "$HOME/oaos" "$HOME/oaos/stack"; printf '%s\n' "$@" > "$HOME/oaos/stack/.env"; chmod 600 "$HOME/oaos/stack/.env"; }
domains=(CHAT_DOMAIN=chat.example.com NOTE_DOMAIN=note.example.com PORTAL_DOMAIN=portal.example.com)
allowed=$(printf 'a%.0s' {1..26})
mm_token='mmbottoken0123456789abcdef'
ol_token='ol_api_agenttoken0123456789abcdefghijklmnopqr'
team_home() {
  stack_env "${domains[@]}" "MATTERMOST_TOKEN=$mm_token"
  hermes_env "MATTERMOST_ALLOWED_USERS=$allowed" OAOS_MAIL_ADDRESS=bot@example.com "OUTLINE_API_TOKEN=$ol_token"
}
team_no_allowlist() { team_home; sed -i '/^MATTERMOST_ALLOWED_USERS=/d' "$HOME/.hermes/.env"; }
team_unknown_id() { team_home; sed -i "s/^MATTERMOST_ALLOWED_USERS=.*/MATTERMOST_ALLOWED_USERS=$(printf 'z%.0s' {1..26})/" "$HOME/.hermes/.env"; }
team_no_mailbox() { team_home; sed -i '/^OAOS_MAIL_ADDRESS=/d' "$HOME/.hermes/.env"; }
team_own_skill() { team_home; mkdir -p "$HOME/.hermes/skills/outline-wiki"; printf 'owner copy\n' > "$HOME/.hermes/skills/outline-wiki/SKILL.md"; }
team_running() { team_home; running_gateway; }
ingress_home() {
  stack_env "${domains[@]}"
  hermes_env OAOS_MAIL_ADDRESS=bot@example.com
  mkdir -p "$HOME/sys"
}
ingress_no_email() { stack_env "${domains[@]}"; hermes_env X=1; mkdir -p "$HOME/sys"; }
ingress_operator_vhost() { ingress_home; mkdir -p "$HOME/sys/etc/nginx/sites-available"; printf 'server {}\n' > "$HOME/sys/etc/nginx/sites-available/oaos-chat.conf"; }
mail_legacy() {
  stack_env NOTE_DOMAIN=note.example.com OAOS_MAIL_PASSWORD=abcdefghijklmnop
  hermes_env OAOS_MAIL_ADDRESS=bot@example.com OAOS_MAIL_IMAP_HOST=127.0.0.1 OAOS_MAIL_SMTP_HOST=127.0.0.1
}
mail_other_domain() { hermes_env OAOS_MAIL_ADDRESS=bot@example.com; }
mail_no_password() { hermes_env OAOS_MAIL_ADDRESS=bot@gmail.com; }
mail_bad_password() { hermes_env OAOS_MAIL_ADDRESS=bot@gmail.com 'OAOS_MAIL_PASSWORD="two words"'; }
portal_home() {
  stack_env "${domains[@]}"
  hermes_env "MATTERMOST_TOKEN=$mm_token" OAOS_MAIL_ADDRESS=bot@example.com
  mkdir -p "$HOME/.oaos-install" "$HOME/sys/etc/nginx/sites-available" "$HOME/sys/var/www/oaos-portal"
  printf '{"edition": "project", "stages": {"team": {"status": "done"}}, "editions": {"project": {"stages": {"team": {"status": "done"}}}}}\n' > "$HOME/.oaos-install/state.json"
  printf '# OAOS Project managed vhost\nlocation /api/portal/ {}\n' > "$HOME/sys/etc/nginx/sites-available/oaos-portal.conf"
  printf '<!-- OAOS Project managed portal -->\nold page\n' > "$HOME/sys/var/www/oaos-portal/index.html"
}
portal_old_vhost() { portal_home; printf '# OAOS Project managed vhost\n# old\n' > "$HOME/sys/etc/nginx/sites-available/oaos-portal.conf"; }
portal_team_pending() { portal_home; rm -f "$HOME/.oaos-install/state.json"; }

good_tg=(MOCK_GOOD_TOKEN=123456789:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA MOCK_TG_TOKEN=123456789:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA)
tm=(OAOS_TEST_MODE=1)
prep=("${tm[@]}" MOCK_SUDO_EXEC=ufw)
team=("${tm[@]}" "OAOS_TEST_MMCTL=$mmctl" MOCK_SUDO_EXEC=runuser)
ingress=("${tm[@]}" OAOS_TEST_SYSTEM_ROOT=HOME/sys 'MOCK_SUDO_EXEC=install cat tee ln nginx openssl certbot systemctl' MOCK_CERTBOT_TIMER=1 OAOS_DNS_TIMEOUT=0)
portal=("${tm[@]}" OAOS_TEST_SYSTEM_ROOT=HOME/sys "OAOS_TEST_MMCTL=$mmctl" 'MOCK_SUDO_EXEC=runuser cat tee test' OAOS_TEST_PORTAL_PORT=18790 MOCK_HEALTH=1)

# --- Options and entry ---------------------------------------------------------------------
run_case help none -- --help
run_case unknown-option none -- --bogus
run_case stage-missing none -- --stage
run_case stage-invalid none -- --stage 'wiki;x'
run_case stage-unknown none -- --stage wiki,nope
run_case timezone-invalid none -- --timezone 'Asia/Se oul'
run_case status-fresh none -- --status
run_case status-corrupt corrupt_state -- --status
run_case fork-refused none OAOS_ALLOW_FORK=0 OAOS_TEST_MODE=1 OAOS_TEST_ORIGIN=https://github.com/someone/open-agent-os.git -- --stage wiki
run_case official-origin none OAOS_ALLOW_FORK=0 OAOS_TEST_MODE=1 OAOS_TEST_ORIGIN=git@github.com:openit-ai/open-agent-os.git -- --stage wiki
run_case macos-blocked none OAOS_TEST_MODE=1 OAOS_TEST_PLATFORM=macos -- --stage wiki
run_case test-platform-without-test-mode none OAOS_TEST_PLATFORM=macos -- --status
run_case dry-run none -- --dry-run
run_case dry-run-selected none OAOS_BASE_DOMAIN=example.com -- --dry-run --stage stack,ingress,mail --skip-verify

# --- wiki, harness, cron -------------------------------------------------------------------
run_case wiki-harness none -- --stage wiki,harness
again wiki-harness -- --stage wiki,harness
again wiki-harness -- --stage wiki,harness --recheck
run_case wiki-not-git plain_dir_wiki -- --stage wiki
run_case corrupt-recover corrupt_state -- --stage harness
run_case cron none -- --stage cron
again cron -- --stage cron --recheck
run_case cron-legacy legacy_backup -- --stage cron
run_case cron-operator operator_backup -- --stage cron

# --- prep (G0) -----------------------------------------------------------------------------
run_case prep-small none "${prep[@]}" OAOS_TEST_HOST_FACTS='1 4000000 30000000' -- --stage prep
run_case prep-small-allowed none "${prep[@]}" OAOS_TEST_HOST_FACTS='1 4000000 30000000' OAOS_ALLOW_SMALL_HOST=1 -- --stage prep
run_case prep-warn none "${prep[@]}" OAOS_TEST_HOST_FACTS='2 8000000 100000000' -- --stage prep
run_case prep-port none "${prep[@]}" OAOS_TEST_HOST_FACTS='4 16000000 200000000' MOCK_PORT=8065 -- --stage prep
run_case prep-ufw none "${prep[@]}" OAOS_TEST_HOST_FACTS='4 16000000 200000000' SSH_CONNECTION='198.51.100.2 50000 203.0.113.10 2222' MOCK_DPKG_ALL=1 -- --stage prep --timezone Asia/Seoul
run_case prep-no-root none "${prep[@]}" OAOS_TEST_HOST_FACTS='bad' MOCK_SUDO=0 OAOS_UFW_ENABLE=0 -- --stage prep

# --- hermes, llm, telegram, gateway --------------------------------------------------------
run_case hermes-approval stale_installer PATH="$mirror" -- --stage hermes
run_case hermes-checksum stale_installer PATH="$mirror" OAOS_HERMES_INSTALLER_SHA256=0000 -- --yes --stage hermes
run_case hermes-yes stale_installer PATH="$mirror" -- --yes --stage hermes
# §19 D-P1: a Hermes installed by the hermes stage is found by the later stages of the same run.
run_case hermes-then-llm none PATH="$mirror" MOCK_INSTALLS_HERMES=1 -- --yes --stage hermes,llm,harness
run_case llm none -- --stage llm
run_case llm-refused none MOCK_CHAT_REPLY='not ok' -- --stage llm
run_case telegram none "${good_tg[@]}" MOCK_TG_USERS='12345, 67890' -- --stage telegram
run_case telegram-restart running_gateway "${good_tg[@]}" MOCK_TG_USERS=1 -- --stage telegram
run_case telegram-rejected none MOCK_GOOD_TOKEN=x MOCK_TG_TOKEN=987654321:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB -- --stage telegram
run_case telegram-allowlist none "${good_tg[@]}" MOCK_TG_USERS=@someone -- --stage telegram
run_case gateway-waits none -- --stage gateway
run_case gateway telegram_done -- --stage gateway
again gateway -- --stage gateway --recheck

# --- team (G7, G8) -------------------------------------------------------------------------
run_case team team_home "${team[@]}" -- --stage team
again team "${team[@]}" -- --stage team --recheck
run_case team-restart team_running "${team[@]}" -- --stage team
run_case team-human team_home "${team[@]}" MOCK_MODE=human -- --stage team
run_case team-admin team_home "${team[@]}" MOCK_MODE=admin -- --stage team
run_case team-outline-wrong team_home "${team[@]}" MOCK_MODE=outline-wrong -- --stage team
run_case team-outline-admin team_home "${team[@]}" MOCK_MODE=outline-admin -- --stage team
run_case team-allowlist team_no_allowlist "${team[@]}" -- --stage team
run_case team-allowlist-env team_no_allowlist "${team[@]}" "OAOS_MATTERMOST_ALLOWED_USERS=$allowed" -- --stage team
run_case team-unknown-id team_unknown_id "${team[@]}" -- --stage team
run_case team-no-mailbox team_no_mailbox "${team[@]}" -- --stage team
run_case team-own-skill team_own_skill "${team[@]}" -- --stage team
run_case team-no-admin team_home "${team[@]}" MOCK_MM_ADMIN=0 -- --stage team
run_case team-env-token team_home "${team[@]}" OAOS_OUTLINE_API_TOKEN=ignored MATTERMOST_TOKEN=from-env -- --stage team

# --- ingress (G6) --------------------------------------------------------------------------
run_case ingress-dns ingress_home "${ingress[@]}" -- --stage ingress
again ingress-dns "${ingress[@]}" MOCK_DNS=ok -- --recheck --stage ingress
printf '    listen 443 ssl; # managed by Certbot\n' | tee -a "$temp_root/shell/ingress-dns/sys/etc/nginx/sites-available/oaos-note.conf" \
  >> "$temp_root/rust/ingress-dns/sys/etc/nginx/sites-available/oaos-note.conf"
again ingress-dns "${ingress[@]}" MOCK_DNS=ok -- --recheck --stage ingress
for impl in shell rust; do sed -i 's/^CHAT_DOMAIN=.*/CHAT_DOMAIN=team.example.com/' "$temp_root/$impl/ingress-dns/oaos/stack/.env"; done
again ingress-dns "${ingress[@]}" MOCK_DNS=ok -- --recheck --stage ingress
run_case ingress-no-email ingress_no_email "${ingress[@]}" -- --stage ingress
run_case ingress-operator-vhost ingress_operator_vhost "${ingress[@]}" MOCK_DNS=ok -- --stage ingress
run_case ingress-no-timer ingress_home "${ingress[@]}" MOCK_DNS=ok MOCK_CERTBOT_TIMER=0 -- --stage ingress

# --- mail (G9) -----------------------------------------------------------------------------
run_case mail-legacy mail_legacy OAOS_MAIL_TIMEOUT=3 OAOS_MAIL_PASSWORD=from-argv -- --stage mail
run_case mail-none none -- --stage mail
run_case mail-other-domain mail_other_domain -- --stage mail
run_case mail-no-password mail_no_password -- --stage mail
run_case mail-bad-password mail_bad_password -- --stage mail
run_case mail-invalid none OAOS_MAIL_ADDRESS='not an address' -- --stage mail

# --- stack (gate and host checks; the services themselves are mocked) ---------------------
run_case stack-no-domain none MOCK_DPKG_ALL=1 -- --stage stack
run_case stack-base-domain none MOCK_DPKG_ALL=1 OAOS_BASE_DOMAIN=example.com -- --stage stack

# --- portal (ADR 0002) ---------------------------------------------------------------------
run_case portal-old-vhost portal_old_vhost "${portal[@]}" -- --stage portal --recheck --skip-verify
run_case portal-team-pending portal_team_pending "${portal[@]}" -- --stage portal
run_case portal portal_home "${portal[@]}" -- --stage portal --recheck --skip-verify
again portal "${portal[@]}" -- --stage portal --recheck --skip-verify
run_case portal-two-teams portal_home "${portal[@]}" MOCK_MODE=teams2 -- --stage portal
# The oaos-portal binary (docs/spec/project-portal.md §8): OAOS_PORTAL_BIN, a release asset in the
# cache that matches the lock, and every case without a verified binary (Python fallback). The
# stand-in binary records its calls in the mock log.
fake_portal="$temp_root/fake-oaos-portal"
cat > "$fake_portal" <<'SH'
#!/usr/bin/env bash
printf 'oaos-portal %s\n' "$*" >> "$MOCK_LOG"
SH
chmod 700 "$fake_portal"
case $(uname -m) in x86_64|amd64) portal_asset=oaos-portal-x86_64-unknown-linux-musl ;; *) portal_asset=oaos-portal-aarch64-unknown-linux-musl ;; esac
portal_lock_cache() {
  portal_home
  mkdir -p "$HOME/bin-cache/vtest"
  cp "$fake_portal" "$HOME/bin-cache/vtest/$portal_asset"
  chmod 700 "$HOME/bin-cache" "$HOME/bin-cache/vtest" "$HOME/bin-cache/vtest/$portal_asset"
  printf '# version vtest\n%s  %s\n' "$(sha256sum < "$fake_portal" | cut -c1-64)" "$portal_asset" > "$HOME/oaos-bin.lock"
}
portal_lock_tampered() { portal_lock_cache; printf 'tampered\n' >> "$HOME/bin-cache/vtest/$portal_asset"; }
portal_lock_no_asset() { portal_home; printf '# version vtest\n' > "$HOME/oaos-bin.lock"; }
lock=(OAOS_BIN_LOCK=HOME/oaos-bin.lock OAOS_BIN_CACHE=HOME/bin-cache)
# expect_program CASE binary|python: both implementations left that ExecStart and program.
expect_program() {
  local impl home unit
  for impl in shell rust; do
    home="$temp_root/$impl/$1"
    unit="$home/.config/systemd/user/oaos-portal.service"
    [[ $(grep -c '^ExecStart=' "$unit") == 1 ]] || fail "$impl $1: not one ExecStart"
    if [[ $2 == binary ]]; then
      grep -Fqx 'ExecStart=%h/oaos/portal/bin/oaos-portal' "$unit" && [[ -x $home/oaos/portal/bin/oaos-portal && ! -e $home/oaos/portal/bin/oaos-portal.py ]] &&
        cmp -s "$fake_portal" "$home/oaos/portal/bin/oaos-portal" && grep -Fqx 'oaos-portal --init' "$home.mock" || fail "$impl $1: the binary was not installed and initialised"
    else
      grep -Fqx 'ExecStart=/usr/bin/python3 -I %h/oaos/portal/bin/oaos-portal.py' "$unit" && [[ ! -e $home/oaos/portal/bin/oaos-portal ]] &&
        cmp -s "$repo_root/editions/project/portal/server.py" "$home/oaos/portal/bin/oaos-portal.py" &&
        grep -Fq 'using the Python server.py' "$home.err" || fail "$impl $1: not the reported Python fallback"
    fi
  done
}
expect_program portal python
run_case portal-binary portal_home "${portal[@]}" "OAOS_PORTAL_BIN=$fake_portal" -- --stage portal --recheck --skip-verify
expect_program portal-binary binary
again portal-binary "${portal[@]}" "OAOS_PORTAL_BIN=$fake_portal" -- --stage portal --recheck --skip-verify
# Upgrade of the Python install above, then back to the fallback when no binary is verified.
again portal "${portal[@]}" "OAOS_PORTAL_BIN=$fake_portal" -- --stage portal --recheck --skip-verify
expect_program portal binary
again portal "${portal[@]}" -- --stage portal --recheck --skip-verify
expect_program portal python
run_case portal-bin-missing portal_home "${portal[@]}" OAOS_PORTAL_BIN=HOME/absent -- --stage portal --recheck --skip-verify
expect_program portal-bin-missing python
run_case portal-lock-cache portal_lock_cache "${portal[@]}" "${lock[@]}" -- --stage portal --recheck --skip-verify
expect_program portal-lock-cache binary
run_case portal-lock-tampered portal_lock_tampered "${portal[@]}" "${lock[@]}" -- --stage portal --recheck --skip-verify
expect_program portal-lock-tampered python
for impl in shell rust; do [[ ! -e $temp_root/$impl/portal-lock-tampered/bin-cache/vtest/$portal_asset ]] || fail "$impl kept a cache entry that does not match the lock"; done
run_case portal-lock-no-asset portal_lock_no_asset "${portal[@]}" "${lock[@]}" -- --stage portal --recheck --skip-verify
expect_program portal-lock-no-asset python

# --- verify --------------------------------------------------------------------------------
run_case verify none OAOS_VERIFY_RETRY_SLEEP=0 -- --stage verify

grep -Fq 'llm done.' "$temp_root/shell/hermes-then-llm.out" || fail 'llm did not find the Hermes the hermes stage installed (D-P1)'
printf 'PASS: Rust and Shell Project installers agree on %s runs (exit code, stdout, stderr, log, state, files, external calls)\n' "$cases"
