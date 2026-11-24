# 배포 방법

Kairos는 서명하지 않은 Windows 설치 파일(NSIS)과 휴대용 zip 두 가지로 배포한다. 저장소가 비공개라서 앱이 스스로
내려받는 자동 업데이트는 없다. 새 버전은 사용자가 직접 설치 파일을 받아 실행한다(위치를 알려 주는 선택 기능은 아래 참고).

## 버전 올리기

버전의 출처는 하나다: 루트 `Cargo.toml`의 `[workspace.package] version`.
설치 프로그램, `kairos --version`, 설정 > 정보, `/api/info`, 설치 목록의 버전이 모두 여기서 나온다
(`tauri.conf.json`에는 버전을 쓰지 않는다).

1. `Cargo.toml`의 `version`을 올린다 (예: `0.2.0`).
2. `cargo build`로 `Cargo.lock`의 각 크레이트 버전을 갱신하고 같이 커밋한다.
3. 커밋·푸시하면 CI가 설치 파일을 만든다.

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

## 새 버전 알림용 파일 (선택)

설정 > 정보에서 "업데이트 정보 주소"를 저장하면 Kairos가 하루에 한 번(그리고 "업데이트 확인"을 누를 때) 그 주소의
작은 JSON 파일을 읽어 새 버전이 있으면 알려 준다. 주소를 저장하지 않으면 인터넷 요청을 하지 않는다. 앱은 아무것도
내려받거나 실행하지 않고, 버튼은 `download_url`을 기본 브라우저로 열 뿐이다.

주소는 HTTPS여야 한다(설정 파일에서는 `[app] update_url = "https://..."`). 파일 형식:

```json
{
  "version": "0.2.0",
  "notes": "이번 버전에서 바뀐 점. 일반 글자로만 표시된다.",
  "download_url": "https://example.com/kairos/releases"
}
```

- `version`: `x.y.z` 형식(semver). 지금 버전보다 클 때만 알려 준다. 같거나 낮으면 "최신 버전"으로 본다.
- `notes`: 선택. 4000자까지, 일반 글자로만 보여 주며 서식·링크는 해석하지 않는다.
- `download_url`: `https://` 주소만 허용한다(사용자 이름·비밀번호, 공백 불가).
- 파일 크기는 64 KiB까지, 응답은 15초 안에 와야 하며 `https`가 아닌 곳으로 넘어가는 리디렉션은 거부한다.
- 모양이 맞지 않으면 "확인하지 못했습니다"로 표시하고 3시간 뒤에 다시 시도한다(성공하면 24시간 뒤).

비공개 저장소라면 파일을 어디에 둘지(개인 웹 공간, 공유 링크 등)는 사용자가 정한다.
