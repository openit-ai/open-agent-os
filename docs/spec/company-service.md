<!-- SPDX-License-Identifier: BUSL-1.1 -->
<!-- Company edition: see LICENSE-COMPANY at the repository root. -->
# Company 콘솔 서비스 `oaos-company serve` 명세 (ADR 0003 R3-b)

- 상태: 구현(R3-b, 2026-12-03). 거버넌스 API·콘솔 승인 화면·D-DB1/D-DB2(R3-c, ADR 0001 R1·R2, 2026-12-03)는 §11, 구성원 프로필(R3-e, ADR 0001 R3, 2026-12-03)은 §12, LLM 게이트웨이(ADR 0001 R4)는 §13, OAuth 콜백·Slack 이벤트(R5)는 §14. 옛 구현(`editions/company/app/console_app.py`·`console.py`·`project_api.py`)은 대체 경로로 남는다. 제거는 R4.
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
| GET `/company/console/approvals` | 관리자 세션: 조직의 대기 중 JIT 승인 요청 표와 승인·거부 폼(본인 요청에는 폼 없음). 구성원 403, 세션 없음 → 로그인 303. **Rust만**(§11.4) | 200 · 303 · 403 · 503 |
| POST `/company/console/approvals/decide` | 관리자 세션+CSRF, `approval_id`·`decision=approve|deny` → C07 `decide_approval`(요청자 본인은 `self_denied`). **Rust만** | 200 · 400 · 403 · 503 |
| GET `/company/oauth/start?provider=` · GET `/company/oauth/callback` | 구성원 본인 OAuth 위임(§14.1). **Rust만** | 303 · 200 · 400 · 403 · 409 · 429 · 502 · 503 |
| POST `/company/slack/events` | Slack Events API 수신(§14.2, 폼 POST 공통 순서 밖). **Rust만** | 200 · 400 · 401 · 503 |
| `/company/api/v1/*` | ADR 0001 거버넌스 API — **유닉스 소켓에서만**(§11). TCP(nginx 뒤)에서는 다른 미지 경로와 같은 404 | 404 |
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
- 두 모듈은 `company-c16-smoke.sh`·`company-adapters-smoke.sh`의 Python 단언을 하나씩 옮긴 단위 시험을 가진다. **옛 서비스도 이 둘을 import하지 않는다**(HTTP 경로 없음, 직접 확인). `llm_router::Model::usable()`은 R3-c부터 거버넌스 `/route`가 DB 판정 뒤 한 번 더 확인하는 데 쓴다(§11.2). 대체 재시도는 R4 LLM 게이트웨이(§13)가 같은 규칙(1차 실패 시 사용 가능한 대체 모델로 한 번)으로 직접 구현한다 — 스트림을 그대로 넘겨야 해서 결과를 모아 돌려주는 `Router` 함수형 인터페이스는 쓰지 않았다. Slack 서명 계산(`SlackAdapter::signature`)은 R5 수신 경로(§14.2)가 쓴다. 나머지 어댑터 함수형 인터페이스는 단위 시험만 쓴다(`dead_code` 허용을 모듈에 한정).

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
| D-DB1 | 코드를 다시 발급해도 앞 코드가 만료 전까지 유효(`console_begin_login`·`console_start_setup`이 이전 코드를 무효화하지 않음). 차분 시험 "login confirm stale code"가 두 구현 모두 303 | **R3-c 수정**(마이그레이션 025): 다시 발급하면 같은 G10 설정(조직)·같은 구성원의 살아 있는 코드를 같은 트랜잭션에서 소비 처리하고 `superseded_at` 기록. 차분 시험이 두 구현 모두 앞 코드를 거부함(`stale login code status 0`)을 단언 |
| D-DB2 | `console_login_codes`·`console_setup_codes`의 `request_id`는 `gen_random_uuid()`라 HTTP 요청 ID와 이어지지 않음(감사 행은 015 트리거로 요청 ID를 받음) | **R3-c 수정**(마이그레이션 025): 두 함수가 `company.request_id()`(두 콘솔이 호출마다 첫 문장으로 넣는 `company.request_id` GUC)를 저장. 두 구현이 이미 그 GUC를 보내므로 Rust·Python 코드 변경은 필요 없었다(직접 확인: §3, `console_app.py` `_psql`). 거버넌스 스모크·차분 시험이 단언 |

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
- R3-c 완료분은 §11. C18 단계 연결은 R3-d([단계 명세](company-stages.md)). 남은 것: D-S3(4xx 분리 제안), 실서비스(V3) 왕복. R3 프로필 자동화는 §12, R4 LLM 게이트웨이는 §13, R5 OAuth·Slack은 §14.

## 11. 거버넌스 API (ADR 0001 R1·R2, R3-c, 2026-12-03)

ADR 0001 §3의 결정을 이 서비스에 구현했다. Hermes 비서의 요청 경로가 이제 `authorize_action`·`identity_isolation_decision`·`llm_route_decision`을 단일 진입점으로 부른다(company-design §10 O2).

### 11.1 수신·인증

