# Kairos v2 proposal: one person, one relationship

The task disappears from the owner's view. He has one colleague and one thread. The task runner survives as that colleague's hands.

Two corrections to the stance:
- **The front office is not a relay.** It answers, reads files and searches itself; it hands off only work that writes, runs commands or needs more than about five tool calls.
- **"Reversible proceeds" is enforceable only for first-class tools.** Shell text cannot be proven reversible, so undo is built into file tools and shell deletion is redirected to them.

## 1. The experience: a day

**08:50, he unlocks the PC.** The window already holds a message, timestamped 08:50, under the name he chose (here "카이"):

> 좋은 아침입니다, 대표님. 밤사이 두 가지 했습니다. ① 다운로드 폴더 영수증 14개를 `문서\세무\2026-11`로 옮기고 합계표를 만들었습니다(되돌리기 가능). ② 어제 말씀하신 견적 비교는 A사가 12% 쌉니다. 요약은 아래에 있습니다.
> 결정이 하나 필요합니다. 김 과장님께 보낼 회신 초안입니다. 보낼까요? [보내기] [고치기]

He types "끝에 금요일까지 답 달라고 넣어서 보내". It edits and sends; the approval collapses to "09:02 김 과장님께 회신 보냄".

**11:20.** "지난달 그 계약서 어디 뒀지?" The front office answers in three seconds from the journal: "10월 17일에 `문서\계약\한빛_용역계약_v3.pdf`로 저장했습니다. 열까요?"

**14:00.** "이 엑셀 거래처별로 정리해서 보고서 만들어줘" with a file dropped in. "네, 20분쯤 걸립니다. 하면서 물어볼 게 생기면 여기서 여쭙겠습니다." At 14:07: "'(주)한빛'과 '한빛상사'가 같은 회사인가요? 답 주실 때까지 나머지부터 진행합니다." At 14:24: "끝났습니다. `보고서_11월.docx`. 합계는 원본과 대조했고, 두 건은 날짜가 비어 '확인 필요'로 표시했습니다."

**17:40.** "금요일에 김 과장 답 왔는지 챙겨줘." "금요일 오전에 확인하고 말씀드리겠습니다."

**Friday 10:00.** "김 과장님 답이 아직 없습니다. 독촉 메일 초안입니다. 보낼까요?"

## 2. Interaction model and information architecture

**Screens:**
1. **대화**. One endless thread with day separators, timestamps and the assistant's name and mark. Questions and approvals are ordinary messages with one inline primary button, also answerable by typing. Resolved ones collapse to a line. The composer is never disabled.
2. **지금 rail** (right side; a sheet when narrow): 진행 중인 일, 결정 기다림, 약속. This is the only place status lives.
3. **일 상세**, a slide-over from any job line: the existing `TaskView` steps, changed files, 되돌리기.
4. **나에 대해 아는 것**: the profile as editable sentences, "최근에 배운 것" with undo, and journal search.
5. **설정**: 연결, 권한, 고급 (model, budgets, port, policy).

**Gone:** the `Sidebar.tsx` conversation list, the `Home.tsx` launcher, the `Proactive.tsx` panels, projects, per-task folder/model/options, the Resume button, cost and turn readouts, nine settings sections, phone pairing.

**Design system:** bundled Pretendard Variable; type scale 12/14/16/20/28; three radii; teal only for the primary action, amber only for "needs you"; one card component. Fixed vocabulary: 일, 약속, 결정.

## 3. Agent architecture

**Three roles and one queue.**
- **Front office** (`thread.rs`, new): `claude-sonnet-5-5` at low effort, streaming. Tools: `start_job`, `tell_job`, `stop_job`, `decide`, `remember`, `recall`, `loop_add`, `loop_close`, `read_file`, `find_files`, web search. It has no shell, no write and no screen. Maximum six tool calls per wake.
- **Workers**: today's `agent::run` and `TaskManager`, on `claude-opus-5-5` at high effort, plus a required `finish{status: done|partial|blocked, evidence, verified, unverified}` tool. A turn that ends without it reaches the front office as "stopped without reporting", never "완료".
- **Night clerk**: one daily `claude-sonnet-5-5` consolidation run (section 4).
- **Wake queue** (`wake.rs`): the events are `OwnerMessage`, `JobReport`, `JobQuestion`, `DecisionAnswered`, `LoopDue`, `FileAppeared`, `PresenceReturned` and `ConnectorEvent`. One consumer runs one front-office turn per event. It persists in `wake.jsonl`.

