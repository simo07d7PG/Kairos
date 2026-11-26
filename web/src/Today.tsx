// 오늘: a ledger of the day. The jobs that ended today with the time each report came (from
// the thread, so work done while the window was closed is listed too), what is going on, and
// the 약속 Kairos keeps, each of which he can put off, change or take back.

import { useState } from "react";
import { Icon, type IconName } from "./icons";
import { promiseWhen } from "./Thread";
import { clock, dayLabel, headline, outcomeLabel, outcomeOf, type Appointment, type DoneEntry, type JobLine } from "./threadView";
import type { FollowUpView, SnoozeBody } from "./types";

export interface PromiseActions {
  snooze: (id: number, body: SnoozeBody) => Promise<unknown>;
  edit: (id: number, what: string, when: string | null) => Promise<unknown>;
  cancel: (id: number) => Promise<unknown>;
}

const ENTRY_ICON: Record<ReturnType<typeof outcomeOf>, IconName> = {
  done: "check",
  partial: "clock",
  blocked: "x",
  check: "eye",
  stopped: "stop",
  failed: "x",
};

function summaryLine(done: number, needs: number, ahead: number): string {
  const parts: string[] = [];
  if (done > 0) parts.push(`오늘 한 일 ${done}건`);
  if (needs > 0) parts.push(`확인하실 것 ${needs}건`);
  if (ahead > 0) parts.push(`남은 약속 ${ahead}건`);
  if (parts.length === 0) return "오늘은 아직 한 일도, 남은 약속도 없어요.";
  return `${parts.join(", ")}이에요.`;
}

export function Today({
  done,
  appointments,
  appointmentsError,
  ended,
  promise,
  job,
  needs,
  onOpen,
  onShowJob,
}: {
  done: DoneEntry[];
  appointments: Appointment[] | null;
  appointmentsError: string | null;
  /** Promises kept or taken back lately. */
  ended: FollowUpView[];
  promise: PromiseActions;
  job: JobLine | null;
  needs: number;
  onOpen: (entry: DoneEntry) => void;
  onShowJob: (job: string) => void;
}) {
  const now = Date.now();
  const todayAhead = (appointments ?? []).filter((item) => item.today);
  const later = (appointments ?? []).filter((item) => !item.today);
  return (
    <div className="k-page">
      <header className="k-page-head">
        <h1>오늘</h1>
        <p>{dayLabel(now, now)}</p>
      </header>
      <p className="k-brief">{summaryLine(done.length, needs, todayAhead.length)}</p>

      {job && (
        <section className="k-ledger-now" aria-labelledby="k-today-now">
          <h2 id="k-today-now" className="k-label">
            지금
          </h2>
          <button type="button" className="k-row is-now" onClick={() => onShowJob(job.view.id)}>
            <span className="k-row-icon is-live" aria-hidden="true">
              <span className="k-pulse" />
            </span>
            <span className="k-row-main">
              <b>{headline(job.view.title, 60)}</b>
              <small>{job.doing}</small>
            </span>
            <span className="k-row-side">
              하는 일 보기
              <Icon name="chevron" size={14} />
            </span>
          </button>
        </section>
      )}

      <div className="k-ledger">
        <section aria-labelledby="k-today-done">
          <h2 id="k-today-done" className="k-label">
            한 일 <span className="num">{done.length}</span>
          </h2>
          {done.length === 0 ? (
            <p className="k-empty">오늘 끝낸 일이 아직 없어요.</p>
          ) : (
            <ul className="k-rows">
              {done.map((entry) => {
                const outcome = outcomeOf(entry.status);
                return (
                  <li key={entry.key}>
                    <button type="button" className={`k-row is-${outcome}`} onClick={() => onOpen(entry)}>
                      <span className="k-row-icon" aria-hidden="true">
                        <Icon name={ENTRY_ICON[outcome]} size={15} />
                      </span>
                      <span className="k-row-main">
                        <b>{entry.title}</b>
                        <small>
                          {outcome !== "done" && <em>{outcomeLabel(entry.status)}</em>}
                          {entry.line !== outcomeLabel(entry.status) ? headline(entry.line, 80) : ""}
                        </small>
                      </span>
                      <time className="k-row-side num">{clock(entry.at)}</time>
                    </button>
                  </li>
                );
              })}
            </ul>
          )}
        </section>

        <section aria-labelledby="k-today-ahead">
          <h2 id="k-today-ahead" className="k-label">
            약속 <span className="num">{todayAhead.length}</span>
          </h2>
          {appointmentsError ? (
            <p className="k-empty">{appointmentsError}</p>
          ) : appointments === null ? (
            <p className="k-empty">불러오는 중…</p>
          ) : todayAhead.length === 0 && later.length === 0 ? (
            <p className="k-empty">지키고 있는 약속이 없어요. “금요일 10시에 확인해줘”처럼 말씀하시면 약속으로 남겨요.</p>
          ) : (
            <ul className="k-rows">
              {todayAhead.map((item) => (
                <PromiseRow key={item.id} item={item} actions={promise} now={now} />
              ))}
              {later.length > 0 && (
                <li className="k-rows-sub" aria-hidden="true">
                  다음
                </li>
              )}
              {later.map((item) => (
                <PromiseRow key={item.id} item={item} actions={promise} now={now} />
              ))}
            </ul>
          )}
          {ended.length > 0 && (
            <p className="k-quiet">
              최근에 끝난 약속: {ended.slice(0, 3).map((item) => `‘${headline(item.what, 24)}’(${item.state === "cancelled" ? "취소" : "지킴"})`).join(", ")}
            </p>
          )}
        </section>
      </div>
    </div>
  );
}

