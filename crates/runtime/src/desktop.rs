mod audio;
#[cfg(target_arch = "wasm32")]
pub mod browser;
mod capture;
mod cards;
#[cfg(feature = "window-shell")]
mod console_clock;
#[cfg(not(target_arch = "wasm32"))]
mod disc_cache;
#[cfg(not(target_arch = "wasm32"))]
mod dsp;
#[cfg(not(target_arch = "wasm32"))]
pub mod dsu;
#[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
mod pipeline_list;
#[doc(hidden)]
pub mod worker_graphics;

/// Attaches the native executor for coarse DSP scheduling (spec 05 section 9).
#[cfg(not(target_arch = "wasm32"))]
pub fn attach_fast_dsp(machine: &mut Machine, quantum_ms: f64) -> Result<(), String> {
    dsp::attach(machine, quantum_ms)
}

/// Publishes any in-flight quantum and joins the native DSP executor.
#[cfg(not(target_arch = "wasm32"))]
pub fn finish_fast_dsp(machine: &mut Machine) -> Result<(), String> {
    machine.drain_fast_dsp(true)
}
#[cfg(all(
    feature = "window-shell",
    feature = "nod-formats",
    not(target_arch = "wasm32")
))]
pub mod console_backup;
pub mod ending;
#[cfg(feature = "window-shell")]
pub mod host;
mod launch;
mod lines;
#[cfg(feature = "window-shell")]
mod pad_navigation;
#[cfg(feature = "window-shell")]
pub mod ui_audio;
#[cfg(all(feature = "vulkan", not(target_arch = "wasm32")))]
pub mod vulkan;
#[cfg(all(
    feature = "window-shell",
    feature = "nod-formats",
    not(target_arch = "wasm32")
))]
pub mod wii_menu;
pub use launch::{HANDOVER_STATUS, HOME_TITLE, Handover, SWITCHED_OFF, trace_handoff};
#[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
mod field_timing;
#[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
mod gpu;
#[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
pub use gpu::{replay, replay_from, replay_with_presentation};
#[cfg(all(
    feature = "window-shell",
    any(target_os = "linux", target_os = "windows")
))]
mod hid_remotes;
#[cfg(any(target_arch = "wasm32", test))]
mod input_entry;
mod input_record;
mod io_trace;
#[cfg(all(feature = "window-shell", target_os = "macos"))]
mod macos_bt;
mod motion;
#[cfg(feature = "window-shell")]
mod pads;
mod paths;
mod play_record;
pub use play_record::RECORD_ENV;
#[cfg(feature = "window-shell")]
mod players;
#[cfg_attr(
    not(any(feature = "window-shell", target_arch = "wasm32", test)),
    allow(dead_code)
)]
mod pointer_auto;
#[cfg_attr(
    not(any(feature = "window-shell", target_arch = "wasm32", test)),
    allow(dead_code)
)]
mod pointer_calibration;
#[cfg(any(feature = "window-shell", test))]
mod pointer_input;
#[cfg(feature = "window-shell")]
mod preferences;
#[cfg(all(unix, not(target_arch = "wasm32")))]
mod prefetch;
mod presentation;
mod script_mouse;
#[cfg(feature = "window-shell")]
pub use preferences::{
    edit_settings_file, home_display_preferences, read_settings_file, save_display_preferences,
    save_user_setting, user_setting,
};

/// What the display back end offers here (GPU sample counts, anisotropy, texture size, vsync
/// modes), for a settings menu outside a running game. It opens and drops a device.
#[cfg(feature = "window-shell")]
pub fn display_capabilities() -> Result<alchemii_gui::display::Capabilities, String> {
    gpu::probe_display()
}
pub mod machine_abi;
mod recording;
#[cfg(feature = "window-shell")]
mod remote_watch;
#[cfg(feature = "window-shell")]
pub use remote_watch::watch_remotes;
#[cfg(all(
    feature = "window-shell",
    any(target_os = "linux", target_os = "windows")
))]
mod remote_thread;
#[cfg(feature = "window-shell")]
mod remotes;
pub mod save_data;
mod save_writer;
#[cfg(feature = "window-shell")]
mod screen;
pub mod session;
#[cfg(any(feature = "window-shell", test))]
#[cfg_attr(not(feature = "window-shell"), allow(dead_code))]
mod state_pictures;
pub mod states;
mod storage;
#[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
pub mod stream_sink;
#[cfg(feature = "window-shell")]
mod window;
#[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
pub use gpu::Worker as GpuWorker;

use crate::{
    Config, HardwareConfig, Host, Machine, NullBus, Profile, RuntimeTable, Stop, ppc, wii,
};
use alchemii_disc::{Console, Disc, main_address};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

pub fn executable_hash(disc: &Disc) -> [u8; 32] {
    Sha256::digest(&disc.dol_bytes).into()
}

/// Per-user host storage shared by the native launcher and game shells (spec 07): the Wii
/// storage area in the platform's per-user data directory (spec 09 section 3).
pub fn default_storage_path() -> Result<PathBuf, String> {
    paths::wii_storage()
}

/// Logical bytes of Wii save data in the given host storage area (spec 07 section 3).
pub fn title_save_bytes(root: &Path, title: u64) -> std::io::Result<u64> {
    storage::save_bytes(root, title)
}

/// Default GameCube memory-card location for a native storage area (spec 07 section 3).
pub fn default_card_path(root: Option<&Path>) -> Result<PathBuf, String> {
    let default = default_storage_path()?;
    Ok(match root {
        Some(root) if root != default => root.join("card-a.raw"),
        _ => default.with_file_name("card-a.raw"),
    })
}

/// Atomically replaces a host-only catalog or configuration file (spec 07).
pub fn write_host_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    storage::atomic_write(path, |file| file.write_all(bytes))
}

/// Title identifier of a Wii disc or channel (spec 03b section 2).
/// A short name for the window: the disc's game code.
#[cfg(feature = "window-shell")]
fn title_name(disc: &Disc) -> String {
    format!("Alchemii · {}", disc.identity.identifier)
}

pub fn disc_title(disc: &Disc) -> u64 {
    disc.channel.as_ref().map_or_else(
        || wii_disc(disc, disc.ios_number.unwrap_or(58)).title(),
        |wad| wad.title,
    )
}

fn digest_hex(digest: impl IntoIterator<Item = u8>) -> String {
    use std::fmt::Write as _;

    let mut hex = String::with_capacity(64);
    for byte in digest {
        write!(hex, "{byte:02x}").expect("writing to a String cannot fail");
    }
    hex
}

pub struct DiscIdentity {
    pub identifier: &'static str,
    pub number: u8,
    pub revision: u8,
    pub dol_hash: [u8; 32],
}

pub fn boot(
    disc: &mut Disc,
    config: Config,
    hardware: HardwareConfig,
    rom: Vec<u8>,
    host: impl Host + 'static,
) -> Result<Machine, String> {
    boot_with_settings(
        disc,
        config,
        hardware,
        rom,
        host,
        &MachineSettings::default(),
    )
}

fn boot_stack(disc: &Disc, upper_bound: u32) -> Result<u32, String> {
    let console = disc.identity.console;
    let mut occupied: Vec<_> = disc
        .dol
        .sections
        .iter()
        .map(|section| {
            (
                section.address.expect("DOL sections have load addresses"),
                section.size,
            )
        })
        .chain((disc.dol.bss_size != 0).then_some((disc.dol.bss_address, disc.dol.bss_size)))
        .map(|(address, size)| {
            let start = main_address(console, address, size).expect("validated DOL memory range");
            (start, start + size)
        })
        .collect();
    occupied.sort_unstable();

    // Spec 01 §9. Keep the initial frame and its caller's linkage area in zeroed memory.
    let below = |address: u32| address.saturating_sub(16) & !15;
    let mut stack = 0x016f_fff0.min(below(upper_bound));
    for (start, end) in occupied.into_iter().rev() {
        if stack.saturating_sub(16) < end && start < stack + 16 {
            stack = below(start);
        }
    }
    let low_memory = if console == Console::Wii {
        0x318c
    } else {
        0x100
    };
    if stack < low_memory + 16 {
        return Err("no space for the direct-boot stack".into());
    }
    Ok(0x8000_0000 | stack)
}

/// What booting a machine takes from the settings: all a host passes to a machine it does
/// not run itself (docs/wasm-host-abi.md, machine session).
#[derive(Clone, Default, serde::Serialize, Deserialize)]
#[serde(default)]
pub struct MachineSettings {
    pub fast: FastMode,
    pub dsp_silent: bool,
    pub dsp_irom: Option<Vec<u16>>,
    pub dsp_coefficients: Option<Vec<u16>>,
    pub region: Option<alchemii_wii::Region>,
    pub language: Option<u8>,
    pub widescreen: Option<bool>,
    pub progressive_explicit: bool,
}

impl Settings {
    /// The machine's part of these settings, with the DSP images read.
    pub fn machine(&self) -> Result<MachineSettings, String> {
        Ok(MachineSettings {
            fast: self.fast,
            dsp_silent: self.dsp_silent,
            dsp_irom: dsp_image(self.dsp_irom.as_deref(), "IROM", 4096)?,
            dsp_coefficients: dsp_image(self.dsp_coefficients.as_deref(), "coefficients", 2048)?,
            region: self.region,
            language: self.language,
            widescreen: self.widescreen,
            progressive_explicit: self
                .hardware
                .as_ref()
                .is_some_and(|hw| hw.progressive_explicit),
        })
    }
}

