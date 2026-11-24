// Model, effort and tools for one conversation: the picker shared with the
// settings screen, the form, the control in the composer and the dialog opened
// from the conversation menu.

import { useEffect, useId, useLayoutEffect, useRef, useState, type CSSProperties, type FormEvent } from "react";
import { AuthError, api } from "./api";
import { EFFORT_LABEL, modelLabel } from "./format";
import { Icon } from "./icons";
import type { Info, TaskOptions } from "./types";

const EFFORTS = ["low", "medium", "high", "xhigh", "max"] as const;
const CUSTOM = "__custom";

/** A select of the known models, with a text field for any other name. */
export function ModelPicker({
  id,
  value,
  models,
  onChange,
  defaultLabel,
  invalid,
}: {
  id: string;
  value: string;
  models: string[];
  onChange: (value: string) => void;
  /** With a label, an empty value is allowed and means "the default". */
  defaultLabel?: string;
  invalid?: boolean;
}) {
  const known = value !== "" && models.includes(value);
  const [custom, setCustom] = useState(value !== "" && !known);
  const showText = custom || (value !== "" && !known);
  return (
    <div className="model-picker">
      <select
        id={id}
        value={showText ? CUSTOM : value}
        aria-invalid={invalid || undefined}
        onChange={(event) => {
          if (event.target.value === CUSTOM) {
            setCustom(true);
            if (known || value === "") onChange("");
          } else {
            setCustom(false);
            onChange(event.target.value);
          }
        }}
      >
        {defaultLabel !== undefined && <option value="">{defaultLabel}</option>}
        {models.map((model) => (
          <option key={model} value={model}>
            {modelLabel(model)}
          </option>
        ))}
        <option value={CUSTOM}>직접 입력…</option>
      </select>
      {showText && (
        <input
          aria-label="모델 이름"
          value={value}
          onChange={(event) => onChange(event.target.value)}
          placeholder="예: claude-sonnet-5-5"
          spellCheck={false}
          aria-invalid={invalid || undefined}
        />
      )}
    </div>
  );
}

export function isCustomized(options: TaskOptions): boolean {
  return (
    !!options.model ||
    !!options.effort ||
    options.web != null ||
    options.desktop != null ||
    options.memory != null ||
    options.skills != null
  );
}

/** What the options change, in a few words. */
export function summarizeOptions(options: TaskOptions, info: Info): string {
  const parts: string[] = [];
  if (options.model) parts.push(modelLabel(options.model));
  if (options.effort) parts.push(`강도 ${EFFORT_LABEL[options.effort] ?? options.effort}`);
  for (const tool of TOOLS) {
    const value = options[tool.key];
    if (value != null && value !== tool.initial(info)) parts.push(`${tool.label} ${value ? "켬" : "끔"}`);
  }
  return parts.join(" · ");
}

type ToolKey = "web" | "desktop" | "memory" | "skills";

const TOOLS: { key: ToolKey; label: string; hint: string; initial: (info: Info) => boolean }[] = [
  { key: "web", label: "웹 검색", hint: "인터넷에서 찾고 페이지를 읽습니다", initial: (info) => info.web },
  { key: "desktop", label: "화면 조작", hint: "화면을 보고 마우스·키보드를 씁니다", initial: (info) => info.desktop },
  { key: "memory", label: "기억", hint: "선호와 사실을 기억하고 불러옵니다", initial: (info) => info.memory },
  { key: "skills", label: "배운 절차", hint: "저장된 스킬을 쓰고 새로 저장합니다", initial: (info) => info.skills },
];

export function OptionsForm({
  info,
  value,
  onChange,
}: {
  info: Info;
  value: TaskOptions;
  onChange: (next: TaskOptions) => void;
}) {
  const uid = useId();
  const set = (patch: Partial<TaskOptions>) => onChange({ ...value, ...patch });
  return (
    <div className="options-form">
      <div className="field">
        <label className="label" htmlFor={`${uid}-model`}>
          모델
        </label>
        <ModelPicker
          id={`${uid}-model`}
          value={value.model ?? ""}
          models={info.models}
          defaultLabel={`기본값 (${modelLabel(info.model)})`}
          onChange={(model) => set({ model: model || null })}
        />
      </div>
      <div className="field">
        <label className="label" htmlFor={`${uid}-effort`}>
          추론 강도
        </label>
        <select
          id={`${uid}-effort`}
          value={value.effort ?? ""}
          onChange={(event) => set({ effort: event.target.value || null })}
        >
          <option value="">기본값 ({EFFORT_LABEL[info.effort] ?? info.effort})</option>
          {EFFORTS.map((effort) => (
            <option key={effort} value={effort}>
              {EFFORT_LABEL[effort]}
            </option>
          ))}
        </select>
      </div>
      <fieldset className="field tool-switches">
        <legend className="label">도구</legend>
        {TOOLS.map((tool) => {
          const initial = tool.initial(info);
          const effective = value[tool.key] ?? initial;
          const blocked = tool.key === "desktop" && !info.desktop_supported;
          return (
            <label key={tool.key} className={`switch-row ${blocked ? "disabled" : ""}`}>
              <input
                type="checkbox"
                role="switch"
                checked={blocked ? false : effective}
                disabled={blocked}
                onChange={(event) => {
                  const patch: Partial<TaskOptions> = {};
                  patch[tool.key] = event.target.checked === initial ? null : event.target.checked;
                  set(patch);
                }}
              />
              <span className="switch-text">
                <span className="switch-name">{tool.label}</span>
                <span className="switch-hint">
                  {blocked ? "이 PC에서는 쓸 수 없습니다" : tool.hint}
                  {!blocked && value[tool.key] != null ? ` · 기본은 ${initial ? "켜짐" : "꺼짐"}` : ""}
                </span>
              </span>
            </label>
          );
        })}
      </fieldset>
    </div>
  );
}

