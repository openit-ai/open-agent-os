<!-- SPDX-License-Identifier: BUSL-1.1 -->
<!-- Company edition: see LICENSE-COMPANY at the repository root. -->
# Company Edition — 5~50인 기업용 에이전트 OS

> 구성원마다 개인 에이전트를, 회사에는 거버넌스를. 중소기업(5~50인)을 위한 자체 운영형 AI 업무 기반.

[← README로 돌아가기](../../README.md) · [쿡북](../../docs/cookbook.md) · [FAQ](../../docs/faq.md)

## 이런 분께

- 구성원 전체에 AI 비서를 주되, 데이터·권한·감사는 회사가 통제하고 싶은 기업
- 사내 지식이 권한을 지키며 검색되는 시스템이 필요한 기업
- 외부 SaaS에 회사 데이터를 맡기지 않고 자체 운영하려는 기업

## 구성

**Project 기반 + 거버넌스 레이어**

- 구성원별 개인 에이전트 — 각자 하네스(SOUL/USER/MEMORY)와 지식
- 정책 + 승인 — 허용 도구·행동 범위, 파괴적 작업은 관리자 JIT 승인
- 감사 원장 — 누가·언제·무엇을 했는지 기록
- Secret Vault — 시크릿 중앙 관리
- 권한 인식 지식 인덱스 — ACL을 지키는 사내 검색(RAG)
- 관리 콘솔 — 구성원·정책·상태 관리
- 멀티 LLM 라우팅 — 민감·고난도는 상위 모델, 일상은 저가 모델

**선택 연동** (이미 쓰는 서비스에 연결 — 추가 구독 아님)

- Slack · Notion · Google Workspace · Microsoft 365

## 설치 흐름 — 필수 게이트 9개 + 선택

```text
선택  에디션 선택          "Company로 진행할까요?"
G1  LLM 플랜             가입 링크 → 키 붙여넣기
G2  Telegram 봇 토큰     @BotFather 토큰 붙여넣기
G3  Telegram 사용자 ID   숫자 ID 붙여넣기
G0·G6  VPS + 도메인      구매 → IP·도메인 전달
G7  Mattermost 관리자    초기 관리자 계정 생성
G8  Outline API 토큰     관리자 가입 → API 토큰 붙여넣기
G9  봇 메일함            전용 메일 계정 → 앱 비밀번호
G10 관리 콘솔            초기 관리자·구성원 매핑
G11·G12 (선택) 연동      Workspace/365 또는 Slack/Notion
G13 (선택) 멀티 LLM     추가 모델 API 키
────────────────────────
이후: 설치 → 거버넌스 셋업 → 구성원 등록 → 검증 → 보고
```

## 비용

| 항목 | 비용 |
|---|---|
| Project 비용 일체 | LLM 월 약 $10 + VPS + 도메인 |
| 거버넌스 레이어 | 오픈소스 기반 — 동일 서버에서 시작 가능 |
| Slack·Notion·Workspace·365 | **기존 지출** — 연동만, 추가 비용 아님 |
| 추가 구독 | 없음 |

## 기반: Project 운영 패턴·기존 자산 선별 흡수

Company 에디션은 Project의 단일 서버·systemd 운영 패턴을 승계합니다. 별도 플랫폼의 개인 에이전트·개인 위키·지식 인덱스·정책·승인·감사·Vault·관리 콘솔은 공개·이식 적합성을 확인해 필요한 부분만 Company 레이어로 선별 흡수합니다. Docker·Kubernetes 배포 경로는 흡수하지 않습니다.

- [설계서](../../docs/architecture.md) — 3-에디션 설계(정본)

## C02: E 검증 인스턴스 단일 서버 배포

C02는 [Company 설계 §3·§9](../../docs/company-design.md)를 따릅니다. C01을 E에서 `verified`로 확인한 다음, **기존 Project 게이트웨이와 다른 비권한 Company 계정**으로 실행합니다. Ubuntu LTS, 실행 가능한 `systemctl --user`, 기존 TLS nginx vhost와 certbot 갱신 타이머, 분리된 E PostgreSQL, 설치 전 DB 백업과 원복 디렉터리가 필요합니다. 새 서버나 구독이 필요하면 승인 전 설치를 중단합니다.

다음 값은 E 운영자가 환경에 설정합니다. 경로는 미리 생성하고 Company 계정에 쓰기 권한을 부여합니다. 모든 백업·원복 디렉터리는 `0700`이어야 합니다. 비밀값은 명령 인수나 이 환경변수 목록에 넣지 않습니다.

```bash
export OAOS_COMPANY_USER="$(id -un)" OAOS_COMPANY_E_ID=E-example
export PGDATABASE=company_e PGHOST=127.0.0.1
export OAOS_COMPANY_HTTPS_ORIGIN=https://e.example.test
export OAOS_COMPANY_NGINX_VHOST=/etc/nginx/sites-available/oaos-portal.conf
export OAOS_COMPANY_BACKUP_DIR=/srv/oaos-company-e/backups
export OAOS_COMPANY_KEY_BACKUP_DIR=/srv/oaos-company-e/key-backups
export OAOS_COMPANY_ROLLBACK_DIR=/srv/oaos-company-e/rollback
bash editions/company/install.sh --stage c02 --dry-run
bash editions/company/install.sh --stage c02
bash editions/company/install.sh --status
```

설치기는 매 실행 전 E DB의 일관 덤프(로컬 postgres 유지보수 계정 경로; FORCE RLS 때문에 앱 역할로는 덤프할 수 없음)와 기존 nginx vhost를 원복 디렉터리에 보존합니다. `.env`는 Company 계정의 `~/.config/oaos-company`에 `0700` 디렉터리·`0600` 파일로 생성됩니다. 재부팅 후 검증에 필요한 비밀 아닌 E 설정값은 같은 디렉터리의 `deployment.conf`에 `0600`으로 보관합니다. 이후 Phase의 자격과 마스터 키는 `.env`에만 안전하게 등록합니다. C02 자체는 비밀값을 생성하지 않습니다. `oaos-company.service`는 `127.0.0.1:8765`의 `/company/health`만 응답하는 표준 라이브러리 기반 임시 프로세스이며, C09가 같은 유닛을 관리 콘솔 프로세스로 교체합니다. 업무 API·인증·OAuth 기능의 나머지는 후속 Phase의 구현 대상입니다. 백업 타이머는 매일 **전용 읽기 전용 백업 역할** `oaos_company_backup`(LOGIN·BYPASSRLS, PostgreSQL 14+는 `pg_read_all_data`, 그 이하는 Company 스키마 SELECT만; 쓰기 권한·다른 역할 소속 없음)으로 loopback TCP에 접속해 DB를 덤프(`pg_restore --list`로 읽기 확인)하고 Company 상태와 함께 저장하며, `.env` 사본은 별도 제한 디렉터리에 둡니다. 보존은 일일 7개 + 주간 4개이고 디렉터리 `0700`·파일 `0600`입니다. 작업 역할의 비밀번호는 Company 계정 소유 libpq 비밀번호 파일 `~/.config/oaos-company/db-jobs.pgpass`(`0600`)에만 있고, 설치기는 역할 생성(`migrations/db-jobs.sql`)과 SCRAM 검증자 설정만 유지보수 계정 psql의 표준 입력으로 보냅니다(비밀번호는 명령 인수·출력·서버 로그에 남지 않음). 백업 작업은 root·postgres 계정을 쓰지 않으므로 유닛은 `NoNewPrivileges=yes`·`PrivateTmp=yes`·`ProtectSystem=strict`·`ProtectHome=read-only`·`RestrictSUIDSGID=yes`·`LockPersonality=yes`이고 쓰기는 두 백업 디렉터리(`ReadWritePaths`)뿐입니다. C02 read-back은 유닛 강화 항목과 작업 스크립트의 권한 상승(sudo·runuser·su) 부재, 비밀번호 파일 `0600`을 확인하고 실제 백업 유닛을 실행해 새 `last-success`·읽을 수 있는 덤프·권한을 확인합니다.

