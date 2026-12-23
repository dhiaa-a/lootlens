// Fetch the reports that are not on this computer yet: `npm run pull`.
// Writes inbox/reports.jsonl and one picture per report. Needs `npx wrangler login` as the owner.
import { execFileSync } from "node:child_process";
import { appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";

const where = process.argv.includes("--local") ? "--local" : "--remote";
const dir = new URL("./inbox/", import.meta.url);
const list = new URL("reports.jsonl", dir);
mkdirSync(dir, { recursive: true });
let last = existsSync(list) ? Math.max(0, ...readFileSync(list, "utf8").trim().split("\n").filter(Boolean).map((l) => JSON.parse(l).id)) : 0;
const query = (sql) => JSON.parse(execFileSync(process.execPath, ["node_modules/wrangler/bin/wrangler.js", "d1", "execute", "lootlens", where, "--json", "--command", sql],
  { cwd: new URL(".", import.meta.url), maxBuffer: 1 << 28, stdio: ["ignore", "pipe", "inherit"] }).toString())[0].results;

let n = 0;
for (;;) {
  const rows = query(`SELECT id, at, install, app, league, screen, kind, what, read, hex(picture) AS picture FROM reports WHERE id > ${last} ORDER BY id LIMIT 25`);
  for (const { picture, ...r } of rows) {
    const bytes = Buffer.from(picture || "", "hex");
    if (bytes.length) {
      r.picture = `${String(r.id).padStart(5, "0")}-${r.kind}.${bytes[0] === 0x89 ? "png" : "jpg"}`;
      writeFileSync(new URL(r.picture, dir), bytes);
    }
    appendFileSync(list, JSON.stringify({ ...r, read: JSON.parse(r.read) }) + "\n");
    last = r.id;
    n++;
  }
  if (rows.length < 25) break;
}
console.log(`${n} new reports in ${dir.pathname}`);
