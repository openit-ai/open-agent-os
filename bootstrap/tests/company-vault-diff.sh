#!/usr/bin/env bash
# SPDX-License-Identifier: BUSL-1.1
# Company edition: see LICENSE-COMPANY at the repository root.
# docs/spec/company-vault.md V-01..V-12: `oaos-company vault` (Rust) and
# editions/company/app/vault.py (Python) agree byte for byte.
#
#   OAOS_COMPANY_BIN=target/release/oaos-company bash bootstrap/tests/company-vault-diff.sh
#
# Every key is generated here for this run (never a real key) and no key value is printed.
# A fake `psql` on PATH plays the maintenance login (vault_key_usage / vault_key_inventory /
# vault_rekey_secret, one transaction per call) on a JSON file, and records each call (argv,
# PG* environment, SQL) so both implementations are shown to make the same external calls.
# The real-database path is covered by company-c05-smoke.sh and company-c17-smoke.sh.
set -Eeuo pipefail
repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
bin=${OAOS_COMPANY_BIN:-${SMOKE_OAOS_COMPANY_BIN:-}}
[[ -n $bin && -x $bin ]] || { printf 'OAOS_COMPANY_BIN (built oaos-company) is required.\n' >&2; exit 3; }
python3 -c 'from cryptography.hazmat.primitives.ciphers.aead import AESGCM' 2>/dev/null ||
  { printf 'Python cryptography is required.\n' >&2; exit 3; }
temp_root=$(mktemp -d)
trap 'rm -rf -- "$temp_root"' EXIT
fail() { printf 'FAIL: %s\n' "$1" >&2; exit 1; }
vault_py="$repo_root/editions/company/app/vault.py"
cases=0
mkdir -p "$temp_root/bin"

# --- helpers ------------------------------------------------------------------------------
cat > "$temp_root/bin/psql" <<'PY'
#!/usr/bin/env python3
"""Fake maintenance psql: the company.vault_* functions of migration 024 on a JSON file."""
import json, os, re, sys
db_path, log_path = os.environ["OAOS_FAKE_DB"], os.environ["OAOS_FAKE_LOG"]
sql = sys.stdin.read()
pg = {k: v for k, v in os.environ.items() if k.startswith("PG")}
with open(log_path, "a", encoding="utf-8") as log:
    log.write(json.dumps({"argv": sys.argv[1:], "pg": pg, "sql": sql}) + "\n")
if os.environ.get("OAOS_FAKE_PSQL_FAIL") == "1":
    sys.stderr.write("psql: error: connection refused\n"); sys.exit(2)
expected = {"PGHOST": "127.0.0.1", "PGHOSTADDR": "127.0.0.1", "PGUSER": "oaos_company_maint",
            "PGCONNECT_TIMEOUT": "10"}
if any(pg.get(k) != v for k, v in expected.items()) or "PGOPTIONS" in pg or "PGPASSWORD" in pg:
    sys.stderr.write("fake psql: unexpected connection settings\n"); sys.exit(2)
with open(db_path, encoding="utf-8") as f:
    db = json.load(f)
rows = db["rows"]
out = []
if "vault_key_usage()" in sql:
    usage = {}
    for r in rows:
        if r["state"] == "active":
            usage[r["version"]] = usage.get(r["version"], 0) + 1
    for v, n in db.get("phantom", {}).items():
        usage[int(v)] = usage.get(int(v), 0) + n
    out = ["%d\x1f%d" % item for item in sorted(usage.items())]
m = re.search(r"vault_key_inventory\((\d+), (\d+), (NULL|'([0-9a-f-]{36})'::uuid)\)", sql)
if m:
    below, limit, after = int(m.group(1)), min(int(m.group(2)), 1000), m.group(4)
    picked = sorted((r for r in rows if r["state"] == "active" and r["version"] < below
                     and (after is None or r["id"] > after)), key=lambda r: r["id"])[:limit]
    out = ["\x1f".join([r["id"], r["org"], r["owner"], r["provider"], r["purpose"], r["ct"],
                        r["nonce"], str(r["version"])]) for r in picked]
