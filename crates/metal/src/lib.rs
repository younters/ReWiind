//! Metal back end for the `alchemii-gfx` command lists (macOS).
//!
//! Ported from the Zig back end on `origin/zig/port`: `zig/gfx/metal/*` and the kept half of
//! `zig/metal/*` (device, resources, pipeline creation, MSL compile, depth-stencil states).
//! The design is `docs/zig-graphics-architecture.md`, section 3, "Per back end", and the plan
//! is `docs/rust-no-wgpu.md`, stage 4.
//!
//! What lives here:
//! - [`backend`]: [`Metal`], the `alchemii_gfx::Backend` executor over the modules below.
//! - [`device`]: the system device and its queue, capability queries and limits.
//! - [`library`]: MSL libraries compiled with fast math off, functions with constants.
//! - [`pipeline`]: render pipeline descriptors, synchronous and background compiles, and the
//!   depth-stencil state cache.
//! - [`archive`]: the optional on-disk binary archive.
//! - [`queue`]: unretained command buffers, `MTLSharedEvent` serials and deferred releases.
//! - [`rings`]: shared-storage buffer chunks reserved per list and retired by serial.
//! - [`texture`]: private textures, mip views, the spare pool and samplers.
//! - [`read`]: read slots in shared buffers, answered in place.
//! - [`encoder`]: render and blit encoding with redundant-state filtering.
//! - [`export`]: IOSurface-backed targets handed to another renderer (the Rune shell).
//! - [`metalfx`]: Apple's MetalFX spatial upscaler, the Spatial display filter on Metal.
//! - [`presenter`]: the presenter thread, the `CAMetalLayer` from a window handle, and the
//!   offscreen target replay reads.
//!
//! Every Metal call goes through `objc2-metal`. Metal API validation is switched on by the
//! `MTL_DEBUG_LAYER` environment variable, read when the device is created; see
//! [`device::enable_validation`].
#![cfg(target_os = "macos")]

pub mod archive;
pub mod backend;
pub mod device;
pub mod encoder;
pub mod export;
pub mod library;
pub mod metalfx;
pub mod pipeline;
pub mod presenter;
pub mod queue;
pub mod read;
pub mod rings;
pub mod texture;

mod shared;
mod timing;

pub use backend::{Metal, Options};
pub use device::Device;
pub use shared::Shared;

/// Increases by one per submission. 0 means "nothing submitted". The queue runs submissions
/// in order, so a completed serial means every earlier one has completed.
pub type Serial = u64;
