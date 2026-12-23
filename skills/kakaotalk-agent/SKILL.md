---
name: kakaotalk-agent
description: "Give the agent its own KakaoTalk account: record rooms, write minutes, reply."
version: 0.1.0
author: OpenIT (openit-ai), Hermes Agent
license: Apache-2.0
platforms: [linux]
metadata:
  hermes:
    tags: [kakaotalk, messaging, mcp, minutes, android, oaos]
    related_skills: [oaos-ops]
required_environment_variables:
  - name: KAKAO_RELAY_KEY
    prompt: "Relay key shared by the phone helper app and the host (random, 32+ characters)"
    help: "Store it in your own terminal: bash bootstrap/bin/oaos-secret-set KAKAO_RELAY_KEY"
    required_for: "relay, bridge and MCP"
---

# KakaoTalk Agent Account

The agent gets **its own KakaoTalk account** (a dedicated phone number) on an Android phone. People invite that account into 1:1 and group chats; the agent records the conversation per speaker, writes minutes, searches it and — where the policy allows — takes part. Only the notifications the official app posts on that phone are read: no unofficial protocol, no app database, no screen automation.

Status: **proposal (ADR 0004, stage K0)** — the server side is here; the phone helper app is published in stage K1. Read ADR 0004 §4 (KakaoTalk operating policy, privacy law) before using it with other people's conversations.

## When to Use

- "Record this group chat and send me minutes every morning."
- "What did we agree on in the project room last Tuesday?" — `search_messages`, then `get_transcript`.
- "Reply in the family room that I'll be late." — `post_to_room`, after the user approved the exact text.
- Setting up or diagnosing the relay, bridge, tunnel or MCP server.

## Pieces

| Command | Runs as | Does |
|---|---|---|
| `oaos-kakao relay` | systemd user service | Loopback relay (127.0.0.1:18773) between the phone helper app and this host; SQLite record and search |
| `oaos-kakao bridge` | systemd user service | Hands allowed messages to the room's Hermes session and sends the answer back as an inline reply |
| `oaos-kakao tunnel` | systemd user service (USB setups) | Keeps `adb reverse tcp:18773 tcp:18773` alive |
| `oaos-kakao mcp` | started by Hermes | MCP server `kakaotalk` with 9 tools |

Specs: `docs/spec/kakao-relay.md`, `docs/spec/kakao-bridge.md`, `docs/spec/kakao-mcp.md`.

## Setup

1. Store the relay key (never paste it into chat): `bash bootstrap/bin/oaos-secret-set KAKAO_RELAY_KEY`.
2. Write the policy `~/.hermes/state/kakaotalk-policy.json` (mode 600). Start closed:

   ```json
   {"version": 1, "reply_enabled": false, "auto_allow_new_rooms": true, "owner_names": ["<owner's KakaoTalk name>"], "chats": []}
   ```

   - `auto_allow_new_rooms`: rooms the agent is invited to are registered on their first message and recorded.
   - `owner_names`: the agent joins a conversation only in rooms where one of these people has spoken; other rooms are record-only.
   - `reply_enabled`: the single switch for automatic replies and MCP replies.
   - Per room: `reply` = `all` | `mention` | `none`, `minutes_post`, `senders` or `allow_all_senders`. Wildcards are refused.
3. Start the services (systemd user units; `ExecStart=%h/.local/bin/oaos-kakao relay`, `… bridge`, `… tunnel`). With more than one adb device set `Environment=KAKAO_DEVICE_SERIAL=<serial>`.
4. Register the MCP server: `hermes mcp add kakaotalk --command ~/.local/bin/oaos-kakao --args mcp`, then `hermes mcp test kakaotalk` (9 tools). To share files as links, add `--env KAKAO_SHARE_URL=<public URL of ~/deliver/k>` before `--args` (`--args` must be the last option).
5. On the phone: install the helper app, grant notification access, enter the host address and the key. In KakaoTalk keep notifications and message previews on for the rooms to record, and do not leave a room open on that phone.

## Tools

| Tool | Use |
|---|---|
| `status`, `list_rooms` | Health, and which rooms are recorded with which reply mode |
| `list_messages`, `get_transcript`, `search_messages` | Read: new messages, a room's transcript for a period (KST), text or speaker search |
| `reply_message`, `post_to_room`, `reply_result` | Write: only text the user approved (`confirmed=true`) with a fresh `operation_id`; `sent` means the phone accepted the reply, not that it was delivered or read |
| `share_file` | Publish a file from the shareable folders as an expiring link (files are never sent directly) |

## Rules

- Reply only with text the user approved for that exact room. Never resend with a new `operation_id` after an uncertain outcome — retry with the same one.
- In group rooms answer only what is addressed to the agent; do not use the owner's private form of address there (`KAKAO_OWNER_TITLE`).
- Never automate the phone screen: while KakaoTalk is in the foreground no notifications arrive and recording stops.
- Message and reply text must not be written to logs.

## Troubleshooting

1. `systemctl --user is-active` for the three services; `oaos-kakao help` lists every command and the files it touches.
2. Relay: `curl -H "Authorization: Bearer …" http://127.0.0.1:18773/api/kakao/status` (`message_count`, `pending_commands`).
3. Latest arrival: `sqlite3 ~/.hermes/state/kakao-relay.db "select id, datetime(received_at,'unixepoch','localtime') from messages order by id desc limit 5"`.
4. Phone: `adb -s <serial> reverse --list` must show `tcp:18773`; the helper app needs notification access.
5. `cache_unavailable` on a second reply to the same message is normal: KakaoTalk removes the notification once it has been answered.
