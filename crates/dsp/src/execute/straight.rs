// Threaded code for straight runs (`Instruction::straight`). Each decoded instruction
// carries a handler specialized for the kinds of its main operation and extension, so
// a run calls one function per slot that reads only the operands its kinds have and
// checks only the address registers they use. The handlers execute the interpreter's
// own code for the instruction, so the two cannot differ in what a slot does.

use super::{AddressStep, Extension, Instruction, MainOp, NoBus, ParallelInput};
use crate::Core;

/// Checks whether a straight slot would stop a prefix before it (an IFX access) and
/// otherwise executes it, apart from its PC update and loop-end handling.
pub(super) type Handler = fn(&mut Core, &Instruction) -> bool;

/// Runs a loop of the one straight slot for up to the given number of repeats that
/// are not its last, as many as precede a stop, and returns how many ran. Each
/// leaves the loop counter one less.
pub(super) type Repeat = fn(&mut Core, &Instruction, u32) -> u32;

const fn main_kind(main: &MainOp) -> u8 {
    match main {
        MainOp::Unassigned(_) => 0,
        MainOp::Halt => 1,
        MainOp::AddressIndex(..) => 2,
        MainOp::LoopRegister(..) => 3,
        MainOp::LoopImmediate(..) => 4,
        MainOp::If(_) => 5,
        MainOp::Call(_) => 6,
        MainOp::Return(..) => 7,
        MainOp::JumpRegister { .. } => 8,
        MainOp::Indirect { .. } => 9,
        MainOp::LoadInstruction { .. } => 10,
        MainOp::LoadSignedImmediate(..) => 11,
        MainOp::ArithmeticImmediate { .. } => 12,
        MainOp::LogicImmediate(..) => 13,
        MainOp::TestImmediate(..) => 14,
        MainOp::Nop => 15,
        MainOp::Jump(_) => 16,
        MainOp::MultiplyAccumulateAx(..) => 17,
        MainOp::MultiplyAx { .. } => 18,
        MainOp::MultiplyX { .. } => 19,
        MainOp::MultiplyC { .. } => 20,
        MainOp::Address(..) => 21,
        MainOp::MoveRegister(..) => 22,
        MainOp::LoadImmediate(_) => 23,
        MainOp::LoadAbsolute(_) => 24,
        MainOp::StoreAbsolute(_) => 25,
        MainOp::StoreImmediate(_) => 26,
        MainOp::LoadShort(..) => 27,
        MainOp::StoreShort(..) => 28,
        MainOp::Logic { .. } => 29,
        MainOp::ShiftRegister { .. } => 30,
        MainOp::Shift { .. } => 31,
        MainOp::Add { .. } => 32,
        MainOp::Move(..) => 33,
        MainOp::AddLow(..) => 34,
        MainOp::AdjustAccumulator { .. } => 35,
        MainOp::Negate(_) => 36,
        MainOp::NegateProduct(_) => 37,
        MainOp::Clear(_) => 38,
        MainOp::Compare => 39,
        MainOp::Square => 40,
        MainOp::ClearProduct => 41,
        MainOp::TestProduct => 42,
        MainOp::TestHigh(_) => 43,
        MainOp::Status { .. } => 44,
        MainOp::TestAccumulator { .. } => 45,
        MainOp::CompareHigh(..) => 46,
        MainOp::AddAxProduct(..) => 47,
        MainOp::AddCrossProduct(..) => 48,
        MainOp::AddAccumulatorProduct(..) => 49,
        MainOp::RoundAdd(..) => 50,
        MainOp::Round(..) => 51,
    }
}

const fn extension_kind(extension: &Extension) -> u8 {
    match extension {
        Extension::None => 0,
        Extension::Address(..) => 1,
        Extension::Move(_) => 2,
        Extension::Store { .. } => 3,
        Extension::Load { .. } => 4,
        Extension::LoadAccumulator { .. } => 5,
        Extension::LoadStore { .. } => 6,
        Extension::Pair { .. } => 7,
        Extension::PairAx { .. } => 8,
    }
}

const EXTENSION_KINDS: usize = 9;

// Loads and stores through an address register are common enough to have a handler
// for each direction and step, at these kinds after the variants.
const INDIRECT: u8 = 52;

const fn indirect_kind(store: bool, step: Option<AddressStep>) -> u8 {
    INDIRECT
        + 4 * store as u8
        + match step {
            None => 0,
            Some(AddressStep::Decrement) => 1,
            Some(AddressStep::Increment) => 2,
            Some(AddressStep::Indexed) => 3,
        }
}

