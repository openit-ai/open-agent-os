#!/usr/bin/env bash
# Hermes .env rules (docs/spec/oaos-cli.md C-26/C-27): python-dotenv 1.2 is the reference,
# because Hermes loads ~/.hermes/.env with it (override=True). Every OAOS reader must give the
# same effective values:
#   - editions/project/portal/server.py  read_env()  (Python portal, standard library only)
#   - oaos env dump --json --file F       (crates/oaos-env, used by oaos and oaos-portal)
#   - bootstrap/lib/secret.sh oaos_env_get with the verified binary (OAOS_BIN)
# and every value oaos_secret_set writes must read back unchanged through python-dotenv (values
# containing "${" are rejected because Hermes would expand them).
# Cases: hand-written edge cases plus seeded random files over a hostile alphabet.
#
# Needs a Python with python-dotenv: OAOS_DOTENV_PYTHON, else python3 if it imports dotenv,
# else a temporary venv with python-dotenv==1.2.2 (network). OAOS_BIN = path to the oaos binary.
set -Eeuo pipefail
repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
temp_root=$(mktemp -d)
trap 'rm -rf -- "$temp_root"' EXIT
[[ -x ${OAOS_BIN:-} ]] || { printf 'FAIL: OAOS_BIN is not an executable\n' >&2; exit 1; }

python=${OAOS_DOTENV_PYTHON:-}
if [[ -z $python ]]; then
  if python3 -c 'import dotenv' 2>/dev/null; then
    python=python3
  else
    python3 -m venv "$temp_root/venv"
    "$temp_root/venv/bin/pip" install -q 'python-dotenv==1.2.2'
    python="$temp_root/venv/bin/python"
  fi
fi
printf 'reference: python-dotenv %s\n' "$("$python" -c 'import importlib.metadata as m; print(m.version("python-dotenv"))')"

env -i PATH="$PATH" HOME="$temp_root" OAOS_BIN="$OAOS_BIN" OAOS_REPO="$repo_root" OAOS_TEMP="$temp_root" \
  FROM_ENV=environment-value SHADOWED=environment-shadowed "$python" - <<'PY'
import importlib.util, json, os, random, subprocess, sys
import dotenv

repo, temp = os.environ["OAOS_REPO"], os.environ["OAOS_TEMP"]
spec = importlib.util.spec_from_file_location("portal", os.path.join(repo, "editions/project/portal/server.py"))
portal = importlib.util.module_from_spec(spec)
spec.loader.exec_module(portal)

CASES = [
    "A=1\nA=2\n", "SP = spaced \n", "export EX=1\nexportNO=2\n", "lower=ok\n'QK'=quoted\n",
    "Q=\"a\\\"b\\n\\t\\x\"\nS='raw\\n\\'q\\\\'\n", "HASH=val # comment\nNOSP=a#b\nQH=\"a # b\" # c\n",
    "J=\"x\" junk\n=bad\nOK=yes\n", "M=\"line1\nline2\"\nAFTER=1\n", "NOEQ\nNOEQ2 # c\nE=\n",
    "R=${A}-${MISSING:-d}-${FROM_ENV}-${SHADOWED}\nSHADOWED=file\nR2=${SHADOWED}\n",
    "N\nX=${N}\nY=${N:-default}\n", "C=1\r\nD=2\rE=\"a\r\nb\"\n", "  # indented comment\n\n\tT=\ttab\t\n",
    "U='unterminated\nV=ok\n", "W=\"unterminated\nX=ok\n", "Z=a\\\nb\n", "K='${FROM_ENV}'\n",
    "B=\"\\\\\\\"\"\n", "UNI=값 # 주석\n키=value\n", "", "\n\n", "ONLY", "TRAIL=v   ",
]
ALPHABET = list("AB_ab=#'\"\\${}: \t-") + ["\n", "\n", "\r\n", "export ", "${A}", "${B:-x}", "#c", "값"]
rng = random.Random(20261129)
for _ in range(600):
    CASES.append("".join(rng.choice(ALPHABET) for _ in range(rng.randint(1, 40))))

