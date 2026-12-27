//! Early AX list decoding, sample conversion and mixing covered by spec 02c.

pub(in crate::hw::dsp) mod inbox;
pub(in crate::hw::dsp) mod list;
pub(super) mod play;
pub(in crate::hw::dsp) mod wii;

const FRAME_SAMPLES: usize = 160;

#[derive(Clone, Copy)]
enum Revision {
    Early,
    Later,
}

/// Decode one command from the already transferred list segment. End and
/// continuation stop this segment and leave any padding unexamined.
fn command(revision: Revision, list: &[u16]) -> Option<(u16, &[u16], &[u16])> {
    let (&opcode, words) = list.split_first()?;
    let count = match (revision, opcode) {
        (_, 0x00 | 0x02 | 0x06 | 0x07 | 0x09 | 0x11) => 2,
        (_, 0x01) => 5,
        (_, 0x03 | 0x0f) => 0,
        (_, 0x04 | 0x05 | 0x0e | 0x10) => 4,
        (_, 0x0d) => 3,
        (Revision::Later, 0x12) => 4,
        (Revision::Later, 0x13) => 12,
        _ => return None,
    };
    let (operands, rest) = words.split_at_checked(count)?;
    if matches!(opcode, 0x0d | 0x0f) {
        Some((opcode, operands, &[]))
    } else {
        Some((opcode, operands, rest))
    }
}

fn stereo_output(
    left: &[i32; FRAME_SAMPLES],
    right: &[i32; FRAME_SAMPLES],
) -> [u8; FRAME_SAMPLES * 4] {
    let mut bytes = [0; FRAME_SAMPLES * 4];
    for ((&left, &right), pair) in left.iter().zip(right).zip(bytes.as_chunks_mut::<4>().0) {
        for (value, channel) in [right, left].into_iter().zip(pair.as_chunks_mut::<2>().0) {
            let sample = value.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
            *channel = sample.to_be_bytes();
        }
    }
    bytes
}

/// Relative DSP-cycle deadlines after the surround transfer of an established
/// 0x0E/0x0F tail. The caller owns halt, resumption and preemption.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum FinalPublication {
    Surround,
    Stereo(usize),
    CompletionMail,
    Interrupt,
}

impl FinalPublication {
    fn next(self) -> Option<(u16, Self)> {
        match self {
            Self::Surround => Some((216, Self::Stereo(0))),
            Self::Stereo(i @ 0..4) => Some((208, Self::Stereo(i + 1))),
            Self::Stereo(4) => Some((24, Self::CompletionMail)),
            Self::CompletionMail => Some((1, Self::Interrupt)),
            _ => None,
        }
    }
}

#[test]
fn final_output_becomes_visible_one_stereo_slice_at_a_time() {
    let stereo = stereo_output(&[100; FRAME_SAMPLES], &[200; FRAME_SAMPLES]);
    let mut ram = [0xa5; FRAME_SAMPLES * 4];
    let mut phase = FinalPublication::Surround;
    let mut time = 0;
    let mut mail = None;
    let mut irq = false;
    for deadline in [216, 424, 632, 840, 1048, 1072, 1073] {
        let (delta, next) = phase.next().unwrap();
        time += delta;
        assert_eq!(time, deadline);
        match next {
            FinalPublication::Stereo(i) => {
                assert!(ram[i * 128..].iter().all(|&v| v == 0xa5));
                assert_eq!(ram[..i * 128], stereo[..i * 128]);
                ram[i * 128..][..128].copy_from_slice(&stereo[i * 128..][..128]);
            }
            FinalPublication::CompletionMail => {
                assert_eq!(ram, stereo);
                assert!(!irq);
                mail = Some(0xdcd1_0002u32);
            }
            FinalPublication::Interrupt => {
                assert_eq!(mail, Some(0xdcd1_0002));
                irq = true;
            }
            FinalPublication::Surround => unreachable!(),
        }
        phase = next;
    }
    assert!(irq);
    assert_eq!(phase.next(), None);
}

#[test]
fn list_bounds_and_revision_gate() {
    assert_eq!(
        command(Revision::Early, &[0x0d, 0x8000, 0x3200, 0x18, 0xffff]),
        Some((0x0d, &[0x8000, 0x3200, 0x18][..], &[][..]))
    );
    assert_eq!(
        command(Revision::Early, &[0x0f, 0xffff]),
        Some((0x0f, &[][..], &[][..]))
    );
    assert_eq!(command(Revision::Early, &[0x0e, 0x8000, 0x100]), None);
    assert_eq!(command(Revision::Early, &[0x08]), None);
    let mut later_effect = [0; 13];
    later_effect[0] = 0x13;
    assert!(command(Revision::Early, &later_effect).is_none());
    assert!(command(Revision::Later, &later_effect).is_some());
}

#[test]
fn packs_guest_stereo_right_first_with_saturation() {
    let bytes = stereo_output(&[40000; FRAME_SAMPLES], &[-40000; FRAME_SAMPLES]);
    assert!(
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .all(|&pair| pair == [0x80, 0, 0x7f, 0xff])
    );
}

