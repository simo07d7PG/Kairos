// The thread: the owner's words, Kairos's answers, and the cards the host draws for jobs (a
// job taken on, its questions, approvals and report), each at the time it happened. A
// resolved card folds to one line with its seal. Steps wait behind "어떻게 했는지".

import { useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { particle, useAddress } from "./address";
import { AuthError, api, type SuggestionAnswer } from "./api";
import { SentAttachments } from "./Attachments";
import { AutoApprovedLine, CardHead, type Tone } from "./Cards";
import { ChangeActions } from "./ChangeActions";
import { CopyButton } from "./CodeBlock";
import { DecisionCard } from "./Decision";
import { EraseButton } from "./Erase";
import { ExtensionDraftCard } from "./Extensions";
import { MISMATCH_LABEL } from "./format";
import { Icon } from "./icons";
import { Markdown } from "./Markdown";
import { Seal } from "./Mark";
import { planProgress, type PlanStep } from "./plan";
import { PlanSummary } from "./PlanView";
import { attachmentTarget, workFileTarget, type PreviewTarget } from "./previewKind";
import { ScreenStrip } from "./Screens";
import { OlderSkeleton } from "./Skeleton";
import { StepList } from "./Steps";
import {
  cardAnchor,
  clock,
  dayKey,
  dayLabel,
  doingDetail,
  doingOf,
  headline,
  jobAnchor,
  jobLines,
  needsLook,
  outcomeLabel,
  outcomeOf,
  reportAnchor,
  wordAnchor,
  type Message,
  type Outcome,
} from "./threadView";
import type { Item, Step } from "./timeline";
import { ACTIVE, RESUMABLE, type AttachmentInfo, type ChangedFile, type Remember, type ReportView, type Status, type ThreadState } from "./types";
import { UndoBar } from "./Undo";

/** The thread's own attachments and files are served under this id. */
export const THREAD = "thread";

/** Tools that have their own message, so they are not listed as steps. */
const CARD_TOOLS: ReadonlySet<string> = new Set(["ask_user", "update_plan", "report", "propose", "build_extension"]);

export interface ThreadActions {
  approve: (id: number, approved: boolean, choice?: { grant?: boolean; remember?: Remember }) => void;
  /** Puts the composer in reply mode for this question. */
  reply: (id: number, question: string) => void;
  skip: (id: number) => void;
  openJob: (job: string) => void;
  stop: (job: string) => void;
  pause: (job: string) => void;
  resume: (job: string) => void;
  /** One place earlier (-1) or later (1) in line. */
  move: (job: string, by: number) => void;
  /** 되돌리기: takes a report's changes back. */
  undo: (key: string) => Promise<unknown>;
  /** He has seen a report. */
  reviewed: (job: string) => void;
  preview: (taskId: string, target: PreviewTarget) => void;
  openScreen: (taskId: string, file: string, all: string[]) => void;
  /** He takes a promise back. */
  cancelPromise: (id: number) => void;
  /** He takes back what Kairos just kept (취소 on "기억해 둠"). */
  cancelRemembered: (id: string) => void;
  /** His word on a line the daily consolidation proposed. */
  answerProposal: (id: number, accept: boolean) => void;
  /** [저장] or not on a skill drafted after a long job. */
  answerSkillDraft: (id: number, save: boolean) => void;
  /** 하기, 나중에 or 그만 on one proposed step. */
  answerSuggestion: (id: number, answer: SuggestionAnswer) => void;
  /** 추가 or 안 함 on an extension Kairos drafted. */
  answerExtensionDraft: (id: number, answer: "add" | "dismiss") => void;
  /** 고치기 on a draft: his words go to Kairos, which drafts it again. */
  reviseExtensionDraft: (id: number, text: string) => Promise<unknown>;
  /** He takes back a goal Kairos kept (취소 on "목표로 둠"). */
  cancelGoal: (id: number) => void;
  /** Opens the 기억 tab, to correct a line. */
  openMemory: () => void;
  /** Opens 설정 › 연결. */
  openConnections: () => void;
  /** Opens 설정 › 모델과 예산, to change a limit. */
  openBudget: () => void;
  /** Erases a message of his or a turn of the desk (by its first seq); 되돌리기 brings it back. */
  erase: (seq: number) => void;
  /** Sets how Kairos addresses him (되돌리기 on a change Kairos made). */
  setAddress: (address: string) => void;
}

/** Words he sent while the server was away; they go when it is back. */
export interface QueuedWords {
  id: number;
  text: string;
  /** Why the last try failed; it waits for 다시 보내기. */
  failed: string | null;
}

interface Props {
  messages: Message[];
  state: ThreadState | null;
  hasMore: boolean;
  loadingOlder: boolean;
  onLoadOlder: () => void;
  dataDir: string | null;
  actions: ThreadActions;
  /** The promises still kept, so only those offer 취소. */
  keeping: ReadonlySet<number>;
  /** The question card the composer currently answers. */
  replying: number | null;
  /** An anchor to scroll to and flash, with a nonce so the same one can be asked again. */
  focus: { anchor: string; nonce: number } | null;
  onFocused: () => void;
  /** Shown when the thread is empty. */
  empty: ReactNode;
  /** His words waiting for the connection, faded at the end. */
  queued?: QueuedWords[];
  onRetryQueued?: (id: number) => void;
  onDropQueued?: (id: number) => void;
}

export function Thread({
  messages,
  state,
  hasMore,
  loadingOlder,
  onLoadOlder,
  dataDir,
  actions,
  keeping,
  replying,
  focus,
  onFocused,
  empty,
  queued = [],
  onRetryQueued,
  onDropQueued,
}: Props) {
  const scroller = useRef<HTMLDivElement>(null);
  const stick = useRef(true);
  // Until then a jump's smooth scroll is under way, and passing near the bottom does not stick.
  const jumping = useRef(0);
  const height = useRef(0);
  const [showJump, setShowJump] = useState(false);
  const [now, setNow] = useState(() => Date.now());

  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 60_000);
    return () => clearInterval(timer);
  }, []);

  // Stays at the bottom while new messages come; an older page keeps the view where it was.
  const firstSeq = messages[0]?.seq ?? 0;
  const lastFirst = useRef(firstSeq);
  useLayoutEffect(() => {
    const element = scroller.current;
    if (!element) return;
    if (firstSeq < lastFirst.current && height.current > 0) {
      element.scrollTop += element.scrollHeight - height.current;
    } else if (stick.current) {
      element.scrollTop = element.scrollHeight;
    }
    lastFirst.current = firstSeq;
    height.current = element.scrollHeight;
  }, [messages, state, firstSeq]);

  const focused = useRef(onFocused);
  focused.current = onFocused;
  useEffect(() => {
    if (!focus) return;
    const timer = setTimeout(() => {
      focused.current();
      const target = document.getElementById(focus.anchor);
      if (!target) return;
      stick.current = false;
      jumping.current = Date.now() + 1200;
      target.scrollIntoView({ block: "center", behavior: "smooth" });
      target.querySelector<HTMLElement>("button:not([disabled]), summary")?.focus({ preventScroll: true });
    }, 60);
    return () => clearTimeout(timer);
  }, [focus]);

  const open = useMemo(() => new Set((state?.pending ?? []).map((card) => card.id)), [state]);
  const typed = useMemo(() => new Set((state?.pending ?? []).filter((card) => card.typed).map((card) => card.id)), [state]);
  const jobs = useMemo(() => new Map(jobLines(state).map((line) => [line.view.id, line])), [state]);
  const reports = useMemo(() => {
    const last = new Map<string, Extract<Message, { kind: "report" }>>();
    for (const message of messages) if (message.kind === "report") last.set(message.job, message);
    return last;
  }, [messages]);

  // The last plan seen for each job, so a report can say how far the job got.
  const plans = useRef(new Map<string, PlanStep[]>());
  for (const job of state?.jobs ?? []) if (job.plan.length > 0) plans.current.set(job.id, job.plan);

  function onScroll() {
    const element = scroller.current;
    if (!element) return;
    // Near the top an older page loads by itself.
    if (hasMore && !loadingOlder && element.scrollTop < 120 && element.scrollHeight > element.clientHeight) onLoadOlder();
    const near = element.scrollHeight - element.scrollTop - element.clientHeight < 96;
    stick.current = near && Date.now() > jumping.current;
    height.current = element.scrollHeight;
    setShowJump((current) => (current === !near ? current : !near));
  }

  const deskBusy = state?.desk.busy ?? false;
  const lastDesk = [...messages].reverse().find((message) => message.kind === "desk");
  const deskOpen = lastDesk?.kind === "desk" && !lastDesk.finished ? lastDesk : null;
  const nodes: ReactNode[] = [];
  let shownDay: string | null = null;
  for (const message of messages) {
    const day = dayKey(message.at);
    if (message.at > 0 && day !== shownDay) {
      shownDay = day;
      nodes.push(
        <p key={`day-${message.key}`} className="k-day" role="separator">
          <Icon name="today" size={16} />
          {dayLabel(message.at, now)}
        </p>,
      );
    }
    switch (message.kind) {
      case "owner":
        nodes.push(
          <OwnerMessage
            key={message.key}
            text={message.text}
            attachments={message.attachments}
            at={message.at}
            onPreview={(item) => actions.preview(THREAD, attachmentTarget(item.name, item.size, THREAD, dataDir))}
            onErase={() => actions.erase(message.seq)}
          />,
        );
        break;
      case "desk": {
        const live = deskBusy && message === deskOpen;
        nodes.push(
          <DeskMessage key={message.key} message={message} live={live} doing={doingOf(state?.desk.step)} detail={doingDetail(state?.desk.step)} actions={actions} />,
        );
        break;
      }
      case "job": {
        const line = jobs.get(message.job);
        nodes.push(
          <Slot key={message.key}>
          <JobCard
            message={message}
            line={line ?? null}
            report={reports.get(message.job) ?? null}
            onOpen={() => actions.openJob(message.job)}
            onStop={() => actions.stop(message.job)}
            onPause={() => actions.pause(message.job)}
            onResume={() => actions.resume(message.job)}
            onMove={(by) => actions.move(message.job, by)}
          />
          </Slot>,
        );
        break;
      }
      case "jobline":
        nodes.push(<JobLineView key={message.key} message={message} />);
        break;
      case "approval":
        nodes.push(
          <Slot key={message.key}>
          <DecisionCard
            message={message}
            anchor={cardAnchor(message.id)}
            waiting={message.resolved === null && open.has(message.id)}
            typed={typed.has(message.id)}
            jobTitle={message.jobTitle}
            onAnswer={(approved, choice) => actions.approve(message.id, approved, choice)}
          />
          </Slot>,
        );
        break;
      case "question":
        nodes.push(
          <Slot key={message.key}>
          <QuestionMessage
            message={message}
            waiting={message.resolved === null && open.has(message.id)}
            replying={replying === message.id}
            onReply={() => actions.reply(message.id, message.question)}
            onSkip={() => actions.skip(message.id)}
          />
          </Slot>,
        );
        break;
      case "report": {
        const active = jobs.has(message.job);
        const latest = reports.get(message.job) === message;
        nodes.push(
          <Slot key={message.key}>
          <ReportMessage
            message={message}
            canResume={latest && !active && RESUMABLE.has(message.status)}
            canReview={latest && !active && !message.reviewed && needsLook(message.status)}
            plan={latest ? (plans.current.get(message.job) ?? null) : null}
            onLimits={actions.openBudget}
            onResume={() => actions.resume(message.job)}
            onOpen={() => actions.openJob(message.job)}
            onPreview={(target) => actions.preview(message.job, target)}
            onUndo={actions.undo}
            onReviewed={() => actions.reviewed(message.job)}
          />
          </Slot>,
        );
        break;
      }
      case "note":
        nodes.push(
          <Slot key={message.key}>
            <div className="k-card k-note" role="note">
              <CardHead chip="알림" title={message.title} sub={message.jobTitle} at={message.at} />
              {message.body && <p className="k-card-body">{message.body}</p>}
            </div>
          </Slot>,
        );
        break;
      case "tamper":
        nodes.push(
          <Slot key={message.key}>
            <ChangeMessage message={message} />
          </Slot>,
        );
        break;
      case "promise":
        nodes.push(
          <Slot key={message.key}>
            <PromiseMessage message={message} kept={keeping.has(message.id)} onCancel={() => actions.cancelPromise(message.id)} />
          </Slot>,
        );
        break;
      case "returned":
        nodes.push(<ReturnedLine key={message.key} message={message} />);
        break;
      case "remembered":
        nodes.push(
          <Slot key={message.key}>
            <RememberedMessage message={message} onCancel={() => actions.cancelRemembered(message.id)} />
          </Slot>,
        );
        break;
      case "proposal":
        nodes.push(
          <Slot key={message.key}>
            <ProposalCard message={message} onAnswer={(accept) => actions.answerProposal(message.id, accept)} />
          </Slot>,
        );
        break;
      case "suggestions":
        nodes.push(
          <Slot key={message.key}>
            <SuggestionsCard message={message} onAnswer={actions.answerSuggestion} />
          </Slot>,
        );
        break;
      case "goal":
        nodes.push(
          <Slot key={message.key}>
            <GoalMessage message={message} onCancel={() => actions.cancelGoal(message.id)} />
          </Slot>,
        );
        break;
      case "skill":
        nodes.push(
          <Slot key={message.key}>
            <SkillDraftCard message={message} onAnswer={(save) => actions.answerSkillDraft(message.id, save)} />
          </Slot>,
        );
        break;
      case "extension":
        nodes.push(
          <Slot key={message.key}>
            <ExtensionDraftCard
              message={message}
              onAnswer={(answer) => actions.answerExtensionDraft(message.id, answer)}
              onRevise={(text) => actions.reviseExtensionDraft(message.id, text)}
            />
          </Slot>,
        );
        break;
      case "review":
        nodes.push(
          <Slot key={message.key}>
            <ReviewCard message={message} onCorrect={actions.openMemory} />
          </Slot>,
        );
        break;
      case "model":
        nodes.push(<ModelLine key={message.key} message={message} />);
        break;
      case "addressed":
        if (message.by === "owner") nodes.push(<AddressedLine key={message.key} message={message} />);
        else
          nodes.push(
            <Slot key={message.key}>
              <AddressedCard message={message} onUndo={() => actions.setAddress(message.before)} />
            </Slot>,
          );
        break;
      case "offer":
        // An offer of a connection this version no longer has is not drawn.
        if (!OFFER_TEXT[message.offer]) break;
        nodes.push(
          <Slot key={message.key}>
            <OfferCard message={message} onConnect={actions.openConnections} />
          </Slot>,
        );
        break;
    }
  }
  if (deskBusy && !deskOpen) {
    nodes.push(
      <article key="k-pending" className="k-turn">
        <div className="k-turn-body">
          <p className="k-by">
            Kairos <time>지금</time>
          </p>
          <LiveLine text={doingOf(state?.desk.step)} detail={doingDetail(state?.desk.step)} />
        </div>
      </article>,
    );
  }
  for (const words of queued) {
    nodes.push(
      <article key={`q-${words.id}`} className={`k-owner is-queued ${words.failed ? "is-failed" : ""}`} aria-label="보낼 말">
        <div className="k-owner-body">
          <p className="k-owner-text">{words.text}</p>
        </div>
        <p className="k-owner-note">
          <Icon name={words.failed ? "x" : "clock"} size={16} />
          <span>{words.failed ? `전송 실패: ${words.failed}` : "연결되면 바로 보냄"}</span>
          {words.failed && onRetryQueued && (
            <button type="button" className="k-link" onClick={() => onRetryQueued(words.id)}>
              다시 보내기
            </button>
          )}
          {onDropQueued && (
            <button type="button" className="k-link" onClick={() => onDropQueued(words.id)}>
              빼기
            </button>
          )}
        </p>
      </article>,
    );
  }

  return (
    <div className="k-thread-wrap">
      <div className="k-thread" ref={scroller} onScroll={onScroll}>
        <div className="k-thread-col">
          {hasMore &&
            (loadingOlder ? (
              <OlderSkeleton />
            ) : (
              <p className="k-older">
                <button type="button" className="k-link" onClick={onLoadOlder}>
                  이전 이야기 더 보기
                </button>
              </p>
            ))}
          {messages.length === 0 && !deskBusy && queued.length === 0 ? empty : nodes}
        </div>
      </div>
      {showJump && (
        <button
          type="button"
          className="k-jump"
          aria-label="맨 아래로"
          title="맨 아래로"
          onClick={() => {
            stick.current = true;
            scroller.current?.scrollTo({ top: scroller.current.scrollHeight, behavior: "smooth" });
          }}
        >
          <Icon name="arrowDown" size={18} />
        </button>
      )}
    </div>
  );
}

