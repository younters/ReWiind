//! Loader, instance, physical device selection, logical device, queue and timeline serials.
//!
//! Port of `zig/vulkan/loader.zig` and `zig/vulkan/device.zig`. The device is shared between
//! the graphics thread and the presenter thread, so queue submission and presentation take one
//! lock that also hands out serials in submission order.

use std::ffi::{CStr, c_void};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use ash::vk;

use crate::memory::{Allocation, Allocator, Class, Dedicated};
use crate::{Error, Result};

/// Increases by one per queue submission. 0 means "nothing submitted". The queue runs
/// submissions in order, so a completed serial means every earlier one has completed.
pub type Serial = u64;

/// How long a refused allocation is asked for again, and how often. Drivers refuse by what the
/// whole system has free, and at a game's start the menu's window is about to give its memory back.
const MEMORY_WAIT: Duration = Duration::from_secs(2);
const MEMORY_RETRY: Duration = Duration::from_millis(50);

static ON_REFUSED: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// `tell` hears each time memory was refused, before the next try. It must not use this back
/// end. The first call counts.
pub fn on_refused(tell: fn()) {
    let _ = ON_REFUSED.set(tell);
}

/// Runs `make` until it does not run out of memory, for up to `wait`; `retry` comes between two
/// tries.
fn patiently<T>(
    wait: Duration,
    mut make: impl FnMut() -> Result<T>,
    mut retry: impl FnMut(),
) -> Result<T> {
    let mut since = None;
    loop {
        match make() {
            Err(Error::OutOfMemory) if since.get_or_insert_with(Instant::now).elapsed() < wait => {
                retry();
            }
            other => return other,
        }
    }
}

const VALIDATION_LAYER: &CStr = c"VK_LAYER_KHRONOS_validation";

/// Whether to load the Khronos validation layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Validation {
    /// No layer.
    #[default]
    Off,
    /// Load it when installed; run without it otherwise (debug builds).
    IfAvailable,
    /// Fail with [`Error::ValidationUnavailable`] when it is missing (gates).
    Required,
}

#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Instance extensions the window system needs (`surface::instance_extensions`).
    /// Non-empty also enables `VK_KHR_swapchain` on the device.
    pub surface_extensions: Vec<&'static CStr>,
    pub validation: Validation,
    /// Synchronization validation through `VkValidationFeaturesEXT`. Requires validation.
    pub synchronization_validation: bool,
}

impl Options {
    /// The default for this build: validation with synchronization checks in debug builds when
    /// the layer is installed, nothing in release builds. `ALCHEMII_VULKAN_VALIDATION=1`
    /// requires both in any build, `=0` turns them off.
    pub fn for_build() -> Self {
        match std::env::var("ALCHEMII_VULKAN_VALIDATION").as_deref() {
            Ok("1") => {
                return Self {
                    surface_extensions: Vec::new(),
                    validation: Validation::Required,
                    synchronization_validation: true,
                };
            }
            Ok("0") => return Self::default(),
            _ => {}
        }
        let debug = cfg!(debug_assertions);
        Self {
            surface_extensions: Vec::new(),
            validation: if debug {
                Validation::IfAvailable
            } else {
                Validation::Off
            },
            synchronization_validation: debug,
        }
    }
}

/// Device features the back end queried and enabled.
#[derive(Clone, Copy, Debug, Default)]
pub struct Features {
    pub logic_op: bool,
    pub dual_source_blend: bool,
    pub sample_rate_shading: bool,
    /// A zero vertex stride reads the same element for every vertex (always on Vulkan core;
    /// on portability devices only with `vertexAttributeAccessBeyondStride`).
    pub zero_vertex_stride: bool,
    /// `vkCmdSetDepthCompareOp` and `vkCmdSetDepthWriteEnable` exist (core 1.3).
    pub dynamic_depth: bool,
    /// `VK_KHR_push_descriptor` is offered (queried, not yet used).
    pub push_descriptors: bool,
    /// `robustBufferAccess` is on (debug builds only, when supported).
    pub robust_buffer_access: bool,
}

/// Validation messages seen by the debug messenger.
#[derive(Default)]
struct Messages {
    total: AtomicU32,
    errors: AtomicU32,
}

