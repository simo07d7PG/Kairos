// 먼저 제안: whether Kairos looks at his goals at set hours and proposes next steps, when, and
// how much a day it may spend doing so. Each change saves at once, like 앱과 알림. Below, the
// goals it plans from, each with a way to end it.

import { useCallback, useEffect, useState } from "react";
import { ApiError, AuthError, api } from "./api";
import { PageSkeleton } from "./Skeleton";
import { won } from "./Spend";
import type { ConfigView, InitiativeView } from "./types";

type Values = Record<string, string | number | boolean | string[] | null>;

/** The most review hours (as `initiative.review_times` allows). */
const MAX_TIMES = 6;

const SKIP_REASON: Record<string, string> = {
  quiet: "방해 금지 시간",
  cap: "하루 한도 도달",
  share: "하루 알림 수 초과",
  recent: "직전 검토 후 3시간 안",
};

/** `28,000` for 28000. */
function grouped(amount: number): string {
  return Number.isFinite(amount) ? Math.round(amount).toLocaleString("ko-KR") : "";
}

/** A typed amount: commas, spaces and a trailing 원 are allowed. `NaN` when it is not a number. */
function parseAmount(text: string): number {
  const cleaned = text.replace(/[,\s원]/g, "");
  return cleaned === "" ? Number.NaN : Number(cleaned);
}

/** "이번 주 · 11월 29일까지" or "계속". */
function span(horizon: string, until: string | null | undefined): string {
  if (horizon !== "week") return "계속";
  const day = until ? /^\d{4}-(\d{2})-(\d{2})$/.exec(until) : null;
  return day ? `이번 주 · ${Number(day[1])}월 ${Number(day[2])}일까지` : "이번 주";
}

/** "11월 27일 14:00" for a skipped hour `2026-11-27 14:00`; the day's plan as such. */
function slotWords(slot: string): string {
  if (slot === "today") return "오늘 계획";
  const found = /^\d{4}-(\d{2})-(\d{2}) (\d{2}:\d{2})$/.exec(slot);
  return found ? `${Number(found[1])}월 ${Number(found[2])}일 ${found[3]}` : slot;
}