/** A card the host draws: in the column of Kairos's words, without a face of its own. */
function Slot({ children }: { children: ReactNode }) {
  return (
    <div className="k-turn is-card">
      <div className="k-turn-body">{children}</div>
    </div>
  );
}

export function OwnerMessage({
  text,
  attachments,
  at,
  taskId = THREAD,
  onPreview,
  onErase,
}: {
  text: string;
  attachments: AttachmentInfo[];
  at: number | null;
  taskId?: string;
  onPreview: (item: AttachmentInfo) => void;
  /** Only in the thread: a record's words go with the record. */
  onErase?: () => void;
}) {
  return (
    <article className="k-owner" aria-label="보낸 말">
      <div className="k-owner-body">
        <SentAttachments taskId={taskId} items={attachments} onPreview={onPreview} />
        {text && <p className="k-owner-text">{text}</p>}
      </div>
      {(at !== null || onErase) && (
        <p className="k-owner-meta">
          {onErase && <EraseButton compact label="이 말 지우기" onErase={onErase} />}
          {at !== null && <time className="k-owner-at num">{clock(at)}</time>}
        </p>
      )}
    </article>
  );
}

type PromiseItem = Extract<Message, { kind: "promise" }>;

/** When a promise comes due, in words: "11월 27일 금요일 10:00", or how it repeats. */
export function promiseWhen(next: number | null, every: string | null, watch: string | null, now = Date.now()): string {
  const parts: string[] = [];
  if (every) parts.push(every);
  else if (next !== null) parts.push(`${dayKey(next) === dayKey(now) ? "오늘" : dayLabel(next, now)} ${clock(next)}`);
  if (watch) parts.push(`${watch} 지켜보는 중`);
  return parts.join(" · ");
}

