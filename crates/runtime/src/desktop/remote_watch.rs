//! `alchemii remotes`: prints what connected real Wii Remotes report (spec 03f), to check a
//! remote and its pairing without a game. Holding B turns the remote's motor on.

use super::remotes::{self, RealRemotes};
use alchemii_wii::remote::{Buttons, ExtensionKind, Input, Pointer};
use std::{
    io::Write as _,
    time::{Duration, Instant},
};

/// Time between polls of the remotes.
const POLL: Duration = Duration::from_millis(4);
/// Time between two lines about one remote while its buttons stay the same.
const LINE_MS: u64 = 500;

const NAMES: [(u16, &str); 11] = [
    (Buttons::A, "A"),
    (Buttons::B, "B"),
    (Buttons::ONE, "1"),
    (Buttons::TWO, "2"),
    (Buttons::PLUS, "+"),
    (Buttons::MINUS, "-"),
    (Buttons::HOME, "Home"),
    (Buttons::UP, "Up"),
    (Buttons::DOWN, "Down"),
    (Buttons::LEFT, "Left"),
    (Buttons::RIGHT, "Right"),
];

/// What the last line about one remote said, and when.
#[derive(Clone, Copy)]
struct Shown {
    at_ms: u64,
    reports: u64,
    buttons: u16,
}

#[derive(Default)]
struct Watch {
    shown: [Option<Shown>; 4],
}

impl Watch {
    /// The lines due at `now_ms`: one per remote each [`LINE_MS`], and one at once when a
    /// button changes.
    fn lines(&mut self, now_ms: u64, real: &dyn RealRemotes) -> Vec<String> {
        let (inputs, topology, reports) = (real.inputs(), real.topology(), real.data_reports());
        let mut lines = Vec::new();
        for slot in 0..4 {
            let Some(input) = inputs[slot].filter(|_| reports[slot] > 0) else {
                self.shown[slot] = None;
                continue;
            };
            let first = Shown {
                at_ms: now_ms,
                reports: reports[slot],
                buttons: input.buttons.0,
            };
            let Some(last) = self.shown[slot] else {
                self.shown[slot] = Some(first);
                continue;
            };
            let elapsed = now_ms.saturating_sub(last.at_ms);
            let pressed = input.buttons.0 != last.buttons;
            if elapsed < LINE_MS && !pressed {
                continue;
            }
            let rate = (elapsed >= LINE_MS)
                .then(|| (reports[slot] - last.reports) as f64 * 1000.0 / elapsed as f64);
            lines.push(line(slot, &input, topology[slot].unwrap_or_default(), rate));
            // A button line in between leaves the rate's time span alone.
            self.shown[slot] = Some(if elapsed >= LINE_MS {
                first
            } else {
                Shown {
                    buttons: first.buttons,
                    ..last
                }
            });
        }
        lines
    }
}

fn line(
    slot: usize,
    input: &Input,
    (kind, motion_plus): (ExtensionKind, bool),
    rate: Option<f64>,
) -> String {
    let held: Vec<_> = NAMES
        .iter()
        .filter(|(mask, _)| input.buttons.0 & mask != 0)
        .map(|(_, name)| *name)
        .collect();
    let [x, y, z] = input.acceleration;
    let mut text = format!(
        "remote {}: buttons [{}]  accel {x:+.2} {y:+.2} {z:+.2} g",
        slot + 1,
        held.join(" ")
    );
    text += &match input.pointer {
        Some(Pointer::Plain([x, y])) => format!("  pointer {x:.3} {y:.3}"),
        Some(_) => "  pointer seen".into(),
        None => "  pointer none".into(),
    };
    let extension = &input.extension;
    text += &match kind {
        ExtensionKind::None => "  extension none".into(),
        ExtensionKind::Nunchuk => format!(
            "  Nunchuk stick {:+.2} {:+.2} buttons {:#04x}",
            extension.stick[0], extension.stick[1], extension.nunchuk_buttons
        ),
        ExtensionKind::Classic => format!(
            "  Classic Controller sticks {:+.2} {:+.2} {:+.2} {:+.2} buttons {:#06x}",
            extension.left[0],
            extension.left[1],
            extension.right[0],
            extension.right[1],
            extension.classic_buttons
        ),
    };
    text += &if motion_plus {
        let [yaw, roll, pitch] = extension.rates;
        format!("  MotionPlus yaw {yaw:+.0} roll {roll:+.0} pitch {pitch:+.0} deg/s")
    } else {
        "  MotionPlus not found".into()
    };
    // The remote's battery level byte; 200 is a full battery (03c section 1).
    text += &format!(
        "  battery {}%",
        (u32::from(input.battery) * 100 / 200).min(100)
    );
    if let Some(rate) = rate {
        text += &format!("  {rate:.0} reports/s");
    }
    text
}

