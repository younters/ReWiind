//! Alchemii's own code generator (spec 05 §10.3): a small SSA form, passes over it that know
//! no target, and machine back ends that write object files directly.
//!
//! `parse` reads the IR text the native emitter prints, `opt` and `place` improve it, and
//! `a64` selects, allocates and encodes. A recording builder or the runtime's JIT can fill
//! `ir::Func` in without going through text.

#[cfg(not(feature = "check"))]
mod a64;
#[cfg(feature = "check")]
pub mod a64;
pub mod cfg;
pub mod ir;
mod module;
pub mod opt;
pub mod parse;
pub mod place;
mod switch;
pub mod tables;
#[cfg(test)]
mod tests;

pub use a64::Counts;
pub use module::{Options, Output, Target, compile, strip};
