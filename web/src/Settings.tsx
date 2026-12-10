// 설정: everything that is not the day's work, in one place. On a wide or medium screen a large
// panel with the list of pages on the left and the page on the right; on a phone the list
// pushes into the page, with a back arrow. What Kairos keeps about him is the 기억 view.

import { useEffect, useRef, useState, type ReactNode } from "react";
import { About } from "./About";
import { AppOptions } from "./AppOptions";
import { Connections } from "./Connections";
import { HistoryControls } from "./Erase";
import { DATE_GROUPS, dateGroup, displayTitle, formatDateTime } from "./format";
import { ExtensionsSettings } from "./Extensions";
import { Held } from "./Held";
import { Icon, type IconName } from "./icons";
import { Initiative } from "./Initiative";
import { KeyForm } from "./KeyForm";
import { ModelBudget, type LimitField } from "./ModelBudget";
import { Permissions } from "./Permissions";
import { Protection } from "./Protection";
import { PageSkeleton } from "./Skeleton";
import { Spend } from "./Spend";
import { outcomeLabel } from "./threadView";
import type { Info, TaskSummary } from "./types";

export type SettingsPage =
  | "permissions"
  | "connections"
  | "budget"
  | "initiative"
  | "extensions"
  | "key"
  | "usage"
  | "records"
  | "held"
  | "app"
  | "security"
  | "about";

interface Entry {
  id: SettingsPage;
  label: string;
  icon: IconName;
}

const GROUPS: { label: string; pages: Entry[] }[] = [
  {
    label: "일하는 방식",
    pages: [
      { id: "permissions", label: "권한", icon: "shield" },
      { id: "connections", label: "연결", icon: "plug" },
      { id: "budget", label: "모델과 예산", icon: "cpu" },
      { id: "initiative", label: "먼저 제안", icon: "today" },
      { id: "extensions", label: "확장", icon: "blocks" },
    ],
  },
  {
    label: "계정",
    pages: [
      { id: "key", label: "API 키", icon: "key" },
      { id: "usage", label: "쓴 돈", icon: "coin" },
    ],
  },
  {
    label: "보관",
    pages: [
      { id: "records", label: "지난 기록", icon: "history" },
      { id: "held", label: "보관함", icon: "archive" },
    ],
  },
  {
    label: "앱",
    pages: [
      { id: "app", label: "앱과 알림", icon: "app" },
      { id: "security", label: "보호", icon: "lock" },
      { id: "about", label: "정보", icon: "info" },
    ],
  },
];

const ENTRIES = GROUPS.flatMap((group) => group.pages);
const TITLE = Object.fromEntries(ENTRIES.map((entry) => [entry.id, entry.label])) as Record<SettingsPage, string>;

/** One line under each page's title. */
function subOf(page: SettingsPage, info: Info | null): string {
  switch (page) {
    case "permissions":
      return "묻지 않고 하는 일, 항상 먼저 묻는 일, 허락해 둔 것.";
    case "connections":
      return "Kairos가 쓸 수 있게 연결해 둔 서비스. 연결은 여기서만 변경 가능.";
    case "budget":
      return "대화와 맡긴 일 모두 이 모델 사용.";
    case "initiative":
      return "정해 둔 시간에 목표를 보고 다음 할 일 제안.";
    case "extensions":
      return "대화에서 요청해 추가한 화면 카드, 자동화, 배운 방법.";
    case "key":
      return info?.api_key ? "키 있음. 바꾸거나 지우기 가능." : "키 없음. 넣으면 바로 사용 가능.";
    case "usage":
      return "이번 달과 오늘, 날짜별로 쓴 돈.";
    case "records":
      return "예전 대화와 끝난 일. 누르면 어떻게 했는지 표시. 대화 기록 삭제도 가능.";
    case "held":
      return "지우는 대신 넣어 둔 파일. 30일 동안 되돌리기 가능.";
    case "app":
      return "부르는 말, 창과 시작, 빠른 입력, 음성 입력, 알림.";
    case "security":
      return "보호되는 위치, 명령 검토, 바뀐 파일 확인.";
    case "about":
      return "버전과 업데이트, 데이터 폴더, 단축키.";
  }
}