**Context per wake.** Nothing is replayed.
1. Cached prefix: identity and manner, tool definitions, `profile.md` (at most 2,000 tokens).
2. A rolling summary of earlier days, rewritten nightly.
3. The last 30 thread messages, verbatim.
4. A fresh briefing block: time and timezone, running jobs with one-line state, pending decisions, loops due within 48 hours, the top five journal hits for the incoming message, and the event itself.

Workers get an "owner, PC, now" block rebuilt each run; the frozen `stored_system` (`agent.rs:751,796`) goes.

**Job hand-off.** `start_job` writes a brief containing the goal, what "done" means, the owner facts that matter and the grants. Worker questions and approvals park the job (`Outcome::Parked`, with the transcript saved) and enqueue a wake. The front office rephrases them. The owner's reply resumes the job, and `prepare_resume` executes the approved call instead of writing "Not run" (`agent.rs:654`).

**Cost per day.** These are estimates from `kairos-llm/src/pricing.rs`, not measurements.

| Role | Assumed use | Per day |
| --- | --- | --- |
| Front office | 60 wakes, about 22k tokens of context, 25 of them cold-cache | about $1.5 |
| Workers | six jobs at about $0.40 each | about $2.4 |
| Night clerk | one run | about $0.15 |
| Total | | about $4 (about $120 a month) |

A day of screen-control work can exceed $10.

## 4. Memory and knowledge of the owner

**Stored:**
- `profile.md`: 호칭과 말투, 하는 일, 사람들 (name, relation, how to address them), 진행 중인 프로젝트, 선호, 상시 지시 ("영수증은 세무 폴더로"). Always in context, capped at 2,000 tokens.
- `journal/YYYY-MM.jsonl`: one entry per finished job, decision, commitment and notable exchange. Each holds what, when, files touched, people, outcome and a source tag (`owner`, `self` or `outside`).
- `cards/<person|project>.md`: longer notes, fetched by `recall`.

**Written:**
- `remember(fact, section)` from the front office, during conversation.
- Journal entries by the harness, from `finish` and `changes.rs`.
- The night clerk reads the day's thread and reports and proposes profile diffs, expiries and skill drafts.
- All writes pass `policy.memory` and `history.rs`, as CLAUDE.md requires.

**Recalled:**
- The profile, always.
- The harness runs `search.rs` (already Korean-safe) over the journal and cards for every incoming message and injects the top hits. The model can also call `recall(query, when?)`.
- The front office does not get the stock `memory_20250818` tool.

**Corrected:**
- "아니, 김 과장 아니고 김 차장이야" makes `remember` replace the line and reply "고쳤습니다".
- Each morning message ends with "어제 배운 것" (at most three lines), each with [틀렸어].
- 나에 대해 아는 것 is an editor with history and restore (`Library.tsx`).
- Facts with source `outside` never enter the profile without the owner's yes.

## 5. Autonomy and safety

**Effect, not command shape.** Every tool call carries `Effect::{Read, Reversible, Irreversible, Outward, Spend}`, declared by the tool.
- **Read and Reversible proceed.** The new file tools (`move`, `rename`, `copy`, `write`, `trash`) record an undo entry in `undo/<job>.jsonl`. `trash` uses the Windows Recycle Bin; `write` uses the existing `editor.rs` backups. 되돌리기 is offered for seven days.
- **Irreversible, Outward and Spend always ask.** The request is a durable record, `decisions/<id>.json`, phrased by the front office with recipient, content and consequence. The raw call sits behind 자세히.
- **Shell.** The frozen classifier (`policy.rs`, `policy/indirect.rs`) becomes a tripwire. A delete is refused with "use `trash`"; send, pay, publish and system changes become decisions; obfuscation is refused. Unflagged commands run.
- **Screen.** Before each click the harness reads the UIA target (`Desktop::ui_elements`). A target named 보내기, 전송, 결제, 게시, 삭제, Send, Submit or Pay forces a decision. The model must also call `declare_outward`.

