#![cfg_attr(not(feature = "window-shell"), allow(dead_code))]

use serde::Deserialize;
use std::f32::consts::{FRAC_PI_4, PI};

/// Orientation for mapping game controller motion onto an emulated Wii Remote.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RemoteOrientation {
    /// Held flat pointing toward the screen (default).
    #[default]
    Upright,
    /// Held horizontally with D-pad on the left and 1/2 on the right (NES / steering style).
    Sideways,
}

/// Raw motion sensor sample from a game controller (e.g. DualSense, DualShock 4, Switch Pro)
/// in SDL's sensor convention for a controller held in front of the player: X to the right,
/// Y up, Z toward the player;
/// - acceleration in g as the accelerometer measures it (held flat at rest: `(0, 1, 0)`),
/// - rotation rate in radians/second, right-handed about those axes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GamepadMotion {
    pub has_acceleration: bool,
    pub acceleration: [f32; 3],
    pub has_rotation_rate: bool,
    pub rotation_rate_rad: [f32; 3],
}

/// Shake oscillation amplitude in g (spec 03f section 5).
pub const SHAKE_AMPLITUDE_G: f32 = 3.0;
/// Shake oscillation frequency in Hz (spec 03f section 5).
pub const SHAKE_FREQUENCY_HZ: f32 = 6.0;
/// Maximum sideways steering roll angle in radians (±45°, spec 03f section 5).
pub const TILT_MAX_RADIANS: f32 = FRAC_PI_4;
/// Duration in seconds to ramp tilt from 0° to ±45° (150 ms, spec 03f section 5).
pub const TILT_RAMP_SECONDS: f32 = 0.150;

/// Combines controller motion sensors, shake input, and sideways tilt keys into
/// emulated Wii Remote acceleration (in g) and MotionPlus rates (in degrees/second).
#[derive(Clone, Copy, Debug)]
pub struct MotionProcessor {
    orientation: RemoteOrientation,
    shake_time: f32,
    tilt_angle: f32,
}

impl Default for MotionProcessor {
    fn default() -> Self {
        Self::new(RemoteOrientation::Upright)
    }
}

impl MotionProcessor {
    pub fn new(orientation: RemoteOrientation) -> Self {
        Self {
            orientation,
            shake_time: 0.0,
            tilt_angle: 0.0,
        }
    }

    #[cfg(test)]
    pub fn tilt_angle_degrees(&self) -> f32 {
        self.tilt_angle.to_degrees()
    }

    /// Advances shake and tilt state by `dt_seconds` and computes `(acceleration_g, rates_dps)`.
    pub fn step(
        &mut self,
        dt_seconds: f32,
        gamepad: GamepadMotion,
        shake_held: bool,
        tilt_left: bool,
        tilt_right: bool,
        fallback_rates: [f32; 3],
    ) -> ([f32; 3], [f32; 3]) {
        let dt = dt_seconds.max(0.0);

        let mut accel = if gamepad.has_acceleration {
            map_gamepad_acceleration(gamepad.acceleration, self.orientation)
        } else {
            [0.0, 0.0, 1.0]
        };

        // Tilt keys (',' and '.') roll ±45° over 150 ms while held for sideways steering.
        let target_tilt = match (tilt_left, tilt_right) {
            (true, false) => TILT_MAX_RADIANS,
            (false, true) => -TILT_MAX_RADIANS,
            _ => 0.0,
        };
        let max_step = (TILT_MAX_RADIANS / TILT_RAMP_SECONDS) * dt;
        let delta = target_tilt - self.tilt_angle;
        if delta.abs() <= max_step {
            self.tilt_angle = target_tilt;
        } else {
            self.tilt_angle += delta.signum() * max_step;
        }
        if self.tilt_angle.abs() > f32::EPSILON {
            let (sin_t, cos_t) = self.tilt_angle.sin_cos();
            let [x, y, z] = accel;
            accel = [x, y * cos_t + z * sin_t, -y * sin_t + z * cos_t];
        }

        // Shake adds a 3 g oscillation at 6 Hz on the X axis while held.
        if shake_held {
            self.shake_time += dt;
            accel[0] += SHAKE_AMPLITUDE_G * (2.0 * PI * SHAKE_FREQUENCY_HZ * self.shake_time).sin();
        } else {
            self.shake_time = 0.0;
        }

        let rates = if gamepad.has_rotation_rate {
            map_gamepad_rotation(gamepad.rotation_rate_rad, self.orientation)
        } else {
            fallback_rates
        };

        (accel, rates)
    }
}

/// Rotates controller acceleration (flat rest = `(0, 1, 0)`) into the Wii Remote frame
/// (flat rest = `(0, 0, 1)`), spec 03f section 5.
pub fn map_gamepad_acceleration(pad: [f32; 3], orientation: RemoteOrientation) -> [f32; 3] {
    let [x, y, z] = pad;
    match orientation {
        RemoteOrientation::Upright => [-x, z, y],
        RemoteOrientation::Sideways => [z, x, y],
    }
}

