//! 逐帧合成：上传录制画面 → 一个渲染通道里画底图与视野、特效、光标、叠加层 → 可选 NV12 计算通道 → 回读。
//!
//! 所有 GPU 对象在 [`Compositor::new`] 中按画布与录制画面尺寸一次创建并复用；逐帧只调用 `write_texture`、
//! `write_buffer` 与一次提交。回读分两步：[`Compositor::submit`] 提交并开始映射一个环形回读缓冲，
//! [`Compositor::finish`] 按提交顺序等最早一帧完成并复制出来。最多 [`FRAMES_IN_FLIGHT`] 帧同时在途，
//! 调用方准备下一帧（计划、上传）时 GPU 在画上一帧，等待时间被重叠掉。
//!
//! 在途帧共用录制画面纹理、参数缓冲与渲染目标：wgpu 的 `write_*` 排在下一次提交之前、上一次提交之后执行，
//! 所以改写这些资源不影响已提交的帧；只有回读缓冲必须每帧一个。
use crate::{context::Context, nv12_sizes, GpuError};
use std::{
    collections::{HashMap, VecDeque},
    sync::{mpsc, Arc},
    time::{Duration, Instant},
};

/// 同时在途的帧数（回读缓冲个数）。3 帧足以覆盖解码与计划的抖动；4K BGRA 时回读缓冲共约 100 MB。
pub const FRAMES_IN_FLIGHT: usize = 3;
/// 单帧等待 GPU 的上限；超过视为设备卡死，调用方回退到 CPU。
const WAIT_LIMIT: Duration = Duration::from_secs(10);
/// 缓存的导入画面（Linux DMA-BUF、macOS IOSurface）上限。解码器与编码器的缓冲池通常只有十几块，
/// 超过说明缓冲池换了一批，清空重来。
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
const MAX_IMPORTS: usize = 32;

/// 一段输出的固定几何：画布、录制画面尺寸、底图与画面内框。
pub struct Scene<'a> {
    pub canvas: (u32, u32),
    pub source: (u32, u32),
    /// 背景与阴影（BGRA，画布尺寸，紧密排列）。CPU 合成器已经按相同参数算好，直接上传为常驻纹理。
    pub base_bgra: &'a [u8],
    /// 画面内框 x, y, 宽, 高（输出像素）。
    pub inner: (f64, f64, f64, f64),
    /// 圆角半径（输出像素）。
    pub radius: f64,
}

/// 聚光：圆心与半径为输出像素，`strength` 0–1。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spotlight {
    pub center: (f64, f64),
    pub radius: f64,
    pub strength: f64,
}

/// 键鼠特效，坐标与尺寸均为输出像素，颜色为 RGB；按切片顺序绘制。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mark {
    /// 抗锯齿线段（移动尾迹、拖动轨迹、滚轮箭头）。
    Segment { from: (f64, f64), to: (f64, f64), width: f64, color: [u8; 3], alpha: f64 },
    /// 圆环（点击波纹）：`thickness` 为整个环宽。
    Ripple { center: (f64, f64), radius: f64, thickness: f64, color: [u8; 3], alpha: f64 },
}

/// 画光标：`shape` 为 [`Compositor::upload_cursor`] 时的编号，`at` 为热点的输出位置，`tilt` 为角度（度）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CursorDraw {
    pub shape: usize,
    pub at: (f64, f64),
    pub scale: f64,
    pub tilt: f64,
}

/// 文字类叠加层（按键提示等）：CPU 栅格化成预乘 BGRA，内容变化时才上传。
pub struct Overlay<'a> {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// 预乘 BGRA，`width × height × 4` 字节。
    pub premultiplied_bgra: &'a [u8],
}

/// 一帧的录制画面，尺寸为 [`Scene::source`]。
#[derive(Clone, Copy)]
pub enum Source<'a> {
    /// 紧密排列的 BGRA。
    Bgra(&'a [u8]),
    /// 解码器原样输出的 NV12（BT.601 有限范围）：`stride` 为行字节数，`rows` 为解码帧总行数
    /// （可比画面高，UV 平面从 `stride × rows` 开始）。在 GPU 上按与 CPU 相同的整数公式转成 BGRA。
    Nv12 { data: &'a [u8], stride: u32, rows: u32 },
    /// 已用 [`Compositor::import_shared_nv12`] 导入的第 `slot` 张共享 NV12 纹理（Windows 零拷贝解码）。
    /// 解码端写完后把共享围栏推进到 `fence_value`，GPU 等到这个值再读；画面不经过内存。
    Shared { slot: usize, fence_value: u64 },
    /// 录制画面尺寸的 BGRA IOSurface（`IOSurfaceRef` 的地址；macOS 零拷贝解码）。包装成 Metal 纹理后在 GPU 上复制，
    /// 不经过内存；调用方在 [`Compositor::finish`] 取回这一帧之前不得释放它。见 [`Compositor::supports_iosurface`]。
    IoSurface { surface: usize },
    /// 解码器导出的 NV12 DMA-BUF（Linux 零拷贝解码）。导入成 Vulkan 纹理后直接采样，不经过内存；
    /// 调用方在 [`Compositor::finish`] 取回这一帧之前不得释放它。见 [`Context::supports_dmabuf`]。
    DmaBuf(DmaBufNv12),
}

/// 一个 NV12 DMA-BUF：两个平面都在 `fd` 里，各自的偏移与行距（字节），`modifier` 为 DRM 格式修饰符。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DmaBufNv12 {
    pub fd: i32,
    pub modifier: u64,
    pub planes: [(u64, u64); 2],
}

/// 一帧的输入。
pub struct FrameDesc<'a> {
    pub source: Source<'a>,
    /// 快门期间的镜头视野（录制画面像素 x, y, 宽, 高），1–8 个；多个时取平均即运动模糊。为空时只画底图。
    pub views: &'a [(f64, f64, f64, f64)],
    pub spotlight: Option<Spotlight>,
    pub marks: &'a [Mark],
    pub cursor: Option<CursorDraw>,
    /// 是否画最近一次 [`Compositor::set_overlay`] 上传的叠加层。
    pub overlay: bool,
}

/// 回读格式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    /// 紧密排列的 BGRA（macOS / Linux 编码器；GPU 不能调色时的 GIF）。
    Bgra,
    /// 紧密排列的 NV12（BT.601 有限范围；Windows Media Foundation 直接接收）。
    Nv12,
    /// 256 色调色板与每像素一个序号（GIF）：先是 256 个 RGB（768 字节），再是按行紧密排列的序号。
    /// 调色板在 GPU 上量化得到，并作为下一帧的初值延续（见 [`Compositor::supports_palette`]）。
    Palette,
    /// NV12 直接复制进导入的编码器纹理 `slot`（Windows 零拷贝编码，见 [`Compositor::import_encode_surfaces`]），不回读。
    /// GPU 先等 `released` 围栏到 `wait`（编码端已复制走这张纹理上一次的内容），复制完把 `ready` 围栏推进到 `signal`。
    Surface { slot: usize, wait: u64, signal: u64 },
    /// 合成结果复制进画布尺寸的 BGRA IOSurface（`IOSurfaceRef` 的地址；macOS 零拷贝编码），不回读。
    /// [`Compositor::finish`] 等 GPU 写完才返回，之后调用方可以把它交给编码器。
    IoSurface { surface: usize },
    /// NV12 直接复制进导出的 DMA-BUF 缓冲 `slot`（Linux 零拷贝编码，见 [`Compositor::export_dmabufs`]），不回读。
    /// [`Compositor::finish`] 等 GPU 写完才返回，之后调用方可以把它交给编码器。
    DmaBuf { slot: usize },
}

/// 导出给编码器的一块 NV12 DMA-BUF（线性排列，Y 与 UV 平面在同一块内存里）。
#[cfg(target_os = "linux")]
#[derive(Debug)]
pub struct DmaBufTarget {
    /// 导出的 fd（同一块显存的引用）；关闭前内存一直有效。
    pub fd: std::os::fd::OwnedFd,
    /// 缓冲字节数。
    pub len: u64,
    /// Y、UV 平面的（偏移, 行距）字节数。
    pub planes: [(u64, u64); 2],
}

/// 一帧的数据搬运与耗时，供导出统计。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameStats {
    /// CPU → GPU 上传字节数（录制画面、特效与参数）。
    pub upload_bytes: u64,
    /// GPU → CPU 回读字节数（映射后复制到调用方缓冲的部分）。
    pub readback_bytes: u64,
    /// 取回时阻塞等待 GPU 的时间（毫秒）；在途帧足够时 GPU 已提前画完，接近 0。
    pub gpu_millis: f64,
}

/// 单帧最多的视野数（运动模糊采样上限，与 CPU 端 BLUR_SAMPLES 相同）。
const MAX_VIEWS: usize = 8;
/// 每个特效在存储缓冲里占 16 个 f32（4 个 vec4）。
const MARK_FLOATS: usize = 16;
/// 特效缓冲的初始容量；超过时按两倍扩容并重建绑定组（一次性）。
const INITIAL_MARKS: usize = 256;
const WORKGROUP: u32 = 8;
/// 渲染目标格式：BGRA 字节序，回读后不必交换通道。
const TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;

/// 已上传的光标形状：纹理、绑定组与热点（光标图像像素）。
struct CursorSlot {
    size: (u32, u32),
    hotspot: (f64, f64),
    _texture: wgpu::Texture,
    bind: wgpu::BindGroup,
}

/// 已上传的叠加层；尺寸不变时复用纹理。
struct OverlaySlot {
    size: (u32, u32),
    texture: wgpu::Texture,
    bind: wgpu::BindGroup,
}

