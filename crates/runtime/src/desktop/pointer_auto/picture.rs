//! Guest-picture comparisons and persistent footprints.
use super::{Failure, Point, SETTLE, distance};
use std::collections::{BTreeMap, VecDeque};

pub(super) struct Pose {
    rgb: Vec<u8>,
    frames: VecDeque<Frame>,
}

const BLOCK_BYTES: usize = 3 * 8192;

struct Frame {
    time: f64,
    packed: Vec<Box<[u8]>>,
    // Each run points into the concatenated samples changed from the first
    // picture. Most changes are contiguous on a scanline.
    runs: Vec<Run>,
    colours: Vec<[u8; 3]>,
}

struct Run {
    sample: u32,
    start: u32,
}

impl Frame {
    fn changes(&self) -> impl Iterator<Item = (usize, [u8; 3])> {
        self.runs.iter().enumerate().flat_map(|(i, run)| {
            self.colours[run.start as usize..self.end(i)]
                .iter()
                .copied()
                .enumerate()
                .map(move |(j, colour)| (run.sample as usize + j, colour))
        })
    }

    fn end(&self, run: usize) -> usize {
        self.runs
            .get(run + 1)
            .map_or(self.colours.len(), |next| next.start as usize)
    }

    fn colour(&self, index: usize, base: [u8; 3]) -> [u8; 3] {
        let index = index as u32;
        let Some(i) = self
            .runs
            .partition_point(|run| run.sample <= index)
            .checked_sub(1)
        else {
            return base;
        };
        let run = &self.runs[i];
        let offset = (run.start + index - run.sample) as usize;
        if offset < self.end(i) {
            self.colours[offset]
        } else {
            base
        }
    }

    fn unpack(&self, block: usize, base: &[u8]) -> Vec<u8> {
        let mut rgb =
            miniz_oxide::inflate::decompress_to_vec_with_limit(&self.packed[block], base.len())
                .expect("calibration frame was compressed in memory");
        for (value, &base) in rgb.iter_mut().zip(base) {
            *value = value.wrapping_add(base);
        }
        rgb
    }

    fn for_each_change(&self, base: &[u8], mut visit: impl FnMut(usize, [u8; 3])) {
        if self.packed.is_empty() {
            for (index, colour) in self.changes() {
                visit(index, colour);
            }
        } else {
            for (block, base) in base.chunks(BLOCK_BYTES).enumerate() {
                let rgb = self.unpack(block, base);
                for (i, (&colour, old)) in rgb
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .zip(base.as_chunks::<3>().0)
                    .enumerate()
                {
                    if &colour != old {
                        visit(block * (BLOCK_BYTES / 3) + i, colour);
                    }
                }
            }
        }
    }

    fn bytes(&self) -> usize {
        self.colours.capacity() * 3
            + self.runs.capacity() * std::mem::size_of::<Run>()
            + self.packed.capacity() * std::mem::size_of::<Box<[u8]>>()
            + self.packed.iter().map(|block| block.len()).sum::<usize>()
    }
}

impl Pose {
    pub(super) fn last_picture(&self) -> Vec<u8> {
        let mut rgb = self.rgb.clone();
        self.frames
            .back()
            .expect("capture contains an initial frame")
            .for_each_change(&self.rgb, |index, colour| {
                rgb[index * 3..][..3].copy_from_slice(&colour);
            });
        rgb
    }

    fn packed_blocks(&self, base: &[u8], block: usize) -> Vec<Option<Vec<u8>>> {
        self.frames
            .iter()
            .map(|frame| (!frame.packed.is_empty()).then(|| frame.unpack(block, base)))
            .collect()
    }

    fn sample_colours(
        &self,
        index: usize,
        base: &[u8],
        local: usize,
        packed: &[Option<Vec<u8>>],
    ) -> impl Iterator<Item = [u8; 3]> {
        let base = base[local * 3..][..3]
            .try_into()
            .expect("fixed-width slice");
        self.frames.iter().zip(packed).map(move |(frame, rgb)| {
            rgb.as_ref().map_or_else(
                || frame.colour(index, base),
                |rgb| rgb[local * 3..][..3].try_into().expect("fixed-width slice"),
            )
        })
    }

