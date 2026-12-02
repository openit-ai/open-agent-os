#!/usr/bin/env bash
# SPDX-License-Identifier: BUSL-1.1
# Company edition: see LICENSE-COMPANY at the repository root.
# docs/spec/company-vault.md M-01..M-06: `oaos-company migrate project-to-company` (Rust) and
# bootstrap/migrate/project-to-company.sh (Shell, OAOS_COMPANY_SHELL=1) agree on output, exit
# code, the files written under HOME and the external calls (ssh, rsync). The one intended
# difference is D-P3: Rust checks every source and stages every item before it replaces any
# target, so a missing later source or a failed transfer leaves HOME as it was.
#
#   OAOS_COMPANY_BIN=target/release/oaos-company bash bootstrap/tests/company-migrate-diff.sh
set -Eeuo pipefail
repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
bin=${OAOS_COMPANY_BIN:-${SMOKE_OAOS_COMPANY_BIN:-}}
[[ -n $bin && -x $bin ]] || { printf 'OAOS_COMPANY_BIN (built oaos-company) is required.\n' >&2; exit 3; }
command -v rsync >/dev/null || { printf 'SKIP: rsync unavailable\n'; exit 0; }
temp_root=$(mktemp -d)
trap 'rm -rf -- "$temp_root"' EXIT
fail() { printf 'FAIL: %s\n' "$1" >&2; exit 1; }
script="$repo_root/bootstrap/migrate/project-to-company.sh"
export OAOS_BIN_OFFLINE=1
unset OAOS_COMPANY_BIN_RESOLVED OAOS_COMPANY_BIN_HELP
cases=0

