//! The value encodings of the machine session (docs/wasm-host-abi.md), shared by the game
//! module's side (`browser::session`) and the native wasm host.

use crate::{Controller, Frame, Switches};
use alchemii_wii::{remote, services::StmAction};
use serde::{Deserialize, Serialize};

/// The interface version `alchemii_abi` returns.
pub const VERSION: u32 = 1;

/// `send` kinds of the machine session.
pub const SEND_ERROR: u32 = 1;
pub const SEND_REPORT: u32 = 4;
pub const SEND_STORAGE: u32 = 5;
pub const SEND_LAUNCH: u32 = 7;
pub const SEND_DESCRIPTION: u32 = 12;
pub const SEND_CARD: u32 = 13;
pub const SEND_DIAGNOSTIC: u32 = 14;
/// A machine state (spec 06e section 7).
pub const SEND_STATE: u32 = 15;

/// The boot ROM, a side file of the machine session.
pub const ROM_FILE: i32 = -4;

/// `alchemii_machine_run` results.
pub const RUN_BUDGET: i32 = 0;
pub const RUN_HALTED: i32 = 1;
pub const RUN_STM: i32 = 2;
pub const RUN_LAUNCH: i32 = 3;
pub const RUN_FATAL: i32 = -1;

/// `alchemii_machine_metric` values.
pub const METRIC_TIME: u32 = 0;
pub const METRIC_TRANSLATED: u32 = 1;
pub const METRIC_FALLBACK: u32 = 2;
pub const METRIC_IDLE: u32 = 3;
/// The title of the last launch stop.
pub const METRIC_LAUNCH: u32 = 4;
/// The last STM stop's action and argument, or a halt's value.
pub const METRIC_STOP_ACTION: u32 = 5;
pub const METRIC_STOP_ARGUMENT: u32 = 6;

/// `alchemii_machine_state` operations (spec 06e section 7).
pub const STATE_SAVE: u32 = 0;
pub const STATE_LOAD: u32 = 1;
pub const STATE_RESUME: u32 = 2;

/// `alchemii_machine_card` operations.
pub const CARD_CHANGED: u32 = 0;
pub const CARD_SEND: u32 = 1;
pub const CARD_SAVED: u32 = 2;

/// `alchemii_machine_graphics` flags.
pub const GRAPHICS_DEPTH: u32 = 1;
pub const GRAPHICS_TRANSFORM: u32 = 2;

/// `alchemii_describe`: what the native host needs before it opens the disc.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Description {
    pub abi: u32,
    pub identifier: String,
    pub number: u8,
    pub revision: u8,
    pub dol_hash: [u8; 32],
    pub profile: String,
    pub pvr: u32,
    pub core_hz: u32,
    pub bus_hz: u32,
    pub cycles_per_instruction: u32,
    pub pal: bool,
    /// Built with fast floats (the Play build).
    pub fast_float: bool,
}

/// `alchemii_machine_boot`'s request.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Boot {
    pub settings: super::MachineSettings,
    pub hardware: crate::HardwareConfig,
    pub launched: bool,
    /// The disc is an extracted folder whose files `open_file` opens by name.
    pub directory: bool,
    /// The disc is a channel WAD.
    pub channel: bool,
    /// Side file −4 holds a boot ROM.
    pub rom: bool,
}

/// `alchemii_machine_report`'s request.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ReportRequest {
    pub transport: std::collections::VecDeque<String>,
    pub fields: u64,
    pub error: Option<String>,
    pub fast: Option<super::FastMode>,
    pub audio_underruns: u64,
}

pub const CONTROLLER_BYTES: usize = 10;

pub fn encode_controller(c: &Controller) -> [u8; CONTROLLER_BYTES] {
    let b = c.buttons.to_le_bytes();
    [
        b[0],
        b[1],
        c.stick[0],
        c.stick[1],
        c.c_stick[0],
        c.c_stick[1],
        c.triggers[0],
        c.triggers[1],
        c.analog_buttons[0],
        c.analog_buttons[1],
    ]
}

pub fn decode_controller(b: &[u8; CONTROLLER_BYTES]) -> Controller {
    Controller {
        buttons: u16::from_le_bytes([b[0], b[1]]),
        stick: [b[2], b[3]],
        c_stick: [b[4], b[5]],
        triggers: [b[6], b[7]],
        analog_buttons: [b[8], b[9]],
    }
}

pub fn extension_code(kind: remote::ExtensionKind) -> u32 {
    match kind {
        remote::ExtensionKind::None => 0,
        remote::ExtensionKind::Nunchuk => 1,
        remote::ExtensionKind::Classic => 2,
    }
}

pub fn extension_kind(code: u32) -> remote::ExtensionKind {
    match code {
        1 => remote::ExtensionKind::Nunchuk,
        2 => remote::ExtensionKind::Classic,
        _ => remote::ExtensionKind::None,
    }
}

pub fn stm_code(action: StmAction) -> u32 {
    match action {
        StmAction::HotReset => 0,
        StmAction::HotResetForPowerDown => 1,
        StmAction::Shutdown => 2,
        StmAction::Idle => 3,
        StmAction::Wake => 4,
    }
}

