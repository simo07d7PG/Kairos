import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { ApprovalCard, QuestionCard, ResultLine } from "./Cards";
import { CopyButton } from "./CodeBlock";
import { SentAttachments } from "./Attachments";
import { ChatComposer } from "./ChatComposer";
import { Markdown } from "./Markdown";
import { PlanPinned, PlanSummary } from "./PlanView";
import { PreviewPanel } from "./Preview";
import { ResultFiles } from "./ResultFiles";
import { ScreenViewer } from "./Screens";
import { StepGroup } from "./Steps";
import { AuthError, api, followTask } from "./api";
import { STATUS_LABEL, formatCost, statusTone, titleOf } from "./format";
import { Icon } from "./icons";
import { attachmentTarget, workFileTarget, type PreviewTarget } from "./preview";
import { apply, build, emptyTimeline, screenFiles, toBlocks, type Block, type Timeline } from "./timeline";
import { ACTIVE, RESUMABLE, type AttachmentInfo, type PlanStep, type TaskSummary } from "./types";

interface Props {
  taskId: string;
  /** The server's data folder, so attachments can be opened from the preview. */
  dataDir: string | null;
  onAuthError: () => void;
  onSummary: (summary: TaskSummary) => void;
  onDeleted: () => void;
}

export function TaskView({ taskId, dataDir, onAuthError, onSummary, onDeleted }: Props) {
  const [summary, setSummary] = useState<TaskSummary | null>(null);
  const [timeline, setTimeline] = useState<Timeline>(emptyTimeline);
  const [error, setError] = useState<string | null>(null);
  const [sending, setSending] = useState(false);
  const [showJump, setShowJump] = useState(false);
  const [plan, setPlan] = useState<PlanStep[]>([]);
  const [preview, setPreview] = useState<PreviewTarget | null>(null);
  const [viewing, setViewing] = useState<string | null>(null);
  const scroller = useRef<HTMLDivElement>(null);
  const stickToBottom = useRef(true);

  useEffect(() => {
    const controller = new AbortController();
    setSummary(null);
    setPlan([]);
    setTimeline(emptyTimeline);
    setError(null);
    stickToBottom.current = true;
    followTask(
      taskId,
      {
        onSnapshot: (snapshot) => {
          setSummary(snapshot.task);
          setPlan(snapshot.plan ?? []);
          setTimeline(build(snapshot.events));
        },
        onEvent: (event) => {
          setTimeline((current) => apply(current, event));
          if (event.type === "plan") setPlan(event.steps);
          if (event.type === "user_message") setPlan([]);
          setSummary((current) => {
            if (!current) return current;
            const next = { ...current };
            if (event.type === "turn_started") next.turns = event.turn;
            if (event.type === "turn_finished") next.cost_usd = event.cost_usd;
            if (event.type === "approval_requested") next.status = "waiting_approval";
            if (event.type === "question_asked") next.status = "waiting_answer";
            if (
              event.type === "approval_resolved" ||
              event.type === "question_answered" ||
              event.type === "resumed" ||
              event.type === "user_message"
            )
              next.status = "running";
            if (event.type === "finished") next.status = event.status;
            return next;
          });
        },
      },
      controller.signal,
    ).catch((err: unknown) => {
      if (err instanceof AuthError) onAuthError();
      else setError(err instanceof Error ? err.message : String(err));
    });
    return () => controller.abort();
  }, [taskId, onAuthError]);

  useEffect(() => {
    if (summary) onSummary(summary);
  }, [summary, onSummary]);

  useLayoutEffect(() => {
    const element = scroller.current;
    if (element && stickToBottom.current) element.scrollTop = element.scrollHeight;
  }, [timeline]);

  function onScroll() {
    const element = scroller.current;
    if (!element) return;
    const near = element.scrollHeight - element.scrollTop - element.clientHeight < 80;
    stickToBottom.current = near;
    setShowJump((current) => (current === !near ? current : !near));
  }

  function jumpToBottom() {
    const element = scroller.current;
    if (!element) return;
    stickToBottom.current = true;
    element.scrollTo({ top: element.scrollHeight, behavior: "smooth" });
  }

  const fail = useCallback(
    (err: unknown) => {
      if (err instanceof AuthError) onAuthError();
      else setError(err instanceof Error ? err.message : String(err));
    },
    [onAuthError],
  );

  async function run(action: () => Promise<unknown>) {
    setError(null);
    try {
      await action();
    } catch (err) {
      fail(err);
    }
  }

  async function remove() {
    if (!window.confirm("이 대화와 기록(대화 내용, 백업 파일)을 삭제할까요? 되돌릴 수 없습니다.")) return;
    setError(null);
    try {
      await api.remove(taskId);
      onDeleted();
    } catch (err) {
      fail(err);
    }
  }

  async function send(text: string, uploads: string[]): Promise<boolean> {
    setSending(true);
    setError(null);
    try {
      const next = await api.sendMessage(taskId, text, uploads);
      stickToBottom.current = true;
      setSummary((current) => (current ? { ...current, status: next.status } : current));
      return true;
    } catch (err) {
      fail(err);
      return false;
    } finally {
      setSending(false);
    }
  }

  const active = summary ? ACTIVE.has(summary.status) : false;
  const blocks = useMemo(() => toBlocks(timeline.items, active), [timeline.items, active]);
  const screens = useMemo(() => screenFiles(timeline.items), [timeline.items]);
  const closeViewer = useCallback(() => setViewing(null), []);
  const closePreview = useCallback(() => setPreview(null), []);
  const previewPath = useCallback((path: string) => {
    const base = path.split(/[\\/]/).pop() || path;
    setPreview(workFileTarget(base, path, null));
  }, []);
  const previewAttachment = useCallback(
    (item: AttachmentInfo) => setPreview(attachmentTarget(item.name, item.size, taskId, dataDir)),
    [taskId, dataDir],
  );

  if (!summary) {
    return (
      <div className="conv loading" aria-busy="true">
        {error ? <p className="banner bad">{error}</p> : <p className="hint">불러오는 중…</p>}
      </div>
    );
  }

  const waiting = summary.status === "waiting_approval" || summary.status === "waiting_answer";
  const resumable = RESUMABLE.has(summary.status);
  const approve = (id: number, approved: boolean) => void run(() => api.approve(taskId, id, approved));
  const answer = (id: number, text: string) => void run(() => api.answer(taskId, id, text));

  return (
    <div className={`task-layout ${preview ? "with-preview" : ""}`}>
    <div className="conv">
      <header className="conv-header">
        <h1 className="conv-name" title={summary.prompt}>
          {titleOf(summary.prompt)}
        </h1>
        <span className={`chip ${statusTone(summary.status)}`}>{STATUS_LABEL[summary.status]}</span>
        <span className="meta">
          {summary.turns}회 · {formatCost(timeline.costUsd || summary.cost_usd)}
        </span>
        <TaskMenu
          workdir={summary.workdir}
          askEveryCommand={summary.ask_every_command}
          canResume={resumable}
          canDelete={!active}
          onResume={() => void run(() => api.resume(taskId))}
          onOpenFolder={() => void run(() => api.open(taskId, null, false))}
          onDelete={() => void remove()}
        />
      </header>

      <div className="conv-body">
      <div className="conv-scroll" ref={scroller} onScroll={onScroll}>
        <div className="conv-column">
          <UserTurn
            taskId={taskId}
            text={summary.prompt}
            attachments={summary.attachments ?? []}
            onPreview={previewAttachment}
          />
          {blocks.map((block, index) => (
            <BlockView
              key={index}
              taskId={taskId}
              block={block}
              active={active}
              waiting={waiting}
              onApprove={approve}
              onAnswer={answer}
              onPreview={setPreview}
              onPreviewPath={previewPath}
              onPreviewAttachment={previewAttachment}
              onOpenScreen={setViewing}
            />
          ))}
          {summary.status === "running" && (
            <p className="working" role="status" aria-live="polite">
              <span className="pulse" aria-hidden="true" /> 작업 중
            </p>
          )}
          {waiting && (
            <p className="working attention" role="status" aria-live="polite">
              {summary.status === "waiting_approval" ? "승인을 기다리는 중입니다" : "답변을 기다리는 중입니다"}
            </p>
          )}
          {error && (
            <p className="banner bad" role="alert">
              {error}
            </p>
          )}
        </div>
      </div>
      {showJump && (
        <button type="button" className="jump" onClick={jumpToBottom} aria-label="맨 아래로" title="맨 아래로">
          <Icon name="arrowDown" size={16} />
        </button>
      )}
      </div>

      <div className="conv-dock">
        <div className="dock-inner">
          {active && plan.length > 0 && <PlanPinned steps={plan} />}
          {resumable && (
            <div className="resume-bar">
              <span>작업이 끝나기 전에 멈췄습니다.</span>
              <button type="button" className="secondary compact" onClick={() => void run(() => api.resume(taskId))}>
                <Icon name="refresh" size={15} /> 이어서 진행
              </button>
            </div>
          )}
          <ChatComposer
            key={taskId}
            status={summary.status}
            active={active}
            busy={sending}
            onSend={send}
            onStop={() => void run(() => api.stop(taskId))}
          />
        </div>
      </div>
    </div>
    {preview && <PreviewPanel taskId={taskId} target={preview} onClose={closePreview} />}
    {viewing && <ScreenViewer taskId={taskId} files={screens} start={viewing} onClose={closeViewer} />}
    </div>
  );
}

