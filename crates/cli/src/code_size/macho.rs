//! The 64-bit little-endian Mach-O objects clang emits for both macOS targets.

use super::{Result, owner};
use std::collections::BTreeMap;

const LC_SEGMENT_64: u32 = 0x19;
const LC_SYMTAB: u32 = 0x02;

fn range(bytes: &[u8], at: usize, len: usize) -> Result<&[u8]> {
    bytes
        .get(at..)
        .and_then(|b| b.get(..len))
        .ok_or_else(|| "truncated Mach-O object".into())
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(range(bytes, at, 4)?.try_into()?))
}

fn u64_at(bytes: &[u8], at: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(range(bytes, at, 8)?.try_into()?))
}

struct Text<'a> {
    start: u64,
    end: u64,
    symbols: BTreeMap<u64, &'a str>,
}

fn text_section(section: &[u8]) -> Result<Option<Text<'_>>> {
    if !section.starts_with(b"__text\0") || !section[16..].starts_with(b"__TEXT\0") {
        return Ok(None);
    }
    let start = u64_at(section, 32)?;
    let end = start
        .checked_add(u64_at(section, 40)?)
        .ok_or("invalid Mach-O text size")?;
    Ok(Some(Text {
        start,
        end,
        symbols: BTreeMap::new(),
    }))
}

pub(super) fn functions(bytes: &[u8]) -> Result<Vec<(String, u64)>> {
    // n_sect is one-based and counts every section in load-command order.
    let mut sections = vec![None];
    let mut symtab = None;
    let mut commands = range(bytes, 32, u32_at(bytes, 20)? as usize)?;
    for _ in 0..u32_at(bytes, 16)? {
        let size = u32_at(commands, 4)? as usize;
        let command = range(commands, 0, size)?;
        commands = &commands[size..];
        match u32_at(command, 0)? {
            LC_SEGMENT_64 => {
                let count = u32_at(command, 64)? as usize;
                let records = range(
                    command,
                    72,
                    count.checked_mul(80).ok_or("too many sections")?,
                )?;
                for section in records.as_chunks::<80>().0 {
                    sections.push(text_section(section)?);
                }
            }
            LC_SYMTAB => symtab = Some(command),
            _ => {}
        }
    }

    let Some(table) = symtab else {
        return Ok(Vec::new());
    };
    let count = u32_at(table, 12)? as usize;
    let symbols = range(
        bytes,
        u32_at(table, 8)? as usize,
        count.checked_mul(16).ok_or("too many symbols")?,
    )?;
    let strings = range(
        bytes,
        u32_at(table, 16)? as usize,
        u32_at(table, 20)? as usize,
    )?;
    for symbol in symbols.as_chunks::<16>().0 {
        // Only N_SECT definitions, excluding debug records (N_STAB).
        if symbol[4] & 0xee != 0x0e {
            continue;
        }
        let Some(Some(text)) = sections.get_mut(usize::from(symbol[5])) else {
            continue;
        };
        let address = u64_at(symbol, 8)?;
        if !(text.start..text.end).contains(&address) {
            continue;
        }
        let name = strings
            .get(u32_at(symbol, 0)? as usize..)
            .ok_or("invalid Mach-O string offset")?;
        let end = name
            .iter()
            .position(|&b| b == 0)
            .ok_or("unterminated Mach-O symbol")?;
        let name = std::str::from_utf8(&name[..end])?;
        let name = name.strip_prefix('_').unwrap_or(name);
        // A section label such as ltmp0 can alias the first function. Charge
        // the span only once, preferring the symbol with a known owner.
        let saved = text.symbols.entry(address).or_insert(name);
        if owner(name).is_some() {
            *saved = name;
        }
    }

    // nlist_64 has no size. Even an unrelated function ends the previous span.
    let mut result = Vec::new();
    for text in sections.into_iter().flatten() {
        let mut end = text.end;
        for (start, name) in text.symbols.into_iter().rev() {
            result.push((name.to_owned(), end - start));
            end = start;
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    #[test]
    fn sizes_unsorted_symbols_within_their_text_section() {
        // One segment with a non-code section before __text, then LC_SYMTAB.
        let segment = 32;
        let table = segment + 72 + 2 * 80;
        let symbols = table + 24;
        let records = [
            ("_play_flush_1", 0x0e, 2, 0x118u64),
            ("ltmp0", 0x0e, 2, 0x100),
            ("_other", 0x0f, 2, 0x110),
            ("_alchemii_play_f1", 0x0f, 2, 0x100),
            ("_data", 0x0e, 1, 0x104),
            ("_debug", 0xee, 2, 0x108),
        ];
        let strings = symbols + 16 * records.len();
        let mut bytes = vec![0u8; strings + 1];
        let mut put = |at: usize, n: u32| bytes[at..at + 4].copy_from_slice(&n.to_le_bytes());
        put(0, 0xfeedfacf);
        put(16, 2);
        put(20, (symbols - segment) as u32);
        put(segment, super::LC_SEGMENT_64);
        put(segment + 4, (table - segment) as u32);
        put(segment + 64, 2);
        let text = segment + 72 + 80;
        put(text + 32, 0x100);
        put(text + 40, 0x20);
        put(table, super::LC_SYMTAB);
        put(table + 4, 24);
        put(table + 8, symbols as u32);
        put(table + 12, records.len() as u32);
        put(table + 16, strings as u32);
        bytes[text..text + 6].copy_from_slice(b"__text");
        bytes[text + 16..text + 22].copy_from_slice(b"__TEXT");
        for (i, (name, kind, section, address)) in records.into_iter().enumerate() {
            let at = symbols + 16 * i;
            let offset = (bytes.len() - strings) as u32;
            bytes[at..at + 4].copy_from_slice(&offset.to_le_bytes());
            bytes[at + 4] = kind;
            bytes[at + 5] = section;
            bytes[at + 8..at + 16].copy_from_slice(&address.to_le_bytes());
            bytes.extend_from_slice(name.as_bytes());
            bytes.push(0);
        }
        let len = (bytes.len() - strings) as u32;
        bytes[table + 20..table + 24].copy_from_slice(&len.to_le_bytes());

        let mut found = super::super::functions(&bytes).unwrap().unwrap();
        found.sort();
        assert_eq!(
            found,
            [
                ("other".into(), 8),
                ("play_flush_1".into(), 8),
                ("alchemii_play_f1".into(), 16)
            ]
        );
        assert!(super::super::functions(&bytes[..bytes.len() - 1]).is_err());
    }
}
