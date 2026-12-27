//! Installs the player's own Wii Menu and its channels from the update partition of one of
//! their discs (spec 03h section 1). What was there before stays: a title is replaced by a newer
//! version of itself only, and nobody's saves or settings are touched.

use super::{
    HOME_TITLE,
    save_data::install_system,
    storage::{StorageArea, record_parts},
};
use alchemii_disc::{
    Wad,
    installed::{SHARED_MAP, SHARED_RECORD, shared_content},
    update::{Package, Update},
};
pub use alchemii_wii::Region;
use alchemii_wii::storage::{Attributes, Change};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

pub(super) const SETTINGS: &str = "/title/00000001/00000002/data/setting.txt";
const OWNERS: &str = "/sys/uid.sys";
/// The owner number of the first title, the Wii Menu.
const FIRST_OWNER: u32 = 0x1000;
/// A footer up to this size is no banner.
const NO_BANNER: usize = 0x40;

/// A Wii Menu on a disc.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub disc: PathBuf,
    pub version: u16,
    pub region: Region,
}

/// The region of a Wii Menu by its title version (spec 03h section 1.4).
pub fn menu_region(version: u16) -> Option<Region> {
    match version & 0x1f {
        0 => Some(Region::Jpn),
        1 => Some(Region::Usa),
        2 => Some(Region::Eur),
        6 => Some(Region::Kor),
        _ => None,
    }
}

/// What a player calls the region.
pub fn region_name(region: Region) -> &'static str {
    match region {
        Region::Usa => "America",
        Region::Eur => "Europe",
        Region::Jpn => "Japan",
        Region::Kor => "Korea",
    }
}

/// The Wii Menu on the disc at `path`, if it has one.
pub fn on_disc(path: &Path) -> Result<Option<Found>, String> {
    let update = Update::open(path).map_err(|error| error.to_string())?;
    Ok(update.and_then(|update| {
        update
            .packages
            .iter()
            .filter(|package| package.title == HOME_TITLE)
            .filter_map(|package| {
                Some(Found {
                    disc: path.to_owned(),
                    version: package.version,
                    region: menu_region(package.version)?,
                })
            })
            .max_by_key(|found| found.version)
    }))
}

/// The one to offer: the newest for the region the console is set to, or the newest of all.
pub fn best(found: Vec<Found>, set: Option<Region>) -> Option<Found> {
    found
        .into_iter()
        .max_by_key(|menu| (set == Some(menu.region), menu.version))
}

/// The region the console in the storage area at `root` is set to. None before its first start.
pub fn region_set(root: &Path) -> Option<Region> {
    let record = root.join(super::storage::encode(SETTINGS));
    let bytes = std::fs::read(record).ok()?;
    alchemii_wii::region_of_setting_txt(bytes.get(19..)?.try_into().ok()?)
}

/// Where the menu and the titles leave each other word (spec 03h section 5.1).
const STATE: &str = "/title/00000001/00000002/data/state.dat";

/// Leaves the Wii Menu the word a game leaves when it goes back to it. A game that was ended from
/// outside had no chance to, and the menu would start as after switching the console on, with
/// its health warning (spec 03h section 5.6).
pub fn came_back(root: &Path) -> Result<(), String> {
    const HEADER: usize = 19;
    let record = root.join(super::storage::encode(STATE));
    let Ok(mut bytes) = std::fs::read(&record) else {
        return Ok(());
    };
    let Some(state) = bytes
        .get_mut(HEADER..)
        .and_then(|state| <&mut [u8; 0x20]>::try_from(state).ok())
    else {
        return Ok(());
    };
    let sum = |state: &[u8; 0x20]| {
        let (words, _) = state.as_chunks::<4>();
        let words = words.iter().skip(1).map(|word| u32::from_be_bytes(*word));
        words.fold(0, u32::wrapping_add).to_be_bytes()
    };
    // The menu started a title, which left nothing.
    if state[..4] != sum(state) || state[5] != 0xFF {
        return Ok(());
    }
    state[5] = 3;
    state[7] = 0;
    let sum = sum(state);
    state[..4].copy_from_slice(&sum);
    super::write_host_file(&record, &bytes).map_err(|error| format!("{STATE}: {error}"))
}

