//! Apple's MetalFX spatial upscaler (`MTLFXSpatialScaler`), the Spatial display filter on
//! Metal (spec 04c). The presenter thread upscales the picture into a texture of the
//! viewport's pixel size, then draws that 1:1 with the Sharp bilinear pipeline.
//!
//! MetalFX exists from macOS 13. The framework is opened at first use rather than linked, so
//! the binary still starts on older systems, where the filter falls back to Sharp bilinear.
//! Its classes are reached with plain Objective-C messages: no binding crate.

use std::ffi::{c_char, c_int, c_void};
use std::sync::OnceLock;

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, ProtocolObject};
use objc2::{msg_send, msg_send_id};
use objc2_metal::{
    MTLDevice as _, MTLPixelFormat, MTLStorageMode, MTLTexture as _, MTLTextureDescriptor,
    MTLTextureType, MTLTextureUsage,
};

use crate::device::{Device, MAX_TEXTURE_SIZE};
use crate::queue::CommandBuffer;
use crate::texture::MtlTexture;

unsafe extern "C" {
    fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
}

const RTLD_LAZY: c_int = 0x1;
const RTLD_LOCAL: c_int = 0x4;

/// `MTLFXSpatialScalerColorProcessingMode`.
const PERCEPTUAL: isize = 0;
const LINEAR: isize = 1;

/// `MTLFXSpatialScalerDescriptor`, once MetalFX is loaded; `None` before macOS 13.
fn descriptor_class() -> Option<&'static AnyClass> {
    static CLASS: OnceLock<Option<&'static AnyClass>> = OnceLock::new();
    *CLASS.get_or_init(|| {
        // SAFETY: a C call with a constant path; the handle is kept for the process.
        let handle = unsafe {
            dlopen(
                c"/System/Library/Frameworks/MetalFX.framework/MetalFX".as_ptr(),
                RTLD_LAZY | RTLD_LOCAL,
            )
        };
        if handle.is_null() {
            return None;
        }
        AnyClass::get("MTLFXSpatialScalerDescriptor")
    })
}

/// Whether this device can run the spatial scaler.
pub fn supported(device: &Device) -> bool {
    let Some(class) = descriptor_class() else {
        return false;
    };
    // SAFETY: `+supportsDevice:` takes an MTLDevice and returns a BOOL (macOS 13+, the same
    // release as the class itself).
    unsafe { msg_send![class, supportsDevice: &*device.device] }
}

/// Why the presenter drew Sharp bilinear instead, each reported once per process.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Fallback {
    /// No MetalFX (macOS < 13) or the device does not support it.
    Unavailable,
    /// The picture already has at least the viewport's pixels.
    NotSmaller,
    /// MetalFX refused the texture format or the input's usage.
    Unsupported,
}

impl Fallback {
    fn message(self) -> &'static str {
        match self {
            Fallback::Unavailable => {
                "MetalFX is unavailable on this system (macOS 13 or later and a supported GPU)"
            }
            Fallback::NotSmaller => {
                "the picture is not smaller than the window (render scale at or above it)"
            }
            Fallback::Unsupported => "MetalFX does not accept the picture's texture format",
        }
    }
}

/// A scaler and its output texture, made for one input size, output size and format.
struct Scaler {
    key: (u32, u32, u32, u32, MTLPixelFormat),
    scaler: Retained<AnyObject>,
    output: Retained<MtlTexture>,
    input_usage: MTLTextureUsage,
}

/// The presenter thread's MetalFX state: the cached scaler and which fallbacks it reported.
#[derive(Default)]
pub struct Upscaler {
    cached: Option<Scaler>,
    /// The last key MetalFX refused, so it is not asked again every field.
    refused: Option<(u32, u32, u32, u32, MTLPixelFormat)>,
    available: Option<bool>,
    reported: Vec<Fallback>,
}

/// Objects the GPU uses until the command buffer completes.
pub type Keep = (Retained<AnyObject>, Retained<MtlTexture>);

