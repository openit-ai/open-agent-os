#!/usr/bin/env bash
# Install state file (docs/spec/oaos-cli.md C-01..C-07): the jq, Python and oaos (Rust)
# implementations behind stage_mark / stage_status / state_valid must produce the same file and
# the same answers. Seeded random sequences over three editions, legacy-format starts, rejected
# writes, and the C-07 "no JSON reader" case. Needs jq, python3 and OAOS_BIN (oaos binary).
set -Eeuo pipefail
repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
temp_root=$(mktemp -d)
trap 'rm -rf -- "$temp_root"' EXIT
[[ -x ${OAOS_BIN:-} ]] || { printf 'FAIL: OAOS_BIN is not an executable\n' >&2; exit 1; }
command -v jq >/dev/null && command -v python3 >/dev/null || { printf 'FAIL: jq and python3 are required\n' >&2; exit 1; }

# One shell call: IMPL (jq|python|rust) OP ARGS... against OAOS_STATE_FILE.
cat > "$temp_root/run.sh" <<'SH'
set -u
. "$REPO/bootstrap/lib/common.sh"
. "$REPO/bootstrap/lib/platform.sh"
. "$REPO/bootstrap/lib/oaos-bin.sh"
impl=$1; shift
case $impl in
  rust) oaos_bin_path() { printf '%s\n' "$OAOS_BIN"; }
        oaos_bin_supports "$OAOS_BIN" state mark || { echo "OAOS_BIN lacks state" >&2; exit 9; } ;;
  jq) oaos_bin_path() { return 4; } ;;
  python) oaos_bin_path() { return 4; }; have_cmd() { [[ $1 != jq ]] && command -v "$1" >/dev/null 2>&1; } ;;
esac
op=$1; shift
case $op in
  mark) ( stage_mark "$@" ) 2>/dev/null ;;
  get) stage_status "$1" ;;
  valid) state_valid ;;
esac
SH

REPO=$repo_root OAOS_BIN=$OAOS_BIN TMP=$temp_root python3 - <<'PY'
import json, os, random, re, subprocess, sys
repo, tmp = os.environ["REPO"], os.environ["TMP"]
EDITIONS = {
    "personal": "prep hermes llm telegram gateway wiki harness cron mail verify",
    "project": "prep stack ingress team portal verify",
    "company": "c01 c02 c03 c10 c17",
}
STATUSES = ["pending", "done", "applied", "verified", "SKIP", "blocked", "failed"]
IMPLS = ["jq", "python", "rust"]
rng = random.Random(20261201)

def run(impl, path, edition, stages, *args):
    env = dict(os.environ, OAOS_STATE_FILE=path, OAOS_STATE_EDITION=edition, OAOS_STAGES=stages, OAOS_PLATFORM="linux")
    r = subprocess.run(["bash", os.path.join(tmp, "run.sh"), impl, *args], env=env, capture_output=True, text=True)
    return r.returncode, r.stdout

def norm(path):
    if not os.path.exists(path):
        return None
    text = open(path).read()
    return json.loads(re.sub(r'"updated_at": *"[^"]*"', '"updated_at": "T"', text))

failures = 0
def check(cond, message):
    global failures
    if not cond:
        failures += 1
        if failures <= 10:
            print("FAIL " + message)

ops_total = rejects = 0
for seq in range(80):
    paths = {i: os.path.join(tmp, "%s-%d.json" % (i, seq)) for i in IMPLS}
    if seq % 4 == 0:  # legacy file: top-level stages only, no "editions"
        legacy = {"edition": "personal", "updated_at": "2026-01-01T00:00:00Z",
                  "stages": {"prep": {"status": "done", "updated_at": "x", "detail": ""}}}
        for p in paths.values():
            json.dump(legacy, open(p, "w"))
    for step in range(8):
        edition = rng.choice(list(EDITIONS))
        stages = EDITIONS[edition]
        name = rng.choice(stages.split() + ["bogus"] * (step % 5 == 4))
        status = rng.choice(STATUSES + ["weird"] * (step % 7 == 6))
        detail = rng.choice(["", "", "not selected", "reason with spaces"])
        results = {i: run(i, paths[i], edition, stages, "mark", name, status, detail)[0] for i in IMPLS}
        ops_total += 1
        ok = {i: rc == 0 for i, rc in results.items()}
        rejects += not ok["rust"]
        check(len(set(ok.values())) == 1, "seq %d step %d mark %s %s %s %r: accepted %s" % (seq, step, edition, name, status, detail, ok))
        files = {i: norm(paths[i]) for i in IMPLS}
        check(files["jq"] == files["python"] == files["rust"], "seq %d step %d: files differ\n jq %s\n py %s\n rs %s" % (
            seq, step, files["jq"], files["python"], files["rust"]))
        for e, s in EDITIONS.items():
            probe = rng.choice(s.split())
            answers = {i: run(i, paths[i], e, s, "get", probe)[1].strip() for i in IMPLS}
            check(len(set(answers.values())) == 1, "seq %d step %d get %s/%s: %s" % (seq, step, e, probe, answers))
print("sequences: 80, marks: %d (rejected by all: %d), mismatches: %d" % (ops_total, rejects, failures))

# Validation: valid, absent and broken files.
bad = os.path.join(tmp, "broken.json"); open(bad, "w").write("{not json")
for label, path, want in (("valid", paths["rust"], 0), ("absent", os.path.join(tmp, "none.json"), 0), ("broken", bad, 1)):
    got = {i: run(i, path, "personal", EDITIONS["personal"], "valid")[0] for i in IMPLS}
    check(all((rc == 0) == (want == 0) for rc in got.values()), "state_valid %s: %s" % (label, got))
sys.exit(1 if failures else 0)
PY

# C-07: no oaos binary, no jq, no Python → cannot judge → 3 (was 0 = "valid").
printf '{"edition":"personal"}\n' > "$temp_root/s.json"
code=0
env OAOS_STATE_FILE="$temp_root/s.json" REPO="$repo_root" bash -c '
  . "$REPO/bootstrap/lib/common.sh"; . "$REPO/bootstrap/lib/platform.sh"
  oaos_bin_path() { return 4; }; have_cmd() { return 1; }; platform_python() { return 1; }
  hash -r; PATH=/nonexistent state_valid' 2>/dev/null || code=$?
[[ $code == 3 ]] || { printf 'FAIL: state_valid without any JSON reader exited %s (want 3)\n' "$code" >&2; exit 1; }
# A pinned release older than `oaos state` (v2.3.0): its help lacks the command, so the Shell
# keeps jq / Python instead of failing.
printf '#!/usr/bin/env bash\n[[ $1 == help ]] && echo "  oaos env get KEY"; exit 1\n' > "$temp_root/old-oaos"; chmod 700 "$temp_root/old-oaos"
rm -f "$temp_root/old.json"
env OAOS_STATE_FILE="$temp_root/old.json" REPO="$repo_root" OLD="$temp_root/old-oaos" OAOS_PLATFORM=linux bash -c '
  . "$REPO/bootstrap/lib/common.sh"; . "$REPO/bootstrap/lib/platform.sh"; . "$REPO/bootstrap/lib/oaos-bin.sh"
  oaos_bin_path() { printf "%s\n" "$OLD"; }
  stage_mark prep done && [[ $(stage_status prep) == done ]]' || { printf 'FAIL: an older pinned binary without `state` broke stage_mark\n' >&2; exit 1; }
printf 'PASS: jq, Python and oaos agree on state writes, reads and validation; no-reader case is 3; an older binary falls back\n'
