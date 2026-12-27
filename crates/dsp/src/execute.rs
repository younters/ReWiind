use crate::*;
use straight::{Handler, Repeat};

mod straight;

// The main part of a parallel instruction can only overlap an extension on
// the accumulator targeted by an extension load.
const fn main_accumulator_write(word: u16) -> u8 {
    let d = ((word >> 8) & 1) as u8;
    let r = ((word >> 11) & 1) as u8;
    const MID: u8 = 2;
    const FULL: u8 = 4;
    match word >> 12 {
        3 if matches!(word & 0xfc80, 0x3480 | 0x3880 | 0x3c80) => d | FULL,
        3 => d | MID,
        4..=7 => d | FULL,
        8 if matches!(word & 0x0f00, 0x0100 | 0x0900) => r | FULL,
        9 | 10 if word & 0x0700 == 0x0100 => r | FULL,
        9..=13 if word & 0x0600 != 0 => d | FULL,
        15 if !matches!(word & 0x0f00, 0x0200 | 0x0300 | 0x0600 | 0x0700) => d | FULL,
        _ => 0,
    }
}

const INSTRUCTION_WORDS: usize = 4096;
const DRY_ADDRESS_REGISTERS: u8 = 0x0f;
const DRY_SHORT_ADDRESS: u8 = 0x10;
const DRY_STOP: u8 = 0x20;
const DRY_POLL_BRANCH: u8 = 0x40;

// Cache only the operands execution uses. Binary register indices use bools
// so selecting one of two registers needs no bounds check.
#[derive(Clone, Copy)]
struct Instruction {
    operand: u16,
    main: MainOp,
    length: u8,
    extension: Extension,
    parallel_input: ParallelInput,
    dry_flags: u8,
    // In decoded IRAM, the address after the straight run (`straight`) that starts
    // here: that of the first instruction on the way that is not straight. Equal to
    // the instruction's own address when it is not straight itself.
    run_end: u16,
    // Executes the instruction inside a straight run.
    run: Handler,
    // Repeats the instruction as a loop of one slot.
    repeat: Repeat,
}

#[derive(Clone, Copy)]
enum MainOp {
    Unassigned(u16),
    Halt,
    AddressIndex(u8, u8, bool),
    LoopRegister(u8, bool),
    LoopImmediate(u8, bool),
    If(u8),
    Call(u8),
    Return(u8, bool),
    JumpRegister {
        condition: u8,
        source: u8,
        call: bool,
    },
    Indirect {
        address: u8,
        register: u8,
        store: bool,
        step: Option<AddressStep>,
    },
    LoadInstruction {
        address: u8,
        destination: u8,
        step: Option<AddressStep>,
    },
    LoadSignedImmediate(u8, i8),
    ArithmeticImmediate {
        destination: u8,
        compare: bool,
        short: Option<i8>,
    },
    LogicImmediate(u8, Logic),
    TestImmediate(u8, bool),
    Nop,
    Jump(u8),
    MultiplyAccumulateAx(bool, bool),
    MultiplyAx {
        source: bool,
        destination: bool,
        operation: u8,
    },
    MultiplyX {
        s: bool,
        t: bool,
        destination: bool,
        operation: u8,
    },
    MultiplyC {
        s: bool,
        t: bool,
        destination: bool,
        operation: u8,
    },
    Address(u8, AddressStep),
    MoveRegister(u8, u8),
    LoadImmediate(u8),
    LoadAbsolute(u8),
    StoreAbsolute(u8),
    StoreImmediate(u16),
    LoadShort(u8, u8),
    StoreShort(u8, u8),
    Logic {
        op: Logic,
        destination: u8,
        source: u8,
    },
    ShiftRegister {
        destination: u8,
        source: u8,
        logical: bool,
    },
    Shift {
        destination: u8,
        amount: i8,
        logical: bool,
    },
    Add {
        destination: u8,
        source: AccumulatorSource,
        subtract: bool,
    },
    Move(u8, AccumulatorSource),
    AddLow(u8, u8),
    AdjustAccumulator {
        destination: u8,
        middle: bool,
        subtract: bool,
    },
    Negate(u8),
    NegateProduct(u8),
    Clear(u8),
    Compare,
    Square,
    ClearProduct,
    TestProduct,
    TestHigh(u8),
    Status {
        bit: u8,
        set: bool,
    },
    TestAccumulator {
        destination: u8,
        absolute: bool,
    },
    CompareHigh(u8, u8),
    AddAxProduct(bool, bool),
    AddCrossProduct(bool, bool, bool),
    AddAccumulatorProduct(bool, bool, bool),
    RoundAdd(u8, u8),
    Round(u8, AccumulatorSource),
}

impl MainOp {
    fn decode(word: u16, group: u8) -> Self {
        let d = word & 0x0100 != 0;
        let t = word & 0x0800 != 0;
        let s = group & 1 != 0;
        let operation = ((word >> 9) & 3) as u8;
        if word & 0x0700 != 0x0100 {
            match group {
                9 if operation == 2 => return Self::MultiplyAccumulateAx(t, d),
                9 => {
                    return Self::MultiplyAx {
                        source: t,
                        destination: d,
                        operation,
                    };
                }
                10 | 11 => {
                    return Self::MultiplyX {
                        s,
                        t,
                        destination: d,
                        operation,
                    };
                }
                12 | 13 => {
                    return Self::MultiplyC {
                        s,
                        t,
                        destination: d,
                        operation,
                    };
                }
                _ => {}
            }
        }
        match word {
            0 => Self::Nop,
            0x0290..=0x029f => Self::Jump((word & 15) as u8),
            0x1000..=0x11ff => Self::LoopImmediate(word as u8, word < 0x1100),
            0x000c..=0x000f => Self::AddressIndex(word as u8 & 3, word as u8 & 3, true),
            0x0010..=0x001f => Self::AddressIndex(word as u8 & 3, (word >> 2) as u8 & 3, false),
            0x0021 => Self::Halt,
            0x0040..=0x007f => Self::LoopRegister(word as u8 & 31, word < 0x0060),
            0x0270..=0x027f => Self::If(word as u8 & 15),
            0x02b0..=0x02bf => Self::Call(word as u8 & 15),
            0x02d0..=0x02df | 0x02f0..=0x02ff => Self::Return(word as u8 & 15, word >= 0x02f0),
            0x02ca | 0x02cb => Self::ShiftRegister {
                destination: 0,
                source: 31,
                logical: word == 0x02ca,
            },
            0x0200 | 0x0300 | 0x0280 | 0x0380 | 0x0400..=0x07ff => Self::ArithmeticImmediate {
                destination: u8::from(d),
                compare: matches!(word, 0x0280 | 0x0380 | 0x0600..=0x07ff),
                short: (word >= 0x0400).then_some(word as i8),
            },
            0x0210..=0x021f | 0x0310..=0x031f => Self::LoadInstruction {
                address: word as u8 & 3,
                destination: 30 + u8::from(d),
                step: AddressStep::decode((word >> 2) as u8 & 3),
            },
            0x0220 | 0x0320 => Self::LogicImmediate(u8::from(d), Logic::Xor),
            0x0240 | 0x0340 => Self::LogicImmediate(u8::from(d), Logic::And),
            0x0260 | 0x0360 => Self::LogicImmediate(u8::from(d), Logic::Or),
            0x02a0 | 0x03a0 | 0x02c0 | 0x03c0 => {
                Self::TestImmediate(u8::from(d), word & 0x0040 != 0)
            }
            0x0800..=0x0fff => Self::LoadSignedImmediate(24 + ((word >> 8) & 7) as u8, word as i8),
            0x1200..=0x13ff => Self::Status {
                bit: 6 + (word as u8 & 7),
                set: d,
            },
            0x1400..=0x15ff => {
                let operation = (word >> 6) & 3;
                let immediate = (word & 0x3f) as i8;
                Self::Shift {
                    destination: u8::from(d),
                    amount: if operation & 1 == 0 || immediate == 0 {
                        immediate
                    } else {
                        immediate - 64
                    },
                    logical: operation < 2,
                }
            }
            0x1700..=0x17ff => Self::JumpRegister {
                condition: word as u8 & 15,
                source: (word >> 5) as u8 & 7,
                call: word & 0x10 != 0,
            },
            0x1800..=0x1bff => {
                let step = match (word >> 8 & 1 != 0, word & 0x80 != 0) {
                    (false, false) => None,
                    (false, true) => Some(AddressStep::Decrement),
                    (true, false) => Some(AddressStep::Increment),
                    (true, true) => Some(AddressStep::Indexed),
                };
                Self::Indirect {
                    address: (word >> 5) as u8 & 3,
                    register: word as u8 & 31,
                    store: word & 0x0200 != 0,
                    step,
                }
            }
            0x0004..=0x0007 => Self::Address(word as u8 & 3, AddressStep::Decrement),
            0x0008..=0x000b => Self::Address(word as u8 & 3, AddressStep::Increment),
            0x0080..=0x009f => Self::LoadImmediate(word as u8 & 31),
            0x00c0..=0x00df => Self::LoadAbsolute(word as u8 & 31),
            0x00e0..=0x00ff => Self::StoreAbsolute(word as u8 & 31),
            0x1600..=0x16ff => Self::StoreImmediate(0xff00 | (word & 0xff)),
            0x1c00..=0x1fff => Self::MoveRegister(word as u8 & 31, (word >> 5) as u8 & 31),
            0x2000..=0x27ff => Self::LoadShort(24 + ((word >> 8) & 7) as u8, word as u8),
            0x2800..=0x29ff => Self::StoreShort(16 + ((word >> 8) & 1) as u8, word as u8),
            0x2c00..=0x2fff => Self::StoreShort(28 + ((word >> 8) & 3) as u8, word as u8),
            0x3000..=0xffff => Self::decode_extended(word, group),
            _ => Self::Unassigned(word),
        }
    }
}

