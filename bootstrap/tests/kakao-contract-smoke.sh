#!/usr/bin/env bash
# oaos-kakao contract tests (docs/spec/kakao-relay.md, kakao-mcp.md, kakao-bridge.md; ADR 0004).
# Runs the real binary against isolated temp databases, a fake `hermes`, a fake `adb` and a fake
# phone. Touches nothing outside temp dirs and contacts no phone, relay or Kakao service.
#   OAOS_KAKAO_BIN   binary under test (default target/release/oaos-kakao, built when missing)
set -Eeuo pipefail
repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
bin=${OAOS_KAKAO_BIN:-$repo_root/target/release/oaos-kakao}
if [[ ! -x $bin ]]; then
  (cd "$repo_root" && cargo build --release --locked -p oaos-kakao)
fi
python=$(command -v python3 || command -v python) || { echo 'FAIL: python3 is required to drive the contract tests' >&2; exit 1; }
cd "$repo_root/crates/oaos-kakao/tests/contract"
for suite in relay_contract mcp_contract bridge_contract; do
  printf '== %s\n' "$suite"
  KAKAO_IMPL=rust KAKAO_AGENT_BIN=$bin "$python" -I -c '
import sys, unittest
sys.path.insert(0, ".")
module = __import__(sys.argv[1])
result = unittest.TextTestRunner(verbosity=1).run(unittest.defaultTestLoader.loadTestsFromModule(module))
sys.exit(not result.wasSuccessful())' "$suite"
done
printf 'PASS: oaos-kakao contract (relay, mcp, bridge)\n'