statements = re.findall(
    r"vault_rekey_secret\('([0-9a-f-]{36})'::uuid, (\d+), decode\('([A-Za-z0-9+/=]*)', 'base64'\), "
    r"decode\('([A-Za-z0-9+/=]*)', 'base64'\), decode\('([A-Za-z0-9+/=]*)', 'base64'\), (\d+)\);", sql)
if statements:
    by_id = {r["id"]: r for r in rows}
    for sid, old, old_ct, new_ct, new_nonce, target in statements:
        r = by_id.get(sid)
        if r is None or r["state"] != "active" or r["version"] != int(old) or r["ct"] != old_ct:
            out.append("changed"); continue
        r.update(ct=new_ct, nonce=new_nonce, version=int(target))
        out.append("rekeyed")
    with open(db_path + ".tmp", "w", encoding="utf-8") as f:
        json.dump(db, f)
    os.replace(db_path + ".tmp", db_path)
print("\n".join(out))
PY
chmod 700 "$temp_root/bin/psql"

cat > "$temp_root/tool.py" <<'PY'
"""Test-side Python: seal fixtures with vault.py and open what either implementation wrote."""
import base64, json, os, sys, uuid
sys.path.insert(0, sys.argv[1])
import vault
from cryptography.hazmat.primitives.ciphers.aead import AESGCM
mode, db_path = sys.argv[2], sys.argv[3]
def load():
    with open(db_path, encoding="utf-8") as f:
        return json.load(f)
def save(db):
    with open(db_path, "w", encoding="utf-8") as f:
        json.dump(db, f)
if mode == "new":
    save({"rows": []})
elif mode == "seed":  # seed DB ENV LEGACY_V1 VERSIONED [unreadable]
    env, legacy, versioned = sys.argv[4], int(sys.argv[5]), int(sys.argv[6])
    current, keys = vault.load_store(env)
    db = load()
    for n in range(legacy + versioned):
        org, owner = str(uuid.uuid4()), str(uuid.uuid4())
        provider, purpose = ("slack", "delegation") if n % 2 else ("google", "mailé")
        plain = os.urandom(24) + ("credential-%d" % n).encode()
        if n < legacy:
            nonce = os.urandom(12)
            ct = AESGCM(keys[1]).encrypt(nonce, plain, vault._aad(org, owner, provider, purpose))
            version = 1
        else:
            ct, nonce = vault.seal(plain, keys[current], org, owner, provider, purpose, current)
            version = current
        db["rows"].append({"id": str(uuid.uuid4()), "org": org, "owner": owner,
                           "provider": provider, "purpose": purpose, "state": "active",
                           "ct": base64.b64encode(ct).decode(), "nonce": base64.b64encode(nonce).decode(),
                           "version": version, "plain": plain.hex()})
    if len(sys.argv) > 7 and sys.argv[7] == "unreadable":
        db["rows"][-1]["ct"] = base64.b64encode(os.urandom(40)).decode()
    save(db)
elif mode == "check":  # check DB ENV: every active row opens with ENV's current key (V-05)
    current, keys = vault.load_store(sys.argv[4])
    opened = 0
    for r in load()["rows"]:
        if r["state"] != "active":
            continue
        assert r["version"] == current, "row not on the current key version"
        plain = vault.open_envelope(base64.b64decode(r["ct"]), base64.b64decode(r["nonce"]),
                                    keys[current], r["org"], r["owner"], r["provider"],
                                    r["purpose"], current)
        assert plain.hex() == r["plain"], "plaintext changed"
        try:
            vault.open_envelope(base64.b64decode(r["ct"]), base64.b64decode(r["nonce"]),
                                keys[current], r["org"], r["owner"], r["provider"],
                                r["purpose"], current + 1)
        except vault.VaultAccessDenied:
            pass
        else:
            raise AssertionError("key version not bound in the additional data")
        opened += 1
    print(opened)
elif mode == "versions":
    print(",".join(str(r["version"]) for r in sorted(load()["rows"], key=lambda r: r["id"])
                   if r["state"] == "active"))
elif mode == "phantom":
    db = load(); db["phantom"] = {sys.argv[4]: int(sys.argv[5])}; save(db)
elif mode == "revoke-last":
    db = load(); db["rows"][-1]["state"] = "revoked"; save(db)
