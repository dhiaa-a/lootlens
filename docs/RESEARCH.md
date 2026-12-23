# LootLens: research, findings, and decisions

_Written 2026-12-21. PoE2 1.0 launched 2026-12-11; current league: **Conquerors of Wraeclast**._

## 1. What DivineFlow is (divineflow.site)

A **paid, closed-source, Windows-only PoE2 companion** (v1.0.63 at time of writing, ~188 MB zip),
sold through FunPay for about **$8.38 per 30 days**. Each key is **bound to one PC by HWID**, and the
installer asks for **Windows admin rights**. The site is in RU and EN, and the only demo video is in Russian.

Features advertised:

| DivineFlow feature | What it does |
|---|---|
| In-Game Loot Overlay | HUD showing drop value, gold, XP, and map profit while farming |
| Hover Item Price Checker | price and stack value of the hovered inventory item, no hotkey |
| Stash Value / Net Worth | per-tab value, hourly growth, shown in Divine/Exalted/Chaos |
| Map Profit & Divines/hour | session, last hour, and last 3 hours; daily charts |
| Map Loot Analytics | map history, profit after costs, filter by currency and uniques |
| Expedition / Ritual overlays | price the Runeshape and Ritual Favours options, highlight the best one |
| Currency Prices & Economy | Divine↔Exalted/Chaos rate, 7-day price history |
| Campaign guide HUD | Act 1–6 routes and bosses |

**What the site leaves out:** how items are detected (OCR, memory, clipboard?), where prices come
from, and whether it follows GGG's third-party policy. Admin rights plus a "no hotkey" hover price
check suggest screen reading at the least. Memory reading can't be ruled out, and that would be a ban risk.

## 2. Ways to detect a dropped item in PoE2

| Method | Pros | Cons | Verdict |
|---|---|---|---|
| Game memory reading | exact, fast | **clear ToS violation**, gets accounts banned, breaks every patch | ❌ never |
| Packet sniffing | exact | encrypted, ToS violation | ❌ |
| `Client.txt` log | allowed, already used by many tools | does **not** log item drops (only zones, chat, and level-ups) | ✅ for zone/map tracking later, ❌ for drops |
| Official stash/character API | allowed | PoE2 OAuth needs app approval; there's no live inventory feed | later, for stash value |
| **Screen capture + OCR of ground labels** | read-only and passive (the same class as Lailloken UI / Exiled Exchange screen reads); works with any loot filter; sees the drop the moment its label renders | OCR noise; can't see labels hidden by the filter | ✅ **MVP primary** |
| **Ctrl+C clipboard (user presses it)** | exact item text with stack size; same model as Exiled Exchange 2 | needs a key press per item | ✅ **MVP secondary** (we only *read* the clipboard; we never send keys) |

### Notes on the user's setup (from local config)
- 2560×1440, `borderless_windowed_fullscreen=true`. A topmost overlay and GDI/DXGI capture both work.
- Loot filter: **NeverSink 4-VERY STRICT** (online filter). Valuable currency gets a **solid
  colored label box** (red-on-white for S tier, black-on-orange for C tier, and so on), so OCR has to
  handle dark-on-light as well as light-on-dark text. A grayscale conversion fixed this in the spike
  (9/9 labels read, about 160 ms per 1440p frame).

## 3. Price data

- **poe.ninja PoE2 exchange API** (public, no auth):
  `GET https://poe.ninja/poe2/api/economy/exchange/current/overview?league=<name>&type=<Category>`
  - Returns `items[] {id, name, category}` and `lines[] {id, primaryValue (in Divines), volumePrimaryValue, sparkline}`,
    plus `core.rates` (e.g. `exalted: 297, chaos: 25.33` per Divine).
  - Categories that return data: Currency, Fragments, Abyss, UncutGems, LineageSupportGems, Essences,
    SoulCores, Idols, Runes, Ritual (omens), Expedition, Delirium, Breach. That's ~600 priced names.
  - League list: `GET https://poe.ninja/poe2/api/data/index-state` → `economyLeagues[0]` is the current challenge league.
  - poe.ninja blocks abusive clients, so we **cache to disk and refresh every 15 minutes** with an honest User-Agent.