fn boot_with_settings(
    disc: &mut Disc,
    config: Config,
    hardware: HardwareConfig,
    rom: Vec<u8>,
    host: impl Host + 'static,
    settings: &MachineSettings,
) -> Result<Machine, String> {
    let console = disc.identity.console;
    let wii = console == Console::Wii;
    if profile(console) != config.profile {
        return Err("disc console does not match the runtime processor profile".into());
    }
    let mut machine = Machine::new(config, NullBus);
    machine.fast_options = settings.fast.any();
    machine.set_fast_idle(settings.fast.idle);
    machine.set_library_shortcuts(settings.fast.play_mem);
    // `ALCHEMII_JIT=0` runs play without the template JIT, for before/after comparisons.
    if settings.fast.jit && std::env::var_os("ALCHEMII_JIT").is_none_or(|value| value != "0") {
        machine.set_jit(true);
    }
    if settings.fast.play {
        machine.play_run = Some(crate::snapshot::PlayRun {
            play: settings.fast.play,
            options: settings
                .fast
                .resolved_names()
                .into_iter()
                .map(str::to_owned)
                .collect(),
        });
    }
    let channel = disc.channel.is_some();
    let menu = disc
        .channel
        .as_ref()
        .is_some_and(|wad| wad.title == HOME_TITLE);
    let layout = if channel {
        None
    } else {
        let fst_max = console
            .offset(u32::from_be_bytes(
                disc.boot[0x42c..0x430]
                    .try_into()
                    .expect("fixed-width slice"),
            ))
            .max(disc.fst.len() as u64);
        let fst_max = u32::try_from(fst_max).map_err(|_| "FST exceeds main memory")?;
        let fst_address = 0x0180_0000u32
            .checked_sub(fst_max)
            .ok_or("FST exceeds main memory")?
            & !31;
        let bi2_address = fst_address
            .checked_sub(0x2000)
            .filter(|&start| start >= if wii { 0x318c } else { 0x100 })
            .ok_or("BI2 and FST exceed available main memory")?;
        Some((bi2_address, fst_address, fst_max))
    };
    for section in &disc.dol.sections {
        let address = section.address.expect("DOL sections have load addresses");
        let physical =
            main_address(console, address, section.size).expect("validated DOL memory range");
        if let Some((bi2_address, _, _)) = layout
            && physical < 0x0180_0000
            && physical + section.size > bi2_address
        {
            return Err(format!(
                "DOL section at {address:#x} overlaps direct-boot BI2 or FST"
            ));
        }
        machine.write_physical(
            physical,
            section.bytes(&disc.dol_bytes).map_err(|e| e.to_string())?,
        )?;
    }
    let (arena_high, fst_pointer, fst_max, bi2_pointer) =
        if let Some((bi2_address, fst_address, fst_max)) = layout {
            let mut bi2 = [0; 0x2000];
            disc.read(0x440, &mut bi2)
                .map_err(|error| error.to_string())?;
            machine.write_physical(bi2_address, &bi2)?;
            machine.write_physical(fst_address, &disc.fst)?;
            machine.write_physical(0, &disc.boot[..0x20])?;
            let bi2_pointer = 0x8000_0000 | bi2_address;
            (bi2_pointer, 0x8000_0000 | fst_address, fst_max, bi2_pointer)
        } else {
            if !menu {
                machine.write_physical(0, &disc.boot[..6])?;
            }
            (0x8180_0000, 0, 0, 0)
        };
    let video_mode = if !wii && hardware.video_mode == 2 {
        4
    } else {
        u32::from(hardware.video_mode & 1)
    };
    for (address, value) in [
        (0x20, 0x0d15_ea5e),                // Boot magic
        (0x24, 1),                          // Boot version
        (0x28, 0x0180_0000),                // Physical memory size
        (0x2c, if wii { 0x23 } else { 1 }), // Retail console
        (0x30, 0),                          // Arena low
        (0x34, arena_high),                 // Arena high
        (0x38, fst_pointer),                // FST pointer
        (0x3c, fst_max),                    // FST capacity
        (0xcc, video_mode),                 // TV mode
        (0xf0, 0x0180_0000),                // Simulated memory size
        (0xf4, bi2_pointer),                // BI2 pointer
        (0xf8, config.bus_hz),              // Bus clock
        (0xfc, config.core_hz),             // Core clock
    ] {
        machine.write_physical(address, &value.to_be_bytes())?;
    }
    let ios_number = disc.ios_number.unwrap_or(hardware.ios_number);
    if wii {
        // Wii direct boot, spec 03a §5. IPC uses the last 128 KiB below IOS.
        // The menu checks for the revision its own system software has (spec 03h section 3.4).
        let revision = if menu && ios_number == 70 {
            0x1a1f
        } else {
            hardware.ios_revision
        };
        let ios = u32::from(ios_number) << 16 | u32::from(revision);
        let mem2_end = match ios_number {
            55 => 0x9360_0000,
            _ => 0x9340_0000,
        };
        let ipc_start = mem2_end - 0x2_0000;
        for (address, value) in [
            (0x3100, 0x0180_0000),
            (0x3104, 0x0180_0000),
            (0x3108, 0x8180_0000),
            (0x310c, 0),
            (0x3110, arena_high),
            (0x3118, 0x0400_0000),
            (0x311c, 0x0400_0000),
            (0x3120, mem2_end),
            (0x3124, 0x9000_0800),
            (0x3128, ipc_start),
            (0x3130, ipc_start),
            (0x3134, mem2_end),
            (0x3138, 0x11),
            (0x3140, ios),
            (0x3144, 0x0006_2507),
            (0x3158, 0xff16),
            (0x3188, ios),
        ] {
            machine.write_physical(address, &value.to_be_bytes())?;
        }
        machine.write_physical(0x315c, &[0x80])?;
        if !menu {
            machine.write_physical(0x3180, &disc.boot[..4])?;
            machine.write_physical(0x3184, &[if channel { 0x81 } else { 0x80 }])?;
        }
        // A two-layer disc is marked 0x81 at 0x319C (03a §5). Games read it to choose where
        // past the disc's capacity their drive check reads.
        if !channel && wii_disc(disc, 0).raw_size > 0x1_1824_0000 {
            machine.write_physical(0x319c, &[0x81])?;
        }
    }
    machine.cpu.spr[22] = 0;
    if menu {
        machine.start_untranslated(disc.dol.entry & 0x3fff_ffff);
    } else {
        machine.map_boot_memory();
        machine.cpu.gpr[1] = boot_stack(disc, arena_high & 0x3fff_ffff)?;
        machine.cpu.pc = disc.dol.entry;
        machine.cpu.msr = ppc::MSR_FP | ppc::MSR_IR | ppc::MSR_DR | ppc::MSR_RI;
    }
    let progressive = hardware.progressive;
    if settings.fast.play {
        machine.play_display = Some(crate::report::PlayDisplay {
            cable_type: hardware.cable_type,
            progressive,
            ipl_pgs: wii.then_some(None),
        });
    }
    machine.attach_gamecube(hardware, rom, (!channel).then(|| disc.logical_size()), host);
    machine.configure_dsp(
        settings.dsp_silent,
        settings.dsp_irom.as_deref(),
        settings.dsp_coefficients.as_deref(),
    )?;
    if settings.fast.audio {
        machine
            .hardware
            .as_mut()
            .expect("console hardware attached")
            .request_audio_hle();
    }
    if settings.fast.play_audio {
        machine
            .hardware
            .as_mut()
            .expect("console hardware attached")
            .request_play_audio();
    }
    if wii {
        let info = disc.channel.as_ref().map_or_else(
            || wii_disc(disc, ios_number),
            |wad| wii::DiscInfo {
                installed_title: Some(wad.title),
                ..disc
                    .inserted()
                    .map_or_else(|| wii::DiscInfo::channel(wad.title), drive_disc)
            },
        );
        let info = wii::DiscInfo {
            changed: menu_changes(disc),
            ..info
        };
        // The Wii Menu's version names its region (spec 03h section 1.4).
        #[cfg(all(
            feature = "window-shell",
            feature = "nod-formats",
            not(target_arch = "wasm32")
        ))]
        let menu_region = disc
            .channel
            .as_ref()
            .filter(|wad| wad.title == HOME_TITLE)
            .and_then(|wad| wii_menu::menu_region(wad.version()));
        #[cfg(not(all(
            feature = "window-shell",
            feature = "nod-formats",
            not(target_arch = "wasm32")
        )))]
        let menu_region = None;
        let region = menu_region
            .or(settings.region)
            .unwrap_or_else(|| alchemii_wii::Region::from_game_code(&disc.boot[..4]));
        let (console_info, mut console_settings) = region.settings(settings.language);
        console_settings.progressive = progressive;
        if let Some(widescreen) = settings.widescreen {
            console_settings.widescreen = widescreen;
        }
        let sections = disc
            .dol
            .sections
            .iter()
            .map(|section| {
                section
                    .bytes(&disc.dol_bytes)
                    .map(|bytes| (section.file_offset as usize, bytes))
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())?;
        let executable = crate::hw::ExtensionExecutable {
            title: info.title(),
            sections: &sections,
            hash: alchemii_wii::remote::KEY_BLOCK_SHA256,
        };
        machine.initialize_wii_services_with_executable(
            info,
            &console_info,
            &console_settings,
            Some(executable),
        )?;
        if settings.fast.play || settings.progressive_explicit {
            let ipl_pgs = machine
                .hardware
                .as_mut()
                .expect("Wii hardware attached")
                .boot_progressive(progressive);
            if let Some(display) = &mut machine.play_display {
                display.ipl_pgs = Some(ipl_pgs);
            }
        }
        if let Some(wad) = &disc.channel {
            machine
                .hardware
                .as_mut()
                .expect("Wii hardware attached")
                .install_channel(wad)?;
        }
    }
    Ok(machine)
}

/// The disc in the Wii Menu's drive, as the drive shows it.
fn drive_disc(disc: &Disc) -> wii::DiscInfo {
    let info = match disc.identity.console {
        Console::Wii => wii_disc(disc, disc.ios_number.unwrap_or(58)),
        Console::GameCube => wii::DiscInfo {
            identifier: disc.boot[..0x20].try_into().expect("fixed-width slice"),
            raw_size: disc.logical_size(),
            ..wii::DiscInfo::channel(0)
        },
    };
    wii::DiscInfo {
        inserted_ms: 1000,
        ..info
    }
}

/// What the Wii Menu sees changed on the disc in its drive.
fn menu_changes(disc: &mut Disc) -> Vec<(u64, Vec<u8>)> {
    let Some(code) = disc
        .inserted()
        .filter(|disc| disc.identity.console == Console::Wii)
        .and_then(|disc| disc.boot.first_chunk::<4>().copied())
    else {
        return Vec::new();
    };
    let mut raw = vec![0; 0x10000];
    disc.read_wii_unencrypted(0x40000, &mut raw);
    wii::disc_for_menu(&raw, &code)
}

/// The path of the disc in the Wii Menu's drive, from Alchemii's own home screen.
pub const DRIVE_ENV: &str = "ALCHEMII_DISC_IN_DRIVE";

/// Puts the player's disc in the drive while the Wii Menu runs. One that cannot be read leaves
/// it empty.
fn insert_disc(menu: &mut Disc) {
    if !menu
        .channel
        .as_ref()
        .is_some_and(|wad| wad.title == HOME_TITLE)
    {
        return;
    }
    let Some(path) = std::env::var_os(DRIVE_ENV).filter(|path| !path.is_empty()) else {
        return;
    };
    match Disc::open(Path::new(&path)) {
        Ok(disc) => menu.insert(disc),
        Err(error) => eprintln!("disc in the drive: {}: {error}", Path::new(&path).display()),
    }
}

/// What the Wii Menu's *Start* on its disc channel starts: the disc in the drive if it is the
/// one the menu read, or the menu again.
fn started_disc(menu: &Disc, code: [u8; 4]) -> u64 {
    let inserted = menu.inserted();
    if let Some(disc) = inserted.filter(|disc| disc.boot[..4] == code) {
        return disc_title(disc);
    }
    let found = inserted.map_or("none".into(), |disc| {
        disc.boot[..4].escape_ascii().to_string()
    });
    eprintln!(
        "the Wii Menu started disc {}, but the disc in the drive is {found}",
        code.escape_ascii()
    );
    HOME_TITLE
}

fn wii_disc(disc: &Disc, ios: u16) -> wii::DiscInfo {
    #[cfg(feature = "nod-formats")]
    if let Some(image) = &disc.wii_image {
        return wii::DiscInfo {
            installed_title: None,
            identifier: image.identifier,
            raw_size: image.raw_size,
            inserted_ms: 0,
            game_partition: image.game_partition,
            partitions: image
                .partitions
                .iter()
                .map(|partition| {
                    (
                        partition.offset,
                        wii::Partition {
                            size: partition.size,
                            data_offset: partition.data_offset,
                            metadata: partition.metadata.clone(),
                        },
                    )
                })
                .collect(),
            ticket: image.ticket.clone(),
            changed: Vec::new(),
        };
    }
    wii::DiscInfo::extracted(
        disc.boot[..0x20].try_into().expect("fixed-width slice"),
        disc.logical_size(),
        ios,
    )
}

/// Opt-in approximation switches and DSP quantum (spec 05 section 9).
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, Deserialize)]
#[serde(default)]
pub struct FastMode {
    /// Allow queued GPU EFB peeks to use the latest completed field snapshot.
    pub depth: bool,
    /// Select wider idle-loop skipping.
    pub idle: bool,
    /// Select coarse DSP scheduling.
    pub dsp: bool,
    /// Request native execution for verified audio DSP uploads.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub audio: bool,
    /// Transform GX triangle vertices with the fast CPU transform: straight to packed device
    /// positions, clipped and culled by the host GPU, not snapped to sixteenths of a pixel,
    /// with only the colours and coordinates the draw's shaders read.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub transform: bool,
    /// True when the play preset was requested.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub play: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub play_audio: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub play_mem: bool,
    /// Enable the opt-in native template JIT for undiscovered guest code.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub jit: bool,
    /// Guest milliseconds per DSP scheduling quantum.
    pub dsp_quantum_ms: f64,
}

impl Default for FastMode {
    fn default() -> Self {
        Self {
            depth: false,
            idle: false,
            dsp: false,
            audio: false,
            transform: false,
            play: false,
            play_audio: false,
            play_mem: false,
            jit: false,
            dsp_quantum_ms: 0.5,
        }
    }
}

impl FastMode {
    /// Whether any fast option is selected.
    pub fn any(self) -> bool {
        self.play || self.selected().into_iter().any(|(_, selected)| selected)
    }

