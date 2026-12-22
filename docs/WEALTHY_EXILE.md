# Wealthy Exile (wealthyexile.com): study and how it fits LootLens

_Studied 2026-12-21 from the public pages, the site's own scripts and its privacy policy (the `/stash` and `/login`
pages are behind GGG sign-in and return 403 to scripts, so the stash feature is described from the home page and
the privacy policy)._

## What it is
A **Path of Exile 1** wealth tracker and farming-strategy site run by "Wealthy Exile LLC": league numbers 3.23-3.29, Maven /
Shaper / voidstones / Atlas passive tree / shrine belts / Thaumaturgic Dust, and a "Covens" league in its price tables.
It is a **website with accounts**, not an overlay: Next.js app, Stripe premium (no ads for premium), Google Analytics,
Meta Pixel and New Relic, Discord role integration. Not affiliated with GGG.

## Sections and what each really does

| Section | What it does | Data source | Fits an in-game overlay? |
|---|---|---|---|
| **Stash** ("the ultimate wealth tracker") | Currency per hour, per-tab value breakdown, snapshots over time, a price threshold (ignore cheap items), tracked-tab selection, hourly background sync | GGG **OAuth** scopes: `account:stashes`, `account:characters`, `account:leagues` (+ guild stash, atlas tree, item filters); items stored as "market price reference + quantity" | **Yes, the best idea.** We can't use OAuth (it needs an app registered and approved by GGG), but we can value the *open* stash tab from the screen |
| **Strategies** | Community farming strategies with **profit/hour**, 7-day trend, tags, author, favourites; public Atlas trees per league | User-submitted, profit from live prices | Partly: our own **per-map profit log** gives the same profit/hour from *your* runs (no community needed) |
| **Economy** | Price table by category with price, 7-day change, league-vs-Standard "profit margin" | Their price feed (poe.ninja-like) | **Yes, as a price explorer window** (search any item, 7-day movers). Standard-league arbitrage is a PoE1 thing |
| **Trade** | Bulk-trade marketplace: sellers list items at a **multiplier** of market price (0-200%), whisper buttons, 24 h listings, vouches, level gate | Their own listings database | No: needs a server and accounts. (The multiplier idea, listing price vs market price, is already hinted at by our trade-site lookup card) |
| **Services** | Boss-carry listings (price, vouches) | Own database | No |
| **Atlas** | Atlas tree builder + aggregate "which nodes are popular" | GGG OAuth atlas trees | No (PoE1 atlas; PoE2's differs) |
| **Dust** | Thaumaturgic Dust calculator: dust per item (ilvl 84, 20% quality) and Dust/Chaos | Price feed + dust formula | No (PoE1 mechanic) |

## What is transferable, ranked by value for LootLens
1. **Wealth tracker** (stash value, per-tab breakdown, history, threshold). DivineFlow sells the same ("Stash value & net worth", "hourly growth").
2. **Profit per hour / per map.** Wealthy Exile ranks strategies by it; DivineFlow has "Map profit & divines per hour". LootLens already records every drop and every zone change, so this is nearly free.
3. **Price explorer** with 7-day trend and (our addition) a *thin-data* flag. Useful when you want to look something up without hovering it.
4. Charts over time (wealth, profit/hour).
5. Not transferable: trade/services marketplace, atlas, dust, accounts, premium, ads.

## Design for LootLens (read-only, no account, no server)
- **Wealth tracker without OAuth:** read the open stash tab from the screen (already done for borders), add **stack counts**
  (tiny digits in each cell's corner), and sum `count x price` over recognised items. Show it as a panel while the stash is open,
  keep the last value per tab and a session total. Values are *conservative lower bounds* (look-alikes take the cheapest reading,
  unrecognised cells are counted but not priced). The "price threshold" is our existing minimum-value filter.
- **Per-map profit:** Client.txt already tells us the zone and when it changed; the drop log has every value. Track each zone visit:
  duration, value, value/hour; persist to `~/.lootlens/zones.csv`; show the current map on the HUD and a history table in the options window.
- **Price explorer:** a tab in the options window that searches the ~1,860 priced names and lists the biggest 7-day movers, with volume and thin-data warnings.
- **Needs GGG approval (not built):** reading *all* tabs at once, background syncing while you're away, guild stash. That requires
  registering an OAuth application with GGG; if you want that, it's a separate decision (and GGG's approval).

## Status (2026-12-22)
- **Built (new):** currency per hour from what you picked up (HUD "Made", Earnings tab), liquidation value of the open tab in div and chaos with the share that
  sells easily, a market-priced loot filter (Filter tab), and estimates for rare items. See RESEARCH.md, "Similar tools and data sources".
- **Built:** loot per map (HUD + Earnings tab + `zones.csv`), price explorer (Prices tab), thin-data flags, stack counts, the open tab's total
  beside the stash, and the last value per tab (Stash tab + `wealth.json`).
- **Naming:** the per-map figure is loot *seen*, not picked up, so it is an upper bound on profit and is labelled that way.
- **Limits:** stack counts at 1440p only; the digit 8 has not been seen yet, so those stacks count as 1 and the total shows `≥`.
- Method and evidence: RESEARCH.md, "Stack counts" and "Review".

## Labelled for later
- **Floating (on-ground) price badges**: still not perfect (the badge can drift from the label while the camera moves). Parked per your call; the hover label
  is the primary view for now. The follower and smoother are covered by tests, so the remaining work is tuning on real traces.
- Community strategies / trade board: would need hosting.
- Standard-vs-league margin view.

## Known issue to fix last
- **Two tooltips on hover** (changed, unconfirmed in game): LootLens could draw several badges itself (a unique's name and its base line, the hovered and
  the equipped item, a remembered tooltip, or a badge plus a trade card). It now draws one, for the tooltip nearest the cursor.