- The official GGG currency-exchange API needs an OAuth service token, so it's left for later.

## 4. Decisions

1. **Stack: Python 3.12 + PySide6 (Qt) overlay + mss capture + Windows.Media.Ocr + rapidfuzz.**
   Everything else needed is already on the machine: Windows OCR (en-US installed), no admin, no CUDA, no model download.
2. **Read-only by design:** no memory access, no injected input, no packet capture. The app only
   reads screen pixels, `Client.txt` (later), and the clipboard after the user presses Ctrl+C.
   Any automation of game input is deliberately out of scope.
3. **OCR pipeline:** capture the PoE2 window's client area → grayscale → Windows OCR → each line is
   fuzzy-matched against the ~600 poe.ninja names (case-insensitive; `3x`/`x3` stack prefixes and
   `N Gold` parsed) → priced. HUD regions (orbs and skill bar, minimap, quest tracker, chat) are masked out.
4. **Overlay windows use `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`**, so our own badges
   never show up in the OCR capture (no feedback loop). They're also click-through, always on top, and
   only visible while PoE2 is the foreground window.
5. **Drop tracking:** labels are tracked across frames by name and position. A new track confirmed in 2
   frames counts as one *drop event*, which feeds the session total and the loot feed. Tracks survive 2 s
   of occlusion so a label hidden by effects isn't double-counted.
6. **Valuation is in Exalted Orbs by default** (the common trade unit in PoE2 1.0), with Divine
   shown for large values. Value thresholds give a gold-border highlight and an optional sound.

### Findings from building the pilot
- **Windows OCR estimates one skew angle per image.** On a busy scene (textured ground, scattered
  labels) it guessed 5–30° on 33 of 64 test frames and returned rotated garbage. Fix: OCR in
  horizontal bands about h/8 tall with overlap; a band that still reports skew is split and retried,
  and duplicate readings from overlapping bands are merged. Correct reads went from 247 to 336 on the same
  64 frames, at ~110 ms per 1600×900 frame.
