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

export type Status = "queued" | "running" | "waiting_approval" | "waiting_answer" | "paused" | "completed" | "partial" | "blocked" | "needs_confirmation" | "refused" | "budget_exceeded" | "turn_limit" | "failed" | "stopped" | "interrupted";

export type TaskKind = "conversation" | "job";

export type TaskSummary = { id: string, kind: TaskKind, 
/**
 * What the owner asked first; for a job, its goal.
 */
prompt: string, 
/**
 * Shown in lists: the first line of the prompt, or the name the owner gave.
 */
title: string, workdir: string, status: Status, created_at: string, turns: number, cost_usd: number, 
/**
 * Files attached to the first prompt.
 */
attachments: Array<AttachmentInfo>, 
/**
 * A job: how it can check that it is finished.
 */
done_when: string, 
/**
 * A job: when it last started running (RFC 3339).
 */
started_at?: string | null, 
/**
 * A job: when it ended (RFC 3339).
 */
finished_at?: string | null, };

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

export type ReviewLine = { id: string, section: string, text: string, source: string, };

export type SuggestionView = { id: number, title: string, why: string, 
/**
 * What Kairos does on 하기.
 */
action: string, 
/**
 * Offered once more after he said 나중에.
 */
again: boolean, };

export type ListItem = { text: string, meta?: string | null, };

export type StatItem = { label: string, value: string, };

export type ChartPoint = { x: string, y: number, };

export type ButtonView = { label: string, send?: string | null, open?: string | null, };

export type PanelBlock = { "type": "heading", text: string, } | { "type": "text", text: string, } | { "type": "list", items: Array<ListItem>, 
/**
 * Shown when there is nothing.
 */
empty: string, 
/**
 * Rows past the limit.
 */
more: number, } | { "type": "table", columns: Array<string>, rows: Array<Array<string>>, empty: string, more: number, } | { "type": "stats", items: Array<StatItem>, } | { "type": "progress", label: string, value: number, max: number, 
/**
 * `3 / 5`.
 */
text: string, } | { "type": "chart", 
/**
 * `bar` or `line`.
 */
kind: string, unit: string, points: Array<ChartPoint>, empty: string, } | { "type": "buttons", items: Array<ButtonView>, };

export type PanelView = { blocks: Array<PanelBlock>, 
/**
 * What could not be read (a folder that is gone), in Korean.
 */
notes: Array<string>, 
/**
 * It has rows the model gives on 새로 고침.
 */
refreshable: boolean, 
/**
 * When 새로 고침 last filled them (RFC 3339).
 */
refreshed_at?: string | null, };

export type AutomationView = { instruction: string, 
/**
 * When it runs: `매주 월 09:00`, `다운로드의 ‘*.pdf’ 파일이 바뀌면`.
 */
triggers: Array<string>, };

export type SkillView = { name: string, description: string, content: string, 
/**
 * A skill of that name exists and would be replaced (its history keeps it).
 */
replaces: boolean, };

export type ExtensionPreview = { panel?: PanelView | null, automation?: AutomationView | null, skill?: SkillView | null, };

