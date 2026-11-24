// 할 일 (backlog) and 예약 (schedules): the two places where Kairos's own work is listed.

import { useCallback, useEffect, useId, useRef, useState, type FormEvent } from "react";
import { ApiError, AuthError, api, isRemote } from "./api";
import { OptionsForm } from "./ConversationOptions";
import { Icon } from "./icons";
import { ITEM_STATUS_LABEL, SOURCE_LABEL, describeSchedule, whenText } from "./proactiveFormat";
import type { BacklogItem, Info, Project, ProactiveStatus, RuleBody, ScheduleView, TaskOptions } from "./types";

/** Reloads `load` every few seconds while the panel is open. */
function usePolling(load: () => Promise<void>, seconds: number) {
  const latest = useRef(load);
  latest.current = load;
  useEffect(() => {
    void latest.current();
    const timer = window.setInterval(() => void latest.current(), seconds * 1000);
    return () => window.clearInterval(timer);
  }, [seconds]);
}

function messageOf(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

function BriefingOffer({ status, onChanged, onAuthError }: { status: ProactiveStatus | null; onChanged: () => void; onAuthError: () => void }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  if (!status || status.briefing_offer !== "" || status.briefing_schedule) return null;
  async function answer(accept: boolean) {
    setBusy(true);
    setError(null);
    try {
      await api.briefingOffer(accept);
      onChanged();
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
      else setError(messageOf(err));
    } finally {
      setBusy(false);
    }
  }
  return (
    <aside className="offer-card" aria-label="하루 시작 브리핑 제안">
      <Icon name="spark" size={18} />
      <div className="offer-body">
        <strong>하루 시작 브리핑을 받아 볼까요?</strong>
        <p>
          매일 아침 8:30에 열린 할 일, 어제의 결과, 오늘 해 볼 만한 일을 짧게 정리해 새 대화로 남깁니다. 작은 모델로 실행해서 하루 한 번에 보통 몇 원 정도 듭니다. 지금은
          꺼져 있고, 켜기를 누르면 예약이 하나 만들어집니다(시간은 나중에 바꿀 수 있습니다).
        </p>
        {error && <p className="field-error">{error}</p>}
        <div className="button-row">
          <button type="button" className="primary compact-button" disabled={busy} onClick={() => void answer(true)}>
            켜기
          </button>
          <button type="button" className="secondary compact" disabled={busy} onClick={() => void answer(false)}>
            필요 없어요
          </button>
        </div>
      </div>
    </aside>
  );
}

// ---------------------------------------------------------------- 할 일

interface BacklogProps {
  onOpenTask: (id: string) => void;
  onAuthError: () => void;
  onChanged: () => void;
}

export function BacklogPanel({ onOpenTask, onAuthError, onChanged }: BacklogProps) {
  const remote = isRemote();
  const [items, setItems] = useState<BacklogItem[] | null>(null);
  const [status, setStatus] = useState<ProactiveStatus | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [title, setTitle] = useState("");
  const [adding, setAdding] = useState(false);
  const [editing, setEditing] = useState<string | null>(null);

  const load = useCallback(async () => {
    try {
      // A paired phone reads the list; the heartbeat's own status is the PC's.
      const [list, state] = await Promise.all([api.backlog(), remote ? Promise.resolve(null) : api.proactive()]);
      setItems(list);
      setStatus(state);
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
      else setError(messageOf(err));
    }
  }, [onAuthError, remote]);
  usePolling(load, 4);

  async function act(work: () => Promise<unknown>) {
    setError(null);
    try {
      await work();
      await load();
      onChanged();
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
      else setError(messageOf(err));
    }
  }

  async function add(event: FormEvent) {
    event.preventDefault();
    if (!title.trim() || adding) return;
    setAdding(true);
    await act(() => api.createBacklog({ title }));
    setTitle("");
    setAdding(false);
  }

  if (!items) {
    return (
      <div className="panel-page" aria-busy="true">
        <p className="hint pad">{error ?? "불러오는 중…"}</p>
      </div>
    );
  }
  const visibleOpen = items.filter((item) => item.status === "todo" || item.status === "in_progress");
  const cards = items.filter((item) => item.status === "suggested" && item.kind !== "task");
  const suggestions = items.filter((item) => item.status === "suggested" && item.kind === "task");
  const closed = items.filter((item) => item.status === "done" || item.status === "dismissed").reverse();

  function move(item: BacklogItem, direction: -1 | 1) {
    const at = visibleOpen.findIndex((entry) => entry.id === item.id);
    const target = at + direction;
    if (target < 0 || target >= visibleOpen.length) return;
    // Up: before the previous one. Down: before the one after the next (or last).
    const before = direction === -1 ? visibleOpen[target]?.id ?? null : visibleOpen[target + 1]?.id ?? null;
    void act(() => api.moveBacklog(item.id, before));
  }

  async function start(item: BacklogItem) {
    setError(null);
    try {
      const task = await api.startBacklog(item.id);
      onChanged();
      onOpenTask(task.id);
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
      else setError(messageOf(err));
    }
  }

  return (
    <div className="panel-page">
      <header className="page-head">
        <h1>할 일</h1>
        <span className="meta">열린 항목 {visibleOpen.length}개</span>
      </header>
      <p className="hint page-note">
        내가 적은 일, Claude가 일을 마치고 제안한 일, 주기적인 점검이 찾은 일이 모입니다. <strong>제안</strong>은 내가 누르기 전에는 아무것도 시작하지 않습니다.
      </p>
      {error && (
        <p className="banner bad" role="alert">
          {error}
        </p>
      )}
      <BriefingOffer status={status} onChanged={() => void load()} onAuthError={onAuthError} />

      {!remote && (
        <form className="add-row" onSubmit={(event) => void add(event)}>
          <input
            value={title}
            maxLength={120}
            onChange={(event) => setTitle(event.target.value)}
            placeholder="할 일을 적고 Enter"
            aria-label="새 할 일"
          />
          <button type="submit" className="secondary compact" disabled={!title.trim() || adding}>
            <Icon name="plus" size={15} /> 추가
          </button>
        </form>
      )}

      {cards.length > 0 && (
        <section aria-label="Kairos의 질문과 알림" className="item-section">
          <h2>Kairos가 물어보거나 알립니다</h2>
          <ul className="item-list">
            {cards.map((item) => (
              <li key={item.id}>
                <MessageCard item={item} onAnswer={(text) => act(() => api.answerBacklog(item.id, text))} onDismiss={() => void act(() => api.updateBacklog(item.id, { status: item.kind === "note" ? "done" : "dismissed" }))} />
              </li>
            ))}
          </ul>
        </section>
      )}

      {suggestions.length > 0 && (
        <section aria-label="제안" className="item-section">
          <h2>
            제안 <span className="count-pill">{suggestions.length}</span>
          </h2>
          <ul className="item-list">
            {suggestions.map((item) => (
              <li key={item.id} className="item suggestion">
                <div className="item-main">
                  <p className="item-title">{item.title}</p>
                  {item.detail && item.detail !== item.title && <p className="item-detail">{item.detail}</p>}
                  <p className="item-meta">
                    <span className="chip active">{SOURCE_LABEL[item.source]}</span>
                    {item.task_id && (
                      <button type="button" className="link" onClick={() => onOpenTask(item.task_id as string)}>
                        온 대화 열기
                      </button>
                    )}
                  </p>
                </div>
                <div className="item-actions">
                  {!remote && (
                    <>
                      <button type="button" className="primary compact-button" onClick={() => void start(item)}>
                        시작
                      </button>
                      <button type="button" className="secondary compact" onClick={() => void act(() => api.updateBacklog(item.id, { status: "todo" }))}>
                        할 일로
                      </button>
                    </>
                  )}
                  <button type="button" className="secondary compact" onClick={() => void act(() => api.updateBacklog(item.id, { status: "dismissed" }))}>
                    무시
                  </button>
                </div>
              </li>
            ))}
          </ul>
        </section>
      )}

      <section aria-label="할 일 목록" className="item-section">
        <h2>할 일</h2>
        {visibleOpen.length === 0 ? (
          <p className="empty">열린 할 일이 없습니다. 위에서 적거나, 대화에서 Claude가 제안한 일을 받아 두세요.</p>
        ) : (
          <ul className="item-list">
            {visibleOpen.map((item, index) => (
              <li key={item.id} className={`item ${item.status === "in_progress" ? "running" : ""}`}>
                {editing === item.id ? (
                  <ItemEditor
                    item={item}
                    onCancel={() => setEditing(null)}
                    onSave={async (patch) => {
                      await act(() => api.updateBacklog(item.id, patch));
                      setEditing(null);
                    }}
                  />
                ) : (
                  <>
                    {!remote && <div className="reorder">
                      <button type="button" className="icon-button" aria-label={`${item.title} 위로`} title="위로" disabled={index === 0} onClick={() => move(item, -1)}>
                        <Icon name="arrowDown" size={14} />
                      </button>
                      <button type="button" className="icon-button" aria-label={`${item.title} 아래로`} title="아래로" disabled={index === visibleOpen.length - 1} onClick={() => move(item, 1)}>
                        <Icon name="arrowDown" size={14} />
                      </button>
                    </div>}
                    <div className="item-main">
                      <p className="item-title">{item.title}</p>
                      {item.detail && <p className="item-detail">{item.detail}</p>}
                      <p className="item-meta">
                        <span className={`chip ${item.status === "in_progress" ? "active" : ""}`}>{ITEM_STATUS_LABEL[item.status]}</span>
                        <span className="muted-text">{SOURCE_LABEL[item.source]}</span>
                        {item.task_id && (
                          <button type="button" className="link" onClick={() => onOpenTask(item.task_id as string)}>
                            대화 열기
                          </button>
                        )}
                      </p>
                    </div>
                    <div className="item-actions">
                      {item.status === "todo" && !remote && (
                        <button type="button" className="primary compact-button" onClick={() => void start(item)}>
                          시작
                        </button>
                      )}
                      <button type="button" className="secondary compact" onClick={() => void act(() => api.updateBacklog(item.id, { status: "done" }))}>
                        완료
                      </button>
                      {!remote && (
                        <button type="button" className="icon-button" aria-label={`${item.title} 편집`} title="편집" onClick={() => setEditing(item.id)}>
                          <Icon name="pencil" size={15} />
                        </button>
                      )}
                      <button type="button" className="icon-button" aria-label={`${item.title} 무시`} title="무시" onClick={() => void act(() => api.updateBacklog(item.id, { status: "dismissed" }))}>
                        <Icon name="x" size={15} />
                      </button>
                    </div>
                  </>
                )}
              </li>
            ))}
          </ul>
        )}
      </section>

      {closed.length > 0 && (
        <details className="item-section closed">
          <summary>끝낸 항목과 무시한 항목 ({closed.length})</summary>
          <ul className="item-list">
            {closed.map((item) => (
              <li key={item.id} className="item closed-item">
                <div className="item-main">
                  <p className="item-title">{item.title}</p>
                  <p className="item-meta">
                    <span className="chip">{ITEM_STATUS_LABEL[item.status]}</span>
                    {item.answer && <span className="muted-text">답: {item.answer}</span>}
                  </p>
                </div>
                <div className="item-actions">
                  {item.kind === "task" && !remote && (
                    <button type="button" className="secondary compact" onClick={() => void act(() => api.updateBacklog(item.id, { status: "todo" }))}>
                      되돌리기
                    </button>
                  )}
                  {!remote && (
                    <button type="button" className="icon-button" aria-label={`${item.title} 삭제`} title="삭제" onClick={() => void act(() => api.deleteBacklog(item.id))}>
                      <Icon name="trash" size={15} />
                    </button>
                  )}
                </div>
              </li>
            ))}
          </ul>
          {!remote && <p className="hint">무시한 제안은 기억해 두었다가 같은 제안을 다시 올리지 않습니다.</p>}
        </details>
      )}
    </div>
  );
}

function MessageCard({ item, onAnswer, onDismiss }: { item: BacklogItem; onAnswer: (text: string) => Promise<void>; onDismiss: () => void }) {
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const question = item.kind === "question";
  return (
    <div className={`message-card ${question ? "question" : "note"}`}>
      <Icon name={question ? "info" : "bell"} size={18} />
      <div className="message-body">
        <p className="message-kind">{question ? "질문" : "알림"}</p>
        <p className="message-text">{item.detail || item.title}</p>
        {question ? (
          <form
            className="answer-row"
            onSubmit={(event) => {
              event.preventDefault();
              if (!text.trim() || busy) return;
              setBusy(true);
              void onAnswer(text).finally(() => setBusy(false));
            }}
          >
            <input value={text} onChange={(event) => setText(event.target.value)} placeholder="답을 적으세요" aria-label="질문에 대한 답" />
            <button type="submit" className="primary compact-button" disabled={!text.trim() || busy}>
              답하기
            </button>
            <button type="button" className="secondary compact" onClick={onDismiss}>
              무시
            </button>
          </form>
        ) : (
          <div className="button-row">
            <button type="button" className="secondary compact" onClick={onDismiss}>
              확인했어요
            </button>
          </div>
        )}
      </div>
    </div>
  );
}

function ItemEditor({ item, onSave, onCancel }: { item: BacklogItem; onSave: (patch: { title: string; detail: string }) => Promise<void>; onCancel: () => void }) {
  const [title, setTitle] = useState(item.title);
  const [detail, setDetail] = useState(item.detail);
  return (
    <form
      className="item-editor"
      onSubmit={(event) => {
        event.preventDefault();
        if (title.trim()) void onSave({ title, detail });
      }}
      onKeyDown={(event) => event.key === "Escape" && onCancel()}
    >
      <input value={title} maxLength={120} onChange={(event) => setTitle(event.target.value)} aria-label="제목" autoFocus />
      <textarea value={detail} rows={3} maxLength={1000} onChange={(event) => setDetail(event.target.value)} placeholder="자세한 내용 (선택)" aria-label="자세한 내용" />
      <div className="button-row">
        <button type="submit" className="primary compact-button" disabled={!title.trim()}>
          저장
        </button>
        <button type="button" className="secondary compact" onClick={onCancel}>
          취소
        </button>
      </div>
    </form>
  );
}

// ---------------------------------------------------------------- 예약

export interface ScheduleDraft {
  name: string;
  prompt: string;
  workdir: string;
  projectId: string | null;
  options: TaskOptions;
}

interface SchedulesProps {
  info: Info | null;
  projects: Project[];
  draft: ScheduleDraft | null;
  onDraftUsed: () => void;
  onOpenTask: (id: string) => void;
  onAuthError: () => void;
}

export function SchedulesPanel({ info, projects, draft, onDraftUsed, onOpenTask, onAuthError }: SchedulesProps) {
  const [items, setItems] = useState<ScheduleView[] | null>(null);
  const [status, setStatus] = useState<ProactiveStatus | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [dialog, setDialog] = useState<ScheduleView | ScheduleDraft | "new" | null>(null);
  const handled = useRef<ScheduleDraft | null>(null);

  const load = useCallback(async () => {
    try {
      const [list, state] = await Promise.all([api.schedules(), api.proactive()]);
      setItems(list);
      setStatus(state);
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
      else setError(messageOf(err));
    }
  }, [onAuthError]);
  usePolling(load, 5);

  // "예약으로 만들기" from a conversation opens the dialog with its prompt.
  useEffect(() => {
    if (draft && handled.current !== draft) {
      handled.current = draft;
      setDialog(draft);
      onDraftUsed();
    }
  }, [draft, onDraftUsed]);

  async function act(work: () => Promise<unknown>, done?: string) {
    setError(null);
    setNotice(null);
    try {
      await work();
      if (done) setNotice(done);
      await load();
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
      else setError(messageOf(err));
    }
  }

  async function runNow(item: ScheduleView) {
    setError(null);
    try {
      const task = await api.runSchedule(item.id);
      onOpenTask(task.id);
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
      else setError(messageOf(err));
    }
  }

  return (
    <div className="panel-page">
      <header className="page-head">
        <h1>예약</h1>
        <button type="button" className="primary compact-button push" onClick={() => setDialog("new")}>
          <Icon name="plus" size={15} /> 새 예약
        </button>
      </header>
      <p className="hint page-note">
        정한 시각에 프롬프트를 새 대화로 실행합니다. Kairos가 켜져 있어야 실행됩니다. 창을 닫아도 트레이에서 계속 돌지만, 앱을 완전히 끝냈거나 PC가 꺼져 있거나 절전 중이면
        그 시각의 실행은 일어나지 않습니다. 놓친 실행은 다음에 켤 때 한 번만 실행하도록(기본) 고를 수 있습니다.
      </p>
      {error && (
        <p className="banner bad" role="alert">
          {error}
        </p>
      )}
      {notice && (
        <p className="banner good" role="status">
          {notice}
        </p>
      )}
      <BriefingOffer status={status} onChanged={() => void load()} onAuthError={onAuthError} />

      {!items ? (
        <p className="hint pad">불러오는 중…</p>
      ) : items.length === 0 ? (
        <p className="empty">아직 예약이 없습니다. '새 예약'을 누르거나, 대화 메뉴의 '예약으로 만들기'로 지금 보고 있는 업무를 반복하게 할 수 있습니다.</p>
      ) : (
        <ul className="schedule-list">
          {items.map((item) => (
            <li key={item.id} className={`schedule ${item.enabled ? "" : "paused"}`}>
              <div className="schedule-head">
                <h2>{item.name}</h2>
                {!item.enabled && <span className="chip">일시중지</span>}
                {item.briefing && <span className="chip active">브리핑</span>}
                {item.pending && <span className="chip attention">자리를 기다리는 중</span>}
              </div>
              <p className="schedule-rule">{describeSchedule(item.rule)}</p>
              <dl className="schedule-facts">
                <dt>다음 실행</dt>
                <dd>{item.enabled ? whenText(item.next_run) || "예정 없음 (한 번 실행됨)" : "일시중지 중"}</dd>
                <dt>지난 결과</dt>
                <dd>
                  {item.last_task ? (
                    <>
                      <button type="button" className="link" onClick={() => onOpenTask(item.last_task?.id ?? "")}>
                        {whenText(item.last_fired_at)} 대화 열기
                      </button>
                      <span className="muted-text"> · {item.last_result}</span>
                    </>
                  ) : (
                    <span className={item.last_error ? "bad-text" : "muted-text"}>{item.last_result}</span>
                  )}
                  {item.last_skipped_at && <span className="muted-text"> · 놓친 실행을 건너뜀 ({whenText(item.last_skipped_at)})</span>}
                </dd>
              </dl>
              <div className="schedule-actions">
                <button type="button" className="secondary compact" onClick={() => void runNow(item)}>
                  지금 실행
                </button>
                <button
                  type="button"
                  className="secondary compact"
                  onClick={() => void act(() => api.updateSchedule(item.id, { enabled: !item.enabled }))}
                >
                  {item.enabled ? "일시중지" : "다시 켜기"}
                </button>
                <button type="button" className="secondary compact" onClick={() => setDialog(item)}>
                  편집
                </button>
                <button
                  type="button"
                  className="danger"
                  onClick={() => {
                    if (window.confirm(`'${item.name}' 예약을 삭제할까요? 이미 만들어진 대화는 지워지지 않습니다.`)) void act(() => api.deleteSchedule(item.id));
                  }}
                >
                  삭제
                </button>
              </div>
            </li>
          ))}
        </ul>
      )}

      {dialog && info && (
        <ScheduleDialog
          existing={dialog !== "new" && "id" in dialog ? dialog : null}
          draft={dialog !== "new" && !("id" in dialog) ? dialog : null}
          info={info}
          projects={projects}
          onAuthError={onAuthError}
          onClose={() => setDialog(null)}
          onSaved={() => {
            setDialog(null);
            void load();
          }}
        />
      )}
    </div>
  );
}

type Kind = RuleBody["kind"];

const KIND_LABEL: Record<Kind, string> = { once: "한 번", daily: "매일", weekly: "매주", interval: "간격으로" };
const WEEKDAYS = ["월", "화", "수", "목", "금", "토", "일"];

function localDefaultOnce(): string {
  const next = new Date(Date.now() + 60 * 60 * 1000);
  next.setMinutes(0, 0, 0);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${next.getFullYear()}-${pad(next.getMonth() + 1)}-${pad(next.getDate())}T${pad(next.getHours())}:00`;
}

interface RuleDraft {
  kind: Kind;
  at: string;
  time: string;
  days: number[];
  amount: string;
  unit: "minutes" | "hours";
}

function draftOf(rule: RuleBody | null): RuleDraft {
  const base: RuleDraft = { kind: "daily", at: localDefaultOnce(), time: "09:00", days: [1, 2, 3, 4, 5], amount: "1", unit: "hours" };
  if (!rule) return base;
  switch (rule.kind) {
    case "once":
      return { ...base, kind: "once", at: rule.at };
    case "daily":
      return { ...base, kind: "daily", time: rule.time };
    case "weekly":
      return { ...base, kind: "weekly", time: rule.time, days: rule.days };
    case "interval": {
      const hours = rule.minutes % 60 === 0;
      return { ...base, kind: "interval", amount: String(hours ? rule.minutes / 60 : rule.minutes), unit: hours ? "hours" : "minutes" };
    }
  }
}

function ruleOf(draft: RuleDraft): RuleBody {
  switch (draft.kind) {
    case "once":
      return { kind: "once", at: draft.at };
    case "daily":
      return { kind: "daily", time: draft.time };
    case "weekly":
      return { kind: "weekly", days: draft.days, time: draft.time };
    case "interval": {
      const amount = Number(draft.amount);
      return { kind: "interval", minutes: Math.round(draft.unit === "hours" ? amount * 60 : amount) };
    }
  }
}

/** What is wrong with the rule, before the server says so. */
export function ruleProblem(rule: RuleBody, now = new Date()): string | null {
  switch (rule.kind) {
    case "once": {
      const at = new Date(rule.at);
      if (Number.isNaN(at.getTime())) return "날짜와 시각을 고르세요.";
      return at.getTime() <= now.getTime() ? "이미 지난 시각입니다. 앞으로의 시각을 고르세요." : null;
    }
    case "daily":
      return /^\d{2}:\d{2}$/.test(rule.time) ? null : "시각을 고르세요.";
    case "weekly":
      if (rule.days.length === 0) return "요일을 하나 이상 고르세요.";
      return /^\d{2}:\d{2}$/.test(rule.time) ? null : "시각을 고르세요.";
    case "interval":
      if (!Number.isFinite(rule.minutes) || rule.minutes < 15) return "간격은 15분 이상이어야 합니다.";
      return rule.minutes > 43_200 ? "간격은 30일 이하여야 합니다." : null;
  }
}

interface DialogProps {
  existing: ScheduleView | null;
  draft: ScheduleDraft | null;
  info: Info;
  projects: Project[];
  onSaved: () => void;
  onClose: () => void;
  onAuthError: () => void;
}

function ScheduleDialog({ existing, draft, info, projects, onSaved, onClose, onAuthError }: DialogProps) {
  const uid = useId();
  const [name, setName] = useState(existing?.name ?? draft?.name ?? "");
  const [prompt, setPrompt] = useState(existing?.prompt ?? draft?.prompt ?? "");
  const [rule, setRule] = useState<RuleDraft>(() => draftOf(existing?.rule ?? null));
  const [catchUp, setCatchUp] = useState(existing?.catch_up ?? true);
  const [workdir, setWorkdir] = useState(existing?.workdir ?? draft?.workdir ?? "");
  const [projectId, setProjectId] = useState(existing?.project_id ?? draft?.projectId ?? "");
  const [options, setOptions] = useState<TaskOptions>(existing?.options ?? draft?.options ?? {});
  const [showOptions, setShowOptions] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const form = useRef<HTMLFormElement>(null);

  useEffect(() => {
    function onKey(event: KeyboardEvent) {
      if (event.key === "Escape") {
        event.stopPropagation();
        onClose();
      }
    }
    window.addEventListener("keydown", onKey, true);
    form.current?.querySelector<HTMLInputElement>("input")?.focus();
    return () => window.removeEventListener("keydown", onKey, true);
  }, [onClose]);

  const body = ruleOf(rule);
  const problem = ruleProblem(body);
  const summary = problem ? null : describeSchedule(body);

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (busy) return;
    if (!prompt.trim()) {
      setError("프롬프트를 입력하세요.");
      return;
    }
    if (problem) {
      setError(problem);
      return;
    }
    setBusy(true);
    setError(null);
    const payload = { name, prompt, rule: body, catch_up: catchUp, workdir, project_id: projectId, options };
    try {
      if (existing) await api.updateSchedule(existing.id, payload);
      else await api.createSchedule(payload);
      onSaved();
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
      else setError(err instanceof ApiError ? err.message : messageOf(err));
      setBusy(false);
    }
  }

  async function pickFolder() {
    try {
      const { path } = await api.pickFolder(workdir.trim() || info.default_workdir || null);
      if (path) setWorkdir(path);
    } catch (err) {
      setError(messageOf(err));
    }
  }

  const patchRule = (patch: Partial<RuleDraft>) => setRule((current) => ({ ...current, ...patch }));

  return (
    <div className="overlay" onMouseDown={(event) => event.target === event.currentTarget && onClose()}>
      <form className="dialog schedule-dialog" role="dialog" aria-modal="true" aria-labelledby={`${uid}-title`} ref={form} onSubmit={(event) => void submit(event)}>
        <h2 id={`${uid}-title`}>{existing ? "예약 편집" : "새 예약"}</h2>

        <label className="field">
          <span className="label">이름 (대화 제목이 됩니다)</span>
          <input value={name} maxLength={60} onChange={(event) => setName(event.target.value)} placeholder="예: 아침 메일 정리" />
        </label>

        <label className="field">
          <span className="label">실행할 프롬프트</span>
          <textarea value={prompt} rows={5} onChange={(event) => setPrompt(event.target.value)} placeholder="매번 새 대화로 이 내용을 실행합니다. 그때 처음 읽어도 이해되도록 적으세요." />
        </label>

        <fieldset className="field rule-field">
          <legend className="label">언제 실행할까요</legend>
          <div className="segmented" role="radiogroup" aria-label="반복 방식">
            {(Object.keys(KIND_LABEL) as Kind[]).map((kind) => (
              <button key={kind} type="button" role="radio" aria-checked={rule.kind === kind} className={rule.kind === kind ? "on" : ""} onClick={() => patchRule({ kind })}>
                {KIND_LABEL[kind]}
              </button>
            ))}
          </div>
          {rule.kind === "once" && (
            <label className="inline-field">
              <span>날짜와 시각</span>
              <input type="datetime-local" value={rule.at} onChange={(event) => patchRule({ at: event.target.value })} />
            </label>
          )}
          {(rule.kind === "daily" || rule.kind === "weekly") && (
            <label className="inline-field">
              <span>시각</span>
              <input type="time" value={rule.time} onChange={(event) => patchRule({ time: event.target.value })} />
            </label>
          )}
          {rule.kind === "weekly" && (
            <div className="weekday-row" role="group" aria-label="요일">
              {WEEKDAYS.map((label, index) => {
                const day = index + 1;
                const on = rule.days.includes(day);
                return (
                  <button
                    key={day}
                    type="button"
                    aria-pressed={on}
                    className={`weekday ${on ? "on" : ""}`}
                    onClick={() => patchRule({ days: on ? rule.days.filter((d) => d !== day) : [...rule.days, day] })}
                  >
                    {label}
                  </button>
                );
              })}
            </div>
          )}
          {rule.kind === "interval" && (
            <div className="inline-field">
              <span>간격</span>
              <input inputMode="numeric" className="short" value={rule.amount} aria-label="간격" onChange={(event) => patchRule({ amount: event.target.value })} />
              <select value={rule.unit} aria-label="단위" onChange={(event) => patchRule({ unit: event.target.value as "minutes" | "hours" })}>
                <option value="minutes">분</option>
                <option value="hours">시간</option>
              </select>
              <span className="hint">최소 15분</span>
            </div>
          )}
          <p className={`rule-summary ${problem ? "bad" : ""}`} role="status" aria-live="polite">
            {problem ?? `${summary} 실행합니다`}
          </p>
        </fieldset>

        <label className="switch-row">
          <input type="checkbox" role="switch" checked={catchUp} onChange={(event) => setCatchUp(event.target.checked)} />
          <span className="switch-text">
            <span className="switch-name">놓친 실행을 다음에 켤 때 한 번 실행</span>
            <span className="switch-hint">앱이 꺼져 있거나 PC가 절전 중이어서 놓쳤을 때, 여러 번 밀렸어도 한 번만 실행합니다. 끄면 건너뜁니다.</span>
          </span>
        </label>

        <div className="field">
          <label className="label" htmlFor={`${uid}-folder`}>
            작업 폴더 (선택)
          </label>
          <div className="folder-input">
            <input id={`${uid}-folder`} value={workdir} onChange={(event) => setWorkdir(event.target.value)} placeholder="비워 두면 기본 폴더" spellCheck={false} />
            {info.folder_dialog && (
              <button type="button" className="secondary compact" onClick={() => void pickFolder()}>
                <Icon name="folder" size={15} /> 선택
              </button>
            )}
          </div>
        </div>

        {projects.length > 0 && (
          <label className="field">
            <span className="label">프로젝트 (선택)</span>
            <select value={projectId} onChange={(event) => setProjectId(event.target.value)}>
              <option value="">없음</option>
              {projects.map((project) => (
                <option key={project.id} value={project.id}>
                  {project.name}
                </option>
              ))}
            </select>
          </label>
        )}

        <div className="field">
          <button type="button" className="link" aria-expanded={showOptions} onClick={() => setShowOptions((v) => !v)}>
            {showOptions ? "모델·도구 옵션 접기" : "모델·도구 옵션 (선택)"}
          </button>
          {showOptions && <OptionsForm info={info} value={options} onChange={setOptions} />}
        </div>

        {error && (
          <p className="field-error" role="alert">
            {error}
          </p>
        )}
        <div className="dialog-actions">
          <button type="button" className="secondary" onClick={onClose}>
            취소
          </button>
          <button type="submit" className="primary" disabled={busy}>
            {existing ? "저장" : "예약 만들기"}
          </button>
        </div>
      </form>
    </div>
  );
}
