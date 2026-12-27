use super::*;
use crate::desktop::{
    storage::{encode, record_parts},
    wii_menu::region_set,
};
use alchemii_disc::fake::{self, FAKE_KEYS, FakeContent, FakeFlash};
use alchemii_wii::{ConsoleSettings, Region, Value};
use std::path::PathBuf;

const MII_CHANNEL: u64 = 0x0001_0002_4841_4341;
const EMPTY: u64 = 0x0001_0002_4841_4141;
const BROKEN: u64 = 0x0001_0001_4641_4B45;
const GAME: u64 = 0x0001_0000_5246_4B45;
const SERIAL: &str = "987654321";
const CONSOLE_ID: [u8; 4] = [0x0b, 0xad, 0xca, 0xfe];

type Image = BTreeMap<String, Vec<u8>>;

/// A title as a console stores it, with one content of its own and one shared.
fn title(image: &mut Image, title: u64, version: u16, own: &[u8], shared: Option<&[u8]>) {
    let mut contents = vec![FakeContent {
        id: 1,
        shared: false,
        bytes: own,
    }];
    contents.extend(shared.map(|bytes| FakeContent {
        id: 2,
        shared: true,
        bytes,
    }));
    let package = fake::package(title, version, &contents, &[7; 0x80]);
    let wad = Wad::from_bytes(&package).unwrap();
    let name = format!("{:08x}/{:08x}", title >> 32, title as u32);
    let mut put = |path: String, bytes: &[u8]| image.insert(path, bytes.to_vec());
    put(format!("/title/{name}/content/title.tmd"), &wad.metadata);
    put(format!("/ticket/{name}.tik"), &wad.ticket);
    put(format!("/meta/{name}/title.met"), &wad.footer);
    put(format!("/title/{name}/content/00000001.app"), own);
    if let Some(bytes) = shared {
        // Another number than the import gives it.
        let mut map = b"00000005".to_vec();
        map.extend(wad.contents[1].sha1);
        put("/shared1/content.map".into(), &map);
        put("/shared1/00000005.app".into(), bytes);
    }
}

fn settings(region: Region) -> Vec<u8> {
    let (mut info, _) = region.settings(None);
    info.serial = SERIAL.into();
    alchemii_wii::setting_txt(&info).unwrap().into()
}

