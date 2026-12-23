# 기능 명세 — Project 포털 서비스 (`oaos-portal`)

- 근거: [ADR 0002](../adr/0002-project-portal-onboarding.md)(포털 결정), [ADR 0003](../adr/0003-rust-language-transition.md) R1(완성도 우선 전환)
- 대상: `editions/project/portal/server.py`(현재 구현, Python)와 그 Rust 구현(`crates/oaos-portal`). 두 구현은 이 명세와 같은 시험(`bootstrap/tests/project-portal-smoke.sh`)을 통과해야 한다
- 제외: 정적 소개 페이지 생성(`render-site.py`), 후보 내보내기(`export-candidates.py`), 설치 단계(`install.sh --stage portal`), 백업·복원. 이 항목들은 Python·Shell로 남는다(ADR 0003 §2). 설치 단계가 어느 구현을 설치하는지는 §8
- 상태 표기: **구현** = 동작함 · **수정** = 감사에서 결함으로 찾아 고침 · **시험** = 스모크가 검사함. 감사 당시의 결함·공백 목록은 §6

## 1. 실행과 저장

| ID | 동작 | 근거 | 구현 | 시험 |
|---|---|---|---|---|
| P-01 | `127.0.0.1:$OAOS_PORTAL_PORT`(기본 8790)에만 바인딩한다 | §2.5 | 구현 | 시험 |
| P-02 | 데이터 디렉터리 `$OAOS_PORTAL_HOME`(기본 `~/oaos/portal`) 700, `portal.db` 600. 없으면 만든다 | §2.4 | 구현 | 시험 |
| P-03 | SQLite 스키마(`meta`·`requests`·`decisions`·`audit`·`rate`)는 두 구현이 같다. 같은 `portal.db`를 이어 쓸 수 있어야 한다 | 전환 조건 | 구현 | 시험(두 구현이 서로의 DB를 읽음) |
| P-04 | `audit`는 추가 전용이다(UPDATE·DELETE 거부 트리거). 감사 상세에 메일 주소를 넣지 않는다 | §2.4 | 구현 | 시험 |
| P-05 | 비밀값(`MATTERMOST_TOKEN`·`OUTLINE_API_TOKEN`·`OAOS_MAIL_PASSWORD`·`OAOS_PORTAL_CALLBACK_SECRET`)은 쓸 때마다 Hermes `.env`에서 읽는다. 로그·응답에 내보내지 않는다 | §2.5 | 구현 | 시험 |
| P-09 | Outline API 호출에 `X-Forwarded-Proto: https`를 붙인다. `FORCE_HTTPS=true`인 Outline은 루프백 평문 요청을 405로 거부한다(nginx 뒤라면 프록시가 붙이는 헤더) | 운영(KVM4 실측 2026-11-30) | 수정 | 시험(mock `outline-force-https`) |
| P-08 | Hermes `.env`는 Hermes와 같은 규칙(python-dotenv 1.2, 같은 키는 마지막 줄, 공백·주석·`${VAR}` 확장)으로 읽는다. 쓸 때는 대상 키 한 줄만 바꾸고 나머지 문장은 그대로 둔다 | C-26·C-27(`docs/spec/oaos-cli.md`) | 수정(2026-11-29, 첫 줄을 읽던 결함) | 시험(`env-parser-diff.sh`) |
| P-06 | `OAOS_PORTAL_CALLBACK_SECRET`이 없거나 32자 미만이면 신청·결정을 처리하지 않는다(503) | §2.5 | 구현 | 시험 |
| P-07 | `--init`: DB만 만들고 끝낸다. `--sync-once`: 동기화 1회 후 처리 건수를 출력한다 | 운영 | 구현 | 시험(`--sync-once`) |

## 2. HTTP 표면

