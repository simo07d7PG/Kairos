// Pieces shared by the memory and skill screens: a Markdown editor with a
// preview, and the change history of one item with preview and restore.

import { useEffect, useState } from "react";
import { formatDateTime } from "./format";
import { Icon } from "./icons";
import { Markdown } from "./Markdown";
import type { HistoryItem } from "./types";

export function formatBytes(bytes: number): string {
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)}MB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(bytes >= 10 * 1024 ? 0 : 1)}KB`;
  return `${bytes}B`;
}

function byteLength(text: string): number {
  return new TextEncoder().encode(text).length;
}

type Tab = "edit" | "preview";

/** A plain textarea with a Markdown preview, and the size limit shown as it is approached. */
export function MarkdownEditor({
  id,
  label,
  value,
  onChange,
  maxBytes,
  rows = 14,
  plain = false,
}: {
  id: string;
  label: string;
  value: string;
  onChange: (value: string) => void;
  maxBytes: number;
  rows?: number;
  /** Show the preview as plain text (files that are not Markdown). */
  plain?: boolean;
}) {
  const [tab, setTab] = useState<Tab>("edit");
  const size = byteLength(value);
  const over = size > maxBytes;
  return (
    <div className="md-editor">
      <div className="md-tabs" role="tablist" aria-label={`${label} 보기 방식`}>
        <button type="button" role="tab" aria-selected={tab === "edit"} className={tab === "edit" ? "current" : ""} onClick={() => setTab("edit")}>
          편집
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={tab === "preview"}
          className={tab === "preview" ? "current" : ""}
          onClick={() => setTab("preview")}
        >
          미리보기
        </button>
        <span className={`md-size ${over ? "over" : size > maxBytes * 0.8 ? "near" : ""}`} aria-live="polite">
          {over ? `${size.toLocaleString("ko-KR")}B` : formatBytes(size)} / {formatBytes(maxBytes)}
        </span>
      </div>
      {tab === "edit" ? (
        <>
          <label className="sr-only" htmlFor={id}>
            {label}
          </label>
          <textarea
            id={id}
            className="md-text"
            value={value}
            rows={rows}
            spellCheck={false}
            aria-invalid={over || undefined}
            onChange={(event) => onChange(event.target.value)}
          />
        </>
      ) : (
        <div className="md-preview" role="tabpanel">
          {value.trim() === "" ? (
            <p className="hint">미리 볼 내용이 없습니다.</p>
          ) : plain ? (
            <pre className="md-plain">{value}</pre>
          ) : (
            <Markdown text={value} />
          )}
        </div>
      )}
      {over && (
        <p className="field-error" role="alert">
          크기 한도({formatBytes(maxBytes)})를 넘었습니다. 내용을 줄이거나 나눠 쓰세요.
        </p>
      )}
    </div>
  );
}

const COMMAND_LABEL: Record<string, string> = {
  create: "만듦",
  str_replace: "일부 고침",
  insert: "줄 추가",
  delete: "삭제",
  rename: "이름 바꿈",
  save: "저장",
  import: "가져옴",
};

const ORIGIN_LABEL: Record<string, string> = { user: "내가", claude: "비서가" };

/** What changed when, and by whom, with the earlier content one click away. */
export function HistoryPanel({
  items,
  loadVersion,
  onRestore,
  busy,
}: {
  items: HistoryItem[] | null;
  loadVersion: (version: string) => Promise<string>;
  onRestore: (version: string) => void;
  busy: boolean;
}) {
  const [shown, setShown] = useState<{ version: string; text: string } | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    setShown(null);
    setError(null);
  }, [items]);
  if (items === null) return <p className="hint">기록을 불러오는 중…</p>;
  if (items.length === 0) return <p className="hint">아직 기록된 변경이 없습니다.</p>;

  async function toggle(version: string) {
    if (shown?.version === version) {
      setShown(null);
      return;
    }
    setError(null);
    try {
      setShown({ version, text: await loadVersion(version) });
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  }

  return (
    <div className="history">
      <p className="hint">
        바꾸기 전의 내용은 기록에 남아 있습니다. 되돌리면 지금 내용도 기록에 남아서 다시 돌아올 수 있습니다.
      </p>
      <ol className="history-list">
        {items.map((entry, index) => (
          <li key={`${entry.time}-${index}`} className={shown?.version === entry.version && entry.version ? "open" : ""}>
            <div className="history-head">
              <span className={`chip ${entry.origin === "user" ? "active" : ""}`}>{ORIGIN_LABEL[entry.origin] ?? entry.origin}</span>
              <span className="history-what">
                {entry.command === "create" && entry.version
                  ? entry.origin === "user"
                    ? "내용 저장"
                    : "덮어씀"
                  : (COMMAND_LABEL[entry.command] ?? entry.command)}
                {entry.new_path ? ` → ${entry.new_path}` : ""}
              </span>
              <time className="history-time" dateTime={entry.time}>
                {formatDateTime(entry.time)}
              </time>
            </div>
            {entry.version && entry.restorable && (
              <div className="history-actions">
                <button type="button" className="link" onClick={() => void toggle(entry.version ?? "")}>
                  {shown?.version === entry.version ? "내용 닫기" : "이전 내용 보기"}
                </button>
                <button
                  type="button"
                  className="secondary compact"
                  disabled={busy}
                  onClick={() => onRestore(entry.version ?? "")}
                >
                  <Icon name="undo" size={14} /> 이 버전으로 되돌리기
                </button>
              </div>
            )}
            {shown?.version === entry.version && entry.version && <pre className="history-text">{shown.text}</pre>}
          </li>
        ))}
      </ol>
      {error && (
        <p className="field-error" role="alert">
          {error}
        </p>
      )}
    </div>
  );
}
