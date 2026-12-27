use alchemii_gx::State;

pub(super) fn signed24(value: i32) -> i32 {
    (value << 8) >> 8
}

#[derive(Clone, Copy, Default)]
pub(super) struct Lookup {
    pub map: usize,
    pub coord: usize,
    pub shift: [u32; 2],
}

impl Lookup {
    pub fn new(state: &State, index: usize) -> Self {
        let reference = state.bp(0x27) >> (6 * index);
        let scale = state.bp(0x25 + (index / 2) as u8) >> (8 * (index % 2));
        Self {
            map: (reference & 7) as usize,
            coord: (reference >> 3 & 7) as usize,
            shift: [scale & 15, scale >> 4 & 15],
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Indirect {
    pub lookup: Option<usize>,
    pub active: bool,
    bits: u32,
    bump: usize,
    bias: u32,
    wrap: [u32; 2],
    kind: u32,
    exponent: i32,
    matrix: [[i32; 3]; 2],
    add_previous: bool,
}

impl Indirect {
    pub fn new(state: &State, index: usize, lookup_count: usize) -> Self {
        let command = state.bp(0x10 + index as u8);
        let matrix_id = (command >> 9) & 3;
        let bump = (command >> 7 & 3) as usize;
        let lookup = (command & 3) as usize;
        let kind = (command >> 11) & 3;
        let mut result = Self {
            lookup: (lookup < lookup_count && (matrix_id != 0 || bump != 0)).then_some(lookup),
            active: command & 0x17_ff80 != 0,
            bits: [8, 5, 4, 3][(command >> 2 & 3) as usize],
            bump,
            bias: command >> 4 & 7,
            wrap: [command >> 13 & 7, command >> 16 & 7],
            kind,
            add_previous: command & (1 << 20) != 0,
            ..Self::default()
        };
        if matrix_id != 0 {
            let start = 0x06 + 3 * (matrix_id as u8 - 1);
            let [a, b, c] = [start, start + 1, start + 2].map(|i| state.bp(i));
            let signed11 = |value: u32| (value as i32) << 21 >> 21;
            result.matrix = [
                [a, b, c].map(signed11),
                [a, b, c].map(|v| signed11(v >> 11)),
            ];
            result.exponent = ((a >> 22) | (b >> 22) << 2 | (c >> 22) << 4) as i32 - 17;
        } else {
            result.kind = 3;
        }
        result
    }

    pub fn adds_previous(self) -> bool {
        self.add_previous
    }

    pub fn apply(self, st: [i32; 2], previous: [i32; 2], indirect: [u8; 3]) -> ([i32; 2], u8) {
        let bump = if self.bump == 0 {
            0
        } else {
            let mask = match self.bits {
                5 => 0xe0,
                4 => 0xf0,
                _ => 0xf8,
            };
            indirect[self.bump - 1] & mask
        };
        let values = std::array::from_fn::<_, 3, _>(|i| {
            let value = i32::from(indirect[i]) & ((1 << self.bits) - 1);
            value
                + if self.bias & (1 << i) != 0 {
                    if self.bits == 8 { -128 } else { 1 }
                } else {
                    0
                }
        });
        let offset = match self.kind {
            0 => self
                .matrix
                .map(|[a, b, c]| (a * values[0] + b * values[1] + c * values[2]) >> 3),
            1 | 2 => {
                st.map(|v| ((i64::from(v) * i64::from(values[self.kind as usize - 1])) >> 8) as i32)
            }
            _ => [0; 2],
        };
        let coord = std::array::from_fn(|i| {
            let regular = match self.wrap[i] {
                n @ 1..=5 => st[i] & ((32768 >> (n - 1)) - 1),
                6 => 0,
                _ => st[i],
            };
            let delta = if self.exponent < 0 {
                offset[i] >> -self.exponent
            } else if self.exponent >= 24 {
                0
            } else {
                offset[i] << self.exponent
            };
            let last = if self.add_previous { previous[i] } else { 0 };
            signed24(regular.wrapping_add(delta).wrapping_add(last))
        });
        (coord, bump)
    }
}
