<!-- SPDX-License-Identifier: BUSL-1.1 -->
<!-- Company edition: see LICENSE-COMPANY at the repository root. -->
# Company 콘솔 서비스 `oaos-company serve` 명세 (ADR 0003 R3-b)

- 상태: 구현(R3-b, 2026-12-03). 옛 구현(`editions/company/app/console_app.py`·`console.py`·`project_api.py`)은 대체 경로로 남는다. 제거는 R4.
- 관련: [ADR 0003](../adr/0003-rust-language-transition.md) §2·§2.1·§3 R3·§4, [ADR 0001](../adr/0001-company-runtime-governance.md)(거버넌스 API, R3-c), [Company 설계](../company-design.md) §6·§8·O2·O3·O6·O9, [Company README](../../editions/company/README.md) C09·C10, [Vault·이전 명세](company-vault.md)(R3-a).
- 순서: ADR 0003 §2의 완성도 우선 원칙대로 ① 기능 명세(§2~§6) → ② 옛 구현 감사(§8) → ③ 시험 보강(§7) → ④ 구현 → ⑤ 측정(§9).

## 1. 옮긴 것

| 옛 구현 | Rust (`crates/oaos-company`, BUSL-1.1) | 기동 |
|---|---|---|
| `app/console_app.py` + `app/project_api.py` (C10 이후 상시 서비스) | `src/service/console.rs` · `project_api.rs` | `oaos-company serve` — `127.0.0.1:8765` |
| `app/console.py` (C09 임시 콘솔, C10이 유닛 교체) | `src/service/c09.rs` | `oaos-company serve --stage c09` — `127.0.0.1:$OAOS_COMPANY_CONSOLE_PORT`(기본 8765) |
| `app/llm_router.py` (G13 라우터 라이브러리) | `src/llm_router.rs` | 서비스 경로 없음(§6) |
| `app/integration_adapters.py` (G11/G12 어댑터 라이브러리) | `src/adapters.rs` | 서비스 경로 없음(§6) |

- 공용 부품: `service/db.rs`(libpq 환경·psql 변수 확장·호출 시간 제한), `service/http.rs`(요청 사실·폼·501 응답), `service/pyjson.rs`(Python `json` 순서·구분자·`float.__repr__`), `service/util.rs`(`html.escape`·HMAC·토큰·UUID·`urlsplit`).
- 새 의존성(모두 `deny.toml` 허용, `cargo deny check` 통과): `tiny_http` 0.12(포털과 같음), `postgres` 0.19(+`tokio-postgres`, MIT/Apache — 네이티브 클라이언트, 단순 질의 프로토콜), `ureq` 3(`rustls-no-provider`, 리다이렉트 끔), `rustls` 0.23(`ring`)·`rustls-native-certs` 0.8(시스템 CA, lettre가 이미 쓰는 것), `hmac`·`sha2`·`form_urlencoded`·`percent-encoding`·`serde`. `serde_json`의 `preserve_order`는 쓰지 않았다(워크스페이스 기능 통합으로 포털 JSON 순서가 바뀌므로 `pyjson`이 자체 순서 값을 둔다). `Cargo.lock`의 `pin-project-lite` 0.2.18이 yank되어 0.2.19로 올렸다.
- `vault.rs`의 엄격 base64(`strict_engine`)를 콘솔 비밀 해석에 재사용한다. 콘솔은 Vault 봉투를 열지 않는다(옛 구현도 Vault를 부르지 않음, 직접 확인).

## 2. HTTP 경로

### 2.1 C10 콘솔 (`serve`)

