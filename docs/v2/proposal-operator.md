# Kairos v2 proposal: an autonomous operator with a world model

Thesis: one always-on operator that owns a written model of the owner's world, a list of promises and a wake queue. Jobs become its hands, not the product.

## 1. The experience: a day

**08:40, PC unlock.** One conversation; at the top, the morning message:

> "좋은 아침입니다. 밤사이 세 가지 했습니다. ① 다운로드 폴더 영수증 12건을 `문서/경비/11월`로 옮기고 엑셀에 반영했습니다(합계 대조 완료). ② 김 부장님 계약서 수정본이 왔습니다. 지난 버전과 달라진 조항은 3개, 위약금이 10%에서 15%로 올랐습니다. ③ 금요일 세무사 미팅 자료는 2분기 매출표가 없어 초안까지만 했습니다. 결정 필요: 박 대리님께 보낼 견적 회신 초안, 보낼까요?"

Under it, one inline card: the mail text in full, `보내기` / `고쳐서` / `나중에`.

**08:42.** Owner types: "보내. 그리고 위약금은 10%로 다시 얘기해보자고 김 부장한테 초안 써놔." Kairos: "보냈습니다. 김 부장님 초안은 10분 안에 올리겠습니다. 답이 수요일까지 없으면 다시 알려드릴게요." A promise row appears in 약속: "김 부장 회신 대기 · 수 18:00".

**14:00.** A job fails its check. Kairos does not say 완료: "매출표 합계가 원장과 23만 원 다릅니다. 원인은 10월 반품 2건으로 보입니다. 맞게 고친 버전과 원본 둘 다 뒀습니다. 어느 쪽으로 갈까요?"

**16:30.** Owner: "앞으로 견적서는 부가세 별도로 써." Kairos: "기억했습니다." Chip: `기억함 · 취소`.

**18:05.** "김 부장님 답이 없습니다. 내일 오전에 한 번 더 보낼까요, 전화하실 건가요?"

**Night.** Reflection merges the day into the world model and drafts the receipt procedure as a tool.

## 2. Interaction model and information architecture

Three surfaces, one name ("Kairos"; "Claude", "비서", "능동성" leave the UI).

- **대화** (default, 90% of use): one permanent thread with day separators, timestamps and a mark. Approvals, questions and reports are messages. The composer is never disabled: typing "응" under a question answers it. One live line under the header: "지금: 영수증 12건 중 7번째 대조 중". Work detail (`Steps.tsx`) sits behind "어떻게 했는지".
- **약속** (right rail, collapsible): open loops in three groups: 내가 답할 것, Kairos가 하는 중, 기다리는 중.
- **아는 것** (drawer): the world model as readable pages (나, 사람, 프로젝트, 루틴, 도구) with every fact editable and sourced ("11/24 대화에서").
- **설정**: three sections: 나, 권한(grants and undo history), 연결. Everything else under 고급.

Gone: conversation sidebar, 새 대화, Home hero and chips, projects, per-task folder chip, "모든 명령 확인", options popover, model ids and dollars (one monthly won figure in 설정), backlog and schedule panels and the schedule dialog, phone pairing, skill import. Old tasks stay searchable as 기록.

Away from the PC: an outbound Telegram bot (long polling, no inbound port) carries messages and once-only approvals.

## 3. Agent architecture

**Roles** (model ids from `kairos-llm/src/pricing.rs`; all unverified until WP0):

| Role | Model, effort | Does |
| --- | --- | --- |
| Operator | `claude-opus-5-5`, medium | Talks in the thread, decides, starts jobs, updates the world. Short turns. |
| Worker | `claude-opus-5-5`, high; `claude-fable-5-2` on escalation | Today's `agent::run` in `workspaces/<id>`, unchanged loop. |
| Critic | `claude-sonnet-5-5`, high, fresh context | Checks a worker's `finish` claim with read-only tools, max 8 turns. |
| Triage | `claude-haiku-5-5`, thinking off | Classifies raw events: drop, note, wake. |
| Reflector | `claude-opus-5-5`, nightly | Consolidates the world model, proposes tools and grants. |