/// The KHR entry points of a portability device below 1.3, or the core ones.
enum Commands13 {
    Core,
    Khr {
        rendering: ash::khr::dynamic_rendering::Device,
        sync2: ash::khr::synchronization2::Device,
    },
}

struct Queue {
    handle: vk::Queue,
    submitted: Serial,
}

pub struct Device {
    entry: ash::Entry,
    instance: ash::Instance,
    debug: Option<(ash::ext::debug_utils::Instance, vk::DebugUtilsMessengerEXT)>,
    messages: Box<Messages>,
    physical: vk::PhysicalDevice,
    properties: vk::PhysicalDeviceProperties,
    memory_properties: vk::PhysicalDeviceMemoryProperties,
    device: ash::Device,
    commands: Commands13,
    queue: Mutex<Queue>,
    queue_family: u32,
    timeline: vk::Semaphore,
    features: Features,
    buffer_limit: u32,
    validation: bool,
    synchronization_validation: bool,
    lost: AtomicBool,
    pub(crate) memory: Mutex<Allocator>,
    // Dropped last: every function pointer above points into it.
    _library: libloading::Library,
}

// SAFETY: Vulkan handles may be used from any thread when externally synchronized. The queue
// is behind a mutex, the allocator is behind a mutex, and the remaining fields are immutable
// after creation or atomic.
unsafe impl Send for Device {}
// SAFETY: as above; shared references only reach externally synchronized state through locks.
unsafe impl Sync for Device {}

fn open_library() -> Result<libloading::Library> {
    let candidates: &[&str] = if cfg!(target_os = "macos") {
        &[
            "libvulkan.1.dylib",
            "/usr/local/lib/libvulkan.1.dylib",
            "/opt/homebrew/lib/libvulkan.1.dylib",
        ]
    } else if cfg!(target_os = "windows") {
        &["vulkan-1.dll"]
    } else {
        &["libvulkan.so.1"]
    };
    for path in candidates {
        // SAFETY: the Vulkan loader's initialisers only register its own state.
        if let Ok(library) = unsafe { libloading::Library::new(path) } {
            return Ok(library);
        }
    }
    Err(Error::LoaderNotFound)
}

fn has_extension(extensions: &[vk::ExtensionProperties], name: &CStr) -> bool {
    extensions
        .iter()
        .any(|e| e.extension_name_as_c_str() == Ok(name))
}

unsafe extern "system" fn messenger_callback(
    severity: vk::DebugUtilsMessageSeverityFlagsEXT,
    _: vk::DebugUtilsMessageTypeFlagsEXT,
    data: *const vk::DebugUtilsMessengerCallbackDataEXT<'_>,
    user: *mut c_void,
) -> vk::Bool32 {
    // SAFETY: `user` is the `Messages` box the device owns for the messenger's lifetime.
    let messages = unsafe { &*user.cast::<Messages>() };
    messages.total.fetch_add(1, Ordering::Relaxed);
    if severity.contains(vk::DebugUtilsMessageSeverityFlagsEXT::ERROR) {
        messages.errors.fetch_add(1, Ordering::Relaxed);
    }
    // SAFETY: the layer passes valid callback data with a NUL-terminated message.
    let text = unsafe { data.as_ref().and_then(|d| d.message_as_c_str()) };
    let text = text.map(CStr::to_string_lossy).unwrap_or_default();
    eprintln!("Vulkan validation: {text}");
    vk::FALSE
}

