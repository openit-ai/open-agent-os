<!-- SPDX-License-Identifier: BUSL-1.1 -->
<!-- Company edition: see LICENSE-COMPANY at the repository root. -->
# Company 도구 `oaos-company` 명세 — Vault·Project→Company 이전 (ADR 0003 R3-a)

- 상태: 구현(R3-a, 2026-12-03). 옛 구현(`editions/company/app/vault.py`, `bootstrap/migrate/project-to-company.sh`)은 대체 경로로 남는다. 제거는 R4.
- 관련: [ADR 0003](../adr/0003-rust-language-transition.md) §2.1·§3 R3·§4, [ADR 0001](../adr/0001-company-runtime-governance.md), [Company 설계](../company-design.md) O4·O5·O7, [Company README](../../editions/company/README.md), `docs/spec/oaos-cli.md` §11(바이너리 공급)·§19(D-P3 최초 기록, R2 8단계 PR).
- 이 문서는 `docs/spec/oaos-cli.md`의 "§20. R3-a Company 크레이트·Vault·이전"에 해당한다. Apache-2.0 명세와 라이선스가 다른 Company 코드를 다루므로 파일을 나눴다.

## 20. R3-a Company 크레이트·Vault·이전

### 20.1 옮긴 것

| 옛 구현 | Rust | 같은 것 |
|---|---|---|
| `editions/company/app/vault.py` 명령줄 | `oaos-company vault ensure-key ENV` · `check-key ENV` · `check-usage ENV` · `rotate ENV KEY_BACKUP_DIR` · `check-backup LIVE RESTORED [DATABASE]` | 하위 명령·인자 개수 규칙(틀리면 출력 없이 1), 표준출력 문구, 표준오류 문구(`C05 vault key setup failed.`·`Vault key rotation stopped: <이유>.`·`Vault key usage check failed: <이유>.`·`Vault key backup restore check failed.`), 종료 코드(0 완료·3 키/파일/DB 확인 실패 또는 회전 대기·1 사용법), 키 파일 형식과 다시 쓰기 방식, 키 백업 디렉터리 구조, 봉투 형식, `psql` 호출 |
| `bootstrap/migrate/project-to-company.sh` | `oaos-company migrate project-to-company --source user@host [--dry-run] [--include-config] [--help]` | 옵션·사용법 원문(단위 시험이 Shell heredoc과 대조)·출력·종료 코드(0 이전·계획, 3 원본 없음·도구 없음, 1 오류)·외부 명령(`ssh -o BatchMode=yes -- HOST 'test -e|-d "$HOME/…"'`, `rsync -a -e 'ssh -o BatchMode=yes' --`, 원격 `python3 -I -` + `export-candidates.py` 표준입력, `git -C … log -1`) |

- 크레이트: `crates/oaos-company`(바이너리 `oaos-company`), **`license = "BUSL-1.1"`**(워크스페이스 기본 Apache-2.0을 이 크레이트만 덮어씀), 소스마다 `SPDX-License-Identifier: BUSL-1.1` 머리말. Apache 크레이트(`oaos`·`oaos-env`·`oaos-portal`)는 이 크레이트에 의존하지 않는다(CI `rust.yml` `company` 작업이 `cargo tree`로 확인).
- 의존성(모두 `deny.toml` 허용 라이선스): `aes-gcm` 0.11(RustCrypto, Apache-2.0 OR MIT, 기능 `aes`·`alloc`만), `base64`, `getrandom`(nonce·키·임시 이름), `subtle`(상수 시간 비교), `serde_json`(후보 JSON 확인), `rustix`(`O_NOFOLLOW`·`getuid`).
- `deny.toml`: `[[licenses.exceptions]] crate = "oaos-company" allow = ["BUSL-1.1"]`을 두고 `[licenses.private] ignore`를 `true`→`false`로 바꿨다. 이제 워크스페이스 크레이트도 허용 목록으로 검사되고, BUSL-1.1은 이 크레이트에만 허용된다(예외를 지우면 `licenses FAILED`, 직접 확인). 서드파티 정책은 그대로다.
- Linux 전용: Company 서버는 Ubuntu다. 다른 OS에서는 `version` 외 모든 명령이 3(BLOCKED)이다. 릴리스(`release.yml`)는 `x86_64`/`aarch64` Linux musl에서 `oaos-company-<대상>`을 만들어 직접 실행해 보고, `SHA256SUMS`·`oaos-bin.lock`에 넣는다(두 대상 모두 들어갔는지 확인하는 단계 추가).

### 20.2 Vault 동작 규칙 (V-01..V-07)

