//! 零拷贝编码：GPU 合成结果直接写进编码器能用的显存，不回读到内存。
//!
//! Windows：编码器 D3D11 设备上的共享 NV12 纹理池与两个共享围栏。
//!
//! GPU 合成器（DX12）取一张空闲纹理，把合成好的 NV12 复制进去并推进 `ready` 围栏；编码线程在显存里等 `ready`，
//! 把这张复制到逐帧新建的纹理交给 Media Foundation，推进 `released` 围栏后交还。合成器下次用这张前在 GPU 上等
//! `released`，CPU 侧只在纹理全部被占用时等编码线程。整个过程画面不离开显存。
//!
//! 纹理只在编码线程交还（[`Surface::take_texture`]、[`Surface::read_nv12`] 或 [`Surface::release`]）后才回到空闲队列；
//! 没交还就丢弃的纹理不再使用（只发生在 GPU 合成失败、改用 CPU 之后），免得合成器在 GPU 上等一个永远不来的围栏。
//!
//! macOS：CVPixelBufferPool 分配的 IOSurface 像素缓冲（BGRA）。合成器把结果复制进去、等 GPU 写完，
//! 编码线程把像素缓冲直接交给 AVAssetWriter；编码器释放后缓冲回到池里。
//!
//! Linux：合成设备上导出为 DMA-BUF 的 NV12 缓冲。合成器把结果复制进去、等 GPU 写完，编码线程把 fd 包成
//! GStreamer 的 DMA-BUF 内存交给 VA-API 编码器；GStreamer 释放那块内存时缓冲回到空闲队列。

