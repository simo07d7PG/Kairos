# Roast: architecture and dead weight

**Verdict.** Kairos is a competent job runner with a chat skin: 83.6k lines, one durable noun (`task`), and a fortified perimeter (phone TLS, skill zips, update manifests, an MXC lab) around a core that has never made a real API call. No rewrite is needed. It needs one noun above the task, durable approvals, and about 15k lines removed.

## The three most damaging findings

**1. The task is the only durable noun; everything the owner asked for is a flag on it.**
- `agent::Task{prompt, workdir, id}` (`agent.rs:442`), `Transcript{task, workdir, system}` (`agent.rs:509`), `TaskSummary` with mandatory `prompt/workdir/status/turns/cost_usd` (`tasks.rs:405`), a ten-value `Status` with seven endings (`tasks.rs:69`). `push()` discards events once a task has ended (`tasks.rs:584`).
- Every initiative path ends in `self.start(NewTask{..})` (`kairos-server/src/proactive.rs:315, 402, 877, 910`). The workarounds show: `quiet`, `prune_quiet_runs`, `TaskOrigin` mapped to `RunMode` (`tasks.rs:394`).
- A follow-up message is "resume a finished transcript" (`tasks.rs:1727`). Nothing on disk says who the owner is, what is open, or what was promised.

**2. Authority is an in-RAM oneshot plus a spawner flag, so unattended work cannot exist.**
- `WebHost::decide_as` parks a `oneshot` and awaits it (`tasks.rs:721-733`). A restart makes the task `Interrupted` (`tasks.rs:2419`) and `prepare_resume` tells the model "Not run" (`agent.rs:654`). The question and the work are both lost.
- Trust follows who started the run, not what was granted: `SelfStarted` skips saved rules (`agent/tools.rs:855`) and screen control (`tools.rs:166`). The run that acts first is always the least trusted.
- Duplicates: two rule memories (`session_rules`, `tasks.rs:508`; `RuleStore`) and two approval paths (`Host::approve`, still called at `tools.rs:1536, 1577`; `decide`).

**3. Persistence and context replay everything; a permanent thread dies of its own weight.**
- `TaskEntry::save` clones and rewrites the whole event log on every milestone (`tasks.rs:562, 703`). `agent::run` reserializes every message each turn (`agent.rs:864-887`), base64 screenshots included (`tools.rs:1667`). `load_saved` parses every `task.json` before keeping 200 (`tasks.rs:2396-2411`).
- The system prompt is frozen at the first run, date included (`agent.rs:751, 796`). The only context control is a server beta behind a hand-typed model list (`agent.rs:60-72`).

## Fragile

- **Unproven contract.** `API_VERSION` (`kairos-llm/src/client.rs:16`), three beta strings and three model lists (`agent.rs:50-84`). One wrong value is a 400 on the first request. 16,872 test lines (27% of the Rust) assert against `MockReply::Stream(String)`: Kairos agreeing with its own guess. `tests/conversation.rs`, `control.rs` and `proactive.rs` (3,625 lines) pin the task lifecycle and will fight the restructure.
- `trust.rs:140` adopts the owner's own edits only when no run is active. A persistent assistant never reaches zero, so each Notepad edit becomes a tamper alert.
- Isolation `Auto` confines writes to the working folder (`tools.rs:205, 901`): the opposite of "work on my PC".
- `tasks.rs` is a 2,490-line god object: lifecycle, host, persistence, search, projects, config reload. Tools are three hand-kept lists (`Offered`, `closed_to_helpers`, `builtin_tool_names`).
- Two polling loops over four stores (`proactive.rs:994`); the UI polls at 3, 4 and 5 s (`App.tsx:89`, `Proactive.tsx`).

## Delete outright (lines include tests and UI)

| What | Files | Lines |
| --- | --- | --- |
| Phone LAN server | `server/remote/*`, `tests/remote.rs`, `SettingsRemote.tsx`, `RemoteScreens.tsx` | 4,862 |
| Skill zip exchange | `skill_exchange.rs`, its test, `SkillImportDialog.tsx` | 1,729 |
| MXC lab | `kairos-sandbox`, `kairos-tools/isolation.rs`, `isolation_live.rs`, `cli/lab.rs` | 1,192 |
| Update notice | `update.rs` | 706 |
| Projects | `projects.rs`, `ProjectDialog.tsx` | 344 |
| Misc | `recommended.rs`, `cli/delete.rs`, `cli/history.rs` | 539 |

Total 9,372. The phone layer cannot push and needs his LAN; an outbound messenger bot (about 300 lines) reaches him anywhere and carries approvals.

**Collapse.** Heartbeat, watchers, backlog and schedules with their API, UI and tests are 8,003 lines. One open-loop store and one wake queue replace them in about 1,800. Keep `schedule.rs`. Net removal: about 15.5k of 83.6k (19%).

## State model

- **Thread** (one): append-only `thread/*.jsonl`, a rolling summary, and context assembled per wake: stable identity prompt, a briefing block (date, open loops, recalled memory, job reports), the last K turns.
- **Jobs** (many): today's `workspaces/<id>`, `TaskEntry` and `agent::run`, unchanged. A job reports into the thread instead of becoming a sidebar row.
- **Open loops:** commitment, waiting-on, reminder, standing instruction; each may carry a `schedule.rs` rule.
- **Decisions:** durable approval records. A job parks; the decision resumes it.
- **Grants:** standing authority by effect (reversible, outward, spend), replacing `RunMode`.
- **Wake queue:** user message, job report, loop due, decision, external event; one consumer.

## Cheapest path

1. **Day 1.** Real-API smoke through `kairos-cli run`. Move version, betas and model capabilities into one `models.rs`, probed by `doctor.rs`.
2. **Day 1-2.** Delete the table above.
3. **Day 2-3.** Split `tasks.rs` into `jobs.rs`, `host.rs` and `store.rs` (append-only `events.jsonl` plus a small summary; old `task.json` still loads).
4. **Day 3-5.** `thread.rs`: a pinned entry reusing `send_message`; a briefing rebuilt per run instead of `stored_system`; Kairos-side windowing; working folder per tool call, not per `Task` (`agent.rs:830`).
5. **Day 5-6.** `Decision::Parked` and `Outcome::Parked`; `prepare_resume` executes approved calls.
6. **Day 6-8.** `loops.rs` and the wake queue replace the proactive stack. The heartbeat becomes a wake of the main model under grants.

**Keep untouched:** `kairos-llm`, `shell.rs`, `editor.rs`, `memory.rs`, `skills.rs`, `mcp.rs`, `kairos-desktop`, `usage.rs`, `notify.rs`, `Activity`, `attachments.rs`, `changes.rs`, `timeline.ts`, `Cards.tsx`. **Freeze:** `policy/indirect.rs` (1,425 lines, self-described as "not a security boundary").