export type TaskEvent = { "type": "turn_started", turn: number, } | { "type": "block_started", kind: string, } | { "type": "text", text: string, } | { "type": "thinking", text: string, } | { "type": "retrying", attempt: number, } | { "type": "tool_started", name: string, summary: string, } | { "type": "tool_finished", ok: boolean, output: string, } | { "type": "turn_finished", cost_usd: number, } | { "type": "server_tool", name: string, } | { "type": "waiting", reason: string, } | { "type": "approval_requested", id: number, action: string, 
/**
 * Why it asks; `checkpoint` for the question whether to go on spending.
 */
reasons: Array<string>, 
/**
 * What he may remember with the answer, if anything.
 */
offer: RuleOffer | null, 
/**
 * `outward`, `irreversible`, ... (none on cards of earlier versions).
 */
effect?: string | null, 
/**
 * The exact call the card is drawn from: the tool and its input.
 */
tool?: string | null, input?: unknown, 
/**
 * "이런 건 앞으로 묻지 말고" can be offered: a grant may cover this kind of act.
 */
grantable: boolean, 
/**
 * RFC 3339; the act expires unanswered then.
 */
expires_at?: string | null, 
/**
 * What a recognisable act is about to do (`메일 발송 요청`), and the same as a noun
 * phrase (`메일 보내기`); none when the call is not recognisable.
 */
headline?: string | null, noun?: string | null, } | { "type": "approval_resolved", id: number, approved: boolean, 
/**
 * What he chose to remember with an approval.
 */
remember: Remember | null, 
/**
 * `card` or `typed` (a short yes in the thread).
 */
by?: string | null, 
/**
 * The grant he gave with the approval.
 */
grant?: string | null, } | { "type": "decision", id: number, state: string, result?: string | null, } | { "type": "undone", 
/**
 * The undo record: the job's id or `desk-<wake>`.
 */
key: string, report: UndoView, } | { "type": "reviewed", job: string, } | { "type": "auto_approved", action: string, rule: RuleSpec, scope: RuleScopeView, } | { "type": "question_asked", id: number, question: string, } | { "type": "question_answered", id: number, answer: string | null, } | { "type": "resumed" } | { "type": "user_message", text: string, attachments: Array<AttachmentInfo>, 
/**
 * Delivered to a run that was going (`tell_job`, or a message during a desk turn).
 */
steered: boolean, } | { "type": "queue", messages: Array<QueuedMessage>, } | { "type": "summary", task: TaskSummary, } | { "type": "tamper", id: number, 
/**
 * `rules`, `schedules`, `config`, `skills`, `memory` or `extensions`.
 */
kind: string, files: Array<string>, 
/**
 * The earlier copy is kept, so the change can be undone.
 */
can_restore: boolean, } | { "type": "tamper_resolved", id: number, outcome: string, } | { "type": "files_changed", files: Array<ChangedFile>, } | { "type": "screenshot", file: string, } | { "type": "screens_dropped", count: number, } | { "type": "plan", steps: Array<PlanStep>, } | { "type": "notice", title: string, body: string, } | { "type": "promise", id: number, action: string, what: string, 
/**
 * When it comes due next (RFC 3339).
 */
next?: string | null, 
/**
 * How it repeats, in words (`매일 09:00`).
 */
every?: string | null, 
/**
 * What it watches, in words.
 */
watch?: string | null, 
/**
 * `due`: the time it was set for (RFC 3339), and whether the app was off then.
 */
at?: string | null, missed: boolean, 
/**
 * `changed`: what changed, in words.
 */
change?: string | null, } | { "type": "returned", 
/**
 * When he was last here (RFC 3339).
 */
since: string, 
/**
 * Jobs that ended since.
 */
ended: number, 
/**
 * Cards waiting for him.
 */
waiting: number, 
/**
 * Promises due later today.
 */
due: number, 
/**
 * Things put aside more than 30 days ago, not mentioned before.
 */
held: number, 
/**
 * Messages held back while he was away (quiet hours, the daily limit).
 */
kept: number, 
/**
 * New files in Downloads and Desktop, named beside the other causes.
 */
new_files: number, 
/**
 * His connected calendar has entries today.
 */
calendar: boolean, } | { "type": "remembered", 
/**
 * `P3` (the profile) or `N12` (the notes).
 */
id: string, action: string, 
/**
 * The line as it is after the change (or as it was, when forgotten).
 */
text: string, 
/**
 * What it said before a replacement.
 */
before?: string | null, 
/**
 * `owner`, `observed`, `outside`, `inferred`, `pc` or `earlier`.
 */
source: string, 
/**
 * The profile's section, or the note's topic.
 */
section?: string | null, topic?: string | null, } | { "type": "addressed", before: string, after: string, } | { "type": "model_changed", before: string, after: string, 
/**
 * The name of `after`, e.g. `Claude Sonnet 5.5`.
 */
name: string, chosen: boolean, } | { "type": "proposal", id: number, section: string, text: string, 
/**
 * Why Kairos thinks so, in his language.
 */
why: string, } | { "type": "proposal_resolved", id: number, accepted: boolean, line?: string | null, } | { "type": "skill_draft", id: number, name: string, description: string, content: string, 
/**
 * The job's tool turns.
 */
turns: number, 
/**
 * A skill of that name exists and would be replaced (its history keeps it).
 */
replaces: boolean, } | { "type": "skill_draft_resolved", id: number, saved: boolean, name: string, } | { "type": "suggestions", 
/**
 * The card's number.
 */
id: number, kind: string, items: Array<SuggestionView>, } | { "type": "suggestion_answered", 
/**
 * The item.
 */
id: number, card: number, answer: string, } | { "type": "extension_draft", 
/**
 * The draft's number (`XD-3`).
 */
id: number, 
/**
 * `panel`, `automation` or `skill`.
 */
kind: string, name: string, 
/**
 * What need of his it serves.
 */
why: string, 
/**
 * Drafted in a session that had read outside content.
 */
outside: boolean, 
/**
 * The extension it would change, and its name.
 */
replaces?: number, replaces_name?: string | null, 
/**
 * What it would add: a panel drawn with the data of the moment, or the rest in words.
 */
preview: ExtensionPreview, } | { "type": "extension_draft_resolved", id: number, answer: string, name: string, 
/**
 * The extension it became.
 */
extension?: number, } | { "type": "goal", id: number, action: string, text: string, 
/**
 * `week` or `ongoing`.
 */
horizon: string, 
/**
 * A week goal's last day, `YYYY-MM-DD`.
 */
until?: string | null, } | { "type": "review", lines: Array<ReviewLine>, cannot_see: Array<string>, } | { "type": "offer", kind: string, } | { "type": "job", job: string, title: string, state: string, } | { "type": "finished", status: Status, message: string, answer: string | null, transcript: string | null, 
/**
 * What the run reported about its work, with what the checks found.
 */
report: ReportView | null, 
/**
 * Why the run needs confirmation (`no_report`, `mismatch`, `question`,
 * `context_window`, `early_stop`, `empty`, `desk_limit`).
 */
reason: string | null, 
/**
 * The changes it recorded, which 되돌리기 can take back.
 */
undo?: UndoRef | null, };

