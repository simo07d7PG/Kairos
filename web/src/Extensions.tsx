// 확장: what Kairos built inside the app at his request. A panel is a card of fixed parts
// (headings, lists, tables, numbers, a bar, a chart, buttons) filled with data the server reads;
// nothing here runs what the model wrote, and every text is drawn as text. The thread shows a
// draft with 추가, 고치기 and 안 함; the 확장 tab shows the panels he added; 설정 › 확장 lists
// every extension with its versions.

import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState, type FormEvent, type KeyboardEvent, type PointerEvent, type ReactNode } from "react";
import { AuthError, api } from "./api";
import { CardHead } from "./Cards";
import { formatDateTime } from "./format";
import { Icon } from "./icons";
import { PageSkeleton } from "./Skeleton";
import { clock, draftLapsed, headline, wordAnchor, type Message } from "./threadView";
import type { ButtonView, ExtensionsView, ExtensionVersionView, ExtensionView, PanelBlock, PanelCard, PanelView } from "./types";
import { useDismiss } from "./useDismiss";

export const KIND_LABEL: Record<string, string> = { panel: "화면 카드", automation: "자동화", skill: "배운 방법" };

/** The views a panel's button may open, by the name the spec uses. */
export const VIEW_LABEL: Record<string, string> = {
  today: "오늘",
  memory: "기억",
  extensions: "확장",
  usage: "쓴 돈",
  budget: "모델과 예산",
  initiative: "먼저 제안",
  held: "보관함",
  permissions: "권한",
  connections: "연결",
};

function failure(error: unknown): string {
  if (error instanceof TypeError) return "Kairos 연결이 끊겨 요청 실패.";
  return error instanceof Error ? error.message : String(error);
}

// ---------------------------------------------------------------------------------------
// A panel's parts.

/** A table cell that reads as a number (an amount, a size, a count) lines up on the right. */
const NUMERIC = /^[-+]?[$]?[\d,]+(\.\d+)?\s?(원|%|B|KB|MB|GB|건|개|일|시간|분)?$/;

export function PanelBody({ view, onButton }: { view: PanelView; onButton?: (button: ButtonView) => void }) {
  return (
    <div className="k-panel">
      {view.blocks.map((block, index) => (
        <PanelPart key={index} block={block} onButton={onButton} />
      ))}
      {view.notes.map((note) => (
        <p key={note} className="k-panel-note">
          {note}
        </p>
      ))}
    </div>
  );
}