/// What of an update partition is installed (spec 03h section 1.2). The rest is mostly system
/// software, which has no use here.
fn wanted(title: u64) -> bool {
    let low = (title as u32).to_be_bytes();
    match title >> 32 {
        1 => title == HOME_TITLE,
        0x0001_0002 => {
            matches!(&low, b"HACA" | b"HAYA" | b"HAAA" | b"HABA")
                || matches!(&low[..3], b"HAF" | b"HAG")
        }
        0x0001_0008 => matches!(&low[..3], b"HAK" | b"HAL"),
        _ => false,
    }
}

/// Installs the Wii Menu on `disc` into the storage area at `root`, set to its region. An
/// installation that fails or is interrupted leaves everything as it was. Returns what was left
/// out, and why.
pub fn install(
    root: &Path,
    disc: &Path,
    mut progress: impl FnMut(f32),
) -> Result<Vec<String>, String> {
    let none = || "This disc has no Wii Menu on it.".to_owned();
    let mut update = Update::open(disc)
        .map_err(|error| error.to_string())?
        .ok_or_else(none)?;
    let mut notes = std::mem::take(&mut update.notes);
    let packages: Vec<Package> = update
        .packages
        .iter()
        .filter(|package| wanted(package.title))
        .cloned()
        .collect();
    for left in update.packages.iter().filter(|p| !wanted(p.title)) {
        let what = match (left.title >> 32, left.title as u32) {
            (1, 3..=0xff) => "system software",
            (1, 0x100 | 0x101) => "GameCube support",
            _ => "title",
        };
        notes.push(format!("{what} {:016x} is left out", left.title));
    }
    let mut titles = Vec::new();
    for (index, package) in packages.iter().enumerate() {
        progress(index as f32 / packages.len() as f32);
        match update.read(package) {
            Ok(wad) => titles.push(wad),
            Err(error) if package.title == HOME_TITLE => {
                return Err(format!("The Wii Menu on this disc is damaged: {error}"));
            }
            Err(error) => notes.push(format!("title {:016x}: {error}", package.title)),
        }
    }
    // The menu's owner number is the first.
    titles.sort_by_key(|wad| (wad.title != HOME_TITLE, wad.title));
    let region = titles
        .first()
        .filter(|wad| wad.title == HOME_TITLE)
        .and_then(|wad| menu_region(wad.version()))
        .ok_or_else(none)?;

    let _lock = StorageArea::lock_session(root)?;
    let (area, records) = StorageArea::load(root)?;
    let mut plan = Plan::new(records);
    for wad in titles {
        plan.title(wad)?;
    }
    plan.set_region(region)?;
    let (write, remove) = plan.records(&area);
    install_system(root, write, remove)
        .map_err(|error| format!("The Wii Menu could not be stored: {error}"))?;
    progress(1.);
    Ok(notes)
}

type Item = (Attributes, Option<Vec<u8>>);
/// Records to write by their path, each in parts, and those to remove.
type Records = (BTreeMap<String, Vec<Vec<u8>>>, Vec<String>);

/// What an installation changes in a storage area.
#[derive(Default)]
pub(super) struct Plan {
    old: BTreeMap<String, Item>,
    pub(super) write: BTreeMap<String, Item>,
    pub(super) remove: BTreeSet<String>,
}

impl Plan {
    /// The changed records for `area`.
    pub(super) fn records(self, area: &StorageArea) -> Records {
        let mut next = area.next_order();
        let mut write = BTreeMap::new();
        for (path, (attributes, contents)) in self.write {
            let order = area.record_order(&path).unwrap_or_else(|| {
                next += 1;
                next - 1
            });
            write.insert(path, record_parts(order, attributes, contents, None));
        }
        (write, self.remove.into_iter().collect())
    }

