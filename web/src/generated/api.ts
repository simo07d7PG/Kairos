// Generated from the Rust API types in crates/kairos-server. Do not edit.
// Regenerate: KAIROS_UPDATE_TYPES=1 cargo test -p kairos-server typegen

export type Kind = "image" | "text" | "other";

export type AttachmentInfo = { name: string, size: number, kind: Kind, };

export type Upload = { id: string, name: string, size: number, kind: Kind, };

export type ChangedFile = { 
/**
 * Absolute path.
 */
path: string, 
/**
 * Path inside the working folder, with `/` separators.
 */
relative: string, size: number, };

export type Status = "running" | "waiting_approval" | "waiting_answer" | "completed" | "partial" | "blocked" | "needs_confirmation" | "refused" | "budget_exceeded" | "turn_limit" | "failed" | "stopped" | "interrupted";

export type TaskSummary = { id: string, 
/**
 * What the user wrote first.
 */
prompt: string, 
/**
 * Shown in lists and the header: the first line of the prompt until a
 * better one is generated or the user renames the conversation.
 */
title: string, 
/**
 * The user chose the title, so it is never replaced automatically.
 */
title_manual: boolean, starred: boolean, project_id: string | null, workdir: string, status: Status, created_at: string, turns: number, cost_usd: number, ask_every_command: boolean, 
/**
 * Files attached to the first prompt.
 */
attachments: Array<AttachmentInfo>, 
/**
 * Choices made for this conversation only.
 */
options: TaskOptions, origin: TaskOrigin, 
/**
 * The schedule or watcher that started it.
 */
origin_ref?: string | null, 
/**
 * A watcher's check that found nothing: kept out of the conversation list.
 */
quiet: boolean, };

export type PlanStatus = "pending" | "in_progress" | "done" | "skipped";

export type PlanStep = { text: string, status: PlanStatus, };

export type QueuedMessage = { id: number, text: string, attachments: Array<AttachmentInfo>, };

export type ReportState = "done" | "partial" | "blocked";

export type MismatchView = { 
/**
 * `missing_file`, `untouched_file`, `unlisted_change`, `pending_with_done`,
 * `unverified_with_done` or `no_evidence`.
 */
kind: string, detail: string, };

export type ReportView = { status: ReportState, did: string, evidence: Array<string>, not_verified: Array<string>, pending: Array<string>, files: Array<string>, mismatches: Array<MismatchView>, };

export type HelperLabel = { id: number, title: string, };

export type HelperEnd = "completed" | "failed" | "stopped" | "budget_exceeded" | "turn_limit" | "refused";

export type TaskEvent = { "type": "turn_started", turn: number, } | { "type": "block_started", kind: string, } | { "type": "text", text: string, } | { "type": "thinking", text: string, } | { "type": "retrying", attempt: number, } | { "type": "tool_started", name: string, summary: string, } | { "type": "tool_finished", ok: boolean, output: string, } | { "type": "turn_finished", cost_usd: number, } | { "type": "server_tool", name: string, } | { "type": "waiting", reason: string, } | { "type": "approval_requested", id: number, action: string, reasons: Array<string>, 
/**
 * What the user may remember with the answer, if anything.
 */
offer: RuleOffer | null, 
/**
 * The helper that asks, when it is not the conversation's own run.
 */
helper?: HelperLabel | null, } | { "type": "approval_resolved", id: number, approved: boolean, 
/**
 * What the user chose to remember with an approval.
 */
remember: Remember | null, 
/**
 * The paired device that decided, when it was not the PC.
 */
via?: string | null, } | { "type": "auto_approved", action: string, rule: RuleSpec, scope: RuleScopeView, } | { "type": "question_asked", id: number, question: string, } | { "type": "question_answered", id: number, answer: string | null, 
/**
 * The paired device that answered, when it was not the PC.
 */
via?: string | null, } | { "type": "resumed" } | { "type": "user_message", text: string, attachments: Array<AttachmentInfo>, 
/**
 * Sent while the task was running and delivered at a safe point.
 */
steered: boolean, } | { "type": "queue", messages: Array<QueuedMessage>, } | { "type": "summary", task: TaskSummary, } | { "type": "rewound", events: Array<TaskEvent>, } | { "type": "backlog_added", id: string, title: string, } | { "type": "tamper", id: number, 
/**
 * `rules`, `schedules`, `watchers`, `config`, `skills` or `memory`.
 */
kind: string, files: Array<string>, 
/**
 * The earlier copy is kept, so the change can be undone.
 */
can_restore: boolean, } | { "type": "tamper_resolved", id: number, outcome: string, } | { "type": "files_changed", files: Array<ChangedFile>, } | { "type": "screenshot", file: string, } | { "type": "screens_dropped", count: number, } | { "type": "plan", steps: Array<PlanStep>, } | { "type": "notice", title: string, body: string, } | { "type": "helper_started", helper: number, title: string, brief: string, } | { "type": "helper_running", helper: number, } | { "type": "helper_step", helper: number, name: string, summary: string, } | { "type": "helper_step_finished", helper: number, ok: boolean, output: string, } | { "type": "helper_cost", helper: number, cost_usd: number, turns: number, 
/**
 * What the whole conversation has cost, helpers included.
 */
total_usd: number, } | { "type": "helper_finished", helper: number, status: HelperEnd, report: string, cost_usd: number, turns: number, } | { "type": "finished", status: Status, message: string, answer: string | null, transcript: string | null, 
/**
 * What the run reported about its work, with what the checks found.
 */
report: ReportView | null, 
/**
 * Why the run needs confirmation (`no_report`, `mismatch`, `question`,
 * `context_window`, `early_stop`, `empty`).
 */
reason: string | null, };

