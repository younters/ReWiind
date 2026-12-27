mod audio;
#[cfg(test)]
mod copy_overwrite_tests;
mod drive;
mod dsp;
pub(crate) use dsp::quantum;
mod external;
mod graphics;
pub(crate) use graphics::bytes_equal;
mod cursor_gain;
mod gx_coverage;
mod ipc;
mod sensor_height;
mod serial;
mod video;

use crate::{BusRead, BusWrite, ReadRequest};
pub(crate) use ipc::{ExtensionExecutable, Services};
pub use ipc::{IPC, IPC_MIRROR, IpcBuffer, IpcCall, IpcResponse, IpcService, IpcVectors};
pub(crate) use alchemii_wii::storage::Saved;

pub(crate) const LEGACY_DEADLINES: usize = 14;
pub(crate) const GRAPHICS_EVENT: usize = LEGACY_DEADLINES;
pub(crate) const DSP_REPLY_EVENT: usize = GRAPHICS_EVENT + 1;
pub(crate) const DSP_PROCESSOR_EVENT: usize = DSP_REPLY_EVENT + 1;
pub(crate) const CARD_EVENT: usize = DSP_PROCESSOR_EVENT + 1;
pub(crate) const DEADLINES: usize = 10 + dsp::EVENTS;
/// Core cycles per DSP instruction (spec 02b-dsp-programs section 4).
pub(crate) const DSP_STEP_CYCLES: u64 = 6;
pub(crate) use dsp::AUX_SIZE;
#[cfg(feature = "desktop")]
pub(crate) use dsp::{DspExecution, DspUpload, hle::Playback as DspAudioHlePlayback};

/// Host statistics of DSP dry runs: runs, steps, syncs, syncs that reached the horizon their
/// first step's dry run found, and the steps those syncs covered.
pub fn dsp_dry_statistics() -> [u64; 5] {
    dsp::dry_statistics()
}
#[cfg(feature = "desktop")]
pub(crate) use graphics::GraphicsCounts;
pub use graphics::{CP, FIFO, GATHER_LEN_OFFSET, PE};
#[cfg(feature = "desktop")]
pub(crate) use gx_coverage::CoverageReport as GxCoverageReport;

pub(crate) fn fifo_port(address: u32) -> bool {
    (FIFO..FIFO + 32).contains(&address)
}
use alchemii_wii::services as wii;
use serde::{Deserialize, Serialize};

pub const PI: u32 = 0x0c00_3000;
pub const VI: u32 = 0x0c00_2000;
pub const MI: u32 = 0x0c00_4000;
pub const DSP: u32 = 0x0c00_5000;
pub const DI: u32 = 0x0c00_6000;
pub const SI: u32 = 0x0c00_6400;
pub const EXI: u32 = 0x0c00_6800;
pub const AI: u32 = 0x0c00_6c00;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Controller {
    /// Button bits in response order: A B X Y Start, then Left Right Down Up Z R L.
    pub buttons: u16,
    pub stick: [u8; 2],
    pub c_stick: [u8; 2],
    pub triggers: [u8; 2],
    pub analog_buttons: [u8; 2],
}

impl Default for Controller {
    fn default() -> Self {
        Self {
            buttons: 0,
            stick: [128; 2],
            c_stick: [128; 2],
            triggers: [0; 2],
            analog_buttons: [0; 2],
        }
    }
}

pub use alchemii_render::Frame;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Switches {
    pub cover_open: bool,
    pub disc_present: bool,
    pub reset_pressed: bool,
}

