import { useEffect, useRef, useState } from "react";
import { STATUS_LABEL, actionLabel, reasonLabel, statusTone } from "./format";
import type { Item } from "./timeline";

/** Brings a card that needs the user's answer into view when it appears. */
function useReveal(waiting: boolean) {
  const ref = useRef<HTMLElement>(null);
  useEffect(() => {
    if (waiting) ref.current?.scrollIntoView({ block: "nearest" });
  }, [waiting]);
  return ref;
}

export function ApprovalCard({
  item,
  active,
  onApprove,
}: {
  item: Extract<Item, { kind: "approval" }>;
  active: boolean;
  onApprove: (id: number, approved: boolean) => void;
}) {
  const waiting = item.approved === null && active;
  const ref = useReveal(waiting);
  return (
    <section ref={ref} className={`card approval ${waiting ? "waiting" : ""}`} aria-label="승인 요청" role={waiting ? "alert" : undefined}>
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

export function QuestionCard({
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
  const ref = useReveal(waiting);
  return (
    <section ref={ref} className={`card question ${waiting ? "waiting" : ""}`} aria-label="질문" role={waiting ? "alert" : undefined}>
      <h2>{waiting ? "답변이 필요합니다" : "Kairos의 질문"}</h2>
      <p className="question-text">{item.question}</p>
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
            aria-label="답변"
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

/** The end of a run: a quiet line, or a visible banner when something went wrong. */
export function ResultLine({ item }: { item: Extract<Item, { kind: "result" }> }) {
  const [copied, setCopied] = useState(false);
  const tone = statusTone(item.status);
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
  const prominent = tone === "bad";
  return (
    <div className={`result-line ${tone} ${prominent ? "prominent" : ""}`} role={prominent ? "alert" : undefined}>
      <span className="result-text">
        {prominent && <strong>{STATUS_LABEL[item.status]}</strong>}
        {prominent ? " · " : ""}
        {item.message}
      </span>
      {item.transcript && (
        <button type="button" className="link" onClick={() => void copy()} title={item.transcript}>
          {copied ? "복사됨" : "기록 경로 복사"}
        </button>
      )}
    </div>
  );
}
