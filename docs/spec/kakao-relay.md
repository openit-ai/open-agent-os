# 명세 — kakao relay (폰 ↔ 서버 중계)

> ADR 0004(카카오톡 에이전트 계정)의 구성 요소 명세다. 구현은 `crates/oaos-kakao`, 계약 시험은 `crates/oaos-kakao/tests/contract/`다.
> 이 구성 요소는 운영 중이던 Python 구현을 ADR 0003의 순서(명세 → 차이 감사 → 시험 보강 → 구현 → 측정)로 옮긴 것이다. "차이 감사" 절의 "Python"은 그 원래 구현을 뜻하며 이 저장소에는 없다.

## 1. 역할과 경계

- 폰 헬퍼 앱(`cloud.oaos.kakaorelay`)이 보낸 카톡 알림을 SQLite에 기록하고, 답장 명령을 폰에 전달한다.
- `127.0.0.1`에만 바인딩한다. 모든 요청에 `Authorization: Bearer <KAKAO_RELAY_KEY>`가 필요하다.
- 자동 답장을 만들지 않는다. 답장은 `/reply`로 명시적으로 넣은 것만 나간다.
- 알림 본문·답장 본문·키는 로그에 남기지 않는다.

## 2. 설정

| 항목 | 환경변수 | 기본값 |
|:--|:--|:--|
| 인증 키(필수) | `KAKAO_RELAY_KEY` | 없으면 시작하지 않는다(종료 코드 78) |
| DB 경로 | `KAKAO_RELAY_DB` | `~/.hermes/state/kakao-relay.db` |
| 알림 이미지 폴더 | `KAKAO_RELAY_MEDIA_DIR` | `~/.hermes/state/kakao-media` |
| 포트 | `KAKAO_RELAY_PORT` | `18773` |

Python 구현은 환경변수 설정이 키뿐이었다(경로·포트 고정). Rust 구현에서 나머지를 추가했다(시험·제품화용).

## 3. 공통 규칙

| # | 동작 |
|:--|:--|
| R-01 | 경로는 `/api/kakao/<이름>`이 정본이고, 접두 없는 `/<이름>`도 같은 동작이다 |
| R-02 | 키가 없거나 다르면 모든 경로에서 `401 {"error":"unauthorized"}`. 비교는 상수 시간 |
| R-03 | 응답은 항상 JSON(`application/json; charset=utf-8`, `Cache-Control: no-store`), 한글은 이스케이프하지 않는다 |
| R-04 | POST 본문은 1바이트 이상 2,000,000바이트 이하의 JSON 객체여야 한다. 아니면 `400 {"error":"invalid request"}` |
| R-05 | 입력 검증 실패는 `400 {"error":"invalid request"}`, 저장소 오류는 `503 {"error":"storage unavailable"}`, 모르는 경로는 `404 {"error":"not found"}` |
| R-06 | 문자열 길이 제한은 글자 수(유니코드 코드포인트) 기준이다 |

## 4. 경로별 동작

### POST /notify — 알림 기록

| # | 동작 |
|:--|:--|
| R-10 | 필수: `device`(≤256), `package`(≤256), `key`(≤4096) — 공백만 있으면 거부. `time`은 0..2^53 숫자(불리언 거부, 소수는 버림) |
| R-11 | 옛 이름도 받는다: `pkg`→`package`, `notif_key`→`key`, `text`→`body`, `posted_at`→`time` |
| R-12 | `body`가 문자열이 아니면 빈 문자열. 본문이 비었고 `image_b64`도 없으면 `400 {"error":"body or image required"}`. 본문은 65,536자 이하 |
| R-13 | `sender`·`room`이 문자열이 아니면 빈 문자열. `sender_key`는 문자열일 때만 저장(≤512) |
| R-14 | `event_id`가 없으면 `[device,package,key,time,body,sender,room]` JSON의 SHA-256(hex). 256자 이하 |
| R-15 | 방 ID `chat_id` = 알림 키 `0|com.kakao.talk|<id>|<tag>|<uid>`의 tag에서 마지막 `_` 뒤 숫자. 형식이 다르면 null |
| R-16 | `(device, event_id)`가 같으면 새로 넣지 않고 기존 id와 `duplicate:true`를 돌려준다 |
| R-17 | `self`가 아니고 방 ID가 있으면, 같은 `device·chat_id·sender·time·body`의 기존 상대 메시지를 같은 것으로 본다(`duplicate:true`) — 단톡 알림은 방 이름이 바뀌어 다시 들어온다 |
| R-18 | `self:true`이면, 같은 `device`·본문의 자기 발화가 같은 방(방 ID, 없으면 방 이름)에 ±180초 안에 있으면 같은 것으로 본다 |
| R-19 | 새 메시지이고 `image_b64`가 있으면 풀어서 `<media>/<sha256(event_id) 앞 32자>.jpg`(0600, 폴더 0700)로 저장하고 `media_path`에 적는다. 풀리지 않거나 900,000바이트 초과면 저장하지 않는다(메시지는 저장). 새 메시지는 `media_path`까지 적은 뒤에 조회·대기 응답에 나온다 |
| R-20 | 응답 `200 {"id","event_id","duplicate","media"}` |

