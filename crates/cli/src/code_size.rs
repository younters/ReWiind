//! Spec 05c §§7 and 9: the bytes of code each Play v2 region occupies, read from the objects the
//! generated build compiled. For WebAssembly these are the function bodies the linker copies
//! into the final module unchanged. Native objects use ELF function sizes or Mach-O text spans.

mod macho;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Code bytes by owner: a region index, the compact tier's shared helpers, or anything else.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct CodeSize {
    /// `(region index, bytes)`: its direct function, its entry trampoline and its outlined
    /// write-back.
    pub regions: Vec<(usize, u64)>,
    /// The compact tier's shared helpers (`play_compact_*`).
    pub compact_shared: u64,
    /// Whether the objects were in a format this reads.
    pub measured: bool,
}

/// The objects of the generated crate's last build under `release`, which its build script
/// lists in its output (`build/alchemii-game-<hash>/output`, or `build/alchemii-game/<hash>/
/// run/stdout` in Cargo's newer build directory layout).
pub fn objects(release: &Path) -> Result<Vec<PathBuf>> {
    let mut outputs = Vec::new();
    for entry in fs::read_dir(release.join("build"))? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name == "alchemii-game" && entry.file_type()?.is_dir() {
            for build in fs::read_dir(entry.path())? {
                let build = build?.path();
                outputs.extend([build.join("run/stdout"), build.join("output")]);
            }
        } else if name.starts_with("alchemii-game-") {
            outputs.push(entry.path().join("output"));
        }
    }
    let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
    for output in outputs {
        let Ok(metadata) = fs::metadata(&output) else {
            continue;
        };
        let modified = metadata.modified()?;
        if newest.as_ref().is_none_or(|(time, _)| modified > *time) {
            newest = Some((modified, output));
        }
    }
    let Some((_, output)) = newest else {
        return Ok(Vec::new());
    };
    Ok(fs::read_to_string(output)?
        .lines()
        .filter_map(|line| line.strip_prefix("cargo:rustc-link-arg-bins="))
        .map(PathBuf::from)
        .collect())
}

/// Sizes of the Play v2 functions in `objects`.
pub fn measure(objects: &[PathBuf]) -> Result<CodeSize> {
    let mut regions: BTreeMap<usize, u64> = BTreeMap::new();
    let mut size = CodeSize {
        measured: !objects.is_empty(),
        ..CodeSize::default()
    };
    for path in objects {
        let bytes = fs::read(path)?;
        let Some(functions) = functions(&bytes)? else {
            size.measured = false;
            continue;
        };
        for (name, bytes) in functions {
            match owner(&name) {
                Some(Owner::Region(index)) => *regions.entry(index).or_default() += bytes,
                Some(Owner::CompactShared) => size.compact_shared += bytes,
                None => {}
            }
        }
    }
    size.regions = regions.into_iter().collect();
    Ok(size)
}

enum Owner {
    Region(usize),
    CompactShared,
}

fn owner(name: &str) -> Option<Owner> {
    if name.starts_with("play_compact_") {
        return Some(Owner::CompactShared);
    }
    let id = if let Some(rest) = name.strip_prefix("alchemii_play_f") {
        rest
    } else if let Some(rest) = name.strip_prefix("play_flush_") {
        rest
    } else {
        name.strip_prefix("alchemii_shard")?.split_once("::f")?.1
    };
    let digits = id.split(|c: char| !c.is_ascii_digit()).next()?;
    let id: usize = digits.parse().ok()?;
    id.checked_sub(1).map(Owner::Region)
}

/// Function names and body sizes, or `None` for an unsupported object format.
fn functions(bytes: &[u8]) -> Result<Option<Vec<(String, u64)>>> {
    if bytes.starts_with(b"\0asm") {
        return wasm(bytes).map(Some);
    }
    if bytes.starts_with(b"\x7fELF") {
        return elf(bytes).map(Some);
    }
    if bytes.starts_with(b"\xcf\xfa\xed\xfe") {
        return macho::functions(bytes).map(Some);
    }
    Ok(None)
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn byte(&mut self) -> Result<u8> {
        let byte = *self.bytes.get(self.at).ok_or("truncated object")?;
        self.at += 1;
        Ok(byte)
    }

    fn leb(&mut self) -> Result<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = self.byte()?;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err("bad LEB128 in object".into())
    }

    fn skip(&mut self, count: usize) -> Result<()> {
        if self.at + count > self.bytes.len() {
            return Err("truncated object".into());
        }
        self.at += count;
        Ok(())
    }

    fn name(&mut self) -> Result<String> {
        let length = self.leb()? as usize;
        let start = self.at;
        self.skip(length)?;
        Ok(String::from_utf8_lossy(&self.bytes[start..start + length]).into_owned())
    }
}

