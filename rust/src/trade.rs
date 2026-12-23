//! Trade-site lookups for base and magic items.
//!
//! Hovering a normal or magic item in the stash/inventory looks up comparable
//! *listings* on the official PoE2 trade site and shows the cheapest, average
//! and highest asking price of the cheapest results, with warnings when the
//! numbers are unreliable. These are asking prices; the trade API exposes no
//! sales history.
//!
//! GGG's rules (<https://www.pathofexile.com/developer/docs>): identify the app
//! in the User-Agent, respect `X-Rate-Limit-*`/`Retry-After`, no hammering. We
//! read the limits from every answer and stay inside all of them (the strict one is
//! 30 searches per 5 minutes, then a 30-minute ban), remember every answer for half an hour and only look up after the cursor has
//! rested on an item for a moment. What does not fit right now waits in line (see [`Line`]) instead of failing.

use anyhow::{Result, anyhow, bail};
use crossbeam_channel::Receiver;
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use crate::matcher::{normalize, ratio100};
use crate::shared::Shared;
use crate::smart::{self, Confidence, Estimate, GearText, Target};
use crate::uniques;
use crate::util::{app_dir, unix_now};

pub const LOOKUP_ID: u64 = u64::MAX - 7; // follower id of the tooltip anchor
const API: &str = "https://www.pathofexile.com/api/trade2";
const CACHE_TTL: Duration = Duration::from_secs(1800);

#[derive(Clone, Debug, Default, PartialEq)]
pub enum LookupState {
    #[default]
    Pending,
    Ready,
    Usual, // a cheap unique with ordinary rolls: poe.ninja's price will do, nothing was searched
    NoListings,
    Failed(String),
}

/// What the overlay shows next to a hovered base/magic item.
#[derive(Clone, Debug, Default)]
pub struct LookupCard {
    pub title: String,
    pub state: LookupState,
    pub low_ex: f64,
    pub avg_ex: f64,
    pub high_ex: f64,
    pub total: u32,   // total matching listings on the trade site
    pub sampled: u32, // how many (cheapest first) the stats are computed from
    pub caution: Vec<String>,
    pub extra_l: f32, // tooltip panel extent beyond the tracked header box (px), so the card sits outside it
    pub extra_r: f32,
    pub due: f64, // while pending: when its turn comes (unix time, 0 = being looked up)
    pub usual_ex: Option<f64>, // uniques: what poe.ninja says for the name
    pub smart: Option<Estimate>, // rare items: estimated from comparable listings (avg = the estimate)
}

// ------------------------------------------------------------- static data
#[derive(Clone, Debug)]
pub struct StatDef {
    pub id: String,
    pub norm: String, // template with numbers as '#', lower-case
    pub prio: u8,     // 0 explicit, 1 implicit, 2.. others
    pub nnums: usize,
}

pub struct TradeData {
    bases: Vec<(String, String, usize)>, // (normalised, canonical, word count)
    stats: Vec<StatDef>,
    enchants: Vec<StatDef>,
}

static NUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[+-]?\d+(?:\.\d+)?").unwrap());

/// "+30% to Fire Resistance" -> ("#% to fire resistance", [30.0])
pub fn stat_template(text: &str) -> (String, Vec<f64>) {
    let nums: Vec<f64> = NUM.find_iter(text).filter_map(|m| m.as_str().trim_start_matches('+').parse().ok()).collect();
    let t = NUM.replace_all(text, "#");
    let t: String = t.chars().map(|c| if c.is_alphanumeric() || c == '#' || c == '%' || c == '\'' { c.to_ascii_lowercase() } else { ' ' }).collect();
    (t.split_whitespace().collect::<Vec<_>>().join(" "), nums)
}

impl TradeData {
    pub fn from_json(items: &Value, stats: &Value) -> Self {
        let mut bases = std::collections::BTreeMap::new();
        for g in items["result"].as_array().into_iter().flatten() {
            for e in g["entries"].as_array().into_iter().flatten() {
                if e.get("name").is_none() {
                    if let Some(t) = e["type"].as_str() {
                        bases.insert(normalize(t), t.to_string());
                    }
                }
            }
        }
        let (mut defs, mut enchants) = (Vec::new(), Vec::new());
        for g in stats["result"].as_array().into_iter().flatten() {
            let prio = match g["id"].as_str() {
                Some("explicit") => 0,
                Some("implicit") => 1,
                Some("desecrated") => 2,
                Some("fractured") => 3,
                Some("crafted") => 4,
                Some("enchant") => 5,
                _ => continue,
            };
            for e in g["entries"].as_array().into_iter().flatten() {
                if let (Some(id), Some(text)) = (e["id"].as_str(), e["text"].as_str()) {
                    let (norm, _) = stat_template(text);
                    let d = StatDef { id: id.to_string(), nnums: text.matches('#').count(), norm, prio };
                    if prio == 5 { enchants.push(d) } else { defs.push(d) }
                }
            }
        }
        Self { bases: bases.into_iter().map(|(n, c)| { let k = n.split(' ').count(); (n, c, k) }).collect(), stats: defs, enchants }
    }

    pub fn n_bases(&self) -> usize {
        self.bases.len()
    }

    /// The longest known base type found in a (possibly OCR-damaged) header such as
    /// "Sturdy Heavy Belt of the Whale". Exact and fuzzy (>= 90%) word-window matches are
    /// weighed together so a short exact base ("Heavy") cannot shadow a damaged longer one.
    pub fn find_base(&self, header: &str) -> Option<String> {
        let h = normalize(header);
        let words: Vec<&str> = h.split_whitespace().collect();
        let mut best: Option<(usize, f64, &str)> = None; // (base length, score, canonical)
        for len in 1..=4.min(words.len()) {
            for win in words.windows(len) {
                let cand = win.join(" ");
                for (n, c, k) in &self.bases {
                    if *k != len {
                        continue;
                    }
                    let score = if *n == cand {
                        100.0
                    } else if cand.len() >= 5 && (n.len() as i64 - cand.len() as i64).abs() <= 2 {
                        ratio100(&cand, n)
                    } else {
                        continue;
                    };
                    if score >= 90.0 && best.is_none_or(|b| n.len() > b.0 || (n.len() == b.0 && score > b.1)) {
                        best = Some((n.len(), score, c));
                    }
                }
            }
        }
        best.map(|b| b.2.to_string())
    }

