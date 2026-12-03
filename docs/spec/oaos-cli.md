# 기능 명세 — 공용 도구와 verify 판정 (`oaos` CLI 이전 대상)

- 근거: [ADR 0003](../adr/0003-rust-language-transition.md) R2(공용 도구·verify 판정을 Rust CLI `oaos`로, 종료 코드 통일), `docs/architecture.md` §2.3~§2.6·§3, `docs/personal-cross-platform.md` §1~§3
- 대상(현재 구현): `bootstrap/lib/common.sh`·`platform.sh`·`secret.sh`·`mail.sh`, `bootstrap/bin/oaos-secret-set`, `bootstrap/verify/personal-verify.sh`·`project-verify.sh`, `bootstrap/verify/company-verify.sh`(판정·종료 코드만)
- 기준 커밋: `fdf23ce`(R1 브랜치). 줄 번호는 이 커밋 기준이다
- 제외: 각 에디션 설치 단계의 본문(`editions/*/install.sh`의 `do_*`), Company 단계별 read-back SQL, 포털(`docs/spec/project-portal.md`)
- 상태 표기: **구현** = 동작함 · **결함** = 직접 확인한 오동작·불일치 · **시험** = 스모크가 직접 검사함 · **간접** = 다른 시험을 거쳐서만 실행됨 · **공백** = 검사하지 않음 · **추측** = 확인하지 못한 추정
- OS 표기: L = Ubuntu(Linux) · M = macOS(Apple Silicon) · W = Windows 11 Git Bash

## 1. 설치 상태 파일(체크포인트)

| ID | 동작 | 근거 | 구현 | 시험 |
|---|---|---|---|---|
| C-01 | 경로는 `~/.oaos-install/state.json`(`OAOS_STATE_FILE`로 변경 가능). Company는 `~/.oaos-install/company-state.json` | `common.sh:5`, `company-verify.sh:36` | 구현 | 시험(`platform-smoke.sh:323-345`) |
| C-02 | 형식: `{edition, updated_at, editions:{<edition>:{updated_at, stages}}, stages}`. 최상위 `stages`는 마지막에 쓴 에디션의 사본이다. 읽을 때는 `edition`이 자기 것일 때만 최상위 `stages`를 쓰고, 아니면 `editions[<edition>].stages`를 쓴다. 쓸 때는 최상위 사본을 먼저 이전 에디션 칸에 접어 넣는다 | `common.sh:60-98, 146-154` | 구현 | 시험(`platform-smoke.sh:339`) |
| C-03 | 단계 값: `pending`·`done`·`applied`·`verified`·`SKIP`·`blocked`·`failed`. `stage_done`은 `c01`~`c19`이면 `verified`, 나머지는 `done`일 때만 참이다 | `common.sh:100-105, 130` | 구현 | 시험(`platform-smoke.sh:323-331`) |
| C-04 | 쓰기 검증: 에디션 이름 `[a-z]+`, 선언된 단계(`OAOS_STAGES`)만 허용, 드라이런 중 쓰기 금지, Personal 필수 단계는 `SKIP` 금지, `SKIP`에는 사유가 필요하다 | `common.sh:123-137` | 구현 | 시험(`platform-smoke.sh:329-330`) |
| C-05 | 원자적 쓰기: 같은 디렉터리에 임시 파일 → 600(W는 ACL) → 내용 작성 → `mv`. W는 이동 뒤 보호를 다시 읽는다 | `common.sh:138-188` | 구현 | 간접. `oaos state mark`는 임시 파일·fsync·rename으로 쓰고 실패하면 임시 파일만 지운다(단위 시험은 정상 경로) |
| C-06 | 병합 로직을 `jq` 판과 Python 판 두 벌로 구현한다. `jq`가 있으면 `jq`를 쓴다 | `common.sh:145-183` | 구현(+`oaos state`, 2026-12-01) | 시험(`state-diff.sh`: `jq`·Python·`oaos` 세 판을 같은 무작위 기록 640건으로 대조, CI) |
| C-07 | `state_valid`: JSON이 아니면 실패. 판정할 도구(검증된 `oaos`·`jq`·Python)가 하나도 없으면 **3**(판정 불가) | `common.sh` | 수정(2026-12-01): 이전에는 0(유효)을 돌려줬다 | 시험(`state-diff.sh`) |

## 2. 로그와 마스킹

| ID | 동작 | 근거 | 구현 | 시험 |
|---|---|---|---|---|
| C-10 | 로그 파일 `~/.oaos/logs/<OAOS_LOG_NAME>-YYYYMMDD.log`(기본 `install`, Company는 `company`), 600. W는 ACL로 보호하고, 실패하면 BLOCKED(3). 드라이런이거나 `OAOS_NO_LOG_FILE=1`이면 화면에만 쓴다 | `common.sh:6, 18-33`, `company-verify.sh:8` | 구현 | **공백**: 로그 파일 권한·드라이런 분기를 직접 검사하지 않는다 |
| C-11 | 모든 로그 줄을 마스킹한다: `sk-`·`ghp_`·`nous_`·`AIza`·`xoxb-`·`AKIA`·`vck_` 접두 토큰, Telegram 봇 토큰 형식, `Bearer …`, `key/token/secret/password = 값` | `common.sh:8-16` | 구현 | 간접(Company 스모크 `company-smoke.sh`·`company-c05-smoke.sh`·`company-c10-smoke.sh`) |
| C-12 | verify의 비밀값 탐지 패턴은 C-11과 "맞춰 둔다"고 주석으로만 약속한다. 같은 목록이 `common.sh`, `personal-verify.sh:176-181`, `project-verify.sh`의 탐지 코드, 하네스·config 검사(`personal-verify.sh:160, 214`)에 따로 있다 | `common.sh:9`, `personal-verify.sh:168` | 구현 | **공백**: 목록끼리 같은지 검사하지 않는다. 한쪽만 고치면 어긋난다 |
| C-13 | `info`·`warn`·`die`: `die`는 ERROR 줄을 남기고 종료 코드 1로 끝낸다 | `common.sh:34-36` | 구현 | 간접 |

## 3. 비밀값과 Hermes `.env`

| ID | 동작 | 근거 | 구현 | 시험 |
|---|---|---|---|---|
| C-20 | 키 이름은 `^[A-Z][A-Z0-9_]*$` | `secret.sh:47` | 구현 | 시험(`platform-smoke.sh:318`) |
| C-21 | 입력: 터미널이면 stderr에 안내하고 화면에 보이지 않게 읽는다(`read -rs`). 아니면 표준입력 전체를 읽고 끝의 줄바꿈 하나(`\n`, `\r`)만 뗀다. 빈 값과 줄바꿈이 남은 값은 거부한다. 값은 명령행 인자로 받지 않는다 | `secret.sh:76-94`, 설계 §2.3-2 | 구현 | 표준입력 경로 시험(`platform-smoke.sh:316-317`). 터미널 숨김 입력은 **공백**(자동 시험 어려움) |
| C-22 | 공백·`#`·따옴표가 있는 값은 큰따옴표로 감싸고 `\`와 `"`를 이스케이프한다. `oaos_env_get`이 같은 규칙으로 되돌린다 | `secret.sh:95-98, 139-142` | 구현(왕복 7가지 직접 확인: 역슬래시·따옴표 조합 모두 일치) | 공백 있는 값 1건만 시험(`platform-smoke.sh:311`). 역슬래시·따옴표 왕복은 **공백** |
| C-23 | 같은 키의 첫 줄을 바꾸고 뒤의 중복 줄은 지운다. 없으면 끝에 붙인다. 줄 판정은 `export KEY=`, 소문자 키, `KEY = 값`(등호 앞뒤 공백)도 같은 키로 본다 | `secret.sh:49-52, 100-113` | 구현 | 간접 |
| C-24 | 쓰기는 `platform_atomic_write`(C-47) → `platform_secret_check`(C-46)로 보호 상태를 다시 읽는다. 실패하면 3. 드라이런이면 쓰지 않고 0 | `secret.sh:115-126` | 구현 | 시험(`platform-smoke.sh:208-220, 311-321`) |
| C-25 | 값은 인자·로그·상태 파일·표준출력에 나가지 않는다. 안내 문구에는 키 이름만 쓴다 | `secret.sh:17, 126` | 구현 | 시험(`platform-smoke.sh:311-315`) |
| C-26 | `oaos_env_get KEY`: 값을 읽어 따옴표를 푼다 | `secret.sh:129-150` | **기준 확정·포털 수정(2026-11-29)**: 정답은 Hermes가 쓰는 python-dotenv 1.2.2 규칙(같은 키는 **마지막 줄**, `override=True`)이다. 포털 Python·Rust는 첫 줄을 읽던 결함을 고쳐 공용 `crates/oaos-env`(Rust)·`server.py`(Python) 파서로 맞췄다. Shell `oaos_env_get`·`oaos_secret_present`는 검증된 `oaos` 바이너리가 있으면 `oaos env get`을 쓰고(2026-11-30), 없으면 Shell 판독기를 쓴다(중복 키는 맞지만 주석·`${VAR}` 확장은 다름) | 시험(`env-parser-diff.sh`: 포털·oaos-env·Shell 판독 29건) |
| C-27 | 읽는 쪽마다 줄 문법이 다르다 | `secret.sh:51`, `editions/project/portal/server.py`(`read_env`) | **기준 확정·포털 수정(2026-11-29)**: Hermes(python-dotenv)는 `KEY = 값`을 읽고, `export `·소문자 키·`'따옴표 키'`를 받으며, 따옴표 없는 값의 ` #주석`을 떼고, 모든 값에서 `${NAME}`·`${NAME:-기본값}`을 확장하고, 문법이 틀린 줄(`A="x" junk`, `=x`)은 통째로 버린다(Hermes 로더로 실측). 포털·`oaos env`·Shell(바이너리 경로)은 이 규칙으로 맞췄다 | 시험(차등 623건) |
| C-28 | `oaos_secret_present KEY`: 공백·따옴표를 뺀 값이 비어 있지 않으면 참. 아무것도 출력하지 않는다 | `secret.sh:54-67` | 구현 | 시험(`platform-smoke.sh`) |
| C-29 | `oaos_gate_value KEY`(비밀 아닌 게이트 값): `.env`에 있으면 그 값, 없으면 같은 이름의 환경 변수를 읽어 `.env`에 저장한다 | `secret.sh:152-162` | 구현 | **공백**(직접) |
| C-30 | `oaos_secret_value KEY`(비밀 게이트 값): `.env`만 읽는다. 같은 이름의 환경 변수가 있으면 경고하고 무시한다(명령행에서 왔을 가능성) | `secret.sh:164-171`, 설계 §2.3-2 | 구현 | **공백**(직접) |
| C-31 | `oaos_env_put KEY VALUE`(비밀 아닌 값): 표준입력으로 넘겨 저장하고, 값이 같으면 건너뛴다. 드라이런이면 하지 않는다 | `secret.sh:173-177` | 구현 | **공백**(직접) |
| C-32 | 명령 `bootstrap/bin/oaos-secret-set KEY`: 인자 1개만, `--help`, `HOME` 필수, OS 판별 후 C-21~C-25. 종료 0 저장 · 1 잘못된 키·값 · 3 보호 실패 | `oaos-secret-set:1-28` | 구현 | 시험(`platform-smoke.sh:319`, `install-smoke.sh`, `personal-mail-smoke.sh`) |