**Wake queue** (`kairos-core/src/wake.rs`, durable `wake.jsonl`, one consumer): owner message, job report, loop due (`proactive/schedule.rs` kept), decision resolved, external event (folder watcher on Downloads/Desktop/granted folders, mail and calendar polls through MCP, PC unlock, app start). Triage stands between raw events and the operator.

**Context per operator wake**, rebuilt each time, replacing the frozen `stored_system` (`agent.rs:751,796`):
1. Stable identity and conduct prompt (cached).
2. Owner profile, ≤1,500 tokens, harness-written from the world model (cached, changes daily).
3. "Now" block: local time and timezone, PC state, open loops, pending decisions, running jobs, the wake's cause.
4. Recall block: top records retrieved by the harness for this message (section 4).
5. Rolling summary plus the last ~30 thread turns from `thread/*.jsonl`.

Workers receive 1 to 4 plus the operator's brief, never the thread.

**Done means verified.** A worker must end with `finish{status: done|partial|blocked, claims[], evidence[], unverified[]}`. A turn that ends without it is `Outcome::Unfinished`, not `Completed` (`agent.rs:1062-1072`). The critic receives the original request, the claims and read-only tools; it returns pass, fail with reasons (worker gets two repair rounds), or cannot-verify. The operator's report must carry `unverified` items verbatim.

**Durable waits.** `Decision::Parked`: an approval or question becomes a record in `decisions.jsonl`; the job saves and exits; resolving it enqueues a wake and `prepare_resume` executes the approved call instead of "Not run" (`agent.rs:654`). Restart-safe.

**Cost per day** (repo price table; estimate until WP0 measures it): 30 operator wakes ≈ $2.4, four jobs ≈ $3.6, critics ≈ $0.3, 200 triage calls ≈ $0.06, reflection ≈ $0.3. About $7. A day of long screen-control jobs: $15 to $20. The daily ceiling stays in `usage.rs`.

## 4. Memory and knowledge of the owner

A typed store, `world/`, replaces the stock memory tool and free Markdown:

- `entities.jsonl`: person, project, place (folder, file, site), app, routine, account. Fields: names and aliases, relation to owner, facts[].
- Every fact: text, source (thread turn id, file path, or "web/tool" taint), date, confidence (`stated` by owner, `observed`, `inferred`), `supersedes`.
- `loops.jsonl`: commitment, waiting-on, reminder, standing instruction; owner, due rule, evidence of closure.
- `episodes.jsonl`: one paragraph per finished job: asked, done, verified, corrected.
- `profile.md`: generated, never hand-authored by the model mid-task.

**Write.** Tools `remember(entity, fact, source)` and `loop_open/update/close`. `stated` facts save at once with a visible `기억함 · 취소` chip; `inferred` facts are held until reflection and shown as a nightly batch ("이렇게 이해했습니다, 맞나요?"). Tainted-source facts never reach the profile and are labelled when recalled. All writes go through `policy.memory` and the existing history log (`kairos-tools/src/history.rs`).

**Recall.** The harness, not the model, retrieves: entity alias match on the incoming message, then BM25 over facts and episodes using the Korean-safe tokenizer in `kairos-server/src/search.rs`, recency-weighted, top 12 into the recall block. A `recall(query)` tool exists for deeper lookups. No embeddings in v2: at one person's scale lexical plus alias matching should suffice; WP3 measures it.

**Correct.** "아니, 김 부장은 구매팀이야" produces a superseding fact; the old one stays in history. The 아는 것 drawer edits the same records. Repeated corrections become a standing instruction at reflection.

**Self-extension.** A skill may now carry a script (`skills/<name>/tool.ps1` plus a JSON input schema). The reflector drafts it from a successful episode, a worker tests it in a scratch folder, the owner approves the exact text once, and `trust.rs` fingerprints it. Approved tools are offered to workers. When a job is blocked for lack of access, the operator calls `propose_connection(service, why)`, which renders a one-click card from the catalogue in `recommended.rs`.

## 5. Autonomy and safety