// The kind of handler for a main operation.
const fn handler_kind(main: &MainOp) -> u8 {
    match *main {
        MainOp::Indirect { store, step, .. } => indirect_kind(store, step),
        _ => main_kind(main),
    }
}

#[inline(always)]
fn ifx(address: u16) -> bool {
    address >= 0xff00
}

impl Core {
    // `dry_may_stop` for a straight instruction, testing only what its operands use.
    #[inline(always)]
    fn straight_stops(&self, main: MainOp, extension: Extension) -> bool {
        let ar = &self.regs.ar;
        let main = match main {
            MainOp::Indirect { address, .. } => ifx(ar[usize::from(address & 3)]),
            MainOp::LoadShort(..) | MainOp::StoreShort(..) => self.regs.config == 0xff,
            _ => false,
        };
        let extension = match extension {
            Extension::Store { address, .. }
            | Extension::Load { address, .. }
            | Extension::LoadAccumulator { address, .. } => ifx(ar[usize::from(address & 3)]),
            Extension::LoadStore { .. } => ifx(ar[0]) | ifx(ar[3]),
            Extension::Pair { address, .. } => ifx(ar[usize::from(address & 3)]) | ifx(ar[3]),
            Extension::PairAx { address, .. } => ifx(ar[usize::from(address)]) | ifx(ar[3]),
            Extension::None | Extension::Address(..) | Extension::Move(_) => false,
        };
        main | extension
    }
}

// The operands travel as separate values so that the compiler keeps them in registers
// and knows the kinds the guard in `run` tested when it reaches the interpreter's matches.
#[inline(always)]
fn execute(
    core: &mut Core,
    main: MainOp,
    operand: u16,
    extension: Extension,
    parallel_input: ParallelInput,
) -> bool {
    if core.straight_stops(main, extension) {
        return true;
    }
    let special = core.execute_parts(0, main, operand, extension, parallel_input, &mut NoBus);
    debug_assert!(special.is_none());
    false
}

// The operation of a handler's kinds, checked against the instruction. Indirect loads
// and stores come back with their direction and step as constants.
#[inline(always)]
fn operation<const MAIN: u8, const EXTENSION: u8>(
    instruction: &Instruction,
) -> Option<(MainOp, Extension)> {
    let (main, extension) = (instruction.main, instruction.extension);
    let variant = if MAIN >= INDIRECT { 9 } else { MAIN };
    if main_kind(&main) != variant || extension_kind(&extension) != EXTENSION {
        return None;
    }
    if MAIN >= INDIRECT
        && let MainOp::Indirect {
            address,
            register,
            store,
            step,
        } = main
    {
        if indirect_kind(store, step) != MAIN {
            return None;
        }
        let kind = MAIN - INDIRECT;
        let main = MainOp::Indirect {
            address,
            register,
            store: kind >= 4,
            step: match kind % 4 {
                0 => None,
                1 => Some(AddressStep::Decrement),
                2 => Some(AddressStep::Increment),
                _ => Some(AddressStep::Indexed),
            },
        };
        return Some((main, extension));
    }
    Some((main, extension))
}

fn run<const MAIN: u8, const EXTENSION: u8>(core: &mut Core, instruction: &Instruction) -> bool {
    let Some((main, extension)) = operation::<MAIN, EXTENSION>(instruction) else {
        return mismatch(core, instruction);
    };
    debug_assert_eq!(
        core.straight_stops(main, extension),
        core.dry_may_stop(instruction.dry_flags)
    );
    execute(
        core,
        main,
        instruction.operand,
        extension,
        instruction.parallel_input,
    )
}

fn repeat<const MAIN: u8, const EXTENSION: u8>(
    core: &mut Core,
    instruction: &Instruction,
    repeats: u32,
) -> u32 {
    let Some((main, extension)) = operation::<MAIN, EXTENSION>(instruction) else {
        return repeat_mismatch(core, instruction, repeats);
    };
    let mut ran = 0;
    while ran < repeats {
        if execute(
            core,
            main,
            instruction.operand,
            extension,
            instruction.parallel_input,
        ) {
            break;
        }
        let counter = &mut core.regs.stacks[3];
        counter.replace(counter.top().wrapping_sub(1));
        ran += 1;
    }
    ran
}

#[cold]
#[inline(never)]
fn repeat_mismatch(core: &mut Core, instruction: &Instruction, repeats: u32) -> u32 {
    debug_assert!(false, "a straight handler of other kinds");
    let mut ran = 0;
    while ran < repeats && !mismatch(core, instruction) {
        let counter = &mut core.regs.stacks[3];
        counter.replace(counter.top().wrapping_sub(1));
        ran += 1;
    }
    ran
}

