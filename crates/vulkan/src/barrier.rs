//! Image uses on one graphics queue and the barriers between them. Port of
//! `zig/vulkan/barrier.zig` without the `GENERAL` compatibility layout.

use ash::vk;

use crate::device::Device;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Use {
    #[default]
    Undefined,
    ColorAttachment,
    DepthAttachment,
    Sampled,
    TransferSource,
    TransferDest,
    Present,
}

#[derive(Clone, Copy)]
pub struct State {
    pub layout: vk::ImageLayout,
    pub stages: vk::PipelineStageFlags2,
    pub access: vk::AccessFlags2,
    pub write: bool,
}

impl Use {
    pub fn state(self) -> State {
        use vk::{AccessFlags2 as A, ImageLayout as L, PipelineStageFlags2 as S};
        let (layout, stages, access, write) = match self {
            Self::Undefined => (L::UNDEFINED, S::NONE, A::NONE, false),
            Self::Present => (L::PRESENT_SRC_KHR, S::NONE, A::NONE, false),
            Self::ColorAttachment => (
                L::COLOR_ATTACHMENT_OPTIMAL,
                S::COLOR_ATTACHMENT_OUTPUT,
                A::COLOR_ATTACHMENT_READ | A::COLOR_ATTACHMENT_WRITE,
                true,
            ),
            Self::DepthAttachment => (
                L::DEPTH_STENCIL_ATTACHMENT_OPTIMAL,
                S::EARLY_FRAGMENT_TESTS | S::LATE_FRAGMENT_TESTS,
                A::DEPTH_STENCIL_ATTACHMENT_READ | A::DEPTH_STENCIL_ATTACHMENT_WRITE,
                true,
            ),
            Self::Sampled => (
                L::SHADER_READ_ONLY_OPTIMAL,
                S::VERTEX_SHADER | S::FRAGMENT_SHADER,
                A::SHADER_SAMPLED_READ,
                false,
            ),
            Self::TransferSource => (
                L::TRANSFER_SRC_OPTIMAL,
                S::ALL_TRANSFER,
                A::TRANSFER_READ,
                false,
            ),
            Self::TransferDest => (
                L::TRANSFER_DST_OPTIMAL,
                S::ALL_TRANSFER,
                A::TRANSFER_WRITE,
                true,
            ),
        };
        State {
            layout,
            stages,
            access,
            write,
        }
    }
}

/// Records one image barrier from `from` to `to`, unless both are the same read-only use.
#[allow(clippy::too_many_arguments)]
pub fn transition(
    device: &Device,
    cmd: vk::CommandBuffer,
    image: vk::Image,
    aspect: vk::ImageAspectFlags,
    mip: u32,
    count: u32,
    from: Use,
    to: Use,
) {
    let source = from.state();
    if from == to && !source.write {
        return;
    }
    let dest = to.state();
    let barrier = [vk::ImageMemoryBarrier2::default()
        .src_stage_mask(source.stages)
        .src_access_mask(source.access)
        .dst_stage_mask(dest.stages)
        .dst_access_mask(dest.access)
        .old_layout(source.layout)
        .new_layout(dest.layout)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: aspect,
            base_mip_level: mip,
            level_count: count,
            base_array_layer: 0,
            layer_count: 1,
        })];
    device.cmd_pipeline_barrier2(
        cmd,
        &vk::DependencyInfo::default().image_memory_barriers(&barrier),
    );
}

/// Moves a just-acquired swapchain image from `UNDEFINED` to a transfer destination. The
/// barrier's first scope is `waited`, the stage at which the acquire semaphore is waited, so
/// the layout change is ordered after the presentation engine is done with the image.
pub fn swapchain_acquired(
    device: &Device,
    cmd: vk::CommandBuffer,
    image: vk::Image,
    aspect: vk::ImageAspectFlags,
    waited: vk::PipelineStageFlags2,
) {
    let dest = Use::TransferDest.state();
    let barrier = [vk::ImageMemoryBarrier2::default()
        .src_stage_mask(waited)
        .src_access_mask(vk::AccessFlags2::NONE)
        .dst_stage_mask(dest.stages)
        .dst_access_mask(dest.access)
        .old_layout(vk::ImageLayout::UNDEFINED)
        .new_layout(dest.layout)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: aspect,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        })];
    device.cmd_pipeline_barrier2(
        cmd,
        &vk::DependencyInfo::default().image_memory_barriers(&barrier),
    );
}

/// Makes a copy into a host-visible buffer visible to host reads (and orders a later copy
/// into the same buffer after it).
pub fn host_read(device: &Device, cmd: vk::CommandBuffer, buffer: vk::Buffer, size: u64) {
    let barrier = [vk::BufferMemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::COPY)
        .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
        .dst_stage_mask(vk::PipelineStageFlags2::HOST | vk::PipelineStageFlags2::COPY)
        .dst_access_mask(vk::AccessFlags2::HOST_READ | vk::AccessFlags2::TRANSFER_WRITE)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .buffer(buffer)
        .size(size)];
    device.cmd_pipeline_barrier2(
        cmd,
        &vk::DependencyInfo::default().buffer_memory_barriers(&barrier),
    );
}

/// The last use of every mip of one image, kept across submissions. The barrier's source
/// scope covers earlier commands on the same queue, including earlier submissions.
/// A 2D texture with `u32` dimensions has at most 32 mip levels.
#[derive(Clone, Copy, Debug, Default)]
pub struct Tracker {
    pub uses: [Use; 32],
}

impl Tracker {
    /// Moves mips `mip..mip + count` to `next`, one barrier per run of equal old uses.
    #[allow(clippy::too_many_arguments)]
    pub fn use_mips(
        &mut self,
        device: &Device,
        cmd: vk::CommandBuffer,
        image: vk::Image,
        aspect: vk::ImageAspectFlags,
        mip: u32,
        count: u32,
        next: Use,
    ) {
        assert!(
            count != 0
                && (mip as usize) < self.uses.len()
                && count as usize <= self.uses.len() - mip as usize,
            "Vulkan barrier: mip range exceeds tracker capacity"
        );
        let levels = &mut self.uses[mip as usize..(mip + count) as usize];
        let mut start = 0;
        while start < levels.len() {
            let old = levels[start];
            let mut end = start + 1;
            while end < levels.len() && levels[end] == old {
                end += 1;
            }
            transition(
                device,
                cmd,
                image,
                aspect,
                mip + start as u32,
                (end - start) as u32,
                old,
                next,
            );
            levels[start..end].fill(next);
            start = end;
        }
    }
}
