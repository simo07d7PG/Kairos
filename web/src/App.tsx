// The new shell: one conversation with Kairos. On a wide screen Kairos's desk (who it is,
// what it is doing) sits left, the conversation in the middle and what needs the owner on
// the right; in between, the desk and the needs share one column; on a phone they become
// two pills that open sheets.

import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { AuthError, api, clearToken, detectSession, forgetDevice, initToken } from "./api";
import { useBlockStrayDrops } from "./Attachments";
import { Composer, type SendMode } from "./Composer";
import { Drawer, type DrawerPage } from "./Drawer";
import { Icon } from "./icons";
import { KeyForm } from "./KeyForm";
import { Mark } from "./Mark";
import { Memory } from "./Memory";
import { NeedsPanel, NowPanel, Presence, Saying, presenceOf } from "./Panels";
import { PreviewPanel } from "./Preview";
import type { PreviewTarget } from "./previewKind";
import { DeviceSheet, PairingPage } from "./RemoteScreens";
import { ScreenViewer } from "./Screens";
import { effectiveTheme, switchShell, toggleTheme, type Theme } from "./shell";
import { KEYS, readStored, writeStored } from "./storage";
import { Thread, type ThreadActions } from "./Thread";
import {
  THREAD_TITLE,
  anchorId,
  appointments,
  currentJob,
  dayLabel,
  doneToday,
  findThread,
  itemTimes,
  lastJob,
  latestResult,
  needsElsewhere,
  needsOf,
  outcomeOf,
  records as recordsOf,
  type Appointment,
  type DoneEntry,
  type Need,
  type QuestionItem,
} from "./conversation";
import { Today } from "./Today";
import { ACTIVE, type Info, type ScheduleView, type TaskSummary } from "./types";
import { useHashCommands, usePresence, useViewportFit, useWebNotifications } from "./useAppBridge";
import { useTask, type TaskState } from "./useTask";
import { approvalTitle } from "./words";
import { displayTitle, formatDateTime } from "./format";

type Layout = "wide" | "medium" | "phone";
type View = "talk" | "today" | "memory";

const WIDE = "(min-width: 1200px)";
const PHONE = "(max-width: 767px)";

function useLayout(): Layout {
  const read = (): Layout => (window.matchMedia(WIDE).matches ? "wide" : window.matchMedia(PHONE).matches ? "phone" : "medium");
  const [layout, setLayout] = useState<Layout>(read);
  useEffect(() => {
    const queries = [window.matchMedia(WIDE), window.matchMedia(PHONE)];
    const onChange = () => setLayout(read());
    for (const query of queries) query.addEventListener("change", onChange);
    return () => {
      for (const query of queries) query.removeEventListener("change", onChange);
    };
  }, []);
  return layout;
}

function loadAcknowledged(): Set<string> {
  try {
    const parsed: unknown = JSON.parse(readStored(KEYS.acknowledged) ?? "[]");
    return new Set(Array.isArray(parsed) ? parsed.filter((item): item is string => typeof item === "string") : []);
  } catch {
    return new Set();
  }
}

/** Boot: the access token on the PC, or pairing on a phone; then the shell. */
export function App() {
  const [token, setToken] = useState<string | null>(() => initToken());
  const [boot, setBoot] = useState<"loading" | "pc" | "remote" | "pair" | "gate">(() => (token ? "pc" : "loading"));
  const remote = boot === "remote";
  useEffect(() => {
    if (boot !== "loading") return;
    void detectSession().then((session) => setBoot(session?.paired ? "remote" : session ? "pair" : "gate"));
  }, [boot]);
  const onAuthError = useCallback(() => {
    if (remote) {
      forgetDevice();
      setBoot("pair");
      return;
    }
    clearToken();
    setToken(null);
  }, [remote]);

  if (boot === "loading") {
    return (
      <main className="k-gate" aria-busy="true">
        <Mark size={56} />
        <p>연결하는 중…</p>
      </main>
    );
  }
  if (boot === "pair") return <PairingPage onPaired={() => setBoot("remote")} />;
  if (!token && !remote) {
    return (
      <main className="k-gate">
        <Mark size={56} />
        <h1>Kairos</h1>
        <p>이 화면을 열려면 접근 토큰이 필요해요. PC에서 Kairos를 열거나, `kairos serve`가 알려 준 링크로 다시 열어 주세요.</p>
      </main>
    );
  }
  return <Shell remote={remote} onAuthError={onAuthError} onSignedOut={() => setBoot("pair")} />;
}

