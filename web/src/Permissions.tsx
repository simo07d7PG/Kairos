// 권한: every kind of act Kairos takes, in one of three places. 묻지 않기: done without a card.
// 묻기: a card every time. 허락한 것: grants he gave, on a card ("이런 건 앞으로 묻지 말고") or here
// for one connected tool; each grant covers one narrow act, expires and counts its uses. He
// moves a kind with the row's 옮기기 menu or a section's 추가 list; moving to 묻지 않기 and
// taking a grant back ask once more. What cannot be undone always asks and cannot move, and
// the menu says why. Every move writes the settings the agent reads and is kept in a history.

import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { particle, useAddress } from "./address";
import { AuthError, api } from "./api";
import { formatDateTime } from "./format";
import { Icon, type IconName } from "./icons";
import { LinesSkeleton } from "./Skeleton";
import type { FlagChange, FlagView, GrantChange, PermissionsView, RuleSpec, ToolChoice } from "./types";
import { useDismiss } from "./useDismiss";

type Place = "allow" | "ask" | "granted";

/** What a grant lets Kairos do, as one sentence. */
export function grantSentence(rule: RuleSpec): string {
  switch (rule.kind) {
    case "mcp":
      return `연결된 서비스 ‘${rule.server}’의 ‘${rule.tool}’는 묻지 않고 해요.`;
    case "shell":
      return `‘${rule.words.join(" ")}’(으)로 시작하는 한 줄짜리 명령은 묻지 않고 실행해요.`;
    case "wsl_shell":
      return `WSL bash에서 ‘${rule.words.join(" ")}’(으)로 시작하는 한 줄짜리 명령은 묻지 않고 실행해요.`;
    default:
      return "이 일은 묻지 않고 해요.";
  }
}

const SECTIONS: { place: Place; title: string; icon: IconName; lead: string }[] = [
  { place: "allow", title: "묻지 않기", icon: "check", lead: "카드 없이 바로 해요." },
  { place: "ask", title: "묻기", icon: "ask", lead: "할 때마다 카드로 먼저 여쭤봐요." },
  {
    place: "granted",
    title: "허락한 것",
    icon: "stamp",
    lead: "카드에서 ‘이런 건 앞으로 묻지 말고’를 고르셨거나 여기서 허락하신 일이에요. 기한이 있고, 웹 페이지나 문서를 읽은 뒤에는 허락이 있어도 다시 여쭤봐요.",
  },
];

const PLACE_NAME: Record<Place, string> = { allow: "묻지 않기", ask: "묻기", granted: "허락한 것" };

const KIND_ICON: Record<string, IconName> = {
  files: "folder",
  shell: "terminal",
  send: "send",
  publish: "upload",
  desktop: "monitor",
  memory: "book",
  payment: "coin",
  system_settings: "gear",
  delete: "trash",
  erase_history: "history",
};

const MODE_NAME: Record<string, Record<string, string>> = {
  desktop: { ask_once: "일마다 처음 한 번", ask: "누를 때마다" },
  memory: { guarded: "웹 페이지·문서를 읽은 뒤에만", ask: "저장할 때마다" },
  service: { read_only: "바꾸는 도구만", ask: "읽는 도구까지 모두" },
};

/** Why a kind cannot go somewhere, as the menu says it. */
const BLOCKED: Record<string, string> = {
  irreversible: "되돌릴 수 없는 일이라 늘 여쭤봐요.",
  reversible: "결과 보고의 ‘되돌리기’로 돌릴 수 있어서 묻지 않아요.",
  narrow: "허락은 한 가지 일만 덮어요. 늘 묻지 않으려면 그 서비스 전체를 옮겨 주세요.",
  on_card: "명령은 그 명령을 여쭙는 카드에서 허락하실 수 있어요.",
  job_only: "카드에서 그 일을 하는 동안만 허락하실 수 있어요.",
  pick_tool: "허락할 도구를 골라요.",
};

