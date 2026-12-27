//! `VkSurfaceKHR` from `raw-window-handle` (no `ash-window`).
//!
//! Win32 → `VK_KHR_win32_surface`; Xlib, Xcb and Wayland → the matching `VK_KHR_*_surface`;
//! AppKit → `VK_EXT_metal_surface` on the view's layer, for MoltenVK development only (the
//! shipped macOS build draws with Metal). A view without a `CAMetalLayer` gets one, and the
//! surface must be made on the main thread. The window owner keeps the
//! layer's drawable size equal to the picture size (MoltenVK reports it as the current extent).

use std::ffi::CStr;

use ash::vk;
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};

use crate::device::Device;
use crate::{Error, Result};

/// The instance extensions a window on `display` needs. Pass them in
/// [`crate::Options::surface_extensions`].
pub fn instance_extensions(display: RawDisplayHandle) -> Result<Vec<&'static CStr>> {
    let platform = match display {
        RawDisplayHandle::Windows(_) => ash::khr::win32_surface::NAME,
        RawDisplayHandle::Xlib(_) => ash::khr::xlib_surface::NAME,
        RawDisplayHandle::Xcb(_) => ash::khr::xcb_surface::NAME,
        RawDisplayHandle::Wayland(_) => ash::khr::wayland_surface::NAME,
        RawDisplayHandle::AppKit(_) => ash::ext::metal_surface::NAME,
        _ => return Err(Error::Unsupported("window system")),
    };
    Ok(vec![ash::khr::surface::NAME, platform])
}

/// Creates a surface for `window`.
///
/// # Safety
///
/// The handles must name a live window and display that outlive the surface, and the device
/// must have been created with [`instance_extensions`] of the same display.
pub unsafe fn create(
    device: &Device,
    display: RawDisplayHandle,
    window: RawWindowHandle,
) -> Result<vk::SurfaceKHR> {
    let (entry, instance) = (device.entry(), device.instance());
    let created = match (display, window) {
        (RawDisplayHandle::Windows(_), RawWindowHandle::Win32(w)) => {
            let info = vk::Win32SurfaceCreateInfoKHR::default()
                .hwnd(w.hwnd.get())
                .hinstance(w.hinstance.map_or(0, |h| h.get()));
            // SAFETY: the caller guarantees a live window.
            unsafe {
                ash::khr::win32_surface::Instance::new(entry, instance)
                    .create_win32_surface(&info, None)
            }
        }
        (RawDisplayHandle::Xlib(d), RawWindowHandle::Xlib(w)) => {
            let display = d.display.ok_or(Error::Invalid("Xlib display"))?;
            let info = vk::XlibSurfaceCreateInfoKHR::default()
                .dpy(display.as_ptr().cast())
                .window(w.window);
            // SAFETY: the caller guarantees a live window and display.
            unsafe {
                ash::khr::xlib_surface::Instance::new(entry, instance)
                    .create_xlib_surface(&info, None)
            }
        }
        (RawDisplayHandle::Xcb(d), RawWindowHandle::Xcb(w)) => {
            let connection = d.connection.ok_or(Error::Invalid("XCB connection"))?;
            let info = vk::XcbSurfaceCreateInfoKHR::default()
                .connection(connection.as_ptr())
                .window(w.window.get());
            // SAFETY: the caller guarantees a live window and connection.
            unsafe {
                ash::khr::xcb_surface::Instance::new(entry, instance)
                    .create_xcb_surface(&info, None)
            }
        }
        (RawDisplayHandle::Wayland(d), RawWindowHandle::Wayland(w)) => {
            let info = vk::WaylandSurfaceCreateInfoKHR::default()
                .display(d.display.as_ptr())
                .surface(w.surface.as_ptr());
            // SAFETY: the caller guarantees a live surface and display.
            unsafe {
                ash::khr::wayland_surface::Instance::new(entry, instance)
                    .create_wayland_surface(&info, None)
            }
        }
        (RawDisplayHandle::AppKit(_), RawWindowHandle::AppKit(w)) => {
            // SAFETY: the caller guarantees a live view on the main thread.
            let layer = unsafe { appkit::metal_layer(w.ns_view.as_ptr()) };
            if layer.is_null() {
                return Err(Error::Unsupported("an NSView without a CAMetalLayer"));
            }
            let info = vk::MetalSurfaceCreateInfoEXT::default().layer(layer.cast());
            // SAFETY: as above; the view retains the layer.
            unsafe {
                ash::ext::metal_surface::Instance::new(entry, instance)
                    .create_metal_surface(&info, None)
            }
        }
        _ => return Err(Error::Unsupported("window system")),
    };
    device.check(created)
}