impl Upscaler {
    /// Encodes `input` upscaled to `width` × `height` into `command`, before any encoder.
    /// Returns the upscaled texture and what must stay alive until the buffer completes, or
    /// `None` when the caller should draw `input` with Sharp bilinear (reported once).
    pub fn encode(
        &mut self,
        device: &Device,
        command: &CommandBuffer,
        input: &MtlTexture,
        width: u32,
        height: u32,
    ) -> Option<(Retained<MtlTexture>, Keep)> {
        match self.scale(device, command, input, width, height) {
            Ok(done) => Some(done),
            Err(fallback) => {
                if !self.reported.contains(&fallback) {
                    self.reported.push(fallback);
                    eprintln!(
                        "MetalFX Spatial: drawing Sharp bilinear instead: {}",
                        fallback.message()
                    );
                }
                None
            }
        }
    }

    fn scale(
        &mut self,
        device: &Device,
        command: &CommandBuffer,
        input: &MtlTexture,
        width: u32,
        height: u32,
    ) -> Result<(Retained<MtlTexture>, Keep), Fallback> {
        if !*self.available.get_or_insert_with(|| supported(device)) {
            return Err(Fallback::Unavailable);
        }
        let (in_w, in_h) = (input.width() as u32, input.height() as u32);
        if in_w > width
            || in_h > height
            || (in_w, in_h) == (width, height)
            || width > MAX_TEXTURE_SIZE
            || height > MAX_TEXTURE_SIZE
        {
            return Err(Fallback::NotSmaller);
        }
        let format = input.pixelFormat();
        let key = (in_w, in_h, width, height, format);
        if self.cached.as_ref().is_none_or(|s| s.key != key) {
            // A resize or scale change: the old scaler and output stay alive through the
            // command buffers that already use them (see `Keep`).
            self.cached = None;
            if self.refused == Some(key) {
                return Err(Fallback::Unsupported);
            }
            let Some(scaler) = new_scaler(device, key) else {
                self.refused = Some(key);
                return Err(Fallback::Unsupported);
            };
            self.cached = Some(scaler);
        }
        let s = self.cached.as_ref().expect("scaler just made");
        if !input.usage().contains(s.input_usage) {
            return Err(Fallback::Unsupported);
        }
        // SAFETY: setters of the scaler's documented properties with textures of the sizes
        // and format it was made for, then one encode on a buffer with no open encoder.
        unsafe {
            let scaler = &*s.scaler;
            let _: () = msg_send![scaler, setColorTexture: input];
            let _: () = msg_send![scaler, setOutputTexture: &*s.output];
            let _: () = msg_send![scaler, setInputContentWidth: in_w as usize];
            let _: () = msg_send![scaler, setInputContentHeight: in_h as usize];
            let _: () = msg_send![scaler, encodeToCommandBuffer: command];
        }
        Ok((s.output.clone(), (s.scaler.clone(), s.output.clone())))
    }
}