**pg_hba.** 작업 역할은 `127.0.0.1` TCP 비밀번호(SCRAM) 인증을 씁니다. Ubuntu 기본 `pg_hba.conf`(`host all all 127.0.0.1/32 scram-sha-256`)에서는 변경이 필요 없으며 **설치기는 pg_hba를 수정하지 않습니다.** E의 pg_hba가 loopback 비밀번호 인증을 막으면 C02(와 이후 Phase)가 작업 역할 로그인 확인에서 종료 코드 `3`으로 차단됩니다. 그때 운영자가 `pg_hba.conf`를 백업한 뒤 `host <PGDATABASE와 복구 드릴 DB> oaos_company_backup,oaos_company_maint 127.0.0.1/32 scram-sha-256` 한 줄을 기존 거부 규칙보다 앞에 추가하고 `pg_ctlcluster <버전> main reload`로 반영합니다(원복은 백업 파일 복원 + reload).

**DB 역할 분리.** C03부터 마이그레이션은 로컬 postgres 유지보수 경로에서 NOLOGIN 소유 역할 `oaos_company_owner`로 적용됩니다(`OAOS_COMPANY_DB_OWNER`로 이름 변경 가능). 설치기·콘솔·서비스가 쓰는 libpq 역할(`PGUSER`)은 Company 객체를 소유하지 않고 `oaos_company_runtime` 그룹을 통해 RLS 아래 DML만, 감사 행은 SELECT/INSERT만 가집니다. 이미 설치된 E는 다음 Phase 실행 시 `db-roles.sql`이 기존 객체 소유권을 넘기고 보정 마이그레이션 013이 권한을 정리합니다. 013 이후 번호의 마이그레이션은 기준 버전을 고치는 **보정(amendment)**이며, 그 기준 버전을 적용하는 Phase와 이후 Phase가 함께 적용합니다.

원복이 필요하면 해당 실행의 `rollback/c02-날짜.난수` 스냅샷에서 nginx vhost와 기존 유닛·앱 파일을 복원하고 `nginx -t` 뒤 reload합니다. DB 덤프는 E의 분리된 복구 대상에만 복원하며, 자동 역마이그레이션이나 운영 Project DB 덮어쓰기는 하지 않습니다. DB 복구 시험(키 백업 복원·RTO 4시간 실측 포함)과 24시간 이내 백업은 C17 read-back이 확인합니다.

nginx는 지정한 **기존 HTTPS server block**에 `/company/`와 `/company/oauth/callback`만 추가합니다. `nginx -t` 또는 reload가 실패하면 설치 전 vhost를 복원합니다. 인증서 만료와 갱신 타이머, linger 상태를 read-back합니다. DB·Redis·Company 포트가 외부 주소에 바인딩되어 있으면 차단합니다. 외부 방화벽 허용 범위는 E 운영자가 기존 80/443 설정과 함께 확인해야 합니다.

```bash
bash bootstrap/verify/company-verify.sh --phase c02 --read-back
# E 운영자가 백업과 복구 경로를 확인하고 안전하게 재부팅한 뒤 다시 실행
bash bootstrap/verify/company-verify.sh --phase c02 --read-back
```

> **검증기 종료 코드(2026-12-02, ADR 0003 §4 통일)**: `0` 통과 · `1` 실패 · `2` MANUAL(사람 확인 대기 — 안전 재부팅, 실제 관리자 로그인(G10), 외부 연동 실제 왕복, 인계 증거) · `3` BLOCKED(선행 Phase·도구·DB·역할 등 게이트 차단). 이전에는 MANUAL도 `3`이었습니다.

첫 명령의 성공적인 설치 종료 코드 `0`은 `applied`만 뜻합니다. 검증기는 서비스·백업 타이머의 enabled/active, loopback·HTTPS health, TLS, 재실행 안정성 및 설치 당시와 다른 boot ID에서 재부팅 후 서비스 복귀를 확인한 경우에만 `verified`로 올립니다. 같은 부팅에서 확인하면 종료 코드 `2`(MANUAL — 사람의 안전 재부팅 대기)와 `applied`를 유지합니다. 게이트 차단은 `3`, 검사 실패는 `1`입니다. 실제 E 설치와 재부팅 검증은 운영자가 수행합니다.

## C03: 구성원·외부 계정 매핑

C03은 C01·C02가 E에서 모두 `verified`인 뒤 실행합니다. C02의 `deployment.conf`와 Ubuntu/systemd·TLS·백업 경로 게이트를 다시 확인하고, 로컬 E PostgreSQL의 기존 `postgres` 유지보수 계정으로 전체 DB 덤프를 원복 디렉터리에 보존한 다음 002 마이그레이션을 적용합니다. 앱의 설치·조회 역할은 `SUPERUSER`/`BYPASSRLS`가 없어야 합니다. 기본 백업 소켓은 `/var/run/postgresql`이며 다른 로컬 소켓을 쓰는 E에서는 `OAOS_COMPANY_PG_SOCKET_DIR`에 절대 경로를 지정합니다. 비밀번호는 명령 인수에 넣지 말고 기존 libpq 자격 파일을 사용합니다.

```bash
bash editions/company/install.sh --stage c03 --dry-run
bash editions/company/install.sh --stage c03
bash bootstrap/verify/company-verify.sh --phase c03 --read-back
```

C03은 C02의 user unit·linger 게이트를 다시 확인하므로 **systemd user manager가 보이는 세션에서 실행**해야 합니다. SSH·sudo로 원격 실행할 때는 `XDG_RUNTIME_DIR=/run/user/$(id -u)`를 넘기지 않으면 `C02 BLOCKED: systemd user manager is unavailable.`로 차단됩니다(차단은 정상 동작이며 환경 문제입니다).

002는 관리자 문맥에서 `resolve_project_member`, `resolve_external_member`, `bind_external_account`를 제공합니다. 조회는 활성 구성원만 `allow`하고, 미등록·정지·퇴사는 각각 `unregistered`·`inactive`·`departed`로 거부합니다. 외부 주체 중복 바인딩은 `duplicate`로 거부합니다. 세션의 조직·행위자 ID는 신뢰된 서버가 인증 후 트랜잭션 범위에 설정해야 합니다. C03은 이 SQL 계약과 검증을 제공하며, 실제 Project 관리자 인증·등록 화면은 G10/C10에서 연결합니다.

**역할 구분 (E 실측 함정)**: `~/.config/oaos-company/deployment.conf`의 `PGUSER`는 **앱 조회 역할이어야 하며 `SUPERUSER`/`BYPASSRLS`이면 안 됩니다.** C01·C03 read-back은 RLS를 우회하지 않는 역할을 요구하므로, 백업용 우회 역할(예: `oaos_company_backup`)이 기록돼 있으면 C03이 `C03 BLOCKED: database role bypasses RLS.`로 차단됩니다. 일일 백업은 설치기가 만드는 전용 `oaos_company_backup` 역할과 `db-jobs.pgpass`를 스스로 쓰므로 `.env`·`deployment.conf`에 백업 역할을 적지 않습니다(사전 전체 덤프는 각 Phase가 `postgres` 유지보수 계정으로 수행합니다). C02 설치 시 `PGUSER`를 백업 역할로 넘기면 이 값이 그대로 기록되므로, 설치·검증은 앱 역할로 실행합니다.

read-back은 E의 loopback PostgreSQL에 직접 연결해 관리자와 두 구성원, 외부 주체, 다른 조직의 임시 행을 만들고 실제 함수 응답과 C01의 제약·RLS를 검사합니다. 검증 트랜잭션은 롤백되므로 운영 매핑을 생성하지 않습니다. 공개 도메인의 HTTP 200 응답은 C03 통과 근거로 사용하지 않습니다. 결과 `0`은 `verified`, 선행·환경 게이트 `3`, 매핑 응답 실패 `1`입니다.

