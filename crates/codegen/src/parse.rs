//! Reads the IR text the native emitter prints (`emit/llvm`) into the SSA form. It knows the
//! instructions that emitter uses, not LLVM's language: anything else is an error that names
//! the line, and the caller falls back.

use crate::ir::*;
use std::collections::HashMap;

pub type Result<T> = std::result::Result<T, String>;

/// A function's text and what its header and attributes say.
pub struct Source<'a> {
    pub sym: Sym,
    header: &'a str,
    body: &'a str,
    pub always_inline: bool,
    pub cold: bool,
    /// A copy of another object's function, for inlining only.
    pub copy: bool,
}

/// A module split into its items, with functions still as text.
pub struct Parsed<'a> {
    pub module: Module,
    pub functions: Vec<Source<'a>>,
    meta: Meta,
}

#[derive(Default)]
struct Meta {
    weights: HashMap<u32, Weight>,
    mem: HashMap<u32, Mem>,
}

struct Cursor<'a> {
    text: &'a str,
}

fn word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'$' | b'-')
}

impl<'a> Cursor<'a> {
    fn skip(&mut self) {
        self.text = self.text.trim_start();
    }
    fn eat(&mut self, token: &str) -> bool {
        self.skip();
        if let Some(rest) = self.text.strip_prefix(token) {
            // A word must end here.
            let ends = !token.as_bytes().last().copied().is_some_and(word_byte)
                || !rest.as_bytes().first().copied().is_some_and(word_byte);
            if ends {
                self.text = rest;
                return true;
            }
        }
        false
    }
    fn expect(&mut self, token: &str) -> Result<()> {
        if self.eat(token) {
            Ok(())
        } else {
            Err(format!("expected `{token}` at `{}`", clip(self.text)))
        }
    }
    fn word(&mut self) -> &'a str {
        self.skip();
        let end = self
            .text
            .bytes()
            .position(|b| !word_byte(b))
            .unwrap_or(self.text.len());
        let (word, rest) = self.text.split_at(end);
        self.text = rest;
        word
    }
    /// A name after `%` or `@`, quoted or not.
    fn name(&mut self) -> &'a str {
        if let Some(rest) = self.text.strip_prefix('"')
            && let Some(end) = rest.find('"')
        {
            self.text = &rest[end + 1..];
            return &rest[..end];
        }
        self.word()
    }
    fn local(&mut self) -> Result<&'a str> {
        self.skip();
        match self.text.strip_prefix('%') {
            Some(rest) => {
                self.text = rest;
                Ok(self.name())
            }
            None => Err(format!("expected a local at `{}`", clip(self.text))),
        }
    }
    fn number(&mut self) -> Result<i64> {
        let word = self.word();
        word.parse::<i64>()
            .or_else(|_| word.parse::<u64>().map(|n| n as i64))
            .map_err(|_| format!("expected a number, not `{word}`"))
    }
    fn ty(&mut self) -> Result<Ty> {
        self.skip();
        if self.eat("<") {
            self.expect("2")?;
            self.expect("x")?;
            let ty = match self.word() {
                "float" => Ty::V2F32,
                "double" => Ty::V2F64,
                "i32" => Ty::V2I32,
                "i64" => Ty::V2I64,
                // A comparison's mask: its width comes from its operands.
                "i1" => Ty::Void,
                other => return Err(format!("vector of {other}")),
            };
            self.expect(">")?;
            return Ok(ty);
        }
        if self.eat("{") {
            self.expect("ptr")?;
            self.expect(",")?;
            self.expect("i32")?;
            self.expect("}")?;
            return Ok(Ty::Pair);
        }
        Ok(match self.word() {
            "void" => Ty::Void,
            "i1" => Ty::I1,
            "i8" => Ty::I8,
            "i16" => Ty::I16,
            "i32" => Ty::I32,
            "i64" | "ptr" => Ty::I64,
            "float" => Ty::F32,
            "double" => Ty::F64,
            other => return Err(format!("type `{other}`")),
        })
    }
}

fn clip(text: &str) -> &str {
    let line = text.lines().next().unwrap_or("");
    &line[..line.len().min(80)]
}