#[test]
fn ax_adpcm_uses_the_shared_accelerator_and_signed_nibbles() {
    use alchemii_accelerator::{Accelerator, Memory};

    struct Packet([u8; 8]);
    impl Memory for Packet {
        fn read(&self, address: u32) -> u8 {
            self.0[address as usize]
        }

        fn write(&mut self, address: u32, value: u8) {
            self.0[address as usize] = value;
        }
    }

    let mut packet = Packet([0x00, 0x78, 0, 0, 0, 0, 0, 0]);
    let mut accelerator = Accelerator::default();
    accelerator.write(0xffd7, 15, &mut packet); // inclusive end
    assert_eq!(accelerator.read(0xffdd, &packet), (7, None));
    assert_eq!(accelerator.read(0xffdd, &packet), ((-8i16) as u16, None));
}

/// The nine 32-bit accumulator planes in Main, Aux A, Aux B order,
/// with left, right and surround contiguous within each bus.
type Planes = [[i32; FRAME_SAMPLES]; 9];

fn seed_planes(bytes: &[u8; 0x40]) -> Planes {
    ramp_planes(bytes)
}

fn ramp_planes<const N: usize, const FRAME: usize>(bytes: &[u8]) -> [[i32; FRAME]; N] {
    std::array::from_fn(|plane| {
        let record = &bytes[plane * 6..][..6];
        let seed = i32::from_be_bytes(record[..4].try_into().expect("fixed-width slice"));
        let step = i16::from_be_bytes(record[4..].try_into().expect("fixed-width slice"));
        let mut value = i64::from(seed);
        std::array::from_fn(|_| {
            let high = (value >> 16).clamp(i64::from(i16::MIN), i64::from(i16::MAX));
            let sample = ((high << 16) | (value & 0xffff)) as i32;
            if seed != 0 {
                value += i64::from(step);
            }
            sample
        })
    })
}

/// Mix a 1 ms slice of post-envelope voice samples. The caller supplies the
/// 0xC0-byte early voice block as big-endian words already converted to host order.
fn mix_early_slice(planes: &mut Planes, slice: usize, voice: &mut [u16; 96], samples: &[i16; 32]) {
    mix_early_channels(planes, slice, voice, samples, samples);
}

fn mix_early_channels(
    planes: &mut Planes,
    slice: usize,
    voice: &mut [u16],
    left: &[i16; 32],
    right: &[i16; 32],
) {
    let route = voice[6];
    let special = route & 16 != 0;
    let surround = !special && route & 4 != 0;
    let aux_a = if special {
        route & 7 == 1
    } else {
        route & 1 != 0
    };
    let aux_b = if special {
        route & 7 <= 1
    } else {
        route & 2 != 0
    };
    let enabled = [
        true,
        true,
        surround,
        aux_a,
        aux_a,
        aux_a && (surround || special),
        aux_b,
        aux_b,
        aux_b && surround,
    ];
    mix_channels(
        planes,
        slice,
        voice,
        left,
        right,
        enabled.map(|enable| (enable, route & 8 != 0)),
    );
}

fn mix_channels(
    planes: &mut Planes,
    slice: usize,
    voice: &mut [u16],
    left: &[i16; 32],
    right: &[i16; 32],
    routing: [(bool, bool); 9],
) {
    // The voice block uses two different orders for gains and last contributions.
    const GAIN: [usize; 9] = [0, 1, 7, 2, 3, 8, 4, 5, 6];
    const LAST: [usize; 9] = [0, 3, 6, 1, 4, 7, 2, 5, 8];
    for (i, (plane, (enable, ramp))) in planes.iter_mut().zip(routing).enumerate() {
        if !enable {
            continue;
        }
        let gain = 9 + GAIN[i] * 2;
        let mut volume = voice[gain];
        let step = if ramp { voice[gain + 1] } else { 0 };
        let mut last = 0;
        let samples = if i % 3 == 1 { right } else { left };
        for (&sample, dest) in samples.iter().zip(&mut plane[slice * 32..][..32]) {
            last = (i32::from(sample) * i32::from(volume)) >> 15;
            *dest = dest.saturating_add(last);
            volume = volume.wrapping_add(step);
        }
        voice[gain] = volume;
        voice[0x29 + LAST[i]] = last.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as u16;
    }
}

