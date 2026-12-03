// 오늘: the day as one time line. What ended today sits above, what Kairos is doing now in the
// middle, then what waits on the owner and the promises still to come. On a wide screen it is
// the rail beside the conversation; on a phone it is the 오늘 tab. Every entry comes from the
// server's thread, state and promises; a need jumps to its card, the only place to answer it.

import { useEffect, useState } from "react";
import { useAddress } from "./address";
import { pictureUrl, screenPath } from "./api";
import { Icon } from "./icons";
import { Mark } from "./Mark";
import { Delayed, Sk } from "./Skeleton";
import { won } from "./Spend";
import { JobControls, StopButton } from "./Thread";
import {
  clock,
  dayKey,
  dayLabel,
  headline,
  outcomeLabel,
  outcomeOf,
  type Appointment,
  type DoneEntry,
  type DueEntry,
  type JobLine,
  type Need,
} from "./threadView";
import type { FollowUpView, Info, SnoozeBody, Usage } from "./types";

// ---------------------------------------------------------------------------------------
// Presence: who is there and in what state, for the rail's head and the phone's top bar.

export type Mood = "loading" | "offline" | "nokey" | "working" | "approval" | "question" | "idle";

export interface PresenceState {
  mood: Mood;
  /** Two or three words for the state line. */
  state: string;
}

export function presenceOf(input: {
  loading: boolean;
  offline: boolean;
  hasKey: boolean;
  /** The desk is answering. */
  answering: boolean;
  jobs: readonly JobLine[];
  needs: readonly Need[];
}): PresenceState {
  if (input.loading) return { mood: "loading", state: "연결하는 중" };
  if (input.offline) return { mood: "offline", state: "연결 끊김" };
  if (!input.hasKey) return { mood: "nokey", state: "API 키가 필요해요" };
  if (input.jobs.some((line) => line.view.status === "running")) return { mood: "working", state: "일하는 중" };
  if (input.needs.some((need) => need.kind !== "question")) return { mood: "approval", state: "허락을 기다려요" };
  if (input.needs.length > 0) return { mood: "question", state: "답을 기다려요" };
  if (input.answering) return { mood: "working", state: "답하는 중" };
  return { mood: "idle", state: "기다리는 중" };
}

export function Presence({ presence, compact = false }: { presence: PresenceState; compact?: boolean }) {
  return (
    <div className={`k-who ${compact ? "is-compact" : ""}`}>
      <Mark size={compact ? 30 : 36} className={presence.mood === "working" ? "is-live" : ""} />
      <p className="k-who-name">Kairos</p>
      <p className="k-state" aria-live="polite">
        <i className={`k-dot is-${presence.mood}`} aria-hidden="true" />
        <span>{presence.state}</span>
      </p>
    </div>
  );
}

// ---------------------------------------------------------------------------------------
// The time line.

export interface JobHandlers {
  onStop: (job: string) => void;
  onOpen: (job: string) => void;
  onPause: (job: string) => void;
  onResume: (job: string) => void;
  onMove: (job: string, by: number) => void;
  /** Takes back words of his that wait for a job. */
  onWithdraw: (job: string, message: number) => void;
}

export interface PromiseActions {
  snooze: (id: number, body: SnoozeBody) => Promise<unknown>;
  edit: (id: number, what: string, when: string | null) => Promise<unknown>;
  cancel: (id: number) => Promise<unknown>;
}

const NEED_LABEL: Record<Need["kind"], string> = {
  approval: "허락",
  question: "질문",
  checkpoint: "계속할지",
  report: "결과 확인",
  proposal: "맞는지",
  skill: "배운 방법",
};

/** Ended items above the line beyond this fold behind "모두 보기". */
const PAST_FOLD = 4;
/** Needs listed before "더 보기". */
const NEEDS_FOLD = 3;

const DAY_MS = 24 * 60 * 60 * 1000;

type Past = { kind: "job"; at: number; entry: DoneEntry } | { kind: "due"; at: number; entry: DueEntry };

interface DayProps {
  now: number;
  done: DoneEntry[];
  due: DueEntry[];
  jobs: JobLine[];
  needs: Need[];
  /** The desk is answering him. */
  answering: boolean;
  appointments: Appointment[] | null;
  appointmentsError: string | null;
  onRetryAppointments: () => void;
  /** Promises kept or taken back lately. */
  ended: FollowUpView[];
  promise: PromiseActions;
  job: JobHandlers;
  onOpenDone: (entry: DoneEntry) => void;
  onJump: (need: Need) => void;
}

