//! Compiles a module's text to an object file.

use crate::a64::{self, Abi, Given, Keep, Returns};
use crate::ir::*;
use crate::{cfg, opt, parse, place, switch};
use object::write::{
    Object, Relocation, SectionId, StandardSection, Symbol as ObjectSymbol, SymbolId, SymbolSection,
};
use object::{
    Architecture, BinaryFormat, Endianness, RelocationFlags, SymbolFlags, SymbolKind, SymbolScope,
};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    MacosArm64,
    LinuxArm64,
}

impl Target {
    pub fn from_triple(triple: &str) -> Option<Target> {
        let arm = triple.starts_with("arm64") || triple.starts_with("aarch64");
        if arm && triple.contains("apple") {
            Some(Target::MacosArm64)
        } else if arm && triple.contains("linux") {
            Some(Target::LinuxArm64)
        } else {
            None
        }
    }
}

pub struct Options<'a> {
    pub target: Target,
    /// Which functions other objects see to compile; the rest stay in the text.
    pub want: Option<&'a dyn Fn(&str) -> bool>,
}

pub struct Output {
    pub object: Vec<u8>,
    /// The functions other objects see that this object holds, with their code sizes.
    pub compiled: Vec<(String, u32)>,
    /// Those it does not, and why.
    pub rejected: Vec<(String, String)>,
    /// What register allocation added to them.
    pub counts: a64::Counts,
}

impl Output {
    /// Whether the text has nothing left that the object lacks.
    pub fn complete(&self) -> bool {
        self.rejected.is_empty()
    }
}

/// Functions are placed in chunks of about this many bytes: what often runs of all of them, then
/// what rarely runs. Every branch on a condition and every literal reaches across one.
const CHUNK: usize = 1000 << 10;

/// A function, what it returns, what must survive it and the arguments it need not be given.
type Thunk = (Sym, Returns, Keep, Given);

/// How many thunks one function gets in a module, for one way of giving its arguments.
const VARIANTS: usize = 4;
/// Beyond this many sets, not every two are weighed against each other.
const MANY: usize = 24;

/// Which registers a thunk saves for each of `sets` (and the calls that need it): at most
/// `VARIANTS` different ones, joined where that saves the fewest registers for nothing.
fn gather(sets: &[(Keep, u32)]) -> Vec<Keep> {
    let mut groups: Vec<(Keep, u32)> = sets.to_vec();
    let mut of: Vec<usize> = (0..sets.len()).collect();
    let mut live: Vec<usize> = (0..sets.len()).collect();
    while live.len() > VARIANTS {
        let mut best = (u64::MAX, 0, 0);
        // Of many, the least used goes first, wherever it fits best.
        let first = (live.len() > MANY)
            .then(|| (0..live.len()).min_by_key(|&i| groups[live[i]].1))
            .flatten();
        for (i, &a) in live.iter().enumerate() {
            for (j, &b) in live.iter().enumerate().skip(i + 1) {
                if first.is_some_and(|f| f != i && f != j) {
                    continue;
                }
                let both = groups[a].0.with(groups[b].0).pairs();
                let waste =
                    |g: usize| u64::from(both - groups[g].0.pairs()) * u64::from(groups[g].1);
                best = best.min((waste(a) + waste(b), i, j));
            }
        }
        let (a, b) = (live[best.1], live[best.2]);
        groups[a] = (groups[a].0.with(groups[b].0), groups[a].1 + groups[b].1);
        live.remove(best.2);
        of.iter_mut().filter(|g| **g == b).for_each(|g| *g = a);
    }
    of.into_iter().map(|g| groups[g].0).collect()
}

/// One function's code under its name.
struct Item {
    sym: Sym,
    code: a64::Code,
}