## 4. 플랫폼 경계

| ID | 동작 | OS별 차이 | 근거 | 구현 | 시험 |
|---|---|---|---|---|---|
| C-40 | OS 판별: `uname -s`로 레인을 정하고 `OAOS_PLATFORM`을 내보낸다. `OAOS_TEST_PLATFORM`은 `OAOS_TEST_MODE=1`일 때만 받는다 | L `linux` · M `macos`(Apple Silicon만, 아니면 3) · W `windows-gitbash`(진짜 Bash만) · 그 밖 3 | `platform.sh:17-43` | 구현 | 시험(`platform-smoke.sh:52, 71`) |
| C-41 | CPU: `x86_64`·`arm64`만, 그 밖 3 | 공통 | `platform.sh:9-15` | 구현 | 간접 |
| C-42 | 공개 함수는 레인별 구현으로 넘긴다. 레인이 없으면 BLOCKED(3). Linux 구현은 레인이 맞는지 다시 확인한다 | 공통 | `platform.sh:669-708` | 구현 | 간접 |
| C-43 | 경로 표: `state`·`logs`·`backups`·`cache`·`wiki`·`relay`·`himalaya`·`scripts`·`bin` | W의 `himalaya`는 4(직접 설정 안내) | `platform.sh:71-85, 311-324, 422-436` | 구현 | 시험(`platform-smoke.sh`, `personal-mail-smoke.sh`) |
| C-44 | Hermes 홈 | L·M `HERMES_HOME` 또는 `~/.hermes` · W `HERMES_HOME` 또는 `%LOCALAPPDATA%\hermes`(POSIX 경로로 변환) | `platform.sh:69, 309, 413-420` | 구현 | 시험(`platform-smoke.sh`) |
| C-45 | 비밀 파일 보호 | L `chmod 600` · M `chmod 600` 후 다시 읽음 · W 상속 끊고 본인·SYSTEM·Administrators만 허용(`icacls`) 후 다시 읽음 | `platform.sh:169-173, 360-363, 468-476` | 구현 | 시험(`platform-smoke.sh:125, 208`) |
| C-46 | 비밀 파일 확인 | L 파일·소유자·600, 상위 디렉터리가 그룹·기타 쓰기 불가 · M 파일·600·소유 UID, 상위 디렉터리 실행 권한만 · W NTFS, 소유 SID, 보호된 ACL, 허용 SID만 | `platform.sh:174-183, 364-368, 477-499` | **결함**: M은 상위 디렉터리 쓰기 권한을 보지 않는다(L `platform.sh:181-182`와 다름). 상위 디렉터리를 남이 쓸 수 있으면 파일을 바꿔치기할 수 있다 | L 상위 디렉터리 시험(`platform-smoke.sh:302`). M 상위 디렉터리는 **공백** |
| C-47 | 원자적 쓰기(표준입력 → 파일) | L 실패 시 1, 이동 뒤 다시 읽지 않음 · M·W 이동 뒤 C-46으로 다시 읽고 실패 시 3 | `platform.sh:185-193, 547-554` | **결함(경미)**: 같은 실패의 종료 코드가 레인마다 다르다(L 1, M·W 3). 지금 호출하는 쪽(`secret.sh:115`)은 모두 3으로 바꿔 처리한다 | 시험(`platform-smoke.sh:284, 299-300`) |
| C-48 | SHA-256 | L `sha256sum` · M `shasum -a 256` · W `sha256sum` → `shasum` → `certutil` | `platform.sh:184, 369, 500-517` | 구현 | 시험(`platform-smoke.sh`) |
| C-49 | Python 찾기 | W `python3`·`python`·Hermes venv · 그 밖 `python3`. 없으면 3 | `platform.sh:269-292`, `common.sh:50-58` | 구현 | 시험(`platform-smoke.sh`) |
| C-50 | 경로 변환 | W만 `cygpath`. 없으면 3 | `platform.sh:259-267`, `common.sh:41-48` | 구현 | 간접 |
| C-51 | TCP 리스너 목록과 루프백 판정(`127.*`·`[::1]`·`::1`·`localhost`) | L `ss` · M `lsof` · W `netstat`. 도구가 없으면 3 | `platform.sh:643-667` | 구현 | 시험(`personal-verify-smoke.sh:152-159`) |
| C-52 | 게이트웨이 상태·등록·자동 시작 | L systemd user + linger · M launchd(진단만) · W 예약 작업 ONLOGON 또는 시작프로그램 | `platform.sh:195-230, 371-391, 519-545` | 구현 | 일부 시험(`platform-smoke.sh`), 상태 문구 판정은 간접 |
| C-53 | 게이트웨이 watchdog(OS 타이머) | L systemd user timer(5분) · M launchd agent(300초) · W 없음(확인 시 4) | `platform.sh:587-641` | 구현 | 시험(`personal-verify-smoke.sh:23, 132, 282`, `platform-smoke.sh:275`) |
| C-54 | 호스트 자원 읽기: 메모리·스왑·디스크·시간대 | L `/proc`·`df`·`timedatectl` · M `sysctl`·`df` · W PowerShell CIM·`df` | `platform.sh:116-119, 331-352, 447-460` | 구현 | 시험(모의, `platform-smoke.sh:137, 237`) |
| C-55 | 호스트 변경: 스왑 파일·절전 정책·시간대·패키지 설치 | L 실제 변경(`run_root`) · M·W 안내 또는 BLOCKED | `platform.sh:99-166, 353-358, 437-466` | 구현 | 드라이런만 시험(`platform-smoke.sh:284-295`). 스왑·패키지 실제 경로는 **공백** |
| C-56 | 모델 응답 확인: `hermes chat -q "Reply with exactly: OK"`, 30초, 응답에 `OK` | 공통(Python 사용) | `platform.sh:232-244, 555-568` | 구현 | 시험(모의, `personal-verify-smoke.sh`) |
| C-57 | verify 백업 정리: `hermes-verify-*.zip` 최신 2개만 남김 | 공통(Python 사용) | `platform.sh:246-257, 569-581` | 구현 | 시험(`platform-smoke.sh:364`) |
| C-58 | 관리자 권한 실행: 드라이런이면 기록만, root면 직접, `sudo -n`이 되면 그것으로, 아니면 3 | L 위주 | `common.sh:191-200` | 구현 | **공백**(직접) |
| C-59 | 저장소 출처 확인: origin이 공식 저장소(https·`git@`·`ssh://` 세 형식)면 0, `OAOS_ALLOW_FORK=1`이면 경고 후 0, 아니면 3 | 공통 | `common.sh:215-242`, 설계 §6 | 구현 | 시험(`install-smoke.sh:246-251`) |
| C-60 | 드라이런 계약: 바꾸는 함수는 `OAOS_DRY_RUN=1`이면 "Would …"만 기록하고 바꾸지 않는다 | 공통 | `platform.sh` 각 변경 함수 | 구현 | 시험(`platform-smoke.sh:67-71, 284-295`) |

## 5. 외부 확인