const GRANT_ACTION: Record<string, string> = {
  granted: "허락함",
  revoked: "거둠",
  expired: "기한이 지남",
  migrated: "예전 규칙에서 옮김",
  dropped: "예전 규칙을 옮기지 않음",
};

interface Words {
  name: string;
  what: string;
}

function grantWords(rule: RuleSpec): Words {
  switch (rule.kind) {
    case "mcp":
      return {
        name: `‘${rule.server}’의 ${rule.tool}`,
        what: rule.recipients.length > 0 ? `${rule.recipients.join(", ")}에게 할 때만 묻지 않고 해요.` : "누구에게 하든 묻지 않고 해요.",
      };
    case "shell":
      return { name: `‘${rule.words.join(" ")}’로 시작하는 명령`, what: "한 줄짜리 명령만 묻지 않고 실행해요." };
    case "wsl_shell":
      return { name: `WSL ‘${rule.words.join(" ")}’로 시작하는 명령`, what: "WSL bash의 한 줄짜리 명령만 묻지 않고 실행해요." };
    default:
      return { name: "허락", what: grantSentence(rule) };
  }
}

function kindWords(flag: FlagView, address: string): Words {
  const asks = flag.place === "ask";
  switch (flag.kind) {
    case "service": {
      const service = flag.service ?? "";
      const what =
        flag.place === "allow"
          ? "이 서비스의 도구는 바꾸는 것까지 모두 묻지 않고 써요."
          : flag.mode === "ask"
            ? "읽기만 하는 도구까지 쓸 때마다 여쭤봐요."
            : "읽기만 하는 도구는 바로 쓰고, 무언가 바꾸는 도구는 여쭤봐요.";
      return { name: `‘${service}’ 서비스`, what };
    }
    case "grant":
      return flag.grant ? grantWords(flag.grant.rule) : { name: flag.id, what: "" };
    default:
      break;
  }
  switch (flag.id) {
    case "files":
      return { name: "파일 정리와 고치기", what: "옮기기, 이름 바꾸기, 복사, 폴더 만들기, 글 파일 고치기예요. 지울 때는 보관함에 넣어요." };
    case "shell":
      return {
        name: "그 밖의 명령 실행",
        what: asks ? "모든 명령을 실행하기 전에 여쭤봐요." : "보내기·게시·결제·설정 바꾸기로 보이지 않는 명령은 바로 실행해요.",
      };
    case "send":
      return { name: "밖으로 보내는 명령", what: "git push, 업로드, 메일 보내기처럼 컴퓨터 밖으로 나가는 명령이에요." };
    case "publish":
      return { name: "게시·배포하는 명령", what: "npm publish, 릴리스나 PR 만들기처럼 공개하는 명령이에요." };
    case "desktop":
      return { name: "화면 조작", what: "마우스와 키보드로 앱을 다뤄요. 비밀번호·결제 창에서는 늘 여쭤봐요." };
    case "memory":
      return { name: "기억·스킬·약속 저장", what: "알게 된 것, 일하는 방법, 나중에 할 일을 적어 둬요. 바뀐 기록이 남아요." };
    case "payment":
      return { name: "결제", what: "결제하는 명령은 여쭤보고, 화면의 결제 버튼은 누르지 않아요." };
    case "system_settings":
      return { name: "컴퓨터 설정 바꾸기", what: "프로그램 설치, 서비스·레지스트리·전원 같은 설정이에요." };
    case "delete":
      return { name: "영영 지우기", what: `명령으로 지우지 않고 보관함에 넣어요. 보관함을 비우는 건 ${address}만 할 수 있어요.` };
    case "erase_history":
      return { name: "대화 기록 지우기", what: "부탁하시면 카드로 한 번 더 여쭤봐요. 지운 기록은 하루 동안 되살릴 수 있어요." };
    default:
      return { name: flag.id, what: "" };
  }
}