interface Props {
  info: Info | null;
  records: TaskSummary[];
  /** The page to open on; none opens the list (a phone) or the first page. */
  initial: SettingsPage | null;
  /** Opened to raise a limit: 모델과 예산 puts the focus on that limit. */
  focusLimit?: LimitField | null;
  phone: boolean;
  onClose: () => void;
  onChanged: () => void;
  onAuthError: () => void;
  onOpenRecord: (id: string) => void;
}

export function Settings({ info, records, initial, focusLimit = null, phone, onClose, onChanged, onAuthError, onOpenRecord }: Props) {
  const [chosen, setChosen] = useState<SettingsPage | null>(initial);
  const panel = useRef<HTMLDivElement>(null);
  const heading = useRef<HTMLHeadingElement>(null);
  const pushed = useRef(false);
  const close = useRef(onClose);
  close.current = onClose;
  // On a phone no page means the list; elsewhere the list stays beside the first page.
  const page: SettingsPage | null = chosen ?? (phone ? null : "permissions");

  // Once per opening: Esc closes, the panel takes the focus, and the focus goes back after.
  useEffect(() => {
    function onKey(event: KeyboardEvent) {
      // A dialog of a page (a connection's) or an open menu handles its own Esc first.
      if (event.key === "Escape" && !document.querySelector(".k-settings .overlay, .k-settings [data-own-escape]")) {
        event.stopPropagation();
        close.current();
      }
    }
    window.addEventListener("keydown", onKey, true);
    const before = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    panel.current?.focus();
    return () => {
      window.removeEventListener("keydown", onKey, true);
      before?.focus();
    };
  }, []);

  // On a phone a pushed page takes the focus, so a screen reader starts at its title.
  useEffect(() => {
    if (phone && pushed.current) heading.current?.focus();
    pushed.current = false;
  }, [page, phone]);

  const go = (next: SettingsPage | null) => {
    pushed.current = true;
    setChosen(next);
  };

  const note = (id: SettingsPage): string | null => {
    if (id === "key" && info && !info.api_key) return "없음";
    if (id === "records" && records.length > 0) return `${records.length}`;
    return null;
  };

  const nav = (
    <nav className="k-snav" aria-label="설정 목록">
      {!phone && <h2 className="k-snav-title">설정</h2>}
      {GROUPS.map((group) => (
        <div key={group.label} className="k-snav-group" role="group" aria-label={group.label}>
          <span className="k-snav-label">{group.label}</span>
          {/* On a phone the pages read as an inset grouped list */}
          <div className={phone ? "k-snav-items k-group" : "k-snav-items"}>
            {group.pages.map((entry) => {
              const extra = note(entry.id);
              return (
                <button
                  key={entry.id}
                  type="button"
                  className="k-snav-item"
                  aria-current={!phone && page === entry.id ? "page" : undefined}
                  onClick={() => go(entry.id)}
                >
                  <Icon name={entry.icon} size={18} />
                  <span>{entry.label}</span>
                  {extra && <small className={entry.id === "key" ? "is-turn" : "num"}>{extra}</small>}
                  {phone && <Icon name="chevron" size={16} />}
                </button>
              );
            })}
          </div>
        </div>
      ))}
    </nav>
  );

  const closeButton = (
    <button type="button" className="k-icon-btn" onClick={onClose} aria-label="설정 닫기" title="닫기 (Esc)">
      <Icon name="x" size={18} />
    </button>
  );

  let body: ReactNode = null;
  if (page === "records") {
    body = info ? (
      <>
        <Records records={records} onOpen={onOpenRecord} />
        <HistoryControls onChanged={onChanged} onAuthError={onAuthError} />
      </>
    ) : (
      <PageSkeleton />
    );
  } else if (page === "permissions") {
    body = <Permissions onAuthError={onAuthError} />;
  } else if (page === "held") {
    body = <Held onAuthError={onAuthError} />;
  } else if (page === "budget") {
    body = (
      <ModelBudget
        onChanged={onChanged}
        onAuthError={onAuthError}
        onOpenSpend={() => go("usage")}
        focusLimit={initial === "budget" ? focusLimit : null}
      />
    );
  } else if (page === "initiative") {
    body = <Initiative onChanged={onChanged} onAuthError={onAuthError} />;
  } else if (page === "extensions") {
    body = <ExtensionsSettings onAuthError={onAuthError} />;
  } else if (page && !info) {
    body = <PageSkeleton />;
  } else if (info && page === "security") {
    body = <Protection info={info} onChanged={onChanged} onAuthError={onAuthError} />;
  } else if (info && page === "connections") {
    body = <Connections info={info} onChanged={onChanged} onAuthError={onAuthError} />;
  } else if (info && page === "key") {
    body = <KeyForm info={info} onChanged={onChanged} />;
  } else if (info && page === "usage") {
    body = <Spend info={info} onAuthError={onAuthError} onOpenTask={onOpenRecord} onOpenLimits={() => go("budget")} />;
  } else if (info && page === "app") {
    body = <AppOptions info={info} onChanged={onChanged} onAuthError={onAuthError} />;
  } else if (info && page === "about") {
    body = <About info={info} onChanged={onChanged} onAuthError={onAuthError} />;
  }

  const pageView = page && (
    <section className="k-spage" aria-labelledby="k-spage-title" key={page}>
      <header className="k-spage-head">
        {phone && (
          <button type="button" className="k-icon-btn" onClick={() => go(null)} aria-label="설정 목록으로">
            <Icon name="arrowLeft" size={18} />
          </button>
        )}
        <div className="k-spage-titles">
          <h2 id="k-spage-title" ref={heading} tabIndex={-1}>
            {TITLE[page]}
          </h2>
          <p>{subOf(page, info)}</p>
        </div>
        {closeButton}
      </header>
      <div className="panel-body k-spage-body">{body}</div>
    </section>
  );

  return (
    <div className="k-scrim is-on is-center" onMouseDown={(event) => event.target === event.currentTarget && onClose()}>
      <div
        className={`k-settings ${phone ? "is-phone" : ""} ${phone && page ? "is-pushed" : ""}`}
        role="dialog"
        aria-modal="true"
        aria-label="설정"
        ref={panel}
        tabIndex={-1}
      >
        {phone ? (
          page ? (
            pageView
          ) : (
            <div className="k-slist">
              <header className="k-spage-head">
                <div className="k-spage-titles">
                  <h2>설정</h2>
                </div>
                {closeButton}
              </header>
              {nav}
            </div>
          )
        ) : (
          <>
            {nav}
            {pageView}
          </>
        )}
      </div>
    </div>
  );
}

function Records({ records, onOpen }: { records: TaskSummary[]; onOpen: (id: string) => void }) {
  if (records.length === 0) return <p className="k-group k-group-empty">예전 대화도, 끝난 일도 아직 없음.</p>;
  const now = new Date();
  return (
    <div className="k-records">
      {DATE_GROUPS.map((group) => {
        const list = records.filter((task) => dateGroup(task.created_at, now) === group);
        if (list.length === 0) return null;
        return (
          <section key={group}>
            <h3>{group}</h3>
            <ul className="k-group">
              {list.map((task) => (
                <li key={task.id}>
                  <button type="button" className="k-record" onClick={() => onOpen(task.id)}>
                    <span className="k-record-main">
                      <span className="k-record-title">{displayTitle(task)}</span>
                      <small>
                        <span className="num">{formatDateTime(task.created_at)}</span> · {task.kind === "job" ? "맡은 일" : "예전 대화"} ·{" "}
                        {outcomeLabel(task.status)}
                      </small>
                    </span>
                    <Icon name="chevron" size={16} />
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