    pub(super) fn moving(&self) -> Vec<bool> {
        if self.frames.iter().all(|frame| frame.packed.is_empty()) {
            let mut moving = vec![false; self.rgb.len() / 3];
            let last = self
                .frames
                .back()
                .expect("capture contains an initial frame");
            for frame in &self.frames {
                for (index, colour) in frame.changes() {
                    let base = self.rgb[index * 3..][..3]
                        .try_into()
                        .expect("fixed-width slice");
                    moving[index] |= !same_colour(&last.colour(index, base), &colour);
                }
            }
            for (index, colour) in last.changes() {
                let base = self.rgb[index * 3..][..3]
                    .try_into()
                    .expect("fixed-width slice");
                moving[index] |= self
                    .frames
                    .iter()
                    .any(|frame| !same_colour(&frame.colour(index, base), &colour));
            }
            return moving;
        }
        let last = self.last_picture();
        let mut moving = vec![false; self.rgb.len() / 3];
        let mut unchanged = vec![false; self.rgb.len() / 3];
        for frame in &self.frames {
            // An unchanged sample can differ from the last frame only at one
            // of the positions changed in the last frame.
            unchanged.fill(true);
            frame.for_each_change(&self.rgb, |index, colour| {
                unchanged[index] = false;
                moving[index] |= !same_colour(&last[index * 3..][..3], &colour);
            });
            for (index, (&last, base)) in last
                .as_chunks::<3>()
                .0
                .iter()
                .zip(self.rgb.as_chunks::<3>().0)
                .enumerate()
            {
                moving[index] |= unchanged[index] && !same_colour(&last, base);
            }
        }
        moving
    }

    pub(super) fn reference(&self) -> Vec<[u8; 4]> {
        let mut reference: Vec<_> = self
            .rgb
            .as_chunks::<3>()
            .0
            .iter()
            .map(|&[r, g, b]| [r, g, b, 1])
            .collect();
        let dense = self.dense();
        if !dense {
            for frame in &self.frames {
                for (index, _) in frame.changes() {
                    reference[index][3] = 2;
                }
            }
        }
        let mut colours = Vec::with_capacity(self.frames.len());
        let mut channel = Vec::with_capacity(self.frames.len());
        for (block, (base, pixels)) in self
            .rgb
            .chunks(BLOCK_BYTES)
            .zip(reference.chunks_mut(BLOCK_BYTES / 3))
            .enumerate()
        {
            let packed = self.packed_blocks(base, block);
            for (local, pixel) in pixels.iter_mut().enumerate() {
                if !dense && pixel[3] != 2 {
                    continue;
                }
                let index = block * (BLOCK_BYTES / 3) + local;
                colours.clear();
                colours.extend(self.sample_colours(index, base, local, &packed));
                for axis in 0..3 {
                    channel.clear();
                    channel.extend(colours.iter().map(|rgb| rgb[axis]));
                    let middle = channel.len() / 2;
                    channel.select_nth_unstable(middle);
                    pixel[axis] = channel[middle];
                }
                pixel[3] = u8::from(
                    colours
                        .iter()
                        .filter(|colour| !contrasts(colour.as_slice(), pixel))
                        .count()
                        >= agreement_count(colours.len()),
                );
            }
        }
        reference
    }

    pub(super) fn delta_bytes(&self) -> usize {
        self.frames.iter().map(Frame::bytes).sum()
    }

    pub(super) fn new(rgb: Vec<u8>) -> Self {
        Self {
            rgb,
            frames: VecDeque::new(),
        }
    }

    pub(super) fn last_time(&self) -> Option<f64> {
        self.frames.back().map(|frame| frame.time)
    }

    pub(super) fn covers_window(&self, guest: f64) -> bool {
        let cutoff = guest - 0.5;
        self.frames.iter().fold(0, |mask, frame| {
            mask | (1 << (((frame.time - cutoff) * 6.0).floor() as usize).min(2))
        }) == 7
    }

    fn dense(&self) -> bool {
        self.frames.iter().any(|frame| !frame.packed.is_empty())
    }

    pub(super) fn changed(&self) -> bool {
        self.frames
            .iter()
            .any(|frame| !frame.runs.is_empty() || !frame.packed.is_empty())
    }

    pub(super) fn changing_compact_region(&self, size: [usize; 2]) -> bool {
        self.dense() || compact_motion(&self.moving(), size)
    }

