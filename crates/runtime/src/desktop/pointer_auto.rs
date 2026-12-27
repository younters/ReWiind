//! The picture observer has no access to the machine or to guest input state.
use super::pointer_calibration::{Fit, Point};
use alchemii_wii::remote::PictureRow;
use serde::Serialize;
use std::collections::BTreeMap;

mod picture;
use picture::{Bounds, Pose, Reference, Region, Still, close, consensus, matching, pose_regions};

// Train away from the picture edges, with two opportunities for an isolated Y move.
const TRAINING: [Point; 7] = [
    [0.20, 0.22],
    [0.67, 0.22],
    [0.67, 0.70],
    [0.39, 0.43],
    [0.20, 0.54],
    [0.20, 0.22],
    [0.50, 0.53],
];
const VERIFICATION: [Point; 4] = [[0.11, 0.12], [0.89, 0.25], [0.26, 0.93], [0.78, 0.58]];
const STORAGE: usize = 32 * 1024 * 1024;
const RESERVED_BYTES_PER_SAMPLE: usize = 78;
#[cfg(target_arch = "wasm32")]
pub(super) const MAX_PIXELS: usize = STORAGE / RESERVED_BYTES_PER_SAMPLE;
const SETTLE: f64 = 0.005;
const VERIFY: f64 = 0.01;

/// Shown over the game before the pointer moves, and for how long, in seconds.
pub(super) const NOTICE: &str = "The game's pointer now moves by itself for about 25 seconds. Keep a screen open that shows it. Any press stops it.";
pub(super) const NOTICE_SECONDS: f64 = 2.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Unavailable,
    Budget,
    NoCursor,
    Unstable,
    Ambiguous,
    Geometry,
    Residual,
    Verification,
    Invalidated,
}

impl Failure {
    pub fn message(self) -> &'static str {
        match self {
            Self::Unavailable => "No usable presentation frames for automatic calibration.",
            Self::Budget => "Automatic calibration ran out of time or observation space.",
            Self::NoCursor => "No consistent moving cursor was found.",
            Self::Unstable => "The cursor did not settle.",
            Self::Ambiguous => "More than one cursor mapping followed the probes.",
            Self::Geometry => "The cursor mapping is outside the calibration bounds.",
            Self::Residual => "The cursor motion did not match a linear pointer fit.",
            Self::Verification => "The cursor did not match the held-out positions.",
            Self::Invalidated => "Input, settings or picture size changed during calibration.",
        }
    }
}

#[derive(Default, Serialize)]
pub(super) struct Diagnostics {
    pub attempts: u64,
    pub observations_taken: u64,
    pub observations_skipped: u64,
    pub probes: u64,
    pub discarded: BTreeMap<&'static str, u64>,
    pub training_accepted: u64,
    pub verification_accepted: u64,
    pub fit_rounds: u64,
    pub verified: u64,
    pub already_aligned: u64,
    pub marks_requested: u64,
    pub marks_verified: u64,
    pub marks_cancelled: u64,
    pub marks_rejected: BTreeMap<&'static str, u64>,
    pub marked_verification_error: Option<Point>,
    pub preview_saved: u64,
    pub preview_used: u64,
    pub preview_retried: u64,
    pub preview_cancelled: u64,
    pub cancellations: u64,
    pub fallbacks: BTreeMap<&'static str, u64>,
    pub hover_entries: u64,
    pub training_hover_entries: u64,
    pub elapsed_seconds: f64,
    pub emulated_seconds: f64,
    pub peak_observation_bytes: usize,
    pub box_size: Option<Point>,
    pub training_error: Option<Point>,
    pub verification_error: Option<Point>,
}

impl Diagnostics {
    pub fn fallback(&mut self, reason: Failure) {
        *self.fallbacks.entry(reason.key()).or_default() += 1;
    }
}

impl Failure {
    fn key(self) -> &'static str {
        match self {
            Failure::Unavailable => "unavailable_frames",
            Failure::Budget => "budget",
            Failure::NoCursor => "no_cursor",
            Failure::Unstable => "unstable_cursor",
            Failure::Ambiguous => "ambiguous_cursor",
            Failure::Geometry => "invalid_geometry_or_coefficients",
            Failure::Residual => "training_residual",
            Failure::Verification => "verification_failure",
            Failure::Invalidated => "input_or_settings",
        }
    }
}

impl Diagnostics {
    fn discard(&mut self, reason: &'static str) {
        *self.discarded.entry(reason).or_default() += 1;
    }
}

#[derive(Default)]
struct Hold {
    sent: Option<f64>,
    pose: Option<Pose>,
}

struct Candidate {
    fit: Fit,
    row: PictureRow,
    aligned: bool,
    template: Region,
    still: Option<Still>,
    parts: Vec<Region>,
    bounds: Bounds,
    samples: usize,
    residual: Point,
}

#[derive(Clone, Copy)]
struct VerifiedPose {
    desired: Point,
    bounds: Bounds,
}

pub(super) enum MarkError {
    OutsideBox,
    Geometry,
}

enum Mark {
    Reacquire(VerifiedPose),
    Aim {
        pose: VerifiedPose,
        picture: Vec<u8>,
        paused: [f64; 2],
    },
    Verify {
        row: PictureRow,
        fit: Fit,
        offset: Point,
        positions: [Point; 4],
    },
}

pub(super) struct Attempt {
    generic: PictureRow,
    started_wall: f64,
    started_guest: Option<f64>,
    index: usize,
    size: Option<[usize; 2]>,
    poses: Vec<(usize, Pose)>,
    hold: Hold,
    references: Vec<Reference>,
    background: Vec<[u8; 4]>,
    candidate: Option<Candidate>,
    hovering: bool,
    verified: Vec<VerifiedPose>,
    used_positions: Vec<Point>,
    mark: Option<Mark>,
    clock: [f64; 2],
    separation: Option<Point>,
    separated: bool,
}

impl Attempt {
    pub fn new(generic: PictureRow, wall: f64, stats: &mut Diagnostics) -> Self {
        stats.attempts += 1;
        stats.box_size = None;
        stats.training_error = None;
        stats.verification_error = None;
        Self {
            generic,
            started_wall: wall,
            started_guest: None,
            index: 0,
            size: None,
            poses: Vec::new(),
            hold: Hold::default(),
            references: Vec::new(),
            background: Vec::new(),
            candidate: None,
            hovering: false,
            verified: Vec::new(),
            used_positions: Vec::new(),
            mark: None,
            clock: [0.0, wall],
            separation: None,
            separated: false,
        }
    }

    pub fn verifying(&self) -> bool {
        self.candidate.is_some()
    }