- **유닉스 소켓만**: `oaos-company serve`(C10)가 TCP `127.0.0.1:8765` 옆에 `~/.config/oaos-company/governance.sock`(또는 절대경로 `OAOS_COMPANY_GOVERNANCE_SOCKET`)을 연다. 상위 디렉터리가 이 계정 소유 0700일 때만 만들고(umask 0177로 bind 후 0600 확인), 디렉터리가 없으면(E가 아님) 조용히 건너뛰며, 그 밖의 실패(권한이 넓은 디렉터리, 소켓이 아닌 파일이 그 자리에 있음)는 stderr 한 줄 후 콘솔만 계속한다 — 플러그인은 그때 차단한다. 같은 계정의 낡은 소켓은 다음 기동에서 교체한다. SIGTERM 뒤 남은 소켓 파일에는 아무도 응답하지 않는다. TCP와 nginx에는 `/company/api/v1/*`가 없다(404).
- **서비스 토큰**: 프로필마다 하나(`company.governance_tokens`, 마이그레이션 026). DB에는 SHA-256만. 다시 발급하면 이전 토큰을 폐기한다. 구성원에 묶인 토큰(개인 프로필)은 그 구성원만, 묶이지 않은 토큰(공유 프로필)은 조직의 활성 구성원 누구나 ACTOR로 쓸 수 있고 판정은 ACTOR 기준이다. 실행 역할은 토큰 테이블에 쓰기 권한이 없고(SELECT도 관리자 RLS만), `governance_*` SECURITY DEFINER 함수 4개(`oaos_company_definer` 소유, `db-definers.sql`)만 다룬다.
- **요청 봉투**: `Authorization: Bearer <토큰>`과 `actor_id`(Hermes ACTOR = Project 사용자 ID), `profile`, `session_key`, `request_id`(UUID). POST는 `application/json` 본문(1 B~64 KiB), GET은 질의 문자열. `request_id`는 두 DB 호출 모두의 `company.request_id` GUC가 되어 감사 행이 Hermes 호출과 이어진다. 세션 키는 감사 메타데이터에 SHA-256 앞 16자로만 남는다.
- **호출 순서**: ① `governance_authenticate(토큰 해시, 프로필, ACTOR)` — 무효·폐기·다른 프로필 토큰은 모두 `invalid_token`(존재 여부를 알리지 않음), 미등록·비활성 ACTOR는 `unregistered_actor`, 개인 토큰의 다른 구성원은 `actor_mismatch`(둘 다 감사 행). ② 새 연결에서 `company.org_id`·`company.member_id`를 인증된 구성원으로 두고 실행 역할로 판정 함수를 부른다. 모든 C04~C16 RLS·트리거·감사 규칙이 그대로 적용된다.

### 11.2 경로

| 메서드·경로 | 동작 | 응답 |
|---|---|---|
| GET `/company/api/v1/health` | 소켓 생존(인증·DB 없음) | 200 `{"status":"ok"}` |
| POST `/company/api/v1/authorize` | `{action, digest, target?, approval_id?, identity?{assistant_id, secret_id, provider, output_id}}` → `governance_authorize`: identity가 있으면 C06 `identity_isolation_decision` 먼저 → 같은 (액션, 인자 다이제스트, 맥락 다이제스트)의 살아 있는 승인을 찾아 승인됐으면 `authorize_action`이 1회 소비, 대기면 같은 요청을 다시 알림, 없으면 `request_approval`. 맥락 다이제스트 = SHA-256(`oaos-governance/v1`, 프로필, target 또는 액션) — 세션이 바뀌어도 같은 작업이면 찾는다 | 200 `{"decision":"allow|deny|pending", "reason", "policy_version", "approval_id", "expires_at", "message"(pending: "관리자 승인 대기(요청 #id, 10분) — 승인 후 다시 요청하세요"), "request_id"}` |
| POST `/company/api/v1/approvals` | 같은 바인딩으로 명시 요청(`governance_request_approval`): 살아 있는 요청이 있으면 그것(`existing`), 없으면 생성(`created`), 승인 대상이 아니면 `deny`(`not_required`·`default_deny`) | 200 |
| GET `/company/api/v1/approvals/{id}` | 호출자 본인 요청의 상태(만료 시각이 지난 `pending`·`approved`는 `expired`로 보임) | 200 · 404 |
| POST `/company/api/v1/route` | `{task_class, sensitivity?: normal|sensitive}` → `llm_route_decision`, 고른 모델을 `llm_router::Model::usable()`로 다시 확인, `sensitive`이면 premium 거부, 판정마다 `routing/llm_route` 감사 | 200 `{"decision":"allow|fallback|deny", "model", "provider", "tier", "fallback"{…}}` |
| POST `/company/api/v1/audit` | `{event, outcome: allow|deny|error|ok|info, action?, reason?, metadata?}` → `c07_record_audit('runtime', …)`. 메타데이터는 요약만: 객체, 깊이 4, 문자열 512자, 직렬화 4 KiB, 민감 키(015 `c07_sensitive_name`과 같은 규칙, 모든 깊이) 거부 — DB 트리거가 한 번 더 막는다 | 200 `{"decision":"recorded"}` |

실패는 모두 거부다: 400 형식 오류(이유는 필드 분류만, 값은 되비추지 않음), 401 토큰, 403 ACTOR, 404, 405, DB 실패 503 — 본문은 언제나 `{"decision":"deny","reason":…}`.

### 11.3 토큰 명령

`oaos-company governance issue ENV_FILE --profile NAME [--member PROJECT_USER_ID] --out FILE [--org SLUG]` · `revoke ENV_FILE --profile NAME` · `list ENV_FILE`. `ENV_FILE`은 `vault`와 같은 검사(0700 디렉터리의 이 계정 소유 0600 파일)를 통과해야 하고 그 libpq 값이 프로세스 환경 위에 얹힌다. 조직은 `--org`, 없으면 `OAOS_COMPANY_ORG_SLUG`, 없으면 `company`. `issue`는 32바이트 난수 토큰을 같은 디렉터리 임시 파일(0600, `O_NOFOLLOW`·`O_EXCL`)에 쓰고 이름을 바꾼다(이 계정 소유가 아니거나 심볼릭 링크인 대상은 거부, 쓰기 실패면 방금 만든 토큰을 바로 폐기). 토큰은 출력하지 않는다. 종료 코드 0 완료 · 3 DB·조직·구성원 없음 · 1 사용법·거부.

### 11.4 콘솔 승인 화면