### GET /messages — 기록 읽기

| # | 동작 |
|:--|:--|
| R-30 | `since`(기본 0)보다 큰 id를 id 오름차순으로 `limit`개(기본 50, 1..200으로 맞춤) |
| R-31 | 선택 조건: `room`·`device`·`chat_id`(정확히 일치), `from`(시각 ≥)·`to`(시각 <), 단위 ms |
| R-32 | 각 행은 테이블의 모든 열에 `package`·`key`·`body`·`time` 별칭과 `annotations` 배열을 더한다 |
| R-33 | 숫자가 아닌 `since`·`limit`·`from`·`to`는 400 |
| R-34 | (확장, Rust) `wait`(초, 0..20)를 주면 조건에 맞는 메시지가 생길 때까지 응답을 미룬다. Python 구현은 이 값을 무시하고 바로 답하므로, 호출자는 바로 온 빈 응답도 처리해야 한다 |

### POST /reply — 답장 명령 넣기

| # | 동작 |
|:--|:--|
| R-40 | `approved:true`가 아니면 `403 {"error":"explicit target/content approval required"}` |
| R-41 | 필수: `device`(≤256), `key`(또는 `notif_key`, ≤4096), `text`(≤16384), `request_id`(≤256). `ttl` 기본 120초, 1..300 |
| R-42 | 같은 `(device, request_id)`가 있으면: 내용이 같으면 기존 명령을 `duplicate:true`로, 다르면 `409 {"error":"request_id conflicts with previous content"}` |
| R-43 | 응답 `200 {"id","expires_at","duplicate":false}`. 대기 중인 `/commands` long-poll을 깨운다 |

### GET /commands — 폰이 명령을 가져감 (long-poll)

| # | 동작 |
|:--|:--|
| R-50 | `device` 필수. `wait`(초, 기본 20, 0..20으로 맞춤) 동안 명령이 생기기를 기다린다 |
| R-51 | 가져갈 때마다 그 기기의 만료된 미완료 명령을 `expired`로 종결한다 |
| R-52 | 미완료·미만료·임대 만료(`lease_until ≤ now`) 명령을 id 순으로 최대 20개 주고, 임대를 15초 걸고 `attempts`를 1 올린다 |
| R-53 | 응답 `200 {"commands":[{"id","device","key","text","expires_at","attempt"}],"server_time"}` |
| R-54 | `command_id`가 없는 옛 명령은 절대 주지 않는다 |

### POST /ack — 폰이 결과를 알림

| # | 동작 |
|:--|:--|
| R-60 | `device`·`command_id`·`result` 필수. `result`는 `intent_sent`·`intent_unknown`·`failed`·`expired`·`canceled`·`unsupported`(종결)·`cache_unavailable`(비종결) 중 하나 |
| R-61 | 그 기기의 명령이 아니면 `404 {"error":"command not found for device"}` |
| R-62 | 이미 종결된 명령이면 바꾸지 않고 `200 {"ok":true,"terminal":true,"result":<기존>}` |
| R-63 | 종결 결과면 `acked=1`. 비종결이면 15초 뒤 다시 전달되게 한다 |
| R-64 | `intent_sent`이면 그 답장을 대화 기록에 자기 발화(`sender="나"`, `is_self=1`, `event_id="cmd:<id>"`)로 한 번만 남긴다. 방은 같은 알림 키의 가장 최근 상대 메시지에서 정한다(없으면 남기지 않는다) |
| R-65 | 응답 `200 {"ok":true,"terminal","result"}`, long-poll을 깨운다 |

### GET /command — 명령 상태

| # | 동작 |
|:--|:--|
| R-70 | `id`로 찾아 `{"command":{"id","device","key","text","status","result","acked","attempts"}}`. 없으면 404 |
| R-71 | `status`: `intent_sent`→`sent`, `failed`·`canceled`·`unsupported`·`expired`→`failed`, 그 밖의 종결(`intent_unknown`)→`unknown`, 미종결→`pending` |
| R-72 | (확장, Rust) `wait`(초, 0..20)를 주면 명령에 결과(`result`)가 생기거나 만료될 때까지 응답을 미룬다 |