    pub fn probe(&mut self, guest: f64, stats: &mut Diagnostics) -> [f32; 2] {
        self.started_guest.get_or_insert(guest);
        let point = self.current_probe();
        if self.hold.sent.is_none() && self.mark_picture().is_none() {
            self.hold.sent = Some(guest);
            stats.probes += 1;
            if self.separation.is_none() && self.verifying() {
                if let Some(Mark::Verify { positions, .. }) = &self.mark {
                    self.used_positions.push(positions[self.index]);
                } else if self.mark.is_none() {
                    self.used_positions.push(VERIFICATION[self.index]);
                }
            }
            self.used_positions.push(point.map(f64::from));
            let hover = point.iter().any(|p| !(0.05..=0.95).contains(p));
            if hover && !self.hovering {
                stats.hover_entries += 1;
                stats.training_hover_entries += u64::from(!self.verifying());
            }
            self.hovering = hover;
        }
        point
    }

    fn current_probe(&self) -> [f32; 2] {
        if let Some(probe) = self.separation {
            return probe.map(|v| v as f32);
        }
        let Some(candidate) = &self.candidate else {
            return TRAINING[self.index].map(|v| v as f32);
        };
        let (fit, desired) = match &self.mark {
            Some(Mark::Reacquire(pose) | Mark::Aim { pose, .. }) => (candidate.fit, pose.desired),
            Some(Mark::Verify { fit, positions, .. }) => (*fit, positions[self.index]),
            None => (candidate.fit, VERIFICATION[self.index]),
        };
        fit.apply(desired.map(|v| v as f32))
    }

    pub fn start_mark(&mut self, wall: f64, stats: &mut Diagnostics) {
        let pose = *self
            .verified
            .iter()
            .min_by(|a, b| distance(a.desired, [0.5; 2]).total_cmp(&distance(b.desired, [0.5; 2])))
            .expect("centre verification completed");
        self.started_wall = wall;
        self.started_guest = None;
        self.hold = Hold::default();
        self.mark = Some(Mark::Reacquire(pose));
        self.separated = false;
        self.separation = None;
        stats.marks_requested += 1;
        stats.marked_verification_error = None;
    }

    pub fn end_mark(&mut self, failure: Option<Failure>, stats: &mut Diagnostics) {
        self.hold = Hold::default();
        self.mark = None;
        self.separation = None;
        if let Some(reason) = failure {
            *stats.marks_rejected.entry(reason.key()).or_default() += 1;
        }
    }

    /// Whether the cursor was found and followed at least one verification position.
    pub fn markable(&self) -> bool {
        self.candidate.is_some() && !self.verified.is_empty()
    }

    pub fn marking(&self) -> bool {
        self.mark.is_some()
    }

    pub fn verifying_tip(&self) -> bool {
        matches!(self.mark, Some(Mark::Verify { .. }))
    }

    pub fn mark_picture(&self) -> Option<([usize; 2], &[u8])> {
        let Some(Mark::Aim { picture, .. }) = &self.mark else {
            return None;
        };
        Some((self.size?, picture))
    }

    pub fn mark_tip(&mut self, point: Point) -> Result<(), MarkError> {
        let Some(Mark::Aim { pose, paused, .. }) = &self.mark else {
            return Ok(());
        };
        if !point
            .into_iter()
            .all(|coordinate| (0.0..=1.0).contains(&coordinate))
        {
            return Ok(());
        }
        let bounds = pose.bounds;
        let size = self.size.ok_or(MarkError::Geometry)?;
        let centre = bounds.centre(size);
        let extent = bounds.extent(size);
        let offset = std::array::from_fn(|i| point[i] - centre[i]);
        if (0..2).any(|i| offset[i].abs() > extent[i] * 0.5 + 1e-12) {
            return Err(MarkError::OutsideBox);
        }

        let mut fit = self.candidate.as_ref().ok_or(MarkError::Geometry)?.fit;
        for (i, offset) in offset.into_iter().enumerate() {
            fit.offset[i] -= fit.gain[i] * offset;
        }
        let row = bounded_row(fit, self.generic).map_err(|_| MarkError::Geometry)?;
        let positions =
            marked_positions(offset, extent, &self.used_positions).ok_or(MarkError::Geometry)?;
        self.started_guest = self
            .started_guest
            .map(|start| start + self.clock[0] - paused[0]);
        self.started_wall += self.clock[1] - paused[1];
        self.index = 0;
        self.hold = Hold::default();
        self.separated = false;
        self.mark = Some(Mark::Verify {
            row,
            fit,
            offset,
            positions,
        });
        Ok(())
    }

    pub fn tick(&mut self, guest: f64, wall: f64, stats: &mut Diagnostics) -> Result<(), Failure> {
        self.clock = [guest, wall];
        if self.mark_picture().is_some() {
            return Ok(());
        }
        stats.elapsed_seconds = (wall - self.started_wall).max(0.0);
        stats.emulated_seconds = self
            .started_guest
            .map_or(0.0, |start| (guest - start).max(0.0));
        if stats.elapsed_seconds >= 45.0 || stats.emulated_seconds >= 36.0 {
            return Err(if self.poses.is_empty() && self.candidate.is_none() {
                Failure::Unavailable
            } else {
                Failure::Budget
            });
        }
        if self.hold.sent.is_some_and(|sent| guest - sent > 4.1) {
            stats.discard("unavailable_frames");
            return Err(Failure::Unavailable);
        }
        Ok(())
    }

    pub fn wants_frame(&self, guest: f64) -> bool {
        self.mark_picture().is_none()
            && self.hold.sent.is_some_and(|sent| guest - sent >= 1.5)
            && self
                .hold
                .pose
                .as_ref()
                .and_then(Pose::last_time)
                .is_none_or(|last| guest > last)
    }

