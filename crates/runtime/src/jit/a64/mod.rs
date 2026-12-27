//! aarch64 backend for the opt-in template JIT.
//!
//! All aarch64 register assignments, NZCV condition-flag lowering, and instruction encodings live
//! inside this module; the rest of `jit` is architecture-independent.

mod enc;
mod lower;

pub(crate) use lower::{Elsewhere, compile_block, emit_trampoline, encode_link_patch};