    /// Trade id of a modifier text. `local` picks the variant that changes the item itself, where the site has one.
    pub fn stat_id(&self, text: &str, local: bool) -> Option<String> {
        let own = local.then(|| format!("{} local", stat_template(text).0));
        own.and_then(|n| self.stats.iter().find(|d| d.norm == n)).or_else(|| self.match_stat(text).map(|m| m.0)).map(|d| d.id.clone())
    }

    /// A corruption bonus: its trade id and numbers.
    pub fn enchant(&self, line: &str) -> Option<(String, Vec<f64>)> {
        let (norm, nums) = stat_template(line);
        self.enchants.iter().find(|d| d.norm == norm).map(|d| (d.id.clone(), nums))
    }

    /// Best stat definition for one OCR'd mod line (None below the confidence threshold).
    pub fn match_stat(&self, line: &str) -> Option<(&StatDef, Vec<f64>, f64)> {
        let (norm, nums) = stat_template(line);
        if norm.len() < 6 {
            return None;
        }
        let mut best: Option<(f64, &StatDef)> = None;
        for d in &self.stats {
            if (d.norm.len() as i64 - norm.len() as i64).abs() > 4 || d.nnums != nums.len() {
                continue; // the number of rolled values must match the template's '#' count
            }
            let s = ratio100(&norm, &d.norm);
            if s >= 92.0 && best.is_none_or(|b| s > b.0 || (s == b.0 && d.prio < b.1.prio)) {
                best = Some((s, d));
            }
        }
        best.map(|(s, d)| (d, nums, s))
    }
}

fn cache_file(name: &str) -> PathBuf {
    app_dir().join("cache").join(name)
}

pub fn load_trade_data(agent: &ureq::Agent) -> Result<TradeData> {
    let fetch = |name: &str, url: &str| -> Result<Value> {
        let p = cache_file(name);
        let fresh = std::fs::metadata(&p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|e| e < Duration::from_secs(7 * 86400));
        if fresh {
            if let Ok(v) = std::fs::read_to_string(&p).map_err(anyhow::Error::from).and_then(|t| Ok(serde_json::from_str(&t)?)) {
                return Ok(v);
            }
        }
        let v: Value = agent.get(url).call()?.into_json()?;
        let _ = std::fs::create_dir_all(p.parent().unwrap());
        let _ = std::fs::write(&p, v.to_string());
        Ok(v)
    };
    let items = fetch("trade_items.json", &format!("{API}/data/items"))?;
    let stats = fetch("trade_stats.json", &format!("{API}/data/stats"))?;
    Ok(TradeData::from_json(&items, &stats))
}

// ------------------------------------------------------------------ queries
#[derive(Clone, Debug, PartialEq)]
pub struct LookupQuery {
    pub base: String,
    pub rarity: &'static str, // "normal" | "magic"
    pub ilvl_min: Option<i32>,
    pub ilvl_max: Option<i32>,
    pub stats: Vec<(String, Option<f64>)>, // (trade stat id, minimum value)
}

impl LookupQuery {
    pub fn key(&self) -> String {
        let mut s: Vec<String> = self.stats.iter().map(|(i, m)| format!("{i}>={}", m.unwrap_or(0.0))).collect();
        s.sort();
        format!("{}|{}|{:?}-{:?}|{}", self.base, self.rarity, self.ilvl_min, self.ilvl_max, s.join(","))
    }

    pub fn body(&self) -> Value {
        let mut query = json!({"status": {"option": "available"}, "type": self.base});
        if !self.stats.is_empty() {
            let filters: Vec<Value> = self.stats.iter().map(|(id, min)| match min {
                Some(m) => json!({"id": id, "value": {"min": m}}),
                None => json!({"id": id}),
            }).collect();
            query["stats"] = json!([{"type": "and", "filters": filters}]);
        }
        let mut misc = json!({});
        if let Some(a) = self.ilvl_min {
            misc["ilvl"]["min"] = json!(a);
        }
        if let Some(b) = self.ilvl_max {
            misc["ilvl"]["max"] = json!(b);
        }
        query["filters"] = json!({"type_filters": {"filters": {"rarity": {"option": self.rarity}}}});
        if misc.as_object().is_some_and(|m| !m.is_empty()) {
            query["filters"]["misc_filters"] = json!({"filters": misc});
        }
        json!({"query": query, "sort": {"price": "asc"}})
    }
}

/// Statistics + cautions from listing prices (already in exalted orbs).
pub fn summarize(prices_ex: &[f64], total: u32, title: String) -> LookupCard {
    let mut card = LookupCard { title, total, sampled: prices_ex.len() as u32, ..Default::default() };
    if prices_ex.is_empty() {
        card.state = if total == 0 { LookupState::NoListings } else { LookupState::Failed("listings had no usable prices".into()) };
        return card;
    }
    card.state = LookupState::Ready;
    card.low_ex = prices_ex.iter().copied().fold(f64::MAX, f64::min);
    card.high_ex = prices_ex.iter().copied().fold(f64::MIN, f64::max);
    card.avg_ex = prices_ex.iter().sum::<f64>() / prices_ex.len() as f64;
    if total < 5 {
        card.caution.push(format!("thin market ({total} listing{}): price unreliable", if total == 1 { "" } else { "s" }));
    }
    if total >= 150 {
        card.caution.push(format!("crowded ({total} listings): asking prices race to the bottom"));
    }
    if card.low_ex > 0.0 && card.high_ex >= 4.0 * card.low_ex {
        card.caution.push("wide spread: the average is skewed".into());
    }
    card
}