export type TaskSnapshot = { task: TaskSummary, events: Array<TaskEvent>, 
/**
 * Claude's latest plan checklist for the current run; empty when it made none.
 */
plan: Array<PlanStep>, 
/**
 * Messages sent to the task that it has not taken yet.
 */
queued: Array<QueuedMessage>, };

export type McpInfo = { name: string, 
/**
 * Tools offered, when the service is connected.
 */
tools: number | null, error: string | null, 
/**
 * `connecting`, `connected`, `failed`, `needs_login`, `logging_in` or `disabled`.
 */
state: string, };

export type VarView = { name: string, 
/**
 * The value, for a plain setting.
 */
value: string | null, secret: boolean, 
/**
 * A secret has a stored value.
 */
set: boolean, };

export type ConnectionView = { name: string, 
/**
 * `config` or `windows`.
 */
source: "config" | "windows", 
/**
 * `stdio` or `http`.
 */
transport: "stdio" | "http", 
/**
 * `connecting`, `connected`, `failed`, `needs_login`, `logging_in` or `disabled`.
 */
state: string, 
/**
 * Why it failed or needs a sign-in.
 */
reason: string | null, 
/**
 * While signing in: the address to open if the browser did not.
 */
login_url: string | null, enabled: boolean, tools: number, tools_total: number, 
/**
 * `read_only`, `ask` or `auto`.
 */
approval: string, command: string, args: Array<string>, url: string | null, env: Array<VarView>, headers: Array<VarView>, oauth: boolean, signed_in: boolean | null, 
/**
 * Can be edited and removed here (servers of the config file).
 */
editable: boolean, };

export type RegistryView = { 
/**
 * This PC can have a Windows registry at all.
 */
available: boolean, enabled: boolean, approval: string, };

export type ConnectionsView = { servers: Array<ConnectionView>, registry: RegistryView, 
/**
 * Secret values can be stored on this PC (Windows Credential Manager).
 */
secrets_supported: boolean, 
/**
 * Servers can be added and changed (there is a config file to write).
 */
editable: boolean, 
/**
 * The config file the servers are written to.
 */
file: string | null, };

export type ToolView = { name: string, description: string, read_only: boolean, enabled: boolean, 
/**
 * Why the tool cannot be used, when it was refused.
 */
rejected: string | null, };

export type VarBody = { name: string, 
/**
 * The value. For a secret, empty keeps the stored value.
 */
value: string, secret: boolean, };

export type ConnectionBody = { name: string, 
/**
 * `stdio` or `http`.
 */
kind: string, command: string, args: Array<string>, url: string, env: Array<VarBody>, headers: Array<VarBody>, oauth: boolean, 
/**
 * `read_only`, `ask` or `auto`.
 */
approval: string, };

