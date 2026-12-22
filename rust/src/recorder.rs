//! Self-check recordings (`--record`): the game picture next to what LootLens made of it.
//!
//! Off unless asked for. While the game is focused, a frame is saved when something worth checking happens
//! (a price was shown, a drop was counted, the stash or the bags were valued, a tooltip got no price), plus
//! one every minute. Files stay in `~/.lootlens/recordings`; only the newest [`KEEP`] are kept.

use crossbeam_channel::{Sender, bounded};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;

use crate::shared::FullFrame;
use crate::util::app_dir;

const KEEP: usize = 300; // about 1 MB each
const GAP_S: f64 = 4.0; // per kind of event
const TICK_S: f64 = 60.0;

pub struct Recorder {
    tx: Sender<(PathBuf, FullFrame, Value)>,
    last: HashMap<&'static str, (f64, String)>, // kind -> when, what
}

impl Recorder {
    /// `None` unless the app was started with `--record`.
    pub fn from_args() -> Option<Self> {
        std::env::args().any(|a| a == "--record").then(Self::start)
    }

    fn start() -> Self {
        let dir = app_dir().join("recordings");
        let _ = std::fs::create_dir_all(&dir);
        log::info!("recording for self-checks to {}", dir.display());
        let (tx, rx) = bounded::<(PathBuf, FullFrame, Value)>(2);
        std::thread::spawn(move || {
            for (stem, f, info) in rx {
                let rgb: Vec<u8> = f.data.chunks_exact(4).flat_map(|p| [p[2], p[1], p[0]]).collect();
                let Some(img) = image::RgbImage::from_raw(f.w as u32, f.h as u32, rgb) else { continue };
                if let Ok(out) = std::fs::File::create(stem.with_extension("jpg")) {
                    let _ = image::codecs::jpeg::JpegEncoder::new_with_quality(std::io::BufWriter::new(out), 88).encode_image(&img);
                }
                let _ = std::fs::write(stem.with_extension("json"), info.to_string());
                prune(&dir);
            }
        });
        Self { tx, last: HashMap::new() }
    }

    /// Which of these events are new? `events` are (kind, what happened); an empty text means "nothing".
    pub fn due(&mut self, events: &[(&'static str, String)], now: f64) -> Vec<&'static str> {
        let mut out = vec![];
        for (kind, what) in events {
            let old = self.last.get(kind);
            if what.is_empty() || old.is_some_and(|o| o.1 == *what || now - o.0 < GAP_S) {
                continue;
            }
            self.last.insert(kind, (now, what.clone()));
            out.push(*kind);
        }
        if self.last.get("tick").is_none_or(|t| now - t.0 >= TICK_S) {
            self.last.insert("tick", (now, String::new()));
            out.push("tick");
        }
        out
    }

    /// Hand a frame to the writer; dropped if it is still busy, so the game is never held up.
    pub fn save(&self, stamp: &str, kinds: &[&str], frame: FullFrame, info: Value) {
        let _ = self.tx.try_send((app_dir().join("recordings").join(format!("{stamp}-{}", kinds.join("+"))), frame, info));
    }
}

fn prune(dir: &std::path::Path) {
    let mut jpgs: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "jpg")).collect();
    jpgs.sort(); // names start with the time
    for p in jpgs.iter().rev().skip(KEEP) {
        let _ = std::fs::remove_file(p);
        let _ = std::fs::remove_file(p.with_extension("json"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_news_is_recorded() {
        let mut r = Recorder { tx: bounded(1).0, last: HashMap::new() };
        let ev = |t: &str| vec![("hover", t.to_string())];
        assert_eq!(r.due(&ev("Chaos Orb"), 0.0), ["hover", "tick"]);
        assert!(r.due(&ev("Chaos Orb"), 10.0).is_empty()); // same thing
        assert!(r.due(&ev(""), 11.0).is_empty());
        assert_eq!(r.due(&ev("Divine Orb"), 12.0), ["hover"]);
        assert!(r.due(&ev("Regal Orb"), 13.0).is_empty()); // too soon
        assert_eq!(r.due(&ev("Regal Orb"), 61.0), ["hover", "tick"]);
    }
}
