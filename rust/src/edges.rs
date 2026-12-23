//! Where the game's own boxes end. OCR says roughly where the letters are; to attach a price to a tooltip
//! or a label it takes the exact edge, which is found in the picture.

/// How far a box reaches beyond the text in it, in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reach {
    pub l: f32,
    pub t: f32,
    pub r: f32,
    pub b: f32,
}

struct View<'a> {
    px: &'a [u8], // BGRA
    w: i32,
    h: i32,
}

impl View<'_> {
    fn at(&self, x: i32, y: i32) -> Option<[i32; 3]> {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return None;
        }
        let i = ((y * self.w + x) * 4) as usize;
        Some([self.px[i] as i32, self.px[i + 1] as i32, self.px[i + 2] as i32])
    }

    fn lit(&self, x: i32, y: i32) -> bool {
        self.at(x, y).is_some_and(|p| *p.iter().max().unwrap() > 48)
    }
}

/// Share of the points for which `f` holds.
fn share(points: impl Iterator<Item = (i32, i32)>, f: impl Fn(i32, i32) -> bool) -> f32 {
    let (mut n, mut hit) = (0, 0);
    for (x, y) in points {
        n += 1;
        hit += f(x, y) as i32;
    }
    if n == 0 { 0.0 } else { hit as f32 / n as f32 }
}

/// The panel of the tooltip whose title is at `(x, y, w, h)`. Above every title the game draws one or two
/// bright lines, along the whole width of the panel, on a bar that is otherwise nearly black. Titles have
/// up to two lines (name and base type); either may be given.
pub fn tooltip(px: &[u8], w: i32, h: i32, title: (i32, i32, i32, i32)) -> Option<Reach> {
    let v = View { px, w, h };
    let (tx, ty, tw, th) = title;
    let (mid, half) = (tx + tw / 2, tw / 2 + 16);
    let line = |y: i32| share((mid - half..=mid + half).step_by(6).map(|x| (x, y)), |x, y| v.lit(x, y)) >= 0.9;
    let from = ty + th / 2;
    let inner = (from - 62 * h / 1440..from).rev().take_while(|y| *y >= 0).find(|y| line(*y))?;
    let (mut top, mut dark) = (inner, 0);
    for y in (inner - 5..inner).rev() {
        if line(y) {
            (top, dark) = (y, 0);
        } else {
            dark += 1;
            if dark > 2 {
                break;
            }
        }
    }
    // the title is in the middle of the panel, so both halves are equally wide: the shorter reading is the
    // right one if the ground beside the panel happens to be as bright as the line
    let run = |step: i32| {
        let (mut last, mut gap, mut d) = (0, 0, 0);
        while gap <= 6 && v.at(mid + step * d, top).is_some() {
            if v.lit(mid + step * d, top) || v.lit(mid + step * d, inner) {
                (last, gap) = (d, 0);
            } else {
                gap += 1;
            }
            d += 1;
        }
        // reached the edge of the screen: says nothing about the width
        if v.at(mid + step * d, top).is_none() { i32::MAX } else { last }
    };
    let reach = run(-1).min(run(1));
    if reach < tw / 2 {
        return None;
    }
    let side = if reach == i32::MAX { 60.0 } else { (reach - tw / 2) as f32 };
    Some(Reach { l: side, r: side, t: (ty - top) as f32, b: 0.0 })
}

