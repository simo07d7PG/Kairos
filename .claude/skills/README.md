# 디자인 스킬 (프로젝트 범위)

이 폴더의 스킬은 이 저장소에서 여는 모든 Claude Code 세션에 자동으로 잡힌다. 원본을 그대로 복사했고,
아래에 적은 파일만 뺐다. 갱신할 때는 같은 출처의 새 커밋을 내려받아 내용을 읽은 뒤 덮어쓴다.

| 스킬 | 출처 (MIT) | 커밋 | 뺀 것 |
| --- | --- | --- | --- |
| `ui-ux-pro-max` | https://github.com/nextlevelbuilder/ui-ux-pro-max-skill (`.claude/skills/ui-ux-pro-max`) | b9f48bb | `scripts/tests` |
| `hallmark` | https://github.com/Nutlope/hallmark (`skills/hallmark`) | 04977e1 | `scripts/` 시험·fixture, `install.mjs`, `install-hook.mjs`(사용자 `~/.claude` 설정을 고침), `refcheck.mjs` |
| `emil-design-eng` | https://github.com/emilkowalski/skills (`skills/emil-design-eng`) | cdc447a | 같은 묶음의 다른 스킬 |

주의

- `hallmark`는 새 페이지용이다. 기존 화면에는 `/hallmark audit <경로>` 또는 `redesign`처럼 이름을 불러야만 쓴다.
- `hallmark/scripts/imagegen.mjs`는 `TOGETHER_API_KEY`가 있을 때만 외부 이미지 API를 부른다. 이 프로젝트에서는 쓰지 않는다.
- `hallmark/scripts/theme.mjs photos`는 Wikimedia Commons에서만 사진을 받는다.
- `ui-ux-pro-max/scripts/search.py`는 Python 3 표준 라이브러리만 쓰고 네트워크를 쓰지 않는다.
- Kairos 고유 규칙(`CLAUDE.md`, `docs/v2/DESIGN.md`)이 스킬 내용보다 우선한다.