function Shell({ remote, onAuthError, onSignedOut }: { remote: boolean; onAuthError: () => void; onSignedOut: () => void }) {
  const layout = useLayout();
  useBlockStrayDrops();
  useViewportFit();

  const [info, setInfo] = useState<Info | null>(null);
  const [tasks, setTasks] = useState<TaskSummary[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [offline, setOffline] = useState(false);
  const [cachedThread, setCachedThread] = useState<string | null>(() => readStored(KEYS.thread));
  const [recordId, setRecordId] = useState<string | null>(null);
  const [view, setView] = useState<View>("talk");
  const [acknowledged, setAcknowledged] = useState<Set<string>>(loadAcknowledged);
  const [reply, setReply] = useState<{ taskId: string; id: number } | null>(null);
  const [plain, setPlain] = useState<string | null>(null);
  const [focusSignal, setFocusSignal] = useState(0);
  const [jump, setJump] = useState<{ anchor: string; nonce: number } | null>(null);
  const [jumpTask, setJumpTask] = useState<string | null>(null);
  const [sheet, setSheet] = useState<"now" | "needs" | null>(null);
  const [drawer, setDrawer] = useState<DrawerPage | null>(null);
  const [device, setDevice] = useState(false);
  const [preview, setPreview] = useState<{ taskId: string; target: PreviewTarget } | null>(null);
  const [viewer, setViewer] = useState<{ taskId: string; files: string[]; start: string } | null>(null);
  const [sendError, setSendError] = useState<string | null>(null);
  const [schedules, setSchedules] = useState<ScheduleView[] | null>(null);
  const [schedulesError, setSchedulesError] = useState<string | null>(null);
  const [theme, setTheme] = useState<Theme>(effectiveTheme);

  const refresh = useCallback(async () => {
    try {
      const [nextInfo, nextTasks] = await Promise.all([api.info(), api.tasks()]);
      setInfo(nextInfo);
      setTasks(nextTasks);
      setOffline(false);
      setLoaded(true);
    } catch (error) {
      if (error instanceof AuthError) onAuthError();
      else setOffline(true);
    }
  }, [onAuthError]);

  useEffect(() => {
    void refresh();
    const timer = setInterval(() => void refresh(), 3000);
    const onVisible = () => document.visibilityState === "visible" && void refresh();
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      clearInterval(timer);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [refresh]);

  // 약속 come from the schedules; a paired phone may not read them.
  const loadSchedules = useCallback(async () => {
    try {
      setSchedules(await api.schedules());
      setSchedulesError(null);
    } catch (error) {
      if (error instanceof AuthError) onAuthError();
      else setSchedulesError("약속을 불러오지 못했어요.");
    }
  }, [onAuthError]);
  useEffect(() => {
    void loadSchedules();
    const timer = setInterval(() => void loadSchedules(), 30_000);
    return () => clearInterval(timer);
  }, [loadSchedules]);

  const threadId = loaded ? findThread(tasks, cachedThread) : null;
  const thread = useTask(threadId, onAuthError);
  const record = useTask(recordId, onAuthError);
  const openId = recordId ?? threadId;
  const open: TaskState = recordId ? record : thread;

  // A 기록 that no longer exists closes, and the thread itself is never shown as one
  // (a toast can name it before the task list has loaded).
  useEffect(() => {
    if (!loaded || !recordId) return;
    if (recordId === threadId || !tasks.some((task) => task.id === recordId)) setRecordId(null);
  }, [loaded, tasks, recordId, threadId]);

  const now = Date.now();
  const threadItems = thread.timeline.items;
  const threadActive = thread.summary ? ACTIVE.has(thread.summary.status) : false;
  const threadTimes = useMemo(
    () => itemTimes(threadItems.length, thread.stamps, thread.summary ? Date.parse(thread.summary.created_at) || 0 : 0, Date.now()),
    [threadItems.length, thread.stamps, thread.summary],
  );
  const recordTimes = useMemo(
    () => itemTimes(record.timeline.items.length, record.stamps, record.summary ? Date.parse(record.summary.created_at) || 0 : 0, Date.now()),
    [record.timeline.items.length, record.stamps, record.summary],
  );

  const needs: Need[] = useMemo(() => {
    const list: Need[] = [];
    const describe = (item: Parameters<typeof approvalTitle>[0]) => approvalTitle(item);
    if (threadId && thread.summary) list.push(...needsOf(threadId, threadItems, threadActive, threadTimes, acknowledged, describe));
    if (recordId && record.summary) {
      const active = ACTIVE.has(record.summary.status);
      list.push(...needsOf(recordId, record.timeline.items, active, recordTimes, acknowledged, describe).filter((need) => need.kind !== "review"));
    }
    const shown = new Set(list.map((need) => need.taskId));
    list.push(...needsElsewhere(tasks, threadId).filter((need) => !shown.has(need.taskId)));
    return list;
  }, [threadId, thread.summary, threadItems, threadActive, threadTimes, acknowledged, recordId, record.summary, record.timeline.items, recordTimes, tasks]);

  const job = useMemo(
    () => (thread.summary && threadActive ? currentJob(thread.summary, threadItems, thread.plan, thread.stamps) : null),
    [thread.summary, threadActive, threadItems, thread.plan, thread.stamps],
  );
  const others = useMemo(() => tasks.filter((task) => task.id !== threadId && ACTIVE.has(task.status)), [tasks, threadId]);
  const last = useMemo(() => {
    const result = latestResult(threadItems);
    if (!result || (result.item.status === "completed" && !result.item.report)) return null;
    return outcomeOf(result.item.status);
  }, [threadItems]);
  const presence = presenceOf({
    loading: !loaded && !offline,
    offline,
    hasKey: info?.api_key ?? true,
    job,
    others,
    needs: needs.length,
    last,
    hasThread: threadId !== null,
  });

  const records = useMemo(() => recordsOf(tasks, threadId), [tasks, threadId]);
  const done: DoneEntry[] = useMemo(
    () => doneToday(threadId, thread.summary ? { summary: thread.summary, items: threadItems, times: threadTimes } : null, tasks),
    [threadId, thread.summary, threadItems, threadTimes, tasks],
  );
  const ahead: Appointment[] | null = useMemo(() => (schedules ? appointments(schedules) : null), [schedules]);
  const upcoming = useMemo(
    () => (schedules ?? []).filter((schedule) => schedule.enabled && schedule.pending).map((schedule) => ({ name: schedule.name, pending: true })),
    [schedules],
  );

  // The question the composer answers: the one the owner chose, else the latest pending one.
  const openActive = open.summary ? ACTIVE.has(open.summary.status) : false;
  const pendingQuestions = useMemo(
    () => open.timeline.items.filter((item): item is QuestionItem => item.kind === "question" && !item.answered && openActive),
    [open.timeline.items, openActive],
  );
  const chosen = reply && reply.taskId === openId ? pendingQuestions.find((item) => item.id === reply.id) : undefined;
  const latestQuestion = pendingQuestions[pendingQuestions.length - 1];
  const replyQuestion = chosen ?? (latestQuestion && plain !== `${openId}:${latestQuestion.id}` ? latestQuestion : undefined);

  useEffect(() => {
    document.title = needs.length > 0 ? `● 확인 ${needs.length} - Kairos` : "Kairos";
  }, [needs.length]);

  usePresence(!remote && !!info, openId);
  useWebNotifications(!remote && info?.app.host === "browser", (id) => void refresh().then(() => openTask(id)));

  const fail = useCallback(
    (error: unknown) => {
      if (error instanceof AuthError) onAuthError();
      else setSendError(error instanceof Error ? error.message : String(error));
    },
    [onAuthError],
  );

  const openTask = useCallback(
    (id: string) => {
      setView("talk");
      setSheet(null);
      setDrawer(null);
      setRecordId(id === threadId ? null : id);
    },
    [threadId],
  );

  useHashCommands((command) => {
    if (command.kind === "new") {
      setRecordId(null);
      setView("talk");
      setFocusSignal((value) => value + 1);
      return;
    }
    if (command.id.startsWith("~")) {
      setView("today");
      return;
    }
    void refresh().then(() => openTask(command.id));
  });

  // Opening another conversation from the needs index: once it loads, go to its first card.
  useEffect(() => {
    if (!jumpTask || recordId !== jumpTask || !record.summary) return;
    const active = ACTIVE.has(record.summary.status);
    const pending = record.timeline.items.findIndex(
      (item) => (item.kind === "approval" && item.approved === null && active) || (item.kind === "question" && !item.answered && active),
    );
    setJumpTask(null);
    if (pending >= 0) setJump({ anchor: anchorId(jumpTask, pending), nonce: Date.now() });
  }, [jumpTask, recordId, record.summary, record.timeline.items]);

  function jumpTo(need: Need) {
    setSheet(null);
    setView("talk");
    setRecordId(need.taskId === threadId ? null : need.taskId);
    if (need.anchor) setJump({ anchor: need.anchor, nonce: Date.now() });
    else setJumpTask(need.taskId);
    if (need.kind === "question") {
      const [, id] = need.key.split(":q");
      if (id) setReply({ taskId: need.taskId, id: Number(id) });
    }
  }

  function showJob() {
    setSheet(null);
    setView("talk");
    setRecordId(null);
    setJump({ anchor: "k-live", nonce: Date.now() });
  }

  async function send(text: string, uploads: string[], mode: SendMode): Promise<boolean> {
    setSendError(null);
    if (!loaded) {
      // Until the task list is in, a send could start a second thread.
      setSendError("아직 불러오는 중이에요. 잠시 뒤에 다시 보내 주세요.");
      return false;
    }
    try {
      if (mode === "answer" && replyQuestion && openId) {
        await api.answer(openId, replyQuestion.id, text);
        setReply(null);
      } else if (openId) {
        await api.sendMessage(openId, text, uploads);
      } else {
        const task = await api.start(text, "", false, uploads, null, null);
        writeStored(KEYS.thread, task.id);
        setCachedThread(task.id);
        // A paired phone may not rename; the id kept above still finds it on this device.
        await api.update(task.id, { title: THREAD_TITLE }).catch(() => undefined);
        await refresh();
      }
      setView("talk");
      return true;
    } catch (error) {
      fail(error);
      return false;
    }
  }

  const run = (action: () => Promise<unknown>) => {
    setSendError(null);
    action().catch(fail);
  };

  const actions: ThreadActions = {
    approve: (taskId, id, approved, remember) => run(() => api.approve(taskId, id, approved, remember ?? null)),
    reply: (taskId, question) => {
      setReply({ taskId, id: question.id });
      setPlain(null);
      setFocusSignal((value) => value + 1);
    },
    skip: (taskId, id) => run(() => api.answer(taskId, id, "")),
    resume: (taskId) => run(() => api.resume(taskId)),
    cancelQueued: (taskId, id) => run(() => api.cancelQueued(taskId, id)),
    acknowledge: (key) =>
      setAcknowledged((current) => {
        const next = new Set(current);
        next.add(key);
        writeStored(KEYS.acknowledged, JSON.stringify([...next].slice(-200)));
        return next;
      }),
    preview: (taskId, target) => setPreview({ taskId, target }),
    openScreen: (taskId, file, files) => setViewer({ taskId, files, start: file }),
  };

  const stop = (taskId: string) => run(() => api.stop(taskId));
  const onTheme = () => setTheme(toggleTheme());
  const openDrawer = (page: DrawerPage) => {
    setSheet(null);
    setDrawer(page);
  };

  const recordSummary = recordId ? tasks.find((task) => task.id === recordId) ?? record.summary : null;
  const recordHeader = recordSummary ? (
    <div className="k-record-bar">
      <div>
        <p className="k-label">기록</p>
        <p className="k-record-bar-title">{displayTitle(recordSummary)}</p>
        <p className="k-meta num">{formatDateTime(recordSummary.created_at)}</p>
      </div>
      <button type="button" className="k-btn is-small" onClick={() => setRecordId(null)}>
        <Icon name="arrowLeft" size={14} />
        대화로 돌아가기
      </button>
    </div>
  ) : null;

  const talk = openId ? (
    <Thread
      key={openId}
      taskId={openId}
      state={open}
      dataDir={info?.data_dir ?? null}
      remote={remote}
      acknowledged={acknowledged}
      actions={actions}
      replying={replyQuestion?.id ?? null}
      focus={jump}
      onFocused={() => setJump(null)}
      header={recordHeader}
    />
  ) : (
    <Hello info={info} remote={remote} loaded={loaded} records={records.length} onRecords={() => openDrawer("records")} onChanged={() => void refresh()} />
  );

  const needsPanel = <NeedsPanel needs={needs} onJump={jumpTo} />;
  const nowPanel = (
    <NowPanel
      threadId={threadId}
      job={job}
      last={threadId && thread.summary && !threadActive ? lastJob(threadId, thread.summary, threadItems) : null}
      others={others}
      queued={thread.queued.length}
      upcoming={upcoming}
      onStop={stop}
      onShow={showJob}
      onShowLast={(anchor) => {
        setSheet(null);
        setView("talk");
        setRecordId(null);
        setJump({ anchor, nonce: Date.now() });
      }}
      onOpenTask={openTask}
      onPreview={(taskId, target) => setPreview({ taskId, target })}
    />
  );
  const glance = (
    <button type="button" className="k-glance" onClick={() => setView("today")}>
      오늘 한 일 <span className="num">{done.length}</span> · 약속 <span className="num">{(ahead ?? []).filter((item) => item.today).length}</span>
      <Icon name="chevron" size={14} />
    </button>
  );
  const themeButton = (
    <button type="button" className="k-icon-btn" onClick={onTheme} aria-label={theme === "dark" ? "밝은 화면으로" : "어두운 화면으로"} title={theme === "dark" ? "밝은 화면으로" : "어두운 화면으로"}>
      <Icon name={theme === "dark" ? "sun" : "moon"} size={19} />
    </button>
  );
  const drawerButton = (
    <button type="button" className="k-icon-btn" onClick={() => openDrawer("permissions")} aria-label="서랍 열기" title="서랍: 권한, 연결, 고급">
      <Icon name="drawer" size={19} />
    </button>
  );
  const tabs = (
    <nav className={layout === "phone" ? "k-tabbar" : "k-tabs"} role="tablist" aria-label="보기">
      {(
        [
          ["talk", "대화", "talk"],
          ["today", "오늘", "today"],
          ["memory", "기억", "bookmark"],
        ] as const
      ).map(([id, label, icon]) => (
        <button key={id} type="button" role="tab" aria-selected={view === id} onClick={() => setView(id)}>
          {layout === "phone" && <Icon name={icon} size={22} />}
          <span>{label}</span>
          {id === "talk" && needs.length > 0 && view !== "talk" && <i className="k-tab-dot" aria-label={`확인 ${needs.length}개`} />}
        </button>
      ))}
    </nav>
  );

  const composer = (
    <Composer
      info={info}
      reply={replyQuestion ? { question: replyQuestion.question } : null}
      onPlainMessage={() => {
        if (replyQuestion && openId) setPlain(`${openId}:${replyQuestion.id}`);
        setReply(null);
      }}
      waitingApproval={open.summary?.status === "waiting_approval"}
      placeholder={recordId ? "이 기록에 이어서 말하기" : "Kairos에게 말하기"}
      focusSignal={focusSignal}
      error={sendError}
      onSend={send}
    />
  );

  const progressPct = job?.progress && job.progress.total > 0 ? Math.round((job.progress.finished / job.progress.total) * 100) : null;

  return (
    <div className={`k-app is-${layout}`}>
      {layout === "phone" && (
        <header className="k-phead">
          <Presence presence={presence} compact />
          <button type="button" className={`k-pill ${job ? (job.waiting ? "is-waiting" : "is-working") : ""}`} onClick={() => setSheet("now")} aria-label="지금 하는 일 보기">
            {job ? (
              progressPct !== null ? (
                <svg className="k-ring" viewBox="0 0 32 32" aria-hidden="true">
                  <circle className="t" cx="16" cy="16" r="13" />
                  <circle className="v" cx="16" cy="16" r="13" pathLength={100} strokeDasharray={`${progressPct} 100`} />
                </svg>
              ) : (
                <span className="k-pulse" aria-hidden="true" />
              )
            ) : (
              <Icon name="clock" size={17} />
            )}
            <b className="num">
              {job ? (job.waiting === "approval" ? "허락 대기" : job.waiting === "question" ? "답 대기" : progressPct !== null ? `${progressPct}%` : "일하는 중") : "지금"}
            </b>
          </button>
          <button
            type="button"
            className={`k-pill is-ask ${needs.length === 0 ? "is-calm" : ""}`}
            onClick={() => setSheet("needs")}
            aria-label={needs.length > 0 ? `확인이 필요해요 ${needs.length}개` : "확인할 게 없어요"}
          >
            {needs.length > 0 ? <b className="k-count num">{needs.length}</b> : <Icon name="check" size={17} />}
            <span>확인</span>
          </button>
          {drawerButton}
        </header>
      )}

      {layout !== "phone" && (
        <aside className="k-side" aria-label="Kairos">
          <Presence presence={presence} />
          <Saying presence={presence} />
          {layout === "medium" && needsPanel}
          {nowPanel}
          <div className="k-side-foot">
            {glance}
            {themeButton}
          </div>
        </aside>
      )}

      <main className="k-center">
        <div className="k-sheet">
          {layout !== "phone" && (
            <header className="k-sheet-head">
              {tabs}
              <p className="k-date num">{dayLabel(now)}</p>
              {drawerButton}
            </header>
          )}
          <div className="k-view" key={view}>
            {view === "talk" && talk}
            {view === "today" && (
              <Today
                done={done}
                appointments={ahead}
                appointmentsError={schedulesError}
                job={job}
                needs={needs.length}
                onOpen={(entry) => {
                  if (entry.anchor) {
                    setView("talk");
                    setRecordId(entry.taskId === threadId ? null : entry.taskId);
                    setJump({ anchor: entry.anchor, nonce: Date.now() });
                  } else openTask(entry.taskId);
                }}
                onShowJob={showJob}
              />
            )}
            {view === "memory" && <Memory info={info} onAuthError={onAuthError} onEdit={(what) => openDrawer(remote ? "advanced" : what)} />}
          </div>
          {composer}
          {layout === "phone" && tabs}
        </div>
      </main>

      {layout === "wide" && <aside className="k-right">{needsPanel}</aside>}

      {layout === "phone" && sheet && (
        <BottomSheet label={sheet === "now" ? "지금 하는 일" : "확인이 필요해요"} onClose={() => setSheet(null)}>
          {sheet === "now" ? (
            <>
              <Saying presence={presence} />
              {nowPanel}
              <div className="k-side-foot">
                {glance}
                {themeButton}
              </div>
            </>
          ) : (
            needsPanel
          )}
        </BottomSheet>
      )}

      {drawer && (
        <Drawer
          info={info}
          remote={remote}
          records={records}
          initial={drawer}
          onClose={() => setDrawer(null)}
          onChanged={() => void refresh()}
          onAuthError={onAuthError}
          onOpenRecord={openTask}
          onClassic={() => switchShell("classic")}
          onDevice={() => {
            setDrawer(null);
            setDevice(true);
          }}
        />
      )}
      {device && remote && (
        <DeviceSheet
          onClose={() => setDevice(false)}
          onSignedOut={() => {
            setDevice(false);
            onSignedOut();
          }}
        />
      )}
      {preview && (
        <div className="k-preview">
          <PreviewPanel taskId={preview.taskId} target={preview.target} onClose={() => setPreview(null)} />
        </div>
      )}
      {viewer && <ScreenViewer taskId={viewer.taskId} files={viewer.files} start={viewer.start} onClose={() => setViewer(null)} />}
    </div>
  );
}

function BottomSheet({ label, onClose, children }: { label: string; onClose: () => void; children: ReactNode }) {
  const panel = useRef<HTMLDivElement>(null);
  useEffect(() => {
    function onKey(event: KeyboardEvent) {
      if (event.key === "Escape") onClose();
    }
    window.addEventListener("keydown", onKey);
    panel.current?.focus();
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);
  return (
    <div className="k-scrim is-on is-sheet" onMouseDown={(event) => event.target === event.currentTarget && onClose()}>
      <div className="k-bottom" role="dialog" aria-modal="true" aria-label={label} ref={panel} tabIndex={-1}>
        <button type="button" className="k-grab" onClick={onClose} aria-label="닫기" />
        {children}
      </div>
    </div>
  );
}

function Hello({
  info,
  remote,
  loaded,
  records,
  onRecords,
  onChanged,
}: {
  info: Info | null;
  remote: boolean;
  loaded: boolean;
  records: number;
  onRecords: () => void;
  onChanged: () => void;
}) {
  if (!loaded) {
    return (
      <div className="k-thread is-loading" aria-busy="true">
        <p className="k-quiet">불러오는 중…</p>
      </div>
    );
  }
  const noKey = info !== null && !info.api_key;
  return (
    <div className="k-thread-wrap">
      <div className="k-thread">
        <div className="k-thread-col is-hello">
          <article className="k-turn">
            <Mark size={32} className="k-turn-mark" />
            <div className="k-turn-body">
              <p className="k-by">Kairos</p>
              <div className="k-say">
                <p>안녕하세요, Kairos예요. 맡기실 일이나 궁금한 걸 아래에 적어 주세요. 파일은 끌어다 놓으시면 돼요.</p>
              </div>
              {noKey && (
                <div className="k-ask is-open k-key">
                  <p className="k-kind">
                    <Icon name="key" size={16} />
                    먼저 필요한 것
                  </p>
                  {remote ? (
                    <p className="k-ask-text">일을 시작하려면 PC에서 Claude API 키를 넣어 주세요. 휴대폰에서는 키를 다루지 않아요.</p>
                  ) : (
                    <>
                      <p className="k-ask-text">
                        일을 시작하려면 Claude API 키가 필요해요.{info?.can_save_key ? " 키는 이 PC의 자격 증명 관리자에만 저장돼요." : ""}
                      </p>
                      {info && <KeyForm info={info} onChanged={onChanged} />}
                    </>
                  )}
                </div>
              )}
              {records > 0 && (
                <p className="k-quiet">
                  예전 대화 {records}개는 서랍의 기록에 있어요.{" "}
                  <button type="button" className="k-link" onClick={onRecords}>
                    기록 열기
                  </button>
                </p>
              )}
            </div>
          </article>
        </div>
      </div>
    </div>
  );
}