#[test]
fn seeds_keep_zero_planes_silent_and_saturate_the_high_word() {
    let mut bytes = [0; 0x40];
    for (i, (seed, step)) in [
        (10i32, 1i16),
        (-10, -1),
        (1, 256),
        (0, 8192),
        (i32::MAX, 1),
        (i32::MIN, -1),
    ]
    .into_iter()
    .enumerate()
    {
        bytes[6 * i..6 * i + 4].copy_from_slice(&seed.to_be_bytes());
        bytes[6 * i + 4..6 * i + 6].copy_from_slice(&step.to_be_bytes());
    }
    let planes = seed_planes(&bytes);
    assert_eq!(&planes[2][..4], &[1, 257, 513, 769]);
    assert_eq!(planes[3], [0; FRAME_SAMPLES]);
    assert_eq!(&planes[4][..3], &[i32::MAX, 0x7fff0000, 0x7fff0001]);
    assert_eq!(
        &planes[5][..3],
        &[i32::MIN, i32::MIN + 65535, i32::MIN + 65534]
    );
    assert_eq!(
        &stereo_output(&planes[0], &planes[1])[..8],
        &[255, 246, 0, 10, 255, 245, 0, 11]
    );
}

#[test]
fn early_routes_update_the_enabled_plane_volumes_and_last_contributions() {
    for (selector, enabled, ramp) in [
        (0x0007, 0b111_111_111, false),
        (0x000f, 0b111_111_111, true),
        (0x0010, 0b011_000_011, false),
        (0x0011, 0b011_111_011, false),
        (0x0017, 0b000_000_011, false),
    ] {
        let mut planes = seed_planes(&[0; 0x40]);
        let mut voice = [0; 96];
        voice[6] = selector;
        for pair in voice[9..0x1b].as_chunks_mut::<2>().0 {
            pair.copy_from_slice(&[0x8000, 128]);
        }
        for slice in 0..5 {
            let mut samples = [0; 32];
            if slice == 0 {
                samples[0] = 8191;
            }
            if slice == 4 {
                samples[31] = 8191;
            }
            mix_early_slice(&mut planes, slice, &mut voice, &samples);
        }
        let end = if ramp { 13278 } else { 8191 };
        for (i, plane) in planes.iter().enumerate() {
            if enabled & (1 << i) == 0 {
                assert_eq!(*plane, [0; FRAME_SAMPLES]);
            } else {
                assert_eq!(plane[0], 8191);
                assert!(plane[1..159].iter().all(|&v| v == 0));
                assert_eq!(plane[159], end);
            }
        }
        assert_eq!(voice[9], if ramp { 0xd000 } else { 0x8000 });
        assert_eq!(voice[10], 128);
        assert_eq!(i32::from(voice[0x29]), end);
    }
}

#[test]
fn early_two_voice_fixture_wraps_volume_before_the_next_sample() {
    let mut planes = seed_planes(&[0; 0x40]);
    let mut first = [0; 96];
    first[6] = 8;
    first[9..13].copy_from_slice(&[0xfffe, 2, 0x8000, (-3i16) as u16]);
    let mut second = [0; 96];
    second[9..13].copy_from_slice(&[0x4000, 99, 0, (-256i16) as u16]);
    // Section 4.2's two PCM16 sources after the 0x7fff envelope.
    let a = std::array::from_fn(|i| [8191, -8192, 2047, -2048][i % 4]);
    let b = std::array::from_fn(|i| [4095, -4096, 1023, -1024][i % 4]);
    for slice in 0..5 {
        mix_early_slice(&mut planes, slice, &mut first, &a);
        mix_early_slice(&mut planes, slice, &mut second, &b);
    }
    assert_eq!((planes[0][0], planes[1][0]), (18428, 8191));
    assert_eq!(&first[9..13], &[0x013e, 2, 0x7e20, (-3i16) as u16]);
    assert_eq!((first[0x29] as i16, first[0x2c] as i16), (-20, -2019));
    assert_eq!(&second[9..13], &[0x4000, 99, 0, (-256i16) as u16]);
    assert_eq!((second[0x29] as i16, second[0x2c] as i16), (-512, 0));
}

