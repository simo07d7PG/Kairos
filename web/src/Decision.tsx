// A decision card: an act that waits for his yes, drawn from the exact call the record keeps
// (the command, or every field a connected service would get), never a summary of it. What
// the act does to the world is said plainly, and once decided the card folds to one line with
// where the act went: run once, failed, expired, or unknown after a crash.

import { useState } from "react";
import { CardHead } from "./Cards";
import { actionLabel, describeRule } from "./format";
import { Icon } from "./icons";
import { Seal } from "./Mark";
import { clock, dayLabel, type DecisionState, type Message, type Resolution } from "./threadView";
import type { Remember } from "./types";
import { approvalNoun, approvalSentences } from "./words";

type Approval = Extract<Message, { kind: "approval" }>;

/** What the act does to the world, in his words. */
const EFFECT_WORDS: Record<string, string> = {
  outward: "컴퓨터 밖으로 나가는 일. 하고 나면 되돌릴 수 없음.",
  irreversible: "되돌릴 수 없는 일.",
  unchecked: "이 명령이 하는 일은 되돌리기 불가.",
  own: "Kairos의 기억이나 약속으로 남음.",
  reversible: "되돌릴 수 있는 일.",
};

/** Where a tool's own effect is better said than its class's general line. */
const TOOL_EFFECT_WORDS: Record<string, string> = {
  set_address: "앱 설정이 바뀜. 대화에 남는 줄에서 언제든 되돌리기 가능.",
  erase_history: "지운 대화는 하루 동안 설정 › 지난 기록에서 되살리기 가능. 그 뒤에는 영구 삭제. 기억, 배운 방법, 일지, 쓴 돈 기록은 유지.",
};

/** Names of fields a connected service gets, where the usual ones have a Korean name. */
const FIELD_NAMES: Record<string, string> = {
  to: "받는 사람",
  cc: "참조",
  bcc: "숨은 참조",
  subject: "제목",
  body: "본문",
  text: "내용",
  message: "내용",
  attachments: "첨부",
  url: "주소",
  title: "제목",
  summary: "제목",
  description: "설명",
  location: "장소",
  startTime: "시작",
  endTime: "끝",
  start: "시작",
  end: "끝",
  attendees: "참석자",
  attendeeEmails: "참석자",
  htmlBody: "본문(HTML)",
};

/** The exact call: a command as it will run, or a connected tool with every field it gets. */
export function CallPreview({ tool, input, action, asked = false }: { tool: string | null; input: unknown; action: string; asked?: boolean }) {
  if ((tool === "shell" || tool === "bash") && input && typeof input === "object" && "command" in input) {
    const command = String((input as { command: unknown }).command);
    const noun = asked ? "요청한 명령" : "실행할 명령";
    return (
      <div className="k-call">
        <p className="k-call-head">{tool === "bash" ? `${noun} (WSL bash)` : noun}</p>
        <pre className="k-raw" aria-label="실제로 실행할 명령">
          {command}
        </pre>
      </div>
    );
  }
  if (tool === "declare" && input && typeof input === "object") {
    const what = String((input as { what?: unknown }).what ?? "");
    return (
      <div className="k-call">
        <p className="k-call-head">화면에서 할 일</p>
        <p className="k-call-text">{what}</p>
      </div>
    );
  }
  if (tool === "computer" && input && typeof input === "object" && "target" in input) {
    const call = input as { action?: unknown; target?: { name?: unknown; control?: unknown } | null; window?: unknown };
    const name = typeof call.target?.name === "string" && call.target.name.trim() ? call.target.name : null;
    return (
      <div className="k-call">
        <p className="k-call-head">화면에서 누를 것</p>
        <dl className="k-call-fields">
          <div className="k-call-field">
            <dt>창</dt>
            <dd>
              <span className="k-call-text">{String(call.window ?? "") || "알 수 없음"}</span>
            </dd>
          </div>
          <div className="k-call-field">
            <dt>대상</dt>
            <dd>
              <span className="k-call-text">{name ? `‘${name}’ ${call.target?.control === "Button" ? "단추" : ""}` : "이름을 읽을 수 없는 곳 (Enter나 이름 없는 단추)"}</span>
            </dd>
          </div>
          <div className="k-call-field">
            <dt>동작</dt>
            <dd>
              <code>{String(call.action ?? "")}</code>
            </dd>
          </div>
        </dl>
      </div>
    );
  }
  if (tool === "erase_history" && input && typeof input === "object") {
    const summary = String((input as { summary?: unknown }).summary ?? "");
    return (
      <div className="k-call">
        <p className="k-call-head">{asked ? "지우기로 한 것" : "지울 것"}</p>
        <p className="k-call-text">{summary || actionLabel(action)}</p>
      </div>
    );
  }
  if (tool === "set_address" && input && typeof input === "object") {
    const name = String((input as { name?: unknown }).name ?? "");
    return (
      <div className="k-call">
        <p className="k-call-head">앞으로 부를 말</p>
        <p className="k-call-text">{name}</p>
      </div>
    );
  }
  if (tool?.startsWith("mcp__") && input && typeof input === "object") {
    const [, server = "", name = ""] = tool.split("__");
    const fields = Object.entries(input as Record<string, unknown>);
    return (
      <div className="k-call">
        <p className="k-call-head">
          연결된 서비스 <b>{server}</b> › <b>{name}</b>
        </p>
        {fields.length > 0 ? (
          <dl className="k-call-fields">
            {fields.map(([key, value]) => (
              <div key={key} className="k-call-field">
                <dt>{FIELD_NAMES[key] ?? key}</dt>
                <dd>{typeof value === "string" ? <span className="k-call-text">{value}</span> : <pre className="k-raw">{JSON.stringify(value, null, 2)}</pre>}</dd>
              </div>
            ))}
          </dl>
        ) : (
          <p className="k-quiet">보내는 내용 없음.</p>
        )}
      </div>
    );
  }
  return (
    <pre className="k-raw" aria-label="실제로 할 일">
      {actionLabel(action)}
    </pre>
  );
}

