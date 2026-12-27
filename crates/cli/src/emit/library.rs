//! What a game library holds besides the shards (spec 01b): the descriptor the app reads and
//! the runtime calls that go through the app's functions. It uses only the symbols every
//! emitter defines (`alchemii_shard<n>_regions`) and calls (`pprt_*`).

use super::Emission;
use crate::lift::Region;
use alchemii_codegen::ir::Linkage;
use alchemii_codegen::tables::{Record, Tables};
use alchemii_disc::Identity;
use alchemii_runtime::{Config, PLAY_INTERFACE_VERSION, Profile, game_library};
use std::fmt::Write as _;

/// An LLVM array constant of `bytes`.
fn string(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = Vec::with_capacity(bytes.len() * 3 + 24);
    out.extend_from_slice(format!("[{} x i8] c\"", bytes.len()).as_bytes());
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() {
            out.push(byte);
        } else {
            let digits = [HEX[usize::from(byte >> 4)], HEX[usize::from(byte & 15)]];
            out.push(b'\\');
            out.extend_from_slice(&digits);
        }
    }
    out.push(b'"');
    String::from_utf8(out).expect("the constant is ASCII")
}

/// `Items` that are constants of the module, by name, or none.
#[derive(Default)]
struct Items(Option<(String, usize)>);

impl Items {
    fn add_to(&self, record: &mut Record) {
        record.pointer(self.0.as_ref().map(|(name, _)| name.as_str()));
        record.long(self.0.as_ref().map_or(0, |(_, count)| *count as u64));
    }
}

/// What a game library holds besides the shards: `GameDescriptor` as `alchemii_game`, and each
/// runtime function as a jump through the slot the app fills.
#[derive(Default)]
pub(super) struct Module {
    pub tables: Tables,
}

impl Module {
    /// A constant, numbered as it is added.
    fn constant(&mut self, record: Record) -> String {
        let name = format!("c{}", self.tables.constants.len());
        let constant = (name.clone(), record, Linkage::Local);
        self.tables.constants.push(constant);
        name
    }

    /// `Items<u8>` of `bytes`.
    fn bytes(&mut self, bytes: &[u8]) -> Items {
        if bytes.is_empty() {
            return Items(None);
        }
        let name = self.constant(Record {
            bytes: bytes.to_vec(),
            pointers: Vec::new(),
        });
        Items(Some((name, bytes.len())))
    }

    /// A terminated string.
    fn name(&mut self, name: &str) -> String {
        let bytes = format!("{name}\0").into_bytes();
        self.constant(Record {
            bytes,
            pointers: Vec::new(),
        })
    }

    /// `Items` of `list`, whose records are of one structure.
    fn list(&mut self, list: &[Record]) -> Items {
        if list.is_empty() {
            return Items(None);
        }
        let mut all = Record::default();
        list.iter().for_each(|record| all.extend(record));
        Items(Some((self.constant(all), list.len())))
    }

    /// The module as LLVM text, for clang.
    pub fn text(&self) -> String {
        let mut text = String::new();
        let mut line = |line: std::fmt::Arguments<'_>| {
            writeln!(text, "{line}").expect("writing to a String cannot fail");
        };
        for import in game_library::imports() {
            let (name, result) = (&import.name, import.result);
            let arguments = import.arguments.iter().enumerate();
            let arguments: Vec<_> = arguments.map(|(i, kind)| format!("{kind} %a{i}")).collect();
            let arguments = arguments.join(", ");
            let (keep, give) = if result == "void" {
                ("", "")
            } else {
                ("%r = ", " %r")
            };
            line(format_args!(
                "@slot.{name} = internal global ptr null
define hidden {result} @{name}({arguments}) nounwind {{
  %f = load ptr, ptr @slot.{name}
  {keep}musttail call {result} %f({arguments})
  ret {result}{give}
}}"
            ));
        }
        for (_, record, _) in &self.tables.constants {
            for (_, to) in &record.pointers {
                if to.starts_with("alchemii_shard") {
                    line(format_args!("@{to} = external hidden constant ptr"));
                }
            }
        }
        for (name, record, linkage) in &self.tables.constants {
            let internal = match linkage {
                Linkage::Local => "internal ",
                _ => "",
            };
            // The bytes between addresses, in a packed structure.
            let (mut kinds, mut parts) = (Vec::new(), Vec::new());
            let mut at = 0;
            let ends = record
                .pointers
                .iter()
                .map(|(offset, to)| (*offset, Some(to)));
            for (offset, to) in ends.chain([(record.bytes.len(), None)]) {
                if offset > at {
                    kinds.push(format!("[{} x i8]", offset - at));
                    parts.push(string(&record.bytes[at..offset]));
                }
                if let Some(to) = to {
                    kinds.push("ptr".into());
                    parts.push(format!("ptr @{to}"));
                }
                at = offset + 8;
            }
            line(format_args!(
                "@{name} = {internal}constant <{{ {} }}> <{{ {} }}>, align 8",
                kinds.join(", "),
                parts.join(", ")
            ));
        }
        text
    }
}

