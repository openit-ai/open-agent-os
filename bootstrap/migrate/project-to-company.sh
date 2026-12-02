#!/usr/bin/env bash
# SPDX-License-Identifier: BUSL-1.1
# Company edition: see LICENSE-COMPANY at the repository root.
set -Eeuo pipefail

# The Rust port (`oaos-company migrate project-to-company`, docs/spec/company-vault.md §M) runs
# the same migration and checks every source before it replaces anything (D-P3). Use it when a
# verified binary has that command; otherwise the Shell code below runs unchanged. A dry run
# never downloads a binary. OAOS_COMPANY_SHELL=1 keeps the Shell code (comparison tests).
# Keep syntax compatible with macOS Bash 3.2.
oaos_migrate_repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
# shellcheck source=bootstrap/lib/platform.sh
. "$oaos_migrate_repo_root/bootstrap/lib/platform.sh"
# shellcheck source=bootstrap/lib/oaos-bin.sh
. "$oaos_migrate_repo_root/bootstrap/lib/oaos-bin.sh"
oaos_migrate_delegate() {
  local arg bin offline=${OAOS_BIN_OFFLINE:-0}
  [[ ${OAOS_COMPANY_SHELL:-0} != 1 ]] || return 0
  os_detect >/dev/null 2>&1 || return 0
  for arg in ${1+"$@"}; do [[ $arg != --dry-run ]] || offline=1; done
  bin=$(OAOS_BIN_OFFLINE=$offline oaos_company_bin_for migrate project-to-company 2>/dev/null) || return 0
  [[ -n $bin ]] || return 0
  OAOS_REPO_ROOT=$oaos_migrate_repo_root
  export OAOS_REPO_ROOT
  exec "$bin" migrate project-to-company ${1+"$@"}
}
oaos_migrate_delegate ${1+"$@"}

source_host=''
dry_run=0
include_config=0
usage() {
  cat <<'HELP'
Usage: bash bootstrap/migrate/project-to-company.sh --source user@host [--dry-run] [--include-config] [--help]
Run on the Company server to copy the Project wiki, memory and settings.
Approved Project portal applicants are written to ~/.config/oaos-company/member-candidates.json
(0600) as member candidates (state invited); the G10 mapping stays with the administrator.
Hermes .env and credentials are never copied; re-register them at the Company gate.
Existing targets are preserved as .backup-<timestamp> before replacement, and the Project source is left unchanged.
Reverse (Company->Project) conversion is out of scope.
HELP
}
while (($#)); do
  case $1 in
    --source) (($# >= 2)) || { usage >&2; exit 1; }; source_host=$2; shift 2 ;;
    --dry-run) dry_run=1; shift ;;
    --include-config) include_config=1; shift ;;
    --help|-h) usage; exit 0 ;;
    *) usage >&2; exit 1 ;;
  esac
done
[[ $source_host =~ ^[A-Za-z_][A-Za-z0-9_.-]*@[A-Za-z0-9][A-Za-z0-9.-]*$ ]] || { usage >&2; exit 1; }
[[ -n ${HOME:-} ]] || { printf 'HOME is required.\n' >&2; exit 1; }

paths=(data/wiki .hermes/SOUL.md .hermes/memories/USER.md .hermes/memories/MEMORY.md)
((include_config)) && paths+=(.hermes/config.yaml)
printf 'Source: %s\n' "$source_host"
printf 'Hermes .env and credentials are excluded. Re-enter all Company credentials after migration.\n'
printf 'Wiki note: the Company gate indexes only public wiki documents with a verified source ACL and copies a personal wiki after owner confirmation.\n'
for relative in "${paths[@]}"; do
  printf '%s: %s:~/%s -> %s/%s\n' "$([[ $dry_run == 1 ]] && printf PLAN || printf COPY)" "$source_host" "$relative" "$HOME" "$relative"
done
printf '%s: %s:~/oaos/portal/portal.db approved applicants -> %s/.config/oaos-company/member-candidates.json (when the portal exists)\n' \
  "$([[ $dry_run == 1 ]] && printf PLAN || printf EXPORT)" "$source_host" "$HOME"
