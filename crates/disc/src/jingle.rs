//! The sound of a Wii title's banner (spec 07, tile contents): `sound.bin` of its `opening.bnr`,
//! one or two channels of the console's ADPCM.
//!
//! Every read is checked: a damaged file gives no sound.

use crate::icon::{u8_at, u16_at, u32_at};

/// A decoded sound.
#[derive(Clone, Debug, PartialEq)]
pub struct Sound {
    /// Frames in a second.
    pub rate: u32,
    /// Left and right.
    pub frames: Vec<[i16; 2]>,
    /// Where it goes on after its end, when it does.
    pub repeats: Option<usize>,
}

/// The longest sound read, in seconds: a banner's lasts a few.
const LONGEST: usize = 120;
/// A block of ADPCM: a header byte and this many samples.
const BLOCK: usize = 14;

impl Sound {
    /// Reads a `BNS ` file.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.get(..4)? != b"BNS " {
            return None;
        }
        let part = |entry: usize, kind: &[u8; 4]| {
            let (at, size) = (u32_at(bytes, entry)?, u32_at(bytes, entry + 4)?);
            let part = bytes.get(at..bytes.len().min(at.checked_add(size)?))?;
            (part.get(..4)? == kind).then(|| part.get(8..))?
        };
        let (info, data) = (part(16, b"INFO")?, part(24, b"DATA")?);
        // Only the ADPCM (0) of the DSP is known.
        if u8_at(info, 0)? != 0 {
            return None;
        }
        let channels = usize::from(u8_at(info, 2)?);
        let rate = u16_at(info, 4)?;
        if !(4_000..=48_000).contains(&rate) {
            return None;
        }
        let (start, length) = (u32_at(info, 8)?, u32_at(info, 12)?);
        let length = length.min(LONGEST * rate);
        let list = u32_at(info, 16)?;
        let channel = |n: usize| {
            let entry = u32_at(info, list.checked_add(4 * n)?)?;
            let samples = data.get(u32_at(info, entry)?..)?;
            decode(samples, info.get(u32_at(info, entry + 4)?..)?, length)
        };
        let left = channel(0)?;
        let right = if channels > 1 {
            Some(channel(1)?)
        } else {
            None
        };
        let frames: Vec<_> = left
            .iter()
            .enumerate()
            .map(|(n, &left)| [left, right.as_ref().map_or(left, |right| right[n])])
            .collect();
        let repeats = (u8_at(info, 1)? != 0 && start < frames.len()).then_some(start);
        (!frames.is_empty()).then_some(Sound {
            rate: rate as u32,
            frames,
            repeats,
        })
    }
}

/// Undoes one channel's ADPCM: each sample is guessed from the two before it, with one of eight
/// pairs of factors, and corrected by four bits.
fn decode(bytes: &[u8], info: &[u8], length: usize) -> Option<Vec<i16>> {
    let signed = |at: usize| Some(i64::from(u16_at(info, at)? as u16 as i16));
    let mut factors = [[0; 2]; 8];
    for (n, pair) in factors.iter_mut().enumerate() {
        *pair = [signed(4 * n)?, signed(4 * n + 2)?];
    }
    let (mut last, mut before) = (signed(36)?, signed(38)?);
    let blocks = length.checked_sub(1)? / BLOCK;
    let rest = length - blocks * BLOCK;
    let bytes = bytes.get(..blocks * 8 + 1 + rest.div_ceil(2))?;
    let mut samples = Vec::with_capacity(length);
    for block in bytes.chunks(8) {
        let (head, scale) = (usize::from(block[0] >> 4 & 7), 1 << (block[0] & 15));
        let [a, b] = factors[head];
        for n in 0..BLOCK.min(length - samples.len()) {
            let byte = block[1 + n / 2];
            let nibble = if n % 2 == 0 { byte >> 4 } else { byte & 15 };
            let error = i64::from((nibble << 4) as i8 >> 4) * scale;
            let sample = (((error << 11) + 1024 + a * last + b * before) >> 11)
                .clamp(i16::MIN.into(), i16::MAX.into());
            (before, last) = (last, sample);
            samples.push(sample as i16);
        }
    }
    Some(samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two channels of 20 samples: the left holds its first value, the right counts up.
    fn made_up() -> Vec<u8> {
        let mut info = vec![0, 1, 2, 0, 0x7d, 0, 0, 0];
        for value in [4u32, 20, 24, 0, 32, 44, 0, 56, 0, 16, 96, 0] {
            info.extend(value.to_be_bytes());
        }
        // The second pair of factors repeats the last sample.
        for _ in 0..2 {
            let mut factors = [0u8; 40];
            factors[4..6].copy_from_slice(&2048u16.to_be_bytes());
            info.extend(factors);
        }
        let mut data = vec![0x18, 0x70, 0, 0, 0, 0, 0, 0, 0x10, 0, 0, 0, 0, 0, 0, 0];
        data.extend([0x10, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11]);
        data.extend([0x10, 0xff, 0xff, 0xff]);
        let mut out = b"BNS \xfe\xff\x01\0".to_vec();
        let ends = 32 + 8 + info.len();
        for value in [0, 0x0020_0002, 32, 8 + info.len(), ends, 8 + data.len()] {
            out.extend((value as u32).to_be_bytes());
        }
        for (kind, body) in [(b"INFO", info), (b"DATA", data)] {
            out.extend(kind);
            out.extend((body.len() as u32 + 8).to_be_bytes());
            out.extend(body);
        }
        out
    }

    #[test]
    fn a_sound_is_decoded_with_its_repeat() {
        let sound = Sound::parse(&made_up()).unwrap();
        assert_eq!((sound.rate, sound.repeats), (32_000, Some(4)));
        let left: Vec<_> = sound.frames.iter().map(|frame| frame[0]).collect();
        let right: Vec<_> = sound.frames.iter().map(|frame| frame[1]).collect();
        assert_eq!(left, [7 << 8; 20]);
        let up: Vec<i16> = (1..=14).chain((8..=13).rev()).collect();
        assert_eq!(right, up);
    }

    #[test]
    fn a_damaged_sound_does_no_harm() {
        let whole = made_up();
        for length in 0..whole.len() {
            Sound::parse(&whole[..length]);
        }
        for at in 0..whole.len() {
            for value in [0, 1, 0x7f, 0xff] {
                let mut damaged = whole.clone();
                damaged[at] = value;
                Sound::parse(&damaged);
            }
        }
    }
}