export function Initiative({ onChanged, onAuthError }: { onChanged: () => void; onAuthError: () => void }) {
  const [view, setView] = useState<ConfigView | null>(null);
  const [state, setState] = useState<InitiativeView | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [saveError, setSaveError] = useState<string | null>(null);
  const [fieldErrors, setFieldErrors] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);
  const [times, setTimes] = useState<string[]>([]);
  const [cap, setCap] = useState("");

  const value = useCallback((next: ConfigView, key: string) => {
    const field = next.fields.find((entry) => entry.key === key);
    return field?.value ?? field?.default ?? null;
  }, []);

  const adopt = useCallback(
    (next: ConfigView) => {
      setView(next);
      const listed = value(next, "initiative.review_times");
      setTimes(Array.isArray(listed) ? listed : []);
      const usd = value(next, "initiative.daily_usd");
      const rate = value(next, "budget.won_per_usd");
      setCap(typeof usd === "number" && typeof rate === "number" ? grouped(usd * rate) : "");
    },
    [value],
  );

  const loadState = useCallback(() => {
    api.initiative().then(setState, (error: unknown) => {
      if (error instanceof AuthError) onAuthError();
    });
  }, [onAuthError]);

  useEffect(() => {
    let cancelled = false;
    api
      .config()
      .then((next) => !cancelled && adopt(next))
      .catch((error: unknown) => {
        if (cancelled) return;
        if (error instanceof AuthError) onAuthError();
        else setLoadError(error instanceof Error ? error.message : String(error));
      });
    loadState();
    return () => {
      cancelled = true;
    };
  }, [adopt, loadState, onAuthError]);

  const save = useCallback(
    async (values: Values) => {
      setBusy(true);
      setSaveError(null);
      setFieldErrors({});
      try {
        adopt(await api.saveConfig(values));
        onChanged();
        return true;
      } catch (error) {
        if (error instanceof AuthError) onAuthError();
        else if (error instanceof ApiError) {
          setFieldErrors(error.fields);
          setSaveError(error.message);
        } else setSaveError(error instanceof Error ? error.message : String(error));
        return false;
      } finally {
        setBusy(false);
      }
    },
    [adopt, onChanged, onAuthError],
  );

  async function closeGoal(id: number, outcome: "done" | "dropped") {
    setSaveError(null);
    try {
      await api.closeGoal(id, outcome);
      loadState();
    } catch (error) {
      if (error instanceof AuthError) onAuthError();
      else setSaveError(error instanceof Error ? error.message : String(error));
    }
  }

  if (loadError) {
    return (
      <p className="banner bad" role="alert">
        {loadError}
      </p>
    );
  }
  if (!view) return <PageSkeleton />;

  const enabled = value(view, "initiative.enabled") === true;
  const rateValue = value(view, "budget.won_per_usd");
  const rate = typeof rateValue === "number" && rateValue > 0 ? rateValue : 1400;
  const saved = value(view, "initiative.review_times");
  const savedTimes = Array.isArray(saved) ? saved : [];
  const saveTimes = (next: string[]) => {
    const kept = next.filter((time) => time !== "");
    if (JSON.stringify(kept) !== JSON.stringify(savedTimes)) void save({ "initiative.review_times": kept });
  };
  const saveCap = () => {
    const amount = parseAmount(cap);
    if (!(amount > 0)) {
      setFieldErrors({ "initiative.daily_usd": "0보다 큰 금액 입력 필요." });
      return;
    }
    const usd = Math.round((amount / rate) * 1_000_000) / 1_000_000;
    if (usd !== value(view, "initiative.daily_usd")) void save({ "initiative.daily_usd": usd });
    setCap(grouped(amount));
  };
  const skipped = state?.skipped[0] ?? null;

  return (
    <div className="settings-general k-initiative">
      {saveError && Object.keys(fieldErrors).length === 0 && (
        <p className="banner bad" role="alert">
          {saveError}
        </p>
      )}

      <section className="setting-group" aria-labelledby="in-when">
        <h3 id="in-when">검토</h3>
        <div className="k-group">
          <div className="setting-row is-switch">
            <label className="switch-row inline">
              <input
                type="checkbox"
                role="switch"
                checked={enabled}
                disabled={busy}
                onChange={(event) => void save({ "initiative.enabled": event.target.checked })}
              />
              <span className="switch-name">목표에 맞춰 먼저 제안</span>
            </label>
            {fieldErrors["initiative.enabled"] && <p className="field-error">{fieldErrors["initiative.enabled"]}</p>}
            <p className="hint">목표가 있을 때만 검토. 하루 첫 접속 때 오늘 계획도 제안. 한 번에 최대 3건.</p>
          </div>
          {enabled && (
            <div className="setting-row">
              <span className="setting-label" id="in-times">
                검토 시간
              </span>
              <div className="quiet-hours k-times" role="group" aria-labelledby="in-times">
                {times.map((time, index) => (
                  <span key={index} className="k-time">
                    <input
                      type="time"
                      aria-label={`검토 시간 ${index + 1}`}
                      value={time}
                      disabled={busy}
                      onChange={(event) => setTimes((current) => current.map((item, at) => (at === index ? event.target.value : item)))}
                      onBlur={() => saveTimes(times)}
                    />
                    <button
                      type="button"
                      className="k-link"
                      aria-label={`${time} 빼기`}
                      disabled={busy}
                      onClick={() => {
                        const next = times.filter((_, at) => at !== index);
                        setTimes(next);
                        saveTimes(next);
                      }}
                    >
                      빼기
                    </button>
                  </span>
                ))}
                {times.length < MAX_TIMES && (
                  <button
                    type="button"
                    className="k-btn is-small"
                    disabled={busy}
                    onClick={() => {
                      const next = [...times, times.length === 0 ? "09:00" : "14:00"];
                      setTimes(next);
                      saveTimes(next);
                    }}
                  >
                    시간 추가
                  </button>
                )}
              </div>
              {fieldErrors["initiative.review_times"] && <p className="field-error">{fieldErrors["initiative.review_times"]}</p>}
              <p className="hint">
                {times.length === 0 ? "정해 둔 시간 없음. 하루 첫 접속 때만 제안." : "방해 금지 시간에는 건너뜀. 자리에 없으면 돌아왔을 때 제안."}
              </p>
            </div>
          )}
          {enabled && (
            <div className="setting-row">
              <label className="setting-label" htmlFor="in-cap">
                하루 한도
              </label>
              <div className="number-control">
                <input
                  id="in-cap"
                  type="text"
                  inputMode="numeric"
                  autoComplete="off"
                  value={cap}
                  disabled={busy}
                  aria-invalid={fieldErrors["initiative.daily_usd"] ? true : undefined}
                  onChange={(event) => {
                    setCap(event.target.value);
                    setFieldErrors({});
                  }}
                  onBlur={saveCap}
                />
                <span className="unit">원</span>
              </div>
              {fieldErrors["initiative.daily_usd"] && <p className="field-error">{fieldErrors["initiative.daily_usd"]}</p>}
              <p className="hint">
                오늘 검토에 쓴 돈 {won(state?.spent_usd ?? 0, rate)}. 한도에 닿으면 그날은 검토 건너뜀.
              </p>
            </div>
          )}
        </div>
        {enabled && skipped && (
          <p className="hint k-group-foot">
            최근 건너뜀: {slotWords(skipped.slot)} · {SKIP_REASON[skipped.reason] ?? skipped.reason}
          </p>
        )}
      </section>

      <section className="setting-group" aria-labelledby="in-goals">
        <h3 id="in-goals">목표</h3>
        {state === null ? (
          <PageSkeleton />
        ) : state.goals.length === 0 ? (
          <p className="k-group k-group-empty">목표 없음. 대화에서 “이번 주에 견적서 끝내야 해”처럼 말하면 목표로 둠.</p>
        ) : (
          <div className="k-group">
            {state.goals.map((goal) => (
              <div key={goal.id} className="setting-row is-inline">
                <span className="k-goalrow-main">
                  <span className="setting-label">{goal.text}</span>
                  <small>{span(goal.horizon, goal.until)}</small>
                </span>
                <span className="k-goalrow-acts">
                  <button type="button" className="k-btn is-small" onClick={() => void closeGoal(goal.id, "done")}>
                    달성
                  </button>
                  <button type="button" className="k-btn is-small" onClick={() => void closeGoal(goal.id, "dropped")}>
                    빼기
                  </button>
                </span>
              </div>
            ))}
          </div>
        )}
        <p className="hint k-group-foot">이번 주 목표는 주가 끝나면 자동으로 끝남.</p>
      </section>
    </div>
  );
}
