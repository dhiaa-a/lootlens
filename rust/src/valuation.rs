//! Turn a matched label into what the overlay shows and what the session counts.

use crate::prices::{PKind, PriceBook};
use crate::style::Style;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PayKind {
    Gold,
    Currency,
    Unique,
    UniqueBase,
    BaseItem,
    Lookup, // trade-site lookup result (base / magic items)
}

#[derive(Clone, Debug)]
pub struct Payload {
    pub name: String,
    pub label: String,
    pub qty: u32,
    pub kind: PayKind,
    pub value_ex: Option<f64>, // conservative value counted in session totals
    pub max_ex: f64,           // best case (unidentified uniques can be any unique of that base)
    pub each_ex: f64,
    pub change: f64,
    pub thin: bool,
    pub note: String, // why the price is shaky (thin market data), shown under the badge
    pub candidates: Vec<(String, f64)>,
    pub n_candidates: usize,
    pub hover: bool,
    pub lookup: Option<crate::trade::LookupCard>,
    pub reach: Option<crate::edges::Reach>, // the box around the text: the label, or the tooltip under its title
}

impl Payload {
    pub fn lookup(card: crate::trade::LookupCard) -> Self {
        Self { name: card.title.clone(), label: card.title.clone(), qty: 1, kind: PayKind::Lookup, value_ex: None, max_ex: 0.0, each_ex: 0.0,
               change: 0.0, thin: false, note: String::new(), candidates: vec![], n_candidates: 0, hover: true, lookup: Some(card), reach: None }
    }

    pub fn gold(qty: u32) -> Self {
        Self { name: "Gold".into(), label: "Gold".into(), qty, kind: PayKind::Gold, value_ex: None, max_ex: 0.0, each_ex: 0.0,
               change: 0.0, thin: false, note: String::new(), candidates: vec![], n_candidates: 0, hover: false, lookup: None, reach: None }
    }
}

/// Payload for one label, or None if it should be ignored.
pub fn value_label(prices: &PriceBook, name: &str, qty: u32, style: Style) -> Option<Payload> {
    if name == "Gold" {
        return Some(Payload::gold(qty));
    }
    let e = prices.get(name)?;
    let uniqueish = matches!(style, Style::Unique | Style::STier);
    match e.kind {
        PKind::UniqueBase => {
            // A plain "Silk Robe" is worthless: only unique-coloured labels count.
            if !uniqueish {
                return None;
            }
            let cands: Vec<(String, f64)> = e.candidates.iter().map(|(n, v)| (n.clone(), prices.to_exalted(*v))).collect();
            let lo = cands.iter().map(|c| c.1).fold(f64::MAX, f64::min);
            let hi = cands.iter().map(|c| c.1).fold(f64::MIN, f64::max);
            Some(Payload {
                name: e.name.clone(), label: format!("{} (unique)", e.name), qty: 1, kind: PayKind::UniqueBase,
                value_ex: Some(lo), max_ex: hi, each_ex: lo, change: 0.0, thin: false, note: String::new(),
                n_candidates: cands.len(), candidates: cands.into_iter().take(3).collect(), hover: false, lookup: None, reach: None,
            })
        }
        PKind::Unique if !uniqueish => None, // quest text / NPC names can collide with unique names
        kind => {
            let each = prices.to_exalted(e.divine);
            let qty = if kind == PKind::Currency { qty } else { 1 };
            // poe.ninja prices come from trades: with little trade volume they lag and mislead (a soul core
            // listed at 0.9 c while the in-game exchange offered 4 per chaos had only 2.5 div of volume).
            let (thin, note) = match kind {
                PKind::Currency if e.volume < THIN_EXCHANGE_DIV => (true, format!("thin data: {} div traded", fmt_vol(e.volume))),
                PKind::Unique | PKind::BaseItem if e.volume < 5.0 => (true, format!("few listings ({})", e.volume as u32)),
                _ => (false, String::new()),
            };
            Some(Payload {
                name: e.name.clone(), label: e.name.clone(), qty,
                kind: match kind { PKind::Currency => PayKind::Currency, PKind::Unique => PayKind::Unique, _ => PayKind::BaseItem },
                value_ex: Some(each * qty as f64), max_ex: each * qty as f64, each_ex: each, change: e.change_7d,
                thin, note, candidates: vec![], n_candidates: 0, hover: false, lookup: None, reach: None,
            })
        }
    }
}

/// Exchange items traded below this volume (in divine) are flagged as unreliable.
pub const THIN_EXCHANGE_DIV: f64 = 10.0;

fn fmt_vol(v: f64) -> String {
    if v >= 10.0 { format!("{v:.0}") } else if v >= 1.0 { format!("{v:.1}") } else { format!("{v:.2}") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prices::tests::fixture;

    #[test]
    fn kinds() {
        let b = fixture();
        assert!(value_label(&b, "Silk Robe", 1, Style::Other).is_none()); // white base: ignored
        let unid = value_label(&b, "Silk Robe", 1, Style::Unique).unwrap();
        assert!((unid.value_ex.unwrap() - 15.0).abs() < 1e-6 && (unid.max_ex - 600000.0).abs() < 1e-3);
        assert_eq!(unid.candidates[0].0, "Temporalis");
        assert!((value_label(&b, "Temporalis", 1, Style::Unique).unwrap().value_ex.unwrap() - 600000.0).abs() < 1e-3);
        assert!(value_label(&b, "Temporalis", 1, Style::Other).is_none());
        let chaos = value_label(&b, "Chaos Orb", 3, Style::Other).unwrap();
        assert!((chaos.value_ex.unwrap() - 36.0).abs() < 1e-9 && (chaos.each_ex - 12.0).abs() < 1e-9);
        assert_eq!(value_label(&b, "Gold", 500, Style::Other).unwrap().kind, PayKind::Gold);
        assert!(value_label(&b, "Nonexistent Thing", 1, Style::Other).is_none());
    }

    #[test]
    fn thin_exchange_data_is_flagged() {
        let b = fixture(); // fixture volumes are 100 div: healthy
        assert!(!value_label(&b, "Chaos Orb", 1, Style::Other).unwrap().thin);
        // the real-world case: a soul core priced from 2.46 div of trades
        let thin = crate::prices::tests::fixture_with_volume("Chaos Orb", 2.46);
        let p = value_label(&thin, "Chaos Orb", 1, Style::Other).unwrap();
        assert!(p.thin);
        assert_eq!(p.note, "thin data: 2.5 div traded");
    }
}