/** Where an answered act went. */
function fate(resolved: Resolution | null, decision: DecisionState | null, checkpoint: boolean): string {
  if (checkpoint) {
    return resolved?.approved === true ? "계속하기로 함" : resolved?.approved === false ? "그만하기로 함" : "답 받기 전에 끝남";
  }
  const allowed = resolved?.by === "typed" ? "‘응’으로 허용" : "허용";
  switch (decision?.state) {
    case "executing":
      return `${allowed} · 지금 진행 중`;
    case "done":
      return `${allowed} · 한 번 실행함`;
    case "failed":
      return `${allowed} · 실행했지만 안 됨`;
    case "expired":
      return "72시간 안에 답이 없어 실행 안 함";
    case "unknown":
      return "실행 중 앱이 꺼짐 · 완료 여부 확인 필요";
    case "superseded":
      return "일이 끝나 실행 안 함";
    default:
      break;
  }
  if (resolved?.approved === true) {
    const how = resolved.by === "typed" ? "‘응’으로 허용함" : "허용함";
    if (resolved.grant) return `${how} · 이런 일은 앞으로 30일 동안 묻지 않음`;
    if (resolved.remember === "task") return `${how} · 이 일에서는 다시 묻지 않음`;
    return how;
  }
  if (resolved?.approved === false) return "거절함";
  return "답 받기 전에 끝남";
}

function sealOf(resolved: Resolution | null, decision: DecisionState | null, checkpoint: boolean): { label: string; muted: boolean } {
  if (checkpoint) return resolved?.approved === true ? { label: "계속", muted: false } : { label: resolved?.approved === false ? "그만" : "종료", muted: true };
  if (decision?.state === "failed" || decision?.state === "unknown") return { label: "확인", muted: true };
  if (decision?.state === "expired" || decision?.state === "superseded") return { label: "종료", muted: true };
  if (resolved?.approved === true) return { label: "허용", muted: false };
  return { label: resolved?.approved === false ? "거절" : "종료", muted: true };
}

