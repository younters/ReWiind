//! Title banners read from the owner's media (spec 07 section 3).

use crate::{Console, Disc};
use alchemii_texture::{Format, decode};
use serde::{Deserialize, Serialize};

const GC_TEXT: usize = 0x1820;
const GC_BLOCK: usize = 0x140;
const GC_WIDTH: u32 = 96;
const GC_HEIGHT: u32 = 32;
const IMET_NAME: usize = 84;
const IMET_NAMES_END: usize = 0x1c + 10 * IMET_NAME;

#[derive(Clone, Default, Deserialize, Serialize)]
/// Localized display fields from the title banner (spec 07 section 3).
pub struct BannerText {
    /// Short tile label.
    pub name: String,
    /// Full title shown in the details panel.
    pub full_name: String,
    /// Publisher or maker field, when provided.
    pub maker: String,
    /// Text description from the banner.
    pub description: String,
}

#[derive(Default, Deserialize, Serialize)]
/// Display metadata and an optional decoded GameCube banner (spec 07 section 3).
pub struct Banner {
    /// Text in the language chosen when this banner was read.
    #[serde(flatten)]
    pub default: BannerText,
    #[serde(default)]
    variants: std::collections::BTreeMap<u8, BannerText>,
    /// Row-major RGBA8, 96 by 32 pixels, when the picture is available.
    pub rgba: Option<Vec<u8>>,
}

impl Banner {
    /// Selects localized text using the IPL.LNG language order.
    pub fn text(&self, language: Option<u8>) -> &BannerText {
        language
            .and_then(|n| self.variants.get(&n).or_else(|| self.variants.get(&1)))
            .unwrap_or(&self.default)
    }
}

/// Reads just the title banner from the supplied disc or verified WAD.
pub fn read(disc: &mut Disc, language: Option<u8>) -> Option<Banner> {
    if let Some(wad) = &disc.channel {
        let content = wad.contents.iter().find(|content| content.index == 0)?;
        return imet(&content.bytes, 0x80, language);
    }
    let size = disc
        .files
        .iter()
        .find(|file| file.path == "opening.bnr")?
        .size as usize;
    let gc = disc.identity.console == Console::GameCube;
    let limit = if gc {
        GC_TEXT + 6 * GC_BLOCK
    } else {
        0x40 + IMET_NAMES_END
    };
    let mut bytes = vec![0; size.min(limit)];
    if let Err(error) = disc.read_file("opening.bnr", 0, &mut bytes) {
        eprintln!(
            "{}: cannot read opening.bnr: {error}",
            disc.identity.identifier
        );
        return None;
    }
    if gc {
        gamecube(&bytes, disc.boot[3] == b'J', language)
    } else {
        imet(&bytes, 0x40, language)
    }
}

/// The name in the banner of a channel's contents.
#[cfg(feature = "nod-formats")]
pub fn channel_name(wad: &crate::Wad, language: Option<u8>) -> Option<String> {
    let content = wad.contents.iter().find(|content| content.index == 0)?;
    let name = imet(&content.bytes, 0x80, language)?.default.name;
    (!name.is_empty()).then_some(name)
}