/** A promise in the thread: made (with 취소 while it is kept), come due, changed, or ended. */
function PromiseMessage({ message, kept, onCancel }: { message: PromiseItem; kept: boolean; onCancel: () => void }) {
  const [confirm, setConfirm] = useState(false);
  const when = promiseWhen(message.next, message.every, message.watch);
  if (message.action === "made") {
    return (
      <div className={`k-card k-promise ${kept ? "" : "is-past"}`} aria-label="약속">
        <CardHead chip="약속함" title={message.what} at={message.at} />
        {when && <p className="k-card-body num">{when}</p>}
        <div className="k-acts">
          {kept ? (
            confirm ? (
              <span className="k-promise-acts">
                <button type="button" className="k-btn is-small is-armed" onClick={onCancel}>
                  정말 취소
                </button>
                <button type="button" className="k-link" onClick={() => setConfirm(false)}>
                  두기
                </button>
              </span>
            ) : (
              <button type="button" className="k-link" onClick={() => setConfirm(true)}>
                취소
              </button>
            )
          ) : (
            <span className="k-meta">끝난 약속</span>
          )}
        </div>
      </div>
    );
  }
  if (message.action === "due" || message.action === "changed") {
    const head =
      message.action === "changed"
        ? "지켜보던 곳에 새 것 있음"
        : message.missed && message.setFor !== null
          ? `${dayLabel(message.setFor)} ${clock(message.setFor)} 약속 · 그때 앱이 꺼져 있었음`
          : `약속 시간${message.setFor !== null ? ` · ${clock(message.setFor)}` : ""}`;
    return (
      <div className="k-card k-note is-promise" role="note">
        <CardHead chip="약속" tone="brand" title={head} at={message.at} />
        <p className="k-card-body">
          {message.change ? `${message.change} · ` : ""}‘{message.what}’
        </p>
      </div>
    );
  }
  const line: Record<string, string> = {
    edited: "약속 수정",
    snoozed: "약속 미룸",
    cancelled: "약속 취소",
    kept: "약속 기간 끝남",
  };
  return (
    <p className="k-jobline">
      <Icon name="clock" size={16} />
      <span>
        {line[message.action] ?? "약속 바뀜"}: ‘{message.what}’
        {message.action !== "cancelled" && message.action !== "kept" && when ? ` · ${when}` : ""}
      </span>
      <time className="num">{clock(message.at)}</time>
    </p>
  );
}

/** Why Kairos speaks first when he comes back: the causes, counted. */
function ReturnedLine({ message }: { message: Extract<Message, { kind: "returned" }> }) {
  const causes: string[] = [];
  if (message.ended > 0) causes.push(`끝난 일 ${message.ended}`);
  if (message.waiting > 0) causes.push(`확인 ${message.waiting}`);
  if (message.due > 0) causes.push(`오늘 약속 ${message.due}`);
  if (message.held > 0) causes.push(`보관한 지 30일 넘은 것 ${message.held}`);
  if (message.kept > 0) causes.push(`기다린 소식 ${message.kept}`);
  if (message.calendar) causes.push("오늘 일정");
  if (message.newFiles > 0) causes.push(`새 파일 ${message.newFiles}`);
  return (
    <p className="k-returned" role="note">
      <Icon name="today" size={16} />
      <span>
        다시 접속 · <span className="num">{causes.join(" · ")}</span>
      </span>
      <time className="num">{clock(message.at)}</time>
    </p>
  );
}

const SECTION_WORD: Record<string, string> = {
  address: "부르는 말",
  work: "하시는 일",
  people: "사람",
  folders: "폴더",
  reports: "보고 방식",
  standing: "늘 하는 일",
  quiet: "알리지 않을 것",
  pc: "이 PC",
};

type Remembered = Extract<Message, { kind: "remembered" }>;

