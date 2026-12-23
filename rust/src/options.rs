//! Options window (egui). The root eframe window is a 2x2 off-screen host that
//! polls for the "open options" hotkey; the options themselves live in a normal,
//! opaque egui viewport, so no transparency tricks are involved.
//!
//! Tabs: **Settings**, **Maps** (per-zone profit history) and **Prices** (search the
//! price list, biggest 7-day movers, most valuable) with thin-data warnings.

use eframe::egui::{self, Color32, RichText};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use crate::config::UNITS;
use crate::prices::{PKind, PriceEntry};
use crate::shared::Shared;
use crate::util::unix_now;
use crate::valuation::THIN_EXCHANGE_DIV;
use crate::zones::fmt_duration;

const GOLD: Color32 = Color32::from_rgb(232, 184, 74);
const UP: Color32 = Color32::from_rgb(110, 210, 120);
const DOWN: Color32 = Color32::from_rgb(235, 95, 85);
const WARN: Color32 = Color32::from_rgb(240, 170, 70);

pub static ICON: std::sync::LazyLock<Arc<egui::IconData>> = std::sync::LazyLock::new(|| {
    let img = image::load_from_memory(include_bytes!("../../installer/icon.png")).map(|i| i.to_rgba8()).unwrap_or_default();
    Arc::new(egui::IconData { width: img.width(), height: img.height(), rgba: img.into_raw() })
});

/// Larger and brighter than egui's own text.
fn readable(ctx: &egui::Context) {
    ctx.style_mut(|s| {
        for (kind, px) in [(egui::TextStyle::Body, 15.0), (egui::TextStyle::Button, 15.0), (egui::TextStyle::Heading, 21.0)] {
            s.text_styles.insert(kind, egui::FontId::proportional(px));
        }
        s.visuals.widgets.noninteractive.fg_stroke.color = Color32::from_gray(205);
        s.visuals.widgets.inactive.fg_stroke.color = Color32::from_gray(225);
        s.spacing.item_spacing.y = 5.0;
    });
}

#[derive(Default)]
struct PriceUi {
    search: String,
    mode: usize, // 0 search, 1 movers up, 2 movers down, 3 most valuable
    rows: Vec<PriceEntry>,
    rows_at: f64, // PriceBook.updated_at the snapshot was taken at
}

pub struct OptionsHost {
    sh: Arc<Shared>,
    show_options: Arc<AtomicBool>,
    tab: Arc<AtomicUsize>,
    prices_ui: Arc<Mutex<PriceUi>>,
    started: std::time::Instant,
    asked: bool, // the first-start question was put this time
}

impl OptionsHost {
    pub fn new(sh: Arc<Shared>) -> Self {
        // developer aids: open straight to a tab / search (used to screenshot the UI)
        let tab = std::env::var("LOOTLENS_OPTIONS_TAB").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
        let mut pui = PriceUi::default();
        if let Ok(q) = std::env::var("LOOTLENS_OPTIONS_SEARCH") {
            pui.search = q;
        }
        if let Ok(m) = std::env::var("LOOTLENS_OPTIONS_MODE") {
            pui.mode = m.parse().unwrap_or(0);
        }
        let open = std::env::var_os("LOOTLENS_OPEN_OPTIONS").is_some();
        Self { sh, show_options: Arc::new(AtomicBool::new(open)), tab: Arc::new(AtomicUsize::new(tab)), prices_ui: Arc::new(Mutex::new(pui)), started: std::time::Instant::now(), asked: false }
    }

