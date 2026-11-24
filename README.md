# Kairos

개인 전용 자율 비서의 코어. 텍스트로 업무를 받으면 필요한 수단을 스스로 찾아 끝까지 처리하고,
다음 업무를 스스로 찾아 먼저 질문·연락하는 것을 목표로 한다.

- 실행 대상: Windows 데스크톱 (코어는 Rust, 웹 UI는 TypeScript)
- 기획서: [docs/PLAN.md](docs/PLAN.md)
- 현재 단계: **M3 완료** — 연결 도구(MCP)·웹 검색·Windows 화면 조작까지 써서 업무를 처리한다. 다음은 M3.5(격리 실행 검증).

## 구성

| 경로 | 역할 |
| --- | --- |
| `crates/kairos-core` | 설정, 로깅, 에이전트 루프, 승인 정책, 사용량 기록 |
| `crates/kairos-llm` | Claude API 클라이언트 (스트리밍, 재시도, 비용 계산) |
| `crates/kairos-tools` | 셸, 파일 편집기, MCP 클라이언트 (공식 SDK `rmcp`) |
| `crates/kairos-desktop` | Windows 화면 캡처·마우스·키보드·UI 자동화, 비상 정지 단축키 |
| `crates/kairos-sandbox` | Microsoft Execution Containers(MXC) 격리 실행 (M3.5 검증 중) |
| `crates/kairos-server` | 웹 UI와 HTTP API 서버 (업무 실행·승인·실시간 이벤트) |
| `crates/kairos-cli` | `kairos` 명령 |
| `crates/kairos-app` | 데스크톱 앱 (Tauri 2 창 + 서버 내장) |
| `web/` | 웹 UI (TypeScript, React, Vite). 빌드 결과가 서버 실행 파일에 내장된다 |

## 빌드와 실행

### 데스크톱 앱 (가장 쉬운 방법)

터미널 없이 창 하나로 쓰는 앱이다.

1. GitHub의 최신 CI 실행(Actions)에서 `kairos-windows` 아티팩트를 내려받아 압축을 푼다.
   (직접 빌드하려면 웹 UI를 빌드한 뒤 `cargo build --release -p kairos-app`; 결과는 `target/release/kairos-app.exe`.)
2. `Kairos.exe`를 더블클릭한다. 창이 열리고 Kairos 화면이 나온다.
3. 처음에는 창에 API 키 입력란이 나온다. 키를 붙여 넣고 저장하면 바로 업무를 맡길 수 있다.
   키는 Windows 자격 증명 관리자에만 저장되고, 나중에 왼쪽 아래의 `설정`에서 바꾸거나 지울 수 있다.

앱은 PC 안에서만 서버를 열며, 고정 포트 47831을 먼저 쓰고 이미 쓰는 중이면 빈 포트를 고른다(`kairos serve`의 7878과는 부딪히지 않는다).
포트가 같아야 화면의 주소가 매번 같아지므로, 앱을 다시 켜면 마지막으로 보던 대화와 사이드바 상태가 그대로 돌아온다.
창을 닫으면 진행 중인 업무가 멈추고 앱이 종료된다. 같은 아티팩트의 `kairos-cli.exe`는 아래의 `kairos` 명령과 같다.
Windows 11에는 WebView2가 들어 있다. 앱은 한 번에 하나만 실행된다.

### 명령줄

Rust stable(1.90 이상)과 Node.js 22 이상이 필요하다. 웹 UI를 먼저 빌드해야 서버에 내장된다
(빌드하지 않으면 서버는 안내 페이지만 보여 준다).

```sh
cd web && npm ci && npm run build && cd ..   # 웹 UI 빌드 (web/dist)
cargo build --release                    # target/release/kairos(.exe)
kairos auth set                          # API 키 저장 (Windows 자격 증명 관리자; 웹 화면·앱의 `설정`에서도 가능)
kairos doctor                            # 실행 환경 점검
kairos run "이 폴더의 CSV를 월별로 합쳐서 summary.xlsx로 만들어줘"
```

`cargo run -p kairos-cli -- <명령>`으로 빌드 없이 실행해도 된다.

### 웹 화면 (`kairos serve`)

```sh
kairos serve --open
```

서버가 뜨면 접근 토큰이 들어 있는 링크(`http://127.0.0.1:7878/#token=...`)를 출력하고, `--open`이면 브라우저로 연다.

화면은 대화형 앱처럼 구성된다.

