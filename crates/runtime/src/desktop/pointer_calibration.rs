//! Host-only picture pointer calibration (spec 03c §1).
use super::pointer_auto::{Attempt, Diagnostics, Failure, MarkError};
use alchemii_disc::{Console, Disc};
use alchemii_wii::remote::{PictureRow, PictureSettings, PictureView, Pointer};
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(feature = "window-shell")]
pub(super) const STORAGE_KEY: &str = "pointer_calibrations";
pub(super) const START: u32 = 0;
pub(super) const SAMPLE: u32 = 1;
pub(super) const TARGET: u32 = 2;
pub(super) const RETRY: u32 = 3;
pub(super) const SAVE: u32 = 4;
pub(super) const CANCEL: u32 = 5;
pub(super) const RESET: u32 = 6;
#[cfg(target_arch = "wasm32")]
pub(super) const AUTO_START: u32 = 7;
pub(super) const AUTO_USE: u32 = 8;
pub(super) const AUTO_CLEAR: u32 = 9;
#[cfg(target_arch = "wasm32")]
pub(super) const MARK_START: u32 = 10;
pub(super) const MARK_SAMPLE: u32 = 11;
pub(super) const MARK_CANCEL: u32 = 12;
pub(super) const UNDO: u32 = 13;

/// How long the note of a saved automatic calibration stays, in seconds.
const SAVED_SECONDS: f64 = 10.0;

const UNAVAILABLE: &str =
    "Automatic calibration needs a Wii game in play mode and a mouse or phone pointer.";

#[derive(Clone, Debug)]
pub(super) struct Identity {
    id: String,
    number: u8,
    revision: u8,
}

impl Identity {
    pub fn from_disc(disc: &Disc) -> Option<Self> {
        let header = &disc.identity;
        // A WAD's identifier is its title's 16 hexadecimal digits.
        let length = if disc.channel.is_some() { 16 } else { 6 };
        (header.console == Console::Wii && header.identifier.len() == length).then(|| Self {
            id: header.identifier.clone(),
            number: header.disc_number,
            revision: header.revision,
        })
    }

    fn matches(&self, entry: &Value, settings: PictureSettings) -> bool {
        entry["disc_id"].as_str() == Some(self.id.as_str())
            && entry["disc_number"].as_u64() == Some(self.number.into())
            && entry["revision"].as_u64() == Some(self.revision.into())
            && entry["BT.BAR"].as_f64() == Some(u8::from(settings.bar_above).into())
            && entry["IPL.AR"].as_f64() == Some(u8::from(settings.widescreen).into())
    }

    fn entry(&self, row: PictureRow, settings: PictureSettings) -> Value {
        json!({
            "disc_id": self.id, "disc_number": self.number, "revision": self.revision,
            "BT.BAR": u8::from(settings.bar_above), "IPL.AR": u8::from(settings.widescreen),
            "centre_x": row.centre_x, "span_x": row.span_x,
            "centre_y": row.centre_y, "span_y": row.span_y,
        })
    }
}

pub(super) type Point = [f64; 2];

#[derive(Clone, Copy, Debug)]
pub(super) struct Fit {
    pub gain: Point,
    pub offset: Point,
}

impl Fit {
    pub fn validate(self) -> Option<Self> {
        (self.gain.iter().all(|g| (0.5..=2.0).contains(g))
            && self.offset.iter().all(|b| (-0.5..=0.5).contains(b)))
        .then_some(self)
    }

    fn measure(targets: [Point; 2], samples: [Point; 2]) -> Option<Self> {
        let [t1, t2] = targets;
        let [m1, m2] = samples;
        if !targets.iter().flatten().all(|v| (0.05..=0.95).contains(v))
            || !samples.iter().flatten().all(|v| (0.0..=1.0).contains(v))
            || (0..2).any(|i| (t2[i] - t1[i]).abs() < 0.25)
        {
            return None;
        }
        let gain = std::array::from_fn(|i| (m2[i] - m1[i]) / (t2[i] - t1[i]));
        let offset = std::array::from_fn(|i| {
            (m1[i] + m2[i]) / 2.0 - 0.5 - gain[i] * ((t1[i] + t2[i]) / 2.0 - 0.5)
        });
        Self { gain, offset }.validate()
    }

    pub fn effective_row(self, generic: PictureRow) -> PictureRow {
        PictureRow {
            centre_x: generic.centre_x - self.offset[0] * generic.span_x,
            span_x: self.gain[0] * generic.span_x,
            centre_y: generic.centre_y + self.offset[1] * generic.span_y,
            span_y: self.gain[1] * generic.span_y,
        }
    }

    pub fn from_row(row: PictureRow, generic: PictureRow) -> Option<Self> {
        Self {
            gain: [row.span_x / generic.span_x, row.span_y / generic.span_y],
            offset: [
                (generic.centre_x - row.centre_x) / generic.span_x,
                (row.centre_y - generic.centre_y) / generic.span_y,
            ],
        }
        .validate()
    }

    pub fn apply(self, point: [f32; 2]) -> [f32; 2] {
        std::array::from_fn(|i| {
            (0.5 + self.gain[i] * (f64::from(point[i]) - 0.5) + self.offset[i]) as f32
        })
    }
}

#[derive(Clone, Copy, Default, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Stage {
    #[default]
    Closed,
    First,
    Second,
    Invalid,
    Preview,
    Probing,
    Marking,
    MarkReady,
    /// The automatic fit passed and was saved.
    Saved,
    /// The automatic calibration gave no fit.
    Failed,
}

impl Stage {
    fn prompt(self) -> &'static str {
        match self {
            Self::First => "1 of 2. Align the guest cursor tip with the reticle, then click.",
            Self::Second => "2 of 2. Align the guest cursor tip with the reticle, then click.",
            Self::Preview => "Place the mouse on the reticle and check the guest cursor tip.",
            Self::Invalid => "These samples do not give a valid fit. Retry or cancel.",
            Self::Closed
            | Self::Probing
            | Self::Marking
            | Self::MarkReady
            | Self::Saved
            | Self::Failed => "",
        }
    }
}

#[derive(Clone, Copy)]
struct Session {
    /// The mapping the samples are taken in: the title's own row at the start.
    base: PictureRow,
    targets: [Point; 2],
    first: Point,
    stage: Stage,
    row: Option<PictureRow>,
}

impl Session {
    fn new(base: PictureRow) -> Self {
        Self {
            base,
            targets: [[0.25; 2], [0.75; 2]],
            first: [0.0; 2],
            stage: Stage::First,
            row: None,
        }
    }

    fn target(self) -> Option<Point> {
        match self.stage {
            Stage::First => Some(self.targets[0]),
            Stage::Second => Some(self.targets[1]),
            Stage::Preview => Some(
                [[0.5, 0.5], [0.25, 0.75], [0.75, 0.25], [0.15, 0.15]]
                    .into_iter()
                    .find(|p| {
                        self.targets
                            .iter()
                            .all(|t| (p[0] - t[0]).abs() >= 0.1 || (p[1] - t[1]).abs() >= 0.1)
                    })
                    .expect(
                        "the preview positions are separated by more than two target diameters",
                    ),
            ),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Serialize)]
pub(super) struct View {
    pub available: bool,
    pub stage: Stage,
    pub target: Option<Point>,
    pub prompt: &'static str,
    pub auto_available: bool,
    pub automatic: bool,
    pub mapping: &'static str,
    pub run_fit: bool,
    pub status: &'static str,
    /// A failed automatic calibration can still take a mark of the cursor tip.
    pub markable: bool,
}

impl View {
    pub fn sampling(self) -> bool {
        matches!(self.stage, Stage::First | Stage::Second)
    }

    /// Whether the screen keeps presses from the game. The note of a saved fit does not.
    pub fn blocks(self) -> bool {
        !matches!(self.stage, Stage::Closed | Stage::Saved)
    }

    #[cfg(feature = "window-shell")]
    pub fn open(self) -> bool {
        self.stage != Stage::Closed
    }
}

#[derive(Default)]
pub(super) struct Calibration {
    identity: Option<Identity>,
    settings: PictureSettings,
    origin: Option<f32>,
    gain: Option<[f32; 2]>,
    available: bool,
    entries: Value,
    saved: Option<Fit>,
    session: Option<Session>,
    auto: Option<Automatic>,
    /// Whether an attempt needs pictures: the presenting side does nothing without it.
    observing: Arc<AtomicBool>,
}

#[derive(Default)]
struct Automatic {
    backend: bool,
    size: Option<[usize; 2]>,
    connected: bool,
    attempt: Option<Attempt>,
    preview: Option<Preview>,
    centre: Option<Attempt>,
    active: Option<PictureRow>,
    /// The mapping the attempt probes in and fits against, and whether the title's own
    /// pointer origin gave it.
    base: Option<PictureRow>,
    known_origin: bool,
    status: &'static str,
    /// When the notice shown before an attempt gives way to it.
    announced: Option<f64>,
    failed: Option<Failure>,
    done: Option<Done>,
    wall: f64,
    diagnostics: Diagnostics,
}

/// A fit that was saved by itself.
struct Done {
    /// What was saved for this title and these settings before.
    before: Vec<Value>,
    saved: bool,
    until: f64,
}

#[derive(Clone, Copy)]
struct Preview {
    row: PictureRow,
    aligned: bool,
    marked: bool,
    /// The fit keeps the title's own pointing spot, not the centre of the drawn cursor.
    tip: bool,
}

impl Calibration {
    pub fn new(identity: Option<Identity>, entries: Value) -> Self {
        Self {
            identity,
            entries,
            ..Self::default()
        }
    }

