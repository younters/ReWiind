//! The mouse as Wii Remote 1, shared by every shell (docs/rune-gui-rust.md, "Pointer"): the
//! winit window and the Rune shell feed it raw window events, and the Rune web shell will too.
//! It owns the cursor-to-picture mapping (spec 03c §1), the release gate on the mouse buttons,
//! the press that calibration samples, and mouse swing motion (spec 06 §7.2).

use super::pointer_calibration::ButtonGate;
use alchemii_wii::remote;

/// Standard gravity, m/s².
const G0: f64 = 9.80665;
/// The follower's natural frequency, s⁻¹ (critically damped).
const OMEGA: f64 = 25.0;
/// The arm a swung Remote moves on, metres.
const ARM_METRES: f64 = 0.6;
const STEP_MS: f64 = 1.0;
/// A longer gap between writes snaps the follower to its target.
const GAP_MS: f64 = 100.0;
/// Accelerometer ranges in g (spec 06 §7.1).
pub(super) const REMOTE_RANGE: f32 = 3.0;
pub(super) const NUNCHUK_RANGE: f32 = 2.0;
const REST: [f32; 3] = [0.0, 0.0, 1.0];

/// Where `cursor` (window pixels) falls in the picture drawn at `bounds` (`[x, y, width,
/// height]` in the same pixels), as fractions 0–1 of the picture; `None` off the picture.
pub(super) fn picture_point(cursor: [f64; 2], [x, y, width, height]: [f32; 4]) -> Option<[f64; 2]> {
    let point = [
        (cursor[0] - f64::from(x)) / f64::from(width),
        (cursor[1] - f64::from(y)) / f64::from(height),
    ];
    point
        .iter()
        .all(|value| (0.0..=1.0).contains(value))
        .then_some(point)
}

/// A critically damped follower of a target in metres (x right, y up), stepped every 1 ms
/// (spec 06 §7.2).
#[derive(Clone, Copy, Debug)]
pub(super) struct Follower {
    time: f64,
    position: [f64; 2],
    velocity: [f64; 2],
    acceleration: [f64; 2],
}

impl Follower {
    pub fn new(now_ms: f64) -> Self {
        Self {
            time: now_ms,
            position: [0.0; 2],
            velocity: [0.0; 2],
            acceleration: [0.0; 2],
        }
    }

    /// Takes the target sampled at this write and steps up to `now_ms` toward it.
    pub fn advance(&mut self, now_ms: f64, target: [f64; 2]) {
        if now_ms - self.time > GAP_MS {
            *self = Self::new(now_ms);
            self.position = target;
        }
        while self.time + STEP_MS <= now_ms {
            for (axis, goal) in target.iter().enumerate() {
                let a = OMEGA * OMEGA * (goal - self.position[axis])
                    - 2.0 * OMEGA * self.velocity[axis];
                self.acceleration[axis] = a;
                self.velocity[axis] += a * STEP_MS / 1000.0;
                self.position[axis] += self.velocity[axis] * STEP_MS / 1000.0;
            }
            self.time += STEP_MS;
        }
    }

    /// The swing's added acceleration in g, in the Remote's frame.
    pub fn added(&self) -> [f32; 3] {
        let [ax, ay] = self.acceleration;
        let [ux, uy] = self.velocity;
        [
            (-ax / G0) as f32,
            ((ux * ux + uy * uy) / (ARM_METRES * G0)) as f32,
            (ay / G0) as f32,
        ]
    }
}

/// The swing keys held this sample (spec 06 §7.2: `swing` moves the Remote, `swing_nunchuk`
/// the Nunchuk, the latter only while one is plugged).
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Swing {
    pub remote: bool,
    pub nunchuk: bool,
    /// Swing strength, 0.5–2 (default 1).
    pub strength: f64,
}

