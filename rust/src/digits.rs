//! Reading the stack size printed in the top-left corner of a stash / inventory cell.
//!
//! Windows OCR cannot read these (tiny, outlined, drawn over busy icon art: 2 of 51 on a real tab,
//! one wrong), but the game draws them deterministically: pure-white old-style figures with a 1 px
//! black outline, 13-15 px tall at 1440p, pixel-for-pixel identical wherever they appear. So they
//! are read the way a bitmap font is: find the pure-white components, require the dark outline
//! around them, and match the exact glyph shape.
//!
//! Anything that looks like a digit (white, outlined, the right size and place) but matches no known
//! shape reads as [`Count::Unreadable`], never as a wrong number. The glyph table was harvested from
//! real frames.

use std::collections::HashSet;
use std::sync::{LazyLock, Mutex, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Count {
    /// No number drawn: a single, non-stackable item.
    Single,
    Value(u32),
    /// A number is there but could not be read.
    Unreadable,
}

impl Count {
    /// How many digits are printed (a guess of 2 when unreadable).
    pub fn digits(self) -> usize {
        match self {
            Count::Value(n) => n.to_string().len(),
            Count::Unreadable => 2,
            Count::Single => 0,
        }
    }

    /// Quantity to multiply the unit price with (1 when unknown: a deliberate underestimate).
    pub fn qty(self) -> u32 {
        match self {
            Count::Value(n) => n,
            _ => 1,
        }
    }
}

// generated from real PoE2 stack digits at 1440p (white core of the outlined glyph)
pub const GLYPHS: [(char, &[&str]); 10] = [
    ('0', &[
        "...#####...",
        "..#######..",
        ".##....###.",
        ".##.....##.",
        "##......##.",
        "##......##.",
        "##......###",
        "##......##.",
        "##......##.",
        "###.....##.",
        ".##.....##.",
        ".###...##..",
        "..######...",
    ]),
    ('1', &[
        "..##",
        "####",
        "#.##",
        "..##",
        "..##",
        "..##",
        "..##",
        "..##",
        "..##",
        "..##",
        "..##",
        "..##",
        "..##",
    ]),
    ('2', &[
        ".#####..",
        "##..###.",
        "##...##.",
        ".....##.",
        ".....##.",
        ".....##.",
        "....##..",
        "....##..",
        "...##...",
        "..##....",
        ".##.....",
        "########",
        "########",
    ]),
    ('3', &[
        ".#####..",
        "##..###.",
        "#....##.",
        ".....##.",
        "....###.",
        "....#...",
        "...###..",
        "....###.",
        ".....##.",
        ".....###",
        ".....###",
        ".....##.",
        "....###.",
        "..###...",
        "###.....",
    ]),
    ('4', &[
        ".....##..",
        ".....##..",
        "....###..",
        "...####..",
        "...#.##..",
        "..#..##..",
        ".##..##..",
        ".#...##..",
        "##...##..",
        "#########",
        "#########",
        ".....##..",
        ".....##..",
        ".....##..",
        ".....##..",
    ]),
    ('5', &[
        ".######.",
        ".######.",
        ".#......",
        ".#......",
        "##......",
        "#####...",
        "...####.",
        ".....##.",
        ".....##.",
        ".....###",
        ".....##.",
        ".....##.",
        "....##..",
        "...##...",
    ]),
    ('6', &[
        ".....###..",
        "...######.",
        "..##......",
        "..##......",
        ".##.......",
        ".##.......",
        ".##.####..",
        "###...###.",
        "###....###",
        "###....###",
        ".##.....##",
        ".##.....##",
        ".##....##.",
        "..##...##.",
        "...#####..",
    ]),
    ('7', &[
        "########",
        "########",
        ".....##.",
        ".....##.",
        ".....#..",
        "....##..",
        "....#...",
        "...##...",
        "...##...",
        "..##....",
        "..##....",
        "..#.....",
        ".##.....",
        ".#......",
        "##......",
    ]),
    ('8', &[
        "...####..",
        "..######.",
        ".##....##",
        ".##....##",
        ".##....#.",
        ".###.....",
        "..####...",
        "...####..",
        "..######.",
        ".##...###",
        ".#.....##",
        "##.....##",
        "##.....##",
        ".##...##.",
        "..#####..",
    ]),
    ('9', &[
        "...####...",
        "..##..##..",
        ".##...###.",
        ".##....##.",
        "###....##.",
        "###....###",
        "###....###",
        ".##....###",
        ".########.",
        "...##..##.",
        ".......##.",
        "......###.",
        "......##..",
        ".#...##...",
        ".#####....",
    ]),
];
struct Tpl {
    ch: char,
    w: usize,
    h: usize,
    bits: Vec<bool>,
}

fn templates() -> &'static [Tpl] {
    static T: OnceLock<Vec<Tpl>> = OnceLock::new();
    T.get_or_init(|| {
        GLYPHS.iter().map(|(ch, rows)| Tpl {
            ch: *ch,
            w: rows[0].len(),
            h: rows.len(),
            bits: rows.iter().flat_map(|r| r.bytes().map(|b| b == b'#')).collect(),
        }).collect()
    })
}

