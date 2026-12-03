// Under the composer: the conversation's model, which he can change from the next answer on,
// and how much of the conversation the model reads now (the context), against the point where
// Kairos closes the session with a handoff note and opens a new one. Both come from the desk's
// live state; the model list is fetched when the menu opens.

import { useEffect, useLayoutEffect, useRef, useState, type KeyboardEvent, type ReactNode, type RefObject } from "react";
import { particle } from "./address";
import { AuthError, api } from "./api";
import { Icon } from "./icons";
import { costShort, modelNote } from "./ModelBudget";
import type { ContextView, DeskModelView, DeskView, ModelOption, ThreadModelView } from "./types";

/** At this share of the bound the context line turns to a warning. */
const WARN_AT = 0.8;
/** How long a note under the composer stays after a change made while the desk answers. */
const NOTICE_MS = 8000;

/** "Sonnet 5.5" for "Claude Sonnet 5.5": the button is small. */
export function shortModelName(name: string): string {
  return name.replace(/^Claude\s+/i, "");
}

function grouped(amount: number): string {
  return Math.round(amount).toLocaleString("ko-KR");
}

/** "한 시간", "5분". */
function idleWords(minutes: number): string {
  if (minutes >= 60 && minutes % 60 === 0) return minutes === 60 ? "한 시간" : `${minutes / 60}시간`;
  return `${minutes}분`;
}

/** Closes `onClose` on a press outside `root` or on Escape (focus goes back to `trigger`). */
function useDismiss(open: boolean, root: RefObject<HTMLElement | null>, trigger: RefObject<HTMLElement | null>, onClose: () => void) {
  const close = useRef(onClose);
  close.current = onClose;
  useEffect(() => {
    if (!open) return;
    const onPointer = (event: PointerEvent) => {
      if (root.current && !root.current.contains(event.target as Node)) close.current();
    };
    const onKey = (event: globalThis.KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      event.stopPropagation();
      close.current();
      trigger.current?.focus();
    };
    document.addEventListener("pointerdown", onPointer);
    document.addEventListener("keydown", onKey, true);
    return () => {
      document.removeEventListener("pointerdown", onPointer);
      document.removeEventListener("keydown", onKey, true);
    };
  }, [open, root, trigger]);
}

interface FootProps {
  desk: DeskView | null;
  onOpenSettings: () => void;
  onAuthError: () => void;
}

export function ComposerFoot({ desk, onOpenSettings, onAuthError }: FootProps) {
  const [notice, setNotice] = useState<string | null>(null);
  const busy = desk?.busy ?? false;

  // A change made while the desk answered is said until that answer ends.
  useEffect(() => {
    if (!notice) return;
    if (!busy) {
      const timer = window.setTimeout(() => setNotice(null), 1200);
      return () => window.clearTimeout(timer);
    }
    const timer = window.setTimeout(() => setNotice(null), NOTICE_MS);
    return () => window.clearTimeout(timer);
  }, [notice, busy]);

  if (!desk) return null;
  return (
    <div className="k-composer-foot">
      <ModelPicker
        model={desk.model}
        busy={busy}
        onOpenSettings={onOpenSettings}
        onAuthError={onAuthError}
        onChanged={(view) => {
          if (view.busy) setNotice(`지금 하는 답은 그대로 마치고, 다음 답부터 ${view.current.name}${particle(view.current.name, "으로/로")} 답해요.`);
        }}
      />
      {notice ? (
        <p className="k-foot-note" role="status">
          {notice}
        </p>
      ) : (
        <ContextLine context={desk.context} model={desk.model} />
      )}
    </div>
  );
}

// ---- the model ------------------------------------------------------------------------------

interface Row {
  id: string;
  name: string;
  note: string;
  cost: string;
  costTitle: string;
}

