// Syntax highlighting. highlight.js is loaded on first use (see
// highlighter.ts), so the main bundle does not carry it. Its output is HTML
// with only `<span class>` tags and escaped text; this file turns that into
// plain data that React renders as elements, so no HTML is ever injected.

export type HlNode = string | { cls: string; children: HlNode[] };

const ENTITIES: Record<string, string> = {
  "&amp;": "&",
  "&lt;": "<",
  "&gt;": ">",
  "&quot;": '"',
  "&#x27;": "'",
  "&#39;": "'",
};

function decode(text: string): string {
  return text.replace(/&(?:amp|lt|gt|quot|#x27|#39);/g, (entity) => ENTITIES[entity] ?? entity);
}

const TOKEN = /<span class="([\w\- ]*)">|<\/span>|[^<]+|</g;

/**
 * Reads highlight.js output. Only `<span class="...">`, `</span>` and text are
 * understood; any other `<` is kept as literal text, never as markup.
 */
export function parseHighlight(html: string): HlNode[] {
  const root: HlNode[] = [];
  const stack: { cls: string; children: HlNode[] }[] = [];
  const target = () => stack[stack.length - 1]?.children ?? root;
  for (const match of html.matchAll(TOKEN)) {
    const token = match[0];
    if (match[1] !== undefined) {
      const node = { cls: match[1], children: [] as HlNode[] };
      target().push(node);
      stack.push(node);
    } else if (token === "</span>") {
      stack.pop();
    } else {
      target().push(decode(token));
    }
  }
  return root;
}

/** The text a highlighted tree stands for. */
export function plainText(nodes: readonly HlNode[]): string {
  return nodes.map((node) => (typeof node === "string" ? node : plainText(node.children))).join("");
}
