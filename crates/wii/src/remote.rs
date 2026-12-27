use std::{collections::VecDeque, sync::Arc};

use serde::{Deserialize, Serialize};

mod accessory;

pub use accessory::{Accessory, Request as AccessoryRequest, accessory_bytes};
use alchemii_extension::{Block, Port, Tables};
pub use alchemii_extension::{
    ClassicButtons, Input as ExtensionInput, KEY_BLOCK_SHA256, KeyBlock, Kind as ExtensionKind,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Buttons(pub u16);

impl Buttons {
    pub const LEFT: u16 = 0x0100;
    pub const RIGHT: u16 = 0x0200;
    pub const DOWN: u16 = 0x0400;
    pub const UP: u16 = 0x0800;
    pub const PLUS: u16 = 0x1000;
    pub const TWO: u16 = 0x0001;
    pub const ONE: u16 = 0x0002;
    pub const B: u16 = 0x0004;
    pub const A: u16 = 0x0008;
    pub const MINUS: u16 = 0x0010;
    pub const HOME: u16 = 0x0080;

    fn bytes(self) -> [u8; 2] {
        let buttons = self.0 & 0x1F9F;
        [(buttons >> 8) as u8, buttons as u8]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Pointer {
    // Retain the coordinate array used in older snapshots.
    Plain([f32; 2]),
    Picture { coordinates: [f32; 2] },
    ExtendedPicture { extended_coordinates: [f32; 2] },
}

impl Pointer {
    pub fn picture(coordinates: [f32; 2]) -> Option<Self> {
        coordinates
            .iter()
            .all(|value| (0.0..=1.0).contains(value))
            .then_some(Self::Picture { coordinates })
    }

    pub fn extended_picture(extended_coordinates: [f32; 2]) -> Option<Self> {
        extended_coordinates
            .iter()
            .all(|value| (-1.0..=2.0).contains(value))
            .then_some(Self::ExtendedPicture {
                extended_coordinates,
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Input {
    pub buttons: Buttons,
    pub acceleration: [f32; 3],
    pub pointer: Option<Pointer>,
    pub battery: u8,
    #[serde(default)]
    pub extension: ExtensionInput,
}

impl Default for Input {
    fn default() -> Self {
        Self {
            buttons: Buttons::default(),
            acceleration: [0.0, 0.0, 1.0],
            pointer: None,
            battery: 200,
            extension: ExtensionInput::default(),
        }
    }
}

pub const EEPROM_SIZE: usize = 0x1700;
/// Reports that may wait to be sent to the guest.
const MAX_QUEUED: usize = 64;

/// IR reference points for a camera with no lens offset (spec 03c §1): (128, 672), (896, 672),
/// (896, 96) and (128, 96), centred on raw (512, 384) like the synthetic projection.
const IR_POINTS: [u8; 11] = [
    0x80, 0xA0, 0x8B, 0x80, 0xA0, 0x80, 0x60, 0x30, 0x80, 0x60, 0x10,
];
/// The points earlier versions stored: one sample camera's, centred on raw (543.75, 401).
const SAMPLE_IR_POINTS: [u8; 11] = [
    0xA1, 0xAA, 0x8B, 0x99, 0xAE, 0x9E, 0x78, 0x30, 0xA7, 0x74, 0xD3,
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct ReadPacket {
    size_and_error: u8,
    address: u16,
    data: [u8; 16],
}

impl ReadPacket {
    fn into_report(self, buttons: [u8; 2]) -> Vec<u8> {
        let mut report = vec![0x21, buttons[0], buttons[1], self.size_and_error];
        report.extend_from_slice(&self.address.to_be_bytes());
        report.extend_from_slice(&self.data);
        report
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
enum QueuedReport {
    Template(Vec<u8>),
    Read(VecDeque<ReadPacket>),
    /// An access the real Remote's own accessory answers ([`Accessory`]).
    Accessory {
        id: u64,
        read: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Point {
    x: i32,
    y: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PictureSettings {
    pub bar_above: bool,
    pub widescreen: bool,
}

impl Default for PictureSettings {
    fn default() -> Self {
        Self {
            bar_above: false,
            widescreen: true,
        }
    }
}

/// A camera midpoint and its horizontal and vertical travel in raw camera units.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PictureRow {
    pub centre_x: f64,
    pub span_x: f64,
    pub centre_y: f64,
    pub span_y: f64,
}

/// What a live mouse needs to know of the guest (spec 03c §1): its settings and, once the machine
/// has found it, the pointer origin the guest's Remote library keeps for Remote 1.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PictureView {
    pub settings: PictureSettings,
    pub origin: Option<f32>,
    /// How far the title moves its cursor for the library's position, when that is known
    /// (spec 03c §1, "Cursor gain"). It counts only with an origin.
    pub gain: Option<[f32; 2]>,
}

impl From<PictureSettings> for PictureView {
    fn from(settings: PictureSettings) -> Self {
        Self {
            settings,
            origin: None,
            gain: None,
        }
    }
}

impl PictureView {
    /// The picture pointer for a mouse at `point`, as fractions of the picture. A known origin
    /// moves the point so that the settings' row projects it as the origin's own row would.
    pub fn mouse(self, point: [f32; 2]) -> Option<Pointer> {
        let ordinary = Pointer::picture(point)?;
        if self.origin.is_none() {
            return Some(ordinary);
        }
        self.settings.place(self.row(), point)
    }

    /// The row the title inverts: its origin's own when known, else the settings' row.
    pub fn row(self) -> PictureRow {
        let Some(origin) = self.origin else {
            return self.settings.row();
        };
        let row = PictureRow::from_origin(origin);
        self.gain.map_or(row, |gain| row.with_gain(origin, gain))
    }
}

impl PictureSettings {
    /// The picture pointer that puts the camera midpoint where `row` has `point`, which may
    /// lie outside the picture.
    pub fn place(self, row: PictureRow, point: [f32; 2]) -> Option<Pointer> {
        let generic = self.row();
        let [x, y] = point.map(|axis| f64::from(axis) - 0.5);
        let raw = [row.centre_x - x * row.span_x, row.centre_y + y * row.span_y];
        let point = [
            0.5 + (generic.centre_x - raw[0]) / generic.span_x,
            0.5 + (raw[1] - generic.centre_y) / generic.span_y,
        ]
        .map(|axis| axis.clamp(-1.0, 2.0) as f32);
        Pointer::picture(point).or_else(|| Pointer::extended_picture(point))
    }
}

/// The library's scale for a pointer origin (spec 03c §1, "Sensor height").
pub fn library_scale(origin: f32) -> f32 {
    1.25 / (0.75 - origin.abs()).min(1.0)
}

impl PictureRow {
    /// The row of a guest whose library uses `origin` (spec 03c §1, "Sensor height").
    pub fn from_origin(origin: f32) -> Self {
        let span = 1024.0 / f64::from(library_scale(origin));
        Self {
            centre_x: 512.0,
            span_x: span,
            centre_y: Self::centre_y(origin, span),
            span_y: span,
        }
    }

    /// The cursor's hot spot is 1/60 of the picture's height below the mouse, so `span_y` is the
    /// title's whole one, its gain included.
    fn centre_y(origin: f32, span_y: f64) -> f64 {
        384.0 - 512.0 * f64::from(origin) + span_y / 60.0
    }

    /// The row of `origin` for a title that adds `gain` to the library's position. The midpoint
    /// stays where the camera sees both dots at every edge of the picture.
    fn with_gain(self, origin: f32, gain: [f32; 2]) -> Self {
        let [x, y] = gain.map(f64::from);
        let room = |centre: f64, [low, high]: [f64; 2]| 2. * (centre - low).min(high - centre);
        let span_y = self.span_y / y;
        let centre_y = Self::centre_y(origin, span_y);
        Self {
            centre_x: self.centre_x,
            span_x: (self.span_x / x).min(room(self.centre_x, MIDPOINTS[0])),
            centre_y,
            span_y: span_y.min(room(centre_y, MIDPOINTS[1])),
        }
    }
}

/// Where the midpoint may be, across and down, for the camera to see both dots.
const MIDPOINTS: [[f64; 2]; 2] = [[128., 895.], [0., 767.]];

impl PictureSettings {
    pub fn row(self) -> PictureRow {
        // Spec 03c §1. Rows are indexed by BT.BAR, then IPL.AR.
        const TABLE: [[(f64, f64, f64); 2]; 2] =
            [[(210.0, 328.0, 328.0); 2], [(469.0, 491.0, 491.0); 2]];
        let (centre_y, span_x, span_y) =
            TABLE[usize::from(self.bar_above)][usize::from(self.widescreen)];
        PictureRow {
            centre_x: 512.0,
            span_x,
            centre_y,
            span_y,
        }
    }

    /// The camera midpoint of a picture pointer.
    pub fn midpoint(self, pointer: Pointer) -> Option<[f64; 2]> {
        match pointer {
            Pointer::Plain(_) => None,
            Pointer::Picture { coordinates: at }
            | Pointer::ExtendedPicture {
                extended_coordinates: at,
            } => Some(self.project(at)),
        }
    }

    fn project(self, [x, y]: [f32; 2]) -> [f64; 2] {
        let row = self.row();
        [
            (row.centre_x + (0.5 - f64::from(x)) * row.span_x)
                .clamp(MIDPOINTS[0][0], MIDPOINTS[0][1])
                .round(),
            (row.centre_y + (f64::from(y) - 0.5) * row.span_y)
                .clamp(MIDPOINTS[1][0], MIDPOINTS[1][1])
                .round(),
        ]
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Remote {
    input: Input,
    eeprom: Vec<u8>,
    eeprom_dirty: bool,
    queue: VecDeque<QueuedReport>,
    leds: u8,
    rumble: bool,
    mode: u8,
    continuous: bool,
    camera_clock: bool,
    camera_logic: bool,
    speaker_enabled: bool,
    #[serde(default)]
    speaker_muted: bool,
    speaker_registers: Vec<u8>,
    camera_registers: Vec<u8>,
    last_report: Option<Vec<u8>>,
    last_pair: Option<(Vec<u8>, Vec<u8>)>,
    pending_interleaved: Option<Vec<u8>>,
    #[serde(default)]
    extension: Port,
    #[serde(skip)]
    extension_key_block: Option<Arc<KeyBlock>>,
    #[serde(skip)]
    extension_tables: Option<Tables>,
    #[serde(default)]
    reports_stopped: bool,
    /// The real Remote whose own accessory replaces `extension` (spec 03f section 6).
    #[serde(skip)]
    accessory: Option<Accessory>,
    /// An accessory was in use: after a save state is loaded, that connection is gone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    own_accessory: bool,
    /// The accessory's bytes in the last report. They are not part of a save state.
    #[serde(skip)]
    last_accessory: accessory::Bytes,
}

fn extension_block(address: u8) -> Option<Block> {
    match address & 0xFE {
        0xA4 => Some(Block::Standard),
        0xA6 => Some(Block::Motion),
        _ => None,
    }
}

impl Remote {
    pub fn new() -> Self {
        let mut eeprom = vec![0; EEPROM_SIZE];
        let acceleration = [0x80, 0x80, 0x80, 0x00, 0x9A, 0x9A, 0x9A, 0x00, 0x40, 0xE3];
        eeprom[0x00..0x0B].copy_from_slice(&IR_POINTS);
        eeprom[0x0B..0x16].copy_from_slice(&IR_POINTS);
        eeprom[0x16..0x20].copy_from_slice(&acceleration);
        eeprom[0x20..0x2A].copy_from_slice(&acceleration);

        Self {
            input: Input::default(),
            eeprom,
            eeprom_dirty: false,
            queue: VecDeque::new(),
            leds: 0,
            rumble: false,
            mode: 0x30,
            continuous: false,
            camera_clock: false,
            camera_logic: false,
            speaker_enabled: false,
            speaker_muted: false,
            speaker_registers: vec![0; 10],
            camera_registers: vec![0; 0x34],
            last_report: None,
            last_pair: None,
            pending_interleaved: None,
            extension: Port::new(),
            extension_key_block: None,
            extension_tables: None,
            reports_stopped: false,
            accessory: None,
            own_accessory: false,
            last_accessory: accessory::Bytes::default(),
        }
    }

    /// Whether the guest's connection is to `accessory`, or to the emulated port for none.
    pub fn uses_accessory(&self, accessory: Option<&Accessory>) -> bool {
        self.accessory.as_ref() == accessory && self.own_accessory == accessory.is_some()
    }

    /// Replaces the emulated extension port with a real Remote's own accessory, or puts it
    /// back. The guest sees it as a new connection ([`super::bluetooth::Adapter`] ends the old
    /// one first).
    pub fn set_accessory(&mut self, accessory: Option<Accessory>) {
        self.own_accessory = accessory.is_some();
        self.accessory = accessory;
        self.disconnect();
    }

    pub fn set_input(&mut self, input: Input) {
        self.extension.set_input(input.extension);
        self.input = input;
    }

    pub fn plug_extension(&mut self, kind: ExtensionKind, motion_plus: bool) {
        self.extension.plug(kind, motion_plus);
        self.update_extension_tables();
        self.flush_extension_events();
    }

    /// Advances the emulated extension clock by `micros` microseconds.
    pub fn advance_time(&mut self, micros: u64) {
        self.extension.advance(micros);
        self.flush_extension_events();
    }

    /// Sets the emulated extension clock to `now_us` microseconds.
    pub fn set_time(&mut self, now_us: u64) {
        self.extension.set_time(now_us);
        self.flush_extension_events();
    }

    /// Sets the extension clock in guest core cycles at `hz`.
    pub fn set_time_ticks(&mut self, now_ticks: u64, hz: u32) {
        self.extension.set_time_ticks(now_ticks, hz);
        self.flush_extension_events();
    }

    pub fn next_extension_deadline(&self) -> Option<u64> {
        self.extension.next_deadline()
    }

    pub(crate) fn motion_plus_activation_pending(&self) -> bool {
        self.extension.activation_pending()
    }

    fn flush_extension_events(&mut self) {
        if self.accessory.is_some() {
            // The guest does not see the emulated port.
            while self.extension.take_status_event().is_some() {}
        } else {
            self.queue_extension_events();
        }
    }

    pub fn extension(&self) -> (ExtensionKind, bool) {
        self.extension.plugged()
    }

    pub(crate) fn active_motion_plus_mode(&self) -> Option<u8> {
        self.extension.mp_active_mode()
    }

    pub fn set_extension_key_block(&mut self, block: Option<Arc<KeyBlock>>) {
        self.extension_key_block = block;
        self.update_extension_tables();
    }

    fn update_extension_tables(&mut self) {
        self.extension_tables = self
            .extension_key_block
            .as_ref()
            .zip(self.extension.completed_key())
            .and_then(|(block, key)| block.tables(key));
    }

    pub fn unknown_extension_keys(&self) -> u64 {
        self.extension.unknown_keys()
    }

    fn queue_extension_events(&mut self) {
        while let Some(present) = self.extension.take_status_event() {
            self.reports_stopped = true;
            self.pending_interleaved = None;
            self.queue_status(present);
        }
    }

    /// An output report from the program: id and payload, without the HID prefix.
    pub fn output(&mut self, report: &[u8]) {
        let Some((&id, payload)) = report.split_first() else {
            return;
        };
        let required = match id {
            0x10 | 0x11 | 0x13 | 0x14 | 0x15 | 0x19 | 0x1A => 1,
            0x12 => 2,
            0x16 | 0x18 => 21,
            0x17 => 6,
            _ => return,
        };
        if payload.len() < required {
            return;
        }

        self.rumble = payload[0] & 1 != 0;
        match id {
            0x10 => self.acknowledge_if_requested(id, payload[0], 0),
            0x11 => {
                self.leds = payload[0] >> 4;
                self.acknowledge_if_requested(id, payload[0], 0);
            }
            0x12 => {
                let requested_mode = payload[1];
                let accepted = matches!(requested_mode, 0x30..=0x37 | 0x3D..=0x3F);
                if accepted {
                    self.mode = if requested_mode == 0x3F {
                        0x3E
                    } else {
                        requested_mode
                    };
                    self.continuous = payload[0] & 0x04 != 0;
                    self.reports_stopped = false;
                    self.last_report = None;
                    self.last_pair = None;
                    self.pending_interleaved = None;
                    if let Some(accessory) = &self.accessory {
                        accessory.set_mode(self.mode);
                    }
                }
                self.acknowledge_if_requested(id, payload[0], if accepted { 0 } else { 5 });
            }
            0x13 => {
                self.camera_clock = payload[0] & 0x04 != 0;
                self.acknowledge_if_requested(id, payload[0], 0);
            }
            0x14 => {
                self.speaker_enabled = payload[0] & 0x04 != 0;
                self.acknowledge_if_requested(id, payload[0], 0);
            }
            0x15 => self.queue_status(match &self.accessory {
                Some(accessory) => accessory.present(),
                None => self.extension.present(),
            }),
            0x16 | 0x17
                if self.accessory.is_some()
                    && matches!(payload[0] & 0x0C, 0x04 | 0x08)
                    && extension_block(payload[1]).is_some() =>
            {
                let room = self.queue.len() < MAX_QUEUED;
                let sent = self
                    .accessory
                    .as_ref()
                    .filter(|_| room)
                    .and_then(|accessory| accessory.access(&report[..=required]));
                if let Some(sent) = sent {
                    self.enqueue(QueuedReport::Accessory {
                        id: sent,
                        read: id == 0x17,
                    });
                }
            }
            0x16 => {
                let address = [payload[1], payload[2], payload[3]];
                let size = payload[4] as usize;
                let result = self.write_memory(payload[0], address, size, &payload[5..21]);
                self.enqueue_template(vec![0x22, 0, 0, id, result]);
                self.queue_extension_events();
            }
            0x17 => {
                let address = [payload[1], payload[2], payload[3]];
                let size = u16::from_be_bytes([payload[4], payload[5]]) as usize;
                if size != 0 {
                    let packets = self.read_memory(payload[0], address, size);
                    self.enqueue(QueuedReport::Read(packets));
                }
            }
            0x18 => {}
            0x19 => {
                self.speaker_muted = payload[0] & 0x04 != 0;
                self.acknowledge_if_requested(id, payload[0], 0);
            }
            0x1A => {
                self.camera_logic = payload[0] & 0x04 != 0;
                self.acknowledge_if_requested(id, payload[0], 0);
            }
            _ => unreachable!(),
        }
    }

    pub(super) fn initial_report(&mut self) -> Option<Vec<u8>> {
        if self.reports_stopped {
            return self.poll();
        }
        let [high, low] = self.input.buttons.bytes();
        let report = vec![0x30, high, low];
        if self.mode == 0x30 {
            self.last_report = Some(report.clone());
        }
        Some(report)
    }

    /// Called once per report period. The report to send, id and payload, if any.
    pub fn poll(&mut self) -> Option<Vec<u8>> {
        self.poll_with_picture_settings(PictureSettings::default)
    }

    pub(crate) fn poll_with_picture_settings(
        &mut self,
        picture_settings: impl FnOnce() -> PictureSettings,
    ) -> Option<Vec<u8>> {
        // The real Remote's answers go out in the order the guest asked, whole, and its changes
        // as soon as they are known.
        while let Some(accessory) = &self.accessory {
            let front = match self.queue.front() {
                Some(QueuedReport::Accessory { id, .. }) => Some(*id),
                _ => None,
            };
            match accessory.take_event(front.is_some()) {
                None => break,
                Some(accessory::Event::Present(present)) => {
                    self.reports_stopped = true;
                    self.pending_interleaved = None;
                    let mut report = self.status_report(present);
                    report[1..3].copy_from_slice(&self.input.buttons.bytes());
                    return Some(report);
                }
                Some(accessory::Event::Answer { id, report, last }) => {
                    if front == Some(id) {
                        if last {
                            self.queue.pop_front();
                        }
                        return Some(report);
                    }
                }
                Some(accessory::Event::Unanswered { id }) => {
                    if front == Some(id) {
                        self.queue.pop_front();
                    }
                }
            }
        }
        while let Some(front) = self.queue.front_mut() {
            match front {
                QueuedReport::Accessory { .. } if self.accessory.is_none() => {
                    self.queue.pop_front();
                }
                // Later answers wait for this one. Data reports go on during a write.
                QueuedReport::Accessory { read: true, .. } => return None,
                QueuedReport::Accessory { read: false, .. } => break,
                QueuedReport::Template(template) => {
                    let mut report = template.clone();
                    self.queue.pop_front();
                    let buttons = self.input.buttons.bytes();
                    report[1] = buttons[0];
                    report[2] = buttons[1];
                    return Some(report);
                }
                QueuedReport::Read(packets) => {
                    let Some(packet) = packets.pop_front() else {
                        self.queue.pop_front();
                        continue;
                    };
                    if packets.is_empty() {
                        self.queue.pop_front();
                    }
                    return Some(packet.into_report(self.input.buttons.bytes()));
                }
            }
        }

        if self.reports_stopped {
            return None;
        }

        if let Some(report) = self.pending_interleaved.take() {
            return Some(report);
        }

        let camera = match self.mode {
            0x33 => self.camera_bytes(3, picture_settings),
            0x36 | 0x37 => self.camera_bytes(1, picture_settings),
            0x3E => self.camera_bytes(5, picture_settings),
            _ => Vec::new(),
        };
        if self.mode == 0x3E {
            let first = self.interleaved_report(false, &camera);
            let second = self.interleaved_report(true, &camera);
            let changed = self.last_pair.as_ref() != Some(&(first.clone(), second.clone()));
            if self.continuous || changed {
                self.last_pair = Some((first.clone(), second.clone()));
                self.pending_interleaved = Some(second);
                return Some(first);
            }
            return None;
        }

        let mut report = self.single_report(&camera)?;
        if let Some(accessory) = &self.accessory
            && let Some((start, length)) = accessory_bytes(self.mode)
        {
            // Kept apart from the rest of the report, which a save state holds.
            let mut bytes = vec![0; length];
            if !accessory.sample(self.mode, &mut bytes) {
                return None;
            }
            if !self.continuous
                && self.last_report.as_ref() == Some(&report)
                && self.last_accessory.0 == bytes
            {
                return None;
            }
            self.last_report = Some(report.clone());
            report[start..start + length].copy_from_slice(&bytes);
            self.last_accessory.0 = bytes;
            return Some(report);
        }
        let start = match self.mode {
            0x32 | 0x34 => Some(3),
            0x35 => Some(6),
            0x36 => Some(13),
            0x37 => Some(16),
            0x3D => Some(1),
            _ => None,
        };
        let emit = if let Some(start) = start {
            let (header, data) = report.split_at_mut(start);
            let previous = self.last_report.as_deref();
            let tables = self.extension_tables;
            self.extension.stream_if(data, &|_| tables, |data| {
                self.continuous
                    || previous.is_none_or(|previous| {
                        previous.get(..start) != Some(header) || previous.get(start..) != Some(data)
                    })
            })
        } else {
            self.continuous || self.last_report.as_ref() != Some(&report)
        };
        if emit {
            self.last_report = Some(report.clone());
            Some(report)
        } else {
            None
        }
    }

    /// Link dropped: reporting mode back to 0x30 not continuous, queues emptied, rumble, LEDs,
    /// speaker and camera off; EEPROM kept.
    pub fn disconnect(&mut self) {
        self.extension.cancel_pending_activation();
        self.queue.clear();
        self.leds = 0;
        self.rumble = false;
        self.mode = 0x30;
        self.reports_stopped = false;
        self.continuous = false;
        self.camera_clock = false;
        self.camera_logic = false;
        self.speaker_enabled = false;
        self.speaker_muted = false;
        self.speaker_registers.fill(0);
        self.camera_registers.fill(0);
        self.last_report = None;
        self.last_pair = None;
        self.pending_interleaved = None;
        self.last_accessory.0.clear();
        if let Some(accessory) = &self.accessory {
            accessory.restart();
        }
    }

    pub fn leds(&self) -> u8 {
        self.leds
    }

    pub fn rumble(&self) -> bool {
        self.rumble
    }

    pub fn mode(&self) -> (u8, bool) {
        (self.mode, self.continuous)
    }

    pub(super) fn valid_state(&self) -> bool {
        self.extension.valid_state()
            && self.eeprom.len() == EEPROM_SIZE
            && self.speaker_registers.len() == 10
            && self.camera_registers.len() == 0x34
            && self.queue.iter().all(|report| match report {
                QueuedReport::Template(bytes) => bytes.len() >= 3,
                QueuedReport::Read(_) | QueuedReport::Accessory { .. } => true,
            })
    }

    pub fn eeprom(&self) -> &[u8] {
        &self.eeprom
    }

    pub fn load_eeprom(&mut self, bytes: &[u8]) -> bool {
        if bytes.len() != EEPROM_SIZE {
            return false;
        }
        self.eeprom.copy_from_slice(bytes);
        for block in self.eeprom[..0x16].as_chunks_mut::<{ IR_POINTS.len() }>().0 {
            if *block == SAMPLE_IR_POINTS {
                block.copy_from_slice(&IR_POINTS);
            }
        }
        self.eeprom_dirty = false;
        true
    }

    pub fn eeprom_changed(&mut self) -> bool {
        std::mem::take(&mut self.eeprom_dirty)
    }

    fn enqueue(&mut self, report: QueuedReport) {
        if self.queue.len() < MAX_QUEUED {
            self.queue.push_back(report);
        }
    }

    fn enqueue_template(&mut self, report: Vec<u8>) {
        self.enqueue(QueuedReport::Template(report));
    }

    fn acknowledge_if_requested(&mut self, id: u8, flags: u8, result: u8) {
        if flags & 0x02 != 0 {
            self.enqueue_template(vec![0x22, 0, 0, id, result]);
        }
    }

    fn queue_status(&mut self, extension: bool) {
        let report = self.status_report(extension);
        self.enqueue_template(report);
    }

    fn status_report(&self, extension: bool) -> Vec<u8> {
        let mut flags = self.leds << 4 | u8::from(extension) << 1;
        if self.input.battery < 20 {
            flags |= 0x01;
        }
        if self.speaker_enabled {
            flags |= 0x04;
        }
        if self.camera_on() {
            flags |= 0x08;
        }
        vec![0x20, 0, 0, flags, 0, 0, self.input.battery]
    }

    fn write_memory(&mut self, flags: u8, address: [u8; 3], size: usize, data: &[u8]) -> u8 {
        if size == 0 || size > 16 {
            return 4;
        }
        match flags & 0x0C {
            0 => {
                let start = u16::from_be_bytes([address[1], address[2]]) as usize;
                if start >= EEPROM_SIZE || start + size > EEPROM_SIZE {
                    return 8;
                }
                let destination = &mut self.eeprom[start..start + size];
                if destination != &data[..size] {
                    destination.copy_from_slice(&data[..size]);
                    self.eeprom_dirty = true;
                }
                0
            }
            0x04 | 0x08 => {
                let start = address[2] as usize;
                let registers = match address[0] & 0xFE {
                    0xA2 => &mut self.speaker_registers,
                    0xB0 => &mut self.camera_registers,
                    0xA4 | 0xA6 => {
                        let block =
                            extension_block(address[0]).expect("validated extension address");
                        let previous_key = self.extension.completed_key().copied();
                        let result = self.extension.write(block, address[2], &data[..size]);
                        if previous_key.as_ref() != self.extension.completed_key() {
                            self.update_extension_tables();
                        }
                        return result.err().unwrap_or(0);
                    }
                    _ => return 8,
                };
                if start >= registers.len() || start + size > registers.len() {
                    return 8;
                }
                registers[start..start + size].copy_from_slice(&data[..size]);
                0
            }
            _ => 4,
        }
    }

    fn read_memory(&mut self, flags: u8, address: [u8; 3], size: usize) -> VecDeque<ReadPacket> {
        if matches!(flags & 0x0C, 0x04 | 0x08)
            && let Some(block) = extension_block(address[0])
        {
            return self.read_extension(block, address, size);
        }
        let mut packets = VecDeque::new();
        let mut offset = 0;
        while offset < size {
            let packet_size = (size - offset).min(16);
            let reply_address =
                u16::from_be_bytes([address[1], address[2]]).wrapping_add(offset as u16);
            let mut error = match flags & 0x0C {
                0x04 | 0x08 => match address[0] & 0xFE {
                    0xA2 | 0xB0 => 0,
                    _ => 8,
                },
                0 => 0,
                _ => 8,
            };
            let mut data = [0; 16];

            if error == 0 {
                for (index, destination) in data.iter_mut().enumerate().take(packet_size) {
                    let value = match flags & 0x0C {
                        0 => {
                            let location = u16::from_be_bytes([address[1], address[2]])
                                .wrapping_add((offset + index) as u16)
                                as usize;
                            if location >= EEPROM_SIZE {
                                error = 8;
                                break;
                            }
                            self.eeprom[location]
                        }
                        _ => {
                            let location = address[2] as usize + offset + index;
                            let registers = match address[0] & 0xFE {
                                0xA2 => &self.speaker_registers,
                                0xB0 => &self.camera_registers,
                                _ => unreachable!(),
                            };
                            if location >= registers.len() {
                                error = 8;
                                break;
                            }
                            registers[location]
                        }
                    };
                    *destination = value;
                }
            }

            let size_and_error = if error == 0 {
                ((packet_size - 1) << 4) as u8
            } else {
                data = [0; 16];
                0xF0 | error
            };
            packets.push_back(ReadPacket {
                size_and_error,
                address: reply_address,
                data,
            });
            if error != 0 {
                break;
            }
            offset += packet_size;
        }
        packets
    }

    fn read_extension(
        &mut self,
        block: Block,
        address: [u8; 3],
        size: usize,
    ) -> VecDeque<ReadPacket> {
        let start = usize::from(address[2]);
        let reply_address = u16::from_be_bytes([address[1], address[2]]);
        let extent = start + size;
        let tables = self.extension_tables;
        let keys = |_: &[u8; 16]| tables;
        let mut packets = VecDeque::new();
        for offset in (start..extent).step_by(16) {
            let count = (extent - offset).min(16);
            let mut data = [0; 16];
            let result = if offset >= 256 {
                self.extension.read(block, 0, &mut [], &keys).and(Err(8))
            } else {
                self.extension
                    .read(block, offset as u8, &mut data[..count], &keys)
            };
            packets.push_back(ReadPacket {
                size_and_error: result
                    .map_or_else(|error| 0xF0 | error, |()| ((count - 1) as u8) << 4),
                address: reply_address.wrapping_add((offset - start) as u16),
                data,
            });
            if result.is_err() {
                break;
            }
        }
        packets
    }

    fn acceleration(&self) -> [u16; 3] {
        self.input.acceleration.map(|acceleration| {
            if acceleration.is_nan() {
                512
            } else {
                (512.0 + 104.0 * acceleration).round().clamp(0.0, 1023.0) as u16
            }
        })
    }

    fn normal_buttons(&self, acceleration: [u16; 3]) -> [u8; 2] {
        let mut bytes = self.input.buttons.bytes();
        bytes[0] |= ((acceleration[0] & 3) << 5) as u8;
        bytes[1] |= ((acceleration[2] & 2) << 5) as u8;
        bytes[1] |= ((acceleration[1] & 2) << 4) as u8;
        bytes
    }

    fn interleaved_buttons(&self, z: u16, second: bool) -> [u8; 2] {
        let z = (z >> 2) as u8;
        let mut bytes = self.input.buttons.bytes();
        let (first, second_byte) = if second {
            (z & 3, (z >> 2) & 3)
        } else {
            ((z >> 4) & 3, (z >> 6) & 3)
        };
        bytes[0] |= first << 5;
        bytes[1] |= second_byte << 5;
        bytes
    }

    fn single_report(&self, camera: &[u8]) -> Option<Vec<u8>> {
        let acceleration = self.acceleration();
        let acceleration_bytes = [
            (acceleration[0] >> 2) as u8,
            (acceleration[1] >> 2) as u8,
            (acceleration[2] >> 2) as u8,
        ];
        let accelerated = matches!(self.mode, 0x31 | 0x33 | 0x35 | 0x37);
        let buttons = if accelerated {
            self.normal_buttons(acceleration)
        } else {
            self.input.buttons.bytes()
        };
        let mut report = vec![self.mode];
        if self.mode == 0x3D {
            report.resize(22, 0);
            return Some(report);
        }
        report.extend_from_slice(&buttons);
        match self.mode {
            0x30 => {}
            0x31 => report.extend_from_slice(&acceleration_bytes),
            0x32 => report.resize(11, 0),
            0x33 => {
                report.extend_from_slice(&acceleration_bytes);
                report.extend_from_slice(camera);
            }
            0x34 => report.resize(22, 0),
            0x35 => {
                report.extend_from_slice(&acceleration_bytes);
                report.resize(22, 0);
            }
            0x36 => {
                report.extend_from_slice(camera);
                report.resize(22, 0);
            }
            0x37 => {
                report.extend_from_slice(&acceleration_bytes);
                report.extend_from_slice(camera);
                report.resize(22, 0);
            }
            _ => return None,
        }
        Some(report)
    }

    fn interleaved_report(&self, second: bool, camera: &[u8]) -> Vec<u8> {
        let acceleration = self.acceleration();
        let mut report = vec![if second { 0x3F } else { 0x3E }];
        report.extend_from_slice(&self.interleaved_buttons(acceleration[2], second));
        report.push(if second {
            (acceleration[1] >> 2) as u8
        } else {
            (acceleration[0] >> 2) as u8
        });
        if second {
            report.extend_from_slice(&camera[18..]);
        } else {
            report.extend_from_slice(&camera[..18]);
        }
        report
    }

    fn camera_on(&self) -> bool {
        self.camera_clock && self.camera_logic
    }

    fn camera_bytes(
        &self,
        format: u8,
        picture_settings: impl FnOnce() -> PictureSettings,
    ) -> Vec<u8> {
        let projected = if self.camera_on() && self.camera_registers[0x33] == format {
            match self.input.pointer {
                Some(Pointer::Plain([x, y])) if !x.is_nan() && !y.is_nan() => Some([
                    512.0 + (0.5 - f64::from(x)) * 512.0,
                    384.0 + (f64::from(y) - 0.5) * 384.0 - 60.0,
                ]),
                Some(Pointer::Picture { coordinates })
                    if Pointer::picture(coordinates).is_some() =>
                {
                    Some(picture_settings().project(coordinates))
                }
                Some(Pointer::ExtendedPicture {
                    extended_coordinates,
                }) if Pointer::extended_picture(extended_coordinates).is_some() => {
                    Some(picture_settings().project(extended_coordinates))
                }
                _ => None,
            }
        } else {
            None
        };
        encode_camera(
            format,
            projected.map(|[x, y]| [[x - 128.0, y], [x + 128.0, y]]),
        )
    }
}

fn encode_camera(format: u8, projected: Option<[[f64; 2]; 2]>) -> Vec<u8> {
    let length = match format {
        1 => 10,
        3 => 12,
        5 => 36,
        _ => return Vec::new(),
    };
    let mut bytes = vec![0xFF; length];
    let Some(projected) = projected else {
        return bytes;
    };
    let objects = projected.map(|[x, y]| tracked_point(x, y));
    match format {
        1 => {
            let first = basic_group(objects[0], objects[1]);
            bytes[..5].copy_from_slice(&first);
        }
        3 => {
            for (index, object) in objects.into_iter().enumerate() {
                if let Some(point) = object {
                    let encoded = extended_point(point);
                    bytes[index * 3..index * 3 + 3].copy_from_slice(&encoded);
                }
            }
        }
        5 => {
            for (index, object) in objects.into_iter().enumerate() {
                if let Some(point) = object {
                    let encoded = full_point(point);
                    bytes[index * 9..index * 9 + 9].copy_from_slice(&encoded);
                }
            }
        }
        _ => unreachable!(),
    }
    bytes
}

impl Default for Remote {
    fn default() -> Self {
        Self::new()
    }
}

fn tracked_point(x: f64, y: f64) -> Option<Point> {
    let point = Point {
        x: x.round() as i32,
        y: y.round() as i32,
    };
    (0..=1023)
        .contains(&point.x)
        .then_some(point)
        .filter(|point| (0..=767).contains(&point.y))
}

fn extended_point(point: Point) -> [u8; 3] {
    [
        point.x as u8,
        point.y as u8,
        (((point.y >> 8) & 3) << 6) as u8 | (((point.x >> 8) & 3) << 4) as u8 | 2,
    ]
}

fn basic_group(first: Option<Point>, second: Option<Point>) -> [u8; 5] {
    let first = first.unwrap_or(Point { x: 1023, y: 1023 });
    let second = second.unwrap_or(Point { x: 1023, y: 1023 });
    [
        first.x as u8,
        first.y as u8,
        (((first.y >> 8) & 3) << 6) as u8
            | (((first.x >> 8) & 3) << 4) as u8
            | (((second.y >> 8) & 3) << 2) as u8
            | ((second.x >> 8) & 3) as u8,
        second.x as u8,
        second.y as u8,
    ]
}

fn full_point(point: Point) -> [u8; 9] {
    let extended = extended_point(point);
    [
        extended[0],
        extended[1],
        extended[2],
        (point.x / 8 - 2).clamp(0, 127) as u8,
        (point.y / 8 - 2).clamp(0, 127) as u8,
        (point.x / 8 + 2).clamp(0, 127) as u8,
        (point.y / 8 + 2).clamp(0, 127) as u8,
        0,
        100,
    ]
}

#[cfg(test)]
#[path = "remote_tests.rs"]
mod remote_tests;
