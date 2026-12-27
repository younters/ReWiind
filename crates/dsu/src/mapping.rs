//! DSU report mapping to GameCube, Wii Remote (+ Nunchuk / Classic), landscape motion, and
//! gyro/touch picture pointer (spec 06c §4).

use crate::config::{DsuExtension, DsuMotionConfig, DsuPointerConfig, DsuPointerMode, DsuPose};
use crate::protocol::PadReport;
use std::time::{Duration, Instant};

// Wii Remote core button bits (spec 03c).
pub const REMOTE_TWO: u16 = 0x0001;
pub const REMOTE_ONE: u16 = 0x0002;
pub const REMOTE_B: u16 = 0x0004;
pub const REMOTE_A: u16 = 0x0008;
pub const REMOTE_MINUS: u16 = 0x0010;
pub const REMOTE_HOME: u16 = 0x0080;
pub const REMOTE_LEFT: u16 = 0x0100;
pub const REMOTE_RIGHT: u16 = 0x0200;
pub const REMOTE_DOWN: u16 = 0x0400;
pub const REMOTE_UP: u16 = 0x0800;
pub const REMOTE_PLUS: u16 = 0x1000;

// Wii Classic Controller button bits (spec 03d / alchemii-extension).
pub const CLASSIC_UP: u16 = 1 << 0;
pub const CLASSIC_LEFT: u16 = 1 << 1;
pub const CLASSIC_ZR: u16 = 1 << 2;
pub const CLASSIC_X: u16 = 1 << 3;
pub const CLASSIC_A: u16 = 1 << 4;
pub const CLASSIC_Y: u16 = 1 << 5;
pub const CLASSIC_B: u16 = 1 << 6;
pub const CLASSIC_ZL: u16 = 1 << 7;
pub const CLASSIC_RIGHT_CLICK: u16 = 1 << 9;
pub const CLASSIC_PLUS: u16 = 1 << 10;
pub const CLASSIC_MINUS: u16 = 1 << 12;
pub const CLASSIC_LEFT_CLICK: u16 = 1 << 13;
pub const CLASSIC_DOWN: u16 = 1 << 14;
pub const CLASSIC_RIGHT: u16 = 1 << 15;

// Nunchuk button bits (alchemii-extension).
pub const NUNCHUK_Z: u8 = 1 << 0;
pub const NUNCHUK_C: u8 = 1 << 1;

// GameCube Controller button bits (spec 06 §2 / pads.rs).
pub const GC_A: u16 = 1 << 0;
pub const GC_B: u16 = 1 << 1;
pub const GC_X: u16 = 1 << 2;
pub const GC_Y: u16 = 1 << 3;
pub const GC_START: u16 = 1 << 4;
pub const GC_LEFT: u16 = 1 << 5;
pub const GC_RIGHT: u16 = 1 << 6;
pub const GC_DOWN: u16 = 1 << 7;
pub const GC_UP: u16 = 1 << 8;
pub const GC_Z: u16 = 1 << 9;
pub const GC_R: u16 = 1 << 10;
pub const GC_L: u16 = 1 << 11;

const MAX_GYRO_GAP: Duration = Duration::from_millis(100);
const GYRO_X_DEG: f64 = 34.0;
const GYRO_Y_DEG: f64 = 26.0;

/// Maps a DSU stick byte (0..=255, centre 128, right/up positive) to −1..=1 (spec 06c §4).
pub fn stick_axis(raw: u8) -> f32 {
    if raw < 128 {
        (f32::from(raw) - 128.0) / 128.0
    } else {
        (f32::from(raw) - 128.0) / 127.0
    }
}

/// Converts a normalized −1..=1 stick axis back to an unsigned 0..=255 GameCube axis byte.
pub fn axis_to_u8(value: f32) -> u8 {
    let clamped = value.clamp(-1.0, 1.0);
    let scaled = if clamped < 0.0 {
        128.0 + 128.0 * clamped
    } else {
        128.0 + 127.0 * clamped
    };
    scaled.round().clamp(0.0, 255.0) as u8
}

/// Maps wire accelerometer `(X, Y, Z)` in g to Wii Remote `(x, y, z)`: `(s·Z, s·X, s·Y)` held
/// sideways, `(−s·X, s·Z, s·Y)` pointing at the screen, with `other_landscape_side` negating
/// Remote x and y, clamped per axis to ±3 g (spec 06c §4).
pub fn map_acceleration(wire_accel: [f32; 3], config: DsuMotionConfig) -> [f32; 3] {
    let s = if config.calibration_sign < 0 {
        -1.0
    } else {
        1.0
    };
    let [x, y, z] = wire_accel;
    let turned = if config.other_landscape_side { -s } else { s };
    let mapped = match config.pose {
        Some(DsuPose::Pointing) => [-turned * x, turned * z, s * y],
        Some(DsuPose::Sideways) | None => [turned * z, turned * x, s * y],
    };
    mapped.map(|axis| axis.clamp(-3.0, 3.0))
}

// A sender reading -1 g flat counts turning right as positive yaw (spec 06c §4).
fn remote_yaw(yaw: f32, motion: DsuMotionConfig) -> f32 {
    if motion.calibration_sign < 0 {
        -yaw
    } else {
        yaw
    }
}

/// Instantaneous MotionPlus yaw, roll and pitch in degrees per second (spec 06c §4).
/// Only the sender's yaw sign is shared with pointer aiming.
fn motion_plus_rates([pitch, yaw, roll]: [f32; 3], motion: DsuMotionConfig) -> [f32; 3] {
    if !motion.enabled {
        return [0.0; 3];
    }
    let (roll, pitch) = match motion.pose {
        Some(DsuPose::Pointing) => (roll, pitch),
        Some(DsuPose::Sideways) | None => (pitch, -roll),
    };
    let yaw = remote_yaw(yaw, motion);
    if motion.other_landscape_side {
        [yaw, -roll, -pitch]
    } else {
        [yaw, roll, pitch]
    }
}

