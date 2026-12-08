//! Snap Desk 的 GPU 合成引擎：wgpu + WGSL，每个平台只用一个原生后端（Windows DX12、macOS Metal、Linux Vulkan）。
//!
//! 与录屏、界面代码无关：输入只有 BGRA 字节、画布几何与绘制指令，录制编辑器导出、预览和画中画都可以复用。
//! 一个 [`Context`]（适配器 + 设备）可在进程内共享；每段输出尺寸固定的工作创建一个 [`Compositor`]，
//! 其中的纹理、缓冲、管线与绑定组在创建时一次准备好，逐帧只写入数据，不再新建 GPU 对象
//! （特效数量超过容量或首次出现的光标形状除外，属于一次性扩容 / 缓存）。
//!
//! 任何一步失败都以 [`GpuError`] 返回，调用方据此回退到 CPU 合成；本 crate 不 panic 到调用方
//! （wgpu 默认在未捕获的校验错误上 panic，这里在创建设备后立即接管为错误记录）。
mod compositor;
mod context;
#[cfg(target_os = "linux")]
mod dmabuf;

pub use compositor::{Compositor, CursorDraw, DmaBufNv12, FrameDesc, FrameStats, Mark, Output, Overlay, Scene, Source, Spotlight, FRAMES_IN_FLIGHT};
#[cfg(target_os = "linux")]
pub use compositor::DmaBufTarget;
#[cfg(target_os = "linux")]
pub use dmabuf::wait_fences as wait_dmabuf_fences;
pub use context::{AdapterSummary, Context, ContextOptions};

/// GPU 步骤失败的原因（适配器、设备、校验或回读），只用于日志与回退判断。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuError(pub String);

impl std::fmt::Display for GpuError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for GpuError {}

impl From<String> for GpuError {
    fn from(message: String) -> Self {
        Self(message)
    }
}

impl From<&str> for GpuError {
    fn from(message: &str) -> Self {
        Self(message.to_string())
    }
}

/// NV12 字节数：宽高须为偶数，返回 (Y 平面行宽按 4 字节对齐的 GPU 缓冲字节数, 紧密排列的字节数)。
pub fn nv12_sizes(width: u32, height: u32) -> Option<(u64, u64)> {
    if width == 0 || height == 0 || width % 2 != 0 || height % 2 != 0 {
        return None;
    }
    let stride = u64::from((width + 3) & !3);
    let rows = u64::from(height) + u64::from(height / 2);
    Some((stride * rows, u64::from(width) * rows))
}