/// The box of a label on the ground: one plain colour, `back`, around the letters. OCR may miss letters at
/// either end, so the width is measured along the margins above and below them, where there are none.
pub fn label(px: &[u8], w: i32, h: i32, text: (i32, i32, i32, i32), back: [f32; 3]) -> Option<Reach> {
    let v = View { px, w, h };
    let (x, y, tw, th) = text;
    let (mid, cx) = (y + th / 2, x + tw / 2);
    let same = |x: i32, y: i32| v.at(x, y).is_some_and(|p| (0..3).all(|c| (p[c] as f32 - back[2 - c]).abs() < 42.0));
    let row = |y: i32| share((x + 6..x + tw - 6).step_by(4).map(|x| (x, y)), same) >= 0.8;
    // the last line of plain background going outwards; None if it never ends (the ground looks the same)
    let edge = |from: i32, step: i32, n: i32, plain: &dyn Fn(i32) -> bool| {
        let first = (0..n).find(|d| plain(from + step * d))?;
        let end = (first..n).find(|d| !plain(from + step * d))?;
        Some(from + step * (end - 1))
    };
    let (t, b) = (edge(mid - 6, -1, 34, &row)?, edge(mid + 6, 1, 34, &row)?);
    if b - t <= th / 2 || b - t >= 3 * th {
        return None;
    }
    let col = |x: i32| share((t + 1..=t + 4).chain(b - 4..=b - 1).map(|y| (x, y)), same) >= 0.8;
    let (l, r) = (edge(cx, -1, tw / 2 + 90, &col)?, edge(cx, 1, tw / 2 + 90, &col)?);
    Some(Reach { l: (x - l) as f32, t: (y - t) as f32, r: (r + 1 - x - tw) as f32, b: (b + 1 - y - th) as f32 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canvas(w: i32, h: i32, c: [u8; 3]) -> Vec<u8> {
        (0..w * h).flat_map(|_| [c[2], c[1], c[0], 255]).collect()
    }
    fn fill(px: &mut [u8], w: i32, r: (i32, i32, i32, i32), c: [u8; 3]) {
        for y in r.1..r.1 + r.3 {
            for x in r.0..r.0 + r.2 {
                px[((y * w + x) * 4) as usize..][..3].copy_from_slice(&[c[2], c[1], c[0]]);
            }
        }
    }

    #[test]
    fn finds_the_lines_above_a_tooltip_title() {
        for ground in [[10, 12, 9], [150, 140, 120]] {
            let (w, h) = (1200, 1440);
            let mut px = canvas(w, h, ground);
            fill(&mut px, w, (200, 100, 700, 300), [3, 3, 3]); // the panel
            fill(&mut px, w, (200, 101, 700, 1), [107, 78, 44]);
            fill(&mut px, w, (200, 104, 700, 1), [113, 93, 58]);
            for i in 0..20 {
                fill(&mut px, w, (450 + 10 * i, 114, 4, 20), [230, 200, 150]); // letters
            }
            let r = tooltip(&px, w, h, (450, 114, 200, 20)).unwrap();
            assert!((r.t - 13.0).abs() <= 3.0, "{r:?}");
            assert!((r.l - 250.0).abs() <= 1.0 && r.l == r.r || ground[0] > 48, "{r:?}");
        }
        assert_eq!(tooltip(&canvas(400, 1440, [3, 3, 3]), 400, 1440, (100, 100, 200, 20)), None);
    }

    #[test]
    fn finds_the_box_of_a_label() {
        let (w, h) = (600, 200);
        let mut px = canvas(w, h, [30, 40, 20]);
        fill(&mut px, w, (100, 60, 240, 45), [250, 240, 100]);
        for i in 0..22 {
            fill(&mut px, w, (106 + 10 * i, 71, 5, 22), [0, 0, 0]);
        }
        fill(&mut px, w, (342, 64, 200, 45), [250, 240, 100]); // another label of the same colour, close by
        // OCR boxes are a few pixels off, or miss letters
        for t in [(102, 70, 232, 25), (105, 70, 232, 25), (109, 67, 232, 37), (130, 71, 180, 22)] {
            let r = label(&px, w, h, t, [250.0, 240.0, 100.0]).unwrap();
            assert_eq!((t.0 as f32 - r.l, t.1 as f32 - r.t, (t.0 + t.2) as f32 + r.r, (t.1 + t.3) as f32 + r.b), (100.0, 60.0, 340.0, 105.0), "{t:?}");
        }
        assert_eq!(label(&canvas(w, h, [0, 0, 0]), w, h, (105, 70, 232, 25), [0.0, 0.0, 0.0]), None); // black on black: no edge
    }
}