export type TaskSnapshot = { task: TaskSummary, events: Array<TaskEvent>, 
/**
 * Claude's latest plan checklist for the current run; empty when it made none.
 */
plan: Array<PlanStep>, 
/**
 * Messages sent to the job that it has not taken yet.
 */
queued: Array<QueuedMessage>, };

export type Speaker = "owner" | "desk" | "job" | "host";

export type ThreadEntry = { seq: number, 
/**
 * RFC 3339 with the local offset.
 */
at: string, from: Speaker, 
/**
 * The job an entry is from or about.
 */
job?: string | null, event: TaskEvent, };

export type ThreadWindow = { entries: Array<ThreadEntry>, 
/**
 * Older entries remain before the first one.
 */
has_more: boolean, };

export type StepView = { name: string, summary: string, };

export type DeskModelView = { 
/**
 * The model the next answer and the next job use.
 */
id: string, 
/**
 * Its name, e.g. `Claude Opus 5.5`.
 */
name: string, 
/**
 * The settings' model (모델과 예산), which applies unless he picked another.
 */
default_id: string, default_name: string, 
/**
 * He picked `id` in the conversation.
 */
chosen: boolean, };

export type ContextView = { 
/**
 * Input tokens of the desk's latest request, cache included: what the model reads of the
 * conversation now. 0 before the session's first request.
 */
used: number, 
/**
 * At this many the desk closes the session with a handoff note, after the answer, and the
 * next session opens from that note and the latest messages.
 */
limit: number, 
/**
 * The model's context window, when known.
 */
window: number | null, 
/**
 * A session past this many also rolls over when he writes again after `idle_minutes`
 * (its cache has gone by then).
 */
cold_limit: number, idle_minutes: number, };

export type DeskView = { 
/**
 * The desk is answering.
 */
busy: boolean, 
/**
 * Wakes waiting for the desk, the one it handles included.
 */
waiting: number, 
/**
 * The tool it is using, if any.
 */
step?: StepView | null, 
/**
 * The model the conversation uses.
 */
model: DeskModelView, 
/**
 * How much of the conversation the model reads now.
 */
context: ContextView, };

