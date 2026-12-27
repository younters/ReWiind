//! Game libraries (spec 01b): the interface between the installed app, which holds this
//! runtime, and a shared library that holds one game's translated code.
//!
//! What crosses the boundary is `GameDescriptor` and the `pprt_*` functions (`imports`), both
//! frozen under `INTERFACE_VERSION`: `game_interface.txt` lists them, and the test below
//! fails when the code no longer matches it.

use crate::region_abi::{self, Layout, PlayLayout, PlayUnwind};
use crate::{Machine, PLAY_INTERFACE_VERSION, RegionFn};
use std::ffi::c_char;

/// The symbol a game library exports: a constant `GameDescriptor`.
pub const SYMBOL: &str = "alchemii_game";
pub const MAGIC: [u8; 8] = *b"PPGAME\0\x01";

/// `count` items at `data`. The app reads it only while the count is not zero.
#[repr(C)]
pub struct Items<T> {
    pub data: *const T,
    pub count: u64,
}

/// A layout offset or constant the code was emitted with.
#[repr(C)]
pub struct Value {
    pub name: *const c_char,
    pub value: u32,
}

/// A runtime function the library calls, and where the app stores its address.
#[repr(C)]
pub struct ImportSlot {
    pub name: *const c_char,
    pub slot: *mut *const (),
}

/// `Relocation` across the boundary.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RelocationRecord {
    pub offset: u32,
    pub kind: u32,
    pub target_module: u32,
    pub target_section: u32,
    pub addend: u32,
}

/// `Region` across the boundary. The `has_` fields are 1 when the value before them is set.
#[repr(C)]
pub struct SectionRecord {
    pub module: u32,
    pub section: u32,
    pub address: u32,
    pub has_address: u32,
    pub unresolved: u32,
    pub has_unresolved: u32,
    pub original: Items<u8>,
    pub entries: Items<u8>,
    pub relocations: Items<RelocationRecord>,
}

/// Everything a game library holds.
#[repr(C)]
pub struct GameDescriptor {
    pub magic: [u8; 8],
    /// `PLAY_INTERFACE_VERSION` of the app that built it.
    pub interface: u32,
    /// Bytes of this structure, so that fields can be added at its end.
    pub size: u32,
    pub values: Items<Value>,
    pub imports: Items<ImportSlot>,
    pub identifier: Items<u8>,
    pub disc_number: u32,
    pub revision: u32,
    pub dol_hash: [u8; 32],
    /// 0 GameCube, 1 Wii.
    pub profile: u32,
    pub pvr: u32,
    pub core_hz: u32,
    pub bus_hz: u32,
    pub cycles_per_instruction: u32,
    pub pal: u32,
    /// The region functions of each shard, in dispatch order.
    pub shards: Items<Items<RegionFn>>,
    pub boundary: Items<u8>,
    pub sections: Items<SectionRecord>,
    /// The code-size tier policy (spec 05c), empty for an untiered build.
    pub tiers: Items<u8>,
}

/// A runtime function game code calls: its symbol, its LLVM signature and its address.
pub struct Import {
    pub name: String,
    /// The result type.
    pub result: &'static str,
    pub arguments: Vec<&'static str>,
    pub address: *const (),
}

impl Import {
    pub fn signature(&self) -> String {
        format!("{} ({})", self.result, self.arguments.join(", "))
    }
}

/// How a type of a `pprt_*` signature crosses the C interface.
trait Abi {
    const TYPE: &'static str;
}

