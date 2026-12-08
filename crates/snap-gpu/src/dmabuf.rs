//! Linux 零拷贝：在 Vulkan 设备上开启 DMA-BUF 扩展。
//!
//! 解码：把解码器导出的线性 NV12 DMA-BUF 包装成 wgpu 的 NV12 纹理，合成器直接采样 Y、UV 平面，画面不经过内存。
//! 编码：在设备上分配可导出为 DMA-BUF 的缓冲，合成器把 NV12 写进去，编码器（VA-API）直接读取。
//!
//! 只处理两个平面在同一个 fd 里的情况；格式修饰符由调用方给出（解码端只协商线性 NV12）。
//! 尚未在实机验证：外部内存的队列族所有权转移与隐式同步依赖驱动行为（Mesa 下通常不需要）。
use crate::{context::Context, DmaBufNv12, GpuError};
use ash::vk;
use std::{
    ffi::CStr,
    os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
};
use wgpu::hal::api::Vulkan;

/// 导入 DMA-BUF 必需的设备扩展。
const REQUIRED: [&CStr; 3] = [ash::khr::external_memory_fd::NAME, ash::ext::external_memory_dma_buf::NAME, ash::ext::image_drm_format_modifier::NAME];

/// 用开启了 DMA-BUF 扩展的设备打开适配器；显卡不支持或失败时返回 None（调用方按普通方式创建设备）。
pub(crate) fn open_device(adapter: &wgpu::Adapter, descriptor: &wgpu::DeviceDescriptor<'_>) -> Option<(wgpu::Device, wgpu::Queue)> {
    // SAFETY: 只在设备创建参数里追加适配器支持的扩展，不关闭任何特性；打开的设备交给 wgpu 管理。
    unsafe {
        let opened = {
            let hal = adapter.as_hal::<Vulkan>()?;
            let capabilities = hal.physical_device_capabilities();
            if !REQUIRED.iter().all(|name| capabilities.supports_extension(name)) {
                log::info!("event=gpu.dmabuf_unavailable module=gpu reason=missing_extensions");
                return None;
            }
            // DRM 格式修饰符扩展依赖 image_format_list（Vulkan 1.2 起为核心）；支持时一并开启。
            let mut extensions: Vec<&'static CStr> = REQUIRED.to_vec();
            if capabilities.supports_extension(ash::khr::image_format_list::NAME) {
                extensions.push(ash::khr::image_format_list::NAME);
            }
            hal.open_with_callback(
                descriptor.required_features,
                &descriptor.required_limits,
                &descriptor.memory_hints,
                Some(Box::new(move |args: wgpu::hal::vulkan::CreateDeviceCallbackArgs<'_, '_, '_>| {
                    for name in extensions {
                        if !args.extensions.contains(&name) {
                            args.extensions.push(name);
                        }
                    }
                })),
            )
            .map_err(|error| log::info!("event=gpu.dmabuf_unavailable module=gpu reason={error:?}"))
            .ok()?
        };
        adapter
            .create_device_from_hal::<Vulkan>(opened, descriptor)
            .map_err(|error| log::info!("event=gpu.dmabuf_unavailable module=gpu reason={error:?}"))
            .ok()
    }
}