function UserTurn({
  taskId,
  text,
  attachments,
  onPreview,
}: {
  taskId: string;
  text: string;
  attachments: AttachmentInfo[];
  onPreview: (item: AttachmentInfo) => void;
}) {
  return (
    <div className="user-turn">
      <div className="user-stack">
        <SentAttachments taskId={taskId} items={attachments} onPreview={onPreview} />
        <div className="user-bubble">{text}</div>
      </div>
    </div>
  );
}

interface BlockProps {
  taskId: string;
  block: Block;
  active: boolean;
  waiting: boolean;
  onApprove: (id: number, approved: boolean) => void;
  onAnswer: (id: number, answer: string) => void;
  onPreview: (target: PreviewTarget) => void;
  onPreviewPath: (path: string) => void;
  onPreviewAttachment: (item: AttachmentInfo) => void;
  onOpenScreen: (file: string) => void;
}

function BlockView({
  taskId,
  block,
  active,
  waiting,
  onApprove,
  onAnswer,
  onPreview,
  onPreviewPath,
  onPreviewAttachment,
  onOpenScreen,
}: BlockProps) {
  switch (block.kind) {
    case "user":
      return <UserTurn taskId={taskId} text={block.text} attachments={block.attachments} onPreview={onPreviewAttachment} />;
    case "text":
      return (
        <div className="assistant-text">
          <Markdown text={block.text} />
          <div className="answer-actions">
            <CopyButton text={block.text} label="답변 복사" className="copy-button subtle" />
          </div>
        </div>
      );
    case "steps":
      return (
        <StepGroup
          taskId={taskId}
          steps={block.steps}
          running={block.running}
          active={active}
          waiting={waiting}
          onOpenScreen={onOpenScreen}
          onPreviewPath={onPreviewPath}
        />
      );
    case "plan":
      return <PlanSummary steps={block.steps} />;
    case "approval":
      return <ApprovalCard item={block} active={active} onApprove={onApprove} />;
    case "question":
      return <QuestionCard item={block} active={active} onAnswer={onAnswer} />;
    case "notice":
      return <p className="notice">{block.text}</p>;
    case "files":
      return <ResultFiles taskId={taskId} files={block.files} onPreview={onPreview} />;
    case "result":
      return <ResultLine item={block} />;
  }
}

