#!/usr/bin/env bash
# bootstrap/lib/oaos-bin.sh (docs/spec/oaos-cli.md §11): download, verify against the committed
# lock, cache, refuse tampered or insecure sources, fall back when no binary exists.
# Serves fake release assets from a local HTTP server; touches nothing outside a temp dir.
set -Eeuo pipefail
repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
temp_root=$(mktemp -d)
server_pid=''
cleanup() {
  if [[ -n $server_pid ]]; then kill "$server_pid" 2>/dev/null || true; wait "$server_pid" 2>/dev/null || true; fi
  rm -rf -- "$temp_root" 2>/dev/null || true
}
trap cleanup EXIT
fail() { printf 'FAIL: %s\n' "$1" >&2; [[ -f $temp_root/http.log ]] && tail -n 20 "$temp_root/http.log" >&2; exit 1; }
# shellcheck source=bootstrap/lib/platform.sh
. "$repo_root/bootstrap/lib/platform.sh"
# shellcheck source=bootstrap/lib/oaos-bin.sh
. "$repo_root/bootstrap/lib/oaos-bin.sh"
os_detect >/dev/null || fail 'os_detect'
target=$(oaos_bin_target) || fail "no target for $OAOS_PLATFORM/$(uname -m)"
asset=$(oaos_bin_asset oaos)
printf 'platform %s → %s\n' "$OAOS_PLATFORM" "$asset"

