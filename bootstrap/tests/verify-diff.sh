#!/usr/bin/env bash
# The Rust verifiers (`oaos verify personal|project`, docs/spec/oaos-cli.md §20) against the Shell
# verifiers (OAOS_VERIFY_SHELL=1, no binary): the same scenario runs once per implementation in
# its own HOME, and exit code, stdout (table or JSON), stderr, the install log, the files the run
# leaves under HOME and the external calls the mocks record must be identical after replacing
# the HOME path, timestamps, the backup archive name and commit IDs. The Rust side runs through
# the Shell verifier's delegation (`OAOS_BIN`), and a call-logging wrapper proves that every
# Rust run reached `oaos verify personal` / `oaos verify project`.
# Personal covers the Linux, macOS (OAOS_TEST_MODE lane, `stat -f`/`sysctl`/`lsof` mocks) and
# Windows Git Bash (cygpath / PowerShell / netstat / native Git and Python mocks) lanes; Project
# covers Linux. Runs on a Linux host. Needs OAOS_BIN (a built oaos); KEEP_TEMP=1 keeps the HOMEs.
# Every host command (systemctl, loginctl, launchctl, sudo, curl, getent, ...) is mocked.
set -Eeuo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
[[ -x ${OAOS_BIN:-} ]] || { printf 'FAIL: OAOS_BIN is not an executable\n' >&2; exit 1; }
bin=$OAOS_BIN
temp_root=$(mktemp -d)
trap '[[ -n ${KEEP_TEMP:-} ]] || rm -rf -- "$temp_root"' EXIT
for name in ${!OAOS_@}; do unset "$name"; done
export OAOS_BIN_OFFLINE=1
unset HERMES_HOME MSYSTEM LOCALAPPDATA APPDATA XDG_CONFIG_HOME SUDO_USER
real_python=$(command -v python3)
real_git=$(command -v git)
real_stat=$(command -v stat)
cases=0

fail() { printf 'FAIL: %s\n' "$1" >&2; exit 1; }

# --- The oaos call-logging wrapper ---------------------------------------------------------
wrapper="$temp_root/oaos-logged"
cat > "$wrapper" <<SH
#!/usr/bin/env bash
printf '%s\n' "\$*" >> "$temp_root/oaos-calls.log"
exec "$bin" "\$@"
SH
chmod 700 "$wrapper"

# --- Mocks ---------------------------------------------------------------------------------
# A PATH mirror of the host tools without the commands each scenario provides as mocks.
mirror="$temp_root/mirror"
mkdir -p "$mirror"
for command_path in /usr/bin/* /bin/*; do
  [[ -f $command_path || -L $command_path ]] || continue
  name=${command_path##*/}
  case $name in
    hermes|himalaya|jq|systemctl|loginctl|launchctl|ss|lsof|netstat|curl|sudo|getent|openssl|nginx|ufw|pg_isready|redis-cli|runuser|psql|sysctl|git|stat|df|sleep) continue ;;
  esac
  [[ -e $mirror/$name || -L $mirror/$name ]] || ln -s -- "$command_path" "$mirror/$name"
