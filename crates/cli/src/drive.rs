//! The disc in the drive while the player's own Wii Menu runs (spec 03h sections 3.5 and 5).

use crate::library::{self, Entry, Platform};
use alchemii_gui_rune::panels::Discs;
use alchemii_runtime::desktop::wii_menu::Region;
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;

/// Which disc the player wants in the drive.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Choice {
    /// The game played last, or the first by name.
    #[default]
    LastPlayed,
    Empty,
    /// The game of this `library::group_key`.
    Game(String),
}

/// The disc that is in the drive, to know it when the Wii Menu starts it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Inserted {
    pub group: String,
    title: u64,
}

impl Inserted {
    pub fn new(entry: &Entry) -> Self {
        Self {
            group: library::group_key(&entry.identity),
            title: entry.title.unwrap_or_else(|| gamecube_title(entry)),
        }
    }

    /// Whether the hand-over to `title` means this disc.
    pub fn is(&self, title: u64) -> bool {
        self.title == title
    }
}

/// How a hand-over names a GameCube disc, which has no title identifier.
fn gamecube_title(entry: &Entry) -> u64 {
    let code = entry.identity.identifier.as_bytes().first_chunk();
    0x0001_0000_0000_0000 | u64::from(code.map_or(0, |code| u32::from_be_bytes(*code)))
}

/// The games that can be in the drive, the default first. A menu of `region` takes only its
/// own region's discs.
pub(crate) fn fitting(entries: Vec<Entry>, host: &str, region: Option<Region>) -> Vec<Entry> {
    let mut discs: Vec<Entry> = Vec::new();
    for entry in entries {
        let own = Region::from_game_code(entry.identity.identifier.as_bytes());
        if entry.platform == Platform::Channel
            || !entry.ready(host)
            || !entry.source.exists()
            || region.is_some_and(|region| region != own)
        {
            continue;
        }
        let group = library::group_key(&entry.identity);
        match discs
            .iter_mut()
            .find(|known| library::group_key(&known.identity) == group)
        {
            Some(known) => {
                let played = known.last_played.max(entry.last_played);
                if entry.built > known.built {
                    *known = entry;
                }
                known.last_played = played;
            }
            None => discs.push(entry),
        }
    }
    discs.sort_by_cached_key(|disc| (Reverse(disc.last_played), disc.short_name().to_lowercase()));
    discs
}

/// The choices over a running Wii Menu, with their names: the default, no disc, and each game.
pub(crate) fn offer(discs: &[Entry], choice: &Choice) -> (Discs, Vec<Choice>) {
    let last = discs.first().map_or_else(
        || "Last played".to_owned(),
        |disc| format!("Last played ({})", disc.short_name()),
    );
    let mut names = vec![last, "No disc".to_owned()];
    let mut choices = vec![Choice::LastPlayed, Choice::Empty];
    for disc in discs {
        names.push(disc.short_name());
        choices.push(Choice::Game(library::group_key(&disc.identity)));
    }
    let chosen = choices.iter().position(|known| known == choice);
    let chosen = chosen.unwrap_or(0);
    (Discs { names, chosen }, choices)
}

/// The one of `discs` that `choice` puts in. A chosen game that is gone leaves the default.
pub(crate) fn chosen(discs: Vec<Entry>, choice: &Choice) -> Option<Entry> {
    let wanted = match choice {
        Choice::Empty => return None,
        Choice::LastPlayed => None,
        Choice::Game(group) => discs
            .iter()
            .position(|disc| library::group_key(&disc.identity) == *group),
    };
    discs.into_iter().nth(wanted.unwrap_or(0))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::{path::Path, time::Duration};

    /// A game that plays, built and last played this many seconds after the start of time.
    fn entry(id: &str, platform: Platform, built: u64, played: Option<u64>) -> Entry {
        let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let meta = file.metadata().unwrap();
        let at = |seconds| std::time::UNIX_EPOCH + Duration::from_secs(seconds);
        let mut banner = alchemii_disc::banner::Banner::default();
        banner.default.name = id.to_owned();
        serde_json::from_value(serde_json::json!({
            "code": id,
            "identity": {"identifier": id, "disc_number": 0, "revision": 0, "console": "Wii"},
            "title": (platform == Platform::Wii).then_some(0x0001_0000_0000_0001_u64),
            "platform": platform, "source": file, "executable": file, "target": "here",
            "built": at(built), "last_played": played.map(at), "window": true,
            "fast_float": true, "play_v2": true, "banner": banner,
            "artifact_modified": meta.modified().unwrap(), "artifact_size": meta.len(),
            "superseded": false, "alchemii": "",
        }))
        .unwrap()
    }

    fn codes(discs: &[Entry]) -> Vec<&str> {
        discs.iter().map(|disc| disc.code.as_str()).collect()
    }

    #[test]
    fn the_drive_takes_the_last_played_disc_of_the_menus_region() {
        let library = || {
            vec![
                entry("RCCE01", Platform::Wii, 1, None),
                entry("GBBE01", Platform::GameCube, 1, None),
                entry("RAAE01", Platform::Wii, 1, Some(5)),
                entry("RAAE01", Platform::Wii, 2, None),
                entry("RDDP01", Platform::Wii, 1, Some(9)),
                entry("HAAE", Platform::Channel, 1, Some(9)),
            ]
        };
        let discs = |region| fitting(library(), "here", region);
        assert_eq!(
            codes(&discs(Some(Region::Usa))),
            ["RAAE01", "GBBE01", "RCCE01"]
        );
        assert_eq!(codes(&discs(Some(Region::Eur))), ["RDDP01"]);
        assert!(discs(Some(Region::Jpn)).is_empty());
        assert!(fitting(library(), "elsewhere", None).is_empty());

        let usa = discs(Some(Region::Usa));
        let (told, choices) = offer(&usa, &Choice::Game("RCCE01:0".into()));
        assert_eq!(
            told.names,
            [
                "Last played (RAAE01)",
                "No disc",
                "RAAE01",
                "GBBE01",
                "RCCE01"
            ]
        );
        assert_eq!((told.chosen, choices.len()), (4, 5));
        assert_eq!(offer(&usa, &Choice::Game("GONE01:0".into())).0.chosen, 0);

        let pick = |choice| chosen(discs(Some(Region::Usa)), &choice).map(|disc| disc.code);
        assert_eq!(pick(Choice::LastPlayed).as_deref(), Some("RAAE01"));
        assert_eq!(pick(Choice::Empty), None);
        assert_eq!(
            pick(Choice::Game("RCCE01:0".into())).as_deref(),
            Some("RCCE01")
        );
        assert_eq!(
            pick(Choice::Game("GONE01:0".into())).as_deref(),
            Some("RAAE01")
        );
    }

    #[test]
    fn a_hand_over_names_the_disc_in_the_drive() {
        let wii = Inserted::new(&entry("RAAE01", Platform::Wii, 1, None));
        assert!(wii.is(0x0001_0000_0000_0001) && !wii.is(0x0001_0002_4841_4341));
        let gamecube = Inserted::new(&entry("GBBE01", Platform::GameCube, 1, None));
        assert!(gamecube.is(0x0001_0000_4742_4245) && !gamecube.is(0x0001_0000_0000_0001));
    }
}
