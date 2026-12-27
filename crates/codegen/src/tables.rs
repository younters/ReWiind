//! Objects of constant data, and of functions that jump through a pointer filled in later.

use crate::Target;
use crate::a64;
use crate::ir::{Linkage, Symbol};
use crate::module::Writer;
use object::write::{StandardSection, SymbolSection};

/// Constant bytes, with the addresses of symbols at some places.
#[derive(Clone, Debug, Default)]
pub struct Record {
    pub bytes: Vec<u8>,
    /// Where each address goes, in order, and its symbol. The bytes there are zero.
    pub pointers: Vec<(usize, String)>,
}

impl Record {
    pub fn int(&mut self, value: u32) {
        self.bytes.extend(value.to_le_bytes());
    }

    pub fn long(&mut self, value: u64) {
        self.bytes.extend(value.to_le_bytes());
    }

    pub fn pointer(&mut self, symbol: Option<&str>) {
        if let Some(symbol) = symbol {
            self.pointers.push((self.bytes.len(), symbol.to_owned()));
        }
        self.long(0);
    }

    pub fn extend(&mut self, other: &Record) {
        let at = self.bytes.len();
        let moved = other.pointers.iter().map(|(n, s)| (at + n, s.clone()));
        self.pointers.extend(moved);
        self.bytes.extend(&other.bytes);
    }
}

/// What the object defines. Names it only refers to come from the other objects.
#[derive(Default)]
pub struct Tables {
    pub constants: Vec<(String, Record, Linkage)>,
    /// Functions, and the writable pointer each jumps to.
    pub through: Vec<(String, String)>,
}

impl Tables {
    pub fn object(&self, target: Target) -> Result<Vec<u8>, String> {
        let mut symbols: Vec<Symbol> = Vec::new();
        let mut numbers = std::collections::HashMap::new();
        let mut number = |name: &str, linkage: Linkage| {
            *numbers.entry(name.to_owned()).or_insert_with(|| {
                symbols.push(Symbol {
                    name: name.to_owned(),
                    linkage,
                    cold: false,
                });
                symbols.len() as u32 - 1
            })
        };
        // Definitions first, for their linkage.
        for (name, _, linkage) in &self.constants {
            number(name, *linkage);
        }
        let through: Vec<_> = self
            .through
            .iter()
            .map(|(name, slot)| (number(name, Linkage::Hidden), number(slot, Linkage::Local)))
            .collect();
        let constants: Vec<_> = self
            .constants
            .iter()
            .map(|(name, record, linkage)| {
                let pointers = record.pointers.iter();
                let pointers: Vec<_> = pointers
                    .map(|(at, to)| (*at as u64, number(to, Linkage::Hidden)))
                    .collect();
                (number(name, *linkage), &record.bytes, pointers)
            })
            .collect();

        let mut w = Writer::new(target, &symbols);
        let text = w.object.section_id(StandardSection::Text);
        for (name, slot) in through {
            let id = w.symbol(slot);
            let bss = w.object.section_id(StandardSection::UninitializedData);
            w.object.add_symbol_bss(id, bss, 8, 8);
            let code = a64::jump_through(slot);
            let id = w.symbol(name);
            let at = w.object.add_symbol_data(id, text, &code.bytes, 4);
            for r in &code.relocs {
                let to = w.symbol(slot);
                w.relocate(text, at, r, to)?;
            }
        }
        for (name, bytes, pointers) in constants {
            // What needs no relocation is never written to at load.
            let section = w.object.section_id(if pointers.is_empty() {
                StandardSection::ReadOnlyData
            } else {
                StandardSection::ReadOnlyDataWithRel
            });
            let id = w.symbol(name);
            let at = w.object.add_symbol_data(id, section, bytes, 8);
            for (offset, to) in pointers {
                w.address(section, at + offset, to)?;
            }
        }
        debug_assert!(self.constants.iter().all(|c| {
            numbers
                .get(&c.0)
                .and_then(|n| w.ids.get(n))
                .is_some_and(|&id| w.object.symbol(id).section != SymbolSection::Undefined)
        }));
        w.object.write().map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use object::{Object as _, ObjectSection as _, ObjectSymbol as _, RelocationTarget};

    #[test]
    fn addresses_and_jumps() {
        let mut name = Record::default();
        name.bytes.extend(b"one\0");
        let mut game = Record::default();
        game.int(7);
        game.int(0);
        game.pointer(Some("name"));
        game.pointer(None);
        game.pointer(Some("elsewhere"));
        let tables = Tables {
            constants: vec![
                ("name".into(), name, Linkage::Local),
                ("game".into(), game, Linkage::Global),
            ],
            through: vec![("call".into(), "slot".into())],
        };
        for target in [Target::MacosArm64, Target::LinuxArm64] {
            let bytes = tables.object(target).expect("an object");
            let file = object::File::parse(&*bytes).expect("a readable object");
            let named = |name: &str| {
                file.symbols()
                    .find(|s| s.name().is_ok_and(|n| n.trim_start_matches('_') == name))
                    .expect(name)
            };
            let game = named("game");
            assert!(game.is_global() && !named("slot").is_global());
            assert!(named("elsewhere").is_undefined());
            let section = game.section_index().expect("a section");
            let section = file.section_by_index(section).expect("a section");
            let at = game.address() - section.address();
            let data = section.data().expect("its bytes");
            assert_eq!(data[at as usize..][..8], [7, 0, 0, 0, 0, 0, 0, 0]);
            let mut to: Vec<_> = section
                .relocations()
                .map(|(offset, r)| match r.target() {
                    RelocationTarget::Symbol(s) => (
                        offset - at,
                        file.symbol_by_index(s).expect("a symbol").address(),
                    ),
                    other => panic!("{other:?}"),
                })
                .collect();
            to.sort_unstable();
            assert_eq!(to, [(8, named("name").address()), (24, 0)], "{target:?}");
            let call = named("call");
            assert!(!call.is_undefined() && !named("slot").is_undefined());
        }
    }
}
