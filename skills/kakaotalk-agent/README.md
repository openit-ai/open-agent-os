# kakaotalk-agent

Gives an OAOS agent its own KakaoTalk account so it can record chats per speaker, write minutes, search them and reply — through the notifications of the official Android app only.

- Design: [ADR 0004](../../docs/adr/0004-kakaotalk-agent-mcp.md) (proposal). Check §4 (KakaoTalk operating policy, privacy law) first.
- Server side: `crates/oaos-kakao` (`relay`, `bridge`, `mcp`, `tunnel`), specs under `docs/spec/kakao-*.md`.
- Tests: `bash bootstrap/tests/kakao-contract-smoke.sh` (98 contract tests against the real binary; no phone or network needed).
- Not here yet: the phone helper app (stage K1) and USB-free HTTPS access (stage K2).

Install the skill: `hermes skills install openit-ai/open-agent-os/skills/kakaotalk-agent`
