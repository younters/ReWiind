//! Native GPU tests: the platform's own back end (Metal on macOS, Vulkan elsewhere). Each
//! test makes its own device; tests skip when the machine has none.
#![allow(dead_code)]

/// The back end GPU tests draw with.
#[cfg(target_os = "macos")]
pub type Gfx = alchemii_metal::Metal;
#[cfg(not(target_os = "macos"))]
pub type Gfx = alchemii_vulkan::Vulkan;

/// A new device of the platform's back end, or `None` (the test skips) without one.
#[cfg(target_os = "macos")]
pub fn gfx() -> Option<Gfx> {
    let device = alchemii_metal::Device::new()?;
    alchemii_metal::Metal::new(device, alchemii_metal::Options::new(1, 1)).ok()
}

/// A new device of the platform's back end, or `None` (the test skips) without one.
/// Validation follows the build (`ALCHEMII_VULKAN_VALIDATION` overrides it).
#[cfg(not(target_os = "macos"))]
pub fn gfx() -> Option<Gfx> {
    let device = alchemii_vulkan::Device::new(&alchemii_vulkan::Options::for_build()).ok()?;
    Some(alchemii_vulkan::Vulkan::new(std::sync::Arc::new(device)))
}

/// Reads a whole single-sampled RGBA8/BGRA8 texture back as tightly packed rows.
pub fn read_texture<B: alchemii_gfx::Backend>(
    gfx: &B,
    texture: alchemii_gfx::Texture,
    [width, height]: [u32; 2],
) -> Vec<u8> {
    use alchemii_gfx::{Aspect, List, Read, ReadState, Rect};
    let pitch = (width * 4).next_multiple_of(u32::from(gfx.caps().copy_row_alignment));
    let slot = gfx.create_read_slot(pitch * height);
    let mut list = List::new();
    list.read(Read {
        texture,
        mip: 0,
        aspect: Aspect::All,
        rect: Rect::sized(width, height),
        slot,
        offset: 0,
        bytes_per_row: pitch,
    });
    gfx.wait(gfx.submit(&list));
    assert_eq!(gfx.read_state(slot), ReadState::Ready, "texture readback");
    let padded = gfx.take_read(slot);
    gfx.destroy_read_slot(slot);
    padded
        .chunks(pitch as usize)
        .take(height as usize)
        .flat_map(|row| row[..width as usize * 4].iter().copied())
        .collect()
}

/// Runs a future to completion on this thread (the back ends settle work as they are polled).
pub fn wait<T>(future: impl std::future::Future<Output = T>) -> T {
    use std::task::{Context, Poll, Waker};
    let mut future = std::pin::pin!(future);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(result) = future.as_mut().poll(&mut cx) {
            return result;
        }
        std::thread::yield_now();
    }
}
