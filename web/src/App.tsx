// The shell: one thread with Kairos. On a wide or medium screen the day sits in a rail on the
// left (who Kairos is, what it did, what it is doing, what waits on the owner, the promises to
// come) and the conversation fills the rest; on a phone the day is the 오늘 tab of a bottom
// bar. What waits on the owner also shows in a strip above the composer. Everything shown comes
// from the server's thread and state.

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { AddressContext, DEFAULT_ADDRESS } from "./address";
import { ApiError, AuthError, api, clearToken, initToken } from "./api";
import { useBlockStrayDrops } from "./Attachments";
import { Composer } from "./Composer";
import { DayHead, DayTimeline, Presence, SpendMeter, Tray, presenceOf, type JobHandlers, type PromiseActions } from "./Day";
import { ExtensionsPage } from "./Extensions";
import { FirstRun, Hello } from "./Hello";
import { Icon } from "./icons";
import { Memory } from "./Memory";
import type { LimitField } from "./ModelBudget";
import { PreviewPanel } from "./Preview";
import type { PreviewTarget } from "./previewKind";
import { Record } from "./Record";
import { ScreenViewer } from "./Screens";
import { Settings, type SettingsPage } from "./Settings";
import { effectiveTheme, toggleTheme, type Theme } from "./shell";
import { RailSkeleton, ThreadSkeleton } from "./Skeleton";
import { won } from "./Spend";
import { Thread, type QueuedWords, type ThreadActions } from "./Thread";
import { Frame } from "./TitleBar";
import {
  appointments,
  cardAnchor,
  doneToday,
  dueToday,
  headline,
  jobLines,
  messagesOf,
  needsOf,
  reportAnchor,
  wordAnchor,
  type Appointment,
  type Need,
} from "./threadView";
import type { ButtonView, FollowUpsView, Info, OnboardingView, TaskSummary, Usage } from "./types";
import { useHashCommands, usePresence, useViewportFit, useWebNotifications } from "./useAppBridge";
import { useThread } from "./useThread";
import { approvalTitle } from "./words";