fn image() -> Image {
    let mut image = Image::new();
    title(&mut image, HOME_TITLE, 481, b"menu", Some(b"font"));
    title(&mut image, MII_CHANNEL, 6, b"mii", Some(b"font"));
    title(&mut image, BROKEN, 1, b"broken", None);
    title(&mut image, EMPTY, 2, b"gone", None);
    title(&mut image, 0x1_0000_0046, 9, b"ios", None);
    image.remove("/title/00010002/48414141/content/00000001.app");
    let mut put = |path: &str, bytes: &[u8]| image.insert(path.into(), bytes.to_vec());
    let mut banner = vec![0; 0xA0];
    banner[..4].copy_from_slice(b"WIBN");
    for (unit, letter) in banner[0x20..].chunks_mut(2).zip(b"Fake game") {
        unit[1] = *letter;
    }
    put(&format!("{}/banner.bin", data(GAME)), &banner);
    put(&format!("{}/sub/save", data(GAME)), &[3; 0x4001]);
    put(&format!("{MENU_DATA}/iplsave.bin"), b"order");
    put(&format!("{MENU_DATA}/state.dat"), b"state");
    put(CONSOLE, &settings(Region::Usa));
    put("/shared2/menu/FaceLib/RFL_DB.dat", b"faces");
    let mut config = alchemii_wii::sysconf(&ConsoleSettings {
        widescreen: false,
        ..ConsoleSettings::default()
    });
    let at = config.windows(8).position(|part| part == b"NET.WCFG");
    let at = at.unwrap() + 8;
    config[at..at + 4].copy_from_slice(b"pass");
    put(SYSCONF, &config);
    put("/shared2/wc24/nwc24msg.cfg", b"mail");
    put("/sys/uid.sys", b"");
    image
}

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let name = format!("alchemii-console-backup-{name}-{}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("keys.bin"), FAKE_KEYS).unwrap();
        Self(folder)
    }

    fn root(&self, name: &str) -> PathBuf {
        let root = self.0.join(name);
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn write(&self, image: &Image, spare: bool) -> FakeFlash {
        let files: Vec<(&str, &[u8])> = image.iter().map(|(p, b)| (&p[..], &b[..])).collect();
        let mut flash = FakeFlash::create(&self.0.join("nand.bin"), spare).unwrap();
        flash.superblock(7, 1, &[("/title/old", b"old")]).unwrap();
        flash.superblock(2, 2, &files).unwrap();
        flash
    }

    fn open(&self) -> Result<Backup, String> {
        Backup::open(&self.0.join("nand.bin"), Some(&self.0.join("keys.bin")))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn read(root: &Path, path: &str) -> Option<Vec<u8>> {
    Some(std::fs::read(root.join(encode(path))).ok()?.split_off(19))
}

fn put(root: &Path, order: u64, path: &str, bytes: &[u8]) {
    let parts = record_parts(order, Attributes::default(), Some(bytes.to_vec()), None);
    std::fs::write(root.join(encode(path)), parts.concat()).unwrap();
}

fn does(report: &Report, code: &str) -> Vec<Does> {
    let lines = report.lines.iter().filter(|line| line.code == code);
    lines.map(|line| line.does).collect()
}

/// No file below `folder` but the image and its keys has a secret of the console in it.
fn no_secrets(folder: &Path, report: &Report) {
    let secrets: [&[u8]; 5] = [
        &FAKE_KEYS[0x144..0x158],
        &FAKE_KEYS[0x158..0x168],
        &CONSOLE_ID,
        b"pass",
        SERIAL.as_bytes(),
    ];
    let check = |bytes: &[u8], what: &str| {
        for secret in secrets {
            let mut windows = bytes.windows(secret.len());
            assert!(!windows.any(|part| part == secret), "{what}");
        }
    };
    let said = format!("{report:?}");
    check(said.as_bytes(), "the report");
    assert!(!said.to_lowercase().contains("0badcafe"));
    let mut open = vec![folder.to_owned()];
    while let Some(folder) = open.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                open.push(path);
                continue;
            }
            let bytes = std::fs::read(&path).unwrap();
            check(&bytes, &path.display().to_string());
            // The settings are scrambled.
            if path.ends_with(encode(CONSOLE)) {
                let text = alchemii_wii::decode_setting_txt(bytes[19..].try_into().unwrap());
                assert!(text.unwrap().contains("SERNO=000000000\r\n"));
            }
        }
    }
}