/** Tomorrow at 09:00 local, `YYYY-MM-DDTHH:MM`. */
function tomorrowMorning(now: number): string {
  const date = new Date(now + 24 * 60 * 60 * 1000);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}T09:00`;
}

/** One 약속: when, what, and 미루기, 고치기, 취소. */
function PromiseRow({ item, actions, now }: { item: Appointment; actions: PromiseActions; now: number }) {
  const [mode, setMode] = useState<"idle" | "snooze" | "edit" | "cancel">("idle");
  const [what, setWhat] = useState(item.what);
  const [when, setWhen] = useState(item.when ?? "");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const act = async (action: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    try {
      await action();
      setMode("idle");
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
    } finally {
      setBusy(false);
    }
  };
  const time = item.held ? "대기" : item.at !== null ? (item.today ? clock(item.at) : `${new Date(item.at).getMonth() + 1}/${new Date(item.at).getDate()}`) : "지켜봄";
  const detail = item.held ? "조용한 시간이 끝나면 할게요" : promiseWhen(item.at, item.every, item.watch, now);
  return (
    <li className={`k-promise-row ${item.today ? "" : "is-later"}`}>
      <time className="k-row-time num">{time}</time>
      <span className="k-row-main">
        <b>{item.what}</b>
        <small>
          {detail}
          {item.snoozed ? " · 미뤄 둔 약속" : ""}
        </small>
        {item.watchError && <small className="is-bad">지켜보지 못하고 있어요: {item.watchError}</small>}
      </span>
      <span className="k-promise-tools">
        {mode === "idle" && (
          <>
            {item.at !== null && (
              <button type="button" className="k-link" onClick={() => setMode("snooze")}>
                미루기
              </button>
            )}
            <button type="button" className="k-link" onClick={() => setMode("edit")}>
              고치기
            </button>
            <button type="button" className="k-link" onClick={() => setMode("cancel")}>
              취소
            </button>
          </>
        )}
        {mode === "snooze" && (
          <>
            <button type="button" className="k-btn is-quiet" disabled={busy} onClick={() => void act(() => actions.snooze(item.id, { minutes: 60 }))}>
              1시간 뒤
            </button>
            <button type="button" className="k-btn is-quiet" disabled={busy} onClick={() => void act(() => actions.snooze(item.id, { until: tomorrowMorning(now) }))}>
              내일 오전 9시
            </button>
            <button type="button" className="k-link" onClick={() => setMode("idle")}>
              그대로 두기
            </button>
          </>
        )}
        {mode === "cancel" && (
          <>
            <button type="button" className="k-btn is-quiet" disabled={busy} onClick={() => void act(() => actions.cancel(item.id))}>
              정말 취소
            </button>
            <button type="button" className="k-link" onClick={() => setMode("idle")}>
              두기
            </button>
          </>
        )}
      </span>
      {mode === "edit" && (
        <form
          className="k-promise-edit"
          onSubmit={(event) => {
            event.preventDefault();
            void act(() => actions.edit(item.id, what, item.when !== null && when !== item.when ? when : null));
          }}
        >
          <label>
            할 일
            <textarea value={what} onChange={(event) => setWhat(event.target.value)} maxLength={2000} />
          </label>
          {item.when !== null && (
            <label>
              시각
              <input type="datetime-local" value={when} onChange={(event) => setWhen(event.target.value)} />
            </label>
          )}
          <div className="k-acts">
            <button type="submit" className="k-btn is-primary" disabled={busy || what.trim() === ""}>
              저장
            </button>
            <button type="button" className="k-btn" onClick={() => setMode("idle")}>
              그만두기
            </button>
          </div>
        </form>
      )}
      {error && (
        <p className="k-promise-error" role="alert">
          {error}
        </p>
      )}
    </li>
  );
}
