# LootLens: PoE2 loot price overlay

A free, open, read-only alternative to DivineFlow's loot overlay, written in Rust. While you play
Path of Exile 2, LootLens reads the ground-item labels on screen and puts a **live price next to
each drop** (currency, essences, runes, soul cores, omens, uniques including *unidentified* ones, tablets).
**Hover an item** in your inventory or stash and you get its price too; for **base and magic
items** it looks up the lowest / average / highest asking price on the official trade site.

![how it looks](docs/demo-overlay.png)

## Quick start

```powershell
.\run.ps1
```

The first run compiles the app (a few minutes). Start PoE2 in **Windowed Fullscreen** (the default).
The overlay only appears while the game window is focused.

| Hotkey | Action |
|---|---|
| `Ctrl+Alt+U` | cycle the price currency: Exalted → Chaos → Divine |
| `Ctrl+Alt+M` | cycle the minimum value shown: everything → 1 ex → 10 ex → 50 ex → 1 div → 5 div → 20 div |
| `Ctrl+Alt+K` | item lookup (base / magic items via the trade site) on / off |
| `Ctrl+Alt+[` `]` | badge motion lead −/+ 4 ms (if badges run ahead of or trail behind items) |
| `Ctrl+Alt+O` | options window (exact thresholds, alerts, lookup settings, **Quit**) |
| `Ctrl+Alt+L` | hide / show the overlay |
| `Ctrl+Alt+X` | reset session totals |
| `Ctrl+Alt+S` | save the current frame + what OCR read to `~/.lootlens/snapshots/` (for tuning) |
| `Ctrl+C` in game (PoE's own copy) | prices the copied item in the HUD (we only *read* the clipboard) |

Other commands:

```powershell
.\run.ps1 --scan shot.png                          # OCR + pricing once on a screenshot
.\run.ps1 --lookup "Heavy Belt" normal 80 82       # one real trade-site lookup
.\run.ps1 --render-samples samples.png             # draw every badge/card variant to a PNG
.\run.ps1 --stash-scan frame.png                   # recognise the stash/inventory items of a snapshot
.\run.ps1 -Python                                  # the older Python build
cd rust; cargo test --release                      # 76 tests
```

## What it does

- **Ground labels** are found by OCR (Windows' built-in engine, in horizontal bands), matched against ~1,860
  poe.ninja names, classified by label colour (is it unique-coloured?) and tracked so each drop counts once.
- **Badges follow labels every game frame** (template matching, sub-pixel) and move with the camera as a group;
  the overlay interpolates between frames on the compositor's refresh. They can be switched off in the options
  ("floating prices on items on the ground") if you only want hover prices.
- **Hover pricing:** one badge or card at a time, for the tooltip next to your cursor. Tooltips are never counted as drops. Stacks show `4× · 0.39 c each`.
- **Thin-data warning.** poe.ninja prices come from trades, and over half of the PoE2 exchange items have under
  10 divine of traded volume, so their prices lag the real market (a soul core listed at 0.9 c while the in-game
  exchange offered 4 per chaos had 2.5 div of volume). Those badges get a `~` and a `thin data: N div traded` line.
- **Stash and inventory borders.** When your stash or inventory is open, LootLens recognises the items by their icon
  art (poe.ninja's icons, downloaded once into `~/.lootlens/cache/icons`) and outlines the valuable ones in the tier
  colour. It is deliberately conservative: look-alike families ("Greater X Rune", "Perfect Essence of Y") tie, and a
  tie is priced at its *cheapest* reading, so a border means every plausible reading is valuable. Borders show at or above
  your gold-border value (`highlight_ex`, default 30 ex) and your minimum-value filter, and use the value of the whole stack.
- **Stash value.** The open tab's total appears beside the stash: stack sizes are read from the digits the game prints, times the
  item's price. Totals are lower bounds: items it can't identify are counted but not priced. The options window's **Stash** tab keeps the last
  value of every tab you opened (`~/.lootlens/wealth.json`). Stack sizes are only read at 1440p, and **a stack containing the digit 8 is
  not read yet** (no snapshot has one): it counts as 1 and the total gets a `≥`.
- **Loot per map** (idea from Wealthy Exile / DivineFlow): every zone visit is timed and valued from the drops *seen on the ground, picked up
  or not*, so it is an upper bound on profit. Nothing is counted in towns and hideouts. The HUD shows
  the current map and your last-1 h / 3 h totals, and visits are saved to `~/.lootlens/zones.csv`. The options window's **Maps** tab lists
  recent runs with value and value per hour and highlights the best one.
- **Price explorer** (options window, **Prices** tab): search any of the ~1,860 priced items, or list the biggest 7-day risers / fallers
  and the most valuable items, with `⚠` on prices that rest on little trading.
- **Item lookup (hover a normal or magic item):** after the cursor rests for ~0.7 s, LootLens searches the PoE2
  trade site for the same base type (and, for magic items, the mods it could read) and shows the **lowest / average /
  highest asking price of the cheapest 10 listings**, the total number of listings, and cautions:
  *thin market* (< 5 listings), *crowded* (>= 150), *wide spread* (high >= 4x low). These are asking prices;
  the trade API has no sales history. Rare items are deliberately not priced.
- **Read-only.** No memory reading, no injected input, no packet capture. Only screen pixels, `Client.txt`,
  and the clipboard after *you* press Ctrl+C. The overlay is excluded from screen capture, so OCR never reads its
  own badges (this also hides it from OBS; `--no-exclude` shows it).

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
**Not yet confirmed in live gameplay:** stack counts, stash totals, loot per map, and the single hover badge. Known limits: stash
borders and totals cover items with a poe.ninja exchange icon (not gear/uniques yet); the stack-size test uses the same snapshots the digit
shapes were taken from; returning to a map through a portal counts what is still on the ground again; the live ratio in the in-game Currency
Exchange can't be read yet (its digits aren't picked up by OCR). Planned: Expedition/Ritual pricing.
