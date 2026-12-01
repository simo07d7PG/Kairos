// The shell: one thread with Kairos. On a wide or medium screen the day sits in a rail on the
// left (who Kairos is, what it did, what it is doing, what waits on the owner, the promises to
// come) and the conversation fills the rest; on a phone the day is the 오늘 tab of a bottom
// bar. What waits on the owner also shows in a strip above the composer. Everything shown comes
// from the server's thread and state.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AuthError, api, clearToken, initToken } from "./api";
import { useBlockStrayDrops } from "./Attachments";
import { CardHead } from "./Cards";
import { Composer } from "./Composer";
import { DayHead, DayTimeline, Presence, SpendMeter, Tray, presenceOf, type JobHandlers, type PromiseActions } from "./Day";
import { Drawer, type DrawerPage } from "./Drawer";
import { Icon } from "./icons";
import { KeyForm } from "./KeyForm";
import { Mark } from "./Mark";
import { Memory } from "./Memory";
import { PreviewPanel } from "./Preview";
import type { PreviewTarget } from "./previewKind";
import { Record } from "./Record";
import { ScreenViewer } from "./Screens";
import { effectiveTheme, toggleTheme, type Theme } from "./shell";
import { Thread, type ThreadActions } from "./Thread";
import {
  appointments,
  cardAnchor,
  doneToday,
  dueToday,
  jobLines,
  messagesOf,
  needsOf,
  reportAnchor,
  wordAnchor,
  type Appointment,
  type Need,
} from "./threadView";
import type { FollowUpsView, Info, OnboardingView, TaskSummary, Usage } from "./types";
import { useHashCommands, usePresence, useViewportFit, useWebNotifications } from "./useAppBridge";
import { useThread } from "./useThread";
import { approvalTitle } from "./words";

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

/** Boot: the access token from the link, then the shell. */
export function App() {
  const [token, setToken] = useState<string | null>(() => initToken());
  const onAuthError = useCallback(() => {
    clearToken();
    setToken(null);
  }, []);
  if (!token) {
    return (
      <main className="k-gate">
        <Mark size={56} />
        <h1>Kairos</h1>
        <p>이 화면을 열려면 접근 토큰이 필요해요. PC에서 Kairos를 열거나, `kairos serve`가 알려 준 링크로 다시 열어 주세요.</p>
      </main>
    );
  }
  return <Shell onAuthError={onAuthError} />;
}

