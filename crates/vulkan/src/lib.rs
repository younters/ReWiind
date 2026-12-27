//! Vulkan back end for the gfx command lists (docs/rust-no-wgpu.md, stage 5).
//!
//! A port of the device half of `zig/vulkan/` and of `zig/gfx/vulkan/` on `origin/zig/port`
//! (`docs/zig-vulkan.md`, `docs/zig-graphics-architecture.md` sections 3 and 4). The baseline is
//! Vulkan 1.3: dynamic rendering, synchronization2 and timeline semaphores. On macOS the
//! loader also enumerates portability devices, where MoltenVK offers the same features through
//! the KHR entry points of a 1.2 device; that path is for development and replay only.
//!
//! The loader is opened at run time (`libvulkan.so.1`, `vulkan-1.dll`, `libvulkan.1.dylib`).
//! Images live in attachment, shader-read or transfer layouts, never `GENERAL`; the barrier
//! tracker keeps the last use of every mip across submissions. Memory comes from a
//! sub-allocator over a few large blocks per memory type.
//!
//! Unsafe code: every call into Vulkan is `unsafe` in `ash`. Each block says which
//! valid-usage rules the caller's state satisfies.

pub mod barrier;
pub mod device;
pub mod executor;
pub mod memory;
pub mod pipeline;
pub mod presenter;
pub mod resource;
pub mod spirv;
pub mod surface;

pub use ash::vk;
pub use device::{Device, Options, Serial};
pub use executor::Vulkan;
pub use raw_window_handle;

use std::fmt;

/// A failure of the Vulkan back end. Executors treat most of these as fatal, as the Zig
/// executor does (`checked`), because the renderer's records are trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// No Vulkan loader library could be opened.
    LoaderNotFound,
    /// A required procedure is missing from the loader or driver.
    MissingProcedure(&'static str),
    /// No physical device offers Vulkan 1.3 (or the portability equivalent) with a graphics queue.
    NoDevice,
    /// The device lacks a required feature or extension.
    Unsupported(&'static str),
    /// Validation was required but the Khronos layer or its extensions are absent.
    ValidationUnavailable,
    /// The device was lost; nothing more can be submitted.
    DeviceLost,
    /// Host or device memory ran out.
    OutOfMemory,
    /// A description or argument the back end refuses.
    Invalid(&'static str),
    /// Any other Vulkan result.
    Vk(vk::Result),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LoaderNotFound => f.write_str("Vulkan loader not found"),
            Self::MissingProcedure(name) => write!(f, "Vulkan procedure {name} is missing"),
            Self::NoDevice => f.write_str("no Vulkan 1.3 graphics device"),
            Self::Unsupported(what) => write!(f, "Vulkan device lacks {what}"),
            Self::ValidationUnavailable => {
                f.write_str("Khronos validation layer or VK_EXT_debug_utils unavailable")
            }
            Self::DeviceLost => f.write_str("Vulkan device lost"),
            Self::OutOfMemory => f.write_str("Vulkan out of memory"),
            Self::Invalid(what) => write!(f, "invalid Vulkan request: {what}"),
            Self::Vk(code) => write!(f, "Vulkan result {code:?}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<vk::Result> for Error {
    fn from(code: vk::Result) -> Self {
        match code {
            vk::Result::ERROR_OUT_OF_HOST_MEMORY | vk::Result::ERROR_OUT_OF_DEVICE_MEMORY => {
                Self::OutOfMemory
            }
            vk::Result::ERROR_DEVICE_LOST => Self::DeviceLost,
            other => Self::Vk(other),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;
