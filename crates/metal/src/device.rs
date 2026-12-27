//! The system Metal device and its command queue (`zig/metal/device.zig` `init`,
//! `zig/metal/resource.zig` `limit` and `pixelFormat`, `zig/gfx/metal/backend.zig` `caps`).

use std::fmt;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{
    MTLCommandQueue, MTLCreateSystemDefaultDevice, MTLDevice, MTLGPUFamily, MTLPixelFormat,
};

// `MTLCreateSystemDefaultDevice` returns no device unless CoreGraphics is linked.
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {}

pub type MtlDevice = ProtocolObject<dyn MTLDevice>;
pub type MtlQueue = ProtocolObject<dyn MTLCommandQueue>;

/// A failure Metal reported. Native back ends have no error scopes: creation calls return
/// these, and command buffer failures are kept by the queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// A description or MSL source Metal rejected.
    Validation(String),
    OutOfMemory(String),
    /// A command buffer that failed on the GPU, or no device.
    Internal(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Validation(message) => write!(f, "Metal validation: {message}"),
            Error::OutOfMemory(message) => write!(f, "Metal out of memory: {message}"),
            Error::Internal(message) => write!(f, "Metal internal error: {message}"),
        }
    }
}

impl std::error::Error for Error {}

/// The macOS Metal device families support 16384-texel 2D textures.
pub const MAX_TEXTURE_SIZE: u32 = 16384;

/// Uniform offsets: Apple GPUs need 16 bytes; Intel and AMD Macs keep WebGPU's 256.
pub const UNIFORM_ALIGNMENT: u32 = if cfg!(target_arch = "aarch64") {
    16
} else {
    256
};

/// Row pitch of reads into read slots.
pub const READ_ROW_ALIGNMENT: u32 = if cfg!(target_arch = "aarch64") {
    4
} else {
    256
};

/// The texture formats the renderer uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Format {
    Rgba8,
    Bgra8,
    Depth32f,
    Rgba8Srgb,
}

impl Format {
    pub fn pixel_format(self) -> MTLPixelFormat {
        match self {
            Format::Rgba8 => MTLPixelFormat::RGBA8Unorm,
            Format::Bgra8 => MTLPixelFormat::BGRA8Unorm,
            Format::Depth32f => MTLPixelFormat::Depth32Float,
            Format::Rgba8Srgb => MTLPixelFormat::RGBA8Unorm_sRGB,
        }
    }

    pub fn is_depth(self) -> bool {
        self == Format::Depth32f
    }
}

/// What the device can do, queried once. The executor turns this into `gfx::Caps`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceCaps {
    /// Apple4 family: tile memory, framebuffer fetch, dual-source blending.
    pub apple: bool,
    /// Mac2 family: dual-source blending.
    pub mac2: bool,
    pub raster_order_groups: bool,
    /// Bit n set: 2^n samples supported (1, 2, 4, 8).
    pub sample_counts: u8,
    pub max_texture_size: u32,
    pub max_buffer_length: u64,
}

/// The device and the one command queue every submission uses.
#[derive(Clone)]
pub struct Device {
    pub(crate) device: Retained<MtlDevice>,
    pub(crate) queue: Retained<MtlQueue>,
}

impl Device {
    /// The system default device, or `None` without Metal.
    pub fn new() -> Option<Device> {
        // SAFETY: a plain C call; CoreGraphics is linked above. The result is +1 (a "create"
        // function), so `from_raw` takes that reference over.
        let device = unsafe { Retained::from_raw(MTLCreateSystemDefaultDevice()) }?;
        let queue = device.newCommandQueue()?;
        Some(Device { device, queue })
    }

    pub fn raw(&self) -> &MtlDevice {
        &self.device
    }

    pub fn queue(&self) -> &MtlQueue {
        &self.queue
    }

    pub fn name(&self) -> String {
        self.device.name().to_string()
    }

    pub fn caps(&self) -> DeviceCaps {
        let device = &self.device;
        let apple = device.supportsFamily(MTLGPUFamily::Apple4);
        let mac2 = device.supportsFamily(MTLGPUFamily::Mac2);
        let mut sample_counts = 1u8;
        for count in [2u8, 4, 8] {
            if device.supportsTextureSampleCount(count as usize) {
                sample_counts |= count;
            }
        }
        DeviceCaps {
            apple,
            mac2,
            // SAFETY: a property read with no arguments.
            raster_order_groups: apple && unsafe { device.areRasterOrderGroupsSupported() },
            sample_counts,
            max_texture_size: MAX_TEXTURE_SIZE,
            max_buffer_length: device.maxBufferLength() as u64,
        }
    }

    pub fn supports_sample_count(&self, samples: u32) -> bool {
        self.device.supportsTextureSampleCount(samples as usize)
    }
}

/// Turns on Metal API validation for devices created after this call, as
/// `scripts/gfx-native-compare.py --metal-validation` does for replay.
///
/// # Safety
///
/// Sets a process environment variable: call it before any other thread starts.
pub unsafe fn enable_validation() {
    // SAFETY: the caller promises no other thread reads or writes the environment.
    unsafe { std::env::set_var("MTL_DEBUG_LAYER", "1") };
}

/// Whether Metal API validation was requested for this process.
pub fn validation_requested() -> bool {
    std::env::var_os("MTL_DEBUG_LAYER").is_some_and(|value| value != "0")
}

/// Whether `length` holds `count` items from `offset`.
pub fn fits(length: u64, offset: u64, count: u64) -> bool {
    offset <= length && count <= length - offset
}
