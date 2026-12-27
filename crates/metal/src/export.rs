//! The export target (docs/rune-gui-rust.md, "Frames"): instead of a layer's drawable, the
//! presenter draws each presentation into one of a small ring of IOSurface-backed BGRA8
//! textures and hands the surface to a sink right after the command buffer is committed. The
//! command buffer signals the queue's shared event at the presentation serial, so the consumer
//! waits on the GPU, not the CPU. A slot is reused only after the consumer releases it.

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use objc2::encode::{Encode, Encoding, RefEncode};
use objc2::msg_send_id;
use objc2::rc::Retained;
use objc2_metal::{
    MTLPixelFormat, MTLSharedEvent, MTLStorageMode, MTLTextureDescriptor, MTLTextureType,
    MTLTextureUsage,
};

use crate::Serial;
use crate::device::Device;
use crate::queue::SharedEvent;
use crate::shared::Shared;
use crate::texture::MtlTexture;

#[repr(C)]
struct OpaqueSurface {
    _private: [u8; 0],
}

// SAFETY: `IOSurfaceRef` is a pointer to the opaque struct `__IOSurface`.
unsafe impl RefEncode for OpaqueSurface {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("__IOSurface", &[]));
}

#[repr(transparent)]
#[derive(Clone, Copy)]
struct SurfaceArg(*mut OpaqueSurface);

// SAFETY: a transparent wrapper around `IOSurfaceRef`.
unsafe impl Encode for SurfaceArg {
    const ENCODING: Encoding = Encoding::Pointer(&Encoding::Struct("__IOSurface", &[]));
}

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    fn IOSurfaceCreate(properties: *const c_void) -> *mut c_void;
    fn IOSurfaceLock(surface: *mut c_void, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceUnlock(surface: *mut c_void, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceGetBaseAddress(surface: *mut c_void) -> *mut c_void;
    fn IOSurfaceGetBytesPerRow(surface: *mut c_void) -> usize;
    static kIOSurfaceWidth: *const c_void;
    static kIOSurfaceHeight: *const c_void;
    static kIOSurfaceBytesPerElement: *const c_void;
    static kIOSurfacePixelFormat: *const c_void;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *const c_void);
    fn CFRetain(object: *const c_void) -> *const c_void;
    fn CFDictionaryCreateMutable(
        allocator: *const c_void,
        capacity: isize,
        keys: *const c_void,
        values: *const c_void,
    ) -> *mut c_void;
    fn CFDictionarySetValue(dictionary: *mut c_void, key: *const c_void, value: *const c_void);
    fn CFNumberCreate(allocator: *const c_void, kind: isize, value: *const c_void)
    -> *const c_void;
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;
}

const NUMBER_SINT32: isize = 3;
const LOCK_READ_ONLY: u32 = 1;
/// `'BGRA'`, kCVPixelFormatType_32BGRA.
const PIXEL_FORMAT_BGRA: i32 = 0x4247_5241;

/// One retained `IOSurfaceRef`.
pub struct IoSurface(*mut c_void);

// SAFETY: IOSurface retain and release are thread-safe; the pixels are written only by the GPU
// before the consumer is handed the surface and read only after the producer fence.
unsafe impl Send for IoSurface {}
// SAFETY: as above; shared references only read properties or lock for reading.
unsafe impl Sync for IoSurface {}

impl IoSurface {
    /// A new BGRA8 surface of `width` × `height` pixels.
    fn new(width: u32, height: u32) -> Option<IoSurface> {
        let number = |value: i32| {
            // SAFETY: CFNumberCreate copies the value it is given.
            unsafe { CFNumberCreate(std::ptr::null(), NUMBER_SINT32, (&raw const value).cast()) }
        };
        // SAFETY: plain CoreFoundation calls. The dictionary retains its keys and values,
        // so each number is released after it is set; the dictionary is released after
        // IOSurfaceCreate, which copies what it needs.
        unsafe {
            let dictionary = CFDictionaryCreateMutable(
                std::ptr::null(),
                4,
                (&raw const kCFTypeDictionaryKeyCallBacks).cast(),
                (&raw const kCFTypeDictionaryValueCallBacks).cast(),
            );
            if dictionary.is_null() {
                return None;
            }
            for (key, value) in [
                (kIOSurfaceWidth, width as i32),
                (kIOSurfaceHeight, height as i32),
                (kIOSurfaceBytesPerElement, 4),
                (kIOSurfacePixelFormat, PIXEL_FORMAT_BGRA),
            ] {
                let value = number(value);
                CFDictionarySetValue(dictionary, key, value);
                CFRelease(value);
            }
            let surface = IOSurfaceCreate(dictionary);
            CFRelease(dictionary);
            (!surface.is_null()).then_some(IoSurface(surface))
        }
    }

    /// The `IOSurfaceRef`, valid while `self` lives.
    pub fn as_ptr(&self) -> *mut c_void {
        self.0
    }

    /// The surface's rows (BGRA) and their pitch. Call only after the producer fence.
    pub fn read(&self) -> (Vec<u8>, usize) {
        // SAFETY: a read-only lock on a live surface; the copy happens while it is held.
        unsafe {
            IOSurfaceLock(self.0, LOCK_READ_ONLY, std::ptr::null_mut());
            let pitch = IOSurfaceGetBytesPerRow(self.0);
            let base = IOSurfaceGetBaseAddress(self.0).cast::<u8>();
            let length = pitch * self.height();
            let bytes = std::slice::from_raw_parts(base, length).to_vec();
            IOSurfaceUnlock(self.0, LOCK_READ_ONLY, std::ptr::null_mut());
            (bytes, pitch)
        }
    }

