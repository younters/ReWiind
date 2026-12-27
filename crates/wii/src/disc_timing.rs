//! How long the drive takes to get to a read, spec 02a section 11.4.

/// The drive reads whole blocks of this size and still holds the last one.
const BLOCK: u64 = 0x8000;
/// A seek this long, or longer, costs the full seek time.
const FAR: u64 = 0x2000_0000;

/// Microseconds from the command until data at `offset` passes the head, with the last
/// transfer or seek having ended at `position`.
pub fn positioning_us(
    position: Option<u64>,
    offset: u64,
    seek_us: u32,
    bytes_per_second: u32,
) -> u32 {
    let Some(position) = position else {
        return seek_us;
    };
    let held = position.saturating_sub(1) / BLOCK * BLOCK;
    if (held..=position).contains(&offset) {
        return 0;
    }
    let near = u64::from(seek_us / 4);
    let distance = offset.abs_diff(position).min(FAR);
    // The head's travel grows with the square root of the distance.
    let travel = (distance * 1_000_000 / FAR * 1_000_000).isqrt();
    let seek = near + (u64::from(seek_us) - near) * travel / 1_000_000;
    let time = if offset > position {
        // The disc turns past a short gap sooner than the head moves over it.
        seek.min((distance * 1_000_000).div_ceil(u64::from(bytes_per_second.max(1))))
    } else {
        seek
    };
    time as u32
}

#[cfg(test)]
mod tests {
    use super::positioning_us;

    const MIB: u64 = 1 << 20;

    fn at(position: u64, offset: u64) -> u32 {
        positioning_us(Some(position), offset, 10_000, 2_500_000)
    }

    #[test]
    fn positioning_depends_on_the_distance() {
        assert_eq!(positioning_us(None, 0, 10_000, 2_500_000), 10_000);
        // On from the last read, and again inside the block it ended in.
        assert_eq!(at(0x1_0000, 0x1_0000), 0);
        assert_eq!(at(0x1_0020, 0x1_0018), 0);
        assert_eq!(at(0x1_0020, 0x1_0000), 0);
        assert_eq!(at(0x1_0000, 0x8000), 0);
        // The block before is gone.
        assert!(at(0x1_0020, 0xffe0) >= 2_500);
        // A short skip forward reads on; a longer one seeks.
        assert_eq!(at(0x1_0000, 0x1_0000 + 2_500), 1_000);
        assert!((2_500..3_000).contains(&at(0, MIB)));
        assert_eq!(at(0, 128 * MIB), 6_250);
        assert_eq!(at(0, 512 * MIB), 10_000);
        assert_eq!(at(4096 * MIB, 0), 10_000);
        // Never more than the flat seek time, and never less for going further.
        let mut last = 0;
        for shift in 9..33 {
            let time = at(0, 1 << shift);
            assert!((last..=10_000).contains(&time));
            last = time;
        }
    }

    #[test]
    fn positioning_accepts_any_configuration() {
        for (seek, rate) in [(0, 0), (0, 1), (u32::MAX, 0), (u32::MAX, u32::MAX)] {
            for offset in [0, 1, u64::from(u32::MAX) * 4] {
                assert!(positioning_us(Some(MIB), offset, seek, rate) <= seek);
            }
        }
    }
}
