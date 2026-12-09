// 모델과 예산: which Claude model Kairos thinks with, how hard a job thinks, and how much it may
// spend. Limits are typed in won and stored in dollars at the rate under 자세히. Nothing saves
// until 저장, because the fields depend on each other (effort on the model, the per-task limit
// on the day's); a save applies at once to the next answer and the next job.

import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { particle } from "./address";
import { ApiError, AuthError, api } from "./api";
import { EFFORT_LABEL, modelLabel } from "./format";
import { Icon } from "./icons";
import { SAVED_MS } from "./KeyForm";
import { PageSkeleton } from "./Skeleton";
import { won } from "./Spend";
import type { ConfigView, DeskModelView, ModelOption, Usage } from "./types";

type Values = Record<string, string | number | boolean | string[] | null>;

interface Draft {
  model: string;
  effort: string;
  maxTokens: string;
  compactAt: string;
  /** `llm.conversation_context`: where the conversation is tidied into a new session. */
  context: string;
  fallback: boolean;
  daily: string;
  perTask: string;
  rate: string;
}

const EFFORT_ORDER = ["low", "medium", "high", "xhigh", "max"];

/** The choices of `llm.conversation_context`, as the setting lists them. */
const CONTEXT_CHOICES: { id: string; label: string }[] = [
  { id: "standard", label: "기본" },
  { id: "wide", label: "40만 토큰" },
  { id: "max", label: "모델 최대" },
];

/** One plain line on what the family is good at; from Anthropic's own lineup. */
const FAMILY_LINE: Record<string, string> = {
  fable: "가장 어려운 일에 강하지만 느림",
  mythos: "가장 어려운 일에 강하지만 느림",
  opus: "어려운 일에 강하고 속도와 균형 맞음",
  sonnet: "더 빠르고 웬만한 일은 충분히 처리",
  haiku: "가장 빠르지만 어려운 일에는 약함",
};

/** `28,000` for 28000; an empty string for a number that is not one. */
function grouped(amount: number): string {
  return Number.isFinite(amount) ? Math.round(amount).toLocaleString("ko-KR") : "";
}

/** A typed amount: commas, spaces and a trailing 원 are allowed. `NaN` when it is not a number. */
function parseAmount(text: string): number {
  const cleaned = text.replace(/[,\s원]/g, "");
  return cleaned === "" ? Number.NaN : Number(cleaned);
}

/** The level a run actually gets: the strongest the model takes that is not above the wish,
 * else its weakest (as `Model::effort_for` on the server). */
export function effortFor(efforts: string[], wanted: string): string | null {
  const rank = (level: string) => EFFORT_ORDER.indexOf(level);
  const below = efforts.filter((level) => rank(level) <= rank(wanted)).sort((a, b) => rank(b) - rank(a));
  return below[0] ?? [...efforts].sort((a, b) => rank(a) - rank(b))[0] ?? null;
}

/** "기본 모델의 2배", "절반", "40분의 1": the price per token against the default model. */
function costWords(ratio: number | null): string {
  if (ratio === null) return "가격표에 없어 쓴 돈을 높게 잡아 셈";
  if (Math.abs(ratio - 1) < 0.005) return "값은 기본 모델과 같음";
  if (ratio > 1) return `값은 기본 모델의 ${Number(ratio.toFixed(2))}배`;
  if (Math.abs(ratio - 0.5) < 0.005) return "값은 기본 모델의 절반";
  if (ratio > 0.2) return `값은 기본 모델의 ${Math.round(ratio * 100)}%`;
  return `값은 기본 모델의 ${Math.round(1 / ratio)}분의 1`;
}

/** The price against the default model, short, for the right edge of a row. */
export function costShort(option: ModelOption): string {
  const ratio = option.cost_ratio;
  if (option.recommended) return "기준 값";
  if (ratio === null) return "가격 모름";
  if (Math.abs(ratio - 1) < 0.005) return "같은 값";
  if (ratio > 1) return `${Number(ratio.toFixed(2))}배`;
  if (Math.abs(ratio - 0.5) < 0.005) return "절반";
  if (ratio > 0.2) return `${Math.round(ratio * 100)}%`;
  return `${Math.round(1 / ratio)}분의 1`;
}