/// Chooses the flat-pose calibration sign `s` (`+1` or `-1`) so a steady flat, buttons-up
/// pose with dominant wire Y near 1 g produces positive Remote z (spec 06c §4).
pub fn calibrate_motion_sign(report: &PadReport) -> Result<i8, &'static str> {
    if !report.is_live() {
        return Err("The controller is not connected.");
    }
    let [x, y, z] = report.accel;
    let norm = (x * x + y * y + z * z).sqrt();
    if !(0.75..=1.25).contains(&norm) {
        return Err("Keep it still, then try again.");
    }
    let abs_y = y.abs();
    if abs_y <= x.abs() || abs_y <= z.abs() || abs_y < 0.7 * norm {
        return Err("Lay it flat with its buttons up, then try again.");
    }
    let gyro_mag = (report.gyro[0] * report.gyro[0]
        + report.gyro[1] * report.gyro[1]
        + report.gyro[2] * report.gyro[2])
        .sqrt();
    if gyro_mag > 15.0 {
        return Err("Keep it still, then try again.");
    }
    Ok(if y >= 0.0 { 1 } else { -1 })
}

/// GameCube controller state decoded from a DSU pad report (spec 06c §4).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MappedGameCube {
    pub buttons: u16,
    pub main_stick: [f32; 2],
    pub c_stick: [f32; 2],
    pub triggers: [u8; 2],
    pub analog_buttons: [u8; 2],
}

/// Maps a DSU pad report to GameCube controller controls (spec 06c §4).
pub fn map_gamecube(report: &PadReport) -> MappedGameCube {
    let b1 = report.buttons1;
    let b2 = report.buttons2;
    let mut buttons = 0u16;
    if b2 & 0x20 != 0 {
        buttons |= GC_A;
    }
    if b2 & 0x40 != 0 {
        buttons |= GC_B;
    }
    if b2 & 0x10 != 0 {
        buttons |= GC_X;
    }
    if b2 & 0x80 != 0 {
        buttons |= GC_Y;
    }
    if b1 & 0x08 != 0 {
        buttons |= GC_START;
    }
    if b1 & 0x80 != 0 {
        buttons |= GC_LEFT;
    }
    if b1 & 0x20 != 0 {
        buttons |= GC_RIGHT;
    }
    if b1 & 0x40 != 0 {
        buttons |= GC_DOWN;
    }
    if b1 & 0x10 != 0 {
        buttons |= GC_UP;
    }
    if b2 & 0x08 != 0 {
        buttons |= GC_Z;
    }
    if b2 & 0x02 != 0 {
        buttons |= GC_R;
    }
    if b2 & 0x01 != 0 {
        buttons |= GC_L;
    }
    MappedGameCube {
        buttons,
        main_stick: report.left_stick.map(stick_axis),
        c_stick: report.right_stick.map(stick_axis),
        triggers: [report.analog_l2(), report.analog_r2()],
        analog_buttons: [report.analog_a(), report.analog_b()],
    }
}

/// Wii Remote (+ extension) state decoded from a DSU pad report (spec 06c §4).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MappedRemote {
    pub buttons: u16,
    /// `Some` when DSU motion is enabled; `None` when motion switch is off.
    pub acceleration: Option<[f32; 3]>,
    /// MotionPlus yaw, roll and pitch in degrees per second, zero with motion off.
    pub rates: [f32; 3],
    pub nunchuk_stick: [f32; 2],
    pub nunchuk_buttons: u8,
    pub classic_left: [f32; 2],
    pub classic_right: [f32; 2],
    pub classic_triggers: [f32; 2],
    pub classic_buttons: u16,
}