#[derive(Clone, Copy)]
enum AddressStep {
    Decrement,
    Increment,
    Indexed,
}

impl AddressStep {
    fn decode(mode: u8) -> Option<Self> {
        match mode {
            1 => Some(Self::Decrement),
            2 => Some(Self::Increment),
            3 => Some(Self::Indexed),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
enum AuxiliaryHalf {
    Low(bool),
    High(bool),
}

impl AuxiliaryHalf {
    fn decode(bits: u8) -> Self {
        let index = bits & 1 != 0;
        if bits & 2 == 0 {
            Self::Low(index)
        } else {
            Self::High(index)
        }
    }

    #[inline(always)]
    fn read(self, regs: &Registers) -> u16 {
        match self {
            Self::Low(index) => regs.ax_l[usize::from(index)],
            Self::High(index) => regs.ax_h[usize::from(index)],
        }
    }

    #[inline(always)]
    fn write(self, regs: &mut Registers, value: u16) {
        match self {
            Self::Low(index) => regs.ax_l[usize::from(index)] = value,
            Self::High(index) => regs.ax_h[usize::from(index)] = value,
        }
    }
}

#[derive(Clone, Copy)]
enum AccumulatorHalf {
    Low(bool),
    Middle(bool),
}

impl AccumulatorHalf {
    fn decode(bits: u8) -> Self {
        let index = bits & 1 != 0;
        if bits & 2 == 0 {
            Self::Low(index)
        } else {
            Self::Middle(index)
        }
    }

    #[inline(always)]
    fn read(self, regs: &Registers) -> u16 {
        match self {
            Self::Low(index) => regs.ac[usize::from(index)] as u16,
            Self::Middle(index) => saturating_middle(regs.ac[usize::from(index)], regs.sr),
        }
    }
}

#[derive(Clone, Copy)]
enum ParallelInput {
    None,
    Accumulator(AccumulatorHalf),
    SaturationMode,
}

#[derive(Clone, Copy)]
enum Extension {
    None,
    Address(u8, AddressStep),
    Move(AuxiliaryHalf),
    Store {
        address: u8,
        indexed: bool,
    },
    Load {
        address: u8,
        target: AuxiliaryHalf,
        indexed: bool,
    },
    LoadAccumulator {
        address: u8,
        target: AccumulatorHalf,
        indexed: bool,
        // Bit 0 selects the main operation's accumulator. The rest select its write mask.
        main_write: u8,
    },
    LoadStore {
        first: bool,
        target: AuxiliaryHalf,
        index0: bool,
        index3: bool,
    },
    Pair {
        address: u8,
        first_high: bool,
        second_high: bool,
        indexed: bool,
        index3: bool,
    },
    PairAx {
        address: bool,
        target: bool,
        indexed: bool,
        index3: bool,
    },
}

impl Extension {
    fn decode(bits: u8, word: u16) -> (Self, ParallelInput) {
        use ParallelInput::{Accumulator, SaturationMode};
        let address = bits & 3;
        let indexed = bits & 4 != 0;
        let extension = match bits {
            0..=3 => Self::None,
            4..=7 => Self::Address(address, AddressStep::Decrement),
            8..=11 => Self::Address(address, AddressStep::Increment),
            12..=15 => Self::Address(address, AddressStep::Indexed),
            0x10..=0x1f => {
                return (
                    Self::Move(AuxiliaryHalf::decode(bits >> 2)),
                    Accumulator(AccumulatorHalf::decode(address)),
                );
            }
            0x20..=0x3f => {
                return (
                    Self::Store { address, indexed },
                    Accumulator(AccumulatorHalf::decode(bits >> 3)),
                );
            }
            0x40..=0x5f => Self::Load {
                address,
                target: AuxiliaryHalf::decode(bits >> 3),
                indexed,
            },
            0x60..=0x7f => {
                let target = AccumulatorHalf::decode(bits >> 3);
                let input = match target {
                    AccumulatorHalf::Low(_) => ParallelInput::None,
                    AccumulatorHalf::Middle(_) => SaturationMode,
                };
                return (
                    Self::LoadAccumulator {
                        address,
                        target,
                        indexed,
                        main_write: main_accumulator_write(word),
                    },
                    input,
                );
            }
            0x80..=0xbf => {
                return (
                    Self::LoadStore {
                        first: bits & 2 != 0,
                        target: AuxiliaryHalf::decode(bits >> 4),
                        index0: bits & 4 != 0,
                        index3: bits & 8 != 0,
                    },
                    Accumulator(AccumulatorHalf::Middle(bits & 1 != 0)),
                );
            }
            _ if address == 3 => Self::PairAx {
                address: bits & 0x20 != 0,
                target: bits & 0x10 != 0,
                indexed,
                index3: bits & 8 != 0,
            },
            _ => Self::Pair {
                address,
                first_high: bits & 0x20 != 0,
                second_high: bits & 0x10 != 0,
                indexed,
                index3: bits & 8 != 0,
            },
        };
        (extension, ParallelInput::None)
    }
}

#[derive(Clone, Copy)]
enum AccumulatorSource {
    RegisterMiddle(AuxiliaryHalf),
    Auxiliary(bool),
    Accumulator(bool),
    Product,
}

impl AccumulatorSource {
    fn decode(word: u16, destination: u8) -> Self {
        match (word >> 8) & 15 {
            0..=7 => Self::RegisterMiddle(AuxiliaryHalf::decode((word >> 9) as u8)),
            8..=11 => Self::Auxiliary(word & 0x0200 != 0),
            12 | 13 => Self::Accumulator(destination == 0),
            _ => Self::Product,
        }
    }
}

#[derive(Clone, Copy)]
enum Logic {
    Xor,
    And,
    Or,
    Not,
}

impl MainOp {
    fn decode_extended(word: u16, group: u8) -> Self {
        let d = ((word >> 8) & 1) as u8;
        let s = ((word >> 9) & 1) as u8;
        let r = ((word >> 11) & 1) as u8;
        let form = (word >> 8) & 15;
        match group {
            3 => Self::decode_logic(word, d, s),
            4 | 5 => Self::Add {
                destination: d,
                source: AccumulatorSource::decode(word, d),
                subtract: group == 5,
            },
            6 => Self::Move(d, AccumulatorSource::decode(word, d)),
            7 => match form {
                0..=3 => Self::AddLow(d, s),
                4..=11 => Self::AdjustAccumulator {
                    destination: d,
                    middle: form & 2 == 0,
                    subtract: form >= 8,
                },
                12 | 13 => Self::Negate(d),
                _ => Self::NegateProduct(d),
            },
            8 => match form {
                0 | 8 => Self::Nop,
                1 | 9 => Self::Clear(r),
                2 => Self::Compare,
                3 => Self::Square,
                4 => Self::ClearProduct,
                5 => Self::TestProduct,
                6 | 7 => Self::TestHigh(d),
                10 => Self::Status {
                    bit: 13,
                    set: false,
                },
                11 => Self::Status { bit: 13, set: true },
                12 => Self::Status {
                    bit: 15,
                    set: false,
                },
                13 => Self::Status { bit: 15, set: true },
                14 => Self::Status {
                    bit: 14,
                    set: false,
                },
                _ => Self::Status { bit: 14, set: true },
            },
            9 => Self::Shift {
                destination: r,
                amount: -16,
                logical: false,
            },
            10 | 11 => Self::TestAccumulator {
                destination: r,
                absolute: group == 10,
            },
            12 | 13 => Self::CompareHigh(r, group & 1),
            14 if r == 0 => Self::AddCrossProduct(s != 0, d != 0, word & 0x0400 != 0),
            14 => Self::AddAccumulatorProduct(s != 0, d != 0, word & 0x0400 != 0),
            _ => match form {
                0 | 1 => Self::Shift {
                    destination: d,
                    amount: 16,
                    logical: false,
                },
                2 | 3 | 6 | 7 => Self::AddAxProduct(d != 0, form >= 6),
                4 | 5 => Self::Shift {
                    destination: d,
                    amount: -16,
                    logical: true,
                },
                8..=11 => Self::RoundAdd(d, s),
                12 | 13 => Self::Round(d, AccumulatorSource::Accumulator(d != 0)),
                _ => Self::Round(d, AccumulatorSource::Product),
            },
        }
    }

    fn decode_logic(word: u16, destination: u8, s: u8) -> Self {
        let short = word & 0xfe80;
        let opcode = if matches!(short, 0x3080 | 0x3280 | 0x3c00 | 0x3c80 | 0x3e00 | 0x3e80) {
            short
        } else {
            word & 0xfc80
        };
        let source = if matches!(opcode, 0x3000 | 0x3400 | 0x3800 | 0x3480 | 0x3880) {
            26 + s
        } else {
            30 + (1 - destination)
        };
        let op = match opcode {
            0x3000 | 0x3080 => Logic::Xor,
            0x3400 | 0x3c00 => Logic::And,
            0x3800 | 0x3e00 => Logic::Or,
            0x3280 => Logic::Not,
            0x3480 | 0x3880 | 0x3c80 | 0x3e80 => {
                return Self::ShiftRegister {
                    destination,
                    source,
                    logical: matches!(opcode, 0x3480 | 0x3c80),
                };
            }
            _ => return Self::Nop,
        };
        Self::Logic {
            op,
            destination,
            source,
        }
    }
}

impl Extension {
    fn dry_address_registers(self) -> u8 {
        match self {
            Self::None | Self::Address(..) | Self::Move(_) => 0,
            Self::Store { address, .. }
            | Self::Load { address, .. }
            | Self::LoadAccumulator { address, .. } => 1 << address,
            Self::LoadStore { .. } => 0b1001,
            Self::Pair { address, .. } => 0b1000 | (1 << address),
            Self::PairAx { address, .. } => 0b1000 | (1 << u8::from(address)),
        }
    }
}

impl Instruction {
    fn decode(word: u16, following_word: impl FnOnce() -> u16) -> Self {
        let group = (word >> 12) as u8;
        let length = instruction_len(word) as u8;
        let extension = match group {
            0..=2 => 0,
            3 => (word & 0x7f) as u8,
            _ => word as u8,
        };
        let (extension, parallel_input) = Extension::decode(extension, word);
        let operand = if length == 2 { following_word() } else { 0 };
        let main = MainOp::decode(word, group);
        let dry_flags = match main {
            MainOp::LoadAbsolute(_) | MainOp::StoreAbsolute(_) if operand >= 0xff00 => DRY_STOP,
            MainOp::StoreImmediate(_) | MainOp::Halt => DRY_STOP,
            MainOp::LoadShort(..) | MainOp::StoreShort(..) => DRY_SHORT_ADDRESS,
            MainOp::Indirect { address, .. } => 1 << address,
            _ => 0,
        } | extension.dry_address_registers();
        Self {
            operand,
            main,
            length,
            extension,
            parallel_input,
            dry_flags,
            run_end: 0,
            run: straight::never,
            repeat: straight::never_repeat,
        }
    }

    // Whether a prefix may run the instruction inside a straight run: it can't stop a
    // prefix for good, leaves the PC at the next instruction, raises no event, and
    // touches neither the stacks (which hold the loop state) nor the exception state.
    // An IFX access through an address register or the short page is still possible,
    // so the run checks `dry_flags` before each instruction.
    fn straight(&self) -> bool {
        let stack = |register: u8| (12..=15).contains(&register);
        self.dry_flags & (DRY_STOP | DRY_POLL_BRANCH) == 0
            && match self.main {
                MainOp::Unassigned(_)
                | MainOp::Halt
                | MainOp::LoopRegister(..)
                | MainOp::LoopImmediate(..)
                | MainOp::If(_)
                | MainOp::Call(_)
                | MainOp::Return(..)
                | MainOp::JumpRegister { .. }
                | MainOp::Jump(_) => false,
                MainOp::MoveRegister(source, destination) => !stack(source) && !stack(destination),
                MainOp::LoadImmediate(register)
                | MainOp::LoadAbsolute(register)
                | MainOp::StoreAbsolute(register)
                | MainOp::LoadSignedImmediate(register, _)
                | MainOp::LoadShort(register, _)
                | MainOp::StoreShort(register, _)
                | MainOp::Indirect { register, .. }
                | MainOp::LoadInstruction {
                    destination: register,
                    ..
                } => !stack(register),
                _ => true,
            }
    }
}

// A bus for instructions in straight runs, which a dynamic check keeps away from IFX.
struct NoBus;

impl Bus for NoBus {
    fn read_register(&mut self, _: u16) -> u16 {
        debug_assert!(false, "a straight run accessed IFX");
        0
    }

    fn write_register(&mut self, _: u16, _: u16) {
        debug_assert!(false, "a straight run accessed IFX");
    }

    fn dma(&mut self, _: u16, _: &mut [u16], _: &mut [u16]) {
        debug_assert!(false, "a straight run accessed IFX");
    }
}

#[inline]
fn accumulator_overlap(accumulator_write: u8, destination: usize) -> i64 {
    const MASKS: [i64; 3] = [0, 0xffff << 16, MASK];
    if usize::from(accumulator_write & 1) == destination {
        MASKS[usize::from(accumulator_write >> 1)]
    } else {
        0
    }
}

// Keep the saved representation as a sequence of words. Rebuild the derived
// instructions on first use after a load, including for older save states.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct InstructionMemory {
    words: Vec<u16>,
    #[serde(skip)]
    decoded: Vec<Instruction>,
    #[serde(skip)]
    pub(super) polling: Vec<Option<crate::polling::PollAnalysis>>,
}

impl InstructionMemory {
    pub(super) fn new(words: Vec<u16>) -> Self {
        Self {
            words,
            decoded: Vec::new(),
            polling: Vec::new(),
        }
    }

    pub(super) fn words(&self) -> &[u16] {
        &self.words
    }

    pub(super) fn words_mut(&mut self) -> &mut [u16] {
        self.invalidate_cache();
        &mut self.words
    }

    fn invalidate_cache(&mut self) {
        self.decoded.clear();
        self.polling.clear();
    }

    #[cold]
    fn decode_at(&mut self, index: usize) -> Instruction {
        let words = &self.words[..self.words.len().min(INSTRUCTION_WORDS)];
        let word = |index| words.get(index).copied().unwrap_or(0);
        self.decoded.extend((0..INSTRUCTION_WORDS).map(|index| {
            let mut instruction = Instruction::decode(word(index), || word(index + 1));
            if matches!(instruction.main, MainOp::Jump(_))
                && usize::from(instruction.operand) <= index
                && crate::polling::has_poll_shape(instruction.operand, index as u16, |pc| {
                    Some(word(usize::from(pc)))
                })
            {
                instruction.dry_flags |= DRY_POLL_BRANCH;
            }
            instruction
        }));
        // Straight runs end where the first non-straight instruction on the way starts,
        // or past the end of IRAM.
        for address in (0..INSTRUCTION_WORDS).rev() {
            let instruction = self.decoded[address];
            let next = address + usize::from(instruction.length);
            let handler = straight::handler(&instruction);
            self.decoded[address].run = handler.map_or(straight::never, |(run, _)| run);
            self.decoded[address].repeat =
                handler.map_or(straight::never_repeat, |(_, repeat)| repeat);
            self.decoded[address].run_end = if handler.is_none() {
                address as u16
            } else if let Some(following) = self.decoded.get(next) {
                following.run_end
            } else {
                next as u16
            };
        }
        self.decoded[index]
    }
}

impl std::fmt::Debug for InstructionMemory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.words.fmt(f)
    }
}