    pub(super) fn push(&mut self, guest: f64, rgb: &[u8], quota: usize) -> (u64, u64, usize) {
        let mut skipped = 0;
        let area = rgb.len() / 3;
        let cutoff = guest - 0.5;
        while self
            .frames
            .front()
            .is_some_and(|frame| frame.time < cutoff - 1e-8)
        {
            self.frames.pop_front();
        }
        let changes = self
            .rgb
            .as_chunks::<3>()
            .0
            .iter()
            .zip(rgb.as_chunks::<3>().0)
            .enumerate()
            .filter(|(_, (base, current))| base != current);
        let mut previous = None;
        let mut samples = 0;
        let mut runs = 0;
        for (index, _) in changes.clone() {
            runs += usize::from(previous != index.checked_sub(1) || index == 0);
            samples += 1;
            previous = Some(index);
        }
        let mut frame = Frame {
            time: guest,
            packed: Vec::new(),
            runs: Vec::new(),
            colours: Vec::new(),
        };
        let sparse_bytes = samples * 3 + runs * std::mem::size_of::<Run>();
        if sparse_bytes > area / 3 {
            let mut delta = Vec::with_capacity(BLOCK_BYTES);
            for (base, rgb) in self.rgb.chunks(BLOCK_BYTES).zip(rgb.chunks(BLOCK_BYTES)) {
                delta.clear();
                delta.extend(
                    rgb.iter()
                        .zip(base)
                        .map(|(&now, &base)| now.wrapping_sub(base)),
                );
                frame
                    .packed
                    .push(miniz_oxide::deflate::compress_to_vec(&delta, 1).into_boxed_slice());
                if frame.bytes() > quota {
                    break;
                }
            }
        }
        let bytes = if frame.packed.is_empty() {
            sparse_bytes
        } else {
            frame.bytes()
        };
        if self.delta_bytes() + bytes > quota && self.frames.len() >= 6 {
            let mut keep = false;
            self.frames.retain(|_| {
                keep = !keep;
                keep
            });
            skipped += 1;
        }
        if self.delta_bytes() + bytes > quota || self.frames.len() >= 60 {
            skipped += 1;
        } else {
            if frame.packed.is_empty() {
                frame.runs.reserve_exact(runs);
                frame.colours.reserve_exact(samples);
                let mut previous = None;
                for (index, (_, colour)) in changes {
                    if previous != index.checked_sub(1) || index == 0 {
                        frame.runs.push(Run {
                            sample: index as u32,
                            start: frame.colours.len() as u32,
                        });
                    }
                    frame.colours.push(*colour);
                    previous = Some(index);
                }
            }
            self.frames.push_back(frame);
            return (1, skipped, self.delta_bytes());
        }
        (0, skipped, self.delta_bytes())
    }
}

fn agreement_count(frames: usize) -> usize {
    (frames * 4).div_ceil(5)
}

