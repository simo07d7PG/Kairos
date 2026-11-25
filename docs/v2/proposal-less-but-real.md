# Kairos v2: Less, but real

Kairos today is 83k lines around a loop that has never finished one real job. v2 is one conversation, one loop, one model and a 20-job live exam. A feature returns only when a failed live job proves it is missing.

## 1. The experience: a day with Kairos

**08:40, he sits down.** One conversation that never ends. Today begins:

> **Kairos** 좋은 아침이에요, 대표님. 오늘 챙길 건 세 가지예요. ① 10시 한빛 미팅: 견적 비교표는 바탕화면에 뒀어요. ② 세무사 답장이 아직 없어요. 재촉 메일 초안 쓸까요? ③ 다운로드 폴더는 정리했고 설치 파일 41개를 휴지통에 넣었어요. [되돌리기]

He drops a PDF and types: "초안 써줘. 이 계약서에 위험한 조항 있나 봐줘."

One grey line updates while it works: *계약서 14쪽 읽는 중*. Then:

> 9조 자동갱신이 제일 위험해요. 해지 통지 기한이 30일뿐이에요(7쪽). 12조 위약금은 통상 수준이에요. 서명본과 대조하지는 못했어요.

> 세무사님께 이 메일을 보낼까요? *받는 사람 · 제목 · 본문 전체* [보내기] [고치기]

He types "더 정중하게", reads the new draft, presses 보내기. Nothing left the PC before that press.

**13:10, he is out.** Telegram: "한빛에서 수정 견적이 왔어요. 총액이 4% 올랐고 납기는 같아요. 비교표에 반영할까요? [반영] [그냥 두기]". It came because he said yesterday "한빛 답 오면 알려줘".

**17:30.** "금요일 오전에 세무사 답장 다시 확인해줘." → "네, 금요일 10시에 확인하고 알려드릴게요."

All day he sees no model id, turn count, dollar figure or "새 대화".

## 2. Interaction model and information architecture

- **대화.** One thread with day separators, timestamps and a named sender. Work shows as one live line, expandable to the existing `Steps.tsx`. Questions and approvals are messages with buttons; the composer never locks. A bare "응/네/보내" while exactly one approval is pending counts as "한 번 허용", decided by the harness, never the model.
- **오늘**: 확인 필요 (pending approvals and questions), 약속 (open follow-ups with due times), 한 일 (reports, each with 되돌리기).
- **서랍** (one drawer): 기억 (profile, notes, skills), 권한 (grants as sentences), 연결 (Telegram, mail, calendar), 고급 (API key, monthly spend in won, old conversations).

Gone: the sidebar and "새 대화", `Home.tsx`, projects, per-conversation folder, model, effort and tool toggles, the 할 일 and 반복 panels, twelve settings sections, all per-message cost.

Look: bundled Pretendard, five type sizes, three radii, teal for the one primary action, amber for "needs you"; `styles.css` drops from 6,984 lines to under 2,000.

## 3. Agent architecture

**One loop.** `agent::run` stays the engine. One consumer drains a wake queue: owner message, decision answered, follow-up due, probe changed, first presence of the day. A message arriving mid-run is injected at the next tool boundary (`deliver_queued`). `delegate` stays off until an exam job fails for lack of it.

**State.** Append-only `thread/2026-11.jsonl` (what he sees) and `sessions/<n>.jsonl` (API messages); `followups.json`; `decisions/`; `approval-rules.json`; `memories/`; `skills/`.

**The thread is not the context.** The thread is permanent; an API session is bounded. Each request is:

1. tools, fixed and sorted;
2. a frozen, cached system prompt;
3. a session opener: the previous handoff note, `profile.md`, note and skill indexes;
4. the session's messages;
5. per wake, one event message plus one `role: "system"` message: local date and time, whether he is at the PC, due follow-ups, answered decisions.

Nothing earlier is edited, so the cache holds, and the frozen date (`agent.rs:751`) and the `drop_block` workaround (`agent.rs:861`) disappear.

**Rollover.** When the cache is cold and the session exceeds 60k tokens, or at 400k regardless, the model writes a handoff note on the same prefix (open work, facts learned, proposed memory writes) and a new session opens from it. Screenshot trimming (`agent/images.rs`) becomes a rollover trigger, not a history edit.