export function DayTimeline({
  now,
  done,
  due,
  jobs,
  needs,
  answering,
  appointments,
  appointmentsError,
  onRetryAppointments,
  ended,
  promise,
  job,
  onOpenDone,
  onJump,
}: DayProps) {
  const address = useAddress();
  const [allPast, setAllPast] = useState(false);
  const [allNeeds, setAllNeeds] = useState(false);

  const past: Past[] = [
    ...done.map((entry): Past => ({ kind: "job", at: entry.at, entry })),
    ...due.map((entry): Past => ({ kind: "due", at: entry.at, entry })),
  ].sort((a, b) => a.at - b.at);
  const folded = !allPast && past.length > PAST_FOLD;
  const shownPast = folded ? past.slice(-(PAST_FOLD - 1)) : past;

  const [first, ...rest] = jobs;
  const working = first && first.view.status !== "queued" && first.view.status !== "paused" ? first : null;
  const others = working ? rest : jobs;
  const shownNeeds = allNeeds || needs.length <= NEEDS_FOLD ? needs : needs.slice(0, NEEDS_FOLD - 1);

  // Promises by day: today (and those held until quiet hours end), tomorrow, later, and the
  // ones kept by what they watch rather than by a time.
  const today = dayKey(now);
  const tomorrow = dayKey(now + DAY_MS);
  const groups: Record<"today" | "tomorrow" | "later" | "watching", Appointment[]> = { today: [], tomorrow: [], later: [], watching: [] };
  for (const item of appointments ?? []) {
    if (item.held || (item.at !== null && (item.at <= now || dayKey(item.at) === today))) groups.today.push(item);
    else if (item.at === null) groups.watching.push(item);
    else if (dayKey(item.at) === tomorrow) groups.tomorrow.push(item);
    else groups.later.push(item);
  }
  const quiet = appointments !== null && appointments.length === 0 && past.length === 0 && jobs.length === 0 && needs.length === 0;

  return (
    <>
      <ol className="k-tl" aria-label="오늘 시간표">
        {folded && (
          <li className="k-tl-more">
            <button type="button" className="k-link" onClick={() => setAllPast(true)}>
              앞서 한 일 <span className="num">{past.length - shownPast.length}</span>개 더 보기
            </button>
          </li>
        )}
        {shownPast.map((item) =>
          item.kind === "job" ? (
            <DoneItem key={item.entry.key} entry={item.entry} onOpen={() => onOpenDone(item.entry)} />
          ) : (
            <li key={item.entry.key} className="k-ev is-done">
              <span className="k-ev-time num">{clock(item.at)}</span>
              <i className="k-ev-dot" aria-hidden="true" />
              <div className="k-ev-body">
                <p className="k-ev-title">{headline(item.entry.what, 60)}</p>
                <small>{item.entry.line}</small>
              </div>
            </li>
          ),
        )}

        <li className="k-ev is-now" aria-current="time">
          <span className="k-ev-time">
            <b>지금</b>
            <small className="num">{clock(now)}</small>
          </span>
          <i className="k-ev-dot" aria-hidden="true" />
          <div className="k-ev-body">
            {working ? (
              <NowCard line={working} handlers={job} />
            ) : (
              <p className="k-ev-idle">{answering ? "말씀에 답하고 있어요" : "지금은 쉬는 중이에요"}</p>
            )}
          </div>
        </li>

        {needs.length > 0 && (
          <li className="k-ev is-turn">
            <span className="k-ev-time" />
            <i className="k-ev-dot" aria-hidden="true" />
            <div className="k-ev-body">
              <p className="k-turnpill">
                {address} 차례 <b className="num">{needs.length}</b>
              </p>
              <ul className="k-turn-list">
                {shownNeeds.map((need) => (
                  <li key={`${need.kind}-${need.id}`}>
                    <button type="button" className="k-turn-need" onClick={() => onJump(need)}>
                      <span className="k-turn-kind">
                        {NEED_LABEL[need.kind]}
                        {need.jobTitle && <span>· {headline(need.jobTitle, 20)}</span>}
                      </span>
                      <span className="k-turn-title">{need.title}</span>
                    </button>
                  </li>
                ))}
              </ul>
              {shownNeeds.length < needs.length && (
                <button type="button" className="k-link" onClick={() => setAllNeeds(true)}>
                  <span className="num">{needs.length - shownNeeds.length}</span>개 더 보기
                </button>
              )}
            </div>
          </li>
        )}

        {others.map((line) => (
          <OtherJob key={line.view.id} line={line} handlers={job} />
        ))}

        {groups.today.map((item) => (
          <PromiseItem key={item.id} item={item} time={item.held ? "대기" : item.at !== null ? clock(item.at) : ""} actions={promise} now={now} />
        ))}
        {groups.tomorrow.length > 0 && <li className="k-tl-split">내일</li>}
        {groups.tomorrow.map((item) => (
          <PromiseItem key={item.id} item={item} time={item.at !== null ? clock(item.at) : ""} actions={promise} now={now} />
        ))}
        {groups.later.length > 0 && <li className="k-tl-split">다음</li>}
        {groups.later.map((item) => (
          <PromiseItem key={item.id} item={item} time={item.at !== null ? shortDate(item.at) : ""} actions={promise} now={now} />
        ))}
        {groups.watching.length > 0 && <li className="k-tl-split">지켜보는 약속</li>}
        {groups.watching.map((item) => (
          <PromiseItem key={item.id} item={item} time="" actions={promise} now={now} />
        ))}

        {appointmentsError ? (
          <li className="k-tl-note is-bad">
            {appointmentsError}
            <button type="button" className="k-link" onClick={onRetryAppointments}>
              다시 시도
            </button>
          </li>
        ) : appointments === null ? (
          <li className="k-tl-note" aria-label="약속을 불러오는 중">
            <RailSkeletonRow />
          </li>
        ) : null}
      </ol>

      {quiet && (
        <div className="k-empty-note">
          <b>오늘은 아직 비어 있어요.</b>
          <span>맡긴 일과 약속이 시간 순서대로 여기 쌓여요.</span>
          <small>“5시에 거래처 회신 확인하라고 알려 줘”처럼 말해 보세요.</small>
        </div>
      )}
      {ended.length > 0 && (
        <p className="k-day-ended">
          최근에 끝난 약속: {ended.slice(0, 3).map((item) => `‘${headline(item.what, 24)}’(${item.state === "cancelled" ? "취소" : "지킴"})`).join(", ")}
        </p>
      )}
    </>
  );
}

