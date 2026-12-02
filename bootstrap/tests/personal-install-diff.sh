#!/usr/bin/env bash
# The Rust Personal installer (`oaos install personal`, docs/spec/oaos-cli.md §18) against the
# Shell installer (OAOS_INSTALL_SHELL=1, no binary): the same scenario runs once per
# implementation in its own HOME, and exit code, stdout, stderr, the install log, the stage
# states and every generated file (wiki hooks and seed, harness, cron scripts, systemd units,
# launchd plist, Himalaya-free mail state) must be identical after replacing the HOME path and
# log timestamps, and the external calls the mocks record must match. Covers the Linux, macOS
# (OAOS_TEST_MODE lane) and Windows Git Bash (cygpath / PowerShell / native Git mocks) lanes.
# Runs on a Linux host (GNU stat/touch). Needs OAOS_BIN (a built oaos); KEEP_TEMP=1 keeps the
# HOMEs for inspection. Every host command (systemctl, loginctl, launchctl, curl) is mocked.
set -Eeuo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
[[ -x ${OAOS_BIN:-} ]] || { printf 'FAIL: OAOS_BIN is not an executable\n' >&2; exit 1; }
bin=$OAOS_BIN
temp_root=$(mktemp -d)
trap '[[ -n ${KEEP_TEMP:-} ]] || rm -rf -- "$temp_root"' EXIT
for name in ${!OAOS_@}; do unset "$name"; done
export OAOS_BIN_OFFLINE=1 OAOS_ALLOW_FORK=1
unset HERMES_HOME MSYSTEM LOCALAPPDATA APPDATA XDG_CONFIG_HOME
install="$repo_root/editions/personal/install.sh"
real_python=$(command -v python3)
real_git=$(command -v git)
cases=0

fail() { printf 'FAIL: %s\n' "$1" >&2; exit 1; }

# --- Mocks ---------------------------------------------------------------------------------
mirror="$temp_root/mirror"
mkdir -p "$mirror"
for command_path in /usr/bin/* /bin/*; do
  [[ -f $command_path || -L $command_path ]] || continue
  name=${command_path##*/}
  [[ -e $mirror/$name || -L $mirror/$name || $name == hermes || $name == himalaya || $name == jq ]] || ln -s -- "$command_path" "$mirror/$name"
done
rm -f -- "$mirror/systemctl" "$mirror/loginctl" "$mirror/ss" "$mirror/launchctl"
cat > "$mirror/systemctl" <<'SH'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "$MOCK_LOG"
exit 0
SH
cat > "$mirror/loginctl" <<'SH'
#!/usr/bin/env bash
printf 'yes\n'
SH
cat > "$mirror/launchctl" <<'SH'
#!/usr/bin/env bash
printf 'launchctl %s\n' "$*" >> "$MOCK_LOG"
[[ $1 == list ]] && printf '123 0 ai.openit.oaos.gateway-watchdog\n456 0 ai.hermes.gateway\n'
exit 0
SH
chmod 700 "$mirror/systemctl" "$mirror/loginctl" "$mirror/launchctl"

