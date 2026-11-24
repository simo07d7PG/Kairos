// The panel beside the conversation that shows a result file or attachment:
// rendered Markdown, code with line numbers, CSV as a table, pictures, PDF,
// and HTML as source (with an optional render in a fully sandboxed frame).

import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { CopyButton, useHighlighted } from "./CodeBlock";
import { Markdown } from "./Markdown";
import { api, fetchTaskFile, isRemote } from "./api";
import { formatSize, runsCode } from "./format";
import { Icon } from "./icons";
import {
  extensionOf,
  languageForFile,
  limitLines,
  parseCsv,
  previewKind,
  safeBlobType,
  type PreviewKind,
  type PreviewTarget,
} from "./previewKind";

/** Most lines of text shown; longer files show the start and say so. */
const MAX_LINES = 2000;
/** Most table rows shown. */
const MAX_ROWS = 200;

type Loaded =
  | { state: "loading" }
  | { state: "error"; message: string }
  | { state: "too_large"; size: number | null; message: string }
  | { state: "none" }
  | { state: "text"; kind: PreviewKind; text: string; size: number }
  | { state: "binary"; kind: "image" | "pdf"; url: string; size: number };

function useLoaded(taskId: string, target: PreviewTarget): Loaded {
  const [loaded, setLoaded] = useState<Loaded>({ state: "loading" });
  useEffect(() => {
    const kind = previewKind(target.name);
    if (kind === "other") {
      setLoaded({ state: "none" });
      return;
    }
    let live = true;
    let url: string | null = null;
    setLoaded({ state: "loading" });
    fetchTaskFile(taskId, target.path, target.from).then(
      async (file) => {
        if (!live) return;
        if (file.kind === "too_large") {
          setLoaded({ state: "too_large", size: file.size, message: file.message });
          return;
        }
        const type = safeBlobType(file.contentType);
        if ((kind === "image" && type.startsWith("image/")) || (kind === "pdf" && type === "application/pdf")) {
          url = URL.createObjectURL(new Blob([file.blob], { type }));
          setLoaded({ state: "binary", kind, url, size: file.blob.size });
          return;
        }
        if (file.contentType.startsWith("text/")) {
          const text = await file.blob.text();
          // A picture or PDF in name only is shown as the text it really is.
          const shown: PreviewKind = kind === "image" || kind === "pdf" ? "code" : kind;
          if (live) setLoaded({ state: "text", kind: shown, text, size: file.blob.size });
          return;
        }
        setLoaded({ state: "none" });
      },
      (error: unknown) => {
        if (live) setLoaded({ state: "error", message: error instanceof Error ? error.message : String(error) });
      },
    );
    return () => {
      live = false;
      if (url) URL.revokeObjectURL(url);
    };
  }, [taskId, target.name, target.path, target.from]);
  return loaded;
}

function CodeView({ text, language }: { text: string; language: string | null }) {
  const shown = useMemo(() => limitLines(text, MAX_LINES), [text]);
  const body = useHighlighted(shown.text, language);
  const count = shown.truncated ? MAX_LINES : Math.max(1, shown.total);
  const gutter = useMemo(() => Array.from({ length: count }, (_, i) => i + 1).join("\n"), [count]);
  return (
    <div className="code-view">
      <div className="code-scroll">
        <pre className="gutter" aria-hidden="true">
          {gutter}
        </pre>
        <pre className="code">
          <code>{body}</code>
        </pre>
      </div>
      {shown.truncated && (
        <p className="preview-note">
          앞 {MAX_LINES.toLocaleString("ko-KR")}줄만 표시했습니다 (전체 {shown.total.toLocaleString("ko-KR")}줄).
        </p>
      )}
    </div>
  );
}