| ID | 동작 | 근거 | 구현 | 시험 |
|---|---|---|---|---|
| C-70 | Telegram `getMe`: 토큰을 인자로 넘기지 않고 curl 설정을 표준입력으로 준다. https만, 15초. 결과는 `valid`·`HTTP <코드>`·`rejected`·`network error` | `common.sh:244-254` | 구현 | 시험(`install-smoke.sh:217-229`) |
| C-71 | Telegram 허용 목록은 쉼표로 구분한 숫자 ID(공백 무시) | `common.sh:255-256` | 구현 | 시험(`install-smoke.sh`, G3) |
| C-72 | 메일 값 검사: 주소·호스트·앱 비밀번호 형식, Gmail 기본 호스트 | `mail.sh:18-29` | 구현. 주소 규칙이 포털과 다르다(포털은 `%` 허용·길이 제한, 여기는 없음). 같은 주소가 한쪽에서만 통과할 수 있다 | 간접(`personal-mail-smoke.sh`) |
| C-73 | 메일 로그인: 비밀번호는 Python 표준입력으로만. IMAP 993(TLS)·SMTP 587(STARTTLS), `OAOS_MAIL_TIMEOUT`(기본 15초). 결과 `login succeeded`·`login rejected`·`connection failed`. 평문 포트는 시험 모드에서만 | `mail.sh:31-68` | 구현 | 시험(`personal-mail-smoke.sh`) |
| C-74 | Himalaya: 1.x만 관리하고, 계정 확인은 30초 안에 목록 조회(출력은 버림) | `mail.sh:70-92` | 구현 | 시험(`personal-mail-smoke.sh:190-208`) |

## 6. verify 판정

| ID | 동작 | 근거 | 구현 | 시험 |
|---|---|---|---|---|
| C-80 | 점검마다 (이름, 결과 `PASS`·`FAIL`·`MANUAL`·`SKIP`, 근거)를 기록한다. 근거 문구에 비밀값을 넣지 않는다 | `personal-verify.sh:48-55`, `project-verify.sh:62-69` | 구현 | 시험(`personal-verify-smoke.sh:92-118`) |
| C-81 | `MANUAL`은 소유자가 `--confirm 항목`으로 확인했다고 기록할 때만 `PASS`("Owner confirmed: …")가 된다. 항목 목록은 에디션별로 고정이다(Personal 4개, Project 8개) | `personal-verify.sh:34-38, 52-55`, `project-verify.sh:19, 47-51` | 구현 | 시험(`personal-verify-smoke.sh:120-126`, `personal-mail-smoke.sh:206-207`) |
| C-82 | `--offline`: 밖으로 나가는 점검(모델·getMe·DNS·HTTPS·메일)은 `SKIP` | 같은 파일 | 구현 | 시험(`personal-mail-smoke.sh:161-162`) |
| C-83 | 판정: `FAIL`이 하나라도 있으면 1, 아니고 `MANUAL`이 있으면 2, 모두 `PASS`(`SKIP` 허용)면 0, 실행할 수 없으면(OS 판별·경로 실패) 3 | `personal-verify.sh:26-27, 407-409`, `project-verify.sh:39-40, 472-474` | 구현 | 시험(`personal-verify-smoke.sh:92-136`) |
| C-84 | `--json`: `{"checks":[{number, check, status, evidence}], "summary":{PASS, FAIL, MANUAL, SKIP}}`. Personal은 Python이 없으면 표로 바꾸고 stderr에 알린다. Project는 Python을 전제로 한다 | `personal-verify.sh:381-396`, `project-verify.sh:451-461` | 구현 | 시험(Personal) |
| C-85 | 표 출력과 "MANUAL pending" 안내 줄 | `personal-verify.sh:397-406` | 구현 | 간접 |
| C-86 | 판정 엔진(기록·확인·집계·JSON·종료 코드, 약 40줄)과 공통 점검(doctor·모델·비밀값 탐지 등)이 Personal과 Project 파일에 따로 복사돼 있다. Personal 점검 21개, Project는 `record` 호출 104곳 | `personal-verify.sh:48-55, 376-409`, `project-verify.sh:62-69, 445-474` | 구현 | **공백(구조)**: 두 사본이 같은지 검사하지 않는다 |
| C-87 | 설치기의 verify 결과 반영: 0 → `verified`, 2 → `applied`, 3 → `blocked`, 그 밖 → `failed`(1). 설치기 최종 종료 코드는 1 > 3 > 2 > 0 순서로 가장 심각한 값 | `editions/personal/install.sh:679-715`, `editions/project/install.sh:920-948` | 구현 | 시험(`install-smoke.sh`, `personal-verify-smoke.sh`) |
| C-88 | Company read-back: 단계별 검증 스크립트를 실행하고, 출력과 종료 코드로 증거 JSON(`~/.oaos-install/evidence/`)을 남긴다. 증거 쓰기 실패는 종료 코드를 바꾸지 않는다 | `company-verify.sh:58-78`, `editions/company/lib/evidence.py` | 구현 | 시험(Company 스모크) |

## 7. 종료 코드 현황과 통일 영향

통일안(ADR 0003 §4): `0 PASS/verified` · `1 FAIL/오류` · `2 MANUAL(사람 확인 대기)` · `3 BLOCKED(게이트·선행 조건 차단)`.

| 스크립트 | 0 | 1 | 2 | 3 | 그 밖 | 값을 읽는 쪽 | 통일 영향 |
|---|---|---|---|---|---|---|---|
| `editions/personal/install.sh` | 완료·verify PASS | 오류·verify FAIL | MANUAL 대기 | 차단 | — | 스킬 `oaos-bootstrap`(`SKILL.md` Phase 4, `references/verify-checklist.md`), `install-smoke.sh`, `personal-verify-smoke.sh` | 없음(이미 일치) |
| `editions/project/install.sh` | 같음 | 같음 | 같음 | 같음 | — | 스킬, `project-smoke.sh` | 없음 |
| `editions/company/install.sh` | 단계 적용 | 오류 | — | 차단 | — | Company 스모크, Company README | 없음(2를 쓰지 않음) |
| `personal-verify.sh`·`project-verify.sh` | 모두 PASS | FAIL | MANUAL | 실행 불가 | — | 설치기(C-87), 스킬, 스모크 | 없음. 3의 뜻("실행 불가")은 BLOCKED로 읽는다 |
| `company-verify.sh` | 통과 | 실패 | — | **선행 조건 차단 또는 사람 확인 대기** | — | `evidence.py`(종료 코드 기록), Company 스모크(이 스크립트 호출 46곳, 설치기·검증기를 합친 `== 3` 확인 74곳), Company README | **바뀜 → 반영(2026-12-02, §16)**: MANUAL 6곳(C02 안전 재부팅, C10 실제 관리자 로그인, C11~C14 외부 왕복, C17 인계 증거 2곳·외부 왕복 증거)은 2, 게이트 차단은 3 |
| `bootstrap/bin/oaos-secret-set` | 저장 | 잘못된 입력 | — | 보호 실패 | — | 설치기 게이트 안내, 스모크 | 없음 |
| 설치 단계 함수(내부) | 완료 | 실패 | — | 차단 | 4 = 선택 안 함(`SKIP`) | 설치기 루프(`install.sh:707-711`) | `oaos` CLI 밖으로 4를 내보내지 않는다(내부 전용으로 유지) |
| `platform_path himalaya`(W)·`platform_watchdog_check`(W) | — | — | — | 차단 | 4 = 이 레인에 없음 | verify, Personal 설치기 | 같음(내부 전용) |
| CI(`.github/workflows/*`) | — | — | — | — | — | 스모크를 실행만 함 | 직접 영향 없음 |

- 스킬 `oaos-bootstrap` `SKILL.md` Phase 4는 verify 종료 코드를 0·2·1만 설명하고 3(실행 불가)은 적지 않는다. 통일 때 함께 고친다.

## 8. 차이 감사 요약 (2026-11-29, `fdf23ce`)

- 명세 항목: 59개(C-01~C-88, 번호는 절마다 건너뜀).
- 결함 6건(직접 확인):
  1. C-26 `oaos_env_get`은 중복 키에서 마지막 줄, 포털은 첫 줄을 읽는다(재현함). → Hermes 기준은 마지막 줄. 포털 수정(2026-11-29)
  2. C-27 `KEY = 값`을 `oaos_env_get`만 읽고 포털은 읽지 않는다(재현함). → Hermes는 읽는다. 포털 수정(2026-11-29)
  3. C-46 macOS 비밀 파일 확인이 상위 디렉터리 쓰기 권한을 보지 않는다(코드 대조).
  4. C-47 원자적 쓰기 실패 종료 코드가 레인마다 다르다(L 1, M·W 3)(코드 대조).
  5. C-07 `jq`·Python이 모두 없으면 상태 파일 검사가 유효로 통과한다(코드 근거, 경미).
  6. 종료 코드: `company-verify.sh`가 "확인 대기"와 "차단"을 같은 3으로 낸다(§7).
- 불일치(결함 아님, 통합 대상): C-12 비밀값 패턴 목록 4벌, C-06 상태 파일 병합 2벌(`jq`·Python), C-72 메일 주소 규칙(포털과 다름), C-86 verify 판정 엔진 2벌.
- 시험 공백 17건: C-05(실패 시 원본 보존), C-06, C-10, C-12, C-21(터미널 입력), C-22(이스케이프 왕복), C-26, C-27, C-29, C-30, C-31, C-46(macOS 상위 디렉터리), C-55(실제 변경 경로), C-58, C-86, 그리고 Python 없는 환경의 C-07, 메일 주소 규칙 C-72(직접).

## 9. `oaos`로 옮길 것과 Shell에 남길 것

> **개정(2026-12-02, ADR 0003 §2.1)**: 아래 "Shell에 남김" 행은 R4까지 유지되는 **중간 상태**다. 최종적으로 설치 단계 본문·호스트 변경·게이트웨이 등록·W ACL도 `oaos`가 한다. 스모크 시험만 Shell로 남는다.