/// Splits a module into its items.
pub fn module(text: &str) -> Result<Parsed<'_>> {
    let mut module = Module::default();
    let mut attributes: HashMap<u32, (bool, bool)> = HashMap::new();
    let mut meta = Meta::default();
    let mut names: HashMap<u32, &str> = HashMap::new();
    let mut tags: Vec<(u32, u32)> = Vec::new();
    let mut raw: Vec<(&str, &str)> = Vec::new();
    let mut declared: Vec<&str> = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let end = text[at..].find('\n').map_or(text.len(), |n| at + n);
        let line = &text[at..end];
        let next = (end + 1).min(text.len());
        match line.as_bytes().first() {
            Some(b'd') if line.starts_with("define") => {
                let close = text[next..]
                    .find("\n}")
                    .ok_or("a function without an end")?
                    + next;
                raw.push((line, &text[next..close + 1]));
                at = (close + 3).min(text.len());
                continue;
            }
            Some(b'd') => declared.push(line),
            Some(b'@') => data(&mut module, line)?,
            Some(b'a') if line.starts_with("attributes #") => {
                let mut c = Cursor { text: &line[12..] };
                let id = c.number()? as u32;
                attributes.insert(id, (line.contains("alwaysinline"), line.contains(" cold")));
            }
            Some(b'!') => {
                let mut c = Cursor { text: &line[1..] };
                let id = c.number()? as u32;
                c.expect("=")?;
                c.expect("!{")?;
                if c.eat("!\"branch_weights\", i32") {
                    let a = c.number()?;
                    c.expect(",")?;
                    c.expect("i32")?;
                    let b = c.number()?;
                    let weight = (a * 4096 / (a + b)).clamp(1, 4095);
                    meta.weights.insert(id, weight as Weight);
                } else if let Some(rest) = c.text.strip_prefix("!\"") {
                    names.insert(id, rest.split('"').next().unwrap_or(""));
                } else if c.eat("!") {
                    tags.push((id, c.number()? as u32));
                }
            }
            _ => {}
        }
        at = next;
    }
    for (id, base) in tags {
        let mem = match names.get(&base) {
            Some(&"machine") => Mem::Machine,
            Some(&"guest") => Mem::Guest,
            _ => continue,
        };
        meta.mem.insert(id, mem);
    }
    let attribute = |line: &str| -> (bool, bool) {
        let tail = line.rfind(')').map_or("", |n| &line[n..]);
        let group = tail
            .find('#')
            .and_then(|n| {
                Cursor {
                    text: &tail[n + 1..],
                }
                .number()
                .ok()
            })
            .and_then(|n| attributes.get(&(n as u32)).copied())
            .unwrap_or_default();
        (
            group.0 || tail.contains("alwaysinline"),
            group.1 || tail.contains(" cold"),
        )
    };
    for line in declared {
        let Some(n) = line.find('@') else { continue };
        let name = Cursor {
            text: &line[n + 1..],
        }
        .name();
        let sym = module.symbol(name);
        module.symbols[sym as usize].cold = attribute(line).1;
    }
    let mut functions = Vec::with_capacity(raw.len());
    for (header, body) in raw {
        let n = header.find('@').ok_or("a function without a name")?;
        let name = Cursor {
            text: &header[n + 1..],
        }
        .name();
        let before = &header[..n];
        let (always_inline, cold) = attribute(header);
        let copy = before.contains("available_externally");
        let sym = module.symbol(name);
        let symbol = &mut module.symbols[sym as usize];
        symbol.cold = cold;
        if !copy {
            symbol.linkage = if before.contains("internal") {
                Linkage::Local
            } else if before.contains("hidden") {
                Linkage::Hidden
            } else {
                Linkage::Global
            };
        }
        functions.push(Source {
            sym,
            header,
            body,
            always_inline,
            cold,
            copy,
        });
    }
    Ok(Parsed {
        module,
        functions,
        meta,
    })
}

