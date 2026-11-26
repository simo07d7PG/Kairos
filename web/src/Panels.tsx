// Who is there and what it is doing (presence, 지금 하는 일), and what waits on the owner
// (확인이 필요해요). Both read the server's live state; the needs panel is an index whose
// entries jump to the card in the thread, which is the only place to answer.

import { useEffect, useState } from "react";
import { pictureUrl, screenPath } from "./api";
import { Icon, type IconName } from "./icons";
import { Mark } from "./Mark";
import { clock, headline, type JobLine, type Need } from "./threadView";
import { JobControls, StopButton } from "./Thread";

export type Mood = "loading" | "offline" | "nokey" | "working" | "approval" | "question" | "idle";

export interface PresenceState {
  mood: Mood;
  /** Two or three words for the state line. */
  state: string;
  /** What Kairos would say about itself right now: only true statements. */
  saying: string;
}

export function presenceOf(input: {
  loading: boolean;
  offline: boolean;
  hasKey: boolean;
  /** The desk is answering. */
  answering: boolean;
  jobs: readonly JobLine[];
  needs: readonly Need[];
  empty: boolean;
}): PresenceState {
  if (input.loading) return { mood: "loading", state: "연결하는 중", saying: "잠시만요, 연결하고 있어요." };
  if (input.offline)
    return { mood: "offline", state: "연결 끊김", saying: "서버와 연결이 끊겼어요. 다시 이어지면 바로 보여 드릴게요." };
  if (!input.hasKey) return { mood: "nokey", state: "API 키가 필요해요", saying: "일을 시작하려면 Claude API 키가 필요해요." };
  const working = input.jobs.find((line) => line.view.status === "running");
  const approval = input.needs.find((need) => need.kind !== "question");
  const question = input.needs.find((need) => need.kind === "question");
  if (working) {
    const more = input.needs.length > 0 ? ` 확인해 주실 게 ${input.needs.length}개 있어요.` : "";
    const now = working.view.pausing ? `${working.doing}.` : `지금은 ${working.doing}.`;
    return { mood: "working", state: "일하는 중", saying: `‘${headline(working.view.title, 30)}’ 일을 하고 있어요. ${now}${more}` };
  }
  if (approval) return { mood: "approval", state: "허락을 기다려요", saying: "허락해 주실 게 있어요. 확인해 주시면 이어서 할게요." };
  if (question) return { mood: "question", state: "답을 기다려요", saying: "여쭤본 게 있어요. 답해 주시면 이어서 할게요." };
  if (input.answering) return { mood: "working", state: "답하는 중", saying: "말씀을 읽고 답하고 있어요." };
  const queued = input.jobs.filter((line) => line.view.status === "queued").length;
  if (queued > 0) return { mood: "idle", state: "기다리는 중", saying: `차례를 기다리는 일이 ${queued}개 있어요.` };
  if (input.empty) return { mood: "idle", state: "기다리는 중", saying: "아직 맡기신 일이 없어요." };
  return { mood: "idle", state: "기다리는 중", saying: "지금은 하는 일이 없어요." };
}

export function Presence({ presence, compact = false }: { presence: PresenceState; compact?: boolean }) {
  return (
    <div className={`k-who ${compact ? "is-compact" : ""}`}>
      <Mark size={compact ? 40 : 56} className={`k-who-mark ${presence.mood === "working" ? "is-live" : ""}`} />
      <div className="k-who-text">
        <p className="k-who-name">Kairos</p>
        <p className="k-state">
          <i className={`k-dot is-${presence.mood}`} aria-hidden="true" />
          <span>{presence.state}</span>
        </p>
      </div>
    </div>
  );
}

