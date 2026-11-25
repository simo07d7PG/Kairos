import { useEffect, useMemo, useRef, useState } from "react";
import { api, isRemote } from "./api";
import { DATE_GROUPS, dateGroup, displayTitle, sidebarMark, type DateGroup } from "./format";
import { Icon } from "./icons";
import { originTag } from "./proactiveFormat";
import { switchShell } from "./shell";
import { splitMatches } from "./textmatch";
import type { Info, Project, SearchHit, TaskSummary } from "./types";

interface Props {
  tasks: TaskSummary[];
  projects: Project[];
  /** The project whose conversations are listed; null shows all. */
  project: string | null;
  selected: string | null;
  info: Info | null;
  offline: boolean;
  onSelect: (id: string | null, find?: string) => void;
  onProject: (id: string | null) => void;
  onNewProject: () => void;
  onEditProject: (project: Project) => void;
  onRename: (id: string, title: string) => Promise<void>;
  onNew: () => void;
  onToggle: () => void;
  /** Opens the settings, optionally at the 정보 section. */
  onSettings: (section?: "about") => void;
  /** The main area shows the conversation, the 할 일 list or the 예약 list. */
  view: "chat" | "backlog" | "schedules";
  onView: (view: "backlog" | "schedules") => void;
}

const SEARCH_DELAY_MS = 250;

/** Highlights the matches of the query in a snippet or title. */
export function Highlighted({ text, query }: { text: string; query: string }) {
  return (
    <>
      {splitMatches(text, query).map((part, index) =>
        part.hit ? (
          <mark key={index} className="hit">
            {part.text}
          </mark>
        ) : (
          part.text
        ),
      )}
    </>
  );
}

type SearchState = { query: string; hits: SearchHit[] | null; failed: boolean };

