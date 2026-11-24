// 일반: the settings that live in the config file, edited here. Grouped as
// 모델, 예산, 도구, 승인 정책 and 고급. Each field shows its default, whether a
// change needs a restart, and what is wrong with a value before it is saved.

import { useCallback, useEffect, useMemo, useState, type ReactNode } from "react";
import { ApiError, AuthError, api } from "./api";
import { ModelPicker } from "./ConversationOptions";
import { EFFORT_LABEL } from "./format";
import type { ConfigField, ConfigView, Info } from "./types";

type Value = string | number | boolean | string[] | null;
type Draft = string | boolean | string[];

interface Meta {
  label: string;
  help?: string;
  /** Shown after number inputs. */
  unit?: string;
  /** Korean names for the values of a choice or a multi-choice. */
  names?: Record<string, string>;
}

const GROUPS: { id: string; title: string; note?: string }[] = [
  { id: "model", title: "모델" },
  { id: "agents", title: "도우미 에이전트", note: "큰 업무를 나눠 맡길 때 Claude가 부르는 도우미입니다. 도우미가 쓰는 비용도 업무의 예산에 포함됩니다." },
  { id: "budget", title: "예산", note: "한도에 닿으면 작업이 멈춥니다. 추정 금액 기준입니다." },
  { id: "tools", title: "도구" },
  { id: "policy", title: "승인 정책", note: "어떤 일을 하기 전에 먼저 물을지 정합니다." },
  { id: "advanced", title: "고급" },
];