# One Hermes mock for every stage; it records the calls that change something.
hbin="$temp_root/hermes-bin"
mkdir -p "$hbin"
cat > "$hbin/hermes" <<'SH'
#!/usr/bin/env bash
case $1:${2:-} in
  --version:) printf 'Hermes Agent v0\nInstall directory: %s\n' "$MOCK_INSTALL_DIR" ;;
  config:get)
    case ${4:-} in
      model) printf 'configured-model\n' ;;
      TELEGRAM_BOT_TOKEN) printf '%s\n' "${MOCK_TG_TOKEN:-}" ;;
      TELEGRAM_ALLOWED_USERS) printf '%s\n' "${MOCK_TG_USERS:-}" ;;
      approvals.*) [[ -f $HOME/approvals ]] && grep -F "${4}=" "$HOME/approvals" | tail -n 1 | cut -d= -f2 ;;
    esac ;;
  config:set) printf '%s=%s\n' "$3" "$4" >> "$HOME/approvals" ;;
  chat:-Q) printf '%s\n' "${MOCK_CHAT_REPLY:-OK}" ;;
  gateway:status) [[ -f $HOME/gw.running ]] && printf '✓ User gateway service is running\n' || { printf '✗ User gateway service is stopped\n'; exit 1; } ;;
  gateway:install) : > "$HOME/gw.running"; printf 'hermes gateway install %s USERNAME=%s START=%s\n' "$*" "${USERNAME:-}" "${HERMES_GATEWAY_INSTALL_START_ON_LOGIN:-}" >> "$MOCK_LOG" ;;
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
cat > "$hbin/curl" <<'SH'
#!/usr/bin/env bash
printf 'curl %s\n' "$*" >> "$MOCK_LOG"
output=''
while (($#)); do [[ $1 == -o ]] && { output=$2; break; }; shift; done
if [[ -n $output ]]; then
  [[ $output == C:\\* ]] && { output=${output#C:\\}; output=/${output//\\//}; }
  # MOCK_INSTALLS_HERMES=1: the installer puts hermes into ~/.local/bin, which is not on PATH.
  if [[ ${MOCK_INSTALLS_HERMES:-0} == 1 ]]; then
    printf 'mkdir -p "$HOME/.local/bin" && cp "$MOCK_HERMES" "$HOME/.local/bin/hermes"\n' > "$output"
  else
    printf '# mock installer\n' > "$output"
  fi
  exit 0
fi
config=$(cat)
case $config in *"$MOCK_GOOD_TOKEN"*) printf '{"ok":true,"result":{"is_bot":true}}' ;; *) printf '{"ok":false,"error_code":401}' ;; esac
SH
chmod 700 "$hbin/hermes" "$hbin/curl"
# curl without Hermes, for the hermes stage (never the real network).
cbin="$temp_root/curl-bin"
mkdir -p "$cbin"
ln -s -- "$hbin/curl" "$cbin/curl"

# Windows Git Bash natives (as in personal-verify-smoke.sh): POSIX paths must not reach them.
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
args=()
for arg in "$@"; do
  case $arg in
    C:\\*) printf 'git-native %s\n' "$arg" >> "$MOCK_LOG"; arg=${arg#C:\\}; arg=/${arg//\\//} ;;
    /tmp/*) printf 'POSIX path reached native Git: %s\n' "$arg" >&2; exit 92 ;;
  esac
  args+=("$arg")
done
exec "$REAL_GIT" "${args[@]}"
SH
cat > "$wbin/powershell.exe" <<'SH'
#!/usr/bin/env bash
case $* in
  *User.Value*) printf 'S-1-5-21-1000\r\n' ;;
  *'GetCurrent().Name'*) printf 'MYPC\\tester\r\n' ;;
  *Get-Acl*) exit 0 ;;
  *ParseFile*) exit 0 ;;
  *' -File '*) printf 'powershell %s HERMES_HOME=%s\n' "$*" "$HERMES_HOME" >> "$MOCK_LOG"; mkdir -p "$HOME/.local/bin"; cp "$MOCK_HERMES" "$HOME/.local/bin/hermes"; exit 0 ;;
  *) exit 1 ;;
esac
SH
cat > "$wbin/icacls.exe" <<'SH'
#!/usr/bin/env bash
[[ $MSYS2_ARG_CONV_EXCL == '*' ]] || exit 1
SH
cat > "$wbin/schtasks.exe" <<'SH'
#!/usr/bin/env bash
[[ $MSYS2_ARG_CONV_EXCL == '*' ]] && printf '<Task><Triggers><LogonTrigger></LogonTrigger></Triggers></Task>\n'
SH
chmod 700 "$wbin/"*

# --- Runner --------------------------------------------------------------------------------
# Env values may name the case's HOME as "HOME/..."; each implementation gets its own.
# normalize HOME < text: HOME (also its mocked Windows spellings C:\... and C:\\...), log
# timestamps, mktemp suffixes and corrupt-state epochs become fixed tokens.
normalize() {
  "$real_python" -c '
import re, sys
home = sys.argv[1]
native = "C:\\" + home.lstrip("/").replace("/", "\\")
text = sys.stdin.read()
for form in (native.replace("\\", "\\\\"), native, home):
    text = text.replace(form, "HOME")
text = re.sub(r"(?m)^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9:]{8}[+-][0-9]{4} ", "", text)
text = re.sub(r"\.(tmp|legacy)\.[A-Za-z0-9]{6}", r".\1.XXXXXX", text)
text = re.sub(r"corrupt-[0-9]+", "corrupt-N", text)
sys.stdout.write(text)' "$1"
}
snapshot() {
  local home=$1 out=$2 file rel repo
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
print(s["edition"], sorted(s["editions"]))
for k, v in s["editions"]["personal"]["stages"].items():
    print(k, v["status"], v["detail"])' "$home/.oaos-install/state.json"
    fi
    printf -- '--- files\n'
    while IFS= read -r file; do
      rel=${file#"$home"/}
      printf '%s %s %s\n' "$rel" "$(stat -c %a "$file")" "$(normalize "$home" < "$file" | sha256sum | cut -c1-16)"
    done < <(find "$home" \( -path '*/.git/objects' -o -path '*/.git/logs' -o -path '*/.git/refs' -o -path '*/.oaos/logs' \
      -o -path '*/.oaos-install' -o -path '*/wiki.git/objects' -o -path '*/wiki.git/refs' -o -path '*/wiki.git/logs' \) -prune \
      -o -type f ! -name index ! -name ORIG_HEAD ! -name COMMIT_EDITMSG ! -name packed-refs ! -name '*.sample' -print | LC_ALL=C sort)
    for repo in "$home/data/wiki" "$home/data/wiki.git"; do
      [[ -d $repo ]] || continue
      printf -- '--- git %s\n' "${repo#"$home"/}"
      "$real_git" -C "$repo" config --local --list | normalize "$home"
      "$real_git" -C "$repo" ls-tree -r --name-only HEAD 2>/dev/null || true
    done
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
    env HOME="$home" MOCK_LOG="$home.mock" MOCK_HERMES="$hbin/hermes" REAL_PYTHON="$real_python" REAL_GIT="$real_git" "${mine[@]}" \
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
stock_soul() {
  mkdir -p "$HOME/install-dir" "$HOME/.hermes"
  printf 'You are Hermes Agent, built by Nous Research.\n' > "$HOME/install-dir/SOUL.md"
  cp "$HOME/install-dir/SOUL.md" "$HOME/.hermes/SOUL.md"
}
gateway_unit() {
  mkdir -p "$HOME/.config/systemd/user"
  printf '[Service]\n' > "$HOME/.config/systemd/user/hermes-gateway.service"
}
corrupt_state() { mkdir -p "$HOME/.oaos-install"; printf 'not JSON {\n' > "$HOME/.oaos-install/state.json"; }
own_wiki() {
  "$real_git" init -q -b main "$HOME/data/wiki"
  "$real_git" -C "$HOME/data/wiki" -c user.name=T -c user.email=t@localhost commit -q --allow-empty -m own
  "$real_git" -C "$HOME/data/wiki" remote add origin 'ssh://git@example.com/me/wiki.git'
  printf '#!/bin/sh\n# mine\n' > "$HOME/data/wiki/.git/hooks/pre-commit"
}
stale_installer() {
  mkdir -p "$HOME/.oaos/cache"
  printf '# stale\n' > "$HOME/.oaos/cache/hermes-install.sh"
  touch -d '3 days ago' "$HOME/.oaos/cache/hermes-install.sh"
}

linux=(PATH="$hbin:$mirror")
mac=(PATH="$hbin:$mirror" OAOS_TEST_MODE=1 OAOS_TEST_PLATFORM=macos)
win=(PATH="$wbin:$hbin:$mirror" OAOS_TEST_MODE=1 OAOS_TEST_PLATFORM=windows-gitbash HERMES_HOME=HOME/.hermes)
good_tg=(MOCK_GOOD_TOKEN=123456789:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA MOCK_TG_TOKEN=123456789:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA)

# --- Options and entry ---------------------------------------------------------------------
run_case help none "${linux[@]}" -- --help
run_case unknown-option none "${linux[@]}" -- --bogus
run_case stage-missing none "${linux[@]}" -- --stage
run_case stage-invalid none "${linux[@]}" -- --stage 'wiki;x'
run_case stage-unknown none "${linux[@]}" -- --stage wiki,nope
run_case timezone-invalid none "${linux[@]}" -- --timezone 'Asia/Se oul'
run_case status-fresh none "${linux[@]}" -- --status
run_case status-corrupt corrupt_state "${linux[@]}" -- --status
run_case fork-refused none "${linux[@]}" OAOS_ALLOW_FORK=0 OAOS_TEST_MODE=1 OAOS_TEST_ORIGIN=https://github.com/someone/open-agent-os.git -- --stage wiki
run_case test-platform-without-test-mode none "${linux[@]}" OAOS_TEST_PLATFORM=macos -- --status
run_case dry-run-linux none "${linux[@]}" -- --dry-run
run_case dry-run-macos none "${mac[@]}" -- --dry-run
run_case dry-run-windows none "${win[@]}" -- --dry-run
run_case dry-run-selected none "${linux[@]}" -- --dry-run --stage prep,verify --timezone Asia/Seoul --skip-verify

# --- Linux lane ----------------------------------------------------------------------------
run_case linux-wiki-harness stock_soul "${linux[@]}" MOCK_INSTALL_DIR=HOME/install-dir -- --stage wiki,harness
again linux-wiki-harness "${linux[@]}" -- --stage wiki,harness
again linux-wiki-harness "${linux[@]}" MOCK_INSTALL_DIR=HOME/install-dir -- --stage wiki,harness --recheck
run_case linux-own-wiki own_wiki "${linux[@]}" -- --stage wiki
run_case linux-corrupt-recover corrupt_state "${linux[@]}" -- --stage harness
run_case linux-cron none "${linux[@]}" -- --stage cron
again linux-cron "${linux[@]}" -- --stage cron --recheck
run_case linux-llm none "${linux[@]}" -- --stage llm
run_case linux-llm-refused none "${linux[@]}" MOCK_CHAT_REPLY='Provider said OK, no' -- --stage llm
run_case linux-telegram-gateway gateway_unit "${linux[@]}" "${good_tg[@]}" MOCK_TG_USERS='12345, 67890' -- --stage telegram,gateway
again linux-telegram-gateway "${linux[@]}" "${good_tg[@]}" MOCK_TG_USERS=12345 -- --stage telegram --recheck
run_case linux-telegram-allowlist gateway_unit "${linux[@]}" "${good_tg[@]}" MOCK_TG_USERS=@someone -- --stage telegram,gateway
run_case linux-telegram-rejected gateway_unit "${linux[@]}" MOCK_GOOD_TOKEN=x MOCK_TG_TOKEN=987654321:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB MOCK_TG_USERS=1 -- --stage telegram,gateway
run_case linux-hermes-approval stale_installer PATH="$cbin:$mirror" -- --stage hermes
run_case linux-hermes-yes stale_installer PATH="$cbin:$mirror" -- --yes --stage hermes
# §18 D-1: a Hermes installed by the hermes stage is found by the later stages of the same run.
run_case linux-hermes-then-llm none PATH="$cbin:$mirror" MOCK_INSTALLS_HERMES=1 -- --yes --stage hermes,llm,harness
grep -Fq 'llm done.' "$temp_root/shell/linux-hermes-then-llm.out" || fail 'llm did not find the Hermes the hermes stage installed (D-1)'
run_case linux-mail-unselected none "${linux[@]}" -- --stage mail
run_case linux-mail-env-password none "${linux[@]}" OAOS_PERSONAL_MAIL_ADDRESS=me@gmail.com OAOS_PERSONAL_MAIL_APP_PASSWORD=abcdefghijklmnop -- --stage mail

# --- macOS lane (OAOS_TEST_MODE) -----------------------------------------------------------
run_case mac-cron none "${mac[@]}" 'HERMES_HOME=HOME/custom hermes' -- --stage cron
run_case mac-wiki-harness none "${mac[@]}" -- --stage wiki,harness
run_case mac-telegram-gateway none "${mac[@]}" "${good_tg[@]}" MOCK_TG_USERS=1 -- --stage telegram,gateway
run_case mac-prep none "${mac[@]}" -- --stage prep --timezone Asia/Tokyo

# --- Windows Git Bash lane (OAOS_TEST_MODE, native-tool mocks) -----------------------------
run_case win-cron none "${win[@]}" -- --stage cron
again win-cron "${win[@]}" -- --stage cron --recheck
run_case win-wiki-harness none "${win[@]}" -- --stage wiki,harness
run_case win-hermes-unpinned none "${win[@]}" PATH="$wbin:$cbin:$mirror" -- --yes --stage hermes
win_sha=$("$real_python" -c 'import hashlib; print(hashlib.sha256(b"# mock installer\n").hexdigest())')
run_case win-hermes-pinned none "${win[@]}" PATH="$wbin:$cbin:$mirror" OAOS_HERMES_INSTALLER_SHA256="$win_sha" -- --yes --stage hermes
run_case win-telegram-gateway none "${win[@]}" "${good_tg[@]}" MOCK_TG_USERS=1 -- --stage telegram,gateway
run_case win-mail-manual none "${win[@]}" -- --stage mail
run_case win-prep none "${win[@]}" -- --stage prep --timezone Asia/Seoul

printf 'PASS: Rust and Shell Personal installers agree on %s runs (exit code, stdout, stderr, log, state, generated files, external calls; Linux, macOS and Windows lanes)\n' "$cases"
