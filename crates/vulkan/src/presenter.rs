//! Swapchain, acquire and present. Port of `zig/gfx/vulkan/presenter.zig`.
//!
//! The window layer owns the window; the presenter owns the surface and swapchain. Two
//! presentations may be pending. Acquire semaphores follow the submitting slot; present
//! semaphores follow the swapchain image until it is acquired again. The finished picture is
//! copied into the swapchain image (BGRA8, transfer destination) in a small command buffer
//! that signals the device timeline, so the picture's owner can tell when it may be reused.

use std::sync::Arc;

use ash::vk;
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};

use crate::barrier::{self, Use};
use crate::device::{Device, Serial};
use crate::resource::Image;
use crate::{Error, Result, surface};

#[derive(Default)]
struct Slot {
    acquired: vk::Semaphore,
    cmd: vk::CommandBuffer,
    serial: Serial,
}

/// The longest a waiting [`Presenter::acquire`] blocks for a swapchain image.
pub const ACQUIRE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(250);

pub struct Presenter {
    device: Arc<Device>,
    surface_api: ash::khr::surface::Instance,
    swapchain_api: ash::khr::swapchain::Device,
    display: RawDisplayHandle,
    window: RawWindowHandle,
    surface: vk::SurfaceKHR,
    chain: vk::SwapchainKHR,
    images: Vec<vk::Image>,
    rendered: Vec<vk::Semaphore>,
    pool: vk::CommandPool,
    slots: [Slot; 2],
    next: usize,
    size: [u32; 2],
    index: u32,
    stale: bool,
    vsync: bool,
    /// Block in `acquire` for a free slot and image instead of skipping the field.
    wait: bool,
}

// SAFETY: the raw window handles are only used to recreate the surface, on the thread that
// owns the presenter; Vulkan handles are externally synchronized by that ownership.
unsafe impl Send for Presenter {}

impl Presenter {
    /// Attaches to a window. The device must have been created with
    /// [`surface::instance_extensions`] for `display`.
    ///
    /// # Safety
    ///
    /// The handles must stay valid until the presenter is dropped (see [`surface::create`]).
    pub unsafe fn new(
        device: Arc<Device>,
        display: RawDisplayHandle,
        window: RawWindowHandle,
    ) -> Result<Self> {
        let surface_api = ash::khr::surface::Instance::new(device.entry(), device.instance());
        let swapchain_api = ash::khr::swapchain::Device::new(device.instance(), device.raw());
        let pool = device.create_command_pool(false)?;
        let mut presenter = Self {
            device,
            surface_api,
            swapchain_api,
            display,
            window,
            surface: vk::SurfaceKHR::null(),
            chain: vk::SwapchainKHR::null(),
            images: Vec::new(),
            rendered: Vec::new(),
            pool,
            slots: Default::default(),
            next: 0,
            size: [0, 0],
            index: 0,
            stale: false,
            vsync: true,
            wait: false,
        };
        presenter.connect()?;
        Ok(presenter)
    }

    /// With `on`, [`Presenter::acquire`] waits for the older slot's copy and for a swapchain
    /// image (up to [`ACQUIRE_TIMEOUT`]) instead of returning false at once: the desktop window
    /// paces on the display, the replay tools never block.
    pub fn set_wait(&mut self, on: bool) {
        self.wait = on;
    }

    pub fn set_vsync(&mut self, on: bool) {
        if on != self.vsync {
            self.stale = true;
        }
        self.vsync = on;
    }