export function Saying({ presence }: { presence: PresenceState }) {
  return (
    <p className="k-saying" aria-live="polite">
      {presence.saying}
    </p>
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

export interface JobHandlers {
  onStop: (job: string) => void;
  onOpen: (job: string) => void;
  onPause: (job: string) => void;
  onResume: (job: string) => void;
  onMove: (job: string, by: number) => void;
  /** Takes back words of his that wait for a job. */
  onWithdraw: (job: string, message: number) => void;
}

export function NowPanel({
  jobs,
  upcoming,
  onStop,
  onOpen,
  onPause,
  onResume,
  onMove,
  onWithdraw,
}: {
  jobs: JobLine[];
  /** Promises that wait out quiet hours or come within the hour. */
  upcoming: { key: number; name: string; note: string }[];
} & JobHandlers) {
  const [first, ...rest] = jobs;
  const working = first && first.view.status !== "queued" && first.view.status !== "paused" ? first : null;
  const others = working ? rest : jobs;
  const nothing = jobs.length === 0 && upcoming.length === 0;
  return (
    <section className="k-now" aria-labelledby="k-now-title">
      <h2 id="k-now-title" className="k-label">
        지금 하는 일
      </h2>
      {working && (
        <article className={`k-job ${working.waiting ? "is-waiting" : ""}`}>
          {working.view.screen && <LiveView taskId={working.view.id} file={working.view.screen} />}
          <div className="k-job-in">
            <div className="k-job-top">
              <h3>
                <button type="button" className="k-job-open" onClick={() => onOpen(working.view.id)}>
                  {headline(working.view.title, 60)}
                </button>
              </h3>
              {working.view.started_at && <span className="k-meta num">{clock(Date.parse(working.view.started_at))} 시작</span>}
            </div>
            <p className="k-job-step">
              <span>{working.doing}</span>
              {working.progress && working.progress.total > 0 && (
                <b className="num">
                  {working.progress.finished}/{working.progress.total}
                </b>
              )}
            </p>
            {working.progress && working.progress.total > 0 && (
              <div
                className="k-bar"
                role="progressbar"
                aria-label="진행"
                aria-valuemin={0}
                aria-valuemax={working.progress.total}
                aria-valuenow={working.progress.finished}
              >
                <i style={{ width: `${Math.round((working.progress.finished / working.progress.total) * 100)}%` }} />
              </div>
            )}
            {working.view.queued.length > 0 && (
              <div className="k-told">
                <p className="k-meta">전할 말 {working.view.queued.length}개 · 다음 단계에서 읽어요</p>
                <ul>
                  {working.view.queued.map((message) => (
                    <li key={message.id}>
                      <span>{headline(message.text, 60)}</span>
                      <button
                        type="button"
                        className="k-icon-btn is-small"
                        onClick={() => onWithdraw(working.view.id, message.id)}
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
            <div className="k-job-ctl">
              <JobControls
                line={working}
                onPause={() => onPause(working.view.id)}
                onResume={() => onResume(working.view.id)}
                onMove={(by) => onMove(working.view.id, by)}
              />
              <StopButton onStop={() => onStop(working.view.id)} />
              <button type="button" className="k-link" onClick={() => onOpen(working.view.id)}>
                하는 일 보기
                <Icon name="chevron" size={14} />
              </button>
            </div>
          </div>
        </article>
      )}
      {others.map((line) => (
        <article key={line.view.id} className={`k-job is-other ${line.view.status === "queued" || line.paused ? "is-queued" : ""}`}>
          <Icon name={line.paused ? "pause" : line.view.status === "queued" ? "clock" : line.waiting === "question" ? "ask" : "stamp"} size={18} />
          <div>
            <h3>
              <button type="button" className="k-job-open" onClick={() => onOpen(line.view.id)}>
                {headline(line.view.title, 40)}
              </button>
            </h3>
            <p className="k-meta">{line.doing}</p>
            {line.view.queued.length > 0 && <p className="k-meta">전할 말 {line.view.queued.length}개 · 다시 시작하면 읽어요</p>}
            <div className="k-job-ctl">
              <JobControls
                line={line}
                onPause={() => onPause(line.view.id)}
                onResume={() => onResume(line.view.id)}
                onMove={(by) => onMove(line.view.id, by)}
              />
              <StopButton onStop={() => onStop(line.view.id)} label={line.view.status === "queued" ? "빼기" : "중지"} />
            </div>
          </div>
        </article>
      ))}
      {upcoming.map((item) => (
        <article key={item.key} className="k-job is-queued">
          <Icon name="clock" size={18} />
          <div>
            <h3>약속 · {item.name}</h3>
            <p className="k-meta">{item.note}</p>
          </div>
        </article>
      ))}
      {nothing && <p className="k-empty">지금은 하는 일이 없어요.</p>}
    </section>
  );
}

const NEED_LABEL: Record<Need["kind"], { label: string; icon: IconName }> = {
  approval: { label: "허락", icon: "stamp" },
  question: { label: "질문", icon: "ask" },
  checkpoint: { label: "계속할지", icon: "clock" },
  report: { label: "결과 확인", icon: "eye" },
  proposal: { label: "맞는지", icon: "bookmark" },
  skill: { label: "배운 방법", icon: "bookmark" },
};

export function NeedsPanel({ needs, onJump }: { needs: Need[]; onJump: (need: Need) => void }) {
  return (
    <section className="k-needs" aria-labelledby="k-needs-title">
      <header className="k-needs-head">
        <h2 id="k-needs-title">{needs.length > 0 ? "확인이 필요해요" : "확인할 게 없어요"}</h2>
        {needs.length > 0 && <b className="k-count num">{needs.length}</b>}
      </header>
      {needs.length > 0 ? (
        <ol className="k-need-list">
          {needs.map((need, index) => {
            const label = NEED_LABEL[need.kind];
            return (
              <li key={`${need.kind}-${need.id}`}>
                <button type="button" className={`k-need ${index === 0 ? "is-first" : ""}`} onClick={() => onJump(need)}>
                  <span className="k-need-kind">
                    <Icon name={label.icon} size={15} />
                    {label.label}
                    {need.jobTitle && <span className="k-need-sub">· {headline(need.jobTitle, 24)}</span>}
                    {need.at > 0 && <time className="num">{clock(need.at)}</time>}
                  </span>
                  <span className="k-need-title">{need.title}</span>
                  <span className="k-need-go">
                    {need.kind === "report" ? "대화에서 보기" : "대화에서 답하기"}
                    <Icon name="arrowDown" size={14} />
                  </span>
                </button>
              </li>
            );
          })}
        </ol>
      ) : (
        <p className="k-empty">새로 생기면 여기에 바로 보여 드릴게요.</p>
      )}
    </section>
  );
}
