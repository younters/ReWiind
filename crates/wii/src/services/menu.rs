//! What the real Wii Menu may do to the player's data. It is the console's administrator and
//! deletes some things without asking (spec 03h sections 4.1 and 6.2).

use super::{State, WII_MENU_TITLE, data_directory, fs, title_directory};
use crate::storage::{Change, StorageError};

pub(super) const INVALID: i32 = -1017;

/// Titles the menu deletes at every start. It never sees them.
pub(super) const HIDDEN: [u64; 2] = [0x0001_0008_4456_4458, 0x0001_0001_4841_5858];

/// A request that may take something away, before it is carried out.
pub enum Asked<'a> {
    /// Opening a stored file.
    Open { path: &'a str, mode: u32 },
    /// A file system request with its input.
    Files { number: u32, input: &'a [u8] },
    /// A title request with its first input.
    Title { number: u32, title: u64 },
}

/// What has to happen before a request of the Wii Menu is carried out.
#[derive(Debug, PartialEq, Eq)]
pub enum Guard {
    /// Copies of these titles' saves; none for most requests.
    Keep(Vec<u64>),
    Refuse(i32),
    /// The start of formatting the console, with the path it begins at.
    Format(String),
}

/// Titles no request deletes.
pub(super) fn protected(title: u64) -> bool {
    HIDDEN.contains(&title) || title >> 32 == 1
}

/// A title's directory or something in it, and the rest of the path.
fn title_of(path: &str) -> Option<(u64, &str)> {
    let half = |digits: &str| {
        (digits.len() == 8)
            .then(|| u32::from_str_radix(digits, 16).ok())
            .flatten()
            .map(u64::from)
    };
    let mut parts = path.strip_prefix("/title/")?.splitn(3, '/');
    let title = half(parts.next()?)? << 32 | half(parts.next()?)?;
    Some((title, parts.next().unwrap_or_default()))
}

fn in_data(rest: &str) -> bool {
    rest == "data" || rest.starts_with("data/")
}

/// The title whose save `path` belongs to, or is all of, unless it is the menu's own.
fn save_in(path: &str) -> Option<u64> {
    title_of(path)
        .filter(|(title, rest)| *title != WII_MENU_TITLE && (rest.is_empty() || in_data(rest)))
        .map(|(title, _)| title)
}

/// Whether deleting `path` is a step of formatting the console.
fn formats(path: &str) -> bool {
    matches!(
        path,
        "/shared2"
            | "/shared2/menu"
            | "/shared2/menu/FaceLib"
            | "/shared2/menu/FaceLib/RFL_DB.dat"
            | "/shared2/title"
            | "/shared2/sys"
            | "/shared2/wc24"
            | "/meta"
            | "/meta/00010000"
            | "/meta/00010001"
            | "/title"
            | "/ticket"
            | "/sys"
            | "/shared1"
    ) || path
        .strip_prefix("/title/")
        .is_some_and(|high| !high.contains('/'))
}

/// Whether `path` is a part of a title that stays: a hidden one, or one of the console's own
/// apart from its data.
fn stays(path: &str) -> bool {
    if let Some((title, rest)) = title_of(path) {
        return HIDDEN.contains(&title) || protected(title) && !in_data(rest);
    }
    let ticket = path
        .strip_prefix("/ticket/")
        .and_then(|path| path.strip_suffix(".tik"))
        .and_then(|path| title_of(&format!("/title/{path}")).map(|(title, _)| title));
    ticket.is_some_and(protected)
}

impl State {
    /// What a request of the Wii Menu needs first.
    pub fn guard(&self, asked: Asked<'_>) -> Guard {
        let exists = |path: &str| self.storage.attributes(path).is_ok();
        let mut saves = Vec::new();
        match asked {
            Asked::Open { path, mode } => {
                if mode & 2 != 0 && self.storage.has_file(path) {
                    saves.extend(save_in(path));
                }
            }
            Asked::Files { number: 7, input } => {
                let Some(path) = fs::path_at(input, 0) else {
                    return Guard::Keep(saves);
                };
                if formats(path) {
                    return Guard::Format(path.to_owned());
                }
                if stays(path) {
                    return Guard::Refuse(INVALID);
                }
                if exists(path) {
                    saves.extend(save_in(path));
                }
            }
            Asked::Files { number: 8, input } => {
                let (Some(from), Some(to)) = (fs::path_at(input, 0), fs::path_at(input, 0x40))
                else {
                    return Guard::Keep(saves);
                };
                if stays(from) || stays(to) {
                    return Guard::Refuse(INVALID);
                }
                for path in [from, to].into_iter().filter(|path| exists(path)) {
                    saves.extend(save_in(path));
                }
            }
            Asked::Title {
                number: 0x17 | 0x22,
                title,
            } => {
                if !protected(title) && exists(&title_directory(title)) {
                    saves.push(title);
                }
            }
            Asked::Files { .. } | Asked::Title { .. } => {}
        }
        saves.dedup();
        saves.retain(|title| !self.kept.contains(title) && !self.save_of(*title).is_empty());
        Guard::Keep(saves)
    }

    /// Everything in a title's save. Empty when it has no file.
    pub fn save_of(&self, title: u64) -> Vec<Change> {
        let records = self.storage.records(&data_directory(title));
        let file = |record: &Change| !matches!(record, Change::Directory { .. });
        if records.iter().any(file) {
            records
        } else {
            Vec::new()
        }
    }

    /// The host has a copy of the title's save: enough for this run.
    pub fn save_kept(&mut self, title: u64) {
        self.kept.insert(title);
    }

    /// Titles with stored title metadata as the menu sees them, in order.
    pub(super) fn installed_titles(&self) -> Vec<u64> {
        self.titles(|title| format!("{}/content/title.tmd", title_directory(title)))
    }

    pub(super) fn titles_with_tickets(&self) -> Vec<u64> {
        self.titles(super::ticket_path)
    }

    fn titles(&self, file: impl Fn(u64) -> String) -> Vec<u64> {
        let names = |path: &str| self.storage.read_directory(path).unwrap_or_default();
        let half = |name: &str| u32::from_str_radix(name.get(..8)?, 16).ok().map(u64::from);
        // A title may have a ticket and no directory, or the other way round.
        let mut titles: Vec<u64> = ["/title", "/ticket"]
            .into_iter()
            .flat_map(|root| {
                names(root).into_iter().flat_map(move |high| {
                    names(&format!("{root}/{high}"))
                        .into_iter()
                        .filter_map(move |low| Some(half(&high)? << 32 | half(&low)?))
                })
            })
            .filter(|title| !HIDDEN.contains(title) && self.storage.has_file(&file(*title)))
            .collect();
        titles.sort_unstable();
        titles.dedup();
        titles
    }

    /// Deletes a title's directory with everything in it.
    pub(super) fn delete_title(&mut self, title: u64) -> Result<(), StorageError> {
        self.storage.delete(&title_directory(title))
    }
}

/// The partition table a disc shows the menu: without its update partitions, so that it never
/// offers an update (spec 03h section 4.3), and with the word that marks a whole disc where an
/// image lost it. `raw` is the disc from byte 0x40000 to 0x50000, `code` its game code. Returns
/// the changed parts as disc offsets and bytes.
pub fn disc_for_menu(raw: &[u8], code: &[u8]) -> Vec<(u64, Vec<u8>)> {
    const BASE: usize = 0x40000;
    let word = |at: usize| {
        raw.get(at..at + 4)
            .and_then(|bytes| bytes.try_into().ok())
            .map(u32::from_be_bytes)
    };
    let mut changed = Vec::new();
    for group in 0..4 {
        let (Some(count), Some(offset)) = (word(group * 8), word(group * 8 + 4)) else {
            continue;
        };
        let Some(start) = (offset as usize)
            .checked_mul(4)
            .and_then(|offset| offset.checked_sub(BASE))
        else {
            continue;
        };
        let length = (count as usize).saturating_mul(8);
        let Some(list) = start
            .checked_add(length)
            .and_then(|end| raw.get(start..end))
            .filter(|list| !list.is_empty())
        else {
            continue;
        };
        let mut kept: Vec<u8> = list
            .as_chunks::<8>()
            .0
            .iter()
            .filter(|entry| entry[4..] != 1u32.to_be_bytes())
            .flatten()
            .copied()
            .collect();
        if kept.len() == length {
            continue;
        }
        let left = (kept.len() / 8) as u32;
        kept.resize(length, 0);
        changed.push(((BASE + group * 8) as u64, left.to_be_bytes().to_vec()));
        changed.push(((BASE + start) as u64, kept));
    }
    const REGION: usize = 0xe000;
    const WHOLE: usize = 0xfffc;
    if word(WHOLE) == Some(0) {
        let region = match crate::Region::from_game_code(code) {
            crate::Region::Jpn => 0u32,
            crate::Region::Usa => 1,
            crate::Region::Eur => 2,
            crate::Region::Kor => 4,
        };
        changed.push(((BASE + REGION) as u64, region.to_be_bytes().to_vec()));
        changed.push((
            (BASE + WHOLE) as u64,
            0xc3f8_1a8e_u32.to_be_bytes().to_vec(),
        ));
    }
    changed
}

/// Puts what `changed` has for a read of the disc at `offset` into its data.
pub fn show_changed(changed: &[(u64, Vec<u8>)], offset: u64, data: &mut [u8]) {
    let end = offset + data.len() as u64;
    for (at, bytes) in changed {
        let first = offset.max(*at);
        let last = end.min(at + bytes.len() as u64);
        if first < last {
            data[(first - offset) as usize..(last - offset) as usize]
                .copy_from_slice(&bytes[(first - at) as usize..(last - at) as usize]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::DiscInfo;
    use super::*;
    use crate::storage::Attributes;

    fn state(files: &[&str]) -> State {
        let mut state = State::new(&DiscInfo::channel(WII_MENU_TITLE));
        for path in files {
            let file = Change::File {
                path: (*path).into(),
                attributes: Attributes::default(),
                contents: vec![1],
            };
            state.storage.import(file).unwrap();
        }
        state
    }

    fn delete(state: &State, path: &str) -> Guard {
        let mut input = path.as_bytes().to_vec();
        input.resize(0x40, 0);
        state.guard(Asked::Files {
            number: 7,
            input: &input,
        })
    }

    const GAME: u64 = 0x0001_0000_4142_4344;

    #[test]
    fn a_save_is_kept_once_before_it_changes() {
        let mut state = state(&[
            "/title/00010000/41424344/data/save",
            "/title/00010000/41424344/content/title.tmd",
            "/title/00000001/00000002/data/cache.dat",
            "/title/00010001/45454545/content/title.tmd",
        ]);
        let keep = Guard::Keep(vec![GAME]);
        let nothing = Guard::Keep(Vec::new());
        let game = "/title/00010000/41424344";
        for path in [game, &format!("{game}/data"), &format!("{game}/data/save")] {
            assert_eq!(delete(&state, path), keep, "{path}");
        }
        for path in [
            "/title/00010000/41424344/data/none",
            "/title/00010000/41424344/content/title.tmd",
            "/title/00000001/00000002/data/cache.dat",
            "/title/00010001/45454545",
        ] {
            assert_eq!(delete(&state, path), nothing, "{path}");
        }
        let open = |state: &State, mode| {
            state.guard(Asked::Open {
                path: "/title/00010000/41424344/data/save",
                mode,
            })
        };
        assert_eq!(open(&state, 1), nothing);
        assert_eq!(open(&state, 2), keep);
        for number in [0x17, 0x22] {
            let asked = Asked::Title {
                number,
                title: GAME,
            };
            assert_eq!(state.guard(asked), keep);
        }
        assert_eq!(state.save_of(GAME).len(), 2);
        state.save_kept(GAME);
        assert_eq!(open(&state, 3), nothing);
        assert_eq!(delete(&state, game), nothing);
    }

    #[test]
    fn a_rename_keeps_what_it_takes_and_what_it_replaces() {
        let state = state(&[
            "/title/00010000/41424344/data/save",
            "/title/00010000/45464748/data/save",
            "/tmp/new",
        ]);
        let rename = |from: &str, to: &str| {
            let mut input = from.as_bytes().to_vec();
            input.resize(0x40, 0);
            input.extend(to.bytes());
            input.resize(0x80, 0);
            state.guard(Asked::Files {
                number: 8,
                input: &input,
            })
        };
        let first = "/title/00010000/41424344/data/save";
        let second = "/title/00010000/45464748/data/save";
        assert_eq!(rename("/tmp/new", first), Guard::Keep(vec![GAME]));
        assert_eq!(
            rename(first, second),
            Guard::Keep(vec![GAME, 0x0001_0000_4546_4748])
        );
        assert_eq!(
            rename("/tmp/new", "/title/00010000/41424344/data/other"),
            Guard::Keep(Vec::new())
        );
    }

    #[test]
    fn formatting_stops_and_the_consoles_own_titles_stay() {
        let state = state(&["/shared2/menu/FaceLib/RFL_DB.dat"]);
        for path in [
            "/shared2/menu",
            "/shared2/menu/FaceLib/RFL_DB.dat",
            "/title/00010004",
            "/title",
            "/sys",
        ] {
            assert_eq!(delete(&state, path), Guard::Format(path.into()));
        }
        for path in [
            "/title/00010008/44564458",
            "/title/00010001/48415858/data/save",
            "/ticket/00010001/48415858.tik",
            "/ticket/00000001/00000002.tik",
            "/title/00000001/00000002/content",
            "/title/00000001/00000050",
        ] {
            assert_eq!(delete(&state, path), Guard::Refuse(INVALID), "{path}");
        }
        for path in ["/shared2/menu/other", "/ticket/00010001/45454545.tik"] {
            assert_eq!(delete(&state, path), Guard::Keep(Vec::new()), "{path}");
        }
    }

    #[test]
    fn the_menu_sees_no_update_partition() {
        let mut raw = vec![0; 0x10000];
        let mut put = |at: usize, value: u32| raw[at..at + 4].copy_from_slice(&value.to_be_bytes());
        put(0, 3);
        put(4, 0x40020 / 4);
        for (index, [offset, kind]) in [[0x50000, 1], [0x80000, 0], [0x90000, 2]]
            .into_iter()
            .enumerate()
        {
            put(0x20 + index * 8, offset / 4);
            put(0x24 + index * 8, kind);
        }
        let changed = disc_for_menu(&raw, b"RABP");
        let shown = |offset: u64, length: usize| {
            let at = offset as usize - 0x40000;
            let mut data = raw[at..at + length].to_vec();
            show_changed(&changed, offset, &mut data);
            data.as_chunks::<4>()
                .0
                .iter()
                .map(|word| u32::from_be_bytes(*word))
                .collect::<Vec<_>>()
        };
        assert_eq!(shown(0x40000, 8), [2, 0x40020 / 4]);
        let entries = [0x80000 / 4, 0, 0x90000 / 4, 2, 0, 0];
        assert_eq!(shown(0x40020, 24), entries);
        // A read that begins in the list, and one that has nothing to change.
        assert_eq!(shown(0x40028, 8), entries[2..4]);
        assert_eq!(shown(0x40100, 4), [0]);
        assert_eq!(shown(0x4e000, 4), [2]);
        assert_eq!(shown(0x4fffc, 4), [0xc3f8_1a8e]);
        // A wild table changes nothing and reads nothing it should not.
        raw[..8].fill(0xff);
        raw[0xfffc] = 1;
        assert!(disc_for_menu(&raw, b"RABP").is_empty());
        assert!(disc_for_menu(&[], b"").is_empty());
    }
}