    fn connect(&mut self) -> Result<()> {
        let device = &self.device;
        // SAFETY: the constructor's caller guarantees live handles.
        let surface = unsafe { surface::create(device, self.display, self.window)? };
        let check = || -> Result<()> {
            // SAFETY: plain queries on this device's surface.
            let supported = device.check(unsafe {
                self.surface_api.get_physical_device_surface_support(
                    device.physical(),
                    device.queue_family(),
                    surface,
                )
            })?;
            if !supported {
                return Err(Error::Unsupported("presentation from the graphics queue"));
            }
            // SAFETY: as above.
            let formats = device.check(unsafe {
                self.surface_api
                    .get_physical_device_surface_formats(device.physical(), surface)
            })?;
            let usable = formats.iter().any(|f| {
                matches!(f.format, vk::Format::B8G8R8A8_UNORM | vk::Format::UNDEFINED)
                    && f.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR
            });
            if usable {
                Ok(())
            } else {
                Err(Error::Unsupported("a BGRA8 surface format"))
            }
        };
        if let Err(error) = check() {
            surface::destroy(device, surface);
            return Err(error);
        }
        self.surface = surface;
        Ok(())
    }

    fn release_slot(&mut self, which: usize) {
        let slot = &mut self.slots[which];
        if slot.cmd != vk::CommandBuffer::null() {
            // SAFETY: the slot's serial has completed (checked by the callers).
            unsafe {
                self.device
                    .raw()
                    .free_command_buffers(self.pool, &[slot.cmd])
            };
            slot.cmd = vk::CommandBuffer::null();
        }
    }

    fn reset(&mut self) {
        if self.chain == vk::SwapchainKHR::null() {
            return;
        }
        self.device.wait_idle();
        let raw = self.device.raw().clone();
        for which in 0..self.slots.len() {
            self.release_slot(which);
            let slot = &mut self.slots[which];
            if slot.acquired != vk::Semaphore::null() {
                // SAFETY: the device is idle.
                unsafe { raw.destroy_semaphore(slot.acquired, None) };
            }
            *slot = Slot::default();
        }
        for semaphore in self.rendered.drain(..) {
            // SAFETY: the device is idle.
            unsafe { raw.destroy_semaphore(semaphore, None) };
        }
        self.images.clear();
        // SAFETY: the device is idle and no image of the chain is in use.
        unsafe { self.swapchain_api.destroy_swapchain(self.chain, None) };
        self.chain = vk::SwapchainKHR::null();
        self.stale = false;
    }

    fn detach(&mut self) {
        self.reset();
        if self.surface != vk::SurfaceKHR::null() {
            surface::destroy(&self.device, self.surface);
            self.surface = vk::SurfaceKHR::null();
        }
    }

    fn semaphore(&self) -> Result<vk::Semaphore> {
        // SAFETY: a plain binary semaphore.
        self.device.check(unsafe {
            self.device
                .raw()
                .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
        })
    }

    fn mode(&self) -> Result<vk::PresentModeKHR> {
        if self.vsync {
            return Ok(vk::PresentModeKHR::FIFO);
        }
        // SAFETY: plain query.
        let modes = self.device.check(unsafe {
            self.surface_api
                .get_physical_device_surface_present_modes(self.device.physical(), self.surface)
        })?;
        Ok([vk::PresentModeKHR::IMMEDIATE, vk::PresentModeKHR::MAILBOX]
            .into_iter()
            .find(|m| modes.contains(m))
            .unwrap_or(vk::PresentModeKHR::FIFO))
    }