function PanelPart({ block, onButton }: { block: PanelBlock; onButton?: (button: ButtonView) => void }) {
  switch (block.type) {
    case "heading":
      return <h4 className="k-panel-h">{block.text}</h4>;
    case "text":
      return <p className="k-panel-text">{block.text}</p>;
    case "list":
      if (block.items.length === 0) return <p className="k-panel-empty">{block.empty}</p>;
      return (
        <div>
          <ul className="k-panel-list">
            {block.items.map((item, index) => (
              <li key={index}>
                <span>{item.text}</span>
                {item.meta && <small className="num">{item.meta}</small>}
              </li>
            ))}
          </ul>
          {block.more > 0 && <p className="k-panel-more">외 {block.more}건</p>}
        </div>
      );
    case "table":
      if (block.rows.length === 0) return <p className="k-panel-empty">{block.empty}</p>;
      return (
        <div>
          <div className="k-panel-scroll">
            <table className="k-panel-table">
              <thead>
                <tr>
                  {block.columns.map((column, index) => (
                    <th key={index} scope="col" className={block.rows.every((row) => NUMERIC.test(row[index] ?? "")) ? "is-num" : undefined}>
                      {column}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {block.rows.map((row, at) => (
                  <tr key={at}>
                    {row.map((cell, index) => (
                      <td key={index} className={NUMERIC.test(cell) ? "is-num num" : undefined}>
                        {cell}
                      </td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
          {block.more > 0 && <p className="k-panel-more">외 {block.more}건</p>}
        </div>
      );
    case "stats":
      return (
        <dl className="k-panel-stats">
          {block.items.map((item, index) => (
            <div key={index}>
              <dt>{item.label}</dt>
              <dd className="num">{item.value}</dd>
            </div>
          ))}
        </dl>
      );
    case "progress": {
      const share = block.max > 0 ? Math.min(1, Math.max(0, block.value / block.max)) : 0;
      return (
        <div className="k-panel-progress">
          <p>
            <span>{block.label}</span>
            <b className="num">{block.text}</b>
          </p>
          <div className="k-bar" role="progressbar" aria-label={block.label} aria-valuemin={0} aria-valuemax={block.max} aria-valuenow={block.value}>
            <i style={{ transform: `translateX(${Math.round(share * 100) - 100}%)` }} />
          </div>
        </div>
      );
    }
    case "chart":
      if (block.points.length === 0) return <p className="k-panel-empty">{block.empty}</p>;
      return <MiniChart kind={block.kind} unit={block.unit} points={block.points} />;
    case "buttons":
      return (
        <div className="k-panel-btns">
          {block.items.map((button, index) => (
            <button
              key={index}
              type="button"
              className="k-btn is-small"
              disabled={!onButton}
              title={onButton ? (button.open ? `${VIEW_LABEL[button.open] ?? button.open} 열기` : `‘${button.send ?? ""}’ 보내기`) : "추가한 뒤 사용 가능"}
              onClick={() => onButton?.(button)}
            >
              {button.label}
            </button>
          ))}
        </div>
      );
  }
}

/** `1,234원`, `$1.20`, `3.5`. */
function amount(value: number, unit: string): string {
  const text = value.toLocaleString("ko-KR", { maximumFractionDigits: unit === "$" ? 2 : 1 });
  if (unit === "$") return `$${text}`;
  return unit ? `${text}${unit}` : text;
}

/** Round steps for the axis: 1, 2, 2.5 or 5 times a power of ten. */
function niceStep(span: number, ticks: number): number {
  const raw = span / ticks;
  const power = 10 ** Math.floor(Math.log10(raw));
  return [1, 2, 2.5, 5, 10].map((m) => m * power).find((candidate) => candidate >= raw) ?? 10 * power;
}

const CHART_HEIGHT = 160;
const CHART_PAD = { top: 12, right: 8, bottom: 26 };

/** One series as bars or a line, in the brand colour, sized to its box in pixels. Pointing at a
 *  bar or near a point shows its value; the arrows move between them; a table under it holds the
 *  same numbers for a screen reader. */
function MiniChart({ kind, unit, points }: { kind: string; unit: string; points: { x: string; y: number }[] }) {
  const box = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(0);
  const [active, setActive] = useState<number | null>(null);
  const help = useId();

  useLayoutEffect(() => {
    const element = box.current;
    if (!element) return;
    setWidth(element.clientWidth);
    const observer = new ResizeObserver(() => setWidth(element.clientWidth));
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  const count = points.length;
  const values = points.map((point) => point.y);
  const high = Math.max(...values, 0);
  const low = Math.min(...values, 0);
  const step = niceStep(high - low > 0 ? high - low : 1, 3);
  const top = Math.max(step, Math.ceil(high / step) * step);
  const bottom = Math.min(0, Math.floor(low / step) * step);
  const ticks: number[] = [];
  for (let value = bottom; value <= top + step / 2; value += step) ticks.push(value);
  const tickText = (value: number) => value.toLocaleString("ko-KR", { maximumFractionDigits: 2 });
  const left = Math.max(...ticks.map((value) => tickText(value).length), unit ? unit.length + 2 : 0) * 7 + 12;
  // The unit sits above the axis, so the plot starts lower when there is one.
  const padTop = unit ? 24 : CHART_PAD.top;
  const plotWidth = Math.max(0, width - left - CHART_PAD.right);
  const plotHeight = CHART_HEIGHT - padTop - CHART_PAD.bottom;
  const y = (value: number) => padTop + plotHeight - ((value - bottom) / (top - bottom)) * plotHeight;
  const bars = kind !== "line";
  const slot = count > 0 ? plotWidth / count : plotWidth;
  const x = (index: number) => (bars ? left + slot * (index + 0.5) : left + (count > 1 ? (index / (count - 1)) * plotWidth : plotWidth / 2));
  const barWidth = Math.max(2, Math.min(28, slot - Math.max(2, slot * 0.3)));

  // Labels under the axis: the last always, then back at a spacing they do not crowd.
  const widest = Math.max(...points.map((point) => point.x.length)) * 7 + 12;
  const every = Math.max(1, Math.ceil(widest / Math.max(1, bars ? slot : plotWidth / Math.max(1, count - 1))));
  const labelled = new Set<number>();
  for (let index = count - 1; index >= 0; index -= every) labelled.add(index);

  const bar = (index: number, value: number) => {
    const from = y(0);
    const to = y(value);
    const height = Math.abs(from - to);
    const radius = Math.min(4, barWidth / 2, height);
    const x0 = x(index) - barWidth / 2;
    const x1 = x0 + barWidth;
    if (value >= 0) {
      return `M${x0},${from}V${to + radius}Q${x0},${to} ${x0 + radius},${to}H${x1 - radius}Q${x1},${to} ${x1},${to + radius}V${from}Z`;
    }
    return `M${x0},${from}V${to - radius}Q${x0},${to} ${x0 + radius},${to}H${x1 - radius}Q${x1},${to} ${x1},${to - radius}V${from}Z`;
  };
  const line = points.map((point, index) => `${index === 0 ? "M" : "L"}${x(index).toFixed(1)},${y(point.y).toFixed(1)}`).join("");

  function nearest(event: PointerEvent<SVGRectElement>) {
    const rect = event.currentTarget.getBoundingClientRect();
    const at = event.clientX - rect.left;
    const index = bars ? Math.floor(at / Math.max(1, slot)) : count > 1 ? Math.round((at / rect.width) * (count - 1)) : 0;
    setActive(Math.min(count - 1, Math.max(0, index)));
  }

  function onKey(event: KeyboardEvent<HTMLDivElement>) {
    const current = active ?? count - 1;
    const next = event.key === "ArrowLeft" ? current - 1 : event.key === "ArrowRight" ? current + 1 : event.key === "Escape" ? null : undefined;
    if (next === undefined) return;
    event.preventDefault();
    setActive(next === null ? null : Math.min(count - 1, Math.max(0, next)));
  }

  const shown = active !== null ? points[active] : undefined;
  const tipLeft = active !== null && x(active) < left + plotWidth / 2;
  const most = points.reduce((best, point) => (point.y > best.y ? point : best), points[0]!);
  const summary = `${bars ? "막대" : "선"} 차트, ${count}개 값. 가장 큰 값 ${most.x} ${amount(most.y, unit)}.`;

  return (
    <div
      ref={box}
      className="k-chart k-panel-chart"
      tabIndex={0}
      role="group"
      aria-label={summary}
      aria-describedby={help}
      onKeyDown={onKey}
      onBlur={() => setActive(null)}
    >
      <p id={help} className="sr-only">
        왼쪽·오른쪽 화살표로 값을 옮겨 가며 읽기.
      </p>
      {width > 0 && (
        <svg width={width} height={CHART_HEIGHT} aria-hidden="true" className="k-chart-svg">
          <g className="k-chart-grid">
            {ticks.map((value) => (
              <line key={value} x1={left} x2={left + plotWidth} y1={y(value)} y2={y(value)} className={value === 0 ? "is-base" : undefined} />
            ))}
          </g>
          <g className="k-chart-ticks">
            {ticks.map((value) => (
              <text key={value} x={left - 8} y={y(value)} dy="0.32em" textAnchor="end">
                {tickText(value)}
              </text>
            ))}
            {unit && (
              <text x={left - 8} y={8} dy="0.32em" textAnchor="end" className="k-chart-unit">
                ({unit})
              </text>
            )}
            {[...labelled].map((index) => (
              <text
                key={index}
                x={x(index)}
                y={CHART_HEIGHT - 8}
                textAnchor={bars ? "middle" : index === count - 1 ? "end" : index === 0 ? "start" : "middle"}
              >
                {points[index]!.x}
              </text>
            ))}
          </g>
          {bars ? (
            <g className="k-panel-bars">
              {points.map((point, index) => (
                <path key={index} d={bar(index, point.y)} className={active === index ? "is-active" : undefined} />
              ))}
            </g>
          ) : (
            <g className="k-panel-line">
              <path d={line} />
              {active !== null && (
                <>
                  <line className="k-panel-cross" x1={x(active)} x2={x(active)} y1={padTop} y2={padTop + plotHeight} />
                  <circle cx={x(active)} cy={y(points[active]!.y)} r={4} />
                </>
              )}
            </g>
          )}
          <rect
            x={left}
            y={padTop}
            width={plotWidth}
            height={plotHeight + CHART_PAD.bottom}
            className="k-chart-hit"
            onPointerMove={nearest}
            onPointerDown={nearest}
            onPointerLeave={() => setActive(null)}
          />
        </svg>
      )}
      {shown && active !== null && (
        <div className={`k-chart-tip k-panel-tip${tipLeft ? " is-right" : " is-left"}`} style={tipLeft ? { left: x(active) + 12 } : { right: width - x(active) + 12 }}>
          <span>{shown.x}</span>
          <b className="num">{amount(shown.y, unit)}</b>
        </div>
      )}
      <table className="sr-only">
        <tbody>
          {points.map((point, index) => (
            <tr key={index}>
              <th scope="row">{point.x}</th>
              <td>{amount(point.y, unit)}</td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

// ---------------------------------------------------------------------------------------
// The draft in the thread.

type DraftMessage = Extract<Message, { kind: "extension" }>;

const DRAFT_DONE: Record<string, string> = {
  added: "확장 추가함",
  dismissed: "확장 추가 안 함",
  revised: "확장 고치기 요청",
  replaced: "새 초안으로 바뀜",
};

/** His words on what to change, sent as he would say them; Kairos drafts it again. */
function ReviseForm({ label, onSend, onCancel }: { label: string; onSend: (text: string) => Promise<unknown>; onCancel: () => void }) {
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const field = useRef<HTMLTextAreaElement>(null);
  useEffect(() => field.current?.focus(), []);
  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!text.trim() || busy) return;
    setBusy(true);
    setError(null);
    try {
      await onSend(text.trim());
    } catch (reason) {
      setError(failure(reason));
      setBusy(false);
    }
  }
  return (
    <form className="k-xrevise" onSubmit={(event) => void submit(event)}>
      <label className="sr-only" htmlFor={`${label}-revise`}>
        바꿀 내용
      </label>
      <textarea
        id={`${label}-revise`}
        ref={field}
        rows={2}
        value={text}
        placeholder="바꿀 내용. 예: 금액 열 추가, 최근 7일만"
        onChange={(event) => setText(event.target.value)}
        onKeyDown={(event) => {
          if (event.key === "Enter" && !event.shiftKey && !event.nativeEvent.isComposing) void submit(event);
          if (event.key === "Escape") {
            event.stopPropagation();
            onCancel();
          }
        }}
      />
      {error && <p className="k-error">{error}</p>}
      <div className="k-acts">
        <button type="submit" className="k-btn is-small is-primary" disabled={!text.trim() || busy}>
          {busy ? "보내는 중…" : "보내기"}
        </button>
        <button type="button" className="k-btn is-small" onClick={onCancel} disabled={busy}>
          취소
        </button>
      </div>
    </form>
  );
}

/** What a draft would add: the panel with the data of the moment, or the rest in words. */
function DraftPreview({ message }: { message: DraftMessage }) {
  const [open, setOpen] = useState(false);
  const { panel, automation, skill } = message.preview;
  if (panel) {
    return (
      <div className="k-xpreview">
        <p className="k-xpreview-label">미리 보기 · 지금 데이터</p>
        <PanelBody view={panel} />
      </div>
    );
  }
  if (automation) {
    return (
      <dl className="k-xfacts">
        <div>
          <dt>할 일</dt>
          <dd>{automation.instruction}</dd>
        </div>
        <div>
          <dt>언제</dt>
          <dd>
            {automation.triggers.map((trigger) => (
              <span key={trigger}>{trigger}</span>
            ))}
          </dd>
        </div>
      </dl>
    );
  }
  if (skill) {
    return (
      <>
        <dl className="k-xfacts">
          <div>
            <dt>이름</dt>
            <dd>{skill.name}</dd>
          </div>
          <div>
            <dt>쓰는 때</dt>
            <dd>{skill.description}</dd>
          </div>
        </dl>
        {skill.replaces && <p className="k-meta">같은 이름의 배운 방법을 덮어씀. 예전 내용은 이력에 남음.</p>}
        <button type="button" className="k-link k-raw-toggle" aria-expanded={open} onClick={() => setOpen((value) => !value)}>
          {open ? "접기" : "내용 보기"}
        </button>
        {open && <pre className="k-raw">{skill.content}</pre>}
      </>
    );
  }
  return null;
}

/** A draft Kairos built: nothing is kept until he presses 추가. */
export function ExtensionDraftCard({
  message,
  onAnswer,
  onRevise,
}: {
  message: DraftMessage;
  onAnswer: (answer: "add" | "dismiss") => void;
  onRevise: (text: string) => Promise<unknown>;
}) {
  const [revising, setRevising] = useState(false);
  const lapsed = message.answer === null && draftLapsed(message.at);
  const kind = KIND_LABEL[message.what] ?? message.what;
  if (message.answer !== null || lapsed) {
    const done = lapsed ? "확장 초안 기한 지남" : (DRAFT_DONE[message.answer ?? ""] ?? "확장 초안 끝남");
    return (
      <p className="k-jobline">
        <Icon name="blocks" size={16} />
        <span>
          {done}: ‘{headline(message.name, 28)}’ {kind}
        </span>
        <time className="num">{clock(message.at)}</time>
      </p>
    );
  }
  const sub = message.replacesName ? `${kind} · ‘${headline(message.replacesName, 20)}’ 바꾸기` : `${kind} · 새로 추가`;
  return (
    <div id={wordAnchor("extension", message.id)} className="k-card k-ask is-proposal k-xdraft" role="group" aria-label={`확장 초안: ${message.name}`}>
      <CardHead chip="확장 초안" tone="turn" title={message.name} sub={sub} at={message.at} />
      {message.why && <p className="k-card-body">{message.why}</p>}
      {message.outside && (
        <p className="k-xoutside" role="note">
          <Icon name="info" size={16} />
          <span>바깥 내용을 읽은 뒤 만든 초안. 추가 전에 내용 확인.</span>
        </p>
      )}
      <DraftPreview message={message} />
      {revising ? (
        <ReviseForm label={`xd-${message.id}`} onSend={onRevise} onCancel={() => setRevising(false)} />
      ) : (
        <div className="k-acts">
          <button type="button" className="k-btn is-primary" onClick={() => onAnswer("add")}>
            추가
          </button>
          <button type="button" className="k-btn" onClick={() => setRevising(true)}>
            고치기
          </button>
          <button type="button" className="k-btn" onClick={() => onAnswer("dismiss")}>
            안 함
          </button>
        </div>
      )}
    </div>
  );
}

// ---------------------------------------------------------------------------------------
// Versions, shared by the 확장 tab and 설정 › 확장.

function versionWhy(version: ExtensionVersionView): string {
  const back = /^v(\d+)$/.exec(version.from);
  if (back) return `v${back[1]}로 되돌림`;
  return version.why || "이유 없음";
}

function Versions({ id, onReverted, onAuthError }: { id: number; onReverted: () => void; onAuthError: () => void }) {
  const [list, setList] = useState<ExtensionVersionView[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<number | null>(null);
  const load = useCallback(() => {
    api.extensionHistory(id).then(setList, (reason: unknown) => {
      if (reason instanceof AuthError) onAuthError();
      else setError(failure(reason));
    });
  }, [id, onAuthError]);
  useEffect(load, [load]);
  async function revert(version: number) {
    setBusy(version);
    setError(null);
    try {
      await api.revertExtension(id, version);
      load();
      onReverted();
    } catch (reason) {
      if (reason instanceof AuthError) onAuthError();
      else setError(failure(reason));
    } finally {
      setBusy(null);
    }
  }
  if (!list) return error ? <p className="k-error">{error}</p> : <p className="k-meta">불러오는 중…</p>;
  return (
    <div className="k-xversions-wrap">
      {error && <p className="k-error">{error}</p>}
      <ol className="k-xversions" aria-label="버전 기록">
        {list.map((version) => (
          <li key={version.n}>
            <div className="k-xversion-head">
              <b className="num">v{version.n}</b>
              <span className="num">{formatDateTime(version.at)}</span>
              {version.current && <span className="k-xcurrent">사용 중</span>}
            </div>
            <p>{versionWhy(version)}</p>
            <small>{version.summary}</small>
            {!version.current && (
              <button type="button" className="k-btn is-small" disabled={busy !== null} onClick={() => void revert(version.n)}>
                {busy === version.n ? "되돌리는 중…" : "이 버전으로 되돌리기"}
              </button>
            )}
          </li>
        ))}
      </ol>
      {list.length === 1 && <p className="k-meta">버전 1개. 되돌릴 버전 없음.</p>}
    </div>
  );
}

// ---------------------------------------------------------------------------------------
// The 확장 tab.

/** A small menu under a button: the arrows move between the items, Escape or a press outside
 *  closes it. */
function Menu({ label, children }: { label: string; children: (close: () => void) => ReactNode }) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const id = useId();
  const close = useCallback(() => setOpen(false), []);
  useDismiss(open, root, trigger, close);
  const items = () => Array.from(panel.current?.querySelectorAll<HTMLElement>("[role=menuitem]") ?? []);
  useLayoutEffect(() => {
    if (open) items()[0]?.focus({ preventScroll: true });
  }, [open]);
  function onKey(event: KeyboardEvent<HTMLDivElement>) {
    const list = items();
    const at = list.indexOf(document.activeElement as HTMLElement);
    const move = (index: number) => list[(index + list.length) % list.length]?.focus();
    if (event.key === "ArrowDown") move(at + 1);
    else if (event.key === "ArrowUp") move(at < 0 ? list.length - 1 : at - 1);
    else if (event.key === "Tab") close();
    else return;
    if (event.key !== "Tab") event.preventDefault();
  }
  return (
    <div className="k-fly k-xmenu" ref={root}>
      <button
        ref={trigger}
        type="button"
        className={`k-icon-btn${open ? " is-open" : ""}`}
        aria-label={label}
        title="더 보기"
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls={open ? id : undefined}
        onClick={() => setOpen((value) => !value)}
      >
        <Icon name="more" size={18} />
      </button>
      {open && (
        <div id={id} ref={panel} className="k-fly-panel" role="menu" aria-label={label} tabIndex={-1} onKeyDown={onKey} data-own-escape="">
          {children(close)}
        </div>
      )}
    </div>
  );
}

function MenuItem({ children, onChoose }: { children: ReactNode; onChoose: () => void }) {
  return (
    <button type="button" role="menuitem" tabIndex={-1} className="k-fly-item" onClick={onChoose}>
      <span className="k-fly-title">{children}</span>
    </button>
  );
}

type Mode = "revise" | "history" | "remove" | null;

function PanelTile({
  card,
  onButton,
  onRevised,
  onChanged,
  onAuthError,
}: {
  card: PanelCard;
  onButton: (button: ButtonView) => void;
  onRevised: () => void;
  onChanged: () => void;
  onAuthError: () => void;
}) {
  const [view, setView] = useState(card.view);
  const [mode, setMode] = useState<Mode>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => setView(card.view), [card.view]);

  async function act(action: () => Promise<unknown>) {
    setBusy(true);
    setError(null);
    try {
      await action();
    } catch (reason) {
      if (reason instanceof AuthError) onAuthError();
      else setError(failure(reason));
    } finally {
      setBusy(false);
    }
  }

  const refreshed = view.refreshed_at ? `${formatDateTime(view.refreshed_at)} 새로 고침` : view.refreshable ? "아직 새로 고침 전" : null;
  return (
    <article className="k-xtile" aria-labelledby={`k-xtile-${card.id}`}>
      <header className="k-xtile-head">
        <div className="k-xtile-titles">
          <h2 id={`k-xtile-${card.id}`}>{card.name}</h2>
          {refreshed && <p className="num">{refreshed}</p>}
        </div>
        <div className="k-xtile-tools">
          {view.refreshable && (
            <button
              type="button"
              className="k-btn is-small"
              disabled={busy}
              title="모델에 한 번 물어 채움. 오늘 한도에서 차감."
              onClick={() => void act(async () => setView((await api.refreshPanel(card.id)).view))}
            >
              <Icon name="refresh" size={16} />
              {busy ? "새로 고치는 중…" : "새로 고침"}
            </button>
          )}
          <Menu label={`${card.name} 메뉴`}>
            {(close) => (
              <>
                <MenuItem
                  onChoose={() => {
                    close();
                    setMode("revise");
                  }}
                >
                  고치기
                </MenuItem>
                <MenuItem
                  onChoose={() => {
                    close();
                    void act(() => api.setExtensionEnabled(card.id, false).then(onChanged));
                  }}
                >
                  숨기기
                </MenuItem>
                <MenuItem
                  onChoose={() => {
                    close();
                    setMode("history");
                  }}
                >
                  버전 기록
                </MenuItem>
                <MenuItem
                  onChoose={() => {
                    close();
                    setMode("remove");
                  }}
                >
                  삭제
                </MenuItem>
              </>
            )}
          </Menu>
        </div>
      </header>
      {error && <p className="k-error">{error}</p>}
      <PanelBody view={view} onButton={onButton} />
      {mode === "revise" && (
        <div className="k-xtile-extra">
          <ReviseForm
            label={`x-${card.id}`}
            onSend={(text) =>
              api.reviseExtension(card.id, text).then(() => {
                setMode(null);
                onRevised();
              })
            }
            onCancel={() => setMode(null)}
          />
        </div>
      )}
      {mode === "history" && (
        <div className="k-xtile-extra">
          <div className="k-section-head">
            <h3 className="k-xtile-sub">버전 기록</h3>
            <button type="button" className="k-link" onClick={() => setMode(null)}>
              닫기
            </button>
          </div>
          <Versions id={card.id} onReverted={onChanged} onAuthError={onAuthError} />
        </div>
      )}
      {mode === "remove" && (
        <div className="k-xtile-extra k-xconfirm" role="group" aria-label="삭제 확인">
          <p>‘{card.name}’ 삭제. 설정 › 확장에서 되살리기 가능.</p>
          <div className="k-acts">
            <button type="button" className="k-btn is-small" onClick={() => setMode(null)} disabled={busy}>
              그대로 두기
            </button>
            <button type="button" className="k-btn is-small is-armed" disabled={busy} onClick={() => void act(() => api.removeExtension(card.id).then(onChanged))}>
              삭제
            </button>
          </div>
        </div>
      )}
    </article>
  );
}

/** The 확장 tab: the panels he added, each with the data of the moment. */
export function ExtensionsPage({
  reload,
  onButton,
  onRevised,
  onOpenSettings,
  onAuthError,
}: {
  /** Changes when something in the thread may have changed them (a draft added). */
  reload: number;
  onButton: (button: ButtonView) => void;
  /** His words on a change went to the thread. */
  onRevised: () => void;
  onOpenSettings: () => void;
  onAuthError: () => void;
}) {
  const [cards, setCards] = useState<PanelCard[] | null>(null);
  const [all, setAll] = useState<ExtensionsView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const load = useCallback(() => {
    const fail = (reason: unknown) => {
      if (reason instanceof AuthError) onAuthError();
      else setError(failure(reason));
    };
    api.panels().then((next) => {
      setCards(next);
      setError(null);
    }, fail);
    api.extensions().then(setAll, fail);
  }, [onAuthError]);
  useEffect(() => {
    load();
    // Files and promises change by themselves; the panels follow every minute.
    const timer = setInterval(load, 60_000);
    return () => clearInterval(timer);
  }, [load, reload]);

  const count = (test: (item: ExtensionView) => boolean) => all?.items.filter(test).length ?? 0;
  const foot = [
    ["숨긴 화면 카드", count((item) => item.kind === "panel" && !item.enabled)],
    ["자동화", count((item) => item.kind === "automation")],
    ["배운 방법", count((item) => item.kind === "skill")],
  ]
    .filter(([, n]) => Number(n) > 0)
    .map(([word, n]) => `${word} ${n}개`)
    .join(" · ");
  return (
    <div className="k-page k-xpage">
      <header className="k-page-head">
        <h1>확장</h1>
        <p>대화에서 요청해 추가한 화면 카드. 데이터는 열 때마다 새로 읽음.</p>
      </header>
      {error && <p className="k-error">{error}</p>}
      {cards === null ? (
        !error && <PageSkeleton />
      ) : cards.length === 0 ? (
        <div className="k-empty-note is-memory">
          <b>아직 추가한 화면 카드 없음.</b>
          <span>보고 싶은 내용을 대화에서 말하면 초안을 만들어 보여 줌. 추가를 눌러야 여기에 생김.</span>
          <small>예: “다운로드 폴더의 견적서 파일을 한눈에 보는 카드 만들어 줘”</small>
        </div>
      ) : (
        <div className="k-xtiles">
          {cards.map((card) => (
            <PanelTile key={card.id} card={card} onButton={onButton} onRevised={onRevised} onChanged={load} onAuthError={onAuthError} />
          ))}
        </div>
      )}
      {foot && (
        <p className="k-xpage-foot">
          {foot}.{" "}
          <button type="button" className="k-link" onClick={onOpenSettings}>
            설정 › 확장에서 관리
          </button>
        </p>
      )}
    </div>
  );
}

// ---------------------------------------------------------------------------------------
// 설정 › 확장.

function ExtensionRow({ item, onChanged, onAuthError }: { item: ExtensionView; onChanged: () => void; onAuthError: () => void }) {
  const [mode, setMode] = useState<"history" | "remove" | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  async function act(action: () => Promise<unknown>) {
    setBusy(true);
    setError(null);
    try {
      await action();
      onChanged();
    } catch (reason) {
      if (reason instanceof AuthError) onAuthError();
      else setError(failure(reason));
    } finally {
      setBusy(false);
    }
  }
  const kind = KIND_LABEL[item.kind] ?? item.kind;
  return (
    <div className="setting-row is-inline k-xrow">
      <span className="k-goalrow-main">
        <span className="setting-label">{item.name}</span>
        <small>
          {kind} · {item.summary}
        </small>
        <small className="num">
          {formatDateTime(item.created_at)} 추가 · v{item.version}
          {item.outside && " · 바깥 내용을 읽은 뒤 만듦"}
        </small>
      </span>
      <label className="switch-row inline">
        <input
          type="checkbox"
          role="switch"
          aria-label={`${item.name} ${item.enabled ? "끄기" : "켜기"}`}
          checked={item.enabled}
          disabled={busy}
          onChange={(event) => void act(() => api.setExtensionEnabled(item.id, event.target.checked))}
        />
      </label>
      <div className="k-xrow-links">
        <button type="button" className="k-link" aria-expanded={mode === "history"} onClick={() => setMode((value) => (value === "history" ? null : "history"))}>
          {mode === "history" ? "기록 닫기" : `버전 기록 ${item.versions}`}
        </button>
        <button type="button" className="k-link" onClick={() => setMode("remove")}>
          삭제
        </button>
      </div>
      {error && <p className="field-error">{error}</p>}
      {mode === "history" && <Versions id={item.id} onReverted={onChanged} onAuthError={onAuthError} />}
      {mode === "remove" && (
        <div className="k-xconfirm" role="group" aria-label="삭제 확인">
          <p>
            {item.kind === "automation" ? "삭제하면 이 자동화의 약속도 멈춤. " : item.kind === "skill" ? "삭제하면 이 배운 방법도 지움. " : ""}
            아래 ‘삭제한 확장’에서 되살리기 가능.
          </p>
          <div className="k-acts">
            <button type="button" className="k-btn is-small" onClick={() => setMode(null)} disabled={busy}>
              그대로 두기
            </button>
            <button type="button" className="k-btn is-small is-armed" disabled={busy} onClick={() => void act(() => api.removeExtension(item.id))}>
              삭제
            </button>
          </div>
        </div>
      )}
    </div>
  );
}

export function ExtensionsSettings({ onChanged, onAuthError }: { onChanged?: () => void; onAuthError: () => void }) {
  const [view, setView] = useState<ExtensionsView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<number | null>(null);
  const load = useCallback(() => {
    api.extensions().then(
      (next) => {
        setView(next);
        setError(null);
      },
      (reason: unknown) => {
        if (reason instanceof AuthError) onAuthError();
        else setError(failure(reason));
      },
    );
  }, [onAuthError]);
  useEffect(load, [load]);
  const changed = () => {
    load();
    onChanged?.();
  };
  async function restore(id: number) {
    setBusy(id);
    setError(null);
    try {
      await api.restoreExtension(id);
      changed();
    } catch (reason) {
      if (reason instanceof AuthError) onAuthError();
      else setError(failure(reason));
    } finally {
      setBusy(null);
    }
  }
  if (!view) {
    return error ? (
      <p className="banner bad" role="alert">
        {error}
      </p>
    ) : (
      <PageSkeleton />
    );
  }
  return (
    <div className="settings-general k-xsettings">
      {error && (
        <p className="banner bad" role="alert">
          {error}
        </p>
      )}
      <section className="setting-group" aria-labelledby="x-items">
        <h3 id="x-items">추가한 확장</h3>
        {view.items.length === 0 ? (
          <p className="k-group k-group-empty">추가한 확장 없음. 대화에서 원하는 화면 카드나 자동화를 말하면 초안을 보여 줌.</p>
        ) : (
          <div className="k-group">
            {view.items.map((item) => (
              <ExtensionRow key={item.id} item={item} onChanged={changed} onAuthError={onAuthError} />
            ))}
          </div>
        )}
        <p className="hint k-group-foot">
          <span className="num">
            {view.items.length} / {view.max}개.
          </span>{" "}
          끄면 화면 카드는 숨기고 자동화의 약속은 멈춤. Kairos가 만든 코드는 저장하거나 실행하지 않음.
        </p>
      </section>
      {view.removed.length > 0 && (
        <section className="setting-group" aria-labelledby="x-removed">
          <h3 id="x-removed">삭제한 확장</h3>
          <div className="k-group">
            {view.removed.map((item) => (
              <div key={item.id} className="setting-row is-inline">
                <span className="k-goalrow-main">
                  <span className="setting-label">{item.name}</span>
                  <small className="num">
                    {KIND_LABEL[item.kind] ?? item.kind} · {formatDateTime(item.removed_at)} 삭제
                  </small>
                </span>
                <button type="button" className="k-btn is-small" disabled={busy !== null} onClick={() => void restore(item.id)}>
                  {busy === item.id ? "되살리는 중…" : "되살리기"}
                </button>
              </div>
            ))}
          </div>
        </section>
      )}
    </div>
  );
}
