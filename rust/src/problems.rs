//! Automatic problem reports: notice readings that are probably wrong and keep what is needed to fix them.
//!
//! Signs of a misreading, checked while playing:
//! - a line that is nearly, but not quite, an item name; a stack size that cannot be read; a pile taken for tooltips
//! - the same label read with two stack sizes; a stack that turned out bigger after it was counted
//! - a tooltip that stays without a price; modifiers or stash numbers that could not be read
//! - Ctrl+C on an item: its text is exact, so it is compared with what was read from the screen
//!
//! Each finding is reported once per session with the whole frame (JPEG), an exact crop (PNG) and every line read
//! (JSON), in `~/.lootlens/reports/<session>/`, next to a readable `report.md`. These files stay on the computer (what
//! may be sent is in share.rs); the oldest pictures go first when the folder passes [`MAX_BYTES`].

use crossbeam_channel::{Sender, bounded};
use regex::Regex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use crate::clientlog::CopiedItem;
use crate::matcher::{Detection, ItemMatcher, Kind, in_capitals, is_property_line, normalize, ratio100};
use crate::ocr::OcrLine;
use crate::pipeline::FrameResult;
use crate::shared::FullFrame;
use crate::smart::GearText;
use crate::stash::CellMark;
use crate::style::label_colors;
use crate::trade::stat_template;
use crate::win::Rect4;

const MAX_BYTES: u64 = 200_000_000;
const PER_KIND: usize = 10; // per session
const PER_SESSION: usize = 40;
const FORGET_S: f64 = 1.5; // a sign that is gone this long starts over
const SAVE_EVERY_S: f64 = 20.0; // the counts in the report

/// What each kind means, for the report.
const KINDS: &[(&str, &str)] = &[
    ("copy", "Ctrl+C text differs from what was read"),
    ("late-stack", "stack counted too small at first"),
    ("stack-size", "stack size not readable"),
    ("flicker", "stack size changes between readings"),
    ("pile", "labels taken for tooltips"),
    ("near-miss", "almost an item name"),
    ("no-price", "tooltip stays without a price"),
    ("unread-mods", "modifiers not read"),
    ("stash", "stash or inventory cells not read"),
];

/// A sign that something was misread.
#[derive(Clone, Debug, PartialEq)]
pub struct Suspicion {
    pub kind: &'static str,
    pub what: String,
    pub key: String,          // the same problem, whatever this frame made of its letters
    pub rect: Option<Rect4>,  // where, in frame pixels
    pub after_s: f64,         // believed when it has been there this long (0 = at once)
}

impl Suspicion {
    pub fn new(kind: &'static str, what: String, rect: Option<Rect4>, after_s: f64) -> Self {
        Self { kind, key: what.clone(), what, rect, after_s }
    }

    pub fn same_as(mut self, key: &str) -> Self {
        self.key = key.to_string();
        self
    }
}

fn rect_of(l: &OcrLine) -> Option<Rect4> {
    Some((l.x, l.y, l.w, l.h))
}

// ------------------------------------------------------------------ signs in one frame
static LOST_QTY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\W*[A-Za-z]{0,2}[xX]\s+\S").unwrap());

/// Is there room for a stack size in front of this name? A label is a plain box with its text in the middle, so when
/// the box goes on much further to the left of the text than to the right, something there was not read.
fn room_before(f: &FullFrame, l: &OcrLine) -> bool {
    let px = |x: i32, y: i32| { let i = ((y * f.w + x) * 4) as usize; [f.data[i] as i32, f.data[i + 1] as i32, f.data[i + 2] as i32] };
    let unit = 23.0 * f.h as f32 / 1440.0; // height of a capital
    let far = (6.0 * unit) as i32;
    // the rows just above and below the letters show nothing but the box
    let rows = [l.y - 3, l.y - 5, l.y + l.h + 3, l.y + l.h + 5];
    let wide = rows.iter().filter(|y| (0..f.h).contains(*y) && l.x >= 0 && l.x + l.w < f.w).filter(|&&y| {
        let mid = px(l.x + l.w / 2, y);
        let same = |x: &i32| (0..f.w).contains(x) && px(*x, y).iter().zip(mid).all(|(a, b)| (a - b).abs() <= 24);
        if !(l.x..l.x + l.w).all(|x| same(&x)) {
            return false;
        }
        let left = (1..=far).take_while(|d| same(&(l.x - d))).count() as i32;
        let right = (1..=far).take_while(|d| same(&(l.x + l.w + d))).count() as i32;
        left < far && (left - right) as f32 > 1.2 * unit // an endless box is no label
    }).count();
    wide >= 2
}