    /// Nothing yet, for a storage area with these records.
    pub(super) fn new(records: Vec<Change>) -> Self {
        let mut plan = Self::default();
        for record in records {
            match record {
                Change::Directory { path, attributes } => {
                    plan.old.insert(path, (attributes, None));
                }
                Change::File {
                    path,
                    attributes,
                    contents,
                } => {
                    plan.old.insert(path, (attributes, Some(contents)));
                }
                // Only a game's own large files; none of them is a title's.
                Change::SparseFile { path, .. } => {
                    plan.old.insert(path, Default::default());
                }
                Change::Removed { .. } | Change::Keep { .. } => {}
            }
        }
        plan
    }

    pub(super) fn file(&self, path: &str) -> Option<&[u8]> {
        self.write
            .get(path)
            .or_else(|| self.old.get(path))?
            .1
            .as_deref()
    }

    /// Writes a file that isn't there, or with `replace` also one that is.
    pub(super) fn put(&mut self, path: String, contents: Vec<u8>, replace: bool) {
        if !replace && self.file(&path).is_some() {
            return;
        }
        let attributes = self.old.get(&path).map(|old| old.0).unwrap_or_default();
        self.remove.remove(&path);
        self.write.insert(path, (attributes, Some(contents)));
    }

    /// The version of a title that is there.
    pub(super) fn version(&self, title: u64) -> Option<u16> {
        let (high, low) = (title >> 32, title as u32);
        let metadata = self.file(&format!("/title/{high:08x}/{low:08x}/content/title.tmd"))?;
        let version = metadata.get(0x1dc..0x1de);
        Some(
            version
                .and_then(|version| version.try_into().ok())
                .map_or(0, u16::from_be_bytes),
        )
    }

    /// Installs a title as one unit, unless a newer one is there. The same version only gets
    /// back what it lacks.
    pub(super) fn title(&mut self, wad: Wad) -> Result<(), String> {
        let (high, low) = (wad.title >> 32, wad.title as u32);
        let directory = format!("/title/{high:08x}/{low:08x}");
        let content = format!("{directory}/content");
        let metadata = format!("{content}/title.tmd");
        let there = self.version(wad.title);
        if there.is_some_and(|there| there > wad.version()) {
            return Ok(());
        }
        let replace = there.is_some_and(|there| there < wad.version());
        if replace {
            let prefix = format!("{content}/");
            self.remove.extend(
                self.old
                    .keys()
                    .filter(|path| path.starts_with(&prefix) && path.ends_with(".app"))
                    .cloned(),
            );
        }
        let group = u16::from_be_bytes(wad.group);
        for item in wad.contents {
            let own = format!("{content}/{:08x}.app", item.id);
            if !item.shared {
                self.put(own, item.bytes, replace);
            } else if replace || self.file(&own).is_none() {
                self.share(&item.sha1, item.bytes)?;
            }
        }
        self.put(metadata, wad.metadata, replace);
        self.put(
            format!("/ticket/{high:08x}/{low:08x}.tik"),
            wad.ticket,
            replace,
        );
        if wad.footer.len() > NO_BANNER {
            self.put(
                format!("/meta/{high:08x}/{low:08x}/title.met"),
                wad.footer,
                replace,
            );
        }
        let owner = self.owner(wad.title)?;
        let data = format!("{directory}/data");
        let mut attributes = self.old.get(&data).map(|old| old.0).unwrap_or_default();
        (attributes.owner, attributes.group) = (owner, group);
        self.write.insert(data, (attributes, None));
        Ok(())
    }