/// One sample of the mouse Remote.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Sample {
    /// The pointer in picture fractions, before calibration.
    pub pointer: Option<[f32; 2]>,
    /// A and B from the mouse buttons, after the gate.
    pub buttons: u16,
    /// Swing acceleration to add to the Remote, in g (`None` without a swing).
    pub remote_swing: Option<[f32; 3]>,
    /// Swing acceleration to add to the Nunchuk at rest, in g.
    pub nunchuk_swing: Option<[f32; 3]>,
}

/// The mouse's state, fed from raw window events.
#[derive(Default)]
pub(super) struct MouseRemote {
    /// The cursor over the window, in window pixels.
    cursor: Option<[f64; 2]>,
    /// The last mouse position anywhere in the window (kept when it leaves), for swings.
    mouse: Option<[f64; 2]>,
    focused: bool,
    buttons: u16,
    pressed: bool,
    primary_press: Option<[f64; 2]>,
    gate: ButtonGate,
    /// Where each swing key went down: Remote, Nunchuk.
    origins: [Option<Option<[f64; 2]>>; 2],
    followers: [Option<Follower>; 2],
    /// The pointer when the first swing key went down (possibly off the picture).
    frozen: Option<Option<[f32; 2]>>,
}

impl MouseRemote {
    pub fn moved(&mut self, cursor: [f64; 2]) {
        self.cursor = Some(cursor);
        self.mouse = Some(cursor);
    }

    pub fn left(&mut self) {
        self.cursor = None;
    }

    pub fn focus(&mut self, focused: bool) {
        if !focused {
            self.buttons = 0;
        }
        self.focused = focused;
    }

    /// A mouse button (`remote::Buttons::A` or `B`) went down or up.
    pub fn button(&mut self, bit: u16, down: bool) {
        if down {
            self.pressed = true;
            if bit == remote::Buttons::A && self.buttons & bit == 0 {
                self.primary_press = self.cursor.filter(|_| self.focused);
            }
            self.buttons |= bit;
        } else {
            self.buttons &= !bit;
        }
    }

    /// Replaces the held buttons with a shell's snapshot (`remote::Buttons` bits); new bits count
    /// as a press. A shell that counts its own primary presses reports them with `primary_press`.
    #[cfg(feature = "window-shell")]
    pub fn set_buttons(&mut self, buttons: u16) {
        if buttons & !self.buttons != 0 {
            self.pressed = true;
        }
        self.buttons = buttons;
    }

    /// A primary press the shell counted, at `at` (window pixels).
    #[cfg(feature = "window-shell")]
    pub fn primary_press(&mut self, at: Option<[f64; 2]>) {
        self.pressed = true;
        self.primary_press = at.filter(|_| self.focused);
    }

    /// The pointer for `bounds` (the picture in window pixels), while focused.
    pub fn pointer(&self, bounds: [f32; 4]) -> Option<[f32; 2]> {
        let cursor = self.cursor.filter(|_| self.focused)?;
        picture_point(cursor, bounds).map(|point| point.map(|axis| axis as f32))
    }

    /// Whether any button went down since the last call.
    pub fn take_pressed(&mut self) -> bool {
        std::mem::take(&mut self.pressed)
    }

    /// The last primary press in picture fractions, for calibration sampling.
    pub fn take_primary_press(&mut self, bounds: [f32; 4]) -> Option<[f64; 2]> {
        self.primary_press
            .take()
            .and_then(|position| picture_point(position, bounds))
    }

