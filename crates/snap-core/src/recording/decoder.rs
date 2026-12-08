//! 读取已录制的 MP4，供美化导出逐帧重绘：视频解码为 BGRA，音频解码为 48 kHz 立体声 PCM16。
//!
//! Windows 使用 Media Foundation Source Reader：视频输出 NV12（与录制编码同一格式，软硬件解码器都支持），
//! 再按录制编码器的 BT.601 有限范围公式逆变换为 BGRA；解码帧可能按 16 对齐补高，按录制尺寸裁掉。
//! 美化导出可要求 D3D11 硬件解码，并直接拿 NV12（[`Packet::Nv12`]）交给 GPU 转换，省掉 CPU 颜色转换。
//! macOS 使用 AVAssetReader（32BGRA + PCM16），Linux 使用 GStreamer decodebin（BGRx + S16LE）。
use super::frame::BgraImage;
use std::path::Path;

/// 解码得到的一段数据，按文件中的交错顺序返回。
pub enum Packet {
    /// `pts` 为 100 ns。
    Video { pts: i64, image: BgraImage },
    /// 未转换的 NV12 画面，只在 [`DecodeOptions::nv12`] 时（Windows）返回；`pts` 为 100 ns。
    Nv12 { pts: i64, frame: Nv12Frame },
    /// 留在显存里的画面：Windows 为共享 NV12 纹理池中的一张（[`DecodeOptions::gpu_adapter`]），
    /// macOS 为 IOSurface 上的 BGRA 像素缓冲（[`DecodeOptions::iosurface`]）。
    Shared { pts: i64, frame: SharedFrame },
    /// 交错立体声 i16，按到达顺序连续拼接（录制产物的音轨本身连续）。
    Audio { samples: Vec<i16> },
}

/// 解码选项；默认（软件解码、输出 BGRA）适合预览与播放。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DecodeOptions {
    /// Windows：用 D3D11 硬件解码；设备或解码器不可用时退回软件解码。其他平台忽略。
    pub hardware: bool,
    /// Windows：视频以 [`Packet::Nv12`] 返回，不在 CPU 上转 BGRA。其他平台忽略，仍返回 BGRA。
    pub nv12: bool,
    /// Windows 零拷贝：GPU 合成所在适配器的 LUID。硬件解码在这块显卡上进行，画面复制进共享纹理池，
    /// 以 [`Packet::Shared`] 返回，不回读到内存；共享失败时退回 NV12 / BGRA。其他平台忽略。
    pub gpu_adapter: Option<i64>,
    /// macOS 零拷贝：画面放在 Metal 可用的 IOSurface 上，以 [`Packet::Shared`] 返回，GPU 合成直接读取，
    /// 不复制到内存。其他平台忽略。
    pub iosurface: bool,
    /// Linux 零拷贝：要求解码器导出线性 NV12 DMA-BUF（GStreamer 1.24 起的 DMA_DRM 协商），以 [`Packet::Shared`]
    /// 返回，GPU 合成直接导入；协商失败时按普通方式解码。其他平台忽略。
    pub dmabuf: bool,
}

/// 共享纹理池的 NT 句柄（Windows），交给 GPU 合成器导入；句柄随解码器关闭。
#[cfg(windows)]
pub use platform::{SharedFrame, SharedHandles};
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use platform::SharedFrame;

/// macOS（像素缓冲）与 Linux（DMA-BUF）的共享画面逐帧交出，不需要导入纹理池；其他平台没有共享画面。
/// 这些类型无法构造。
#[cfg(not(windows))]
pub enum SharedHandles {}
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub enum SharedFrame {}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
impl SharedFrame {
    pub fn visible(&self) -> (u32, u32) {
        match *self {}
    }
    pub fn read_bgra(&self) -> Result<BgraImage, String> {
        match *self {}
    }
}

/// 解码帧原样的 NV12（BT.601 有限范围）：可见画面为左上角 `width × height`（录制尺寸），
/// `stride` 为 Y 平面行字节数，`rows` 为解码帧总行数，UV 平面紧接在 `stride × rows` 之后。
/// 构造时已检查长度，`data` 至少有 `stride × (rows + ⌈rows / 2⌉)` 字节。
#[derive(Clone)]
pub struct Nv12Frame {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub rows: usize,
    pub data: Vec<u8>,
}

impl Nv12Frame {
    /// 检查尺寸与长度后包装；可见画面必须落在解码帧内。
    pub fn new(data: Vec<u8>, stride: usize, rows: usize, width: u32, height: u32) -> Result<Self, String> {
        let (w, h) = (width as usize, height as usize);
        if w == 0 || h == 0 || stride < w.next_multiple_of(2) || rows < h || data.len() < stride * (rows + rows.div_ceil(2)) {
            return Err("解码画面数据不完整。".into());
        }
        Ok(Self { width, height, stride, rows, data })
    }

    /// 在 CPU 上转成 BGRA（GPU 合成不可用时的回退）。
    pub fn to_bgra(&self) -> Result<BgraImage, String> {
        nv12_to_bgra(&self.data, self.stride, self.rows, self.width, self.height)
    }
}

pub struct Decoder {
    inner: platform::Reader,
    /// 早于它（100 ns）的画面直接丢弃，见 [`Decoder::skip_video_before`]。
    skip_before: i64,
}

impl Decoder {
    /// `size` 为录制画面尺寸（来自光标轨道），解码帧比它大时裁掉补齐的边缘。
    pub fn open(path: &Path, size: (u32, u32)) -> Result<Self, String> {
        Self::open_with(path, size, DecodeOptions::default())
    }

    /// 同 [`Decoder::open`]，可要求硬件解码与 NV12 输出。
    pub fn open_with(path: &Path, size: (u32, u32), options: DecodeOptions) -> Result<Self, String> {
        #[cfg(windows)]
        let inner = platform::Reader::open(path, size, options)?;
        #[cfg(target_os = "macos")]
        let inner = platform::Reader::open(path, size, options.iosurface)?;
        #[cfg(target_os = "linux")]
        let inner = platform::Reader::open(path, size, options.dmabuf)?;
        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        let inner = {
            // 其他平台没有硬件解码与 NV12 输出的选项，按默认解码。
            let _ = options;
            platform::Reader::open(path, size)?
        };
        Ok(Self { inner, skip_before: i64::MIN })
    }

