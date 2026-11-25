import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import { Quick, isQuickWindow } from "./Quick";
import { applyTheme, storedTheme } from "./shell";
import "./styles.css";
import "./parts.css";

// Decided before anything reads the link, because the token is removed from it.
const quick = isQuickWindow();
applyTheme(storedTheme());

const root = document.getElementById("root");
if (root) {
  if (quick) document.documentElement.classList.add("quick-window");
  createRoot(root).render(<StrictMode>{quick ? <Quick /> : <App />}</StrictMode>);
}
