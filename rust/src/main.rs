//! LootLens - PoE2 dropped-loot price overlay (Rust build).
//!
//!   lootlens                 run the overlay against Path of Exile 2
//!   lootlens --scan IMAGE    run OCR + pricing once on a screenshot and print the result
//!
//! Test switches (never written to config.json):
//!   --window-title T   attach to a window with this title instead of the game
//!   --no-focus         don't require the game window to be focused
//!   --no-exclude       let screenshots/OBS see the overlay

#![cfg_attr(feature = "windowed", windows_subsystem = "windows")]

mod actions;
mod capture;
mod clientlog;
mod config;
mod digits;
mod earnings;
mod edges;
mod draw;
mod engine;
mod filter;
mod follower;
mod matcher;
mod ncc;
mod ocr;
mod options;
mod overlay;
mod pipeline;
mod prices;
mod problems;
mod recorder;
mod share;
mod shared;
mod smart;
mod smooth;
mod stash;
mod style;
mod tracker;
mod tooltip;
mod trade;
mod util;
mod valuation;
mod wealth;
mod uniques;
mod win;
mod zones;

use anyhow::Result;
use std::sync::Arc;

use config::Config;
use matcher::ItemMatcher;
use ocr::WindowsOcr;
use pipeline::Pipeline;
use prices::PriceBook;
use shared::Shared;

fn scan_image(path: &str, cfg: &Config) -> Result<()> {
    WindowsOcr::init_thread();
    let prices = PriceBook::new(util::app_dir().join("cache"), &cfg.league);
    prices.refresh(cfg.price_refresh_minutes as f64 * 60.0, false);
    let (bgra, w, h) = pipeline::load_bgra(path)?;
    let pipe = Pipeline::new(WindowsOcr::new()?, ItemMatcher::new(&prices.names(), cfg.min_match_score), cfg.masks.clone());
    let fr = pipe.process(&bgra, w, h);
    println!("{} OCR lines in {:.0} ms; league {}; 1 div = {} ex", fr.lines.len(), fr.ocr_ms, prices.league(), prices.rates().exalted);
    if std::env::args().any(|a| a == "--lines") {
        for l in &fr.lines {
            println!("  LINE @({:>4},{:>4}) {:>4}x{:<3} {:?}", l.x, l.y, l.w, l.h, l.text);
        }
    }
    if let Ok(data) = trade::load_trade_data(trade::TradeClient::new(&cfg.lookup_contact).agent()) {
        for t in tooltip::analyze_all(&fr.lines, &bgra, w, h, &data) {
            println!("  TOOLTIP {} ({:?}), {} modifier lines not understood", t.title(), t.rarity, t.unmatched_mods);
            if let Some(mut g) = t.gear.clone().filter(|g| g.rarity == "Unique") {
                if uniques::identify(&mut g, &prices) {
                    println!("    {} = {}", uniques::title(&g), g.key());
                    for r in &g.rolls {
                        println!("    roll {:?} of {}..{}  {}", r.value, r.lo, r.hi, r.text);
                    }
                    println!("    search {}", uniques::body(&g, &uniques::keys(&g, &data), uniques::keys(&g, &data).len()));
                }
            } else if let Some(g) = &t.gear {
                println!("    {g:?}");
                for k in smart::keys(g, &data) {
                    println!("    compares {}{}", k.label, if k.must { " (required)" } else { "" });
                }
            }
        }
    }
    for d in &fr.dets {
        let val = valuation::value_label(&prices, &d.name, d.qty, d.style)
            .and_then(|p| p.value_ex)
            .map(|v| prices.format_ex(v, "exalted"))
            .unwrap_or_else(|| "-".into());
        println!("  [{:?}/{:?}] {:>5} x {:<30} score {:5.1} {:>10}  @({},{})  ocr={:?}",
                 d.kind, d.style, d.qty, d.name, d.score, val, d.line.x, d.line.y, d.line.text);
    }
    Ok(())
}