- **사이드바(왼쪽)**: `새 대화` 버튼, 검색 상자, 날짜별(오늘·어제·지난 7일·이전) 대화 목록. 진행 중·답변 대기·비정상 종료인 대화만 작은 점으로 표시한다.
  접기 버튼으로 접을 수 있고(상태는 기억된다), 좁은 창(약 760px 이하)에서는 위에 겹쳐 열린다. 아래쪽에 `설정`과 모델·API 키 상태가 있다.
- **새 대화**: 큰 입력 카드에 업무를 적고 Enter로 보낸다(Shift+Enter는 줄바꿈). 카드 안에서 작업 폴더(비우면 `문서\Kairos`)를 바꾸고
  `모든 명령 확인`을 켤 수 있다. API 키가 없으면 이 자리에 키 입력란이 나온다.
  작업 폴더 칩을 누르면 메뉴가 열린다. Windows 앱에서는 `폴더 선택…`으로 폴더 선택 창을 띄우고, `경로 직접 입력`으로 경로를 적을 수도 있으며,
  최근에 쓴 폴더 5곳이 목록에 남는다. 폴더 선택 창을 쓸 수 없는 환경(예: Linux에서 `kairos serve`)에서는 경로 입력과 최근 폴더만 나온다.
- **대화 보기**: 가운데 한 줄 레이아웃. 내 메시지는 오른쪽 말풍선, 답변은 본문으로 보인다. 생각 요약과 명령·파일 작업은
  `작업 4단계 · 명령 3, 파일 수정 1`처럼 한 줄로 접혀 있고(진행 중에는 지금 하는 일을 표시), 눌러서 각 단계와 결과를 펼친다.
  승인 요청과 질문은 눈에 띄는 카드로 바로 나오며 허용/거절과 답변을 여기서 한다. 끝나면 결과는 얇은 한 줄로만 남고, 실패·거절·한도 도달은 눈에 띄게 표시한다.
- **아래 입력창**: 업무가 진행 중이면 중단 버튼이 나온다. 끝난 업무에서는 새 메시지를 보내 같은 대화를 이어갈 수 있다(후속 지시).
  중단·끊김·한도 도달·실패로 멈춘 업무는 입력창 위의 `이어서 진행`으로 그대로 계속한다. `…` 메뉴에서 끝난 대화를 `삭제`한다.
- **파일 첨부**: 두 입력창 모두 클립 버튼으로 파일을 고르거나, 입력 카드 위로 파일을 끌어다 놓거나, 클립보드의 이미지를 붙여넣는다
  (스크린샷은 `붙여넣은 이미지.png`로 붙는다). 한 번에 10개, 파일당 25MB까지다. 올리는 동안은 진행률이 보이고 보내기가 잠긴다.
  첨부한 파일은 업무 폴더 안 `attachments/`에 복사되어 Claude에게 경로 목록으로 전달되고, 그림(png·jpeg·gif·webp)은 Claude가 바로 볼 수 있게
  함께 보낸다. 너무 큰 그림은 경로만 전달한다. 대화에는 첨부한 파일이 칩과 그림 미리보기로 남는다.
  올렸지만 보내지 않은 파일은 하루 뒤 서버를 다시 시작할 때 지워진다. API는 `POST /api/uploads?name=<파일 이름>`(본문은 파일 그대로)이 돌려주는 `id`를
  `POST /api/tasks`와 `POST /api/tasks/{id}/messages`의 `uploads`에 넣는 방식이다.
- **결과 열기**: 업무가 끝나면 그 실행에서 만들거나 고친 파일(편집 도구가 쓴 파일과 작업 폴더에서 새로 바뀐 파일, 최대 200개)이 `결과 파일` 목록으로 나오고,
  각 파일을 `열기`(기본 프로그램) 또는 `폴더에서 보기`로 연다. `…` 메뉴의 `작업 폴더 열기`는 작업 폴더를 연다.
  열 수 있는 곳은 그 업무의 작업 폴더와 업무 폴더 안으로 한정되고(링크로 밖을 가리켜도 거절), 실행 파일·스크립트(`.exe`, `.bat`, `.ps1` 등)는 바로 열지 않고
  `폴더에서 보기`만 허용한다. 파일과 폴더 열기, 폴더 선택 창은 서버를 실행하는 PC에서 동작하므로 `kairos serve`를 다른 PC에서 쓰면 그 PC에서 열린다.
