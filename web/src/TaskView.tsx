import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { AuthError, api, followTask } from "./api";
import { Markdown } from "./Markdown";
import { STATUS_LABEL, TOOL_LABEL, actionLabel, formatCost, reasonLabel, statusTone } from "./format";
import { apply, build, emptyTimeline, type Item, type Timeline } from "./timeline";
import { ACTIVE, RESUMABLE, type TaskSummary } from "./types";

interface Props {
  taskId: string;
  onAuthError: () => void;
  onSummary: (summary: TaskSummary) => void;
  onDeleted: () => void;
}

export function TaskView({ taskId, onAuthError, onSummary, onDeleted }: Props) {
  const [summary, setSummary] = useState<TaskSummary | null>(null);
  const [timeline, setTimeline] = useState<Timeline>(emptyTimeline);
  const [error, setError] = useState<string | null>(null);
  const scroller = useRef<HTMLDivElement>(null);
  const stickToBottom = useRef(true);

  useEffect(() => {
    const controller = new AbortController();
    setSummary(null);
    setTimeline(emptyTimeline);
    setError(null);
    stickToBottom.current = true;
    followTask(
      taskId,
      {
        onSnapshot: (snapshot) => {
          setSummary(snapshot.task);
          setTimeline(build(snapshot.events));
        },
        onEvent: (event) => {
          setTimeline((current) => apply(current, event));
          setSummary((current) => {
            if (!current) return current;
            const next = { ...current };
            if (event.type === "turn_started") next.turns = event.turn;
            if (event.type === "turn_finished") next.cost_usd = event.cost_usd;
            if (event.type === "approval_requested") next.status = "waiting_approval";
            if (event.type === "question_asked") next.status = "waiting_answer";
            if (
              event.type === "approval_resolved" ||
              event.type === "question_answered" ||
              event.type === "resumed"
            )
              next.status = "running";
            if (event.type === "finished") next.status = event.status;
            return next;
          });
        },
      },
      controller.signal,
    ).catch((err: unknown) => {
      if (err instanceof AuthError) onAuthError();
      else setError(err instanceof Error ? err.message : String(err));
    });
    return () => controller.abort();
  }, [taskId, onAuthError]);

  useEffect(() => {
    if (summary) onSummary(summary);
  }, [summary, onSummary]);

  useLayoutEffect(() => {
    const element = scroller.current;
    if (element && stickToBottom.current) element.scrollTop = element.scrollHeight;
  }, [timeline]);

  function onScroll() {
    const element = scroller.current;
    if (element) stickToBottom.current = element.scrollHeight - element.scrollTop - element.clientHeight < 80;
  }

  async function run(action: () => Promise<unknown>) {
    setError(null);
    try {
      await action();
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
      else setError(err instanceof Error ? err.message : String(err));
    }
  }

  async function remove() {
    if (!window.confirm("이 업무와 기록(대화 내용, 백업 파일)을 삭제할까요? 되돌릴 수 없습니다.")) return;
    setError(null);
    try {
      await api.remove(taskId);
      onDeleted();
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
      else setError(err instanceof Error ? err.message : String(err));
    }
  }

  if (!summary) {
    return (
      <div className="task-view loading" aria-busy="true">
        {error ? <p className="banner bad">{error}</p> : <p className="hint">불러오는 중…</p>}
      </div>
    );
  }

  const active = ACTIVE.has(summary.status);
  return (
    <div className="task-view">
      <header className="task-header">
        <div className="task-heading">
          <span className={`chip ${statusTone(summary.status)}`}>{STATUS_LABEL[summary.status]}</span>
          <span className="meta">
            {summary.turns}회 · {formatCost(timeline.costUsd || summary.cost_usd)}
            {summary.ask_every_command ? " · 모든 명령 확인" : ""}
          </span>
          {active && (
            <button type="button" className="danger" onClick={() => void run(() => api.stop(taskId))}>
              중단
            </button>
          )}
          {RESUMABLE.has(summary.status) && (
            <button type="button" className="secondary compact" onClick={() => void run(() => api.resume(taskId))}>
              이어서 진행
            </button>
          )}
          {!active && (
            <button type="button" className="danger" onClick={() => void remove()}>
              삭제
            </button>
          )}
        </div>
        <p className="workdir" title="작업 폴더">
          {summary.workdir}
        </p>
      </header>
      <div className="timeline" ref={scroller} onScroll={onScroll}>
        <div className="bubble user">
          <Markdown text={summary.prompt} />
        </div>
        {timeline.items.map((item, index) => (
          <TimelineItem
            key={index}
            item={item}
            active={active}
            onApprove={(id, approved) => void run(() => api.approve(taskId, id, approved))}
            onAnswer={(id, answer) => void run(() => api.answer(taskId, id, answer))}
          />
        ))}
        {active && summary.status === "running" && (
          <p className="working" aria-live="polite">
            <span className="pulse" aria-hidden="true" /> 작업 중
          </p>
        )}
        {error && (
          <p className="banner bad" role="alert">
            {error}
          </p>
        )}
      </div>
    </div>
  );
}