§2.1의 `/company/console/approvals`·`/decide`. 결정은 C07 `decide_approval` 그대로(관리자만, 요청자 본인은 `self_denied`, 만료는 `expired`, 두 번째 결정은 `not_pending`) — "다른 관리자만 결정" 규칙의 강제는 DB(008 트리거·함수)이고 화면은 본인 요청에 폼을 내지 않을 뿐이다. 옛 Python 콘솔에는 이 경로가 없다(404). 기존 대시보드 HTML은 차분 시험 대상이라 링크를 더하지 않았다.

### 11.5 마이그레이션·정책 묶음

- **025** (`oaos-applied-with: 11`): D-DB1·D-DB2(§8).
- **026** (`oaos-applied-with: 11`): 토큰 테이블·`governance_*` 함수·`governance_authorize`·`governance_request_approval`·`tool_policy_seeds()`. 기본 정책 묶음(`install_default_policies`)에 도구 액션 28개를 더한다(ADR 0001 §3.3): 읽기 10개 `allow`(`tool.file.read_file`, `tool.file.search_files`, `tool.web.web_search`, `tool.web.web_extract`, `tool.session_search.session_search`, `tool.skills.skills_list`, `tool.skills.skill_view`, `tool.todo.todo_list`, `tool.clarify.clarify`, `tool.vision.vision_analyze`), 쓰기·외부 전송·실행 13개 `approval`(`tool.file.write_file`, `tool.file.patch`, `tool.terminal.terminal`, `tool.terminal.process_manage`, `tool.code_execution.execute_code`, `tool.delegation.delegate_task`, `tool.memory.memory`, `tool.skills.skill_manage`, `tool.browser-cdp.browser_cdp`, `tool.browser-use.browser_exec`, `tool.computer_use.computer_use`, `tool.image_gen.image_generate`, `tool.tts.text_to_speech`), 관리·자격·무인 실행 5개 `deny`(`tool.browser.browser_vault`, `tool.connections.manage_connections`, `tool.catalog.manage_catalog`, `tool.discord_admin.discord_admin`, `tool.cronjob.cronjob_manage`). 도구 이름·toolset은 Hermes 0.23.4 도구 레지스트리(`registry.register`)에서 확인했다. 목록에 없는 도구와 **모든 MCP 도구는 기본 거부**이고, 조직이 `set_policy`(policy.change 승인 필요)로 더한다. 이미 C07 묶음을 설치한 조직에는 026이 한 번 소유자 경로로 넣고 규칙마다 감사 행(`migration_026_seed`)을 남긴다(015의 `llm.billing.usage` 방식). C07 read-back의 묶음 개수 단언은 026 적용 여부에 따라 9 또는 9+28을 정확히 확인한다.
- `db-definers.sql`이 `governance_*` 정의자 함수를 `oaos_company_definer`로 넘긴다. 콘솔 정의자 16개 단언(`company-c10-smoke.sh`)은 그대로다.

### 11.6 시험

| 시험 | 내용 | 결과(2026-12-03) |
|---|---|---|
| 단위 `cargo test -p oaos-company` | 검증기, 민감 키(015 규칙), 감사 요약 한도, 맥락 다이제스트, ADR 메시지, 실패=거부(400·401·403·404·405·503), 소켓 경로·0600·0700 디렉터리·비소켓 파일 거부·낡은 소켓 교체, 토큰 파일 0600·교체·심볼릭 링크 거부 | 통과 |
| `bootstrap/tests/company-governance-smoke.sh`(`pg_virtualenv`, 바이너리 필요) | 소유자 경로 마이그레이션·정의자 이전, `c18-readback.sql`(실행 역할) + 권한 회귀 시 실패, D-DB1/D-DB2, 토큰 명령, API 거부·대기·허용·만료·1회 소비·다이제스트/target 바인딩·다른 관리자 콘솔 결정(본인·구성원·CSRF 거부)·토큰 폐기·소켓 0600·TCP 404·DB 중단 503·중지 후 무응답, `/route`·`/audit`, 플러그인 훅(모의 Hermes 컨텍스트, 실제 API)·소켓 없을 때 차단·60초 캐시, 해시 고정 설치·변조 거부 | 통과 |
| `editions/company/readback/c18-readback.sql` | SQL 계약(토큰·ACTOR·묶음·JIT·만료·감사) — 합성 고정값, 롤백 | 스모크에서 통과 |
| 차분 `company-service-diff.sh` | D-DB1(두 구현 모두 앞 코드 거부)·D-DB2(코드 요청 ID가 감사와 이어짐) 단언 추가 | 통과 |
| 실제 Hermes 0.23.4 로더 | 임시 `HERMES_HOME`에 해시 고정 설치·`plugins.enabled` → `discover_plugins` → `pre_tool_call` 차단(소켓 없음)·`llm_request` 교체 | 수동 확인(CI 밖) |

**단계 연결(R3-d, 2026-12-03)**: `install.sh --stage c18`·`company-verify.sh --phase c18 --read-back`이 들어왔다. 단계 이름 문법을 공용 Shell(`bootstrap/lib/common.sh`)·`evidence.py`·공유 상태 크레이트(`crates/oaos-shared`, `oaos`와 `oaos-company`가 함께 씀)에서 `c18`까지 넓혔다. 표·문구·시험은 [단계 명세](company-stages.md) §4.2·§5.1·§10.

## 12. 구성원 프로필 (ADR 0001 R3, R3-e, 2026-12-03)

ADR 0001 §3.5(자격 격리: owner == credential == provider == output)를 런타임에 연결한다. 구성원마다 Hermes 프로필 하나, 그 프로필에만 구성원 결속 거버넌스 토큰·고정 해시 플러그인·구성원 본인의 짧은 수명 접근 토큰을 둔다.

### 12.1 확인한 Hermes 동작 (설치본 0.23.4, 커밋 `8fc0374`, 소스 직접 확인)

