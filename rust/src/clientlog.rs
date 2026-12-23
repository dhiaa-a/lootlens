//! Tail PoE2's Client.txt for zone changes (`Generating level N area "Id"`, then `[SCENE] Set Source [Area Name]`),
//! and parse the item text PoE2 puts on the clipboard when the player presses
//! Ctrl+C over an item (we only ever *read* the clipboard).

use regex::Regex;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::LazyLock;


static AREA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"Generating level \d+ area "([^"]+)"|\[SCENE\] Set Source \[(.+?)\]"#).unwrap());

const FOLDER: &str = "Path of Exile 2";

/// Where the game may be installed: Steam's own list of libraries, what the standalone client wrote down, and the usual folders.
fn game_folders() -> Vec<PathBuf> {
    let mut out = vec![];
    let steam = crate::win::user_setting(r"Software\Valve\Steam", "SteamPath").unwrap_or_else(|| r"C:\Program Files (x86)\Steam".into());
    let libraries = std::fs::read_to_string(PathBuf::from(&steam).join(r"steamapps\libraryfolders.vdf")).unwrap_or_default();
    out.extend(std::iter::once(steam).chain(steam_libraries(&libraries)).map(|l| PathBuf::from(l).join(r"steamapps\common").join(FOLDER)));
    out.extend(crate::win::user_setting(r"Software\GrindingGearGames\Path of Exile 2", "InstallLocation").map(PathBuf::from));
    for disk in crate::win::disks() {
        let places = [r"Program Files (x86)\Grinding Gear Games", r"Program Files\Grinding Gear Games", "Grinding Gear Games", "Games", "", r"SteamLibrary\steamapps\common"];
        out.extend(places.iter().map(|p| PathBuf::from(&disk).join(p).join(FOLDER)));
        out.extend([r"Program Files\Epic Games", "Epic Games"].iter().map(|p| PathBuf::from(&disk).join(p).join("PathOfExile2")));
    }
    out
}

fn steam_libraries(vdf: &str) -> Vec<String> {
    vdf.lines().filter_map(|l| l.trim().strip_prefix("\"path\"")).map(|p| p.trim().trim_matches('"').replace(r"\\", r"\")).collect()
}

/// The log the game wrote to last, or the one from the settings.
pub fn find_client_log(over: &str) -> Option<PathBuf> {
    if !over.is_empty() && PathBuf::from(over).exists() {
        return Some(over.into());
    }
    game_folders().iter().map(|d| d.join(r"logs\Client.txt")).filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok()?, p))).max().map(|f| f.1)
}

pub struct ClientLogTail {
    path: PathBuf,
    pos: u64,
    pub zone: Option<String>,
    /// Current area is a town or hideout (from the internal area id, so it works for every town).
    pub safe: bool,
    entering: Option<String>, // area id that was loaded; its display name follows
}

impl ClientLogTail {
    pub fn new(path: PathBuf) -> Self {
        // Only new lines are zone *changes*, but the last old one says where we are now.
        let pos = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let mut t = Self { path, pos: pos.saturating_sub(4 << 20), zone: None, safe: false, entering: None };
        t.poll();
        t
    }

    /// Zones entered since the last poll.
    pub fn poll(&mut self) -> Vec<String> {
        let Ok(meta) = std::fs::metadata(&self.path) else { return vec![] };
        if meta.len() < self.pos {
            self.pos = 0; // rotated/truncated
        }
        if meta.len() == self.pos {
            return vec![];
        }
        let mut buf = Vec::new();
        let ok = std::fs::File::open(&self.path).and_then(|mut f| {
            f.seek(SeekFrom::Start(self.pos))?;
            f.take(meta.len() - self.pos).read_to_end(&mut buf)
        });
        if ok.is_err() {
            return vec![];
        }
        self.pos = meta.len();
        let mut zones = vec![];
        for m in AREA.captures_iter(&String::from_utf8_lossy(&buf)) {
            if let Some(id) = m.get(1) {
                self.entering = Some(id.as_str().to_string());
                continue;
            }
            // Opening and closing the world map also sets the source ("Act 6", then the same zone again);
            // only a name that follows a level load is a real zone change. "(null)"/"(unknown)" are not names.
            let name = &m[2];
            if name.starts_with('(') {
                continue;
            }
            if let Some(id) = self.entering.take() {
                self.safe = is_safe_area(&id);
                zones.push(name.to_string());
                self.zone = Some(name.to_string());
            }
        }
        zones
    }
}

/// Towns and hideouts: nothing drops there, but shops, the currency exchange and item pickers print
/// lists of item names that read exactly like ground labels.
fn is_safe_area(id: &str) -> bool {
    let id = id.to_lowercase();
    id.contains("town") || id.contains("hideout") || id.contains("airlock") // the entrance of a trial
}

// ----------------------------------------------------------- copied item text
#[derive(Debug, Clone, PartialEq)]
pub struct CopiedItem {
    pub item_class: String,
    pub rarity: String,
    pub name: String, // what poe.ninja prices: unique name, or the base/type line
    pub base: String,
    pub qty: u32,
}

static STACK_LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^Stack Size:\s*([\d,.\s]+)\s*/").unwrap());

pub fn parse_item_text(text: &str) -> Option<CopiedItem> {
    if !text.trim_start().starts_with("Item Class:") {
        return None;
    }
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let item_class = lines[0].split_once(':')?.1.trim().to_string();
    let (mut i, mut rarity) = (1, String::new());
    if lines.get(1).is_some_and(|l| l.starts_with("Rarity:")) {
        rarity = lines[1].split_once(':')?.1.trim().to_string();
        i = 2;
    }
    let mut header = vec![];
    while i < lines.len() && !lines[i].starts_with("--------") {
        if !lines[i].is_empty() {
            header.push(lines[i]);
        }
        i += 1;
    }
    let base = (*header.last()?).to_string();
    let mut qty = 1;
    for l in &lines[i..] {
        if let Some(m) = STACK_LINE.captures(l) {
            let d: String = m[1].chars().filter(|c| c.is_ascii_digit()).collect();
            qty = d.parse().unwrap_or(1);
            break;
        }
    }
    let name = if rarity == "Unique" { header[0].to_string() } else { base.clone() };
    Some(CopiedItem { item_class, rarity, name, base, qty })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steam_lists_its_libraries() {
        let vdf = "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"C:\\\\Program Files (x86)\\\\Steam\"\n\t\t\"label\"\t\t\"\"\n\t}\n\t\"1\"\n\t{\n\t\t\"path\"\t\t\"D:\\\\Spiele\"\n";
        assert_eq!(super::steam_libraries(vdf), [r"C:\Program Files (x86)\Steam", r"D:\Spiele"].map(|s| s.replace(r"\\", r"\")));
    }

    #[test]
    fn a_trial_entrance_is_safe_but_the_trial_is_not() {
        assert!(super::is_safe_area("G3_10_Airlock"));
        assert!(!super::is_safe_area("G3_10"));
    }

    #[test]
    fn zone_tail() {
        let dir = std::env::temp_dir().join("lootlens-rs-test");
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join("Client.txt");
        let gen_line = |area: &str| format!("2026/12/21 18:13:57 1 x [DEBUG Client 1] Generating level 65 area \"{area}\" with seed 7\n");
        let src = |name: &str| format!("2026/12/21 18:13:57 1 x [INFO Client 1] [SCENE] Set Source [{name}]\n");
        std::fs::write(&p, gen_line("G4_town") + &src("(null)") + &src("Kingsmarch")).unwrap();
        let mut t = ClientLogTail::new(p.clone());
        assert_eq!((t.zone.as_deref(), t.safe), (Some("Kingsmarch"), true)); // where we are when the app starts
        assert!(t.poll().is_empty()); // ... which is not a zone change
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all((gen_line("G4_2_1") + &src("(null)") + &src("Kedge Bay")).as_bytes()).unwrap();
        assert_eq!(t.poll(), vec!["Kedge Bay".to_string()]);
        assert_eq!((t.zone.as_deref(), t.safe), (Some("Kedge Bay"), false));
        // opening and closing the world map is not a zone change
        f.write_all((src("Act 4") + &src("(null)") + &src("Kedge Bay")).as_bytes()).unwrap();
        assert!(t.poll().is_empty());
        assert_eq!(t.zone.as_deref(), Some("Kedge Bay"));
        f.write_all((gen_line("HideoutCanal") + &src("Canal Hideout")).as_bytes()).unwrap();
        assert_eq!((t.poll().len(), t.safe), (1, true));
    }

    #[test]
    fn clipboard_items() {
        let c = parse_item_text("Item Class: Stackable Currency\r\nRarity: Currency\r\nExalted Orb\r\n--------\r\nStack Size: 3/20\r\n--------\r\nAugments\r\n").unwrap();
        assert_eq!((c.name.as_str(), c.qty, c.rarity.as_str()), ("Exalted Orb", 3, "Currency"));
        let r = parse_item_text("Item Class: Rings\nRarity: Rare\nGale Loop\nSapphire Ring\n--------\nRequires: Level 40\n").unwrap();
        assert_eq!((r.name.as_str(), r.qty), ("Sapphire Ring", 1));
        let u = parse_item_text("Item Class: Body Armours\nRarity: Unique\nTemporalis\nSilk Robe\n--------\nEnergy Shield: 250\n").unwrap();
        assert_eq!((u.name.as_str(), u.base.as_str()), ("Temporalis", "Silk Robe"));
        assert!(parse_item_text("hello world").is_none());
    }
}