    /// Stores a shared content once (spec 03h section 1.3).
    fn share(&mut self, sha1: &[u8; 20], bytes: Vec<u8>) -> Result<(), String> {
        let mut map = self.file(SHARED_MAP).unwrap_or_default().to_vec();
        if let Some(path) = shared_content(&map, sha1) {
            // The map knows it. It may have lost its file.
            self.put(path, bytes, false);
            return Ok(());
        }
        let names = map.as_chunks::<{ SHARED_RECORD }>().0.iter();
        let next = names
            .filter_map(|record| {
                u32::from_str_radix(std::str::from_utf8(&record[..8]).ok()?, 16).ok()
            })
            .max()
            .map_or(Some(0), |last| last.checked_add(1))
            .ok_or("There are too many shared contents.")?;
        // A map that was cut short keeps its whole records.
        map.truncate(map.len() - map.len() % SHARED_RECORD);
        map.extend(format!("{next:08x}").bytes());
        map.extend(sha1);
        self.put(SHARED_MAP.into(), map, true);
        // The map says nothing of a file with this name, so it is nobody's.
        self.put(format!("/shared1/{next:08x}.app"), bytes, true);
        Ok(())
    }

    /// The title's owner number, a new one if it has none (spec 03h section 1.6).
    pub(super) fn owner(&mut self, title: u64) -> Result<u32, String> {
        let mut table = self.file(OWNERS).unwrap_or_default().to_vec();
        let number =
            |record: &[u8; 12]| u32::from_be_bytes([record[8], record[9], record[10], record[11]]);
        let records = table.as_chunks::<12>().0;
        if let Some(record) = records.iter().find(|r| r[..8] == title.to_be_bytes()) {
            return Ok(number(record));
        }
        let next = records
            .iter()
            .map(number)
            .max()
            .map_or(Some(FIRST_OWNER), |last| last.checked_add(1))
            .ok_or("There are too many titles.")?;
        table.truncate(table.len() - table.len() % 12);
        table.extend(title.to_be_bytes());
        table.extend(next.to_be_bytes());
        self.put(OWNERS.into(), table, true);
        Ok(next)
    }