fn data(module: &mut Module, line: &str) -> Result<()> {
    let mut c = Cursor { text: &line[1..] };
    let sym = {
        let name = c.name();
        module.symbol(name)
    };
    c.expect("=")?;
    let mut linkage = Linkage::Global;
    loop {
        if c.eat("private") || c.eat("internal") {
            linkage = Linkage::Local;
        } else if c.eat("hidden") {
            linkage = Linkage::Hidden;
        } else if !(c.eat("unnamed_addr") || c.eat("constant")) {
            break;
        }
    }
    module.symbols[sym as usize].linkage = linkage;
    c.expect("[")?;
    let count = c.number()? as usize;
    c.expect("x")?;
    let kind = c.word();
    c.expect("]")?;
    let mut items = Vec::with_capacity(count);
    let zero = match kind {
        "ptr" => Datum::Ptr(None),
        "i64" => Datum::I64(0),
        "i32" => Datum::I32(0),
        "i8" => Datum::I8(0),
        other => return Err(format!("data of {other}")),
    };
    if c.eat("zeroinitializer") {
        items.resize(count, zero);
    } else {
        c.expect("[")?;
        while !c.eat("]") {
            c.word();
            c.skip();
            items.push(if let Some(rest) = c.text.strip_prefix('@') {
                c.text = rest;
                let name = c.name();
                Datum::Ptr(Some(module.symbol(name)))
            } else if c.eat("null") {
                Datum::Ptr(None)
            } else {
                match zero {
                    Datum::I32(_) => Datum::I32(c.number()? as u32),
                    Datum::I8(_) => Datum::I8(c.number()? as u8),
                    _ => Datum::I64(c.number()? as u64),
                }
            });
            c.eat(",");
        }
    }
    module.data.push(Data { sym, items });
    Ok(())
}

struct Reader<'a, 'm> {
    f: Func,
    names: Map<&'a str, V>,
    labels: Map<&'a str, B>,
    defined: Vec<bool>,
    symbols: &'m HashMap<String, Sym>,
    cold: &'m [Symbol],
    meta: &'m Meta,
    block: B,
    /// Block, parameter position, source block, value.
    incoming: Vec<(B, u32, B, V)>,
}

/// Reads one function into SSA form, its `alloca`s still in memory.
pub fn function(parsed: &Parsed<'_>, source: &Source<'_>) -> Result<Func> {
    let mut r = Reader {
        f: Func {
            sym: source.sym,
            ..Func::default()
        },
        names: Map::default(),
        labels: Map::default(),
        defined: Vec::new(),
        symbols: &parsed.module.names,
        cold: &parsed.module.symbols,
        meta: &parsed.meta,
        block: 0,
        incoming: Vec::new(),
    };
    r.header(source.header)?;
    let mut first = true;
    for line in source.body.lines() {
        let text = line.trim();
        if text.is_empty() || text.starts_with(';') {
            continue;
        }
        if let Some(label) = text.strip_suffix(':') {
            let b = r.label(label);
            if first {
                debug_assert_eq!(b, 0);
            }
            if r.defined.get(b as usize) == Some(&true) {
                return Err(format!("two blocks named {label}"));
            }
            r.block = b;
            first = false;
            r.defined[b as usize] = true;
            continue;
        }
        r.line(text).map_err(|e| format!("{e} in `{text}`"))?;
    }
    r.finish()
}

