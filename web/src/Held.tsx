// 보관함: what Kairos put aside instead of deleting it. Each hold says which work put it there
// and why; it can go back where it was, or (his decision only) be emptied for good.

import { useCallback, useEffect, useState } from "react";
import { useAddress } from "./address";
import { AuthError, api } from "./api";
import { formatDateTime } from "./format";
import { Icon } from "./icons";
import { LinesSkeleton } from "./Skeleton";
import type { HeldView, RestoredView } from "./types";

function size(bytes: number): string {
  if (bytes < 1024) return `${bytes}바이트`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)}KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / 1024 / 1024).toFixed(1)}MB`;
  return `${(bytes / 1024 / 1024 / 1024).toFixed(1)}GB`;
}

function name(path: string): string {
  return path.split(/[\\/]/).filter(Boolean).pop() ?? path;
}

const SKIPPED: Record<string, string> = {
  occupied: "원래 자리에 다른 것이 있어서 보관함에 그대로 뒀어요",
  missing: "보관함에서 찾지 못했어요",
  failed: "옮기지 못했어요",
};

function Hold({ hold, onRestore, onEmpty }: { hold: HeldView; onRestore: () => Promise<RestoredView[]>; onEmpty: () => void }) {
  const [armed, setArmed] = useState(false);
  const [left, setLeft] = useState<RestoredView[]>([]);
  const kept = hold.items.filter((item) => !item.restored);
  return (
    <li className={`k-hold ${hold.due ? "is-due" : ""}`}>
      <p className="k-hold-head">
        <Icon name="archive" size={16} />
        <span>{hold.by_title ? `‘${hold.by_title}’ 일에서` : hold.by === "owner" ? "되돌리기에서" : "제가"} 넣어 뒀어요</span>
        <time className="num">{formatDateTime(hold.at)}</time>
      </p>
      {hold.why && <p className="k-hold-why">{hold.why}</p>}
      <ul className="k-hold-items">
        {kept.slice(0, 8).map((item) => (
          <li key={item.original}>
            <code title={item.original}>{name(item.original)}</code>
            <span className="k-quiet"> · {item.dir ? "폴더" : size(item.size)}</span>
          </li>
        ))}
        {kept.length > 8 && <li className="k-quiet">외 {kept.length - 8}개</li>}
      </ul>
      {left.length > 0 && (
        <ul className="k-hold-items">
          {left.map((item) => (
            <li key={item.path}>
              <code>{name(item.path)}</code> · {SKIPPED[item.skipped ?? ""] ?? item.skipped}
            </li>
          ))}
        </ul>
      )}
      <p className="k-quiet">
        모두 {size(hold.size)} · {hold.due ? `${hold.age_days}일 지났어요. 더 필요 없으면 비워도 돼요.` : `${30 - hold.age_days}일 더 보관해요.`}
      </p>
      <div className="k-acts">
        <button
          type="button"
          className="k-btn is-small is-primary"
          onClick={() => void onRestore().then((items) => setLeft(items.filter((item) => item.skipped)))}
        >
          <Icon name="undo" size={16} />
          원래 자리로 되돌리기
        </button>
        <button
          type="button"
          className={`k-btn is-small ${armed ? "is-armed" : ""}`}
          onClick={() => {
            if (armed) onEmpty();
            else setArmed(true);
          }}
        >
          <Icon name="trash" size={16} />
          {armed ? "영영 지워요. 한 번 더 누르세요" : "비우기"}
        </button>
      </div>
    </li>
  );
}

export function Held({ onAuthError }: { onAuthError: () => void }) {
  const address = useAddress();
  const [holds, setHolds] = useState<HeldView[] | null>(null);
  const [error, setError] = useState<string | null>(null);

  const fail = useCallback(
    (err: unknown) => {
      if (err instanceof AuthError) onAuthError();
      else setError(err instanceof Error ? err.message : String(err));
    },
    [onAuthError],
  );

  const reload = useCallback(async () => {
    try {
      setHolds(await api.held());
    } catch (err) {
      setHolds((current) => current ?? []);
      fail(err);
    }
  }, [fail]);

  useEffect(() => {
    void reload();
  }, [reload]);

  return (
    <section className="k-held">
      {error && (
        <p className="banner bad" role="alert">
          {error}
        </p>
      )}
      {holds === null ? (
        <LinesSkeleton rows={3} />
      ) : holds.length === 0 ? (
        <p className="k-group k-group-empty">보관함이 비어 있어요.</p>
      ) : (
        <ul className="k-holds k-group">
          {holds.map((hold) => (
            <Hold
              key={hold.id}
              hold={hold}
              onRestore={async () => {
                setError(null);
                try {
                  const items = await api.restoreHeld(hold.id);
                  await reload();
                  return items;
                } catch (err) {
                  fail(err);
                  return [];
                }
              }}
              onEmpty={() => {
                setError(null);
                api.emptyHeld(hold.id).then(() => reload(), fail);
              }}
            />
          ))}
        </ul>
      )}
      <p className="hint">비우기는 영영 지우는 것이라 {address}만 할 수 있어요.</p>
    </section>
  );
}