    fn selected(self) -> [(&'static str, bool); 11] {
        [
            ("depth", self.depth),
            ("idle", self.idle),
            ("dsp", self.dsp),
            ("audio", self.audio),
            ("play-audio", self.play_audio),
            ("play-mem", self.play_mem),
            ("transform", self.transform),
            ("jit", self.jit),
            ("loose-copy-loads", self.play),
            ("leaf-depth", self.play && !cfg!(target_arch = "wasm32")),
            (
                "quiet-nan-widen",
                self.play && !cfg!(target_arch = "wasm32"),
            ),
        ]
    }

    pub(crate) fn resolved_names(self) -> Vec<&'static str> {
        self.selected()
            .into_iter()
            .filter_map(|(name, selected)| selected.then_some(name))
            .collect()
    }

    /// Whether exact mode is selected.
    pub fn is_off(self) -> bool {
        !self.any()
    }

    fn preset() -> Self {
        // The same-thread DSP can service serialized mailbox commands at their
        // actual guest cycles and skip proven waits without exchanging jobs.
        Self {
            depth: true,
            idle: true,
            ..Self::default()
        }
    }

    fn play_preset() -> Self {
        Self {
            play: true,
            play_audio: true,
            play_mem: true,
            transform: true,
            jit: cfg!(all(
                target_arch = "aarch64",
                any(target_os = "linux", target_os = "macos")
            )),
            ..Self::default()
        }
    }

    fn from_names<'a>(names: impl IntoIterator<Item = &'a str>) -> Result<Self, String> {
        let mut names = names.into_iter().map(str::trim).peekable();
        if names.peek() == Some(&"play") {
            names.next();
            return if names.next().is_none() {
                Ok(Self::play_preset())
            } else {
                Err("play cannot be combined with other options".into())
            };
        }
        let mut mode = Self::default();
        for name in names {
            match name {
                "depth" => mode.depth = true,
                "idle" => mode.idle = true,
                "dsp" => mode.dsp = true,
                "audio" => mode.audio = true,
                "" => return Err("fast mode requires non-empty option names".into()),
                _ => return Err(format!("unknown fast mode option {name:?}")),
            }
        }
        if !mode.any() {
            return Err("fast mode requires at least one option".into());
        }
        if mode.audio && mode.dsp {
            return Err("fast mode audio conflicts with fast mode dsp".into());
        }
        Ok(mode)
    }
}

#[cfg(feature = "window-shell")]
fn print_fast_idle_stats(machine: &crate::Machine) {
    print_fast_idle_stats_with_jit_phase(machine, None);
}

fn print_fast_idle_stats_with_jit_phase(
    machine: &crate::Machine,
    jit_phase: Option<(u64, u64, &crate::JitStats)>,
) {
    #[cfg(feature = "play-v2")]
    {
        use crate::region_abi::PlayUnwind::*;
        for cause in [
            RegionCapacity,
            ExternalBranch,
            ExternalFallthrough,
            IndirectCall,
            IneligibleCallee,
            CallGuard,
            Invalidation,
            Service,
            Depth,
            ReturnTarget,
            SlowInstruction,
            BlockAbort,
            Device,
        ] {
            eprintln!(
                "play_unwind_{cause:?}={}",
                machine.play_state.unwinds[cause as usize]
            );
        }
        eprintln!("{}", machine.play_rfi_stats().summary());
        eprintln!("{}", machine.period_idle_stats().summary());
        #[cfg(all(
            feature = "play-v2",
            target_arch = "aarch64",
            any(target_os = "linux", target_os = "macos")
        ))]
        eprintln!("{}", machine.step_idle_stats().summary());
        eprintln!("{}", machine.play_isync_stats().summary_for("isync"));
        eprintln!(
            "{}",
            crate::PlayBlockService::summary(&machine.play_block_service_stats())
        );
        eprintln!("{}", machine.dispatch_stats().summary());
        eprintln!(
            "float_reciprocal_sqrt_roots={}",
            alchemii_ppc::float::reciprocal_sqrt_roots()
        );
    }
    if let Some(stats) = machine.gx_watch_statistics() {
        eprintln!(
            "gx_watch_rebuilds={} gx_watched_mem1_blocks={} gx_watched_mem2_blocks={} \
             gx_draw_revalidations={} gx_watch_disarms={} gx_watch_rearms={} \
             gx_watch_runs={} gx_watch_run_blocks={}",
            stats.rebuilds,
            stats.mem1_blocks,
            stats.mem2_blocks,
            stats.revalidations,
            stats.disarms,
            stats.rearms,
            stats.runs,
            stats.run_blocks,
        );
    }
    if machine.fast_idle_enabled() {
        let stats = machine.fast_idle_stats();
        eprintln!(
            "fast_idle_loops_skipped={} fast_idle_instructions_skipped={}",
            stats.fast_idle_loops_skipped, stats.fast_idle_instructions_skipped
        );
    }
    let (probes, library) = machine.code_lookups();
    eprintln!(
        "code_lookups searches={} answered_ahead={} entries_compared={} sections_compared={} misses_forgotten={} library_entries_checked={library}",
        probes.searches, probes.ahead, probes.entries, probes.sections, probes.forgotten,
    );
    if machine.jit_enabled() {
        let stats = machine.jit_stats();
        stats.print_stats(jit_phase);
    }
}

fn deserialize_fast<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<FastMode, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Selection {
        All(bool),
        CommaSeparated(String),
        List(Vec<String>),
    }

    match Selection::deserialize(deserializer)? {
        Selection::All(true) => Ok(FastMode::preset()),
        Selection::All(false) => Ok(FastMode::default()),
        Selection::CommaSeparated(names) => FastMode::from_names(names.split(',')),
        Selection::List(names) => FastMode::from_names(names.iter().map(String::as_str)),
    }
    .map_err(serde::de::Error::custom)
}

fn valid_quantum(ms: f64) -> bool {
    ms.is_finite() && ms > 0.0
}

fn valid_sharpness(value: f64) -> bool {
    (0.0..=1.0).contains(&value)
}

fn deserialize_sharpness<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<f64>, D::Error> {
    let value = f64::deserialize(deserializer)?;
    if !valid_sharpness(value) {
        return Err(serde::de::Error::custom(
            "sharpness expects a number from 0 through 1",
        ));
    }
    Ok(Some(value))
}

fn deserialize_quantum<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<f64>, D::Error> {
    let ms = f64::deserialize(deserializer)?;
    if !valid_quantum(ms) {
        return Err(serde::de::Error::custom(
            "fast_dsp_quantum expects positive finite milliseconds",
        ));
    }
    Ok(Some(ms))
}

/// Keys it doesn't know land in `unknown`: a built game keeps its runtime, so the settings a
/// newer menu writes must not stop it from starting.
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Code generation option selected by the build command only.
    #[serde(skip)]
    pub fast_float: bool,
    /// Play code generator selected by `--play`.
    #[serde(skip)]
    #[cfg(feature = "play-layout")]
    pub play_codegen: bool,
    // Accepted in --config for portability, but used only by the live shell's preference store.
    #[serde(rename = "automatic_pointer_calibration")]
    _automatic_pointer_calibration: Option<serde::de::IgnoredAny>,
    #[serde(rename = "pointer_calibrations")]
    _pointer_calibrations: Option<serde::de::IgnoredAny>,
    pub pvr: Option<u32>,
    pub cycles_per_instruction: Option<u32>,
    pub bus_hz: Option<u32>,
    pub core_hz: Option<u32>,
    pub pal: Option<bool>,
    pub window: bool,
    pub gpu: bool,
    renderer: Option<Renderer>,
    scale: Option<u32>,
    #[serde(deserialize_with = "deserialize_anisotropy")]
    anisotropy: Option<u8>,
    #[serde(deserialize_with = "deserialize_msaa")]
    msaa: Option<u32>,
    #[serde(deserialize_with = "deserialize_texture_pack")]
    texture_pack: Option<String>,
    texture_dump: bool,
    /// Memory for decoded disc blocks in MiB ("Memory for game data"; none is Auto, which
    /// picks from free memory, and 0 turns the cache off).
    disc_cache_mib: Option<u32>,
    /// Read the whole disc into memory in the background when it fits.
    disc_in_ram: bool,
    volume: Option<f32>,
    mute: bool,
    region: Option<alchemii_wii::Region>,
    language: Option<u8>,
    widescreen: Option<bool>,
    display_widescreen: DisplayWidescreen,
    widescreen_hud: WidescreenHud,
    display_fit: alchemii_render::display::Fit,
    pub display_filter: alchemii_render::display::Filter,
    #[serde(deserialize_with = "deserialize_sharpness")]
    pub sharpness: Option<f64>,
    vsync: presentation::Vsync,
    frame_pacing: presentation::FramePacing,
    hardware: Option<ShellHardware>,
    boot_rom: Option<PathBuf>,
    /// The storage area, instead of the platform's per-user data directory (spec 09 section 3).
    storage: Option<PathBuf>,
    dsp_irom: Option<PathBuf>,
    dsp_coefficients: Option<PathBuf>,
    dsp_silent: bool,
    #[serde(deserialize_with = "deserialize_fast")]
    fast: FastMode,
    play: bool,
    #[serde(deserialize_with = "deserialize_quantum")]
    fast_dsp_quantum: Option<f64>,
    real_remotes: bool,
    #[cfg(feature = "window-shell")]
    home_button: Option<String>,
    remote_orientation: motion::RemoteOrientation,
    /// Mouse swing strength, 0.5–2 (spec 06 §7.2; default 1).
    swing_strength: Option<f64>,
    keyboard: Option<std::collections::BTreeMap<String, String>>,
    controller: Option<std::collections::BTreeMap<String, String>>,
    /// Controller names or SDL GUIDs for slots 1–4 (spec 09 section 3); replaced by
    /// `controller_ports`, which reads it when absent.
    controller_slots: Option<Vec<String>>,
    /// Which source plays each Remote and GameCube port (spec 06d, `alchemii_gui::ports`).
    controller_ports: Option<serde_json::Value>,
    /// The DSU server older versions had: accepted without a word, and dropped from the file
    /// when the controller settings are next saved.
    #[serde(rename = "dsu_server")]
    _dsu_server: Option<serde_json::Value>,
    /// DSU server overrides supplied via `--config` (spec 06c §1). Ignored in Exact/scripted runs.
    #[serde(rename = "dsu_servers")]
    _dsu_servers: Option<serde_json::Value>,
    /// Hidden: the home menu builds games once as browser modules for the native wasm host
    /// (docs/wasm-host-abi.md).
    pub wasm_builds: bool,
    /// Hidden: what compiles the home menu's builds, `alchemii` or `llvm` (spec 01b).
    #[serde(rename = "compiler")]
    _compiler: Option<serde_json::Value>,
    // The home menu's own setting (spec 06e section 5).
    #[serde(rename = "auto_resume")]
    _auto_resume: Option<bool>,
    #[serde(flatten)]
    unknown: std::collections::BTreeMap<String, serde::de::IgnoredAny>,
}

#[derive(Clone)]
struct ShellHardware {
    config: HardwareConfig,
    cable_explicit: bool,
    progressive_explicit: bool,
}

