//! The operations that the instruction recipes build on, as LLVM text. A value is a name or a
//! constant, and a comparison result is an `i32`.
use super::*;

impl Emit for Func<'_> {
    type V = String;

    fn imm(&mut self, value: u32) -> String {
        c32(value).to_string()
    }

    fn un(&mut self, op: Un, a: String) -> String {
        match op {
            Un::ExtendByte | Un::ExtendHalf => {
                let ty = if op == Un::ExtendByte { "i8" } else { "i16" };
                let low = val!(self, "trunc i32 {a} to {ty}");
                val!(self, "sext {ty} {low} to i32")
            }
            Un::LeadingZeros => val!(self, "call i32 @llvm.ctlz.i32(i32 {a}, i1 false)"),
            Un::TrailingZeros => val!(self, "call i32 @llvm.cttz.i32(i32 {a}, i1 false)"),
            Un::Zext => val!(self, "zext i32 {a} to i64"),
            Un::Sext => val!(self, "sext i32 {a} to i64"),
            Un::Wrap => val!(self, "trunc i64 {a} to i32"),
        }
    }

    fn bin(&mut self, op: Bin, a: String, b: String) -> String {
        let name = match op {
            Bin::Add | Bin::Add64 => "add",
            Bin::Sub => "sub",
            Bin::Mul | Bin::Mul64 => "mul",
            Bin::Div => "sdiv",
            Bin::DivUnsigned => "udiv",
            Bin::And => "and",
            Bin::Or => "or",
            Bin::Xor => "xor",
            Bin::Shl | Bin::Shl64 => "shl",
            Bin::Shr | Bin::Shr64 => "lshr",
            Bin::Sar | Bin::Sar64 => "ashr",
            Bin::Eq => "icmp eq",
            Bin::Ne => "icmp ne",
            Bin::Less => "icmp slt",
            Bin::LessUnsigned => "icmp ult",
            Bin::Rotl => {
                return val!(self, "call i32 @llvm.fshl.i32(i32 {a}, i32 {a}, i32 {b})");
            }
        };
        match op {
            Bin::Eq | Bin::Ne | Bin::Less | Bin::LessUnsigned => {
                let bit = val!(self, "{name} i32 {a}, {b}");
                val!(self, "zext i1 {bit} to i32")
            }
            Bin::Shl64 | Bin::Shr64 | Bin::Sar64 => {
                let amount = self.un(Un::Zext, b);
                val!(self, "{name} i64 {a}, {amount}")
            }
            _ => {
                let ty = if op.wide() { "i64" } else { "i32" };
                val!(self, "{name} {ty} {a}, {b}")
            }
        }
    }

    fn select(&mut self, condition: String, yes: String, no: String) -> String {
        let condition = self.nonzero(&condition);
        val!(self, "select i1 {condition}, i32 {yes}, i32 {no}")
    }

    fn read(&mut self, reg: Reg) -> String {
        Func::read(self, reg)
    }

    fn write(&mut self, reg: Reg, value: String) {
        Func::write(self, reg, &value);
    }
}