fn contrasts(colour: &[u8], reference: &[u8]) -> bool {
    colour
        .iter()
        .zip(reference)
        .any(|(&a, &b)| a.abs_diff(b) > 12)
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Bounds {
    min: [usize; 2],
    max: [usize; 2],
}

impl Bounds {
    fn new(point: [usize; 2]) -> Self {
        Self {
            min: point,
            max: point,
        }
    }

    fn include(&mut self, point: [usize; 2]) {
        for (axis, value) in point.into_iter().enumerate() {
            self.min[axis] = self.min[axis].min(value);
            self.max[axis] = self.max[axis].max(value);
        }
    }

    pub(super) fn disjoint(self, other: Self) -> bool {
        (0..2).any(|i| self.max[i] < other.min[i] || other.max[i] < self.min[i])
    }

    pub(super) fn contains_nearby(self, other: Self) -> bool {
        (0..2).all(|i| {
            let margin = self.max[i] - self.min[i] + 1;
            other.min[i] >= self.min[i].saturating_sub(margin)
                && other.max[i] <= self.max[i] + margin
        })
    }

    pub(super) fn union(mut self, other: Self) -> Self {
        self.include(other.min);
        self.include(other.max);
        self
    }

    pub(super) fn centre(self, size: [usize; 2]) -> Point {
        std::array::from_fn(|i| (self.min[i] + self.max[i] + 1) as f64 / (2 * size[i]) as f64)
    }

    pub(super) fn extent(self, size: [usize; 2]) -> Point {
        std::array::from_fn(|i| (self.max[i] - self.min[i] + 1) as f64 / size[i] as f64)
    }

    pub(super) fn moved(self, shift: [isize; 2]) -> Option<Self> {
        let by = |corner: [usize; 2]| {
            Some([
                corner[0].checked_add_signed(shift[0])?,
                corner[1].checked_add_signed(shift[1])?,
            ])
        };
        Some(Self {
            min: by(self.min)?,
            max: by(self.max)?,
        })
    }

    pub(super) fn compact(self, size: [usize; 2]) -> bool {
        self.extent(size).into_iter().all(|extent| extent <= 0.15)
            && (0..2).all(|i| self.min[i] > 0 && self.max[i] + 1 < size[i])
    }
}

#[derive(Clone)]
pub(super) struct Region {
    pub(super) bounds: Bounds,
    // Foreground pixels in local row-major order, without the stationary background.
    pixels: Vec<Option<[u8; 3]>>,
    silhouette: bool,
    pub(super) comparisons: Vec<Point>,
}

pub(super) fn close(a: Point, b: Point, tolerance: f64) -> bool {
    (0..2).all(|i| (a[i] - b[i]).abs() <= tolerance)
}

fn same_colour(a: &[u8], b: &[u8]) -> bool {
    a.iter().zip(b).all(|(&a, &b)| a.abs_diff(b) <= 8)
}

impl Region {
    fn matches(&self, other: &Self) -> bool {
        // Fractional translations change coverage and blend edge pixels with their
        // background. At this point the temporal mask has already excluded pixels
        // changing within a hold. Match in both directions at the same scale, with
        // a one-pixel registration and some colour tolerance for the blended edges.
        let unmatched = [self, other].map(|region| region.pixels.iter().flatten().count() / 5);
        [0, -1, 1].into_iter().any(|dy| {
            [0, -1, 1].into_iter().any(|dx| {
                self.supported_by(other, dx, dy, unmatched[0])
                    && other.supported_by(self, -dx, -dy, unmatched[1])
            })
        })
    }

    fn supported_by(&self, other: &Self, dx: isize, dy: isize, mut unmatched: usize) -> bool {
        let width = self.bounds.max[0] - self.bounds.min[0] + 1;
        let other_width = (other.bounds.max[0] - other.bounds.min[0] + 1) as isize;
        let other_height = (other.bounds.max[1] - other.bounds.min[1] + 1) as isize;
        for (index, source) in self.pixels.iter().enumerate() {
            let Some(source) = source else { continue };
            let x = (index % width) as isize + dx;
            let y = (index / width) as isize + dy;
            let similar = (0.max(y - 1)..other_height.min(y + 2)).any(|row| {
                (0.max(x - 1)..other_width.min(x + 2)).any(|column| {
                    let index = (row * other_width + column) as usize;
                    other.pixels[index].is_some_and(|target| {
                        source.iter().zip(target).all(|(&a, b)| a.abs_diff(b) <= 32)
                    })
                })
            });
            if !similar {
                let Some(remaining) = unmatched.checked_sub(1) else {
                    return false;
                };
                unmatched = remaining;
            }
        }
        true
    }
}

fn compact_motion(moving: &[bool], size: [usize; 2]) -> bool {
    let [width, _] = size;
    let mut positions = moving
        .iter()
        .enumerate()
        .filter_map(|(index, &changed)| changed.then_some([index % width, index / width]));
    let Some(first) = positions.next() else {
        return false;
    };
    let mut bounds = Bounds::new(first);
    for position in positions {
        bounds.include(position);
        if !bounds.extent(size).into_iter().all(|extent| extent <= 0.15) {
            return false;
        }
    }
    bounds
        .extent(size)
        .into_iter()
        .any(|extent| extent > SETTLE)
}

pub(super) fn fill_holes(pixels: &mut [Option<[u8; 3]>], width: usize) {
    let height = pixels.len() / width;
    let mut escaped = vec![false; pixels.len()];
    let mut queue = Vec::new();
    let escape = |x: usize, y: usize, escaped: &mut [bool]| {
        let index = y * width + x;
        if pixels[index].is_none() && !escaped[index] {
            escaped[index] = true;
            Some(index)
        } else {
            None
        }
    };
    for y in 0..height {
        for x in 0..width {
            if x == 0 || y == 0 || x + 1 == width || y + 1 == height {
                queue.extend(escape(x, y, &mut escaped));
            }
        }
    }
    let mut head = 0;
    while let Some(&index) = queue.get(head) {
        head += 1;
        let (x, y) = (index % width, index / width);
        for (nx, ny) in [
            (x.saturating_sub(1), y),
            ((x + 1).min(width - 1), y),
            (x, y.saturating_sub(1)),
            (x, (y + 1).min(height - 1)),
        ] {
            queue.extend(escape(nx, ny, &mut escaped));
        }
    }
    for (pixel, escaped) in pixels.iter_mut().zip(escaped) {
        if !escaped {
            pixel.get_or_insert([0; 3]);
        }
    }
}

impl Region {
    fn samples(&self) -> impl Iterator<Item = [usize; 2]> + '_ {
        let width = self.bounds.max[0] - self.bounds.min[0] + 1;
        self.pixels
            .iter()
            .enumerate()
            .filter_map(move |(i, pixel)| {
                pixel.map(|_| {
                    [
                        self.bounds.min[0] + i % width,
                        self.bounds.min[1] + i / width,
                    ]
                })
            })
    }

    fn has_near(&self, point: [isize; 2]) -> bool {
        let [x, y] = point;
        let [left, top] = self.bounds.min.map(|v| v as isize);
        let [right, bottom] = self.bounds.max.map(|v| v as isize);
        ((y - 1).max(top)..=(y + 1).min(bottom)).any(|row| {
            ((x - 1).max(left)..=(x + 1).min(right)).any(|col| {
                self.pixels[((row - top) * (right - left + 1) + col - left) as usize].is_some()
            })
        })
    }

    fn from_samples(samples: impl IntoIterator<Item = [usize; 2]>) -> Option<Self> {
        let points: Vec<_> = samples.into_iter().collect();
        let mut bounds = Bounds::new(*points.first()?);
        for &point in &points {
            bounds.include(point);
        }
        let width = bounds.max[0] - bounds.min[0] + 1;
        let mut pixels = vec![None; width * (bounds.max[1] - bounds.min[1] + 1)];
        for [x, y] in points {
            pixels[(y - bounds.min[1]) * width + x - bounds.min[0]] = Some([0; 3]);
        }
        Some(Self {
            bounds,
            pixels,
            silhouette: true,
            comparisons: Vec::new(),
        })
    }
}

