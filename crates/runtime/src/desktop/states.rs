//! Save-state files of a desktop session (spec 06e sections 3 and 5): numbered slots and the
//! resume state under `<storage root>/states/<game>/`.

use super::session::SessionMachine;
use crate::states::{self, GameIdentity, Header};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// Numbered slots shown in HOME (spec 06e section 4).
pub const SLOTS: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    Slot(u8),
    Resume,
}

pub struct Store {
    directory: PathBuf,
    game: GameIdentity,
    host: &'static str,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis() as u64)
}

/// Wraps a machine state in a slot file for `game`.
pub fn wrap(
    game: &GameIdentity,
    host: &str,
    field: u64,
    thumbnail: &[u8],
    state: &[u8],
) -> Result<Vec<u8>, String> {
    states::encode(
        &Header::new(game.clone(), host, now_ms(), field),
        thumbnail,
        state,
    )
}

/// Saves `machine` into a slot file at `path`, written under a temporary name and renamed.
pub fn save_file(
    path: &Path,
    game: &GameIdentity,
    host: &str,
    field: u64,
    thumbnail: &[u8],
    machine: &mut impl SessionMachine,
) -> Result<(), String> {
    let state = machine.save_state()?;
    super::trace_handoff(format_args!("state taken, {} bytes", state.len()));
    let bytes = wrap(game, host, field, thumbnail, &state)?;
    super::trace_handoff("state packed");
    write_atomic(path, &bytes)
}

/// Loads the slot file at `path` into `machine`. Errors leave the machine as it was unless
/// they come from the machine itself after it started restoring.
pub fn load_file(
    path: &Path,
    game: &GameIdentity,
    machine: &mut impl SessionMachine,
) -> Result<Header, String> {
    let bytes = fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let slot = states::decode(&bytes, game)?;
    machine.restore_state(slot.state, false)?;
    Ok(slot.header)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let describe = |error: std::io::Error| format!("{}: {error}", path.display());
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(describe)?;
    }
    let temporary = path.with_extension("partial");
    fs::write(&temporary, bytes).map_err(describe)?;
    fs::rename(&temporary, path).map_err(describe)
}

/// What the player reads when a resumed game wrote over something newer.
pub const NEWER_KEPT: &str =
    "There was a newer save than the one you left with. A copy of it is kept with your saves.";

/// What the player reads when the machine refused the resume state.
pub const STARTED_FRESH: &str = "Couldn't resume, so the game started fresh. Your place is kept.";

/// How many places stay beside the resume state.
const PLACES: usize = 2;

/// Why a game did not carry on where it was left.
#[derive(Debug)]
pub struct Refused {
    pub reason: String,
    /// The place is still there.
    pub kept: bool,
}

impl Store {
    pub fn new(root: &Path, game: GameIdentity, host: &'static str) -> Self {
        Self {
            directory: root.join("states").join(game.directory()),
            game,
            host,
        }
    }

    pub fn game(&self) -> &GameIdentity {
        &self.game
    }

    /// The directory of this game's states.
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn path(&self, which: Which) -> PathBuf {
        self.directory.join(match which {
            Which::Slot(slot) => format!("slot-{slot}.ppstate"),
            Which::Resume => "resume.ppstate".to_owned(),
        })
    }

    pub fn save(
        &self,
        which: Which,
        field: u64,
        thumbnail: &[u8],
        machine: &mut impl SessionMachine,
    ) -> Result<(), String> {
        save_file(
            &self.path(which),
            &self.game,
            self.host,
            field,
            thumbnail,
            machine,
        )
    }

    pub fn load(&self, which: Which, machine: &mut impl SessionMachine) -> Result<Header, String> {
        load_file(&self.path(which), &self.game, machine)
    }

