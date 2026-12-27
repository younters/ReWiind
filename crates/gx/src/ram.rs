//! Guest RAM borrowed for the duration of a GX draw.

#[derive(Clone, Copy)]
pub struct Bank<'a>(&'a [u8]);

impl<'a> Bank<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self(bytes)
    }

    #[inline(always)]
    pub(crate) fn as_slice(&self) -> &'a [u8] {
        self.0
    }

    #[inline(always)]
    pub fn chunk<const N: usize>(&self, offset: usize) -> Option<[u8; N]> {
        self.0.get(offset..)?.first_chunk().copied()
    }

    #[inline(always)]
    pub fn copy_to(&self, offset: usize, out: &mut [u8]) -> bool {
        let Some(bytes) = self.0.get(offset..).and_then(|rest| rest.get(..out.len())) else {
            return false;
        };
        out.copy_from_slice(bytes);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::Bank;

    #[test]
    fn reads_stay_inside_the_bank() {
        let bytes: Vec<u8> = (0..40).collect();
        let bank = Bank::new(&bytes);
        assert_eq!(bank.chunk::<4>(36), Some([36, 37, 38, 39]));
        assert_eq!(bank.chunk::<4>(37), None);
        assert_eq!(bank.chunk::<1>(usize::MAX), None);
        for len in 0..=40 {
            let mut out = vec![0xee; len];
            assert!(bank.copy_to(40 - len, &mut out));
            assert_eq!(out, bytes[40 - len..]);
            let mut out = vec![0xee; len + 1];
            assert!(!bank.copy_to(40 - len, &mut out));
            assert!(out.iter().all(|&byte| byte == 0xee));
        }
    }
}