- 프로필: `hermes profile create NAME`은 `<Hermes 루트>/profiles/NAME/`을 만든다(`hermes_cli/profiles.py` `create_profile`, 이름 `^[a-z0-9][a-z0-9_-]{0,63}$`, `default`는 예약). `--no-credentials`는 시작 프로필의 API 키·로그인·모델을 복사하지 않고, `--no-alias`는 `~/.local/bin` 래퍼를 만들지 않는다. 디렉터리는 계정 umask를 따른다(Ubuntu 0002 → 0775).
- 라우팅: 기본 프로필 `config.yaml`의 `gateway.profile_routes` 목록(`gateway/profile_routing.py`) — 항목 `{name, platform, user_id, profile}`, `user_id`는 보낸 사람 ID와 정확히 같아야 하고(가중치 16), 경로가 고른 프로필은 **다중 프로필 게이트웨이**(`gateway.multiplex_profiles: true`)가 서비스하는 프로필이어야 한다(아니면 그 메시지를 거부, `gateway/run.py`). 공식 안내: `website/docs/user-guide/multi-profile-gateways.md` "Routing shared-bot chats to profiles".
- 설정 읽기·쓰기: `hermes config get KEY --json`(설정 없으면 `[]`/`null`)·`hermes config set KEY VALUE`(목록은 YAML/JSON 문자열을 파싱, `hermes_cli/config.py` `_coerce_config_set_value`). 임시 `HERMES_HOME`으로 실제 CLI에서 확인했다.
- **다중 프로필에서 `os.environ`은 시작 프로필의 것**이다. 프로필 `.env` 값은 `agent.secret_scope.get_secret_str`(턴마다 그 프로필 범위, 범위 없으면 실패), 프로필 홈은 `hermes_constants.get_hermes_home()`(문맥 덮어쓰기)로만 읽어야 한다. → R2 플러그인은 `os.environ`에서 토큰 경로·프로필 설정을 읽어, 라우팅된 구성원 턴에서 기본 프로필 토큰을 썼을 것이다(결함 **D-R3-1**, 이번에 고침: §12.5).

### 12.2 명령 `oaos-company profile …`

| 명령 | 동작 | 종료 |
|---|---|---|
| `provision ENV --member PROJECT_USER_ID [--profile NAME] [--platform mattermost] [--org SLUG]` | ① `runtime_profile_register`(027) ② 프로필 디렉터리가 없으면 `hermes profile create NAME --no-alias --no-credentials`, 이 계정 소유면 0700으로 ③ 파일 토큰이 살아 있는 결속 토큰과 다르면 `governance_issue_token`(구성원 결속) → `<프로필>/oaos-governance.token`(0600, 임시 파일+이름 바꾸기; 쓰기 실패면 즉시 폐기) ④ `bash <플러그인>/install.sh <프로필>`(원본 해시 확인·복사·복사본 확인) → `hermes -p NAME plugins enable oaos-governance` → `install.sh --check` ⑤ `gateway.profile_routes` 갱신(아래) ⑥ `sync` | 0 · 1 사용법·충돌·Hermes 실패 · 3 DB·조직·미등록 구성원 |
| `revoke ENV --profile NAME` | `runtime_profile_revoke`(프로필 + 그 토큰 폐기) → 관리 블록·토큰 파일·경로 제거. 프로필 디렉터리(대화 이력)는 지우지 않는다 | 0 · 1 · 3 |
| `sync ENV` | 모든 프로필 행: 살아 있는 프로필(프로필 활성 + 구성원 활성)은 관리 블록을 다시 쓰고 `runtime_profile_synced`(개수만 감사), 그 밖(회수·구성원 정지·퇴사)은 관리 블록·토큰 파일·경로를 지운다 | 0 · 1 일부 실패 · 3 DB |
| `check ENV` | 파일 수준 read-back(§12.4) — 프로필마다 `PASS`/`FAIL (분류)` 한 줄, 끝에 `Profiles: live=N used=N failed=N` | 0 · 1 · 3 |
| `list ENV` | 프로필·플랫폼·구성원·상태·토큰(`bound`·`used`)·동기화 여부 | 0 · 3 |

설정(프로세스 환경 + `ENV`): `OAOS_COMPANY_HERMES_BIN`(기본 `hermes`), `OAOS_COMPANY_HERMES_HOME`(기본 `~/.hermes`, 절대 경로), `OAOS_COMPANY_PLUGIN_DIR`(기본 `~/.local/lib/oaos-company/plugins/oaos-governance`, C19가 복사), `OAOS_COMPANY_PROFILE_MAX_TOKEN_TTL`(기본 7200초, 61~86400), `OAOS_COMPANY_ORG_SLUG`. 기본 프로필 이름은 `oaos-<Project 사용자 ID 소문자, [a-z0-9_-] 밖은 ->`(64자까지). Hermes 호출은 `HERMES_HOME=<루트>`, 표준입력 없음, 출력 버림, 180초 제한.

경로 갱신: 현재 목록에서 이 프로필에 대해 OAOS가 쓴 항목(`name` = `oaos-company-<프로필>`, 또는 `oaos-company-` 접두 + 같은 프로필)과, 같은 플랫폼·같은 `user_id`이고 `chat_id`·`guild_id`·`thread_id`가 없는 항목(같은 구성원의 다른 DM 경로)을 지우고 `{name, platform, user_id, profile}`을 더한다. 다른 경로(채널·서버 경로 등)는 그대로다. 쓰고 나서 다시 읽어 확인하고, `gateway.multiplex_profiles`가 `true`가 아니면 켠다.

### 12.3 자격 동기화 — 짧은 수명 접근 토큰만