/** Where the conversation is tidied on `option` for `choice`, what that costs, and what a price
 * step on the model means for it. */
function contextNote(option: ModelOption | null, choice: string): string {
  const bound = option?.context_bounds[choice];
  const parts = [
    `${option && bound !== undefined ? `${option.name}에서는 대화가 ${grouped(bound)} 토큰에 이르면` : "대화가 이만큼 길어지면"} 인계 메모로 정리하고 새 세션 시작.`,
    "넓힐수록 오래된 내용을 자세히 기억하지만 답할 때마다 대화 전체를 다시 읽으므로 한 번 답하는 비용 증가.",
  ];
  const step = option?.price_step ?? null;
  if (step !== null && bound !== undefined && bound > step) parts.push(`다만 이 모델은 ${grouped(step)} 토큰이 넘는 요청부터 토큰당 값이 더 비쌈.`);
  else if (step !== null && choice === "standard") parts.push(`이 모델은 ${grouped(step)} 토큰이 넘는 요청부터 값이 비싸지므로 기본에서는 그 전에 정리.`);
  return parts.join(" ");
}

/** One line on a model: what it is good at, and what it cannot do. */
export function modelNote(option: ModelOption): string {
  const parts = [FAMILY_LINE[option.family] ?? "Kairos가 자세히 모르는 모델"];
  if (!option.screen) parts.push("화면 조작 불가");
  return parts.join(" · ");
}

function draftOf(view: ConfigView): Draft {
  const value = (key: string) => {
    const field = view.fields.find((entry) => entry.key === key);
    return field?.value ?? field?.default ?? null;
  };
  const number = (key: string) => {
    const found = value(key);
    return typeof found === "number" ? found : Number.NaN;
  };
  const rate = number("budget.won_per_usd");
  return {
    model: String(value("llm.model") ?? ""),
    effort: String(value("llm.effort") ?? "high"),
    maxTokens: grouped(number("llm.max_tokens")),
    compactAt: grouped(number("llm.compact_at_tokens")),
    context: String(value("llm.conversation_context") ?? "standard"),
    fallback: value("llm.refusal_fallback") === true,
    daily: grouped(number("budget.daily_usd") * rate),
    perTask: grouped(number("budget.per_task_usd") * rate),
    rate: grouped(rate),
  };
}

/** Problems a save would be refused for, by setting key, in the server's words where it has them. */
function check(draft: Draft): Record<string, string> {
  const problems: Record<string, string> = {};
  const daily = parseAmount(draft.daily);
  const perTask = parseAmount(draft.perTask);
  const rate = parseAmount(draft.rate);
  const maxTokens = parseAmount(draft.maxTokens);
  const compactAt = parseAmount(draft.compactAt);
  const positive = "0보다 큰 금액 입력 필요.";
  if (!(daily > 0)) problems["budget.daily_usd"] = positive;
  if (!(perTask > 0)) problems["budget.per_task_usd"] = positive;
  else if (daily > 0 && perTask > daily) problems["budget.per_task_usd"] = "일 하나 한도는 하루 한도보다 클 수 없음.";
  if (!(rate > 0)) problems["budget.won_per_usd"] = "0보다 큰 숫자 입력 필요.";
  if (!Number.isInteger(maxTokens) || maxTokens < 1 || maxTokens > 128_000) {
    problems["llm.max_tokens"] = "1 이상 128,000 이하의 정수 입력 필요.";
  }
  if (!Number.isInteger(compactAt) || (compactAt !== 0 && (compactAt < 50_000 || compactAt > 10_000_000))) {
    problems["llm.compact_at_tokens"] = "0(끄기) 또는 50,000 이상 10,000,000 이하 입력 필요.";
  }
  return problems;
}

/** Dollars from won, rounded so the config file stays readable. */
function dollars(amount: number, rate: number): number {
  return Math.round((amount / rate) * 1_000_000) / 1_000_000;
}

