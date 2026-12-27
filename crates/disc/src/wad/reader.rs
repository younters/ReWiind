use super::{Content, Record, Wad, records};
use crate::{Result, fail, range, word};
use aes::{
    Aes128,
    cipher::{BlockModeDecrypt, KeyIvInit, block_padding::NoPadding},
};
use nod::disc::wii::Ticket;
use sha1::{Digest, Sha1};
use std::collections::BTreeSet;
use zerocopy::FromBytes;

pub(super) fn from_bytes(bytes: &[u8]) -> Result<Wad> {
    parse(bytes, |ticket| {
        let mut ticket =
            Ticket::read_from_bytes(ticket).map_err(|_| fail("invalid WAD ticket size"))?;
        // Some owner dumps carry a stray byte at the common key index (0x1F1, spec 03e
        // section 1). Try the stated index first, then each other one; `parse` keeps the key
        // that makes a content's SHA-1 match (QUESTIONS.md, "WAD common key index").
        let stated = ticket.common_key_idx;
        let mut keys = Vec::new();
        let mut first_error = None;
        for index in std::iter::once(stated).chain((0..3).filter(|&index| index != stated)) {
            ticket.common_key_idx = index;
            match ticket.decrypt_title_key() {
                Ok(key) => keys.push(key),
                Err(error) => {
                    first_error.get_or_insert(crate::image_error(error));
                }
            }
        }
        match first_error {
            Some(error) if keys.is_empty() => Err(error),
            _ => Ok(keys),
        }
    })
}

fn align(size: u64, alignment: u64) -> u64 {
    size.next_multiple_of(alignment)
}

