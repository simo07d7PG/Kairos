import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { ApprovalCard, AutoApprovedLine, QuestionCard, ResultLine, TamperCard } from "./Cards";
import { OptionsDialog, summarizeOptions } from "./ConversationOptions";
import { CopyButton } from "./CodeBlock";
import { copyText } from "./clipboard";
import { downloadText } from "./download";
import { conversationMarkdown, exportFileName } from "./exportMarkdown";
import { highlightFirstMatch } from "./findInPage";
import { SentAttachments } from "./Attachments";
import { ChatComposer } from "./ChatComposer";
import { Markdown } from "./Markdown";
import { PlanPinned, PlanSummary } from "./PlanView";
import { PreviewPanel } from "./Preview";
import { ResultFiles } from "./ResultFiles";
import { ScreenViewer } from "./Screens";
import { DelegateGroup } from "./Helpers";
import { StepGroup } from "./Steps";
import { AuthError, api, followTask, isRemote } from "./api";
import { STATUS_LABEL, displayTitle, formatCost, statusTone } from "./format";
import { Icon } from "./icons";
import { originTag } from "./proactiveFormat";
import type { ScheduleDraft } from "./Proactive";
import { attachmentTarget, workFileTarget, type PreviewTarget } from "./previewKind";
import { apply, build, emptyTimeline, screenFiles, toBlocks, type Block, type Timeline } from "./timeline";
import {
  ACTIVE,
  RESUMABLE,
  type AttachmentInfo,
  type Info,
  type PlanStep,
  type Project,
  type QueuedMessage,
  type Remember,
  type TaskSummary,
} from "./types";

interface Props {
  taskId: string;
  /** The server's data folder, so attachments can be opened from the preview. */
  dataDir: string | null;
  projects: Project[];
  info: Info | null;
  /** A search to show the first match of once the conversation has loaded. */
  find: { query: string; nonce: number } | null;
  onAuthError: () => void;
  onSummary: (summary: TaskSummary) => void;
  onDeleted: () => void;
  /** Opens the schedule dialog with this conversation's prompt. */
  onMakeSchedule: (draft: ScheduleDraft) => void;
}