impl Default for Switches {
    fn default() -> Self {
        Self {
            cover_open: false,
            disc_present: true,
            reset_pressed: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExternalSignals {
    /// Device-originated interrupt pins, sampled at the start of each machine run.
    pub interrupt: [bool; 3],
    /// Presence pin for the channel 2 connector. Card slots stay vacant in phase 2a.
    pub expansion_present: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AudioBlock {
    pub time: u64,
    pub rate: u32,
    /// Eight stereo pairs, in guest order [right, left].
    pub samples: [[i16; 2]; 8],
}

/// Dedicated desktop Bluetooth radio. Reads never wait for a device.
pub trait Radio: Send + Sync {
    fn send(&self, command: bool, bytes: &[u8]) -> i32;
    fn receive(&self, event: bool) -> Option<Vec<u8>>;
    fn delivered(&self, _event: bool, _bytes: &[u8]) {}
    fn sync(&self);
    fn poll_sync(&self) {}
    fn clear(&self);
    fn failed(&self) -> bool {
        false
    }
}

pub trait Host {
    fn radio(&self) -> Option<std::sync::Arc<dyn Radio>> {
        None
    }

    /// The storage backend installs these directories and missing files at direct boot.
    fn initialize_wii_storage(&mut self, _files: &wii::BootFiles) -> Result<(), String> {
        Ok(())
    }

    fn wii_storage(&mut self) -> Vec<alchemii_wii::storage::Change> {
        Vec::new()
    }

    /// Keeps a copy of a title's save before the Wii Menu changes it (spec 03h section 4.1).
    /// Without one the save stays as it is.
    fn keep_save(
        &mut self,
        _title: u64,
        _save: Vec<alchemii_wii::storage::Change>,
    ) -> Result<(), String> {
        Err("this host keeps no copies".into())
    }

    fn audio(&mut self, _block: AudioBlock) {}
    fn dsp_work(&mut self, _running: bool) {}
    fn present(&mut self, _frame: Frame) {}
    /// Aspect of the next field for host window presentation.
    fn window_aspect(&mut self, _wide: bool) {}
    fn controller(&mut self, _channel: usize, _frame: u64, _time: u64) -> Option<Controller> {
        None
    }
    fn remote(
        &mut self,
        _index: usize,
        _field: u64,
        _time: u64,
    ) -> Option<alchemii_wii::remote::Input> {
        None
    }
    /// The extension the host wants on a Wii Remote at this field (spec 03d section 4). The
    /// machine plugs it at the field's input boundary when it differs from what is plugged.
    fn remote_extension(
        &mut self,
        _index: usize,
        _field: u64,
    ) -> Option<alchemii_wii::remote::ExtensionKind> {
        None
    }
    /// Whether the host wants a MotionPlus on a Wii Remote, plugged the same way.
    fn remote_motion_plus(&mut self, _index: usize, _field: u64) -> Option<bool> {
        None
    }
    /// The real Remote whose own accessory replaces the emulated extension port on a Wii Remote
    /// (spec 03f section 6). A change is a new connection for the guest.
    fn remote_accessory(&mut self, _index: usize) -> Option<alchemii_wii::remote::Accessory> {
        None
    }
    /// Supplies the effective guest settings to live mouse input before it is latched.
    fn sample_picture_settings(
        &mut self,
        _field: u64,
        _view: &mut dyn FnMut() -> alchemii_wii::remote::PictureView,
    ) {
    }
    fn mouse_remote_connection(&mut self, _connected: bool) {}
    fn remote_output(&mut self, _index: usize, _leds: u8, _rumble: bool) {}
    fn rumble(&mut self, _channel: usize, _mode: u8) {}
    fn log(&mut self, _line: &str) {}
    fn transport_log(&mut self, line: &str) {
        self.log(line);
    }
    fn yield_requested(&self) -> bool {
        false
    }
    fn external_signals(&mut self) -> ExternalSignals {
        ExternalSignals::default()
    }
    fn switches(&mut self) -> Switches {
        Switches::default()
    }
}

pub(crate) struct SilentHost;
impl Host for SilentHost {}

/// A host chosen at run time (the desktop session's, for either kind of machine).
impl Host for Box<dyn Host> {
    fn radio(&self) -> Option<std::sync::Arc<dyn Radio>> {
        (**self).radio()
    }

    fn initialize_wii_storage(&mut self, files: &wii::BootFiles) -> Result<(), String> {
        (**self).initialize_wii_storage(files)
    }
    fn wii_storage(&mut self) -> Vec<alchemii_wii::storage::Change> {
        (**self).wii_storage()
    }
    fn keep_save(
        &mut self,
        title: u64,
        save: Vec<alchemii_wii::storage::Change>,
    ) -> Result<(), String> {
        (**self).keep_save(title, save)
    }
    fn audio(&mut self, block: AudioBlock) {
        (**self).audio(block);
    }
    fn dsp_work(&mut self, running: bool) {
        (**self).dsp_work(running);
    }
    fn present(&mut self, frame: Frame) {
        (**self).present(frame);
    }
    fn window_aspect(&mut self, wide: bool) {
        (**self).window_aspect(wide);
    }
    fn controller(&mut self, channel: usize, frame: u64, time: u64) -> Option<Controller> {
        (**self).controller(channel, frame, time)
    }
    fn remote(
        &mut self,
        index: usize,
        field: u64,
        time: u64,
    ) -> Option<alchemii_wii::remote::Input> {
        (**self).remote(index, field, time)
    }
    fn remote_extension(
        &mut self,
        index: usize,
        field: u64,
    ) -> Option<alchemii_wii::remote::ExtensionKind> {
        (**self).remote_extension(index, field)
    }
    fn remote_motion_plus(&mut self, index: usize, field: u64) -> Option<bool> {
        (**self).remote_motion_plus(index, field)
    }
    fn remote_accessory(&mut self, index: usize) -> Option<alchemii_wii::remote::Accessory> {
        (**self).remote_accessory(index)
    }
    fn sample_picture_settings(
        &mut self,
        field: u64,
        view: &mut dyn FnMut() -> alchemii_wii::remote::PictureView,
    ) {
        (**self).sample_picture_settings(field, view);
    }
    fn mouse_remote_connection(&mut self, connected: bool) {
        (**self).mouse_remote_connection(connected);
    }
    fn remote_output(&mut self, index: usize, leds: u8, rumble: bool) {
        (**self).remote_output(index, leds, rumble);
    }
    fn rumble(&mut self, channel: usize, mode: u8) {
        (**self).rumble(channel, mode);
    }
    fn log(&mut self, line: &str) {
        (**self).log(line);
    }
    fn transport_log(&mut self, line: &str) {
        (**self).transport_log(line);
    }
    fn yield_requested(&self) -> bool {
        (**self).yield_requested()
    }
    fn external_signals(&mut self) -> ExternalSignals {
        (**self).external_signals()
    }
    fn switches(&mut self) -> Switches {
        (**self).switches()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HardwareConfig {
    pub console_type: u32,
    pub cable_type: u16,
    pub serial_delay_us: u32,
    pub disc_bytes_per_second: u32,
    pub disc_seek_us: u32,
    pub clock_start: u32,
    pub clock_bias: u32,
    pub display_offset: i8,
    pub boot_flags: u8,
    pub language: u8,
    pub video_mode: u8,
    pub stereo: bool,
    pub progressive: bool,
    pub ios_number: u16,
    pub ios_revision: u16,
    pub wii_device_id: u32,
    pub bluetooth_address: [u8; 6],
}

impl Default for HardwareConfig {
    fn default() -> Self {
        Self {
            console_type: 0x2000_0000,
            cable_type: 0,
            serial_delay_us: 200,
            disc_bytes_per_second: 2_500_000,
            disc_seek_us: 10_000,
            clock_start: 0,
            clock_bias: 0,
            display_offset: 0,
            boot_flags: 0,
            language: 0,
            video_mode: 0,
            stereo: true,
            progressive: false,
            ios_number: 58,
            ios_revision: 0x1920,
            wii_device_id: 0x0bad_cafe,
            bluetooth_address: alchemii_wii::bluetooth::DEFAULT_ADDRESS,
        }
    }
}

pub(crate) struct Context<'a> {
    pub time: u64,
    pub hz: u32,
    pub ram: &'a mut [u8],
    pub mem2: &'a mut [u8],
    pub services: &'a Services,
    pub report: &'a mut Option<crate::report::Observations>,
    pub cpu: &'a crate::Cpu,
    pub profile: crate::Profile,
    pub host: &'a mut dyn Host,
    pub render_output: &'a mut Option<Box<crate::gfx::output::Output>>,
    pub reservation: &'a mut Option<u32>,
    pub memory_changes: quantum::MemoryChanges<'a>,
    pub yield_requested: bool,
    pub launch: Option<u64>,
    pub launch_disc: Option<[u8; 4]>,
    pub format_refused: Option<String>,
    pub stm_stop: Option<(wii::StmAction, u32)>,
}

impl Context<'_> {
    fn main_address_mask(&self) -> u32 {
        if self.mem2.is_empty() {
            0x03ff_ffff
        } else {
            0x1fff_ffff
        }
    }

    fn region(address: u32) -> (bool, usize) {
        if address >= 0x1000_0000 {
            (true, (address - 0x1000_0000) as usize)
        } else {
            (false, address as usize)
        }
    }

    fn ram_tail(&self, address: u32) -> Option<&[u8]> {
        let (mem2, start) = Self::region(address);
        let ram: &[u8] = if mem2 { self.mem2 } else { self.ram };
        ram.get(start..)
    }

    pub fn read_ram(&self, address: u32, len: usize) -> Option<&[u8]> {
        self.ram_tail(address)?.get(..len)
    }

    // A speculative CPU-side shortcut must leave pending inputs to the device
    // operation that would actually read them.
    fn probe_ram(&self, address: u32, len: usize) -> Option<&[u8]> {
        if self
            .render_output
            .as_ref()
            .is_some_and(|out| out.may_have_pending_gx_copy(address, len))
        {
            return None;
        }
        self.read_ram(address, len)
    }

    #[inline]
    fn read_dma_ram(&mut self, address: u32, len: usize) -> Option<&[u8]> {
        if self
            .render_output
            .as_ref()
            .is_some_and(|out| out.may_have_copy_line(address, len))
        {
            self.read_ram(address, len)?;
            self.materialize_copy_range(address, len, false);
        }
        self.read_ram(address, len)
    }

    #[inline]
    fn resolve_copies(&mut self, address: u32, len: usize) {
        if self
            .render_output
            .as_ref()
            .is_some_and(|out| out.may_have_pending_gx_copy(address, len))
        {
            self.materialize_copy_range(address, len, false);
        }
    }

    fn resolve_all_copies(&mut self) {
        if self
            .render_output
            .as_ref()
            .is_some_and(|out| out.has_pending_copies())
        {
            self.materialize_copies(None, false);
        }
    }

    #[cold]
    #[inline(never)]
    fn materialize_copy_range(&mut self, address: u32, len: usize, overwrite: bool) {
        self.materialize_copies(Some((address, len)), overwrite);
    }

    #[cold]
    fn materialize_copies(&mut self, range: Option<(u32, usize)>, overwrite: bool) {
        if let Some(mut output) = self.render_output.take() {
            output.resolve_copies(range, overwrite, |address, bytes| {
                self.write_retained_copy(address, bytes)
            });
            *self.render_output = Some(output);
        }
    }

    #[inline]
    fn read_gx_ram(&mut self, address: u32, len: usize) -> Option<&[u8]> {
        if self
            .render_output
            .as_ref()
            .is_some_and(|out| out.may_have_pending_gx_copy(address, len))
        {
            self.resolve_gx_ram(address, len);
        }
        self.read_ram(address, len)
    }

    #[cold]
    fn resolve_gx_ram(&mut self, address: u32, len: usize) {
        if self.read_ram(address, len).is_some()
            && let Some(mut output) = self.render_output.take()
        {
            output.resolve_gx_copies(address, len, self);
            *self.render_output = Some(output);
        }
    }

    pub(crate) fn write_retained_copy(&mut self, address: u32, data: &[u8]) {
        let (mem2, start) = Self::region(address);
        let (ram, bank) = if mem2 {
            (&mut self.mem2, quantum::Bank::Mem2)
        } else {
            (&mut self.ram, quantum::Bank::Mem1)
        };
        if let Some(target) = ram.get_mut(start..start + data.len()) {
            target.copy_from_slice(data);
            // Copy issue already stamped these generations and cleared the reservation.
            self.memory_changes.mark(bank, start, data.len());
        }
    }

    pub fn write_ram(&mut self, address: u32, data: &[u8]) -> bool {
        let Some(target) = self.dma_slice(address, data.len()) else {
            return false;
        };
        target.copy_from_slice(data);
        true
    }

    /// `write_ram` for bytes RAM usually holds already, such as the black rows a frame copy
    /// leaves each field: the same bookkeeping, but equal bytes are not stored again.
    pub fn rewrite_ram(&mut self, address: u32, data: &[u8]) -> bool {
        let Some(target) = self.dma_slice(address, data.len()) else {
            return false;
        };
        if !bytes_equal(target, data) {
            target.copy_from_slice(data);
        }
        true
    }

    fn write_fifo_block(&mut self, address: u32, data: &[u8; 32]) -> bool {
        if !address.is_multiple_of(32) {
            return self.write_ram(address, data);
        }
        let (bank, start) = quantum::Bank::main(address);
        let ram = if bank == quantum::Bank::Mem2 {
            &mut self.mem2
        } else {
            &mut self.ram
        };
        let Some(target) = ram.get_mut(start..start + 32) else {
            return false;
        };
        target.copy_from_slice(data);
        self.memory_changes.mark(bank, start, 32);
        crate::memory::clear_reservation(self.reservation, address, 32);
        if let Some(output) = self.render_output
            && output.ram.write_scalar::<32>(address)
            && output.may_have_copy_line(address, 32)
        {
            self.materialize_copy_range(address, 32, true);
        }
        true
    }

    pub(crate) fn dma_slice(&mut self, address: u32, len: usize) -> Option<&mut [u8]> {
        let (mem2, start) = Self::region(address);
        let end = start.checked_add(len)?;
        let limit = if mem2 {
            self.mem2.len()
        } else {
            self.ram.len()
        };
        if end > limit {
            return None;
        }
        if let Some(output) = self.render_output
            && output.ram.write(address, len)
            && output.may_have_copy_line(address, len)
        {
            self.materialize_copy_range(address, len, true);
        }
        let bank = if mem2 {
            quantum::Bank::Mem2
        } else {
            quantum::Bank::Mem1
        };
        self.memory_changes.mark(bank, start, len);
        crate::memory::clear_reservation(self.reservation, address, len);
        let ram = if mem2 { &mut self.mem2 } else { &mut self.ram };
        ram.get_mut(start..end)
    }
}

impl crate::gfx::Memory for Context<'_> {
    fn main_address_mask(&self) -> u32 {
        Context::main_address_mask(self)
    }

    fn read(&self, address: u32, length: usize) -> Option<&[u8]> {
        self.read_ram(address, length)
    }

    fn track_tmem_load(&mut self, address: u32, offset: usize, length: usize) {
        if let Some(output) = &mut self.render_output {
            output.ram.load_tmem(address, offset, length);
        }
    }

    fn read_tmem(&mut self, address: u32, length: usize) -> Option<&[u8]> {
        self.read_gx_ram(address, length)
    }

    fn write(&mut self, address: u32, data: &[u8]) -> bool {
        self.write_ram(address, data)
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Chipset {
    ipc: Option<ipc::Transport>,
    #[serde(default)]
    fifo_bytes: u64,
    #[serde(default)]
    graphics: graphics::Graphics,
    config: HardwareConfig,
    pi: [u32; 12],
    mi: Vec<u8>,
    #[serde(default)]
    dsp_interface: dsp::Dsp,
    reset: bool,
    disc_present: bool,
    #[serde(default)]
    cover_open: bool,
    video: video::Video,
    drive: drive::Drive,
    serial: serial::Serial,
    external: external::External,
    audio: audio::Audio,
    #[serde(skip)]
    non_dsp_interrupt: bool,
}

impl Chipset {
    pub fn new(config: HardwareConfig, rom: Vec<u8>, disc_size: Option<u64>, wii: bool) -> Self {
        Self {
            ipc: wii.then(|| ipc::Transport::new(config.bluetooth_address)),
            fifo_bytes: 0,
            graphics: Default::default(),
            external: external::External::new(&config, rom),
            non_dsp_interrupt: false,
            config,
            pi: Default::default(),
            mi: vec![0; 0x80],
            dsp_interface: dsp::Dsp::new(),
            reset: false,
            disc_present: true,
            cover_open: false,
            video: Default::default(),
            drive: drive::Drive::new(disc_size),
            serial: Default::default(),
            audio: Default::default(),
        }
    }

    pub fn insert_card(
        &mut self,
        slot: alchemii_card::Slot,
        image: Vec<u8>,
        hz: u32,
    ) -> Result<(), String> {
        self.external.insert_card(slot, image, hz)
    }

    pub fn cards(&self) -> &[Option<alchemii_card::Card>; 2] {
        self.external.cards()
    }

    #[cfg(feature = "desktop")]
    pub fn cards_mut(&mut self) -> &mut [Option<alchemii_card::Card>; 2] {
        self.external.cards_mut()
    }

    pub fn configure_dsp(
        &mut self,
        silent: bool,
        irom: Option<&[u16]>,
        coef: Option<&[u16]>,
        time: u64,
        hz: u32,
    ) -> bool {
        self.dsp_interface.configure(silent, irom, coef, time, hz)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn request_play_audio(&mut self) {
        self.dsp_interface.request_play_audio();
    }

    pub fn request_audio_hle(&mut self) {
        self.dsp_interface.request_audio_hle();
    }

    #[cfg(feature = "desktop")]
    pub fn audio_hle_playback(&self) -> Option<&DspAudioHlePlayback> {
        self.dsp_interface.audio_hle_playback()
    }

    pub fn set_dsp_stepwise(&mut self, stepwise: bool) {
        self.dsp_interface.set_stepwise(stepwise);
    }

    pub fn restore_legacy_dsp(&mut self) {
        self.dsp_interface.restore_legacy_program();
    }

    /// What a state keeps apart: the storage area, for the title of `services`, and the cards.
    pub fn save_apart(&mut self, services: &Services) -> (Option<Saved>, [&[u8]; 2]) {
        let storage = services
            .own_data()
            .and_then(|own| self.ipc.as_mut()?.save_storage(&own));
        let cards = self.external.cards();
        (
            storage,
            std::array::from_fn(|slot| cards[slot].as_ref().map_or(&[][..], |card| card.image())),
        )
    }

    pub fn legacy_storage(&mut self, services: &Services) -> Option<Saved> {
        let own = services.own_data()?;
        self.ipc.as_mut()?.legacy_storage(&own)
    }

    pub fn accepts_storage(&self, saved: &Saved, own_too: bool) -> Result<(), String> {
        self.ipc.as_ref().map_or_else(
            || Err("the state is not one of this console".into()),
            |ipc| ipc.accepts_storage(saved, own_too),
        )
    }

    /// Carries on with the storage area of `running`, which this replaces.
    pub fn take_storage(
        &mut self,
        running: &mut Self,
        saved: Saved,
        own_too: bool,
    ) -> Result<(), String> {
        match (&mut self.ipc, &mut running.ipc) {
            (Some(ipc), Some(running)) => ipc
                .take_storage(running, saved, own_too)
                .map_err(|error| error.to_string()),
            _ => Ok(()),
        }
    }

    pub fn restore_card_image(&mut self, slot: usize, image: Vec<u8>) {
        self.external.restore_card_image(slot, image);
    }

    pub fn restore_legacy_services(&mut self, services: &Services) {
        if let Some(ipc) = &mut self.ipc {
            ipc.restore_legacy_services(services);
        }
    }

    pub fn valid_state(&self, time: u64, hz: u32, wii: bool, services: &Services) -> bool {
        self.ipc.is_some() == wii
            && self
                .ipc
                .as_ref()
                .is_none_or(|ipc| ipc.valid_state(services))
            && self.graphics.valid_state()
            && self.mi.len() == 0x80
            && self.dsp_interface.valid_state()
            && self.video.valid_state(time)
            && self.audio.valid_state(time)
            && self.external.valid_state(time, hz)
            && self.serial.valid_state()
    }

    pub fn switches(&mut self, switches: Switches, external: ExternalSignals) -> (bool, bool) {
        let reset = switches.reset_pressed && !self.reset;
        if reset {
            self.pi[0] |= 2;
        }
        let cover_closed = (self.cover_open || !self.disc_present)
            && !switches.cover_open
            && switches.disc_present;
        self.reset = switches.reset_pressed;
        self.disc_present = switches.disc_present;
        self.cover_open = switches.cover_open;
        self.drive.cover(switches.cover_open);
        self.external.signals(external);
        self.refresh_interrupt();
        (
            reset && self.ipc.is_some(),
            cover_closed && self.ipc.is_some(),
        )
    }

    pub fn boot_storage(
        &mut self,
        initial: Vec<alchemii_wii::storage::Change>,
        files: &wii::BootFiles,
        executable: Option<ExtensionExecutable<'_>>,
    ) -> Result<Option<std::sync::Arc<alchemii_wii::remote::KeyBlock>>, String> {
        self.ipc
            .as_mut()
            .expect("Wii hardware has an IPC controller")
            .boot_storage(initial, files, executable)
            .map_err(|error| error.to_string())
    }

    pub fn cursor_called(&mut self, call: crate::library::CursorCall) {
        if let Some(ipc) = &mut self.ipc {
            ipc.cursor_called(call);
        }
    }

    #[cfg(feature = "desktop")]
    pub fn install_channel(&mut self, wad: &alchemii_disc::Wad) -> Result<(), String> {
        self.ipc
            .as_mut()
            .expect("Wii hardware has an IPC controller")
            .install_channel(wad)
    }

    #[cfg(feature = "desktop")]
    pub fn boot_progressive(&mut self, progressive: bool) -> Option<u8> {
        self.ipc.as_mut()?.boot_progressive(progressive)
    }

    #[cfg(feature = "desktop")]
    pub fn vi_non_interlaced_written(&self) -> bool {
        self.video.non_interlaced_written
    }

    #[cfg(test)]
    pub fn storage(&mut self) -> &mut alchemii_wii::storage::Storage {
        self.ipc.as_mut().expect("Wii hardware").storage()
    }

    pub fn storage_changes(&mut self, flush: bool) -> Vec<alchemii_wii::storage::Change> {
        self.ipc
            .as_mut()
            .map_or_else(Vec::new, |ipc| ipc.storage_changes(flush))
    }

    pub fn initialize_wii(&mut self, disc: wii::DiscInfo) -> Option<wii::Environment> {
        self.ipc.as_mut()?.initialize(&disc);
        Some(wii::Environment {
            disc,
            device_id: self.config.wii_device_id,
            bytes_per_second: self.config.disc_bytes_per_second,
            seek_us: self.config.disc_seek_us,
        })
    }

    pub fn wii_reads(&self) -> impl Iterator<Item = (u64, &wii::DiscRead)> {
        self.ipc.iter().flat_map(ipc::Transport::reads)
    }

    pub fn complete_wii_read(
        &mut self,
        id: u64,
        data: Option<Vec<u8>>,
        cx: &mut Context<'_>,
    ) -> bool {
        self.ipc.as_mut().is_some_and(|ipc| {
            let changed = cx
                .services
                .wii
                .as_ref()
                .map_or(&[][..], |environment| &environment.disc.changed);
            ipc.complete_wii_read(id, data, cx.time, changed)
        })
    }

    pub fn wii_button(&mut self, button: wii::Button, cx: &mut Context<'_>) {
        if let Some(ipc) = &mut self.ipc {
            ipc.button(button, cx);
        }
    }

    pub fn cover_closed(&mut self, cx: &mut Context<'_>) {
        if let Some(ipc) = &mut self.ipc {
            ipc.cover_closed(cx);
        }
    }

    #[inline]
    fn non_dsp_cause(&self) -> u32 {
        self.pi[0]
            | self.graphics.cause()
            | (u32::from(self.drive.interrupt()) << 2)
            | (u32::from(self.serial.interrupt()) << 3)
            | (u32::from(self.external.interrupt()) << 4)
            | (u32::from(self.audio.interrupt()) << 5)
            | (u32::from(self.video.interrupt()) << 8)
            | (u32::from(self.ipc.as_ref().is_some_and(ipc::Transport::interrupt)) << 14)
            | (u32::from(!self.reset) << 16)
    }

    fn cause(&self) -> u32 {
        self.non_dsp_cause() | (u32::from(self.dsp_interface.interrupt()) << 6)
    }

    /// Refreshes the interrupt causes that a DSP processor event cannot change.
    pub fn refresh_interrupt(&mut self) {
        let mask = self.pi[1];
        self.non_dsp_interrupt = mask != 0 && self.non_dsp_cause() & mask != 0;
    }

    #[inline]
    pub fn interrupt(&self) -> bool {
        self.non_dsp_interrupt || (self.pi[1] & (1 << 6) != 0 && self.dsp_interface.interrupt())
    }

    pub(crate) fn fast_dsp_ready(&self) -> bool {
        self.dsp_interface
            .fast
            .as_ref()
            .is_some_and(quantum::FastDsp::idle)
            && self.dsp_interface.next_step().is_some()
    }

    pub(crate) fn advance_fast_dsp(
        &mut self,
        cx: &mut Context<'_>,
        launch: bool,
    ) -> Result<(), String> {
        self.dsp_interface
            .advance_quantum(cx, launch, self.audio.dsp_rate())
    }

    pub(crate) fn take_fast_dsp(&mut self) -> Option<quantum::FastDsp> {
        self.dsp_interface.fast.take()
    }

    pub(crate) fn last_fast_dsp_boundary(&self) -> Option<u64> {
        self.dsp_interface
            .fast
            .as_ref()
            .map(quantum::FastDsp::last_end)
    }

    pub(crate) fn set_fast_dsp(&mut self, mut fast: quantum::FastDsp, last_end: u64) {
        fast.reset_memory(last_end);
        self.dsp_interface.fast = Some(fast);
    }

    /// Runs the DSP through the event time and returns whether other deadlines changed
    /// along with the next processor deadline.
    pub fn service_dsp_processor(
        &mut self,
        cx: &mut Context<'_>,
        device_event: u64,
    ) -> (bool, u64) {
        let reschedule = self.dsp_interface.sync(cx);
        let next = self
            .dsp_interface
            .processor_deadline(self.pi[1] & (1 << 6) != 0, self.ipc.is_some(), device_event)
            .unwrap_or(u64::MAX);
        (reschedule, next)
    }

    /// The next DSP step while each step is due at its own cycle (spec 05 section 4: the
    /// machine still services the CPU at the steps where an interrupt could be taken).
    pub fn dsp_step_with_cpu(&self) -> Option<u64> {
        self.dsp_interface
            .stepped_with_cpu(self.pi[1] & (1 << 6) != 0)
            .then(|| self.dsp_interface.next_step())
            .flatten()
    }

    pub(crate) fn dsp_cpu_slot(&self, time: u64) -> Option<u64> {
        self.dsp_interface
            .stepped_with_cpu(self.pi[1] & (1 << 6) != 0)
            .then(|| self.dsp_interface.next_cpu_slot(time))
            .flatten()
    }

    /// Brings a DSP that steps with the CPU up to `cx.time`, as servicing each step would.
    pub fn catch_up_dsp(&mut self, cx: &mut Context<'_>) {
        if self.dsp_step_with_cpu().is_some_and(|step| step <= cx.time) {
            self.dsp_interface.sync(cx);
        }
    }

    pub fn deadlines(&mut self, hz: u32) -> [u64; DEADLINES] {
        let [ack, reply, relaunch] = self
            .ipc
            .as_ref()
            .map_or([u64::MAX; 3], ipc::Transport::deadlines);
        let [reset, load, greeting, mail, aux, audio, reply_mail] =
            self.dsp_interface.device_deadlines();
        let mut deadlines = [
            self.video.deadline(hz),
            self.serial.poll_deadline(),
            self.serial.transfer_deadline(),
            self.audio.deadline(hz),
            self.drive.deadline(),
            ack,
            reply,
            relaunch,
            reset,
            load,
            greeting,
            mail,
            aux,
            audio,
            self.graphics.deadline(),
            reply_mail,
            u64::MAX,
            self.external.card_deadline(),
        ];
        let device_event = deadlines.iter().copied().min().unwrap_or(u64::MAX);
        deadlines[DSP_PROCESSOR_EVENT] = self
            .dsp_interface
            .processor_deadline(self.pi[1] & (1 << 6) != 0, self.ipc.is_some(), device_event)
            .unwrap_or(u64::MAX);
        deadlines
    }

    pub fn service(
        &mut self,
        event: usize,
        time: u64,
        cx: &mut Context<'_>,
    ) -> Option<ReadRequest> {
        cx.time = time;
        {
            self.dsp_interface.sync(cx);
        }
        match event {
            0 => {
                let field = self.video.field();
                self.graphics.trace_field(field, time);
                self.video.service(cx, &mut self.serial, self.ipc.as_ref());
                if self.video.field() != field
                    && let Some(ipc) = &mut self.ipc
                {
                    ipc.sample_remotes(self.video.field(), cx);
                }
            }
            1 => self.serial.poll(cx, self.video.field()),
            2 => self.serial.finish_transfer(cx, self.video.field()),
            3 => self.audio.service(time, cx.hz),
            4 => return self.drive.service(cx, self.disc_present),
            5 => {
                let ipc = self
                    .ipc
                    .as_mut()
                    .expect("Wii hardware has an IPC controller");
                ipc.sample_remotes(self.video.field(), cx);
                ipc.acknowledge(cx, self.disc_present && !self.cover_open);
            }
            6 => {
                return self
                    .ipc
                    .as_mut()
                    .expect("IPC completion requires a Wii transport")
                    .complete(cx, self.disc_present && !self.cover_open);
            }
            7 => self
                .ipc
                .as_mut()
                .expect("Wii hardware has an IPC controller")
                .relaunch(cx),
            GRAPHICS_EVENT => self.graphics.service(time),
            DSP_REPLY_EVENT => self.dsp_interface.service(6, cx, self.audio.dsp_rate()),
            CARD_EVENT => self.external.advance_cards(time),
            _ => self
                .dsp_interface
                .service(event - 8, cx, self.audio.dsp_rate()),
        }
        None
    }

    pub fn complete_read(&mut self, success: bool, cx: &mut Context<'_>) -> bool {
        if self.drive.waiting() {
            self.drive.complete_read(success, cx);
            true
        } else {
            self.ipc
                .as_mut()
                .is_some_and(|ipc| ipc.complete_read(success, cx))
        }
    }

    pub fn auxiliary_ram(&self) -> &[u8] {
        &self.dsp_interface.aux
    }

    pub fn restore_auxiliary_ram(&mut self, bytes: Option<Vec<u8>>) {
        self.dsp_interface.aux = bytes.unwrap_or_else(|| vec![0; AUX_SIZE]);
        self.dsp_interface.restore_native_aux();
        self.dsp_interface.invalidate_horizon();
    }

    pub fn plug_remote_extension(
        &mut self,
        index: usize,
        kind: alchemii_wii::remote::ExtensionKind,
        motion_plus: bool,
        now: u64,
        hz: u32,
    ) {
        if let Some(ipc) = &mut self.ipc {
            ipc.plug_remote_extension(index, kind, motion_plus, now, hz);
        }
    }

    pub fn unknown_extension_keys(&self) -> [u64; 4] {
        self.ipc
            .as_ref()
            .map_or([0; 4], ipc::Transport::unknown_extension_keys)
    }

    #[cfg(feature = "desktop")]
    pub fn bluetooth_traffic(&self) -> Option<&alchemii_wii::bluetooth::Traffic> {
        self.ipc.as_ref().map(ipc::Transport::bluetooth_traffic)
    }

    #[cfg(feature = "desktop")]
    pub fn hci_commands(&self) -> &[(u16, u64)] {
        self.ipc.as_ref().map_or(&[], ipc::Transport::hci_commands)
    }

    #[cfg(feature = "desktop")]
    pub fn dsp_program_mails(&self) -> &[u32] {
        self.dsp_interface.program_mails()
    }

    #[cfg(feature = "desktop")]
    pub fn dsp_diagnostics(&self) -> (&std::collections::BTreeSet<u32>, u64, u64) {
        self.dsp_interface.diagnostics()
    }

    #[cfg(feature = "desktop")]
    pub fn dsp_execution(&self, time: u64) -> std::borrow::Cow<'_, DspExecution> {
        self.dsp_interface
            .execution_report(time, self.pi[1] & (1 << 6) != 0)
    }

    #[cfg(feature = "desktop")]
    pub fn dsp_uploads(&self) -> &[DspUpload] {
        self.dsp_interface.uploads()
    }

    /// Addresses of the gather buffer and of the port byte count, which Play v2 code
    /// updates in place for a port store that does not complete a block.
    #[cfg(feature = "play-layout")]
    pub(crate) fn inline_gather_addresses(&self) -> (usize, usize) {
        (
            self.graphics.gather_address(),
            std::ptr::from_ref(&self.fifo_bytes).addr(),
        )
    }

    pub fn fifo_bytes(&self) -> u64 {
        self.fifo_bytes
    }

    /// FIFO blocks the command processor read, and how many of those it decoded from the
    /// bytes a linked burst had just written.
    pub fn gx_counts(&self) -> alchemii_gx::Counts {
        self.graphics.decoder_counts()
    }

    pub fn fifo_blocks(&self) -> (u64, u64) {
        (
            self.graphics.counts.fifo_blocks,
            self.graphics.written_blocks(),
        )
    }

    #[inline]
    pub fn try_fifo_append_no_burst(&mut self, bytes: &[u8]) -> bool {
        if self.graphics.try_append_no_burst(bytes) {
            self.fifo_bytes += bytes.len() as u64;
            true
        } else {
            false
        }
    }

    #[inline]
    pub(crate) fn try_fifo_append_scalar<const SIZE: usize>(&mut self, value: u64) -> bool {
        if self.graphics.try_append_scalar::<SIZE>(value) {
            self.fifo_bytes += SIZE as u64;
            true
        } else {
            false
        }
    }

    pub fn fifo_append(&mut self, bytes: &[u8], cx: &mut Context<'_>) {
        self.append_fifo(bytes, cx);
    }

    /// A locked-cache DMA burst to the port.
    pub fn fifo_append_dma(&mut self, bytes: &[u8], cx: &mut Context<'_>) {
        self.fifo_bytes += bytes.len() as u64;
        self.graphics.append_dma(bytes, self.ipc.as_ref(), cx);
    }

    /// Attribute a port store from translated code at `pc` (graphics FIFO coverage). False
    /// when the store must run on the interpreter.
    #[cold]
    #[inline(never)]
    pub(crate) fn gx_region_store(&mut self, pc: u32, time: u64, len: usize) -> bool {
        self.graphics.region_store(pc, time, len)
    }

    pub fn enable_gx_coverage(&mut self) {
        self.graphics.enable_coverage();
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn gx_coverage(&self) -> Option<gx_coverage::CoverageReport> {
        self.graphics.coverage_report()
    }

    fn append_fifo(&mut self, bytes: &[u8], cx: &mut Context<'_>) -> bool {
        self.fifo_bytes += bytes.len() as u64;
        self.graphics.append(bytes, self.ipc.as_ref(), cx)
    }

    /// Return whether the burst requires the CPU to rebuild its hardware schedule.
    pub(crate) fn region_fifo_burst(&mut self, bytes: &[u8], cx: &mut Context<'_>) -> bool {
        let cause = self.graphics.cause();
        let deadline = self.graphics.deadline();
        self.fifo_bytes += bytes.len() as u64;
        let ipc = self.ipc.as_ref();
        !self
            .graphics
            .append_from(bytes, ipc, cx, graphics::Source::Region)
            || self.graphics.cause() != cause
            || self.graphics.deadline() != deadline
    }

    pub fn gather_ram(&mut self, address: u32, bytes: &[u8], cx: &mut Context<'_>) {
        self.graphics.append_ram(address, bytes, cx);
    }

    pub fn migrate_fifo_registers(&mut self) {
        for register in 0..3 {
            self.graphics.write_pi(
                register,
                u32::MAX,
                self.pi[register + 3],
                self.ipc.is_some(),
            );
            self.pi[register + 3] = 0;
        }
    }

    pub fn fifo_discard(&mut self) {
        self.graphics.discard_gather();
    }

    #[cfg(feature = "desktop")]
    pub fn graphics_counts(&self) -> graphics::GraphicsCounts {
        self.graphics.report()
    }

    fn ipc_offset(address: u32, width: u8) -> Option<u32> {
        if width != 4 || !address.is_multiple_of(4) {
            return None;
        }
        match address {
            IPC..=0x0d00_0214 => Some(address - IPC),
            IPC_MIRROR..=0x0d80_0214 => Some(address - IPC_MIRROR),
            _ => None,
        }
    }

    fn legacy_address(&self, address: u32) -> u32 {
        match address {
            0x0d00_6000..=0x0d00_6c1f if self.ipc.is_some() => address - 0x0100_0000,
            _ => address,
        }
    }

    /// Spec 05 section 9. Only modeled, non-destructive MMIO reads can be elided.
    pub(crate) fn poll_deadline(&self, address: u32, width: u8, time: u64, hz: u32) -> Option<u64> {
        let address = self.legacy_address(address);
        let end = address.checked_add(u32::from(width))?;
        match address {
            CP..=0x0c00_007f => self
                .graphics
                .poll_deadline(false, address - CP, width, time),
            PE..=0x0c00_10ff => self.graphics.poll_deadline(true, address - PE, width, time),
            VI..=0x0c00_20ff => self.video.poll_deadline(address - VI, width, time, hz),
            PI..=0x0c00_3007 if end <= PI + 8 => {
                // Cause reads can observe a DSP step before its scheduled checkpoint.
                Some(if address < PI + 4 {
                    self.dsp_interface.poll_change().unwrap_or(u64::MAX)
                } else {
                    u64::MAX
                })
            }
            DSP..=0x0c00_51ff
                if (address - DSP..end - DSP).all(|byte| {
                    // Neither byte of the DSP-to-CPU mailbox low half may be polled here.
                    matches!(byte & !1, 0x00 | 0x02 | 0x04 | 0x0a | 0x36 | 0x3a)
                }) =>
            {
                Some(self.dsp_interface.poll_change().unwrap_or(u64::MAX))
            }
            _ => None,
        }
    }

    /// Spec 05 sections 4 and 9. Compiled blocks stop before scheduled device changes.
    #[inline]
    pub(crate) fn fast_pure_mmio_read(
        &self,
        address: u32,
        width: u8,
        fast_dsp: bool,
    ) -> Option<u32> {
        // These aligned halfwords are the hot reads while the CPU polls the
        // quantum latch. Handle them before the general MMIO width dispatch.
        if fast_dsp && width == 2 {
            match address.wrapping_sub(DSP) {
                0 => return Some(u32::from(self.dsp_interface.cpu_visible_mail_high())),
                4 => return Some(u32::from(self.dsp_interface.dsp_mail_high())),
                _ => {}
            }
        }
        if !matches!(width, 1 | 2 | 4) || !address.is_multiple_of(u32::from(width)) {
            return None;
        }
        if (PI + 4..PI + 8).contains(&address) {
            return read_word(address - PI, width, |_| Some(self.pi[1]));
        }
        // In exact mode a DSP register or cause read may need to run an unscheduled step.
        if !fast_dsp && self.dsp_interface.next_step().is_some() {
            return None;
        }
        match address {
            PI..=0x0c00_3003 => read_word(address - PI, width, |_| Some(self.cause())),
            DSP..=0x0c00_500b => self.dsp_interface.fast_pure_read(address - DSP, width),
            _ => None,
        }
    }

    /// Registers a skipped wait may poll (spec 05 section 5), by offset and width: the
    /// CPU-to-DSP mailbox, the high half of the DSP-to-CPU mailbox and the DSP control. A read
    /// of the low half at 6 takes the mail, so it is not one of them.
    pub(crate) fn is_steady(address: u32, width: u8) -> bool {
        const STEADY: [(u32, u8); 5] = [(0, 2), (0, 4), (2, 2), (4, 2), (0x0a, 2)];
        STEADY.contains(&(address.wrapping_sub(DSP), width))
    }

    /// The time before which only the CPU or a scheduled event can change the `is_steady`
    /// registers, or `None` when nothing fixes it.
    pub(crate) fn steady_until(&self) -> Option<u64> {
        self.dsp_interface.steady_until()
    }

    #[cfg(test)]
    pub(crate) fn mail_taken_at(&mut self, at: u64) {
        self.dsp_interface.mail_taken_at(at);
    }

    #[cfg(test)]
    pub(crate) fn steady_states() -> [Option<u64>; 5] {
        dsp::Dsp::steady_states()
    }

    /// Read the video and graphics registers that only depend on device state and cycle.
    pub(crate) fn region_timed_read(
        &self,
        address: u32,
        width: u8,
        time: u64,
        hz: u32,
    ) -> Option<u32> {
        let end = address + u32::from(width);
        match address {
            CP..=0x0c00_003f if end <= CP + 0x40 => {
                Some(self.graphics.read(false, address - CP, width, time))
            }
            // The ordinary read reports it.
            PE..=0x0c00_100f if self.graphics.hides_finish(address - PE, width) => None,
            PE..=0x0c00_100f if end <= PE + 0x10 => {
                Some(self.graphics.read(true, address - PE, width, time))
            }
            VI..=0x0c00_207f if end <= VI + 0x80 => {
                self.video
                    .read(address - VI, width, time, hz, self.config.cable_type)
            }
            _ => None,
        }
    }

    /// A compiled DSP mailbox poll is also a CPU access observed by a native AX list.
    pub(crate) fn read_compiled_dsp_poll(&mut self, address: u32, width: u8) -> u32 {
        if (DSP..DSP + 0x0c).contains(&address) {
            self.dsp_interface
                .observe_list_access(address - DSP, width, None);
        }
        self.fast_pure_mmio_read(address, width, true)
            .expect("a DSP poll access is non-destructive")
    }

    pub(crate) fn dsp_poll_step_due(&self, time: u64) -> bool {
        self.dsp_interface.fast.is_none()
            && self
                .dsp_interface
                .poll_needs_sync(time, self.pi[1] & (1 << 6) != 0)
    }

    /// Only aligned accesses wholly contained in non-destructive DSP or PI registers.
    pub(crate) fn is_dsp_poll(address: u32, width: u8) -> bool {
        address.is_multiple_of(u32::from(width))
            && match address {
                PI..=0x0c00_3003 => true,
                DSP => true, // Includes a word read of the two CPU-to-DSP halves.
                0x0c00_5001..=0x0c00_5005 | 0x0c00_500a..=0x0c00_500b => width < 4,
                _ => false,
            }
    }

    /// Returns the bus result and whether a DSP step, deadline, or interrupt needs rescheduling.
    pub fn read(&mut self, address: u32, width: u8, cx: &mut Context<'_>) -> (BusRead, bool) {
        if let Some(ipc) = &mut self.ipc
            && let Some(offset) = Self::ipc_offset(address, width)
        {
            return (BusRead::Value(ipc.read(offset, cx)), false);
        }
        let address = self.legacy_address(address);
        let mut changed = false;
        if matches!(address, DSP..=0x0c00_51ff | PI..=0x0c00_3003)
            && (!Self::is_dsp_poll(address, width)
                || self
                    .dsp_interface
                    .poll_needs_sync(cx.time, self.pi[1] & (1 << 6) != 0))
        {
            let step = self.dsp_interface.next_step();
            changed = self.dsp_interface.sync(cx) || self.dsp_interface.next_step() != step;
        }
        let value = match address {
            crate::gfx::EFB..=crate::gfx::EFB_END if width == 4 && address & 3 == 0 => {
                Some(self.graphics.read_efb(address, cx))
            }
            FIFO..=0x0c00_801f => Some(0),
            CP..=0x0c00_007f => Some(self.graphics.read(false, address - CP, width, cx.time)),
            PE..=0x0c00_10ff => {
                if self.graphics.hides_finish(address - PE, width) {
                    self.graphics.report_hidden_finish(cx);
                }
                Some(self.graphics.read(true, address - PE, width, cx.time))
            }
            PI..=0x0c00_30ff => read_word(address - PI, width, |reg| match reg {
                0 => Some(self.cause()),
                1 | 6..=9 => Some(self.pi[reg]),
                3..=5 => Some(self.graphics.pi_register(reg - 3)),
                11 => Some(self.config.console_type),
                _ => None,
            }),
            VI..=0x0c00_20ff => {
                self.video
                    .read(address - VI, width, cx.time, cx.hz, self.config.cable_type)
            }
            MI..=0x0c00_407f => stored_read(&self.mi, address - MI, width, memory_register),
            DSP..=0x0c00_51ff => {
                self.dsp_interface
                    .observe_list_access(address - DSP, width, None);
                let (value, consumed) = self.dsp_interface.read(address - DSP, width);
                if consumed {
                    self.dsp_interface.record_hle_drain(cx.time);
                }
                changed |= consumed;
                value
            }
            DI..=0x0c00_603f => self.drive.read(address - DI, width),
            SI..=0x0c00_64ff => {
                // Reading both halves of a port's input can clear its ready interrupt.
                let interrupt = self.serial.interrupt();
                let value = self.serial.read(address - SI, width);
                changed = self.serial.interrupt() != interrupt;
                value
            }
            EXI..=0x0c00_683f => self.external.read(address - EXI, width),
            AI..=0x0c00_6c1f => {
                // A read advances the sample counter and can reach its interrupt target.
                let deadline = self.audio.deadline(cx.hz);
                let interrupt = self.audio.interrupt();
                let value = self.audio.read(address - AI, width, cx);
                changed =
                    self.audio.deadline(cx.hz) != deadline || self.audio.interrupt() != interrupt;
                value
            }
            _ => None,
        };
        (value.map_or(BusRead::Unclaimed, BusRead::Value), changed)
    }

    pub fn write(&mut self, address: u32, width: u8, value: u32, cx: &mut Context<'_>) -> BusWrite {
        if let Some(ipc) = &mut self.ipc
            && let Some(offset) = Self::ipc_offset(address, width)
        {
            ipc.write(offset, value, cx);
            return BusWrite::Handled;
        }
        if fifo_port(address) {
            self.fifo_append(&value.to_be_bytes()[4 - usize::from(width)..], cx);
            return BusWrite::Handled;
        }
        let address = self.legacy_address(address);
        if matches!(address, DSP..=0x0c00_51ff | 0x0c00_3004..=0x0c00_3007) {
            self.dsp_interface.sync(cx);
        }
        let interrupt_mask = if self.ipc.is_some() { 0x7fff } else { 0x3fff };
        let handled = match address {
            crate::gfx::EFB..=crate::gfx::EFB_END if width == 4 && address & 3 == 0 => {
                self.graphics.write_efb(address, value, cx);
                true
            }
            CP..=0x0c00_007f => {
                self.graphics
                    .write(false, address - CP, width, value, cx, self.ipc.as_ref());
                true
            }
            PE..=0x0c00_10ff => {
                self.graphics
                    .write(true, address - PE, width, value, cx, self.ipc.as_ref());
                true
            }
            PI..=0x0c00_30ff => write_word(address - PI, width, value, |reg, mask, bits| {
                match reg {
                    0 => self.pi[0] &= !(bits & 3),
                    1 => merge(&mut self.pi[1], mask & interrupt_mask, bits),
                    3..=5 => self
                        .graphics
                        .write_pi(reg - 3, mask, bits, self.ipc.is_some()),
                    6..=9 => merge(&mut self.pi[reg], mask, bits),
                    11 => {}
                    _ => return false,
                }
                true
            }),
            VI..=0x0c00_20ff => {
                let handled = self.video.write((address - VI) as usize, width, value, cx);
                if !self.video.polling() {
                    self.serial.cancel_polls();
                }
                handled
            }
            MI..=0x0c00_407f => stored_write(
                &mut self.mi,
                address - MI,
                width,
                value,
                memory_register,
                |index, old, new| match index {
                    0x11 => new,
                    0x10 | 0x1c | 0x22..=0x25 | 0x32..=0x59 => 0,
                    0x1d => new & 0x1f,
                    0x1e => old,
                    0x1f => old & !(new & 0x0f),
                    _ => new,
                },
            ),
            DSP..=0x0c00_51ff => {
                self.dsp_interface
                    .write(address - DSP, width, value, cx, self.audio.dsp_rate())
            }
            DI..=0x0c00_603f => self
                .drive
                .write(address - DI, width, value, cx, &self.config),
            SI..=0x0c00_64ff => {
                self.serial
                    .write(address - SI, width, value, cx, self.config.serial_delay_us)
            }
            EXI..=0x0c00_683f => self.external.write(address - EXI, width, value, cx),
            AI..=0x0c00_6c1f => self.audio.write(address - AI, width, value, cx),
            _ => false,
        };
        if handled {
            BusWrite::Handled
        } else {
            BusWrite::Unclaimed
        }
    }
}

fn memory_register(byte: usize) -> bool {
    matches!(byte, 0..=0x11 | 0x1c..=0x25 | 0x32..=0x5b)
}

fn stored_read(
    bytes: &[u8],
    offset: u32,
    width: u8,
    claimed: impl Fn(usize) -> bool,
) -> Option<u32> {
    let start = offset as usize;
    let mut result = 0u32;
    let mut any = false;
    for (byte, &value) in bytes
        .iter()
        .enumerate()
        .skip(start)
        .take(usize::from(width))
    {
        any |= claimed(byte);
        result = result << 8 | if claimed(byte) { u32::from(value) } else { 0 };
    }
    any.then_some(result)
}

fn stored_write(
    bytes: &mut [u8],
    offset: u32,
    width: u8,
    value: u32,
    claimed: impl Fn(usize) -> bool,
    apply: impl Fn(usize, u8, u8) -> u8,
) -> bool {
    let mut any = false;
    for (i, byte) in value.to_be_bytes()[4 - usize::from(width)..]
        .iter()
        .enumerate()
    {
        let index = offset as usize + i;
        if claimed(index) {
            any = true;
            bytes[index] = apply(index, bytes[index], *byte);
        }
    }
    any
}

fn read_word(offset: u32, width: u8, mut read: impl FnMut(usize) -> Option<u32>) -> Option<u32> {
    let mut result = 0u32;
    let mut any = false;
    for (reg, shift, len) in spans(offset, width, 4) {
        let value = read(reg);
        any |= value.is_some();
        let mask = u32::MAX >> (32 - 8 * len);
        result = result.checked_shl(8 * len).unwrap_or(0) | (value.unwrap_or(0) >> shift & mask);
    }
    any.then_some(result)
}

fn write_word(
    offset: u32,
    width: u8,
    value: u32,
    mut write: impl FnMut(usize, u32, u32) -> bool,
) -> bool {
    let mut left = u32::from(width);
    let mut any = false;
    for (reg, shift, len) in spans(offset, width, 4) {
        left -= len;
        let mask = u32::MAX >> (32 - 8 * len);
        any |= write(reg, mask << shift, ((value >> (left * 8)) & mask) << shift);
    }
    any
}

fn spans(offset: u32, width: u8, register_width: u32) -> impl Iterator<Item = (usize, u32, u32)> {
    let mut start = offset;
    let end = offset + u32::from(width);
    std::iter::from_fn(move || {
        if start == end {
            return None;
        }
        let remaining = register_width - start % register_width;
        let len = (end - start).min(remaining);
        let span = (
            (start / register_width) as usize,
            (remaining - len) * 8,
            len,
        );
        start += len;
        Some(span)
    })
}

fn merge(target: &mut u32, mask: u32, value: u32) {
    *target = (*target & !mask) | (value & mask);
}

fn micros(hz: u32, duration: u32) -> u64 {
    (u64::from(hz) * u64::from(duration)).div_ceil(1_000_000)
}