- **비서가 본 화면**: 화면 도구의 스크린샷과 확대 화면은 업무 폴더(`workspaces/<id>/screens/NNNN.png`)에 파일로 남고, 그 단계 아래에 썸네일로 보인다.
  썸네일을 누르면 크게 보며(Esc 닫기, 좌우 화살표로 이전·다음 화면), 대화 속 오래된 그림이 자리표시 문구로 바뀐 뒤에도 기록으로 남는다.
  업무당 400장까지 보관하고 넘으면 오래된 것부터 지우며 대화에 알린다. 업무를 삭제하면 함께 지워진다. 기록(`task.json`)에는 파일 이름만 들어간다.
  `GET /api/tasks/{id}/screens/{name}`이 그 업무의 `screens` 폴더 안 PNG만 내준다.
- **진행 계획**: 3단계 이상의 일이면 Claude가 `update_plan` 도구로 짧은 체크리스트(대기·진행 중·완료·건너뜀)를 만들고 단계가 끝날 때마다 고친다(승인 불필요).
  업무가 진행되는 동안 입력창 위에 접을 수 있는 목록과 진행 수로 고정되고, 끝난 뒤에는 대화 안에 접힌 요약으로 남는다. 최신 계획은 `task.json`의 `plan`에 저장된다.
- **답변 표시**: 코드 블록(언어 표시·복사 버튼·구문 강조), 표(넓으면 가로 스크롤), 체크리스트, 수식(`$...$`, `$$...$$`), 답변 전체 복사 버튼.
  구문 강조(highlight.js)와 수식(KaTeX)은 처음 필요할 때 따로 불러온다. 답변 글은 신뢰하지 않으므로 HTML로 넣지 않고 화면 요소로만 그리며, KaTeX는 `trust: false`다.
- **미리보기 패널**: `결과 파일`, 보낸 첨부, 단계의 파일 경로를 누르면 대화 오른쪽(좁은 창에서는 전체 화면)에 열린다(Esc로 닫기).
  Markdown은 렌더링(원본 전환), 코드·텍스트는 줄 번호와 강조, CSV·TSV는 표(앞 200행), 그림, PDF(브라우저 뷰어)를 보여주고,
  HTML은 기본이 원본이며 `화면`을 고르면 스크립트가 꺼진 샌드박스 프레임에서 보여준다. 그 밖의 형식은 이름·크기와 `열기`·`폴더에서 보기`만 나온다.
  `GET /api/tasks/{id}/file?path=...`(첨부는 `&from=attachments`)는 `열기`와 같은 범위 검사(작업 폴더·업무 폴더 안, 링크로 나가면 거절)를 하고,
  10MB를 넘으면 413과 크기만 돌려준다. 내용 형식은 이름이 아니라 내용으로 짧은 목록(그림·PDF·텍스트·그 외)에서만 정하며 HTML·SVG는 `text/plain`으로 내보낸다.
- **설정(모달)**: 일반(모델·한도·폴더·도구, 읽기 전용), API 키, 배운 절차(스킬), 정보(버전·데이터 폴더·단축키).
- **단축키**: Ctrl+Shift+O 또는 Ctrl+N으로 새 대화, Esc로 모달·메뉴 닫기.

이 서버는 PC에서 명령을 실행할 수 있으므로 모든 API 요청에 토큰이 필요하다. 토큰은
`<데이터 디렉터리>/server-token`에 저장되며, 파일을 지우고 서버를 다시 시작하면 새로 만들어진다.
기본으로 이 PC(`127.0.0.1`)에서만 접속할 수 있다. 업무 목록과 진행 기록은 서버를 다시 시작해도 남으며(최근 200건),
서버가 꺼질 때 진행 중이던 업무는 `끊김`으로 표시되어 이어서 진행할 수 있다.
동시에 진행할 수 있는 업무는 3건까지다(`server.max_running_tasks`).

### 업무 맡기기 (`kairos run`)

현재 폴더(또는 `--dir`로 지정한 폴더)를 작업 폴더로 삼아 업무를 처리한다.
진행 상황(생각 요약, 실행한 명령, 결과)이 실시간으로 표시되고, 끝나면 결과 보고와 비용이 나온다.

| 옵션 | 동작 |
| --- | --- |
| `--dir <폴더>` | 작업 폴더 지정 |
| `--model <ID>`, `--effort <수준>` | 이번 업무만 모델·사고 강도 변경 |
| `--max-turns <N>` | 최대 반복 횟수 |
| `--ask` | 모든 셸 명령을 실행 전에 확인 |
| `--approve-all` | 모든 행동을 묻지 않고 승인 (주의) |