impl Device {
    pub fn new(options: &Options) -> Result<Self> {
        let library = open_library()?;
        // SAFETY: the symbol has the vkGetInstanceProcAddr signature in every Vulkan loader.
        let get_instance_proc_addr = unsafe {
            *library
                .get::<vk::PFN_vkGetInstanceProcAddr>(b"vkGetInstanceProcAddr\0")
                .map_err(|_| Error::MissingProcedure("vkGetInstanceProcAddr"))?
        };
        // SAFETY: the pointer comes from the loader that `library` keeps open for the device's life.
        let entry = unsafe {
            ash::Entry::from_static_fn(ash::StaticFn {
                get_instance_proc_addr,
            })
        };

        // SAFETY: plain query.
        let extensions = unsafe { entry.enumerate_instance_extension_properties(None)? };
        let portable = has_extension(&extensions, ash::khr::portability_enumeration::NAME);

        let mut layer = None;
        if options.validation != Validation::Off {
            // SAFETY: plain query.
            let layers = unsafe { entry.enumerate_instance_layer_properties()? };
            let present = layers
                .iter()
                .any(|l| l.layer_name_as_c_str() == Ok(VALIDATION_LAYER));
            let debug_utils = has_extension(&extensions, ash::ext::debug_utils::NAME);
            if present && debug_utils {
                layer = Some(VALIDATION_LAYER);
            } else if options.validation == Validation::Required {
                eprintln!(
                    "Vulkan validation not run: Khronos validation layer or VK_EXT_debug_utils unavailable"
                );
                return Err(Error::ValidationUnavailable);
            }
        }
        let mut sync_validation = false;
        if let Some(name) = layer.filter(|_| options.synchronization_validation) {
            // SAFETY: plain query of the layer's own extensions.
            let layer_extensions =
                unsafe { entry.enumerate_instance_extension_properties(Some(name))? };
            if has_extension(&layer_extensions, ash::ext::validation_features::NAME) {
                sync_validation = true;
            } else if options.validation == Validation::Required {
                return Err(Error::Unsupported("synchronization validation"));
            }
        }

        let mut instance_extensions: Vec<*const std::ffi::c_char> = Vec::new();
        for name in &options.surface_extensions {
            if !has_extension(&extensions, name) {
                return Err(Error::Unsupported("window-system surface extension"));
            }
            instance_extensions.push(name.as_ptr());
        }
        if portable {
            instance_extensions.push(ash::khr::portability_enumeration::NAME.as_ptr());
        }
        if layer.is_some() {
            instance_extensions.push(ash::ext::debug_utils::NAME.as_ptr());
        }
        if sync_validation {
            instance_extensions.push(ash::ext::validation_features::NAME.as_ptr());
        }

        let messages = Box::<Messages>::default();
        let mut messenger_info = vk::DebugUtilsMessengerCreateInfoEXT::default()
            .message_severity(
                vk::DebugUtilsMessageSeverityFlagsEXT::WARNING
                    | vk::DebugUtilsMessageSeverityFlagsEXT::ERROR,
            )
            .message_type(
                vk::DebugUtilsMessageTypeFlagsEXT::GENERAL
                    | vk::DebugUtilsMessageTypeFlagsEXT::VALIDATION
                    | vk::DebugUtilsMessageTypeFlagsEXT::PERFORMANCE,
            )
            .pfn_user_callback(Some(messenger_callback))
            .user_data(std::ptr::from_ref::<Messages>(&messages).cast_mut().cast());
        let enables = [vk::ValidationFeatureEnableEXT::SYNCHRONIZATION_VALIDATION];
        let mut validation_features =
            vk::ValidationFeaturesEXT::default().enabled_validation_features(&enables);
        let application = vk::ApplicationInfo::default()
            .application_name(c"Alchemii")
            .api_version(vk::API_VERSION_1_3);
        let layers: Vec<*const std::ffi::c_char> = layer.iter().map(|name| name.as_ptr()).collect();
        let mut instance_info = vk::InstanceCreateInfo::default()
            .application_info(&application)
            .enabled_layer_names(&layers)
            .enabled_extension_names(&instance_extensions);
        if portable {
            instance_info = instance_info.flags(vk::InstanceCreateFlags::ENUMERATE_PORTABILITY_KHR);
        }
        if layer.is_some() {
            instance_info = instance_info.push_next(&mut messenger_info);
        }
        if sync_validation {
            instance_info = instance_info.push_next(&mut validation_features);
        }
        // SAFETY: every pointer in `instance_info` refers to locals that outlive the call.
        let instance = unsafe { entry.create_instance(&instance_info, None)? };
        let guard = InstanceGuard(&instance);

        let debug = if layer.is_some() {
            let loader = ash::ext::debug_utils::Instance::new(&entry, &instance);
            messenger_info.p_next = std::ptr::null();
            // SAFETY: the callback's user data is the boxed `Messages`, which the device owns.
            let messenger = unsafe { loader.create_debug_utils_messenger(&messenger_info, None)? };
            Some((loader, messenger))
        } else {
            None
        };
        let debug_guard = MessengerGuard(debug.as_ref());

        let (physical, properties, queue_family) = select(&instance, portable)?;

        // SAFETY: plain query.
        let device_extensions =
            unsafe { instance.enumerate_device_extension_properties(physical)? };
        let subset = has_extension(&device_extensions, ash::khr::portability_subset::NAME);
        let portability_khr = properties.api_version < vk::API_VERSION_1_3;
        let mut enabled: Vec<*const std::ffi::c_char> = Vec::new();
        if !options.surface_extensions.is_empty() {
            if !has_extension(&device_extensions, ash::khr::swapchain::NAME) {
                return Err(Error::Unsupported("VK_KHR_swapchain"));
            }
            enabled.push(ash::khr::swapchain::NAME.as_ptr());
        }
        if subset {
            enabled.push(ash::khr::portability_subset::NAME.as_ptr());
        }
        if portability_khr {
            if !subset {
                return Err(Error::Unsupported("Vulkan 1.3"));
            }
            for name in [
                ash::khr::dynamic_rendering::NAME,
                ash::khr::synchronization2::NAME,
            ] {
                if !has_extension(&device_extensions, name) {
                    return Err(Error::Unsupported("Vulkan 1.3"));
                }
                enabled.push(name.as_ptr());
            }
        }
        let push_descriptors = has_extension(&device_extensions, ash::khr::push_descriptor::NAME);

        let mut portability = vk::PhysicalDevicePortabilitySubsetFeaturesKHR::default();
        let mut dynamic = vk::PhysicalDeviceDynamicRenderingFeatures::default();
        let mut synchronization = vk::PhysicalDeviceSynchronization2Features::default();
        let mut timeline_features = vk::PhysicalDeviceTimelineSemaphoreFeatures::default();
        let mut supported = vk::PhysicalDeviceFeatures2::default()
            .push_next(&mut timeline_features)
            .push_next(&mut synchronization)
            .push_next(&mut dynamic);
        if subset {
            supported = supported.push_next(&mut portability);
        }
        // SAFETY: the chain holds only feature structures this device version knows.
        unsafe { instance.get_physical_device_features2(physical, &mut supported) };
        let supported = supported.features;
        if timeline_features.timeline_semaphore == 0
            || synchronization.synchronization2 == 0
            || dynamic.dynamic_rendering == 0
        {
            return Err(Error::Unsupported(
                "dynamic rendering, synchronization2 or timeline semaphores",
            ));
        }
        // The architecture doc asks for robust buffer access in debug builds only.
        let robust = cfg!(debug_assertions) && supported.robust_buffer_access != 0;
        let features = vk::PhysicalDeviceFeatures {
            robust_buffer_access: vk::Bool32::from(robust),
            logic_op: supported.logic_op,
            dual_src_blend: supported.dual_src_blend,
            sample_rate_shading: supported.sample_rate_shading,
            ..Default::default()
        };
        let mut requested_portability = vk::PhysicalDevicePortabilitySubsetFeaturesKHR::default()
            .vertex_attribute_access_beyond_stride(
                portability.vertex_attribute_access_beyond_stride != 0,
            )
            .shader_sample_rate_interpolation_functions(
                portability.shader_sample_rate_interpolation_functions != 0,
            );
        let mut want_timeline =
            vk::PhysicalDeviceTimelineSemaphoreFeatures::default().timeline_semaphore(true);
        let mut want_sync2 =
            vk::PhysicalDeviceSynchronization2Features::default().synchronization2(true);
        let mut want_rendering =
            vk::PhysicalDeviceDynamicRenderingFeatures::default().dynamic_rendering(true);
        let priorities = [1.0f32];
        let queues = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(queue_family)
            .queue_priorities(&priorities)];
        let mut device_info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queues)
            .enabled_extension_names(&enabled)
            .enabled_features(&features)
            .push_next(&mut want_timeline)
            .push_next(&mut want_sync2)
            .push_next(&mut want_rendering);
        if subset {
            device_info = device_info.push_next(&mut requested_portability);
        }
        // SAFETY: every pointer in `device_info` refers to locals that outlive the call.
        let device = unsafe { instance.create_device(physical, &device_info, None)? };
        let commands = if portability_khr {
            Commands13::Khr {
                rendering: ash::khr::dynamic_rendering::Device::new(&instance, &device),
                sync2: ash::khr::synchronization2::Device::new(&instance, &device),
            }
        } else {
            Commands13::Core
        };
        // SAFETY: the family and index were requested in `device_info`.
        let queue = unsafe { device.get_device_queue(queue_family, 0) };
        let mut timeline_type = vk::SemaphoreTypeCreateInfo::default()
            .semaphore_type(vk::SemaphoreType::TIMELINE)
            .initial_value(0);
        // SAFETY: timeline semaphores are enabled above.
        let timeline = unsafe {
            device.create_semaphore(
                &vk::SemaphoreCreateInfo::default().push_next(&mut timeline_type),
                None,
            )
        };
        let timeline = match timeline {
            Ok(timeline) => timeline,
            Err(code) => {
                // SAFETY: nothing was created from the device yet.
                unsafe { device.destroy_device(None) };
                return Err(code.into());
            }
        };

        // SAFETY: plain queries.
        let memory_properties = unsafe { instance.get_physical_device_memory_properties(physical) };
        let mut maintenance = vk::PhysicalDeviceMaintenance3Properties::default();
        let mut properties2 = vk::PhysicalDeviceProperties2::default().push_next(&mut maintenance);
        // SAFETY: maintenance3 properties are core since 1.1.
        unsafe { instance.get_physical_device_properties2(physical, &mut properties2) };
        let host_heap = memory_properties
            .memory_types_as_slice()
            .iter()
            .filter(|t| {
                t.property_flags
                    .contains(vk::MemoryPropertyFlags::HOST_VISIBLE)
            })
            .map(|t| memory_properties.memory_heaps[t.heap_index as usize].size)
            .max()
            .unwrap_or(0);
        let buffer_limit = maintenance
            .max_memory_allocation_size
            .min(host_heap)
            .min(u64::from(u32::MAX)) as u32;

        let validation = debug.is_some();
        std::mem::forget(debug_guard);
        std::mem::forget(guard);
        let result = Self {
            entry,
            instance,
            debug,
            messages,
            physical,
            properties,
            memory_properties,
            device,
            commands,
            queue: Mutex::new(Queue {
                handle: queue,
                submitted: 0,
            }),
            queue_family,
            timeline,
            features: Features {
                logic_op: features.logic_op != 0,
                dual_source_blend: features.dual_src_blend != 0,
                sample_rate_shading: features.sample_rate_shading != 0,
                zero_vertex_stride: !subset
                    || requested_portability.vertex_attribute_access_beyond_stride != 0,
                dynamic_depth: !portability_khr,
                push_descriptors,
                robust_buffer_access: robust,
            },
            buffer_limit,
            validation,
            synchronization_validation: sync_validation,
            lost: AtomicBool::new(false),
            memory: Mutex::new(Allocator::default()),
            _library: library,
        };
        if validation {
            eprintln!("Vulkan validation layer: enabled");
        }
        if sync_validation {
            eprintln!("Vulkan synchronization validation: enabled");
        }
        Ok(result)
    }

    pub fn raw(&self) -> &ash::Device {
        &self.device
    }

    pub fn instance(&self) -> &ash::Instance {
        &self.instance
    }

    pub fn entry(&self) -> &ash::Entry {
        &self.entry
    }

    pub fn physical(&self) -> vk::PhysicalDevice {
        self.physical
    }

    pub fn properties(&self) -> &vk::PhysicalDeviceProperties {
        &self.properties
    }

    pub fn limits(&self) -> &vk::PhysicalDeviceLimits {
        &self.properties.limits
    }

    pub fn memory_properties(&self) -> &vk::PhysicalDeviceMemoryProperties {
        &self.memory_properties
    }

    pub fn features(&self) -> Features {
        self.features
    }

    pub fn queue_family(&self) -> u32 {
        self.queue_family
    }

    pub fn timeline(&self) -> vk::Semaphore {
        self.timeline
    }

    /// The largest buffer the back end creates (host-visible heap and allocation limits).
    pub fn buffer_limit(&self) -> u32 {
        self.buffer_limit
    }

    pub fn name(&self) -> String {
        let name = self
            .properties
            .device_name_as_c_str()
            .map(CStr::to_string_lossy)
            .unwrap_or_default();
        if name.is_empty() {
            "Unknown".to_owned()
        } else {
            name.into_owned()
        }
    }

    /// The device memory this device holds now (leak checks).
    pub fn memory_usage(&self) -> crate::memory::MemoryUsage {
        self.memory
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .usage()
    }

    pub fn validation_enabled(&self) -> bool {
        self.validation
    }

    pub fn synchronization_validation_enabled(&self) -> bool {
        self.synchronization_validation
    }

    /// Warnings and errors the validation layer reported so far.
    pub fn validation_messages(&self) -> u32 {
        self.messages.total.load(Ordering::Relaxed)
    }

    pub fn validation_errors(&self) -> u32 {
        self.messages.errors.load(Ordering::Relaxed)
    }

    pub fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    /// Maps a Vulkan result, remembering device loss.
    pub fn check<T>(&self, value: ash::prelude::VkResult<T>) -> Result<T> {
        value.map_err(|code| {
            if code == vk::Result::ERROR_DEVICE_LOST {
                self.lost.store(true, Ordering::Relaxed);
            }
            Error::from(code)
        })
    }

    /// Runs `make`, and again for a while when it runs out of memory.
    pub(crate) fn patiently<T>(&self, make: impl FnMut() -> Result<T>) -> Result<T> {
        patiently(MEMORY_WAIT, make, || {
            if let Some(tell) = ON_REFUSED.get() {
                tell();
            }
            self.memory
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .trim(self);
            // Without the lock: another thread may have memory to give back.
            std::thread::sleep(MEMORY_RETRY);
        })
    }

    /// Memory for a resource, waiting for some when there is none.
    pub(crate) fn allocate(
        &self,
        requirements: vk::MemoryRequirements,
        class: Class,
        dedicated: Dedicated,
    ) -> Result<Allocation> {
        self.patiently(|| {
            self.memory
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .allocate(self, requirements, class, dedicated)
        })
    }

    pub fn create_command_pool(&self, transient: bool) -> Result<vk::CommandPool> {
        let flags = if transient {
            vk::CommandPoolCreateFlags::TRANSIENT
        } else {
            vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER
        };
        let info = vk::CommandPoolCreateInfo::default()
            .flags(flags)
            .queue_family_index(self.queue_family);
        // SAFETY: the family belongs to this device.
        self.patiently(|| self.check(unsafe { self.device.create_command_pool(&info, None) }))
    }

    /// Allocates one primary command buffer from `pool` and begins it for one submission.
    pub fn begin_from_pool(&self, pool: vk::CommandPool) -> Result<vk::CommandBuffer> {
        let info = vk::CommandBufferAllocateInfo::default()
            .command_pool(pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        // SAFETY: the pool was created from this device and is used by one thread.
        let cmd = self.check(unsafe { self.device.allocate_command_buffers(&info) })?[0];
        self.begin(cmd).inspect_err(|_| {
            // SAFETY: the buffer is not recording or pending.
            unsafe { self.device.free_command_buffers(pool, &[cmd]) };
        })?;
        Ok(cmd)
    }

    /// Begins a reset or new command buffer for one submission.
    pub fn begin(&self, cmd: vk::CommandBuffer) -> Result<()> {
        let info = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        // SAFETY: the caller owns `cmd`, which is not pending.
        self.check(unsafe { self.device.begin_command_buffer(cmd, &info) })
    }

    pub fn cmd_begin_rendering(&self, cmd: vk::CommandBuffer, info: &vk::RenderingInfo<'_>) {
        match &self.commands {
            // SAFETY: the caller records into a command buffer it owns, with valid attachments.
            Commands13::Core => unsafe { self.device.cmd_begin_rendering(cmd, info) },
            // SAFETY: as above, through the KHR entry point of a 1.2 portability device.
            Commands13::Khr { rendering, .. } => unsafe {
                rendering.cmd_begin_rendering(cmd, info)
            },
        }
    }

    pub fn cmd_end_rendering(&self, cmd: vk::CommandBuffer) {
        match &self.commands {
            // SAFETY: the caller began rendering in `cmd`.
            Commands13::Core => unsafe { self.device.cmd_end_rendering(cmd) },
            // SAFETY: as above.
            Commands13::Khr { rendering, .. } => unsafe { rendering.cmd_end_rendering(cmd) },
        }
    }

    pub fn cmd_pipeline_barrier2(&self, cmd: vk::CommandBuffer, info: &vk::DependencyInfo<'_>) {
        match &self.commands {
            // SAFETY: the caller records into a command buffer it owns, outside rendering.
            Commands13::Core => unsafe { self.device.cmd_pipeline_barrier2(cmd, info) },
            // SAFETY: as above.
            Commands13::Khr { sync2, .. } => unsafe { sync2.cmd_pipeline_barrier2(cmd, info) },
        }
    }

    /// Sets the depth compare and write of a pipeline made with dynamic depth state.
    pub fn cmd_set_depth(&self, cmd: vk::CommandBuffer, compare: vk::CompareOp, write: bool) {
        assert!(
            self.features.dynamic_depth,
            "dynamic depth state needs Vulkan 1.3"
        );
        // SAFETY: core 1.3 entry points, present because the device is 1.3.
        unsafe {
            self.device.cmd_set_depth_compare_op(cmd, compare);
            self.device.cmd_set_depth_write_enable(cmd, write);
        }
    }

    /// Submits command buffers that signal the next serial on the timeline, plus `signals`,
    /// after `waits`. Serials are handed out under the queue lock, in submission order.
    pub fn submit(
        &self,
        commands: &[vk::CommandBuffer],
        waits: &[vk::SemaphoreSubmitInfo<'_>],
        signals: &[vk::SemaphoreSubmitInfo<'_>],
    ) -> Result<Serial> {
        if self.is_lost() {
            return Err(Error::DeviceLost);
        }
        let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let serial = queue.submitted + 1;
        let infos: Vec<_> = commands
            .iter()
            .map(|&cmd| {
                vk::CommandBufferSubmitInfo::default()
                    .command_buffer(cmd)
                    .device_mask(1)
            })
            .collect();
        let mut all_signals = Vec::with_capacity(signals.len() + 1);
        all_signals.extend_from_slice(signals);
        all_signals.push(
            vk::SemaphoreSubmitInfo::default()
                .semaphore(self.timeline)
                .value(serial)
                .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS),
        );
        let submit = vk::SubmitInfo2::default()
            .wait_semaphore_infos(waits)
            .command_buffer_infos(&infos)
            .signal_semaphore_infos(&all_signals);
        let result = match &self.commands {
            // SAFETY: the queue is externally synchronized by the lock; the command buffers
            // have ended recording and the semaphores belong to this device.
            Commands13::Core => unsafe {
                self.device
                    .queue_submit2(queue.handle, &[submit], vk::Fence::null())
            },
            // SAFETY: as above.
            Commands13::Khr { sync2, .. } => unsafe {
                sync2.queue_submit2(queue.handle, &[submit], vk::Fence::null())
            },
        };
        self.check(result)?;
        queue.submitted = serial;
        Ok(serial)
    }

    /// Presents under the queue lock (`vkQueuePresentKHR` needs the queue externally synchronized).
    pub fn queue_present(
        &self,
        swapchain: &ash::khr::swapchain::Device,
        info: &vk::PresentInfoKHR<'_>,
    ) -> ash::prelude::VkResult<bool> {
        let queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: the queue is synchronized by the lock; the caller's semaphores and swapchain
        // belong to this device.
        unsafe { swapchain.queue_present(queue.handle, info) }
    }

    /// The last serial handed out.
    pub fn submitted(&self) -> Serial {
        self.queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .submitted
    }

    /// The newest completed serial.
    pub fn completed(&self) -> Result<Serial> {
        // SAFETY: the timeline semaphore belongs to this device.
        self.check(unsafe { self.device.get_semaphore_counter_value(self.timeline) })
    }

    /// Blocks until `serial` has completed.
    pub fn wait(&self, serial: Serial) -> Result<()> {
        if serial == 0 {
            return Ok(());
        }
        if serial > self.submitted() {
            return Err(Error::Invalid(
                "waiting for a serial that was never submitted",
            ));
        }
        let semaphores = [self.timeline];
        let values = [serial];
        let info = vk::SemaphoreWaitInfo::default()
            .semaphores(&semaphores)
            .values(&values);
        // SAFETY: the semaphore belongs to this device and the value has been submitted.
        self.check(unsafe { self.device.wait_semaphores(&info, u64::MAX) })
    }

    pub fn wait_idle(&self) {
        let _queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: holding the queue lock keeps other threads from submitting meanwhile.
        let _ = unsafe { self.device.device_wait_idle() };
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        self.wait_idle();
        self.memory
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .shutdown(&self.device);
        // SAFETY: the device is idle and every object created from it is gone, except the
        // timeline semaphore destroyed here; the messenger and instance go last.
        unsafe {
            self.device.destroy_semaphore(self.timeline, None);
            self.device.destroy_device(None);
            if let Some((loader, messenger)) = &self.debug {
                loader.destroy_debug_utils_messenger(*messenger, None);
            }
            self.instance.destroy_instance(None);
        }
    }
}

/// Picks the first device with the minimum API version and a graphics queue, as the Zig code
/// does. Portability devices on macOS may report 1.2 and provide the rest through extensions.
fn select(
    instance: &ash::Instance,
    portable: bool,
) -> Result<(vk::PhysicalDevice, vk::PhysicalDeviceProperties, u32)> {
    let minimum = if cfg!(target_os = "macos") && portable {
        vk::API_VERSION_1_2
    } else {
        vk::API_VERSION_1_3
    };
    // SAFETY: plain queries.
    let physicals = unsafe { instance.enumerate_physical_devices()? };
    for physical in physicals {
        // SAFETY: plain query on an enumerated device.
        let properties = unsafe { instance.get_physical_device_properties(physical) };
        if properties.api_version < minimum {
            continue;
        }
        // SAFETY: plain query on an enumerated device.
        let families = unsafe { instance.get_physical_device_queue_family_properties(physical) };
        if let Some(family) = families
            .iter()
            .position(|f| f.queue_count != 0 && f.queue_flags.contains(vk::QueueFlags::GRAPHICS))
        {
            return Ok((physical, properties, family as u32));
        }
    }
    Err(Error::NoDevice)
}

/// Destroys the instance when construction fails part way.
struct InstanceGuard<'a>(&'a ash::Instance);

