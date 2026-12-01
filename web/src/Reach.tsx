// 연결 › 먼저 연락하는 때: how Kairos decides what may interrupt (the message classes) and the
// quiet hours.

import { useCallback, useEffect, useState } from "react";
import { AuthError, api } from "./api";
import { Icon } from "./icons";
import { SAVED_MS } from "./KeyForm";

export function ReachSection({ onAuthError }: { onAuthError: () => void }) {
  const [error, setError] = useState<string | null>(null);
  const [saved, setSaved] = useState(false);
  const [quiet, setQuiet] = useState<string | null>(null);
  const [quietDraft, setQuietDraft] = useState("");

  const fail = useCallback(
    (failure: unknown) => {
      if (failure instanceof AuthError) onAuthError();
      else setError(failure instanceof Error ? failure.message : String(failure));
    },
    [onAuthError],
  );

  useEffect(() => {
    if (!saved) return;
    const timer = window.setTimeout(() => setSaved(false), SAVED_MS);
    return () => window.clearTimeout(timer);
  }, [saved]);

  useEffect(() => {
    api
      .config()
      .then((config) => {
        const field = config.fields.find((item) => item.key === "notifications.quiet_hours");
        const value = typeof field?.value === "string" ? field.value : "";
        setQuiet(value);
        setQuietDraft(value);
      })
      .catch(() => setQuiet(null));
  }, []);

  async function saveQuiet() {
    setError(null);
    setSaved(false);
    try {
      await api.saveConfig({ "notifications.quiet_hours": quietDraft.trim() });
      setQuiet(quietDraft.trim());
      setSaved(true);
    } catch (failure) {
      fail(failure);
    }
  }

  return (
    <div className="conn-group k-reach">
      {error && (
        <p className="banner bad" role="alert">
          {error}
        </p>
      )}

      <div className="conn-head">
        <h4>먼저 연락하는 때</h4>
      </div>
      <p className="hint">확인 카드와 약속은 바로 알리고, 자리를 비우신 동안 생긴 일은 오실 때 모아 말씀드려요.</p>
      <details className="k-more-settings">
        <summary>자세히</summary>
        <p className="hint">
          PC 앞에 계실 때 확인 카드와 약속한 시간을 Windows 알림으로 바로 알려요. 지켜보던 곳에 새 것이 생겼을 때는 하루 세 번까지만 알려요. 자리를 비우셨을 때 생긴 일과 그 뒤의 같은 소식은 다음에 오실 때 모아서 말씀드려요. 조용한 시간에는 약속도 기다렸다가 끝나면 해요.
        </p>
      </details>
      {quiet !== null && (
        <form
          className="field"
          onSubmit={(event) => {
            event.preventDefault();
            void saveQuiet();
          }}
        >
          <span className="label">조용한 시간</span>
          <input value={quietDraft} onChange={(event) => setQuietDraft(event.target.value)} placeholder="예: 22:00-08:00 (비우면 없음)" inputMode="numeric" />
          <span>
            <button type="submit" className={`secondary compact ${saved ? "is-saved" : ""}`} disabled={saved || quietDraft.trim() === quiet} aria-live="polite">
              {saved ? (
                <>
                  <Icon name="check" size={14} /> {quiet ? "저장했어요" : "껐어요"}
                </>
              ) : (
                "저장"
              )}
            </button>
          </span>
        </form>
      )}
    </div>
  );
}
