#![cfg_attr(test, allow(clippy::unwrap_used))]

//! Deterministic choices for architecturally undefined results in phase 1.
//!
//! | Operation | Choice |
//! |---|---|
//! | Integer divide outside the representable range | The signed and unsigned results in spec 01 §3, with CR0 derived from that result. |
//! | `fctiw` and `fctiwz` | Upper word 0xFFF80000. Preserve FPRF when the manual leaves it undefined. |
//! | `mffs` | Upper word 0xFFF80000. |
//! | `frsp` with PSE enabled | Duplicate ps0 as specified for single-precision instructions. |
//! | Reciprocal estimates | FR and FI are zero. Reciprocal square root uses an integer square root and software division. |
//! | Zero-byte indexed string load | Preserve the destination register. |
//! | Illegal overlapping string-load registers | Raise an illegal-instruction program exception. |

mod decode;
mod eval;
pub mod float;
pub mod recipe;

pub use decode::{is_data_cache_flush, lower, mnemonic, never_valid};
pub use eval::{
    check_cache_translation, compare, evaluate, integer, narrow_single, quantized_single, transfer,
    widen_single, zero_cache_line,
};
use serde::{Deserialize, Serialize};

pub const MSR_EE: u32 = 0x8000;
pub const MSR_PR: u32 = 0x4000;
pub const MSR_FP: u32 = 0x2000;
pub const MSR_ME: u32 = 0x1000;
pub const MSR_IP: u32 = 0x40;
pub const MSR_IR: u32 = 0x20;
pub const MSR_DR: u32 = 0x10;
pub const MSR_RI: u32 = 2;
pub const MSR_MASK: u32 = 0x87c5_ff7f;
pub const XER_SO: u32 = 1 << 31;
pub const XER_OV: u32 = 1 << 30;
pub const XER_CA: u32 = 1 << 29;
pub const XER_WRITE_MASK: u32 = XER_SO | XER_OV | XER_CA | 0x7f;
pub const HID2_PSE: u32 = 1 << 29;
pub const HID2_LCE: u32 = 1 << 28;

// Translated code addresses these fields directly (spec 01 section 5), so their layout is fixed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[repr(C)]
pub struct Cpu {
    pub gpr: [u32; 32],
    pub fpr: [[u64; 2]; 32],
    pub pc: u32,
    pub cr: u32,
    pub lr: u32,
    pub ctr: u32,
    pub xer: u32,
    pub fpscr: u32,
    pub msr: u32,
    #[serde(with = "spr_array")]
    pub spr: [u32; 1024],
    pub sr: [u32; 16],
}

mod spr_array {
    use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error};

    pub fn serialize<S: Serializer>(
        registers: &[u32; 1024],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        registers.as_slice().serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<[u32; 1024], D::Error> {
        Vec::<u32>::deserialize(deserializer)?
            .try_into()
            .map_err(|values: Vec<_>| D::Error::invalid_length(values.len(), &"1024 SPRs"))
    }
}

impl Default for Cpu {
    fn default() -> Self {
        Self {
            gpr: [0; 32],
            fpr: [[0; 2]; 32],
            pc: 0,
            cr: 0,
            lr: 0,
            ctr: 0,
            xer: 0,
            fpscr: 0,
            msr: 0,
            spr: [0; 1024],
            sr: [0; 16],
        }
    }
}

impl Cpu {
    pub fn paired_instructions_enabled(&self) -> bool {
        self.spr[920] & HID2_PSE != 0
    }