    /// 共享纹理池（[`DecodeOptions::gpu_adapter`] 且创建成功时）；之后的画面以 [`Packet::Shared`] 返回。
    pub fn shared_handles(&self) -> Option<SharedHandles> {
        #[cfg(windows)]
        {
            self.inner.shared_handles()
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    /// 实际是否在用硬件解码（要求了但设备不可用时为 false）。
    pub fn hardware(&self) -> bool {
        #[cfg(windows)]
        {
            self.inner.hardware
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// 时长（100 ns）；读不到时为 None。
    pub fn duration(&self) -> Option<i64> {
        self.inner.duration
    }

    /// 视频帧率（帧/秒，四舍五入）；读不到时为 None。
    pub fn fps(&self) -> Option<u32> {
        self.inner.fps
    }

    pub fn has_audio(&self) -> bool {
        self.inner.audio
    }

    /// 下一段数据；所有流都结束时返回 None。
    pub fn next(&mut self) -> Result<Option<Packet>, String> {
        loop {
            match self.inner.next()? {
                Some(Packet::Video { pts, .. } | Packet::Nv12 { pts, .. } | Packet::Shared { pts, .. }) if pts < self.skip_before => continue,
                other => return Ok(other),
            }
        }
    }

    /// 之后 [`Decoder::next`] 不再返回 `pts`（100 ns）早于它的画面。实时播放只需要其中一部分帧，
    /// 高帧率录屏逐帧转成 BGRA 跟不上；Windows 上被跳过的帧连拷贝和颜色转换都省掉。
    pub fn skip_video_before(&mut self, pts: i64) {
        self.skip_before = pts;
        #[cfg(windows)]
        {
            self.inner.skip_before = pts;
        }
    }

    /// 定位到 `pts`（100 ns）之前最近的关键帧，之后 [`Decoder::next`] 从那里继续；预览单帧用。
    /// 只读画面：定位后不再输出音频。
    pub fn seek(&mut self, pts: i64) -> Result<(), String> {
        self.inner.seek(pts.max(0))
    }
}

/// NV12（BT.601 有限范围）→ BGRA，只输出左上角 `width × height`；`stride` 为 Y 平面行字节数，
/// `rows` 为解码帧的总行数（UV 平面紧接在 `stride × rows` 之后）。
pub fn nv12_to_bgra(data: &[u8], stride: usize, rows: usize, width: u32, height: u32) -> Result<BgraImage, String> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || stride < w || rows < h || data.len() < stride * rows + stride * rows.div_ceil(2) {
        return Err("解码画面数据不完整。".into());
    }
    let mut image = BgraImage::new(width, height);
    let uv = &data[stride * rows..];
    // 按行分块多线程转换；每个块处理偶数行，色度行不跨块。
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 16);
    let per_thread = h.div_ceil(threads).next_multiple_of(2).max(2);
    std::thread::scope(|scope| {
        for (chunk_index, chunk) in image.data.chunks_mut(per_thread * w * 4).enumerate() {
            scope.spawn(move || {
                for (offset, out_row) in chunk.chunks_exact_mut(w * 4).enumerate() {
                    let y = chunk_index * per_thread + offset;
                    let luma = &data[y * stride..y * stride + w];
                    let chroma = &uv[(y / 2) * stride..];
                    for (x, out) in out_row.chunks_exact_mut(4).enumerate() {
                        let c = 298 * (i32::from(luma[x]) - 16);
                        let d = i32::from(chroma[x & !1]) - 128;
                        let e = i32::from(chroma[(x & !1) + 1]) - 128;
                        let clamp = |v: i32| ((v + 128) >> 8).clamp(0, 255) as u8;
                        out[0] = clamp(c + 516 * d);
                        out[1] = clamp(c - 100 * d - 208 * e);
                        out[2] = clamp(c + 409 * e);
                        out[3] = 255;
                    }
                }
            });
        }
    });
    Ok(image)
}

#[cfg(windows)]
mod platform {
    use super::{nv12_to_bgra, DecodeOptions, Nv12Frame, Packet};
    use std::{
        marker::PhantomData,
        path::Path,
        rc::Rc,
        sync::{
            atomic::{AtomicU64, Ordering},
            mpsc, Arc, Mutex,
        },
    };
    use windows::{
        core::{Interface, HSTRING, PCWSTR},
        Win32::{
            Foundation::{CloseHandle, E_FAIL, GENERIC_ALL, HANDLE, HMODULE, LUID},
            Graphics::{
                Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN},
                Direct3D11::*,
                Dxgi::{
                    Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC},
                    CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4, IDXGIResource1, DXGI_SHARED_RESOURCE_READ,
                    DXGI_SHARED_RESOURCE_WRITE,
                },
            },
            Media::MediaFoundation::*,
            System::Com::*,
        },
    };

    /// 共享纹理池的张数：解码线程到合成线程的队列（3）+ 合成线程正在处理的帧（1）+ GPU 在途帧（3）
    /// + 解码线程正在写的一张，再留两张余量。用满时解码线程等合成线程释放。
    const SHARED_SLOTS: usize = 10;

    fn failed() -> windows::core::Error {
        windows::core::Error::from_hresult(E_FAIL)
    }

    /// 解码器 D3D11 设备上的共享 NV12 纹理池与共享围栏：解码帧在显存里复制进空闲的一张，推进围栏，
    /// GPU 合成器（DX12）等围栏后直接采样；画面用完（合成器取回这一帧）后编号回到空闲队列。
    struct SharedPool {
        context: ID3D11DeviceContext4,
        device: ID3D11Device,
        fence: ID3D11Fence,
        fence_handle: HANDLE,
        textures: Vec<ID3D11Texture2D>,
        handles: Vec<HANDLE>,
        /// 纹理尺寸（录制尺寸补到偶数）与可见画面尺寸。
        size: (u32, u32),
        visible: (u32, u32),
        next_value: AtomicU64,
        free: Mutex<mpsc::Sender<usize>>,
        /// CPU 回退时回读用的暂存纹理，第一次需要时创建。
        staging: Mutex<Option<ID3D11Texture2D>>,
    }

    // SAFETY: D3D11 设备与围栏是自由线程的；立即上下文在创建设备后开启了多线程保护（ID3D11Multithread），
    // 解码线程的复制与合成线程的回读由运行时串行化；句柄只在 Drop 时关闭。
    unsafe impl Send for SharedPool {}
    unsafe impl Sync for SharedPool {}

    impl Drop for SharedPool {
        fn drop(&mut self) {
            unsafe {
                for handle in &self.handles {
                    let _ = CloseHandle(*handle);
                }
                let _ = CloseHandle(self.fence_handle);
            }
        }
    }

    /// 共享纹理池的句柄，交给 GPU 合成器导入；解码器（及其上的画面）存活期间有效。
    pub struct SharedHandles {
        pub fence: HANDLE,
        pub textures: Vec<HANDLE>,
        /// 纹理尺寸（偶数）。
        pub size: (u32, u32),
        _pool: Arc<SharedPool>,
    }

    // SAFETY: NT 句柄在整个进程内有效，可在任何线程使用；池由 Arc 持有，句柄不会提前关闭。
    unsafe impl Send for SharedHandles {}

    /// 共享纹理池里的一帧；释放时编号回到空闲队列。合成器必须在 GPU 读完后才释放它。
    pub struct SharedFrame {
        pool: Arc<SharedPool>,
        slot: usize,
        value: u64,
    }

    impl SharedFrame {
        pub fn slot(&self) -> usize {
            self.slot
        }

        /// 可见画面尺寸（录制尺寸）。
        pub fn visible(&self) -> (u32, u32) {
            self.pool.visible
        }

        /// 解码端复制完成时共享围栏的值；GPU 等到它再读这一张。
        pub fn fence_value(&self) -> u64 {
            self.value
        }

        /// 回读并在 CPU 上转成 BGRA（CPU 合成的回退）。
        pub fn read_bgra(&self) -> Result<super::BgraImage, String> {
            self.read_nv12()?.to_bgra()
        }

