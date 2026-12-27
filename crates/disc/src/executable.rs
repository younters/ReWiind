use crate::{Console, Result, fail, range, word};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Section {
    pub index: usize,
    pub file_offset: u32,
    pub address: Option<u32>,
    pub size: u32,
    pub executable: bool,
}

impl Section {
    pub fn bytes<'a>(&self, file: &'a [u8]) -> Result<&'a [u8]> {
        let bounds = range(self.file_offset as u64, self.size as u64, file.len() as u64)?;
        Ok(&file[bounds])
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dol {
    pub entry: u32,
    pub bss_address: u32,
    pub bss_size: u32,
    pub sections: Vec<Section>,
}

pub fn main_address(console: Console, address: u32, size: u32) -> Option<u32> {
    let physical = address & 0x3fff_ffff;
    let end = physical.checked_add(size)?;
    if address >> 30 != 1
        && (end <= 0x0180_0000
            || (console == Console::Wii && physical >= 0x1000_0000 && end <= 0x1400_0000))
    {
        Some(physical)
    } else {
        None
    }
}

impl Dol {
    pub fn parse(file: &[u8], console: Console) -> Result<Self> {
        let mut dol = Self::header(file, console)?;
        for section in &dol.sections {
            section.bytes(file)?;
        }
        dol.sections.sort_by_key(|section| section.index);
        Ok(dol)
    }

    /// Sections in the slots for data, also when their contents run (spec 03h section 3.1).
    pub fn data_sections(&self) -> impl Iterator<Item = &Section> {
        self.sections
            .iter()
            .filter(|section| !section.executable || section.index >= 7)
    }

    /// Whether the entry point is an instruction of an executable section.
    pub fn enters_code(&self, console: Console) -> bool {
        let entry = main_address(console, self.entry, 4);
        self.entry.is_multiple_of(4)
            && self.sections.iter().any(|section| {
                let start = section
                    .address
                    .and_then(|address| main_address(console, address, section.size));
                section.executable
                    && section.size >= 4
                    && entry
                        .zip(start)
                        .is_some_and(|(entry, start)| entry.wrapping_sub(start) <= section.size - 4)
            })
    }