    pub fn condition(&mut self, field: u8, value: u32) {
        let shift = 28 - field * 4;
        self.cr = (self.cr & !(15 << shift)) | (value & 15) << shift;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Fault {
    Program(u32),
    FloatingPointUnavailable,
    SystemCall,
    Alignment(u32),
    Storage {
        address: u32,
        cause: u32,
        instruction: bool,
    },
    MachineCheck(u32),
    External,
    Decrementer,
    Reset,
}

pub const ILLEGAL: Fault = Fault::Program(0x0008_0000);
pub const PRIVILEGED: Fault = Fault::Program(0x0004_0000);
pub const TRAP: Fault = Fault::Program(0x0002_0000);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub address: u32,
    pub width: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Store {
    pub access: Access,
    pub value: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Fault(Fault),
    Fatal(String),
}

impl From<Fault> for Error {
    fn from(fault: Fault) -> Self {
        Self::Fault(fault)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub trait State {
    fn cpu(&mut self) -> &mut Cpu;
    fn load(&mut self, access: Access) -> Result<u64>;
    fn store(&mut self, store: Store) -> Result<()>;
    fn check(&mut self, access: Access, write: bool) -> Result<()>;
    fn check_cache_store_translation(&self, address: u32) -> Result<()>;
    fn check_cache_zero(&self, address: u32) -> Result<()>;
    fn reserve(&mut self, address: u32) -> Result<()>;
    fn conditional_store(&mut self, store: Store) -> Result<bool>;
    fn read_spr(&mut self, register: u16) -> Result<u32>;
    fn write_spr(&mut self, register: u16, value: u32) -> Result<()>;
    fn invalidate(&mut self, address: u32) -> Result<()>;
    /// Page-table translation may have changed: `tlbie`, `tlbsync` or a segment register
    /// write. Machines that cache page-table translations drop them here.
    fn translation_changed(&mut self) {}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Value {
    Reg(u8),
    Imm(u32),
    Carry,
}

impl Value {
    pub fn get(self, cpu: &Cpu) -> u32 {
        match self {
            Self::Reg(reg) => cpu.gpr[reg as usize],
            Self::Imm(imm) => imm,
            Self::Carry => u32::from(cpu.xer & XER_CA != 0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Alu {
    Add,
    Sub,
    Mul,
    MulHigh,
    MulHighUnsigned,
    Div,
    DivUnsigned,
    And,
    AndNot,
    Or,
    OrNot,
    Xor,
    Eqv,
    Nand,
    Nor,
    Shl,
    Shr,
    Sar,
    ExtendByte,
    ExtendHalf,
    LeadingZeros,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Assign {
    pub op: Alu,
    pub dst: u8,
    pub a: Value,
    pub b: Value,
    pub carry_in: bool,
    pub carry_out: bool,
    pub overflow: bool,
    pub record: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Target {
    Relative(i32),
    Absolute(u32),
    Link,
    Count,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Branch {
    pub target: Target,
    pub link: bool,
    pub options: u8,
    pub condition: u8,
}

impl Branch {
    pub fn direct(self, pc: u32) -> Option<u32> {
        match self.target {
            Target::Relative(delta) => Some(pc.wrapping_add_signed(delta)),
            Target::Absolute(address) => Some(address),
            Target::Link | Target::Count => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Address {
    pub base: Option<u8>,
    pub offset: Value,
}

impl Address {
    pub fn get(self, cpu: &Cpu) -> u32 {
        self.base
            .map_or(0, |r| cpu.gpr[r as usize])
            .wrapping_add(self.offset.get(cpu))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TransferKind {
    Unsigned(u8),
    SignedHalf,
    Reverse(u8),
    Reserve,
    Conditional,
    Multiple,
    String(Option<u8>),
    Float(u8),
    FloatInteger,
    Quantized { gqr: u8, single: bool },
    External,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Transfer {
    pub kind: TransferKind,
    pub address: Address,
    pub register: u8,
    pub store: bool,
    pub update: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Cache {
    InvalidateInstruction,
    Zero,
    ZeroLocked,
    Probe,
    ProbeStore,
    Touch,
    InvalidateData,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Special {
    Spr(u16),
    Msr,
    Segment(u8),
    SegmentIndirect(u8),
    Cr,
    CrMask(u8),
    XerToCr(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FloatOp {
    Add,
    Sub,
    Mul,
    Div,
    Madd,
    Msub,
    Nmadd,
    Nmsub,
    Reciprocal,
    ReciprocalSqrt,
    Abs,
    Neg,
    Nabs,
    Move,
    Select,
    Round,
    Convert(bool),
    Compare { ordered: bool, lane: u8 },
    Merge(u8, u8),
    Sum(u8),
    MulScalar(u8),
    MaddScalar(u8),
    ReadStatus,
    WriteStatus(u8),
    SetStatusBit(bool),
    MoveStatusField,
    StatusImmediate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Precision {
    Double,
    Single,
    Pair,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Float {
    pub op: FloatOp,
    pub precision: Precision,
    pub dst: u8,
    pub a: u8,
    pub b: u8,
    pub c: u8,
    pub record: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Op {
    Illegal,
    Unsupported(String),
    Noop {
        supervisor: bool,
    },
    Assign(Assign),
    Compare {
        field: u8,
        a: Value,
        b: Value,
        signed: bool,
    },
    Trap {
        options: u8,
        a: Value,
        b: Value,
    },
    Rotate {
        dst: u8,
        src: u8,
        shift: Value,
        mask: u32,
        insert: bool,
        record: bool,
    },
    Branch(Branch),
    CrBit {
        dst: u8,
        a: u8,
        b: u8,
        table: u8,
    },
    CrField {
        dst: u8,
        src: u8,
    },
    Memory(Transfer),
    Cache {
        kind: Cache,
        address: Address,
    },
    Special {
        reg: u8,
        special: Special,
        write: bool,
    },
    Float(Float),
    SystemCall,
    ReturnFromInterrupt,
    InstructionSync,
}

/// Shared arithmetic expressions for the reference evaluator and Rust emitter.
macro_rules! plain_operations {
    ($consumer:ident) => {
        $consumer! {
            Add => wrapping_add;
            Mul => wrapping_mul;
            And => &;
            Or => |;
            Xor => ^;
        }
    };
}

macro_rules! make_plain {
    ($($op:ident => $token:tt;)*) => {
        fn plain_value(op: Alu, a: u32, b: u32) -> Option<u32> {
            match op { $(Alu::$op => Some(expression!(value, a, b, $token)),)* _ => None }
        }

        pub fn plain_rust(op: Alu, a: &str, b: &str) -> Option<String> {
            match op { $(Alu::$op => Some(expression!(source, a, b, $token)),)* _ => None }
        }
    };
}

macro_rules! expression {
    (value, $a:ident, $b:ident, $method:ident) => { $a.$method($b) };
    (value, $a:ident, $b:ident, $operator:tt) => { $a $operator $b };
    (source, $a:ident, $b:ident, $method:ident) => { format!("({}).{}({})", $a, stringify!($method), $b) };
    (source, $a:ident, $b:ident, $operator:tt) => { format!("({}) {} ({})", $a, stringify!($operator), $b) };
}

plain_operations!(make_plain);