/** "기억해 둠": a line Kairos kept, with 취소 while it stands; his own changes in one line. */
function RememberedMessage({ message, onCancel }: { message: Remembered; onCancel: () => void }) {
  const [confirm, setConfirm] = useState(false);
  const where = message.id.startsWith("P") ? `프로필 · ${SECTION_WORD[message.section ?? ""] ?? "하시는 일"}` : `메모 · ${message.topic ?? "그 밖의 메모"}`;
  if (message.by === "owner") {
    const line: Record<string, string> = { cancelled: "기억 취소", edited: "기억 수정", forgotten: "기억에서 삭제" };
    return (
      <p className="k-jobline">
        <Icon name="bookmark" size={16} />
        <span>
          {line[message.action] ?? "기억 바뀜"}: ‘{message.text}’
        </span>
        <time className="num">{clock(message.at)}</time>
      </p>
    );
  }
  const replaced = message.action === "replaced";
  return (
    <div className={`k-card k-promise is-memory ${message.cancelled ? "is-past" : ""}`} aria-label="기억">
      <CardHead chip="기억" title={replaced ? "고쳐 적어 둠" : "기억해 둠"} sub={where} at={message.at} />
      <p className="k-card-body">{message.text}</p>
      {replaced && message.before && <p className="k-meta">전에는: {message.before}</p>}
      <div className="k-acts">
        {message.cancelled ? (
          <span className="k-meta">취소됨</span>
        ) : confirm ? (
          <span className="k-promise-acts">
            <button type="button" className="k-btn is-small is-armed" onClick={onCancel}>
              {replaced ? "전 내용으로" : "적지 않기"}
            </button>
            <button type="button" className="k-link" onClick={() => setConfirm(false)}>
              두기
            </button>
          </span>
        ) : (
          <button type="button" className="k-link" onClick={() => setConfirm(true)}>
            취소
          </button>
        )}
      </div>
    </div>
  );
}

/** He changed the conversation's model from the composer: where it changed, in one line. */
function ModelLine({ message }: { message: Extract<Message, { kind: "model" }> }) {
  return (
    <p className="k-jobline">
      <Icon name="cpu" size={16} />
      <span>
        {message.chosen
          ? `이 대화의 모델을 ${message.name}${particle(message.name, "으로/로")} 변경`
          : `설정한 모델(${message.name})${particle(message.name, "으로/로")} 되돌림`}
      </span>
      <time className="num">{clock(message.at)}</time>
    </p>
  );
}

type Addressed = Extract<Message, { kind: "addressed" }>;

/** His own change of how he is called, in one line. */
function AddressedLine({ message }: { message: Addressed }) {
  return (
    <p className="k-jobline">
      <Icon name="talk" size={16} />
      <span>
        부르는 말을 ‘{message.after}’{particle(message.after, "으로/로")} 변경
      </span>
      <time className="num">{clock(message.at)}</time>
    </p>
  );
}

/** "앞으로 ‘호영님’이라고 부름": a change Kairos made when he asked, with 되돌리기 while it is the latest. */
function AddressedCard({ message, onUndo }: { message: Addressed; onUndo: () => void }) {
  const [confirm, setConfirm] = useState(false);
  return (
    <div className={`k-card k-promise is-memory ${message.current ? "" : "is-past"}`} aria-label="부르는 말">
      <CardHead chip="부르는 말" title={`앞으로 ‘${message.after}’${particle(message.after, "이라고/라고")} 부름`} sub="앱과 알림 › 부르는 말" at={message.at} />
      <p className="k-meta">전에는 ‘{message.before}’</p>
      {message.current && (
        <div className="k-acts">
          {confirm ? (
            <span className="k-promise-acts">
              <button type="button" className="k-btn is-small is-armed" onClick={onUndo}>
                ‘{message.before}’{particle(message.before, "으로/로")} 되돌리기
              </button>
              <button type="button" className="k-link" onClick={() => setConfirm(false)}>
                두기
              </button>
            </span>
          ) : (
            <button type="button" className="k-link" onClick={() => setConfirm(true)}>
              되돌리기
            </button>
          )}
        </div>
      )}
    </div>
  );
}

/** A line the daily consolidation proposes: nothing is kept until he says it is right. */
function ProposalCard({ message, onAnswer }: { message: Extract<Message, { kind: "proposal" }>; onAnswer: (accept: boolean) => void }) {
  if (message.answer) {
    return (
      <p className="k-jobline">
        <Icon name="bookmark" size={16} />
        <span>
          {message.answer.accepted ? "맞음 · 적어 둠" : "틀림 · 적지 않음"}: ‘{message.text}’
        </span>
        <time className="num">{clock(message.at)}</time>
      </p>
    );
  }
  return (
    <div id={wordAnchor("proposal", message.id)} className="k-card k-ask is-proposal" role="group" aria-label="맞는지 확인">
      <CardHead chip="제안" title="이해한 내용 확인" sub={SECTION_WORD[message.section] ?? message.section} at={message.at} />
      <p className="k-ask-text">{message.text}</p>
      {message.why && <p className="k-meta">{message.why}</p>}
      <div className="k-acts">
        <button type="button" className="k-btn is-primary" onClick={() => onAnswer(true)}>
          맞음
        </button>
        <button type="button" className="k-btn" onClick={() => onAnswer(false)}>
          틀림
        </button>
      </div>
    </div>
  );
}

const SUGGESTION_ANSWER: Record<string, string> = {
  do: "진행함",
  later: "다음 검토 때 다시",
  stop: "다시 제안 안 함",
};

const SUGGESTION_SHORT: Record<string, string> = { do: "하기", later: "나중에", stop: "그만" };

/** Next steps Kairos proposes (at a plan review, or the day's plan at his first return): each
 *  with 하기, 나중에 or 그만. Answered in full, it folds into one line. */
function SuggestionsCard({ message, onAnswer }: { message: Extract<Message, { kind: "suggestions" }>; onAnswer: (id: number, answer: SuggestionAnswer) => void }) {
  const [shown, setShown] = useState<number | null>(null);
  const head = message.plan ? "오늘 계획" : "다음 할 일 제안";
  const open = message.items.filter((item) => item.answer === null).length;
  if (open === 0) {
    return (
      <p className="k-jobline">
        <Icon name="list" size={16} />
        <span>
          {head}: {message.items.map((item) => `‘${headline(item.title, 24)}’ ${SUGGESTION_SHORT[item.answer ?? ""] ?? ""}`).join(" · ")}
        </span>
        <time className="num">{clock(message.at)}</time>
      </p>
    );
  }
  return (
    <div className="k-card k-ask is-proposal k-suggest" role="group" aria-label={head}>
      <CardHead chip="제안" tone="turn" title={head} sub={`${message.items.length}건`} at={message.at} />
      <ol className="k-suggest-list">
        {message.items.map((item) => (
          <li key={item.id} className={`k-suggest-item ${item.answer ? "is-answered" : ""}`}>
            <p className="k-suggest-title">
              {item.title}
              {item.again && <span className="k-suggest-again">다시 제안</span>}
            </p>
            {item.why && <p className="k-meta">{item.why}</p>}
            {item.answer ? (
              <p className="k-suggest-answer">{SUGGESTION_ANSWER[item.answer] ?? item.answer}</p>
            ) : (
              <>
                {shown === item.id && <p className="k-suggest-action">{item.action}</p>}
                <div className="k-acts">
                  <button type="button" className="k-btn is-small is-primary" onClick={() => onAnswer(item.id, "do")}>
                    하기
                  </button>
                  <button type="button" className="k-btn is-small" onClick={() => onAnswer(item.id, "later")}>
                    나중에
                  </button>
                  <button type="button" className="k-btn is-small" onClick={() => onAnswer(item.id, "stop")} title="이런 제안은 다시 하지 않음">
                    그만
                  </button>
                  <button
                    type="button"
                    className="k-link"
                    aria-expanded={shown === item.id}
                    onClick={() => setShown((current) => (current === item.id ? null : item.id))}
                  >
                    {shown === item.id ? "접기" : "할 일 보기"}
                  </button>
                </div>
              </>
            )}
          </li>
        ))}
      </ol>
    </div>
  );
}

/** When a goal is for: "이번 주 · 11월 29일까지" or "계속". */
function goalSpan(horizon: string, until: string | null): string {
  if (horizon !== "week") return "계속";
  const day = until ? /^\d{4}-(\d{2})-(\d{2})$/.exec(until) : null;
  return day ? `이번 주 · ${Number(day[1])}월 ${Number(day[2])}일까지` : "이번 주";
}