- 읽기: 실행 역할로 `company.org_id`·`company.member_id`를 **그 프로필의 구성원**으로 두고 `company.secrets`(활성, `owner_id` = 구성원, 목적 `oauth_delegation`) 중 활성 위임(`integration_delegations`, `delegation_use_decision` = `allow`)이 가리키는 행만. C05 RLS(소유자·활성 구성원·활성 비서)가 다른 구성원 행을 돌려주지 않는다.
- 열기: Vault 키(`ENV`의 `OAOS_COMPANY_VAULT_KEY_V<n>`)로 AES-256-GCM, 추가 데이터 = (조직, **이 구성원**, 공급자, `oauth_delegation`, `key_version`). 다른 구성원의 봉투는 열리지 않는다.
- 내보내기: 평문 JSON의 `access_token`(공백·`#`·따옴표·`\`·`` ` ``·`$` 없는 인쇄 가능 ASCII, 8 KiB까지)과 `expires_at`(유닉스 초)만, **남은 수명 60초 초과·최대 수명(기본 7200초) 이하**일 때만. `refresh_token`·그 밖 필드·만료 없는 토큰·장수명 토큰은 Vault에 남는다. 만료된 토큰은 다음 동기화(타이머 5분)에서 지워진다. 갱신(refresh)은 R5 OAuth 공급자 설정과 함께 온다.
- 쓰기: 프로필 `.env`(이 계정 소유 일반 파일, 0600, 임시 파일+fsync+이름 바꾸기)의 관리 블록 `# >>> oaos-company managed …` ~ `# <<< oaos-company managed <<<`: `OAOS_GOVERNANCE_PROFILE=<프로필>`, 공급자마다 `OAOS_CRED_<PROVIDER>_ACCESS_TOKEN`·`OAOS_CRED_<PROVIDER>_EXPIRES_AT`. 블록 밖에 같은 관리 키(`OAOS_GOVERNANCE_PROFILE`·`OAOS_GOVERNANCE_TOKEN`·`OAOS_CRED_*`)가 있으면 지운다(심은 값 제거). 다른 줄은 그대로.
- 회수 연동(C05·C17): 구성원이 `active`에서 벗어나면(정지·퇴사·`c17_revoke_member`) 027 트리거가 **같은 트랜잭션에서** 프로필과 구성원 결속 토큰을 폐기하고, 014가 비서를, 004가 자격 봉투를 회수한다 → 플러그인은 다음 호출부터 401로 차단. 파일 정리는 다음 `sync`(타이머 ≤ 5분) 또는 `revoke`.

### 12.4 read-back (`profile check`)

살아 있는 프로필마다: 프로필 디렉터리(이 계정 소유, 그룹·기타 쓰기 없음)·`.env`(0600) → 관리 블록 있음 → **다른 살아 있는 구성원의 내보낼 수 있는 토큰 값이 파일 어디에도 없음**(블록 밖 포함) → 만료된 `EXPIRES_AT` 없음 → 토큰 파일(0600)의 SHA-256 = 살아 있는 구성원 결속 토큰 → `install.sh --check` → 경로(이름·플랫폼·`user_id`·프로필, `enabled`가 거짓 아님). 회수된 프로필마다: 관리 키·블록·다른 구성원 토큰 없음 → 토큰 파일 없음 → 그 프로필로 가는 경로 없음. 출력에 값은 없다(분류만).

### 12.5 플러그인 변경 (D-R3-1)

`oaos-governance` `__init__.py`: 설정은 `agent.secret_scope.get_secret_str`(없으면 `os.environ`), 토큰 파일 기본 경로는 `hermes_constants.get_hermes_home()`(없으면 `HERMES_HOME`/`~/.hermes`). 범위 없는 다중 프로필 읽기의 예외는 그대로 올라가 차단된다. `SHA256SUMS` 갱신. 단일 프로필(기존 R2 배치)에서는 동작이 같다.

### 12.6 남은 것

- Company 계정의 다중 프로필 Hermes 게이트웨이 유닛(봇 자격·`hermes-gateway.service`가 아닌 이름 — [단계 명세](company-stages.md) §8 A9)과 실제 Mattermost 두 구성원 왕복: C19 read-back의 MANUAL 행이 기다린다.
- ~~접근 토큰 갱신(refresh)과 공급자 설정: R5.~~ → §14.3.
- ~~프로필 `config.yaml`의 모델 공급자를 LLM 게이트웨이로 고정: R4.~~ → §13(C20).

### 12.7 시험

| 시험 | 내용 | 결과(2026-12-03) |
|---|---|---|
| 단위 `cargo test -p oaos-company` | 기본 프로필 이름, 내보내기 규칙(수명·문자·refresh 제외), 관리 블록 교체·제거·심은 키 제거, 경로 병합(같은 구성원 DM 경로 교체·다른 경로 유지·회수), 환경 이름, 옵션 반복 거부 | 통과 |
| `editions/company/readback/c19-readback.sql` | SQL 계약(§[단계 명세](company-stages.md) 5.2) | 스모크에서 통과 |
| `bootstrap/tests/company-c19-smoke.sh` | 027·정의자, read-back과 회귀 2종, 모의 Hermes CLI로 `provision`(디렉터리 0700, 토큰 0600·결속·해시, 고정 플러그인·활성화, 경로·멀티플렉스, `.env` 기존 줄 유지, 본인 토큰만·refresh 없음·출력 없음, 충돌·미등록·`default` 거부, 멱등), 교차 사용(구성원 A 프로필 토큰 + 구성원 B ACTOR → 403·플러그인 차단·감사, 멀티플렉스 범위 모의로 플러그인이 자기 프로필 토큰을 씀), 만료·장수명·회전·심은 자격, 정지(즉시 401 → 동기화가 파일·경로 제거, 다른 구성원 경로 유지)·`revoke`, C19 단계 두 구현 | 통과 |

## 13. LLM 게이트웨이 (ADR 0001 R4, R3-e, 2026-12-03)

ADR 0001 §3.6. 구성원 프로필의 모델 공급자를 Company 루프백 게이트웨이로 고정해, 공급자 호출마다 Company 라우팅 판정을 다시 거치게 한다. R3-c까지는 플러그인 `llm_request`가 `model`만 바꾸고 오류 시 그대로 보냈다(Hermes 미들웨어는 fail-open) — 이제는 게이트웨이가 판정 없는 요청을 막는다.