pub fn stm_action(code: u32) -> StmAction {
    match code {
        0 => StmAction::HotReset,
        1 => StmAction::HotResetForPowerDown,
        3 => StmAction::Idle,
        4 => StmAction::Wake,
        _ => StmAction::Shutdown,
    }
}

pub fn switch_bits(s: Switches) -> u32 {
    u32::from(s.cover_open) | u32::from(s.disc_present) << 1 | u32::from(s.reset_pressed) << 2
}

pub fn switches(bits: u32) -> Switches {
    Switches {
        cover_open: bits & 1 != 0,
        disc_present: bits & 2 != 0,
        reset_pressed: bits & 4 != 0,
    }
}

/// The least gain that has a code, and how far apart the codes are: `code − 1` steps in six bits
/// across and seven down. 0 is no gain.
const GAIN: f32 = 0.7;
const GAIN_STEPS: [f32; 2] = [0.9 / 62., 0.9 / 126.];

/// Bit 0 bar above, bit 1 widescreen, bit 2 origin known, bits 3-8 and 9-15 the gain across and
/// down, bits 16-31 the origin as a signed fraction of 32768.
pub fn picture_bits(view: remote::PictureView) -> u32 {
    let settings = view.settings;
    let origin = view.origin.map_or(0, |y| {
        1 << 2 | u32::from((y * 32768.0).round() as i16 as u16) << 16
    });
    let gain = view.gain.map_or(0, |[x, y]| {
        let code = |gain: f32, step: f32, most: f32| {
            1 + ((gain - GAIN) / step).round().clamp(0., most) as u32
        };
        code(x, GAIN_STEPS[0], 62.) << 3 | code(y, GAIN_STEPS[1], 126.) << 9
    });
    u32::from(settings.bar_above) | u32::from(settings.widescreen) << 1 | gain | origin
}

pub fn picture_view(bits: u32) -> remote::PictureView {
    let codes = [bits >> 3 & 0x3f, bits >> 9 & 0x7f];
    remote::PictureView {
        settings: remote::PictureSettings {
            bar_above: bits & 1 != 0,
            widescreen: bits & 2 != 0,
        },
        origin: (bits & 4 != 0).then(|| f32::from((bits >> 16) as u16 as i16) / 32768.0),
        gain: codes.iter().all(|&code| code != 0).then(|| {
            std::array::from_fn(|axis| GAIN + (codes[axis] - 1) as f32 * GAIN_STEPS[axis])
        }),
    }
}

/// `host_present`'s header: number, time, field cycles, width, height, flags.
pub fn frame_header(frame: &Frame) -> [u64; 6] {
    [
        frame.number,
        frame.time,
        frame.field_cycles,
        frame.width as u64,
        frame.height as u64,
        u64::from(frame.even) | u64::from(frame.interlaced) << 1,
    ]
}

pub fn frame(header: [u64; 6], rgb: Vec<u8>) -> Frame {
    Frame {
        number: header[0],
        time: header[1],
        field_cycles: header[2],
        width: header[3] as usize,
        height: header[4] as usize,
        even: header[5] & 1 != 0,
        interlaced: header[5] & 2 != 0,
        rgb,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_round_trip() {
        let controller = Controller {
            buttons: 0x1234,
            stick: [1, 2],
            c_stick: [3, 4],
            triggers: [5, 6],
            analog_buttons: [7, 8],
        };
        assert_eq!(
            decode_controller(&encode_controller(&controller)),
            controller
        );
        for code in 0..3 {
            assert_eq!(extension_code(extension_kind(code)), code);
        }
        for code in 0..5 {
            assert_eq!(stm_code(stm_action(code)), code);
        }
        let s = Switches {
            cover_open: true,
            disc_present: false,
            reset_pressed: true,
        };
        assert_eq!(switches(switch_bits(s)), s);
        for origin in [None, Some(0.5), Some(-0.25)] {
            let p = remote::PictureView {
                settings: remote::PictureSettings {
                    bar_above: true,
                    widescreen: false,
                },
                origin,
                gain: None,
            };
            assert_eq!(picture_view(picture_bits(p)), p);
            for gain in [[0.7, 1.6], [0.9, 1.2], [0.7564, 1.38]] {
                let read = picture_view(picture_bits(remote::PictureView {
                    gain: Some(gain),
                    ..p
                }));
                assert_eq!(remote::PictureView { gain: None, ..read }, p);
                for (read, sent) in read.gain.unwrap().iter().zip(gain) {
                    assert!((read - sent).abs() < 0.008, "{read} {sent}");
                }
            }
        }
        let f = Frame {
            number: 9,
            time: 10,
            field_cycles: 11,
            width: 640,
            height: 240,
            even: true,
            interlaced: true,
            rgb: vec![1, 2, 3],
        };
        let back = frame(frame_header(&f), f.rgb.clone());
        assert_eq!(frame_header(&back), frame_header(&f));
        let boot: Boot = serde_json::from_slice(
            &serde_json::to_vec(&Boot {
                launched: true,
                ..Boot::default()
            })
            .unwrap(),
        )
        .unwrap();
        assert!(boot.launched);
    }
}
