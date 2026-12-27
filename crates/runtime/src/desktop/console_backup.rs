//! Imports the Wii Menu, channels, saves, Miis and settings from the player's own backup of
//! their console (spec 03h section 2). What is there already stays: a title gives way to a newer
//! version of itself only, and a save or a setting only where the player says so.

use super::{
    HOME_TITLE,
    save_data::{self, Id, Replaced, change_path, is_console_file, metadata::wii_name, nand_id},
    storage::StorageArea,
    wii_menu::{Plan, SETTINGS as CONSOLE, menu_region, region_name},
};
use alchemii_disc::{
    Wad, banner,
    flash::{self, Flash, Title, title_number},
};
use alchemii_wii::storage::{Attributes, Change, Storage};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::Path,
};

const MIIS: &str = "/shared2/menu";
const SYSCONF: &str = "/shared2/sys/SYSCONF";
const MENU_DATA: &str = "/title/00000001/00000002/data";

/// Something of the player's, which stays as a whole or is replaced as a whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Item {
    Save(u64),
    Miis,
    Settings,
    /// The region and model.
    Console,
}

impl Item {
    /// What the player calls it by.
    pub fn code(self) -> String {
        match self {
            Item::Save(HOME_TITLE) => "menu".into(),
            Item::Save(title) => code(title),
            Item::Miis => "miis".into(),
            Item::Settings => "settings".into(),
            Item::Console => "console".into(),
        }
    }

    /// Whether the file at `path` is part of it.
    fn has(self, path: &str) -> bool {
        match self {
            Item::Save(title) => path != CONSOLE && path.starts_with(&format!("{}/", data(title))),
            Item::Miis => path.starts_with(&format!("{MIIS}/")),
            Item::Settings => path == SYSCONF,
            Item::Console => path == CONSOLE,
        }
    }
}

fn data(title: u64) -> String {
    format!("/title/{:08x}/{:08x}/data", title >> 32, title as u32)
}

/// A title's four letters, or its number where it has none.
fn code(title: u64) -> String {
    let low = (title as u32).to_be_bytes();
    match std::str::from_utf8(&low) {
        Ok(text) if low.iter().all(u8::is_ascii_alphanumeric) => text.to_owned(),
        _ => format!("{:08x}-{:08x}", title >> 32, title as u32),
    }
}

/// What the import does with one thing in the backup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Does {
    Add,
    /// Takes the place of an older version.
    Update(u16),
    /// The same version is there.
    KeepSame,
    /// A newer version is there.
    KeepNewer(u16),
    /// The player has their own.
    KeepYours,
    ReplaceYours,
}

/// One thing in the backup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub name: String,
    pub code: String,
    /// Of a title.
    pub version: Option<u16>,
    pub size: u64,
    pub does: Does,
}

impl fmt::Display for Line {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} [{}]", self.name, self.code)?;
        if let Some(version) = self.version {
            write!(f, " version {version}")?;
        }
        write!(f, ", {} KB: ", self.size.div_ceil(1024))?;
        match self.does {
            Does::Add => write!(f, "add"),
            Does::Update(from) => write!(f, "update from version {from}"),
            Does::KeepSame => write!(f, "already here"),
            Does::KeepNewer(there) => write!(f, "kept your newer version {there}"),
            Does::KeepYours => write!(f, "kept yours"),
            Does::ReplaceYours => write!(f, "replace yours, and keep a copy of it"),
        }
    }
}

/// What an import does, and what else there is to know.
#[derive(Debug, Default)]
pub struct Report {
    pub lines: Vec<Line>,
    pub notes: Vec<String>,
}

/// Files and directories by their path.
type Files = BTreeMap<String, (Attributes, Option<Vec<u8>>)>;

struct Mine {
    name: String,
    group: u16,
    files: Files,
}

/// Everything in a backup that can be imported, read and checked.
pub struct Backup {
    titles: Vec<(String, Wad)>,
    items: BTreeMap<Item, Mine>,
    notes: Vec<String>,
}