/** "목표로 둠": a goal Kairos kept, with 취소 while it stands; every other change in one line. */
function GoalMessage({ message, onCancel }: { message: Extract<Message, { kind: "goal" }>; onCancel: () => void }) {
  const [confirm, setConfirm] = useState(false);
  if (message.action === "added" && message.by === "kairos") {
    return (
      <div className={`k-card k-promise is-memory ${message.closed ? "is-past" : ""}`} aria-label="목표">
        <CardHead chip="목표" title={message.text} sub={goalSpan(message.horizon, message.until)} at={message.at} />
        <p className="k-meta">정해 둔 시간에 이 목표에 맞는 다음 할 일 제안.</p>
        <div className="k-acts">
          {message.closed ? (
            <span className="k-meta">끝난 목표</span>
          ) : confirm ? (
            <span className="k-promise-acts">
              <button type="button" className="k-btn is-small is-armed" onClick={onCancel}>
                목표에서 빼기
              </button>
              <button type="button" className="k-link" onClick={() => setConfirm(false)}>
                두기
              </button>
            </span>
          ) : (
            <button type="button" className="k-link" onClick={() => setConfirm(true)}>
              취소
            </button>
          )}
        </div>
      </div>
    );
  }
  const line: Record<string, string> = {
    added: "목표 추가",
    updated: "목표 수정",
    done: "목표 달성",
    dropped: "목표 접음",
    cancelled: "목표 취소",
    closed: "목표 끝냄",
    ended: "목표 기간 끝남",
  };
  return (
    <p className="k-jobline">
      <Icon name="star" size={16} />
      <span>
        {line[message.action] ?? "목표 바뀜"}: ‘{message.text}’
      </span>
      <time className="num">{clock(message.at)}</time>
    </p>
  );
}

/** A skill drafted after a long job: nothing is kept until he presses 저장. */
function SkillDraftCard({ message, onAnswer }: { message: Extract<Message, { kind: "skill" }>; onAnswer: (save: boolean) => void }) {
  const [open, setOpen] = useState(false);
  if (message.answer !== null) {
    return (
      <p className="k-jobline">
        <Icon name="bookmark" size={16} />
        <span>
          {message.answer ? "배운 방법으로 저장함" : "저장 안 함"}: ‘{message.description}’
        </span>
        <time className="num">{clock(message.at)}</time>
      </p>
    );
  }
  return (
    <div id={wordAnchor("skill", message.id)} className="k-card k-ask is-proposal" role="group" aria-label="배운 방법 저장">
      <CardHead chip="제안" title="이 방법 배워 두기" sub={message.jobTitle && headline(message.jobTitle, 28)} at={message.at} />
      <p className="k-ask-text">{message.description}</p>
      <p className="k-meta">
        이 일에 {message.turns}단계 걸림. 저장하면 다음 비슷한 일에 이 순서 사용.
        {message.replaces && " 같은 이름의 배운 방법을 덮어씀. 예전 내용은 이력에 남음."}
      </p>
      <button type="button" className="k-link k-raw-toggle" aria-expanded={open} onClick={() => setOpen((value) => !value)}>
        {open ? "접기" : "내용 보기"}
      </button>
      {open && <pre className="k-raw">{message.content}</pre>}
      <div className="k-acts">
        <button type="button" className="k-btn is-primary" onClick={() => onAnswer(true)}>
          저장
        </button>
        <button type="button" className="k-btn" onClick={() => onAnswer(false)}>
          안 함
        </button>
      </div>
    </div>
  );
}

/** Onboarding: "대표님에 대해 이해한 내용" (his form of address), each line to confirm, and what Kairos
 *  cannot see yet. */
function ReviewCard({ message, onCorrect }: { message: Extract<Message, { kind: "review" }>; onCorrect: () => void }) {
  const [right, setRight] = useState<ReadonlySet<string>>(new Set());
  const title = `${useAddress()}에 대해 이해한 내용`;
  return (
    <div className="k-card k-ask is-review" role="group" aria-label={title}>
      <CardHead chip="기억" title={title} at={message.at} />
      {message.lines.length === 0 ? (
        <p className="k-ask-q">아직 적어 둔 내용 없음.</p>
      ) : (
        <ul className="k-review">
          {message.lines.map((line) => (
            <li key={line.id}>
              <span>{line.text}</span>
              {right.has(line.id) ? (
                <span className="k-meta">맞음</span>
              ) : (
                <span className="k-review-acts">
                  <button type="button" className="k-link" onClick={() => setRight(new Set([...right, line.id]))}>
                    맞음
                  </button>
                  <button type="button" className="k-link" onClick={onCorrect}>
                    아님
                  </button>
                </span>
              )}
            </li>
          ))}
        </ul>
      )}
      {message.cannotSee.length > 0 && (
        <ul className="k-review-blind">
          {message.cannotSee.map((line) => (
            <li key={line}>{line}</li>
          ))}
        </ul>
      )}
    </div>
  );
}

const OFFER_TEXT: Record<string, { title: string; body: string }> = {
  mail: {
    title: "메일과 일정",
    body: "메일과 일정을 연결하면 그 내용도 참고 가능. 보내거나 바꾸는 일은 항상 먼저 확인 요청.",
  },
};

/** Onboarding: a connection Kairos offers, one card each. */
function OfferCard({ message, onConnect }: { message: Extract<Message, { kind: "offer" }>; onConnect: () => void }) {
  const [later, setLater] = useState(false);
  const text = OFFER_TEXT[message.offer] ?? { title: message.offer, body: "" };
  if (later) {
    return (
      <p className="k-jobline">
        <Icon name="plug" size={16} />
        <span>{text.title} 연결은 나중에 설정 › 연결에서 가능.</span>
      </p>
    );
  }
  return (
    <div className="k-card k-ask is-offer" role="group" aria-label={`${text.title} 연결`}>
      <CardHead chip="제안" title={`${text.title} 연결`} at={message.at} />
      <p className="k-card-body">{text.body}</p>
      <div className="k-acts">
        <button type="button" className="k-btn is-primary" onClick={onConnect}>
          연결하러 가기
        </button>
        <button type="button" className="k-btn" onClick={() => setLater(true)}>
          나중에
        </button>
      </div>
    </div>
  );
}

/** What Kairos is doing right now: three dots, the step in words, and what it is on. */
export function LiveLine({ text, detail = null, waiting = false }: { text: string; detail?: string | null; waiting?: boolean }) {
  return (
    <p className={`k-live ${waiting ? "is-waiting" : ""}`} role="status" aria-live="polite">
      {waiting ? (
        <span className="k-pulse" aria-hidden="true" />
      ) : (
        <span className="k-dots" aria-hidden="true">
          <i />
          <i />
          <i />
        </span>
      )}
      <span>{text}</span>
      {detail && <small className="k-live-step">· {detail}</small>}
    </p>
  );
}

type Part = { kind: "steps"; steps: Step[] } | { kind: "node"; node: ReactNode };