printf 'Reverse (Company->Project) conversion is out of scope.\n'
((dry_run)) && exit 0
command -v rsync >/dev/null || { printf 'rsync is required.\n' >&2; exit 3; }
command -v ssh >/dev/null || { printf 'ssh is required.\n' >&2; exit 3; }
timestamp=$(date -u +%Y%m%dT%H%M%SZ)
for relative in "${paths[@]}"; do
  target="$HOME/$relative"
  if ! ssh -o BatchMode=yes -- "$source_host" "test -e \"\$HOME/$relative\""; then
    printf 'Source missing or inaccessible: %s\n' "$relative" >&2
    exit 3
  fi
  mkdir -p "$(dirname "$target")"
  staging="${target}.incoming-${timestamp}-$$"
  [[ ! -e $staging ]] || { printf 'Staging path exists: %s\n' "$staging" >&2; exit 1; }
  # A directory is copied by its contents (trailing slash); without it rsync
  # would nest the source inside the staging path (~/data/wiki/wiki).
  source_path="$source_host:~/$relative"
  if ssh -o BatchMode=yes -- "$source_host" "test -d \"\$HOME/$relative\""; then
    source_path+=/
  fi
  if ! rsync -a -e 'ssh -o BatchMode=yes' -- "$source_path" "$staging"; then
    printf 'Transfer failed for %s; existing target was preserved.\n' "$relative" >&2
    exit 1
  fi
  if [[ -e $target ]]; then
    backup="${target}.backup-${timestamp}"
    [[ ! -e $backup ]] || { printf 'Backup path exists: %s\n' "$backup" >&2; exit 1; }
    mv -- "$target" "$backup"
    printf 'Preserved existing %s at %s\n' "$relative" "$backup"
  fi
  mv -- "$staging" "$target"
done
# ADR 0002: approved portal applicants become Company member candidates. The export script runs
# on the Project host from stdin, reading its portal.db read-only; nothing is changed there.
if ssh -o BatchMode=yes -- "$source_host" "test -e \"\$HOME/oaos/portal/portal.db\""; then
  candidates_dir="$HOME/.config/oaos-company"
  (umask 077; mkdir -p "$candidates_dir") && chmod 700 "$candidates_dir"
  candidates_tmp=$(mktemp "$candidates_dir/.member-candidates.XXXXXX")
  repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
  if ssh -o BatchMode=yes -- "$source_host" 'python3 -I - "$HOME/oaos/portal/portal.db"' \
       < "$repo_root/editions/project/portal/export-candidates.py" > "$candidates_tmp" &&
     python3 -I -c 'import json, sys; json.load(open(sys.argv[1], encoding="utf-8"))["candidates"]' "$candidates_tmp"; then
    chmod 600 "$candidates_tmp"
    mv -- "$candidates_tmp" "$candidates_dir/member-candidates.json"
    printf 'Member candidates from the Project portal: %s (confirm them at the Company G10 mapping)\n' \
      "$(python3 -I -c 'import json, sys; print(len(json.load(open(sys.argv[1], encoding="utf-8"))["candidates"]))' "$candidates_dir/member-candidates.json")"
  else
    rm -f -- "$candidates_tmp"
    printf 'WARN: portal applicants could not be exported; the copied files are unaffected.\n' >&2
  fi
fi
if [[ -d $HOME/data/wiki/.git ]]; then
  git -C "$HOME/data/wiki" log -1 --format='Wiki latest commit: %h %s' 2>/dev/null || true
  printf 'Wiki files: '
  find "$HOME/data/wiki" -path "$HOME/data/wiki/.git" -prune -o -type f -print | wc -l
fi
printf 'Recovery point: migration %s. Replaced targets keep a .backup-%s copy.\n' "$timestamp" "$timestamp"
printf 'Next: re-index the ACL-checked public wiki, confirm personal wiki ownership, and re-enter credentials at the Company gate.\n'