fn parse(bytes: &[u8], title_keys: impl FnOnce(&[u8]) -> Result<Vec<[u8; 16]>>) -> Result<Wad> {
    if word(bytes, 0)? != 0x20 {
        return Err(fail("invalid WAD header size (expected 0x20)"));
    }
    match word(bytes, 4)? {
        0x6962_0000 => return Err(fail("boot2 WADs are unsupported")),
        0x4973_0000 => {}
        _ => return Err(fail("expected an installable WAD (Is, version 0)")),
    }
    if word(bytes, 0xc)? != 0 {
        return Err(fail("WAD header reserved word is nonzero"));
    }

    let mut offset = 0x40;
    let mut section = |field| {
        let size = u64::from(word(bytes, field)?);
        let data = if size == 0 {
            &[][..]
        } else {
            &bytes[range(offset, size, bytes.len() as u64)?]
        };
        offset += align(size, 0x40);
        Ok::<_, std::io::Error>(data)
    };
    let _certificates = section(8)?;
    let ticket = section(0x10)?;
    let metadata = section(0x14)?;
    let encrypted = section(0x18)?;
    let footer = section(0x1c)?;

    if ticket.len() != 0x2a4 || metadata.len() < 0x1e4 {
        return Err(fail("invalid WAD ticket or title metadata size"));
    }
    let title = u64::from_be_bytes(
        metadata[0x18c..0x194]
            .try_into()
            .expect("fixed-width slice"),
    );
    if ticket[0x1dc..0x1e4] != title.to_be_bytes() {
        return Err(fail("WAD ticket and metadata title identifiers differ"));
    }
    let records = records(metadata)?;
    let keys = title_keys(ticket)?;
    let decrypt = |key: &[u8; 16], offset: u64, record: &Record| -> Result<(Vec<u8>, u64)> {
        let padded = record
            .size
            .checked_next_multiple_of(16)
            .ok_or_else(|| fail("size overflow"))?;
        let bounds = range(offset, padded, encrypted.len() as u64)?;
        let mut bytes = encrypted[bounds].to_vec();
        let mut iv = [0; 16];
        iv[..2].copy_from_slice(&record.index.to_be_bytes());
        cbc::Decryptor::<Aes128>::new(&(*key).into(), &iv.into())
            .decrypt_padded::<NoPadding>(&mut bytes)
            .map_err(|_| fail("invalid encrypted size"))?;
        bytes.truncate(record.size as usize);
        if Sha1::digest(&bytes)[..] != record.sha1 {
            return Err(fail("SHA-1 mismatch"));
        }
        Ok((bytes, offset + align(padded, 0x40)))
    };
    // With several candidate title keys, the first whose decryption of the first content
    // matches its hash wins; otherwise the first candidate reports the failure below.
    let key = match (keys.as_slice(), records.first()) {
        ([], _) => return Err(fail("WAD ticket yields no title key")),
        ([key], _) | ([key, ..], None) => *key,
        (keys, Some(record)) => *keys
            .iter()
            .find(|key| decrypt(key, 0, record).is_ok())
            .unwrap_or(&keys[0]),
    };

    let mut contents = Vec::with_capacity(records.len());
    let mut ids = BTreeSet::new();
    let mut indices = BTreeSet::new();
    let mut offset = 0;
    let mut skipped_error = None;
    for record in &records {
        let &Record {
            id,
            index,
            kind,
            sha1,
            shared,
            optional,
            ..
        } = record;
        let name = format!("WAD content {id:08x} (index {index})");
        if !ids.insert(id) || !indices.insert(index) {
            return Err(fail(format!("{name}: duplicate ID or index")));
        }
        if !matches!(kind, 0x0001 | 0x4001 | 0x8001) {
            return Err(fail(format!("{name}: unsupported type {kind:#06x}")));
        }
        let decrypted = decrypt(&key, offset, record);
        match decrypted {
            Ok((bytes, next)) => {
                contents.push(Content {
                    id,
                    index,
                    shared,
                    sha1,
                    bytes,
                });
                offset = next;
            }
            Err(error) if optional => {
                // An absent downloadable record occupies no space. Only accept the skip
                // if the remaining records account for the whole encrypted section.
                skipped_error = Some(fail(format!("{name}: {error}")));
            }
            Err(error) => {
                let skipped = skipped_error.map_or(String::new(), |e| format!("; {e}"));
                return Err(fail(format!("{name}: {error}{skipped}")));
            }
        }
    }
    if offset < encrypted.len() as u64 {
        return Err(skipped_error.unwrap_or_else(|| fail("unexpected bytes after WAD contents")));
    }

    Wad::from_parts(
        title,
        metadata.to_vec(),
        ticket.to_vec(),
        contents,
        footer.to_vec(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockModeEncrypt;

    const KEY: [u8; 16] = [0x35; 16];
    const TITLE: u64 = 0x0001_0001_5445_5354;

    fn fixture(present_download: bool) -> (Vec<u8>, usize) {
        let mut ticket = vec![0; 0x2a4];
        ticket[0x1dc..0x1e4].copy_from_slice(&TITLE.to_be_bytes());
        let mut metadata = vec![0; 0x1e4];
        metadata[0x18c..0x194].copy_from_slice(&TITLE.to_be_bytes());
        metadata[0x198..0x19a].copy_from_slice(b"00");
        metadata[0x1de..0x1e0].copy_from_slice(&3u16.to_be_bytes());
        let mut data = Vec::new();
        for (id, index, kind, bytes, present) in [
            (4u32, 5u16, 1u16, &b"normal"[..], true),
            (0xaa, 3, 0x4001, &b"download"[..], present_download),
            (0x2b, 1, 0x8001, &[0x55; 65][..], true),
        ] {
            metadata.extend(id.to_be_bytes());
            metadata.extend(index.to_be_bytes());
            metadata.extend(kind.to_be_bytes());
            metadata.extend((bytes.len() as u64).to_be_bytes());
            metadata.extend(Sha1::digest(bytes));
            if present {
                let mut block = bytes.to_vec();
                block.resize(bytes.len().next_multiple_of(16), 0);
                let length = block.len();
                let mut iv = [0; 16];
                iv[..2].copy_from_slice(&index.to_be_bytes());
                cbc::Encryptor::<Aes128>::new(&KEY.into(), &iv.into())
                    .encrypt_padded::<NoPadding>(&mut block, length)
                    .unwrap();
                data.extend(block);
                data.resize(data.len().next_multiple_of(0x40), 0);
            }
        }

        let mut wad = vec![0; 0x40];
        wad[..4].copy_from_slice(&0x20u32.to_be_bytes());
        wad[4..6].copy_from_slice(b"Is");
        let mut content_start = 0;
        for (field, section) in [
            (8, &[1, 2, 3][..]),
            (0x10, &ticket),
            (0x14, &metadata),
            (0x18, &data),
            (0x1c, b"footer"),
        ] {
            if field == 0x18 {
                content_start = wad.len();
            }
            wad[field..field + 4].copy_from_slice(&(section.len() as u32).to_be_bytes());
            wad.extend(section);
            wad.resize(wad.len().next_multiple_of(0x40), 0);
        }
        (wad, content_start)
    }

    #[test]
    fn aligned_sections_and_contents_with_or_without_download() {
        for present in [false, true] {
            let (bytes, _) = fixture(present);
            let wad = parse(&bytes, |_| Ok(vec![KEY])).unwrap();
            assert_eq!(wad.title, TITLE);
            assert_eq!(wad.group, *b"00");
            assert_eq!(wad.contents.len(), if present { 3 } else { 2 });
            assert_eq!(wad.footer, b"footer");
            assert!(!wad.contents[0].shared && wad.contents.last().unwrap().shared);
            assert_eq!(wad.contents[0].bytes, b"normal");
            assert_eq!(wad.contents.last().unwrap().bytes, [0x55; 65]);
            if present {
                assert_eq!(wad.contents[1].bytes, b"download");
            }
        }
    }

    #[test]
    fn picks_the_candidate_title_key_that_matches_the_content_hash() {
        let (bytes, _) = fixture(true);
        let wad = parse(&bytes, |_| Ok(vec![[0x11; 16], KEY, [0x22; 16]])).unwrap();
        assert_eq!(wad.contents[0].bytes, b"normal");
        let error = parse(&bytes, |_| Ok(vec![[0x11; 16], [0x22; 16]]))
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("SHA-1 mismatch"), "{error}");
    }

    #[test]
    fn rejects_boot2_invalid_headers_and_corrupt_content() {
        let (mut bytes, start) = fixture(true);
        let error = |bytes: &[u8]| parse(bytes, |_| Ok(vec![KEY])).err().unwrap().to_string();
        bytes[5] = b'b';
        bytes[4] = b'i';
        assert!(error(&bytes).contains("boot2"));
        bytes[4..6].copy_from_slice(b"Is");
        bytes[0xf] = 1;
        assert!(error(&bytes).contains("reserved"));
        bytes[0xf] = 0;
        bytes[3] = 0x1f;
        assert!(error(&bytes).contains("header size"));
        bytes[3] = 0x20;
        assert!(error(&bytes[..start + 1]).contains("exceeds length"));
        for (position, id) in [(start, "00000004"), (start + 0x40, "000000aa")] {
            bytes[position] ^= 0x80;
            let message = error(&bytes);
            assert!(message.contains(id), "{message}");
            assert!(message.contains("SHA-1 mismatch"), "{message}");
            bytes[position] ^= 0x80;
        }
    }
}
