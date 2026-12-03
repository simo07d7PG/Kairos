// One job or one old conversation, read from its own log: what it was asked, every step, and
// how it ended. An old conversation (기록) is read-only; a job that is still going is followed
// live and can be stopped. Its questions and approvals are answered in the thread.

import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { AuthError, followTask } from "./api";
import { EraseButton } from "./Erase";
import { formatDateTime } from "./format";
import { Icon } from "./icons";
import { Mark, Seal } from "./Mark";
import { PlanPinned } from "./PlanView";
import { attachmentTarget, type PreviewTarget } from "./previewKind";
import { clock, outcomeLabel, outcomeOf } from "./threadView";
import { ThreadSkeleton } from "./Skeleton";
import { LiveLine, OwnerMessage, ReportBody, RunBody, StopButton, isActive } from "./Thread";
import { apply, build, emptyTimeline, type Item, type Timeline } from "./timeline";
import type { PlanStep, TaskSummary } from "./types";
import { approvalNoun } from "./words";

interface Loaded {
  task: TaskSummary;
  timeline: Timeline;
  plan: PlanStep[];
}

function useRecord(id: string, onAuthError: () => void): { loaded: Loaded | null; error: string | null } {
  const [loaded, setLoaded] = useState<Loaded | null>(null);
  const [error, setError] = useState<string | null>(null);
  const authError = useRef(onAuthError);
  authError.current = onAuthError;
  useEffect(() => {
    setLoaded(null);
    setError(null);
    const controller = new AbortController();
    followTask(
      id,
      {
        onSnapshot: (snapshot) => setLoaded({ task: snapshot.task, timeline: build(snapshot.events), plan: snapshot.plan ?? [] }),
        onEvent: (event) =>
          setLoaded((current) => {
            if (!current) return current;
            if (event.type === "summary") return { ...current, task: event.task };
            const plan = event.type === "plan" ? event.steps : current.plan;
            return { ...current, timeline: apply(current.timeline, event), plan };
          }),
      },
      controller.signal,
    ).catch((failure: unknown) => {
      if (failure instanceof AuthError) authError.current();
      else setError(failure instanceof Error ? failure.message : String(failure));
    });
    return () => controller.abort();
  }, [id]);
  return { loaded, error };
}

/** Splits a log at the owner's messages: each piece is one run. */
function runsOf(items: readonly Item[]): { owner: Extract<Item, { kind: "user" }> | null; items: Item[] }[] {
  const runs: { owner: Extract<Item, { kind: "user" }> | null; items: Item[] }[] = [{ owner: null, items: [] }];
  for (const item of items) {
    if (item.kind === "user" && !item.steered) runs.push({ owner: item, items: [] });
    else runs[runs.length - 1]!.items.push(item);
  }
  return runs;
}