/** One grey row while the promises load. */
function RailSkeletonRow() {
  return (
    <Delayed>
      <span className="k-sk-row">
        <Sk w={34} h={10} style={{ justifySelf: "end" }} />
        <Sk w={10} h={10} r="50%" style={{ marginLeft: 4 }} />
        <Sk w="60%" h={12} />
      </span>
    </Delayed>
  );
}

/** "12/5" for a promise beyond tomorrow. */
function shortDate(ms: number): string {
  const date = new Date(ms);
  return `${date.getMonth() + 1}/${date.getDate()}`;
}

function DoneItem({ entry, onOpen }: { entry: DoneEntry; onOpen: () => void }) {
  const outcome = outcomeOf(entry.status);
  const label = outcomeLabel(entry.status);
  const line = entry.line !== label ? headline(entry.line, 60) : "";
  return (
    <li className={`k-ev is-done is-${outcome}`}>
      <span className="k-ev-time num">{clock(entry.at)}</span>
      <i className="k-ev-dot" aria-hidden="true" />
      <div className="k-ev-body">
        <button type="button" className="k-ev-open" onClick={onOpen} title="어떻게 했는지 보기">
          <span className="k-ev-title">{entry.title}</span>
          <small>
            {outcome !== "done" && <em>{label}</em>}
            {outcome !== "done" && line ? " · " : ""}
            {line || (outcome === "done" ? "끝났어요" : "")}
          </small>
        </button>
      </div>
    </li>
  );
}

function LiveView({ taskId, file }: { taskId: string; file: string }) {
  const [url, setUrl] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    pictureUrl(screenPath(taskId, file)).then(
      (value) => live && setUrl(value),
      () => live && setUrl(null),
    );
    return () => {
      live = false;
    };
  }, [taskId, file]);
  if (!url) return null;
  return (
    <div className="k-live-view">
      <img src={url} alt="Kairos가 마지막으로 본 화면" />
      <span className="k-live-tag">
        <i className="k-dot is-working" aria-hidden="true" />
        화면 보는 중
      </span>
    </div>
  );
}