macro_rules! abi {
    ($($type:ty = $name:literal;)+) => { $(impl Abi for $type { const TYPE: &'static str = $name; })+ };
}

abi! {
    () = "void";
    u32 = "i32";
    i32 = "i32";
    u64 = "i64";
    RegionFn = "ptr";
}

impl<T> Abi for &T {
    const TYPE: &'static str = "ptr";
}

impl<T> Abi for &mut T {
    const TYPE: &'static str = "ptr";
}

macro_rules! imports {
    ($($name:ident($($argument:ty),*) -> $result:ty;)+) => {
        fn listed() -> Vec<Import> {
            vec![$({
                // The coercion checks the listed signature against the function.
                let function: extern "C" fn($($argument),*) -> $result = region_abi::$name;
                Import {
                    name: stringify!($name).into(),
                    result: <$result as Abi>::TYPE,
                    arguments: vec![$(<$argument as Abi>::TYPE),*],
                    address: function as *const (),
                }
            },)+]
        }
    };
}

type Addresses<'a> = &'a [u32; region_abi::IDLE_POLLS];
type Widths<'a> = &'a [u8; region_abi::IDLE_POLLS];

imports! {
    pprt_verify_region_entry(&mut Machine, u32, u32, u32, u32) -> u32;
    pprt_boundary_step(&mut Machine, u64) -> ();
    pprt_try_library_entry(&mut Machine, u64) -> u32;
    pprt_region_abort(&mut Machine, u64, u32, u32, u32, u32, u32) -> u32;
    pprt_region_exit_branch(&mut Machine, u64, u32, u32, u32, u32, u32, u64) -> u32;
    pprt_region_device_tail(&mut Machine, u64, u32, u32, u32, u32) -> ();
    pprt_region_service_return(&mut Machine, u64) -> ();
    pprt_region_service_loop(&mut Machine, u64, u32, u32, u32) -> u32;
    pprt_call_direct(&mut Machine, u64, u32, u32, u32, u32, u32, u64) -> u64;
    pprt_call_direct_forward(&mut Machine, u64, u32, u32, u32, u32, u32, u64) -> u64;
    pprt_call_direct_backward(&mut Machine, u64, u32, u32, u32, u32, u32, u64) -> u64;
    pprt_call_local(&mut Machine, u64, u32, u32, u32, u32, u64, u32, u32, RegionFn) -> u64;
    pprt_dispatch_next_id(&mut Machine, u32) -> u32;
    pprt_can_link(&mut Machine, u32, u32) -> u32;
    pprt_slow_instruction(&mut Machine, u64, u32) -> u32;
    pprt_refresh_limits(&mut Machine, u64) -> ();
    pprt_load_slow(&mut Machine, u32, u32, u64, &mut u64) -> u32;
    pprt_store_slow(&mut Machine, u32, u64, u64, u32, u32) -> u32;
    pprt_store_hooks(&mut Machine, u32, u32, u32) -> ();
    pprt_load_multiple(&mut Machine, u32, u32) -> u32;
    pprt_store_multiple(&mut Machine, u32, u32) -> u32;
    pprt_psq_load(&mut Machine, u32, u32, u32, u32) -> u32;
    pprt_psq_store(&mut Machine, u32, u32, u32, u32, u64, u32) -> u32;
    pprt_time_base(&mut Machine, u32) -> u64;
    pprt_mtmsr_ee(&mut Machine, u32, u32) -> u32;
    pprt_skip_idle(&mut Machine, u64, u32) -> ();
    pprt_skip_idle_leaf(&mut Machine, u64, u32, u32, u32) -> u32;
    pprt_skip_ram_poll(&mut Machine, u64, u32, u32, u32) -> ();
    pprt_skip_fast_idle(&mut Machine, u64, u32, Addresses<'_>, Widths<'_>, u32) -> ();
    pprt_region_abort_idle(&mut Machine, u64, u32, u32, u32, u32, u32, Addresses<'_>, Widths<'_>, Widths<'_>, u32) -> u32;
    pprt_float_compare(&mut Machine, u32, u32, u32, u32, u32) -> ();
    pprt_float_convert(&mut Machine, u32, u32, u32) -> ();
    pprt_float_status(&mut Machine, u32) -> ();
    pprt_float_generic(&mut Machine, u32) -> u32;
    pprt_count_exact_float(&mut Machine, u32) -> ();
    pprt_play_enter_slice(&mut Machine, u64) -> i32;
    pprt_play_sync_exit(&mut Machine, i32) -> ();
    pprt_play_service(&mut Machine, i32, u64, u32, u32) -> i32;
    pprt_play_block_service(&mut Machine, i32, u64, u32, u32, u32) -> i32;
    pprt_play_abort(&mut Machine, i32, u64, u32, u32, u32) -> ();
    pprt_play_after_unwind(&mut Machine, u64, u32) -> u32;
    pprt_play_return(&mut Machine, i32, u32, u64, u32) -> u64;
    pprt_play_redispatch(&mut Machine, u64, u32) -> u64;
    pprt_play_run_region(&mut Machine, i32, u32, u32, u32) -> i32;
    pprt_play_time_base(&mut Machine, i32, u32) -> u64;
    pprt_play_mtmsr_ee(&mut Machine, i32, u32, u64) -> i32;
    pprt_play_rfi(&mut Machine, i32, u64, u32, u32) -> u32;
    pprt_play_rfi_enter(&mut Machine, u64, u32, u32) -> i32;
    pprt_play_mark_dsp_mem1(&mut Machine, u32, u32) -> ();
    pprt_play_copy_loop(&mut Machine, i32, u32, u32) -> i32;
}

/// Every runtime function game code may call.
pub fn imports() -> Vec<Import> {
    let mut imports = listed();
    imports.extend(region_abi::compact_float_imports().into_iter().map(
        |(name, operands, address)| {
            Import {
                name: name.into(),
                result: u32::TYPE,
                arguments: [<&mut crate::ppc::Cpu>::TYPE, u32::TYPE]
                    .into_iter()
                    .chain(std::iter::repeat_n(u32::TYPE, operands))
                    .collect(),
                address,
            }
        },
    ));
    imports
}

/// Every layout offset and constant emitted code is built with.
pub fn values() -> Vec<(String, u32)> {
    let named = |names: &[&str], values: &[u32], prefix: &str| -> Vec<_> {
        let names = names.iter().map(|name| format!("{prefix}{name}"));
        names.zip(values.iter().copied()).collect()
    };
    let mut all = named(Layout::NAMES, &region_abi::layout().values(), "");
    all.extend(named(
        &PlayLayout::NAMES,
        &region_abi::play_layout().values(),
        "play.",
    ));
    all.extend(named(
        &[
            "count.fast_float",
            "count.inline_fallback",
            "count.exact_operation",
            "count.paired_batch_hits",
            "count.paired_batch_misses",
            "service_edge",
            "unwind_reasons",
            "idle_polls",
            "reserved_entry",
            "library_memory",
            "library_loops",
            "library_min_argument",
        ],
        &[
            region_abi::fast_float_count_offset(),
            region_abi::inline_float_fallback_offset(),
            region_abi::exact_float_operation_count_offset(),
            region_abi::paired_batch_count_offset(true),
            region_abi::paired_batch_count_offset(false),
            region_abi::PLAY_SERVICE_EDGE,
            PlayUnwind::Device as u32 + 1,
            region_abi::IDLE_POLLS as u32,
            crate::RESERVED_ENTRY.into(),
            crate::LIBRARY_MEMORY.into(),
            crate::LIBRARY_LOOPS.into(),
            crate::LIBRARY_MIN_ARGUMENT,
        ],
        "",
    ));
    all
}

/// Why a library cannot run in this app.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// Built for an interface this app has left behind.
    Older,
    /// Uses something this app does not have yet.
    Newer,
    /// Missing or damaged. The text is for the log, not for the player.
    Broken(String),
    /// The system does not give the addresses game code reads through (`guest_ram`).
    NoRoom,
}

impl Refused {
    /// The status `alchemii play` ends with, which the home menu reads.
    pub const OLDER_STATUS: u8 = 43;
    pub const NEWER_STATUS: u8 = 44;
    pub const BROKEN_STATUS: u8 = 45;
    pub const NO_ROOM_STATUS: u8 = 46;

    pub fn status(&self) -> u8 {
        match self {
            Self::Older => Self::OLDER_STATUS,
            Self::Newer => Self::NEWER_STATUS,
            Self::Broken(_) => Self::BROKEN_STATUS,
            Self::NoRoom => Self::NO_ROOM_STATUS,
        }
    }

    pub fn from_status(status: i32) -> Option<Self> {
        match u8::try_from(status).ok()? {
            Self::OLDER_STATUS => Some(Self::Older),
            Self::NEWER_STATUS => Some(Self::Newer),
            Self::BROKEN_STATUS => Some(Self::Broken(String::new())),
            Self::NO_ROOM_STATUS => Some(Self::NoRoom),
            _ => None,
        }
    }
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Older => f.write_str("This game was built for an older version. Build it again."),
            Self::Newer => f.write_str(
                "This game was built by a newer Alchemii. Update Alchemii, or build it again.",
            ),
            Self::Broken(_) => f.write_str("This game's files are damaged. Build it again."),
            Self::NoRoom => f.write_str(crate::guest_ram::NO_ROOM),
        }
    }
}

/// Whether a library of interface `version` runs in this app, as far as the version tells.
pub fn check_version(version: u32) -> Result<(), Refused> {
    match version.cmp(&PLAY_INTERFACE_VERSION) {
        std::cmp::Ordering::Less => Err(Refused::Older),
        std::cmp::Ordering::Equal => Ok(()),
        std::cmp::Ordering::Greater => Err(Refused::Newer),
    }
}

#[cfg(all(unix, feature = "desktop"))]
pub use host::play;

/// The app's side.
#[cfg(all(unix, feature = "desktop"))]
mod host {
    use super::*;
    use crate::desktop::{self, DiscIdentity};
    use crate::{Config, Profile, Region, Relocation, RuntimeTable};
    use std::collections::HashMap;
    use std::ffi::{CStr, CString, OsString, c_int, c_void};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::sync::OnceLock;

    unsafe extern "C" {
        fn dlopen(path: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
        fn dlerror() -> *mut c_char;
    }

    /// Resolve every symbol now, and keep them out of the process's other libraries.
    #[cfg(target_os = "macos")]
    const FLAGS: c_int = 2 | 4;
    #[cfg(not(target_os = "macos"))]
    const FLAGS: c_int = 2;

    /// What generated Rust code holds in a standalone executable. One game per process.
    struct Loaded {
        table: RuntimeTable,
        shards: Vec<&'static [RegionFn]>,
        boundary: &'static [u8],
        tiers: Option<&'static str>,
        identity: DiscIdentity,
        config: Config,
    }

    static LOADED: OnceLock<Loaded> = OnceLock::new();

    impl<T> Items<T> {
        /// # Safety
        /// The items belong to a library that stays loaded and that nothing writes.
        unsafe fn get(&self) -> &'static [T] {
            if self.count == 0 {
                return &[];
            }
            // SAFETY: The caller's promise, and the library states its own item counts.
            unsafe { std::slice::from_raw_parts(self.data, self.count as usize) }
        }
    }

    fn step(machine: &mut Machine, id: u32, deadline: u64) {
        if machine.call_table.is_empty() {
            let game = LOADED.get().expect("a loaded game installed its table");
            machine.play_tiers = game.tiers;
            machine.init_call_table(&game.shards, game.boundary);
        }
        machine.run_regions(id, deadline);
    }

    fn system_error() -> Refused {
        // SAFETY: `dlerror` returns null or a string that lives until this thread's next call.
        let text = unsafe {
            let text = dlerror();
            if text.is_null() {
                "unknown error".into()
            } else {
                CStr::from_ptr(text).to_string_lossy().into_owned()
            }
        };
        Refused::Broken(text)
    }

    /// The descriptor's name strings.
    ///
    /// # Safety
    /// `name` is a terminated string in a library that stays loaded.
    unsafe fn name(name: *const c_char) -> &'static str {
        // SAFETY: The caller's promise.
        unsafe { CStr::from_ptr(name) }.to_str().unwrap_or("")
    }

    /// Checks a descriptor (spec 01b section 4) and gives it this runtime's functions.
    ///
    /// # Safety
    /// `game` leads a structure that a library exports as `SYMBOL`, and the library stays
    /// loaded.
    pub(super) unsafe fn connect(game: *const GameDescriptor) -> Result<(), Refused> {
        // Only the magic, the version and the size have the same meaning in every version.
        // SAFETY: Every version of the descriptor starts with these fields.
        let (magic, interface, size) = unsafe { ((*game).magic, (*game).interface, (*game).size) };
        if magic != MAGIC {
            return Err(Refused::Broken("not a game library".into()));
        }
        check_version(interface)?;
        if (size as usize) < size_of::<GameDescriptor>() {
            return Err(Refused::Older);
        }
        // SAFETY: The version and the size say that this is our structure.
        let game = unsafe { &*game };
        let ours: HashMap<String, u32> = values().into_iter().collect();
        // SAFETY: `game` belongs to a library that stays loaded, as do its lists and names.
        for value in unsafe { game.values.get() } {
            // SAFETY: As above.
            match ours.get(unsafe { name(value.name) }) {
                None => return Err(Refused::Newer),
                Some(&ours) if ours != value.value => return Err(Refused::Older),
                Some(_) => {}
            }
            // Every library names this value, but only code with two banks of RAM uses it.
            // SAFETY: As above.
            if unsafe { name(value.name) } == "play.load_view"
                && game.profile != 0
                && let Err(why) = crate::guest_ram::available()
            {
                eprintln!("alchemii: {why}");
                return Err(Refused::NoRoom);
            }
        }
        let ours: HashMap<String, *const ()> = imports()
            .into_iter()
            .map(|import| (import.name, import.address))
            .collect();
        // SAFETY: As above.
        for import in unsafe { game.imports.get() } {
            // SAFETY: As above.
            let address = ours
                .get(unsafe { name(import.name) })
                .ok_or(Refused::Newer)?;
            // SAFETY: The slot is the library's own variable, which its code reads only once
            // the game runs.
            unsafe { import.slot.write(*address) };
        }
        Ok(())
    }

    /// Reads the tables of a checked descriptor.
    ///
    /// # Safety
    /// As for `connect`, which must have accepted `game`.
    unsafe fn read(game: &'static GameDescriptor) -> Result<Loaded, Refused> {
        let text = |items: &Items<u8>| {
            // SAFETY: The caller's promise.
            std::str::from_utf8(unsafe { items.get() })
                .map_err(|error| Refused::Broken(error.to_string()))
        };
        let byte =
            |value: u32| u8::try_from(value).map_err(|_| Refused::Broken(format!("value {value}")));
        let mut regions = Vec::new();
        // SAFETY: The caller's promise, here and for each section's lists.
        for section in unsafe { game.sections.get() } {
            let mut relocations = Vec::new();
            // SAFETY: As above.
            for record in unsafe { section.relocations.get() } {
                relocations.push(Relocation {
                    offset: record.offset,
                    kind: byte(record.kind)?,
                    target_module: record.target_module,
                    target_section: byte(record.target_section)?,
                    addend: record.addend,
                });
            }
            regions.push(Region {
                module: section.module,
                section: byte(section.section)?,
                address: (section.has_address != 0).then_some(section.address),
                // SAFETY: As above.
                original: unsafe { section.original.get() },
                // SAFETY: As above.
                entries: unsafe { section.entries.get() },
                relocations: relocations.leak(),
                unresolved_offset: (section.has_unresolved != 0).then_some(section.unresolved),
                run: step,
            });
        }
        let tiers = text(&game.tiers)?;
        Ok(Loaded {
            table: RuntimeTable {
                version: game.interface,
                regions: regions.leak(),
            },
            // SAFETY: As above.
            shards: unsafe { game.shards.get().iter().map(|shard| shard.get()).collect() },
            // SAFETY: As above.
            boundary: unsafe { game.boundary.get() },
            tiers: (!tiers.is_empty()).then_some(tiers),
            identity: DiscIdentity {
                identifier: text(&game.identifier)?,
                number: byte(game.disc_number)?,
                revision: byte(game.revision)?,
                dol_hash: game.dol_hash,
            },
            config: Config {
                profile: match game.profile {
                    0 => Profile::GameCube,
                    _ => Profile::Wii,
                },
                pvr: game.pvr,
                core_hz: game.core_hz,
                bus_hz: game.bus_hz,
                cycles_per_instruction: game.cycles_per_instruction,
                pal: game.pal != 0,
            },
        })
    }

    fn load(library: &Path) -> Result<&'static Loaded, Refused> {
        let broken = |error: std::ffi::NulError| Refused::Broken(error.to_string());
        let path = CString::new(library.as_os_str().as_bytes()).map_err(broken)?;
        let symbol = CString::new(SYMBOL).map_err(broken)?;
        // SAFETY: Both strings are terminated. The library is a game build, which has no
        // initializers, and it is never closed.
        let game = unsafe {
            let handle = dlopen(path.as_ptr(), FLAGS);
            if handle.is_null() {
                return Err(system_error());
            }
            dlsym(handle, symbol.as_ptr()).cast::<GameDescriptor>()
        };
        if game.is_null() {
            return Err(system_error());
        }
        // SAFETY: `game` is the library's descriptor, and the library is never closed.
        let loaded = unsafe {
            connect(game)?;
            read(&*game)?
        };
        if LOADED.set(loaded).is_err() {
            return Err(Refused::Broken("a game is already loaded".into()));
        }
        LOADED
            .get()
            .ok_or_else(|| Refused::Broken("no game".into()))
    }

    /// A library is a play build, so a game in a window runs in play mode unless the options say
    /// how to run it. A run without a window stays exact: those are the comparisons.
    fn with_default_mode(mut options: Vec<OsString>, window: bool) -> Vec<OsString> {
        let chosen = options.iter().any(|option| {
            let option = option.to_string_lossy();
            matches!(&*option, "--play" | "--fast" | "--config" | "--dsp-silent")
                || option.starts_with("--fast=")
        });
        if window && !chosen {
            options.push("--play".into());
        }
        options
    }

    /// Plays `disc` with the code in `library`, with a game executable's `options`. Returns
    /// the process status. `window` is whether to open the desktop window.
    pub fn play(
        library: &Path,
        disc: &Path,
        options: impl IntoIterator<Item = OsString>,
        window: bool,
    ) -> Result<u8, String> {
        // What a game's own executable is to a standalone build: learned lists go beside it.
        let library = std::path::absolute(library).map_err(|error| error.to_string())?;
        let game = match load(&library) {
            Ok(game) => game,
            Err(refused) => {
                desktop::ending::trouble(
                    desktop::ending::Cause::Other,
                    match &refused {
                        Refused::Broken(why) => format!("{}: {why}", library.display()),
                        _ => format!("{}: {refused}", library.display()),
                    },
                );
                if let Refused::Broken(why) = &refused {
                    eprintln!("game library {}: {why}", library.display());
                }
                eprintln!("alchemii: {refused}");
                return Ok(refused.status());
            }
        };
        desktop::set_artifact(library);
        desktop::run(
            disc,
            &game.identity,
            &game.table,
            game.config,
            with_default_mode(options.into_iter().collect(), window),
            window,
        )
    }

    #[cfg(test)]
    mod mode_tests {
        use super::*;

        fn mode(options: &[&str], window: bool) -> Vec<OsString> {
            with_default_mode(options.iter().map(Into::into).collect(), window)
        }

        #[test]
        fn a_window_plays_unless_the_options_choose() {
            assert_eq!(mode(&["--mute"], true), ["--mute", "--play"]);
            assert_eq!(mode(&["--headless"], false), ["--headless"]);
            for chosen in [
                "--play",
                "--fast",
                "--fast=idle",
                "--config",
                "--dsp-silent",
            ] {
                assert_eq!(mode(&[chosen], true), [chosen]);
            }
        }
    }
}

#[cfg(test)]
mod tests;