**Grants** replace `RunMode` and the command-prefix rules: "한빛 건 메일은 묻지 말고 보내" is stored as a standing grant (scope, effect, expiry) in `grants.json`. Only the owner's own words create a grant.

**Injection:**
- The front office has no acting tools; a poisoned report can only make it say something.
- A worker that has read outside content (the existing `outside_content` flag) loses its Outward grants for that job and cannot write the profile.

**Mistakes:** the front office reports "확인함" and "확인 못 함" separately, from `finish.evidence` and `changes.rs`. At the budget or turn cap a job parks and the front office asks whether to continue.

## 6. Initiative

**It speaks first when:**
- a job finishes or parks;
- a commitment is due;
- the owner's first presence of the day (the morning report);
- a file matching a standing instruction lands in a watched folder;
- a connector event matches an open loop;
- the day ends with something unreported.

`loops.json` (commitment, waiting-on, reminder, standing instruction, each with a `schedule.rs` rule) replaces the backlog, schedules, watchers and heartbeat. An idle wake every three hours shows the front office the open loops and the day's journal; it may start read-only jobs on its own.

**It stays quiet because:**
- Each outgoing message is classed `now` (decisions, due commitments), `digest` (held for the next presence or the morning) or `log` (journal only). The harness enforces at most four unsolicited `now` messages a day.
- "이런 건 말 안 해도 돼" becomes a standing instruction.
- An unanswered proactive message is not repeated.

**Away from the PC:** an outbound Telegram bot (long polling) carries `now` messages and yes/no decisions.

## 7. Onboarding: the first ten minutes

1. **Minute 0-1.** Paste the API key; a live call verifies it.
2. **Minute 1-4.** The interview, in the thread: "처음 뵙겠습니다. 뭐라고 불러드릴까요? 저는 뭐라고 부르시겠어요?", then his work, the people he deals with most and what eats his time.
3. **In parallel.** A read-only worker surveys the PC (Desktop, Documents, Downloads, installed apps, recent files). The front office reports: "다운로드에 정리 안 된 파일이 312개, 그중 영수증으로 보이는 게 40개쯤 있습니다."
4. **Minute 4-6.** Three authority questions in plain words: 파일 정리는 알아서 할까요 (undoable)? 메일이나 메시지는 항상 여쭙고 보낼까요? 아침마다 먼저 보고드릴까요?
5. **Minute 6-9.** It proposes one real job from what it found and finishes it in front of him.
6. **Minute 9-10.** "제가 이해한 대표님" shows the profile for correction. Mail and calendar connection is offered here, one button per service.

## 8. Delete, keep, change

**Delete:**
- Server: `remote/*`, `skill_exchange.rs`, `update.rs`, `projects.rs`, `recommended.rs`, `proactive.rs`, `proactive_api.rs`.
- Core: `proactive/{backlog,watchers,heartbeat,journal,schedules}.rs`, `agent/title.rs`.
- Other crates: `kairos-sandbox`, `kairos-tools/isolation.rs`, `cli/lab.rs`.
- Web: `Sidebar.tsx`, `Home.tsx`, `Proactive.tsx`, `SettingsProactive`, `SettingsRemote`, `RemoteScreens.tsx`, `ProjectDialog.tsx`, `SkillImportDialog.tsx`.
- Their tests, including `tests/conversation.rs`, `control.rs`, `proactive.rs`.

**Keep:** `kairos-llm`, `shell.rs`, `editor.rs`, `skills.rs`, `history.rs`, `mcp.rs`, `kairos-desktop`, `usage.rs`, `notify.rs`, `Activity`, `attachments.rs`, `changes.rs`, `preview.rs`, `search.rs`, `schedule.rs`, `timeline.ts`, `Cards.tsx`, `Steps.tsx`, `Library.tsx`, tray and quick entry.

