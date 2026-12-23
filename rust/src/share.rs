//! Sends what was misread to the LootLens inbox (`server/`), if the player said yes. They are asked once, in the options window.
//!
//! What goes out for a mistake: its kind, the words concerned, a picture of just that label, tooltip or stash cell with
//! the text read inside it, the app's version, the league and the screen size. Never a whole screen.
//! The id is a random number made here; "delete what I sent" removes everything under it and makes a new one.
//! PRIVACY.md says the same in plain words: keep them in step.

use base64::Engine as _;
use crossbeam_channel::{Sender, bounded};
use serde_json::{Value, json};
use std::hash::{BuildHasher, Hasher};
use std::sync::Arc;
use std::time::Duration;

use crate::ocr::OcrLine;
use crate::problems::{Suspicion, rgb};
use crate::shared::{FullFrame, Shared};
use crate::win::Rect4;

const INBOX: &str = "https://lootlens-8oh.pages.dev/v1/reports";
const MAX_PICTURE: usize = 440_000; // the inbox refuses more than 450,000

pub fn user_agent() -> String {
    format!("LootLens/{} (PoE2 loot price overlay)", env!("CARGO_PKG_VERSION"))
}

fn inbox() -> String {
    std::env::var("LOOTLENS_INBOX").unwrap_or_else(|_| INBOX.into())
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new().user_agent(&user_agent()).timeout(Duration::from_secs(20)).build()
}

/// A random number that says nothing about the player or the computer.
pub fn new_id() -> String {
    let part = || std::collections::hash_map::RandomState::new().build_hasher().finish();
    format!("{:016x}{:016x}", part(), part())
}

/// The part of the screen that shows this mistake and nothing else. `title` is the name line of the hovered item's tooltip.
pub fn cutout(f: &FullFrame, s: &Suspicion, lines: &[OcrLine], title: Option<Rect4>) -> Option<Rect4> {
    let k = f.h as f32 / 1440.0;
    let grow = |(x, y, w, h): Rect4, left: f32, side: f32, up: f32| {
        let (x0, y0) = ((x - (left * k) as i32).max(0), (y - (up * k) as i32).max(0));
        let (x1, y1) = ((x + w + (side * k) as i32).min(f.w), (y + h + (up * k) as i32).min(f.h));
        (x1 > x0 && y1 > y0).then_some((x0, y0, x1 - x0, y1 - y0))
    };
    match s.kind {
        "stash" => grow(s.rect?, 4.0, 4.0, 4.0),
        "no-price" => grow(tooltip(lines, s.rect?), 24.0, 24.0, 16.0),
        "copy" | "unread-mods" => grow(tooltip(lines, title?), 24.0, 24.0, 16.0),
        // the number that was not read stands in front of the name
        "stack-size" | "late-stack" | "flicker" => grow(s.rect?, 110.0, 14.0, 12.0),
        _ => grow(s.rect?, 14.0, 14.0, 12.0),
    }
}

/// The lines of a tooltip are centred under its title, one close below the other.
fn tooltip(lines: &[OcrLine], title: Rect4) -> Rect4 {
    let (x, y, w, h) = title;
    let (mid, h) = (x as f32 + w as f32 / 2.0, h.max(16));
    let (mut x0, mut y0, mut x1, mut y1) = (x, y, x + w, y + title.3);
    let mut own: Vec<&OcrLine> = lines.iter().filter(|l| (l.cx() - mid).abs() < 1.2 * h as f32).collect();
    own.sort_by_key(|l| l.y);
    for l in own.iter().filter(|l| l.y >= y) {
        if l.y - y1 > 3 * h {
            break;
        }
        (x0, x1, y1) = (x0.min(l.x), x1.max(l.x + l.w), y1.max(l.y + l.h));
    }
    // the first line of a two-line name
    if let Some(l) = own.iter().rev().find(|l| l.y < y).filter(|l| y - (l.y + l.h) < h) {
        (x0, x1, y0) = (x0.min(l.x), x1.max(l.x + l.w), l.y);
    }
    (x0, y0, x1 - x0, y1 - y0)
}