/// Maps a DSU pad report to Wii Remote and selected extension inputs (spec 06c §4).
pub fn map_remote(
    report: &PadReport,
    extension: DsuExtension,
    motion: DsuMotionConfig,
) -> MappedRemote {
    let mut b1 = report.buttons1;
    let b2 = report.buttons2;
    if motion.pose == Some(DsuPose::Sideways) && extension != DsuExtension::Classic {
        // The Remote is turned a quarter to the left, so its D-pad is too (spec 06b's table):
        // up presses its right, left its up, down its left and right its down.
        let on = |bit: u8, to: u8| if b1 & bit != 0 { to } else { 0 };
        b1 = b1 & 0x0F | on(0x10, 0x20) | on(0x80, 0x10) | on(0x40, 0x80) | on(0x20, 0x40);
    }
    let mut remote_buttons = 0u16;
    let mut nunchuk_buttons = 0u8;
    let mut classic_buttons = 0u16;

    // Home stays on the Remote for every extension choice.
    if report.home {
        remote_buttons |= REMOTE_HOME;
    }

    match extension {
        DsuExtension::None | DsuExtension::Nunchuk => {
            if b2 & 0x20 != 0 {
                remote_buttons |= REMOTE_A;
            }
            if b2 & 0x40 != 0 {
                remote_buttons |= REMOTE_B;
            }
            if b2 & 0x10 != 0 {
                remote_buttons |= REMOTE_TWO;
            }
            if b2 & 0x80 != 0 {
                remote_buttons |= REMOTE_ONE;
            }
            if b1 & 0x80 != 0 {
                remote_buttons |= REMOTE_LEFT;
            }
            if b1 & 0x40 != 0 {
                remote_buttons |= REMOTE_DOWN;
            }
            if b1 & 0x20 != 0 {
                remote_buttons |= REMOTE_RIGHT;
            }
            if b1 & 0x10 != 0 {
                remote_buttons |= REMOTE_UP;
            }
            if b1 & 0x08 != 0 {
                remote_buttons |= REMOTE_PLUS;
            }
            if b1 & 0x01 != 0 {
                remote_buttons |= REMOTE_MINUS;
            }
            if extension == DsuExtension::Nunchuk {
                if b2 & 0x04 != 0 {
                    nunchuk_buttons |= NUNCHUK_C;
                }
                if b2 & 0x01 != 0 {
                    nunchuk_buttons |= NUNCHUK_Z;
                }
            }
        }
        DsuExtension::Classic => {
            if b2 & 0x20 != 0 {
                classic_buttons |= CLASSIC_A;
            }
            if b2 & 0x40 != 0 {
                classic_buttons |= CLASSIC_B;
            }
            if b2 & 0x10 != 0 {
                classic_buttons |= CLASSIC_X;
            }
            if b2 & 0x80 != 0 {
                classic_buttons |= CLASSIC_Y;
            }
            if b1 & 0x80 != 0 {
                classic_buttons |= CLASSIC_LEFT;
            }
            if b1 & 0x40 != 0 {
                classic_buttons |= CLASSIC_DOWN;
            }
            if b1 & 0x20 != 0 {
                classic_buttons |= CLASSIC_RIGHT;
            }
            if b1 & 0x10 != 0 {
                classic_buttons |= CLASSIC_UP;
            }
            if b1 & 0x08 != 0 {
                classic_buttons |= CLASSIC_PLUS;
            }
            if b1 & 0x01 != 0 {
                classic_buttons |= CLASSIC_MINUS;
            }
            if b2 & 0x08 != 0 {
                classic_buttons |= CLASSIC_ZR;
            }
            if b2 & 0x04 != 0 {
                classic_buttons |= CLASSIC_ZL;
            }
            if b2 & 0x01 != 0 {
                classic_buttons |= CLASSIC_LEFT_CLICK;
            }
            if b2 & 0x02 != 0 {
                classic_buttons |= CLASSIC_RIGHT_CLICK;
            }
        }
    }

    let left = report.left_stick.map(stick_axis);
    let right = report.right_stick.map(stick_axis);
    MappedRemote {
        buttons: remote_buttons,
        acceleration: motion
            .enabled
            .then(|| map_acceleration(report.accel, motion)),
        rates: motion_plus_rates(report.gyro, motion),
        nunchuk_stick: if extension == DsuExtension::Nunchuk {
            left
        } else {
            [0.0, 0.0]
        },
        nunchuk_buttons,
        classic_left: if extension == DsuExtension::Classic {
            left
        } else {
            [0.0, 0.0]
        },
        classic_right: if extension == DsuExtension::Classic {
            right
        } else {
            [0.0, 0.0]
        },
        classic_triggers: if extension == DsuExtension::Classic {
            [
                f32::from(report.analog_l2()) / 255.0,
                f32::from(report.analog_r2()) / 255.0,
            ]
        } else {
            [0.0, 0.0]
        },
        classic_buttons,
    }
}

/// Whether the player holds the button that centres the pointer: a press of the right stick or
/// the touch pad, or R1, which only a Classic Controller uses.
pub fn recenter_held(report: &PadReport, extension: DsuExtension) -> bool {
    report.buttons1 & 0x04 != 0
        || report.touch_click
        || extension != DsuExtension::Classic && report.buttons2 & 0x08 != 0
}

/// How far the far edge points up, in degrees, while gravity alone moves the accelerometer.
fn elevation(accel: [f32; 3], motion: DsuMotionConfig) -> Option<f64> {
    let pointing = DsuMotionConfig {
        pose: Some(DsuPose::Pointing),
        ..motion
    };
    let [x, y, z] = map_acceleration(accel, pointing).map(f64::from);
    let norm = (x * x + y * y + z * z).sqrt();
    (0.8..=1.2)
        .contains(&norm)
        .then(|| (-y).atan2(x.hypot(z)).to_degrees())
}

/// The angle between two accelerometer readings, in degrees.
fn turned(a: [f32; 3], b: [f32; 3]) -> f64 {
    let dot = |a: [f32; 3], b: [f32; 3]| -> f64 {
        a.iter()
            .zip(b)
            .map(|(&a, b)| f64::from(a) * f64::from(b))
            .sum()
    };
    let size = (dot(a, a) * dot(b, b)).sqrt();
    if size > 0. {
        (dot(a, b) / size).clamp(-1., 1.).acos().to_degrees()
    } else {
        0.
    }
}

/// Per-slot gyro integration and touch tracking state for DSU picture pointer (spec 06c §4).
#[derive(Clone, Debug, Default)]
pub struct PointerState {
    yaw_angle: f64,
    /// Up and down: the gyro's quick movements, kept true by gravity where it is known.
    pitch_angle: f64,
    /// The pitch that aims at the middle of the picture.
    level: f64,
    /// The centre was taken from a phone in the hand, or asked for.
    centred: bool,
    /// Seconds the phone has moved like one held in the hand and aimed.
    aimed: f64,
    /// Seconds it has lain perfectly still, and its accelerometer reading there.
    still: f64,
    put_down: Option<[f32; 3]>,
    last_generation: Option<u64>,
    last_received: Option<Instant>,
    active_touch_id: Option<u8>,
}

/// Slower than this (degrees per second) the phone lies on something: no hand is so still.
const STILL_RATE: f64 = 0.5;
const PUT_DOWN_AFTER: f64 = 3.0;
/// Tilted this far from where it lay (degrees), it was picked up.
const PICKED_UP: f64 = 15.0;
/// It aims when it turns slower than this for this long, not pointing at floor or ceiling.
const AIM_RATE: f64 = 30.0;
const AIM_AFTER: f64 = 0.3;
const AIM_ELEVATION: f64 = 45.0;
/// How fast gravity corrects the gyro's pitch, in seconds.
const GRAVITY_TIME: f64 = 0.5;
/// The same until the centre is taken, so the swing up to the picture leaves nothing in it.
const SETTLE_TIME: f64 = 0.1;
/// The pointer goes this far past a side, in picture widths; turning further moves the centre
/// along, so turning back brings the pointer back at once.
const PAST_SIDE: f64 = 0.15;