/// `--preview IMAGE OUT [--details]`: draw the overlay onto a saved screenshot as it would have looked in the game.
/// The cursor comes from the recording's own notes; a gear price is a made-up one.
fn preview_cli(path: &str, out: &str, cfg: Config) -> Result<()> {
    WindowsOcr::init_thread();
    let prices = Arc::new(PriceBook::new(util::app_dir().join("cache"), &cfg.league));
    prices.refresh(cfg.price_refresh_minutes as f64 * 60.0, false);
    let (data, w, h) = pipeline::load_bgra(path)?;
    let frame = shared::FullFrame { data, w, h };
    let bgra = &frame.data;
    let pipe = Pipeline::new(WindowsOcr::new()?, ItemMatcher::new(&prices.names(), cfg.min_match_score), cfg.masks.clone());
    let fr = pipe.process(bgra, w, h);
    let notes: serde_json::Value = std::fs::read(std::path::Path::new(path).with_extension("json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let cursor = (notes["cursor"][0].as_f64().unwrap_or(0.0), notes["cursor"][1].as_f64().unwrap_or(0.0));
    let shown = |id: u64, l: &ocr::OcrLine, hover: bool, mut pay: valuation::Payload| {
        pay.hover = hover;
        pay.reach = engine::box_around(&frame, l, hover);
        follower::ShownItem { id, x: l.x as f64, y: l.y as f64, w: l.w as f64, h: l.h as f64, hover, payload: Some(Arc::new(pay)) }
    };
    let mut items = vec![];
    let mut hovered: Vec<(f64, follower::ShownItem)> = vec![];
    for (i, d) in fr.dets.iter().enumerate() {
        let Some(pay) = valuation::value_label(&prices, &d.name, d.qty, d.style) else { continue };
        let it = shown(i as u64, &d.line, d.kind == matcher::Kind::Hover, pay);
        if it.hover {
            let gap = |a: f64, len: f64, c: f64| (a - c).max(c - a - len).max(0.0);
            hovered.push((gap(it.x, it.w, cursor.0).hypot(gap(it.y, it.h, cursor.1)), it));
        } else {
            items.push(it);
        }
    }
    let tips = trade::load_trade_data(trade::TradeClient::new("").agent()).map(|data| tooltip::analyze_all(&fr.lines, bgra, w, h, &data)).unwrap_or_default();
    if let Some(t) = tooltip::nearest(tips, (cursor.0 as f32, cursor.1 as f32)) {
        let smart = smart::Estimate { confidence: smart::Confidence::Medium, matched: 4, of: 5, sellers: 9, at_least: false,
            keys: ["life 139", "elemental resistance 83", "strength 42", "armour 1030"].map(String::from).to_vec() };
        let card = trade::LookupCard { state: trade::LookupState::Ready, low_ex: 24.0, avg_ex: 42.0, high_ex: 90.0, total: 23, sampled: 10, smart: Some(smart), ..Default::default() };
        items.push(shown(u64::MAX, &t.header, true, valuation::Payload::lookup(card)));
    } else {
        hovered.sort_by(|a, b| a.0.total_cmp(&b.0));
        items.extend(hovered.into_iter().next().map(|h| h.1));
    }
    let scan = engine::build_icon_lib(&prices).map(|lib| stash::scan_frame(bgra, w, h, &lib, true, &|n| prices.exalted_value(n, 1)));
    let (tx, _rx) = crossbeam_channel::unbounded();
    let sh = Shared::new(cfg, prices, tx, true);
    if std::env::var_os("LOOTLENS_SEED_ZONES").is_some() {
        for (name, qty, ago) in [("Vaal Orb", 2, 140.0), ("Chaos Orb", 1, 70.0)] {
            sh.hud.lock().session.add(tracker::DropEvent { name: name.into(), qty, value_ex: sh.prices.exalted_value(name, qty), at: util::unix_now() - ago });
        }
    }
    for p in items.iter().filter(|i| !i.hover).filter_map(|i| i.payload.as_ref()).filter(|p| p.value_ex.is_some()) {
        sh.hud.lock().session.add(tracker::DropEvent { name: p.label.clone(), qty: p.qty, value_ex: p.value_ex, at: util::unix_now() });
    }
    overlay::render_preview(&sh, bgra, w, h, &items, scan.as_ref(), std::env::args().any(|a| a == "--details"), std::path::Path::new(out));
    println!("{out}: {} items, {}", items.len(), if fr.market { "market open (nothing is shown in the game)" } else { "ok" });
    Ok(())
}

/// `--problems IMAGE...`: what the problem reports would flag in saved frames.
fn problems_cli(files: &[String], cfg: &Config) -> Result<()> {
    WindowsOcr::init_thread();
    let prices = PriceBook::new(util::app_dir().join("cache"), &cfg.league);
    prices.refresh(cfg.price_refresh_minutes as f64 * 60.0, false);
    let data = trade::load_trade_data(trade::TradeClient::new("").agent()).ok();
    let pipe = Pipeline::new(WindowsOcr::new()?, ItemMatcher::new(&prices.names(), cfg.min_match_score), cfg.masks.clone());
    let mut judge = problems::Judge::default();
    for f in files {
        let (bgra, w, h) = pipeline::load_bgra(f)?;
        let fr = pipe.process(&bgra, w, h);
        let frame = shared::FullFrame { data: bgra, w, h };
        let t = std::time::Instant::now();
        let mut signs = if fr.market { vec![] } else { judge.in_frame(&frame, &fr, &pipe.matcher, &|s| data.as_ref().and_then(|d| d.find_base(s))) };
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        signs.extend(problems::unpriced_tooltip(&fr.lines).filter(|_| !fr.market));
        for s in signs {
            println!("{} ({ms:.0} ms) {}: {}", std::path::Path::new(f).file_name().unwrap_or_default().to_string_lossy(), s.kind, s.what);
        }
    }
    Ok(())
}

/// `--cutouts DIR IMAGE...`: write the pictures that would be sent for saved problem reports, to check that they show nothing else.
fn cutouts_cli(out: &std::path::Path, files: &[String]) -> Result<()> {
    std::fs::create_dir_all(out)?;
    let data = trade::load_trade_data(trade::TradeClient::new("").agent())?;
    for f in files {
        let path = std::path::Path::new(f);
        let info: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path.with_extension("json"))?)?;
        let int = |v: &serde_json::Value| v.as_f64().unwrap_or(0.0) as i32;
        let lines: Vec<ocr::OcrLine> = info["lines"].as_array().into_iter().flatten().map(|l| ocr::OcrLine::new(l[4].as_str().unwrap_or(""), int(&l[0]), int(&l[1]), int(&l[2]), int(&l[3]))).collect();
        let (bgra, w, h) = pipeline::load_bgra(f)?;
        let cursor = (int(&info["cursor"][0]) as f32, int(&info["cursor"][1]) as f32);
        let title = tooltip::nearest(tooltip::analyze_all(&lines, &bgra, w, h, &data), cursor).map(|t| (t.header.x, t.header.y, t.header.w, t.header.h));
        let frame = shared::FullFrame { data: bgra, w, h };
        for (i, p) in info["problems"].as_array().into_iter().flatten().enumerate() {
            let kind = ["copy", "late-stack", "stack-size", "flicker", "pile", "near-miss", "no-price", "unread-mods", "stash"].into_iter().find(|k| p["kind"] == *k).unwrap_or("");
            let rect = p["rect"].as_array().map(|r| (int(&r[0]), int(&r[1]), int(&r[2]), int(&r[3])));
            let s = problems::Suspicion::new(kind, p["what"].as_str().unwrap_or("").into(), rect, 0.0);
            let spot = share::cutout(&frame, &s, &lines, title);
            let pic = spot.and_then(|r| share::picture(&frame, r));
            println!("{} {kind}: {spot:?} {} bytes, {}", path.file_name().unwrap_or_default().to_string_lossy(), pic.as_ref().map_or(0, Vec::len), s.what);
            if let Some(b) = pic {
                std::fs::write(out.join(format!("{}-{}-{i}.{}", path.parent().and_then(|p| p.file_name()).unwrap_or_default().to_string_lossy(), path.file_stem().unwrap_or_default().to_string_lossy(), if b[0] == 0x89 { "png" } else { "jpg" })), b)?;
            }
        }
    }
    Ok(())
}