/// Destroys a surface whose swapchain is gone.
pub fn destroy(device: &Device, surface: vk::SurfaceKHR) {
    let loader = ash::khr::surface::Instance::new(device.entry(), device.instance());
    // SAFETY: the caller destroyed the swapchain first.
    unsafe { loader.destroy_surface(surface, None) };
}

/// Sets the `CAMetalLayer`'s `contentsScale` behind an AppKit view to the window's backing
/// scale, so MoltenVK's current extent (bounds × scale) equals the window's pixel size. Does
/// nothing for other window systems. Call it again when the window moves between displays.
///
/// # Safety
///
/// `window` must name a live window, used on the main thread.
pub unsafe fn set_backing_scale(window: RawWindowHandle, scale: f64) {
    if let RawWindowHandle::AppKit(w) = window {
        // SAFETY: the caller's guarantee.
        unsafe { appkit::set_contents_scale(w.ns_view.as_ptr(), scale) };
    }
}

/// The view's `CAMetalLayer` through the Objective-C runtime (no objc crate in this back end).
#[cfg(target_os = "macos")]
mod appkit {
    use std::ffi::{c_char, c_void};

    #[link(name = "objc")]
    unsafe extern "C" {
        fn sel_registerName(name: *const c_char) -> *const c_void;
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn objc_msgSend();
    }

    // The QuartzCore framework defines `CAMetalLayer`.
    #[link(name = "QuartzCore", kind = "framework")]
    unsafe extern "C" {}

    /// `objc_msgSend` cast to one method's signature, which is the only sound way to call it.
    macro_rules! send {
        ($receiver:expr, $selector:literal $(, $argument:expr => $kind:ty)* ; -> $result:ty) => {{
            type Method = unsafe extern "C" fn(*mut c_void, *const c_void $(, $kind)*) -> $result;
            let method: Method = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            method($receiver, sel_registerName($selector.as_ptr()) $(, $argument)*)
        }};
    }

    /// The view's `CAMetalLayer`, attaching a new one when its layer is anything else.
    ///
    /// # Safety
    ///
    /// `view` must be a live `NSView`, used on the main thread.
    pub unsafe fn metal_layer(view: *mut c_void) -> *mut c_void {
        // SAFETY: the caller's guarantee; each call matches the method's signature (`BOOL` is
        // one byte on both macOS architectures).
        unsafe {
            let class = objc_getClass(c"CAMetalLayer".as_ptr());
            if class.is_null() {
                return std::ptr::null_mut();
            }
            let current = layer(view);
            if !current.is_null()
                && send!(current, c"isKindOfClass:", class => *mut c_void; -> u8) != 0
            {
                return current;
            }
            // `+[CAMetalLayer layer]` is autoreleased; the view retains it in `setLayer:`.
            let fresh = send!(class, c"layer"; -> *mut c_void);
            send!(view, c"setWantsLayer:", 1u8 => u8; -> ());
            send!(view, c"setLayer:", fresh => *mut c_void; -> ());
            fresh
        }
    }

    /// `[view layer]`.
    ///
    /// # Safety
    ///
    /// `view` must be a live `NSView`, used on the main thread.
    unsafe fn layer(view: *mut c_void) -> *mut c_void {
        // SAFETY: the caller's guarantee; `-[NSView layer]` returns an object pointer.
        unsafe { send!(view, c"layer"; -> *mut c_void) }
    }

    /// Sets the view's Metal layer's `contentsScale`.
    ///
    /// # Safety
    ///
    /// As [`metal_layer`].
    pub unsafe fn set_contents_scale(view: *mut c_void, scale: f64) {
        // SAFETY: the caller's guarantee; `-[CALayer setContentsScale:]` takes one CGFloat.
        unsafe {
            let layer = metal_layer(view);
            if !layer.is_null() {
                send!(layer, c"setContentsScale:", scale => f64; -> ());
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod appkit {
    use std::ffi::c_void;

    /// No AppKit off macOS.
    pub unsafe fn metal_layer(_view: *mut c_void) -> *mut c_void {
        std::ptr::null_mut()
    }

    pub unsafe fn set_contents_scale(_view: *mut c_void, _scale: f64) {}
}
