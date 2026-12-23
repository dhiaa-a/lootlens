# The LootLens inbox

Receives the mistakes players agreed to send ([PRIVACY.md](../PRIVACY.md)). A Cloudflare Worker with a D1 database; reports can't be read over the web.

```powershell
npm install
npx wrangler login
npm run pull        # new reports go to inbox/reports.jsonl, with one picture each
```

- `worker.js`: takes and deletes reports, limits floods, forgets reports after 180 days
- `front/`: the public address (a Pages project that passes everything on to the worker)
- Set up from scratch: `npx wrangler d1 create lootlens`, put its id in `wrangler.jsonc`, `npx wrangler d1 execute lootlens --remote --file schema.sql`,
  `npm run deploy`, then in `front/`: `npx wrangler pages deploy --branch main`
- Try it on your own PC: run `schema.sql` with `--local`, `npm run dev`, and start LootLens with `LOOTLENS_INBOX` set to that address and a test window
