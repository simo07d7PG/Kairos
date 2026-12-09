// 되돌리기 on a report: the changes it recorded (moves, copies, folders, held files, edits) go
// back, newest first, and the result says honestly what could not: a file changed since, a
// place taken again, and what nothing can take back (commands, screen actions, what was sent).

import { useEffect, useState } from "react";
import { Icon } from "./icons";
import type { UndoInfo } from "./threadView";
import type { UndoItem } from "./types";

const REASON: Record<string, string> = {
  missing: "없어졌어요",
  changed: "그 뒤에 바뀌어서 그대로 뒀어요",
  occupied: "원래 자리에 다른 것이 있어서 그대로 뒀어요",
  not_empty: "폴더 안에 다른 파일이 있어서 그대로 뒀어요",
  failed: "옮기지 못했어요",
  not_reversible: "되돌릴 수 없어요",
};

function name(path: string): string {
  return path.split(/[\\/]/).filter(Boolean).pop() ?? path;
}

function Items({ items }: { items: UndoItem[] }) {
  return (
    <ul className="k-undo-items">
      {items.slice(0, 12).map((item, index) => (
        <li key={`${item.path}-${index}`}>
          <code title={item.path}>{item.kind === "unrecorded" ? item.path : name(item.path)}</code>
          {item.reason && <span> · {REASON[item.reason] ?? item.reason}</span>}
        </li>
      ))}
      {items.length > 12 && <li className="k-quiet">외 {items.length - 12}개</li>}
    </ul>
  );
}

export function UndoBar({ undo, onUndo }: { undo: UndoInfo; onUndo: (key: string) => Promise<unknown> }) {
  const [armed, setArmed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [open, setOpen] = useState(false);
  useEffect(() => {
    if (!armed) return;
    const timer = setTimeout(() => setArmed(false), 4000);
    return () => clearTimeout(timer);
  }, [armed]);

  const { ref, done } = undo;
  if (done) {
    const { undone, skipped, not_reversible: never } = done.view;
    return (
      <div className="k-undo is-done" role="status">
        <p>
          <Icon name="check" size={16} />
          되돌렸어요 · 제자리로 {undone.length}개
          {skipped.length > 0 && <> · 그대로 둔 것 {skipped.length}개</>}
          {never.length > 0 && <> · 되돌릴 수 없는 것 {never.length}개</>}
          {(skipped.length > 0 || never.length > 0) && (
            <button type="button" className="k-link" aria-expanded={open} onClick={() => setOpen((value) => !value)}>
              {open ? "접기" : "무엇인지 보기"}
            </button>
          )}
        </p>
        {open && (
          <>
            {skipped.length > 0 && <Items items={skipped} />}
            {never.length > 0 && <Items items={never} />}
          </>
        )}
      </div>
    );
  }
  if (ref.reversible === 0) {
    return ref.unrecorded > 0 ? (
      <p className="k-undo is-note">이 일에서 한 일 중 {ref.unrecorded}개(명령, 화면 조작, 보낸 것)는 되돌릴 수 없어요.</p>
    ) : null;
  }
  return (
    <div className="k-undo">
      <button
        type="button"
        className={`k-btn is-small ${armed ? "is-armed" : ""}`}
        disabled={busy}
        onClick={() => {
          if (!armed) {
            setArmed(true);
            return;
          }
          setArmed(false);
          setBusy(true);
          onUndo(ref.key).finally(() => setBusy(false));
        }}
      >
        <Icon name="undo" size={16} />
        {busy ? "되돌리는 중…" : armed ? "한 번 더 누르면 되돌려요" : `되돌리기 (${ref.reversible})`}
      </button>
      {ref.unrecorded > 0 && <span className="k-quiet">명령이나 보낸 것 {ref.unrecorded}개는 되돌릴 수 없어요</span>}
    </div>
  );
}