/** What changed against `base`, as config values. */
function changes(draft: Draft, base: Draft): Values {
  const values: Values = {};
  if (draft.model !== base.model) values["llm.model"] = draft.model;
  if (draft.effort !== base.effort) values["llm.effort"] = draft.effort;
  if (parseAmount(draft.maxTokens) !== parseAmount(base.maxTokens)) values["llm.max_tokens"] = parseAmount(draft.maxTokens);
  if (parseAmount(draft.compactAt) !== parseAmount(base.compactAt)) {
    values["llm.compact_at_tokens"] = parseAmount(draft.compactAt);
  }
  if (draft.context !== base.context) values["llm.conversation_context"] = draft.context;
  if (draft.fallback !== base.fallback) values["llm.refusal_fallback"] = draft.fallback;
  const rate = parseAmount(draft.rate);
  const rateChanged = rate !== parseAmount(base.rate);
  if (rateChanged) values["budget.won_per_usd"] = rate;
  // The limits are kept as typed in won, so a new rate converts them again.
  if (rateChanged || parseAmount(draft.daily) !== parseAmount(base.daily)) {
    values["budget.daily_usd"] = dollars(parseAmount(draft.daily), rate);
  }
  if (rateChanged || parseAmount(draft.perTask) !== parseAmount(base.perTask)) {
    values["budget.per_task_usd"] = dollars(parseAmount(draft.perTask), rate);
  }
  return values;
}

const DETAIL_MODEL = ["llm.max_tokens", "llm.compact_at_tokens", "llm.refusal_fallback"];

/** A limit a link can open 모델과 예산 on. */
export type LimitField = "daily" | "per_task";

interface Props {
  onChanged: () => void;
  onAuthError: () => void;
  onOpenSpend: () => void;
  /** Opened to raise a limit: that limit's field takes the focus once the page has loaded. */
  focusLimit?: LimitField | null;
}