mkdir -p "$temp_root/bin"
# Mocks as in project-to-company-migrate-smoke.sh, plus a call log.
cat > "$temp_root/bin/ssh" <<'MOCK'
#!/usr/bin/env bash
set -Eeuo pipefail
printf 'ssh' >> "${OAOS_CALL_LOG:?}"; printf ' [%s]' "$@" >> "$OAOS_CALL_LOG"; printf '\n' >> "$OAOS_CALL_LOG"
cmd=${!#}
if [[ $cmd == test\ -[ed]* ]]; then
  rel=${cmd#*\"\$HOME/}
  rel=${rel%\"}
  test "${cmd:5:2}" "${OAOS_FAKE_SOURCE:?}/$rel"
  exit $?
fi
if [[ $cmd == 'python3 -I - "$HOME/oaos/portal/portal.db"' ]]; then
  exec python3 -I - "${OAOS_FAKE_SOURCE:?}/oaos/portal/portal.db"
fi
exit 1
MOCK
cat > "$temp_root/bin/rsync" <<'MOCK'
#!/usr/bin/env bash
set -Eeuo pipefail
printf 'rsync' >> "${OAOS_CALL_LOG:?}"; printf ' [%s]' "$@" | sed -E 's/\.incoming-[0-9TZ]+-[0-9]+/.incoming-<ts>-<pid>/g' >> "$OAOS_CALL_LOG"; printf '\n' >> "$OAOS_CALL_LOG"
[[ ${OAOS_FAKE_RSYNC_FAIL:-} == '' || $* != *"${OAOS_FAKE_RSYNC_FAIL}"* ]] || exit 23
args=()
while (($#)); do
  case $1 in
    -e) shift 2 ;;
    *:~/*) args+=("${OAOS_FAKE_SOURCE:?}/${1#*:~/}"); shift ;;
    *) args+=("$1"); shift ;;
  esac
done
exec /usr/bin/rsync "${args[@]}"
MOCK
chmod 700 "$temp_root/bin/ssh" "$temp_root/bin/rsync"

make_source() {
  local src=$1
  rm -rf "$src"
  mkdir -p "$src/data/wiki/.git" "$src/data/wiki/docs" "$src/.hermes/memories" "$src/.hermes/scripts"
  printf 'index\n' > "$src/data/wiki/index.md"
  printf 'doc\n' > "$src/data/wiki/docs/a.md"
  printf 'ref\n' > "$src/data/wiki/.git/HEAD"
  printf 'soul\n' > "$src/.hermes/SOUL.md"
  printf 'user\n' > "$src/.hermes/memories/USER.md"
  printf 'memory\n' > "$src/.hermes/memories/MEMORY.md"
  printf 'model: cheap\n' > "$src/.hermes/config.yaml"
  printf 'TOKEN=leaked\n' > "$src/.hermes/.env"
}
make_portal() {
  mkdir -p "$1/oaos/portal"
  HOME="$1" OAOS_PORTAL_HOME="$1/oaos/portal" python3 -I "$repo_root/editions/project/portal/server.py" --init
  python3 - "$1/oaos/portal/portal.db" <<'PY'
import sqlite3, sys
db = sqlite3.connect(sys.argv[1])
db.execute("INSERT INTO requests(id, created_at, name, email, org, purpose, state, decided_at, mattermost_user_id)"
           " VALUES ('r1', 1, 'Kim', 'kim@example.com', 'OpenIT', 'x', 'approved', 2, ?)", ("n" * 26,))
db.execute("INSERT INTO decisions(request_id, decider_id, decision, decided_at) VALUES ('r1', ?, 'approved', 2)", ("a" * 26,))
db.commit()
PY
}

# tree DIR: every path under DIR with type, mode and content hash (timestamps normalized).
tree() {
  (cd "$1" && find . -mindepth 1 -print | LC_ALL=C sort | while IFS= read -r path; do
    if [[ -L $path ]]; then printf 'L %s\n' "$path"
    elif [[ -d $path ]]; then printf 'd %s %s\n' "$(stat -c %a "$path")" "$path"
    else
      # The candidates export carries its own export time; everything else is compared as is.
      printf 'f %s %s %s\n' "$(stat -c %a "$path")" "$path" \
        "$(sed -E 's/"exported_at": "[^"]*"/"exported_at": "<ts>"/' "$path" | sha256sum | cut -c1-16)"
    fi
  done) | sed -E 's/[0-9]{8}T[0-9]{6}Z/<ts>/g; s/\.member-candidates\.[A-Za-z0-9]{6}/.member-candidates.<rand>/'
}

# Wrapper that proves the Shell script delegated: it records each call, then runs the binary.
bin_logged="$temp_root/oaos-company"
printf '#!/usr/bin/env bash\nprintf "%%s\\n" "$*" >> %q\nexec %q "$@"\n' "$temp_root/delegated" "$bin" > "$bin_logged"
chmod 700 "$bin_logged"
run_both() {
  local name=$1
  shift
  run sh "$name" "$@"
  run rs "$name" "$@"
}
view() { # view DIR [sorted]: everything compared
  local dir=$1
  printf 'exit %s\n--- stdout\n' "$(cat "$dir/exit")"
  sed -E 's/[0-9]{8}T[0-9]{6}Z/<ts>/g' "$dir/stdout" | sed "s|$dir|<dir>|g"
  printf -- '--- stderr\n'
  sed -E 's/[0-9]{8}T[0-9]{6}Z/<ts>/g; s/-[0-9]+$/-<pid>/' "$dir/stderr" | sed "s|$dir|<dir>|g"
  printf -- '--- home\n'; tree "$dir/home"
  printf -- '--- calls\n'
  if [[ ${2:-} == sorted ]]; then LC_ALL=C sort "$dir/calls"; else cat "$dir/calls"; fi | sed "s|$dir|<dir>|g"
}
same() { # same CASE [sorted]: Shell and Rust views are identical
  view "$temp_root/$1.sh" "${2:-}" > "$temp_root/$1.sh.view"
  view "$temp_root/$1.rs" "${2:-}" > "$temp_root/$1.rs.view"
  diff -u "$temp_root/$1.sh.view" "$temp_root/$1.rs.view" >&2 || fail "Shell and Rust differ: $1"
  cases=$((cases + 1))
}
delegated() { grep -c "^migrate project-to-company" "$temp_root/delegated" 2>/dev/null || true; }

# run IMPL CASE ARGS...: fresh HOME from $temp_root/CASE.home (if any), the case source and
# either the Shell code (OAOS_COMPANY_SHELL=1) or the binary through the script's delegate.
run() {
  local impl=$1 name=$2 dir code=0
  shift 2
  dir="$temp_root/$name.$impl"
  rm -rf "$dir"; mkdir -p "$dir"
  if [[ -d $temp_root/$name.home ]]; then cp -a "$temp_root/$name.home" "$dir/home"; else mkdir -p "$dir/home"; fi
  : > "$dir/calls"
  local -a envs=(HOME="$dir/home" PATH="$temp_root/bin:$PATH" OAOS_CALL_LOG="$dir/calls" OAOS_FAKE_SOURCE="$temp_root/$name.src")
  if [[ $impl == sh ]]; then envs+=(OAOS_COMPANY_SHELL=1); else envs+=(OAOS_COMPANY_BIN="$bin_logged"); fi
  (env "${envs[@]}" bash "$script" "$@" > "$dir/stdout" 2> "$dir/stderr") || code=$?
  printf '%s\n' "$code" > "$dir/exit"
}

# --- M-01 options and usage -----------------------------------------------------------------
make_source "$temp_root/args.src"
for args in '--help' '-h' '' '--source' '--source user@' '--source @host:22' '--source user@host --reverse' \
            '--bogus --help' '--help --bogus' '--source user@host extra'; do
  # shellcheck disable=SC2086 # one argv per word
  run_both args $args
  same args
done
code=0; env -u HOME OAOS_COMPANY_BIN="$bin_logged" bash "$script" --help > "$temp_root/nohome" || code=$?
[[ $code == 0 ]] && grep -Fq 'project-to-company.sh' "$temp_root/nohome" || fail 'help without HOME'
code=0; HOME='' OAOS_COMPANY_BIN="$bin_logged" bash "$script" --source u@h > /dev/null 2> "$temp_root/emptyhome" || code=$?
code_sh=0; HOME='' OAOS_COMPANY_SHELL=1 bash "$script" --source u@h > /dev/null 2> "$temp_root/emptyhome.sh" || code_sh=$?
[[ $code == 1 && $code_sh == 1 ]] && cmp -s "$temp_root/emptyhome" "$temp_root/emptyhome.sh" || fail 'empty HOME'
printf 'PASS: M-01 options, usage and HOME checks agree (%d cases)\n' "$cases"

# --- M-02 dry run, full copy, settings, existing targets -------------------------------------
make_source "$temp_root/copy.src"
run_both copy --source user@host --dry-run; same copy
[[ ! -s $temp_root/copy.rs/calls ]] || fail 'dry run made external calls'
run_both copy --source user@host; same copy sorted
run_both copy --source user@host --include-config; same copy sorted
[[ -f $temp_root/copy.rs/home/.hermes/config.yaml && ! -e $temp_root/copy.rs/home/.hermes/.env ]] || fail 'Rust copy scope'
[[ -d $temp_root/copy.rs/home/data/wiki/.git && ! -e $temp_root/copy.rs/home/data/wiki/wiki ]] || fail 'Rust wiki contents'
mkdir -p "$temp_root/copy.home/data/wiki" "$temp_root/copy.home/.hermes"
printf 'old\n' > "$temp_root/copy.home/data/wiki/index.md"
printf 'old soul\n' > "$temp_root/copy.home/.hermes/SOUL.md"
run_both copy --source user@host; same copy sorted
grep -Fq 'Preserved existing data/wiki at' "$temp_root/copy.rs/stdout" || fail 'Rust backup report'
rm -rf "$temp_root/copy.home"
printf 'PASS: M-02 dry run, copy, --include-config and backups of existing targets agree\n'

# --- M-03 portal member candidates ----------------------------------------------------------
make_source "$temp_root/portal.src"; make_portal "$temp_root/portal.src"
run_both portal --source user@host; same portal sorted
grep -Fq 'Member candidates from the Project portal: 1' "$temp_root/portal.rs/stdout" || fail 'Rust candidate count'
[[ $(stat -c %a "$temp_root/portal.rs/home/.config/oaos-company/member-candidates.json") == 600 ]] || fail 'Rust candidates mode'
# An export that does not produce candidates JSON keeps the copy and warns.
printf 'not sqlite\n' > "$temp_root/portal.src/oaos/portal/portal.db"
run_both portal --source user@host
# The export script's traceback names its own temporary paths; compare without it.
for impl in sh rs; do grep -v '^ \|^Traceback\|^[A-Za-z.]*Error' "$temp_root/portal.$impl/stderr" > "$temp_root/portal.$impl/stderr.x" || true; mv "$temp_root/portal.$impl/stderr.x" "$temp_root/portal.$impl/stderr"; done
same portal sorted
grep -Fq 'WARN: portal applicants could not be exported' "$temp_root/portal.rs/stderr" || fail 'Rust export warning'
printf 'PASS: M-03 approved portal applicants exported (and a failed export warns) the same way\n'

# --- M-04 tools and sources -----------------------------------------------------------------
make_source "$temp_root/tools.src"
mkdir -p "$temp_root/nobin"
for tool in rsync ssh; do
  for t in bash env dirname cat date mkdir mv find wc git python3 sed grep uname stat sha256sum awk head; do
    [[ -e $temp_root/nobin/$t ]] || ln -s "$(command -v "$t")" "$temp_root/nobin/$t"
  done
  [[ $tool == rsync ]] && ln -sf "$temp_root/bin/ssh" "$temp_root/nobin/ssh" && rm -f "$temp_root/nobin/rsync"
  [[ $tool == ssh ]] && ln -sf "$temp_root/bin/rsync" "$temp_root/nobin/rsync" && rm -f "$temp_root/nobin/ssh"
  for impl in sh rs; do
    dir="$temp_root/tools.$impl"; rm -rf "$dir"; mkdir -p "$dir/home"; : > "$dir/calls"; code=0
    if [[ $impl == sh ]]; then extra=OAOS_COMPANY_SHELL=1; else extra=OAOS_COMPANY_BIN=$bin_logged; fi
    (env HOME="$dir/home" PATH="$temp_root/nobin" OAOS_CALL_LOG="$dir/calls" OAOS_FAKE_SOURCE="$temp_root/tools.src" "$extra" \
      bash "$script" --source user@host > "$dir/stdout" 2> "$dir/stderr") || code=$?
    printf '%s\n' "$code" > "$dir/exit"
  done
  same tools
  [[ $(cat "$temp_root/tools.rs/exit") == 3 ]] && grep -Fxq "$tool is required." "$temp_root/tools.rs/stderr" || fail "missing $tool"
done
printf 'PASS: M-04 a missing rsync or ssh is BLOCKED (3) the same way\n'

# --- M-05 D-P3: a missing later source or a failed transfer replaces nothing in Rust ---------
make_source "$temp_root/dp3.src"; rm -f "$temp_root/dp3.src/.hermes/memories/MEMORY.md"
mkdir -p "$temp_root/dp3.home/data/wiki" "$temp_root/dp3.home/.hermes/memories"
printf 'old\n' > "$temp_root/dp3.home/data/wiki/index.md"
printf 'old soul\n' > "$temp_root/dp3.home/.hermes/SOUL.md"
printf 'old memory\n' > "$temp_root/dp3.home/.hermes/memories/MEMORY.md"
run_both dp3 --source user@host
for impl in sh rs; do
  [[ $(cat "$temp_root/dp3.$impl/exit") == 3 ]] && grep -Fxq 'Source missing or inaccessible: .hermes/memories/MEMORY.md' "$temp_root/dp3.$impl/stderr" || fail "$impl missing source"
done
# Shell (D-P3, unchanged): the wiki and SOUL.md were already replaced before it stopped.
[[ $(cat "$temp_root/dp3.sh/home/data/wiki/index.md") == index ]] || fail 'Shell D-P3 no longer reproduces (update the spec)'
[[ -n $(find "$temp_root/dp3.sh/home/data" -maxdepth 1 -name 'wiki.backup-*' -print -quit) ]] || fail 'Shell D-P3 backup'
# Rust: HOME is exactly as before, and no rsync ran.
tree "$temp_root/dp3.home" > "$temp_root/dp3.before"; tree "$temp_root/dp3.rs/home" > "$temp_root/dp3.after"
diff -u "$temp_root/dp3.before" "$temp_root/dp3.after" >&2 || fail 'Rust changed HOME although a source was missing'
! grep -q '^rsync' "$temp_root/dp3.rs/calls" || fail 'Rust transferred before checking every source'
# A failed transfer of a later item: Shell leaves its .incoming-* path and has replaced the
# earlier items; Rust removes every staging path and replaces nothing.
make_source "$temp_root/dp3.src"
OAOS_FAKE_RSYNC_FAIL='USER.md' run_both dp3 --source user@host
for impl in sh rs; do
  [[ $(cat "$temp_root/dp3.$impl/exit") == 1 ]] && grep -Fxq 'Transfer failed for .hermes/memories/USER.md; existing target was preserved.' "$temp_root/dp3.$impl/stderr" || fail "$impl failed transfer"
done
tree "$temp_root/dp3.rs/home" > "$temp_root/dp3.after"
diff -u "$temp_root/dp3.before" "$temp_root/dp3.after" >&2 || fail 'Rust changed HOME although a transfer failed'
[[ -z $(find "$temp_root/dp3.rs/home" -name '*.incoming-*' -print -quit) ]] || fail 'Rust left a staging path'
[[ $(cat "$temp_root/dp3.sh/home/data/wiki/index.md") == index ]] || fail 'Shell partial replacement no longer reproduces'
cases=$((cases + 2))
printf 'PASS: M-05 D-P3 fixed in Rust (missing source or failed transfer leaves HOME unchanged); Shell behaviour recorded\n'

# --- M-06 the Shell script delegated every Rust case ----------------------------------------
n=$(delegated)
((n >= cases - 2)) || fail "only $n of the Rust cases ran the binary"
grep -qx 'help' "$temp_root/delegated" || fail 'delegate did not check the binary help'
printf 'PASS: M-06 %d runs delegated to oaos-company migrate project-to-company\n' "$n"
printf 'All project-to-company Shell/Rust comparisons passed (%d cases).\n' "$cases"