/// Prints what every connected real remote reports, for `seconds` or until interrupted.
/// `trace` adds the setup traffic in hexadecimal.
pub fn watch_remotes(seconds: Option<u64>, trace: bool) -> Result<(), String> {
    let mut real = remotes::start()?;
    real.set_trace(trace);
    let mut out = std::io::stdout();
    let mut print = |lines: Vec<String>| -> Result<(), String> {
        for line in lines {
            writeln!(out, "{line}").map_err(|error| error.to_string())?;
        }
        out.flush().map_err(|error| error.to_string())
    };
    print(vec![
        "Waiting for paired Wii Remotes. Hold B to feel the motor. Ctrl+C ends.".into(),
    ])?;
    let started = Instant::now();
    let mut watch = Watch::default();
    while seconds.is_none_or(|seconds| started.elapsed() < Duration::from_secs(seconds)) {
        let now_ms = started.elapsed().as_millis() as u64;
        real.poll(now_ms);
        for (slot, input) in real.inputs().into_iter().enumerate() {
            if let Some(input) = input {
                real.set_guest_output(slot, 0, input.buttons.0 & Buttons::B != 0);
            }
        }
        let mut lines = real.drain_logs();
        lines.extend(watch.lines(now_ms, real.as_ref()));
        if !lines.is_empty() {
            print(lines)?;
        }
        std::thread::sleep(POLL);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alchemii_real_remote::{
        Fake, FakeDevice, IrPoint, RealRemoteManager, framing::Hidapi, test_reports::*,
    };

    struct FakeRemotes(RealRemoteManager<Fake<Hidapi>>);

    impl RealRemotes for FakeRemotes {
        fn poll(&mut self, now_ms: u64) {
            self.0.poll(now_ms);
        }
        fn drain_logs(&mut self) -> Vec<String> {
            self.0.drain_logs()
        }
        fn inputs(&self) -> [Option<Input>; 4] {
            remotes::inputs(&self.0)
        }
        fn topology(&self) -> [Option<(ExtensionKind, bool)>; 4] {
            remotes::topology(&self.0)
        }
        fn data_reports(&self) -> [u64; 4] {
            remotes::data_reports(&self.0)
        }
        fn set_trace(&mut self, trace: bool) {
            self.0.set_trace(trace);
        }
        fn set_guest_output(&mut self, slot: usize, leds: u8, rumble: bool) {
            self.0.set_guest_output(slot, leds, rumble);
        }
        fn set_own_accessories(&mut self, own: [bool; 4]) {
            self.0.set_own_accessories(own);
        }
        fn accessories(&self) -> [Option<alchemii_wii::remote::Accessory>; 4] {
            self.0.accessories()
        }
    }

    /// Answers what the driver sends like a remote with an active-capable MotionPlus and no
    /// other extension.
    fn answer(device: &mut Fake<Hidapi>) {
        for report in device.take_sent() {
            let reply = match report[0] {
                0x15 => status(Buttons::default(), 0x10, 150),
                0x16 => ack(0x16, 0),
                0x17 => match (report[1] & 4 != 0, report[2]) {
                    (false, _) => {
                        let block = sample_accel_cal([512; 3], [616; 3]);
                        device.push_report(read_reply(0x0016, 0, &block[..16]));
                        read_reply(0x0026, 0, &block[16..])
                    }
                    (true, 0xA6) => read_reply(0x00FA, 0, &[0, 0, 0xA6, 0x20, 0, 5]),
                    (true, _) => read_reply(0x00FA, 0, &[0, 0, 0xA4, 0x20, 4, 5]),
                },
                _ => continue,
            };
            device.push_report(reply);
        }
    }

    #[test]
    fn a_remote_with_motion_plus_is_set_up_and_its_readings_are_printed() {
        let mut real = FakeRemotes(RealRemoteManager::new());
        real.set_trace(true);
        real.0
            .attach("remote".into(), "address".into(), FakeDevice::new());
        let mut watch = Watch::default();
        let mut now = 0;
        while !real.0.remote(0).unwrap().is_ready() {
            assert!(now < 5_000, "setup did not finish");
            real.poll(now);
            answer(real.0.remote_mut(0).unwrap().transport_mut());
            assert!(watch.lines(now, &real).is_empty());
            now += 10;
        }
        let logs = real.drain_logs();
        assert!(logs.contains(&"real remote 1 sent 11 10".into()));
        assert!(logs.contains(&"real remote 1 sent 12 04 37".into()));
        assert!(logs.contains(&"real remote 1 got 22 00 00 16 00".into()));
        assert!(logs.contains(&"real remote 1 ready: extension none, MotionPlus found".into()));

        // At rest: 8063 on every axis, slow ranges (03f section 3 item 5).
        let still = [0x7F, 0x7F, 0x7F, 0x7F, 0x7E, 0x7E];
        let points = [
            IrPoint {
                x: 384,
                y: 384,
                size: 1,
            },
            IrPoint {
                x: 640,
                y: 384,
                size: 1,
            },
        ];
        let mut send = |real: &mut FakeRemotes, now: u64, buttons: u16| {
            real.0
                .remote_mut(0)
                .unwrap()
                .transport_mut()
                .push_report(data_0x37(Buttons(buttons), [512, 512, 616], &points, still));
            real.poll(now);
            watch.lines(now, real)
        };
        for at in (0..500).step_by(10) {
            assert!(send(&mut real, now + at, 0).is_empty());
        }
        assert_eq!(
            send(&mut real, now + 500, 0),
            [
                "remote 1: buttons []  accel +0.00 +0.00 +1.00 g  pointer 0.500 0.500  \
              extension none  MotionPlus yaw +0 roll +0 pitch +0 deg/s  battery 75%  \
              100 reports/s"
            ]
        );
        let pressed = send(&mut real, now + 510, Buttons::A | Buttons::HOME);
        assert_eq!(pressed.len(), 1);
        assert!(pressed[0].starts_with("remote 1: buttons [A Home]"));
        assert!(!pressed[0].contains("reports/s"));
    }
}
