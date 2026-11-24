import { findMatch } from "./textmatch";

interface HighlightRegistry {
  set: (name: string, highlight: unknown) => void;
  delete: (name: string) => void;
}

const NAME = "kairos-find";

/**
 * Scrolls to the first text in `root` that contains `query` and marks it with
 * the CSS custom highlight (no DOM changes, so React's tree stays intact).
 * Returns a function that removes the mark, or null when nothing matched or
 * the browser cannot highlight.
 */
export function highlightFirstMatch(root: HTMLElement, query: string): (() => void) | null {
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const match = findMatch(node.nodeValue ?? "", query);
    if (!match) continue;
    node.parentElement?.scrollIntoView({ block: "center", behavior: "smooth" });
    const registry = (CSS as unknown as { highlights?: HighlightRegistry }).highlights;
    const Highlight = (globalThis as unknown as { Highlight?: new (...ranges: Range[]) => unknown }).Highlight;
    if (!registry || !Highlight) return null;
    const range = document.createRange();
    range.setStart(node, match.start);
    range.setEnd(node, match.end);
    registry.set(NAME, new Highlight(range));
    return () => registry.delete(NAME);
  }
  return null;
}
