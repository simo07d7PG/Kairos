import { useCallback, useEffect, useState } from "react";
import { AuthError, api, clearToken, detectSession, forgetDevice, initToken } from "./api";
import { useBlockStrayDrops } from "./Attachments";
import { Home } from "./Home";
import { AttentionBanner, DeviceSheet, PairingPage } from "./RemoteScreens";
import { Icon } from "./icons";
import { BacklogPanel, SchedulesPanel, type ScheduleDraft } from "./Proactive";
import { KeyGate } from "./KeyForm";
import { ProjectDialog } from "./ProjectDialog";
import { Settings } from "./Settings";
import { Sidebar } from "./Sidebar";
import { KEYS, readStored, writeStored } from "./storage";
import { TaskView } from "./TaskView";
import { usePresence, useHashCommands, useViewportFit, useWebNotifications } from "./useAppBridge";
import type { Info, Project, TaskSummary } from "./types";

const NARROW = "(max-width: 760px)";

function useNarrow(): boolean {
  const [narrow, setNarrow] = useState(() => window.matchMedia(NARROW).matches);
  useEffect(() => {
    const query = window.matchMedia(NARROW);
    const onChange = () => setNarrow(query.matches);
    query.addEventListener("change", onChange);
    return () => query.removeEventListener("change", onChange);
  }, []);
  return narrow;
}