/** What one run said and did: its words up front, its steps behind "어떻게 했는지". */
export function RunBody({
  taskId,
  items,
  live,
  onPreview,
  onOpenScreen,
}: {
  taskId: string;
  items: Item[];
  live: boolean;
  onPreview: (target: PreviewTarget) => void;
  onOpenScreen: (file: string, all: string[]) => void;
}) {
  const body: ReactNode[] = [];
  const how: Part[] = [];
  const files = new Map<string, ChangedFile>();
  let plan: Extract<Item, { kind: "plan" }> | null = null;
  const pushStep = (step: Step) => {
    const tail = how[how.length - 1];
    if (tail?.kind === "steps") tail.steps.push(step);
    else how.push({ kind: "steps", steps: [step] });
  };
  const screens = items.flatMap((item) => (item.kind === "tool" ? item.screens : []));
  items.forEach((item, index) => {
    switch (item.kind) {
      case "text":
        if (item.text.trim()) body.push(<Say key={index} text={item.text} />);
        break;
      case "thinking":
        if (item.text.trim()) pushStep(item);
        break;
      case "tool":
        if (!CARD_TOOLS.has(item.name)) pushStep(item);
        break;
      case "server":
        pushStep(item);
        break;
      case "plan":
        plan = item;
        break;
      case "auto":
        how.push({ kind: "node", node: <AutoApprovedLine key={index} item={item} /> });
        break;
      case "files":
        for (const file of item.files) files.set(file.path, file);
        break;
      case "notice":
        how.push({ kind: "node", node: <p key={index} className="k-notice">{item.text}</p> });
        break;
      case "result":
        if (item.status !== "completed" && item.status !== "needs_confirmation") {
          body.push(
            <p key={index} className="k-notice is-end">
              {endWords(item.status)}
            </p>,
          );
        }
        break;
      default:
        break;
    }
  });
  if (files.size > 0) body.push(<FileChips key="files" files={[...files.values()]} onPreview={onPreview} />);
  const steps = how.reduce((sum, part) => sum + (part.kind === "steps" ? part.steps.filter((s) => s.kind !== "thinking").length : 1), 0);
  const planned = plan as Extract<Item, { kind: "plan" }> | null;
  const hasHow = how.length > 0 || (planned !== null && planned.steps.length > 0);
  return (
    <>
      {body}
      {hasHow && (
        <HowItWent live={live} count={steps}>
          {planned && planned.steps.length > 0 && <PlanSummary steps={planned.steps} />}
          {how.map((part, index) =>
            part.kind === "steps" ? (
              <StepList
                key={index}
                taskId={taskId}
                steps={part.steps}
                onOpenScreen={(file) => onOpenScreen(file, screens)}
                onPreviewPath={(path) => onPreview(workFileTarget(path.split(/[\\/]/).pop() || path, path, null))}
              />
            ) : (
              part.node
            ),
          )}
          <ScreenStrip taskId={taskId} files={screens} onOpen={(file) => onOpenScreen(file, screens)} />
        </HowItWent>
      )}
    </>
  );
}

function DeskMessage({
  message,
  live,
  doing,
  detail,
  actions,
}: {
  message: Extract<Message, { kind: "desk" }>;
  live: boolean;
  doing: string;
  detail: string | null;
  actions: ThreadActions;
}) {
  // A turn that only parked a card says nothing of its own: the card follows it.
  const said = message.items.some(
    (item) =>
      (item.kind === "text" && item.text.trim()) ||
      item.kind === "files" ||
      (item.kind === "tool" && !CARD_TOOLS.has(item.name)) ||
      (item.kind === "result" && item.status !== "completed" && item.status !== "needs_confirmation"),
  );
  if (!said && !live) return null;
  return (
    <article className="k-turn">
      <div className="k-turn-body">
        <p className="k-by">
          Kairos <time className="num">{clock(message.at)}</time>
          {!live && <EraseButton compact label="이 답 지우기" onErase={() => actions.erase(message.seq)} />}
        </p>
        <RunBody
          taskId={THREAD}
          items={message.items}
          live={live}
          onPreview={(target) => actions.preview(THREAD, target)}
          onOpenScreen={(file, all) => actions.openScreen(THREAD, file, all)}
        />
        {live && <LiveLine text={doing} detail={detail} />}
        {!live && message.undo && <UndoBar undo={message.undo} onUndo={actions.undo} />}
      </div>
    </article>
  );
}

export function HowItWent({ live, count, children }: { live: boolean; count: number; children: ReactNode }) {
  const [open, setOpen] = useState(false);
  return (
    <div className={`k-how ${open ? "is-open" : ""}`}>
      <button type="button" className="k-how-toggle" aria-expanded={open} onClick={() => setOpen((value) => !value)}>
        <span>{live ? "어떻게 하고 있는지" : "어떻게 했는지"}</span>
        {count > 0 && <span className="k-how-count num">{count}단계</span>}
        <Icon name="chevron" size={16} />
      </button>
      {open && <div className="k-how-body">{children}</div>}
    </div>
  );
}

export function Say({ text }: { text: string }) {
  return (
    <div className="k-say">
      <Markdown text={text} />
      <div className="k-say-tools">
        <CopyButton text={text} label="복사" className="copy-button subtle" />
      </div>
    </div>
  );
}

function JobCard({
  message,
  line,
  report,
  onOpen,
  onStop,
  onPause,
  onResume,
  onMove,
}: {
  message: Extract<Message, { kind: "job" }>;
  line: ReturnType<typeof jobLines>[number] | null;
  report: Extract<Message, { kind: "report" }> | null;
  onOpen: () => void;
  onStop: () => void;
  onPause: () => void;
  onResume: () => void;
  onMove: (by: number) => void;
}) {
  const ended = !line && report;
  const status = line?.view.status ?? null;
  const plan = line?.view.plan ?? [];
  const progress = line?.progress && line.progress.total > 0 ? line.progress : null;
  // The head says where the job is while it lasts, and how it ended once it did (the report
  // card says the rest).
  const chip: { label: string; tone: Tone } = !line
    ? report
      ? { label: outcomeLabel(report.status), tone: OUTCOME_TONE[outcomeOf(report.status)] === "bad" ? "bad" : "neutral" }
      : { label: "일 맡음", tone: "neutral" }
    : status === "running" && !line.view.pausing
      ? { label: "하는 중", tone: "brand" }
      : line.waiting
        ? { label: line.waiting === "approval" ? "허락 대기" : "답 대기", tone: "turn" }
        : status === "queued"
          ? { label: "차례 대기", tone: "neutral" }
          : { label: line.paused ? "쉬는 중" : "곧 쉼", tone: "neutral" };
  // The state line only says what the head does not: the step at work when there is no
  // checklist, or what pausing means. Waiting, queued and ended are said once, in the head.
  const showState = !!line && !line.waiting && status !== "queued" && (status !== "running" || plan.length === 0 || line.view.pausing);
  return (
    <section id={jobAnchor(message.job)} className={`k-card k-jobcard ${line ? (status === "queued" ? "is-queued" : line.waiting ? "is-active is-waiting" : "is-active") : ended ? `is-${outcomeOf(report.status)}` : ""}`} aria-label="맡은 일">
      <CardHead
        chip={chip.label}
        tone={chip.tone}
        title={message.title}
        sub={progress ? <span className="num">{progress.finished}/{progress.total} 단계</span> : undefined}
        at={message.at}
      />
      {line && plan.length > 0 && <StepChecklist steps={plan} live={status === "running" && !line.waiting} />}
      {showState && line && (
        <p className="k-jobcard-state">
          <span className="k-pulse" aria-hidden="true" />
          <span>{line.doing}</span>
        </p>
      )}
      <div className="k-acts">
        <button type="button" className="k-btn is-small" onClick={onOpen}>
          자세히
        </button>
        {line && <JobControls line={line} onPause={onPause} onResume={onResume} onMove={onMove} />}
        {line && <StopButton onStop={onStop} label={status === "queued" ? "빼기" : "멈추기"} />}
      </div>
    </section>
  );
}

/** A job's plan as a checklist: done, the step at work, and what is left. Long lists fold what
 *  is done into one line. */