impl PartialEq for InstructionMemory {
    fn eq(&self, other: &Self) -> bool {
        self.words == other.words
    }
}

impl Eq for InstructionMemory {}

impl Core {
    /// Runs IRAM slots without IFX accesses, halts or polling jumps. Stop at
    /// the first such slot, after an event, on reaching `entry`, or at a
    /// backward edge (a slot that leaves the PC at or before its own address)
    /// at which `edges` stops or that completes the limit. `edges` sees the
    /// state after the edge's slot; an edge it lets pass is the caller's to
    /// account for. The returned PC belongs to the
    /// last executed slot. The last result is true when the run stopped before
    /// such a slot (or one outside decoded IRAM), so that another call would
    /// execute nothing until the caller steps that slot.
    pub fn run_iram_prefix<B: Bus + ?Sized>(
        &mut self,
        bus: &mut B,
        limit: u32,
        entry: u16,
        edges: impl EdgeFilter,
    ) -> (u32, u16, Event, bool) {
        // No slot of a prefix reads the decoded instructions or changes IRAM, which
        // only DMA does. Holding them apart lets the loop read them as immutable.
        let decoded = std::mem::take(&mut self.imem.decoded);
        // Only an IFX access can raise an exception, and a prefix makes none. If none
        // is pending at the start, none can be taken during the prefix.
        let result = if self.pending == 0 && !self.reference_prefix {
            self.straight_prefix(&decoded, bus, limit, entry, edges)
        } else if self.pending == 0 {
            self.decoded_prefix::<false, _>(&decoded, bus, limit, entry, edges)
        } else {
            self.decoded_prefix::<true, _>(&decoded, bus, limit, entry, edges)
        };
        debug_assert!(self.imem.decoded.is_empty());
        self.imem.decoded = decoded;
        result
    }