export type JobView = { id: string, title: string, goal: string, status: Status, created_at: string, started_at?: string | null, plan: Array<PlanStep>, step?: StepView | null, 
/**
 * The newest screenshot, a file name in its screens folder.
 */
screen?: string | null, cost_usd: number, 
/**
 * Words of the owner waiting to reach it.
 */
queued: Array<QueuedMessage>, 
/**
 * He asked it to pause; it stops at its next step.
 */
pausing: boolean, };

export type PendingView = { id: number, 
/**
 * `D-7` or `Q-3`.
 */
label: string, 
/**
 * `approval`, `question` or `checkpoint`.
 */
kind: string, 
/**
 * The act's line, the question, or the checkpoint sentence.
 */
text: string, 
/**
 * The job it belongs to; none for the desk's own.
 */
job?: string | null, job_title?: string | null, created_at: string, 
/**
 * An act: what it does to the world (`outward`, `irreversible`, ...).
 */
effect?: string | null, 
/**
 * An act: the exact call.
 */
tool?: string | null, input?: unknown, reasons: Array<string>, 
/**
 * What a recognisable act is about to do (`메일 발송 요청`).
 */
headline?: string | null, offer?: RuleOffer | null, 
/**
 * A grant may cover this kind of act ("이런 건 앞으로 묻지 말고").
 */
grantable: boolean, expires_at?: string | null, 
/**
 * He may answer it with a short yes in the thread: it is the only card and the last item.
 */
typed: boolean, };

export type ThreadState = { desk: DeskView, 
/**
 * The job at work first, then the ones parked on the owner, then the line.
 */
jobs: Array<JobView>, 
/**
 * Cards waiting for the owner, oldest first.
 */
pending: Array<PendingView>, };

export type ThreadSnapshot = { entries: Array<ThreadEntry>, has_more: boolean, state: ThreadState, 
/**
 * Changes when entries were taken out or put back: a client that kept older pages from
 * another epoch drops them.
 */
epoch: number, };

export type Posted = { 
/**
 * The message's number in the thread.
 */
seq: number, };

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
approval: string, command: string, args: Array<string>, url: string | null, env: Array<VarView>, headers: Array<VarView>, oauth: boolean, 
/**
 * His own OAuth client's id, where the server registers none (Google).
 */
oauth_client_id: string | null, 
/**
 * Its secret is stored (the value is never sent).
 */
oauth_client_secret_set: boolean, oauth_scopes: Array<string>, signed_in: boolean | null, 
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
 * His own OAuth client's id; empty for dynamic registration.
 */
oauth_client_id: string, 
/**
 * Its secret; empty keeps the stored one.
 */
oauth_client_secret: string, oauth_scopes: Array<string>, 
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
kind: string, command: string, args: Array<string>, url: string, oauth: boolean, 
/**
 * The sign-in needs his own OAuth client (the server registers none).
 */
own_client: boolean, 
/**
 * Scopes to fill in for that client.
 */
oauth_scopes: Array<string>, approval: string, 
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
quit: boolean, 
/**
 * The window has no frame of its own: the page draws the title bar and its buttons and
 * moves the window through `POST /api/app/window`.
 */
custom_frame: boolean, };

export type WindowAction = "minimize" | "toggle_maximize" | "close" | "drag";

export type WindowState = { maximized: boolean, };

export type WindowBody = { action: WindowAction, };

export type UpdateState = "idle" | "checking" | "up_to_date" | "available" | "downloading" | "installing" | "error";

export type UpdateStatus = { 
/**
 * This build can update itself: the Windows app built with the key that verifies updates.
 */
supported: boolean, state: UpdateState, 
/**
 * The running version.
 */
current: string, 
/**
 * The newer version, while one is known.
 */
latest: string | null, 
/**
 * Its release notes as plain text, shortened.
 */
notes: string | null, 
/**
 * Percent downloaded; null while the size is unknown or nothing downloads.
 */
progress: number | null, 
/**
 * When the last check ended (RFC 3339).
 */
checked_at: string | null, 
/**
 * What went wrong last (Korean). Kept beside an update that is still available.
 */
error: string | null, 
/**
 * `app.update_check`: checks by itself after starting and once a day.
 */
auto_check: boolean, };

