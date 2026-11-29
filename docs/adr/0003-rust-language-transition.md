# ADR 0003 — 구현 언어 전환: 상시 서비스·공용 도구를 Rust로

- 상태: **제안(Proposed)** — 마스터 승인 대기. 승인되면 `docs/architecture.md` §5.2(저장소 구조)와 로드맵에 반영한다
- 날짜: 2026-11-29
- 관련: `bootstrap/lib/*`, `bootstrap/verify/*`, `editions/project/portal/server.py`, `editions/company/app/*`, `.github/workflows/*`
- 계기: 운영자의 개발 언어 기준 변경(2026-11-29) — 상시 실행 서비스·남이 설치하는 도구·비밀값/권한 코드는 Rust, AI·자동화·스킬 스크립트는 Python. OAOS 개편을 그 시범 과제로 지정

## 1. 문제

OAOS는 현재 Shell 75개, Python 28개, SQL 39개 파일로 구현돼 있다(main `173d0a4` 기준).

1. **3 OS 차이를 Shell이 떠안는다.** `bootstrap/lib/platform.sh`(708줄)가 Ubuntu·macOS·Windows 11 Git Bash의 도구 차이(`stat`·`chmod`·`sed`, BSD와 GNU 동작 차이)를 분기로 처리한다. 러너마다 다르게 터지는 결함을 단위 시험으로 막기 어렵다.
2. **상시 서비스가 인터프리터 위에서 돈다.** Project 포털(`portal/server.py`, 780줄)과 Company 콘솔(`console_app.py` 810줄 등)은 상시 실행 서비스인데, 대상 호스트의 `python3` 버전과 외부 패키지(`vault.py`의 `cryptography`)에 기대고 있다.
3. **비밀값·권한 코드의 실수 범위가 넓다.** Vault 키 회전, 승인 서명 검증, 비밀값 저장 도우미가 동적 타입 언어와 Shell에 흩어져 있다.

## 2. 결정

| 구성 요소 | 개편 후 | 비고 |
|---|---|---|
| `bootstrap/lib` 공용 기능(플랫폼 판별·비밀값 저장·체크포인트·상태 파일)과 verify 판정 | **Rust 단일 CLI `oaos`** (`crates/oaos`) | 3 OS 동작을 코드 한 곳에서 처리하고 단위 시험을 붙인다 |
| Project 포털 | **Rust 서비스** | loopback 바인딩·SQLite 유지 |
| Company 콘솔·헬스·LLM 라우터·연동 어댑터·Vault | **Rust 서비스·라이브러리** | BUSL-1.1 크레이트로 분리 |
| `editions/*/install.sh` | Shell 유지(얇게) | 바이너리 내려받기 → SHA-256 확인 → `oaos` 실행만 남긴다 |
| 스모크 시험 `bootstrap/tests/*` | Shell 유지 | 전환의 정답 역할. 전환 중에는 고치지 않는다 |
| `skills/*/scripts` | Python 유지 | Hermes 스킬은 에이전트가 읽고 고쳐 쓰는 도구 |
| DB 마이그레이션 | SQL 유지 | — |

"URL 하나로 구축" 원칙은 그대로다. 최종 사용자는 Rust를 설치하지 않는다. 설치기는 미리 빌드한 바이너리를 체크섬으로 확인한 뒤 실행한다.

## 3. 단계

| 단계 | 내용 | 완료 판정 |
|---|---|---|
| R0 | 이 ADR · Cargo workspace(`Cargo.toml`·`rust-toolchain.toml`·`deny.toml`) · `crates/oaos` 골격(`version`·`help`) · CI `rust.yml`(fmt·clippy·test·cargo-deny, 4개 대상 빌드·체크섬) | CI 통과, ADR 승인 |
| R1 | 포털을 Rust로 이전 | `project-portal-smoke.sh` 무수정 통과 · 3-OS CI 통과 · Python 대비 RSS·기동 시간·크기 측정 기록 |
| R2 | `bootstrap/lib` 공용 기능을 `oaos`로 이전 · `install.sh` 축소 · 태그 릴리스에 바이너리·`SHA256SUMS`·아티팩트 증명 게시 | 설치·verify·Personal/Project 스모크 무수정 통과 · Windows Git Bash 러너 통과 |
| R3 | Company 콘솔·Vault·라우터·어댑터 이전 | Company DB 스모크 11종 무수정 통과 · Vault 키 회전·복구 드릴 통과 |
| R4 | 운영 확인 후 옛 Python·Shell 구현 제거 · 설계서·에디션 README 현행화 | 제거 PR 병합 |

옛 구현은 새 구현이 운영에서 확인된 뒤 별도 PR로 지운다. 실기기 설치 검증(V 트랙)은 이 전환의 완료 조건에 넣지 않는다.

## 4. Rust 규칙 (이 저장소)

- 툴체인: `rust-toolchain.toml`로 버전 고정(현재 1.100.1), 에디션 2024. 갱신은 PR로 한다.
- 품질 검사(CI 필수): `cargo fmt --all --check` · `cargo clippy --all-targets --all-features --locked -- -D warnings` · `cargo test --all-features --locked` · `cargo deny check`.
- `unsafe_code = "forbid"`, `clippy::unwrap_used = "deny"`(workspace lint). 예외는 별도 ADR로만 연다.
- 의존성: crates.io만, git 의존성 금지. 라이선스는 `deny.toml` 허용 목록(MIT·Apache-2.0·BSD·ISC·Zlib·Unicode-3.0)만. 새 크레이트는 PR에 이유를 적는다. `Cargo.lock`은 커밋한다.
- 배포 대상: `x86_64-unknown-linux-musl`·`aarch64-unknown-linux-musl`(정적 링크) · `aarch64-apple-darwin` · `x86_64-pc-windows-msvc`.
- 에이전트가 읽을 수 있게: 상태를 바꾸는 명령은 `--dry-run`(바꿀 내용만 출력)과 `--json`을 갖춘다. 종료 코드는 verify 규칙(0 PASS · 2 MANUAL · 1 FAIL)을 따른다.
- 비밀값은 표준입력으로만 받고, 담는 타입은 `Debug`·`Display`에서 값을 가린다.
- 라이선스 경계: Personal·Project 크레이트는 Apache-2.0, Company 크레이트는 BUSL-1.1(`editions/company` 규칙과 같음). Apache 크레이트는 BUSL 크레이트에 의존하지 않는다.

## 5. 대안과 기각 사유

| 대안 | 기각 사유 |
|---|---|
| Python·Shell 유지 | 1장의 세 문제가 그대로 남는다 |
| Go | 단일 바이너리 장점은 같지만, 비밀값·권한 코드에서 타입·소유권 검사 이점이 작고 운영자 개발 기준이 Rust로 정해졌다 |
| PyO3로 Python 안에 Rust 모듈 | 대상 호스트의 Python 의존이 남는다. 실측 병목에만 쓰는 방식으로 남겨 둔다 |
| 한 번에 전체 재작성 | 회귀 범위가 너무 넓다. 기존 스모크를 정답으로 단계별 전환한다 |

## 6. 위험·한계

- 바이너리는 에이전트가 안을 읽을 수 없다 → `--dry-run`·`--json`·`--help` 의무화(§4).
- 빌드 시간과 CI 시간이 늘어난다 → 빌드는 `check` 통과 뒤에만 돌린다.
- Rust 코드를 유지보수할 인력 → R1·R2 결과로 운영자가 확대 여부를 판단한다.
- 크로스 플랫폼 빌드 결함 → 대상마다 해당 OS 러너에서 네이티브 빌드하고 바이너리를 직접 실행해 확인한다.
