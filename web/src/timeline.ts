// Turns the task's event log into the items shown on screen.

import { serverToolLabel, waitingLabel } from "./format";
import type { Status, TaskEvent } from "./types";

export type Item =
  | { kind: "text"; text: string }
  | { kind: "thinking"; text: string }
  | { kind: "tool"; name: string; summary: string; ok: boolean | null; output: string }
  | { kind: "approval"; id: number; action: string; reasons: string[]; approved: boolean | null }
  | { kind: "question"; id: number; question: string; answered: boolean; answer: string | null }
  | { kind: "notice"; text: string }
  | { kind: "server"; name: string }
  | { kind: "result"; status: Status; message: string; transcript: string | null };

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
      items.push({ kind: "tool", name: event.name, summary: event.summary, ok: null, output: "" });
      break;
    case "tool_finished": {
      const index = items.map((item) => item.kind).lastIndexOf("tool");
      const tool = items[index];
      if (tool && tool.kind === "tool") items[index] = { ...tool, ok: event.ok, output: event.output };
      break;
    }
    case "approval_requested":
      items.push({ kind: "approval", id: event.id, action: event.action, reasons: event.reasons, approved: null });
      break;
    case "approval_resolved":
      for (let i = items.length - 1; i >= 0; i--) {
        const item = items[i];
        if (item?.kind === "approval" && item.id === event.id) {
          items[i] = { ...item, approved: event.approved };
          break;
        }
      }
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
    case "resumed":
      items.push({ kind: "notice", text: "이어서 진행합니다." });
      break;
    case "turn_finished":
      costUsd = event.cost_usd;
      break;
    case "finished":
      items.push({ kind: "result", status: event.status, message: event.message, transcript: event.transcript });
      break;
    case "turn_started":
      break;
  }
  return { items, costUsd };
}

export function build(events: TaskEvent[]): Timeline {
  return events.reduce(apply, emptyTimeline);
}
