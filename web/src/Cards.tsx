// The frame every card in the thread shares, and lines for what went ahead without the owner:
// an action a stored rule covered. Questions, approvals and reports are messages of the thread
// (Thread.tsx).

import type { ReactNode } from "react";
import { actionLabel, describeRule } from "./format";
import { Icon } from "./icons";
import { clock } from "./threadView";
import type { Item } from "./timeline";

/** What a card's role word says about it: done, his turn, failed, Kairos at work, or plain.
 *  Only his turn (a small dot) and failure (red) show; the rest read as plain words. */
export type Tone = "ok" | "turn" | "bad" | "brand" | "neutral";

/** A card's head: the title on its own line, then one quiet line with the role word (his turn
 *  adds a small dot), the words that place it, and the time. */
export function CardHead({
  chip,
  tone = "neutral",
  title,
  sub,
  at,
}: {
  chip: string;
  tone?: Tone;
  title?: ReactNode;
  sub?: ReactNode;
  at?: number | null;
}) {
  return (
    <div className="k-card-head">
      {title && <p className="k-card-title">{title}</p>}
      <p className="k-card-meta">
        <span className={`k-chip is-${tone}`}>{chip}</span>
        {sub && <span className="k-card-sub">{sub}</span>}
        {at ? <time className="num">{clock(at)}</time> : null}
      </p>
    </div>
  );
}

/** An action that went ahead without asking because a rule covers it. */
export function AutoApprovedLine({ item }: { item: Extract<Item, { kind: "auto" }> }) {
  const described = describeRule(item.rule);
  return (
    <div className="auto-line" role="note">
      <Icon name="shield" size={16} />
      <span className="auto-text">
        <strong>규칙으로 자동 허용</strong>
        <span className="auto-action">{actionLabel(item.action)}</span>
      </span>
      <span className="chip" title={described.limits}>
        {item.scope === "task" ? "이 일" : "저장된 규칙"} · {described.what}
      </span>
    </div>
  );
}