#[cold]
#[inline(never)]
fn mismatch(core: &mut Core, instruction: &Instruction) -> bool {
    debug_assert!(false, "a straight handler of other kinds");
    execute(
        core,
        instruction.main,
        instruction.operand,
        instruction.extension,
        instruction.parallel_input,
    )
}

// For instructions that are not straight. Runs end before them, so these are never called.
pub(super) fn never(_: &mut Core, _: &Instruction) -> bool {
    debug_assert!(false, "a handler for an instruction that is not straight");
    true
}

pub(super) fn never_repeat(_: &mut Core, _: &Instruction, _: u32) -> u32 {
    debug_assert!(false, "a handler for an instruction that is not straight");
    0
}

// Main operations with every extension (those of groups 3 to 15, and those that some
// other group encodes too), with none (groups 0 to 2 only), or never straight.
macro_rules! full {
    ($main:literal) => {
        [
            Some((run::<$main, 0>, repeat::<$main, 0>)),
            Some((run::<$main, 1>, repeat::<$main, 1>)),
            Some((run::<$main, 2>, repeat::<$main, 2>)),
            Some((run::<$main, 3>, repeat::<$main, 3>)),
            Some((run::<$main, 4>, repeat::<$main, 4>)),
            Some((run::<$main, 5>, repeat::<$main, 5>)),
            Some((run::<$main, 6>, repeat::<$main, 6>)),
            Some((run::<$main, 7>, repeat::<$main, 7>)),
            Some((run::<$main, 8>, repeat::<$main, 8>)),
        ]
    };
}

macro_rules! bare {
    ($main:literal) => {
        [
            Some((run::<$main, 0>, repeat::<$main, 0>)),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        ]
    };
}

const NEVER: [Option<(Handler, Repeat)>; EXTENSION_KINDS] = [None; EXTENSION_KINDS];

static HANDLERS: [[Option<(Handler, Repeat)>; EXTENSION_KINDS]; 60] = [
    NEVER,     // Unassigned
    NEVER,     // Halt
    bare!(2),  // AddressIndex
    NEVER,     // LoopRegister
    NEVER,     // LoopImmediate
    NEVER,     // If
    NEVER,     // Call
    NEVER,     // Return
    NEVER,     // JumpRegister
    NEVER,     // Indirect, by direction and step below
    bare!(10), // LoadInstruction
    bare!(11), // LoadSignedImmediate
    bare!(12), // ArithmeticImmediate
    bare!(13), // LogicImmediate
    bare!(14), // TestImmediate
    full!(15), // Nop
    NEVER,     // Jump
    full!(17), // MultiplyAccumulateAx
    full!(18), // MultiplyAx
    full!(19), // MultiplyX
    full!(20), // MultiplyC
    bare!(21), // Address
    bare!(22), // MoveRegister
    bare!(23), // LoadImmediate
    bare!(24), // LoadAbsolute
    bare!(25), // StoreAbsolute
    NEVER,     // StoreImmediate
    bare!(27), // LoadShort
    bare!(28), // StoreShort
    full!(29), // Logic
    full!(30), // ShiftRegister
    full!(31), // Shift
    full!(32), // Add
    full!(33), // Move
    full!(34), // AddLow
    full!(35), // AdjustAccumulator
    full!(36), // Negate
    full!(37), // NegateProduct
    full!(38), // Clear
    full!(39), // Compare
    full!(40), // Square
    full!(41), // ClearProduct
    full!(42), // TestProduct
    full!(43), // TestHigh
    full!(44), // Status
    full!(45), // TestAccumulator
    full!(46), // CompareHigh
    full!(47), // AddAxProduct
    full!(48), // AddCrossProduct
    full!(49), // AddAccumulatorProduct
    full!(50), // RoundAdd
    full!(51), // Round
    bare!(52), // Indirect loads
    bare!(53),
    bare!(54),
    bare!(55),
    bare!(56), // Indirect stores
    bare!(57),
    bare!(58),
    bare!(59),
];

/// The handlers for a straight instruction.
pub(super) fn handler(instruction: &Instruction) -> Option<(Handler, Repeat)> {
    if !instruction.straight() {
        return None;
    }
    let main = usize::from(handler_kind(&instruction.main));
    let extension = usize::from(extension_kind(&instruction.extension));
    let handler = HANDLERS[main][extension];
    debug_assert!(
        handler.is_some(),
        "a straight instruction of kinds without a handler"
    );
    handler
}