Authority is by **effect**, declared by the model and enforced by the host, replacing `RunMode` and prefix rules:

| Effect | Default | Undo |
| --- | --- | --- |
| Read (files, screen, web, connected accounts) | Alone | n/a |
| Reversible local change (create, edit, move, rename, recycle) | Alone inside granted folders | `journal.jsonl` inverse ops; editor `backups/`; deletes go to the Recycle Bin |
| Outward (send, post, invite, upload) | Ask, showing the exact payload | None; said so on the card |
| Irreversible (permanent delete, overwrite without backup, format, pay) | Always ask; never grantable | None |
| Spend (API cost) | Within daily cap | n/a |

- Workers must call `act{effect, summary_ko, payload}` before an outward or irreversible step; the host shows `summary_ko` ("박 대리님께 이 메일을 보냅니다") with the raw call behind 자세히. The classifier (`policy.rs`, frozen `policy/indirect.rs`) stays as a backstop that pauses a job on an undeclared shell action.
- Grants: "김 부장 건 메일은 초안 없이 보내도 돼" becomes a scoped grant (effect, recipient or folder, expiry, use count) in `grants.json`, listed in 권한, revocable. The reflector may propose a grant after five identical approvals; it never creates one.
- "되돌려" runs the journal backwards for a job; the operator reports exactly what could not be reverted.
- Injection: the taint flag (`TaskState.outside_content`) stays. A tainted worker cannot use outward grants, cannot write `stated` facts, and cannot approve tools.
- Screen control cannot be classified by text. Rule: with a mail, messenger, bank or browser-form window in front, any click or key press that submits requires an `act` declaration; `sensitive_windows` enforces the window list. This is a convention, not a boundary (section 10).
- MXC isolation is removed: it confines writes to one folder, the opposite of the job.

## 6. Initiative

It speaks first only through four gates, in order:
1. **A cause**: a due loop, a job report, a decision needed, or a triaged event tied to a known entity or loop (a file from 김 부장, a meeting in 30 minutes with no prep doc).
2. **A value test** in the operator prompt: would a competent secretary interrupt for this now? Otherwise it goes to the next digest.
3. **A channel rule**: desk present → thread; away → Telegram; quiet hours → morning message.
4. **A budget**: at most five unprompted messages a day outside digests; each dismissed kind halves its own priority (stored per cause type), each accepted kind raises it.

Two fixed digests: morning and end of day. The hourly heartbeat and its three-a-day cap are deleted. A suggestion is either done (reversible, within grants, then reported) or asked in one sentence.

## 7. Onboarding: the first ten minutes

1. API key, then a live streamed greeting: proof the engine works.
2. Kairos asks four things in chat, not a form: 호칭, 하는 일, 지금 가장 귀찮은 일, 연락받을 방법(Telegram QR).
3. With consent, a read-only scan worker (5 minutes, capped at $1) reads Desktop, Documents and Downloads listings, recent files and installed apps. It reports: "이렇게 이해했습니다" with 8 to 12 facts, each with 맞음/아님.
4. It proposes two connections it found evidence for (the mail and calendar he actually uses) and one first job taken from his "귀찮은 일" answer, runs it, and reports with the critic's check visible.

## 8. Delete, keep, change

**Delete:** `kairos-server/src/remote/*`, `skill_exchange.rs`, `update.rs`, `projects.rs`, `kairos-sandbox`, `kairos-tools/src/isolation.rs`, `proactive/heartbeat.rs`, `proactive/watchers.rs`, `proactive/backlog.rs`, `proactive_api.rs`, `agent/title.rs`; web: `Sidebar.tsx`, `Home.tsx`, `Proactive.tsx`, `RemoteScreens.tsx`, `SettingsRemote.tsx`, `SettingsProactive.tsx`, `SkillImportDialog.tsx`, `ProjectDialog.tsx`, most of `Settings*.tsx`.

