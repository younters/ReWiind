//! Yaz0, the compression of some module files (spec 05 section 3.1 item 2).

pub const MAGIC: &[u8; 4] = b"Yaz0";
pub const HEADER: usize = 16;

/// The decoded size a Yaz0 header states, if `bytes` start with one.
pub fn decoded_size(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < HEADER || &bytes[..4] != MAGIC {
        return None;
    }
    Some(u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize)
}

/// Decodes the first `want` bytes of the output (at most the stated decoded size). `None`
/// when the input runs out first or a copy reaches before the start of the output.
pub fn decode(bytes: &[u8], want: usize) -> Option<Vec<u8>> {
    let want = want.min(decoded_size(bytes)?);
    let mut output = Vec::with_capacity(want);
    let mut input = bytes[HEADER..].iter().copied();
    while output.len() < want {
        let code = input.next()?;
        for bit in (0..8).rev() {
            if output.len() >= want {
                break;
            }
            if code & (1 << bit) != 0 {
                output.push(input.next()?);
                continue;
            }
            let b0 = input.next()?;
            let b1 = input.next()?;
            let distance = ((usize::from(b0 & 0x0f) << 8) | usize::from(b1)) + 1;
            let length = match b0 >> 4 {
                0 => usize::from(input.next()?) + 0x12,
                n => usize::from(n) + 2,
            };
            let start = output.len().checked_sub(distance)?;
            // The copy may overlap its own output, so it goes byte by byte.
            for i in 0..length.min(want - output.len()) {
                output.push(output[start + i]);
            }
        }
    }
    Some(output)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn file(size: u32, groups: &[u8]) -> Vec<u8> {
        let mut bytes = MAGIC.to_vec();
        bytes.extend(size.to_be_bytes());
        bytes.extend([0; 8]);
        bytes.extend(groups);
        bytes
    }

    #[test]
    fn literals_short_and_long_copies_and_overlap() {
        // Four literals "abcd"; a 3-byte copy from distance 4 ("abc"); a copy of 0x12 + 1 bytes
        // from distance 1 that repeats the last byte.
        let bytes = file(
            4 + 3 + 0x13,
            &[
                0b1111_0000,
                b'a',
                b'b',
                b'c',
                b'd',
                0x10,
                0x03,
                0x00,
                0x00,
                0x01,
            ],
        );
        let decoded = decode(&bytes, usize::MAX).unwrap();
        let mut expected = b"abcdabc".to_vec();
        expected.extend([b'c'; 0x13]);
        assert_eq!(decoded, expected);
        assert_eq!(decode(&bytes, 5).unwrap(), b"abcda");
    }

    #[test]
    fn malformed_input_is_rejected() {
        assert_eq!(decode(&file(8, &[0xff, b'a']), usize::MAX), None);
        assert_eq!(decode(&file(4, &[0x00, 0x00, 0x05]), usize::MAX), None);
        assert_eq!(decoded_size(b"Yaz1\0\0\0\x10\0\0\0\0\0\0\0\0"), None);
    }
}