        /// 回读成 NV12（GPU 合成不可用或失败时的回退），经过一次显存到内存的复制。
        pub fn read_nv12(&self) -> Result<Nv12Frame, String> {
            let pool = &self.pool;
            let mut staging = pool.staging.lock().unwrap_or_else(|e| e.into_inner());
            unsafe {
                if staging.is_none() {
                    let desc = D3D11_TEXTURE2D_DESC {
                        Width: pool.size.0,
                        Height: pool.size.1,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: DXGI_FORMAT_NV12,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Usage: D3D11_USAGE_STAGING,
                        BindFlags: 0,
                        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                        MiscFlags: 0,
                    };
                    let mut texture = None;
                    pool.device.CreateTexture2D(&desc, None, Some(&mut texture)).map_err(native_error)?;
                    *staging = texture;
                }
                let target = staging.as_ref().ok_or("无法创建回读纹理。")?;
                pool.context.CopyResource(target, &pool.textures[self.slot]);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                pool.context.Map(target, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).map_err(native_error)?;
                // NV12 暂存纹理映射后 UV 平面紧接在 Y 平面（Height 行）之后，行距相同。
                let (pitch, rows) = (mapped.RowPitch as usize, pool.size.1 as usize);
                let len = pitch * (rows + rows / 2);
                let data = if mapped.pData.is_null() { Vec::new() } else { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), len).to_vec() };
                pool.context.Unmap(target, 0);
                crate::recording::stats::COPIES.gpu_readback(data.len());
                Nv12Frame::new(data, pitch, rows, pool.visible.0, pool.visible.1)
            }
        }
    }

    impl Drop for SharedFrame {
        fn drop(&mut self) {
            let _ = self.pool.free.lock().unwrap_or_else(|e| e.into_inner()).send(self.slot);
        }
    }

    /// 在解码器的设备上创建共享纹理池与围栏，返回池与空闲编号的接收端。
    unsafe fn shared_pool(device: &ID3D11Device, visible: (u32, u32)) -> windows::core::Result<(Arc<SharedPool>, mpsc::Receiver<usize>)> {
        let size = ((visible.0 + 1) & !1, (visible.1 + 1) & !1);
        let context: ID3D11DeviceContext4 = device.GetImmediateContext()?.cast()?;
        let mut fence: Option<ID3D11Fence> = None;
        device.cast::<ID3D11Device5>()?.CreateFence(0, D3D11_FENCE_FLAG_SHARED, &mut fence)?;
        let fence = fence.ok_or_else(failed)?;
        let fence_handle = fence.CreateSharedHandle(None, GENERIC_ALL.0, PCWSTR::null())?;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0) as u32,
        };
        let (free_tx, free_rx) = mpsc::channel();
        let mut pool = SharedPool {
            context,
            device: device.clone(),
            fence,
            fence_handle,
            textures: Vec::with_capacity(SHARED_SLOTS),
            handles: Vec::with_capacity(SHARED_SLOTS),
            size,
            visible,
            next_value: AtomicU64::new(0),
            free: Mutex::new(free_tx),
            staging: Mutex::new(None),
        };
        for slot in 0..SHARED_SLOTS {
            let mut texture = None;
            device.CreateTexture2D(&desc, None, Some(&mut texture))?;
            let texture = texture.ok_or_else(failed)?;
            let access = DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0;
            // 句柄先记进池里，后面任何一步失败时由池的 Drop 关闭。
            pool.handles.push(texture.cast::<IDXGIResource1>()?.CreateSharedHandle(None, access, PCWSTR::null())?);
            pool.textures.push(texture);
            pool.free.lock().unwrap_or_else(|e| e.into_inner()).send(slot).map_err(|_| failed())?;
        }
        Ok((Arc::new(pool), free_rx))
    }

    fn native_error(error: windows::core::Error) -> String {
        format!("无法读取录屏文件：{error}")
    }

    /// 与编码器相同：线程 COM 初始化与 MF 引用计数配对，读取器先于它释放。
    struct Runtime(PhantomData<Rc<()>>);
    impl Runtime {
        fn new() -> Result<Self, String> {
            unsafe {
                CoInitializeEx(None, COINIT_MULTITHREADED).ok().map_err(native_error)?;
                if let Err(error) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
                    CoUninitialize();
                    return Err(native_error(error));
                }
            }
            Ok(Self(PhantomData))
        }
    }
    impl Drop for Runtime {
        fn drop(&mut self) {
            unsafe {
                let _ = MFShutdown();
                CoUninitialize();
            }
        }
    }

    const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;

    pub struct Reader {
        // 字段按声明顺序释放：reader 必须先于设备管理器与 runtime。
        reader: IMFSourceReader,
        /// 共享纹理池与空闲编号（零拷贝解码）；读取器释放后再释放。
        shared: Option<(Arc<SharedPool>, mpsc::Receiver<usize>)>,
        _manager: Option<IMFDXGIDeviceManager>,
        /// 实际在用硬件解码。
        pub hardware: bool,
        /// 视频以 NV12 原样返回。
        nv12: bool,
        size: (u32, u32),
        /// ReadSample 报告的实际流下标中，首个视频流的下标。
        video_stream: u32,
        /// 解码帧尺寸（可能按 16 对齐补高）与 Y 平面行字节数。
        frame: (u32, u32, usize),
        pub duration: Option<i64>,
        pub fps: Option<u32>,
        /// 早于它的画面不拷贝、不转换（由 [`super::Decoder::skip_video_before`] 设置）。
        pub skip_before: i64,
        pub audio: bool,
        video_done: bool,
        audio_done: bool,
        _runtime: Runtime,
    }

    impl Reader {
        pub fn open(path: &Path, size: (u32, u32), options: DecodeOptions) -> Result<Self, String> {
            let runtime = Runtime::new()?;
            unsafe {
                let url = HSTRING::from(path.as_os_str());
                // 硬件解码任何一步失败（没有 D3D11 视频设备、解码器不接受）都退回软件解码。
                let hardware = options.hardware.then(|| hardware_reader(&url, options.gpu_adapter)).and_then(|attempt| match attempt {
                    Ok(pair) => Some(pair),
                    Err(error) => {
                        log::info!("event=recording.decode_hardware_unavailable module=recording reason={error:?}");
                        None
                    }
                });
                let (reader, manager, device) = match hardware {
                    Some((reader, manager, device)) => (reader, Some(manager), Some(device)),
                    None => (video_reader(&url, None).map_err(native_error)?, None, None),
                };
                // 零拷贝：解码设备就在合成器的显卡上时建共享纹理池；失败时画面照常回读。
                let shared = match (&device, options.gpu_adapter) {
                    (Some((device, on_gpu_adapter)), Some(_)) if *on_gpu_adapter => match shared_pool(device, size) {
                        Ok(pool) => Some(pool),
                        Err(error) => {
                            log::info!("event=recording.decode_shared_unavailable module=recording reason={error:?}");
                            None
                        }
                    },
                    _ => None,
                };
                // 没有音轨或无法转为 PCM 时只处理视频。
                let audio = (|| -> windows::core::Result<()> {
                    reader.SetStreamSelection(AUDIO, true)?;
                    let pcm = MFCreateMediaType()?;
                    pcm.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                    pcm.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
                    pcm.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, crate::recording::audio::CHANNELS as u32)?;
                    pcm.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, crate::recording::audio::RATE)?;
                    pcm.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                    reader.SetCurrentMediaType(AUDIO, None, &pcm)
                })()
                .is_ok();
                if !audio {
                    let _ = reader.SetStreamSelection(AUDIO, false);
                }
                let duration = reader
                    .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
                    .ok()
                    .and_then(|value| u64::try_from(&value).ok())
                    .and_then(|value| i64::try_from(value).ok());
                let video_stream = video_index(&reader)?;
                let mut this = Self {
                    reader,
                    shared,
                    hardware: manager.is_some(),
                    _manager: manager,
                    nv12: options.nv12,
                    size,
                    video_stream,
                    frame: (0, 0, 0),
                    duration,
                    fps: None,
                    audio,
                    video_done: false,
                    audio_done: !audio,
                    skip_before: i64::MIN,
                    _runtime: runtime,
                };
                this.read_video_type()?;
                Ok(this)
            }
        }

        /// 当前视频输出类型的帧尺寸、行跨度与帧率；类型变化（分辨率改变）时重新读取。
        fn read_video_type(&mut self) -> Result<(), String> {
            unsafe {
                let current = self.reader.GetCurrentMediaType(VIDEO).map_err(native_error)?;
                let packed = current.GetUINT64(&MF_MT_FRAME_SIZE).map_err(native_error)?;
                let (width, height) = ((packed >> 32) as u32, packed as u32);
                if width < self.size.0 || height < self.size.1 {
                    return Err("录屏文件的画面尺寸与光标轨道不一致。".into());
                }
                let stride = current
                    .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                    .ok()
                    .map(|v| (v as i32).unsigned_abs() as usize)
                    .filter(|&s| s >= width as usize)
                    .unwrap_or(width as usize);
                self.frame = (width, height, stride);
                if let Ok(rate) = current.GetUINT64(&MF_MT_FRAME_RATE) {
                    let (num, den) = ((rate >> 32) as u32, rate as u32);
                    if num > 0 && den > 0 {
                        self.fps = Some(((num + den / 2) / den).clamp(1, 240));
                    }
                }
            }
            Ok(())
        }

        pub fn seek(&mut self, pts: i64) -> Result<(), String> {
            unsafe {
                if self.audio {
                    let _ = self.reader.SetStreamSelection(AUDIO, false);
                }
                let position = windows::Win32::System::Com::StructuredStorage::PROPVARIANT::from(pts);
                self.reader.SetCurrentPosition(&windows::core::GUID::zeroed(), &position).map_err(native_error)?;
            }
            self.video_done = false;
            self.audio_done = true;
            Ok(())
        }

        pub fn next(&mut self) -> Result<Option<Packet>, String> {
            loop {
                if self.video_done && self.audio_done {
                    return Ok(None);
                }
                let (mut stream, mut flags, mut pts, mut sample) = (0u32, 0u32, 0i64, None);
                unsafe {
                    self.reader
                        .ReadSample(
                            MF_SOURCE_READER_ANY_STREAM.0 as u32,
                            0,
                            Some(&mut stream),
                            Some(&mut flags),
                            Some(&mut pts),
                            Some(&mut sample),
                        )
                        .map_err(native_error)?;
                }
                if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                    return Err("录屏文件解码失败。".into());
                }
                let video = stream == self.video_stream;
                if video && flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                    self.read_video_type()?;
                }
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    if video {
                        self.video_done = true;
                    } else {
                        self.audio_done = true;
                    }
                }
                let Some(sample) = sample else { continue };
                if video && pts < self.skip_before {
                    continue;
                }
                if video {
                    if let Some(frame) = unsafe { self.share(&sample)? } {
                        return Ok(Some(Packet::Shared { pts, frame }));
                    }
                }
                let bytes = unsafe { contiguous(&sample)? };
                if video {
                    let (_, rows, stride) = self.frame;
                    // MF 缓冲 → Vec 一次整帧复制；硬件解码时 Lock 先把显存里的画面回读到内存。
                    crate::recording::stats::COPIES.cpu_copy(bytes.len());
                    if self.hardware {
                        crate::recording::stats::COPIES.gpu_readback(bytes.len());
                    }
                    if self.nv12 {
                        let frame = Nv12Frame::new(bytes, stride, rows as usize, self.size.0, self.size.1)?;
                        return Ok(Some(Packet::Nv12 { pts, frame }));
                    }
                    // 第二次整帧复制：NV12 → BGRA。
                    let image = nv12_to_bgra(&bytes, stride, rows as usize, self.size.0, self.size.1)?;
                    crate::recording::stats::COPIES.cpu_copy(image.data.len());
                    return Ok(Some(Packet::Video { pts, image }));
                }
                let samples = bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
                return Ok(Some(Packet::Audio { samples }));
            }
        }

    }

    impl Reader {
        pub fn shared_handles(&self) -> Option<SharedHandles> {
            let (pool, _) = self.shared.as_ref()?;
            Some(SharedHandles { fence: pool.fence_handle, textures: pool.handles.clone(), size: pool.size, _pool: Arc::clone(pool) })
        }

        /// 把显存里的解码帧复制进一张空闲的共享纹理并推进围栏；样本不在显存（软件解码器）时返回 None。
        /// 池用满时等合成线程释放一张。
        unsafe fn share(&self, sample: &IMFSample) -> Result<Option<SharedFrame>, String> {
            let Some((pool, free)) = self.shared.as_ref() else { return Ok(None) };
            let buffer = sample.GetBufferByIndex(0).map_err(native_error)?;
            let Ok(dxgi) = buffer.cast::<IMFDXGIBuffer>() else { return Ok(None) };
            let mut raw = std::ptr::null_mut();
            dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw).map_err(native_error)?;
            let texture = ID3D11Texture2D::from_raw(raw);
            let index = dxgi.GetSubresourceIndex().map_err(native_error)?;
            let slot = free.recv().map_err(|_| "共享纹理池已关闭。".to_string())?;
            let frame = SharedFrame { pool: Arc::clone(pool), slot, value: pool.next_value.fetch_add(1, Ordering::Relaxed) + 1 };
            let region = D3D11_BOX { left: 0, top: 0, front: 0, right: pool.size.0, bottom: pool.size.1, back: 1 };
            pool.context.CopySubresourceRegion(&pool.textures[slot], 0, 0, 0, 0, &texture, index, Some(&region));
            pool.context.Signal(&pool.fence, frame.value).map_err(native_error)?;
            pool.context.Flush();
            Ok(Some(frame))
        }
    }

    /// 只选中视频流并要求 NV12 输出的 Source Reader；`attributes` 带硬件解码设置。
    unsafe fn video_reader(url: &HSTRING, attributes: Option<&IMFAttributes>) -> windows::core::Result<IMFSourceReader> {
        let reader = MFCreateSourceReaderFromURL(url, attributes)?;
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(VIDEO, true)?;
        let video = MFCreateMediaType()?;
        video.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        video.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        reader.SetCurrentMediaType(VIDEO, None, &video)?;
        Ok(reader)
    }

    /// 指定 LUID 的适配器；找不到时返回 None（改用默认显卡）。
    unsafe fn adapter_by_luid(luid: i64) -> Option<IDXGIAdapter> {
        let factory: IDXGIFactory4 = CreateDXGIFactory1().ok()?;
        factory.EnumAdapterByLuid(LUID { LowPart: luid as u32, HighPart: (luid >> 32) as i32 }).ok()
    }

    /// 用 D3D11 视频设备做硬件解码的 Source Reader；设备管理器须与读取器同生命周期。
    /// `adapter` 为 GPU 合成所在显卡的 LUID，返回的布尔值表示设备确实建在那块显卡上（可以共享纹理）。
    unsafe fn hardware_reader(
        url: &HSTRING,
        adapter: Option<i64>,
    ) -> windows::core::Result<(IMFSourceReader, IMFDXGIDeviceManager, (ID3D11Device, bool))> {
        let adapter = adapter.and_then(|luid| adapter_by_luid(luid));
        let mut device = None;
        D3D11CreateDevice(
            adapter.as_ref(),
            // 指定适配器时驱动类型必须为 UNKNOWN。
            if adapter.is_some() { D3D_DRIVER_TYPE_UNKNOWN } else { D3D_DRIVER_TYPE_HARDWARE },
            HMODULE::default(),
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
        let device = device.ok_or_else(|| windows::core::Error::from_hresult(E_FAIL))?;
        // 解码器在 MF 的工作线程上使用这个设备，读取在本线程，必须开启多线程保护。
        let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        let (mut token, mut manager) = (0u32, None);
        MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
        let manager = manager.ok_or_else(|| windows::core::Error::from_hresult(E_FAIL))?;
        manager.ResetDevice(&device, token)?;
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 2)?;
        let attributes = attributes.ok_or_else(|| windows::core::Error::from_hresult(E_FAIL))?;
        attributes.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &manager)?;
        attributes.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
        let reader = video_reader(url, Some(&attributes))?;
        Ok((reader, manager, (device, adapter.is_some())))
    }

    /// Source Reader 返回的是实际流下标；首个视频流下标在打开后固定。
    fn video_index(reader: &IMFSourceReader) -> Result<u32, String> {
        unsafe {
            let mut index = 0;
            while let Ok(native) = reader.GetNativeMediaType(index, 0) {
                if native.GetMajorType().map_err(native_error)? == MFMediaType_Video {
                    return Ok(index);
                }
                index += 1;
            }
        }
        Err("录屏文件没有视频流。".into())
    }

    /// 复制样本内容后立即解锁，返回的数据不再引用 MF 缓冲。
    unsafe fn contiguous(sample: &IMFSample) -> Result<Vec<u8>, String> {
        let buffer = sample.ConvertToContiguousBuffer().map_err(native_error)?;
        let mut pointer = std::ptr::null_mut();
        let mut length = 0;
        buffer.Lock(&mut pointer, None, Some(&mut length)).map_err(native_error)?;
        let bytes = if pointer.is_null() { Vec::new() } else { std::slice::from_raw_parts(pointer, length as usize).to_vec() };
        buffer.Unlock().map_err(native_error)?;
        Ok(bytes)
    }
}

