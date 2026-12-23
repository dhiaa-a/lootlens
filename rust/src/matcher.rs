//! Turn noisy OCR lines into known item names, stack sizes and gold amounts.

use regex::Regex;
use std::collections::HashMap;
use std::sync::LazyLock;

use crate::ocr::OcrLine;
use crate::style::Style;

static QTY_PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\W*(\d{1,4})\s*[xX×]\s*(.+)$").unwrap());
static QTY_SUFFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(.+?)\s*[xX×]\s*(\d{1,4})\s*$").unwrap());
static GOLD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^\s*(\d[\dOoIlSsBAZz,.\s]{0,9})\s*g[o0]ld\W*$").unwrap());
static STACK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)stack\s*size\s*[:;.]?\s*([\d,.]+)\s*/\s*([\d,.]+)").unwrap());
static STACK_NO_SLASH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)stack\s*size\s*[:;.]?\s*(\d{4,})\s*$").unwrap());
static PROPERTY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)[:：]|\b(requires|item level|level \d|right click|can be|socket|place into|stack size|quality|limited to|charges|reload|attacks? per)\b",
    )
    .unwrap()
});

pub fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_space = true;
    for c in text.chars() {
        let c = match c {
            '’' | '`' => '\'',
            c => c,
        };
        if c.is_ascii_alphanumeric() || c == '\'' {
            out.push(c.to_ascii_lowercase());
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim_end().to_string()
}

/// Levenshtein-style similarity, 0..100 (rapidfuzz `fuzz.ratio`).
pub fn ratio100(a: &str, b: &str) -> f64 {
    rapidfuzz::fuzz::ratio(a.chars(), b.chars()) * 100.0
}

fn digit_fix(c: char) -> char {
    match c {
        'O' | 'o' => '0',
        'I' | 'l' => '1',
        'S' | 's' => '5',
        'B' => '8',
        'A' => '4',
        'Z' | 'z' => '2',
        c => c,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Kind {
    #[default]
    Ground,
    Hover,
}

#[derive(Clone, Debug)]
pub struct Detection {
    pub name: String, // canonical item name, or "Gold"
    pub qty: u32,
    pub score: f32,
    pub line: OcrLine,
    pub kind: Kind,
    pub style: Style,
}

pub struct ItemMatcher {
    min_score: f64,
    canon: Vec<(String, String, usize)>, // normalised, canonical, char length
}

/// The game prints item names in capitals, on labels and as titles of tooltips. Chat, quests and lists (the
/// currency exchange, rewards of an expedition) use small letters: an item named there is not one you see.
pub fn in_capitals(text: &str) -> bool {
    let (up, low) = (text.chars().filter(|c| c.is_uppercase()).count(), text.chars().filter(|c| c.is_lowercase()).count());
    up >= 5 * low
}

impl ItemMatcher {
    pub fn new(names: &[String], min_score: f64) -> Self {
        let mut seen: HashMap<String, String> = HashMap::new();
        for n in names {
            seen.entry(normalize(n)).or_insert_with(|| n.clone());
        }
        let mut canon: Vec<_> = seen.into_iter().map(|(norm, name)| { let l = norm.chars().count(); (norm, name, l) }).collect();
        canon.sort();
        Self { min_score, canon }
    }

    pub fn len(&self) -> usize {
        self.canon.len()
    }

    pub fn has(&self, name: &str) -> bool {
        let norm = normalize(name);
        self.canon.iter().any(|c| c.0 == norm)
    }

    /// (canonical name, qty, score) for one OCR line.
    pub fn match_text(&self, text: &str) -> Option<(String, u32, f32)> {
        let raw = text.trim();
        if raw.chars().count() < 3 {
            return None;
        }
        if let Some(g) = GOLD.captures(raw) {
            let digits: String = g[1].chars().map(digit_fix).filter(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = digits.parse::<u32>() {
                return Some(("Gold".into(), n, 100.0));
            }
        }
        let (mut qty, mut name) = (1u32, raw.to_string());
        if let Some(m) = QTY_PREFIX.captures(raw) {
            qty = m[1].parse().unwrap_or(1);
            name = m[2].to_string();
        } else if let Some(m) = QTY_SUFFIX.captures(raw) {
            if !m[1].trim().to_lowercase().ends_with("level") {
                qty = m[2].parse().unwrap_or(1);
                name = m[1].to_string();
            }
        }
        let norm = normalize(&name);
        let nlen = norm.chars().count();
        if nlen < 4 || self.canon.is_empty() {
            return None;
        }
        let mut best: Option<(f64, &(String, String, usize))> = None;
        for c in &self.canon {
            // cheap length prefilter: a ratio >= 86 needs similar lengths
            let lim = (nlen.max(c.2) as f64 * 0.25).max(3.0);
            if (c.2 as f64 - nlen as f64).abs() > lim {
                continue;
            }
            let s = ratio100(&norm, &c.0);
            if s >= self.min_score && best.is_none_or(|b| s > b.0) {
                best = Some((s, c));
            }
        }
        best.map(|(s, c)| (c.1.clone(), qty.max(1), s as f32))
    }

    /// Lines worth a closer look: item names that can have a stack size but show none, and rows of several labels
    /// that were read as one line.
    pub fn doubtful(&self, l: &OcrLine) -> bool {
        if l.text.chars().count() > 60 || stack_size(&l.text).is_some() {
            return false;
        }
        match self.match_text(&l.text) {
            Some((name, qty, _)) => qty <= 1 && name != "Gold" && !name.contains("(Level"),
            None => l.gap as f32 >= crate::ocr::LABEL_GAP * l.h as f32 && l.text.chars().count() >= 8 && !is_property_line(&l.text),
        }
    }

    /// A line that is no item, but two or more item names in a row, as separate lines. (The border between two labels
    /// is often read as a letter, so the space between them does not show it.)
    fn split_row(&self, l: OcrLine) -> Vec<OcrLine> {
        let clear = |t: &str| self.match_text(t).is_some_and(|m| m.2 >= 90.0);
        if self.match_text(&l.text).is_some() {
            return vec![l];
        }
        let total = l.text.chars().count().max(1) as i32;
        for (i, _) in l.text.match_indices(' ') {
            let (a, b) = (&l.text[..i], &l.text[i + 1..]);
            if !clear(a) {
                continue;
            }
            // widths by share of the letters
            let (n, m) = (a.chars().count() as i32, b.chars().count() as i32);
            let rest = OcrLine::new(b, l.x + l.w * (n + 1) / total, l.y, l.w * m / total, l.h);
            let rest = self.split_row(rest);
            if rest.iter().all(|r| clear(&r.text)) {
                let mut out = vec![OcrLine::new(a, l.x, l.y, l.w * n / total, l.h)];
                out.extend(rest);
                return out;
            }
        }
        vec![l]
    }

    /// Use what a closer look at `l` found, where it is at least as good.
    pub fn improve(&self, l: OcrLine, closer: Vec<OcrLine>) -> Vec<OcrLine> {
        let was = self.match_text(&l.text);
        let found: Vec<OcrLine> = closer.into_iter().flat_map(|c| self.split_row(c)).filter(|c| {
            let inside = (c.x + c.w).min(l.x + l.w) - c.x.max(l.x);
            inside * 2 > c.w.min(l.w) && match (self.match_text(&c.text), &was) {
                (Some(m), Some(w)) => (m.0 == w.0 && m.1 >= w.1) || m.2 > w.2,
                (Some(m), None) => m.2 >= 90.0,
                _ => false,
            }
        }).collect();
        if found.is_empty() { vec![l] } else { found }
    }

    /// The item name that `text` nearly is: too far off to be accepted, too close to be anything else.
    pub fn near_miss(&self, text: &str) -> Option<(String, f32)> {
        const CLOSE: f64 = 74.0;
        const PART: f64 = 86.0;
        if self.match_text(text).is_some() {
            return None;
        }
        let raw = text.trim();
        let norm = normalize(QTY_PREFIX.captures(raw).map_or(raw, |m| m.get(2).unwrap().as_str()));
        let n = norm.chars().count();
        if n < 8 {
            return None;
        }
        // a label may be partly hidden: the end of a longer name (not the start: "The Trialmaster" is a boss with a key
        // named after him)
        let part = |name: &str| {
            let all: Vec<char> = name.chars().collect();
            ratio100(&norm, &all[all.len() - n..].iter().collect::<String>())
        };
        let score = |c: &(String, String, usize)| if c.2.abs_diff(n) <= n / 4 { ratio100(&norm, &c.0) } else if n >= 14 && c.2 > n { part(&c.0) - (PART - CLOSE) } else { 0.0 };
        self.canon.iter().map(|c| (score(c), c)).filter(|(s, _)| *s >= CLOSE).max_by(|a, b| a.0.partial_cmp(&b.0).unwrap()).map(|(s, c)| (c.1.clone(), s as f32))
    }

    /// Match all lines and classify each as a ground label or a hover tooltip.
    /// Tooltips are priced but never counted as drops.
    pub fn detect(&self, lines: &[OcrLine]) -> Vec<Detection> {
        let stacks: Vec<(&OcrLine, u32)> = lines
            .iter()
            .filter_map(|l| {
                stack_size(&l.text).map(|n| (l, n))
            })
            .collect();
        let mut out = Vec::new();
        for (i, ln) in lines.iter().enumerate() {
            if stack_size(&ln.text).is_some() {
                continue;
            }
            let Some((name, mut qty, score)) = self.match_text(&ln.text) else { continue };
            let mut kind = Kind::Ground;
            for (st, n) in &stacks {
                let below = (0.0..=(6.0 * ln.h as f32).max(160.0)).contains(&((st.y - ln.y) as f32));
                let aligned = (st.cx() - ln.cx()).abs() <= (st.w.max(ln.w) as f32).max(200.0);
                if below && aligned {
                    kind = Kind::Hover;
                    qty = (*n).max(1);
                    break;
                }
            }
            if kind == Kind::Ground && looks_like_tooltip(i, lines, &|t| self.match_text(t).is_some()) {
                kind = Kind::Hover;
            }
            out.push(Detection { name, qty, score, line: ln.clone(), kind, style: Style::Other });
        }
        out
    }
}

/// "STACK SIZE: 14/300" -> 14. The slash is sometimes read as a 1 ("2/20" -> "2120"); the game always prints
/// the maximum, so a number without a slash is taken apart at a "1" followed by a usual maximum.
fn stack_size(text: &str) -> Option<u32> {
    if let Some(s) = STACK.captures(text) {
        return s[1].chars().filter(|c| c.is_ascii_digit()).collect::<String>().parse().ok();
    }
    let s = STACK_NO_SLASH.captures(text)?;
    ["10", "20", "30", "40", "50", "100", "300", "500", "1000", "5000"].iter()
        .find_map(|max| s[1].strip_suffix(max)?.strip_suffix('1')?.parse().ok().filter(|&n| n > 0))
}

/// Values often arrive apart from their label: "STACK SIZE:" and, right next to it, "14/300". Put them together.
pub fn join_split(mut lines: Vec<OcrLine>) -> Vec<OcrLine> {
    let mut i = 0;
    while i < lines.len() {
        let l = &lines[i];
        let next = l.text.trim_end().ends_with(':').then(|| lines.iter().position(|r| {
            let gap = r.x - (l.x + l.w);
            (0..=l.h * 2).contains(&gap) && (r.cy() - l.cy()).abs() < 0.6 * l.h as f32 && r.text.starts_with(|c: char| c.is_ascii_digit() || c == '+')
        })).flatten();
        if let Some(j) = next {
            let (l, r) = (&lines[i], &lines[j]);
            let (y, bottom) = (l.y.min(r.y), (l.y + l.h).max(r.y + r.h));
            lines[i] = OcrLine::new(&format!("{} {}", l.text.trim_end(), r.text), l.x, y, r.x + r.w - l.x, bottom - y);
            lines.remove(j);
            i -= (j < i) as usize;
        }
        i += 1;
    }
    lines
}

/// An item tooltip centres its property lines right under the name. Chat,
/// quest text and neighbouring labels are not centred on it.
/// (`is_item`: in a pile of drops the lines below are other labels.)
pub fn looks_like_tooltip(idx: usize, lines: &[OcrLine], is_item: &dyn Fn(&str) -> bool) -> bool {
    let name = &lines[idx];
    for (j, ln) in lines.iter().enumerate() {
        if j == idx {
            continue;
        }
        let dy = ln.cy() - name.cy();
        let tol = 0.18 * name.w.max(ln.w) as f32 + 14.0;
        if dy > 0.0 && dy <= (9.0 * name.h as f32).max(260.0) && (ln.cx() - name.cx()).abs() <= tol {
            if PROPERTY.is_match(&ln.text) || (ln.text.chars().count() >= 30 && !is_item(&ln.text)) {
                return true;
            }
        }
    }
    false
}

pub fn is_property_line(text: &str) -> bool {
    PROPERTY.is_match(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAMES: &[&str] = &[
        "Divine Orb", "Exalted Orb", "Greater Exalted Orb", "Chaos Orb", "Orb of Alchemy", "Orb of Annulment",
        "Regal Orb", "Vaal Orb", "Essence of Electricity", "Uncut Skill Gem (Level 12)", "Kopec's Orb of Sacrifice",
        "Mirror of Kalandra",
    ];

    fn m() -> ItemMatcher {
        ItemMatcher::new(&NAMES.iter().map(|s| s.to_string()).collect::<Vec<_>>(), 86.0)
    }

    #[test]
    fn ratio_scale_and_identity() {
        assert!((ratio100("divine orb", "divine orb") - 100.0).abs() < 1e-6);
        assert!(ratio100("divine orb", "exalted orb") < 70.0);
    }

    #[test]
    fn positives() {
        let m = m();
        let cases: &[(&str, &str, u32)] = &[
            ("Divine Orb", "Divine Orb", 1),
            ("DIVINE ORB", "Divine Orb", 1),
            ("rb of Annulment", "Orb of Annulment", 1),
            ("Exalted 0rb", "Exalted Orb", 1),
            ("3x Chaos Orb", "Chaos Orb", 3),
            ("12 x Orb of Alchemy", "Orb of Alchemy", 12),
            ("Chaos Orb x5", "Chaos Orb", 5),
            ("Kopec’s Orb of Sacrifice", "Kopec's Orb of Sacrifice", 1),
            ("Uncut Skill Gem Level 12", "Uncut Skill Gem (Level 12)", 1),
            ("2,481 Gold", "Gold", 2481),
            ("150 GOLD", "Gold", 150),
            ("2AS1 GOLD", "Gold", 2451),
        ];
        for (ocr, name, qty) in cases {
            let r = m.match_text(ocr).unwrap_or_else(|| panic!("no match for {ocr}"));
            assert_eq!((r.0.as_str(), r.1), (*name, *qty), "{ocr}");
        }
    }

    #[test]
    fn negatives() {
        let m = m();
        for t in ["Orb", "Sapphire Ring", "WTS Divine Orb 10 each pls", "Search the Red Vale for Obelisks",
                  "Life 118/118", "Waypoint", "Exalted", ""] {
            assert!(m.match_text(t).is_none(), "{t}");
        }
    }

    #[test]
    fn exalted_vs_greater() {
        let m = m();
        assert_eq!(m.match_text("Greater Exalted Orb").unwrap().0, "Greater Exalted Orb");
        assert_eq!(m.match_text("Exalted Orb").unwrap().0, "Exalted Orb");
    }

    #[test]
    fn hover_with_stack_size() {
        let lines = vec![OcrLine::new("Exalted Orb", 1000, 300, 150, 28), OcrLine::new("Stack Size: 7/20", 980, 350, 190, 22),
                         OcrLine::new("Divine Orb", 400, 700, 130, 28)];
        let d = m().detect(&lines);
        let ex = d.iter().find(|d| d.name == "Exalted Orb").unwrap();
        assert_eq!((ex.kind, ex.qty), (Kind::Hover, 7));
        assert_eq!(d.iter().find(|d| d.name == "Divine Orb").unwrap().kind, Kind::Ground);
    }

    #[test]
    fn split_stack_size_is_joined() {
        // seen live: hovering 14 Breach Splinters priced one
        let lines = vec![OcrLine::new("EXALTED ORB", 1691, 885, 224, 22), OcrLine::new("STACK SIZE:", 1704, 937, 119, 18), OcrLine::new("14/300", 1834, 937, 65, 23)];
        let d = m().detect(&join_split(lines));
        assert_eq!((d[0].kind, d[0].qty), (Kind::Hover, 14));
    }

    #[test]
    fn a_slash_read_as_one_is_undone() {
        for (t, n) in [("STACK SIZE: 2120", Some(2)), ("STACK SIZE: 5120", Some(5)), ("STACK SIZE: 141300", Some(14)), ("STACK SIZE: 95/20", Some(95)), ("STACK SIZE: 1234", None), ("STACK SIZE:", None)] {
            assert_eq!(stack_size(t), n, "{t}");
        }
    }

    #[test]
    fn tooltip_without_stack_line_is_hover() {
        let lines = vec![OcrLine::new("Vaal Orb", 1000, 300, 110, 26), OcrLine::new("Requires Level 40", 990, 360, 160, 20),
                         OcrLine::new("Corrupts an item, modifying it unpredictably", 900, 400, 380, 20)];
        assert_eq!(m().detect(&lines)[0].kind, Kind::Hover);
    }

    #[test]
    fn ground_pile_is_not_a_tooltip() {
        let lines = vec![OcrLine::new("Exalted Orb", 600, 400, 140, 26), OcrLine::new("Chaos Orb", 610, 442, 120, 26),
                         OcrLine::new("Orb of Alchemy", 590, 484, 170, 26), OcrLine::new("Sapphire Ring", 600, 526, 150, 26)];
        assert!(m().detect(&lines).iter().all(|d| d.kind == Kind::Ground));
    }

    #[test]
    fn chat_line_with_colon_does_not_make_a_tooltip() {
        // Real bug from the live game: chat text read as ":urrency in room" sits below a ground label.
        let lines = vec![OcrLine::new("Vaal Orb", 1100, 700, 200, 30),
                         OcrLine::new("$Trader: WTS Trial 8 points show currency in room", 60, 1006, 860, 22),
                         OcrLine::new(":urrency in room", 450, 1030, 130, 20)];
        assert_eq!(m().detect(&lines)[0].kind, Kind::Ground);
    }

    #[test]
    fn normalize_works() {
        assert_eq!(normalize("  Kopec’s   Orb-of Sacrifice! "), "kopec's orb of sacrifice");
    }

    #[test]
    fn long_names_in_a_pile_do_not_make_a_tooltip() {
        // the end of a Trial of Chaos: centred labels, some with names of 30 letters and more
        let names: Vec<String> = ["Orb of Alchemy", "Jiquani's Soul Core of Malediction", "Chaos Orb", "Exalted Orb", "Soul Core of Ticaba"].iter().map(|s| s.to_string()).collect();
        let m = ItemMatcher::new(&names, 86.0);
        let pile = [OcrLine::new("4X ORB OF ALCHEMY", 1335, 265, 267, 25), OcrLine::new("JIQUANI'S SOUL CORE OF MALEDICTION", 1183, 407, 568, 33)];
        assert!(m.detect(&pile).iter().all(|d| d.kind == Kind::Ground));
        // a lost stack size and a merged row get a closer look; the better reading wins
        let short = OcrLine::new("OX EXALTED ORB", 1371, 605, 211, 23);
        assert!(m.doubtful(&short) && !m.doubtful(&pile[0]));
        assert_eq!(m.improve(short.clone(), vec![OcrLine::new("20X EXALTED ORB]", 1355, 605, 230, 23)])[0].text, "20X EXALTED ORB]");
        assert_eq!(m.improve(short.clone(), vec![OcrLine::new("nonsense", 1355, 605, 230, 23)]), vec![short]);
        let row = OcrLine { gap: 53, ..OcrLine::new("CHAOS OR OUL CORE OF TICABA", 1420, 651, 471, 26) };
        assert!(m.doubtful(&row));
        // the border read as an I, right after the B
        let got: Vec<_> = m.improve(row.clone(), vec![OcrLine::new("20X CHAOS ORBI SOUL CORE OF TICABA", 1364, 651, 526, 23)]).iter().map(|l| m.match_text(&l.text).unwrap().0).collect();
        assert_eq!(got, ["Chaos Orb", "Soul Core of Ticaba"]);
        assert_eq!(m.improve(row, vec![OcrLine::new("20X CHAOS ORB", 1364, 651, 209, 23), OcrLine::new("SOUL CORE OF TICABA", 1595, 651, 296, 23)]).len(), 2);
    }
}
