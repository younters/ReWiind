#[cfg(feature = "nod-formats")]
mod reader;

use crate::{Dol, Result};
use std::path::Path;

const WII_MENU: u64 = 0x0000_0001_0000_0002;

pub struct Wad {
    pub title: u64,
    pub group: [u8; 2],
    pub ios_number: u16,
    pub metadata: Vec<u8>,
    pub ticket: Vec<u8>,
    pub contents: Vec<Content>,
    /// The channel's banner as the package carries it, often empty (spec 03h section 1.2).
    pub footer: Vec<u8>,
}

pub struct Content {
    pub id: u32,
    pub index: u16,
    /// Common to several titles, which know it by its SHA-1 (spec 03h section 1.2).
    pub shared: bool,
    pub sha1: [u8; 20],
    pub bytes: Vec<u8>,
}

/// A content as the title metadata lists it.
#[cfg(feature = "nod-formats")]
pub(crate) struct Record {
    pub id: u32,
    pub index: u16,
    pub kind: u16,
    pub size: u64,
    pub sha1: [u8; 20],
    pub shared: bool,
    /// It may be missing.
    pub optional: bool,
}

/// The content records of title metadata (spec 03e section 1).
#[cfg(feature = "nod-formats")]
pub(crate) fn records(metadata: &[u8]) -> Result<Vec<Record>> {
    let fixed = "fixed-width slice";
    let count = metadata
        .get(0x1de..0x1e0)
        .ok_or_else(|| crate::fail("truncated title metadata"))?;
    let count = u16::from_be_bytes(count.try_into().expect(fixed)) as usize;
    let records = metadata
        .get(0x1e4..0x1e4 + count * 0x24)
        .ok_or_else(|| crate::fail("truncated WAD content records"))?;
    Ok(records
        .as_chunks::<0x24>()
        .0
        .iter()
        .map(|record| {
            let kind = u16::from_be_bytes(record[6..8].try_into().expect(fixed));
            Record {
                id: u32::from_be_bytes(record[..4].try_into().expect(fixed)),
                index: u16::from_be_bytes(record[4..6].try_into().expect(fixed)),
                kind,
                size: u64::from_be_bytes(record[8..16].try_into().expect(fixed)),
                sha1: record[16..].try_into().expect(fixed),
                shared: kind == 0x8001,
                optional: kind == 0x4001,
            }
        })
        .collect())
}

impl Wad {
    pub fn is_path(path: &Path) -> bool {
        if crate::installed::title_of(path).is_some() {
            return true;
        }
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("wad"))
            && !path.is_dir()
    }

    /// A title from its parts, its contents checked already.
    #[cfg(feature = "nod-formats")]
    pub(crate) fn from_parts(
        title: u64,
        metadata: Vec<u8>,
        ticket: Vec<u8>,
        contents: Vec<Content>,
        footer: Vec<u8>,
    ) -> Result<Self> {
        let group = metadata
            .get(0x198..0x19a)
            .and_then(|group| group.try_into().ok())
            .ok_or_else(|| crate::fail("truncated title metadata"))?;
        Ok(Self {
            title,
            group,
            ios_number: crate::word(&metadata, 0x188)? as u16,
            metadata,
            ticket,
            contents,
            footer,
        })
    }

    /// The title version.
    pub fn version(&self) -> u16 {
        self.metadata
            .get(0x1dc..0x1de)
            .and_then(|version| version.try_into().ok())
            .map_or(0, u16::from_be_bytes)
    }

    /// Opens and verifies an installable WAD (spec 03e section 1).
    pub fn open(path: &Path) -> Result<Self> {
        #[cfg(feature = "nod-formats")]
        if crate::installed::title_of(path).is_some() {
            return crate::installed::open(path);
        }
        #[cfg(feature = "nod-formats")]
        return Self::from_bytes(&std::fs::read(path)?);

        #[cfg(not(feature = "nod-formats"))]
        {
            let _ = path;
            Err(crate::fail("WAD input requires the nod-formats feature"))
        }
    }

    /// Verifies an installable WAD supplied by a browser file picker (spec 03e section 1).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        #[cfg(feature = "nod-formats")]
        return reader::from_bytes(bytes);

        #[cfg(not(feature = "nod-formats"))]
        {
            let _ = bytes;
            Err(crate::fail("WAD input requires the nod-formats feature"))
        }
    }

    /// The index of the content that is the program: 1, except that the Wii Menu's title
    /// metadata names it (spec 03h section 3.1).
    fn program_index(&self) -> u16 {
        if self.title != WII_MENU {
            return 1;
        }
        self.metadata
            .get(0x1e0..0x1e2)
            .and_then(|index| index.try_into().ok())
            .map_or(1, u16::from_be_bytes)
    }

    pub(crate) fn executable(&self) -> Result<(Dol, Vec<u8>)> {
        use crate::{Console, fail};

        let index = self.program_index();
        let content = self
            .contents
            .iter()
            .find(|content| content.index == index)
            .ok_or_else(|| fail(format!("WAD has no executable content at index {index}")))?;
        let invalid = |bytes: &[u8], error: std::io::Error| {
            fail(format!(
                "WAD content {:08x} (index {index}) starts {:02x?}: {error}",
                content.id,
                &bytes[..bytes.len().min(8)],
            ))
        };
        let bytes = if content.bytes.first() == Some(&0x11) {
            lz11(&content.bytes).map_err(|error| invalid(&content.bytes, error))?
        } else {
            content.bytes.clone()
        };
        let mut dol = Dol::parse(&bytes, Console::Wii).map_err(|error| invalid(&bytes, error))?;
        if self.title == WII_MENU {
            // Its code is in a data section.
            for section in &mut dol.sections {
                section.executable = true;
            }
        }
        if !dol.enters_code(Console::Wii) {
            return Err(invalid(
                &bytes,
                fail("DOL entry is outside executable code"),
            ));
        }
        Ok((dol, bytes))
    }

    /// The other contents that are executables (spec 01 section 1): `(content name, bytes)`.
    pub(crate) fn other_executables(&self) -> impl Iterator<Item = (String, Dol, Vec<u8>)> + '_ {
        let program = self.program_index();
        self.contents
            .iter()
            .filter(move |content| content.index != program)
            .filter_map(|content| {
                let bytes = if content.bytes.first() == Some(&0x11) {
                    lz11(&content.bytes).ok()?
                } else {
                    content.bytes.clone()
                };
                let dol = Dol::parse(&bytes, crate::Console::Wii).ok()?;
                dol.enters_code(crate::Console::Wii)
                    .then(|| (format!("{:08x}.app", content.id), dol, bytes))
            })
    }
}

