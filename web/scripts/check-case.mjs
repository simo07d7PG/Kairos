// Fails when two tracked files differ only by letter case (or, under web/src,
// only by extension and case): they collide on Windows' case-insensitive file system.
import { execFileSync } from "node:child_process";
import { dirname } from "node:path";
import { fileURLToPath } from "node:url";

const root = `${dirname(fileURLToPath(import.meta.url))}/../..`;
const files = execFileSync("git", ["ls-files", "-z"], { cwd: root, encoding: "utf8" }).split("\0").filter(Boolean);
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