export type AddressView = { address: string, 
/**
 * What it is when he never set one.
 */
default: string, max_chars: number, 
/**
 * The latest changes, newest first.
 */
history: Array<AddressChangeView>, };

export type AddressChangeView = { at: string, before: string, after: string, 
/**
 * `owner` or `kairos`.
 */
by: string, job?: string | null, };

export type AddressBody = { address: string, };

export type EraseBody = { messages: number[], jobs: Array<string>, all: boolean, };

export type ErasedView = { id: string, at: string, 
/**
 * `owner` or `kairos`.
 */
by: string, 
/**
 * What went, in Korean.
 */
summary: string, messages: number, jobs: number, all: boolean, 
/**
 * When it is gone for good (RFC 3339).
 */
until: string, };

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
build_date: string, model: string, effort: string, default_workdir: string, data_dir: string, api_key: boolean, 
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
folder_dialog: boolean, per_task_usd: number, daily_usd: number, 
/**
 * Won per US dollar, for the amounts shown in won.
 */
won_per_usd: number, 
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
 * The app's own update (never supported in a browser).
 */
update: UpdateStatus, 
/**
 * Voice input: the settings and which route this server offers.
 */
voice: VoiceInfo, 
/**
 * What protects Kairos itself: token handling, command review, tamper checks.
 */
security: SecurityInfo, 
/**
 * How Kairos addresses the owner (`[owner] address`), for the screens' own words.
 */
address: string, };

export type Skill = { name: string, description: string, 
/**
 * RFC 3339.
 */
updated: string, };

export type SaveKeyBody = { key: string, };

export type ThreadMessageBody = { text: string, 
/**
 * Ids returned by `POST /api/uploads`.
 */
uploads: Array<string>, };

export type ApprovalBody = { approved: boolean, 
/**
 * With an approval: give a grant for this kind of act ("이런 건 앞으로 묻지 말고").
 */
grant: boolean, 
/**
 * With an approval: remember it for the rest of this job.
 */
remember?: Remember | null, };

export type AnswerBody = { 
/**
 * Empty skips the question.
 */
answer: string, };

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

export type FollowUpView = { id: number, 
/**
 * `F-3`.
 */
label: string, what: string, 
/**
 * `active`, `done` or `cancelled`.
 */
state: string, 
/**
 * When it comes due next (RFC 3339).
 */
next?: string | null, 
/**
 * A one-time promise's time, local `YYYY-MM-DDTHH:MM`, for editing it.
 */
when?: string | null, 
/**
 * How it repeats, in words.
 */
every?: string | null, 
/**
 * What it watches, in words.
 */
watch?: string | null, 
/**
 * Why its probe last failed.
 */
watch_error?: string | null, until?: string | null, snoozed_until?: string | null, 
/**
 * It came due in quiet hours and waits for them to end.
 */
held: boolean, fired: number, last_fired_at?: string | null, created_at: string, updated_at: string, };

export type FollowUpsView = { 
/**
 * Kept now, soonest first.
 */
active: Array<FollowUpView>, 
/**
 * The last ones kept or cancelled, newest first.
 */
ended: Array<FollowUpView>, };

export type FollowUpPatch = { what?: string | null, 
/**
 * A one-time promise's new time, local `YYYY-MM-DDTHH:MM`.
 */
when?: string | null, };

export type SnoozeBody = { 
/**
 * Put off by this many minutes from now.
 */
minutes?: number, 
/**
 * Or until this local time, `YYYY-MM-DDTHH:MM`.
 */
until?: string | null, };

export type RuleSpec = { "kind": "shell", words: Array<string>, reason: string, } | { "kind": "wsl_shell", words: Array<string>, reason: string, } | { "kind": "mcp", server: string, tool: string, 
/**
 * The recipients it covers; empty covers any.
 */
recipients: Array<string>, } | { "kind": "folder", path: string, } | { "kind": "screen" } | { "kind": "memory" };

export type RuleOffer = { rule: RuleSpec, 
/**
 * Whether it can be stored for good, not only for this conversation.
 */
always: boolean, };

