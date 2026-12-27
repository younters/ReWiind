//! Real Wii Remotes as input sources: the setup sequence, report parsing and conversion to
//! the emulated remote's host state of spec 03f sections 3 and 4, shared by every transport
//! (spec 09 section 3). A transport moves whole HID reports, each starting with its report
//! ID; [`framing`] turns them into what IOBluetooth, `hidapi` and WebHID carry.
#![forbid(unsafe_code)]
#![cfg_attr(test, allow(clippy::unwrap_used))]

mod accessory;
pub mod framing;

use accessory::{Next, OwnAccessory, carries_accessory_data};

pub use framing::{Event, Framed, Framing, Link, LinkEvent, Transport};
#[cfg(any(test, feature = "fake"))]
pub use framing::{Fake, FakeDevice};
use alchemii_wii::remote::{
    Accessory, Buttons, ExtensionInput, ExtensionKind, Input as RemoteInput, Pointer,
};

/// Minimum wait between IR camera setup writes, per spec 03f section 3 item 3.
pub const IR_WRITE_DELAY_MS: u64 = 50;
/// Timeout before advancing past an unacknowledged setup step on real hardware.
const STEP_TIMEOUT_MS: u64 = 500;
/// How long another reporting mode may last once the remote is ready before mode 0x37 is asked
/// for again: a system driver that also talks to the remote can change the mode.
const MODE_RETRY_MS: u64 = 500;

const IR_SENSITIVITY_BLOCK_1: [u8; 9] = [0x02, 0x00, 0x00, 0x71, 0x01, 0x00, 0xAA, 0x00, 0x64];
const IR_SENSITIVITY_BLOCK_2: [u8; 2] = [0x63, 0x03];
const IR_MODE_BASIC: u8 = 0x01;

const ID_NUNCHUK: [u8; 6] = [0x00, 0x00, 0xA4, 0x20, 0x00, 0x00];
const ID_CLASSIC: [u8; 6] = [0x00, 0x00, 0xA4, 0x20, 0x01, 0x01];
const ID_CLASSIC_PRO: [u8; 6] = [0x01, 0x00, 0xA4, 0x20, 0x01, 0x01];

/// Accelerometer calibration (10-bit zero-g and 1-g values for X, Y, Z).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccelCalibration {
    pub zero: [u16; 3],
    pub one_g: [u16; 3],
}

impl Default for AccelCalibration {
    fn default() -> Self {
        // Nominal 03c section 1 calibration: zero = 512, 1 g = 616.
        Self {
            zero: [512; 3],
            one_g: [616; 3],
        }
    }
}

impl AccelCalibration {
    /// Parses a 10-byte Wii Remote EEPROM calibration block (0x16..=0x1F or 0x20..=0x29),
    /// validating its checksum (low 8 bits of sum of first 9 bytes + 0x55).
    pub fn from_eeprom_block(block: &[u8]) -> Option<Self> {
        if block.len() < 10 {
            return None;
        }
        let sum = block[..9]
            .iter()
            .fold(0x55u8, |acc, &b| acc.wrapping_add(b));
        if sum != block[9] {
            return None;
        }
        Self::from_eeprom_block_unchecked(block)
    }

    /// Parses a 10-byte calibration block without checking its checksum (used as fallback
    /// when neither copy's checksum matches, per spec 03f section 3 item 2).
    pub fn from_eeprom_block_unchecked(block: &[u8]) -> Option<Self> {
        if block.len() < 8 {
            return None;
        }
        let unpack = |hi: &[u8], lo: u8| {
            [
                (u16::from(hi[0]) << 2) | u16::from((lo >> 4) & 3),
                (u16::from(hi[1]) << 2) | u16::from((lo >> 2) & 3),
                (u16::from(hi[2]) << 2) | u16::from(lo & 3),
            ]
        };
        let zero = unpack(&block[0..3], block[3]);
        let one_g = unpack(&block[4..7], block[7]);
        if zero.iter().zip(one_g).any(|(&z, o)| z == o) {
            return None;
        }
        Some(Self { zero, one_g })
    }

