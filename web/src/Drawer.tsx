// 서랍: everything that is not the day's work. 권한 and 연결 up front; 고급 holds the API key,
// the month's spending in won, 기록 (old conversations and ended jobs), the editors for notes
// and procedures, the app's own options, protection and version.

import { useEffect, useRef, useState, type ReactNode } from "react";
import { About } from "./About";
import { AppOptions } from "./AppOptions";
import { Connections } from "./Connections";
import { DATE_GROUPS, dateGroup, displayTitle, formatDateTime } from "./format";
import { Held } from "./Held";
import { Icon, type IconName } from "./icons";
import { KeyForm } from "./KeyForm";
import { NotesEditor } from "./NotesEditor";
import { Permissions } from "./Permissions";
import { Protection } from "./Protection";
import { SkillsEditor } from "./SkillsEditor";
import { Spend } from "./Spend";
import { outcomeLabel } from "./threadView";
import type { Info, TaskSummary } from "./types";
import pretendardLicense from "./fonts/Pretendard-OFL.txt?url";
import gowunLicense from "./fonts/GowunDodum-OFL.txt?url";

export type DrawerPage =
  | "permissions"
  | "connections"
  | "advanced"
  | "key"
  | "usage"
  | "records"
  | "held"
  | "memory"
  | "skills"
  | "app"
  | "security"
  | "about";

const TOP: { id: DrawerPage; label: string }[] = [
  { id: "permissions", label: "권한" },
  { id: "connections", label: "연결" },
  { id: "advanced", label: "고급" },
];

const TITLE: Record<DrawerPage, string> = {
  permissions: "권한",
  connections: "연결",
  advanced: "고급",
  key: "API 키",
  usage: "쓴 돈",
  records: "기록",
  held: "보관함",
  memory: "메모 고치기",
  skills: "배운 방법 고치기",
  app: "앱",
  security: "보호",
  about: "정보",
};

interface Props {
  info: Info | null;
  records: TaskSummary[];
  initial: DrawerPage;
  onClose: () => void;
  onChanged: () => void;
  onAuthError: () => void;
  onOpenRecord: (id: string) => void;
}