export type Remember = "task" | "always";

export type RuleScopeView = "task" | "saved";

export type MoveBody = { 
/**
 * -1: one place earlier in line; 1: one place later.
 */
by: number, };

export type ReviewedBody = { job: string, };

export type GrantView = { 
/**
 * `G-3`.
 */
id: string, rule: RuleSpec, created_at: string, 
/**
 * None: a rule carried over from an earlier version, which had no expiry.
 */
expires_at: string | null, uses: number, last_used_at: string | null, 
/**
 * The card it was given on.
 */
decision: number | null, };

export type GrantChange = { at: string, 
/**
 * `granted`, `revoked`, `expired`, `migrated` or `dropped`.
 */
action: string, rule: RuleSpec, id: string | null, note: string | null, };

export type GrantsView = { grants: Array<GrantView>, 
/**
 * Newest first.
 */
history: Array<GrantChange>, };

export type UndoRef = { key: string, 
/**
 * Changes that can be taken back.
 */
reversible: number, 
/**
 * Changes nothing can take back (commands, screen actions, outward acts).
 */
unrecorded: number, };

export type UndoItem = { 
/**
 * `moved`, `copied`, `made`, `held`, `written` or `unrecorded`.
 */
kind: string, path: string, 
/**
 * Why it was left: `missing`, `changed`, `occupied`, `not_empty`, `failed`,
 * `not_reversible`.
 */
reason?: string | null, };

export type UndoView = { undone: Array<UndoItem>, skipped: Array<UndoItem>, not_reversible: Array<UndoItem>, };

export type UndoEntryView = { seq: number, 
/**
 * `moved`, `copied`, `made`, `held`, `written` or `unrecorded`.
 */
kind: string, 
/**
 * The path it concerns, or the command.
 */
path: string, 
/**
 * Where it went (a move).
 */
to: string | null, 
/**
 * Already undone (or tried).
 */
done: boolean, };

export type UndoEntries = { key: string, reversible: number, unrecorded: number, undone: number, entries: Array<UndoEntryView>, };

export type HeldItemView = { original: string, dir: boolean, size: number, 
/**
 * Already back where it was.
 */
restored: boolean, };

export type HeldView = { id: string, at: string, 
/**
 * The job (or desk turn) that held it.
 */
by: string, 
/**
 * The job's title, when it is a job.
 */
by_title: string | null, why: string, items: Array<HeldItemView>, 
/**
 * Bytes still held.
 */
size: number, age_days: number, 
/**
 * Kept 30 days or more: he is offered to empty it.
 */
due: boolean, };

export type RestoredView = { path: string, 
/**
 * Why it stayed held: `occupied` (something is there now), `missing`, `failed`.
 */
skipped: string | null, };

export type ConfigField = { 
/**
 * `section.name`, as in the config file.
 */
key: string, 
/**
 * `model`, `budget`, `tools`, `policy`, `security`, `advanced`, `app`, `voice`,
 * `notifications` or `initiative`.
 */
group: string, 
/**
 * `text`, `model`, `choice`, `int`, `float`, `bool`, `multi`, `list`, `path`, `shortcut`,
 * `hours`, `times` or `url`.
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

export type ModelOption = { id: string, 
/**
 * The name people know it by, e.g. `Claude Opus 5.5`.
 */
name: string, 
/**
 * `fable`, `mythos`, `opus`, `sonnet`, `haiku` or `other`.
 */
family: string, 
/**
 * No offered model of the same family has a higher version.
 */
latest: boolean, 
/**
 * The default model, the one Kairos is built and tested on.
 */
recommended: boolean, 
/**
 * Effort levels it accepts, weakest first; empty when it takes none.
 */
efforts: Array<string>, 
/**
 * Kairos can control the screen with it.
 */
screen: boolean, 
/**
 * Its price per token against the recommended model's (2.0 is twice as much). Null when
 * the price list does not know it; its use is then counted at a high, safe price.
 */
cost_ratio: number | null, 
/**
 * The longest output of one response, when known.
 */
max_output: number | null, 
/**
 * The most input tokens one request may carry (the context window), when known.
 */
context_window: number | null, 
/**
 * A request longer than this many input tokens is billed at a higher rate, when the model
 * has such a step.
 */
price_step: number | null, 
/**
 * Where the conversation rolls over on this model, by `llm.conversation_context` choice.
 */
context_bounds: Record<string, number>, 
/**
 * Long work is summarized on the server, so `llm.compact_at_tokens` applies.
 */
compaction: boolean, 
/**
 * A declined request is retried on another model, so `llm.refusal_fallback` applies.
 */
fallbacks: boolean, };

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
 * The same models described for the owner, in the same order.
 */