impl PointerState {
    /// Makes the present aim the picture's centre without disturbing calibration.
    pub fn recenter(&mut self) {
        self.yaw_angle = 0.0;
        self.level = self.pitch_angle;
        self.centred = true;
    }

    /// Clears all gyro integration and touch tracking (pause, disconnect, or source change).
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Takes the centre when the phone is first aimed, and again after it was put down and
    /// picked up; never while it lies on a table.
    fn find_centre(&mut self, report: &PadReport, dt: f64) {
        let rate = report
            .gyro
            .iter()
            .map(|&rate| f64::from(rate).powi(2))
            .sum::<f64>()
            .sqrt();
        if rate < STILL_RATE {
            self.still += dt;
            self.aimed = 0.;
            if self.still >= PUT_DOWN_AFTER {
                self.put_down = Some(report.accel);
            }
            return;
        }
        self.still = 0.;
        if let Some(lay) = self.put_down {
            if turned(lay, report.accel) < PICKED_UP {
                return;
            }
            self.put_down = None;
            self.centred = false;
        }
        if self.centred {
            return;
        }
        if rate < AIM_RATE && self.pitch_angle.abs() < AIM_ELEVATION {
            self.aimed += dt;
        } else {
            self.aimed = 0.;
        }
        if self.aimed >= AIM_AFTER {
            self.aimed = 0.;
            self.recenter();
        }
    }

    /// Evaluates the picture pointer for one live sampled report.
    ///
    /// Returns `None` when `config.mode == Off`, or when Gyro/Touch yields no in-picture point.
    /// Callers check `config.mode != DsuPointerMode::Off` to determine pointer ownership.
    pub fn sample(
        &mut self,
        report: &PadReport,
        generation: u64,
        received_at: Instant,
        config: DsuPointerConfig,
        motion: DsuMotionConfig,
    ) -> Option<[f32; 2]> {
        let sens = f64::from(config.sensitivity.clamp(0.5, 2.0));
        match config.mode {
            DsuPointerMode::Off => {
                self.clear();
                None
            }
            DsuPointerMode::Gyro => {
                self.active_touch_id = None;
                if self.last_generation != Some(generation) {
                    let dt = self.last_received.map_or(0., |previous| {
                        let elapsed = received_at.saturating_duration_since(previous);
                        if elapsed > MAX_GYRO_GAP {
                            0.
                        } else {
                            elapsed.as_secs_f64()
                        }
                    });
                    // Wire gyro is [pitch, yaw, roll] in degrees per second. Roll does not move pointer.
                    let rate = |value: f32, invert: bool| {
                        let rate = f64::from(value);
                        if invert { -rate } else { rate }
                    };
                    let widest = (0.5 + PAST_SIDE) * GYRO_X_DEG / sens;
                    let yaw = rate(remote_yaw(report.gyro[1], motion), config.invert_x);
                    self.yaw_angle = (self.yaw_angle + yaw * dt).clamp(-widest, widest);
                    self.pitch_angle += rate(report.gyro[0], config.invert_y) * dt;
                    let up = elevation(report.accel, motion);
                    if self.last_generation.is_none() {
                        self.pitch_angle = up.unwrap_or(0.);
                        self.level = self.pitch_angle;
                    } else if let Some(up) = up {
                        let time = if self.centred {
                            GRAVITY_TIME
                        } else {
                            SETTLE_TIME
                        };
                        self.pitch_angle += (up - self.pitch_angle) * dt / (time + dt);
                    }
                    self.find_centre(report, dt);
                    self.last_generation = Some(generation);
                    self.last_received = Some(received_at);
                }
                let x = 0.5 - sens * self.yaw_angle / GYRO_X_DEG;
                let y = 0.5 - sens * (self.pitch_angle - self.level) / GYRO_Y_DEG;
                in_picture(x, y)
            }
            DsuPointerMode::Touch => {
                self.yaw_angle = 0.0;
                self.pitch_angle = 0.0;
                self.last_generation = Some(generation);
                self.last_received = Some(received_at);
                let contact = match self.active_touch_id {
                    Some(id) => match report.touches.iter().find(|t| t.active && t.id == id) {
                        Some(contact) => *contact,
                        None => {
                            self.active_touch_id = None;
                            return None;
                        }
                    },
                    None => {
                        let contact = report.touches.iter().find(|t| t.active)?;
                        self.active_touch_id = Some(contact.id);
                        *contact
                    }
                };
                let bounds = config.touch_bounds.filter(|b| b.is_valid())?;
                let mut nx = f64::from(i32::from(contact.x) - i32::from(bounds.min_x))
                    / f64::from(bounds.max_x - bounds.min_x);
                let mut ny = f64::from(i32::from(contact.y) - i32::from(bounds.min_y))
                    / f64::from(bounds.max_y - bounds.min_y);
                if config.invert_x {
                    nx = 1.0 - nx;
                }
                if config.invert_y {
                    ny = 1.0 - ny;
                }
                let x = 0.5 + (nx - 0.5) * sens;
                let y = 0.5 + (ny - 0.5) * sens;
                in_picture(x, y)
            }
        }
    }
}