    pub fn observe(
        &mut self,
        guest: f64,
        size: [usize; 2],
        rgb: Vec<u8>,
        stats: &mut Diagnostics,
    ) -> Result<Option<(PictureRow, bool)>, Failure> {
        if !self.wants_frame(guest) {
            stats.observations_skipped += 1;
            return Ok(None);
        }
        if self.size.replace(size).is_some_and(|old| old != size) {
            return Err(Failure::Invalidated);
        }
        let area = size[0].saturating_mul(size[1]);
        // Reserve for references, contrast planes, component queues, templates,
        // the incoming picture, and the first picture of each hold.
        let reserved = area.saturating_mul(RESERVED_BYTES_PER_SAMPLE);
        if area == 0 || rgb.len() != area.saturating_mul(3) || reserved >= STORAGE {
            return Err(Failure::Unavailable);
        }
        let retained = self
            .poses
            .iter()
            .map(|(_, pose)| pose.delta_bytes())
            .sum::<usize>();
        let holds_left = if self.verifying() {
            1
        } else {
            TRAINING.len() - self.index
        };
        let quota = STORAGE.saturating_sub(reserved + retained) / holds_left;
        let pose = self.hold.pose.get_or_insert_with(|| Pose::new(rgb.clone()));
        let (taken, skipped, used) = pose.push(guest, &rgb, quota);
        stats.observations_taken += taken;
        stats.observations_skipped += skipped;
        stats.peak_observation_bytes = stats.peak_observation_bytes.max(reserved + retained + used);
        let age = guest - self.hold.sent.expect("observation follows a probe");
        if age < 2.0 || !pose.covers_window(guest) {
            if age >= 4.0 {
                stats.discard("unavailable_frames");
                return Err(Failure::Unavailable);
            }
            return Ok(None);
        }
        // Retry a short window for a moving or changing compact foreground.
        // A stationary silhouette can still qualify at the end of the hold.
        if age < 2.8 && pose.changing_compact_region(size) {
            return Ok(None);
        }
        let pose = self
            .hold
            .pose
            .take()
            .expect("completed hold contains a pose");
        self.hold = Hold::default();
        if self.verifying() {
            self.verify(pose, size, stats)
        } else {
            self.poses.push((self.index, pose));
            self.index += 1;
            if self.index == TRAINING.len() {
                self.train(size, stats)?;
            }
            Ok(None)
        }
    }

    fn train(&mut self, size: [usize; 2], stats: &mut Diagnostics) -> Result<(), Failure> {
        let area = size[0] * size[1];
        let references: Vec<_> = self
            .poses
            .iter()
            .map(|(i, pose)| Reference {
                probe: TRAINING[*i],
                pixels: pose.reference(),
            })
            .collect();
        self.background = consensus(&references, area);
        let mut regions = Vec::new();
        for (index, pose) in &self.poses {
            regions.push(pose_regions(
                pose,
                TRAINING[*index],
                &references,
                &self.background,
                size,
            )?);
        }
        self.references = references;
        stats.fit_rounds += 1;
        let mut accepted: Option<Candidate> = None;
        let mut failure = Failure::NoCursor;
        for template in &regions[0] {
            let first = template.bounds.centre(size);
            for horizontal in regions[1]
                .iter()
                .filter(|region| matching(template, region, size))
            {
                let second = horizontal.bounds.centre(size);
                if (first[1] - second[1]).abs() > 0.015 || second[0] <= first[0] {
                    continue;
                }
                let verticals = [(2, second, 1), (4, first, 0)];
                for (index, origin, previous) in verticals {
                    for vertical in regions[index]
                        .iter()
                        .filter(|region| matching(template, region, size))
                    {
                        let point = vertical.bounds.centre(size);
                        if (origin[0] - point[0]).abs() > 0.015 || point[1] <= origin[1] {
                            continue;
                        }
                        let slopes = [
                            (second[0] - first[0]) / (TRAINING[1][0] - TRAINING[0][0]),
                            (point[1] - origin[1]) / (TRAINING[index][1] - TRAINING[previous][1]),
                        ];
                        let fit = match candidate(
                            template,
                            first,
                            slopes,
                            &regions,
                            size,
                            self.generic,
                        ) {
                            Ok(fit) => fit,
                            Err(reason @ (Failure::Geometry | Failure::Residual)) => {
                                failure = reason;
                                continue;
                            }
                            Err(_) => continue,
                        };
                        if let Some(previous) = &accepted {
                            let includes = |whole: &Candidate, other: &Candidate| {
                                whole.parts.iter().any(|part| {
                                    close(
                                        part.bounds.centre(size),
                                        other.template.bounds.centre(size),
                                        SETTLE,
                                    ) && matching(part, &other.template, size)
                                })
                            };
                            if includes(previous, &fit) {
                                continue;
                            }
                            if !includes(&fit, previous) {
                                if VERIFICATION.into_iter().any(|point| {
                                    let point = point.map(|value| value as f32);
                                    let expected = previous.fit.apply(point);
                                    let actual = fit.fit.apply(point);
                                    !close(expected.map(f64::from), actual.map(f64::from), VERIFY)
                                }) {
                                    return Err(Failure::Ambiguous);
                                }
                                continue;
                            }
                        }
                        accepted = Some(fit);
                    }
                }
            }
        }
        if accepted.is_none()
            && failure == Failure::NoCursor
            && self.poses.iter().any(|(_, pose)| pose.changed())
            && regions.iter().all(Vec::is_empty)
            && self
                .poses
                .iter()
                .all(|(_, pose)| pose.moving().into_iter().filter(|p| *p).count() < area / 20)
        {
            failure = Failure::Unstable;
        }
        if failure == Failure::Unstable {
            for _ in 0..self.poses.len() {
                stats.discard("unstable_cursor");
            }
        }
        let mut fit = accepted.ok_or(failure)?;
        stats.training_accepted += fit.samples as u64;
        for _ in fit.samples..TRAINING.len() {
            stats.discard("cursor_changed_size_or_image");
        }
        stats.training_error = Some(fit.residual);
        stats.box_size = Some(fit.bounds.extent(size));
        let mut pictures = self.poses.drain(..);
        if let Some((_, first)) = pictures.next() {
            // The fit places the whole box; the image is of its body.
            let body = fit.template.bounds.centre(size);
            let whole = fit.bounds.centre(size);
            let others = pictures.map(|(index, pose)| {
                let centre = std::array::from_fn(|axis| {
                    0.5 + (TRAINING[index][axis] - 0.5 - fit.fit.offset[axis]) / fit.fit.gain[axis]
                        + body[axis]
                        - whole[axis]
                });
                (pose.last_picture(), centre)
            });
            fit.still = Still::new(
                &fit.template,
                &first.last_picture(),
                &self.background,
                others,
                size,
                VERIFY,
            );
        }
        self.index = 0;
        self.candidate = Some(fit);
        Ok(())
    }

