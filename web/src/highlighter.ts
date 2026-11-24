// Loads the syntax highlighter on first use and caches it.

import { parseHighlight, type HlNode } from "./highlight";

export interface Highlighter {
  /** Highlighted nodes, or `null` when the language is unknown. */
  run: (code: string, language: string) => HlNode[] | null;
}

let loaded: Highlighter | null = null;
let loading: Promise<Highlighter | null> | null = null;

/** The highlighter if it has been loaded already. */
export function currentHighlighter(): Highlighter | null {
  return loaded;
}

/** Starts loading highlight.js; resolves to `null` if the chunk cannot be fetched. */
export function loadHighlighter(): Promise<Highlighter | null> {
  loading ??= import("./hljs-setup").then(
    (module) => {
      loaded = {
        run: (code, language) => {
          const html = module.highlightToHtml(code, language.toLowerCase());
          return html === null ? null : parseHighlight(html);
        },
      };
      return loaded;
    },
    () => {
      loading = null;
      return null;
    },
  );
  return loading;
}