function useSearch(query: string): SearchState {
  const [state, setState] = useState<SearchState>({ query: "", hits: null, failed: false });
  useEffect(() => {
    const wanted = query.trim();
    if (!wanted) {
      setState({ query: "", hits: null, failed: false });
      return;
    }
    let cancelled = false;
    const timer = setTimeout(() => {
      api
        .search(wanted)
        .then((hits) => {
          if (!cancelled) setState({ query: wanted, hits, failed: false });
        })
        .catch(() => {
          if (!cancelled) setState({ query: wanted, hits: null, failed: true });
        });
    }, SEARCH_DELAY_MS);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [query]);
  return state;
}

export function Sidebar({
  tasks,
  projects,
  project,
  selected,
  info,
  offline,
  onSelect,
  onProject,
  onNewProject,
  onEditProject,
  onRename,
  onNew,
  onToggle,
  onSettings,
  view,
  onView,
}: Props) {
  const [query, setQuery] = useState("");
  const [renaming, setRenaming] = useState<string | null>(null);
  const search = useRef<HTMLInputElement>(null);
  const found = useSearch(query);
  // A paired phone sees conversations and the 할 일 list; schedules, projects and settings are the PC's.
  const remote = isRemote();

  const inProject = useMemo(
    () => (project ? tasks.filter((task) => task.project_id === project) : tasks),
    [tasks, project],
  );
  const byId = useMemo(() => new Map(tasks.map((task) => [task.id, task])), [tasks]);

  const sections = useMemo(() => {
    const now = new Date();
    const starred = inProject.filter((task) => task.starred);
    const byGroup = new Map<DateGroup, TaskSummary[]>();
    for (const task of inProject) {
      if (task.starred) continue;
      const group = dateGroup(task.created_at, now);
      byGroup.set(group, [...(byGroup.get(group) ?? []), task]);
    }
    const dated = DATE_GROUPS.filter((group) => byGroup.has(group)).map((group) => ({
      group: group as string,
      tasks: byGroup.get(group) ?? [],
    }));
    return starred.length > 0 ? [{ group: "즐겨찾기", tasks: starred }, ...dated] : dated;
  }, [inProject]);

  const searching = query.trim() !== "";
  const hits = (found.hits ?? []).filter((hit) => !project || byId.get(hit.task_id)?.project_id === project);
  const currentProject = projects.find((item) => item.id === project) ?? null;

  function row(task: TaskSummary) {
    const mark = sidebarMark(task.status);
    const title = displayTitle(task);
    if (renaming === task.id) {
      return (
        <RenameInput
          initial={title}
          onDone={async (value) => {
            setRenaming(null);
            if (value !== null && value !== title) await onRename(task.id, value);
          }}
        />
      );
    }
    return (
      <button
        type="button"
        className={`conv-row ${selected === task.id && view === "chat" ? "current" : ""}`}
        aria-current={selected === task.id && view === "chat" ? "page" : undefined}
        onClick={() => onSelect(task.id)}
        onDoubleClick={remote ? undefined : () => setRenaming(task.id)}
        title={remote ? title : `${title}\n(두 번 눌러 이름 바꾸기)`}
      >
        {task.starred && <Icon name="star" size={13} filled />}
        {originTag(task.origin) && (
          <span className={`origin-tag ${task.origin}`} title={originTag(task.origin)?.title}>
            {originTag(task.origin)?.label}
          </span>
        )}
        <span className="conv-title">{title}</span>
        {mark && <span className={`dot ${mark.tone} ${mark.pulse ? "pulse-dot" : ""}`} role="img" aria-label={mark.label} title={mark.label} />}
      </button>
    );
  }

  return (
    <nav className="sidebar" aria-label="대화">
      <div className="side-head">
        <span className="brand">
          <span className="mark" aria-hidden="true" />
          Kairos
        </span>
        <button
          type="button"
          className="icon-button"
          onClick={onToggle}
          aria-label="사이드바 접기"
          title="사이드바 접기"
        >
          <Icon name="sidebar" />
        </button>
      </div>

      <ProjectSwitcher
        projects={projects}
        tasks={tasks}
        project={project}
        onProject={onProject}
        onNewProject={remote ? null : onNewProject}
      />

      <button type="button" className="new-chat" onClick={onNew}>
        <Icon name="plus" />
        <span>새 대화</span>
        {!remote && <kbd aria-hidden="true">Ctrl+Shift+O</kbd>}
      </button>

      <div className="side-nav" role="group" aria-label="Kairos가 스스로 하는 일">
        <button type="button" className={`side-nav-button ${view === "backlog" ? "current" : ""}`} aria-current={view === "backlog" ? "page" : undefined} onClick={() => onView("backlog")}>
          <Icon name="list" size={16} />
          <span className="grow-text">할 일</span>
          {(info?.backlog_suggested ?? 0) > 0 && (
            <span className="badge" role="img" aria-label={`새 제안 ${info?.backlog_suggested}개`}>
              {info?.backlog_suggested}
            </span>
          )}
        </button>
        {!remote && (
          <button type="button" className={`side-nav-button ${view === "schedules" ? "current" : ""}`} aria-current={view === "schedules" ? "page" : undefined} onClick={() => onView("schedules")}>
            <Icon name="clock" size={16} />
            <span className="grow-text">예약</span>
          </button>
        )}
      </div>

      <div className="search">
        <Icon name="search" size={16} />
        <input
          ref={search}
          type="search"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Escape" && query) {
              event.stopPropagation();
              setQuery("");
            }
          }}
          placeholder="대화 검색 (제목·내용)"
          aria-label="대화 검색"
          spellCheck={false}
        />
      </div>

      <div className="conversations">
        {searching ? (
          found.failed ? (
            <p className="empty">검색하지 못했습니다. 잠시 뒤 다시 시도하세요.</p>
          ) : found.hits === null || found.query !== query.trim() ? (
            <p className="empty">검색 중…</p>
          ) : hits.length === 0 ? (
            <p className="empty">검색 결과가 없습니다.</p>
          ) : (
            <ul className="hits" aria-label="검색 결과">
              {hits.map((hit) => (
                <li key={hit.task_id}>
                  <button
                    type="button"
                    className={`hit-row ${selected === hit.task_id ? "current" : ""}`}
                    onClick={() => onSelect(hit.task_id, found.query)}
                  >
                    <span className="hit-title">
                      <Highlighted text={byId.get(hit.task_id) ? displayTitle(byId.get(hit.task_id) as TaskSummary) : hit.title} query={found.query} />
                    </span>
                    {hit.field !== "title" && (
                      <span className="hit-snippet">
                        <Highlighted text={hit.snippet} query={found.query} />
                      </span>
                    )}
                  </button>
                </li>
              ))}
            </ul>
          )
        ) : tasks.length === 0 ? (
          <p className="empty">아직 대화가 없습니다. 맡긴 업무는 앱을 다시 열어도 여기에 남습니다.</p>
        ) : sections.length === 0 ? (
          <p className="empty">이 프로젝트에는 아직 대화가 없습니다.</p>
        ) : (
          sections.map(({ group, tasks: rows }) => (
            <section key={group} aria-label={group}>
              <h2 className="group-title">{group}</h2>
              <ul>
                {rows.map((task) => (
                  <li key={task.id}>{row(task)}</li>
                ))}
              </ul>
            </section>
          ))
        )}
      </div>

      <div className="side-foot">
        {currentProject && !remote && (
          <button type="button" className="settings-button" onClick={() => onEditProject(currentProject)}>
            <Icon name="pencil" />
            <span className="grow-text">프로젝트 설정</span>
          </button>
        )}
        {info?.update_available && !remote && (
          <button type="button" className="settings-button update-note" onClick={() => onSettings("about")}>
            <Icon name="info" />
            <span className="grow-text">새 버전 {info.update_available}</span>
          </button>
        )}
        <button type="button" className="settings-button" onClick={() => onSettings()} disabled={!info}>
          <Icon name={remote ? "phone" : "gear"} />
          <span>{remote ? "이 기기" : "설정"}</span>
        </button>
        <button type="button" className="settings-button" onClick={() => switchShell("new")}>
          <Icon name="arrowRight" />
          <span>새 화면으로</span>
        </button>
        <p className="side-status" aria-live="polite">
          {offline ? (
            <span className="bad-text">서버 연결 끊김</span>
          ) : info ? (
            <>
              <span className="model" title={info.model}>
                {info.model}
              </span>
              <span className={`key-state ${info.api_key ? "good" : "attention"}`}>
                <span className="dot-small" aria-hidden="true" />
                {info.api_key ? "API 키 있음" : "API 키 없음"}
              </span>
            </>
          ) : null}
        </p>
      </div>
    </nav>
  );
}