const META: Record<string, Meta> = {
  "llm.model": { label: "기본 모델", help: "새 대화가 쓰는 모델입니다. 대화마다 옵션에서 바꿀 수도 있습니다." },
  "llm.effort": {
    label: "추론 강도",
    help: "높을수록 오래 생각하고 비용이 늘어납니다.",
    names: EFFORT_LABEL,
  },
  "llm.max_turns": { label: "최대 반복 횟수", help: "업무 하나가 모델을 부르는 최대 횟수입니다.", unit: "회" },
  "llm.max_tokens": { label: "응답 길이 한도", help: "한 번의 응답(생각 포함)이 쓸 수 있는 토큰 수입니다.", unit: "토큰" },
  "llm.compact_at_tokens": {
    label: "대화 요약 기준",
    help: "입력이 이만큼 길어지면 오래된 내용을 요약합니다. 0이면 끕니다. 켜려면 50000 이상.",
    unit: "토큰",
  },
  "llm.refusal_fallback": { label: "거절 시 다른 모델로 재시도", help: "안전 분류기가 거절하면 다른 모델로 한 번 더 시도합니다." },
  "llm.small_model": { label: "작은 모델", help: "대화 제목처럼 작은 요청에 씁니다." },
  "llm.auto_title": { label: "제목 자동 생성", help: "새 대화에 작은 모델로 제목을 붙입니다." },
  "agents.max_parallel": { label: "동시에 일하는 도우미", unit: "명", help: "한 번에 함께 일할 수 있는 도우미 수입니다." },
  "agents.max_per_task": { label: "업무당 도우미 수", unit: "명", help: "업무 하나가 시작할 수 있는 도우미의 총 수입니다." },
  "agents.max_turns": { label: "도우미 최대 반복 횟수", unit: "회", help: "도우미 한 명이 모델을 부르는 최대 횟수입니다." },
  "agents.model": { label: "도우미 모델", help: "비우면 업무와 같은 모델을 씁니다. 더 저렴한 모델을 고르면 비용이 줄어듭니다." },
  "agents.effort": {
    label: "도우미 추론 강도",
    help: "업무와 같게 하거나 따로 정합니다.",
    names: { same: "업무와 같게", ...EFFORT_LABEL },
  },
  "budget.daily_usd": { label: "하루 한도", unit: "달러", help: "하루에 쓸 수 있는 전체 금액입니다." },
  "budget.per_task_usd": { label: "업무당 한도", unit: "달러", help: "업무 하나가 쓸 수 있는 금액입니다. 하루 한도 이하여야 합니다." },
  "server.max_running_tasks": { label: "동시 업무", unit: "개", help: "동시에 진행할 수 있는 업무 수입니다." },
  "tools.web": { label: "웹 검색", help: "인터넷에서 찾고 웹 페이지를 읽습니다." },
  "tools.desktop": { label: "화면 조작", help: "화면을 보고 마우스와 키보드를 씁니다. Windows에서만 동작합니다." },
  "tools.memory": { label: "기억", help: "선호와 사실을 대화를 넘어 기억합니다." },
  "tools.skills": { label: "배운 절차", help: "저장된 절차를 쓰고 새로 저장합니다." },
  "tools.shell_timeout_secs": { label: "명령 제한 시간", unit: "초", help: "명령 하나가 실행될 수 있는 기본 시간입니다." },
  "tools.mcp_timeout_secs": { label: "연결 도구 제한 시간", unit: "초", help: "연결 도구 호출 하나의 제한 시간입니다." },
  "tools.mcp_search_after": {
    label: "도구 검색으로 바꾸는 기준",
    unit: "개",
    help: "연결된 도구가 이 수보다 많으면 모든 정의를 매번 보내지 않고 Claude가 필요한 도구를 검색해 불러옵니다. 0이면 항상 모두 보냅니다. 지원하는 모델에서만 쓰입니다.",
  },
  "tools.wsl": {
    label: "WSL bash 도구",
    help: "WSL(Linux용 Windows 하위 시스템)이 설치되어 있으면 bash 명령을 실행하는 도구를 추가합니다. 작업 폴더가 같이 연결됩니다.",
    names: { auto: "WSL이 있으면 사용", off: "사용 안 함" },
  },
  "tools.max_images": {
    label: "기억해 두는 이미지 수",
    unit: "장",
    help: "대화 기록에 남기는 스크린샷 수입니다. 넘으면 오래된 것부터 줄입니다.",
  },
  "policy.require_approval": {
    label: "먼저 물어볼 일",
    help: "명령에서 이런 일이 보이면 실행 전에 묻습니다.",
    names: { delete: "삭제", send: "전송", payment: "결제", publish: "게시", system_settings: "시스템 변경" },
  },
  "policy.shell": {
    label: "명령 실행",
    names: { auto: "위험해 보일 때만 묻기", ask: "모든 명령 묻기" },
  },
  "policy.desktop": {
    label: "화면 조작",
    names: { ask_once: "업무마다 한 번 묻기", ask: "동작마다 묻기", auto: "묻지 않기" },
    help: "민감한 창에서는 이 설정과 관계없이 항상 묻습니다.",
  },
  "policy.memory": {
    label: "기억·스킬 저장",
    names: { guarded: "외부 내용을 본 뒤에만 묻기", ask: "매번 묻기", auto: "묻지 않기" },
    help: "웹 페이지나 화면에 심어 둔 지시가 기억에 남지 않도록, 기본은 외부 내용을 본 뒤에 묻습니다.",
  },
  "policy.sensitive_windows": {
    label: "민감한 창 이름",
    help: "창 제목에 이 글자가 들어 있으면 모든 마우스·키보드 동작을 먼저 묻습니다. 한 줄에 하나씩 적습니다.",
  },
  "mcp.windows_registry": { label: "Windows 등록 MCP 서버 사용", help: "Windows에 등록된 도구 서버를 함께 연결합니다." },
  "mcp.windows_registry_approval": {
    label: "등록 서버 승인",
    names: { read_only: "읽기 전용만 허용", ask: "매번 묻기", auto: "묻지 않기" },
  },
  "server.bind": { label: "서버 주소", help: "웹 화면과 API가 듣는 주소입니다. 이 PC 안에서만 쓰려면 127.0.0.1을 유지하세요." },
  "paths.default_workdir": { label: "기본 작업 폴더", help: "폴더를 고르지 않고 시작한 업무가 쓰는 곳입니다. 비우면 '문서\\Kairos'입니다." },
  "paths.data_dir": { label: "데이터 폴더", help: "대화 기록, 기억, 스킬, 로그를 보관합니다. 비우면 표준 위치입니다." },
};

const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

function toDraft(field: ConfigField, value: Value): Draft {
  if (field.kind === "list") return Array.isArray(value) ? value.join("\n") : "";
  if (field.kind === "path") return typeof value === "string" ? value : "";
  if (field.kind === "multi") return Array.isArray(value) ? value : [];
  if (field.kind === "bool") return value === true;
  return value === null || value === undefined ? "" : String(value);
}