/** The 옵션 button of the composer. The choices apply to this conversation only. */
export function OptionsControl({
  info,
  value,
  onChange,
  disabled,
}: {
  info: Info;
  value: TaskOptions;
  onChange: (next: TaskOptions) => void;
  disabled?: boolean;
}) {
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (!open) return;
    function onKey(event: KeyboardEvent) {
      if (event.key === "Escape") {
        event.stopPropagation();
        setOpen(false);
        trigger.current?.focus();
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
  // Opens on the side of the button with more room, and scrolls when neither side fits.
  const [place, setPlace] = useState<{ up: boolean; room: number } | null>(null);
  const pop = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (!open || !trigger.current || !pop.current) {
      setPlace(null);
      return;
    }
    const rect = trigger.current.getBoundingClientRect();
    const below = window.innerHeight - rect.bottom - 16;
    const above = rect.top - 16;
    const need = pop.current.scrollHeight;
    const up = need > below && above > below;
    setPlace({ up, room: Math.max(up ? above : below, 160) });
  }, [open]);
  const popStyle: CSSProperties | undefined = place
    ? place.up
      ? { top: "auto", bottom: "calc(100% + 6px)", maxHeight: place.room, overflowY: "auto" }
      : { maxHeight: place.room, overflowY: "auto" }
    : undefined;
  const customized = isCustomized(value);
  const summary = summarizeOptions(value, info);
  return (
    <div className="menu-root options-root" ref={root}>
      <button
        ref={trigger}
        type="button"
        className={`chip-button toggle ${customized ? "on" : ""}`}
        aria-haspopup="dialog"
        aria-expanded={open}
        disabled={disabled}
        onClick={() => setOpen((current) => !current)}
        title="이 대화에만 적용할 모델, 추론 강도, 도구"
      >
        <Icon name="sliders" size={14} />
        <span className="chip-text">{customized && summary ? summary : "옵션"}</span>
      </button>
      {open && (
        <div className="menu options-pop" role="dialog" aria-label="이 대화의 옵션" ref={pop} style={popStyle}>
          <p className="menu-heading">이 대화의 옵션</p>
          <OptionsForm info={info} value={value} onChange={onChange} />
          <div className="options-foot">
            <span className="hint">이 대화에만 적용됩니다. 기본값은 설정에서 바꿉니다.</span>
            {customized && (
              <button type="button" className="link" onClick={() => onChange({})}>
                기본값으로
              </button>
            )}
          </div>
        </div>
      )}
    </div>
  );
}

/** Edits the options of an existing conversation, for its next run. */
export function OptionsDialog({
  taskId,
  info,
  initial,
  running,
  onSaved,
  onAuthError,
  onClose,
}: {
  taskId: string;
  info: Info;
  initial: TaskOptions;
  running: boolean;
  onSaved: () => void;
  onAuthError: () => void;
  onClose: () => void;
}) {
  const [value, setValue] = useState<TaskOptions>(initial);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    function onKey(event: KeyboardEvent) {
      if (event.key === "Escape") {
        event.stopPropagation();
        onClose();
      }
    }
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [onClose]);

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      await api.update(taskId, { options: value });
      onSaved();
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
      else setError(err instanceof Error ? err.message : String(err));
      setBusy(false);
    }
  }

  return (
    <div className="overlay" onMouseDown={(event) => event.target === event.currentTarget && onClose()}>
      <form
        className="dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="options-title"
        onSubmit={(event) => void submit(event)}
      >
        <h2 id="options-title">이 대화의 옵션</h2>
        <p className="hint">
          {running
            ? "지금 진행 중인 작업은 시작할 때의 설정으로 끝까지 갑니다. 바꾼 값은 다음에 보내는 메시지부터 적용됩니다."
            : "바꾼 값은 다음에 보내는 메시지부터 적용됩니다. 모델을 바꾸면 이전 내용은 그대로 이어서 보냅니다."}
        </p>
        <OptionsForm info={info} value={value} onChange={setValue} />
        {error && (
          <p className="banner bad" role="alert">
            {error}
          </p>
        )}
        <div className="dialog-actions">
          {isCustomized(value) && (
            <button type="button" className="secondary" onClick={() => setValue({})}>
              기본값으로
            </button>
          )}
          <span className="grow" />
          <button type="button" className="secondary" onClick={onClose}>
            취소
          </button>
          <button type="submit" className="primary" disabled={busy}>
            저장
          </button>
        </div>
      </form>
    </div>
  );
}