function rowOf(option: ModelOption): Row {
  return {
    id: option.id,
    name: option.name,
    note: modelNote(option),
    cost: costShort(option),
    costTitle: option.recommended ? "값을 견주는 기준인 Kairos의 기본 모델" : "Kairos 기본 모델과 견준 토큰당 값",
  };
}

interface PickerProps {
  model: DeskModelView;
  busy: boolean;
  onOpenSettings: () => void;
  onAuthError: () => void;
  onChanged: (view: ThreadModelView) => void;
}

function ModelPicker({ model, busy, onOpenSettings, onAuthError, onChanged }: PickerProps) {
  const [open, setOpen] = useState(false);
  const [view, setView] = useState<ThreadModelView | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [saving, setSaving] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [older, setOlder] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const menu = useRef<HTMLDivElement>(null);
  // Where the focus goes once the items are drawn: the checked one, the first or the last.
  const focusOn = useRef<"checked" | "first" | "last" | null>(null);

  const close = () => {
    setOpen(false);
    setError(null);
  };
  useDismiss(open, root, trigger, close);

  const load = () => {
    setLoadError(null);
    api.threadModel().then(setView, (failure: unknown) => {
      if (failure instanceof AuthError) onAuthError();
      else setLoadError("모델 목록을 불러오지 못했어요.");
    });
  };

  const show = (focus: "checked" | "first" | "last") => {
    focusOn.current = focus;
    setOpen(true);
    setError(null);
    load();
  };

  const items = () => Array.from(menu.current?.querySelectorAll<HTMLElement>("[data-item]") ?? []);

  useLayoutEffect(() => {
    if (!open || !focusOn.current) return;
    const list = items();
    if (list.length === 0) {
      menu.current?.focus();
      return;
    }
    const checked = list.find((item) => item.getAttribute("aria-checked") === "true");
    const target = focusOn.current === "last" ? list[list.length - 1] : focusOn.current === "checked" ? (checked ?? list[0]) : list[0];
    target?.focus();
    // Keep the focus where it is once the list has come; only the first draw places it.
    if (view) focusOn.current = null;
  });

  function onTriggerKey(event: KeyboardEvent<HTMLButtonElement>) {
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      show(event.key === "ArrowUp" ? "last" : "checked");
    }
  }

  function onMenuKey(event: KeyboardEvent<HTMLDivElement>) {
    const list = items();
    const at = list.indexOf(document.activeElement as HTMLElement);
    const move = (index: number) => list[(index + list.length) % list.length]?.focus();
    switch (event.key) {
      case "ArrowDown":
        event.preventDefault();
        move(at + 1);
        break;
      case "ArrowUp":
        event.preventDefault();
        move(at < 0 ? list.length - 1 : at - 1);
        break;
      case "Home":
        event.preventDefault();
        move(0);
        break;
      case "End":
        event.preventDefault();
        move(list.length - 1);
        break;
      case "Tab":
        close();
        break;
    }
  }

  async function pick(id: string | null) {
    if (saving) return;
    const current = view?.current ?? model;
    const same = id === null ? !current.chosen : id === current.id;
    if (same) {
      close();
      trigger.current?.focus();
      return;
    }
    setSaving(id ?? "default");
    setError(null);
    try {
      const next = await api.setThreadModel(id);
      setView(next);
      close();
      trigger.current?.focus();
      onChanged(next);
    } catch (failure) {
      if (failure instanceof AuthError) onAuthError();
      else setError(failure instanceof Error ? failure.message : "모델을 바꾸지 못했어요.");
    } finally {
      setSaving(null);
    }
  }

  const current = model.id;
  const options = view?.options ?? [];
  const known = options.some((option) => option.id === current);
  // The settings' model first, then the newest of each family; the one in use stays in sight.
  const latest = options
    .filter((option) => option.latest || option.id === current || option.id === model.default_id)
    .sort((a, b) => Number(b.id === model.default_id) - Number(a.id === model.default_id));
  const rest = options.filter((option) => !latest.includes(option));
  const rows: Row[] = [
    ...(view && !known ? [{ id: current, name: model.name, note: "목록에 없는 모델이에요", cost: "", costTitle: "" }] : []),
    ...latest.map(rowOf),
    ...(older ? rest.map(rowOf) : []),
  ];

  const row = (item: Row) => {
    const checked = item.id === current;
    return (
      <button
        key={item.id}
        type="button"
        role="menuitemradio"
        aria-checked={checked}
        data-item=""
        tabIndex={-1}
        className={`k-mm-row${checked ? " is-on" : ""}`}
        aria-busy={saving === item.id || undefined}
        onClick={() => void pick(item.id)}
      >
        <span className="k-mm-check" aria-hidden="true">
          {checked && <Icon name="check" size={16} />}
        </span>
        <span className="k-mm-main">
          <span className="k-mm-name">
            {item.name}
            {item.id === model.default_id && (
              <span className="k-model-tag" title="설정에 저장된 모델">
                설정
              </span>
            )}
          </span>
          <small>{saving === item.id ? "바꾸는 중…" : item.note}</small>
        </span>
        {item.cost && (
          <span className="k-mm-cost num" title={item.costTitle}>
            {item.cost}
          </span>
        )}
      </button>
    );
  };

  let body: ReactNode;
  if (!view && loadError) {
    body = (
      <div className="k-mm-empty" role="alert">
        <span>{loadError}</span>
        <button type="button" className="k-link" data-item="" tabIndex={-1} onClick={load}>
          다시 불러오기
        </button>
      </div>
    );
  } else if (!view) {
    body = (
      <div className="k-mm-empty" aria-busy="true">
        <i className="k-spin" aria-hidden="true" />
        <span>모델 목록을 불러오는 중…</span>
      </div>
    );
  } else {
    body = (
      <>
        <div className="k-mm-list" role="group" aria-label="모델">
          {rows.map(row)}
        </div>
        {rest.length > 0 && (
          <button type="button" role="menuitem" data-item="" tabIndex={-1} className="k-mm-more" aria-expanded={older} onClick={() => setOlder((value) => !value)}>
            {older ? "이전 모델 접기" : `이전 모델 ${rest.length}개 더 보기`}
            <Icon name="chevron" size={14} />
          </button>
        )}
      </>
    );
  }

  return (
    <div className="k-model" ref={root}>
      <button
        ref={trigger}
        type="button"
        className={`k-model-btn${open ? " is-open" : ""}${model.chosen ? " is-chosen" : ""}`}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls={open ? "k-model-menu" : undefined}
        aria-label={`모델: ${model.name}${model.chosen ? " (이 대화에서 고름)" : ""}. 바꾸기`}
        title={model.chosen ? `이 대화에서 고른 모델 · 설정한 모델은 ${model.default_name}` : "이 대화의 모델 · 바꾸기"}
        onClick={() => (open ? close() : show("checked"))}
        onKeyDown={onTriggerKey}
      >
        <Icon name="spark" size={14} />
        <span>{shortModelName(model.name)}</span>
        <svg className="k-model-caret" width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
          <path d="M2 3.5 5 6.5 8 3.5" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" />
        </svg>
      </button>
      {open && (
        <>
          <div className="k-mm-scrim" aria-hidden="true" onClick={close} />
          <div id="k-model-menu" ref={menu} className="k-model-menu" role="menu" aria-label="이 대화의 모델" tabIndex={-1} onKeyDown={onMenuKey}>
            <div className="k-mm-head">
              <b>이 대화의 모델</b>
              <span>{busy || view?.busy ? "지금 하는 답은 그대로 마치고, 다음 답부터 바뀌어요." : "다음 답부터 쓰고, 새로 맡기는 일도 이 모델로 해요."}</span>
            </div>
            {body}
            {error && (
              <p className="k-mm-error" role="alert">
                {error}
              </p>
            )}
            <div className="k-mm-foot">
              {model.chosen && (
                <button type="button" role="menuitem" data-item="" tabIndex={-1} className="k-mm-action" onClick={() => void pick(null)}>
                  <Icon name="undo" size={15} />
                  <span>
                    설정한 모델로 되돌리기 <small>{model.default_name}</small>
                  </span>
                </button>
              )}
              <button
                type="button"
                role="menuitem"
                data-item=""
                tabIndex={-1}
                className="k-mm-action"
                onClick={() => {
                  close();
                  onOpenSettings();
                }}
              >
                <Icon name="sliders" size={15} />
                <span>모델과 예산 설정</span>
              </button>
            </div>
          </div>
        </>
      )}
    </div>
  );
}