/// Reads a function, puts the inlined helpers in place and leaves its slots.
fn prepare(
    parsed: &parse::Parsed<'_>,
    at: usize,
    by_name: &HashMap<Sym, usize>,
    inlined: &mut HashMap<Sym, Func>,
    depth: u32,
) -> Result<Func, String> {
    let source = &parsed.functions[at];
    let mut f = parse::function(parsed, source)?;
    let mut need: Vec<Sym> = f
        .calls
        .iter()
        .filter_map(|c| match c.callee {
            Callee::Sym(s) => Some(s),
            Callee::Value(_) => None,
        })
        .collect();
    need.sort_unstable();
    need.dedup();
    for s in need {
        let Some(&n) = by_name.get(&s) else { continue };
        if !parsed.functions[n].always_inline || inlined.contains_key(&s) || n == at {
            continue;
        }
        if depth > 16 {
            return Err("helpers that inline each other".into());
        }
        let g = prepare(parsed, n, by_name, inlined, depth + 1)?;
        inlined.insert(s, g);
    }
    cfg::promote(&mut f);
    cfg::inline(&mut f, |s| inlined.get(&s).filter(|_| s != source.sym));
    if source.always_inline {
        cfg::tidy(&mut f);
    }
    Ok(f)
}

/// One function as `compile` hands it to the passes, for tests.
#[cfg(test)]
pub fn prepared(parsed: &parse::Parsed<'_>, at: usize) -> Result<Func, String> {
    let all = parsed.functions.iter().enumerate();
    let by_name = all.map(|(n, s)| (s.sym, n)).collect();
    prepare(parsed, at, &by_name, &mut HashMap::new(), 0)
}

