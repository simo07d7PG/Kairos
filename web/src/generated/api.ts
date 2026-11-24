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

export type Status = "running" | "waiting_approval" | "waiting_answer" | "completed" | "refused" | "budget_exceeded" | "turn_limit" | "failed" | "stopped" | "interrupted";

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
options: TaskOptions, };

export type PlanStatus = "pending" | "in_progress" | "done" | "skipped";

export type PlanStep = { text: string, status: PlanStatus, };

export type QueuedMessage = { id: number, text: string, attachments: Array<AttachmentInfo>, };

export type TaskEvent = { "type": "turn_started", turn: number, } | { "type": "block_started", kind: string, } | { "type": "text", text: string, } | { "type": "thinking", text: string, } | { "type": "retrying", attempt: number, } | { "type": "tool_started", name: string, summary: string, } | { "type": "tool_finished", ok: boolean, output: string, } | { "type": "turn_finished", cost_usd: number, } | { "type": "server_tool", name: string, } | { "type": "waiting", reason: string, } | { "type": "approval_requested", id: number, action: string, reasons: Array<string>, 
/**
 * What the user may remember with the answer, if anything.
 */
offer: RuleOffer | null, } | { "type": "approval_resolved", id: number, approved: boolean, 
/**
 * What the user chose to remember with an approval.
 */
remember: Remember | null, } | { "type": "auto_approved", action: string, rule: RuleSpec, scope: RuleScopeView, } | { "type": "question_asked", id: number, question: string, } | { "type": "question_answered", id: number, answer: string | null, } | { "type": "resumed" } | { "type": "user_message", text: string, attachments: Array<AttachmentInfo>, 
/**
 * Sent while the task was running and delivered at a safe point.
 */
steered: boolean, } | { "type": "queue", messages: Array<QueuedMessage>, } | { "type": "summary", task: TaskSummary, } | { "type": "rewound", events: Array<TaskEvent>, } | { "type": "files_changed", files: Array<ChangedFile>, } | { "type": "screenshot", file: string, } | { "type": "screens_dropped", count: number, } | { "type": "plan", steps: Array<PlanStep>, } | { "type": "notice", title: string, body: string, } | { "type": "finished", status: Status, message: string, answer: string | null, transcript: string | null, };

export type TaskSnapshot = { task: TaskSummary, events: Array<TaskEvent>, 
/**
 * Claude's latest plan checklist for the current run; empty when it made none.
 */
plan: Array<PlanStep>, 
/**
 * Messages sent to the task that it has not taken yet.
 */
queued: Array<QueuedMessage>, };

export type McpInfo = { name: string, tools: number | null, error: string | null, };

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

export type Notable = { task_id: string, 
/**
 * The conversation's title.
 */
title: string, 
/**
 * `approval`, `question`, `finished`, `failed` or `notice`.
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

export type Info = { version: string, model: string, effort: string, default_workdir: string, data_dir: string, api_key: boolean, 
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
app: AppInfo, };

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

export type RuleSpec = { "kind": "shell", words: Array<string>, reason: string, } | { "kind": "mcp", server: string, tool: string, } | { "kind": "folder", path: string, } | { "kind": "screen" } | { "kind": "memory" };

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
 * `model`, `budget`, `tools`, `policy`, `advanced`, `app` or `notifications`.
 */
group: string, 
/**
 * `text`, `model`, `choice`, `int`, `float`, `bool`, `multi`, `list`, `path`, `shortcut` or `hours`.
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

export type SkillDetail = { name: string, description: string, 
/**
 * Markdown instructions, without the header.
 */
content: string, updated: string | null, };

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
models: Array<ModelCost>, };

export type UsageTask = { id: string, title: string, cost_usd: number, created_at: string, turns: number, };

export type Usage = { today_usd: number, daily_limit_usd: number, per_task_usd: number, 
/**
 * The last N days, oldest first, ending today.
 */
days: Array<UsageDay>, total_usd: number, 
/**
 * The most expensive conversations that began in that period.
 */
top_tasks: Array<UsageTask>, };