    fn verify(
        &mut self,
        pose: Pose,
        size: [usize; 2],
        stats: &mut Diagnostics,
    ) -> Result<Option<(PictureRow, bool)>, Failure> {
        if let Some(probe) = self.separation.take() {
            self.references.push(Reference {
                probe,
                pixels: pose.reference(),
            });
            return Ok(None);
        }
        let candidate = self.candidate.as_ref().expect("candidate was selected");
        let probe = self.current_probe().map(f64::from);
        let (expected, offset) = match &self.mark {
            Some(Mark::Reacquire(previous)) => (previous.bounds.centre(size), [0.0; 2]),
            Some(Mark::Verify {
                positions, offset, ..
            }) => (positions[self.index], *offset),
            _ => (VERIFICATION[self.index], [0.0; 2]),
        };
        let centre = std::array::from_fn(|axis| expected[axis] - offset[axis]);
        let regions = pose_regions(&pose, probe, &self.references, &self.background, size)
            .map_err(|_| Failure::Verification)?;
        let slopes = candidate.fit.gain.map(|gain| gain.recip());
        let bounds = regions
            .iter()
            .filter(|region| {
                matching(&candidate.template, region, size)
                    && clear_comparison(region, probe, slopes, size)
            })
            .filter_map(|body| {
                let mut bounds = body.bounds;
                for part in &candidate.parts {
                    let part = matching_part(
                        &candidate.template,
                        part,
                        body,
                        &regions,
                        probe,
                        slopes,
                        size,
                    )?;
                    bounds = bounds.union(part.bounds);
                }
                (bounds.compact(size)
                    && close(bounds.extent(size), candidate.bounds.extent(size), SETTLE))
                .then_some(bounds)
            })
            .min_by(|a, b| {
                distance(a.centre(size), centre).total_cmp(&distance(b.centre(size), centre))
            })
            .filter(|bounds| close(bounds.centre(size), centre, VERIFY))
            .or_else(|| {
                // A highlight behind the cursor can join its outline. Its own
                // image still shows where it is.
                let body = candidate.template.bounds.centre(size);
                let whole = candidate.bounds.centre(size);
                let centre = std::array::from_fn(|i| centre[i] + body[i] - whole[i]);
                let still = candidate.still.as_ref()?;
                let shift = still.find(&pose, &self.background, centre, size, VERIFY)?;
                candidate
                    .bounds
                    .moved(shift)
                    .filter(|bounds| bounds.compact(size))
            });
        let Some(bounds) = bounds else {
            if !self.separated && self.references.len() < 12 {
                self.separated = true;
                let extent = candidate.bounds.extent(size);
                let mut neighbour = probe;
                // Use the shortest safely disjoint move. A larger move is more
                // likely to leave the highlighted target.
                let axis = usize::from(
                    extent[1] * candidate.fit.gain[1] < extent[0] * candidate.fit.gain[0],
                );
                let step = (extent[axis] + 0.012) * candidate.fit.gain[axis];
                neighbour[axis] += if probe[axis] < 0.5 { step } else { -step };
                if neighbour
                    .into_iter()
                    .all(|value| (0.05..=0.95).contains(&value))
                {
                    self.separation = Some(neighbour);
                    return Ok(None);
                }
            }
            return Err(Failure::Verification);
        };
        let measured = bounds.centre(size);
        self.separated = false;
        if let Some(Mark::Reacquire(previous)) = self.mark {
            if !close(measured, centre, SETTLE)
                || !close(bounds.extent(size), previous.bounds.extent(size), SETTLE)
            {
                return Err(Failure::Verification);
            }
            self.mark = Some(Mark::Aim {
                pose: VerifiedPose {
                    desired: previous.desired,
                    bounds,
                },
                picture: pose.last_picture(),
                paused: self.clock,
            });
            return Ok(None);
        }
        let error: Point = std::array::from_fn(|i| (measured[i] + offset[i] - expected[i]).abs());
        let maximum = if self.marking() {
            &mut stats.marked_verification_error
        } else {
            &mut stats.verification_error
        };
        let previous = maximum.unwrap_or_default();
        *maximum = Some(std::array::from_fn(|i| error[i].max(previous[i])));
        stats.verification_accepted += 1;
        self.index += 1;
        if let Some(Mark::Verify { row, .. }) = self.mark {
            return Ok((self.index == 4).then_some((row, false)));
        }
        self.verified.push(VerifiedPose {
            desired: expected,
            bounds,
        });
        Ok((self.index == VERIFICATION.len()).then_some((candidate.row, candidate.aligned)))
    }
}

fn distance(a: Point, b: Point) -> f64 {
    (a[0] - b[0]).abs().max((a[1] - b[1]).abs())
}

fn clear_comparison(region: &Region, probe: Point, slopes: Point, size: [usize; 2]) -> bool {
    let extent = region.bounds.extent(size);
    region
        .comparisons
        .iter()
        .any(|other| (0..2).any(|i| ((other[i] - probe[i]) * slopes[i]).abs() >= extent[i]))
}

fn matching_part<'a>(
    template: &Region,
    part: &Region,
    body: &Region,
    regions: &'a [Region],
    probe: Point,
    slopes: Point,
    size: [usize; 2],
) -> Option<&'a Region> {
    let expected = std::array::from_fn(|i| {
        part.bounds.centre(size)[i] + body.bounds.centre(size)[i] - template.bounds.centre(size)[i]
    });
    regions.iter().find(|region| {
        body.bounds.disjoint(region.bounds)
            && close(region.bounds.centre(size), expected, SETTLE)
            && matching(part, region, size)
            && clear_comparison(region, probe, slopes, size)
    })
}

