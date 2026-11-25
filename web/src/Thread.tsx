// The conversation: the owner's words and Kairos's turns, with questions, approvals and
// reports drawn as messages where they were raised. A resolved request folds to one line
// with its seal. What Kairos did step by step waits behind "어떻게 했는지".

import { useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { SentAttachments } from "./Attachments";
import { AutoApprovedLine } from "./Cards";
import { ChangeActions } from "./ChangeActions";
import { CopyButton } from "./CodeBlock";
import { describeRule, MISMATCH_LABEL, actionLabel } from "./format";
import { DelegateGroup } from "./Helpers";
import { Icon } from "./icons";
import { Markdown } from "./Markdown";
import { Mark, Seal } from "./Mark";
import { PlanSummary } from "./PlanView";
import { workFileTarget, attachmentTarget, type PreviewTarget } from "./previewKind";
import { ScreenStrip } from "./Screens";
import { StepList } from "./Steps";
import {
  anchorId,
  clock,
  dayKey,
  dayLabel,
  doingNow,
  itemTimes,
  latestResult,
  needsReview,
  outcomeLabel,
  outcomeOf,
  reviewKey,
  turnsOf,
  type ApprovalItem,
  type ItemTime,
  type KairosTurn,
  type OwnerTurn,
  type QuestionItem,
  type ResultItem,
  type TamperItem,
} from "./conversation";
import type { Item, Step } from "./timeline";
import { ACTIVE, RESUMABLE, type AttachmentInfo, type ChangedFile, type QueuedMessage, type Remember } from "./types";
import type { TaskState } from "./useTask";
import { approvalNoun, approvalSentences } from "./words";
import { planProgress } from "./plan";

/** Tools that have their own message, so they are not listed as steps. */
const CARD_TOOLS: ReadonlySet<string> = new Set(["ask_user", "update_plan", "report"]);

export interface ThreadActions {
  approve: (taskId: string, id: number, approved: boolean, remember?: Remember) => void;
  /** Puts the composer in reply mode for this question. */
  reply: (taskId: string, question: QuestionItem) => void;
  skip: (taskId: string, id: number) => void;
  resume: (taskId: string) => void;
  cancelQueued: (taskId: string, id: number) => void;
  acknowledge: (key: string) => void;
  preview: (taskId: string, target: PreviewTarget) => void;
  openScreen: (taskId: string, file: string, all: string[]) => void;
}

interface Props {
  taskId: string;
  state: TaskState;
  dataDir: string | null;
  remote: boolean;
  acknowledged: ReadonlySet<string>;
  actions: ThreadActions;
  /** The question the composer currently answers, to mark it. */
  replying: number | null;
  /** An anchor to scroll to and flash, with a nonce so the same one can be asked again. */
  focus: { anchor: string; nonce: number } | null;
  /** Called once the focus was shown, so a later remount does not jump there again. */
  onFocused: () => void;
  /** Shown above the first message (a 기록 banner). */
  header?: ReactNode;
}

export function Thread({ taskId, state, dataDir, remote, acknowledged, actions, replying, focus, onFocused, header }: Props) {
  const { summary, timeline, queued, plan, stamps } = state;
  const scroller = useRef<HTMLDivElement>(null);
  const stick = useRef(true);
  const [showJump, setShowJump] = useState(false);
  const [now, setNow] = useState(() => Date.now());

  // Day separators depend on the date; refresh it now and then.
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 60_000);
    return () => clearInterval(timer);
  }, []);

  useLayoutEffect(() => {
    const element = scroller.current;
    if (element && stick.current) element.scrollTop = element.scrollHeight;
  }, [timeline, queued, summary?.status]);

  const loaded = summary !== null;
  const focused = useRef(onFocused);
  focused.current = onFocused;
  useEffect(() => {
    if (!focus || !loaded) return;
    const timer = setTimeout(() => {
      focused.current();
      const target = document.getElementById(focus.anchor);
      if (!target) return;
      stick.current = false;
      target.scrollIntoView({ block: "center", behavior: "smooth" });
      target.classList.remove("is-flash");
      void target.offsetWidth;
      target.classList.add("is-flash");
      const focusable = target.querySelector<HTMLElement>("button:not([disabled]), summary");
      focusable?.focus({ preventScroll: true });
    }, 60);
    return () => clearTimeout(timer);
  }, [focus, loaded]);

  const items = timeline.items;
  const active = summary ? ACTIVE.has(summary.status) : false;
  const startedAt = summary ? Date.parse(summary.created_at) || now : now;
  const times = useMemo(() => itemTimes(items.length, stamps, startedAt, now), [items.length, stamps, startedAt, now]);
  const turns = useMemo(
    () => (summary ? turnsOf(summary.prompt, summary.attachments ?? [], items) : []),
    [summary, items],
  );
  const latest = useMemo(() => latestResult(items), [items]);

  function onScroll() {
    const element = scroller.current;
    if (!element) return;
    const near = element.scrollHeight - element.scrollTop - element.clientHeight < 96;
    stick.current = near;
    setShowJump((current) => (current === !near ? current : !near));
  }

  if (!summary) {
    return (
      <div className="k-thread is-loading" aria-busy="true">
        {state.error ? <p className="k-error">{state.error}</p> : <p className="k-quiet">불러오는 중…</p>}
      </div>
    );
  }

  const lastTurn = turns[turns.length - 1];
  const nodes: ReactNode[] = [];
  let shownDay: string | null = null;
  turns.forEach((turn, position) => {
    const first = turn.kind === "owner" ? turn.index : (turn.items[0]?.index ?? 0);
    const time: ItemTime = first < 0 ? { at: startedAt, day: dayKey(startedAt) } : (times[first] ?? { at: null, day: null });
    if (time.day && time.day !== shownDay) {
      shownDay = time.day;
      const when = time.at ?? firstKnown(turn, times) ?? startedAt;
      nodes.push(
        <p key={`day-${position}`} className="k-day" role="separator">
          <Icon name="today" size={15} />
          {dayLabel(when, now)}
        </p>,
      );
    }
    if (turn.kind === "owner") {
      nodes.push(
        <OwnerMessage
          key={`o-${turn.index}`}
          taskId={taskId}
          turn={turn}
          at={time.at}
          onPreview={(item) => actions.preview(taskId, attachmentTarget(item.name, item.size, taskId, dataDir))}
        />,
      );
    } else {
      const live = active && turn === lastTurn;
      nodes.push(
        <KairosMessage
          key={`k-${first}`}
          taskId={taskId}
          turn={turn}
          times={times}
          live={live}
          waiting={summary.status === "waiting_approval" ? "approval" : summary.status === "waiting_answer" ? "question" : null}
          planProgress={live && plan.length > 0 ? planProgress(plan) : null}
          active={active}
          remote={remote}
          latestIndex={latest?.index ?? -1}
          acknowledged={acknowledged}
          replying={replying}
          actions={actions}
        />,
      );
    }
  });
  if (active && lastTurn?.kind === "owner") {
    nodes.push(
      <article key="k-pending" className="k-turn">
        <Mark size={32} className="k-turn-mark is-live" />
        <div className="k-turn-body">
          <p className="k-by">Kairos</p>
          <LiveLine doing={doingNow(items)} progress={plan.length > 0 ? planProgress(plan) : null} waiting={null} />
        </div>
      </article>,
    );
  }
  for (const message of queued) {
    nodes.push(
      <QueuedMessageView
        key={`q-${message.id}`}
        taskId={taskId}
        message={message}
        active={active}
        onCancel={() => actions.cancelQueued(taskId, message.id)}
      />,
    );
  }

  return (
    <div className="k-thread-wrap">
      <div className="k-thread" ref={scroller} onScroll={onScroll}>
        <div className={`k-thread-col ${header ? "has-header" : ""}`}>
          {header}
          {nodes}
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

function firstKnown(turn: KairosTurn | OwnerTurn, times: readonly ItemTime[]): number | null {
  if (turn.kind === "owner") return times[turn.index]?.at ?? null;
  for (const { index } of turn.items) {
    const at = times[index]?.at;
    if (at) return at;
  }
  return null;
}

function OwnerMessage({
  taskId,
  turn,
  at,
  onPreview,
}: {
  taskId: string;
  turn: OwnerTurn;
  at: number | null;
  onPreview: (item: AttachmentInfo) => void;
}) {
  return (
    <article className="k-owner" aria-label="보낸 말">
      <div className="k-gutter">{at !== null && <time className="num">{clock(at)}</time>}</div>
      <div className="k-owner-body">
        {turn.steered && <p className="k-owner-note">하는 중에 덧붙인 말</p>}
        <SentAttachments taskId={taskId} items={turn.attachments} onPreview={onPreview} />
        {turn.text && <p className="k-owner-text">{turn.text}</p>}
        {at !== null && <time className="k-owner-at num">{clock(at)}</time>}
      </div>
    </article>
  );
}

function QueuedMessageView({
  taskId,
  message,
  active,
  onCancel,
}: {
  taskId: string;
  message: QueuedMessage;
  active: boolean;
  onCancel: () => void;
}) {
  return (
    <article className="k-owner is-queued" aria-label="아직 전하지 않은 말">
      <div className="k-gutter" />
      <div className="k-owner-body">
        <SentAttachments taskId={taskId} items={message.attachments} />
        <p className="k-owner-text">{message.text}</p>
        <p className="k-owner-note">
          {active ? "지금 하던 걸 마치는 대로 전할게요" : "다음에 시작할 때 함께 전할게요"}
          <button type="button" className="k-link" onClick={onCancel}>
            취소
          </button>
        </p>
      </div>
    </article>
  );
}

type Waiting = "approval" | "question" | null;

function LiveLine({ doing, progress, waiting }: { doing: string; progress: ReturnType<typeof planProgress> | null; waiting: Waiting }) {
  const text = waiting === "approval" ? "허락을 기다리고 있어요" : waiting === "question" ? "답을 기다리고 있어요" : doing;
  return (
    <p id="k-live" className={`k-live ${waiting ? "is-waiting" : ""}`} role="status" aria-live="polite">
      <span className="k-pulse" aria-hidden="true" />
      <span>{text}</span>
      {!waiting && progress?.current && <span className="k-live-step">‘{progress.current}’ 단계</span>}
    </p>
  );
}

interface KairosProps {
  taskId: string;
  turn: KairosTurn;
  times: readonly ItemTime[];
  live: boolean;
  waiting: Waiting;
  planProgress: ReturnType<typeof planProgress> | null;
  active: boolean;
  remote: boolean;
  latestIndex: number;
  acknowledged: ReadonlySet<string>;
  replying: number | null;
  actions: ThreadActions;
}

type Part = { kind: "steps"; steps: Step[] } | { kind: "node"; node: ReactNode };

function KairosMessage({
  taskId,
  turn,
  times,
  live,
  waiting,
  planProgress: progress,
  active,
  remote,
  latestIndex,
  acknowledged,
  replying,
  actions,
}: KairosProps) {
  const body: ReactNode[] = [];
  const how: Part[] = [];
  const files = new Map<string, ChangedFile>();
  let plan: Extract<Item, { kind: "plan" }> | null = null;
  let hasResult = false;
  const pushStep = (step: Step) => {
    const tail = how[how.length - 1];
    if (tail?.kind === "steps") tail.steps.push(step);
    else how.push({ kind: "steps", steps: [step] });
  };
  const allScreens = turn.items.flatMap(({ item }) => (item.kind === "tool" ? item.screens : []));

  for (const { index, item } of turn.items) {
    const anchor = anchorId(taskId, index);
    switch (item.kind) {
      case "text":
        if (item.text.trim()) body.push(<Say key={index} text={item.text} />);
        break;
      case "thinking":
        if (item.text.trim()) pushStep(item);
        break;
      case "tool":
        if (CARD_TOOLS.has(item.name)) break;
        if (item.name === "delegate") {
          how.push({ kind: "node", node: <DelegateGroup key={index} call={item} active={active} waiting={waiting !== null} /> });
          break;
        }
        pushStep(item);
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
      case "approval":
        body.push(
          <ApprovalMessage
            key={index}
            anchor={anchor}
            item={item}
            at={times[index]?.at ?? null}
            waiting={item.approved === null && active}
            remote={remote}
            onAnswer={(approved, remember) => actions.approve(taskId, item.id, approved, remember)}
          />,
        );
        break;
      case "question":
        body.push(
          <QuestionMessage
            key={index}
            anchor={anchor}
            item={item}
            at={times[index]?.at ?? null}
            waiting={!item.answered && active}
            replying={replying === item.id}
            onReply={() => actions.reply(taskId, item)}
            onSkip={() => actions.skip(taskId, item.id)}
          />,
        );
        break;
      case "tamper":
        body.push(<ChangeMessage key={index} anchor={anchor} item={item} />);
        break;
      case "note":
        body.push(
          <div key={index} className="k-note">
            <Icon name="bell" size={16} />
            <div>
              <strong>{item.title}</strong>
              {item.body && <p>{item.body}</p>}
            </div>
          </div>,
        );
        break;
      case "notice":
        body.push(
          <p key={index} className="k-notice">
            {item.text}
          </p>,
        );
        break;
      case "result":
        hasResult = true;
        body.push(
          <ReportMessage
            key={index}
            anchor={anchor}
            taskId={taskId}
            item={item}
            files={[...files.values()]}
            reviewOpen={index === latestIndex && needsReview(item.status) && !acknowledged.has(reviewKey(taskId, index))}
            reviewed={acknowledged.has(reviewKey(taskId, index))}
            canResume={index === latestIndex && RESUMABLE.has(item.status) && !active}
            onAcknowledge={() => actions.acknowledge(reviewKey(taskId, index))}
            onResume={() => actions.resume(taskId)}
            onPreview={(target) => actions.preview(taskId, target)}
          />,
        );
        files.clear();
        break;
      case "user":
        break;
    }
  }
  if (!hasResult && files.size > 0) {
    body.push(<FileChips key="files" files={[...files.values()]} onPreview={(target) => actions.preview(taskId, target)} />);
  }

  const at = turn.items.map(({ index }) => times[index]?.at).find((value): value is number => typeof value === "number") ?? null;
  const stepCount = how.reduce((sum, part) => sum + (part.kind === "steps" ? part.steps.filter((s) => s.kind !== "thinking").length : 1), 0);
  const hasHow = how.length > 0 || plan !== null;
  if (body.length === 0 && !hasHow && !live) return null;

  return (
    <article className="k-turn">
      <Mark size={32} className={`k-turn-mark ${live ? "is-live" : ""}`} />
      <div className="k-turn-body">
        <p className="k-by">
          Kairos {at !== null && <time className="num">{clock(at)}</time>}
        </p>
        {body}
        {live && <LiveLine doing={doingNow(turn.items.map((entry) => entry.item))} progress={progress} waiting={waiting} />}
        {hasHow && (
          <HowItWent live={live} count={stepCount}>
            {plan && plan.steps.length > 0 && <PlanSummary steps={plan.steps} />}
            {how.map((part, index) =>
              part.kind === "steps" ? (
                <StepList
                  key={index}
                  taskId={taskId}
                  steps={part.steps}
                  onOpenScreen={(file) => actions.openScreen(taskId, file, allScreens)}
                  onPreviewPath={(path) => actions.preview(taskId, workFileTarget(path.split(/[\\/]/).pop() || path, path, null))}
                />
              ) : (
                part.node
              ),
            )}
            <ScreenStrip taskId={taskId} files={allScreens} onOpen={(file) => actions.openScreen(taskId, file, allScreens)} />
          </HowItWent>
        )}
      </div>
    </article>
  );
}

function HowItWent({ live, count, children }: { live: boolean; count: number; children: ReactNode }) {
  const [open, setOpen] = useState(false);
  return (
    <div className={`k-how ${open ? "is-open" : ""}`}>
      <button type="button" className="k-how-toggle" aria-expanded={open} onClick={() => setOpen((value) => !value)}>
        <span>{live ? "어떻게 하고 있는지" : "어떻게 했는지"}</span>
        {count > 0 && <span className="k-how-count num">{count}단계</span>}
        <Icon name="chevron" size={14} />
      </button>
      {open && <div className="k-how-body">{children}</div>}
    </div>
  );
}

function Say({ text }: { text: string }) {
  return (
    <div className="k-say">
      <Markdown text={text} />
      <div className="k-say-tools">
        <CopyButton text={text} label="복사" className="copy-button subtle" />
      </div>
    </div>
  );
}

function When({ at }: { at: number | null }) {
  return at !== null ? <time className="num">{clock(at)}</time> : null;
}

function ApprovalMessage({
  anchor,
  item,
  at,
  waiting,
  remote,
  onAnswer,
}: {
  anchor: string;
  item: ApprovalItem;
  at: number | null;
  waiting: boolean;
  remote: boolean;
  onAnswer: (approved: boolean, remember?: Remember) => void;
}) {
  const [more, setMore] = useState(false);
  const [details, setDetails] = useState(false);
  const sentences = approvalSentences(item);
  const offer = remote ? null : item.offer;
  const described = offer ? describeRule(offer.rule) : null;
  const raw = (
    <pre className="k-raw" aria-label="실제로 실행할 내용">
      {actionLabel(item.action)}
    </pre>
  );
  if (!waiting) {
    const verdict =
      item.approved === true
        ? `허용하셨어요${item.remember === "task" ? ". 이 대화에서는 다시 묻지 않아요" : item.remember === "always" ? ". 앞으로 같은 일은 묻지 않아요" : ""}`
        : item.approved === false
          ? "거절하셨어요"
          : "답을 받기 전에 끝났어요";
    return (
      <div id={anchor} className="k-ask is-resolved">
        <div className="k-verdict">
          <Seal label={item.approved === true ? "허용" : item.approved === false ? "거절" : "종료"} muted={item.approved !== true} />
          <span>
            {approvalNoun(item)} · {verdict}
            {item.via ? ` (${item.via}에서)` : ""}
          </span>
          <button type="button" className="k-link" aria-expanded={details} onClick={() => setDetails((value) => !value)}>
            {details ? "접기" : "자세히"}
          </button>
        </div>
        {details && raw}
      </div>
    );
  }
  return (
    <div id={anchor} className="k-ask is-open" role="group" aria-label="허락 요청">
      <p className="k-kind">
        <Icon name="stamp" size={16} />
        허락해 주세요
        {item.helper && <span className="k-kind-sub">· 도우미 {item.helper.id}</span>}
        <When at={at} />
      </p>
      <p className="k-ask-text">{sentences.join(". ")}.</p>
      <button type="button" className="k-link k-raw-toggle" aria-expanded={details} onClick={() => setDetails((value) => !value)}>
        {details ? "실행할 내용 접기" : "실행할 내용 보기"}
      </button>
      {details && raw}
      <div className="k-acts">
        <button type="button" className="k-btn is-primary" onClick={() => onAnswer(true)}>
          허용
        </button>
        <button type="button" className="k-btn" onClick={() => onAnswer(false)}>
          거절
        </button>
        {offer && described && (
          <button type="button" className="k-link" aria-expanded={more} onClick={() => setMore((value) => !value)}>
            다른 선택
          </button>
        )}
      </div>
      {more && offer && described && (
        <div className="k-more" role="group" aria-label="다른 선택">
          <button type="button" className="k-btn is-quiet" onClick={() => onAnswer(true, "task")}>
            이 대화에서는 묻지 않고 허용
          </button>
          {offer.always && (
            <button type="button" className="k-btn is-quiet" onClick={() => onAnswer(true, "always")}>
              앞으로 늘 허용
            </button>
          )}
          <p className="k-more-note">
            늘 허용하면: {described.kind} <code>{described.what}</code>. {described.limits}
          </p>
        </div>
      )}
    </div>
  );
}

function QuestionMessage({
  anchor,
  item,
  at,
  waiting,
  replying,
  onReply,
  onSkip,
}: {
  anchor: string;
  item: QuestionItem;
  at: number | null;
  waiting: boolean;
  replying: boolean;
  onReply: () => void;
  onSkip: () => void;
}) {
  if (!waiting) {
    return (
      <div id={anchor} className="k-ask is-resolved">
        <p className="k-ask-q">{item.question}</p>
        <div className="k-verdict">
          <Seal label={item.answer ? "결정" : "넘김"} muted={!item.answer} />
          <span>
            {item.answer ? <>답하셨어요: {item.answer}</> : item.answered ? "답하지 않고 넘어갔어요" : "답을 받기 전에 끝났어요"}
            {item.via ? ` (${item.via}에서)` : ""}
          </span>
        </div>
      </div>
    );
  }
  return (
    <div id={anchor} className={`k-ask is-open ${replying ? "is-replying" : ""}`} role="group" aria-label="질문">
      <p className="k-kind">
        <Icon name="ask" size={16} />
        여쭤볼게요
        <When at={at} />
      </p>
      <p className="k-ask-text">{item.question}</p>
      <div className="k-acts">
        {replying ? (
          <span className="k-hint-inline">
            <Icon name="arrowDown" size={14} />
            아래 입력창에 쓰시면 답이 돼요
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

function ChangeMessage({ anchor, item }: { anchor: string; item: TamperItem }) {
  const [outcome, setOutcome] = useState<"kept" | "restored" | null>(item.outcome);
  const resolved = outcome ?? item.outcome;
  if (resolved) {
    return (
      <div id={anchor} className="k-ask is-resolved">
        <div className="k-verdict">
          <Seal label="확인" />
          <span>{resolved === "restored" ? "바뀐 보호 파일을 이전 내용으로 되돌렸어요." : "바뀐 보호 파일을 그대로 두셨어요."}</span>
        </div>
      </div>
    );
  }
  return (
    <div id={anchor} className="k-ask is-open" role="group" aria-label="보호된 파일이 바뀜">
      <p className="k-kind">
        <Icon name="shield" size={16} />
        확인해 주세요
      </p>
      <p className="k-ask-text">제가 실행한 명령이 보호된 파일을 직접 바꿨어요. 바뀐 내용을 보시고 정해 주세요.</p>
      {item.files.length > 0 && <p className="k-quiet">{item.files.slice(0, 6).join(", ")}</p>}
      <ChangeActions id={item.id} canRestore={item.canRestore} onResolved={setOutcome} />
    </div>
  );
}

function basename(path: string): string {
  return path.split(/[\\/]/).filter(Boolean).pop() ?? path;
}

function FileChips({ files, extra = [], onPreview }: { files: ChangedFile[]; extra?: string[]; onPreview: (target: PreviewTarget) => void }) {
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

const OUTCOME_ICON = { done: "check", partial: "clock", blocked: "x", check: "eye", stopped: "stop", failed: "x" } as const;

/** Why a run stopped, in words; the server's own message stays behind 자세히. */
function stopWords(item: ResultItem): string {
  switch (item.status) {
    case "stopped":
      return "말씀대로 멈췄어요.";
    case "interrupted":
      return "도중에 끊겼어요. 이어서 할 수 있어요.";
    case "budget_exceeded":
    case "turn_limit":
      return "정해 둔 한도에 닿아 멈췄어요.";
    case "refused":
      return "이 일은 하지 않았어요.";
    default:
      return "일을 끝내지 못했어요.";
  }
}

function ReportMessage({
  anchor,
  taskId,
  item,
  files,
  reviewOpen,
  reviewed,
  canResume,
  onAcknowledge,
  onResume,
  onPreview,
}: {
  anchor: string;
  taskId: string;
  item: ResultItem;
  files: ChangedFile[];
  reviewOpen: boolean;
  reviewed: boolean;
  canResume: boolean;
  onAcknowledge: () => void;
  onResume: () => void;
  onPreview: (target: PreviewTarget) => void;
}) {
  const [details, setDetails] = useState(false);
  const outcome = outcomeOf(item.status);
  const report = item.report;
  const plain = item.status === "completed" && !report;
  if (plain && files.length === 0) return null;
  if (plain) {
    return (
      <div id={anchor}>
        <FileChips files={files} onPreview={onPreview} />
      </div>
    );
  }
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
    <section id={anchor} className={`k-report is-${outcome}`} aria-label={`결과: ${outcomeLabel(item.status)}`} data-task={taskId}>
      <p className="k-outcome">
        <Icon name={OUTCOME_ICON[outcome]} size={15} />
        {outcomeLabel(item.status)}
      </p>
      {report?.did ? (
        <p className="k-report-did">{report.did}</p>
      ) : reportable ? (
        <p className="k-report-did">{item.message}</p>
      ) : (
        <p className="k-report-did">{stopWords(item)}</p>
      )}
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
      {(!reportable || (item.status === "needs_confirmation" && !report)) && (
        <>
          <button type="button" className="k-link" aria-expanded={details} onClick={() => setDetails((value) => !value)}>
            {details ? "접기" : "자세히"}
          </button>
          {details && <p className="k-raw-note">{item.message}</p>}
        </>
      )}
      {(reviewOpen || canResume) && (
        <div className="k-acts">
          {canResume && (
            <button type="button" className="k-btn is-primary" onClick={onResume}>
              이어서 하기
            </button>
          )}
          {reviewOpen && (
            <button type="button" className="k-btn" onClick={onAcknowledge}>
              확인했어요
            </button>
          )}
        </div>
      )}
      {reviewed && (
        <div className="k-verdict is-small">
          <Seal label="확인" />
          <span>확인하셨어요.</span>
        </div>
      )}
    </section>
  );
}
