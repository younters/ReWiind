//! The frozen interface (spec 01b section 3).

use super::*;
use std::collections::BTreeMap;
use std::mem::offset_of;

const FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/game_interface.txt");
const HEADER: &str =
    "# The frozen interface between the app and game libraries (spec 01b section 3). Checked and
# written by the test `the_interface_is_frozen`: see there before you change anything here.
";

/// `Some` lines of the interface file: what each names, and what it must stay.
type Lines = BTreeMap<String, String>;

fn current() -> Lines {
    let mut lines = Lines::new();
    for (name, value) in values() {
        assert!(
            lines
                .insert(format!("value {name}"), value.to_string())
                .is_none(),
            "two values named {name}"
        );
    }
    for import in imports() {
        let line = format!("function {}", import.name);
        assert!(lines.insert(line, import.signature()).is_none());
    }
    macro_rules! structure {
        ($type:ty, $name:literal: $($field:ident)+) => {
            lines.insert(
                concat!("structure ", $name).into(),
                [$(format!("{}@{}", stringify!($field), offset_of!($type, $field)),)+
                    format!("size {}", size_of::<$type>())].join(" "),
            );
        };
    }
    structure!(Items<u8>, "Items": data count);
    structure!(Value, "Value": name value);
    structure!(ImportSlot, "ImportSlot": name slot);
    structure!(RelocationRecord, "RelocationRecord": offset kind target_module target_section addend);
    structure!(SectionRecord, "SectionRecord": module section address has_address unresolved
        has_unresolved original entries relocations);
    structure!(GameDescriptor, "GameDescriptor": magic interface size values imports identifier
        disc_number revision dol_hash profile pvr core_hz bus_hz cycles_per_instruction pal
        shards boundary sections tiers);
    lines
}

fn parse(text: &str) -> (u32, Lines) {
    let mut version = 0;
    let mut lines = Lines::new();
    for line in text.lines().filter(|line| !line.starts_with('#')) {
        let (kind, rest) = line.split_once(' ').unwrap();
        if kind == "version" {
            version = rest.parse().unwrap();
            continue;
        }
        let (name, what) = rest.split_once(' ').unwrap();
        lines.insert(format!("{kind} {name}"), what.into());
    }
    (version, lines)
}

/// Lines of `frozen` that `now` changed or lost.
fn broken(frozen: &Lines, now: &Lines) -> Vec<String> {
    frozen
        .iter()
        .filter(|(name, what)| now.get(*name) != Some(what))
        .map(|(name, what)| match now.get(name) {
            Some(now) => format!("{name}: was {what}, now {now}"),
            None => format!("{name}: gone"),
        })
        .collect()
}

/// Games the owner has built rely on every line of `game_interface.txt`. If this fails:
/// - a line changed or went: undo that (add new fields after the ones emitted code reads,
///   and new functions beside the old ones), or raise `INTERFACE_VERSION`, which makes every
///   built game need a rebuild;
/// - only new lines are missing, or the version went up: run this test with
///   `ALCHEMII_BLESS=1` and commit the file.
#[test]
fn the_interface_is_frozen() {
    let (version, frozen) = parse(&std::fs::read_to_string(FILE).unwrap_or_default());
    let now = current();
    let broken = broken(&frozen, &now);
    assert!(
        broken.is_empty() || version < crate::INTERFACE_VERSION,
        "games built for interface {version} would break; keep these or raise INTERFACE_VERSION:\n{}",
        broken.join("\n")
    );
    assert!(version <= crate::INTERFACE_VERSION, "the version went down");
    if std::env::var_os("ALCHEMII_BLESS").is_some() {
        let mut text = format!("{HEADER}version {}\n", crate::INTERFACE_VERSION);
        for (name, what) in &now {
            text.push_str(&format!("{name} {what}\n"));
        }
        std::fs::write(FILE, text).unwrap();
        return;
    }
    assert!(
        version == crate::INTERFACE_VERSION && frozen == now,
        "game_interface.txt is out of date: run this test with ALCHEMII_BLESS=1 and commit it"
    );
}

#[test]
fn a_changed_or_lost_line_breaks_and_a_new_one_does_not() {
    let lines = |text: &str| parse(text).1;
    let frozen = lines("version 1\nvalue a 1\nfunction f i32 (ptr)");
    assert!(
        broken(
            &frozen,
            &lines("value a 1\nvalue b 2\nfunction f i32 (ptr)")
        )
        .is_empty()
    );
    assert_eq!(
        broken(&frozen, &lines("value a 2\nfunction f i32 (ptr)")).len(),
        1
    );
    assert_eq!(
        broken(&frozen, &lines("value a 1\nfunction f i32 (ptr, i32)")).len(),
        1
    );
    assert_eq!(broken(&frozen, &lines("value a 1")).len(), 1);
}