// Search window, in reference-scale (1440p) pixels relative to the cell's top-left.
const WX: i32 = 4;
const WY: i32 = 2;
const WW: usize = 56;
const WH: usize = 28;

struct Comp {
    x0: i32,
    y0: i32,
    w: usize,
    h: usize,
    bits: Vec<bool>,
    outlined: bool,
}

/// The cell's top-left corner, RGB.
fn window(bgra: &[u8], w: i32, x: i32, y: i32) -> Vec<[u8; 3]> {
    let mut out = vec![[0u8; 3]; WW * WH];
    for j in 0..WH as i32 {
        for i in 0..WW as i32 {
            let p = (((y + WY + j) * w + x + WX + i) * 4) as usize;
            out[(j as usize) * WW + i as usize] = [bgra[p + 2], bgra[p + 1], bgra[p]];
        }
    }
    out
}

fn components(win: &[[u8; 3]]) -> Vec<Comp> {
    let white: Vec<bool> = win.iter().map(|p| p[0].min(p[1]).min(p[2]) >= 240).collect();
    let mut seen = vec![false; WW * WH];
    let mut out = Vec::new();
    for start in 0..WW * WH {
        if !white[start] || seen[start] {
            continue;
        }
        let mut stack = vec![start];
        let mut pts = Vec::new();
        seen[start] = true;
        while let Some(i) = stack.pop() {
            pts.push(i);
            let (x, y) = (i % WW, i / WW);
            let mut push = |nx: usize, ny: usize| {
                let j = ny * WW + nx;
                if white[j] && !seen[j] {
                    seen[j] = true;
                    stack.push(j);
                }
            };
            if x > 0 { push(x - 1, y); }
            if x + 1 < WW { push(x + 1, y); }
            if y > 0 { push(x, y - 1); }
            if y + 1 < WH { push(x, y + 1); }
        }
        if pts.len() < 14 || pts.len() > 200 {
            continue;
        }
        let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
        for &i in &pts {
            x0 = x0.min(i % WW);
            x1 = x1.max(i % WW);
            y0 = y0.min(i / WW);
            y1 = y1.max(i / WW);
        }
        let (w, h) = (x1 - x0 + 1, y1 - y0 + 1);
        if !(3..=12).contains(&w) || !(11..=17).contains(&h) {
            continue;
        }
        let mut bits = vec![false; w * h];
        let in_comp: std::collections::HashSet<usize> = pts.iter().copied().collect();
        for &i in &pts {
            bits[(i / WW - y0) * w + (i % WW - x0)] = true;
        }
        // The outline: the glyph edge is anti-aliased, so going outwards from every edge pixel there
        // must be near-black within two pixels. Real digits score >= 0.89, icon art <= 0.56.
        let (mut ok, mut total) = (0usize, 0usize);
        for &i in &pts {
            let (x, y) = ((i % WW) as i32, (i / WW) as i32);
            for (dx, dy) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                let at = |k: i32| -> Option<usize> {
                    let (nx, ny) = (x + dx * k, y + dy * k);
                    (nx >= 0 && ny >= 0 && nx < WW as i32 && ny < WH as i32).then(|| ny as usize * WW + nx as usize)
                };
                let Some(j) = at(1) else { continue };
                if in_comp.contains(&j) {
                    continue;
                }
                total += 1;
                let max_of = |j: usize| win[j][0].max(win[j][1]).max(win[j][2]);
                if max_of(j) <= 100 || at(2).is_none_or(|k| max_of(k) <= 60) {
                    ok += 1;
                }
            }
        }
        let outlined = total > 0 && ok as f32 >= 0.8 * total as f32;
        out.push(Comp { x0: x0 as i32, y0: y0 as i32, w, h, bits, outlined });
    }
    out
}

/// Number of differing pixels between a component and a template (aligned at their top-left corners,
/// shifted by (ox, oy), over the union of both boxes).
fn distance(c: &Comp, t: &Tpl, ox: i32, oy: i32) -> usize {
    let (w, h) = (c.w.max(t.w) as i32 + 2, c.h.max(t.h) as i32 + 2);
    let mut d = 0;
    for y in -1..h - 1 {
        for x in -1..w - 1 {
            let a = x >= 0 && y >= 0 && (x as usize) < c.w && (y as usize) < c.h && c.bits[y as usize * c.w + x as usize];
            let (tx, ty) = (x - ox, y - oy);
            let b = tx >= 0 && ty >= 0 && (tx as usize) < t.w && (ty as usize) < t.h && t.bits[ty as usize * t.w + tx as usize];
            d += (a != b) as usize;
        }
    }
    d
}