impl<'de> Deserialize<'de> for ShellHardware {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(input)?;
        Ok(Self {
            cable_explicit: value.get("cable_type").is_some(),
            progressive_explicit: value.get("progressive").is_some(),
            config: serde_json::from_value(value).map_err(serde::de::Error::custom)?,
        })
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Renderer {
    Software,
    Gpu,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, serde::Serialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
enum DisplayWidescreen {
    #[default]
    Off,
    Aspect,
    Auto,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, serde::Serialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
enum WidescreenHud {
    #[default]
    Center,
    Stretch,
}

impl DisplayWidescreen {
    fn check_target(self, window: bool, gpu: bool) -> Result<(), String> {
        if self != Self::Off && !window {
            return Err("--display-widescreen requires a desktop window".into());
        }
        if self == Self::Auto && !gpu {
            return Err("--display-widescreen auto requires a windowed GPU session".into());
        }
        Ok(())
    }
}

fn texture_pack(value: &str) -> Result<Option<String>, String> {
    if value == "off" {
        return Ok(None);
    }
    if !(1..=64).contains(&value.len())
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(
            "texture pack name must be 1–64 ASCII letters, digits, hyphens or underscores".into(),
        );
    }
    Ok(Some(value.to_owned()))
}

fn deserialize_texture_pack<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<String>, D::Error> {
    texture_pack(&String::deserialize(input)?).map_err(serde::de::Error::custom)
}

fn profile(console: Console) -> Profile {
    match console {
        Console::GameCube => Profile::GameCube,
        Console::Wii => Profile::Wii,
    }
}

impl Settings {
    fn resolved_hardware(&self, pal: bool) -> HardwareConfig {
        let mut config = self.hardware.as_ref().map_or_else(
            || HardwareConfig {
                video_mode: u8::from(pal),
                ..HardwareConfig::default()
            },
            |hardware| hardware.config.clone(),
        );
        if self.fast.play {
            if !self.hardware.as_ref().is_some_and(|hw| hw.cable_explicit) {
                config.cable_type = 1;
            }
            if !self
                .hardware
                .as_ref()
                .is_some_and(|hw| hw.progressive_explicit)
            {
                config.progressive = true;
            }
        }
        config
    }

    fn fast_selection(&self) -> FastMode {
        if self.play {
            FastMode::play_preset()
        } else {
            self.fast
        }
    }

    /// Configured banner language in the IPL.LNG order (spec 07 section 3).
    pub fn language(&self) -> Option<u8> {
        self.language
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
        Self::decode(path, &bytes)
    }

    #[cfg(feature = "window-shell")]
    fn load_with_display(path: &Path, display: bool) -> Result<Self, String> {
        if display {
            return Self::load(path);
        }
        let mut settings = preferences::read(path)?;
        alchemii_gui::display::remove_keys(&mut settings);
        let bytes = serde_json::to_vec(&settings).map_err(|error| error.to_string())?;
        Self::decode(path, &bytes)
    }

    fn decode(path: &Path, bytes: &[u8]) -> Result<Self, String> {
        let mut settings: Self = serde_json::from_slice(bytes)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        for key in settings.unknown.keys() {
            eprintln!("{}: ignoring unknown setting {key:?}", path.display());
        }
        if settings
            .scale
            .is_some_and(|scale| !(1..=4).contains(&scale))
        {
            return Err("scale must be between 1 and 4".into());
        }
        if settings
            .swing_strength
            .is_some_and(|strength| !(0.5..=2.0).contains(&strength))
        {
            return Err("swing_strength must be between 0.5 and 2".into());
        }
        if settings
            .volume
            .is_some_and(|volume| !(0.0..=1.0).contains(&volume))
        {
            return Err("volume must be between 0 and 1".into());
        }
        for image in [
            &mut settings.boot_rom,
            &mut settings.storage,
            &mut settings.dsp_irom,
            &mut settings.dsp_coefficients,
        ]
        .into_iter()
        .flatten()
        {
            *image = path.parent().unwrap_or(Path::new("")).join(&image);
        }
        Ok(settings)
    }

    /// Whether the settings request a GPU-capable native build.
    pub fn uses_gpu(&self) -> bool {
        self.gpu || matches!(self.renderer, Some(Renderer::Gpu))
    }

    pub fn config(&self, console: Console) -> Result<Config, String> {
        let mut config = Config::new(profile(console));
        config.pvr = self.pvr.unwrap_or(config.pvr);
        config.cycles_per_instruction = self
            .cycles_per_instruction
            .unwrap_or(config.cycles_per_instruction);
        config.bus_hz = self.bus_hz.unwrap_or(config.bus_hz);
        config.core_hz = self.core_hz.unwrap_or(config.core_hz);
        config.pal = self.pal.unwrap_or(config.pal);
        if config.cycles_per_instruction == 0 || config.bus_hz == 0 || config.core_hz == 0 {
            return Err("clock rates and cycle cost must be positive".into());
        }
        Ok(config)
    }
}

#[derive(Clone, Copy)]
struct RemoteExtension {
    kind: alchemii_wii::remote::ExtensionKind,
    motion_plus: bool,
    /// `--remote-N-extension` set it, so it isn't automatic (spec 06d §3).
    #[cfg(feature = "window-shell")]
    given: bool,
    /// `--remote-N-accessory passthrough`: the game uses the real Remote's own accessory.
    own_accessory: bool,
}

impl Default for RemoteExtension {
    fn default() -> Self {
        Self {
            kind: alchemii_wii::remote::ExtensionKind::Nunchuk,
            motion_plus: false,
            #[cfg(feature = "window-shell")]
            given: false,
            own_accessory: false,
        }
    }
}

fn parse_extension(
    value: Option<&str>,
) -> Result<alchemii_wii::remote::ExtensionKind, &'static str> {
    use alchemii_wii::remote::ExtensionKind;
    match value {
        Some("none") => Ok(ExtensionKind::None),
        Some("nunchuk") => Ok(ExtensionKind::Nunchuk),
        Some("classic") => Ok(ExtensionKind::Classic),
        _ => Err("extension must be none, nunchuk or classic"),
    }
}

fn configure_remotes(machine: &mut Machine, args: &Arguments) {
    for (index, extension) in args.remote_extensions.iter().enumerate() {
        machine.plug_remote_extension(index, extension.kind, extension.motion_plus);
    }
}

#[derive(Default)]
struct Arguments {
    script: Option<PathBuf>,
    storage: Option<PathBuf>,
    handover: Option<PathBuf>,
    config_path: Option<PathBuf>,
    #[cfg(feature = "window-shell")]
    default_config_path: Option<PathBuf>,
    #[cfg(feature = "window-shell")]
    display_flags: alchemii_gui::display::Values,
    #[cfg(feature = "window-shell")]
    volume_override: Option<f32>,
    #[cfg(feature = "window-shell")]
    mute_override: bool,
    #[cfg(feature = "window-shell")]
    disc_memory_override: bool,
    launched: bool,
    /// Load the game's resume state after boot (spec 06e section 5).
    resume: bool,
    /// Carry on from the newest kept place.
    resume_kept: bool,
    /// Save the resume state when the player leaves the game.
    resume_on_quit: bool,
    /// `--fresh`: never load the resume state.
    fresh: bool,
    /// Headless: save a state file after this many fields (spec 06e section 8).
    save_state_at: Option<(usize, PathBuf)>,
    /// Headless: load a state file before the first field.
    load_state: Option<PathBuf>,
    /// The verified disc or channel, for save states.
    game: Option<crate::states::GameIdentity>,
    /// Where the game's list of pipelines is kept.
    #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
    pipeline_list: Option<PathBuf>,
    window_center: Option<[f64; 2]>,
    result: Option<PathBuf>,
    audio: Option<PathBuf>,
    audio_wav: Option<PathBuf>,
    audio_output: audio::Options,
    remote_extensions: [RemoteExtension; 4],
    report: Option<PathBuf>,
    /// Add sampled PCs and recent device reads to the report. Both change how the run
    /// executes (see `report::Observations`).
    report_samples: bool,
    png: Option<PngCapture>,
    frame_hashes: bool,
    /// Headless capture keeps field numbers and times only: no readback, no digests.
    no_frame_pixels: bool,
    frames: Option<usize>,
    max_cycles: Option<u64>,
    max_host_seconds: Option<u64>,
    settings: Settings,
    fallback: bool,
    report_fallback_entries: bool,
    learn_entries: bool,
    guest_result: bool,
    headless: bool,
    stats: bool,
    report_progress: bool,
    /// Window shell: print each transport line on stdout, as the headless shell always does.
    card_paths: [Option<PathBuf>; 2],
    card_blocks: [Option<u32>; 2],
    gpu: Option<bool>,
    scale: Option<u32>,
    exact_copies: bool,
    presentation: presentation::Options,
    filter: alchemii_render::display::Options,
    explicit_filter: Option<&'static str>,
    display_widescreen: DisplayWidescreen,
    anisotropy: Option<u8>,
    msaa: Option<u32>,
    #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
    texture_game_code: Option<[u8; 4]>,
    fast: FastMode,
    record: Option<PathBuf>,
    record_input: Option<PathBuf>,
    /// Record the session for a benchmark (`play_record`).
    play_record: Option<play_record::Request>,
    script_mouse: bool,
    /// Runs the automatic pointer calibration at this field, for `--script-mouse`.
    auto_calibrate: Option<u64>,
    real_remotes: bool,
    remote_orientation: Option<motion::RemoteOrientation>,
}

impl Arguments {
    fn check_filter_target(&self, window: bool) -> Result<(), String> {
        if !window && let Some(flag) = self.explicit_filter {
            return Err(format!("{flag} requires a desktop window"));
        }
        Ok(())
    }