| ID | 동작 | 근거 | 구현 | 시험 |
|---|---|---|---|---|
| P-10 | `GET /api/portal/health` → 200 JSON `{"status":"ok","schema":1,"apply":"on"|"off"}` | 운영 | 구현 | 시험(JSON 파싱) |
| P-11 | `GET /apply` → 신청서 + CSRF 쿠키(`Secure; HttpOnly; SameSite=Strict`, 1시간). 신청을 껐으면 안내 페이지 | §2.5 | 구현 | 시험 |
| P-12 | 모든 응답에 `Cache-Control: no-store`, `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, CSP(`default-src 'none'`) | §2.5 | 구현 | 시험 |
| P-13 | 폼 POST는 쿠키와 폼의 CSRF 값이 같아야 한다(20자 이상). 아니면 403 | §2.5 | 구현 | 시험(쿠키 없음만) |
| P-14 | 본문이 16 KiB를 넘으면 처리하지 않는다 | §2.5 | 수정(413) | 시험 |
| P-15 | 알 수 없는 경로 → 404 | — | 구현 | 시험 |
| P-16 | 요청 로그는 메서드와 경로만 남긴다(쿼리·본문·헤더 제외) | §2.5 | 구현 | 시험(비밀값 미노출) |

## 3. 신청과 메일 확인

| ID | 동작 | 근거 | 구현 | 시험 |
|---|---|---|---|---|
| P-20 | `OAOS_PORTAL_APPLY=off`(Hermes `.env`)이면 신청을 받지 않는다 | §4 | 구현 | 시험 |
| P-21 | 숨김 필드(`website`)가 채워지면 접수한 척하고 아무것도 만들지 않는다 | §2.5 | 구현 | 시험 |
| P-22 | 개인정보 동의가 없으면 400 | §2.2 | 구현 | 시험 |
| P-23 | 입력 검증: 이름 1~80자, 소속 0~120자, 목적 1~1000자, 메일 형식 | §2.2 | 구현 | 시험(동의·메일 형식·이름 길이) |
| P-24 | 같은 IP 시간당 `OAOS_PORTAL_IP_LIMIT`(기본 5)회, 같은 메일 시간당 `OAOS_PORTAL_EMAIL_LIMIT`(기본 3)회를 넘으면 429 | §2.5 | 구현 | 시험(IP·메일) |
| P-25 | 같은 메일로 `pending`·`approved` 신청이 있으면 새 신청을 받지 않는다 | §2.2 | 구현 | 시험 |
| P-26 | 6자리 코드를 G9 봇 메일로 보낸다. DB에는 HMAC만 저장한다 | §2.2 | 구현 | 시험 |
| P-27 | 메일 발송이 실패하면 신청 행을 지우고 "메일 실패" 안내를 보인다(감사 `mail-failed`) | §2.2 | 구현 | 시험 |
| P-28 | 코드가 맞으면 `pending`, 코드 해시를 지운다 | §2.2 | 구현 | 시험 |
| P-29 | 틀린 코드는 시도 횟수를 늘린다. 10분이 지났거나 5회를 넘기면 `expired` | §2.2 | 구현 | 시험(틀린 코드·만료·횟수 초과) |

## 4. 관리자 승인

| ID | 동작 | 근거 | 구현 | 시험 |
|---|---|---|---|---|
| P-30 | `pending`이 되면 `OAOS_PORTAL_ADMINS` 각자에게 봇 DM으로 서명된 [승인]/[거절] 버튼을 보낸다 | §2.2 | 구현 | 시험 |
| P-31 | DM을 한 건도 보내지 못하면 다음 동기화에서 다시 보낸다(최소 10분 간격). 보낼 때까지 신청이 묻히지 않는다 | §2.2 | 수정(`OAOS_PORTAL_NOTIFY_RETRY_SECONDS`, 기본 600) | 시험 |
| P-32 | 콜백 서명은 `HMAC(secret, "decide:<id>:<action>")`. 다른 동작의 서명이나 위조 서명은 403 | §2.5 | 구현 | 시험 |
| P-33 | 결정자 역할을 콜백 시점에 다시 조회한다: `system_admin`이거나 포털 팀의 팀 관리자 | §2.2 | 구현 | 시험 |
| P-34 | 신청자 본인(같은 메일 또는 같은 Mattermost ID)은 결정할 수 없다 | §2.2 | 구현 | 시험 |
| P-35 | `pending`이 아닌 신청의 두 번째 결정은 거부한다 | §2.2 | 구현 | 시험 |
| P-36 | 승인 시 팀 초대 메일 → 실패하면 팀 초대 링크 → 그것도 없으면 관리자 할 일. Outline은 `users.invite`(member), 실패하면 관리자 할 일 | §2.3 | 구현 | 시험 |
| P-37 | 결과 메일(승인·거절)을 보낸다. 실패해도 결정은 유지하고 감사에 남긴다 | §2.2 | 구현 | 시험(실패 경로 포함) |

## 5. 동기화(백그라운드, `OAOS_PORTAL_SYNC_SECONDS` 기본 60초)

| ID | 동작 | 근거 | 구현 | 시험 |
|---|---|---|---|---|
| P-40 | 만료된 `unverified`를 `expired`로 바꾼다 | §2.2 | 구현 | 시험 |
| P-41 | 거절·만료 건은 보존 기간(`OAOS_PORTAL_RETENTION_DAYS`, 기본 30일) 뒤 개인정보 열을 지운다. 확인 전 만료 건은 1일 뒤 지운다. 승인 건은 지우지 않는다 | §2.4 | 구현 | 시험(거절·확인 전 만료) |
| P-42 | 승인된 신청자가 Mattermost에 가입하면(메일 일치·봇 아님·삭제 안 됨) `MATTERMOST_ALLOWED_USERS`에 추가하고 게이트웨이를 1회 재시작한다. `.env`는 원자적으로 쓰고 600을 유지하며 다른 줄은 건드리지 않는다 | §2.3 | 구현 | 시험 |
| P-43 | `MATTERMOST_ALLOW_ALL_USERS`가 참이면 허용 목록을 고치지 않고 재시작하지 않는다. 일치한 ID는 기록한다 | §2.3 | 구현(PR #45) | 시험 |
| P-44 | 재시작이 실패하면 관리자에게 DM으로 알린다 | §2.3 | 구현 | 시험 |
| P-45 | 이미 처리한 건은 다시 처리하지 않는다 | — | 구현 | 시험 |

## 5.1 준비 상태 점검 (`--check`, 2026-11-30 추가)

`oaos-portal --check [--json] [--smtp]`(Python `server.py --check`도 같다)은 신청 흐름에 필요한 것을 읽기만 해서 점검한다. 비밀값은 출력하지 않는다. 종료 코드: 0 PASS(WARN 포함) · 1 FAIL · 2 MANUAL · 3 BLOCKED(가장 나쁜 항목 기준).

| ID | 점검 | FAIL·BLOCKED 조건 |
|---|---|---|
| P-50 `callback-secret` | 콜백 비밀값 32자 이상 | 없거나 짧음 → FAIL |
| P-51 `apply` | 신청 켜짐 | `OAOS_PORTAL_APPLY=off` → MANUAL |
| P-52 `mattermost-bot` | G7: 토큰이 **봇**이고 `system_admin`이 아님 | 사람 계정·관리자 봇 → FAIL, 토큰 없음 → BLOCKED |
| P-53 `team` | `OAOS_PORTAL_TEAM_ID`가 봇이 속한 팀 | 없음 → BLOCKED(봇의 팀 목록 표시), 엉뚱한 팀 → FAIL |
| P-54 `admins` | `OAOS_PORTAL_ADMINS` 각각이 지금 시스템·팀 관리자 | 없음 → BLOCKED, 관리자 아님·봇 → FAIL |
| P-55 `mattermost-email` | 봇이 사용자 메일을 읽을 수 있음(가입 확인) | 못 읽음 → WARN |
| P-56 `mail` | G9 설정 3개(`--smtp`면 실제 로그인, 메일은 안 보냄) | 없음 → BLOCKED, 로그인 실패 → FAIL |
| P-57 `outline` | G8: `OUTLINE_API_TOKEN`이 Outline **비관리자** 에이전트 계정. 메일이 G9 주소와 같음 | 없음 → BLOCKED(`OUTLINE_API_KEY`만 있으면 안내), 관리자 토큰 → FAIL, 메일 다름 → WARN |
| P-58 `outline-invite` | 구성원 초대 허용 | 꺼짐 → WARN |
| P-59 `callback-url` | 이 호스트에서 공개 콜백 주소가 응답(Mattermost 버튼이 부름) | 응답 없음 → FAIL |

## 6. 차이 감사 요약 (2026-11-29, main `32afd38` + PR #44·#45)

- 결함 2건: P-14(본문 초과가 입력 오류와 같은 400), P-31(관리자 알림 실패 시 신청이 묻힘). 두 구현 모두 고친다.
- 시험 공백 11건: P-03·P-06·P-12·P-15·P-23(형식)·P-24(메일 한도)·P-27·P-29(만료·횟수)·P-37(실패)·P-40·P-41(확인 전 만료)·P-44.
- 시험이 구현에 묶인 곳 2건: health JSON 공백 형식, 서버 실행 명령(`python3 server.py`). 스모크는 `OAOS_PORTAL_IMPL=python|rust`로 구현을 고르고, JSON은 파싱해서 검사한다.
- Rust 구현은 R1에서 CI로만 검증한다. 설치기는 R2(릴리스 바이너리 배포)까지 Python 구현을 설치한다. → 2026-12-03 설치기가 검증된 Rust 바이너리를 설치하도록 바꿨다(§8).

## 7. 결과 (2026-11-29)

- 결함 2건은 두 구현 모두 고쳤다. 보강한 스모크는 고치기 전 Python 구현에서 실패하는 것을 확인했다(`oversized body is not 413`).
- Python 구현과 Rust 구현(`crates/oaos-portal`)이 같은 스모크 9묶음을 통과하고, 서로의 `portal.db`를 읽는다. CI `rust.yml`의 `portal-smoke`가 두 구현을 모두 돌린다.
- 측정(같은 호스트, 3회): 기동부터 health 응답까지 Python 48~52ms / Rust 8~21ms. 요청 200건 뒤 RSS는 Python 약 28.2MB / Rust 약 7.2MB. 배포물은 Python 스크립트 43KB(별도 Python 런타임 필요) / Rust 단일 바이너리 5.4MB(SQLite·TLS 포함).
- 설치 전환(설치기가 Rust 바이너리를 내려받아 쓰는 것)은 R2에서 릴리스 배포와 함께 한다. → 2026-12-03 반영(§8).

## 8. 설치 전환 — 검증된 Rust 바이너리 설치 (2026-12-03)

Project 설치기의 portal 단계(Shell `editions/project/install.sh --stage portal`과 Rust `oaos install project`, `docs/spec/oaos-cli.md` §19)는 이제 Python `server.py` 대신 Rust `oaos-portal` 바이너리를 설치한다. 두 설치기의 동작은 같다(`bootstrap/tests/project-install-diff.sh`가 비교).

| ID | 동작 | 시험 |
|---|---|---|
| P-60 | 바이너리는 다른 릴리스 바이너리와 같은 방법으로만 얻는다(`bootstrap/lib/oaos-bin.sh` `oaos_bin_path oaos-portal`, Rust `install/release_bin.rs`): `bootstrap/oaos-bin.lock`에 고정된 SHA-256과 맞는 캐시(`~/.oaos/cache/bin/<버전>/`) 또는 https 다운로드. 맞지 않는 캐시·다운로드는 지우고 쓰지 않는다. `OAOS_PORTAL_BIN`은 운영자가 지정한 바이너리를 그대로 쓴다(`OAOS_BIN`·`OAOS_COMPANY_BIN`과 같은 규칙). 검증하지 않은 파일은 설치하지 않는다 | diff(캐시 일치·변조·자산 없음·지정 경로 없음), 단위 시험(lock 해석) |
| P-61 | 설치 위치 `~/oaos/portal/bin/oaos-portal`(0700, 디렉터리 0700), `oaos-portal.service`의 `ExecStart=%h/oaos/portal/bin/oaos-portal`. 바인드 주소(127.0.0.1:8790)·환경(`OAOS_PORTAL_HOME`·`HERMES_HOME`·포트·공개 주소)·`UMask=0077`·`NoNewPrivileges=yes`·`Restart=on-failure`·유닛 0644는 Python 때와 같다. `--init`·`--check`·`--sync-once`도 같은 인자다 | portal 스모크(유닛·모드·호출 기록), diff |
| P-62 | 검증된 바이너리가 없으면(오프라인, 이 플랫폼·릴리스의 자산이 lock에 없음, 검증 실패) 지금까지처럼 Python `server.py`를 `bin/oaos-portal.py`로 복사하고 `ExecStart=/usr/bin/python3 -I %h/oaos/portal/bin/oaos-portal.py`로 둔다. 단계 출력에 `WARN Portal: no verified oaos-portal binary ...; using the Python server.py.`(검증 실패면 `... failed verification ...`)를 남긴다. 바이너리를 쓰면 `INFO Portal program: ...`을 남긴다 | portal 스모크(대체 경로), diff |
| P-63 | 유닛이 가리키지 않는 쪽 관리 사본(`oaos-portal.py` 또는 `oaos-portal`)은 지운다. `portal.db`·`site.md`는 건드리지 않는다. 유닛이 바뀌면 재시작, 같으면 `start`만 한다 | portal 스모크(업그레이드: inode·행·site.md 해시 유지, 재실행 시 재시작 없음) |
| P-64 | `project-verify`(Shell·`oaos verify project`)의 `Portal program` 행: 관리 유닛(첫 줄 표지)이고 `ExecStart`가 위 두 형식 중 하나 하나뿐이며, 관리 설정 줄(데이터 디렉터리·포트·UMask·NoNewPrivileges·Restart)이 있고, 유닛이 0644·본인 소유, `bin/`이 0700·본인 소유, 실행 파일이 심볼릭 링크가 아닌 일반 파일·0700·본인 소유일 때만 PASS | verify-diff(두 형식 PASS, 불량 9종 FAIL), project-smoke |
| P-65 | 백업은 `~/oaos/portal`(바이너리 포함, `portal.db` 제외)과 `portal.db` 온라인 스냅숏을 그대로 담고, 복원은 바뀌지 않았다 | portal 스모크(백업·복원 계획) |

**기존 서버(Python으로 설치된 서버) 전환**: 저장소를 새로 받은 뒤 portal 단계만 다시 실행한다.

```bash
git pull
bash editions/project/install.sh --stage portal --recheck
bash editions/project/install.sh --stage verify   # Portal program 행이 'the oaos-portal binary'로 PASS
```

검증된 바이너리를 받으면 유닛의 `ExecStart`가 바뀌고 서비스가 재시작되며 `bin/oaos-portal.py`는 지워진다. 데이터 이전은 없다: 두 구현은 같은 `portal.db` 스키마를 쓰고(P-03), `site.md`와 Hermes `.env`의 포털 값은 그대로다. 바이너리를 받지 못하면 Python 그대로 남고 단계 출력에 그 이유가 나온다. Python으로 되돌리려면 캐시 `~/.oaos/cache/bin/<버전>/oaos-portal-*`를 지우고 `OAOS_BIN_OFFLINE=1 bash editions/project/install.sh --stage portal --recheck`를 실행한다(대체 경로가 설치되고 바이너리 사본은 지워진다).

**시험**: `project-portal-smoke.sh`는 시험 모드라 내려받지 않으므로 먼저 Python 대체 경로를 설치·기동·확인하고, `SMOKE_OAOS_PORTAL_BIN=<빌드한 oaos-portal>`을 주면 같은 설치를 호출 기록 래퍼(`OAOS_PORTAL_BIN`)로 바이너리에 올린 뒤 유닛 전환·`--init`·서비스 기동(호출 기록)·이전 Python 프로세스 종료·health 응답·`portal.db`(같은 inode, 넣어 둔 행 유지)·`site.md` 유지·재실행 무변경을 검사한다. 이어서 루프백 HTTP 릴리스(`OAOS_BIN_BASE_URL`, 시험 lock)에서 lock과 맞지 않는 파일을 받으면 지우고 설치하지 않은 채 Python 대체 경로로 돌아가는지, 맞는 파일은 캐시(0700)·설치·기동되는지 본다. 공개 릴리스 `v2.4.0`의 `oaos-portal-x86_64-unknown-linux-musl`은 lock의 SHA-256과 맞고(2026-12-03 실측) 이 스모크 전체를 통과한다. `v2.4.0` 이후 `crates/oaos-portal`·`server.py` 변경은 없다. 모의 `systemctl`은 유닛의 `ExecStart`와 `Environment`로 실제 프로세스를 띄운다. CI `rust.yml`은 Shell 설치기·Rust 설치기 각각 두 경로를 모두 돌린다.