### 13.1 LiteLLM 대신 Rust 프록시

ADR §3.6은 "LiteLLM 등"을 예로 들었다. 채택하지 않은 이유: ① 판정의 정본은 Company DB(`llm_route_decision`, 016 과금 승인, 예산 카운터)와 거버넌스 토큰·ACTOR 결속인데 LiteLLM은 자체 가상 키·예산·DB를 두어 정본이 둘이 된다. ② 상시 서비스는 Rust(ADR 0003)이고 Python 프록시는 의존성 트리가 크다. ③ 필요한 것은 OpenAI 호환 `chat/completions` 한 경로와 스트림 중계뿐이다. LiteLLM을 써야 할 문서화된 이유(다중 공급자 형식 변환 등)는 이 범위에 없었다 — 공급자는 OpenAI 호환 엔드포인트만 받는다.

### 13.2 `oaos-company llm-gateway`

- 수신: `127.0.0.1:$OAOS_COMPANY_LLM_GATEWAY_PORT`(기본 8766)만, 작업자 16. nginx 경로 없음. 유닛 `oaos-company-llm.service`(C20, `EnvironmentFile`=Company `.env`, 작업 유닛 경화).
- 경로: `GET /health` → `{"status":"ok"}` · `POST /v1/chat/completions` · `GET /v1/models`(호출자에게 지금 쓸 수 있는 모델) · 그 밖 404, 메서드 405. 오류는 언제나 OpenAI 모양 `{"error":{"message","type","code"},"request_id"}`(코드는 분류만).
- 인증: `Authorization: Bearer <프로필 거버넌스 토큰>` + `X-OAOS-Profile` + `X-OAOS-Actor` → `governance_authenticate`(§11.1과 같음: 다른 프로필 토큰·폐기 토큰 401 `invalid_token`, 머리글 없음 401 `envelope`, 다른 구성원 403 `actor_mismatch`, 미등록 403 `unregistered_actor`). 선택 머리글 `X-OAOS-Task-Class`(기본 `default`), `X-OAOS-Sensitivity: sensitive`, `X-OAOS-Request-Id`(UUID → `company.request_id`).
- 판정(인증된 구성원 세션, 실행 역할): `llm_route_decision(task)` + 선택·대체 모델의 과금 사실 → `Model::usable()`(사용량 과금은 다른 관리자가 결정한 C16/C07 승인·양수 상한·남은 예산이 있어야 함; DB 판정을 한 번 더). `sensitive`이면 premium 거부(403 `sensitivity_tier`). **요청의 `model`이 판정된 모델이어야 한다** — 플러그인의 `oaos-route-denied`·클라이언트가 고른 다른 모델은 403 `model_not_routed`. DB 판정 거부는 403(이유 코드 그대로), 과금 재확인 거부는 403 `oaos_billing_denied`.
- 공급자 호출: `OAOS_COMPANY_LLM_<PROVIDER>_BASE_URL`(`https://…`, 또는 루프백 `http://`)의 `/chat/completions`, 키는 C16의 `<PROVIDER>_API_KEY`(없으면 머리글 없이 — 로컬 모델). 클라이언트 `Authorization`·`X-OAOS-*`는 넘기지 않는다. 리다이렉트 끔, 연결 10초·전체 `OAOS_COMPANY_LLM_TIMEOUT`(기본 300초).
- 대체: 1차 모델이 응답 없음·429·5xx면 그 응답은 넘기지 않고 사용 가능한 대체 모델로 한 번 재시도, 없으면 502 `provider_unavailable`(공급자 본문 없음). 그 밖 응답(4xx 포함)은 상태·본문·`Content-Type` 그대로 중계하고 `X-OAOS-Model`에 실제 모델을 단다.
- 사용량: JSON 응답의 `usage.total_tokens`(없으면 prompt+completion), 스트림(`text/event-stream`)은 그대로 흘려보내며 마지막 `usage` 조각을 읽는다 — 사용량 과금 모델이면 `stream_options.include_usage`를 켠다. 본문이 끝나면(또는 클라이언트가 끊으면) `record_llm_usage(model, task, success|fallback|failure, units, cost)`, 비용 = units × `OAOS_COMPANY_LLM_<PROVIDER>_USD_PER_1K_TOKENS`/1000(정액 모델 0). 실패한 1차 시도도 `failure`로 남는다.
- 감사: 요청마다 `routing/llm_gateway`(`c07_record_audit`, 구성원·요청 ID) — 메타데이터는 프로필·공급자·모델·tier·판정·대체 여부·상태 코드뿐(프롬프트·키 없음).

### 13.3 플러그인·프로필 연결

- 플러그인 `llm_request`: `/route` 판정으로 `model`을 바꾸고 `extra_headers`에 `X-OAOS-Profile`·`X-OAOS-Actor`·`X-OAOS-Task-Class`·`X-OAOS-Request-Id`(+`OAOS_GOVERNANCE_SENSITIVITY=sensitive`면 `X-OAOS-Sensitivity`)를 더한다(기존 머리글 유지). Hermes는 `api_kwargs`를 OpenAI 클라이언트에 넘기고 `extra_headers`는 HTTP 머리글이 된다(`agent/turn_api_request.py`가 같은 방식으로 머리글을 단다). 경로 실패면 `oaos-route-denied`이고 머리글이 없다 → 게이트웨이가 거부.
- 프로필(`profile provision`, `OAOS_COMPANY_LLM_GATEWAY_URL`=`http://127.0.0.1:<포트>/v1`일 때): Hermes 문서의 사용자 정의 엔드포인트 키로 `model.provider: custom`, `model.base_url`, `model.key_env: OAOS_LLM_GATEWAY_KEY`, `model.default: oaos-routed`(플러그인이 바꾸지 않으면 거부되는 자리표시) → 다시 읽어 확인. `sync`가 관리 블록에 `OAOS_LLM_GATEWAY_KEY=<프로필 토큰>`을 쓴다. 프로필에는 공급자 키가 없다. `profile check`는 키가 살아 있는 결속 토큰과 같고 공급자 설정이 게이트웨이인지 확인한다(바뀌면 `LLM gateway provider` FAIL, `provision`이 고친다).