/** The value a draft stands for; `undefined` when it cannot be read yet. */
function fromDraft(field: ConfigField, draft: Draft): Value | undefined {
  switch (field.kind) {
    case "bool":
      return draft === true;
    case "multi":
      return Array.isArray(draft) ? draft : [];
    case "list":
      return String(draft)
        .split("\n")
        .map((line) => line.trim())
        .filter((line) => line !== "");
    case "path":
      return String(draft).trim() === "" ? null : String(draft).trim();
    case "int": {
      const text = String(draft).trim();
      return /^-?\d+$/.test(text) ? Number(text) : undefined;
    }
    case "float": {
      const text = String(draft).trim();
      return text !== "" && Number.isFinite(Number(text)) ? Number(text) : undefined;
    }
    default:
      return String(draft).trim();
  }
}

function problem(field: ConfigField, draft: Draft, drafts: Record<string, Draft>, fields: Map<string, ConfigField>): string | null {
  const value = fromDraft(field, draft);
  switch (field.kind) {
    case "model":
      if (value === "" && field.key === "agents.model") return null;
      if (value === "") return "모델 이름을 입력하세요.";
      if (typeof value === "string" && !/^[A-Za-z0-9._:/-]+$/.test(value)) return "모델 이름에는 영문, 숫자, - . _ : 만 쓸 수 있습니다.";
      return null;
    case "text":
      return value === "" ? "값을 입력하세요." : null;
    case "int":
      if (value === undefined) return "정수를 입력하세요.";
      if (field.min != null && field.max != null && (Number(value) < field.min || Number(value) > field.max)) {
        return `${field.min} 이상 ${field.max} 이하여야 합니다.`;
      }
      if (field.key === "llm.compact_at_tokens" && value !== 0 && Number(value) < 50000) return "0(끄기) 또는 50000 이상이어야 합니다.";
      return null;
    case "float": {
      if (value === undefined || Number(value) <= 0) return "0보다 큰 숫자를 입력하세요.";
      if (field.key === "budget.per_task_usd") {
        const daily = fields.get("budget.daily_usd");
        const dailyValue = daily ? fromDraft(daily, drafts[daily.key] ?? "") : undefined;
        if (typeof dailyValue === "number" && Number(value) > dailyValue) return "업무당 한도는 하루 한도를 넘을 수 없습니다.";
      }
      return null;
    }
    default:
      return null;
  }
}