/** The job at work: its name, how far along, the step, his words waiting for it, and controls. */
function NowCard({ line, handlers }: { line: JobLine; handlers: JobHandlers }) {
  const id = line.view.id;
  const progress = line.progress && line.progress.total > 0 ? line.progress : null;
  return (
    <div className={`k-nowcard ${line.waiting ? "is-waiting" : ""}`}>
      {line.view.screen && <LiveView taskId={id} file={line.view.screen} />}
      <p className="k-nowcard-title">{headline(line.view.title, 60)}</p>
      {progress && (
        <div className="k-bar" role="progressbar" aria-label="진행" aria-valuemin={0} aria-valuemax={progress.total} aria-valuenow={progress.finished}>
          <i style={{ transform: `translateX(${Math.round((progress.finished / progress.total) * 100) - 100}%)` }} />
        </div>
      )}
      <p className="k-nowcard-step">
        <span>{line.doing}</span>
        {progress && (
          <b className="num">
            {progress.finished}/{progress.total}
          </b>
        )}
      </p>
      {line.view.queued.length > 0 && (
        <div className="k-told">
          <p className="k-meta">다음 단계에서 전할 말</p>
          <ul>
            {line.view.queued.map((message) => (
              <li key={message.id}>
                <span>{headline(message.text, 60)}</span>
                <button
                  type="button"
                  className="k-icon-btn is-small"
                  onClick={() => handlers.onWithdraw(id, message.id)}
                  aria-label="이 말 전하지 않기"
                  title="아직 전해지지 않았어요. 눌러서 취소해요."
                >
                  <Icon name="x" size={14} />
                </button>
              </li>
            ))}
          </ul>
        </div>
      )}
      <div className="k-nowcard-ctl">
        <button type="button" className="k-link" onClick={() => handlers.onOpen(id)}>
          하는 일 보기
          <Icon name="chevron" size={14} />
        </button>
        <JobControls line={line} onPause={() => handlers.onPause(id)} onResume={() => handlers.onResume(id)} onMove={(by) => handlers.onMove(id, by)} compact />
        <StopButton onStop={() => handlers.onStop(id)} compact />
      </div>
    </div>
  );
}

/** A job not at work: in line, paused, or waiting on him behind the one at work. */
function OtherJob({ line, handlers }: { line: JobLine; handlers: JobHandlers }) {
  const id = line.view.id;
  const queued = line.view.status === "queued";
  return (
    <li className={`k-ev is-job ${line.waiting ? "is-waiting" : ""}`}>
      <span className="k-ev-time">{queued ? "대기" : line.paused ? "쉼" : ""}</span>
      <i className="k-ev-dot" aria-hidden="true" />
      <div className="k-ev-body">
        <button type="button" className="k-ev-open" onClick={() => handlers.onOpen(id)} title="하는 일 보기">
          <span className="k-ev-title">{headline(line.view.title, 40)}</span>
          <small>{line.doing}</small>
        </button>
        {line.view.queued.length > 0 && <small className="k-ev-note">전할 말 {line.view.queued.length}개 · 다시 시작하면 읽어요</small>}
        <div className="k-ev-ctl">
          <JobControls line={line} onPause={() => handlers.onPause(id)} onResume={() => handlers.onResume(id)} onMove={(by) => handlers.onMove(id, by)} compact />
          <StopButton onStop={() => handlers.onStop(id)} label={queued ? "빼기" : "중지"} />
        </div>
      </div>
    </li>
  );
}