    fn options_window(&mut self, ctx: &egui::Context) {
        if !self.show_options.load(Ordering::Acquire) {
            return;
        }
        let (sh, flag, tab, pui) = (self.sh.clone(), self.show_options.clone(), self.tab.clone(), self.prices_ui.clone());
        ctx.show_viewport_deferred(
            egui::ViewportId::from_hash_of("lootlens-options"),
            {
                let b = egui::ViewportBuilder::default().with_title(crate::win::OPTIONS_TITLE).with_inner_size([760.0, 660.0]).with_always_on_top().with_icon(ICON.clone());
                // developer aid: LOOTLENS_OPEN_OPTIONS=x,y opens it there without taking the focus
                match std::env::var("LOOTLENS_OPEN_OPTIONS").ok().and_then(|v| v.split_once(',').and_then(|(x, y)| Some([x.parse::<f32>().ok()?, y.parse().ok()?]))) {
                    Some(at) => b.with_position(at).with_active(false),
                    None => b,
                }
            },
            move |ctx, _class| {
                readable(ctx);
                let mut c = sh.cfg.read().clone();
                let mut changed = false;
                egui::CentralPanel::default().show(ctx, |ui| {
                    let (status, newer) = { let h = sh.hud.lock(); (h.status.clone(), h.newer.clone()) };
                    if status.starts_with("OCR unavailable") {
                        ui.label(RichText::new(status).color(WARN));
                    }
                    if c.share_reports.is_none() {
                        changed |= welcome(ui, &mut c);
                        return;
                    }
                    ui.horizontal(|ui| {
                        ui.heading("LootLens");
                        ui.add_space(12.0);
                        for (i, name) in ["Settings", "Earnings", "Prices", "Stash", "Filter"].iter().enumerate() {
                            if ui.selectable_label(tab.load(Ordering::Relaxed) == i, *name).clicked() {
                                tab.store(i, Ordering::Relaxed);
                            }
                        }
                        if let Some(v) = newer {
                            if ui.button(RichText::new(format!("Download {v}")).color(GOLD)).clicked() {
                                crate::win::open("https://github.com/dhiaa-a/lootlens/releases/latest");
                            }
                        }
                    });
                    ui.separator();
                    match tab.load(Ordering::Relaxed) {
                        1 => maps_tab(ui, &sh, &c.display_unit),
                        2 => prices_tab(ui, &sh, &c.display_unit, &mut pui.lock()),
                        3 => wealth_tab(ui, &sh, &c.display_unit),
                        4 => {
                            let unit = c.display_unit.clone();
                            changed |= filter_tab(ui, &sh, &mut c, &unit);
                        }
                        _ => changed |= settings_tab(ui, ctx, &sh, &flag, &mut c),
                    }
                });
                if changed {
                    *sh.cfg.write() = c;
                    sh.save_cfg();
                }
                if ctx.input(|i| i.viewport().close_requested()) {
                    flag.store(false, Ordering::Release);
                }
                ctx.request_repaint_after(Duration::from_millis(500)); // keep the Maps tab live
            },
        );
    }
}

/// The first start: how it works, and the one question. Nothing is sent before it is answered, and closing the window is no answer.
fn welcome(ui: &mut egui::Ui, c: &mut crate::config::Config) -> bool {
    ui.add_space(4.0);
    ui.heading("Welcome to LootLens");
    ui.add_space(6.0);
    ui.label("Start Path of Exile 2 in Windowed Fullscreen, with the game in English. Prices then appear by themselves:");
    for t in ["on the tooltip of any item you hover", "on valuable drops on the ground", "under your stash: what the whole tab would sell for"] {
        ui.label(format!("  \u{2022} {t}"));
    }
    ui.add_space(8.0);
    egui::Grid::new("keys").num_columns(2).spacing([16.0, 4.0]).show(ui, |ui| {
        for (k, t) in [("Ctrl+C", "price the item under the cursor exactly"), ("Ctrl+Alt+I", "details: what you made, last drops"), ("Ctrl+Alt+U", "prices in exalted, chaos or divine"),
            ("Ctrl+Alt+L", "hide or show the overlay"), ("Ctrl+Alt+O", "options and Quit")] {
            ui.label(RichText::new(k).strong().color(GOLD));
            ui.label(t);
            ui.end_row();
        }
    });
    ui.add_space(14.0);
    ui.separator();
    ui.add_space(6.0);
    ui.heading("Help make it better?");
    ui.add_space(4.0);
    ui.label("When LootLens misreads an item, it can send that mistake to its developer: the words it got wrong and a small picture of just that \
        label, tooltip or stash cell. Never your whole screen, and nothing about your account.");
    ui.label("You can switch it off or delete what you sent at any time in the options.");
    if ui.link("Exactly what is sent").clicked() {
        crate::win::open("https://github.com/dhiaa-a/lootlens/blob/main/PRIVACY.md");
    }
    ui.add_space(10.0);
    let mut answer = None;
    ui.horizontal(|ui| {
        if ui.add_sized([200.0, 32.0], egui::Button::new("Yes, send mistakes")).clicked() {
            answer = Some(true);
        }
        if ui.add_sized([200.0, 32.0], egui::Button::new("No, send nothing")).clicked() {
            answer = Some(false);
        }
    });
    if let Some(yes) = answer {
        set_sharing(c, yes);
    }
    answer.is_some()
}