/// Compiles the text of one module.
pub fn compile(text: &str, options: &Options<'_>) -> Result<Output, String> {
    let parsed = parse::module(text)?;
    let symbols = &parsed.module.symbols;
    let by_name: HashMap<Sym, usize> = parsed
        .functions
        .iter()
        .enumerate()
        .map(|(n, s)| (s.sym, n))
        .collect();
    let own: HashSet<Sym> = parsed
        .functions
        .iter()
        .filter(|s| !s.copy)
        .map(|s| s.sym)
        .collect();
    let preserving = |s: Sym| {
        let symbol = &symbols[s as usize];
        if symbol.cold && symbol.linkage == Linkage::Local && own.contains(&s) {
            Abi::Preserve
        } else {
            Abi::C
        }
    };
    let mut inlined = HashMap::new();
    let mut read = |s: Sym| -> Result<Func, String> {
        let mut f = prepare(&parsed, by_name[&s], &by_name, &mut inlined, 0)?;
        opt::optimize(&mut f);
        switch::lower(&mut f);
        Ok(f)
    };
    let assemble = |s: Sym, mut f: Func, held: Keep| -> Result<a64::Code, String> {
        let freq = place::place(&mut f);
        a64::compile(&f, &freq, preserving(s), &preserving, held)
    };
    let visible = |s: Sym| symbols[s as usize].linkage != Linkage::Local;
    // Local functions are compiled for whoever calls them.
    let mut rejected = Vec::new();
    let mut compiled = Vec::new();
    let mut order: Vec<Sym> = Vec::new();
    let whole = options.want.is_none();
    let data: HashMap<Sym, &Data> = parsed.module.data.iter().map(|d| (d.sym, d)).collect();
    let mut data_order: Vec<Sym> = Vec::new();
    let mut roots: Vec<Sym> = Vec::new();
    for source in &parsed.functions {
        let name = &symbols[source.sym as usize].name;
        if source.copy || !visible(source.sym) {
            continue;
        }
        if options.want.is_none_or(|want| want(name)) {
            roots.push(source.sym);
        } else {
            rejected.push((name.clone(), "not asked for".to_owned()));
        }
    }
    // Functions that save for their callers come last: by then it is known what those hold.
    let mut made: HashMap<Sym, Result<a64::Code, String>> = HashMap::new();
    let mut held: HashMap<Sym, Keep> = HashMap::new();
    let mut known: HashSet<Sym> = HashSet::new();
    let mut saving: Vec<Sym> = Vec::new();
    let mut stack = roots.clone();
    // Functions other objects see are compiled only if asked for.
    let wanted: HashSet<Sym> = roots.iter().copied().collect();
    let ours = |s: Sym| own.contains(&s) && (!visible(s) || wanted.contains(&s));
    if whole {
        stack.extend(data.keys().filter(|&&s| visible(s)));
    }
    while let Some(s) = stack.pop() {
        if !known.insert(s) {
            continue;
        }
        if let Some(d) = data.get(&s) {
            for item in &d.items {
                if let Datum::Ptr(Some(p)) = *item {
                    held.insert(p, Keep::ALL);
                    stack.push(p);
                }
            }
            continue;
        }
        if !ours(s) {
            continue;
        }
        if preserving(s) == Abi::Preserve {
            saving.push(s);
            continue;
        }
        let code = read(s).and_then(|f| assemble(s, f, Keep::ALL));
        for r in code.iter().flat_map(|code| &code.relocs) {
            let (t, keep) = match r.target {
                a64::Target::Thunk(t, _, keep, _) => (t, keep),
                a64::Target::Sym(t) => (t, Keep::ALL),
            };
            let all = held.entry(t).or_default();
            *all = all.with(keep);
            stack.push(t);
        }
        made.insert(s, code);
    }
    let mut bodies = Vec::with_capacity(saving.len());
    while let Some(s) = saving.pop() {
        // What these reach has to keep everything.
        if let Some(d) = data.get(&s) {
            let named = d.items.iter().filter_map(|item| match item {
                Datum::Ptr(p) => *p,
                _ => None,
            });
            for t in named {
                held.insert(t, Keep::ALL);
                if known.insert(t) {
                    saving.push(t);
                }
            }
        } else if ours(s) {
            let f = read(s);
            for t in f.iter().flat_map(Func::names) {
                held.insert(t, Keep::ALL);
                if known.insert(t) {
                    saving.push(t);
                }
            }
            bodies.push((s, f));
        }
    }
    for (s, f) in bodies {
        let keep = held.get(&s).copied().unwrap_or(Keep::ALL);
        made.insert(s, f.and_then(|f| assemble(s, f, keep)));
    }
    let mut placed: HashSet<Sym> = HashSet::new();
    let mut thunks: Vec<Thunk> = Vec::new();
    let mut uses: HashMap<Thunk, Thunk> = HashMap::new();
    let mut close = |root: Vec<Sym>| -> Result<(), String> {
        // Everything local a root reaches, or an error if some of it does not compile.
        let mut seen: Vec<Sym> = Vec::new();
        let mut tables: Vec<Sym> = Vec::new();
        let mut stack = root;
        while let Some(s) = stack.pop() {
            if placed.contains(&s) || seen.contains(&s) || tables.contains(&s) {
                continue;
            }
            if let Some(d) = data.get(&s) {
                tables.push(s);
                for item in &d.items {
                    if let Datum::Ptr(Some(p)) = *item {
                        stack.push(p);
                    }
                }
                continue;
            }
            if !own.contains(&s) || (visible(s) && !seen.is_empty()) {
                continue;
            }
            let Some(code) = made.get(&s) else {
                return Err(format!("{} was missed", symbols[s as usize].name));
            };
            let code = code.as_ref().map_err(|e| {
                if visible(s) {
                    e.clone()
                } else {
                    format!("{}: {e}", symbols[s as usize].name)
                }
            })?;
            seen.push(s);
            for r in &code.relocs {
                let (a64::Target::Sym(t) | a64::Target::Thunk(t, ..)) = r.target;
                stack.push(t);
            }
        }
        placed.extend(seen.iter().chain(&tables));
        order.extend(seen);
        data_order.extend(tables);
        Ok(())
    };
    for &root in &roots {
        let name = symbols[root as usize].name.clone();
        match close(vec![root]) {
            Ok(()) => compiled.push((name, root)),
            Err(e) => rejected.push((name, e)),
        }
    }
    if whole {
        for d in &parsed.module.data {
            if visible(d.sym)
                && let Err(e) = close(vec![d.sym])
            {
                rejected.push((symbols[d.sym as usize].name.clone(), e));
            }
        }
    }
    let mut items = Vec::with_capacity(order.len());
    for s in order {
        if let Some(Ok(code)) = made.remove(&s) {
            items.push(Item { sym: s, code });
        }
    }
    let mut counts = a64::Counts::default();
    for item in &items {
        counts += item.code.counts;
    }
    // Which registers each call of a function needs saved, and how many calls need them.
    let mut calls: HashMap<(Sym, Returns, Given), BTreeMap<Keep, u32>> = HashMap::new();
    let mut order: Vec<(Sym, Returns, Given)> = Vec::new();
    for item in &items {
        for r in &item.code.relocs {
            if let a64::Target::Thunk(s, returns, keep, given) = r.target
                && preserving(s) != Abi::Preserve
            {
                let key = (s, returns, given);
                let keeps = calls.entry(key).or_insert_with(|| {
                    order.push(key);
                    BTreeMap::new()
                });
                *keeps.entry(keep).or_default() += 1;
            }
        }
    }
    for key @ (s, returns, given) in order {
        let sets: Vec<(Keep, u32)> = calls[&key].iter().map(|(&k, &n)| (k, n)).collect();
        let chosen = gather(&sets);
        let mut made: Vec<Keep> = Vec::new();
        for (&(keep, _), to) in sets.iter().zip(chosen) {
            if !made.contains(&to) {
                made.push(to);
                thunks.push((s, returns, to, given));
            }
            uses.insert((s, returns, keep, given), (s, returns, to, given));
        }
    }
    let sizes: HashMap<Sym, u32> = items
        .iter()
        .map(|i| (i.sym, i.code.bytes.len() as u32))
        .collect();
    let tables: Vec<&Data> = data_order
        .iter()
        .filter_map(|s| data.get(s).copied())
        .collect();
    let object = write(
        options.target,
        symbols,
        &items,
        (&thunks, &uses),
        &tables,
        &preserving,
    )?;
    Ok(Output {
        object,
        compiled: compiled
            .into_iter()
            .map(|(name, s)| (name, sizes.get(&s).copied().unwrap_or(0)))
            .collect(),
        rejected,
        counts,
    })
}