def rust(path):
    out = subprocess.run([os.environ["OAOS_BIN"], "env", "dump", "--json", "--file", path],
                         capture_output=True, text=True, check=True).stdout
    return json.loads(out)

failures = 0
for n, text in enumerate(CASES):
    path = os.path.join(temp, "case.env")
    with open(path, "w", encoding="utf-8", newline="") as f:
        f.write(text)
    reference = {k: v for k, v in dotenv.dotenv_values(path).items() if v is not None}
    results = {"python-portal": portal.read_env(path), "oaos-env": rust(path)}
    for name, got in results.items():
        if got != reference:
            failures += 1
            if failures <= 8:
                print("FAIL %s case %d %r\n  reference %r\n  got       %r" % (name, n, text, reference, got))
print("cases: %d, mismatches: %d" % (len(CASES), failures))

# Shell reader (secret.sh) with the verified binary, on the hand-written cases.
import re
shell = 'set -e; . "$1/bootstrap/lib/platform.sh"; . "$1/bootstrap/lib/secret.sh"; oaos_env_get "$2"'
home = os.path.join(temp, "hermes"); os.makedirs(home, mode=0o700, exist_ok=True); os.chmod(home, 0o700)
senv = dict(os.environ, HERMES_HOME=home, OAOS_PLATFORM="linux")
checked = shell_failures = 0
for n, text in enumerate(CASES[:23]):
    with open(os.path.join(home, ".env"), "w", encoding="utf-8", newline="") as f:
        f.write(text)
    reference = {k: v for k, v in dotenv.dotenv_values(os.path.join(home, ".env")).items() if v is not None}
    for key, want in reference.items():
        if not re.fullmatch(r"[A-Z][A-Z0-9_]*", key):
            continue
        got = subprocess.run(["bash", "-c", shell, "_", repo, key], env=senv, capture_output=True, text=True)
        checked += 1
        expect = want if want else None
        if (got.stdout if got.returncode == 0 else None) != expect:
            shell_failures += 1
            print("FAIL shell oaos_env_get case %d %s: want %r got %r (exit %d)" % (n, key, expect, got.stdout, got.returncode))
print("shell reads: %d, mismatches: %d" % (checked, shell_failures))

# Writer round trip: oaos_secret_set, then python-dotenv (what Hermes uses) reads it back.
write = 'set -e; . "$1/bootstrap/lib/platform.sh"; . "$1/bootstrap/lib/secret.sh"; oaos_secret_set RT_VALUE'
senv_w = dict(senv, OAOS_PLATFORM="linux")
CHARS = list("ab Z9_-=#'\"\\$ {}:.,/@!?\t") + ["값", "${", "${X}", "  "]
wrong = rejected = 0
for n in range(300):
    value = "".join(rng.choice(CHARS) for _ in range(rng.randint(1, 16)))
    if not value.strip("\t"):
        value = "x" + value
    path = os.path.join(home, ".env")
    with open(path, "w", encoding="utf-8") as f:
        f.write("KEEP=1\nRT_VALUE=old\n")
    os.chmod(path, 0o600)
    done = subprocess.run(["bash", "-c", write, "_", repo], env=senv_w, input=value, capture_output=True, text=True)
    back = dotenv.dotenv_values(path)
    if "${" in value:
        rejected += done.returncode != 0
        if done.returncode == 0 or back.get("RT_VALUE") != "old":
            wrong += 1; print("FAIL writer accepted or changed a ${ value %r" % value)
    elif done.returncode != 0 or back.get("RT_VALUE") != value or back.get("KEEP") != "1":
        wrong += 1
        if wrong <= 8:
            print("FAIL writer round trip %r -> %r (exit %d %s)" % (value, back.get("RT_VALUE"), done.returncode, done.stderr.strip()[:80]))
print("writer round trips: 300, rejected ${ values: %d, mismatches: %d" % (rejected, wrong))
sys.exit(1 if failures or shell_failures or wrong else 0)
PY
printf 'PASS: python-dotenv, the Python portal, oaos-env and secret.sh (read with the binary, write round trip) agree\n'