| 구분 | 대상 | 이유 |
|---|---|---|
| **Rust `oaos`로** | `.env` 읽기·쓰기·비밀값 입력(C-20~C-32) | 비밀값 경로다. 파서를 포털과 한 벌로 맞춰 C-26·C-27을 없앤다 |
| **Rust** | 상태 파일(C-01~C-07) | 형식 하나를 한 코드로 처리한다. `jq`·Python 두 판(C-06)과 C-07을 없앤다 |
| **Rust** | 마스킹·비밀값 탐지 패턴(C-11·C-12) | 패턴 목록을 한 곳에 둔다 |
| **Rust** | 파일 보호 확인·원자적 쓰기·SHA-256·경로·OS 판별·리스너 판정(C-40~C-51) | OS별 차이를 단위 시험으로 고정할 수 있다. C-46·C-47을 한 규칙으로 맞춘다 |
| **Rust** | verify 판정 엔진(C-80~C-85, C-88의 집계) | 두 사본(C-86)을 없애고 종료 코드를 한 곳에서 정한다 |
| **Rust** | Telegram·메일 확인(C-70~C-73) | 비밀값을 표준입력으로 받는 네트워크 확인이다. Python 의존을 줄인다 |
| **Shell에 남김** | 에디션 설치 단계 본문, 호스트 변경(C-55), 게이트웨이·watchdog 등록(C-52·C-53), `hermes`·`git`·`systemctl`·`apt` 호출 | 외부 명령을 차례로 부르는 일이다. 에이전트가 읽고 고치기 쉬운 형태로 둔다 |
| **Shell에 남김(당분간)** | W ACL 설정·확인(C-45·C-46의 W) | PowerShell·`icacls` 호출을 그대로 감싼다. Rust로 옮길지는 W 실기기 증거가 생긴 뒤 정한다 |
| **Shell에 남김** | 스모크 시험 | 이전 기간 동안 두 구현을 같은 시험으로 비교한다 |

## 10. 이전 순서 제안 (작은 단위부터)

각 단계는 포털(R1)과 같은 방식으로 한다: 명세 항목별 Rust 단위 시험을 먼저 쓰고, Shell 함수 이름은 그대로 둔 채 내부만 `oaos` 호출로 바꾸고, 기존 스모크를 통과시킨다.

| 순서 | 내용 | 해결하는 항목 |
|---|---|---|
| 0 | 바이너리 공급: 태그 릴리스에 대상별 `oaos`와 `SHA256SUMS`를 올리고, `bootstrap/lib`에 내려받기·체크섬 확인 도우미를 둔다. 체크섬이 맞지 않으면 멈춘다 | 이후 단계의 전제 |
| 1 | `oaos env get/present/put`, `oaos secret set`(표준입력·숨김 입력). 포털과 같은 `.env` 파서를 공용 크레이트로 뺀다 | C-20~C-32, 결함 1·2 |
| 2 | `oaos state get/mark/validate` | C-01~C-07, 결함 5 |
| 3 | `oaos redact`(표준입력 → 표준출력), `oaos scan-secrets PATH…` | C-11·C-12 |
| 4 | `oaos platform detect/path/hermes-home/file-check/sha256/listeners --loopback-only`(읽기 전용) | C-40~C-51, 결함 3·4 |
| 5 | `oaos verify report`: Shell verifier가 점검 행을 넘기면 표·JSON·종료 코드를 만든다. 이어서 Company 종료 코드를 통일한다 | C-80~C-88, 결함 6 |
| 6 | `oaos probe telegram`, `oaos probe mail imap|smtp`(비밀값은 `.env`에서 직접 읽음) | C-70~C-73 |
| 7 | 설치 진입점 축소: `install.sh`는 바이너리 확보·확인 후 단계 본문(Shell)을 실행한다 | ADR 0003 R2 완료 |

- 1~4는 읽기·쓰기 범위가 좁아 한 번에 하나씩 병합할 수 있다. 5는 Company 스모크 기대값을 함께 바꾸므로 따로 한다.
- 0이 끝나기 전에는 W·M 사용자에게 바이너리를 줄 수 없다. 그 전까지 1~4는 L CI에서만 검증하고, Shell 구현을 대체 경로로 남긴다.

## 11. 바이너리 공급 (R2 0단계, 2026-11-30)

| ID | 동작 | 구현 | 시험 |
|---|---|---|---|
| B-01 | 태그 `v*`를 올리면 `release.yml`이 4개 대상(`x86_64`/`aarch64` Linux musl, macOS arm64, Windows x64)을 빌드한다. Linux는 `oaos-portal`도 포함하고, 빌드한 바이너리를 직접 실행해 본다 | 구현 | CI(수동 실행 시험) |
| B-02 | `SHA256SUMS`는 Linux 한 곳에서 다시 계산한다(Windows `sha256sum`의 `*` 표기 차이를 없앰). 같은 내용에 `# version <태그>`를 붙인 `oaos-bin.lock`을 만든다 | 구현 | CI |
| B-03 | 태그 릴리스에는 빌드 출처 증명(attestation)을 붙이고 **초안(draft)** 릴리스에 올린다. 공개는 사람이 한다 | 구현 | 첫 태그 때 |
| B-04 | 설치기가 믿는 체크섬은 저장소에 커밋된 `bootstrap/oaos-bin.lock`뿐이다. 릴리스 서버의 파일은 이 값과 같을 때만 쓴다 | 구현(`oaos-bin.sh`) | 시험 |
| B-05 | `oaos_bin_path NAME`: 캐시(`~/.oaos/cache/bin/<태그>/`, 사용자 도우미 스크립트가 있는 `~/.oaos/bin`과 분리)가 lock과 맞으면 그대로 쓰고, 손상됐으면 다시 받는다 | 구현 | 시험 |
| B-06 | 체크섬 불일치·https가 아닌 출처(시험 모드의 127.0.0.1 제외)는 **3 BLOCKED**로 멈추고 파일을 남기지 않는다 | 구현 | 시험 |
| B-07 | lock 없음·대상 미고정·알 수 없는 도구·오프라인·내려받기 실패는 **4**를 돌려준다. 호출하는 쪽은 Shell 구현을 계속 쓴다. `OAOS_TEST_MODE=1`은 시험 주소(`OAOS_BIN_BASE_URL`)가 없으면 내려받지 않는다(스모크는 네트워크 없이 돈다) | 구현 | 시험 |
| B-08 | `OAOS_BIN`으로 직접 지정한 실행 파일은 그대로 쓴다(개발·CI용). 실행 파일이 아니면 3 | 구현 | 시험 |

- 시험 `bootstrap/tests/oaos-bin-smoke.sh`는 3-OS CI(Ubuntu·macOS·Windows Git Bash) 레인마다 돈다.
- 릴리스 절차: 태그 → 초안 릴리스 확인(`SHA256SUMS`·`gh attestation verify`) → 공개 → 릴리스의 `oaos-bin.lock`을 `bootstrap/oaos-bin.lock`으로 옮기는 PR. lock이 들어오기 전까지 도우미는 4를 돌려주므로 동작은 지금과 같다.

## 12. R2 1단계 진행 (2026-11-30)

- `oaos_env_get`·`oaos_secret_present`: 검증된 바이너리(`oaos_bin_path oaos`, §11)가 있으면 `oaos env get`으로 Hermes 규칙대로 읽는다. 없으면 Shell 판독기(`oaos_env_get_shell`)를 쓴다. Windows Git Bash에서는 바이너리에 Windows 경로를 넘긴다.
- `oaos_secret_present`는 `oaos_env_get`과 같은 규칙을 쓴다. 이전에는 아무 줄이나 값이 있으면 "있음"이었는데, Hermes는 마지막 줄을 쓴다(`KEY=v` 다음 `KEY=`면 Hermes에게는 빈 값).
- **결함 수정(C-22 관련)**: `oaos_secret_set`이 `${`가 든 값을 받아 썼다. Hermes는 따옴표 안에서도 `${NAME}`을 확장하므로 그 값을 그대로 읽을 수 없다. 이제 거부하고 아무것도 쓰지 않는다.
- 시험: `env-parser-diff.sh`에 Shell 판독 29건(바이너리 경로)과 쓰기 왕복 300건(`${` 포함 132건 거부 확인)을 더했다. 기존 Linux 스모크 9종을 바이너리 경로와 Shell 경로 양쪽으로 통과했다.

## 13. R2 2단계 진행 (2026-12-01)

- `oaos state get NAME` · `state mark NAME STATUS [--detail]` · `state validate`(옵션 `--file`·`--edition`·`--stages`, 기본값은 `OAOS_STATE_FILE`·`OAOS_STATE_EDITION`·`OAOS_STAGES`). 병합 규칙(C-02)·검증(C-03·C-04)은 Shell과 같고, 쓰기는 원자적이다(C-05).
- `stage_status`·`state_valid`·`stage_mark`는 검증된 바이너리가 있으면 `oaos state`를 쓰고, 없으면 `jq`·Python 판을 쓴다. Windows는 쓰기 뒤 ACL 보호를 다시 적용·확인한다.
- 시험: `state-diff.sh`(세 판 대조 640건, 거부 44건 일치, 깨진 파일·없는 파일 판정, 판정 도구 없음 = 3). 기존 스모크 9종(Company 2종 포함)을 바이너리 경로와 대체 경로 양쪽으로 통과.
- **버전 어긋남 방지(B-09)**: 저장소의 Shell은 lock이 고정한 릴리스보다 새 명령을 부를 수 있다(v2.3.0에는 `oaos state`가 없다). `oaos_bin_supports BIN 단어…`가 `oaos help`에 그 명령이 있을 때만 바이너리를 쓰게 하고, 없으면 `jq`·Python 판을 쓴다. 시험: `state-diff.sh`의 "옛 바이너리" 경우.