export function Record({
  id,
  dataDir,
  onClose,
  onStop,
  onErase,
  onAuthError,
  onPreview,
  onOpenScreen,
}: {
  id: string;
  dataDir: string | null;
  onClose: () => void;
  onStop: (id: string) => void;
  /** Erases this record with its lines in the thread; 되돌리기 brings it back for a day. */
  onErase: (id: string) => void;
  onAuthError: () => void;
  onPreview: (taskId: string, target: PreviewTarget) => void;
  onOpenScreen: (taskId: string, file: string, all: string[]) => void;
}) {
  const { loaded, error } = useRecord(id, onAuthError);
  const runs = useMemo(() => runsOf(loaded?.timeline.items ?? emptyTimeline.items), [loaded]);

  if (!loaded) {
    return (
      <div className={`k-thread ${error ? "is-loading" : ""}`} aria-busy="true">
        {error ? (
          <p className="k-error">{error}</p>
        ) : (
          <div className="k-thread-col">
            <ThreadSkeleton />
          </div>
        )}
      </div>
    );
  }
  const { task } = loaded;
  const job = task.kind === "job";
  const active = isActive(task.status);
  const preview = (target: PreviewTarget) => onPreview(id, target);
  const screen = (file: string, all: string[]) => onOpenScreen(id, file, all);

  const nodes: ReactNode[] = [];
  runs.forEach((run, index) => {
    const first = index === 0;
    if (first && !job) {
      nodes.push(
        <OwnerMessage
          key="prompt"
          text={task.prompt}
          attachments={task.attachments ?? []}
          at={Date.parse(task.created_at) || null}
          taskId={id}
          onPreview={(item) => preview(attachmentTarget(item.name, item.size, id, dataDir))}
        />,
      );
    }
    if (run.owner) {
      nodes.push(
        <OwnerMessage
          key={`o-${index}`}
          text={run.owner.text}
          attachments={run.owner.attachments}
          at={null}
          taskId={id}
          onPreview={(item) => preview(attachmentTarget(item.name, item.size, id, dataDir))}
        />,
      );
    }
    const live = active && index === runs.length - 1;
    const cards = run.items.filter((item) => item.kind === "approval" || item.kind === "question");
    const results = run.items.filter((item): item is Extract<Item, { kind: "result" }> => item.kind === "result");
    const files = run.items.flatMap((item) => (item.kind === "files" ? item.files : []));
    const steps = run.items.filter((item) => item.kind !== "result" && item.kind !== "approval" && item.kind !== "question" && item.kind !== "files");
    if (steps.length === 0 && cards.length === 0 && results.length === 0 && !live) return;
    nodes.push(
      <article key={`k-${index}`} className="k-turn">
        <Mark size={28} className={`k-turn-mark ${live ? "is-live" : ""}`} />
        <div className="k-turn-body">
          <p className="k-by">Kairos</p>
          <RunBody taskId={id} items={steps} live={live} onPreview={preview} onOpenScreen={screen} />
          {cards.map((item, at) => (
            <CardLine key={`c-${at}`} item={item} active={active} />
          ))}
          {results.map((item, at) => (
            <section key={`r-${at}`} className={`k-card k-report is-${outcomeOf(item.status)}`}>
              <ReportBody status={item.status} message={item.message} report={item.report} files={at === results.length - 1 ? files : []} onPreview={preview} />
            </section>
          ))}
          {live && <LiveLine text={task.status === "queued" ? "차례를 기다려요" : task.status === "running" ? "일하는 중이에요" : "확인을 기다리고 있어요"} waiting={task.status !== "running"} />}
        </div>
      </article>,
    );
  });

  return (
    <div className="k-thread-wrap">
      <div className="k-thread">
        <div className="k-thread-col has-header is-record">
          <div className="k-record-bar">
            <div>
              <p className="k-label">{job ? "맡은 일" : "기록"}</p>
              <p className="k-record-bar-title">{task.title}</p>
              <p className="k-meta num">
                {formatDateTime(task.created_at)} · {active ? (task.status === "queued" ? "차례를 기다려요" : "하는 중") : outcomeLabel(task.status)}
              </p>
            </div>
            <div className="k-record-bar-acts">
              {job && active && <StopButton onStop={() => onStop(id)} />}
              {!active && <EraseButton label="기록 지우기" onErase={() => onErase(id)} />}
              <button type="button" className="k-btn is-small" onClick={onClose}>
                <Icon name="arrowLeft" size={14} />
                대화로 돌아가기
              </button>
            </div>
          </div>
          {job && (
            <div className="k-goal">
              <p>
                <b>할 일</b> {task.prompt}
              </p>
              {task.done_when && (
                <p>
                  <b>끝났다고 볼 때</b> {task.done_when}
                </p>
              )}
              {task.started_at && <p className="k-meta num">{clock(Date.parse(task.started_at))} 시작</p>}
            </div>
          )}
          {active && loaded.plan.length > 0 && <PlanPinned steps={loaded.plan} />}
          {nodes}
          {!job && <p className="k-quiet k-record-end">예전 대화는 읽기만 할 수 있어요. 이어서 하실 말은 대화에 적어 주세요.</p>}
        </div>
      </div>
    </div>
  );
}

function CardLine({ item, active }: { item: Item; active: boolean }) {
  if (item.kind === "approval") {
    const checkpoint = item.reasons.includes("checkpoint");
    const verdict = item.approved === true ? (checkpoint ? "계속" : "허용") : item.approved === false ? (checkpoint ? "그만" : "거절") : active ? "대기" : "종료";
    return (
      <div className="k-ask is-resolved">
        <div className="k-verdict">
          <Seal label={verdict} muted={item.approved !== true} />
          <span>
            {checkpoint ? item.action : approvalNoun(item)}
            {item.approved === null && active ? " · 대화에서 답해 주세요" : ""}
          </span>
        </div>
      </div>
    );
  }
  if (item.kind === "question") {
    return (
      <div className="k-ask is-resolved">
        <p className="k-ask-q">{item.question}</p>
        <div className="k-verdict">
          <Seal label={item.answer ? "결정" : item.answered ? "넘김" : active ? "대기" : "종료"} muted={!item.answer} />
          <span>{item.answer ? `답하셨어요: ${item.answer}` : item.answered ? "답하지 않고 넘어갔어요" : active ? "대화에서 답해 주세요" : "답을 받기 전에 끝났어요"}</span>
        </div>
      </div>
    );
  }
  return null;
}