pub struct Compositor {
    ctx: Arc<Context>,
    canvas: (u32, u32),
    source: (u32, u32),
    inner: (f64, f64, f64, f64),
    radius: f64,
    /// 内框整像素范围（x0, y0, x1, y1），特效与光标的裁剪矩形。
    clip: (u32, u32, u32, u32),
    source_texture: wgpu::Texture,
    /// NV12 录制画面的 Y、UV 平面与转换成 BGRA 的管线（目标为 `source_texture`）。
    yuv: YuvStage,
    #[cfg(windows)]
    shared: Option<SharedFrames>,
    /// 导入的编码器纹理（零拷贝编码）。
    #[cfg(windows)]
    surfaces: Option<SurfaceTargets>,
    /// 导出给编码器的 DMA-BUF 缓冲（Linux 零拷贝编码）。
    #[cfg(target_os = "linux")]
    exports: Vec<wgpu::Buffer>,
    /// 已导入的解码器 DMA-BUF（按 [`crate::dmabuf::BufferKey`]）：解码器的缓冲池反复使用同一批缓冲，
    /// 导入一次后复用纹理与绑定组，不再逐帧新建 Vulkan 图像。缓存持有导入的内存，缓冲因此不会被释放、
    /// 标识也不会被别的缓冲重用。
    #[cfg(target_os = "linux")]
    imports: HashMap<crate::dmabuf::BufferKey, (wgpu::Texture, wgpu::BindGroup)>,
    /// 已包装的 IOSurface（按地址与用途）：解码器与编码器的像素缓冲池反复使用同一批 IOSurface。
    /// Metal 纹理保留 IOSurface，缓存期间地址不会被别的 IOSurface 重用。
    #[cfg(target_os = "macos")]
    wrapped: HashMap<(usize, u32), wgpu::Texture>,
    _base_texture: wgpu::Texture,
    target: wgpu::Texture,
    compose_pipeline: wgpu::RenderPipeline,
    compose_uniform: wgpu::Buffer,
    compose_bind: wgpu::BindGroup,
    mark_pipeline: wgpu::RenderPipeline,
    mark_layout: wgpu::BindGroupLayout,
    mark_buffer: wgpu::Buffer,
    mark_capacity: usize,
    canvas_uniform: wgpu::Buffer,
    mark_bind: wgpu::BindGroup,
    cursor_pipeline: wgpu::RenderPipeline,
    cursor_layout: wgpu::BindGroupLayout,
    cursor_uniform: wgpu::Buffer,
    cursors: HashMap<usize, CursorSlot>,
    overlay_pipeline: wgpu::RenderPipeline,
    overlay_layout: wgpu::BindGroupLayout,
    overlay_uniform: wgpu::Buffer,
    overlay: Option<OverlaySlot>,
    /// NV12 计算通道；宽高为奇数或超出存储缓冲上限时为 None，只能回读 BGRA。
    nv12: Option<Nv12Stage>,
    /// 调色计算通道：第一次输出 [`Output::Palette`] 时创建（MP4 导出用不到）。
    palette: Option<PaletteStage>,
    /// 环形回读缓冲（[`FRAMES_IN_FLIGHT`] 个）：容量取 BGRA（行按 256 字节对齐）与 NV12 中较大者。
    staging: Vec<wgpu::Buffer>,
    /// 已提交、尚未取回的帧，按提交顺序。
    pending: VecDeque<Pending>,
    /// 下一帧使用的回读缓冲序号。
    next_slot: usize,
    /// 逐帧复用的特效参数缓冲，避免每帧分配。
    scratch: Vec<u8>,
}

/// 一帧在途：所用回读缓冲与映射结果（直接交给编码器纹理的帧没有）、提交序号。
struct Pending {
    readback: Option<(usize, mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>)>,
    output: Output,
    read_len: u64,
    submission: wgpu::SubmissionIndex,
}

struct YuvStage {
    luma: wgpu::Texture,
    chroma: wgpu::Texture,
    pipeline: wgpu::RenderPipeline,
    /// 导入的 NV12 纹理（Windows 共享纹理、Linux DMA-BUF）建绑定组用。
    #[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
    layout: wgpu::BindGroupLayout,
    bind: wgpu::BindGroup,
}

/// 从编码器导入的共享 NV12 纹理与两个共享围栏，以及把 NV12 缓冲复制进去的原生命令列表（每张纹理一个分配器）。
#[cfg(windows)]
struct SurfaceTargets {
    ready: windows::Win32::Graphics::Direct3D12::ID3D12Fence,
    released: windows::Win32::Graphics::Direct3D12::ID3D12Fence,
    slots: Vec<windows::Win32::Graphics::Direct3D12::ID3D12Resource>,
    allocators: Vec<windows::Win32::Graphics::Direct3D12::ID3D12CommandAllocator>,
    list: windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList,
    /// 每张纹理最近一次复制完成时 `ready` 的值；复用分配器前等它完成。
    last: Vec<u64>,
    /// NV12 存储缓冲的原生资源（复制源）。
    source: windows::Win32::Graphics::Direct3D12::ID3D12Resource,
}

#[cfg(windows)]
impl Drop for SurfaceTargets {
    fn drop(&mut self) {
        // 命令分配器释放前等最后一次复制执行完。
        let last = self.last.iter().copied().max().unwrap_or(0);
        unsafe {
            if self.ready.GetCompletedValue() < last {
                let _ = self.ready.SetEventOnCompletion(last, windows::Win32::Foundation::HANDLE::default());
            }
        }
    }
}

/// 从解码器导入的共享 NV12 纹理（每张一个 Y / UV 平面绑定组）与共享围栏。
#[cfg(windows)]
struct SharedFrames {
    fence: windows::Win32::Graphics::Direct3D12::ID3D12Fence,
    slots: Vec<(wgpu::Texture, wgpu::BindGroup)>,
}

struct Nv12Stage {
    pipeline: wgpu::ComputePipeline,
    /// 回读用的排列（行距 4 字节对齐）。
    tight: Nv12Layout,
    /// 复制进编码器纹理用的排列（行距 256 字节对齐）；缓冲放不下时为 None。
    aligned: Option<Nv12Layout>,
    buffer: wgpu::Buffer,
    /// 回读排列的字节数（含行宽对齐）。
    padded_len: u64,
}

/// GIF 调色（shaders/palette.wgsl）：k-means 量化成 256 色并映射序号；调色板缓冲跨帧保留作为下一帧的初值。
struct PaletteStage {
    seed: wgpu::ComputePipeline,
    accumulate: wgpu::ComputePipeline,
    update: wgpu::ComputePipeline,
    map: wgpu::ComputePipeline,
    bind: wgpu::BindGroup,
    _uniform: wgpu::Buffer,
    _sums: wgpu::Buffer,
    palette: wgpu::Buffer,
    indices: wgpu::Buffer,
    /// 序号缓冲的字数（每字 4 个像素）。
    words: u32,
    /// 逐像素通道的二维工作组数（一维超过调度上限时折成多行）。
    groups: (u32, u32),
    /// 统计通道（取样）的二维工作组数。
    sample_groups: (u32, u32),
    /// 调色板是否已有初值（首帧从画面取样，之后沿用上一帧）。
    seeded: bool,
}

/// 调色板缓冲字节数（256 个 u32）。
const PALETTE_BYTES: u64 = 256 * 4;
/// 首帧与之后每帧的 k-means 轮数：首帧从取样开始要多迭代几轮，之后从上一帧的调色板开始，几轮即可。
const SEED_ROUNDS: u32 = 8;
const PALETTE_ROUNDS: u32 = 3;
/// 统计时每几个字（每字 4 个像素）取一个，与 palette.wgsl 的 SAMPLE 相同。
const PALETTE_SAMPLE: u32 = 8;
/// 累加缓冲：256 色 × (r, g, b, 像素数)、256 个“最差像素”、1 个迭代计数。
const PALETTE_SUMS: u64 = 256 * 4 + 256 + 1;

/// 调色输出的回读字节数（调色板 + 序号，序号按 4 字节补齐）；画布太大（颜色累加可能溢出）时为 None。
fn palette_len(width: u32, height: u32) -> Option<u64> {
    let pixels = u64::from(width) * u64::from(height);
    (pixels > 0 && pixels <= u64::from(u32::MAX / 255)).then(|| PALETTE_BYTES + pixels.div_ceil(4) * 4)
}

/// NV12 计算通道写入存储缓冲的一种排列：行距与对应的参数、绑定组。
struct Nv12Layout {
    bind: wgpu::BindGroup,
    _uniform: wgpu::Buffer,
    stride: u32,
}

fn push_f32(out: &mut Vec<u8>, values: &[f32]) {
    for value in values {
        out.extend_from_slice(&value.to_ne_bytes());
    }
}

fn floats(values: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(values.len() * 4);
    push_f32(&mut out, values);
    out
}

fn rgb(color: [u8; 3]) -> [f32; 3] {
    color.map(|c| f32::from(c) / 255.0)
}

/// 行字节数按 wgpu 的 256 字节拷贝对齐。
fn padded_row(width: u32) -> u32 {
    let unpadded = width * 4;
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    unpadded.div_ceil(align) * align
}

fn texture_entry(binding: u32, visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn buffer_entry(binding: u32, visibility: wgpu::ShaderStages, ty: wgpu::BufferBindingType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer { ty, has_dynamic_offset: false, min_binding_size: None },
        count: None,
    }
}

const UNIFORM: wgpu::BufferBindingType = wgpu::BufferBindingType::Uniform;