/// Render the source and envelope of one early AX slice. The caller selects
/// supported input before committing output and applies slice updates first.
#[derive(Default)]
struct SliceTiming {
    source_reads: u32,
    source_ends: u32,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct VoiceTiming {
    scratch: Option<DelayScratch>,
    cycles: u32,
    covered: bool,
    delay_seen: bool,
}

#[cfg(test)]
fn early_voice_samples(
    voice: &mut [u16; 96],
    memory: &mut dyn alchemii_accelerator::Memory,
    coefficients: &[u16],
) -> Option<[i16; 32]> {
    decode_early_slice(voice, memory, coefficients, &mut SliceTiming::default())
}

fn decode_early_slice(
    voice: &mut [u16; 96],
    memory: &mut dyn alchemii_accelerator::Memory,
    coefficients: &[u16],
    timing: &mut SliceTiming,
) -> Option<[i16; 32]> {
    decode_slice(voice, memory, coefficients, timing, None)
}

fn decode_slice(
    voice: &mut [u16],
    memory: &mut dyn alchemii_accelerator::Memory,
    coefficients: &[u16],
    timing: &mut SliceTiming,
    play: Option<Revision>,
) -> Option<[i16; 32]> {
    decode_samples::<32, false>(voice, memory, coefficients, timing, play)
}

// Wii AX's envelope is unsigned. The GameCube paths retain their signed
// envelope and fixed slice size, including the exact renderer.
fn decode_samples<const N: usize, const UNSIGNED_ENVELOPE: bool>(
    voice: &mut [u16],
    memory: &mut dyn alchemii_accelerator::Memory,
    coefficients: &[u16],
    timing: &mut SliceTiming,
    play: Option<Revision>,
) -> Option<[i16; N]> {
    use alchemii_accelerator::Accelerator;
    if voice[7] == 0 {
        return Some([0; N]);
    }
    if voice[7] != 1
        || (play.is_none() && voice[0x1b] != 0)
        || !matches!(voice[0x38], 0 | 0x0a | 0x19)
    {
        return None;
    }
    let converter = voice[4];
    let ratio = u32::from(voice[0x53]) << 16 | u32::from(voice[0x54]);
    if converter > 2 || play.is_none() && converter != 2 && ratio > 8 << 16 {
        return None;
    }
    let taps = if converter == 0 {
        let bank = usize::from(voice[5]) * 512;
        coefficients.get(bank..bank + 512)?
    } else {
        &[]
    };
    let mut decoder = Accelerator::default();
    decoder.write(0xffd1, voice[0x38], memory);
    for (i, &word) in voice[0x39..=0x3e].iter().enumerate() {
        decoder.write(0xffd4 + i as u16, word, memory);
    }
    for (i, &word) in voice[0x3f..=0x4e].iter().enumerate() {
        decoder.write(0xffa0 + i as u16, word, memory);
    }
    decoder.write(0xffde, voice[0x4f], memory);
    for (i, &word) in voice[0x50..=0x52].iter().enumerate() {
        decoder.write(0xffda + i as u16, word, memory);
    }
    let mut phase = u32::from(voice[0x55]);
    let mut history: [i16; 4] = voice[0x56..0x5a]
        .try_into()
        .map(|a: [u16; 4]| a.map(|v| v as i16))
        .expect("fixed AX history or mix block");
    let loop_count = if matches!(play, Some(Revision::Later)) {
        0x61
    } else {
        0x5d
    };
    let mut envelope = voice[0x32];
    let samples = std::array::from_fn(|_| {
        if play.is_some() && voice[7] == 0 {
            envelope = envelope.wrapping_add(voice[0x33]);
            return 0;
        }
        let count = if converter == 2 {
            1
        } else {
            let advanced = u64::from(phase) + u64::from(ratio);
            let count = (advanced >> 16) as u32;
            phase = advanced as u32 & 0xffff;
            count
        };
        timing.source_reads += count;
        for _ in 0..count {
            let (sample, overflow) = decoder.read(0xffdd, memory);
            // Shift by hand: `rotate_left` on the slice calls `memmove`.
            history = [history[1], history[2], history[3], sample as i16];
            if overflow.is_some() {
                timing.source_ends += 1;
                if voice[0x37] == 0 {
                    voice[7] = 0;
                    if play.is_some() {
                        break;
                    }
                } else {
                    decoder.write(0xffda, voice[0x5a], memory);
                    let (newer, older) = if voice[8] == 1 {
                        voice[loop_count] = voice[loop_count].wrapping_add(1);
                        (
                            decoder.read(0xffdb, memory).0,
                            decoder.read(0xffdc, memory).0,
                        )
                    } else {
                        (voice[0x5b], voice[0x5c])
                    };
                    decoder.write(0xffdb, newer, memory);
                    decoder.write(0xffdc, older, memory);
                }
            }
        }
        let sample = match converter {
            0 => {
                let start = (phase >> 9) as usize * 4;
                let sum = history
                    .iter()
                    .zip(&taps[start..start + 4])
                    .map(|(&sample, &tap)| i64::from(sample) * i64::from(tap as i16))
                    .sum::<i64>();
                (sum >> 15).clamp(-32768, 32767) as i32
            }
            1 => {
                let delta = history[3].saturating_sub(history[2]);
                let product = i64::from(delta) * i64::from(phase);
                // Bias a half toward its even integer before the arithmetic shift.
                let increment = (product + 0x7fff + ((product >> 16) & 1)) >> 16;
                i32::from(history[2]) + increment as i32
            }
            _ => i32::from(history[3]),
        };
        let gain = if UNSIGNED_ENVELOPE {
            i32::from(envelope)
        } else {
            i32::from(envelope as i16)
        };
        let mut result = ((sample * gain) >> 15).clamp(-32768, 32767);
        if matches!(play, Some(Revision::Later)) && voice[0x5d] != 0 {
            let input = i64::from(result) * i64::from(voice[0x5f]);
            let previous = i64::from(voice[0x5e] as i16) * i64::from(voice[0x60] as i16);
            result = ((input + previous) >> 15).clamp(-32768, 32767) as i32;
            voice[0x5e] = result as u16;
        }
        envelope = envelope.wrapping_add(voice[0x33]);
        result as i16
    });
    voice[0x32] = envelope;
    voice[0x55] = phase as u16;
    for (dest, sample) in voice[0x56..0x5a].iter_mut().zip(history) {
        *dest = sample as u16;
    }
    for (i, dest) in voice[0x3d..=0x3e].iter_mut().enumerate() {
        *dest = decoder.read(0xffd8 + i as u16, memory).0;
    }
    for (i, dest) in voice[0x50..=0x52].iter_mut().enumerate() {
        *dest = decoder.read(0xffda + i as u16, memory).0;
    }
    Some(samples)
}

/// Stage all five slices without publishing partial results. Report a delay
/// seen in the DMA or a slice update so the list owner hands off at task reply.
/// Preserve its words in the voice but render every slice without delay (02c §4.1.1).
#[cfg(test)]
fn render_early_voice(
    planes: &mut Planes,
    voice: &mut [u16; 96],
    updates: &[u16; 64],
    memory: &mut dyn alchemii_accelerator::Memory,
    coefficients: &[u16],
) -> Option<bool> {
    render_timed_voice(planes, voice, updates, memory, coefficients, false).map(|v| v.delay_seen)
}

fn render_timed_voice(
    planes: &mut Planes,
    voice: &mut [u16; 96],
    updates: &[u16; 64],
    memory: &mut dyn alchemii_accelerator::Memory,
    coefficients: &[u16],
    first: bool,
) -> Option<VoiceTiming> {
    let mut cycles = 283 + 13 * u32::from(first);
    let mut active = 0;
    let mut scratch = None;
    let mut ends = 0;
    let mut covered = true;
    let mut delay_seen = voice[0x1b] != 0;
    let mut next = *voice;
    // A voice that fails leaves the planes as they were. Mix in place and keep each mixed
    // slice's samples to put back, rather than mixing into a copy of all nine planes.
    let mut saved: [Option<[[i32; 32]; 9]>; 5] = [None; 5];
    let mut records = updates.as_chunks::<2>().0;
    let mixed = (|| {
        for slice in 0..5 {
            let (current, rest) = records.split_at_checked(usize::from(next[0x22 + slice]))?;
            records = rest;
            cycles += 4 * current.len() as u32;
            for &[offset, value] in current {
                *next.get_mut(usize::from(offset))? = value;
                delay_seen |= next[0x1b] != 0;
            }
            if next[7] != 0 {
                let enabled = std::mem::take(&mut next[0x1b]);
                let (converter, format, ramp, looping) =
                    (next[4], next[0x38], next[6] & 8 != 0, next[0x37] != 0);
                let mut timing = SliceTiming::default();
                let samples = decode_early_slice(&mut next, memory, coefficients, &mut timing)?;
                let reads = timing.source_reads;
                let (base, group_cost) = if converter == 0 { (1053, 5) } else { (1112, 3) };
                cycles += base + 4 * reads - group_cost * (reads / 4)
                    + 160 * u32::from(ramp)
                    + timing.source_ends * if looping { 22 } else { 14 };
                ends += timing.source_ends;
                active += 1;
                scratch = Some(DelayScratch::from_slice(active, samples));
                covered &= matches!((converter, format), (1, 0) | (0, 0 | 0x0a))
                    && next[5] <= 1
                    && matches!(next[6], 0 | 8)
                    && next[8] == 0
                    && (11..=50).contains(&reads);
                next[0x1b] = enabled;
                saved[slice] = Some(std::array::from_fn(|plane| {
                    *planes[plane][slice * 32..]
                        .first_chunk()
                        .expect("fixed AX history or mix block")
                }));
                mix_early_slice(planes, slice, &mut next, &samples);
            }
        }
        Some(())
    })();
    if mixed.is_none() {
        for (slice, saved) in saved.iter().enumerate() {
            if let Some(saved) = saved {
                for (plane, saved) in planes.iter_mut().zip(saved) {
                    plane[slice * 32..][..32].copy_from_slice(saved);
                }
            }
        }
        return None;
    }
    *voice = next;
    let count = updates.len() / 2 - records.len();
    covered &= !delay_seen && active > 0 && ends <= 1 && matches!(count, 0 | 1 | 2 | 4);
    Some(VoiceTiming {
        scratch,
        cycles,
        covered,
        delay_seen,
    })
}

#[test]
fn slice_updates_are_ordered_and_an_uncovered_voice_publishes_nothing() {
    struct NoSource;
    impl alchemii_accelerator::Memory for NoSource {
        fn read(&self, _: u32) -> u8 {
            unreachable!("zero ratio consumes no source samples");
        }
        fn write(&mut self, _: u32, _: u8) {
            unreachable!();
        }
    }
    let mut initial = [0; 96];
    initial[4] = 1;
    initial[7] = 1;
    initial[9] = 0x8000;
    initial[0x32] = 0x4000;
    initial[0x58] = 1000;
    initial[0x59] = 1000;
    initial[0x22..0x27].copy_from_slice(&[0, 2, 1, 1, 1]);
    let mut updates = [0; 64];
    updates[..10].copy_from_slice(&[9, 0, 9, 0x4000, 7, 0, 7, 1, 0x32, 0x2000]);
    let mut voice = initial;
    let mut planes = [[0; FRAME_SAMPLES]; 9];
    render_early_voice(&mut planes, &mut voice, &updates, &mut NoSource, &[]).unwrap();
    for (slice, expected) in planes[0]
        .as_chunks::<32>()
        .0
        .iter()
        .zip([500, 250, 0, 250, 125])
    {
        assert_eq!(slice, &[expected; 32]);
    }
    assert_eq!(voice[0x29], 125);
    for (offset, value) in [(96, 0), (7, 2)] {
        let mut planes = [[71; FRAME_SAMPLES]; 9];
        let mut voice = initial;
        updates[8..10].copy_from_slice(&[offset, value]);
        assert_eq!(
            render_early_voice(&mut planes, &mut voice, &updates, &mut NoSource, &[]),
            None
        );
        assert_eq!(voice, initial);
        assert_eq!(planes, [[71; FRAME_SAMPLES]; 9]);
    }
    // The delay words survive both a DMA and slice writes. Flipping the
    // enable twice still forces the next checkpoint to hand off.
    for (initial_enable, set, clear) in [(1, 0, 0), (0, 1, 0), (0, 1, 1)] {
        let mut base = initial;
        base[0x22..0x27].copy_from_slice(&[0, 0, 1, 1, 1]);
        base[0x1b] = initial_enable;
        base[0x1c..0x22].copy_from_slice(&[0, 0xc000, 4, 8, 11, 16]);
        let mut writes = [0; 64];
        writes[..6].copy_from_slice(&[0x1b, set, 0x21, 22, 0x1b, clear]);
        let mut plain = base;
        plain[0x1b] = 0;
        let mut no_delay = writes;
        no_delay[1] = 0;
        no_delay[5] = 0;
        let mut a = [[0; FRAME_SAMPLES]; 9];
        let mut b = a;
        assert_eq!(
            render_early_voice(&mut a, &mut plain, &no_delay, &mut NoSource, &[]),
            Some(false)
        );
        assert_eq!(
            render_early_voice(&mut b, &mut base, &writes, &mut NoSource, &[]),
            Some(true)
        );
        assert_eq!(a, b);
        assert_eq!(base[0x1b], clear);
        assert_eq!(base[0x21], 22);
        plain[0x1b] = clear;
        assert_eq!(plain, base);
    }
    initial[0x26] = 33;
    let mut voice = initial;
    let mut planes = [[71; FRAME_SAMPLES]; 9];
    assert_eq!(
        render_early_voice(&mut planes, &mut voice, &updates, &mut NoSource, &[]),
        None
    );
    assert_eq!(voice, initial);
    assert_eq!(planes, [[71; FRAME_SAMPLES]; 9]);
}

#[test]
fn early_linear_converter_rounds_the_saturated_increment_to_nearest_even() {
    struct NoSource;
    impl alchemii_accelerator::Memory for NoSource {
        fn read(&self, _: u32) -> u8 {
            unreachable!()
        }
        fn write(&mut self, _: u32, _: u8) {
            unreachable!()
        }
    }
    for (x, y, phase, expected) in [
        (1i16, 2i16, 0x7fff, -1),
        (1, 2, 0x8000, -1),
        (1, 2, 0x8001, -2),
        (2, 1, 0x7fff, -2),
        (2, 1, 0x8000, -2),
        (2, 1, 0x8001, -1),
        (-32768, 32767, 0, 32767),
        (-32768, 32767, 513, 32512),
        (-32768, 32767, 0x8000, 16384),
        (-32768, 32767, 0xffff, 1),
        (32767, -32768, 0, -32767),
        (32767, -32768, 0x8000, -16383),
        (32767, -32768, 0xffff, 1),
        (16633, -20503, 16383, -8441),
        (16633, -20503, 16385, -8441),
    ] {
        let mut voice = [0; 96];
        voice[4] = 1;
        voice[7] = 1;
        voice[0x32] = 0x8000;
        voice[0x55] = phase;
        voice[0x58] = x as u16;
        voice[0x59] = y as u16;
        assert_eq!(
            early_voice_samples(&mut voice, &mut NoSource, &[]).unwrap(),
            [expected; 32]
        );
    }
}

#[test]
fn early_pcm_rate_converters_preserve_phase_and_decoder_state_across_lists() {
    struct Ramp;
    impl alchemii_accelerator::Memory for Ramp {
        fn read(&self, addr: u32) -> u8 {
            let index = (addr / 2).wrapping_sub(0x1000);
            let sample = if index < 320 {
                (64 * (index + 1)) as u16
            } else {
                0
            };
            sample.to_be_bytes()[(addr & 1) as usize]
        }
        fn write(&mut self, _: u32, _: u8) {
            unreachable!()
        }
    }
    // Exact fixture: PCM16 ramp, phase 0.25, unity envelope minus one.
    let core = alchemii_dsp::Core::new();
    for (mode, ratio_high, first, next, cursor) in [
        (
            0,
            0,
            [0, 0, 0, 15, 46],
            [5038, 5070, 5102, 5134, 5166],
            0x1050,
        ),
        (
            1,
            0,
            [0, 15, 47, 79, 111],
            [5103, 5135, 5167, 5199, 5231],
            0x1050,
        ),
        (
            0,
            1,
            [0, 78, 174, 270, 366],
            [15342, 15438, 15534, 15630, 15726],
            0x10f0,
        ),
        (
            1,
            1,
            [47, 143, 239, 335, 431],
            [15407, 15503, 15599, 15695, 15791],
            0x10f0,
        ),
        (
            2,
            1,
            [63, 127, 191, 255, 319],
            [10303, 10367, 10431, 10495, 10559],
            0x10a0,
        ),
    ] {
        let mut voice = [0; 96];
        voice[4] = mode;
        voice[7] = 1;
        voice[8] = 1;
        voice[0x32] = 0x7fff;
        voice[0x38] = 0x0a;
        voice[0x3c] = 0x1fff;
        voice[0x3e] = 0x1000;
        voice[0x4f] = 0x0800;
        voice[0x53] = ratio_high;
        voice[0x54] = 0x8000;
        voice[0x55] = 0x4000;
        for (list, expected) in [first, next].into_iter().enumerate() {
            for slice in 0..5 {
                let samples =
                    early_voice_samples(&mut voice, &mut Ramp, core.coefficients()).unwrap();
                if slice == 0 {
                    assert_eq!(samples[..5], expected, "mode {mode}, list {list}");
                }
            }
            if list == 0 {
                assert_eq!(voice[0x3e], cursor);
                assert_eq!(voice[0x55], 0x4000);
                assert_eq!(voice[0x51], (cursor - 0x1000) * 64);
                assert_eq!(voice[0x59], voice[0x51]);
            }
        }
    }
}

/// Main and aux DMA payloads use contiguous signed 32-bit L/R/S planes.
type BusPlanes = [[i32; FRAME_SAMPLES]; 3];

fn export_planes(planes: &Planes, bus: usize) -> [u8; FRAME_SAMPLES * 12] {
    let mut bytes = [0; FRAME_SAMPLES * 12];
    for (word, value) in bytes
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(planes[3 * bus..3 * bus + 3].iter().flatten())
    {
        *word = value.to_be_bytes();
    }
    bytes
}

/// Compute the replacement Main planes from the bytes visible at the return
/// DMA. Keeping this separate from the send permits aliased buffers and CPU
/// writes between the two transfers. Unqualified overflow leaves Main intact.
fn add_return(planes: &mut Planes, bytes: &[u8; FRAME_SAMPLES * 12]) -> Option<()> {
    let mut next: BusPlanes = planes[..3].try_into().expect("fixed-width slice");
    for (dest, word) in next.iter_mut().flatten().zip(bytes.as_chunks::<4>().0) {
        *dest = dest.checked_add(i32::from_be_bytes(*word))?;
    }
    planes[..3].copy_from_slice(&next);
    Some(())
}

/// Early AX 0x07/0x11 read a single plane and replace Main. 0x11 negates
/// the left channel. The out-of-range negation still needs an exact fixture.
fn load_main(
    planes: &mut Planes,
    bytes: &[u8; FRAME_SAMPLES * 4],
    negate_left: bool,
) -> Option<()> {
    let mono: [i32; FRAME_SAMPLES] =
        std::array::from_fn(|i| i32::from_be_bytes(bytes.as_chunks::<4>().0[i]));
    if negate_left && mono.contains(&i32::MIN) {
        return None;
    }
    for (i, &value) in mono.iter().enumerate() {
        planes[0][i] = if negate_left { -value } else { value };
        planes[1][i] = value;
        planes[2][i] = 0;
    }
    Some(())
}

#[test]
fn early_aux_exports_and_returns_observe_the_cpu_buffer_at_read_time() {
    for bus in [1, 2] {
        let mut planes = seed_planes(&[0; 0x40]);
        for channel in &mut planes[3 * bus..3 * bus + 3] {
            channel[0] = 8191;
            channel[159] = 8191;
        }
        let send = export_planes(&planes, bus);
        // Identical addresses, with no intervening writes, return the exported data.
        add_return(&mut planes, &send).unwrap();
        for channel in &planes[..3] {
            assert_eq!((channel[0], channel[159]), (8191, 8191));
        }
        planes[..3].fill([0; FRAME_SAMPLES]);
        // The external effect writes disjoint return planes before the return DMA.
        let mut effects = [0; FRAME_SAMPLES * 12];
        for (channel, sample) in [1000_i32, -2000, 3000].into_iter().enumerate() {
            effects[channel * 640..][..4].copy_from_slice(&sample.to_be_bytes());
        }
        add_return(&mut planes, &effects).unwrap();
        assert_eq!(
            [planes[0][0], planes[1][0], planes[2][0]],
            [1000, -2000, 3000]
        );
        assert!(planes[..3].iter().all(|c| c[159] == 0));
        let mut mono = [0; FRAME_SAMPLES * 4];
        mono[..4].copy_from_slice(&17i32.to_be_bytes());
        load_main(&mut planes, &mono, true).unwrap();
        assert_eq!([planes[0][0], planes[1][0], planes[2][0]], [-17, 17, 0]);
        assert_eq!(export_planes(&planes, bus), send);
        mono[4..8].copy_from_slice(&i32::MIN.to_be_bytes());
        let before = planes;
        assert!(load_main(&mut planes, &mono, true).is_none());
        assert_eq!(planes, before);
    }
}

/// The early AX program preserves the most recent active slice across lists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(in crate::hw::dsp) struct DelayScratch {
    pub(super) address: usize,
    pub(super) words: [i16; 32],
}