## 14. R2 3단계 진행 (2026-12-02)

- `oaos redact`(표준입력 → 표준출력)·`oaos scan-secrets [--ignore-comments] [--exclude DIR]... [--list] PATH|-`(개수만 출력, 값은 출력하지 않음, 종료 0 없음·1 발견·3 읽기 불가). 패턴 목록은 `crates/oaos-shared/src/secrets.rs` 한 곳에만 있다(C-11·C-12 통합).
- 규칙: 마스킹은 넓게(`key=` 뒤 값은 길이와 관계없이), 탐지는 8글자 이상. 공급자 토큰 접두는 단어 경계가 있어야 한다(이전 sed는 `task-list`의 `sk-`도 가렸다). `${NAME}` 참조는 값이 아니므로 그대로 두고, `${NAME:-기본값}`의 기본값만 가린다.
- 사용처: `common.sh` `redact`(검증된 바이너리가 이 셸에서 이미 확인됐을 때만, 줄마다 다시 확인하지 않음 — `oaos_bin_for`), 두 verifier의 하네스·비밀값 위생·config 검사(`oaos_secret_scan`). 바이너리가 없으면 기존 sed·grep·Python을 쓴다. 위키 pre-commit 훅은 저장소 밖에서 돌므로 자체 패턴을 유지한다.
- 하네스 검사가 `sk-`·`ghp_`·Telegram만 보던 공백이 사라졌다(통합 목록 전체를 본다). 하네스 템플릿·cookbook·faq에서 오탐 0건 확인.
- 시험: `secrets-diff.sh`(생성한 400줄에서 Rust·sed 마스킹 일치·잔여 0, 탐지 줄 수가 verifier Python 검사와 일치, 주석·종료 코드·값 미출력). 스모크 6종을 바이너리 경로(`SMOKE_OAOS_BIN`)와 대체 경로 양쪽으로 통과. CI `rust.yml`에 두 단계 추가.

## 15. R2 4단계 진행 (2026-12-02)

- `oaos platform detect | arch | hermes-home | path NAME | sha256 FILE | file-check FILE | loopback-only ADDR...`(읽기 전용).
- **결함 3(C-46) 수정**: 비밀 파일 확인을 Linux·macOS 한 규칙으로 맞췄다. 일반 파일(심볼릭 링크 아님)·본인 소유·600, 상위 디렉터리는 들어갈 수 있고 그룹·기타가 쓸 수 없어야 한다. Shell macOS 대체 경로에도 상위 디렉터리 쓰기 검사를 넣었다. 기존 Shell은 링크의 자체 권한(777)을 읽어 링크를 거부하고 있었고, Rust도 같은 결과(거부)로 맞췄다.
- **결함 4(C-47) 수정**: Linux 원자적 쓰기도 쓴 뒤 보호 상태를 다시 읽고, 실패하면 3을 돌려준다(macOS·Windows와 같음).
- 루프백 판정에 IPv4 대응 주소(`[::ffff:127.x]`)를 더했다.
- 연결: `platform_linux_secret_check`·`platform_macos_secret_check`·`platform_listeners_loopback_only`가 검증된 바이너리를 먼저 쓴다. **SHA-256은 Shell 구현을 유지한다** — 바이너리 자신의 체크섬을 확인하는 데 쓰이므로 그 바이너리에 맡기면 신뢰 기준이 순환한다. 리스너 목록 수집(`ss`·`lsof`·`netstat`)과 Windows ACL 확인은 외부 명령을 감싸는 일이라 Shell에 둔다(W에서 `file-check`는 3).
- 시험: `platform-diff.sh`(파일 6가지 권한 × 상위 디렉터리 8가지 권한 × 일반·링크·없음, 루프백 9가지, 경로 표·Hermes 홈·OS·CPU·SHA-256 — 91건이 Shell 대체 판정과 일치). CI는 Linux(`check`)와 Linux·macOS 실제 빌드 대상(`build`)에서 돈다.

## 16. R2 5단계 진행 (2026-12-02)

- `oaos verify report [--json]`: verifier가 넘긴 `check<TAB>status<TAB>evidence` 행으로 표·JSON을 만들고 종료 코드를 정한다(0 모두 PASS·SKIP, 2 MANUAL 대기, 1 FAIL, 형식이 깨진 행 3). 근거 문구는 `oaos redact`로 한 번 더 가린다(C-80). 출력은 이전 Shell `printf` 표·Python `json.dumps`와 바이트 단위로 같다.
- **C-86 해소**: 판정 엔진(`record`·`manual_or_confirmed`·집계·출력·종료 코드)을 `bootstrap/lib/verify-report.sh` 한 벌로 모았다. 두 verifier는 이 파일을 불러 쓰고 마지막에 `verify_report "$json"`만 부른다. 바이너리가 없으면 같은 파일의 Shell 구현을 쓴다(Project도 Python이 없으면 표로 대체 — 이전에는 Python을 전제로 했다). 근거 문구의 탭·줄바꿈은 공백으로 바꾼다.
- **결함 6 수정(Company 종료 코드 통일)**: MANUAL을 3으로 내던 6곳을 2로 바꿨다. 게이트 차단만 3이다. 스모크 기대값 3곳(C02·C10·C11)·증거 시험·`company-verify.sh` 사용법·Company README·스킬 `oaos-bootstrap` Phase 4(3 BLOCKED 추가)를 함께 고쳤다.
- 시험: `verify-report-diff.sh`(무작위 보고서 120건에서 표·JSON 바이트 일치·종료 코드 일치, 근거 마스킹, 깨진 행 3, 탭·줄바꿈 평탄화). Personal·Project 스모크 6종(두 경로), Company 스모크 14종(DB 11종은 `pg_virtualenv`) 통과.

## 17. R2 6단계 진행 (2026-12-02)

- `oaos probe telegram [--api-base URL] [--timeout S] < 토큰` — `getMe` 결과 `valid`·`HTTP <코드>`·`rejected`·`network error`(종료 0·1·3). `oaos probe mail imap|smtp --login 주소 --host 호스트 [--port N] [--timeout S] < 비밀번호` — IMAP 993 TLS(직접 LOGIN, 따옴표·역슬래시 이스케이프, 줄바꿈 든 값 거부)·SMTP 587 STARTTLS(lettre, `test_connection`이 인증까지 함). 결과 `login succeeded`·`login rejected`·`connection failed`. 비밀값은 표준입력으로만 받는다. 평문 연결(`--plain`, `http://`)은 `OAOS_TEST_MODE=1`일 때만 허용한다(C-70·C-73).
- 연결: `oaos_mail_login`이 검증된 바이너리를 먼저 쓴다(메일 확인의 Python 의존 제거). Telegram은 Shell `curl` 경로를 유지한다 — 스모크가 `curl`을 모의하므로 바이너리 경로에서 실제 Telegram 서버로 나가지 않게 하려는 것이다. `oaos probe telegram`은 7단계 이후 Rust 설치 진입점이 쓴다.
- `oaos_bin_supports`가 이미 읽은 `help` 결과를 재사용한다(메일 스모크 한 번에 `help` 158회 → 처음 1회).
- 시험: Rust 단위 시험(로컬 가짜 HTTP·IMAP 서버로 성공·거부·네트워크 실패·평문 거부). 메일 스모크를 바이너리 경로에서 돌려 `probe mail` 호출(IMAP 9·SMTP 7회)과 결과를 확인했다.

## 18. Personal 설치기 이전 (R2 7단계, 2026-12-02)