| 메서드·경로 | 동작 | 상태 |
|---|---|---|
| GET `/company/health` | `ok\n`, `text/plain; charset=utf-8` | 200 |
| GET `/company/setup` | G10 상태별 화면: 미시작 → 관리자 ID 폼, `admin_created` → 매핑 폼(관리자 세션이면 CSRF 숨은 칸), 완료 → 로그인 링크 | 200 · DB 실패 503 |
| GET `/company/setup/status` | `{"state", "complete", "next_step", "active_admins", "active_members"}`(Python `json.dumps` 구분자) | 200 · DB 실패 503 `{"state":"unavailable"}` |
| GET `/company/login` | 로그인 시작 폼 | 200 |
| GET `/company/console` | 세션 있으면 구성원·연동·정책·상태·감사 표(관리자 조직 범위, 구성원 본인만)와 로그아웃 폼(CSRF), 없으면 `/company/login` | 200 · 303 · 503 |
| POST `/company/setup/start` | Project 관리자 확인 → 12자 코드 HMAC 저장 → Project DM | 200 · 400 · 409 · 429 · 503 |
| POST `/company/setup/confirm` | 코드 확인 → 초기 관리자 → 세션 쿠키, `/company/setup` | 303 · 400 · 409 · 503 |
| POST `/company/setup/mappings` | 관리자 세션+CSRF, 쉼표·줄바꿈 목록, 항목별 Project 확인·`console_add_member`, 활성 구성원 2명 이상이면 `console_complete_setup` | 200 · 403 · 503 |
| POST `/company/login/start` | 등록 활성 계정만 코드 발급·DM | 200 · 400 · 401 · 429 · 503 |
| POST `/company/login/confirm` | 코드 1회 소비 → 세션 쿠키, `/company/console` | 303 · 400 · 401 · 503 |
| POST `/company/logout` | 세션+CSRF면 폐기·쿠키 삭제, 아니면 쿠키 그대로 `/company/login` | 303 · 503 |
| `/company/api/v1/*` | ADR 0001 거버넌스 API 자리(R3-c). 지금은 다른 미지 경로와 같은 404 | 404 |
| 그 밖의 GET·POST 경로 | `not found\n` | 404 |
| GET·POST 외 메서드(HEAD 포함) | `BaseHTTPRequestHandler.send_error(501)` 모양 | 501 |

POST 공통 순서(옛 구현과 같음): ① `Origin`이 있고 `OAOS_COMPANY_HTTPS_ORIGIN`(끝 `/` 무시)과 다르면 403 → ② 본문: `Content-Length`가 Python `int()` 규칙 정수 1~65536, `Content-Type` 첫 토큰이 정확히 `application/x-www-form-urlencoded`가 아니면 400 → ③ 경로 분기(미지 경로 404). 폼은 `parse_qs(keep_blank_values=True)`의 마지막 값. 처리 중 DB 실패는 503 "요청을 처리할 수 없습니다…", Project API 실패(미설정·연결 실패·HTTP 오류·없는 계정·관리자 아님)는 503 "Project API를 확인할 수 없습니다…".

### 2.2 C09 콘솔 (`serve --stage c09`)

| 메서드·경로 | 동작 | 상태 |
|---|---|---|
| GET `/company/health` | `ok\n` | 200 |
| GET `/company`, `/company/` | → `/company/console` | 303 |
| GET `/company/console` | → `/company/console/members` | 303 |
| GET `/company/console/login` | 안내 화면(로그인은 C10) | 200 |
| GET `/company/console/api/<탭>` | 탭은 경로 마지막 조각(`rsplit('/')`). 미지 탭 404 `{"decision": "invalid"}`, 세션 없음 401, 그 외 `console_snapshot(탭)` JSON(DB 실패도 200 `{"decision": "error", …}` — D-S4) | 200 · 401 · 404 |
| GET `/company/console/<탭>` | 미지 탭 404 페이지, 세션 없음 → 로그인 303, `decision != allow` 403, 그 외 화면(상태 탭은 `systemctl --user is-active oaos-company.service` 결과 추가) | 200 · 303 · 403 · 404 |
| POST `/company/console/logout` | 세션 없음 303, `Content-Length` 0~4096 밖 413, 폼 `csrf`와 쿠키 `oaos_company_csrf`의 SHA-256이 세션 `csrf_hash`와 모두 같아야 폐기·쿠키 삭제(303) 아니면 403 | 303 · 403 · 413 |
| POST `/company/console/login` | C10 안내 | 501 |
| PUT·DELETE·PATCH | `Method not allowed\n` | 405 |
| 그 밖 | 404 페이지 / 501 | 404 · 501 |

### 2.3 공통 응답·쿠키

