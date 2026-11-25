// 서랍: everything that is not the day's work. 권한 and 연결 up front; 고급 holds the API key,
// spending, older conversations (기록) and the full settings, reusing the existing screens.

import { useEffect, useRef, useState, type ReactNode } from "react";
import { DATE_GROUPS, dateGroup, displayTitle, formatDateTime } from "./format";
import { Icon, type IconName } from "./icons";
import { KeyForm } from "./KeyForm";
import { About } from "./SettingsAbout";
import { SettingsApp } from "./SettingsApp";
import { SettingsConnections } from "./SettingsConnections";
import { SettingsGeneral } from "./SettingsGeneral";
import { SettingsMemory } from "./SettingsMemory";
import { SettingsRemote } from "./SettingsRemote";
import { SettingsRules } from "./SettingsRules";
import { SettingsSecurity } from "./SettingsSecurity";
import { SettingsSkills } from "./SettingsSkills";
import { SettingsUsage } from "./SettingsUsage";
import { outcomeLabel } from "./conversation";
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
  | "memory"
  | "skills"
  | "settings"
  | "app"
  | "remote"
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
  memory: "메모 고치기",
  skills: "배운 방법 고치기",
  settings: "설정",
  app: "앱",
  remote: "휴대폰 연결",
  security: "보안",
  about: "정보",
};

interface Props {
  info: Info | null;
  remote: boolean;
  records: TaskSummary[];
  initial: DrawerPage;
  onClose: () => void;
  onChanged: () => void;
  onAuthError: () => void;
  onOpenRecord: (id: string) => void;
  onClassic: () => void;
  /** A paired phone: shows the device sheet instead of the PC's settings. */
  onDevice: () => void;
}

export function Drawer({ info, remote, records, initial, onClose, onChanged, onAuthError, onOpenRecord, onClassic, onDevice }: Props) {
  const [page, setPage] = useState<DrawerPage>(remote && (initial === "permissions" || initial === "connections") ? "advanced" : initial);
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
          {!remote && row("key", "key", info ? (info.api_key ? "있어요" : "없어요") : undefined)}
          {!remote && row("usage", "chart")}
          {row("records", "list", `${records.length}개`)}
          {!remote && row("memory", "bookmark")}
          {!remote && row("skills", "book")}
          {!remote && row("settings", "sliders")}
          {!remote && row("app", "bell")}
          {!remote && row("remote", "phone")}
          {!remote && row("security", "shield")}
          {!remote && row("about", "info")}
          {remote && (
            <li>
              <button type="button" className="k-drawer-row" onClick={onDevice}>
                <Icon name="phone" size={18} />
                <span>이 기기</span>
                <Icon name="chevron" size={16} />
              </button>
            </li>
          )}
        </ul>
        <div className="k-drawer-foot">
          <button type="button" className="k-link" onClick={onClassic}>
            예전 화면으로 보기
          </button>
          <span>
            글꼴: <a href={pretendardLicense} target="_blank" rel="noreferrer">Pretendard</a>,{" "}
            <a href={gowunLicense} target="_blank" rel="noreferrer">고운돋움</a> (SIL OFL 1.1)
          </span>
        </div>
      </>
    );
  } else if (!info) {
    body = <p className="hint">불러오는 중…</p>;
  } else if (page === "permissions") {
    body = <SettingsRules onAuthError={onAuthError} />;
  } else if (page === "security") {
    body = <SettingsSecurity info={info} onChanged={onChanged} onAuthError={onAuthError} />;
  } else if (page === "connections") {
    body = <SettingsConnections info={info} onChanged={onChanged} onAuthError={onAuthError} />;
  } else if (page === "key") {
    body = (
      <section>
        <h3>Claude API 키</h3>
        <p className="hint">{info.api_key ? "키가 있어요. 바꾸거나 지울 수 있어요." : "키가 없어요. 아래에 넣으면 바로 쓸 수 있어요."}</p>
        <KeyForm info={info} onChanged={onChanged} compact />
      </section>
    );
  } else if (page === "usage") {
    body = <SettingsUsage onAuthError={onAuthError} onOpenTask={onOpenRecord} />;
  } else if (page === "memory") {
    body = <SettingsMemory info={info} onAuthError={onAuthError} />;
  } else if (page === "skills") {
    body = <SettingsSkills info={info} onAuthError={onAuthError} />;
  } else if (page === "settings") {
    body = <SettingsGeneral info={info} onChanged={onChanged} onAuthError={onAuthError} />;
  } else if (page === "app") {
    body = <SettingsApp info={info} onChanged={onChanged} onAuthError={onAuthError} />;
  } else if (page === "remote") {
    body = <SettingsRemote onAuthError={onAuthError} />;
  } else if (page === "about") {
    body = <About info={info} onChanged={onChanged} onAuthError={onAuthError} />;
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
            {TOP.filter((entry) => !remote || entry.id === "advanced").map((entry) => (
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
  if (records.length === 0) return <p className="k-empty">예전 대화가 없어요.</p>;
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
                      <span className="num">{formatDateTime(task.created_at)}</span> · {outcomeLabel(task.status)}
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
