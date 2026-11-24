import { useEffect, useState } from "react";
import { currentHighlighter, loadHighlighter, type Highlighter } from "./highlighter";

/** The syntax highlighter once it has loaded; `null` until then (callers show plain text). */
export function useHighlighter(wanted = true): Highlighter | null {
  const [highlighter, setHighlighter] = useState<Highlighter | null>(currentHighlighter);
  useEffect(() => {
    if (!wanted || highlighter) return;
    let live = true;
    void loadHighlighter().then((loaded) => {
      if (live && loaded) setHighlighter(loaded);
    });
    return () => {
      live = false;
    };
  }, [wanted, highlighter]);
  return highlighter;
}
