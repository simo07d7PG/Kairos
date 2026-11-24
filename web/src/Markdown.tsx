// A small Markdown renderer for Claude's replies: headings, lists (with task
// items), tables, fenced code with highlighting, math, inline code, bold and
// links. Everything goes through React elements, so no HTML from the reply is
// ever injected into the page.

import type { ReactNode } from "react";
import { CodeBlock } from "./CodeBlock";
import { MathView } from "./Math";
import { INLINE_MATH_SOURCE, isTableStart, parseMathBlock, parseTable, parseTaskItem } from "./mdParse";

const LIST_ITEM = /^\s*([-*]|\d+\.)\s+/;
const INLINE = new RegExp(
  [
    "(`[^`]+`)", // 1 code
    "(\\*\\*[^*]+\\*\\*)", // 2 bold
    "(\\[[^\\]]+\\]\\((https?:\\/\\/[^\\s)]+)\\))", // 3 link, 4 url
    `(${INLINE_MATH_SOURCE})`, // 5 math
    "(~~[^~]+~~)", // 6 strikethrough
    "(\\\\\\$)", // 7 escaped dollar
  ].join("|"),
  "g",
);

function inline(text: string, key: string): ReactNode[] {
  const parts: ReactNode[] = [];
  let last = 0;
  let index = 0;
  for (const match of text.matchAll(INLINE)) {
    const at = match.index ?? 0;
    if (at > last) parts.push(text.slice(last, at));
    const token = match[0];
    const k = `${key}-${index++}`;
    if (match[1]) parts.push(<code key={k}>{token.slice(1, -1)}</code>);
    else if (match[2]) parts.push(<strong key={k}>{token.slice(2, -2)}</strong>);
    else if (match[3] && match[4]) {
      const label = token.slice(1, token.indexOf("]("));
      parts.push(
        <a key={k} href={match[4]} target="_blank" rel="noopener noreferrer">
          {label}
        </a>,
      );
    } else if (match[5]) parts.push(<MathView key={k} tex={token.slice(1, -1)} display={false} />);
    else if (match[6]) parts.push(<del key={k}>{token.slice(2, -2)}</del>);
    else if (match[7]) parts.push("$");
    last = at + token.length;
  }
  if (last < text.length) parts.push(text.slice(last));
  return parts;
}

function startsBlock(lines: string[], at: number): boolean {
  const line = lines[at] ?? "";
  return (
    line.trim() === "" ||
    line.startsWith("```") ||
    /^#{1,3}\s/.test(line) ||
    LIST_ITEM.test(line) ||
    isTableStart(lines, at) ||
    (line.trim().startsWith("$$") && parseMathBlock(lines, at) !== null)
  );
}

export function Markdown({ text }: { text: string }) {
  const lines = text.replace(/\r\n/g, "\n").split("\n");
  const blocks: ReactNode[] = [];
  let i = 0;
  let key = 0;
  while (i < lines.length) {
    const line = lines[i] ?? "";
    const k = `b${key++}`;
    if (line.startsWith("```")) {
      const language = line.slice(3).trim().split(/\s+/)[0] ?? "";
      const code: string[] = [];
      i++;
      while (i < lines.length && !(lines[i] ?? "").startsWith("```")) code.push(lines[i++] ?? "");
      i++;
      blocks.push(<CodeBlock key={k} code={code.join("\n")} language={language} />);
      continue;
    }
    const math = line.trim().startsWith("$$") ? parseMathBlock(lines, i) : null;
    if (math) {
      blocks.push(
        <div key={k} className="math-scroll">
          <MathView tex={math.tex} display />
        </div>,
      );
      i = math.next;
      continue;
    }
    const heading = /^(#{1,3})\s+(.*)$/.exec(line);
    if (heading) {
      const level = heading[1]?.length ?? 1;
      const content = inline(heading[2] ?? "", k);
      blocks.push(level === 1 ? <h3 key={k}>{content}</h3> : <h4 key={k}>{content}</h4>);
      i++;
      continue;
    }
    const table = parseTable(lines, i);
    if (table) {
      blocks.push(
        <div key={k} className="table-scroll">
          <table>
            <thead>
              <tr>
                {table.header.map((cell, c) => (
                  <th key={c} style={{ textAlign: table.align[c] ?? undefined }}>
                    {inline(cell, `${k}-h${c}`)}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {table.rows.map((row, r) => (
                <tr key={r}>
                  {row.map((cell, c) => (
                    <td key={c} style={{ textAlign: table.align[c] ?? undefined }}>
                      {inline(cell, `${k}-${r}-${c}`)}
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        </div>,
      );
      i = table.next;
      continue;
    }
    if (LIST_ITEM.test(line)) {
      const ordered = /^\s*\d+\./.test(line);
      const entries: ReactNode[] = [];
      while (i < lines.length && LIST_ITEM.test(lines[i] ?? "")) {
        const content = (lines[i] ?? "").replace(LIST_ITEM, "");
        const ek = `${k}-${entries.length}`;
        const task = ordered ? null : parseTaskItem(content);
        entries.push(
          task ? (
            <li key={ek} className="task">
              <input type="checkbox" checked={task.checked} disabled readOnly aria-label={task.checked ? "완료" : "미완료"} />
              <span className={task.checked ? "task-done" : undefined}>{inline(task.text, ek)}</span>
            </li>
          ) : (
            <li key={ek}>{inline(content, ek)}</li>
          ),
        );
        i++;
      }
      blocks.push(ordered ? <ol key={k}>{entries}</ol> : <ul key={k}>{entries}</ul>);
      continue;
    }
    if (line.trim() === "") {
      i++;
      continue;
    }
    const paragraph: string[] = [line];
    i++;
    while (i < lines.length && !startsBlock(lines, i)) paragraph.push(lines[i++] ?? "");
    blocks.push(<p key={k}>{inline(paragraph.join("\n"), k)}</p>);
  }
  return <div className="markdown">{blocks}</div>;
}
