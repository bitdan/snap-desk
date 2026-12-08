//! 适配器与设备：每个平台只请求一个原生后端，没有 GL 回退；设备错误由本模块接管，不让 wgpu 直接 panic。
use crate::GpuError;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

/// 设备创建选项。
#[derive(Clone, Copy, Debug, Default)]
pub struct ContextOptions {
    /// 允许软件光栅化适配器（如 Windows 的 WARP）。导出时软件适配器通常比多线程 CPU 合成还慢，
    /// 应用默认拒绝；测试打开它，没有显卡的 CI 也能跑像素对比。
    pub allow_software: bool,
    /// Linux：额外开启导入 DMA-BUF 所需的 Vulkan 扩展（零拷贝解码）。显卡不支持时照常创建设备，
    /// [`Context::supports_dmabuf`] 为 false。其他平台忽略。
    pub dmabuf: bool,
}

/// 适配器概要，写进日志便于判断回退原因与性能差异。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterSummary {
    pub name: String,
    pub backend: String,
    pub software: bool,
}

/// 未捕获的设备错误：校验错误、内存不足与设备丢失都记在这里，每帧结束后检查。
/// wgpu 的回调可能在任意线程触发，因此用 Mutex 与原子量。
#[derive(Default)]
pub(crate) struct ErrorSink {
    last: Mutex<Option<String>>,
    lost: AtomicBool,
}

impl ErrorSink {
    fn record(&self, message: String) {
        if let Ok(mut last) = self.last.lock() {
            last.get_or_insert(message);
        }
    }

    /// 取出并清空最近的错误；设备丢失后一直报错，调用方应丢弃整个 [`Context`]。
    pub(crate) fn take(&self) -> Result<(), GpuError> {
        if self.lost.load(Ordering::Acquire) {
            return Err("GPU 设备已丢失。".into());
        }
        match self.last.lock().ok().and_then(|mut last| last.take()) {
            Some(message) => Err(GpuError(message)),
            None => Ok(()),
        }
    }
}

/// 一个适配器上的设备与队列。wgpu 的设备与队列可跨线程共享，`Arc<Context>` 可以交给多个合成器。
pub struct Context {
    pub(crate) device: wgpu::Device,
    pub(crate) queue: wgpu::Queue,
    pub(crate) limits: wgpu::Limits,
    pub(crate) errors: Arc<ErrorSink>,
    summary: AdapterSummary,
    /// 设备开启了 DMA-BUF 导入扩展（Linux）。
    dmabuf: bool,
}

/// 当前平台唯一启用的后端。
fn platform_backends() -> wgpu::Backends {
    if cfg!(windows) {
        wgpu::Backends::DX12
    } else if cfg!(target_os = "macos") {
        wgpu::Backends::METAL
    } else {
        wgpu::Backends::VULKAN
    }
}

impl Context {
    /// 请求高性能适配器并创建设备；没有可用适配器或设备创建失败时返回错误，不 panic。
    pub fn new(options: ContextOptions) -> Result<Arc<Self>, GpuError> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: platform_backends(),
            // 不开验证层：调试构建下 GPU 验证会让导出慢一个数量级，且失败已经回退到 CPU。
            flags: wgpu::InstanceFlags::empty(),
            memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
            backend_options: wgpu::BackendOptions::default(),
            display: None,
        });
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .map_err(|e| GpuError(format!("没有可用的 GPU 适配器：{e}")))?;
        let info = adapter.get_info();
        // Microsoft（0x1414）适配器即 WARP / Basic Render Driver，按软件适配器处理。
        let software = info.device_type == wgpu::DeviceType::Cpu || info.vendor == 0x1414;
        let summary = AdapterSummary { name: info.name.clone(), backend: format!("{:?}", info.backend), software };
        if software && !options.allow_software {
            return Err(GpuError(format!("只有软件适配器（{}），不使用 GPU 合成。", info.name)));
        }
        let downlevel = adapter.get_downlevel_capabilities();
        if !downlevel.flags.contains(wgpu::DownlevelFlags::COMPUTE_SHADERS | wgpu::DownlevelFlags::VERTEX_STORAGE) {
            return Err(GpuError(format!("适配器 {} 不支持计算着色器或顶点阶段存储缓冲。", info.name)));
        }
        // 纹理尺寸放宽到适配器上限（4K、竖屏画布超过默认的 2048）。
        let limits = wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()).using_alignment(adapter.limits());
        // NV12 纹理格式用于直接采样解码器共享过来的画面（Windows 零拷贝解码），不支持时走上传路径。
        let optional = adapter.features() & wgpu::Features::TEXTURE_FORMAT_NV12;
        let descriptor = wgpu::DeviceDescriptor {
            label: Some("snap-gpu"),
            required_features: optional,
            required_limits: limits.clone(),
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
        };
        #[cfg(target_os = "linux")]
        let opened = if options.dmabuf { crate::dmabuf::open_device(&adapter, &descriptor) } else { None };
        #[cfg(not(target_os = "linux"))]
        let opened: Option<(wgpu::Device, wgpu::Queue)> = None;
        let dmabuf = opened.is_some();
        let (device, queue) = match opened {
            Some(pair) => pair,
            None => pollster::block_on(adapter.request_device(&descriptor)).map_err(|e| GpuError(format!("无法创建 GPU 设备：{e}")))?,
        };
        let errors = Arc::new(ErrorSink::default());
        // wgpu 默认在未捕获错误上 panic；改为记录，由每帧的检查转成 GpuError 回退到 CPU。
        device.on_uncaptured_error(Arc::new({
            let errors = Arc::clone(&errors);
            move |error: wgpu::Error| errors.record(error.to_string())
        }));
        device.set_device_lost_callback({
            let errors = Arc::clone(&errors);
            move |reason, message| {
                if reason != wgpu::DeviceLostReason::Destroyed {
                    log::warn!("event=gpu.device_lost module=gpu reason={reason:?} message={message}");
                    errors.lost.store(true, Ordering::Release);
                }
            }
        });
        Ok(Arc::new(Self { device, queue, limits, errors, summary, dmabuf }))
    }

    pub fn adapter(&self) -> &AdapterSummary {
        &self.summary
    }

    /// DX12 设备所在适配器的 LUID（高 32 位为 HighPart）；解码器在同一块显卡上创建 D3D11 设备才能共享纹理。
    #[cfg(windows)]
    pub fn adapter_luid(&self) -> Option<i64> {
        // SAFETY: 只读取原生设备的 LUID，不改变 wgpu 管理的任何状态。
        let device = unsafe { self.device.as_hal::<wgpu::hal::api::Dx12>() }?;
        let luid = unsafe { device.raw_device().GetAdapterLuid() };
        Some((i64::from(luid.HighPart) << 32) | i64::from(luid.LowPart))
    }

    /// 设备能否导入 DMA-BUF（Linux 零拷贝解码，见 [`ContextOptions::dmabuf`]）。
    pub fn supports_dmabuf(&self) -> bool {
        self.dmabuf
    }

    /// 等已提交的工作完成，并真正销毁已经丢弃的纹理与缓冲。wgpu 只在 poll 或提交时回收，
    /// 合成器丢弃后设备若一直闲着，这部分内存会留到设备析构。
    pub fn reclaim(&self) {
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
    }

    /// 设备是否已丢失；丢失后应丢弃此上下文，下次重新创建。
    pub fn is_lost(&self) -> bool {
        self.errors.lost.load(Ordering::Acquire)
    }
}