export function SettingsGeneral({ info, onChanged, onAuthError }: { info: Info; onChanged: () => void; onAuthError: () => void }) {
  const [view, setView] = useState<ConfigView | null>(null);
  const [drafts, setDrafts] = useState<Record<string, Draft>>({});
  const [serverErrors, setServerErrors] = useState<Record<string, string>>({});
  const [loadError, setLoadError] = useState<string | null>(null);
  const [saveError, setSaveError] = useState<string | null>(null);
  const [saved, setSaved] = useState(false);
  const [busy, setBusy] = useState(false);

  const adopt = useCallback((next: ConfigView) => {
    setView(next);
    setDrafts(Object.fromEntries(next.fields.map((field) => [field.key, toDraft(field, field.value as Value)])));
    setServerErrors({});
  }, []);

  useEffect(() => {
    let cancelled = false;
    api
      .config()
      .then((next) => !cancelled && adopt(next))
      .catch((err: unknown) => {
        if (cancelled) return;
        if (err instanceof AuthError) onAuthError();
        else setLoadError(err instanceof Error ? err.message : String(err));
      });
    return () => {
      cancelled = true;
    };
  }, [adopt, onAuthError]);

  const fields = useMemo(() => new Map((view?.fields ?? []).map((field) => [field.key, field])), [view]);

  if (loadError) {
    return (
      <section>
        <h3>일반</h3>
        <p className="banner bad" role="alert">
          {loadError}
        </p>
      </section>
    );
  }
  if (!view) {
    return (
      <section>
        <h3>일반</h3>
        <p className="hint">불러오는 중…</p>
      </section>
    );
  }

  const errors: Record<string, string> = {};
  const changes: Record<string, Value> = {};
  for (const field of view.fields) {
    const draft = drafts[field.key] ?? "";
    const message = problem(field, draft, drafts, fields);
    if (message) errors[field.key] = message;
    const value = fromDraft(field, draft);
    if (value !== undefined && !same(value, field.value)) {
      // A value equal to the default leaves the file, so the default applies again.
      changes[field.key] = same(value, field.default) ? null : value;
    }
  }
  const dirty = view.fields.some((field) => !same(drafts[field.key], toDraft(field, field.value as Value)));
  const blocked = Object.keys(errors).length > 0;

  function edit(key: string, draft: Draft) {
    setDrafts((current) => ({ ...current, [key]: draft }));
    setServerErrors(({ [key]: _gone, ...rest }) => rest);
    setSaved(false);
    setSaveError(null);
  }

  async function save() {
    if (blocked || busy || Object.keys(changes).length === 0) return;
    setBusy(true);
    setSaveError(null);
    try {
      const next = await api.saveConfig(changes);
      adopt(next);
      setSaved(true);
      onChanged();
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
      else if (err instanceof ApiError) {
        setServerErrors(err.fields);
        setSaveError(err.message);
      } else setSaveError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  }

  function revert() {
    if (view) adopt(view);
    setSaved(false);
    setSaveError(null);
  }

  const pending = view.fields.filter((field) => field.restart && field.pending);

  return (
    <div className="settings-general">
      {pending.length > 0 && (
        <p className="banner warn" role="status">
          저장했지만 다시 시작해야 적용되는 설정이 있습니다: {pending.map((field) => META[field.key]?.label ?? field.key).join(", ")}. 앱을 닫았다가 다시
          열어 주세요.
        </p>
      )}
      {GROUPS.map((group) => {
        const members = view.fields.filter((field) => field.group === group.id);
        if (members.length === 0) return null;
        return (
          <section key={group.id} className="setting-group" aria-labelledby={`group-${group.id}`}>
            <h3 id={`group-${group.id}`}>{group.title}</h3>
            {group.note && <p className="hint">{group.note}</p>}
            {members.map((field) => (
              <SettingRow
                key={field.key}
                field={field}
                info={info}
                models={view.models}
                draft={drafts[field.key] ?? ""}
                message={serverErrors[field.key] ?? errors[field.key] ?? null}
                onChange={(draft) => edit(field.key, draft)}
              />
            ))}
            {group.id === "tools" && info.mcp.length > 0 && (
              <div className="setting-row">
                <div className="setting-head">
                  <span className="setting-label">연결된 도구 서버</span>
                </div>
                <ul className="mcp-status">
                  {info.mcp.map((server) => (
                    <li key={server.name}>
                      <code>{server.name}</code>
                      {server.error ? (
                        <span className="bad-text">{server.error}</span>
                      ) : (
                        <span>연결됨 (도구 {server.tools ?? 0}개)</span>
                      )}
                    </li>
                  ))}
                </ul>
                <p className="hint">연결 항목에서 추가하고 바꿀 수 있습니다.</p>
              </div>
            )}
          </section>
        );
      })}
      <p className="hint file-note">
        설정 파일: <code>{view.path}</code>
        {view.exists ? "" : " (아직 없음 — 처음 저장할 때 만들어집니다)"}. 파일의 주석과 다른 항목은 그대로 둡니다.
      </p>

      <div className="save-bar" role="group" aria-label="설정 저장">
        <div className="save-status" role="status" aria-live="polite">
          {saveError ? (
            <span className="bad-text">{saveError}</span>
          ) : blocked && dirty ? (
            <span className="bad-text">값을 확인하세요.</span>
          ) : saved ? (
            <span className="good-text">저장했습니다. 새 대화부터 적용됩니다.</span>
          ) : dirty ? (
            "저장하지 않은 변경이 있습니다."
          ) : (
            ""
          )}
        </div>
        <button type="button" className="secondary" disabled={!dirty || busy} onClick={revert}>
          되돌리기
        </button>
        <button type="button" className="primary" disabled={!dirty || blocked || busy} onClick={() => void save()}>
          저장
        </button>
      </div>
    </div>
  );
}

function SettingRow({
  field,
  info,
  models,
  draft,
  message,
  onChange,
}: {
  field: ConfigField;
  info: Info;
  models: string[];
  draft: Draft;
  message: string | null;
  onChange: (draft: Draft) => void;
}) {
  const meta = META[field.key] ?? { label: field.key };
  const id = `setting-${field.key.replace(/\./g, "-")}`;
  const value = fromDraft(field, draft);
  const isDefault = value !== undefined && same(value, field.default);
  const names = meta.names ?? {};
  const blockedDesktop = field.key === "tools.desktop" && !info.desktop_supported;

  let control: ReactNode;
  switch (field.kind) {
    case "model":
      control = (
        <ModelPicker
          id={id}
          value={String(draft)}
          models={models}
          onChange={onChange}
          invalid={!!message}
          defaultLabel={field.key === "agents.model" ? "업무와 같은 모델" : undefined}
        />
      );
      break;
    case "choice":
      control = (
        <select id={id} value={String(draft)} onChange={(event) => onChange(event.target.value)}>
          {field.options.map((option) => (
            <option key={option} value={option}>
              {names[option] ?? option}
            </option>
          ))}
        </select>
      );
      break;
    case "bool":
      control = (
        <label className="switch-row inline">
          <input
            id={id}
            type="checkbox"
            role="switch"
            checked={draft === true && !blockedDesktop}
            disabled={blockedDesktop}
            onChange={(event) => onChange(event.target.checked)}
          />
          <span className="switch-name">{draft === true && !blockedDesktop ? "켜짐" : "꺼짐"}</span>
        </label>
      );
      break;
    case "int":
    case "float":
      control = (
        <div className="number-control">
          <input
            id={id}
            inputMode={field.kind === "int" ? "numeric" : "decimal"}
            value={String(draft)}
            aria-invalid={!!message || undefined}
            aria-describedby={message ? `${id}-error` : undefined}
            onChange={(event) => onChange(event.target.value)}
          />
          {field.kind === "float" && <span className="unit">$</span>}
          {meta.unit && field.kind === "int" && <span className="unit">{meta.unit}</span>}
        </div>
      );
      break;
    case "multi":
      control = (
        <div className="check-list" role="group" aria-labelledby={`${id}-label`}>
          {field.options.map((option) => {
            const chosen = Array.isArray(draft) && draft.includes(option);
            return (
              <label key={option} className="check-row">
                <input
                  type="checkbox"
                  checked={chosen}
                  onChange={(event) => {
                    const current = Array.isArray(draft) ? draft : [];
                    onChange(event.target.checked ? [...current, option] : current.filter((item) => item !== option));
                  }}
                />
                {names[option] ?? option}
              </label>
            );
          })}
        </div>
      );
      break;
    case "list":
      control = (
        <textarea
          id={id}
          rows={4}
          value={String(draft)}
          spellCheck={false}
          onChange={(event) => onChange(event.target.value)}
        />
      );
      break;
    default:
      control = (
        <input
          id={id}
          value={String(draft)}
          placeholder={field.kind === "path" ? "(기본 위치)" : undefined}
          spellCheck={false}
          aria-invalid={!!message || undefined}
          aria-describedby={message ? `${id}-error` : undefined}
          onChange={(event) => onChange(event.target.value)}
        />
      );
  }

  const defaultText = describeDefault(field, names);
  return (
    <div className={`setting-row ${message ? "has-error" : ""}`}>
      <div className="setting-head">
        <label id={`${id}-label`} className="setting-label" htmlFor={field.kind === "multi" ? undefined : id}>
          {meta.label}
        </label>
        {field.restart && <span className="chip attention">다시 시작해야 적용</span>}
        {field.restart && field.pending && <span className="chip bad">저장됨 · 아직 적용 전</span>}
      </div>
      <div className="setting-control">{control}</div>
      {message && (
        <p id={`${id}-error`} className="field-error" role="alert">
          {message}
        </p>
      )}
      {meta.help && <p className="hint">{blockedDesktop ? "이 PC에서는 화면 조작을 쓸 수 없습니다." : meta.help}</p>}
      {!isDefault && (
        <button
          type="button"
          className="link reset-link"
          onClick={() => onChange(toDraft(field, field.default as Value))}
          aria-label={`${meta.label}을(를) 기본값으로`}
        >
          기본값으로{defaultText ? ` (${defaultText})` : ""}
        </button>
      )}
    </div>
  );
}

function describeDefault(field: ConfigField, names: Record<string, string>): string {
  const value = field.default;
  if (value === null || value === undefined) return "";
  if (typeof value === "boolean") return value ? "켜짐" : "꺼짐";
  if (typeof value === "string") return names[value] ?? value;
  if (Array.isArray(value)) {
    if (value.length === 0) return "없음";
    const shown = value.slice(0, 3).map((item) => names[item] ?? item);
    return value.length > 3 ? `${shown.join(", ")} 외 ${value.length - 3}개` : shown.join(", ");
  }
  return field.kind === "float" ? `$${value}` : String(value);
}