elif mode == "add-version":
    db = load(); r = dict(db["rows"][0]); r["id"] = str(uuid.uuid4()); r["version"] = int(sys.argv[4])
    db["rows"].append(r); save(db)
PY
tool() { python3 -I "$temp_root/tool.py" "$repo_root/editions/company/app" "$@"; }

# Mask key values: only names and the shape of each value are compared or printed.
mask() { sed -E 's/^(OAOS_COMPANY_VAULT_KEY_V[0-9]+=)[A-Za-z0-9+\/]{43}=$/\1<key44>/' "$1"; }
modes() { stat -c '%a %n' "$@" | sed "s|$temp_root/||"; }

# run IMPL NAME ARGS...: one implementation in its own copy of the case directory.
run() {
  local impl=$1 name=$2 dir
  shift 2
  dir="$temp_root/$name.$impl"
  local code=0
  if [[ $impl == py ]]; then
    (cd "$dir" && OAOS_FAKE_DB="$dir/db.json" OAOS_FAKE_LOG="$dir/psql.log" \
      PATH="$temp_root/bin:$PATH" python3 "$vault_py" "$@" > "$dir/stdout" 2> "$dir/stderr") || code=$?
  else
    (cd "$dir" && OAOS_FAKE_DB="$dir/db.json" OAOS_FAKE_LOG="$dir/psql.log" \
      PATH="$temp_root/bin:$PATH" "$bin" vault "$@" > "$dir/stdout" 2> "$dir/stderr") || code=$?
  fi
  printf '%s\n' "$code" > "$dir/exit"
}