- **옮긴 것**: `oaos install personal [install.sh와 같은 옵션]`(`crates/oaos/src/install/`). `editions/personal/install.sh`의 10단계(prep·hermes·llm·telegram·gateway·wiki·harness·cron·mail·verify)와 옵션(`--stage`·`--recheck`·`--reverify`·`--status`·`--dry-run`·`--yes`·`--timezone`·`--skip-verify`·`--help`)을 L·M·W 세 레인 모두 같은 동작으로 옮겼다. 상태 파일(C-01~C-05, `state` 모듈 재사용), 로그(C-10·C-11, 모든 줄 `secrets::redact`), 종료 코드(0·1·2·3, 최종값 1 > 3 > 2 > 0, C-87), 외부 명령과 인자(`hermes`·`git`·`curl`·`systemctl`·`loginctl`·`launchctl`·`schtasks.exe`·`powershell.exe`·`icacls.exe`·`cygpath`·`apt-get`·`timedatectl`·`df` 등)가 같다. `.env`는 `oaos-env`로 읽고, 비밀값은 `.env`·표준입력으로만 다룬다(Telegram 토큰은 `curl -K -` 표준입력, 메일 비밀번호는 `probe` 모듈로 직접 전달). 사람이 해야 하는 일(공식 Hermes 설치 승인 `--yes`, G1~G5)은 같은 안내 문구로 BLOCKED(3)다.
- **위임**: `install.sh`는 라이브러리를 읽은 뒤 `oaos_bin_for install personal`이 검증된 바이너리를 찾으면 `OAOS_REPO_ROOT`를 내보내고 같은 인자로 `exec`한다. 없으면 기존 Shell 코드를 그대로 실행한다(제거는 다음 PR). 드라이런은 바이너리를 내려받지 않는다(이미 있으면 위임). `OAOS_INSTALL_SHELL=1`이면 항상 Shell을 쓴다(대조 시험용). 바이너리를 직접 실행하면 저장소 위치는 `OAOS_REPO_ROOT` 또는 현재 디렉터리와 그 상위에서 찾는다.
- **verify 단계**: 계속 `bootstrap/verify/personal-verify.sh`를 실행한다(검증기 이전은 별도 작업). → 2026-12-03 §20부터 Rust 검증기를 직접 부른다.
- **Shell과 같게 만든 방법**: 생성 스크립트의 `%q` 인용과 watchdog에 넣는 `platform_gateway_status_text_running` 정의(`declare -f`)는 Bash가 직접 만든다. 그래서 Shell이 쓴 스크립트와 바이트 단위로 같고, 다시 실행해도 "needs review"가 나지 않는다. 훅·위키 시드·사용법·백업/watchdog 본문 문구는 Rust 단위 시험이 `install.sh` 원문과 대조한다.
- **의도한 차이(결과 같음)**: ① 설치기 SHA-256은 프로세스 안에서 계산한다(`sha256sum`·`shasum`·`certutil` 대신, 값 동일). ② 모델 응답 확인(60초)·Himalaya 계정 확인(30초)의 시간 제한을 Python 대신 Rust가 건다(M·W 시작 시 Python 확인은 그대로 — 백업 스크립트가 쓴다). ③ W 로그 파일 ACL 보호를 줄마다(PowerShell 2회·`icacls` 1회) 하지 않고 실행당 한 번 한다. ④ ADR 0003 §4의 `--json`은 넣지 않았다(Shell 옵션과 같게 유지).
- **결함 D-1(직접 재현, 수정)**: 단계는 서브셸에서 돌아서(`install.sh` `( set -Eeuo pipefail; run_stage … )`) hermes 단계가 설치 직후 PATH에 넣은 `~/.local/bin`이 사라진다. 같은 실행의 llm 이후 단계가 "Hermes is unavailable"로 BLOCKED되고 다시 실행해야 했다. 재현: `~/.local/bin`에만 hermes를 놓는 설치기 모의로 `--yes --stage hermes,llm` → Shell exit 3(`llm blocked`), Rust exit 0(`llm done`). 수정: Shell은 단계마다 `oaos_hermes_path`를 다시 부르고, Rust는 PATH를 실행 내내 유지한다. 시험: `personal-install-diff.sh`의 `linux-hermes-then-llm`.
- **Shell에 남는 것**: `install.sh` 본문(바이너리가 없거나 lock의 릴리스가 이 명령을 모를 때의 대체 경로 — 현재 lock `v2.3.0`에는 없으므로 새 릴리스 lock이 들어오기 전까지 실제 사용자는 Shell을 쓴다), `bootstrap/lib/*.sh`(verifier·다른 에디션·대체 경로가 쓴다), `personal-verify.sh`, 설치기가 만드는 Bash 스크립트(백업·watchdog·위키 훅·메일 비밀번호 명령), `oaos-secret-set`.
- **시험**: Rust 단위 시험 11개(문구 원문 대조, 상태 문구 판정, 경로·날짜, 메일·허용 목록 형식). 새 차등 시험 `bootstrap/tests/personal-install-diff.sh`: 같은 시나리오를 Shell(`OAOS_INSTALL_SHELL=1`)과 Rust로 각각 새 HOME에서 돌려 종료 코드·stdout·stderr·로그·단계 상태·생성 파일(내용·권한)·모의 외부 호출 기록을 비교한다. 옵션·오류 14건, L 18건, M 4건(`OAOS_TEST_PLATFORM=macos`), W 8건(`cygpath`·PowerShell·네이티브 Git·Python 모의, POSIX 경로가 네이티브 도구에 닿으면 실패) — 44회 일치, 그중 43회가 `install personal`로 실행됨(호출 기록 래퍼로 확인, 나머지 1회는 OS 판별 BLOCKED라 위임하지 않는 경우). 기존 스모크 5종을 두 경로로 통과했고, 바이너리 경로에서 `install personal` 호출은 install-smoke 35회·platform-smoke 3회·mail-smoke 6회다. CI `rust.yml`에 차등 시험 단계를 더했다.
- **남은 공백**: (§20에서 해소: 이제 `SMOKE_OAOS_BIN`을 받는다) `personal-verify-smoke.sh`는 `SMOKE_OAOS_BIN`을 받지 않고 W 블록에서 `OAOS_BIN`을 지운다. 그래서 그 스모크의 W 설치기 실행은 늘 Shell이다(기대값은 바꾸지 않음). W·M 레인의 Rust 경로는 위 차등 시험이 덮는다. 실기기(macOS·Windows 11) 확인은 새 릴리스 뒤 MANUAL로 남는다. `ring`의 C 빌드 때문에 이 호스트에서는 W·M 교차 검사를 못 했고 CI `build` 행렬이 빌드한다.

## 19. Project 설치기·personal-to-project 이전 (R2 8단계, 2026-12-02)

- **옮긴 것**:
  - `oaos install project [editions/project/install.sh와 같은 옵션]`(`crates/oaos/src/install/project.rs`·`project_stack.rs`·`project_text.rs`). 14단계(prep·hermes·llm·telegram·wiki·harness·cron·stack·ingress·mail·team·portal·gateway·verify)를 `install.sh`·`lib.sh`·`native-stack.sh`와 같은 동작으로 옮겼다. Linux 레인만 지원하고, 다른 레인은 Shell과 같은 문구로 BLOCKED(3)다(`OAOS_TEST_PLATFORM=macos`도 같음).
  - `oaos migrate personal-to-project`(`crates/oaos/src/install/migrate.rs`). `bootstrap/migrate/personal-to-project.sh`와 옵션·출력·종료 코드(0 이전·계획, 3 원본 없음·도구 없음, 1 오류)·외부 명령(`ssh -o BatchMode=yes`·`rsync -a`·`git`·`hermes gateway stop/start`)이 같다. Hermes `.env`와 자격증명은 복사하지 않는다.
  - **`project-to-company`는 옮기지 않았다(Shell 유지)**: 원본 `bootstrap/migrate/project-to-company.sh`는 Company 코드(`BUSL-1.1`)라 Apache-2.0 `oaos` 크레이트에 넣으면 사실상 재라이선스가 된다(ADR 0003 §4 라이선스 경계). 라이선스(BUSL-1.1) 때문에 R3의 BUSL 크레이트로 옮긴다. 이번 PR은 이 스크립트와 스모크를 바꾸지 않았다.
  - Personal과 같은 설치기 골격(`install/mod.rs`)을 쓴다. `Ctx`가 에디션·단계 목록을 받도록 일반화했고(상태 파일은 `editions.project`), 옵션 파싱·손상 상태 보존·단계 순서·최종 종료 코드(1 > 3 > 2 > 0)는 두 에디션이 같은 코드를 쓴다. `.env` 읽기·쓰기(`oaos-env`), 메일 로그인(`probe`), 게이트웨이 상태 판정·autostart·`run_root`·Hermes 경로는 Personal 구현을 재사용한다.
- **같게 만든 방법**: 외부 명령은 Shell과 같은 인자로 부른다(`apt-get`·`systemctl`·`ufw`·`sshd -T`·`nginx`·`certbot`·`openssl`·`psql`·`runuser`·`mmctl --local`·`hermes`·`curl`·`getent`·`git`·`diff -rq`·`cp -R`·`timeout 20s himalaya`). `sudo` 거부 경고는 호출 위치가 `2>/dev/null`이면 Shell처럼 로그 파일에만 남긴다. 토큰은 `curl -K -` 표준입력으로만, DB 비밀번호는 psql 표준입력으로만 넘긴다. 사용법·이전 백업 스크립트·위키 시드·온보딩·Himalaya 설정·PostgreSQL SQL·root로 실행하는 Python(Redis·Mattermost 설정) 문구는 단위 시험이 Shell 원문과 바이트 단위로 대조한다.
- **의도한 차이(결과 같음)**: ① 스택 `.env` 고쳐 쓰기(`stack_put`·`stack_remove`)와 JSON 판정(mmctl 관리자, Mattermost·Outline API 응답, 포털 health, 회원 후보 파일)을 `python3` 대신 프로세스 안에서 한다(같은 판정·문구). 객체가 아닌 JSON처럼 Shell에서 Python traceback이 나던 예외 입력은 이유 문구가 비어 있고 traceback은 없다. ② vhost 템플릿 해시(SHA-256)와 Outline 빌드의 loopback 바인드 검사(`grep -Eq`)를 프로세스 안에서 한다. ③ Rust는 단계 사이 PATH를 유지한다(D-P1).
- **결함(직접 재현)**:
  - D-P1(수정): Personal D-1과 같다. 단계 서브셸 때문에 hermes 단계가 넣은 `~/.local/bin`이 사라져 같은 실행의 llm이 BLOCKED된다. 재현: `~/.local/bin`에만 hermes를 놓는 설치기 모의로 `--yes --stage hermes,llm` → 수정 전 Shell exit 3(`Hermes is unavailable`, `llm blocked`), 수정 후 exit 0(`llm done`). 수정: Shell은 단계마다 `oaos_hermes_path`를 다시 부른다. 시험: `project-install-diff.sh`의 `hermes-then-llm`.
  - D-P2(Rust에서 수정, Shell은 그대로): `install_outline_skill`은 `install_outline_skill || return 1`로 불려 errexit가 꺼진다. 그래서 `mktemp -d`가 실패하면 `staged`가 빈 값인 채로 `cp -R skills/outline-wiki/. /`를 실행한다. 재현: 쓰기 금지 `~/.hermes/skills`로 team 단계 → Shell은 `cp: cannot create regular file '/./SKILL.md'`를 내고 exit 1(일반 계정이라 막혔을 뿐, root로 돌리면 `/`에 파일을 쓴다). Rust는 `mktemp`에서 멈추고 같은 exit 1(`team failed`)이다.
  - 이전 중 Rust 쪽 실수 1건을 차등 시험이 잡았다: `curl -w`에 Shell은 문자 그대로 `\n%{http_code}`를 넘기는데 처음 구현은 실제 줄바꿈을 넘겼다(결과는 같지만 인자가 다름). 고쳤다.