- 머리글(값까지 같음): C10 페이지 `Content-Type`·`Cache-Control: no-store`·`X-Content-Type-Options: nosniff`·`X-Frame-Options: DENY`·`Referrer-Policy: no-referrer`·`Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'`. C10 303은 `Location`·`Cache-Control`(+`Set-Cookie`)만. C09는 `X-Frame-Options`·`frame-ancestors`가 없는 옛 CSP 그대로이며 303에도 보안 머리글을 붙인다. `Server`는 `OAOSCompany/1.0`·`OAOSCompanyConsole/1.0`(Python 버전 꼬리표 없음), `Date`는 tiny_http가 붙인다 — 차분 시험 비교 대상 아님.
- 세션 쿠키: `oaos_company_session=<token_urlsafe(32)>; Path=/company; HttpOnly; SameSite=Strict; Max-Age=28800; Secure`. `Secure`는 `OAOS_COMPANY_CONSOLE_TEST=1` + `OAOS_COMPANY_COOKIE_SECURE=0` + origin 호스트가 `localhost`·`127.0.0.1`·`*.test`일 때만 빠진다. 삭제는 `oaos_company_session=; …; Max-Age=0`.
- CSRF: `HMAC-SHA256(콘솔 비밀, "csrf:" + 쿠키)` 16진. DB에는 토큰·CSRF의 SHA-256만, 코드는 `HMAC(비밀, "login-code:" + 계정 + ":" + 코드)`만 들어간다. 비교는 상수 시간(`subtle`).
- 코드: 12자, 알파벳 `ABCDEFGHJKLMNPQRSTUVWXYZ23456789`(OS 난수, 균등). 입력은 유니코드 공백·`-` 제거 후 Python `str.upper()`와 같은 대문자화.
- HTML 본문은 옛 구현 문자열을 그대로 옮겼다(`html.escape(quote=True)`). 501 본문은 Ubuntu 24.04 Python 3.12의 `send_error` 모양이다(Python 판마다 다르므로 비교 제외).

## 3. 데이터베이스 호출