fn set_sharing(c: &mut crate::config::Config, yes: bool) {
    c.share_reports = Some(yes);
    if yes && c.share_id.is_empty() {
        c.share_id = crate::share::new_id();
    }
}

fn settings_tab(ui: &mut egui::Ui, ctx: &egui::Context, sh: &Arc<Shared>, flag: &AtomicBool, c: &mut crate::config::Config) -> bool {
    let mut changed = false;
    ui.label(RichText::new("In game: Ctrl+Alt+I details · U currency · M minimum value · K gear prices · L hide").weak());
    ui.add_space(8.0);
    egui::Grid::new("opts").num_columns(2).spacing([16.0, 8.0]).show(ui, |ui| {
        ui.label("Show prices in");
        egui::ComboBox::from_id_salt("unit").selected_text(c.display_unit.clone()).show_ui(ui, |ui| {
            for u in UNITS {
                changed |= ui.selectable_value(&mut c.display_unit, u.to_string(), u).changed();
            }
        });
        ui.end_row();
        ui.label("Only show items worth");
        ui.horizontal(|ui| {
            changed |= ui.add(egui::DragValue::new(&mut c.min_show_value).range(0.0..=100000.0).speed(0.5)).changed();
            egui::ComboBox::from_id_salt("minunit").selected_text(c.min_show_unit.clone()).width(70.0).show_ui(ui, |ui| {
                for u in ["ex", "c", "div"] {
                    changed |= ui.selectable_value(&mut c.min_show_unit, u.to_string(), u).changed();
                }
            });
        });
        ui.end_row();
        ui.label("Gold border from (ex)");
        changed |= ui.add(egui::DragValue::new(&mut c.highlight_ex).range(0.0..=1_000_000.0).speed(1.0)).changed();
        ui.end_row();
        ui.label("Sound and floor prices from (ex)");
        ui.horizontal(|ui| {
            changed |= ui.add(egui::DragValue::new(&mut c.alert_ex).range(0.0..=1_000_000.0).speed(1.0)).changed();
            changed |= ui.checkbox(&mut c.alert_sound, "beep").changed();
        });
        ui.end_row();
        ui.label("Price tag motion lead (ms)");
        changed |= ui.add(egui::Slider::new(&mut c.lead_ms, -40.0..=60.0)).changed();
        ui.end_row();
        ui.label("Hovered items");
        changed |= ui.checkbox(&mut c.show_hover_badges, "price items I hover").changed();
        ui.end_row();
        ui.label("Drops");
        changed |= ui.checkbox(&mut c.show_ground_badges, "price tags on valuable labels on the ground").changed();
        ui.end_row();
        ui.label("Stash borders");
        changed |= ui.checkbox(&mut c.stash_borders, "outline valuable items in stash / inventory").changed();
        ui.end_row();
        ui.label("Item lookup");
        changed |= ui.checkbox(&mut c.lookup_enabled, "hover prices for gear (bases, magic, rares) from the trade site").changed();
        ui.end_row();
        ui.label("Problem reports");
        ui.horizontal(|ui| {
            changed |= ui.checkbox(&mut c.problem_reports, "save the screen when a reading looks wrong").changed();
            ui.label(RichText::new(format!("{} this session", sh.hud.lock().problems)).weak());
            if ui.button("Open folder").clicked() {
                let dir = crate::problems::Reporter::default_root();
                let _ = std::fs::create_dir_all(&dir);
                crate::win::open(&dir.to_string_lossy());
            }
        });
        ui.end_row();
        ui.label("Send mistakes");
        ui.horizontal(|ui| {
            let mut on = c.share_reports == Some(true);
            if ui.add_enabled(c.problem_reports, egui::Checkbox::new(&mut on, "send a small cut-out of what was misread")).changed() {
                set_sharing(c, on);
                changed = true;
            }
            let (n, note) = { let h = sh.hud.lock(); (h.shared, h.share_note.clone()) };
            ui.label(RichText::new(if note.is_empty() { format!("{n} sent") } else { note }).weak());
            if !c.share_id.is_empty() && ui.button("Delete what I sent").clicked() {
                crate::share::delete_sent(sh.clone());
            }
        });
        ui.end_row();
        ui.label("Lookup delay (ms)");
        changed |= ui.add(egui::DragValue::new(&mut c.lookup_dwell_ms).range(200..=5000).speed(20)).changed();
        ui.end_row();
        ui.label("ilvl window (+)");
        changed |= ui.add(egui::DragValue::new(&mut c.lookup_ilvl_window).range(0..=20)).changed();
        ui.end_row();
    });
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        if ui.button("Done").clicked() {
            flag.store(false, Ordering::Release);
        }
        if ui.button("Quit LootLens").clicked() {
            sh.stop.store(true, Ordering::Release);
            ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
        }
        ui.add_space(12.0);
        if ui.link("Manual").clicked() {
            crate::win::open("https://github.com/dhiaa-a/lootlens/blob/main/MANUAL.md");
        }
        ui.label(RichText::new(concat!("version ", env!("CARGO_PKG_VERSION"))).weak());
    });
    changed
}