/// The digit this shape is closest to, if it is close and no other digit is nearly as close (any two
/// digits differ by 16 pixels or more).
fn classify(c: &Comp) -> Option<char> {
    let mut near: Vec<(usize, char)> = templates().iter()
        .filter(|t| t.w.abs_diff(c.w) <= 1 && t.h.abs_diff(c.h) <= 1)
        .map(|t| ((-1..=1).flat_map(|oy| (-1..=1).map(move |ox| (ox, oy))).map(|(ox, oy)| distance(c, t, ox, oy)).min().unwrap(), t.ch))
        .collect();
    near.sort();
    let (d, ch) = *near.first()?;
    if d <= 7 && near.get(1).is_none_or(|n| n.0 >= d + 7) {
        return Some(ch);
    }
    report_unknown(c, d, ch);
    None
}

/// Put an outlined, digit-sized shape nobody knows into the log, once, in the form `GLYPHS` uses.
fn report_unknown(c: &Comp, d: usize, ch: char) {
    static SEEN: LazyLock<Mutex<HashSet<Vec<bool>>>> = LazyLock::new(Default::default);
    let mut seen = SEEN.lock().unwrap();
    if seen.len() < 40 && seen.insert(c.bits.clone()) {
        let rows: Vec<String> = c.bits.chunks(c.w).map(|r| r.iter().map(|&b| if b { '#' } else { '.' }).collect()).collect();
        log::info!("unread digit shape {}x{} (nearest {ch}, {d} px off):\n{}", c.w, c.h, rows.join("\n"));
    }
}

/// Whether stack sizes can be read at this cell size (only the 1440p glyphs are known).
pub fn supported(cell: f32) -> bool {
    (cell / 70.0 - 1.0).abs() < 0.02
}

/// Read the stack size of the cell whose top-left corner is at (x, y), `cell` pixels wide.
///
/// Only the 1440p rendering has been harvested (a downscaled screenshot is not what the game draws
/// at another resolution), so elsewhere every cell reads as [`Count::Unreadable`].
pub fn read_count(bgra: &[u8], w: i32, h: i32, x: f32, y: f32, cell: f32) -> Count {
    if !supported(cell) {
        return Count::Unreadable;
    }
    let (x, y) = (x.round() as i32, y.round() as i32);
    if x < 0 || y < 0 || x + WX + WW as i32 >= w || y + WY + WH as i32 >= h {
        return Count::Single;
    }
    let win = window(bgra, w, x, y);
    let mut comps: Vec<Comp> = components(&win).into_iter().filter(|c| c.outlined).collect();
    comps.sort_by_key(|c| c.x0);
    // the number starts near the cell's left edge, on a common baseline
    let Some(first) = comps.iter().position(|c| (1..=10).contains(&c.x0) && (0..=8).contains(&c.y0)) else {
        return Count::Single;
    };
    let mut digits = String::new();
    let mut last_right = 0;
    let top = comps[first].y0;
    for c in comps.iter().skip(first) {
        if !digits.is_empty() && !((last_right - 1)..=(last_right + 5)).contains(&c.x0) {
            continue; // not the next digit (icon art further along)
        }
        if (c.y0 - top).abs() > 3 {
            continue;
        }
        match classify(c) {
            Some(ch) => digits.push(ch),
            None => return Count::Unreadable,
        }
        last_right = c.x0 + c.w as i32;
        if digits.len() >= 6 {
            break;
        }
    }
    match digits.parse::<u32>() {
        Ok(n) if n > 0 && !digits.starts_with('0') => Count::Value(n),
        _ => Count::Unreadable,
    }
}

/// Test helper: draw a number the way the game does (white glyphs, black outline) into a BGRA frame.
#[cfg(test)]
pub fn paint_count(frame: &mut [u8], w: i32, cell_x: i32, cell_y: i32, n: u32) {
    let mut x = cell_x + 10;
    for ch in n.to_string().chars() {
        let (_, rows) = GLYPHS.iter().find(|(c, _)| *c == ch).expect("glyph");
        paint_rows(frame, w, x, cell_y + 8, rows);
        x += rows[0].len() as i32 + 3;
    }
}