/// `--stash-scan IMAGE`: recognise the stash/inventory items of a screenshot and print the result.
fn stash_scan_cli(path: &str, cfg: &Config) -> Result<()> {
    let prices = Arc::new(PriceBook::new(util::app_dir().join("cache"), &cfg.league));
    prices.refresh(cfg.price_refresh_minutes as f64 * 60.0, false);
    let lib = engine::build_icon_lib(&prices).ok_or_else(|| anyhow::anyhow!("no icon library"))?;
    let (bgra, w, h) = pipeline::load_bgra(path)?;
    let t = std::time::Instant::now();
    let [stash, inv] = stash::layout(w, h);
    println!("grid scores: stash {:.1}, inventory {:.1} (open if >= {})", stash::grid_score(&bgra, w, h, &stash),
             stash::grid_score(&bgra, w, h, &inv), stash::GRID_OPEN);
    let scan = stash::scan_frame(&bgra, w, h, &lib, true, &|n| prices.exalted_value(n, 1));
    println!("{} recognised cells in {:.0} ms", scan.marks.len(), t.elapsed().as_secs_f64() * 1000.0);
    for (name, sum) in ["stash", "inventory"].iter().zip(&scan.panels) {
        if let Some(s) = sum {
            println!("{name}: {} priced, {} cells not priced ({} unidentified stacks), {} unreadable counts -> {}{} (up to {})", s.priced, s.unpriced, s.unidentified, s.unreadable,
                     if s.lower_bound() { ">= " } else { "" }, prices.format_ex(s.total_ex, "divine"), prices.format_ex(s.max_ex, "divine"));
        }
    }
    if std::env::args().any(|a| a == "--unpriced") {
        // why are the stacks we could not price unknown? show the closest library icons
        for (pi, g) in stash::layout(w, h).iter().enumerate() {
            if scan.panels[pi].is_none() { continue; }
            for r in 0..g.rows {
                for c in 0..g.cols {
                    let (x, y) = (g.x + c as f32 * g.cell, g.y + r as f32 * g.cell);
                    if scan.marks.iter().any(|m| m.panel == pi && m.row == r && m.col == c) { continue; }
                    let Some(desc) = stash::describe_cell(&bgra, w, h, x, y, g.cell) else { continue };
                    let count = digits::read_count(&bgra, w, h, x, y, g.cell);
                    if count == digits::Count::Single { continue; }
                    let best: Vec<String> = lib.top(&desc, count.digits(), 3).iter().map(|(n, s)| format!("{n} {s:.2} [{}]", prices.exalted_value(n, 1).map_or("no price".to_string(), |v| prices.format_ex(v, "exalted")))).collect();
                    println!("  UNPRICED [{}] r{r} c{c} {count:?}: {}", if pi == 0 { "S" } else { "I" }, best.join(" | "));
                }
            }
        }
    }
    if let Some(i) = std::env::args().position(|a| a == "--preview") {
        // draw the borders and the value panel over the screenshot, as the overlay does
        let out = std::env::args().nth(i + 1).unwrap_or_else(|| "stash-preview.png".into());
        let (tx, _rx) = crossbeam_channel::unbounded();
        let sh = Shared::new(cfg.clone(), prices.clone(), tx, true);
        {
            // pretend the tab was seen before, so the "since your last visit" line has something to show
            let mut wl = sh.wealth.lock();
            if let Some(sum) = &scan.panels[0] {
                let marks: Vec<&stash::CellMark> = scan.marks.iter().filter(|m| m.panel == 0).collect();
                wl.observe_stash(sum, &marks, 1000.0);
                let mut older = sum.clone();
                older.total_ex *= 0.8;
                wl.observe_stash(&older, &marks, 100000.0);
                wl.observe_stash(sum, &marks, 200000.0);
            }
            if let Some(sum) = &scan.panels[1] {
                wl.observe_inventory(sum, 200000.0);
            }
        }
        overlay::render_preview(&sh, &bgra, w, h, &[], Some(&scan), false, std::path::Path::new(&out));
        println!("preview written to {out}");
    }
    let mut marks = scan.marks;
    marks.sort_by(|a, b| b.value_ex.partial_cmp(&a.value_ex).unwrap());
    for m in &marks {
        let qty = match m.count {
            digits::Count::Value(n) => format!("{n}x"),
            digits::Count::Unreadable => "?x".into(),
            digits::Count::Single => String::new(),
        };
        println!("  [{}] r{:<2} c{:<2} score {:.2} ties {:2}  {:>9} (max {:>9}) = {qty:>4} @ {:>8}  {}", if m.panel == 0 { "S" } else { "I" }, m.row, m.col, m.score,
                 m.ties, prices.format_ex(m.value_ex, "exalted"), prices.format_ex(m.max_ex, "exalted"), prices.format_ex(m.unit_ex, "exalted"), m.name);
    }
    Ok(())
}

