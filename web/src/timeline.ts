// Turns the task's event log into the items shown on screen.

import { serverToolLabel, waitingLabel } from "./format";
import type {
  AttachmentInfo,
  ChangedFile,
  PlanStep,
  Remember,
  RuleOffer,
  RuleScopeView,
  ReportView,
  RuleSpec,
  Status,
  TaskEvent,
} from "./types";

export type Item =
  | { kind: "user"; text: string; attachments: AttachmentInfo[]; steered: boolean }
  | { kind: "text"; text: string }
  | { kind: "thinking"; text: string }
  | {
      kind: "tool";
      name: string;
      summary: string;
      ok: boolean | null;
      output: string;
      screens: string[];
    }
  | {
      kind: "approval";
      id: number;
      action: string;
      reasons: string[];
      offer: RuleOffer | null;
      approved: boolean | null;
      remember: Remember | null;
    }
  | { kind: "auto"; action: string; rule: RuleSpec; scope: RuleScopeView }
  | { kind: "question"; id: number; question: string; answered: boolean; answer: string | null }
  | { kind: "notice"; text: string }
  | {
      kind: "tamper";
      id: number;
      /** `rules`, `schedules`, `config`, `skills`, `memory` or `extensions`. */
      fileKind: string;
      files: string[];
      canRestore: boolean;
      /** What the user decided, once they have. */
      outcome: "kept" | "restored" | null;
    }
  | { kind: "note"; title: string; body: string }
  | { kind: "files"; files: ChangedFile[] }
  | { kind: "server"; name: string }
  | { kind: "plan"; steps: PlanStep[] }
  | {
      kind: "result";
      status: Status;
      message: string;
      transcript: string | null;
      /** The run's own account of its work, with what the checks found. */
      report: ReportView | null;
      reason: string | null;
    };

export interface Timeline {
  items: Item[];
  costUsd: number;
}

export const emptyTimeline: Timeline = { items: [], costUsd: 0 };

function last<T>(items: T[]): T | undefined {
  return items[items.length - 1];
}

/** Applies one event. Returns a new timeline; earlier items are not mutated. */
export function apply(timeline: Timeline, event: TaskEvent): Timeline {
  const items = timeline.items.slice();
  let costUsd = timeline.costUsd;
  const tail = last(items);

  switch (event.type) {
    case "block_started":
      if (event.kind === "text" || event.kind === "thinking") items.push({ kind: event.kind, text: "" });
      break;
    case "text":
    case "thinking":
      if (tail && tail.kind === event.type) items[items.length - 1] = { ...tail, text: tail.text + event.text };
      else items.push({ kind: event.type, text: event.text });
      break;
    case "tool_started":
      items.push({ kind: "tool", name: event.name, summary: event.summary, ok: null, output: "", screens: [] });
      break;
    case "tool_finished": {
      const index = items.map((item) => item.kind).lastIndexOf("tool");
      const tool = items[index];
      if (tool && tool.kind === "tool") items[index] = { ...tool, ok: event.ok, output: event.output };
      break;
    }
    case "screenshot": {
      const index = items.map((item) => item.kind).lastIndexOf("tool");
      const tool = items[index];
      if (tool && tool.kind === "tool") items[index] = { ...tool, screens: [...tool.screens, event.file] };
      break;
    }
    case "screens_dropped":
      items.push({
        kind: "notice",
        text: `저장 한도를 넘어 오래된 화면 ${event.count}장 삭제. 목록 앞쪽의 화면은 열리지 않을 수 있음.`,
      });
      break;
    case "plan": {
      // A plan changes many times in a run; it keeps the place where it first appeared.
      const runStart = items.map((item) => (item.kind === "user" && !item.steered ? "run" : "")).lastIndexOf("run") + 1;
      const at = items.findIndex((item, i) => i >= runStart && item.kind === "plan");
      if (at >= 0) items[at] = { kind: "plan", steps: event.steps };
      else items.push({ kind: "plan", steps: event.steps });
      break;
    }
    case "approval_requested":
      items.push({
        kind: "approval",
        id: event.id,
        action: event.action,
        reasons: event.reasons,
        offer: event.offer ?? null,
        approved: null,
        remember: null,
      });
      break;
    case "approval_resolved":
      for (let i = items.length - 1; i >= 0; i--) {
        const item = items[i];
        if (item?.kind === "approval" && item.id === event.id) {
          items[i] = { ...item, approved: event.approved, remember: event.remember ?? null };
          break;
        }
      }
      break;
    case "auto_approved":
      items.push({ kind: "auto", action: event.action, rule: event.rule, scope: event.scope });
      break;
    case "question_asked":
      items.push({ kind: "question", id: event.id, question: event.question, answered: false, answer: null });
      break;
    case "question_answered":
      for (let i = items.length - 1; i >= 0; i--) {
        const item = items[i];
        if (item?.kind === "question" && item.id === event.id) {
          items[i] = { ...item, answered: true, answer: event.answer };
          break;
        }
      }
      break;
    case "retrying":
      items.push({ kind: "notice", text: `연결 문제로 다시 시도하는 중 (${event.attempt}번째)` });
      break;
    case "server_tool":
      items.push({ kind: "server", name: serverToolLabel(event.name) });
      break;
    case "waiting":
      items.push({ kind: "notice", text: waitingLabel(event.reason) });
      break;
    case "notice":
      items.push({ kind: "note", title: event.title, body: event.body });
      break;
    case "tamper":
      items.push({
        kind: "tamper",
        id: event.id,
        fileKind: event.kind,
        files: event.files,
        canRestore: event.can_restore,
        outcome: null,
      });
      break;
    case "tamper_resolved":
      for (let i = items.length - 1; i >= 0; i--) {
        const item = items[i];
        if (item?.kind === "tamper" && item.id === event.id) {
          items[i] = { ...item, outcome: event.outcome === "restored" ? "restored" : "kept" };
          break;
        }
      }
      break;
    case "resumed":
      items.push({ kind: "notice", text: "이어서 진행." });
      break;
    case "user_message":
      items.push({ kind: "user", text: event.text, attachments: event.attachments ?? [], steered: event.steered ?? false });
      break;
    case "files_changed":
      items.push({ kind: "files", files: event.files });
      break;
    case "turn_finished":
      costUsd = event.cost_usd;
      break;
    case "finished":
      items.push({
        kind: "result",
        status: event.status,
        message: event.message,
        transcript: event.transcript,
        report: event.report ?? null,
        reason: event.reason ?? null,
      });
      break;
    // Handled by the view, which owns the log: these never change the items.
    case "turn_started":
    case "queue":
    case "summary":
    case "job":
      break;
  }
  return { items, costUsd };
}