- **Fontin SmallCaps** (PoE's label font) reads well: 8/8 labels at 1440p. At 1080p the small default
  gold label can misread digits (`2AS1`), so the gold parser maps A/S/O/I/B to digits.
- **Camera motion:** one median displacement gets skewed by duplicate item names. A consensus
  (most-agreed displacement) estimate plus dead-reckoned world coordinates for counted drops
  removed the double counts in the moving demo: exactly 9/9 events over 50 s.

### Rust rewrite (2026-12-21): what it changed and what it did not
- **OCR is the same Windows engine either way**, so Rust does not make recognition itself faster. The measured gains:
  OCR input is 8-bit grayscale (4x less data than before): ~130 ms vs ~225 ms per 1440p frame on the same real frame;
  no Python GIL, so the 60 Hz follower can no longer be stalled by the OCR thread's frame conversion (the Python
  build's follower ticks had a max gap of 131 ms); one small exe.
- **Frame-synchronous tracking.** DXGI `AcquireNextFrame` blocks until the game presents a frame and
  `LastPresentTime` gives its exact time, so the camera-speed estimate is no longer blurred by thread-scheduling
  jitter (the root cause of the earlier "shaky" badges).
- **Overlay = software-rendered layered window**, not OpenGL: a transparent, layered OpenGL window never became
  visible/capturable on this machine (an opaque one with the same code was just as invisible to screen capture), while
  a CPU-composited `UpdateLayeredWindow` surface is verifiable (the overlay's pixels can be dumped) and capture-excludable.
  egui is used only for the options window.
- **HDR:** a monitor in HDR mode makes DXGI duplication hand back half-float frames; we request SDR (`DuplicateOutput1`)
  and read the real frame format from the first frame, with a CPU half-float to sRGB fallback.
- **Bugs found with real frames:** a chat line containing a colon (`:urrency in room`) made the "is this a tooltip?"
  heuristic flip a ground label to hover and back (white badge without the stack line). Tooltip lines must now be
  centred under the item name, the chat mask is wider, and a physical label can no longer split into a ground and a hover track.

### Findings from the user's real stash / exchange snapshots (2026-12-21)
- **poe.ninja prices are unreliable for thin items.** 52% of the 683 PoE2 exchange lines have < 10 div of traded volume
  (27% < 1 div). Example: Topotante's Soul Core of Dampening was 0.90 c (2.46 div volume, -37% over 7 days) while the
  in-game Currency Exchange showed 4 per chaos = 0.25 c. The `~` / "thin data" marking is the response; the exchange's own ratio
  would be the truth, but its digits (`1 : 4`) are not read by Windows OCR.
- **Grid geometry (1440p, scales with screen height):** stash 12x12 at (22,168), inventory 12x5 at (1695,787), cell = 70 px.
  Open panels score 6.7-18.7 on a grid-line contrast test, closed ones <= 1.1.
- **Icon art:** poe.ninja's 108 px icons are the same art as the game's, but the game's colour grading means even the best
  scale/offset only reaches NCC 0.68-0.85, so recognition uses a coarse 22x22 colour descriptor (cosine similarity) instead of
  pixel matching. Distinct art matches at 0.85-0.95; unrelated items (gear) score 0.2-0.5 and are ignored; sibling families tie
  and are priced at their cheapest reading.
- **Currency Exchange window false positive:** item names printed in its "I Want / I Have" rows were detected as ground drops;
  ground detections inside that window (found by its title) are now ignored.

### Stack counts (2026-12-22)
- Windows OCR reads 2-3 of 51 stack sizes. The game draws the digits pixel-identically (pure white, black outline, fixed position), so exact
  glyph shapes work: 206 of 206 labelled cells (69 stacks). **That test is partly in-sample:** the shapes were taken from the same
  snapshots, 9 rests on a single example, 7 and 0 on one inventory, and 8 has never been seen.
- The printed number covers part of the icon and dragged matches down (0.62 instead of 0.8+). Those pixels are now left out of the comparison.

### Review: what was wrong (2026-12-22)
- **False drops.** 16 bursts of 4+ different items within one second held 134 of 402 rows but 99% of the logged value (1.59 M of 1.60 M ex,
  including two Mirrors). The 21:05-21:37 ones were item lists read in the hideout; the 20:20-20:57 ones repeat one identical set, like
  the fake-window test, which also wrote to the real log. Now nothing is counted in towns/hideouts, and test runs do not write `drops.csv`. Old rows are untouched.
- **Zone changes.** Opening the world map logs `Set Source [Act 6]` and closing it logs the same zone again (546 times in this Client.txt). Each one
  reset the tracker (recounting visible drops) and split the visit. A zone change now needs a `Generating level` line first; its area id
  also identifies towns and hideouts (28 of 28 names correct in this log).
- **HTTP 304.** ureq returns "not modified" as success with an empty body, which was reported as an unusable response. Handled as unchanged now.
- **Loose matching removed.** A second, looser icon-matching tier existed only to work around the digits covering the art. With them masked, all 42
  items of the test tab match at the strict threshold; what it still guessed (7x a blue item as "Rune of Vital Flame") was probably wrong.

### Item lookup design
- poe.ninja has no base-item or magic-item prices for PoE2, so those use the official trade API
  (`/api/trade2/search/poe2/<league>` then `/fetch/<ids>`; static `data/items` + `data/stats` give 3,535 base types
  and ~3,800 mod templates). Two requests per lookup.
- Query: base type + rarity + item-level bracket (normal) or recognised mods at >= 90% of the rolled value (magic).
- Output: low / average / high of the cheapest 10 listings, total listing count and cautions. Asking prices only.

### Similar tools and data sources (2026-12-22)

| Source | What it offers | Use for LootLens |
|---|---|---|
| [poe.ninja API](https://poe.ninja/docs/api) | Economy endpoints open to third parties, PoE2 prices refreshed hourly; the builds API is not; desktop apps "should proxy" and heavy use is blocked | Kept: one refresh per hour with ETag. **If LootLens is ever distributed, it needs a small proxy** |
| [GGG developer API](https://www.pathofexile.com/developer/docs/reference) | Account stashes are PoE1 only. PoE2 has currency-exchange and item-filter endpoints, both behind an approved OAuth app | Not usable without GGG's approval. Item-filter access could update your online filter directly |
| [DillaPoE2Stat](https://github.com/DoofDilla/dillapoe2stat) | Inventory value per map; its README says GGG switched off the inventory API it relied on | Confirms that reading the screen is the way that keeps working |
| [StashSage](https://rheinze08.github.io/StashSage) | Machine-learned rare prices for PoE2; the hosted API needs manual approval on Discord | Not used: needs an account. Possible second opinion later |
| [Exiled Exchange 2](https://github.com/Kvan7/Exiled-Exchange-2) | Price check that prefills the trade search (totals for resistances/life, item class instead of base) and lets you tune it | Its idea of totals + class is what smart pricing automates; LootLens also does the loosening and the estimate |
| [FilterBlade / NeverSink](https://www.filterblade.xyz) | Filters with economy tiers from poe.ninja; automatic updates are a paid feature | LootLens puts its own price rules in front of whatever filter you use |

### Loot filter design
- First matching block wins, so price rules go in front of an otherwise unchanged copy. Only names the base filter already uses are written: an unknown base type makes the game reject the
  whole file ([filter reference](https://www.pathofexile.com/item-filter/about)). Uniques are promoted only if *every* unique on that base is worth 1 div.
- The game does not notice a changed file; it has to be reloaded in the options.

### Smart prices for rare items: design
- Steps: read (Ctrl+C text, or the tooltip) → reduce to 3-6 search keys → search the item class at 85% of each value or better → require one stat fewer until at least 4 listings match → estimate from the
  cheapest six, one per seller, without lone bait prices.
- Movement speed, skill levels, spirit and extra projectiles are always required: they decide the price.
- Items that lack one stat set a floor. If a few listings do match on everything, the estimate lies between that floor and their price; if none do, the card says "at least".
- **Trade-site limits (from its headers):** searches 5 per 10 s, 15 per 60 s, 30 per 5 min (then a 30-min block), 600 per 6 h; fetches 12 per 4 s, 16 per 12 s, 50 per 5 min. The client follows the headers,
  keeps one request in reserve per window, and remembers a block across restarts.
- **There is also an unstated limit.** Three evaluation runs (26 requests in 62 s; 12 in 13 s; 12 a minute for two minutes) each ended in a 10-minute block that carried no limit headers. The exact
  threshold is unknown and is not worth probing. LootLens now stays at 5 requests per 30 s and 6 per minute in total, one or two rares per minute.
- **Accuracy: not established.** 23 real listings were estimated. Asking prices are a poor yardstick: the estimate was below the asking price for 21 of them, often because
  thousands of rares at least as good are listed for about 1 ex. That shows the search finds cheaper equivalents, not that the estimate is what a sale would bring.

### Self-check on live recordings (2026-12-22)
- `--record` saves the game picture with what LootLens decided. The first 26 frames (one map) showed: scenery mistaken for an open, empty inventory (booked -28 ex), and a hovered stack of 14 priced as 1
  because OCR split "STACK SIZE:" from "14/300". Both fixed. Grid scores: open 14 and up, 8 under a tooltip, scenery up to 5.7.

## 5. How LootLens aims to beat DivineFlow

- **Free and open source.** No HWID lock, no admin prompt, no 188 MB download.
- **Open about how it works and where prices come from** (poe.ninja, with timestamps shown).
- Works with **any loot filter**, because it reads what you see.
- Configurable value thresholds, an exclusion-from-capture overlay (safe for streamers), and a replay/test mode for development.

## 6. Roadmap after the MVP
1. Zone/map session tracking from `Client.txt` (`[SCENE] Set Source [...]`) → profit per map, Divines per hour.
2. Label-box segmentation (crop only filter boxes before OCR) for more accuracy and less CPU.
3. Hover price check on inventory tooltips (same OCR applied to the tooltip region).
4. Expedition and Ritual reward pricing, stash value via the official OAuth API.
5. Packaging with PyInstaller into a single exe.

### Findings from the first self-check recordings (2026-12-22)
- Recordings are JPEG (quality 88): stack digits and some labels read worse in a replay than they did live. Compare with the JSON next to
  the picture before calling a difference a regression.
- Unique tooltip headers are brighter than ground labels, so their colour was not taken for "unique" and Foxshade got no price.
- OCR reads the slash of `2/20` as a 1 (`2120`) or returns the number apart from its label; both are undone.
- The digit 8 was harvested from recordings (five equal copies), not from a lossless frame; up to 4 px of difference are tolerated.
- A counted drop that was picked up used to swallow the next drop of the same item nearby; it is now remembered for 30 s and a short distance only.
- Currency tab slots 14, 19, 20, 31 and 36 were empty, so what they hold is not in the table (they fall back to icon matching; 31 is assumed Perfect Chaos).

### Six fixes from the second set of recordings (2026-12-22)
- **Text ending at x = 2048 was our own HUD mask, not the OCR engine.** The quest list area (from 80 % of the width) was blanked before reading, and tooltips are drawn over it.
  Now only the skill bar is blanked; the other areas are read, and ground labels in them are ignored. Costs 0-60 ms per frame on the replays.
- "Item Level" is only printed with advanced descriptions on. Without it, the item class line ("BOOTS") is the landmark, and at least one modifier must have been read.
- Digits: the nearest shape within 7 px wins if the second is at least 7 px further off (size may differ by 1 px). Shapes that stay unread go into the log as text, ready for the glyph table.
- Named currency slots that match their own icon below 0.55 are covered (0.45 at most under a tooltip, 0.72 and up otherwise) and are not counted.
- Areas with "airlock" in their id are trial entrances and count as home, as does any area where the stash was opened.
- Essences differ by tint only, and the game shows them with more contrast than the art. Look-alikes are now compared by how well one brightness curve explains all three colour channels.
  In the recorded essence tab, 8 of 11 are unique now. Three stay ambiguous: Enhancement / Abrasion, Seeking / Abrasion / Enhancement, Sorcery / Command.

### Pricing the version of a unique (2026-12-22)
- poe.ninja has one price per name and base, but lists every modifier with its roll range. That tells which modifiers vary, how good a roll is, and rejects misread numbers.
- Search: same name and base, same corruption state, sockets if more than usual (or corrupted), rolls within 15 % of their range. Then half of the rolls, then none.
  Rolls below 30 % of their range are not asked for: any copy has that.
- The site keeps separate "(Local)" stats for armour, evasion and so on. poe.ninja marks those modifiers with `local_` ids.
- Checked with two real searches (same rolls, 107 evasion / 30 dexterity): corrupted Foxshade with 4 sockets at least 9 div (8 listed; the game's market showed 9-10 div), plain Foxshade 1 ex (650 listed).
- The tooltip does not print the socket count, only Ctrl+C does. Sockets are drawn on the hovered item as rings; counting them there needs more samples (filled sockets, neighbouring items).
- Charms, flasks, relics and tablets have no class line that is recognised, so without "Item Level" they keep the poe.ninja price.

### Windows over the game (2026-12-22)
- With the options window open, its Stash tab was read as loot (snapshot 164113: four items priced). While that window has the focus, any other window over the game was read too.
  Ordinary windows above the game are now blanked before anything is read, and the stash/inventory scan pauses while one covers a grid. Layered and click-through windows are left alone: they are overlays, often invisible and screen-sized.

### Loot piles and repeated searches (2026-12-22, evening)
- Snapshots 163127-163131 (end of a Trial of Chaos): at normal size Windows OCR lost the "20X" of "20X EXALTED ORB" ("OX", or nothing), so stacks were booked as 1. Doubtful item lines are now read again at 2x size with 60 px more on the left: about 3 ms each, at most 20 per frame, +8 ms per scan on average over 104 saved frames.
- Neighbouring labels read as one line are split where both halves are item names; the space between them is no guide, because the label border is read as an "I".
- Item names of 30 letters and more below a label looked like tooltip text, so whole piles were taken for tooltips and not booked. Lines that are item names no longer count.
- A stack that turns out bigger after it was booked (read twice) adds the difference as a second line in drops.csv.
- Ctrl+C on an item that was just priced reuses the answer; a search waits up to a minute for its turn instead of failing.

### Problem reports (2026-12-23)
- `problems.rs` looks for signs of a misreading in every scan, so nobody has to take snapshots. Checked on the 104 saved
  frames: one finding, and it is real ("TL S SOUL ORE OF FOULNESS", a partly hidden label that was never counted).
- The first version flagged quest texts in nearly every frame ("Keepers of the Flame" is 81% Keeper of the Arc). Item
  names are printed in capitals, quests are not.
- A stack number that is lost completely leaves a perfect item name. The label's box shows it: the text sits in the
  middle, so a box that goes on much further to the left than to the right has something unread in it. No false alarms
  in the 104 frames. The same measure could trigger a second reading.
- Ctrl+C text is exact, so each copy is a free check of the tooltip, the stash picture and the stack number.
- Not covered: a wrong but valid item name, unless it is copied.

### "Next lookup in 30 s" after Ctrl+C (2026-12-23)
- One item took 2 to 5 requests of the 6 per minute we allow ourselves (PACE), so the third item within a minute failed, or a
  lookup stopped half way. The site was never the one to refuse; raising PACE would only trade our wait for its 10-minute block.
- Fewer requests: searches and offers are remembered for 30 minutes (hovering, then copying the same item costs nothing), the offers
  of two searches come in one request (checked: the site accepts ids from different searches), and cheap uniques with ordinary
  rolls are not searched on hover. Every such search in the log had come back with the usual 1 ex.
- No more refusals: a lookup starts when there is room for a search and its offers, the rest waits in line with a countdown.
- Only a break the site itself asks for is reported as such; uniques still show their usual price then.
- Also seen in the headers: 600 searches and 1000 offer requests per 6 hours. Three items a minute for more than 3 hours would reach it.

### The overlay in the game's own style (2026-12-23)
- What made it annoying: a permanent box of 12 to 19 lines, a floating price on every 0.2 ex drop, rounded boxes in another typeface, and
  a price on each of about 20 entries of the Currency Exchange's item chooser (its title was behind a tooltip, so the window was not recognised).
- The game's look, measured: panels nearly black, a bronze line (107,78,44), two dark rows, a second line (113,93,58); 13 px from the edge of a
  currency tooltip to its title; text is Fontin SmallCaps, 28 px a line, titles 36 px (at 1440p).
- Fontin is not ours to ship. Path of Building installs it as bitmap sheets, which are read from there if present; otherwise Palatino.
- OCR boxes are up to 10 px off on gear titles and coloured labels, too much to attach anything to. `edges.rs` finds the real edges: the lines
  above a tooltip title, and a label's background measured along the margins above and below the letters (OCR may miss letters).
- Only capitals are items: of 102 recorded "ground" readings, 56 were in small letters, all from lists or chat (exchange, Expedition's Runeshape
  list, which had added about 95 ex to one session). All 76 real tooltip titles and gold labels were in capitals.
- Near misses in the problem reports now need a box around the text: 42 flagged signs in 148 saved pictures became 7.
- One frame costs 0.8 ms to draw, most of it clearing the picture.