    /// Whether the report collects sampled PCs and recent device reads. `--learn-entries`
    /// needs the sampled PCs for its sampled-offsets file.
    fn collect_report_samples(&self) -> bool {
        self.report_samples || self.learn_entries
    }
}

struct PngCapture {
    directory: PathBuf,
    fields: Vec<u64>,
    whole_frames: bool,
}

/// Validate shell arguments and resolve the play preset's native-float build request.
pub fn play_requested(options: impl IntoIterator<Item = OsString>) -> Result<bool, String> {
    Ok(parse(options)?.fast.play)
}

/// How the menu asks a game to resume (spec 06e section 5): `on`, `kept` for the newest kept
/// place, or `fresh` to start over but still save on quit. An environment variable, because a game built before the setting existed
/// ignores it but refuses to start with an option it does not know.
pub const RESUME_ENV: &str = "ALCHEMII_AUTO_RESUME";

/// The name the menu shows for a game, for the game's own HOME. An environment variable for the
/// same reason.
pub const NAME_ENV: &str = "ALCHEMII_GAME_NAME";

/// Whether an earlier place in `game` is kept under the storage root (spec 06e section 5).
#[cfg(not(target_arch = "wasm32"))]
pub fn has_kept_place(root: &Path, game: &crate::states::GameIdentity) -> bool {
    states::Store::new(root, game.clone(), "").has_kept_place()
}

impl Arguments {
    fn launch_resume(&mut self, value: Option<&str>) {
        if let Some(value @ ("on" | "fresh" | "kept")) = value {
            self.resume_on_quit = true;
            self.fresh = value == "fresh";
            self.resume_kept = value == "kept";
            self.resume = value == "on";
        }
    }
}

fn parse(options: impl IntoIterator<Item = OsString>) -> Result<Arguments, String> {
    let mut parsed = Arguments::default();
    parsed.launch_resume(std::env::var(RESUME_ENV).ok().as_deref());
    let mut dsp_irom = None;
    let mut dsp_coefficients = None;
    let mut dsp_silent = false;
    let mut volume_override = None;
    let mut vsync = None;
    let mut display_widescreen = None;
    let mut widescreen_hud = None;
    let mut display_fit = None;
    let mut display_filter = None;
    let mut sharpness = None;
    let mut frame_pacing = None;
    let mut fast_override = None;
    let mut quantum_override = None;
    let mut texture_pack_override = None;
    let mut texture_dump_override = None;
    let mut disc_cache_mib = None;
    let mut disc_in_ram = false;
    let mut options = options.into_iter();
    while let Some(option) = options.next() {
        let mut value = || {
            options
                .next()
                .ok_or_else(|| format!("{option:?} requires a value"))
        };
        match option.to_str() {
            Some("--handover") => parsed.handover = Some(value()?.into()),
            Some("--window-center") => {
                let center: [f64; 2] = [number(&value()?)?, number(&value()?)?];
                if center.iter().any(|point| !point.is_finite()) {
                    return Err("window center coordinates must be finite".into());
                }
                parsed.window_center = Some(center);
            }
            Some("--launched") => parsed.launched = true,
            // A tile launch with auto-resume on; `--fresh` starts over but still saves on quit.
            Some("--auto-resume") => {
                parsed.resume_on_quit = true;
                parsed.resume = !parsed.fresh;
            }
            Some("--fresh") => {
                parsed.fresh = true;
                parsed.resume = false;
            }
            Some("--save-state-at") => {
                let field = number(&value()?)?;
                parsed.save_state_at = Some((field, value()?.into()));
            }
            Some("--load-state") => parsed.load_state = Some(value()?.into()),
            Some("--storage") => parsed.storage = Some(value()?.into()),
            Some("--input") => parsed.script = Some(value()?.into()),
            Some("--report") => parsed.report = Some(value()?.into()),
            Some("--report-samples") => parsed.report_samples = true,
            Some("--result") => parsed.result = Some(value()?.into()),
            Some("--audio") => parsed.audio = Some(value()?.into()),
            Some("--audio-wav") => parsed.audio_wav = Some(value()?.into()),
            Some("--audio-rate") => {
                let rate = number(&value()?)?;
                if !(1..=alchemii_audio::MAX_HOST_RATE).contains(&rate) {
                    return Err(format!(
                        "--audio-rate expects 1–{} Hz",
                        alchemii_audio::MAX_HOST_RATE
                    ));
                }
                parsed.audio_output.rate = rate;
            }
            Some("--audio-latency") => {
                let latency = number(&value()?)?;
                if !(20..=300).contains(&latency) {
                    return Err("--audio-latency expects 20–300 ms".into());
                }
                parsed.audio_output.latency = latency;
            }
            Some("--volume") => {
                let volume = number(&value()?)?;
                if !(0.0..=1.0).contains(&volume) {
                    return Err("--volume expects a number between 0 and 1".into());
                }
                volume_override = Some(volume);
            }
            Some("--mute") => parsed.audio_output.mute = true,
            Some("--no-audio") => parsed.audio_output.disabled = true,
            Some("--frame-hashes") => parsed.frame_hashes = true,
            Some("--no-frame-pixels") => parsed.no_frame_pixels = true,
            Some("--frames") => {
                parsed.frames = Some(number(&value()?)?);
            }
            Some("--max-cycles") => parsed.max_cycles = Some(number(&value()?)?),
            #[cfg(feature = "window-shell")]
            Some("--default-config") => {
                let path = PathBuf::from(value()?);
                if parsed.config_path.is_none() {
                    parsed.settings = Settings::load_with_display(&path, false)?;
                }
                parsed.default_config_path = Some(path);
            }
            Some("--config") => {
                let path = PathBuf::from(value()?);
                parsed.settings = Settings::load(&path)?;
                parsed.config_path = Some(path);
            }
            Some("--png" | "--png-frames") => {
                let directory = value()?.into();
                let fields = value()?
                    .to_str()
                    .ok_or("PNG field list must be UTF-8")?
                    .split(',')
                    .map(|field| {
                        field
                            .parse()
                            .map_err(|_| format!("invalid PNG field number {field:?}"))
                    })
                    .collect::<Result<_, _>>()?;
                parsed.png = Some(PngCapture {
                    directory,
                    fields,
                    whole_frames: option == "--png-frames",
                });
            }
            Some("--dsp-irom") => dsp_irom = Some(value()?.into()),
            Some("--dsp-coefficients") => dsp_coefficients = Some(value()?.into()),
            Some("--dsp-silent") => dsp_silent = true,
            Some("--fallback") => parsed.fallback = true,
            Some("--report-fallback-entries") => parsed.report_fallback_entries = true,
            Some("--learn-entries") => parsed.learn_entries = true,
            Some("--guest-result") => parsed.guest_result = true,
            Some("--headless") => parsed.headless = true,
            Some("--stats") => parsed.stats = true,
            Some("--card-a") => parsed.card_paths[0] = Some(value()?.into()),
            Some("--card-b") => parsed.card_paths[1] = Some(value()?.into()),
            Some("--card-a-blocks") => {
                parsed.card_blocks[0] = Some(cards::parse_blocks(&value()?)?)
            }
            Some("--card-b-blocks") => {
                parsed.card_blocks[1] = Some(cards::parse_blocks(&value()?)?)
            }
            Some("--report-progress") => parsed.report_progress = true,
            Some("--max-host-seconds") => parsed.max_host_seconds = Some(number(&value()?)?),
            Some("--renderer") => {
                parsed.gpu = Some(match value()?.to_str() {
                    Some("software") => false,
                    Some("gpu") => true,
                    _ => return Err("--renderer expects software or gpu".into()),
                })
            }
            Some("--scale") => {
                let factor = number(&value()?)?;
                if !(1..=4).contains(&factor) {
                    return Err("--scale must be between 1 and 4".into());
                }
                parsed.scale = Some(factor);
            }
            Some("--display-widescreen") => {
                display_widescreen = Some(match value()?.to_str() {
                    Some("off") => DisplayWidescreen::Off,
                    Some("aspect") => DisplayWidescreen::Aspect,
                    Some("auto") => DisplayWidescreen::Auto,
                    _ => return Err("--display-widescreen expects off, aspect or auto".into()),
                });
            }
            Some("--widescreen-hud") => {
                widescreen_hud = Some(match value()?.to_str() {
                    Some("center") => WidescreenHud::Center,
                    Some("stretch") => WidescreenHud::Stretch,
                    _ => return Err("--widescreen-hud expects center or stretch".into()),
                });
            }
            Some("--display-fit") => {
                use alchemii_render::display::Fit;
                display_fit = Some(match value()?.to_str() {
                    Some("fill") => Fit::Fill,
                    Some("whole") => Fit::Whole,
                    _ => return Err("--display-fit expects fill or whole".into()),
                });
                parsed.explicit_filter = Some("--display-fit");
            }
            Some("--display-filter") => {
                use alchemii_render::display::Filter;
                display_filter =
                    Some(match value()?.to_str() {
                        Some("nearest") => Filter::Nearest,
                        Some("bilinear") => Filter::Bilinear,
                        Some("sharp-bilinear") => Filter::SharpBilinear,
                        Some("spatial") => Filter::Spatial,
                        _ => return Err(
                            "--display-filter expects nearest, bilinear, sharp-bilinear or spatial"
                                .into(),
                        ),
                    });
                parsed.explicit_filter = Some("--display-filter");
            }
            Some("--sharpness") => {
                let strength = number(&value()?)?;
                if !valid_sharpness(strength) {
                    return Err("--sharpness expects a number from 0 through 1".into());
                }
                sharpness = Some(strength);
                parsed.explicit_filter = Some("--sharpness");
            }
            Some("--vsync") => {
                vsync = Some(match value()?.to_str() {
                    Some("default") => presentation::Vsync::Default,
                    Some("on") => presentation::Vsync::On,
                    Some("off") => presentation::Vsync::Off,
                    _ => return Err("--vsync expects default, on or off".into()),
                });
            }
            Some("--frame-pacing") => {
                frame_pacing = Some(match value()?.to_str() {
                    Some("default") => presentation::FramePacing::Default,
                    Some("guest") => presentation::FramePacing::Guest,
                    Some("immediate") => presentation::FramePacing::Immediate,
                    _ => return Err("--frame-pacing expects default, guest or immediate".into()),
                });
            }
            Some("--exact-copies") => parsed.exact_copies = true,
            Some("--disc-cache-mib") => disc_cache_mib = Some(number(&value()?)?),
            Some("--disc-in-ram") => disc_in_ram = true,
            Some("--anisotropy") => parsed.anisotropy = Some(anisotropy_level(number(&value()?)?)?),
            Some("--msaa") => parsed.msaa = Some(msaa_count(number(&value()?)?)?),
            Some("--texture-pack") => {
                texture_pack_override = Some(texture_pack(
                    value()?
                        .to_str()
                        .ok_or("expected an ASCII texture pack name")?,
                )?);
            }
            Some("--texture-dump") => {
                texture_dump_override = Some(match value()?.to_str() {
                    Some("on") => true,
                    Some("off") => false,
                    _ => return Err("--texture-dump expects on or off".into()),
                });
            }
            Some("--play") => fast_override = Some(FastMode::play_preset()),
            Some("--fast") => fast_override = Some(FastMode::preset()),
            Some(flag) if flag.starts_with("--fast=") => {
                fast_override = Some(FastMode::from_names(flag["--fast=".len()..].split(','))?);
            }
            Some("--fast-dsp-quantum") => {
                let ms = number(&value()?)
                    .ok()
                    .filter(|&ms| valid_quantum(ms))
                    .ok_or("--fast-dsp-quantum expects positive finite milliseconds")?;
                quantum_override = Some(ms);
            }
            Some("--record-render") => parsed.record = Some(recording::path(value()?)?),
            Some("--script-mouse") => parsed.script_mouse = true,
            Some("--auto-calibrate-at") => {
                parsed.script_mouse = true;
                parsed.auto_calibrate = Some(number(&value()?)?);
            }
            Some("--record-input") => parsed.record_input = Some(value()?.into()),
            Some("--real-remotes") => parsed.real_remotes = true,
            Some("--remote-orientation") => {
                parsed.remote_orientation = Some(match value()?.to_str() {
                    Some("upright") => motion::RemoteOrientation::Upright,
                    Some("sideways") => motion::RemoteOrientation::Sideways,
                    _ => return Err("--remote-orientation expects upright or sideways".into()),
                });
            }
            Some(o) if o.starts_with("--remote-") => {
                let (index, setting) = o["--remote-".len()..].split_once('-').ok_or(
                    "expected --remote-N-extension, --remote-N-motion-plus or --remote-N-accessory",
                )?;
                let index = index
                    .parse::<usize>()
                    .ok()
                    .filter(|n| (1..=4).contains(n))
                    .ok_or("remote number must be between 1 and 4")?;
                let remote = &mut parsed.remote_extensions[index - 1];
                match setting {
                    "extension" => {
                        remote.kind = parse_extension(value()?.to_str())?;
                        #[cfg(feature = "window-shell")]
                        {
                            remote.given = true;
                        }
                    }
                    "motion-plus" => remote.motion_plus = true,
                    "accessory" => {
                        remote.own_accessory = match value()?.to_str() {
                            Some("passthrough") => true,
                            Some("emulated") => false,
                            _ => {
                                return Err(
                                    "--remote-N-accessory expects passthrough or emulated".into()
                                );
                            }
                        };
                    }
                    _ => return Err(format!("unknown runtime option {option:?}")),
                }
            }
            _ => return Err(format!("unknown runtime option {option:?}")),
        }
    }
    if vsync == Some(presentation::Vsync::On)
        && frame_pacing == Some(presentation::FramePacing::Immediate)
    {
        return Err("--frame-pacing immediate conflicts with --vsync on".into());
    }
    if parsed.no_frame_pixels && (parsed.frame_hashes || parsed.png.is_some()) {
        return Err("--no-frame-pixels conflicts with --frame-hashes and --png".into());
    }
    #[cfg(feature = "window-shell")]
    {
        use serde_json::json;
        parsed.display_flags = [
            (
                "renderer",
                parsed
                    .gpu
                    .map(|gpu| json!(if gpu { "gpu" } else { "software" })),
            ),
            ("scale", parsed.scale.map(|value| json!(value))),
            ("msaa", parsed.msaa.map(|value| json!(value))),
            ("anisotropy", parsed.anisotropy.map(|value| json!(value))),
            (
                "display_widescreen",
                display_widescreen.map(|value| json!(value)),
            ),
            ("widescreen_hud", widescreen_hud.map(|value| json!(value))),
            ("display_fit", display_fit.map(|value| json!(value))),
            ("display_filter", display_filter.map(|value| json!(value))),
            ("sharpness", sharpness.map(|value| json!(value))),
            ("vsync", vsync.map(|value| json!(value))),
            ("frame_pacing", frame_pacing.map(|value| json!(value))),
            (
                "texture_pack",
                texture_pack_override
                    .as_ref()
                    .map(|value| json!(value.as_deref().unwrap_or("off"))),
            ),
            (
                "texture_dump",
                texture_dump_override.map(|value| json!(value)),
            ),
        ]
        .into_iter()
        .filter_map(|(key, value)| value.map(|value| (key.into(), value)))
        .collect();
    }
    parsed.display_widescreen = display_widescreen.unwrap_or(parsed.settings.display_widescreen);
    parsed.settings.widescreen_hud = widescreen_hud.unwrap_or(parsed.settings.widescreen_hud);
    parsed.filter = alchemii_render::display::Options {
        filter: display_filter.unwrap_or(parsed.settings.display_filter),
        sharpness: sharpness
            .or(parsed.settings.sharpness)
            .map_or(alchemii_render::display::DEFAULT_SHARPNESS, |v| v as f32),
        fit: display_fit.unwrap_or(parsed.settings.display_fit),
    };
    parsed.presentation = presentation::Options {
        vsync: vsync.unwrap_or(parsed.settings.vsync),
        pacing: frame_pacing.unwrap_or(parsed.settings.frame_pacing),
    };

    parsed.fast = fast_override.unwrap_or_else(|| parsed.settings.fast_selection());
    if let Some(ms) = quantum_override.or(parsed.settings.fast_dsp_quantum) {
        parsed.fast.dsp_quantum_ms = ms;
    }
    #[cfg(feature = "window-shell")]
    {
        parsed.volume_override = volume_override;
        parsed.mute_override = parsed.audio_output.mute;
    }
    parsed.audio_output.volume = volume_override.or(parsed.settings.volume).unwrap_or(1.0);
    parsed.audio_output.mute |= parsed.settings.mute;
    parsed.gpu = parsed.gpu.or(parsed
        .settings
        .renderer
        .map(|renderer| matches!(renderer, Renderer::Gpu)));
    if parsed.gpu != Some(false) {
        parsed.scale = parsed.scale.or(parsed.settings.scale);
    }
    parsed.anisotropy = parsed.anisotropy.or(parsed.settings.anisotropy);
    parsed.msaa = parsed.msaa.or(parsed.settings.msaa);
    if let Some(pack) = texture_pack_override {
        parsed.settings.texture_pack = pack;
    }
    if let Some(dump) = texture_dump_override {
        parsed.settings.texture_dump = dump;
    }
    #[cfg(feature = "window-shell")]
    {
        parsed.disc_memory_override = disc_cache_mib.is_some() || disc_in_ram;
    }
    parsed.settings.disc_cache_mib = disc_cache_mib.or(parsed.settings.disc_cache_mib);
    parsed.settings.disc_in_ram |= disc_in_ram;
    parsed.settings.dsp_irom = dsp_irom.or(parsed.settings.dsp_irom);
    parsed.settings.dsp_coefficients = dsp_coefficients.or(parsed.settings.dsp_coefficients);
    parsed.settings.dsp_silent |= dsp_silent;
    if parsed.fast.audio && parsed.settings.dsp_silent {
        return Err("fast mode audio conflicts with --dsp-silent".into());
    }
    if parsed.fast.play_audio && parsed.settings.dsp_silent {
        return Err("fast mode play-audio conflicts with --dsp-silent".into());
    }
    parsed.settings.fast = parsed.fast;
    if parsed.storage.is_none() {
        parsed.storage = parsed.settings.storage.take();
    }
    parsed.settings.real_remotes |= parsed.real_remotes;
    if let Some(orientation) = parsed.remote_orientation {
        parsed.settings.remote_orientation = orientation;
    }
    Ok(parsed)
}

fn dsp_image(path: Option<&Path>, name: &str, words: usize) -> Result<Option<Vec<u16>>, String> {
    let Some(path) = path else { return Ok(None) };
    let bytes = std::fs::read(path).map_err(|error| format!("DSP {name}: {error}"))?;
    if bytes.len() != words * 2 {
        return Err(format!("DSP {name}: expected {words} big-endian words"));
    }
    Ok(Some(
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_be_bytes)
            .collect(),
    ))
}