export function DecisionCard({
  message,
  anchor,
  waiting,
  typed,
  jobTitle,
  onAnswer,
}: {
  message: Approval;
  anchor: string;
  waiting: boolean;
  /** He may answer with a short yes in the thread. */
  typed: boolean;
  /** The job that asks; none for the desk's own. */
  jobTitle: string | null;
  onAnswer: (approved: boolean, choice?: { grant?: boolean; remember?: Remember }) => void;
}) {
  const [more, setMore] = useState(false);
  const [details, setDetails] = useState(false);
  const checkpoint = message.reasons.includes("checkpoint");
  const label = checkpoint ? null : `D-${message.id}`;
  if (!waiting) {
    const seal = sealOf(message.resolved, message.decision, checkpoint);
    const result = message.decision?.result ?? null;
    const at = message.decision?.at || message.resolved?.at || 0;
    return (
      <div id={anchor} className="k-ask is-resolved">
        <div className="k-verdict">
          <Seal label={seal.label} muted={seal.muted} />
          <span>
            {checkpoint ? message.action : approvalNoun(message)} · {fate(message.resolved, message.decision, checkpoint)}
            {at > 0 ? ` (${clock(at)})` : ""}
          </span>
          {!checkpoint && (
            <button type="button" className="k-link" aria-expanded={details} onClick={() => setDetails((value) => !value)}>
              {details ? "접기" : "자세히"}
            </button>
          )}
        </div>
        {details && (
          <>
            <CallPreview tool={message.tool} input={message.input} action={message.action} asked />
            {result && (
              <>
                <p className="k-call-head">한 결과</p>
                <pre className="k-raw">{result}</pre>
              </>
            )}
          </>
        )}
      </div>
    );
  }
  if (checkpoint) {
    return (
      <div id={anchor} className="k-card k-ask is-turn" role="group" aria-label="계속할지 확인">
        <CardHead chip="확인 필요" tone="turn" title="계속 진행?" sub={jobTitle} at={message.at} />
        <p className="k-ask-text">{message.action}</p>
        <div className="k-acts">
          <button type="button" className="k-btn is-primary" onClick={() => onAnswer(true)}>
            계속하기
          </button>
          <button type="button" className="k-btn" onClick={() => onAnswer(false)}>
            그만하기
          </button>
        </div>
        {typed && (
          <p className="k-decision-note">
            <b>‘응’이라고 써도 계속 진행.</b>
          </p>
        )}
      </div>
    );
  }
  const offer = message.offer;
  const described = offer ? describeRule(offer.rule) : null;
  const effect = (message.tool ? TOOL_EFFECT_WORDS[message.tool] : undefined) ?? (message.effect ? EFFECT_WORDS[message.effect] : null);
  return (
    <div id={anchor} className={`k-card k-ask is-turn is-decision ${message.effect ? `is-${message.effect}` : ""}`} role="group" aria-label="허락 요청">
      <CardHead
        chip="확인 필요"
        tone="turn"
        title={approvalNoun(message)}
        sub={[label, jobTitle].filter(Boolean).join(" · ")}
        at={message.at}
      />
      <p className="k-ask-text">{approvalSentences(message).join(". ")}.</p>
      {effect && (
        <p className="k-effect">
          <Icon name={message.effect === "reversible" || message.effect === "own" ? "check" : "shield"} size={16} />
          {effect}
        </p>
      )}
      <CallPreview tool={message.tool} input={message.input} action={message.action} />
      <div className="k-acts">
        <button type="button" className="k-btn is-primary" onClick={() => onAnswer(true)}>
          허용
        </button>
        <button type="button" className="k-btn" onClick={() => onAnswer(false)}>
          거절
        </button>
        {offer && described && (
          <button type="button" className="k-link" aria-expanded={more} onClick={() => setMore((value) => !value)}>
            다른 선택
          </button>
        )}
      </div>
      {more && offer && described && (
        <div className="k-more" role="group" aria-label="다른 선택">
          {message.grantable ? (
            <button type="button" className="k-btn is-quiet" onClick={() => onAnswer(true, { grant: true })}>
              이런 건 앞으로 묻지 말고 허용 (30일)
            </button>
          ) : (
            <button type="button" className="k-btn is-quiet" onClick={() => onAnswer(true, { remember: "task" })}>
              이 일에서는 묻지 않고 허용
            </button>
          )}
          <p className="k-more-note">
            {message.grantable ? "앞으로 묻지 않는 범위" : "이 일 동안 묻지 않는 범위"}: {described.kind} <code>{described.what}</code>. {described.limits}
            {message.grantable && " 웹 페이지나 문서를 읽은 뒤에는 이 허락이 있어도 다시 물어봄. 설정의 권한에서 언제든 거두기 가능."}
          </p>
        </div>
      )}
      {(typed || message.expiresAt) && (
        <p className="k-decision-note">
          {typed && <b>‘응’이라고 써도 허용됨. </b>}
          {message.expiresAt ? `${dayLabel(message.expiresAt)} ${clock(message.expiresAt)}까지 답이 없으면 실행 안 함.` : ""}
        </p>
      )}
    </div>
  );
}