impl Drop for InstanceGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: only reached on an error path, before any child object outlives it (the
        // messenger guard drops first, being declared later).
        unsafe { self.0.destroy_instance(None) };
    }
}

struct MessengerGuard<'a>(
    Option<&'a (ash::ext::debug_utils::Instance, vk::DebugUtilsMessengerEXT)>,
);

impl Drop for MessengerGuard<'_> {
    fn drop(&mut self) {
        if let Some((loader, messenger)) = self.0 {
            // SAFETY: only reached on an error path; the messenger belongs to the instance.
            unsafe { loader.destroy_debug_utils_messenger(*messenger, None) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_refused_allocation_is_tried_again_and_not_for_ever() {
        let long = Duration::from_secs(60);
        let (mut left, mut waits) = (3, 0);
        let made = patiently(
            long,
            || {
                left -= 1;
                if left == 0 {
                    Ok(7)
                } else {
                    Err(Error::OutOfMemory)
                }
            },
            || waits += 1,
        );
        assert!(matches!(made, Ok(7)));
        assert_eq!(waits, 2);
        let lost = patiently(long, || Err::<(), _>(Error::DeviceLost), || unreachable!());
        assert!(matches!(lost, Err(Error::DeviceLost)));
        let never = patiently(
            Duration::ZERO,
            || Err::<(), _>(Error::OutOfMemory),
            || unreachable!(),
        );
        assert!(matches!(never, Err(Error::OutOfMemory)));
    }
}