function flagIcon(flag: FlagView): IconName {
  if (flag.kind === "service") return "plug";
  if (flag.kind === "grant") return "key";
  return KIND_ICON[flag.id] ?? "shield";
}

function modeNames(flag: FlagView): Record<string, string> {
  return MODE_NAME[flag.kind === "service" ? "service" : flag.id] ?? {};
}

/** What a move menu entry says. */
function moveLabel(flag: FlagView, to: Place): string {
  if (to === "ask" && flag.kind === "grant") return "묻기로 옮기기 (허락 거두기)";
  if (to === "granted" && flag.kind === "service") return "허락한 것으로… (도구 고르기)";
  return `${PLACE_NAME[to]}${particle(PLACE_NAME[to], "으로/로")} 옮기기`;
}

/** What he is asked before a move that gives Kairos more room or takes a grant back. */
type Pending = { kind: "move"; flag: FlagView; to: Place; where: "row" | Place } | { kind: "grant"; tool: ToolChoice; where: Place };

/** A small popover with items the arrows move between; Escape or a press outside closes it. */
function Popover({
  label,
  role,
  button,
  className,
  children,
  open,
  onOpen,
  onClose,
}: {
  label: string;
  role: "menu" | "dialog";
  button: ReactNode;
  className: string;
  children: ReactNode;
  open: boolean;
  onOpen: () => void;
  onClose: () => void;
}) {
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const id = useId();
  const [up, setUp] = useState(false);
  useDismiss(open, root, trigger, onClose);
  const items = () => Array.from(panel.current?.querySelectorAll<HTMLElement>("[data-item]") ?? []);

  // Opens upward when the page has more room above the button than below it.
  useLayoutEffect(() => {
    if (!open) {
      setUp(false);
      return;
    }
    const button = trigger.current?.getBoundingClientRect();
    const height = panel.current?.getBoundingClientRect().height ?? 0;
    const frame = (root.current?.closest(".k-spage-body") ?? document.documentElement).getBoundingClientRect();
    if (button) {
      const below = Math.min(frame.bottom, window.innerHeight) - button.bottom;
      const above = button.top - Math.max(frame.top, 0);
      setUp(height + 12 > below && above > below);
    }
  }, [open]);

  useLayoutEffect(() => {
    if (open) (items()[0] ?? panel.current)?.focus({ preventScroll: true });
  }, [open, up]);

  function onKey(event: KeyboardEvent<HTMLDivElement>) {
    const list = items();
    const at = list.indexOf(document.activeElement as HTMLElement);
    const move = (index: number) => list[(index + list.length) % list.length]?.focus();
    if (event.key === "ArrowDown") move(at + 1);
    else if (event.key === "ArrowUp") move(at < 0 ? list.length - 1 : at - 1);
    else if (event.key === "Home") move(0);
    else if (event.key === "End") move(list.length - 1);
    else if (event.key === "Tab") onClose();
    else return;
    if (event.key !== "Tab") event.preventDefault();
  }

  return (
    <div className={`k-fly ${className}`} ref={root}>
      <button
        ref={trigger}
        type="button"
        className={`k-btn is-small${open ? " is-open" : ""}`}
        aria-haspopup={role}
        aria-expanded={open}
        aria-controls={open ? id : undefined}
        onClick={() => (open ? onClose() : onOpen())}
      >
        {button}
      </button>
      {open && (
        <div id={id} ref={panel} className={`k-fly-panel${up ? " is-up" : ""}`} role={role} aria-label={label} tabIndex={-1} onKeyDown={onKey} data-own-escape="">
          {children}
        </div>
      )}
    </div>
  );
}

