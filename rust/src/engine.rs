//! Worker threads.
//!
//! * `capture_thread`: owns the DXGI duplicator; wakes once per presented game
//!   frame, feeds the follower, and serves full-frame requests from the scanner.
//! * `scanner_thread`: ~4x/s OCR of a full frame, matching, pricing, drop tracking.
//! * `refresh_thread`: hourly price refresh.

use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::problems::Suspicion;
use crate::capture::{Acquired, Duplicator};
use crate::clientlog::{ClientLogTail, find_client_log, parse_item_text};
use crate::follower::{FollowItem, Source, make_template};
use crate::matcher::{Detection, ItemMatcher, Kind};
use crate::ncc::Gray;
use crate::ocr::WindowsOcr;
use crate::pipeline::Pipeline;
use crate::prices::PKind;
use crate::prices::PriceBook;
use crate::shared::{FullFrame, GameWin, Marks, Shared};
use crate::stash::IconLib;
use crate::tracker::{DropEvent, DropTracker};
use crate::util::{app_dir, now_s, unix_now};
use crate::trade::{LOOKUP_ID, Lookup, LookupCard, LookupEntry, LookupReq, LookupState, is_fresh};
use crate::valuation::{PayKind, Payload, value_label};
use crate::win;

struct DupSource<'a> {
    dup: &'a mut Duplicator,
    ox: i32, // client origin inside the duplicated output
    oy: i32,
}

impl Source for DupSource<'_> {
    fn read(&mut self, x: i32, y: i32, w: i32, h: i32) -> Option<(Vec<u8>, i32, i32, i32, i32)> {
        let r = self.dup.read(self.ox + x, self.oy + y, w, h)?;
        Some((r.data, r.x - self.ox, r.y - self.oy, r.w, r.h))
    }
}