// ------------------------------------------------------------------- client
/// Keeps one endpoint inside the server's request limits, with one request to spare in each window.
struct Limiter {
    rules: Vec<(usize, f64)>, // at most n requests per period (seconds)
    sent: Vec<f64>,
    blocked_until: f64,
    gap: f64, // never two requests closer together than this
}

/// "5:10:60,30:300:1800" -> [(5, 10), (30, 300)]
fn parse_rules(h: &str) -> Vec<(usize, f64)> {
    h.split(',').filter_map(|r| {
        let mut p = r.split(':');
        Some((p.next()?.trim().parse().ok()?, p.next()?.trim().parse().ok()?))
    }).collect()
}

impl Limiter {
    fn new(rules: &str) -> Self {
        Self { rules: parse_rules(rules), sent: vec![], blocked_until: 0.0, gap: 1.0 }
    }

    /// Seconds until there is room for `n` more requests.
    fn wait(&self, now: f64, n: usize) -> f64 {
        let mut w = (self.blocked_until - now).max(self.sent.last().map_or(0.0, |t| t + self.gap - now)).max(0.0);
        for &(max, period) in &self.rules {
            let cap = max.saturating_sub(1).max(1);
            let recent: Vec<f64> = self.sent.iter().copied().filter(|t| now - t < period).collect();
            let n = n.min(cap);
            if recent.len() + n > cap {
                w = w.max(recent[recent.len() + n - cap - 1] + period - now);
            }
        }
        w
    }

    fn record(&mut self, now: f64) {
        self.sent.push(now);
        let longest = self.rules.iter().map(|r| r.1).fold(60.0, f64::max);
        self.sent.retain(|t| now - t < longest);
    }

    /// Adopt the limits the server states, and requests it counted that we do not know of (an earlier run).
    fn learn(&mut self, rules: Option<&str>, state: Option<&str>, now: f64) {
        if let Some(r) = rules.map(parse_rules).filter(|r| !r.is_empty()) {
            self.rules = r;
        }
        for (count, period) in state.map(parse_rules).unwrap_or_default() {
            let known = self.sent.iter().filter(|t| now - **t < period).count();
            for _ in known..count {
                self.sent.push(now - 0.5 * period); // unknown age: assume the middle of the window
            }
            self.sent.sort_by(|a, b| a.partial_cmp(b).unwrap());
        }
    }
}

/// Our own ceiling for searches and fetches together. Besides its stated limits the site has an unstated one: three
/// test series got a 10-minute block without any limit headers (12 requests in 13 s, 26 in 62 s, and 12 a minute kept
/// up for two minutes). The block probably covers the player's own trade browsing too, so stay at half of that.
const PACE: &str = "6:30,7:60";

fn block_file() -> PathBuf {
    cache_file("trade_block.txt")
}

fn saved_block() -> f64 {
    std::fs::read_to_string(block_file()).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0.0)
}

/// What one item takes at least: a search, and the cheapest offers it found. A lookup starts when there is room for both.
const PER_ITEM: usize = 2;
/// Seconds between two items when many are waiting (see PACE).
const ITEM_S: f64 = 20.0;
/// If the site itself asks for a longer break than this, say so instead of waiting in line.
const MAX_PAUSE_S: f64 = 60.0;

fn pause_text(s: f64) -> String {
    format!("the trade site wants a break: ready in {}", if s < 90.0 { format!("{s:.0} s") } else { format!("{:.0} min", (s / 60.0).ceil()) })
}

pub struct TradeClient {
    agent: ureq::Agent,
    search: Mutex<Limiter>,
    fetch: Mutex<Limiter>,
    pace: Mutex<Limiter>, // both together, see PACE
    api: String,
    // answers of the last half hour: the same item again, copied after it was hovered, or another copy of it, costs nothing
    searches: Mutex<HashMap<String, (Instant, Found)>>,
    offers: Mutex<HashMap<String, (Instant, Value)>>,
    patient: bool, // batch evaluation: wait as long as it takes
}

#[derive(Clone)]
struct Found {
    id: String,
    ids: Vec<String>,
    total: u32,
}

impl TradeClient {
    pub fn new(contact: &str) -> Self {
        let ua = if contact.trim().is_empty() { "LootLens/0.3 (PoE2 price overlay)".to_string() } else { format!("LootLens/0.3 (PoE2 price overlay; {})", contact.trim()) };
        Self {
            agent: ureq::AgentBuilder::new().user_agent(&ua).timeout(Duration::from_secs(20)).build(),
            search: Mutex::new(Limiter::new("5:10:60,15:60:300,30:300:1800")),
            fetch: Mutex::new(Limiter::new("12:4:10,16:12:300,50:300:300")),
            pace: Mutex::new(Limiter { blocked_until: saved_block(), ..Limiter::new(PACE) }),
            api: API.into(),
            searches: Default::default(),
            offers: Default::default(),
            patient: false,
        }
    }

    pub fn patient(mut self) -> Self {
        self.patient = true;
        self
    }

    pub fn agent(&self) -> &ureq::Agent {
        &self.agent
    }

    /// Seconds until there is room for a search and its offers.
    fn wait(&self) -> f64 {
        let now = unix_now();
        self.search.lock().wait(now, 1).max(self.fetch.lock().wait(now, 1)).max(self.pace.lock().wait(now, PER_ITEM))
    }

    /// Seconds left of a break the site asked for.
    fn paused(&self) -> f64 {
        self.pace.lock().blocked_until - unix_now()
    }

