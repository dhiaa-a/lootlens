//! Hotkey actions (run on their own thread; they only touch shared state).

use crossbeam_channel::Receiver;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::config::{MIN_SHOW_PRESETS, UNITS, fmt_threshold};
use crate::shared::Shared;
use crate::win::Hotkey;

pub fn actions_thread(sh: Arc<Shared>, rx: Receiver<Hotkey>) {
    while let Ok(hk) = rx.recv() {
        if sh.stopping() {
            break;
        }
        match hk {
            Hotkey::Toggle => {
                sh.overlay_hidden.fetch_xor(true, Ordering::AcqRel);
            }
            Hotkey::Details => {
                sh.details.fetch_xor(true, Ordering::AcqRel);
            }
            Hotkey::Reset => sh.reset_req.store(true, Ordering::Release),
            Hotkey::Snapshot => {
                sh.snap_req.store(true, Ordering::Release);
                sh.hud.lock().toast("Snapshot saved to ~/.lootlens/snapshots");
            }
            Hotkey::Options => sh.options_req.store(true, Ordering::Release),
            Hotkey::CycleUnit => {
                let msg = {
                    let mut c = sh.cfg.write();
                    let i = UNITS.iter().position(|u| *u == c.display_unit).unwrap_or(0);
                    c.display_unit = UNITS[(i + 1) % UNITS.len()].to_string();
                    format!("Prices in {}", c.display_unit)
                };
                sh.save_cfg();
                sh.hud.lock().toast(msg);
            }
            Hotkey::CycleMin => {
                let msg = {
                    let mut c = sh.cfg.write();
                    let cur = (c.min_show_value, c.min_show_unit.clone());
                    let i = MIN_SHOW_PRESETS.iter().position(|p| p.0 == cur.0 && p.1 == cur.1).map_or(0, |i| i + 1);
                    let p = MIN_SHOW_PRESETS[i % MIN_SHOW_PRESETS.len()];
                    (c.min_show_value, c.min_show_unit) = (p.0, p.1.to_string());
                    format!("Showing {}", fmt_threshold(p.0, p.1))
                };
                sh.save_cfg();
                sh.hud.lock().toast(msg);
            }
            Hotkey::LeadDown | Hotkey::LeadUp => {
                let msg = {
                    let mut c = sh.cfg.write();
                    c.lead_ms = (c.lead_ms + if hk == Hotkey::LeadUp { 4.0 } else { -4.0 }).clamp(-40.0, 60.0);
                    format!("Badge lead {:+.0} ms  ([ less · ] more)", c.lead_ms)
                };
                sh.save_cfg();
                sh.hud.lock().toast(msg);
            }
            Hotkey::CycleLookup => {
                let msg = {
                    let mut c = sh.cfg.write();
                    c.lookup_enabled = !c.lookup_enabled;
                    format!("Item lookup {}", if c.lookup_enabled { "on" } else { "off" })
                };
                sh.save_cfg();
                sh.hud.lock().toast(msg);
            }
        }
    }
}
