# Roast: will the model actually behave well?

The main request shape matches the current API. The failures are in what the model is told, what it is given, and how its output is judged. Paths are under `crates/`; bare names are in `kairos-core/src/`.

## The three most damaging

**1. "Completed" means "the model stopped talking".** `agent.rs:1062-1072`: every stop reason other than tool_use, max_tokens, pause_turn and refusal ends as `Outcome::Completed`. That covers a turn that ends with a list of remaining work, a question asked in plain text, and `model_context_window_exceeded`. The server then sends a "finished" notification. Nothing checks the claim; the prompt's verification is one clause (`prompt.rs:58`). Current models do end long jobs early (documented in the API migration guide). That is product-level deception. Fix: a required `finish` tool (done / partial / blocked, evidence, what was verified); a turn that ends without it shows "needs you", not "완료".

**2. Every task starts blind, with a stale clock.** `prompt.rs:49-55` gives OS, shell, folder and date. No owner name or form of address, no time or timezone, no Desktop/Downloads paths, no installed apps. The date is frozen in the stored system prompt and reused on every follow-up (`agent.rs:751,796`): a conversation continued next week reads last week's date, while `schedule_create` needs absolute local times (`agent/tools.rs:472`). Memory is never injected (`prompt.rs:96-103`). The API's memory tool adds its own protocol ("ALWAYS VIEW YOUR MEMORY DIRECTORY BEFORE DOING ANYTHING ELSE ... record status / progress"), so "안녕" costs tool round trips at fixed effort High (`config.rs:331`) before the first word, task scratch lands in `/memories`, and after any web, MCP or screen read each such write raises an approval card (`agent/tools.rs:1364`). No onboarding exists. Fix: a harness-built "owner, PC, now" block appended each run; a curated profile in context; own `remember`/`recall` tools instead of the stock memory tool.

**3. It cannot read the owner's documents.** The editor rejects binary and non-UTF-8 files (`kairos-tools/src/editor.rs:330-335`); CP949 CSVs and UTF-16 text are normal on a Korean PC. An attached PDF arrives as a path labelled "other" (`kairos-server/src/attachments.rs:395-409`); no `document` block is ever sent, though the API reads PDFs natively. Nothing reads DOCX, XLSX or HWP. "Summarize this contract" depends on the model installing a parser on a PC that may lack Python. Fix: one `read_file` tool returning text, images and PDF blocks, with encoding detection and Office/HWP extraction.

## Next, by impact

4. **Unattended work hangs.** `WebHost::ask` awaits a oneshot with no timeout (`kairos-server/src/tasks.rs:861`), so the "user is not available" branch (`agent/tools.rs:1160`) never fires. Approvals block the same way, and self-started runs are told approvals "will wait" (`prompt.rs:154`). Each wait over five minutes rewrites the whole cached prefix at write price.
5. **The model is told not to police itself; the system polices only shell text.** `prompt.rs:63` and the `ask_user` description (`agent/tools.rs:268-270`: never ask permission, "the system asks") rely on a regex classifier (`policy.rs`). Screen clicks and `Auto` MCP servers bypass it; the only brake is one line in `# Screen` (`prompt.rs:120`). Prediction: it sends through the screen or a connector without asking. Fix: the model declares outward or irreversible intent through a structured tool that the host enforces.
6. **One register: ticket closer.** "You receive tasks as text" (`prompt.rs:49`), `# Reporting` (`:133-135`), a checklist for three or more steps (`:61`). Small talk comes back as a completion report.
7. **Initiative is a starved small model.** The heartbeat sees titles and 120-character outcomes and is told "most of the time the right answer is nothing" (`proactive/heartbeat.rs:341-353`). Expect restated stuck tasks. Self-started work runs on a brief Haiku wrote from those titles.
8. **The learning loop is a wish.** "After a task that took real effort, save a skill" (`prompt.rs:185`) must happen before the final message, and no harness step triggers it. Expect an empty skills folder. Fix: a harness-run reflection after each episode, shown to the owner.
9. **Sandbox against the job.** With isolation available, anything outside `Documents/Kairos` needs `outside_sandbox`, which no rule may cover (`agent/tools.rs:975-992`): one approval per command.
10. **Helpers** default to the main model and effort (`config.rs:62-63`) and get a base prompt that tells them to call `update_plan`, `ask_user` and `notify` before the preamble forbids them (`agent.rs:903`, `agent/delegate.rs:308`).

## Probably fails against the real API

- **Small-model calls return empty.** `agent/title.rs:12` (max_tokens 64) and `proactive/heartbeat.rs:21` (900) call `claude-haiku-5-5`, where thinking is on by default and counts toward max_tokens; neither sets effort. Whenever it thinks past the cap: `max_tokens` before any text, so no title and heartbeat "unreadable" (`kairos-server/src/proactive.rs:750`).
- **The model list offers models the builder breaks.** `kairos-llm/src/pricing.rs:27-42` lists Haiku 4.5 and the 4.6 models; `agent.rs:1134,1146` always sends adaptive thinking and effort: 400 on Haiku 4.5, and `xhigh` 400s on 4.6.
- **Screen tasks shed reasoning and cache.** Image trimming edits history about every ten screenshots (`agent/images.rs:17`), and every resumed conversation runs with `drop_block` (`agent.rs:861`). The 60-turn and $5 caps (`config.rs:334,390`) end real GUI jobs midway.
- **Console windows.** PowerShell is spawned without `CREATE_NO_WINDOW` (`kairos-tools/src/shell.rs:94-112`; WSL has it at `:137`) from a windows-subsystem app (`kairos-app/src/main.rs:11`). A console flashes per command and can take focus during screen control.
- **Unobserved wire shapes.** `kairos-llm/src/stream.rs:141` guesses three key names for the compaction delta.

## What the mock hides

The tests script the model's choices: whether it plans, saves a skill, or asks instead of guessing has never been observed. Run twenty real tasks against the live API and grade: finished as claimed, approvals asked, minutes, cost.