/// Small spots exactly as they are, tooltips as JPEG.
pub fn picture(f: &FullFrame, r: Rect4) -> Option<Vec<u8>> {
    let img = rgb(f, r)?;
    let mut out = std::io::Cursor::new(vec![]);
    if r.2 * r.3 < 60_000 {
        img.write_to(&mut out, image::ImageFormat::Png).ok()?;
        return Some(out.into_inner()).filter(|b| b.len() <= MAX_PICTURE);
    }
    [88, 65, 40].into_iter().find_map(|q| {
        let mut out = vec![];
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, q).encode_image(&img).ok()?;
        (out.len() <= MAX_PICTURE).then_some(out)
    })
}

fn report(f: &FullFrame, s: &Suspicion, lines: &[OcrLine], title: Option<Rect4>, league: &str) -> Value {
    let spot = cutout(f, s, lines, title);
    let inside = |l: &&OcrLine| spot.is_some_and(|(x, y, w, h)| (x as f32..(x + w) as f32).contains(&l.cx()) && (y as f32..(y + h) as f32).contains(&l.cy()));
    json!({
        "app": env!("CARGO_PKG_VERSION"), "league": league, "screen": format!("{}x{}", f.w, f.h), "kind": s.kind, "what": s.what,
        "read": lines.iter().filter(inside).map(|l| l.text.as_str()).collect::<Vec<_>>(),
        "picture": spot.and_then(|r| picture(f, r)).map(|b| base64::engine::general_purpose::STANDARD.encode(b)),
    })
}

/// The id to send under, or None if the player did not agree. Test runs never use the real inbox.
fn allowed(sh: &Shared) -> Option<String> {
    let c = sh.cfg.read();
    (c.share_reports == Some(true) && c.share_id.len() == 32 && (!sh.test_mode || std::env::var_os("LOOTLENS_INBOX").is_some())).then(|| c.share_id.clone())
}

/// Sends in the background, a few at a time. What cannot be sent is dropped; the report on this computer stays.
pub struct Outbox {
    sh: Arc<Shared>,
    tx: Sender<Value>,
}

impl Outbox {
    pub fn new(sh: Arc<Shared>) -> Self {
        let (tx, rx) = bounded::<Value>(20);
        let s = sh.clone();
        std::thread::spawn(move || {
            let agent = agent();
            for v in rx {
                for wait in [5, 60, 0] {
                    let Some(id) = allowed(&s) else { break }; // switched off while it waited
                    match agent.post(&inbox()).set("x-lootlens-id", &id).send_json(&v) {
                        Ok(_) => s.hud.lock().shared += 1,
                        Err(ureq::Error::Transport(e)) if wait > 0 => {
                            log::info!("problem report not sent, trying again in {wait} s: {:?}", e.kind());
                            std::thread::sleep(Duration::from_secs(wait));
                            continue;
                        }
                        Err(ureq::Error::Status(c, _)) => log::info!("the inbox refused a problem report: HTTP {c}"),
                        Err(e) => log::info!("problem report not sent: {:?}", e.kind()),
                    }
                    break;
                }
                std::thread::sleep(Duration::from_secs(3)); // the inbox takes 30 a minute
            }
        });
        Self { sh, tx }
    }

    pub fn send(&self, f: &FullFrame, found: &[Suspicion], lines: &[OcrLine], title: Option<Rect4>) {
        if allowed(&self.sh).is_some() {
            for s in found {
                let _ = self.tx.try_send(report(f, s, lines, title, &self.sh.prices.league()));
            }
        }
    }
}

