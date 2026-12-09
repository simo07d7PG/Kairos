import { useMemo, useState, type ReactNode } from "react";
import { copyText } from "./clipboard";
import type { HlNode } from "./highlight";
import { Icon } from "./icons";
import { useHighlighter } from "./useHighlighter";

/** Longest code that is highlighted; longer text stays plain so the page stays quick. */
const MAX_HIGHLIGHT_CHARS = 60_000;

export function renderHighlight(nodes: readonly HlNode[], key = "h"): ReactNode[] {
  return nodes.map((node, index) =>
    typeof node === "string" ? (
      node
    ) : (
      <span key={`${key}-${index}`} className={node.cls}>
        {renderHighlight(node.children, `${key}-${index}`)}
      </span>
    ),
  );
}

/** Highlighted code as React nodes, or the plain text while the highlighter loads or the language is unknown. */
export function useHighlighted(code: string, language: string | null): ReactNode {
  const wanted = language !== null && code.length <= MAX_HIGHLIGHT_CHARS;
  const highlighter = useHighlighter(wanted);
  return useMemo(() => {
    if (!wanted || !highlighter || language === null) return code;
    const nodes = highlighter.run(code, language);
    return nodes ? renderHighlight(nodes) : code;
  }, [wanted, highlighter, code, language]);
}

export function CopyButton({ text, label = "복사", className = "copy-button" }: { text: string; label?: string; className?: string }) {
  const [state, setState] = useState<"idle" | "done" | "failed">("idle");
  async function copy() {
    setState((await copyText(text)) ? "done" : "failed");
    setTimeout(() => setState("idle"), 1600);
  }
  return (
    <button type="button" className={className} onClick={() => void copy()} aria-label={`${label}하기`}>
      <Icon name={state === "done" ? "check" : "copy"} size={16} />
      <span>{state === "done" ? "복사됨" : state === "failed" ? "복사 실패" : label}</span>
    </button>
  );
}

/** A fenced code block: language label, copy button and highlighting. */
export function CodeBlock({ code, language }: { code: string; language: string }) {
  const body = useHighlighted(code, language || null);
  return (
    <figure className="code-block">
      <figcaption>
        <span className="code-lang">{language || "코드"}</span>
        <CopyButton text={code} />
      </figcaption>
      <pre>
        <code>{body}</code>
      </pre>
    </figure>
  );
}