impl Compositor {
    /// 按画布与录制画面尺寸创建全部 GPU 对象并上传底图。尺寸为零、超出设备上限或数据长度不符时返回错误。
    pub fn new(ctx: Arc<Context>, scene: &Scene<'_>) -> Result<Self, GpuError> {
        let (cw, ch) = scene.canvas;
        let (sw, sh) = scene.source;
        let max = ctx.limits.max_texture_dimension_2d;
        if cw == 0 || ch == 0 || sw == 0 || sh == 0 || cw.max(ch).max(sw).max(sh) > max {
            return Err(GpuError(format!("画面尺寸超出 GPU 支持范围：画布 {cw}×{ch}，录制 {sw}×{sh}，上限 {max}")));
        }
        if scene.base_bgra.len() != cw as usize * ch as usize * 4 {
            return Err("底图长度与画布尺寸不一致。".into());
        }
        let device = &ctx.device;
        // 创建期间的校验错误一并在末尾检查，失败时整个合成器不可用。
        ctx.errors.take()?;
        let (ix, iy, iw, ih) = scene.inner;
        // 与 CPU 端 Composer::clip 相同：内框外扩到整像素后夹到画布内。
        let clip = (
            ix.floor().max(0.0) as u32,
            iy.floor().max(0.0) as u32,
            ((ix + iw).ceil().min(f64::from(cw)).max(0.0)) as u32,
            ((iy + ih).ceil().min(f64::from(ch)).max(0.0)) as u32,
        );

        let texture = |label: &str, size: (u32, u32), format: wgpu::TextureFormat, usage: wgpu::TextureUsages| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let sampled = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST;
        let base_texture = texture("snap-gpu base", scene.canvas, wgpu::TextureFormat::Bgra8Unorm, sampled);
        write_bgra(&ctx.queue, &base_texture, scene.canvas, scene.base_bgra);
        // NV12 画面在 GPU 上转换后写入这里，所以也是渲染目标。
        let source_texture =
            texture("snap-gpu source", scene.source, wgpu::TextureFormat::Bgra8Unorm, sampled | wgpu::TextureUsages::RENDER_ATTACHMENT);
        let luma = texture("snap-gpu luma", scene.source, wgpu::TextureFormat::R8Unorm, sampled);
        let chroma = texture("snap-gpu chroma", (sw.div_ceil(2), sh.div_ceil(2)), wgpu::TextureFormat::Rg8Unorm, sampled);
        let target = texture(
            "snap-gpu target",
            scene.canvas,
            TARGET_FORMAT,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
        );
        let view = |t: &wgpu::Texture| t.create_view(&wgpu::TextureViewDescriptor::default());
        let buffer = |label: &str, size: u64, usage: wgpu::BufferUsages| {
            device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage, mapped_at_creation: false })
        };
        let uniform_usage = wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST;
        let module = |label: &str, source: &'static str| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some(label), source: wgpu::ShaderSource::Wgsl(source.into()) })
        };
        let layout = |label: &str, entries: &[wgpu::BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some(label), entries })
        };
        // 渲染管线：无顶点缓冲，三角形列表；`blend` 为 None 时直接覆盖。
        let render_pipeline = |label: &str, shader: &wgpu::ShaderModule, group: &wgpu::BindGroupLayout, vs: &str, fs: &str, blend: Option<wgpu::BlendState>| {
            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &[Some(group)],
                immediate_size: 0,
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: shader,
                    entry_point: Some(vs),
                    buffers: &[],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: shader,
                    entry_point: Some(fs),
                    targets: &[Some(wgpu::ColorTargetState { format: TARGET_FORMAT, blend, write_mask: wgpu::ColorWrites::ALL })],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    strip_index_format: None,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: None,
                    polygon_mode: wgpu::PolygonMode::Fill,
                    unclipped_depth: false,
                    conservative: false,
                },
                depth_stencil: None,
                multisample: wgpu::MultisampleState { count: 1, mask: !0, alpha_to_coverage_enabled: false },
                multiview_mask: None,
                cache: None,
            })
        };
        let fragment = wgpu::ShaderStages::FRAGMENT;
        let both = wgpu::ShaderStages::VERTEX_FRAGMENT;

        // 合成：底图 + 视野 + 聚光，覆盖写入整个画布。
        let compose_shader = module("snap-gpu compose", include_str!("shaders/compose.wgsl"));
        let compose_layout = layout(
            "snap-gpu compose",
            &[buffer_entry(0, fragment, UNIFORM), texture_entry(1, fragment), texture_entry(2, fragment)],
        );
        let compose_pipeline = render_pipeline("snap-gpu compose", &compose_shader, &compose_layout, "vs_full", "fs_compose", None);
        let compose_uniform = buffer("snap-gpu compose uniform", (16 + 4 * MAX_VIEWS as u64) * 4, uniform_usage);
        let (base_view, source_view, target_view) = (view(&base_texture), view(&source_texture), view(&target));
        let compose_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("snap-gpu compose"),
            layout: &compose_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: compose_uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&base_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&source_view) },
            ],
        });

        // NV12 → BGRA：每帧合成前覆盖写入录制画面纹理。
        let yuv_shader = module("snap-gpu yuv", include_str!("shaders/yuv.wgsl"));
        let yuv_layout = layout("snap-gpu yuv", &[texture_entry(0, fragment), texture_entry(1, fragment)]);
        let yuv_pipeline = render_pipeline("snap-gpu yuv", &yuv_shader, &yuv_layout, "vs_full", "fs_yuv", None);
        let (luma_view, chroma_view) = (view(&luma), view(&chroma));
        let yuv_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("snap-gpu yuv"),
            layout: &yuv_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&luma_view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&chroma_view) },
            ],
        });
        let yuv = YuvStage { luma, chroma, pipeline: yuv_pipeline, layout: yuv_layout, bind: yuv_bind };

        // 特效：存储缓冲里的实例，普通 alpha 混合。
        let mark_shader = module("snap-gpu marks", include_str!("shaders/marks.wgsl"));
        let mark_layout = layout(
            "snap-gpu marks",
            &[buffer_entry(0, both, wgpu::BufferBindingType::Storage { read_only: true }), buffer_entry(1, wgpu::ShaderStages::VERTEX, UNIFORM)],
        );
        let mark_pipeline =
            render_pipeline("snap-gpu marks", &mark_shader, &mark_layout, "vs_mark", "fs_mark", Some(wgpu::BlendState::ALPHA_BLENDING));
        let canvas_uniform = buffer("snap-gpu canvas uniform", 16, uniform_usage);
        ctx.queue.write_buffer(&canvas_uniform, 0, &floats(&[cw as f32, ch as f32, 0.0, 0.0]));
        let mark_buffer = mark_storage(device, INITIAL_MARKS);
        let mark_bind = mark_bind_group(device, &mark_layout, &mark_buffer, &canvas_uniform);

        // 光标与叠加层：预乘 alpha 混合。
        let premultiplied = Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING);
        let cursor_shader = module("snap-gpu cursor", include_str!("shaders/cursor.wgsl"));
        let cursor_layout = layout("snap-gpu cursor", &[buffer_entry(0, both, UNIFORM), texture_entry(1, fragment)]);
        let cursor_pipeline = render_pipeline("snap-gpu cursor", &cursor_shader, &cursor_layout, "vs_cursor", "fs_cursor", premultiplied);
        let cursor_uniform = buffer("snap-gpu cursor uniform", 16 * 4, uniform_usage);
        let overlay_shader = module("snap-gpu overlay", include_str!("shaders/overlay.wgsl"));
        let overlay_layout = layout("snap-gpu overlay", &[buffer_entry(0, both, UNIFORM), texture_entry(1, fragment)]);
        let overlay_pipeline =
            render_pipeline("snap-gpu overlay", &overlay_shader, &overlay_layout, "vs_overlay", "fs_overlay", premultiplied);
        let overlay_uniform = buffer("snap-gpu overlay uniform", 8 * 4, uniform_usage);

        // NV12：只有偶数尺寸且不超过存储缓冲上限时可用。
        let nv12 = match nv12_sizes(cw, ch) {
            Some((padded_len, _)) if padded_len <= ctx.limits.max_storage_buffer_binding_size && padded_len <= ctx.limits.max_buffer_size => {
                let shader = module("snap-gpu nv12", include_str!("shaders/nv12.wgsl"));
                let compute = wgpu::ShaderStages::COMPUTE;
                let group = layout(
                    "snap-gpu nv12",
                    &[
                        buffer_entry(0, compute, UNIFORM),
                        texture_entry(1, compute),
                        buffer_entry(2, compute, wgpu::BufferBindingType::Storage { read_only: false }),
                    ],
                );
                let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("snap-gpu nv12"),
                    bind_group_layouts: &[Some(&group)],
                    immediate_size: 0,
                });
                let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some("snap-gpu nv12"),
                    layout: Some(&pipeline_layout),
                    module: &shader,
                    entry_point: Some("cs_nv12"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    cache: None,
                });
                let stride = (cw + 3) & !3;
                // 交给编码器纹理时按 D3D12 的拷贝要求排列：行距 256 字节对齐，UV 平面偏移 512 字节对齐
                // （高度为偶数，Y 平面字节数天然是 512 的倍数）。超出存储缓冲上限时不提供这种排列。
                let aligned_stride = cw.next_multiple_of(256);
                let aligned_len = u64::from(aligned_stride) * (u64::from(ch) + u64::from(ch / 2));
                let aligned_fits = aligned_len <= ctx.limits.max_storage_buffer_binding_size && aligned_len <= ctx.limits.max_buffer_size;
                let buffer_len = if aligned_fits { aligned_len.max(padded_len) } else { padded_len };
                let output = buffer("snap-gpu nv12", buffer_len, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC);
                // 同一个存储缓冲，按行距各一套参数与绑定组。
                let layout_for = |stride: u32| {
                    let uniform = buffer("snap-gpu nv12 uniform", 16, uniform_usage);
                    let mut size = Vec::with_capacity(16);
                    for value in [cw, ch, stride, 0] {
                        size.extend_from_slice(&value.to_ne_bytes());
                    }
                    ctx.queue.write_buffer(&uniform, 0, &size);
                    let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("snap-gpu nv12"),
                        layout: &group,
                        entries: &[
                            wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
                            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&target_view) },
                            wgpu::BindGroupEntry { binding: 2, resource: output.as_entire_binding() },
                        ],
                    });
                    Nv12Layout { bind, _uniform: uniform, stride }
                };
                let tight = layout_for(stride);
                let aligned = aligned_fits.then(|| layout_for(aligned_stride));
                Some(Nv12Stage { pipeline, tight, aligned, buffer: output, padded_len })
            }
            _ => None,
        };
        let bgra_len = u64::from(padded_row(cw)) * u64::from(ch);
        let staging_len = nv12.as_ref().map_or(bgra_len, |stage| stage.padded_len.max(bgra_len)).max(palette_len(cw, ch).unwrap_or(0));
        let staging = (0..FRAMES_IN_FLIGHT)
            .map(|_| buffer("snap-gpu readback", staging_len, wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST))
            .collect();
        let compositor = Self {
            canvas: scene.canvas,
            source: scene.source,
            inner: scene.inner,
            radius: scene.radius,
            clip,
            source_texture,
            yuv,
            #[cfg(windows)]
            shared: None,
            #[cfg(windows)]
            surfaces: None,
            #[cfg(target_os = "linux")]
            exports: Vec::new(),
            #[cfg(target_os = "linux")]
            imports: HashMap::new(),
            #[cfg(target_os = "macos")]
            wrapped: HashMap::new(),
            _base_texture: base_texture,
            target,
            compose_pipeline,
            compose_uniform,
            compose_bind,
            mark_pipeline,
            mark_layout,
            mark_buffer,
            mark_capacity: INITIAL_MARKS,
            canvas_uniform,
            mark_bind,
            cursor_pipeline,
            cursor_layout,
            cursor_uniform,
            cursors: HashMap::new(),
            overlay_pipeline,
            overlay_layout,
            overlay_uniform,
            overlay: None,
            nv12,
            palette: None,
            staging,
            pending: VecDeque::with_capacity(FRAMES_IN_FLIGHT),
            next_slot: 0,
            scratch: Vec::with_capacity(INITIAL_MARKS * MARK_FLOATS * 4),
            ctx,
        };
        compositor.ctx.errors.take()?;
        Ok(compositor)
    }

    /// 能否直接输出 NV12（画布宽高为偶数）。
    pub fn supports_nv12(&self) -> bool {
        self.nv12.is_some()
    }

    /// 能否输出 [`Output::Palette`]（GIF）：画布像素数在颜色累加不溢出、序号缓冲不超过存储缓冲上限的范围内。
    pub fn supports_palette(&self) -> bool {
        let limits = &self.ctx.limits;
        palette_len(self.canvas.0, self.canvas.1)
            .is_some_and(|len| len - PALETTE_BYTES <= limits.max_storage_buffer_binding_size && len <= limits.max_buffer_size)
    }

    /// 第一次输出调色结果时创建调色通道。
    fn palette_stage(&mut self) -> Result<&mut PaletteStage, GpuError> {
        if self.palette.is_none() {
            if !self.supports_palette() {
                return Err("当前画布尺寸不能在 GPU 上调色。".into());
            }
            let stage = build_palette_stage(&self.ctx, &self.target, self.canvas);
            self.ctx.errors.take()?;
            self.palette = Some(stage);
        }
        Ok(self.palette.as_mut().expect("刚创建"))
    }

    pub fn context(&self) -> &Arc<Context> {
        &self.ctx
    }

    /// 光标形状是否已上传。
    pub fn has_cursor(&self, shape: usize) -> bool {
        self.cursors.contains_key(&shape)
    }

    /// 上传一个光标形状（RGBA，未预乘）并缓存；同一编号只需上传一次。
    pub fn upload_cursor(&mut self, shape: usize, size: (u32, u32), hotspot: (u32, u32), rgba: &[u8]) -> Result<(), GpuError> {
        if size.0 == 0 || size.1 == 0 || rgba.len() != size.0 as usize * size.1 as usize * 4 {
            return Err("光标图像长度与尺寸不一致。".into());
        }
        let device = &self.ctx.device;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("snap-gpu cursor"),
            size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        write_bgra(&self.ctx.queue, &texture, size, rgba);
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("snap-gpu cursor"),
            layout: &self.cursor_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.cursor_uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
            ],
        });
        self.cursors.insert(shape, CursorSlot { size, hotspot: (f64::from(hotspot.0), f64::from(hotspot.1)), _texture: texture, bind });
        self.ctx.errors.take()
    }

    /// 上传叠加层（尺寸不变时复用纹理）；之后的帧以 `overlay: true` 绘制。叠加层须完全落在画布内。
    pub fn set_overlay(&mut self, overlay: &Overlay<'_>) -> Result<(), GpuError> {
        let size = (overlay.width, overlay.height);
        if size.0 == 0
            || size.1 == 0
            || overlay.x + size.0 > self.canvas.0
            || overlay.y + size.1 > self.canvas.1
            || overlay.premultiplied_bgra.len() != size.0 as usize * size.1 as usize * 4
        {
            return Err("叠加层超出画布或长度不一致。".into());
        }
        if self.overlay.as_ref().is_none_or(|slot| slot.size != size) {
            let device = &self.ctx.device;
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("snap-gpu overlay"),
                size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Bgra8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("snap-gpu overlay"),
                layout: &self.overlay_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: self.overlay_uniform.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
                ],
            });
            self.overlay = Some(OverlaySlot { size, texture, bind });
        }
        let Some(slot) = self.overlay.as_ref() else { unreachable!("刚准备好叠加层") };
        write_bgra(&self.ctx.queue, &slot.texture, size, overlay.premultiplied_bgra);
        let (cw, ch) = self.canvas;
        self.ctx.queue.write_buffer(
            &self.overlay_uniform,
            0,
            &floats(&[overlay.x as f32, overlay.y as f32, size.0 as f32, size.1 as f32, cw as f32, ch as f32, 0.0, 0.0]),
        );
        self.ctx.errors.take()
    }

    /// 合成一帧并立即回读到 `out`（清空后写入紧密排列的 BGRA、NV12 或调色结果）；须没有在途帧。
    pub fn render(&mut self, frame: &FrameDesc<'_>, output: Output, out: &mut Vec<u8>) -> Result<FrameStats, GpuError> {
        if !self.pending.is_empty() {
            return Err("还有在途帧，先用 finish 取回。".into());
        }
        let uploaded = self.submit(frame, output)?;
        let read = self.finish(out)?;
        Ok(FrameStats { upload_bytes: uploaded.upload_bytes, ..read })
    }

    /// 在途帧数。
    pub fn in_flight(&self) -> usize {
        self.pending.len()
    }

    /// 提交一帧的合成与回读，不等待；返回的统计只有上传字节数。已有 [`FRAMES_IN_FLIGHT`] 帧在途时返回错误。
    pub fn submit(&mut self, frame: &FrameDesc<'_>, output: Output) -> Result<FrameStats, GpuError> {
        if self.pending.len() >= self.staging.len() {
            return Err("在途帧已满，先用 finish 取回最早一帧。".into());
        }
        let (sw, sh) = self.source;
        let (cw, ch) = self.canvas;
        match frame.source {
            Source::Bgra(data) if data.len() != sw as usize * sh as usize * 4 => return Err("录制画面尺寸与合成器不一致。".into()),
            Source::Nv12 { data, stride, rows } => {
                let (stride, rows) = (stride as usize, rows as usize);
                if stride < (sw as usize).next_multiple_of(2) || rows < sh as usize || data.len() < stride * (rows + rows.div_ceil(2)) {
                    return Err("NV12 画面尺寸与合成器不一致。".into());
                }
            }
            Source::Bgra(_) => {}
            Source::Shared { slot, .. } => {
                if !self.has_shared_slot(slot) {
                    return Err("共享画面没有导入或序号越界。".into());
                }
            }
            Source::IoSurface { .. } if !self.supports_iosurface() => return Err("当前设备不能直接使用 IOSurface。".into()),
            Source::IoSurface { .. } => {}
            Source::DmaBuf(_) if !self.ctx.supports_dmabuf() => return Err("当前设备不能导入 DMA-BUF。".into()),
            Source::DmaBuf(_) => {}
        }
        if frame.views.len() > MAX_VIEWS {
            return Err("视野数量超过上限。".into());
        }
        match output {
            Output::Nv12 if self.nv12.is_none() => return Err("当前画布尺寸不能直接输出 NV12。".into()),
            Output::Palette if !self.supports_palette() => return Err("当前画布尺寸不能在 GPU 上调色。".into()),
            Output::Surface { slot, .. } if !self.has_surface_slot(slot) => return Err("编码器纹理没有导入或序号越界。".into()),
            Output::IoSurface { .. } if !self.supports_iosurface() => return Err("当前设备不能直接使用 IOSurface。".into()),
            Output::DmaBuf { slot } if self.dmabuf_target(slot).is_none() => return Err("编码器 DMA-BUF 没有导出或序号越界。".into()),
            _ => {}
        }
        let mut stats = FrameStats::default();
        let queue = &self.ctx.queue;
        match frame.source {
            Source::Bgra(data) => {
                write_bgra(queue, &self.source_texture, self.source, data);
                stats.upload_bytes += data.len() as u64;
            }
            Source::Nv12 { data, stride, rows } => {
                // 只上传可见部分：Y 平面 sw × sh，UV 平面 ⌈sw/2⌉ × ⌈sh/2⌉ 个双字节样本。
                let (cw2, ch2) = (sw.div_ceil(2), sh.div_ceil(2));
                write_plane(queue, &self.yuv.luma, 0, stride, (sw, sh), data);
                write_plane(queue, &self.yuv.chroma, u64::from(stride) * u64::from(rows), stride, (cw2, ch2), data);
                stats.upload_bytes += u64::from(sw) * u64::from(sh) + u64::from(cw2) * u64::from(ch2) * 2;
            }
            // 画面已在显存里，不上传。
            Source::Shared { .. } | Source::IoSurface { .. } | Source::DmaBuf(_) => {}
        }

        // 合成参数：内框、裁剪范围、圆角与视野、聚光。
        let (ix, iy, iw, ih) = self.inner;
        let (x0, y0, x1, y1) = self.clip;
        let spot = frame.spotlight.map_or([0.0; 4], |s| [s.center.0 as f32, s.center.1 as f32, s.radius as f32, s.strength.clamp(0.0, 1.0) as f32]);
        let mut uniform = Vec::with_capacity(16 + 4 * MAX_VIEWS);
        uniform.extend_from_slice(&[ix as f32, iy as f32, iw as f32, ih as f32]);
        uniform.extend_from_slice(&[x0 as f32, y0 as f32, x1 as f32, y1 as f32]);
        uniform.extend_from_slice(&[self.radius as f32, frame.views.len() as f32, sw as f32, sh as f32]);
        uniform.extend_from_slice(&spot);
        for index in 0..MAX_VIEWS {
            match frame.views.get(index) {
                // 与 CPU 一致：每个视野记左上角与“视野宽 / 内框宽”的比例。
                Some(&(vx, vy, vw, vh)) => uniform.extend_from_slice(&[vx as f32, vy as f32, (vw / iw) as f32, (vh / ih) as f32]),
                None => uniform.extend_from_slice(&[0.0; 4]),
            }
        }
        let uniform = floats(&uniform);
        queue.write_buffer(&self.compose_uniform, 0, &uniform);
        stats.upload_bytes += uniform.len() as u64;

        // 特效实例；容量不够时扩容（重建缓冲与绑定组，只在特效数量创新高时发生）。
        let marks = self.pack_marks(frame.marks);
        if marks > self.mark_capacity {
            let capacity = marks.next_power_of_two();
            self.mark_buffer = mark_storage(&self.ctx.device, capacity);
            self.mark_bind = mark_bind_group(&self.ctx.device, &self.mark_layout, &self.mark_buffer, &self.canvas_uniform);
            self.mark_capacity = capacity;
        }
        if marks > 0 {
            self.ctx.queue.write_buffer(&self.mark_buffer, 0, &self.scratch);
            stats.upload_bytes += self.scratch.len() as u64;
        }
        let cursor = match frame.cursor {
            Some(draw) => self.prepare_cursor(draw)?,
            None => None,
        };
        if cursor.is_some() {
            stats.upload_bytes += 16 * 4;
        }

        let device = &self.ctx.device;
        let target_view = self.target.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("snap-gpu frame") });
        if let Source::IoSurface { surface } = frame.source {
            // wgpu 持有这张纹理直到提交执行完；Metal 纹理本身保留 IOSurface。
            let texture = self.wrap_iosurface(surface, self.source, wgpu::TextureUsages::COPY_SRC)?;
            encoder.copy_texture_to_texture(texture.as_image_copy(), self.source_texture.as_image_copy(), extent(self.source));
        }
        // DMA-BUF：第一次见到的缓冲导入成 NV12 纹理并按平面建绑定组，之后复用。
        let imported = match frame.source {
            Source::DmaBuf(buffer) => Some(self.import_dmabuf(buffer)?),
            _ => None,
        };
        let yuv_bind = match frame.source {
            Source::DmaBuf(_) => imported.as_ref(),
            Source::Bgra(_) | Source::IoSurface { .. } => None,
            Source::Nv12 { .. } => Some(&self.yuv.bind),
            Source::Shared { slot, .. } => self.shared_bind(slot),
        };
        if let Some(yuv_bind) = yuv_bind {
            let source_view = self.source_texture.create_view(&wgpu::TextureViewDescriptor::default());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("snap-gpu yuv"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &source_view,
                    resolve_target: None,
                    // 每个像素都会被覆盖，不需要读回旧内容。
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            pass.set_pipeline(&self.yuv.pipeline);
            pass.set_bind_group(0, yuv_bind, &[]);
            pass.draw(0..3, 0..1);
        }
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("snap-gpu compose"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target_view,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            pass.set_pipeline(&self.compose_pipeline);
            pass.set_bind_group(0, &self.compose_bind, &[]);
            pass.draw(0..3, 0..1);
            // 特效与光标只画在画面内框里（CPU 端同样裁剪），按键叠加层画在整幅画布上。
            let clipped = x1 > x0 && y1 > y0;
            if clipped {
                pass.set_scissor_rect(x0, y0, x1 - x0, y1 - y0);
                if marks > 0 {
                    pass.set_pipeline(&self.mark_pipeline);
                    pass.set_bind_group(0, &self.mark_bind, &[]);
                    pass.draw(0..6, 0..marks as u32);
                }
                if let Some(shape) = cursor {
                    if let Some(slot) = self.cursors.get(&shape) {
                        pass.set_pipeline(&self.cursor_pipeline);
                        pass.set_bind_group(0, &slot.bind, &[]);
                        pass.draw(0..6, 0..1);
                    }
                }
                pass.set_scissor_rect(0, 0, cw, ch);
            }
            if frame.overlay {
                if let Some(slot) = self.overlay.as_ref() {
                    pass.set_pipeline(&self.overlay_pipeline);
                    pass.set_bind_group(0, &slot.bind, &[]);
                    pass.draw(0..6, 0..1);
                }
            }
        }
        if output == Output::Palette {
            dispatch_palette(&mut encoder, self.palette_stage()?);
        }
        let output_surface = match output {
            Output::IoSurface { surface } => Some(self.wrap_iosurface(surface, self.canvas, wgpu::TextureUsages::COPY_DST)?),
            _ => None,
        };
        let slot = self.next_slot;
        let staging = &self.staging[slot];
        let read_len = match (output, self.nv12.as_ref()) {
            (Output::Palette, _) => {
                let stage = self.palette.as_ref().ok_or("调色通道没有创建。")?;
                let indices = u64::from(stage.words) * 4;
                encoder.copy_buffer_to_buffer(&stage.palette, 0, staging, 0, PALETTE_BYTES);
                encoder.copy_buffer_to_buffer(&stage.indices, 0, staging, PALETTE_BYTES, indices);
                PALETTE_BYTES + indices
            }
            (Output::Nv12, Some(stage)) => {
                dispatch_nv12(&mut encoder, stage, &stage.tight, ch);
                encoder.copy_buffer_to_buffer(&stage.buffer, 0, staging, 0, stage.padded_len);
                stage.padded_len
            }
            (Output::IoSurface { .. }, _) => {
                let texture = output_surface.as_ref().ok_or("IOSurface 没有包装。")?;
                encoder.copy_texture_to_texture(self.target.as_image_copy(), texture.as_image_copy(), extent(self.canvas));
                0
            }
            (Output::DmaBuf { slot }, Some(stage)) => {
                // 编码器按 256 字节对齐的行距读取；UV 平面紧接在 Y 平面之后。
                let layout = stage.aligned.as_ref().ok_or("NV12 缓冲放不下编码器的排列。")?;
                dispatch_nv12(&mut encoder, stage, layout, ch);
                let target = self.dmabuf_target(slot).ok_or("编码器 DMA-BUF 没有导出或序号越界。")?;
                encoder.copy_buffer_to_buffer(&stage.buffer, 0, target, 0, aligned_nv12_len(layout.stride, ch));
                0
            }
            (Output::Surface { .. }, Some(stage)) => {
                // 只写存储缓冲；提交后由原生命令列表复制进编码器纹理。
                let layout = stage.aligned.as_ref().ok_or("NV12 缓冲放不下编码器纹理的排列。")?;
                dispatch_nv12(&mut encoder, stage, layout, ch);
                0
            }
            _ => {
                let row = padded_row(cw);
                encoder.copy_texture_to_buffer(
                    wgpu::TexelCopyTextureInfo { texture: &self.target, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                    wgpu::TexelCopyBufferInfo {
                        buffer: staging,
                        layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(ch) },
                    },
                    wgpu::Extent3d { width: cw, height: ch, depth_or_array_layers: 1 },
                );
                u64::from(row) * u64::from(ch)
            }
        };
        if let Source::Shared { fence_value, .. } = frame.source {
            self.wait_shared(fence_value)?;
        }
        let submission = self.ctx.queue.submit(std::iter::once(encoder.finish()));
        if let Output::Surface { slot, wait, signal } = output {
            self.copy_to_surface(slot, wait, signal)?;
            self.pending.push_back(Pending { readback: None, output, read_len, submission });
            return Ok(stats);
        }
        if let Output::IoSurface { .. } | Output::DmaBuf { .. } = output {
            self.pending.push_back(Pending { readback: None, output, read_len, submission });
            return Ok(stats);
        }
        let (sender, mapped) = mpsc::channel();
        staging.slice(..read_len).map_async(wgpu::MapMode::Read, move |result| {
            let _ = sender.send(result);
        });
        self.pending.push_back(Pending { readback: Some((slot, mapped)), output, read_len, submission });
        self.next_slot = (slot + 1) % self.staging.len();
        Ok(stats)
    }

    /// 等最早提交的一帧完成并回读到 `out`（清空后写入紧密排列的 BGRA、NV12 或调色结果）；返回回读字节数与等待时间。
    /// 失败时丢弃全部在途帧（调用方改用 CPU 重画它们）。
    pub fn finish(&mut self, out: &mut Vec<u8>) -> Result<FrameStats, GpuError> {
        let result = self.read_oldest(out);
        if result.is_err() {
            self.abandon();
        }
        result
    }

    /// 丢弃全部在途帧并取消映射，之后可以重新提交。
    pub fn abandon(&mut self) {
        for pending in self.pending.drain(..) {
            // 映射未完成或已完成都可以取消；缓冲回到可复用状态。
            if let Some((slot, _)) = pending.readback {
                self.staging[slot].unmap();
            }
        }
        self.next_slot = 0;
    }

    fn read_oldest(&mut self, out: &mut Vec<u8>) -> Result<FrameStats, GpuError> {
        let Some(pending) = self.pending.pop_front() else {
            return Err("没有在途帧。".into());
        };
        let Pending { readback, output, read_len, submission } = pending;
        let (cw, ch) = self.canvas;
        let mut stats = FrameStats::default();
        // 交给编码器纹理的帧不回读。Windows 编码端按围栏等 GPU，这里只检查设备错误；
        // IOSurface 与 DMA-BUF 没有交给编码器的围栏，在这里等 GPU 写完。
        let Some((slot, mapped)) = readback else {
            if let Output::IoSurface { .. } | Output::DmaBuf { .. } = output {
                let started = Instant::now();
                self.ctx
                    .device
                    .poll(wgpu::PollType::Wait { submission_index: Some(submission), timeout: Some(WAIT_LIMIT) })
                    .map_err(|e| GpuError(format!("等待 GPU 合成超时或失败：{e}")))?;
                stats.gpu_millis = started.elapsed().as_secs_f64() * 1000.0;
            }
            self.ctx.errors.take()?;
            return Ok(stats);
        };
        let started = Instant::now();
        let waited = self
            .ctx
            .device
            .poll(wgpu::PollType::Wait { submission_index: Some(submission), timeout: Some(WAIT_LIMIT) })
            .map_err(|e| GpuError(format!("等待 GPU 合成超时或失败：{e}")))
            .and_then(|_| mapped.recv_timeout(WAIT_LIMIT).map_err(|_| GpuError::from("GPU 回读没有完成。")))
            .and_then(|result| result.map_err(|e| GpuError(format!("GPU 回读映射失败：{e}"))));
        let staging = &self.staging[slot];
        if let Err(error) = waited {
            // 映射失败时缓冲仍处于待映射状态，取消映射后才能复用。
            staging.unmap();
            return Err(error);
        }
        stats.gpu_millis = started.elapsed().as_secs_f64() * 1000.0;
        let slice = staging.slice(..read_len);
        let copied = (|| -> Result<u64, GpuError> {
            let view = slice.get_mapped_range().map_err(|e| GpuError(format!("GPU 回读映射失败：{e}")))?;
            out.clear();
            match (output, self.nv12.as_ref()) {
                (Output::Palette, _) => {
                    // 调色板每色一个 u32（R、G、B、0 字节序），之后是序号。
                    let pixels = cw as usize * ch as usize;
                    out.reserve(768 + pixels);
                    for color in view[..PALETTE_BYTES as usize].as_chunks::<4>().0 {
                        out.extend_from_slice(&color[..3]);
                    }
                    out.extend_from_slice(&view[PALETTE_BYTES as usize..PALETTE_BYTES as usize + pixels]);
                }
                (Output::Nv12, Some(stage)) => {
                    // 行宽对齐时去掉每行末尾的补齐字节；宽度是 4 的倍数时一次复制。
                    let (stride, width) = (stage.tight.stride as usize, cw as usize);
                    let rows = ch as usize + ch as usize / 2;
                    if stride == width {
                        out.extend_from_slice(&view[..width * rows]);
                    } else {
                        out.reserve(width * rows);
                        for row in view.chunks_exact(stride).take(rows) {
                            out.extend_from_slice(&row[..width]);
                        }
                    }
                }
                _ => {
                    let (row, width) = (padded_row(cw) as usize, cw as usize * 4);
                    out.reserve(width * ch as usize);
                    for line in view.chunks_exact(row).take(ch as usize) {
                        out.extend_from_slice(&line[..width]);
                    }
                }
            }
            Ok(out.len() as u64)
        })();
        staging.unmap();
        stats.readback_bytes = copied?;
        self.ctx.errors.take()?;
        Ok(stats)
    }

    /// 导入解码器的共享 NV12 纹理与共享围栏（Windows NT 句柄；本函数只打开引用，句柄仍归调用方关闭）。
    /// 纹理须为 `size`（偶数，不小于录制画面）、在本设备所在适配器上创建；之后的帧可以用 [`Source::Shared`]。
    #[cfg(windows)]
    pub fn import_shared_nv12(
        &mut self,
        fence: windows::Win32::Foundation::HANDLE,
        textures: &[windows::Win32::Foundation::HANDLE],
        size: (u32, u32),
    ) -> Result<(), GpuError> {
        use windows::Win32::Graphics::Direct3D12::{ID3D12Fence, ID3D12Resource};
        if !self.ctx.device.features().contains(wgpu::Features::TEXTURE_FORMAT_NV12) {
            return Err("设备不支持 NV12 纹理。".into());
        }
        let (sw, sh) = self.source;
        if size.0 % 2 != 0 || size.1 % 2 != 0 || size.0 < sw || size.1 < sh || textures.is_empty() {
            return Err("共享纹理尺寸与录制画面不一致。".into());
        }
        // 先在原生设备上打开全部句柄，释放 hal 设备的借用后再交给 wgpu 包装。
        let (fence, resources) = {
            // SAFETY: 只调用 OpenSharedHandle 打开新的引用，不改变 wgpu 管理的对象。
            let device = unsafe { self.ctx.device.as_hal::<wgpu::hal::api::Dx12>() }.ok_or("合成设备不是 DX12。")?;
            let raw = device.raw_device();
            let open_error = |e: windows::core::Error| GpuError(format!("无法打开解码器共享的资源：{e}"));
            let mut opened_fence: Option<ID3D12Fence> = None;
            unsafe { raw.OpenSharedHandle(fence, &mut opened_fence) }.map_err(open_error)?;
            let mut resources = Vec::with_capacity(textures.len());
            for &handle in textures {
                let mut resource: Option<ID3D12Resource> = None;
                unsafe { raw.OpenSharedHandle(handle, &mut resource) }.map_err(open_error)?;
                resources.push(resource.ok_or("共享纹理为空。")?);
            }
            (opened_fence.ok_or("共享围栏为空。")?, resources)
        };
        let extent = wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 };
        let descriptor = wgpu::TextureDescriptor {
            label: Some("snap-gpu shared nv12"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::NV12,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        };
        let mut slots = Vec::with_capacity(resources.len());
        for resource in resources {
            // SAFETY: 资源来自本设备同一适配器、按 descriptor 的格式与尺寸创建且已初始化（解码器先写入再推进围栏）；
            // 打开的共享资源处于 COMMON 状态，对应 UNINITIALIZED 的初始状态。
            let texture = unsafe {
                let raw = wgpu::hal::dx12::Device::texture_from_raw(resource, descriptor.format, descriptor.dimension, extent, 1, 1);
                self.ctx.device.create_texture_from_hal::<wgpu::hal::api::Dx12>(raw, &descriptor, wgpu::TextureUses::UNINITIALIZED)
            };
            let bind = self.plane_bind(&texture);
            slots.push((texture, bind));
        }
        self.ctx.errors.take()?;
        self.shared = Some(SharedFrames { fence, slots });
        Ok(())
    }

    /// 是否已导入共享画面。
    pub fn has_shared(&self) -> bool {
        #[cfg(windows)]
        {
            self.shared.is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    fn has_shared_slot(&self, slot: usize) -> bool {
        self.shared_bind(slot).is_some()
    }

    #[cfg(windows)]
    fn shared_bind(&self, slot: usize) -> Option<&wgpu::BindGroup> {
        self.shared.as_ref()?.slots.get(slot).map(|(_, bind)| bind)
    }

    #[cfg(not(windows))]
    fn shared_bind(&self, _: usize) -> Option<&wgpu::BindGroup> {
        None
    }

    /// 导入编码器的共享 NV12 纹理与 `ready`、`released` 两个共享围栏（Windows NT 句柄；只打开引用，句柄仍归调用方关闭）。
    /// 纹理须与画布同尺寸、在本设备所在适配器上创建；之后可以用 [`Output::Surface`] 把合成结果直接交给编码器。
    #[cfg(windows)]
    pub fn import_encode_surfaces(
        &mut self,
        ready: windows::Win32::Foundation::HANDLE,
        released: windows::Win32::Foundation::HANDLE,
        textures: &[windows::Win32::Foundation::HANDLE],
        size: (u32, u32),
    ) -> Result<(), GpuError> {
        use windows::Win32::Graphics::Direct3D12::*;
        let stage = self.nv12.as_ref().ok_or("当前画布尺寸不能直接输出 NV12。")?;
        if stage.aligned.is_none() {
            return Err("NV12 缓冲放不下编码器纹理的排列。".into());
        }
        if size != self.canvas || textures.is_empty() {
            return Err("编码器纹理尺寸与画布不一致。".into());
        }
        let native = |e: windows::core::Error| GpuError(format!("无法导入编码器共享的资源：{e}"));
        // SAFETY: 只读取原生设备与缓冲资源的引用，不改变 wgpu 管理的对象。
        let device = unsafe { self.ctx.device.as_hal::<wgpu::hal::api::Dx12>() }.ok_or("合成设备不是 DX12。")?.raw_device().clone();
        let source = unsafe { stage.buffer.as_hal::<wgpu::hal::api::Dx12>().ok_or("NV12 缓冲不是 DX12 资源。")?.raw_resource().clone() };
        let open_fence = |handle| -> Result<ID3D12Fence, GpuError> {
            let mut fence: Option<ID3D12Fence> = None;
            unsafe { device.OpenSharedHandle(handle, &mut fence) }.map_err(native)?;
            fence.ok_or_else(|| "共享围栏为空。".into())
        };
        let (ready, released) = (open_fence(ready)?, open_fence(released)?);
        let mut slots = Vec::with_capacity(textures.len());
        let mut allocators = Vec::with_capacity(textures.len());
        for &handle in textures {
            let mut resource: Option<ID3D12Resource> = None;
            unsafe { device.OpenSharedHandle(handle, &mut resource) }.map_err(native)?;
            slots.push(resource.ok_or("编码器纹理为空。")?);
            allocators.push(unsafe { device.CreateCommandAllocator::<ID3D12CommandAllocator>(D3D12_COMMAND_LIST_TYPE_DIRECT) }.map_err(native)?);
        }
        let list: ID3D12GraphicsCommandList =
            unsafe { device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocators[0], None) }.map_err(native)?;
        // 新建的命令列表处于录制状态；先关闭，每帧 Reset 后再录。
        unsafe { list.Close() }.map_err(native)?;
        let last = vec![0; slots.len()];
        self.surfaces = Some(SurfaceTargets { ready, released, slots, allocators, list, last, source });
        Ok(())
    }

    /// 是否已导入编码器纹理。
    pub fn has_surfaces(&self) -> bool {
        #[cfg(windows)]
        {
            self.surfaces.is_some()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    fn has_surface_slot(&self, slot: usize) -> bool {
        #[cfg(windows)]
        {
            self.surfaces.as_ref().is_some_and(|targets| slot < targets.slots.len())
        }
        #[cfg(not(windows))]
        {
            let _ = slot;
            false
        }
    }

    /// 在 wgpu 的提交之后、同一条队列上：等编码端用完 `slot`，把存储缓冲里的 Y、UV 平面复制进那张 NV12 纹理，
    /// 再推进 `ready` 围栏。队列按顺序执行，下一帧的计算通道不会在复制之前改写存储缓冲。
    #[cfg(windows)]
    fn copy_to_surface(&mut self, slot: usize, wait: u64, signal: u64) -> Result<(), GpuError> {
        use std::mem::ManuallyDrop;
        use windows::{
            core::Interface,
            Win32::Graphics::{
                Direct3D12::*,
                Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8_UNORM},
            },
        };
        let (cw, ch) = self.canvas;
        let stride = self.nv12.as_ref().and_then(|stage| stage.aligned.as_ref()).ok_or("NV12 缓冲放不下编码器纹理的排列。")?.stride;
        let targets = self.surfaces.as_mut().ok_or("编码器纹理没有导入。")?;
        let native = |e: windows::core::Error| GpuError(format!("无法把合成画面交给编码器：{e}"));
        let texture = targets.slots.get(slot).ok_or("编码器纹理序号越界。")?;
        let transition = |before, after| D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: ManuallyDrop::new(Some(texture.clone())),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        };
        // 释放屏障里手动持有的资源引用。
        let release_barrier = |barrier: D3D12_RESOURCE_BARRIER| unsafe {
            let transition = ManuallyDrop::into_inner(barrier.Anonymous.Transition);
            drop(ManuallyDrop::into_inner(transition.pResource));
        };
        unsafe {
            // 分配器上一次录的复制必须已执行完（通常早已完成：编码端等它之后才交还这张纹理）。
            let previous = targets.last[slot];
            if targets.ready.GetCompletedValue() < previous {
                targets.ready.SetEventOnCompletion(previous, windows::Win32::Foundation::HANDLE::default()).map_err(native)?;
            }
            let allocator = &targets.allocators[slot];
            allocator.Reset().map_err(native)?;
            targets.list.Reset(allocator, None).map_err(native)?;
            let to_copy = transition(D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST);
            targets.list.ResourceBarrier(std::slice::from_ref(&to_copy));
            release_barrier(to_copy);
            let planes: [(u32, DXGI_FORMAT, u32, u32, u64); 2] = [
                (0, DXGI_FORMAT_R8_UNORM, cw, ch, 0),
                (1, DXGI_FORMAT_R8G8_UNORM, cw / 2, ch / 2, u64::from(stride) * u64::from(ch)),
            ];
            for (plane, format, width, height, offset) in planes {
                let destination = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(texture.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: plane },
                };
                let source = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: ManuallyDrop::new(Some(targets.source.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: offset,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: width, Height: height, Depth: 1, RowPitch: stride },
                        },
                    },
                };
                targets.list.CopyTextureRegion(&destination, 0, 0, 0, &source, None);
                drop(ManuallyDrop::into_inner(destination.pResource));
                drop(ManuallyDrop::into_inner(source.pResource));
            }
            let to_common = transition(D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON);
            targets.list.ResourceBarrier(std::slice::from_ref(&to_common));
            release_barrier(to_common);
            targets.list.Close().map_err(native)?;
            // SAFETY: 只在 wgpu 刚提交的同一队列上追加等待、执行与推进围栏；本合成器是这条队列唯一的提交者所在线程。
            let queue = self.ctx.queue.as_hal::<wgpu::hal::api::Dx12>().ok_or("合成队列不是 DX12。")?;
            let queue = queue.as_raw();
            queue.Wait(&targets.released, wait).map_err(native)?;
            queue.ExecuteCommandLists(&[Some(targets.list.cast::<ID3D12CommandList>().map_err(native)?)]);
            queue.Signal(&targets.ready, signal).map_err(native)?;
        }
        targets.last[slot] = signal;
        Ok(())
    }

    #[cfg(not(windows))]
    fn copy_to_surface(&mut self, _: usize, _: u64, _: u64) -> Result<(), GpuError> {
        Err("当前平台不支持编码器纹理。".into())
    }

    /// 导出 `count` 块交给编码器的 NV12 DMA-BUF（Linux 零拷贝编码），替换之前导出的；之后可以用
    /// [`Output::DmaBuf`] 把合成结果写进第 `slot` 块。需要设备支持 DMA-BUF 并且画布能输出 NV12。
    #[cfg(target_os = "linux")]
    pub fn export_dmabufs(&mut self, count: usize) -> Result<Vec<DmaBufTarget>, GpuError> {
        let (_, ch) = self.canvas;
        let stride = self.nv12.as_ref().and_then(|stage| stage.aligned.as_ref()).ok_or("当前画布不能输出编码器的 NV12 排列。")?.stride;
        let len = aligned_nv12_len(stride, ch);
        self.exports.clear();
        let mut targets = Vec::with_capacity(count);
        for _ in 0..count {
            let (buffer, fd) = crate::dmabuf::export_buffer(&self.ctx, len)?;
            self.exports.push(buffer);
            let stride = u64::from(stride);
            targets.push(DmaBufTarget { fd, len, planes: [(0, stride), (stride * u64::from(ch), stride)] });
        }
        Ok(targets)
    }

    #[cfg(target_os = "linux")]
    fn dmabuf_target(&self, slot: usize) -> Option<&wgpu::Buffer> {
        self.exports.get(slot)
    }

    #[cfg(not(target_os = "linux"))]
    fn dmabuf_target(&self, _: usize) -> Option<&wgpu::Buffer> {
        None
    }

    /// 取一帧 DMA-BUF NV12 的 Y / UV 平面绑定组：先等解码器写完（缓冲上的隐式写栅栏），
    /// 再按缓冲标识查缓存，没有时导入。
    #[cfg(target_os = "linux")]
    fn import_dmabuf(&mut self, buffer: DmaBufNv12) -> Result<wgpu::BindGroup, GpuError> {
        // SAFETY: 调用方保证 fd 在 finish 取回这一帧之前有效（见 Source::DmaBuf）。
        let fd = unsafe { std::os::fd::BorrowedFd::borrow_raw(buffer.fd) };
        crate::dmabuf::wait_fences(fd, false, WAIT_LIMIT)?;
        let key = crate::dmabuf::BufferKey::of(fd, &buffer)?;
        if let Some((_, bind)) = self.imports.get(&key) {
            return Ok(bind.clone());
        }
        if self.imports.len() >= MAX_IMPORTS {
            self.imports.clear();
        }
        let size = (self.source.0.next_multiple_of(2), self.source.1.next_multiple_of(2));
        let texture = crate::dmabuf::import_nv12(&self.ctx, buffer, size)?;
        let bind = self.plane_bind(&texture);
        self.imports.insert(key, (texture, bind.clone()));
        Ok(bind)
    }

    #[cfg(not(target_os = "linux"))]
    fn import_dmabuf(&mut self, _: DmaBufNv12) -> Result<wgpu::BindGroup, GpuError> {
        Err("当前平台不支持 DMA-BUF。".into())
    }

    /// NV12 纹理的 Y（R8）与 UV（RG8）平面视图组成的绑定组，交给 YUV → BGRA 通道采样。
    #[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
    fn plane_bind(&self, texture: &wgpu::Texture) -> wgpu::BindGroup {
        let plane = |aspect, format| texture.create_view(&wgpu::TextureViewDescriptor { format: Some(format), aspect, ..Default::default() });
        let luma = plane(wgpu::TextureAspect::Plane0, wgpu::TextureFormat::R8Unorm);
        let chroma = plane(wgpu::TextureAspect::Plane1, wgpu::TextureFormat::Rg8Unorm);
        self.ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("snap-gpu nv12 planes"),
            layout: &self.yuv.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&luma) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&chroma) },
            ],
        })
    }

    /// 能否用 [`Source::IoSurface`] / [`Output::IoSurface`]：macOS 上统一内存的显卡（Apple 芯片）。
    /// 独立显卡的 IOSurface 纹理要 Managed 存储并手动同步，暂不支持。
    pub fn supports_iosurface(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            use objc2_metal::MTLDevice;
            // SAFETY: 只读取设备属性。
            unsafe { self.ctx.device.as_hal::<wgpu::hal::api::Metal>() }.is_some_and(|device| device.raw_device().hasUnifiedMemory())
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }

    /// 把 BGRA IOSurface（`IOSurfaceRef` 的地址）包装成 `size` 的 wgpu 纹理，与 IOSurface 共用内存。
    /// 同一个 IOSurface 以同一用途包装过时直接复用。
    #[cfg(target_os = "macos")]
    fn wrap_iosurface(&mut self, surface: usize, size: (u32, u32), usage: wgpu::TextureUsages) -> Result<wgpu::Texture, GpuError> {
        use objc2_io_surface::IOSurfaceRef;
        use objc2_metal::{MTLDevice, MTLPixelFormat, MTLStorageMode, MTLTextureDescriptor, MTLTextureType, MTLTextureUsage};
        if surface == 0 {
            return Err("IOSurface 为空。".into());
        }
        // SAFETY: 调用方保证地址是存活的 IOSurfaceRef，且在 GPU 用完之前不释放。
        let iosurface: &IOSurfaceRef = unsafe { &*(surface as *const IOSurfaceRef) };
        // 'BGRA'
        if iosurface.width() != size.0 as usize || iosurface.height() != size.1 as usize || iosurface.pixel_format() != 0x4247_5241 {
            return Err("IOSurface 的尺寸或像素格式与合成器不一致。".into());
        }
        let key = (surface, usage.bits());
        if let Some(texture) = self.wrapped.get(&key) {
            return Ok(texture.clone());
        }
        let raw = {
            // SAFETY: 只用原生设备新建一个引用 IOSurface 的纹理，不改变 wgpu 管理的对象。
            let device = unsafe { self.ctx.device.as_hal::<wgpu::hal::api::Metal>() }.ok_or("合成设备不是 Metal。")?;
            let descriptor = unsafe {
                MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                    MTLPixelFormat::BGRA8Unorm,
                    size.0 as usize,
                    size.1 as usize,
                    false,
                )
            };
            descriptor.setUsage(MTLTextureUsage::ShaderRead | MTLTextureUsage::RenderTarget);
            descriptor.setStorageMode(MTLStorageMode::Shared);
            device.raw_device().newTextureWithDescriptor_iosurface_plane(&descriptor, iosurface, 0).ok_or("无法把 IOSurface 包装成 Metal 纹理。")?
        };
        if self.wrapped.len() >= MAX_IMPORTS {
            self.wrapped.clear();
        }
        let descriptor = wgpu::TextureDescriptor {
            label: Some("snap-gpu iosurface"),
            size: extent(size),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage,
            view_formats: &[],
        };
        // SAFETY: 纹理按 descriptor 的格式与尺寸创建、内容已由解码器写好（或即将被整幅覆盖）；Metal 没有资源状态。
        let texture = unsafe {
            let hal = wgpu::hal::metal::Device::texture_from_raw(
                raw,
                descriptor.format,
                MTLTextureType::Type2D,
                1,
                1,
                wgpu::hal::CopyExtent { width: size.0, height: size.1, depth: 1 },
                None,
            );
            self.ctx.device.create_texture_from_hal::<wgpu::hal::api::Metal>(hal, &descriptor, wgpu::TextureUses::UNINITIALIZED)
        };
        self.wrapped.insert(key, texture.clone());
        Ok(texture)
    }

    #[cfg(not(target_os = "macos"))]
    fn wrap_iosurface(&mut self, _: usize, _: (u32, u32), _: wgpu::TextureUsages) -> Result<wgpu::Texture, GpuError> {
        Err("当前平台不支持 IOSurface。".into())
    }

    /// 让 GPU 队列在执行本帧前等共享围栏到 `value`（解码端的复制完成）；不阻塞 CPU。
    #[cfg(windows)]
    fn wait_shared(&self, value: u64) -> Result<(), GpuError> {
        let shared = self.shared.as_ref().ok_or("共享画面没有导入。")?;
        // SAFETY: 只在 wgpu 将要提交的同一队列上插入一个等待；本合成器是这条队列唯一的提交者所在线程。
        let queue = unsafe { self.ctx.queue.as_hal::<wgpu::hal::api::Dx12>() }.ok_or("合成队列不是 DX12。")?;
        unsafe { queue.as_raw().Wait(&shared.fence, value) }.map_err(|e| GpuError(format!("无法等待解码器共享围栏：{e}")))
    }

    #[cfg(not(windows))]
    fn wait_shared(&self, _: u64) -> Result<(), GpuError> {
        Err("当前平台不支持共享画面。".into())
    }

    /// 把特效写进 `scratch`（每个 16 个 f32），返回数量；完全透明或不在范围内的特效跳过。
    fn pack_marks(&mut self, marks: &[Mark]) -> usize {
        self.scratch.clear();
        let mut count = 0;
        for mark in marks {
            let values: [f32; MARK_FLOATS] = match *mark {
                Mark::Segment { from, to, width, color, alpha } => {
                    if alpha <= 0.0 {
                        continue;
                    }
                    let half = (width / 2.0).max(0.5);
                    let reach = half + 1.0;
                    let [r, g, b] = rgb(color);
                    let bounds = [from.0.min(to.0) - reach, from.1.min(to.1) - reach, from.0.max(to.0) + reach, from.1.max(to.1) + reach];
                    [
                        from.0 as f32, from.1 as f32, to.0 as f32, to.1 as f32,
                        half as f32, alpha as f32, 0.0, 0.0,
                        r, g, b, 1.0,
                        bounds[0].floor() as f32, bounds[1].floor() as f32, bounds[2].ceil() as f32, bounds[3].ceil() as f32,
                    ]
                }
                Mark::Ripple { center, radius, thickness, color, alpha } => {
                    if alpha <= 0.0 || thickness <= 0.0 {
                        continue;
                    }
                    let reach = radius + thickness;
                    let [r, g, b] = rgb(color);
                    [
                        center.0 as f32, center.1 as f32, radius as f32, (thickness / 2.0) as f32,
                        0.0, alpha as f32, 1.0, 0.0,
                        r, g, b, 1.0,
                        (center.0 - reach).floor() as f32, (center.1 - reach).floor() as f32,
                        (center.0 + reach).ceil() as f32, (center.1 + reach).ceil() as f32,
                    ]
                }
            };
            push_f32(&mut self.scratch, &values);
            count += 1;
        }
        count
    }

    /// 写光标参数；形状未上传或倍率无效时返回 None（不画）。
    fn prepare_cursor(&mut self, draw: CursorDraw) -> Result<Option<usize>, GpuError> {
        let Some(slot) = self.cursors.get(&draw.shape) else { return Ok(None) };
        if draw.scale <= 0.0 {
            return Ok(None);
        }
        let (sin, cos) = draw.tilt.to_radians().sin_cos();
        let (hx, hy) = slot.hotspot;
        let (w, h) = (f64::from(slot.size.0), f64::from(slot.size.1));
        // 四角经缩放、绕热点旋转后的外接框（与 CPU 端相同），裁剪由剪刀矩形完成。
        let corners = [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)].map(|(x, y)| {
            let (dx, dy) = ((x - hx) * draw.scale, (y - hy) * draw.scale);
            (draw.at.0 + dx * cos - dy * sin, draw.at.1 + dx * sin + dy * cos)
        });
        let min_x = corners.iter().map(|p| p.0).fold(f64::MAX, f64::min).floor();
        let max_x = corners.iter().map(|p| p.0).fold(f64::MIN, f64::max).ceil();
        let min_y = corners.iter().map(|p| p.1).fold(f64::MAX, f64::min).floor();
        let max_y = corners.iter().map(|p| p.1).fold(f64::MIN, f64::max).ceil();
        let (cw, ch) = self.canvas;
        let values = [
            draw.at.0 as f32, draw.at.1 as f32, draw.scale as f32, 0.0,
            cos as f32, sin as f32, hx as f32, hy as f32,
            min_x as f32, min_y as f32, max_x as f32, max_y as f32,
            cw as f32, ch as f32, 0.0, 0.0,
        ];
        self.ctx.queue.write_buffer(&self.cursor_uniform, 0, &floats(&values));
        Ok(Some(draw.shape))
    }
}