/// 按行复制交错的 BGRx / BGRA 画面并裁到 `width × height`，alpha 统一为不透明。
///
/// 允许解码帧比 `height` 少一行，缺的最后一行重复上一行：旧版 macOS 录屏把奇数高度交给 H.264，
/// 编码器裁掉了一行，视频比光标轨道记录的尺寸矮 1 像素；这样这些录像仍能在录屏编辑中打开。
#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn copy_bgra(data: &[u8], stride: usize, rows: usize, width: u32, height: u32) -> Result<BgraImage, String> {
    let (w, h) = (width as usize, height as usize);
    let available = rows.min(h);
    if w == 0 || h == 0 || stride < w * 4 || available == 0 || available + 1 < h || data.len() < stride * (available - 1) + w * 4 {
        return Err("解码画面数据不完整。".into());
    }
    let mut image = BgraImage::new(width, height);
    crate::recording::stats::COPIES.cpu_copy(w * h * 4);
    for (y, out) in image.data.chunks_exact_mut(w * 4).enumerate() {
        let source = y.min(available - 1);
        out.copy_from_slice(&data[source * stride..source * stride + w * 4]);
        for pixel in out.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
    }
    Ok(image)
}

#[cfg(target_os = "macos")]
mod platform {
    //! AVAssetReader：视频输出 32BGRA，音频输出 48 kHz 双声道交错 PCM16。两路按时间先后交错返回。
    //! 定位时重建读取器并设置时间范围（AVAssetReader 开始读取后不能再定位）。
    use super::{copy_bgra, Packet};
    use crate::macos::{ns_string, CMTime, Id};
    use objc2::{
        class,
        encode::{Encode, Encoding, RefEncode},
        msg_send,
        rc::{Allocated, Retained},
        runtime::{AnyObject, Bool},
    };
    use std::{ffi::c_void, path::Path};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CMTimeRange {
        start: CMTime,
        duration: CMTime,
    }
    unsafe impl Encode for CMTimeRange {
        const ENCODING: Encoding = Encoding::Struct("?", &[CMTime::ENCODING, CMTime::ENCODING]);
    }

