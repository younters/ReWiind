//! The pointer origin a guest's Remote library keeps in memory (spec 03c §1, "Sensor height").
//!
//! The library holds, for each of the four Remotes, three consecutive floats: the origin's x (0),
//! the origin's y, and the scale it computed from that y. The scale's formula checks the value, and
//! four of them at one spacing identify the array without knowing the title or library version.

use alchemii_wii::remote::library_scale;

/// Bytes searched per sampled field: all of main memory in under a second, well under a
/// millisecond at a time.
const CHUNK: usize = 512 << 10;
const REMOTES: usize = 4;
const SPACING: std::ops::RangeInclusive<usize> = 0x100..=0x1000;

#[derive(Clone, Debug, Default)]
pub(crate) struct SensorHeight {
    next: usize,
    found: Option<(usize, usize)>,
}

fn origin(ram: &[u8], at: usize) -> Option<f32> {
    let bytes = ram.get(at..at + 12)?;
    let word = |i: usize| f32::from_be_bytes(bytes[i..i + 4].try_into().expect("four bytes"));
    let (x, y, scale) = (word(0), word(4), word(8));
    // The smallest scale is 1.25 / 0.75. An origin near 0.75 leaves no picture.
    ((1.6..=25.0).contains(&scale)
        && x == 0.0
        && y.abs() <= 0.7
        && (library_scale(y) - scale).abs() <= scale * 4.0 * f32::EPSILON)
        .then_some(y)
}

fn array(ram: &[u8], at: usize, spacing: usize) -> bool {
    (0..REMOTES).all(|index| origin(ram, at + index * spacing).is_some())
}

impl SensorHeight {
    /// Remote 1's origin, or `None` while the array has not been found.
    pub fn sample(&mut self, ram: &[u8]) -> Option<f32> {
        if let Some((at, spacing)) = self.found {
            if array(ram, at, spacing) {
                return origin(ram, at);
            }
            *self = Self::default();
        }
        let end = (self.next + CHUNK).min(ram.len());
        self.found = (self.next..end)
            .step_by(4)
            .filter(|&at| origin(ram, at).is_some())
            .find_map(|at| {
                SPACING
                    .step_by(4)
                    .find(|&spacing| array(ram, at, spacing))
                    .map(|spacing| (at, spacing))
            });
        self.next = if end == ram.len() { 0 } else { end };
        self.found.and_then(|(at, _)| origin(ram, at))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(ram: &mut [u8], at: usize, y: f32, scale: f32) {
        for (i, value) in [0.0, y, scale].into_iter().enumerate() {
            ram[at + i * 4..][..4].copy_from_slice(&value.to_be_bytes());
        }
    }

    #[test]
    fn four_evenly_spaced_origins_are_found_and_followed() {
        let mut ram = vec![0; 2 * CHUNK];
        let at = CHUNK + 0x120;
        // A lone match, and a scale that does not follow from its origin, are not the array.
        write(&mut ram, 0x40, 0.2, 1.25 / 0.55);
        write(&mut ram, 0x80, 0.2, 2.0);
        let mut height = SensorHeight::default();
        assert_eq!([height.sample(&ram), height.sample(&ram)], [None; 2]);
        for index in 0..REMOTES {
            write(&mut ram, at + index * 0x538, 0.0, 1.25 / 0.75);
        }
        write(&mut ram, at, 0.2, 1.25 / 0.55);
        assert_eq!(
            [height.sample(&ram), height.sample(&ram)],
            [None, Some(0.2)]
        );
        write(&mut ram, at, -0.15, 1.25 / 0.6);
        assert_eq!(height.sample(&ram), Some(-0.15));
        ram[at..at + 12].fill(0);
        assert_eq!(height.sample(&ram), None);
    }
}