/// Delete everything this player sent, and forget the id it was sent under.
pub fn delete_sent(sh: Arc<Shared>) {
    std::thread::spawn(move || {
        let id = sh.cfg.read().share_id.clone();
        let msg = match agent().delete(&inbox()).set("x-lootlens-id", &id).call().map(|r| r.into_json::<Value>()) {
            Ok(Ok(v)) => {
                sh.cfg.write().share_id = new_id();
                sh.save_cfg();
                format!("Deleted {} reports.", v["deleted"].as_u64().unwrap_or(0))
            }
            Err(e) => format!("Not deleted, please try again: {}", e.kind()),
            Ok(Err(e)) => format!("Not deleted, please try again: {e}"),
        };
        sh.hud.lock().share_note = msg;
    });
}

// ------------------------------------------------------------------ new versions
/// The newest release on GitHub, if it is newer than this one.
pub fn newer_version() -> Option<String> {
    let v: Value = agent().get("https://api.github.com/repos/dhiaa-a/lootlens/releases/latest").call().ok()?.into_json().ok()?;
    let tag = v["tag_name"].as_str()?.trim_start_matches('v').to_string();
    (numbers(&tag)? > numbers(env!("CARGO_PKG_VERSION"))?).then_some(tag)
}

fn numbers(v: &str) -> Option<Vec<u32>> {
    v.split('.').map(|p| p.parse().ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> FullFrame {
        FullFrame { data: vec![90; 2560 * 1440 * 4], w: 2560, h: 1440 }
    }

    #[test]
    fn only_the_label_is_cut_out() {
        let chat = OcrLine::new("#SomePlayer: hello", 20, 1000, 400, 22);
        let label = OcrLine::new("CHAOS 0RB", 1000, 700, 190, 23);
        let s = Suspicion::new("near-miss", "x".into(), Some((1000, 700, 190, 23)), 0.0);
        let f = frame();
        assert_eq!(cutout(&f, &s, &[], None), Some((986, 688, 218, 47)));
        let r = report(&f, &s, &[chat, label], None, "L");
        assert_eq!(r["read"], json!(["CHAOS 0RB"]));
        assert_eq!(r["screen"], "2560x1440");
        let png = base64::engine::general_purpose::STANDARD.decode(r["picture"].as_str().unwrap()).unwrap();
        assert_eq!(image::load_from_memory(&png).unwrap().width(), 218);
        // a cell at the edge of the screen stays inside it
        let s = Suspicion::new("stash", "x".into(), Some((0, 1400, 70, 70)), 0.0);
        assert_eq!(cutout(&f, &s, &[], None), Some((0, 1396, 74, 44)));
    }

    #[test]
    fn a_tooltip_is_cut_out_without_what_is_around_it() {
        let lines: Vec<OcrLine> = [("DAMNATION SHELTER", 900, 300, 300, 30), ("CHAMPION CUIRASS", 910, 340, 280, 30), ("Armour: 500", 980, 400, 140, 22), ("+90 to maximum Life", 930, 440, 240, 22),
            ("#Player: far below", 940, 900, 220, 22), ("SOMEONE", 1500, 420, 200, 22)].map(|(t, x, y, w, h)| OcrLine::new(t, x, y, w, h)).into();
        let s = Suspicion::new("copy", "x".into(), Some((1300, 800, 70, 70)), 0.0);
        let f = frame();
        for title in [&lines[0], &lines[1]] {
            assert_eq!(cutout(&f, &s, &lines, Some((title.x, title.y, title.w, title.h))), Some((876, 284, 348, 194)));
        }
        assert_eq!(cutout(&f, &s, &lines, None), None); // no tooltip, no picture
        assert!(picture(&f, (876, 284, 348, 194)).unwrap().starts_with(&[0xff, 0xd8]));
    }

    #[test]
    fn ids_and_versions() {
        let (a, b) = (new_id(), new_id());
        assert!(a.len() == 32 && a != b && a.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(numbers("0.10.0") > numbers("0.9.9"));
        assert!(numbers("1.0-beta").is_none());
    }
}
