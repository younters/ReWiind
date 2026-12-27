//! The few facts pipeline creation reads from a SPIR-V module: named specialization constants,
//! the vertex inputs an entry point uses, and whether it needs sample-rate shading. Port of the
//! kept half of `zig/vulkan/reflect.zig` (no automatic layouts: each pipeline kind has a fixed
//! layout).

use crate::{Error, Result};

mod op {
    pub const NAME: u16 = 5;
    pub const ENTRY_POINT: u16 = 15;
    pub const CAPABILITY: u16 = 17;
    pub const TYPE_BOOL: u16 = 20;
    pub const TYPE_INT: u16 = 21;
    pub const TYPE_FLOAT: u16 = 22;
    pub const SPEC_CONSTANT_TRUE: u16 = 48;
    pub const SPEC_CONSTANT_FALSE: u16 = 49;
    pub const SPEC_CONSTANT: u16 = 50;
    pub const VARIABLE: u16 = 59;
    pub const DECORATE: u16 = 71;
}

const MAGIC: u32 = 0x0723_0203;
const VERSION_1_3: u32 = 0x0001_0300;
const DECORATION_SPEC_ID: u32 = 1;
const DECORATION_LOCATION: u32 = 30;
const EXECUTION_MODEL_VERTEX: u32 = 0;
const STORAGE_INPUT: u32 = 1;
const CAPABILITY_SAMPLE_RATE_SHADING: u32 = 35;

#[derive(Clone, Copy)]
struct Instruction<'a> {
    opcode: u16,
    args: &'a [u32],
}

fn instructions(words: &[u32]) -> impl Iterator<Item = Instruction<'_>> {
    let mut remaining = words.get(5..).unwrap_or(&[]);
    std::iter::from_fn(move || {
        let header = *remaining.first()?;
        let len = (header >> 16) as usize;
        let args = &remaining[1..len];
        remaining = &remaining[len..];
        Some(Instruction {
            opcode: header as u16,
            args,
        })
    })
}

/// Decodes little-endian bytes into words and checks the header and instruction lengths.
pub fn words(bytes: &[u8]) -> Result<Vec<u32>> {
    if !bytes.len().is_multiple_of(4) {
        return Err(Error::Invalid("SPIR-V length is not a multiple of four"));
    }
    let words: Vec<u32> = bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect();
    check(&words)?;
    Ok(words)
}

/// Checks the header and that instruction lengths tile the module.
pub fn check(words: &[u32]) -> Result<()> {
    if words.len() < 5 || words[0] != MAGIC || words[1] > VERSION_1_3 {
        return Err(Error::Invalid("SPIR-V header"));
    }
    let mut index = 5;
    while index < words.len() {
        let count = (words[index] >> 16) as usize;
        if count == 0 || count > words.len() - index {
            return Err(Error::Invalid("SPIR-V instruction length"));
        }
        index += count;
    }
    Ok(())
}

fn declaration<'a>(
    words: &'a [u32],
    id: u32,
    result_index: usize,
    opcodes: &[u16],
) -> Option<Instruction<'a>> {
    instructions(words)
        .find(|i| opcodes.contains(&i.opcode) && i.args.get(result_index) == Some(&id))
}

fn decoration(words: &[u32], id: u32, kind: u32) -> Option<u32> {
    instructions(words)
        .find(|i| {
            i.opcode == op::DECORATE && i.args.len() >= 3 && i.args[0] == id && i.args[1] == kind
        })
        .map(|i| i.args[2])
}

/// Whether `words` holds the NUL-terminated `name` (SPIR-V literal string packing).
fn matches_string(words: &[u32], name: &str) -> bool {
    if name.len() >= words.len() * 4 {
        return false;
    }
    let bytes = name.as_bytes();
    (0..=bytes.len()).all(|index| {
        let byte = (words[index / 4] >> ((index % 4) * 8)) as u8;
        byte == bytes.get(index).copied().unwrap_or(0)
    })
}

pub fn uses_sample_rate_shading(words: &[u32]) -> bool {
    instructions(words)
        .take_while(|i| i.opcode == op::CAPABILITY)
        .any(|i| i.args == [CAPABILITY_SAMPLE_RATE_SHADING])
}

/// The interface ids of the vertex entry point `entry`.
pub fn vertex_interfaces<'a>(words: &'a [u32], entry: &str) -> Result<&'a [u32]> {
    instructions(words)
        .find(|i| {
            i.opcode == op::ENTRY_POINT
                && i.args.len() >= 3
                && i.args[0] == EXECUTION_MODEL_VERTEX
                && matches_string(&i.args[2..], entry)
        })
        .and_then(|i| i.args.get(3 + entry.len() / 4..))
        .ok_or(Error::Invalid("vertex entry point not in module"))
}

/// Whether the entry point with `interfaces` reads an input at `location`.
pub fn has_vertex_input(words: &[u32], interfaces: &[u32], location: u32) -> bool {
    instructions(words).any(|i| {
        i.opcode == op::DECORATE
            && i.args.len() == 3
            && i.args[1] == DECORATION_LOCATION
            && i.args[2] == location
            && interfaces.contains(&i.args[0])
            && declaration(words, i.args[0], 1, &[op::VARIABLE])
                .is_some_and(|v| v.args.len() >= 3 && v.args[2] == STORAGE_INPUT)
    })
}

/// A named 32-bit specialization constant: its `SpecId` and the bits of `value` in its type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Constant {
    pub id: u32,
    pub bits: u32,
}

pub fn constant(words: &[u32], name: &str, value: f64) -> Result<Constant> {
    if !value.is_finite() {
        return Err(Error::Invalid("specialization constant value"));
    }
    for named in instructions(words) {
        if named.opcode != op::NAME
            || named.args.len() < 2
            || !matches_string(&named.args[1..], name)
        {
            continue;
        }
        let target = named.args[0];
        let Some(id) = decoration(words, target, DECORATION_SPEC_ID) else {
            continue;
        };
        let Some(spec) = declaration(
            words,
            target,
            1,
            &[
                op::SPEC_CONSTANT_TRUE,
                op::SPEC_CONSTANT_FALSE,
                op::SPEC_CONSTANT,
            ],
        ) else {
            continue;
        };
        let ty = declaration(
            words,
            spec.args[0],
            0,
            &[op::TYPE_BOOL, op::TYPE_INT, op::TYPE_FLOAT],
        )
        .ok_or(Error::Invalid("specialization constant type"))?;
        let invalid = Error::Invalid("specialization constant value");
        let bits = match ty.opcode {
            op::TYPE_BOOL if value == 0.0 || value == 1.0 => u32::from(value == 1.0),
            op::TYPE_FLOAT
                if ty.args.len() == 2 && ty.args[1] == 32 && value.abs() <= f64::from(f32::MAX) =>
            {
                (value as f32).to_bits()
            }
            op::TYPE_INT if ty.args.len() == 3 && ty.args[1] == 32 && value.trunc() == value => {
                if ty.args[2] != 0 {
                    if value < f64::from(i32::MIN) || value > f64::from(i32::MAX) {
                        return Err(invalid);
                    }
                    (value as i32) as u32
                } else {
                    if value < 0.0 || value > f64::from(u32::MAX) {
                        return Err(invalid);
                    }
                    value as u32
                }
            }
            _ => return Err(invalid),
        };
        return Ok(Constant { id, bits });
    }
    Err(Error::Invalid("unknown specialization constant"))
}