    fn call(&self, lim: &Mutex<Limiter>, req: ureq::Request, body: Option<&Value>) -> Result<Value> {
        let (mut lim, mut pace) = (lim.lock(), self.pace.lock());
        pace.blocked_until = pace.blocked_until.max(saved_block()); // another LootLens process may have been blocked
        let pause = pace.blocked_until - unix_now();
        if pause > 5.0 && !self.patient {
            bail!(pause_text(pause));
        }
        let wait = lim.wait(unix_now(), 1).max(pace.wait(unix_now(), 1));
        if wait > 0.0 {
            std::thread::sleep(Duration::from_secs_f64(wait));
        }
        lim.record(unix_now());
        pace.record(unix_now());
        let r = match body {
            Some(b) => req.set("Content-Type", "application/json").send_json(b.clone()),
            None => req.call(),
        };
        match r {
            Ok(resp) => {
                lim.learn(resp.header("X-Rate-Limit-Ip"), resp.header("X-Rate-Limit-Ip-State"), unix_now());
                Ok(resp.into_json()?)
            }
            Err(ureq::Error::Status(429, resp)) => {
                let wait = resp.header("Retry-After").and_then(|v| v.parse::<f64>().ok()).unwrap_or(60.0);
                pace.blocked_until = unix_now() + wait;
                // a restart must not run into the same block
                let _ = std::fs::write(block_file(), format!("{}", pace.blocked_until));
                let h = |n: &str| resp.header(n).unwrap_or("-").to_string();
                log::warn!("trade site 429 ({}): rules {} state {} retry after {wait}; sent by us {:?}", h("X-Rate-Limit-Policy"), h("X-Rate-Limit-Ip"), h("X-Rate-Limit-Ip-State"),
                    pace.sent.iter().map(|t| (unix_now() - t).round()).collect::<Vec<_>>());
                bail!(pause_text(wait))
            }
            Err(ureq::Error::Status(c, resp)) => bail!("trade site answered HTTP {c}: {}", resp.into_string().unwrap_or_default().chars().take(160).collect::<String>()),
            Err(e) => Err(anyhow!("trade site unreachable: {e}")),
        }
    }

