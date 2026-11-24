// Math written as $...$ or $$...$$, rendered by KaTeX. KaTeX loads on first
// use. It builds DOM nodes itself (no HTML string is parsed) and runs with
// `trust: false`, so a formula cannot add links, images or styles of its own.

import { useEffect, useRef, useState } from "react";

type Katex = typeof import("katex").default;

let loaded: Katex | null = null;
let loading: Promise<Katex | null> | null = null;

function loadKatex(): Promise<Katex | null> {
  loading ??= import("./katex-setup").then(
    (module) => (loaded = module.default),
    () => {
      loading = null;
      return null;
    },
  );
  return loading;
}

export function MathView({ tex, display }: { tex: string; display: boolean }) {
  const [katex, setKatex] = useState<Katex | null>(loaded);
  const target = useRef<HTMLSpanElement>(null);

  useEffect(() => {
    if (katex) return;
    let live = true;
    void loadKatex().then((module) => {
      if (live && module) setKatex(module);
    });
    return () => {
      live = false;
    };
  }, [katex]);

  useEffect(() => {
    const node = target.current;
    if (!katex || !node) return;
    try {
      katex.render(tex, node, {
        displayMode: display,
        throwOnError: false,
        trust: false,
        strict: "ignore",
        maxSize: 30,
        maxExpand: 1000,
        output: "htmlAndMathml",
      });
    } catch {
      node.textContent = tex;
    }
  }, [katex, tex, display]);

  const className = display ? "math math-display" : "math math-inline";
  // Until KaTeX has loaded (or if it cannot), the source is shown as text.
  if (!katex) return <code className={`${className} pending`}>{tex}</code>;
  return <span ref={target} className={className} aria-label={tex} />;
}