## C04: 개인비서 등록과 구성원별 공간

C04는 C01~C03이 모두 `verified`인 E에서 실행합니다. C03과 같은 Ubuntu·systemd user manager·백업 경로·loopback DB·비우회 앱 역할 게이트를 확인하고 전체 DB 덤프를 보존한 다음 003 마이그레이션을 적용합니다. 원격 세션에서 `XDG_RUNTIME_DIR`이 없어서 user manager가 보이지 않으면 종료 코드 `3`으로 차단됩니다. `deployment.conf`의 `PGUSER`는 `SUPERUSER`/`BYPASSRLS`가 없는 앱 역할이어야 하며, 백업용 역할은 `.env`에만 둡니다.

```bash
bash editions/company/install.sh --stage c04 --dry-run
bash editions/company/install.sh --stage c04
bash bootstrap/verify/company-verify.sh --phase c04 --read-back
```

003은 활성 구성원의 본인 비서 등록·목록·해제와 실행 허용 판정, 지식·출력 기록·조회를 SQL 함수로 제공합니다. 인증된 Project 세션의 조직·구성원 ID를 신뢰된 서버가 트랜잭션 범위에 설정해야 합니다. 비서마다 고유한 `knowledge_namespace`를 만들고 지식·출력 행을 비서 ID·owner·namespace에 결속합니다. `FORCE RLS`와 활성 구성원·활성 비서 검사를 통해 교차 조회·기록을 거부합니다. 해제된 비서는 목록·실행·지식/출력 API 조회에서 거부되며, 다시 등록하면 새 비서 ID와 namespace를 받습니다. 해제된 비서의 비민감 메타데이터는 본인에게 이력으로 남지만 지식·출력은 읽을 수 없습니다. 실제 Project 인증과 사용자 화면은 G10/C10에서 연결합니다.

read-back은 E의 PostgreSQL에서 두 구성원과 다른 조직의 임시 비서·지식·출력을 생성해 실제 함수 응답과 RLS를 검사하고 트랜잭션을 롤백합니다. 설치 재실행은 003 checksum이 일치하면 새 백업·마이그레이션 없이 끝납니다. 공개 HTTP 응답은 통과 근거가 아닙니다. 결과 `0`은 `verified`, 선행·환경 게이트 `3`, 응답 실패 `1`입니다.

## C05: 개인 자격 보관, 회전과 철회

C05는 C01~C04가 모두 `verified`인 E에서 실행합니다. C04와 같은 Ubuntu·systemd user manager·백업 경로·loopback PostgreSQL·비우회 앱 역할 게이트를 검사합니다. `deployment.conf`의 `PGUSER`는 앱 역할이며, 백업용 우회 역할은 `.env`에만 둡니다. 원격 실행에서 `XDG_RUNTIME_DIR`이 없어 user manager가 보이지 않으면 정상적으로 종료 코드 `3`으로 차단됩니다.

```bash
bash editions/company/install.sh --stage c05 --dry-run
bash editions/company/install.sh --stage c05
bash bootstrap/verify/company-verify.sh --phase c05 --read-back
```

설치기는 전체 DB 덤프를 저장한 뒤 004 마이그레이션을 적용합니다. AES-256-GCM용 32바이트 키는 Company 전용 `.env`에 생성하며, 파일은 `0600`, 상위 디렉터리는 `0700`으로 유지합니다. 제한된 키 백업 디렉터리에 `.env` 사본을 보관합니다. 설치 재실행은 004 checksum과 기존 키를 확인하며 새 백업을 만들지 않습니다. 이미 적용된 DB에서 키가 없으면 새 키를 생성하지 않고 차단합니다. AES-GCM은 검증된 `oaos-company` 바이너리(`oaos-company vault`, BUSL-1.1, [명세](../../docs/spec/company-vault.md))가 있으면 그것을, 없으면 `app/vault.py`와 Python `cryptography` 모듈을 씁니다. 두 구현은 명령·종료 코드·키 파일·봉투가 같아 서로 쓴 것을 읽습니다.

개인 자격의 원문은 서비스 내부에서만 AES-256-GCM으로 암호화·복호화합니다. 추가 인증 데이터는 조직·owner·공급자·목적이며 각 암호화에 새 nonce를 사용합니다. SQL 함수는 암호문·nonce만 저장하고, 활성 owner와 활성 개인비서 문맥에서만 암호화된 봉투를 반환합니다. 비서 사용 판정은 자격 ID와 현재 세대를 함께 확인합니다. 회전은 암호문·nonce를 교체하고 세대를 올려 이전 세대 요청을 거부합니다. 철회는 암호문·nonce를 지우고 조회·사용·회전을 거부합니다. 비서 해제 때도 그 owner의 활성 자격을 함께 철회하며, 새 비서에 이전 자격이 재노출되지 않습니다. 저장·회전·철회 사건은 원문 없이 추가 전용 감사 행에 남습니다. 실제 외부 공급자의 토큰 무효화는 해당 연동 Phase에서 함께 수행해야 합니다.

**Vault 키 버전과 회전(O5, 보정 024).** `.env`에는 `OAOS_COMPANY_VAULT_KEY_V<n>`이 하나 이상 있고 `OAOS_COMPANY_VAULT_KEY_CURRENT=<n>`(없으면 1)이 새 봉투에 쓸 버전입니다. 새 봉투는 추가 인증 데이터에 조직·owner·공급자·목적과 **키 버전**을 함께 묶고, 행의 `key_version`에 버전을 기록합니다. O5 이전에 버전 없이 봉인된 V1 봉투도 V1 키로 계속 열립니다. 회전은 운영자가 Company 계정에서 실행합니다.

```bash
oaos-company vault rotate ~/.config/oaos-company/.env "$OAOS_COMPANY_KEY_BACKUP_DIR"
# 바이너리가 없으면 같은 인자로: python3 editions/company/app/vault.py rotate ...
systemctl --user restart oaos-company.service   # 새 현재 키로 봉인하도록 재시작
```

1. 진행 중인 회전이 없으면 키 n+1을 만들고 현재 버전으로 지정한 뒤, **어떤 행도 새 키를 쓰기 전에** `.env`를 키 백업 디렉터리의 `vault-rotate-<시각>.*/company.env`(`0700`/`0600`)로 백업합니다.
2. 유지보수 로그인(`oaos_company_maint`, O7)으로 `vault_key_inventory`에서 이전 버전 활성 자격을 최대 100건씩 읽어 Company 계정 안에서 복호화·재봉인하고, 배치마다 한 트랜잭션으로 `vault_rekey_secret`(이전 암호문 비교 후 교체)을 호출합니다. 원문·키는 DB로 가지 않으며, 세대(`generation`)와 비서 결속(006)은 바뀌지 않고 감사 행은 `rekeyed`(키 버전만)로 남습니다. 복호화할 수 없는 행이 있으면 그 배치 전에 중단(종료 `3`)하고 아무 행도 옮기지 않습니다.
3. `vault_key_usage()` read-back에서 이전 버전 활성 행이 0일 때만 이전 키를 `.env`에서 제거(은퇴)하고 다시 `vault-retired-*` 백업을 남깁니다. 행이 남으면(예: 재시작 전 서비스가 이전 키로 저장) 종료 `3`이며, 같은 명령을 다시 실행하면 이어서 진행합니다.

세 함수는 `oaos_company_maintenance` 소유 SECURITY DEFINER이고 런타임은 실행할 수 없습니다. 런타임 세션이 재암호화 표지를 직접 켜도 일반 회전(세대 +1)으로 처리됩니다. 은퇴한 키는 그 이전 키 백업에만 남으므로, 은퇴 이전 DB 백업을 복원할 때는 같은 시기의 키 백업을 함께 복원해야 합니다(C17 드릴이 이를 확인).