/// 其他平台没有零拷贝编码，这两个类型无法构造。
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub enum SurfacePool {}
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub enum Surface {}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
impl SurfacePool {
    pub fn acquire(self: &std::sync::Arc<Self>) -> Result<Surface, String> {
        match **self {}
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
impl Surface {
    pub fn output(&self) -> snap_gpu::Output {
        match *self {}
    }
}

#[cfg(windows)]
pub use platform::{Surface, SurfacePool};
#[cfg(target_os = "macos")]
pub use mac::{Surface, SurfacePool};
#[cfg(target_os = "linux")]
pub use linux::{Surface, SurfacePool};

#[cfg(windows)]
mod platform {
    use std::{
        sync::{mpsc, Arc, Mutex},
        time::Duration,
    };
    use windows::{
        core::{Interface, PCWSTR},
        Win32::{
            Foundation::{CloseHandle, E_FAIL, GENERIC_ALL, HANDLE, HMODULE, LUID},
            Graphics::{
                Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
                Direct3D11::*,
                Dxgi::{
                    Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC},
                    CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4, IDXGIResource1, DXGI_SHARED_RESOURCE_READ,
                    DXGI_SHARED_RESOURCE_WRITE,
                },
            },
            Media::MediaFoundation::{MFCreateDXGIDeviceManager, IMFDXGIDeviceManager},
        },
    };

    /// 纹理张数：合成器在途帧（3）+ 合成线程等待发出的帧（2）+ 编码队列（2）+ 编码线程正在处理的一张，再留一张余量。
    const SLOTS: usize = 9;
    /// 等编码线程交还纹理的上限；超过视为编码线程卡死。
    const WAIT_LIMIT: Duration = Duration::from_secs(10);

    fn failed() -> windows::core::Error {
        windows::core::Error::from_hresult(E_FAIL)
    }

    fn native_error(error: windows::core::Error) -> String {
        format!("零拷贝编码失败：{error}")
    }

    /// 已取出纹理的围栏记录：下一帧的序号与每张纹理最近一次使用的序号。
    struct Ledger {
        next: u64,
        last: Vec<u64>,
    }

    pub struct SurfacePool {
        device: ID3D11Device,
        context: ID3D11DeviceContext4,
        manager: IMFDXGIDeviceManager,
        ready: ID3D11Fence,
        released: ID3D11Fence,
        fence_handles: [HANDLE; 2],
        textures: Vec<ID3D11Texture2D>,
        handles: Vec<HANDLE>,
        size: (u32, u32),
        ledger: Mutex<Ledger>,
        free_tx: Mutex<mpsc::Sender<usize>>,
        free_rx: Mutex<mpsc::Receiver<usize>>,
        /// 回读用的暂存纹理，第一次需要时创建。
        staging: Mutex<Option<ID3D11Texture2D>>,
    }

    // SAFETY: D3D11 设备与围栏是自由线程的；立即上下文开启了多线程保护（ID3D11Multithread），
    // 合成线程（只取编号）与编码线程（复制、推进围栏）的调用由运行时串行化；句柄只在 Drop 时关闭。
    unsafe impl Send for SurfacePool {}
    unsafe impl Sync for SurfacePool {}

    impl Drop for SurfacePool {
        fn drop(&mut self) {
            unsafe {
                for handle in self.handles.iter().chain(&self.fence_handles) {
                    if !handle.is_invalid() {
                        let _ = CloseHandle(*handle);
                    }
                }
            }
        }
    }

    impl SurfacePool {
        /// 在 LUID 为 `adapter` 的显卡（GPU 合成器所在的那块）上创建编码设备、`size`（偶数）的纹理池与围栏。
        pub fn new(adapter: i64, size: (u32, u32)) -> Result<Arc<Self>, String> {
            if size.0 == 0 || size.1 == 0 || size.0 % 2 != 0 || size.1 % 2 != 0 {
                return Err("零拷贝编码需要偶数宽高。".into());
            }
            unsafe { Self::create(adapter, size) }.map(Arc::new).map_err(native_error)
        }

        unsafe fn create(adapter: i64, size: (u32, u32)) -> windows::core::Result<Self> {
            let factory: IDXGIFactory4 = CreateDXGIFactory1()?;
            let adapter: IDXGIAdapter = factory.EnumAdapterByLuid(LUID { LowPart: adapter as u32, HighPart: (adapter >> 32) as i32 })?;
            let mut device = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )?;
            let device = device.ok_or_else(failed)?;
            // 编码器在 MF 的工作线程上使用这个设备，复制在编码线程，必须开启多线程保护。
            let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            let (mut token, mut manager) = (0u32, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.ok_or_else(failed)?;
            manager.ResetDevice(&device, token)?;
            let context: ID3D11DeviceContext4 = device.GetImmediateContext()?.cast()?;
            let device5 = device.cast::<ID3D11Device5>()?;
            let fence = || -> windows::core::Result<ID3D11Fence> {
                let mut fence = None;
                device5.CreateFence(0, D3D11_FENCE_FLAG_SHARED, &mut fence)?;
                fence.ok_or_else(failed)
            };
            let (ready, released) = (fence()?, fence()?);
            let (free_tx, free_rx) = mpsc::channel();
            let mut pool = SurfacePool {
                device: device.clone(),
                context,
                manager,
                fence_handles: [HANDLE::default(); 2],
                ready,
                released,
                textures: Vec::with_capacity(SLOTS),
                handles: Vec::with_capacity(SLOTS),
                size,
                ledger: Mutex::new(Ledger { next: 0, last: vec![0; SLOTS] }),
                free_tx: Mutex::new(free_tx),
                free_rx: Mutex::new(free_rx),
                staging: Mutex::new(None),
            };
            // 句柄先记进池里，后面任何一步失败时由池的 Drop 关闭。
            pool.fence_handles[0] = pool.ready.CreateSharedHandle(None, GENERIC_ALL.0, PCWSTR::null())?;
            pool.fence_handles[1] = pool.released.CreateSharedHandle(None, GENERIC_ALL.0, PCWSTR::null())?;
            let desc = texture_desc(size, D3D11_USAGE_DEFAULT, D3D11_BIND_SHADER_RESOURCE.0 as u32, 0, (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0) as u32);
            for slot in 0..SLOTS {
                let mut texture = None;
                device.CreateTexture2D(&desc, None, Some(&mut texture))?;
                let texture = texture.ok_or_else(failed)?;
                let access = DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0;
                pool.handles.push(texture.cast::<IDXGIResource1>()?.CreateSharedHandle(None, access, PCWSTR::null())?);
                pool.textures.push(texture);
                pool.free_tx.lock().unwrap_or_else(|e| e.into_inner()).send(slot).map_err(|_| failed())?;
            }
            Ok(pool)
        }

        /// 合成器推进的围栏（复制进纹理完成）。
        pub fn ready_handle(&self) -> HANDLE {
            self.fence_handles[0]
        }

        /// 编码线程推进的围栏（纹理内容已复制走）。
        pub fn released_handle(&self) -> HANDLE {
            self.fence_handles[1]
        }

        pub fn texture_handles(&self) -> &[HANDLE] {
            &self.handles
        }

        pub fn size(&self) -> (u32, u32) {
            self.size
        }

        /// 交给 Sink Writer 的设备管理器（编码器与纹理池在同一个设备上）。
        pub fn manager(&self) -> &IMFDXGIDeviceManager {
            &self.manager
        }

        /// 取一张空闲纹理；全部被占用时等编码线程交还（最多 10 秒）。
        pub fn acquire(self: &Arc<Self>) -> Result<Surface, String> {
            let slot = self
                .free_rx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .recv_timeout(WAIT_LIMIT)
                .map_err(|_| "等待编码器交还纹理超时。".to_string())?;
            let mut ledger = self.ledger.lock().unwrap_or_else(|e| e.into_inner());
            ledger.next += 1;
            let value = ledger.next;
            let wait = std::mem::replace(&mut ledger.last[slot], value);
            Ok(Surface { pool: Arc::clone(self), slot, wait, value })
        }
    }

    fn texture_desc(size: (u32, u32), usage: D3D11_USAGE, bind: u32, cpu: u32, misc: u32) -> D3D11_TEXTURE2D_DESC {
        D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: usage,
            BindFlags: bind,
            CPUAccessFlags: cpu,
            MiscFlags: misc,
        }
    }

