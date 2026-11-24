// Fails when two tracked files differ only by letter case (or, under web/src,
// only by extension and case): they collide on Windows' case-insensitive file system.
import { execFileSync } from "node:child_process";
import { readdirSync } from "node:fs";
import { dirname } from "node:path";
import { fileURLToPath } from "node:url";

const root = `${dirname(fileURLToPath(import.meta.url))}/../..`;
// Tracked files and files not committed yet (but not ignored); without git, walk the disk.
function listFiles() {
  try {
    const out = execFileSync("git", ["ls-files", "-z", "--cached", "--others", "--exclude-standard"], { cwd: root, encoding: "utf8" });
    return [...new Set(out.split("\0").filter(Boolean))];
  } catch {
    const found = [];
    const walk = (dir) => {
      for (const entry of readdirSync(`${root}/${dir}`, { withFileTypes: true })) {
        const path = `${dir}/${entry.name}`;
        if (entry.isDirectory()) {
          if (!["node_modules", "dist", "target", ".git"].includes(entry.name)) walk(path);
        } else found.push(path);
      }
    };
    walk("web/src");
    return found;
  }
}
const files = listFiles();
const seen = new Map();
const clashes = [];
for (const file of files) {
  const keys = [file.toLowerCase()];
  if (file.startsWith("web/src/")) keys.push(`ext:${file.toLowerCase().replace(/\.[^./]+$/, "")}`);
  for (const key of keys) {
    const other = seen.get(key);
    if (other && other !== file) clashes.push(`${other} <-> ${file}`);
    else seen.set(key, file);
  }
}
if (clashes.length > 0) {
  console.error(`Files whose names differ only by case (or extension, under web/src):\n  ${clashes.join("\n  ")}`);
  process.exit(1);
}