/// A relocatable WebAssembly object: body sizes from the code section, names from the
/// linking section's symbol table.
fn wasm(bytes: &[u8]) -> Result<Vec<(String, u64)>> {
    let mut reader = Reader { bytes, at: 8 };
    let mut imported_functions = 0u64;
    let mut bodies = Vec::new();
    let mut names: Vec<(u64, String)> = Vec::new();
    while reader.at < bytes.len() {
        let id = reader.byte()?;
        let length = reader.leb()? as usize;
        let end = reader.at + length;
        if end > bytes.len() {
            return Err("truncated object".into());
        }
        let mut section = Reader {
            bytes: &bytes[..end],
            at: reader.at,
        };
        match id {
            2 => {
                for _ in 0..section.leb()? {
                    section.name()?;
                    section.name()?;
                    match section.byte()? {
                        0 => {
                            section.leb()?;
                            imported_functions += 1;
                        }
                        1 => {
                            section.byte()?;
                            limits(&mut section)?;
                        }
                        2 => limits(&mut section)?,
                        3 => {
                            section.byte()?;
                            section.byte()?;
                        }
                        4 => {
                            section.byte()?;
                            section.leb()?;
                        }
                        _ => return Err("unknown import in object".into()),
                    }
                }
            }
            10 => {
                for _ in 0..section.leb()? {
                    let size = section.leb()?;
                    section.skip(size as usize)?;
                    bodies.push(size);
                }
            }
            0 if section.name()? == "linking" => {
                section.leb()?;
                while section.at < end {
                    let kind = section.byte()?;
                    let size = section.leb()? as usize;
                    let next = section.at + size;
                    if kind == 8 {
                        for _ in 0..section.leb()? {
                            let kind = section.byte()?;
                            let flags = section.leb()?;
                            let undefined = flags & 0x10 != 0;
                            let explicit = flags & 0x40 != 0;
                            match kind {
                                0 | 2 | 4 | 5 => {
                                    let index = section.leb()?;
                                    if !undefined || explicit {
                                        let name = section.name()?;
                                        if kind == 0 && !undefined {
                                            names.push((index, name));
                                        }
                                    }
                                }
                                1 => {
                                    section.name()?;
                                    if !undefined {
                                        section.leb()?;
                                        section.leb()?;
                                        section.leb()?;
                                    }
                                }
                                3 => {
                                    section.leb()?;
                                }
                                _ => return Err("unknown symbol in object".into()),
                            }
                        }
                    }
                    section.at = next;
                }
            }
            _ => {}
        }
        reader.at = end;
    }
    Ok(names
        .into_iter()
        .filter_map(|(index, name)| {
            let body = index.checked_sub(imported_functions)?;
            bodies.get(body as usize).map(|&size| (name, size))
        })
        .collect())
}

fn limits(reader: &mut Reader<'_>) -> Result<()> {
    let flags = reader.byte()?;
    reader.leb()?;
    if flags & 1 != 0 {
        reader.leb()?;
    }
    Ok(())
}

/// A 64-bit little-endian ELF object: each defined function symbol and its size.
fn elf(bytes: &[u8]) -> Result<Vec<(String, u64)>> {
    let u16_at = |at: usize| -> Result<u16> {
        Ok(u16::from_le_bytes(
            bytes
                .get(at..at + 2)
                .ok_or("truncated object")?
                .try_into()?,
        ))
    };
    let u32_at = |at: usize| -> Result<u32> {
        Ok(u32::from_le_bytes(
            bytes
                .get(at..at + 4)
                .ok_or("truncated object")?
                .try_into()?,
        ))
    };
    let u64_at = |at: usize| -> Result<u64> {
        Ok(u64::from_le_bytes(
            bytes
                .get(at..at + 8)
                .ok_or("truncated object")?
                .try_into()?,
        ))
    };
    if bytes.get(4) != Some(&2) || bytes.get(5) != Some(&1) {
        return Err("only 64-bit little-endian ELF objects are measured".into());
    }
    let sections = u64_at(0x28)? as usize;
    let entry = usize::from(u16_at(0x3a)?);
    let count = usize::from(u16_at(0x3c)?);
    let header = |index: usize| sections + index * entry;
    let mut functions = Vec::new();
    for index in 0..count {
        let at = header(index);
        if u32_at(at + 4)? != 2 {
            continue;
        }
        let offset = u64_at(at + 0x18)? as usize;
        let size = u64_at(at + 0x20)? as usize;
        let link = u32_at(at + 0x28)? as usize;
        let symbol_size = u64_at(at + 0x38)? as usize;
        let strings = u64_at(header(link) + 0x18)? as usize;
        for symbol in (offset..offset + size).step_by(symbol_size.max(1)) {
            let info = *bytes.get(symbol + 4).ok_or("truncated object")?;
            let section = u16_at(symbol + 6)?;
            if info & 0xf != 2 || section == 0 {
                continue;
            }
            let name = strings + u32_at(symbol)? as usize;
            let end = bytes[name..]
                .iter()
                .position(|&byte| byte == 0)
                .ok_or("truncated object")?;
            functions.push((
                String::from_utf8_lossy(&bytes[name..name + end]).into_owned(),
                u64_at(symbol + 16)?,
            ));
        }
    }
    Ok(functions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owners_follow_symbol_names() {
        assert!(matches!(
            owner("alchemii_play_f12"),
            Some(Owner::Region(11))
        ));
        assert!(matches!(
            owner("alchemii_shard3::f7"),
            Some(Owner::Region(6))
        ));
        assert!(matches!(owner("play_flush_5"), Some(Owner::Region(4))));
        // What rarely runs of a function has a symbol of its own.
        assert!(matches!(
            owner("alchemii_play_f12.rare"),
            Some(Owner::Region(11))
        ));
        assert!(matches!(
            owner("play_compact_load4"),
            Some(Owner::CompactShared)
        ));
        assert!(owner("alchemii_play_drive").is_none());
        assert!(owner("pprt_load_slow").is_none());
    }
}