    fn configure(&mut self, requested: [u32; 2]) -> Result<bool> {
        self.reset();
        if self.surface == vk::SurfaceKHR::null() {
            self.connect()?;
        }
        // SAFETY: plain query.
        let caps = unsafe {
            self.surface_api
                .get_physical_device_surface_capabilities(self.device.physical(), self.surface)
        };
        let caps = match caps {
            Err(vk::Result::ERROR_SURFACE_LOST_KHR) => {
                self.detach();
                return Ok(false);
            }
            other => self.device.check(other)?,
        };
        if !caps
            .supported_usage_flags
            .contains(vk::ImageUsageFlags::TRANSFER_DST)
            || caps.supported_composite_alpha.is_empty()
        {
            return Err(Error::Unsupported("a transfer-destination swapchain"));
        }
        if caps.current_extent.width != u32::MAX
            && (caps.current_extent.width != requested[0]
                || caps.current_extent.height != requested[1])
        {
            return Ok(false);
        }
        if requested[0] < caps.min_image_extent.width
            || requested[0] > caps.max_image_extent.width
            || requested[1] < caps.min_image_extent.height
            || requested[1] > caps.max_image_extent.height
        {
            return Ok(false);
        }
        let wanted = caps.min_image_count.saturating_add(1);
        let count = if caps.max_image_count == 0 {
            wanted
        } else {
            wanted.min(caps.max_image_count)
        };
        let alpha = caps.supported_composite_alpha.as_raw();
        let info = vk::SwapchainCreateInfoKHR::default()
            .surface(self.surface)
            .min_image_count(count)
            .image_format(vk::Format::B8G8R8A8_UNORM)
            .image_color_space(vk::ColorSpaceKHR::SRGB_NONLINEAR)
            .image_extent(vk::Extent2D {
                width: requested[0],
                height: requested[1],
            })
            .image_array_layers(1)
            .image_usage(vk::ImageUsageFlags::TRANSFER_DST)
            .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
            .pre_transform(caps.current_transform)
            .composite_alpha(vk::CompositeAlphaFlagsKHR::from_raw(
                alpha & alpha.wrapping_neg(),
            ))
            .present_mode(self.mode()?)
            .clipped(true);
        // SAFETY: the surface belongs to this device's instance and has no swapchain.
        let created = unsafe { self.swapchain_api.create_swapchain(&info, None) };
        self.chain = match created {
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => return Ok(false),
            Err(vk::Result::ERROR_SURFACE_LOST_KHR) => {
                self.detach();
                return Ok(false);
            }
            other => self.device.check(other)?,
        };
        let setup = (|| -> Result<()> {
            // SAFETY: the chain was just created.
            self.images = self
                .device
                .check(unsafe { self.swapchain_api.get_swapchain_images(self.chain) })?;
            for _ in 0..self.images.len() {
                let semaphore = self.semaphore()?;
                self.rendered.push(semaphore);
            }
            for which in 0..self.slots.len() {
                self.slots[which].acquired = self.semaphore()?;
            }
            Ok(())
        })();
        if let Err(error) = setup {
            self.reset();
            return Err(error);
        }
        self.size = requested;
        Ok(true)
    }