fn candidate(
    template: &Region,
    first: Point,
    slopes: Point,
    regions: &[Vec<Region>],
    size: [usize; 2],
    generic: PictureRow,
) -> Result<Candidate, Failure> {
    let mut bodies = Vec::new();
    for (index, regions) in regions.iter().enumerate() {
        let probe = TRAINING[index];
        let predicted = std::array::from_fn(|axis| {
            first[axis] + slopes[axis] * (probe[axis] - TRAINING[0][axis])
        });
        let found = regions
            .iter()
            .filter(|region| {
                matching(template, region, size) && clear_comparison(region, probe, slopes, size)
            })
            .min_by(|a, b| {
                distance(a.bounds.centre(size), predicted)
                    .total_cmp(&distance(b.bounds.centre(size), predicted))
            });
        if let Some(region) = found {
            bodies.push((index, probe, region));
        }
    }
    if bodies.len() < 5 {
        return Err(Failure::NoCursor);
    }
    // A detached shadow or indicator belongs to the cursor when it stays at
    // the same relative location over every accepted movement of the body.
    let parts: Vec<_> = regions[0]
        .iter()
        .filter(|part| {
            template.bounds.disjoint(part.bounds)
                && template.bounds.contains_nearby(part.bounds)
                && bodies.iter().all(|&(i, probe, body)| {
                    matching_part(template, part, body, &regions[i], probe, slopes, size).is_some()
                })
        })
        .cloned()
        .collect();
    let bounds = parts
        .iter()
        .fold(template.bounds, |bounds, part| bounds.union(part.bounds));
    let mut samples = Vec::new();
    for (i, probe, body) in bodies {
        let whole = parts.iter().fold(body.bounds, |bounds, part| {
            let part = matching_part(template, part, body, &regions[i], probe, slopes, size)
                .expect("component qualified at every accepted pose");
            bounds.union(part.bounds)
        });
        if whole.compact(size) && close(whole.extent(size), bounds.extent(size), SETTLE) {
            samples.push((i, probe, whole.centre(size)));
        }
    }
    let has_move = |axis: usize| {
        samples.windows(2).any(|pair| {
            let [(_, a, _), (_, b, _)] = [pair[0], pair[1]];
            a[1 - axis] == b[1 - axis] && (a[axis] - b[axis]).abs() >= 0.1
        })
    };
    let revisit = samples
        .iter()
        .find(|(i, _, _)| *i == 0)
        .zip(samples.iter().find(|(i, _, _)| *i == 5));
    if samples.len() < 5 || !(0..2).all(has_move) || revisit.is_none() {
        return Err(Failure::NoCursor);
    }
    // The repeated probe is a required sample. Only reject a stationary region when
    // the probe actually moved, as happens with a highlight jumping between fixed items.
    for (i, (_, probe, position)) in samples.iter().enumerate() {
        if samples[..i].iter().any(|(_, earlier, previous)| {
            (0..2).any(|axis| {
                (probe[axis] - earlier[axis]).abs() >= 0.02
                    && (position[axis] - previous[axis]).abs() < SETTLE
            })
        }) {
            return Err(Failure::NoCursor);
        }
    }
    let ((_, _, first), (_, _, again)) = revisit.ok_or(Failure::NoCursor)?;
    if !close(*first, *again, SETTLE) {
        return Err(Failure::Residual);
    }
    let mut fit = Fit {
        gain: [1.0; 2],
        offset: [0.0; 2],
    };
    let mut residual = [0.0_f64; 2];
    for axis in 0..2 {
        let mut distinct: Vec<_> = samples.iter().map(|(_, input, _)| input[axis]).collect();
        distinct.sort_by(f64::total_cmp);
        distinct.dedup();
        if distinct.len() < 3 {
            return Err(Failure::NoCursor);
        }
        let range = samples
            .iter()
            .map(|(_, _, p)| p[axis])
            .fold([1.0_f64, 0.0_f64], |[low, high], value| {
                [low.min(value), high.max(value)]
            });
        if range[1] - range[0] < 0.25 {
            return Err(Failure::Residual);
        }
        let mean = |input: bool| {
            samples
                .iter()
                .map(|(_, u, p)| if input { u[axis] } else { p[axis] })
                .sum::<f64>()
                / samples.len() as f64
        };
        let (u, p) = (mean(true), mean(false));
        let covariance = samples
            .iter()
            .map(|(_, a, b)| (a[axis] - u) * (b[axis] - p))
            .sum::<f64>();
        let variance = samples
            .iter()
            .map(|(_, _, b)| (b[axis] - p).powi(2))
            .sum::<f64>();
        fit.gain[axis] = covariance / variance;
        fit.offset[axis] = u - 0.5 - fit.gain[axis] * (p - 0.5);
        for (_, input, measured) in &samples {
            let predicted = 0.5 + (input[axis] - 0.5 - fit.offset[axis]) / fit.gain[axis];
            residual[axis] = residual[axis].max((predicted - measured[axis]).abs());
        }
    }
    let aligned = samples.iter().all(|(_, u, p)| close(*u, *p, VERIFY));
    if aligned {
        fit = Fit {
            gain: [1.0; 2],
            offset: [0.0; 2],
        };
    } else if residual.into_iter().any(|error| error > SETTLE) {
        return Err(Failure::Residual);
    }
    let row = bounded_row(fit, generic)?;
    Ok(Candidate {
        fit,
        row,
        aligned,
        samples: samples.len(),
        residual,
        template: template.clone(),
        still: None,
        parts,
        bounds,
    })
}

fn bounded_row(fit: Fit, generic: PictureRow) -> Result<PictureRow, Failure> {
    let row = fit
        .validate()
        .ok_or(Failure::Geometry)?
        .effective_row(generic);
    for edge in [-0.45, 0.45] {
        let x = (row.centre_x + edge * row.span_x).round();
        let y = (row.centre_y + edge * row.span_y).round();
        if x <= 128.0 || x >= 895.0 || y <= 0.0 || y >= 767.0 {
            return Err(Failure::Geometry);
        }
    }
    Ok(row)
}

