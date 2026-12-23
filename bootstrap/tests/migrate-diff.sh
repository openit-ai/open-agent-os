#!/usr/bin/env bash
# The Rust migration (`oaos migrate personal-to-project`, docs/spec/oaos-cli.md §19) against
# the Shell script (OAOS_INSTALL_SHELL=1, no binary): the
# same scenario runs once per implementation with its own HOME and source tree, and exit code,
# stdout, stderr, the files under HOME (content and mode), the wiki remotes and the external
# calls the mocks record (ssh, rsync, hermes) must be identical after replacing the case
# directory, the migration timestamp and the process ID. The source tree must stay unchanged.
# project-to-company stays in Shell (Company, BUSL-1.1; R3 moves it to the BUSL crate).
# Runs on a Linux host (GNU stat, real rsync and git). Needs OAOS_BIN (a built oaos);
# KEEP_TEMP=1 keeps the trees.
set -Eeuo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
[[ -x ${OAOS_BIN:-} ]] || { printf 'FAIL: OAOS_BIN is not an executable\n' >&2; exit 1; }
bin=$OAOS_BIN
command -v rsync >/dev/null || { printf 'SKIP: rsync unavailable\n'; exit 0; }
temp_root=$(mktemp -d)
trap '[[ -n ${KEEP_TEMP:-} ]] || rm -rf -- "$temp_root"' EXIT
for name in ${!OAOS_@}; do unset "$name"; done
export OAOS_BIN_OFFLINE=1
unset HERMES_HOME
export GIT_AUTHOR_DATE='2026-01-01T00:00:00Z' GIT_COMMITTER_DATE='2026-01-01T00:00:00Z'
real_rsync=$(command -v rsync)
real_python=$(command -v python3)
cases=0
fail() { printf 'FAIL: %s\n' "$1" >&2; exit 1; }

# --- Mocks ---------------------------------------------------------------------------------
mirror="$temp_root/mirror"
mkdir -p "$mirror"
for command_path in /usr/bin/* /bin/*; do
  [[ -f $command_path || -L $command_path ]] || continue
  name=${command_path##*/}
  case $name in ssh|rsync|hermes|jq) continue ;; esac
  [[ -e $mirror/$name || -L $mirror/$name ]] || ln -s -- "$command_path" "$mirror/$name"
done
tools="$temp_root/tools"
mkdir -p "$tools"
# ssh: runs commands in the fake Personal HOME (FAKE_SOURCE_HOME).
cat > "$tools/ssh" <<'SH'
#!/usr/bin/env bash
printf 'ssh %s\n' "$*" >> "$MOCK_LOG"
while (($#)); do
  case $1 in -o|-l|-p) shift 2 ;; --) shift ;; -*) shift ;; *) break ;; esac
done
shift
cd "${FAKE_SOURCE_HOME:?}" && HOME=$FAKE_SOURCE_HOME HERMES_HOME="$FAKE_SOURCE_HOME/phermes" exec bash -c "$*"
SH
# rsync: logged, then the real rsync (-e ssh goes through the ssh mock).
cat > "$tools/rsync" <<'SH'
#!/usr/bin/env bash
printf 'rsync %s\n' "$*" >> "$MOCK_LOG"
exec "$REAL_RSYNC" "$@"
SH
cat > "$tools/hermes" <<'SH'
#!/usr/bin/env bash
printf 'hermes %s\n' "$*" >> "$MOCK_LOG"
case $1:$2 in
  gateway:status) [[ -f $HOME/gw.running ]] && printf '✓ User gateway service is running\n' || printf '✗ User gateway service is stopped\n' ;;
  gateway:stop) [[ ${MOCK_STOP_FAILS:-0} == 1 ]] && exit 1; rm -f "$HOME/gw.running" ;;
  gateway:start) : > "$HOME/gw.running" ;;
  *) exit 1 ;;