    /// 纹理池里取出的一张：合成器写入 `value` 这一帧之前，要在 GPU 上等 `released` 到 `wait`。
    pub struct Surface {
        pool: Arc<SurfacePool>,
        slot: usize,
        wait: u64,
        value: u64,
    }

    // SAFETY: 只持有池的 Arc 与编号，池本身可跨线程使用。
    unsafe impl Send for Surface {}

    impl Surface {
        pub fn slot(&self) -> usize {
            self.slot
        }

        /// 写入前要等到的 `released` 值（这张纹理上一帧被复制走）。
        pub fn wait(&self) -> u64 {
            self.wait
        }

        /// 合成器复制完成后把 `ready` 推进到的值；编码端据此等待。
        pub fn value(&self) -> u64 {
            self.value
        }

        /// 合成器写入这张纹理的输出方式。
        pub fn output(&self) -> snap_gpu::Output {
            snap_gpu::Output::Surface { slot: self.slot, wait: self.wait, signal: self.value }
        }

        /// 编码线程：在显存里等合成器写完，复制到一张新纹理（交给编码器独占），交还这一张。
        pub fn take_texture(self) -> Result<ID3D11Texture2D, String> {
            let pool = &self.pool;
            let texture = unsafe {
                pool.context.Wait(&pool.ready, self.value).map_err(native_error)?;
                let mut texture = None;
                let desc = texture_desc(pool.size, D3D11_USAGE_DEFAULT, D3D11_BIND_SHADER_RESOURCE.0 as u32, 0, 0);
                pool.device.CreateTexture2D(&desc, None, Some(&mut texture)).map_err(native_error)?;
                let texture = texture.ok_or("无法创建编码纹理。")?;
                pool.context.CopyResource(&texture, &pool.textures[self.slot]);
                texture
            };
            self.release()?;
            Ok(texture)
        }

