import { useState } from "react";
import { TOOL_LABEL } from "./format";
import { Icon, type IconName } from "./icons";
import { editorPath } from "./previewKind";
import { ScreenStrip, ScreenThumb } from "./Screens";
import { liveLabel, stepCategory, summarizeSteps, type Step } from "./timeline";

const CATEGORY_ICON: Record<string, IconName> = {
  명령: "terminal",
  "파일 수정": "pencil",
  "파일 읽기": "file",
  "화면 조작": "monitor",
  "연결 도구": "plug",
  기억: "book",
  스킬: "book",
  "웹 검색": "globe",
  "웹 페이지 읽기": "globe",
};

function stepIcon(step: Step): IconName {
  if (step.kind === "thinking") return "spark";
  return CATEGORY_ICON[stepCategory(step) ?? ""] ?? "sliders";
}

/** Consecutive steps folded into one row that expands to show each of them. */
export function StepGroup({
  taskId,
  steps,
  running,
  active,
  waiting,
  onOpenScreen,
  onPreviewPath,
}: {
  taskId: string;
  onOpenScreen: (file: string) => void;
  /** Opens a file the step touched in the preview panel. */
  onPreviewPath: (path: string) => void;
  steps: Step[];
  running: boolean;
  /** The task is still running (as opposed to merely showing history). */
  active: boolean;
  /** The task waits for the user; the running step is blocked on that. */
  waiting: boolean;
}) {
  const [open, setOpen] = useState(false);
  const live = running && active;
  const failed = steps.some((step) => step.kind === "tool" && step.ok === false);
  const screens = steps.flatMap((step) => (step.kind === "tool" ? step.screens : []));
  const label = live ? (waiting ? "사용자 응답을 기다리는 중" : liveLabel(steps)) : summarizeSteps(steps);
  return (
    <div className={`step-group ${live ? "live" : ""} ${open ? "open" : ""}`}>
      <button
        type="button"
        className="step-toggle"
        aria-expanded={open}
        onClick={() => setOpen((value) => !value)}
      >
        <span className="chev">
          <Icon name="chevron" size={14} />
        </span>
        {live ? <span className={`spinner ${waiting ? "paused" : ""}`} aria-hidden="true" /> : null}
        <span className="step-label">{label}</span>
        {live && <span className="step-count">{summarizeSteps(steps)}</span>}
        {!live && failed && <span className="step-flag">일부 실패</span>}
      </button>
      {!open && <ScreenStrip taskId={taskId} files={screens} onOpen={onOpenScreen} />}
      {open && (
        <ol className="step-list">
          {steps.map((step, index) => (
            <li key={index}>
              <StepRow taskId={taskId} step={step} onOpenScreen={onOpenScreen} onPreviewPath={onPreviewPath} />
            </li>
          ))}
        </ol>
      )}
    </div>
  );
}

/** Every step of a run as a plain list, for the thread's "어떻게 했는지". */
export function StepList({
  taskId,
  steps,
  onOpenScreen,
  onPreviewPath,
}: {
  taskId: string;
  steps: Step[];
  onOpenScreen: (file: string) => void;
  onPreviewPath: (path: string) => void;
}) {
  return (
    <ol className="step-list">
      {steps.map((step, index) => (
        <li key={index}>
          <StepRow taskId={taskId} step={step} onOpenScreen={onOpenScreen} onPreviewPath={onPreviewPath} />
        </li>
      ))}
    </ol>
  );
}

function StepRow({
  taskId,
  step,
  onOpenScreen,
  onPreviewPath,
}: {
  taskId: string;
  step: Step;
  onOpenScreen: (file: string) => void;
  onPreviewPath: (path: string) => void;
}) {
  if (step.kind === "thinking") {
    return (
      <details className="step">
        <summary>
          <span className="step-icon">
            <Icon name="spark" size={14} />
          </span>
          <span className="step-name">생각 요약</span>
        </summary>
        <p className="thought">{step.text}</p>
      </details>
    );
  }
  if (step.kind === "server") {
    return (
      <div className="step">
        <div className="step-line">
          <span className="step-icon">
            <Icon name={stepIcon(step)} size={14} />
          </span>
          <span className="step-name">{step.name}</span>
          <span className="step-summary muted">Anthropic 서버에서 실행</span>
        </div>
      </div>
    );
  }
  const state = step.ok === null ? "running" : step.ok ? "ok" : "failed";
  const file = step.name === "str_replace_based_edit_tool" ? editorPath(step.summary) : null;
  const line = (
    <>
      <span className="step-icon">
        <Icon name={stepIcon(step)} size={14} />
      </span>
      <span className="step-name">{TOOL_LABEL[step.name] ?? step.name}</span>
      {file ? (
        <span className="step-summary">
          <span className="step-verb">{file.verb}</span>
          <button
            type="button"
            className="path-chip"
            title="미리 보기"
            onClick={(event) => {
              event.preventDefault();
              onPreviewPath(file.path);
            }}
          >
            {file.path}
          </button>
        </span>
      ) : (
        <code className="step-summary">{step.summary}</code>
      )}
      <span className={`step-state ${state}`} role="img" aria-label={state === "ok" ? "성공" : state === "failed" ? "실패" : "실행 중"}>
        {state === "ok" ? <Icon name="check" size={13} /> : state === "failed" ? <Icon name="x" size={13} /> : <span className="spinner small" aria-hidden="true" />}
      </span>
    </>
  );
  const shots = step.screens.length > 0 && (
    <div className="step-shots">
      {step.screens.map((name) => (
        <ScreenThumb key={name} taskId={taskId} file={name} onOpen={onOpenScreen} />
      ))}
    </div>
  );
  const hasOutput = step.output !== "" && !(step.screens.length > 0 && step.output === "[image]");
  return hasOutput ? (
    <details className={`step ${state}`}>
      <summary>{line}</summary>
      {shots}
      <pre>{step.output}</pre>
    </details>
  ) : (
    <div className={`step ${state}`}>
      <div className="step-line">{line}</div>
      {shots}
    </div>
  );
}
