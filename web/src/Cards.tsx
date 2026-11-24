import { useEffect, useRef, useState } from "react";
import { STATUS_LABEL, actionLabel, describeRule, reasonLabel, statusTone } from "./format";
import { Icon } from "./icons";
import type { Item } from "./timeline";
import type { Remember } from "./types";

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
  onApprove: (id: number, approved: boolean, remember?: Remember) => void;
}) {
  const waiting = item.approved === null && active;
  const ref = useReveal(waiting);
  /** Showing exactly what a stored rule would allow, before the user confirms it. */
  const [confirming, setConfirming] = useState(false);
  const offer = item.offer;
  const described = offer ? describeRule(offer.rule) : null;
  return (
    <section ref={ref} className={`card approval ${waiting ? "waiting" : ""}`} aria-label="승인 요청" role={waiting ? "alert" : undefined}>
      <h2>{waiting ? "승인이 필요합니다" : "승인 요청"}</h2>
      {item.helper && (
        <p className="asker">
          <Icon name="users" size={14} />
          <span>
            도우미 {item.helper.id} · <strong>{item.helper.title}</strong>
          </span>
        </p>
      )}
      <div className="reasons">
        {item.reasons.map((reason) => (
          <span key={reason} className="chip attention">
            {reasonLabel(reason)}
          </span>
        ))}
      </div>
      <pre className="action">{actionLabel(item.action)}</pre>
      {waiting && confirming && offer && described ? (
        <div className="rule-confirm" role="group" aria-label="항상 허용 규칙 확인">
          <p className="rule-confirm-title">다음을 앞으로 묻지 않고 허용합니다</p>
          <dl className="rule-facts">
            <dt>{described.kind}</dt>
            <dd>
              <code>{described.what}</code>
            </dd>
          </dl>
          <p className="hint">{described.limits}</p>
          <p className="hint">나중에 설정의 &lsquo;승인 규칙&rsquo;에서 지울 수 있습니다.</p>
          <div className="card-actions">
            <button type="button" className="secondary" onClick={() => setConfirming(false)}>
              취소
            </button>
            <button type="button" className="primary" onClick={() => onApprove(item.id, true, "always")}>
              허용하고 규칙 만들기
            </button>
          </div>
        </div>
      ) : waiting ? (
        <>
          {offer && described && (
            <p className="offer-line">
              <Icon name="shield" size={14} />
              <span>
                같은 종류: {described.kind} <code>{described.what}</code>
              </span>
            </p>
          )}
          <div className="card-actions wrap">
            <button type="button" className="secondary" onClick={() => onApprove(item.id, false)}>
              거절
            </button>
            {offer && (
              <button
                type="button"
                className="secondary"
                onClick={() => onApprove(item.id, true, "task")}
                title="이 대화가 끝날 때까지 같은 종류의 동작은 묻지 않습니다"
              >
                이 대화에서 계속 허용
              </button>
            )}
            {offer?.always && (
              <button type="button" className="secondary" onClick={() => setConfirming(true)}>
                항상 허용…
              </button>
            )}
            <button type="button" className="primary" onClick={() => onApprove(item.id, true)}>
              허용
            </button>
          </div>
        </>
      ) : (
        <p className="resolution">
          {item.approved === true
            ? `허용함${item.remember === "task" ? " · 이 대화에서 계속 허용" : item.remember === "always" ? " · 규칙으로 저장함" : ""}`
            : item.approved === false
              ? "거절함"
              : "응답 없이 종료됨"}
        </p>
      )}
    </section>
  );
}

/** An action that went ahead without asking because a rule covers it. */
export function AutoApprovedLine({ item }: { item: Extract<Item, { kind: "auto" }> }) {
  const described = describeRule(item.rule);
  return (
    <div className="auto-line" role="note">
      <Icon name="shield" size={14} />
      <span className="auto-text">
        <strong>규칙으로 자동 허용</strong>
        <span className="auto-action">{actionLabel(item.action)}</span>
      </span>
      <span className="chip" title={describeRule(item.rule).limits}>
        {item.scope === "task" ? "이 대화" : "저장된 규칙"} · {described.what}
      </span>
    </div>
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