승인 규칙

- 파일 읽기와 작업 폴더 안의 파일 수정은 바로 실행한다. 수정 전 원본은 업무 폴더의 `backups/`에 보관한다.
- 작업 폴더 밖에 쓰는 파일, 그리고 삭제·전송·게시·시스템 변경으로 보이는 셸 명령은 실행 전에 묻는다.
- 셸 명령 판별은 알려진 명령어와 패턴을 찾는 방식이라 완벽하지 않다. 모든 명령을 확인하려면 `--ask` 또는 `policy.shell = "ask"`를 쓴다.
- 터미널이 없는 환경(예: 파이프 입력)에서는 승인이 필요한 행동을 거절한다.
- 업무별·일별 비용 상한에 닿으면 멈춘다. `Ctrl+C`로 언제든 중단할 수 있다.

업무마다 `<데이터 디렉터리>/workspaces/<업무 ID>/`에 대화 기록(`transcript.json`)과 백업이 남는다.

### 기억과 이어서 진행 (M4)

- `kairos tasks`: 최근 업무 목록(ID, 상태, 반복 횟수, 비용).
- `kairos resume <ID> [메시지...]`: 중단·오류·한도 도달로 멈춘 업무를 대화 기록에서 이어서 진행한다. 실행되지 못한 도구 호출은
  "실행 안 됨"으로 정리하고, 상황이 바뀌었을 수 있으니 현재 상태부터 확인하라고 알려 준다.
  메시지를 붙이면 그 내용이 새 사용자 발언으로 이어지며(중단 안내 대신), 끝난 업무와 Claude가 거절한 업무도 이렇게 이어갈 수 있다.
  거절된 업무는 거절된 답변을 다시 보내지 않고 메시지만 덧붙인다. 웹 화면의 아래 입력창도 같은 기능이며 API는 `POST /api/tasks/{id}/messages`다.
  반복 횟수와 업무당 예산은 이어서 진행할 때마다 새로 주어지고, 하루 예산은 그대로 적용된다.
  같은 업무를 웹과 터미널에서 동시에 실행할 수는 없다.
- `kairos delete <ID>...` / `kairos delete --older-than <일수>`: 업무 기록(대화 기록, 백업)을 지운다. 실행 중인 업무는 건너뛴다.
- **기억**: 비서는 `<데이터 디렉터리>/memories/`에 사용자 선호와 사용자에 관한 사실(`preferences.md`)을
  기록해 다음 업무에 활용한다. (예전 `procedures/` 노트는 그대로 두며, 새 절차는 아래 스킬로 저장한다.) 비밀번호·키 같은 비밀은 저장하지 않는다. `tools.memory = false`로 끈다.
  - 기억은 이후 모든 업무가 읽으므로, 웹 페이지·연결 도구 결과·화면을 본 뒤에 기억을 고치려 하면 먼저 묻는다
    (`policy.memory`: `guarded` | `ask` | `auto`). 셸 출력과 파일 내용은 이 판단에 포함되지 않는다.
  - 바뀌거나 지워진 내용의 이전 본과 변경 기록(`log.jsonl`)은 `<데이터 디렉터리>/memory-history/`에 남아 직접 되돌릴 수 있다.
- **스킬(배운 절차)**: 힘들게 해결한 업무의 절차는 `<데이터 디렉터리>/skills/<이름>/SKILL.md`에 스킬로 저장된다
  (`name`·`description` 머리말 + 마크다운 지침). 새 업무의 시스템 프롬프트에는 스킬 이름과 한 줄 설명 목록이 들어가고,
  비서는 맞는 스킬을 `skill` 도구로 열어 따르며 더 나은 방법을 찾으면 고쳐 저장한다. `tools.skills = false`로 끈다.
  - 스킬도 이후 업무가 읽으므로 기억과 같은 보호(`policy.memory`)와 승인 흐름을 쓴다. 열람은 묻지 않는다.
  - 바뀌거나 지워진 스킬의 이전 본과 변경 기록은 `<데이터 디렉터리>/skills-history/`에 남는다.
  - 웹 UI 설정 창에서 저장된 스킬 목록을 볼 수 있다(읽기 전용, `GET /api/skills`).
- **화면 이미지**: 대화에 쌓인 스크린샷이 20장(`tools.max_images`)을 넘으면 오래된 것부터 안내 문구로 바꿔 10장만 남긴다.
- **긴 업무**: 대화가 길어지면(`llm.compact_at_tokens`, 기본 15만 토큰) 앞부분을 요약해 계속 진행한다.

