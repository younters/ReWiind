mod bluetooth;
mod guard;

use super::{Context, cursor_gain::CursorGain, merge, micros, sensor_height::SensorHeight};
use crate::{
    ReadRequest,
    report::{ServiceKind, TransportDetails, TransportRequest, stack_back_chain},
};
use bluetooth::{Bluetooth, PATH as BLUETOOTH_PATH, Transfer};
use alchemii_wii::{
    bluetooth::Notice,
    remote::{KeyBlock, PictureSettings, PictureView},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
};

pub const IPC: u32 = 0x0d00_0000;
pub const IPC_MIRROR: u32 = 0x0d80_0000;
const EXECUTE: u32 = 1;
const ACK: u32 = 2;
const REPLY: u32 = 4;
const RELAUNCH: u32 = 8;
const ENABLE_REPLY: u32 = 16;
const ENABLE_ACK: u32 = 32;
const IRQ: u32 = 1 << 30;
const DRIVE_PATH: &str = "/dev/di";
const KEY_OFFSET_PREFIX: &str = "extension-key-offset-";

use alchemii_wii::{
    services::{self as wii, Effect},
    storage::{Change, Handle, Origin, Saved, StorageError},
};
pub use wii::Buffer as IpcBuffer;

#[derive(Debug, PartialEq, Eq)]
pub enum IpcCall<'a> {
    Open {
        mode: u32,
    },
    Close,
    Read(IpcBuffer),
    Write(IpcBuffer),
    Seek {
        offset: i32,
        origin: u32,
    },
    Control {
        number: u32,
        input: IpcBuffer,
        output: IpcBuffer,
    },
    VectoredControl {
        number: u32,
        inputs: IpcVectors<'a>,
        outputs: IpcVectors<'a>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IpcVectors<'a>(&'a [u8]);

impl IpcVectors<'_> {
    pub fn iter(&self) -> impl ExactSizeIterator<Item = IpcBuffer> + '_ {
        self.0.as_chunks::<8>().0.iter().map(|entry| IpcBuffer {
            address: word(entry, 0),
            length: word(entry, 1),
        })
    }
}

/// Services are immutable policies. In-flight operations, handles and replies belong to
/// the machine and are included in its save state. Reinstall the same policies on restore.
pub trait IpcService {
    fn request(&self, call: IpcCall<'_>) -> IpcResponse;
}

#[derive(Default)]
pub(crate) struct Services {
    pub custom: BTreeMap<String, Box<dyn IpcService>>,
    pub wii: Option<wii::Environment>,
    pub extension_key_block: Option<Arc<KeyBlock>>,
    pub picture_defaults: PictureSettings,
}

pub(crate) struct ExtensionExecutable<'a> {
    pub title: u64,
    pub sections: &'a [(usize, &'a [u8])],
    pub hash: [u8; 32],
}

/// The most outputs a built-in request has, and one more.
const MOST_OUTPUTS: usize = 8;
const NETWORK_CONFIGURATION_PATH: &str = "/dev/net/ncd/manage";

impl Services {
    /// The running title's data directory.
    pub fn own_data(&self) -> Option<String> {
        Some(wii::data_directory(self.wii.as_ref()?.disc.title()))
    }

