// The plan checklist Claude keeps: pinned above the composer while the task
// runs, and a collapsed summary in the conversation afterwards.

import { useState } from "react";
import { Icon } from "./icons";
import { planProgress, progressLabel, type PlanStep } from "./plan";

function StatusMark({ status }: { status: PlanStep["status"] }) {
  switch (status) {
    case "done":
      return (
        <span className="plan-mark done" role="img" aria-label="완료">
          <Icon name="check" size={16} />
        </span>
      );
    case "in_progress":
      return (
        <span className="plan-mark doing" role="img" aria-label="진행 중">
          <span className="spinner" />
        </span>
      );
    case "skipped":
      return (
        <span className="plan-mark skipped" role="img" aria-label="건너뜀">
          –
        </span>
      );
    default:
      return <span className="plan-mark pending" role="img" aria-label="대기" />;
  }
}

function PlanList({ steps }: { steps: PlanStep[] }) {
  return (
    <ol className="plan-list">
      {steps.map((step, index) => (
        <li key={index} className={`plan-step ${step.status}`}>
          <StatusMark status={step.status} />
          <span className="plan-text">{step.text}</span>
        </li>
      ))}
    </ol>
  );
}

/** Pinned above the composer while the task runs; the header folds the list. */
export function PlanPinned({ steps }: { steps: PlanStep[] }) {
  const [open, setOpen] = useState(true);
  const progress = planProgress(steps);
  return (
    <section className={`plan-pin ${open ? "open" : ""}`} aria-label="진행 계획">
      <button type="button" className="plan-head" aria-expanded={open} onClick={() => setOpen((value) => !value)}>
        <span className="chev">
          <Icon name="chevron" size={16} />
        </span>
        <span className="plan-title">진행 계획</span>
        <span className="plan-count">{progressLabel(progress)}</span>
        {!open && progress.current && <span className="plan-now">{progress.current}</span>}
        <span
          className="plan-bar"
          role="progressbar"
          aria-valuemin={0}
          aria-valuemax={progress.total}
          aria-valuenow={progress.finished}
          aria-label="진행 계획 진행률"
        >
          <span style={{ transform: `translateX(${(progress.total ? Math.round((progress.finished / progress.total) * 100) : 0) - 100}%)` }} />
        </span>
      </button>
      {open && <PlanList steps={steps} />}
    </section>
  );
}

/** What stays in the conversation after the run: folded, with the final count. */
export function PlanSummary({ steps }: { steps: PlanStep[] }) {
  const progress = planProgress(steps);
  return (
    <details className="plan-summary">
      <summary>
        <span className="chev">
          <Icon name="chevron" size={16} />
        </span>
        <Icon name="list" size={16} />
        <span className="plan-title">진행 계획</span>
        <span className={`plan-count ${progress.complete ? "complete" : ""}`}>
          {progress.complete ? "모두 완료" : `${progressLabel(progress)} 완료`}
        </span>
      </summary>
      <PlanList steps={steps} />
    </details>
  );
}