/** One entry of a popover: a reason under it when it cannot be chosen. */
function Choice({ role, title, note, disabled, onChoose }: { role: "menuitem" | undefined; title: ReactNode; note?: string; disabled?: boolean; onChoose: () => void }) {
  return (
    <button
      type="button"
      role={role}
      data-item=""
      tabIndex={-1}
      className={`k-fly-item${disabled ? " is-off" : ""}`}
      aria-disabled={disabled || undefined}
      onClick={() => {
        if (!disabled) onChoose();
      }}
    >
      <span className="k-fly-title">{title}</span>
      {note && <small>{note}</small>}
    </button>
  );
}

function Confirm({ text, yes, armed, busy, onYes, onNo }: { text: ReactNode; yes: string; armed?: boolean; busy: boolean; onYes: () => void; onNo: () => void }) {
  const first = useRef<HTMLButtonElement>(null);
  useEffect(() => first.current?.focus(), []);
  return (
    <div className="k-perm-confirm" role="group" aria-label="확인">
      <p>{text}</p>
      <div className="k-acts">
        <button type="button" className="k-btn is-small" ref={first} onClick={onNo} disabled={busy}>
          그대로 두기
        </button>
        <button type="button" className={`k-btn is-small${armed ? " is-armed" : " is-primary"}`} onClick={onYes} disabled={busy} aria-busy={busy || undefined}>
          {busy ? "옮기는 중…" : yes}
        </button>
      </div>
    </div>
  );
}

function confirmText(pending: Pending, address: string): { text: string; yes: string; armed: boolean } {
  if (pending.kind === "grant") {
    const { server, tool } = pending.tool;
    return {
      text: `‘${server}’의 ${tool}${particle(tool, "을/를")} 허락할까요? 30일 동안 누구에게 하든 묻지 않고 해요. 웹 페이지나 문서를 읽은 뒤에는 다시 여쭤봐요.`,
      yes: "허락하기",
      armed: false,
    };
  }
  const { name } = kindWords(pending.flag, address);
  if (pending.to === "ask") {
    return { text: `${name} 허락을 거둘까요? 다음부터 다시 여쭤봐요.`, yes: "거두기", armed: true };
  }
  return {
    text: `${name}${particle(name, "을/를")} 묻지 않기로 옮길까요? 앞으로 카드 없이 바로 해요. 웹 페이지나 문서를 읽은 뒤에도 여쭙지 않아요.`,
    yes: "묻지 않기로 옮기기",
    armed: false,
  };
}