pub(crate) struct Writer<'a> {
    pub object: Object<'static>,
    pub ids: HashMap<Sym, SymbolId>,
    symbols: &'a [Symbol],
    target: Target,
}

impl<'a> Writer<'a> {
    pub fn new(target: Target, symbols: &'a [Symbol]) -> Self {
        let format = match target {
            Target::MacosArm64 => BinaryFormat::MachO,
            Target::LinuxArm64 => BinaryFormat::Elf,
        };
        let mut object = Object::new(format, Architecture::Aarch64, Endianness::Little);
        if target == Target::MacosArm64 {
            // No `set_subsections_via_symbols`: the parts of a function name each other, so the
            // linker must not move them.
            let mut version = object::write::MachOBuildVersion::default();
            version.platform = object::macho::PLATFORM_MACOS;
            version.minos = object::macho::Version(11 << 16);
            version.sdk = object::macho::Version(11 << 16);
            object.set_macho_build_version(version);
        }
        Writer {
            object,
            ids: HashMap::new(),
            symbols,
            target,
        }
    }

    /// What `r`, in code that begins at `at` of `section`, refers to.
    pub fn relocate(
        &mut self,
        section: SectionId,
        at: u64,
        r: &a64::Reloc,
        symbol: SymbolId,
    ) -> Result<(), String> {
        let macho = |r_type, r_pcrel| RelocationFlags::MachO {
            r_type,
            r_pcrel,
            r_length: 2,
        };
        let elf = |r_type| RelocationFlags::Elf { r_type };
        use a64::RelocKind::*;
        use object::{elf, macho};
        let flags = match (self.target, r.kind) {
            (Target::MacosArm64, Branch) => macho(macho::ARM64_RELOC_BRANCH26, true),
            (Target::MacosArm64, Page) => macho(macho::ARM64_RELOC_PAGE21, true),
            (Target::MacosArm64, PageOffset | PageOffset8) => {
                macho(macho::ARM64_RELOC_PAGEOFF12, false)
            }
            (Target::LinuxArm64, Branch) => elf(elf::R_AARCH64_CALL26),
            (Target::LinuxArm64, Page) => elf(elf::R_AARCH64_ADR_PREL_PG_HI21),
            (Target::LinuxArm64, PageOffset) => elf(elf::R_AARCH64_ADD_ABS_LO12_NC),
            (Target::LinuxArm64, PageOffset8) => elf(elf::R_AARCH64_LDST64_ABS_LO12_NC),
        };
        self.relocation(section, at + u64::from(r.offset), symbol, flags)
    }