    fn builtin(&self, path: &str) -> Option<wii::Service> {
        let environment = self.wii.as_ref()?;
        // Spec 03e section 4: only a channel gets the network configuration device.
        if path == NETWORK_CONFIGURATION_PATH && environment.disc.installed_title.is_none() {
            return None;
        }
        wii::PATHS
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, service)| *service)
    }

    fn contains(&self, path: &str) -> bool {
        self.custom.contains_key(path) || self.builtin(path).is_some() || self.bluetooth(path)
    }

    fn stock_drive(&self, path: &str) -> bool {
        path == DRIVE_PATH && self.builtin(path).is_some() && !self.custom.contains_key(path)
    }

    fn bluetooth(&self, path: &str) -> bool {
        self.wii.is_some() && path == BLUETOOTH_PATH
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum IpcResponse {
    Immediate(i32),
    Delayed {
        microseconds: u32,
        result: i32,
    },
    DiscRead {
        request: ReadRequest,
        success: i32,
        failure: i32,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum PendingResponse {
    Legacy(IpcResponse),
    Wii(wii::Response),
    Bluetooth(Transfer),
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Descriptor {
    Legacy(String),
    Open {
        path: String,
        generation: u64,
        #[serde(default)]
        file: Option<Handle>,
        #[serde(default)]
        mode: Option<u32>,
    },
}

impl Descriptor {
    fn path(&self) -> &str {
        match self {
            Self::Legacy(path) | Self::Open { path, .. } => path,
        }
    }

    fn file(&self) -> Option<Handle> {
        match self {
            Self::Open { file, .. } => *file,
            Self::Legacy(_) => None,
        }
    }

    fn mode(&self) -> Option<u32> {
        match self {
            Self::Open { mode, .. } => *mode,
            Self::Legacy(_) => None,
        }
    }

    fn generation(&self) -> Option<u64> {
        match self {
            Self::Legacy(_) => None,
            Self::Open { generation, .. } => Some(*generation),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Pending {
    valid_block: bool,
    address: u32,
    command: u32,
    fd: i32,
    #[serde(default)]
    generation: Option<u64>,
    open_path: Option<String>,
    #[serde(default)]
    open_mode: u32,
    description: String,
    response: PendingResponse,
    #[serde(default)]
    number: u32,
    #[serde(default)]
    drive: bool,
    #[serde(skip)]
    observation: Option<TransportRequest>,
}

#[derive(Serialize, Deserialize)]
struct Reply {
    address: u32,
    words: Option<[u8; 12]>,
}

#[derive(Serialize, Deserialize)]
struct WiiRead {
    due: u64,
    pending: Pending,
}

#[derive(Serialize, Deserialize)]
struct HeldRequest {
    due: u64,
    pending: Pending,
}

#[derive(Serialize, Deserialize)]
struct DriveRequest {
    pending: Pending,
    call: DriveCall,
    reply_floor: u64,
}

#[derive(Serialize, Deserialize)]
enum DriveCall {
    OpenClose,
    Control {
        inputs: Vec<IpcBuffer>,
        outputs: Vec<IpcBuffer>,
    },
    Invalid,
    Unsupported,
}

/// `Transport::ack` address of the acknowledgement a reloaded system software sends.
const RESTARTED: u32 = u32::MAX;
/// Guest time a system-software reload takes (project).
const RELOAD_US: u32 = 20_000;

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Transport {
    request: u32,
    reply: u32,
    control: u32,
    mask: u32,
    ack: Option<(u64, u32)>,
    armed: bool,
    stored: BTreeMap<u32, u32>,
    reported: BTreeSet<u32>,
    descriptors: BTreeMap<i32, Descriptor>,
    #[serde(default)]
    next_generation: u64,
    pending: BTreeMap<u64, VecDeque<Pending>>,
    host_pending: Option<(u64, Pending)>,
    ready: VecDeque<Reply>,
    delivered: bool,
    relaunch_at: Option<u64>,
    #[serde(default)]
    wii: Option<wii::State>,
    #[serde(default)]
    next_read: u64,
    #[serde(default)]
    reads: BTreeMap<u64, WiiRead>,
    #[serde(default)]
    event: Option<HeldRequest>,
    #[serde(default)]
    cover: Vec<HeldRequest>,
    /// Requests that are answered when their descriptor closes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    kept: Vec<HeldRequest>,
    #[serde(default)]
    drive_waiting: VecDeque<DriveRequest>,
    #[serde(skip)]
    drive_active: usize,
    #[serde(default)]
    bluetooth: Bluetooth,
    #[serde(skip)]
    key_offset_change: Option<Change>,
    /// Where the guest keeps its pointer origin, for live mouse input only.
    #[serde(skip)]
    sensor_height: SensorHeight,
    #[serde(skip)]
    cursor_gain: CursorGain,
}

impl Transport {
    pub fn new(bluetooth_address: [u8; 6]) -> Self {
        Self {
            bluetooth: Bluetooth::new(bluetooth_address),
            ..Self::default()
        }
    }

    #[cfg(feature = "desktop")]
    pub fn hci_commands(&self) -> &[(u16, u64)] {
        self.bluetooth.adapter.counts()
    }

    #[cfg(feature = "desktop")]
    pub fn bluetooth_traffic(&self) -> &alchemii_wii::bluetooth::Traffic {
        self.bluetooth.adapter.traffic()
    }

    pub fn plug_remote_extension(
        &mut self,
        index: usize,
        kind: alchemii_wii::remote::ExtensionKind,
        motion_plus: bool,
        now: u64,
        hz: u32,
    ) {
        let remote = self.bluetooth.adapter.remote_mut(index);
        remote.set_time_ticks(now, hz);
        remote.plug_extension(kind, motion_plus);
    }

    pub fn unknown_extension_keys(&self) -> [u64; 4] {
        std::array::from_fn(|index| {
            self.bluetooth
                .adapter
                .remote(index)
                .unknown_extension_keys()
        })
    }

    pub fn sample_remotes(&mut self, field: u64, cx: &mut Context<'_>) {
        self.bluetooth.adapter.set_time(cx.time, cx.hz);
        if cx.host.radio().is_some() {
            return;
        }
        cx.host
            .mouse_remote_connection(self.bluetooth.adapter.remote_connected(0));
        let defaults = cx.services.picture_defaults;
        let (wii, height, ram) = (&self.wii, &mut self.sensor_height, &*cx.ram);
        let gain = self.cursor_gain;
        let mut view = None;
        cx.host.sample_picture_settings(field, &mut || {
            let settings = wii
                .as_ref()
                .map_or(defaults, |state| state.picture_settings(defaults));
            let origin = height.sample(ram);
            *view.insert(PictureView {
                settings,
                origin,
                gain: gain.gain(settings.widescreen),
            })
        });
        for index in 0..4 {
            let input = cx.host.remote(index, field, cx.time);
            if index == 0
                && let Some(view) = view
            {
                let pointer = input.and_then(|input| input.pointer);
                self.cursor_gain.sample(view.settings, view.origin, pointer);
            }
            let kind = cx.host.remote_extension(index, field);
            let motion_plus = cx.host.remote_motion_plus(index, field);
            if kind.is_some() || motion_plus.is_some() {
                let remote = self.bluetooth.adapter.remote_mut(index);
                let plugged = remote.extension();
                let wanted = (kind.unwrap_or(plugged.0), motion_plus.unwrap_or(plugged.1));
                if wanted != plugged {
                    remote.plug_extension(wanted.0, wanted.1);
                }
            }
            let accessory = cx.host.remote_accessory(index);
            // The real Remote is still being set up: not there yet for the guest.
            let input = input.filter(|_| accessory.as_ref().is_none_or(|own| own.is_ready()));
            let adapter = &mut self.bluetooth.adapter;
            adapter.set_remote_accessory(index, accessory, cx.time, cx.hz);
            adapter.set_remote(index, input, cx.time, cx.hz);
        }
        self.sync_remote_output(cx);
    }

    /// The title places a cursor with the library's routine.
    pub fn cursor_called(&mut self, call: crate::library::CursorCall) {
        self.cursor_gain.called(call);
    }

    fn sync_remote_output(&mut self, cx: &mut Context<'_>) {
        for index in 0..4 {
            let remote = self.bluetooth.adapter.remote(index);
            let state = (remote.leds(), remote.rumble());
            if state != self.bluetooth.last_output[index] {
                self.bluetooth.last_output[index] = state;
                cx.host.remote_output(index, state.0, state.1);
            }
        }
    }

    pub fn initialize(&mut self, disc: &wii::DiscInfo) {
        self.wii = Some(wii::State::new(disc));
    }

    #[cfg(feature = "desktop")]
    pub fn boot_progressive(&mut self, progressive: bool) -> Option<u8> {
        self.wii.as_mut()?.boot_progressive(progressive)
    }

    pub fn boot_storage(
        &mut self,
        mut initial: Vec<Change>,
        files: &wii::BootFiles,
        executable: Option<ExtensionExecutable<'_>>,
    ) -> Result<Option<Arc<KeyBlock>>, StorageError> {
        let key_path = executable
            .as_ref()
            .map(|executable| format!("{KEY_OFFSET_PREFIX}{:016x}", executable.title));
        let mut cached_offset = None;
        let mut had_cache = false;
        initial.retain(|change| {
            let path = match change {
                Change::File { path, .. }
                | Change::Directory { path, .. }
                | Change::SparseFile { path, .. }
                | Change::Removed { path }
                | Change::Keep { path } => path,
            };
            if path.starts_with(KEY_OFFSET_PREFIX) {
                if Some(path) == key_path.as_ref()
                    && let Change::File { contents, .. } = change
                {
                    had_cache = true;
                    cached_offset = <[u8; 8]>::try_from(contents.as_slice())
                        .ok()
                        .and_then(|bytes| usize::try_from(u64::from_be_bytes(bytes)).ok());
                }
                return false;
            }
            if let Change::File { contents, .. } = change
                && let Some(index) = (0..4).find(|&index| path == &remote_storage_path(index))
            {
                self.bluetooth
                    .adapter
                    .remote_mut(index)
                    .load_eeprom(contents);
                return false;
            }
            true
        });
        self.wii
            .as_mut()
            .expect("Wii service is initialized")
            .boot_storage(initial, files)?;
        let source = executable.and_then(|executable| {
            KeyBlock::find(executable.sections, executable.hash, cached_offset)
        });
        self.key_offset_change = key_path.and_then(|path| match source.as_ref() {
            Some((offset, _)) if Some(*offset) != cached_offset => Some(Change::File {
                path,
                attributes: Default::default(),
                contents: (*offset as u64).to_be_bytes().to_vec(),
            }),
            None if had_cache => Some(Change::Removed { path }),
            _ => None,
        });
        let block = source.map(|(_, block)| Arc::new(block));
        self.set_extension_key_block(block.as_ref());
        Ok(block)
    }

    fn set_extension_key_block(&mut self, block: Option<&Arc<KeyBlock>>) {
        for index in 0..4 {
            self.bluetooth
                .adapter
                .remote_mut(index)
                .set_extension_key_block(block.cloned());
        }
    }

    #[cfg(feature = "desktop")]
    pub fn install_channel(&mut self, wad: &alchemii_disc::Wad) -> Result<(), String> {
        let state = self.wii.as_mut().expect("Wii service is initialized");
        // What an installed title shares with others stays where they all find it.
        let map = state
            .storage
            .file_contents(alchemii_disc::installed::SHARED_MAP)
            .map(std::borrow::Cow::into_owned)
            .unwrap_or_default();
        let shared: Vec<bool> = wad
            .contents
            .iter()
            .map(|content| {
                content.shared
                    && alchemii_disc::installed::shared_content(&map, &content.sha1)
                        .is_some_and(|path| state.storage.file_size(&path).is_some())
            })
            .collect();
        state
            .install_channel(
                wad.title,
                &wad.metadata,
                &wad.ticket,
                wad.contents
                    .iter()
                    .zip(shared)
                    .filter(|(_, shared)| !shared)
                    .map(|(content, _)| (content.id, content.bytes.as_slice())),
            )
            .map_err(|error| error.to_string())
    }

    pub fn widescreen_preference(&self) -> Option<bool> {
        self.wii.as_ref()?.widescreen_preference()
    }

    #[cfg(test)]
    pub fn storage(&mut self) -> &mut alchemii_wii::storage::Storage {
        &mut self.wii.as_mut().expect("Wii services").storage
    }

    pub fn storage_changes(&mut self, flush: bool) -> Vec<Change> {
        let Some(state) = &mut self.wii else {
            return Vec::new();
        };
        if flush {
            state.storage.flush();
        }
        let mut changes = state.storage.take_changes();
        changes.extend(self.key_offset_change.take());
        for index in 0..4 {
            let remote = self.bluetooth.adapter.remote_mut(index);
            if remote.eeprom_changed() {
                changes.push(Change::File {
                    path: remote_storage_path(index),
                    attributes: Default::default(),
                    contents: remote.eeprom().to_vec(),
                });
            }
        }
        changes
    }

    /// The storage area for a state. What the guest wrote then waits for the host.
    pub fn save_storage(&mut self, own: &str) -> Option<Saved> {
        let storage = &mut self.wii.as_mut()?.storage;
        let saved = storage.save(own);
        storage.flush();
        Some(saved)
    }

    /// The same of a state from before version 8, which has the whole area.
    pub fn legacy_storage(&mut self, own: &str) -> Option<Saved> {
        let storage = std::mem::take(&mut self.wii.as_mut()?.storage);
        Some(storage.save(own))
    }

    /// Whether [`Self::take_storage`] will do. Changes nothing.
    pub fn accepts_storage(&self, saved: &Saved, own_too: bool) -> Result<(), String> {
        self.wii.as_ref().map_or_else(
            || Err("the state is not one of this console".into()),
            |state| state.storage.accepts(saved, own_too),
        )
    }

    /// Carries on with the storage area of `running`, the machine a state is loaded into, and
    /// with what its Remotes store. `saved` is the state's part of it.
    pub fn take_storage(
        &mut self,
        running: &mut Self,
        saved: Saved,
        own_too: bool,
    ) -> Result<(), StorageError> {
        self.key_offset_change = running.key_offset_change.take();
        for index in 0..4 {
            self.bluetooth
                .adapter
                .remote_mut(index)
                .load_eeprom(running.bluetooth.adapter.remote(index).eeprom());
        }
        if let (Some(state), Some(running)) = (&mut self.wii, &mut running.wii) {
            state.storage = std::mem::take(&mut running.storage);
            state.storage.restore(saved, own_too)?;
        }
        Ok(())
    }

    pub fn restore_legacy_services(&mut self, services: &Services) {
        if self.wii.is_none()
            && let Some(environment) = &services.wii
        {
            self.initialize(&environment.disc);
        }
        self.set_extension_key_block(services.extension_key_block.as_ref());
        // Older snapshots can have multiple unfinished drive operations. Let
        // them complete before starting a request under the new ordering.
        if self.wii.is_some() && !services.custom.contains_key(DRIVE_PATH) {
            self.drive_active = self.reads.len() + self.cover.len();
            for read in self.reads.values_mut() {
                read.pending.drive = true;
            }
            for wait in &mut self.cover {
                wait.pending.drive = true;
            }
            for request in self.pending.values_mut().flatten() {
                request.drive |= matches!(request.response, PendingResponse::Wii(_))
                    && (request.open_path.as_deref() == Some(DRIVE_PATH)
                        || self.descriptors.get(&request.fd).is_some_and(|descriptor| {
                            descriptor.path() == DRIVE_PATH
                                && descriptor.generation() == request.generation
                        }));
                self.drive_active += usize::from(request.drive);
            }
        }
    }

    pub fn reads(&self) -> impl Iterator<Item = (u64, &wii::DiscRead)> {
        self.reads.iter().filter_map(|(&id, entry)| {
            let PendingResponse::Wii(response) = &entry.pending.response else {
                return None;
            };
            let Effect::Read(read) = &response.effect else {
                return None;
            };
            Some((id, read))
        })
    }

    pub fn complete_wii_read(
        &mut self,
        id: u64,
        data: Option<Vec<u8>>,
        time: u64,
        changed: &[(u64, Vec<u8>)],
    ) -> bool {
        let Some(WiiRead { due, mut pending }) = self.reads.remove(&id) else {
            return false;
        };
        let PendingResponse::Wii(response) = &mut pending.response else {
            unreachable!()
        };
        let Effect::Read(read) = &response.effect else {
            unreachable!()
        };
        let data = if read.source == wii::DiscSource::Raw {
            let mut data = data.unwrap_or_default();
            data.resize(read.size as usize, 0);
            wii::show_changed(changed, read.offset, &mut data);
            Some(data)
        } else {
            data.filter(|data| data.len() == read.size as usize)
        };
        if let Some(data) = data {
            if !data.is_empty() {
                response.writes.push(wii::Write {
                    address: read.address,
                    data,
                });
            }
        } else {
            response.result = 2;
        }
        self.queue(due.max(time), pending);
        true
    }

    pub fn button(&mut self, button: wii::Button, cx: &mut Context<'_>) {
        self.release_event(button.event(), cx.time);
    }

    pub fn cover_closed(&mut self, cx: &mut Context<'_>) {
        if cx
            .services
            .wii
            .as_ref()
            .is_some_and(|env| env.disc.installed_title.is_some())
        {
            return;
        }
        for mut wait in std::mem::take(&mut self.cover) {
            let PendingResponse::Wii(response) = &mut wait.pending.response else {
                unreachable!()
            };
            response.effect = Effect::None;
            self.queue(wait.due.max(cx.time), wait.pending);
        }
    }

    fn release_event(&mut self, bits: u32, time: u64) {
        let Some(HeldRequest { due, mut pending }) = self.event.take() else {
            return;
        };
        let PendingResponse::Wii(response) = &mut pending.response else {
            unreachable!()
        };
        let Effect::Event(address) = response.effect else {
            unreachable!()
        };
        response.effect = Effect::None;
        response.writes.push(wii::Write {
            address,
            data: bits.to_be_bytes().to_vec(),
        });
        self.queue(due.max(time), pending);
    }

    fn queue(&mut self, due: u64, pending: Pending) {
        self.pending.entry(due).or_default().push_back(pending);
    }

    pub fn read(&mut self, offset: u32, cx: &mut Context<'_>) -> u32 {
        match offset {
            0 => self.request,
            4 => self.control,
            8 => self.reply,
            0x30 => self.flags(),
            0x34 => self.mask,
            0x214 => 0x11,
            _ => {
                self.report(offset, cx);
                self.stored.get(&offset).copied().unwrap_or_default()
            }
        }
    }

    pub fn write(&mut self, offset: u32, bits: u32, cx: &mut Context<'_>) {
        match offset {
            0 => self.request = bits,
            4 => {
                merge(&mut self.control, ENABLE_ACK | ENABLE_REPLY, bits);
                self.control &= !(bits & (ACK | REPLY));
                if bits & EXECUTE != 0 && self.ack.is_none() {
                    self.control |= EXECUTE;
                    self.ack = Some((cx.time.saturating_add(micros(cx.hz, 40)), self.request));
                }
                if bits & RELAUNCH != 0 {
                    self.armed = true;
                }
                if self.armed && self.control & REPLY == 0 && !self.ready.is_empty() {
                    self.relaunch_at = Some(cx.time);
                }
            }
            // The interrupt source is level-driven, so clearing its flag while a source
            // remains active immediately reasserts it.
            8 | 0x30 | 0x214 => {}
            0x34 => self.mask = bits,
            _ => {
                self.report(offset, cx);
                self.stored.insert(offset, bits);
            }
        }
    }

    fn report(&mut self, offset: u32, cx: &mut Context<'_>) {
        if !matches!(
            offset,
            0x18 | 0x24 | 0xc0 | 0xc4 | 0xc8 | 0xdc | 0xe0 | 0xe4
        ) && self.reported.insert(offset)
        {
            cx.host.log(&format!(
                "unknown system controller register at {:#010x}",
                IPC + offset
            ));
        }
    }

    fn flags(&self) -> u32 {
        if (self.control & ACK != 0 && self.control & ENABLE_ACK != 0)
            || (self.control & REPLY != 0 && self.control & ENABLE_REPLY != 0)
        {
            IRQ
        } else {
            0
        }
    }

    pub fn interrupt(&self) -> bool {
        self.flags() & self.mask != 0
    }

    pub fn deadlines(&self) -> [u64; 3] {
        [
            self.ack.map_or(u64::MAX, |(time, _)| time),
            self.pending
                .first_key_value()
                .map_or(u64::MAX, |(&time, _)| time)
                .min(self.bluetooth.deadline().unwrap_or(u64::MAX)),
            self.relaunch_at.unwrap_or(u64::MAX),
        ]
    }

    fn resolve_request_copies(&self, cx: &mut Context<'_>, address: u32) {
        if cx
            .render_output
            .as_ref()
            .is_none_or(|output| !output.has_pending_copies())
        {
            return;
        }
        // Resolve the block before deciding which service will consume it.
        let request = cx.read_dma_ram(address, 64).map(|block| {
            (
                word(block, 0),
                word(block, 2) as i32,
                word(block, 3),
                word(block, 4),
                word(block, 5),
                word(block, 6),
            )
        });
        // Stock DI controls capture only the block at acknowledgement. Their
        // input is read at drive start, potentially after another DMA completes.
        if let Some((6, fd, ..)) = request
            && self
                .descriptors
                .get(&fd)
                .is_some_and(|fd| cx.services.stock_drive(fd.path()))
            // Keep the full drain if the sink declined the block readback.
            && cx.probe_ram(address, 64).is_some()
        {
            return;
        }
        // Stock Bluetooth vectors read only the table and its buffers. Other
        // services may follow additional pointers, so keep the full drain.
        if let Some((7, fd, number, inputs, outputs, table)) = request
            && let Some(fd) = self.descriptors.get(&fd)
            && cx.services.bluetooth(fd.path())
            && !cx.services.custom.contains_key(fd.path())
            && bluetooth::resolve_request_copies(cx, number, inputs, outputs, table)
        {
            return;
        }
        cx.resolve_all_copies();
    }

    pub fn acknowledge(&mut self, cx: &mut Context<'_>, disc_present: bool) {
        let Some((_, address)) = self.ack.take() else {
            return;
        };
        if address == RESTARTED {
            // The restarted system software announces itself with an acknowledgement that
            // belongs to no request (03b section 4).
            self.control |= ACK;
            return;
        }
        self.control = self.control & !EXECUTE | ACK;

        let mut pending = Pending {
            valid_block: false,
            address,
            command: 0,
            fd: 0,
            generation: None,
            open_path: None,
            open_mode: 0,
            description: "invalid request block".into(),
            response: PendingResponse::Legacy(IpcResponse::Immediate(-4)),
            number: 0,
            drive: false,
            observation: cx.report.as_ref().map(|_| TransportRequest {
                path: None,
                command: None,
                request: None,
                details: None,
            }),
        };
        self.resolve_request_copies(cx, address);
        let guarded = self.guard(address, cx);
        if let Some(block) = cx.read_ram(address, 64) {
            pending.valid_block = true;
            pending.command = word(block, 0);
            pending.fd = word(block, 2) as i32;
            pending.number = word(block, 3);
            let arg = |i: usize| word(block, i + 3);
            let buffer = |i| IpcBuffer {
                address: arg(i),
                length: arg(i + 1),
            };
            let path = if pending.command == 1 {
                cx.path(arg(0))
            } else {
                self.descriptors.get(&pending.fd).map(|descriptor| {
                    pending.generation = descriptor.generation();
                    descriptor.path()
                })
            };
            pending.description = if pending.command == 1 {
                let path = path.map_or_else(|| "<invalid>".into(), |path| format!("{path:?}"));
                format!("open path={path} mode={}", arg(1))
            } else {
                let description = format!("command={} fd={}", pending.command, pending.fd);
                if let Some(path) = path.filter(|path| {
                    cx.services.builtin(path).is_some() || !cx.services.custom.contains_key(*path)
                }) {
                    format!("{description} path={path:?}")
                } else {
                    description
                }
            };
            use std::fmt::Write as _;
            let call = match pending.command {
                1 => {
                    pending.open_mode = arg(1);
                    Some(IpcCall::Open { mode: arg(1) })
                }
                2 => Some(IpcCall::Close),
                3 | 4 => {
                    let data = buffer(0);
                    write!(pending.description, " length={}", data.length)
                        .expect("writing to a String cannot fail");
                    Some(if pending.command == 3 {
                        IpcCall::Read(data)
                    } else {
                        IpcCall::Write(data)
                    })
                }
                5 => Some(IpcCall::Seek {
                    offset: arg(0) as i32,
                    origin: arg(1),
                }),
                6 => {
                    let (input, output) = (buffer(1), buffer(3));
                    write!(
                        pending.description,
                        " request={} input={} output={}",
                        arg(0),
                        input.length,
                        output.length
                    )
                    .expect("writing to a String cannot fail");
                    Some(IpcCall::Control {
                        number: arg(0),
                        input,
                        output,
                    })
                }
                7 => {
                    write!(
                        pending.description,
                        " request={} inputs={} outputs={}",
                        arg(0),
                        arg(1),
                        arg(2)
                    )
                    .expect("writing to a String cannot fail");
                    cx.vectors(arg(3), arg(1), arg(2)).map(|(inputs, outputs)| {
                        let total = |vectors: IpcVectors<'_>| {
                            vectors.iter().map(|b| u64::from(b.length)).sum::<u64>()
                        };
                        write!(
                            pending.description,
                            " input_bytes={} output_bytes={}",
                            total(inputs),
                            total(outputs)
                        )
                        .expect("writing to a String cannot fail");
                        IpcCall::VectoredControl {
                            number: arg(0),
                            inputs,
                            outputs,
                        }
                    })
                }
                _ => None,
            };
            if let Some(report) = cx.report.as_ref() {
                let descriptor = self.descriptors.get(&pending.fd);
                let kind = match path {
                    Some("/dev/fs") => Some(ServiceKind::FileSystem),
                    Some("/dev/es") => Some(ServiceKind::Es),
                    Some(path)
                        if self.wii.is_some()
                            && !path.starts_with("/dev/")
                            && (pending.command == 1 && !cx.services.contains(path)
                                || descriptor.and_then(Descriptor::file).is_some()) =>
                    {
                        Some(ServiceKind::FileSystem)
                    }
                    _ => None,
                };
                let details = kind
                    .filter(|&kind| report.wants_failure_details(kind))
                    .map(|kind| {
                        let CallDetails {
                            input_sizes,
                            output_sizes,
                            seek,
                            paths,
                        } = cx.call_details(path == Some("/dev/fs"), call.as_ref());
                        TransportDetails {
                            request_cycle: cx.time,
                            mode: if pending.command == 1 {
                                Some(pending.open_mode)
                            } else {
                                descriptor.and_then(Descriptor::mode)
                            },
                            paths,
                            input_sizes,
                            output_sizes,
                            seek,
                            fd: pending.fd,
                            back_chain: stack_back_chain(cx.cpu.gpr[1], 16, |address| {
                                let (physical, _) = crate::Machine::translate_cpu(
                                    cx.cpu, cx.profile, address, false, false,
                                )
                                .ok()?;
                                Some(word(cx.read_ram(physical, 4)?, 0))
                            }),
                            kind,
                        }
                    });
                pending.observation = Some(TransportRequest {
                    path: path.map(str::to_owned),
                    command: Some(pending.command),
                    request: matches!(pending.command, 6 | 7).then_some(pending.number),
                    details,
                });
            }
            if path.is_some_and(|path| {
                cx.services.builtin(path).is_some() || cx.services.bluetooth(path)
            }) && !matches!(pending.command, 1..=7)
            {
                pending.description.push_str(" unsupported");
            }
            if path.is_some_and(|path| cx.services.stock_drive(path)) {
                pending.drive = true;
                if pending.command == 1 {
                    pending.open_path = Some(DRIVE_PATH.to_owned());
                }
                let call = match call {
                    Some(IpcCall::Open { .. } | IpcCall::Close) => DriveCall::OpenClose,
                    Some(IpcCall::Control { input, output, .. }) => DriveCall::Control {
                        inputs: vec![input],
                        outputs: vec![output],
                    },
                    Some(IpcCall::VectoredControl {
                        inputs, outputs, ..
                    }) => DriveCall::Control {
                        inputs: inputs.iter().take(4).collect(),
                        outputs: outputs.iter().take(MOST_OUTPUTS).collect(),
                    },
                    Some(_) => DriveCall::Unsupported,
                    None => DriveCall::Invalid,
                };
                self.drive_waiting.push_back(DriveRequest {
                    pending,
                    call,
                    reply_floor: cx.time.saturating_add(micros(cx.hz, 100)),
                });
                self.start_drive(cx, disc_present);
                return;
            }
            if let Some(response) = guarded {
                pending.response = PendingResponse::Wii(response);
            } else if let (Some(path), Some(call)) = (path, call) {
                if let Some(service) = cx.services.custom.get(path) {
                    if pending.command == 1 {
                        pending.open_path = Some(path.to_owned());
                    }
                    pending.response = PendingResponse::Legacy(service.request(call));
                } else if cx.services.bluetooth(path) {
                    if matches!(call, IpcCall::Open { .. }) {
                        pending.open_path = Some(path.to_owned());
                        pending.response = PendingResponse::Legacy(IpcResponse::Immediate(0));
                    } else if let Ok(transfer) = bluetooth::request(call, cx) {
                        pending.response = PendingResponse::Bluetooth(transfer);
                    }
                } else if let Some(service) = cx.services.builtin(path) {
                    if pending.command == 1 {
                        pending.open_path = Some(path.to_owned());
                    }
                    let response = self.builtin(service, call, cx, disc_present);
                    if response.unsupported {
                        pending.description.push_str(" unsupported");
                    }
                    pending.response = PendingResponse::Wii(response);
                } else if pending.command == 1 {
                    if self.wii.is_some() && !path.starts_with("/dev/") {
                        pending.open_path = Some(path.to_owned());
                        pending.response = PendingResponse::Legacy(IpcResponse::Immediate(0));
                    } else {
                        pending.response = PendingResponse::Legacy(IpcResponse::Immediate(-6));
                    }
                } else if let Some(file) =
                    self.descriptors.get(&pending.fd).and_then(Descriptor::file)
                {
                    pending.response = PendingResponse::Wii(self.file(file, call, cx));
                }
            }
        }
        self.schedule_response(pending, cx.time.saturating_add(micros(cx.hz, 100)), cx);
    }

    fn start_drive(&mut self, cx: &mut Context<'_>, disc_present: bool) {
        if self.drive_active != 0 {
            return;
        }
        let Some(DriveRequest {
            mut pending,
            call,
            reply_floor,
        }) = self.drive_waiting.pop_front()
        else {
            return;
        };
        let response = if pending.command != 1
            && !self.descriptors.get(&pending.fd).is_some_and(|descriptor| {
                descriptor.path() == DRIVE_PATH && descriptor.generation() == pending.generation
            }) {
            wii::Response::result(-4)
        } else {
            match call {
                DriveCall::OpenClose => wii::Response::result(0),
                DriveCall::Invalid => wii::Response::result(-4),
                DriveCall::Unsupported => wii::Response::unsupported(-4),
                DriveCall::Control { inputs, outputs } => {
                    // Spec 03b §5. Both scalar controls and vectored partition
                    // opens read the command in the first input. The descriptors
                    // are fixed at acknowledgement, but a GPU copy can land
                    // before a queued command starts. Output and reply writes
                    // go through write_ram at completion and delivery.
                    if let Some(input) = inputs.first()
                        && input.length >= 0x20
                        && cx
                            .render_output
                            .as_ref()
                            .is_some_and(|out| out.has_pending_copies())
                        && cx.read_ram(input.address, input.length as usize).is_some()
                    {
                        let _ = cx.read_dma_ram(input.address, 0x20);
                    }
                    self.control(
                        wii::Service::Di,
                        wii::Control {
                            number: pending.number,
                            vectored: pending.command == 7,
                            inputs: &inputs,
                            outputs: &outputs,
                        },
                        cx,
                        disc_present,
                    )
                }
            }
        };
        if response.unsupported {
            pending.description.push_str(" unsupported");
        }
        pending.response = PendingResponse::Wii(response);
        self.drive_active = 1;
        self.schedule_response(pending, reply_floor, cx);
    }

    fn schedule_response(&mut self, mut pending: Pending, reply_floor: u64, cx: &mut Context<'_>) {
        let delay = match &pending.response {
            PendingResponse::Legacy(IpcResponse::Delayed { microseconds, .. }) => {
                micros(cx.hz, *microseconds)
            }
            PendingResponse::Wii(response) => response.delay,
            _ => 0,
        };
        let due = cx.time.saturating_add(delay).max(reply_floor);
        if pending.command == 2 {
            let closed = |held: &mut HeldRequest| {
                (held.pending.fd, held.pending.generation) == (pending.fd, pending.generation)
            };
            for held in self.kept.extract_if(.., closed).collect::<Vec<_>>() {
                self.queue(due, held.pending);
            }
        }
        if let PendingResponse::Wii(response) = &mut pending.response {
            match response.effect {
                Effect::ReloadIos => {
                    // The request is acknowledged and never replied to: the system software
                    // restarts and every descriptor closes (03b section 4).
                    self.reload_ios();
                    self.ack = Some((cx.time.saturating_add(micros(cx.hz, RELOAD_US)), RESTARTED));
                    let message = format!("ipc time={} {} reload", cx.time, pending.description);
                    if let (Some(report), Some(observation)) =
                        (cx.report.as_mut(), pending.observation)
                    {
                        report.record_transport(observation, 0, cx.time, &message);
                    }
                    cx.host.transport_log(&message);
                    return;
                }
                Effect::Launch(title) => {
                    cx.launch = Some(title);
                    let message = format!(
                        "ipc time={} {} launch={title:016x}",
                        cx.time, pending.description
                    );
                    if let (Some(report), Some(observation)) =
                        (cx.report.as_mut(), pending.observation)
                    {
                        report.record_transport(observation, 0, cx.time, &message);
                    }
                    cx.host.transport_log(&message);
                    return;
                }
                Effect::LaunchDisc(code) => {
                    cx.launch_disc = Some(code);
                    cx.host.transport_log(&format!(
                        "ipc time={} {} launch disc={}",
                        cx.time,
                        pending.description,
                        code.escape_ascii()
                    ));
                    return;
                }
                Effect::FormatRefused(ref path) => {
                    let message = format!("ipc time={} format refused at {path}", cx.time);
                    cx.format_refused = Some(path.clone());
                    cx.host.log(&message);
                    return;
                }
                Effect::Read(_) => {
                    self.reads.insert(self.next_read, WiiRead { due, pending });
                    self.next_read += 1;
                    cx.yield_requested = true;
                    return;
                }
                Effect::Event(_) if self.event.is_none() => {
                    self.event = Some(HeldRequest { due, pending });
                    return;
                }
                Effect::Event(_) => *response = wii::Response::result(-6),
                Effect::WaitCover => {
                    self.cover.push(HeldRequest { due, pending });
                    return;
                }
                Effect::UntilClose => {
                    response.effect = Effect::None;
                    self.kept.push(HeldRequest { due, pending });
                    return;
                }
                Effect::Release => {
                    self.release_event(0, due);
                }
                _ => {}
            }
        }
        self.queue(due, pending);
    }

    fn builtin(
        &mut self,
        service: wii::Service,
        call: IpcCall<'_>,
        cx: &Context<'_>,
        disc_present: bool,
    ) -> wii::Response {
        if matches!(service, wii::Service::Fs)
            && self.wii.as_ref().is_some_and(|state| state.fs_shutdown)
            && !matches!(call, IpcCall::Close)
        {
            return wii::Response::result(-119);
        }
        match call {
            IpcCall::Open { .. } | IpcCall::Close => wii::Response::result(0),
            IpcCall::Control {
                number,
                input,
                output,
            } => self.control(
                service,
                wii::Control {
                    number,
                    vectored: false,
                    inputs: &[input],
                    outputs: &[output],
                },
                cx,
                disc_present,
            ),
            IpcCall::VectoredControl {
                number,
                inputs,
                outputs,
            } => {
                // Counts above these limits cannot match any built-in request shape.
                let inputs: Vec<_> = inputs.iter().take(4).collect();
                let outputs: Vec<_> = outputs.iter().take(MOST_OUTPUTS).collect();
                self.control(
                    service,
                    wii::Control {
                        number,
                        vectored: true,
                        inputs: &inputs,
                        outputs: &outputs,
                    },
                    cx,
                    disc_present,
                )
            }
            _ => wii::Response::unsupported(-4),
        }
    }

    fn control(
        &mut self,
        service: wii::Service,
        call: wii::Control<'_>,
        cx: &Context<'_>,
        disc_present: bool,
    ) -> wii::Response {
        let environment = cx
            .services
            .wii
            .as_ref()
            .expect("Wii service has an environment");
        let context = wii::RequestContext {
            memory: cx,
            environment,
            time: cx.time,
            hz: cx.hz,
            disc_present: disc_present
                // An installed title has no disc, but the menu may have the owner's choice.
                && (environment.disc.installed_title.is_none()
                    || environment.disc.is_menu()
                        && environment.disc.raw_size != 0
                        && cx.time
                            >= u64::from(environment.disc.inserted_ms) * u64::from(cx.hz) / 1000),
        };
        self.wii
            .as_mut()
            .expect("Wii service has state")
            .control(service, call, &context)
    }

    fn file(&mut self, handle: Handle, call: IpcCall<'_>, cx: &Context<'_>) -> wii::Response {
        let state = self.wii.as_mut().expect("Wii service is initialized");
        if state.fs_shutdown && !matches!(call, IpcCall::Close) {
            return wii::Response::result(-119);
        }
        let storage = &mut state.storage;
        let write = |address, data: Vec<u8>, result| {
            let mut response = wii::Response::result(result);
            if !data.is_empty() {
                response.writes.push(wii::Write { address, data });
            }
            response
        };
        let result = match call {
            IpcCall::Close => return wii::Response::result(0),
            IpcCall::Read(buffer)
                if buffer.length == 0
                    || cx
                        .read_ram(buffer.address, buffer.length as usize)
                        .is_some() =>
            {
                return storage.read(handle, buffer.length).map_or_else(
                    |error| wii::Response::result(error.code()),
                    |data| {
                        let len = data.len() as i32;
                        write(buffer.address, data, len)
                    },
                );
            }
            IpcCall::Write(buffer) => {
                let data = if buffer.length == 0 {
                    &[]
                } else {
                    let Some(data) = cx.read_ram(buffer.address, buffer.length as usize) else {
                        return wii::Response::result(-4);
                    };
                    data
                };
                storage.write(handle, data)
            }
            IpcCall::Seek { offset, origin } => {
                let origin = match origin {
                    0 => Origin::Start,
                    1 => Origin::Current,
                    2 => Origin::End,
                    _ => return wii::Response::result(-101),
                };
                storage.seek(handle, offset, origin)
            }
            IpcCall::Control {
                number: 0x0b,
                input,
                output,
            } => {
                if output.length < 8 {
                    return wii::Response::result(-101);
                }
                if (input.length != 0
                    && cx.read_ram(input.address, input.length as usize).is_none())
                    || cx
                        .read_ram(output.address, output.length as usize)
                        .is_none()
                {
                    return wii::Response::result(-4);
                }
                return storage.position(handle).map_or_else(
                    |error| wii::Response::result(error.code()),
                    |(size, position)| {
                        write(
                            output.address,
                            [size, position]
                                .iter()
                                .flat_map(|value| value.to_be_bytes())
                                .collect(),
                            0,
                        )
                    },
                );
            }
            IpcCall::Read(_) => return wii::Response::result(-4),
            _ => return wii::Response::unsupported(-4),
        };
        wii::Response::result(result.map_or_else(StorageError::code, |value| value as i32))
    }

    pub fn complete(&mut self, cx: &mut Context<'_>, disc_present: bool) -> Option<ReadRequest> {
        let Some(mut next) = self
            .pending
            .first_entry()
            .filter(|next| *next.key() <= cx.time)
        else {
            if let Some(radio) = cx.host.radio() {
                self.complete_bluetooth_event(cx, Some(&*radio));
                self.complete_bluetooth_bulk(cx, Some(&*radio));
                self.bluetooth.poll = (self.bluetooth.first_event_read().is_some()
                    || self.bluetooth.first_bulk_read().is_some())
                .then(|| cx.time + u64::from(cx.hz / 2000).max(1));
                return None;
            }
            self.bluetooth
                .adapter
                .service_link_with_picture_settings(cx.time, cx.hz, || {
                    let defaults = cx.services.picture_defaults;
                    self.wii
                        .as_ref()
                        .map_or(defaults, |state| state.picture_settings(defaults))
                });
            self.sync_remote_output(cx);
            self.complete_bluetooth_event(cx, None);
            self.complete_bluetooth_bulk(cx, None);
            return None;
        };
        let pending = next.get_mut().pop_front();
        if next.get().is_empty() {
            next.remove();
        }
        let pending = pending?;
        let drive = pending.drive;
        match pending.response {
            PendingResponse::Wii(ref response) => {
                let state = self.wii.as_mut().expect("Wii service is initialized");
                let result = response.result;
                for write in &response.writes {
                    cx.write_ram(write.address, &write.data);
                }
                match &response.effect {
                    Effect::Read(read) => state.transferred(read, result == 1),
                    Effect::TransferFailed => state.failed_transfer(),
                    Effect::DriveError(error) => {
                        if matches!(pending.number, 0x71 | 0x8d) {
                            state.failed_transfer();
                        }
                        state.drive_error(*error);
                    }
                    Effect::Stop(action, argument) => cx.stm_stop = Some((*action, *argument)),
                    _ => {}
                }
                self.finish(pending, result, cx);
            }
            PendingResponse::Bluetooth(_) => self.complete_bluetooth(pending, cx),
            PendingResponse::Legacy(
                IpcResponse::Immediate(result) | IpcResponse::Delayed { result, .. },
            ) => {
                self.finish(pending, result, cx);
            }
            PendingResponse::Legacy(IpcResponse::DiscRead { ref request, .. }) => {
                let request = request.clone();
                if cx
                    .read_dma_ram(request.address, request.size as usize)
                    .is_some()
                {
                    self.host_pending = Some((cx.time, pending));
                    return Some(request);
                }
                let PendingResponse::Legacy(IpcResponse::DiscRead { failure, .. }) =
                    pending.response
                else {
                    unreachable!()
                };
                self.finish(pending, failure, cx);
            }
        }
        if drive {
            self.drive_active -= 1;
            self.start_drive(cx, disc_present);
        }
        None
    }

    fn complete_bluetooth(&mut self, pending: Pending, cx: &mut Context<'_>) {
        let PendingResponse::Bluetooth(ref transfer) = pending.response else {
            unreachable!()
        };
        if !self.descriptors.get(&pending.fd).is_some_and(|descriptor| {
            descriptor.path() == BLUETOOTH_PATH && descriptor.generation() == pending.generation
        }) {
            let result = match transfer {
                Transfer::EventRead { .. }
                | Transfer::BulkRead
                | Transfer::BulkDataRead { .. }
                | Transfer::Removal => -6,
                _ => -4,
            };
            self.finish(pending, result, cx);
            return;
        }
        if let (Some(radio), Transfer::Hci(bytes) | Transfer::BulkPacket(bytes)) =
            (cx.host.radio(), transfer)
        {
            let result = radio.send(matches!(transfer, Transfer::Hci(_)), bytes);
            self.finish(pending, result, cx);
            return;
        }
        let result = match transfer {
            Transfer::Close => {
                if let Some(radio) = cx.host.radio() {
                    self.bluetooth.poll = None;
                    radio.clear();
                }
                for wait in std::mem::take(&mut self.bluetooth.waiting) {
                    self.finish(wait.pending, -6, cx);
                }
                0
            }
            Transfer::EventRead { .. }
            | Transfer::BulkRead
            | Transfer::BulkDataRead { .. }
            | Transfer::Removal => {
                if !matches!(transfer, Transfer::Removal) && cx.host.radio().is_some() {
                    self.bluetooth.poll = Some(cx.time);
                }
                self.bluetooth.waiting.push_back(HeldRequest {
                    due: cx.time,
                    pending,
                });
                return;
            }
            Transfer::Hci(bytes) => {
                for notice in self.bluetooth.adapter.command_ready(cx.time, cx.hz, bytes) {
                    let (problem, opcode) = match notice {
                        Notice::UnknownOpcode(opcode) => ("unknown opcode", opcode),
                        Notice::BadLength(opcode) => ("bad command length", opcode),
                    };
                    cx.host.log(&format!("bluetooth {problem} {opcode:#06x}"));
                }
                bytes.len() as i32
            }
            Transfer::BulkPacket(bytes) => {
                if self.bluetooth.adapter.has_present_remote() {
                    self.bluetooth.adapter.bulk_out(cx.time, cx.hz, bytes);
                    self.sync_remote_output(cx);
                } else if !self.bluetooth.reported_bulk {
                    cx.host.log("bluetooth dropped outgoing bulk data");
                    self.bluetooth.reported_bulk = true;
                }
                bytes.len() as i32
            }
            Transfer::BulkOut(length) => {
                if !self.bluetooth.reported_bulk {
                    cx.host.log("bluetooth dropped outgoing bulk data");
                    self.bluetooth.reported_bulk = true;
                }
                i32::from(*length)
            }
            Transfer::PassThrough(length) => i32::from(*length),
        };
        self.finish(pending, result, cx);
    }

    fn complete_bluetooth_event(&mut self, cx: &mut Context<'_>, radio: Option<&dyn super::Radio>) {
        let Some(index) = self.bluetooth.first_event_read() else {
            return;
        };
        let Some(event) = radio.map_or_else(
            || self.bluetooth.adapter.take_event(cx.time),
            |r| r.receive(true),
        ) else {
            return;
        };
        let wait = self
            .bluetooth
            .waiting
            .remove(index)
            .expect("matched Bluetooth request");
        let PendingResponse::Bluetooth(Transfer::EventRead { address, length }) =
            wait.pending.response
        else {
            unreachable!()
        };
        let bytes = &event[..event.len().min(usize::from(length))];
        if !bytes.is_empty() && !cx.write_ram(address, bytes) {
            self.finish(wait.pending, -4, cx);
            return;
        }
        if let Some(radio) = radio {
            radio.delivered(true, bytes);
        }
        self.finish(wait.pending, bytes.len() as i32, cx);
    }

    fn complete_bluetooth_bulk(&mut self, cx: &mut Context<'_>, radio: Option<&dyn super::Radio>) {
        let Some(index) = self.bluetooth.first_bulk_read() else {
            return;
        };
        let Some(packet) = radio.map_or_else(
            || self.bluetooth.adapter.take_bulk(cx.time),
            |r| r.receive(false),
        ) else {
            return;
        };
        let wait = self
            .bluetooth
            .waiting
            .remove(index)
            .expect("matched Bluetooth request");
        let PendingResponse::Bluetooth(Transfer::BulkDataRead { address, length }) =
            wait.pending.response
        else {
            unreachable!()
        };
        let bytes = &packet[..packet.len().min(usize::from(length))];
        if !bytes.is_empty() && !cx.write_ram(address, bytes) {
            self.finish(wait.pending, -4, cx);
            return;
        }
        if let Some(radio) = radio {
            radio.delivered(false, bytes);
        }
        self.finish(wait.pending, bytes.len() as i32, cx);
    }

    pub fn complete_read(&mut self, ok: bool, cx: &mut Context<'_>) -> bool {
        let Some((time, pending)) = self.host_pending.take() else {
            return false;
        };
        cx.time = time;
        let PendingResponse::Legacy(IpcResponse::DiscRead {
            success, failure, ..
        }) = pending.response
        else {
            unreachable!()
        };
        self.finish(pending, if ok { success } else { failure }, cx);
        true
    }

    /// A system-software reload (03b section 4): every descriptor closes, files included.
    fn reload_ios(&mut self) {
        self.kept.clear();
        let state = self.wii.as_mut().expect("Wii service is initialized");
        for descriptor in std::mem::take(&mut self.descriptors).into_values() {
            if let Some(file) = descriptor.file() {
                let _ = state.storage.close(file);
            }
        }
        state.reload_ios();
    }

    fn finish(&mut self, pending: Pending, mut result: i32, cx: &mut Context<'_>) {
        if result >= 0 {
            if let Some(path) = pending.open_path {
                result = self.open(path, pending.open_mode, cx.services);
            } else if pending.command == 2 {
                if self
                    .descriptors
                    .get(&pending.fd)
                    .is_some_and(|handle| handle.generation() == pending.generation)
                {
                    let descriptor = self
                        .descriptors
                        .remove(&pending.fd)
                        .expect("descriptor generation was checked");
                    if let Some(file) = descriptor.file() {
                        result = self
                            .wii
                            .as_mut()
                            .expect("Wii service is initialized")
                            .storage
                            .close(file)
                            .map_or_else(StorageError::code, |()| 0);
                    }
                } else {
                    result = -4;
                }
            }
        }
        let mut reply = [0; 12];
        reply[..4].copy_from_slice(&8u32.to_be_bytes());
        reply[4..8].copy_from_slice(&result.to_be_bytes());
        reply[8..].copy_from_slice(&pending.command.to_be_bytes());
        let message = format!(
            "ipc time={} {} result={result}",
            cx.time, pending.description
        );
        if let (Some(report), Some(observation)) = (cx.report.as_mut(), pending.observation) {
            report.record_transport(observation, result, cx.time, &message);
        }
        cx.host.transport_log(&message);
        self.ready.push_back(Reply {
            address: pending.address,
            words: pending.valid_block.then_some(reply),
        });
        self.deliver(cx);
    }

    fn open(&mut self, path: String, mode: u32, services: &Services) -> i32 {
        let stored = !services.contains(&path);
        let count = |matches: fn(&Descriptor) -> bool| {
            self.descriptors
                .values()
                .filter(|entry| matches(entry))
                .count()
        };
        if path == "/dev/es" && count(|entry| entry.path() == "/dev/es") >= 3 {
            return -1016;
        }
        if services.bluetooth(&path) && count(|entry| entry.path() == BLUETOOTH_PATH) != 0 {
            return -2;
        }
        let Some(fd) = (0..32).find(|fd| !self.descriptors.contains_key(fd)) else {
            return -5;
        };
        let mut file = None;
        if (stored || path == "/dev/fs")
            && let Some(state) = &mut self.wii
        {
            if state.fs_shutdown {
                return -119;
            }
            if count(|entry| entry.path() == "/dev/fs" || entry.file().is_some()) >= 16 {
                return -109;
            }
            if stored {
                if !matches!(mode, 1..=3) {
                    return -101;
                }
                match state.storage.open(&path, mode & 1 != 0, mode & 2 != 0) {
                    Ok(handle) => file = Some(handle),
                    Err(error) => return error.code(),
                }
            }
        }
        self.descriptors.insert(
            fd,
            Descriptor::Open {
                path,
                generation: self.next_generation,
                file,
                mode: Some(mode),
            },
        );
        self.next_generation += 1;
        fd
    }

    pub fn relaunch(&mut self, cx: &mut Context<'_>) {
        self.relaunch_at = None;
        self.deliver(cx);
    }

    fn deliver(&mut self, cx: &mut Context<'_>) {
        if self.control & REPLY == 0
            && (!self.delivered || self.armed)
            && let Some(reply) = self.ready.pop_front()
        {
            if let Some(words) = reply.words {
                cx.write_ram(reply.address, &words);
            }
            self.reply = reply.address;
            self.control |= REPLY;
            self.delivered = true;
            self.armed = false;
        }
    }

    pub fn valid_state(&self, services: &Services) -> bool {
        self.bluetooth.adapter.valid_state()
            && self.wii.is_some() == services.wii.is_some()
            && self.descriptors.values().all(|descriptor| {
                services.contains(descriptor.path())
                    || (self.wii.is_some() && descriptor.file().is_some())
            })
            && self
                .pending
                .values()
                .flatten()
                .chain(self.host_pending.iter().map(|(_, pending)| pending))
                .chain(self.drive_waiting.iter().map(|request| &request.pending))
                .all(|request| {
                    request.open_path.as_ref().is_none_or(|path| {
                        services.contains(path)
                            || (self.wii.is_some() && !path.starts_with("/dev/"))
                    })
                })
    }
}

impl wii::Memory for Context<'_> {
    fn read(&self, address: u32, size: usize) -> Option<&[u8]> {
        self.read_ram(address, size)
    }
}

#[derive(Default)]
struct CallDetails {
    input_sizes: Vec<u32>,
    output_sizes: Vec<u32>,
    seek: Option<(i32, u32)>,
    paths: Vec<String>,
}

impl Context<'_> {
    fn call_details(&self, fs: bool, call: Option<&IpcCall<'_>>) -> CallDetails {
        let mut details = CallDetails::default();
        match call {
            Some(IpcCall::Read(buffer)) => details.output_sizes.push(buffer.length),
            Some(IpcCall::Write(buffer)) => details.input_sizes.push(buffer.length),
            Some(IpcCall::Seek { offset, origin }) => details.seek = Some((*offset, *origin)),
            Some(IpcCall::Control {
                number,
                input,
                output,
            }) => {
                details.input_sizes.push(input.length);
                details.output_sizes.push(output.length);
                if fs {
                    details.paths = wii::fs_request_paths(*number, false, *input, self);
                }
            }
            Some(IpcCall::VectoredControl {
                number,
                inputs,
                outputs,
            }) => {
                details.input_sizes = inputs.iter().map(|buffer| buffer.length).collect();
                details.output_sizes = outputs.iter().map(|buffer| buffer.length).collect();
                if fs && let Some(input) = inputs.iter().next() {
                    details.paths = wii::fs_request_paths(*number, true, input, self);
                }
            }
            _ => {}
        }
        details
    }

    fn path(&self, address: u32) -> Option<&str> {
        let tail = self.ram_tail(address)?;
        let end = tail.iter().position(|&byte| byte == 0)?;
        std::str::from_utf8(&tail[..end]).ok()
    }

    fn vectors(
        &self,
        address: u32,
        inputs: u32,
        outputs: u32,
    ) -> Option<(IpcVectors<'_>, IpcVectors<'_>)> {
        let len = usize::try_from(inputs.checked_add(outputs)?.checked_mul(8)?).ok()?;
        let table = self.read_ram(address, len)?;
        let (inputs, outputs) = table.split_at(inputs as usize * 8);
        Some((IpcVectors(inputs), IpcVectors(outputs)))
    }
}

fn word(bytes: &[u8], index: usize) -> u32 {
    u32::from_be_bytes(
        bytes[index * 4..][..4]
            .try_into()
            .expect("fixed-width slice"),
    )
}

// Private host-storage records have no leading slash and cannot be opened by the guest.
fn remote_storage_path(index: usize) -> String {
    format!("remote-{}.eeprom", index + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "desktop")]
    fn track_ipc_copy(cx: &mut Context<'_>, destination: u32) -> u64 {
        use crate::gfx::copy::CopyRows;
        use crate::rendering::{Copy, Rect};

        let mut output = cx.render_output.take().unwrap();
        let rows = CopyRows { last: 0, bytes: 32 };
        let mut copy = Copy {
            pending_ram: true,
            state: alchemii_gx::State::from_register_words(
                &[0; alchemii_gx::State::REGISTER_SNAPSHOT_WORDS],
            )
            .unwrap(),
            control: 1 << 4,
            rect: Rect {
                x: 0,
                y: 0,
                width: 8,
                height: 4,
            },
            destination,
            stride: 32,
            range: None,
        };
        output.prepare_copy(&copy, &rows, cx);
        let range = output.mark_pending_copy(destination, 32, 0, 32, false, 32);
        copy.range = Some(range);
        output.track_copy(&copy, rows, cx);
        *cx.render_output = Some(output);
        range.generation
    }

    #[cfg(feature = "desktop")]
    mod drive_copies {
        use super::*;
        use crate::rendering::{Command, CopyPixels, Range, Sink};
        use crate::{Config, HardwareConfig, Machine, NullBus, Profile, hw::SilentHost};

        const REQUEST: u32 = 0x2000;
        const TAIL: u32 = REQUEST + 32;
        const SECOND: u32 = 0x2800;
        const INPUT: u32 = 0x1000_3000;
        const OUTPUT: u32 = 0x4000;
        const RETRY: u32 = 0x5000;
        const STACK: u32 = 0x6000;

        #[derive(Default)]
        struct Readback {
            declined: bool,
        }

        impl Sink for Readback {
            fn submit(&mut self, _: Command) {}

            fn read_copy(&mut self, range: Range) -> Option<CopyPixels> {
                let words = match range.address {
                    REQUEST => [6, 0, 0, 0x86, TAIL, 32, 0, 0],
                    RETRY if !self.declined => {
                        self.declined = true;
                        return None;
                    }
                    RETRY => [6, 0, 0, 0x86, TAIL, 0, 0, 0],
                    TAIL => [0x1111_1111; 8],
                    SECOND => [0xbbbb_bbbb; 8],
                    // Encode the copy generation in the requested disc offset.
                    INPUT => [0, 12, range.generation as u32, 0, 0, 0, 0, 0],
                    OUTPUT => [0xaaaa_aaaa; 8],
                    // Caller at SP + 16, saved LR at caller + 4.
                    STACK => [STACK + 16, 0, 0, 0, 0, 0x1234, 0, 0],
                    _ => panic!("unexpected readback {range:?}"),
                };
                let rgba = words
                    .into_iter()
                    .flat_map(u32::to_be_bytes)
                    .flat_map(|byte| [byte, 0, 0, 0])
                    .collect();
                Some(CopyPixels { size: [8, 4], rgba })
            }
        }

        fn with_drive(test: impl FnOnce(&mut Transport, &mut Context<'_>)) -> Machine {
            let mut machine = Machine::new(Config::new(Profile::Wii), NullBus);
            machine.attach_gamecube(HardwareConfig::default(), Vec::new(), None, SilentHost);
            machine
                .initialize_wii_services(
                    wii::DiscInfo::extracted([0; 32], 1024, 58),
                    &Default::default(),
                    &Default::default(),
                )
                .unwrap();
            machine.set_render_sink(crate::RenderMode::External, Readback::default());
            machine
                .hardware_operation(0, |_, cx| {
                    let mut transport = Transport::default();
                    transport.initialize(&cx.services.wii.as_ref().unwrap().disc);
                    transport
                        .descriptors
                        .insert(0, Descriptor::Legacy(DRIVE_PATH.to_owned()));
                    test(&mut transport, cx);
                })
                .unwrap();
            machine
        }

        #[test]
        fn report_resolves_stack_copy_left_pending_by_drive_acknowledgement() {
            struct Stopped;
            impl Sink for Stopped {
                fn submit(&mut self, _: Command) {
                    panic!("submission after shutdown");
                }

                fn read_copy(&mut self, _: Range) -> Option<CopyPixels> {
                    panic!("readback after shutdown");
                }
            }

            let mut machine = with_drive(|transport, cx| {
                for address in [STACK, REQUEST, TAIL] {
                    track_ipc_copy(cx, address);
                }
                transport.ack = Some((cx.time, REQUEST));
                transport.acknowledge(cx, true);
                assert_eq!(cx.read_ram(TAIL, 32).unwrap(), &[0x11; 32]);
                assert_eq!(cx.read_ram(STACK, 32).unwrap(), &[0; 32]);
                let output = cx.render_output.as_ref().unwrap();
                assert!(output.may_have_copy_line(STACK, 4));
            });
            machine.enable_report(false);
            machine.cpu.gpr[1] = STACK;
            machine.resolve_report_stack();
            machine.render_output.as_mut().unwrap().sink = Box::new(Stopped);

            let report =
                serde_json::to_value(machine.run_report(&Default::default(), 0, None)).unwrap();
            assert_eq!(report["back_chain"], serde_json::json!([0x1234]));
        }

        #[test]
        fn queued_read_observes_latest_command_and_writes_only_at_completion() {
            with_drive(|transport, cx| {
                // Both halves of the block are pending. The input aliases its tail.
                for address in [REQUEST, TAIL, INPUT + 32, OUTPUT] {
                    track_ipc_copy(cx, address);
                }
                let first = track_ipc_copy(cx, INPUT);
                transport.ack = Some((cx.time, REQUEST));
                transport.acknowledge(cx, true);
                assert_eq!(cx.read_ram(TAIL, 32).unwrap(), &[0x11; 32]);

                let block = [6, 0, 0, 0x71, INPUT, 64, OUTPUT, 32].map(u32::to_be_bytes);
                assert!(cx.write_ram(SECOND, block.as_flattened()));
                transport.ack = Some((cx.time, SECOND));
                transport.acknowledge(cx, true);
                assert_eq!(transport.drive_waiting.len(), 1);
                assert_eq!(cx.read_ram(INPUT, 32).unwrap(), &[0; 32]);

                // Replace the pending command and change the already captured block.
                let latest = track_ipc_copy(cx, INPUT);
                assert_ne!(first, latest);
                assert!(cx.write_ram(SECOND, &[0; 32]));
                track_ipc_copy(cx, SECOND);
                cx.time = micros(cx.hz, 100);
                assert!(transport.complete(cx, true).is_none());
                assert_eq!(word(cx.read_ram(REQUEST, 12).unwrap(), 1), 1);
                let (id, read) = transport.reads().next().unwrap();
                assert_eq!(
                    (read.offset, read.size, read.address),
                    (latest * 4, 12, OUTPUT)
                );
                assert!(transport.complete_wii_read(id, Some(vec![0x55; 12]), cx.time, &[]));
                assert_eq!(cx.read_ram(OUTPUT, 32).unwrap(), &[0; 32]);
                cx.time = *transport.pending.first_key_value().unwrap().0;
                assert!(transport.complete(cx, true).is_none());
                let data = cx.read_dma_ram(OUTPUT, 32).unwrap();
                assert_eq!(&data[..12], &[0x55; 12]);
                assert_eq!(&data[12..], &[0xaa; 20]);
                // The first reply still blocks delivery of the second.
                assert_eq!(cx.read_ram(SECOND, 32).unwrap(), &[0; 32]);
                transport.write(4, REPLY | RELAUNCH, cx);
                transport.relaunch(cx);
                let reply = cx.read_dma_ram(SECOND, 32).unwrap();
                assert_eq!(&reply[..12], [8, 1, 6].map(u32::to_be_bytes).as_flattened());
                assert_eq!(&reply[12..], &[0xbb; 20]);
                // The declared input's unused second half must stay on the GPU.
                assert!(
                    cx.render_output
                        .as_ref()
                        .unwrap()
                        .may_have_copy_line(INPUT + 32, 1)
                );
            });
        }

        #[test]
        fn queued_partition_open_observes_copies_after_vector_capture() {
            const TABLE: u32 = 0x3000;
            const THIRD: u32 = 0x3800;
            fn issue(
                transport: &mut Transport,
                cx: &mut Context<'_>,
                address: u32,
                words: [u32; 8],
            ) {
                assert!(cx.write_ram(address, words.map(u32::to_be_bytes).as_flattened()));
                transport.ack = Some((cx.time, address));
                transport.acknowledge(cx, true);
            }
            for count in 1..=3 {
                with_drive(|transport, cx| {
                    // Close the initially open partition. The following open waits for
                    // completion, but captures the vector descriptors at acknowledgement.
                    issue(transport, cx, REQUEST, [6, 0, 0, 0x8c, TAIL, 32, 0, 0]);
                    let mut table = vec![INPUT, 32];
                    for _ in 1..count {
                        table.extend([0, 0]);
                    }
                    table.extend([OUTPUT, 0x49e4, 0xa000, 32]);
                    let table: Vec<_> = table.into_iter().map(u32::to_be_bytes).collect();
                    assert!(cx.write_ram(TABLE, table.as_flattened()));
                    issue(transport, cx, SECOND, [7, 0, 0, 0x8b, count, 2, TABLE, 0]);
                    // Stale RAM names partition zero, which would succeed. The new
                    // command names byte offset 48, absent from this disc.
                    track_ipc_copy(cx, INPUT);
                    issue(transport, cx, THIRD, [6, 0, 0, 0x86, TAIL, 32, 0, 0]);
                    assert_eq!(cx.read_ram(INPUT, 32).unwrap(), &[0; 32]);
                    assert_eq!(transport.drive_waiting.len(), 2);
                    cx.time = micros(cx.hz, 100);
                    assert!(transport.complete(cx, true).is_none());
                    assert_eq!(word(cx.read_ram(REQUEST, 12).unwrap(), 1), 1);
                    cx.time = *transport.pending.first_key_value().unwrap().0;
                    assert!(transport.complete(cx, true).is_none());
                    let reply = transport.ready.front().unwrap().words.unwrap();
                    assert_eq!(word(&reply, 1), 0x20, "{count} input vectors");
                    assert_eq!(word(cx.read_ram(INPUT, 32).unwrap(), 1), 12);
                });
            }
        }

        #[test]
        fn replaced_descriptor_rejects_queued_input_before_readback() {
            with_drive(|transport, cx| {
                track_ipc_copy(cx, REQUEST);
                transport.ack = Some((cx.time, REQUEST));
                transport.acknowledge(cx, true);
                track_ipc_copy(cx, INPUT);
                let block = [6, 0, 0, 0x86, INPUT, 32, 0, 0].map(u32::to_be_bytes);
                assert!(cx.write_ram(SECOND, block.as_flattened()));
                transport.ack = Some((cx.time, SECOND));
                transport.acknowledge(cx, true);
                transport.descriptors.insert(
                    0,
                    Descriptor::Open {
                        path: DRIVE_PATH.to_owned(),
                        generation: 1,
                        file: None,
                        mode: None,
                    },
                );
                cx.time = micros(cx.hz, 100);
                assert!(transport.complete(cx, true).is_none());
                assert!(transport.complete(cx, true).is_none());
                let reply = transport.ready.front().unwrap().words.unwrap();
                assert_eq!(word(&reply, 1) as i32, -4);
                assert_eq!(cx.read_ram(INPUT, 32).unwrap(), &[0; 32]);
            });
        }

        #[test]
        fn declined_request_readback_does_not_select_a_stale_drive_command() {
            with_drive(|transport, cx| {
                // Backing RAM holds a valid mask request. The pending command
                // has an invalid input length and is available on the retry.
                let old = [6, 0, 0, 0x86, TAIL, 32, 0, 0].map(u32::to_be_bytes);
                assert!(cx.write_ram(RETRY, old.as_flattened()));
                track_ipc_copy(cx, RETRY);
                transport.ack = Some((cx.time, RETRY));
                transport.acknowledge(cx, true);
                cx.time = micros(cx.hz, 100);
                assert!(transport.complete(cx, true).is_none());
                assert_eq!(word(cx.read_ram(RETRY, 12).unwrap(), 1), 0x80);
            });
        }

        #[test]
        fn invalid_input_does_not_observe_a_valid_prefix() {
            with_drive(|transport, cx| {
                track_ipc_copy(cx, INPUT);
                let block = [6, 0, 0, 0x86, INPUT, u32::MAX, 0, 0].map(u32::to_be_bytes);
                assert!(cx.write_ram(REQUEST, block.as_flattened()));
                transport.ack = Some((cx.time, REQUEST));
                transport.acknowledge(cx, true);
                cx.time = micros(cx.hz, 100);
                assert!(transport.complete(cx, true).is_none());
                assert_eq!(word(cx.read_ram(REQUEST, 12).unwrap(), 1) as i32, -4);
                assert_eq!(cx.read_ram(INPUT, 32).unwrap(), &[0; 32]);
            });
        }
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn bluetooth_vector_request_resolves_its_inputs_and_leaves_other_copies_pending() {
        use crate::rendering::{Command, CopyPixels, Range, Sink};
        use crate::{Config, HardwareConfig, Machine, NullBus, Profile, hw::SilentHost};

        const REQUEST: u32 = 0x2000;
        const TABLE: u32 = 0x2800;
        const ENDPOINT: u32 = 0x2900;
        const LENGTH: u32 = 0x3000;
        const PACKET: u32 = 0x3100;
        const UNRELATED: u32 = 0x4000;

        struct Readback;
        impl Sink for Readback {
            fn submit(&mut self, _: Command) {}

            fn read_copy(&mut self, range: Range) -> Option<CopyPixels> {
                let table = [ENDPOINT, 1, LENGTH, 2, PACKET, 4].map(u32::to_be_bytes);
                let bytes: &[u8] = match range.address {
                    TABLE => table.as_flattened(),
                    ENDPOINT => &[0x02],
                    PACKET => &[1, 2, 3, 4],
                    _ => panic!("unrelated copy must stay pending"),
                };
                let mut rgba = vec![0; 8 * 4 * 4];
                for (pixel, &value) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(bytes) {
                    pixel[0] = value;
                }
                Some(CopyPixels { size: [8, 4], rgba })
            }
        }

        let mut machine = Machine::new(Config::new(Profile::Wii), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), Vec::new(), None, SilentHost);
        machine
            .initialize_wii_services(
                wii::DiscInfo::extracted([0; 32], 0, 58),
                &Default::default(),
                &Default::default(),
            )
            .unwrap();
        machine.set_render_sink(crate::RenderMode::External, Readback);
        machine.hardware_operation(0, |_, cx| {
            let block = [7, 0, 0, 1, 2, 1, TABLE, 0].map(u32::to_be_bytes);
            assert!(cx.write_ram(REQUEST, block.as_flattened()));
            assert!(cx.write_ram(LENGTH, &4u16.to_be_bytes()));
            for destination in [TABLE, ENDPOINT, PACKET, UNRELATED] {
                track_ipc_copy(cx, destination);
            }

            let mut transport = Transport {
                ack: Some((cx.time, REQUEST)),
                ..Transport::default()
            };
            transport
                .descriptors
                .insert(0, Descriptor::Legacy(BLUETOOTH_PATH.to_owned()));
            transport.acknowledge(cx, true);
            let pending = transport
                .pending
                .first_key_value()
                .unwrap()
                .1
                .front()
                .unwrap();
            assert!(matches!(&pending.response,
                PendingResponse::Bluetooth(Transfer::BulkPacket(bytes)) if bytes == &[1, 2, 3, 4]));
            let output = cx.render_output.as_ref().unwrap();
            assert!(output.may_have_copy_line(UNRELATED, 1));
        });
    }

    /// Spec 06 section 7.5 check 3: starting with a Nunchuk, requests none, Nunchuk, Nunchuk,
    /// none on successive fields give status events at the three changes only.
    #[cfg(feature = "desktop")]
    #[test]
    fn extension_requests_plug_at_the_field_once_per_change() {
        use crate::{Config, HardwareConfig, Machine, NullBus, Profile, hw::Host};
        use alchemii_wii::remote::{ExtensionKind, Input};

        struct Requests;
        impl Host for Requests {
            fn remote(&mut self, index: usize, _: u64, _: u64) -> Option<Input> {
                (index == 0).then(Input::default)
            }
            fn remote_extension(&mut self, index: usize, field: u64) -> Option<ExtensionKind> {
                use ExtensionKind::{None as Empty, Nunchuk};
                (index == 0).then(|| [Empty, Nunchuk, Nunchuk, Empty][field as usize - 1])
            }
        }

        let mut machine = Machine::new(Config::new(Profile::Wii), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), Vec::new(), None, Requests);
        machine.hardware_operation(0, |_, cx| {
            let mut transport = Transport::default();
            let remote = transport.bluetooth.adapter.remote_mut(0);
            remote.plug_extension(ExtensionKind::Nunchuk, false);
            while remote.poll().is_some() {}
            let events: Vec<_> = (1..=4)
                .filter(|&field| {
                    transport.sample_remotes(field, cx);
                    let remote = transport.bluetooth.adapter.remote_mut(0);
                    std::iter::from_fn(|| remote.poll()).any(|report| report[0] == 0x20)
                })
                .collect();
            assert_eq!(events, [1, 2, 4]);
        });
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn report_covers_the_whole_transport_run_and_caps_each_failure_list() {
        use crate::{Config, HardwareConfig, Machine, NullBus, Profile, hw::SilentHost};

        let mut machine = Machine::new(Config::new(Profile::Wii), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), Vec::new(), None, SilentHost);
        machine
            .initialize_wii_services(
                wii::DiscInfo::extracted([0; 32], 0, 58),
                &Default::default(),
                &Default::default(),
            )
            .unwrap();
        machine.enable_report(false);
        machine.map_boot_memory();
        machine.cpu.msr = crate::ppc::MSR_DR;
        machine.cpu.gpr[1] = 0x8000_1000;
        machine
            .write_physical(0x1000, &0x8000_1010u32.to_be_bytes())
            .unwrap();
        machine
            .write_physical(0x1014, &0x1234u32.to_be_bytes())
            .unwrap();
        machine.write_physical(0x2000, b"/dev/fs\0").unwrap();
        machine.write_physical(0x2010, b"/dev/es\0").unwrap();
        machine.write_physical(0x2020, b"/tmp/no-file\0").unwrap();
        let mut transport = Transport::default();
        transport.initialize(&wii::DiscInfo::extracted([0; 32], 0, 58));
        let mut issue = |command: u32, fd, args: [u32; 5]| {
            let mut words = [0; 64];
            for (chunk, value) in words
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip([command, 0, fd].into_iter().chain(args))
            {
                chunk.copy_from_slice(&value.to_be_bytes());
            }
            machine.write_physical(0x4000, &words).unwrap();
            machine
                .with_hardware(|_, cx| {
                    transport.ack = Some((cx.time, 0x4000));
                    transport.acknowledge(cx, true);
                    cx.time = transport.deadlines()[1];
                    assert!(transport.complete(cx, true).is_none());
                    transport.ready.clear();
                })
                .unwrap();
            machine.time += 100_000;
        };
        issue(1, 0, [0x2000, 3, 0, 0, 0]);
        issue(1, 0, [0x2010, 1, 0, 0, 0]);
        for _ in 0..260 {
            issue(6, 0, [7, 0x2020, 0x40, 0, 0]);
            issue(7, 1, [0xff, 0, 0, 0, 0]);
        }
        let recent = VecDeque::from(vec!["recent".to_owned(); 256]);
        let report = serde_json::to_value(machine.run_report(&recent, 0, None)).unwrap();
        let summary = report["transport_summary"].as_array().unwrap();
        assert_eq!(summary.len(), 4);
        let fs = summary.iter().find(|row| row["request"] == 7).unwrap();
        assert_eq!(fs["path"], "/dev/fs");
        assert_eq!(fs["count"], 260);
        assert_eq!(fs["first_cycle"], 272_900);
        let fs_failures = report["fs_failures"].as_array().unwrap();
        let es_failures = report["es_failures"].as_array().unwrap();
        assert_eq!(fs_failures.len(), 64);
        assert_eq!(es_failures.len(), 64);
        assert_eq!(fs_failures[0]["result"], -106);
        assert_eq!(fs_failures[0]["paths"], serde_json::json!(["/tmp/no-file"]));
        assert_eq!(fs_failures[0]["mode"], 3);
        assert_eq!(fs_failures[0]["input_sizes"], serde_json::json!([64]));
        assert_eq!(fs_failures[0]["back_chain"], serde_json::json!([0x1234]));
        assert_eq!(fs_failures[0]["request_cycle"], 200_000);
        assert_eq!(es_failures[0]["path"], "/dev/es");
        assert_eq!(es_failures[0]["mode"], 1);
        assert_eq!(es_failures[0]["request"], 0xff);
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn report_collection_does_not_change_save_state_with_pending_ipc() {
        use crate::{
            Config, HardwareConfig, Machine, NullBus, Profile,
            hw::SilentHost,
            ppc::{Access, State, Store},
        };

        let snapshot = |report: bool| {
            let mut machine = Machine::new(Config::new(Profile::Wii), NullBus);
            machine.attach_gamecube(HardwareConfig::default(), Vec::new(), None, SilentHost);
            machine
                .initialize_wii_services(
                    wii::DiscInfo::extracted([0; 32], 0, 58),
                    &Default::default(),
                    &Default::default(),
                )
                .unwrap();
            if report {
                machine.enable_report(false);
            }
            machine.write_physical(0x2000, b"/dev/fs\0").unwrap();
            let mut words = [0; 64];
            for (chunk, value) in words
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip([1u32, 0, 0, 0x2000, 3])
            {
                chunk.copy_from_slice(&value.to_be_bytes());
            }
            machine.write_physical(0x4000, &words).unwrap();
            machine
                .store(Store {
                    access: Access {
                        address: IPC,
                        width: 4,
                    },
                    value: 0x4000,
                })
                .unwrap();
            machine
                .store(Store {
                    access: Access {
                        address: IPC + 4,
                        width: 4,
                    },
                    value: u64::from(EXECUTE),
                })
                .unwrap();
            // Advance past ACK (40 us) while keeping the request pending before reply (140 us).
            let ack = machine.hardware_due;
            machine.time = ack;
            machine.service();
            assert!(
                !machine
                    .hardware
                    .as_ref()
                    .unwrap()
                    .ipc
                    .as_ref()
                    .unwrap()
                    .pending
                    .is_empty()
            );
            machine.save_state().unwrap()
        };
        assert_eq!(snapshot(false), snapshot(true));
    }

    #[test]
    fn remote_eeprom_is_kept_in_private_host_storage_and_in_snapshots() {
        let disc = wii::DiscInfo::extracted([0; 32], 0, 58);
        let files =
            wii::BootFiles::new(disc.title(), &Default::default(), &Default::default()).unwrap();
        let mut transport = Transport::default();
        transport.initialize(&disc);
        transport.boot_storage(Vec::new(), &files, None).unwrap();
        let mut write = vec![0x16, 0, 0, 0, 0x30, 1, 0xab];
        write.resize(22, 0);
        transport.bluetooth.adapter.remote_mut(2).output(&write);
        let snapshot = serde_json::to_vec(&transport).unwrap();
        let mut restored: Transport = serde_json::from_slice(&snapshot).unwrap();
        let changes: Vec<_> = restored
            .storage_changes(true)
            .into_iter()
            .filter(
                |change| matches!(change, Change::File { path, .. } if path == "remote-3.eeprom"),
            )
            .collect();
        assert_eq!(changes.len(), 1);
        assert!(restored.storage_changes(true).is_empty());

        let mut next = Transport::default();
        next.initialize(&disc);
        next.boot_storage(changes, &files, None).unwrap();
        assert_eq!(next.bluetooth.adapter.remote(2).eeprom()[0x30], 0xab);
        assert_eq!(next.bluetooth.adapter.remote(1).eeprom()[0x30], 0);
        assert!(
            next.wii
                .unwrap()
                .storage
                .file_contents("remote-3.eeprom")
                .is_none()
        );
    }

    #[test]
    fn extension_boot_caches_only_a_validated_title_offset_and_reinstalls_the_source() {
        use alchemii_wii::remote::{ExtensionKind, Remote};
        use sha2::{Digest, Sha256};

        let mut seed = 0x82c1_f61du32;
        let mut fixture = [0; KeyBlock::SIZE];
        fixture.fill_with(|| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 24) as u8
        });
        fixture[42..48].fill(0);
        let hash = Sha256::digest(fixture).into();
        let disc = wii::DiscInfo::extracted([0; 32], 0, 58);
        let title = disc.title();
        let files = wii::BootFiles::new(title, &Default::default(), &Default::default()).unwrap();
        let cache_path = format!("{KEY_OFFSET_PREFIX}{title:016x}");
        let boot = |sections: &[(usize, &[u8])], initial| {
            let mut transport = Transport::default();
            transport.initialize(&disc);
            let keys = transport
                .boot_storage(
                    initial,
                    &files,
                    Some(ExtensionExecutable {
                        title,
                        sections,
                        hash,
                    }),
                )
                .unwrap();
            (transport, keys)
        };
        let cache_changes = |transport: &mut Transport| {
            transport
                .storage_changes(false)
                .into_iter()
                .filter(|change| match change {
                    Change::File { path, .. } | Change::Removed { path } => path == &cache_path,
                    _ => false,
                })
                .collect::<Vec<_>>()
        };

        let (mut transport, keys) = boot(&[(0x100, &fixture)], Vec::new());
        let offset_record = |offset: u64| Change::File {
            path: cache_path.clone(),
            attributes: Default::default(),
            contents: offset.to_be_bytes().to_vec(),
        };
        let cached = cache_changes(&mut transport);
        assert_eq!(cached, [offset_record(0x100)]);
        assert!(cache_changes(&mut boot(&[(0x100, &fixture)], cached.clone()).0).is_empty());
        assert_eq!(
            cache_changes(&mut boot(&[(0x200, &fixture)], cached.clone()).0),
            [offset_record(0x200)],
        );
        assert_eq!(
            cache_changes(&mut boot(&[], cached).0),
            [Change::Removed {
                path: cache_path.clone()
            }],
        );
        assert!(
            transport
                .wii
                .as_ref()
                .unwrap()
                .storage
                .file_contents(&cache_path)
                .is_none()
        );

        fn write(remote: &mut Remote, offset: u8, data: &[u8]) {
            let mut packet = [0; 22];
            packet[..6].copy_from_slice(&[0x16, 4, 0xa4, 0, offset, data.len() as u8]);
            packet[6..6 + data.len()].copy_from_slice(data);
            remote.output(&packet);
            assert_eq!(remote.poll().unwrap(), [0x22, 0, 0, 0x16, 0]);
        }
        fn sample(remote: &mut Remote) -> u8 {
            remote.output(&[0x12, 0, 0x32]);
            let packet = remote.poll().unwrap();
            assert_eq!(packet[0], 0x32);
            packet[3]
        }

        let remote = transport.bluetooth.adapter.remote_mut(0);
        remote.plug_extension(ExtensionKind::Nunchuk, false);
        assert_eq!(remote.poll().unwrap()[0], 0x20);
        let mut key = [
            7, 11, 32, 0, 81, 123, 55, 156, 231, 241, 64, 224, 231, 211, 170, 112,
        ];
        write(remote, 0xf0, &[0xaa]);
        write(remote, 0x40, &key[..6]);
        write(remote, 0x46, &key[6..12]);
        write(remote, 0x4c, &key[12..]);
        assert_eq!(sample(remote), 0x84);
        remote.output(&[0x17, 4, 0xa4, 0, 0x08, 0, 1]);
        assert_eq!(remote.poll().unwrap()[6], 0x84);

        let snapshot = serde_json::to_vec(&transport).unwrap();
        let mut restored: Transport = serde_json::from_slice(&snapshot).unwrap();
        restored.restore_legacy_services(&Services {
            extension_key_block: keys,
            ..Default::default()
        });
        let remote = restored.bluetooth.adapter.remote_mut(0);
        assert_eq!(sample(remote), 0x84);

        key[10..].copy_from_slice(&[208, 191, 197, 89, 134, 174]);
        write(remote, 0xf0, &[0xaa]);
        write(remote, 0x40, &key);
        assert_eq!(sample(remote), 0x83);
        assert_eq!(remote.unknown_extension_keys(), 0);
        write(remote, 0x4f, &[0]);
        assert_eq!(sample(remote), 0x80);
        assert_eq!(remote.unknown_extension_keys(), 1);
    }
}
