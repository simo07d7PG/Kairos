// Shapes of the Kairos server API (crates/kairos-server).

export type Status =
  | "running"
  | "waiting_approval"
  | "waiting_answer"
  | "completed"
  | "refused"
  | "budget_exceeded"
  | "turn_limit"
  | "failed"
  | "stopped"
  | "interrupted";

export const ACTIVE: ReadonlySet<Status> = new Set(["running", "waiting_approval", "waiting_answer"]);

/** Ended before the work was done, so the task can be continued. */
export const RESUMABLE: ReadonlySet<Status> = new Set([
  "interrupted",
  "stopped",
  "turn_limit",
  "budget_exceeded",
  "failed",
]);

export interface TaskSummary {
  id: string;
  prompt: string;
  workdir: string;
  status: Status;
  created_at: string;
  turns: number;
  cost_usd: number;
  ask_every_command: boolean;
}

export type TaskEvent =
  | { type: "turn_started"; turn: number }
  | { type: "block_started"; kind: string }
  | { type: "text"; text: string }
  | { type: "thinking"; text: string }
  | { type: "retrying"; attempt: number }
  | { type: "tool_started"; name: string; summary: string }
  | { type: "tool_finished"; ok: boolean; output: string }
  | { type: "turn_finished"; cost_usd: number }
  | { type: "server_tool"; name: string }
  | { type: "waiting"; reason: string }
  | { type: "approval_requested"; id: number; action: string; reasons: string[] }
  | { type: "approval_resolved"; id: number; approved: boolean }
  | { type: "question_asked"; id: number; question: string }
  | { type: "question_answered"; id: number; answer: string | null }
  | { type: "resumed" }
  | { type: "user_message"; text: string }
  | {
      type: "finished";
      status: Status;
      message: string;
      answer: string | null;
      transcript: string | null;
    };

export interface TaskSnapshot {
  task: TaskSummary;
  events: TaskEvent[];
}

/** A procedure the assistant saved from an earlier task. */
export interface Skill {
  name: string;
  description: string;
  /** RFC 3339 */
  updated: string;
}

export interface Info {
  version: string;
  model: string;
  effort: string;
  default_workdir: string;
  data_dir: string;
  api_key: boolean;
  /** Where the active key comes from. The environment variable wins over the stored key. */
  key_source: "env" | "store" | null;
  /** Whether this PC can store a key from the UI. */
  can_save_key: boolean;
  per_task_usd: number;
  daily_usd: number;
  max_running_tasks: number;
  desktop: boolean;
  web: boolean;
  mcp: { name: string; tools: number | null; error: string | null }[];
}
