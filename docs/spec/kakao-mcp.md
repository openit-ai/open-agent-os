# 명세 — kakaotalk MCP 서버

> ADR 0004(카카오톡 에이전트 계정)의 구성 요소 명세다. 구현은 `crates/oaos-kakao`, 계약 시험은 `crates/oaos-kakao/tests/contract/`다.
> 이 구성 요소는 운영 중이던 Python 구현을 ADR 0003의 순서(명세 → 차이 감사 → 시험 보강 → 구현 → 측정)로 옮긴 것이다. "차이 감사" 절의 "Python"은 그 원래 구현을 뜻하며 이 저장소에는 없다.

## 1. 역할과 경계

- 에이전트(Hermes 등)가 stdio로 띄우는 MCP 서버다. relay(`http://127.0.0.1:PORT`)만 읽고 쓴다. 카카오 API·LOCO·앱 DB에 접근하지 않는다.
- 정책 파일(허용 목록)에 없는 방·화자는 보여 주지 않는다. 정책이 없거나 잘못되면 전부 차단한다(fail-closed).
- 답장은 사용자가 승인한(`confirmed=true`) 글만, 이 세션에서 본 메시지에만 보낸다.

## 2. 설정

| 항목 | 환경변수 | 기본값 |
|:--|:--|:--|
| relay 주소 | `KAKAO_RELAY_URL` | `http://127.0.0.1:18773` (다른 호스트·경로·https는 거부) |
| relay 키 | `KAKAO_RELAY_KEY` | 없으면 `~/.hermes/.env`의 같은 이름 |
| 정책 파일 | `KAKAOTALK_POLICY` | `~/.hermes/state/kakaotalk-policy.json` |
| 답장 기록 폴더 | `KAKAOTALK_STATE` | `~/.hermes/state/kakaotalk-mcp` |
| 공유 폴더(웹 공개) | `KAKAO_SHARE_ROOT` | `~/deliver/k` |
| 공유 폴더의 공개 주소 | `KAKAO_SHARE_URL` | 없음 — 없으면 `share_file`은 `share_url_not_configured` (D-2) |
| 에이전트 이름 | `KAKAO_AGENT_NAME` | `$HERMES_HOME/SOUL.md`의 `이름은 'X'`, 없으면 `AI에이전트` |

## 3. 프로토콜

| # | 동작 |
|:--|:--|
| M-01 | 한 줄에 JSON-RPC 2.0 메시지 하나. `initialize`는 요청한 `protocolVersion`이 아는 값이면 그대로, 아니면 최신 값을 돌려준다. `serverInfo.name`은 `kakaotalk` |
| M-02 | `tools/list`는 도구 9개(이름·설명·입력 형식)를 Python 서버와 같은 내용으로 준다(`crates/oaos-kakao/src/mcp_tools.json`) |
| M-03 | `tools/call` 결과는 `content[0].text`에 들여쓰기 2칸 JSON(한글 그대로), `isError:false` |
| M-04 | 모르는 도구는 `isError:true` + `Unknown tool: <이름>`, 인자 형식 오류는 `isError:true` + `Error executing tool <이름>: 1 validation error …`. 숫자 인자는 숫자 문자열도 받는다 |
| M-05 | `ping`은 `{}`, 모르는 메서드는 `-32601 Method not found`, 알림(id 없음)에는 답하지 않는다 |

## 4. 도구

