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
attachments: Array<AttachmentInfo>, };

export type PlanStatus = "pending" | "in_progress" | "done" | "skipped";

export type PlanStep = { text: string, status: PlanStatus, };

export type QueuedMessage = { id: number, text: string, attachments: Array<AttachmentInfo>, };

export type TaskEvent = { "type": "turn_started", turn: number, } | { "type": "block_started", kind: string, } | { "type": "text", text: string, } | { "type": "thinking", text: string, } | { "type": "retrying", attempt: number, } | { "type": "tool_started", name: string, summary: string, } | { "type": "tool_finished", ok: boolean, output: string, } | { "type": "turn_finished", cost_usd: number, } | { "type": "server_tool", name: string, } | { "type": "waiting", reason: string, } | { "type": "approval_requested", id: number, action: string, reasons: Array<string>, } | { "type": "approval_resolved", id: number, approved: boolean, } | { "type": "question_asked", id: number, question: string, } | { "type": "question_answered", id: number, answer: string | null, } | { "type": "resumed" } | { "type": "user_message", text: string, attachments: Array<AttachmentInfo>, 
/**
 * Sent while the task was running and delivered at a safe point.
 */
steered: boolean, } | { "type": "queue", messages: Array<QueuedMessage>, } | { "type": "summary", task: TaskSummary, } | { "type": "rewound", events: Array<TaskEvent>, } | { "type": "files_changed", files: Array<ChangedFile>, } | { "type": "screenshot", file: string, } | { "type": "screens_dropped", count: number, } | { "type": "plan", steps: Array<PlanStep>, } | { "type": "finished", status: Status, message: string, answer: string | null, transcript: string | null, };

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
folder_dialog: boolean, per_task_usd: number, daily_usd: number, max_running_tasks: number, desktop: boolean, web: boolean, mcp: Array<McpInfo>, };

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
project_id?: string | null, };

export type MessageBody = { text: string, 
/**
 * Ids returned by `POST /api/uploads`.
 */
uploads: Array<string>, };

export type ApprovalBody = { approved: boolean, };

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
project_id?: string | null, };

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
