# Roast: visual design and friction

38 screenshots viewed (gui2, p3, p4, p6, p7, p8, p9, p10, p12) plus `web/src/styles.css`.

## The three most damaging findings

**1. Nobody is there.** It is the Claude.ai layout recoloured teal: chat list, centred 760px column, pill composer, suggestion chips (`gui2/home-light.png`). Under "무엇을 맡길까요?" the first line is `claude-opus-5-5 · 업무당 최대 $5.00 · 웹 검색` (`Home.tsx:35`). The sidebar footer permanently shows the model id and "API 키 있음", even in the phone drawer (`p12/shots/m-drawer-dark.png`). The assistant has three names: "Kairos", "Claude" ("Claude 제안" in `p6/shots/02-backlog-light.png`; "Claude가 쓸 수 있는 서비스" in `p7/02-list-light.png`) and "비서" (`p4/shots/30-memory-list-light.png`). Its messages carry no name, mark or time (`gui2/conv-collapsed-dark.png`; `TaskView.tsx` renders no timestamps). The header reads `3회 · $0.12` (`TaskView.tsx:351`) and each run ends with "기록 경로 복사". This is a log viewer for an API, billed per sentence in USD.

**2. The owner cannot answer in the conversation.** A question arrives as an amber form with its own input while the real composer is disabled: "위의 질문에 답해 주세요" (`gui2/live-question-light.png`), "승인 요청은 위 카드에서 응답하세요 (메시지는 그 뒤에 전달)" (`p12/shots/m-approval-light.png`, `p8/shots/01-running-stage1-light.png`). Two input boxes, the natural one dead. The approval says `삭제 / Run in bash: rm old.tmp`: a raw English shell string, no consequence, no reversibility. Once resolved it stays full-size above the answer (`p8/shots/03-finished-light.png`).

**3. The owner is the system administrator.** Before the first word: project switcher, folder chip, "모든 명령 확인", and a popover with model, reasoning effort and tool toggles (`p4/shots/50-options-open-light.png`). Settings has 12 sections (`Settings.tsx:30`) exposing "최대 반복 횟수 60회", "응답 길이 한도 64000 토큰" (`p4/shots/10-general-model-light.png`), "서버 주소 127.0.0.1:7911" with four "다시 시작해야 적용" badges (`14-general-advanced-light.png`), and selects like "외부 내용을 본 뒤에만 묻기" (`13-general-policy-light.png`). Connecting a service asks for "실행할 프로그램: npx" and "인수 (한 줄에 하나)" (`p7/05-add-blank-light.png`). Updates want a JSON manifest URL (`p10/about-available-light.png`). A schedule is a seven-field dialog labelled "실행할 프롬프트" (`p6/shots/06-dialog-weekly-light.png`) instead of one sentence said to the assistant.

## Why it looks cheap

- **Type nobody has seen.** `--font` is Segoe UI then Malgun Gothic (`styles.css:27`); nothing is bundled. The screenshots render Inter plus WenQuanYi, so no reviewer has seen the owner's glyphs. Malgun Gothic has no 600 weight, yet 44 of 51 `font-weight` rules use 600. Of 192 `font-size` rules, 164 sit at 12, 12.5, 13, 13.5 or 14px; one heading is 24px. Result: one grey murmur. `word-break: keep-all` covers six selectors (`styles.css:5290`), so Hangul splits mid-word: "저장됩/니다" (`30-memory-list-light.png`), "실행합니/다" (`06-dialog-weekly-light.png`, `p7/05-add-blank-light.png`).
- **Colour without meaning.** `--accent-soft` (26 uses) marks selected nav, briefing banner, suggestion cards, final report and radio choice. `02-backlog-light.png` stacks four card treatments in one scroll. In dark mode "새 대화" is the brightest object on screen (`p6/shots/01-sidebar-dark.png`).
- **Accidental shape.** 21 distinct `border-radius` values; a second `:root` at line 2178; "보안" and "승인 규칙" share one icon (`Settings.tsx:36,40`).
- **No motion.** 11 `transition` lines and six keyframes in 6,984 lines, all spinners, pulses and a shimmer. Nothing enters, settles or shows presence.
- **Flat actions.** Every schedule card has four equal outline buttons (`22-scheduled-fired-light.png`).
- **Explaining instead of designing.** Each page opens with two to four grey lines about implementation: tray, sleep, credential manager, cost per check (`04-schedules-light.png`, `13-settings-watchers-light.png`, `p7/02-list-light.png`, `p12/shots/pc-remote-devices-light.png`).
- **Leaks.** Raw markdown `## 영수증 수집 결과 - PDF **12개**` and "Claude API error 500 (api_error)" printed twice (`p8/shots/03-finished-light.png`); `(os error 2)` (`p7/02-list-light.png`); a "생각 요약" disclosure that opens to its own title (`gui2/conv-expanded-light.png`); the save bar over clipped body text (`13-settings-watchers-light.png`).
- **Vocabulary drift.** 대화 (68 uses), 업무 (49), 작업 (26), 할 일 (19) name one thing; 스킬 versus 배운 절차; 감시, 점검, 알림; "능동성" as a menu label.

## Why it is inconvenient

- Background runs spam the chat list: three "예약 아침 메일 정리 · 11/24 04:5x" rows (`p6/shots/01-sidebar-dark.png`). Reading a night's work means opening each row. Status dots (amber, red, hollow) have no legend (`gui2/home-light.png`).
- On the PC, pending work is a sidebar badge and unlabelled dots (`p6/shots/01-sidebar-light.png`); only the phone gets a "승인 2건 · 질문 1건" bar (`p12/shots/m-home-light.png`).
- The briefing offer repeats on 할 일 and 예약 (`02-backlog-light.png`, `04-schedules-light.png`). Each suggestion waits behind three buttons and opens another thread.
- Work is reported as `셸 pdftotext … | head -20` under "작업 5단계 · 명령 4" (`gui2/conv-expanded-light.png`): a count, not a meaning.
- Dollars appear per helper, per call and per check (`p8/shots/01-running-stage1-light.png`, `p6/shots/11-settings-proactive-light.png`: "$0.0040").
- Theme follows the OS only.

## Ten changes

1. One permanent conversation with a named assistant: mark, timestamps, day separators. The task list becomes history, not navigation.
2. Questions and approvals are chat messages. Reply by typing or one inline button; resolved ones collapse to a line.
3. Approval copy in the owner's words with consequence and reversibility; the raw command sits behind "자세히".
4. Home is a report: done, waiting on you, next. Delete the hero, chips and model line.
5. Remove model ids, tokens, turn counts, dollars and paths from every primary surface. One monthly figure in won.
6. Settings shrinks from 12 sections to three (나, 권한, 연결); the rest goes behind "고급".
7. Bundle Pretendard Variable; a five-step scale (12/14/16/20/28); global `keep-all`; screenshots taken with the shipped font.
8. Three radii, a 4px spacing scale, neutral greys. Teal only for the single primary action, amber only for "needs you".
9. One card component, one primary action per card, the rest in a menu.
10. Presence: work narrated in sentences as it streams, message entrance motion, a live "지금 하는 일" line. Delete every explanatory paragraph; a screen that needs one gets redesigned.