function RenameInput({ initial, onDone }: { initial: string; onDone: (value: string | null) => void }) {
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
      className="rename-input"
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

function ProjectSwitcher({
  projects,
  tasks,
  project,
  onProject,
  onNewProject,
}: {
  projects: Project[];
  tasks: TaskSummary[];
  project: string | null;
  onProject: (id: string | null) => void;
  /** Absent for a paired phone, which cannot make projects. */
  onNewProject: (() => void) | null;
}) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const current = projects.find((item) => item.id === project) ?? null;

  useEffect(() => {
    if (!open) return;
    function onKey(event: KeyboardEvent) {
      if (event.key === "Escape") {
        event.stopPropagation();
        setOpen(false);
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

  const count = (id: string) => tasks.filter((task) => task.project_id === id).length;
  const pick = (id: string | null) => {
    setOpen(false);
    onProject(id);
  };

  return (
    <div className="project-switcher" ref={root}>
      <button
        type="button"
        className="project-button"
        aria-haspopup="listbox"
        aria-expanded={open}
        onClick={() => setOpen((value) => !value)}
        title={current?.instructions ? "이 프로젝트의 지침이 새 대화에 적용됩니다" : undefined}
      >
        <Icon name="folder" size={16} />
        <span className="project-name">{current ? current.name : "전체"}</span>
        <Icon name="chevron" size={14} />
      </button>
      {open && (
        <div className="menu project-menu" role="listbox" aria-label="프로젝트">
          <button type="button" role="option" aria-selected={project === null} onClick={() => pick(null)}>
            <span className="grow-text">전체</span>
            <span className="count">{tasks.length}</span>
          </button>
          {projects.map((item) => (
            <button key={item.id} type="button" role="option" aria-selected={project === item.id} onClick={() => pick(item.id)}>
              <Icon name="folder" size={15} />
              <span className="grow-text">{item.name}</span>
              <span className="count">{count(item.id)}</span>
            </button>
          ))}
          {onNewProject && (
            <>
              <div className="menu-sep" />
              <button
                type="button"
                onClick={() => {
                  setOpen(false);
                  onNewProject();
                }}
              >
                <Icon name="plus" size={15} /> 새 프로젝트…
              </button>
            </>
          )}
        </div>
      )}
    </div>
  );
}
