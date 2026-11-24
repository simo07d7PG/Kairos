// What the user can do about a protected file that changed without Kairos or the user writing it:
// look at the change, put the earlier copy back, or keep it.

import { useState } from "react";
import { ApiError, AuthError, api } from "./api";

export function ChangeActions({
  id,
  canRestore,
  onResolved,
  onAuthError,
}: {
  id: number;
  canRestore: boolean;
  onResolved?: (outcome: "kept" | "restored") => void;
  onAuthError?: () => void;
}) {
  const [diff, setDiff] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function guarded(run: () => Promise<void>) {
    setBusy(true);
    setError(null);
    try {
      await run();
    } catch (failure) {
      if (failure instanceof AuthError) onAuthError?.();
      else setError(failure instanceof ApiError || failure instanceof Error ? failure.message : String(failure));
    } finally {
      setBusy(false);
    }
  }

  const look = () =>
    guarded(async () => {
      if (diff !== null) {
        setDiff(null);
        return;
      }
      setDiff((await api.changeDiff(id)).text);
    });
  const resolve = (action: "keep" | "restore") =>
    guarded(async () => {
      await api.resolveChange(id, action);
      onResolved?.(action === "keep" ? "kept" : "restored");
    });

  return (
    <div className="change-actions">
      <div className="card-actions wrap">
        <button type="button" className="secondary" disabled={busy} onClick={() => void look()} aria-expanded={diff !== null}>
          {diff === null ? "변경 내용 보기" : "변경 내용 접기"}
        </button>
        <button
          type="button"
          className="secondary"
          disabled={busy || !canRestore}
          title={canRestore ? "이전 내용을 다시 씁니다" : "이전 내용이 너무 커서 보관하지 못했습니다"}
          onClick={() => void resolve("restore")}
        >
          되돌리기
        </button>
        <button type="button" className="primary" disabled={busy} onClick={() => void resolve("keep")}>
          그대로 두기
        </button>
      </div>
      {diff !== null && (
        <pre className="change-diff" aria-label="바뀐 내용">
          {diff}
        </pre>
      )}
      {error && (
        <p className="field-error" role="alert">
          {error}
        </p>
      )}
    </div>
  );
}