read-back은 E PostgreSQL에서 두 owner와 다른 조직의 임시 자격을 만들고, owner 조회, 타인 거부, 회전 전 세대 실패, 철회 후 실패와 감사 사건, 런타임의 회전 함수 실행·표지 우회 거부를 실제 응답으로 검사한 뒤 트랜잭션을 롤백합니다. 또한 유지보수 로그인으로 활성 자격이 쓰는 모든 키 버전이 `.env`에 있는지(`vault.py check-usage`, 개수만) 확인합니다. 검증 출력에는 비밀 원문을 싣지 않습니다. 결과 `0`은 `verified`, 선행·환경 게이트 `3`, 응답 실패 `1`입니다.

## C06: 개인별 비서 권한 격리 (owner == credential == provider == output)

C06은 C01~C05가 모두 `verified`인 E에서 실행합니다. C05와 같은 Ubuntu·systemd user manager·백업 경로·loopback PostgreSQL·비우회 앱 역할 게이트를 검사합니다.

```bash
bash editions/company/install.sh --stage c06 --dry-run
bash editions/company/install.sh --stage c06
bash bootstrap/verify/company-verify.sh --phase c06 --read-back
```

006은 개인비서의 실행을 `owner == credential == provider == output` 한 줄로 묶습니다. 출력 행은 자격(secret)·provider와 함께 기록되어, 세션 owner가 아닌 비서·자격·출력 ID를 조합하면 존재 여부를 구별하지 않고 거부합니다. provider가 자격의 provider와 다르면 기록·조회가 모두 거부되고, 자격 회전·철회나 비서 해제 시 바인딩이 즉시 끊깁니다. 출력은 UPDATE 정책이 없어 직접 SQL로도 다시 결속할 수 없고, 결속 사건은 원문 없이 감사 행에 남습니다. C04의 레거시 출력(자격 미결속)은 종전대로 읽히지만 신원 가드는 이를 `allow`하지 않으므로 재기록이 필요합니다.

설치기는 전체 DB 덤프를 저장한 뒤 007 마이그레이션을 적용합니다. 전역·연속 마이그레이션 규칙상 버전 6 적용은 아직 적용되지 않은 C16/G13 스키마(버전 5)도 함께 적용하지만, 키·구성 없는 빈 스키마라 C16 단계 이전에도 무해합니다. 설치 재실행은 006 checksum을 확인하면 새 백업 없이 끝납니다.

read-back은 E PostgreSQL에서 두 조직·세 구성원의 임시 비서·자격·출력을 실제 함수 응답으로 검사한 뒤 트랜잭션을 롤백합니다. 결과 `0`은 `verified`, 선행·환경 게이트 `3`, 응답 실패 `1`입니다.

## C07: 정책·JIT 승인·감사

C07은 C01~C06이 모두 `verified`인 E에서 실행합니다. C06과 같은 Ubuntu·systemd user manager·백업 경로·loopback PostgreSQL·비우회 앱 역할 게이트를 검사합니다.

```bash
bash editions/company/install.sh --stage c07 --dry-run
bash editions/company/install.sh --stage c07
bash bootstrap/verify/company-verify.sh --phase c07 --read-back
```

008은 명시 규칙이 없으면 **기본 거부(deny)**하는 최소 정책 묶음을 제공합니다. `install_default_policies`는 본인 채팅·읽기 검색을 `allow`, 메일 발송·문서 수정·외부 전송·정책 변경을 `approval`, 무인 실행·미등록 도구를 `deny`로 시드합니다. 정책 규칙은 활성 구성원이 읽을 수 있고, 변경은 활성 관리자만 하며, 실제 변경은 버전을 올리고 감사 행을 같은 트랜잭션에 기록합니다. 같은 규칙을 다시 적용하면 버전이 오르지 않습니다.

고위험 작업은 action·resource 해시·context 해시·정책 버전에 묶인 **JIT 승인**을 요구합니다. 요청은 10분 뒤 만료되고, 같은 조직의 활성 관리자만 판정하며 요청자 본인은 자기 요청을 승인할 수 없습니다(직접 SQL도 트리거가 거부). 소비는 `state = 'approved' AND consumed_at IS NULL AND expires_at > now()` 조건부 갱신으로 **1회만** 원자적으로 일어나고, 정책이나 리소스가 바뀌거나 만료·재사용되면 실행하지 않습니다. 승인 요청·판정·만료·소비와 실행 허용/거부는 `audit_events` 추가 전용 행으로 남으며, 감사 기록 실패 시 위험 실행을 거부하는 구조입니다. 감사 행에는 비밀·본문·스니펫을 넣지 못하도록 금지 키 트리거가 있고, 관리자는 조직 전체를, 구성원은 본인 사건만 조회합니다.

설치기는 전체 DB 덤프를 저장한 뒤 008 마이그레이션을 적용합니다. 전역·연속 마이그레이션 규칙상 버전 8 적용은 아직 적용되지 않은 C11~C14 어댑터 스키마(버전 7)도 함께 적용하지만, 선택·키·구성이 없는 빈 스키마라 무해합니다. 설치 재실행은 008 checksum을 확인하면 새 백업 없이 끝납니다.

read-back은 E PostgreSQL에서 두 조직·세 구성원의 임시 정책·승인을 실제 함수 응답으로 검사하고 트랜잭션을 롤백합니다. 결과 `0`은 `verified`, 선행·환경 게이트 `3`, 응답 실패 `1`입니다.

## C09: 최소 관리 콘솔 (구성원·연동·정책·상태)

C09는 C01~C03과 C07이 E에서 `verified`인 뒤 실행합니다. C02와 같은 Ubuntu·systemd user manager·백업·loopback PostgreSQL·비우회 앱 역할 게이트를 다시 확인하고 전체 DB 덤프를 보존한 다음 010 마이그레이션을 적용합니다. 콘솔은 기존 nginx `/company/` 경로 뒤의 **loopback 전용 단일 프로세스**이며 새 프런트엔드 서비스나 상태 저장소를 만들지 않습니다.

```bash
bash editions/company/install.sh --stage c09 --dry-run
bash editions/company/install.sh --stage c09
systemctl --user is-active oaos-company
bash bootstrap/verify/company-verify.sh --phase c09 --read-back
```

콘솔은 구성원·연동·정책·상태 네 탭을 한 화면에서 제공합니다. 관리자는 조직 범위를 보고, 구성원은 본인 행·연동·요청·감사만 봅니다. 화면 데이터는 `company.console_snapshot(tab)` 하나로 나오며 비밀 원문·암호문·토큰 해시·문서 본문·감사 `metadata`를 포함하지 않습니다. Secret Vault는 `configured`/`none`/`revoked` 존재 상태만 `secret_status` 메타데이터로 보여줍니다. 비서 상태도 C04 소유자 전용 테이블이 아니라 같은 방식의 `assistant_status` 메타데이터로 읽어 관리자 시야만 넓히고 C04·C01 회귀는 유지합니다.

세션은 C02의 `.env`(600)에 저장된 DB 자격으로 동작하는 HTTP 쿠키입니다. psql 값은 명령 인수가 아니라 표준 입력으로 전달합니다. 토큰은 SHA-256만 `console_sessions`에 저장하고 세션은 8시간 뒤 만료됩니다. 쿠키는 `Secure`·`HttpOnly`·`SameSite=Strict`이고 로그아웃은 CSRF 검증 뒤 세션을 `revoked`로 바꿉니다. 관리자 세션 발급·폐기는 `console_create_session`·`console_revoke_session`으로 제한합니다. **Project 일회 코드 로그인과 초기 관리자 생성은 G10/C10 단계**이며, C09는 화면·권한·마스킹·서비스 상태 계약만 제공합니다.

010은 `console_sessions`, `secret_status`, `assistant_status` 메타데이터와 위 함수·RLS·C07 승인 조회 정책을 만듭니다. 설치 재실행은 010 checksum이 일치하면 새 백업 없이 끝납니다. read-back은 E PostgreSQL에서 관리자·두 구성원·두 조직 픽스처로 네 탭의 역할 범위·비밀 마스킹·세션 만료/철회·교차 테넌트 차단을 실제 응답으로 검사하고 롤백합니다. 서비스 미가동·health 실패·응답 실패는 `verified`가 될 수 없습니다. 결과 `0`은 `verified`, 선행·환경 게이트 `3`, 검사 실패 `1`입니다.

