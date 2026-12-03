# ADR 0003 — 구현 언어 전환: 상시 서비스·공용 도구를 Rust로(완성도 우선)

- 상태: **승인(Accepted)** — 2026-11-29 마스터 승인(PR #46 병합 지시, §4 종료 코드 통일안 포함). `docs/architecture.md` §5.2(저장소 구조)·§7(로드맵)에 반영했다
- 날짜: 2026-11-29
- 관련: `bootstrap/lib/*`, `bootstrap/verify/*`, `editions/project/portal/server.py`, `editions/company/app/*`, `.github/workflows/*`
- 계기: 운영자의 개발 언어 기준 변경(2026-11-29) — 상시 실행 서비스·남이 설치하는 도구·비밀값/권한 코드는 Rust, AI·자동화·스킬 스크립트는 Python. OAOS 개편을 그 시범 과제로 지정

## 1. 문제

OAOS는 현재 Shell 75개, Python 28개, SQL 39개 파일로 구현돼 있다(main `173d0a4` 기준).

1. **3 OS 차이를 Shell이 떠안는다.** `bootstrap/lib/platform.sh`(708줄)가 Ubuntu·macOS·Windows 11 Git Bash의 도구 차이(`stat`·`chmod`·`sed`, BSD와 GNU 동작 차이)를 분기로 처리한다. 러너마다 다르게 터지는 결함을 단위 시험으로 막기 어렵다.
2. **상시 서비스가 인터프리터 위에서 돈다.** Project 포털(`portal/server.py`, 780줄)과 Company 콘솔(`console_app.py` 810줄 등)은 상시 실행 서비스인데, 대상 호스트의 `python3` 버전과 외부 패키지(`vault.py`의 `cryptography`)에 기대고 있다.
3. **비밀값·권한 코드의 실수 범위가 넓다.** Vault 키 회전, 승인 서명 검증, 비밀값 저장 도우미가 동적 타입 언어와 Shell에 흩어져 있다.
4. **구현과 시험이 아직 완성되지 않았다.** 그래서 지금의 동작을 그대로 옮기는 것은 목표가 아니다. 1차 현황 감사(2026-11-29, main `173d0a4`) 결과는 다음과 같다.

| 영역 | 확인한 사실 | 근거 |
|---|---|---|
| Company 선택 연동 C11~C14 | 단계 파일은 각 9줄로, 공용 `adapters.sh` 호출뿐이다. 단계별 verify 스크립트와 단계별 스모크가 없다(verify는 c01~c10·c16·c17·adapters만 있음) | `editions/company/stages/c1[1-4].sh`, `editions/company/verify/` |
| Company 연동 왕복 | OAuth 콜백과 Slack 이벤트 수신이 구현되지 않았고, 왕복 증거를 쓰는 주체가 없다 | `docs/company-design.md` §10 O3 |
| Company 런타임 거버넌스 | 정책·JIT·Vault·라우팅이 DB 수준에서만 강제되고, 런타임 비서 요청 경로가 이를 호출하지 않는다 | O2, ADR 0001(제안) |
| 성능 | 5/25/50명 부하 하네스가 없다 | O8 |
| 종료 코드 | Personal·Project verify는 `0 PASS·2 MANUAL·1 FAIL`이다. Company는 설치기 `0 applied·3 차단·1 오류`, 검증기 `0 verified·3 확인 대기·1 실패`다. 같은 "확인 대기"가 에디션에 따라 2와 3으로 다르다 | `docs/architecture.md` §2.5·§2.6, `docs/company-design.md` §9 |
| 시험 성격 | CI 스모크 23종은 모두 모의 환경이나 임시 DB 클러스터에서 돈다. 실설치(V 트랙)는 검증된 적이 없다 | `.github/workflows/*`, `docs/architecture.md` §7 |
| Personal 위키 | 7축 스키마는 구현되지 않았다 | `docs/architecture.md` §2.5 |
| Personal G4 | 대용량 파일·Local Bot API는 구현을 보류했다 | `docs/architecture.md` §2.4 |

## 2. 결정

| 구성 요소 | 개편 후 | 비고 |
|---|---|---|
| `bootstrap/lib` 공용 기능(플랫폼 판별·비밀값 저장·체크포인트·상태 파일)과 verify 판정 | **Rust 단일 CLI `oaos`** (`crates/oaos`) | 3 OS 동작을 코드 한 곳에서 처리하고 단위 시험을 붙인다 |
| Project 포털 | **Rust 서비스** | loopback 바인딩·SQLite 유지 |
| Company 콘솔·헬스·LLM 라우터·연동 어댑터·Vault | **Rust 서비스·라이브러리** | BUSL-1.1 크레이트로 분리 |
| Company 단계(`stages/*`)·read-back(`verify/*`)·마이그레이션 실행기 | **Rust**(2026-12-02 개정) | read-back SQL은 SQL로 둔다 |
| Company 거버넌스 Hermes 플러그인(ADR 0001 §3) | Python(Hermes 플러그인 인터페이스) | Rust 거버넌스 API를 부르는 얇은 클라이언트만 둔다 |
| `editions/*/install.sh` | ~~Shell 유지(얇게)~~ → **설치 단계 본문까지 Rust**(2026-12-02 개정) | 진입점 `install.sh`는 바이너리 내려받기 → SHA-256 확인 → `oaos install <에디션>` 실행만 남긴다. 단계 본문(외부 명령 호출 포함)도 `oaos`가 한다 |
| 스모크 시험 `bootstrap/tests/*` | Shell 유지 | 전환의 정답 역할. 전환 중에는 고치지 않는다 |
| `skills/*/scripts` | Python 유지 | Hermes 스킬은 에이전트가 읽고 고쳐 쓰는 도구 |
| DB 마이그레이션 | SQL 유지 | — |

**완성도 우선 원칙.** 전환은 지금의 동작을 그대로 옮기는 일이 아니다. 설계서가 정한 동작을 끝까지 완성하는 기회로 삼는다. 구성 요소마다 다음 순서로 진행한다.

1. **기능 명세**: 설계서·에디션 README에서 그 구성 요소가 해야 할 동작(정상·실패·차단·재실행)을 표로 뽑는다.
2. **차이 감사**: 현재 구현과 시험을 명세와 대조해 결함, 미구현, 시험 공백(모의만 있음, 실패 경로 없음)을 기록한다.
3. **시험 보강**: 명세 기준 시험을 먼저 쓴다. 현재 구현이 이 시험에 실패하면 결함으로 기록한다(옛 구현은 고치지 않아도 된다).
4. **Rust 구현**: 보강된 시험과 기존 스모크를 모두 통과시킨다. 기존 스모크가 명세와 다르면 근거를 적고 고친다. 검사를 약하게 만들거나 지우지는 않는다.
5. **측정**: RSS, 기동 시간, 바이너리 크기, 시험 수와 통과율을 옛 구현과 비교해 기록한다.

"URL 하나로 구축" 원칙은 그대로다. 최종 사용자는 Rust를 설치하지 않는다. 설치기는 미리 빌드한 바이너리를 체크섬으로 확인한 뒤 실행한다.

### 2.1 범위 개정 (2026-12-02 마스터 지시 — "전체 프로젝트를 Rust로 교체")

- 이전 결정은 설치 단계 본문·호스트 변경을 Shell에 남겼다(명세 `spec/oaos-cli.md` §9). 이를 바꿔 **OAOS가 실행하는 구현은 모두 Rust**로 옮긴다.
- 남기는 것(기술적 이유): SQL 마이그레이션·read-back SQL, Hermes가 요구하는 Python 플러그인 인터페이스(얇은 클라이언트), 스킬 문서와 스킬 스크립트(에이전트가 읽고 고치는 도구), 스모크 시험(두 구현을 비교하는 정답), "URL 하나로 구축"을 위한 최소 시작 스크립트(`install.sh`·`install.ps1` — 바이너리를 받아 확인하고 넘기기만 함).
- 순서: R2 마무리(v2.4.0 릴리스·lock) → Personal 설치기·verify → Project 설치기·verify·이전 → Company 단계·read-back·앱(R3, ADR 0001 구현 포함) → R4 옛 구현 제거.

## 3. 단계

| 단계 | 내용 | 완료 판정 |
|---|---|---|
| R0 | 이 ADR · Cargo workspace(`Cargo.toml`·`rust-toolchain.toml`·`deny.toml`) · `crates/oaos` 골격(`version`·`help`) · CI `rust.yml`(fmt·clippy·test·cargo-deny, 4개 대상 빌드·체크섬) | CI 통과, ADR 승인 |
| R1 | 포털: 기능 명세·차이 감사·시험 보강 후 Rust로 이전 | 명세 시험 + `project-portal-smoke.sh` 통과 · 3-OS CI 통과 · 측정 기록 |
| R2 | `bootstrap/lib` 공용 기능과 verify 판정을 `oaos`로 이전 · 종료 코드 통일(§4) · `install.sh` 축소 · 태그 릴리스에 바이너리·`SHA256SUMS`·아티팩트 증명 게시 | 명세 시험 + 설치·verify·Personal/Project 스모크 통과 · Windows Git Bash 러너 통과 |
| R3 | Company: 런타임 단일 진입점(ADR 0001 O2)을 Rust 서비스로 **새로 구현** · 콘솔·Vault·라우터 이전 · 설치기 C01~C18·read-back·증거 JSON 이전(R3-d, [단계 명세](../spec/company-stages.md)) · 구성원 프로필 C19(R3-e, ADR 0001 R3) · 연동 왕복(O3)과 C11~C14 단계별 verify·스모크 추가 · 부하 하네스(O8) | 명세 시험 + Company DB 스모크 통과 · Vault 키 회전·복구 드릴 통과 · O2·O3·O8 종료 |
| R4 | 운영 확인 후 옛 Python·Shell 구현 제거 · 설계서·에디션 README 현행화 | 제거 PR 병합 |

옛 구현은 새 구현이 운영에서 확인된 뒤 별도 PR로 지운다. 실기기 설치 검증(V 트랙)은 이 전환의 완료 조건에 넣지 않는다.

## 4. Rust 규칙 (이 저장소)

- 툴체인: `rust-toolchain.toml`로 버전 고정(현재 1.100.1), 에디션 2024. 갱신은 PR로 한다.
- 품질 검사(CI 필수): `cargo fmt --all --check` · `cargo clippy --all-targets --all-features --locked -- -D warnings` · `cargo test --all-features --locked` · `cargo deny check`.
- `unsafe_code = "forbid"`, `clippy::unwrap_used = "deny"`(workspace lint). 예외는 별도 ADR로만 연다.
- 의존성: crates.io만, git 의존성 금지. 라이선스는 `deny.toml` 허용 목록(MIT·0BSD·Apache-2.0·BSD·ISC·Zlib·Unicode-3.0)만. 새 크레이트는 PR에 이유를 적는다. `Cargo.lock`은 커밋한다.
- 배포 대상: `x86_64-unknown-linux-musl`·`aarch64-unknown-linux-musl`(정적 링크) · `aarch64-apple-darwin` · `x86_64-pc-windows-msvc`.
- 에이전트가 읽을 수 있게: 상태를 바꾸는 명령은 `--dry-run`(바꿀 내용만 출력)과 `--json`을 갖춘다.
- 종료 코드(제안, R2에서 모든 에디션에 적용): `0 PASS/verified` · `1 FAIL/오류` · `2 MANUAL(사람 확인 대기)` · `3 BLOCKED(게이트·선행 조건 차단)`. Personal·Project의 현재 의미는 그대로 두고, Company 검증기의 "확인 대기 3"만 2로 옮긴다. 옮기는 동안 Company 스크립트는 옛 코드를 함께 받아들인다.
- 비밀값은 표준입력으로만 받고, 담는 타입은 `Debug`·`Display`에서 값을 가린다.
- 라이선스 경계: Personal·Project 크레이트는 Apache-2.0, Company 크레이트는 BUSL-1.1(`editions/company` 규칙과 같음). Apache 크레이트는 BUSL 크레이트에 의존하지 않는다.

## 5. 대안과 기각 사유

| 대안 | 기각 사유 |
|---|---|
| Python·Shell 유지 | 1장의 세 문제가 그대로 남는다 |
| Go | 단일 바이너리 장점은 같지만, 비밀값·권한 코드에서 타입·소유권 검사 이점이 작고 운영자 개발 기준이 Rust로 정해졌다 |
| PyO3로 Python 안에 Rust 모듈 | 대상 호스트의 Python 의존이 남는다. 실측 병목에만 쓰는 방식으로 남겨 둔다 |
| 한 번에 전체 재작성 | 회귀 범위가 너무 넓다. 구성 요소별로 명세 → 시험 보강 → 전환 순서로 간다 |
| 기존 동작을 그대로 옮기고 결함은 나중에 고침 | 옛 결함이 새 구현에 굳는다. 시험이 명세 대신 결함을 지키게 된다 |

## 6. 위험·한계

- 바이너리는 에이전트가 안을 읽을 수 없다 → `--dry-run`·`--json`·`--help` 의무화(§4).
- 빌드 시간과 CI 시간이 늘어난다 → 빌드는 `check` 통과 뒤에만 돌린다.
- Rust 코드를 유지보수할 인력 → R1·R2 결과로 운영자가 확대 여부를 판단한다.
- 크로스 플랫폼 빌드 결함 → 대상마다 해당 OS 러너에서 네이티브 빌드하고 바이너리를 직접 실행해 확인한다.