esac
SH
chmod 700 "$tools"/*
no_rsync="$temp_root/no-rsync"
mkdir -p "$no_rsync"
ln -s "$tools/ssh" "$no_rsync/ssh"
ln -s "$tools/hermes" "$no_rsync/hermes"

# --- Runner --------------------------------------------------------------------------------
normalize() {
  "$real_python" -c '
import re, sys
text = sys.stdin.buffer.read().decode("utf-8", "surrogateescape").replace(sys.argv[1], "CASE")
text = re.sub(r"[0-9]{8}T[0-9]{6}Z", "TS", text)
text = re.sub(r"(incoming-TS)-[0-9]+", r"\1-PID", text)
text = re.sub(r"Wiki latest commit: [0-9a-f]+ ", "Wiki latest commit: HASH ", text)
sys.stdout.buffer.write(text.encode("utf-8", "surrogateescape"))' "$1"
}
tree() {
  local root=$1 case_dir=$2 file
  [[ -d $root ]] || return 0
  while IFS= read -r file; do
    printf '%s %s %s\n' "$(normalize "$case_dir" <<< "${file#"$case_dir"/}")" "$(stat -c %a "$file")" \
      "$(normalize "$case_dir" < "$file" | sha256sum | cut -c1-16)"
  done < <(find "$root" \( -path '*/.git/objects' -o -path '*/.git/logs' -o -name index -o -name ORIG_HEAD \
    -o -name '*.sample' -o -name FETCH_HEAD \) -prune -o -type f -print | LC_ALL=C sort)
}
snapshot() {
  local dir=$1 out=$2
  {
    printf 'exit %s\n' "$(cat "$dir/code")"
    printf -- '--- stdout\n'; normalize "$dir" < "$dir/out"
    printf -- '--- stderr\n'; normalize "$dir" < "$dir/err"
    printf -- '--- mocks\n'; [[ ! -f $dir/mock ]] || normalize "$dir" < "$dir/mock"
    printf -- '--- home\n'; tree "$dir/home" "$dir"
    printf -- '--- source\n'; tree "$dir/src" "$dir"
    if [[ -d $dir/home/data/wiki/.git ]]; then
      printf -- '--- wiki remotes\n'
      git -C "$dir/home/data/wiki" config --get-regexp '^(remote|branch)\.' | normalize "$dir" || true
    fi
  } > "$out"
}
# invoke SCRIPT NAME ENV... -- ARGS...: both implementations in their own case directories.
invoke() {
  local script=$1 name=$2 impl dir code envs=() mine=() item base
  shift 2
  while (($#)) && [[ $1 != -- ]]; do envs+=("$1"); shift; done
  shift
  for impl in shell rust; do
    dir="$temp_root/$impl/$name"
    mine=() base=(HOME="$dir/home")
    for item in ${envs[@]+"${envs[@]}"}; do mine+=("${item//CASE\//$dir/}"); done
    if [[ $impl == shell ]]; then mine+=(OAOS_INSTALL_SHELL=1); else mine+=(OAOS_BIN="$bin"); fi
    code=0
    (cd "$dir" && env "${base[@]}" PATH="$tools:$mirror" MOCK_LOG="$dir/mock" REAL_RSYNC="$real_rsync" "${mine[@]}" \
      bash "$repo_root/bootstrap/migrate/$script.sh" ${1+"$@"} < /dev/null > "$dir/out" 2> "$dir/err") || code=$?
    printf '%s\n' "$code" > "$dir/code"
    snapshot "$dir" "$temp_root/$impl-$name.snap"
  done
  diff -u "$temp_root/shell-$name.snap" "$temp_root/rust-$name.snap" >&2 || fail "Rust and Shell differ: $script $name ($*)"
  cases=$((cases + 1))
}
# run_case SCRIPT NAME SETUP ENV... -- ARGS...
run_case() {
  local script=$1 name=$2 setup=$3 impl
  shift 3
  for impl in shell rust; do
    mkdir -p "$temp_root/$impl/$name/home"
    CASE="$temp_root/$impl/$name" "$setup"
  done
  invoke "$script" "$name" "$@"
}
again() { invoke "$@"; }
none() { :; }

# personal-to-project fixtures (as personal-to-project-migrate-smoke.sh).
personal_source() {
  local src=$CASE/src
  mkdir -p "$src/data/wiki" "$src/phermes/memories" "$src/phermes/skills/demo" "$src/phermes/scripts"
  git init -q -b main "$src/data/wiki"
  printf 'index\n' > "$src/data/wiki/index.md"
  git -C "$src/data/wiki" add index.md
  git -C "$src/data/wiki" -c user.name=T -c user.email=t@localhost commit -qm seed
  git init -q --bare -b main "$src/data/wiki.git"
  git -C "$src/data/wiki" remote add origin "$src/data/wiki.git"
  git -C "$src/data/wiki" push -q -u origin main
  git -C "$src/data/wiki" remote add mirror 'ssh://relay.example/personal-wiki.git'
  printf 'soul\n' > "$src/phermes/SOUL.md"
  printf 'agents\n' > "$src/phermes/AGENTS.md"
  printf 'user\n' > "$src/phermes/memories/USER.md"
  printf 'memory\n' > "$src/phermes/memories/MEMORY.md"
  printf 'skill\n' > "$src/phermes/skills/demo/SKILL.md"
  printf 'personal shared\n' > "$src/phermes/skills/shared.md"
  printf 'job\n' > "$src/phermes/scripts/my-job.sh"
  printf 'personal backup\n' > "$src/phermes/scripts/oaos-daily-backup.sh"
  printf 'model: personal\n' > "$src/phermes/config.yaml"
  printf 'TELEGRAM_BOT_TOKEN=leaked\n' > "$src/phermes/.env"
}
project_target() {
  local home=$CASE/home
  mkdir -p "$home/data/wiki" "$home/.hermes/skills" "$home/.hermes/scripts" "$home/.hermes/memories"
  printf 'old wiki\n' > "$home/data/wiki/old.md"
  printf 'old soul\n' > "$home/.hermes/SOUL.md"
  printf 'project shared\n' > "$home/.hermes/skills/shared.md"
  printf 'project backup\n' > "$home/.hermes/scripts/oaos-daily-backup.sh"
  printf 'model: project\n' > "$home/.hermes/config.yaml"
}
both() { personal_source; project_target; }
both_running() { both; : > "$CASE/home/gw.running"; }
no_soul() { both; rm -f "$CASE/src/phermes/SOUL.md"; }
no_optional() { both; rm -rf "$CASE/src/phermes/AGENTS.md" "$CASE/src/phermes/skills" "$CASE/src/phermes/scripts"; }
spaced_root() { mkdir -p "$CASE/my src"; }
fresh_target() { personal_source; }

p2p=personal-to-project
ssh_env=(FAKE_SOURCE_HOME=CASE/src)
run_case $p2p help none -- --help
run_case $p2p no-source none -- --dry-run
run_case $p2p both-sources none -- --source me@host --source-root /tmp
run_case $p2p bad-host none -- --source 'me@host extra'
run_case $p2p missing-value none -- --source
run_case $p2p unknown-option none -- --bogus
run_case $p2p root-not-dir none -- --source-root CASE/absent
run_case $p2p unsafe-root spaced_root -- --source-root 'CASE/my src'
# shellcheck disable=SC2088 # the literal ~/ is resolved against the source HOME
run_case $p2p ssh-dry-run both "${ssh_env[@]}" -- --source me@personal.example --source-hermes-home '~/phermes' --dry-run
run_case $p2p ssh both_running "${ssh_env[@]}" -- --source me@personal.example
run_case $p2p ssh-default-hermes both "${ssh_env[@]}" -- --source me@personal.example --wiki-remote 'ssh://git@example.com/team.git'
run_case $p2p local-config both -- --source-root CASE/src --source-hermes-home CASE/src/phermes --include-config --wiki-remote 'ssh://git@example.com/team-wiki.git'
run_case $p2p local-relative-hermes both -- --source-root CASE/src/. --source-hermes-home phermes
run_case $p2p local-fresh-target fresh_target -- --source-root CASE/src --source-hermes-home CASE/src/phermes
run_case $p2p local-optional-absent no_optional -- --source-root CASE/src --source-hermes-home CASE/src/phermes
run_case $p2p missing-required no_soul -- --source-root CASE/src --source-hermes-home CASE/src/phermes
run_case $p2p gateway-stop-fails both_running MOCK_STOP_FAILS=1 -- --source-root CASE/src --source-hermes-home CASE/src/phermes
run_case $p2p no-rsync both PATH="$no_rsync:$mirror" -- --source-root CASE/src --source-hermes-home CASE/src/phermes
run_case $p2p ssh-unreachable both FAKE_SOURCE_HOME=CASE/absent -- --source me@personal.example

printf 'PASS: Rust and Shell personal-to-project migrations agree on %s runs (exit code, stdout, stderr, files, wiki remotes, external calls; source unchanged)\n' "$cases"