impl<'a> Reader<'a, '_> {
    fn header(&mut self, header: &'a str) -> Result<()> {
        let mut c = Cursor { text: header };
        c.expect("define")?;
        while c.eat("internal")
            || c.eat("hidden")
            || c.eat("available_externally")
            || c.eat("fastcc")
            || c.eat("private")
        {}
        self.f.ret = c.ty()?;
        let open = c.text.find('(').ok_or("no parameters")?;
        c.text = &c.text[open + 1..];
        // Block 0 is the first label. Its name is known only when the body starts, so the
        // first `label` call makes it.
        self.f.blocks.push(Block::default());
        let mut index = 0;
        while !c.eat(")") {
            let ty = c.ty()?;
            while c.eat("noalias") || c.eat("noundef") || c.eat("nonnull") {}
            let name = c.local()?;
            let v = self.f.push(Inst::new(Op::Param, ty, &[], index));
            self.f.blocks[0].params.push(v);
            self.names.insert(name, v);
            index += 1;
            c.eat(",");
        }
        Ok(())
    }

    fn label(&mut self, name: &'a str) -> B {
        if let Some(&b) = self.labels.get(name) {
            return b;
        }
        let b = if self.labels.is_empty() {
            0
        } else {
            self.f.blocks.push(Block::default());
            (self.f.blocks.len() - 1) as B
        };
        self.defined.resize(self.f.blocks.len(), false);
        self.labels.insert(name, b);
        b
    }

    fn sym(&self, name: &str) -> Result<Sym> {
        self.symbols
            .get(name)
            .copied()
            .ok_or_else(|| format!("unknown symbol {name}"))
    }

    fn operand(&mut self, c: &mut Cursor<'a>, ty: Ty) -> Result<V> {
        c.skip();
        match c.text.as_bytes().first() {
            Some(b'%') => {
                let name = c.local()?;
                if let Some(&v) = self.names.get(name) {
                    return Ok(v);
                }
                // Defined further on: its definition fills this record in.
                let v = self.f.undef(ty);
                self.names.insert(name, v);
                Ok(v)
            }
            Some(b'@') => {
                c.text = &c.text[1..];
                let sym = self.sym(c.name())?;
                Ok(self.add(Inst::new(Op::SymAddr, Ty::I64, &[], i64::from(sym))))
            }
            Some(b'<') => {
                c.text = &c.text[1..];
                let mut lanes = [0u64; 2];
                for lane in &mut lanes {
                    let ty = c.ty()?;
                    let v = self.operand(c, ty)?;
                    *lane = self.f.as_const(v).ok_or("a vector that is not constant")?;
                    c.eat(",");
                }
                c.expect(">")?;
                Ok(if ty.bits() == 64 {
                    self.f.vconst(ty, lanes[0] | lanes[1] << 32, 0)
                } else {
                    self.f.vconst(ty, lanes[0], lanes[1])
                })
            }
            Some(b'{') => {
                c.text = &c.text[1..];
                let a = c.ty()?;
                let a = self.operand(c, a)?;
                c.expect(",")?;
                let b = c.ty()?;
                let b = self.operand(c, b)?;
                c.expect("}")?;
                Ok(self.add(Inst::new(Op::MkPair, Ty::Pair, &[a, b], 0)))
            }
            _ => {
                let word = c.word();
                match word {
                    "true" => Ok(self.f.iconst(ty, 1)),
                    "false" | "null" => Ok(self.f.iconst(ty, 0)),
                    "zeroinitializer" => Ok(self.f.vconst(ty, 0, 0)),
                    "poison" | "undef" => Ok(self.f.undef(ty)),
                    _ if ty.is_int() => {
                        let n = word
                            .parse::<i64>()
                            .or_else(|_| word.parse::<u64>().map(|n| n as i64))
                            .map_err(|_| format!("operand `{word}`"))?;
                        Ok(self.f.iconst(ty, n as u64))
                    }
                    _ => {
                        let bits = if let Some(hex) = word.strip_prefix("0x") {
                            u64::from_str_radix(hex, 16).map_err(|_| "float constant")?
                        } else {
                            word.parse::<f64>().map_err(|_| "float constant")?.to_bits()
                        };
                        let bits = if ty == Ty::F32 {
                            u64::from((f64::from_bits(bits) as f32).to_bits())
                        } else {
                            bits
                        };
                        Ok(self.f.vconst(ty, bits, 0))
                    }
                }
            }
        }
    }

    fn add(&mut self, inst: Inst) -> V {
        let v = self.f.push(inst);
        self.f.blocks[self.block as usize].insts.push(v);
        v
    }

    /// Gives `name` the result of `inst`.
    fn define(&mut self, name: &'a str, inst: Inst) {
        if let Some(&v) = self.names.get(name) {
            self.f.insts[v as usize] = inst;
            self.f.blocks[self.block as usize].insts.push(v);
        } else {
            let v = self.add(inst);
            self.names.insert(name, v);
        }
    }

    fn typed(&mut self, c: &mut Cursor<'a>) -> Result<(Ty, V)> {
        let mut ty = c.ty()?;
        if ty == Ty::Void {
            // A `<2 x i1>`: the operand was defined above and knows its width.
            c.skip();
            let name = c.text.strip_prefix('%').map(|t| Cursor { text: t }.name());
            ty = name
                .and_then(|n| self.names.get(n))
                .map_or(Ty::V2I64, |&v| self.f.ty(v));
        }
        let v = self.operand(c, ty)?;
        Ok((ty, v))
    }

    /// The trailing `, align n, !tbaa !n`.
    fn mem(&self, c: &mut Cursor<'a>) -> Mem {
        let mut mem = Mem::Any;
        if let Some(n) = c.text.find("!tbaa !")
            && let Ok(id) = (Cursor {
                text: &c.text[n + 7..],
            })
            .number()
        {
            mem = self.meta.mem.get(&(id as u32)).copied().unwrap_or_default();
        }
        mem
    }

    fn weight(&self, c: &Cursor<'a>) -> Weight {
        c.text
            .find("!prof !")
            .and_then(|n| {
                (Cursor {
                    text: &c.text[n + 7..],
                })
                .number()
                .ok()
            })
            .and_then(|id| self.meta.weights.get(&(id as u32)).copied())
            .unwrap_or(EVEN)
    }

    fn target(&mut self, c: &mut Cursor<'a>) -> Result<Edge> {
        c.expect("label")?;
        let name = c.local()?;
        Ok(Edge {
            to: self.label(name),
            args: Vec::new(),
        })
    }

    fn line(&mut self, text: &'a str) -> Result<()> {
        let mut c = Cursor { text };
        if text.starts_with('%') {
            let name = c.local()?;
            c.expect("=")?;
            return self.value(name, &mut c);
        }
        let b = self.block as usize;
        match c.word() {
            "store" if c.eat("<32 x i8> zeroinitializer,") => {
                c.expect("ptr")?;
                let p = self.operand(&mut c, Ty::I64)?;
                let zero = self.f.vconst(Ty::V2I64, 0, 0);
                let mem = self.mem(&mut c);
                for offset in [0, 16] {
                    let mut inst = Inst::new(Op::Store, Ty::V2I64, &[p, zero], offset);
                    inst.mem = mem;
                    self.add(inst);
                }
            }
            "store" => {
                let (ty, v) = self.typed(&mut c)?;
                c.expect(",")?;
                c.expect("ptr")?;
                let p = self.operand(&mut c, Ty::I64)?;
                let mut inst = Inst::new(Op::Store, ty, &[p, v], 0);
                inst.mem = self.mem(&mut c);
                self.add(inst);
            }
            "br" => {
                if c.eat("i1") {
                    let v = self.operand(&mut c, Ty::I1)?;
                    c.expect(",")?;
                    let yes = self.target(&mut c)?;
                    c.expect(",")?;
                    let no = self.target(&mut c)?;
                    let weight = self.weight(&c);
                    self.f.blocks[b].term = Term::If(v, yes, no, weight);
                } else {
                    let to = self.target(&mut c)?;
                    self.f.blocks[b].term = Term::Jump(to);
                }
            }
            "switch" => {
                let (ty, v) = self.typed(&mut c)?;
                c.expect(",")?;
                let default = self.target(&mut c)?;
                c.expect("[")?;
                let mut cases = Vec::new();
                while !c.eat("]") {
                    c.ty()?;
                    let n = c.number()? as u64 & ty.mask();
                    c.expect(",")?;
                    cases.push((n, self.target(&mut c)?));
                }
                self.f.blocks[b].term = Term::Switch(v, default, cases);
            }
            "ret" => {
                let ty = c.ty()?;
                let v = if ty == Ty::Void {
                    NONE
                } else {
                    self.operand(&mut c, ty)?
                };
                // The value of a `musttail call` leaves with it.
                let last = self.f.blocks[b].insts.last().copied();
                if let Some(last) = last
                    && last == v
                    && self.f.at(v).op == Op::Call
                    && self.f.at(v).args[0] == 1
                {
                    self.f.blocks[b].insts.pop();
                    self.f.blocks[b].term = Term::Tail(self.f.at(v).imm as u32);
                } else {
                    self.f.blocks[b].term = Term::Ret(v);
                }
            }
            "unreachable" => {}
            "call" => {
                let inst = self.call(&mut c, false)?;
                self.add(inst);
            }
            other => return Err(format!("instruction {other}")),
        }
        Ok(())
    }

    fn call(&mut self, c: &mut Cursor<'a>, tail: bool) -> Result<Inst> {
        c.eat("fastcc");
        let ret = c.ty()?;
        c.skip();
        let (callee, cold) = if let Some(rest) = c.text.strip_prefix('@') {
            c.text = rest;
            let name = c.name();
            if let Some(intrinsic) = name.strip_prefix("llvm.") {
                return self.intrinsic(c, intrinsic, ret);
            }
            let sym = self.sym(name)?;
            (Callee::Sym(sym), self.cold[sym as usize].cold)
        } else {
            (Callee::Value(self.operand(c, Ty::I64)?), false)
        };
        c.expect("(")?;
        let mut args = Vec::new();
        while !c.eat(")") {
            args.push(self.typed(c)?.1);
            c.eat(",");
        }
        self.f.calls.push(CallInfo { callee, args, cold });
        let mut inst = Inst::new(Op::Call, ret, &[], self.f.calls.len() as i64 - 1);
        // Read by `ret` above; calls keep their operands in `calls`.
        inst.args[0] = u32::from(tail);
        Ok(inst)
    }

    fn intrinsic(&mut self, c: &mut Cursor<'a>, name: &str, ret: Ty) -> Result<Inst> {
        c.expect("(")?;
        let mut args = Vec::new();
        while !c.eat(")") {
            args.push(self.typed(c)?.1);
            c.eat(",");
        }
        let kind = name.split('.').next().unwrap_or("");
        let op = match kind {
            "bswap" => Op::Bswap,
            "umin" => Op::Umin,
            "umax" => Op::Umax,
            "smin" => Op::Smin,
            "smax" => Op::Smax,
            "fma" => Op::Fma,
            // Nothing here reorders arithmetic: the same value.
            "arithmetic" if name.starts_with("arithmetic.fence") => Op::Bitcast,
            "fabs" => Op::Fabs,
            "ctlz" => Op::Clz,
            "cttz" => Op::Ctz,
            "fptosi" => Op::FptosiSat,
            "fshl" if args[0] == args[1] => {
                return Ok(Inst::new(Op::Rotl, ret, &[args[0], args[2]], 0));
            }
            "fshr" if ret == Ty::I64 => Op::Fshr,
            "vector" if name.contains("reduce.and") => Op::AllOf,
            "vector" if name.contains("reduce.or") => Op::AnyOf,
            _ => return Err(format!("intrinsic {name}")),
        };
        let count = Inst::new(op, ret, &[], 0).arg_count();
        Ok(Inst::new(op, ret, &args[..count], 0))
    }

    fn value(&mut self, name: &'a str, c: &mut Cursor<'a>) -> Result<()> {
        let word = c.word();
        let binary = match word {
            "add" => Some(Op::Add),
            "sub" => Some(Op::Sub),
            "mul" => Some(Op::Mul),
            "udiv" => Some(Op::Udiv),
            "sdiv" => Some(Op::Sdiv),
            "and" => Some(Op::And),
            "or" => Some(Op::Or),
            "xor" => Some(Op::Xor),
            "shl" => Some(Op::Shl),
            "lshr" => Some(Op::Lshr),
            "ashr" => Some(Op::Ashr),
            "fadd" => Some(Op::Fadd),
            "fsub" => Some(Op::Fsub),
            "fmul" => Some(Op::Fmul),
            "fdiv" => Some(Op::Fdiv),
            _ => None,
        };
        if let Some(op) = binary {
            while c.eat("nuw") || c.eat("nsw") || c.eat("exact") || c.eat("disjoint") {}
            let (ty, a) = self.typed(c)?;
            c.expect(",")?;
            let b = self.operand(c, ty)?;
            self.define(name, Inst::new(op, ty, &[a, b], 0));
            return Ok(());
        }
        let inst = match word {
            "alloca" => {
                let count = if c.eat("[") {
                    let n = c.number()? as u32;
                    c.expect("x")?;
                    n
                } else {
                    1
                };
                let ty = c.ty()?;
                self.f.slots.push(ty.bytes().max(1) * count);
                Inst::new(Op::SlotAddr, Ty::I64, &[], self.f.slots.len() as i64 - 1)
            }
            "load" => {
                let ty = c.ty()?;
                c.expect(",")?;
                c.expect("ptr")?;
                let p = self.operand(c, Ty::I64)?;
                let mut inst = Inst::new(Op::Load, ty, &[p], 0);
                inst.mem = self.mem(c);
                inst
            }
            "getelementptr" => {
                c.eat("inbounds");
                // The element the last index scales by; a leading array index is zero.
                let scale = if c.eat("[") {
                    c.number()?;
                    c.expect("x")?;
                    let ty = c.ty()?;
                    c.expect("]")?;
                    (ty.bytes(), true)
                } else {
                    (c.ty()?.bytes(), false)
                };
                c.expect(",")?;
                c.expect("ptr")?;
                let base = self.operand(c, Ty::I64)?;
                if scale.1 {
                    c.expect(",")?;
                    c.ty()?;
                    if c.number()? != 0 {
                        return Err("array index".into());
                    }
                }
                c.expect(",")?;
                let (ty, index) = self.typed(c)?;
                let index = if ty == Ty::I64 {
                    index
                } else {
                    self.add(Inst::new(Op::Sext, Ty::I64, &[index], 0))
                };
                let index = if scale.0 == 1 {
                    index
                } else {
                    let shift = self.f.iconst(Ty::I64, scale.0.trailing_zeros().into());
                    self.add(Inst::new(Op::Shl, Ty::I64, &[index, shift], 0))
                };
                Inst::new(Op::Add, Ty::I64, &[base, index], 0)
            }
            "icmp" => {
                let cc = match c.word() {
                    "eq" => Cc::Eq,
                    "ne" => Cc::Ne,
                    "ult" => Cc::Ult,
                    "ule" => Cc::Ule,
                    "ugt" => Cc::Ugt,
                    "uge" => Cc::Uge,
                    "slt" => Cc::Slt,
                    "sle" => Cc::Sle,
                    "sgt" => Cc::Sgt,
                    "sge" => Cc::Sge,
                    other => return Err(format!("icmp {other}")),
                };
                let (ty, a) = self.typed(c)?;
                c.expect(",")?;
                let b = self.operand(c, ty)?;
                let ret = if ty.is_vector() { ty } else { Ty::I1 };
                Inst::new(Op::Icmp(cc), ret, &[a, b], 0)
            }
            "fcmp" => {
                let word = c.word();
                let bits = match &word[1..] {
                    "eq" => Fcc::EQ,
                    "gt" => Fcc::GT,
                    "ge" => Fcc::GT | Fcc::EQ,
                    "lt" => Fcc::LT,
                    "le" => Fcc::LT | Fcc::EQ,
                    "ne" => Fcc::LT | Fcc::GT,
                    "rd" => Fcc::LT | Fcc::GT | Fcc::EQ,
                    "no" => 0,
                    other => return Err(format!("fcmp {other}")),
                };
                let bits = bits | if word.starts_with('u') { Fcc::UN } else { 0 };
                let (ty, a) = self.typed(c)?;
                c.expect(",")?;
                let b = self.operand(c, ty)?;
                let ret = match ty {
                    Ty::V2F32 => Ty::V2I32,
                    Ty::V2F64 => Ty::V2I64,
                    _ => Ty::I1,
                };
                Inst::new(Op::Fcmp(Fcc(bits)), ret, &[a, b], 0)
            }
            "select" => {
                let (_, cond) = self.typed(c)?;
                c.expect(",")?;
                let (ty, a) = self.typed(c)?;
                c.expect(",")?;
                let (_, b) = self.typed(c)?;
                Inst::new(Op::Select, ty, &[cond, a, b], 0)
            }
            "zext" | "sext" | "trunc" | "bitcast" | "inttoptr" | "ptrtoint" | "fpext"
            | "fptrunc" | "sitofp" => {
                let (from, a) = self.typed(c)?;
                c.expect("to")?;
                let ty = c.ty()?;
                let op = match word {
                    "zext" => Op::Zext,
                    "sext" => Op::Sext,
                    "trunc" => Op::Trunc,
                    "fpext" => Op::Fpext,
                    "fptrunc" => Op::Fptrunc,
                    "sitofp" => Op::Sitofp,
                    _ => Op::Bitcast,
                };
                if from.bits() != ty.bits() && op == Op::Bitcast {
                    return Err("bitcast width".into());
                }
                Inst::new(op, ty, &[a], 0)
            }
            "fneg" => {
                let (ty, a) = self.typed(c)?;
                Inst::new(Op::Fneg, ty, &[a], 0)
            }
            "phi" => {
                let ty = c.ty()?;
                let b = self.block;
                let position = self.f.blocks[b as usize].params.len() as u32;
                let inst = Inst::new(Op::Param, ty, &[], i64::from(position));
                self.define(name, inst);
                let v = self.f.blocks[b as usize].insts.pop().ok_or("phi")?;
                self.f.blocks[b as usize].params.push(v);
                loop {
                    c.expect("[")?;
                    let value = self.operand(c, ty)?;
                    c.expect(",")?;
                    let from = c.local()?;
                    let from = self.label(from);
                    c.expect("]")?;
                    self.incoming.push((b, position, from, value));
                    if !c.eat(",") {
                        break;
                    }
                }
                return Ok(());
            }
            "insertelement" => {
                let (ty, a) = self.typed(c)?;
                c.expect(",")?;
                let (_, v) = self.typed(c)?;
                c.expect(",")?;
                c.ty()?;
                Inst::new(Op::SetLane, ty, &[a, v], c.number()?)
            }
            "extractelement" => {
                let (ty, a) = self.typed(c)?;
                c.expect(",")?;
                c.ty()?;
                Inst::new(Op::Lane, ty.lane(), &[a], c.number()?)
            }
            "shufflevector" => {
                let (ty, a) = self.typed(c)?;
                c.expect(",")?;
                let (_, b) = self.typed(c)?;
                c.expect(",")?;
                c.expect("<2 x i32>")?;
                let mut lanes = [0; 2];
                if !c.eat("zeroinitializer") {
                    c.expect("<")?;
                    for lane in &mut lanes {
                        c.ty()?;
                        *lane = c.number()?;
                        c.eat(",");
                    }
                }
                let from = |lane: i64| if lane < 2 { a } else { b };
                let imm = (lanes[0] & 1) | (lanes[1] & 1) << 1;
                Inst::new(Op::Shuffle, ty, &[from(lanes[0]), from(lanes[1])], imm)
            }
            "extractvalue" => {
                c.ty()?;
                let pair = self.operand(c, Ty::Pair)?;
                c.expect(",")?;
                let part = c.number()?;
                let ty = if part == 0 { Ty::I64 } else { Ty::I32 };
                Inst::new(Op::Part, ty, &[pair], part)
            }
            "insertvalue" => {
                c.ty()?;
                let pair = self.operand(c, Ty::Pair)?;
                c.expect(",")?;
                let (_, v) = self.typed(c)?;
                c.expect(",")?;
                let part = c.number()?;
                let other = self.f.undef(if part == 0 { Ty::I32 } else { Ty::I64 });
                let old = *self.f.at(pair);
                let args = match (part, old.op == Op::MkPair) {
                    (0, true) => [v, old.args[1]],
                    (0, false) => [v, other],
                    (_, true) => [old.args[0], v],
                    (_, false) => [other, v],
                };
                Inst::new(Op::MkPair, Ty::Pair, &args, 0)
            }
            "call" => self.call(c, false)?,
            "tail" => {
                c.expect("call")?;
                self.call(c, true)?
            }
            "musttail" => {
                c.expect("call")?;
                self.call(c, true)?
            }
            other => return Err(format!("instruction {other}")),
        };
        self.define(name, inst);
        Ok(())
    }

    fn finish(mut self) -> Result<Func> {
        if let Some((name, _)) = self
            .labels
            .iter()
            .find(|&(_, &b)| !self.defined[b as usize])
        {
            return Err(format!("undefined label {name}"));
        }
        self.incoming
            .sort_by_key(|&(to, position, ..)| (to, position));
        for &(to, _, from, value) in &self.incoming {
            let mut term =
                std::mem::replace(&mut self.f.blocks[from as usize].term, Term::Unreachable);
            // Two edges between the same blocks appear twice, with the same value.
            for edge in term.edges_mut() {
                if edge.to == to {
                    edge.args.push(value);
                }
            }
            self.f.blocks[from as usize].term = term;
        }
        for block in 0..self.f.blocks.len() {
            let term = self.f.blocks[block].term.clone();
            for edge in term.edges() {
                let want = self.f.blocks[edge.to as usize].params.len();
                if edge.args.len() < want {
                    return Err("a phi misses a source".into());
                }
            }
        }
        // A source that names a block twice pushed each value twice: keep one of each.
        for block in 0..self.f.blocks.len() {
            let wants: Vec<usize> = self.f.blocks[block]
                .term
                .edges()
                .iter()
                .map(|e| self.f.blocks[e.to as usize].params.len())
                .collect();
            for (edge, want) in self.f.blocks[block].term.edges_mut().into_iter().zip(wants) {
                if edge.args.len() > want && want > 0 {
                    let step = edge.args.len() / want;
                    edge.args = edge.args.iter().copied().step_by(step).collect();
                }
            }
        }
        Ok(self.f)
    }
}
