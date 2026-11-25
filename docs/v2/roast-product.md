# Roast: is this an employee?

**Verdict.** No. Kairos is a job-ticket console for a contractor with amnesia. Each request is a ticket with a folder, a spend cap and a terminal status. Nothing exists between tickets, so there is nobody to talk to.

## The three most damaging findings

**1. There is no "him". Every request hires a stranger.**
- `docs/PLAN.md` §4.3 fixes it: "업무 1건마다 독립 세션(대화 기록·작업 디렉터리·예산)". The UI obeys: `Sidebar.tsx` is "새 대화" plus a date-grouped ticket list, and each scheduled run opens another conversation titled `<name> · 11/24 09:00` (README "예약").
- `prompt.rs:49` opens "You receive tasks as text". It carries no owner name, role, people, projects or open work. Memory is one optional line ("Check it for notes", `prompt.rs:98`) pointing at a free-form `preferences.md`.
- The schedule dialog tells the owner to write the prompt "그때 처음 읽어도 이해되도록" (`Proactive.tsx:737`). The boss writes briefing notes for his secretary's amnesia. A human assistant carries yesterday into today; here the only thread between jobs is the owner's memory.

**2. It never comes to him, and it cannot hold a commitment.**
- Initiative is an hourly small-model call told "Be conservative. Most of the time the right answer is nothing" (`heartbeat.rs:344`). It sees titles, one-line outcomes and 1,200 characters of preferences (`heartbeat.rs:196-310`), never mail, calendar, file contents or the memory directory. Cap: 3 items a day (`config.rs:122`).
- Its output is a row in an admin list where "제안은 내가 누르기 전에는 아무것도 시작하지 않습니다" (`Proactive.tsx:156`). Pressing 시작 opens yet another ticket (`kairos-server/src/proactive.rs:904`).
- Answering its question only stores the text and marks the item done (`backlog.rs:348`, `proactive_api.rs:470`). Nothing reacts until a later tick: he answers his secretary and she stares at him for an hour.
- "Remind me Friday" or "chase this until they reply" has no home. There is no commitment record, and `schedule_create` needs approval every time and cannot be remembered (README "안전").
- It reaches him only by Windows toast, clickable only while on screen (README "알림"). Phone access needs the same LAN and is off by default, autostart is off by default, and nothing runs while the app is closed. The extra contact channels promised in `PLAN.md` §8 were never built.

**3. He supervises a machine instead of delegating to a person.**
- Before the first word, `Home.tsx` shows the model ID and "업무당 최대 $5.00" (`describeTools`), a folder chip, a "모든 명령 확인" toggle and an options menu. No greeting, no "while you were away", three hard-coded chores (`Home.tsx:28`).
- Approvals are raw PowerShell in a `<pre>` with reason chips and four buttons (`Cards.tsx:52-104`). A secretary says "I'm deleting these 14 old installers, okay?"; this asks him to audit a command line.
- The header reads "12회 · $0.42" (`TaskView.tsx:351`). Work ends with "최대 반복 횟수(60회)에 도달해 멈췄습니다" (`tasks.rs:2358`), "예산 초과" or "끊김", then an "이어서 진행" button. The closing line offers "기록 경로 복사" (`Cards.tsx:265`). Employees do not report turn counts or stop mid-job at a counter.

## Further failures, in order

4. **Vague requests get a guess or a form.** The prompt forbids clarifying unless blocked (`prompt.rs:64`), and `ask_user` is one free-text box with 건너뛰기 (`Cards.tsx:193`). While it waits, the run is frozen on an in-process oneshot, and a restart turns it into "끊김" (`tasks.rs` `WebHost`). There is no "I'll do the rest while you decide".
5. **Reports follow a template.** "report briefly: what you did, where the results are" (`prompt.rs:135`) yields the same status memo for a one-line question and a two-hour job. There is no end-of-day summary and no "three things need you", except a briefing he must opt into, delivered as one more conversation (`Proactive.tsx:43-57`).
6. **Trust never grows.** Rules are command prefixes like `git push` (README "항상 허용 규칙"). Self-started work loses saved rules, the screen and helpers, with $1 and 2 runs a day (README "점검"). After a year it has the standing of day one.
7. **Learning is invisible.** Memory and skills surface only as editors inside Settings. Chat never says "I remembered you prefer X". `Settings.tsx:31-42` has twelve sections to configure someone he has not yet spoken to.
8. **A secretary with nothing to be secretary of.** Mail and calendar depend on MCP connectors he must wire himself; real logins were "해 보지 않음" (`STEP2.md` P7). Every example in the product is a file chore.

## Where the plan caused this

- **Wrong benchmark.** `PLAN.md` §5.1 defines STEP 2 as "Claude Desktop 대비 부족분 전체". Copying a chat client yields a chat client. Of its nine bundles, one (2-6) is about initiative and none is about continuity or follow-through.
- **The owner's own task model.** §4.3 specified a state machine per job. That one sentence produced findings 1, 2 and 4.
- **A success bar an alarm clock clears.** §7: "하루 동안 스스로 할 일을 1건 이상 찾아 제안하거나 질문". The heartbeat was built to hit exactly that. The §7 example jobs are file chores, and two became the Home suggestions.
- **Control outranked usefulness.** Principle 3 grew into 1,425 lines of regex (`policy/indirect.rs`) under a header that says "None of this is a security boundary" (`policy.rs:11`), plus tamper cards and rule editors, before the product had done one real job.
- **The owner was designed out.** `STEP2.md` §2 is titled "사용자 확인 없이 검증하는 방법", and real-API checks are "선택". Thirteen packages were marked 완료 on one date, 2026-11-24, most with "확인 전" caveats. Breadth shipped (voice, phone pairing, installer, skill exchange) instead of one job finished for him. Status is not even tracked: `README.md:8` says M3, `PLAN.md:200` says M4, `STEP2.md` says everything.
