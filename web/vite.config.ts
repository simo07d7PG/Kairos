import react from "@vitejs/plugin-react";
import { defineConfig, type Plugin } from "vite";

/**
 * KaTeX's stylesheet lists woff2, woff and ttf for every font. Every browser the
 * app runs in (WebView2, current Chromium) takes woff2, so the other two are cut:
 * the build then ships one small file per font instead of three.
 */
function katexWoff2Only(): Plugin {
  return {
    name: "katex-woff2-only",
    enforce: "pre",
    transform(code, id) {
      if (!id.endsWith("katex.min.css")) return null;
      return code.replace(/,url\([^)]*\.woff\) format\("woff"\),url\([^)]*\.ttf\) format\("truetype"\)/g, "");
    },
  };
}

// During development (`npm run dev`) API calls go to a running `kairos serve`.
export default defineConfig({
  plugins: [katexWoff2Only(), react()],
  // No inlining: the CSP does not allow data: fonts, so KaTeX's small fonts stay files.
  build: { outDir: "dist", emptyOutDir: true, sourcemap: false, assetsInlineLimit: 0 },
  server: { proxy: { "/api": "http://127.0.0.1:7878" } },
});