/// The module of a game library. `shards` are the region counts.
pub(super) fn module(
    identity: &Identity,
    executable_hash: [u8; 32],
    config: Config,
    regions: &[Region<'_>],
    emission: &Emission<'_>,
    shards: &[usize],
    boundary: &[u8],
) -> Module {
    let mut m = Module::default();
    // The structures of `alchemii_runtime::game_library`, field by field.
    let mut slots = Vec::new();
    for import in game_library::imports() {
        let slot = format!("slot.{}", import.name);
        let mut record = Record::default();
        record.pointer(Some(&m.name(&import.name)));
        record.pointer(Some(&slot));
        slots.push(record);
        m.tables.through.push((import.name.clone(), slot));
    }
    let imports = m.list(&slots);

    let mut values = Vec::new();
    for (name, value) in game_library::values() {
        let mut record = Record::default();
        record.pointer(Some(&m.name(&name)));
        // With what fills the structure up.
        record.long(value.into());
        values.push(record);
    }
    let values = m.list(&values);

    let functions: Vec<_> = shards
        .iter()
        .enumerate()
        .map(|(shard, count)| {
            let mut record = Record::default();
            Items(Some((format!("alchemii_shard{shard}_regions"), *count))).add_to(&mut record);
            record
        })
        .collect();
    let functions = m.list(&functions);

    let mut sections = Vec::new();
    for (region, entries) in regions.iter().zip(&emission.entries) {
        let original = m.bytes(region.bytes);
        let entries: Vec<_> = entries.iter().flat_map(|id| id.to_be_bytes()).collect();
        let entries = m.bytes(&entries);
        let relocations: Vec<_> = region
            .relocs
            .iter()
            .map(|rel| {
                let mut record = Record::default();
                record.int(rel.offset);
                record.int(rel.kind.into());
                record.int(rel.target_module);
                record.int(rel.target_section.into());
                record.int(rel.addend);
                record
            })
            .collect();
        let relocations = m.list(&relocations);
        let mut record = Record::default();
        record.int(region.module);
        record.int(region.section.index as u32);
        for value in [region.section.address, region.unresolved] {
            record.int(value.unwrap_or(0));
            record.int(value.is_some().into());
        }
        for items in [original, entries, relocations] {
            items.add_to(&mut record);
        }
        sections.push(record);
    }
    let sections = m.list(&sections);
    let boundary = m.bytes(boundary);
    let identifier = m.bytes(identity.identifier.as_bytes());
    let tiers = m.bytes(emission.policy.unwrap_or("").as_bytes());

    let mut game = Record::default();
    game.bytes.extend(game_library::MAGIC);
    game.int(PLAY_INTERFACE_VERSION);
    game.int(size_of::<game_library::GameDescriptor>() as u32);
    for items in [values, imports, identifier] {
        items.add_to(&mut game);
    }
    game.int(identity.disc_number.into());
    game.int(identity.revision.into());
    game.bytes.extend(executable_hash);
    for value in [
        match config.profile {
            Profile::GameCube => 0,
            Profile::Wii => 1,
        },
        config.pvr,
        config.core_hz,
        config.bus_hz,
        config.cycles_per_instruction,
        config.pal.into(),
    ] {
        game.int(value);
    }
    for items in [functions, boundary, sections, tiers] {
        items.add_to(&mut game);
    }
    assert_eq!(
        game.bytes.len(),
        size_of::<game_library::GameDescriptor>(),
        "the descriptor has every field"
    );
    let name = game_library::SYMBOL.to_owned();
    m.tables.constants.push((name, game, Linkage::Global));
    m
}

#[cfg(test)]
mod tests {
    use alchemii_runtime::game_library;
    use std::collections::BTreeMap;

    /// Every `declare` of a `pprt_*` function in `text`, by name.
    fn declared(text: &str) -> BTreeMap<String, String> {
        text.lines()
            .filter_map(|line| line.trim().strip_prefix("declare "))
            .filter_map(|line| {
                let (result, rest) = line.split_once(" @pprt_")?;
                let (name, rest) = rest.split_once('(')?;
                let (arguments, _) = rest.split_once(')')?;
                Some((format!("pprt_{name}"), format!("{result} ({arguments})")))
            })
            .collect()
    }

    /// A shard's own declarations agree with the interface, so a wrong one cannot pass
    /// arguments the app's function reads differently.
    #[test]
    fn shards_declare_the_functions_the_app_provides() {
        let provided: BTreeMap<_, _> = game_library::imports()
            .into_iter()
            .map(|import| (import.name.clone(), import.signature()))
            .collect();
        let sources = super::super::llvm::play_declarations();
        let declared = declared(&sources);
        assert!(declared.len() > 100, "{}", declared.len());
        for (name, signature) in declared {
            assert_eq!(provided.get(&name), Some(&signature), "{name}");
        }
    }

    #[test]
    fn bytes_become_llvm_strings() {
        assert_eq!(super::string(b"a\"\0"), r#"[3 x i8] c"a\22\00""#);
    }
}