### 13.4 시험

| 시험 | 내용 | 결과(2026-12-03) |
|---|---|---|
| 단위 `cargo test -p oaos-company` | 판정 계획(기본·premium+대체·DB 대체·미승인·상한·sensitive·모델 불일치·거부 경로), 재시도 조건, 공급자 URL(https·루프백만), 사용량(JSON·스트림 중계 바이트 동일), 게이트웨이 URL·관리 키 | 통과 |
| `bootstrap/tests/company-c20-smoke.sh` | 가짜 공급자 2개(키 없는 정액 standard, 키·단가 있는 사용량 premium). 과금: 승인 없이·본인 승인으로는 모델 행이 생기지 않음, 다른 관리자 승인 후 생성. 인증 6종(공급자 호출 0). 기본 경로(키·`X-OAOS-*` 미전달), 모델 불일치 4종, G13 SKIP → DB 대체, G13 선택 → premium(회사 키, 0.03 USD 기록), sensitive 거부, 503·429 → 대체(실패+대체 사용량 행), 스트림 중계·`include_usage`·0.06 USD, 승인자 제거·상한 도달 → 대체, 대체 없는 공급자 장애 502, 감사에 프롬프트·키 없음, 토큰 폐기 즉시 401. 플러그인 `llm_request` → 실제 `/route`(소켓) → 머리글 → 게이트웨이 → 공급자, 실패 시 거부 자리표시. 프로필 공급자 설정·키·변경 감지·복구. C20 단계 두 구현 | 통과 |

## 14. OAuth 콜백·Slack 이벤트 (ADR 0001 R5, company-design O3, R3-e, 2026-12-03)

ADR 0001 §3.7. 선택 연동(G11·G12)의 수신 쪽이고, C11·C13·C14 read-back이 세는 `integration/external_roundtrip` 감사 행의 **기록 주체**다. 마이그레이션 028(`oaos-applied-with: 11`): `oauth_states`·`slack_events`, `runtime_oauth_*`·`runtime_slack_*` 정의자(`db-definers.sql`이 `runtime_*` 전체를 `oaos_company_definer`로). 실서비스 왕복은 V3(이 호스트에 없음) — 시험은 로컬 가짜 공급자로 한다.

### 14.1 OAuth 위임 (`GET /company/oauth/start`, `GET /company/oauth/callback`)

1. **시작**: 콘솔 세션(없으면 로그인 303) → `provider`는 `google_workspace`|`microsoft_365`(아니면 400) → 구성원 세션으로 읽은 조직 앱(선택·활성, 아니면 409)의 redirect URI가 정확히 `OAOS_COMPANY_HTTPS_ORIGIN` + `/company/oauth/callback`(아니면 409) → OAuth 설정(아래, 없으면 503) → 32바이트 nonce → `runtime_oauth_begin(세션 토큰 SHA-256, 공급자, nonce SHA-256)`(살아 있는 세션의 활성 구성원만, 10분, 구성원당 살아 있는 상태 5개까지 — 넘으면 429) → state = `nonce.만료.공급자코드.HMAC`(콘솔 비밀로 `oauth-state|nonce|만료|공급자|세션 해시`) → 303 동의 URL(`response_type=code`, `client_id`, `redirect_uri`, 앱의 읽기 전용 범위 + Google `openid email`·Microsoft `offline_access User.Read`, `state`, PKCE `code_challenge`(S256; verifier = base64url(HMAC(콘솔 비밀, `oauth-pkce|nonce`)) — 저장 없음), Google `access_type=offline&prompt=consent`, Microsoft `response_mode=query`).
2. **콜백**: 세션 쿠키가 없으면(세션 쿠키가 `SameSite=Strict`라 공급자의 교차 사이트 리디렉트에는 실리지 않는다) 같은 URL + `resume=1`로 가는 200 중계 페이지(`Refresh` 머리글·링크) — 같은 사이트 이동에는 쿠키가 실린다. `resume=1`에도 없으면 로그인 303. 세션이 있으면 state HMAC·세션 결속·만료(≤10분) 확인(400) → `runtime_oauth_consume`(같은 세션·공급자, 미사용, 미만료; 거부돼도 소비 — 400) → `error` 파라미터면 `oauth_failed/consent_denied` 400 → 코드 교환(`grant_type=authorization_code`, client 자격, PKCE verifier) → **사용자 정보 왕복**(새 접근 토큰으로 Google `userinfo`의 `sub`·`hd`, Microsoft Graph `/me`의 `id`) → Google은 `hd` = 앱 workspace(아니면 403 `workspace_mismatch`) → `{access_token, refresh_token, expires_at, scope, token_type}`을 현재 Vault 키로 (조직, **이 구성원**, 공급자, `oauth_delegation`) 결속 봉투로 → 구성원 세션에서 이 공급자의 이전 위임·자격 회수 → `store_personal_secret` → `bind_delegation`(앱 범위만; 같은 subject가 다른 구성원에 묶여 있으면 `duplicate` → 새 자격 회수, 409) → `integration/external_roundtrip`(allow, `oauth_callback`, 메타데이터: 공급자·subject SHA-256 앞 16자·범위 수·refresh 유무) → 303 `/company/console`. 실패는 `integration/oauth_failed`(deny, 분류) 감사와 안내 페이지(토큰·코드·비밀 없음).
3. **설정**(Company `.env` = 콘솔 유닛 `EnvironmentFile`): `GOOGLE_WORKSPACE_CLIENT_ID|SECRET`, `MICROSOFT_365_CLIENT_ID|SECRET`(C13·C14가 쓰는 이름), 끝점 기본값은 Google `accounts.google.com/o/oauth2/v2/auth`·`oauth2.googleapis.com/token`·`openidconnect.googleapis.com/v1/userinfo`, Microsoft `login.microsoftonline.com/<앱 tenant>/oauth2/v2.0/authorize|token`·`graph.microsoft.com/v1.0/me`. 덮어쓰기 `OAOS_COMPANY_OAUTH_<GOOGLE_WORKSPACE|MICROSOFT_365>_<AUTHORIZE|TOKEN|USERINFO>_URL`은 `https://` 또는 루프백 `http://`만. 리디렉트 끔, 15초. Vault 키는 같은 `.env`의 `OAOS_COMPANY_VAULT_KEY_*`. Microsoft의 테넌트 결속은 테넌트 전용 끝점(단일 테넌트 앱 등록)에 기댄다 — `/me`에는 테넌트가 없다(제안: `id_token`의 `tid` 확인, V3에서).