function Shell({ onAuthError }: { onAuthError: () => void }) {
  const layout = useLayout();
  useBlockStrayDrops();
  useViewportFit();

  const thread = useThread(onAuthError);
  const [info, setInfo] = useState<Info | null>(null);
  const [records, setRecords] = useState<TaskSummary[]>([]);
  const [usage, setUsage] = useState<Usage | null>(null);
  const [infoFailed, setInfoFailed] = useState(false);
  const [open, setOpen] = useState<string | null>(null);
  const [view, setView] = useState<View>("talk");
  const [reply, setReply] = useState<{ id: number; question: string } | null>(null);
  const [focusSignal, setFocusSignal] = useState(0);
  const [jump, setJump] = useState<{ anchor: string; nonce: number } | null>(null);
  const [drawer, setDrawer] = useState<DrawerPage | null>(null);
  const [preview, setPreview] = useState<{ taskId: string; target: PreviewTarget } | null>(null);
  const [viewer, setViewer] = useState<{ taskId: string; files: string[]; start: string } | null>(null);
  const [sendError, setSendError] = useState<string | null>(null);
  const [followups, setFollowups] = useState<FollowUpsView | null>(null);
  const [followupsError, setFollowupsError] = useState<string | null>(null);
  const [theme, setTheme] = useState<Theme>(effectiveTheme);
  const [onboarding, setOnboarding] = useState<OnboardingView | null>(null);
  const [starting, setStarting] = useState<"idle" | "busy" | "failed">("idle");
  const [startError, setStartError] = useState<string | null>(null);
  const [now, setNow] = useState(() => Date.now());

  // The time line's "지금" moves with the clock.
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 30_000);
    return () => clearInterval(timer);
  }, []);

  const refresh = useCallback(async () => {
    try {
      const [nextInfo, nextRecords] = await Promise.all([api.info(), api.records()]);
      setInfo(nextInfo);
      setRecords(nextRecords);
      setInfoFailed(false);
    } catch (error) {
      if (error instanceof AuthError) onAuthError();
      else setInfoFailed(true);
    }
    // Today's spend for the rail; a failure only leaves the last figure.
    api.usage(1).then(setUsage, () => undefined);
  }, [onAuthError]);

  useEffect(() => {
    void refresh();
    const timer = setInterval(() => void refresh(), 15_000);
    const onVisible = () => document.visibilityState === "visible" && void refresh();
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      clearInterval(timer);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [refresh]);

  const loadFollowups = useCallback(async () => {
    try {
      setFollowups(await api.followups());
      setFollowupsError(null);
    } catch (error) {
      if (error instanceof AuthError) onAuthError();
      else setFollowupsError("약속을 불러오지 못했어요.");
    }
  }, [onAuthError]);
  useEffect(() => {
    void loadFollowups();
    const timer = setInterval(() => void loadFollowups(), 30_000);
    return () => clearInterval(timer);
  }, [loadFollowups]);
  // A promise made, kept or changed in the thread shows in 오늘 at once.
  const promiseEntries = thread.entries.filter((entry) => entry.event.type === "promise").length;
  useEffect(() => {
    if (promiseEntries > 0) void loadFollowups();
  }, [promiseEntries, loadFollowups]);

  // A job that ends shows up in 기록 without waiting for the next refresh.
  const finished = thread.entries.filter((entry) => entry.from === "job" && entry.event.type === "finished").length;
  const seenFinished = useRef(finished);
  useEffect(() => {
    if (finished !== seenFinished.current) {
      seenFinished.current = finished;
      void refresh();
    }
  }, [finished, refresh]);

  const state = thread.state;
  const messages = useMemo(() => messagesOf(thread.entries), [thread.entries]);

  // The first run: once a key works on a fresh data directory, Kairos greets him and asks.
  useEffect(() => {
    api
      .onboarding()
      .then(setOnboarding)
      .catch((error: unknown) => error instanceof AuthError && onAuthError());
  }, [onAuthError]);
  const startOnboarding = useCallback(() => {
    setStarting("busy");
    setStartError(null);
    api
      .startOnboarding()
      .then((view) => {
        setOnboarding(view);
        setStarting("idle");
      })
      .catch((error: unknown) => {
        if (error instanceof AuthError) onAuthError();
        setStartError(error instanceof Error ? error.message : String(error));
        setStarting("failed");
      });
  }, [onAuthError]);
  const firstRun = onboarding?.step === "not_started" && thread.loaded && thread.entries.length === 0;
  useEffect(() => {
    if (firstRun && info?.api_key && starting === "idle") startOnboarding();
  }, [firstRun, info?.api_key, starting, startOnboarding]);
  const needs: Need[] = useMemo(
    () => needsOf(state, messages, (reasons, action) => approvalTitle({ reasons, action })),
    [state, messages],
  );
  const jobs = useMemo(() => jobLines(state), [state]);
  // Keyed on the clock too, so the day's lists turn over at midnight.
  const done = useMemo(() => doneToday(messages, now), [messages, now]);
  const due = useMemo(() => dueToday(messages, now), [messages, now]);
  const ahead: Appointment[] | null = useMemo(() => (followups ? appointments(followups.active) : null), [followups]);
  const keeping = useMemo(() => new Set((ahead ?? []).map((item) => item.id)), [ahead]);
  const presence = presenceOf({
    loading: !thread.loaded && !thread.offline,
    offline: thread.offline || (infoFailed && !thread.loaded),
    hasKey: info?.api_key ?? true,
    answering: state?.desk.busy ?? false,
    jobs,
    needs,
  });

  // A card answered elsewhere ends the reply mode here.
  useEffect(() => {
    if (reply && state && !state.pending.some((card) => card.id === reply.id)) setReply(null);
  }, [reply, state]);

  useEffect(() => {
    document.title = needs.length > 0 ? `● 확인 ${needs.length} - Kairos` : "Kairos";
  }, [needs.length]);

  usePresence(!!info, open);
  useWebNotifications(info?.app.host === "browser", (id) => openTask(id));

  const fail = useCallback(
    (error: unknown) => {
      if (error instanceof AuthError) onAuthError();
      else setSendError(error instanceof Error ? error.message : String(error));
    },
    [onAuthError],
  );

  const openTask = useCallback((id: string) => {
    setDrawer(null);
    setView("talk");
    // Notifications about the desk's own cards and promises name the thread.
    setOpen(id === "~thread" || id === "thread" ? null : id);
  }, []);

  useHashCommands((command) => {
    // A toast about the thread (a card of the desk, a promise) opens the conversation.
    if (command.kind === "task" && command.id === "~thread") {
      openTask(command.id);
      setFocusSignal((value) => value + 1);
      return;
    }
    if (command.kind === "new" || command.id.startsWith("~")) {
      setOpen(null);
      // On a wide screen 오늘 is the rail beside the conversation; on a phone it is its tab.
      setView(command.kind === "new" ? "talk" : "today");
      setFocusSignal((value) => value + 1);
      return;
    }
    openTask(command.id);
  });

  function jumpTo(need: Need) {
    setView("talk");
    setOpen(null);
    const anchor =
      need.kind === "report"
        ? reportAnchor(need.id)
        : need.kind === "proposal" || need.kind === "skill"
          ? wordAnchor(need.kind, need.id)
          : cardAnchor(need.id);
    setJump({ anchor, nonce: Date.now() });
    if (need.kind === "question") setReply({ id: need.id, question: need.title });
  }

  async function send(text: string, uploads: string[], answering: boolean): Promise<boolean> {
    setSendError(null);
    try {
      if (answering && reply) {
        await api.answer(reply.id, text);
        setReply(null);
      } else {
        await api.post(text, uploads);
      }
      setOpen(null);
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

  const openDrawer = (page: DrawerPage) => setDrawer(page);

  const actions: ThreadActions = {
    approve: (id, approved, choice) => run(() => api.approve(id, approved, choice)),
    reply: (id, question) => {
      setReply({ id, question });
      setFocusSignal((value) => value + 1);
    },
    skip: (id) => run(() => api.answer(id, "")),
    openJob: (job) => openTask(job),
    stop: (job) => run(() => api.stop(job)),
    pause: (job) => run(() => api.pause(job)),
    resume: (job) => run(() => api.resume(job)),
    move: (job, by) => run(() => api.move(job, by)),
    undo: (key) => api.undo(key).catch(fail),
    reviewed: (job) => run(() => api.reviewed(job)),
    preview: (taskId, target) => setPreview({ taskId, target }),
    openScreen: (taskId, file, files) => setViewer({ taskId, files, start: file }),
    cancelPromise: (id) => run(() => api.cancelFollowup(id).then(loadFollowups)),
    cancelRemembered: (id) => run(() => api.cancelLine(id)),
    answerProposal: (id, accept) => run(() => api.answerProposal(id, accept)),
    answerSkillDraft: (id, save) => run(() => api.answerSkillDraft(id, save)),
    openMemory: () => {
      setOpen(null);
      setView("memory");
    },
    openConnections: () => openDrawer("connections"),
  };

  const promiseActions: PromiseActions = {
    snooze: (id, body) => api.snoozeFollowup(id, body).then(loadFollowups),
    edit: (id, what, when) => api.editFollowup(id, when ? { what, when } : { what }).then(loadFollowups),
    cancel: (id) => api.cancelFollowup(id).then(loadFollowups),
  };

  const jobHandlers: JobHandlers = {
    onStop: (job) => run(() => api.stop(job)),
    onOpen: openTask,
    onPause: (job) => run(() => api.pause(job)),
    onResume: (job) => run(() => api.resume(job)),
    onMove: (job, by) => run(() => api.move(job, by)),
    onWithdraw: (job, message) => run(() => api.withdraw(job, message)),
  };

  const onTheme = () => setTheme(toggleTheme());

  const empty = (
    <Hello
      info={info}
      records={records.length}
      starting={firstRun ? starting : "idle"}
      startError={startError}
      onRetry={startOnboarding}
      onRecords={() => openDrawer("records")}
      onChanged={() => void refresh()}
    />
  );
  const talk = open ? (
    <Record
      key={open}
      id={open}
      dataDir={info?.data_dir ?? null}
      onClose={() => setOpen(null)}
      onStop={(id) => run(() => api.stop(id))}
      onAuthError={onAuthError}
      onPreview={(taskId, target) => setPreview({ taskId, target })}
      onOpenScreen={(taskId, file, files) => setViewer({ taskId, files, start: file })}
    />
  ) : !thread.loaded ? (
    <div className="k-thread is-loading" aria-busy="true">
      <p className="k-quiet">{thread.offline ? "서버와 연결이 끊겼어요. 다시 잇는 중이에요." : "불러오는 중…"}</p>
    </div>
  ) : (
    <Thread
      messages={messages}
      state={state}
      hasMore={thread.hasMore}
      loadingOlder={thread.loadingOlder}
      onLoadOlder={thread.loadOlder}
      dataDir={info?.data_dir ?? null}
      actions={actions}
      keeping={keeping}
      replying={reply?.id ?? null}
      focus={jump}
      onFocused={() => setJump(null)}
      empty={empty}
    />
  );

  const timeline = (
    <DayTimeline
      now={now}
      done={done}
      due={due}
      jobs={jobs}
      needs={needs}
      answering={state?.desk.busy ?? false}
      appointments={ahead}
      appointmentsError={followupsError}
      onRetryAppointments={() => void loadFollowups()}
      ended={followups?.ended ?? []}
      promise={promiseActions}
      job={jobHandlers}
      onOpenDone={(entry) => openTask(entry.job)}
      onJump={jumpTo}
    />
  );
  const spend = <SpendMeter usage={usage} info={info} onOpen={() => openDrawer("budget")} />;
  const themeButton = (
    <button type="button" className="k-icon-btn" onClick={onTheme} aria-label={theme === "dark" ? "밝은 화면으로" : "어두운 화면으로"} title={theme === "dark" ? "밝은 화면으로" : "어두운 화면으로"}>
      <Icon name={theme === "dark" ? "sun" : "moon"} size={19} />
    </button>
  );

  const phone = layout === "phone";
  // 오늘 is a view of its own only on a phone; elsewhere the rail shows it beside the talk.
  const shown: View = !phone && view === "today" ? "talk" : view;
  const withComposer = !(phone && shown === "today");

  const composer = (
    <Composer
      info={info}
      reply={reply ? { question: reply.question } : null}
      onPlainMessage={() => setReply(null)}
      jobRunning={jobs.some((line) => line.view.status === "running")}
      placeholder={open ? "대화에 이어서 말하기" : "Kairos에게 말하기"}
      focusSignal={focusSignal}
      error={sendError}
      onSend={send}
    />
  );

  const views = phone
    ? ([
        ["talk", "대화", "talk"],
        ["today", "오늘", "today"],
        ["memory", "기억", "bookmark"],
      ] as const)
    : ([
        ["talk", "대화", "talk"],
        ["memory", "기억", "bookmark"],
      ] as const);

  return (
    <div className={`k-app is-${layout}`}>
      {phone ? (
        <header className="k-phead">
          <Presence presence={presence} compact />
        </header>
      ) : (
        <aside className="k-rail" aria-label="오늘">
          <Presence presence={presence} />
          <DayHead now={now} />
          <div className="k-rail-day">{timeline}</div>
          <footer className="k-rail-foot">
            {spend}
            <div className="k-rail-btns">
              <button type="button" className="k-rail-btn" onClick={() => openDrawer("permissions")}>
                <Icon name="gear" size={16} />
                설정
              </button>
              {themeButton}
            </div>
          </footer>
        </aside>
      )}

      <main className="k-main">
        {!phone && (
          <header className="k-main-head">
            <nav className="k-seg" role="tablist" aria-label="보기">
              {views.map(([id, label]) => (
                <button key={id} type="button" role="tab" aria-selected={shown === id} onClick={() => setView(id)}>
                  {label}
                </button>
              ))}
            </nav>
            <button type="button" className="k-icon-btn" onClick={() => openDrawer("permissions")} aria-label="설정 열기" title="설정: 권한, 연결, 고급">
              <Icon name="gear" size={19} />
            </button>
          </header>
        )}
        <div className="k-view" key={shown}>
          {shown === "talk" && talk}
          {shown === "today" && (
            <div className="k-day-page">
              <DayHead now={now} />
              {timeline}
              <footer className="k-day-foot">
                {spend}
                {themeButton}
              </footer>
            </div>
          )}
          {shown === "memory" && <Memory info={info} onAuthError={onAuthError} />}
        </div>
        {withComposer && <Tray needs={needs} short={phone} onJump={jumpTo} />}
        {withComposer && composer}
        {phone && (
          <nav className="k-tabbar" aria-label="보기">
            {views.map(([id, label, icon]) => (
              <button key={id} type="button" aria-current={shown === id ? "page" : undefined} onClick={() => setView(id)}>
                <Icon name={icon} size={22} />
                <span>{label}</span>
                {id === "today" && needs.length > 0 && <i className="k-tab-dot" aria-label={`확인 ${needs.length}개`} />}
              </button>
            ))}
            <button type="button" onClick={() => openDrawer("permissions")}>
              <Icon name="gear" size={22} />
              <span>설정</span>
            </button>
          </nav>
        )}
      </main>

      {drawer && (
        <Drawer
          info={info}
          records={records}
          initial={drawer}
          onClose={() => setDrawer(null)}
          onChanged={() => void refresh()}
          onAuthError={onAuthError}
          onOpenRecord={openTask}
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

/** The empty thread: a first word, and the API key when there is none. On a fresh data
 *  directory the key is the first step of the first run: once it works, Kairos greets him. */
function Hello({
  info,
  records,
  starting,
  startError,
  onRetry,
  onRecords,
  onChanged,
}: {
  info: Info | null;
  records: number;
  starting: "idle" | "busy" | "failed";
  startError: string | null;
  onRetry: () => void;
  onRecords: () => void;
  onChanged: () => void;
}) {
  const noKey = info !== null && !info.api_key;
  return (
    <article className="k-turn">
      <Mark size={28} className={`k-turn-mark ${starting === "busy" ? "is-live" : ""}`} />
      <div className="k-turn-body">
        <p className="k-by">Kairos</p>
        <div className="k-say">
          {noKey ? (
            <p>처음 뵙겠어요, Kairos예요. 이 PC에서 대표님 일을 거들어 드릴게요. 먼저 Claude API 키 하나만 알려 주세요.</p>
          ) : starting === "busy" ? (
            <p>키를 확인하고 있어요. 곧 인사드릴게요.</p>
          ) : starting === "failed" ? (
            <p>처음 뵙겠어요, Kairos예요. 받은 키로 Claude API에 물어봤는데 답이 오지 않았어요.</p>
          ) : (
            <p>안녕하세요, Kairos예요. 맡기실 일이나 궁금한 걸 아래에 적어 주세요. 파일은 끌어다 놓으시면 돼요.</p>
          )}
        </div>
        {starting === "failed" && (
          <div className="k-card k-ask is-turn k-key">
            <p className="k-ask-text">키가 맞는지, 인터넷에 연결돼 있는지 확인하고 다시 눌러 주세요.</p>
            {startError && <p className="k-meta">{startError}</p>}
            <div className="k-acts">
              <button type="button" className="k-btn is-primary" onClick={onRetry}>
                다시 확인하기
              </button>
            </div>
          </div>
        )}
        {noKey && info && (
          <div className="k-card k-ask is-turn k-key">
            <CardHead chip="먼저 필요한 것" tone="turn" icon="key" />
            <p className="k-ask-text">일을 시작하려면 Claude API 키가 필요해요.{info.can_save_key ? " 키는 이 PC의 자격 증명 관리자에만 저장돼요." : ""}</p>
            <KeyForm info={info} onChanged={onChanged} />
          </div>
        )}
        {records > 0 && (
          <p className="k-quiet">
            예전 대화와 끝난 일 {records}개는 서랍의 기록에 있어요.{" "}
            <button type="button" className="k-link" onClick={onRecords}>
              기록 열기
            </button>
          </p>
        )}
      </div>
    </article>
  );
}