export type ConnectionPatch = { enabled?: boolean | null, approval?: string | null, 
/**
 * The tools switched off (their names on the server).
 */
disabled_tools?: Array<string> | null, };

export type RecommendedView = { id: string, title: string, description: string, 
/**
 * `stdio` or `http`.
 */
kind: string, command: string, args: Array<string>, url: string, oauth: boolean, approval: string, 
/**
 * What it needs, in words (e.g. `Node.js 20 이상`).
 */
needs: string | null, 
/**
 * The PC has what it needs.
 */
ready: boolean, 
/**
 * What is missing.
 */
problem: string | null, };

export type AppInfo = { 
/**
 * `desktop` (the app's window) or `browser` (`kairos serve`).
 */
host: string, 
/**
 * A tray icon with a menu exists.
 */
tray: boolean, 
/**
 * The app can register itself to start with the computer.
 */
autostart: boolean, 
/**
 * Registered right now (read back from the system).
 */
autostart_active: boolean, autostart_error?: string | null, 
/**
 * The app can open the quick-entry window from a global shortcut.
 */
quick_entry: boolean, 
/**
 * The shortcut is registered right now.
 */
shortcut_active: boolean, 
/**
 * Why the shortcut could not be registered (taken by another program, unsupported).
 */
shortcut_error?: string | null, 
/**
 * The app shows notifications itself (toasts).
 */
native_notifications: boolean, 
/**
 * What clicking a notification does: `conversation`, `window` or `none`.
 */
notification_click: string, 
/**
 * A banner shows while Claude controls the screen.
 */
screen_indicator: boolean, 
/**
 * The page may ask the app to quit.
 */
quit: boolean, };

export type VoiceInfo = { 
/**
 * `voice.enabled`.
 */
enabled: boolean, 
/**
 * `voice.language`: `auto`, `ko-KR` or `en-US`.
 */
language: string, 
/**
 * The app can open Windows voice typing for the page (`POST /api/app/dictation`).
 * Without it the page falls back to the browser's own speech recognition, if any.
 */
windows: boolean, };

export type UpdateOffer = { version: string, 
/**
 * Plain text; never markup.
 */
notes: string, 
/**
 * An `https://` address, opened in the system browser on request.
 */
download_url: string, };

export type UpdateStatus = { 
/**
 * `app.update_url` is set.
 */
configured: boolean, 
/**
 * `off` (no address), `unchecked`, `current`, `available` or `failed`.
 */
state: "off" | "unchecked" | "current" | "available" | "failed", 
/**
 * The running version.
 */
current: string, 
/**
 * RFC 3339, when the last check ended.
 */
checked_at?: string | null, latest?: UpdateOffer | null, error?: string | null, };

export type Notable = { task_id: string, 
/**
 * The conversation's title.
 */
title: string, 
/**
 * `approval`, `question`, `finished`, `failed`, `notice`, `proactive` or `security`.
 */
kind: string, 
/**
 * What to say; already short, plain text.
 */
text: string, 
/**
 * The settings and the user's presence say this should be announced.
 */
show: boolean, };

export type PresenceBody = { task?: string | null, focused: boolean, };

export type HoldBody = { hold: boolean, };

export type Info = { version: string, 
/**
 * Short git commit of the build (`unknown` when it was built without git).
 */
commit: string, 
/**
 * UTC build date, `YYYY-MM-DD`.
 */
build_date: string, 
/**
 * A newer version named by the update manifest, when `app.update_url` is set.
 */
update_available?: string | null, model: string, effort: string, default_workdir: string, data_dir: string, api_key: boolean, 
/**
 * `"env"` or `"store"`; the environment variable wins over the store.
 */
key_source: "env" | "store" | null, 
/**
 * Whether this PC can save a key from the UI.
 */
can_save_key: boolean, 
/**
 * Whether the server can open the native folder dialog.
 */
folder_dialog: boolean, per_task_usd: number, daily_usd: number, max_running_tasks: number, 
/**
 * Screen control is on and available.
 */
desktop: boolean, web: boolean, memory: boolean, skills: boolean, 
/**
 * This PC can control the screen at all (the setting may be off).
 */
desktop_supported: boolean, 
/**
 * Models to offer, newest first.
 */
models: Array<string>, 
/**
 * Largest memory file, in bytes.
 */
memory_max_bytes: number, skill_max_bytes: number, skill_max_description: number, mcp: Array<McpInfo>, 
/**
 * What the desktop app around the server can do (all off in a browser).
 */
app: AppInfo, 
/**
 * Voice input: the settings and which route this server offers.
 */
voice: VoiceInfo, 
/**
 * Suggestions, questions and notes waiting for the user (the 할 일 badge).
 */
backlog_suggested: number, 
/**
 * `off`, `suggest` or `act`.
 */
proactive_mode: "off" | "suggest" | "act", 
/**
 * What protects Kairos itself: isolation, token handling, command review, tamper checks.
 */
security: SecurityInfo, };