fn gamecube(bytes: &[u8], japanese: bool, language: Option<u8>) -> Option<Banner> {
    let blocks = match bytes.get(..4)? {
        b"BNR1" => 1,
        b"BNR2" => 6,
        _ => return None,
    };
    let block = |n| {
        let start = GC_TEXT + n * GC_BLOCK;
        bytes.get(start..start + GC_BLOCK)
    };
    let text = |field: &[u8]| {
        let text = field.split(|&byte| byte == 0).next().unwrap_or_default();
        if japanese {
            encoding_rs::SHIFT_JIS
                .decode_without_bom_handling(text)
                .0
                .trim()
                .to_owned()
        } else {
            // Outside Japan the text is Windows-1252, so a trademark or registered sign
            // comes out right.
            encoding_rs::WINDOWS_1252
                .decode_without_bom_handling(text)
                .0
                .trim()
                .to_owned()
        }
    };
    let parse = |block: &[u8]| {
        let name = text(&block[..0x20]);
        let full_name = text(&block[0x40..0x80]);
        let maker = text(&block[0x80..0xc0]);
        BannerText {
            name: if name.is_empty() {
                full_name.clone()
            } else {
                name
            },
            full_name,
            maker: if maker.is_empty() {
                text(&block[0x20..0x40])
            } else {
                maker
            },
            description: text(&block[0xc0..0x140]),
        }
    };
    let mut variants = (1..=blocks)
        .filter_map(|n| {
            let text = parse(block(usize::from(n - 1))?);
            (!text.name.is_empty()).then_some((n, text))
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    let selected = language.filter(|n| variants.contains_key(n)).unwrap_or(1);
    let default = variants.get(&selected).cloned().unwrap_or_default();
    if blocks == 1 {
        variants.clear();
    }
    let rgba = bytes
        .get(0x20..GC_TEXT)
        .and_then(|picture| decode(Format::Rgb5a3, GC_WIDTH, GC_HEIGHT, picture, None).ok());
    Some(Banner {
        default,
        variants,
        rgba,
    })
}

fn imet(bytes: &[u8], offset: usize, language: Option<u8>) -> Option<Banner> {
    let header = bytes.get(offset..)?;
    if header.get(..4)? != b"IMET" {
        return None;
    }
    let name = |n: u8| {
        let start = 0x1c + usize::from(n) * IMET_NAME;
        let units = header
            .get(start..start + IMET_NAME)
            .unwrap_or_default()
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_be_bytes)
            .take_while(|&unit| unit != 0)
            .collect::<Vec<_>>();
        String::from_utf16_lossy(&units).trim().to_owned()
    };
    let variants = (0..10)
        .filter_map(|n| {
            let name = name(n);
            let value = BannerText {
                full_name: name.clone(),
                name,
                ..BannerText::default()
            };
            (!value.name.is_empty()).then_some((n, value))
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    let selected = language.filter(|n| variants.contains_key(n)).unwrap_or(1);
    let default = variants.get(&selected).cloned().unwrap_or_default();
    Some(Banner {
        default,
        variants,
        rgba: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bnr1_japanese_and_tiled_picture() {
        let mut bytes = vec![0; GC_TEXT + GC_BLOCK];
        bytes[..4].copy_from_slice(b"BNR1");
        bytes[GC_TEXT..GC_TEXT + 2].copy_from_slice(&[0x82, 0xa0]);
        bytes[GC_TEXT + 0x80..GC_TEXT + 0x85].copy_from_slice(b"Maker");
        bytes[0x20..0x22].copy_from_slice(&0xfc00u16.to_be_bytes());
        // The first texel of the next 4×4 tile is opaque green.
        bytes[0x40..0x42].copy_from_slice(&0x83e0u16.to_be_bytes());
        let banner = gamecube(&bytes, true, Some(2)).unwrap();
        assert_eq!(banner.default.name, "あ");
        assert_eq!(banner.default.maker, "Maker");
        let rgba = banner.rgba.unwrap();
        assert_eq!(rgba.len(), 96 * 32 * 4);
        assert_eq!(&rgba[..4], &[255, 0, 0, 255]);
        assert_eq!(&rgba[16..20], &[0, 255, 0, 255]);
        assert!(gamecube(&bytes[..0x22], true, None).unwrap().rgba.is_none());
    }

    #[test]
    fn bnr2_selects_language_and_falls_back_to_english() {
        let mut bytes = vec![0; GC_TEXT + 6 * GC_BLOCK];
        bytes[..4].copy_from_slice(b"BNR2");
        bytes[GC_TEXT..GC_TEXT + 7].copy_from_slice(b"English");
        let german = GC_TEXT + GC_BLOCK;
        bytes[german..german + 7].copy_from_slice(b"Deutsch");
        bytes[german + 0x40..german + 0x47].copy_from_slice(b"Deutsch");
        bytes[german + 0xc0..german + 0xc4].copy_from_slice(b"Test");
        let banner = gamecube(&bytes, false, Some(2)).unwrap();
        assert_eq!(banner.default.full_name, "Deutsch");
        assert_eq!(banner.default.description, "Test");
        assert_eq!(
            gamecube(&bytes, false, Some(8)).unwrap().default.name,
            "English"
        );
        assert_eq!(
            gamecube(&bytes, false, Some(3)).unwrap().default.name,
            "English"
        );
    }

    #[test]
    fn imet_disc_and_channel_use_big_endian_utf16() {
        for offset in [0x40, 0x80] {
            let mut bytes = vec![0; offset + IMET_NAMES_END];
            bytes[offset..offset + 4].copy_from_slice(b"IMET");
            for (language, name) in [(0, "テスト"), (1, "English"), (9, "한글")] {
                let start = offset + 0x1c + language * IMET_NAME;
                for (index, unit) in name.encode_utf16().enumerate() {
                    bytes[start + index * 2..][..2].copy_from_slice(&unit.to_be_bytes());
                }
            }
            assert_eq!(
                imet(&bytes, offset, Some(0)).unwrap().default.name,
                "テスト"
            );
            assert_eq!(imet(&bytes, offset, Some(9)).unwrap().default.name, "한글");
            assert_eq!(imet(&bytes, offset, None).unwrap().default.name, "English");
            assert_eq!(
                imet(&bytes, offset, Some(2)).unwrap().default.name,
                "English"
            );
            assert!(imet(&bytes, 0, None).is_none());
        }
    }
}