/// Test helper: a glyph given as `#`/`.` rows, with a 2 px black halo.
#[cfg(test)]
pub fn paint_rows(frame: &mut [u8], w: i32, x0: i32, y0: i32, rows: &[&str]) {
    let set = |frame: &mut [u8], x: i32, y: i32, v: u8| {
        let p = ((y * w + x) * 4) as usize;
        frame[p..p + 3].copy_from_slice(&[v, v, v]);
    };
    for (j, r) in rows.iter().enumerate() {
        for (i, b) in r.bytes().enumerate() {
            if b == b'#' {
                for dy in -2..=2 {
                    for dx in -2..=2 {
                        set(frame, x0 + i as i32 + dx, y0 + j as i32 + dy, 0);
                    }
                }
            }
        }
    }
    for (j, r) in rows.iter().enumerate() {
        for (i, b) in r.bytes().enumerate() {
            if b == b'#' {
                set(frame, x0 + i as i32, y0 + j as i32, 255);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHEET: &[u8] = include_bytes!("../testdata/stack_cells.png");
    const LABELS: &str = include_str!("../testdata/stack_cells.txt");

    /// Lay the fixture's 60x34 cell corners out on a frame at 70 px cell spacing.
    fn frame(scale: f32) -> (Vec<u8>, i32, i32, Vec<(f32, f32, String)>) {
        let sheet = image::load_from_memory(SHEET).unwrap().to_rgb8();
        let labels: Vec<&str> = LABELS.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()).collect();
        let (cols, rows) = (12u32, (labels.len() as u32).div_ceil(12));
        let mut big = image::RgbImage::new(cols * 70, rows * 70);
        let mut cells = Vec::new();
        for (i, l) in labels.iter().enumerate() {
            let (tx, ty) = ((i as u32 % 12) * 60, (i as u32 / 12) * 34);
            let (ox, oy) = ((i as u32 % 12) * 70, (i as u32 / 12) * 70);
            for yy in 0..34 {
                for xx in 0..60 {
                    big.put_pixel(ox + xx, oy + yy, *sheet.get_pixel(tx + xx, ty + yy));
                }
            }
            cells.push((ox as f32 * scale, oy as f32 * scale, l.split(' ').next_back().unwrap().to_string()));
        }
        let img = if scale == 1.0 {
            big
        } else {
            image::imageops::resize(&big, (big.width() as f32 * scale) as u32, (big.height() as f32 * scale) as u32, image::imageops::FilterType::Triangle)
        };
        let (w, h) = (img.width() as i32, img.height() as i32);
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for p in img.pixels() {
            bgra.extend([p[2], p[1], p[0], 255]);
        }
        (bgra, w, h, cells)
    }

    fn expect(s: &str) -> Count {
        if s == "-" { Count::Single } else { Count::Value(s.parse().unwrap()) }
    }

    #[test]
    fn glyph_shapes_are_pairwise_distinct() {
        let t = templates();
        assert_eq!(t.len(), 10);
        for a in t {
            for b in t {
                if a.ch >= b.ch {
                    continue;
                }
                let ca = Comp { x0: 0, y0: 0, w: a.w, h: a.h, bits: a.bits.clone(), outlined: true };
                let d = (-1..=1).flat_map(|oy| (-1..=1).map(move |ox| (ox, oy))).map(|(ox, oy)| distance(&ca, b, ox, oy)).min().unwrap();
                assert!(d >= 16, "{} and {} differ by only {d} px", a.ch, b.ch);
            }
        }
    }

    #[test]
    fn reads_every_real_cell_exactly() {
        let (bgra, w, h, cells) = frame(1.0);
        let mut bad = Vec::new();
        for (x, y, want) in &cells {
            let got = read_count(&bgra, w, h, *x, *y, 70.0);
            if got != expect(want) {
                bad.push(format!("({x},{y}) want {want} got {got:?}"));
            }
        }
        assert!(bad.is_empty(), "{} of {} wrong:\n{}", bad.len(), cells.len(), bad.join("\n"));
    }

    #[test]
    fn other_resolutions_are_unreadable_not_guessed() {
        let (bgra, w, h, cells) = frame(0.75);
        for (x, y, _) in &cells {
            assert_eq!(read_count(&bgra, w, h, *x, *y, 52.5), Count::Unreadable);
        }
    }

    #[test]
    fn reads_an_eight() {
        for n in [8, 28, 208, 1288] {
            let (w, h) = (200, 100);
            let mut f = vec![20u8; (w * h * 4) as usize];
            paint_count(&mut f, w, 0, 0, n);
            assert_eq!(read_count(&f, w, h, 0.0, 0.0, 70.0), Count::Value(n));
        }
    }

    #[test]
    fn an_unknown_shape_is_unreadable_not_misread() {
        let c = Comp { x0: 6, y0: 4, w: 8, h: 15, bits: vec![true; 8 * 15], outlined: true };
        assert_eq!(classify(&c), None);
    }
}