function TaskMenu({
  workdir,
  askEveryCommand,
  canResume,
  canDelete,
  onResume,
  onOpenFolder,
  onDelete,
}: {
  workdir: string;
  askEveryCommand: boolean;
  canResume: boolean;
  canDelete: boolean;
  onResume: () => void;
  onOpenFolder: () => void;
  onDelete: () => void;
}) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (!open) return;
    function onKey(event: KeyboardEvent) {
      if (event.key === "Escape") {
        event.stopPropagation();
        setOpen(false);
        trigger.current?.focus();
      }
    }
    function onDown(event: MouseEvent) {
      if (root.current && !root.current.contains(event.target as Node)) setOpen(false);
    }
    window.addEventListener("keydown", onKey, true);
    window.addEventListener("mousedown", onDown);
    return () => {
      window.removeEventListener("keydown", onKey, true);
      window.removeEventListener("mousedown", onDown);
    };
  }, [open]);

  return (
    <div className="menu-root" ref={root}>
      <button
        ref={trigger}
        type="button"
        className="icon-button"
        aria-haspopup="menu"
        aria-expanded={open}
        aria-label="대화 메뉴"
        title="대화 메뉴"
        onClick={() => setOpen((value) => !value)}
      >
        <Icon name="more" />
      </button>
      {open && (
        <div className="menu" role="menu">
          <div className="menu-info">
            <span className="menu-info-label">작업 폴더</span>
            <code>{workdir}</code>
            {askEveryCommand && <span className="menu-info-label">모든 명령을 실행 전에 확인합니다</span>}
          </div>
          <button
            type="button"
            role="menuitem"
            onClick={() => {
              setOpen(false);
              onOpenFolder();
            }}
          >
            <Icon name="external" size={16} /> 작업 폴더 열기
          </button>
          {canResume && (
            <button
              type="button"
              role="menuitem"
              onClick={() => {
                setOpen(false);
                onResume();
              }}
            >
              <Icon name="refresh" size={16} /> 이어서 진행
            </button>
          )}
          {canDelete && (
            <button
              type="button"
              role="menuitem"
              className="danger-item"
              onClick={() => {
                setOpen(false);
                onDelete();
              }}
            >
              <Icon name="trash" size={16} /> 삭제
            </button>
          )}
        </div>
      )}
    </div>
  );
}
