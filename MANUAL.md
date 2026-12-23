# LootLens manual

LootLens shows what things are worth while you play Path of Exile 2. It only reads your screen: it never presses a key,
never touches the game's memory, and there is no account.

## Install

1. Download **LootLens-Setup** from the [latest release](https://github.com/dhiaa-a/lootlens/releases/latest) and run it.
   No admin rights are needed.
2. Windows may say *"Windows protected your PC"*, because the installer isn't signed (a certificate costs money).
   Click **More info**, then **Run anyway**. If you'd rather not, you can [build it yourself](README.md#build-it-yourself).
3. LootLens starts and asks one question: may it send its mistakes, so they can be fixed? Either answer is fine.
   [What exactly is sent](PRIVACY.md).

In the game's graphics options choose **Windowed Fullscreen**, and use the game in **English**.

## Play

Start LootLens, then play. Prices show up by themselves.

**Hover an item** in your bag or stash. The price stands on top of its tooltip. A small `~` means that little of it is traded, so the price is rough.

![price on a tooltip](docs/hover.jpg)

**Valuable drops** get a price next to their label. "Valuable" means 5 exalted or more; you can change that in the options.

![prices on drops](docs/drops.jpg)

**Gear** takes a second or two. LootLens works out which modifiers matter, looks for similar items on the trade site, and shows an
estimate with a range. Nothing to tick. If it says *rough guess*, take it as one. (The price in this picture is an example.)

![price of a rare item](docs/gear.jpg)

**Press Ctrl+C** on an item to have it priced from the game's own text, which is more exact than reading the screen.
You can copy several in a row: they wait in line, about three a minute, because the trade site limits searches.

**Open a stash tab** and the line under it shows what the whole tab would sell for. Valuable items get a thin frame.
`Ctrl+Alt+I` lists the most valuable ones.

![value of a stash tab](docs/stash.jpg)

**The line above your experience bar** shows what you made in the last 1 and 2 hours, and what this map dropped.
What you made is worked out from your inventory, so open it now and then.

![the line above the experience bar](docs/line.jpg)

**Every map** is in the options under **Earnings**, with its value and value per hour. That counts what dropped, picked up or not.

![earnings per map](docs/earnings.png)

## Shortcuts

| Keys | What it does |
|---|---|
| `Ctrl+C` | price the item under the cursor exactly |
| `Ctrl+Alt+I` | details: what you made, last drops, the open tab |
| `Ctrl+Alt+U` | show prices in exalted, chaos or divine |
| `Ctrl+Alt+M` | hide cheap items: everything, 1 ex, 10 ex, 50 ex, 1 div ... |
| `Ctrl+Alt+K` | gear prices on or off |
| `Ctrl+Alt+L` | hide or show everything |
| `Ctrl+Alt+O` | options, and **Quit** |

Starting LootLens a second time also opens the options.

## Loot filter from market prices (optional)

Options > **Filter** > *Create LootLens.filter*. It copies the filter you use now and puts price rules in front. Your own filter is
never changed. Then choose *LootLens* in the game under **Options > Game > Item Filter**.

## When something is off

| What you see | What to do |
|---|---|
| Nothing at all | Is the game in front, in Windowed Fullscreen? Press `Ctrl+Alt+L` once, in case it is hidden. |
| "OCR unavailable" | Windows can't read English yet. Settings > Time & language > Language & region > **Add a language** > English (United States). Then restart LootLens. |
| No price on an item | It may not be traded enough. Gear needs the cursor to rest on it for a second. |
| No prices in the market | On purpose: there you already see the prices. |
| "The trade site wants a break" | Too many searches. It carries on by itself. Currency prices keep working. |
| A shortcut does nothing | Another program may use the same keys. The options still open if you start LootLens again. |
| Stack sizes are ignored | They are only read at 2560x1440 for now. At other sizes a stack counts as one. |
| It is missing in OBS or screenshots | On purpose: otherwise LootLens would read its own prices. |

## Is it allowed?

LootLens only looks at the screen, the game's log file and what you copy yourself. It doesn't automate anything.
GGG doesn't approve tools like this one, so nobody can promise you anything, but that is the kind of tool players have used for years.
LootLens is not affiliated with Grinding Gear Games.

## Update and remove

The options show a **Download** button when a new version is out; install it over the old one. To remove LootLens, use Windows
Settings > Apps. It asks whether to delete your history and settings too (they are in `.lootlens` in your user folder).