    #[inline(always)]
    fn decoded_prefix<const EXCEPTIONS: bool, B: Bus + ?Sized>(
        &mut self,
        decoded: &[Instruction],
        bus: &mut B,
        limit: u32,
        entry: u16,
        mut edges: impl EdgeFilter,
    ) -> (u32, u16, Event, bool) {
        let mut completed = 0;
        let mut previous = self.pc;
        while completed < limit {
            let address = self.pc;
            let Some(&instruction) = decoded.get(usize::from(address)) else {
                return (completed, previous, Event::None, true);
            };
            if self.dry_may_stop(instruction.dry_flags) {
                return (completed, previous, Event::None, true);
            }
            let event = if EXCEPTIONS {
                match self.prepare_step() {
                    Some(event) => event,
                    None => self.execute_decoded(bus, address, instruction),
                }
            } else {
                // `prepare_step` without a pending exception.
                self.range_event = None;
                self.defer_exception = false;
                self.execute_decoded(bus, address, instruction)
            };
            completed += 1;
            previous = address;
            if event != Event::None
                || self.pc == entry
                || (self.pc <= address && (completed == limit || edges.stop(self)))
            {
                return (completed, previous, event, false);
            }
        }
        (completed, previous, Event::None, false)
    }

    /// Makes `run_iram_prefix` step every slot through the interpreter instead of
    /// running straight runs in one pass. Both give the same results; the interpreter
    /// is the reference that tests compare straight runs with.
    pub fn set_reference_prefix(&mut self, reference: bool) {
        self.reference_prefix = reference;
    }

    /// Decodes instruction memory now instead of at the first step.
    #[cfg(test)]
    pub(crate) fn decode_instruction_memory(&mut self) {
        if self.imem.decoded.is_empty() {
            self.imem.decode_at(0);
        }
    }