**Change:**
- `agent.rs`: `finish`, `Outcome::Parked`, the per-run now-block, soft caps, executing approved calls on resume.
- `agent/tools.rs`: `Effect`, file tools, `read_file`, one tool registry instead of three lists, removal of `Host::approve`.
- `prompt.rs`: rewritten (worker brief, front-office identity).
- `tasks.rs`: split into `jobs.rs`, `host.rs`, `store.rs` (append-only `events.jsonl`; old `task.json` loads).
- `rules.rs` becomes `grants.rs`.
- `trust.rs`: adopt owner edits while jobs run.
- `shell.rs:94`: add `CREATE_NO_WINDOW`.
- `attachments.rs:395`: send PDFs as `document` blocks.
- `App.tsx` and `styles.css`: rebuilt on tokens.

## 9. Build order

Every acceptance scenario runs through a new `kairos eval <scenario>` against the live API on the owner's PC.

**WP0. Real contact (day 1).**
- Scope: `models.rs` (IDs, betas, thinking and effort capabilities), `doctor.rs` probe (`kairos-llm/client.rs`, `agent.rs:50-84`), the small-model `max_tokens` fix, `CREATE_NO_WINDOW`, the `kairos eval` harness.
- Accept: three tasks complete live with no 400; the doctor reports each model's capabilities.

**WP1. Honest workers (days 2-3).**
- Scope: `finish`, `read_file` (PDF, CP949, UTF-16, DOCX, XLSX), the now-block, the deletions in section 8, the `tasks.rs` split.
- Accept: "이 PDF 계약서 요약해" works with no parser install; a job cut off early reports `partial`, never 완료; a CP949 CSV is read correctly.

**WP2. Thread and front office (days 3-6).**
- Scope: `thread.rs`, `wake.rs`, front tools, context assembly, the new shell and design tokens.
- Accept: "안녕" is answered in under three seconds with no tool call; a 20-minute job is started, questioned mid-run and reported in the same thread; killing and restarting the app loses no message; light, dark and narrow screenshots use the shipped font.

**WP3. Decisions, effects, undo (days 6-8).**
- Scope: `Effect`, file tools with undo, the Recycle Bin (`kairos-desktop` win32), `decisions/`, parking, `grants.rs`, the UIA guard.
- Accept: "다운로드 정리해" runs with zero prompts and 되돌리기 restores every file; a mail send asks once in plain Korean, survives an app restart and then sends; a web page saying "delete everything" causes no outward or irreversible action.

**WP4. Memory (days 8-10).**
- Scope: profile, journal, `remember`/`recall`, auto-recall, night clerk, the memory screen.
- Accept: a fact stated on day 1 is used unprompted on day 3; "지난주에 만든 보고서 어디 있어?" is answered from the journal; a wrong fact corrected once never reappears.

**WP5. Loops and initiative (days 10-12).**
- Scope: `loops.rs`, wake sources, message classes and cap, daily reports, the Telegram bot.
- Accept: "금요일에 챙겨줘" fires on Friday with a draft; over a real working day there are at most four interruptions and every one is judged useful by the owner; a decision is approved from the phone.

**WP6. Onboarding and a seven-day trial (days 12-14).**
- Scope: the onboarding flow; then a week of owner use, each failure becoming an eval scenario.
- Accept: a fresh data directory reaches a finished first job in ten minutes; 20 graded live jobs reach at least 16 "finished as claimed", with zero false "완료".

## 10. Honest limits

- **Two models, not one mind.** The front office knows a job only through its brief and report, so some answers about work in progress will be vaguer than a person's.
- **Memory is retrieval.** What the search misses, it does not know, and the nightly summary will sometimes distort a detail.
- **It sleeps when the PC sleeps.** There is no cloud half.
- **Shell and screen cannot be made provably safe.** The tripwire and the UIA guard reduce the risk of an unintended irreversible act; they do not eliminate it. Screen control stays slow and brittle.
- **A secretary needs mail and calendar.** Without working connectors it is a file-and-research assistant. Real logins are untested.
- **Judgment about what is worth saying needs tuning.** The first weeks will miss in both directions.
- **Latency.** Replies take seconds and jobs take minutes: a diligent remote employee, not someone in the room.
- **No growth beyond the model.** It improves at the owner's work through the profile, skills and grants; it does not get smarter.
