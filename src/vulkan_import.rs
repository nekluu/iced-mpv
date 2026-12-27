use crate::dmabuf_egl::PublishedDmabufFrame;
use ash::vk;
use std::os::fd::AsRawFd;

/// Imports an exported linear DMA-BUF file descriptor directly into a Vulkan `VkImage`
/// backed by external memory and wraps it into a `wgpu::Texture` with zero CPU copies.
pub fn import_dmabuf_texture(
    device: &wgpu::Device,
    frame: &PublishedDmabufFrame,
    srgb: bool,
) -> Result<wgpu::Texture, &'static str> {
    if frame.offset != 0 {
        return Err("non-zero plane offset unsupported for linear VkImage");
    }

    let dup_fd = unsafe { libc::dup(frame.dmabuf_fd.as_raw_fd()) };
    if dup_fd < 0 {
        return Err("dup(dmabuf_fd) failed");
    }

    let wgpu_fmt = if srgb {
        wgpu::TextureFormat::Rgba8UnormSrgb
    } else {
        wgpu::TextureFormat::Rgba8Unorm
    };

    let hal_tex = {
        let Some(hal_dev) = (unsafe { device.as_hal::<wgpu_hal::api::Vulkan>() }) else {
            unsafe {
                libc::close(dup_fd);
            }
            return Err("wgpu device backend is not Vulkan");
        };

        let exts = hal_dev.enabled_device_extensions();
        if !exts.contains(&ash::khr::external_memory_fd::NAME)
            || !exts.contains(&ash::ext::external_memory_dma_buf::NAME)
        {
            unsafe {
                libc::close(dup_fd);
            }
            return Err("Vulkan device missing external_memory_dma_buf");
        }

        let vk_inst = hal_dev.shared_instance().raw_instance();
        let raw_dev = hal_dev.raw_device();
        let ext_fd = ash::khr::external_memory_fd::Device::new(vk_inst, raw_dev);

        let mut ext_img = vk::ExternalMemoryImageCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let vk_fmt = if srgb {
            vk::Format::R8G8B8A8_SRGB
        } else {
            vk::Format::R8G8B8A8_UNORM
        };

        let img_info = vk::ImageCreateInfo::default()
            .push_next(&mut ext_img)
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk_fmt)
            .extent(vk::Extent3D {
                width: frame.width,
                height: frame.height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::LINEAR)
            .usage(vk::ImageUsageFlags::SAMPLED)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);

        let Ok(vk_img) = (unsafe { raw_dev.create_image(&img_info, None) }) else {
            unsafe {
                libc::close(dup_fd);
            }
            return Err("vkCreateImage failed");
        };

        let sub = unsafe {
            raw_dev.get_image_subresource_layout(
                vk_img,
                vk::ImageSubresource {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    array_layer: 0,
                },
            )
        };
        if sub.row_pitch != frame.stride as u64 {
            unsafe {
                raw_dev.destroy_image(vk_img, None);
                libc::close(dup_fd);
            }
            return Err("VkImage linear row_pitch does not match GBM BO stride");
        }

        let mem_reqs = unsafe { raw_dev.get_image_memory_requirements(vk_img) };
        let mut fd_props = vk::MemoryFdPropertiesKHR::default();
        if unsafe {
            ext_fd.get_memory_fd_properties(
                vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
                dup_fd,
                &mut fd_props,
            )
        }
        .is_err()
        {
            unsafe {
                raw_dev.destroy_image(vk_img, None);
                libc::close(dup_fd);
            }
            return Err("vkGetMemoryFdPropertiesKHR failed");
        }

        let bits = mem_reqs.memory_type_bits & fd_props.memory_type_bits;
        if bits == 0 {
            unsafe {
                raw_dev.destroy_image(vk_img, None);
                libc::close(dup_fd);
            }
            return Err("no compatible Vulkan memory type for DMA-BUF");
        }

        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(vk_img);
        let mut import_fd = vk::ImportMemoryFdInfoKHR::default()
            .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)
            .fd(dup_fd);
        let alloc_info = vk::MemoryAllocateInfo::default()
            .push_next(&mut dedicated)
            .push_next(&mut import_fd)
            .allocation_size(mem_reqs.size)
            .memory_type_index(bits.trailing_zeros());

        let Ok(vk_mem) = (unsafe { raw_dev.allocate_memory(&alloc_info, None) }) else {
            unsafe {
                raw_dev.destroy_image(vk_img, None);
                libc::close(dup_fd);
            }
            return Err("vkAllocateMemory(DMA_BUF_EXT) failed");
        };
        // Per VK_KHR_external_memory_fd spec, Vulkan now owns `dup_fd`; do not close it.

        if unsafe { raw_dev.bind_image_memory(vk_img, vk_mem, 0) }.is_err() {
            unsafe {
                raw_dev.destroy_image(vk_img, None);
                raw_dev.free_memory(vk_mem, None);
            }
            return Err("vkBindImageMemory failed");
        }

        let raw_dev_cl = raw_dev.clone();
        let hal_desc = wgpu_hal::TextureDescriptor {
            label: Some("iced-mpv-dmabuf"),
            size: wgpu::Extent3d {
                width: frame.width,
                height: frame.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu_fmt,
            usage: wgpu_types::TextureUses::RESOURCE,
            memory_flags: wgpu_hal::MemoryFlags::empty(),
            view_formats: Vec::new(),
        };

        unsafe {
            hal_dev.texture_from_raw(
                vk_img,
                &hal_desc,
                Some(Box::new(move || {
                    raw_dev_cl.destroy_image(vk_img, None);
                    raw_dev_cl.free_memory(vk_mem, None);
                })),
            )
        }
    };

    let wgpu_tex = unsafe {
        device.create_texture_from_hal::<wgpu_hal::api::Vulkan>(
            hal_tex,
            &wgpu::TextureDescriptor {
                label: Some("iced-mpv-dmabuf"),
                size: wgpu::Extent3d {
                    width: frame.width,
                    height: frame.height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu_fmt,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
        )
    };

    Ok(wgpu_tex)
}