export function StepChecklist({ steps, live }: { steps: PlanStep[]; live: boolean }) {
  const [all, setAll] = useState(false);
  const firstOpen = steps.findIndex((step) => step.status !== "done" && step.status !== "skipped");
  const foldable = !all && steps.length > 6 && firstOpen > 2;
  const hidden = foldable ? firstOpen - 1 : 0;
  const shown = steps.slice(hidden);
  return (
    <ol className="k-stepsl" aria-label="단계">
      {hidden > 0 && (
        <li className="is-done is-fold">
          <span className="k-stepsl-mark" aria-hidden="true">
            <Icon name="check" size={16} />
          </span>
          <button type="button" className="k-link" onClick={() => setAll(true)}>
            끝난 단계 <span className="num">{hidden}</span>개
          </button>
        </li>
      )}
      {shown.map((step, index) => {
        const state = step.status === "done" ? "is-done" : step.status === "in_progress" ? "is-now" : step.status === "skipped" ? "is-skipped" : "is-todo";
        return (
          <li key={hidden + index} className={state}>
            {step.status === "done" ? (
              <span className="k-stepsl-mark" role="img" aria-label="끝남">
                <Icon name="check" size={16} />
              </span>
            ) : step.status === "in_progress" ? (
              <i className={`k-spin ${live ? "" : "is-still"}`} role="img" aria-label="하는 중" />
            ) : step.status === "skipped" ? (
              <span className="k-stepsl-skip" role="img" aria-label="건너뜀">
                –
              </span>
            ) : (
              <i className="k-stepsl-todo" role="img" aria-label="남음" />
            )}
            <span>{step.text}</span>
          </li>
        );
      })}
    </ol>
  );
}

/** Pause, resume, and a place in line: what a job not ended can be asked. `compact` draws
 *  them as icons, for the narrow day rail. */
export function JobControls({
  line,
  onPause,
  onResume,
  onMove,
  compact = false,
}: {
  line: ReturnType<typeof jobLines>[number];
  onPause: () => void;
  onResume: () => void;
  onMove: (by: number) => void;
  compact?: boolean;
}) {
  const status = line.view.status;
  const control = (icon: "play" | "pause", label: string, onClick: () => void, title?: string) =>
    compact ? (
      <button type="button" className="k-icon-btn is-small" onClick={onClick} aria-label={label} title={title ?? label}>
        <Icon name={icon} size={16} />
      </button>
    ) : (
      <button type="button" className="k-btn is-small" onClick={onClick} title={title}>
        <Icon name={icon} size={16} />
        {label}
      </button>
    );
  if (status === "paused" || (status === "running" && line.view.pausing)) {
    return control("play", status === "paused" ? "이어서 하기" : "쉬지 않기", onResume);
  }
  if (status === "running") {
    return control("pause", "쉬기", onPause, "지금 단계가 끝나면 쉼. 자리는 그대로 유지.");
  }
  if (status === "queued") {
    return (
      <>
        <button type="button" className="k-icon-btn is-small" onClick={() => onMove(-1)} aria-label="앞으로" title="차례를 앞으로">
          <Icon name="arrowUp" size={16} />
        </button>
        <button type="button" className="k-icon-btn is-small" onClick={() => onMove(1)} aria-label="뒤로" title="차례를 뒤로">
          <Icon name="arrowDown" size={16} />
        </button>
        {control("pause", "쉬기", onPause, "차례에서 잠시 빼 둠")}
      </>
    );
  }
  return null;
}

const JOBLINE_WORDS: Record<string, (title: string) => string> = {
  started: (title) => `‘${title}’ 일 시작`,
  resumed: (title) => `‘${title}’ 일 이어서 진행`,
  told: (title) => `보낸 말을 ‘${title}’ 일에 그대로 전달`,
  pausing: (title) => `‘${title}’ 일은 지금 단계가 끝나면 쉼`,
  paused: (title) => `‘${title}’ 일 쉬는 중 · 자리 그대로 유지`,
};

function JobLineView({ message }: { message: Extract<Message, { kind: "jobline" }> }) {
  const words = JOBLINE_WORDS[message.state];
  if (!words) return null;
  return (
    <p className="k-jobline">
      <span>{words(message.title)}</span>
      <time className="num">{clock(message.at)}</time>
    </p>
  );
}

export function StopButton({ onStop, label = "멈추기", compact = false }: { onStop: () => void; label?: string; compact?: boolean }) {
  const [armed, setArmed] = useState(false);
  useEffect(() => {
    if (!armed) return;
    const timer = setTimeout(() => setArmed(false), 4000);
    return () => clearTimeout(timer);
  }, [armed]);
  return (
    <button
      type="button"
      className={armed ? "k-btn is-small is-armed" : compact ? "k-icon-btn is-small" : "k-btn is-small"}
      aria-label={compact && !armed ? label : undefined}
      title={compact && !armed ? label : undefined}
      onClick={() => {
        if (armed) {
          setArmed(false);
          onStop();
        } else setArmed(true);
      }}
    >
      <Icon name="stop" size={16} />
      {armed ? "한 번 더 누르면 멈춤" : compact ? null : label}
    </button>
  );
}

function QuestionMessage({
  message,
  waiting,
  replying,
  onReply,
  onSkip,
}: {
  message: Extract<Message, { kind: "question" }>;
  waiting: boolean;
  replying: boolean;
  onReply: () => void;
  onSkip: () => void;
}) {
  const anchor = cardAnchor(message.id);
  const resolved = message.resolved;
  if (!waiting) {
    return (
      <div id={anchor} className="k-ask is-resolved">
        <p className="k-ask-q">{message.question}</p>
        <div className="k-verdict">
          <Seal label={resolved?.answer ? "결정" : "넘김"} muted={!resolved?.answer} />
          <span>
            {resolved?.answer ? <>답함: {resolved.answer}</> : resolved ? "답 없이 넘어감" : "답 받기 전에 끝남"}
            {resolved && resolved.at > 0 ? ` (${clock(resolved.at)})` : ""}
          </span>
        </div>
      </div>
    );
  }
  return (
    <div id={anchor} className={`k-card k-ask is-turn ${replying ? "is-replying" : ""}`} role="group" aria-label="질문">
      <CardHead chip="질문" tone="turn" title={message.jobTitle} at={message.at} />
      <p className="k-ask-text">{message.question}</p>
      <div className="k-acts">
        {replying ? (
          <span className="k-hint-inline">
            <Icon name="arrowDown" size={16} />
            아래 입력창에 쓰면 답이 됨
          </span>
        ) : (
          <button type="button" className="k-btn is-primary" onClick={onReply}>
            답하기
          </button>
        )}
        <button type="button" className="k-btn" onClick={onSkip}>
          건너뛰기
        </button>
      </div>
    </div>
  );
}

function ChangeMessage({ message }: { message: Extract<Message, { kind: "tamper" }> }) {
  const [outcome, setOutcome] = useState<"kept" | "restored" | null>(message.outcome);
  const resolved = outcome ?? message.outcome;
  if (resolved) {
    return (
      <div className="k-ask is-resolved">
        <div className="k-verdict">
          <Seal label="확인" />
          <span>{resolved === "restored" ? "바뀐 보호 파일을 이전 내용으로 되돌림." : "바뀐 보호 파일을 그대로 둠."}</span>
        </div>
      </div>
    );
  }
  return (
    <div className="k-card k-ask is-turn" role="group" aria-label="보호된 파일이 바뀜">
      <CardHead chip="확인 필요" tone="turn" title="보호된 파일 변경됨" sub={message.jobTitle} at={message.at} />
      <p className="k-ask-text">실행한 명령이 보호된 파일을 직접 바꿈. 바뀐 내용 확인 후 선택 필요.</p>
      {message.files.length > 0 && <p className="k-quiet">{message.files.slice(0, 6).join(", ")}</p>}
      <ChangeActions id={message.id} canRestore={message.canRestore} onResolved={setOutcome} />
    </div>
  );
}

function basename(path: string): string {
  return path.split(/[\\/]/).filter(Boolean).pop() ?? path;
}

