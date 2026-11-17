# Kairos

개인 전용 자율 비서의 코어. 텍스트로 업무를 받으면 필요한 수단을 스스로 찾아 끝까지 처리하고,
다음 업무를 스스로 찾아 먼저 질문·연락하는 것을 목표로 한다.

- 실행 대상: Windows 데스크톱 (코어는 Rust, 웹 UI는 TypeScript)
- 기획서: [docs/PLAN.md](docs/PLAN.md)
- 현재 단계: **M0 완료** — 프로젝트 골격, 설정, 로깅, 자동 검사. 비서 기능은 M1부터 구현한다.

## 구성

| 경로 | 역할 |
| --- | --- |
| `crates/kairos-core` | 설정, 로깅, 공통 오류 타입 |
| `crates/kairos-llm` | Claude API 클라이언트 (M1) |
| `crates/kairos-tools` | 도구 실행기, MCP 클라이언트 (M1·M3) |
| `crates/kairos-desktop` | Windows 화면 캡처·입력·UI 자동화 (M3) |
| `crates/kairos-server` | HTTP API 서버 |
| `crates/kairos-cli` | `kairos` 명령 |

## 빌드와 실행

Rust stable(1.90 이상)이 필요하다.

```sh
cargo build
cargo run -p kairos-cli -- doctor        # 실행 환경 점검
cargo run -p kairos-cli -- config show   # 적용된 설정 확인
cargo run -p kairos-cli -- serve         # API 서버 실행 (기본 127.0.0.1:7878)
```

서버 실행 중 `http://127.0.0.1:7878/healthz`에서 상태를 확인할 수 있다.

## 설정

설정 파일은 선택 사항이며, 없으면 기본값으로 동작한다.

| OS | 설정 파일 | 데이터 디렉터리 |
| --- | --- | --- |
| Windows | `%LOCALAPPDATA%\Kairos\config.toml` | `%LOCALAPPDATA%\Kairos\` |
| Linux | `~/.config/kairos/config.toml` | `~/.local/share/kairos/` |

다른 파일을 쓰려면 `--config <파일>` 또는 환경 변수 `KAIROS_CONFIG`를 지정한다.

```toml
[llm]
model = "claude-opus-5-5"
effort = "high"            # low | medium | high | xhigh | max

[budget]
daily_usd = 20.0           # 하루 비용 상한
per_task_usd = 5.0         # 업무 1건 비용 상한

[server]
bind = "127.0.0.1:7878"

[paths]
# data_dir = "D:\\Kairos"  # 기본값은 위 표의 데이터 디렉터리

[policy]
# 항상 사용자 승인을 받는 행동
require_approval = ["delete", "send", "payment", "publish", "system_settings"]
```

API 키는 설정 파일에 넣지 않는다. 환경 변수 `ANTHROPIC_API_KEY`로 전달한다.

| 환경 변수 | 용도 |
| --- | --- |
| `ANTHROPIC_API_KEY` | Claude API 키 |
| `KAIROS_CONFIG` | 설정 파일 경로 |
| `KAIROS_LOG` | 로그 필터 (예: `debug`, `kairos_core=trace,info`) |

로그는 콘솔과 `<데이터 디렉터리>/logs/`(일 단위 회전, JSON)에 기록된다.

## 개발

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

같은 검사가 CI에서 Ubuntu와 Windows 양쪽으로 실행된다.