    pub fn convert(&self, raw: [u16; 3]) -> [f32; 3] {
        std::array::from_fn(|axis| {
            let zero = f32::from(self.zero[axis]);
            let span = f32::from(self.one_g[axis]) - zero;
            if span.abs() < f32::EPSILON {
                0.0
            } else {
                (f32::from(raw[axis]) - zero) / span
            }
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StickCal {
    min: u8,
    center: u8,
    max: u8,
}

impl StickCal {
    fn convert_u8(self, raw: u8) -> f32 {
        self.convert_scaled(f32::from(raw), 1.0)
    }

    fn convert_shifted(self, raw: u8, shift: u8) -> f32 {
        let divisor = f32::from(1u16 << shift);
        self.convert_scaled(f32::from(raw), divisor)
    }

    fn convert_scaled(self, raw: f32, divisor: f32) -> f32 {
        let min = f32::from(self.min) / divisor;
        let center = f32::from(self.center) / divisor;
        let max = f32::from(self.max) / divisor;
        if raw >= center {
            let span = max - center;
            if span <= f32::EPSILON {
                0.0
            } else {
                ((raw - center) / span).clamp(0.0, 1.0)
            }
        } else {
            let span = center - min;
            if span <= f32::EPSILON {
                0.0
            } else {
                ((raw - center) / span).clamp(-1.0, 0.0)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NunchukCalibration {
    accel: AccelCalibration,
    stick_x: StickCal,
    stick_y: StickCal,
}

impl Default for NunchukCalibration {
    fn default() -> Self {
        // Nominal 03d section 2 calibration.
        Self {
            accel: AccelCalibration {
                zero: [512; 3],
                one_g: [712; 3],
            },
            stick_x: StickCal {
                min: 28,
                center: 128,
                max: 228,
            },
            stick_y: StickCal {
                min: 28,
                center: 128,
                max: 228,
            },
        }
    }
}

impl NunchukCalibration {
    fn from_block(block: &[u8]) -> Option<Self> {
        if block.len() < 16 || !valid_extension_checksum(block) {
            return None;
        }
        let unpack = |hi: &[u8], lo: u8| {
            [
                (u16::from(hi[0]) << 2) | u16::from((lo >> 4) & 3),
                (u16::from(hi[1]) << 2) | u16::from((lo >> 2) & 3),
                (u16::from(hi[2]) << 2) | u16::from(lo & 3),
            ]
        };
        let zero = unpack(&block[0..3], block[3]);
        let one_g = unpack(&block[4..7], block[7]);
        if zero.iter().zip(one_g).any(|(&z, o)| z == o) {
            return None;
        }
        let stick_x = StickCal {
            max: block[8],
            min: block[9],
            center: block[10],
        };
        let stick_y = StickCal {
            max: block[11],
            min: block[12],
            center: block[13],
        };
        if !(stick_x.min < stick_x.center && stick_x.center < stick_x.max)
            || !(stick_y.min < stick_y.center && stick_y.center < stick_y.max)
        {
            return None;
        }
        Some(Self {
            accel: AccelCalibration { zero, one_g },
            stick_x,
            stick_y,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ClassicCalibration {
    left_x: StickCal,
    left_y: StickCal,
    right_x: StickCal,
    right_y: StickCal,
    trigger_zero: [u8; 2],
}

impl Default for ClassicCalibration {
    fn default() -> Self {
        // Nominal 03d section 2 calibration.
        let stick = StickCal {
            min: 26,
            center: 128,
            max: 230,
        };
        Self {
            left_x: stick,
            left_y: stick,
            right_x: stick,
            right_y: stick,
            trigger_zero: [0, 0],
        }
    }
}

impl ClassicCalibration {
    fn from_block(block: &[u8]) -> Option<Self> {
        if block.len() < 16 || !valid_extension_checksum(block) {
            return None;
        }
        let read_stick = |offset: usize| {
            let s = StickCal {
                max: block[offset],
                min: block[offset + 1],
                center: block[offset + 2],
            };
            (s.min < s.center && s.center < s.max).then_some(s)
        };
        Some(Self {
            left_x: read_stick(0)?,
            left_y: read_stick(3)?,
            right_x: read_stick(6)?,
            right_y: read_stick(9)?,
            trigger_zero: [block[12], block[13]],
        })
    }

    fn trigger(self, index: usize, raw_5bit: u8) -> f32 {
        let zero = f32::from(self.trigger_zero[index] >> 3);
        let span = 31.0 - zero;
        if span <= f32::EPSILON {
            0.0
        } else {
            ((f32::from(raw_5bit) - zero) / span).clamp(0.0, 1.0)
        }
    }
}

fn valid_extension_checksum(block: &[u8]) -> bool {
    let c0 = block[..14]
        .iter()
        .fold(0x55u8, |acc, &b| acc.wrapping_add(b));
    let c1 = c0.wrapping_add(0x55);
    block[14] == c0 && block[15] == c1
}

/// Decoded IR tracked blob.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IrPoint {
    pub x: u16,
    pub y: u16,
    pub size: u8,
}

/// Parses extended-format IR objects (3 bytes per object: 4 objects in 12 bytes, 3 in 10 bytes).
pub fn parse_ir_extended(bytes: &[u8]) -> Vec<IrPoint> {
    let mut points = Vec::new();
    for chunk in bytes.as_chunks::<3>().0 {
        if chunk == &[0xFF, 0xFF, 0xFF] {
            continue;
        }
        let x = u16::from(chunk[0]) | (u16::from((chunk[2] >> 4) & 3) << 8);
        let y = u16::from(chunk[1]) | (u16::from((chunk[2] >> 6) & 3) << 8);
        if x <= 1023 && y <= 767 {
            points.push(IrPoint {
                x,
                y,
                size: chunk[2] & 0x0F,
            });
        }
    }
    points
}

/// Parses basic-format IR objects (2 objects per 5 bytes, 4 objects in 10 bytes).
/// A point of all ones (X=1023, Y=1023) or outside 0..=1023 × 0..=767 is absent.
pub fn parse_ir_basic(bytes: &[u8]) -> Vec<IrPoint> {
    let mut points = Vec::new();
    for chunk in bytes.as_chunks::<5>().0 {
        let x1 = u16::from(chunk[0]) | (u16::from((chunk[2] >> 4) & 3) << 8);
        let y1 = u16::from(chunk[1]) | (u16::from((chunk[2] >> 6) & 3) << 8);
        if !(x1 == 1023 && y1 == 1023) && x1 <= 1023 && y1 <= 767 {
            points.push(IrPoint {
                x: x1,
                y: y1,
                size: 1,
            });
        }
        let x2 = u16::from(chunk[3]) | (u16::from(chunk[2] & 3) << 8);
        let y2 = u16::from(chunk[4]) | (u16::from((chunk[2] >> 2) & 3) << 8);
        if !(x2 == 1023 && y2 == 1023) && x2 <= 1023 && y2 <= 767 {
            points.push(IrPoint {
                x: x2,
                y: y2,
                size: 1,
            });
        }
    }
    points
}

#[derive(Clone, Copy, Debug)]
struct PointerTracker {
    last_roll: f32,
    last_distance: f32,
    last_pair: Option<([f32; 2], [f32; 2])>,
}

impl Default for PointerTracker {
    fn default() -> Self {
        Self {
            last_roll: 0.0,
            last_distance: 256.0,
            last_pair: None,
        }
    }
}

impl PointerTracker {
    fn update(&mut self, points: &[IrPoint], acceleration: [f32; 3]) -> Option<[f32; 2]> {
        if points.is_empty() {
            return None;
        }
        // Update roll angle from acceleration (X and Z axes) when gravity projection is reliable.
        if acceleration[0].hypot(acceleration[2]) > 0.1 {
            self.last_roll = acceleration[0].atan2(acceleration[2]);
        }
        let (sin_r, cos_r) = self.last_roll.sin_cos();
        let unroll = |p: IrPoint| -> [f32; 2] {
            let dx = f32::from(p.x) - 512.0;
            let dy = f32::from(p.y) - 384.0;
            [
                512.0 + dx * cos_r - dy * sin_r,
                384.0 + dx * sin_r + dy * cos_r,
            ]
        };

        // Basic IR data carries no size (all sizes equal), so stable sorting preserves
        // slot order and selects the first two present points; extended IR selects the
        // two brightest points.
        let mut ranked: Vec<IrPoint> = points.to_vec();
        ranked.sort_by_key(|p| std::cmp::Reverse(p.size));

        let mid = if ranked.len() >= 2 {
            let mut a = unroll(ranked[0]);
            let mut b = unroll(ranked[1]);
            if a[0] > b[0] {
                std::mem::swap(&mut a, &mut b);
            }
            let dist = (b[0] - a[0]).hypot(b[1] - a[1]);
            if dist > 1.0 {
                self.last_distance = dist;
            }
            self.last_pair = Some((a, b));
            [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5]
        } else {
            let r = unroll(ranked[0]);
            let half = self.last_distance * 0.5;
            let is_left = match self.last_pair {
                Some((a, b)) => {
                    let da = (r[0] - a[0]).hypot(r[1] - a[1]);
                    let db = (r[0] - b[0]).hypot(r[1] - b[1]);
                    da <= db
                }
                None => r[0] < 512.0,
            };
            let mx = if is_left { r[0] + half } else { r[0] - half };
            let my = r[1];
            self.last_pair = Some(([mx - half, my], [mx + half, my]));
            [mx, my]
        };

        Some([
            (1.0 - mid[0] / 1024.0).clamp(0.0, 1.0),
            (mid[1] / 768.0).clamp(0.0, 1.0),
        ])
    }
}

/// Decodes core button bytes (masking out accelerometer LSBs).
pub fn parse_core_buttons(bytes: [u8; 2]) -> Buttons {
    Buttons(u16::from_be_bytes(bytes) & 0x1F9F)
}

/// Extracts 10-bit accelerometer values from normal-mode button + 3-byte accel fields.
pub fn parse_raw_accel(buttons: [u8; 2], accel: [u8; 3]) -> [u16; 3] {
    [
        (u16::from(accel[0]) << 2) | u16::from((buttons[0] >> 5) & 3),
        (u16::from(accel[1]) << 2) | (u16::from((buttons[1] >> 5) & 1) << 1),
        (u16::from(accel[2]) << 2) | (u16::from((buttons[1] >> 6) & 1) << 1),
    ]
}

/// Decodes a 6-byte MotionPlus sample into `(rates_dps [yaw, roll, pitch], ext_connected)`.
pub fn parse_motion_plus(bytes: &[u8; 6]) -> ([f32; 3], bool) {
    let yaw_raw = u16::from(bytes[0]) | (u16::from(bytes[3] >> 2) << 8);
    let roll_raw = u16::from(bytes[1]) | (u16::from(bytes[4] >> 2) << 8);
    let pitch_raw = u16::from(bytes[2]) | (u16::from(bytes[5] >> 2) << 8);
    let yaw_slow = (bytes[3] & 0x02) != 0;
    let pitch_slow = (bytes[3] & 0x01) != 0;
    let roll_slow = (bytes[4] & 0x02) != 0;
    let ext_connected = (bytes[4] & 0x01) != 0;

    let convert = |raw: u16, slow: bool, polarity: i32| -> f32 {
        let rate = f64::from((i32::from(raw) - 8063) * polarity) / 13.768;
        let scaled = if slow { rate } else { rate * (2000.0 / 440.0) };
        scaled as f32
    };

    (
        [
            convert(yaw_raw, yaw_slow, -1),
            convert(roll_raw, roll_slow, 1),
            convert(pitch_raw, pitch_slow, -1),
        ],
        ext_connected,
    )
}

fn decode_nunchuk_plain(bytes: &[u8; 6], cal: &NunchukCalibration, out: &mut ExtensionInput) {
    out.stick = [
        cal.stick_x.convert_u8(bytes[0]),
        cal.stick_y.convert_u8(bytes[1]),
    ];
    let raw_accel = [
        (u16::from(bytes[2]) << 2) | u16::from((bytes[5] >> 2) & 0x03),
        (u16::from(bytes[3]) << 2) | u16::from((bytes[5] >> 4) & 0x03),
        (u16::from(bytes[4]) << 2) | u16::from((bytes[5] >> 6) & 0x03),
    ];
    out.acceleration = cal.accel.convert(raw_accel);
    out.nunchuk_buttons = (!bytes[5]) & 0x03;
}

fn decode_nunchuk_passthrough(
    bytes: &[u8; 6],
    cal: &NunchukCalibration,
    out: &mut ExtensionInput,
) -> bool {
    out.stick = [
        cal.stick_x.convert_u8(bytes[0]),
        cal.stick_y.convert_u8(bytes[1]),
    ];
    let raw_accel = [
        (u16::from(bytes[2]) << 2) | (u16::from((bytes[5] >> 4) & 0x01) << 1),
        (u16::from(bytes[3]) << 2) | (u16::from((bytes[5] >> 5) & 0x01) << 1),
        (u16::from(bytes[4] & 0xFE) << 2) | (u16::from((bytes[5] >> 6) & 0x03) << 1),
    ];
    out.acceleration = cal.accel.convert(raw_accel);
    out.nunchuk_buttons = ((!bytes[5]) >> 2) & 0x03;
    (bytes[4] & 0x01) != 0
}

fn decode_classic_format1(bytes: &[u8; 6], cal: &ClassicCalibration, out: &mut ExtensionInput) {
    let lx6 = bytes[0] & 0x3F;
    let ly6 = bytes[1] & 0x3F;
    let rx5 = ((bytes[0] >> 3) & 0x18) | ((bytes[1] >> 5) & 0x06) | (bytes[2] >> 7);
    let ry5 = bytes[2] & 0x1F;
    let lt5 = ((bytes[2] >> 2) & 0x18) | (bytes[3] >> 5);
    let rt5 = bytes[3] & 0x1F;
    out.left = [
        cal.left_x.convert_shifted(lx6, 2),
        cal.left_y.convert_shifted(ly6, 2),
    ];
    out.right = [
        cal.right_x.convert_shifted(rx5, 3),
        cal.right_y.convert_shifted(ry5, 3),
    ];
    out.triggers = [cal.trigger(0, lt5), cal.trigger(1, rt5)];
    out.classic_buttons = (u16::from((!bytes[4]) & 0xFE) << 8) | u16::from(!bytes[5]);
}

fn decode_classic_passthrough(
    bytes: &[u8; 6],
    cal: &ClassicCalibration,
    out: &mut ExtensionInput,
) -> bool {
    let lx5 = (bytes[0] >> 1) & 0x1F;
    let ly5 = (bytes[1] >> 1) & 0x1F;
    let rx5 = ((bytes[0] >> 3) & 0x18) | ((bytes[1] >> 5) & 0x06) | (bytes[2] >> 7);
    let ry5 = bytes[2] & 0x1F;
    let lt5 = ((bytes[2] >> 2) & 0x18) | (bytes[3] >> 5);
    let rt5 = bytes[3] & 0x1F;
    out.left = [
        cal.left_x.convert_shifted(lx5, 3),
        cal.left_y.convert_shifted(ly5, 3),
    ];
    out.right = [
        cal.right_x.convert_shifted(rx5, 3),
        cal.right_y.convert_shifted(ry5, 3),
    ];
    out.triggers = [cal.trigger(0, lt5), cal.trigger(1, rt5)];
    let b4 = bytes[4] | 0x01;
    let b5 = (bytes[5] & 0xFC) | ((bytes[1] & 0x01) << 1) | (bytes[0] & 0x01);
    out.classic_buttons = (u16::from((!b4) & 0xFE) << 8) | u16::from(!b5);
    (bytes[4] & 0x01) != 0
}

/// Output report constructors, all preserving `rumble` in bit 0 of the first payload byte.
/// Each report starts with its report ID.
pub mod output {
    pub fn rumble_report(rumble: bool) -> [u8; 2] {
        [0x10, u8::from(rumble)]
    }

    pub fn leds_report(leds: u8, rumble: bool) -> [u8; 2] {
        [0x11, ((leds & 0x0F) << 4) | u8::from(rumble)]
    }

    pub fn mode_report(continuous: bool, mode: u8, rumble: bool) -> [u8; 3] {
        [0x12, (u8::from(continuous) << 2) | u8::from(rumble), mode]
    }

    pub fn ir_enable_1(enable: bool, rumble: bool) -> [u8; 2] {
        [0x13, (u8::from(enable) << 2) | u8::from(rumble)]
    }

    pub fn status_request(rumble: bool) -> [u8; 2] {
        [0x15, u8::from(rumble)]
    }

    pub fn ir_enable_2(enable: bool, rumble: bool) -> [u8; 2] {
        [0x1A, (u8::from(enable) << 2) | u8::from(rumble)]
    }

    pub fn write_register(address: [u8; 3], data: &[u8], rumble: bool) -> [u8; 22] {
        let mut out = [0u8; 22];
        out[0] = 0x16;
        out[1] = 0x04 | u8::from(rumble);
        out[2..5].copy_from_slice(&address);
        let len = data.len().min(16);
        out[5] = len as u8;
        out[6..6 + len].copy_from_slice(&data[..len]);
        out
    }

    pub fn read_memory(register: bool, address: [u8; 3], size: u16, rumble: bool) -> [u8; 7] {
        let [hi, lo] = size.to_be_bytes();
        [
            0x17,
            (u8::from(register) << 2) | u8::from(rumble),
            address[0],
            address[1],
            address[2],
            hi,
            lo,
        ]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MotionPlusMode {
    Inactive,
    Alone,
    NunchukPassthrough,
    ClassicPassthrough,
}

impl MotionPlusMode {
    fn is_active(self) -> bool {
        !matches!(self, Self::Inactive)
    }

    fn from_id_byte(byte: u8) -> Option<Self> {
        match byte {
            0x04 => Some(Self::Alone),
            0x05 => Some(Self::NunchukPassthrough),
            0x07 => Some(Self::ClassicPassthrough),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SetupPhase {
    InitLeds,
    ReadCal,
    WaitCalPart1 {
        sent_ms: u64,
    },
    WaitCalPart2 {
        sent_ms: u64,
    },
    IrEnable1,
    IrEnable2 {
        ready_ms: u64,
    },
    IrWrite30First {
        ready_ms: u64,
    },
    IrWaitAck {
        next: IrStep,
        sent_ms: u64,
        acked: bool,
    },
    RequestStatus,
    WaitInitialStatus {
        sent_ms: u64,
    },
    /// Extension initialisation & identification (triggered by status 0x20 with flag 0x02).
    ExtWriteF0,
    ExtWaitF0Ack {
        sent_ms: u64,
    },
    ExtWaitFBAck {
        sent_ms: u64,
    },
    ExtWaitId {
        sent_ms: u64,
    },
    ExtWaitCal {
        sent_ms: u64,
    },
    /// MotionPlus probe at 0xA600FA and activation.
    ProbeMotionPlus,
    WaitMotionPlusId {
        sent_ms: u64,
    },
    WaitMotionPlusF0Ack {
        sent_ms: u64,
        activation_mode: u8,
    },
    WaitMotionPlusFEAck {
        sent_ms: u64,
        activation_mode: u8,
    },
    WaitMotionPlusConfirm {
        sent_ms: u64,
        activation_mode: u8,
    },
    /// Check 0xA400FA without deactivating when a 0x20 arrives while MotionPlus is active.
    WaitActiveExtCheck {
        sent_ms: u64,
    },
    SetReportingMode,
    Ready,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IrStep {
    Sensitivity1,
    Sensitivity2,
    Mode,
    Finish30,
    Done,
}

/// Protocol driver for one real Wii Remote.
pub struct RealRemote<T: Transport> {
    slot: usize,
    name: String,
    address: String,
    transport: T,
    phase: SetupPhase,
    connected: bool,
    leds: u8,
    guest_leds_applied: bool,
    rumble: bool,
    cal_buf: [u8; 20],
    accel_cal: AccelCalibration,
    nunchuk_cal: NunchukCalibration,
    classic_cal: ClassicCalibration,
    extension_kind: ExtensionKind,
    motion_plus: MotionPlusMode,
    topology_changed: bool,
    pointer: PointerTracker,
    state: RemoteInput,
    /// Data reports (0x30 and up) received so far.
    data_reports: u64,
    mode_sent_ms: u64,
    /// The extension and MotionPlus last written to the log.
    logged_topology: Option<(ExtensionKind, bool)>,
    trace: bool,
    logs: Vec<String>,
    /// The guest uses this Remote's own accessory (spec 03f section 6): this driver then
    /// leaves the accessory's registers and bytes alone.
    accessory: Option<OwnAccessory>,
}

impl<T: Transport> RealRemote<T> {
    pub fn new(slot: usize, name: String, address: String, transport: T) -> Self {
        Self {
            slot,
            name,
            address,
            transport,
            phase: SetupPhase::InitLeds,
            connected: true,
            leds: 1 << (slot & 3),
            guest_leds_applied: false,
            rumble: false,
            cal_buf: [0; 20],
            accel_cal: AccelCalibration::default(),
            nunchuk_cal: NunchukCalibration::default(),
            classic_cal: ClassicCalibration::default(),
            extension_kind: ExtensionKind::None,
            motion_plus: MotionPlusMode::Inactive,
            topology_changed: true,
            pointer: PointerTracker::default(),
            state: RemoteInput::default(),
            data_reports: 0,
            mode_sent_ms: 0,
            logged_topology: None,
            trace: false,
            logs: Vec::new(),
            accessory: None,
        }
    }

    /// Gives the guest this Remote's own accessory, or takes it back. Either way the Remote is
    /// set up again, and the guest connects to it anew.
    pub fn set_own_accessory(&mut self, own: bool) {
        if own == self.accessory.is_some() {
            return;
        }
        self.accessory = own.then(OwnAccessory::new);
        self.set_topology(ExtensionKind::None, MotionPlusMode::Inactive);
        self.logged_topology = None;
        self.phase = SetupPhase::InitLeds;
    }

    /// The guest's connection to this Remote's own accessory, if it uses that.
    pub fn accessory(&self) -> Option<Accessory> {
        self.accessory.as_ref().map(|own| own.link.clone())
    }

    /// The reporting mode the Remote should be in.
    fn reporting_mode(&self) -> u8 {
        self.accessory.as_ref().map_or(0x37, |own| own.mode)
    }

    fn log_name(&self) -> String {
        format!("real remote {}", self.slot + 1)
    }

    /// Data reports received so far, for measuring the report rate.
    pub fn data_reports(&self) -> u64 {
        self.data_reports
    }

    /// Logs every report sent, and every one received except the data reports.
    pub fn set_trace(&mut self, trace: bool) {
        self.trace = trace;
    }

    fn trace_report(&mut self, direction: &str, report: &[u8]) {
        if self.trace {
            let hidden = self.accessory.is_some() && carries_accessory_data(report);
            let shown = if hidden {
                &report[..report.len().min(6)]
            } else {
                report
            };
            let bytes: Vec<_> = shown.iter().map(|byte| format!("{byte:02x}")).collect();
            self.logs.push(format!(
                "real remote {} {direction} {}{}",
                self.slot + 1,
                bytes.join(" "),
                if hidden { " (data not shown)" } else { "" }
            ));
        }
    }

    /// Logs what is plugged in once setup finished, and again when that changes.
    fn log_topology(&mut self) {
        let topology = self.topology();
        if self.phase != SetupPhase::Ready || self.logged_topology == Some(topology) {
            return;
        }
        self.logged_topology = Some(topology);
        if self.accessory.is_some() {
            self.logs.push(format!(
                "{} ready: the game uses its own accessory",
                self.log_name()
            ));
            return;
        }
        let (kind, motion_plus) = topology;
        self.logs.push(format!(
            "real remote {} ready: extension {}, MotionPlus {}",
            self.slot + 1,
            match kind {
                ExtensionKind::None => "none",
                ExtensionKind::Nunchuk => "Nunchuk",
                ExtensionKind::Classic => "Classic Controller",
            },
            if motion_plus { "found" } else { "not found" }
        ));
    }

    pub fn is_connected(&self) -> bool {
        self.connected
    }

    #[cfg(any(test, feature = "fake"))]
    pub fn is_ready(&self) -> bool {
        self.phase == SetupPhase::Ready
    }

    pub fn input(&self) -> RemoteInput {
        self.state
    }

    pub fn topology(&self) -> (ExtensionKind, bool) {
        (self.extension_kind, self.motion_plus.is_active())
    }

    /// Returns `Some((kind, motion_plus))` if the detected extension topology changed.
    #[cfg(any(test, feature = "fake"))]
    pub fn take_topology_change(&mut self) -> Option<(ExtensionKind, bool)> {
        std::mem::take(&mut self.topology_changed).then(|| self.topology())
    }

    pub fn drain_logs(&mut self) -> Vec<String> {
        std::mem::take(&mut self.logs)
    }

    #[cfg(any(test, feature = "fake"))]
    pub fn transport(&self) -> &T {
        &self.transport
    }

    #[cfg(any(test, feature = "fake"))]
    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }

    /// Reflects guest LED and rumble state onto the real remote.
    pub fn set_guest_output(&mut self, leds: u8, rumble: bool) {
        let leds = leds & 0x0F;
        let leds_changed = if self.guest_leds_applied {
            leds != self.leds
        } else if leds != 0 {
            self.guest_leds_applied = true;
            leds != self.leds
        } else {
            false
        };
        let rumble_changed = rumble != self.rumble;
        if leds_changed {
            self.leds = leds;
        }
        self.rumble = rumble;
        if !self.connected || self.phase == SetupPhase::InitLeds {
            return;
        }
        if leds_changed {
            let report = output::leds_report(self.leds, self.rumble);
            self.send(&report);
        } else if rumble_changed {
            let report = output::rumble_report(self.rumble);
            self.send(&report);
        }
    }

    /// Drains incoming reports and advances timed setup steps.
    pub fn poll(&mut self, now_ms: u64) {
        if !self.connected {
            return;
        }
        while let Some(event) = self.transport.recv() {
            match event {
                Event::Disconnected => {
                    self.connected = false;
                    self.logs.push(format!(
                        "real remote {} disconnected: {} ({})",
                        self.slot + 1,
                        self.name,
                        self.address
                    ));
                    return;
                }
                Event::Report(bytes) => {
                    self.handle_report(&bytes, now_ms);
                }
            }
        }
        self.advance(now_ms);
        self.log_topology();
    }

    fn send(&mut self, report: &[u8]) {
        self.trace_report("sent", report);
        if let Err(error) = self.transport.send(report) {
            self.logs.push(format!(
                "real remote {} send failed: {error}",
                self.slot + 1
            ));
            self.connected = false;
        }
    }

    fn set_topology(&mut self, kind: ExtensionKind, motion_plus: MotionPlusMode) {
        if self.extension_kind != kind || self.motion_plus != motion_plus {
            let prev = self.topology();
            self.extension_kind = kind;
            self.motion_plus = motion_plus;
            if prev != self.topology() {
                self.topology_changed = true;
            }
            if kind != ExtensionKind::Nunchuk {
                self.state.extension.stick = [0.0; 2];
                self.state.extension.acceleration = [0.0, 0.0, 1.0];
                self.state.extension.nunchuk_buttons = 0;
            }
            if kind != ExtensionKind::Classic {
                self.state.extension.left = [0.0; 2];
                self.state.extension.right = [0.0; 2];
                self.state.extension.triggers = [0.0; 2];
                self.state.extension.classic_buttons = 0;
            }
            if !motion_plus.is_active() {
                self.state.extension.rates = [0.0; 3];
            }
        }
    }

    fn advance(&mut self, now_ms: u64) {
        loop {
            if !self.connected {
                return;
            }
            match self.phase {
                SetupPhase::InitLeds => {
                    let report = output::leds_report(self.leds, self.rumble);
                    self.send(&report);
                    self.phase = SetupPhase::ReadCal;
                }
                SetupPhase::ReadCal => {
                    let report = output::read_memory(false, [0x00, 0x00, 0x16], 20, self.rumble);
                    self.send(&report);
                    self.phase = SetupPhase::WaitCalPart1 { sent_ms: now_ms };
                    return;
                }
                SetupPhase::WaitCalPart1 { sent_ms }
                    if now_ms.saturating_sub(sent_ms) >= STEP_TIMEOUT_MS =>
                {
                    self.phase = SetupPhase::IrEnable1;
                }
                SetupPhase::WaitCalPart2 { sent_ms }
                    if now_ms.saturating_sub(sent_ms) >= STEP_TIMEOUT_MS =>
                {
                    if let Some(cal) = AccelCalibration::from_eeprom_block(&self.cal_buf[..10]) {
                        self.accel_cal = cal;
                    }
                    self.phase = SetupPhase::IrEnable1;
                }
                SetupPhase::IrEnable1 => {
                    let report = output::ir_enable_1(true, self.rumble);
                    self.send(&report);
                    self.phase = SetupPhase::IrEnable2 {
                        ready_ms: now_ms.saturating_add(IR_WRITE_DELAY_MS),
                    };
                    return;
                }
                SetupPhase::IrEnable2 { ready_ms } if now_ms >= ready_ms => {
                    let report = output::ir_enable_2(true, self.rumble);
                    self.send(&report);
                    self.phase = SetupPhase::IrWrite30First {
                        ready_ms: now_ms.saturating_add(IR_WRITE_DELAY_MS),
                    };
                    return;
                }
                SetupPhase::IrWrite30First { ready_ms } if now_ms >= ready_ms => {
                    let report = output::write_register([0xB0, 0x00, 0x30], &[0x08], self.rumble);
                    self.send(&report);
                    self.phase = SetupPhase::IrWaitAck {
                        next: IrStep::Sensitivity1,
                        sent_ms: now_ms,
                        acked: false,
                    };
                    return;
                }
                SetupPhase::IrWaitAck {
                    next,
                    sent_ms,
                    acked,
                } => {
                    let elapsed = now_ms.saturating_sub(sent_ms);
                    let ready =
                        (acked && elapsed >= IR_WRITE_DELAY_MS) || elapsed >= STEP_TIMEOUT_MS;
                    if !ready {
                        return;
                    }
                    match next {
                        IrStep::Sensitivity1 => {
                            let report = output::write_register(
                                [0xB0, 0x00, 0x00],
                                &IR_SENSITIVITY_BLOCK_1,
                                self.rumble,
                            );
                            self.send(&report);
                            self.phase = SetupPhase::IrWaitAck {
                                next: IrStep::Sensitivity2,
                                sent_ms: now_ms,
                                acked: false,
                            };
                            return;
                        }
                        IrStep::Sensitivity2 => {
                            let report = output::write_register(
                                [0xB0, 0x00, 0x1A],
                                &IR_SENSITIVITY_BLOCK_2,
                                self.rumble,
                            );
                            self.send(&report);
                            self.phase = SetupPhase::IrWaitAck {
                                next: IrStep::Mode,
                                sent_ms: now_ms,
                                acked: false,
                            };
                            return;
                        }
                        IrStep::Mode => {
                            let report = output::write_register(
                                [0xB0, 0x00, 0x33],
                                &[IR_MODE_BASIC],
                                self.rumble,
                            );
                            self.send(&report);
                            self.phase = SetupPhase::IrWaitAck {
                                next: IrStep::Finish30,
                                sent_ms: now_ms,
                                acked: false,
                            };
                            return;
                        }
                        IrStep::Finish30 => {
                            let report =
                                output::write_register([0xB0, 0x00, 0x30], &[0x08], self.rumble);
                            self.send(&report);
                            self.phase = SetupPhase::IrWaitAck {
                                next: IrStep::Done,
                                sent_ms: now_ms,
                                acked: false,
                            };
                            return;
                        }
                        IrStep::Done => {
                            self.phase = SetupPhase::RequestStatus;
                        }
                    }
                }
                SetupPhase::RequestStatus => {
                    let report = output::status_request(self.rumble);
                    self.send(&report);
                    self.phase = SetupPhase::WaitInitialStatus { sent_ms: now_ms };
                    return;
                }
                SetupPhase::WaitInitialStatus { sent_ms }
                    if now_ms.saturating_sub(sent_ms) >= STEP_TIMEOUT_MS =>
                {
                    self.phase = self.after_status();
                }
                SetupPhase::ExtWriteF0 => {
                    let report = output::write_register([0xA4, 0x00, 0xF0], &[0x55], self.rumble);
                    self.send(&report);
                    self.phase = SetupPhase::ExtWaitF0Ack { sent_ms: now_ms };
                    return;
                }
                SetupPhase::ExtWaitF0Ack { sent_ms }
                    if now_ms.saturating_sub(sent_ms) >= STEP_TIMEOUT_MS =>
                {
                    let report = output::write_register([0xA4, 0x00, 0xFB], &[0x00], self.rumble);
                    self.send(&report);
                    self.phase = SetupPhase::ExtWaitFBAck { sent_ms: now_ms };
                    return;
                }
                SetupPhase::ExtWaitFBAck { sent_ms }
                    if now_ms.saturating_sub(sent_ms) >= STEP_TIMEOUT_MS =>
                {
                    let report = output::read_memory(true, [0xA4, 0x00, 0xFA], 6, self.rumble);
                    self.send(&report);
                    self.phase = SetupPhase::ExtWaitId { sent_ms: now_ms };
                    return;
                }
                SetupPhase::ExtWaitId { sent_ms }
                    if now_ms.saturating_sub(sent_ms) >= STEP_TIMEOUT_MS =>
                {
                    self.phase = SetupPhase::ProbeMotionPlus;
                }
                SetupPhase::ExtWaitCal { sent_ms }
                    if now_ms.saturating_sub(sent_ms) >= STEP_TIMEOUT_MS =>
                {
                    self.phase = SetupPhase::ProbeMotionPlus;
                }
                SetupPhase::ProbeMotionPlus => {
                    let report = output::read_memory(true, [0xA6, 0x00, 0xFA], 6, self.rumble);
                    self.send(&report);
                    self.phase = SetupPhase::WaitMotionPlusId { sent_ms: now_ms };
                    return;
                }
                SetupPhase::WaitMotionPlusId { sent_ms }
                    if now_ms.saturating_sub(sent_ms) >= STEP_TIMEOUT_MS =>
                {
                    self.phase = SetupPhase::SetReportingMode;
                }
                SetupPhase::WaitMotionPlusF0Ack {
                    sent_ms,
                    activation_mode,
                } if now_ms.saturating_sub(sent_ms) >= STEP_TIMEOUT_MS => {
                    let report =
                        output::write_register([0xA6, 0x00, 0xFE], &[activation_mode], self.rumble);
                    self.send(&report);
                    self.phase = SetupPhase::WaitMotionPlusFEAck {
                        sent_ms: now_ms,
                        activation_mode,
                    };
                    return;
                }
                SetupPhase::WaitMotionPlusFEAck {
                    sent_ms,
                    activation_mode,
                } if now_ms.saturating_sub(sent_ms) >= STEP_TIMEOUT_MS => {
                    let report = output::read_memory(true, [0xA4, 0x00, 0xFA], 6, self.rumble);
                    self.send(&report);
                    self.phase = SetupPhase::WaitMotionPlusConfirm {
                        sent_ms: now_ms,
                        activation_mode,
                    };
                    return;
                }
                SetupPhase::WaitMotionPlusConfirm { sent_ms, .. }
                    if now_ms.saturating_sub(sent_ms) >= STEP_TIMEOUT_MS =>
                {
                    self.phase = SetupPhase::SetReportingMode;
                }
                SetupPhase::WaitActiveExtCheck { sent_ms }
                    if now_ms.saturating_sub(sent_ms) >= STEP_TIMEOUT_MS =>
                {
                    self.phase = SetupPhase::SetReportingMode;
                }
                SetupPhase::SetReportingMode => {
                    let report = output::mode_report(true, self.reporting_mode(), self.rumble);
                    self.send(&report);
                    self.mode_sent_ms = now_ms;
                    self.phase = SetupPhase::Ready;
                    if let Some(own) = &self.accessory {
                        own.link.set_ready();
                    }
                    return;
                }
                SetupPhase::Ready => {
                    let name = self.log_name();
                    let Some(own) = &mut self.accessory else {
                        return;
                    };
                    match own.next(&name, now_ms, &mut self.logs) {
                        Some(Next::SetMode) => self.phase = SetupPhase::SetReportingMode,
                        Some(Next::Send(report)) => self.send(&report),
                        None => return,
                    }
                }
                _ => return,
            }
        }
    }

    /// The setup step after the first status report: with the guest using the accessory, there
    /// is nothing to look for or switch on.
    fn after_status(&self) -> SetupPhase {
        if self.accessory.is_some() {
            SetupPhase::SetReportingMode
        } else {
            SetupPhase::ProbeMotionPlus
        }
    }

    fn handle_report(&mut self, bytes: &[u8], now_ms: u64) {
        let Some((&id, payload)) = bytes.split_first() else {
            return;
        };
        if id >= 0x30 {
            self.data_reports += 1;
            if id != self.reporting_mode()
                && self.phase == SetupPhase::Ready
                && now_ms.saturating_sub(self.mode_sent_ms) >= MODE_RETRY_MS
            {
                self.logs.push(format!(
                    "real remote {}: reporting mode changed to {id:#04x} from outside; setting it again",
                    self.slot + 1
                ));
                self.phase = SetupPhase::SetReportingMode;
            }
        } else {
            self.trace_report("got", bytes);
        }
        let name = self.log_name();
        if let Some(own) = &mut self.accessory
            && self.connected
        {
            match id {
                0x21 | 0x22 if own.link.is_ready() => {
                    own.answer(&name, bytes, now_ms, &mut self.logs);
                }
                0x30.. => own.data(bytes),
                _ => {}
            }
        }
        match id {
            0x20 => self.handle_status(payload, now_ms),
            0x21 => self.handle_read_reply(payload, now_ms),
            0x22 => self.handle_ack(payload, now_ms),
            0x30 | 0x32 | 0x34 if payload.len() >= 2 => {
                self.state.buttons = parse_core_buttons([payload[0], payload[1]]);
            }
            0x31 | 0x35 if payload.len() >= 5 => {
                let btns = [payload[0], payload[1]];
                self.state.buttons = parse_core_buttons(btns);
                let raw = parse_raw_accel(btns, [payload[2], payload[3], payload[4]]);
                self.state.acceleration = self.accel_cal.convert(raw);
            }
            0x33 if payload.len() >= 17 => {
                let btns = [payload[0], payload[1]];
                self.state.buttons = parse_core_buttons(btns);
                let raw = parse_raw_accel(btns, [payload[2], payload[3], payload[4]]);
                self.state.acceleration = self.accel_cal.convert(raw);
                let points = parse_ir_extended(&payload[5..17]);
                self.state.pointer = self
                    .pointer
                    .update(&points, self.state.acceleration)
                    .map(Pointer::Plain);
            }
            0x36 if payload.len() >= 12 => {
                self.state.buttons = parse_core_buttons([payload[0], payload[1]]);
                let points = parse_ir_basic(&payload[2..12]);
                self.state.pointer = self
                    .pointer
                    .update(&points, self.state.acceleration)
                    .map(Pointer::Plain);
            }
            0x37 if payload.len() >= 21 => {
                let btns = [payload[0], payload[1]];
                self.state.buttons = parse_core_buttons(btns);
                let raw = parse_raw_accel(btns, [payload[2], payload[3], payload[4]]);
                self.state.acceleration = self.accel_cal.convert(raw);
                let points = parse_ir_basic(&payload[5..15]);
                self.state.pointer = self
                    .pointer
                    .update(&points, self.state.acceleration)
                    .map(Pointer::Plain);
                if self.accessory.is_some() {
                    return;
                }
                let mut ext = [0; 6];
                ext.copy_from_slice(&payload[15..21]);
                self.handle_extension_data(&ext, now_ms);
            }
            _ => {}
        }
    }

    fn handle_status(&mut self, payload: &[u8], now_ms: u64) {
        if payload.len() < 6 {
            return;
        }
        self.state.buttons = parse_core_buttons([payload[0], payload[1]]);
        let flags = payload[2];
        self.state.battery = payload[5];
        let ext_connected = (flags & 0x02) != 0;
        if let Some(own) = &self.accessory {
            own.link.set_present(ext_connected);
            // Reports stop at every change until the mode is set again.
            if matches!(
                self.phase,
                SetupPhase::WaitInitialStatus { .. } | SetupPhase::Ready
            ) {
                self.phase = SetupPhase::SetReportingMode;
            }
            return;
        }

        // Ignore the expected activation status report while activating MotionPlus.
        if matches!(
            self.phase,
            SetupPhase::WaitMotionPlusFEAck { .. } | SetupPhase::WaitMotionPlusConfirm { .. }
        ) && ext_connected
        {
            return;
        }

        if !ext_connected {
            self.set_topology(ExtensionKind::None, MotionPlusMode::Inactive);
            self.nunchuk_cal = NunchukCalibration::default();
            self.classic_cal = ClassicCalibration::default();
            // On initial setup or unplug, probe MotionPlus once (an inactive MotionPlus has
            // ext_connected == false) then resend 0x12.
            self.phase = SetupPhase::ProbeMotionPlus;
            return;
        }

        // Extension flag is set.
        if self.phase == SetupPhase::Ready && self.motion_plus.is_active() {
            // Check 0xA400FA first so we do not deactivate an active MotionPlus unnecessarily.
            let report = output::read_memory(true, [0xA4, 0x00, 0xFA], 6, self.rumble);
            self.send(&report);
            self.phase = SetupPhase::WaitActiveExtCheck { sent_ms: now_ms };
        } else if matches!(
            self.phase,
            SetupPhase::WaitInitialStatus { .. } | SetupPhase::Ready
        ) {
            self.motion_plus = MotionPlusMode::Inactive;
            self.phase = SetupPhase::ExtWriteF0;
        }
    }

    fn handle_read_reply(&mut self, payload: &[u8], now_ms: u64) {
        if payload.len() < 21 {
            return;
        }
        self.state.buttons = parse_core_buttons([payload[0], payload[1]]);
        let size = usize::from((payload[2] >> 4) + 1);
        let error = payload[2] & 0x0F;
        let addr = u16::from_be_bytes([payload[3], payload[4]]);
        let data = &payload[5..5 + size.min(16)];

        match self.phase {
            SetupPhase::WaitCalPart1 { .. } if addr == 0x0016 => {
                if error == 0 && data.len() >= 16 {
                    self.cal_buf[..16].copy_from_slice(&data[..16]);
                    self.phase = SetupPhase::WaitCalPart2 { sent_ms: now_ms };
                } else {
                    self.logs.push(format!(
                        "real remote {}: accelerometer calibration read failed (error {error}); using defaults",
                        self.slot + 1
                    ));
                    self.phase = SetupPhase::IrEnable1;
                }
            }
            SetupPhase::WaitCalPart2 { .. } if addr == 0x0026 => {
                if error == 0 && data.len() >= 4 {
                    self.cal_buf[16..20].copy_from_slice(&data[..4]);
                    if let Some(cal) = AccelCalibration::from_eeprom_block(&self.cal_buf[0..10]) {
                        self.accel_cal = cal;
                    } else if let Some(cal) =
                        AccelCalibration::from_eeprom_block(&self.cal_buf[10..20])
                    {
                        self.accel_cal = cal;
                    } else {
                        self.logs.push(format!(
                            "real remote {}: accelerometer calibration checksum failed for both blocks; using first block",
                            self.slot + 1
                        ));
                        if let Some(cal) =
                            AccelCalibration::from_eeprom_block_unchecked(&self.cal_buf[0..10])
                        {
                            self.accel_cal = cal;
                        }
                    }
                } else if let Some(cal) = AccelCalibration::from_eeprom_block(&self.cal_buf[0..10])
                {
                    self.accel_cal = cal;
                }
                self.phase = SetupPhase::IrEnable1;
            }
            SetupPhase::ExtWaitId { .. } if addr == 0x00FA => {
                if error != 0 || data.len() < 6 {
                    self.set_topology(ExtensionKind::None, MotionPlusMode::Inactive);
                    self.phase = SetupPhase::ProbeMotionPlus;
                    return;
                }
                let mut id = [0; 6];
                id.copy_from_slice(&data[..6]);
                match id {
                    ID_NUNCHUK => {
                        self.set_topology(ExtensionKind::Nunchuk, MotionPlusMode::Inactive);
                        self.nunchuk_cal = NunchukCalibration::default();
                        let report = output::read_memory(true, [0xA4, 0x00, 0x20], 16, self.rumble);
                        self.send(&report);
                        self.phase = SetupPhase::ExtWaitCal { sent_ms: now_ms };
                    }
                    ID_CLASSIC | ID_CLASSIC_PRO => {
                        self.set_topology(ExtensionKind::Classic, MotionPlusMode::Inactive);
                        self.classic_cal = ClassicCalibration::default();
                        let report = output::read_memory(true, [0xA4, 0x00, 0x20], 16, self.rumble);
                        self.send(&report);
                        self.phase = SetupPhase::ExtWaitCal { sent_ms: now_ms };
                    }
                    [
                        0x00 | 0x01,
                        0x00,
                        0xA4,
                        0x20,
                        mode @ (0x04 | 0x05 | 0x07),
                        0x05,
                    ] => {
                        let mp = MotionPlusMode::from_id_byte(mode)
                            .expect("the pattern admits only the three MotionPlus modes");
                        let kind = match mp {
                            MotionPlusMode::NunchukPassthrough => ExtensionKind::Nunchuk,
                            MotionPlusMode::ClassicPassthrough => ExtensionKind::Classic,
                            _ => ExtensionKind::None,
                        };
                        self.set_topology(kind, mp);
                        self.phase = SetupPhase::SetReportingMode;
                    }
                    [0x00 | 0x01, 0x00, 0xA4, 0x20, 0x00, 0x05] => {
                        self.set_topology(ExtensionKind::None, MotionPlusMode::Inactive);
                        self.phase = SetupPhase::ProbeMotionPlus;
                    }
                    other => {
                        self.logs.push(format!(
                            "real remote {}: unsupported extension {:02x?}",
                            self.slot + 1,
                            other
                        ));
                        self.set_topology(ExtensionKind::None, MotionPlusMode::Inactive);
                        self.phase = SetupPhase::ProbeMotionPlus;
                    }
                }
            }
            SetupPhase::ExtWaitCal { .. } if addr == 0x0020 => {
                if error == 0 && data.len() >= 16 {
                    match self.extension_kind {
                        ExtensionKind::Nunchuk => {
                            if let Some(cal) = NunchukCalibration::from_block(data) {
                                self.nunchuk_cal = cal;
                            }
                        }
                        ExtensionKind::Classic => {
                            if let Some(cal) = ClassicCalibration::from_block(data) {
                                self.classic_cal = cal;
                            }
                        }
                        ExtensionKind::None => {}
                    }
                }
                self.phase = SetupPhase::ProbeMotionPlus;
            }
            SetupPhase::WaitMotionPlusId { .. } if addr == 0x00FA => {
                let detected = error == 0
                    && data.len() >= 6
                    && matches!(
                        data[..6],
                        [
                            0x00 | 0x01,
                            0x00,
                            0xA6,
                            0x20,
                            0x00 | 0x04 | 0x05 | 0x07,
                            0x05
                        ]
                    );
                if detected {
                    let activation_mode = match self.extension_kind {
                        ExtensionKind::None => 0x04,
                        ExtensionKind::Nunchuk => 0x05,
                        ExtensionKind::Classic => 0x07,
                    };
                    let report = output::write_register([0xA6, 0x00, 0xF0], &[0x55], self.rumble);
                    self.send(&report);
                    self.phase = SetupPhase::WaitMotionPlusF0Ack {
                        sent_ms: now_ms,
                        activation_mode,
                    };
                } else {
                    self.phase = SetupPhase::SetReportingMode;
                }
            }
            SetupPhase::WaitMotionPlusConfirm {
                activation_mode, ..
            } if addr == 0x00FA => {
                if error == 0
                    && data.len() >= 6
                    && data[1..4] == [0x00, 0xA4, 0x20]
                    && data[5] == 0x05
                    && let Some(mp) = MotionPlusMode::from_id_byte(data[4])
                {
                    let kind = match mp {
                        MotionPlusMode::NunchukPassthrough => ExtensionKind::Nunchuk,
                        MotionPlusMode::ClassicPassthrough => ExtensionKind::Classic,
                        _ => ExtensionKind::None,
                    };
                    self.set_topology(kind, mp);
                } else if let Some(mp) = MotionPlusMode::from_id_byte(activation_mode) {
                    let kind = match mp {
                        MotionPlusMode::NunchukPassthrough => ExtensionKind::Nunchuk,
                        MotionPlusMode::ClassicPassthrough => ExtensionKind::Classic,
                        _ => ExtensionKind::None,
                    };
                    self.set_topology(kind, mp);
                }
                self.phase = SetupPhase::SetReportingMode;
            }
            SetupPhase::WaitActiveExtCheck { .. } if addr == 0x00FA => {
                if error == 0
                    && data.len() >= 6
                    && data[1..4] == [0x00, 0xA4, 0x20]
                    && data[5] == 0x05
                    && let Some(mp) = MotionPlusMode::from_id_byte(data[4])
                {
                    let kind = match mp {
                        MotionPlusMode::NunchukPassthrough => ExtensionKind::Nunchuk,
                        MotionPlusMode::ClassicPassthrough => ExtensionKind::Classic,
                        _ => ExtensionKind::None,
                    };
                    self.set_topology(kind, mp);
                    self.phase = SetupPhase::SetReportingMode;
                } else {
                    self.motion_plus = MotionPlusMode::Inactive;
                    self.phase = SetupPhase::ExtWriteF0;
                }
            }
            _ => {}
        }
    }

    fn handle_ack(&mut self, payload: &[u8], now_ms: u64) {
        if payload.len() < 4 {
            return;
        }
        self.state.buttons = parse_core_buttons([payload[0], payload[1]]);
        let report_id = payload[2];
        if report_id != 0x16 {
            return;
        }
        match self.phase {
            SetupPhase::IrWaitAck { next, sent_ms, .. } => {
                self.phase = SetupPhase::IrWaitAck {
                    next,
                    sent_ms,
                    acked: true,
                };
            }
            SetupPhase::ExtWaitF0Ack { .. } => {
                let report = output::write_register([0xA4, 0x00, 0xFB], &[0x00], self.rumble);
                self.send(&report);
                self.phase = SetupPhase::ExtWaitFBAck { sent_ms: now_ms };
            }
            SetupPhase::ExtWaitFBAck { .. } => {
                let report = output::read_memory(true, [0xA4, 0x00, 0xFA], 6, self.rumble);
                self.send(&report);
                self.phase = SetupPhase::ExtWaitId { sent_ms: now_ms };
            }
            SetupPhase::WaitMotionPlusF0Ack {
                activation_mode, ..
            } => {
                let report =
                    output::write_register([0xA6, 0x00, 0xFE], &[activation_mode], self.rumble);
                self.send(&report);
                self.phase = SetupPhase::WaitMotionPlusFEAck {
                    sent_ms: now_ms,
                    activation_mode,
                };
            }
            SetupPhase::WaitMotionPlusFEAck {
                activation_mode, ..
            } => {
                let report = output::read_memory(true, [0xA4, 0x00, 0xFA], 6, self.rumble);
                self.send(&report);
                self.phase = SetupPhase::WaitMotionPlusConfirm {
                    sent_ms: now_ms,
                    activation_mode,
                };
            }
            _ => {}
        }
    }

    fn handle_extension_data(&mut self, bytes: &[u8; 6], _now_ms: u64) {
        match self.motion_plus {
            MotionPlusMode::Inactive => match self.extension_kind {
                ExtensionKind::None => {}
                ExtensionKind::Nunchuk => {
                    decode_nunchuk_plain(bytes, &self.nunchuk_cal, &mut self.state.extension);
                }
                ExtensionKind::Classic => {
                    decode_classic_format1(bytes, &self.classic_cal, &mut self.state.extension);
                }
            },
            MotionPlusMode::Alone => {
                if (bytes[5] & 0x02) != 0 {
                    let (rates, ext_connected) = parse_motion_plus(bytes);
                    self.state.extension.rates = rates;
                    if ext_connected && self.phase == SetupPhase::Ready {
                        // Back extension plugged into an active MotionPlus: deactivate so we
                        // identify it and re-enter passthrough mode.
                        self.motion_plus = MotionPlusMode::Inactive;
                        self.phase = SetupPhase::ExtWriteF0;
                    }
                }
            }
            MotionPlusMode::NunchukPassthrough => {
                if (bytes[5] & 0x02) != 0 {
                    let (rates, ext_connected) = parse_motion_plus(bytes);
                    self.state.extension.rates = rates;
                    if !ext_connected {
                        self.set_topology(ExtensionKind::None, MotionPlusMode::Alone);
                    }
                } else {
                    let ext_connected = decode_nunchuk_passthrough(
                        bytes,
                        &self.nunchuk_cal,
                        &mut self.state.extension,
                    );
                    if !ext_connected {
                        self.set_topology(ExtensionKind::None, MotionPlusMode::Alone);
                    }
                }
            }
            MotionPlusMode::ClassicPassthrough => {
                if (bytes[5] & 0x02) != 0 {
                    let (rates, ext_connected) = parse_motion_plus(bytes);
                    self.state.extension.rates = rates;
                    if !ext_connected {
                        self.set_topology(ExtensionKind::None, MotionPlusMode::Alone);
                    }
                } else {
                    let ext_connected = decode_classic_passthrough(
                        bytes,
                        &self.classic_cal,
                        &mut self.state.extension,
                    );
                    if !ext_connected {
                        self.set_topology(ExtensionKind::None, MotionPlusMode::Alone);
                    }
                }
            }
        }
    }
}

/// Manages up to four real Wii Remotes assigned to emulated slots 0..4 (remotes 1..4).
pub struct RealRemoteManager<T: Transport> {
    slots: [Option<RealRemote<T>>; 4],
    logs: Vec<String>,
    /// Slots whose real remote disconnected since the last drain.
    disconnected: Vec<usize>,
    trace: bool,
    own_accessories: [bool; 4],
}

impl<T: Transport> Default for RealRemoteManager<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Transport> RealRemoteManager<T> {
    pub fn new() -> Self {
        Self {
            slots: [None, None, None, None],
            logs: Vec::new(),
            disconnected: Vec::new(),
            trace: false,
            own_accessories: [false; 4],
        }
    }

    /// Logs the setup traffic of remotes connected from now on ([`RealRemote::set_trace`]).
    pub fn set_trace(&mut self, trace: bool) {
        self.trace = trace;
    }

    /// Assigns a newly connected real remote to the lowest unused slot `0..4`.
    pub fn attach(&mut self, name: String, address: String, transport: T) -> Option<usize> {
        let slot = self.slots.iter().position(Option::is_none)?;
        self.logs.push(format!(
            "real remote {} connected: {} ({})",
            slot + 1,
            name,
            address
        ));
        let mut remote = RealRemote::new(slot, name, address, transport);
        remote.set_trace(self.trace);
        remote.set_own_accessory(self.own_accessories[slot]);
        self.slots[slot] = Some(remote);
        Some(slot)
    }

    #[cfg(any(test, feature = "fake"))]
    pub fn is_connected(&self, slot: usize) -> bool {
        self.slots.get(slot).is_some_and(Option::is_some)
    }

    pub fn remote(&self, slot: usize) -> Option<&RealRemote<T>> {
        self.slots.get(slot)?.as_ref()
    }

    #[cfg(any(test, feature = "fake"))]
    pub fn remote_mut(&mut self, slot: usize) -> Option<&mut RealRemote<T>> {
        self.slots.get_mut(slot)?.as_mut()
    }

    pub fn poll(&mut self, now_ms: u64) {
        for slot in 0..4 {
            let mut drop_slot = false;
            if let Some(remote) = &mut self.slots[slot] {
                remote.poll(now_ms);
                self.logs.extend(remote.drain_logs());
                if !remote.is_connected() {
                    drop_slot = true;
                }
            }
            if drop_slot {
                self.slots[slot] = None;
                self.disconnected.push(slot);
            }
        }
    }

    pub fn set_guest_output(&mut self, slot: usize, leds: u8, rumble: bool) {
        if let Some(remote) = self.slots.get_mut(slot).and_then(Option::as_mut) {
            remote.set_guest_output(leds, rumble);
            self.logs.extend(remote.drain_logs());
        }
    }

    /// Slots whose real remote gives the guest its own accessory
    /// ([`RealRemote::set_own_accessory`]).
    pub fn set_own_accessories(&mut self, own: [bool; 4]) {
        self.own_accessories = own;
        for (remote, own) in self.slots.iter_mut().zip(own) {
            if let Some(remote) = remote {
                remote.set_own_accessory(own);
            }
        }
    }

    pub fn accessories(&self) -> [Option<Accessory>; 4] {
        std::array::from_fn(|slot| self.slots[slot].as_ref().and_then(RealRemote::accessory))
    }

    pub fn inputs(&self) -> [Option<RemoteInput>; 4] {
        std::array::from_fn(|slot| self.slots[slot].as_ref().map(RealRemote::input))
    }

    /// Slots whose real remote disconnected since the last call.
    pub fn take_disconnected(&mut self) -> Vec<usize> {
        std::mem::take(&mut self.disconnected)
    }

    pub fn drain_logs(&mut self) -> Vec<String> {
        std::mem::take(&mut self.logs)
    }
}

/// Builders for raw input reports, as a fake device sends them (tests and replay fixtures).
#[cfg(any(test, feature = "fake"))]
pub mod test_reports {
    use super::*;

    pub fn status(buttons: Buttons, flags: u8, battery: u8) -> Vec<u8> {
        let [b0, b1] = (buttons.0 & 0x1F9F).to_be_bytes();
        vec![0x20, b0, b1, flags, 0x00, 0x00, battery]
    }

    pub fn read_reply(addr: u16, error: u8, data: &[u8]) -> Vec<u8> {
        let mut out = vec![0x21, 0x00, 0x00];
        let size_err = if error == 0 {
            (((data.len().saturating_sub(1)) as u8) << 4) & 0xF0
        } else {
            0xF0 | (error & 0x0F)
        };
        out.push(size_err);
        out.extend_from_slice(&addr.to_be_bytes());
        let mut buf = [0u8; 16];
        let n = data.len().min(16);
        buf[..n].copy_from_slice(&data[..n]);
        out.extend_from_slice(&buf);
        out
    }

    pub fn ack(report_id: u8, result: u8) -> Vec<u8> {
        vec![0x22, 0x00, 0x00, report_id, result]
    }

    fn encode_basic_pair(first: Option<IrPoint>, second: Option<IrPoint>) -> [u8; 5] {
        let p1 = first.unwrap_or(IrPoint {
            x: 1023,
            y: 1023,
            size: 0,
        });
        let p2 = second.unwrap_or(IrPoint {
            x: 1023,
            y: 1023,
            size: 0,
        });
        [
            p1.x as u8,
            p1.y as u8,
            (((p1.y >> 8) & 3) << 6) as u8
                | (((p1.x >> 8) & 3) << 4) as u8
                | (((p2.y >> 8) & 3) << 2) as u8
                | ((p2.x >> 8) & 3) as u8,
            p2.x as u8,
            p2.y as u8,
        ]
    }

    pub fn data_0x37_slots(
        buttons: Buttons,
        accel: [u16; 3],
        ir_slots: [Option<IrPoint>; 4],
        ext: [u8; 6],
    ) -> Vec<u8> {
        let [mut b0, mut b1] = (buttons.0 & 0x1F9F).to_be_bytes();
        b0 |= ((accel[0] & 3) << 5) as u8;
        b1 |= ((accel[2] & 2) << 5) as u8;
        b1 |= ((accel[1] & 2) << 4) as u8;
        let mut ir = [0xFFu8; 10];
        ir[0..5].copy_from_slice(&encode_basic_pair(ir_slots[0], ir_slots[1]));
        ir[5..10].copy_from_slice(&encode_basic_pair(ir_slots[2], ir_slots[3]));
        let mut out = vec![
            0x37,
            b0,
            b1,
            (accel[0] >> 2) as u8,
            (accel[1] >> 2) as u8,
            (accel[2] >> 2) as u8,
        ];
        out.extend_from_slice(&ir);
        out.extend_from_slice(&ext);
        out
    }

    pub fn data_0x37(
        buttons: Buttons,
        accel: [u16; 3],
        ir_points: &[IrPoint],
        ext: [u8; 6],
    ) -> Vec<u8> {
        let slots = std::array::from_fn(|i| ir_points.get(i).copied());
        data_0x37_slots(buttons, accel, slots, ext)
    }

    pub fn sample_accel_block(zero: [u16; 3], one_g: [u16; 3]) -> [u8; 10] {
        let pack = |v: [u16; 3]| -> [u8; 4] {
            [
                (v[0] >> 2) as u8,
                (v[1] >> 2) as u8,
                (v[2] >> 2) as u8,
                (((v[0] & 3) << 4) | ((v[1] & 3) << 2) | (v[2] & 3)) as u8,
            ]
        };
        let mut block = [0u8; 10];
        block[0..4].copy_from_slice(&pack(zero));
        block[4..8].copy_from_slice(&pack(one_g));
        block[8] = 0x40;
        block[9] = block[..9]
            .iter()
            .fold(0x55u8, |acc, &b| acc.wrapping_add(b));
        block
    }

    pub fn sample_accel_cal(zero: [u16; 3], one_g: [u16; 3]) -> [u8; 20] {
        let block = sample_accel_block(zero, one_g);
        let mut both = [0u8; 20];
        both[0..10].copy_from_slice(&block);
        both[10..20].copy_from_slice(&block);
        both
    }
}

#[cfg(test)]
mod accessory_tests;

#[cfg(test)]
mod tests {
    use super::test_reports::*;
    use super::*;
    use alchemii_wii::remote::{self, ClassicButtons};

    fn run_base_setup<F: Framing>(
        remote: &mut RealRemote<Fake<F>>,
        cal: [u8; 20],
    ) -> (Vec<Vec<u8>>, u64) {
        let mut now = 0u64;
        let mut sent = Vec::new();
        // LEDs + EEPROM read 0x0016 (20 bytes)
        remote.poll(now);
        sent.extend(remote.transport_mut().take_sent());

        // Calibration replies (16 bytes at 0x0016, 4 bytes at 0x0026) -> triggers IR 0x13
        remote
            .transport_mut()
            .push_report(read_reply(0x0016, 0, &cal[..16]));
        remote
            .transport_mut()
            .push_report(read_reply(0x0026, 0, &cal[16..20]));
        remote.poll(now);
        sent.extend(remote.transport_mut().take_sent());

        // 49 ms is too early for IR 0x1A
        remote.poll(now + 49);
        assert!(remote.transport().sent().is_empty());

        // 50 ms -> IR 0x1A
        now += 50;
        remote.poll(now);
        sent.extend(remote.transport_mut().take_sent());

        // 50 ms -> write 0x08 to 0xB00030
        now += 50;
        remote.poll(now);
        sent.extend(remote.transport_mut().take_sent());

        // 4 remaining IR writes, each acked with 0x22 and spaced by 50 ms
        for _ in 0..4 {
            remote.transport_mut().push_report(ack(0x16, 0));
            remote.poll(now + 10);
            assert!(
                remote.transport().sent().is_empty(),
                "must wait at least 50 ms between IR writes"
            );
            now += 50;
            remote.poll(now);
            sent.extend(remote.transport_mut().take_sent());
        }
        // Final ack for second 0xB00030 write -> sends 0x15 status request
        remote.transport_mut().push_report(ack(0x16, 0));
        now += 50;
        remote.poll(now);
        sent.extend(remote.transport_mut().take_sent());
        (sent, now)
    }

    fn setup_sequence_matches_section_3_byte_for_byte_with_rumble_bit<F: Framing>() {
        let mut remote = RealRemote::new(
            0,
            "Nintendo RVL-CNT-01".into(),
            "00:17:AB:00:00:01".into(),
            FakeDevice::<F>::new(),
        );
        // Turn rumble on before setup so every output report must carry bit 0 = 1.
        remote.set_guest_output(0, true);
        let cal = sample_accel_cal([512, 512, 512], [616, 616, 616]);
        let (mut sent, now) = run_base_setup(&mut remote, cal);

        // Status reply: no extension -> probes 0xA600FA
        remote
            .transport_mut()
            .push_report(status(Buttons::default(), 0x10, 180));
        remote.poll(now);
        sent.extend(remote.transport_mut().take_sent());

        // MotionPlus probe fails with error 7 -> sends 0x12 continuous 0x37
        remote
            .transport_mut()
            .push_report(read_reply(0x00FA, 7, &[]));
        remote.poll(now);
        sent.extend(remote.transport_mut().take_sent());
        assert!(remote.is_ready());
        assert_eq!(remote.input().battery, 180);

        let expected: Vec<Vec<u8>> = vec![
            // 1. LED 1 + rumble
            vec![0x11, 0x11],
            // 2. Calibration EEPROM read 20 bytes at 0x0016 + rumble
            vec![0x17, 0x01, 0x00, 0x00, 0x16, 0x00, 0x14],
            // 3. IR enable 0x13 and 0x1A + rumble
            vec![0x13, 0x05],
            vec![0x1A, 0x05],
            // 3. Write 0x08 to 0xB00030
            output::write_register([0xB0, 0x00, 0x30], &[0x08], true).to_vec(),
            // 3. Write sensitivity block 1 to 0xB00000
            output::write_register([0xB0, 0x00, 0x00], &IR_SENSITIVITY_BLOCK_1, true).to_vec(),
            // 3. Write sensitivity block 2 to 0xB0001A
            output::write_register([0xB0, 0x00, 0x1A], &IR_SENSITIVITY_BLOCK_2, true).to_vec(),
            // 3. Write mode 1 (basic) to 0xB00033
            output::write_register([0xB0, 0x00, 0x33], &[0x01], true).to_vec(),
            // 3. Write 0x08 to 0xB00030 again
            output::write_register([0xB0, 0x00, 0x30], &[0x08], true).to_vec(),
            // 4. Status request 0x15
            vec![0x15, 0x01],
            // 5. Probe MotionPlus at 0xA600FA (6 bytes)
            vec![0x17, 0x05, 0xA6, 0x00, 0xFA, 0x00, 0x06],
            // 6. Reporting mode 0x12 continuous 0x37 + rumble
            vec![0x12, 0x05, 0x37],
        ];
        assert_eq!(sent, expected);

        // Verify every output report carries the rumble bit in byte 2 bit 0.
        for packet in &sent {
            assert_eq!(packet[1] & 1, 1, "missing rumble bit on {packet:02x?}");
        }

        // Guest updates LEDs (LED 2 + LED 4 = 0b1010) and turns rumble off.
        remote.set_guest_output(0b1010, false);
        assert_eq!(remote.transport_mut().take_sent(), vec![vec![0x11, 0xA0]]);
        // Guest toggles rumble on again.
        remote.set_guest_output(0b1010, true);
        assert_eq!(remote.transport_mut().take_sent(), vec![vec![0x10, 0x01]]);
    }

    fn calibrated_acceleration_buttons_and_backup_calibration<F: Framing>() {
        let mut remote = RealRemote::new(
            1,
            "Nintendo RVL-CNT-01".into(),
            "00:17:AB:00:00:02".into(),
            FakeDevice::<F>::new(),
        );
        remote.poll(0);
        let sent = remote.transport_mut().take_sent();
        // Slot 1 lights LED 2 (0x20) and reads 20 bytes at 0x0016
        assert_eq!(sent[0], vec![0x11, 0x20]);
        assert_eq!(sent[1], vec![0x17, 0x00, 0x00, 0x00, 0x16, 0x00, 0x14]);

        // Corrupt checksum on first block, valid second block: zero=(500, 510, 520), 1g=(600, 610, 620)
        let mut both = [0u8; 20];
        let mut bad_first = sample_accel_block([400, 400, 400], [500, 500, 500]);
        bad_first[9] ^= 0xFF;
        let good_second = sample_accel_block([500, 510, 520], [600, 610, 620]);
        both[0..10].copy_from_slice(&bad_first);
        both[10..20].copy_from_slice(&good_second);

        remote
            .transport_mut()
            .push_report(read_reply(0x0016, 0, &both[..16]));
        remote
            .transport_mut()
            .push_report(read_reply(0x0026, 0, &both[16..20]));
        remote.poll(0);
        // Should immediately proceed to IR enable 0x13 without any extra EEPROM read.
        assert_eq!(remote.transport_mut().take_sent(), vec![vec![0x13, 0x04]]);
        // Feed 0x37 report with all buttons and accel = (551, 460, 620) -> (+0.51, -0.50, +1.00)
        // Note Y/Z are 9-bit (LSB 0), so 460 and 620 are even.
        let all_buttons = Buttons(0x1F9F);
        remote
            .transport_mut()
            .push_report(data_0x37(all_buttons, [551, 460, 620], &[], [0; 6]));
        remote.poll(10);
        assert_eq!(remote.input().buttons, all_buttons);
        assert!((remote.input().acceleration[0] - 0.51).abs() < 1e-4);
        assert!((remote.input().acceleration[1] + 0.50).abs() < 1e-4);
        assert!((remote.input().acceleration[2] - 1.00).abs() < 1e-4);

        // If neither block's checksum passes, use the first block and log a message.
        let mut both_bad = RealRemote::new(
            0,
            "Nintendo RVL-CNT-01".into(),
            "00:17:AB:00:00:09".into(),
            FakeDevice::<F>::new(),
        );
        both_bad.poll(0);
        let _ = both_bad.transport_mut().take_sent();
        let mut b1 = sample_accel_block([500, 500, 500], [600, 600, 600]);
        let mut b2 = sample_accel_block([450, 450, 450], [550, 550, 550]);
        b1[9] ^= 0xFF;
        b2[9] ^= 0xFF;
        let mut raw20 = [0u8; 20];
        raw20[0..10].copy_from_slice(&b1);
        raw20[10..20].copy_from_slice(&b2);
        both_bad
            .transport_mut()
            .push_report(read_reply(0x0016, 0, &raw20[..16]));
        both_bad
            .transport_mut()
            .push_report(read_reply(0x0026, 0, &raw20[16..20]));
        both_bad.poll(0);
        assert!(
            both_bad
                .drain_logs()
                .iter()
                .any(|l| l.contains("calibration checksum failed for both blocks"))
        );
        both_bad.transport_mut().push_report(data_0x37(
            Buttons::default(),
            [550, 500, 600],
            &[],
            [0; 6],
        ));
        both_bad.poll(10);
        assert!((both_bad.input().acceleration[0] - 0.5).abs() < 1e-4);
        assert!((both_bad.input().acceleration[2] - 1.0).abs() < 1e-4);
    }

    fn ir_pointer_handles_first_two_present_twist_single_point_and_none<F: Framing>() {
        let mut remote = RealRemote::new(
            0,
            "Nintendo RVL-CNT-01".into(),
            "00:17:AB:00:00:01".into(),
            FakeDevice::<F>::new(),
        );
        let cal = sample_accel_cal([512, 512, 512], [616, 616, 616]);
        let (_, now) = run_base_setup(&mut remote, cal);
        remote
            .transport_mut()
            .push_report(status(Buttons::default(), 0x10, 200));
        remote.poll(now);
        remote
            .transport_mut()
            .push_report(read_reply(0x00FA, 7, &[]));
        remote.poll(now);
        let _ = remote.transport_mut().take_sent();

        // Slot 0 absent (1023, 1023), slots 1 & 2 present at (384, 384) and (640, 384),
        // slot 3 stray at (50, 50): takes first two present points (slots 1 & 2).
        // Upright at rest (0, 0, 1) -> midpoint (512, 384) -> pointer (0.5, 0.5).
        remote.transport_mut().push_report(data_0x37_slots(
            Buttons::default(),
            [512, 512, 616],
            [
                None,
                Some(IrPoint {
                    x: 384,
                    y: 384,
                    size: 1,
                }),
                Some(IrPoint {
                    x: 640,
                    y: 384,
                    size: 1,
                }),
                Some(IrPoint {
                    x: 50,
                    y: 50,
                    size: 1,
                }),
            ],
            [0; 6],
        ));
        remote.poll(now + 10);
        let Some(Pointer::Plain(p)) = remote.input().pointer else {
            panic!("expected a plain pointer");
        };
        assert!((p[0] - 0.5).abs() < 1e-3, "p={p:?}");
        assert!((p[1] - 0.5).abs() < 1e-3, "p={p:?}");

        // Single surviving point at (384, 384) keeps last separation (256) -> midpoint stays (512, 384)!
        remote.transport_mut().push_report(data_0x37(
            Buttons::default(),
            [512, 512, 616],
            &[IrPoint {
                x: 384,
                y: 384,
                size: 1,
            }],
            [0; 6],
        ));
        remote.poll(now + 20);
        let Some(Pointer::Plain(p)) = remote.input().pointer else {
            panic!("expected a plain pointer");
        };
        assert!((p[0] - 0.5).abs() < 1e-3, "single point p={p:?}");
        assert!((p[1] - 0.5).abs() < 1e-3, "single point p={p:?}");

        // Twisted 90 degrees clockwise: ax = +1g (616), az = 0 (512).
        // World offset (0, +100) above center appears at camera (+100, 0) = (612, 384),
        // with two LEDs vertically separated at (612, 256) and (612, 512).
        // Unrolled by +90 deg -> midpoint (512, 484) -> pointer (0.5, 484/768).
        remote.transport_mut().push_report(data_0x37(
            Buttons::default(),
            [616, 512, 512],
            &[
                IrPoint {
                    x: 612,
                    y: 256,
                    size: 1,
                },
                IrPoint {
                    x: 612,
                    y: 512,
                    size: 1,
                },
            ],
            [0; 6],
        ));
        remote.poll(now + 30);
        let Some(Pointer::Plain(p)) = remote.input().pointer else {
            panic!("expected a plain pointer");
        };
        assert!((p[0] - 0.5).abs() < 1e-2, "twisted p={p:?}");
        assert!((p[1] - 484.0 / 768.0).abs() < 1e-2, "twisted p={p:?}");

        // Zero points -> None.
        remote.transport_mut().push_report(data_0x37(
            Buttons::default(),
            [512, 512, 616],
            &[],
            [0; 6],
        ));
        remote.poll(now + 40);
        assert_eq!(remote.input().pointer, None);
    }

    fn nunchuk_classic_unsupported_and_hotplug_resetup<F: Framing>() {
        let mut remote = RealRemote::new(
            0,
            "Nintendo RVL-CNT-01".into(),
            "00:17:AB:00:00:01".into(),
            FakeDevice::<F>::new(),
        );
        let cal = sample_accel_cal([512, 512, 512], [616, 616, 616]);
        let (_, mut now) = run_base_setup(&mut remote, cal);

        // Status with extension connected (0x02) -> writes 0x55 to 0xA400F0, 0x00 to 0xA400FB, reads 0xA400FA
        remote
            .transport_mut()
            .push_report(status(Buttons::default(), 0x12, 200));
        remote.poll(now);
        assert_eq!(
            remote.transport_mut().take_sent(),
            vec![output::write_register([0xA4, 0x00, 0xF0], &[0x55], false).to_vec()]
        );
        remote.transport_mut().push_report(ack(0x16, 0));
        remote.poll(now);
        assert_eq!(
            remote.transport_mut().take_sent(),
            vec![output::write_register([0xA4, 0x00, 0xFB], &[0x00], false).to_vec()]
        );
        remote.transport_mut().push_report(ack(0x16, 0));
        remote.poll(now);
        assert_eq!(
            remote.transport_mut().take_sent(),
            vec![output::read_memory(true, [0xA4, 0x00, 0xFA], 6, false).to_vec()]
        );

        // Reply: Nunchuk ID -> reads calibration 0xA40020
        remote
            .transport_mut()
            .push_report(read_reply(0x00FA, 0, &ID_NUNCHUK));
        remote.poll(now);
        assert_eq!(
            remote.transport_mut().take_sent(),
            vec![output::read_memory(true, [0xA4, 0x00, 0x20], 16, false).to_vec()]
        );
        // Reply error on cal -> uses nominal calibration, probes MotionPlus
        remote
            .transport_mut()
            .push_report(read_reply(0x0020, 7, &[]));
        remote.poll(now);
        assert_eq!(
            remote.transport_mut().take_sent(),
            vec![output::read_memory(true, [0xA6, 0x00, 0xFA], 6, false).to_vec()]
        );
        // No MotionPlus -> sends 0x12 0x04 0x37
        remote
            .transport_mut()
            .push_report(read_reply(0x00FA, 7, &[]));
        remote.poll(now);
        assert_eq!(
            remote.transport_mut().take_sent(),
            vec![vec![0x12, 0x04, 0x37]]
        );
        assert_eq!(remote.topology(), (ExtensionKind::Nunchuk, false));

        // Feed Nunchuk data: stick (228, 28) -> (+1, -1), accel (512, 512, 712) -> (0, 0, 1), C+Z pressed (bits 1..0 = 0)
        // b5 = az_lo(0)<<6 | ay_lo(0)<<4 | ax_lo(0)<<2 | 0b00 = 0x00
        remote.transport_mut().push_report(data_0x37(
            Buttons::default(),
            [512, 512, 616],
            &[],
            [228, 28, 128, 128, 178, 0x00],
        ));
        remote.poll(now);
        let ext = remote.input().extension;
        assert!((ext.stick[0] - 1.0).abs() < 1e-4);
        assert!((ext.stick[1] + 1.0).abs() < 1e-4);
        assert!((ext.acceleration[2] - 1.0).abs() < 1e-4);
        assert_eq!(ext.nunchuk_buttons, 0x03);

        // Unplug extension -> status 0x20 with flag 0x00 -> clears Nunchuk, probes MotionPlus, resends 0x12
        now += 20;
        remote
            .transport_mut()
            .push_report(status(Buttons::default(), 0x10, 200));
        remote.poll(now);
        assert_eq!(remote.topology(), (ExtensionKind::None, false));
        assert_eq!(
            remote.take_topology_change(),
            Some((ExtensionKind::None, false))
        );
        let _ = remote.transport_mut().take_sent(); // 0xA600FA probe
        remote
            .transport_mut()
            .push_report(read_reply(0x00FA, 7, &[]));
        remote.poll(now);
        assert_eq!(
            remote.transport_mut().take_sent(),
            vec![vec![0x12, 0x04, 0x37]]
        );

        // Plug Classic Controller Pro -> 0x20 with 0x02 -> init -> ID_CLASSIC_PRO
        now += 20;
        remote
            .transport_mut()
            .push_report(status(Buttons::default(), 0x12, 200));
        remote.poll(now);
        let _ = remote.transport_mut().take_sent();
        remote.transport_mut().push_report(ack(0x16, 0));
        remote.poll(now);
        let _ = remote.transport_mut().take_sent();
        remote.transport_mut().push_report(ack(0x16, 0));
        remote.poll(now);
        let _ = remote.transport_mut().take_sent();
        remote
            .transport_mut()
            .push_report(read_reply(0x00FA, 0, &ID_CLASSIC_PRO));
        remote.poll(now);
        let _ = remote.transport_mut().take_sent(); // cal read
        remote
            .transport_mut()
            .push_report(read_reply(0x0020, 7, &[]));
        remote.poll(now);
        let _ = remote.transport_mut().take_sent(); // MP probe
        remote
            .transport_mut()
            .push_report(read_reply(0x00FA, 7, &[]));
        remote.poll(now);
        assert_eq!(
            remote.transport_mut().take_sent(),
            vec![vec![0x12, 0x04, 0x37]]
        );
        assert_eq!(remote.topology(), (ExtensionKind::Classic, false));

        // Feed Classic format 1 data generated by alchemii_wii::remote::Remote to verify exact round-trip!
        let mut emu = remote::Remote::new();
        emu.plug_extension(ExtensionKind::Classic, false);
        let expected_ext = ExtensionInput {
            left: [0.5, -0.5],
            right: [-0.75, 0.75],
            triggers: [0.5, 1.0],
            classic_buttons: ClassicButtons::A
                | ClassicButtons::B
                | ClassicButtons::ZL
                | ClassicButtons::PLUS
                | ClassicButtons::UP,
            ..Default::default()
        };
        emu.set_input(RemoteInput {
            extension: expected_ext,
            ..Default::default()
        });
        // Initialise plain on emulated remote and switch to 0x37
        let init_f0 = output::write_register([0xA4, 0x00, 0xF0], &[0x55], false);
        emu.output(&init_f0);
        let mode_37 = output::mode_report(true, 0x37, false);
        emu.output(&mode_37);
        // Drain status + ack, then grab 0x37 report
        let mut raw_37 = None;
        for _ in 0..8 {
            if let Some(pkt) = emu.poll()
                && pkt[0] == 0x37
            {
                raw_37 = Some(pkt);
                break;
            }
        }
        let wire = raw_37.unwrap().to_vec();
        remote.transport_mut().push_report(wire);
        remote.poll(now + 10);
        let got = remote.input().extension;
        assert_eq!(got.classic_buttons, expected_ext.classic_buttons);
        assert!((got.left[0] - expected_ext.left[0]).abs() < 0.05);
        assert!((got.left[1] - expected_ext.left[1]).abs() < 0.05);
        assert!((got.right[0] - expected_ext.right[0]).abs() < 0.1);
        assert!((got.right[1] - expected_ext.right[1]).abs() < 0.1);
        assert!((got.triggers[0] - expected_ext.triggers[0]).abs() < 0.05);
        assert!((got.triggers[1] - expected_ext.triggers[1]).abs() < 0.05);

        // Plug unsupported extension -> logged and ignored
        remote
            .transport_mut()
            .push_report(status(Buttons::default(), 0x12, 200));
        remote.poll(now + 20);
        let _ = remote.transport_mut().take_sent();
        remote.transport_mut().push_report(ack(0x16, 0));
        remote.poll(now + 20);
        let _ = remote.transport_mut().take_sent();
        remote.transport_mut().push_report(ack(0x16, 0));
        remote.poll(now + 20);
        let _ = remote.transport_mut().take_sent();
        remote.transport_mut().push_report(read_reply(
            0x00FA,
            0,
            &[0x00, 0x00, 0xA4, 0x20, 0x01, 0x03],
        ));
        remote.poll(now + 20);
        assert_eq!(remote.topology(), (ExtensionKind::None, false));
        let logs = remote.drain_logs();
        assert!(logs.iter().any(|l| l.contains("unsupported extension")));
    }

    #[test]
    fn motion_plus_decodes_signed_wire_samples_without_calibration() {
        // Fixed samples keep this test independent of the emulated encoder.
        for (bytes, expected, connected) in [
            ([0x7F, 0x7F, 0x7F, 0x7F, 0x7E, 0x7E], [0.0_f32; 3], false),
            (
                [0x1E, 0xAA, 0xD5, 0x6B, 0x4D, 0x1E],
                [100.0, -1000.0, 440.0],
                true,
            ),
            (
                [0x29, 0xB7, 0x47, 0xDE, 0x90, 0x6A],
                [-440.0, 441.0, 441.0],
                false,
            ),
        ] {
            let (rates, passthrough) = parse_motion_plus(&bytes);
            assert_eq!(passthrough, connected);
            for (actual, expected) in rates.into_iter().zip(expected) {
                let step = if expected.abs() <= 440.0 {
                    1.0
                } else {
                    2000.0 / 440.0
                };
                assert!((actual - expected).abs() <= step / 13.768);
            }
        }
    }

    fn motion_plus_alone_and_passthrough_round_trip<F: Framing>() {
        // Test MotionPlus alone (0x04)
        let mut remote = RealRemote::new(
            0,
            "Nintendo RVL-CNT-01-TR".into(),
            "00:17:AB:00:00:03".into(),
            FakeDevice::<F>::new(),
        );
        let cal = sample_accel_cal([512, 512, 512], [616, 616, 616]);
        let (_, now) = run_base_setup(&mut remote, cal);

        // No plain extension -> probes 0xA600FA
        remote
            .transport_mut()
            .push_report(status(Buttons::default(), 0x10, 200));
        remote.poll(now);
        assert_eq!(
            remote.transport_mut().take_sent(),
            vec![output::read_memory(true, [0xA6, 0x00, 0xFA], 6, false).to_vec()]
        );
        // Answers MotionPlus inactive ID -> writes 0x55 to 0xA600F0, then 0x04 to 0xA600FE, reads 0xA400FA
        remote.transport_mut().push_report(read_reply(
            0x00FA,
            0,
            &[0x00, 0x00, 0xA6, 0x20, 0x00, 0x05],
        ));
        remote.poll(now);
        assert_eq!(
            remote.transport_mut().take_sent(),
            vec![output::write_register([0xA6, 0x00, 0xF0], &[0x55], false).to_vec()]
        );
        remote.transport_mut().push_report(ack(0x16, 0));
        remote.poll(now);
        assert_eq!(
            remote.transport_mut().take_sent(),
            vec![output::write_register([0xA6, 0x00, 0xFE], &[0x04], false).to_vec()]
        );
        // Unsolicited 0x20 from activation must be ignored without deactivating MotionPlus!
        remote
            .transport_mut()
            .push_report(status(Buttons::default(), 0x12, 200));
        remote.transport_mut().push_report(ack(0x16, 0));
        remote.poll(now);
        assert_eq!(
            remote.transport_mut().take_sent(),
            vec![output::read_memory(true, [0xA4, 0x00, 0xFA], 6, false).to_vec()]
        );
        remote.transport_mut().push_report(read_reply(
            0x00FA,
            0,
            &[0x00, 0x00, 0xA4, 0x20, 0x04, 0x05],
        ));
        remote.poll(now);
        assert_eq!(
            remote.transport_mut().take_sent(),
            vec![vec![0x12, 0x04, 0x37]]
        );
        assert_eq!(remote.topology(), (ExtensionKind::None, true));

        // Encode both slow (120, -250) and fast (900) rates using emulated Remote and verify inverse!
        let mut emu = remote::Remote::new();
        emu.plug_extension(ExtensionKind::Nunchuk, true);
        let expected_ext = ExtensionInput {
            stick: [0.5, -0.5],
            acceleration: [0.25, -0.25, 1.0],
            nunchuk_buttons: 0x02, // C
            rates: [120.0, -250.0, 900.0],
            ..Default::default()
        };
        emu.set_input(RemoteInput {
            extension: expected_ext,
            ..Default::default()
        });
        let w1 = output::write_register([0xA6, 0x00, 0xF0], &[0x55], false);
        let w2 = output::write_register([0xA6, 0x00, 0xFE], &[0x05], false);
        let m37 = output::mode_report(true, 0x37, false);
        emu.output(&w1);
        emu.output(&w2);
        // MotionPlus is disconnected for the first 20 ms of activation (03d §3).
        emu.advance_time(20_000);
        emu.output(&m37);
        let mut packets = Vec::new();
        for _ in 0..10 {
            if let Some(pkt) = emu.poll()
                && pkt[0] == 0x37
            {
                packets.push(pkt);
                if packets.len() == 2 {
                    break;
                }
            }
        }
        assert_eq!(packets.len(), 2);

        // Set up a second RealRemote with Nunchuk + MotionPlus passthrough (mode 0x05)
        let mut pt = RealRemote::new(
            0,
            "Nintendo RVL-CNT-01".into(),
            "00:17:AB:00:00:04".into(),
            FakeDevice::<F>::new(),
        );
        let (_, now) = run_base_setup(&mut pt, cal);
        pt.transport_mut()
            .push_report(status(Buttons::default(), 0x12, 200));
        pt.poll(now);
        let _ = pt.transport_mut().take_sent();
        pt.transport_mut().push_report(ack(0x16, 0));
        pt.poll(now);
        let _ = pt.transport_mut().take_sent();
        pt.transport_mut().push_report(ack(0x16, 0));
        pt.poll(now);
        let _ = pt.transport_mut().take_sent();
        pt.transport_mut()
            .push_report(read_reply(0x00FA, 0, &ID_NUNCHUK));
        pt.poll(now);
        let _ = pt.transport_mut().take_sent();
        pt.transport_mut().push_report(read_reply(0x0020, 7, &[]));
        pt.poll(now);
        let _ = pt.transport_mut().take_sent();
        pt.transport_mut().push_report(read_reply(
            0x00FA,
            0,
            &[0x00, 0x00, 0xA6, 0x20, 0x00, 0x05],
        ));
        pt.poll(now);
        let _ = pt.transport_mut().take_sent();
        pt.transport_mut().push_report(ack(0x16, 0));
        pt.poll(now);
        // Must activate with 0x05 (Nunchuk passthrough)
        assert_eq!(
            pt.transport_mut().take_sent(),
            vec![output::write_register([0xA6, 0x00, 0xFE], &[0x05], false).to_vec()]
        );
        pt.transport_mut().push_report(ack(0x16, 0));
        pt.poll(now);
        let _ = pt.transport_mut().take_sent();
        pt.transport_mut().push_report(read_reply(
            0x00FA,
            0,
            &[0x00, 0x00, 0xA4, 0x20, 0x05, 0x05],
        ));
        pt.poll(now);
        let _ = pt.transport_mut().take_sent();
        assert_eq!(pt.topology(), (ExtensionKind::Nunchuk, true));

        // Feed alternating MotionPlus + Nunchuk passthrough packets!
        for pkt in packets {
            let wire = pkt.to_vec();
            pt.transport_mut().push_report(wire);
        }
        pt.poll(now + 10);
        let got = pt.input().extension;
        assert!((got.rates[0] - 120.0).abs() < 0.2, "rates={:?}", got.rates);
        assert!((got.rates[1] + 250.0).abs() < 0.2, "rates={:?}", got.rates);
        assert!((got.rates[2] - 900.0).abs() < 1.0, "rates={:?}", got.rates);
        assert!((got.stick[0] - 0.5).abs() < 0.02);
        assert!((got.stick[1] + 0.5).abs() < 0.02);
        assert!((got.acceleration[0] - 0.25).abs() < 0.02);
        assert!((got.acceleration[1] + 0.25).abs() < 0.02);
        assert!((got.acceleration[2] - 1.0).abs() < 0.02);
        assert_eq!(got.nunchuk_buttons, 0x02);
    }

    fn classic_passthrough_round_trip<F: Framing>() {
        let mut emu = remote::Remote::new();
        emu.plug_extension(ExtensionKind::Classic, true);
        let expected_ext = ExtensionInput {
            left: [-0.5, 0.75],
            right: [0.5, -0.5],
            triggers: [0.25, 0.75],
            classic_buttons: ClassicButtons::X
                | ClassicButtons::Y
                | ClassicButtons::UP
                | ClassicButtons::LEFT
                | ClassicButtons::HOME,
            rates: [-60.0, 30.0, 500.0],
            ..Default::default()
        };
        emu.set_input(RemoteInput {
            extension: expected_ext,
            ..Default::default()
        });
        emu.output(&output::write_register([0xA6, 0x00, 0xF0], &[0x55], false));
        emu.output(&output::write_register([0xA6, 0x00, 0xFE], &[0x07], false));
        emu.advance_time(20_000);
        emu.output(&output::mode_report(true, 0x37, false));

        let mut packets = Vec::new();
        for _ in 0..10 {
            if let Some(pkt) = emu.poll()
                && pkt[0] == 0x37
            {
                packets.push(pkt);
                if packets.len() == 2 {
                    break;
                }
            }
        }
        assert_eq!(packets.len(), 2);

        let mut remote = RealRemote::new(
            0,
            "Nintendo RVL-CNT-01".into(),
            "00:17:AB:00:00:05".into(),
            FakeDevice::<F>::new(),
        );
        let cal = sample_accel_cal([512, 512, 512], [616, 616, 616]);
        let (_, now) = run_base_setup(&mut remote, cal);
        remote
            .transport_mut()
            .push_report(status(Buttons::default(), 0x12, 200));
        remote.poll(now);
        let _ = remote.transport_mut().take_sent();
        remote.transport_mut().push_report(ack(0x16, 0));
        remote.poll(now);
        let _ = remote.transport_mut().take_sent();
        remote.transport_mut().push_report(ack(0x16, 0));
        remote.poll(now);
        let _ = remote.transport_mut().take_sent();
        remote
            .transport_mut()
            .push_report(read_reply(0x00FA, 0, &ID_CLASSIC));
        remote.poll(now);
        let _ = remote.transport_mut().take_sent();
        remote
            .transport_mut()
            .push_report(read_reply(0x0020, 7, &[]));
        remote.poll(now);
        let _ = remote.transport_mut().take_sent();
        remote.transport_mut().push_report(read_reply(
            0x00FA,
            0,
            &[0x00, 0x00, 0xA6, 0x20, 0x00, 0x05],
        ));
        remote.poll(now);
        let _ = remote.transport_mut().take_sent();
        remote.transport_mut().push_report(ack(0x16, 0));
        remote.poll(now);
        assert_eq!(
            remote.transport_mut().take_sent(),
            vec![output::write_register([0xA6, 0x00, 0xFE], &[0x07], false).to_vec()]
        );
        remote.transport_mut().push_report(ack(0x16, 0));
        remote.poll(now);
        let _ = remote.transport_mut().take_sent();
        remote.transport_mut().push_report(read_reply(
            0x00FA,
            0,
            &[0x00, 0x00, 0xA4, 0x20, 0x07, 0x05],
        ));
        remote.poll(now);
        let _ = remote.transport_mut().take_sent();
        assert_eq!(remote.topology(), (ExtensionKind::Classic, true));

        for pkt in packets {
            let wire = pkt.to_vec();
            remote.transport_mut().push_report(wire);
        }
        remote.poll(now + 10);
        let got = remote.input().extension;
        assert_eq!(got.classic_buttons, expected_ext.classic_buttons);
        assert!((got.rates[0] + 60.0).abs() < 0.2);
        assert!((got.rates[1] - 30.0).abs() < 0.2);
        assert!((got.rates[2] - 500.0).abs() < 1.0);
        assert!((got.left[0] + 0.5).abs() < 0.1);
        assert!((got.left[1] - 0.75).abs() < 0.1);
    }

    fn foreign_reporting_mode_is_set_back_and_topology_is_logged<F: Framing>() {
        let mut remote = RealRemote::new(0, "r".into(), "a".into(), FakeDevice::<F>::new());
        let (_, now) = run_base_setup(&mut remote, sample_accel_cal([512; 3], [616; 3]));
        remote
            .transport_mut()
            .push_report(status(Buttons::default(), 0x10, 180));
        remote.poll(now);
        remote
            .transport_mut()
            .push_report(read_reply(0x00FA, 7, &[]));
        remote.poll(now);
        assert!(remote.is_ready());
        assert_eq!(
            remote.drain_logs(),
            ["real remote 1 ready: extension none, MotionPlus not found"]
        );
        remote.transport_mut().take_sent();

        // A report of the old mode right after the mode was set is only late.
        let buttons = vec![0x30, 0x00, 0x08];
        remote.transport_mut().push_report(buttons.clone());
        remote.poll(now + MODE_RETRY_MS - 1);
        assert!(remote.transport().sent().is_empty());
        // One that keeps coming means something else changed the mode.
        remote.transport_mut().push_report(buttons.clone());
        remote.transport_mut().push_report(buttons);
        remote.poll(now + MODE_RETRY_MS);
        assert_eq!(
            remote.transport_mut().take_sent(),
            vec![output::mode_report(true, 0x37, false).to_vec()]
        );
        assert!(remote.is_ready());
        assert_eq!(remote.input().buttons.0, Buttons::A);
        assert_eq!(remote.data_reports(), 3);
        assert_eq!(remote.drain_logs().len(), 1);
    }

    fn manager_assigns_lowest_free_slot_logs_and_releases_on_disconnect<F: Framing>() {
        let mut mgr = RealRemoteManager::new();
        assert_eq!(
            mgr.attach(
                "Nintendo RVL-CNT-01".into(),
                "00:17:AB:00:00:01".into(),
                FakeDevice::<F>::new()
            ),
            Some(0)
        );
        assert_eq!(
            mgr.attach(
                "Nintendo RVL-CNT-01-TR".into(),
                "00:17:AB:00:00:02".into(),
                FakeDevice::<F>::new()
            ),
            Some(1)
        );
        let logs = mgr.drain_logs();
        assert_eq!(logs.len(), 2);
        assert!(logs[0].contains("real remote 1 connected"));
        assert!(logs[1].contains("real remote 2 connected"));

        // Disconnect slot 0 -> next connect reuses slot 0!
        mgr.remote_mut(0).unwrap().transport_mut().push_disconnect();
        mgr.poll(0);
        assert!(!mgr.is_connected(0));
        assert!(mgr.is_connected(1));
        assert_eq!(mgr.take_disconnected(), vec![0]);
        assert!(mgr.drain_logs().iter().any(|l| l.contains("disconnected")));

        assert_eq!(
            mgr.attach(
                "Nintendo RVL-CNT-01".into(),
                "00:17:AB:00:00:03".into(),
                FakeDevice::<F>::new()
            ),
            Some(0)
        );
    }

    macro_rules! through_every_framing {
        ($($test:ident),* $(,)?) => {
            mod bluetooth {
                $(#[test] fn $test() { super::$test::<crate::framing::Bluetooth>() })*
            }
            mod hidapi {
                $(#[test] fn $test() { super::$test::<crate::framing::Hidapi>() })*
            }
            mod webhid {
                $(#[test] fn $test() { super::$test::<crate::framing::WebHid>() })*
            }
        };
    }

    through_every_framing!(
        setup_sequence_matches_section_3_byte_for_byte_with_rumble_bit,
        calibrated_acceleration_buttons_and_backup_calibration,
        ir_pointer_handles_first_two_present_twist_single_point_and_none,
        nunchuk_classic_unsupported_and_hotplug_resetup,
        motion_plus_alone_and_passthrough_round_trip,
        classic_passthrough_round_trip,
        foreign_reporting_mode_is_set_back_and_topology_is_logged,
        manager_assigns_lowest_free_slot_logs_and_releases_on_disconnect,
    );
}