        /// 编码线程：回读成紧密排列的 NV12（编码器不接收显存画面时），然后交还这一张。
        pub fn read_nv12(self) -> Result<Vec<u8>, String> {
            let pool = &self.pool;
            let data = {
                let mut staging = pool.staging.lock().unwrap_or_else(|e| e.into_inner());
                unsafe {
                    if staging.is_none() {
                        let desc = texture_desc(pool.size, D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0 as u32, 0);
                        let mut texture = None;
                        pool.device.CreateTexture2D(&desc, None, Some(&mut texture)).map_err(native_error)?;
                        *staging = texture;
                    }
                    let target = staging.as_ref().ok_or("无法创建回读纹理。")?;
                    pool.context.Wait(&pool.ready, self.value).map_err(native_error)?;
                    pool.context.CopyResource(target, &pool.textures[self.slot]);
                    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                    pool.context.Map(target, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).map_err(native_error)?;
                    // NV12 暂存纹理映射后 UV 平面紧接在 Y 平面（Height 行）之后，行距相同。
                    let (pitch, width, rows) = (mapped.RowPitch as usize, pool.size.0 as usize, pool.size.1 as usize * 3 / 2);
                    let mut data = Vec::with_capacity(width * rows);
                    if !mapped.pData.is_null() {
                        let view = std::slice::from_raw_parts(mapped.pData.cast::<u8>(), pitch * rows);
                        for row in view.chunks_exact(pitch).take(rows) {
                            data.extend_from_slice(&row[..width]);
                        }
                    }
                    pool.context.Unmap(target, 0);
                    data
                }
            };
            crate::recording::stats::COPIES.gpu_readback(data.len());
            self.release()?;
            if data.is_empty() {
                return Err("无法回读编码纹理。".into());
            }
            Ok(data)
        }