    pub fn update(&mut self, view: impl Into<PictureView>, mouse_source: bool) {
        let view = view.into();
        let PictureView {
            settings,
            origin,
            gain,
        } = view;
        self.origin = origin;
        self.gain = gain;
        let available = self.identity.is_some() && mouse_source;
        if !available || settings != self.settings {
            self.invalidate_auto();
        }
        if !available {
            self.session = None;
        } else if settings != self.settings && self.session.is_some() {
            self.session = Some(Session::new(view.row()));
        }
        if settings != self.settings || available != self.available {
            self.settings = settings;
            self.available = available;
            self.load_fit();
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub fn is_disc(&self) -> bool {
        self.identity.is_some()
    }

    #[cfg(feature = "window-shell")]
    pub fn set_source(&mut self, mouse_source: bool) {
        self.update(self.title(), mouse_source);
    }

    fn title(&self) -> PictureView {
        PictureView {
            settings: self.settings,
            origin: self.origin,
            gain: self.gain,
        }
    }

    fn load_fit(&mut self) {
        let Some(identity) = &self.identity else {
            return;
        };
        let mut matching = self
            .entries
            .as_array()
            .into_iter()
            .flatten()
            .filter(|entry| identity.matches(entry, self.settings));
        self.saved = matching.next().and_then(|entry| {
            if matching.next().is_some() {
                return None;
            }
            let row = serde_json::from_value(entry.clone()).ok()?;
            Fit::from_row(row, self.settings.row())
        });
    }

    pub fn enable_auto(&mut self, backend: bool) {
        self.auto = Some(Automatic {
            backend,
            ..Automatic::default()
        });
    }

    pub fn diagnostics(&self) -> Option<&Diagnostics> {
        self.auto
            .as_ref()
            .map(|auto| &auto.diagnostics)
            .filter(|diagnostics| diagnostics.attempts > 0)
    }

    /// Set while an attempt needs pictures.
    #[cfg(feature = "window-shell")]
    pub fn observing(&self) -> Arc<AtomicBool> {
        self.observing.clone()
    }

    #[cfg(target_arch = "wasm32")]
    pub fn attempting(&self) -> bool {
        self.auto.as_ref().is_some_and(|auto| {
            auto.attempt.is_some() || auto.announced.is_some() || auto.done.is_some()
        })
    }

    pub fn invalidate_auto(&mut self) {
        if let Some(auto) = &mut self.auto {
            if auto.attempt.is_some() || auto.preview.is_some() || auto.announced.is_some() {
                auto.status = Failure::Invalidated.message();
                auto.diagnostics.fallback(Failure::Invalidated);
            }
            if auto.attempt.as_ref().is_some_and(Attempt::marking) {
                *auto
                    .diagnostics
                    .marks_rejected
                    .entry("input_or_settings")
                    .or_default() += 1;
            }
            auto.attempt = None;
            auto.preview = None;
            auto.centre = None;
            auto.active = None;
            auto.announced = None;
            auto.failed = None;
            auto.done = None;
        }
    }

    pub fn connection(&mut self, connected: bool) {
        if self
            .auto
            .as_ref()
            .is_some_and(|auto| auto.connected && !connected)
        {
            self.invalidate_auto();
        }
        if let Some(auto) = &mut self.auto {
            auto.connected = connected;
        }
    }

    pub fn picture_size(&mut self, size: [usize; 2]) {
        if self
            .auto
            .as_ref()
            .and_then(|auto| auto.size)
            .is_some_and(|old| old != size)
        {
            self.invalidate_auto();
        }
        if let Some(auto) = &mut self.auto {
            auto.size = Some(size);
        }
    }

    /// Shows the notice, then starts an attempt.
    #[cfg(any(feature = "window-shell", target_arch = "wasm32", test))]
    pub fn announce_auto(&mut self, wall: f64) -> Result<(), String> {
        let auto = self
            .auto
            .as_mut()
            .filter(|_| self.available)
            .ok_or(UNAVAILABLE)?;
        self.session = None;
        auto.attempt = None;
        auto.centre = None;
        auto.failed = None;
        auto.done = None;
        auto.status = "";
        auto.announced = Some(wall + super::pointer_auto::NOTICE_SECONDS);
        Ok(())
    }

    pub fn start_auto(&mut self, wall: f64) -> Result<(), String> {
        let base = self.title().row();
        let auto = self
            .auto
            .as_mut()
            .filter(|_| self.available)
            .ok_or(UNAVAILABLE)?;
        if auto.attempt.as_ref().is_some_and(Attempt::marking) {
            return Err("Cancel the tip mark before retrying calibration.".into());
        }
        if auto.preview.take().is_some() {
            auto.diagnostics.preview_retried += 1;
        }
        self.session = None;
        auto.status = "";
        auto.announced = None;
        auto.failed = None;
        auto.done = None;
        auto.centre = None;
        auto.base = Some(base);
        auto.known_origin = self.origin.is_some();
        auto.attempt = Some(Attempt::new(base, wall, &mut auto.diagnostics));
        if !auto.backend {
            Self::fallback(auto, Failure::Unavailable);
        }
        Ok(())
    }

    pub fn start_mark(&mut self, wall: f64) -> Result<(), String> {
        let auto = self
            .auto
            .as_mut()
            .filter(|auto| auto.attempt.is_none())
            .ok_or("Open a verified automatic calibration preview first.")?;
        let mut centre = auto
            .centre
            .take()
            .ok_or("Open a verified automatic calibration preview first.")?;
        centre.start_mark(wall, &mut auto.diagnostics);
        auto.attempt = Some(centre);
        auto.status = "";
        Ok(())
    }

    #[cfg(any(feature = "window-shell", target_arch = "wasm32", test))]
    pub fn mark_picture(&self) -> Option<([usize; 2], &[u8])> {
        self.auto.as_ref()?.attempt.as_ref()?.mark_picture()
    }

    fn end_mark(auto: &mut Automatic, failure: Option<Failure>) {
        let mut attempt = auto.attempt.take().expect("mark in progress");
        attempt.end_mark(failure, &mut auto.diagnostics);
        auto.centre = Some(attempt);
    }

    fn fallback(auto: &mut Automatic, reason: Failure) {
        if auto.attempt.as_ref().is_some_and(Attempt::marking) {
            Self::end_mark(auto, Some(reason));
        } else {
            auto.centre = auto.attempt.take().filter(Attempt::markable);
            auto.diagnostics.fallback(reason);
        }
        auto.failed = Some(reason);
        auto.status = reason.message();
    }

    pub fn tick(&mut self, guest: f64, wall: f64) {
        if let Some(auto) = &mut self.auto {
            auto.wall = wall;
            if auto.done.as_ref().is_some_and(|done| wall >= done.until) {
                auto.done = None;
            }
        }
        if self
            .auto
            .as_ref()
            .and_then(|auto| auto.announced)
            .is_some_and(|until| wall >= until)
        {
            // An announced attempt can only fail to start when the pointer has gone, which
            // has cleared it.
            let _ = self.start_auto(wall);
        }
        if let Some(auto) = &mut self.auto
            && let Some(attempt) = &mut auto.attempt
            && let Err(reason) = attempt.tick(guest, wall, &mut auto.diagnostics)
        {
            Self::fallback(auto, reason);
        }
        let observing = self
            .auto
            .as_ref()
            .and_then(|auto| auto.attempt.as_ref())
            .is_some_and(|attempt| attempt.mark_picture().is_none());
        if !self.observing.swap(observing, Ordering::Relaxed)
            && observing
            && let Some(auto) = &mut self.auto
        {
            // Pictures between attempts went unseen.
            auto.size = None;
        }
    }

    pub fn wants_frame(&mut self, guest: f64) -> bool {
        let Some(auto) = &mut self.auto else {
            return false;
        };
        let Some(attempt) = &auto.attempt else {
            return false;
        };
        if attempt.mark_picture().is_some() {
            return false;
        }
        if attempt.wants_frame(guest) {
            true
        } else {
            auto.diagnostics.observations_skipped += 1;
            false
        }
    }

    pub fn observe(&mut self, guest: f64, size: [usize; 2], rgb: Vec<u8>) {
        let Some(auto) = &mut self.auto else { return };
        let Some(attempt) = &mut auto.attempt else {
            return;
        };
        let observed = attempt.observe(guest, size, rgb, &mut auto.diagnostics);
        // The run applies and saves a fit against the settings' row, within the same limits.
        let generic = self.settings.row();
        let observed = observed.and_then(|found| match found {
            Some((row, _)) if Fit::from_row(row, generic).is_none() => Err(Failure::Geometry),
            found => Ok(found),
        });
        match observed {
            Ok(Some((row, aligned))) => {
                if attempt.marking() {
                    Self::end_mark(auto, None);
                    auto.diagnostics.marks_verified += 1;
                    auto.preview = Some(Preview {
                        row,
                        aligned: false,
                        marked: true,
                        tip: false,
                    });
                    auto.status = "";
                } else {
                    auto.centre = auto.attempt.take();
                    let tip = auto
                        .known_origin
                        .then(|| keep_spot(row, auto.base?, auto.diagnostics.box_size?))
                        .flatten();
                    auto.preview = Some(Preview {
                        row: tip.unwrap_or(row),
                        aligned,
                        marked: false,
                        tip: tip.is_some(),
                    });
                    auto.diagnostics.already_aligned += u64::from(aligned);
                    auto.diagnostics.verified += u64::from(!aligned);
                }
            }
            Ok(None) => {}
            Err(reason) => Self::fallback(auto, reason),
        }
    }

    /// Saves a fit that passed, keeping what it replaces for [`UNDO`]. When it cannot be
    /// saved, it holds for this run.
    #[cfg(any(feature = "window-shell", target_arch = "wasm32", test))]
    pub fn save_fit(
        &mut self,
        persist: impl FnOnce(&Value, &dyn Fn(&Value) -> Value) -> Result<Value, String>,
    ) {
        if self.auto.as_ref().is_none_or(|auto| auto.preview.is_none()) {
            return;
        }
        let before = self.own_entries();
        let saved = self.action(SAVE, [0.0; 2], persist).is_ok();
        if let Some(auto) = &mut self.auto {
            if let Some(preview) = auto.preview.take() {
                auto.active = Some(preview.row);
            }
            auto.failed = None;
            auto.centre = None;
            auto.status = "";
            auto.done = Some(Done {
                before,
                saved,
                until: auto.wall + SAVED_SECONDS,
            });
        }
    }

    #[cfg(any(feature = "window-shell", target_arch = "wasm32", test))]
    fn own_entries(&self) -> Vec<Value> {
        self.entries
            .as_array()
            .into_iter()
            .flatten()
            .filter(|entry| {
                self.identity
                    .as_ref()
                    .is_some_and(|identity| identity.matches(entry, self.settings))
            })
            .cloned()
            .collect()
    }

    pub fn view(&self) -> View {
        let mut view = View {
            available: self.available,
            stage: self.session.map_or(Stage::Closed, |session| session.stage),
            target: self.session.and_then(Session::target),
            mapping: if self.saved.is_some() {
                "Saved"
            } else {
                "Generic"
            },
            ..View::default()
        };
        view.prompt = view.stage.prompt();
        if let Some(auto) = &self.auto {
            view.auto_available = self.available;
            view.status = auto.status;
            if auto.active.is_some() {
                view.mapping = "Automatic for this run";
                view.run_fit = true;
            }
            if auto.announced.is_some() {
                view.automatic = true;
                view.stage = Stage::Probing;
                view.prompt = super::pointer_auto::NOTICE;
            } else if let Some(attempt) = &auto.attempt {
                view.automatic = true;
                if attempt.marking() {
                    view.stage = if attempt.mark_picture().is_some() {
                        Stage::MarkReady
                    } else {
                        Stage::Marking
                    };
                    view.prompt = if view.stage == Stage::MarkReady {
                        "Click the tip inside the cursor box."
                    } else if attempt.verifying_tip() {
                        "Verifying the tip mark at new positions."
                    } else {
                        "Measuring the cursor for the tip mark. The key that opens HOME cancels it."
                    };
                } else {
                    view.stage = Stage::Probing;
                    view.prompt = if attempt.verifying() {
                        "Checking the pointer fit. Any press stops it."
                    } else {
                        "Measuring cursor positions. Any press stops it."
                    };
                }
            } else if let Some(preview) = auto.preview {
                view.automatic = true;
                view.stage = Stage::Preview;
                view.target = Some([0.5; 2]);
                view.prompt = if preview.marked {
                    "Verified tip mark included. Check that the guest cursor tip follows the mouse."
                } else if preview.tip {
                    "Fitted. Check that the guest cursor follows the mouse to the picture's edges."
                } else if preview.aligned {
                    "The generic mapping aligns the cursor centre. Check that it follows the mouse."
                } else {
                    "Centre fit. Place the mouse on the reticle and check the guest cursor centre."
                };
            } else if let Some(done) = &auto.done {
                view.automatic = true;
                view.stage = Stage::Saved;
                view.prompt = if done.saved {
                    "Pointer calibrated."
                } else {
                    "Pointer calibrated for this run. It could not be saved."
                };
            } else if let Some(reason) = auto.failed {
                view.automatic = true;
                view.stage = Stage::Failed;
                view.prompt = reason.message();
                view.status = "";
                view.markable = auto.centre.is_some();
            }
        }
        view
    }

    pub fn sample(
        &mut self,
        point: Option<[f32; 2]>,
        guest: f64,
        input: &mut alchemii_wii::remote::Input,
    ) {
        if let Some(auto) = &mut self.auto
            && let Some(attempt) = &mut auto.attempt
        {
            let probe = attempt.probe(guest, &mut auto.diagnostics);
            input.pointer = auto.base.and_then(|base| self.settings.place(base, probe));
            input.buttons.0 = 0;
            input.acceleration = [0.0, 0.0, 1.0];
            input.extension = Default::default();
        } else {
            input.pointer = point.and_then(|point| self.pointer(point));
            if self.view().blocks() {
                input.buttons.0 = 0;
                input.extension.nunchuk_buttons = 0;
                input.extension.classic_buttons = 0;
            }
        }
    }

    pub fn pointer(&self, point: [f32; 2]) -> Option<Pointer> {
        let ordinary = match self.session {
            // The samples of a session belong to one mapping, whatever the title does.
            Some(session) => {
                Pointer::picture(point)?;
                self.settings.place(session.base, point)?
            }
            None => self.title().mouse(point)?,
        };
        let generic = self.settings.row();
        let automatic = self
            .auto
            .as_ref()
            .and_then(|auto| auto.preview.map(|preview| preview.row).or(auto.active));
        let fit = match self.session {
            Some(session) => session.row.and_then(|row| Fit::from_row(row, generic)),
            None => automatic
                .and_then(|row| Fit::from_row(row, generic))
                .or(self.saved),
        };
        fit.map_or(Some(ordinary), |fit| as_picture(fit.apply(point)))
    }

    pub fn action(
        &mut self,
        action: u32,
        point: Point,
        persist: impl FnOnce(&Value, &dyn Fn(&Value) -> Value) -> Result<Value, String>,
    ) -> Result<(), String> {
        if action == CANCEL {
            self.session = None;
            if let Some(auto) = &mut self.auto {
                let attempt = auto.attempt.take();
                let probing = attempt.is_some();
                auto.diagnostics.marks_cancelled +=
                    u64::from(attempt.is_some_and(|attempt| attempt.marking()));
                auto.centre = None;
                auto.announced = None;
                auto.failed = None;
                auto.done = None;
                let preview = auto.preview.take().is_some();
                auto.diagnostics.preview_cancelled += u64::from(preview);
                auto.diagnostics.cancellations += u64::from(probing || preview);
                auto.status = "";
            }
            return Ok(());
        }
        if let Some(auto) = &mut self.auto
            && let Some(attempt) = &mut auto.attempt
            && attempt.marking()
        {
            match action {
                MARK_CANCEL => {
                    Self::end_mark(auto, None);
                    auto.diagnostics.marks_cancelled += 1;
                    auto.status = "";
                }
                MARK_SAMPLE => match attempt.mark_tip(point) {
                    Ok(()) => {}
                    Err(MarkError::Geometry) => Self::fallback(auto, Failure::Geometry),
                    Err(MarkError::OutsideBox) => {
                        return Err("The tip mark must be inside the cursor box.".into());
                    }
                },
                _ => {}
            }
            return Ok(());
        }
        if !self.available {
            return Err("A running Wii disc with a mouse pointer is required.".into());
        }
        let title = self.title().row();
        match action {
            START => {
                self.invalidate_auto();
                if let Some(auto) = &mut self.auto {
                    auto.status = "";
                }
                self.session = Some(Session::new(title));
            }
            AUTO_CLEAR => self.invalidate_auto(),
            AUTO_USE => {
                if let Some(auto) = &mut self.auto
                    && let Some(preview) = auto.preview.take()
                {
                    auto.active = Some(preview.row);
                    auto.centre = None;
                    auto.failed = None;
                    auto.diagnostics.preview_used += 1;
                }
            }
            RETRY if self.session.is_some() => self.session = Some(Session::new(title)),
            SAMPLE if point.iter().all(|v| (0.0..=1.0).contains(v)) => {
                if let Some(session) = &mut self.session {
                    match session.stage {
                        Stage::First => {
                            session.first = point;
                            session.stage = Stage::Second;
                        }
                        Stage::Second => {
                            session.row = Fit::measure(session.targets, [session.first, point])
                                .map(|fit| fit.effective_row(session.base))
                                .filter(|row| Fit::from_row(*row, self.settings.row()).is_some());
                            session.stage = if session.row.is_some() {
                                Stage::Preview
                            } else {
                                Stage::Invalid
                            };
                        }
                        _ => {}
                    }
                }
            }
            TARGET if self.view().sampling() && point.iter().all(|v| v.is_finite()) => {
                if let Some(session) = &mut self.session {
                    let index = usize::from(session.stage == Stage::Second);
                    session.targets[index] = point.map(|v| v.clamp(0.05, 0.95));
                }
            }
            UNDO => {
                let Some(done) = self.auto.as_ref().and_then(|auto| auto.done.as_ref()) else {
                    return Ok(());
                };
                if done.saved {
                    let identity = self.identity.as_ref().expect("calibration requires a disc");
                    let update = |old: &Value| {
                        let mut entries = old.as_array().cloned().unwrap_or_default();
                        entries.retain(|entry| !identity.matches(entry, self.settings));
                        entries.extend(done.before.iter().cloned());
                        Value::Array(entries)
                    };
                    self.entries = persist(&self.entries, &update)?;
                }
                if let Some(auto) = &mut self.auto {
                    auto.done = None;
                    auto.active = None;
                }
                self.load_fit();
            }
            SAVE | RESET => {
                let row = if action == SAVE {
                    let Some(row) = self.session.and_then(|session| session.row).or_else(|| {
                        self.auto
                            .as_ref()
                            .and_then(|auto| auto.preview.map(|preview| preview.row))
                    }) else {
                        return Err("Complete both samples before saving.".into());
                    };
                    Some(row)
                } else {
                    None
                };
                let identity = self.identity.as_ref().expect("calibration requires a disc");
                let update = |old: &Value| {
                    let mut entries = old.as_array().cloned().unwrap_or_default();
                    entries.retain(|entry| !identity.matches(entry, self.settings));
                    if let Some(row) = row {
                        entries.push(identity.entry(row, self.settings));
                    }
                    Value::Array(entries)
                };
                self.entries = persist(&self.entries, &update)?;
                if let Some(auto) = &mut self.auto {
                    auto.diagnostics.preview_saved +=
                        u64::from(auto.preview.take().is_some() && action == SAVE);
                    auto.active = None;
                    auto.centre = None;
                    auto.status = "";
                }
                self.load_fit();
                self.session = None;
            }
            _ => {}
        }
        Ok(())
    }
}

/// `row` with the gain it measured but the pointing spot of `base`, whose origin is the title's
/// own. The detector follows the centre of the drawn cursor, and at the picture's centre what
/// separates that from the mouse is the cursor's shape: a hand points with its fingertip. A
/// larger distance than the cursor's half size is a real offset and gives `None`.
fn keep_spot(row: PictureRow, base: PictureRow, size: Point) -> Option<PictureRow> {
    let fit = Fit::from_row(row, base)?;
    (0..2)
        .all(|axis| (fit.offset[axis] / fit.gain[axis]).abs() <= size[axis] / 2.0 + 0.01)
        .then(|| {
            Fit {
                offset: [0.0; 2],
                ..fit
            }
            .effective_row(base)
        })
}

fn as_picture(point: [f32; 2]) -> Option<Pointer> {
    Pointer::picture(point).or_else(|| Pointer::extended_picture(point))
}

/// Remembers the physical buttons of one source that require a release.
#[cfg(any(feature = "window-shell", test))]
#[derive(Clone, Copy, Default)]
pub(super) struct ButtonGate(u16);

#[cfg(any(feature = "window-shell", test))]
impl ButtonGate {
    pub fn allow(&mut self, bits: u16, blocked: bool) -> u16 {
        self.0 = if blocked { bits } else { self.0 & bits };
        bits & !self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::{capture::parse_script, input_record::InputRecorder};
    use alchemii_real_remote::output;
    use alchemii_wii::remote::{self, Remote};

    const FIRST_ROW: PictureSettings = PictureSettings {
        bar_above: false,
        widescreen: false,
    };
    const TARGETS: [Point; 2] = [[0.25; 2], [0.75; 2]];

    fn identity() -> Identity {
        Identity {
            id: "PPC001".into(),
            number: 2,
            revision: 3,
        }
    }

    fn calibration(entries: Value) -> Calibration {
        let mut state = Calibration::new(Some(identity()), entries);
        state.update(FIRST_ROW, true);
        state
    }

    fn assert_pair(actual: Point, expected: Point) {
        for (a, b) in actual.into_iter().zip(expected) {
            assert!((a - b).abs() < 1e-9, "{a} != {b}");
        }
    }

    fn action(state: &mut Calibration, action: u32, point: Point) {
        state
            .action(action, point, |old, update| Ok(update(old)))
            .unwrap();
    }

    fn fit_offset(state: &mut Calibration) {
        action(state, START, [0.0; 2]);
        action(state, SAMPLE, [0.15, 0.40]);
        action(state, SAMPLE, [0.65, 0.90]);
        assert!(state.view().stage == Stage::Preview);
    }

    #[test]
    fn worked_fit_and_validation() {
        let generic = FIRST_ROW.row();
        let fit = Fit::measure(TARGETS, [[0.10, 0.40], [0.70, 0.80]]).unwrap();
        assert_pair(fit.gain, [1.2, 0.8]);
        assert_pair(fit.offset, [-0.10, 0.10]);
        assert_eq!(fit.apply([0.5; 2]), [0.4, 0.6]);
        let row = fit.effective_row(generic);
        assert_pair([row.centre_x, row.centre_y], [544.8, 242.8]);
        assert_pair([row.span_x, row.span_y], [393.6, 262.4]);

        let changed = PictureRow {
            centre_x: 512.0,
            centre_y: 230.0,
            span_x: 400.0,
            span_y: 400.0,
        };
        let derived = Fit::from_row(row, changed).unwrap();
        assert_pair(derived.gain, [0.984, 0.656]);
        assert_pair(derived.offset, [-0.082, 0.032]);
        let effective = derived.effective_row(changed);
        assert_pair([effective.centre_x, effective.centre_y], [544.8, 242.8]);
        assert!(
            Fit::from_row(
                row,
                PictureRow {
                    span_y: 120.0,
                    ..changed
                }
            )
            .is_none()
        );

        for gain in [0.5, 2.0] {
            for offset in [-0.5, 0.5] {
                let fit = Fit {
                    gain: [gain; 2],
                    offset: [offset; 2],
                };
                let row = fit.effective_row(generic);
                let state = calibration(json!([identity().entry(row, FIRST_ROW)]));
                assert_pair(state.saved.unwrap().gain, [gain; 2]);
                assert_pair(state.saved.unwrap().offset, [offset; 2]);
            }
        }

        let saved = json!([identity().entry(row, FIRST_ROW)]);
        let mut state = calibration(saved.clone());
        for (targets, samples) in [
            (TARGETS, [[0.4, 0.4], [0.4, 0.4]]),
            (TARGETS, [[0.4, 0.1], [0.3, 0.7]]),
            ([[0.25; 2], [0.49, 0.75]], [[0.1; 2], [0.4; 2]]),
            (TARGETS, [[0.2, 0.1], [0.2, 0.7]]),
            (TARGETS, [[0.4, f64::NAN], [0.7, 0.7]]),
            ([[0.25; 2], [0.5; 2]], [[0.1; 2], [0.7; 2]]),
            ([[0.05; 2], [0.3; 2]], [[0.7; 2], [0.98; 2]]),
        ] {
            assert!(Fit::measure(targets, samples).is_none());
            action(&mut state, START, [0.0; 2]);
            let session = state.session.as_mut().unwrap();
            session.targets = targets;
            action(&mut state, SAMPLE, samples[0]);
            action(&mut state, SAMPLE, samples[1]);
            assert!(matches!(
                state.view().stage,
                Stage::First | Stage::Second | Stage::Invalid
            ));
            assert!(
                state
                    .action(SAVE, [0.0; 2], |_, _| panic!("invalid fit was saved"))
                    .is_err()
            );
            assert_eq!(state.entries, saved);
        }
        assert_eq!(state.pointer([-0.001, 0.5]), None);
        assert_eq!(state.pointer([f32::NAN, 0.5]), None);
        action(&mut state, RETRY, [0.0; 2]);
        action(&mut state, SAMPLE, [-0.001, 0.5]);
        assert!(state.view().stage == Stage::First);
    }

    #[test]
    fn exact_key_lookup_replace_reset_and_failure() {
        let row = PictureRow {
            centre_x: 544.8,
            ..FIRST_ROW.row()
        };
        let active = identity().entry(row, FIRST_ROW);
        let other_setting = identity().entry(
            row,
            PictureSettings {
                widescreen: true,
                ..FIRST_ROW
            },
        );
        let mut other_disc = active.clone();
        other_disc["disc_id"] = json!("PPC002");
        other_disc["unknown"] = json!({"preserve": true});
        let mut malformed = active.clone();
        malformed["span_y"] = json!("broken");
        let mut state = calibration(json!([
            active,
            other_disc,
            other_setting,
            active,
            malformed
        ]));
        assert!(state.saved.is_none());
        fit_offset(&mut state);
        let old = state.entries.clone();
        assert!(
            state
                .action(SAVE, [0.0; 2], |_, _| Err("out of space".into()))
                .is_err()
        );
        assert_eq!(state.entries, old);
        assert!(state.view().stage == Stage::Preview);
        action(&mut state, SAVE, [0.0; 2]);
        assert_eq!(state.entries.as_array().unwrap().len(), 3);
        assert_eq!(state.entries[0], other_disc);
        assert_eq!(state.entries[1], other_setting);
        assert!(state.saved.is_some());
        let saved = state.entries[2].clone();

        let mut state = calibration(serde_json::from_str(&json!([saved]).to_string()).unwrap());
        for settings in [
            PictureSettings {
                bar_above: true,
                ..FIRST_ROW
            },
            PictureSettings {
                widescreen: true,
                ..FIRST_ROW
            },
        ] {
            state.update(settings, true);
            assert_eq!(state.pointer([0.5; 2]), Pointer::picture([0.5; 2]));
            state.update(FIRST_ROW, true);
            assert_eq!(state.pointer([0.5; 2]), Pointer::picture([0.4, 0.65]));
        }
        for id in [
            Identity {
                number: 1,
                ..identity()
            },
            Identity {
                revision: 1,
                ..identity()
            },
        ] {
            let mut mismatched = Calibration::new(Some(id), json!([saved]));
            mismatched.update(FIRST_ROW, true);
            assert!(mismatched.saved.is_none());
        }
        fit_offset(&mut state);
        state.update(
            PictureSettings {
                widescreen: true,
                ..FIRST_ROW
            },
            true,
        );
        assert!(state.view().stage == Stage::First);
        state.update(FIRST_ROW, false);
        assert!(state.view().stage == Stage::Closed);
        state.update(FIRST_ROW, true);
        fit_offset(&mut state);
        action(&mut state, CANCEL, [0.0; 2]);
        assert_eq!(state.entries, json!([saved]));
        state.entries = json!([other_disc, saved, other_setting, malformed]);
        action(&mut state, RESET, [0.0; 2]);
        assert_eq!(state.entries, json!([other_disc, other_setting]));
        assert!(state.saved.is_none());
    }

    fn report(pointer: Option<Pointer>) -> [u8; 6] {
        let mut remote = Remote::new();
        remote.output(&output::ir_enable_1(true, false));
        remote.output(&output::ir_enable_2(true, false));
        remote.output(&output::write_register([0xB0, 0, 0x33], &[3], false));
        remote.output(&output::mode_report(true, 0x33, false));
        remote.set_input(remote::Input {
            pointer,
            ..Default::default()
        });
        loop {
            let bytes = remote.poll().unwrap();
            if bytes[0] == 0x33 {
                return bytes[6..12].try_into().unwrap();
            }
        }
    }

    fn midpoint(data: [u8; 6]) -> [i32; 2] {
        let dot = |i: usize| {
            assert_ne!(data[i..i + 3], [0xff; 3]);
            [
                i32::from(data[i]) | (i32::from(data[i + 2] & 0x30) << 4),
                i32::from(data[i + 1]) | (i32::from(data[i + 2] & 0xc0) << 2),
            ]
        };
        let [x, y] = dot(0);
        assert_eq!(dot(3), [x + 256, y]);
        [x + 128, y]
    }

    fn guest_cursor(data: [u8; 6]) -> Point {
        use crate::{Config, HardwareConfig, Host, Machine, NullBus, Profile, Stop};

        fn immediate(op: u32, rt: u32, ra: u32, value: u16) -> u32 {
            op << 26 | rt << 21 | ra << 16 | u32::from(value)
        }

        fn add(rt: u32, ra: u32, rb: u32) -> u32 {
            31 << 26 | rt << 21 | ra << 16 | rb << 11 | 266 << 1
        }

        // Decode the two extended IR centres. The guest cursor is in units of 1/3280
        // of the picture, using the first generic row and the fixture's own tip offset.
        let d = immediate;
        let code = [
            d(34, 4, 3, 0),    // lbz r4, left X low
            d(34, 5, 3, 2),    // lbz r5, left X/Y high
            d(28, 5, 6, 0x30), // andi. r6, r5, 0x30
            d(7, 6, 6, 16),    // mulli r6, r6, 16
            add(4, 4, 6),
            d(34, 7, 3, 3), // lbz r7, right X low
            d(34, 8, 3, 5), // lbz r8, right X/Y high
            d(28, 8, 8, 0x30),
            d(7, 8, 8, 16),
            add(7, 7, 8),
            add(4, 4, 7),
            d(8, 4, 4, 1024),  // subfic r4, r4, 2 * centre_x
            d(7, 4, 4, 5),     // account for the midpoint's division by two
            d(14, 4, 4, 1968), // addi r4, r4, 3280 * (0.5 + 0.10)
            d(36, 4, 3, 8),    // stw r4, cursor X
            d(34, 4, 3, 1),    // lbz r4, shared Y low
            d(28, 5, 5, 0xc0),
            d(7, 5, 5, 4),
            add(4, 4, 5),
            d(14, 4, 4, (-210i16) as u16),
            d(7, 4, 4, 10),
            d(14, 4, 4, 1148), // addi r4, r4, 3280 * (0.5 - 0.15)
            d(36, 4, 3, 12),   // stw r4, cursor Y
            0x4800_0000,       // b .
        ];

        struct CursorHost;
        impl Host for CursorHost {}
        let mut guest = Machine::new(
            Config {
                cycles_per_instruction: 1,
                ..Config::new(Profile::Wii)
            },
            NullBus,
        );
        guest.attach_gamecube(HardwareConfig::default(), vec![], Some(0x1000), CursorHost);
        let program: Vec<u8> = code.into_iter().flat_map(u32::to_be_bytes).collect();
        guest.write_physical(0x1000, &program).unwrap();
        guest.write_physical(0x2000, &data).unwrap();
        guest.cpu.pc = 0x1000;
        guest.cpu.gpr[3] = 0x2000;
        assert_eq!(guest.run(96), Stop::Budget);
        let result = guest.ram(0x2008, 8).unwrap();
        std::array::from_fn(|i| {
            f64::from(i32::from_be_bytes(result[i * 4..][..4].try_into().unwrap())) / 3280.0
        })
    }

    #[test]
    fn synthetic_offset_effective_row_and_replay() {
        let mut state = calibration(Value::Null);
        fit_offset(&mut state);
        let mice = [[0.5; 2], [0.95; 2]];
        let preview = mice.map(|mouse| state.pointer(mouse));
        action(&mut state, SAVE, [0.0; 2]);
        let row: PictureRow = serde_json::from_value(state.entries[0].clone()).unwrap();
        assert_pair([row.centre_x, row.centre_y], [544.8, 259.2]);
        assert_pair([row.span_x, row.span_y], [328.0, 328.0]);
        let mut recording = InputRecorder::in_memory();
        for (i, mouse) in mice.into_iter().enumerate() {
            let pointer = state.pointer(mouse);
            assert_eq!(pointer, preview[i]);
            recording.record_remote(
                0,
                i as u64,
                Some(remote::Input {
                    pointer,
                    ..Default::default()
                }),
            );
        }
        let text = recording.to_script();
        assert_eq!(text.matches("picture-extended").count(), 1);
        let desired_midpoints = [[545, 259], [397, 407]];
        for entries in [
            Value::Null,
            state.entries,
            json!([identity().entry(FIRST_ROW.row(), FIRST_ROW)]),
        ] {
            let state = calibration(entries);
            let script = parse_script(&text).unwrap();
            for (i, mouse) in mice.into_iter().enumerate() {
                let replay = script.remote(0, i as u64).unwrap().pointer;
                assert_eq!(report(replay), report(preview[i]));
                let raw = midpoint(report(replay));
                assert_eq!(raw, desired_midpoints[i]);
                assert!(
                    guest_cursor(report(replay))
                        .into_iter()
                        .zip(mouse)
                        .all(|(t, m)| (t - f64::from(m)).abs() < 0.01)
                );
                let uncorrected = guest_cursor(report(Pointer::picture(mouse)));
                assert!(
                    uncorrected
                        .into_iter()
                        .zip(mouse)
                        .all(|(t, m)| (t - f64::from(m)).abs() > 0.01)
                );
            }
            assert_eq!(state.pointer([1.01, 0.95]), None);
        }
        assert_eq!(
            midpoint(report(Pointer::extended_picture([-1.0; 2]))),
            [895, 0]
        );
        assert_eq!(
            midpoint(report(Pointer::extended_picture([2.0; 2]))),
            [128, 702]
        );
    }
    /// Assemble a report consumer which draws the actual reticle into a VI framebuffer.
    fn assembled_reticle(data: [u8; 6]) -> crate::Frame {
        use crate::{Config, Frame, HardwareConfig, Host, Machine, NullBus, Profile, Stop};
        use std::{cell::RefCell, rc::Rc};

        fn d(op: u32, rt: u32, ra: u32, value: i16) -> u32 {
            op << 26 | rt << 21 | ra << 16 | u32::from(value as u16)
        }
        fn x(rd: u32, ra: u32, rb: u32, op: u32) -> u32 {
            31 << 26 | rd << 21 | ra << 16 | rb << 11 | op << 1
        }
        fn load(code: &mut Vec<u32>, register: u32, word: u32) {
            code.push(d(15, register, 0, (word >> 16) as i16));
            code.push(d(24, register, register, word as i16));
        }
        let mut code = vec![
            d(34, 4, 3, 0),
            d(34, 5, 3, 2),
            d(28, 5, 6, 0x30),
            d(7, 6, 6, 16),
            x(4, 4, 6, 266),
            d(34, 7, 3, 3),
            d(34, 8, 3, 5),
            d(28, 8, 8, 0x30),
            d(7, 8, 8, 16),
            x(7, 7, 8, 266),
            x(4, 4, 7, 266), // summed X dots
            d(15, 8, 4, 0x3f80),
            d(36, 8, 3, 16), // unrelated IR-correlated single
            d(8, 4, 4, 1024),
            d(7, 4, 4, 320),
            d(14, 9, 0, 328),
            x(4, 4, 9, 491),
            d(14, 4, 4, 416 - 12), // 0.65 * 640, less the half-width
            21 << 26 | 4 << 21 | 4 << 16 | 30 << 1, // pair-aligned framebuffer X
            d(34, 7, 3, 1),
            d(28, 5, 5, 0xc0),
            d(7, 5, 5, 4),
            x(7, 7, 5, 266),
            d(15, 8, 7, 0x3f80),
            d(36, 8, 3, 20),
            d(14, 7, 7, -210),
            d(7, 7, 7, 384),
            x(7, 7, 9, 491),
            d(14, 7, 7, 264 - 10), // 0.55 * 480, less the half-height
            d(7, 7, 7, 1280),
            d(7, 4, 4, 2),
            x(4, 4, 7, 266),
            d(15, 4, 4, 0x10), // XFB at 0x0010_0000
        ];
        load(&mut code, 5, 0xe080_e080);
        code.push(d(14, 7, 0, 20));
        let row = code.len();
        for offset in (0..24 * 2).step_by(4) {
            code.push(d(36, 5, 4, offset));
        }
        code.extend([d(14, 4, 4, 1280), d(14, 7, 7, -1), d(11, 0, 7, 0)]);
        let offset = ((row as i32 - code.len() as i32) * 4) as u32 & 0xfffc;
        code.push(0x4082_0000 | offset); // bne row
        load(&mut code, 7, 0x0c00_2000);
        for (offset, value) in [
            (4, 429),
            (0x0c, 3 << 16 | 24),
            (0x10, 2 << 16 | 25),
            (0x1c, 0x0010_0000),
            (0x48, 0x2828_0000),
            (0, (480 << 4 | 6) << 16 | 5),
        ] {
            load(&mut code, 4, value);
            code.push(d(36, 4, 7, offset));
        }
        code.push(0x4800_0000);
        struct Display(Rc<RefCell<Option<Frame>>>);
        impl Host for Display {
            fn present(&mut self, frame: Frame) {
                *self.0.borrow_mut() = Some(frame);
            }
            fn yield_requested(&self) -> bool {
                self.0.borrow().is_some()
            }
        }
        let frame = Rc::new(RefCell::new(None));
        let mut guest = Machine::new(
            Config {
                core_hz: 1_350_000,
                cycles_per_instruction: 1,
                ..Config::new(Profile::Wii)
            },
            NullBus,
        );
        guest.attach_gamecube(
            HardwareConfig::default(),
            vec![],
            Some(0x1000),
            Display(frame.clone()),
        );
        let program: Vec<u8> = code.into_iter().flat_map(u32::to_be_bytes).collect();
        guest.write_physical(0x1000, &program).unwrap();
        guest.write_physical(0x2000, &data).unwrap();
        guest.cpu.pc = 0x1000;
        guest.cpu.gpr[3] = 0x2000;
        assert_eq!(guest.run(150_000), Stop::Budget);
        let frame = frame
            .borrow_mut()
            .take()
            .expect("guest presented a reticle");
        assert_eq!([frame.width, frame.height], [640, 480]);
        frame
    }

    #[test]
    fn calibrates_reticle_drawn_by_an_assembled_wii_guest() {
        let mut state = with_manual_entry();
        state.start_auto(0.0).unwrap();
        let mut sent = 0.0;
        for _ in 0..11 {
            let mut input = remote::Input::default();
            state.sample(Some([0.5; 2]), sent, &mut input);
            let frame = assembled_reticle(report(input.pointer));
            let size = [frame.width, frame.height];
            for i in 0..6 {
                let time = sent + 1.51 + f64::from(i) * 0.101;
                assert!(state.wants_frame(time));
                state.observe(time, size, frame.rgb.clone());
            }
            sent += 2.135;
        }
        assert!(
            state.view().stage == Stage::Preview,
            "{}",
            state.view().status
        );
        let Preview { row, aligned, .. } = state.auto.as_ref().unwrap().preview.unwrap();
        assert!(!aligned);
        for (value, target, span) in [
            (row.centre_x, 561.2, 328.0),
            (row.span_x, 328.0, 328.0),
            (row.centre_y, 189.5, 410.0),
            (row.span_y, 410.0, 410.0),
        ] {
            assert!(
                (value - target).abs() <= span * 0.005,
                "{value} vs {target}"
            );
        }
        for desired in [[0.3, 0.6], [0.65, 0.35]] {
            let frame = assembled_reticle(report(state.pointer(desired)));
            let mut bounds = [[frame.width, frame.height], [0; 2]];
            for (index, pixel) in frame.rgb.as_chunks::<3>().0.iter().enumerate() {
                if pixel[0] > 180 && pixel[1] > 180 && pixel[2] > 180 {
                    for (axis, p) in [index % frame.width, index / frame.width]
                        .into_iter()
                        .enumerate()
                    {
                        bounds[0][axis] = bounds[0][axis].min(p);
                        bounds[1][axis] = bounds[1][axis].max(p);
                    }
                }
            }
            for (axis, size) in [frame.width, frame.height].into_iter().enumerate() {
                let centre = (bounds[0][axis] + bounds[1][axis] + 1) as f32 / (2 * size) as f32;
                assert!((centre - desired[axis]).abs() <= 0.01);
            }
        }
    }

    const TEST_SIZE: [usize; 2] = [400, 400];

    fn run_attempt(
        state: &mut Calibration,
        scene: super::super::pointer_auto::tests::Scene,
        receive: impl FnMut(u64, remote::Input),
    ) {
        run_attempt_until(state, scene, |_| false, receive);
    }

    fn run_attempt_until(
        state: &mut Calibration,
        scene: super::super::pointer_auto::tests::Scene,
        interrupt: impl Fn(&Calibration) -> bool,
        mut receive: impl FnMut(u64, remote::Input),
    ) {
        use super::super::pointer_auto::tests::{decode, render};
        let mut elapsed = 0.0;
        let mut field = 0;
        while state.view().stage == Stage::Probing {
            if interrupt(state) {
                return;
            }
            let mut input = remote::Input {
                buttons: remote::Buttons(remote::Buttons::A),
                acceleration: [0.5, 0.5, 0.5],
                ..Default::default()
            };
            state.sample(Some([0.8, 0.9]), elapsed, &mut input);
            assert_eq!(input.buttons.0, 0);
            assert_eq!(input.acceleration, [0.0, 0.0, 1.0]);
            let point = match input.pointer.unwrap() {
                Pointer::Picture { coordinates } => coordinates,
                Pointer::ExtendedPicture {
                    extended_coordinates,
                } => extended_coordinates,
                _ => panic!("probe did not use a picture pointer"),
            };
            receive(field, input);
            let verifying = state
                .auto
                .as_ref()
                .unwrap()
                .attempt
                .as_ref()
                .unwrap()
                .verifying();
            let probe = state.diagnostics().unwrap().probes;
            for i in 0..7 {
                let age = 1.51 + f64::from(i) * 0.101;
                let at = elapsed + age;
                state.tick(at, at);
                if state.wants_frame(at) {
                    let image = render(
                        scene,
                        TEST_SIZE,
                        decode(point, FIRST_ROW.row()),
                        age,
                        probe,
                        verifying,
                    );
                    state.observe(at, TEST_SIZE, image);
                }
            }
            elapsed += 2.135;
            field += 128;
        }
        let mut input = remote::Input::default();
        state.sample(Some([0.45, 0.56]), elapsed, &mut input);
        receive(field, input);
    }

    fn with_manual_entry() -> Calibration {
        let row = PictureRow {
            centre_x: 545.0,
            centre_y: 230.0,
            ..FIRST_ROW.row()
        };
        let mut state = calibration(json!([identity().entry(row, FIRST_ROW)]));
        state.enable_auto(true);
        state.picture_size(TEST_SIZE);
        state.connection(true);
        state
    }

    fn mark_hold(
        state: &mut Calibration,
        scene: super::super::pointer_auto::tests::Scene,
        time: f64,
    ) -> Point {
        use super::super::pointer_auto::tests::{decode, render};

        let mut input = remote::Input {
            buttons: remote::Buttons(remote::Buttons::A | remote::Buttons::B),
            acceleration: [0.5; 3],
            ..Default::default()
        };
        state.tick(time, time);
        state.sample(Some([0.09, 0.72]), time, &mut input);
        assert_eq!(input.buttons.0, 0);
        assert_eq!(input.acceleration, [0.0, 0.0, 1.0]);
        let point = match input.pointer.unwrap() {
            Pointer::Picture { coordinates } => coordinates,
            Pointer::ExtendedPicture {
                extended_coordinates,
            } => extended_coordinates,
            _ => panic!("mark must use effective picture coordinates"),
        };
        let point = decode(point, FIRST_ROW.row());
        for frame in 0..6 {
            let age = 1.51 + f64::from(frame) * 0.101;
            state.tick(time + age, time + age);
            assert!(state.wants_frame(time + age));
            state.observe(
                time + age,
                TEST_SIZE,
                render(scene, TEST_SIZE, point, age, 0, true),
            );
        }
        point
    }

    fn arrow_tip(point: Point, aligned: bool) -> Point {
        let box_centre = if aligned {
            point
        } else {
            [point[0] + 0.15, 0.55 + 0.8 * (point[1] - 0.5)]
        };
        std::array::from_fn(|i| {
            (box_centre[i] * TEST_SIZE[i] as f64).round() / TEST_SIZE[i] as f64 - [0.02, 0.03][i]
        })
    }

    #[test]
    fn tip_mark_verifies_held_out_positions_and_saves_an_ordinary_row() {
        use super::super::pointer_auto::tests::{Scene, decode};
        for scene in [Scene::Arrow, Scene::AlignedArrow] {
            let aligned = matches!(scene, Scene::AlignedArrow);
            let mut state = with_manual_entry();
            let prior = state.entries.clone();
            let prior_pointer = state.pointer([0.5; 2]);
            let mut recording = InputRecorder::in_memory();
            let mut effective = Vec::new();
            let mut record = |field, input: remote::Input| {
                recording.record_remote(0, field, Some(input));
                effective.push((field, input));
            };
            state.start_auto(0.0).unwrap();
            run_attempt(&mut state, scene, &mut record);
            let centre = state.auto.as_ref().unwrap().preview.unwrap().row;
            state.start_mark(30.0).unwrap();
            let probe = mark_hold(&mut state, scene, 30.0);
            assert!(
                state.view().stage == Stage::MarkReady,
                "{}",
                state.view().status
            );
            let picture = state.mark_picture().unwrap().1.to_vec();
            let mut input = remote::Input::default();
            state.sample(Some([0.3, 0.5]), 33.0, &mut input);
            let held = input.pointer;
            record(1800, input);

            state.tick(200.0, 300.0);
            state.sample(Some([0.9, 0.1]), 200.0, &mut input);
            assert_eq!(input.pointer, held);
            record(12_000, input);
            assert!(!state.wants_frame(200.0));
            assert_eq!(state.mark_picture().unwrap().1, picture);
            action(&mut state, MARK_SAMPLE, [-0.01, 0.5]);
            assert!(
                state
                    .action(MARK_SAMPLE, [0.05; 2], |_, _| unreachable!())
                    .is_err()
            );
            assert!(state.view().stage == Stage::MarkReady);
            action(&mut state, SAVE, [0.0; 2]);
            action(&mut state, AUTO_USE, [0.0; 2]);
            assert!(state.view().stage == Stage::MarkReady);

            action(&mut state, MARK_SAMPLE, arrow_tip(probe, aligned));
            assert!(state.view().stage == Stage::Marking);
            // Continue with the distinct wall and guest clocks used during the wait.
            for i in 0..4 {
                let time = 200.0 + f64::from(i) * 2.135;
                let mut input = remote::Input::default();
                state.sample(None, time, &mut input);
                record(12_001 + i as u64 * 128, input);
                let pointer = match input.pointer.unwrap() {
                    Pointer::Picture { coordinates } => coordinates,
                    Pointer::ExtendedPicture {
                        extended_coordinates,
                    } => extended_coordinates,
                    _ => panic!("expected picture probe"),
                };
                for j in 0..6 {
                    let age = 1.51 + f64::from(j) * 0.101;
                    state.tick(time + age, time + age + 100.0);
                    state.observe(
                        time + age,
                        TEST_SIZE,
                        super::super::pointer_auto::tests::render(
                            scene,
                            TEST_SIZE,
                            decode(pointer, FIRST_ROW.row()),
                            age,
                            0,
                            true,
                        ),
                    );
                }
            }
            assert!(
                state.view().stage == Stage::Preview,
                "{}",
                state.view().status
            );
            assert!(state.view().prompt.contains("Verified tip mark included"));
            let preview = state.auto.as_ref().unwrap().preview.unwrap().row;
            assert_eq!(
                [preview.span_x, preview.span_y],
                [centre.span_x, centre.span_y]
            );
            let expected = if aligned {
                [505.44, 220.84]
            } else {
                [554.64, 201.8]
            };
            assert!((preview.centre_x - expected[0]).abs() <= preview.span_x * 0.005);
            assert!((preview.centre_y - expected[1]).abs() <= preview.span_y * 0.005);
            for point in [[0.30, 0.52], [0.64, 0.22], [0.53, 0.72]] {
                let fit = Fit::from_row(preview, FIRST_ROW.row()).unwrap();
                let tip = arrow_tip(decode(fit.apply(point), FIRST_ROW.row()), aligned);
                assert!(
                    tip.into_iter()
                        .zip(point)
                        .all(|(a, b)| (a - f64::from(b)).abs() <= 0.01)
                );
            }
            let mut input = remote::Input::default();
            state.sample(Some([0.5; 2]), 210.0, &mut input);
            record(12_601, input);
            let marked_pointer = input.pointer;
            let replay = parse_script(&recording.to_script()).unwrap();
            for (field, input) in effective {
                let played = replay.remote(0, field).unwrap();
                assert_eq!(report(played.pointer), report(input.pointer));
                assert_eq!(played.buttons, input.buttons);
                assert_eq!(played.acceleration, input.acceleration);
            }
            if aligned {
                action(&mut state, AUTO_USE, [0.0; 2]);
                assert_eq!(state.entries, prior);
                assert_eq!(state.pointer([0.5; 2]), marked_pointer);
                state.connection(false);
                assert_eq!(state.pointer([0.5; 2]), prior_pointer);
            } else {
                action(&mut state, SAVE, [0.0; 2]);
                assert_eq!(state.entries, json!([identity().entry(preview, FIRST_ROW)]));
                assert_eq!(
                    calibration(state.entries.clone()).pointer([0.5; 2]),
                    marked_pointer
                );
            }
        }
    }

    #[test]
    fn cancel_bounds_failure_and_geometry_change_leave_the_saved_row_intact() {
        use super::super::pointer_auto::tests::Scene;
        let mut state = with_manual_entry();
        let saved = state.entries.clone();
        state.start_auto(0.0).unwrap();
        run_attempt(&mut state, Scene::Arrow, |_, _| {});
        let centre = state.pointer([0.5; 2]);
        state.start_mark(30.0).unwrap();
        mark_hold(&mut state, Scene::Arrow, 30.0);
        action(&mut state, MARK_CANCEL, [0.0; 2]);
        assert_eq!(state.pointer([0.5; 2]), centre);
        assert_eq!(state.diagnostics().unwrap().marks_cancelled, 1);

        state.start_mark(35.0).unwrap();
        let probe = mark_hold(&mut state, Scene::Arrow, 35.0);
        let [x, y] = arrow_tip(probe, false);
        action(&mut state, MARK_SAMPLE, [x + 0.02, y + 0.06]);
        assert!(state.view().stage == Stage::Preview);
        assert_eq!(state.pointer([0.5; 2]), centre);
        assert_eq!(
            state.diagnostics().unwrap().marks_rejected["invalid_geometry_or_coefficients"],
            1
        );

        state.start_mark(40.0).unwrap();
        let probe = mark_hold(&mut state, Scene::Arrow, 40.0);
        action(&mut state, MARK_SAMPLE, arrow_tip(probe, false));
        for time in [42.135, 44.270, 46.405] {
            if state.view().stage != Stage::Marking {
                break;
            }
            mark_hold(&mut state, Scene::Missing, time);
        }
        assert!(state.view().stage == Stage::Preview);
        assert_eq!(state.pointer([0.5; 2]), centre);
        assert_eq!(
            state.diagnostics().unwrap().marks_rejected["verification_failure"],
            1
        );

        state.start_mark(50.0).unwrap();
        mark_hold(&mut state, Scene::Arrow, 50.0);
        assert!(state.view().stage == Stage::MarkReady);
        state.picture_size([400, 400]);
        state.picture_size([404, 400]);
        assert!(state.view().stage == Stage::Closed);
        assert_eq!(state.entries, saved);
    }

    /// A title with its own pointer origin that stretches its layout by `GAIN` and draws a hand
    /// whose fingertip, not its centre, is the pointing spot (spec 03c §1, "Sensor height").
    #[test]
    fn a_known_origin_fits_the_gain_and_keeps_the_pointing_spot() {
        const GAIN: Point = [640.0 / 608.0, 1.02];
        const SIZE: [usize; 2] = [640, 456];
        let title = PictureView {
            settings: FIRST_ROW,
            origin: Some(0.2),
            gain: None,
        };
        let tip = |pointer: Option<Pointer>| -> Point {
            let [x, y] = midpoint(report(pointer)).map(f64::from);
            let row = title.row();
            let place = [
                (row.centre_x - x) / row.span_x,
                (y - row.centre_y) / row.span_y,
            ];
            std::array::from_fn(|axis| 0.5 + GAIN[axis] * place[axis])
        };
        let picture = |[x, y]: Point| {
            let mut rgb = vec![42; SIZE[0] * SIZE[1] * 3];
            let left = (x * SIZE[0] as f64).round() as isize - 8;
            let top = (y * SIZE[1] as f64).round() as isize;
            for (index, pixel) in rgb.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                let (x, y) = ((index % SIZE[0]) as isize, (index / SIZE[0]) as isize);
                if (left..left + 38).contains(&x) && (top..top + 50).contains(&y) {
                    *pixel = [245, 92, 35];
                }
            }
            rgb
        };

        let mut state = Calibration::new(Some(identity()), Value::Null);
        state.enable_auto(true);
        state.update(title, true);
        state.connection(true);
        state.picture_size(SIZE);
        let before = tip(state.pointer([0.1, 0.9]));
        assert!((before[0] - 0.1).abs() > 0.015, "{before:?}");
        state.start_auto(0.0).unwrap();
        let mut now = 0.0;
        while state.view().stage == Stage::Probing {
            let mut input = remote::Input::default();
            state.sample(None, now, &mut input);
            for i in 0..7 {
                let at = now + 1.51 + f64::from(i) * 0.101;
                if state.wants_frame(at) {
                    state.observe(at, SIZE, picture(tip(input.pointer)));
                }
            }
            now += 2.2;
        }
        assert!(
            state.view().stage == Stage::Preview,
            "{}",
            state.view().status
        );
        action(&mut state, SAVE, [0.0; 2]);
        // The saved row stands alone: the title's origin is not added to it again.
        let mut reloaded = Calibration::new(Some(identity()), state.entries.clone());
        for origin in [Some(0.2), None] {
            reloaded.update(PictureView { origin, ..title }, true);
            for point in [[0.1, 0.1], [0.9, 0.1], [0.5, 0.5], [0.1, 0.9], [0.9, 0.9]] {
                let found = tip(reloaded.pointer(point));
                for axis in 0..2 {
                    assert!(
                        (found[axis] - f64::from(point[axis])).abs() < 0.005,
                        "{point:?} {found:?}"
                    );
                }
            }
        }

        // The manual session starts from the title's own mapping too, so it reaches the bottom.
        let mut manual = Calibration::new(Some(identity()), Value::Null);
        manual.update(title, true);
        action(&mut manual, START, [0.0; 2]);
        assert_eq!(manual.pointer([0.3, 0.95]), title.mouse([0.3, 0.95]));
        for target in [[0.25; 2], [0.75; 2]] {
            let sample = std::array::from_fn(|axis| 0.5 + (target[axis] - 0.5) / GAIN[axis]);
            action(&mut manual, SAMPLE, sample);
        }
        assert!(manual.view().stage == Stage::Preview);
        let [x, y] = tip(manual.pointer([0.9, 0.9]));
        assert!(
            (x - 0.9).abs() < 0.005 && (y - 0.9).abs() < 0.005,
            "{x} {y}"
        );
    }

    #[test]
    fn automatic_preview_outcomes_and_persistence() {
        use super::super::pointer_auto::tests::Scene;
        let mut state = with_manual_entry();
        let prior = state.entries.clone();
        let saved_pointer = state.pointer([0.5; 2]);

        state.start_auto(0.0).unwrap();
        run_attempt(&mut state, Scene::Offset, |_, _| {});
        assert!(state.view().stage == Stage::Preview);
        assert_eq!(state.view().target, Some([0.5; 2]));
        let preview = state.pointer([0.5; 2]);
        assert_ne!(preview, saved_pointer);
        let observed = state.diagnostics().unwrap().observations_taken;
        assert!(!state.wants_frame(41.0));
        assert_eq!(state.diagnostics().unwrap().observations_taken, observed);

        assert!(
            state
                .action(SAVE, [0.0; 2], |_, _| Err("storage failure".into()))
                .is_err()
        );
        assert!(state.view().stage == Stage::Preview);
        assert_eq!(state.entries, prior);
        action(&mut state, CANCEL, [0.0; 2]);
        assert_eq!(state.entries, prior);
        assert_eq!(state.pointer([0.5; 2]), saved_pointer);

        state.start_auto(0.0).unwrap();
        run_attempt(&mut state, Scene::Offset, |_, _| {});
        state.start_auto(0.0).unwrap();
        assert!(state.view().stage == Stage::Probing);
        assert_eq!(state.diagnostics().unwrap().preview_retried, 1);
        run_attempt(&mut state, Scene::Offset, |field, input| {
            if field == 0 {
                assert_eq!(input.pointer, Pointer::picture([0.2, 0.22]));
            }
        });
        action(&mut state, SAVE, [0.0; 2]);
        assert_eq!(state.entries.as_array().unwrap().len(), 1);
        assert_ne!(state.entries, prior);
        assert_eq!(state.view().mapping, "Saved");
        let reloaded = calibration(state.entries.clone());
        assert_eq!(report(reloaded.pointer([0.5; 2])), report(preview));
        assert_eq!(state.diagnostics().unwrap().preview_saved, 1);
    }

    #[test]
    fn one_press_calibrates_saves_and_can_be_undone() {
        use super::super::pointer_auto::{NOTICE_SECONDS, tests::Scene};
        let mut state = with_manual_entry();
        let prior = state.entries.clone();
        let before = state.pointer([0.5; 2]);
        let persist = |old: &Value, update: &dyn Fn(&Value) -> Value| Ok(update(old));
        assert!(state.diagnostics().is_none());
        assert!(state.view().auto_available);

        // The notice comes first; the pointer moves only after it.
        state.announce_auto(0.0).unwrap();
        state.tick(0.0, NOTICE_SECONDS - 0.1);
        assert!(state.view().stage == Stage::Probing);
        assert!(!state.observing.load(Ordering::Relaxed));
        assert!(state.diagnostics().is_none());
        state.tick(0.0, NOTICE_SECONDS);
        assert!(state.observing.load(Ordering::Relaxed));
        run_attempt(&mut state, Scene::Offset, |_, _| {});
        state.save_fit(persist);
        state.tick(41.0, 0.0);
        assert!(!state.observing.load(Ordering::Relaxed));
        assert!(state.view().stage == Stage::Saved);
        assert!(!state.view().blocks());
        assert_eq!(state.view().mapping, "Saved");
        assert_ne!(state.entries, prior);
        let fitted = state.pointer([0.5; 2]);
        assert_ne!(fitted, before);
        action(&mut state, UNDO, [0.0; 2]);
        assert!(state.view().stage == Stage::Closed);
        assert_eq!(state.entries, prior);
        assert_eq!(state.pointer([0.5; 2]), before);

        // Without storage the fit holds for the run, and Undo still drops it.
        state.start_auto(0.0).unwrap();
        run_attempt(&mut state, Scene::Offset, |_, _| {});
        state.save_fit(|_, _| Err("storage failure".into()));
        assert!(state.view().stage == Stage::Saved);
        assert_eq!(state.entries, prior);
        assert_eq!(state.pointer([0.5; 2]), fitted);
        action(&mut state, UNDO, [0.0; 2]);
        assert_eq!(state.pointer([0.5; 2]), before);

        // Only a fit that followed some positions leaves a cursor to mark.
        for (scene, markable) in [
            (Scene::HoverButtonMisplaced, false),
            (Scene::LateMisplaced, true),
        ] {
            state.start_auto(0.0).unwrap();
            run_attempt(&mut state, scene, |_, _| {});
            state.save_fit(persist);
            assert!(state.view().stage == Stage::Failed);
            assert_eq!(state.view().markable, markable);
            assert_eq!(state.start_mark(0.0).is_ok(), markable);
            action(&mut state, CANCEL, [0.0; 2]);
            assert!(state.view().stage == Stage::Closed);
            assert_eq!(state.entries, prior);
        }
    }

    #[test]
    fn automatic_fit_lifetime_and_camera_power() {
        use super::super::pointer_auto::tests::Scene;
        let mut state = with_manual_entry();
        let prior = state.entries.clone();
        let ordinary = state.pointer([0.5; 2]);
        state.start_auto(0.0).unwrap();
        run_attempt(&mut state, Scene::Offset, |_, _| {});
        let corrected = state.pointer([0.5; 2]);
        // A tip mark can still save an attempt that failed; using it ends the failure.
        state.auto.as_mut().unwrap().failed = Some(Failure::Geometry);
        action(&mut state, AUTO_USE, [0.0; 2]);
        assert!(state.view().stage == Stage::Closed);
        assert_eq!(state.view().mapping, "Automatic for this run");
        let mut remote = Remote::new();
        remote.output(&output::write_register([0xB0, 0, 0x33], &[3], false));
        remote.output(&output::mode_report(true, 0x33, false));
        for on in [true, false, true] {
            remote.output(&output::ir_enable_1(on, false));
            remote.output(&output::ir_enable_2(on, false));
            remote.set_input(remote::Input {
                pointer: state.pointer([0.5; 2]),
                ..Default::default()
            });
            let bytes = std::iter::from_fn(|| remote.poll())
                .find(|bytes| bytes[0] == 0x33)
                .expect("continuous IR report");
            assert_eq!(
                &bytes[6..12],
                &if on { report(corrected) } else { [0xff; 6] }
            );
            assert_eq!(state.pointer([0.5; 2]), corrected);
        }
        state.connection(false);
        state.connection(true);
        assert_eq!(state.pointer([0.5; 2]), ordinary);
        for action_id in [START, AUTO_CLEAR] {
            state.start_auto(0.0).unwrap();
            run_attempt(&mut state, Scene::Offset, |_, _| {});
            action(&mut state, AUTO_USE, [0.0; 2]);
            action(&mut state, action_id, [0.0; 2]);
            action(&mut state, CANCEL, [0.0; 2]);
            assert_eq!(state.view().mapping, "Saved");
            assert_eq!(state.entries, prior);
        }
    }

    #[test]
    fn automatic_sessions_invalidate_with_input_settings_and_picture_geometry() {
        use super::super::pointer_auto::tests::Scene;
        let invalidators: [fn(&mut Calibration); 6] = [
            |state| state.update(FIRST_ROW, false),
            |state| {
                state.update(
                    PictureSettings {
                        bar_above: true,
                        ..FIRST_ROW
                    },
                    true,
                )
            },
            |state| {
                state.update(
                    PictureSettings {
                        widescreen: true,
                        ..FIRST_ROW
                    },
                    true,
                )
            },
            |state| {
                state.picture_size([400, 400]);
                state.picture_size([500, 600]);
            },
            |state| state.connection(false),
            Calibration::invalidate_auto,
        ];
        for invalidate in invalidators {
            for phase in 0..3 {
                let mut state = with_manual_entry();
                let prior = state.entries.clone();
                let saved_pointer = state.pointer([0.5; 2]);
                state.start_auto(0.0).unwrap();
                if phase >= 1 {
                    run_attempt(&mut state, Scene::Offset, |_, _| {});
                }
                if phase == 2 {
                    action(&mut state, AUTO_USE, [0.0; 2]);
                }
                invalidate(&mut state);
                assert!(state.view().stage == Stage::Closed && !state.view().run_fit);
                state.update(FIRST_ROW, true);
                assert_eq!(state.pointer([0.5; 2]), saved_pointer);
                assert_eq!(state.entries, prior);
            }
        }
    }

    #[test]
    fn cancelling_during_training_verification_and_preview_restores_prior_input() {
        use super::super::pointer_auto::tests::Scene;
        for phase in 0..3 {
            let mut state = with_manual_entry();
            let expected = state.pointer([0.5; 2]);
            let prior = state.entries.clone();
            state.start_auto(0.0).unwrap();
            run_attempt_until(
                &mut state,
                Scene::Offset,
                |state| match phase {
                    0 => state.diagnostics().unwrap().probes >= 1,
                    1 => state
                        .auto
                        .as_ref()
                        .unwrap()
                        .attempt
                        .as_ref()
                        .unwrap()
                        .verifying(),
                    _ => false,
                },
                |_, _| {},
            );
            action(&mut state, CANCEL, [0.0; 2]);
            let stats = state.diagnostics().unwrap();
            assert_eq!(stats.cancellations, 1);
            assert_eq!(stats.preview_cancelled, u64::from(phase == 2));
            assert_eq!(state.pointer([0.5; 2]), expected);
            assert_eq!(state.entries, prior);
            assert!(state.view().stage == Stage::Closed);
        }
    }

    #[test]
    fn unavailable_observer_and_recorded_probe_delivery() {
        use super::super::pointer_auto::tests::Scene;
        let mut state = with_manual_entry();
        state.enable_auto(false);
        state.start_auto(0.0).unwrap();
        assert!(state.view().stage == Stage::Failed);
        assert_eq!(
            state.diagnostics().unwrap().fallbacks["unavailable_frames"],
            1
        );
        assert_eq!(state.diagnostics().unwrap().observations_taken, 0);

        for scene in [Scene::Offset, Scene::Missing] {
            let mut state = with_manual_entry();
            let mut recorder = InputRecorder::in_memory();
            let mut delivered = Vec::new();
            state.start_auto(0.0).unwrap();
            run_attempt(&mut state, scene, |field, input| {
                recorder.record_remote(0, field, Some(input));
                delivered.push((field, input, report(input.pointer)));
            });
            let replay = parse_script(&recorder.to_script()).unwrap();
            for (field, input, bytes) in delivered {
                let played = replay.remote(0, field).unwrap();
                assert_eq!(played.buttons, input.buttons);
                assert_eq!(played.acceleration, input.acceleration);
                assert_eq!(report(played.pointer), bytes);
                assert_eq!(guest_cursor(report(played.pointer)), guest_cursor(bytes));
            }
        }
    }
}