/// Finds near misses. Every text is judged once, so a line that stays on screen costs nothing.
#[derive(Default)]
pub struct Judge {
    seen: HashMap<String, Option<(String, f32)>>,
}

impl Judge {
    /// `base_of`: the base type named in a text. Gear is no near miss (the trade site's list has currency in it too).
    pub fn in_frame(&mut self, f: &FullFrame, fr: &FrameResult, m: &ItemMatcher, base_of: &dyn Fn(&str) -> Option<String>) -> Vec<Suspicion> {
        let mut out = vec![];
        for d in fr.dets.iter().filter(|d| d.qty == 1 && d.kind == Kind::Ground && d.name != "Gold" && (LOST_QTY.is_match(&d.line.text) || room_before(f, &d.line))) {
            out.push(Suspicion::new("stack-size", format!("{:?} counted as 1x {}", d.line.text, d.name), rect_of(&d.line), 0.6).same_as(&d.name));
        }
        // the game shows two tooltips at most, each with a name and a base type
        let tips: Vec<&Detection> = fr.dets.iter().filter(|d| d.kind == Kind::Hover).collect();
        if tips.len() > 4 {
            out.push(Suspicion::new("pile", format!("{} labels read as tooltips", tips.len()), rect_of(&tips[0].line), 0.6).same_as(""));
        }
        if self.seen.len() > 5000 {
            self.seen.clear();
        }
        for l in fr.lines.iter().filter(|l| (8..=45).contains(&l.text.chars().count()) && in_capitals(&l.text) && !is_property_line(&l.text)) {
            let near = self.seen.entry(l.text.clone()).or_insert_with(|| m.near_miss(&l.text).filter(|_| base_of(&l.text).is_none_or(|b| m.has(&b))));
            // monsters, areas and menus are written in capitals too, but only a label has a box around it
            if let Some((name, score)) = near.as_ref().filter(|_| in_a_box(f, l)) {
                out.push(Suspicion::new("near-miss", format!("{:?} is {score:.0}% {name}", l.text), rect_of(l), 0.6).same_as(name));
            }
        }
        out
    }
}

fn in_a_box(f: &FullFrame, l: &OcrLine) -> bool {
    label_colors(&f.data, f.w, f.h, l.x, l.y, l.w, l.h).is_some_and(|(back, _)| crate::edges::label(&f.data, f.w, f.h, (l.x, l.y, l.w, l.h), back).is_some())
}

/// A tooltip with an item level but no price: its first line.
pub fn unpriced_tooltip(lines: &[OcrLine]) -> Option<Suspicion> {
    let lvl = lines.iter().find(|l| l.text.to_lowercase().contains("item level"))?;
    let top = lines.iter().filter(|l| l.y <= lvl.y && lvl.y - l.y < 14 * lvl.h && (l.cx() - lvl.cx()).abs() < 2.0 * lvl.h as f32).min_by_key(|l| l.y)?;
    // longer than the hover delay plus a search
    Some(Suspicion::new("no-price", format!("{:?}", top.text), rect_of(top), 5.0).same_as(&normalize(&top.text)))
}

/// Stack numbers in the stash and the bags that could not be read.
pub fn unread_cells(marks: &[CellMark]) -> Option<Suspicion> {
    let bad: Vec<&CellMark> = marks.iter().filter(|m| m.count == crate::digits::Count::Unreadable && crate::digits::supported(m.size)).collect();
    let first = bad.first()?;
    let names: Vec<String> = bad.iter().take(4).map(|m| format!("{} (row {}, column {})", m.name, m.row + 1, m.col + 1)).collect();
    let more = if bad.len() > 4 { format!(" and {} more", bad.len() - 4) } else { String::new() };
    Some(Suspicion::new("stash", format!("stack size of {}{more}", names.join(", ")), Some((first.x as i32, first.y as i32, first.size as i32, first.size as i32)), 1.0))
}

