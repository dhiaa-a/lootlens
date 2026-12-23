// The LootLens inbox: takes problem reports from players who said yes, and deletes them on request.
// There is no way to read reports over the web; that takes the owner's Cloudflare login (see README.md).
// Addresses are used for the rate limit only and are never stored.

const MAX_BODY = 700_000;
const MAX_PICTURE = 450_000;
const PER_INSTALL_A_DAY = 80;
const PER_DAY = 1500;
const KEEP_DAYS = 180;
const MAX_DB = 350_000_000; // the free plan ends at 500 MB
const KINDS = new Set(["copy", "late-stack", "stack-size", "flicker", "pile", "near-miss", "no-price", "unread-mods", "stash"]);

const answer = (status, body) => Response.json(body, { status, headers: { "cache-control": "no-store" } });
const text = (v, max) => (typeof v === "string" ? v.slice(0, max) : "");
const isPicture = (b) => (b[0] === 0x89 && b[1] === 0x50 && b[2] === 0x4e && b[3] === 0x47) || (b[0] === 0xff && b[1] === 0xd8 && b[2] === 0xff);

/** The request's body, or null as soon as it is too long. */
async function body(req) {
  if (Number(req.headers.get("content-length") || 0) > MAX_BODY || !req.body) return null;
  const parts = [];
  let size = 0;
  for await (const p of req.body) {
    size += p.byteLength;
    if (size > MAX_BODY) return null;
    parts.push(p);
  }
  return new Blob(parts).text();
}

async function add(req, env, install) {
  const raw = await body(req);
  if (raw === null) return answer(413, { error: "too large" });
  let r;
  try { r = JSON.parse(raw); } catch { return answer(400, { error: "not JSON" }); }
  if (!r || !KINDS.has(r.kind) || typeof r.what !== "string") return answer(400, { error: "not a report" });

  let picture = null;
  if (r.picture) {
    try { picture = Uint8Array.from(atob(r.picture), (c) => c.charCodeAt(0)); } catch { return answer(400, { error: "bad picture" }); }
    if (picture.length > MAX_PICTURE || !isPicture(picture)) return answer(400, { error: "bad picture" });
  }
  const now = Math.floor(Date.now() / 1000);
  const mine = await env.DB.prepare("SELECT COUNT(*) AS n FROM reports WHERE install = ? AND at > ?").bind(install, now - 86400).first("n");
  if (mine >= PER_INSTALL_A_DAY) return answer(429, { error: "enough for today" });
  const all = await env.DB.prepare("INSERT INTO days (day, n) VALUES (?, 1) ON CONFLICT (day) DO UPDATE SET n = n + 1 RETURNING n").bind(Math.floor(now / 86400)).first("n");
  if (all > PER_DAY) return answer(429, { error: "enough for today" });

  const read = JSON.stringify(Array.isArray(r.read) ? r.read.slice(0, 80).map((l) => text(l, 200)) : []);
  await env.DB.prepare("INSERT INTO reports (at, install, app, league, screen, kind, what, read, picture) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)")
    .bind(now, install, text(r.app, 20), text(r.league, 60), text(r.screen, 20), r.kind, text(r.what, 600), read, picture).run();
  return answer(201, { ok: true });
}

export default {
  async fetch(req, env) {
    const path = new URL(req.url).pathname;
    if (path === "/") return new Response("LootLens inbox. What is sent and why: https://github.com/dhiaa-a/lootlens/blob/main/PRIVACY.md\n");
    if (path !== "/v1/reports") return answer(404, { error: "not found" });
    const { success } = await env.LIMIT.limit({ key: req.headers.get("cf-connecting-ip") || "local" });
    if (!success) return answer(429, { error: "too fast" });
    const install = req.headers.get("x-lootlens-id") || "";
    if (!/^[0-9a-f]{32}$/.test(install)) return answer(400, { error: "no id" });
    if (req.method === "POST") return add(req, env, install);
    if (req.method === "DELETE") {
      const { meta } = await env.DB.prepare("DELETE FROM reports WHERE install = ?").bind(install).run();
      return answer(200, { deleted: meta.changes });
    }
    return answer(405, { error: "POST or DELETE" });
  },

  /** Once a day: forget old reports, and the oldest ones first if the database gets full. */
  async scheduled(_event, env) {
    const now = Math.floor(Date.now() / 1000);
    let { meta } = await env.DB.prepare("DELETE FROM reports WHERE at < ?").bind(now - KEEP_DAYS * 86400).run();
    await env.DB.prepare("DELETE FROM days WHERE day < ?").bind(Math.floor(now / 86400) - 30).run();
    for (let i = 0; i < 20 && meta.size_after > MAX_DB; i++) {
      ({ meta } = await env.DB.prepare("DELETE FROM reports WHERE id IN (SELECT id FROM reports ORDER BY id LIMIT 100)").run());
    }
  },
};