    /// Sets the console to the menu's region. Without settings the first start makes them.
    pub(super) fn set_region(&mut self, region: Region) -> Result<(), String> {
        let Some(old) = self.file(SETTINGS) else {
            return Ok(());
        };
        let old: &[u8; 256] = old
            .try_into()
            .map_err(|_| "The console's settings are damaged.")?;
        if alchemii_wii::region_of_setting_txt(old) == Some(region) {
            return Ok(());
        }
        let new = alchemii_wii::set_region(old, region).map_err(|error| error.to_string())?;
        self.put(SETTINGS.into(), new.to_vec(), true);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alchemii_disc::{
        WadContent,
        fake::{self, FakeContent},
    };

    const CHANNEL: u64 = 0x0001_0002_4841_4341;

    /// A title with one content of its own and `shared` ones, told apart by their first byte.
    fn wad(title: u64, version: u16, own: &[u8], shared: &[u8]) -> Wad {
        let mut metadata = vec![0; 0x1e4];
        metadata[0x18c..0x194].copy_from_slice(&title.to_be_bytes());
        metadata[0x1dc..0x1de].copy_from_slice(&version.to_be_bytes());
        let mut contents = vec![WadContent {
            id: u32::from(version),
            index: 0,
            shared: false,
            sha1: [0; 20],
            bytes: own.to_vec(),
        }];
        contents.extend(shared.iter().enumerate().map(|(index, &kind)| WadContent {
            id: 0x100 + index as u32,
            index: 1 + index as u16,
            shared: true,
            sha1: [kind; 20],
            bytes: vec![kind; 3],
        }));
        Wad {
            title,
            group: *b"01",
            ios_number: 70,
            metadata,
            ticket: vec![version as u8; 0x2a4],
            contents,
            footer: vec![7; 0x80],
        }
    }

    /// The storage area after the plan.
    fn after(plan: Plan) -> Vec<Change> {
        let mut all = plan.old;
        for path in plan.remove {
            all.remove(&path);
        }
        all.extend(plan.write);
        all.into_iter()
            .map(|(path, (attributes, contents))| match contents {
                Some(contents) => Change::File {
                    path,
                    attributes,
                    contents,
                },
                None => Change::Directory { path, attributes },
            })
            .collect()
    }

    fn plan(records: Vec<Change>, titles: Vec<Wad>) -> Plan {
        let mut plan = Plan::new(records);
        for wad in titles {
            plan.title(wad).unwrap();
        }
        plan.set_region(Region::Usa).unwrap();
        plan
    }

    fn file(path: &str, contents: &[u8]) -> Change {
        Change::File {
            path: path.into(),
            attributes: Attributes::default(),
            contents: contents.to_vec(),
        }
    }

    #[test]
    fn a_first_installation_stores_shared_contents_once_and_numbers_the_titles() {
        let titles = vec![
            wad(HOME_TITLE, 481, b"menu", b"ab"),
            wad(CHANNEL, 6, b"mii", b"bc"),
        ];
        let plan = plan(Vec::new(), titles);
        assert_eq!(
            plan.file("/title/00000001/00000002/content/000001e1.app"),
            Some(&b"menu"[..])
        );
        assert_eq!(plan.file("/shared1/00000001.app"), Some(&b"bbb"[..]));
        assert_eq!(plan.file("/shared1/00000002.app"), Some(&b"ccc"[..]));
        assert!(plan.file("/shared1/00000003.app").is_none());
        let map = plan.file(SHARED_MAP).unwrap();
        assert_eq!(map.len(), 3 * SHARED_RECORD);
        assert_eq!(&map[SHARED_RECORD..][..9], b"00000001b");
        assert_eq!(
            plan.file("/meta/00010002/48414341/title.met")
                .unwrap()
                .len(),
            0x80
        );
        let owners = plan.file(OWNERS).unwrap();
        assert_eq!(owners[..12], [0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0x10, 0]);
        assert_eq!(owners[20..], [0, 0, 0x10, 1]);
        let (attributes, contents) = &plan.write["/title/00010002/48414341/data"];
        assert_eq!((attributes.owner, attributes.group), (0x1001, 0x3031));
        assert!(contents.is_none());
        // Again: nothing is missing, so no file changes.
        let again = super::tests::plan(
            after(plan),
            vec![
                wad(HOME_TITLE, 481, b"other", b"ab"),
                wad(CHANNEL, 6, b"other", b"bc"),
            ],
        );
        assert!(again.write.values().all(|(_, contents)| contents.is_none()));
        assert!(again.remove.is_empty());
    }

    /// Every record in a storage area.
    fn stored(root: &Path) -> BTreeMap<String, Vec<u8>> {
        std::fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| entry.file_name().to_string_lossy().starts_with('n'))
            .map(|entry| {
                let name = entry.file_name().into_string().unwrap();
                (name, std::fs::read(entry.path()).unwrap())
            })
            .collect()
    }