/// `--lookup BASE RARITY ILVL_MIN ILVL_MAX`: run one real trade-site lookup and print the card.
fn lookup_cli(args: &[String], cfg: &Config) -> Result<()> {
    let prices = PriceBook::new(util::app_dir().join("cache"), &cfg.league);
    prices.refresh(cfg.price_refresh_minutes as f64 * 60.0, false);
    let client = trade::TradeClient::new(&cfg.lookup_contact);
    let rarity = if args.get(1).is_some_and(|r| r == "magic") { "magic" } else { "normal" };
    let q = trade::LookupQuery {
        base: args[0].clone(), rarity,
        ilvl_min: args.get(2).and_then(|v| v.parse().ok()), ilvl_max: args.get(3).and_then(|v| v.parse().ok()), stats: vec![],
    };
    let rates = prices.rates();
    let to_ex = |a: f64, c: &str| prices.currency_divine(c).map(|d| a * d * rates.exalted);
    let card = client.lookup(&prices.league(), &q, q.base.clone(), &to_ex)?;
    let f = |ex: f64| prices.format_ex(ex, "exalted");
    println!("{:?}: {} listings, cheapest {} sampled", card.state, card.total, card.sampled);
    println!("low {}  avg {}  high {}", f(card.low_ex), f(card.avg_ex), f(card.high_ex));
    for c in &card.caution {
        println!("caution: {c}");
    }
    Ok(())
}