fn number<T: std::str::FromStr>(value: &std::ffi::OsStr) -> Result<T, String> {
    value
        .to_str()
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| format!("invalid numeric value {value:?}"))
}

fn anisotropy_level(level: u8) -> Result<u8, &'static str> {
    matches!(level, 1 | 2 | 4 | 8 | 16)
        .then_some(level)
        .ok_or("--anisotropy expects 1, 2, 4, 8 or 16")
}

fn msaa_count(count: u32) -> Result<u32, &'static str> {
    matches!(count, 1 | 2 | 4 | 8)
        .then_some(count)
        .ok_or("--msaa expects 1, 2, 4 or 8")
}

fn deserialize_anisotropy<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<u8>, D::Error> {
    anisotropy_level(u8::deserialize(de)?)
        .map(Some)
        .map_err(serde::de::Error::custom)
}

fn deserialize_msaa<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<u32>, D::Error> {
    msaa_count(u32::deserialize(de)?)
        .map(Some)
        .map_err(serde::de::Error::custom)
}

/// The game library this process plays (spec 01b); unset in a standalone game.
static ARTIFACT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

#[cfg(all(unix, feature = "play-v2"))]
pub(crate) fn set_artifact(library: PathBuf) {
    let _ = ARTIFACT.set(library);
}

/// The file that holds the game's translated code: its library, or this executable.
fn artifact() -> std::io::Result<PathBuf> {
    ARTIFACT
        .get()
        .map_or_else(std::env::current_exe, |path| Ok(path.clone()))
}

/// Runs the native shell and returns its process status (spec 07 section 2).
pub fn run(
    path: &Path,
    expected: &DiscIdentity,
    table: &'static RuntimeTable,
    config: Config,
    options: impl IntoIterator<Item = OsString>,
    desktop: bool,
) -> Result<u8, String> {
    run_with(
        path,
        expected,
        &session::NativeGuest(table),
        config,
        options,
        desktop,
    )
}

