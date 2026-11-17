// A small Markdown renderer for Claude's replies: headings, lists, code
// blocks, inline code, bold and links. Everything goes through React, so
// no HTML from the reply is ever injected into the page.

import type { ReactNode } from "react";

const LIST_ITEM = /^\s*([-*]|\d+\.)\s+/;

function inline(text: string, key: string): ReactNode[] {
  const parts: ReactNode[] = [];
  const pattern = /(`[^`]+`)|(\*\*[^*]+\*\*)|(\[[^\]]+\]\((https?:\/\/[^\s)]+)\))/g;
  let last = 0;
  let index = 0;
  for (const match of text.matchAll(pattern)) {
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
    }
    last = at + token.length;
  }
  if (last < text.length) parts.push(text.slice(last));
  return parts;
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
      const code: string[] = [];
      i++;
      while (i < lines.length && !(lines[i] ?? "").startsWith("```")) code.push(lines[i++] ?? "");
      i++;
      blocks.push(
        <pre key={k}>
          <code>{code.join("\n")}</code>
        </pre>,
      );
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
    if (LIST_ITEM.test(line)) {
      const ordered = /^\s*\d+\./.test(line);
      const entries: ReactNode[] = [];
      while (i < lines.length && LIST_ITEM.test(lines[i] ?? "")) {
        const content = (lines[i] ?? "").replace(LIST_ITEM, "");
        entries.push(<li key={`${k}-${entries.length}`}>{inline(content, `${k}-${entries.length}`)}</li>);
        i++;
      }
      blocks.push(ordered ? <ol key={k}>{entries}</ol> : <ul key={k}>{entries}</ul>);
      continue;
    }
    if (line.trim() === "") {
      i++;
      continue;
    }
    const paragraph: string[] = [];
    while (i < lines.length) {
      const next = lines[i] ?? "";
      if (next.trim() === "" || next.startsWith("```") || /^#{1,3}\s/.test(next) || LIST_ITEM.test(next)) break;
      paragraph.push(next);
      i++;
    }
    blocks.push(<p key={k}>{inline(paragraph.join("\n"), k)}</p>);
  }
  return <div className="markdown">{blocks}</div>;
}