fn maps_tab(ui: &mut egui::Ui, sh: &Shared, unit: &str) {
    let now = unix_now();
    let pr = &sh.prices;
    let (live, hist, v1, v3, started) = {
        let z = sh.zones.lock();
        (z.live(now), z.history.clone(), z.value_last(3600.0, now), z.value_last(7200.0, now), sh.hud.lock().session.started)
    };
    {
        let e = sh.earnings.lock();
        ui.horizontal(|ui| {
            for (label, s) in [("1 h", 3600.0), ("2 h", 7200.0), ("24 h", 86400.0)] {
                let w = e.window(s, now);
                let col = if w.net_ex() < 0.0 { DOWN } else { UP };
                ui.label(RichText::new(format!("{label}  {}", pr.format_signed(w.net_ex(), unit))).size(20.0).strong().color(col))
                    .on_hover_text(format!("gained {}, spent {}", pr.format_ex(w.gained_ex, unit), pr.format_ex(w.spent_ex, unit)));
                ui.add_space(14.0);
            }
        });
        ui.label(RichText::new("What you made: the change in what your inventory is worth. Moving items to or from the stash does not count. \
            Gear is not included, only items with a market price.").weak());
        let items = e.by_item(7200.0, now);
        if !items.is_empty() {
            let text = |r: &(String, i64, f64)| format!("{:+}\u{00d7} {} ({})", r.1, r.0, pr.format_signed(r.2, unit));
            ui.label(format!("Last 2 h, most valuable: {}", items.iter().take(4).map(text).collect::<Vec<_>>().join("  \u{00b7}  ")));
        }
    }
    ui.add_space(8.0);
    ui.separator();
    let rate = |ex: f64, secs: f64| pr.format_ex(if secs < 60.0 { 0.0 } else { ex / (secs / 3600.0) }, unit);
    ui.label(format!("Loot seen: {} in {}   ·   last hour {}   ·   last 2 h {}",
                     pr.format_ex(sh.hud.lock().session.total_ex, unit), fmt_duration(now - started), pr.format_ex(v1, unit), pr.format_ex(v3, unit)));
    ui.label(RichText::new("Loot seen on the ground per run (picked up or not). Nothing is counted in hideouts and towns; visits under 20 s are not logged.").weak());
    ui.add_space(6.0);
    let best = hist.iter().filter(|r| !r.is_hideout()).map(|r| r.per_hour()).fold(0.0f64, f64::max);
    egui::ScrollArea::vertical().show(ui, |ui| {
        egui::Grid::new("maps").striped(true).num_columns(5).spacing([18.0, 4.0]).show(ui, |ui| {
            for h in ["Zone", "When", "Time", "Value", "Per hour"] {
                ui.label(RichText::new(h).strong());
            }
            ui.end_row();
            let rows = live.iter().map(|r| (r, true)).chain(hist.iter().rev().take(60).map(|r| (r, false)));
            for (r, is_live) in rows {
                let star = !is_live && !r.is_hideout() && best > 0.0 && (r.per_hour() - best).abs() < 1e-9;
                let name = RichText::new(format!("{}{}", r.zone, if is_live { "  (now)" } else { "" }));
                ui.label(if r.is_hideout() { name.weak() } else if star { name.color(GOLD) } else { name });
                ui.label(if is_live { "now".into() } else { crate::zones::fmt_ago(now - r.end) });
                ui.label(fmt_duration(r.seconds()));
                ui.label(pr.format_ex(r.value_ex, unit));
                let ph = rate(r.value_ex, r.seconds());
                ui.label(if star { RichText::new(ph).color(GOLD) } else { RichText::new(ph) });
                ui.end_row();
            }
        });
        if live.is_none() && hist.is_empty() {
            ui.label("No runs yet: they appear as you change zones while the game is focused.");
        }
    });
}