// ---- the context ----------------------------------------------------------------------------

function ContextLine({ context, model }: { context: ContextView; model: DeskModelView }) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  useDismiss(open, root, trigger, () => setOpen(false));

  const { used, limit } = context;
  const share = limit > 0 ? Math.min(1, used / limit) : 0;
  const percent = Math.round(share * 100);
  const warn = share >= WARN_AT;
  const fresh = used === 0;
  const most = context.window ?? null;

  return (
    <div className={`k-ctx${warn ? " is-warn" : ""}`} ref={root}>
      <button
        ref={trigger}
        type="button"
        className="k-ctx-btn"
        aria-expanded={open}
        aria-controls={open ? "k-ctx-about" : undefined}
        aria-label={`컨텍스트 ${grouped(used)} / ${grouped(limit)} 토큰, ${percent}%${warn ? ", 곧 정리해요" : ""}. 설명 보기`}
        title="모델이 지금 대화에서 읽는 양 · 눌러서 자세히"
        onClick={() => setOpen((value) => !value)}
      >
        <span className="k-ctx-text num">
          <span className="k-ctx-label">{fresh ? "새 컨텍스트" : "컨텍스트"}</span>
          <span className="k-ctx-long">
            {" "}
            {grouped(used)} / {grouped(limit)} 토큰 ·
          </span>{" "}
          {percent}%{warn && <span className="k-ctx-warn"> · 곧 정리해요</span>}
        </span>
        <span className="k-ctx-bar" aria-hidden="true">
          <i style={{ transform: `translateX(${Math.max(share > 0 ? 3 : 0, percent) - 100}%)` }} />
        </span>
      </button>
      {open && (
        <div id="k-ctx-about" className="k-ctx-about" role="dialog" aria-label="컨텍스트 설명">
          <b>컨텍스트</b>
          <p>
            {fresh ? (
              <>새 세션이라 아직 읽은 양이 없어요. 다음 답부터 채워져요.</>
            ) : (
              <>
                {model.name}
                {particle(model.name, "이/가")} 지금 대화에서 한 번에 읽는 양이에요. 안내문과 기억, 최근 대화와 도구 결과를 모두 합쳐 마지막 답 기준{" "}
                <b className="num">{grouped(used)}</b> 토큰이에요.
              </>
            )}
          </p>
          <p>
            <b className="num">{grouped(limit)}</b> 토큰에 이르면 그 답을 마친 뒤 지금까지의 대화를 인계 메모로 정리하고 새 세션을 열어요. 새 세션은 그 메모와 최근 대화 몇 마디로 시작하니, 오래된 세부 내용은 흐려질 수 있어요.
            {most !== null && most > limit && ` 모델은 ${grouped(most)} 토큰까지 읽을 수 있지만, 속도와 비용을 위해 그보다 먼저 정리해요.`}
          </p>
          <p>
            {grouped(context.cold_limit)} 토큰을 넘긴 채 {idleWords(context.idle_minutes)} 넘게 쉬었다가 말을 걸면, 답하기 전에 먼저 정리해요. 대화 기록을 지우면 새 세션으로 처음부터 시작해요.
          </p>
        </div>
      )}
    </div>
  );
}