/// Rotates controller angular velocity (rad/s) into MotionPlus `[yaw, roll, pitch]` (deg/s).
pub fn map_gamepad_rotation(pad_rad: [f32; 3], orientation: RemoteOrientation) -> [f32; 3] {
    let [x, y, z] = pad_rad.map(f32::to_degrees);
    match orientation {
        RemoteOrientation::Upright => [y, z, x],
        RemoteOrientation::Sideways => [y, x, -z],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_gamepad_maps_to_flat_remote_and_gyro_maps_with_fallback() {
        let mut upright = MotionProcessor::new(RemoteOrientation::Upright);
        let flat = GamepadMotion {
            has_acceleration: true,
            acceleration: [0.0, 1.0, 0.0],
            has_rotation_rate: true,
            rotation_rate_rad: [PI / 2.0, PI / 4.0, PI],
        };
        let (accel, rates) =
            upright.step(1.0 / 60.0, flat, false, false, false, [10.0, 20.0, 30.0]);
        assert_eq!(accel, [0.0, 0.0, 1.0]);
        assert!((rates[0] - 45.0).abs() < 1e-3); // yaw about the up axis
        assert!((rates[1] - 180.0).abs() < 1e-3); // roll about the axis toward the player
        assert!((rates[2] - 90.0).abs() < 1e-3); // pitch about the right axis

        // Right side down: the remote's X axis (pointing left) reads upward.
        let rolled_right = GamepadMotion {
            has_acceleration: true,
            acceleration: [-1.0, 0.0, 0.0],
            ..Default::default()
        };
        let (accel, _) = upright.step(1.0 / 60.0, rolled_right, false, false, false, [0.0; 3]);
        assert_eq!(accel, [1.0, 0.0, 0.0]);

        // Without gyro, fallback right-stick rates are preserved.
        let no_gyro = GamepadMotion {
            has_acceleration: false,
            has_rotation_rate: false,
            ..Default::default()
        };
        let (accel, rates) = upright.step(
            1.0 / 60.0,
            no_gyro,
            false,
            false,
            false,
            [110.0, -220.0, 330.0],
        );
        assert_eq!(accel, [0.0, 0.0, 1.0]);
        assert_eq!(rates, [110.0, -220.0, 330.0]);

        // Sideways orientation rotates horizontal axes 90 degrees CCW around Z.
        let mut sideways = MotionProcessor::new(RemoteOrientation::Sideways);
        let tilted_left = GamepadMotion {
            has_acceleration: true,
            acceleration: [0.5, 0.866_025_4, 0.0],
            has_rotation_rate: false,
            rotation_rate_rad: [0.0; 3],
        };
        let (accel, _) = sideways.step(1.0 / 60.0, tilted_left, false, false, false, [0.0; 3]);
        assert!((accel[0] - 0.0).abs() < 1e-4);
        assert!((accel[1] - 0.5).abs() < 1e-4);
        assert!((accel[2] - 0.866_025_4).abs() < 1e-4);
    }

    #[test]
    fn shake_adds_3g_at_6hz_on_x_axis_while_held() {
        let mut proc = MotionProcessor::default();
        let none = GamepadMotion::default();
        // Quarter period of 6 Hz is 1/24 s -> sin(pi/2) = +1.0 -> +3.0 g
        let (a1, _) = proc.step(1.0 / 24.0, none, true, false, false, [0.0; 3]);
        assert!((a1[0] - 3.0).abs() < 1e-4, "a1={a1:?}");
        assert_eq!(a1[1], 0.0);
        assert_eq!(a1[2], 1.0);

        // Half period later (3/24 = 1/8 s total) -> sin(3pi/2) = -1.0 -> -3.0 g
        let (a2, _) = proc.step(1.0 / 12.0, none, true, false, false, [0.0; 3]);
        assert!((a2[0] + 3.0).abs() < 1e-4, "a2={a2:?}");

        // Release resets immediately to rest.
        let (a3, _) = proc.step(1.0 / 60.0, none, false, false, false, [0.0; 3]);
        assert_eq!(a3, [0.0, 0.0, 1.0]);
    }

    #[test]
    fn tilt_keys_roll_plus_minus_45_degrees_over_150ms() {
        let mut proc = MotionProcessor::default();
        let none = GamepadMotion::default();

        // After 75 ms of holding ',', tilt reaches +22.5°
        let _ = proc.step(0.075, none, false, true, false, [0.0; 3]);
        assert!((proc.tilt_angle_degrees() - 22.5).abs() < 1e-3);

        // After another 75 ms (150 ms total), tilt saturates at +45°
        let (a_left, _) = proc.step(0.075, none, false, true, false, [0.0; 3]);
        assert!((proc.tilt_angle_degrees() - 45.0).abs() < 1e-3);
        let expected = FRAC_PI_4.sin();
        assert!((a_left[1] - expected).abs() < 1e-4, "a_left={a_left:?}");
        assert!((a_left[2] - expected).abs() < 1e-4, "a_left={a_left:?}");

        // Holding longer does not exceed 45°
        let _ = proc.step(0.100, none, false, true, false, [0.0; 3]);
        assert!((proc.tilt_angle_degrees() - 45.0).abs() < 1e-3);

        // Releasing for 150 ms returns to 0°
        let (a_rest, _) = proc.step(0.150, none, false, false, false, [0.0; 3]);
        assert!(proc.tilt_angle_degrees().abs() < 1e-3);
        assert!((a_rest[1]).abs() < 1e-4);
        assert!((a_rest[2] - 1.0).abs() < 1e-4);

        // Holding '.' for 150 ms reaches -45°
        let (a_right, _) = proc.step(0.150, none, false, false, true, [0.0; 3]);
        assert!((proc.tilt_angle_degrees() + 45.0).abs() < 1e-3);
        assert!((a_right[1] + expected).abs() < 1e-4);
        assert!((a_right[2] - expected).abs() < 1e-4);
    }
}