/// 把 DMA-BUF 导入为 `size`（偶数）的 wgpu NV12 纹理。不接管 `fd`（内部复制一份交给 Vulkan）；
/// 纹理释放时（wgpu 在 GPU 用完之后）销毁图像与内存。
pub(crate) fn import_nv12(ctx: &Context, buffer: DmaBufNv12, size: (u32, u32)) -> Result<wgpu::Texture, GpuError> {
    if !ctx.supports_dmabuf() || !ctx.device.features().contains(wgpu::Features::TEXTURE_FORMAT_NV12) {
        return Err("设备不能导入 DMA-BUF NV12。".into());
    }
    if size.0 == 0 || size.1 == 0 || size.0 % 2 != 0 || size.1 % 2 != 0 || buffer.fd < 0 {
        return Err("DMA-BUF 画面尺寸或 fd 无效。".into());
    }
    let native = |e: vk::Result| GpuError(format!("无法导入 DMA-BUF：{e}"));
    // SAFETY: 只在本设备上新建图像与导入的内存，并在 wgpu 释放纹理时销毁；fd 复制一份后交给 Vulkan。
    let (image, memory, raw) = unsafe {
        let device = ctx.device.as_hal::<Vulkan>().ok_or("合成设备不是 Vulkan。")?;
        let raw = device.raw_device().clone();
        let instance = device.shared_instance().raw_instance();
        let fd_ext = ash::khr::external_memory_fd::Device::new(instance, &raw);
        let layouts = buffer.planes.map(|(offset, stride)| vk::SubresourceLayout { offset, size: 0, row_pitch: stride, array_pitch: 0, depth_pitch: 0 });
        let mut modifier = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default().drm_format_modifier(buffer.modifier).plane_layouts(&layouts);
        let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        // wgpu 按平面建 R8 / RG8 视图，图像要允许改变视图格式。
        let formats = [vk::Format::G8_B8R8_2PLANE_420_UNORM, vk::Format::R8_UNORM, vk::Format::R8G8_UNORM];
        let mut format_list = vk::ImageFormatListCreateInfo::default().view_formats(&formats);
        let info = vk::ImageCreateInfo::default()
            .flags(vk::ImageCreateFlags::MUTABLE_FORMAT)
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk::Format::G8_B8R8_2PLANE_420_UNORM)
            .extent(vk::Extent3D { width: size.0, height: size.1, depth: 1 })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_SRC)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .push_next(&mut external)
            .push_next(&mut modifier)
            .push_next(&mut format_list);
        let image = raw.create_image(&info, None).map_err(native)?;
        let imported = (|| -> Result<vk::DeviceMemory, GpuError> {
            let requirements = raw.get_image_memory_requirements(image);
            let owned = BorrowedFd::borrow_raw(buffer.fd).try_clone_to_owned().map_err(|e| GpuError(format!("无法复制 DMA-BUF fd：{e}")))?;
            let mut properties = vk::MemoryFdPropertiesKHR::default();
            fd_ext.get_memory_fd_properties(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT, owned.as_raw_fd(), &mut properties).map_err(native)?;
            let bits = requirements.memory_type_bits & properties.memory_type_bits;
            let index = (0..32).find(|i| bits & (1 << i) != 0).ok_or("没有可导入 DMA-BUF 的内存类型。")?;
            let mut import = vk::ImportMemoryFdInfoKHR::default().handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT).fd(owned.as_raw_fd());
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
            let allocate = vk::MemoryAllocateInfo::default()
                .allocation_size(requirements.size)
                .memory_type_index(index)
                .push_next(&mut import)
                .push_next(&mut dedicated);
            let memory = raw.allocate_memory(&allocate, None).map_err(native)?;
            // 导入成功后 fd 归 Vulkan 所有，不能再关闭。
            std::mem::forget(owned);
            if let Err(error) = raw.bind_image_memory(image, memory, 0) {
                raw.free_memory(memory, None);
                return Err(native(error));
            }
            Ok(memory)
        })();
        match imported {
            Ok(memory) => (image, memory, raw),
            Err(error) => {
                raw.destroy_image(image, None);
                return Err(error);
            }
        }
    };
    let extent = wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 };
    let descriptor = wgpu::TextureDescriptor {
        label: Some("snap-gpu dmabuf nv12"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::NV12,
        usage: wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    };
    let hal_descriptor = wgpu::hal::TextureDescriptor {
        label: descriptor.label,
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: descriptor.dimension,
        format: descriptor.format,
        usage: wgpu::TextureUses::RESOURCE,
        memory_flags: wgpu::hal::MemoryFlags::empty(),
        view_formats: Vec::new(),
    };
    let destroy = {
        let raw = raw.clone();
        move || unsafe {
            raw.destroy_image(image, None);
            raw.free_memory(memory, None);
        }
    };
    // SAFETY: 图像按 descriptor 的格式与尺寸创建并已绑定内存，内容由解码器写好；释放回调在 wgpu 用完后销毁它。
    // 导入的图像处于 UNDEFINED 布局，对应 UNINITIALIZED 初始状态（外部内存的内容在驱动里不会被丢弃，未实机验证）。
    let texture = unsafe {
        let device = ctx.device.as_hal::<Vulkan>().ok_or("合成设备不是 Vulkan。")?;
        let hal = device.texture_from_raw(image, &hal_descriptor, Some(Box::new(destroy)), wgpu::hal::vulkan::TextureMemory::External);
        drop(device);
        ctx.device.create_texture_from_hal::<Vulkan>(hal, &descriptor, wgpu::TextureUses::UNINITIALIZED)
    };
    drop(raw);
    Ok(texture)
}