function TableView({ text, delimiter }: { text: string; delimiter: string }) {
  const csv = useMemo(() => parseCsv(text, delimiter, MAX_ROWS + 1), [text, delimiter]);
  const [head, ...rows] = csv.rows;
  if (!head) return <p className="preview-note">내용이 없습니다.</p>;
  const width = Math.max(csv.columns, head.length);
  const pad = (row: string[]) => Array.from({ length: width }, (_, i) => row[i] ?? "");
  // The header counts as one of the rows kept, so the limit applies to the body.
  const total = csv.total - 1;
  const truncated = csv.truncated;
  return (
    <div className="table-view">
      <div className="csv-scroll">
        <table className="csv">
          <thead>
            <tr>
              <th className="row-no" aria-hidden="true" />
              {pad(head).map((cell, c) => (
                <th key={c} title={cell}>
                  {cell}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {rows.slice(0, MAX_ROWS).map((row, r) => (
              <tr key={r}>
                <td className="row-no">{r + 1}</td>
                {pad(row).map((cell, c) => (
                  <td key={c} title={cell}>
                    {cell}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <p className="preview-note">
        {truncated
          ? `앞 ${MAX_ROWS}행만 표시했습니다 (전체 ${total.toLocaleString("ko-KR")}행).`
          : `${total.toLocaleString("ko-KR")}행 · ${width}열`}
      </p>
    </div>
  );
}

function ViewToggle({ options, value, onChange }: { options: [string, string]; value: 0 | 1; onChange: (value: 0 | 1) => void }) {
  return (
    <div className="view-toggle" role="group" aria-label="보기 방식">
      {options.map((label, index) => (
        <button
          key={label}
          type="button"
          className={value === index ? "on" : ""}
          aria-pressed={value === index}
          onClick={() => onChange(index as 0 | 1)}
        >
          {label}
        </button>
      ))}
    </div>
  );
}

function TextBody({ target, kind, text }: { target: PreviewTarget; kind: PreviewKind; text: string }) {
  const [view, setView] = useState<0 | 1>(0);
  const language = languageForFile(target.name);
  switch (kind) {
    case "markdown":
      return (
        <>
          <ViewToggle options={["보기", "원본"]} value={view} onChange={setView} />
          {view === 0 ? (
            <div className="preview-md">
              <Markdown text={text} />
            </div>
          ) : (
            <CodeView text={text} language="markdown" />
          )}
        </>
      );
    case "table":
      return (
        <>
          <ViewToggle options={["표", "원본"]} value={view} onChange={setView} />
          {view === 0 ? <TableView text={text} delimiter={extensionOf(target.name) === "tsv" ? "\t" : ","} /> : <CodeView text={text} language={null} />}
        </>
      );
    case "html":
      return (
        <>
          <ViewToggle options={["원본", "화면"]} value={view} onChange={setView} />
          {view === 0 ? (
            <CodeView text={text} language="xml" />
          ) : (
            <>
              <iframe
                className="preview-frame"
                title={`${target.name} 화면`}
                // No scripts, no same-origin, no forms, popups or navigation.
                sandbox=""
                referrerPolicy="no-referrer"
                srcDoc={text}
              />
              <p className="preview-note">스크립트와 외부 자료는 불러오지 않는 안전 모드로 보여줍니다.</p>
            </>
          )}
        </>
      );
    case "svg":
      return (
        <>
          <ViewToggle options={["원본", "그림"]} value={view} onChange={setView} />
          {view === 0 ? (
            <CodeView text={text} language="xml" />
          ) : (
            <div className="preview-image">
              {/* An <img> never runs the SVG's scripts. */}
              <img src={`data:image/svg+xml;charset=utf-8,${encodeURIComponent(text)}`} alt={target.name} />
            </div>
          )}
        </>
      );
    default:
      return <CodeView text={text} language={language} />;
  }
}

function Details({ target, children }: { target: PreviewTarget; children?: ReactNode }) {
  return (
    <div className="preview-details">
      <Icon name="file" size={28} />
      <p className="preview-name">{target.name}</p>
      {target.size !== null && <p className="muted">{formatSize(target.size)}</p>}
      {children}
    </div>
  );
}

export function PreviewPanel({ taskId, target, onClose }: { taskId: string; target: PreviewTarget; onClose: () => void }) {
  const loaded = useLoaded(taskId, target);
  const closeButton = useRef<HTMLButtonElement>(null);
  const [actionError, setActionError] = useState<string | null>(null);

  useEffect(() => {
    closeButton.current?.focus();
  }, [target.path, target.from]);

  useEffect(() => {
    function onKey(event: KeyboardEvent) {
      if (event.key === "Escape") onClose();
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  useEffect(() => setActionError(null), [target.path]);

  async function open(reveal: boolean) {
    if (!target.openPath) return;
    setActionError(null);
    try {
      await api.open(taskId, target.openPath, reveal);
    } catch (failure) {
      setActionError(failure instanceof Error ? failure.message : String(failure));
    }
  }

  // Opening a file or its folder happens on the PC; a paired phone only looks.
  const remote = isRemote();
  const canOpen = !remote && target.openPath !== null && !runsCode(target.name);
  const size = loaded.state === "text" || loaded.state === "binary" ? loaded.size : target.size;
  const copyable = loaded.state === "text" ? loaded.text : null;

  return (
    <aside className="preview-panel" aria-label={`${target.name} 미리보기`}>
      <header className="preview-head">
        <Icon name="file" size={16} />
        <span className="preview-title" title={remote ? target.name : (target.openPath ?? target.name)}>
          {target.name}
        </span>
        {size !== null && <span className="preview-size">{formatSize(size)}</span>}
        <span className="preview-actions">
          {copyable !== null && <CopyButton text={copyable} className="link copy-link" />}
          {canOpen && (
            <button type="button" className="link" onClick={() => void open(false)}>
              열기
            </button>
          )}
          {!remote && target.openPath && (
            <button type="button" className="link" onClick={() => void open(true)}>
              폴더에서 보기
            </button>
          )}
        </span>
        <button ref={closeButton} type="button" className="icon-button" onClick={onClose} aria-label="미리보기 닫기 (Esc)" title="닫기 (Esc)">
          <Icon name="x" />
        </button>
      </header>
      {actionError && (
        <p className="menu-error" role="alert">
          {actionError}
        </p>
      )}
      <div className="preview-body">
        {loaded.state === "loading" && (
          <p className="preview-wait">
            <span className="spinner" aria-hidden="true" /> 불러오는 중…
          </p>
        )}
        {loaded.state === "error" && (
          <p className="banner bad" role="alert">
            {loaded.message}
          </p>
        )}
        {loaded.state === "too_large" && (
          <Details target={{ ...target, size: loaded.size ?? target.size }}>
            <p className="hint">{loaded.message}</p>
          </Details>
        )}
        {loaded.state === "none" && (
          <Details target={target}>
            <p className="hint">이 형식은 여기서 미리 볼 수 없습니다.{!remote && target.openPath ? " 위의 버튼으로 여세요." : ""}</p>
          </Details>
        )}
        {loaded.state === "text" && <TextBody key={`${target.path}|${target.from}`} target={target} kind={loaded.kind} text={loaded.text} />}
        {loaded.state === "binary" && loaded.kind === "image" && (
          <div className="preview-image">
            <img src={loaded.url} alt={target.name} />
          </div>
        )}
        {loaded.state === "binary" && loaded.kind === "pdf" && (
          <iframe className="preview-frame pdf" title={target.name} src={loaded.url} />
        )}
      </div>
    </aside>
  );
}