    fn find(&self, league: &str, body: &Value) -> Result<Found> {
        let key = format!("{league} {body}");
        let mut known = self.searches.lock();
        known.retain(|_, f| f.0.elapsed() < CACHE_TTL);
        if let Some((_, f)) = known.get(&key) {
            return Ok(f.clone());
        }
        let enc: String = league.bytes().map(|b| if b.is_ascii_alphanumeric() || b == b'-' { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
        let v = self.call(&self.search, self.agent.post(&format!("{}/search/poe2/{enc}", self.api)), Some(body))?;
        let ids: Vec<String> = v["result"].as_array().into_iter().flatten().filter_map(|v| v.as_str()).take(10).map(str::to_string).collect();
        let found = Found { id: v["id"].as_str().unwrap_or("").to_string(), total: if ids.is_empty() { 0 } else { v["total"].as_u64().unwrap_or(0) as u32 }, ids };
        known.insert(key, (Instant::now(), found.clone()));
        Ok(found)
    }

    /// The cheapest ten listings of a search, as the site returns them.
    fn listings(&self, f: &Found) -> Result<Vec<Value>> {
        let mut known = self.offers.lock();
        known.retain(|_, o| o.0.elapsed() < CACHE_TTL);
        let new: Vec<&str> = f.ids.iter().filter(|i| !known.contains_key(*i)).map(String::as_str).collect();
        if !new.is_empty() {
            let v = self.call(&self.fetch, self.agent.get(&format!("{}/fetch/{}", self.api, new.join(","))).query("query", &f.id).query("realm", "poe2"), None)?;
            for r in v["result"].as_array().into_iter().flatten() {
                if let Some(id) = r["id"].as_str() {
                    known.insert(id.to_string(), (Instant::now(), r.clone()));
                }
            }
        }
        Ok(f.ids.iter().filter_map(|i| known.get(i).map(|o| o.1.clone())).collect())
    }

    /// Search and fetch in one go (raw listings, for the evaluation command).
    pub fn raw(&self, league: &str, body: &Value) -> Result<Vec<Value>> {
        self.listings(&self.find(league, body)?)
    }

    /// Run the search + fetch the cheapest 10 listings. `to_ex` converts (amount, currency tag) to exalted orbs.
    pub fn lookup(&self, league: &str, q: &LookupQuery, title: String, to_ex: &dyn Fn(f64, &str) -> Option<f64>) -> Result<LookupCard> {
        let found = self.find(league, &q.body())?;
        let rows = self.listings(&found)?;
        let prices: Vec<f64> = rows.iter().filter_map(|r| price_of(r, to_ex)).collect();
        let skipped = rows.len() - prices.len();
        let mut card = summarize(&prices, found.total, title);
        if skipped > 0 && card.state == LookupState::Ready {
            card.caution.push(format!("{skipped} listing(s) in currencies we can't convert were skipped"));
        }
        Ok(card)
    }

    /// Estimate a rare item from comparable listings (see `smart.rs`). `skip` leaves out one listing (evaluation).
    pub fn smart(&self, league: &str, g: &GearText, data: &TradeData, title: String, skip: &str, to_ex: &dyn Fn(f64, &str) -> Option<f64>) -> Result<LookupCard> {
        let mut card = LookupCard { title, ..Default::default() };
        let Some(cat) = smart::category(&g.class) else { bail!("can't price {} yet", g.class.to_lowercase()) };
        let keys = smart::keys(g, data);
        if keys.is_empty() {
            card.state = LookupState::Failed("no modifiers worth searching for".into());
            return Ok(card);
        }
        // what can be relaxed: ordinary stats ("at least k of n")
        let loose = keys.iter().filter(|k| !k.must && matches!(k.target, Target::Stat(_))).count();
        let fixed = keys.len() - loose;
        let labels = keys.iter().map(|k| k.label.clone()).collect();
        let next = |need: usize, total: u32| {
            // give up one stat at a time (two when nothing at all matched)
            (need > 0 && fixed + need > 1).then(|| need.saturating_sub(if total == 0 && need > 3 { 2 } else { 1 }))
        };
        self.compare(league, card, labels, fixed, loose, &|need| smart::body(cat, g.corrupted, &keys, need, 0.85), &next, skip, to_ex)
    }

    /// Estimate a unique from listings of the same version (see `uniques.rs`).
    pub fn unique(&self, league: &str, g: &GearText, data: &TradeData, title: String, to_ex: &dyn Fn(f64, &str) -> Option<f64>) -> Result<LookupCard> {
        let (mut labels, keys) = (uniques::fixed(g), uniques::keys(g, data));
        let (fixed, loose) = (labels.len(), keys.len());
        labels.extend(keys.iter().map(|k| k.label.clone()));
        let card = LookupCard { title, caution: uniques::cautions(g), ..Default::default() };
        // all rolls, then half of them, then any copy of this version
        let next = |need: usize, _: u32| (need > 0).then(|| if need == loose { need / 2 } else { 0 });
        self.compare(league, card, labels, fixed, loose, &|need| uniques::body(g, &keys, need), &next, "", to_ex)
    }

    /// Search with all `loose` conditions, loosen (`next`) until enough is listed, and estimate from that.
    /// `labels` name the `fixed` and the loose conditions.
    #[allow(clippy::too_many_arguments)]
    fn compare(&self, league: &str, mut card: LookupCard, labels: Vec<String>, fixed: usize, loose: usize, body: &dyn Fn(usize) -> Value,
               next: &dyn Fn(usize, u32) -> Option<usize>, skip: &str, to_ex: &dyn Fn(f64, &str) -> Option<f64>) -> Result<LookupCard> {
        const ENOUGH: u32 = 4;
        let mut best: Option<(Found, usize)> = None;
        let mut closest: Option<Found> = None; // the few that match on everything
        let mut need = loose;
        for _ in 0..3 {
            let mut found = self.find(league, &body(need))?;
            if found.ids.iter().any(|i| i == skip) {
                found.ids.retain(|i| i != skip);
                found.total -= 1;
            }
            let total = found.total;
            if total > 0 {
                if let Some((f, _)) = best.take().filter(|b| b.1 == loose && need < loose) {
                    closest = Some(f);
                }
                best = Some((found, need));
            }
            // a few offers now are better than a few more in half a minute
            if total >= ENOUGH || (best.is_some() && !self.patient && self.wait() > 5.0) {
                break;
            }
            let Some(n) = next(need, total) else { break };
            need = n;
        }
        let of = labels.len();
        let Some((found, need)) = best else {
            card.state = LookupState::NoListings;
            card.caution.push("nothing comparable is listed".into());
            card.smart = Some(Estimate { confidence: Confidence::Low, matched: 0, of, keys: labels, sellers: 0, at_least: true });
            return Ok(card);
        };
        // the closest are fewer than ENOUGH, so all fit into one request
        let few = closest.map(|c| c.ids).unwrap_or_default();
        let mut both = found.clone();
        both.ids.retain(|i| !few.contains(i));
        both.ids.truncate(10 - few.len());
        both.ids.extend(few.iter().cloned());
        let offers = self.listings(&both)?;
        let priced = |ids: &[String]| -> Vec<(f64, String)> {
            offers.iter().filter(|r| r["id"].as_str().is_some_and(|i| ids.iter().any(|x| x == i)))
                .filter_map(|r| Some((price_of(r, to_ex)?, r["listing"]["account"]["name"].as_str().unwrap_or("?").to_string()))).collect()
        };
        let rows = priced(&found.ids);
        card.total = found.total;
        card.sampled = rows.len() as u32;
        let Some((mut ex, lo, mut hi, sellers)) = smart::estimate(&rows) else {
            card.state = LookupState::Failed("comparable listings had no usable prices".into());
            return Ok(card);
        };
        let matched = fixed + need;
        // Items missing one of the modifiers set a floor; the few that have them all set a ceiling.
        let ceiling = smart::estimate(&priced(&few)).map(|e| e.1).filter(|c| *c > ex);
        if let Some(c) = ceiling {
            ex = (ex * c).sqrt();
            hi = c;
        }
        (card.low_ex, card.avg_ex, card.high_ex) = (lo, ex, hi);
        card.state = LookupState::Ready;
        let confidence = smart::confidence(matched, of, found.total.min(sellers as u32 * 3), lo, hi);
        card.smart = Some(Estimate { confidence, matched, of, keys: labels, sellers, at_least: matched < of && ceiling.is_none() });
        Ok(card)
    }
}

fn price_of(r: &Value, to_ex: &dyn Fn(f64, &str) -> Option<f64>) -> Option<f64> {
    let p = &r["listing"]["price"];
    to_ex(p["amount"].as_f64()?, p["currency"].as_str()?)
}

// ------------------------------------------------------------------- threads
pub struct LookupReq {
    pub key: String,
    pub title: String,
    pub query: Lookup,
    pub copied: bool, // asked for with Ctrl+C: also report in the HUD
    pub again: bool,  // second attempt
}

pub enum Lookup {
    Listings(LookupQuery), // same base, normal / magic
    Smart(Box<GearText>),  // rare, unique: find what is comparable
}

pub struct LookupEntry {
    pub card: LookupCard,
    pub at: Instant,
    pub copied: bool, // from the item's exact text (Ctrl+C)
    pub wanted: Instant, // last time its tooltip was on screen
}

impl LookupEntry {
    pub fn new(card: LookupCard, copied: bool) -> Self {
        Self { card, at: Instant::now(), copied, wanted: Instant::now() }
    }

    pub fn pending(title: String, copied: bool) -> Self {
        Self::new(LookupCard { title, ..Default::default() }, copied)
    }
}

/// The items waiting for their turn at the trade site. What was copied comes first, the newest before the others;
/// of the hovered items only the last one counts.
#[derive(Default)]
struct Line {
    waiting: Vec<LookupReq>, // oldest first
}

impl Line {
    const MOST: usize = 6;

    /// Returns the keys that lost their place.
    fn add(&mut self, req: LookupReq) -> Vec<String> {
        let same = |a: &LookupReq, b: &LookupReq| a.key == b.key || matches!(&a.query, Lookup::Smart(g) if g.same_as(&b.key));
        if !req.copied && self.waiting.iter().any(|w| w.copied && same(w, &req)) {
            return vec![];
        }
        let mut gone = vec![];
        self.waiting.retain(|w| {
            let stays = !same(&req, w) && (w.copied || req.copied);
            if !stays && w.key != req.key {
                gone.push(w.key.clone());
            }
            stays
        });
        self.waiting.push(req);
        if self.waiting.iter().filter(|w| w.copied).count() > Self::MOST {
            let oldest = self.waiting.iter().position(|w| w.copied).unwrap();
            gone.push(self.waiting.remove(oldest).key);
        }
        gone
    }

    /// Places in the list, in the order of their turns.
    fn order(&self) -> Vec<usize> {
        let of = |copied: bool| (0..self.waiting.len()).rev().filter(move |i| self.waiting[*i].copied == copied);
        of(true).chain(of(false)).collect()
    }

    fn next(&mut self) -> Option<LookupReq> {
        self.order().first().map(|i| self.waiting.remove(*i))
    }
}

/// Loads the static trade data once, then serves lookup requests one by one.
pub fn lookup_worker(sh: Arc<Shared>, rx: Receiver<LookupReq>) {
    let client = TradeClient::new(&sh.cfg.read().lookup_contact);
    let data = match load_trade_data(client.agent()) {
        Ok(d) => {
            log::info!("trade data: {} base types", d.n_bases());
            let d = Arc::new(d);
            *sh.trade.write() = Some(d.clone());
            d
        }
        Err(e) => {
            log::warn!("trade data unavailable ({e}); item lookup off");
            return;
        }
    };
    serve(&sh, &client, &data, &rx);
}

/// Look up one item after the other, as fast as the trade site allows.
fn serve(sh: &Shared, client: &TradeClient, data: &TradeData, rx: &Receiver<LookupReq>) {
    let mut line = Line::default();
    let say = |text: String| sh.hud.lock().clip = Some((text, unix_now()));
    loop {
        let first = if line.waiting.is_empty() { rx.recv().ok() } else { None };
        if sh.stopping() || (first.is_none() && line.waiting.is_empty()) {
            return;
        }
        for req in first.into_iter().chain(rx.try_iter()) {
            let wait = client.wait();
            if req.copied && wait > 2.0 && wait <= MAX_PAUSE_S {
                say(format!("{}: in line for the trade site, about {wait:.0} s", req.title));
            }
            let gone = line.add(req);
            sh.lookups.lock().retain(|k, _| !gone.contains(k));
        }
        // a hovered item the player has left is not worth a search any more
        line.waiting.retain(|w| {
            let mut cards = sh.lookups.lock();
            let stays = w.copied || cards.get(&w.key).is_some_and(|e| e.wanted.elapsed() < Duration::from_secs(3));
            if !stays {
                cards.remove(&w.key);
            }
            stays
        });
        let wait = client.wait();
        if wait > 1.0 && client.paused() <= MAX_PAUSE_S {
            let mut cards = sh.lookups.lock();
            for (n, i) in line.order().into_iter().enumerate() {
                if let Some(e) = cards.get_mut(&line.waiting[i].key) {
                    e.card.due = unix_now() + wait + n as f64 * ITEM_S;
                }
            }
            drop(cards);
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }
        let Some(mut req) = line.next() else { continue };
        if let Some(e) = sh.lookups.lock().get_mut(&req.key) {
            e.card.due = 0.0;
        }
        let rates = sh.prices.rates();
        let to_ex = |amount: f64, cur: &str| sh.prices.currency_divine(cur).map(|d| amount * d * rates.exalted);
        let league = sh.prices.league();
        let done = match &req.query {
            Lookup::Listings(q) => client.lookup(&league, q, req.title.clone(), &to_ex),
            Lookup::Smart(g) if g.rarity == "Unique" => client.unique(&league, g, data, req.title.clone(), &to_ex),
            Lookup::Smart(g) => client.smart(&league, g, data, req.title.clone(), "", &to_ex),
        };
        if let Err(e) = &done {
            log::warn!("lookup failed: {e}");
            if !req.again && client.paused() > 0.0 && client.paused() <= MAX_PAUSE_S {
                req.again = true; // a short break: keep its place
                line.waiting.push(req);
                continue;
            }
        }
        let mut card = done.unwrap_or_else(|e| LookupCard { title: req.title.clone(), state: LookupState::Failed(e.to_string()), ..Default::default() });
        if let Lookup::Smart(g) = &req.query {
            card.usual_ex = uniques::usual_ex(g, &sh.prices);
        }
        log::info!("lookup done: {} {:?} total {} avg {:.2} ex {:?}", card.title, card.state, card.total, card.avg_ex, card.smart);
        if req.copied {
            let unit = sh.cfg.read().display_unit.clone();
            say(clip_text(&card, &|ex| sh.prices.format_ex(ex, &unit)));
        }
        let mut cards = sh.lookups.lock();
        if let Lookup::Smart(g) = &req.query {
            cards.retain(|k, _| !g.same_as(k)); // an earlier reading of the same item
        }
        cards.insert(req.key, LookupEntry::new(card, req.copied));
    }
}

/// The answer to a Ctrl+C, in one line.
pub fn clip_text(card: &LookupCard, f: &dyn Fn(f64) -> String) -> String {
    match (&card.state, &card.smart) {
        (LookupState::Ready, Some(s)) => format!("{}: {} {}", card.title, if s.at_least { "at least" } else { "about" }, f(card.avg_ex)),
        (LookupState::Failed(e), _) => match card.usual_ex {
            Some(u) => format!("{}: any copy about {} ({e})", card.title, f(u)),
            None => format!("{}: {e}", card.title),
        },
        _ => format!("{}: nothing comparable is listed", card.title),
    }
}

pub fn is_fresh(e: &LookupEntry) -> bool {
    e.at.elapsed() < CACHE_TTL && !matches!(e.card.state, LookupState::Failed(_))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> TradeData {
        let items = json!({"result": [{"id": "accessory", "entries": [{"type": "Heavy Belt"}, {"type": "Utility Belt"}, {"type": "Gold Ring"},
                                                                       {"type": "Gold Ring", "name": "Andvarius", "text": "Andvarius Gold Ring", "flags": {"unique": true}}]},
                                   {"id": "armour", "entries": [{"type": "Fierce Greathelm"}, {"type": "Heavy"}]}]});
        let stats = json!({"result": [
            {"id": "explicit", "entries": [{"id": "explicit.stat_life", "text": "# to maximum Life", "type": "explicit"},
                                           {"id": "explicit.stat_fire", "text": "#% to Fire Resistance", "type": "explicit"},
                                           {"id": "explicit.stat_dmg", "text": "Adds # to # Physical Damage", "type": "explicit"}]},
            {"id": "implicit", "entries": [{"id": "implicit.stat_life", "text": "# to maximum Life", "type": "implicit"},
                                           {"id": "implicit.stat_charm", "text": "Has # Charm Slots", "type": "implicit"}]},
            {"id": "rune", "entries": [{"id": "rune.stat_x", "text": "# to maximum Life", "type": "rune"}]}]});
        TradeData::from_json(&items, &stats)
    }

    #[test]
    fn templates() {
        assert_eq!(stat_template("+30% to Fire Resistance"), ("#% to fire resistance".into(), vec![30.0]));
        assert_eq!(stat_template("Adds 5 to 10 Physical Damage").1, vec![5.0, 10.0]);
        assert_eq!(stat_template("+60 to maximum Life").0, "# to maximum life");
    }

    #[test]
    fn base_types() {
        let d = data();
        assert_eq!(d.n_bases(), 5); // uniques (with a name) are not base types
        assert_eq!(d.find_base("Sturdy Heavy Belt of the Whale").as_deref(), Some("Heavy Belt"));
        assert_eq!(d.find_base("Heavy Belt").as_deref(), Some("Heavy Belt"));
        assert_eq!(d.find_base("Heavy Be1t of the Whale").as_deref(), Some("Heavy Belt")); // OCR damage
        assert_eq!(d.find_base("Fierce Greathelm").as_deref(), Some("Fierce Greathelm"));
        assert!(d.find_base("Totally Unknown Thing").is_none());
    }

    #[test]
    fn mod_lines() {
        let d = data();
        let (s, nums, score) = d.match_stat("+60 to maximum Life").unwrap();
        assert_eq!((s.id.as_str(), nums.clone()), ("explicit.stat_life", vec![60.0])); // explicit beats implicit/rune
        assert!(score >= 92.0);
        let (s, nums, _) = d.match_stat("+31% to Fire Resistance").unwrap();
        assert_eq!((s.id.as_str(), nums), ("explicit.stat_fire", vec![31.0]));
        assert_eq!(d.match_stat("Adds 5 to 10 Physical Damage").unwrap().1, vec![5.0, 10.0]);
        assert_eq!(d.match_stat("Has 2 Charm Slots").unwrap().0.id, "implicit.stat_charm");
        assert!(d.match_stat("Requires Level 40, 61 Str").is_none());
        assert!(d.match_stat("Item Level: 81").is_none());
    }

    #[test]
    fn query_bodies() {
        let q = LookupQuery { base: "Heavy Belt".into(), rarity: "normal", ilvl_min: Some(80), ilvl_max: Some(82), stats: vec![] };
        let b = q.body();
        assert_eq!(b["query"]["type"], "Heavy Belt");
        assert_eq!(b["query"]["filters"]["type_filters"]["filters"]["rarity"]["option"], "normal");
        assert_eq!(b["query"]["filters"]["misc_filters"]["filters"]["ilvl"], json!({"min": 80, "max": 82}));
        assert!(b["query"].get("stats").is_none());
        assert_eq!(b["sort"]["price"], "asc");
        let q = LookupQuery { base: "Heavy Belt".into(), rarity: "magic", ilvl_min: None, ilvl_max: None,
                              stats: vec![("explicit.stat_life".into(), Some(54.0)), ("explicit.stat_fire".into(), None)] };
        let b = q.body();
        assert_eq!(b["query"]["stats"][0]["filters"][0], json!({"id": "explicit.stat_life", "value": {"min": 54.0}}));
        assert_eq!(b["query"]["stats"][0]["filters"][1], json!({"id": "explicit.stat_fire"}));
        assert!(b["query"]["filters"].get("misc_filters").is_none());
        assert_ne!(q.key(), LookupQuery { rarity: "normal", ..q.clone() }.key());
    }

    #[test]
    fn statistics_and_cautions() {
        let c = summarize(&[1.0, 1.0, 2.0, 3.0, 3.0, 4.0, 5.0, 6.0, 8.0, 9.0], 3341, "Heavy Belt".into());
        assert_eq!(c.state, LookupState::Ready);
        assert_eq!((c.low_ex, c.high_ex), (1.0, 9.0));
        assert!((c.avg_ex - 4.2).abs() < 1e-9);
        assert!(c.caution.iter().any(|w| w.contains("crowded")) && c.caution.iter().any(|w| w.contains("wide spread")));
        let thin = summarize(&[300.0, 350.0], 2, "x".into());
        assert!(thin.caution.iter().any(|w| w.contains("thin market (2 listings)")));
        assert!(!thin.caution.iter().any(|w| w.contains("wide")));
        assert_eq!(summarize(&[], 0, "x".into()).state, LookupState::NoListings);
    }

    #[test]
    fn requests_stay_inside_every_stated_limit() {
        let mut l = Limiter::new("5:10:60,30:300:1800");
        for i in 0..4 {
            assert_eq!(l.wait(i as f64, 1), 0.0, "{i}");
            l.record(i as f64);
        }
        assert!((l.wait(4.0, 1) - 6.0).abs() < 1e-9); // the fifth waits for the first to leave the 10 s window
        assert_eq!(l.wait(10.5, 1), 0.0);
        assert!((l.wait(10.5, 2) - 0.5).abs() < 1e-9); // room for two: the second has to leave as well
        // the server counted 29 in five minutes (an earlier run of the app): hold back
        l.learn(Some("5:10:60,30:300:1800"), Some("1:10:0,29:300:0"), 20.0);
        assert!(l.wait(20.0, 1) > 60.0);
        l.blocked_until = 1000.0;
        assert_eq!(l.wait(900.0, 1), 100.0);
    }

    /// A trade site that answers every search with as many offers as its `need` says (2 for everything, else 10),
    /// and writes down what it was asked.
    fn fake_site() -> (String, Arc<Mutex<Vec<String>>>) {
        use std::io::{BufRead, BufReader, Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(vec![]));
        let log = asked.clone();
        std::thread::spawn(move || {
            for mut c in server.incoming().flatten() {
                let mut r = BufReader::new(c.try_clone().unwrap());
                let (mut head, mut len) = (String::new(), 0);
                r.read_line(&mut head).unwrap();
                loop {
                    let mut l = String::new();
                    r.read_line(&mut l).unwrap();
                    if let Some(n) = l.to_lowercase().strip_prefix("content-length:") {
                        len = n.trim().parse().unwrap();
                    }
                    if l.trim().is_empty() {
                        break;
                    }
                }
                let mut body = vec![0; len];
                r.read_exact(&mut body).unwrap();
                let answer = if head.starts_with("POST") {
                    let q: Value = serde_json::from_slice(&body).unwrap();
                    let name = q["name"].as_str().or(q["query"]["type"].as_str()).unwrap().to_string();
                    let n = if q["need"] == 2 { 2 } else { 10 };
                    log.lock().push(format!("search {name} {}", q["need"]));
                    json!({"id": "q", "total": n, "result": (0..n).map(|i| format!("{name}{}{i}", q["need"])).collect::<Vec<_>>()})
                } else {
                    let ids: Vec<&str> = head.split(['/', '?', ' ']).find(|p| p.contains(',')).unwrap().split(',').collect();
                    log.lock().push(format!("offers {}", ids.len()));
                    json!({"result": ids.iter().map(|i| json!({"id": i, "listing": {"account": {"name": i}, "price": {"amount": if i.contains("2") { 9 } else { 3 }, "currency": "x"}}})).collect::<Vec<_>>()})
                }.to_string();
                let _ = write!(c, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}", answer.len());
            }
        });
        (url, asked)
    }

    /// A client for the fake site; `pace` as in PACE, but nothing it does outlives the test.
    fn client(url: String, pace: &str) -> TradeClient {
        let quick = |rules: &str| Mutex::new(Limiter { gap: 0.01, ..Limiter::new(rules) });
        TradeClient { api: url, search: quick("100:1"), fetch: quick("100:1"), pace: quick(pace), ..TradeClient::new("") }
    }

    #[test]
    fn an_answer_is_asked_for_once() {
        let (url, asked) = fake_site();
        let c = client(url, "100:1");
        let ask = || c.compare("L", LookupCard::default(), vec!["a".into(), "b".into()], 0, 2, &|need| json!({"name": "ring", "need": need}),
                               &|need, _| (need > 0).then(|| need - 1), "", &|a, _| Some(a)).unwrap();
        let card = ask();
        assert_eq!(card.state, LookupState::Ready);
        assert!(card.low_ex < 4.0 && card.high_ex > 8.0, "{card:?}"); // floor from the loose search, ceiling from the exact one
        // the offers of both searches come in one request
        assert_eq!(*asked.lock(), ["search ring 2", "search ring 1", "offers 10"]);
        ask();
        assert_eq!(asked.lock().len(), 3);
    }

    #[test]
    fn copying_many_items_in_a_row_never_fails() {
        let (url, asked) = fake_site();
        let (tx, rx) = crossbeam_channel::unbounded();
        let sh = Shared::new(crate::config::Config::default(), Arc::new(crate::prices::tests::fixture()), crossbeam_channel::unbounded().0, true);
        // room for two items and a half per second
        let c = client(url, "6:1,7:1");
        let bases = ["Heavy Belt", "Gold Ring", "Utility Belt", "Fierce Greathelm", "Iron Ring"];
        for b in bases {
            let q = LookupQuery { base: b.into(), rarity: "magic", ilvl_min: None, ilvl_max: None, stats: vec![] };
            sh.lookups.lock().insert(b.into(), LookupEntry::pending(b.into(), true));
            tx.send(LookupReq { key: b.into(), title: b.into(), query: Lookup::Listings(q), copied: true, again: false }).unwrap();
        }
        drop(tx);
        serve(&sh, &c, &data(), &rx);
        let cards = sh.lookups.lock();
        for b in bases {
            assert!(!matches!(cards[b].card.state, LookupState::Pending) && !format!("{:?}", cards[b].card.state).contains("break"), "{b}: {:?}", cards[b].card.state);
        }
        let asked = asked.lock();
        assert_eq!(asked.len(), 10); // a search and its offers each
        assert!(asked[0].contains("Iron Ring"), "{asked:?}"); // the newest first
    }

    #[test]
    fn copied_items_keep_their_place_and_hovered_ones_make_room() {
        let req = |key: &str, copied| LookupReq { key: key.into(), title: key.into(), copied, again: false,
            query: Lookup::Listings(LookupQuery { base: key.into(), rarity: "magic", ilvl_min: None, ilvl_max: None, stats: vec![] }) };
        let mut l = Line::default();
        assert!(l.add(req("a", false)).is_empty());
        assert_eq!(l.add(req("b", false)), ["a"]); // moved on to another item
        assert!(l.add(req("c", true)).is_empty());
        assert!(l.add(req("d", true)).is_empty());
        assert!(l.add(req("d", false)).is_empty()); // hovering what was copied changes nothing
        let turns: Vec<String> = std::iter::from_fn(|| l.next()).map(|r| r.key).collect();
        assert_eq!(turns, ["d", "c", "b"]);
        for i in 0..Line::MOST {
            assert!(l.add(req(&i.to_string(), true)).is_empty());
        }
        assert_eq!(l.add(req("x", true)), ["0"]);
    }
}