    fn height(&self) -> usize {
        #[link(name = "IOSurface", kind = "framework")]
        unsafe extern "C" {
            fn IOSurfaceGetHeight(surface: *mut c_void) -> usize;
        }
        // SAFETY: a property read on a live surface.
        unsafe { IOSurfaceGetHeight(self.0) }
    }
}

impl Clone for IoSurface {
    fn clone(&self) -> Self {
        // SAFETY: retains a live surface.
        unsafe { CFRetain(self.0) };
        IoSurface(self.0)
    }
}

impl Drop for IoSurface {
    fn drop(&mut self) {
        // SAFETY: releases the reference this value owns.
        unsafe { CFRelease(self.0) };
    }
}

/// One presentation drawn into an exported surface.
pub struct ExportedFrame {
    pub surface: IoSurface,
    pub width: u32,
    pub height: u32,
    /// The queue's shared event and the value it reaches once the picture is written.
    event: Shared<Retained<SharedEvent>>,
    pub value: Serial,
    busy: Arc<AtomicBool>,
}

impl ExportedFrame {
    /// The `id<MTLSharedEvent>` to wait on, valid while `self` lives.
    pub fn event_ptr(&self) -> *mut c_void {
        Retained::as_ptr(&self.event.0).cast_mut().cast()
    }

    /// Whether the GPU has written the picture.
    pub fn written(&self) -> bool {
        // SAFETY: a property read on a live shared event.
        unsafe { self.event.signaledValue() >= self.value }
    }

    /// Blocks until the GPU has written the picture.
    pub fn wait(&self) {
        while !self.written() {
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
    }

    /// A handle that returns the slot to the ring when the consumer is done with it.
    pub fn release(&self) -> Release {
        Release(self.busy.clone())
    }
}

/// Returns an exported slot to the ring once dropped or [`Release::now`] is called.
pub struct Release(Arc<AtomicBool>);

impl Release {
    pub fn now(self) {}
}

impl Drop for Release {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Receives exported frames on the presenter thread, right after each commit.
pub trait Sink: Send + Sync {
    fn frame(&self, frame: ExportedFrame);
}

struct Slot {
    surface: IoSurface,
    texture: Shared<Retained<MtlTexture>>,
    busy: Arc<AtomicBool>,
}

/// The presenter thread's ring of exported surfaces.
pub struct Ring {
    sink: Arc<dyn Sink>,
    size: (u32, u32),
    slots: Vec<Slot>,
}

/// Slots in flight before the presenter skips a presentation: one shown, one queued in the
/// consumer, one being drawn, one spare for a late release.
const SLOTS: usize = 4;

impl Ring {
    pub fn new(sink: Arc<dyn Sink>) -> Ring {
        Ring {
            sink,
            size: (0, 0),
            slots: Vec::new(),
        }
    }

    /// A free slot's texture of the given size, or `None` when every slot is still held.
    pub fn acquire(&mut self, device: &Device, width: u32, height: u32) -> Option<usize> {
        if self.size != (width, height) {
            self.size = (width, height);
            self.slots.clear();
        }
        if let Some(index) = self
            .slots
            .iter()
            .position(|slot| !slot.busy.load(Ordering::Acquire))
        {
            self.slots[index].busy.store(true, Ordering::Release);
            return Some(index);
        }
        if self.slots.len() >= SLOTS {
            return None;
        }
        let surface = IoSurface::new(width, height)?;
        let texture = surface_texture(device, &surface, width, height)?;
        self.slots.push(Slot {
            surface,
            texture: Shared(texture),
            busy: Arc::new(AtomicBool::new(true)),
        });
        Some(self.slots.len() - 1)
    }

    pub fn texture(&self, index: usize) -> Retained<MtlTexture> {
        self.slots[index].texture.0.clone()
    }

    /// Hands slot `index` to the sink; its picture is written when `event` reaches `value`.
    pub fn send(&self, index: usize, event: &Shared<Retained<SharedEvent>>, value: Serial) {
        let slot = &self.slots[index];
        self.sink.frame(ExportedFrame {
            surface: slot.surface.clone(),
            width: self.size.0,
            height: self.size.1,
            event: event.clone(),
            value,
            busy: slot.busy.clone(),
        });
    }

    /// Gives back a slot that was acquired but not drawn.
    pub fn abandon(&self, index: usize) {
        self.slots[index].busy.store(false, Ordering::Release);
    }
}

fn surface_texture(
    device: &Device,
    surface: &IoSurface,
    width: u32,
    height: u32,
) -> Option<Retained<MtlTexture>> {
    // SAFETY: a plain allocation and property writes.
    let desc = unsafe { MTLTextureDescriptor::new() };
    desc.setTextureType(MTLTextureType::MTLTextureType2D);
    desc.setPixelFormat(MTLPixelFormat::BGRA8Unorm);
    // SAFETY: the sizes are the presenter's canvas, checked against the device limit.
    unsafe {
        desc.setWidth(width as usize);
        desc.setHeight(height as usize);
    }
    desc.setStorageMode(MTLStorageMode::Shared);
    desc.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
    let raw = &*device.device;
    // SAFETY: `newTextureWithDescriptor:iosurface:plane:` takes a descriptor matching the
    // surface (BGRA8, its size), a live IOSurfaceRef and plane 0, and returns a retained
    // texture or nil. The texture retains the surface.
    unsafe {
        msg_send_id![
            raw,
            newTextureWithDescriptor: &*desc,
            iosurface: SurfaceArg(surface.0.cast()),
            plane: 0usize
        ]
    }
}