    /// Acquires the next swapchain image for a picture of `requested` pixels. False means
    /// "skip this field": the surface is resizing, out of date, or the slot is still busy.
    pub fn acquire(&mut self, requested: [u32; 2]) -> Result<bool> {
        if (self.chain == vk::SwapchainKHR::null() || self.stale || self.size != requested)
            && !self.configure(requested)?
        {
            return Ok(false);
        }
        if self.wait {
            self.device.wait(self.slots[self.next].serial)?;
        }
        if self.slots[self.next].serial > self.device.completed()? {
            return Ok(false);
        }
        self.release_slot(self.next);
        let acquired = self.slots[self.next].acquired;
        let timeout = if self.wait {
            ACQUIRE_TIMEOUT.as_nanos() as u64
        } else {
            0
        };
        // SAFETY: the semaphore is unsignalled: its previous wait was submitted with the slot,
        // whose serial has completed.
        let status = unsafe {
            self.swapchain_api
                .acquire_next_image(self.chain, timeout, acquired, vk::Fence::null())
        };
        match status {
            Ok((index, suboptimal)) => {
                self.stale |= suboptimal;
                self.index = index;
            }
            Err(vk::Result::NOT_READY | vk::Result::TIMEOUT) => return Ok(false),
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                self.stale = true;
                return Ok(false);
            }
            Err(vk::Result::ERROR_SURFACE_LOST_KHR) => {
                self.detach();
                return Ok(false);
            }
            Err(code) => {
                return Err(self
                    .device
                    .check::<()>(Err(code))
                    .expect_err("error result"));
            }
        }
        if self.index as usize >= self.rendered.len() {
            return Err(Error::Invalid("swapchain image index"));
        }
        Ok(true)
    }

    /// Copies `source` (BGRA8, the acquired size, single-sampled) into the acquired image and
    /// presents it. Returns the serial after which `source` may be written or destroyed.
    pub fn present(&mut self, source: &mut Image) -> Result<Serial> {
        let result = self.present_inner(source);
        if result.is_err() {
            self.stale = true;
        }
        result
    }

    fn present_inner(&mut self, source: &mut Image) -> Result<Serial> {
        if source.format != vk::Format::B8G8R8A8_UNORM
            || source.samples != 1
            || source.width != self.size[0]
            || source.height != self.size[1]
            || !source.usage.copy_source
        {
            return Err(Error::Invalid(
                "presented picture must be a BGRA8 copy source of the surface size",
            ));
        }
        let device = Arc::clone(&self.device);
        let cmd = device.begin_from_pool(self.pool)?;
        let dest = self.images[self.index as usize];
        let aspect = vk::ImageAspectFlags::COLOR;
        source.use_mips(&device, cmd, 0, 1, Use::TransferSource);
        // The acquire semaphore is waited at the transfer stage: the layout change starts there,
        // so it runs after the presentation engine's read (zig/gfx/vulkan/presenter.zig started
        // it at no stage, a write-after-read hazard under synchronization validation).
        barrier::swapchain_acquired(
            &device,
            cmd,
            dest,
            aspect,
            vk::PipelineStageFlags2::ALL_TRANSFER,
        );
        let layers = vk::ImageSubresourceLayers {
            aspect_mask: aspect,
            mip_level: 0,
            base_array_layer: 0,
            layer_count: 1,
        };
        let region = vk::ImageCopy {
            src_subresource: layers,
            src_offset: vk::Offset3D::default(),
            dst_subresource: layers,
            dst_offset: vk::Offset3D::default(),
            extent: vk::Extent3D {
                width: self.size[0],
                height: self.size[1],
                depth: 1,
            },
        };
        // SAFETY: both images are in transfer layouts after the barriers above.
        unsafe {
            device.raw().cmd_copy_image(
                cmd,
                source.handle,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                dest,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[region],
            );
        }
        barrier::transition(
            &device,
            cmd,
            dest,
            aspect,
            0,
            1,
            Use::TransferDest,
            Use::Present,
        );
        // SAFETY: recording is complete.
        let ended = device.check(unsafe { device.raw().end_command_buffer(cmd) });
        let slot_index = self.next;
        let rendered = self.rendered[self.index as usize];
        let submitted = ended.and_then(|()| {
            let waits = [vk::SemaphoreSubmitInfo::default()
                .semaphore(self.slots[slot_index].acquired)
                .stage_mask(vk::PipelineStageFlags2::ALL_TRANSFER)];
            let signals = [vk::SemaphoreSubmitInfo::default()
                .semaphore(rendered)
                .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
            device.submit(&[cmd], &waits, &signals)
        });
        let serial = match submitted {
            Ok(serial) => serial,
            Err(error) => {
                // SAFETY: the buffer was never submitted.
                unsafe { device.raw().free_command_buffers(self.pool, &[cmd]) };
                return Err(error);
            }
        };
        let slot = &mut self.slots[slot_index];
        slot.cmd = cmd;
        slot.serial = serial;
        self.next = (self.next + 1) % self.slots.len();
        let semaphores = [rendered];
        let chains = [self.chain];
        let indices = [self.index];
        let info = vk::PresentInfoKHR::default()
            .wait_semaphores(&semaphores)
            .swapchains(&chains)
            .image_indices(&indices);
        match device.queue_present(&self.swapchain_api, &info) {
            Ok(suboptimal) => self.stale |= suboptimal,
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => self.stale = true,
            Err(vk::Result::ERROR_SURFACE_LOST_KHR) => self.detach(),
            Err(code) => device.check::<()>(Err(code))?,
        }
        Ok(serial)
    }
}

impl Drop for Presenter {
    fn drop(&mut self) {
        self.detach();
        // SAFETY: `detach` waited for the device when a chain existed; otherwise no command
        // buffer from the pool was ever submitted without completing (slots wait on serials).
        unsafe {
            self.device.wait_idle();
            self.device.raw().destroy_command_pool(self.pool, None);
        }
    }
}