# Normalized view of a case directory after a run: everything except random bytes.
snapshot() {
  local dir=$1 f
  printf 'exit %s\n' "$(cat "$dir/exit")"
  printf -- '--- stdout\n'; cat "$dir/stdout"
  printf -- '--- stderr\n'; cat "$dir/stderr"
  for f in "$dir"/store/* "$dir"/backup/*/company.env; do
    [[ -e $f ]] || continue
    printf -- '--- %s (%s)\n' "${f#"$dir"/}" "$(stat -c %a "$f")" | sed -E 's/\.[a-z0-9_]{8}\//.<rand>\//; s/[0-9]{8}T[0-9]{6}Z/<stamp>/'
    if [[ -f $f && ! -L $f ]]; then mask "$f" | LC_ALL=C sed -n 'l'; fi
  done
  for f in "$dir"/backup/*; do
    [[ -d $f ]] && printf 'backup dir %s\n' "$(stat -c %a "$f")"
  done
  [[ -f $dir/db.json ]] && printf 'db versions %s\n' "$(tool versions "$dir/db.json")"
  if [[ -f $dir/psql.log ]]; then
    python3 -I - "$dir/psql.log" < "$temp_root/normalize.py"
  fi
}
cat > "$temp_root/normalize.py" <<'PY'
import json, re, sys
for line in open(sys.argv[1], encoding="utf-8"):
    call = json.loads(line)
    pg = dict(call["pg"])
    pg["PGPASSFILE"] = re.sub(r"^.*/(\.config/oaos-company/db-jobs\.pgpass)$", r"<home>/\1", pg.get("PGPASSFILE", ""))
    pg["PGDATABASE"] = pg.get("PGDATABASE", "")
    sql = re.sub(r"decode\('[A-Za-z0-9+/=]*', 'base64'\)", "decode(<b64>)", call["sql"])
    sql = re.sub(r"'[0-9a-f-]{36}'::uuid", "<uuid>", sql)
    print("psql", json.dumps(call["argv"]), json.dumps(pg, sort_keys=True))
    print(sql, end="")
PY

# compare NAME COMMAND ARGS...: same starting directory, both implementations, same result.
# Paths in ARGS are relative to the case directory.
prepare() { # prepare NAME: copy $temp_root/$NAME.base to .py and .rs (modes kept)
  rm -rf "$temp_root/$1.py" "$temp_root/$1.rs"
  cp -a "$temp_root/$1.base" "$temp_root/$1.py"
  cp -a "$temp_root/$1.base" "$temp_root/$1.rs"
  rm -f "$temp_root/$1.py/psql.log" "$temp_root/$1.rs/psql.log"
}
compare() {
  local name=$1
  shift
  prepare "$name"
  run py "$name" "$@"
  run rs "$name" "$@"
  snapshot "$temp_root/$name.py" > "$temp_root/$name.py.snap"
  snapshot "$temp_root/$name.rs" > "$temp_root/$name.rs.snap"
  if ! diff -u "$temp_root/$name.py.snap" "$temp_root/$name.rs.snap" > "$temp_root/$name.diff"; then
    cat "$temp_root/$name.diff" >&2
    fail "Python and Rust differ: $name ($*)"
  fi
  cases=$((cases + 1))
}
expect_exit() { # expect_exit NAME CODE
  [[ $(cat "$temp_root/$1.py/exit") == "$2" ]] || { cat "$temp_root/$1.py.snap" >&2; fail "$1: expected exit $2"; }
}

new_case() { # new_case NAME: empty case with a 0700 store and a 0700 key backup directory
  rm -rf "$temp_root/$1.base"
  mkdir -p "$temp_root/$1.base/store" "$temp_root/$1.base/backup"
  chmod 700 "$temp_root/$1.base/store" "$temp_root/$1.base/backup"
  printf 'PGDATABASE=oaos_company\nPGPORT=5432\n' > "$temp_root/$1.base/store/company.env"
  chmod 600 "$temp_root/$1.base/store/company.env"
  tool new "$temp_root/$1.base/db.json"
}
key_line() { python3 -c 'import base64,os; print("OAOS_COMPANY_VAULT_KEY_V%s=%s" % (__import__("sys").argv[1], base64.b64encode(os.urandom(32)).decode()))' "$1"; }

# --- V-01 command line contract -----------------------------------------------------------
new_case cli
for args in '' 'unknown' 'check-key' 'check-key a b' 'ensure-key' 'rotate store/company.env' \
            'check-usage' 'check-backup store/company.env' 'check-backup a b c d'; do
  # shellcheck disable=SC2086 # word splitting is the point: each string is one argv
  compare cli $args
  expect_exit cli 1
  [[ ! -s $temp_root/cli.rs/stdout && ! -s $temp_root/cli.rs/stderr ]] || fail "usage error printed text: $args"
done
printf 'PASS: V-01 usage errors exit 1 without output (%d cases)\n' "$cases"

# --- V-02 ensure-key / check-key on generated and damaged key files ------------------------
new_case ensure
compare ensure ensure-key store/company.env
expect_exit ensure 0
grep -Eq '^OAOS_COMPANY_VAULT_KEY_V1=[A-Za-z0-9+/]{43}=$' "$temp_root/ensure.rs/store/company.env" || fail 'Rust ensure-key wrote no V1 key'
[[ $(stat -c %a "$temp_root/ensure.rs/store/company.env") == 600 ]] || fail 'Rust ensure-key file mode'
# Each implementation accepts the file the other generated, and a re-run changes nothing.
cp -p "$temp_root/ensure.rs/store/company.env" "$temp_root/rs-made.env"
cp -p "$temp_root/ensure.py/store/company.env" "$temp_root/py-made.env"
for pair in "py:ensure.rs" "rs:ensure.py"; do
  impl=${pair%%:*} dir=${pair#*:}
  for command in check-key ensure-key; do
    rm -rf "$temp_root/x.$impl"; cp -a "$temp_root/$dir" "$temp_root/x.$impl"
    run "$impl" x "$command" store/company.env
    [[ $(cat "$temp_root/x.$impl/exit") == 0 ]] || fail "$impl $command on the other's key file"
    cmp -s "$temp_root/x.$impl/store/company.env" "$temp_root/$dir/store/company.env" || fail "$impl $command changed the other's key file"
  done
done
printf 'PASS: V-02 ensure-key writes the same layout; each implementation reads and keeps the other'"'"'s key file\n'

good=$(key_line 1)
good2=$(key_line 2)
damaged() { # damaged NAME CONTENT [MODE] [DIRMODE]
  new_case "$1"
  printf '%s' "$2" > "$temp_root/$1.base/store/company.env"
  chmod "${3:-600}" "$temp_root/$1.base/store/company.env"
  chmod "${4:-700}" "$temp_root/$1.base/store"
}
crlf=$(printf '%s\r\nPGDATABASE=x\r\n' "$good")
damaged_cases=0
check_damaged() {
  local name=$1
  for command in check-key ensure-key check-usage; do
    compare "$name" "$command" store/company.env
  done
  compare "$name" check-backup store/company.env store/company.env
  damaged_cases=$((damaged_cases + 1))
}
damaged d-ok "PGDATABASE=x
$good
"; check_damaged d-ok
damaged d-empty ""; check_damaged d-empty
damaged d-noeol "$good"; check_damaged d-noeol
damaged d-crlf "$crlf"; check_damaged d-crlf
damaged d-spaces "OAOS_COMPANY_VAULT_KEY_V1=  ${good#*=}
OAOS_COMPANY_VAULT_KEY_CURRENT= 1
"; check_damaged d-spaces
damaged d-unicode-space "OAOS_COMPANY_VAULT_KEY_V1=${good#*=}$(printf '\302\240\342\200\250x')
"; check_damaged d-unicode-space
damaged d-fs-sep "OAOS_COMPANY_VAULT_KEY_V1=${good#*=}$(printf '\034')
"; check_damaged d-fs-sep
damaged d-mode644 "$good
" 644; check_damaged d-mode644
damaged d-dir755 "$good
" 600 755; check_damaged d-dir755
damaged d-dup "$good
$good
"; check_damaged d-dup
damaged d-v01 "OAOS_COMPANY_VAULT_KEY_V01=${good#*=}
"; check_damaged d-v01
damaged d-v0 "OAOS_COMPANY_VAULT_KEY_V0=${good#*=}
"; check_damaged d-v0
damaged d-current-missing "$good
OAOS_COMPANY_VAULT_KEY_CURRENT=2
"; check_damaged d-current-missing
damaged d-current-only "OAOS_COMPANY_VAULT_KEY_CURRENT=1
"; check_damaged d-current-only
damaged d-current-bad "$good
OAOS_COMPANY_VAULT_KEY_CURRENT=one
"; check_damaged d-current-bad
damaged d-current-twice "$good
OAOS_COMPANY_VAULT_KEY_CURRENT=1
OAOS_COMPANY_VAULT_KEY_CURRENT=1
"; check_damaged d-current-twice
damaged d-two-keys "$good
$good2
OAOS_COMPANY_VAULT_KEY_CURRENT=2
"; check_damaged d-two-keys
damaged d-short "OAOS_COMPANY_VAULT_KEY_V1=${good:26:40}
"; check_damaged d-short
damaged d-nopad "${good%=}
"; check_damaged d-nopad
damaged d-badchar "${good:0:30}-${good:31}
"; check_damaged d-badchar
damaged d-31bytes "OAOS_COMPANY_VAULT_KEY_V1=$(python3 -c 'import base64,os; print(base64.b64encode(os.urandom(31)).decode())')
"; check_damaged d-31bytes
damaged d-bom "$(printf '\357\273\277')$good
"; check_damaged d-bom
damaged d-badutf8 "$(printf '\377\376')
$good
"; check_damaged d-badutf8
damaged d-noequals "OAOS_COMPANY_VAULT_KEY_V1
"; check_damaged d-noequals
# A symbolic link, a missing file and a directory in place of the file.
new_case d-symlink
mv "$temp_root/d-symlink.base/store/company.env" "$temp_root/d-symlink.base/real.env"
ln -s ../real.env "$temp_root/d-symlink.base/store/company.env"
check_damaged d-symlink
new_case d-missing; rm -f "$temp_root/d-missing.base/store/company.env"; check_damaged d-missing
new_case d-directory; rm -f "$temp_root/d-directory.base/store/company.env"
mkdir -m 600 "$temp_root/d-directory.base/store/company.env"; check_damaged d-directory
# A relative path without a directory part uses the current directory (os.path.dirname == '').
new_case d-relative
for command in check-key ensure-key; do
  prepare d-relative
  for impl in py rs; do
    chmod 700 "$temp_root/d-relative.$impl/store"
    dir="$temp_root/d-relative.$impl/store"
    code=0
    if [[ $impl == py ]]; then (cd "$dir" && python3 "$vault_py" "$command" company.env 2>/dev/null) || code=$?
    else (cd "$dir" && "$bin" vault "$command" company.env 2>/dev/null) || code=$?; fi
    printf '%s %s\n' "$code" "$(mask "$dir/company.env" | tr '\n' ' ')" > "$temp_root/d-relative.$impl.out"
  done
  cmp -s "$temp_root/d-relative.py.out" "$temp_root/d-relative.rs.out" || fail "relative path $command"
  cases=$((cases + 1))
done
printf 'PASS: V-02/V-03 key file rules agree on %d files (ensure-key, check-key, check-usage, check-backup)\n' "$((damaged_cases + 3))"

# --- V-04..V-06 rotation through the maintenance login --------------------------------------
# The same starting state is rotated by each implementation; the results (output, key file
# layout, key backups, rows moved, psql calls) must match, and each implementation must open
# what the other sealed.
new_case rot
python3 "$vault_py" ensure-key "$temp_root/rot.base/store/company.env"
tool seed "$temp_root/rot.base/db.json" "$temp_root/rot.base/store/company.env" 2 3
compare rot rotate store/company.env backup
expect_exit rot 0
grep -Fxq 'vault rotation retired: current key version 2, 5 credentials re-encrypted' "$temp_root/rot.rs/stdout" || fail 'Rust rotation summary'
# Rust re-encrypted Python's envelopes (legacy V1 and versioned): Python opens all of them.
[[ $(tool check "$temp_root/rot.rs/db.json" "$temp_root/rot.rs/store/company.env") == 5 ]] || fail 'Python opens what Rust sealed'
[[ $(tool check "$temp_root/rot.py/db.json" "$temp_root/rot.py/store/company.env") == 5 ]] || fail 'Python opens what Python sealed'
! grep -Eq 'credential-[0-9]|OAOS_COMPANY_VAULT_KEY_V[0-9]+=' "$temp_root/rot.rs/stdout" "$temp_root/rot.rs/stderr" || fail 'rotation printed secret material'
printf 'PASS: V-04 Python-sealed (legacy and versioned) rows rotated by Rust open in Python\n'

# Chain: Rust V2 -> Python V3 -> Rust V4, then each implementation's check-backup with the
# database opens every row (Rust opens Python's envelopes and vice versa).
rm -rf "$temp_root/chain.base"; cp -a "$temp_root/rot.rs" "$temp_root/chain.base"
rm -rf "$temp_root/chain.base/backup"; mkdir -m 700 "$temp_root/chain.base/backup"
rm -f "$temp_root/chain.base/psql.log" "$temp_root/chain.base/stdout" "$temp_root/chain.base/stderr" "$temp_root/chain.base/exit"
rm -rf "$temp_root/chain.py"; cp -a "$temp_root/chain.base" "$temp_root/chain.py"
run py chain rotate store/company.env backup
[[ $(cat "$temp_root/chain.py/exit") == 0 ]] && grep -Fxq 'vault rotation retired: current key version 3, 5 credentials re-encrypted' "$temp_root/chain.py/stdout" || fail 'Python rotation of Rust envelopes'
rm -rf "$temp_root/chain.rs"; cp -a "$temp_root/chain.py" "$temp_root/chain.rs"
run rs chain rotate store/company.env backup
[[ $(cat "$temp_root/chain.rs/exit") == 0 ]] && grep -Fxq 'vault rotation retired: current key version 4, 5 credentials re-encrypted' "$temp_root/chain.rs/stdout" || fail 'Rust rotation of Python envelopes'
[[ $(tool check "$temp_root/chain.rs/db.json" "$temp_root/chain.rs/store/company.env") == 5 ]] || fail 'Python opens the chained Rust rotation'
cp -p "$temp_root/chain.rs/store/company.env" "$temp_root/chain.rs/store/restored.env"
rm -f "$temp_root/chain.rs/psql.log"
rm -rf "$temp_root/chain2.base"; cp -a "$temp_root/chain.rs" "$temp_root/chain2.base"
compare chain2 check-backup store/company.env store/restored.env oaos_company
expect_exit chain2 0
grep -Fxq 'key versions restored: 4; credentials opened: 5' "$temp_root/chain2.rs/stdout" || fail 'check-backup with the database'
cases=$((cases + 2))
printf 'PASS: V-05 rotation chain Rust V2 -> Python V3 -> Rust V4; both check-backup runs open all 5 rows\n'

# Pending (a writer still uses the old key), an unreadable envelope, a failing psql, a key
# version in use that the file lacks, and a resumed rotation.
rm -rf "$temp_root/pend.base"; cp -a "$temp_root/rot.base" "$temp_root/pend.base"
tool phantom "$temp_root/pend.base/db.json" 1 1
compare pend rotate store/company.env backup
expect_exit pend 3
grep -Fxq 'vault rotation pending: current key version 2, 5 credentials re-encrypted' "$temp_root/pend.rs/stdout" || fail 'pending rotation summary'
# Resume after the writer stopped: the second run retires V1.
for impl in py rs; do
  tool phantom "$temp_root/pend.$impl/db.json" 1 0
done
for impl in py rs; do run "$impl" pend rotate store/company.env backup; done
snapshot "$temp_root/pend.py" > "$temp_root/pend.py.snap"; snapshot "$temp_root/pend.rs" > "$temp_root/pend.rs.snap"
diff -u "$temp_root/pend.py.snap" "$temp_root/pend.rs.snap" >&2 || fail 'resumed rotation differs'
grep -Fxq 'vault rotation retired: current key version 2, 0 credentials re-encrypted' "$temp_root/pend.rs/stdout" || fail 'resumed rotation summary'
cases=$((cases + 1))

new_case bad
python3 "$vault_py" ensure-key "$temp_root/bad.base/store/company.env"
tool seed "$temp_root/bad.base/db.json" "$temp_root/bad.base/store/company.env" 1 2 unreadable
compare bad rotate store/company.env backup
expect_exit bad 3
grep -Fxq 'Vault key rotation stopped: credential is unavailable.' "$temp_root/bad.rs/stderr" || fail 'unreadable envelope stops rotation'
[[ $(tool versions "$temp_root/bad.rs/db.json") == 1,1,1 ]] || fail 'failed rotation moved rows'
rm -rf "$temp_root/bad2.base"; cp -a "$temp_root/bad.py" "$temp_root/bad2.base"
rm -f "$temp_root/bad2.base/psql.log"
tool revoke-last "$temp_root/bad2.base/db.json"
compare bad2 rotate store/company.env backup
expect_exit bad2 0

rm -rf "$temp_root/down.base"; cp -a "$temp_root/rot.base" "$temp_root/down.base"
prepare down
for impl in py rs; do OAOS_FAKE_PSQL_FAIL=1 run "$impl" down rotate store/company.env backup; done
snapshot "$temp_root/down.py" > "$temp_root/down.py.snap"; snapshot "$temp_root/down.rs" > "$temp_root/down.rs.snap"
diff -u "$temp_root/down.py.snap" "$temp_root/down.rs.snap" >&2 || fail 'psql failure differs'
grep -Fxq 'Vault key rotation stopped: vault maintenance query failed.' "$temp_root/down.rs/stderr" || fail 'psql failure message'
cases=$((cases + 1))

rm -rf "$temp_root/usage.base"; cp -a "$temp_root/rot.base" "$temp_root/usage.base"
compare usage check-usage store/company.env
grep -Fxq 'current key version 1; active credentials per version: 1:5' "$temp_root/usage.rs/stdout" || fail 'check-usage summary'
tool add-version "$temp_root/usage.base/db.json" 9
compare usage check-usage store/company.env
expect_exit usage 3
grep -Fxq 'Vault key usage check failed: a key version in use is missing.' "$temp_root/usage.rs/stderr" || fail 'missing version message'
new_case usage-none
python3 "$vault_py" ensure-key "$temp_root/usage-none.base/store/company.env"
compare usage-none check-usage store/company.env
grep -Fxq 'current key version 1; active credentials per version: none' "$temp_root/usage-none.rs/stdout" || fail 'check-usage none'
# Database settings come from the file first, then the environment (PGDATABASE, PGPORT).
for setting in 'PGDATABASE=bad-name' 'PGPORT=54x2' 'PGDATABASE='; do
  rm -rf "$temp_root/settings.base"; cp -a "$temp_root/usage-none.base" "$temp_root/settings.base"
  python3 - "$temp_root/settings.base/store/company.env" "$setting" <<'PY'
import sys
path, setting = sys.argv[1], sys.argv[2]
name = setting.split("=")[0]
lines = [l for l in open(path).read().splitlines() if not l.startswith(name + "=")]
open(path, "w").write("\n".join([setting] + lines) + "\n")
PY
  compare settings check-usage store/company.env
  expect_exit settings 3
done
rm -rf "$temp_root/settings.base"; cp -a "$temp_root/usage-none.base" "$temp_root/settings.base"
sed -i '/^PGDATABASE=/d; /^PGPORT=/d' "$temp_root/settings.base/store/company.env"
PGDATABASE=from_env PGPORT=6543 PGOPTIONS='-c role=x' compare settings check-usage store/company.env
grep -q '"PGDATABASE": "from_env"' "$temp_root/settings.rs.snap" && grep -q '"PGPORT": "6543"' "$temp_root/settings.rs.snap" || fail 'environment fallback for database settings'
printf 'PASS: V-06 pending, resume, unreadable envelope, psql failure, check-usage and database settings agree\n'

# --- V-07 check-backup: every live key, constant-time comparison, canary ---------------------
new_case backup
python3 "$vault_py" ensure-key "$temp_root/backup.base/store/company.env"
k1=$(grep '^OAOS_COMPANY_VAULT_KEY_V1=' "$temp_root/backup.base/store/company.env")
other=$(key_line 1)
write_restored() { printf '%s\n' "$@" > "$temp_root/backup.base/store/restored.env"; chmod 600 "$temp_root/backup.base/store/restored.env"; }
write_restored "$k1"; compare backup check-backup store/company.env store/restored.env; expect_exit backup 0
grep -Fxq 'key versions restored: 1; credentials opened: 0' "$temp_root/backup.rs/stdout" || fail 'check-backup summary'
write_restored "$k1" "$good2" 'OAOS_COMPANY_VAULT_KEY_CURRENT=2'; compare backup check-backup store/company.env store/restored.env; expect_exit backup 0
write_restored "$other"; compare backup check-backup store/company.env store/restored.env; expect_exit backup 3
grep -Fxq 'Vault key backup restore check failed.' "$temp_root/backup.rs/stderr" || fail 'wrong key backup message'
write_restored "$good2" 'OAOS_COMPANY_VAULT_KEY_CURRENT=2'; compare backup check-backup store/company.env store/restored.env; expect_exit backup 3
write_restored "$k1" 'OAOS_COMPANY_VAULT_KEY_CURRENT=2'; compare backup check-backup store/company.env store/restored.env; expect_exit backup 3
write_restored 'PGDATABASE=x'; compare backup check-backup store/company.env store/restored.env; expect_exit backup 3
write_restored "$k1"; chmod 644 "$temp_root/backup.base/store/restored.env"; compare backup check-backup store/company.env store/restored.env; expect_exit backup 3
# With the database: a row on a version the backup lacks fails; '' means no database.
write_restored "$k1"
tool seed "$temp_root/backup.base/db.json" "$temp_root/backup.base/store/company.env" 1 1
compare backup check-backup store/company.env store/restored.env oaos_company; expect_exit backup 0
grep -Fxq 'key versions restored: 1; credentials opened: 2' "$temp_root/backup.rs/stdout" || fail 'check-backup opened rows'
compare backup check-backup store/company.env store/restored.env ''; expect_exit backup 0
tool add-version "$temp_root/backup.base/db.json" 5
compare backup check-backup store/company.env store/restored.env oaos_company; expect_exit backup 3
grep -q 'hmac.compare_digest' "$vault_py" && grep -q 'ct_eq' "$repo_root/crates/oaos-company/src/vault.rs" || fail 'constant-time comparison in both implementations'
printf 'PASS: V-07 check-backup agrees (missing, wrong, extra and newer keys; database rows; canary)\n'

printf 'All Company vault Python/Rust comparisons passed (%d cases).\n' "$cases"
