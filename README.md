# LootLens: PoE2 loot price overlay

A free, open, read-only alternative to DivineFlow's loot overlay, written in Rust. While you play
Path of Exile 2, LootLens reads the ground-item labels on screen and puts a **live price on
the drops that matter** (currency, essences, runes, soul cores, omens, uniques including *unidentified* ones, tablets).
It is drawn in the game's own style: a price stands on the item's tooltip or extends its label.
**Hover an item** in your inventory or stash and you get its price too, **including rare gear**: LootLens works out
which modifiers matter, finds comparable listings on the official trade site and gives you an estimate.
It also shows **how much you made** in the last hour or two, **what a whole stash tab would sell for**, and writes a
**loot filter that follows market prices**.

![how it looks](docs/demo-overlay.png)

## Quick start

```powershell
.\run.ps1
```

The first run compiles the app (a few minutes). Start PoE2 in **Windowed Fullscreen** (the default).
The overlay only appears while the game window is focused.

| Hotkey | Action |
|---|---|
| `Ctrl+Alt+I` | details on / off: what you made, the last drops, prices; with the stash open, about that tab |
| `Ctrl+Alt+U` | cycle the price currency: Exalted → Chaos → Divine |
| `Ctrl+Alt+M` | cycle the minimum value shown: everything → 1 ex → 10 ex → 50 ex → 1 div → 5 div → 20 div |
| `Ctrl+Alt+K` | gear prices (bases, magic, rares, uniques via the trade site) on / off |
| `Ctrl+Alt+[` `]` | badge motion lead −/+ 4 ms (if badges run ahead of or trail behind items) |
| `Ctrl+Alt+O` | options window (exact thresholds, alerts, lookup settings, **Quit**) |
| `Ctrl+Alt+L` | hide / show the overlay |
| `Ctrl+Alt+X` | reset session totals |
| `Ctrl+Alt+S` | save the current frame + what OCR read to `~/.lootlens/snapshots/` (for tuning) |
| `Ctrl+C` in game (PoE's own copy) | prices the copied item, exactly as the game describes it (we only *read* the clipboard) |

Other commands:

```powershell
.\run.ps1 --scan shot.png                          # OCR + pricing once on a screenshot
.\run.ps1 --lookup "Heavy Belt" normal 80 82       # one real trade-site lookup
.\run.ps1 --price-item item.txt                    # estimate a rare from its Ctrl+C text
.\run.ps1 --smart-eval "Boots,Rings"               # test the estimates against real listings (slow: trade-site limits)
.\run.ps1 --filter-preview out.filter              # build the price filter into any file
.\run.ps1 --render-samples samples.png             # draw every kind of price to a PNG
.\run.ps1 --preview shot.jpg out.png [--details]   # draw the overlay onto a saved screenshot
.\run.ps1 --stash-scan frame.png                   # recognise the stash/inventory items of a snapshot
.\run.ps1 -Python                                  # the older Python build
.\run.ps1 --record                                 # also save what it saw and decided to ~/.lootlens/recordings (game window only, newest 300)
cd rust; cargo test --release                      # 127 tests
```

## What it does

- **Ground labels** are found by OCR (Windows' built-in engine, in horizontal bands), matched against ~1,860
  poe.ninja names, classified by label colour (is it unique-coloured?) and tracked so each drop counts once.
- **Price tags on the ground** only for drops worth your alert value or more ("Sound and floor prices from"). A tag extends the label: same
  height, same lettering, beside other labels rather than over them. Tags follow their label every game frame. Switch: "price tags on valuable labels".
- **Hover pricing:** one price at a time, on a plate that stands on the tooltip next to your cursor (beside it at the top of the screen). Tooltips are never counted as drops. Stacks show `4× · 0.39 c each`.
- **Quiet where prices are in the way.** Nothing is shown or counted while the Market or Currency Exchange is open, nor for asking prices on listed items, nor on the panels of
  essence monsters and strongboxes (their rewards and upgrade cost are not your items).
- **Currency tab.** Its special layout is read by slot, so tiers (Greater/Perfect) are told apart.
- **Thin-data warning.** poe.ninja prices come from trades, and over half of the PoE2 exchange items have under
  10 divine of traded volume, so their prices lag the real market (a soul core listed at 0.9 c while the in-game
  exchange offered 4 per chaos had 2.5 div of volume). Those prices get a `~`, and from 1 ex a `thin data: N div traded` line.
- **Stash and inventory borders.** When your stash or inventory is open, LootLens recognises the items by their icon
  art (poe.ninja's icons, downloaded once into `~/.lootlens/cache/icons`) and puts a thin frame around the valuable
  ones, brighter with the value. It is deliberately conservative: look-alike families ("Greater X Rune", "Perfect Essence of Y") tie, and a
  tie is priced at its *cheapest* reading, so a border means every plausible reading is valuable. Borders show at or above
  your gold-border value (`highlight_ex`, default 30 ex) and your minimum-value filter, and use the value of the whole stack.
- **Stash value.** What the whole tab would sell for is written on the empty strip below its cells, in divines and chaos, with the share that sells easily (at least
  10 div traded, and your stack is at most 10% of that): stack sizes are read from the digits the game prints, times the
  item's price. Totals are lower bounds: items it can't identify are counted but not priced. The options window's **Stash** tab keeps the last
  value of every tab you opened (`~/.lootlens/wealth.json`). Stack sizes are only read at 1440p, and **a stack containing the digit 8 is
  not read yet** (no snapshot has one): it counts as 1 and the total says "at least".
- **What you made.** One quiet line above the experience bar shows what your inventory gained in the last 1 h and 2 h and what this map dropped; a valuable
  drop or a copied item's price appears above it for a few seconds. The rest is one key away (`Ctrl+Alt+I`; **Earnings** tab: 24 h and the top items). It compares your
  inventory between looks and counts what is new after you were on a map. In towns and hideouts nothing is counted, because taking currency out of
  the stash looks the same as looting it; so **sales and crafting in the hideout are not included**. It only sees what is in the bag when you open it.
- **Market loot filter** (**Filter** tab). Writes `LootLens.filter`: a copy of the filter you use now with price rules in front. Currency stacks
  are ranked by what the *stack* is worth, cheap ones are hidden below your minimum, and items with too little trading are left to
  your own filter, which is never changed. It follows the hourly prices; the game only loads the new version when you press reload in its options.
- **Loot per map** (idea from Wealthy Exile / DivineFlow): every zone visit is timed and valued from the drops *seen on the ground, picked up
  or not*, so it is an upper bound on profit. Nothing is counted in towns and hideouts. The line above
  the experience bar shows the current map, and visits are saved to `~/.lootlens/zones.csv`. The options window's **Earnings** tab lists
  recent runs with value and value per hour and highlights the best one.
- **Price explorer** (options window, **Prices** tab): search any of the ~1,860 priced items, or list the biggest 7-day risers / fallers
  and the most valuable items, with `⚠` on prices that rest on little trading.
- **Item lookup (hover a normal or magic item):** after the cursor rests for ~0.7 s, LootLens searches the PoE2
  trade site for the same base type (and, for magic items, the mods it could read) and shows the **lowest / average /
  highest asking price of the cheapest 10 listings**, the total number of listings, and cautions:
  *thin market* (< 5 listings), *crowded* (>= 150), *wide spread* (high >= 4x low). These are asking prices;
  the trade API has no sales history.
- **Smart prices for rare items** (hover ~1 s, or `Ctrl+C`): nothing to tick or tune. Resistances are added up, life and attributes become totals,
  armour is judged by its defences and weapons by their damage per second, filler modifiers are dropped. It then searches the whole item class for rares at
  least as good, and relaxes the search step by step until there is something to compare with. The card shows an estimate, the price that sells
  fast, how many stats the comparables share, and what it was judged by. "At least" means the comparables lack something your item has.
  The trade site limits how much you may ask: about three items per minute. Copy as many as you like: up to six wait in line, the newest
  first, and the card counts down to their turn. Answers are kept for 30 minutes, so looking at the same item again is free, and a cheap
  unique with ordinary rolls shows its poe.ninja price without a search (`Ctrl+C` searches anyway).
- **Uniques by version, not just by name**: corruption, sockets and how good the rolls are decide the search, next to the usual poe.ninja price.
  The tooltip does not say how many sockets there are, so press `Ctrl+C` on corrupted gear to include them.
- **Read-only.** No memory reading, no injected input, no packet capture. Only screen pixels, `Client.txt`,
  and the clipboard after *you* press Ctrl+C. The overlay is excluded from screen capture, so OCR never reads its
  own badges (this also hides it from OBS; `--no-exclude` shows it).

### Problem reports

While you play, LootLens notices readings that are probably wrong and keeps the evidence in
`~/.lootlens/reports/<session>/`: `report.md` (what, when, where), the frame, an exact crop and every line it read.
It looks for: names that are almost an item, stack sizes that were lost or changed, tooltips without a price for 5 s,
unread modifiers and stash numbers, and Ctrl+C text that differs from what was read from the screen. A problem is
reported once per session, at most 40 per session; the oldest pictures go when the folder passes 200 MB. Nothing is sent
anywhere, and windows over the game are blanked. Switch: Options > Settings > Problem reports (`problem_reports`).
`lootlens --problems IMAGE...` shows what would be flagged in saved frames.

## Configuration

`~/.lootlens/config.json` is shared with the Python build. Useful keys: `display_unit`, `min_show_value` /
`min_show_unit`, `highlight_ex`, `alert_ex`, `lead_ms`, `lookup_enabled`, `lookup_dwell_ms`, `lookup_ilvl_window`,
`lookup_contact` (optional contact text added to the trade-site User-Agent; empty by default).
Logs: `~/.lootlens/lootlens-rs.log`; every counted drop: `~/.lootlens/drops.csv`.

## Layout

```
rust/       the app (Cargo project: capture, OCR, follower, overlay, trade lookups)
lootlens/   the earlier Python build (kept as a reference implementation; run with -Python)
docs/       RESEARCH.md: findings and decisions
tools/      synthetic frame renderer (PoE2's real label font) and a fake game window for tests
```

## Status

Verified on your real snapshots: stash/inventory panel detection and icon recognition (stash tabs and inventory),
the exchange-window false positive, tooltip reading; also capture, OCR and font handling; the drop pipeline, overlay and item lookup in a
live run against a fake game window (the overlay's pixels dumped and inspected), including a real trade-site lookup.
**Not yet confirmed in live gameplay:** what you made (Earnings), the loot filter in the game itself, rare items read from the hover tooltip (Ctrl+C text is
exact), stack counts, stash totals, and the single hover badge. Known limits: stash borders and totals cover items with a poe.ninja exchange icon
(not gear/uniques yet); returning to a map through a portal counts what is still on the ground again; the live ratio in the in-game Currency
Exchange can't be read yet (its digits aren't picked up by OCR). Planned: Expedition/Ritual pricing.
