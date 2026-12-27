//! The instruction lines that have been fetched (spec 01 section 7).

use crate::LineMap;

/// Remembered 32-byte lines by physical address. They are kept by 4 KiB page, so that one lookup
/// finds which lines of a page are remembered.
#[derive(Default)]
pub(crate) struct Remembered {
    pages: LineMap<Box<Page>>,
}

struct Page {
    /// Bit `n` is set while line `n` is remembered.
    known: u128,
    lines: [[u8; 32]; 128],
}

/// The page of a line and the line's place in it.
#[inline]
fn place(line: u32) -> (u32, usize) {
    (line >> 12, (line >> 5) as usize & 127)
}

impl Remembered {
    #[inline]
    pub(crate) fn get(&self, line: &u32) -> Option<&[u8; 32]> {
        let (page, at) = place(*line);
        let page = self.pages.get(&page)?;
        (page.known >> at & 1 != 0).then(|| &page.lines[at])
    }

    #[inline]
    pub(crate) fn contains_key(&self, line: &u32) -> bool {
        self.get(line).is_some()
    }

    pub(crate) fn insert(&mut self, line: u32, bytes: [u8; 32]) {
        let (page, at) = place(line);
        let page = self.pages.entry(page).or_insert_with(|| {
            Box::new(Page {
                known: 0,
                lines: [[0; 32]; 128],
            })
        });
        page.known |= 1 << at;
        page.lines[at] = bytes;
    }

    pub(crate) fn remove(&mut self, line: &u32) {
        let (number, at) = place(*line);
        if let Some(page) = self.pages.get_mut(&number) {
            page.known &= !(1 << at);
            if page.known == 0 {
                self.pages.remove(&number);
            }
        }
    }

    pub(crate) fn clear(&mut self) {
        self.pages.clear();
    }

    pub(crate) fn len(&self) -> usize {
        let known = self.pages.values().map(|page| page.known.count_ones());
        known.sum::<u32>() as usize
    }

    /// Every line, in no particular order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (u32, &[u8; 32])> {
        self.pages.iter().flat_map(|(&number, page)| {
            let lines = (0..128).filter(|at| page.known >> at & 1 != 0);
            lines.map(move |at| (number << 12 | (at as u32) << 5, &page.lines[at]))
        })
    }

    /// Which lines of the page `number` are remembered with other bytes than `memory` has.
    pub(crate) fn changed(&self, number: u32, memory: &[u8]) -> u128 {
        let Some(page) = self.pages.get(&number) else {
            return 0;
        };
        let mut changed = 0;
        let mut left = page.known;
        while left != 0 {
            let at = left.trailing_zeros() as usize;
            left &= left - 1;
            changed |= u128::from(memory[32 * at..][..32] != page.lines[at]) << at;
        }
        changed
    }
}

impl std::ops::Index<&u32> for Remembered {
    type Output = [u8; 32];

    fn index(&self, line: &u32) -> &[u8; 32] {
        self.get(line).expect("a remembered line")
    }
}

impl FromIterator<(u32, [u8; 32])> for Remembered {
    fn from_iter<I: IntoIterator<Item = (u32, [u8; 32])>>(lines: I) -> Self {
        let mut all = Self::default();
        for (line, bytes) in lines {
            all.insert(line, bytes);
        }
        all
    }
}