    // `decoded_prefix` without a pending exception, running each straight run in one
    // pass. Inside a run, no slot can raise an event, take an exception (none is
    // pending and a prefix makes no IFX access that could raise one), change the PC
    // other than to the next instruction, or change the loop stacks. So only the
    // dynamic IFX check is made per slot. A run is cut where the interpreter could
    // stop or leave the straight path: before the limit, after the slot whose next PC
    // is `entry`, and after the slot at the end of the innermost loop. The last slot
    // of each pass gets the interpreter's loop-end, entry and edge handling. When the
    // loop repeats from the start of the run, the run is cut at the same place again:
    // a repeat leaves the loop end, the entry and the instructions as they were. A loop
    // of a single straight slot repeats with only its count changing until the last
    // repeat, which gets the interpreter's handling again.
    #[inline(always)]
    fn straight_prefix<B: Bus + ?Sized>(
        &mut self,
        decoded: &[Instruction],
        bus: &mut B,
        limit: u32,
        entry: u16,
        mut edges: impl EdgeFilter,
    ) -> (u32, u16, Event, bool) {
        debug_assert_eq!(self.pending, 0);
        let mut completed = 0;
        let mut previous = self.pc;
        while completed < limit {
            let address = self.pc;
            let Some(instruction) = decoded.get(usize::from(address)) else {
                return (completed, previous, Event::None, true);
            };
            if instruction.run_end > address {
                let mut end = instruction.run_end;
                if entry > address && entry < end {
                    end = entry;
                }
                let loops = &self.regs.stacks[2];
                if loops.len != 0 {
                    let loop_end = loops.top();
                    if loop_end >= address && loop_end < end {
                        end = loop_end + 1;
                    }
                }
                loop {
                    let (ran, last, length, stopped) =
                        self.run_straight(decoded, end, limit - completed);
                    if ran == 0 {
                        return (completed, previous, Event::None, true);
                    }
                    // `prepare_step` without a pending exception, for each slot of the run.
                    // Straight slots leave both alone.
                    self.range_event = None;
                    self.defer_exception = false;
                    completed += ran;
                    previous = last;
                    if stopped {
                        return (completed, previous, Event::None, true);
                    }
                    self.finish_slot(last, length);
                    if let Some(register) = self.range_event {
                        return (completed, previous, stack_range(register), false);
                    }
                    if self.pc == entry
                        || (self.pc <= previous && (completed == limit || edges.stop(self)))
                    {
                        return (completed, previous, Event::None, false);
                    }
                    if self.pc != address || completed == limit {
                        break;
                    }
                    if last == address {
                        // A loop of this one slot: only its count changes until the last repeat.
                        let instruction = &decoded[usize::from(address)];
                        loop {
                            // Repeats before the last that the filter lets pass, as long as
                            // the limit is not reached at the end of one.
                            let repeats = u32::from(self.regs.stacks[3].top().wrapping_sub(1))
                                .min(limit - completed - 1);
                            let passable = edges.passable(self, repeats);
                            if passable != 0 {
                                let ran = (instruction.repeat)(self, instruction, passable);
                                completed += ran;
                                edges.passed(ran);
                                if ran < passable {
                                    return (completed, previous, Event::None, true);
                                }
                            }
                            if (instruction.run)(self, instruction) {
                                return (completed, previous, Event::None, true);
                            }
                            completed += 1;
                            let count = self.regs.stacks[3].top().wrapping_sub(1);
                            if count == 0 {
                                self.pc = address + u16::from(length);
                                self.finish_slot(address, length);
                                if let Some(register) = self.range_event {
                                    return (completed, previous, stack_range(register), false);
                                }
                                if self.pc == entry {
                                    return (completed, previous, Event::None, false);
                                }
                                break;
                            }
                            self.regs.stacks[3].replace(count);
                            if completed == limit || edges.stop(self) {
                                return (completed, previous, Event::None, false);
                            }
                        }
                        break;
                    }
                }
                continue;
            }
            if self.dry_may_stop(instruction.dry_flags) {
                return (completed, previous, Event::None, true);
            }
            // `prepare_step` without a pending exception.
            self.range_event = None;
            self.defer_exception = false;
            completed += 1;
            previous = address;
            let event = self.execute_decoded(bus, address, *instruction);
            if event != Event::None
                || self.pc == entry
                || (self.pc <= previous && (completed == limit || edges.stop(self)))
            {
                return (completed, previous, event, false);
            }
        }
        (completed, previous, Event::None, false)
    }

    // Runs straight slots from the PC until the next would start at or after `end` or
    // `budget` have run, or until the next would stop a prefix. Returns the slots run,
    // the address and length of the last, and whether a stop ended the run. The PC is
    // left after the last slot (before its loop-end handling) or at the slot that stops.
    #[inline(always)]
    fn run_straight(
        &mut self,
        decoded: &[Instruction],
        end: u16,
        budget: u32,
    ) -> (u32, u16, u8, bool) {
        let mut slot = self.pc;
        let mut last = slot;
        let mut length = 0;
        let mut ran = 0;
        loop {
            let instruction = &decoded[usize::from(slot)];
            if (instruction.run)(self, instruction) {
                self.pc = slot;
                return (ran, last, length, true);
            }
            ran += 1;
            last = slot;
            length = instruction.length;
            slot += u16::from(length);
            if slot >= end || ran == budget {
                self.pc = slot;
                return (ran, last, length, false);
            }
        }
    }

    /// Executes one instruction or takes a pending DSP exception.
    #[inline(always)]
    pub fn step<B: Bus + ?Sized>(&mut self, bus: &mut B) -> Event {
        if let Some(event) = self.prepare_step() {
            return event;
        }
        let address = self.pc;
        if let Some(instruction) = self.decoded_instruction(address) {
            self.execute_decoded(bus, address, instruction)
        } else {
            Event::Rom { address }
        }
    }

    /// Executes a speculative slot, calling `mark` first if the slot can stop
    /// a dry run. The second result indicates a possible IRAM polling jump.
    #[inline(always)]
    pub fn step_dry<B: Bus + ?Sized>(
        &mut self,
        bus: &mut B,
        mark: impl FnOnce(&Self, &mut B),
    ) -> (Event, bool) {
        let address = self.pc;
        let index = usize::from(address);
        let instruction = if let Some(&instruction) = self.imem.decoded.get(index) {
            instruction
        } else if index < INSTRUCTION_WORDS {
            self.imem.decode_at(index)
        } else {
            if (0x8000..=0x8fff).contains(&address) {
                mark(self, bus);
            }
            return (self.step(bus), false);
        };

        let flags = instruction.dry_flags;
        let is_poll_branch = flags & DRY_POLL_BRANCH != 0;
        if flags != 0 && self.dry_may_stop(flags) {
            mark(self, bus);
        }
        // Exceptions only touch core state. If one lands on the polling jump's
        // target, the caller still checks the edge just as it would after a jump.
        let event = if let Some(event) = self.prepare_step() {
            event
        } else {
            self.execute_decoded(bus, address, instruction)
        };
        (event, is_poll_branch)
    }

    #[inline(always)]
    fn dry_may_stop(&self, flags: u8) -> bool {
        // One test against every condition that currently stops a slot, instead of
        // a branch for each address register the slot uses.
        let ar = &self.regs.ar;
        let ifx_registers = u8::from(ar[0] >= 0xff00)
            | u8::from(ar[1] >= 0xff00) << 1
            | u8::from(ar[2] >= 0xff00) << 2
            | u8::from(ar[3] >= 0xff00) << 3;
        let short_ifx = if self.regs.config == 0xff {
            DRY_SHORT_ADDRESS
        } else {
            0
        };
        flags & (DRY_STOP | DRY_POLL_BRANCH | short_ifx | (ifx_registers & DRY_ADDRESS_REGISTERS))
            != 0
    }

    #[inline(always)]
    fn prepare_step(&mut self) -> Option<Event> {
        self.range_event = None;
        let deferred = self.defer_exception;
        self.defer_exception = false;
        if self.pending != 0 && !deferred && !self.in_atomic_loop() {
            return self.take_exception();
        }
        None
    }

    #[inline(always)]
    fn decoded_instruction(&mut self, address: u16) -> Option<Instruction> {
        if let Some(&instruction) = self.imem.decoded.get(usize::from(address)) {
            Some(instruction)
        } else {
            self.decode_at(address)
        }
    }

    #[inline(always)]
    fn execute_decoded<B: Bus + ?Sized>(
        &mut self,
        bus: &mut B,
        address: u16,
        instruction: Instruction,
    ) -> Event {
        self.pc = address.wrapping_add(u16::from(instruction.length));
        let special = self.execute_parts(
            address,
            instruction.main,
            instruction.operand,
            instruction.extension,
            instruction.parallel_input,
            bus,
        );
        self.finish_slot(address, instruction.length);
        if let Some(event) = special {
            event
        } else if let Some(register) = self.range_event {
            stack_range(register)
        } else {
            Event::None
        }
    }
    // The main operation and the extension of an instruction.
    #[inline(always)]
    fn execute_parts<B: Bus + ?Sized>(
        &mut self,
        address: u16,
        main: MainOp,
        operand: u16,
        extension: Extension,
        parallel_input: ParallelInput,
        bus: &mut B,
    ) -> Option<Event> {
        // Parallel sources see the old register state. Capture only the value
        // the extension needs, then apply its effects after the main operation.
        let input = match parallel_input {
            ParallelInput::None => 0,
            ParallelInput::Accumulator(source) => source.read(&self.regs),
            ParallelInput::SaturationMode => self.regs.sr & 0x4000,
        };
        let special = self.execute_main(address, main, operand, bus);
        match extension {
            Extension::None => {}
            Extension::PairAx {
                address,
                target,
                indexed,
                index3,
            } => {
                self.load_pair_ax(address, target, indexed, index3, bus);
            }
            extension => self.execute_extension(extension, input, bus),
        }
        special
    }

