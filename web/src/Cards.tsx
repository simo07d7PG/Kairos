import { useEffect, useRef, useState } from "react";
import { isRemote } from "./api";
import { ChangeActions } from "./ChangeActions";
import {
  MISMATCH_LABEL,
  STATUS_LABEL,
  TAMPER_KIND_LABEL,
  actionLabel,
  describeRule,
  reasonLabel,
  statusTone,
} from "./format";
import { Icon } from "./icons";
import type { Item } from "./timeline";
import type { Remember, ReportView } from "./types";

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
  // A paired phone can allow or refuse once; rules and allowances for a whole conversation are made at the PC.
  const offer = isRemote() ? null : item.offer;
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
          {item.via
            ? item.approved === true
              ? `휴대폰에서 허용 · ${item.via}`
              : item.approved === false
                ? `휴대폰에서 거절 · ${item.via}`
                : "응답 없이 종료됨"
            : item.approved === true
              ? `허용함${item.remember === "task" ? " · 이 대화에서 계속 허용" : item.remember === "always" ? " · 규칙으로 저장함" : ""}`
              : item.approved === false
                ? "거절함"
                : "응답 없이 종료됨"}
        </p>
      )}
    </section>
  );
}

const TAMPER_EFFECT: Record<string, string> = {
  rules: "바뀐 규칙은 적용하지 않고, 해당 동작은 다시 승인을 받습니다.",
  schedules: "바뀐 예약 파일은 확인할 때까지 실행하지 않습니다.",
  watchers: "바뀐 감시 파일은 확인할 때까지 실행하지 않습니다.",
  config: "설정 파일은 다시 시작할 때 적용됩니다. 그 전에 내용을 확인하세요.",
  skills: "바뀐 스킬은 확인할 때까지 읽지 않습니다.",
  memory: "바뀐 기억 파일은 확인할 때까지 읽지 않습니다.",
};

/** A protected file changed during a run without Kairos or the user writing it. */
export function TamperCard({
  item,
  active,
}: {
  item: Extract<Item, { kind: "tamper" }>;
  active: boolean;
}) {
  const [outcome, setOutcome] = useState<"kept" | "restored" | null>(item.outcome);
  const resolved = outcome ?? item.outcome;
  const label = TAMPER_KIND_LABEL[item.fileKind] ?? "보호된 파일";
  const ref = useReveal(resolved === null && active);
  return (
    <section ref={ref} className={`card tamper ${resolved === null ? "open" : ""}`} aria-label="보호된 파일이 바뀜" role={resolved === null ? "alert" : undefined}>
      <h2>
        <Icon name="shield" size={16} /> 보호된 파일이 바뀌었습니다
      </h2>
      <p>
        방금 실행한 명령이 <strong>{label}</strong>을(를) Kairos를 거치지 않고 바꿨습니다. {TAMPER_EFFECT[item.fileKind] ?? ""}
      </p>
      {item.files.length > 0 && (
        <div className="reasons">
          {item.files.slice(0, 8).map((file) => (
            <span key={file} className="chip attention">
              {file}
            </span>
          ))}
          {item.files.length > 8 && <span className="chip">외 {item.files.length - 8}개</span>}
        </div>
      )}
      {resolved === null ? (
        <ChangeActions id={item.id} canRestore={item.canRestore} onResolved={setOutcome} />
      ) : (
        <p className="resolution">
          {resolved === "restored" ? "이전 내용으로 되돌렸습니다" : "변경을 그대로 두기로 했습니다"}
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
            autoFocus={!window.matchMedia("(pointer: coarse)").matches}
          />
          <button type="button" className="secondary" onClick={() => onAnswer(item.id, "")}>
            건너뛰기
          </button>
          <button type="submit" className="primary" disabled={!answer.trim()}>
            답변
          </button>
        </form>
      ) : (
        <p className="resolution">
          {item.via ? `휴대폰에서 답함 · ${item.via}: ` : ""}
          {item.answer ? (item.via ? item.answer : `답변: ${item.answer}`) : "답변 없이 진행함"}
        </p>
      )}
    </section>
  );
}

/** The run's own account of its work, as it wrote it: what it did, what it saw, what it did not check. */
function WorkReport({ report }: { report: ReportView }) {
  const lists: [string, string[]][] = [
    ["확인한 것", report.evidence],
    ["확인 못 한 것", report.not_verified],
    ["남은 일", report.pending],
    ["바꾼 파일", report.files],
  ];
  return (
    <div className="work-report">
      <p className="work-did">{report.did}</p>
      {lists.map(
        ([title, items]) =>
          items.length > 0 && (
            <section key={title}>
              <h4>{title}</h4>
              <ul>
                {items.map((entry, index) => (
                  <li key={index}>{entry}</li>
                ))}
              </ul>
            </section>
          ),
      )}
      {report.mismatches.length > 0 && (
        <section className="work-mismatch">
          <h4>보고와 맞지 않는 점</h4>
          <ul>
            {report.mismatches.map((mismatch, index) => (
              <li key={index}>
                {MISMATCH_LABEL[mismatch.kind] ?? mismatch.kind}: {mismatch.detail}
              </li>
            ))}
          </ul>
        </section>
      )}
    </div>
  );
}

/** The end of a run: a quiet line, or a visible banner when it did not simply finish. */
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
  // A run that is not plainly done says so in words, not only in a colour.
  const prominent = tone === "bad" || tone === "attention";
  return (
    <div className={`result-block ${tone}`}>
      <div className={`result-line ${tone} ${prominent ? "prominent" : ""}`} role={tone === "bad" ? "alert" : undefined}>
        <span className="result-text">
          {prominent && <strong>{STATUS_LABEL[item.status]}</strong>}
          {prominent ? " · " : ""}
          {item.message}
        </span>
        {item.transcript && !isRemote() && (
          <button type="button" className="link" onClick={() => void copy()} title={item.transcript}>
            {copied ? "복사됨" : "기록 경로 복사"}
          </button>
        )}
      </div>
      {item.report && <WorkReport report={item.report} />}
    </div>
  );
}
