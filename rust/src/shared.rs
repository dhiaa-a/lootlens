//! State shared between the capture, scanner, trade and UI threads.

use parking_lot::{Mutex, RwLock};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::config::Config;
use crate::follower::{FollowFrame, FollowerCore};
use crate::prices::PriceBook;
use crate::stash::{CellMark, IconLib, PanelSummary};
use crate::tracker::Session;
use crate::earnings::Earnings;
use crate::wealth::Wealth;
use crate::zones::ZoneTracker;
use crate::trade::{LookupEntry, LookupReq, TradeData};
use crossbeam_channel::Sender;
use std::collections::HashMap;
use crate::util::unix_now;
use crate::win::Rect4;

#[derive(Clone, Copy, Debug, Default)]
pub struct GameWin {
    pub hwnd: Option<isize>,
    pub rect: Option<Rect4>, // client area in virtual-screen pixels, clamped to the desktop
    pub active: bool,        // found, visible and focused (or our own window is)
}

pub struct FullFrame {
    pub data: Vec<u8>, // BGRA
    pub w: i32,
    pub h: i32,
}

#[derive(Default)]
pub struct HudState {
    pub session: Session,
    pub zone: Option<String>,
    pub status: String,
    pub problems: usize, // saved by the problem reports this session
    pub shared: usize,   // of those, sent to the inbox
    pub share_note: String,
    pub newer: Option<String>, // version to download
    pub clip: Option<(String, f64)>,
    pub toast: Option<(String, f64)>,
}

impl HudState {
    pub fn toast(&mut self, text: impl Into<String>) {
        self.toast = Some((text.into(), unix_now()));
    }
}

#[derive(Default)]
pub struct Marks {
    pub items: Vec<CellMark>,
    pub at: Option<std::time::Instant>,
    pub open: [bool; 2], // stash, inventory
    pub panels: [Option<PanelSummary>; 2],
}

pub struct Shared {
    pub cfg: RwLock<Config>,
    pub prices: Arc<PriceBook>,
    pub game: RwLock<GameWin>,
    pub follow: Mutex<FollowerCore>,
    pub frame: Mutex<Arc<FollowFrame>>,
    pub hud: Mutex<HudState>,
    pub zones: Mutex<ZoneTracker>,
    pub wealth: Mutex<Wealth>,
    pub earnings: Mutex<Earnings>,
    pub filter: Mutex<Option<crate::filter::Report>>, // what the last written loot filter contains
    pub full_req: AtomicBool,
    pub full_frame: Mutex<Option<FullFrame>>,
    pub reset_req: AtomicBool,
    pub snap_req: AtomicBool,
    pub overlay_hidden: AtomicBool,
    pub details: AtomicBool, // the panel with everything (Ctrl+Alt+I) is open
    pub options_req: AtomicBool,
    pub own_hwnds: Mutex<Vec<isize>>,
    pub stop: AtomicBool,
    pub icon_lib: RwLock<Option<Arc<IconLib>>>,
    pub marks: Mutex<Marks>,
    pub trade: RwLock<Option<Arc<TradeData>>>,
    pub lookups: Mutex<HashMap<String, LookupEntry>>,
    pub lookup_tx: Sender<LookupReq>,
    pub test_mode: bool, // overrides from the command line: never written to config.json
}

impl Shared {
    pub fn new(cfg: Config, prices: Arc<PriceBook>, lookup_tx: Sender<LookupReq>, test_mode: bool) -> Arc<Self> {
        let mut hud = HudState::default();
        if test_mode && std::env::var_os("LOOTLENS_SEED_ZONES").is_some() {
            (hud.session.started, hud.session.total_ex) = (unix_now() - 5700.0, 1101.0);
        }
        Arc::new(Self {
            cfg: RwLock::new(cfg),
            prices,
            game: RwLock::new(GameWin::default()),
            follow: Mutex::new(FollowerCore::new()),
            frame: Mutex::new(Arc::new(FollowFrame::default())),
            hud: Mutex::new(hud),
            zones: Mutex::new(if test_mode && std::env::var_os("LOOTLENS_SEED_ZONES").is_some() { ZoneTracker::seeded(crate::util::unix_now()) } else if test_mode { ZoneTracker::new() } else { ZoneTracker::load() }),
            wealth: Mutex::new(if test_mode && std::env::var_os("LOOTLENS_SEED_ZONES").is_some() { Wealth::seeded(crate::util::unix_now()) } else if test_mode { Wealth::default() } else { Wealth::load() }),
            earnings: Mutex::new(if test_mode && std::env::var_os("LOOTLENS_SEED_ZONES").is_some() { Earnings::seeded(crate::util::unix_now()) } else if test_mode { Earnings::default() } else { Earnings::load() }),
            filter: Mutex::new(None),
            full_req: AtomicBool::new(false),
            full_frame: Mutex::new(None),
            reset_req: AtomicBool::new(false),
            snap_req: AtomicBool::new(false),
            overlay_hidden: AtomicBool::new(false),
            details: AtomicBool::new(false),
            options_req: AtomicBool::new(false),
            own_hwnds: Mutex::new(vec![]),
            stop: AtomicBool::new(false),
            icon_lib: RwLock::new(None),
            marks: Mutex::new(Marks::default()),
            trade: RwLock::new(None),
            lookups: Mutex::new(HashMap::new()),
            lookup_tx,
            test_mode,
        })
    }

    pub fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    pub fn save_cfg(&self) {
        if !self.test_mode {
            self.cfg.read().save();
        }
    }
}
