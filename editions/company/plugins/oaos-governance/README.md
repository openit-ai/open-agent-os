<!-- SPDX-License-Identifier: BUSL-1.1 -->
<!-- Company edition: see LICENSE-COMPANY at the repository root. -->
# oaos-governance — Hermes 플러그인 (ADR 0001 R2)

구성원 비서(Hermes 프로필)의 모든 도구 호출을 Company 거버넌스 API(`oaos-company serve`의 유닉스 소켓)로 판정받게 하는 얇은 클라이언트다. Python 표준 라이브러리만 쓰고, 스스로 판정하지 않는다. 명세: [Company 서비스 §11](../../../../docs/spec/company-service.md), 결정: [ADR 0001](../../../../docs/adr/0001-company-runtime-governance.md).

| Hermes 지점 | 하는 일 |
|---|---|
| `pre_tool_call` | `POST /company/api/v1/authorize` — 액션 `tool.<toolset>.<tool>`(도구 레지스트리의 toolset) 또는 `mcp.<server>.<tool>`(toolset `mcp-<server>`), 정규화한 인자의 SHA-256(비밀 이름 값·1 KiB 넘는 본문은 해시로 바꾼 뒤 계산, 인자 값은 보내지 않음). `allow`면 실행, `pending`·`deny`면 `{"action": "block"}`. `pending` 메시지는 "관리자 승인 대기(요청 #id, 10분) — 승인 후 다시 요청하세요". Hermes 자체 승인 게이트(`approve`)는 쓰지 않는다(요청자 본인이 승인할 수 있으므로). |
| `post_tool_call`, `on_session_start`, `on_session_end` | `POST /company/api/v1/audit` — 상태·소요 시간·플랫폼 같은 요약만(결과 본문·인자 없음). 실패해도 Hermes에 예외를 올리지 않는다. |
| `llm_request` 미들웨어 | `POST /company/api/v1/route` — 판정된 `model`로 바꾸고 `extra_headers`에 Company LLM 게이트웨이 머리글(`X-OAOS-Profile`·`X-OAOS-Actor`·`X-OAOS-Task-Class`·`X-OAOS-Request-Id`, 필요하면 `X-OAOS-Sensitivity`)을 더한다(R4). 거부·오류면 `oaos-route-denied`로 바꾸고 머리글은 없다 — 프로필의 공급자인 게이트웨이가 둘 다 거부한다. |

**실패 시 차단(fail-closed)**: 시간 초과·연결 실패·토큰 오류·예상 밖 응답은 차단이다. 예외는 하나 — 60초 안에 정책 `allow`(읽기 도구)로 판정된 같은 액션은 API가 잠시 응답하지 않아도 실행한다. Hermes도 `pre_tool_call` 예외·시간 초과(`plugins.hook_callback_timeout`, 기본 30초)를 차단으로 처리한다.

## 설정 (프로필 환경, 예: `<HERMES_HOME>/.env`)

다중 프로필 게이트웨이(`gateway.multiplex_profiles: true`, `gateway.profile_routes`에 필요)에서는 한 프로세스가 모든 프로필을 서비스해 `os.environ`이 시작 프로필의 것이다. 그래서 아래 값은 Hermes 프로필 비밀 범위(`agent.secret_scope.get_secret_str`)로, 토큰 파일 기본 경로는 문맥 홈(`hermes_constants.get_hermes_home()`)으로 읽는다(ADR 0001 R3). Hermes 밖(시험·CLI)에서는 프로세스 환경을 쓴다. C19(`oaos-company profile provision`)가 프로필 `.env` 관리 블록에 `OAOS_GOVERNANCE_PROFILE`을, 프로필에 `oaos-governance.token`(0600)을 쓴다.