export function build(events: TaskEvent[]): Timeline {
  return events.reduce(apply, emptyTimeline);
}

/** One thing the assistant did between two pieces of visible output. */
export type Step = Extract<Item, { kind: "thinking" | "tool" | "server" }>;

/** What the conversation view draws: steps are folded into groups. */
export type Block =
  | { kind: "user"; text: string; attachments: AttachmentInfo[]; steered: boolean }
  | { kind: "text"; text: string }
  | { kind: "steps"; steps: Step[]; running: boolean }
  | Extract<Item, { kind: "approval" | "auto" | "question" | "notice" | "tamper" | "note" | "files" | "plan" | "result" }>;

/** Tools that already have their own card, so they are not shown as steps. */
const CARD_TOOLS: ReadonlySet<string> = new Set(["ask_user", "update_plan", "report", "propose", "build_extension"]);

/**
 * Folds consecutive steps into one group. Empty text and thinking are
 * dropped, except a trailing thinking block while the task runs, which is
 * the step in progress.
 */
export function toBlocks(items: Item[], active: boolean): Block[] {
  const blocks: Block[] = [];
  items.forEach((item, index) => {
    const trailing = index === items.length - 1;
    switch (item.kind) {
      case "text":
        if (item.text.trim()) blocks.push(item);
        return;
      case "thinking":
      case "tool":
      case "server": {
        if (item.kind === "thinking" && !item.text.trim() && !(trailing && active)) return;
        if (item.kind === "tool" && CARD_TOOLS.has(item.name)) return;
        const tail = blocks[blocks.length - 1];
        const running = item.kind === "tool" ? item.ok === null : trailing;
        if (tail && tail.kind === "steps") {
          tail.steps.push(item);
          tail.running = tail.running || running;
        } else {
          blocks.push({ kind: "steps", steps: [item], running });
        }
        return;
      }
      case "plan":
        // While the task runs the plan is pinned above the composer instead.
        if (!active && item.steps.length > 0) blocks.push(item);
        return;
      default:
        blocks.push(item);
    }
  });
  return blocks;
}

/** Every saved screenshot of the conversation, oldest first: what the viewer pages through. */
export function screenFiles(items: Item[]): string[] {
  return items.flatMap((item) => (item.kind === "tool" ? item.screens : []));
}

const TOOL_GROUP: Record<string, string> = {
  shell: "명령",
  str_replace_based_edit_tool: "파일 수정",
  computer: "화면 조작",
  ui_elements: "화면 조작",
  mcp: "연결 도구",
  memory: "기억",
  skill: "스킬",
  start_job: "일 맡기기",
  tell_job: "일에 전하기",
};

/** The summary-row category of a step; `null` for thinking, which is not counted. */
export function stepCategory(step: Step): string | null {
  if (step.kind === "thinking") return null;
  if (step.kind === "server") return step.name;
  if (step.name === "str_replace_based_edit_tool" && step.summary.startsWith("view ")) return "파일 읽기";
  return TOOL_GROUP[step.name] ?? step.name;
}

/** "작업 4단계 · 명령 3, 파일 수정 1" */
export function summarizeSteps(steps: Step[]): string {
  const counts = new Map<string, number>();
  for (const step of steps) {
    const category = stepCategory(step);
    if (category) counts.set(category, (counts.get(category) ?? 0) + 1);
  }
  const total = [...counts.values()].reduce((sum, n) => sum + n, 0);
  if (total === 0) return "생각 요약";
  const parts = [...counts].map(([name, n]) => `${name} ${n}`).join(", ");
  return `작업 ${total}단계 · ${parts}`;
}

const RUNNING_VERB: Record<string, string> = {
  shell: "명령 실행 중",
  str_replace_based_edit_tool: "파일 작업 중",
  computer: "화면 조작 중",
  ui_elements: "화면 확인 중",
  mcp: "연결 도구 사용 중",
  memory: "기억 정리 중",
  skill: "스킬 확인 중",
};

/** Label for the step in progress, shown on a collapsed group while the task runs. */
export function liveLabel(steps: Step[]): string {
  const current = [...steps].reverse().find((step) => step.kind === "tool" && step.ok === null);
  if (current && current.kind === "tool") {
    const verb = RUNNING_VERB[current.name] ?? "도구 실행 중";
    return current.summary ? `${verb} · ${current.summary}` : verb;
  }
  const last = steps[steps.length - 1];
  if (last?.kind === "server") return `${last.name} 중`;
  return "생각하는 중";
}