## C10: G10 초기 관리자·구성원 매핑과 관리 콘솔 로그인

C10은 C02·C03·C09가 `verified`인 E에서 실행합니다(011은 004~010 위에 놓이므로 C09와 그 선행 Phase가 먼저 검증되어야 합니다). C02의 Ubuntu·systemd user manager·백업 경로·loopback PostgreSQL·비우회 앱 역할 게이트를 다시 확인하고 전체 DB 덤프를 보존한 뒤 011 마이그레이션을 적용합니다. 일회 코드는 12자(약 60비트)이고 콘솔 비밀로 키를 둔 HMAC으로만 저장합니다. read-back은 `$ORIGIN/company/setup`을 로컬 nginx/TLS 경로(`curl --resolve`)로 확인하고, G10 완료 전 픽스처 SQL 계약을 통과시킨 뒤 실제 관리자 로그인과 두 매핑이 E에 남기 전까지 `MANUAL`(종료 3, `applied` 유지)로 둡니다. `OAOS_COMPANY_COOKIE_SECURE=0`은 `OAOS_COMPANY_CONSOLE_TEST=1`과 `.test`/loopback origin을 함께 준 로컬 테스트에서만 적용되며, EnvironmentFile에 있으면 read-back이 실패합니다.

```bash
bash editions/company/install.sh --stage c10 --dry-run
bash editions/company/install.sh --stage c10
bash bootstrap/verify/company-verify.sh --phase c10 --read-back
```

G10은 설치기가 만든 실제 `https://<조직 호스트>/company/setup`에서 진행합니다. 초기 관리자 Project 계정 ID는 Project API로 존재·관리자 역할을 확인한 뒤 그 계정의 Project DM으로 10분짜리 일회 코드를 보냅니다. 코드는 SHA-256 해시만 저장하고 원자적으로 1회 소비합니다. 구성원 매핑은 Project 계정 ID 두 개 이상을 저장해야 G10이 완료되며, 중간 실패 시 이미 저장된 매핑은 유지되고 같은 화면에서 재개할 수 있습니다.

로그인도 별도 일회 코드를 쓰며 세션은 8시간 후 만료됩니다. 브라우저 쿠키는 `HttpOnly`·`Secure`·`SameSite=Strict`, POST는 CSRF 검증을 거칩니다. 같은 계정의 10분 내 실패 5회는 15분 잠금으로 처리합니다. 비밀 값은 화면에 재출력하지 않습니다. Project API 연동 값은 Company `.env`(`0600`)에만 보관합니다. read-back은 011 checksum, HTTPS G10 링크, 콘솔 서비스·loopback health, 일회 코드 해시·만료·1회 소비, 5회 잠금, 두 매핑·재개, 세션 만료·CSRF·철회, 감사 무비밀 행을 실제 SQL 응답으로 검사한 뒤 트랜잭션을 롤백합니다. 결과 `0`은 `verified`, 선행·환경 게이트 `3`, 검사 실패 `1`입니다.

## C16: G13 멀티 LLM 라우팅·과금 경로 승인

C16은 C01~C05와 C07이 모두 `verified`인 E에서 실행합니다. C05와 같은 Ubuntu·systemd user manager·백업 경로·loopback PostgreSQL·비우회 앱 역할 게이트를 검사하고, G10 관리자 매핑이 있는 단일 조직을 요구합니다. 관리자가 없거나 조직이 둘 이상이면 종료 코드 `3`으로 차단됩니다.

```bash
bash editions/company/install.sh --stage c16 --dry-run
bash editions/company/install.sh --stage c16
bash bootstrap/verify/company-verify.sh --phase c16 --read-back
```

작업별 라우팅은 기본 저가 모델(standard)과 선택한 프리미엄 모델(premium)을 작업 이름으로 연결합니다. `OAOS_COMPANY_DEFAULT_PROVIDER`·`OAOS_COMPANY_DEFAULT_MODEL`로 기본 모델을 지정하고, G13을 켤 때만 `OAOS_COMPANY_G13_PROVIDER`·`OAOS_COMPANY_G13_MODEL`·`OAOS_COMPANY_G13_API_KEY`·`OAOS_COMPANY_G13_BILLING_MODE`·`OAOS_COMPANY_G13_MONTHLY_CAP_USD`·`OAOS_COMPANY_G13_TASKS`(쉼표 구분)를 지정합니다. `OAOS_COMPANY_G13_STATE`를 생략하면 기존 상태를 유지하고, 없으면 `SKIP(reason=not_selected)`으로 기록해 기본 모델만 사용합니다.

사용량 과금 경로는 C07 JIT 승인으로만 활성화합니다. 요청 관리자 `OAOS_COMPANY_G13_REQUESTED_BY`와 **다른** 승인 관리자 `OAOS_COMPANY_G13_APPROVED_BY`(각 Project 계정 ID)를 지정하면 설치기가 한 트랜잭션에서 `llm.billing.usage` 승인 요청·결정·소비와 모델 등록을 수행하고, 모델 행에 승인 ID와 실제 승인자를 남깁니다(보정 016). 이전의 `OAOS_COMPANY_G13_BILLING_APPROVED` 플래그는 승인으로 인정하지 않습니다. G13을 선택하지 않으면 C16은 `SKIP`으로 기록됩니다. 프리미엄 작업은 실패하거나 월 상한에 도달하면 같은 owner 문맥 그대로 기본 모델로 대체하고, 상한 확인이 불가능하면 선택 호출을 중단합니다. 공급자 키는 Company `.env`(`0600`)에만 저장하고 원문을 출력·기록하지 않습니다.

read-back은 E PostgreSQL에서 두 조직·세 구성원의 임시 모델·라우트·사용량을 만들어 기본/프리미엄 응답, 사용량 과금 승인 거부, 월 상한 초과 시 기본 모델 대체, G13 SKIP 처리, owner·조직 격리와 비밀 없는 감사 행을 실제 SQL 응답으로 검사한 뒤 트랜잭션을 롤백합니다. Python `llm_router`는 같은 규칙으로 런타임 실패 대체와 상한 검사를 수행합니다. 결과 `0`은 `verified`, 선행·환경 게이트 `3`, 응답 실패 `1`입니다.

## C11~C15: 선택형 연동 어댑터 (G11·G12)

C11~C14는 C01~C05에 더해 계획서의 선행 Phase가 `verified`인 E에서 실행합니다: C11(Slack) C06·C07, C12(Notion) C06~C08, C13·C14 C06. C15는 C10이 `verified`이고 C11~C14가 각각 `verified` 또는 `SKIP`이어야 합니다. C02의 Ubuntu·systemd user manager·백업·loopback PostgreSQL·비우회 앱 역할 게이트를 다시 확인하고, 전체 DB 덤프를 원복 디렉터리에 보존한 뒤 007 마이그레이션을 적용합니다. **조직이 이미 사용 중인 서비스만** 켜며, 선택하지 않은 서비스는 `SKIP(reason=not_selected)`으로 기록하고 자격·웹훅·서비스 호출이 없어야 합니다. 추가 구독은 요구하지 않습니다. read-back의 SQL은 픽스처로 DB 계약만 증명합니다. 선택한 공급자는 런타임 어댑터가 실제 왕복 뒤 남기는 감사 행(`integration`/`external_roundtrip`)이 없으면 `MANUAL`(종료 3, `applied` 유지)이고, 선택하지 않은 공급자는 `.env`에 키가 없음을 확인한 뒤 `SKIP(not_selected)`으로 기록합니다. C15는 SKIP 공급자의 키를 `.env`에서 제거하고 부재를 다시 확인합니다. 실제 OAuth 콜백·Slack 이벤트 수신과 왕복 기록은 콘솔 서비스(ADR 0001 R5, [서비스 명세 §14](../../docs/spec/company-service.md))가 합니다.

