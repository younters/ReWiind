//! `--script-mouse`: scripted picture points placed as a window places its mouse (spec 03c §1),
//! and `--auto-calibrate-at`, which runs the automatic pointer calibration on them.
use super::capture::{observed_picture, observed_size};
use super::pointer_calibration::{AUTO_USE, CANCEL, Calibration, Identity, Stage};
use crate::Frame;
use alchemii_wii::remote::{Input, PictureView, Pointer};

pub(super) struct ScriptMouse {
    calibration: Calibration,
    start: Option<u64>,
    core_hz: f64,
}

impl ScriptMouse {
    pub fn new(identity: Option<Identity>, start: Option<u64>, core_hz: u32) -> Self {
        let mut calibration = Calibration::new(identity, serde_json::Value::Null);
        if start.is_some() {
            calibration.enable_auto(true);
        }
        Self {
            calibration,
            start,
            core_hz: core_hz.into(),
        }
    }

    pub fn settings(&mut self, field: u64, view: PictureView) {
        self.calibration.update(view, true);
        if self.start.is_some_and(|start| field >= start) {
            self.start = None;
            if let Err(reason) = self.calibration.start_auto(0.0) {
                eprintln!("pointer calibration: {reason}");
            }
        }
    }

    pub fn input(&mut self, index: usize, time: u64, input: &mut Input) {
        let point = match input.pointer {
            Some(Pointer::Picture { coordinates }) => Some(coordinates),
            None => None,
            _ => return,
        };
        if index == 0 {
            // The run has no wall clock of its own: only the emulated limit applies.
            let time = time as f64 / self.core_hz;
            self.calibration.tick(time, 0.0);
            self.calibration.sample(point, time, input);
        } else {
            input.pointer = point.and_then(|point| self.calibration.pointer(point));
        }
    }

    /// Shows a running attempt a presented field, and uses the fit it ends with.
    pub fn watch(&mut self, frame: &Frame, previous: Option<&Frame>) {
        let before = self.calibration.view();
        if !before.automatic {
            return;
        }
        let time = frame.time as f64 / self.core_hz;
        let size = observed_size(frame);
        self.calibration.picture_size(size);
        if self.calibration.wants_frame(time)
            && let Some(rgb) = observed_picture(frame, previous)
        {
            self.calibration.observe(time, size, rgb);
        }
        let view = self.calibration.view();
        if matches!(view.stage, Stage::Preview | Stage::Failed) || !view.automatic {
            let _ = self
                .calibration
                .action(AUTO_USE, [0.0; 2], |old, _| Ok(old.clone()));
            eprintln!(
                "pointer calibration: field={} {} {}",
                frame.number,
                if view.automatic {
                    view.prompt
                } else {
                    view.status
                },
                serde_json::to_string(&self.calibration.diagnostics()).unwrap_or_default()
            );
            let _ = self
                .calibration
                .action(CANCEL, [0.0; 2], |old, _| Ok(old.clone()));
        }
    }
}