fn mark_storage(device: &wgpu::Device, capacity: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("snap-gpu marks"),
        size: (capacity * MARK_FLOATS * 4) as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn mark_bind_group(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, marks: &wgpu::Buffer, canvas: &wgpu::Buffer) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("snap-gpu marks"),
        layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: marks.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: canvas.as_entire_binding() },
        ],
    })
}

fn extent(size: (u32, u32)) -> wgpu::Extent3d {
    wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 }
}

/// 按 `stride` 行距排列的 NV12 字节数（Y 平面 `height` 行，UV 平面 `height / 2` 行）。
fn aligned_nv12_len(stride: u32, height: u32) -> u64 {
    u64::from(stride) * (u64::from(height) + u64::from(height / 2))
}

/// 记录 NV12 计算通道：按 `layout` 的行距把渲染目标转换进存储缓冲。
fn dispatch_nv12(encoder: &mut wgpu::CommandEncoder, stage: &Nv12Stage, layout: &Nv12Layout, height: u32) {
    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("snap-gpu nv12"), timestamp_writes: None });
    pass.set_pipeline(&stage.pipeline);
    pass.set_bind_group(0, &layout.bind, &[]);
    pass.dispatch_workgroups((layout.stride / 4).div_ceil(WORKGROUP), (height / 2).div_ceil(WORKGROUP), 1);
}