fn in_picture(x: f64, y: f64) -> Option<[f32; 2]> {
    if x.is_finite() && y.is_finite() && (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) {
        Some([x as f32, y as f32])
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TouchBounds;
    use crate::protocol::{Battery, PAD_BODY_BYTES, SlotMetadata, TouchPoint};

    fn base_report() -> PadReport {
        PadReport {
            meta: SlotMetadata {
                slot: 0,
                state: 2,
                model: 2,
                transport: 2,
                mac: [0; 6],
                battery: Battery::Full,
            },
            connected: true,
            packet_counter: 1,
            buttons1: 0,
            buttons2: 0,
            home: false,
            touch_click: false,
            left_stick: [128, 128],
            right_stick: [128, 128],
            analog: [0; 12],
            touches: [TouchPoint::default(); 2],
            motion_timestamp_us: 0,
            accel: [0.0, 1.0, 0.0],
            gyro: [0.0, 0.0, 0.0],
            raw_body: [0; PAD_BODY_BYTES],
        }
    }

    #[test]
    fn stick_endpoints_and_centre_match_spec() {
        assert_eq!(stick_axis(0), -1.0);
        assert_eq!(stick_axis(128), 0.0);
        assert_eq!(stick_axis(255), 1.0);
        assert!((stick_axis(64) - -0.5).abs() < 1e-6);
        assert_eq!(axis_to_u8(-1.0), 0);
        assert_eq!(axis_to_u8(0.0), 128);
        assert_eq!(axis_to_u8(1.0), 255);
    }

    #[test]
    fn gamecube_mapping_covers_bits_sticks_triggers_clicks_and_analog_ab() {
        let mut r = base_report();
        // Left, Down, Right, Up, Options, R3, L3, Share
        r.buttons1 = 0x80 | 0x40 | 0x20 | 0x10 | 0x08;
        // Y, B, A, X, R1, L1, R2, L2
        r.buttons2 = 0x80 | 0x40 | 0x20 | 0x10 | 0x08 | 0x02 | 0x01;
        r.left_stick = [0, 255];
        r.right_stick = [255, 0];
        r.analog[5] = 200; // analog B
        r.analog[6] = 180; // analog A
        r.analog[10] = 150; // R2 travel
        r.analog[11] = 100; // L2 travel
        let gc = map_gamecube(&r);
        assert_eq!(
            gc.buttons,
            GC_A | GC_B
                | GC_X
                | GC_Y
                | GC_START
                | GC_LEFT
                | GC_RIGHT
                | GC_DOWN
                | GC_UP
                | GC_Z
                | GC_R
                | GC_L
        );
        assert_eq!(gc.main_stick, [-1.0, 1.0]);
        assert_eq!(gc.c_stick, [1.0, -1.0]);
        assert_eq!(gc.triggers, [100, 150]);
        assert_eq!(gc.analog_buttons, [180, 200]);

        // Independent click vs travel: travel without click bit sets trigger byte but not click bit.
        r.buttons2 = 0;
        let gc2 = map_gamecube(&r);
        assert_eq!(gc2.buttons & (GC_L | GC_R), 0);
        assert_eq!(gc2.triggers, [100, 150]);
    }

    #[test]
    fn remote_and_extensions_mapping_matches_spec_table() {
        let mut r = base_report();
        r.buttons1 = 0x80 | 0x08 | 0x01; // Left, Options, Share
        r.buttons2 = 0x80 | 0x40 | 0x20 | 0x10 | 0x08 | 0x04 | 0x02 | 0x01; // Y,B,A,X,R1,L1,R2,L2
        r.home = true;
        r.left_stick = [0, 255];
        r.right_stick = [255, 0];
        r.analog[10] = 255; // R2
        r.analog[11] = 128; // L2

        // Plain Remote: A/B/2/1, D-pad, Plus/Minus/Home.
        let plain = map_remote(&r, DsuExtension::None, DsuMotionConfig::default());
        assert_eq!(
            plain.buttons,
            REMOTE_A
                | REMOTE_B
                | REMOTE_TWO
                | REMOTE_ONE
                | REMOTE_LEFT
                | REMOTE_PLUS
                | REMOTE_MINUS
                | REMOTE_HOME
        );
        assert_eq!(plain.nunchuk_buttons, 0);
        assert_eq!(plain.classic_buttons, 0);

        // Nunchuk: adds left stick, C from L1, Z from L2.
        let nun = map_remote(&r, DsuExtension::Nunchuk, DsuMotionConfig::default());
        assert_eq!(nun.buttons, plain.buttons);
        assert_eq!(nun.nunchuk_stick, [-1.0, 1.0]);
        assert_eq!(nun.nunchuk_buttons, NUNCHUK_C | NUNCHUK_Z);

        // Classic: takes A/B/X/Y, D-pad, Plus/Minus, both sticks, ZR/ZL, L/R travel & click; Home stays on Remote.
        let classic = map_remote(&r, DsuExtension::Classic, DsuMotionConfig::default());
        assert_eq!(classic.buttons, REMOTE_HOME);
        assert_eq!(
            classic.classic_buttons,
            CLASSIC_A
                | CLASSIC_B
                | CLASSIC_X
                | CLASSIC_Y
                | CLASSIC_LEFT
                | CLASSIC_PLUS
                | CLASSIC_MINUS
                | CLASSIC_ZR
                | CLASSIC_ZL
                | CLASSIC_LEFT_CLICK
                | CLASSIC_RIGHT_CLICK
        );
        assert_eq!(classic.classic_left, [-1.0, 1.0]);
        assert_eq!(classic.classic_right, [1.0, -1.0]);
        assert!((classic.classic_triggers[0] - 128.0 / 255.0).abs() < 1e-6);
        assert_eq!(classic.classic_triggers[1], 1.0);

        // Motion off keeps digital inputs and returns None acceleration.
        let no_motion = map_remote(
            &r,
            DsuExtension::None,
            DsuMotionConfig {
                enabled: false,
                ..Default::default()
            },
        );
        assert_eq!(no_motion.buttons, plain.buttons);
        assert!(no_motion.acceleration.is_none());
    }

    #[test]
    fn landscape_motion_calibration_and_clamping() {
        let mut r = base_report();
        r.accel = [0.0, 1.0, 0.0];
        assert_eq!(calibrate_motion_sign(&r).unwrap(), 1);
        assert_eq!(
            map_acceleration(r.accel, DsuMotionConfig::default()),
            [0.0, 0.0, 1.0]
        );

        // Inverted flat Y calibrates to -1 and yields (0, 0, 1).
        r.accel = [0.0, -1.0, 0.0];
        assert_eq!(calibrate_motion_sign(&r).unwrap(), -1);
        assert_eq!(
            map_acceleration(
                r.accel,
                DsuMotionConfig {
                    enabled: true,
                    calibration_sign: -1,
                    ..Default::default()
                }
            ),
            [0.0, 0.0, 1.0]
        );

        // Tilted or unsteady calibration is rejected.
        r.accel = [1.0, 0.0, 0.0];
        assert!(calibrate_motion_sign(&r).is_err());
        r.accel = [0.0, 2.5, 0.0];
        assert!(calibrate_motion_sign(&r).is_err());
        r.accel = [0.0, 1.0, 0.0];
        r.gyro = [50.0, 0.0, 0.0];
        assert!(calibrate_motion_sign(&r).is_err());

        // Tilted reading, other landscape side, and ±3 g clamping.
        let tilted = [0.5, 0.25, 4.0];
        assert_eq!(
            map_acceleration(tilted, DsuMotionConfig::default()),
            [3.0, 0.5, 0.25]
        );
        assert_eq!(
            map_acceleration(
                tilted,
                DsuMotionConfig {
                    enabled: true,
                    calibration_sign: 1,
                    other_landscape_side: true,
                    ..Default::default()
                }
            ),
            [-3.0, -0.5, 0.25]
        );
    }

    /// Flat, tilted right (right side down) and tilted forward (far edge down), for a sender
    /// whose flat Y is +1 and for the iPhone app, whose readings are all negated.
    #[test]
    fn motion_plus_uses_all_three_rates_in_the_remotes_pose() {
        let mut report = base_report();
        report.gyro = [21.0, 32.0, -45.0];
        for (pose, roll, pitch) in [
            (Some(DsuPose::Pointing), -45.0, 21.0),
            (Some(DsuPose::Sideways), 21.0, 45.0),
            (None, 21.0, 45.0),
        ] {
            for sign in [-1, 1] {
                let mut motion = DsuMotionConfig {
                    calibration_sign: sign,
                    pose,
                    ..Default::default()
                };
                let yaw = f32::from(sign) * 32.0;
                let rates = |motion| map_remote(&report, DsuExtension::None, motion).rates;
                assert_eq!(rates(motion), [yaw, roll, pitch]);
                motion.other_landscape_side = true;
                assert_eq!(rates(motion), [yaw, -roll, -pitch]);
                motion.enabled = false;
                assert_eq!(rates(motion), [0.0; 3]);
            }
        }
    }

    #[test]
    fn both_poses_map_flat_right_and_forward_tilts() {
        // At rest the reading points up. Tilted right, up leans to the pad's left (−X);
        // tilted forward, up leans toward the player (+Z).
        let (flat, right, forward) = ([0., 1., 0.], [-0.6, 0.8, 0.], [0., 0.8, 0.6]);
        for (pose, want) in [
            // Remote axes: x left, y toward the player's end, z out of the buttons.
            (
                DsuPose::Pointing,
                [[0., 0., 1.], [0.6, 0., 0.8], [0., 0.6, 0.8]],
            ),
            // Sideways the Remote's front points left: right tilt raises the front (−y),
            // forward tilt lowers its right side (+x is up).
            (
                DsuPose::Sideways,
                [[0., 0., 1.], [0., -0.6, 0.8], [0.6, 0., 0.8]],
            ),
        ] {
            for sign in [1i8, -1] {
                let config = DsuMotionConfig {
                    calibration_sign: sign,
                    pose: Some(pose),
                    ..Default::default()
                };
                for (reading, want) in [flat, right, forward].into_iter().zip(want) {
                    let wire = reading.map(|v: f32| v * f32::from(sign));
                    let got = map_acceleration(wire, config);
                    assert!(
                        got.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-6),
                        "{pose:?} {sign} {reading:?}: {got:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_d_pad_turns_with_the_sideways_pose_only() {
        let mut r = base_report();
        r.buttons1 = 0x10 | 0x08; // Up and Options
        for (pose, want) in [
            (None, REMOTE_UP),
            (Some(DsuPose::Pointing), REMOTE_UP),
            (Some(DsuPose::Sideways), REMOTE_RIGHT),
        ] {
            let motion = DsuMotionConfig {
                pose,
                ..Default::default()
            };
            let mapped = map_remote(&r, DsuExtension::None, motion);
            assert_eq!(mapped.buttons, want | REMOTE_PLUS, "{pose:?}");
        }
        for (wire, want) in [(0x80, REMOTE_UP), (0x40, REMOTE_LEFT), (0x20, REMOTE_DOWN)] {
            r.buttons1 = wire;
            let motion = DsuMotionConfig {
                pose: Some(DsuPose::Sideways),
                ..Default::default()
            };
            assert_eq!(map_remote(&r, DsuExtension::Nunchuk, motion).buttons, want);
        }
    }

    #[test]
    fn gyro_pointer_signs_gap_roll_recenter_and_invert() {
        let mut ptr = PointerState::default();
        let cfg = DsuPointerConfig {
            mode: DsuPointerMode::Gyro,
            sensitivity: 1.0,
            invert_x: false,
            invert_y: false,
            touch_bounds: None,
        };
        let t0 = Instant::now();
        let mut r = base_report();
        r.accel = [0.; 3]; // the gyro alone
        // First sample starts at picture centre with dt = 0.
        r.gyro = [26.0, 34.0, 500.0]; // pitch=+26, yaw=+34, roll=+500
        assert_eq!(
            ptr.sample(&r, 1, t0, cfg, DsuMotionConfig::default()),
            Some([0.5, 0.5])
        );
        // Re-sampling the same generation does not integrate again.
        assert_eq!(
            ptr.sample(&r, 1, t0, cfg, DsuMotionConfig::default()),
            Some([0.5, 0.5])
        );

        // After 100 ms: yaw_angle = +3.4° -> x = 0.5 - 0.1 = 0.4 (left);
        // pitch_angle = +2.6° -> y = 0.5 - 0.1 = 0.4 (up). Roll ignored.
        let p = ptr
            .sample(
                &r,
                2,
                t0 + Duration::from_millis(100),
                cfg,
                DsuMotionConfig::default(),
            )
            .unwrap();
        assert!((p[0] - 0.4).abs() < 1e-4, "x={}", p[0]);
        assert!((p[1] - 0.4).abs() < 1e-4, "y={}", p[1]);

        // Gap > 100 ms uses dt = 0 (no jump).
        let p_gap = ptr
            .sample(
                &r,
                3,
                t0 + Duration::from_millis(300),
                cfg,
                DsuMotionConfig::default(),
            )
            .unwrap();
        assert!((p_gap[0] - 0.4).abs() < 1e-4);
        assert!((p_gap[1] - 0.4).abs() < 1e-4);

        // Recenter returns to centre.
        ptr.recenter();
        assert_eq!(
            ptr.sample(
                &r,
                3,
                t0 + Duration::from_millis(300),
                cfg,
                DsuMotionConfig::default()
            ),
            Some([0.5, 0.5])
        );

        // Invert axes flips directions.
        let inv = DsuPointerConfig {
            invert_x: true,
            invert_y: true,
            ..cfg
        };
        ptr.clear();
        assert_eq!(
            ptr.sample(&r, 4, t0, inv, DsuMotionConfig::default()),
            Some([0.5, 0.5])
        );
        let p_inv = ptr
            .sample(
                &r,
                5,
                t0 + Duration::from_millis(100),
                inv,
                DsuMotionConfig::default(),
            )
            .unwrap();
        assert!((p_inv[0] - 0.6).abs() < 1e-4);
        assert!((p_inv[1] - 0.6).abs() < 1e-4);

        // Roll alone never moves pointer.
        ptr.clear();
        r.gyro = [0.0, 0.0, 900.0];
        assert_eq!(
            ptr.sample(&r, 6, t0, cfg, DsuMotionConfig::default()),
            Some([0.5, 0.5])
        );
        assert_eq!(
            ptr.sample(
                &r,
                7,
                t0 + Duration::from_millis(50),
                cfg,
                DsuMotionConfig::default()
            ),
            Some([0.5, 0.5])
        );

        // Out-of-picture coordinates yield None.
        ptr.clear();
        r.gyro = [0.0, 340.0, 0.0];
        let _ = ptr.sample(&r, 8, t0, cfg, DsuMotionConfig::default());
        assert_eq!(
            ptr.sample(
                &r,
                9,
                t0 + Duration::from_millis(100),
                cfg,
                DsuMotionConfig::default()
            ),
            None
        );
    }

    #[test]
    fn touch_pointer_tracks_one_id_until_release_and_applies_bounds_and_sensitivity() {
        let mut ptr = PointerState::default();
        let t0 = Instant::now();
        let mut r = base_report();
        let uncalibrated = DsuPointerConfig {
            mode: DsuPointerMode::Touch,
            sensitivity: 1.0,
            invert_x: false,
            invert_y: false,
            touch_bounds: None,
        };
        r.touches[0] = TouchPoint {
            active: true,
            id: 7,
            x: 100,
            y: 100,
        };
        assert_eq!(
            ptr.sample(&r, 1, t0, uncalibrated, DsuMotionConfig::default()),
            None
        );

        let cfg = DsuPointerConfig {
            touch_bounds: Some(TouchBounds::from_corners([100, 200], [300, 600]).unwrap()),
            ..uncalibrated
        };
        ptr.clear();
        // Acquire ID 7 at (150, 300) -> nx = 0.25, ny = 0.25.
        r.touches[0] = TouchPoint {
            active: true,
            id: 7,
            x: 150,
            y: 300,
        };
        r.touches[1] = TouchPoint {
            active: true,
            id: 8,
            x: 250,
            y: 500,
        };
        assert_eq!(
            ptr.sample(&r, 2, t0, cfg, DsuMotionConfig::default()),
            Some([0.25, 0.25])
        );

        // Even if ID 7 moves into slot 1, tracking follows ID 7.
        r.touches[0] = TouchPoint {
            active: true,
            id: 8,
            x: 250,
            y: 500,
        };
        r.touches[1] = TouchPoint {
            active: true,
            id: 7,
            x: 200,
            y: 400,
        };
        assert_eq!(
            ptr.sample(&r, 3, t0, cfg, DsuMotionConfig::default()),
            Some([0.5, 0.5])
        );

        // Sensitivity 2.0 about centre: nx=0.25 -> 0.5 + (0.25 - 0.5)*2 = 0.0.
        r.touches[1].x = 150;
        r.touches[1].y = 300;
        let sens2 = DsuPointerConfig {
            sensitivity: 2.0,
            ..cfg
        };
        assert_eq!(
            ptr.sample(&r, 4, t0, sens2, DsuMotionConfig::default()),
            Some([0.0, 0.0])
        );

        // Release of tracked ID yields None.
        r.touches[1].active = false;
        assert_eq!(ptr.sample(&r, 5, t0, cfg, DsuMotionConfig::default()), None);
    }

    const PHONE: DsuMotionConfig = DsuMotionConfig {
        enabled: true,
        calibration_sign: -1,
        other_landscape_side: false,
        pose: Some(DsuPose::Pointing),
    };

    /// Feeds a pointer from the owner's kind of phone (flat is -1 g on wire Y) at 50 reports
    /// a second.
    struct Hand {
        pointer: PointerState,
        at: Instant,
        generation: u64,
    }

    impl Hand {
        fn new() -> Self {
            Hand {
                pointer: PointerState::default(),
                at: Instant::now(),
                generation: 0,
            }
        }

        /// Holds the far edge `up` degrees high for `seconds` while the gyro reads `gyro`.
        fn hold(&mut self, up: f32, gyro: [f32; 3], seconds: f32) -> Option<[f32; 2]> {
            let mut report = base_report();
            let (sin, cos) = up.to_radians().sin_cos();
            // Reading up: the far edge is -Z, and this sender negates every axis.
            report.accel = [0., -cos, sin];
            report.gyro = gyro;
            let config = DsuPointerConfig {
                mode: DsuPointerMode::Gyro,
                ..Default::default()
            };
            let mut point = None;
            for _ in 0..(seconds * 50.) as usize {
                self.generation += 1;
                self.at += Duration::from_millis(20);
                point = self
                    .pointer
                    .sample(&report, self.generation, self.at, config, PHONE);
            }
            point
        }
    }

    const TREMOR: [f32; 3] = [0., 0., 3.];

    fn near(point: Option<[f32; 2]>, want: [f32; 2]) {
        let point = point.expect("a point in the picture");
        assert!(
            point.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.02),
            "{point:?}, not {want:?}"
        );
    }

    #[test]
    fn turning_a_phone_right_moves_the_pointer_right() {
        let mut hand = Hand::new();
        hand.hold(20., [2., 0., 0.], 1.);
        // Its yaw is positive to the right, as measured against gravity (spec 06c §4).
        let [x, _] = hand.hold(20., [0., 8.5, 0.], 1.).unwrap();
        assert!((x - 0.75).abs() < 0.02, "{x}");
        let [x, _] = hand.hold(20., [0., -8.5, 0.], 2.).unwrap();
        assert!((x - 0.25).abs() < 0.02, "{x}");
    }

    #[test]
    fn gravity_keeps_up_and_down_true_while_the_gyro_drifts() {
        let mut hand = Hand::new();
        near(hand.hold(10., TREMOR, 1.), [0.5, 0.5]);
        // 13 degrees higher is half a picture up; here half of that, with no gyro at all.
        near(hand.hold(16.5, TREMOR, 4.), [0.5, 0.25]);
        // A gyro that wrongly reads 1 degree per second for a minute.
        near(hand.hold(10., [1., 0., 3.], 60.), [0.5, 0.5]);
    }

    #[test]
    fn the_centre_waits_for_a_phone_in_the_hand_and_returns_after_a_rest() {
        let mut hand = Hand::new();
        // On the table, then swung up quickly to 20 degrees and turned aside on the way.
        hand.hold(0., [0.; 3], 5.);
        hand.hold(20., [100., 40., 0.], 0.2);
        near(hand.hold(20., TREMOR, 3.), [0.5, 0.5]);
        // Aiming aside stays aside; the centre isn't taken again.
        hand.hold(20., [0., 17., 0.], 0.5);
        near(hand.hold(20., TREMOR, 5.), [0.75, 0.5]);
        // Put down and picked up, it is.
        hand.hold(0., [0.; 3], 5.);
        hand.hold(20., [100., 0., 0.], 0.2);
        near(hand.hold(20., TREMOR, 3.), [0.5, 0.5]);
    }

    #[test]
    fn turning_far_past_a_side_comes_straight_back_and_the_button_centres() {
        let mut hand = Hand::new();
        hand.hold(0., TREMOR, 1.);
        // A turn of 90 degrees, then back by a fifth of the picture's width and 5 more degrees.
        assert_eq!(hand.hold(0., [0., -90., 0.], 1.), None);
        assert!(hand.hold(0., [0., 24., 0.], 0.5).is_some());
        hand.pointer.recenter();
        near(hand.hold(0., TREMOR, 0.1), [0.5, 0.5]);

        let mut report = base_report();
        assert!(!recenter_held(&report, DsuExtension::Nunchuk));
        report.buttons2 = 0x08; // R1
        assert!(recenter_held(&report, DsuExtension::Nunchuk));
        assert!(!recenter_held(&report, DsuExtension::Classic));
        report.buttons1 = 0x04; // R3
        assert!(recenter_held(&report, DsuExtension::Classic));
    }

    /// A phone app prints A on the bottom button and B on the right one, and X left, Y top.
    #[test]
    fn a_phones_letters_reach_the_same_letters() {
        let motion = DsuMotionConfig::default();
        for (bottom_right_left_top, gamecube, remote) in [
            (0x40, GC_A, REMOTE_A),
            (0x20, GC_B, REMOTE_B),
            (0x80, GC_X, REMOTE_TWO),
            (0x10, GC_Y, REMOTE_ONE),
        ] {
            let mut report = base_report();
            report.buttons2 = bottom_right_left_top | 0x08;
            report.analog[5] = 200; // the bottom button's pressure
            let phone = report.a_at_bottom();
            let mapped = map_gamecube(&phone);
            assert_eq!(mapped.buttons, gamecube | GC_Z);
            assert_eq!(mapped.analog_buttons, [200, 0]);
            let mapped = map_remote(&phone, DsuExtension::Nunchuk, motion);
            assert_eq!(mapped.buttons, remote);
        }
    }

    /// What the owner's iPhone app sends for each button of the Wii Remote it shows.
    #[test]
    fn a_phone_that_shows_a_remote_plays_the_buttons_it_shows() {
        for (buttons1, buttons2, home, remote) in [
            (0, 0x40, false, REMOTE_A),
            (0, 0x80, false, REMOTE_B),
            (0, 0, true, REMOTE_HOME),
            (0x01, 0, false, REMOTE_MINUS),
            (0x08, 0, false, REMOTE_PLUS),
            (0, 0x10, false, REMOTE_ONE),
            (0, 0x20, false, REMOTE_TWO),
        ] {
            let report = PadReport {
                buttons1,
                buttons2,
                home,
                ..base_report()
            };
            for extension in [DsuExtension::None, DsuExtension::Nunchuk] {
                let mapped = map_remote(
                    &report.as_wii_remote(),
                    extension,
                    DsuMotionConfig::default(),
                );
                assert_eq!(mapped.buttons, remote);
            }
        }
    }
}