impl Backup {
    /// Reads the image at `path`. `keys` is the key file of an image without keys of its own.
    pub fn open(path: &Path, keys: Option<&Path>) -> Result<Self, String> {
        let mut flash = Flash::open(path, keys).map_err(|error| error.to_string())?;
        let mut backup = Self {
            titles: Vec::new(),
            items: BTreeMap::new(),
            notes: Vec::new(),
        };
        let mut incomplete = Vec::new();
        for title in flash.titles() {
            if !wanted(title) {
                continue;
            }
            match flash.title(title) {
                Title::Whole(wad) if title == HOME_TITLE && contents(&wad) == 1 => {
                    backup.notes.push(
                        "This backup is from a Wii that was never set up. Install the Wii Menu \
                         from one of your Wii discs instead."
                            .into(),
                    );
                }
                Title::Whole(wad) => {
                    let name = if title == HOME_TITLE {
                        Some("Wii Menu".into())
                    } else {
                        banner::channel_name(&wad, None)
                    };
                    let name = name.unwrap_or_else(|| "Channel".into());
                    backup.titles.push((name, *wad));
                }
                Title::Incomplete => incomplete.push(code(title)),
                Title::Damaged(why) => {
                    let title = code(title);
                    backup
                        .notes
                        .push(format!("Title {title} is damaged and left out: {why}"));
                }
            }
        }
        if !incomplete.is_empty() {
            backup.notes.push(format!(
                "Left out, because their contents are not in the backup: {}",
                incomplete.join(", ")
            ));
        }
        // The menu's owner number is the first.
        backup
            .titles
            .sort_by_key(|(_, wad)| (wad.title != HOME_TITLE, wad.title));
        backup.read_items(&mut flash);
        Ok(backup)
    }

    fn read_items(&mut self, flash: &mut Flash) {
        let own: BTreeSet<u64> = self.titles.iter().map(|(_, wad)| wad.title).collect();
        let saves: BTreeSet<u64> = flash
            .items()
            .keys()
            .filter_map(|path| title_number(path.strip_prefix("/title/")?.strip_suffix("/data")?))
            .filter(|title| {
                title >> 32 == 0x0001_0000 || *title == HOME_TITLE || own.contains(title)
            })
            .collect();
        let items =
            saves
                .into_iter()
                .map(Item::Save)
                .chain([Item::Miis, Item::Settings, Item::Console]);
        for item in items {
            match read_item(flash, item) {
                Ok(Some(mine)) => {
                    self.items.insert(item, mine);
                }
                Ok(None) => {}
                Err(why) => self
                    .notes
                    .push(format!("[{}] is left out: {why}", item.code())),
            }
        }
    }

    /// What an import into the storage area at `root` would do. Nothing changes.
    pub fn preview(&self, root: &Path, replace: &BTreeSet<Item>) -> Result<Report, String> {
        let _lock = StorageArea::lock_session(root)?;
        let (_, records) = StorageArea::load(root)?;
        let sizes = sizes(&records);
        Ok(self.report(&Plan::new(records), &sizes, replace))
    }

    /// Imports into the storage area at `root`, all of it or nothing. `replace` are the things of
    /// the player's that give way; a copy of each stays.
    pub fn import(self, root: &Path, replace: &BTreeSet<Item>) -> Result<Report, String> {
        let _lock = StorageArea::lock_session(root)?;
        let (area, records) = StorageArea::load(root)?;
        let mut sizes = sizes(&records);
        let give_way: Vec<Item> = replace
            .iter()
            .copied()
            .filter(|item| self.items.contains_key(item) && has_any(&sizes, *item))
            .collect();
        let replaced = replaced(&records, &give_way);
        let mut plan = Plan::new(records);
        let report = self.report(&plan, &sizes, replace);
        let mut new_region = plan.version(HOME_TITLE);
        for (_, wad) in self.titles {
            plan.title(wad)?;
        }
        let menu = plan.version(HOME_TITLE);
        // Only a new menu or new settings can disagree about the region.
        new_region = menu.filter(|_| menu != new_region);
        for (item, mine) in self.items {
            if has_any(&sizes, item) {
                if !give_way.contains(&item) {
                    continue;
                }
                let old = sizes.keys().filter(|path| item.has(path)).cloned();
                plan.remove.extend(old);
            }
            if item == Item::Console {
                new_region = menu;
            }
            let mut owner = None;
            if let Item::Save(title) = item {
                let attributes = Attributes {
                    owner: plan.owner(title)?,
                    group: mine.group,
                    ..Attributes::default()
                };
                owner = Some(attributes.owner);
                plan.write.insert(data(title), (attributes, None));
            }
            for (path, (mut attributes, contents)) in mine.files {
                // The number the title has here, not the one it had on the console.
                attributes.owner = owner.unwrap_or(attributes.owner);
                plan.remove.remove(&path);
                plan.write.insert(path, (attributes, contents));
            }
        }
        if let Some(region) = new_region.and_then(menu_region) {
            plan.set_region(region)?;
        }
        for path in &plan.remove {
            sizes.remove(path);
        }
        for (path, (_, contents)) in &plan.write {
            sizes.insert(path.clone(), contents.as_ref().map(Vec::len));
        }
        fits(sizes)?;
        let (write, remove) = plan.records(&area);
        save_data::replace_system(root, write, remove, replaced)
            .map_err(|error| format!("The backup could not be imported: {error}"))?;
        Ok(report)
    }