fn wealth_tab(ui: &mut egui::Ui, sh: &Shared, unit: &str) {
    let now = unix_now();
    let pr = &sh.prices;
    let (tabs, t) = {
        let w = sh.wealth.lock();
        (w.tabs.clone(), w.totals())
    };
    ui.label(format!("{} stash tabs seen  \u{00b7}  {}   \u{00b7}   inventory {}", t.tabs, pr.format_ex(t.stash_ex, unit), pr.format_ex(t.inventory_ex, unit)));
    if t.change_ex.abs() >= 0.5 {
        let up = t.change_ex > 0.0;
        ui.label(RichText::new(format!("{}{} since your last visit to those tabs", if up { "+" } else { "\u{2212}" }, pr.format_ex(t.change_ex.abs(), unit)))
            .color(if up { egui::Color32::from_rgb(110, 210, 120) } else { egui::Color32::from_rgb(235, 95, 85) }));
    }
    ui.label(RichText::new("Open a stash tab in game: every item LootLens can price (unit price \u{00d7} the stack size read from the cell) is added up and remembered. \
        Figures are floors: gear and unrecognised items are not counted. Tabs are told apart by their contents.").weak());
    ui.add_space(6.0);
    let mut forget: Option<usize> = None;
    egui::ScrollArea::vertical().show(ui, |ui| {
        egui::Grid::new("wealth").striped(true).num_columns(6).spacing([16.0, 4.0]).show(ui, |ui| {
            for h in ["Tab (its top stack)", "Value", "Change", "Items", "Seen", ""] {
                ui.label(RichText::new(h).strong());
            }
            ui.end_row();
            for (i, tab) in tabs.iter().enumerate() {
                ui.label(&tab.label);
                ui.label(format!("{}{}", if tab.lower_bound { "\u{2265} " } else { "" }, pr.format_ex(tab.value_ex, unit)));
                let ch = tab.change_ex();
                if ch.abs() >= 0.05 {
                    let up = ch > 0.0;
                    ui.label(RichText::new(format!("{}{}", if up { "+" } else { "\u{2212}" }, pr.format_ex(ch.abs(), unit)))
                        .color(if up { egui::Color32::from_rgb(110, 210, 120) } else { egui::Color32::from_rgb(235, 95, 85) }));
                } else {
                    ui.label(RichText::new("\u{2013}").weak());
                }
                ui.label(format!("{} priced, {} not", tab.priced, tab.unpriced));
                ui.label(crate::zones::fmt_ago(now - tab.seen));
                if ui.small_button("forget").clicked() {
                    forget = Some(i);
                }
                ui.end_row();
            }
        });
        if tabs.is_empty() {
            ui.label("No tabs yet: open a stash tab in game (and keep the mouse off the grid for a moment).");
        }
    });
    ui.add_space(6.0);
    if !tabs.is_empty() && ui.button("Forget all tabs").clicked() {
        let mut w = sh.wealth.lock();
        w.forget_all();
        w.save_if_due(now, true);
    }
    if let Some(i) = forget {
        let mut w = sh.wealth.lock();
        w.forget(i);
        w.save_if_due(now, true);
    }
}