### 도구 (M3)

비서는 다음 순서로 수단을 고른다: 연결 도구(MCP) → 명령·스크립트 → 화면 조작.

**연결 도구 (MCP)**: 설정 파일에 MCP 서버를 등록하면 그 도구를 우선 사용한다. Windows 11에서 에이전트
레지스트리(`odr.exe`, 빌드 26220.7262 이상)가 있으면 파일 탐색기 등 Windows 기본 연결 도구도 자동으로 찾는다.

```toml
[[mcp.servers]]
name = "windows-mcp"          # 도구 이름 앞에 붙는 짧은 이름
command = "uvx"
args = ["windows-mcp"]
approval = "read_only"        # read_only: 읽기 전용 도구만 바로 실행 | ask: 매번 확인 | auto: 묻지 않음
```

**웹 검색·웹 페이지 읽기**: Anthropic 서버에서 실행된다. 검색 1회당 약 $0.01이 추가된다. `tools.web = false`로 끈다.

**화면 조작 (Windows)**: 스크린샷을 보고 마우스·키보드를 쓰며, 앱의 버튼·입력란 위치는 UI 자동화로 읽는다.

- 업무마다 처음 화면을 쓰기 전에 한 번 허락을 묻는다(`policy.desktop`: `ask_once` | `ask` | `auto`).
- 사용자가 마우스·키보드를 쓰는 동안에는 기다렸다가 이어서 한다.
- **`Ctrl+Alt+Esc`를 누르면 즉시 멈춘다.**
- 비밀번호 관리자·뱅킹·결제 창(`policy.sensitive_windows`)에서는 클릭·입력마다 다시 묻는다.
- 화면은 한 번에 한 업무만 쓴다.
- 관리자 권한 창과 UAC 확인 창, 잠금 화면은 Windows 보안상 조작할 수 없다.

`kairos doctor`로 화면 캡처와 각 MCP 서버 연결을 점검할 수 있다.

### 격리 실행 점검 (`kairos lab sandbox`, M3.5)

Windows 11의 Microsoft Execution Containers(MXC)가 이 PC에서 Kairos에 쓸 만한지 확인한다.

```sh
kairos lab sandbox            # 프로세스 격리: 작업 폴더 안/밖 쓰기, 네트워크 차단·허용
kairos lab sandbox --session  # 세션 격리까지: 별도 세션에서 화면 캡처·마우스·창 열기
```

`--session`은 임시 Windows 계정을 만들었다가 지우고, 그 안에서 메모장을 잠깐 연다.
결과는 화면과 `<데이터 디렉터리>/lab/mxc-<시각>.txt`에 남는다. 아직 업무 실행에는 쓰지 않으며,
결과에 따라 셸 명령을 격리 실행하고 화면 작업을 별도 세션으로 옮길지 정한다.

### 그 밖의 명령

| 명령 | 동작 |
| --- | --- |
| `kairos auth set` / `status` / `clear` | API 키 저장·확인·삭제 (저장은 Windows 전용) |
| `kairos doctor` | 설정, 데이터 디렉터리, API 키, 화면 캡처, MCP 서버 연결 점검 |
| `kairos config show` | 적용된 설정 확인 |
| `kairos serve [--open]` | 웹 화면과 API 서버 실행 (기본 `127.0.0.1:7878`) |
| `kairos tasks [-n 개수]` | 최근 업무 목록 |
| `kairos resume <ID> [메시지...]` | 멈춘 업무 이어서 진행 (메시지가 있으면 끝난 업무에 후속 지시) |
| `kairos delete <ID>...` | 업무 기록 삭제 (`--older-than <일수>`로 오래된 것 일괄 삭제) |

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
max_tokens = 64000         # 응답 1회 출력 상한 (생각 포함)
max_turns = 60             # 업무 1건의 최대 반복 횟수
refusal_fallback = true    # 안전 분류기가 거절하면 다른 모델로 재시도
compact_at_tokens = 150000 # 대화가 이만큼 길어지면 앞부분 요약 (0: 끔, 최소 50000)

[budget]
daily_usd = 20.0           # 하루 비용 상한
per_task_usd = 5.0         # 업무 1건 비용 상한

[server]
bind = "127.0.0.1:7878"
max_running_tasks = 3      # 동시에 진행할 수 있는 업무 수

