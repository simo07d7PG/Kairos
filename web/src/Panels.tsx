// Who is there and what it is doing (presence, 지금 하는 일), and what waits on the owner
// (확인이 필요해요). The needs panel is an index: each entry jumps to the message that raised
// it, which is the only place to answer.

import { useEffect, useState } from "react";
import { pictureUrl, screenPath } from "./api";
import { formatSize } from "./format";
import { Icon, type IconName } from "./icons";
import { Mark } from "./Mark";
import { workFileTarget, type PreviewTarget } from "./previewKind";
import { clock, headline, outcomeLabel, outcomeOf, type Job, type LastJob, type Need, type NeedKind, type Outcome } from "./conversation";
import type { TaskSummary } from "./types";
import { displayTitle } from "./format";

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
  job: Job | null;
  /** Other conversations that are running or waiting on the owner. */
  others: readonly TaskSummary[];
  needs: number;
  last: Outcome | null;
  hasThread: boolean;
}): PresenceState {
  const { job } = input;
  if (input.loading) return { mood: "loading", state: "연결하는 중", saying: "잠시만요, 연결하고 있어요." };
  if (input.offline)
    return { mood: "offline", state: "연결 끊김", saying: "서버와 연결이 끊겼어요. 다시 이어지면 바로 보여 드릴게요." };
  if (!input.hasKey) return { mood: "nokey", state: "API 키가 필요해요", saying: "일을 시작하려면 Claude API 키가 필요해요." };
  if (job?.waiting === "approval")
    return { mood: "approval", state: "허락을 기다려요", saying: "허락해 주실 게 있어요. 확인해 주시면 이어서 할게요." };
  if (job?.waiting === "question")
    return { mood: "question", state: "답을 기다려요", saying: "여쭤본 게 있어요. 답해 주시면 이어서 할게요." };
  if (job) {
    const step = job.progress?.current;
    return { mood: "working", state: "일하는 중", saying: step ? `지금은 ‘${headline(step, 40)}’ 단계예요.` : `지금은 ${job.doing}.` };
  }
  const waitingElsewhere = input.others.find((task) => task.status === "waiting_approval" || task.status === "waiting_answer");
  if (waitingElsewhere) {
    const what = waitingElsewhere.status === "waiting_approval" ? "허락" : "답";
    return { mood: waitingElsewhere.status === "waiting_approval" ? "approval" : "question", state: `${what}을 기다려요`, saying: `다른 대화에서 ${what}을 기다리고 있어요.` };
  }
  if (input.others.length > 0) {
    const scheduled = input.others.every((task) => task.origin === "scheduled");
    return { mood: "working", state: "일하는 중", saying: scheduled ? "약속했던 일을 하고 있어요." : "다른 대화에서 맡기신 일을 하고 있어요." };
  }
  if (input.needs > 0) return { mood: "idle", state: "기다리는 중", saying: `확인해 주실 게 ${input.needs}개 있어요.` };
  if (!input.hasThread) return { mood: "idle", state: "기다리는 중", saying: "아직 맡기신 일이 없어요." };
  switch (input.last) {
    case "done":
      return { mood: "idle", state: "기다리는 중", saying: "말씀하신 일은 끝냈어요." };
    case "stopped":
      return { mood: "idle", state: "기다리는 중", saying: "하던 일은 멈춰 두었어요." };
    case "failed":
      return { mood: "idle", state: "기다리는 중", saying: "지난 일은 끝내지 못했어요." };
    default:
      return { mood: "idle", state: "기다리는 중", saying: "지금은 하는 일이 없어요." };
  }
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

function StopButton({ onStop }: { onStop: () => void }) {
  const [armed, setArmed] = useState(false);
  useEffect(() => {
    if (!armed) return;
    const timer = setTimeout(() => setArmed(false), 4000);
    return () => clearTimeout(timer);
  }, [armed]);
  return (
    <button
      type="button"
      className={`k-btn is-small ${armed ? "is-armed" : ""}`}
      onClick={() => {
        if (armed) {
          setArmed(false);
          onStop();
        } else setArmed(true);
      }}
    >
      <Icon name="stop" size={14} />
      {armed ? "한 번 더 누르면 멈춰요" : "중지"}
    </button>
  );
}

export function NowPanel({
  threadId,
  job,
  last,
  others,
  queued,
  upcoming,
  onStop,
  onShow,
  onShowLast,
  onOpenTask,
  onPreview,
}: {
  threadId: string | null;
  job: Job | null;
  /** Shown while nothing runs: the last finished piece of work. */
  last: LastJob | null;
  onShowLast: (anchor: string) => void;
  others: TaskSummary[];
  queued: number;
  upcoming: { name: string; pending: boolean }[];
  onStop: (taskId: string) => void;
  onShow: () => void;
  onOpenTask: (taskId: string) => void;
  onPreview: (taskId: string, target: PreviewTarget) => void;
}) {
  const [filesOpen, setFilesOpen] = useState(false);
  const nothing = !job && others.length === 0 && queued === 0 && upcoming.length === 0;
  return (
    <section className="k-now" aria-labelledby="k-now-title">
      <h2 id="k-now-title" className="k-label">
        지금 하는 일
      </h2>
      {job && threadId && (
        <article className={`k-job ${job.waiting ? "is-waiting" : ""}`}>
          {job.screen && <LiveView taskId={threadId} file={job.screen} />}
          <div className="k-job-in">
            <div className="k-job-top">
              <h3>
                <button type="button" className="k-job-open" onClick={onShow}>
                  {job.title}
                </button>
              </h3>
              {job.startedAt !== null && <span className="k-meta num">{clock(job.startedAt)} 시작</span>}
            </div>
            <p className="k-job-step">
              <span>{job.waiting === "approval" ? "허락을 기다리고 있어요" : job.waiting === "question" ? "답을 기다리고 있어요" : job.progress?.current ? headline(job.progress.current, 40) : job.doing}</span>
              {job.progress && job.progress.total > 0 && (
                <b className="num">
                  {job.progress.finished}/{job.progress.total}
                </b>
              )}
            </p>
            {job.progress && job.progress.total > 0 && (
              <div
                className="k-bar"
                role="progressbar"
                aria-label="진행"
                aria-valuemin={0}
                aria-valuemax={job.progress.total}
                aria-valuenow={job.progress.finished}
              >
                <i style={{ width: `${Math.round((job.progress.finished / job.progress.total) * 100)}%` }} />
              </div>
            )}
            <div className="k-job-ctl">
              <StopButton onStop={() => onStop(threadId)} />
              <button type="button" className="k-link" onClick={onShow}>
                대화에서 보기
                <Icon name="chevron" size={14} />
              </button>
            </div>
            {job.files.length > 0 && (
              <div className="k-job-files">
                <button type="button" className="k-link" aria-expanded={filesOpen} onClick={() => setFilesOpen((value) => !value)}>
                  바꾼 파일 <span className="num">{job.files.length}</span>개
                  <Icon name="chevron" size={14} />
                </button>
                {filesOpen && (
                  <ul>
                    {job.files.map((file) => {
                      const name = file.relative.split("/").pop() || file.relative;
                      return (
                        <li key={file.path}>
                          <button type="button" className="k-file-row" onClick={() => onPreview(threadId, workFileTarget(name, file.path, file.size))}>
                            <Icon name="file" size={16} />
                            <span>{name}</span>
                            <small className="num">{formatSize(file.size)}</small>
                          </button>
                        </li>
                      );
                    })}
                  </ul>
                )}
              </div>
            )}
          </div>
        </article>
      )}
      {others.map((task) => (
        <article key={task.id} className="k-job is-other">
          <Icon name="clock" size={18} />
          <div>
            <h3>
              <button type="button" className="k-job-open" onClick={() => onOpenTask(task.id)}>
                {headline(displayTitle(task), 40)}
              </button>
            </h3>
            <p className="k-meta">
              {task.status === "waiting_approval" ? "허락을 기다려요" : task.status === "waiting_answer" ? "답을 기다려요" : "함께 하는 중"}
              {task.origin === "scheduled" ? " · 약속한 일" : ""}
            </p>
          </div>
          <StopButton onStop={() => onStop(task.id)} />
        </article>
      ))}
      {queued > 0 && (
        <article className="k-job is-queued">
          <Icon name="talk" size={18} />
          <div>
            <h3>전할 말 {queued}개</h3>
            <p className="k-meta">{job ? "하던 걸 마치는 대로 전할게요" : "다음에 시작할 때 함께 전할게요"}</p>
          </div>
        </article>
      )}
      {upcoming.map((item) => (
        <article key={item.name} className="k-job is-queued">
          <Icon name="clock" size={18} />
          <div>
            <h3>{item.name}</h3>
            <p className="k-meta">{item.pending ? "차례를 기다려요" : "곧 시작해요"}</p>
          </div>
        </article>
      ))}
      {nothing && <p className="k-empty">지금은 하는 일이 없어요.</p>}
      {!job && last && (
        <>
          <h2 className="k-label k-label-sub">마지막으로 한 일</h2>
          <article className={`k-job is-last is-${outcomeOf(last.status)}`}>
            <div className="k-job-in">
              <h3>
                <button type="button" className="k-job-open" onClick={() => onShowLast(last.anchor)}>
                  {last.title}
                </button>
              </h3>
              <p className="k-job-outcome">
                <b>{outcomeLabel(last.status)}</b>
                {last.line !== outcomeLabel(last.status) && <span>{headline(last.line, 70)}</span>}
              </p>
              <div className="k-job-ctl">
                <button type="button" className="k-link" onClick={() => onShowLast(last.anchor)}>
                  대화에서 보기
                  <Icon name="chevron" size={14} />
                </button>
              </div>
            </div>
          </article>
        </>
      )}
    </section>
  );
}

const NEED_LABEL: Record<NeedKind, { label: string; icon: IconName; action: string }> = {
  approval: { label: "허락", icon: "stamp", action: "대화에서 답하기" },
  question: { label: "질문", icon: "ask", action: "대화에서 답하기" },
  review: { label: "결과 확인", icon: "eye", action: "대화에서 보기" },
  change: { label: "보호 파일", icon: "shield", action: "대화에서 보기" },
  elsewhere: { label: "다른 대화", icon: "talk", action: "열어서 답하기" },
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
              <li key={need.key}>
                <button type="button" className={`k-need ${index === 0 ? "is-first" : ""}`} onClick={() => onJump(need)}>
                  <span className="k-need-kind">
                    <Icon name={label.icon} size={15} />
                    {label.label}
                    {need.sub && <span className="k-need-sub">· {need.sub}</span>}
                    {need.at !== null && <time className="num">{clock(need.at)}</time>}
                  </span>
                  <span className="k-need-title">{need.title}</span>
                  <span className="k-need-go">
                    {label.action}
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