// ------------------------------------------------------------------ Ctrl+C against the screen
/// How a stackable item was read compared to its copied text. Empty: right.
pub fn compare_stack(c: &CopiedItem, dets: &[Detection], cell: Option<&CellMark>) -> Vec<String> {
    let mut out = vec![];
    let tips: Vec<&Detection> = dets.iter().filter(|d| d.kind == Kind::Hover).collect();
    match tips.iter().find(|d| d.name == c.name) {
        Some(d) if d.qty != c.qty => out.push(format!("tooltip read as {}x, it is {}x {}", d.qty, c.qty, c.name)),
        Some(_) => {}
        None => out.push(match tips.first() {
            Some(d) => format!("tooltip read as {}, it is {}", d.name, c.name),
            None => format!("tooltip of {} not read", c.name),
        }),
    }
    if let Some(m) = cell {
        if m.name != c.name {
            out.push(format!("picture taken for {}, it is {}", m.name, c.name));
        }
        if m.qty != c.qty {
            out.push(format!("number in its cell read as {}, it is {}", m.qty, c.qty));
        }
    }
    out
}

/// How a piece of gear was read compared to its copied text.
pub fn compare_gear(c: &GearText, read: Option<&GearText>) -> Vec<String> {
    let Some(r) = read else { return vec![format!("tooltip of {} not read", c.name)] };
    let mut out = vec![];
    if ratio100(&normalize(&c.name), &normalize(&r.name)) < 90.0 {
        out.push(format!("name read as {:?}, it is {:?}", r.name, c.name));
    }
    if normalize(&c.base) != normalize(&r.base) {
        out.push(format!("base type read as {:?}, it is {:?}", r.base, c.base));
    }
    if c.corrupted != r.corrupted {
        out.push(format!("read as {}corrupted", if r.corrupted { "" } else { "not " }));
    }
    // a long modifier may span several lines on screen
    let on_screen: Vec<(String, Vec<f64>)> = (1..=3).flat_map(|n| r.mods.windows(n)).map(|w| stat_template(&crate::smart::clean_mod(&w.join(" ")))).collect();
    for m in c.mods.iter().filter(|m| m.contains(|ch: char| ch.is_ascii_digit())) {
        let (norm, nums) = stat_template(m);
        match on_screen.iter().map(|s| (ratio100(&norm, &s.0), s)).max_by(|a, b| a.0.partial_cmp(&b.0).unwrap()) {
            Some((score, s)) if score >= 85.0 => {
                if s.1.len() == nums.len() && s.1 != nums {
                    out.push(format!("{m:?} read with {:?}", s.1));
                }
            }
            _ => out.push(format!("{m:?} not read")),
        }
    }
    out
}

// ------------------------------------------------------------------ the report
struct Entry {
    n: usize,
    at: String,
    zone: String,
    sus: Suspicion,
    picture: Option<String>, // the whole frame, shared by everything found in it
}

struct Job {
    stem: PathBuf,
    frame: FullFrame,
    crops: Vec<(PathBuf, Rect4)>,
    info: Value,
}