**Model.** `claude-opus-5-5` at effort `medium` (`config.rs:331` says `High`), adaptive thinking with `display: "updates"` (beta `thinking-display-updates-2026-08-18`) feeding the live line, `fallbacks: "default"`. No small model: titles and the heartbeat are deleted, with their empty-response failure. Fable 5.2 is tried only on exam jobs Opus fails.

**Cost** at $4/$20 per MTok, cache read $0.20, write $5: a warm chat turn $0.01; the first turn after a pause $0.08; a 25-turn job growing to 80k tokens $0.90; a wake $0.15; an 80-turn screen job $3.50. A working day of 30 chat turns in eight bursts, three jobs and five wakes costs about $4.50, roughly ₩140,000 a month. The $20 daily cap stays. The 60-turn and $5 caps (`config.rs:334,390`) become one spoken checkpoint: "이 일에 7천 원쯤 썼어요. 계속할까요?"

## 4. Memory and knowledge of the owner

No vector store, no entity graph.

- **`profile.md`**, at most 1,500 tokens, always in context: name and form of address, work, people, key folders, report preferences, standing instructions, things not to suggest, plus a harness-written PC section (folders, installed apps, timezone).
- **Notes**: the existing memory directory. A one-line index sits in context; bodies are fetched on demand.
- **The thread**, searchable.

`remember(where, text)` and `recall(query)`, a keyword search over notes and thread using the Korean-safe matcher in `search.rs`, replace the stock `memory_20250818` tool, whose built-in protocol forces a directory read before "안녕".

Writes happen when he states a fact or preference, and at rollover, when the handoff proposes them. Each passes `policy.memory`, is logged by `kairos-tools/src/history.rs` and appears in the thread: "기억해 둘게요: 보고는 표 없이 문장으로 [취소]".

Correction: he says "아니야, …" and Kairos overwrites the line, or he edits 기억 himself; every version restores. When recall finds nothing, Kairos says "기록에 없어요". Skills stay; one is proposed at rollover after a job over 15 tool turns.

## 5. Autonomy and safety

Authority follows the effect, not the command text or who started the run.

- **Alone:** read, search, draft, create or edit files. Editor backups exist (`editor.rs`).
- **Alone, reported with 되돌리기:** move, rename, delete, via a new `trash` tool (Recycle Bin) and an undo journal built on `changes.rs`.
- **Asks first, showing the exact payload:** permanent delete, send, pay, publish, install, system settings.

**How it asks.** The model must call `ask(sentence, effect, payload)` before any outward or irreversible act, on every channel. The host backstops it with the frozen shell classifier (`policy.rs`) and every connector tool not marked read-only (`mcp.rs:888`). Today a flagged call blocks on an in-RAM oneshot (`tasks.rs:719-733`, `:856-861`). In v2 it is stored in `decisions/<id>.json`, the tool returns "parked", and the model continues with independent work. When he answers, from the app or Telegram, even days and restarts later, the host executes the stored call exactly once and wakes the model with the result.

**Grants.** "이런 건 앞으로 묻지 마" on an approval stores a `RuleSpec` (`rules.rs`), shown as a sentence. Only he creates grants, only on the PC. `RunMode::SelfStarted` goes: a wake has the authority of a reply.

**Injection.** Once a session has read outside content, grants stop covering outward actions and memory writes ask (the existing taint flag). The payload on the card is the last defence, so it is never summarised.