| # | 도구 | 동작 |
|:--|:--|:--|
| M-10 | `status` | relay 상태의 알려진 항목만(`ok`·`status`·`message_count`·`pending_commands` 등)과 정책 요약. 정책이 없거나 틀리면 `policy.error`에 이유(`policy_file_missing`·`policy_invalid: …`) |
| M-11 | `list_rooms` | 정책의 방 목록: `device`·`room`·`chat_id`·`speakers`(`all` 또는 이름 목록)·`auto_reply`(정책 `reply_enabled`가 꺼져 있으면 `off`) |
| M-12 | `list_messages(since, limit)` | `since` 0 이상, `limit` 1..200. 허용된 메시지만 주고 `next_since`는 걸러진 것까지 포함해 전진한다. 정책에 방이 없으면 `policy_blocked:true`. 준 메시지는 이 세션의 "본 메시지"가 된다(최대 2000건) |
| M-13 | 메시지 형식 | `id`·`device`·`key`·`sender`·`room`·`body`·`time`·`received_at`·`truncated`·`is_self`·`is_group`, 값이 있을 때만 `media_path`·`chat_id`·`sender_key`·`attachments` |
| M-14 | `get_transcript(room, start, end, device, limit)` | 방 이름표나 방 ID로 지정. 기간은 `YYYY-MM-DD[ HH:MM[:SS]]`(KST) 또는 ms, 끝은 미포함, 기본 최근 24시간. 시각·id 순, `limit` 1..5000(넘으면 `truncated`). `speakers`에 에이전트 자신은 에이전트 이름으로. `text`는 날짜 구분선과 `[HH:MM] 화자: 본문`, 사진 설명은 `    └ [사진] …` |
| M-15 | `search_messages(query, room, start, end, limit)` | 방 ID가 있는 허용 방에서만 찾는다. 검색어는 앞뒤 공백을 뺀 1..100자, `limit` 1..200, 최신순. 행마다 `room`(이름표)·`speaker` |
| M-16 | `reply_message(message_id, room, sender, text, operation_id, confirmed)` | 순서대로 확인: 정책 `reply_enabled` → `confirmed` → `message_id` → 글(비어 있지 않고 UTF-8 8000바이트 이하) → `operation_id`(`[A-Za-z0-9_-]{1,100}`) → 본 메시지인지 → 방·화자·정책 일치 |
| M-17 | 답장 기록 | 네트워크 호출 **전에** `<state>/<operation_id>.json`에 의도를 쓴다(0600, fsync). 같은 `operation_id`: 내용이 다르면 `operation_id_conflict`, 명령 id가 있으면 다시 보내지 않고 `duplicate_suppressed`, 없으면(결과 미상) 같은 id로 다시 보낸다 — relay가 `request_id`로 중복을 막는다 |
| M-18 | `reply_result(operation_id)` | relay의 명령 상태를 `delivery_status`로. `sent`는 폰이 답장 인텐트를 접수했다는 뜻이며 카카오 전달·상대 읽음이 아니다 |
| M-19 | `post_to_room(room, text, operation_id, confirmed)` | 방 ID가 있는 허용 방의 가장 최근 상대 알림에 답장으로 올린다. 정책 `owner_names`가 있으면 그중 한 사람이 그 방에서 말한 적이 있어야 한다(`owner_absent`). 최근 알림이 없으면 `no_recent_notification` |
| M-20 | `share_file(path, days)` | 공유 가능 폴더(`kakao-minutes`·`kakao-outbox`·`kakao-media`·`kakao-archive/media`) 안의 파일만, 1..90일 기한 링크로. 링크·심볼릭 링크로 폴더 밖을 가리키면 거부, 숨김 경로 거부, 100MB 이하 |
| M-21 | 정책 형식 | `version:1`, `reply_enabled`, `chats[]`(`device`·`room` 필수, `chat_id`·`senders`·`allow_all_senders`·`reply`·`mention`·`auto_named`·`registered_at`·`minutes_post`), `auto_allow_new_rooms`, `owner_names`. 모르는 항목·와일드카드(`*`·`?`)는 거부 |

CLI(스크립트용): `oaos-kakao share <path> [days]`, `oaos-kakao shares-purge`, `oaos-kakao agent-name`.

## 5. 차이 감사 (2026-11-30)

| # | 내용 | 조치 |
|:--|:--|:--|
| D-1 | **방 ID로 등록된 방에서 `reply_result`와 같은 `operation_id` 재시도가 `target_not_allowlisted`로 실패한다.** 답장 기록에 방 ID를 남기지 않아 정책 확인(방 ID 기준)을 통과하지 못한다. 운영 정책의 방은 모두 방 ID 방이다(2026-11-30 격리 환경에서 재현) | Rust: 기록에 `chat_id`를 남기고, 옛 기록은 알림 키에서 방 ID를 되찾는다. 시험 추가 |
| D-2 | 공유 링크 주소의 기본값이 특정 서버 주소로 코드에 들어 있다 | Rust: 기본값 없음, `KAKAO_SHARE_URL` 필수. Hermes MCP 설정의 `env`에 넣는다 |
| D-3 | 쓰지 않는 `prompts`·`resources` 기능을 지원한다고 알린다 | Rust: `tools`만 알린다(목록 요청에는 빈 목록으로 답함) |
| D-4 | 시험이 가짜 relay 객체를 쓰는 단위 시험뿐이라 실제 stdio 프로토콜·실제 relay와의 왕복이 시험에 없다 | 계약 시험(stdio + 실제 relay)으로 보강 |
| D-5 | `serverInfo.version`이 빈 문자열이다 | Rust: 패키지 버전 |
| D-6 | 정책 오류 문구가 Python 예외 문구에 묶여 있다 | 접두어(`policy_file_missing`·`policy_invalid: `)만 계약으로 삼는다 |
