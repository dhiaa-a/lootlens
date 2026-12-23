# What LootLens sends

**Nothing about you, and no mistakes unless you say yes.** You are asked once, at the first start. You can change your mind in the
options (`Ctrl+Alt+O` > Settings > *Send mistakes*).

## If you say yes

When LootLens notices that it probably misread an item, it sends:

- what went wrong, for example `"TRANSM UTATION" is 81% Perfect Orb of Transmutation`
- a **small picture of just that label, tooltip or stash cell**, and the text it read inside that picture
- the LootLens version, the league and the size of the game window
- a random number made on your PC, so that you can delete your reports later

It never sends your whole screen, your account or character name, your earnings or your stash value. Because a picture shows what is on that
spot, a name or chat line can only be in it if it was right on top of (or faintly behind) that item at that moment.

At most 40 reports are made per session.

## Where it goes

To a small database that belongs to the developer of LootLens, hosted at Cloudflare. It isn't public, and it is only used to fix
mistakes. Reports are deleted after 180 days. Like every website, Cloudflare sees the internet address a report comes from; LootLens
only uses it to stop floods and doesn't store it. The code that receives the reports is in [`server/`](server/worker.js), and the code that
sends them is in [`rust/src/share.rs`](rust/src/share.rs).

## Delete what you sent

Options > Settings > **Delete what I sent**. It removes everything sent from your PC, at once.

## Other connections, needed to work

- **poe.ninja** for prices and item pictures
- **pathofexile.com** (the trade site), to find items like the one you hover or copy. The search contains the item's stats.
- **github.com**, once a day, to see whether there is a new version

## What stays on your PC

Settings, history and full problem reports (including pictures of the whole screen, to help you check them) are in the folder `.lootlens` in your
user folder. They are never sent. Problem reports can be switched off in the options.
