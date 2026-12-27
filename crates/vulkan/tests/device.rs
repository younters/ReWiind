//! Foundations check: device with synchronization validation, sub-allocated memory, barrier
//! tracking across submissions, dynamic rendering, an upload and a read-back. Skips when no
//! Vulkan loader is installed.

use alchemii_vulkan::barrier::{self, Use};
use alchemii_vulkan::device::Validation;
use alchemii_vulkan::memory::Class;
use alchemii_vulkan::resource::{Buffer, Image, ImageDesc, ImageUsage};
use alchemii_vulkan::{Device, Error, Options, vk};

const W: u32 = 64;
const H: u32 = 32;

fn clear_pass(
    device: &Device,
    cmd: vk::CommandBuffer,
    image: &mut Image,
    view: vk::ImageView,
    load: vk::AttachmentLoadOp,
) {
    image.use_mips(device, cmd, 0, 1, Use::ColorAttachment);
    let attachments = [vk::RenderingAttachmentInfo::default()
        .image_view(view)
        .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
        .load_op(load)
        .store_op(vk::AttachmentStoreOp::STORE)
        .clear_value(vk::ClearValue {
            color: vk::ClearColorValue {
                float32: [0.2, 0.4, 0.6, 1.0],
            },
        })];
    let area = vk::Rect2D {
        offset: vk::Offset2D::default(),
        extent: vk::Extent2D {
            width: W,
            height: H,
        },
    };
    device.cmd_begin_rendering(
        cmd,
        &vk::RenderingInfo::default()
            .render_area(area)
            .layer_count(1)
            .color_attachments(&attachments),
    );
    device.cmd_end_rendering(cmd);
}

fn read_back(device: &Device, cmd: vk::CommandBuffer, image: &mut Image, read: &Buffer) {
    image.use_mips(device, cmd, 0, 1, Use::TransferSource);
    let region = vk::BufferImageCopy {
        buffer_offset: 0,
        buffer_row_length: 0,
        buffer_image_height: 0,
        image_subresource: image.layers_at(0),
        image_offset: vk::Offset3D::default(),
        image_extent: vk::Extent3D {
            width: W,
            height: H,
            depth: 1,
        },
    };
    // SAFETY: the image is in TRANSFER_SRC_OPTIMAL and the buffer holds W×H×4 bytes.
    unsafe {
        device.raw().cmd_copy_image_to_buffer(
            cmd,
            image.handle,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            read.handle,
            &[region],
        );
    }
    barrier::host_read(device, cmd, read.handle, read.size);
}

#[test]
fn foundations_round_trip_with_sync_validation() {
    let options = Options {
        validation: Validation::Required,
        synchronization_validation: true,
        ..Options::default()
    };
    let device = match Device::new(&options) {
        Ok(device) => device,
        Err(Error::LoaderNotFound | Error::NoDevice | Error::ValidationUnavailable) => {
            eprintln!("skipped: no Vulkan device with validation layers");
            return;
        }
        Err(error) => panic!("device: {error}"),
    };
    assert!(device.synchronization_validation_enabled());
    eprintln!(
        "device: {} (API {:#x})",
        device.name(),
        device.properties().api_version
    );

    let mut image = Image::new(
        &device,
        &ImageDesc {
            width: W,
            height: H,
            levels: 1,
            samples: 1,
            format: vk::Format::R8G8B8A8_UNORM,
            usage: ImageUsage {
                target: true,
                sampled: true,
                copy_source: true,
                copy_dest: true,
            },
        },
    )
    .expect("image");
    let view = image.view(&device, 0, 1).expect("view");
    let size = u64::from(W * H * 4);
    let mut upload = Buffer::new(
        &device,
        size,
        vk::BufferUsageFlags::TRANSFER_SRC,
        Class::Write,
    )
    .expect("upload");
    let read = Buffer::new(
        &device,
        size,
        vk::BufferUsageFlags::TRANSFER_DST,
        Class::Read,
    )
    .expect("read");
    let pool = device.create_command_pool(true).expect("pool");

    // Submission 1: clear by load op, then upload a 16×8 block at (8, 4).
    let (bx, by, bw, bh) = (8u32, 4u32, 16u32, 8u32);
    for (i, byte) in upload.bytes_mut()[..(bw * bh * 4) as usize]
        .iter_mut()
        .enumerate()
    {
        *byte = (i * 7 % 251) as u8;
    }
    upload
        .flush(&device, 0, u64::from(bw * bh * 4))
        .expect("flush");
    let cmd = device.begin_from_pool(pool).expect("begin");
    clear_pass(&device, cmd, &mut image, view, vk::AttachmentLoadOp::CLEAR);
    image.use_mips(&device, cmd, 0, 1, Use::TransferDest);
    let region = vk::BufferImageCopy {
        buffer_offset: 0,
        buffer_row_length: 0,
        buffer_image_height: 0,
        image_subresource: image.layers_at(0),
        image_offset: vk::Offset3D {
            x: bx as i32,
            y: by as i32,
            z: 0,
        },
        image_extent: vk::Extent3D {
            width: bw,
            height: bh,
            depth: 1,
        },
    };
    // SAFETY: the image is in TRANSFER_DST_OPTIMAL and the region lies inside it.
    unsafe {
        device.raw().cmd_copy_buffer_to_image(
            cmd,
            upload.handle,
            image.handle,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &[region],
        );
        device.raw().end_command_buffer(cmd).expect("end");
    }
    let first = device.submit(&[cmd], &[], &[]).expect("submit");

    // Submission 2: load what submission 1 left (the tracker carries the layout across), read.
    let cmd2 = device.begin_from_pool(pool).expect("begin");
    clear_pass(&device, cmd2, &mut image, view, vk::AttachmentLoadOp::LOAD);
    read_back(&device, cmd2, &mut image, &read);
    // SAFETY: recording is complete.
    unsafe { device.raw().end_command_buffer(cmd2).expect("end") };
    let second = device.submit(&[cmd2], &[], &[]).expect("submit");
    assert_eq!(second, first + 1);
    device.wait(second).expect("wait");
    assert!(device.completed().expect("completed") >= second);
    read.invalidate(&device, 0, size).expect("invalidate");

    let bytes = read.bytes();
    for y in 0..H {
        for x in 0..W {
            let at = ((y * W + x) * 4) as usize;
            let expected = if (bx..bx + bw).contains(&x) && (by..by + bh).contains(&y) {
                let i = (((y - by) * bw + (x - bx)) * 4) as usize;
                [i, i + 1, i + 2, i + 3].map(|i| (i * 7 % 251) as u8)
            } else {
                [51, 102, 153, 255]
            };
            assert_eq!(bytes[at..at + 4], expected, "pixel ({x}, {y})");
        }
    }

    // SAFETY: everything submitted has completed.
    unsafe {
        device.raw().destroy_command_pool(pool, None);
        device.raw().destroy_image_view(view, None);
    }
    image.destroy(&device);
    upload.destroy(&device);
    read.destroy(&device);
    assert_eq!(
        device.validation_messages(),
        0,
        "validation reported problems"
    );
}