    // Ends a slot at the end of the innermost loop: the next repeat, or leaving the loop.
    #[inline(always)]
    fn finish_slot(&mut self, address: u16, length: u8) {
        let loop_end = &self.regs.stacks[2];
        if loop_end.len != 0 && loop_end.top().wrapping_sub(address) < u16::from(length) {
            let count = self.regs.stacks[3].top().wrapping_sub(1);
            self.regs.stacks[3].replace(count);
            if count != 0 {
                self.pc = self.regs.stacks[0].top();
            } else {
                self.pop_stack(0);
                self.pop_stack(2);
                self.pop_stack(3);
                self.loop_atomic = false;
            }
        }
    }

    #[cold]
    fn decode_at(&mut self, address: u16) -> Option<Instruction> {
        match address {
            0x0000..=0x0fff => Some(self.imem.decode_at(usize::from(address))),
            0x8000..=0x8fff => self.irom.as_mut().map(|rom| {
                let index = usize::from(address - 0x8000);
                rom.decoded
                    .get(index)
                    .copied()
                    .unwrap_or_else(|| rom.decode_at(index))
            }),
            _ => Some(Instruction::decode(0, || 0)),
        }
    }

    #[inline]
    pub(crate) fn instruction_word(&self, address: u16) -> Option<u16> {
        match address {
            0x0000..=0x0FFF => Some(self.imem.words.get(address as usize).copied().unwrap_or(0)),
            0x8000..=0x8FFF => self.irom.as_ref().map(|rom| {
                rom.words
                    .get((address - 0x8000) as usize)
                    .copied()
                    .unwrap_or(0)
            }),
            _ => Some(0),
        }
    }
    #[inline(always)]
    fn read_data<B: Bus + ?Sized>(&mut self, address: u16, bus: &mut B) -> u16 {
        match address {
            0x0000..=0x0FFF => self.dmem.get(address as usize).copied().unwrap_or(0),
            0x1000..=0x17FF => self
                .coef
                .get((address - 0x1000) as usize)
                .copied()
                .unwrap_or(0),
            0xFF00..=0xFFFF => {
                let value = bus.read_register(address);
                self.pending |= bus.take_interrupts() & 0xb8;
                value
            }
            _ => 0,
        }
    }
    #[inline(always)]
    fn write_data<B: Bus + ?Sized>(&mut self, address: u16, value: u16, bus: &mut B) {
        match address {
            0x0000..=0x0FFF => self.write_dmem(address, value),
            0xFFCB => self.dma(value, bus),
            0xFF00..=0xFFFF => {
                bus.write_register(address, value);
                self.pending |= bus.take_interrupts() & 0xb8;
            }
            _ => {}
        }
    }
    #[cold]
    fn dma<B: Bus + ?Sized>(&mut self, value: u16, bus: &mut B) {
        if bus.dma_changes_instruction_memory() {
            self.imem.invalidate_cache();
        }
        bus.dma(value, &mut self.imem.words, &mut self.dmem);
    }
    pub(crate) fn enabled_exception(&self) -> Option<u16> {
        [3, 4, 5, 7].into_iter().find(|level| {
            self.pending & (1 << level) != 0
                && self.regs.sr & if *level == 7 { 1 << 11 } else { 1 << 9 } != 0
        })
    }
    pub fn instruction_address(&self) -> Option<u16> {
        (self.defer_exception || self.enabled_exception().is_none() || self.in_atomic_loop())
            .then_some(self.pc)
    }

