//! Shared pointer calibration view and commands.
use std::sync::Arc;

/// The interactive pointer calibration's steps, as the shell sends them.
/// Samples and marks are primary presses on the picture (`HostInput::primary_press_at`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CalibrationAction {
    /// Start the manual calibration (two samples).
    Start,
    /// Start the automatic calibration. Its screen shows a short notice first.
    StartAuto,
    /// Move the reticle to this point of the picture (0.05 to 0.95 each way).
    Target([f64; 2]),
    Save,
    /// Put back what the automatic calibration replaced.
    Undo,
    /// Mark the cursor tip on a still picture.
    MarkStart,
    MarkCancel,
    Retry,
    Cancel,
}

/// The pointer calibration as the session last published it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CalibrationState {
    /// The mouse points at the picture, so the pointer can be calibrated.
    pub available: bool,
    pub auto_available: bool,
    /// The open calibration screen.
    pub screen: Option<CalibrationScreen>,
}

/// An open calibration screen: the shell draws the reticle, the prompt and the buttons the
/// stage offers over the picture, and clicks on the picture are the samples.
#[derive(Clone, Debug, PartialEq)]
pub struct CalibrationScreen {
    pub stage: CalibrationStage,
    pub prompt: String,
    pub status: String,
    /// Where the reticle is, as a share of the picture.
    pub target: Option<[f64; 2]>,
    pub automatic: bool,
    /// A failed automatic calibration can still take a mark of the cursor tip.
    pub markable: bool,
    /// The picture in window pixels: x, y, width, height.
    pub picture: [f32; 4],
    /// The still picture the cursor tip is marked on, RGBA.
    pub mark: Option<Arc<MarkPicture>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkPicture {
    pub size: [u32; 2],
    pub rgba: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalibrationStage {
    /// Click the cursor tip under the reticle (two rounds).
    Sampling,
    /// The samples didn't fit: retry or cancel.
    Invalid,
    /// The fit is shown: save it.
    Preview,
    /// The automatic calibration moves the pointer; any click cancels.
    Probing,
    /// The still picture for the mark is being taken.
    Marking,
    /// Click the cursor tip on the still picture.
    MarkReady,
    /// The automatic fit passed and is saved: a note over the game, with Undo.
    Saved,
    /// The automatic calibration found no fit.
    Failed,
}

impl CalibrationScreen {
    /// The buttons the stage offers, in order.
    pub fn actions(&self) -> Vec<(CalibrationAction, &'static str)> {
        use CalibrationAction as A;
        use CalibrationStage as S;
        let mut actions = Vec::new();
        if self.stage == S::Preview {
            actions.push((A::Save, "Save"));
        }
        if self.stage == S::Saved {
            return vec![(A::Undo, "Undo"), (A::Cancel, "Close")];
        }
        let marking = matches!(self.stage, S::Marking | S::MarkReady);
        if marking {
            actions.push((A::MarkCancel, "Cancel mark"));
        }
        if !marking && !matches!(self.stage, S::Sampling | S::Probing) {
            actions.push((A::Retry, "Retry"));
        }
        if self.stage == S::Failed && self.markable {
            actions.push((A::MarkStart, "Mark cursor tip"));
        }
        if !marking && self.stage != S::Probing {
            actions.push((A::Cancel, "Cancel"));
        }
        actions
    }
}