| ID | 규칙 | 시험 |
|---|---|---|
| V-01 | 명령·인자 개수가 맞지 않으면 아무것도 출력하지 않고 1 | diff 9건 |
| V-02 | 키 파일: 0600 일반 파일(심볼릭 링크 거부, `O_NOFOLLOW`), 본인 소유, 상위 디렉터리 0700(특수 비트 포함 비교). 줄 나누기는 Python `str.splitlines()`(`\r\n`·`\r`·`\v`·`\f`·`\x1c`~`\x1e`·`\x85`·` `·` `), 값 다듬기는 `str.strip()`(유니코드 공백 + `\x1c`~`\x1f`). 키는 엄격 base64(표준 문자·정규 패딩, 마지막 글자의 남는 비트 허용 — Python `validate=True`와 같음) 32바이트. 이름 `OAOS_COMPANY_VAULT_KEY_V<n>`(앞자리 0 금지, n≥1), 중복 금지, `…_CURRENT`는 한 번만. 다시 쓸 때는 같은 디렉터리의 `.env-XXXXXXXX`(0600)에 `"\n".join(lines) + "\n"`을 쓰고 fsync 후 rename | diff 30개 파일 × 4명령(BOM·잘못된 UTF-8·CRLF·유니코드 공백·`\x1c`·링크·디렉터리·없음·상대 경로 포함) |
| V-03 | `ensure-key`: 키가 하나라도 있으면 검사만(퇴역 버전을 되살리지 않음), 키 없이 `CURRENT`만 있으면 3, 아니면 V1을 덧붙인다 | diff, 서로가 만든 파일을 읽고 바꾸지 않음 |
| V-04 | 봉투: AES-256-GCM, 12바이트 무작위 nonce, 암호문 뒤 16바이트 태그(Python `AESGCM`과 같은 배치). AAD = 조직·owner·공급자·목적을 NUL로 잇고 `key_version=<n>`을 붙임. V1은 버전 없는 옛 AAD로도 열림 | Rust 단위 시험(Python `cryptography` 46으로 만든 고정 벡터), diff(Python이 봉인한 옛 V1·버전 V1 행을 Rust가 회전 → Python이 염) |
| V-05 | `rotate`: 회전 중이 아니면 n+1 키를 넣고 현재로 지정한 뒤 **어느 행보다 먼저** `vault-rotate-<UTC>.XXXXXXXX/company.env`(0700/0600)로 백업 → 100건씩 재봉인(배치당 `psql` 한 트랜잭션, `vault_rekey_secret`) → `vault_key_usage()`에서 옛 버전 행이 0일 때만 옛 키를 지우고 `vault-retired-*` 백업. 남으면 `pending`(3), 다시 실행하면 이어서 함 | diff(같은 시작 상태를 두 구현이 회전: 출력·키 파일 형태·백업·행 버전·`psql` 호출 일치), 연쇄 Rust V2 → Python V3 → Rust V4 |
| V-06 | 유지보수 로그인: `psql -X -q -A -t -F $'\x1f' -v ON_ERROR_STOP=1 --single-transaction`, 환경의 `PG*`를 모두 지우고 `PGHOST=PGHOSTADDR=127.0.0.1`·`PGPORT`(파일 → 환경 → 5432)·`PGUSER=oaos_company_maint`·`PGDATABASE`(인자 → 파일 → 환경)·`PGPASSFILE=~/.config/oaos-company/db-jobs.pgpass`·`PGCONNECT_TIMEOUT=10`. DB 이름·포트 형식이 틀리면 3 | diff(pending·재개·열리지 않는 봉투·`psql` 실패·`check-usage`·설정 오류·환경 대체, `PGOPTIONS` 누출 없음) |
| V-07 | `check-backup`: 운영 파일의 모든 키 버전이 복원 파일에 같은 값으로 있는지 **상수 시간 비교**(Python `hmac.compare_digest`, Rust `subtle::ConstantTimeEq`), 복원 현재 키로 AES-GCM 카나리, DB 인자가 있으면 복원 사본의 모든 활성 자격을 1000건씩 열어 본다. 출력은 버전 목록과 개수뿐 | diff 11건(빠진 키·다른 키·추가 키·새 현재 키·권한·DB 행·`''`) |

### 20.3 이전 동작 규칙 (M-01..M-06)