fn footprint_agrees(a: &Region, b: &Region, shift: [isize; 2]) -> Option<Bounds> {
    let has_support = |other: &Region, point: [usize; 2], sign: isize| {
        other.has_near(std::array::from_fn(|axis| {
            point[axis] as isize + sign * shift[axis]
        }))
    };
    let a_count = a.samples().count();
    if a.samples().filter(|&p| has_support(b, p, 1)).count() * 10 < a_count * 9 {
        return None;
    }
    let mut b_count = 0;
    let mut b_matched = 0;
    let mut bounds = None::<Bounds>;
    for point in b.samples() {
        b_count += 1;
        if has_support(a, point, -1) {
            b_matched += 1;
            bounds
                .get_or_insert_with(|| Bounds::new(point))
                .include(point);
        }
    }
    bounds.filter(|_| b_matched * 10 >= b_count * 9)
}

fn silhouettes(frames: &[std::rc::Rc<[Region]>], size: [usize; 2]) -> Vec<Region> {
    if frames
        .windows(2)
        .all(|pair| std::rc::Rc::ptr_eq(&pair[0], &pair[1]))
    {
        return frames[0].to_vec();
    }
    let required = agreement_count(frames.len());
    let mut settled = Vec::<Region>::new();
    // A qualifying footprint must occur among the first n - required + 1 frames.
    for frame in frames.iter().take(frames.len() - required + 1) {
        for seed in frame.iter() {
            if settled
                .iter()
                .any(|other| footprint_agrees(other, seed, [0; 2]).is_some())
            {
                continue;
            }
            let nearby: Vec<_> = frames
                .iter()
                .map(|regions| {
                    regions
                        .iter()
                        .filter(|region| {
                            (0..2).all(|i| {
                                region.bounds.min[i] <= seed.bounds.max[i]
                                    && seed.bounds.min[i] <= region.bounds.max[i]
                            })
                        })
                        .max_by_key(|region| {
                            seed.samples()
                                .filter(|&p| region.has_near(p.map(|v| v as isize)))
                                .count()
                        })
                })
                .collect();
            let mut votes = BTreeMap::<[usize; 2], usize>::new();
            for region in nearby.iter().flatten() {
                for point in region.samples() {
                    *votes.entry(point).or_default() += 1;
                }
            }
            let Some(footprint) = Region::from_samples(
                votes
                    .into_iter()
                    .filter_map(|(point, count)| (count >= required).then_some(point)),
            ) else {
                continue;
            };
            let matched: Vec<_> = nearby
                .into_iter()
                .flatten()
                .filter_map(|region| footprint_agrees(&footprint, region, [0; 2]))
                .collect();
            if footprint.bounds.compact(size)
                && matched.len() >= required
                && matched.into_iter().all(|bounds| {
                    close(bounds.centre(size), footprint.bounds.centre(size), SETTLE)
                        && close(bounds.extent(size), footprint.bounds.extent(size), SETTLE)
                })
            {
                settled.push(footprint);
            }
        }
    }
    settled
}