/** Tomorrow at 09:00 local, `YYYY-MM-DDTHH:MM`. */
function tomorrowMorning(now: number): string {
  const date = new Date(now + DAY_MS);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}T09:00`;
}

/** One 약속 still to come. Pressed, it opens 미루기, 고치기 and 취소. */
function PromiseItem({ item, time, actions, now }: { item: Appointment; time: string; actions: PromiseActions; now: number }) {
  const [open, setOpen] = useState(false);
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
      setOpen(false);
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
    } finally {
      setBusy(false);
    }
  };
  const detail = [
    item.held ? "조용한 시간이 끝나면 할게요" : null,
    item.every,
    item.watch ? `${item.watch}을 지켜봐요` : null,
    item.snoozed ? "미뤄 둔 약속" : null,
  ].filter(Boolean);
  const toolsId = `k-promise-${item.id}`;
  return (
    <li className={`k-ev is-later ${open ? "is-open" : ""}`}>
      <span className="k-ev-time num">{time}</span>
      <i className="k-ev-dot" aria-hidden="true" />
      <div className="k-ev-body">
        <button
          type="button"
          className="k-ev-open"
          aria-expanded={open}
          aria-controls={toolsId}
          onClick={() => {
            setOpen((value) => !value);
            setMode("idle");
            setError(null);
          }}
        >
          <span className="k-ev-title">{item.what}</span>
          <small>
            {detail.length > 0 ? detail.join(" · ") : "약속"}
            <Icon name="chevron" size={12} />
          </small>
        </button>
        {item.watchError && <small className="k-ev-note is-bad">지켜보지 못하고 있어요: {item.watchError}</small>}
        {open && (
          <div className="k-promise-tools" id={toolsId}>
            {mode === "idle" && (
              <>
                {item.at !== null && (
                  <button type="button" className="k-link" onClick={() => setMode("snooze")}>
                    미루기
                  </button>
                )}
                <button
                  type="button"
                  className="k-link"
                  onClick={() => {
                    setWhat(item.what);
                    setWhen(item.when ?? "");
                    setMode("edit");
                  }}
                >
                  고치기
                </button>
                <button type="button" className="k-link" onClick={() => setMode("cancel")}>
                  취소
                </button>
              </>
            )}
            {mode === "snooze" && (
              <>
                <button type="button" className="k-btn is-small" disabled={busy} onClick={() => void act(() => actions.snooze(item.id, { minutes: 60 }))}>
                  1시간 뒤
                </button>
                <button type="button" className="k-btn is-small" disabled={busy} onClick={() => void act(() => actions.snooze(item.id, { until: tomorrowMorning(now) }))}>
                  내일 오전 9시
                </button>
                <button type="button" className="k-link" onClick={() => setMode("idle")}>
                  그대로 두기
                </button>
              </>
            )}
            {mode === "cancel" && (
              <>
                <button type="button" className="k-btn is-small is-armed" disabled={busy} onClick={() => void act(() => actions.cancel(item.id))}>
                  정말 취소
                </button>
                <button type="button" className="k-link" onClick={() => setMode("idle")}>
                  두기
                </button>
              </>
            )}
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
                  <textarea value={what} onChange={(event) => setWhat(event.target.value)} maxLength={2000} autoFocus />
                </label>
                {item.when !== null && (
                  <label>
                    시각
                    <input type="datetime-local" value={when} onChange={(event) => setWhen(event.target.value)} />
                  </label>
                )}
                <div className="k-acts">
                  <button type="submit" className="k-btn is-small is-primary" disabled={busy || what.trim() === ""}>
                    저장
                  </button>
                  <button type="button" className="k-btn is-small" onClick={() => setMode("idle")}>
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
          </div>
        )}
      </div>
    </li>
  );
}

// ---------------------------------------------------------------------------------------
// The day's head and foot: the date, and what was spent today against the daily limit.

export function DayHead({ now }: { now: number }) {
  return (
    <header className="k-day-head">
      <h2>오늘</h2>
      <p className="num">{dayLabel(now, now)}</p>
    </header>
  );
}

/** 오늘 쓴 돈 against the daily limit; pressed, it opens 모델과 예산. */
export function SpendMeter({ usage, info, onOpen }: { usage: Usage | null; info: Info | null; onOpen: () => void }) {
  const rate = usage?.won_per_usd || info?.won_per_usd || 0;
  const limit = (usage?.daily_limit_usd ?? info?.daily_usd ?? 0) * rate;
  const spent = (usage?.today_usd ?? 0) * rate;
  const share = limit > 0 ? Math.min(1, spent / limit) : 0;
  const reached = usage !== null && limit > 0 && spent >= limit;
  return (
    <button type="button" className={`k-spend-meter ${reached ? "is-reached" : ""}`} onClick={onOpen} title="모델과 예산 열기">
      {usage ? (
        <span>
          오늘 쓴 돈 <b className="num">{won(usage.today_usd, rate)}</b>
          {limit > 0 && <span className="num"> / 하루 {Math.round(limit).toLocaleString("ko-KR")}원</span>}
        </span>
      ) : (
        <span>모델과 예산</span>
      )}
      {usage && limit > 0 && (
        <span className="k-bar" role="meter" aria-label="하루 한도 중 오늘 쓴 몫" aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(share * 100)}>
          <i style={{ transform: `translateX(${Math.max(share > 0 ? 2 : 0, Math.round(share * 100)) - 100}%)` }} />
        </span>
      )}
    </button>
  );
}

/** A slim strip above the composer while something waits on him. */
export function Tray({ needs, short = false, onJump }: { needs: Need[]; short?: boolean; onJump: (need: Need) => void }) {
  const first = needs[0];
  if (!first) return null;
  return (
    <div className="k-tray" role="status">
      <b>
        {short ? "확인" : "확인 기다리는 일"} <span className="num">{needs.length}</span>
      </b>
      <span className="k-tray-title">{first.title}</span>
      <button type="button" className="k-btn is-small" onClick={() => onJump(first)}>
        보기
      </button>
    </div>
  );
}