/// 创建调色通道：四个计算管线共用一个绑定组（画布纹理、调色板、累加与序号缓冲）。
fn build_palette_stage(ctx: &Context, target: &wgpu::Texture, (cw, ch): (u32, u32)) -> PaletteStage {
    let device = &ctx.device;
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("snap-gpu palette"),
        source: wgpu::ShaderSource::Wgsl(include_str!("shaders/palette.wgsl").into()),
    });
    let compute = wgpu::ShaderStages::COMPUTE;
    let storage = wgpu::BufferBindingType::Storage { read_only: false };
    let group = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("snap-gpu palette"),
        entries: &[
            buffer_entry(0, compute, UNIFORM),
            texture_entry(1, compute),
            buffer_entry(2, compute, storage),
            buffer_entry(3, compute, storage),
            buffer_entry(4, compute, storage),
        ],
    });
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("snap-gpu palette"),
        bind_group_layouts: &[Some(&group)],
        immediate_size: 0,
    });
    let pipeline = |entry: &str| {
        device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("snap-gpu palette"),
            layout: Some(&pipeline_layout),
            module: &shader,
            entry_point: Some(entry),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        })
    };
    let buffer = |label: &str, size: u64, usage: wgpu::BufferUsages| {
        device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage, mapped_at_creation: false })
    };
    let pixels = cw * ch;
    let words = pixels.div_ceil(4);
    // 每个调用处理一个字（4 个像素），工作组 64 个调用；一维放不下时折成多行。
    let grid = |calls: u32| {
        let groups = calls.div_ceil(64);
        let wide = groups.min(ctx.limits.max_compute_workgroups_per_dimension);
        (wide, groups.div_ceil(wide))
    };
    let groups = grid(words);
    // 统计通道只取每 PALETTE_SAMPLE 个字中的一个（与 palette.wgsl 的 SAMPLE 相同）。
    let samples = words.div_ceil(PALETTE_SAMPLE);
    let sample_groups = grid(samples);
    let uniform = buffer("snap-gpu palette uniform", 32, wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST);
    let mut size = Vec::with_capacity(32);
    for value in [cw, ch, words, groups.0 * 64, samples, sample_groups.0 * 64, 0, 0] {
        size.extend_from_slice(&value.to_ne_bytes());
    }
    ctx.queue.write_buffer(&uniform, 0, &size);
    let read_out = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC;
    let palette = buffer("snap-gpu palette", PALETTE_BYTES, read_out);
    // wgpu 创建的缓冲内容为零，累加从零开始；每轮更新后着色器自己清零。
    let sums = buffer("snap-gpu palette sums", PALETTE_SUMS * 4, wgpu::BufferUsages::STORAGE);
    let indices = buffer("snap-gpu palette indices", u64::from(words) * 4, read_out);
    let target_view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("snap-gpu palette"),
        layout: &group,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&target_view) },
            wgpu::BindGroupEntry { binding: 2, resource: palette.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 3, resource: sums.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 4, resource: indices.as_entire_binding() },
        ],
    });
    PaletteStage {
        seed: pipeline("cs_seed"),
        accumulate: pipeline("cs_accumulate"),
        update: pipeline("cs_update"),
        map: pipeline("cs_map"),
        bind,
        _uniform: uniform,
        _sums: sums,
        palette,
        indices,
        words,
        groups,
        sample_groups,
        seeded: false,
    }
}