done
mocks="$temp_root/mocks"
mkdir -p "$mocks"
# log NAME ARGS...: one line per external call (secrets never reach argv, so argv is safe to log).
cat > "$mocks/log.sh" <<'SH'
log() { printf '%s\n' "$*" | tr -d '\r' >> "$MOCK_LOG"; }
SH
mock() { # mock NAME BODY: a mock that logs its arguments, then runs BODY.
  printf '#!/usr/bin/env bash\n. "%s/log.sh"\nlog %s "$*"\n%s\n' "$mocks" "$1" "$2" > "$mocks/$1"
  chmod 700 "$mocks/$1"
}
mock git 'exec "$REAL_GIT" "$@"'
mock df 'exec /bin/df "$@"'
mock sleep 'exec /bin/sleep "$@"'
mock systemctl 'case $* in *is-enabled*certbot*) [[ ${MOCK_CERTBOT:-0} == 1 ]] ;; *"is-active --quiet"*) [[ ${MOCK_SERVICES:-0} == 1 ]] ;; *) [[ ${MOCK_SYSTEMCTL:-0} == 0 ]] ;; esac'
mock loginctl 'printf "%s\n" "${MOCK_LINGER:-yes}"'
mock launchctl '[[ $1 == list ]] && { [[ ${MOCK_LAUNCHD:-1} == 1 ]] && printf "123 0 ai.openit.oaos.gateway-watchdog\n456 0 ai.hermes.gateway\n"; }; exit 0'
mock ss '[[ -z ${MOCK_LISTENER:-} ]] || printf "LISTEN 0 128 %s *:*\n" "$MOCK_LISTENER"'
mock lsof '[[ -z ${MOCK_LISTENER:-} ]] && exit 1; printf "COMMAND PID USER FD TYPE DEVICE SIZE/OFF NODE NAME\npython 1 me 3u IPv4 0 0t0 TCP %s (LISTEN)\n" "$MOCK_LISTENER"'
mock netstat 'printf "\r\nActive Connections\r\n\r\n  Proto  Local Address  Foreign Address  State  PID\r\n"; [[ -z ${MOCK_LISTENER:-} ]] || printf "  TCP    %s  0.0.0.0:0  LISTENING  42\r\n" "$MOCK_LISTENER"'
mock sysctl 'case $* in "-n hw.memsize") printf "17179869184\n" ;; vm.swapusage) printf "vm.swapusage: total = %s  used = 0.00M  free = 0.00M\n" "${MOCK_SWAP:-2048.00M}" ;; *) exit 1 ;; esac'
mock getent 'printf "%s STREAM %s\n" "${MOCK_DNS_IP:-203.0.113.7}" "$2"'
mock pg_isready 'exit 0'
mock redis-cli 'printf "PONG\n"'
mock ufw 'printf "Status: active\n\nTo Action From\n22/tcp ALLOW Anywhere\n80 ALLOW Anywhere\n%s\n" "${MOCK_UFW_443:-443/tcp ALLOW Anywhere}"'
mock openssl '[[ ${MOCK_TLS:-1} == 1 ]]'
mock nginx '[[ $1 == -t ]]'
mock runuser 'while (($#)) && [[ $1 != -- ]]; do shift; done; shift; exec "$@"'
mock psql 'printf "%s\n" "${MOCK_PG_LISTEN:-localhost}"'
# sudo: no root unless MOCK_SUDO=1; then the listed commands run as this account.
mock sudo '[[ $1 == -n ]] && shift; [[ $1 == true ]] && { [[ ${MOCK_SUDO:-0} == 1 ]]; exit; }; [[ ${MOCK_SUDO:-0} == 1 ]] || exit 1; exec "$@"'
# stat (not logged: the Shell fallback reads modes with it, Rust in-process): macOS
# `stat -f %Lp|%u` on this Linux host; the system files the Project verifier reads as root.
cat > "$mocks/stat" <<'SH'
#!/usr/bin/env bash
if [[ $1 == -f ]]; then fmt=${2//%Lp/%a}; exec "$REAL_STAT" -c "$fmt" "$3"; fi
case $* in
  *'%a %U'*/etc/oaos/*|*'%a %U'*/opt/mattermost/*) printf '%s\n' "${MOCK_SYS_MODE:-600 root}" ;;
  *) exec "$REAL_STAT" "$@" ;;
esac
SH
chmod 700 "$mocks/stat"
# One Hermes mock for every scenario.
mock hermes '
case $1:${2:-} in
  doctor:)
    case ${MOCK_DOCTOR:-clean} in
      clean) exit 0 ;;
      advisory) printf "\033[33m⚠ advisory\033[0m\n1 issue(s) to address\n" >&2; exit 1 ;;
      failed) printf "✗ broken\n1 issue(s) to address\n"; exit 1 ;;
      no_summary) printf "⚠ advisory without summary\n" >&2; exit 1 ;;
    esac ;;
  chat:-Q) printf "%s\n" "${MOCK_CHAT:-OK}" ;;
  gateway:status)
    case ${MOCK_GATEWAY:-running} in
      running) printf "✓ User gateway service is running\n✓ Scheduled Task registered: Hermes_Gateway\n" ;;
      stopped) printf "✗ User gateway service is stopped\n"; exit 1 ;;
    esac ;;
  cron:list) printf "%s\n" "${MOCK_CRON:-oaos-daily-backup}" ;;
  config:get)
    case ${4:-} in
      TELEGRAM_BOT_TOKEN) printf "%s\n" "${MOCK_TG_TOKEN:-}" ;;
      TELEGRAM_ALLOWED_USERS) printf "%s\n" "${MOCK_TG_USERS:-12345,67890}" ;;
      approvals.*) printf "%s\n" "${MOCK_APPROVAL:-deny}" ;;
    esac ;;
  backup:--output)
    target=$3
    if [[ $target == C:\\* ]]; then target=${target#C:\\}; target=/${target//\\//}; fi
    case ${MOCK_BACKUP:-success} in
      success) printf "archive\n" > "$target" ;;
      skipped) printf "archive\n" > "$target"; printf "Archive kept, but 2 FILE(S) COULD NOT BE ADDED:\nPRIVATE: denied\n" >&2; exit 1 ;;
      missing) printf "1 file(s) could not be added\n" >&2; exit 1 ;;
      unreported) printf "archive\n" > "$target"; printf "unexpected\n" >&2; exit 1 ;;
    esac ;;
  *) exit 1 ;;
esac'
# curl: Telegram getMe and the Project APIs read a config on stdin (never logged: it holds tokens).
cat > "$mocks/curl" <<'SH'
#!/usr/bin/env bash
printf 'curl %s\n' "$*" >> "$MOCK_LOG"
if [[ " $* " == *" -K - "* ]]; then
  config=$(cat)
  url=$(sed -n 's/^url = "\(.*\)"$/\1/p' <<< "$config")
  me=${MOCK_MM_ME:-}; [[ -n $me ]] || me='{"is_bot":true,"roles":"system_user"}'
  info=${MOCK_OL_INFO:-}; [[ -n $info ]] || info='{"data":{"user":{"email":"bot@example.com","role":"member"}}}'
  case $url in
    https://api.telegram.org/bot*) if [[ $config == *"${MOCK_GOOD_TOKEN:-none}"* ]]; then printf '{"ok":true}'; else printf '{"ok":false,"error_code":401}'; fi ;;
    */api/v4/users/me) printf '%s\n200' "$me" ;;
    */api/v4/users/ids) printf '%s\n200' "${MOCK_MM_IDS:-[]}" ;;
    */api/auth.info) printf '%s\n%s' "$info" "${MOCK_OL_CODE:-200}" ;;
    *) exit 7 ;;
  esac
  exit 0
