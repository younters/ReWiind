use std::collections::BTreeMap;

use alchemii_texture::{Format, indexed_texels};

use super::Image;

const RAM_ADDRESS_MASK: u32 = 0x1fff_ffff;
const RAM_PAGE_SHIFT: u32 = 12;
const RAM_PAGES: usize = ((RAM_ADDRESS_MASK >> RAM_PAGE_SHIFT) + 1) as usize;

// Runs contain only surviving bytes from one texture copy. RAM and TMEM
// are separate address spaces. Writes replace provenance even for equal bytes.
#[derive(Default)]
struct Runs(BTreeMap<u32, (u32, u64)>);

impl Runs {
    fn overlapping(&self, begin: u32, end: u32) -> impl Iterator<Item = (u32, u32, u64)> + '_ {
        self.0
            .range(..begin)
            .next_back()
            .into_iter()
            .chain(self.0.range(begin..end))
            .filter_map(move |(&start, &(stop, copy))| {
                (stop > begin && begin < end).then_some((start, stop, copy))
            })
    }

    /// Give `begin..end` to `copy`, or to no copy. Whether a run overlapped it.
    fn replace(&mut self, begin: u32, end: u32, copy: Option<u64>) -> bool {
        if begin >= end {
            return false;
        }
        let affected: Vec<_> = self.overlapping(begin, end).collect();
        let overlapped = !affected.is_empty();
        for (start, stop, previous) in affected {
            self.0.remove(&start);
            if start < begin {
                self.0.insert(start, (begin, previous));
            }
            if stop > end {
                self.0.insert(end, (stop, previous));
            }
        }
        if let Some(copy) = copy {
            self.0.insert(begin, (end, copy));
        }
        overlapped
    }

    fn append(&self, start: u32, bytes: usize, copies: &mut Vec<u64>) {
        for (_, _, copy) in self.overlapping(start, start.saturating_add(bytes as u32)) {
            if !copies.contains(&copy) {
                copies.push(copy);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Provenance {
    ram: Runs,
    tmem: Runs,
    // A marked page may still contain a surviving copy. Ordinary RAM writes to an unmarked
    // page are rejected without scanning the runs. A write that finds no run clears the
    // marks of its pages that no run reaches any more.
    ram_pages: Box<[u8]>,
}

impl Provenance {
    pub(super) fn live_generations(&self) -> Vec<u64> {
        let mut generations: Vec<_> = self
            .ram
            .0
            .values()
            .chain(self.tmem.0.values())
            .map(|&(_, copy)| copy)
            .collect();
        generations.sort_unstable();
        generations.dedup();
        generations
    }

    pub(super) fn write(&mut self, address: u32, bytes: usize, copy: Option<u64>) {
        let begin = address & RAM_ADDRESS_MASK;
        let end = begin.saturating_add(bytes as u32);
        if begin >= end {
            return;
        }
        let first = (begin >> RAM_PAGE_SHIFT) as usize;
        let last = (((end - 1) >> RAM_PAGE_SHIFT) as usize).min(RAM_PAGES - 1);
        let pages = first..=last;
        if copy.is_some() {
            if self.ram_pages.is_empty() {
                self.ram_pages = vec![0; RAM_PAGES].into_boxed_slice();
            }
            self.ram_pages[pages.clone()].fill(1);
        } else if self
            .ram_pages
            .get(pages.clone())
            .is_none_or(|pages| !pages.contains(&1))
        {
            return;
        }
        if !self.ram.replace(begin, end, copy) && copy.is_none() {
            for page in pages {
                let start = (page as u32) << RAM_PAGE_SHIFT;
                if self
                    .ram
                    .overlapping(start, start + (1 << RAM_PAGE_SHIFT))
                    .next()
                    .is_none()
                {
                    self.ram_pages[page] = 0;
                }
            }
        }
    }

    pub(super) fn load_tmem(&mut self, source: u32, dest: usize, bytes: usize) {
        let source = source & RAM_ADDRESS_MASK;
        let dest = dest as u32;
        let end = source.saturating_add(bytes as u32);
        self.tmem.replace(dest, dest + bytes as u32, None);
        for (start, stop, copy) in self.ram.overlapping(source, end) {
            let first = start.max(source) - source;
            let last = stop.min(end) - source;
            self.tmem.0.insert(dest + first, (dest + last, copy));
        }
    }

    pub(super) fn tmem_is_empty(&self) -> bool {
        self.tmem.0.is_empty()
    }

    pub(super) fn image_dependencies(
        &self,
        image: Image,
        count: usize,
        levels: &[Vec<u8>],
        extra: Option<&[u8]>,
        palette_bytes: usize,
    ) -> Vec<u64> {
        let total = (0..count).map(|level| image.level_size(level as u32)).sum();
        let mut copies = Vec::new();
        let format = image.format();
        match image.banks {
            Some([even, odd]) if format == Format::Rgba8 => {
                self.tmem.append(even as u32, total / 2, &mut copies);
                self.tmem.append(odd as u32, total / 2, &mut copies);
            }
            Some([even, _]) => self.tmem.append(even as u32, total, &mut copies),
            None => self.ram.append(image.base, total, &mut copies),
        }

        let palette = 0x80000 + (image.tlut & 1023) * 512;
        let end = palette + palette_bytes as u32;
        if palette_bytes == 0 || self.tmem.overlapping(palette, end).next().is_none() {
            return copies;
        }
        for level in 0..count {
            let (width, height) = image.dimensions(level as u32);
            let data = levels.get(level).map(Vec::as_slice).or(extra);
            if let Some(indices) = data.and_then(|data| indexed_texels(format, width, height, data))
            {
                for index in indices {
                    let offset = u32::from(index) * 2;
                    if offset + 2 <= palette_bytes as u32 {
                        self.tmem.append(palette + offset, 2, &mut copies);
                    }
                }
            } else {
                // Missing original indices cannot establish palette independence.
                self.tmem.append(palette, palette_bytes, &mut copies);
            }
        }
        copies
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_generations_account_for_partial_writes_and_texture_memory() {
        let mut provenance = Provenance::default();
        provenance.write(32, 32, Some(1));
        provenance.load_tmem(0x8000_0020, 16, 32);
        provenance.write(32, 16, Some(2));
        assert_eq!(provenance.live_generations(), [1, 2]);
        provenance.load_tmem(0, 16, 32);
        assert_eq!(provenance.live_generations(), [1, 2]);
        provenance.write(0xc000_0030, 16, None);
        assert_eq!(provenance.live_generations(), [2]);
        provenance.load_tmem(32, 16, 16);
        provenance.write(32, 16, None);
        assert_eq!(provenance.live_generations(), [2]);
        provenance.load_tmem(0, 16, 16);
        assert!(provenance.live_generations().is_empty());
    }

    #[test]
    fn copy_pages_preserve_partial_writes_on_both_sides_of_a_boundary() {
        const PAGE: u32 = 1 << RAM_PAGE_SHIFT;
        let mut provenance = Provenance::default();
        provenance.write(PAGE - 16, 32, Some(17));
        provenance.write(PAGE * 2, 4, None);
        provenance.write(0x8000_0000 | (PAGE - 8), 16, None);
        let surviving = provenance.ram.overlapping(0, PAGE * 2).collect::<Vec<_>>();
        assert_eq!(
            surviving,
            [(PAGE - 16, PAGE - 8, 17), (PAGE + 8, PAGE + 16, 17)]
        );
        provenance.write(0xc000_0000 | (PAGE - 16), 8, None);
        provenance.write(PAGE + 8, 8, None);
        assert!(provenance.live_generations().is_empty());
        provenance.write(0x1000_0000 + PAGE, 32, Some(18));
        provenance.write(0x9000_0000 + PAGE, 32, None);
        assert!(provenance.live_generations().is_empty());
    }

    #[test]
    fn a_write_that_finds_no_copy_clears_only_pages_no_copy_reaches() {
        const PAGE: u32 = 1 << RAM_PAGE_SHIFT;
        let mut provenance = Provenance::default();
        provenance.write(PAGE + 16, 32, Some(1));
        provenance.write(PAGE * 3 - 8, 16, Some(2));
        let marks = |provenance: &Provenance| provenance.ram_pages[1..4].to_vec();
        // Elsewhere on a page a copy still reaches: the marks stay.
        provenance.write(PAGE + 512, 4, None);
        provenance.write(PAGE * 3 + 64, 4, None);
        assert_eq!(marks(&provenance), [1, 1, 1]);
        // The copy on page 1 is overwritten; the next write there clears its mark, and a
        // write spanning pages 2 and 3, which copy 2 still reaches, leaves them.
        provenance.write(PAGE + 16, 32, None);
        assert_eq!(marks(&provenance), [1, 1, 1]);
        provenance.write(PAGE + 1024, 8, None);
        provenance.write(PAGE * 3 - 64, 16, None);
        assert_eq!(marks(&provenance), [0, 1, 1]);
        assert_eq!(provenance.live_generations(), [2]);
        // A later copy marks the page again and later writes still see it.
        provenance.write(PAGE + 16, 32, Some(3));
        assert_eq!(marks(&provenance), [1, 1, 1]);
        provenance.write(PAGE + 24, 4, None);
        assert_eq!(
            provenance
                .ram
                .overlapping(PAGE, PAGE * 2)
                .collect::<Vec<_>>(),
            [(PAGE + 16, PAGE + 24, 3), (PAGE + 28, PAGE + 48, 3)]
        );
    }
}