    /// The address of `to` at `offset` of `section`.
    pub fn address(&mut self, section: SectionId, offset: u64, to: Sym) -> Result<(), String> {
        let symbol = self.symbol(to);
        let flags = match self.target {
            Target::MacosArm64 => RelocationFlags::MachO {
                r_type: object::macho::ARM64_RELOC_UNSIGNED,
                r_pcrel: false,
                r_length: 3,
            },
            Target::LinuxArm64 => RelocationFlags::Elf {
                r_type: object::elf::R_AARCH64_ABS64,
            },
        };
        self.relocation(section, offset, symbol, flags)
    }

    fn relocation(
        &mut self,
        section: SectionId,
        offset: u64,
        symbol: SymbolId,
        flags: RelocationFlags,
    ) -> Result<(), String> {
        let relocation = Relocation {
            offset,
            symbol,
            addend: 0,
            flags,
        };
        self.object
            .add_relocation(section, relocation)
            .map_err(|e| e.to_string())
    }

    pub fn symbol(&mut self, s: Sym) -> SymbolId {
        if let Some(&id) = self.ids.get(&s) {
            return id;
        }
        let symbol = &self.symbols[s as usize];
        let id = self.object.add_symbol(ObjectSymbol {
            name: symbol.name.clone().into_bytes(),
            value: 0,
            size: 0,
            kind: SymbolKind::Text,
            scope: match symbol.linkage {
                Linkage::Local => SymbolScope::Compilation,
                Linkage::Hidden => SymbolScope::Linkage,
                _ => SymbolScope::Dynamic,
            },
            weak: false,
            section: SymbolSection::Undefined,
            flags: SymbolFlags::None,
        });
        self.ids.insert(s, id);
        id
    }
}

/// Puts the functions into `text`, each in one or two parts, and notes where offsets into their
/// code count from: before `Code::hot` and from there on.
fn place<'c>(
    w: &mut Writer,
    text: SectionId,
    items: &'c [Item],
    pending: &mut Vec<([u64; 2], &'c a64::Code)>,
) -> Result<(), String> {
    let mut bytes: Vec<u8> = Vec::new();
    let mut rest = items;
    while !rest.is_empty() {
        let mut size = 0;
        let fits = |i: &&Item| {
            size += i.code.bytes.len() + 32;
            size < CHUNK
        };
        let count = rest.iter().take_while(fits).count().max(1);
        let chunk;
        (chunk, rest) = rest.split_at(count);
        let first = pending.len();
        for item in chunk {
            let hot = if w.symbols[item.sym as usize].cold {
                0
            } else {
                item.code.hot
            };
            bytes.resize(bytes.len().next_multiple_of(16), 0);
            pending.push(([bytes.len() as u64, u64::from(hot)], &item.code));
            bytes.extend(&item.code.bytes[..hot as usize]);
        }
        for (item, (place, code)) in chunk.iter().zip(&mut pending[first..]) {
            let hot = place[1] as usize;
            // Literals of 16 bytes stay aligned.
            bytes.resize(bytes.len().next_multiple_of(16) + hot % 16, 0);
            let cold = bytes.len() as u64;
            bytes.extend(&code.bytes[hot..]);
            let id = w.symbol(item.sym);
            let whole = hot == 0;
            let symbol = w.object.symbol_mut(id);
            symbol.section = SymbolSection::Section(text);
            symbol.value = if whole { cold } else { place[0] };
            symbol.size = if whole { code.bytes.len() } else { hot } as u64;
            if !whole && hot < code.bytes.len() {
                w.object.add_symbol(ObjectSymbol {
                    name: format!("{}.rare", w.symbols[item.sym as usize].name).into_bytes(),
                    value: cold,
                    size: (code.bytes.len() - hot) as u64,
                    kind: SymbolKind::Text,
                    scope: SymbolScope::Compilation,
                    weak: false,
                    section: SymbolSection::Section(text),
                    flags: SymbolFlags::None,
                });
            }
            let shift = cold as i64 - place[0] as i64 - hot as i64;
            if !whole {
                for c in &code.cross {
                    let at = u64::from(c.at) * 4;
                    let (at, by) = if at < hot as u64 {
                        (place[0] + at, shift)
                    } else {
                        (cold + at - hot as u64, -shift)
                    };
                    c.field.move_by(&mut bytes[at as usize..][..4], by)?;
                }
            }
            *place = [place[0], cold.wrapping_sub(hot as u64)];
            if whole {
                place[0] = cold;
            }
        }
    }
    w.object.append_section_data(text, &bytes, 16);
    Ok(())
}

