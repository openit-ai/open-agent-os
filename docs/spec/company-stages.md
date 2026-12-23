<!-- SPDX-License-Identifier: BUSL-1.1 -->
<!-- Company edition: see LICENSE-COMPANY at the repository root. -->
# Company 단계·검증 명세 — 설치기 C01~C20·read-back·증거 (ADR 0003 R3-d, ADR 0001 R3·R4)

- 상태: 구현(R3-d, 2026-12-03). C19(ADR 0001 R3 구성원 프로필)는 §4.3·§5.2, C20(R4 LLM 게이트웨이)은 §4.4·§5.3(R3-e, 2026-12-03). 1부(PR #74)는 명세·감사·C18 연결, 2부는 Rust 구현(`oaos-company install|verify|evidence|migrate schema`, §9). Shell 구현(`editions/company/install.sh`, `editions/company/stages/*.sh`, `editions/company/lib/{company,stage,migrate}.sh`, `bootstrap/verify/company-verify.sh`, `editions/company/verify/*.sh`, `editions/company/lib/evidence.py`)이 이 표의 기준 구현이고, R4까지 대체 경로로 남는다.
- 관련: [ADR 0003](../adr/0003-rust-language-transition.md) §2.1·§3 R3·§4, [ADR 0001](../adr/0001-company-runtime-governance.md) §6, [Company 계획](../company-plan.md), [Company 설계](../company-design.md), [Vault 명세](company-vault.md), [서비스 명세](company-service.md) §11, [`oaos` CLI 명세](oaos-cli.md) §1(상태)·§7(종료 코드).

## 1. 명령·종료 코드

| 명령 | 옵션 | 종료 코드 |
|---|---|---|
| `bash editions/company/install.sh` | `--stage cNN`(한 번만, `c01`~`c20`) · `--dry-run` · `--status` · `--help` | 0 선택 단계 적용(`applied`, 검증 완료 아님) · 3 선행 조건·게이트 차단(`blocked`) · 1 오류(`failed`) 또는 사용법. **2는 쓰지 않는다** |
| `bash bootstrap/verify/company-verify.sh` | `--phase cNN --read-back`(둘 다 필수) · `--help` | 0 통과 · 1 실패 · 2 MANUAL(사람 대기: 안전 재부팅, 실제 관리자 로그인, 외부 왕복, 인계 증거, C18 토큰·실사용, C19 두 구성원의 실사용, C20 라우팅된 실제 호출) · 3 BLOCKED(선행 조건) — PR #62에서 통일 |
| `bash editions/company/lib/migrate.sh` | `[--check] [--through N]` | 0 적용·이미 적용 · 3 대기(`--check`) 또는 DB·도구 없음 · 1 체크섬·이력 오류 |
| `python3 editions/company/lib/evidence.py` | `PHASE CODE STARTED FINISHED STDOUT_FILE` | 0 경로 출력 · 2 인자 오류 |

- 사용법 오류(알 수 없는 옵션, `--stage` 두 번, 범위 밖 이름, `--stage` 없는 적용, `--read-back` 없는 검증)는 사용법을 stderr에 쓰고 1. `--help`는 stdout에 쓰고 0. `HOME`이 없으면 `HOME is required.` 후 1(`--help`는 `HOME` 없이도 0).
- 상태 파일이 JSON이 아니면 설치기 `Company state file is invalid JSON; preserve and repair it before retrying.`, 검증기 `Company state file is invalid JSON.` ERROR 후 1.
- 설치기 `--status`는 상태를 바꾸지 않고 `PHASE STATUS VERIFIED_AT` 표(`%-6s %-10s %s`, `verified`만 시각, 나머지 `-`)를 출력하고 0.
- 설치기 `--dry-run`은 로그 파일 없이 §4의 단계 계획 문장 하나를 출력하고 0(상태·시스템 무변경). `c01`은 전용 문장이 없어 `Stage c01 plan only; no changes made.`(감사 A2).

## 2. 상태·로그

- 상태 파일: `~/.oaos-install/company-state.json`(`OAOS_STATE_FILE`), 판(`OAOS_STATE_EDITION`) `company`, 단계 목록(`OAOS_STAGES`) `c01 … c20`. 형식·병합 규칙은 `oaos-cli.md` C-01~C-07(`bootstrap/lib/common.sh` `stage_mark`, Rust `crates/oaos-shared/src/state.rs`) 그대로다. 단계 이름 문법은 `[a-z]+` 또는 `c01`~`c20`(#74에서 `c17`→`c18`, R3-e에서 `c19`·`c20`: 공용 Shell `stage_done`·`stage_mark`, `evidence.py`, 두 Rust 구현의 상태 코드가 같은 공유 크레이트 `oaos-shared`를 쓴다). `stage_done`은 `cNN`이면 `verified`만 완료다.
- 설치기 결과 기록: 단계 함수 0 → 현재 `verified`가 아니면 `applied`(§4 메모 1), 3 → `blocked`(단계가 정한 메모 또는 메모 2), 그 밖 → `failed`(메모 3)·종료 1. 그 뒤 상태 표를 출력한다. 단계 안의 `die`(ERROR 줄)는 기록·표 없이 바로 1(감사 A3).
- 로그: `~/.oaos/logs/company-YYYYMMDD.log`(`OAOS_LOG_NAME=company`, 0600, 지역 날짜), 줄 형식 `YYYY-MM-DDTHH:MM:SS±hhmm [LEVEL] 문장`, `redact_shell` 패턴으로 가림. INFO는 stdout, WARN·ERROR는 stderr. `--dry-run`·`OAOS_NO_LOG_FILE=1`이면 파일 없이 화면만.
- 비밀 값은 인수·stdout·로그·상태·증거에 넣지 않는다. EnvironmentFile 값은 `env-key.py`의 표준입력으로만 쓴다.

## 3. 공용 게이트·마이그레이션

### 3.1 C02 E 호스트 사전 점검 (`company_c02_preflight`, 모두 `C02 BLOCKED: …` 후 3)

순서대로: Linux → `/etc/os-release` 읽기 → Ubuntu 20.04/22.04/24.04/26.04 → root 아님 → `OAOS_COMPANY_USER` = `id -un` → `getent passwd` 홈 = `HOME` → `OAOS_COMPANY_E_ID` `^E-[A-Za-z0-9_-]+$` → C01 verified → `PGDATABASE` 단순 식별자 → `PGHOST` 루프백 → `PGUSER` 단순 식별자(또는 없음) → HTTPS origin → 백업·키 백업·롤백·vhost 경로(`company_valid_path`) → 존재·쓰기·vhost 파일 → 세 디렉터리 서로 다름 → 세 디렉터리 0700 → 명령(`systemctl loginctl nginx openssl pg_dump pg_restore runuser python3 ss curl`) → `systemctl --user show-environment` → `run_root true` → `ss -ltn`(5432·6379·8765 공개 바인딩 금지) → `hermes-gateway.service` 없는 계정 → certbot 타이머(apt·snap) enabled+active → `openssl x509 -checkend 2592000`(인증서 30일) → `/proc/sys/kernel/random/boot_id`.

### 3.2 단계 준비 (`company_stage_ready PHASE DEP…`, 라벨 `C03`… 또는 `Integration`, `<라벨> BLOCKED: …` 후 3)

1. 의존 단계 모두 `verified` — 아니면 `<C01, C02 and C03> must be verified on E.`
2. `deployment.conf`(0600, 본인 소유, 정확히 10개 키, 중복 금지)를 읽어 환경에 올리고 `OAOS_COMPANY_DB_OWNER`(기본 `oaos_company_owner`) — 아니면 `C02 E deployment settings are invalid.`
3. §3.1 → `PGHOSTADDR=127.0.0.1`, `PGCONNECT_TIMEOUT`(기본 5)
4. `psql pg_dump sha256sum python3` — `PostgreSQL tools and Python are required.`
5. `SELECT 1` — `E database connection failed.` / `E database did not answer.`
6. 실행 역할이 RLS 우회 불가 — `database role check failed.` / `database role bypasses RLS.`
7. 작업 역할(`db-jobs.sql`, 유지보수 계정)과 0600 libpq 파일(`db-jobs.py ensure`) — `database job roles or their password file could not be prepared.`

### 3.3 단계 마이그레이션 (`company_stage_migrate PHASE THROUGH`)

`migrate.sh --check --through N`: 0 → `<라벨> migration checksum confirmed; no database change needed.`(무변경), 3 → 유지보수 소켓 확인(`local PostgreSQL backup socket or port is invalid.` 3) → `ROLLBACK_DIR/<phase>-<UTC>.XXXXXX`(0700)에 유지보수 계정 `pg_dump --format=custom`(0600, 비면 `E database backup failed or is empty.` 3) → `migrate.sh --through N`(실패 1), 그 밖 → `<라벨> migration history or checksum is invalid.` 1.

### 3.4 `migrate.sh`

- 파일 `NNN_*.sql`, 버전 엄격 증가. 첫 5줄의 `-- oaos-applied-with: N`이 있으면 보정(amendment, N<버전), 없으면 기준. 기준은 보정보다 앞서야 한다.
- 쓰기 실행은 별도 연결에서 `pg_advisory_lock(hashtext('oaos-company-migrate'))`(대기 `OAOS_COMPANY_MIGRATE_LOCK_TIMEOUT`, 기본 300초), `--check`는 잠그지 않는다.
- 기준: `through` 이하만. 기록 체크섬이 같으면 `Migration N checksum matches; skipped.`, 다르면 ERROR 1. 없으면 단조 증가 확인 후 대기(`--check` 3) 또는 적용(`--single-transaction`, 소유자 경로는 `SET ROLE owner` + 기록 + 실행 역할 권한). 마지막에 이력 `MAX:COUNT` 일치.
- 보정: 기준 버전이 `through` 이하일 때만. 소유자(`OAOS_COMPANY_DB_OWNER`) 없으면 `pending for the phase installer` INFO만.
- 소유자 경로 첫 적용 전 `db-roles.sql`(실행 역할 ≠ 소유자), 끝에 정의자 함수 이전(`db-definers.sql`), `--check`는 이전 대기를 3으로 보고.

## 4. 설치 단계 표

| 단계 | 의존(verified) | `--through` | 하는 일·외부 호출 | 메모(applied / blocked / failed) |
|---|---|---|---|---|
| c01 | Project `stack=done`, `verify=verified|done`(`state.json`, 판 범위 또는 평면) | 1 | 대기면 `OAOS_COMPANY_ROLLBACK_DIR`(0700) 덤프 → `migrate.sh --through 1`(실행 역할) | Migration checksum confirmed; read-back pending / Database prerequisite unavailable / Migration failed; inspect database safely. 세부: `Project installation state is missing`, `Project stack or verification is pending`, `Pre-migration backup directory is missing`, `Pre-migration E database backup failed` |
| c02 | c01 | — | §3.1 → 롤백 스냅숏(DB 덤프·vhost·.env·상태·유닛·health·backup·instance-id·boot-id·deployment.conf) → `.env`·`instance-id`·`deployment.conf`(다르면 3) → `health.py`·`backup.sh` → `oaos-company.service`·`oaos-company-backup.{service,timer}`(경화) → `systemctl --user daemon-reload/enable --now` → linger → `nginx-paths.py` vhost → `nginx -t`·`systemctl reload nginx`(실패 시 원복) → `curl --resolve host:443:127.0.0.1 …/company/health` = `ok` → 인증서·certbot → `initial-boot-id` | C02 deployment resources applied; E read-back pending / C02 prerequisite or safety gate pending / C02 deployment failed; inspect rollback snapshot |
| c03 | c01 c02 | 2 | §3.2·§3.3 | C03 migration checksum confirmed; E mapping read-back pending / … |
| c04 | c01–c03 | 3 | §3.2·§3.3 | … |
| c05 | c01–c04 | 4 | §3.2, AES-GCM(`oaos-company vault` 또는 Python `cryptography`), `.env` 필수, §3.3, 적용 시 `vault ensure-key` + 키 백업 `KEY_BACKUP_DIR/c05-<UTC>.XXXXXX/company.env`, 무변경 시 `vault check-key` | … vault … |
| c06 | c01–c05 | 6 | §3.2·§3.3 | … |
| c07 | c01–c06 | 8 | §3.2·§3.3 | … |
| c08 | c01–c06 | 9 | §3.2·§3.3 | … |
| c09 | c01 c02 c03 c07 | 10 | 포트(`OAOS_COMPANY_CONSOLE_PORT`, 1024~65535) → §3.3 → `console.py` 설치 → ExecStart(`oaos-company serve --stage c09` 또는 Python) → 유닛 → `daemon-reload`·`enable`·`restart` → enabled·active | … |
| c10 | c02 c03 c09 | 11 | HTTPS origin·조직 slug → `.env` 0600 → Project API 값(환경 또는 `.env`, 검증) → §3.3(적용 시 `.env`·유닛 스냅숏) → 콘솔 비밀·Project API·slug·origin을 `env-key.py`로 → 앱 파일 → ExecStart(`oaos-company serve` 또는 Python) → 유닛·restart → `curl http://127.0.0.1:8765/company/health` = `ok` → `console.conf`(G10 링크) | … |
| c11–c14 | §4.1 | 7 | §4.1 | `<cNN> applied; E integration read-back pending` / `… prerequisite, selection or E host gate pending` / `… adapter configuration failed; inspect E backup and schema` |
| c15 | c10, c11–c14 verified 또는 SKIP | 7 | Slack 준비(§3.2) → 관리자 → §3.3 → 공급자마다 선택 여부·활성 앱(선택)·활성 자격 없음(SKIP)·`.env` 키 제거 | … |
| c16 | c01–c05 c07 | 8 | 관리자 → §3.3 → G13 상태(환경 또는 DB) → 기본 모델·경로 → SKIP 또는 선택(정액·사용량: 서로 다른 관리자 두 명의 C07 승인) → 작업 경로 → 공급자 키 | … |
| c17 | c01 c02 c10 c15, c16 verified 또는 SKIP | 12 | §3.2(의존 없음) → `pg_restore createdb dropdb` → 관리자 → §3.3 → 보존 타이머 설치·1회 실행 → 선택 연동 왕복 확인(`OAOS_COMPANY_C17_ROUNDTRIP`) → 서비스·백업 타이머 → boot-id → 검증 백업 재사용 또는 새 백업·기록 → 복구 드릴(스크래치 DB 복원·이력 비교·키 백업 `vault check-backup`·C04/C07/C08 read-back·RTO 14400초) → 인계 기록 | … |
| **c18** | c07 c10 | 11 | §4.2 | C18 governance migrations and API socket confirmed; profile tokens and E read-back pending / C18 prerequisite, console binary, host or database gate pending / C18 migration or governance service check failed; inspect E backup and schema |
| **c20** | c19, c16 verified 또는 SKIP | 11 | §4.4 | C20 LLM gateway running and member profiles pointed at it; E read-back pending / C20 prerequisite, console binary, Hermes CLI, provider URL, host or database gate pending / C20 LLM gateway unit or profile provider update failed; inspect the unit and profiles |
| **c19** | c05 c10 c18 | 11 | §4.3 | C19 member profiles provisioned and sync timer enabled; E read-back pending / C19 prerequisite, console binary, Hermes CLI, host or database gate pending / C19 migration, profile provisioning or sync failed; inspect E backup, profiles and schema |

(…는 `install.sh` `company_phase_notes`의 원문. 표에 다 옮기지 않은 문장은 그 함수가 정본이다.)

### 4.1 C11~C14 선택 연동 (`adapters.sh`)

공급자 c11 `slack`, c12 `notion`, c13 `google_workspace`, c14 `microsoft_365`. 의존: Slack c01–c07, Notion c01–c08, GWS·M365 c01–c06. 관리자 문맥(유지보수 경로로 단일 조직의 가장 오래된 활성 관리자) → §3.3(7) → 상태(`OAOS_COMPANY_<P>_STATE` 또는 DB, 기본 `skip`) → `skip`: `set_integration_state(…,'skip','not_selected')` → 선택: 작업공간 ID, (GWS·M365) HTTPS 리디렉트·읽기 전용 범위, (M365) 테넌트 → `set_integration_state(selected)`(`conflict`면 3) → `configure_integration_app` → 키를 `env-key.py`로 `.env`에(없으면 3).

read-back의 외부 왕복 행(`integration`/`external_roundtrip`, 공급자별)은 R5(ADR 0001, 2026-12-03)부터 콘솔이 쓴다: C11은 `/company/slack/events`가 서명 확인·구성원 라우팅 뒤, C13·C14는 `/company/oauth/callback`이 코드 교환·사용자 정보 왕복 뒤([서비스 명세 §14](company-service.md)). 단계 표·검증 표 자체는 바뀌지 않았다.

### 4.2 C18 런타임 거버넌스 (새 단계)

1. §3.2 `company_stage_ready c18 c07 c10`.
2. 관리자 문맥 — 없으면 `C18 BLOCKED: a single organization with an active G10 administrator is required.` 3.
3. 콘솔 유닛이 `ExecStart=$HOME/.local/lib/oaos-company/oaos-company serve`이고 그 사본이 실행 가능하며 `help`에 `oaos-company governance issue`가 있어야 한다(거버넌스 API는 바이너리에만 있다) — 아니면 `C18 BLOCKED: the C10 console unit must run a verified oaos-company serve (the governance API); rerun C10 with the binary.` 3.
4. §3.3 `c18 11`: 025·026은 `oaos-applied-with: 11` 보정이라 C10 이후 모든 단계가 이미 적용했을 수 있다. 대기면 스냅숏 후 적용.
5. 소켓 `~/.config/oaos-company/governance.sock`이 이 계정 소유 0600 소켓이 아니면 `systemctl --user restart oaos-company.service`(실패 1) 후 0.1초 간격 최대 50회 확인.
6. `is-active` = `active`(아니면 `C18 console service is not active.` 1), 소켓 확인(아니면 `C18 governance socket is missing or not a 0600 socket of this account.` 1).
7. 안내 INFO 4줄: 토큰 발급 명령(`oaos-company governance issue <ENV> --profile NAME [--member PROJECT_USER_ID] --out HERMES_HOME/oaos-governance.token`, 토큰은 0600 파일로만), 플러그인 `install.sh --enable HERMES_HOME`, 실제 비서 읽기·쓰기 대기·다른 관리자 승인·1회 실행 후 read-back. 토큰은 설치기가 만들지 않는다(프로필·구성원 결속은 운영자가 정한다, ADR 0001 §6).

### 4.3 C19 구성원 프로필 (새 단계, ADR 0001 R3)

1. §3.2 `company_stage_ready c19 c05 c10 c18`(C05 Vault, C10 콘솔, C18 거버넌스 API).
2. 관리자 문맥 — 없으면 `C19 BLOCKED: a single organization with an active G10 administrator is required.` 3.
3. C10이 복사한 바이너리 `~/.local/lib/oaos-company/oaos-company`가 실행 가능하고 `help`에 `oaos-company profile provision`이 있어야 한다 — 아니면 `C19 BLOCKED: the console binary must provide oaos-company profile; rerun C10 with the current binary.` 3.
4. Hermes CLI(`OAOS_COMPANY_HERMES_BIN`, 기본 `hermes`를 `command -v`로 찾은 절대 경로)와 Hermes 홈(`OAOS_COMPANY_HERMES_HOME`, 기본 `~/.hermes`) 디렉터리 — 아니면 `C19 BLOCKED: the Hermes CLI and its home (OAOS_COMPANY_HERMES_BIN, OAOS_COMPANY_HERMES_HOME) are required on this account.` 3.
5. §3.3 `c19 11`: 027은 `oaos-applied-with: 11` 보정이다.
6. 플러그인 원본이 `SHA256SUMS`와 같을 때만 `install.sh`·`plugin.yaml`·`__init__.py`·`SHA256SUMS`를 `~/.local/lib/oaos-company/plugins/oaos-governance`(0700, 파일 0600, `install.sh` 0700)로 복사하고 복사본을 다시 확인 — 실패 `C19 pinned oaos-governance plugin copy failed.` 1.
7. 단일 조직의 활성 구성원(`created_at`, `id` 순)마다 `oaos-company profile provision ENV --member <Project 사용자 ID>`(환경: 위 플러그인 경로·Hermes 절대 경로·홈) — 실패 `C19 member profile provisioning failed.` 1. 표준출력은 버린다(토큰은 원래 출력하지 않는다).
8. `oaos-company-profile-sync.service`(oneshot, `EnvironmentFile`, `Environment=` 플러그인·Hermes 경로, `ExecStart=<바이너리> profile sync <ENV>`, `UMask=0077`, 작업 유닛 경화 + `ReadWritePaths=<Hermes 홈>`)·`.timer`(`OnBootSec=1min`, `OnUnitActiveSec=5min`) → `daemon-reload` → `enable --now` → enabled·active — 실패 `C19 profile sync timer could not be installed.` 1.
9. INFO 2줄: 프로필 수와 내용, 그리고 이 계정에서 Hermes 다중 프로필 게이트웨이를 `hermes-gateway.service`가 아닌 이름으로 실행하라는 안내(C02 사전 점검이 그 유닛 이름을 Company 계정에서 거부한다 — §8 A9).

### 4.4 C20 LLM 게이트웨이 (새 단계, ADR 0001 R4)

1. C19 verified이고 C16 verified 또는 SKIP — 아니면 `C20 BLOCKED: C19 must be verified and C16 verified or SKIP on E.` 3. 이어서 §3.2 `company_stage_ready c20`(의존 목록 없음 — C17과 같은 방식).
2. 관리자 문맥(3) → 콘솔 바이너리 `help`에 정확히 `  oaos-company llm-gateway` 줄(3) → Hermes CLI·홈(§4.3-4, 3) → `OAOS_COMPANY_LLM_GATEWAY_PORT`(기본 8766)가 1024~65535(3).
3. §3.3 `c20 11`(새 마이그레이션은 없다; 대기 보정이 있으면 적용).
4. 조직의 활성 모델 공급자마다 `.env`에 `OAOS_COMPANY_LLM_<PROVIDER>_BASE_URL=`(값 있음) — 아니면 `C20 BLOCKED: every routed provider needs OAOS_COMPANY_LLM_<PROVIDER>_BASE_URL in the Company EnvironmentFile.` 3.
5. `env-key.py`로 `OAOS_COMPANY_LLM_GATEWAY_PORT`·`OAOS_COMPANY_LLM_GATEWAY_URL`(`http://127.0.0.1:<포트>/v1`) — 실패 `C20 gateway settings could not be written.` 1.
6. `oaos-company-llm.service`(simple, `EnvironmentFile`, `ExecStart=<바이너리> llm-gateway`, `Restart=on-failure`, `UMask=0077`, 작업 유닛 경화) → `daemon-reload`·`enable`·`restart`(실패 `C20 LLM gateway unit could not be started.` 1) → health를 0.1초 간격 최대 50회 → active이고 health = `{"status":"ok"}`(아니면 `C20 LLM gateway is not answering on loopback.` 1).
7. 플러그인 고정 복사(§4.3-6, 실패 1) → 활성 구성원마다 `profile provision`(이제 게이트웨이 공급자 설정 포함, 실패 `C20 member profile provider update failed.` 1).
8. INFO 2줄(포트·프로필 수, 실제 호출 후 read-back).

## 5. 검증 표

모든 DB 검증(C03~C20)의 공통 앞부분: 의존 verified(아니면 `… read-back needs … verified on E.` 3) → 해당 단계 `applied|verified`(C11~C14·C16은 `SKIP`도; 아니면 `… has not been applied.` 3) → `deployment.conf`(3) → `PGHOST` 루프백(3) → `psql`(3) → `SELECT 1`(3) → RLS 우회 불가(3) → `migrate.sh --check --through N`(대기 3, 오류 1). 표의 행 라벨·폭은 원문 그대로다.

| 단계 | `--through` | 행(폭) | 요약·종료 | MANUAL | 기록 |
|---|---|---|---|---|---|
| c01 | 1 | `# CHECK RESULT EVIDENCE` 머리 + 7행(`%-3s %-24s %-7s %s`): 체크섬, 카탈로그(11:3:5), read-back 표식 5개(`organization_isolation`…`rolled_back`, 019 적용 시 `member_write_boundary` 포함) | `PASS=n FAIL=m` · 실패 1 | — | verified `C01 DB read-back passed; fixture transaction rolled back` |
| c02 | — | `CHECK RESULT` 머리 + 12행(`%-27s`) + 재부팅 뒤 2행 | 실패 `MANUAL=1`과 1, 같은 부팅 `Safe reboot and recovery MANUAL` 2 | 안전 재부팅 | verified … |
| c03 | 2 | 6행(`%-28s`), 런타임 경계 실패·SQL 실패는 그 한 행 FAIL | `PASS=6` | — | verified |
| c04 | 3 | 5행 | `PASS=5` | — | verified |
| c05 | 4 | `vault check-key`(실패 3) 뒤 8행, SQL·`vault check-usage` 실패는 한 행 FAIL | `PASS=8` | — | verified |
| c06 | 6 | 7행 | `PASS=7` | — | verified |
| c07 | 8 | 런타임 경계 → SQL → 10행 | `PASS=10` | — | verified |
| c08 | 9 | 11행 | `PASS=11` | — | verified |
| c09 | 10 | 서비스 active → health(`OAOS_COMPANY_CONSOLE_PORT`) → 3행 PASS + 표식 5행(`%-32s`) | `PASS=n FAIL=m` | — | verified |
| c10 | 11 | `.env`·비밀·origin·시험 스위치·`console.conf`·앱 파일·ExecStart(바이너리 또는 Python)·서비스·루프백 health·HTTPS 링크(`--resolve`)·G10 상태(유지보수 경로)·런타임 경계 → 3행 PASS(`%-30s`) | G10 미완: 계약 SQL(유지보수 경로, `-v runtime/owner`) PASS → `Real admin login and G10 done MANUAL`·`applied` 기록·2 / 완료: 계약 흔적 파일·로그인·구성원 2명 → `PASS=6` | 실제 관리자 로그인 | applied(MANUAL) / verified |
| c11–c14 | 7 | 키·`.env` 0600 → 1행 + 표식 4행(`%-28s`) → SKIP: 키 없음 + `External round-trip SKIP`(`PASS=6 … SKIP=1`, 0) / 선택: 키 + 왕복 감사 행 | 왕복 없음 2 | 외부 왕복 | SKIP `not_selected: …` / verified |
| c15 | 7 | 공급자 4개 선택·앱·SKIP 자격 확인 → 5행 | `PASS=5` | — | verified |
| c16 | 8 | 선택이면 키 존재 → `.env` 0600 → SQL(`-v org -v admin`) → 7행 → SKIP: premium 없음 + `G13 premium routing SKIP` / 선택: `Task premium routing` | `PASS=7 … SKIP=1` 0 / `PASS=8` | — | SKIP / verified |
| c17 | 12 | 인계 상태 없음·미완 → `Persisted handover evidence MANUAL` 2 → boot-id → 검증 백업·파일·`pg_restore --list` → 복구 드릴(RTO) → 선택 연동 왕복(없으면 MANUAL 2) → 서비스·백업 타이머 → 일일 백업 24시간 → 보존 타이머·48시간 정리 → 작업·정의자 역할 → 유닛 경화 → SQL → 12행(`%-30s`) | `PASS=n … SKIP=0|1` | 인계 증거, 외부 왕복 | verified |
| **c18** | 11 | §5.1 | §5.1 | 토큰, 실제 비서 실행 | §5.1 |
| **c19** | 11 | §5.2 | §5.2 | 두 구성원의 실제 비서 실행 | §5.2 |
| **c20** | 11 | §5.3 | §5.3 | 라우팅된 실제 LLM 호출 | §5.3 |

### 5.1 C18 read-back (새 단계)

앞부분은 공통(의존 c07·c10, `psql`과 `curl` 필요) + 관리자 문맥(3). 행(`%-30s`):

1. `Migration SHA-256/11 + 025-026` — `--check --through 11`(소유자 경로라 보정 025·026 포함) 통과 후 `schema_migrations`의 25·26 두 행.
2. `Runtime role boundary` — `company_db_runtime_boundary`(C03·C07·C10·C17과 같은 질의).
3. `Governance SQL contract` — `c18-readback.sql`을 실행 역할로(합성 고정값, 롤백).
4. `Console unit on oaos-company` — §4.2-3 + `is-active`.
5. `Unix socket 0600 and health` — 0600 소켓 + `curl --unix-socket … /company/api/v1/health` = `{"status":"ok"}`.
6. `No TCP governance route` — `http://127.0.0.1:8765/company/api/v1/health` = 404.

하나라도 FAIL이면 `Summary: PASS=n FAIL=m MANUAL=0 SKIP=0`, 1. 이어서 유지보수 경로 읽기(수만): 활성 토큰 수 → 0이면 `Profile token issued MANUAL`, `PASS=6 … MANUAL=1`, 2. 활성 토큰 중 `last_used_at` 있는 수와 `tool.%` 승인 중 요청자와 다른 관리자가 결정하고 소비된(`consumed`) 수 → 어느 쪽이든 0이면 `Real assistant approval run MANUAL`, 2. 모두 있으면 `PASS=8`, verified `C18 E governance read-back passed: socket API, SQL contract, profile token and an approved assistant run`. MANUAL은 상태를 바꾸지 않는다.

플러그인 `install.sh --check HERMES_HOME`은 프로필 위치를 E 설정이 모르므로 read-back 행이 아니다. 실제 비서 실행(토큰 사용 + 승인 소비)이 플러그인 설치의 증거다.

### 5.2 C19 read-back (새 단계)

앞부분은 공통(의존 c05·c10·c18) + 관리자 문맥(3). 행(`%-30s`):

1. `Migration SHA-256/11 + 027` — `schema_migrations`의 27 한 행.
2. `Runtime role boundary` — `company_db_runtime_boundary`.
3. `Profile SQL contract` — `c19-readback.sql`을 실행 역할로(합성 고정값, 롤백): 실행 역할의 쓰기 권한 없음·정의자 소유, 구성원당 하나·이름당 한 구성원, 다른 구성원의 Vault 행 읽기·봉투 가져오기 거부, 구성원 결속 토큰의 다른 ACTOR 거부, 정지 시 프로필·토큰·자격 즉시 회수, 명시 회수, 감사.
4. `Profile sync timer` — 동기화 유닛의 `ExecStart`·`ProtectSystem=strict` + 타이머 enabled·active.
5. `Profile files and routes` — `oaos-company profile check ENV`(§[서비스 명세 12.4](company-service.md)) 종료 0.

하나라도 FAIL이면 `Summary: PASS=n FAIL=m MANUAL=0 SKIP=0`, 1. 이어서 유지보수 경로 읽기(수만): 활성 구성원의 살아 있는 프로필 수와, 그 프로필의 구성원 결속 토큰이 요청에 응답한(`last_used_at`) 구성원 수 → 둘 중 하나라도 2 미만이면 `Two member assistants used MANUAL`, `PASS=5 … MANUAL=1`, 2. 모두 2 이상이면 `PASS=6`, verified `C19 E member profile read-back passed: SQL contract, profile files, routes, sync timer and two members using their own assistants`.

### 5.3 C20 read-back (새 단계)

앞부분은 공통(C19 verified + C16 verified 또는 SKIP, `psql`과 `curl`) + 관리자 문맥(3). 행(`%-30s`):

1. `Runtime role boundary`.
2. `LLM gateway unit` — 바이너리 명령 + 유닛 `ExecStart`·`ProtectSystem=strict` + active.
3. `Gateway health on loopback` — `http://127.0.0.1:<포트>/health` = `{"status":"ok"}`.
4. `No call without a token` — 토큰 없는 `POST /v1/chat/completions` = 401.
5. `Profiles use the gateway` — `.env`의 `OAOS_COMPANY_LLM_GATEWAY_URL`이 포트와 같고 `profile check`(§5.2-5, 게이트웨이 공급자·키 확인 포함) 통과.
6. `Usage billing approved` — 조직의 활성 사용량 과금 모델마다 `billing_approval_id`가 소비된 `llm.billing.usage` 승인이고 승인자가 요청자와 다르며 모델의 `billing_approved_by`와 같고 상한이 양수(유지보수 경로, 어긋난 수 0).

FAIL이 있으면 1. 이어서 유지보수 경로로 `routing/llm_gateway` 허용 감사 행(구성원 있음) 수 → 0이면 `Routed assistant LLM call MANUAL`, `PASS=6 … MANUAL=1`, 2. 있으면 `PASS=7`, verified `C20 E LLM gateway read-back passed: loopback unit, token refusal, profiles on the gateway, billing boundary and a routed assistant call`.

## 6. 증거 JSON (`evidence.py`)

검증기는 단계 함수의 stdout을 임시 파일에 받아 그대로 출력한 뒤(`set -e` 부분 셸), `evidence.py PHASE CODE STARTED FINISHED FILE`로 `~/.oaos-install/evidence/company-<phase>-<UTC>.json`(디렉터리 0700, 파일 0600, `O_EXCL|O_NOFOLLOW`, 같은 초면 `-2`, `-3`…)을 쓰고 `Evidence: <경로>`를 INFO로 남긴다. 쓰기 실패는 WARN `Read-back evidence JSON could not be written.`만, 종료 코드는 그대로다.

- 내용: `schema` `oaos-company-evidence/1`, `phase`, `environment`(`deployment.conf`의 `OAOS_COMPANY_E_ID` 또는 환경, `^E-[A-Za-z0-9_-]{1,64}$`, 아니면 `unknown`), `started_at`, `finished_at`, `verify.command`(`bash bootstrap/verify/company-verify.sh --phase P --read-back`)·`exit_code`, `checks`(행 정규식 `^(?:\d+\s+)?(?P<name>\S.*?)\s+(?P<status>PASS|FAIL|MANUAL|SKIP)(?:\s+(?P<detail>.*))?$`, `CHECK `·`Summary` 줄 제외, 이름 공백 정규화), `summary`, `manual`(`owner_role` `E operator`), `rollback`(`OAOS_COMPANY_ROLLBACK_DIR`의 `<phase>-<UTC>.<x>` 중 가장 큰 이름), `final_state`(상태 파일의 평면 `stages`, 감사 A1), `stdout.redacted`·`stdout.sha256`.
- 가림: `.env`와 `db-jobs.pgpass`의 비밀 이름 값, 비밀 이름 환경 변수 값(6자 이상) — 긴 것부터, 같은 길이는 코드 포인트 순(감사 A6, 이 PR에서 고침) — 다음 정규식 5개.
- 직렬화: `json.dump(ensure_ascii=False, indent=1, sort_keys=True)` + 줄바꿈. 파일 읽기는 Python 텍스트 모드(UTF-8 `errors="replace"`, 보편 줄바꿈 — `\r\n`·`\r` → `\n`). 줄 나누기는 `str.splitlines()`, 다듬기는 `str.strip()`.
- Rust 구현은 같은 입력에서 바이트가 같은 파일을 쓴다(파일 이름의 시각만 다름, §10 차분).

## 7. 외부 호출 (두 구현이 같아야 하는 것)

`psql`(`-X -q -A -t -v ON_ERROR_STOP=1 -c …`/`-f …`, 세션 문맥 `set_config` 두 줄, `__OAOS__` 표식), `runuser -u postgres -- env -u … psql|pg_dump|pg_restore|createdb|dropdb --host=<소켓> --port=<포트> …`(`sudo -n` 또는 root), `pg_dump`·`pg_restore --list`, `systemctl --user …`·`systemctl is-enabled|is-active certbot.timer`·`systemctl reload nginx`, `loginctl`, `nginx -t`, `openssl x509 -checkend 2592000 -noout -in …`, `ss -ltn`, `curl`(`--noproxy '*'`, `--resolve`, `--unix-socket`), `getent passwd`, `id -un`, `stat`, `sha256sum`, `find`, `python3`(`env-key.py`·`db-jobs.py`·`nginx-paths.py`·`vault.py`), `oaos-company vault …`. SQL 파일(`migrations/*.sql`, `readback/*.sql`, `db-*.sql`)은 SQL 그대로 `psql -f`로 실행하고 체크섬은 파일의 SHA-256이다.

## 8. 감사 — 옛 구현의 결함과 기대값 (2026-12-03, 직접 확인)

| ID | 내용 | 근거 | 처리 |
|---|---|---|---|
| A1 | `evidence.py final_state`와 `install.sh show_table`의 검증 시각이 판(edition) 확인 없이 평면 `.stages`를 읽는다. `company-state.json`은 Company만 쓰므로 실제 영향은 없지만 `common.sh`의 "판을 넘어 읽지 않는다" 규칙과 다르다 | `evidence.py` `final_state`, `install.sh` `show_table` | 바이트 호환을 위해 두 구현 모두 그대로 둔다(제안: R4에서 판 범위 읽기) |
| A2 | `--dry-run --stage c01`에 전용 계획 문장이 없다 | `install.sh` `company_phase_plan` 기본 가지 | 그대로(문장 추가는 별도 PR) |
| A3 | 단계 안 `die`(예: C01 롤백 스냅숏 생성 실패)는 `failed`를 기록하지 않고 상태 표도 없이 1로 끝난다 | `c01.sh`, `install.sh` | 두 구현 같게 유지, 문서화 |
| A4 | C17 드릴 증거 JSON과 `c17_record_recovery` SQL 리터럴에 키 백업 파일 이름이 이스케이프 없이 들어간다. 0700 키 백업 디렉터리에 `'`·`"`가 든 `company-env-*` 파일이 있으면 SQL·JSON이 깨진다(계정 소유 디렉터리라 외부 주입 경로는 없음) | `c17.sh` `company_c17_restore_drill` | 그대로(SQL 동일성 유지), 제안: 이름 검증 |
| A5 | C16 read-back은 활성 premium 모델 중 가장 오래된 공급자의 키만 확인한다(공급자 둘 이상이면 나머지 키 누락을 못 본다) | `c16-verify.sh` | 그대로, 제안 |
| A6 | `evidence.py`가 같은 길이의 비밀 값을 `set` 순서로 치환해 출력이 프로세스(해시 무작위화)마다 달라질 수 있다 | `evidence.py` `secret_values` | **이 PR에서 고침**: 길이 내림차순 + 코드 포인트 순 |
| A7 | 단계 이름 문법이 `c01`~`c17`에 고정돼 C18을 기록할 수 없었다 | `common.sh` `stage_done`·`stage_mark`, `evidence.py` `main`, `state.rs` `is_company_stage` | **이 PR에서 고침**(`c18`까지) |
| A8 | `install.sh show_table`·`c17-verify.sh`의 `$(...)` 안 heredoc은 macOS Bash 3.2가 해석하지 못한다. Company는 Ubuntu 전용이라 실행 영향은 없다 | 두 파일 | 그대로, 새 Shell에는 쓰지 않는다 |
| A9 | C02 사전 점검(모든 단계의 §3.2)이 Company 계정에 `hermes-gateway.service`가 있으면 차단한다("Company account must be separate from the gateway account"). 그런데 거버넌스 소켓은 Company 계정 소유 0600이라 플러그인을 쓰는 Hermes 게이트웨이는 Company 계정에서 돌아야 한다(R2 README). 그 게이트웨이를 Hermes 기본 유닛 이름으로 설치하면 이후 모든 단계가 막힌다 | `c02.sh` `company_c02_preflight`, ADR 0001 §3.1 | R3-e에서 발견. C02는 그대로 두고(Project 게이트웨이 계정 분리 규칙), C19 안내와 명세가 다른 유닛 이름(`oaos-company-hermes.service` 등)을 요구한다. 게이트웨이 유닛 자동화는 남은 일([서비스 명세 §12.6](company-service.md)) |
| E2 | 시험 기대값 변경(R3-e): 단계 수 18→19→20·도움말 `c01 through c20`, "잘못된 단계" 예시 `c19`→`c20`→`c21`(`company-c02-smoke.sh`·`company-stages-diff.sh`·`state.rs`). C19·C20이 유효해져서 바꿨다 | 스모크·차분·단위 시험 | 반영 |
| E1 | 시험 기대값 변경: `company-smoke.sh`의 단계 수 17→18·도움말 `c01 through c18`, `company-c02-smoke.sh`의 "잘못된 단계" 예시 `c18`→`c19`. 단언을 약하게 한 것이 아니라 C18이 유효해져서 바꿨다 | 두 스모크 | 반영 |

## 9. Rust 구현 (R3-d 2부)

| 옛 구현 | Rust (`crates/oaos-company/src/phase/`) |
|---|---|
| `install.sh` + `stages/*.sh` + `lib/{company,stage}.sh` | `oaos-company install --stage cNN [--dry-run] [--status] [--help]` (`install.rs`·`stages.rs`·`common.rs`, 계획·메모 문장은 `text.rs`) |
| `company-verify.sh` + `verify/*.sh` | `oaos-company verify --phase cNN --read-back [--help]` (`verify.rs`) |
| `lib/migrate.sh` | `oaos-company migrate schema [--check] [--through N]` (`schema.rs`, 같은 잠금 연결·소유자 경로·정의자 이전) |
| `lib/evidence.py` | `oaos-company evidence PHASE CODE STARTED FINISHED FILE`, 검증기는 같은 코드를 프로세스 안에서 부른다 (`evidence.rs`) |

- **위임**: `editions/company/lib/delegate.sh`의 `company_delegate`가 세 진입점(`install.sh`·`company-verify.sh`·`migrate.sh`) 맨 앞에서, 검증된 `oaos-company`(`oaos_company_bin_for`: `OAOS_COMPANY_BIN` 또는 잠금 파일의 릴리스)의 `help`에 `install --stage`·`verify --phase`·`migrate schema`가 있으면 `OAOS_REPO_ROOT`를 넘겨 `exec`한다(`oaos_install_delegate`와 같은 방식). `OAOS_COMPANY_SHELL=1`이면 Shell. `--dry-run`·`--status`·`--help`는 내려받지 않는다. 바이너리는 저장소의 SQL·read-back·앱 파일을 `OAOS_REPO_ROOT`(없으면 현재 디렉터리 위쪽)에서 읽는다.
- **실행 환경**: Shell의 `export`는 바이너리 안의 덮어쓰기 표(overlay)로 옮겨 모든 자식 프로세스에 전달한다(`unsafe_code` 금지라 프로세스 환경은 바꾸지 않는다). `>/dev/null 2>&1`, `$(...)`, read-back 하위 셸의 표준출력 수집(증거 JSON 입력), `bash migrate.sh`/`bash install.sh` 자식 실행(그 안의 `die`는 종료 코드 1, export는 호출자에 남지 않음)을 같은 의미로 구현했다. 로그 줄·가림(`oaos-shared::secrets`)·로그 파일은 `common.sh log_line`과 같다.
- **외부 호출로 남긴 것**(Shell과 같은 인수): `psql`·`pg_dump`·`pg_restore`·`createdb`·`dropdb`·`runuser`·`sudo -n`·`systemctl`·`loginctl`·`nginx`·`openssl`·`curl`·`ss`·`getent`·`uname`·`id -un`·`date`(스모크가 `date +%s`를 모의한다)·`cp`(루트 경로)·`python3`(`env-key.py`·`db-jobs.py`·`nginx-paths.py`, Python `cryptography` 확인)·`oaos-company vault`·Python `vault.py`(대체 경로).
- **프로세스 안으로 옮긴 것**(결과 동일): `sha256sum`·`stat`·`find`·`cmp`·`install`·`mktemp`·`chmod`·`tr`·`sed`·`grep`·`awk` 파싱, `jq`/Python 상태 읽기·쓰기(`oaos-shared::state`), 인라인 Python(`.env` 키 제거, 왕복 JSON, C17 백업 경과 시간, C10 콘솔 비밀 생성).
- **의도한 차이**: `oaos-company help`와 `id -un` 결과를 한 번만 읽어 둔다(Shell은 부를 때마다 실행). 같은 결과·같은 외부 호출 순서의 범위에서 호출 횟수만 줄었다.
- **남는 Python·Shell 도우미**(R4에서 정리): `app/env-key.py`, `app/db-jobs.py`, `app/nginx-paths.py`, `app/health.py`, `app/backup.sh`, `app/maintenance.sh`, `app/vault.py`·Python 콘솔(대체 경로), 그리고 이 표의 Shell·`evidence.py` 자체.

## 10. 시험

| 시험 | 내용 |
|---|---|
| `cargo test -p oaos-shared` | 상태 문법 `c01`~`c20`, `c21`·`c00` 거부, `stage_done` |
| `bootstrap/tests/company-smoke.sh`·`company-c02-smoke.sh` | 20단계 상태 표·도움말, `c21` 거부(E1·E2) |
| `bootstrap/tests/company-c20-smoke.sh`(`pg_virtualenv`, 바이너리 필요) | 게이트웨이 경로 전부([서비스 명세 §13.4](company-service.md)) + C20 설치·read-back 두 구현(의존·공급자 URL 게이트, 적용·유닛, MANUAL `PASS=6`, 실제 호출 뒤 `PASS=7`·verified, 승인 없는 사용량 모델 FAIL, 게이트웨이 중지 시 FAIL·설치 `failed`, 증거 JSON) |
| `bootstrap/tests/company-c19-smoke.sh`(`pg_virtualenv`, 바이너리 필요) | 027 소유자 경로·정의자 6개, `c19-readback.sql`과 회귀 두 가지(실행 역할 쓰기 권한, 정지 트리거 제거), `profile provision|sync|check|revoke|list`(모의 Hermes CLI), 교차 사용 거부(API·멀티플렉스 범위의 플러그인), 만료·장수명 토큰·심은 자격, 정지·회수, C19 설치·read-back 두 구현(의존·바이너리·Hermes 게이트, 적용·타이머, MANUAL, 실사용 뒤 `PASS=6`·verified, 심은 자격 FAIL, 프로비저닝 실패 `failed`, 증거 JSON) |
| `bootstrap/tests/company-governance-smoke.sh` §8 | C18 설치(의존 게이트·`blocked`, 바이너리 게이트, 적용·재시작 없음·안내), read-back(토큰 없음 MANUAL·`PASS=6`, 미사용 토큰 MANUAL, 실제 API 호출 후 `PASS=8`·verified, 토큰 미출력), 소켓 없음(read-back 1·두 행 FAIL, 설치 재시작 후 1·`failed`), 증거 JSON |
| 기존 Company·Project·Personal 스모크 | 그대로 통과(상태 코드 변경 영향 확인) |
| Company 스모크 전부, 바이너리 경로(`SMOKE_OAOS_COMPANY_BIN`) | 모든 스모크가 `OAOS_COMPANY_BIN`을 내보내 `install.sh`·`company-verify.sh`·`migrate.sh`가 `oaos-company`로 위임된다. CI는 호출 기록으로 `install --stage`·`verify --phase`·`migrate schema` 실행을 확인한다 |
| `bootstrap/tests/company-stages-diff.sh`(`pg_virtualenv`, 바이너리 필요) | 같은 시나리오 42단계(도움말·상태·계획·사용법 오류·C01~C08·C11·C16 적용과 read-back·게이트 차단·C13/C16 잘못된 선택·C15/C17/C18 게이트·C19·C20 계획·`migrate --check`)를 Shell과 Rust로 각각 새 DB·새 역할·같은 HOME에서 실행해 표준출력·표준오류·종료 코드·상태 파일·증거 JSON·외부 호출(인수 순서까지)을 시각·임의 이름·UUID 정규화 후 비교, 끝에 마이그레이션 이력·객체 소유자·스냅숏 비교. 이어서 `evidence.py`와 `oaos-company evidence`가 같은 입력(CRLF·유니코드·제어 문자·같은 길이 비밀 값·롤백 참조)에서 **바이트가 같은** 파일을 쓰는지 확인 |
| `cargo test -p oaos-company` | 증거 직렬화(`indent=1`·`sort_keys`·`ensure_ascii=False`), 행·가림, 같은 길이 비밀 값 순서, 계획·메모 문장이 `install.sh`와 같음 |