### GET /chat — 방 하나의 화자와 최근 알림

| # | 동작 |
|:--|:--|
| R-80 | `chat_id` 필수(≤64), `device` 선택. `speakers`는 상대 화자를 처음 말한 순서로, `latest`는 가장 최근 상대 메시지 행(없으면 null) |

### GET /search — 대화 검색

| # | 동작 |
|:--|:--|
| R-90 | `q`는 앞뒤 공백을 뺀 1..100자. `limit` 기본 50(1..200). 조건 `chat_id`·`device`·`from`·`to` |
| R-91 | 3자 이상은 FTS5 trigram 구문 일치(본문·화자), 그보다 짧으면 본문·화자 단순 포함. 검색어의 FTS 문법·`%`·`_`는 글자 그대로 본다 |
| R-92 | 부가 정보(`annotations.text`)에 포함된 메시지도 찾는다. 결과는 시각 내림차순, 행마다 `annotations` 포함 |

### POST /annotate — 부가 정보(사진 경로·설명)

| # | 동작 |
|:--|:--|
| R-100 | `message_id`(정수), `kind`(`image`·`image_text`·`voice`·`voice_text`), `path`(기본 빈 문자열, ≤4096), `text`(선택, ≤20000) |
| R-101 | 메시지가 없으면 `404 {"error":"message not found"}`. 같은 `(message_id, kind, path)`는 `text`만 갱신 |

### POST /cache-status, GET /status

| # | 동작 |
|:--|:--|
| R-110 | `/cache-status`: `device`, `restored`(0 이상 정수)를 `meta`의 `cache_status:<device>`에 기록 |
| R-111 | `/status`: `{"ok":true,"status":"up","message_count","pending_commands"}` |

## 5. 저장소

| # | 동작 |
|:--|:--|
| R-120 | SQLite WAL, `busy_timeout` 10초. 테이블 `messages`·`commands`·`meta`·`annotations`, 검색 테이블 `messages_fts`(trigram)와 트리거 3개 |
| R-121 | 스키마는 시작할 때 없는 것만 만든다(열 추가 포함). Python이 만든 DB를 Rust가, Rust가 만든 DB를 Python이 그대로 읽고 쓴다 |
| R-122 | 1회 보정: `chat_id` 채우기, 과거 `intent_sent` 답장을 기록에 채우기(`meta.backfill_replies_v1`), 검색 색인 재구성(`meta.fts_v1`) |

## 6. 차이 감사 (2026-11-30)

기준 구현을 읽고 확인한 결함·공백이다. "Rust"는 새 구현에서 고친 것, "유지"는 지금 동작을 그대로 둔 것이다.

| # | 내용 | 조치 |
|:--|:--|:--|
| D-1 | 만료됐지만 폰이 아직 가져가지 않은 명령의 `/command` 상태가 `pending`으로 남는다(만료 처리는 `/commands` 때만). 폰 연결이 끊기면 호출자가 끝없이 대기로 본다 | Rust: `/command` 조회 때도 만료를 종결 처리해 `failed`(result `expired`)로 답한다. 시험 추가 |
| D-2 | `image_b64`가 이미지인지 확인하지 않고 `.jpg`로 저장한다 | Rust: JPEG·PNG 머리 바이트가 아니면 저장하지 않는다. 시험 추가 |
| D-3 | 요청마다 스레드를 무제한으로 만든다. 붙잡고 있는 연결 수 상한이 없다 | Rust: 동시 처리 64건 상한, 넘으면 `503` |
| D-4 | 키가 없을 때 종료 코드가 1이다(래퍼 스크립트는 78) | Rust: 78로 통일 |
| D-5 | 시험 공백: `/ack` 비종결 재전달, 임대(15초) 중복 전달 방지, `/reply` 409·403, TTL 만료, long-poll 깨우기, 인증 401, 본문 한도, 옛 필드 이름, `/cache-status`, 두 구현의 DB 호환이 시험에 없다 | 계약 시험에 추가 |
| D-6 | DB·포트·미디어 경로가 코드에 고정이라 시험이 모듈 변수를 바꿔 쓴다 | Rust: 환경변수(§2) |
| D-7 | 메시지 보존 기간·삭제가 없다(DB가 계속 커진다) | 유지. 제품화(OAOS) 단계의 보존 정책에서 다룬다 |

## 7. 측정 항목

기동 시간, 대기 중 메모리(RSS), `/messages` 응답 시간, `/reply`→`/commands` 깨우기 지연, 배포물 크기를 두 구현에서 같은 방법으로 잰다. 결과는 ADR 0004 §6에 실측값만 적는다.