### 14.2 Slack 이벤트 (`POST /company/slack/events`)

- 폼 POST 공통 순서(Origin·Content-Type) 전에 분기한다(Slack은 JSON을 보낸다). 본문 1 B~1 MiB → `X-Slack-Signature` = `v0=` HMAC-SHA256(`SLACK_SIGNING_SECRET`, `v0:<시각>:<원본 본문>`), 시각 차 ≤ 300초(아니면 401, 비밀 없음 503) — 파싱·저장 전.
- `url_verification` → `{"challenge": …}`. `event_callback` → `runtime_slack_event(조직 slug, team_id, event_id, event.user, event.type)`: event_id 중복이면(전달 실패 상태 제외) 200 `duplicate`, 조직이 Slack을 선택하고 그 team의 활성 앱이 있고 보낸 사람의 활성 Slack 계정·활성 구성원·활성 비서가 있으면 `routed` + `integration/external_roundtrip`(allow, `slack_event`, 구성원) — 아니면 `denied` + `integration/slack_event_denied`(이유), 둘 다 200(재시도 안 시킴). 그 밖 형식 400, DB 실패 503(기록 없음 → Slack 재시도).
- 전달(선택): `OAOS_COMPANY_SLACK_FORWARD_URL`(루프백 `http://`만, `{profile}` = 구성원의 살아 있는 C19 프로필 — Hermes 다중 프로필 게이트웨이의 `/p/<profile>/webhooks/<route>`)로 `{"oaos": {actor, profile, event_id, team_id}, "slack": <event>}`, Hermes 웹훅 플랫폼의 generic V2 서명(`X-Webhook-Timestamp`, `X-Webhook-Signature-V2` = HMAC-SHA256(`OAOS_COMPANY_SLACK_FORWARD_SECRET`, `<시각>.<본문>`), `X-Request-ID` = event_id — Hermes `gateway/platforms/webhook.py`에서 확인). 2xx면 `forwarded`·200, 아니면 `forward_failed`·503(Slack 재시도가 다시 처리된다). 템플릿에 `{profile}`이 있는데 구성원 프로필이 없으면 `forward_failed`·200(재시도로 나아지지 않음).
- 감사·응답에 메시지 본문은 없다(이벤트 종류만).

### 14.3 프로필 동기화의 갱신 (R3 연결)

`profile sync`가 내보낼 수 없는(남은 수명 60초 미만) 접근 토큰을 만나면, 봉투에 refresh 토큰이 있고 §14.1 설정이 있을 때 `grant_type=refresh_token`으로 새 접근 토큰을 받아 같은 결속으로 다시 봉인해 `rotate_personal_secret`(세대 +1) 후 내보낸다. refresh 토큰은 Vault에만 있다(공급자가 새 refresh 토큰을 주지 않으면 이전 것을 유지). `profile check`(read-back)는 갱신하지 않는다.

### 14.4 시험

| 시험 | 내용 | 결과(2026-12-03) |
|---|---|---|
| 단위 `cargo test -p oaos-company` | state 서명·세션 결속·만료·공급자 바꿔치기·형식, PKCE, 끝점 검사·설정, 토큰 응답(refresh 유지·만료 상한), Slack 서명·300초 창, 전달 URL(루프백·프로필), Hermes V2 서명 | 통과 |
| `editions/company/readback/integration-runtime-readback.sql` | 실행 역할 직접 접근 없음·정의자 소유, OAuth 상태 시작 규칙(세션·선택·종류·5개 제한)·소비(다른 세션·재사용·공급자·미지), Slack 라우팅·중복·미등록·다른 workspace·잘못된 ID·전달 실패 재시도·감사 | 스모크에서 통과 |
| `bootstrap/tests/company-oauth-slack-smoke.sh` | 028·정의자 5개, SQL 계약과 회귀(실행 역할 SELECT 부여 시 실패). 가짜 공급자(PKCE 검사, 코드 1회, 사용자 정보)·가짜 Hermes 웹훅(V2 서명 검사): 세션 없음·미선택·잘못된 종류, 동의 URL 파라미터, 상태 해시 저장, 다른 세션·변조·만료·재사용 거부, SameSite 중계, 실제 교환·왕복·위임·C13 증거, 감사·출력에 토큰·코드 없음, Python `vault`로 구성원 1 결속만 열림, 다른 도메인·이미 묶인 subject·취소 거부와 감사, 짧은 토큰 재동의 → `profile sync`가 갱신·회전·프로필에 새 토큰만, Slack url_verification·서명·시각·무서명, 라우팅·프로필 경로·V2 서명·본문, 중복, 미등록·다른 workspace, 전달 실패 503 → 재시도 전달, 프로필 없는 구성원, C11 증거, 감사에 메시지 없음 | 통과 |
