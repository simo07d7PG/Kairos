// Pure helpers for the preview panel: what kind of file it is, how to read a
// CSV, how much text to show.

export interface PreviewTarget {
  name: string;
  size: number | null;
  /** What the server's file endpoint takes: a working-folder path, or an attachment's name. */
  path: string;
  from: "work" | "attachments";
  /** Path for the 열기 / 폴더에서 보기 actions, when the file is somewhere they can reach. */
  openPath: string | null;
}

export type PreviewKind = "markdown" | "code" | "table" | "image" | "pdf" | "html" | "svg" | "other";

const IMAGES = new Set(["png", "jpg", "jpeg", "gif", "webp"]);

/** Extension → highlight.js language (`null`: shown as plain text). */
const CODE: Record<string, string | null> = {
  txt: null,
  log: null,
  text: null,
  json: "json",
  jsonl: "json",
  yaml: "yaml",
  yml: "yaml",
  toml: "ini",
  ini: "ini",
  cfg: "ini",
  conf: "ini",
  xml: "xml",
  py: "python",
  js: "javascript",
  mjs: "javascript",
  cjs: "javascript",
  jsx: "javascript",
  ts: "typescript",
  tsx: "typescript",
  css: "css",
  rs: "rust",
  go: "go",
  java: "java",
  c: "c",
  h: "c",
  cpp: "cpp",
  cc: "cpp",
  hpp: "cpp",
  cs: "csharp",
  sh: "bash",
  bash: "bash",
  zsh: "bash",
  ps1: "powershell",
  psm1: "powershell",
  bat: null,
  cmd: null,
  sql: "sql",
  diff: "diff",
  patch: "diff",
};

export function extensionOf(name: string): string {
  const base = name.split(/[\\/]/).pop() ?? name;
  const dot = base.lastIndexOf(".");
  return dot <= 0 ? "" : base.slice(dot + 1).toLowerCase();
}

export function previewKind(name: string): PreviewKind {
  const ext = extensionOf(name);
  if (ext === "md" || ext === "markdown") return "markdown";
  if (ext === "csv" || ext === "tsv") return "table";
  if (IMAGES.has(ext)) return "image";
  if (ext === "pdf") return "pdf";
  if (ext === "html" || ext === "htm") return "html";
  if (ext === "svg") return "svg";
  if (ext in CODE) return "code";
  return "other";
}

/** The highlight.js language for a file, or `null` for plain text. */
export function languageForFile(name: string): string | null {
  return CODE[extensionOf(name)] ?? null;
}

export interface Csv {
  /** The first rows, at most the limit given. */
  rows: string[][];
  /** All rows in the file. */
  total: number;
  columns: number;
  truncated: boolean;
}

/** Reads CSV or TSV text: quoted fields, doubled quotes, newlines inside quotes. */
export function parseCsv(text: string, delimiter: string, limit: number): Csv {
  const source = text.charCodeAt(0) === 0xfeff ? text.slice(1) : text;
  const rows: string[][] = [];
  let total = 0;
  let row: string[] = [];
  let field = "";
  let quoted = false;
  let fieldStart = true;
  let columns = 0;
  const endRow = () => {
    row.push(field);
    field = "";
    // A line with nothing in it is not a row.
    if (row.length > 1 || (row[0] ?? "") !== "") {
      total++;
      columns = Math.max(columns, row.length);
      if (rows.length < limit) rows.push(row);
    }
    row = [];
    fieldStart = true;
  };
  for (let i = 0; i < source.length; i++) {
    const char = source[i] ?? "";
    if (quoted) {
      if (char === '"') {
        if (source[i + 1] === '"') {
          field += '"';
          i++;
        } else quoted = false;
      } else field += char;
    } else if (char === '"' && fieldStart) {
      quoted = true;
      fieldStart = false;
    } else if (char === delimiter) {
      row.push(field);
      field = "";
      fieldStart = true;
    } else if (char === "\n" || char === "\r") {
      if (char === "\r" && source[i + 1] === "\n") i++;
      endRow();
    } else {
      field += char;
      fieldStart = false;
    }
  }
  if (field !== "" || row.length > 0) endRow();
  return { rows, total, columns, truncated: total > rows.length };
}

export interface Lines {
  text: string;
  total: number;
  truncated: boolean;
}

/** The first `max` lines of a text. */
export function limitLines(text: string, max: number): Lines {
  let count = 1;
  let cut = -1;
  for (let i = 0; i < text.length; i++) {
    if (text.charCodeAt(i) === 10) {
      count++;
      if (count === max + 1 && cut < 0) cut = i;
    }
  }
  // A final newline does not start another line.
  if (text.endsWith("\n")) count--;
  if (cut < 0) return { text, total: Math.max(count, 0), truncated: false };
  return { text: text.slice(0, cut), total: count, truncated: true };
}

/** Blob types the preview creates itself; the server's type is used only if it is on this list. */
const BLOB_TYPES = new Set(["image/png", "image/jpeg", "image/gif", "image/webp", "application/pdf"]);

export function safeBlobType(contentType: string): string {
  const type = contentType.split(";")[0]?.trim().toLowerCase() ?? "";
  return BLOB_TYPES.has(type) ? type : "application/octet-stream";
}

/** A target for a file in the working folder. */
export function workFileTarget(name: string, path: string, size: number | null): PreviewTarget {
  return { name, size, path, from: "work", openPath: path };
}

/** A target for an attachment; `dataDir` lets the open actions find it. */
export function attachmentTarget(name: string, size: number, taskId: string, dataDir: string | null): PreviewTarget {
  const openPath = dataDir ? `${dataDir.replace(/[\\/]+$/, "")}/workspaces/${taskId}/attachments/${name}` : null;
  return { name, size, path: name, from: "attachments", openPath };
}

/** The path in an editor step's summary ("view a.txt", "create out/a.md", "edit x", "insert into x"). */
export function editorPath(summary: string): { verb: string; path: string } | null {
  const match = /^(view|create|edit|insert into) (.+)$/.exec(summary);
  return match && match[1] && match[2] ? { verb: match[1], path: match[2] } : null;
}