fn lz11(input: &[u8]) -> Result<Vec<u8>> {
    use crate::fail;

    fn take<const N: usize>(input: &mut &[u8]) -> Result<[u8; N]> {
        let (head, rest) = input
            .split_first_chunk::<N>()
            .ok_or_else(|| fail("truncated LZ11 stream"))?;
        *input = rest;
        Ok(*head)
    }

    let mut input = input;
    let [_, a, b, c] = take(&mut input)?;
    let size = match u32::from_le_bytes([a, b, c, 0]) {
        0 => u32::from_le_bytes(take(&mut input)?),
        size => size,
    } as usize;
    let mut output = Vec::new();
    while output.len() < size {
        let [flags] = take(&mut input)?;
        for bit in (0..8).rev() {
            if output.len() == size {
                break;
            }
            if flags & (1 << bit) == 0 {
                output.extend(take::<1>(&mut input)?);
                continue;
            }
            let [a, b] = take::<2>(&mut input)?.map(usize::from);
            let (length, high, low) = match a >> 4 {
                0 => {
                    let [c] = take::<1>(&mut input)?.map(usize::from);
                    (((a & 15) << 4 | b >> 4) + 0x11, b, c)
                }
                1 => {
                    let [c, d] = take::<2>(&mut input)?.map(usize::from);
                    (((a & 15) << 12 | b << 4 | c >> 4) + 0x111, c, d)
                }
                length => (length + 1, a, b),
            };
            let distance = ((high & 15) << 8 | low) + 1;
            if distance > output.len() || length > size - output.len() {
                return Err(fail("LZ11 back-reference exceeds output bounds"));
            }
            for _ in 0..length {
                output.push(output[output.len() - distance]);
            }
        }
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(feature = "nod-formats"))]
    #[test]
    fn key_free_path_open_names_the_required_feature() {
        let error = crate::Disc::open(Path::new("synthetic.WAD")).err().unwrap();
        assert_eq!(
            error.to_string(),
            "WAD input requires the nod-formats feature"
        );
    }

    #[test]
    fn lz11_accepts_overlapping_references_and_all_lengths() {
        assert_eq!(
            lz11(&[0x11, 4, 0, 0, 0x40, b'A', 0x20, 0]).unwrap(),
            b"AAAA"
        );
        assert_eq!(
            lz11(&[0x11, 18, 0, 0, 0x40, 7, 0, 0, 0]).unwrap(),
            vec![7; 18]
        );
        assert_eq!(
            lz11(&[0x11, 0, 0, 0, 0x12, 1, 0, 0, 0x40, 9, 0x10, 0, 0, 0]).unwrap(),
            vec![9; 274]
        );
        assert!(lz11(&[0x11, 3, 0, 0, 0x80, 0x20, 0]).is_err());
        assert!(lz11(&[0x11, 3, 0, 0, 0x40, b'A', 0x20, 0]).is_err());
        assert!(lz11(&[0x11, 4, 0, 0, 0x40, b'A', 0x20]).is_err());
    }
}