export type Skill = { name: string, description: string, 
/**
 * RFC 3339.
 */
updated: string, };

export type SaveKeyBody = { key: string, };

export type CreateTaskBody = { prompt: string, workdir?: string | null, ask_every_command: boolean, 
/**
 * Ids returned by `POST /api/uploads`.
 */
uploads: Array<string>, 
/**
 * The project the conversation belongs to; its folder is used when `workdir` is empty.
 */
project_id?: string | null, 
/**
 * Model, effort and tools for this conversation only.
 */
options?: TaskOptions | null, };

export type MessageBody = { text: string, 
/**
 * Ids returned by `POST /api/uploads`.
 */
uploads: Array<string>, };

export type ApprovalBody = { approved: boolean, 
/**
 * With an approval: remember it for this conversation or as a rule.
 */
remember?: Remember | null, };

export type AnswerBody = { answer: string, };

export type OpenBody = { 
/**
 * Absolute, or relative to the working folder. The working folder itself when omitted.
 */
path?: string | null, 
/**
 * Show the file in the file manager instead of opening it.
 */
reveal: boolean, };

export type FolderDialogBody = { 
/**
 * Folder the dialog starts in.
 */
start?: string | null, };

export type FolderDialogResult = { 
/**
 * The chosen folder, or null when the dialog was cancelled.
 */
path: string | null, };

export type TaskPatch = { 
/**
 * An empty title goes back to the default.
 */
title?: string | null, starred?: boolean | null, 
/**
 * A project id; an empty string removes the task from its project.
 */
project_id?: string | null, 
/**
 * Replaces the conversation's options (used from its next run on).
 */
options?: TaskOptions | null, };

export type EditBody = { 
/**
 * The new text of the user's last message.
 */
text: string, };

export type Field = "title" | "prompt" | "user" | "assistant";

export type Hit = { task_id: string, title: string, field: Field, 
/**
 * A short stretch of text around the first match, on one line.
 */
snippet: string, };

export type TaskOrigin = "user" | "scheduled" | "self_started" | "watcher";

export type LastTask = { id: string, title: string, status: Status, };

export type RuleBody = { "kind": "once", at: string, } | { "kind": "daily", time: string, } | { "kind": "weekly", days: Array<number>, time: string, } | { "kind": "interval", minutes: number, };

export type ScheduleView = { id: string, name: string, prompt: string, project_id: string | null, workdir: string | null, options: TaskOptions, rule: RuleBody, enabled: boolean, catch_up: boolean, briefing: boolean, created_at: string, 
/**
 * When it fires next (RFC 3339), if it is on and has a next time.
 */
next_run: string | null, last_fired_at: string | null, 
/**
 * The conversation of the last run, if it still exists.
 */
last_task: LastTask | null, 
/**
 * A short description of the last result.
 */
last_result: string, last_error: string | null, 
/**
 * A missed firing was skipped (catch-up is off).
 */
last_skipped_at: string | null, 
/**
 * A firing waits for a free place among the running tasks.
 */
pending: boolean, };

export type ScheduleBody = { name?: string | null, prompt?: string | null, project_id?: string | null, workdir?: string | null, options?: TaskOptions | null, rule?: RuleBody | null, enabled?: boolean | null, catch_up?: boolean | null, };

export type BacklogItem = { id: string, title: string, detail: string, source: "user" | "claude" | "heartbeat" | "watcher", kind: "task" | "question" | "note", status: "suggested" | "todo" | "in_progress" | "done" | "dismissed", task_id: string | null, answer: string | null, created_at: string, updated_at: string, };

