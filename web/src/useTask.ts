// Follows one task for the new shell: its summary, items, plan and queued messages, plus the
// moments this device saw each item arrive (the server's events carry no time yet).

import { useEffect, useRef, useState } from "react";
import { AuthError, followTask } from "./api";
import { KEYS, readStored, writeStored } from "./storage";
import { apply, build, emptyTimeline, type Timeline } from "./timeline";
import type { PlanStep, QueuedMessage, TaskSummary } from "./types";

export interface TaskState {
  summary: TaskSummary | null;
  timeline: Timeline;
  plan: PlanStep[];
  queued: QueuedMessage[];
  stamps: ReadonlyMap<number, number>;
  error: string | null;
}

const EMPTY: TaskState = {
  summary: null,
  timeline: emptyTimeline,
  plan: [],
  queued: [],
  stamps: new Map(),
  error: null,
};

/** Most stamps kept per task: the newest ones matter for day separators. */
const KEEP = 400;

function loadStamps(taskId: string): Map<number, number> {
  try {
    const parsed: unknown = JSON.parse(readStored(KEYS.seen + taskId) ?? "{}");
    const map = new Map<number, number>();
    if (parsed && typeof parsed === "object") {
      for (const [key, value] of Object.entries(parsed as Record<string, unknown>)) {
        const index = Number(key);
        if (Number.isInteger(index) && typeof value === "number") map.set(index, value);
      }
    }
    return map;
  } catch {
    return new Map();
  }
}

function saveStamps(taskId: string, stamps: ReadonlyMap<number, number>): void {
  const kept = [...stamps].sort((a, b) => a[0] - b[0]).slice(-KEEP);
  writeStored(KEYS.seen + taskId, JSON.stringify(Object.fromEntries(kept)));
}

export function useTask(taskId: string | null, onAuthError: () => void): TaskState {
  const [state, setState] = useState<TaskState>(EMPTY);
  const authError = useRef(onAuthError);
  authError.current = onAuthError;

  useEffect(() => {
    setState(EMPTY);
    if (!taskId) return;
    const controller = new AbortController();
    let stamps = loadStamps(taskId);
    const stamp = (from: number, to: number) => {
      if (to <= from) return;
      const now = Date.now();
      const next = new Map(stamps);
      for (let i = from; i < to; i++) if (!next.has(i)) next.set(i, now);
      stamps = next;
      saveStamps(taskId, stamps);
    };
    followTask(
      taskId,
      {
        onSnapshot: (snapshot) => {
          const timeline = build(snapshot.events);
          // Items past what this device saw before arrived while it was away: their time is unknown.
          const trimmed = new Map([...stamps].filter(([index]) => index < timeline.items.length));
          stamps = trimmed;
          setState({
            summary: snapshot.task,
            timeline,
            plan: snapshot.plan ?? [],
            queued: snapshot.queued ?? [],
            stamps,
            error: null,
          });
        },
        onEvent: (event) => {
          setState((current) => {
            if (event.type === "queue") return { ...current, queued: event.messages };
            if (event.type === "summary") return { ...current, summary: event.task };
            if (event.type === "rewound") {
              const timeline = build(event.events);
              stamps = new Map([...stamps].filter(([index]) => index < timeline.items.length));
              saveStamps(taskId, stamps);
              const summary = current.summary ? { ...current.summary, status: "running" as const } : null;
              return { ...current, timeline, plan: [], summary, stamps };
            }
            const timeline = apply(current.timeline, event);
            stamp(current.timeline.items.length, timeline.items.length);
            let plan = current.plan;
            if (event.type === "plan") plan = event.steps;
            if (event.type === "user_message" && !event.steered) plan = [];
            let summary = current.summary;
            if (summary) {
              const next = { ...summary };
              if (event.type === "approval_requested") next.status = "waiting_approval";
              if (event.type === "question_asked") next.status = "waiting_answer";
              if (
                event.type === "approval_resolved" ||
                event.type === "question_answered" ||
                event.type === "resumed" ||
                event.type === "user_message"
              )
                next.status = "running";
              if (event.type === "finished") next.status = event.status;
              summary = next;
            }
            return { ...current, timeline, plan, summary, stamps };
          });
        },
      },
      controller.signal,
    ).catch((error: unknown) => {
      if (error instanceof AuthError) authError.current();
      else setState((current) => ({ ...current, error: error instanceof Error ? error.message : String(error) }));
    });
    return () => controller.abort();
  }, [taskId]);

  return state;
}