pub fn capture_thread(sh: Arc<Shared>) {
    let mut dup: Option<Duplicator> = None;
    let mut warned = false;
    let mut last_rect: Option<crate::win::Rect4> = None;
    while !sh.stopping() {
        let game = *sh.game.read();
        let (Some(rect), true) = (game.rect, game.active) else {
            if dup.is_some() || !sh.follow.lock().items.is_empty() {
                sh.follow.lock().clear();
                *sh.frame.lock() = Arc::new(Default::default());
            }
            std::thread::sleep(Duration::from_millis(40));
            continue;
        };
        if last_rect != Some(rect) {
            log::info!("game rect {:?} (hwnd {:?})", rect, game.hwnd);
            last_rect = Some(rect);
        }
        let (cx, cy) = (rect.0 + rect.2 / 2, rect.1 + rect.3 / 2);
        if dup.as_ref().is_none_or(|d| cx < d.desktop.left || cx >= d.desktop.right || cy < d.desktop.top || cy >= d.desktop.bottom) {
            match Duplicator::new(cx, cy) {
                Ok(d) => {
                    log::info!("DXGI duplication started on output {}x{}", d.width, d.height);
                    dup = Some(d);
                    warned = false;
                }
                Err(e) => {
                    if !warned {
                        log::warn!("cannot duplicate the game's output: {e}");
                        warned = true;
                    }
                    std::thread::sleep(Duration::from_millis(500));
                    continue;
                }
            }
        }
        let d = dup.as_mut().unwrap();
        let (frame_t, new) = match d.acquire(20) {
            Ok(Acquired::New(t)) => (t, true),
            Ok(Acquired::Timeout) => (now_s(), false),
            Err(e) => {
                log::info!("duplication lost ({e}); recreating");
                dup = None;
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
        };
        let (ox, oy) = (rect.0 - d.desktop.left, rect.1 - d.desktop.top);
        if sh.full_req.swap(false, Ordering::AcqRel) {
            if let Some(r) = d.read(ox, oy, rect.2, rect.3) {
                *sh.full_frame.lock() = Some(FullFrame { data: r.data, w: r.w, h: r.h });
            }
        }
        let fr = {
            let mut core = sh.follow.lock();
            core.tick(&mut DupSource { dup: d, ox, oy }, (rect.2, rect.3), frame_t, new)
        };
        *sh.frame.lock() = Arc::new(fr);
    }
}

pub fn refresh_thread(sh: Arc<Shared>) {
    let look_for_update = || {
        if let Some(v) = (!sh.test_mode).then(crate::share::newer_version).flatten() {
            log::info!("version {v} is available");
            let mut h = sh.hud.lock();
            h.toast(format!("LootLens {v} is out: download it from the options (Ctrl+Alt+O)"));
            h.newer = Some(v);
        }
    };
    look_for_update();
    let mut day = 0u64;
    let mut waited = 0u64;
    let sync_filter = || {
        if sh.cfg.read().filter_auto && !sh.test_mode {
            match crate::filter::update(&sh, false) {
                Ok(r) if r.changed => sh.hud.lock().toast("Loot filter updated: reload it in Options > Game"),
                Ok(_) => {}
                Err(e) => log::info!("filter not updated: {e}"),
            }
        }
    };
    sync_filter();
    while !sh.stopping() {
        std::thread::sleep(Duration::from_secs(1));
        waited += 1;
        day += 1;
        if day % 86_400 == 0 {
            look_for_update();
        }
        let every = sh.cfg.read().price_refresh_minutes.max(5) * 60;
        if waited >= every {
            waited = 0;
            sh.prices.refresh(every as f64, true);
            sync_filter();
        }
    }
}

fn local_stamp() -> String {
    use windows::Win32::System::SystemInformation::GetLocalTime;
    let t = unsafe { GetLocalTime() };
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

fn local_iso() -> String {
    let s = local_stamp();
    format!("{}-{}-{} {}:{}:{}", &s[0..4], &s[4..6], &s[6..8], &s[9..11], &s[11..13], &s[13..15])
}

fn save_snapshot(f: &FullFrame, fr: &crate::pipeline::FrameResult) {
    let dir = app_dir().join("snapshots");
    let _ = std::fs::create_dir_all(&dir);
    let stem = dir.join(format!("frame-{}", local_stamp()));
    let mut rgb = Vec::with_capacity((f.w * f.h * 3) as usize);
    for px in f.data.chunks_exact(4) {
        rgb.extend_from_slice(&[px[2], px[1], px[0]]);
    }
    if let Some(img) = image::RgbImage::from_raw(f.w as u32, f.h as u32, rgb) {
        let _ = img.save(stem.with_extension("png"));
    }
    let json = serde_json::json!({
        "ocr_ms": fr.ocr_ms,
        "lines": fr.lines.iter().map(|l| serde_json::json!({"text": l.text, "x": l.x, "y": l.y, "w": l.w, "h": l.h})).collect::<Vec<_>>(),
        "detections": fr.dets.iter().map(|d| serde_json::json!({"name": d.name, "qty": d.qty, "score": d.score, "kind": format!("{:?}", d.kind), "text": d.line.text})).collect::<Vec<_>>(),
    });
    let _ = std::fs::write(stem.with_extension("json"), serde_json::to_string_pretty(&json).unwrap_or_default());
    log::info!("snapshot saved: {}", stem.with_extension("png").display());
}

pub fn scanner_thread(sh: Arc<Shared>) {
    WindowsOcr::init_thread();
    let ocr = match WindowsOcr::new() {
        Ok(o) => o,
        Err(e) => {
            log::error!("OCR unavailable: {e}");
            sh.hud.lock().status = format!("OCR unavailable: {e}");
            return;
        }
    };
    let cfg0 = sh.cfg.read().clone();
    let mut pipe = Pipeline::new(ocr, ItemMatcher::new(&[], cfg0.min_match_score), cfg0.masks.clone());
    let mut tracker = DropTracker::new(1440.0);
    let log_path = find_client_log(&cfg0.client_log);
    let mut client_log = log_path.clone().map(ClientLogTail::new);
    log::info!("Client.txt: {}", log_path.map_or("not found (zone tracking off)".into(), |p| p.display().to_string()));
    let mut prices_version = -1.0;
    let mut hwnd: Option<isize> = None;
    let mut clip_seq = win::clipboard_seq();
    let mut scan_n = 0u64;
    let mut market_seen: Option<Instant> = None;
    let mut was_covered: Vec<win::Rect4> = vec![];
    let mut recorder = crate::recorder::Recorder::from_args();
    // test runs only report where they are told to
    let report_root = if sh.test_mode { std::env::var_os("LOOTLENS_REPORTS").map(Into::into) } else { Some(crate::problems::Reporter::default_root()) };
    let mut reporter = report_root.map(|root| crate::problems::Reporter::new(root, local_stamp()));
    let mut judge = crate::problems::Judge::default();
    let outbox = crate::share::Outbox::new(sh.clone());
    let mut copied: Option<Copied> = None; // Ctrl+C text still to be compared with the screen
    let mut hover: Option<(String, Instant, bool)> = None; // tooltip key, since when, lookup requested
    let csv_path = app_dir().join("drops.csv");
    let csv_new = !csv_path.exists();
    // test runs (fake window, screenshots) must not write into the real drop log
    let mut csv = if sh.test_mode { None } else { std::fs::OpenOptions::new().create(true).append(true).open(&csv_path).ok() };
    if csv_new {
        if let Some(f) = csv.as_mut() {
            let _ = writeln!(f, "time,league,item,qty,value_ex,value_div");
        }
    }

    while !sh.stopping() {
        let t_start = Instant::now();
        let cfg = sh.cfg.read().clone();

        // --- game window -----------------------------------------------------------------
        if hwnd.is_none_or(|h| !win::is_window(h)) {
            hwnd = win::find_window(&cfg.window_title);
        }
        let rect = hwnd.and_then(win::client_rect_screen).and_then(win::clamp_to_desktop);
        let fg = win::foreground();
        let own = sh.own_hwnds.lock().clone();
        let ours = own.contains(&fg) || win::title_of(fg).starts_with("LootLens"); // overlay or options window
        let active = rect.is_some() && (!cfg.require_focus || Some(fg) == hwnd || ours);
        *sh.game.write() = GameWin { hwnd, rect, active };

        // --- zone changes, reset, price updates ------------------------------------------
        if let Some(cl) = client_log.as_mut() {
            for z in cl.poll() {
                log::info!("entered zone: {z}");
                tracker.zone_changed();
                sh.earnings.lock().entered();
                sh.zones.lock().enter(&z, unix_now());
            }
            // app started mid-zone: open the visit once the game is really there
            if let (true, Some(z)) = (active, &cl.zone) {
                let mut zones = sh.zones.lock();
                if zones.live(unix_now()).is_none() {
                    zones.enter(z, unix_now());
                }
            }
            if cl.zone.is_some() {
                sh.earnings.lock().zone(cl.safe);
            }
            sh.hud.lock().zone = cl.zone.clone();
        }
        if sh.reset_req.swap(false, Ordering::AcqRel) {
            tracker.reset();
            sh.hud.lock().session = Default::default();
        }
        if sh.prices.updated_at() != prices_version {
            prices_version = sh.prices.updated_at();
            pipe.matcher = ItemMatcher::new(&sh.prices.names(), cfg.min_match_score);
            log::info!("matcher rebuilt with {} names", pipe.matcher.len());
        }
        pipe.masks = cfg.masks.clone();

        // --- clipboard (Ctrl+C on an item in game) ----------------------------------------
        let seq = win::clipboard_seq();
        if seq != clip_seq {
            clip_seq = seq;
            let text = win::clipboard_text().unwrap_or_default();
            copied = Copied::new(&text, &sh).filter(|_| active && cfg.problem_reports);
            let rare = crate::smart::parse_gear(&text).filter(|_| cfg.lookup_enabled).and_then(|mut g| {
                let known = if g.rarity == "Unique" { crate::uniques::identify(&mut g, &sh.prices) } else { g.rarity == "Rare" && crate::smart::category(&g.class).is_some() };
                known.then_some(g)
            });
            if let Some(g) = rare {
                // the copied text is exact, so it replaces whatever was read from the tooltip
                let (key, title) = (g.key(), g.title());
                let mut cards = sh.lookups.lock();
                // copied again: the answer is there already, or on its way
                if let Some((_, e)) = cards.iter().find(|(k, e)| is_fresh(e) && e.card.state != LookupState::Usual && (e.copied && **k == key || !g.corrupted && crate::uniques::same_rolls(&key, k))) {
                    if e.card.state != LookupState::Pending {
                        sh.hud.lock().clip = Some((crate::trade::clip_text(&e.card, &|ex| sh.prices.format_ex(ex, &cfg.display_unit)), unix_now()));
                    }
                    continue;
                }
                cards.retain(|k, _| !g.same_as(k));
                cards.insert(key.clone(), LookupEntry::pending(title.clone(), true));
                drop(cards);
                // the usual price is known at once; this copy's own price follows
                let usual = crate::uniques::usual_ex(&g, &sh.prices).map(|u| format!("any copy about {}, ", sh.prices.format_ex(u, &cfg.display_unit))).unwrap_or_default();
                sh.hud.lock().clip = Some((format!("{}: {usual}looking for comparable items...", g.name), unix_now()));
                log::info!("smart price requested (Ctrl+C): {key}");
                let _ = sh.lookup_tx.send(LookupReq { key, title, query: Lookup::Smart(Box::new(g)), copied: true, again: false });
            } else if let Some(item) = parse_item_text(&text) {
                sh.hud.lock().clip = Some((clip_line(&sh, &item, &cfg.display_unit), unix_now()));
            }
        }

        if !active {
            sh.hud.lock().status = if hwnd.is_none() { "waiting for Path of Exile 2...".into() } else { "game not focused".into() };
            if !sh.follow.lock().items.is_empty() {
                sh.follow.lock().clear();
            }
            std::thread::sleep(Duration::from_millis(300));
            continue;
        }

        // --- grab a full frame from the capture thread, OCR it ---------------------------
        let before = hwnd.map(win::windows_over).unwrap_or_default();
        sh.full_req.store(true, Ordering::Release);
        let deadline = Instant::now() + Duration::from_millis(800);
        let frame = loop {
            if let Some(f) = sh.full_frame.lock().take() {
                break Some(f);
            }
            if Instant::now() > deadline || sh.stopping() {
                break None;
            }
            std::thread::sleep(Duration::from_millis(4));
        };
        let Some(mut frame) = frame else {
            sh.hud.lock().status = "no frames from the game (capture failed?)".into();
            std::thread::sleep(Duration::from_millis(300));
            continue;
        };
        // Windows over the game are not the game, least of all our options window with its list of item names.
        // (Their places before and after the capture, in case one is being dragged.)
        let origin = rect.map_or((0, 0), |r| (r.0, r.1));
        let after = hwnd.map(win::windows_over).unwrap_or_default();
        let mut covered: Vec<win::Rect4> = before.into_iter().chain(after)
            .filter_map(|r| blank(&mut frame, (r.0 - origin.0, r.1 - origin.1, r.2, r.3))).collect();
        covered.sort();
        covered.dedup();
        if covered != was_covered {
            log::info!("windows over the game, not read: {covered:?}");
            was_covered = covered.clone();
        }
        tracker.set_frame_height(frame.h as f64);
        let fr = pipe.process(&frame.data, frame.w, frame.h);
        if sh.snap_req.swap(false, Ordering::AcqRel) {
            save_snapshot(&frame, &fr);
        }

        // --- market open: show and count nothing (held briefly, one misread frame must not flash prices)
        if fr.market {
            if market_seen.is_none() {
                log::info!("market open: prices hidden");
            }
            market_seen = Some(Instant::now());
        }
        if market_seen.is_some_and(|t| t.elapsed() < Duration::from_millis(1200)) {
            *sh.marks.lock() = Marks::default();
            sh.follow.lock().clear();
            hover = None;
            copied = None;
            sh.hud.lock().status = "market open: prices hidden".into();
            std::thread::sleep(Duration::from_millis(cfg.scan_interval_ms).saturating_sub(t_start.elapsed()).max(Duration::from_millis(30)));
            continue;
        }
        market_seen = None;

        let mut booked: Vec<String> = vec![];
        let mut dropped: Vec<String> = vec![];
        let mut signs: Vec<Suspicion> = vec![];
        // --- stash / inventory value borders ---------------------------------------------------
        scan_n += 1;
        if !cfg.stash_borders {
            *sh.marks.lock() = Marks::default();
        } else if crate::stash::layout(frame.w, frame.h).iter().any(|g| covered.iter().any(|r| overlaps(*r, g.x, g.y, g.cell * g.cols as f32, g.cell * g.rows as f32))) {
            // hidden cells would look like items that were taken out
            *sh.marks.lock() = Marks::default();
        } else if scan_n % 2 == 0 {
            let stash_titled = fr.lines.iter().any(|l| l.x + l.w < frame.w / 3 && l.y < frame.h / 9 && l.text.to_uppercase().ends_with("TASH"));
            let mut open = crate::stash::panels_open(&frame.data, frame.w, frame.h);
            let scan = match sh.icon_lib.read().clone() {
                Some(lib) if open[0] || open[1] || stash_titled => crate::stash::scan_frame(&frame.data, frame.w, frame.h, &lib, stash_titled, &|n| sh.prices.exalted_value(n, 1)),
                _ => crate::stash::FrameScan { marks: vec![], panels: [None, None] },
            };
            open[0] |= scan.panels[0].is_some();
            // Remember what the open tab and the bags are worth. A tooltip or an item in the hand hides cells,
            // so only record when the cursor is not on an item (it would look like items disappearing).
            if scan.panels.iter().any(|p| p.is_some()) && !fr.dets.iter().any(|d| d.kind == Kind::Hover) {
                let (cx, cy) = win::cursor_pos();
                let origin = sh.game.read().rect.map_or((0, 0), |r| (r.0, r.1));
                if !crate::stash::cursor_on_item(&frame.data, frame.w, frame.h, (cx - origin.0) as f32, (cy - origin.1) as f32) {
                    let now = unix_now();
                    let of = |p: usize| scan.marks.iter().filter(|m| m.panel == p).collect::<Vec<&crate::stash::CellMark>>();
                    let mut wealth = sh.wealth.lock();
                    if let Some(sum) = &scan.panels[0] {
                        wealth.observe_stash(sum, &of(0), now);
                    }
                    // scenery can look like an empty grid; the panel's title cannot be faked
                    let titled = fr.lines.iter().any(|l| l.x > frame.w / 2 && l.y < frame.h / 9 && l.text.to_uppercase().contains("INVENT"));
                    if let Some(sum) = scan.panels[1].as_ref().filter(|_| titled) {
                        wealth.observe_inventory(sum, now);
                        let mut earnings = sh.earnings.lock();
                        for g in earnings.observe(&of(1), scan.panels[0].is_some(), now) {
                            log::info!("bags: {:+} {} = {:+.1} ex", g.qty, g.name, g.ex);
                            booked.push(format!("{:+} {} = {:+.1} ex", g.qty, g.name, g.ex));
                        }
                    }
                    wealth.save_if_due(now, false);
                }
            }
            *sh.marks.lock() = Marks { items: scan.marks, at: Some(Instant::now()), open, panels: scan.panels };
        }

        // --- price, track, count -----------------------------------------------------------
        let mut dets: Vec<Detection> = Vec::new();
        let mut pays: Vec<Payload> = Vec::new();
        for d in &fr.dets {
            if let Some(p) = value_label(&sh.prices, &d.name, d.qty, d.style) {
                dets.push(d.clone());
                pays.push(p);
            }
        }
        let now = unix_now();
        let res = tracker.update(&dets, now);
        let gray_half = Gray::half_from_bgra(&frame.data, frame.w as usize, frame.h as usize);
        for (di, tid) in res.assigned.iter().enumerate() {
            let Some(tid) = tid else { continue };
            let Some(t) = tracker.track_mut(*tid) else { continue };
            if t.kind == Kind::Ground && dets[di].kind == Kind::Ground && dets[di].qty < t.qty && t.name != "Gold" {
                let l = &dets[di].line;
                signs.push(Suspicion::new("flicker", format!("{} read as {}x after {}x ({:?})", t.name, dets[di].qty, t.qty, l.text), Some((l.x, l.y, l.w, l.h)), 0.0).same_as(&t.name));
            }
            let mut p = pays[di].clone();
            p.hover = t.kind == Kind::Hover;
            p.reach = box_around(&frame, &dets[di].line, p.hover).or(t.payload.as_ref().and_then(|p| p.reach));
            if p.kind == PayKind::Currency {
                p.qty = p.qty.max(t.qty);
                if let Some(e) = sh.prices.get(&p.name) {
                    let each = sh.prices.to_exalted(e.divine);
                    p.each_ex = each;
                    p.value_ex = Some(each * p.qty as f64);
                    p.max_ex = each * p.qty as f64;
                }
            }
            t.value_ex = p.value_ex;
            t.payload = Some(p);
            if t.last_seen == now {
                t.tpl = make_template(&gray_half, t.x, t.y, t.w, t.h);
            }
        }
        let safe = client_log.as_ref().is_some_and(|c| c.safe);
        let new = res.confirmed.iter().map(|id| (*id, None)).chain(res.grown.iter().map(|g| (g.0, Some(g.1))));
        for (id, more) in new.filter(|_| !safe || sh.test_mode) {
            let Some(t) = tracker.track(id) else { continue };
            let Some(p) = &t.payload else { continue };
            // the rest of a stack that was first read too small is booked as a second line
            let qty = more.unwrap_or(t.qty);
            if let Some(m) = more {
                signs.push(Suspicion::new("late-stack", format!("{} counted as {}x, it is {}x", t.name, t.qty.saturating_sub(m), t.qty), Some((t.x as i32, t.y as i32, t.w as i32, t.h as i32)), 0.0));
            }
            let value_ex = p.value_ex.map(|v| v * qty as f64 / t.qty.max(1) as f64);
            let ev = DropEvent { name: p.label.clone(), qty, value_ex, at: now };
            log::info!("drop: {}x {} = {:?} ex", ev.qty, ev.name, ev.value_ex);
            dropped.push(format!("{}x {} = {:?} ex", ev.qty, ev.name, ev.value_ex));
            if let Some(f) = csv.as_mut() {
                let rates = sh.prices.rates();
                let div = ev.value_ex.filter(|_| rates.exalted > 0.0).map(|v| format!("{:.5}", v / rates.exalted)).unwrap_or_default();
                let _ = writeln!(f, "{},{},\"{}\",{},{},{}", local_iso(), sh.prices.league(), ev.name, ev.qty,
                                 ev.value_ex.map(|v| format!("{v:.3}")).unwrap_or_default(), div);
            }
            if cfg.alert_sound && ev.value_ex.is_some_and(|v| v >= cfg.alert_ex) {
                win::beep();
            }
            sh.zones.lock().add_drop(ev.value_ex.unwrap_or(0.0), if ev.name == "Gold" { ev.qty } else { 0 }, now);
            sh.hud.lock().session.add(ev);
        }

        // --- hand the labels to the follower -------------------------------------------------
        let (cx, cy) = win::cursor_pos();
        let origin = sh.game.read().rect.map_or((0, 0), |r| (r.0, r.1));
        let cursor = ((cx - origin.0) as f64, (cy - origin.1) as f64);
        let mut tip_gear = None;
        let card = tooltip_item(&sh, &cfg, &fr.lines, &frame, &gray_half, &mut hover, &mut tip_gear);
        let shown = if card.is_some() { None } else { hovered_track(&tracker.tracks, cursor, now) };
        let mut items: Vec<FollowItem> = tracker
            .tracks
            .iter()
            .filter(|t| t.kind != Kind::Hover || Some(t.id) == shown)
            .filter(|t| !covered.iter().any(|r| overlaps(*r, t.x as f32, t.y as f32, t.w as f32, t.h as f32)))
            .filter(|t| t.tpl.is_some() && t.payload.as_ref().is_some_and(|p| p.kind != PayKind::Gold))
            .map(|t| {
                let mut it = FollowItem::new(t.id, t.x, t.y, t.w, t.h, t.tpl.clone(), t.payload.clone().map(Arc::new), t.kind == Kind::Hover);
                it.misses = if t.last_seen == now { 0 } else { 1 };
                it
            })
            .collect();
        // the name line of the tooltip that is looked at
        let title_at = card.as_ref().map(|c| (c.x as i32, c.y as i32, c.w as i32, c.h as i32))
            .or_else(|| shown.and_then(|id| tracker.track(id)).map(|t| (t.x as i32, t.y as i32, t.w as i32, t.h as i32)));
        let card_shown = card.as_ref().and_then(|c| c.payload.as_ref()).and_then(|p| p.lookup.clone());
        items.extend(card);
        if let Some(rep) = reporter.as_mut().filter(|_| cfg.problem_reports) {
            rep.scans += 1;
            rep.drops += dropped.len() as u64;
            let trade = sh.trade.read().clone();
            signs.extend(judge.in_frame(&frame, &fr, &pipe.matcher, &|s| trade.as_ref().and_then(|d| d.find_base(s))));
            if cfg.lookup_enabled && card_shown.is_none() && shown.is_none() {
                signs.extend(crate::problems::unpriced_tooltip(&fr.lines));
            }
            if let Some(c) = card_shown.as_ref().filter(|c| c.title.ends_with(" unread)") || hover.as_ref().is_some_and(|h| h.0.contains('?'))) {
                signs.push(Suspicion::new("unread-mods", c.title.clone(), None, 1.5));
            }
            signs.extend(crate::problems::unread_cells(&sh.marks.lock().items));
            if let Some(c) = copied.as_mut() {
                match c.check(&fr.dets, tip_gear.as_ref(), &sh.marks.lock().items, cursor) {
                    Checked::Again => {}
                    Checked::Dropped => copied = None,
                    Checked::Done(diff) => {
                        rep.copies.0 += 1;
                        rep.copies.1 += diff.is_empty() as u64;
                        if !diff.is_empty() {
                            signs.push(Suspicion::new("copy", format!("{}: {}", c.name(), diff.join("; ")), Some((cursor.0 as i32 - 35, cursor.1 as i32 - 35, 70, 70)), 0.0));
                        }
                        copied = None;
                    }
                }
            }
            let found = rep.due(signs, now);
            if !found.is_empty() {
                let zone = sh.hud.lock().zone.clone().unwrap_or_default();
                let info = serde_json::json!({
                    "problems": found.iter().map(|s| serde_json::json!({ "kind": s.kind, "what": s.what, "rect": s.rect })).collect::<Vec<_>>(),
                    "zone": zone, "cursor": [cursor.0, cursor.1], "covered": covered,
                    "card": card_shown.as_ref().map(|c| format!("{c:?}")), "tooltip": tip_gear.as_ref().map(|g| format!("{g:?}")),
                    "detections": fr.dets.iter().map(|d| format!("{:?} {}x {} score {:.0} at {},{} from {:?}", d.kind, d.qty, d.name, d.score, d.line.x, d.line.y, d.line.text)).collect::<Vec<_>>(),
                    "lines": fr.lines.iter().map(|l| serde_json::json!([l.x, l.y, l.w, l.h, l.text])).collect::<Vec<_>>(),
                });
                outbox.send(&frame, &found, &fr.lines, title_at);
                rep.save(found, &frame, local_iso()[11..].to_string(), zone, info);
            }
            sh.hud.lock().problems = rep.found();
            rep.write_if_due(&format!("LootLens {}, league {}, game {}x{}.", env!("CARGO_PKG_VERSION"), sh.prices.league(), frame.w, frame.h), now);
        }
        if let Some(rec) = recorder.as_mut() {
            let hovered = shown.and_then(|id| tracker.track(id)).and_then(|t| t.payload.as_ref()).map(|p| format!("{} x{} = {:?} ex{}", p.label, p.qty, p.value_ex, if p.thin { " (thin)" } else { "" }));
            let tooltip = fr.lines.iter().any(|l| l.text.to_lowercase().contains("item level"));
            let marks = sh.marks.lock();
            let totals = marks.panels.iter().map(|p| p.as_ref().map(|s| format!("{:.1} ex, {} priced, {} unidentified, {} unreadable", s.total_ex, s.priced, s.unidentified, s.unreadable))).collect::<Vec<_>>();
            let events = [
                ("hover", hovered.clone().unwrap_or_default()),
                ("card", card_shown.as_ref().map(|c| format!("{} {:?}", c.title, c.state)).unwrap_or_default()),
                ("noprice", if tooltip && hovered.is_none() && card_shown.is_none() { "tooltip without a price".to_string() } else { String::new() }),
                ("drop", dropped.join("; ")),
                ("bags", booked.join("; ")),
                ("value", if marks.items.is_empty() { String::new() } else { format!("{totals:?}") }),
            ];
            let kinds = rec.due(&events, now);
            if !kinds.is_empty() {
                let info = serde_json::json!({
                    "kinds": kinds, "zone": sh.hud.lock().zone.clone(), "cursor": [cursor.0, cursor.1], "hover": hovered, "card": card_shown.map(|c| format!("{c:?}")),
                    "drops": dropped, "bags": booked, "totals": totals,
                    "marks": marks.items.iter().map(|m| format!("{} r{} c{} {} {:?} {:.2} ex score {:.2} ties {}", if m.panel == 0 { "S" } else { "I" }, m.row, m.col, m.name, m.count, m.value_ex, m.score, m.ties)).collect::<Vec<_>>(),
                    "detections": fr.dets.iter().map(|d| format!("{:?} {}x {} score {:.0} at {},{} from {:?}", d.kind, d.qty, d.name, d.score, d.line.x, d.line.y, d.line.text)).collect::<Vec<_>>(),
                    "lines": fr.lines.iter().map(|l| serde_json::json!([l.x, l.y, l.w, l.h, l.text])).collect::<Vec<_>>(),
                });
                rec.save(&local_stamp(), &kinds, frame, info);
            }
        }
        sh.follow.lock().sync(items);
        sh.hud.lock().status = format!("OCR {:.0} ms · {} lines{}", fr.ocr_ms, fr.lines.len(), if recorder.is_some() { " · recording" } else { "" });

        let spent = t_start.elapsed();
        std::thread::sleep(Duration::from_millis(cfg.scan_interval_ms).saturating_sub(spent).max(Duration::from_millis(30)));
    }
    if let Some(rep) = reporter.as_mut() {
        rep.finish();
    }
}

/// An item copied with Ctrl+C, to be compared with what the screen reading makes of it.
struct Copied {
    item: crate::clientlog::CopiedItem,
    gear: Option<crate::smart::GearText>, // rares and uniques
    cursor: Option<(f64, f64)>,
    tries: u32,
}

enum Checked {
    Again,
    Dropped, // the cursor has left the item
    Done(Vec<String>),
}

impl Copied {
    /// Only items whose reading can be judged: the ones with a market price, rares and identified uniques.
    fn new(text: &str, sh: &Shared) -> Option<Self> {
        let item = parse_item_text(text)?;
        if text.contains("\nNote:") {
            return None; // has an asking price: not priced on purpose
        }
        let gear = match item.rarity.as_str() {
            "Rare" | "Unique" => {
                (sh.cfg.read().lookup_enabled && sh.trade.read().is_some()).then_some(())?;
                let mut g = crate::smart::parse_gear(text)?;
                let known = if g.rarity == "Unique" { crate::uniques::identify(&mut g, &sh.prices) } else { crate::smart::category(&g.class).is_some() };
                Some(known.then_some(g)?)
            }
            _ => {
                sh.prices.exalted_value(&item.name, 1)?;
                None
            }
        };
        Some(Self { item, gear, cursor: None, tries: 0 })
    }

    fn name(&self) -> &str {
        self.gear.as_ref().map_or(&self.item.name, |g| &g.name)
    }

    /// One reading may fail, so a mismatch has to hold for a few frames.
    fn check(&mut self, dets: &[Detection], tip: Option<&crate::smart::GearText>, marks: &[crate::stash::CellMark], cursor: (f64, f64)) -> Checked {
        let start = *self.cursor.get_or_insert(cursor);
        if (cursor.0 - start.0).hypot(cursor.1 - start.1) > 40.0 {
            return Checked::Dropped;
        }
        self.tries += 1;
        let cell = marks.iter().find(|m| {
            let (dx, dy) = (cursor.0 as f32 - m.x, cursor.1 as f32 - m.y);
            dx >= 0.0 && dy >= 0.0 && dx < m.size && dy < m.size
        });
        let diff = match &self.gear {
            Some(g) => crate::problems::compare_gear(g, tip),
            None => crate::problems::compare_stack(&self.item, dets, cell),
        };
        if diff.is_empty() || self.tries >= 4 { Checked::Done(diff) } else { Checked::Again }
    }
}

fn clip_line(sh: &Shared, item: &crate::clientlog::CopiedItem, unit: &str) -> String {
    let p = &sh.prices;
    if let Some(v) = p.exalted_value(&item.name, item.qty) {
        let total = p.format_ex(v, unit);
        return if item.qty > 1 {
            format!("{}× {} = {} ({} ea)", item.qty, item.name, total, p.format_ex(v / item.qty as f64, unit))
        } else {
            format!("{}× {} = {}", item.qty, item.name, total)
        };
    }
    if item.rarity == "Unique" {
        if let Some(e) = p.get(&item.base).filter(|e| e.kind == PKind::UniqueBase) {
            return format!("{} (unique, unidentified) up to {}", item.base, p.format_ex(p.to_exalted(e.divine), unit));
        }
    }
    format!("{}: no poe.ninja price", item.name)
}

/// The one tooltip line that gets a price badge. Several can qualify at once: the name and the base
/// type of a unique, the hovered item and the equipped one next to it, or the previous tooltip that
/// is still remembered for a moment. Current beats remembered, then nearest to the cursor wins, with
/// a base-type line only when there is no name line in the same tooltip.
fn hovered_track(tracks: &[crate::tracker::Track], cursor: (f64, f64), now: f64) -> Option<u64> {
    let key = |t: &crate::tracker::Track| {
        let dx = (t.x - cursor.0).max(cursor.0 - (t.x + t.w)).max(0.0);
        let dy = (t.y - cursor.1).max(cursor.1 - (t.y + t.h)).max(0.0);
        let base = t.payload.as_ref().is_some_and(|p| p.kind == PayKind::UniqueBase);
        (t.last_seen < now, dx.hypot(dy) + if base { 4.0 * t.h } else { 0.0 })
    };
    tracks.iter().filter(|t| t.kind == Kind::Hover && t.payload.is_some())
        .min_by(|a, b| key(a).partial_cmp(&key(b)).unwrap()).map(|t| t.id)
}

fn overlaps(r: win::Rect4, x: f32, y: f32, w: f32, h: f32) -> bool {
    x < (r.0 + r.2) as f32 && x + w > r.0 as f32 && y < (r.1 + r.3) as f32 && y + h > r.1 as f32
}

/// Paint a rectangle (frame pixels) black. Returns the part inside the frame, if any.
fn blank(f: &mut FullFrame, r: win::Rect4) -> Option<win::Rect4> {
    let (x0, y0) = (r.0.clamp(0, f.w), r.1.clamp(0, f.h));
    let (x1, y1) = ((r.0 + r.2).clamp(0, f.w), (r.1 + r.3).clamp(0, f.h));
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    for y in y0..y1 {
        f.data[((y * f.w + x0) * 4) as usize..((y * f.w + x1) * 4) as usize].fill(0);
    }
    Some((x0, y0, x1 - x0, y1 - y0))
}

/// The box the game draws around a line of text: its label, or the tooltip it is the title of.
pub fn box_around(f: &FullFrame, l: &crate::ocr::OcrLine, tooltip: bool) -> Option<crate::edges::Reach> {
    let at = (l.x, l.y, l.w, l.h);
    if tooltip {
        return crate::edges::tooltip(&f.data, f.w, f.h, at);
    }
    let (back, _) = crate::style::label_colors(&f.data, f.w, f.h, l.x, l.y, l.w, l.h)?;
    crate::edges::label(&f.data, f.w, f.h, at, back)
}

/// Hovered base/magic item -> trade lookup card, anchored to the tooltip header.
fn tooltip_item(
    sh: &Shared, cfg: &crate::config::Config, lines: &[crate::ocr::OcrLine], frame: &FullFrame, gray_half: &Gray,
    hover: &mut Option<(String, Instant, bool)>, read: &mut Option<crate::smart::GearText>,
) -> Option<FollowItem> {
    let data = if cfg.lookup_enabled { sh.trade.read().clone() } else { None };
    let mut tip = data.as_ref().and_then(|d| {
        let tips = crate::tooltip::analyze_all(lines, &frame.data, frame.w, frame.h, d);
        // with two tooltips (hovered + equipped comparison) use the one next to the cursor
        let (cx, cy) = win::cursor_pos();
        let origin = sh.game.read().rect.map_or((0, 0), |r| (r.0, r.1));
        crate::tooltip::nearest(tips, ((cx - origin.0) as f32, (cy - origin.1) as f32))
    });
    let mut usual_ex = None;
    if let Some(t) = tip.as_mut().filter(|t| t.rarity == crate::style::Rarity::Unique) {
        t.gear = t.gear.take().and_then(|mut g| crate::uniques::identify(&mut g, &sh.prices).then_some(g));
        t.unmatched_mods = 0; // unread rolls are listed on the card
        usual_ex = t.gear.as_ref().and_then(|g| crate::uniques::usual_ex(g, &sh.prices));
    }
    *read = tip.as_ref().and_then(|t| t.gear.clone());
    let request = tip.as_ref().and_then(|t| match &t.gear {
        Some(g) => {
            // the same item under a slightly different reading keeps its card
            let mut known = sh.lookups.lock().keys().find(|k| g.same_as(k)).cloned();
            if known.is_none() && g.name.is_empty() && g.rarity == "Rare" {
                // its name was missed this time: still the item hovered a moment ago
                let stem = format!("rare|{}|", g.base);
                known = hover.as_ref().map(|h| h.0.clone()).filter(|k| k.starts_with(&stem));
            }
            Some((known.unwrap_or_else(|| g.key()), g.title(), Lookup::Smart(Box::new(g.clone()))))
        }
        None => t.query(cfg.lookup_ilvl_window).map(|q| (q.key(), t.title(), Lookup::Listings(q))),
    });
    let (Some(tip), Some((key, mut title, query))) = (tip, request) else {
        *hover = None;
        return None;
    };
    // a rare takes several searches out of a small allowance: be sure the player means it
    // (and give a missed name the chance to be read, or the same item would be searched for twice)
    let nameless = tip.gear.as_ref().is_some_and(|g| g.name.is_empty()) && key.ends_with('|');
    let ordinary = tip.gear.as_ref().is_some_and(|g| crate::uniques::ordinary(g, usual_ex)); // no search needed
    let dwell = cfg.lookup_dwell_ms.max(if nameless { 3000 } else if tip.gear.is_some() && !ordinary { 1000 } else { 0 });
    if hover.as_ref().is_none_or(|h| h.0 != key) {
        *hover = Some((key.clone(), Instant::now(), false));
    }
    let h = hover.as_mut().unwrap();
    if h.2 && !sh.lookups.lock().contains_key(&key) {
        h.2 = false; // it lost its place in line: ask again
    }
    if tip.unmatched_mods > 0 {
        title += &format!(" ({} unread)", tip.unmatched_mods);
    }
    if !h.2 && h.1.elapsed() >= Duration::from_millis(dwell) {
        h.2 = true;
        let cached = sh.lookups.lock().get(&key).is_some_and(is_fresh);
        if !cached {
            if ordinary {
                let caution = tip.gear.as_ref().map(crate::uniques::cautions).unwrap_or_default();
                sh.lookups.lock().insert(key.clone(), LookupEntry::new(LookupCard { title: title.clone(), state: LookupState::Usual, caution, ..Default::default() }, false));
            } else {
                sh.lookups.lock().insert(key.clone(), LookupEntry::pending(title.clone(), false));
                log::info!("lookup requested: {key}");
                let _ = sh.lookup_tx.send(LookupReq { key: key.clone(), title: title.clone(), query, copied: false, again: false });
            }
        }
    }
    let mut card = sh.lookups.lock().get_mut(&key).map(|e| {
        e.wanted = Instant::now();
        e.card.clone()
    })?;
    card.usual_ex = usual_ex;
    let hd = &tip.header;
    let mut pay = Payload::lookup(card);
    pay.reach = crate::edges::tooltip(&frame.data, frame.w, frame.h, (hd.x, hd.y, hd.w, hd.h));
    let tpl = make_template(gray_half, hd.x as f64, hd.y as f64, hd.w as f64, hd.h as f64)?;
    let mut it = FollowItem::new(LOOKUP_ID, hd.x as f64, hd.y as f64, hd.w as f64, hd.h as f64, Some(tpl), Some(Arc::new(pay)), true);
    it.misses = 0;
    Some(it)
}

// ------------------------------------------------------------------ stash icons
/// Download any missing item art (poe.ninja CDN, the same host as the prices), then build the
/// recognition library. Returns None if there is nothing to build from.
pub fn build_icon_lib(prices: &PriceBook) -> Option<IconLib> {
    let srcs = prices.icon_sources();
    if srcs.is_empty() {
        return None;
    }
    let dir = prices.cache_dir().join("icons");
    let _ = std::fs::create_dir_all(&dir);
    let missing: Vec<_> = srcs.iter().filter(|s| !dir.join(&s.file).exists()).collect();
    if !missing.is_empty() {
        log::info!("downloading {} item icons (one-time, ~{} KB each)...", missing.len(), 3);
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|sc| {
            for _ in 0..4 {
                sc.spawn(|| {
                    let agent = prices.agent();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(s) = missing.get(i) else { break };
                        let got = (|| -> anyhow::Result<()> {
                            let mut bytes = Vec::new();
                            std::io::Read::read_to_end(&mut agent.get(&s.url).call()?.into_reader(), &mut bytes)?;
                            std::fs::write(dir.join(&s.file), bytes)?;
                            Ok(())
                        })();
                        if let Err(e) = got {
                            log::info!("icon {}: {e}", s.name);
                        }
                        std::thread::sleep(Duration::from_millis(15));
                    }
                });
            }
        });
    }
    let mut lib = IconLib::new();
    for s in &srcs {
        if let Ok(img) = image::open(dir.join(&s.file)) {
            lib.add(&s.name, &img.to_rgba8());
        }
    }
    log::info!("stash icon library: {} icons", lib.len());
    (lib.len() > 0).then_some(lib)
}

