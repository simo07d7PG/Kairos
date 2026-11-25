// Lines for what went ahead without the owner: an action a stored rule covered. Questions,
// approvals and reports are messages of the thread (Thread.tsx).

import { actionLabel, describeRule } from "./format";
import { Icon } from "./icons";
import type { Item } from "./timeline";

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