    #[inline]
    fn in_atomic_loop(&self) -> bool {
        self.loop_atomic
            && self.regs.stacks[0].len != 0
            && self.regs.stacks[2].len != 0
            && self.pc == self.regs.stacks[0].top()
            && self.pc == self.regs.stacks[2].top()
    }
    #[cold]
    fn take_exception(&mut self) -> Option<Event> {
        let level = self.enabled_exception()?;
        self.pending &= !(1 << level);
        self.push_stack(0, self.pc);
        self.push_stack(1, self.regs.sr);
        self.regs.sr &= !(if level == 7 { 1 << 11 } else { 1 << 9 });
        self.pc = level * 2;
        Some(self.range_event.map_or(Event::None, stack_range))
    }
    #[inline(always)]
    fn add_accumulator(&mut self, destination: usize, operand: i64, subtract: bool) {
        let a = self.regs.ac[destination];
        let result = wrap(if subtract { a - operand } else { a + operand });
        self.regs.ac[destination] = result;
        arithmetic_flags(&mut self.regs, a, operand, result, subtract);
    }
    fn plain_accumulator_flags(&mut self, index: usize) {
        let value = self.regs.ac[index];
        plain_flags(&mut self.regs, value);
    }
    fn compare_accumulator(&mut self, index: usize, operand: i64) {
        let a = self.regs.ac[index];
        let result = wrap(a - operand);
        arithmetic_flags(&mut self.regs, a, operand, result, true);
    }
    #[inline]
    fn multiply(&self, a: i64, b: i64) -> i64 {
        let value = a * b;
        let scale = 2 - ((self.regs.sr >> 13) & 1) as i64;
        wrap(value * scale)
    }
    fn ax_value(&self, source: usize) -> i64 {
        (((self.regs.ax_h[source] as u32) << 16 | self.regs.ax_l[source] as u32) as i32) as i64
    }
    #[inline(always)]
    fn ax_product(&self, source: bool) -> i64 {
        let source = usize::from(source);
        self.multiply(
            i64::from(self.regs.ax_l[source] as i16),
            i64::from(self.regs.ax_h[source] as i16),
        )
    }
    #[inline(always)]
    fn mulx_product(&self, s: bool, t: bool) -> i64 {
        let a = if s {
            self.regs.ax_h[0]
        } else {
            self.regs.ax_l[0]
        };
        let b = if t {
            self.regs.ax_h[1]
        } else {
            self.regs.ax_l[1]
        };
        let unsigned = self.regs.sr & 0x8000 != 0;
        let a = if !s && unsigned {
            i64::from(a)
        } else {
            i64::from(a as i16)
        };
        let b = if !t && unsigned {
            i64::from(b)
        } else {
            i64::from(b as i16)
        };
        self.multiply(a, b)
    }
    #[inline(always)]
    fn mulc_product(&self, s: bool, t: bool) -> i64 {
        self.multiply(
            i64::from((self.regs.ac[usize::from(s)] >> 16) as i16),
            i64::from(self.regs.ax_h[usize::from(t)] as i16),
        )
    }
    #[inline(always)]
    fn multiply_move(&mut self, operation: u16, destination: usize, new_product: i64) {
        match operation {
            0 => {}
            1 => {
                let result = round_low(self.regs.product());
                self.regs.ac[destination] = result;
                plain_flags(&mut self.regs, result);
            }
            2 => self.add_accumulator(destination, self.regs.product(), false),
            _ => {
                let old_product = self.regs.product();
                self.regs.ac[destination] = wrap(old_product);
                plain_flags(&mut self.regs, old_product);
            }
        }
        self.regs.set_product(new_product);
    }
    fn begin_loop(&mut self, count: u16, start: u16, end: u16, single: bool) {
        if count == 0 {
            self.pc = if single {
                start.wrapping_add(instruction_len(self.instruction_word(start).unwrap_or(0)))
            } else {
                end.wrapping_add(1)
            };
        } else {
            self.push_stack(0, start);
            self.push_stack(2, end);
            self.push_stack(3, count);
            if single {
                self.loop_atomic = true;
            }
        }
    }
    #[inline(always)]
    fn execute_main<B: Bus + ?Sized>(
        &mut self,
        address: u16,
        main: MainOp,
        operand: u16,
        bus: &mut B,
    ) -> Option<Event> {
        match main {
            MainOp::Unassigned(word) => return unassigned(address, word),
            MainOp::Halt => return Some(Event::Halted),
            MainOp::Nop => {}
            MainOp::Jump(code) => {
                if condition(self.regs.sr, u16::from(code)) {
                    self.pc = operand;
                }
            }
            MainOp::AddressIndex(address, source, subtract) => {
                let step = i32::from(self.regs.ix[usize::from(source)] as i16);
                self.update_address(usize::from(address), if subtract { -step } else { step });
            }
            MainOp::LoopImmediate(count, single) => {
                let end = if single { self.pc } else { operand };
                self.begin_loop(u16::from(count), self.pc, end, single);
            }
            MainOp::LoopRegister(register, single) => {
                let count = self.read_saturating(register);
                let end = if single { self.pc } else { operand };
                self.begin_loop(count, self.pc, end, single);
            }
            MainOp::If(code) => {
                if condition(self.regs.sr, u16::from(code)) {
                    self.defer_exception = true;
                } else {
                    self.pc = self
                        .pc
                        .wrapping_add(instruction_len(self.instruction_word(self.pc).unwrap_or(0)));
                }
            }
            MainOp::Call(code) => {
                if condition(self.regs.sr, u16::from(code)) {
                    self.push_call(address);
                    self.pc = operand;
                }
            }
            MainOp::Return(code, interrupt) => {
                if condition(self.regs.sr, u16::from(code)) {
                    if interrupt {
                        self.regs.sr = self.pop_stack(1) & !0x0100;
                    }
                    self.pc = self.pop_stack(0);
                }
            }
            MainOp::JumpRegister {
                condition: code,
                source,
                call,
            } => {
                if condition(self.regs.sr, u16::from(code)) {
                    let target = self.regs.raw(source);
                    if call {
                        self.push_call(address);
                    }
                    self.pc = target;
                }
            }
            MainOp::Indirect {
                address,
                register,
                store,
                step,
            } => {
                let pointer = self.regs.ar[usize::from(address)];
                if store {
                    let value = self.read_saturating(register);
                    self.write_data(pointer, value, bus);
                } else {
                    let value = self.read_data(pointer, bus);
                    self.write_register(register, value);
                }
                if let Some(step) = step {
                    self.step_address_register(address, step);
                }
            }
            MainOp::LoadInstruction {
                address,
                destination,
                step,
            } => {
                let value = self
                    .instruction_word(self.regs.ar[usize::from(address)])
                    .unwrap_or(0);
                self.write_register(destination, value);
                if let Some(step) = step {
                    self.step_address_register(address, step);
                }
            }
            MainOp::LoadSignedImmediate(register, value) => {
                self.write_register(register, value as i16 as u16);
            }
            MainOp::ArithmeticImmediate {
                destination,
                compare,
                short,
            } => {
                let immediate = short.map_or(operand as i16, i16::from);
                let value = i64::from(immediate) << 16;
                if compare {
                    self.compare_accumulator(usize::from(destination), value);
                } else {
                    self.add_accumulator(usize::from(destination), value, false);
                }
            }
            MainOp::LogicImmediate(destination, op) => {
                self.accumulator_logic(destination, op, operand);
            }
            MainOp::TestImmediate(destination, all) => {
                let value = self.regs.raw(30 + destination) & operand;
                set_bit(&mut self.regs.sr, 6, value == if all { operand } else { 0 });
            }
            MainOp::MultiplyAccumulateAx(source, destination) => {
                let new_product = self.ax_product(source);
                self.add_accumulator(destination.into(), self.regs.product(), false);
                self.regs.set_product(new_product);
            }
            MainOp::MultiplyAx {
                source,
                destination,
                operation,
            } => self.multiply_move(
                operation.into(),
                destination.into(),
                self.ax_product(source),
            ),
            MainOp::MultiplyX {
                s,
                t,
                destination,
                operation,
            } => self.multiply_move(
                operation.into(),
                destination.into(),
                self.mulx_product(s, t),
            ),
            MainOp::MultiplyC {
                s,
                t,
                destination,
                operation,
            } => self.multiply_move(
                operation.into(),
                destination.into(),
                self.mulc_product(s, t),
            ),
            MainOp::Address(address, mode) => self.step_address_register(address, mode),
            MainOp::MoveRegister(source, destination) => {
                let value = self.read_saturating(source);
                self.write_register(destination, value);
            }
            MainOp::LoadImmediate(destination) => {
                self.write_register(destination, operand);
            }
            MainOp::LoadAbsolute(destination) => {
                let value = self.read_data(operand, bus);
                self.write_register(destination, value);
            }
            MainOp::StoreAbsolute(source) => {
                let value = self.read_saturating(source);
                self.write_data(operand, value, bus);
            }
            MainOp::StoreImmediate(address) => self.write_data(address, operand, bus),
            MainOp::LoadShort(destination, offset) => {
                let address = u16::from_be_bytes([self.regs.config, offset]);
                let value = self.read_data(address, bus);
                self.write_register(destination, value);
            }
            MainOp::StoreShort(source, offset) => {
                let address = u16::from_be_bytes([self.regs.config, offset]);
                let value = self.read_saturating(source);
                self.write_data(address, value, bus);
            }
            MainOp::Logic {
                op,
                destination,
                source,
            } => {
                self.accumulator_logic(destination, op, self.regs.raw(source));
            }
            MainOp::ShiftRegister {
                destination,
                source,
                logical,
            } => {
                let d = usize::from(destination);
                let amount = dynamic_amount(self.regs.raw(source));
                self.regs.ac[d] = shift(self.regs.ac[d], amount, logical);
                self.plain_accumulator_flags(d);
            }
            MainOp::Shift {
                destination,
                amount,
                logical,
            } => {
                let d = usize::from(destination);
                self.regs.ac[d] = shift(self.regs.ac[d], i32::from(amount), logical);
                self.plain_accumulator_flags(d);
            }
            MainOp::Add {
                destination,
                source,
                subtract,
            } => {
                self.add_accumulator(
                    destination.into(),
                    self.accumulator_source(source),
                    subtract,
                );
            }
            MainOp::Move(destination, source) => {
                let result = self.accumulator_source(source);
                self.regs.ac[usize::from(destination)] = wrap(result);
                plain_flags(&mut self.regs, result);
            }
            MainOp::AddLow(destination, source) => {
                let value = self.regs.ax_l[usize::from(source)] as i64;
                self.add_accumulator(destination.into(), value, false);
            }
            MainOp::AdjustAccumulator {
                destination,
                middle,
                subtract,
            } => {
                let value = if middle { 0x10000 } else { 1 };
                self.add_accumulator(destination.into(), value, subtract);
            }
            MainOp::Negate(destination) => {
                let d = usize::from(destination);
                let old = self.regs.ac[d];
                let result = wrap(-old);
                self.regs.ac[d] = result;
                common_flags(&mut self.regs, result, above_s32(result));
                let overflow = old == SIGN;
                set_bit(&mut self.regs.sr, 1, overflow);
                set_bit(&mut self.regs.sr, 0, wrap(old) == 0);
                if overflow {
                    self.regs.sr |= 1 << 7;
                }
            }
            MainOp::NegateProduct(destination) => {
                let result = wrap(-self.regs.product());
                self.regs.ac[usize::from(destination)] = result;
                plain_flags(&mut self.regs, result);
            }
            MainOp::Clear(destination) => {
                self.regs.ac[usize::from(destination)] = 0;
                self.regs.sr = (self.regs.sr & 0xffc0) | 0x0024;
            }
            MainOp::Compare => self.compare_accumulator(0, self.regs.ac[1]),
            MainOp::Square => {
                let high = self.regs.ax_h[0] as i16 as i64;
                self.regs.set_product(self.multiply(high, high));
            }
            MainOp::ClearProduct => {
                self.regs.prod_l = 0;
                self.regs.prod_m1 = 0xfff0;
                self.regs.prod_h = 0xff;
                self.regs.prod_m2 = 0x0010;
            }
            MainOp::TestProduct => {
                let product = self.regs.product();
                common_flags(&mut self.regs, product, false);
                self.regs.sr &= !3;
            }
            MainOp::TestHigh(source) => {
                let value = self.regs.ax_h[usize::from(source)];
                half_flags(&mut self.regs, value);
            }
            MainOp::Status { bit, set } => set_bit(&mut self.regs.sr, bit, set),
            MainOp::TestAccumulator {
                destination,
                absolute,
            } => {
                let d = usize::from(destination);
                let old = self.regs.ac[d];
                let result = if absolute && old & SIGN != 0 {
                    wrap(-old)
                } else {
                    old
                };
                self.regs.ac[d] = result;
                plain_flags(&mut self.regs, result);
            }
            MainOp::CompareHigh(destination, source) => {
                let value = (self.regs.ax_h[usize::from(source)] as i16 as i64) << 16;
                self.compare_accumulator(destination.into(), value);
            }
            MainOp::AddAxProduct(source, subtract) => {
                self.accumulate_product(self.ax_product(source), subtract);
            }
            MainOp::AddCrossProduct(s, t, subtract) => {
                self.accumulate_product(self.mulx_product(s, t), subtract);
            }
            MainOp::AddAccumulatorProduct(s, t, subtract) => {
                self.accumulate_product(self.mulc_product(s, t), subtract);
            }
            MainOp::RoundAdd(destination, source) => {
                let product = round_low(self.regs.product());
                let ax = (self.regs.ax_h[usize::from(source)] as i16 as i64) << 16;
                let result = wrap(product + ax);
                self.regs.ac[usize::from(destination)] = result;
                arithmetic_flags(&mut self.regs, product, ax, result, false);
            }
            MainOp::Round(destination, source) => {
                let result = round_low(self.accumulator_source(source));
                self.regs.ac[usize::from(destination)] = result;
                plain_flags(&mut self.regs, result);
            }
        }
        None
    }