    /// `CMSampleBufferRef` 指向的不透明结构；声明正确的类型编码，调试构建里 objc2 会校验消息返回类型。
    #[repr(C)]
    struct OpaqueCMSampleBuffer {
        _private: [u8; 0],
    }
    unsafe impl RefEncode for OpaqueCMSampleBuffer {
        const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("opaqueCMSampleBuffer", &[]));
    }

    #[link(name = "AVFoundation", kind = "framework")]
    extern "C" {
        static AVMediaTypeVideo: Id;
        static AVMediaTypeAudio: Id;
        static AVFormatIDKey: Id;
        static AVSampleRateKey: Id;
        static AVNumberOfChannelsKey: Id;
        static AVLinearPCMBitDepthKey: Id;
        static AVLinearPCMIsFloatKey: Id;
        static AVLinearPCMIsBigEndianKey: Id;
        static AVLinearPCMIsNonInterleaved: Id;
    }
    #[link(name = "CoreVideo", kind = "framework")]
    extern "C" {
        static kCVPixelBufferPixelFormatTypeKey: Id;
        static kCVPixelBufferIOSurfacePropertiesKey: Id;
        static kCVPixelBufferMetalCompatibilityKey: Id;
        fn CVPixelBufferGetIOSurface(buffer: *mut c_void) -> *mut c_void;
        fn CVPixelBufferGetWidth(buffer: *mut c_void) -> usize;
        fn CVPixelBufferRetain(buffer: *mut c_void) -> *mut c_void;
        fn CVPixelBufferRelease(buffer: *mut c_void);
        fn CVPixelBufferLockBaseAddress(buffer: *mut c_void, flags: u64) -> i32;
        fn CVPixelBufferUnlockBaseAddress(buffer: *mut c_void, flags: u64) -> i32;
        fn CVPixelBufferGetBaseAddress(buffer: *mut c_void) -> *mut c_void;
        fn CVPixelBufferGetBytesPerRow(buffer: *mut c_void) -> usize;
        fn CVPixelBufferGetHeight(buffer: *mut c_void) -> usize;
    }
    #[link(name = "CoreMedia", kind = "framework")]
    extern "C" {
        fn CMSampleBufferGetImageBuffer(buffer: *mut c_void) -> *mut c_void;
        fn CMSampleBufferGetDataBuffer(buffer: *mut c_void) -> *mut c_void;
        fn CMSampleBufferGetPresentationTimeStamp(buffer: *mut c_void) -> CMTime;
        fn CMBlockBufferGetDataLength(buffer: *mut c_void) -> usize;
        fn CMBlockBufferCopyDataBytes(buffer: *mut c_void, offset: usize, length: usize, destination: *mut c_void) -> i32;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(value: *const c_void);
    }

    /// kCVPixelFormatType_32BGRA = 'BGRA'；'lpcm'。
    const BGRA: i64 = 0x4247_5241;
    const LINEAR_PCM: i64 = 0x6C70_636D;

    unsafe fn number(value: i64) -> Id {
        msg_send![class!(NSNumber), numberWithLongLong: value]
    }

    unsafe fn dictionary(pairs: &[(Id, Id)]) -> Id {
        let keys: Vec<Id> = pairs.iter().map(|p| p.0).collect();
        let values: Vec<Id> = pairs.iter().map(|p| p.1).collect();
        msg_send![class!(NSDictionary), dictionaryWithObjects: crate::macos::ns_array(&values), forKeys: crate::macos::ns_array(&keys)]
    }

    unsafe fn first_track(asset: Id, kind: Id) -> Id {
        let tracks: Id = msg_send![asset, tracksWithMediaType: kind];
        if tracks.is_null() {
            return std::ptr::null_mut();
        }
        msg_send![tracks, firstObject]
    }

    /// IOSurface 上的一帧 BGRA 像素缓冲（macOS 零拷贝解码）；持有一个引用，释放时归还解码器的缓冲池。
    /// GPU 合成器读完（取回这一帧）之前不得释放。
    pub struct SharedFrame {
        buffer: *mut c_void,
        visible: (u32, u32),
    }

    // SAFETY: CVPixelBuffer 的引用计数与只读访问是线程安全的；解码线程交出后不再碰它。
    unsafe impl Send for SharedFrame {}

    impl SharedFrame {
        pub fn visible(&self) -> (u32, u32) {
            self.visible
        }

        /// 画面所在 IOSurface（`IOSurfaceRef` 的地址），在这一帧存活期间有效。
        pub fn iosurface(&self) -> usize {
            unsafe { CVPixelBufferGetIOSurface(self.buffer) as usize }
        }

        /// 复制成内存里的 BGRA（GPU 合成不可用或失败时的回退）。
        pub fn read_bgra(&self) -> Result<crate::recording::frame::BgraImage, String> {
            unsafe {
                CVPixelBufferLockBaseAddress(self.buffer, 1);
                let base = CVPixelBufferGetBaseAddress(self.buffer) as *const u8;
                let stride = CVPixelBufferGetBytesPerRow(self.buffer);
                let rows = CVPixelBufferGetHeight(self.buffer);
                let image = if base.is_null() {
                    Err("录屏文件解码失败。".to_string())
                } else {
                    copy_bgra(std::slice::from_raw_parts(base, stride * rows), stride, rows, self.visible.0, self.visible.1)
                };
                CVPixelBufferUnlockBaseAddress(self.buffer, 1);
                image
            }
        }
    }

    impl Drop for SharedFrame {
        fn drop(&mut self) {
            unsafe { CVPixelBufferRelease(self.buffer) };
        }
    }

    pub struct Reader {
        asset: Retained<AnyObject>,
        reader: Retained<AnyObject>,
        video: Retained<AnyObject>,
        audio_output: Option<Retained<AnyObject>>,
        size: (u32, u32),
        /// 画面放在 IOSurface 上，尺寸相符时整帧交给 GPU（见 [`super::DecodeOptions::iosurface`]）。
        iosurface: bool,
        /// 已取出但还没返回的一段（另一路时间更早时先返回那一路）。
        pending_video: Option<(i64, *mut c_void)>,
        pending_audio: Option<(i64, *mut c_void)>,
        video_done: bool,
        audio_done: bool,
        pub duration: Option<i64>,
        pub fps: Option<u32>,
        pub audio: bool,
    }

    impl Drop for Reader {
        fn drop(&mut self) {
            unsafe {
                for buffer in [self.pending_video.take(), self.pending_audio.take()].into_iter().flatten() {
                    CFRelease(buffer.1);
                }
                let _: () = msg_send![&*self.reader, cancelReading];
            }
        }
    }

    impl Reader {
        pub fn open(path: &Path, size: (u32, u32), iosurface: bool) -> Result<Self, String> {
            let path = path.to_str().ok_or("录屏路径包含无法识别的字符。")?;
            objc2::rc::autoreleasepool(|_| unsafe {
                let url: Id = msg_send![class!(NSURL), fileURLWithPath: ns_string(path)];
                let asset: Option<Retained<AnyObject>> = msg_send![class!(AVURLAsset), URLAssetWithURL: url, options: std::ptr::null_mut::<AnyObject>()];
                let asset = asset.ok_or("无法打开录屏文件。")?;
                let track = first_track(&*asset as *const AnyObject as Id, AVMediaTypeVideo);
                if track.is_null() {
                    return Err("录屏文件没有视频流。".into());
                }
                let rate: f32 = msg_send![track, nominalFrameRate];
                let duration: CMTime = msg_send![&*asset, duration];
                let audio_track = first_track(&*asset as *const AnyObject as Id, AVMediaTypeAudio);
                let (reader, video, audio_output) = build(&asset, track, audio_track, None, iosurface)?;
                Ok(Self {
                    asset,
                    reader,
                    video,
                    iosurface,
                    audio: audio_output.is_some(),
                    audio_output,
                    size,
                    pending_video: None,
                    pending_audio: None,
                    video_done: false,
                    audio_done: false,
                    duration: duration.ticks(),
                    fps: (rate > 0.0).then(|| (rate.round() as u32).clamp(1, 240)),
                })
            })
        }

        pub fn seek(&mut self, pts: i64) -> Result<(), String> {
            objc2::rc::autoreleasepool(|_| unsafe {
                let asset = &*self.asset as *const AnyObject as Id;
                let track = first_track(asset, AVMediaTypeVideo);
                let range = CMTimeRange {
                    start: CMTime::from_ticks(pts),
                    duration: CMTime::from_ticks(self.duration.map_or(i64::MAX / 4, |d| (d - pts).max(1))),
                };
                let (reader, video, _) = build(&self.asset, track, std::ptr::null_mut(), Some(range), self.iosurface)?;
                for buffer in [self.pending_video.take(), self.pending_audio.take()].into_iter().flatten() {
                    CFRelease(buffer.1);
                }
                let _: () = msg_send![&*self.reader, cancelReading];
                self.reader = reader;
                self.video = video;
                self.audio_output = None;
                self.video_done = false;
                self.audio_done = true;
                Ok(())
            })
        }

        pub fn next(&mut self) -> Result<Option<Packet>, String> {
            objc2::rc::autoreleasepool(|_| unsafe {
                if self.pending_video.is_none() && !self.video_done {
                    self.pending_video = copy_next(&self.video);
                    self.video_done = self.pending_video.is_none();
                }
                if self.pending_audio.is_none() && !self.audio_done {
                    match &self.audio_output {
                        Some(output) => {
                            self.pending_audio = copy_next(output);
                            self.audio_done = self.pending_audio.is_none();
                        }
                        None => self.audio_done = true,
                    }
                }
                let status: isize = msg_send![&*self.reader, status];
                // AVAssetReaderStatusFailed = 3。
                if status == 3 {
                    return Err("录屏文件解码失败。".into());
                }
                let take_audio = match (self.pending_video, self.pending_audio) {
                    (None, None) => return Ok(None),
                    (Some(_), None) => false,
                    (None, Some(_)) => true,
                    (Some((video, _)), Some((audio, _))) => audio < video,
                };
                if take_audio {
                    let (_, buffer) = self.pending_audio.take().expect("已检查");
                    let block = CMSampleBufferGetDataBuffer(buffer);
                    let mut bytes = vec![0u8; if block.is_null() { 0 } else { CMBlockBufferGetDataLength(block) }];
                    if !bytes.is_empty() {
                        CMBlockBufferCopyDataBytes(block, 0, bytes.len(), bytes.as_mut_ptr().cast());
                    }
                    CFRelease(buffer);
                    let samples = bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
                    return Ok(Some(Packet::Audio { samples }));
                }
                let (pts, buffer) = self.pending_video.take().expect("已检查");
                let pixels = CMSampleBufferGetImageBuffer(buffer);
                // 零拷贝：像素缓冲在 IOSurface 上且正好是录制尺寸时整帧交出，不复制像素。
                if self.iosurface
                    && !pixels.is_null()
                    && !CVPixelBufferGetIOSurface(pixels).is_null()
                    && CVPixelBufferGetWidth(pixels) == self.size.0 as usize
                    && CVPixelBufferGetHeight(pixels) == self.size.1 as usize
                {
                    let frame = SharedFrame { buffer: CVPixelBufferRetain(pixels), visible: self.size };
                    CFRelease(buffer);
                    return Ok(Some(Packet::Shared { pts, frame }));
                }
                let result = if pixels.is_null() {
                    Err("录屏文件解码失败。".to_string())
                } else {
                    CVPixelBufferLockBaseAddress(pixels, 1);
                    let base = CVPixelBufferGetBaseAddress(pixels) as *const u8;
                    let stride = CVPixelBufferGetBytesPerRow(pixels);
                    let rows = CVPixelBufferGetHeight(pixels);
                    let image = if base.is_null() {
                        Err("录屏文件解码失败。".to_string())
                    } else {
                        copy_bgra(std::slice::from_raw_parts(base, stride * rows), stride, rows, self.size.0, self.size.1)
                    };
                    CVPixelBufferUnlockBaseAddress(pixels, 1);
                    image
                };
                CFRelease(buffer);
                Ok(Some(Packet::Video { pts, image: result? }))
            })
        }
    }

    /// 取下一段样本及其时间（100 ns）；读完或出错时为 None。返回的缓冲由调用方 CFRelease。
    unsafe fn copy_next(output: &AnyObject) -> Option<(i64, *mut c_void)> {
        let buffer: *mut OpaqueCMSampleBuffer = msg_send![output, copyNextSampleBuffer];
        let buffer = buffer.cast::<c_void>();
        if buffer.is_null() {
            return None;
        }
        let pts = CMSampleBufferGetPresentationTimeStamp(buffer).ticks().unwrap_or(0);
        Some((pts, buffer))
    }

    type Outputs = (Retained<AnyObject>, Retained<AnyObject>, Option<Retained<AnyObject>>);

    /// 新建读取器：视频 BGRA 输出，有音轨时再加 PCM 输出；`range` 为定位后的读取范围。
    unsafe fn build(asset: &AnyObject, video_track: Id, audio_track: Id, range: Option<CMTimeRange>, iosurface: bool) -> Result<Outputs, String> {
        let mut error: Id = std::ptr::null_mut();
        let allocated: Allocated<AnyObject> = msg_send![class!(AVAssetReader), alloc];
        let reader: Option<Retained<AnyObject>> = msg_send![allocated, initWithAsset: asset, error: &mut error as *mut Id];
        let reader = reader.ok_or("无法读取录屏文件。")?;
        let video_settings = if iosurface {
            // 空的 IOSurface 属性字典表示“放在 IOSurface 上”，并要求能包装成 Metal 纹理。
            let empty: Id = msg_send![class!(NSDictionary), dictionary];
            let yes: Id = msg_send![class!(NSNumber), numberWithBool: Bool::YES];
            dictionary(&[
                (kCVPixelBufferPixelFormatTypeKey, number(BGRA)),
                (kCVPixelBufferIOSurfacePropertiesKey, empty),
                (kCVPixelBufferMetalCompatibilityKey, yes),
            ])
        } else {
            dictionary(&[(kCVPixelBufferPixelFormatTypeKey, number(BGRA))])
        };
        let video: Option<Retained<AnyObject>> =
            msg_send![class!(AVAssetReaderTrackOutput), assetReaderTrackOutputWithTrack: video_track, outputSettings: video_settings];
        let video = video.ok_or("无法读取录屏画面。")?;
        let _: () = msg_send![&*video, setAlwaysCopiesSampleData: Bool::NO];
        let _: () = msg_send![&*reader, addOutput: &*video];
        let mut audio = None;
        if !audio_track.is_null() {
            let settings = dictionary(&[
                (AVFormatIDKey, number(LINEAR_PCM)),
                (AVSampleRateKey, number(i64::from(crate::recording::audio::RATE))),
                (AVNumberOfChannelsKey, number(crate::recording::audio::CHANNELS as i64)),
                (AVLinearPCMBitDepthKey, number(16)),
                (AVLinearPCMIsFloatKey, number(0)),
                (AVLinearPCMIsBigEndianKey, number(0)),
                (AVLinearPCMIsNonInterleaved, number(0)),
            ]);
            let output: Option<Retained<AnyObject>> =
                msg_send![class!(AVAssetReaderTrackOutput), assetReaderTrackOutputWithTrack: audio_track, outputSettings: settings];
            if let Some(output) = output {
                let can_add: Bool = msg_send![&*reader, canAddOutput: &*output];
                if can_add.as_bool() {
                    let _: () = msg_send![&*reader, addOutput: &*output];
                    audio = Some(output);
                }
            }
        }
        if let Some(range) = range {
            let _: () = msg_send![&*reader, setTimeRange: range];
        }
        let started: Bool = msg_send![&*reader, startReading];
        if !started.as_bool() {
            return Err("无法读取录屏文件。".into());
        }
        Ok((reader, video, audio))
    }
}

