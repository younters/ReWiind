//! Branch hints for a linked WebAssembly module (spec 05 section 8.1).
//!
//! V8 lays out code in module order and treats both arms of a branch as equally likely, so panic
//! calls and slow paths sit between hot instructions and force registers to the stack around
//! them. The standard `metadata.code.branch_hint` section says which arms are rare. Neither LLVM
//! nor `wasm-ld` writes it, so this pass derives it from the finished module.
//!
//! A position is cold when every path from it reaches `unreachable`, a call that never returns,
//! or a `nop`. LLVM emits no `nop`; our generator puts one at the start of each rare path. A `nop`
//! right before a `br_if` says that this one branch is rarely taken.

use std::collections::HashSet;

type Result<T> = std::result::Result<T, &'static str>;

const SECTION: &str = "metadata.code.branch_hint";

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn byte(&mut self) -> Result<u8> {
        let byte = *self.bytes.get(self.at).ok_or("module ends early")?;
        self.at += 1;
        Ok(byte)
    }

    fn skip(&mut self, count: usize) -> Result<()> {
        self.take(count).map(drop)
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        let end = self.at.checked_add(count).ok_or("length overflow")?;
        let bytes = self.bytes.get(self.at..end).ok_or("module ends early")?;
        self.at = end;
        Ok(bytes)
    }

    /// An integer of up to 64 bits. Signed ones are only ever skipped.
    fn leb(&mut self) -> Result<u64> {
        let mut value = 0;
        for shift in (0..70).step_by(7) {
            let byte = self.byte()?;
            value |= u64::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                return Ok(value);
            }
        }
        Err("integer is too long")
    }

    fn length(&mut self) -> Result<usize> {
        usize::try_from(self.leb()?).map_err(|_| "length overflow")
    }

    fn memory_argument(&mut self) -> Result<()> {
        if self.leb()? & 0x40 != 0 {
            self.leb()?;
        }
        self.leb().map(drop)
    }
}

enum Step {
    Block,
    Loop,
    If,
    Else,
    End,
    Branch(u32),
    BranchIf(u32),
    Call(u32),
    /// Control leaves for an unknown place.
    Leave,
    Cold,
}

/// The control instructions of one body, each with its offset in that body.
fn steps(body: &[u8], out: &mut Vec<(u32, Step)>) -> Result<()> {
    out.clear();
    let mut code = Reader { bytes: body, at: 0 };
    for _ in 0..code.leb()? {
        code.leb()?;
        code.leb()?;
    }
    while code.at < body.len() {
        let at = code.at as u32;
        let step = match code.byte()? {
            0x00 | 0x01 => Step::Cold,
            opcode @ 0x02..=0x04 => {
                code.leb()?;
                match opcode {
                    0x02 => Step::Block,
                    0x03 => Step::Loop,
                    _ => Step::If,
                }
            }
            0x05 => Step::Else,
            0x0b => Step::End,
            0x0c => Step::Branch(code.leb()? as u32),
            0x0d => Step::BranchIf(code.leb()? as u32),
            0x0e => {
                for _ in 0..=code.leb()? {
                    code.leb()?;
                }
                Step::Leave
            }
            0x0f => Step::Leave,
            0x10 => Step::Call(code.leb()? as u32),
            opcode @ (0x11..=0x13) => {
                code.leb()?;
                if opcode != 0x12 {
                    code.leb()?;
                }
                if opcode == 0x11 {
                    continue;
                }
                Step::Leave
            }
            opcode => {
                match opcode {
                    0x1a | 0x1b | 0x45..=0xc4 | 0xd1 => {}
                    0x1c => {
                        for _ in 0..code.leb()? {
                            code.leb()?;
                        }
                    }
                    0x20..=0x26 | 0x3f | 0x40 | 0x41 | 0x42 | 0xd0 | 0xd2 => {
                        code.leb()?;
                    }
                    0x28..=0x3e => code.memory_argument()?,
                    0x43 => code.skip(4)?,
                    0x44 => code.skip(8)?,
                    0xfc => match code.leb()? {
                        0..=7 => {}
                        8 | 10 | 12 | 14 => {
                            code.leb()?;
                            code.leb()?;
                        }
                        9 | 11 | 13 | 15..=17 => {
                            code.leb()?;
                        }
                        _ => return Err("unknown bulk instruction"),
                    },
                    0xfd => match code.leb()? {
                        0..=11 | 92 | 93 => code.memory_argument()?,
                        12 | 13 => code.skip(16)?,
                        21..=34 => code.skip(1)?,
                        84..=91 => {
                            code.memory_argument()?;
                            code.skip(1)?;
                        }
                        _ => {}
                    },
                    _ => return Err("unknown instruction"),
                }
                continue;
            }
        };
        out.push((at, step));
    }
    Ok(())
}

struct Label {
    /// Whether a branch to this label lands on a cold position.
    target: bool,
    /// Whether the position after the construct is cold.
    after: bool,
    otherwise: Option<bool>,
}