export type BacklogBody = { title?: string | null, detail?: string | null, status?: string | null, };

export type MoveBody = { 
/**
 * Put the item just before this one; null puts it last.
 */
before?: string | null, };

export type AnswerItemBody = { answer: string, };

export type WatcherView = { id: string, name: string, enabled: boolean, kind: "folder" | "check", path: string | null, glob: string | null, prompt: string | null, every_minutes: number | null, keep_runs: number, next_run: string | null, last_run_at: string | null, last_scan_at: string | null, last_error: string | null, 
/**
 * The last folder scan saw only part of the folder.
 */
partial: boolean, last_task: LastTask | null, 
/**
 * Quiet runs kept in the watcher's history.
 */
quiet_runs: number, 
/**
 * Runs that said something and so appear in the conversation list.
 */
loud_runs: number, };

export type WatcherBody = { name?: string | null, enabled?: boolean | null, 
/**
 * `folder` or `check` (required to create).
 */
kind?: string | null, path?: string | null, glob?: string | null, prompt?: string | null, every_minutes?: number | null, keep_runs?: number | null, };

export type TickView = { at: string, outcome: "nothing" | "suggested" | "asked" | "started" | "skipped" | "failed", reason: string | null, suggestions: number, message: string | null, started_task: string | null, cost_usd: number, model_called: boolean, manual: boolean, };

export type ProactiveStatus = { mode: "off" | "suggest" | "act", interval_minutes: number, last_tick: TickView | null, 
/**
 * When the next check is due (RFC 3339); null when it is off.
 */
next_tick_at: string | null, 
/**
 * What the heartbeat spent today, in dollars.
 */
spent_today_usd: number, daily_cap_usd: number, proposals_today: number, max_per_day: number, starts_today: number, act_max_per_day: number, suggested: number, open: number, 
/**
 * Quiet hours are on right now.
 */
quiet_now: boolean, 
/**
 * `""` not offered yet, `declined` or `accepted`.
 */
briefing_offer: string, 
/**
 * The id of the briefing schedule, if one exists.
 */
briefing_schedule: string | null, };

export type BriefingBody = { 
/**
 * Turn the morning briefing on (true) or decline the offer (false).
 */
accept: boolean, };

export type Project = { id: string, name: string, 
/**
 * Folder new conversations in this project start in.
 */
workdir: string | null, 
/**
 * Written by the user; added to the system prompt of tasks started in the project.
 */
instructions: string, created_at: string, };

export type ProjectBody = { name?: string | null, workdir?: string | null, instructions?: string | null, };

export type TaskOptions = { model?: string | null, 
/**
 * `low`, `medium`, `high`, `xhigh` or `max`.
 */
effort?: string | null, web?: boolean | null, 
/**
 * Screen control.
 */
desktop?: boolean | null, memory?: boolean | null, skills?: boolean | null, };

export type RuleSpec = { "kind": "shell", words: Array<string>, reason: string, } | { "kind": "wsl_shell", words: Array<string>, reason: string, } | { "kind": "mcp", server: string, tool: string, } | { "kind": "folder", path: string, } | { "kind": "screen" } | { "kind": "memory" };

export type RuleOffer = { rule: RuleSpec, 
/**
 * Whether it can be stored for good, not only for this conversation.
 */
always: boolean, };

export type Remember = "task" | "always";

export type RuleScopeView = "task" | "saved";

export type StoredRule = { id: string, rule: RuleSpec, 
/**
 * RFC 3339.
 */
created_at: string, last_used_at: string | null, uses: number, };

export type ConfigField = { 
/**
 * `section.name`, as in the config file.
 */
key: string, 
/**
 * `model`, `budget`, `tools`, `policy`, `security`, `advanced`, `app`, `voice`, `notifications` or `proactive`.
 */
group: string, 
/**
 * `text`, `model`, `choice`, `int`, `float`, `bool`, `multi`, `list`, `path`, `shortcut`, `hours` or `url`.
 */
kind: string, 
/**
 * The allowed values of a `choice` or `multi`.
 */
options: Array<string>, min?: number | null, max?: number | null, 
/**
 * The saved value (null: unset, the default applies).
 */
value: string | number | boolean | string[] | null, default: string | number | boolean | string[] | null, 
/**
 * A change needs a restart.
 */
restart: boolean, 
/**
 * Saved, but not in use yet.
 */
pending: boolean, };

