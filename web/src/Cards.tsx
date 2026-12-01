// The frame every card in the thread shares, and lines for what went ahead without the owner:
// an action a stored rule covered. Questions, approvals and reports are messages of the thread
// (Thread.tsx).

import type { ReactNode } from "react";
import { actionLabel, describeRule } from "./format";
import { Icon, type IconName } from "./icons";
import { clock } from "./threadView";
import type { Item } from "./timeline";

/** What a card's chip says about it: done, his turn, failed, Kairos at work, or plain. */
export type Tone = "ok" | "turn" | "bad" | "brand" | "neutral";

/** A card's head: a small role chip, a title, quieter words after it, and the time on the right. */
export function CardHead({
  chip,
  tone = "neutral",
  icon,
  lead,
  title,
  sub,
  at,
}: {
  chip: string;
  tone?: Tone;
  icon?: IconName;
  /** Inside the chip, before its words (a live pulse). */
  lead?: ReactNode;
  title?: ReactNode;
  sub?: ReactNode;
  at?: number | null;
}) {
  return (
    <p className="k-card-head">
      <span className={`k-chip is-${tone}`}>
        {lead}
        {icon && <Icon name={icon} size={13} />}
        {chip}
      </span>
      {title && <span className="k-card-title">{title}</span>}
      {sub && <span className="k-card-sub">{sub}</span>}
      {at ? <time className="num">{clock(at)}</time> : null}
    </p>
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
      <span className="chip" title={described.limits}>
        {item.scope === "task" ? "이 일" : "저장된 규칙"} · {described.what}
      </span>
    </div>
  );
}