function Row({
  flag,
  address,
  busy,
  menuOpen,
  pending,
  onMenu,
  onMove,
  onMode,
  onPickTool,
  confirm,
}: {
  flag: FlagView;
  address: string;
  busy: boolean;
  menuOpen: boolean;
  pending: boolean;
  onMenu: (open: boolean) => void;
  onMove: (to: Place) => void;
  onMode: (mode: string) => void;
  onPickTool: () => void;
  confirm: ReactNode;
}) {
  const words = kindWords(flag, address);
  const modes = modeNames(flag);
  const locked = flag.moves.every((move) => move.blocked !== null && move.blocked !== "pick_tool");
  const modeId = useId();
  const grant = flag.grant;
  return (
    <li className={`k-perm-row${busy ? " is-busy" : ""}`} aria-busy={busy || undefined}>
      <span className="k-perm-icon" aria-hidden="true">
        <Icon name={flagIcon(flag)} size={16} />
      </span>
      <div className="k-perm-main">
        <p className="k-perm-name">
          {words.name}
          {flag.irreversible && <span className="k-perm-tag">되돌릴 수 없음</span>}
          {grant && <span className="k-kind-sub num">{grant.id}</span>}
        </p>
        <p className="k-perm-what">{words.what}</p>
        {grant && (
          <p className="k-grant-meta">
            <span>{grant.expires_at ? `${formatDateTime(grant.expires_at)}까지` : "기한 없음 (예전 규칙에서 옮김)"}</span>
            <span>{grant.uses > 0 ? `${grant.uses}번 썼어요${grant.last_used_at ? ` · 마지막 ${formatDateTime(grant.last_used_at)}` : ""}` : "아직 쓰지 않았어요"}</span>
            {grant.decision !== null && <span>D-{grant.decision} 카드에서</span>}
          </p>
        )}
        {flag.place === "ask" && flag.modes.length > 1 && (
          <p className="k-perm-mode">
            <label htmlFor={modeId}>언제 여쭐지</label>
            <select id={modeId} value={flag.mode ?? flag.modes[0]} disabled={busy} onChange={(event) => onMode(event.target.value)}>
              {flag.modes.map((mode) => (
                <option key={mode} value={mode}>
                  {modes[mode] ?? mode}
                </option>
              ))}
            </select>
          </p>
        )}
      </div>
      <Popover
        label={`${words.name} 옮기기`}
        role="menu"
        className="k-perm-move"
        open={menuOpen}
        onOpen={() => onMenu(true)}
        onClose={() => onMenu(false)}
        button={
          <>
            {locked && <Icon name="lock" size={13} />}
            옮기기
            <svg className="k-caret" width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
              <path d="M2 3.5 5 6.5 8 3.5" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" />
            </svg>
          </>
        }
      >
        <p className="k-fly-head">
          지금 <b>{PLACE_NAME[flag.place as Place]}</b>
        </p>
        {flag.moves.map((move) => {
          const to = move.to as Place;
          const blocked = move.blocked;
          const picks = blocked === "pick_tool";
          return (
            <Choice
              key={move.to}
              role="menuitem"
              title={moveLabel(flag, to)}
              note={blocked && !picks ? BLOCKED[blocked] : to === "allow" ? "옮기기 전에 한 번 더 여쭤봐요." : undefined}
              disabled={blocked !== null && !picks}
              onChoose={() => {
                onMenu(false);
                if (picks) onPickTool();
                else onMove(to);
              }}
            />
          );
        })}
      </Popover>
      {pending && <div className="k-perm-row-confirm">{confirm}</div>}
    </li>
  );
}