pub struct Reporter {
    dir: PathBuf,
    session: String,
    about: String,
    tx: Sender<Job>,
    waiting: HashMap<(&'static str, String), (f64, f64)>, // first and last seen
    known: HashSet<(&'static str, String)>,
    entries: Vec<Entry>,
    skipped: usize, // beyond the limits
    pub scans: u64,
    pub drops: u64,
    pub copies: (u64, u64), // checked, right
    saved_at: f64,
}

impl Reporter {
    /// Reports go to `root/<session>`; nothing is written before there is something to say.
    pub fn new(root: PathBuf, session: String) -> Self {
        let (tx, rx) = bounded::<Job>(3);
        let dir = root.join(&session);
        std::thread::spawn(move || {
            for j in rx {
                write_pictures(&j);
                keep_below(&root, MAX_BYTES);
            }
        });
        Self { dir, session, about: String::new(), tx, waiting: HashMap::new(), known: HashSet::new(), entries: vec![], skipped: 0, scans: 0, drops: 0, copies: (0, 0), saved_at: 0.0 }
    }

    pub fn default_root() -> PathBuf {
        crate::util::app_dir().join("reports")
    }

    pub fn found(&self) -> usize {
        self.entries.len()
    }

    /// Which signs are new and have lasted long enough to be believed?
    pub fn due(&mut self, signs: Vec<Suspicion>, now: f64) -> Vec<Suspicion> {
        self.waiting.retain(|_, t| now - t.1 <= FORGET_S);
        let mut out = vec![];
        for s in signs {
            let key = (s.kind, s.key.clone());
            if self.known.contains(&key) {
                continue;
            }
            let t = self.waiting.entry(key.clone()).or_insert((now, now));
            t.1 = now;
            if now - t.0 < s.after_s {
                continue;
            }
            self.waiting.remove(&key);
            self.known.insert(key);
            let same = self.entries.iter().map(|e| e.sus.kind).chain(out.iter().map(|o: &Suspicion| o.kind)).filter(|k| *k == s.kind).count();
            if same >= PER_KIND || self.entries.len() + out.len() >= PER_SESSION {
                self.skipped += 1;
            } else {
                out.push(s);
            }
        }
        out
    }

    /// Keep the evidence for what was found in one frame. The pictures are written by another thread, or left out while it is busy.
    pub fn save(&mut self, found: Vec<Suspicion>, frame: &FullFrame, at: String, zone: String, info: Value) {
        let Some(first) = found.first() else { return };
        let name = |i: usize, s: &Suspicion| format!("{:02}-{}", self.entries.len() + 1 + i, s.kind);
        let stem = name(0, first);
        let crops = found.iter().enumerate().filter_map(|(i, s)| Some((self.dir.join(name(i, s) + ".png"), s.rect?))).collect();
        let _ = std::fs::create_dir_all(&self.dir);
        let copy = FullFrame { data: frame.data.clone(), w: frame.w, h: frame.h };
        let picture = self.tx.try_send(Job { stem: self.dir.join(&stem), frame: copy, crops, info }).is_ok().then(|| stem + ".jpg");
        for sus in found {
            let n = self.entries.len() + 1;
            log::info!("problem report {n}: {}: {}", sus.kind, sus.what);
            self.entries.push(Entry { n, at: at.clone(), zone: zone.clone(), sus, picture: picture.clone() });
        }
        self.saved_at = 0.0;
    }

    /// The last word before the program ends.
    pub fn finish(&mut self) {
        self.saved_at = 0.0;
        let about = self.about.clone();
        self.write_if_due(&about, SAVE_EVERY_S);
    }

    /// Write the report when it has news, and its counts once a minute.
    pub fn write_if_due(&mut self, about: &str, now: f64) {
        if now - self.saved_at < SAVE_EVERY_S || (self.entries.is_empty() && self.copies.0 == 0) {
            return;
        }
        self.saved_at = now;
        self.about = about.to_string();
        let _ = std::fs::create_dir_all(&self.dir);
        if let Err(e) = std::fs::write(self.dir.join("report.md"), self.text()) {
            log::warn!("problem report not written: {e}");
        }
    }

    fn text(&self) -> String {
        let mut t = format!("# LootLens problem report {}\n\n{}\n\n", self.session, self.about);
        let _ = writeln!(t, "Screens read: {}. Drops counted: {}. Ctrl+C checks: {}, right: {}.", self.scans, self.drops, self.copies.0, self.copies.1);
        let _ = writeln!(t, "Problems: {}{}.", self.entries.len(), if self.skipped > 0 { format!(", and {} more like them that were not saved", self.skipped) } else { String::new() });
        for (kind, meaning) in KINDS {
            let mut rows = self.entries.iter().filter(|e| e.sus.kind == *kind).peekable();
            if rows.peek().is_none() {
                continue;
            }
            let _ = writeln!(t, "\n## {meaning} ({kind})\n");
            for e in rows {
                let zone = if e.zone.is_empty() { String::new() } else { format!(", {}", e.zone) };
                let _ = writeln!(t, "- {} ({}{zone}): {}{}", e.n, e.at, e.sus.what, e.picture.as_ref().map_or(" [no picture]".to_string(), |p| format!(" [{p}]")));
            }
        }
        t
    }
}

pub fn rgb(f: &FullFrame, (x, y, w, h): Rect4) -> Option<image::RgbImage> {
    let mut out = Vec::with_capacity((w * h * 3) as usize);
    for r in y..y + h {
        let row = &f.data[((r * f.w + x) * 4) as usize..((r * f.w + x + w) * 4) as usize];
        out.extend(row.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]));
    }
    image::RgbImage::from_raw(w as u32, h as u32, out)
}