fn filter_tab(ui: &mut egui::Ui, sh: &Shared, c: &mut crate::config::Config, unit: &str) -> bool {
    let mut changed = false;
    let dir = crate::filter::game_dir();
    let exists = dir.as_ref().is_some_and(|d| d.join(crate::filter::FILE).is_file());
    ui.label("Builds LootLens.filter: your own filter with live market prices in front. Your filter itself is never changed.");
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.label("Hide currency stacks worth less than");
        changed |= ui.add(egui::DragValue::new(&mut c.filter_min_value).range(0.0..=100000.0).speed(0.1)).changed();
        egui::ComboBox::from_id_salt("filterunit").selected_text(c.filter_min_unit.clone()).width(60.0).show_ui(ui, |ui| {
            for u in ["ex", "c", "div"] {
                changed |= ui.selectable_value(&mut c.filter_min_unit, u.to_string(), u).changed();
            }
        });
    });
    changed |= ui.checkbox(&mut c.filter_auto, "keep it up to date when prices refresh").changed();
    ui.add_space(6.0);
    if ui.button(if exists { "Update LootLens.filter now" } else { "Create LootLens.filter" }).clicked() {
        *sh.cfg.write() = c.clone();
        let msg = match crate::filter::update(sh, true) {
            Ok(r) => format!("Filter written (built on \"{}\")", r.base),
            Err(e) => format!("Filter not written: {e}"),
        };
        c.filter_base = sh.cfg.read().filter_base.clone();
        sh.hud.lock().toast(msg);
        changed = true;
    }
    if exists {
        ui.label(RichText::new("In game: Options > Game > Item Filter, choose LootLens once. After an update, press reload there.").color(GOLD));
    }
    ui.separator();
    let Some(r) = sh.filter.lock().clone() else {
        ui.label(RichText::new("Nothing written yet in this session.").weak());
        return changed;
    };
    ui.label(format!("Built on \"{}\", prices in {}", r.base, unit));
    for (name, n) in &r.tiers {
        ui.label(format!("  {n} item types {name}"));
    }
    ui.label(format!("  {} unique bases always worth 1 div or more", r.uniques));
    ui.label(format!("  {} item types trade too little to judge: left to your filter", r.thin));
    ui.collapsing(format!("{} item types hidden when a single one drops", r.hidden.len()), |ui| {
        egui::ScrollArea::vertical().show(ui, |ui| ui.label(r.hidden.join(", ")));
    });
    changed
}