export type ConfigView = { path: string, 
/**
 * The file exists; it is created on the first save.
 */
exists: boolean, fields: Array<ConfigField>, 
/**
 * Models the app knows, for the model picker.
 */
models: Array<string>, 
/**
 * Settings saved that wait for a restart.
 */
pending_restart: Array<string>, };

export type ConfigChanges = { 
/**
 * New values by key. `null` puts the default back.
 */
values: Record<string, string | number | boolean | string[] | null>, };

export type DeletedItem = { 
/**
 * The memory path, or the skill name.
 */
path: string, 
/**
 * When it was deleted (RFC 3339).
 */
time: string, 
/**
 * `user` or `claude`.
 */
origin: string, };

export type HistoryItem = { time: string, origin: string, task: string | null, 
/**
 * `create`, `str_replace`, `insert`, `delete`, `rename` or `save`.
 */
command: string, 
/**
 * For a rename: the other name.
 */
new_path: string | null, 
/**
 * Id of the earlier content this change replaced, to preview or restore.
 */
version: string | null, restorable: boolean, };

export type VersionText = { text: string, };

export type MemoryFile = { 
/**
 * Relative to the memory folder, with `/`.
 */
path: string, size: number, updated: string | null, };

export type MemoryList = { files: Array<MemoryFile>, deleted: Array<DeletedItem>, };

export type FileText = { path: string, text: string, };

export type SkillFile = { path: string, size: number, };

export type SkillDetail = { name: string, description: string, 
/**
 * Markdown instructions, without the header.
 */
content: string, updated: string | null, 
/**
 * Plain-text files saved next to `SKILL.md`, which Claude can read with the skill.
 */
files: Array<SkillFile>, };

export type DeletedSkills = { deleted: Array<DeletedItem>, };

export type ModelCost = { model: string, cost_usd: number, };

export type UsageDay = { 
/**
 * Local date, `YYYY-MM-DD`.
 */
date: string, cost_usd: number, 
/**
 * Per model, for the part of the day's spend that recorded one.
 */
models: Array<ModelCost>, 
/**
 * The part of `cost_usd` the heartbeat spent.
 */
heartbeat_usd: number, };

export type UsageTask = { id: string, title: string, cost_usd: number, created_at: string, turns: number, };

export type Usage = { today_usd: number, daily_limit_usd: number, per_task_usd: number, 
/**
 * The last N days, oldest first, ending today.
 */
days: Array<UsageDay>, total_usd: number, 
/**
 * The most expensive conversations that began in that period.
 */
top_tasks: Array<UsageTask>, 
/**
 * What the heartbeat spent today and in the period, and its own daily cap.
 */
heartbeat_today_usd: number, heartbeat_total_usd: number, heartbeat_daily_cap_usd: number, };

export type ImportFile = { path: string, size: number, 
/**
 * The file's text, in full.
 */
text: string, };

export type ImportSkill = { name: string, description: string, 
/**
 * The Markdown instructions, in full.
 */
content: string, files: Array<ImportFile>, 
/**
 * Things that were changed or left out of this skill (shown, not blocking).
 */
warnings: Array<string>, 
/**
 * Why this skill cannot be imported; empty when it can.
 */
error: string | null, 
/**
 * A skill of this name exists already.
 */
conflict: boolean, };

export type Skipped = { path: string, reason: string, };

export type ImportPreview = { 
/**
 * Hand this back to import.
 */
id: string, 
/**
 * The uploaded file's name.
 */
source: string, skills: Array<ImportSkill>, skipped: Array<Skipped>, };

export type ImportDecision = { 
/**
 * The skill's name as the preview showed it.
 */
name: string, 
/**
 * `import` (no conflict), `skip`, `overwrite` or `rename`.
 */
action: string, 
/**
 * The new name, for `rename`.
 */
new_name?: string | null, };

export type ImportBody = { id: string, decisions: Array<ImportDecision>, };

export type ImportOutcome = { name: string, 
/**
 * `imported`, `overwritten`, `renamed`, `skipped` or `failed`.
 */
result: string, 
/**
 * The name it was saved under, or why it failed.
 */
detail: string, };