/// Whether a `nop` right before the `br_if` at `index` marks it.
fn rare_branch(steps: &[(u32, Step)], index: usize) -> bool {
    matches!(steps[index].1, Step::BranchIf(_))
        && index > 0
        && matches!(steps[index - 1], (at, Step::Cold) if at + 1 == steps[index].0)
}

/// Walks one body backwards. Returns whether its entry is cold, with its hints in `out`.
fn hints(steps: &[(u32, Step)], cold_calls: &HashSet<u32>, out: &mut Vec<(u32, bool)>) -> bool {
    out.clear();
    let mut labels: Vec<Label> = Vec::new();
    // Where each `end` belongs to a loop, its label is the loop's start, which comes later here.
    let mut loops = HashSet::new();
    let mut open = Vec::new();
    for (index, (_, step)) in steps.iter().enumerate() {
        match step {
            Step::Block | Step::If => open.push(false),
            Step::Loop => open.push(true),
            Step::End if open.pop() == Some(true) => {
                loops.insert(index);
            }
            _ => {}
        }
    }
    let mut cold = false;
    let target = |labels: &[Label], depth: u32| {
        labels
            .len()
            .checked_sub(depth as usize + 1)
            .is_some_and(|at| labels[at].target)
    };
    for (index, (at, step)) in steps.iter().enumerate().rev() {
        match *step {
            Step::End => labels.push(Label {
                target: cold && !loops.contains(&index),
                after: cold,
                otherwise: None,
            }),
            Step::Else => {
                if let Some(label) = labels.last_mut() {
                    label.otherwise = Some(cold);
                    cold = label.after;
                }
            }
            Step::Block | Step::Loop => {
                labels.pop();
            }
            Step::If => {
                if let Some(label) = labels.pop() {
                    let otherwise = label.otherwise.unwrap_or(label.after);
                    if cold != otherwise {
                        out.push((*at, otherwise));
                    }
                    cold &= otherwise;
                }
            }
            Step::Branch(depth) => cold = target(&labels, depth),
            Step::BranchIf(depth) => {
                let taken = target(&labels, depth);
                let rare = rare_branch(steps, index);
                if taken != cold || rare {
                    out.push((*at, cold && !rare));
                }
                cold &= taken;
            }
            Step::Call(function) => cold |= cold_calls.contains(&function),
            Step::Leave => cold = false,
            Step::Cold => cold |= !(index + 1 < steps.len() && rare_branch(steps, index + 1)),
        }
    }
    out.reverse();
    cold
}

fn write_leb(out: &mut Vec<u8>, mut value: usize) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// Returns `module` with a branch hint section in front of its code.
pub fn add(module: &[u8]) -> Result<Vec<u8>> {
    let mut file = Reader {
        bytes: module,
        at: 0,
    };
    if file.take(8)? != b"\0asm\x01\0\0\0" {
        return Err("not a WebAssembly module");
    }
    let mut imported = 0;
    let (code_at, code) = loop {
        let at = file.at;
        let id = file.byte()?;
        let length = file.length()?;
        let payload = file.take(length)?;
        match id {
            2 => imported = imported_functions(payload)?,
            10 => break (at, payload),
            _ => {}
        }
    };
    let mut code = Reader { bytes: code, at: 0 };
    let mut bodies = Vec::new();
    for _ in 0..code.leb()? {
        let length = code.length()?;
        bodies.push(code.take(length)?);
    }
    let mut steps_of = Vec::new();
    let mut found = Vec::new();
    // Functions that never return. Small ones call each other, so repeat until none is added.
    let mut cold_calls = HashSet::new();
    let mut small = Vec::new();
    for (index, body) in bodies.iter().enumerate() {
        if body.len() <= 512 {
            let mut list = Vec::new();
            steps(body, &mut list)?;
            small.push((imported + index as u32, list));
        }
    }
    loop {
        let before = cold_calls.len();
        small.retain(|(function, list)| {
            let cold = hints(list, &cold_calls, &mut found);
            if cold {
                cold_calls.insert(*function);
            }
            !cold
        });
        if cold_calls.len() == before {
            break;
        }
    }
    let (mut functions, mut payload) = (0, Vec::new());
    for (index, body) in bodies.iter().enumerate() {
        steps(body, &mut steps_of)?;
        hints(&steps_of, &cold_calls, &mut found);
        if found.is_empty() {
            continue;
        }
        functions += 1;
        write_leb(&mut payload, imported as usize + index);
        write_leb(&mut payload, found.len());
        for &(at, likely) in &found {
            write_leb(&mut payload, at as usize);
            payload.extend([1, u8::from(likely)]);
        }
    }
    let mut section = Vec::new();
    write_leb(&mut section, SECTION.len());
    section.extend(SECTION.as_bytes());
    write_leb(&mut section, functions);
    let mut out = Vec::with_capacity(module.len() + section.len() + payload.len() + 8);
    out.extend(&module[..code_at]);
    out.push(0);
    write_leb(&mut out, section.len() + payload.len());
    out.extend(section);
    out.extend(payload);
    out.extend(&module[code_at..]);
    Ok(out)
}

