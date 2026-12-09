# 배포 방법

Kairos는 Windows 설치 파일(NSIS)과 휴대용 zip으로 배포한다. 코드 서명(Authenticode)은 하지 않는다. 설치한 앱은 GitHub 릴리스에서 새 버전을
스스로 찾아 내려받고 설치한다(앱 안 업데이트). 설치는 언제나 사용자가 설정 > 정보에서 누를 때만 한다.

## 버전 올리기

버전의 출처는 하나다: 루트 `Cargo.toml`의 `[workspace.package] version`.
설치 프로그램, `kairos --version`, 설정 > 정보, `/api/info`, 설치 목록의 버전이 모두 여기서 나온다
(`tauri.conf.json`에는 버전을 쓰지 않는다).

1. `Cargo.toml`의 `version`을 올린다 (예: `0.2.0`).
2. `cargo build`로 `Cargo.lock`의 각 크레이트 버전을 갱신하고 같이 커밋한다.
3. 커밋·푸시하면 CI가 설치 파일을 만든다. 설치된 앱이 받아 가는 릴리스는 아래 "새 버전 내보내기"로 만든다.

정보 화면의 커밋(짧은 해시)과 빌드 날짜는 빌드할 때 자동으로 들어간다. git이 없는 소스(압축 파일)에서 빌드하면
커밋은 `unknown`이 되고 빌드는 실패하지 않는다. 필요하면 환경 변수 `KAIROS_GIT_COMMIT`, `KAIROS_BUILD_DATE`(`YYYY-MM-DD`),
`SOURCE_DATE_EPOCH`로 지정한다.

## CI가 만드는 것

GitHub Actions의 `Windows app` 작업이 실행 결과(Artifacts)에 다음을 올린다.

| 아티팩트 | 내용 |
| --- | --- |
| `kairos-setup` | `Kairos_<버전>_x64-setup.exe`: 현재 사용자용 설치 파일 (관리자 권한 불필요) |
| `kairos-windows` | 휴대용 zip: `Kairos.exe`와 `kairos-cli.exe` |
| `kairos-windows-smoke` | 실행 점검의 화면 캡처, 로그, `summary.txt` |

같은 작업이 설치 파일을 실제로 설치해 보고(시작 메뉴 바로가기, 설치 목록 항목, 설치된 앱의 실행·종료), 제거까지
확인한다. 제거 뒤에도 사용자 데이터가 그대로인지 함께 본다. 실패하면 `kairos-windows-smoke`의 `summary.txt`에
설치 폴더 목록, 레지스트리 항목, 바로가기 경로가 남는다.

설치 파일은 Tauri CLI(`packaging/package.json`에 정확한 버전으로 고정, npm)로 만든다. 로컬에서는 만들지 않는다
(NSIS와 Windows가 필요하다). 설정은 `crates/kairos-app/tauri.conf.json`, 설치 폴더와 제거 동작을 보완하는 훅은
`crates/kairos-app/installer/hooks.nsh`, 설치 파일에 `kairos-cli.exe`를 넣는 설정은 `tauri.bundle.conf.json`이다.
`kairos-cli.exe`는 `dist\kairos-cli.exe`(zip에 넣는 복사본)에서 가져온다. `target\release\kairos.exe`(CLI)와 Tauri가 만드는
`target\release\Kairos.exe`(앱)는 Windows에서 대소문자만 다른 같은 경로라서, 앞의 것을 쓰면 CLI 자리에 앱이 들어간다.
`check-bundle.ps1`과 실행 점검이 두 파일이 서로 다른 프로그램인지, `kairos-cli.exe --version`이 끝나는지 확인한다.
Tauri CLI를 올릴 때는 `packaging/`에서 버전을 바꾸고 `npm install --package-lock-only`를 실행한다.

## 설치되는 것

