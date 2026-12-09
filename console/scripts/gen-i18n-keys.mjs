import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const scriptDir = path.dirname(fileURLToPath(import.meta.url));
const consoleDir = path.resolve(scriptDir, "..");
const sourcePath = path.resolve(consoleDir, "../locales/console/en.json");
const outputPath = path.resolve(consoleDir, "src/i18n/keys.gen.ts");

function renderKeys(keys) {
  const chunks = [];
  for (let i = 0; i < keys.length; i += 4) {
    const slice = keys.slice(i, i + 4).map((key) => JSON.stringify(key));
    const isLast = i + 4 >= keys.length;
    chunks.push(`  | ${slice.join(" | ")}${isLast ? ";" : ""}`);
  }
  const lines = [
    "// Generated from locales/console/en.json by scripts/gen-i18n-keys.mjs. Do not edit by hand.",
    "// biome-ignore format: generated compact key union",
    "export type MessageKey =",
    ...chunks,
    "",
  ];
  return lines.join("\n");
}

const raw = fs.readFileSync(sourcePath, "utf8");
const data = JSON.parse(raw);
if (typeof data !== "object" || data === null || Array.isArray(data)) {
  console.error(`Expected a JSON object in ${sourcePath}`);
  process.exit(1);
}

const keys = Object.keys(data).sort();
if (keys.length === 0) {
  console.error(`No translation keys found in ${sourcePath}`);
  process.exit(1);
}

const expected = renderKeys(keys);
const checkOnly = process.argv.includes("--check");

if (checkOnly) {
  const actual = fs.existsSync(outputPath) ? fs.readFileSync(outputPath, "utf8") : null;
  if (actual !== expected) {
    console.error("console/src/i18n/keys.gen.ts is out of date. Run `bun run i18n:gen`.");
    process.exit(1);
  }
  console.log(`i18n keys up to date (${keys.length} keys).`);
} else {
  fs.mkdirSync(path.dirname(outputPath), { recursive: true });
  fs.writeFileSync(outputPath, expected, "utf8");
  console.log(`Generated ${path.relative(consoleDir, outputPath)} (${keys.length} keys).`);
}