model_options: Array<ModelOption>, 
/**
 * Settings saved that wait for a restart.
 */
pending_restart: Array<string>, };

export type ConfigChanges = { 
/**
 * New values by key. `null` puts the default back.
 */
values: Record<string, string | number | boolean | string[] | null>, };

export type ThreadModelView = { current: DeskModelView, 
/**
 * The models offered, described as the settings describe them, in the same order.
 */
options: Array<ModelOption>, 
/**
 * The desk is answering now: a change applies from its next answer.
 */
busy: boolean, };

export type ThreadModelBody = { 
/**
 * A model id, or null for the settings' model.
 */
model?: string | null, };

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

export type LineView = { id: string, text: string, section?: string | null, topic?: string | null, source: string, at: string, by: string, seq?: number, job?: string | null, mutes?: string | null, };

export type JournalDay = { day: string, count: number, };

export type ProposalView = { id: number, section: string, text: string, why: string, at: string, };

export type MemoryView = { 
/**
 * Runs read and write the profile and notes.
 */
on: boolean, profile: Array<LineView>, tokens: number, max_tokens: number, notes: Array<LineView>, 
/**
 * Lines the daily consolidation proposed that wait for his word.
 */
proposals: Array<ProposalView>, 
/**
 * Days with journal entries, newest first.
 */
days: Array<JournalDay>, };

export type VersionView = { 
/**
 * Its index, for restoring it.
 */
version: number, at: string, 
/**
 * `earlier` (the text from before the log), `added`, `replaced`, `edited`, `forgotten`,
 * `restored`, `cancelled` or `imported`.
 */
action: string, by: string, 
/**
 * The text that version had (none for a line that was forgotten).
 */
text?: string | null, source?: string | null, };

export type JournalEntryView = { at: string, kind: string, title: string, status?: string | null, did?: string | null, files: Array<string>, job?: string | null, id?: string | null, };

export type EditLineBody = { text: string, };

export type RestoreLineBody = { version: number, };

export type ProposalBody = { accept: boolean, };

export type DraftBody = { save: boolean, };

export type OnboardingView = { 
/**
 * `not_started`, `interview`, `first_job`, `working`, `promise` or `done`.
 */
step: string, question: number, 
/**
 * When each step began.
 */
times: Array<[string, string]>, };

export type MoveView = { 
/**
 * `allow`, `ask` or `granted`.
 */
to: string, 
/**
 * Why it cannot go there: `irreversible`, `reversible`, `narrow`, `pick_tool` (a grant
 * needs a tool picked first), `on_card` or `job_only`. Null when it can.
 */
blocked: string | null, };

export type FlagView = { 
/**
 * `send`, `service:mail` or `grant:G-3`.
 */
id: string, 
/**
 * `category`, `service` or `grant`.
 */
kind: string, 
/**
 * `allow` (묻지 않기), `ask` (묻기) or `granted` (허락한 것).
 */
place: string, 
/**
 * How it asks, for a kind that can ask in more than one way.
 */
mode: string | null, 
/**
 * The ways it can ask, the default first; empty when there is one.
 */
modes: Array<string>, 
/**
 * It cannot be undone, so it always asks.
 */
irreversible: boolean, 
/**
 * The other two places.
 */
moves: Array<MoveView>, 
/**
 * The connected service of a `service` kind.
 */
service: string | null, 
/**
 * The grant of a `grant` kind.
 */
grant: GrantView | null, };

export type ToolChoice = { server: string, 
/**
 * Its name on the server.
 */
tool: string, description: string, 
/**
 * A grant in force covers it for any recipient.
 */
granted: boolean, 
/**
 * Its service never asks already.
 */
allowed: boolean, };

