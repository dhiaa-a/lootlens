# LootLens

**See what your loot is worth while you play Path of Exile 2**, drawn in the game's own style.

![prices on drops](docs/drops.jpg)

### [Download for Windows](https://github.com/dhiaa-a/lootlens/releases/latest) · [Manual](MANUAL.md) · [What it sends](PRIVACY.md)

- **Hover an item** and its price stands on the tooltip: currency, runes, essences, gems, uniques, and an estimate for rare gear.
- **Valuable drops** get a price next to their label.
- **Your stash tab** shows what it would sell for, and one quiet line shows what you made in the last hour or two.
- **A loot filter** that follows market prices, built from the one you use now.
- **Read-only.** No memory reading, no key presses, no packet capture, no account, no admin rights.

Free, with all the code here. Prices come from [poe.ninja](https://poe.ninja) and the official trade site.
Works best at 2560x1440 with the game in English; Windows 10 or 11.

## Build it yourself

You need [Rust](https://rustup.rs) and the Visual Studio C++ build tools.

```powershell
git clone https://github.com/dhiaa-a/lootlens
cd lootlens
.\run.ps1
```

`cd rust; cargo test --release` runs the tests. How everything works is in [docs/DETAILS.md](docs/DETAILS.md).

| Folder | |
|---|---|
| `rust/` | the app |
| `installer/` | the Windows installer; releases are built from it by [GitHub Actions](.github/workflows/build.yml) |
| `server/` | the inbox for the mistakes players agree to send |
| `docs/` | how it works, research and decisions |
| `lootlens/`, `tools/`, `tests/` | the first version in Python, kept for reference, and test tools |

Not affiliated with or endorsed by Grinding Gear Games. Path of Exile is a trademark of Grinding Gear Games.
