// 오늘: a ledger of the day. What was done (from the thread's results this device saw today
// and other conversations started today), what is going on, and the 약속 still ahead.

import { Icon, type IconName } from "./icons";
import { clock, dayLabel, headline, outcomeLabel, outcomeOf, type Appointment, type DoneEntry, type Job } from "./conversation";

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
  if (parts.length === 0) return "오늘은 아직 한 일도, 잡힌 약속도 없어요.";
  return `${parts.join(", ")}이에요.`;
}

export function Today({
  done,
  appointments,
  appointmentsError,
  job,
  needs,
  onOpen,
  onShowJob,
}: {
  done: DoneEntry[];
  appointments: Appointment[] | null;
  appointmentsError: string | null;
  job: Job | null;
  needs: number;
  onOpen: (entry: DoneEntry) => void;
  onShowJob: () => void;
}) {
  const now = Date.now();
  const todayAhead = (appointments ?? []).filter((item) => item.today);
  const later = (appointments ?? []).filter((item) => !item.today).slice(0, 5);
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
          <button type="button" className="k-row is-now" onClick={onShowJob}>
            <span className="k-row-icon is-live" aria-hidden="true">
              <span className="k-pulse" />
            </span>
            <span className="k-row-main">
              <b>{job.title}</b>
              <small>{job.waiting ? "확인을 기다리고 있어요" : job.progress?.current ? headline(job.progress.current, 40) : job.doing}</small>
            </span>
            <span className="k-row-side">
              대화에서 보기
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
                          {entry.files > 0 ? ` · 파일 ${entry.files}개` : ""}
                        </small>
                      </span>
                      {entry.at !== null && <time className="k-row-side num">{clock(entry.at)}</time>}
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
            <p className="k-empty">잡아 둔 약속이 없어요.</p>
          ) : (
            <ul className="k-rows">
              {todayAhead.map((item) => (
                <li key={item.id} className="k-row is-plain">
                  <time className="k-row-time num">{item.pending ? "대기" : clock(item.at)}</time>
                  <span className="k-row-main">
                    <b>{item.name}</b>
                  </span>
                </li>
              ))}
              {later.length > 0 && (
                <li className="k-rows-sub" aria-hidden="true">
                  다음
                </li>
              )}
              {later.map((item) => (
                <li key={item.id} className="k-row is-plain is-later">
                  <time className="k-row-time num">
                    {new Date(item.at).getMonth() + 1}/{new Date(item.at).getDate()} {clock(item.at)}
                  </time>
                  <span className="k-row-main">
                    <b>{item.name}</b>
                  </span>
                </li>
              ))}
            </ul>
          )}
        </section>
      </div>
    </div>
  );
}