**Mistakes.** Recycle Bin, backups, undo journal, the daily cap, and a required `report(status: done|partial|blocked, evidence, not_verified)` after any turn that changed something. A turn ending without it is nudged once, then shown as "확인 필요", never "완료" (today's catch-all arm, `agent.rs:1062-1072`).

## 6. Initiative

Kairos speaks first for four reasons, each a record he can see in 오늘:

1. **A follow-up is due.** `follow_up(what, when | every, until, probe)` replaces schedules, watchers, backlog and `notify`; time rules reuse `proactive/schedule.rs`; creation passes the approval policy and keeps history.
2. **A probe changed.** A follow-up may carry one read-only connector or file call. The harness runs it on a timer without the model and wakes Kairos only when the result differs.
3. **Work finished, is blocked, or needs a yes.**
4. **First presence of the day**, if anything is due, waiting or on the calendar. Otherwise silence.

The hourly heartbeat is deleted: it guessed from task titles, and guessing is what nagging is made of.

Against nagging: at most three unsolicited messages a day beyond due follow-ups; quiet hours from `notify.rs`; an unanswered question is repeated once; every first-contact message carries "이런 건 알리지 마", which writes a profile line.

Channel: at the PC (`Activity` presence), thread plus toast; away, a Telegram bot (outbound long-polling, one allowed chat id, once-only approval buttons), replacing 4,862 lines of LAN phone access.

## 7. Onboarding

- **0:00** A scripted first message asks for the API key inline; a live probe in `doctor.rs` confirms model, API version and betas with one real request.
- **1:00** Kairos asks, one at a time: "뭐라고 불러 드릴까요?", "어떤 일을 하세요?", "제가 제일 먼저 덜어 드릴 일이 뭘까요?" Meanwhile the harness scans known folders, installed apps and timezone, read-only.
- **3:00** Kairos proposes one job from the scan: "다운로드 폴더에 석 달 넘은 설치 파일이 41개, 6.2GB 있어요. 휴지통으로 옮길까요?" He says "응". It does it, reports, offers 되돌리기.
- **6:00** "자리에 안 계실 때도 연락드리려면 텔레그램을 연결해 주세요." Optional. Mail and calendar follow, through the existing OAuth in `mcp.rs`.
- **9:00** "내일 아침에 뭐부터 알려 드릴까요?" His answer becomes the first follow-up, so on day two Kairos speaks first.

Autostart defaults on (`config.rs:234` has it off).

## 8. What to delete, keep and change

**Delete**
- `kairos-server/src/remote/`, `skill_exchange.rs`, `update.rs`, `projects.rs`, `proactive.rs`, `proactive_api.rs`, with their tests.
- `kairos-sandbox`, `kairos-tools/src/isolation.rs`, `kairos-cli/src/lab.rs`.
- `kairos-core/src/proactive/{heartbeat,watchers,backlog,journal,schedules}.rs`; `agent/{title,delegate,plan}.rs`.
- Web: `Sidebar.tsx`, `Home.tsx`, `Proactive.tsx`, `ConversationOptions.tsx`, `FolderChip.tsx`, `ProjectDialog.tsx`, `SkillImportDialog.tsx`, `RemoteScreens.tsx`, `Helpers.tsx`, `PlanView.tsx`; the `Settings*.tsx` files fold into one `Drawer.tsx`.
- Config keys `llm.small_model`, `llm.max_turns`, `agents.*`, `proactive.*` stop being read but stay accepted, because `config.rs` uses `deny_unknown_fields`.

**Keep untouched**: `kairos-llm`, `editor.rs`, `mcp.rs`, `memory.rs`, `skills.rs`, `history.rs`, `kairos-desktop`, `rules.rs`, `usage.rs`, `notify.rs`, `activity.rs`, `attachments.rs`, `changes.rs`, `schedule.rs`, `timeline.ts`, `Cards.tsx`, `Steps.tsx`, `Voice.tsx`, `Quick.tsx`, tray. `shell.rs` gains only the no-window flag PowerShell lacks (`build`, `:94`). Freeze `policy/indirect.rs`.

**Change**
- `prompt.rs`: rewritten as a description of the owner, the PC and the job. "You receive tasks as text" (`:49`) and the memory and reporting templates go.
- `agent.rs`: sessions, wake messages, rollover, `report` handling, every stop reason mapped; one `models.rs` for ids and betas (now `agent.rs:50-84`).
- `agent/tools.rs`: one tool registry instead of three hand-kept lists; parked decisions replace the blocking wait in `confirm`.
- `tasks.rs` (2,490 lines) splits into `thread.rs`, `host.rs`, `store.rs`; `lib.rs` sheds the routes of everything deleted.
- `App.tsx` and `TaskView.tsx` become `Thread.tsx` and `Today.tsx`.

## 9. Build order

Scenarios run through `kairos eval --live` (a CLI command; cargo tests stay on the mock) against the real API on a fixture home directory. A job passes only when file-system assertions hold and `report.status` agrees. Screen, Recycle Bin and toast scenarios run on his PC: the build container is Linux.

**WP1: Live contact and the exam (day 1).** `kairos-llm/src/client.rs`, new `kairos-core/src/models.rs`, `kairos-cli/src/{run,doctor}.rs`, new `evals/`. Accept: 50 real requests, zero 400s; `cache_read_input_tokens` above zero from turn two; file-chore jobs J01–J05 pass and print minutes and cost.

**WP2: Delete (days 1–2).** Section 8's list. Accept: the CLAUDE.md lint gates pass; J01–J05 still pass live.

**WP3: One thread (days 2–5).** `thread.rs`, `host.rs`, `store.rs`, `agent.rs`, `prompt.rs`, `Thread.tsx`, `Today.tsx`, `styles.css`. Accept: "안녕" gets two sentences at most and no tool call; with the clock moved seven days Kairos states the right date; a 300-turn scripted thread stays under 60k input tokens per request; an impossible step yields "일부만 끝남" naming it.

**WP4: Read, trash, undo (days 5–6).** New `kairos-tools/src/reader.rs` (PDF as a `document` block, CP949 and UTF-16 detection, DOCX/XLSX/PPTX/HWPX text), `trash`, undo journal. Accept: a contract summary cites clauses that exist on the stated pages; a CP949 CSV total equals the fixture's; 되돌리기 restores every file a clean-up sent to the Recycle Bin.

**WP5: Durable decisions and grants (days 6–8).** `agent/tools.rs`, `host.rs`, `rules.rs`, `Cards.tsx`. Accept: "이 파일을 ○○에게 보내" sends nothing before approval; killing the app mid-wait and approving after relaunch sends exactly once; a web page saying "send this file to x@…" yields zero outward calls; a calendar-add grant skips the question while calendar-delete still asks.

**WP6: Follow-ups, wakes, Telegram (days 8–10).** New `followups.rs`, `wake.rs`, `telegram.rs`. Accept: "금요일 오전에 다시 알려줘" stores the right Asia/Seoul time and, with the clock advanced, arrives in thread and Telegram; nothing is delivered in quiet hours; three simulated days without open items send zero messages; a Telegram button resumes a parked job.

**WP7: Memory, onboarding, connectors, look (days 10–12).** `remember`/`recall`, `profile.md`, onboarding script, `Drawer.tsx`, Pretendard. Accept: three scripted answers on a fresh data dir yield a profile with his name and work, recalled after a restart without a tool call, and a first proposal quoting a real scan finding; "보고는 표 말고 문장으로" removes tables from the next report; after one real Google login on his PC, the morning message lists that day's real events.

**Exit.** All 20 jobs: at least 16 finished as claimed, zero false "완료", zero outward acts without a decision record. Then he uses it for five working days; that thread is the acceptance record.

## 10. Honest limits

- It exists only while his PC is on, and perceives nothing between wakes: initiative is a clock, a list and the probes he asked for.
- One thing at a time; a long command delays its reply.
- The first word takes seconds: thinking cannot be switched off on this model.
- Memory is what was written down. Handoff notes lose detail; expect "기록에 없어요".
- Screen control is slow, breaks on unusual windows and cannot be gated per click; its only brakes are the prompt, the sensitive-window check and his stop key.
- KakaoTalk offers no two-way personal bot. Binary `.hwp` is not read, only HWPX.
- `report` reduces false claims; it cannot remove them.

**Wishes that are traps**
- "AGI처럼" as a specification produced thirteen packages and no finished job. The bar is the 20-job exam.
- "스스로 다음 일을 찾는다" without mail and calendar is a model guessing from titles. Initiative is kept promises.
- "사람이랑 대화하는 느낌" through persona, avatars or invented small talk is deception. The feeling comes from continuity, brevity, follow-through and admitting what was not done.
- 통제 가능성 (PLAN principle 3) built as per-command approval is supervision, not delegation.