fn write_pictures(j: &Job) {
    let f = &j.frame;
    if let (Some(img), Ok(out)) = (rgb(f, (0, 0, f.w, f.h)), std::fs::File::create(j.stem.with_extension("jpg"))) {
        let _ = image::codecs::jpeg::JpegEncoder::new_with_quality(std::io::BufWriter::new(out), 92).encode_image(&img);
    }
    // JPEG blurs small digits, so the spot itself is kept exactly
    for (path, (x, y, w, h)) in &j.crops {
        let (x, y, w, h) = (*x, *y, *w, *h);
        let (x0, y0) = ((x - 160).clamp(0, f.w), (y - 60).clamp(0, f.h));
        let (x1, y1) = ((x + w + 160).clamp(0, f.w), (y + h + 60).clamp(0, f.h));
        if x1 > x0 && y1 > y0 {
            if let Some(img) = rgb(f, (x0, y0, x1 - x0, y1 - y0)) {
                let _ = img.save(path);
            }
        }
    }
    let _ = std::fs::write(j.stem.with_extension("json"), serde_json::to_string_pretty(&j.info).unwrap_or_default());
}

/// Delete the oldest evidence until the folder is below `max` bytes. The reports themselves are small and stay.
fn keep_below(root: &Path, max: u64) {
    let list = |p: &Path| std::fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>();
    let mut files: Vec<(PathBuf, u64)> = list(root).iter().filter(|p| p.is_dir()).flat_map(|d| list(d))
        .filter_map(|p| Some((p.clone(), std::fs::metadata(&p).ok()?.len()))).collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    files.retain(|f| f.0.extension().is_some_and(|e| e == "jpg" || e == "png" || e == "json"));
    files.sort(); // folders are named by time, files by number
    for (p, size) in files {
        if total <= max {
            break;
        }
        if std::fs::remove_file(&p).is_ok() {
            total -= size;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::Style;

    fn det(name: &str, qty: u32, kind: Kind, text: &str) -> Detection {
        Detection { name: name.into(), qty, score: 100.0, line: OcrLine::new(text, 500, 500, 200, 23), kind, style: Style::Other }
    }

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lootlens-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn signs_in_a_frame() {
        let m = ItemMatcher::new(&["Exalted Orb", "Greater Regal Orb", "Chaos Orb"].map(String::from), 86.0);
        let lines = ["GREATFR RECAL 0RB", "X CHAOS ORB", "THE TRIALMASTER", "WAXED JACKET", "Greatfr Recal Orb"].iter().enumerate().map(|(i, t)| OcrLine::new(t, 500, 11 + 100 * i as i32, 200, 23)).collect();
        let fr = FrameResult { dets: vec![det("Chaos Orb", 1, Kind::Ground, "X CHAOS ORB"), det("Chaos Orb", 8, Kind::Ground, "8X CHAOS ORB")], lines, ocr_ms: 0.0, market: false };
        // a yellow label with black letters around every line
        let mut f = FullFrame { data: vec![0; 1000 * 700 * 4], w: 1000, h: 700 };
        for i in 0..5 {
            for (y, x) in (100 * i..100 * i + 45).flat_map(|y| (490..712).map(move |x| (y, x))) {
                let letter = (111 + 100 * (i - 1)..134 + 100 * (i - 1)).contains(&y) && (500..700).contains(&x) && x % 10 < 4;
                f.data[((y * f.w + x) * 4) as usize..][..3].copy_from_slice(&if letter { [0, 0, 0] } else { [90, 230, 240] });
            }
        }
        let got = Judge::default().in_frame(&f, &fr, &m, &|_| Some("Chaos Orb".into()));
        assert_eq!(got.iter().map(|s| s.kind).collect::<Vec<_>>(), ["stack-size", "near-miss"]);
        assert!(got[1].what.contains("Greater Regal Orb"));
        assert!(Judge::default().in_frame(&f, &fr, &m, &|_| Some("Waxed Jacket".into())).len() == 1);
        // the same words without a box: a monster, an area or a menu
        let blank = FullFrame { data: vec![0; 1000 * 700 * 4], ..f };
        assert!(Judge::default().in_frame(&blank, &fr, &m, &|_| Some("Chaos Orb".into())).len() == 1);
    }

    #[test]
    fn a_lost_stack_number_leaves_room_in_the_label() {
        // a red box from 100 to 400 on a dark frame
        let mut f = FullFrame { data: vec![10; 1000 * 1440 * 4], w: 1000, h: 1440 };
        for y in 200..248 {
            for x in 100..400 {
                f.data[((y * f.w + x) * 4) as usize + 2] = 220;
            }
        }
        assert!(!room_before(&f, &OcrLine::new("20X CHAOS ORB", 120, 212, 260, 23)));
        assert!(room_before(&f, &OcrLine::new("CHAOS ORB", 190, 212, 190, 23)));
        assert!(!room_before(&f, &OcrLine::new("CHAOS ORB", 600, 212, 190, 23))); // no box at all
    }

    #[test]
    fn a_partly_hidden_name_is_a_near_miss() {
        let m = ItemMatcher::new(&["Citaqualotl's Soul Core of Foulness", "Exalted Orb"].map(String::from), 86.0);
        assert!(m.near_miss("TL S SOUL ORE OF FOULNESS").is_some());
        let m = ItemMatcher::new(&["The Trialmaster's Reliquary Key", "Greater Regal Orb"].map(String::from), 86.0);
        assert!(m.near_miss("THE TRIALMASTER").is_none());
        assert_eq!(m.near_miss("GI EATI R REGAL ORB").map(|n| n.0), Some("Greater Regal Orb".to_string()));
    }

    #[test]
    fn a_sign_is_reported_once_and_only_if_it_lasts() {
        let mut r = Reporter::new(temp("due"), "s".into());
        let sign = |what: &str, after| vec![Suspicion::new("near-miss", what.into(), None, after)];
        assert!(r.due(sign("a", 0.6), 0.0).is_empty());
        assert!(r.due(sign("a", 0.6), 5.0).is_empty()); // gone in between: starts over
        assert!(r.due(sign("a", 0.6), 5.4).is_empty());
        assert_eq!(r.due(sign("a", 0.6), 5.8).len(), 1);
        assert!(r.due(sign("a", 0.6), 9.0).is_empty());
        assert_eq!(r.due(sign("b", 0.0), 9.0).len(), 1); // believed at once
    }

    #[test]
    fn copied_text_is_the_answer_key() {
        let c = CopiedItem { item_class: "Stackable Currency".into(), rarity: "Currency".into(), name: "Chaos Orb".into(), base: "Chaos Orb".into(), qty: 20 };
        assert!(compare_stack(&c, &[det("Chaos Orb", 20, Kind::Hover, "")], None).is_empty());
        assert_eq!(compare_stack(&c, &[det("Chaos Orb", 2, Kind::Hover, "")], None), ["tooltip read as 2x, it is 20x Chaos Orb"]);
        assert_eq!(compare_stack(&c, &[det("Chaos Orb", 20, Kind::Ground, "")], None), ["tooltip of Chaos Orb not read"]);

        let gear = |name: &str, mods: &[&str]| GearText { name: name.into(), base: "Iron Ring".into(), mods: mods.iter().map(|s| s.to_string()).collect(), ..Default::default() };
        let real = gear("Gale Loop", &["+39 to maximum Life", "+20% to Fire Resistance"]);
        assert!(compare_gear(&real, Some(&gear("GALE LOOP", &["+39 TO MAXIMUM LIFE", "+20(15-20)% TO FIRE RESISTANCE"]))).is_empty());
        let diff = compare_gear(&real, Some(&gear("GALE LOOP", &["+89 TO MAXIMUM LIFE"])));
        assert_eq!(diff, ["\"+39 to maximum Life\" read with [89.0]", "\"+20% to Fire Resistance\" not read"]);
    }

    #[test]
    fn evidence_is_written_and_old_pictures_make_room() {
        let root = temp("reports");
        let mut r = Reporter::new(root.clone(), "20261223-000000".into());
        let frame = FullFrame { data: vec![90; 400 * 300 * 4], w: 400, h: 300 };
        let sus = r.due(vec![Suspicion::new("stack-size", "OX EXALTED ORB".into(), Some((380, 290, 60, 23)), 0.0)], 1.0); // partly outside
        r.save(sus, &frame, "00:00:01".into(), "The Trial of Chaos".into(), serde_json::json!({"lines": []}));
        r.write_if_due("v", 100.0);
        let dir = root.join("20261223-000000");
        for _ in 0..200 {
            if dir.join("01-stack-size.json").exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(image::open(dir.join("01-stack-size.png")).map(|i| (i.width(), i.height())).unwrap(), (180, 70));
        let text = std::fs::read_to_string(dir.join("report.md")).unwrap();
        assert!(text.contains("OX EXALTED ORB [01-stack-size.jpg]") && text.contains("The Trial of Chaos"));
        keep_below(&root, 0);
        assert!(dir.join("report.md").exists() && !dir.join("01-stack-size.jpg").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