fn write(
    target: Target,
    symbols: &[Symbol],
    items: &[Item],
    (thunks, uses): (&[Thunk], &HashMap<Thunk, Thunk>),
    tables: &[&Data],
    preserving: &dyn Fn(Sym) -> Abi,
) -> Result<Vec<u8>, String> {
    let mut w = Writer::new(target, symbols);
    let text = w.object.section_id(StandardSection::Text);
    let rodata = w.object.section_id(StandardSection::ReadOnlyDataWithRel);
    let mut pending: Vec<([u64; 2], &a64::Code)> = Vec::new();
    place(&mut w, text, items, &mut pending)?;
    let thunk_codes: Vec<a64::Code> = thunks
        .iter()
        .map(|t| a64::thunk(t.0, t.1, t.2, t.3))
        .collect();
    let mut thunk_ids = HashMap::new();
    for (key, code) in thunks.iter().zip(&thunk_codes) {
        let mut name = format!(
            "{}.keep{}.{:02x}.{:04x}",
            symbols[key.0 as usize].name, key.1 as u8, key.2.ints, key.2.floats
        );
        for (to, what) in key.3.0.iter().enumerate().filter(|g| *g.1 != 0) {
            name.push_str(&format!(".{to}={what}"));
        }
        let id = w.object.add_symbol(ObjectSymbol {
            name: name.into_bytes(),
            value: 0,
            size: 0,
            kind: SymbolKind::Text,
            scope: SymbolScope::Compilation,
            weak: false,
            section: SymbolSection::Undefined,
            flags: SymbolFlags::None,
        });
        let at = w.object.add_symbol_data(id, text, &code.bytes, 16);
        thunk_ids.insert(*key, id);
        pending.push(([at, at], code));
    }
    for (at, code) in pending {
        for r in &code.relocs {
            let symbol = match r.target {
                a64::Target::Thunk(s, returns, keep, given) if preserving(s) != Abi::Preserve => {
                    thunk_ids[&uses[&(s, returns, keep, given)]]
                }
                a64::Target::Sym(s) | a64::Target::Thunk(s, ..) => w.symbol(s),
            };
            let at = at[usize::from(r.offset >= code.hot)];
            w.relocate(text, at, r, symbol)?;
        }
    }
    for data in tables {
        let mut bytes = Vec::new();
        let mut pointers = Vec::new();
        for item in &data.items {
            match *item {
                Datum::I8(n) => bytes.push(n),
                Datum::I32(n) => bytes.extend(n.to_le_bytes()),
                Datum::I64(n) => bytes.extend(n.to_le_bytes()),
                Datum::Ptr(p) => {
                    if let Some(p) = p {
                        pointers.push((bytes.len() as u64, p));
                    }
                    bytes.extend([0; 8]);
                }
            }
        }
        let id = w.symbol(data.sym);
        let at = w.object.add_symbol_data(id, rodata, &bytes, 8);
        for (offset, p) in pointers {
            w.address(rodata, at + offset, p)?;
        }
    }
    w.object.write().map_err(|e| e.to_string())
}

/// The text without the functions `gone` names, declared instead.
pub fn strip(text: &str, gone: &HashSet<&str>) -> String {
    let mut out = String::with_capacity(text.len() / 4);
    let mut at = 0;
    let mut copy = 0;
    while let Some(n) = text[at..].find("\ndefine ") {
        let start = at + n + 1;
        let Some(end) = text[start..].find("\n}").map(|n| start + n + 3) else {
            break;
        };
        let end = end.min(text.len());
        let header = text[start..].lines().next().unwrap_or("");
        let name = header
            .find('@')
            .map_or("", |n| header[n + 1..].split('(').next().unwrap_or(""))
            .trim_matches('"');
        if gone.contains(name) {
            out.push_str(&text[copy..start]);
            let head = header.trim_end().trim_end_matches('{');
            let close = head.rfind(')').map_or(head.len(), |n| n + 1);
            out.push_str("declare ");
            out.push_str(&head["define ".len()..close]);
            out.push('\n');
            copy = end;
        }
        at = end - 1;
    }
    out.push_str(&text[copy..]);
    out
}