fn imported_functions(payload: &[u8]) -> Result<u32> {
    let mut imports = Reader {
        bytes: payload,
        at: 0,
    };
    let mut functions = 0;
    for _ in 0..imports.leb()? {
        for _ in 0..2 {
            let length = imports.length()?;
            imports.skip(length)?;
        }
        let limits = match imports.byte()? {
            0 => {
                functions += 1;
                imports.leb()?;
                false
            }
            1 => {
                imports.byte()?;
                true
            }
            2 => true,
            3 => {
                imports.skip(2)?;
                false
            }
            _ => return Err("unknown import"),
        };
        if limits {
            let flags = imports.leb()?;
            imports.leb()?;
            if flags & 1 != 0 {
                imports.leb()?;
            }
        }
    }
    Ok(functions)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A module with one imported function and the given bodies, each without locals.
    fn module(bodies: &[&[u8]]) -> Vec<u8> {
        let mut out = b"\0asm\x01\0\0\0".to_vec();
        out.extend([1, 4, 1, 0x60, 0, 0]);
        out.extend([2, 7, 1, 1, b'm', 1, b'f', 0, 0]);
        out.extend([3, bodies.len() as u8 + 1, bodies.len() as u8]);
        out.extend(bodies.iter().map(|_| 0));
        let length: usize = bodies.iter().map(|body| body.len() + 2).sum();
        out.extend([10, length as u8 + 1, bodies.len() as u8]);
        for body in bodies {
            out.extend([body.len() as u8 + 1, 0]);
            out.extend(*body);
        }
        out
    }

    /// The hints of each body as (function, offset, likely).
    fn found(bodies: &[&[u8]]) -> Vec<(u64, u64, u8)> {
        let source = module(bodies);
        let hinted = add(&source).unwrap();
        let code = source.len() - bodies.iter().map(|body| body.len() + 2).sum::<usize>() - 3;
        assert_eq!(hinted[..code], source[..code]);
        assert_eq!(
            hinted[hinted.len() - (source.len() - code)..],
            source[code..]
        );
        let mut at = Reader {
            bytes: &hinted,
            at: code,
        };
        assert_eq!(at.byte(), Ok(0));
        let length = at.length().unwrap();
        assert_eq!(at.at + length, hinted.len() - (source.len() - code));
        let name = at.length().unwrap();
        assert_eq!(at.take(name), Ok(SECTION.as_bytes()));
        let mut out = Vec::new();
        for _ in 0..at.leb().unwrap() {
            let function = at.leb().unwrap();
            for _ in 0..at.leb().unwrap() {
                let offset = at.leb().unwrap();
                assert_eq!(at.leb(), Ok(1));
                out.push((function, offset, at.byte().unwrap()));
            }
        }
        out
    }

    #[test]
    fn a_branch_to_a_panic_is_unlikely() {
        // block; local.get 0; br_if 0; return; end; unreachable; end
        let body = [0x02, 0x40, 0x20, 0, 0x0d, 0, 0x0f, 0x0b, 0x00, 0x0b];
        assert_eq!(found(&[&body]), [(1, 5, 0)]);
        // The same panic inside a function that never returns.
        let panics = [0x10, 0, 0x00, 0x0b];
        let body = [0x02, 0x40, 0x20, 0, 0x0d, 0, 0x0f, 0x0b, 0x10, 1, 0x0b];
        assert_eq!(found(&[&panics, &body]), [(2, 5, 0)]);
    }

    #[test]
    fn a_marked_arm_is_cold() {
        // local.get 0; if; nop; call 0; end; end
        let body = [0x20, 0, 0x04, 0x40, 0x01, 0x10, 0, 0x0b, 0x0b];
        assert_eq!(found(&[&body]), [(1, 3, 0)]);
        // local.get 0; if; call 0; else; nop; call 0; end; end
        let body = [
            0x20, 0, 0x04, 0x40, 0x10, 0, 0x05, 0x01, 0x10, 0, 0x0b, 0x0b,
        ];
        assert_eq!(found(&[&body]), [(1, 3, 1)]);
    }

    #[test]
    fn a_marked_branch_is_rare() {
        // block; local.get 0; nop; br_if 0; call 0; end; end
        let body = [0x02, 0x40, 0x20, 0, 0x01, 0x0d, 0, 0x10, 0, 0x0b, 0x0b];
        assert_eq!(found(&[&body]), [(1, 6, 0)]);
    }

    #[test]
    fn loops_and_constants_are_not_cold() {
        // loop; i32.const 1; br_if 0; end; end
        let body = [0x03, 0x40, 0x41, 1, 0x0d, 0, 0x0b, 0x0b];
        assert_eq!(found(&[&body]), []);
    }

    #[test]
    fn malformed_modules_are_refused() {
        assert!(add(b"\0asm").is_err());
        assert!(add(&module(&[&[0xff, 0x0b]])).is_err());
    }
}
