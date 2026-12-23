# CI 실행기

| 레인 | 실행기 | 쓰는 워크플로 |
|---|---|---|
| Linux x86_64·aarch64 | GitHub 호스팅(`ubuntu-24.04`, `ubuntu-24.04-arm`, `ubuntu-latest`) | 전부 |
| Windows | GitHub 호스팅(`windows-latest`) | `cross-platform.yml`, `rust.yml`, `release.yml` |
| macOS arm64 | **프로젝트 소유 Mac의 self-hosted 실행기**(라벨 `self-hosted, macOS, ARM64, oaos-mac`) | `cross-platform.yml`(Personal smoke), `rust.yml`·`release.yml`(`aarch64-apple-darwin` 빌드) |

## macOS self-hosted 실행기 (2026-12-03)

- GitHub 호스팅 macOS 실행기가 배정되지 않아 작업이 자주 취소돼서 바꿨다. 매트릭스 값은 `macos-latest` 그대로 두고 `runs-on`만 바꾼다. 필수 체크 이름 `Personal smoke (macos-latest)`가 바뀌지 않게 하기 위해서다.
- 실행기는 관리자 권한이 없고 로그인할 수 없는 전용 계정으로 돈다. 시스템 서비스로 부팅 때 시작하며, 전원이 연결돼 있을 때만 잠자기를 막는다(`caffeinate -s`).
- 이 저장소 전용으로 등록했다(조직 공유 아님). Rust 도구는 `rust-toolchain.toml`과 같은 1.100.1을, Python은 3.11을 실행기 계정에 미리 설치해 둔다. `actions/setup-python`의 macOS 빌드는 GitHub 호스팅 경로(`/Users/runner`)를 전제하므로 self-hosted에서는 건너뛰고 미리 설치한 3.11인지만 확인한다.
- **공개 저장소 안전장치**: 외부 기여자의 fork PR 워크플로는 관리자가 승인해야 돈다(`all_external_contributors`). 승인 전에는 fork 코드가 이 실행기에서 실행되지 않는다. 승인할 때는 PR 코드에 실행기 계정을 건드리는 명령이 없는지 먼저 본다.
- 실행기가 꺼져 있거나 잠자기 상태면 macOS 작업은 대기열에 남는다. 다른 레인과 필수 체크 판정에는 영향이 없다.