    /// One sample at `now_ms` (any monotonic clock in milliseconds). `blocked` holds every
    /// button until released (a calibration screen is open). While a swing key is held the
    /// pointer stays where it was when the key went down and the buttons keep acting as A and B
    /// (spec 06 §7.2).
    pub fn sample(&mut self, bounds: [f32; 4], swing: Swing, blocked: bool, now_ms: f64) -> Sample {
        let held = [swing.remote, swing.nunchuk];
        let scale = swing.strength / f64::from(bounds[3]).max(1.0);
        let mut targets = [None; 2];
        for part in 0..2 {
            if !held[part] {
                self.origins[part] = None;
                continue;
            }
            let origin = *self.origins[part].get_or_insert(self.mouse);
            // Metres: right and up positive.
            targets[part] = Some(match (origin, self.mouse) {
                (Some(origin), Some(mouse)) => [
                    (mouse[0] - origin[0]) * scale,
                    (origin[1] - mouse[1]) * scale,
                ],
                _ => [0.0; 2],
            });
        }
        for (slot, target) in self.followers.iter_mut().zip(targets) {
            let previous = slot.take();
            *slot = target.map(|target| {
                let mut follower = previous.unwrap_or_else(|| Follower::new(now_ms));
                follower.advance(now_ms, target);
                follower
            });
        }
        let swinging = held.iter().any(|&held| held);
        if !swinging {
            self.frozen = None;
        }
        let live = self.pointer(bounds);
        let pointer = if swinging {
            *self.frozen.get_or_insert(live)
        } else {
            live
        };
        let buttons = self.gate.allow(self.buttons, blocked);
        Sample {
            pointer,
            buttons: if pointer.is_some() || swinging {
                buttons
            } else {
                0
            },
            remote_swing: self.followers[0].map(|follower| follower.added()),
            nunchuk_swing: self.followers[1].map(|follower| follower.added()),
        }
    }
}

/// Adds a swing to an acceleration and applies the accelerometer's range; no swing leaves it
/// as it was.
pub(super) fn with_swing(acceleration: [f32; 3], swing: Option<[f32; 3]>, range: f32) -> [f32; 3] {
    swing.map_or(acceleration, |swing| {
        std::array::from_fn(|axis| (acceleration[axis] + swing[axis]).clamp(-range, range))
    })
}