export function ClassicApp() {
  const [token, setToken] = useState<string | null>(() => initToken());
  // Without a token the page may be a phone on the remote listener: it asks whether it is paired.
  const [boot, setBoot] = useState<"loading" | "pc" | "remote" | "pair" | "gate">(() => (token ? "pc" : "loading"));
  const remoteMode = boot === "remote";
  const signedIn = !!token || remoteMode;
  const [info, setInfo] = useState<Info | null>(null);
  const [tasks, setTasks] = useState<TaskSummary[]>([]);
  const [projects, setProjects] = useState<Project[]>([]);
  const [project, setProject] = useState<string | null>(() => readStored(KEYS.project));
  /** Project being edited (`false`: dialog closed, `null`: creating a new one). */
  const [editing, setEditing] = useState<Project | null | false>(false);
  /** A search the user opened a result from, so the conversation can show the match. */
  const [find, setFind] = useState<{ query: string; nonce: number } | null>(null);
  const [selected, setSelected] = useState<string | null>(() => readStored(KEYS.selected));
  const [collapsed, setCollapsed] = useState(() => readStored(KEYS.sidebarCollapsed) === "1");
  const [drawerOpen, setDrawerOpen] = useState(false);
  const [offline, setOffline] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [settingsSection, setSettingsSection] = useState<"general" | "about">("general");
  const [focusSignal, setFocusSignal] = useState(0);
  const [view, setView] = useState<"chat" | "backlog" | "schedules">("chat");
  const [scheduleDraft, setScheduleDraft] = useState<ScheduleDraft | null>(null);
  const narrow = useNarrow();
  useBlockStrayDrops();
  useViewportFit();

  useEffect(() => {
    if (boot !== "loading") return;
    void detectSession().then((session) => setBoot(session?.paired ? "remote" : session ? "pair" : "gate"));
  }, [boot]);

  const onAuthError = useCallback(() => {
    if (remoteMode) {
      // The PC revoked this device, or its cookie is gone: pair again.
      forgetDevice();
      setBoot("pair");
      return;
    }
    clearToken();
    setToken(null);
  }, [remoteMode]);

  const refresh = useCallback(async () => {
    try {
      const [nextInfo, nextTasks, nextProjects] = await Promise.all([api.info(), api.tasks(), api.projects()]);
      setInfo(nextInfo);
      setTasks(nextTasks);
      setProjects(nextProjects);
      setOffline(false);
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
      else setOffline(true);
    }
  }, [onAuthError]);

  useEffect(() => {
    if (!signedIn) return;
    void refresh();
    const timer = setInterval(() => void refresh(), 3000);
    // A phone that was asleep catches up as soon as it is looked at again.
    const onVisible = () => document.visibilityState === "visible" && void refresh();
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      clearInterval(timer);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [signedIn, refresh]);

  // Forget a remembered conversation the server no longer has (deleted, or another data folder).
  useEffect(() => {
    if (info && selected && !tasks.some((task) => task.id === selected)) {
      setSelected(null);
      writeStored(KEYS.selected, null);
    }
  }, [info, tasks, selected]);

  // A task that needs the user shows in the window title, so it is noticed from other windows.
  const needsUser = tasks.some((task) => task.status === "waiting_approval" || task.status === "waiting_answer");
  useEffect(() => {
    document.title = needsUser ? "● 확인 필요 - Kairos" : "Kairos";
  }, [needsUser]);

  const select = useCallback((id: string | null, query?: string) => {
    setSelected(id);
    writeStored(KEYS.selected, id);
    setView("chat");
    setDrawerOpen(false);
    setFind(query ? { query, nonce: Date.now() } : null);
  }, []);

  // What the user is looking at, so a notification is not sent for it; and, in a plain
  // browser tab, notifications from the server's stream (the app shows its own toasts).
  usePresence(!!token && !!info && !remoteMode, selected);
  useWebNotifications(!!token && !remoteMode && info?.app.host === "browser", (id) => {
    // Notes from the heartbeat point at the 할 일 list rather than a conversation.
    if (id.startsWith("~")) {
      setView(id === "~schedules" ? "schedules" : "backlog");
      return;
    }
    void refresh().then(() => select(id));
  });

  const chooseProject = useCallback((id: string | null) => {
    setProject(id);
    writeStored(KEYS.project, id);
  }, []);

  // A project that was deleted (here or elsewhere) no longer filters the list.
  useEffect(() => {
    if (info && project && !projects.some((item) => item.id === project)) chooseProject(null);
  }, [info, projects, project, chooseProject]);

  const rename = useCallback(
    async (id: string, title: string) => {
      try {
        const summary = await api.update(id, { title });
        setTasks((current) => current.map((task) => (task.id === id ? summary : task)));
      } catch (err) {
        if (err instanceof AuthError) onAuthError();
      }
    },
    [onAuthError],
  );

  const newConversation = useCallback(() => {
    select(null);
    setFocusSignal((value) => value + 1);
  }, [select]);

  // The desktop app opens a conversation (from a toast) or a new one (from the tray) this way.
  useHashCommands((command) => {
    setSettingsOpen(false);
    setEditing(false);
    if (command.kind === "new") {
      newConversation();
      return;
    }
    if (command.id === "~backlog" || command.id === "~schedules") {
      // Toasts of the heartbeat point at the list instead of a conversation.
      setView(command.id === "~backlog" ? "backlog" : "schedules");
      setDrawerOpen(false);
      return;
    }
    // A conversation just started elsewhere (the quick-entry window) may not be in the list yet.
    void refresh().then(() => select(command.id));
  });

  const toggleSidebar = useCallback(() => {
    if (narrow) {
      setDrawerOpen((open) => !open);
      return;
    }
    setCollapsed((current) => {
      writeStored(KEYS.sidebarCollapsed, current ? null : "1");
      return !current;
    });
  }, [narrow]);

  useEffect(() => {
    function onKey(event: KeyboardEvent) {
      const mod = event.ctrlKey || event.metaKey;
      const key = event.key.toLowerCase();
      if (mod && ((event.shiftKey && key === "o") || (!event.shiftKey && !event.altKey && key === "n"))) {
        event.preventDefault();
        newConversation();
      } else if (event.key === "Escape" && drawerOpen) {
        setDrawerOpen(false);
      }
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [newConversation, drawerOpen]);

  const onSummary = useCallback((summary: TaskSummary) => {
    setTasks((current) => current.map((task) => (task.id === summary.id ? summary : task)));
  }, []);

  const onDeleted = useCallback(() => {
    setTasks((current) => current.filter((task) => task.id !== selected));
    select(null);
    void refresh();
  }, [selected, select, refresh]);

  if (boot === "loading") {
    return (
      <main className="gate" aria-busy="true">
        <h1>Kairos</h1>
        <p className="hint">연결하는 중…</p>
      </main>
    );
  }
  if (boot === "pair") {
    return <PairingPage onPaired={() => setBoot("remote")} />;
  }
  if (!signedIn) {
    return (
      <main className="gate">
        <h1>Kairos</h1>
        <p>이 화면을 열려면 접근 토큰이 필요합니다.</p>
        <p>
          PC에서 <code>kairos serve</code>를 실행하면 나오는 링크로 다시 열어 주세요. 링크에 토큰이 들어 있습니다.
        </p>
      </main>
    );
  }

  const sidebarHidden = narrow ? !drawerOpen : collapsed;
  const keyMissing = !!info && !info.api_key;
  return (
    <div className={`app ${collapsed ? "side-collapsed" : ""} ${drawerOpen ? "drawer-open" : ""}`}>
      <aside className="sidebar-wrap" aria-hidden={sidebarHidden} inert={sidebarHidden}>
        <Sidebar
          tasks={tasks}
          projects={projects}
          project={project}
          selected={selected}
          info={info}
          offline={offline}
          onSelect={select}
          onProject={chooseProject}
          onNewProject={() => {
            setDrawerOpen(false);
            setEditing(null);
          }}
          onEditProject={(item) => {
            setDrawerOpen(false);
            setEditing(item);
          }}
          onRename={rename}
          onNew={newConversation}
          onToggle={toggleSidebar}
          onSettings={(section) => {
            setDrawerOpen(false);
            setSettingsSection(section ?? "general");
            setSettingsOpen(true);
          }}
          view={view}
          onView={(next) => {
            setView(next);
            setDrawerOpen(false);
          }}
        />
      </aside>
      {narrow && drawerOpen && <div className="backdrop" onClick={() => setDrawerOpen(false)} aria-hidden="true" />}
      <main className="main">
        {remoteMode && <AttentionBanner tasks={tasks} selected={view === "chat" ? selected : null} onOpen={(id) => select(id)} />}
        <div className="main-body">
          {sidebarHidden && (
            <button
              type="button"
              className="icon-button side-open"
              onClick={toggleSidebar}
              aria-label="사이드바 열기"
              title="사이드바 열기"
              aria-expanded={false}
            >
              <Icon name="sidebar" />
            </button>
          )}
          {view === "backlog" ? (
            <BacklogPanel
              onOpenTask={(id) => void refresh().then(() => select(id))}
              onAuthError={onAuthError}
              onChanged={() => void refresh()}
            />
          ) : view === "schedules" ? (
            <SchedulesPanel
              info={info}
              projects={projects}
              draft={scheduleDraft}
              onDraftUsed={() => setScheduleDraft(null)}
              onOpenTask={(id) => void refresh().then(() => select(id))}
              onAuthError={onAuthError}
            />
          ) : selected && !info ? (
            <p className="hint pad">불러오는 중…</p>
          ) : selected ? (
            <TaskView
              key={selected}
              taskId={selected}
              dataDir={info?.data_dir ?? null}
              projects={projects}
              info={info}
              find={find}
              onAuthError={onAuthError}
              onSummary={onSummary}
              onDeleted={onDeleted}
              onMakeSchedule={(draft) => {
                setScheduleDraft(draft);
                setView("schedules");
              }}
            />
          ) : keyMissing && remoteMode ? (
            <div className="home">
              <div className="home-inner">
                <h1>API 키가 필요합니다</h1>
                <p className="hint">PC에서 Kairos를 열어 설정 &gt; API 키에 키를 저장한 뒤 다시 열어 주세요. 휴대폰에서는 키를 다루지 않습니다.</p>
              </div>
            </div>
          ) : keyMissing && info ? (
            <div className="home">
              <div className="home-inner">
                <KeyGate info={info} onChanged={() => void refresh()} />
              </div>
            </div>
          ) : (
            <Home
              info={info}
              project={projects.find((item) => item.id === project) ?? null}
              focusSignal={focusSignal}
              onStarted={(task) => {
                setTasks((current) => [task, ...current.filter((t) => t.id !== task.id)]);
                select(task.id);
              }}
            />
          )}
        </div>
      </main>
      {editing !== false && (
        <ProjectDialog
          project={editing}
          info={info}
          onAuthError={onAuthError}
          onClose={() => setEditing(false)}
          onSaved={(saved) => {
            setEditing(false);
            setProjects((current) =>
              current.some((item) => item.id === saved.id)
                ? current.map((item) => (item.id === saved.id ? saved : item))
                : [...current, saved],
            );
            chooseProject(saved.id);
          }}
          onDeleted={(id) => {
            setEditing(false);
            setProjects((current) => current.filter((item) => item.id !== id));
            if (project === id) chooseProject(null);
            void refresh();
          }}
        />
      )}
      {settingsOpen && remoteMode && (
        <DeviceSheet
          onClose={() => setSettingsOpen(false)}
          onSignedOut={() => {
            setSettingsOpen(false);
            setBoot("pair");
          }}
        />
      )}
      {settingsOpen && info && !remoteMode && (
        <Settings
          info={info}
          initial={settingsSection}
          onChanged={() => void refresh()}
          onClose={() => setSettingsOpen(false)}
          onAuthError={onAuthError}
          onOpenTask={(id) => {
            setSettingsOpen(false);
            select(id);
          }}
        />
      )}
    </div>
  );
}