export type FlagChange = { at: string, flag: string, from: string, to: string, mode: string | null, };

export type PermissionsView = { flags: Array<FlagView>, 
/**
 * Connected tools a grant can be given for, by service.
 */
tools: Array<ToolChoice>, 
/**
 * How long a grant given here lasts.
 */
grant_days: number, 
/**
 * Moves of the kinds, newest first.
 */
history: Array<FlagChange>, 
/**
 * Changes of the grants, newest first.
 */
grant_history: Array<GrantChange>, 
/**
 * The settings can be changed (there is a config file to keep them in).
 */
editable: boolean, };

export type FlagMoveBody = { flag: string, 
/**
 * `allow`, `ask` or `granted`.
 */
to: string, 
/**
 * How it asks after the move, for a kind with more than one way.
 */
mode?: string | null, };

export type ToolGrantBody = { server: string, tool: string, };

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

export type SpendParts = { input: number, output: number, cache_write: number, cache_read: number, 
/**
 * Web searches, billed per search.
 */
search: number, 
/**
 * Spend recorded before the ledger kept the split (or without one).
 */
unsplit: number, };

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
 * The day's spend by kind.
 */
parts: SpendParts, };

export type UsageTask = { id: string, title: string, cost_usd: number, created_at: string, turns: number, };

export type Usage = { today_usd: number, daily_limit_usd: number, per_task_usd: number, 
/**
 * The last N days, oldest first, ending today.
 */
days: Array<UsageDay>, total_usd: number, 
/**
 * The most expensive jobs (and old conversations) that began in that period.
 */
top_tasks: Array<UsageTask>, 
/**
 * This calendar month so far.
 */
month_usd: number, 
/**
 * `month_usd` by kind.
 */
month_parts: SpendParts, 
/**
 * `today_usd` by kind.
 */
today_parts: SpendParts, 
/**
 * The rate the amounts in won use.
 */
won_per_usd: number, };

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

export type SecurityInfo = { token: TokenInfo, 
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

export type SuggestionBody = { 
/**
 * `do`, `later` or `stop`.
 */
answer: string, };

export type GoalCloseBody = { 
/**
 * `cancelled` (take back), `done` or `dropped`.
 */
outcome: string, };

export type GoalView = { id: number, text: string, 
/**
 * `week` or `ongoing`.
 */
horizon: string, until?: string | null, created_at: string, };

export type SkipView = { at: string, slot: string, 
/**
 * `quiet`, `cap`, `share` or `recent`.
 */
reason: string, };

export type InitiativeView = { 
/**
 * His active goals, oldest first.
 */
goals: Array<GoalView>, 
/**
 * What reviews cost today (USD).
 */
spent_usd: number, 
/**
 * The newest skips, newest first.
 */
skipped: Array<SkipView>, last_review?: string | null, };

export type ExtensionView = { id: number, 
/**
 * `panel`, `automation` or `skill`.
 */
kind: string, name: string, enabled: boolean, created_at: string, updated_at: string, 
/**
 * The version in force.
 */
version: number, versions: number, 
/**
 * What it is, in a few Korean words.
 */
summary: string, 
/**
 * The version in force was drafted after reading outside content.
 */
outside: boolean, };

export type RemovedExtensionView = { id: number, kind: string, name: string, removed_at: string, };

export type ExtensionsView = { items: Array<ExtensionView>, 
/**
 * Deleted ones that can be brought back, newest first.
 */
removed: Array<RemovedExtensionView>, 
/**
 * How many can be kept.
 */
max: number, };

export type PanelCard = { id: number, name: string, version: number, view: PanelView, };

export type ExtensionVersionView = { n: number, at: string, 
/**
 * The draft it came from (`XD-3`) or the version it restores (`v2`).
 */
from: string, why: string, summary: string, current: boolean, };

export type DraftAnswerBody = { 
/**
 * `add` or `dismiss`.
 */
answer: string, };

export type ReviseBody = { 
/**
 * What he wants changed, in his words.
 */
text: string, };

export type EnabledBody = { enabled: boolean, };

export type RevertBody = { version: number, };