        /// 编码线程：不使用这一帧，也要按顺序推进 `released` 并交还纹理。
        pub fn release(self) -> Result<(), String> {
            let pool = &self.pool;
            unsafe {
                // 前面的复制排在这个信号之前；等 `ready` 保证合成器的复制先完成，围栏值按顺序递增。
                pool.context.Wait(&pool.ready, self.value).map_err(native_error)?;
                pool.context.Signal(&pool.released, self.value).map_err(native_error)?;
                pool.context.Flush();
            }
            let _ = pool.free_tx.lock().unwrap_or_else(|e| e.into_inner()).send(self.slot);
            Ok(())
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use crate::{
        macos::Id,
        recording::frame::BgraImage,
    };
    use objc2::{class, msg_send, runtime::Bool};
    use std::{ffi::c_void, sync::Arc};

    #[link(name = "CoreVideo", kind = "framework")]
    extern "C" {
        static kCVPixelBufferPixelFormatTypeKey: Id;
        static kCVPixelBufferWidthKey: Id;
        static kCVPixelBufferHeightKey: Id;
        static kCVPixelBufferIOSurfacePropertiesKey: Id;
        static kCVPixelBufferMetalCompatibilityKey: Id;
        fn CVPixelBufferPoolCreate(allocator: *const c_void, pool_attributes: *const c_void, buffer_attributes: *const c_void, out: *mut *mut c_void) -> i32;
        fn CVPixelBufferPoolCreatePixelBuffer(allocator: *const c_void, pool: *mut c_void, out: *mut *mut c_void) -> i32;
        fn CVPixelBufferPoolRelease(pool: *mut c_void);
        fn CVPixelBufferGetIOSurface(buffer: *mut c_void) -> *mut c_void;
        fn CVPixelBufferRelease(buffer: *mut c_void);
        fn CVPixelBufferLockBaseAddress(buffer: *mut c_void, flags: u64) -> i32;
        fn CVPixelBufferUnlockBaseAddress(buffer: *mut c_void, flags: u64) -> i32;
        fn CVPixelBufferGetBaseAddress(buffer: *mut c_void) -> *mut c_void;
        fn CVPixelBufferGetBytesPerRow(buffer: *mut c_void) -> usize;
    }

    /// kCVPixelFormatType_32BGRA
    const BGRA: i64 = 0x4247_5241;

    /// 画布尺寸的 BGRA 像素缓冲池；缓冲放在 Metal 可用的 IOSurface 上。
    pub struct SurfacePool {
        pool: *mut c_void,
        size: (u32, u32),
    }

    // SAFETY: CVPixelBufferPool 可以在任何线程取缓冲，只在 Drop 时释放。
    unsafe impl Send for SurfacePool {}
    unsafe impl Sync for SurfacePool {}

    impl Drop for SurfacePool {
        fn drop(&mut self) {
            unsafe { CVPixelBufferPoolRelease(self.pool) };
        }
    }

    impl SurfacePool {
        pub fn new(size: (u32, u32)) -> Result<Arc<Self>, String> {
            // H.264 只接受偶数宽高：奇数画布改走内存帧，由编码器补边（与 Windows、Linux 一致）。
            if size.0 < 2 || size.1 < 2 || size.0 % 2 != 0 || size.1 % 2 != 0 {
                return Err("零拷贝编码需要偶数宽高。".into());
            }
            objc2::rc::autoreleasepool(|_| unsafe {
                let number = |value: i64| -> Id { msg_send![class!(NSNumber), numberWithLongLong: value] };
                let empty: Id = msg_send![class!(NSDictionary), dictionary];
                let yes: Id = msg_send![class!(NSNumber), numberWithBool: Bool::YES];
                let keys = [
                    kCVPixelBufferPixelFormatTypeKey,
                    kCVPixelBufferWidthKey,
                    kCVPixelBufferHeightKey,
                    kCVPixelBufferIOSurfacePropertiesKey,
                    kCVPixelBufferMetalCompatibilityKey,
                ];
                let values = [number(BGRA), number(i64::from(size.0)), number(i64::from(size.1)), empty, yes];
                let attributes: Id = msg_send![
                    class!(NSDictionary),
                    dictionaryWithObjects: crate::macos::ns_array(&values),
                    forKeys: crate::macos::ns_array(&keys)
                ];
                let mut pool = std::ptr::null_mut();
                // NSDictionary 与 CFDictionaryRef 免费桥接。
                let status = CVPixelBufferPoolCreate(std::ptr::null(), std::ptr::null(), attributes as *const c_void, &mut pool);
                if status != 0 || pool.is_null() {
                    return Err(format!("无法创建编码像素缓冲池（{status}）。"));
                }
                Ok(Arc::new(Self { pool, size }))
            })
        }

        /// 取一个像素缓冲；池会复用编码器已释放的缓冲。
        pub fn acquire(self: &Arc<Self>) -> Result<Surface, String> {
            let mut buffer = std::ptr::null_mut();
            let status = unsafe { CVPixelBufferPoolCreatePixelBuffer(std::ptr::null(), self.pool, &mut buffer) };
            if status != 0 || buffer.is_null() {
                return Err(format!("无法取得编码像素缓冲（{status}）。"));
            }
            Ok(Surface { buffer, size: self.size })
        }
    }

    /// 池里取出的一个像素缓冲，持有一个引用。
    pub struct Surface {
        buffer: *mut c_void,
        size: (u32, u32),
    }

    // SAFETY: 像素缓冲的引用计数线程安全；合成线程写完（GPU 完成）后才交给编码线程。
    unsafe impl Send for Surface {}

    impl Drop for Surface {
        fn drop(&mut self) {
            if !self.buffer.is_null() {
                unsafe { CVPixelBufferRelease(self.buffer) };
            }
        }
    }

    impl Surface {
        /// 合成器写入这个像素缓冲的输出方式。
        pub fn output(&self) -> snap_gpu::Output {
            snap_gpu::Output::IoSurface { surface: unsafe { CVPixelBufferGetIOSurface(self.buffer) as usize } }
        }

        pub fn size(&self) -> (u32, u32) {
            self.size
        }

        /// 交出像素缓冲（CVPixelBufferRef）及其引用，由接收方释放。
        pub fn into_raw(mut self) -> *mut c_void {
            std::mem::replace(&mut self.buffer, std::ptr::null_mut())
        }

        /// 复制成内存里的 BGRA（编码器不直接接收像素缓冲时）。
        pub fn read_bgra(self) -> Result<BgraImage, String> {
            let (width, height) = (self.size.0 as usize, self.size.1 as usize);
            let mut image = BgraImage::new(self.size.0, self.size.1);
            unsafe {
                CVPixelBufferLockBaseAddress(self.buffer, 1);
                let base = CVPixelBufferGetBaseAddress(self.buffer) as *const u8;
                let stride = CVPixelBufferGetBytesPerRow(self.buffer);
                let ok = !base.is_null() && stride >= width * 4;
                if ok {
                    for (y, row) in image.data.chunks_exact_mut(width * 4).enumerate().take(height) {
                        row.copy_from_slice(std::slice::from_raw_parts(base.add(y * stride), width * 4));
                    }
                }
                CVPixelBufferUnlockBaseAddress(self.buffer, 1);
                if !ok {
                    return Err("无法读取编码像素缓冲。".into());
                }
            }
            crate::recording::stats::COPIES.gpu_readback(image.data.len());
            Ok(image)
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use crate::recording::{decoder::Nv12Frame, frame::BgraImage};
    use gstreamer as gst;
    use gstreamer_allocators as gst_allocators;
    use gstreamer_video as gst_video;
    use std::{
        ffi::c_void,
        os::fd::AsFd,
        sync::{mpsc, Arc, Mutex},
        time::Duration,
    };

    /// 等 GStreamer 释放缓冲的上限；超过视为编码管线卡死。
    const WAIT_LIMIT: Duration = Duration::from_secs(10);

    /// 合成设备导出的 NV12 DMA-BUF 与空闲队列。
    pub struct SurfacePool {
        targets: Vec<snap_gpu::DmaBufTarget>,
        size: (u32, u32),
        free_tx: Mutex<mpsc::Sender<usize>>,
        free_rx: Mutex<mpsc::Receiver<usize>>,
    }

    impl SurfacePool {
        /// 缓冲块数：合成器在途帧（3）+ 合成线程等待发出的帧（2）+ 编码队列（2）+ 编码器暂存的一帧 + appsrc 队列（3），
        /// 再给 VA 编码器内部持有的帧留几块余量。
        pub const SLOTS: usize = 16;

        /// `targets` 是合成器为 `size` 画布导出的缓冲（[`snap_gpu::Compositor::export_dmabufs`]）。
        pub fn new(targets: Vec<snap_gpu::DmaBufTarget>, size: (u32, u32)) -> Result<Arc<Self>, String> {
            if targets.is_empty() || size.0 < 2 || size.1 < 2 || size.0 % 2 != 0 || size.1 % 2 != 0 {
                return Err("零拷贝编码的画布尺寸或缓冲无效。".into());
            }
            let (free_tx, free_rx) = mpsc::channel();
            for slot in 0..targets.len() {
                let _ = free_tx.send(slot);
            }
            Ok(Arc::new(Self { targets, size, free_tx: Mutex::new(free_tx), free_rx: Mutex::new(free_rx) }))
        }

        /// 取一块空闲缓冲；全部被编码管线占用时等它释放。GStreamer 释放缓冲时编码器可能还在 GPU 上读它，
        /// 所以再等缓冲上的读写栅栏，之后合成器才能覆盖它。
        pub fn acquire(self: &Arc<Self>) -> Result<Surface, String> {
            let slot = self
                .free_rx
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .recv_timeout(WAIT_LIMIT)
                .map_err(|_| "编码管线长时间没有释放 DMA-BUF。".to_string())?;
            // 先交给 Surface：等待失败时 drop 把它放回空闲队列。
            let surface = Surface { pool: Arc::clone(self), slot: Some(slot) };
            snap_gpu::wait_dmabuf_fences(self.targets[slot].fd.as_fd(), true, WAIT_LIMIT).map_err(|e| e.to_string())?;
            Ok(surface)
        }

        fn release(&self, slot: usize) {
            let _ = self.free_tx.lock().unwrap_or_else(|e| e.into_inner()).send(slot);
        }
    }

    /// 池里取出的一块缓冲；交给 GStreamer 之前丢弃时直接回到空闲队列。
    pub struct Surface {
        pool: Arc<SurfacePool>,
        slot: Option<usize>,
    }

    impl Drop for Surface {
        fn drop(&mut self) {
            if let Some(slot) = self.slot.take() {
                self.pool.release(slot);
            }
        }
    }

    /// GStreamer 释放 DMA-BUF 内存时把缓冲交还给池。
    unsafe extern "C" fn released(data: *mut c_void, _: *mut gst::ffi::GstMiniObject) {
        // SAFETY: data 是 into_buffer 里 Box::into_raw 的 (池, 序号)，弱引用回调只调用一次。
        let owner = unsafe { Box::from_raw(data.cast::<(Arc<SurfacePool>, usize)>()) };
        owner.0.release(owner.1);
    }

    impl Surface {
        /// 合成器写入这块缓冲的输出方式。
        pub fn output(&self) -> snap_gpu::Output {
            snap_gpu::Output::DmaBuf { slot: self.slot.unwrap_or(usize::MAX) }
        }

        pub fn size(&self) -> (u32, u32) {
            self.pool.size
        }

        /// 包成一个 GStreamer 缓冲（DMA-BUF 内存 + 平面排列）；内存释放时这块缓冲回到池里。
        /// 调用方须在 GPU 写完之后调用（合成器的 finish 已等待）。
        pub fn into_buffer(mut self) -> Result<gst::Buffer, String> {
            let slot = self.slot.ok_or("DMA-BUF 已交出。")?;
            let target = &self.pool.targets[slot];
            let fd = target.fd.try_clone().map_err(|e| format!("无法复制 DMA-BUF fd：{e}"))?;
            let allocator = gst_allocators::DmaBufAllocator::new();
            // SAFETY: fd 是导出缓冲的一份新引用，内存对象接管并在释放时关闭；大小与导出时一致。
            let memory = unsafe { allocator.alloc(fd, target.len as usize) }.map_err(|e| format!("无法包装 DMA-BUF：{e}"))?;
            let (width, height) = self.pool.size;
            let offsets = [target.planes[0].0 as usize, target.planes[1].0 as usize];
            let strides = [target.planes[0].1 as i32, target.planes[1].1 as i32];
            let owner = Box::into_raw(Box::new((Arc::clone(&self.pool), slot)));
            // SAFETY: 弱引用回调在内存对象析构时调用一次，接回 owner；之后这块缓冲才能再写。
            unsafe {
                gst::ffi::gst_mini_object_weak_ref(memory.as_mut_ptr().cast(), Some(released), owner.cast());
            }
            // 从这里起由内存对象负责交还。
            self.slot = None;
            let mut buffer = gst::Buffer::new();
            {
                let buffer = buffer.get_mut().ok_or("GStreamer 缓冲不可写。")?;
                buffer.append_memory(memory);
                gst_video::VideoMeta::add_full(buffer, gst_video::VideoFrameFlags::empty(), gst_video::VideoFormat::Nv12, width, height, &offsets, &strides)
                    .map_err(|e| format!("无法描述 DMA-BUF 平面：{e}"))?;
            }
            Ok(buffer)
        }

        /// 映射后复制成内存里的 BGRA（编码器不直接接收 DMA-BUF 时）。
        pub fn read_bgra(self) -> Result<BgraImage, String> {
            let (width, height) = self.pool.size;
            let planes = self.slot.map(|slot| self.pool.targets[slot].planes).ok_or("DMA-BUF 已交出。")?;
            let buffer = self.into_buffer()?;
            let map = buffer.map_readable().map_err(|_| "无法映射 DMA-BUF。")?;
            let data = map.as_slice();
            let (w, h) = (width as usize, height as usize);
            let mut tight = Vec::with_capacity(w * (h + h / 2));
            for (plane, rows) in [(0, h), (1, h / 2)] {
                let (offset, stride) = (planes[plane].0 as usize, planes[plane].1 as usize);
                for y in 0..rows {
                    let start = offset + y * stride;
                    tight.extend_from_slice(data.get(start..start + w).ok_or("DMA-BUF 数据不完整。")?);
                }
            }
            crate::recording::stats::COPIES.gpu_readback(tight.len());
            Nv12Frame::new(tight, w, h, width, height)?.to_bgra()
        }
    }
}
