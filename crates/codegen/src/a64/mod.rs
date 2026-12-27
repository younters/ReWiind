//! The aarch64 back end.

mod alloc;
#[cfg(any(test, feature = "check"))]
mod check;
mod emit;
mod inst;
mod isel;
mod keep;
mod pair;
mod pin;
mod share;
mod spare;
mod stats;
#[cfg(test)]
mod tests;

use crate::ir::Func;
pub use emit::{Reloc, RelocKind, Target, jump_through, thunk};
pub use inst::{Given, Keep, Result as Returns};
pub use stats::Counts;

/// A place in a function's code that holds how far away another is.
#[derive(Clone, Copy, Debug)]
pub struct Cross {
    pub at: u32,
    pub to: u32,
    pub field: Field,
}

/// How an instruction or a table entry holds a distance.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Field {
    /// 26 bits, in words.
    Jump,
    /// 19 bits from bit 5, in words.
    Near,
    /// A word, in bytes, from the start of its table.
    Entry,
}

impl Field {
    /// Adds to the distance `word` holds.
    pub fn move_by(self, word: &mut [u8], bytes: i64) -> Result<(), String> {
        let old = u32::from_le_bytes(word.try_into().map_err(|_| "no word")?);
        if self == Field::Near && old & 0x7e00_0000 == 0x3600_0000 {
            return Err("a test of a bit this far away".into());
        }
        let (low, bits) = match self {
            Field::Jump => (0, 26),
            Field::Near => (5, 19),
            Field::Entry => {
                let new = i64::from(old as i32) + bytes;
                let new = i32::try_from(new).map_err(|_| "a table this far away")?;
                word.copy_from_slice(&new.to_le_bytes());
                return Ok(());
            }
        };
        let unused = 32 - bits;
        let distance = i64::from((old >> low << unused) as i32 >> unused) + bytes / 4;
        if distance < -(1 << (bits - 1)) || distance >= 1 << (bits - 1) {
            return Err("rare code this far away".into());
        }
        let mask = ((1u32 << bits) - 1) << low;
        let new = old & !mask | (distance as u32) << low & mask;
        word.copy_from_slice(&new.to_le_bytes());
        Ok(())
    }
}

/// A function's code and the places in it that name symbols.
pub struct Code {
    pub bytes: Vec<u8>,
    /// Where what rarely runs begins, and the data. `module` may put it somewhere else.
    pub hot: u32,
    /// The places on one side of `hot` that name one on the other.
    pub cross: Vec<Cross>,
    pub relocs: Vec<Reloc>,
    pub counts: Counts,
}

/// How calls and the function itself treat registers.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Abi {
    /// The platform's C convention.
    #[default]
    C,
    /// Restores every register it uses. For rare functions of this object.
    Preserve,
}

/// Compiles one placed function. `frequencies` are its blocks' (from `place`). One that restores
/// what it uses need only do so for `held`, what its callers have in use.
pub fn compile(
    f: &Func,
    frequencies: &[f32],
    abi: Abi,
    callee_abi: &dyn Fn(u32) -> Abi,
    held: Keep,
) -> Result<Code, String> {
    let mut machine = isel::select(f, frequencies, abi, callee_abi)?;
    if abi == Abi::Preserve {
        machine.free.union_from(held.others());
    }
    emit::emit(machine, abi)
}