pub(super) struct Reference {
    pub(super) probe: Point,
    pub(super) pixels: Vec<[u8; 4]>,
}

pub(super) fn consensus(references: &[Reference], area: usize) -> Vec<[u8; 4]> {
    (0..area)
        .map(|index| {
            references
                .iter()
                .map(|r| r.pixels[index])
                .find(|pixel| {
                    pixel[3] != 0
                        && references
                            .iter()
                            .filter(|r| {
                                r.pixels[index][3] != 0 && !contrasts(pixel, &r.pixels[index])
                            })
                            .count()
                            >= 4
                })
                .unwrap_or_default()
        })
        .collect()
}

pub(super) fn pose_regions(
    pose: &Pose,
    probe: Point,
    references: &[Reference],
    background: &[[u8; 4]],
    size: [usize; 2],
) -> Result<Vec<Region>, Failure> {
    use std::rc::Rc;

    let latest = pose.last_picture();
    let rgb = latest.as_chunks::<3>().0;
    let moving = pose.moving();
    let mut found = Vec::<Region>::new();
    for comparison in references {
        if distance(comparison.probe, probe) < 0.02 {
            continue;
        }
        let reference = &comparison.pixels;
        let base = pose.rgb.as_chunks::<3>().0;
        let initial: Vec<_> = base
            .iter()
            .zip(reference)
            .map(|(colour, reference)| reference[3] != 0 && contrasts(colour, reference))
            .collect();
        let mut previous = Vec::new();
        let mut frames: Vec<Rc<[Region]>> = Vec::new();
        let mut bytes = 0;
        for frame in &pose.frames {
            let mut foreground = initial.clone();
            frame.for_each_change(&pose.rgb, |index, colour| {
                foreground[index] =
                    reference[index][3] != 0 && contrasts(&colour, &reference[index]);
            });
            let components = if foreground == previous {
                frames
                    .last()
                    .expect("capture contains an initial frame")
                    .clone()
            } else {
                previous = foreground.clone();
                let components = regions_in(rgb, foreground, size, true);
                bytes += components
                    .iter()
                    .map(|region| region.pixels.capacity() * 4)
                    .sum::<usize>();
                if bytes > size[0] * size[1] * 6 {
                    break;
                }
                Rc::from(components)
            };
            frames.push(components);
        }
        let still = rgb
            .iter()
            .zip(reference)
            .zip(&moving)
            .map(|((pixel, background), moving)| {
                !moving && background[3] != 0 && contrasts(pixel, background)
            })
            .collect();
        let silhouettes = if frames.len() == pose.frames.len() {
            silhouettes(&frames, size)
        } else {
            Vec::new()
        };
        let still = regions_in(rgb, still, size, false);
        for mut region in silhouettes.into_iter().chain(still) {
            let foreground = region
                .samples()
                .filter(|&[x, y]| {
                    let index = y * size[0] + x;
                    background[index][3] == 0
                        || moving[index]
                        || contrasts(&rgb[index], &background[index])
                })
                .count();
            // A vacated comparison cursor can appear in the difference image.
            // Require source-picture contrast or temporal evidence there as well.
            if foreground * 5 < region.samples().count() {
                continue;
            }
            if let Some(previous) = found.iter_mut().find(|previous| {
                close(
                    region.bounds.centre(size),
                    previous.bounds.centre(size),
                    SETTLE,
                ) && matching(previous, &region, size)
            }) {
                previous.comparisons.push(comparison.probe);
                continue;
            }
            if found.len() == 48 {
                return Err(Failure::NoCursor);
            }
            region.comparisons.push(comparison.probe);
            found.push(region);
        }
    }
    Ok(found)
}