/// Everything emitted code reads leads the machine, so fields after `play_state` may change.
#[test]
fn emitted_offsets_lead_the_machine() {
    let end = (offset_of!(Machine, play_state) + size_of::<region_abi::PlayState>()) as u32;
    let play = region_abi::play_layout();
    for offset in [
        region_abi::layout().library_options,
        region_abi::paired_batch_count_offset(false),
        play.reset_cd,
        play.gather_bytes,
    ] {
        assert!(offset < end);
    }
    assert!(end as usize <= offset_of!(Machine, config));
}

#[cfg(all(unix, feature = "desktop"))]
mod load {
    use super::super::host::connect;
    use super::*;

    struct Fixture {
        interface: u32,
        value: (&'static std::ffi::CStr, u32),
        import: &'static std::ffi::CStr,
        profile: u32,
    }

    impl Default for Fixture {
        fn default() -> Self {
            Self {
                interface: PLAY_INTERFACE_VERSION,
                value: (c"gpr", region_abi::layout().gpr),
                import: c"pprt_can_link",
                profile: 0,
            }
        }
    }

    impl Fixture {
        /// Connects a descriptor like this; the address its import slot received.
        fn connect(self) -> Result<*const (), Refused> {
            let mut slot = std::ptr::null();
            let value = Value {
                name: self.value.0.as_ptr(),
                value: self.value.1,
            };
            let import = ImportSlot {
                name: self.import.as_ptr(),
                slot: &raw mut slot,
            };
            fn none<T>() -> Items<T> {
                Items {
                    data: std::ptr::null(),
                    count: 0,
                }
            }
            let game = GameDescriptor {
                magic: MAGIC,
                interface: self.interface,
                size: size_of::<GameDescriptor>() as u32,
                values: Items {
                    data: &raw const value,
                    count: 1,
                },
                imports: Items {
                    data: &raw const import,
                    count: 1,
                },
                identifier: none(),
                disc_number: 0,
                revision: 0,
                dol_hash: [0; 32],
                profile: self.profile,
                pvr: 0,
                core_hz: 0,
                bus_hz: 0,
                cycles_per_instruction: 1,
                pal: 0,
                shards: none(),
                boundary: none(),
                sections: none(),
                tiers: none(),
            };
            // SAFETY: The descriptor and all it names outlive the call.
            unsafe { connect(&raw const game) }.map(|()| slot)
        }
    }

    #[test]
    fn a_library_is_checked_before_it_runs() {
        assert_eq!(
            Fixture::default().connect(),
            Ok(region_abi::pprt_can_link as *const ())
        );
        let refused = |fixture: Fixture| fixture.connect().unwrap_err();
        let version = |interface| Fixture {
            interface,
            ..Fixture::default()
        };
        assert_eq!(refused(version(PLAY_INTERFACE_VERSION - 1)), Refused::Older);
        assert_eq!(refused(version(PLAY_INTERFACE_VERSION + 1)), Refused::Newer);
        let value = |value| Fixture {
            value,
            ..Fixture::default()
        };
        assert_eq!(refused(value((c"gpr", 12345))), Refused::Older);
        assert_eq!(
            refused(value((c"a field of the future", 1))),
            Refused::Newer
        );
        assert_eq!(
            refused(Fixture {
                import: c"pprt_of_the_future",
                ..Fixture::default()
            }),
            Refused::Newer
        );
    }

    #[test]
    fn a_library_that_reads_a_view_needs_one() {
        let fixture = |profile| Fixture {
            value: (c"play.load_view", region_abi::play_layout().load_view),
            profile,
            ..Fixture::default()
        };
        assert!(fixture(1).connect().is_ok());
        crate::guest_ram::tests::REFUSE.set(true);
        assert_eq!(fixture(1).connect(), Err(Refused::NoRoom));
        // A GameCube library names the value too, and does not use it.
        assert!(fixture(0).connect().is_ok());
        crate::guest_ram::tests::REFUSE.set(false);
    }

    #[test]
    fn statuses_name_their_refusals() {
        for refused in [Refused::Older, Refused::Newer, Refused::NoRoom] {
            assert_eq!(Refused::from_status(refused.status().into()), Some(refused));
        }
        assert_eq!(Refused::from_status(1), None);
        // The technical reason is for the log only.
        let broken = Refused::Broken("dlopen(x): no such file".into());
        let player = "This game's files are damaged. Build it again.";
        assert_eq!(broken.to_string(), player);
        let read = Refused::from_status(broken.status().into()).unwrap();
        assert_eq!(read.to_string(), player);
    }
}