pub fn icons_thread(sh: Arc<Shared>) {
    let mut built_for = 0usize;
    while !sh.stopping() {
        let n = sh.prices.icon_sources().len();
        if n > 0 && n != built_for && sh.cfg.read().stash_borders {
            if let Some(lib) = build_icon_lib(&sh.prices) {
                *sh.icon_lib.write() = Some(Arc::new(lib));
                built_for = n;
            }
        }
        for _ in 0..30 {
            if sh.stopping() {
                return;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::Style;
    use crate::ocr::OcrLine;

    fn tooltip(name: &str, kind: PayKind, x: i32, y: i32) -> (Detection, PayKind) {
        (Detection { name: name.into(), qty: 1, score: 100.0, line: OcrLine::new(name, x, y, 200, 24), kind: Kind::Hover, style: Style::Unique }, kind)
    }

    #[test]
    fn a_copied_item_is_checked_until_it_agrees() {
        let item = parse_item_text("Item Class: Stackable Currency\nRarity: Currency\nChaos Orb\n--------\nStack Size: 20/20\n").unwrap();
        let copied = || Copied { item: item.clone(), gear: None, cursor: None, tries: 0 };
        let read = |qty| vec![Detection { qty, ..tooltip("Chaos Orb", PayKind::Currency, 500, 500).0 }];
        let mut c = copied();
        assert!(matches!(c.check(&read(2), None, &[], (0.0, 0.0)), Checked::Again)); // one bad frame is no problem
        assert!(matches!(c.check(&read(20), None, &[], (5.0, 0.0)), Checked::Done(d) if d.is_empty()));
        let mut c = copied();
        for _ in 0..3 {
            assert!(matches!(c.check(&read(2), None, &[], (0.0, 0.0)), Checked::Again));
        }
        assert!(matches!(c.check(&read(2), None, &[], (0.0, 0.0)), Checked::Done(d) if d.len() == 1));
        let mut c = copied();
        c.check(&[], None, &[], (0.0, 0.0));
        assert!(matches!(c.check(&[], None, &[], (300.0, 0.0)), Checked::Dropped)); // moved on to something else
    }

    fn tracker(tips: &[(Detection, PayKind)], now: f64) -> DropTracker {
        let mut t = DropTracker::new(1440.0);
        let dets: Vec<Detection> = tips.iter().map(|p| p.0.clone()).collect();
        let ids = t.update(&dets, now).assigned;
        for (id, (d, kind)) in ids.iter().zip(tips) {
            let mut p = Payload::gold(1);
            (p.name, p.kind) = (d.name.clone(), *kind);
            t.track_mut(id.unwrap()).unwrap().payload = Some(p);
        }
        t
    }

    #[test]
    fn windows_over_the_game_are_blanked() {
        let mut f = FullFrame { data: vec![9; 10 * 6 * 4], w: 10, h: 6 };
        assert_eq!(blank(&mut f, (7, -3, 20, 5)), Some((7, 0, 3, 2))); // hangs over the corner
        assert_eq!(f.data.iter().filter(|b| **b == 0).count(), 3 * 2 * 4);
        assert_eq!((f.data[(10 + 7) * 4], f.data[(10 + 6) * 4]), (0, 9));
        assert_eq!(blank(&mut f, (2560, 0, 700, 640)), None); // on the other monitor
        assert!(overlaps((7, 0, 3, 2), 5.0, 1.0, 3.0, 3.0) && !overlaps((7, 0, 3, 2), 5.0, 1.0, 2.0, 3.0));
    }

    #[test]
    fn only_one_hover_badge_at_a_time() {
        let name = |t: &DropTracker, cur, now| hovered_track(&t.tracks, cur, now).map(|id| t.track(id).unwrap().name.clone());
        // unique: name line and base line of the same tooltip -> the name, even with the cursor below both
        let t = tracker(&[tooltip("Temporalis", PayKind::Unique, 1000, 400), tooltip("Silk Robe", PayKind::UniqueBase, 1000, 430)], 1.0);
        assert_eq!(name(&t, (1100.0, 800.0), 1.0).as_deref(), Some("Temporalis"));
        // hovered item and the equipped one beside it -> the one next to the cursor
        let t = tracker(&[tooltip("Temporalis", PayKind::Unique, 300, 400), tooltip("Astramentis", PayKind::Unique, 1500, 400)], 1.0);
        assert_eq!(name(&t, (1600.0, 700.0), 1.0).as_deref(), Some("Astramentis"));
        // moved on to another item: the remembered tooltip loses even when it is closer
        let mut t = tracker(&[tooltip("Chaos Orb", PayKind::Currency, 1000, 400)], 1.0);
        let next = tooltip("Vaal Orb", PayKind::Currency, 1500, 900);
        let id = t.update(&[next.0], 1.5).assigned[0].unwrap();
        t.track_mut(id).unwrap().payload = Some(Payload::gold(1));
        assert_eq!(name(&t, (1100.0, 450.0), 1.5).as_deref(), Some("Vaal Orb"));
        assert_eq!(name(&DropTracker::new(1440.0), (0.0, 0.0), 1.0), None);
    }
}
