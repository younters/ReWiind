//! A memory card file that moved on while a loaded save state still has the card as it was
//! (spec 06e section 6): only the saves the guest changes go to the file.

use super::{DirectoryEntry, directory, edit_save};

/// Where a directory record has the save's first block, which says nothing about the save.
const FIRST_BLOCK: std::ops::Range<usize> = 0x36..0x38;

/// The card as the guest had it when the state was loaded, and the file as it is.
#[derive(Clone, Debug)]
pub struct Diverged {
    base: Vec<u8>,
    file: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Merged {
    /// The new contents of the file. With `replaced`, a save in it that was newer than the
    /// guest's is gone, so the file before it is worth a copy.
    File { image: Vec<u8>, replaced: bool },
    /// The guest is in the middle of a change to the directory. Ask again later.
    Unfinished,
    /// The guest's saves do not fit into the file, for this reason.
    Impossible(&'static str),
}

fn same(a: &DirectoryEntry<'_>, b: &DirectoryEntry<'_>) -> bool {
    let record = |entry: &DirectoryEntry<'_>| {
        let mut header = *entry.header();
        header[FIRST_BLOCK].fill(0);
        header
    };
    record(a) == record(b) && a.read(0, a.size()) == b.read(0, b.size())
}

fn find<'a, 'b>(
    entries: &'b [DirectoryEntry<'a>],
    like: &DirectoryEntry<'_>,
) -> Option<&'b DirectoryEntry<'a>> {
    entries
        .iter()
        .find(|entry| entry.code() == like.code() && entry.file_name() == like.file_name())
}

impl Diverged {
    /// None when the guest's card is what the file has.
    pub fn new(guest: &[u8], file: &[u8]) -> Option<Self> {
        (guest != file).then(|| Self {
            base: guest.to_vec(),
            file: file.to_vec(),
        })
    }

    /// The file as it is.
    pub fn file(&self) -> &[u8] {
        &self.file
    }

    /// Brings what `guest` changed since the last call into the file.
    pub fn update(&mut self, guest: &[u8]) -> Merged {
        let Some(now) = directory(guest) else {
            return Merged::Unfinished;
        };
        if directory(&self.file).is_none() {
            // Nothing in the file can be told apart.
            self.base = guest.to_vec();
            self.file = guest.to_vec();
            return Merged::File {
                image: guest.to_vec(),
                replaced: true,
            };
        }
        let before = directory(&self.base).unwrap_or_default();
        let mut image = self.file.clone();
        let mut replaced = false;
        // Deleted saves first, for their room.
        let deleted = before
            .iter()
            .filter(|entry| find(&now, entry).is_none())
            .map(|entry| (entry, None));
        let written = now
            .iter()
            .filter(|entry| !find(&before, entry).is_some_and(|before| same(before, entry)))
            .map(|entry| (entry, Some(entry)));
        for (entry, new) in deleted.chain(written) {
            let Some(files) = directory(&image) else {
                return Merged::Impossible("The memory card directory could not be read.");
            };
            if let Some(newer) = find(&files, entry) {
                let known = |other: &DirectoryEntry<'_>| same(other, newer);
                replaced |= !find(&before, entry).is_some_and(known) && !new.is_some_and(known);
            }
            let data = new.and_then(|new| new.read(0, new.size()));
            let replacement = new.map(DirectoryEntry::header).zip(data.as_deref());
            match edit_save(&image, entry.code(), entry.file_name(), replacement) {
                Ok(edited) => image = edited,
                Err(reason) => return Merged::Impossible(reason),
            }
        }
        self.base = guest.to_vec();
        self.file.clone_from(&image);
        Merged::File { image, replaced }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::{SECTOR_SIZE, Slot, flash_identifier, format};

    fn put(card: &[u8], code: &[u8; 6], fill: u8, blocks: u8) -> Vec<u8> {
        let mut header = [0xff; 64];
        header[..6].copy_from_slice(code);
        header[8..40].fill(0);
        header[8..12].copy_from_slice(b"Save");
        header[0x38..0x3a].copy_from_slice(&[0, blocks]);
        let name = std::array::from_fn(|i| header[8 + i]);
        let data = vec![fill; usize::from(blocks) * SECTOR_SIZE];
        edit_save(card, *code, name, Some((&header, &data))).unwrap()
    }

    fn remove(card: &[u8], code: &[u8; 6]) -> Vec<u8> {
        let mut name = [0; 32];
        name[..4].copy_from_slice(b"Save");
        edit_save(card, *code, name, None).unwrap()
    }

    fn saves(card: &[u8]) -> Vec<(u8, u8)> {
        let mut saves: Vec<_> = directory(card)
            .unwrap()
            .iter()
            .map(|entry| (entry.code()[5], entry.read(0, 1).unwrap()[0]))
            .collect();
        saves.sort_unstable();
        saves
    }

    #[test]
    fn only_what_the_guest_changed_goes_to_the_file() {
        let empty = format(&flash_identifier(Slot::A, 4), 4).unwrap();
        let guest = put(&put(&empty, b"XYZ001", 1, 2), b"XYZ002", 2, 1);
        assert!(Diverged::new(&guest, &guest).is_none());
        // Another game saved twice since, once over its own save, and one save is gone.
        let file = put(&remove(&guest, b"XYZ002"), b"XYZ003", 3, 4);
        let mut card = Diverged::new(&guest, &file).unwrap();
        let written = |merged| match merged {
            Merged::File { image, replaced } => (saves(&image), replaced),
            other => panic!("{other:?}"),
        };
        assert_eq!(
            written(card.update(&guest)),
            (vec![(b'1', 1), (b'3', 3)], false)
        );
        let mut torn = guest.clone();
        torn[SECTOR_SIZE..3 * SECTOR_SIZE].fill(0xff);
        assert_eq!(card.update(&torn), Merged::Unfinished);
        let guest = put(&guest, b"XYZ001", 7, 3);
        assert_eq!(
            written(card.update(&guest)),
            (vec![(b'1', 7), (b'3', 3)], false)
        );
        // The guest never saw the third save, so writing its own takes a newer one away.
        let guest = put(&guest, b"XYZ003", 8, 1);
        assert_eq!(
            written(card.update(&guest)),
            (vec![(b'1', 7), (b'3', 8)], true)
        );
        let guest = remove(&guest, b"XYZ001");
        assert_eq!(written(card.update(&guest)), (vec![(b'3', 8)], false));
    }

    #[test]
    fn a_save_that_does_not_fit_is_reported() {
        let empty = format(&flash_identifier(Slot::A, 4), 4).unwrap();
        let file = put(&empty, b"XYZ003", 3, 50);
        let mut card = Diverged::new(&empty, &file).unwrap();
        let guest = put(&empty, b"XYZ001", 1, 20);
        assert!(matches!(card.update(&guest), Merged::Impossible(_)));
    }
}