/// Spec 03h section 7, test 2.
#[test]
fn a_backup_imports_once_and_never_over_the_players_own() {
    let folder = Folder::new("import");
    let image = image();
    let save = format!("{}/sub/save", data(GAME));
    for spare in [true, false] {
        let mut flash = folder.write(&image, spare);
        flash
            .damage_file("/title/00010001/46414b45/content/00000001.app")
            .unwrap();
        let root = folder.root(if spare { "spare" } else { "plain" });
        let backup = folder.open().unwrap();
        let none = BTreeSet::new();
        let preview = backup.preview(&root, &none).unwrap();
        assert!(read(&root, CONSOLE).is_none(), "a preview wrote something");
        let report = backup.import(&root, &none).unwrap();
        assert_eq!(preview.lines, report.lines);
        assert!(report.lines.iter().all(|line| line.does == Does::Add));
        assert_eq!(report.lines.len(), 7, "{report:?}");
        assert!(
            report
                .lines
                .iter()
                .any(|line| line.name == "Save: Fake game")
        );
        let notes = report.notes.join("\n");
        assert!(notes.contains("FAKE is damaged") && notes.contains("in the backup: HAAA"));

        for path in [
            "/title/00000001/00000002/content/00000001.app",
            "/title/00000001/00000002/content/title.tmd",
            "/title/00010002/48414341/content/00000001.app",
            "/ticket/00010002/48414341.tik",
            "/meta/00010002/48414341/title.met",
            "/title/00000001/00000002/data/iplsave.bin",
            "/shared2/menu/FaceLib/RFL_DB.dat",
            &save,
        ] {
            assert!(read(&root, path).as_ref() == image.get(path), "{path}");
        }
        assert_eq!(read(&root, "/shared1/00000000.app").unwrap(), b"font");
        for path in [
            "/title/00010001/46414b45/content/title.tmd",
            "/title/00010002/48414141/content/title.tmd",
            "/title/00000001/00000046/content/title.tmd",
            "/title/00000001/00000002/data/state.dat",
            "/shared2/wc24/nwc24msg.cfg",
            "/shared1/00000005.app",
        ] {
            assert!(read(&root, path).is_none(), "{path}");
        }
        let config = alchemii_wii::Sysconf::parse(&read(&root, SYSCONF).unwrap()).unwrap();
        assert_eq!(config.get("IPL.AR"), Some(&Value::Byte(0)));
        assert_eq!(config.get("NET.WCFG"), Some(&Value::Long(0)));
        // The save belongs to its title's number here.
        let owner = std::fs::read(root.join(encode(&save))).unwrap()[9..13].to_vec();
        let owners = read(&root, "/sys/uid.sys").unwrap();
        let game = owners.chunks(12).find(|r| r[..8] == GAME.to_be_bytes());
        assert_eq!(game.unwrap()[8..], owner);
        no_secrets(&root, &report);

        // Again, over a save the player went on with: everything is kept.
        put(&root, 900, &save, b"mine");
        let again = folder.open().unwrap().import(&root, &none).unwrap();
        assert_eq!(does(&again, "RFKE"), [Does::KeepYours]);
        assert_eq!(does(&again, "HACA"), [Does::KeepSame]);
        assert!(again.lines.iter().all(|line| line.does != Does::Add));
        assert_eq!(read(&root, &save).unwrap(), b"mine");

        // Replaced when the player says so, with a copy.
        let backup = folder.open().unwrap();
        let mut replace = BTreeSet::from([Item::Miis, Item::Settings]);
        replace.extend(backup.named("rfke"));
        assert!(replace.contains(&Item::Save(GAME)));
        put(&root, 901, "/shared2/menu/FaceLib/RFL_DB.dat", b"mine");
        let report = backup.import(&root, &replace).unwrap();
        assert_eq!(does(&report, "RFKE"), [Does::ReplaceYours]);
        assert!(read(&root, &save).as_ref() == image.get(&save));
        assert_eq!(
            read(&root, "/shared2/menu/FaceLib/RFL_DB.dat").unwrap(),
            b"faces"
        );
        let copies = std::fs::read_dir(root.join(".save-data-history")).unwrap();
        assert_eq!(copies.count(), 2);
        let aside = std::fs::read_dir(root.join("before-load")).unwrap();
        assert_eq!(aside.count(), 1);
        StorageArea::load(&root).unwrap();
    }
}

#[test]
fn the_newer_superblock_counts_until_it_is_damaged_and_wrong_keys_say_so() {
    let folder = Folder::new("superblock");
    let mut flash = folder.write(&image(), true);
    assert_eq!(folder.open().unwrap().titles.len(), 3);
    flash.damage_superblock(2).unwrap();
    assert!(folder.open().unwrap().titles.is_empty());
    let mut keys = FAKE_KEYS;
    keys[0x144] ^= 1;
    std::fs::write(folder.0.join("keys.bin"), keys).unwrap();
    let error = folder.open().err().unwrap();
    assert_eq!(error, "The keys do not belong to this backup.");
    keys[0x127] ^= 1;
    std::fs::write(folder.0.join("keys.bin"), keys).unwrap();
    let error = folder.open().err().unwrap();
    assert_eq!(error, "These are not the keys of a console backup.");
}

#[test]
fn a_console_that_was_never_set_up_gives_its_channels_but_no_menu() {
    let folder = Folder::new("factory");
    let mut factory = image();
    title(&mut factory, HOME_TITLE, 1, b"startup", None);
    folder.write(&factory, true);
    let root = folder.root("root");
    let report = folder.open().unwrap().import(&root, &BTreeSet::new());
    let report = report.unwrap();
    assert!(report.notes[0].starts_with("This backup is from a Wii that was never set up."));
    assert!(read(&root, "/title/00000001/00000002/content/title.tmd").is_none());
    assert!(read(&root, "/title/00010002/48414341/content/title.tmd").is_some());
}

#[test]
fn a_menu_of_another_region_changes_the_consoles() {
    let folder = Folder::new("region");
    folder.write(&image(), true);
    let root = folder.root("root");
    put(&root, 0, CONSOLE, &settings(Region::Eur));
    let report = folder.open().unwrap().import(&root, &BTreeSet::new());
    let report = report.unwrap();
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("set to Europe"))
    );
    assert_eq!(does(&report, "console"), [Does::KeepYours]);
    assert_eq!(region_set(&root), Some(Region::Usa));
}