#[cfg(target_os = "linux")]
mod platform {
    //! GStreamer：filesrc → decodebin，视频经 videoconvert 输出 BGRx，音频经 audioconvert / audioresample
    //! 输出 48 kHz 双声道 S16LE。两个 appsink 都不参与预滚（没有音轨时不会卡住），按需拉取。
    use super::{copy_bgra, Nv12Frame, Packet};
    use crate::recording::frame::BgraImage;
    use gstreamer as gst;
    use gstreamer::prelude::*;
    use gstreamer_allocators as gst_allocators;
    use gstreamer_app as gst_app;
    use gstreamer_video as gst_video;
    use std::{
        collections::VecDeque,
        path::Path,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        },
    };

    const TIMEOUT: gst::ClockTime = gst::ClockTime::from_seconds(10);

    /// 解码器导出的一帧 NV12 DMA-BUF（Linux 零拷贝解码）；持有样本，fd 在它存活期间有效。
    /// GPU 合成器读完（取回这一帧）之前不得释放。
    pub struct SharedFrame {
        _sample: gst::Sample,
        buffer: snap_gpu::DmaBufNv12,
        visible: (u32, u32),
        /// 可以映射到内存读取（线性修饰符），CPU 回退时用。
        linear: bool,
    }

    impl SharedFrame {
        /// 从 DMA_DRM 样本取 fd、平面布局与修饰符；不是单块 DMA-BUF 或缺少平面信息时返回 None。
        fn from_sample(sample: gst::Sample, visible: (u32, u32)) -> Option<Self> {
            let structure = sample.caps()?.structure(0)?;
            // "NV12" 表示线性；"NV12:0x…" 带格式修饰符。
            let drm = structure.get::<&str>("drm-format").ok()?;
            let modifier = match drm.split_once(':') {
                None if drm == "NV12" => 0,
                Some(("NV12", hex)) => u64::from_str_radix(hex.trim_start_matches("0x"), 16).ok()?,
                _ => return None,
            };
            let buffer = sample.buffer()?;
            if buffer.n_memory() != 1 {
                return None;
            }
            let fd = buffer.peek_memory(0).downcast_memory_ref::<gst_allocators::DmaBufMemory>()?.fd();
            let meta = buffer.meta::<gst_video::VideoMeta>()?;
            let (offsets, strides) = (meta.offset(), meta.stride());
            if offsets.len() < 2 || strides.len() < 2 || strides[0] <= 0 || strides[1] <= 0 {
                return None;
            }
            let planes = [(offsets[0] as u64, strides[0] as u64), (offsets[1] as u64, strides[1] as u64)];
            Some(Self { buffer: snap_gpu::DmaBufNv12 { fd, modifier, planes }, visible, linear: modifier == 0, _sample: sample })
        }

        pub fn visible(&self) -> (u32, u32) {
            self.visible
        }

        /// 交给 GPU 合成器导入的 DMA-BUF。
        pub fn dmabuf(&self) -> snap_gpu::DmaBufNv12 {
            self.buffer
        }

        /// 映射后复制成内存里的 BGRA（GPU 合成不可用或失败时的回退）；只支持线性布局。
        pub fn read_bgra(&self) -> Result<BgraImage, String> {
            if !self.linear {
                return Err("非线性 DMA-BUF 无法在 CPU 上读取。".into());
            }
            let buffer = self._sample.buffer().ok_or("录屏文件解码失败。")?;
            let map = buffer.map_readable().map_err(|_| "无法映射 DMA-BUF。")?;
            let data = map.as_slice();
            let (w, h) = (self.visible.0 as usize, self.visible.1 as usize);
            let width = w.next_multiple_of(2);
            let rows = h.div_ceil(2);
            let mut tight = Vec::with_capacity(width * (h + rows));
            for (plane, count) in [(0, h), (1, rows)] {
                let (offset, stride) = (self.buffer.planes[plane].0 as usize, self.buffer.planes[plane].1 as usize);
                for y in 0..count {
                    let start = offset + y * stride;
                    tight.extend_from_slice(data.get(start..start + width).ok_or("DMA-BUF 数据不完整。")?);
                }
            }
            crate::recording::stats::COPIES.gpu_readback(tight.len());
            Nv12Frame::new(tight, width, h, self.visible.0, self.visible.1)?.to_bgra()
        }
    }

    pub struct Reader {
        pipeline: gst::Pipeline,
        video_sink: gst_app::AppSink,
        audio_sink: gst_app::AppSink,
        audio_linked: Arc<AtomicBool>,
        size: (u32, u32),
        /// 画面以 DMA-BUF 交出（见 [`super::DecodeOptions::dmabuf`]）。
        dmabuf: bool,
        pending: VecDeque<Vec<i16>>,
        video_done: bool,
        /// 定位后只读画面。
        skip_audio: bool,
        pub duration: Option<i64>,
        pub fps: Option<u32>,
        pub audio: bool,
    }

    impl Drop for Reader {
        fn drop(&mut self) {
            let _ = self.pipeline.set_state(gst::State::Null);
        }
    }

    fn make(factory: &str) -> Result<gst::Element, String> {
        gst::ElementFactory::make(factory)
            .build()
            .map_err(|_| format!("缺少 GStreamer 插件 {factory}，请安装 gstreamer1.0-plugins-base / good。"))
    }

    impl Reader {
        /// `dmabuf` 时先试只接收线性 NV12 DMA-BUF 的管线（需要能导出 DMA-BUF 的硬件解码器），失败再按普通方式打开。
        pub fn open(path: &Path, size: (u32, u32), dmabuf: bool) -> Result<Self, String> {
            if dmabuf {
                match Self::open_pipeline(path, size, true) {
                    Ok(reader) => return Ok(reader),
                    Err(error) => log::info!("event=recording.decode_dmabuf_unavailable module=recording reason={error:?}"),
                }
            }
            Self::open_pipeline(path, size, false)
        }

        fn open_pipeline(path: &Path, size: (u32, u32), dmabuf: bool) -> Result<Self, String> {
            gst::init().map_err(|e| format!("GStreamer 初始化失败：{e}"))?;
            let location = path.to_str().ok_or("录屏路径包含无法识别的字符。")?;
            let source = gst::ElementFactory::make("filesrc")
                .property("location", location)
                .build()
                .map_err(|_| "缺少 GStreamer 插件 filesrc。".to_string())?;
            let decode = make("decodebin")?;
            let video_convert = make("videoconvert")?;
            let audio_convert = make("audioconvert")?;
            let audio_resample = make("audioresample")?;
            let video_caps = if dmabuf {
                // 不写修饰符的 "NV12" 即线性布局：GPU 能导入，CPU 回退也能映射读取。
                gst::Caps::builder("video/x-raw").features(["memory:DMABuf"]).field("format", "DMA_DRM").field("drm-format", "NV12").build()
            } else {
                gst::Caps::builder("video/x-raw").field("format", "BGRx").build()
            };
            let audio_caps = gst::Caps::builder("audio/x-raw")
                .field("format", "S16LE")
                .field("rate", crate::recording::audio::RATE as i32)
                .field("channels", crate::recording::audio::CHANNELS as i32)
                .field("layout", "interleaved")
                .build();
            let video_sink = gst_app::AppSink::builder().caps(&video_caps).sync(false).build();
            let audio_sink = gst_app::AppSink::builder().caps(&audio_caps).sync(false).build();
            // 不参与预滚：没有音轨时音频支路不会让管线卡在 PAUSED 之前。
            video_sink.set_property("async", false);
            audio_sink.set_property("async", false);
            let pipeline = gst::Pipeline::builder().build();
            pipeline
                .add_many([&source, &decode, video_sink.upcast_ref(), &audio_convert, &audio_resample, audio_sink.upcast_ref()])
                .map_err(|e| format!("无法创建解码管线：{e}"))?;
            source.link(&decode).map_err(|e| format!("无法创建解码管线：{e}"))?;
            // DMA-BUF 画面不经过 videoconvert（它只处理内存里的画面），解码器直接接 appsink。
            let video_target = if dmabuf {
                video_sink.clone().upcast::<gst::Element>()
            } else {
                pipeline.add(&video_convert).map_err(|e| format!("无法创建解码管线：{e}"))?;
                video_convert.link(&video_sink).map_err(|e| format!("无法创建解码管线：{e}"))?;
                video_convert.clone()
            };
            gst::Element::link_many([&audio_convert, &audio_resample, audio_sink.upcast_ref()]).map_err(|e| format!("无法创建解码管线：{e}"))?;
            let audio_linked = Arc::new(AtomicBool::new(false));
            let linked = audio_linked.clone();
            let audio_target = audio_convert.clone();
            decode.connect_pad_added(move |_, pad| {
                let Some(caps) = pad.current_caps().or_else(|| Some(pad.query_caps(None))) else { return };
                let Some(name) = caps.structure(0).map(|s| s.name().to_string()) else { return };
                let target = if name.starts_with("video/") {
                    &video_target
                } else if name.starts_with("audio/") {
                    &audio_target
                } else {
                    return;
                };
                if let Some(sink) = target.static_pad("sink") {
                    if !sink.is_linked() && pad.link(&sink).is_ok() && name.starts_with("audio/") {
                        linked.store(true, Ordering::Release);
                    }
                }
            });
            pipeline.set_state(gst::State::Paused).map_err(|e| format!("无法打开录屏文件：{e}"))?;
            let _ = pipeline.state(TIMEOUT);
            if let Some(error) = pipeline.bus().and_then(|bus| bus.pop_filtered(&[gst::MessageType::Error])) {
                if let gst::MessageView::Error(error) = error.view() {
                    return Err(format!("无法打开录屏文件：{}", error.error()));
                }
            }
            pipeline.set_state(gst::State::Playing).map_err(|e| format!("无法打开录屏文件：{e}"))?;
            let duration = pipeline.query_duration::<gst::ClockTime>().map(|d| (d.nseconds() / 100) as i64);
            let fps = video_sink
                .static_pad("sink")
                .and_then(|pad| pad.current_caps())
                .and_then(|caps| caps.structure(0).and_then(|s| s.get::<gst::Fraction>("framerate").ok()))
                .filter(|f| f.numer() > 0 && f.denom() > 0)
                .map(|f| ((f.numer() + f.denom() / 2) / f.denom()).clamp(1, 240) as u32);
            let audio = audio_linked.load(Ordering::Acquire);
            Ok(Self {
                pipeline,
                video_sink,
                audio_sink,
                audio_linked,
                size,
                dmabuf,
                pending: VecDeque::new(),
                video_done: false,
                skip_audio: false,
                duration,
                fps,
                audio,
            })
        }

        pub fn seek(&mut self, pts: i64) -> Result<(), String> {
            self.pending.clear();
            self.skip_audio = true;
            self.video_done = false;
            self.pipeline
                .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT, gst::ClockTime::from_nseconds(pts.max(0) as u64 * 100))
                .map_err(|_| "无法定位录屏文件。".to_string())
        }

        fn drain_audio(&mut self, timeout: gst::ClockTime) -> bool {
            let mut got = false;
            while let Some(sample) = self.audio_sink.try_pull_sample(timeout) {
                got = true;
                if self.skip_audio {
                    continue;
                }
                if let Some(map) = sample.buffer().and_then(|b| b.map_readable().ok()) {
                    self.pending.push_back(map.as_slice().chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect());
                }
                if timeout == gst::ClockTime::ZERO {
                    continue;
                }
                break;
            }
            got
        }

        pub fn next(&mut self) -> Result<Option<Packet>, String> {
            if let Some(samples) = self.pending.pop_front() {
                return Ok(Some(Packet::Audio { samples }));
            }
            if !self.video_done {
                match self.video_sink.try_pull_sample(TIMEOUT) {
                    Some(sample) => {
                        self.drain_audio(gst::ClockTime::ZERO);
                        let buffer = sample.buffer().ok_or("录屏文件解码失败。")?;
                        let pts = buffer.pts().map_or(0, |t| (t.nseconds() / 100) as i64);
                        if self.dmabuf {
                            let frame = SharedFrame::from_sample(sample.clone(), self.size).ok_or("解码器给出的 DMA-BUF 画面缺少平面信息。")?;
                            return Ok(Some(Packet::Shared { pts, frame }));
                        }
                        let structure = sample.caps().and_then(|caps| caps.structure(0)).ok_or("录屏文件解码失败。")?;
                        let height = structure.get::<i32>("height").map_err(|_| "录屏文件解码失败。")? as usize;
                        let map = buffer.map_readable().map_err(|_| "录屏文件解码失败。")?;
                        let stride = map.size() / height.max(1);
                        let image = copy_bgra(map.as_slice(), stride, height, self.size.0, self.size.1)?;
                        return Ok(Some(Packet::Video { pts, image }));
                    }
                    None if self.video_sink.is_eos() => self.video_done = true,
                    None => return Err("录屏文件解码超时。".into()),
                }
            }
            // 画面读完后取完剩余声音。
            if self.audio_linked.load(Ordering::Acquire) && !self.skip_audio && !self.audio_sink.is_eos() && self.drain_audio(TIMEOUT) {
                if let Some(samples) = self.pending.pop_front() {
                    return Ok(Some(Packet::Audio { samples }));
                }
            }
            Ok(self.pending.pop_front().map(|samples| Packet::Audio { samples }))
        }
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod platform {
    use super::Packet;
    use std::path::Path;

    pub struct Reader {
        pub duration: Option<i64>,
        pub fps: Option<u32>,
        pub audio: bool,
    }

    impl Reader {
        pub fn open(_: &Path, _: (u32, u32)) -> Result<Self, String> {
            Err("当前平台暂不支持美化导出。".into())
        }

        pub fn next(&mut self) -> Result<Option<Packet>, String> {
            Ok(None)
        }

        pub fn seek(&mut self, _: i64) -> Result<(), String> {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_round_trips_encoder_colors_and_crops_padding() {
        // 用录制编码器把纯色画面转成 NV12，再逆变换回来：误差在量化范围内。
        let colors = [[255u8, 0, 0], [0, 255, 0], [0, 0, 255], [128, 128, 128], [255, 255, 255], [0, 0, 0]];
        for [r, g, b] in colors {
            let mut source = BgraImage::new(4, 4);
            for pixel in source.data.chunks_exact_mut(4) {
                pixel.copy_from_slice(&[b, g, r, 255]);
            }
            let mut nv12 = vec![std::mem::MaybeUninit::new(0u8); 24];
            crate::recording::encoder::pixels_for_tests::nv12_into(&source, &mut nv12).unwrap();
            let bytes: Vec<u8> = nv12.iter().map(|v| unsafe { v.assume_init() }).collect();
            let image = nv12_to_bgra(&bytes, 4, 4, 3, 3).unwrap();
            assert_eq!(image.dimensions(), (3, 3));
            for pixel in image.data.chunks_exact(4) {
                for (got, want) in [pixel[2], pixel[1], pixel[0]].into_iter().zip([r, g, b]) {
                    assert!((i32::from(got) - i32::from(want)).abs() <= 3, "{r},{g},{b} → {pixel:?}");
                }
            }
        }
        assert!(nv12_to_bgra(&[0; 10], 4, 4, 4, 4).is_err(), "数据不足");
    }

    #[test]
    fn copies_padded_bgrx_rows_and_forces_opaque_alpha() {
        // 3×2 画面，每行补到 16 字节；alpha 字节为 0（BGRx）。
        let mut data = vec![0u8; 32];
        for y in 0..2 {
            for x in 0..3 {
                data[y * 16 + x * 4..][..4].copy_from_slice(&[x as u8, y as u8, 7, 0]);
            }
        }
        let image = copy_bgra(&data, 16, 2, 2, 2).unwrap();
        assert_eq!(image.data, [0, 0, 7, 255, 1, 0, 7, 255, 0, 1, 7, 255, 1, 1, 7, 255]);
        assert!(copy_bgra(&data, 8, 2, 3, 2).is_err(), "行跨度不足");
        // 旧版 macOS 录像比轨道矮一行：重复最后一行；少两行仍视为不完整。
        let image = copy_bgra(&data, 16, 2, 2, 3).unwrap();
        assert_eq!(&image.data[16..], [0, 1, 7, 255, 1, 1, 7, 255]);
        assert!(copy_bgra(&data, 16, 2, 2, 4).is_err(), "缺两行");
    }
}