| 이름 | 기본값 | 뜻 |
|---|---|---|
| `OAOS_GOVERNANCE_TOKEN_FILE` | `<HERMES_HOME>/oaos-governance.token` | 서비스 토큰 파일(0600). `OAOS_GOVERNANCE_TOKEN`이 있으면 그 값을 쓴다 |
| `OAOS_GOVERNANCE_SOCKET` | `~/.config/oaos-company/governance.sock` | Company 서비스 소켓(Company 계정 소유 0600 — Hermes 게이트웨이를 같은 계정에서 실행해야 접근할 수 있다) |
| `OAOS_GOVERNANCE_PROFILE` | Hermes 프로필 이름 | 토큰을 발급한 프로필 이름(`^[a-z0-9][a-z0-9_-]{0,63}$`) |
| `OAOS_GOVERNANCE_ACTOR` | 없음 | 게이트웨이 ACTOR가 없을 때만(소유자 CLI). 개인 프로필 토큰이면 그 구성원만 통과 |
| `OAOS_GOVERNANCE_TIMEOUT` | 5 | 요청 시간 제한(초, 0.5~25) |
| `OAOS_GOVERNANCE_TASK_CLASS` | `default` | `/route`에 보낼 작업 분류 |
| `OAOS_GOVERNANCE_SENSITIVITY` | `normal` | `sensitive`면 premium 모델로 보내지 않는다(`/route`·게이트웨이) |

요청자는 `gateway.session_context.get_session_env("HERMES_SESSION_ACTOR_ID")`(이번 턴을 보낸 사람의 Project 사용자 ID)다. 공유 채널에서도 ACTOR 기준으로 판정한다.

## 설치 (해시 고정)

`SHA256SUMS`가 고정값이다. 설치 스크립트는 원본 파일이 고정값과 같을 때만 복사하고, 복사본(0700 디렉터리, 0600 파일, 다른 파일 없음)이 같은지 다시 확인한다.

```bash
# 1) Company 서버에서 프로필 토큰 발급 (토큰은 화면에 나오지 않고 0600 파일로만 쓰인다)
oaos-company governance issue ~/.config/oaos-company/.env \
  --profile alice --member <alice의 Project 사용자 ID> \
  --out ~/.hermes/profiles/alice/oaos-governance.token

# 2) 프로필에 플러그인 설치·활성화 (원본 해시 확인 → 복사 → 복사본 해시 확인 → hermes plugins enable)
bash editions/company/plugins/oaos-governance/install.sh --enable ~/.hermes/profiles/alice

# 3) 읽기 확인(운영 중 언제든): 설치본이 고정값과 같은지
bash editions/company/plugins/oaos-governance/install.sh --check ~/.hermes/profiles/alice
```

- 공유 프로필(그룹 채널용)은 `--member` 없이 발급한다. 구성원 프로필은 C19가 자동으로 만든다: `oaos-company profile provision ENV --member <Project 사용자 ID>`(프로필·이 플러그인·구성원 결속 토큰·경로), [서비스 명세 §12](../../../../docs/spec/company-service.md).
- Git 커밋으로 고정하려면 Hermes 공식 경로도 쓸 수 있다: `hermes plugins install <저장소> --ref <40자 커밋 SHA> --enable`(Hermes는 HEAD가 그 SHA가 아니면 설치를 거부한다). 이 경우에도 3)의 `--check`로 파일 해시를 확인한다.
- 토큰 회수: `oaos-company governance revoke ~/.config/oaos-company/.env --profile alice` — 다음 호출부터 401이고 플러그인은 모든 도구를 차단한다. 다시 발급하면 이전 토큰은 자동으로 폐기된다.
- 플러그인 파일을 고치면 `SHA256SUMS`를 함께 고쳐야 한다(`company-governance-smoke.sh`가 확인).

확인한 Hermes: 0.23.4(커밋 `8fc0374`)의 `hermes_cli/plugins.py`·`plugins_dispatch.py`·`middleware.py`·`gateway/session_context.py` 공개 인터페이스. 이 판에서 실제 로더로 적재·`pre_tool_call` 차단·`llm_request` 교체를 확인했다(2026-12-03). Hermes를 올릴 때는 `company-governance-smoke.sh`의 모의 컨텍스트 시험과 실제 로더 적재를 다시 확인한다.