impl DelayScratch {
    fn from_slice(active: u32, words: [i16; 32]) -> Self {
        Self {
            address: 0xcc0 + 32 * active as usize,
            words,
        }
    }
}

/// Melee's measured list has constant plane volumes. The address of a stopped
/// voice's write is fixed by an earlier voice and is independent of its buffer.
fn measured_melee_voice(v: &[u16; 96]) -> bool {
    if v[7] == 0 && v[0x22..0x27] == [0; 5] {
        return true;
    }
    if v[7] != 1 || v[6] > 3 || v[0x22..0x27] != [0; 5] {
        return false;
    }
    let ratio = u32::from(v[0x53]) << 16 | u32::from(v[0x54]);
    if v[0x1b] != 0 {
        v[4] == 0
            && v[5] == 0
            && v[8] == 0
            && matches!(v[0x38], 0 | 0x0a)
            && (8192..=117448).contains(&ratio)
            && (1..=3).contains(&v[6])
            && v[9..0x1b]
                .as_chunks::<2>()
                .0
                .iter()
                .all(|pair| pair[1] == 0)
            && [0x15, 0x17, 0x19].into_iter().all(|i| v[i] == 0)
            && (-20..=0).contains(&(v[0x33] as i16))
            && v[0x1e..0x22].iter().all(|&p| p <= 1)
    } else {
        v[4] == 0
            && v[5] == 0
            && v[8] == 0
            && v[0x38] == 0
            && match v[6] {
                0 => ratio <= 65536,
                2 => (45158..=65536).contains(&ratio),
                3 => (24576..=65536).contains(&ratio),
                _ => false,
            }
    }
}