- **같은 SQL**: 옛 구현이 psql에 넣던 문장을 같은 순서로, psql이 `:'이름'`을 `PQescapeLiteral`로 펼친 것과 같은 글자로(`'…'`, 역슬래시가 있으면 ` E'…'`) 단순 질의 프로토콜로 한 문장씩 보낸다. 호출마다 새 연결 1개(세션 GUC가 다음 호출로 새지 않음 — psql 프로세스 1개와 같음). C10은 매 호출 첫 문장으로 `SELECT set_config('company.request_id', '<HTTP 요청 UUID>', false);`, 관리 함수 앞에는 `company.org_id`·`company.member_id`(020), 대시보드는 `BEGIN; set_config(…, true) …; COMMIT;`. 차분 시험이 서버 `log_statement=all` 기록으로 C10 217문장·C09 76문장이 글자 단위로 같음을 확인한다.
- 변수 값에 CR·LF·NUL이 있거나 이름이 단순 식별자가 아니면 호출 전에 실패(옛 `_psql_set`과 같음). psql 출력처럼 NULL·빈 값 한 칸 행은 행으로 치지 않는다.
- **libpq 환경**(systemd `EnvironmentFile`): `PGHOST`(디렉터리면 유닉스 소켓, 없으면 `/var/run/postgresql`)·`PGHOSTADDR`·`PGPORT`·`PGDATABASE`(없으면 사용자명)·`PGUSER`(없으면 OS 계정)·`PGPASSWORD`·`PGPASSFILE`/`~/.pgpass`(libpq 규칙: `*`, `\` 이스케이프, 기본 소켓은 `localhost`로 대조, 그룹·기타 권한이 있으면 무시)·`PGOPTIONS`(예: `-c role=…`, 비우회 런타임 역할)·`PGCONNECT_TIMEOUT`(1→2초, 최대 10초)·`PGAPPNAME`(없으면 psql과 같은 `psql`)·`PGSSLMODE` `disable`/`allow`/`prefer`(평문 — loopback 전용 E). 값이 잘못되면(포트 문자 등) 서비스는 뜨고 DB 경로만 503(psql 실패와 같음).
- **구현하지 않은 libpq 설정**: `PGSERVICE`·`PGSERVICEFILE`·그 밖 `PGSSL*`(인증서·`require` 이상)·`PGGSS*`·`PGKRBSRVNAME`·`PGTARGETSESSIONATTRS`·`PGLOADBALANCEHOSTS`·`PGCHANNELBINDING`·`PGREQUIREAUTH`·`PGREQUIREPEER`·호스트 목록. 바이너리는 이런 환경에서 기동을 거부하고(3, `BLOCKED: …`), 단계 도우미 `company_service_bin`은 EnvironmentFile에 이런 값이 있으면 Python 콘솔을 유지한다(`company.sh`).
- 시간 제한: 호출 전체 10초(옛 `subprocess.run(timeout=10)`). 넘으면 취소 요청을 보내고 실패(옛 구현은 psql 클라이언트만 죽여 서버 질의가 남았다 — D-S12).
- 오류 문구에 서버 메시지를 담지 않는다(값을 되비출 수 있음). 요청별 로그는 남기지 않는다(옛 `log_message` 무음과 같음).

## 4. 기동·종료 코드·설정

| 조건 | 결과 |
|---|---|
| `OAOS_COMPANY_CONSOLE_SECRET`이 엄격 base64 32바이트가 아님(C10) | stderr `Company console secret is missing.`, 3 |
| `OAOS_COMPANY_COOKIE_SECURE=0`인데 시험 조건 아님(C10) | stderr 경고 한 줄 후 계속(Secure 유지) |
| 구현하지 않은 libpq 설정 | stderr `BLOCKED: …`, 3 |
| 수신 실패(포트 사용 중 등) | stderr 한 줄, 1 (옛 구현은 traceback, 1) |
| C09 `OAOS_COMPANY_CONSOLE_PORT`가 포트 아님 | stderr 한 줄, 1 (옛 구현 traceback) |
| 인자 오류 | 사용법, 1 · `--help` 0 |

- `help`에 `oaos-company serve`·`oaos-company serve --stage c09`가 있어 `oaos_company_bin_for serve [--stage c09]`가 찾는다.
- 작업자 스레드 8개(옛 C10 `ThreadingHTTPServer`, C09 단일 스레드). SIGTERM으로 끝난다.

## 5. Project API 클라이언트

`OAOS_COMPANY_PROJECT_API_URL`(https+호스트, 또는 `http://127.0.0.1|localhost`)·`…_TOKEN`(CR/LF 금지)·`…_BOT_USER_ID`(CR/LF/공백/`/` 금지)·`…_ADMIN_ROLES`(기본 `system_admin`). `GET /users/<quote(id, safe="")>` → 객체·`id` 일치·`delete_at` 거짓(Python 참거짓)이어야 하고 404는 "없는 계정". DM은 `POST /channels/direct` `["<bot>", "<user>"]` → `id`가 참인 값 → `POST /posts {"channel_id", "message"}`(본문은 Python `json.dumps` 기본값과 같은 바이트, `ensure_ascii`). 시간 제한 8초, 응답 1 MiB, 2xx만 성공. 토큰은 `Authorization` 머리글 외에 나가지 않고 `Debug`에서 가린다. TLS는 시스템 CA(`SSL_CERT_FILE`·`SSL_CERT_DIR` 존중), 프록시는 환경(`HTTPS_PROXY`·`NO_PROXY`).

## 6. 라우터·어댑터 라이브러리

- `llm_router.rs`: `Model.usable()`(티어·과금 방식·승인·상한·지출) → 기본 경로 대체, 1차 호출 실패 시 사용 가능한 대체 모델로 한 번 재시도(문맥 그대로), 쓸 수 있는 모델이 없으면 거부. 오류에 공급자 오류 문구를 담지 않는다(Python은 담음).
- `adapters.rs`: 공급자 선택(`skip` 기본)·조직 앱 확인 후에만 호출, Slack 서명(`v0=` HMAC)·시각 차 300초·재전송 거부, 수신자 경로(미등록·비활성·비서 없음), Notion 명시 공유·ACL 버전, 개인 위임의 owner·공급자·활성·읽기 전용 범위·범위 변경 확인.
- 두 모듈은 `company-c16-smoke.sh`·`company-adapters-smoke.sh`의 Python 단언을 하나씩 옮긴 단위 시험을 가진다. **옛 서비스도 이 둘을 import하지 않는다**(HTTP 경로 없음, 직접 확인). 런타임 연결(Slack 이벤트·OAuth 콜백·비서 요청 경로)은 ADR 0001 O2·O3, R3-c 범위다. 그때까지 바이너리 안에서는 쓰이지 않는다(`dead_code` 허용을 모듈에 한정).

## 7. 시험

| 시험 | 내용 | 결과(2026-12-03, 이 PR) |
|---|---|---|
| 단위 `cargo test -p oaos-company` | 44건(신규: 폼·501·경로·HMAC·코드 정규화·쿠키 플래그·비밀 해석·libpq 변수·`.pgpass`·리터럴 확장·JSON·Python float·C09 렌더링·Project API 설정·라우터·어댑터) | 통과 |
| Company 스모크 14종 Python 경로 | `.github/workflows/company-smoke.yml` 목록 | 14/14 통과 |
| 같은 14종 바이너리 경로 `SMOKE_OAOS_COMPANY_BIN` | C09·C10 단계가 `oaos-company serve` 유닛을 설치하고 스모크가 그 바이너리로 콘솔을 띄움 | 14/14 통과, 호출 기록 `company-c09-smoke serve --stage c09`·`company-c10-smoke serve` |
| 차분 `company-service-diff.sh` | 같은 요청을 두 구현에, 같은 템플릿 DB 복사본(같은 이름)에 차례로: C10 72요청(G10 전체·실패 경로·잠금·묵은 코드·로그아웃), C09 41요청, DB 중단·Project API 중단/미설정·시험 쿠키·기동 실패. 상태·핵심 머리글·본문(토큰·CSRF·UUID·시각 정규화)·DB 상태·**서버가 받은 SQL 문장** 비교 | 모두 같음. 기록된 차이 D-S1·D-S2만 따로 단언 |

스모크 변경(단언 삭제·완화 없음): `company-c10-smoke.sh`·`company-c09-smoke.sh`에 `SMOKE_OAOS_COMPANY_BIN` 스위치를 두었다. 유닛 `ExecStart` 단언은 Python 경로에서 그대로, 바이너리 경로에서는 `ExecStart=<app_dir>/oaos-company serve[ --stage c09]` 정확 일치·복사본 동일(`cmp`)·0700으로 같은 강도로 검사한다. 두 경로 모두 Python 콘솔 파일이 남아 있는지(대체 경로) 확인을 더했고, 바이너리 경로의 C09 로그아웃에 진짜 `Set-Cookie` 단언을 더했다(D-S1). `c10-verify.sh`의 "Console unit ExecStart"는 Python 유닛 또는 설치된 `oaos-company serve` 복사본(실행 가능·`help`에 명령 있음)을 받아들인다.

단계 연결: `company.sh`의 `company_service_bin ENV_FILE [WORDS]`·`company_service_exec_start`가 검증된 바이너리(`oaos_company_bin_for serve …`, 서브셸 조회 — R3-a와 같은 방식)를 앱 디렉터리 `~/.local/lib/oaos-company/oaos-company`(0700)로 복사하고 유닛이 그 복사본을 가리키게 한다(내려받기 캐시를 가리키지 않음). 없거나 `OAOS_COMPANY_SHELL=1`이거나 §3의 미구현 libpq 설정이 있으면 Python. Python 파일은 어느 경우든 설치한다.

## 8. 옛 구현 감사 — 결함과 차이 (직접 재현)

| ID | 내용 | 처리 |
|---|---|---|
| D-S1 | `console.py` 로그아웃이 쿠키 삭제 값을 머리글 **이름** `oaos_company_session:`·`oaos_company_csrf:`로 보낸다(`Set-Cookie` 아님) → 브라우저 쿠키가 남는다. C09 스모크는 머리글 전체에서 `Secure` 등을 grep해 통과했다 | Rust는 `Set-Cookie` 두 개. 차분·C09 스모크(바이너리 경로)가 단언 |
| D-S2 | `console_app.py`: 비ASCII CSRF 폼 값 → `hmac.compare_digest` TypeError, 비ASCII 쿠키 → `str.encode("ascii")` 오류. 응답 없이 연결이 끊기고 traceback | Rust: CSRF는 실패로 처리(303/403). 비ASCII 쿠키 바이트는 tiny_http가 머리글 단계에서 거부해 둘 다 응답 없음 |
| D-S3 | 없는·삭제된·관리자 아닌 Project 계정의 G10 시작이 4xx가 아니라 503 "Project API를 확인할 수 없습니다"(`ProjectUserUnknown`·`NotAdmin`이 `ProjectAPIError` 하위 클래스) | 계약 유지(같음). 4xx 분리는 후속 제안 |
| D-S4 | C09 `/company/console/api/<탭>`이 DB 실패에도 200 `{"decision": "error"}` | 계약 유지(같음) |
| D-S5 | C10 콘솔은 `OAOS_COMPANY_CONSOLE_PORT`를 무시하고 8765 고정(C09 포트 설정이 C10에서 사라짐, C10 health도 8765 고정) | 유지(같음) |
| D-S6 | psql 출력을 `|`·줄바꿈으로 잘라 읽음 → 값에 `|`·줄바꿈이 있으면 대시보드 칸이 밀리거나 잘림(예: 연동 `reason`) | Rust는 열 단위로 읽고 마지막 칸은 그대로 보존(가운데 칸은 SQL이 `|`로 이어 붙여 옛 동작과 같음) |
| D-S7 | `urllib`이 리다이렉트를 따라가며 `Authorization`을 다른 호스트로 보낼 수 있음 | Rust는 리다이렉트 끔(3xx = API 오류) |
| D-S8 | 예상 밖 DB 행 모양(열 부족), `roles`가 문자열이 아닌 Project 응답, 객체가 아닌 C09 스냅샷 행에서 Python 예외 → 응답 없음 | Rust: 503 / 관리자 아님 / 빈 칸 |
| D-S9 | C09 로그아웃은 `Origin`·`Content-Type` 검사 없이 이중 제출 CSRF+SameSite만 씀 | 유지(같음) |
| D-S10 | C09 단계가 `systemctl --user enable --now`만 해서 이미 떠 있는 C02 health 프로세스가 재부팅 전까지 계속 응답(health만 보는 read-back은 통과) | **단계 수정**: `enable` 뒤 `restart` |
| D-S11 | C09 쿠키 해석은 `SimpleCookie` 정규식 대신 `;` 단위 근사(따옴표 값 해제, 값 없는 비속성 키가 있으면 전체 무효) | 토큰 문자 `[A-Za-z0-9_-]`에서는 같음. 차분 시험 포함 |
| D-S12 | 10초 제한이 psql 클라이언트만 죽임(서버 질의는 계속) | Rust는 취소 요청 |
| D-DB1 | 코드를 다시 발급해도 앞 코드가 만료 전까지 유효(`console_begin_login`·`console_start_setup`이 이전 코드를 무효화하지 않음). 차분 시험 "login confirm stale code"가 두 구현 모두 303 | SQL 계약 — 이 PR 범위 밖(마이그레이션 필요), 후속 과제 |
| D-DB2 | `console_login_codes`·`console_setup_codes`의 `request_id`는 `gen_random_uuid()`라 HTTP 요청 ID와 이어지지 않음(감사 행은 015 트리거로 요청 ID를 받음) | SQL 계약 — 후속 과제 |

시험 공백이었던 것(이번에 차분 시험으로 덮음): Origin·Content-Type·Content-Length 실패, 미지 POST, 미등록·삭제 계정, 관리자 아닌 G10 시작, 확정 전 확인(409), 형식 오류 코드, 구성원 세션의 매핑(403), 잘못된 CSRF 로그아웃이 세션 유지, 5회 실패 잠금(429)과 다른 계정 영향 없음, DB·Project API 중단, 시크릿 없는 기동(3), C09 405·413·501·중첩 탭 경로.

## 9. 측정 (2026-12-03, AMD Ryzen 7 7840HS, PostgreSQL 18 pg_virtualenv, 릴리스 빌드)

| 항목 | Python `console_app.py` (3.14) | `oaos-company serve` |
|---|---|---|
| 기동→첫 health 200 (5회) | 42·43·53·43·52 ms | 9·8·8·9·7 ms |
| 유휴 RSS | 25,932 KiB | 4,064 KiB |
| 요청 900건 뒤 RSS(최대) | 26,068 KiB | 5,372 KiB |
| `/company/health` 평균·p95 (500건) | 0.31 · 0.44 ms | 0.13 · 0.16 ms |
| `/company/setup` (DB 1호출) 평균·p95 (200건) | 26.16 · 28.04 ms | 5.01 · 5.99 ms |
| `/company/setup/status` 평균·p95 (200건) | 26.24 · 28.14 ms | 4.93 · 5.93 ms |
| 바이너리 크기 | — (인터프리터+psql) | `oaos-company` 3.77 MB(Vault·이전 포함, x86_64 glibc 릴리스) |

Python RSS에는 요청마다 뜨는 `psql` 자식 프로세스가 빠져 있다. 측정 스크립트는 이 PR에 넣지 않았다(같은 방법: 마이그레이션 11 DB, 각 구현 5회 기동, `/proc/<pid>/status` VmRSS·VmHWM).

## 10. 남은 것

- Python 유지(R4에서 제거): `console_app.py`·`console.py`·`project_api.py`(대체 경로, 단계가 항상 설치), `health.py`(C02 임시 health — C09가 유닛을 교체하므로 옮기지 않음), `llm_router.py`·`integration_adapters.py`(스모크의 Python 단언이 그대로 사용), `vault.py`(R3-a 대체 경로).
- R3-c: ADR 0001 거버넌스 API(`/company/api/v1/*`, 유닉스 소켓 수신), 라우터·어댑터의 런타임 연결(O2·O3), D-S3·D-DB1·D-DB2.