fn new_scaler(
    device: &Device,
    (in_w, in_h, width, height, format): (u32, u32, u32, u32, MTLPixelFormat),
) -> Option<Scaler> {
    let class = descriptor_class()?;
    // An sRGB view decodes on read, so MetalFX sees linear values; a UNORM picture holds
    // gamma-encoded ones.
    let mode = match format {
        MTLPixelFormat::RGBA8Unorm_sRGB | MTLPixelFormat::BGRA8Unorm_sRGB => LINEAR,
        _ => PERCEPTUAL,
    };
    // SAFETY: an alloc/init pair and property setters of MTLFXSpatialScalerDescriptor; the
    // `new` method returns a +1 scaler or nil (an unsupported format or size).
    let scaler: Option<Retained<AnyObject>> = unsafe {
        let desc: Retained<AnyObject> = msg_send_id![class, new];
        let _: () = msg_send![&*desc, setInputWidth: in_w as usize];
        let _: () = msg_send![&*desc, setInputHeight: in_h as usize];
        let _: () = msg_send![&*desc, setOutputWidth: width as usize];
        let _: () = msg_send![&*desc, setOutputHeight: height as usize];
        let _: () = msg_send![&*desc, setColorTextureFormat: format];
        let _: () = msg_send![&*desc, setOutputTextureFormat: format];
        let _: () = msg_send![&*desc, setColorProcessingMode: mode];
        msg_send_id![&*desc, newSpatialScalerWithDevice: &*device.device]
    };
    let scaler = scaler?;
    // SAFETY: plain property reads on the new scaler.
    let (input_usage, output_usage): (MTLTextureUsage, MTLTextureUsage) = unsafe {
        (
            msg_send![&*scaler, colorTextureUsage],
            msg_send![&*scaler, outputTextureUsage],
        )
    };
    // SAFETY: a plain allocation.
    let desc = unsafe { MTLTextureDescriptor::new() };
    desc.setTextureType(MTLTextureType::MTLTextureType2D);
    desc.setPixelFormat(format);
    // SAFETY: sizes checked against the device limit by the caller.
    unsafe {
        desc.setWidth(width as usize);
        desc.setHeight(height as usize);
    }
    desc.setStorageMode(MTLStorageMode::Private);
    desc.setUsage(output_usage | MTLTextureUsage::ShaderRead);
    let output = device.device.newTextureWithDescriptor(&desc)?;
    Some(Scaler {
        key: (in_w, in_h, width, height, format),
        scaler,
        output,
        input_usage,
    })
}

/// Keeps `keep` alive until `command` completes: the presenter's buffers are unretained.
pub fn keep_until_completed(command: &CommandBuffer, keep: Keep) {
    let keep = crate::Shared(keep);
    let handler = block2::RcBlock::new(
        move |_: std::ptr::NonNull<ProtocolObject<dyn objc2_metal::MTLCommandBuffer>>| {
            let _ = &keep;
        },
    );
    // SAFETY: Metal copies the block; the block owns its captured references.
    unsafe {
        objc2_metal::MTLCommandBuffer::addCompletedHandler(command, &*handler as *const _ as *mut _)
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::Format;
    use crate::texture::{Texture, TextureSpec};
    use objc2_metal::{MTLCommandBuffer as _, MTLCommandQueue as _};

    /// The GPU time of the MetalFX pass alone, from command buffer timestamps: a 640 × 528
    /// picture (1× scale) upscaled to a 1080p and a 4K viewport.
    #[test]
    #[ignore = "standalone GPU timing run"]
    fn metalfx_spatial_cost() {
        let device = Device::new().expect("Metal device");
        let input = Texture::new(
            &device,
            TextureSpec {
                width: 640,
                height: 528,
                levels: 1,
                samples: 1,
                format: Format::Rgba8,
                sampled: true,
                target: true,
                roles: 0,
            },
        )
        .expect("input texture");
        for (width, height) in [(1440, 1080), (1920, 1584), (2880, 2160)] {
            let mut upscaler = Upscaler::default();
            let mut ms = Vec::new();
            for i in 0..264 {
                let command = device.queue.commandBuffer().expect("command buffer");
                upscaler
                    .encode(&device, &command, &input.object, width, height)
                    .expect("MetalFX available");
                command.commit();
                // SAFETY: a wait on a committed buffer, then plain property reads.
                let seconds = unsafe {
                    command.waitUntilCompleted();
                    command.GPUEndTime() - command.GPUStartTime()
                };
                if i >= 64 {
                    ms.push(seconds * 1000.0);
                }
            }
            ms.sort_by(f64::total_cmp);
            println!(
                "MetalFX spatial 640x528 -> {width}x{height}: p50 {:.3} ms, p95 {:.3} ms, max {:.3} ms",
                ms[ms.len() / 2],
                ms[ms.len() * 95 / 100],
                ms[ms.len() - 1]
            );
        }
    }
}