```bash
bash editions/company/install.sh --stage c11   # Slack (G12)
bash editions/company/install.sh --stage c12   # Notion (G12)
bash editions/company/install.sh --stage c13   # Google Workspace (G11)
bash editions/company/install.sh --stage c14   # Microsoft 365 (G11)
bash editions/company/install.sh --stage c15   # G11/G12 게이트 마감
bash bootstrap/verify/company-verify.sh --phase c11 --read-back
```

| 연동 | Phase | 선택 값(환경변수) | 최소 계약 |
|---|---|---|---|
| Slack | C11 | `OAOS_COMPANY_SLACK_STATE`·`OAOS_COMPANY_SLACK_WORKSPACE_ID`·`OAOS_COMPANY_SLACK_BOT_TOKEN`·`OAOS_COMPANY_SLACK_SIGNING_SECRET` | 요청 서명·시각·중복 이벤트 검증, 발신자를 활성 `external_accounts`로 매핑해 본인 비서로 라우팅. 미등록·타인 발신자 거부 |
| Notion | C12 | `OAOS_COMPANY_NOTION_STATE`·`OAOS_COMPANY_NOTION_WORKSPACE_ID`·`OAOS_COMPANY_NOTION_TOKEN` | 명시 공유된 페이지만 원본 ACL 버전과 함께 색인. 공유 해제·삭제 시 파생 chunk 즉시 제거 |
| Google Workspace | C13 | `OAOS_COMPANY_GWS_STATE`·`OAOS_COMPANY_GWS_WORKSPACE_ID`·`OAOS_COMPANY_GWS_CLIENT_ID`·`OAOS_COMPANY_GWS_CLIENT_SECRET`·`OAOS_COMPANY_GWS_REDIRECT_URI` | 조직 OAuth 앱은 read-only 범위만. 구성원 본인이 위임 동의한 owner 결속 자격만 사용 |
| Microsoft 365 | C14 | `OAOS_COMPANY_M365_STATE`·`OAOS_COMPANY_M365_WORKSPACE_ID`·`OAOS_COMPANY_M365_TENANT_ID`·`OAOS_COMPANY_M365_CLIENT_ID`·`OAOS_COMPANY_M365_CLIENT_SECRET`·`OAOS_COMPANY_M365_REDIRECT_URI` | tenant·subject·owner 검증, read-only 위임 범위만. 애플리케이션 전체 사서함 권한 금지 |

G11은 Google Workspace와 Microsoft 365 중 **하나만** 선택합니다(동시 선택 시 `conflict`). G12의 Slack·Notion은 각각 독립입니다. 조직 앱의 토큰·클라이언트 비밀은 Company 전용 `.env`(`0600`)에만 저장하고 원문을 출력·기록하지 않습니다. 구성원 개인 위임 토큰은 C05 Secret Vault에 AES-256-GCM 암호문으로만 보관하며, `owner == credential == provider == output`을 서버가 검사합니다. `SKIP`으로 되돌리면 해당 공급자의 활성 앱과 위임이 철회되고, 미선택 공급자는 서비스 호출 없음이 read-back으로 확인됩니다.

런타임 어댑터는 `integration_adapters.py`가 같은 규칙을 요청 경로에 적용합니다 — 미선택 공급자는 호출하지 않고, Slack 서명(HMAC-SHA256·5분 시각 창·중복 이벤트), Notion 명시 공유 ACL, GWS·M365 read-only scope·owner 결속을 강제합니다. read-back은 007 마이그레이션 SHA-256, 선택 게이트·관리자 통제, 조직 앱·read-only 범위, 공급자별 응답, owner 격리, 철회·SKIP 정리, 조직 격리·감사 무비밀 행을 실제 SQL 응답으로 검사한 뒤 트랜잭션을 롤백합니다. 결과 `0`은 `verified`, 선행·환경 게이트 `3`, 응답 실패 `1`입니다.

## C17: 최종 검증·운영 인계

C17은 C10·C15·C16이 모두 `verified`인 E에서 실행합니다. C02의 Ubuntu·systemd user manager·백업·loopback PostgreSQL·비우회 앱 역할 게이트를 다시 확인하고, 012 마이그레이션을 적용한 뒤 운영 인계 증거를 실제 백업·복구·서비스·재부팅 관측값으로 수집합니다.

```bash
bash editions/company/install.sh --stage c17 --dry-run
bash editions/company/install.sh --stage c17
bash bootstrap/verify/company-verify.sh --phase c17 --read-back
```

012는 `backup_runs`(백업 경로·SHA-256·크기), `recovery_drills`(별도 임시 DB 복원 결과), `member_revocations`(퇴사 회수 건수)와 조직별 단일 `handover_state`를 만듭니다. 설치기는 E DB를 `pg_dump`로 백업하고 SHA-256·크기·아카이브 목록을 확인한 뒤 **복구 드릴**을 실행합니다(O4).

1. 덤프를 Company 계정이 읽어 유지보수 계정의 `pg_restore`에 표준 입력으로 넘겨 임시 DB(`oaos_company_c17_restore_*`)에 소유권·권한·정책 그대로 복원하고, 마이그레이션 이력이 운영 DB와 같은지 확인합니다.
2. 키 백업 디렉터리의 가장 새로운 키 백업(일일 `company-env-<시각>`, C05·키 회전 스냅샷의 `company.env`)을 `0700` 임시 디렉터리에 복원하고 `vault.py check-backup`으로 운영 `.env`의 모든 Vault 키 버전이 같은 값으로 들어 있는지(상수 시간 비교)와 AES-GCM 카나리를 확인합니다. 키 백업이 없으면 종료 코드 `3`, 키가 다르면 `1`입니다.
3. 복원된 DB에서 런타임 역할로 C04(두 비서 격리)·C07(감사 조회)·C08(ACL 검색) read-back을 다시 실행합니다.
4. 1~3의 경과 시간을 RTO로 기록하고 **4시간(14400초)을 넘으면 실패**합니다. 임시 DB와 복원한 키 사본은 즉시 지웁니다.

드릴 결과는 성공·실패 모두 `recovery_drills.evidence`(`rto_seconds`·`rto_limit_seconds`·`key_restored`·`key_source`(파일 이름)·`isolation`·`failed_step`)에 남고, 인계 판정 `handover_state.evidence`에도 측정 `rto_seconds`가 들어갑니다. 재실행은 이 증거를 모두 갖춘 통과 드릴만 재사용하므로 O4 이전 드릴은 새로 실행됩니다.

인계 판정은 최신 검증 백업, 통과한 복구 드릴, `oaos-company.service`·`oaos-company-backup.timer`의 enabled/active, C02 설치 시점과 다른 부팅 ID, 그리고 **선택한 모든 연동의 실제 외부 왕복 확인**을 요구합니다. 선택 연동이 있으면 `OAOS_COMPANY_C17_ROUNDTRIP=<provider,...>`에 실제 왕복을 확인한 공급자를 지정해야 하며, 누락 시 종료 코드 `3`으로 차단됩니다. 연동을 하나도 선택하지 않은 설치는 `SKIP`으로 통과합니다.

퇴사·정지 회수는 관리자만 실행하는 `company.c17_revoke_member(member_id, reason)` 한 트랜잭션으로 콘솔 세션, 개인비서, Vault 자격, 위임 연동, 외부 계정을 모두 철회하고 구성원을 `departed`로 고정한 뒤 감사 행과 회수 건수를 남깁니다. 마지막 활성 관리자는 회수할 수 없고, 다른 조직의 구성원은 조회·회수되지 않습니다.