    /// Creation times (Unix milliseconds) of slots 1–[`SLOTS`]; none for an empty or
    /// unreadable slot.
    pub fn list(&self) -> Vec<Option<u64>> {
        (1..=SLOTS)
            .map(|slot| {
                let (header, _) = states::peek(&self.path(Which::Slot(slot))).ok()?;
                (header.game == self.game).then_some(header.created)
            })
            .collect()
    }

    /// Carries on from the resume state. The file is renamed to `resume.loading` before it is
    /// loaded and deleted after, so a state that crashes the game is gone by the next launch
    /// (spec 06e section 5). One the machine refuses becomes a kept place. None without a resume
    /// state.
    pub fn resume(&self, machine: &mut impl SessionMachine) -> Option<Result<(), Refused>> {
        let path = self.path(Which::Resume);
        if !path.exists() {
            return None;
        }
        let loading = path.with_extension("loading");
        let result = fs::rename(&path, &loading)
            .map_err(|error| Refused {
                reason: format!("{}: {error}", path.display()),
                kept: true,
            })
            .and_then(|()| {
                self.carry_on(&loading, machine).map_err(|refused| Refused {
                    kept: refused.kept && self.keep(&loading).is_ok(),
                    ..refused
                })
            });
        let _ = fs::remove_file(&loading);
        Some(result)
    }

    /// Carries on from the newest kept place, which stays. The resume state becomes one too.
    /// None without a kept place.
    pub fn resume_kept(&self, machine: &mut impl SessionMachine) -> Option<Result<(), Refused>> {
        let place = self.places().pop()?.1;
        let resume = self.path(Which::Resume);
        let result = self.carry_on(&place, machine);
        // Refused or not, the game writes a new resume state when the player leaves. The place may
        // run by now, so a failure here can't stop it.
        if resume.exists()
            && let Err(error) = self.keep(&resume)
        {
            eprintln!("resume state: not kept: {error}");
        }
        Some(result)
    }

    fn carry_on(&self, path: &Path, machine: &mut impl SessionMachine) -> Result<(), Refused> {
        let refused = |kept| move |reason| Refused { reason, kept };
        let bytes = fs::read(path)
            .map_err(|error| format!("{}: {error}", path.display()))
            .map_err(refused(true))?;
        super::trace_handoff("resume state read");
        let slot = states::decode(&bytes, &self.game).map_err(refused(false))?;
        machine
            .restore_state(slot.state, true)
            .map_err(refused(true))?;
        super::trace_handoff("resume state loaded");
        Ok(())
    }

    /// The newest place kept for this game, if a build of it can load it.
    pub fn has_kept_place(&self) -> bool {
        self.places().last().is_some_and(|(_, path)| {
            states::peek(path)
                .is_ok_and(|(header, _)| header.game.directory() == self.game.directory())
        })
    }