    /// Spec 03h section 7, test 1.
    #[test]
    fn a_disc_installs_its_menu_and_channels_once() {
        let content = |id, shared, bytes| FakeContent { id, shared, bytes };
        let second = 0x0001_0002_4841_4141;
        let package = |title, own| {
            let contents = [content(1, false, own), content(2, true, b"font")];
            fake::package(title, 481, &contents, &[7; 0x80])
        };
        let mut boot = package(1, b"boot");
        boot[4..6].copy_from_slice(b"ib");
        let mut packages = [
            ("ios.wad", package(0x1_0000_0046, b"ios")),
            ("boot2.wad", boot),
            ("mii.wad", package(CHANNEL, b"mii")),
            ("menu.wad", package(HOME_TITLE, b"menu")),
            ("photo.wad.out.wad", package(second, b"photo")),
        ];
        let folder = std::env::temp_dir().join(format!("alchemii-wii-menu-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let disc = folder.join("disc.iso");
        let root = |name: &str| {
            let root = folder.join(name);
            std::fs::create_dir_all(&root).unwrap();
            root
        };
        let good = root("good");
        std::fs::write(&disc, fake::disc(Some(&packages))).unwrap();
        assert_eq!(on_disc(&disc).unwrap().unwrap().version, 481);

        let notes = install(&good, &disc, |_| {}).unwrap();
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes[0].contains("boot program is left out"));
        assert_eq!(notes[1], "system software 0000000100000046 is left out");
        let first = stored(&good);
        let read = |path: &str| {
            first
                .get(&super::super::storage::encode(path))
                .map(|bytes| &bytes[19..])
        };
        for (title, own) in [
            ("00000001/00000002", &b"menu"[..]),
            ("00010002/48414341", b"mii"),
            ("00010002/48414141", b"photo"),
        ] {
            let content = format!("/title/{title}/content");
            assert_eq!(read(&format!("{content}/00000001.app")), Some(own));
            assert!(read(&format!("{content}/title.tmd")).is_some());
            assert!(read(&format!("{content}/00000002.app")).is_none());
            assert!(read(&format!("/ticket/{title}.tik")).is_some());
        }
        assert_eq!(read("/shared1/00000000.app"), Some(&b"font"[..]));
        assert!(read("/shared1/00000001.app").is_none());
        assert_eq!(read(SHARED_MAP).unwrap().len(), SHARED_RECORD);
        assert!(read("/title/00000001/00000046/content/title.tmd").is_none());
        let owners = read(OWNERS).unwrap();
        assert_eq!(owners.len(), 3 * 12);
        assert_eq!(owners[..12], [0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0x10, 0]);
        // What was stored can be opened again as a title to build.
        let record = alchemii_disc::installed::title_record(&good, CHANNEL);
        assert_eq!(Wad::open(&record).unwrap().contents[1].bytes, b"font");

        install(&good, &disc, |_| {}).unwrap();
        assert!(stored(&good) == first, "a second install changed something");

        // One changed byte refuses that title by name, and only that one.
        let mii = &mut packages[2].1;
        let at = mii.len() - 0x100;
        mii[at] ^= 1;
        std::fs::write(&disc, fake::disc(Some(&packages))).unwrap();
        let damaged = root("damaged");
        let notes = install(&damaged, &disc, |_| {}).unwrap();
        assert!(
            notes.iter().any(|note| note.contains("0001000248414341")),
            "{notes:?}"
        );
        let after = stored(&damaged);
        let hidden = |part: &str| {
            let part = &super::super::storage::encode(part)[1..];
            after.keys().any(|name| name.contains(part))
        };
        assert!(!hidden("48414341") && hidden("48414141"));

        std::fs::write(&disc, fake::disc(None)).unwrap();
        assert_eq!(on_disc(&disc).unwrap(), None);
        let none = root("none");
        let error = install(&none, &disc, |_| {}).unwrap_err();
        assert!(error.contains("has no Wii Menu on it"), "{error}");
        assert!(stored(&none).is_empty());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// Installs from the disc `ALCHEMII_WII_DISC` names into the new folder `ALCHEMII_WII_ROOT`.
    #[test]
    #[ignore = "needs a player's own disc"]
    fn a_players_disc_installs() {
        let path = |name| PathBuf::from(std::env::var_os(name).unwrap());
        let root = path("ALCHEMII_WII_ROOT");
        // Never into a storage area in use.
        std::fs::create_dir(&root).unwrap();
        let notes = install(&root, &path("ALCHEMII_WII_DISC"), |_| {}).unwrap();
        println!("{} records; {notes:#?}", stored(&root).len());
        let menu = alchemii_disc::installed::title_record(&root, HOME_TITLE);
        println!("Wii Menu {}", Wad::open(&menu).unwrap().version());
    }

    #[test]
    fn a_newer_version_replaces_a_title_whole_and_leaves_its_save() {
        let save = "/title/00010002/48414341/data/save";
        let old = after(plan(
            vec![file(save, b"mine")],
            vec![wad(CHANNEL, 2, b"old", b"a")],
        ));
        let newer = plan(old.clone(), vec![wad(CHANNEL, 6, b"new", b"a")]);
        let content = "/title/00010002/48414341/content";
        assert!(newer.remove.contains(&format!("{content}/00000002.app")));
        assert_eq!(
            newer.file(&format!("{content}/00000006.app")),
            Some(&b"new"[..])
        );
        assert_eq!(newer.file("/ticket/00010002/48414341.tik").unwrap()[0], 6);
        assert!(!newer.write.contains_key(save) && newer.file(save) == Some(b"mine"));
        // An older one changes nothing.
        let older = plan(old, vec![wad(CHANNEL, 1, b"older", b"z")]);
        assert!(older.write.is_empty() && older.remove.is_empty());
    }

    #[test]
    fn a_channel_from_before_shared_contents_keeps_its_own_copies() {
        let content = "/title/00010002/48414341/content";
        let mut old = after(plan(Vec::new(), vec![wad(CHANNEL, 6, b"mii", b"")]));
        old.push(file(&format!("{content}/00000100.app"), b"aaa"));
        let plan = plan(old, vec![wad(CHANNEL, 6, b"mii", b"a")]);
        assert!(plan.file(SHARED_MAP).is_none());
    }

    #[test]
    fn the_console_is_set_to_the_menus_region_only_when_it_has_another() {
        let settings = |region: Region| {
            let (mut info, _) = region.settings(None);
            info.serial = "123456789".into();
            alchemii_wii::setting_txt(&info).unwrap()
        };
        let set = |region| plan(vec![file(SETTINGS, &settings(region))], Vec::new());
        assert!(set(Region::Usa).write.is_empty());
        assert_eq!(
            set(Region::Eur).file(SETTINGS),
            Some(&settings(Region::Usa)[..])
        );
    }

    #[test]
    fn the_newest_menu_of_the_consoles_region_comes_first() {
        let found = |version| Found {
            disc: format!("{version}.iso").into(),
            version,
            region: menu_region(version).unwrap(),
        };
        let all = vec![found(257), found(482), found(481)];
        let pick = |set| best(all.clone(), set).unwrap().version;
        assert_eq!((pick(None), pick(Some(Region::Usa))), (482, 481));
        // None of that region: the newest, which the player is asked about.
        assert_eq!(pick(Some(Region::Jpn)), 482);
        assert_eq!(menu_region(0x1f), None);
    }

    #[test]
    fn a_title_ended_from_outside_leaves_word_as_one_that_goes_back() {
        let root = std::env::temp_dir().join(format!("alchemii-state-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        came_back(&root).unwrap();
        let record = root.join(super::super::storage::encode(STATE));
        let header = [9; 19];
        let after = |first: [u8; 8]| {
            let mut state = [0; 0x20];
            state[..8].copy_from_slice(&first);
            std::fs::write(&record, [&header[..], &state].concat()).unwrap();
            came_back(&root).unwrap();
            let bytes = std::fs::read(&record).unwrap();
            assert_eq!((&bytes[..19], bytes.len()), (&header[..], 19 + 0x20));
            assert_eq!(bytes[27..], [0; 24]);
            <[u8; 8]>::try_from(&bytes[19..27]).unwrap()
        };
        let launched = [0xC1, 0xFF, 1, 0, 0xC1, 0xFF, 1, 0];
        let returned = [0xC1, 3, 1, 0, 0xC1, 3, 1, 0];
        assert_eq!(after(launched), returned);
        // What a game left itself, and what is not whole, stays.
        let arguments = [0xC1, 3, 1, 2, 0xC1, 3, 1, 2];
        assert_eq!(after(arguments), arguments);
        let wrong = [0, 0, 0, 0, 0xC1, 0xFF, 1, 0];
        assert_eq!(after(wrong), wrong);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn only_the_menu_and_its_channels_are_wanted() {
        for title in [
            HOME_TITLE,
            CHANNEL,
            0x0001_0002_4841_4645,
            0x0001_0008_4841_4B45,
        ] {
            assert!(wanted(title), "{title:x}");
        }
        for title in [1, 0x1_0000_0046, 0x1_0000_0100, 0x0001_0002_5858_5858] {
            assert!(!wanted(title), "{title:x}");
        }
    }
}