export type ImportResult = { outcomes: Array<ImportOutcome>, };

export type IsolationInfo = { 
/**
 * `auto` or `off` (the setting).
 */
mode: "auto" | "off", 
/**
 * Commands run isolated right now.
 */
active: boolean, 
/**
 * `available`, `unavailable`, `timed_out` or `off`.
 */
status: "available" | "unavailable" | "timed_out" | "off", 
/**
 * Why, in plain Korean.
 */
detail: string, 
/**
 * `allow`, `listed` or `deny`.
 */
network: "allow" | "listed" | "deny", hosts: Array<string>, };

export type TokenInfo = { 
/**
 * `memory`: made at launch and never written down; `file`: kept in a file for the printed link.
 */
mode: "memory" | "file", 
/**
 * Approvals and other changes also need a secret that is never written to disk.
 */
guard: boolean, 
/**
 * The token came from `KAIROS_APP_TOKEN` (tests and CI).
 */
env_override: boolean, };

export type SecurityInfo = { isolation: IsolationInfo, token: TokenInfo, 
/**
 * `extended` or `basic`.
 */
classifier: "extended" | "basic", protect_state: boolean, tamper_check: boolean, 
/**
 * Changes waiting for the user's decision.
 */
open_changes: number, };

export type Location = { label: string, path: string, };

export type SecurityEvent = { 
/**
 * RFC 3339.
 */
time: string, 
/**
 * `tamper`, `kept`, `restored` or `edited`.
 */
event: string, kind: string, kind_label: string, files: Array<string>, task: string | null, id: number | null, };

export type OpenChange = { id: number, kind: string, kind_label: string, files: Array<string>, can_restore: boolean, task: string | null, };

export type SecurityView = { info: SecurityInfo, locations: Array<Location>, events: Array<SecurityEvent>, open: Array<OpenChange>, };

export type ResolveBody = { 
/**
 * `keep` or `restore`.
 */
action: string, };

export type DeviceView = { id: string, name: string, 
/**
 * RFC 3339.
 */
created: string, 
/**
 * RFC 3339.
 */
last_seen?: string | null, last_addr?: string | null, };

export type PairingView = { 
/**
 * Eight digits.
 */
code: string, expires_in_secs: number, 
/**
 * The address the QR code points at.
 */
url: string, 
/**
 * The QR code, as an SVG document.
 */
qr_svg: string, };

export type AuditEntry = { 
/**
 * RFC 3339.
 */
time: string, device_id: string, device: string, 
/**
 * What it did, as a short code such as `approve`, `deny` or `task_start`.
 */
action: string, 
/**
 * Which conversation or item, when there is one.
 */
detail: string, addr: string, };

export type AddressChoice = { host: string, 
/**
 * `ip`, `name` or `custom`.
 */
kind: string, 
/**
 * The address without a path, e.g. `https://192.168.0.5:7879`.
 */
base: string, };

export type RemoteView = { enabled: boolean, bind: string, 
/**
 * `self_signed`, `files` or `off`.
 */
tls: "self_signed" | "files" | "off", cert_file: string, key_file: string, hosts: Array<string>, 
/**
 * The address in use, while the listener runs.
 */
listening?: string | null, 
/**
 * Why the listener could not start, in Korean.
 */
error?: string | null, 
/**
 * SHA-256 of the certificate, `AB:CD:...`, while the listener uses TLS.
 */
fingerprint?: string | null, addresses: Array<AddressChoice>, computer?: string | null, devices: Array<DeviceView>, audit: Array<AuditEntry>, pairing?: PairingView | null, 
/**
 * The config file can be written (settings can change).
 */
can_edit: boolean, };

export type RemoteSettingsBody = { enabled?: boolean | null, bind?: string | null, 
/**
 * `self_signed`, `files` or `off`.
 */
tls?: string | null, cert_file?: string | null, key_file?: string | null, hosts?: Array<string> | null, };

export type PairingBody = { 
/**
 * The host the phone should open (an address or a name); the first found address when absent.
 */
host?: string | null, };

export type DevicePatch = { name: string, };

export type SessionView = { paired: boolean, name?: string | null, 
/**
 * Sent back in `X-Kairos-CSRF` with every request that changes something.
 */
csrf?: string | null, };