/// [`run`] for any kind of machine: the executable's own code, or a game module the wasm host
/// runs (docs/wasm-host-abi.md).
pub fn run_with<G: session::Guest>(
    path: &Path,
    expected: &DiscIdentity,
    guest: &G,
    config: Config,
    options: impl IntoIterator<Item = OsString>,
    desktop: bool,
) -> Result<u8, String> {
    // Before anything opens the disc or a GPU: warm the page cache with this executable.
    #[cfg(all(unix, not(target_arch = "wasm32")))]
    prefetch::start();
    // Before any window library, so the writer sees SIGINT and SIGTERM first.
    save_writer::start();
    let options: Vec<_> = options.into_iter().collect();
    #[cfg(feature = "window-shell")]
    let default_config = if desktop
        && !options
            .iter()
            .any(|arg| arg == "--config" || arg == "--default-config")
    {
        let path = default_storage_path()?.join("config.json");
        vec![OsString::from("--default-config"), path.into_os_string()]
    } else {
        Vec::new()
    };
    #[cfg(not(feature = "window-shell"))]
    let default_config: Vec<OsString> = Vec::new();
    let mut args = parse(default_config.into_iter().chain(options.iter().cloned()))?;
    args.play_record = play_record::Request::from_environment(path);
    if args.play_record.is_some() {
        // From power-on, whatever else was asked.
        args.fresh = true;
        args.resume = false;
        args.resume_kept = false;
        if args.load_state.is_some() || args.record_input.is_some() {
            return Err("a recording starts at power-on and writes its own input".into());
        }
    }
    let window = desktop && !args.headless && cfg!(feature = "window-shell");
    args.check_filter_target(window)?;
    if !window {
        args.presentation.validate()?;
        args.presentation.check_target(window)?;
        if args.settings.gpu && args.gpu.is_none() {
            args.gpu = Some(true);
        }
        let gpu_available = cfg!(all(feature = "gpu", not(target_arch = "wasm32")));
        let selected_gpu = args.gpu.unwrap_or(desktop && gpu_available);
        args.display_widescreen.check_target(window, selected_gpu)?;
        if selected_gpu && !gpu_available {
            return Err("GPU mode requires a build with --gpu".into());
        }
        if !selected_gpu && (args.scale.is_some() || args.exact_copies) {
            return Err("--scale and --exact-copies require --renderer gpu".into());
        }
        if (args.anisotropy.unwrap_or(1) > 1 || args.msaa.unwrap_or(1) > 1)
            && (!window || !selected_gpu)
        {
            return Err(
                "--anisotropy and --msaa require a windowed GPU session when enabled".into(),
            );
        }
        if args.settings.texture_pack.is_some() && !(window && selected_gpu) {
            return Err("--texture-pack requires a windowed GPU session".into());
        }
        if args.settings.texture_dump && !selected_gpu {
            return Err("--texture-dump requires a GPU session".into());
        }
    }
    let mut disc = Disc::open(path).map_err(|error| {
        let cause = if path.exists() {
            ending::Cause::SourceUnreadable
        } else {
            ending::Cause::SourceMissing
        };
        let error = format!("{}: {error}", path.display());
        ending::trouble(cause, &error);
        error
    })?;
    insert_disc(&mut disc);
    #[cfg(not(target_arch = "wasm32"))]
    let print_stats = args.stats;
    #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
    {
        args.texture_game_code = if let Some(channel) = &disc.channel {
            Some((channel.title as u32).to_be_bytes())
        } else {
            disc.identity
                .identifier
                .as_bytes()
                .get(..4)
                .and_then(|bytes| bytes.try_into().ok())
        };
    }
    let actual = &disc.identity;
    let hash = executable_hash(&disc);
    if actual.identifier != expected.identifier
        || actual.disc_number != expected.number
        || actual.revision != expected.revision
        || hash != expected.dol_hash
    {
        let changed = |error: String| {
            ending::trouble(ending::Cause::SourceChanged, &error);
            Err(error)
        };
        if disc.channel.is_some() || expected.identifier.len() == 16 {
            return changed(format!(
                "channel mismatch: expected title {} DOL {:02x?}, found {} DOL {:02x?}",
                expected.identifier, expected.dol_hash, actual.identifier, hash
            ));
        }
        return changed(format!(
            "disc mismatch: expected {} disc {} revision {} DOL {:02x?}, found {} disc {} revision {} DOL {:02x?}",
            expected.identifier,
            expected.number,
            expected.revision,
            expected.dol_hash,
            actual.identifier,
            actual.disc_number,
            actual.revision,
            hash
        ));
    }
    args.game = Some(crate::states::GameIdentity::new(
        expected.identifier,
        expected.number,
        expected.revision,
        &expected.dol_hash,
    ));
    // The read profile lives in the storage area: the desktop shell's, or one a headless run
    // names, so tests and measurements never write to the per-user area by default.
    #[cfg(not(target_arch = "wasm32"))]
    let kept = args.game.as_ref().and_then(|game| {
        let root = match &args.storage {
            Some(root) => root.clone(),
            None if desktop => default_storage_path().ok()?,
            None => return None,
        };
        Some((root, game.clone()))
    });
    #[cfg(not(target_arch = "wasm32"))]
    let disc_profile = kept
        .as_ref()
        .map(|(root, game)| disc_cache::profile_path(root, game));
    #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
    {
        args.pipeline_list = kept
            .as_ref()
            .map(|(root, game)| pipeline_list::path(root, game));
    }
    #[cfg(not(target_arch = "wasm32"))]
    disc_cache::enable(
        &mut disc,
        path,
        args.settings.disc_cache_mib,
        args.settings.disc_in_ram,
        disc_profile.as_deref(),
        guest.reads_disc_image(),
    );
    #[cfg_attr(not(feature = "window-shell"), expect(unused_mut))]
    let mut hardware = args.settings.resolved_hardware(config.pal);
    #[cfg(feature = "window-shell")]
    {
        let recorded = args.record_input.is_some() || args.play_record.is_some();
        hardware.clock_start = console_clock::start(
            hardware.clock_start,
            desktop && !recorded,
            console_clock::now,
        );
    }
    let rom = args
        .settings
        .boot_rom
        .as_ref()
        .map(std::fs::read)
        .transpose()
        .map_err(|error| format!("boot ROM: {error}"))?
        .unwrap_or_default();

    if args.report_samples && args.report.is_none() {
        return Err("--report-samples requires --report".into());
    }
    if desktop && args.report_progress {
        return Err("--report-progress requires the headless shell".into());
    }
    if desktop && args.max_host_seconds.is_some() {
        return Err("--max-host-seconds requires the headless shell".into());
    }
    if desktop && args.fast.is_off() && !cfg!(feature = "fast-float") && args.report.is_some() {
        return Err("--report requires the headless shell".into());
    }
    if desktop && args.headless {
        return Err("headless capture requires a build without --desktop".into());
    }
    if desktop && (args.save_state_at.is_some() || args.load_state.is_some()) {
        return Err("--save-state-at and --load-state require the headless shell".into());
    }
    let root = args.storage.clone();
    let handover = args.handover.clone();
    let config_path = args.config_path.clone();
    let real_remotes = args.real_remotes;
    let requested = if desktop {
        #[cfg(feature = "window-shell")]
        {
            let outcome = window::run(&mut disc, config, guest, hardware, rom, args)?;
            outcome.title
        }
        #[cfg(not(feature = "window-shell"))]
        return Err("the desktop shell requires a build with --desktop".into());
    } else {
        if args.settings.keyboard.is_some()
            || args.settings.controller.is_some()
            || args.settings.controller_slots.is_some()
            || args.settings.real_remotes
        {
            return Err(
                "keyboard, controller mappings and --real-remotes require the desktop shell".into(),
            );
        }
        let table = guest
            .table()
            .ok_or("headless runs need a build with translated code")?;
        capture::run(&mut disc, config, table, hardware, rom, args)?
    };
    trace_handoff("window closed");
    io_trace::finish();
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(profile) = &disc_profile {
        disc_cache::save(&disc, profile);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if print_stats && let Some(stats) = disc.cache_stats() {
        eprintln!(
            "disc_cache hits={} waits={} misses={} prefetched={} warmed={} evicted={} bytes={} stall_ms={:.1}",
            stats.hits,
            stats.waits,
            stats.misses,
            stats.prefetched,
            stats.warmed,
            stats.evicted,
            stats.bytes,
            stats.stall_ns as f64 / 1e6
        );
    }
    // Every save is on disk before another title or the launcher reads the storage area.
    save_writer::flush()?;
    trace_handoff("saves written");
    // Asked to end, not to go anywhere.
    if let Some(status) = ending::status() {
        return Ok(status);
    }
    match requested {
        Some(title) => launch::finish(
            title,
            root.as_deref(),
            handover.as_deref(),
            config_path.as_deref(),
            real_remotes,
        ),
        None => Ok(0),
    }
}

/// Initializes the low-memory hand-over fields for a Wii title (spec 07 section 2).
fn launched_boot(machine: &mut Machine) -> Result<(), String> {
    if machine.config.profile == Profile::Wii {
        machine.write_physical(0x3186, &[0])?;
        machine.write_physical(0x318c, &[0; 8])?;
    }
    Ok(())
}

fn complete(
    machine: &mut Machine,
    disc: &mut Disc,
    request: crate::ReadRequest,
) -> Result<(), String> {
    let span = io_trace::start();
    #[cfg(not(target_arch = "wasm32"))]
    disc.set_guest_time(machine.time);
    let mut bytes = vec![0; request.size as usize];
    let result = disc
        .read(request.offset, &mut bytes)
        .map(|()| bytes.as_slice())
        .map_err(|error| error.to_string());
    span.end(
        io_trace::Kind::Disc,
        request.offset,
        u64::from(request.size),
    );
    machine.complete_read(result)
}

fn complete_wii_reads(machine: &mut Machine, disc: &mut Disc) -> Result<(), String> {
    let requests: Vec<_> = machine
        .wii_reads()
        .map(|(id, read)| (id, read.clone()))
        .collect();
    for (id, read) in requests {
        let span = io_trace::start();
        #[cfg(not(target_arch = "wasm32"))]
        disc.set_guest_time(machine.time);
        let mut bytes = vec![0; read.size as usize];
        let data = match read.source {
            wii::DiscSource::Raw => {
                disc.read_wii_unencrypted(read.offset, &mut bytes);
                Some(bytes)
            }
            wii::DiscSource::Partition(partition) => disc
                .read_wii_partition(partition, read.offset, &mut bytes)
                .ok()
                .map(|()| bytes),
        };
        span.end(io_trace::Kind::Wii, read.offset, u64::from(read.size));
        machine.complete_wii_read(id, data)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_from_a_newer_menu_are_ignored() {
        let settings: Settings = serde_json::from_str(
            r#"{"volume":0.5,"auto_resume":false,"from_the_future":[1],
                "dsu_server":{"enabled":true,"lan":true}}"#,
        )
        .unwrap();
        assert_eq!(settings.volume, Some(0.5));
        assert!(settings.unknown.keys().eq(["from_the_future"]));
    }

    #[test]
    fn launch_resume_matches_the_options() {
        let state = |value| {
            let mut args = Arguments::default();
            args.launch_resume(value);
            (args.resume_on_quit, args.resume, args.fresh)
        };
        assert_eq!(state(None), (false, false, false));
        assert_eq!(state(Some("other")), (false, false, false));
        for (value, options) in [
            ("on", &["--auto-resume"][..]),
            ("fresh", &["--auto-resume", "--fresh"][..]),
        ] {
            let args = parse(options.iter().map(OsString::from)).unwrap();
            assert_eq!(
                state(Some(value)),
                (args.resume_on_quit, args.resume, args.fresh)
            );
        }
    }

    #[test]
    fn aspect_options_merge_from_settings_and_allow_cli_off() {
        let path = std::env::temp_dir().join(format!(
            "alchemii-display-aspect-{}.json",
            std::process::id()
        ));
        std::fs::write(
            &path,
            r#"{"widescreen":true,"display_widescreen":"aspect","widescreen_hud":"stretch"}"#,
        )
        .unwrap();
        let path = path.to_str().unwrap();
        let args = parse(["--config", path].map(OsString::from)).unwrap();
        assert_eq!(args.display_widescreen, DisplayWidescreen::Aspect);
        assert_eq!(args.settings.widescreen_hud, WidescreenHud::Stretch);
        assert_eq!(args.settings.widescreen, Some(true));
        assert!(args.display_widescreen.check_target(true, false).is_ok());
        assert!(args.display_widescreen.check_target(false, false).is_err());
        let args = parse(
            [
                "--display-widescreen",
                "off",
                "--widescreen-hud",
                "center",
                "--config",
                path,
            ]
            .map(OsString::from),
        )
        .unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(args.display_widescreen.check_target(false, false).is_ok());
        assert_eq!(args.settings.widescreen_hud, WidescreenHud::Center);
        assert_eq!(args.settings.widescreen, Some(true));
        let auto = parse(["--display-widescreen", "auto"].map(OsString::from)).unwrap();
        assert!(auto.display_widescreen.check_target(true, true).is_ok());
        assert!(auto.display_widescreen.check_target(true, false).is_err());
        assert!(auto.display_widescreen.check_target(false, true).is_err());
        for flags in [
            &["--display-widescreen"][..],
            &["--display-widescreen", "wide"],
            &["--widescreen-hud", "off"],
        ] {
            assert!(parse(flags.iter().map(OsString::from)).is_err());
        }
    }

    #[test]
    fn final_picture_flags_validate_and_require_a_window() {
        use alchemii_render::display::{Filter, Fit, Options};
        let args = |flags: &[&str]| parse(flags.iter().map(OsString::from));
        assert_eq!(args(&[]).unwrap().filter, Options::default());
        let selected = args(&["--display-filter", "spatial", "--sharpness", "0.25"]).unwrap();
        assert_eq!(
            selected.filter,
            Options {
                filter: Filter::Spatial,
                sharpness: 0.25,
                fit: Fit::Fill,
            }
        );
        assert!(selected.check_filter_target(true).is_ok());
        assert!(selected.check_filter_target(false).is_err());
        for strength in ["NaN", "inf", "-0.000001", "1.00000001", "sharp"] {
            assert!(args(&["--display-filter", "nearest", "--sharpness", strength]).is_err());
        }
        assert!(args(&["--display-filter", "automatic"]).is_err());
        for invalid in ["null", "true", "\"0.5\"", "1.1"] {
            assert!(
                serde_json::from_str::<Settings>(&format!(r#"{{"sharpness":{invalid}}}"#)).is_err()
            );
        }
    }

    #[test]
    fn presentation_options_merge_and_validate() {
        let arguments = |flags: &[&str]| parse(flags.iter().map(OsString::from));
        let path =
            std::env::temp_dir().join(format!("alchemii-presentation-{}.json", std::process::id()));
        std::fs::write(&path, r#"{"vsync":"on","frame_pacing":"guest"}"#).unwrap();
        let path = path.to_str().unwrap();
        let args = arguments(&["--config", path]).unwrap();
        assert_eq!(args.presentation.vsync, presentation::Vsync::On);
        assert_eq!(args.presentation.pacing, presentation::FramePacing::Guest);
        assert!(args.presentation.check_target(false).is_err());
        assert!(
            arguments(&["--frame-pacing", "immediate", "--config", path])
                .unwrap()
                .presentation
                .validate()
                .is_err()
        );
        let args = arguments(&[
            "--vsync",
            "default",
            "--config",
            path,
            "--frame-pacing",
            "default",
        ])
        .unwrap();
        assert!(args.presentation.check_target(false).is_ok());
        std::fs::remove_file(path).unwrap();
        for flags in [
            &["--frame-pacing", "fast"][..],
            &["--frame-pacing"],
            &["--vsync", "auto"],
            &["--vsync"],
        ] {
            assert!(arguments(flags).is_err());
        }
        for json in [r#"{"vsync":true}"#, r#"{"frame_pacing":"fast"}"#] {
            assert!(serde_json::from_str::<Settings>(json).is_err());
        }
    }

    #[test]
    fn display_cli_values_override_numeric_settings_even_when_disabled() {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("alchemii-display-{nonce}.json"));
        std::fs::write(&path, r#"{"anisotropy":16,"msaa":4}"#).unwrap();
        let config = ["--config".into(), path.clone().into_os_string()];
        let enabled = parse(config.clone()).unwrap();
        assert_eq!((enabled.anisotropy, enabled.msaa), (Some(16), Some(4)));
        let flags = ["--anisotropy", "1", "--msaa", "1"].map(OsString::from);
        let disabled = parse(flags.into_iter().chain(config)).unwrap();
        assert_eq!((disabled.anisotropy, disabled.msaa), (Some(1), Some(1)));
        assert!(disabled.fast.is_off());
        std::fs::remove_file(&path).unwrap();

        for invalid in [
            r#"{"anisotropy":"4"}"#,
            r#"{"anisotropy":3}"#,
            r#"{"msaa":16}"#,
        ] {
            assert!(serde_json::from_str::<Settings>(invalid).is_err());
        }
        assert!(parse(["--anisotropy", "3"].map(OsString::from)).is_err());
        assert!(parse(["--msaa", "16"].map(OsString::from)).is_err());
    }

    #[test]
    fn texture_flags_override_settings_in_either_argument_order() {
        let config = std::env::temp_dir().join(format!(
            "alchemii-texture-config-{}.json",
            std::process::id()
        ));
        std::fs::write(
            &config,
            r#"{"texture_pack":"Fixture-1","texture_dump":true}"#,
        )
        .unwrap();
        let path = config.to_str().unwrap();
        let args = parse(["--config", path].map(OsString::from)).unwrap();
        assert_eq!(args.settings.texture_pack.as_deref(), Some("Fixture-1"));
        assert!(args.settings.texture_dump);
        for flags in [
            [
                "--config",
                path,
                "--texture-pack",
                "off",
                "--texture-dump",
                "off",
            ],
            [
                "--texture-pack",
                "off",
                "--texture-dump",
                "off",
                "--config",
                path,
            ],
        ] {
            let args = parse(flags.map(OsString::from)).unwrap();
            assert!(args.settings.texture_pack.is_none());
            assert!(!args.settings.texture_dump);
        }
        assert!(parse(["--texture-dump", "true"].map(OsString::from)).is_err());
        for invalid in ["", "../Fixture", "pack.v1", "é"] {
            assert!(parse(["--texture-pack", invalid].map(OsString::from)).is_err());
        }
        assert!(serde_json::from_str::<Settings>(r#"{"texture_dump":"on"}"#).is_err());
        std::fs::remove_file(config).unwrap();
    }

    #[test]
    fn fast_flags_accept_subsets_and_independent_quantum() {
        let options = |flags: &[&str]| parse(flags.iter().map(OsString::from)).ok().unwrap().fast;

        assert!(options(&[]).is_off());
        assert!(!options(&["--fast"]).audio);
        let audio = options(&["--fast=audio"]);
        assert!(audio.audio && !(audio.depth || audio.idle || audio.dsp));
        let combined = options(&["--fast=depth,idle,audio"]);
        assert!(combined.audio && combined.depth && combined.idle);
        assert_eq!(options(&["--fast"]), options(&["--fast=depth,idle"]));
        assert_eq!(
            options(&["--fast=depth,idle,dsp"]),
            FastMode {
                dsp: true,
                ..FastMode::preset()
            }
        );
        assert_eq!(
            options(&["--fast=depth"]),
            FastMode {
                depth: true,
                ..FastMode::default()
            }
        );
        let mode = options(&["--fast-dsp-quantum", "0.125", "--fast=dsp,depth"]);
        assert!(mode.depth && mode.dsp && !mode.idle);
        assert_eq!(mode.dsp_quantum_ms, 0.125);
        let mode = options(&["--fast-dsp-quantum", "1"]);
        assert!(mode.is_off());
        assert_eq!(mode.dsp_quantum_ms, 1.0);
        assert_eq!(FastMode::default().dsp_quantum_ms, 0.5);
    }

    #[test]
    fn play_preset_resolves_options_and_conflicts() {
        let play = parse(["--play".into()]).unwrap().fast;
        assert_eq!(play, parse(["--fast=play".into()]).unwrap().fast);
        assert!(play.play && play.play_audio && play.play_mem && play.transform);
        let names = play.resolved_names();
        for option in ["leaf-depth", "quiet-nan-widen"] {
            assert_eq!(names.contains(&option), !cfg!(target_arch = "wasm32"));
        }
        assert_eq!(
            play.jit,
            cfg!(all(
                target_arch = "aarch64",
                any(target_os = "linux", target_os = "macos")
            ))
        );
        assert!(!play_requested(["--play".into(), "--fast".into()]).unwrap());
        assert!(play_requested(["--fast".into(), "--play".into()]).unwrap());
        for flag in [
            "--fast=play,idle",
            "--fast=idle,play",
            "--fast=play,-float",
            "--fast=play,play",
        ] {
            assert!(parse([flag.into()]).is_err());
        }
        assert!(parse(["--play".into(), "--dsp-silent".into()]).is_err());
    }

    #[test]
    fn fast_flags_reject_empty_unknown_and_invalid_values() {
        for (flag, message) in [
            ("--fast=", "non-empty option names"),
            ("--fast=depth,", "non-empty option names"),
            ("--fast=idle,,dsp", "non-empty option names"),
            ("--fast=depth,unknown", "unknown fast mode option"),
            ("--fast=audio,dsp", "audio conflicts with fast mode dsp"),
        ] {
            let error = parse([flag.into()]).err().unwrap();
            assert!(error.contains(message), "{flag}: {error}");
        }
        for ms in ["0", "-1", "NaN", "inf", "-inf", "1e999", "nope"] {
            let error = parse(["--fast-dsp-quantum".into(), ms.into()])
                .err()
                .unwrap();
            assert!(
                error.contains("positive finite milliseconds"),
                "{ms}: {error}"
            );
        }
        let error = parse(["--fast-dsp-quantum".into()]).err().unwrap();
        assert!(error.contains("requires a value"));
        let error = parse(["--dsp-silent".into(), "--fast=audio".into()])
            .err()
            .unwrap();
        assert!(error.contains("conflicts with --dsp-silent"));
    }

    #[test]
    fn fast_settings_accept_booleans_strings_and_lists() {
        let settings = |json| serde_json::from_str::<Settings>(json).unwrap();
        assert!(settings("{}").fast.is_off());
        assert!(settings(r#"{"fast":false}"#).fast.is_off());
        assert_eq!(
            settings(r#"{"fast":true}"#).fast,
            settings(r#"{"fast":["depth","idle"]}"#).fast,
        );
        assert_eq!(
            settings(r#"{"fast":"depth,idle"}"#).fast,
            settings(r#"{"fast":["depth","idle"]}"#).fast,
        );
        assert!(settings(r#"{"fast":["audio","idle"]}"#).fast.audio);
        assert!(!settings(r#"{"fast":true}"#).fast.audio);
        let configured = settings(r#"{"fast":["depth"],"fast_dsp_quantum":0.25}"#);
        assert!(configured.fast.depth && !configured.fast.idle && !configured.fast.dsp);
        assert_eq!(configured.fast_dsp_quantum, Some(0.25));

        for json in [
            r#"{"fast":[]}"#,
            r#"{"fast":["depth",""]}"#,
            r#"{"fast":["depth","unknown"]}"#,
            r#"{"fast":"audio,dsp"}"#,
            r#"{"fast":""}"#,
            r#"{"fast_dsp_quantum":0}"#,
            r#"{"fast_dsp_quantum":-1}"#,
            r#"{"fast_dsp_quantum":1e999}"#,
        ] {
            assert!(serde_json::from_str::<Settings>(json).is_err(), "{json}");
        }
    }

    #[test]
    fn channel_boot_sets_low_memory_and_installs_content() {
        use alchemii_disc::{Wad, WadContent};
        use alchemii_wii::storage::Change;

        const TITLE: u64 = 0x0001_0002_5445_5354;
        const ENTRY: u32 = 0x8000_4000;
        let mut dol = vec![0; 0x104];
        for (offset, value) in [
            (0, 0x100u32),
            (0x48, ENTRY),
            (0x90, 4),
            (0xe0, ENTRY),
            (0x100, 0x4800_0000),
        ] {
            dol[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
        }
        let mut disc = Disc::from_wad(Wad {
            title: TITLE,
            group: *b"01",
            ios_number: 42,
            metadata: vec![0; 0x1e4],
            ticket: vec![0; 0x2a4],
            contents: vec![WadContent {
                id: 5,
                index: 1,
                shared: false,
                sha1: [0; 20],
                bytes: dol.clone(),
            }],
            footer: Vec::new(),
        })
        .unwrap();

        struct EmptyHost;
        impl Host for EmptyHost {}

        let config = Config::new(Profile::Wii);
        let mut machine = boot(
            &mut disc,
            config,
            HardwareConfig::default(),
            Vec::new(),
            EmptyHost,
        )
        .unwrap();
        assert_eq!(machine.cpu.pc, ENTRY);
        assert_eq!(machine.ram(0, 6).unwrap(), b"TEST01");
        assert_eq!(machine.ram(6, 0x1a).unwrap(), &[0; 0x1a]);
        assert_eq!(machine.ram(0x4000, 4).unwrap(), &dol[0x100..]);
        for (address, value) in [
            (0x20, 0x0d15_ea5eu32),
            (0x34, 0x8180_0000),
            (0x38, 0),
            (0x3c, 0),
            (0xf4, 0),
            (0x3110, 0x8180_0000),
            (0x3140, 0x002a_1920),
            (0x3188, 0x002a_1920),
        ] {
            assert_eq!(machine.ram(address, 4).unwrap(), value.to_be_bytes());
        }
        assert_eq!(machine.ram(0x315c, 1).unwrap(), &[0x80]);
        assert_eq!(machine.ram(0x3180, 5).unwrap(), b"TEST\x81");
        assert!(
            machine
                .wii_storage_changes(false)
                .into_iter()
                .any(|change| {
                    matches!(change, Change::File { path, contents, .. }
                if path == "/title/00010002/54455354/content/00000005.app" && contents == dol)
                })
        );
    }

    /// Its program starts at a physical address, runs from a data section, and has a zeroed
    /// part over its own code (spec 03h section 3).
    #[test]
    fn the_wii_menu_starts_untranslated_from_its_boot_content() {
        use alchemii_disc::{Wad, WadContent};

        const CODE: u32 = 0x8133_0000;
        let mut dol = vec![0; 0x120];
        for (offset, value) in [
            (0, 0x100u32),
            (0x1c, 0x110),
            (0x48, 0x8000_3400),
            (0x64, CODE),
            (0x90, 4),
            (0xac, 16),
            (0xd8, CODE),
            (0xdc, 0x100),
            (0xe0, 0x3400),
            (0x100, 0x4800_0000),
            (0x110, 0x3860_0001),
        ] {
            dol[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
        }
        let mut metadata = vec![0; 0x1e4];
        metadata[0x1dc..0x1de].copy_from_slice(&481u16.to_be_bytes());
        metadata[0x1e1] = 8;
        let content = |id, index, bytes| WadContent {
            id,
            index,
            shared: false,
            sha1: [0; 20],
            bytes,
        };
        let mut disc = Disc::from_wad(Wad {
            title: HOME_TITLE,
            group: *b"\0\x01",
            ios_number: 70,
            metadata,
            ticket: vec![0; 0x2a4],
            contents: vec![
                content(1, 1, b"an archive".to_vec()),
                content(9, 8, dol.clone()),
            ],
            footer: Vec::new(),
        })
        .unwrap();
        assert!(disc.dol.sections.iter().all(|section| section.executable));
        assert_eq!(disc.dol.data_sections().count(), 1);

        struct EmptyHost;
        impl Host for EmptyHost {}
        let mut machine = boot(
            &mut disc,
            Config::new(Profile::Wii),
            HardwareConfig::default(),
            Vec::new(),
            EmptyHost,
        )
        .unwrap();
        assert_eq!((machine.cpu.pc, machine.cpu.msr), (0x3400, 0));
        assert_eq!(machine.cpu.gpr, [0; 32]);
        assert_eq!(machine.cpu.spr[1011], 0x8200_0000);
        assert_eq!(machine.ram(0x0133_0000, 4).unwrap(), &dol[0x110..0x114]);
        assert_eq!(machine.ram(0, 6).unwrap(), &[0; 6]);
        for (address, value) in [
            (0x3118, 0x0400_0000u32),
            (0x3140, 0x0046_1a1f),
            (0x3164, 0),
            (0x3180, 0),
            (0x3184, 0),
            (0x3188, 0x0046_1a1f),
        ] {
            assert_eq!(machine.ram(address, 4).unwrap(), value.to_be_bytes());
        }
    }

    #[test]
    fn a_real_remotes_own_accessory_is_asked_for_per_remote() {
        let options = |values: &[&str]| parse(values.iter().map(OsString::from));
        let args = options(&["--remote-2-accessory", "passthrough"]).unwrap();
        assert_eq!(
            args.remote_extensions.map(|remote| remote.own_accessory),
            [false, true, false, false]
        );
        assert!(options(&["--remote-2-accessory", "nunchuk"]).is_err());
    }

    #[test]
    fn wii_region_detection_and_run_overrides() {
        use alchemii_wii::Region;
        for (codes, area, code, video, game, language, country) in [
            ("J", "JPN", "LJF", "NTSC", "JP", 0, 1),
            ("E?", "USA", "LU", "NTSC", "US", 1, 49),
            ("DFIPSUXYZ", "EUR", "LEH", "PAL", "EU", 1, 110),
            ("K", "KOR", "LKM", "NTSC", "KR", 9, 136),
        ] {
            for suffix in codes.bytes() {
                let region = Region::from_game_code(&[b'A', b'A', b'A', suffix]);
                let (info, conf) = region.settings(None);
                assert_eq!(
                    (
                        info.area.as_str(),
                        info.code.as_str(),
                        info.video.as_str(),
                        info.game.as_str()
                    ),
                    (area, code, video, game)
                );
                assert_eq!(info.model, format!("RVL-001({area})"));
                assert_eq!((conf.language, conf.country), (language, country));
            }
        }
        let settings: Settings = serde_json::from_str(r#"{"region":"KOR","language":4}"#).unwrap();
        let (info, conf) = settings.region.unwrap().settings(settings.language);
        assert_eq!((info.area.as_str(), conf.language), ("KOR", 4));
    }
}

#[cfg(all(target_os = "linux", feature = "window-shell"))]
mod usb_radio;