fi
url=${!#}
case $url in
  https://api.ipify.org) printf '%s' "${MOCK_PUBLIC_IP:-203.0.113.7}" ;;
  http://127.0.0.1:8065/api/v4/system/ping) [[ ${MOCK_SERVICES:-0} == 1 ]] && printf '{"status":"OK"}' || exit 7 ;;
  http://127.0.0.1:3000/_health) [[ ${MOCK_SERVICES:-0} == 1 ]] || exit 7 ;;
  http://127.0.0.1:*/api/portal/health|https://*/api/portal/health) [[ ${MOCK_SERVICES:-0} == 1 ]] && printf '{"status": "ok", "apply": "on"}' || exit 22 ;;
  https://*/) [[ ${MOCK_SERVICES:-0} == 1 ]] || exit 6 ;;
  *) exit 7 ;;
esac
SH
chmod 700 "$mocks/curl"

# Windows Git Bash natives: POSIX paths must not reach them.
wbin="$temp_root/windows-bin"
mkdir -p "$wbin"
cat > "$wbin/cygpath" <<'SH'
#!/usr/bin/env bash
case $1 in
  -w) path=${2#/}; printf 'C:\\%s\n' "${path//\//\\}" ;;
  -u) path=${2#C:\\}; printf '/%s\n' "${path//\\//}" ;;
  *) exit 1 ;;