- 프로그램: `%LOCALAPPDATA%\Programs\Kairos\` (`Kairos.exe`, `kairos-cli.exe`, `uninstall.exe`)
- 시작 메뉴 바로가기 `Kairos`, Windows 설정의 "설치된 앱" 항목
- 사용자 데이터는 설치 폴더와 별개인 `%LOCALAPPDATA%\Kairos\` (설정 파일, 대화, 기억, 로그). **제거해도 지우지 않는다.**
  제거는 프로그램 파일, 바로가기, 설치 목록 항목, 자동 시작 항목, 알림 등록만 지운다.

## 앱 안 업데이트

### 어떻게 동작하나

- 앱은 `https://github.com/simo07d7PG/Kairos/releases/latest/download/latest.json`을 읽는다. 이 주소는 초안도 사전 공개도 아닌
  가장 최근 릴리스를 가리킨다. 릴리스가 하나도 없으면 GitHub가 404로 답하고, 앱은 이를 "최신 버전"으로 본다.
- 자동 확인: 앱을 켜고 1분 뒤, 그 뒤로 하루에 한 번. 실패하면(인터넷 끊김 등) 정보 화면에만 조용히 적고 3시간 뒤에 다시 해 본다.
  설정 > 정보의 "자동으로 확인"(설정 파일 `[app] update_check`, 기본값 켜짐)으로 끈다. "업데이트 확인" 버튼은 언제든 쓸 수 있다.
- 새 버전이 있으면 정보 화면에 버전과 바뀐 점(일반 글자, 1200자까지)이 나오고, 왼쪽 아래 `설정` 버튼 옆에 작게 "새 버전"이 붙는다.
- "설치하고 다시 시작"을 누르면: 진행 중인 일(일하는 잡, 답하는 중인 대화)이 있으면 거절한다(HTTP 409). 없으면 설치 파일을
  내려받아 서명을 확인하고, 트레이의 "종료"와 같은 길로 끝낸다(진행 중인 일은 멈췄다가 다시 시작한 뒤 이어서 할 수 있다). 그다음
  설치 파일을 passive 모드(`/P /UPDATE /R`)로 실행하고 앱 프로세스를 끝낸다. 설치 창에는 진행 막대만 나오고 묻는 것은 없다.
- 설치 파일은 `Kairos.exe`와 함께 `kairos-cli.exe`(설치 파일의 resource)도 새것으로 바꾼다. 데이터 폴더는 건드리지 않는다.
  설치가 끝나면 설치 파일이 Kairos를 다시 켠다(`/R`, `nsis_tauri_utils::RunAsUser`). 자동 시작(`--hidden`)으로 켜진 앱에서
  업데이트했어도 다시 켜질 때는 창을 보여 준다(데이터 폴더의 `update-pending` 파일로 안다).
- 서명: 설치 파일은 minisign 키로 서명한다. 앱에는 공개 키가 빌드할 때 들어간다(환경 변수 `KAIROS_UPDATER_PUBKEY`,
  CI는 저장소 변수 `TAURI_UPDATER_PUBKEY`에서 넣는다). 서명이 맞지 않거나, 서명에 적힌 버전이 `latest.json`의 버전과 다르면
  설치하지 않는다. 공개 키 없이 빌드한 앱(로컬 빌드, 키를 등록하기 전의 빌드)은 "이 빌드는 앱 안에서 업데이트할 수 없어요"라고
  표시하고 릴리스 페이지 링크만 보여 준다.
- `kairos-cli.exe`를 터미널에서 실행 중(`kairos serve` 등)이면 설치 파일이 그 파일을 바꾸지 못해 오류 창을 띄울 수 있다. 업데이트
  전에 닫는다.

### 처음 한 번 준비 (저장소 주인)