fn marked_positions(offset: Point, extent: Point, used: &[Point]) -> Option<[Point; 4]> {
    let mut points = [[0.0; 2]; 4];
    for (i, point) in points.iter_mut().enumerate() {
        // Try alternate positions within each edge band to keep every mark fresh.
        *point = (0..512).find_map(|step| {
            const INSETS: [f64; 11] = [
                0.145, 0.146, 0.147, 0.148, 0.149, 0.15, 0.144, 0.143, 0.142, 0.141, 0.14,
            ];
            let edge = INSETS[step % INSETS.len()];
            let shift = step as f64 * 0.00025;
            let candidate = match i {
                0 => [edge, edge - (step / INSETS.len()) as f64 * 0.0002],
                1 => [1.0 - edge, 0.25 + shift],
                2 => [0.32 + shift, 1.0 - edge],
                _ => [0.75 + shift, 0.65 + shift],
            };
            ((0..2).all(|axis| {
                let centre = candidate[axis] - offset[axis];
                let half = extent[axis] * 0.5;
                (half..=1.0 - half).contains(&centre)
            }) && TRAINING
                .iter()
                .chain(used)
                .all(|&old| !close(candidate, old, 0.0001)))
            .then_some(candidate)
        })?;
    }
    Some(points)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use alchemii_wii::remote::PictureSettings;

    const SIZE: [usize; 2] = [400, 400];

    #[derive(Clone, Copy, Debug)]
    pub(crate) enum Scene {
        Offset,
        Aligned,
        Arrow,
        AlignedArrow,
        Interior,
        Halo,
        InteriorAmbiguous,
        InteriorResidual,
        Adjacent,
        Snapping,
        AdjacentHighlightOnly,
        SmallHoverTargets,
        HoverButton,
        HoverButtonMisplaced,
        LateMisplaced,
        PulsingBackground,
        Shadow,
        DetachedShadow,
        SizeChange,
        Rasterized,
        Animated,
        Filtered,
        Missing,
        Ambiguous,
        Highlight,
        Camera,
        NeverSettled,
        Clamped,
        Invalid,
        CannotVerify,
        ChangeDuringTraining,
        ChangeDuringVerification,
    }

    fn paint(point: Point, size: [usize; 2], pixels: &mut [u8], colour: [u8; 3], arrow: bool) {
        let origin =
            std::array::from_fn::<_, 2, _>(|i| (point[i] * size[i] as f64).round() as isize);
        let half = std::array::from_fn::<_, 2, _>(|i| {
            (size[i] as f64 * if arrow && i == 1 { 0.03 } else { 0.02 }).round() as isize
        });
        for y in 0..2 * half[1] {
            for x in 0..2 * half[0] {
                if arrow && x * (2 * half[1] - 1) > y * (2 * half[0] - 1) {
                    continue;
                }
                let [x, y] = [origin[0] + x - half[0], origin[1] + y - half[1]];
                if x < 0 || y < 0 || x >= size[0] as isize || y >= size[1] as isize {
                    continue;
                }
                let i = (y as usize * size[0] + x as usize) * 3;
                pixels[i..i + 3].copy_from_slice(&colour);
            }
        }
    }

    pub(crate) fn render(
        scene: Scene,
        size: [usize; 2],
        point: Point,
        age: f64,
        probe: u64,
        verifying: bool,
    ) -> Vec<u8> {
        let changed = match scene {
            Scene::ChangeDuringTraining => probe >= 5,
            Scene::ChangeDuringVerification => verifying,
            _ => false,
        };
        let background = if matches!(scene, Scene::PulsingBackground) {
            40 + 27 * probe as u8
        } else if changed {
            110
        } else {
            42
        };
        let mut rgb = vec![background; size[0] * size[1] * 3];
        let mut cursor = if matches!(
            scene,
            Scene::Aligned | Scene::AlignedArrow | Scene::CannotVerify
        ) {
            point
        } else if changed {
            [point[0] + 0.03, point[1] + 0.11]
        } else {
            [point[0] + 0.15, 0.55 + (point[1] - 0.5) * 0.8]
        };
        // A fixed fractional raster phase per pose changes edge coverage and colour.
        let colour = if matches!(scene, Scene::Rasterized) && probe.is_multiple_of(2) {
            [230, 107, 42]
        } else {
            [245, 92, 35]
        };
        match scene {
            Scene::Missing => return rgb,
            Scene::Camera => {
                let offset = ((point[0] + point[1]) * 114.0) as usize;
                for (index, pixel) in rgb.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                    pixel.fill(((index % size[0] + offset) % 12 * 20) as u8);
                }
                return rgb;
            }
            Scene::Animated => {
                let phase = (age * 10.0) as u8;
                for pixel in rgb[..size[0] * 30 * 3].as_chunks_mut::<3>().0 {
                    pixel.fill(20 * (phase % 8));
                }
            }
            Scene::Filtered => {
                let lag = if age < 2.28 {
                    0.022 * (18.0 * age).sin()
                } else {
                    0.0
                };
                cursor[0] += lag;
                cursor[1] -= lag;
            }
            Scene::Ambiguous => {
                paint(
                    [point[0] - 0.09, point[1]],
                    size,
                    &mut rgb,
                    [245, 92, 35],
                    false,
                );
            }
            Scene::NeverSettled => {
                cursor[0] += 0.04 * (20.0 * age).sin();
            }
            Scene::Highlight => {
                cursor = [
                    if point[0] < 0.5 { 0.25 } else { 0.75 },
                    if point[1] < 0.5 { 0.25 } else { 0.75 },
                ];
            }
            Scene::Clamped => {
                cursor[0] = cursor[0].min(0.72);
            }
            Scene::CannotVerify => {
                cursor[0] = cursor[0].max(0.15);
            }
            Scene::Invalid => {
                cursor[0] = 0.83 + (point[0] - 0.5) * 0.55;
            }
            Scene::Interior
            | Scene::Halo
            | Scene::InteriorAmbiguous
            | Scene::InteriorResidual
            | Scene::Adjacent
            | Scene::Snapping
            | Scene::AdjacentHighlightOnly => {
                if matches!(scene, Scene::Adjacent | Scene::AdjacentHighlightOnly)
                    && (0.37..=0.65).contains(&point[0])
                    && (0.41..=0.56).contains(&point[1])
                {
                    for y in (size[1] * 503 / 1000)..(size[1] * 570 / 1000) {
                        let begin = (y * size[0] + size[0] * 51 / 100) * 3;
                        let end = (y * size[0] + size[0] * 81 / 100) * 3;
                        rgb[begin..end].fill(130);
                    }
                }
                if matches!(scene, Scene::Snapping) {
                    let snapped = [
                        0.15 + (point[0] * 7.0).floor() * 0.12,
                        0.20 + (point[1] * 5.0).floor() * 0.15,
                    ];
                    paint(snapped, size, &mut rgb, [130; 3], false);
                    return rgb;
                }
                if matches!(scene, Scene::AdjacentHighlightOnly) {
                    if point[0] < 0.37 || point[0] > 0.65 {
                        paint(
                            [if point[0] < 0.37 { 0.23 } else { 0.76 }, 0.3],
                            size,
                            &mut rgb,
                            [130; 3],
                            false,
                        );
                    }
                    return rgb;
                }
                if matches!(scene, Scene::InteriorAmbiguous) {
                    outline(
                        [point[0] - 0.09, point[1]],
                        size,
                        &mut rgb,
                        age,
                        probe,
                        false,
                    );
                }
                if matches!(scene, Scene::InteriorResidual) {
                    cursor[1] += if probe == 4 || probe == 7 { 0.035 } else { 0.0 };
                }
                outline(
                    cursor,
                    size,
                    &mut rgb,
                    age,
                    probe,
                    matches!(scene, Scene::Halo),
                );
                return rgb;
            }
            Scene::HoverButton | Scene::HoverButtonMisplaced => {
                // A button under the first verification position, larger than the
                // separation move, lights up while the cursor is on it.
                let button = |v: f64| (0.03..0.23).contains(&v);
                if cursor.into_iter().all(button) {
                    for y in size[1] * 3 / 100..size[1] * 23 / 100 {
                        let left = (y * size[0] + size[0] * 3 / 100) * 3;
                        let right = (y * size[0] + size[0] * 23 / 100) * 3;
                        rgb[left..right].fill(130);
                    }
                    if matches!(scene, Scene::HoverButtonMisplaced) {
                        cursor[0] += 0.025;
                    }
                }
            }
            Scene::LateMisplaced if verifying && point[1] > 0.9 => cursor[0] += 0.025,
            Scene::SmallHoverTargets => {
                // Each hit area is narrower than a cursor footprint. Its
                // visible highlight touches the cursor across the entire area.
                if let Some(&target) = TRAINING.iter().find(|&&target| close(target, point, 0.008))
                {
                    let x = ((target[0] + 0.15) * size[0] as f64).round() as usize;
                    let y = ((0.55 + 0.8 * (target[1] - 0.5)) * size[1] as f64).round() as usize;
                    for row in y.saturating_sub(4)..(y + 4).min(size[1]) {
                        let left = x.saturating_sub(40);
                        let right = (x + 40).min(size[0]);
                        rgb[(row * size[0] + left) * 3..(row * size[0] + right) * 3].fill(130);
                    }
                }
            }
            Scene::SizeChange | Scene::Rasterized
                if probe == 7 || (matches!(scene, Scene::Rasterized) && probe == 3) =>
            {
                paint([cursor[0] + 0.02, cursor[1]], size, &mut rgb, colour, false);
            }
            Scene::DetachedShadow => {
                let x = ((cursor[0] + 0.0325) * size[0] as f64).round() as usize;
                let y = (cursor[1] * size[1] as f64).round() as usize;
                for row in y.saturating_sub(12)..(y + 12).min(size[1]) {
                    for column in x.saturating_sub(4)..(x + 4).min(size[0]) {
                        let i = (row * size[0] + column) * 3;
                        rgb[i..i + 3].copy_from_slice(&[235, 135, 85]);
                    }
                }
            }
            Scene::Shadow => {
                paint(
                    [cursor[0] + 0.01, cursor[1] + 0.01],
                    size,
                    &mut rgb,
                    [15, 15, 15],
                    false,
                );
            }
            _ => {}
        }
        paint(
            cursor,
            size,
            &mut rgb,
            colour,
            matches!(scene, Scene::Arrow | Scene::AlignedArrow),
        );
        rgb
    }

    fn outline(point: Point, size: [usize; 2], rgb: &mut [u8], age: f64, probe: u64, halo: bool) {
        let centre =
            std::array::from_fn::<_, 2, _>(|i| (point[i] * size[i] as f64).round() as isize);
        let half = std::array::from_fn::<_, 2, _>(|i| (size[i] as f64 * 0.02).round() as isize);
        let frame = (age * 60.0).round() as u64;
        let flare = (frame + probe * 9) % 30 < 4;
        let halo = if !halo {
            0
        } else if flare {
            3
        } else {
            1
        };
        let edge = if (frame + probe).is_multiple_of(2) {
            [220, 170, 70]
        } else {
            [255, 80, 220]
        };
        let fill = match (frame + probe) % 3 {
            0 => None,
            1 => Some([180, 70, 150]),
            _ => Some([70, 230, 100]),
        };
        for y in -half[1] - halo..half[1] + halo {
            for x in -half[0] - halo..half[0] + halo {
                let [px, py] = [centre[0] + x, centre[1] + y];
                if px < 0 || py < 0 || px >= size[0] as isize || py >= size[1] as isize {
                    continue;
                }
                let border = x <= -half[0] || x >= half[0] - 1 || y <= -half[1] || y >= half[1] - 1;
                if let Some(colour) = if border { Some(edge) } else { fill } {
                    let i = (py as usize * size[0] + px as usize) * 3;
                    rgb[i..i + 3].copy_from_slice(&colour);
                }
            }
        }
    }

    pub(crate) fn decode(point: [f32; 2], generic: PictureRow) -> Point {
        // The guest only receives the integer dot positions, so include the quantization
        // from performing the existing midpoint projection and inverting the generic row.
        let x = (generic.centre_x + (0.5 - f64::from(point[0])) * generic.span_x).round();
        let y = (generic.centre_y + (f64::from(point[1]) - 0.5) * generic.span_y).round();
        [
            0.5 + (generic.centre_x - x) / generic.span_x,
            0.5 + (y - generic.centre_y) / generic.span_y,
        ]
    }

    fn run(
        scene: Scene,
        size: [usize; 2],
        generic: PictureRow,
    ) -> (Result<(PictureRow, bool), Failure>, Diagnostics) {
        let mut stats = Diagnostics::default();
        let mut run = || {
            let mut attempt = Attempt::new(generic, 0.0, &mut stats);
            let mut sent = 0.0;
            let interval = if matches!(
                scene,
                Scene::Halo
                    | Scene::Interior
                    | Scene::InteriorAmbiguous
                    | Scene::InteriorResidual
                    | Scene::Adjacent
            ) {
                1.0 / 60.0
            } else {
                0.101
            };
            for sample in 0..(46.0 / interval) as u32 {
                let time = f64::from(sample) * interval;
                attempt.tick(time, time, &mut stats)?;
                let issued = stats.probes;
                let probe = decode(attempt.probe(time, &mut stats), generic);
                if issued != stats.probes {
                    sent = time;
                }
                if attempt.wants_frame(time) {
                    let rgb = render(
                        scene,
                        size,
                        probe,
                        time - sent,
                        stats.probes,
                        attempt.verifying(),
                    );
                    if let Some(result) = attempt.observe(time, size, rgb, &mut stats)? {
                        return Ok(result);
                    }
                }
            }
            Err(Failure::Budget)
        };
        let outcome = run();
        (outcome, stats)
    }

    #[test]
    fn fit_all_generic_rows_and_verify_unused_points() {
        for bar_above in [false, true] {
            for widescreen in [false, true] {
                let generic = PictureSettings {
                    bar_above,
                    widescreen,
                }
                .row();
                for size in [SIZE, [640, 480]] {
                    let (result, stats) = run(Scene::Offset, size, generic);
                    let (row, aligned) = result.unwrap();
                    assert!(!aligned);
                    let target = Fit {
                        gain: [1.0, 1.25],
                        offset: [-0.15, -0.0625],
                    }
                    .effective_row(generic);
                    let measured = [row.centre_x, row.span_x, row.centre_y, row.span_y];
                    for (index, (measured, expected)) in measured
                        .into_iter()
                        .zip([
                            target.centre_x,
                            target.span_x,
                            target.centre_y,
                            target.span_y,
                        ])
                        .enumerate()
                    {
                        let span = if index < 2 {
                            target.span_x
                        } else {
                            target.span_y
                        };
                        assert!(
                            (measured - expected).abs() <= span * 0.005,
                            "{measured} vs {expected}"
                        );
                    }
                    let fit = Fit::from_row(row, generic).unwrap();
                    for desired in [[0.26, 0.40], [0.70, 0.55], [0.48, 0.80]] {
                        let [x, y] = decode(fit.apply(desired.map(|axis| axis as f32)), generic);
                        assert!(close([x + 0.15, 0.55 + (y - 0.5) * 0.8], desired, VERIFY));
                    }
                    assert_eq!(stats.training_hover_entries, 0);
                    assert_eq!(stats.training_accepted, 7);
                    assert_eq!(stats.verification_accepted, 4);
                    assert_eq!(stats.probes, 11);
                    assert_eq!(stats.fit_rounds, 1);
                    assert!(
                        stats.emulated_seconds <= 36.0 && stats.peak_observation_bytes <= STORAGE
                    );
                }
            }
        }
    }

    #[test]
    fn asymmetric_cursor_initially_uses_box_centre() {
        let generic = PictureSettings::default().row();
        let (result, stats) = run(Scene::Arrow, SIZE, generic);
        let (row, aligned) = result.unwrap();
        assert!(!aligned);
        assert_eq!(stats.box_size, Some([0.04, 0.06]));
        let fit = Fit::from_row(row, generic).unwrap();
        let [x, y] = decode(fit.apply([0.53, 0.38]), generic);
        let tip = [x + 0.13, 0.52 + (y - 0.5) * 0.8];
        assert!(close(tip, [0.51, 0.35], 0.005));
    }

    #[test]
    fn diagonal_outline_fills_four_connected_holes() {
        let mut pixels = vec![None; 25];
        for (x, y) in [
            (2, 0),
            (1, 1),
            (3, 1),
            (0, 2),
            (4, 2),
            (1, 3),
            (3, 3),
            (2, 4),
        ] {
            pixels[y * 5 + x] = Some([255; 3]);
        }
        picture::fill_holes(&mut pixels, 5);
        assert!(pixels[12].is_some());
        assert!(pixels[0].is_none());
        assert!(pixels[24].is_none());
    }

    #[test]
    fn persistent_silhouettes_with_flare_and_touching_highlight() {
        let generic = PictureSettings::default().row();
        for scene in [Scene::Interior, Scene::Halo, Scene::Adjacent] {
            let (result, stats) = run(scene, SIZE, generic);
            let (row, aligned) = result.unwrap_or_else(|failure| panic!("{scene:?}: {failure:?}"));
            assert!(!aligned);
            assert!(close(stats.verification_error.unwrap(), [0.0; 2], VERIFY));
            let expected_extent = if matches!(scene, Scene::Halo) {
                0.045
            } else {
                0.04
            };
            assert_eq!(stats.box_size, Some([expected_extent; 2]));
            assert_eq!(stats.training_accepted, 7);
            assert!((row.centre_x - 561.2).abs() <= 328.0 * SETTLE);
            assert!((row.centre_y - 189.5).abs() <= 410.0 * SETTLE);
            let fit = Fit::from_row(row, generic).unwrap();
            for desired in [[0.26, 0.40], [0.70, 0.55], [0.48, 0.80]] {
                let [x, y] = decode(fit.apply(desired.map(|axis| axis as f32)), generic);
                assert!(close([x + 0.15, 0.55 + (y - 0.5) * 0.8], desired, VERIFY));
            }
        }
    }

    #[test]
    fn verifies_the_cursor_on_a_highlighted_button() {
        let generic = PictureSettings::default().row();
        let (result, stats) = run(Scene::HoverButton, SIZE, generic);
        assert!(result.is_ok_and(|(_, aligned)| !aligned), "{result:?}");
        assert_eq!(stats.verification_accepted, 4);
        assert_eq!(
            run(Scene::HoverButtonMisplaced, SIZE, generic).0,
            Err(Failure::Verification)
        );
    }

    #[test]
    fn rejects_ambiguous_or_invalid_silhouette_and_snapping_highlights() {
        let generic = PictureSettings::default().row();
        for (scene, failures) in [
            (Scene::InteriorAmbiguous, &[Failure::Ambiguous][..]),
            (Scene::InteriorResidual, &[Failure::Residual][..]),
            (
                Scene::AdjacentHighlightOnly,
                &[Failure::NoCursor, Failure::Residual, Failure::Verification][..],
            ),
            (
                Scene::Snapping,
                &[Failure::NoCursor, Failure::Residual, Failure::Verification][..],
            ),
            (
                Scene::SmallHoverTargets,
                &[Failure::NoCursor, Failure::Residual, Failure::Verification][..],
            ),
            (
                Scene::PulsingBackground,
                &[Failure::NoCursor, Failure::Unstable][..],
            ),
        ] {
            let (result, _) = run(scene, SIZE, generic);
            assert!(
                result.is_err_and(|failure| failures.contains(&failure)),
                "{scene:?}: {result:?}"
            );
        }
    }

    #[test]
    fn supports_aligned_filtered_animated_and_shadowed_cursors() {
        let generic = PictureSettings::default().row();
        assert_eq!(run(Scene::Aligned, SIZE, generic).0, Ok((generic, true)));
        for scene in [
            Scene::Filtered,
            Scene::Animated,
            Scene::Shadow,
            Scene::SizeChange,
        ] {
            let (result, stats) = run(scene, SIZE, generic);
            assert!(!result.unwrap().1);
            assert!(close(stats.verification_error.unwrap(), [0.0; 2], VERIFY));
            if matches!(scene, Scene::SizeChange) {
                assert_eq!(stats.discarded["cursor_changed_size_or_image"], 1);
            }
        }
    }

    #[test]
    fn includes_a_detached_rigid_part_in_the_box() {
        let (result, stats) = run(
            Scene::DetachedShadow,
            SIZE,
            PictureSettings::default().row(),
        );
        assert!(result.is_ok(), "{result:?}");
        let [width, height] = stats.box_size.unwrap();
        assert!((width - 0.0625).abs() < 0.003);
        assert!((height - 0.06).abs() < 0.003);
    }

    #[test]
    fn matches_rasterized_sprite_with_five_accepted_poses() {
        let (result, stats) = run(Scene::Rasterized, SIZE, PictureSettings::default().row());
        assert!(result.is_ok());
        assert_eq!(stats.training_accepted, 5);
        assert_eq!(stats.discarded["cursor_changed_size_or_image"], 2);
        assert_eq!(stats.verification_accepted, 4);
    }

    #[test]
    fn picture_failures_leave_no_fit() {
        let generic = PictureSettings::default().row();
        for (scene, reason) in [
            (Scene::Missing, Failure::NoCursor),
            (Scene::Ambiguous, Failure::Ambiguous),
            (Scene::Highlight, Failure::NoCursor),
            (Scene::Camera, Failure::NoCursor),
            (Scene::NeverSettled, Failure::Unstable),
            (Scene::Clamped, Failure::Residual),
            (Scene::Invalid, Failure::Geometry),
            (Scene::CannotVerify, Failure::Verification),
            (Scene::ChangeDuringTraining, Failure::Residual),
            (Scene::ChangeDuringVerification, Failure::Verification),
        ] {
            let (result, stats) = run(scene, SIZE, generic);
            assert_eq!(result, Err(reason), "{scene:?}");
            assert!(stats.elapsed_seconds < 45.0 && stats.emulated_seconds < 36.0);
        }
    }
}