export function TaskView({ taskId, dataDir, projects, info, find, onAuthError, onSummary, onDeleted, onMakeSchedule }: Props) {
  const [summary, setSummary] = useState<TaskSummary | null>(null);
  const [timeline, setTimeline] = useState<Timeline>(emptyTimeline);
  const [error, setError] = useState<string | null>(null);
  const [sending, setSending] = useState(false);
  const [showJump, setShowJump] = useState(false);
  const [plan, setPlan] = useState<PlanStep[]>([]);
  const [queued, setQueued] = useState<QueuedMessage[]>([]);
  const [renaming, setRenaming] = useState(false);
  const [redo, setRedo] = useState<"edit" | "regenerate" | null>(null);
  const [flash, setFlash] = useState<string | null>(null);
  const [optionsOpen, setOptionsOpen] = useState(false);
  const [preview, setPreview] = useState<PreviewTarget | null>(null);
  const [viewing, setViewing] = useState<string | null>(null);
  const scroller = useRef<HTMLDivElement>(null);
  const stickToBottom = useRef(true);

  useEffect(() => {
    const controller = new AbortController();
    setSummary(null);
    setPlan([]);
    setQueued([]);
    setRedo(null);
    setRenaming(false);
    setTimeline(emptyTimeline);
    setError(null);
    stickToBottom.current = true;
    followTask(
      taskId,
      {
        onSnapshot: (snapshot) => {
          setSummary(snapshot.task);
          setPlan(snapshot.plan ?? []);
          setQueued(snapshot.queued ?? []);
          setTimeline(build(snapshot.events));
        },
        onEvent: (event) => {
          if (event.type === "queue") {
            setQueued(event.messages);
            return;
          }
          if (event.type === "summary") {
            setSummary(event.task);
            return;
          }
          if (event.type === "rewound") {
            // The last turn is being run again: what remains of the log replaces the timeline.
            setTimeline(build(event.events));
            setPlan([]);
            setSummary((current) => (current ? { ...current, status: "running" } : current));
            return;
          }
          setTimeline((current) => apply(current, event));
          if (event.type === "plan") setPlan(event.steps);
          if (event.type === "user_message" && !event.steered) setPlan([]);
          setSummary((current) => {
            if (!current) return current;
            const next = { ...current };
            if (event.type === "turn_started") next.turns = event.turn;
            if (event.type === "turn_finished") next.cost_usd = event.cost_usd;
            if (event.type === "helper_cost") next.cost_usd = event.total_usd;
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

  // Opened from a search result: scroll to the first match and mark it for a moment.
  const loaded = summary !== null;
  useEffect(() => {
    if (!find || !loaded) return;
    let clear: (() => void) | null = null;
    let remove: ReturnType<typeof setTimeout> | undefined;
    const start = setTimeout(() => {
      const root = scroller.current;
      if (!root) return;
      clear = highlightFirstMatch(root, find.query);
      if (clear !== null) stickToBottom.current = false;
      remove = setTimeout(() => clear?.(), 3500);
    }, 120);
    return () => {
      clearTimeout(start);
      clearTimeout(remove);
      clear?.();
    };
  }, [find, loaded]);

  useEffect(() => {
    if (!flash) return;
    const timer = setTimeout(() => setFlash(null), 2200);
    return () => clearTimeout(timer);
  }, [flash]);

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

  async function patch(change: Parameters<typeof api.update>[1]) {
    await run(async () => {
      const next = await api.update(taskId, change);
      setSummary(next);
    });
  }

  async function redoWith(action: () => Promise<TaskSummary>) {
    setSending(true);
    setError(null);
    try {
      const next = await action();
      stickToBottom.current = true;
      setRedo(null);
      setSummary((current) => (current ? { ...current, status: next.status } : current));
    } catch (err) {
      fail(err);
    } finally {
      setSending(false);
    }
  }

  async function copyConversation() {
    if (!summary) return;
    const ok = await copyText(markdown());
    setFlash(ok ? "대화를 Markdown으로 복사했습니다" : "복사하지 못했습니다");
  }

  function markdown(): string {
    const current = summary as TaskSummary;
    return conversationMarkdown({
      title: displayTitle(current),
      createdAt: current.created_at,
      prompt: current.prompt,
      attachments: current.attachments ?? [],
      items: timeline.items,
    });
  }

  function exportConversation() {
    if (!summary) return;
    downloadText(exportFileName(displayTitle(summary), summary.created_at), markdown());
    setFlash("Markdown 파일로 내보냈습니다");
  }

  async function cancelQueued(id: number) {
    await run(() => api.cancelQueued(taskId, id));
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
  // Only the last user turn can be edited, and only its last answer run again.
  const lastUser = useMemo(() => blocks.reduce((at, block, index) => (block.kind === "user" ? index : at), -1), [blocks]);
  const lastAnswer = useMemo(() => blocks.reduce((at, block, index) => (block.kind === "text" ? index : at), -1), [blocks]);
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
  // A paired phone reads, answers, steers and stops; renaming, rules, folders and deleting stay at the PC.
  const remote = isRemote();
  const approve = (id: number, approved: boolean, remember?: Remember) =>
    void run(() => api.approve(taskId, id, approved, remember ?? null));
  const answer = (id: number, text: string) => void run(() => api.answer(taskId, id, text));

  return (
    <div className={`task-layout ${preview ? "with-preview" : ""}`}>
    <div className="conv">
      <header className="conv-header">
        {renaming ? (
          <TitleEditor
            initial={displayTitle(summary)}
            onDone={(value) => {
              setRenaming(false);
              if (value !== null && value !== displayTitle(summary)) void patch({ title: value });
            }}
          />
        ) : (
          <h1
            className="conv-name"
            title={remote ? summary.prompt : `${summary.prompt}\n(두 번 눌러 이름 바꾸기)`}
            onDoubleClick={remote ? undefined : () => setRenaming(true)}
          >
            {displayTitle(summary)}
          </h1>
        )}
        {!remote && (
          <button
            type="button"
            className={`icon-button star-button ${summary.starred ? "on" : ""}`}
            aria-pressed={summary.starred}
            aria-label={summary.starred ? "즐겨찾기 해제" : "즐겨찾기"}
            title={summary.starred ? "즐겨찾기 해제" : "즐겨찾기"}
            onClick={() => void patch({ starred: !summary.starred })}
          >
            <Icon name="star" size={17} filled={summary.starred} />
          </button>
        )}
        {originTag(summary.origin) && (
          <span className={`chip origin-chip ${summary.origin}`} title={originTag(summary.origin)?.title}>
            {originTag(summary.origin)?.label}
          </span>
        )}
        <span className={`chip ${statusTone(summary.status)}`}>{STATUS_LABEL[summary.status]}</span>
        <span className="meta">
          {summary.turns}회 · {formatCost(timeline.costUsd || summary.cost_usd)}
        </span>
        {flash && (
          <span className="flash" role="status">
            {flash}
          </span>
        )}
        <TaskMenu
          remote={remote}
          projects={projects}
          projectId={summary.project_id}
          starred={summary.starred}
          onRename={() => setRenaming(true)}
          onStar={() => void patch({ starred: !summary.starred })}
          onMove={(id) => void patch({ project_id: id ?? "" })}
          onCopy={() => void copyConversation()}
          onExport={exportConversation}
          workdir={summary.workdir}
          askEveryCommand={summary.ask_every_command}
          optionsSummary={info ? summarizeOptions(summary.options ?? {}, info) : ""}
          onOptions={info && !remote ? () => setOptionsOpen(true) : null}
          canResume={resumable}
          canDelete={!active}
          onMakeSchedule={() =>
            onMakeSchedule({
              // A run's title ends with its date; the schedule is named without it.
              name: displayTitle(summary).replace(/ · .*$/, ""),
              prompt: summary.prompt,
              workdir: summary.workdir,
              projectId: summary.project_id,
              options: summary.options ?? {},
            })
          }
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
            redo={
              lastUser === -1 && !active && !remote
                ? {
                    editing: redo === "edit",
                    busy: sending,
                    onStart: () => setRedo("edit"),
                    onCancel: () => setRedo(null),
                    onSave: (text) => void redoWith(() => api.editLast(taskId, text)),
                  }
                : null
            }
          />
          {blocks.map((block, index) => (
            <BlockView
              key={index}
              taskId={taskId}
              block={block}
              redoUser={
                block.kind === "user" && index === lastUser && !active && !remote
                  ? {
                      editing: redo === "edit",
                      busy: sending,
                      onStart: () => setRedo("edit"),
                      onCancel: () => setRedo(null),
                      onSave: (text) => void redoWith(() => api.editLast(taskId, text)),
                    }
                  : null
              }
              redoAnswer={
                block.kind === "text" && index === lastAnswer && index > lastUser && !active && !remote
                  ? {
                      confirming: redo === "regenerate",
                      busy: sending,
                      onStart: () => setRedo("regenerate"),
                      onCancel: () => setRedo(null),
                      onConfirm: () => void redoWith(() => api.regenerate(taskId)),
                    }
                  : null
              }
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
          {queued.map((message) => (
            <QueuedTurn
              key={message.id}
              taskId={taskId}
              message={message}
              active={active}
              onPreview={previewAttachment}
              onCancel={() => void cancelQueued(message.id)}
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
            info={info}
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
    {optionsOpen && info && (
      <OptionsDialog
        taskId={taskId}
        info={info}
        initial={summary.options ?? {}}
        running={active}
        onSaved={() => setOptionsOpen(false)}
        onAuthError={onAuthError}
        onClose={() => setOptionsOpen(false)}
      />
    )}
    {preview && <PreviewPanel taskId={taskId} target={preview} onClose={closePreview} />}
    {viewing && <ScreenViewer taskId={taskId} files={screens} start={viewing} onClose={closeViewer} />}
    </div>
  );
}

interface UserRedo {
  editing: boolean;
  busy: boolean;
  onStart: () => void;
  onCancel: () => void;
  onSave: (text: string) => void;
}

interface AnswerRedo {
  confirming: boolean;
  busy: boolean;
  onStart: () => void;
  onCancel: () => void;
  onConfirm: () => void;
}

function UserTurn({
  taskId,
  text,
  attachments,
  steered = false,
  redo = null,
  onPreview,
}: {
  taskId: string;
  text: string;
  attachments: AttachmentInfo[];
  steered?: boolean;
  redo?: UserRedo | null;
  onPreview: (item: AttachmentInfo) => void;
}) {
  return (
    <div className="user-turn">
      <div className="user-stack">
        <SentAttachments taskId={taskId} items={attachments} onPreview={onPreview} />
        {redo?.editing ? (
          <EditBox text={text} hasAttachments={attachments.length > 0} redo={redo} />
        ) : (
          <>
            {steered && <span className="turn-label">실행 중 추가 지시</span>}
            <div className="user-bubble">{text}</div>
            {redo && (
              <div className="turn-actions">
                <button type="button" className="copy-button subtle" onClick={redo.onStart} aria-label="메시지 수정">
                  <Icon name="pencil" size={14} />
                  <span>수정</span>
                </button>
              </div>
            )}
          </>
        )}
      </div>
    </div>
  );
}

function EditBox({ text, hasAttachments, redo }: { text: string; hasAttachments: boolean; redo: UserRedo }) {
  const [value, setValue] = useState(text);
  const input = useRef<HTMLTextAreaElement>(null);
  useEffect(() => {
    const element = input.current;
    if (!element) return;
    element.focus();
    element.setSelectionRange(element.value.length, element.value.length);
  }, []);
  useEffect(() => {
    const element = input.current;
    if (!element) return;
    element.style.height = "auto";
    element.style.height = `${Math.min(element.scrollHeight, 320)}px`;
  }, [value]);
  const changed = value.trim() !== "" && value.trim() !== text.trim();
  return (
    <div className="edit-box">
      <label className="sr-only" htmlFor="edit-last">
        메시지 수정
      </label>
      <textarea
        id="edit-last"
        ref={input}
        value={value}
        rows={2}
        onChange={(event) => setValue(event.target.value)}
        onKeyDown={(event) => {
          if (event.key === "Escape") {
            event.stopPropagation();
            redo.onCancel();
          } else if (event.key === "Enter" && (event.ctrlKey || event.metaKey) && value.trim()) {
            event.preventDefault();
            redo.onSave(value);
          }
        }}
      />
      <p className="redo-note">
        저장하면 이 메시지 뒤의 답변이 지워지고 이 메시지부터 다시 실행합니다. 이미 바뀐 파일은 되돌려지지 않습니다.
        {hasAttachments ? " 첨부 파일은 그대로 유지됩니다." : ""} 지금까지 쓴 비용은 그대로 합산됩니다.
      </p>
      <div className="redo-actions">
        <button type="button" className="secondary compact" onClick={redo.onCancel}>
          취소
        </button>
        <button
          type="button"
          className="primary compact"
          disabled={redo.busy || !value.trim()}
          onClick={() => redo.onSave(value)}
          title={changed ? undefined : "내용이 같아도 다시 실행합니다"}
        >
          저장하고 다시 실행
        </button>
      </div>
    </div>
  );
}

/** A message sent while the task runs that the assistant has not taken yet. */
function QueuedTurn({
  taskId,
  message,
  active,
  onPreview,
  onCancel,
}: {
  taskId: string;
  message: QueuedMessage;
  active: boolean;
  onPreview: (item: AttachmentInfo) => void;
  onCancel: () => void;
}) {
  return (
    <div className="user-turn queued">
      <div className="user-stack">
        <SentAttachments taskId={taskId} items={message.attachments} onPreview={onPreview} />
        <div className="user-bubble pending">{message.text}</div>
        <div className="pending-row">
          <span className="pending-label">
            {active ? "보내는 중 · 다음 단계 전에 전달됩니다" : "대기 중 · 이어서 진행하거나 다음에 보낼 때 함께 전달됩니다"}
          </span>
          <button type="button" className="copy-button subtle" onClick={onCancel} aria-label="보낼 메시지 취소">
            <Icon name="x" size={13} />
            <span>취소</span>
          </button>
        </div>
      </div>
    </div>
  );
}

function TitleEditor({ initial, onDone }: { initial: string; onDone: (value: string | null) => void }) {
  const [value, setValue] = useState(initial);
  const input = useRef<HTMLInputElement>(null);
  const finished = useRef(false);
  useEffect(() => {
    input.current?.focus();
    input.current?.select();
  }, []);
  function finish(save: boolean) {
    if (finished.current) return;
    finished.current = true;
    onDone(save ? value : null);
  }
  return (
    <input
      ref={input}
      className="title-input"
      value={value}
      maxLength={100}
      aria-label="대화 이름"
      onChange={(event) => setValue(event.target.value)}
      onKeyDown={(event) => {
        if (event.key === "Enter") finish(true);
        else if (event.key === "Escape") {
          event.stopPropagation();
          finish(false);
        }
      }}
      onBlur={() => finish(true)}
    />
  );
}

interface BlockProps {
  taskId: string;
  block: Block;
  active: boolean;
  waiting: boolean;
  redoUser: UserRedo | null;
  redoAnswer: AnswerRedo | null;
  onApprove: (id: number, approved: boolean, remember?: Remember) => void;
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
  redoUser,
  redoAnswer,
  onApprove,
  onAnswer,
  onPreview,
  onPreviewPath,
  onPreviewAttachment,
  onOpenScreen,
}: BlockProps) {
  switch (block.kind) {
    case "user":
      return (
        <UserTurn
          taskId={taskId}
          text={block.text}
          attachments={block.attachments}
          steered={block.steered}
          redo={redoUser}
          onPreview={onPreviewAttachment}
        />
      );
    case "text":
      return (
        <div className="assistant-text">
          <Markdown text={block.text} />
          <div className="answer-actions">
            <CopyButton text={block.text} label="답변 복사" className="copy-button subtle" />
            {redoAnswer && !redoAnswer.confirming && (
              <button type="button" className="copy-button subtle" onClick={redoAnswer.onStart} aria-label="답변 다시 생성">
                <Icon name="refresh" size={14} />
                <span>다시 생성</span>
              </button>
            )}
          </div>
          {redoAnswer?.confirming && (
            <div className="redo-confirm" role="alertdialog" aria-label="다시 생성 확인">
              <p>
                마지막 사용자 메시지부터 다시 실행합니다. 이 답변과 그 사이의 작업 기록이 지워집니다. 이미 바뀐 파일은
                되돌려지지 않고, 지금까지 쓴 비용은 그대로 합산됩니다.
              </p>
              <div className="redo-actions">
                <button type="button" className="secondary compact" onClick={redoAnswer.onCancel}>
                  취소
                </button>
                <button type="button" className="primary compact" disabled={redoAnswer.busy} onClick={redoAnswer.onConfirm}>
                  다시 생성
                </button>
              </div>
            </div>
          )}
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
    case "delegate":
      return <DelegateGroup call={block.call} active={active} waiting={waiting} />;
    case "plan":
      return <PlanSummary steps={block.steps} />;
    case "approval":
      return <ApprovalCard item={block} active={active} onApprove={onApprove} />;
    case "auto":
      return <AutoApprovedLine item={block} />;
    case "question":
      return <QuestionCard item={block} active={active} onAnswer={onAnswer} />;
    case "notice":
      return <p className="notice">{block.text}</p>;
    case "tamper":
      return <TamperCard item={block} active={active} />;
    case "note":
      return (
        <aside className="claude-note" aria-label="Claude의 알림">
          <Icon name="bell" size={16} />
          <div>
            <strong>{block.title}</strong>
            {block.body && <p>{block.body}</p>}
          </div>
        </aside>
      );
    case "files":
      return <ResultFiles taskId={taskId} files={block.files} onPreview={onPreview} />;
    case "result":
      return <ResultLine item={block} />;
  }
}

function TaskMenu({
  remote,
  projects,
  projectId,
  starred,
  onRename,
  onStar,
  onMove,
  onCopy,
  onExport,
  workdir,
  askEveryCommand,
  optionsSummary,
  onOptions,
  canResume,
  canDelete,
  onMakeSchedule,
  onResume,
  onOpenFolder,
  onDelete,
}: {
  /** A paired phone: only the actions it may use are offered. */
  remote: boolean;
  projects: Project[];
  projectId: string | null;
  starred: boolean;
  onRename: () => void;
  onStar: () => void;
  onMove: (id: string | null) => void;
  onCopy: () => void;
  onExport: () => void;
  workdir: string;
  askEveryCommand: boolean;
  optionsSummary: string;
  onOptions: (() => void) | null;
  canResume: boolean;
  canDelete: boolean;
  onMakeSchedule: () => void;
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

  const item = (action: () => void) => () => {
    setOpen(false);
    action();
  };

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
          {!remote && (
            <div className="menu-info">
              <span className="menu-info-label">작업 폴더</span>
              <code>{workdir}</code>
              {askEveryCommand && <span className="menu-info-label">모든 명령을 실행 전에 확인합니다</span>}
              <span className="menu-info-label">옵션</span>
              <span className="menu-info-value">{optionsSummary || "기본 설정을 따릅니다"}</span>
            </div>
          )}
          {onOptions && (
            <button type="button" role="menuitem" onClick={item(onOptions)}>
              <Icon name="sliders" size={16} /> 이 대화의 옵션…
            </button>
          )}
          {!remote && (
            <>
              <button type="button" role="menuitem" onClick={item(onRename)}>
                <Icon name="pencil" size={16} /> 이름 바꾸기
              </button>
              <button type="button" role="menuitem" onClick={item(onStar)}>
                <Icon name="star" size={16} filled={starred} /> {starred ? "즐겨찾기 해제" : "즐겨찾기에 추가"}
              </button>
              <button type="button" role="menuitem" onClick={item(onMakeSchedule)}>
                <Icon name="clock" size={16} /> 예약으로 만들기
              </button>
            </>
          )}
          <button type="button" role="menuitem" onClick={item(onCopy)}>
            <Icon name="copy" size={16} /> 대화 복사
          </button>
          <button type="button" role="menuitem" onClick={item(onExport)}>
            <Icon name="download" size={16} /> 내보내기 (.md)
          </button>
          {!remote && (projects.length > 0 || projectId) && (
            <>
              <p className="menu-heading">프로젝트로 이동</p>
              {projects.map((project) => (
                <button
                  key={project.id}
                  type="button"
                  role="menuitemradio"
                  aria-checked={project.id === projectId}
                  disabled={project.id === projectId}
                  onClick={item(() => onMove(project.id))}
                >
                  <Icon name={project.id === projectId ? "check" : "folder"} size={16} /> {project.name}
                </button>
              ))}
              {projectId && (
                <button type="button" role="menuitem" onClick={item(() => onMove(null))}>
                  <Icon name="x" size={16} /> 프로젝트에서 빼기
                </button>
              )}
            </>
          )}
          {!remote && (
            <>
              <div className="menu-sep" />
              <button type="button" role="menuitem" onClick={item(onOpenFolder)}>
                <Icon name="external" size={16} /> 작업 폴더 열기
              </button>
            </>
          )}
          {canResume && (
            <button type="button" role="menuitem" onClick={item(onResume)}>
              <Icon name="refresh" size={16} /> 이어서 진행
            </button>
          )}
          {canDelete && !remote && (
            <button type="button" role="menuitem" className="danger-item" onClick={item(onDelete)}>
              <Icon name="trash" size={16} /> 삭제
            </button>
          )}
        </div>
      )}
    </div>
  );
}
