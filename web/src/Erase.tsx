// Erasing conversation history: the delete button on a message or a record (a second press
// confirms), and in 설정 › 지난 기록 the way to erase everything and the erases that can still be
// brought back. What is erased waits a day before it is gone for good; memory, skills, the
// journal and the spending records are never touched.

import { useCallback, useEffect, useState } from "react";
import { AuthError, api } from "./api";
import { formatDateTime } from "./format";
import { Icon } from "./icons";
import type { ErasedView } from "./types";

const ARMED_MS = 4000;

/** A delete that asks for a second press; `compact` shows only the icon until armed. */
export function EraseButton({ onErase, label = "지우기", compact = false }: { onErase: () => void; label?: string; compact?: boolean }) {
  const [armed, setArmed] = useState(false);
  useEffect(() => {
    if (!armed) return;
    const timer = window.setTimeout(() => setArmed(false), ARMED_MS);
    return () => window.clearTimeout(timer);
  }, [armed]);
  return (
    <button
      type="button"
      className={`${compact ? "k-erase" : "k-btn is-small"} ${armed ? "is-armed" : ""}`}
      aria-label={compact && !armed ? label : undefined}
      title={compact && !armed ? label : undefined}
      onClick={() => {
        if (armed) {
          setArmed(false);
          onErase();
        } else setArmed(true);
      }}
    >
      <Icon name="trash" size={compact ? 13 : 14} />
      {armed ? <span>한 번 더 누르면 지워요</span> : compact ? null : <span>{label}</span>}
    </button>
  );
}

/** When an erase is gone for good, in words. */
function untilWords(until: string, now = Date.now()): string {
  const left = Date.parse(until) - now;
  if (!Number.isFinite(left) || left <= 0) return "곧 영영 지워져요";
  const hours = Math.floor(left / 3_600_000);
  if (hours >= 1) return `${hours}시간 뒤 영영 지워져요`;
  return `${Math.max(1, Math.ceil(left / 60_000))}분 뒤 영영 지워져요`;
}

/** 설정 › 지난 기록: erase everything, and bring back what was erased in the last day. */
export function HistoryControls({ onChanged, onAuthError }: { onChanged: () => void; onAuthError: () => void }) {
  const [erased, setErased] = useState<ErasedView[] | null>(null);
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<{ text: string; bad: boolean } | null>(null);

  const fail = useCallback(
    (error: unknown) => {
      if (error instanceof AuthError) onAuthError();
      else setNote({ text: error instanceof Error ? error.message : String(error), bad: true });
    },
    [onAuthError],
  );

  const reload = useCallback(() => api.erased().then(setErased, fail), [fail]);
  useEffect(() => {
    void reload();
  }, [reload]);

  const act = async (work: () => Promise<unknown>, done: string) => {
    setBusy(true);
    setNote(null);
    try {
      await work();
      setNote({ text: done, bad: false });
      onChanged();
      await reload();
    } catch (error) {
      fail(error);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="k-history-controls">
      <section className="setting-group" aria-labelledby="erase-all">
        <h3 id="erase-all">대화 기록 지우기</h3>
        <div className="k-group">
          {confirming ? (
            <div className="setting-row k-erase-confirm" role="group" aria-label="모두 지우기 확인">
              <p>
                <b>대화 기록을 모두 지울까요?</b> 하루 동안은 아래 ‘지운 대화’에서 되살릴 수 있고, 그 뒤에는 영영 지워져요. Kairos도 지운 대화를 기억하지 못해요.
              </p>
              <div className="k-acts">
                <button
                  type="button"
                  className="k-btn is-small is-armed"
                  disabled={busy}
                  onClick={() =>
                    void act(async () => {
                      await api.eraseHistory({ all: true });
                      setConfirming(false);
                    }, "대화 기록을 지웠어요.")
                  }
                >
                  <Icon name="trash" size={16} />
                  모두 지우기
                </button>
                <button type="button" className="k-btn is-small is-quiet" onClick={() => setConfirming(false)}>
                  그만두기
                </button>
              </div>
            </div>
          ) : (
            <button type="button" className="k-group-action is-bad" onClick={() => setConfirming(true)}>
              <Icon name="trash" size={18} />
              모두 지우기…
            </button>
          )}
        </div>
        {note && (
          <p className={note.bad ? "field-error" : "hint good-text"} role={note.bad ? "alert" : "status"}>
            {note.text}
          </p>
        )}
        <p className="hint">
          대화창의 말과 끝난 일의 기록을 모두 지워요. 하고 있는 일과 답을 기다리는 확인은 남겨요. 기억, 배운 방법, 일지, 약속, 쓴 돈 기록은 지우지 않아요.
          하나만 지우려면 대화에서 그 메시지 옆의 휴지통을 누르세요.
        </p>
      </section>

      {erased && erased.length > 0 && (
        <section className="setting-group" aria-labelledby="erased-list">
          <h3 id="erased-list">지운 대화</h3>
          <ul className="k-erased k-group">
            {erased.map((item) => (
              <li key={item.id}>
                <div>
                  <p className="k-erased-what">{item.summary}</p>
                  <small>
                    <span className="num">{formatDateTime(item.at)}</span> · {item.by === "kairos" ? "Kairos가 허락받고 지움" : "직접 지움"} · {untilWords(item.until)}
                  </small>
                </div>
                <div className="k-acts">
                  <button type="button" className="k-btn is-small is-primary" disabled={busy} onClick={() => void act(() => api.restoreErased(item.id), "되살렸어요.")}>
                    <Icon name="undo" size={16} />
                    되살리기
                  </button>
                  <EraseButton label="영영 지우기" onErase={() => void act(() => api.purgeErased(item.id), "영영 지웠어요.")} />
                </div>
              </li>
            ))}
          </ul>
        </section>
      )}
    </div>
  );
}