interface ItemProps {
  item: Item;
  active: boolean;
  onApprove: (id: number, approved: boolean) => void;
  onAnswer: (id: number, answer: string) => void;
}

function TimelineItem({ item, active, onApprove, onAnswer }: ItemProps) {
  switch (item.kind) {
    case "text":
      return item.text.trim() ? (
        <div className="bubble assistant">
          <Markdown text={item.text} />
        </div>
      ) : null;
    case "thinking":
      return item.text.trim() ? (
        <details className="thinking">
          <summary>생각 요약</summary>
          <p>{item.text}</p>
        </details>
      ) : null;
    case "tool":
      return (
        <div className={`tool ${item.ok === null ? "running" : item.ok ? "ok" : "failed"}`}>
          <div className="tool-line">
            <span className="tool-icon" aria-hidden="true">
              {item.ok === null ? "…" : item.ok ? "✓" : "✕"}
            </span>
            <span className="tool-name">{TOOL_LABEL[item.name] ?? item.name}</span>
            <code className="tool-summary">{item.summary}</code>
          </div>
          {item.output && (
            <details>
              <summary>결과</summary>
              <pre>{item.output}</pre>
            </details>
          )}
        </div>
      );
    case "approval":
      return <ApprovalCard item={item} active={active} onApprove={onApprove} />;
    case "question":
      return <QuestionCard item={item} active={active} onAnswer={onAnswer} />;
    case "notice":
      return <p className="notice">{item.text}</p>;
    case "server":
      return (
        <div className="tool ok">
          <div className="tool-line">
            <span className="tool-icon" aria-hidden="true">
              ↗
            </span>
            <span className="tool-name">{item.name}</span>
            <span className="hint">Anthropic 서버에서 실행</span>
          </div>
        </div>
      );
    case "result":
      return <ResultCard item={item} />;
  }
}

function ApprovalCard({
  item,
  active,
  onApprove,
}: {
  item: Extract<Item, { kind: "approval" }>;
  active: boolean;
  onApprove: (id: number, approved: boolean) => void;
}) {
  const waiting = item.approved === null && active;
  return (
    <section className={`card approval ${waiting ? "waiting" : ""}`} aria-label="승인 요청">
      <h2>{waiting ? "승인이 필요합니다" : "승인 요청"}</h2>
      <div className="reasons">
        {item.reasons.map((reason) => (
          <span key={reason} className="chip attention">
            {reasonLabel(reason)}
          </span>
        ))}
      </div>
      <pre className="action">{actionLabel(item.action)}</pre>
      {waiting ? (
        <div className="card-actions">
          <button type="button" className="secondary" onClick={() => onApprove(item.id, false)}>
            거절
          </button>
          <button type="button" className="primary" onClick={() => onApprove(item.id, true)}>
            허용
          </button>
        </div>
      ) : (
        <p className="resolution">
          {item.approved === true ? "허용함" : item.approved === false ? "거절함" : "응답 없이 종료됨"}
        </p>
      )}
    </section>
  );
}

function QuestionCard({
  item,
  active,
  onAnswer,
}: {
  item: Extract<Item, { kind: "question" }>;
  active: boolean;
  onAnswer: (id: number, answer: string) => void;
}) {
  const [answer, setAnswer] = useState("");
  const waiting = !item.answered && active;
  return (
    <section className={`card question ${waiting ? "waiting" : ""}`} aria-label="질문">
      <h2>Kairos의 질문</h2>
      <p>{item.question}</p>
      {waiting ? (
        <form
          className="answer"
          onSubmit={(event) => {
            event.preventDefault();
            onAnswer(item.id, answer);
          }}
        >
          <input
            id={`answer-${item.id}`}
            value={answer}
            onChange={(event) => setAnswer(event.target.value)}
            placeholder="답변을 입력하세요"
            autoFocus
          />
          <button type="button" className="secondary" onClick={() => onAnswer(item.id, "")}>
            건너뛰기
          </button>
          <button type="submit" className="primary" disabled={!answer.trim()}>
            답변
          </button>
        </form>
      ) : (
        <p className="resolution">{item.answer ? `답변: ${item.answer}` : "답변 없이 진행함"}</p>
      )}
    </section>
  );
}

function ResultCard({ item }: { item: Extract<Item, { kind: "result" }> }) {
  const [copied, setCopied] = useState(false);
  async function copy() {
    if (!item.transcript) return;
    try {
      await navigator.clipboard.writeText(item.transcript);
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    } catch {
      setCopied(false);
    }
  }
  return (
    <section className={`card result ${statusTone(item.status)}`} aria-label="결과">
      <h2>{STATUS_LABEL[item.status]}</h2>
      <p>{item.message}</p>
      {item.transcript && (
        <p className="transcript">
          <span>기록</span>
          <code>{item.transcript}</code>
          <button type="button" className="link" onClick={() => void copy()}>
            {copied ? "복사됨" : "경로 복사"}
          </button>
        </p>
      )}
    </section>
  );
}