- **R3로 넘기는 항목 — `project-to-company`(BUSL-1.1)**: 위 이유로 Shell에 남는다. R3에서 BUSL 크레이트로 옮길 때 함께 다룰 결함:
  - D-P3(미수정): 원본 확인과 교체를 항목마다 번갈아 한다. 뒤 항목의 원본이 없으면 앞 항목은 이미 바뀐 채 exit 3으로 끝나고, 전송 실패 때는 `.incoming-*` 임시 경로가 남는다. 재현(이 작업 중 Shell과 시험용 Rust 판 모두): `MEMORY.md`만 없는 원본 → `data/wiki`·`SOUL.md`·`USER.md`를 바꾼 뒤 exit 3. `personal-to-project`처럼 모두 확인·전송한 뒤 교체해야 한다(스모크는 새 HOME에서만 확인해 드러나지 않는다).
- **위임**: `editions/project/install.sh`는 PR #67의 Personal과 같은 `oaos_install_delegate`(`oaos_bin_for install project`, 드라이런은 내려받지 않음, `OAOS_INSTALL_SHELL=1`이면 Shell, `OAOS_REPO_ROOT`를 내보내고 같은 인자로 `exec`)를 쓴다. `personal-to-project.sh`는 맨 앞에서 `platform.sh`·`oaos-bin.sh`를 읽고 같은 방식으로 `oaos migrate personal-to-project`에 넘긴다(Bash 3.2 문법).
- **Shell에 남는 것**: `install.sh`·`personal-to-project.sh`의 Shell 본문(바이너리가 없거나 lock의 릴리스가 이 명령을 모를 때의 대체 경로 — 현재 lock `v2.4.0`에는 없다), `editions/project/lib.sh`·`native-stack.sh`(대체 경로와 `project-verify.sh`가 쓴다), `bootstrap/migrate/project-to-company.sh` 전체(BUSL-1.1, R3), `bootstrap/verify/project-verify.sh`(verify 단계가 계속 실행; 검증기 이전은 별도 작업 → §20에서 이전), `backup.sh`·`restore.sh`(cron이 실행하는 백업 스크립트와 운영자 도구), Python 도우미(`render-site.py`·`render-outline-env.py`·`patch-outline-bind.py`·`export-candidates.py`, root·서비스 계정·원격 호스트에서 실행). ~~포털 단계는 Shell과 같게 `portal/server.py`를 서비스 사본으로 설치한다 — `project-portal-smoke.sh`가 `cmp server.py oaos-portal.py`와 Python `ExecStart`를 기대하므로 Rust 포털(`crates/oaos-portal`) 바이너리로 바꾸는 것은 스모크와 함께 바꿀 별도 작업이다.~~ → 2026-12-03 바꿨다(아래 '포털 바이너리 설치').
- **시험**: Rust 단위 시험 11개(문구 원문 대조 3 — 설치기 2·이전 사용법 1, G0 용량 판정, Python `splitlines`, Mattermost ID·관리자 추출, Python 값 판정, 고정 커밋·드롭인, 바인드 패턴, 이전 호스트·경로, `install project`·`migrate` 명령 파싱과 도움말). 스모크에 `SMOKE_OAOS_BIN`을 받게 했다(`project-smoke`·`project-portal-smoke`). 새 차등 시험 `bootstrap/tests/project-install-diff.sh`(77회 일치: 옵션·오류 14, wiki·harness·cron 9, prep 6, hermes·llm·telegram·gateway 13, team 14, ingress 7, mail 6, stack 2, portal 5, verify 1 — 그중 76회가 `install project`로 실행, 나머지 1회는 OS 판별 BLOCKED)와 `bootstrap/tests/migrate-diff.sh`(personal-to-project 19회 일치, 전부 `migrate`로 실행). 비교 대상은 종료 코드·stdout·stderr·로그·단계 상태·HOME 아래 모든 파일(내용·권한, 시스템 경로를 옮긴 `OAOS_TEST_SYSTEM_ROOT`와 심볼릭 링크 포함)·위키 원격·모의 외부 호출 기록이고, 원본 트리가 바뀌지 않았는지도 본다. 바이너리 경로 스모크의 새 명령 호출(호출 기록 래퍼): project-smoke `install project` 39회, project-portal-smoke 4회, personal-to-project 4회. CI `rust.yml`에 바이너리 경로 스모크와 두 차등 시험을 더했다(`company-smoke.yml`은 그대로).
- **포털 바이너리 설치 (2026-12-03, `docs/spec/project-portal.md` §8)**: 두 설치기의 portal 단계가 `oaos-portal` 릴리스 바이너리를 `~/oaos/portal/bin/oaos-portal`(0700)에 설치하고 `oaos-portal.service`의 `ExecStart`를 그 경로로 둔다. 바이너리는 §11과 같은 방법으로만 얻는다(lock의 SHA-256과 맞는 캐시 또는 https 다운로드, `OAOS_PORTAL_BIN` 지정). Shell은 `oaos_bin_path oaos-portal`, Rust는 같은 순서·같은 재정의(`OAOS_BIN_LOCK`·`OAOS_BIN_CACHE`·`OAOS_BIN_OFFLINE`·`OAOS_BIN_BASE_URL`, 시험 모드 다운로드 금지)를 따르는 `install/release_bin.rs`를 쓴다. 검증된 바이너리가 없으면 예전과 같이 Python `server.py`를 설치하고 단계 출력에 WARN을 남긴다. 유닛이 가리키지 않는 관리 사본은 지우고, `portal.db`·`site.md`는 그대로 둔다. `oaos verify project`·`project-verify.sh`의 `Portal program` 행이 두 `ExecStart` 형식만 받아들이며 유닛 내용·모드·소유자를 같은 강도로 본다. 시험: `project-install-diff.sh` 85회 일치(포털 바이너리 지정·재실행, Python 설치의 바이너리 전환과 대체 경로 복귀, 지정 경로 없음, lock 캐시 일치·변조·자산 없음), `verify-diff.sh` Project 25회(두 형식 PASS, 불량 9종 FAIL), `project-portal-smoke.sh`의 `SMOKE_OAOS_PORTAL_BIN` 업그레이드·릴리스 다운로드(변조 거부) 검사, `project-smoke.sh`의 verify 행 검사. **기존 서버 전환**: `git pull` 뒤 `bash editions/project/install.sh --stage portal --recheck`만 다시 실행한다. 데이터 이전은 없다.

## 20. verifier 이전 (R2 9단계, 2026-12-03)

- **옮긴 것**:
  - `oaos verify personal [--json] [--offline] [--confirm 항목[,항목...]]`(`crates/oaos/src/install/verifier.rs`): `bootstrap/verify/personal-verify.sh`의 점검 21개를 L·M·W 세 레인 모두 같은 이름·결과·근거 문구·순서로 옮겼다.
  - `oaos verify project [같은 옵션]`(`crates/oaos/src/install/verifier_project.rs`): `bootstrap/verify/project-verify.sh`의 모든 행(Hermes 공통, 게이트웨이 플랫폼 상태, 백업·복원 드라이런, G0 용량·UFW, 도메인 3개 × DNS·TLS·HTTPS, 인증서 갱신·nginx, 네이티브 서비스·루프백 5포트·PostgreSQL 바인드·Mattermost ping·Outline health, 서비스 비밀 파일, G7·G8·G9, 포털; 사람 확인 포함 60행). Linux만 지원하고 다른 레인은 Shell과 같은 문구로 3이다.
  - 표·JSON은 `oaos verify report`와 같은 엔진(`crate::verify`, C-84·C-85)으로 만들고, 근거 문구는 `secrets::redact`로 한 번 더 가린다(C-80). 종료 코드는 0 모두 PASS·SKIP, 2 MANUAL 대기, 1 FAIL, 3 실행 불가(C-83). 옵션 오류 문구·사용법도 Shell과 같다(사용법은 단위 시험이 Shell 원문과 대조).
  - 외부 명령과 인자가 같다: `hermes doctor`·`chat -Q -q`·`gateway status`·`cron list`·`config get --raw`·`backup --output`(W는 네이티브 경로), `systemctl`·`loginctl`·`launchctl`·`schtasks.exe`·`powershell.exe`·`ss`·`lsof`·`netstat`·`curl`(Telegram·API 토큰은 `curl -K -` 표준입력)·`git`·`df`·`sysctl`·`date`·`sudo -n`·`openssl`·`nginx -t`·`ufw status`·`runuser … psql`·`getent`·`pg_isready`·`redis-cli`·`stat`·`id`·`tar`·`sleep`·`bash` 백업 작업·`restore.sh --dry-run`·Outline 도우미 `python3`.
  - 재사용: `platform`(루프백·파일 보호 판정), `secrets::scan`, `probe`(메일 로그인), `oaos-env`(`.env` 읽기), 설치기의 `lane`(게이트웨이 상태 판정·autostart·watchdog·`run_root`·Hermes 경로)·`stages`(Telegram getMe·허용 목록 형식·위키 relay·Himalaya 확인)·`project`(Mattermost·Outline API 판정, 포털 health, G0 용량, 스택 `.env`). 새 크레이트는 없다(`rustix`에 `fs` 기능만 더함 — 백업 실행 동안의 `umask 077`).
