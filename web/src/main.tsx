import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import { ClassicApp } from "./ClassicApp";
import { Quick, isQuickWindow } from "./Quick";
import { applyTheme, storedTheme, wantsClassic } from "./shell";
import "./styles.css";
import "./classic.css";

// Decided before anything reads the link, because the token is removed from it.
const quick = isQuickWindow();
const classic = !quick && wantsClassic();
applyTheme(storedTheme());

// `#classic` or `#v2` typed into an open window changes only the fragment; switch shells then too.
window.addEventListener("hashchange", () => {
  const parts = window.location.hash.replace(/^#/, "").split("&");
  if (!parts.includes("classic") && !parts.includes("v2")) return;
  if (wantsClassic() !== classic) window.location.reload();
});

const root = document.getElementById("root");
if (root) {
  if (quick) document.documentElement.classList.add("quick-window");
  if (classic) document.documentElement.classList.add("classic-shell");
  createRoot(root).render(<StrictMode>{quick ? <Quick /> : classic ? <ClassicApp /> : <App />}</StrictMode>);
}