/// The Nunchuk's acceleration with a swing: rest plus the swing, clamped.
pub(super) fn nunchuk_with_swing(acceleration: [f32; 3], swing: Option<[f32; 3]>) -> [f32; 3] {
    swing.map_or(acceleration, |swing| {
        with_swing(REST, Some(swing), NUNCHUK_RANGE)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOUNDS: [f32; 4] = [80.0, 0.0, 640.0, 480.0];

    fn focused() -> MouseRemote {
        let mut mouse = MouseRemote::default();
        mouse.focus(true);
        mouse
    }

    #[test]
    fn the_cursor_maps_to_the_picture_like_the_window() {
        // The values the winit window's `picture_point` gave for these positions.
        assert_eq!(picture_point([80.0, 0.0], BOUNDS), Some([0.0, 0.0]));
        assert_eq!(picture_point([400.0, 240.0], BOUNDS), Some([0.5, 0.5]));
        assert_eq!(picture_point([720.0, 480.0], BOUNDS), Some([1.0, 1.0]));
        assert_eq!(picture_point([79.0, 240.0], BOUNDS), None);
        assert_eq!(picture_point([400.0, 481.0], BOUNDS), None);
        let mut mouse = focused();
        mouse.moved([240.0, 120.0]);
        assert_eq!(mouse.pointer(BOUNDS), Some([0.25, 0.25]));
        mouse.focus(false);
        assert_eq!(mouse.pointer(BOUNDS), None, "no pointer without focus");
        mouse.focus(true);
        mouse.left();
        assert_eq!(mouse.pointer(BOUNDS), None);
    }

    #[test]
    fn buttons_need_the_pointer_and_pass_the_gate() {
        let mut mouse = focused();
        mouse.moved([400.0, 240.0]);
        mouse.button(remote::Buttons::A, true);
        assert!(mouse.take_pressed());
        assert_eq!(mouse.take_primary_press(BOUNDS), Some([0.5, 0.5]));
        let sample = mouse.sample(BOUNDS, Swing::default(), false, 0.0);
        assert_eq!(sample.buttons, remote::Buttons::A);
        assert_eq!(sample.pointer, Some([0.5, 0.5]));
        // A calibration screen opens: held buttons stay held back until released.
        assert_eq!(mouse.sample(BOUNDS, Swing::default(), true, 1.0).buttons, 0);
        assert_eq!(
            mouse.sample(BOUNDS, Swing::default(), false, 2.0).buttons,
            0
        );
        mouse.button(remote::Buttons::A, false);
        mouse.sample(BOUNDS, Swing::default(), false, 3.0);
        mouse.button(remote::Buttons::B, true);
        assert_eq!(
            mouse.sample(BOUNDS, Swing::default(), false, 4.0).buttons,
            remote::Buttons::B
        );
        // Off the picture the buttons do nothing.
        mouse.moved([10.0, 10.0]);
        assert_eq!(
            mouse.sample(BOUNDS, Swing::default(), false, 5.0).buttons,
            0
        );
    }

    #[test]
    fn a_swing_freezes_the_pointer_and_keeps_the_buttons() {
        let mut mouse = focused();
        mouse.moved([400.0, 240.0]);
        let swing = Swing {
            remote: true,
            nunchuk: false,
            strength: 1.0,
        };
        let first = mouse.sample(BOUNDS, swing, false, 0.0);
        assert_eq!(first.pointer, Some([0.5, 0.5]));
        mouse.moved([10.0, 10.0]);
        mouse.button(remote::Buttons::B, true);
        let during = mouse.sample(BOUNDS, swing, false, 16.0);
        assert_eq!(during.pointer, Some([0.5, 0.5]), "the pointer stays put");
        assert_eq!(
            during.buttons,
            remote::Buttons::B,
            "B still holds during a swing"
        );
        assert!(during.remote_swing.is_some());
        assert_eq!(during.nunchuk_swing, None);
        let after = mouse.sample(BOUNDS, Swing::default(), false, 32.0);
        assert_eq!(
            after.pointer, None,
            "the live pointer is off the picture again"
        );
        assert_eq!(after.remote_swing, None, "the swing term ends with the key");
    }

    /// Spec 06 §7.2's expected scale, also checked for the page in `motion.mjs`.
    #[test]
    fn a_flick_swings_and_a_slow_move_does_not() {
        let peak = |duration_ms: f64| {
            let mut mouse = focused();
            mouse.moved([400.0, 240.0]);
            let swing = Swing {
                remote: true,
                nunchuk: false,
                strength: 1.0,
            };
            mouse.sample(BOUNDS, swing, false, 0.0);
            let mut peak = [0.0f32; 3];
            let mut time = 0.0;
            while time < duration_ms + 400.0 {
                time += 4.0;
                // A move right of 0.25 picture heights, spread evenly over `duration_ms`.
                let done = (time / duration_ms).min(1.0);
                mouse.moved([400.0 + 120.0 * done, 240.0]);
                let added = mouse
                    .sample(BOUNDS, swing, false, time)
                    .remote_swing
                    .unwrap();
                let total = with_swing(REST, Some(added), REMOTE_RANGE);
                for axis in 0..3 {
                    peak[axis] = peak[axis].max((total[axis] - REST[axis]).abs());
                }
            }
            peak
        };
        // Above 3 g on x, clamped; about 0.75 g on y.
        let flick = peak(60.0);
        assert!(
            flick[0] >= 2.99,
            "a 60 ms flick reaches the clamp on x: {flick:?}"
        );
        assert!(
            (0.5..1.0).contains(&flick[1]),
            "about 0.75 g toward the hand: {flick:?}"
        );
        let slow = peak(400.0);
        assert!(
            slow.iter().all(|&g| g < 0.7),
            "a 400 ms move stays gentle: {slow:?}"
        );
    }

    #[test]
    fn the_nunchuk_swings_from_rest() {
        assert_eq!(nunchuk_with_swing([0.1, 0.2, 0.9], None), [0.1, 0.2, 0.9]);
        assert_eq!(
            nunchuk_with_swing([0.1, 0.2, 0.9], Some([5.0, 0.0, 0.0])),
            [2.0, 0.0, 1.0]
        );
    }
}
