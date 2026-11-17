import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

// During development (`npm run dev`) API calls go to a running `kairos serve`.
export default defineConfig({
  plugins: [react()],
  build: { outDir: "dist", emptyOutDir: true, sourcemap: false },
  server: { proxy: { "/api": "http://127.0.0.1:7878" } },
});