esac
SH
cat > "$wbin/python3" <<'SH'
#!/usr/bin/env bash
args=()
for arg in "$@"; do
  case $arg in
    C:\\*) arg=${arg#C:\\}; arg=/${arg//\\//} ;;
    /tmp/*) printf 'POSIX path reached native Python: %s\n' "$arg" >&2; exit 90 ;;
  esac
  args+=("$arg")
done
exec "$REAL_PYTHON" "${args[@]}"
SH
cat > "$wbin/git" <<'SH'
#!/usr/bin/env bash
printf 'git %s\n' "$*" >> "$MOCK_LOG"
args=()
for arg in "$@"; do
  case $arg in
    C:\\*) arg=${arg#C:\\}; arg=/${arg//\\//} ;;
    /tmp/*) printf 'POSIX path reached native Git: %s\n' "$arg" >&2; exit 92 ;;
  esac
  args+=("$arg")
done
exec "$REAL_GIT" "${args[@]}"
SH
cat > "$wbin/powershell.exe" <<'SH'
#!/usr/bin/env bash
printf 'powershell %s\n' "$(printf '%s' "$*" | tr '\n' ' ' | cut -c1-90)" >> "$MOCK_LOG"
case $* in
  *TotalPhysicalMemory*) printf '8388608\r\n' ;;
  *Win32_PageFileUsage*) printf '%s\r\n' "${MOCK_PAGEFILE:-4096}" ;;
  *User.Value*) printf 'S-1-5-21-1000\r\n' ;;
  *Get-Acl*) [[ ${MOCK_ACL:-0} == 0 ]] ;;
  *) exit 1 ;;
esac
SH
cat > "$wbin/schtasks.exe" <<'SH'
#!/usr/bin/env bash
printf 'schtasks %s\n' "$*" >> "$MOCK_LOG"
[[ $MSYS2_ARG_CONV_EXCL == '*' ]] && printf '<Task><Triggers><LogonTrigger></LogonTrigger></Triggers></Task>\n'
SH
printf '#!/usr/bin/env bash\nexit 0\n' > "$wbin/icacls.exe"
chmod 700 "$wbin/"*

# --- Runner --------------------------------------------------------------------------------
# normalize HOME < text: HOME (and its mocked Windows spellings), log timestamps, the backup
# archive's time and process ID, and commit IDs become fixed tokens.
normalize() {
  "$real_python" -c '
import re, sys
home = sys.argv[1]
native = "C:\\" + home.lstrip("/").replace("/", "\\")
text = sys.stdin.read()
for form in (native.replace("\\", "\\\\"), native, home):
    text = text.replace(form, "HOME")
text = re.sub(r"(?m)^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9:]{8}[+-][0-9]{4} ", "", text)
text = re.sub(r"hermes-verify-[0-9]{14}-[0-9]+\.zip", "hermes-verify-N.zip", text)
text = re.sub(r"\b[0-9a-f]{40}\b", "SHA", text)
sys.stdout.write(text)' "$1"
}
snapshot() {
  local home=$1 out=$2 file rel
  {
    printf 'exit %s\n' "$(cat "$home.code")"
    printf -- '--- stdout\n'; normalize "$home" < "$home.out"
    printf -- '--- stderr\n'; normalize "$home" < "$home.err"
    printf -- '--- calls\n'; [[ ! -f $home.mock ]] || normalize "$home" < "$home.mock"
    printf -- '--- log\n'
    for file in "$home"/.oaos/logs/*.log; do [[ ! -f $file ]] || normalize "$home" < "$file"; done
    printf -- '--- files\n'
    while IFS= read -r file; do
      rel=${file#"$home"/}
      printf '%s %s\n' "$(normalize "$home" <<< "$rel")" "$("$real_stat" -c %a "$file")"
    done < <(find "$home" \( -name .git -o -name wiki.git -o -path '*/.oaos/logs' \) -prune -o -type f -print | LC_ALL=C sort)
  } > "$out"
}
# invoke NAME VERIFIER ENV... -- ARGS...: runs both implementations in their HOMEs and compares.
invoke() {
  local name=$1 verifier=$2 impl home code envs=() mine=() item before
  shift 2
  while (($#)) && [[ $1 != -- ]]; do envs+=("$1"); shift; done
  shift
  for impl in shell rust; do
    home="$temp_root/$impl/$name"
    mine=()
    for item in ${envs[@]+"${envs[@]}"}; do mine+=("${item//HOME\//$home/}"); done
    if [[ $impl == shell ]]; then mine+=(OAOS_VERIFY_SHELL=1); else mine+=(OAOS_BIN="$wrapper"); fi
    rm -f -- "$home.mock"
    before=$(grep -c "^verify $verify_word" "$temp_root/oaos-calls.log" 2>/dev/null || true)
    code=0
    env HOME="$home" MOCK_LOG="$home.mock" REAL_PYTHON="$real_python" REAL_GIT="$real_git" REAL_STAT="$real_stat" \
      OAOS_VERIFY_RETRY_SLEEP=0 "${mine[@]}" bash "$repo_root/bootstrap/verify/$verifier" ${1+"$@"} \
      < /dev/null > "$home.out" 2> "$home.err" || code=$?
    printf '%s\n' "$code" > "$home.code"
    if [[ $impl == rust && ${expect_rust:-1} == 1 ]] &&
       [[ $(grep -c "^verify $verify_word" "$temp_root/oaos-calls.log" 2>/dev/null || true) == "$before" ]]; then
      fail "the Rust run of $name did not reach oaos verify $verify_word"
    fi
    snapshot "$home" "$temp_root/$impl-$name.snap"
  done
  if ! diff -u "$temp_root/shell-$name.snap" "$temp_root/rust-$name.snap" >&2; then
    fail "Rust and Shell verifiers differ: $name ($*)"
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
  invoke "$name" "$verifier_file" "$@"
}
none() { :; }

# --- Personal ----------------------------------------------------------------------------------
verifier_file=personal-verify.sh
verify_word=personal
personal_home() {
  mkdir -p "$HOME/.config/systemd/user/default.target.wants" "$HOME/.hermes/memories" "$HOME/data" "$HOME/.oaos"
  printf '[Service]\n' > "$HOME/.config/systemd/user/hermes-gateway.service"
  ln -s ../../hermes-gateway.service "$HOME/.config/systemd/user/default.target.wants/hermes-gateway.service"
  printf '[Timer]\n' > "$HOME/.config/systemd/user/oaos-gateway-watchdog.timer"
  for file in SOUL.md memories/USER.md memories/MEMORY.md; do printf 'test document\n' > "$HOME/.hermes/$file"; done
  chmod 700 "$HOME/.hermes"
  printf 'TELEGRAM_BOT_TOKEN=123456789:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\n' > "$HOME/.hermes/.env"
  chmod 600 "$HOME/.hermes/.env"
  printf 'model:\n  default: test\napi_key: ${OPENAI_API_KEY}\n  # api_key: "your-api-key-here"\n' > "$HOME/.hermes/config.yaml"
  GIT_AUTHOR_DATE='2026-01-01T00:00:00Z' GIT_COMMITTER_DATE='2026-01-01T00:00:00Z' \
    "$real_git" init -q -b main "$HOME/data/wiki"
  printf 'wiki\n' > "$HOME/data/wiki/index.md"
  "$real_git" -C "$HOME/data/wiki" add index.md
  GIT_AUTHOR_DATE='2026-01-01T00:00:00Z' GIT_COMMITTER_DATE='2026-01-01T00:00:00Z' \
    "$real_git" -C "$HOME/data/wiki" -c user.name=T -c user.email=t@localhost commit -qm seed
  "$real_git" init -q --bare -b main "$HOME/data/wiki.git"
  chmod 700 "$HOME/data/wiki.git"
  "$real_git" -C "$HOME/data/wiki" remote add origin "$HOME/data/wiki.git"
  "$real_git" -C "$HOME/data/wiki" push -q origin main
}
breach_home() {
  personal_home
  chmod 644 "$HOME/.hermes/.env"
  printf '{{NAME}} and {{{AGE}}}\n' >> "$HOME/.hermes/memories/USER.md"
  printf 'telegram_token: "123456789:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB"\n' >> "$HOME/.hermes/config.yaml"
  rm -f "$HOME/.config/systemd/user/oaos-gateway-watchdog.timer"
  "$real_git" -C "$HOME/data/wiki" -c user.name=T -c user.email=t@localhost commit -q --allow-empty -m 'not pushed'
  printf '#!/bin/sh\n' > "$HOME/data/wiki/.git/hooks/pre-commit"
  chmod 700 "$HOME/data/wiki/.git/hooks/pre-commit"
}
unreadable_home() {
  personal_home
  chmod 000 "$HOME/.hermes/config.yaml" "$HOME/.hermes/memories/MEMORY.md"
}
diverged_home() {
  personal_home
  "$real_git" -C "$HOME/data/wiki" -c user.name=T -c user.email=t@localhost commit -q --allow-empty -m mine
  "$real_git" clone -q "$HOME/data/wiki.git" "$HOME/other"
  "$real_git" -C "$HOME/other" -c user.name=T -c user.email=t@localhost commit -q --allow-empty -m theirs
  "$real_git" -C "$HOME/other" push -q origin main
  rm -rf -- "$HOME/other"
}
relay_missing_home() { personal_home; rm -rf -- "$HOME/data/wiki.git"; }
relay_nobranch_home() {
  personal_home
  "$real_git" -C "$HOME/data/wiki" checkout -q -b topic
}
relay_detached_home() { personal_home; "$real_git" -C "$HOME/data/wiki" checkout -q --detach; }
relay_open_home() { personal_home; chmod 755 "$HOME/data/wiki.git"; }
relay_unlinked_home() { personal_home; "$real_git" -C "$HOME/data/wiki" remote remove origin; }
mail_home() {
  personal_home
  printf 'OAOS_PERSONAL_MAIL_ADDRESS=me@example.com\n' >> "$HOME/.hermes/.env"
}
mail_password_home() {
  mail_home
  printf 'OAOS_PERSONAL_MAIL_APP_PASSWORD=abcdefghijklmnop\nOAOS_PERSONAL_MAIL_IMAP_HOST=127.0.0.1\nOAOS_PERSONAL_MAIL_SMTP_HOST=127.0.0.1\n' >> "$HOME/.hermes/.env"
}
mail_gmail_home() {
  mail_home
  sed -i 's/me@example.com/me@gmail.com/' "$HOME/.hermes/.env"
  printf 'OAOS_PERSONAL_MAIL_APP_PASSWORD=abcdefghijklmnop\n' >> "$HOME/.hermes/.env"
}
no_hermes_home() { personal_home; }

linux=(PATH="$mocks:$mirror")
nohermes=(PATH="$temp_root/no-hermes:$mirror")
mkdir -p "$temp_root/no-hermes" "$temp_root/no-ss"
for name in "$mocks"/*; do
  [[ ${name##*/} == hermes || ${name##*/} == log.sh ]] || ln -s -- "$name" "$temp_root/no-hermes/${name##*/}"
  [[ ${name##*/} == ss || ${name##*/} == log.sh ]] || ln -s -- "$name" "$temp_root/no-ss/${name##*/}"
done
mac=(PATH="$mocks:$mirror" OAOS_TEST_MODE=1 OAOS_TEST_PLATFORM=macos)
win=(PATH="$wbin:$mocks:$mirror" OAOS_TEST_MODE=1 OAOS_TEST_PLATFORM=windows-gitbash HERMES_HOME=HOME/.hermes)
good_tg=(MOCK_GOOD_TOKEN=123456789:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA MOCK_TG_TOKEN=123456789:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA)
closed_mail=(OAOS_TEST_MODE=1 OAOS_TEST_MAIL_IMAP_PORT=1 OAOS_TEST_MAIL_SMTP_PORT=1 OAOS_MAIL_TIMEOUT=3)

# Options (the Rust side reaches the binary for every one of them, including --help).
run_case p-help none "${linux[@]}" -- --help
run_case p-unknown none "${linux[@]}" -- --bogus
run_case p-confirm-missing none "${linux[@]}" -- --confirm
run_case p-confirm-bad none "${linux[@]}" -- --confirm reboot,mm-chat
# os_detect refuses the test lane without test mode: the Shell delegation keeps the Shell path,
# which reports BLOCKED (3); the binary gives the same answer when run directly (below).
expect_rust=0 run_case p-test-platform-without-mode none "${linux[@]}" OAOS_TEST_PLATFORM=macos -- --json

# Linux lane.
run_case p-empty none "${linux[@]}" -- --offline
run_case p-no-hermes no_hermes_home "${nohermes[@]}" -- --offline --json
run_case p-offline personal_home "${linux[@]}" -- --json --offline
run_case p-offline-table personal_home "${linux[@]}" -- --offline --confirm reboot,chat --confirm allowlist
run_case p-online personal_home "${linux[@]}" "${good_tg[@]}" -- --json
run_case p-online-refused personal_home "${linux[@]}" MOCK_CHAT='Provider said OK, no' MOCK_GOOD_TOKEN=x MOCK_TG_TOKEN=987654321:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB --
run_case p-breach breach_home "${linux[@]}" MOCK_TG_USERS=@someone MOCK_APPROVAL=approve MOCK_LISTENER=0.0.0.0:9119 MOCK_CRON='oaos-daily-backup oaos-gateway-watchdog' -- --json --offline
run_case p-loopback personal_home "${linux[@]}" MOCK_LISTENER='[::1]:9200' OAOS_DASHBOARD_PORT=9200 MOCK_LINGER=no MOCK_GATEWAY=stopped -- --offline
run_case p-no-listener-tool personal_home PATH="$temp_root/no-ss:$mirror" OAOS_DASHBOARD_PORT=abc -- --offline
run_case p-unreadable unreadable_home "${linux[@]}" -- --offline --json
for doctor in advisory failed no_summary; do run_case "p-doctor-$doctor" personal_home "${linux[@]}" MOCK_DOCTOR=$doctor -- --offline; done
for backup in skipped missing unreported; do run_case "p-backup-$backup" personal_home "${linux[@]}" MOCK_BACKUP=$backup -- --offline --json; done
run_case p-cron-absent personal_home "${linux[@]}" MOCK_CRON=nothing MOCK_SYSTEMCTL=1 -- --offline
for relay in diverged relay_missing relay_nobranch relay_detached relay_open relay_unlinked; do
  run_case "p-$relay" "${relay}_home" "${linux[@]}" -- --offline
done
run_case p-mail-nopassword mail_home "${linux[@]}" -- --offline
run_case p-mail-offline mail_password_home "${linux[@]}" -- --offline
run_case p-mail-closed mail_password_home "${linux[@]}" "${closed_mail[@]}" "${good_tg[@]}" -- --json
run_case p-mail-gmail-closed mail_gmail_home "${linux[@]}" "${closed_mail[@]}" "${good_tg[@]}" --
run_case p-mail-confirmed mail_password_home "${linux[@]}" "${closed_mail[@]}" "${good_tg[@]}" -- --confirm mail

# macOS lane (OAOS_TEST_MODE).
run_case m-offline personal_home "${mac[@]}" -- --json --offline
run_case m-online personal_home "${mac[@]}" "${good_tg[@]}" MOCK_LISTENER=0.0.0.0:9119 MOCK_SWAP=0.00M --
run_case m-no-launchd personal_home "${mac[@]}" MOCK_LAUNCHD=0 MOCK_LISTENER=127.0.0.1:9119 -- --offline
run_case m-breach breach_home "${mac[@]}" -- --offline

# Windows Git Bash lane (OAOS_TEST_MODE, native-tool mocks).
run_case w-offline personal_home "${win[@]}" -- --json --offline
run_case w-online personal_home "${win[@]}" "${good_tg[@]}" MOCK_LISTENER=127.0.0.1:9119 MOCK_PAGEFILE=0 --
run_case w-breach breach_home "${win[@]}" MOCK_ACL=1 MOCK_LISTENER=0.0.0.0:9119 -- --offline
run_case w-mail mail_password_home "${win[@]}" "${closed_mail[@]}" -- --offline
p_cases=$cases

# --- Project -----------------------------------------------------------------------------------
verifier_file=project-verify.sh
verify_word=project
# portal_unit EXEC PROGRAM: the managed oaos-portal unit (rendered from the template) running
# EXEC, and the owner-only program file it runs.
portal_exec_binary='%h/oaos/portal/bin/oaos-portal'
portal_exec_python='/usr/bin/python3 -I %h/oaos/portal/bin/oaos-portal.py'
portal_unit() {
  mkdir -p "$HOME/oaos/portal/bin" "$HOME/.config/systemd/user"
  chmod 700 "$HOME/oaos/portal" "$HOME/oaos/portal/bin"
  rm -f -- "$HOME/oaos/portal/bin/oaos-portal" "$HOME/oaos/portal/bin/oaos-portal.py"
  sed -e "s@__PORTAL_EXEC__@$1@" -e "s@__HERMES_HOME__@$HOME/.hermes@" -e 's/__PORTAL_PORT__/8790/' \
    -e 's/__PORTAL_DOMAIN__/portal.example.invalid/' -e 's/__CHAT_DOMAIN__/chat.example.invalid/' -e 's/__NOTE_DOMAIN__/note.example.invalid/' \
    "$repo_root/editions/project/systemd/oaos-portal.service" > "$HOME/.config/systemd/user/oaos-portal.service"
  chmod 644 "$HOME/.config/systemd/user/oaos-portal.service"
  printf '#!/bin/sh\nexit 0\n' > "$HOME/oaos/portal/bin/$2"
  chmod 700 "$HOME/oaos/portal/bin/$2"
}
project_home() {
  personal_home
  mkdir -p "$HOME/oaos/stack" "$HOME/oaos/portal" "$HOME/.hermes/scripts"
  printf 'CHAT_DOMAIN=chat.example.invalid\nNOTE_DOMAIN=note.example.invalid\nPORTAL_DOMAIN=portal.example.invalid\n' > "$HOME/oaos/stack/.env"
  chmod 600 "$HOME/oaos/stack/.env"
  chmod 700 "$HOME/oaos/portal"
  printf 'db\n' > "$HOME/oaos/portal/portal.db"
  chmod 600 "$HOME/oaos/portal/portal.db"
  portal_unit "$portal_exec_python" oaos-portal.py
  printf '{"platforms": {"telegram": {"state": "connected"}, "mattermost": {"state": "disconnected"}}}\n' > "$HOME/.hermes/gateway_state.json"
  cat >> "$HOME/.hermes/.env" <<'ENV'
MATTERMOST_TOKEN=mmbottokenabcdefghij
MATTERMOST_ALLOWED_USERS=abcdefghijklmnopqrstuvwxyz
OUTLINE_API_TOKEN=ol_api_agenttoken0123456789
OUTLINE_URL=https://note.example.invalid
OAOS_MAIL_ADDRESS=bot@example.com
OAOS_MAIL_PASSWORD=abcdefghijklmnop
OAOS_MAIL_IMAP_HOST=127.0.0.1
OAOS_MAIL_SMTP_HOST=127.0.0.1
OAOS_PORTAL_CALLBACK_SECRET=callbacksecretvalue1234
OAOS_PORTAL_ADMINS=abcdefghijklmnopqrstuvwxyz
OAOS_PORTAL_TEAM_ID=zyxwvutsrqponmlkjihgfedcba
ENV
  # A stand-in daily job: an owner-only archive with a manifest (not the repository script).
  cat > "$HOME/.hermes/scripts/oaos-daily-backup.sh" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
dir="$HOME/.oaos/backups"; mkdir -p "$dir"; chmod 700 "$dir"
work=$(mktemp -d); trap 'rm -rf -- "$work"' EXIT
printf 'oaos-project-backup 1\ndatabase mattermost\ndatabase outline\nsystem etc/oaos\n' > "$work/manifest.txt"
archive="$dir/oaos-test.tar.gz"
tar -C "$work" -czf "$archive" ./manifest.txt
chmod 600 "$archive"
printf 'progress\n%s\n' "$archive"
SH
  chmod 700 "$HOME/.hermes/scripts/oaos-daily-backup.sh"
}
project_repo_backup() { project_home; cp "$repo_root/editions/project/backup.sh" "$HOME/.hermes/scripts/oaos-daily-backup.sh"; }
project_stale_result() {
  project_home
  sed -i '/^MATTERMOST_TOKEN=/d' "$HOME/.hermes/.env"
}
project_secrets_in_stack() {
  project_home
  printf 'MATTERMOST_TOKEN=x\nOAOS_MAIL_PASSWORD=y\n' >> "$HOME/oaos/stack/.env"
  chmod 644 "$HOME/oaos/stack/.env"
  printf 'garbage\n' > "$HOME/.hermes/gateway_state.json"
}
services=(MOCK_SERVICES=1 MOCK_CERTBOT=1 MOCK_SUDO=1 MOCK_LISTENER=127.0.0.1:5432)
run_case j-help none "${linux[@]}" -- -h
run_case j-unknown none "${linux[@]}" -- --json --nope
run_case j-confirm-bad none "${linux[@]}" -- --confirm mail
run_case j-not-linux none "${linux[@]}" OAOS_TEST_MODE=1 OAOS_TEST_PLATFORM=macos -- --json
run_case j-empty none "${linux[@]}" -- --offline
run_case j-offline project_home "${linux[@]}" "${services[@]}" -- --offline --json
run_case j-online project_home "${linux[@]}" "${services[@]}" "${good_tg[@]}" "${closed_mail[@]}" MOCK_MM_IDS='[{"id":"abcdefghijklmnopqrstuvwxyz"}]' -- --confirm mm-chat,portal-flow
run_case j-online-sudo-refused project_home "${linux[@]}" "${good_tg[@]}" "${closed_mail[@]}" MOCK_GATEWAY=stopped MOCK_PUBLIC_IP=198.51.100.1 MOCK_UFW_443= MOCK_PG_LISTEN='*' --
run_case j-admin-bot project_home "${linux[@]}" "${services[@]}" "${good_tg[@]}" "${closed_mail[@]}" MOCK_MM_ME='{"is_bot":true,"roles":"system_user system_admin"}' MOCK_OL_INFO='{"data":{"user":{"email":"other@example.com"}}}' -- --json
run_case j-ol-http project_home "${linux[@]}" "${services[@]}" "${closed_mail[@]}" MOCK_OL_CODE=401 MOCK_MM_IDS='[]' MOCK_SYS_MODE='644 root' -- --offline
run_case j-stale-result project_stale_result "${linux[@]}" "${services[@]}" "${good_tg[@]}" "${closed_mail[@]}" --
run_case j-stack-secrets project_secrets_in_stack "${linux[@]}" "${services[@]}" -- --offline
run_case j-repo-backup-script project_repo_backup "${linux[@]}" -- --offline --json
# Portal program row: either ExecStart form passes, everything else fails the same way.
portal_binary_home() { project_home; portal_unit "$portal_exec_binary" oaos-portal; }
portal_mode_home() { project_home; chmod 755 "$HOME/oaos/portal/bin/oaos-portal.py"; }
portal_dir_mode_home() { portal_binary_home; chmod 755 "$HOME/oaos/portal/bin"; }
portal_link_home() { portal_binary_home; mv "$HOME/oaos/portal/bin/oaos-portal" "$HOME/real-portal"; ln -s ../../../real-portal "$HOME/oaos/portal/bin/oaos-portal"; }
portal_other_exec_home() { project_home; portal_unit '/usr/bin/python3 -I /tmp/oaos-portal.py' oaos-portal.py; }
portal_two_exec_home() { project_home; printf 'ExecStart=%s\n' "$portal_exec_binary" >> "$HOME/.config/systemd/user/oaos-portal.service"; }
portal_lax_unit_home() { portal_binary_home; sed -i '/^UMask=/d' "$HOME/.config/systemd/user/oaos-portal.service"; }
portal_unit_mode_home() { project_home; chmod 664 "$HOME/.config/systemd/user/oaos-portal.service"; }
portal_unmanaged_home() { project_home; sed -i '1d' "$HOME/.config/systemd/user/oaos-portal.service"; }
portal_missing_home() { portal_binary_home; rm -f -- "$HOME/oaos/portal/bin/oaos-portal"; }
# expect_row CASE STATUS: both implementations reported the Portal program row with STATUS.
expect_row() {
  local impl
  for impl in shell rust; do
    grep -Eq "^[0-9]+ +Portal program +$2 " "$temp_root/$impl/$1.out" || fail "$impl $1: Portal program is not $2"
  done
}
run_case j-portal-python project_home "${linux[@]}" -- --offline
expect_row j-portal-python PASS
grep -Fq 'ExecStart runs the Python fallback' "$temp_root/shell/j-portal-python.out" || fail 'Python fallback evidence'
run_case j-portal-binary portal_binary_home "${linux[@]}" -- --offline
expect_row j-portal-binary PASS
grep -Fq 'ExecStart runs the oaos-portal binary' "$temp_root/shell/j-portal-binary.out" || fail 'binary evidence'
for item in mode:portal_mode_home dir-mode:portal_dir_mode_home link:portal_link_home two-exec:portal_two_exec_home lax-unit:portal_lax_unit_home \
  unit-mode:portal_unit_mode_home unmanaged:portal_unmanaged_home missing:portal_missing_home other-exec:portal_other_exec_home; do
  run_case "j-portal-${item%%:*}" "${item#*:}" "${linux[@]}" -- --offline
  expect_row "j-portal-${item%%:*}" FAIL
done
run_case j-portal-json portal_binary_home "${linux[@]}" -- --offline --json
grep -Fq '"Portal program"' "$temp_root/shell/j-portal-json.out" || fail 'Portal program absent from the JSON report'
j_cases=$((cases - p_cases))

[[ $(grep -c '^verify personal' "$temp_root/oaos-calls.log") -ge $((p_cases - 1)) ]] || fail 'oaos verify personal was not called for every Personal case'
[[ $(grep -c '^verify project' "$temp_root/oaos-calls.log") -ge $j_cases ]] || fail 'oaos verify project was not called for every Project case'
printf 'PASS: Rust and Shell verifiers agree on %s runs (Personal %s: Linux, macOS, Windows lanes; Project %s); oaos verify personal ran %s times, oaos verify project %s times (call log)\n' \
  "$cases" "$p_cases" "$j_cases" "$(grep -c '^verify personal' "$temp_root/oaos-calls.log")" "$(grep -c '^verify project' "$temp_root/oaos-calls.log")"