    #[inline(always)]
    fn accumulate_product(&mut self, product: i64, subtract: bool) {
        let old = self.regs.product();
        self.regs.set_product(if subtract {
            old - product
        } else {
            old + product
        });
    }

    #[inline(always)]
    fn accumulator_logic(&mut self, destination: u8, op: Logic, source: u16) {
        let old = self.regs.raw(30 + destination);
        let value = match op {
            Logic::Xor => old ^ source,
            Logic::And => old & source,
            Logic::Or => old | source,
            Logic::Not => !old,
        };
        self.regs.put_raw(30 + destination, value);
        logic_flags(&mut self.regs, usize::from(destination), value);
    }

    #[inline(always)]
    fn accumulator_source(&self, source: AccumulatorSource) -> i64 {
        match source {
            AccumulatorSource::RegisterMiddle(index) => {
                (index.read(&self.regs) as i16 as i64) << 16
            }
            AccumulatorSource::Auxiliary(index) => self.ax_value(index.into()),
            AccumulatorSource::Accumulator(index) => self.regs.ac[usize::from(index)],
            AccumulatorSource::Product => self.regs.product(),
        }
    }

    #[inline(always)]
    fn step_address_register(&mut self, address: u8, mode: AddressStep) {
        let n = usize::from(address);
        let step = match mode {
            AddressStep::Decrement => -1,
            AddressStep::Increment => 1,
            AddressStep::Indexed => self.regs.ix[n] as i16 as i32,
        };
        self.update_address(n, step);
    }

    #[inline]
    fn index_step(&self, register: usize, indexed: bool) -> i32 {
        if indexed {
            self.regs.ix[register] as i16 as i32
        } else {
            1
        }
    }
    #[inline(always)]
    fn execute_extension<B: Bus + ?Sized>(
        &mut self,
        extension: Extension,
        input: u16,
        bus: &mut B,
    ) {
        match extension {
            Extension::None => {}
            Extension::Address(address, mode) => self.step_address_register(address, mode),
            Extension::Move(target) => target.write(&mut self.regs, input),
            Extension::Store { address, indexed } => {
                let n = usize::from(address);
                self.write_data(self.regs.ar[n], input, bus);
                self.update_address(n, self.index_step(n, indexed));
            }
            Extension::Load {
                address,
                target,
                indexed,
            } => {
                let n = usize::from(address);
                let value = self.read_data(self.regs.ar[n], bus);
                target.write(&mut self.regs, value);
                self.update_address(n, self.index_step(n, indexed));
            }
            Extension::LoadAccumulator {
                address,
                target,
                indexed,
                main_write,
            } => {
                let n = usize::from(address);
                let value = self.read_data(self.regs.ar[n], bus);
                let (dest, mask, value) = match target {
                    AccumulatorHalf::Low(dest) => (dest, 0xffff, i64::from(value)),
                    AccumulatorHalf::Middle(dest) if input != 0 => {
                        (dest, MASK, wrap(i64::from(value as i16) << 16))
                    }
                    AccumulatorHalf::Middle(dest) => (dest, 0xffff << 16, i64::from(value) << 16),
                };
                let dest = usize::from(dest);
                // Bits written by both halves of the instruction are ORed.
                let replace = mask & !accumulator_overlap(main_write, dest);
                self.regs.ac[dest] = (self.regs.ac[dest] & !replace) | value;
                self.update_address(n, self.index_step(n, indexed));
            }
            Extension::LoadStore {
                first,
                target,
                index0,
                index3,
            } => {
                let (load, store) = if first { (3, 0) } else { (0, 3) };
                let value = self.read_data(self.regs.ar[load], bus);
                target.write(&mut self.regs, value);
                self.write_data(self.regs.ar[store], input, bus);
                self.update_address(0, self.index_step(0, index0));
                self.update_address(3, self.index_step(3, index3));
            }
            Extension::Pair {
                address,
                first_high,
                second_high,
                indexed,
                index3,
            } => {
                let n = usize::from(address);
                let step3 = self.index_step(3, index3);
                let first_value = self.read_data(self.regs.ar[n], bus);
                let second_value = self.read_data(self.regs.ar[3], bus);
                if first_high {
                    self.regs.ax_h[0] = first_value;
                } else {
                    self.regs.ax_l[0] = first_value;
                }
                if second_high {
                    self.regs.ax_h[1] = second_value;
                } else {
                    self.regs.ax_l[1] = second_value;
                }
                self.update_address(n, self.index_step(n, indexed));
                self.update_address(3, step3);
            }
            Extension::PairAx {
                address,
                target,
                indexed,
                index3,
            } => {
                self.load_pair_ax(address, target, indexed, index3, bus);
            }
        }
    }

    #[inline(always)]
    fn load_pair_ax<B: Bus + ?Sized>(
        &mut self,
        address: bool,
        target: bool,
        indexed: bool,
        index3: bool,
        bus: &mut B,
    ) {
        let n = usize::from(address);
        let target = usize::from(target);
        let step3 = self.index_step(3, index3);
        let high = self.read_data(self.regs.ar[n], bus);
        let low = self.read_data(self.regs.ar[3], bus);
        self.regs.ax_h[target] = high;
        self.regs.ax_l[target] = low;
        self.update_address(n, self.index_step(n, indexed));
        self.update_address(3, step3);
    }
}

#[cold]
fn unassigned(address: u16, word: u16) -> Option<Event> {
    Some(Event::Unassigned { address, word })
}

#[cold]
fn stack_range(register: u8) -> Event {
    Event::StackRange { register }
}