1. 자기 PC에서 업데이트 서명 키를 만든다. Node.js(https://nodejs.org, LTS)가 있어야 한다. PowerShell에서:

   ```powershell
   npx @tauri-apps/cli@2.12.6 signer generate -w $env:USERPROFILE\.tauri\kairos.key
   ```

   비밀번호를 물으면 정해서 입력한다(비워 둘 수도 있다). `kairos.key`(개인 키)와 `kairos.key.pub`(공개 키) 두 파일이 생긴다.
2. **개인 키 파일과 비밀번호를 안전한 곳에 따로 백업한다.** 잃어버리면 이미 설치된 앱들은 앞으로의 업데이트를 확인할 수 없고,
   새 키로 만든 버전은 사용자가 한 번 직접 설치해야 한다. 개인 키는 저장소에 커밋하지 않는다.
3. GitHub 저장소의 Settings > Secrets and variables > Actions에서:
   - **Secrets** 탭: `TAURI_SIGNING_PRIVATE_KEY` = `kairos.key` 파일의 내용 전체, `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` = 1번의
     비밀번호(비워 뒀으면 만들지 않거나 빈 값).
   - **Variables** 탭: `TAURI_UPDATER_PUBKEY` = `kairos.key.pub` 파일의 내용 전체(한 줄). 공개 키라서 비밀이 아니다.
4. 이 준비 **전에** 설치한 Kairos에는 공개 키가 없어서 스스로 업데이트하지 못한다. 첫 릴리스가 나오면 그 설치 파일을 한 번 직접
   받아 설치한다. 그 뒤부터는 앱 안에서 업데이트된다. CI의 `Windows app` 작업도 변수를 읽으므로, 변수를 등록한 뒤의 CI 설치
   파일은 업데이트를 받을 수 있다.

### 새 버전 내보내기

1. 루트 `Cargo.toml`의 `version`을 올리고(위 "버전 올리기"), `Cargo.lock`과 같이 커밋해 푸시한다.
2. 푸시에서 `Cargo.toml`이 바뀌면 Release 작업이 저절로 돈다. 아직 릴리스가 없는 버전이고 키가 등록돼 있으면 게시하고,
   버전이 그대로이거나(의존성만 바뀐 경우) 키가 없으면 알림만 남기고 건너뛴다. 손으로 돌리는 "Run workflow"(`workflow_dispatch`, `notes` 입력 가능)는
   GitHub이 기본 브랜치(`main`)에 있는 워크플로에만 보여 주므로, 지금은 푸시 실행이 기본이다(손으로 돌리면 문제가 있을 때
   실패로 끝난다). 푸시 실행에는 바뀐 점 입력이 없어 릴리스 설명에 "Kairos <버전>"이 들어간다.
3. 작업이 하는 일: `Cargo.toml`에서 버전을 읽는다 → 태그 `v<버전>`이나 같은 이름의 릴리스가 이미 있거나 키 시크릿·변수가 없으면
   멈춘다 → `Windows app`과 같은 단계로 빌드한다(서명용 설정 `bundle.createUpdaterArtifacts: true`만 더한다) →
   `check-bundle.ps1` → `.github/scripts/release-manifest.ps1`이 `latest.json`을 만들면서 서명이 이 파일·이 버전의 것인지,
   개인 키가 공개 키와 짝인지 확인한다 → `gh release create v<버전>`으로 설치 파일, `.sig`, `latest.json`을 올린 일반 릴리스를 만든다.
4. 게시는 되돌리기 어려운 외부 공개이므로, 버전은 소유자가 원할 때만 올린다.
5. 끝나면 설치된 앱들이 다음 자동 확인 때(또는 "업데이트 확인"을 누르면) 새 버전을 알린다.

`latest.json` 모양(Tauri 업데이터의 정적 형식):

```json
{
  "version": "0.2.0",
  "notes": "바뀐 점",
  "pub_date": "2026-12-09T08:00:00Z",
  "platforms": {
    "windows-x86_64-nsis": { "signature": "<.sig 파일 내용>", "url": "https://github.com/simo07d7PG/Kairos/releases/download/v0.2.0/Kairos_0.2.0_x64-setup.exe" },
    "windows-x86_64": { "signature": "<같음>", "url": "<같음>" }
  }
}
```

예전 버전의 "업데이트 정보 주소"(`[app] update_url`)는 없앴다. 설정 파일에 남아 있어도 읽히기만 하고 쓰이지 않는다.