/// 在设备上分配 `len` 字节、可导出为 DMA-BUF 的缓冲（只作复制目标），返回 wgpu 缓冲与导出的 fd。
/// 缓冲与内存随 wgpu 缓冲释放；fd 是同一块内存的另一份引用，由调用方关闭，关闭前内存一直有效。
pub(crate) fn export_buffer(ctx: &Context, len: u64) -> Result<(wgpu::Buffer, OwnedFd), GpuError> {
    if !ctx.supports_dmabuf() || len == 0 {
        return Err("设备不能导出 DMA-BUF。".into());
    }
    let native = |e: vk::Result| GpuError(format!("无法分配可导出的显存：{e}"));
    // SAFETY: 只在本设备上新建缓冲与内存；成功后所有权交给 wgpu（from_raw_managed），失败时在这里销毁。
    let (buffer, memory, size, fd) = unsafe {
        let device = ctx.device.as_hal::<Vulkan>().ok_or("合成设备不是 Vulkan。")?;
        let raw = device.raw_device();
        let instance = device.shared_instance().raw_instance();
        let fd_ext = ash::khr::external_memory_fd::Device::new(instance, raw);
        let mut external = vk::ExternalMemoryBufferCreateInfo::default().handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let info = vk::BufferCreateInfo::default()
            .size(len)
            .usage(vk::BufferUsageFlags::TRANSFER_DST)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .push_next(&mut external);
        let buffer = raw.create_buffer(&info, None).map_err(native)?;
        let allocated = (|| -> Result<(vk::DeviceMemory, u64, OwnedFd), GpuError> {
            let requirements = raw.get_buffer_memory_requirements(buffer);
            let properties = instance.get_physical_device_memory_properties(device.raw_physical_device());
            let types = &properties.memory_types[..properties.memory_type_count as usize];
            let allowed = |i: usize| requirements.memory_type_bits & (1 << i) != 0;
            // 优先显存；集成显卡上所有类型都在同一块内存里。
            let index = (0..types.len())
                .find(|&i| allowed(i) && types[i].property_flags.contains(vk::MemoryPropertyFlags::DEVICE_LOCAL))
                .or_else(|| (0..types.len()).find(|&i| allowed(i)))
                .ok_or("没有可导出 DMA-BUF 的内存类型。")?;
            let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(buffer);
            let allocate = vk::MemoryAllocateInfo::default()
                .allocation_size(requirements.size)
                .memory_type_index(index as u32)
                .push_next(&mut export)
                .push_next(&mut dedicated);
            let memory = raw.allocate_memory(&allocate, None).map_err(native)?;
            let exported = raw.bind_buffer_memory(buffer, memory, 0).and_then(|()| {
                let info = vk::MemoryGetFdInfoKHR::default().memory(memory).handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
                fd_ext.get_memory_fd(&info)
            });
            match exported {
                Ok(fd) if fd >= 0 => Ok((memory, requirements.size, OwnedFd::from_raw_fd(fd))),
                Ok(_) => {
                    raw.free_memory(memory, None);
                    Err("驱动没有返回 DMA-BUF fd。".into())
                }
                Err(error) => {
                    raw.free_memory(memory, None);
                    Err(native(error))
                }
            }
        })();
        match allocated {
            Ok((memory, size, fd)) => (buffer, memory, size, fd),
            Err(error) => {
                raw.destroy_buffer(buffer, None);
                return Err(error);
            }
        }
    };
    let descriptor = wgpu::BufferDescriptor {
        label: Some("snap-gpu dmabuf export"),
        size: len,
        usage: wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    };
    // SAFETY: 缓冲按 descriptor 的大小创建并绑定了专属内存；wgpu 释放缓冲时一并销毁缓冲与内存。
    let wrapped = unsafe {
        let hal = wgpu::hal::vulkan::Buffer::from_raw_managed(buffer, memory, 0, size);
        ctx.device.create_buffer_from_hal::<Vulkan>(hal, &descriptor)
    };
    Ok((wrapped, fd))
}