/// `--price-item FILE`: estimate the item whose Ctrl+C text is in FILE.
/// `--smart-eval CLASS[,CLASS]`: take real listings at several price levels, hide each one from the search,
/// and compare the estimate with what its seller asks.
fn smart_cli(cfg: &Config, file: Option<&str>, classes: Option<&str>) -> Result<()> {
    let prices = PriceBook::new(util::app_dir().join("cache"), &cfg.league);
    prices.refresh(cfg.price_refresh_minutes as f64 * 60.0, false);
    let client = trade::TradeClient::new(&cfg.lookup_contact).patient();
    let data = trade::load_trade_data(client.agent())?;
    let (rates, league) = (prices.rates(), prices.league());
    let to_ex = |a: f64, c: &str| prices.currency_divine(c).map(|d| a * d * rates.exalted);
    let f = |ex: f64| prices.format_ex(ex, "exalted");
    if let Some(p) = file {
        let mut g = smart::parse_gear(&std::fs::read_to_string(p)?).ok_or_else(|| anyhow::anyhow!("not a piece of gear"))?;
        if g.rarity == "Unique" {
            anyhow::ensure!(uniques::identify(&mut g, &prices), "unknown or unidentified unique");
            println!("{:#?}", client.unique(&league, &g, &data, g.title(), &to_ex)?);
            return Ok(());
        }
        println!("{:#?}", client.smart(&league, &g, &data, g.name.clone(), "", &to_ex)?);
    }
    for class in classes.into_iter().flat_map(|c| c.split(',')) {
        let cat = smart::category(class).ok_or_else(|| anyhow::anyhow!("unknown item class {class}"))?;
        for (amount, cur) in [(5.0, "exalted"), (1.0, "divine"), (10.0, "divine")] {
            let mut seed = smart::body(cat, false, &[], 0, 1.0);
            seed["query"]["filters"]["trade_filters"] = serde_json::json!({"filters": {"price": {"option": cur, "min": amount}}});
            let rows = client.raw(&league, &seed)?;
            for r in rows.iter().step_by(4).take(2) {
                let g = smart::gear_from_listing(class, &r["item"]);
                let p = &r["listing"]["price"];
                let Some(asked) = to_ex(p["amount"].as_f64().unwrap_or(0.0), p["currency"].as_str().unwrap_or("")) else { continue };
                let c = client.smart(&league, &g, &data, g.base.clone(), r["id"].as_str().unwrap_or(""), &to_ex)?;
                let (conf, of) = c.smart.as_ref().map_or((String::new(), String::new()), |s| (format!("{:?}", s.confidence), format!("{}/{}", s.matched, s.of)));
                println!("EVAL {class}|{}|asked {}|estimate {}|{:.2}|low {} high {}|{of} {conf}|{} listed|{:?}|{:?}|mods {:?}", g.base, f(asked), f(c.avg_ex), c.avg_ex / asked,
                    f(c.low_ex), f(c.high_ex), c.total, c.state, c.smart.map(|s| s.keys).unwrap_or_default(), g.mods);
            }
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    util::init_logging();
    win::set_dpi_aware();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |n: &str| args.iter().any(|a| a == n);
    let value = |n: &str| args.iter().position(|a| a == n).and_then(|i| args.get(i + 1)).cloned();

    if flag("--version") {
        println!("LootLens {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let mut cfg = Config::load();
    if let Some(i) = args.iter().position(|a| a == "--scan") {
        return scan_image(args.get(i + 1).map(String::as_str).unwrap_or("frame.png"), &cfg);
    }
    if let Some(i) = args.iter().position(|a| a == "--preview").filter(|i| args.len() > i + 2) {
        return preview_cli(&args[i + 1], &args[i + 2], cfg);
    }
    if let Some(i) = args.iter().position(|a| a == "--problems") {
        return problems_cli(&args[i + 1..], &cfg);
    }
    if let Some(i) = args.iter().position(|a| a == "--cutouts").filter(|i| args.len() > i + 2) {
        return cutouts_cli(std::path::Path::new(&args[i + 1]), &args[i + 2..]);
    }
    if let Some(i) = args.iter().position(|a| a == "--stash-scan") {
        return stash_scan_cli(args.get(i + 1).map(String::as_str).unwrap_or("frame.png"), &cfg);
    }
    if flag("--price-item") || flag("--smart-eval") {
        return smart_cli(&cfg, value("--price-item").as_deref(), value("--smart-eval").as_deref());
    }
    if let Some(i) = args.iter().position(|a| a == "--filter-preview") {
        // build the price filter into any file, without touching the game's folder
        let prices = PriceBook::new(util::app_dir().join("cache"), &cfg.league);
        prices.refresh(cfg.price_refresh_minutes as f64 * 60.0, false);
        let dir = filter::game_dir().ok_or_else(|| anyhow::anyhow!("PoE2 settings folder not found"))?;
        let base = filter::base_name(&dir, &cfg.filter_base).ok_or_else(|| anyhow::anyhow!("no filter selected in the game"))?;
        let min_ex = config::to_exalted(cfg.filter_min_value, &cfg.filter_min_unit, &prices.rates());
        let out = args.get(i + 1).map(String::as_str).unwrap_or("LootLens.filter");
        let rep = filter::write(&dir, std::path::Path::new(out), &base, &prices, cfg.highlight_ex, min_ex)?;
        println!("{rep:#?}");
        return Ok(());
    }
    if let Some(i) = args.iter().position(|a| a == "--render-samples") {
        let prices = Arc::new(PriceBook::new(util::app_dir().join("cache"), &cfg.league));
        prices.refresh(cfg.price_refresh_minutes as f64 * 60.0, false);
        let (tx, _rx) = crossbeam_channel::unbounded();
        let sh = Shared::new(cfg, prices, tx, true);
        overlay::render_samples(&sh, std::path::Path::new(args.get(i + 1).map(String::as_str).unwrap_or("samples.png")));
        return Ok(());
    }
    if let Some(i) = args.iter().position(|a| a == "--lookup") {
        return lookup_cli(&args[i + 1..], &cfg);
    }
    let mut test_mode = false;
    if let Some(t) = value("--window-title") {
        cfg.window_title = t;
        cfg.masks.clear(); // a fake window has no HUD to ignore
        cfg.alert_sound = false;
        test_mode = true;
    }
    if flag("--no-focus") {
        cfg.require_focus = false;
        test_mode = true;
    }
    if flag("--no-exclude") {
        cfg.exclude_from_capture = false;
        test_mode = true;
    }

    // for trying out what is sent, against a test inbox
    if test_mode && std::env::var_os("LOOTLENS_INBOX").is_some() {
        (cfg.share_reports, cfg.share_id) = (Some(true), "0".repeat(32));
    }
    let show = Arc::new(std::sync::OnceLock::<Arc<Shared>>::new());
    let running = show.clone();
    if !test_mode && !win::first_copy(move || if let Some(sh) = running.get() { sh.options_req.store(true, std::sync::atomic::Ordering::Release) }) {
        log::info!("already running: its options are open now");
        return Ok(());
    }

    let prices = Arc::new(PriceBook::new(util::app_dir().join("cache"), &cfg.league));
    if !prices.refresh(cfg.price_refresh_minutes as f64 * 60.0, false) {
        log::error!("could not load prices from poe.ninja and no cache exists");
    }
    log::info!("prices: {}, {} items, 1 div = {} ex", prices.league(), prices.len(), prices.rates().exalted);

    let (lookup_tx, lookup_rx) = crossbeam_channel::unbounded();
    let sh = Shared::new(cfg, prices, lookup_tx, test_mode);
    let _ = show.set(sh.clone());
    {
        let s = sh.clone();
        std::thread::Builder::new().name("lookup".into()).spawn(move || trade::lookup_worker(s, lookup_rx))?;
    }
    let (tx, rx) = crossbeam_channel::unbounded();
    win::spawn_hotkeys(tx);
    {
        let (s, rx) = (sh.clone(), rx);
        std::thread::Builder::new().name("actions".into()).spawn(move || actions::actions_thread(s, rx))?;
    }
    for (name, f) in [("capture", engine::capture_thread as fn(Arc<Shared>)), ("scanner", engine::scanner_thread),
                      ("overlay", overlay::overlay_thread), ("prices", engine::refresh_thread), ("icons", engine::icons_thread)] {
        let s = sh.clone();
        std::thread::Builder::new().name(name.into()).spawn(move || f(s))?;
    }

    // The main thread hosts the options UI (egui needs the main thread).
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("LootLens host")
            .with_icon(options::ICON.clone()) // eframe puts this one on the first window that is clicked
            .with_decorations(false)
            .with_taskbar(false)
            .with_active(false)
            .with_inner_size([2.0, 2.0])
            .with_position([-32000.0, -32000.0]),
        ..Default::default()
    };
    let shared = sh.clone();
    let res = eframe::run_native("LootLens", options, Box::new(move |_cc| Ok(Box::new(options::OptionsHost::new(shared)))));
    sh.stop.store(true, std::sync::atomic::Ordering::Release);
    res.map_err(|e| anyhow::anyhow!("{e}"))
}
