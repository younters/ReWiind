//! Pure JAudio operations covered by spec 02c. These are exercised by fixtures
//! while profile activation is pending.

#[cfg(test)]
#[derive(Clone, Copy)]
enum Protocol {
    Jac,
    Counted,
}

/// Check the size of a complete acknowledgement, setup, render or transfer
/// packet. The transport owns the counted-mail prefix and rendering sync.
#[cfg(test)]
fn command(protocol: Protocol, mails: &[u32]) -> Option<(u8, u16)> {
    let header = *mails.first()?;
    if header & 0x8000_0000 == 0 {
        return None;
    }
    let opcode = ((header >> 24) & 0x7f) as u8;
    let count = match (protocol, opcode) {
        (_, 0x00 | 0x03) => 1,
        (_, 0x01) => 5,
        (_, 0x02) | (Protocol::Counted, 0x04..=0x07 | 0x09) => 3,
        // The transform and associated effects need reference verification.
        _ => return None,
    };
    (mails.len() == count).then_some((opcode, header as u16))
}

#[derive(Clone, Copy)]
enum AfcFormat {
    FourBit,
    TwoBit,
}

/// Decode exactly one packet. Histories are newest first, including at a loop
/// where the caller supplies the guest's restored context.
fn decode_afc(
    format: AfcFormat,
    bytes: &[u8],
    coefficients: &[[i16; 2]; 16],
    history: &mut [i16; 2],
) -> Option<[i16; 16]> {
    let bits = match format {
        AfcFormat::FourBit => 4,
        AfcFormat::TwoBit => 2,
    };
    let (&header, codes) = bytes.split_first()?;
    if codes.len() != 16 * bits / 8 {
        return None;
    }
    let scale = 1_i64 << (header >> 4);
    let [c1, c2] = coefficients[usize::from(header & 15)].map(i64::from);
    Some(std::array::from_fn(|sample| {
        let bit = sample * bits;
        let packed = codes[bit / 8] << (bit % 8);
        let code = i64::from((packed as i8) >> (8 - bits));
        let [h1, h2] = history.map(i64::from);
        let decoded = sample_i16((2048 * code * scale + c1 * h1 + c2 * h2) >> 11);
        *history = [decoded, history[0]];
        decoded
    }))
}

fn sample_i16(value: i64) -> i16 {
    value.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16
}

/// Resample one 80-sample block from a window starting with the four carried
/// samples. Return the new fraction and retained samples for the next block.
fn resample(
    source: &[i16],
    phases: &[[i16; 4]; 64],
    fraction: u16,
    ratio: u16,
) -> Option<([i16; 80], u16, [i16; 4])> {
    if fraction >= 0x1000 {
        return None;
    }
    let mut position = usize::from(fraction);
    let ratio = usize::from(ratio);
    let last = position + 80 * ratio;
    let carried = source
        .get((last >> 12)..(last >> 12) + 4)?
        .try_into()
        .ok()?;
    let output = if ratio >= 0x4000 {
        std::array::from_fn(|_| {
            position += ratio;
            source[position >> 12]
        })
    } else {
        std::array::from_fn(|_| {
            let index = position >> 12;
            let taps = &phases[(position & 0xfff) >> 6];
            position += ratio;
            let product: i64 = source[index..index + 4]
                .iter()
                .zip(taps)
                .map(|(&sample, &tap)| i64::from(sample) * i64::from(tap))
                .sum();
            sample_i16(product >> 15)
        })
    };
    Some((output, (last & 0xfff) as u16, carried))
}

#[test]
fn distinguishes_the_two_mail_protocols() {
    let setup = [
        0x8100_0040,
        0x8000_1000,
        0x8000_2000,
        0x8000_3000,
        0x8000_4000,
    ];
    assert_eq!(command(Protocol::Jac, &setup), Some((1, 64)));
    assert_eq!(command(Protocol::Counted, &setup), Some((1, 64)));
    assert_eq!(command(Protocol::Counted, &setup[..4]), None);
    assert_eq!(command(Protocol::Jac, &[0x8600_0010, 0, 0]), None);
    assert_eq!(
        command(Protocol::Counted, &[0x8600_0010, 0, 0]),
        Some((6, 16))
    );
    assert_eq!(command(Protocol::Jac, &[0x8c00_0000, 0, 0]), None);
    assert_eq!(command(Protocol::Counted, &[0x8800_0000, 0, 0]), None);
    assert_eq!(command(Protocol::Counted, &[0x0000_0000]), None);
}

#[test]
fn decodes_afc_code_order_and_restores_loop_history() {
    let mut coefficients = [[0, 0]; 16];
    let mut history = [0, 0];
    let four_bit = [0x10, 0x78, 0, 0, 0, 0, 0, 0, 0];
    let two_bit = [0x10, 0x1b, 0, 0, 0];
    let decoded = decode_afc(AfcFormat::FourBit, &four_bit, &coefficients, &mut history).unwrap();
    assert_eq!(decoded[..2], [14, -16]);
    let decoded = decode_afc(AfcFormat::TwoBit, &two_bit, &coefficients, &mut history).unwrap();
    assert_eq!(decoded[..4], [0, 2, -4, -2]);

    coefficients[3] = [2048, 0];
    for (format, bytes) in [
        (AfcFormat::FourBit, &[3, 0, 0, 0, 0, 0, 0, 0, 0][..]),
        (AfcFormat::TwoBit, &[3, 0, 0, 0, 0][..]),
    ] {
        history = [-123, 73];
        assert!(decode_afc(format, &bytes[1..], &coefficients, &mut history).is_none());
        assert_eq!(history, [-123, 73]);
        assert_eq!(
            decode_afc(format, bytes, &coefficients, &mut history),
            Some([-123; 16])
        );
        assert_eq!(history, [-123, -123]);
    }
}

#[test]
fn resampling_uses_four_carried_samples_and_advances_before_integer_selection() {
    let source = std::array::from_fn::<_, 324, _>(|i| i as i16 * 2);
    let mut phases = [[0, 0, 0, 0]; 64];
    phases[0] = [16384, 16384, 0, 0];
    phases[32] = [0, 16384, 16384, 0];
    let (samples, remainder, carried) = resample(&source, &phases, 0x800, 0x800).unwrap();
    assert_eq!(samples[..5], [3, 3, 5, 5, 7]);
    assert_eq!(remainder, 0x800);
    assert_eq!(carried, [80, 82, 84, 86]);

    let (samples, remainder, carried) = resample(&source, &phases, 0, 0x4000).unwrap();
    assert_eq!(samples[..3], [8, 16, 24]);
    assert_eq!(samples[79], 640);
    assert_eq!(remainder, 0);
    assert_eq!(carried, [640, 642, 644, 646]);
    assert!(resample(&source[..323], &phases, 0, 0x4000).is_none());
}

// Native protocol and rendering for spec 02c sections 3 and 8.
mod play;
pub(in crate::hw::dsp) use play::{Action, JAudio};
