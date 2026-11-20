import { useMemo, useRef, useState } from "react";
import { DATE_GROUPS, dateGroup, sidebarMark, titleOf, type DateGroup } from "./format";
import { Icon } from "./icons";
import type { Info, TaskSummary } from "./types";

interface Props {
  tasks: TaskSummary[];
  selected: string | null;
  info: Info | null;
  offline: boolean;
  onSelect: (id: string | null) => void;
  onNew: () => void;
  onToggle: () => void;
  onSettings: () => void;
}

export function Sidebar({ tasks, selected, info, offline, onSelect, onNew, onToggle, onSettings }: Props) {
  const [query, setQuery] = useState("");
  const search = useRef<HTMLInputElement>(null);

  const groups = useMemo(() => {
    const needle = query.trim().toLowerCase();
    const shown = needle ? tasks.filter((task) => task.prompt.toLowerCase().includes(needle)) : tasks;
    const now = new Date();
    const byGroup = new Map<DateGroup, TaskSummary[]>();
    for (const task of shown) {
      const group = dateGroup(task.created_at, now);
      byGroup.set(group, [...(byGroup.get(group) ?? []), task]);
    }
    return DATE_GROUPS.filter((group) => byGroup.has(group)).map((group) => ({
      group,
      tasks: byGroup.get(group) ?? [],
    }));
  }, [tasks, query]);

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

      <button type="button" className="new-chat" onClick={onNew}>
        <Icon name="plus" />
        <span>새 대화</span>
        <kbd aria-hidden="true">Ctrl+Shift+O</kbd>
      </button>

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
          placeholder="대화 검색"
          aria-label="대화 검색"
          spellCheck={false}
        />
      </div>

      <div className="conversations">
        {tasks.length === 0 ? (
          <p className="empty">아직 대화가 없습니다. 맡긴 업무는 앱을 다시 열어도 여기에 남습니다.</p>
        ) : groups.length === 0 ? (
          <p className="empty">검색 결과가 없습니다.</p>
        ) : (
          groups.map(({ group, tasks: rows }) => (
            <section key={group} aria-label={group}>
              <h2 className="group-title">{group}</h2>
              <ul>
                {rows.map((task) => {
                  const mark = sidebarMark(task.status);
                  return (
                    <li key={task.id}>
                      <button
                        type="button"
                        className={`conv-row ${selected === task.id ? "current" : ""}`}
                        aria-current={selected === task.id ? "page" : undefined}
                        onClick={() => onSelect(task.id)}
                        title={titleOf(task.prompt)}
                      >
                        <span className="conv-title">{titleOf(task.prompt)}</span>
                        {mark && (
                          <span className={`dot ${mark.tone} ${mark.pulse ? "pulse-dot" : ""}`} role="img" aria-label={mark.label} title={mark.label} />
                        )}
                      </button>
                    </li>
                  );
                })}
              </ul>
            </section>
          ))
        )}
      </div>

      <div className="side-foot">
        <button type="button" className="settings-button" onClick={onSettings} disabled={!info}>
          <Icon name="gear" />
          <span>설정</span>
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
