// 도우미: the group a `delegate` call shows in the conversation. One row per helper with its
// live state and cost; a row expands to its brief, its steps and its final report.

import { useState } from "react";
import { TOOL_LABEL, formatCost } from "./format";
import { Icon } from "./icons";
import { Markdown } from "./Markdown";
import type { HelperStep, HelperView, Item } from "./timeline";

const END_LABEL: Record<string, string> = {
  completed: "완료",
  failed: "실패",
  stopped: "중단됨",
  budget_exceeded: "예산 도달",
  turn_limit: "반복 한도",
  refused: "거절됨",
};

type Shown = HelperView["state"] | "unfinished";

/** What the row shows for a helper: a helper that never reported on an ended run did not finish. */
function shownState(helper: HelperView, live: boolean): Shown {
  if (!live && (helper.state === "queued" || helper.state === "running")) return "unfinished";
  return helper.state;
}

function stateLabel(state: Shown): string {
  if (state === "queued") return "대기 중";
  if (state === "running") return "작업 중";
  if (state === "unfinished") return "끝나지 않음";
  return END_LABEL[state] ?? state;
}

function stepLine(step: HelperStep): string {
  const name = TOOL_LABEL[step.name] ?? step.name;
  return step.summary ? `${name} · ${step.summary}` : name;
}

/** A report on one line, without the Markdown marks. */
function plain(text: string): string {
  return text
    .replace(/```[\s\S]*?```/g, " ")
    .replace(/^\s*[-*•]\s+/gm, "")
    .replace(/[#*_`>|]/g, "")
    .replace(/\s+/g, " ")
    .trim();
}

/** The line under a helper's title: what it is doing now, or how it ended. */
function currentLine(helper: HelperView, state: Shown): string {
  if (state === "queued") return "빈 자리를 기다리는 중";
  if (state === "running") {
    const current = [...helper.steps].reverse().find((step) => step.ok === null);
    if (current) return stepLine(current);
    return helper.steps.length === 0 ? "생각하는 중" : "다음 단계를 정하는 중";
  }
  if (state === "unfinished") return "업무가 끝나서 보고를 받지 못했습니다";
  const report = plain(helper.report ?? "");
  return report === "" ? stateLabel(state) : report;
}

function StateMark({ state }: { state: Shown }) {
  if (state === "running") return <span className="spinner" aria-hidden="true" />;
  if (state === "queued") return <Icon name="clock" size={14} />;
  if (state === "completed") return <Icon name="check" size={14} />;
  return <Icon name="x" size={14} />;
}

export function DelegateGroup({
  call,
  active,
  waiting,
}: {
  call: Extract<Item, { kind: "tool" }>;
  /** The task is running (as opposed to showing history). */
  active: boolean;
  /** The task waits for the user. */
  waiting: boolean;
}) {
  const live = active && call.ok === null;
  const helpers = call.helpers;
  const states = helpers.map((helper) => shownState(helper, live));
  const running = states.filter((s) => s === "running").length;
  const queued = states.filter((s) => s === "queued").length;
  const working = running + queued;
  const problems = states.filter((s) => s !== "completed" && s !== "running" && s !== "queued").length;
  const total = helpers.reduce((sum, helper) => sum + helper.costUsd, 0);
  const asking = helpers.reduce((sum, helper) => sum + helper.waiting, 0);
  return (
    <section className={`delegate ${live ? "live" : ""}`} aria-label="도우미 작업">
      <header className="delegate-head">
        <span className="delegate-icon">
          <Icon name="users" size={16} />
        </span>
        <strong>{helpers.length > 0 ? `도우미 ${helpers.length}명에게 나눠 맡김` : "도우미에게 나눠 맡기는 중"}</strong>
        <span className="delegate-sum">
          {live && working > 0
            ? `${running}명 작업 중${queued > 0 ? ` · ${queued}명 대기` : ""}${waiting && asking > 0 ? " · 승인 대기" : ""}`
            : problems > 0
              ? `완료 ${helpers.length - problems}명 · 문제 ${problems}명`
              : helpers.length > 0
                ? "모두 완료"
                : ""}
        </span>
        {helpers.length > 0 && <span className="delegate-cost">합계 {formatCost(total)}</span>}
      </header>
      {helpers.length > 0 && (
        <ul className="helper-list">
          {helpers.map((helper, index) => (
            <HelperRow key={helper.id} helper={helper} state={states[index] ?? helper.state} />
          ))}
        </ul>
      )}
    </section>
  );
}

function HelperRow({ helper, state }: { helper: HelperView; state: Shown }) {
  const [open, setOpen] = useState(false);
  const failed = state !== "completed" && state !== "running" && state !== "queued";
  return (
    <li className={`helper ${state} ${open ? "open" : ""}`}>
      <button type="button" className="helper-toggle" aria-expanded={open} onClick={() => setOpen((value) => !value)}>
        <span className="chev">
          <Icon name="chevron" size={14} />
        </span>
        <span className={`helper-mark ${failed ? "bad" : state === "completed" ? "ok" : ""}`}>
          <StateMark state={state} />
        </span>
        <span className="helper-main">
          <span className="helper-title">
            <span className="helper-name">{helper.title}</span>
            <span className={`helper-state ${failed ? "bad" : ""}`}>{stateLabel(state)}</span>
            {helper.waiting > 0 && <span className="chip attention">승인 대기</span>}
          </span>
          <span className="helper-now">{currentLine(helper, state)}</span>
        </span>
        <span className="helper-cost">{helper.costUsd > 0 ? formatCost(helper.costUsd) : ""}</span>
      </button>
      {open && (
        <div className="helper-detail">
          <details className="helper-brief">
            <summary>맡긴 내용</summary>
            <p>{helper.brief}</p>
          </details>
          {helper.steps.length > 0 && (
            <ol className="helper-steps" aria-label="도우미가 한 일">
              {helper.steps.map((step, index) => (
                <li key={index} className={`helper-step ${step.ok === null ? "running" : step.ok ? "ok" : "failed"}`}>
                  <span className="step-state" aria-hidden="true">
                    {step.ok === null ? <span className="spinner small" /> : step.ok ? <Icon name="check" size={12} /> : <Icon name="x" size={12} />}
                  </span>
                  <code>{stepLine(step)}</code>
                  {step.output && step.ok === false && <pre>{step.output}</pre>}
                </li>
              ))}
            </ol>
          )}
          {helper.report !== null && helper.report !== "" && (
            <div className="helper-report">
              <h4>최종 보고</h4>
              <Markdown text={helper.report} />
            </div>
          )}
          <p className="helper-meta">
            {helper.turns > 0 ? `${helper.turns}회 호출 · ` : ""}
            {formatCost(helper.costUsd)}
          </p>
        </div>
      )}
    </li>
  );
}