fn regions_in(
    rgb: &[[u8; 3]],
    mut foreground: Vec<bool>,
    size: [usize; 2],
    silhouette: bool,
) -> Vec<Region> {
    let [width, height] = size;
    if foreground.iter().filter(|p| **p).count() > width * height / 4 {
        return Vec::new();
    }
    let mut regions = Vec::new();
    let mut component = Vec::<u32>::new();
    for origin in 0..foreground.len() {
        if !foreground[origin] {
            continue;
        }
        let mut bounds = Bounds::new([origin % width, origin / width]);
        component.clear();
        component.push(origin as u32);
        foreground[origin] = false;
        let mut index = 0;
        while let Some(&pixel) = component.get(index) {
            index += 1;
            let pixel = pixel as usize;
            let [x, y] = [pixel % width, pixel / width];
            bounds.include([x, y]);
            for ny in y.saturating_sub(1)..=(y + 1).min(height - 1) {
                for nx in x.saturating_sub(1)..=(x + 1).min(width - 1) {
                    let next = ny * width + nx;
                    if foreground[next] {
                        foreground[next] = false;
                        component.push(next as u32);
                    }
                }
            }
        }
        if component.len() < (width * height / 25000).max(4) || !bounds.compact(size) {
            continue;
        }
        let w = bounds.max[0] - bounds.min[0] + 1;
        let h = bounds.max[1] - bounds.min[1] + 1;
        // Bound fragmented/noisy pictures before retaining more templates.
        if regions.len() == 24
            || regions
                .iter()
                .map(|r: &Region| r.pixels.len())
                .sum::<usize>()
                + w * h
                > width * height / 10
        {
            return Vec::new();
        }
        let mut pixels = vec![None; w * h];
        for &pixel in &component {
            let pixel = pixel as usize;
            let x = pixel % width - bounds.min[0];
            let y = pixel / width - bounds.min[1];
            pixels[y * w + x] = Some(rgb[pixel]);
        }
        if silhouette {
            fill_holes(&mut pixels, w);
        }
        regions.push(Region {
            bounds,
            pixels,
            silhouette,
            comparisons: Vec::new(),
        });
    }
    regions
}

/// The part of a cursor that is drawn the same over every background, for finding
/// it where a highlight behind it joins its outline.
pub(super) struct Still {
    bounds: Bounds,
    pixels: Vec<([isize; 2], [u8; 3])>,
}

/// Found pixels, as a part of the image, and the lead over any other place. A
/// shadow and edges blended with the background keep the first below one.
const STILL_SCORE: f64 = 0.5;
const STILL_LEAD: f64 = 0.2;
/// The image is the third of the cursor that differs most from the training background, and
/// at least this much: a soft shadow differs less, and changes with what is behind it.
const STILL_CONTRAST: u8 = 64;

impl Still {
    /// Keep the template's pixels that repeat in the other pictures, each given with
    /// the box centre expected there.
    pub(super) fn new(
        template: &Region,
        picture: &[u8],
        background: &[[u8; 4]],
        others: impl Iterator<Item = (Vec<u8>, Point)>,
        size: [usize; 2],
        reach: f64,
    ) -> Option<Self> {
        let rgb = picture.as_chunks::<3>().0;
        // Unknown background counts as full contrast.
        let contrast = |index: usize| {
            let behind = &background[index];
            if behind[3] == 0 {
                return u8::MAX;
            }
            (0..3)
                .map(|i| rgb[index][i].abs_diff(behind[i]))
                .max()
                .unwrap_or_default()
        };
        let mut contrasts: Vec<_> = template
            .samples()
            .map(|[x, y]| contrast(y * size[0] + x))
            .collect();
        let total = contrasts.len();
        contrasts.sort_unstable_by(|a, b| b.cmp(a));
        let least = contrasts.get(total / 3)?.max(&STILL_CONTRAST);
        let mut still = Self {
            bounds: template.bounds,
            pixels: template
                .samples()
                .map(|[x, y]| (y * size[0] + x, [x as isize, y as isize]))
                .filter(|&(index, _)| contrast(index) >= *least)
                .map(|(index, point)| (point, rgb[index]))
                .collect(),
        };
        let mut agreed = 0;
        let mut counts = vec![0; still.pixels.len()];
        for (picture, centre) in others {
            let rgb = picture.as_chunks::<3>().0;
            let Some((shift, score)) = still
                .shifts(centre, [reach; 2], size)
                .map(|shift| (shift, still.score(rgb, shift, size)))
                .max_by(|a, b| a.1.total_cmp(&b.1))
            else {
                continue;
            };
            // A picture that hides or changes most of the cursor says nothing
            // about which pixels are its own.
            if score < 0.5 {
                continue;
            }
            agreed += 1;
            for (count, pixel) in counts.iter_mut().zip(&still.pixels) {
                *count += usize::from(same_still(rgb, pixel, shift, size));
            }
        }
        // Edges blend differently at each sub-pixel position, so a pixel may differ once
        // or twice.
        let mut counts = counts.into_iter();
        still
            .pixels
            .retain(|_| counts.next().is_some_and(|count| count * 4 >= agreed * 3));
        (agreed >= 4 && still.pixels.len() * 5 >= total).then_some(still)
    }