fn render_melee_voice(
    planes: &mut Planes,
    v: &mut [u16; 96],
    memory: &mut dyn alchemii_accelerator::Memory,
    coef: &[u16],
    first: bool,
    history: [i16; 32],
    updates: &[u16; 64],
) -> Option<VoiceTiming> {
    let mut previous = history;
    let mut active = 0;
    let delay = v[0x1b];
    let mut cycles = 283 + 13 * u32::from(first) + 31 * u32::from(delay != 0);
    let mut records = updates.as_chunks::<2>().0;
    for slice in 0..5 {
        let (applied, rest) = records.split_at_checked(usize::from(v[0x22 + slice]))?;
        records = rest;
        for &[index, value] in applied {
            *v.get_mut(usize::from(index))? = value;
        }
        cycles += 4 * applied.len() as u32;
        if v[7] == 0 {
            continue;
        }
        let mut timing = SliceTiming::default();
        let converter = v[4];
        v[0x1b] = 0;
        let samples = decode_early_slice(v, memory, coef, &mut timing)?;
        v[0x1b] = delay;
        let (base, group) = if converter == 0 { (1053, 5) } else { (1112, 3) };
        let n = timing.source_reads;
        cycles += base + 4 * n - group * (n / 4)
            + timing.source_ends * if v[0x37] == 0 { 14 } else { 22 }
            + 409 * (v[6] & 3).count_ones();
        active += 1;
        if delay != 0 {
            cycles += 23;
            let channels: [[i16; 32]; 2] = std::array::from_fn(|side| {
                std::array::from_fn(|i| {
                    let k = i + usize::from(v[0x1e + side]);
                    if k < 32 { previous[k] } else { samples[k - 32] }
                })
            });
            mix_early_channels(planes, slice, v, &channels[0], &channels[1]);
            let moved = v[0x1e..0x20] != v[0x20..0x22];
            for i in 0x1e..=0x1f {
                v[i] = v[i + 2];
            }
            cycles += u32::from(moved);
        } else {
            mix_early_slice(planes, slice, v, &samples);
        }
        previous = samples;
    }
    Some(VoiceTiming {
        cycles,
        covered: true,
        delay_seen: false,
        scratch: (active > 0).then(|| DelayScratch::from_slice(active, previous)),
    })
}