    fn report(&self, plan: &Plan, sizes: &Sizes, replace: &BTreeSet<Item>) -> Report {
        let mut notes = self.notes.clone();
        let titles = self.titles.iter().map(|(name, wad)| {
            let version = wad.version();
            let does = match plan.version(wad.title) {
                None => Does::Add,
                Some(there) if there < version => Does::Update(there),
                Some(there) if there == version => Does::KeepSame,
                Some(there) => Does::KeepNewer(there),
            };
            let changes = matches!(does, Does::Add | Does::Update(_));
            if wad.title == HOME_TITLE
                && changes
                && let Some(new) = menu_region(version)
                && let Some(set) = plan.file(CONSOLE).and_then(|old| old.try_into().ok())
                && let Some(set) = alchemii_wii::region_of_setting_txt(set)
                && set != new
            {
                notes.push(format!(
                    "The Wii Menu is for {}. Your Wii is set to {} and changes with it.",
                    region_name(new),
                    region_name(set),
                ));
            }
            let contents = wad.contents.iter().map(|content| content.bytes.len());
            Line {
                name: name.clone(),
                code: code(wad.title),
                version: Some(version),
                size: contents.sum::<usize>() as u64,
                does,
            }
        });
        let mut lines: Vec<Line> = titles.collect();
        lines.extend(self.items.iter().map(|(item, mine)| {
            let files = mine.files.values().filter_map(|(_, file)| file.as_ref());
            Line {
                name: mine.name.clone(),
                code: item.code(),
                version: None,
                size: files.map(Vec::len).sum::<usize>() as u64,
                does: match has_any(sizes, *item) {
                    false => Does::Add,
                    true if replace.contains(item) => Does::ReplaceYours,
                    true => Does::KeepYours,
                },
            }
        }));
        Report { lines, notes }
    }

    /// The things in the backup that `code` names, as [`Line::code`] has it.
    pub fn named(&self, code: &str) -> Vec<Item> {
        let items = self.items.keys().copied();
        items
            .filter(|item| item.code().eq_ignore_ascii_case(code))
            .collect()
    }
}

/// The title kinds an import has a use for. The others are system software and GameCube support.
fn wanted(title: u64) -> bool {
    title == HOME_TITLE
        || matches!(
            title >> 32,
            0x0001_0001 | 0x0001_0002 | 0x0001_0004 | 0x0001_0005 | 0x0001_0008
        )
}

/// How many contents the title metadata names.
fn contents(wad: &Wad) -> u16 {
    let count = wad.metadata.get(0x1DE..0x1E0);
    count.map_or(0, |count| u16::from_be_bytes([count[0], count[1]]))
}

