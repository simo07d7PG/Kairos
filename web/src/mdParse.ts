// Pure pieces of the Markdown parser that need care: tables, task items and
// math blocks. Kept apart from the React code so they stay easy to check.

export type Align = "left" | "center" | "right" | null;

export interface Table {
  header: string[];
  align: Align[];
  rows: string[][];
  /** Index of the first line after the table. */
  next: number;
}

/** Splits a table row into trimmed cells. A `\|` stays inside its cell. */
export function splitRow(line: string): string[] {
  let text = line.trim();
  if (text.startsWith("|")) text = text.slice(1);
  if (text.endsWith("|") && !text.endsWith("\\|")) text = text.slice(0, -1);
  const cells: string[] = [];
  let cell = "";
  for (let i = 0; i < text.length; i++) {
    const char = text[i] ?? "";
    if (char === "\\" && text[i + 1] === "|") {
      cell += "|";
      i++;
    } else if (char === "|") {
      cells.push(cell.trim());
      cell = "";
    } else {
      cell += char;
    }
  }
  cells.push(cell.trim());
  return cells;
}

const SEPARATOR_CELL = /^:?-+:?$/;

/** Whether the line is the `| --- | :-: |` row under a table header. */
export function isSeparatorRow(line: string): boolean {
  if (!line.includes("-")) return false;
  const cells = splitRow(line);
  return cells.length > 0 && cells.every((cell) => SEPARATOR_CELL.test(cell));
}

function alignOf(cell: string): Align {
  const left = cell.startsWith(":");
  const right = cell.endsWith(":");
  if (left && right) return "center";
  if (right) return "right";
  if (left) return "left";
  return null;
}

/** Whether a table starts at line `at`: a row with a pipe, then a separator row of the same width. */
export function isTableStart(lines: readonly string[], at: number): boolean {
  const head = lines[at] ?? "";
  const separator = lines[at + 1];
  if (!head.includes("|") || separator === undefined || !isSeparatorRow(separator)) return false;
  return splitRow(head).length === splitRow(separator).length;
}

/** Reads the table that starts at `at` (see [`isTableStart`]). Rows are padded or cut to the header's width. */
export function parseTable(lines: readonly string[], at: number): Table | null {
  if (!isTableStart(lines, at)) return null;
  const header = splitRow(lines[at] ?? "");
  const align = splitRow(lines[at + 1] ?? "").map(alignOf);
  const rows: string[][] = [];
  let next = at + 2;
  while (next < lines.length) {
    const line = lines[next] ?? "";
    if (line.trim() === "" || !line.includes("|")) break;
    const cells = splitRow(line);
    while (cells.length < header.length) cells.push("");
    rows.push(cells.slice(0, header.length));
    next++;
  }
  return { header, align, rows, next };
}

/** `- [x] text` → `{checked: true, text}`; anything else is not a task item. */
export function parseTaskItem(content: string): { checked: boolean; text: string } | null {
  const match = /^\[([ xX])\]\s+(.*)$/.exec(content);
  if (!match) return null;
  return { checked: match[1] !== " ", text: match[2] ?? "" };
}

export interface MathBlock {
  tex: string;
  /** Index of the first line after the block. */
  next: number;
}

/**
 * A `$$` block starting at line `at`: either one line (`$$ x $$`) or several,
 * with `$$` alone or at the ends of the first and last line. `null` when the
 * block is never closed, so the lines are treated as ordinary text.
 */
export function parseMathBlock(lines: readonly string[], at: number): MathBlock | null {
  const first = (lines[at] ?? "").trim();
  if (!first.startsWith("$$")) return null;
  const rest = first.slice(2);
  const sameLine = rest.indexOf("$$");
  if (sameLine >= 0) {
    if (rest.slice(sameLine + 2).trim() !== "") return null;
    const tex = rest.slice(0, sameLine).trim();
    return tex ? { tex, next: at + 1 } : null;
  }
  const body: string[] = rest.trim() ? [rest] : [];
  for (let i = at + 1; i < lines.length; i++) {
    const line = lines[i] ?? "";
    const closing = line.indexOf("$$");
    if (closing >= 0) {
      if (line.slice(closing + 2).trim() !== "") return null;
      const tail = line.slice(0, closing);
      if (tail.trim()) body.push(tail);
      const tex = body.join("\n").trim();
      return tex ? { tex, next: i + 1 } : null;
    }
    body.push(line);
  }
  return null;
}

/**
 * Inline math: `$x^2$`. The opening `$` must be followed by a non-space, the
 * closing one preceded by a non-space and not followed by a digit, so prices
 * like "$5 and $10" are left alone.
 */
export const INLINE_MATH_SOURCE = String.raw`\$(?![\s$])(?:\\.|[^$\\\n])+?(?<![\s\\])\$(?!\d)`;