fn prices_tab(ui: &mut egui::Ui, sh: &Shared, unit: &str, st: &mut PriceUi) {
    let pr = &sh.prices;
    if st.rows.is_empty() || st.rows_at != pr.updated_at() {
        st.rows = pr.snapshot();
        st.rows_at = pr.updated_at();
    }
    ui.horizontal(|ui| {
        ui.label("Search");
        ui.add(egui::TextEdit::singleline(&mut st.search).desired_width(220.0).hint_text("item name"));
        for (i, name) in ["Search", "Rising 7d", "Falling 7d", "Most valuable"].iter().enumerate() {
            if ui.selectable_label(st.mode == i, *name).clicked() {
                st.mode = i;
            }
        }
    });
    let q = st.search.trim().to_lowercase();
    let reliable = |e: &&PriceEntry| e.volume >= if e.kind == PKind::Currency { THIN_EXCHANGE_DIV } else { 5.0 };
    let mut rows: Vec<&PriceEntry> = match st.mode {
        1 | 2 => st.rows.iter().filter(reliable).filter(|e| pr.to_exalted(e.divine) >= 1.0).collect(),
        3 => st.rows.iter().filter(|e| e.kind != PKind::UniqueBase).collect(),
        _ => st.rows.iter().filter(|e| !q.is_empty() && e.name.to_lowercase().contains(&q)).collect(),
    };
    match st.mode {
        1 => rows.sort_by(|a, b| b.change_7d.partial_cmp(&a.change_7d).unwrap()),
        2 => rows.sort_by(|a, b| a.change_7d.partial_cmp(&b.change_7d).unwrap()),
        _ => rows.sort_by(|a, b| b.divine.partial_cmp(&a.divine).unwrap()),
    }
    if st.mode != 0 && !q.is_empty() {
        rows.retain(|e| e.name.to_lowercase().contains(&q));
    }
    ui.label(RichText::new(match st.mode {
        1 | 2 => "Movers exclude thin-data items (under 10 div traded) and items under 1 ex, which swing wildly.",
        3 => "Highest-priced items first.",
        _ => "Type part of an item name. ⚠ marks prices based on little trading: treat them as rough.",
    }).weak());
    ui.add_space(4.0);
    egui::ScrollArea::vertical().show(ui, |ui| {
        egui::Grid::new("prices").striped(true).num_columns(5).spacing([16.0, 3.0]).show(ui, |ui| {
            for h in ["Item", "Price", "7 days", "Traded", "Type"] {
                ui.label(RichText::new(h).strong());
            }
            ui.end_row();
            for e in rows.iter().take(80) {
                ui.label(&e.name);
                ui.label(pr.format_ex(pr.to_exalted(e.divine), unit));
                let col = if e.change_7d > 0.5 { UP } else if e.change_7d < -0.5 { DOWN } else { Color32::GRAY };
                ui.label(RichText::new(format!("{:+.0}%", e.change_7d)).color(col));
                let thin = e.volume < if e.kind == PKind::Currency { THIN_EXCHANGE_DIV } else { 5.0 };
                let unit_txt = if e.kind == PKind::Currency { "div" } else { "listings" };
                let t = RichText::new(format!("{}{:.0} {unit_txt}", if thin { "⚠ " } else { "" }, e.volume));
                ui.label(if thin { t.color(WARN) } else { t });
                ui.label(RichText::new(&e.category).weak());
                ui.end_row();
            }
        });
        if rows.is_empty() && (st.mode != 0 || !q.is_empty()) {
            ui.label("Nothing matches.");
        }
    });
}

impl eframe::App for OptionsHost {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.sh.options_req.swap(false, Ordering::AcqRel) {
            self.show_options.store(true, Ordering::Release);
        }
        // put the question once per start, and never over the game
        if !self.asked && !self.sh.test_mode && self.sh.cfg.read().share_reports.is_none() && self.started.elapsed() > Duration::from_secs(2) {
            let playing = self.sh.game.read().hwnd.is_some_and(|h| crate::win::foreground() == h);
            if !playing {
                self.asked = true;
                self.show_options.store(true, Ordering::Release);
            }
        }
        if self.sh.stopping() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        self.options_window(ctx);
        ctx.request_repaint_after(Duration::from_millis(60));
    }
}
