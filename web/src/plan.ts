// Pure helpers for the plan checklist Claude keeps.

import type { PlanStep } from "./generated/api";

export type { PlanStep };

export interface PlanProgress {
  /** Steps finished: done or skipped. */
  finished: number;
  total: number;
  /** Text of the step in progress, or the next pending one. */
  current: string | null;
  complete: boolean;
}

export function planProgress(steps: readonly PlanStep[]): PlanProgress {
  const finished = steps.filter((step) => step.status === "done" || step.status === "skipped").length;
  const active = steps.find((step) => step.status === "in_progress") ?? steps.find((step) => step.status === "pending");
  return {
    finished,
    total: steps.length,
    current: active?.text ?? null,
    complete: steps.length > 0 && finished === steps.length,
  };
}

/** "3/5" for the header of the checklist. */
export function progressLabel(progress: PlanProgress): string {
  return `${progress.finished}/${progress.total}`;
}
