import { useCallback, useEffect, useState } from "react";
import { AuthError, api, clearToken, initToken } from "./api";
import { Composer } from "./Composer";
import { KeyGate } from "./KeyForm";
import { Settings } from "./Settings";
import { Sidebar } from "./Sidebar";
import { TaskView } from "./TaskView";
import type { Info, TaskSummary } from "./types";

const SELECTED_KEY = "kairos.selected";

function readSelected(): string | null {
  try {
    return localStorage.getItem(SELECTED_KEY);
  } catch {
    return null;
  }
}

function writeSelected(id: string | null): void {
  try {
    if (id) localStorage.setItem(SELECTED_KEY, id);
    else localStorage.removeItem(SELECTED_KEY);
  } catch {
    // Not essential.
  }
}

export function App() {
  const [token, setToken] = useState<string | null>(() => initToken());
  const [info, setInfo] = useState<Info | null>(null);
  const [tasks, setTasks] = useState<TaskSummary[]>([]);
  const [selected, setSelected] = useState<string | null>(() => readSelected());
  const [menuOpen, setMenuOpen] = useState(false);
  const [offline, setOffline] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);

  const onAuthError = useCallback(() => {
    clearToken();
    setToken(null);
  }, []);

  const refresh = useCallback(async () => {
    try {
      const [nextInfo, nextTasks] = await Promise.all([api.info(), api.tasks()]);
      setInfo(nextInfo);
      setTasks(nextTasks);
      setOffline(false);
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
      else setOffline(true);
    }
  }, [onAuthError]);

  useEffect(() => {
    if (!token) return;
    void refresh();
    const timer = setInterval(() => void refresh(), 3000);
    return () => clearInterval(timer);
  }, [token, refresh]);

  // Forget a selected task the server no longer knows (e.g. after a restart).
  useEffect(() => {
    if (info && selected && !tasks.some((task) => task.id === selected)) {
      setSelected(null);
      writeSelected(null);
    }
  }, [info, tasks, selected]);

  const select = useCallback((id: string | null) => {
    setSelected(id);
    writeSelected(id);
    setMenuOpen(false);
  }, []);

  const onSummary = useCallback((summary: TaskSummary) => {
    setTasks((current) => current.map((task) => (task.id === summary.id ? summary : task)));
  }, []);

  const onDeleted = useCallback(() => {
    setTasks((current) => current.filter((task) => task.id !== selected));
    select(null);
    void refresh();
  }, [selected, select, refresh]);

  if (!token) {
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

  return (
    <div className={`app ${menuOpen ? "menu-open" : ""}`}>
      <header className="topbar">
        <button
          type="button"
          className="menu-button"
          aria-expanded={menuOpen}
          aria-controls="sidebar"
          onClick={() => setMenuOpen((open) => !open)}
        >
          업무 목록
        </button>
        <span className="brand">
          <span className="mark" aria-hidden="true" />
          Kairos
        </span>
        <span className="topbar-meta">
          {offline ? (
            <span className="chip bad">서버 연결 끊김</span>
          ) : info ? (
            <>
              <span>{info.model}</span>
              <span className={`chip ${info.api_key ? "good" : "attention"}`}>
                {info.api_key ? "API 키 있음" : "API 키 없음"}
              </span>
            </>
          ) : null}
          {info && (
            <button type="button" className="secondary small" onClick={() => setSettingsOpen(true)}>
              설정
            </button>
          )}
        </span>
      </header>
      <div id="sidebar" className="sidebar-wrap">
        <Sidebar tasks={tasks} selected={selected} onSelect={select} />
      </div>
      <main className="main">
        {selected ? (
          <TaskView
            key={selected}
            taskId={selected}
            onAuthError={onAuthError}
            onSummary={onSummary}
            onDeleted={onDeleted}
          />
        ) : info && !info.api_key ? (
          <KeyGate info={info} onChanged={() => void refresh()} />
        ) : (
          <Composer
            info={info}
            onStarted={(task) => {
              setTasks((current) => [task, ...current.filter((t) => t.id !== task.id)]);
              select(task.id);
            }}
          />
        )}
      </main>
      {settingsOpen && info && (
        <Settings info={info} onChanged={() => void refresh()} onClose={() => setSettingsOpen(false)} />
      )}
    </div>
  );
}
