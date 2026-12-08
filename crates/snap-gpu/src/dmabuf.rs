//! Linux 零拷贝：在 Vulkan 设备上开启 DMA-BUF 扩展。
//!
//! 解码：把解码器导出的线性 NV12 DMA-BUF 包装成 wgpu 的 NV12 纹理，合成器直接采样 Y、UV 平面，画面不经过内存。
//! 编码：在设备上分配可导出为 DMA-BUF 的缓冲，合成器把 NV12 写进去，编码器（VA-API）直接读取。
//!
//! 只处理两个平面在同一个 fd 里的情况；格式修饰符由调用方给出（解码端只协商线性 NV12）。
//!
//! 同步：Vulkan 不会自动等 DMA-BUF 上的隐式栅栏，也不会给它挂栅栏，所以两端都显式等待：
//! 采样解码器的缓冲之前等它的写栅栏（[`wait_fences`]，解码器写完）；编码端在合成器写完（`finish` 等 GPU）
//! 之后才交出缓冲，复用一块缓冲之前等全部读写栅栏（编码器读完）。两端只用线性排列的缓冲与图像，
//! 外部队列族的所有权转移对它们没有实际作用，没有做。尚未在实机验证。
use crate::{context::Context, DmaBufNv12, GpuError};
use ash::vk;
use std::{
    ffi::CStr,
    os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
    time::{Duration, Instant},
};

/// 一块 DMA-BUF 的标识：内核里的 dma-buf 对象（设备号、inode）加上平面排列。同一块缓冲的不同 fd 标识相同；
/// 只要还有引用（例如合成器缓存的导入），inode 就不会分给别的缓冲。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct BufferKey {
    device: u64,
    inode: u64,
    modifier: u64,
    planes: [(u64, u64); 2],
}

impl BufferKey {
    pub(crate) fn of(fd: BorrowedFd<'_>, buffer: &DmaBufNv12) -> Result<Self, GpuError> {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: fd 有效，stat 由内核写满后才读取。
        if unsafe { libc::fstat(fd.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
            return Err(GpuError(format!("无法识别 DMA-BUF：{}", std::io::Error::last_os_error())));
        }
        let stat = unsafe { stat.assume_init() };
        // 设备号与 inode 的类型随架构不同。
        #[allow(clippy::unnecessary_cast)]
        Ok(Self { device: stat.st_dev as u64, inode: stat.st_ino as u64, modifier: buffer.modifier, planes: buffer.planes })
    }
}

/// 等 DMA-BUF 上的隐式栅栏：`write` 为 false 时只等写入者（读之前），为 true 时等全部读写者（写之前）。
/// 内核的 dma-buf fd 支持 poll：可读表示没有未完成的写，可写表示没有未完成的读写。超时返回错误。
pub fn wait_fences(fd: BorrowedFd<'_>, write: bool, timeout: Duration) -> Result<(), GpuError> {
    let events = if write { libc::POLLOUT } else { libc::POLLIN };
    let deadline = Instant::now() + timeout;
    loop {
        let mut poll = libc::pollfd { fd: fd.as_raw_fd(), events, revents: 0 };
        let left = deadline.saturating_duration_since(Instant::now()).as_millis().min(i32::MAX as u128) as i32;
        // SAFETY: 只读一个有效 fd 的就绪状态。
        let ready = unsafe { libc::poll(&mut poll, 1, left) };
        if ready > 0 {
            if poll.revents & (libc::POLLERR | libc::POLLNVAL) != 0 {
                return Err("DMA-BUF 的 fd 无效。".into());
            }
            return Ok(());
        }
        if ready == 0 {
            return Err("等待 DMA-BUF 栅栏超时。".into());
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(GpuError(format!("无法等待 DMA-BUF 栅栏：{error}")));
        }
    }
}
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsFd;

    fn nv12(fd: i32) -> DmaBufNv12 {
        DmaBufNv12 { fd, modifier: 0, planes: [(0, 64), (64 * 32, 64)] }
    }

    /// 同一个对象的不同 fd 标识相同，不同对象或不同排列标识不同（用普通文件代替 dma-buf，fstat 规则相同）。
    #[test]
    fn buffer_key_follows_the_object_not_the_fd() {
        let path = std::env::temp_dir().join(format!("snap-gpu-key-{}", std::process::id()));
        let file = std::fs::File::create(&path).unwrap();
        let other_path = path.with_extension("other");
        let other = std::fs::File::create(&other_path).unwrap();
        let dup = file.try_clone().unwrap();
        let key = |f: &std::fs::File, buffer: &DmaBufNv12| BufferKey::of(f.as_fd(), buffer).unwrap();
        let buffer = nv12(file.as_raw_fd());
        assert_eq!(key(&file, &buffer), key(&dup, &nv12(dup.as_raw_fd())));
        assert_ne!(key(&file, &buffer), key(&other, &nv12(other.as_raw_fd())));
        let moved = DmaBufNv12 { planes: [(0, 128), (128 * 32, 128)], ..buffer };
        assert_ne!(key(&file, &buffer), key(&file, &moved));
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(other_path);
    }

    /// 没有挂栅栏的 fd 立即就绪；管道的读端没有数据时等到超时。
    #[test]
    fn wait_fences_returns_when_ready_and_times_out_otherwise() {
        let file = std::fs::File::open("/dev/null").unwrap();
        wait_fences(file.as_fd(), false, Duration::from_millis(100)).unwrap();
        wait_fences(file.as_fd(), true, Duration::from_millis(100)).unwrap();
        let mut fds = [0; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        assert!(wait_fences(read.as_fd(), false, Duration::from_millis(20)).is_err());
        drop(write);
    }
}