export function ModelBudget({ onChanged, onAuthError, onOpenSpend, focusLimit = null }: Props) {
  const [view, setView] = useState<ConfigView | null>(null);
  const [usage, setUsage] = useState<Usage | null>(null);
  const [base, setBase] = useState<Draft | null>(null);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [saveError, setSaveError] = useState<string | null>(null);
  const [fieldErrors, setFieldErrors] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);
  // The save button reads "저장됨" for a moment after a save.
  const [saved, setSaved] = useState(false);
  const [effortNote, setEffortNote] = useState<string | null>(null);
  const [showOlder, setShowOlder] = useState(false);
  const [modelDetails, setModelDetails] = useState(false);
  const [budgetDetails, setBudgetDetails] = useState(false);
  // The model picked in the conversation, apart from this page's.
  const [threadModel, setThreadModel] = useState<DeskModelView | null>(null);

  const loadThreadModel = useCallback(() => {
    api.threadModel().then(
      (view) => setThreadModel(view.current),
      () => setThreadModel(null),
    );
  }, []);

  const adopt = useCallback((next: ConfigView) => {
    setView(next);
    const fresh = draftOf(next);
    setBase(fresh);
    setDraft(fresh);
    setEffortNote(null);
  }, []);

  const loadUsage = useCallback(() => {
    // Without today's spend the page still works; the bar is left out.
    api.usage(1).then(setUsage, (error: unknown) => {
      if (error instanceof AuthError) onAuthError();
    });
  }, [onAuthError]);

  useEffect(() => {
    let cancelled = false;
    api
      .config()
      .then((next) => !cancelled && adopt(next))
      .catch((error: unknown) => {
        if (cancelled) return;
        if (error instanceof AuthError) onAuthError();
        else setLoadError(error instanceof Error ? error.message : String(error));
      });
    loadUsage();
    loadThreadModel();
    return () => {
      cancelled = true;
    };
  }, [adopt, loadUsage, loadThreadModel, onAuthError]);

  const problems = useMemo(() => (draft ? check(draft) : {}), [draft]);

  const loaded = draft !== null;
  const focused = useRef(false);
  useEffect(() => {
    if (!focusLimit || !loaded || focused.current) return;
    focused.current = true;
    const field = document.getElementById(focusLimit === "daily" ? "mb-daily" : "mb-per-task");
    if (!(field instanceof HTMLInputElement)) return;
    field.scrollIntoView({ block: "center" });
    field.focus({ preventScroll: true });
    field.select();
  }, [focusLimit, loaded]);

  useEffect(() => {
    if (!saved) return;
    const timer = window.setTimeout(() => setSaved(false), SAVED_MS);
    return () => window.clearTimeout(timer);
  }, [saved]);

  if (loadError) {
    return (
      <p className="banner bad" role="alert">
        {loadError}
      </p>
    );
  }
  if (!view || !draft || !base) return <PageSkeleton />;

  const valid = Object.keys(problems).length === 0;
  const pending = valid ? changes(draft, base) : null;
  const dirty = pending ? Object.keys(pending).length > 0 : JSON.stringify(draft) !== JSON.stringify(base);
  const errorOf = (key: string) => problems[key] ?? fieldErrors[key];
  const options = view.model_options;
  const selected = options.find((option) => option.id === draft.model) ?? null;
  const savedModel = base.model;
  // The conversation runs on the model picked there until a new model is saved here.
  const talking = (threadModel?.chosen && draft.model === savedModel ? options.find((option) => option.id === threadModel.id) : null) ?? selected;

  function edit(patch: Partial<Draft>, keys: string[]) {
    setDraft((current) => (current ? { ...current, ...patch } : current));
    setSaved(false);
    setFieldErrors((current) => {
      const next = { ...current };
      for (const key of keys) delete next[key];
      return next;
    });
  }

  function pickModel(option: ModelOption) {
    if (!draft) return;
    const patch: Partial<Draft> = { model: option.id };
    const effective = effortFor(option.efforts, draft.effort);
    if (option.efforts.length > 0 && effective && effective !== draft.effort) {
      patch.effort = effective;
      setEffortNote(`선택한 사고 강도는 ${option.name}에서 사용 불가. '${EFFORT_LABEL[effective] ?? effective}' 단계로 맞춤.`);
    } else {
      setEffortNote(null);
    }
    edit(patch, ["llm.model", "llm.effort"]);
  }

  async function save() {
    if (!pending || Object.keys(pending).length === 0) return;
    setBusy(true);
    setSaveError(null);
    setFieldErrors({});
    try {
      adopt(await api.saveConfig(pending));
      setSaved(true);
      onChanged();
      loadUsage();
      loadThreadModel();
    } catch (error) {
      if (error instanceof AuthError) onAuthError();
      else if (error instanceof ApiError) {
        setFieldErrors(error.fields);
        setSaveError(error.message);
        if (DETAIL_MODEL.some((key) => error.fields[key])) setModelDetails(true);
        if (error.fields["budget.won_per_usd"]) setBudgetDetails(true);
      } else setSaveError(error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(false);
    }
  }

  function cancel() {
    if (!base) return;
    setDraft(base);
    setFieldErrors({});
    setSaveError(null);
    setEffortNote(null);
  }

  const row = (option: ModelOption) => (
    <label key={option.id} className={`k-mrow${draft.model === option.id ? " is-on" : ""}`}>
      <input type="radio" name="model" checked={draft.model === option.id} disabled={busy} onChange={() => pickModel(option)} />
      <i className="k-radio" aria-hidden="true" />
      <span className="k-mrow-main">
        <span className="k-mrow-name">
          {option.name}
          {option.recommended && <span className="k-model-tag">기본</span>}
          {option.id === savedModel && draft.model !== savedModel && <span className="k-model-tag is-quiet">지금 쓰는 모델</span>}
        </span>
        <small>{modelNote(option)}</small>
      </span>
      <span className="k-mrow-cost num" title={option.recommended ? "Kairos의 기본 모델" : costWords(option.cost_ratio)}>
        {costShort(option)}
      </span>
    </label>
  );

  // The default first, then the newest of each family; a pick among the older ones stays where it is.
  const latest = options
    .filter((option) => option.latest || option.id === savedModel)
    .sort((a, b) => Number(b.recommended) - Number(a.recommended));
  const older = options.filter((option) => !latest.includes(option));
  const unlisted = selected === null;

  const rate = parseAmount(draft.rate);
  const dailyWon = parseAmount(draft.daily);
  const perTaskWon = parseAmount(draft.perTask);
  const limitWon = dailyWon > 0 ? dailyWon : (usage?.daily_limit_usd ?? 0) * (usage?.won_per_usd ?? rate);
  const todayWon = usage ? usage.today_usd * (rate > 0 ? rate : usage.won_per_usd) : 0;
  const share = limitWon > 0 ? Math.min(1, todayWon / limitWon) : 0;
  const reached = usage !== null && limitWon > 0 && todayWon >= limitWon;
  const previewing = parseAmount(draft.daily) !== parseAmount(base.daily);

  const amountField = (key: string, id: string, label: string, text: string, onText: (value: string) => void, unit: string, help: ReactNode) => (
    <div className="setting-row">
      <label className="setting-label" htmlFor={id}>
        {label}
      </label>
      <div className="number-control">
        <input
          id={id}
          type="text"
          inputMode="numeric"
          autoComplete="off"
          value={text}
          disabled={busy}
          aria-invalid={errorOf(key) ? true : undefined}
          aria-describedby={`${id}-help`}
          onChange={(event) => onText(event.target.value)}
          onBlur={() => {
            const amount = parseAmount(text);
            if (Number.isFinite(amount) && grouped(amount) !== text) onText(grouped(amount));
          }}
        />
        <span className="unit">{unit}</span>
      </div>
      {errorOf(key) && <p className="field-error">{errorOf(key)}</p>}
      <p className="hint" id={`${id}-help`}>
        {help}
      </p>
    </div>
  );

  /** A limit in its box: the label, the amount typed in won, and what is wrong with it. */
  const limitBox = (key: string, id: string, label: string, text: string, onText: (value: string) => void) => (
    <div className={`k-bx is-edit ${errorOf(key) ? "is-bad" : ""}`}>
      <label htmlFor={id}>{label}</label>
      <span className="k-bx-input">
        <input
          id={id}
          type="text"
          inputMode="numeric"
          autoComplete="off"
          value={text}
          disabled={busy}
          aria-invalid={errorOf(key) ? true : undefined}
          aria-describedby={errorOf(key) ? `${id}-error` : "mb-budget-hint"}
          onChange={(event) => onText(event.target.value)}
          onBlur={() => {
            const amount = parseAmount(text);
            if (Number.isFinite(amount) && grouped(amount) !== text) onText(grouped(amount));
          }}
        />
        <small>원</small>
      </span>
      {errorOf(key) && (
        <span className="field-error" id={`${id}-error`}>
          {errorOf(key)}
        </span>
      )}
    </div>
  );

  return (
    <div className="settings-general k-model-budget">
      {saveError && Object.keys(fieldErrors).length === 0 && (
        <p className="banner bad" role="alert">
          {saveError}
        </p>
      )}

      <section className="k-sgrp" aria-labelledby="mb-model">
        <h3 id="mb-model">모델</h3>
        <div className="k-mlist k-group" role="radiogroup" aria-labelledby="mb-model">
          {unlisted && (
            <label className="k-mrow is-on">
              <input type="radio" name="model" checked readOnly />
              <i className="k-radio" aria-hidden="true" />
              <span className="k-mrow-main">
                <span className="k-mrow-name">{modelLabel(draft.model)}</span>
                <small>목록에 없는 모델. 그대로 두거나 다른 모델 선택.</small>
              </span>
              <span className="k-mrow-cost" />
            </label>
          )}
          {latest.map(row)}
          {showOlder && older.map(row)}
        </div>
        {older.length > 0 && (
          <button type="button" className="k-link" aria-expanded={showOlder} onClick={() => setShowOlder((open) => !open)}>
            {showOlder ? "이전 모델 접기" : `이전 모델 ${older.length}개 더 보기`}
          </button>
        )}
        {errorOf("llm.model") && <p className="field-error">{errorOf("llm.model")}</p>}
        {threadModel?.chosen && (
          <p className="hint k-thread-model-hint">
            지금 대화는 대화 화면에서 고른 <b>{threadModel.name}</b>
            {particle(threadModel.name, "으로/로")} 답하는 중. 여기서 다른 모델을 저장하면 대화도 그 모델로 바뀜.{" "}
            <button
              type="button"
              className="k-link"
              onClick={() =>
                api.setThreadModel(null).then(
                  (view) => setThreadModel(view.current),
                  (error: unknown) => setSaveError(error instanceof Error ? error.message : String(error)),
                )
              }
            >
              대화도 설정한 모델({threadModel.default_name}){particle(threadModel.default_name, "으로/로")} 되돌리기
            </button>
          </p>
        )}
      </section>

      <section className="k-sgrp" aria-labelledby="mb-effort">
        <h3 id="mb-effort">맡긴 일의 사고 강도</h3>
        {selected && selected.efforts.length === 0 ? (
          <p className="hint">이 모델은 사고 강도 선택 불가.</p>
        ) : (
          <div className="k-segments" role="radiogroup" aria-labelledby="mb-effort">
            {EFFORT_ORDER.filter((level) => !selected || selected.efforts.includes(level)).map((level) => (
              <label key={level} className={draft.effort === level ? "is-on" : undefined}>
                <input
                  type="radio"
                  name="effort"
                  checked={draft.effort === level}
                  disabled={busy}
                  onChange={() => {
                    setEffortNote(null);
                    edit({ effort: level }, ["llm.effort"]);
                  }}
                />
                {EFFORT_LABEL[level] ?? level}
              </label>
            ))}
          </div>
        )}
        {effortNote && <p className="hint">{effortNote}</p>}
        {errorOf("llm.effort") && <p className="field-error">{errorOf("llm.effort")}</p>}
        <p className="hint">높을수록 어려운 일을 잘하지만 느리고 비쌈. 바로 답하는 대화는 항상 낮음.</p>

        <details className="k-more-settings" open={modelDetails} onToggle={(event) => setModelDetails(event.currentTarget.open)}>
          <summary>자세히</summary>
          <div className="k-group">
            {amountField(
              "llm.max_tokens",
              "mb-max-tokens",
              "한 번 답의 최대 길이",
              draft.maxTokens,
              (value) => edit({ maxTokens: value }, ["llm.max_tokens"]),
              "토큰",
              <>
                생각하는 데 쓰는 양까지 포함. 기본 64,000.
                {selected?.max_output ? ` 이 모델은 한 번에 ${grouped(selected.max_output)}까지 가능. 더 크게 적으면 그만큼으로 줄여 보냄.` : ""}
              </>,
            )}
            {amountField(
              "llm.compact_at_tokens",
              "mb-compact",
              "긴 일을 요약하는 시점",
              draft.compactAt,
              (value) => edit({ compactAt: value }, ["llm.compact_at_tokens"]),
              "토큰",
              selected && !selected.compaction
                ? "이 모델은 서버 요약을 지원하지 않아 이 값은 쓰이지 않음."
                : "맡긴 일의 대화가 이만큼 길어지면 앞부분을 서버에서 요약해 이어 감. 0이면 끔. 켤 때는 50,000 이상. 기본 150,000.",
            )}
            <div className="setting-row is-switch">
              <label className="switch-row inline">
                <input
                  type="checkbox"
                  role="switch"
                  checked={draft.fallback}
                  disabled={busy}
                  onChange={(event) => edit({ fallback: event.target.checked }, ["llm.refusal_fallback"])}
                />
                <span className="switch-name">거절되면 다른 모델로 다시 시도</span>
              </label>
              {errorOf("llm.refusal_fallback") && <p className="field-error">{errorOf("llm.refusal_fallback")}</p>}
              <p className="hint">
                {selected && !selected.fallbacks
                  ? "이 모델은 이 기능을 지원하지 않아 켜 두어도 쓰이지 않음."
                  : "Claude의 안전 검사가 요청을 거절하면 Anthropic 서버가 다른 모델로 한 번 더 시도."}
              </p>
            </div>
          </div>
        </details>
      </section>

      <section className="k-sgrp" aria-labelledby="mb-context">
        <h3 id="mb-context">대화 정리 기준</h3>
        <div className="k-segments" role="radiogroup" aria-labelledby="mb-context">
          {CONTEXT_CHOICES.map(({ id, label }) => (
            <label key={id} className={draft.context === id ? "is-on" : undefined}>
              <input type="radio" name="context" checked={draft.context === id} disabled={busy} onChange={() => edit({ context: id }, ["llm.conversation_context"])} />
              {label}
            </label>
          ))}
        </div>
        {errorOf("llm.conversation_context") && <p className="field-error">{errorOf("llm.conversation_context")}</p>}
        <p className="hint">{contextNote(talking, draft.context)}</p>
      </section>

      <section className="k-sgrp" aria-labelledby="mb-budget">
        <h3 id="mb-budget">예산</h3>
        <div className="k-budget">
          <div className={`k-bx ${reached ? "is-reached" : ""}`}>
            <span>오늘 쓴 돈</span>
            <b className="num">{usage ? won(usage.today_usd, rate > 0 ? rate : usage.won_per_usd) : "알 수 없음"}</b>
            {usage && limitWon > 0 && (
              <span
                className="k-bar"
                role="meter"
                aria-label="하루 한도 중 오늘 쓴 몫"
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={Math.round(share * 100)}
              >
                <i style={{ transform: `translateX(${Math.max(share > 0 ? 2 : 0, Math.round(share * 100)) - 100}%)` }} />
              </span>
            )}
          </div>
          {limitBox("budget.daily_usd", "mb-daily", "하루 한도", draft.daily, (value) => edit({ daily: value }, ["budget.daily_usd", "budget.per_task_usd"]))}
          {limitBox("budget.per_task_usd", "mb-per-task", "일 하나 한도", draft.perTask, (value) => edit({ perTask: value }, ["budget.per_task_usd"]))}
        </div>
        <p className={`hint ${reached ? "is-bad" : ""}`} id="mb-budget-hint">
          {reached && previewing
            ? "이 한도면 오늘 쓴 돈이 이미 넘음. 저장하면 자정까지 답도 일도 멈춤."
            : reached
              ? "오늘 한도에 닿음. 한도를 올리면 바로 다시 진행."
              : "하루 한도에 닿으면 자정까지 멈춤. 일 하나가 한도를 쓰면 계속할지 물어봄."}
        </p>

        <details className="k-more-settings" open={budgetDetails} onToggle={(event) => setBudgetDetails(event.currentTarget.open)}>
          <summary>자세히</summary>
          <div className="k-group">
            <div className="setting-row">
              <p className="hint">
                <b>하루 한도</b>: 오늘 쓴 돈이 이 금액에 닿으면 하던 일을 멈춤. 한도를 올리거나 자정이 지날 때까지 답도 일도 하지 않음. 날짜는 이 PC의 시각 기준.
              </p>
              <p className="hint">
                <b>일 하나 한도</b>: 맡긴 일 하나가 이 금액을 쓸 때마다 멈추고 계속할지 물어봄. 바로 답하는 대화는 한 번에 이 금액에서 멈춤.
              </p>
            </div>
            {amountField(
              "budget.won_per_usd",
              "mb-rate",
              "환율 (1달러에)",
              draft.rate,
              (value) => edit({ rate: value }, ["budget.won_per_usd", "budget.daily_usd", "budget.per_task_usd"]),
              "원",
              <>
                Anthropic은 달러로 청구. 쓴 돈을 원으로 보여 줄 때와 위 한도를 달러로 바꿔 저장할 때 이 값 사용.
                {rate > 0 && dailyWon > 0 && perTaskWon > 0
                  ? ` 지금 값이면 하루 한도는 ${(dailyWon / rate).toFixed(2)}달러, 일 하나 한도는 ${(perTaskWon / rate).toFixed(2)}달러로 저장됨.`
                  : ""}
              </>,
            )}
          </div>
        </details>

        <button type="button" className="k-link k-budget-spend" onClick={onOpenSpend}>
          쓴 돈 자세히 보기
        </button>
      </section>

      {(dirty || saved) && (
        <div className="k-save-bar" role="status">
          <span className="k-save-note">{dirty ? (valid ? "저장하면 바로 적용. 하던 일은 이어 갈 때부터 적용." : "고칠 곳 있음.") : ""}</span>
          {dirty && (
            <button type="button" className="k-btn is-small" onClick={cancel} disabled={busy}>
              취소
            </button>
          )}
          <button
            type="button"
            className={`k-btn is-small is-primary ${saved && !dirty ? "is-saved" : ""}`}
            onClick={() => void save()}
            disabled={busy || !valid || !dirty}
          >
            {busy ? (
              "저장 중…"
            ) : saved && !dirty ? (
              <>
                <Icon name="check" size={16} />
                저장됨
              </>
            ) : (
              "저장"
            )}
          </button>
        </div>
      )}
    </div>
  );
}