export function FileChips({ files, extra = [], onPreview }: { files: ChangedFile[]; extra?: string[]; onPreview: (target: PreviewTarget) => void }) {
  const known = new Set(files.map((file) => file.path));
  const more = extra.filter((path) => !known.has(path) && !files.some((file) => file.relative === path));
  if (files.length === 0 && more.length === 0) return null;
  return (
    <ul className="k-files" aria-label="만든 파일과 바꾼 파일">
      {files.map((file) => (
        <li key={file.path}>
          <button type="button" className="k-file" onClick={() => onPreview(workFileTarget(basename(file.relative), file.path, file.size))}>
            <Icon name="file" size={18} />
            <span>{basename(file.relative)}</span>
          </button>
        </li>
      ))}
      {more.map((path) => (
        <li key={path}>
          <button type="button" className="k-file" onClick={() => onPreview(workFileTarget(basename(path), path, null))}>
            <Icon name="file" size={18} />
            <span>{basename(path)}</span>
          </button>
        </li>
      ))}
    </ul>
  );
}

/** The chip colour of an outcome: done, his turn to look, failed, or plain. */
export const OUTCOME_TONE: Record<Outcome, Tone> = { done: "ok", partial: "turn", check: "turn", blocked: "bad", failed: "bad", stopped: "neutral" };

/** Why a run ended without its work done, in words; the server's own message stays behind 자세히. */
export function endWords(status: Status): string {
  switch (status) {
    case "stopped":
      return "요청대로 멈춤.";
    case "interrupted":
      return "도중에 끊김. 이어서 진행 가능.";
    case "budget_exceeded":
    case "turn_limit":
      return "정해 둔 한도에 닿아 멈춤.";
    case "refused":
      return "이 일은 하지 않음.";
    case "blocked":
      return "막혀서 더 진행 못 함.";
    default:
      return "끝내지 못함.";
  }
}

/** A budget stop in the server's own words, which name the limit and the spend in won. */
function budgetWords(status: Status, message: string): string | null {
  return status === "budget_exceeded" && message.includes("원") ? message : null;
}

/** A run's report: the outcome, what it did, what it checked and did not, its files. */
export function ReportBody({
  status,
  message,
  report,
  files = [],
  chip = true,
  onPreview,
}: {
  status: Status;
  message: string;
  report: ReportView | null;
  files?: ChangedFile[];
  /** Shows the outcome chip; off when the card's head already shows it. */
  chip?: boolean;
  onPreview: (target: PreviewTarget) => void;
}) {
  const [details, setDetails] = useState(false);
  const outcome = outcomeOf(status);
  const reportable = outcome === "done" || outcome === "partial" || outcome === "blocked" || outcome === "check";
  const facts: [string, string[]][] = report
    ? [
        ["확인한 것", report.evidence],
        ["확인 못 한 것", report.not_verified],
        ["남은 일", report.pending],
        ["보고와 다른 점", report.mismatches.map((m) => `${MISMATCH_LABEL[m.kind] ?? m.kind}: ${m.detail}`)],
      ]
    : [];
  return (
    <>
      {chip && (
        <p className="k-outcome">{outcomeLabel(status)}</p>
      )}
      <p className="k-report-did">{report?.did ? report.did : reportable ? message : budgetWords(status, message) ?? endWords(status)}</p>
      {facts.some(([, list]) => list.length > 0) && (
        <dl className="k-facts">
          {facts.map(
            ([label, list]) =>
              list.length > 0 && (
                <div key={label} className="k-fact">
                  <dt>{label}</dt>
                  <dd>
                    {list.map((entry, index) => (
                      <p key={index}>{entry}</p>
                    ))}
                  </dd>
                </div>
              ),
          )}
        </dl>
      )}
      <FileChips files={files} extra={report?.files ?? []} onPreview={onPreview} />
      {(!reportable || (status === "needs_confirmation" && !report)) && message && !budgetWords(status, message) && (
        <>
          <button type="button" className="k-link" aria-expanded={details} onClick={() => setDetails((value) => !value)}>
            {details ? "접기" : "자세히"}
          </button>
          {details && <p className="k-raw-note">{message}</p>}
        </>
      )}
    </>
  );
}

/** Plans fetched for reports of jobs this page never saw at work, by job. */
const fetchedPlans = new Map<string, Promise<PlanStep[]>>();

/** The last plan of a job that stopped, for "how far it got": the one seen live, else the job's
 *  own snapshot, fetched once. */
function useLastPlan(job: string, known: PlanStep[] | null, wanted: boolean): PlanStep[] | null {
  const [plan, setPlan] = useState<PlanStep[] | null>(known);
  useEffect(() => {
    if (known) {
      setPlan(known);
      return;
    }
    if (!wanted) return;
    let live = true;
    let request = fetchedPlans.get(job);
    if (!request) {
      request = api.task(job).then((snapshot) => snapshot.plan);
      fetchedPlans.set(job, request);
      request.catch((error: unknown) => {
        // A refused token is the shell's to handle; a missing job just has no plan to show.
        if (!(error instanceof AuthError)) return;
        fetchedPlans.delete(job);
      });
    }
    request.then(
      (steps) => live && setPlan(steps),
      () => undefined,
    );
    return () => {
      live = false;
    };
  }, [job, known, wanted]);
  return plan;
}

/** "4단계 중 2단계까지 완료 · ‘금액을 표로 옮기기’에서 멈춤" */
function howFar(steps: PlanStep[]): string | null {
  const progress = planProgress(steps);
  if (progress.total === 0 || progress.complete) return null;
  const where = progress.current ? ` · ‘${headline(progress.current, 32)}’에서 멈춤` : "";
  return `${progress.total}단계 중 ${progress.finished}단계까지 완료${where}`;
}

function ReportMessage({
  message,
  canResume,
  canReview,
  plan: known,
  onLimits,
  onResume,
  onOpen,
  onPreview,
  onUndo,
  onReviewed,
}: {
  message: Extract<Message, { kind: "report" }>;
  canResume: boolean;
  canReview: boolean;
  /** The job's last plan, if this page saw it at work. */
  plan: PlanStep[] | null;
  onLimits: () => void;
  onResume: () => void;
  onOpen: () => void;
  onPreview: (target: PreviewTarget) => void;
  onUndo: (key: string) => Promise<unknown>;
  onReviewed: () => void;
}) {
  const outcome = outcomeOf(message.status);
  const stoppedShort = outcome === "stopped" || outcome === "failed" || outcome === "partial" || outcome === "blocked";
  const plan = useLastPlan(message.job, known, canResume && stoppedShort);
  const far = stoppedShort && plan ? howFar(plan) : null;
  const budget = message.status === "budget_exceeded";
  return (
    <section id={reportAnchor(message.seq)} className={`k-card k-report is-${outcome}`} aria-label={`결과: ${outcomeLabel(message.status)}`}>
      <CardHead chip={outcomeLabel(message.status)} tone={OUTCOME_TONE[outcome]} title={message.title} at={message.at} />
      {far && <p className="k-report-far">{far}</p>}
      <ReportBody status={message.status} message={message.message} report={message.report} chip={false} onPreview={onPreview} />
      {message.undo?.done && <UndoBar undo={message.undo} onUndo={onUndo} />}
      <div className="k-acts">
        {message.undo && !message.undo.done && <UndoBar undo={message.undo} onUndo={onUndo} />}
        {canResume && (
          <button type="button" className="k-btn is-primary" onClick={onResume}>
            이어서 하기
          </button>
        )}
        {canReview && (
          <button type="button" className="k-btn is-small" onClick={onReviewed}>
            <Icon name="check" size={16} />
            확인 완료
          </button>
        )}
        <button type="button" className="k-btn is-small" onClick={onOpen}>
          {stoppedShort ? "여기까지 보기" : "어떻게 했는지 보기"}
        </button>
        {budget && (
          <button type="button" className="k-btn is-small is-quiet" onClick={onLimits}>
            한도 바꾸기
          </button>
        )}
      </div>
    </section>
  );
}

/** Whether a status is a job that has not ended. */
export function isActive(status: Status): boolean {
  return ACTIVE.has(status);
}