/// 记录调色：首帧先取样作初值，然后若干轮 k-means（统计 → 更新），最后按调色板写序号。
/// 每步一个计算通道，前一步的写入对后一步可见。
fn dispatch_palette(encoder: &mut wgpu::CommandEncoder, stage: &mut PaletteStage) {
    let step = |encoder: &mut wgpu::CommandEncoder, pipeline: &wgpu::ComputePipeline, groups: (u32, u32)| {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some("snap-gpu palette"), timestamp_writes: None });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &stage.bind, &[]);
        pass.dispatch_workgroups(groups.0, groups.1, 1);
    };
    let rounds = if stage.seeded { PALETTE_ROUNDS } else { SEED_ROUNDS };
    if !stage.seeded {
        step(encoder, &stage.seed, (1, 1));
        stage.seeded = true;
    }
    for _ in 0..rounds {
        step(encoder, &stage.accumulate, stage.sample_groups);
        step(encoder, &stage.update, (1, 1));
    }
    step(encoder, &stage.map, stage.groups);
}

/// 从 `data` 的 `offset` 处按 `stride` 行距上传一个平面的 `size` 区域（Y 为 R8，UV 为 RG8）。
fn write_plane(queue: &wgpu::Queue, texture: &wgpu::Texture, offset: u64, stride: u32, size: (u32, u32), data: &[u8]) {
    queue.write_texture(
        wgpu::TexelCopyTextureInfo { texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        data,
        wgpu::TexelCopyBufferLayout { offset, bytes_per_row: Some(stride), rows_per_image: Some(size.1) },
        wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
    );
}

/// 上传紧密排列的 4 字节像素（BGRA 或 RGBA 由纹理格式决定）。
fn write_bgra(queue: &wgpu::Queue, texture: &wgpu::Texture, size: (u32, u32), data: &[u8]) {
    queue.write_texture(
        wgpu::TexelCopyTextureInfo { texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        data,
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size.0 * 4), rows_per_image: Some(size.1) },
        wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
    );
}