| ID | 규칙 | 시험 |
|---|---|---|
| M-01 | 옵션은 Shell `while` 순서대로 읽는다(`--bogus --help`는 1, `--help --bogus`는 0). 원본 형식 `^[A-Za-z_][A-Za-z0-9_.-]*@[A-Za-z0-9][A-Za-z0-9.-]*$`. `--help`는 HOME 없이도 된다. HOME이 비면 `HOME is required.`(1) | diff 10건 + HOME 2건 |
| M-02 | 드라이런은 외부 호출 없이 계획만. 디렉터리는 끝 슬래시로 내용 복사(`wiki/wiki` 중첩 방지). 기존 대상은 `.backup-<UTC>`로 보존 | diff(호출 기록은 정렬 비교 — M-05의 순서 차이) |
| M-03 | 포털이 있으면 승인 신청자를 `~/.config/oaos-company/member-candidates.json`(0600, 디렉터리 0700)로 내보낸다. 결과가 `{"candidates": …}`가 아니면 임시 파일을 지우고 WARN | diff(성공, 깨진 portal.db) |
| M-04 | `rsync`·`ssh`가 없으면 3 | diff 2건 |
| M-05 | **D-P3 수정(Rust만)**: 모든 원본 `test -e` → 모든 항목을 `.incoming-<UTC>-<pid>`로 전송 → 백업 경로 확인 → 그 뒤에만 교체. 전송이 실패하면 받아 둔 임시 경로를 모두 지우고 1 | diff: 원본 하나 없음(3)·전송 실패(1)에서 Rust HOME 변화 없음·`rsync` 0회, Shell은 앞 항목이 이미 바뀐 것을 기록 |
| M-06 | Shell 위임: `project-to-company.sh` 맨 앞에서 `platform.sh`·`oaos-bin.sh`를 읽고 `oaos_company_bin_for migrate project-to-company`가 바이너리를 찾으면 `OAOS_REPO_ROOT`를 내보내고 같은 인자로 `exec`(PR #67 `oaos_install_delegate`와 같은 방식, 드라이런은 내려받지 않음, `OAOS_COMPANY_SHELL=1`이면 Shell). 바이너리를 직접 실행하면 `export-candidates.py`는 `OAOS_REPO_ROOT` 또는 현재 디렉터리와 그 상위에서 찾는다 | 호출 기록 래퍼: diff의 Rust 실행 22회 모두 위임 |

### 20.4 호출 위치 연결

- `editions/company/lib/company.sh`에 `company_vault_bin`·`company_vault`를 두었다. 검증된 `oaos-company`의 `help`에 `oaos-company vault <명령>`이 있으면 바이너리를, 아니면 `python3 app/vault.py`를 같은 인자로 부른다. 바이너리 조회는 **서브셸 안에서만** `platform.sh`·`oaos-bin.sh`를 읽는다 — `company.sh`가 이 둘을 전역으로 읽으면 `common.sh`의 `oaos_state_bin`·`redact`가 Company 실행에서도 `oaos` 바이너리를 찾기 시작해 상태 파일 처리와 네트워크 접근(릴리스 내려받기)이 바뀌기 때문이다.
- 사용처: `stages/c05.sh`(`ensure-key`·`check-key`; 바이너리가 Vault를 맡으면 Python `cryptography` 게이트를 건너뜀), `verify/c05-verify.sh`(`check-key`·`check-usage`), `stages/c17.sh`(`check-backup`). Vault를 import하는 다른 Python은 없다(`integration_adapters.py`는 Vault를 부르지 않음, 직접 확인).
- `bootstrap/lib/oaos-bin.sh`: `oaos_bin_asset`이 `oaos-company`(Linux musl만)를 알고, `OAOS_COMPANY_BIN` 재정의와 `oaos_company_bin_for WORDS`(한 번 해석·내보냄, `oaos_bin_for`와 같은 방식)를 더했다. `oaos-bin-smoke.sh`에 확인 4건을 더했다.
- 스모크 스위치 `SMOKE_OAOS_COMPANY_BIN`(→ `OAOS_COMPANY_BIN`): `company-c05-smoke.sh`·`company-c17-smoke.sh`(직접 부르던 `python3 vault.py`도 `vault_cli` 배열로 바꿔 같은 경로를 탐)·`project-to-company-migrate-smoke.sh`. 세 스모크는 `OAOS_BIN_OFFLINE=1`을 내보내 네트워크 없이 돈다. 검사 문장은 바꾸거나 지우지 않았다.

### 20.5 결함과 차이 (직접 재현)

- **D-P3(Rust에서 수정, Shell 그대로)**: Shell은 원본 확인과 교체를 항목마다 번갈아 한다. `MEMORY.md`만 없는 원본 → Shell은 `data/wiki`·`SOUL.md`·`USER.md`를 바꾼 뒤 3. 전송 실패(USER.md) → Shell은 앞 항목을 바꾼 채 1로 끝나고 `.incoming-*`가 남는다. Rust는 두 경우 모두 HOME이 그대로다(`company-migrate-diff.sh` M-05가 두 구현의 결과를 함께 기록).
- **V-D1(Rust에서 거부, Python 그대로)**: Python은 `str.isdigit()`·`int()`가 비ASCII 숫자를 받아 `OAOS_COMPANY_VAULT_KEY_CURRENT=٢`(아랍-인도 숫자 2)를 현재 버전 2로 읽는다(재현: `check-key` Python 0, Rust 3). `PGPORT`도 같다. Rust는 ASCII 숫자만 받는다. 이 도구가 쓰는 파일에는 나오지 않는 입력이다.
- **V-D2(범위 제한)**: 키 버전·개수는 i64 범위만 받는다(Python은 크기 제한이 없지만 PostgreSQL `key_version`은 integer라 그런 파일은 어차피 쓸 수 없다). DB에서 읽은 base64가 정규형이 아니면(psql 출력은 항상 정규형) Python의 느슨한 해석과 다를 수 있다.
- **V-D3(오류 문구)**: `rotate`·`check-usage`가 보여 주는 이유 문구는 Python `str(exc)`를 따른다(`[Errno 2] No such file or directory: 'path'`, `'utf-8' codec can't decode byte 0xff in position 0: invalid start byte`, `invalid literal for int() …`, `not enough values to unpack …`). 흔한 errno는 glibc 문구 표로 맞췄고(정적 musl 바이너리의 `strerror`가 다르기 때문), 표에 없는 드문 OS 오류는 문구가 다를 수 있다(종료 코드는 같음). diff 시험의 30개 손상 파일에서는 모두 바이트 단위로 같았다.
- **의도한 차이**: ① 이전의 외부 호출 순서(M-05): Rust는 `test -e`를 모두 먼저 부른다(호출 집합은 같음). ② 후보 JSON 확인·개수 세기를 로컬 `python3 -I -c` 대신 프로세스 안에서 한다(같은 판정: 최상위 객체에 `candidates`, 개수는 Python `len()` 규칙). 원격 Project 호스트의 `python3 -I -` 내보내기는 그대로다. ③ ADR 0003 §4의 `--dry-run`·`--json`은 Vault 명령에 넣지 않았다 — `vault.py`와 같은 명령줄이 이 단계의 계약이다(`rotate`의 계획 출력은 R3 후속 과제).
- 평문·키를 출력하는 명령은 없다. 키를 담는 타입은 `Debug`에서 값을 가리고 해제 시 0으로 덮는다.

### 20.6 남은 것 (Python·Shell)

- `editions/company/app/vault.py`(대체 경로, 스모크 픽스처가 봉인에 import), `bootstrap/migrate/project-to-company.sh` 본문(대체 경로, D-P3 그대로), 나머지 Company 앱(`console*.py`·`health.py`·`llm_router.py`·`integration_adapters.py`·`db-jobs.py`·`env-key.py`·`nginx-paths.py`·`project_api.py`·`evidence.py`), 단계·read-back Shell(`stages/*`·`verify/*`·`lib/*`), 백업·유지보수 스크립트. R3 후속 PR에서 옮기고 R4에서 지운다.
- 현재 lock(`v2.4.0`)에는 `oaos-company`가 없다. 새 릴리스 lock이 들어오기 전까지 실제 설치는 Python·Shell을 쓴다.

### 20.7 시험

- Rust 단위 시험 11개(Python `splitlines`·`strip`·`int`·`repr`·`dirname`, 고정 AES-GCM 벡터, 결속·nonce·버전 인증, 옛 V1, 키 파일 파싱, 이전 사용법 원문 대조·옵션·원본 형식).
- `bootstrap/tests/company-vault-diff.sh`(146건 일치, DB 없이 가짜 `psql`): 시험 안에서 만든 키만 쓰고 키 값을 출력하지 않는다. 변이 확인: 출력·종료 코드를 바꾼 래퍼는 첫 대조에서 실패한다.
- `bootstrap/tests/company-migrate-diff.sh`(20건, D-P3 기록 2건 포함; Rust 실행 22회 모두 위임).
- Company 스모크 14종(`company-smoke.yml`과 같은 목록, DB 11종은 `pg_virtualenv`)·`project-to-company-migrate-smoke.sh`: Python·Shell 경로와 바이너리 경로(`SMOKE_OAOS_COMPANY_BIN`, 호출 기록 래퍼) 모두 통과. CI: `company-smoke.yml`에 바이너리 경로 작업(`company-smoke-rust`, 호출 기록 확인 포함), `rust.yml`에 `company` 작업(의존 경계·두 diff·이전 스모크 바이너리 경로)과 빌드 산출물.