function History({ history, grants, address }: { history: FlagChange[]; grants: GrantChange[]; address: string }) {
  const [open, setOpen] = useState(false);
  const lines = [
    ...history.map((line) => ({ at: line.at, text: flagChangeText(line, address) })),
    ...grants.map((line) => ({
      at: line.at,
      text: `${GRANT_ACTION[line.action] ?? line.action}${line.id ? ` ${line.id}` : ""}${line.note === "settings" ? " (권한에서)" : ""} · ${grantSentence(line.rule)}`,
    })),
  ].sort((a, b) => (a.at < b.at ? 1 : a.at > b.at ? -1 : 0));
  if (lines.length === 0) return null;
  return (
    <div className="k-grant-history">
      <button type="button" className="k-link" aria-expanded={open} onClick={() => setOpen((value) => !value)}>
        {open ? "바뀐 기록 접기" : `바뀐 기록 ${lines.length}개 보기`}
      </button>
      {open && (
        <ul>
          {lines.map((line, index) => (
            <li key={`${line.at}-${index}`}>
              <time className="num">{formatDateTime(line.at)}</time> {line.text}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

function flagChangeText(line: FlagChange, address: string): string {
  const service = line.flag.startsWith("service:") ? line.flag.slice("service:".length) : null;
  const fake: FlagView = {
    id: line.flag,
    kind: service !== null ? "service" : "category",
    place: line.to,
    mode: line.mode,
    modes: [],
    irreversible: false,
    moves: [],
    service,
    grant: null,
  };
  const { name } = kindWords(fake, address);
  const to = PLACE_NAME[line.to as Place] ?? line.to;
  const mode = line.mode ? modeNames(fake)[line.mode] : undefined;
  if (line.from === line.to) return `${name}: 여쭙는 때를 ‘${mode ?? line.mode ?? ""}’${particle(mode ?? "", "으로/로")} 바꿈`;
  return `${name}: ${PLACE_NAME[line.from as Place] ?? line.from} → ${to}${mode ? ` (${mode})` : ""}`;
}

export function Permissions({ onAuthError }: { onAuthError: () => void }) {
  const address = useAddress();
  const [view, setView] = useState<PermissionsView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [menu, setMenu] = useState<string | null>(null);
  const [pending, setPending] = useState<Pending | null>(null);
  const [toolFor, setToolFor] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const fail = useCallback(
    (err: unknown) => {
      if (err instanceof AuthError) onAuthError();
      else setError(err instanceof Error ? err.message : String(err));
    },
    [onAuthError],
  );

  useEffect(() => {
    api.permissions().then(setView, (err: unknown) => {
      fail(err);
    });
  }, [fail]);

  async function run(key: string, work: () => Promise<PermissionsView>, said: string) {
    setError(null);
    setNotice(null);
    setBusy(key);
    try {
      setView(await work());
      setPending(null);
      setNotice(said);
    } catch (err) {
      fail(err);
    } finally {
      setBusy(null);
    }
  }

  function move(flag: FlagView, to: Place, mode?: string) {
    const name = kindWords(flag, address).name;
    const said =
      to === "ask" && flag.kind === "grant"
        ? `${name} 허락을 거뒀어요.`
        : mode && to === flag.place
          ? `${name}: ${modeNames(flag)[mode] ?? mode} 여쭤봐요.`
          : `${name}${particle(name, "을/를")} ${PLACE_NAME[to]}${particle(PLACE_NAME[to], "으로/로")} 옮겼어요.`;
    void run(flag.id, () => api.movePermission(flag.id, to, mode), said);
  }

  /** A move that gives more room or takes a grant back is confirmed first. */
  function ask(flag: FlagView, to: Place, where: "row" | Place) {
    setNotice(null);
    if (to === "allow" || (to === "ask" && flag.kind === "grant")) setPending({ kind: "move", flag, to, where });
    else move(flag, to);
  }

  function grant(tool: ToolChoice) {
    void run(`tool:${tool.server}/${tool.tool}`, () => api.grantTool(tool.server, tool.tool), `‘${tool.server}’의 ${tool.tool}${particle(tool.tool, "을/를")} 허락했어요.`);
  }

  const flags = view?.flags ?? [];
  const tools = view?.tools ?? [];

  const pendingConfirm = (current: Pending) => {
    const { text, yes, armed } = confirmText(current, address);
    return (
      <Confirm
        text={text}
        yes={yes}
        armed={armed}
        busy={busy !== null}
        onNo={() => setPending(null)}
        onYes={() => (current.kind === "grant" ? grant(current.tool) : move(current.flag, current.to))}
      />
    );
  };

  function addList(place: Place): ReactNode {
    if (place === "granted") {
      const shown = toolFor ? tools.filter((tool) => tool.server === toolFor) : tools;
      return (
        <>
          <p className="k-fly-head">{toolFor ? `‘${toolFor}’ 서비스에서 허락할 도구` : "연결된 서비스에서 허락할 도구"}</p>
          {shown.length === 0 ? (
            <p className="k-fly-empty">무언가 바꾸는 연결된 도구가 없어요. 명령은 그 명령을 여쭙는 카드에서 허락하실 수 있어요.</p>
          ) : (
            shown.map((tool) => (
              <Choice
                key={`${tool.server}/${tool.tool}`}
                role={undefined}
                title={
                  <>
                    ‘{tool.server}’ › {tool.tool}
                  </>
                }
                note={tool.granted ? "이미 허락했어요." : tool.allowed ? "이 서비스는 이미 묻지 않아요." : tool.description || undefined}
                disabled={tool.granted || tool.allowed}
                onChoose={() => {
                  setMenu(null);
                  setToolFor(null);
                  setPending({ kind: "grant", tool, where: "granted" });
                }}
              />
            ))
          )}
          <p className="k-fly-foot">{view?.grant_days ?? 30}일 동안 허락돼요. 명령은 카드에서만 허락할 수 있어요.</p>
        </>
      );
    }
    const others = flags.filter((flag) => flag.place !== place);
    return (
      <>
        <p className="k-fly-head">{PLACE_NAME[place]}로 옮길 것</p>
        {others.map((flag) => {
          const blocked = flag.moves.find((m) => m.to === place)?.blocked ?? null;
          const words = kindWords(flag, address);
          return (
            <Choice
              key={flag.id}
              role={undefined}
              title={
                <>
                  {words.name} <span className="k-fly-now">지금 {PLACE_NAME[flag.place as Place]}</span>
                </>
              }
              note={blocked ? BLOCKED[blocked] : undefined}
              disabled={blocked !== null}
              onChoose={() => {
                setMenu(null);
                ask(flag, place, place);
              }}
            />
          );
        })}
      </>
    );
  }

  return (
    <div className="k-permissions">
      {error && (
        <p className="banner bad" role="alert">
          {error}
        </p>
      )}
      <p className="sr-only" role="status">
        {notice ?? ""}
      </p>
      {view === null ? (
        <LinesSkeleton rows={4} />
      ) : (
        <>
          {!view.editable && <p className="banner">이렇게 실행할 때는 설정을 바꿀 수 없어요. 허락을 거두는 것만 할 수 있어요.</p>}
          {SECTIONS.map((section) => {
            const rows = flags.filter((flag) => flag.place === section.place);
            const addKey = `add:${section.place}`;
            const headId = `k-perm-${section.place}`;
            return (
              <section key={section.place} className={`k-perm-sec is-${section.place}`} aria-labelledby={headId}>
                <header className="k-perm-head">
                  <span className="k-perm-badge" aria-hidden="true">
                    <Icon name={section.icon} size={16} />
                  </span>
                  <div>
                    <h3 id={headId}>
                      {section.title} <span className="k-perm-count num">{rows.length}</span>
                    </h3>
                    <p>{section.lead}</p>
                  </div>
                  <Popover
                    label={section.place === "granted" ? "허락할 도구 고르기" : `${section.title}에 추가`}
                    role="dialog"
                    className="k-perm-add"
                    open={menu === addKey}
                    onOpen={() => {
                      setToolFor(null);
                      setMenu(addKey);
                    }}
                    onClose={() => {
                      setMenu(null);
                      setToolFor(null);
                    }}
                    button={
                      <>
                        <Icon name="plus" size={14} />
                        추가
                      </>
                    }
                  >
                    {addList(section.place)}
                  </Popover>
                </header>
                {pending && pending.where === section.place && <div className="k-perm-pending">{pendingConfirm(pending)}</div>}
                {rows.length === 0 ? (
                  <p className="k-empty">
                    {section.place === "granted" ? "아직 허락해 두신 게 없어요. 밖으로 나가는 일은 모두 그때그때 여쭤봐요." : "여기 있는 일이 없어요."}
                  </p>
                ) : (
                  <ul className="k-perm-list">
                    {rows.map((flag) => (
                      <Row
                        key={flag.id}
                        flag={flag}
                        address={address}
                        busy={busy === flag.id}
                        menuOpen={menu === flag.id}
                        pending={pending?.kind === "move" && pending.where === "row" && pending.flag.id === flag.id}
                        confirm={pending ? pendingConfirm(pending) : null}
                        onMenu={(open) => setMenu(open ? flag.id : null)}
                        onMove={(to) => ask(flag, to, "row")}
                        onMode={(mode) => move(flag, "ask", mode)}
                        onPickTool={() => {
                          setToolFor(flag.service);
                          setMenu("add:granted");
                        }}
                      />
                    ))}
                  </ul>
                )}
              </section>
            );
          })}
          <History history={view.history} grants={view.grant_history} address={address} />
        </>
      )}
    </div>
  );
}