- **위임**: 두 Shell verifier는 라이브러리를 읽은 뒤 `oaos_verify_delegate`로 `oaos_bin_for verify personal|project`가 찾은 검증된 바이너리에 `OAOS_REPO_ROOT`를 내보내고 같은 인자로 `exec`한다. `OAOS_VERIFY_SHELL=1`이면 Shell을 쓴다(대조 시험용). Shell 본문은 대체 경로로 남는다(R4에서 제거). 바이너리를 직접 실행한 `oaos verify project`는 `backup.sh` 대조와 `restore.sh` 때문에 저장소가 필요하다(`OAOS_REPO_ROOT` 또는 현재 디렉터리; 없으면 3).
- **설치기 verify 단계(C-87)**: `oaos install personal|project`의 verify 단계가 `bash bootstrap/verify/*-verify.sh` 대신 Rust 검증기를 프로세스 안에서 부른다. 결과 반영(0 → `verified`, 2 → `applied`, 3 → `blocked`, 그 밖 → `failed`·1)은 `verify_outcome` 한 함수로 모았고 단위 시험으로 고정했다. Shell 설치기는 그대로 verifier 스크립트를 실행한다(그 스크립트가 바이너리에 위임).
- **의도한 차이(판정은 같음)**:
  1. Python이 필요 없다. Shell Personal은 M·W 모델 확인·백업 정리·비밀값 위생 Python 대체 경로·`--json`(바이너리 없을 때)에 Python을 쓰고, 없으면 "Python 3 unavailable" FAIL·BLOCKED 안내·표 대체가 난다. Rust에는 이 경우가 없다(§18 ②와 같은 방침).
  2. 비밀값 위생에서 읽을 수 없는 경로가 있을 때: Shell(바이너리 있음)은 Python 정규식으로 다시 세고 읽기 실패 파일마다 1을 더한다. Rust는 `scan-secrets` 개수 + 읽기 실패 경로 수다. 결과(FAIL)는 같고 근거의 개수만 다를 수 있다.
  3. `hermes doctor`·`hermes backup` 출력은 임시 파일 대신 메모리로 받는다(출력하지 않는 것은 같다).
  4. 바이너리 없는 Shell은 근거를 가리지 않는다(`verify_report_shell`). Rust와 바이너리 있는 Shell은 가린다.
- **결함(직접 재현, 두 구현 모두 수정)**:
  - D-V1: 하네스 파일(SOUL·USER·MEMORY) 하나를 읽을 수 없으면 Shell verifier가 표 없이 exit 1로 끝나고, 그 파일의 비밀값도 검사하지 않는다. 원인: 자리표시자 세기의 `cat … | grep -o | wc -l`이 `pipefail`에서 실패해 errexit. 재현(`origin/main`의 `personal-verify.sh`): `chmod 000 ~/.hermes/memories/USER.md`(내용 `sk-…`) → stderr에 `cat: …: Permission denied` 두 줄, stdout 없음, exit 1. 수정: `Harness files` FAIL "SOUL, USER, or MEMORY file is unreadable; secret scan not run".
  - D-V2: 읽을 수 없는 `config.yaml`을 "No secret-like values in config.yaml"(PASS)로 판정한다. 재현: `api_key: "sk-…"`가 든 `config.yaml`을 `chmod 000` → 바이너리 유무와 관계없이 `15 Config secret-free PASS`. 원인: `scan-secrets` 3(읽기 불가) 뒤 대체 `grep`이 읽지 못한 빈 내용을 검사. 수정: FAIL "config.yaml is unreadable; secret scan not run".
  - D-V3: Project `Mattermost allowlist`는 `MATTERMOST_TOKEN`이 없을 때 앞 점검이 남긴 `result`를 근거에 쓴다. 재현(`origin/main`의 `project-verify.sh`, Telegram getMe 성공·`MATTERMOST_TOKEN` 없음·허용 목록 형식 정상): `MATTERMOST_ALLOWED_USERS could not be confirmed (valid)` — `valid`는 Telegram 결과다. 수정: 허용 목록 판정 전에 `result`를 비워 "(no bot token)".
- **시험 기대값 변경 1건(단언은 그대로)**: `project-smoke.sh`의 "verify stage exit semantics" 루프는 `bootstrap/verify/project-verify.sh`를 모의 스크립트로 바꿔 설치기 종료 코드 반영을 본다. Rust 설치기는 이제 그 스크립트를 실행하지 않으므로 바이너리 경로에서 모의가 무시되고 실제 검증기가 돈다(그대로 두면 `verify exit 0 became installer exit 1`로 실패). 이 루프만 `OAOS_INSTALL_SHELL=1`로 Shell 설치기에 고정했다. Rust 반영은 단위 시험 `verify_stage_mapping`, `install-smoke.sh`의 실제 FAIL→`failed`, `project-install-diff.sh`의 verify 경우가 덮는다.
- **시험**:
  - Rust 단위 시험 11개 추가: 사용법 원문 대조 2, 점검 이름·근거 문구 원문 포함 2, 옵션 파싱, 행 평탄화·마스킹, 백업 건너뜀 보고 해석, Bash 숫자 판정, `tail -n 1`, verify 결과 반영, CLI 파싱.
  - 새 차등 시험 `bootstrap/tests/verify-diff.sh`: 같은 시나리오를 Shell(`OAOS_VERIFY_SHELL=1`, 바이너리 없음)과 Rust(Shell verifier → 위임)로 각각 새 HOME에서 돌려 종료 코드·stdout(표·JSON)·stderr·설치 로그·HOME 아래 파일(권한)·모의 외부 호출 기록을 비교한다. 54회 일치 — Personal 41(옵션·오류 5, L 28, M 4, W 4; doctor·백업 3종, 위반 모음, relay 6종, 메일 5종, 읽기 불가 파일 포함), Project 13(옵션·레인 4, 빈 호스트, 오프라인, 온라인, sudo 거부, 관리자 봇·다른 Outline 계정, Outline HTTP 401, 이전 값 재사용(D-V3), 스택 비밀값·깨진 게이트웨이 상태, 저장소 백업 스크립트). 호출 기록 래퍼로 Rust 쪽 53회가 모두 `oaos verify personal|project`로 실행됐음을 확인했다(나머지 1회는 `OAOS_TEST_PLATFORM`만 있고 시험 모드가 아니라 OS 판별에서 막혀 위임하지 않는 경우).
  - 스모크를 두 경로로 통과: `personal-verify-smoke`(이제 `SMOKE_OAOS_BIN`을 받음)·`personal-mail-smoke`·`project-smoke`·`install-smoke`·`platform-smoke`·`personal-to-project-migrate-smoke`·`project-portal-smoke`. 기존 차등 시험 6종(`secrets`·`platform`·`verify-report`·`personal-install`·`project-install`·`migrate`)도 통과. 바이너리 경로에서 호출 기록: `verify personal` personal-verify-smoke 11회(Linux 실행 전부)·personal-mail-smoke 7회, `verify project` project-smoke 4회(직접 실행 전부). install-smoke는 `install personal` 35회 중 verify 단계가 돌았는데도 `verify personal` 호출이 0회다 — 설치기가 Shell 스크립트를 거치지 않고 Rust 검증기를 프로세스 안에서 부른다는 증거다(project-smoke `install project`는 모의 verifier 루프 3회가 Shell로 고정돼 39 → 36회).
  - CI `rust.yml`에 `verify-diff.sh` 단계를 더했고, `cross-platform.yml` ShellCheck 목록에도 넣었다.
- **Shell에 남는 것**: 두 Shell verifier 본문(바이너리가 없거나 lock의 릴리스가 `verify personal|project`를 모를 때의 대체 경로 — 현재 lock 릴리스에는 없으므로 새 릴리스 lock 전까지 실제 사용자는 Shell을 쓴다), `bootstrap/lib/*.sh`·`editions/project/lib.sh`(대체 경로·설치기 Shell 본문·다른 에디션이 쓴다), `bootstrap/verify/company-verify.sh`(Company, R3).
- **남은 공백**: macOS·Windows 실기기 확인(새 릴리스 뒤 MANUAL). W·M 레인은 Linux 호스트의 시험 모드에서 모의 도구로만 대조했다(M은 GNU `stat`에 `stat -f` 변환 모의를 썼다). `personal-verify-smoke.sh`의 W 블록은 그대로 `OAOS_BIN`을 지우므로 W의 Rust 경로는 `verify-diff.sh`가 덮는다. Windows 빌드는 CI `build` 행렬이 확인한다.