read-back은 012 SHA-256, 저장된 인계 판정, 백업 파일·체크섬, 복구 드릴(키 복원·격리 재검사·RTO 4시간 이내, 인계 증거의 같은 측정값), 작업·정의자 역할 경계와 백업·보존 유닛 강화, 재부팅 생존, 서비스·백업 타이머, 선택 연동 왕복과 퇴사 회수·교차 조직 거부를 실제 SQL 응답으로 검사하고 픽스처 트랜잭션을 롤백합니다. 결과 `0`은 `verified`, 선행·게이트·수동 확인 대기 `3`, 검사 실패 `1`입니다.

## Project→Company 데이터 이전

에디션 확장은 데이터 이전 스크립트 + 가이드로 지원합니다([아키텍처 v2.0 §4.4](../../docs/architecture.md)). `bootstrap/migrate/project-to-company.sh`는 Company 서버에서 실행해 기존 Project의 **위키·기억·설정**을 복사합니다. 역방향(Company→Project 축소) 전환은 범위 밖입니다.

```bash
bash bootstrap/migrate/project-to-company.sh --source user@project-host --dry-run
bash bootstrap/migrate/project-to-company.sh --source user@project-host
bash bootstrap/migrate/project-to-company.sh --source user@project-host --include-config
```

- 이전 대상: `~/data/wiki`(위키), `~/.hermes/SOUL.md`·`~/.hermes/memories/USER.md`·`~/.hermes/memories/MEMORY.md`(기억). `--include-config`를 주면 `~/.hermes/config.yaml`(설정)을 함께 복사합니다.
- `.env`와 자격 증명은 **복사하지 않습니다**. 이전 후 Company 게이트에서 다시 등록합니다.
- 기존 대상은 `.backup-<timestamp>`로 보존한 뒤 교체하고, Project 원본은 건드리지 않습니다. 복구 지점은 실행 요약에 출력됩니다.
- 공용 위키는 출처 ACL이 확인된 문서만 Company 게이트에서 색인하고, 개인 위키는 소유 확인 뒤 개인 namespace로 복사합니다. 테스트: `bash bootstrap/tests/project-to-company-migrate-smoke.sh`.
- 검증된 `oaos-company` 바이너리가 있으면 스크립트는 같은 인자로 `oaos-company migrate project-to-company`에 넘깁니다(드라이런은 내려받지 않음, `OAOS_COMPANY_SHELL=1`이면 Shell). Rust 판은 모든 원본을 먼저 확인하고 모든 항목을 임시 경로로 받은 뒤에만 교체하므로, 원본이 하나라도 없거나 전송이 실패하면 아무것도 바꾸지 않습니다(Shell 판의 결함 D-P3, [명세](../../docs/spec/company-vault.md) §M).

## 파일 구성

```
editions/company/
├── install.sh            # 공개 진입점: --stage cNN / --status / --dry-run (표 기반 분기)
├── README.md
├── stages/cNN.sh         # Phase별 company_cNN_apply (C11~C14 공통: stages/adapters.sh)
├── verify/cNN-verify.sh  # Phase별 read-back (C11~C15: verify/adapters-verify.sh)
├── readback/*.sql        # read-back SQL (항상 ROLLBACK, 통과한 구간마다 "oaos-check" 표시)
├── app/                  # E에 설치되는 Python 앱·백업/보존 작업 스크립트
├── lib/company.sh        # 유지보수 계정 실행·덤프, 세션 문맥 SQL, G10 관리자 조회 등 공용 도우미
├── lib/stage.sh          # C03+ 공통 골격: 선행 Phase → 설정·사전 점검 → DB·역할 → 스냅샷 덤프 → migrate
├── lib/migrate.sh        # 체크섬 마이그레이션 실행기 (쓰기 실행은 pg_advisory_lock으로 직렬화)
└── migrations/           # 001~024 + db-roles.sql·db-definers.sql·db-jobs.sql (라이선스·이름 변경: migrations/README.md)
```

`bootstrap/verify/company-verify.sh`와 `bootstrap/migrate/project-to-company.sh`가 공개 진입점입니다. 검증된 `oaos-company` 바이너리의 `help`에 명령이 있으면 `install.sh`·`company-verify.sh`·`lib/migrate.sh`는 같은 인자로 `oaos-company install|verify|migrate schema`에 넘깁니다(같은 문구·상태 파일·증거 JSON·종료 코드·외부 호출, `--dry-run`·`--status`·`--help`는 내려받지 않음, `OAOS_COMPANY_SHELL=1`이면 Shell, [단계 명세](../../docs/spec/company-stages.md) §9). Company 실행 로그는 공용 설치 로그가 아니라 `~/.oaos/logs/company-<날짜>.log`에 남습니다(`OAOS_LOG_NAME`). Project 설치 상태를 읽는 곳은 `stages/c01.sh`의 `company_c01_project_ready` 하나입니다. C09 콘솔(`app/console.py`, 010 함수)은 C10이 `app/console_app.py`(011/020 함수)로 유닛을 교체하는 임시 콘솔이며, 두 앱은 HTTP 경로와 DB 계약이 달라 합치지 않았습니다. 검증된 `oaos-company` 바이너리가 있으면 C09·C10 유닛은 같은 경로·화면·SQL의 Rust 구현 `oaos-company serve [--stage c09]`를 실행하고, 없으면 Python 앱을 실행합니다(Python 파일은 대체 경로로 항상 설치, 명세 `docs/spec/company-service.md`).

### 마이그레이션 ↔ Phase

| 버전 | 파일 | 적용 Phase | 내용 |
|---|---|---|---|
| 001 | `001_company_schema.sql` | C01 (libpq 역할) | 스키마·FORCE RLS |
| 002 | `002_member_mapping.sql` | C03 | 구성원·외부 계정 매핑 |
| 003 | `003_personal_assistants.sql` | C04 | 개인비서 |
| 004 | `004_personal_secrets.sql` | C05 | 개인 자격 봉투 |
| 005 | `005_llm_routing.sql` | C06 이후 경로(C16 계약) | LLM 라우팅 스키마 |
| 006 | `006_identity_isolation.sql` | C06 | owner==credential==provider==output |
| 007 | `007_integration_adapters.sql` | C07 이후 경로, C11~C14 | 연동 어댑터 |
| 008 | `008_policy_approval_audit.sql` | C07, C16 | 정책·JIT 승인·감사 |
| 009 | `009_acl_search.sql` | C08 | ACL 검색 |
| 010 | `010_company_console.sql` | C09 | 최소 콘솔 |
| 011 | `011_console_g10_setup.sql` (구 `011_company_console.sql`) | C10 | G10·로그인 |
| 012 | `012_handover_backup_recovery.sql` | C17 | 인계·백업·복구 |
| 013 | 보정, 기준 2 | C03+ | 런타임 권한 경계 |
| 014 | 보정, 기준 4 | C05+ | 정지·퇴사 시 자격 철회 |
| 015 | 보정, 기준 8 | C07+ | 승인·감사·정책 강화 |
| 016 | 보정, 기준 8 | C07+ | G13 과금 승인 |
| 017 | 보정, 기준 9 | C08+ | ACL 만료 상한 |
| 018 | 보정, 기준 12 | C17 | 보존·상태 무관 철회 |
| 019 | 보정, 기준 1 | C03+ (소유 역할 경로) | 구성원 쓰기 경계(O1) |
| 020 | 보정, 기준 11 | C10+ | 콘솔 호출자 검사(O6) |
| 021 | 보정, 기준 11 | C10+ | 콘솔 잠금·설정 코드·설정 표 쓰기는 정의자 함수 전용(O9) |
| 022 | 보정, 기준 11 | C10+ | 정의자 함수 전용 역할 `oaos_company_definer`(DDL 없음) 정책·권한(O6) |
| 023 | 보정, 기준 12 | C17 | `maintenance_purge`를 `oaos_company_maintenance` 소유 SECURITY DEFINER로, 실행은 `oaos_company_maint`만(O7) |
| 024 | 보정, 기준 4 | C05+ | Vault 키 버전 회전 함수(`vault_*`, 유지보수 역할 소유)·재암호화 트리거(O5) |