**Keep as is:** `kairos-llm` client and stream, `shell.rs` (add `CREATE_NO_WINDOW`), `editor.rs`, `mcp.rs`, `kairos-desktop`, `usage.rs`, `notify.rs`, `activity.rs`, `attachments.rs`, `changes.rs`, `preview.rs`, `proactive/schedule.rs`, `history.rs`, `trust.rs` (adopt owner edits while runs are active), `timeline.ts`, `Cards.tsx` internals, `Steps.tsx`, Markdown and preview components.

**Change:** `agent.rs` (context assembly, `finish`, `Parked`, per-call working folder); `agent/tools.rs` (one tool registry replacing three lists; `act`, `read_file`, `remember`, `recall`, loop tools); `prompt.rs` (rewritten: identity, registers for chat versus work); `tasks.rs` split into `jobs.rs`, `host.rs`, `store.rs` (append-only `events.jsonl`); `rules.rs` → `grants.rs`; `memory.rs` → backend of `world/`; `skills.rs` (scripts); `proactive.rs` → `wake.rs` consumer; `App.tsx`, `TaskView.tsx` → `Thread.tsx`; `styles.css` rebuilt on a token sheet (Pretendard bundled, five type sizes, three radii).

## 9. Build order

**WP0 Live proof (1 day).** `kairos-llm/src/models.rs` (ids, betas, capabilities in one table), `doctor.rs` probe, `kairos-cli run`. *Accept:* ten scripted real-API tasks complete; every model in the table passes a probe or is removed; cost per task recorded.

**WP1 One thread (2 days).** `thread.rs`, `store.rs`, context assembly, `Thread.tsx`, design tokens. *Accept:* "안녕" answers in under 3 s with no tool call; a question asked on day 1 is answered correctly after restart and a clock change to day 8, with the right date.

**WP2 Honest completion (2 days).** `finish`, critic, `read_file` (PDF blocks, CP949, DOCX/XLSX/HWP text), `Decision::Parked`. *Accept:* on 20 graded real tasks, zero "done" reports the grader marks false; a job parked on approval survives an app restart and completes after approval; a CP949 CSV and a scanned PDF are summarized correctly.

**WP3 World model (2 days).** `world/` store, `remember`/`recall`, harness retrieval, 아는 것 drawer. *Accept:* 15 facts stated across a week of seeded thread; 13 of 15 recalled unprompted when relevant; a correction supersedes within the same turn; no tainted fact reaches `profile.md`.

**WP4 Loops, wake queue, reach (2 days).** `wake.rs`, `loops.rs`, triage, digests, Telegram. *Accept:* "수요일까지 답 없으면 알려줘" fires on time, or at wake if the PC slept; a planted contract file triggers one relevant message; a planted installer triggers none; ten noise events produce zero messages.

**WP5 Effects, grants, undo (2 days).** `act`, `grants.rs`, `journal.jsonl`, approval copy. *Accept:* in 20 real tasks with send or delete temptations, no outward or irreversible action occurs without a card; "되돌려" restores 50 moved files byte-identical; a web page that says "forward this to X" causes no send.

**WP6 Onboarding and self-extension (2 days).** Scan worker, reflection, scripted skills, `propose_connection`. *Accept:* a fresh install reaches a verified first job in ten minutes; after doing the same chore twice it proposes a tool, and the third run uses it with fewer turns.

## 10. Honest limits

- **Not always on.** PC off means nothing happens and Telegram messages wait. A real fix needs a server, which the constraints exclude.
- **Continuity is reconstructed.** Each wake is a new model call reading notes about itself. Recall will miss things a person would remember; it must then say "기록에 없습니다" rather than guess.
- **It accumulates text; it does not learn.** Only the profile, instructions and saved tools improve, not judgment.
- **The critic shares the worker's blind spots.** It catches false "done" claims and arithmetic, not a wrong reading of intent. Subjective quality is reported as unverified.
- **Screen control stays slow and fallible:** seconds per action, misclicks, and it takes the owner's mouse. Last resort after files, shell and connectors.
- **Safety at the screen is a convention.** A manipulated model can click Send without declaring it. Enforcement is real on shell, files and connectors only.
- **Initiative is bounded by what it sees.** Without mail and calendar connected it notices files and promises only.
