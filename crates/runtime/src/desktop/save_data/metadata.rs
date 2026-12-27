//! Save names and pictures with layouts checked against scratch runs (specs 02b and 07).

use super::Picture;
use alchemii_card::DirectoryEntry;
use alchemii_texture::{Format, Palette, PaletteFormat, decode};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

pub(super) fn wii_banner(file: &Path) -> Option<(Option<String>, Option<Picture>)> {
    const RECORD_HEADER: u64 = 19;
    const FIRST_ICON: u64 = 0x60a0;

    let mut file = File::open(file).ok()?;
    file.seek(SeekFrom::Start(RECORD_HEADER)).ok()?;
    let mut header = [0; 0xa0];
    file.read_exact(&mut header).ok()?;
    let name = wii_name(&header)?;
    let icon = (|| {
        file.seek(SeekFrom::Start(RECORD_HEADER + FIRST_ICON))
            .ok()?;
        let mut bytes = [0; 48 * 48 * 2];
        file.read_exact(&mut bytes).ok()?;
        Some(Picture {
            width: 48,
            height: 48,
            rgba: decode(Format::Rgb5a3, 48, 48, &bytes, None).ok()?,
        })
    })();
    Some((name, icon))
}

/// The title in a save's banner file. The outer None is for a file that is none.
pub(in crate::desktop) fn wii_name(banner: &[u8]) -> Option<Option<String>> {
    if banner.get(..4)? != b"WIBN" {
        return None;
    }
    let title = banner
        .get(0x20..0x60)?
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_be_bytes)
        .take_while(|unit| *unit != 0)
        .collect::<Vec<_>>();
    Some(String::from_utf16(&title).ok().and_then(clean_name))
}

fn clean_name(name: String) -> Option<String> {
    let name = name.trim();
    (!name.is_empty() && !name.chars().any(char::is_control)).then(|| name.to_owned())
}

pub(super) fn ascii_name(bytes: &[u8]) -> Option<String> {
    let end = bytes
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(bytes.len());
    let text = &bytes[..end];
    if !text.is_ascii() {
        return None;
    }
    clean_name(String::from_utf8(text.to_vec()).ok()?)
}

pub(super) fn gc_name(entry: &DirectoryEntry<'_>) -> Option<String> {
    let offset = u32::from_be_bytes(entry.header()[0x3c..0x40].try_into().ok()?) as usize;
    ascii_name(&entry.read(offset, 32)?)
}

pub(super) fn gc_picture(entry: &DirectoryEntry<'_>) -> Option<Picture> {
    let header = entry.header();
    if header[7] & 3 != 2 {
        return None;
    }
    let banner = u32::from_be_bytes(header[0x2c..0x30].try_into().ok()?) as usize;
    const BANNER_BYTES: usize = 96 * 32 * 2;
    if header[0x30..0x32] == [0, 1] {
        let data = entry.read(banner.checked_add(BANNER_BYTES)?, 32 * 32 + 256 * 2)?;
        let (indices, palette) = data.split_at(32 * 32);
        Some(Picture {
            width: 32,
            height: 32,
            rgba: decode(
                Format::C8,
                32,
                32,
                indices,
                Some(Palette {
                    format: PaletteFormat::Rgb5a3,
                    bytes: palette,
                }),
            )
            .ok()?,
        })
    } else {
        let data = entry.read(banner, BANNER_BYTES)?;
        Some(Picture {
            width: 96,
            height: 32,
            rgba: decode(Format::Rgb5a3, 96, 32, &data, None).ok()?,
        })
    }
}