export function Drawer({ info, records, initial, onClose, onChanged, onAuthError, onOpenRecord }: Props) {
  const [page, setPage] = useState<DrawerPage>(initial);
  const panel = useRef<HTMLElement>(null);
  const top = TOP.some((entry) => entry.id === page);

  useEffect(() => {
    function onKey(event: KeyboardEvent) {
      if (event.key === "Escape") {
        event.stopPropagation();
        onClose();
      }
    }
    window.addEventListener("keydown", onKey, true);
    panel.current?.focus();
    return () => window.removeEventListener("keydown", onKey, true);
  }, [onClose]);

  const row = (id: DrawerPage, icon: IconName, note?: string) => (
    <li key={id}>
      <button type="button" className="k-drawer-row" onClick={() => setPage(id)}>
        <Icon name={icon} size={18} />
        <span>{TITLE[id]}</span>
        {note && <small>{note}</small>}
        <Icon name="chevron" size={16} />
      </button>
    </li>
  );

  let body: ReactNode = null;
  if (page === "records") {
    body = <Records records={records} onOpen={onOpenRecord} />;
  } else if (page === "advanced") {
    body = (
      <>
        <ul className="k-drawer-rows">
          {row("key", "key", info ? (info.api_key ? "있어요" : "없어요") : undefined)}
          {row("usage", "chart")}
          {row("records", "list", `${records.length}개`)}
          {row("held", "archive")}
          {row("memory", "bookmark")}
          {row("skills", "book")}
          {row("app", "bell")}
          {row("security", "shield")}
          {row("about", "info")}
        </ul>
        <div className="k-drawer-foot">
          <span>
            글꼴: <a href={pretendardLicense} target="_blank" rel="noreferrer">Pretendard</a>,{" "}
            <a href={gowunLicense} target="_blank" rel="noreferrer">고운돋움</a> (SIL OFL 1.1)
          </span>
        </div>
      </>
    );
  } else if (!info) {
    body = <p className="hint">불러오는 중…</p>;
  } else if (page === "held") {
    body = <Held onAuthError={onAuthError} />;
  } else if (page === "permissions") {
    body = <Permissions onAuthError={onAuthError} />;
  } else if (page === "security") {
    body = <Protection info={info} onChanged={onChanged} onAuthError={onAuthError} />;
  } else if (page === "connections") {
    body = <Connections info={info} onChanged={onChanged} onAuthError={onAuthError} />;
  } else if (page === "key") {
    body = (
      <section>
        <h3>Claude API 키</h3>
        <p className="hint">{info.api_key ? "키가 있어요. 바꾸거나 지울 수 있어요." : "키가 없어요. 아래에 넣으면 바로 쓸 수 있어요."}</p>
        <KeyForm info={info} onChanged={onChanged} compact />
      </section>
    );
  } else if (page === "usage") {
    body = <Spend info={info} onAuthError={onAuthError} onOpenTask={onOpenRecord} />;
  } else if (page === "memory") {
    body = <NotesEditor info={info} onAuthError={onAuthError} />;
  } else if (page === "skills") {
    body = <SkillsEditor info={info} onAuthError={onAuthError} />;
  } else if (page === "app") {
    body = <AppOptions info={info} onChanged={onChanged} onAuthError={onAuthError} />;
  } else if (page === "about") {
    body = <About info={info} />;
  }

  return (
    <div className="k-scrim is-on" onMouseDown={(event) => event.target === event.currentTarget && onClose()}>
      <aside className="k-drawer" role="dialog" aria-modal="true" aria-labelledby="k-drawer-title" ref={panel} tabIndex={-1}>
        <header className="k-drawer-head">
          {!top && (
            <button type="button" className="k-icon-btn" onClick={() => setPage("advanced")} aria-label="고급으로 돌아가기">
              <Icon name="arrowLeft" size={18} />
            </button>
          )}
          <h2 id="k-drawer-title">{top ? "서랍" : TITLE[page]}</h2>
          <button type="button" className="k-icon-btn" onClick={onClose} aria-label="닫기" title="닫기 (Esc)">
            <Icon name="x" size={18} />
          </button>
        </header>
        {top && (
          <nav className="k-tabs is-drawer" role="tablist" aria-label="서랍">
            {TOP.map((entry) => (
              <button key={entry.id} type="button" role="tab" aria-selected={page === entry.id} onClick={() => setPage(entry.id)}>
                {entry.label}
              </button>
            ))}
          </nav>
        )}
        <div className="panel-body k-drawer-body">{body}</div>
      </aside>
    </div>
  );
}

function Records({ records, onOpen }: { records: TaskSummary[]; onOpen: (id: string) => void }) {
  if (records.length === 0) return <p className="k-empty">예전 대화도, 끝난 일도 아직 없어요.</p>;
  const now = new Date();
  return (
    <div className="k-records">
      {DATE_GROUPS.map((group) => {
        const list = records.filter((task) => dateGroup(task.created_at, now) === group);
        if (list.length === 0) return null;
        return (
          <section key={group}>
            <h3 className="k-label">{group}</h3>
            <ul>
              {list.map((task) => (
                <li key={task.id}>
                  <button type="button" className="k-record" onClick={() => onOpen(task.id)}>
                    <span className="k-record-title">{displayTitle(task)}</span>
                    <small>
                      <span className="num">{formatDateTime(task.created_at)}</span> · {task.kind === "job" ? "맡은 일" : "예전 대화"} ·{" "}
                      {outcomeLabel(task.status)}
                    </small>
                  </button>
                </li>
              ))}
            </ul>
          </section>
        );
      })}
    </div>
  );
}