Phase별 `--through`: C01 1, C03 2, C04 3, C05 4, C06 6, C07 8, C08 9, C09 10, C10 11, C11~C14 7, C16 8, C17 12, C18 11(보정 025·026), C19 11(보정 027), C20 11. 보정 028(OAuth 상태·Slack 이벤트)은 C10 이후 모든 단계가 적용합니다. 버전이 연속이므로 `--through N`은 N 이하의 미적용 기준 버전도 함께 적용하고, 보정은 기준 버전이 N 이하일 때 소유 역할 경로(C02 이후)에서 적용됩니다.

### 역할과 쓰기 경계

- `oaos_company_owner`(NOLOGIN): 스키마와 모든 테이블의 소유자(DDL). 유지보수 경로의 `SET ROLE`(마이그레이션)에서만 동작합니다.
- `oaos_company_definer`(NOLOGIN, 022): 콘솔 SECURITY DEFINER 함수 16개의 소유자. 스키마·DB `CREATE`가 없고 소유 역할의 구성원이 아니며, 022가 준 표 권한(콘솔 표·구성원·조직 읽기/쓰기, 감사 INSERT)과 `TO oaos_company_definer` 정책만 가집니다. 함수 소유자 변경은 스키마 `CREATE`가 필요하므로 `lib/migrate.sh`가 실행 끝에 유지보수 계정으로 `db-definers.sql`을 적용하고, `--check`는 소유 역할에 남은 정의자 함수를 미적용으로 보고합니다. read-back(`company_db_runtime_boundary`, C03·C07·C10·C17)은 정의자 함수 소유자가 superuser·로그인 역할·스키마/DB `CREATE` 보유 역할·소유 역할 구성원이면 실패합니다.
- `oaos_company_runtime`(NOLOGIN 그룹)과 libpq `PGUSER`: FORCE RLS 아래 DML, 감사는 SELECT/INSERT만.
- `oaos_company_backup`(LOGIN, BYPASSRLS, O7): 일일 `pg_dump` 전용. `pg_read_all_data`(또는 Company 스키마 SELECT)만, 쓰기·DDL·역할 소속 없음.
- `oaos_company_maintenance`(NOLOGIN, BYPASSRLS, O7): `maintenance_*`·`vault_*` SECURITY DEFINER 함수 소유자. 스키마·DB `CREATE` 없음, 023이 준 표 권한(보존 삭제·감사 행)만.
- `oaos_company_maint`(LOGIN, O7): 보존 타이머, Vault 키 회전(024)과 C17 드릴의 키 확인 전용. 표 권한·역할 소속이 없고 위 함수의 EXECUTE만 가집니다(런타임은 실행 불가).
- 비밀번호 파일: `~/.config/oaos-company/db-jobs.pgpass`(`0600`, Company 계정 소유)에 두 로그인 역할의 무작위 비밀번호. C02와 모든 C03+ Phase가 `company_db_jobs_ensure`로 역할 속성을 재확인하고, 로그인이 안 될 때만 비밀번호를 만들고 SCRAM 검증자를 표준 입력으로 설정합니다.

```text
역할                       로그인  RLS 우회  권한
oaos_company_owner         X       X        스키마·표 소유(DDL), 유지보수 경로 SET ROLE(마이그레이션)만
oaos_company_definer       X       X        콘솔 정의자 함수 소유, 콘솔 표·구성원·조직 읽기/쓰기, 감사 INSERT (022)
oaos_company_maintenance   X       O        maintenance_*/vault_* 정의자 함수 소유, 보존 삭제·감사 (023)
oaos_company_runtime(+PGUSER) O    X        RLS 아래 DML, 감사 SELECT/INSERT, 콘솔 잠금·설정 표 읽기만 (013/021)
oaos_company_backup        O       O        읽기 전용(pg_read_all_data), 쓰기 없음
oaos_company_maint         O       X        maintenance_purge·vault_key_usage·vault_key_inventory·vault_rekey_secret EXECUTE만
```
- 구성원 행(019): 같은 조직은 읽기만, 쓰기는 그 조직의 활성 관리자 세션 또는 소유 역할만. 구성원이 없는 조직의 첫 관리자 자기 등록만 예외이며, 누구도 자기 역할·상태를 바꾸지 못합니다.
- 콘솔(020): 매핑·완료 함수는 세션 문맥(`company.org_id`/`company.member_id`)의 관리자와 일치해야 하고, 코드 없는 세션 발급은 G10 초기 관리자에게만, 로그인 코드·세션 행은 본인 또는 조직 관리자만 씁니다.
- 콘솔 표(021): `console_lockouts`·`console_setup_codes`·`console_setup`은 런타임이 읽기만 하고, 쓰기는 011/020 정의자 함수만 합니다(잠금 직접 해제·대기 중 G10에 코드 직접 추가 차단). C10 read-back은 유지보수 경로에서 런타임 역할로 `SET ROLE`해 검사하고, 만료된 설정 코드 고정값만 소유 역할로 씁니다.

## 상태

Company 통합은 **P2 로드맵**입니다 — 필요한 자산 선별 흡수 + 선택 연동 + 멀티 LLM 라우팅 + 최종 검증·운영 인계가 순차 반영됩니다. 현재는 Personal → Project 순서로 구축하며, Company는 같은 코어 위에 거버넌스를 얹는 구조입니다. C01~C17 설치기·마이그레이션·read-back이 공개 트리에 있고, 각 Phase는 E 실설치와 read-back 증거가 있어야 `verified`가 됩니다. 정책·JIT 승인·Secret Vault·ACL 검색·LLM 라우팅은 **DB 수준 강제**(함수·트리거·RLS)로 구현되어 있습니다. 이를 비서 요청 경로에 연결하는 거버넌스 API(`oaos-company serve`의 0600 유닉스 소켓, 프로필별 서비스 토큰)·콘솔 `승인 요청` 화면·Hermes 플러그인 [`oaos-governance`](plugins/oaos-governance/README.md)(모든 도구 호출 판정, 실패 시 차단)는 ADR 0001 R1·R2로 들어왔고(C18 단계 `install.sh --stage c18`·`company-verify.sh --phase c18 --read-back`, 마이그레이션 025·026, [단계 명세](../../docs/spec/company-stages.md)), 구성원 프로필 자동화(C19, `oaos-company profile`, 마이그레이션 027 — 구성원마다 Hermes 프로필·구성원 결속 토큰·`gateway.profile_routes`, 본인 Vault 행의 짧은 수명 접근 토큰만 동기화)는 ADR 0001 R3로, LLM 게이트웨이(C20, `oaos-company llm-gateway` — 프로필의 공급자가 루프백 게이트웨이이고 라우팅·과금 승인을 다시 판정)는 R4로, OAuth 콜백(`/company/oauth/start|callback` — 구성원 본인 동의, 구성원 결속 Vault 행)·Slack 이벤트 수신(`/company/slack/events` — 서명 확인, 구성원 프로필로 전달)은 R5로 들어왔습니다. 이 두 경로가 C11·C13·C14의 실제 왕복 감사 행을 씁니다(실서비스 확인은 각 조직 환경에서). 선택 연동은 실제 외부 왕복 증거 없이 `verified`가 되지 않습니다.

## 라이선스

**Business Source License 1.1 (BSL 1.1)** — 소스 공개. 평가·개발·테스트 사용은 허용되며, 프로덕션·상업적 사용은 별도 상업 라이선스가 필요합니다. Change Date(2030-08-27) 이후 Apache License 2.0으로 전환됩니다. [`LICENSE-COMPANY`](../../LICENSE-COMPANY) 참조.

## 관련 문서

- [부트스트랩 스킬](../../skills/oaos-bootstrap/SKILL.md) · [게이트 레퍼런스](../../skills/oaos-bootstrap/references/gates.md)
- [FAQ](../../docs/faq.md) · [설계서](../../docs/architecture.md)