type Layout = "wide" | "medium" | "phone";
type View = "talk" | "today" | "memory" | "extensions";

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
      <Frame>
        <main className="k-gate">
          <h1>Kairos</h1>
          <p>이 화면을 열려면 접근 토큰 필요. PC에서 Kairos를 열거나 `kairos serve`가 알려 준 링크로 다시 열기.</p>
        </main>
      </Frame>
    );
  }
  return (
    <Frame>
      <Shell onAuthError={onAuthError} />
    </Frame>
  );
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
  // Open with the page to show; `null` inside opens the list (a phone) or the first page.
  const [settings, setSettings] = useState<{ page: SettingsPage | null; limit?: LimitField } | null>(null);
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
  const [fill, setFill] = useState<{ text: string; nonce: number } | null>(null);
  const [queue, setQueue] = useState<(QueuedWords & { uploads: string[] })[]>([]);
  const [toast, setToast] = useState<Toast | null>(null);
  // Bumped when something outside the 확장 tab may have changed its panels.
  const [panelsTick, setPanelsTick] = useState(0);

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
      else setFollowupsError("약속 불러오기 실패.");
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

  // An extension draft answered (here or on another screen) changes the panels and may make or
  // end promises.
  const draftsAnswered = thread.entries.filter((entry) => entry.event.type === "extension_draft_resolved").length;
  useEffect(() => {
    if (draftsAnswered > 0) {
      setPanelsTick((value) => value + 1);
      void loadFollowups();
    }
  }, [draftsAnswered, loadFollowups]);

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

  // A job or an answer that changed files, arriving while he watches, offers 되돌리기 for a few
  // seconds; what was already in the thread when the page opened (or an older page loaded on
  // scroll) does not.
  const seenUndo = useRef<{ floor: number; keys: Set<string> } | null>(null);
  useEffect(() => {
    if (!thread.loaded) return;
    if (seenUndo.current === null) {
      seenUndo.current = { floor: messages.reduce((top, message) => Math.max(top, message.seq), -Infinity), keys: new Set() };
      return;
    }
    const { floor, keys: seen } = seenUndo.current;
    const offers = messages.flatMap((message) =>
      (message.kind === "report" || message.kind === "desk") &&
      message.seq > floor &&
      message.undo &&
      !message.undo.done &&
      message.undo.ref.reversible > 0
        ? [{ key: message.undo.ref.key, count: message.undo.ref.reversible, title: message.kind === "report" ? message.title : null }]
        : [],
    );
    const fresh = offers.filter((offer) => !seen.has(offer.key));
    for (const offer of fresh) seen.add(offer.key);
    const last = fresh[fresh.length - 1];
    if (last) {
      const what = last.title ? `‘${headline(last.title, 18)}’ 끝남` : "요청대로 완료";
      setToast({ id: Date.now(), text: `${what} · 바꾼 것 ${last.count}개`, undoKey: last.key });
    }
  }, [messages, thread.loaded]);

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
      else setSendError(failureWords(error));
    },
    [onAuthError],
  );

  const openTask = useCallback((id: string) => {
    setSettings(null);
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
        : need.kind === "proposal" || need.kind === "skill" || need.kind === "extension"
          ? wordAnchor(need.kind, need.id)
          : cardAnchor(need.id);
    setJump({ anchor, nonce: Date.now() });
    if (need.kind === "question") setReply({ id: need.id, question: need.title });
  }

  const offline = thread.offline || (infoFailed && !thread.loaded);

  async function send(text: string, uploads: string[], answering: boolean): Promise<boolean> {
    setSendError(null);
    // While the server is away plain words wait here and go once it is back; an answer to a card
    // cannot wait, because the card may be gone by then.
    if (offline && !(answering && reply)) {
      setQueue((items) => [...items, { id: Date.now() + Math.random(), text, uploads, failed: null }]);
      setOpen(null);
      setView("talk");
      return true;
    }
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

  // Words that waited go one at a time, oldest first, once the thread is back.
  const sending = useRef(false);
  const [sendTick, setSendTick] = useState(0);
  useEffect(() => {
    const next = queue.find((item) => item.failed === null);
    if (offline || !thread.loaded || !next || sending.current) return;
    sending.current = true;
    let retry: number | null = null;
    api
      .post(next.text, next.uploads)
      .then(
        () => setQueue((items) => items.filter((item) => item.id !== next.id)),
        (error: unknown) => {
          if (error instanceof AuthError) onAuthError();
          else if (error instanceof ApiError) {
            setQueue((items) => items.map((item) => (item.id === next.id ? { ...item, failed: error.message } : item)));
          } else retry = window.setTimeout(() => setSendTick((value) => value + 1), 3000);
        },
      )
      .finally(() => {
        sending.current = false;
        if (retry === null) setSendTick((value) => value + 1);
      });
  }, [queue, offline, thread.loaded, sendTick, onAuthError]);

  const openSettings = (page: SettingsPage | null) => setSettings({ page });

  const undoFromToast = (shown: Toast) => {
    setToast(null);
    if (shown.restore) {
      api.restoreErased(shown.restore).then(() => {
        setToast({ id: Date.now(), text: "되살림.", undoKey: null });
        void refresh();
      }, fail);
    } else if (shown.undoKey) {
      api.undo(shown.undoKey).then(
        () => setToast({ id: Date.now(), text: "되돌림. 자세한 내용은 카드에 있음.", undoKey: null }),
        fail,
      );
    }
  };

  /** Erases messages or an ended job; the toast can bring them back for a while. */
  const eraseFromView = (body: { messages?: number[]; jobs?: string[] }, text: string) =>
    run(() =>
      api.eraseHistory(body).then((erased) => {
        setToast({ id: Date.now(), text, undoKey: null, restore: erased.id });
        void refresh();
      }),
    );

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
    undo: (key) =>
      api.undo(key).then(
        () => setToast((current) => (current?.undoKey === key ? null : current)),
        fail,
      ),
    reviewed: (job) => run(() => api.reviewed(job)),
    preview: (taskId, target) => setPreview({ taskId, target }),
    openScreen: (taskId, file, files) => setViewer({ taskId, files, start: file }),
    cancelPromise: (id) => run(() => api.cancelFollowup(id).then(loadFollowups)),
    cancelRemembered: (id) => run(() => api.cancelLine(id)),
    answerProposal: (id, accept) => run(() => api.answerProposal(id, accept)),
    answerSkillDraft: (id, save) => run(() => api.answerSkillDraft(id, save)),
    answerSuggestion: (id, answer) => run(() => api.answerSuggestion(id, answer)),
    answerExtensionDraft: (id, answer) => run(() => api.answerExtensionDraft(id, answer)),
    reviseExtensionDraft: (id, text) => api.reviseExtensionDraft(id, text),
    cancelGoal: (id) => run(() => api.closeGoal(id, "cancelled")),
    openMemory: () => {
      setOpen(null);
      setView("memory");
    },
    openConnections: () => openSettings("connections"),
    openBudget: () => setSettings({ page: "budget", limit: "per_task" }),
    erase: (seq) => eraseFromView({ messages: [seq] }, "삭제됨."),
    setAddress: (address) => run(() => api.saveAddress(address).then(() => refresh())),
  };

  /** A panel's button: words sent as if he typed them, or a view of the app opened. */
  const panelButton = (button: ButtonView) => {
    if (button.send) {
      void send(button.send, [], false);
      return;
    }
    switch (button.open) {
      case "today":
        setView(layout === "phone" ? "today" : "talk");
        break;
      case "memory":
      case "extensions":
        setView(button.open);
        break;
      case "usage":
      case "budget":
      case "initiative":
      case "held":
      case "permissions":
      case "connections":
        openSettings(button.open);
        break;
      default:
        break;
    }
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
      records={records.length}
      starting={firstRun ? starting : "idle"}
      startError={startError}
      onRetry={startOnboarding}
      onChangeKey={() => openSettings("key")}
      onRecords={() => openSettings("records")}
      onSuggest={(text) => setFill({ text, nonce: Date.now() })}
    />
  );
  const talk = open ? (
    <Record
      key={open}
      id={open}
      dataDir={info?.data_dir ?? null}
      onClose={() => setOpen(null)}
      onStop={(id) => run(() => api.stop(id))}
      onErase={(id) => {
        setOpen(null);
        eraseFromView({ jobs: [id] }, "일 기록 삭제됨.");
      }}
      onAuthError={onAuthError}
      onPreview={(taskId, target) => setPreview({ taskId, target })}
      onOpenScreen={(taskId, file, files) => setViewer({ taskId, files, start: file })}
    />
  ) : !thread.loaded ? (
    <div className="k-thread-wrap" aria-busy="true">
      <div className="k-thread">
        <div className="k-thread-col">
          <ThreadSkeleton />
        </div>
      </div>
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
      queued={queue}
      onRetryQueued={(id) => setQueue((items) => items.map((item) => (item.id === id ? { ...item, failed: null } : item)))}
      onDropQueued={(id) => setQueue((items) => items.filter((item) => item.id !== id))}
    />
  );

  const timeline = !thread.loaded ? (
    <RailSkeleton />
  ) : (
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
  const spend = <SpendMeter usage={usage} info={info} onOpen={() => openSettings("budget")} />;
  const themeButton = (
    <button type="button" className="k-icon-btn" onClick={onTheme} aria-label={theme === "dark" ? "밝은 화면으로" : "어두운 화면으로"} title={theme === "dark" ? "밝은 화면으로" : "어두운 화면으로"}>
      <Icon name={theme === "dark" ? "sun" : "moon"} size={18} />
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
      fill={fill}
      offline={offline}
      onSend={send}
      desk={state?.desk ?? null}
      onOpenModelSettings={() => openSettings("budget")}
      onAuthError={onAuthError}
    />
  );
  // The day's limit reached: nothing would answer, so the composer gives way to the reason and a
  // way out (an answer to a question card still goes, so it stays while one is being answered).
  const limitReached = !!usage && usage.daily_limit_usd > 0 && usage.today_usd >= usage.daily_limit_usd;
  const bottom =
    limitReached && !reply ? (
      <LimitBar usage={usage} onRaise={() => setSettings({ page: "budget", limit: "daily" })} />
    ) : (
      composer
    );

  const views = phone
    ? ([
        ["talk", "대화", "talk"],
        ["today", "오늘", "today"],
        ["memory", "기억", "bookmark"],
        ["extensions", "확장", "blocks"],
      ] as const)
    : ([
        ["talk", "대화", "talk"],
        ["memory", "기억", "bookmark"],
        ["extensions", "확장", "blocks"],
      ] as const);

  const settingsPanel = settings && (
    <Settings
      info={info}
      records={records}
      initial={settings.page}
      focusLimit={settings.limit}
      phone={phone}
      onClose={() => {
        setSettings(null);
        // 설정 › 확장 may have turned one on or off.
        setPanelsTick((value) => value + 1);
        void loadFollowups();
      }}
      onChanged={() => void refresh()}
      onAuthError={onAuthError}
      onOpenRecord={openTask}
    />
  );

  // The first run: no key and nothing said yet. One field in the middle, nothing else around it.
  const noKey = info !== null && !info.api_key;
  // The one sign of a new version outside 설정 › 정보; the button then opens that page.
  const updateReady = info?.update.state === "available";
  const address = info?.address || DEFAULT_ADDRESS;
  if (noKey && thread.loaded && messages.length === 0) {
    return (
      <AddressContext.Provider value={address}>
        <div className="k-app is-first">
          <div className="k-first-tools">
            {themeButton}
            <button type="button" className="k-icon-btn" onClick={() => openSettings(null)} aria-label="설정 열기" title="설정">
              <Icon name="gear" size={18} />
            </button>
          </div>
          <FirstRun info={info} onChanged={() => void refresh()} />
          {settingsPanel}
        </div>
      </AddressContext.Provider>
    );
  }

  return (
    <AddressContext.Provider value={address}>
      <div className={`k-app is-${layout}`}>
        {phone ? (
          <header className={`k-phead ${shown === "talk" ? "" : "is-quiet"}`}>
            <Presence presence={presence} compact />
          </header>
        ) : (
          <aside className="k-rail" aria-label="오늘">
            {/* The rail's one header is 오늘; Kairos's state stays for screen readers */}
            <div className="sr-only">
              <Presence presence={presence} />
            </div>
            <DayHead now={now} />
            <div className="k-rail-day">{timeline}</div>
            <footer className="k-rail-foot">
              {spend}
              <div className="k-rail-btns">
                <button type="button" className="k-rail-btn" onClick={() => openSettings(updateReady ? "about" : null)}>
                  <Icon name="gear" size={16} />
                  설정
                  {updateReady && <small className="k-rail-note">새 버전</small>}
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
              <button type="button" className="k-icon-btn" onClick={() => openSettings(null)} aria-label="설정 열기" title="설정">
                <Icon name="gear" size={18} />
              </button>
            </header>
          )}
          {offline && <OfflineBanner onRetry={thread.reconnect} />}
          {!offline && noKey && <KeyBanner onOpen={() => openSettings("key")} />}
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
            {shown === "extensions" && (
              <ExtensionsPage
                reload={panelsTick}
                onButton={panelButton}
                onRevised={() => setView("talk")}
                onOpenSettings={() => openSettings("extensions")}
                onAuthError={onAuthError}
              />
            )}
          </div>
          {toast && withComposer && <ToastView toast={toast} onDone={() => setToast(null)} onUndo={undoFromToast} />}
          {withComposer && <Tray needs={needs} short={phone} onJump={jumpTo} />}
          {withComposer && bottom}
          {phone && (
            <nav className="k-tabbar" aria-label="보기">
              {views.map(([id, label, icon]) => (
                <button key={id} type="button" aria-current={shown === id ? "page" : undefined} onClick={() => setView(id)}>
                  <Icon name={icon} size={24} />
                  <span>{label}</span>
                  {id === "today" && needs.length > 0 && <i className="k-tab-dot" aria-label={`확인 ${needs.length}개`} />}
                </button>
              ))}
              <button type="button" onClick={() => openSettings(null)}>
                <Icon name="gear" size={24} />
                <span>설정</span>
              </button>
            </nav>
          )}
        </main>

        {settingsPanel}
        {preview && (
          <div className="k-preview">
            <PreviewPanel taskId={preview.taskId} target={preview.target} onClose={() => setPreview(null)} />
          </div>
        )}
        {viewer && <ScreenViewer taskId={viewer.taskId} files={viewer.files} start={viewer.start} onClose={() => setViewer(null)} />}
      </div>
    </AddressContext.Provider>
  );
}

interface Toast {
  id: number;
  text: string;
  /** The changes 되돌리기 takes back; none for a plain note. */
  undoKey: string | null;
  /** An erase 되돌리기 brings back. */
  restore?: string;
}

const TOAST_MS = 5000;

/** A few seconds at the bottom centre: what just happened, and 되돌리기 when it can be. It waits
 *  while the pointer or the focus is on it. */
function ToastView({ toast, onDone, onUndo }: { toast: Toast; onDone: () => void; onUndo: (toast: Toast) => void }) {
  const [held, setHeld] = useState(false);
  const done = useRef(onDone);
  done.current = onDone;
  useEffect(() => {
    if (held) return;
    const timer = window.setTimeout(() => done.current(), TOAST_MS);
    return () => window.clearTimeout(timer);
  }, [toast.id, held]);
  return (
    <div className="k-toast-slot">
      <div
        className="k-toast"
        role="status"
        key={toast.id}
        onMouseEnter={() => setHeld(true)}
        onMouseLeave={() => setHeld(false)}
        onFocus={() => setHeld(true)}
        onBlur={() => setHeld(false)}
      >
        <span>{toast.text}</span>
        {(toast.undoKey || toast.restore) && (
          <button type="button" onClick={() => onUndo(toast)}>
            되돌리기
          </button>
        )}
        <button type="button" className="k-toast-x" onClick={onDone} aria-label="알림 닫기">
          <Icon name="x" size={16} />
        </button>
      </div>
    </div>
  );
}

/** A slim strip at the top while the server is away; the follower keeps retrying by itself. */
function OfflineBanner({ onRetry }: { onRetry: () => void }) {
  return (
    <div className="k-banner is-off" role="status">
      <i className="k-spin" aria-hidden="true" />
      <span>
        <b>Kairos 연결 끊김.</b> 다시 연결 중.
      </span>
      <button type="button" className="k-btn is-small" onClick={onRetry}>
        지금 다시 연결
      </button>
    </div>
  );
}

/** No key, with a conversation already there: say why nothing will answer, and where to fix it. */
function KeyBanner({ onOpen }: { onOpen: () => void }) {
  return (
    <div className="k-banner is-turn" role="status">
      <Icon name="key" size={16} />
      <span>
        <b>API 키가 없어 답변 불가.</b> 키를 넣으면 바로 이어서 진행.
      </span>
      <button type="button" className="k-btn is-small is-primary" onClick={onOpen}>
        키 넣기
      </button>
    </div>
  );
}

/** The day's limit reached, in place of the composer. */
function LimitBar({ usage, onRaise }: { usage: Usage; onRaise: () => void }) {
  return (
    <div className="k-limitbar" role="status">
      <div>
        <b>
          오늘 한도 <span className="num">{won(usage.daily_limit_usd, usage.won_per_usd).replace(/^약 /, "")}</span> 모두 사용.
        </b>
        <span>자정에 다시 시작. 한도를 올리면 바로 이어서 진행.</span>
      </div>
      <button type="button" className="k-btn is-primary" onClick={onRaise}>
        한도 올리기
      </button>
    </div>
  );
}

/** A failed request in words; a request that never reached the server says so. */
function failureWords(error: unknown): string {
  if (error instanceof TypeError) return "Kairos 연결이 끊겨 전송 실패. 연결되면 다시 보내기.";
  return error instanceof Error ? error.message : String(error);
}
