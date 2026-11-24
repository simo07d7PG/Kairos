// Shapes of the Kairos server API. The types come from the Rust definitions in
// crates/kairos-server (see generated/api.ts); only UI helpers live here.

import type { Status } from "./generated/api";

export type {
  AppInfo,
  AttachmentInfo,
  ChangedFile,
  ConfigChanges,
  ConfigField,
  ConfigView,
  CreateTaskBody,
  DeletedItem,
  DeletedSkills,
  FileText,
  HistoryItem,
  MemoryFile,
  MemoryList,
  ModelCost,
  Remember,
  RuleOffer,
  RuleScopeView,
  RuleSpec,
  SkillDetail,
  StoredRule,
  TaskOptions,
  Usage,
  UsageDay,
  UsageTask,
  VersionText,
  FolderDialogResult,
  Info,
  Kind,
  McpInfo,
  MessageBody,
  Notable,
  OpenBody,
  PlanStatus,
  PresenceBody,
  PlanStep,
  Project,
  ProjectBody,
  QueuedMessage,
  SaveKeyBody,
  Skill,
  Hit as SearchHit,
  EditBody,
  TaskPatch,
  Status,
  TaskEvent,
  TaskSnapshot,
  TaskSummary,
  Upload,
} from "./generated/api";

export const ACTIVE: ReadonlySet<Status> = new Set(["running", "waiting_approval", "waiting_answer"]);

/** Ended before the work was done, so the task can be continued. */
export const RESUMABLE: ReadonlySet<Status> = new Set([
  "interrupted",
  "stopped",
  "turn_limit",
  "budget_exceeded",
  "failed",
]);