    pub(crate) fn header(file: &[u8], console: Console) -> Result<Self> {
        range(0, 0x100, file.len() as u64)?;
        let mut sections = Vec::new();
        let mut spans = Vec::new();
        for i in 0..18 {
            let size = word(file, 0x90 + 4 * i)?;
            if size == 0 {
                continue;
            }
            let file_offset = word(file, 4 * i)?;
            let address = word(file, 0x48 + 4 * i)?;
            let physical = main_address(console, address, size).ok_or_else(|| {
                fail(format!(
                    "DOL section {i} address {address:#x}, size {size:#x} outside main memory"
                ))
            })?;
            if file_offset < 0x100 {
                return Err(fail(format!(
                    "DOL section {i} starts inside header at {file_offset:#x}"
                )));
            }
            spans.push((physical, physical + size, i));
            sections.push(Section {
                index: i,
                file_offset,
                address: Some(address),
                size,
                executable: i < 7,
            });
        }
        spans.sort_unstable();
        for pair in spans.windows(2) {
            if pair[0].1 > pair[1].0 {
                return Err(fail(format!(
                    "DOL sections {} and {} overlap at physical address {:#x}",
                    pair[0].2, pair[1].2, pair[1].0
                )));
            }
        }
        let bss_address = word(file, 0xd8)?;
        let bss_size = word(file, 0xdc)?;
        if bss_size != 0 && main_address(console, bss_address, bss_size).is_none() {
            return Err(fail(format!(
                "DOL BSS address {bss_address:#x}, size {bss_size:#x} outside main memory"
            )));
        }
        Ok(Self {
            entry: word(file, 0xe0)?,
            bss_address,
            bss_size,
            sections,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Relocation {
    pub source_section: u8,
    pub offset: u32,
    pub kind: u8,
    pub target_module: u32,
    pub target_section: u8,
    pub addend: u32,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rel {
    pub id: u32,
    pub version: u32,
    pub bss_size: u32,
    pub entries: [(u8, u32); 3],
    pub sections: Vec<Section>,
    pub relocations: Vec<Relocation>,
}

impl Rel {
    pub fn parse(file: &[u8]) -> Result<Self> {
        let id = word(file, 0)?;
        let version = word(file, 0x1c)?;
        let header_size = match version {
            1 => 0x40,
            2 => 0x48,
            3 => 0x4c,
            _ => return Err(fail(format!("REL {id} has unsupported version {version}"))),
        };
        range(0, header_size, file.len() as u64)?;
        if id == 0 {
            return Err(fail("REL uses reserved module ID 0"));
        }
        let count = word(file, 0xc)? as u64;
        let table = range(word(file, 0x10)? as u64, count * 8, file.len() as u64)?;
        let mut sections = Vec::new();
        for (index, offset) in table.step_by(8).enumerate() {
            let raw = word(file, offset)?;
            let file_offset = raw & !1;
            let size = word(file, offset + 4)?;
            let section = Section {
                index,
                file_offset,
                address: None,
                size,
                executable: raw & 1 != 0,
            };
            if file_offset != 0 {
                section.bytes(file)?;
            }
            sections.push(section);
        }
        let entries = [
            (file[0x30], word(file, 0x34)?),
            (file[0x31], word(file, 0x38)?),
            (file[0x32], word(file, 0x3c)?),
        ];
        for (section, offset) in entries {
            if section != 0
                && !sections
                    .get(section as usize)
                    .is_some_and(|s| s.executable && offset < s.size && offset.is_multiple_of(4))
            {
                return Err(fail(format!(
                    "REL {id} entry section {section}, offset {offset:#x} is invalid"
                )));
            }
        }
        let mut relocations = Vec::new();
        let mut imports = BTreeSet::new();
        let import_size = word(file, 0x2c)?;
        if !import_size.is_multiple_of(8) {
            return Err(fail(format!(
                "REL {id} import table size {import_size} is not a multiple of 8"
            )));
        }
        let table = range(
            word(file, 0x28)? as u64,
            import_size as u64,
            file.len() as u64,
        )?;
        for entry in table.step_by(8) {
            let target_module = word(file, entry)?;
            if !imports.insert(target_module) {
                return Err(fail(format!("REL {id} repeats import {target_module}")));
            }
            let mut cursor = word(file, entry + 4)? as usize;
            let mut source_section = None;
            let mut offset = 0u32;
            loop {
                let bounds = range(cursor as u64, 8, file.len() as u64)?;
                let record = &file[bounds];
                let delta = u16::from_be_bytes([record[0], record[1]]) as u32;
                let kind = record[2];
                let target_section = record[3];
                cursor += 8;
                offset = offset.checked_add(delta).ok_or_else(|| {
                    fail(format!(
                        "REL {id} relocation offset overflow: {offset:#x} + {delta:#x}"
                    ))
                })?;
                match kind {
                    202 => {
                        if target_section as usize >= sections.len() {
                            return Err(fail(format!(
                                "REL {id} selects missing section {target_section}"
                            )));
                        }
                        source_section = Some(target_section);
                        offset = 0;
                    }
                    203 => break,
                    0 | 201 | 204 => {}
                    1..=13 => {
                        let source_section = source_section.ok_or_else(|| {
                            fail(format!(
                                "REL {id} relocation at {cursor:#x} has no source section"
                            ))
                        })?;
                        let width = if (3..=6).contains(&kind) { 2 } else { 4 };
                        range(
                            offset as u64,
                            width,
                            sections[source_section as usize].size as u64,
                        )?;
                        let addend = word(record, 4)?;
                        relocations.push(Relocation {
                            source_section,
                            offset,
                            kind,
                            target_module,
                            target_section,
                            addend,
                        });
                    }
                    _ => {
                        return Err(fail(format!(
                            "REL {id} unsupported relocation type {kind} at {:#x}",
                            cursor - 8
                        )));
                    }
                }
            }
        }
        Ok(Self {
            id,
            version,
            bss_size: word(file, 0x20)?,
            entries,
            sections,
            relocations,
        })
    }
}