/// The item as it is stored here. None when the backup has nothing of it.
fn read_item(flash: &mut Flash, item: Item) -> Result<Option<Mine>, String> {
    let paths: Vec<(String, flash::Item)> = flash
        .items()
        .iter()
        .filter(|(path, _)| item.has(path) && !passing(path))
        .map(|(path, file)| (path.clone(), *file))
        .collect();
    let mut files = Files::new();
    let mut name = None;
    for (path, file) in paths {
        let mut contents = None;
        if !file.directory {
            let mut bytes = flash
                .read(&path)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| format!("{path} is damaged"))?;
            let damaged = |_| format!("{path} is damaged");
            match item {
                Item::Settings => {
                    let Some(new) = alchemii_wii::sysconf_from_backup(&bytes).map_err(damaged)?
                    else {
                        return Err("the console was never set up".into());
                    };
                    bytes = new;
                }
                Item::Console => {
                    let old = bytes.as_slice().try_into();
                    let old = old.map_err(|_| format!("{path} is damaged"))?;
                    bytes = alchemii_wii::without_serial(old).map_err(damaged)?.into();
                }
                Item::Save(_) if path.ends_with("/data/banner.bin") => {
                    name = wii_name(&bytes).flatten();
                }
                _ => {}
            }
            contents = Some(bytes);
        }
        let attributes = Attributes {
            owner: file.owner,
            group: file.group,
            owner_access: file.access[0],
            group_access: file.access[1],
            other_access: file.access[2],
            flags: file.flags,
        };
        files.insert(path, (attributes, contents));
    }
    if files.values().all(|(_, contents)| contents.is_none()) {
        return Ok(None);
    }
    let group = match item {
        Item::Save(title) => flash.items().get(&data(title)).map(|file| file.group),
        _ => None,
    };
    let name = match item {
        Item::Save(HOME_TITLE) => "Wii Menu’s own data".into(),
        Item::Save(_) => name.map_or_else(|| "Save".into(), |name| format!("Save: {name}")),
        Item::Miis => "Miis".into(),
        Item::Settings => "Settings".into(),
        Item::Console => "Region and model".into(),
    };
    Ok(Some(Mine {
        name,
        group: group.unwrap_or_default(),
        files,
    }))
}

/// What the menu and the titles leave each other, which means nothing here.
fn passing(path: &str) -> bool {
    [
        format!("{MENU_DATA}/state.dat"),
        format!("{MENU_DATA}/cache.dat"),
    ]
    .contains(&path.to_owned())
}

/// The size of each file in a storage area. A directory has none.
type Sizes = BTreeMap<String, Option<usize>>;

fn sizes(records: &[Change]) -> Sizes {
    let size = |record: &Change| match record {
        Change::File { contents, .. } => Some(contents.len()),
        Change::SparseFile { length, .. } => Some(*length),
        _ => None,
    };
    records
        .iter()
        .filter(|record| is_console_file(record))
        .map(|record| (change_path(record).to_owned(), size(record)))
        .collect()
}

fn has_any(sizes: &Sizes, item: Item) -> bool {
    sizes
        .iter()
        .any(|(path, size)| size.is_some() && item.has(path))
}

/// The copies to keep of what gives way.
fn replaced(records: &[Change], give_way: &[Item]) -> Replaced {
    let mut replaced = Replaced::default();
    for item in give_way {
        for record in records {
            let path = change_path(record);
            let id = nand_id(path);
            match item {
                // The whole save, as its copy is put back whole.
                Item::Save(title) if id == Some(Id::Wii(*title)) => {
                    replaced
                        .saves
                        .entry(Id::Wii(*title))
                        .or_default()
                        .push(record.clone());
                }
                Item::Save(_) => {}
                Item::Miis if id == Some(Id::Miis) => {
                    replaced.saves.insert(Id::Miis, vec![record.clone()]);
                }
                _ if item.has(path) && !matches!(record, Change::Directory { .. }) => {
                    replaced.files.push(path.to_owned());
                }
                _ => {}
            }
        }
    }
    replaced
}

/// Whether the console's storage has room for all of it.
fn fits(sizes: Sizes) -> Result<(), String> {
    let mut storage = Storage::new();
    for (path, length) in sizes {
        let attributes = Attributes::default();
        let record = match length {
            Some(length) => Change::SparseFile {
                path,
                attributes,
                prefix: Vec::new(),
                length,
            },
            None => Change::Directory { path, attributes },
        };
        storage.import(record).map_err(|error| {
            format!("The Wii’s storage can’t hold this backup with what is there: {error}")
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