    /// The kept places of this game with the time each was kept, oldest first.
    pub fn places(&self) -> Vec<(u64, PathBuf)> {
        let mut places: Vec<_> = fs::read_dir(&self.directory)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let time = name.strip_prefix("kept-")?.strip_suffix(".ppstate")?;
                Some((time.parse().ok()?, entry.path()))
            })
            .collect();
        places.sort_unstable();
        places
    }

    /// Moves a resume state to a name that nothing writes over. Only the newest places stay, but
    /// those of the format before version 8 are never removed: they were kept because no build
    /// could load them safely yet.
    fn keep(&self, from: &Path) -> Result<(), String> {
        let places = self.places();
        let time = now_ms().max(places.last().map_or(0, |(time, _)| time + 1));
        let path = self.directory.join(format!("kept-{time}.ppstate"));
        fs::rename(from, &path).map_err(|error| format!("{}: {error}", path.display()))?;
        let compact = places
            .iter()
            .filter(|(_, path)| states::peek(path).is_ok_and(|(_, version)| version >= 8));
        let old: Vec<_> = compact.rev().skip(PLACES - 1).collect();
        for (_, path) in old {
            fs::remove_file(path).map_err(|error| format!("{}: {error}", path.display()))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::{
        cards::Cards,
        storage::{StorageArea, persist},
    };
    use crate::{Config, HardwareConfig, Machine, NullBus, Profile, hw, snapshot};
    use alchemii_card::{Slot, directory, edit_save, flash_identifier, format};
    use alchemii_wii::storage::{Attributes, Change};

    const MIIS: &str = "/shared2/menu/FaceLib/RFL_DB.dat";
    const OWN: &str = "/title/00010000/00000000/data/save.bin";
    const OTHER: &str = "/title/00010000/4f544852/data/save.bin";

    struct Files(Vec<Change>);
    impl hw::Host for Files {
        fn wii_storage(&mut self) -> Vec<Change> {
            std::mem::take(&mut self.0)
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("alchemii-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        root
    }

    /// A Wii game started on what the storage area holds now.
    struct Session {
        area: Option<StorageArea>,
        machine: Machine,
    }

    impl Session {
        fn start(root: &Path) -> Self {
            let (area, records) = StorageArea::load(root).unwrap();
            let mut machine = Machine::new(Config::new(Profile::Wii), NullBus);
            machine.attach_gamecube(HardwareConfig::default(), vec![], None, Files(records));
            machine
                .initialize_wii_services(
                    alchemii_wii::services::DiscInfo::extracted([0; 32], 0, 58),
                    &Default::default(),
                    &Default::default(),
                )
                .unwrap();
            Self {
                area: Some(area),
                machine,
            }
        }

        fn storage(&mut self) -> &mut alchemii_wii::storage::Storage {
            self.machine.hardware.as_mut().unwrap().storage()
        }

        /// Writes over the start of a file, which it makes first when there is none.
        fn write(&mut self, path: &str, bytes: &[u8]) {
            let storage = self.storage();
            if storage.file_size(path).is_none() {
                storage
                    .import(Change::File {
                        path: path.into(),
                        attributes: Attributes::default(),
                        contents: vec![],
                    })
                    .unwrap();
            }
            let file = storage.open(path, true, true).unwrap();
            storage.write(file, bytes).unwrap();
            storage.close(file).unwrap();
            self.persist();
        }

        fn sees(&mut self, path: &str) -> Option<Vec<u8>> {
            Some(self.storage().file_contents(path)?.into_owned())
        }

        fn persist(&mut self) {
            persist(&mut self.area, &mut self.machine, true).unwrap();
        }
    }

    fn sees(root: &Path, path: &str) -> Option<Vec<u8>> {
        Session::start(root).sees(path)
    }

    /// What the copies of newer files end with.
    fn copies(root: &Path) -> Vec<Vec<u8>> {
        fs::read_dir(root.join("before-load"))
            .into_iter()
            .flatten()
            .map(|entry| fs::read(entry.unwrap().path()).unwrap()[19..].to_vec())
            .collect()
    }

    /// Both formats of the state of `session`, each as the resume state and slot 1 of a store.
    fn leave(root: &Path, session: &mut Session) -> [Store; 2] {
        session.persist();
        let old = snapshot::version_7(&mut session.machine);
        let new = session.machine.save_state().unwrap();
        [("RSPE01", new), ("RSPE02", old)].map(|(code, state)| {
            let store = Store::new(root, GameIdentity::new(code, 0, 0, &[1; 32]), "native");
            let bytes = wrap(store.game(), "native", 1, &[], &state).unwrap();
            for which in [Which::Resume, Which::Slot(1)] {
                write_atomic(&store.path(which), &bytes).unwrap();
            }
            store
        })
    }

    /// A storage area with two Miis, and a game that was played on it and left.
    fn played(name: &str) -> (PathBuf, [Store; 2]) {
        let root = scratch(name);
        let mut session = Session::start(&root);
        session.write(MIIS, b"mii-1 mii-2 -----");
        session.write(OWN, b"level 1");
        let stores = leave(&root, &mut session);
        (root, stores)
    }

    #[test]
    fn a_mii_made_after_leaving_a_game_is_there_when_it_resumes() {
        let (root, stores) = played("miis");
        // Another evening: a Mii, another game's save, and that game's channel is gone again.
        let mut channel = Session::start(&root);
        channel.write(MIIS, b"mii-1 mii-2 mii-3");
        channel.write(OTHER, b"other");
        for store in stores {
            let mut game = Session::start(&root);
            store.resume(&mut game.machine).unwrap().unwrap();
            assert!(store.resume(&mut game.machine).is_none(), "taken once");
            assert_eq!(game.sees(MIIS).unwrap(), b"mii-1 mii-2 mii-3");
            assert_eq!(game.sees(OTHER).unwrap(), b"other");
            assert_eq!(game.sees(OWN).unwrap(), b"level 1");
            // It writes to the first Mii only.
            game.write(MIIS, b"mii-X");
            game.write(OWN, b"level 2");
            assert_eq!(sees(&root, MIIS).unwrap(), b"mii-X mii-2 mii-3");
            assert_eq!(sees(&root, OWN).unwrap(), b"level 2");
            assert_eq!(sees(&root, OTHER).unwrap(), b"other");
            // What was newer than the game's memory has a copy, once.
            assert_eq!(copies(&root), [b"mii-1 mii-2 mii-3"]);
            game.write(MIIS, b"mii-1");
            assert_eq!(copies(&root).len(), 1);
            fs::remove_dir_all(root.join("before-load")).unwrap();
            game.write(OWN, b"level 1");
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_file_newer_than_the_games_memory_stays_so_over_another_leave() {
        let (root, [store, _]) = played("twice");
        Session::start(&root).write(MIIS, b"mii-1 mii-2 mii-3");
        let mut game = Session::start(&root);
        store.resume(&mut game.machine).unwrap().unwrap();
        let [store, _] = leave(&root, &mut game);
        let mut game = Session::start(&root);
        store.resume(&mut game.machine).unwrap().unwrap();
        game.write(MIIS, b"mii-1 mii-2 -----");
        assert_eq!(copies(&root), [b"mii-1 mii-2 mii-3"]);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_slot_takes_back_the_games_own_save_and_nothing_else() {
        let (root, stores) = played("slot");
        for store in stores {
            let mut game = Session::start(&root);
            game.write(OWN, b"level 9");
            game.write(OTHER, b"other");
            game.write(MIIS, b"mii-1 mii-2 mii-3");
            store.load(Which::Slot(1), &mut game.machine).unwrap();
            assert_eq!(game.sees(OWN).unwrap(), b"level 1");
            assert_eq!(game.sees(OTHER).unwrap(), b"other");
            assert_eq!(game.sees(MIIS).unwrap(), b"mii-1 mii-2 mii-3");
            // The host has the newer save until the game writes, and then a copy.
            assert_eq!(sees(&root, OWN).unwrap(), b"level 9");
            game.write(OWN, b"level 2");
            assert_eq!(sees(&root, OWN).unwrap(), b"level 2");
            assert_eq!(copies(&root), [b"level 9"]);
            fs::remove_dir_all(root.join("before-load")).unwrap();
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_save_the_game_had_not_closed_in_a_slot_is_stored_when_it_does() {
        let root = scratch("unclosed");
        let mut game = Session::start(&root);
        game.write(OWN, b"level 1");
        let file = game.storage().open(OWN, true, true).unwrap();
        game.storage().write(file, b"level 2").unwrap();
        let store = Store::new(&root, GameIdentity::new("RSPE01", 0, 0, &[1; 32]), "native");
        store
            .save(Which::Slot(1), 1, &[], &mut game.machine)
            .unwrap();
        game.storage().close(file).unwrap();
        game.write(OWN, b"level 9");
        store.load(Which::Slot(1), &mut game.machine).unwrap();
        assert_eq!(sees(&root, OWN).unwrap(), b"level 9");
        game.storage().close(file).unwrap();
        game.persist();
        assert_eq!(sees(&root, OWN).unwrap(), b"level 2");
        assert_eq!(copies(&root), [b"level 9"]);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn open_files_carry_on_or_the_place_is_kept() {
        let root = scratch("open");
        let mut session = Session::start(&root);
        session.write(MIIS, b"mii-1 mii-2");
        let storage = session.storage();
        let file = storage.open(MIIS, true, true).unwrap();
        storage.read(file, 6).unwrap();
        // Written and not closed: it is stored with the leave.
        storage.write(file, b"mii-7").unwrap();
        let stores = leave(&root, &mut session);
        assert_eq!(sees(&root, MIIS).unwrap(), b"mii-1 mii-7");
        for store in &stores {
            let state = fs::read(store.path(Which::Resume)).unwrap();
            let mut game = Session::start(&root);
            store.resume(&mut game.machine).unwrap().unwrap();
            assert_eq!(game.storage().position(file).unwrap(), (11, 11));
            // Longer now: at the end the game carries on at the end.
            Session::start(&root).write(MIIS, b"mii-1 mii-7 mii-8");
            write_atomic(&store.path(Which::Resume), &state).unwrap();
            let mut game = Session::start(&root);
            store.resume(&mut game.machine).unwrap().unwrap();
            assert_eq!(game.storage().position(file).unwrap(), (17, 17));
            // Gone: the game can't carry on, and its place stays.
            let mut other = Session::start(&root);
            other.storage().delete(MIIS).unwrap();
            other.persist();
            write_atomic(&store.path(Which::Resume), &state).unwrap();
            let mut game = Session::start(&root);
            let refused = store.resume(&mut game.machine).unwrap().unwrap_err();
            assert!(refused.kept && refused.reason.contains(MIIS), "{refused:?}");
            assert!(store.has_kept_place());
            assert!(store.resume(&mut game.machine).is_none());
            // Back again: the kept place loads, and stays.
            Session::start(&root).write(MIIS, b"mii-1 mii-7");
            let mut game = Session::start(&root);
            store.resume_kept(&mut game.machine).unwrap().unwrap();
            assert_eq!(store.places().len(), 1);
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_changed_file_in_the_middle_of_a_read_keeps_the_place() {
        let root = scratch("middle");
        let mut session = Session::start(&root);
        session.write(MIIS, b"mii-1 mii-2");
        let file = session.storage().open(MIIS, true, false).unwrap();
        session.storage().read(file, 6).unwrap();
        let stores = leave(&root, &mut session);
        Session::start(&root).write(MIIS, b"mii-X");
        for store in stores {
            let mut game = Session::start(&root);
            assert!(store.resume(&mut game.machine).unwrap().unwrap_err().kept);
            // Asking for that place again doesn't cost the one the player left since.
            write_atomic(&store.path(Which::Resume), b"since").unwrap();
            assert!(store.resume_kept(&mut game.machine).unwrap().is_err());
            assert!(!store.path(Which::Resume).exists());
            assert_eq!(store.places().len(), 2);
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn only_the_newest_places_stay_and_old_formats_always_do() {
        let (root, [new, old]) = played("places");
        let [new_state, old_state] = [&new, &old].map(|store| {
            let bytes = fs::read(store.path(Which::Resume)).unwrap();
            states::decode(&bytes, store.game()).unwrap().state.to_vec()
        });
        for state in [&old_state, &new_state, &old_state, &new_state, &new_state] {
            let bytes = wrap(new.game(), "native", 1, &[], state).unwrap();
            write_atomic(&new.path(Which::Resume), &bytes).unwrap();
            new.keep(&new.path(Which::Resume)).unwrap();
        }
        let versions: Vec<u8> = new
            .places()
            .iter()
            .map(|(_, path)| states::peek(path).unwrap().1)
            .collect();
        assert_eq!(versions, [7, 7, 8, 8]);
        // Loading a kept place keeps the resume state as one.
        let bytes = wrap(new.game(), "native", 1, &[], &new_state).unwrap();
        write_atomic(&new.path(Which::Resume), &bytes).unwrap();
        let mut game = Session::start(&root);
        new.resume_kept(&mut game.machine).unwrap().unwrap();
        assert!(!new.path(Which::Resume).exists());
        assert_eq!(new.places().len(), 4);
        // The place is loaded even where the resume state can't be moved.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |mode| {
                fs::set_permissions(&new.directory, fs::Permissions::from_mode(mode)).unwrap();
            };
            write_atomic(&new.path(Which::Resume), &bytes).unwrap();
            mode(0o555);
            let loaded = new.resume_kept(&mut Session::start(&root).machine);
            mode(0o755);
            loaded.unwrap().unwrap();
            assert!(new.path(Which::Resume).exists());
            assert_eq!(new.places().len(), 4);
        }
        // A file that is no state is gone, not kept.
        write_atomic(&new.path(Which::Resume), b"damaged").unwrap();
        assert!(!new.resume(&mut game.machine).unwrap().unwrap_err().kept);
        assert_eq!(new.places().len(), 4);
        assert_eq!(new.list().iter().flatten().count(), 1);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_card_save_of_another_game_survives_a_resume() {
        let save = |card: &[u8], code: &[u8; 6], fill: u8| {
            let mut name = [0; 32];
            name[..4].copy_from_slice(b"save");
            let mut header = [0xff; 64];
            header[..6].copy_from_slice(code);
            header[8..40].copy_from_slice(&name);
            header[0x38..0x3a].copy_from_slice(&1_u16.to_be_bytes());
            edit_save(card, *code, name, Some((&header, &[fill; 8192]))).unwrap()
        };
        let saves = |card: &[u8]| -> Vec<u8> {
            let mut saves: Vec<u8> = directory(card)
                .unwrap()
                .iter()
                .map(|save| save.read(0, 1).unwrap()[0])
                .collect();
            saves.sort_unstable();
            saves
        };
        let console = |card: &[u8]| {
            let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
            machine.attach_gamecube(HardwareConfig::default(), vec![], None, hw::SilentHost);
            machine.insert_memory_card(Slot::A, card.to_vec()).unwrap();
            machine
        };
        let root = scratch("cards");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("card.raw");
        let args = crate::desktop::Arguments {
            card_paths: [Some(file.clone()), None],
            ..Default::default()
        };
        let guest = save(
            &format(&flash_identifier(Slot::A, 4), 4).unwrap(),
            b"GAME01",
            1,
        );
        let game = GameIdentity::new("GALE01", 0, 2, &[1; 32]);
        for old in [false, true] {
            let mut played = console(&guest);
            let state = if old {
                snapshot::version_7(&mut played)
            } else {
                played.save_state().unwrap()
            };
            let store = Store::new(&root, game.clone(), "native");
            let bytes = wrap(&game, "native", 1, &[], &state).unwrap();
            write_atomic(&store.path(Which::Resume), &bytes).unwrap();
            // Another game saves, then this one resumes with the card as it remembers it.
            fs::write(&file, save(&guest, b"OTHER1", 5)).unwrap();
            let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
            machine.attach_gamecube(HardwareConfig::default(), vec![], None, hw::SilentHost);
            let mut cards = Cards::new(&args, None);
            cards.attach(&mut machine, None::<&mut Machine>).unwrap();
            store.resume(&mut machine).unwrap().unwrap();
            cards.loaded_state(&mut machine).unwrap();
            assert!(machine.card_image(0).unwrap() == guest);
            let now = save(&guest, b"GAME01", 2);
            machine.insert_memory_card(Slot::A, now).unwrap();
            cards.written_for_test();
            cards.persist(&mut machine, true).unwrap();
            assert_eq!(saves(&fs::read(&file).unwrap()), [2, 5]);
            assert!(!root.join("card.raw.before-load").exists());
        }
        fs::remove_dir_all(&root).unwrap();
    }
}