[paths]
# data_dir = "D:\\Kairos"  # 기본값은 위 표의 데이터 디렉터리
# default_workdir = "D:\\Work"  # 작업 폴더를 지정하지 않은 업무의 폴더 (기본: 문서\Kairos)

[tools]
shell_timeout_secs = 120   # 셸 명령 1회 시간 제한
web = true                 # 웹 검색·웹 페이지 읽기
desktop = true             # 화면 조작 (Windows)
memory = true              # 업무 사이에 선호·사용자 관련 사실을 기억
skills = true              # 힘들게 해결한 절차를 스킬로 저장해 재사용
max_images = 20            # 대화에 남겨 둘 이미지 수 (넘으면 절반으로 줄임)
mcp_timeout_secs = 300     # MCP 도구 호출 1회 시간 제한

[policy]
# 항상 사용자 승인을 받는 행동
require_approval = ["delete", "send", "payment", "publish", "system_settings"]
shell = "auto"             # auto: 위 행동으로 보이는 명령만 확인 | ask: 모든 명령 확인
desktop = "ask_once"       # ask_once: 업무당 한 번 | ask: 클릭·입력마다 | auto: 묻지 않음
memory = "guarded"         # 기억·스킬 쓰기. guarded: 외부 내용을 본 뒤의 쓰기만 확인 | ask: 항상 | auto: 묻지 않음
# sensitive_windows = ["Bitwarden", "뱅킹", ...]  # 클릭·입력마다 확인할 창 제목

[mcp]
windows_registry = true    # Windows 에이전트 레지스트리의 연결 도구도 사용
windows_registry_approval = "read_only"
```

API 키는 설정 파일에 넣지 않는다. 앱·웹 화면의 `설정`이나 `kairos auth set`으로 Windows 자격 증명 관리자에 저장하거나,
환경 변수 `ANTHROPIC_API_KEY`로 전달한다(환경 변수가 우선).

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
cd web && npm run build     # 타입 검사 포함
```

웹 UI만 고칠 때는 `kairos serve`를 띄운 채 `cd web && npm run dev`로 개발 서버를 쓰면 된다(API는 7878로 전달).

같은 검사가 CI에서 Ubuntu와 Windows 양쪽으로 실행된다. CI는 그 밖에 다음도 확인한다.

- **Windows 실행 점검** (`windows-app` 작업, `.github/scripts/windows-smoke.ps1`): 빌드한 `Kairos.exe`를 API 키 없이 띄워
  `/healthz`와 `/api/info`가 응답하는지, 보이는 메인 창이 있는지 확인하고 화면을 캡처한 뒤 창을 닫아 정상 종료되는지 로그로 확인한다.
  캡처와 로그는 `kairos-windows-smoke` 아티팩트로 올라간다.
- **Windows 데스크톱 테스트** (`check` 작업): 실제 Windows 러너에서 화면 캡처, 확대, 마우스 이동, UI 자동화, 전경 창을 시험한다
  (`KAIROS_DESKTOP_TESTS=1`일 때만 실행되므로 평소 `cargo test`는 건너뛴다). 캡처는 `kairos-desktop-tests` 아티팩트로 올라간다.
- **실제 API 점검** (`real-api` 작업): 저장소 비밀값 `ANTHROPIC_API_KEY`가 있을 때만 `kairos lab api`를 실행한다. 없으면 건너뛴다.

### 실제 API 점검 (`kairos lab api`)

키가 있으면 로컬에서도 실행할 수 있다. 작은 모델(`--model`로 변경)로 아주 짧은 업무 하나를 에이전트 루프로 보내
스트리밍, 모델 응답, 셸 도구 왕복, 비용 기록을 점검한다. 임시 폴더에서 실행하며 비용 상한은 코드에서 0.25달러로 고정되어 있다.
키는 출력하지 않는다.

### API 타입 생성

`web/src/generated/api.ts`는 서버의 Rust 타입(`crates/kairos-server`)에서 `ts-rs`로 생성한다(손으로 고치지 않는다).
서버 API 타입을 바꾸면 다시 생성해 커밋한다.

```sh
KAIROS_UPDATE_TYPES=1 cargo test -p kairos-server typegen
```

커밋된 파일이 오래되면 `cargo test`가 실패하므로 CI가 어긋남을 잡는다. `web/src/types.ts`는 이 파일을 다시 내보내고 `ACTIVE`, `RESUMABLE` 같은 화면용 값만 둔다.