release="$temp_root/release"; mkdir -p "$release"
printf '#!/usr/bin/env bash\necho fake-oaos-%s\n' "$target" > "$release/$asset"
sha=$(platform_sha256 "$release/$asset")
lock="$temp_root/oaos-bin.lock"
printf '# version v0.0.0-test\n%s  %s\n%s  oaos-portal-other-target\n' "$sha" "$asset" "$(printf '0%.0s' {1..64})" > "$lock"
python=$(command -v python3 || command -v python)
port=$("$python" -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()')
(cd "$release" && exec "$python" -m http.server "$port" --bind 127.0.0.1 >"$temp_root/http.log" 2>&1) &
server_pid=$!
for _ in $(seq 1 50); do curl -fsS -o /dev/null "http://127.0.0.1:$port/" 2>/dev/null && break; sleep 0.1; done
export HOME="$temp_root/home" OAOS_TEST_MODE=1 OAOS_BIN_LOCK="$lock" OAOS_BIN_BASE_URL="http://127.0.0.1:$port"
mkdir -p "$HOME"
unset OAOS_BIN OAOS_BIN_CACHE OAOS_BIN_OFFLINE
requests() { grep -c "GET /$asset" "$temp_root/http.log" || true; }

# 1. download + verify + cache
code=0; path=$(oaos_bin_path oaos 2>"$temp_root/err") || code=$?
[[ $code == 0 ]] || fail "first resolve exited $code: $(cat "$temp_root/err")"
[[ $path == "$HOME/.oaos/cache/bin/v0.0.0-test/$asset" && -x $path ]] || fail "unexpected path $path"
[[ $(platform_sha256 "$path") == "$sha" ]] || fail 'cached binary differs from the lock'
[[ $(requests) == 1 ]] || fail 'expected one download'
# 2. second call reuses the cache
[[ $(oaos_bin_path oaos) == "$path" && $(requests) == 1 ]] || fail 'cache not reused'
# 3. damaged cache entry is fetched again and verified
printf 'tampered\n' >> "$path"
[[ $(oaos_bin_path oaos) == "$path" && $(platform_sha256 "$path") == "$sha" && $(requests) == 2 ]] || fail 'damaged cache not replaced'
printf 'PASS: download, SHA-256 against the committed lock, cache reuse, damaged cache replaced\n'

# 4. tampered release asset: BLOCKED and nothing kept
rm -rf "$HOME/.oaos"
cp "$release/$asset" "$temp_root/good"; printf 'evil\n' >> "$release/$asset"
code=0; oaos_bin_path oaos >/dev/null 2>"$temp_root/err" || code=$?
[[ $code == 3 ]] && grep -Fq 'does not match the SHA-256' "$temp_root/err" || fail "tampered asset exit $code"
[[ -z $(find "$HOME/.oaos/cache/bin" -type f 2>/dev/null) ]] || fail 'tampered download left a file'
cp "$temp_root/good" "$release/$asset"
# 5. insecure source outside test mode: BLOCKED
code=0; OAOS_TEST_MODE=0 oaos_bin_path oaos >/dev/null 2>&1 || code=$?
[[ $code == 3 ]] || fail "plain http outside test mode exit $code"
code=0; OAOS_BIN_BASE_URL=http://example.com oaos_bin_path oaos >/dev/null 2>&1 || code=$?
[[ $code == 3 ]] || fail "remote plain http exit $code"
printf 'PASS: tampered asset and insecure sources are BLOCKED (3) and leave nothing behind\n'

# 6. no binary: 4 (no lock, asset not pinned, unknown tool, offline without cache, download error)
code=0; OAOS_BIN_LOCK="$temp_root/absent.lock" oaos_bin_path oaos >/dev/null 2>&1 || code=$?; [[ $code == 4 ]] || fail "no lock exit $code"
printf '# version v0.0.0-test\n' > "$temp_root/empty.lock"
code=0; OAOS_BIN_LOCK="$temp_root/empty.lock" oaos_bin_path oaos >/dev/null 2>&1 || code=$?; [[ $code == 4 ]] || fail "unpinned asset exit $code"
code=0; oaos_bin_path nonsense >/dev/null 2>&1 || code=$?; [[ $code == 4 ]] || fail "unknown tool exit $code"
code=0; OAOS_BIN_OFFLINE=1 oaos_bin_path oaos >/dev/null 2>&1 || code=$?; [[ $code == 4 ]] || fail "offline exit $code"
code=0; ( unset OAOS_BIN_BASE_URL; oaos_bin_path oaos ) >/dev/null 2>&1 || code=$?; [[ $code == 4 ]] || fail "test mode without a test URL downloaded (exit $code)"
mv "$release/$asset" "$temp_root/moved"
code=0; oaos_bin_path oaos >/dev/null 2>&1 || code=$?; [[ $code == 4 ]] || fail "download error exit $code"
mv "$temp_root/moved" "$release/$asset"
if [[ $target != *-linux-musl ]]; then
  code=0; oaos_bin_path oaos-portal >/dev/null 2>&1 || code=$?; [[ $code == 4 ]] || fail "portal on $target exit $code"
fi
# 7. OAOS_BIN override
printf '#!/usr/bin/env bash\n' > "$temp_root/mine"; chmod 700 "$temp_root/mine"
[[ $(OAOS_BIN="$temp_root/mine" oaos_bin_path oaos) == "$temp_root/mine" ]] || fail 'OAOS_BIN override'
code=0; OAOS_BIN="$temp_root/absent" oaos_bin_path oaos >/dev/null 2>&1 || code=$?; [[ $code == 3 ]] || fail "missing OAOS_BIN exit $code"
printf 'PASS: no lock, unpinned asset, unknown tool, offline, download error → 4 (Shell fallback); OAOS_BIN override\n'

# 8. oaos-company (Company edition, BUSL-1.1): Linux musl asset only, OAOS_COMPANY_BIN override,
# and oaos_company_bin_for uses the binary only for commands its help lists.
if [[ $target == *-linux-musl ]]; then
  [[ $(oaos_bin_asset oaos-company) == "oaos-company-$target" ]] || fail 'oaos-company asset name'
else
  code=0; oaos_bin_asset oaos-company >/dev/null 2>&1 || code=$?; [[ $code == 4 ]] || fail "oaos-company on $target exit $code"
fi
code=0; OAOS_BIN_LOCK="$lock" oaos_bin_path oaos-company >/dev/null 2>&1 || code=$?; [[ $code == 4 ]] || fail "unpinned oaos-company exit $code"
printf '#!/usr/bin/env bash\n[[ ${1:-} == help ]] && printf "  oaos-company vault check-key ENV_FILE\\n"\n' > "$temp_root/company"; chmod 700 "$temp_root/company"
[[ $(OAOS_COMPANY_BIN="$temp_root/company" oaos_bin_path oaos-company) == "$temp_root/company" ]] || fail 'OAOS_COMPANY_BIN override'
code=0; OAOS_COMPANY_BIN="$temp_root/absent" oaos_bin_path oaos-company >/dev/null 2>&1 || code=$?; [[ $code == 3 ]] || fail "missing OAOS_COMPANY_BIN exit $code"
[[ $(OAOS_COMPANY_BIN="$temp_root/company" oaos_company_bin_for vault check-key) == "$temp_root/company" ]] || fail 'oaos_company_bin_for listed command'
code=0; ( OAOS_COMPANY_BIN="$temp_root/company" oaos_company_bin_for vault rotate ) >/dev/null 2>&1 || code=$?; [[ $code == 4 ]] || fail "unlisted command exit $code"
printf 'PASS: oaos-company asset (Linux only), OAOS_COMPANY_BIN override, oaos_company_bin_for checks the help\n'
