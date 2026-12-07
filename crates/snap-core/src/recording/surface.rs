//! 零拷贝编码（Windows）：编码器 D3D11 设备上的共享 NV12 纹理池与两个共享围栏。
//!
//! GPU 合成器（DX12）取一张空闲纹理，把合成好的 NV12 复制进去并推进 `ready` 围栏；编码线程在显存里等 `ready`，
//! 把这张复制到逐帧新建的纹理交给 Media Foundation，推进 `released` 围栏后交还。合成器下次用这张前在 GPU 上等
//! `released`，CPU 侧只在纹理全部被占用时等编码线程。整个过程画面不离开显存。
//!
//! 纹理只在编码线程交还（[`Surface::take_texture`]、[`Surface::read_nv12`] 或 [`Surface::release`]）后才回到空闲队列；
//! 没交还就丢弃的纹理不再使用（只发生在 GPU 合成失败、改用 CPU 之后），免得合成器在 GPU 上等一个永远不来的围栏。

/// 其他平台没有零拷贝编码，这两个类型无法构造。
#[cfg(not(windows))]
pub enum SurfacePool {}
#[cfg(not(windows))]
pub enum Surface {}

#[cfg(not(windows))]
impl SurfacePool {
    pub fn acquire(self: &std::sync::Arc<Self>) -> Result<Surface, String> {
        match **self {}
    }
}

#[cfg(not(windows))]
impl Surface {
    pub fn slot(&self) -> usize {
        match *self {}
    }

    pub fn wait(&self) -> u64 {
        match *self {}
    }

    pub fn value(&self) -> u64 {
        match *self {}
    }
}

#[cfg(windows)]
pub use platform::{Surface, SurfacePool};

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
