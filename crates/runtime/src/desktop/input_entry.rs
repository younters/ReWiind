//! The page's input entries (spec 06 sections 2 and 7.1), as the worker hands them over: the
//! presence byte removed, so every offset here is the spec's offset minus one.
// Native builds compile this module only for its tests.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use crate::Controller;
use alchemii_wii::remote::{self, ExtensionKind};

/// Entry bytes after the presence byte.
pub(super) const BYTES: usize = 52;

/// Remote acceleration range in g (03c facts section 8).
const REMOTE_RANGE: f32 = 3.0;
/// Nunchuk acceleration range in g (spec 06 section 7.1).
const NUNCHUK_RANGE: f32 = 2.0;

pub(super) fn controller(b: &[u8; BYTES]) -> Controller {
    Controller {
        buttons: u16::from_le_bytes([b[0], b[1]]),
        stick: [b[2], b[3]],
        c_stick: [b[4], b[5]],
        triggers: [b[6], b[7]],
        analog_buttons: [b[8], b[9]],
    }
}

/// One Wii Remote entry: what the guest sees, the extension the page asks for, and Reset.
pub(super) struct RemoteEntry {
    pub input: remote::Input,
    pub extension: Option<ExtensionKind>,
    pub reset: bool,
}

fn f32_at(b: &[u8; BYTES], start: usize) -> f32 {
    f32::from_le_bytes(std::array::from_fn(|i| b[start + i]))
}

/// Acceleration at `start` when `present`, clamped per axis; rest otherwise or when not finite.
fn acceleration(b: &[u8; BYTES], start: usize, present: bool, range: f32) -> [f32; 3] {
    let value: [f32; 3] = std::array::from_fn(|axis| f32_at(b, start + 4 * axis));
    if present && value.iter().all(|v| v.is_finite()) {
        value.map(|v| v.clamp(-range, range))
    } else {
        [0.0, 0.0, 1.0]
    }
}

pub(super) fn remote(b: &[u8; BYTES]) -> RemoteEntry {
    let stick = |x| (f32::from(x) - 128.0) / 127.0;
    let left = [b[12], b[13]].map(stick);
    let right = [b[15], b[16]].map(stick);
    let triggers = [b[17], b[18]].map(|x| f32::from(x) / 255.0);
    let mask = u16::from_le_bytes([b[19], b[20]]);
    use remote::ClassicButtons as Button;
    let classic_buttons = [
        Button::A,
        Button::B,
        Button::X,
        Button::Y,
        Button::PLUS,
        Button::LEFT,
        Button::RIGHT,
        Button::DOWN,
        Button::UP,
        Button::ZR,
        Button::RIGHT_CLICK,
        Button::LEFT_CLICK,
        Button::ZL,
        Button::MINUS,
        Button::HOME,
    ]
    .into_iter()
    .enumerate()
    .filter(|(i, _)| (mask | (u16::from(b[21]) << 12)) & (1 << i) != 0)
    .fold(0, |bits, (_, button)| bits | button);
    let flags = b[23];
    let input = remote::Input {
        buttons: remote::Buttons(u16::from_le_bytes([b[0], b[1]])),
        acceleration: acceleration(b, 24, flags & 1 != 0, REMOTE_RANGE),
        pointer: (b[2] != 0)
            .then(|| [f32_at(b, 4), f32_at(b, 8)])
            .and_then(remote::Pointer::picture),
        extension: remote::ExtensionInput {
            stick: left,
            left,
            right,
            triggers,
            nunchuk_buttons: b[14],
            classic_buttons,
            acceleration: acceleration(b, 40, flags & 2 != 0, NUNCHUK_RANGE),
            rates: [
                right[0] * 440.0,
                (triggers[1] - triggers[0]) * 440.0,
                right[1] * 440.0,
            ],
        },
        ..remote::Input::default()
    };
    RemoteEntry {
        input,
        extension: match b[36] {
            1 => Some(ExtensionKind::None),
            2 => Some(ExtensionKind::Nunchuk),
            3 => Some(ExtensionKind::Classic),
            _ => None,
        },
        reset: b[22] != 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alchemii_wii::remote::Remote;

    /// Spec 06 section 7.5 check 1: an entry's accelerations reach the Remote's and the
    /// Nunchuk's report bytes as the 03c and 03d encodings of the clamped values.
    #[test]
    fn entry_acceleration_reaches_remote_and_nunchuk_reports() {
        let mut entry = [0; BYTES];
        let mut put = |offset: usize, values: [f32; 3]| {
            for (axis, value) in values.into_iter().enumerate() {
                let at = offset - 1 + 4 * axis;
                entry[at..at + 4].copy_from_slice(&value.to_le_bytes());
            }
        };
        put(25, [0.5, -4.0, 1.25]);
        put(41, [-1.0, 2.5, 0.75]);
        entry[24 - 1] = 3;
        entry[37 - 1] = 1;
        let parsed = remote(&entry);
        assert_eq!(parsed.input.acceleration, [0.5, -3.0, 1.25]);
        assert_eq!(parsed.input.extension.acceleration, [-1.0, 2.0, 0.75]);
        assert_eq!(parsed.extension, Some(ExtensionKind::None));

        let mut wii = Remote::new();
        wii.plug_extension(ExtensionKind::Nunchuk, false);
        while wii.poll().is_some() {}
        // Plain extension data: 0x55 to 0xF0 (03d section 1).
        let mut write = [0; 22];
        write[..7].copy_from_slice(&[0x16, 4, 0xa4, 0, 0xf0, 1, 0x55]);
        wii.output(&write);
        while wii.poll().is_some() {}
        wii.set_input(parsed.input);
        // Mode 0x35: core buttons, acceleration, 16 extension bytes.
        wii.output(&[0x12, 0, 0x35]);
        let report = wii.poll().expect("data report");
        assert_eq!(report[0], 0x35);
        let remote_10 = [0.5f32, -3.0, 1.25].map(|g| (512.0 + 104.0 * g).round() as u16);
        assert_eq!(report[3..6], remote_10.map(|v| (v >> 2) as u8));
        let nunchuk_10 = [-1.0f32, 2.0, 0.75].map(|g| (512.0 + 200.0 * g).round() as u16);
        assert_eq!(report[8..11], nunchuk_10.map(|v| (v >> 2) as u8));

        // A clear flag or a value that is not finite gives rest.
        entry[24 - 1] = 1;
        entry[29 - 1..29 + 3].copy_from_slice(&f32::NAN.to_le_bytes());
        let rest = remote(&entry);
        assert_eq!(rest.input.acceleration, [0.0, 0.0, 1.0]);
        assert_eq!(rest.input.extension.acceleration, [0.0, 0.0, 1.0]);
    }
}