    fn shifts(
        &self,
        centre: Point,
        reach: Point,
        size: [usize; 2],
    ) -> impl Iterator<Item = [isize; 2]> + use<> {
        let from = self.bounds.centre(size);
        let [columns, rows] = std::array::from_fn(|i| {
            let extent = size[i] as f64;
            let low = ((centre[i] - from[i] - reach[i]) * extent).floor() as isize;
            let high = ((centre[i] - from[i] + reach[i]) * extent).ceil() as isize;
            low..=high
        });
        rows.flat_map(move |y| columns.clone().map(move |x| [x, y]))
    }

    fn score(&self, rgb: &[[u8; 3]], shift: [isize; 2], size: [usize; 2]) -> f64 {
        let same = self
            .pixels
            .iter()
            .filter(|pixel| same_still(rgb, pixel, shift, size))
            .count();
        same as f64 / self.pixels.len().max(1) as f64
    }

    /// The movement from the template to the one place near `centre` where the
    /// cursor is drawn through the whole hold. None when it also fits elsewhere,
    /// is farther away than `tolerance`, or was in the picture without the cursor.
    pub(super) fn find(
        &self,
        pose: &Pose,
        background: &[[u8; 4]],
        centre: Point,
        size: [usize; 2],
        tolerance: f64,
    ) -> Option<[isize; 2]> {
        let from = self.bounds.centre(size);
        let reach = self.bounds.extent(size).map(|v| v / 2.0 + tolerance);
        let latest = pose.last_picture();
        let [first, last] = [&pose.rgb, &latest].map(|rgb| rgb.as_chunks::<3>().0);
        let scores: Vec<_> = self
            .shifts(centre, reach, size)
            .map(|shift| {
                let found = std::array::from_fn(|i| from[i] + shift[i] as f64 / size[i] as f64);
                (shift, found, self.score(last, shift, size))
            })
            .collect();
        let &(shift, found, best) = scores.iter().max_by(|a, b| a.2.total_cmp(&b.2))?;
        let leads = |other: f64| other + STILL_LEAD <= best;
        let empty = self
            .pixels
            .iter()
            .filter(|([x, y], colour)| {
                let column = usize::try_from(x + shift[0]).ok().filter(|&x| x < size[0]);
                let row = usize::try_from(y + shift[1]).ok().filter(|&y| y < size[1]);
                column.zip(row).is_some_and(|(x, y)| {
                    let behind = &background[y * size[0] + x];
                    behind[3] != 0 && !contrasts(colour, behind)
                })
            })
            .count() as f64
            / self.pixels.len() as f64;
        (close(found, centre, tolerance)
            && best >= STILL_SCORE
            && self.score(first, shift, size) >= STILL_SCORE
            && leads(empty)
            && scores
                .iter()
                .all(|&(_, other, score)| close(other, found, tolerance) || leads(score)))
        .then_some(shift)
    }
}

fn same_still(
    rgb: &[[u8; 3]],
    ([x, y], colour): &([isize; 2], [u8; 3]),
    shift: [isize; 2],
    size: [usize; 2],
) -> bool {
    let [x, y] = [x + shift[0], y + shift[1]];
    (0..size[0] as isize).contains(&x)
        && (0..size[1] as isize).contains(&y)
        && rgb[y as usize * size[0] + x as usize]
            .iter()
            .zip(colour)
            .all(|(&a, &b)| a.abs_diff(b) <= 32)
}

pub(super) fn matching(template: &Region, region: &Region, size: [usize; 2]) -> bool {
    close(
        template.bounds.extent(size),
        region.bounds.extent(size),
        SETTLE,
    ) && if template.silhouette || region.silhouette {
        footprint_agrees(
            template,
            region,
            std::array::from_fn(|axis| {
                ((region.bounds.min[axis] + region.bounds.max[axis]) as f64
                    - (template.bounds.min[axis] + template.bounds.max[axis]) as f64)
                    .mul_add(0.5, 0.0)
                    .round() as isize
            }),
        )
        .is_some()
    } else {
        template.matches(region)
    }
}
