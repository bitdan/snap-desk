//! 导出时的 GPU 合成：把 [`super::Renderer`] 的绘制计划换算成 snap-gpu 的指令并回读结果。
//!
//! CPU 合成器（[`super::compose::Composer`]）仍是像素基准：底图（背景 + 阴影）由它算好后整张上传，
//! 视野、聚光、特效与光标在着色器里按同一公式绘制，按键提示在 CPU 上栅格化成叠加层、内容变化时才上传。
//! 适配器或设备不可用、任何一帧失败时由调用方改用 CPU 合成，导出不会因此失败。
use super::{compose::Composer, KeyHints, Plan, PlanMark, SourceFrame};
use crate::recording::decoder::{SharedFrame, SharedHandles};
use crate::recording::surface::SurfacePool;
use crate::recording::{cursor_track::CursorShape, frame::BgraImage, stats::COPIES};
use snap_gpu::{Context, ContextOptions, Output};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// 进程内共享的 GPU 设备：创建一次需要几十到几百毫秒，多次导出复用。
/// 创建失败后本进程不再尝试（避免每次导出都等一次失败）；设备丢失时丢弃，下次导出重新创建。
/// 设备常驻约 100 MB 私有内存与同等的 GPU 共享内存（集显实测），空闲 [`IDLE`] 后由 [`release_idle`] 释放。
enum Shared {
    Untried,
    /// `idle_since`：最近一次被取用或用完的时间。
    Ready { context: Arc<Context>, idle_since: Instant },
    Unavailable,
}

static SHARED: Mutex<Shared> = Mutex::new(Shared::Untried);

/// 与 OCR 引擎相同：空闲五分钟后释放设备，下次导出重新创建。
pub const IDLE: Duration = Duration::from_secs(300);

/// 设备用完（导出结束）时刷新空闲计时。
fn touch() {
    if let Shared::Ready { idle_since, .. } = &mut *SHARED.lock().unwrap_or_else(|e| e.into_inner()) {
        *idle_since = Instant::now();
    }
}

/// 设备空闲满 `idle` 且没有导出在用时释放。返回是否仍持有设备，调用方据此决定是否继续定时检查。
pub fn release_idle(idle: Duration) -> bool {
    let mut shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    let Shared::Ready { context, idle_since } = &mut *shared else {
        return false;
    };
    // 导出还拿着设备：从现在重新计时。持锁期间 `context()` 无法再取出新的引用。
    if Arc::strong_count(context) > 1 {
        *idle_since = Instant::now();
        return true;
    }
    if idle_since.elapsed() < idle {
        return true;
    }
    // 持锁析构，避免旧设备尚未销毁时又创建新设备。
    *shared = Shared::Untried;
    log::info!("event=gpu.released module=gpu reason=idle");
    false
}

/// 环境变量 `SNAP_DESK_GPU=0` 关闭 GPU 合成（排查画面问题、对比性能）。
pub fn enabled() -> bool {
    std::env::var_os("SNAP_DESK_GPU").is_none_or(|value| value != "0")
}

/// GPU 合成所在显卡的 LUID（Windows），解码器据此在同一块显卡上解码并共享画面。
pub fn adapter_luid(context: &Context) -> Option<i64> {
    #[cfg(windows)]
    {
        context.adapter_luid()
    }
    #[cfg(not(windows))]
    {
        let _ = context;
        None
    }
}

/// 取共享设备；不可用时返回原因。
pub fn context() -> Result<Arc<Context>, String> {
    let mut shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    if let Shared::Ready { context, idle_since } = &mut *shared {
        if !context.is_lost() {
            *idle_since = Instant::now();
            return Ok(Arc::clone(context));
        }
        *shared = Shared::Untried;
    }
    if matches!(*shared, Shared::Unavailable) {
        return Err("GPU 不可用（本次运行已检测过）。".into());
    }
    // Linux 零拷贝解码要在创建设备时开启 DMA-BUF 扩展。
    let options = ContextOptions { dmabuf: cfg!(target_os = "linux"), ..ContextOptions::default() };
    match Context::new(options) {
        Ok(context) => {
            let adapter = context.adapter();
            log::info!(
                "event=gpu.ready module=gpu adapter={:?} backend={} software={}",
                adapter.name,
                adapter.backend,
                adapter.software
            );
            *shared = Shared::Ready { context: Arc::clone(&context), idle_since: Instant::now() };
            Ok(context)
        }
        Err(error) => {
            *shared = Shared::Unavailable;
            Err(error.to_string())
        }
    }
}

/// 按键提示带：画布全宽、角落所在的一条横带；只栅格化这一条，4K 下也只有一两兆字节。
struct KeyBand {
    y: u32,
    black: BgraImage,
    white: BgraImage,
    /// 最近一次上传的预乘内容；相同则不再上传。
    uploaded: Vec<u8>,
    scratch: Vec<u8>,
}

/// 一次导出的 GPU 合成状态。
pub struct GpuFrames {
    compositor: snap_gpu::Compositor,
    canvas: (u32, u32),
    views: Vec<(f64, f64, f64, f64)>,
    marks: Vec<snap_gpu::Mark>,
    band: Option<KeyBand>,
    /// 放在最后：字段按声明顺序析构，合成器的纹理先丢弃，再由它回收并刷新空闲计时。
    _lease: Lease,
}

/// 导出结束时回收合成器丢下的显存，并从此刻开始计算设备空闲时间。
struct Lease(Arc<Context>);

impl Drop for Lease {
    fn drop(&mut self) {
        self.0.reclaim();
        touch();
    }
}

impl GpuFrames {
    /// 按 CPU 合成器的底图与画面位置准备 GPU 资源；`context` 通常来自 [`context`]。
    pub fn new(context: Arc<Context>, composer: &Composer, source: (u32, u32)) -> Result<Self, String> {
        let layout = composer.layout;
        let scene = snap_gpu::Scene {
            canvas: layout.canvas,
            source,
            base_bgra: composer.base(),
            inner: layout.inner,
            radius: layout.radius,
        };
        let lease = Lease(Arc::clone(&context));
        let compositor = snap_gpu::Compositor::new(context, &scene).map_err(|e| e.to_string())?;
        COPIES.gpu_upload(composer.base().len());
        Ok(Self {
            compositor,
            canvas: layout.canvas,
            views: Vec::with_capacity(8),
            marks: Vec::with_capacity(64),
            band: None,
            _lease: lease,
        })
    }

    pub fn supports_nv12(&self) -> bool {
        self.compositor.supports_nv12()
    }

    /// 能否在 GPU 上调色、直接输出 GIF 的调色板与序号。
    pub fn supports_palette(&self) -> bool {
        self.compositor.supports_palette()
    }

    /// 能否直接合成与输出 IOSurface（macOS 零拷贝，Apple 芯片）。
    pub fn supports_iosurface(&self) -> bool {
        self.compositor.supports_iosurface()
    }

    pub fn adapter(&self) -> &snap_gpu::AdapterSummary {
        self.compositor.context().adapter()
    }

    /// 导入解码器的共享纹理池（Windows 零拷贝解码）；之后的共享帧不经过内存。
    pub fn import_shared(&mut self, handles: &SharedHandles) -> Result<(), String> {
        #[cfg(windows)]
        {
            self.compositor.import_shared_nv12(handles.fence, &handles.textures, handles.size).map_err(|e| e.to_string())
        }
        #[cfg(not(windows))]
        {
            match *handles {}
        }
    }

    /// 导入编码器的纹理池（Windows 零拷贝编码）；之后可以用 [`Output::Surface`] 把合成结果直接交给编码器。
    pub fn import_surfaces(&mut self, pool: &SurfacePool) -> Result<(), String> {
        #[cfg(windows)]
        {
            self.compositor
                .import_encode_surfaces(pool.ready_handle(), pool.released_handle(), pool.texture_handles(), pool.size())
                .map_err(|e| e.to_string())
        }
        // macOS 的 IOSurface 逐帧包装（见 `Output::IoSurface`）、Linux 的 DMA-BUF 由合成器导出
        // （见 [`GpuFrames::export_dmabufs`]），都不需要导入。
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let _ = pool;
            Err("这个平台不需要导入编码纹理池。".into())
        }
        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        {
            match *pool {}
        }
    }

    /// 导出编码器用的 NV12 DMA-BUF 池（Linux 零拷贝编码）；设备或画布不支持时返回错误。
    #[cfg(target_os = "linux")]
    pub fn export_dmabufs(&mut self, size: (u32, u32)) -> Result<std::sync::Arc<SurfacePool>, String> {
        let targets = self.compositor.export_dmabufs(SurfacePool::SLOTS).map_err(|e| e.to_string())?;
        SurfacePool::new(targets, size)
    }

    /// 合成一帧并立即回读到 `out`（BGRA 或 NV12，紧密排列）；须没有在途帧。
    #[cfg(test)]
    pub fn render(
        &mut self,
        shapes: &[CursorShape],
        plan: &Plan,
        image: &BgraImage,
        output: Output,
        out: &mut Vec<u8>,
    ) -> Result<snap_gpu::FrameStats, String> {
        self.submit(shapes, plan, &SourceFrame::Bgra(image.clone()), output)?;
        self.finish(out)
    }

    /// 在途帧数；达到 [`snap_gpu::FRAMES_IN_FLIGHT`] 时须先 [`Self::finish`]。
    pub fn in_flight(&self) -> usize {
        self.compositor.in_flight()
    }

    /// 取回最早提交的一帧（BGRA、NV12 或调色结果，紧密排列）。失败时全部在途帧作废，调用方改用 CPU 重画。
    pub fn finish(&mut self, out: &mut Vec<u8>) -> Result<snap_gpu::FrameStats, String> {
        let stats = self.compositor.finish(out).map_err(|e| e.to_string())?;
        COPIES.gpu_readback(stats.readback_bytes as usize);
        Ok(stats)
    }

    /// 提交一帧的合成，不等待 GPU。
    pub fn submit(&mut self, shapes: &[CursorShape], plan: &Plan, frame: &SourceFrame, output: Output) -> Result<(), String> {
        // 合成器不能直接读的显存画面（没有导入共享纹理池、显卡不支持 IOSurface）先回读，再按上传路径处理。
        let readback;
        let frame = match frame {
            SourceFrame::Shared(shared) => match self.readable(shared)? {
                Some(frame) => {
                    readback = frame;
                    &readback
                }
                None => frame,
            },
            other => other,
        };
        let (width, height) = frame.size();
        let source = (f64::from(width), f64::from(height));
        self.views.clear();
        self.views.extend(plan.views.iter().map(|view| view.rect(source)));
        self.marks.clear();
        for mark in &plan.marks {
            match *mark {
                PlanMark::Segment { from, to, width, color, alpha } => {
                    self.marks.push(snap_gpu::Mark::Segment { from, to, width, color, alpha });
                }
                // 与 Composer::draw_ripple 相同的半径、环宽与淡出。
                PlanMark::Ripple { center, progress, size, color } => {
                    if (0.0..1.0).contains(&progress) {
                        self.marks.push(snap_gpu::Mark::Ripple {
                            center,
                            radius: size * (0.25 + 0.75 * progress),
                            thickness: (size * 0.12).max(1.5),
                            color,
                            alpha: 0.7 * (1.0 - progress),
                        });
                    }
                }
            }
        }
        let cursor = match plan.cursor {
            Some(cursor) => match shapes.get(cursor.shape) {
                Some(shape) => {
                    if !self.compositor.has_cursor(cursor.shape) {
                        self.compositor
                            .upload_cursor(cursor.shape, (shape.width, shape.height), shape.hotspot, &shape.rgba)
                            .map_err(|e| e.to_string())?;
                    }
                    Some(snap_gpu::CursorDraw { shape: cursor.shape, at: cursor.at, scale: cursor.scale, tilt: cursor.tilt })
                }
                None => None,
            },
            None => None,
        };
        let overlay = match &plan.keys {
            Some(keys) => self.key_overlay(keys)?,
            None => false,
        };
        let frame = snap_gpu::FrameDesc {
            source: match frame {
                SourceFrame::Bgra(image) => snap_gpu::Source::Bgra(&image.data),
                SourceFrame::Nv12(nv12) => snap_gpu::Source::Nv12 {
                    data: &nv12.data,
                    stride: u32::try_from(nv12.stride).map_err(|_| "NV12 行宽超出范围。".to_string())?,
                    rows: u32::try_from(nv12.rows).map_err(|_| "NV12 行数超出范围。".to_string())?,
                },
                SourceFrame::Shared(shared) => shared_source(shared),
            },
            views: &self.views,
            spotlight: plan.spotlight.map(|(center, radius, strength)| snap_gpu::Spotlight { center, radius, strength }),
            marks: &self.marks,
            cursor,
            overlay,
        };
        let stats = self.compositor.submit(&frame, output).map_err(|e| e.to_string())?;
        COPIES.gpu_upload(stats.upload_bytes as usize);
        Ok(())
    }

    /// 合成器不能直接读这一帧显存画面时回读成可上传的画面；能直接读时返回 None。
    fn readable(&self, shared: &SharedFrame) -> Result<Option<SourceFrame>, String> {
        #[cfg(windows)]
        {
            if self.compositor.has_shared() {
                return Ok(None);
            }
            shared.read_nv12().map(|nv12| Some(SourceFrame::Nv12(nv12)))
        }
        #[cfg(target_os = "macos")]
        {
            if self.compositor.supports_iosurface() {
                return Ok(None);
            }
            shared.read_bgra().map(|image| Some(SourceFrame::Bgra(image)))
        }
        #[cfg(target_os = "linux")]
        {
            if self.compositor.context().supports_dmabuf() {
                return Ok(None);
            }
            shared.read_bgra().map(|image| Some(SourceFrame::Bgra(image)))
        }
        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        {
            match *shared {}
        }
    }

    /// 在角落横带上画按键提示：分别画在黑底与白底上，二者之差即每个像素的不透明度
    /// （提示是一连串“颜色 × a + 原色 × (1 − a)”混合，黑底结果正好是预乘颜色）。
    /// 返回是否有可见内容；内容与上次相同则不重新上传。
    fn key_overlay(&mut self, keys: &KeyHints) -> Result<bool, String> {
        let (width, height) = self.canvas;
        // 与 compositor::draw_label 的尺寸一致：最多三行，每行高 7 × 倍数 + 12，行距 4，离边 8。
        let scale = (keys.style.size / 14).clamp(1, 4);
        let band = (8 + 3 * (7 * scale + 12 + 4) + 4).min(height);
        let top = matches!(keys.style.position, crate::recording::config::KeyPosition::TopLeft);
        let y = if top { 0 } else { height - band };
        let band = match self.band.take() {
            Some(existing) if existing.y == y && existing.black.dimensions() == (width, band) => existing,
            _ => KeyBand {
                y,
                black: BgraImage::new(width, band),
                white: BgraImage::new(width, band),
                uploaded: Vec::new(),
                scratch: Vec::new(),
            },
        };
        let mut band = band;
        for pixel in band.black.data.chunks_exact_mut(4) {
            pixel.copy_from_slice(&[0, 0, 0, 255]);
        }
        for pixel in band.white.data.chunks_exact_mut(4) {
            pixel.copy_from_slice(&[255, 255, 255, 255]);
        }
        keys.draw(&mut band.black);
        keys.draw(&mut band.white);
        band.scratch.clear();
        let mut visible = false;
        for (black, white) in band.black.data.chunks_exact(4).zip(band.white.data.chunks_exact(4)) {
            let alpha = 255 - white[0].saturating_sub(black[0]);
            visible |= alpha > 0;
            if alpha == 0 {
                band.scratch.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                band.scratch.extend_from_slice(&[black[0].min(alpha), black[1].min(alpha), black[2].min(alpha), alpha]);
            }
        }
        if visible && band.scratch != band.uploaded {
            self.compositor
                .set_overlay(&snap_gpu::Overlay { x: 0, y, width, height: band.black.height, premultiplied_bgra: &band.scratch })
                .map_err(|e| e.to_string())?;
            COPIES.gpu_upload(band.scratch.len());
            std::mem::swap(&mut band.uploaded, &mut band.scratch);
        }
        self.band = Some(band);
        Ok(visible)
    }
}

/// 留在显存里的画面交给合成器的方式。
fn shared_source(shared: &SharedFrame) -> snap_gpu::Source<'static> {
    #[cfg(windows)]
    {
        snap_gpu::Source::Shared { slot: shared.slot(), fence_value: shared.fence_value() }
    }
    #[cfg(target_os = "macos")]
    {
        snap_gpu::Source::IoSurface { surface: shared.iosurface() }
    }
    #[cfg(target_os = "linux")]
    {
        snap_gpu::Source::DmaBuf(shared.dmabuf())
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        match *shared {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::{
        config::KeyPosition,
        input_track::InputTrack,
        polish::{camera::View, compose::Composer, draw, Background, Params, PlanCursor},
    };
    use std::mem::MaybeUninit;

    /// 没有硬件适配器（无 GPU 的 CI）时跳过：Windows CI 的 WARP 在 DX12 下会访问冲突使整个测试进程崩溃。
    fn test_context() -> Option<Arc<Context>> {
        match Context::new(ContextOptions { allow_software: false, ..ContextOptions::default() }) {
            Ok(context) => Some(context),
            Err(error) => {
                eprintln!("跳过 GPU 测试：{error}");
                None
            }
        }
    }

    /// 共享设备在用时不释放，只重新计时；用完后可以释放，之后再取会重新创建。
    /// 其他测试可能同时用着共享设备，所以释放后只检查能否再次取得可用的设备。
    #[test]
    fn shared_device_is_kept_while_in_use_and_recreated_after_release() {
        let Ok(held) = context() else {
            eprintln!("跳过 GPU 测试：没有硬件适配器");
            return;
        };
        assert!(release_idle(Duration::ZERO), "导出还拿着设备时不能释放");
        assert!(Arc::ptr_eq(&held, &context().unwrap()), "未释放时复用同一设备");
        drop(held);
        release_idle(Duration::ZERO);
        let again = context().expect("释放后重新创建设备");
        assert!(!again.is_lost());
    }

    fn pattern(width: u32, height: u32) -> BgraImage {
        let mut image = BgraImage::new(width, height);
        for (i, pixel) in image.data.chunks_exact_mut(4).enumerate() {
            let (x, y) = ((i as u32 % width) as u8, (i as u32 / width) as u8);
            pixel.copy_from_slice(&[x.wrapping_mul(3), y.wrapping_mul(5), x ^ y, 255]);
        }
        image
    }

    /// 覆盖全部绘制项：渐变背景、阴影、圆角、两个视野（运动模糊）、聚光、线段、波纹、倾斜光标与按键提示。
    fn scene() -> (Composer, Vec<CursorShape>, Plan, BgraImage) {
        let params = Params { background: Background::Gradient(1), padding: 0.08, radius: 0.05, shadow: true, ..Params::default() };
        let composer = Composer::fit((320, 200), (300, 180), &params);
        let mut arrow = Vec::new();
        for i in 0..12 * 16 {
            let (x, y) = (i % 12, i / 12);
            let alpha = if x <= y { 255 } else if x == y + 1 { 128 } else { 0 };
            arrow.extend_from_slice(&[255, (x * 20) as u8, 30, alpha]);
        }
        let shapes = vec![CursorShape { width: 12, height: 16, hotspot: (1, 1), rgba: arrow }];
        let plan = Plan {
            views: vec![View { center: (150.0, 90.0), scale: 1.6 }, View { center: (158.0, 94.0), scale: 1.7 }],
            spotlight: Some(((160.0, 100.0), 40.0, 0.8)),
            marks: vec![
                PlanMark::Segment { from: (60.0, 60.0), to: (200.0, 120.0), width: 4.0, color: [0x40, 0xa0, 0xff], alpha: 0.7 },
                PlanMark::Ripple { center: (150.0, 80.0), progress: 0.3, size: 30.0, color: [0xff, 0x70, 0x50] },
            ],
            cursor: Some(PlanCursor { shape: 0, at: (170.0, 110.0), scale: 1.5, tilt: 10.0 }),
            keys: Some(KeyHints {
                keys: vec![(0, "CTRL+S".into())],
                pts: 2_000_000,
                style: InputTrack::key_style(24, 800, KeyPosition::BottomRight),
            }),
        };
        (composer, shapes, plan, pattern(300, 180))
    }

    #[test]
    fn gpu_composition_matches_the_cpu_reference() {
        let Some(context) = test_context() else { return };
        let (composer, shapes, plan, source) = scene();
        let cpu = draw(&composer, &shapes, &plan, &source);
        let mut frames = GpuFrames::new(context, &composer, (300, 180)).unwrap();
        let mut gpu = Vec::new();
        frames.render(&shapes, &plan, &source, Output::Bgra, &mut gpu).unwrap();
        assert_eq!(gpu.len(), cpu.data.len());
        let diffs: Vec<u8> =
            cpu.data.chunks_exact(4).zip(gpu.chunks_exact(4)).map(|(a, b)| (0..3).map(|c| a[c].abs_diff(b[c])).max().unwrap()).collect();
        let max = *diffs.iter().max().unwrap();
        let mean = diffs.iter().map(|d| f64::from(*d)).sum::<f64>() / diffs.len() as f64;
        let off = diffs.iter().filter(|d| **d > 3).count();
        println!("GPU vs CPU: max {max}, mean {mean:.3}, >3: {off}/{}", diffs.len());
        // 两边只差浮点与 8 位定点的舍入：平均差远小于 1 级，少数抗锯齿边缘差几级。
        assert!(mean < 0.5, "平均差 {mean}");
        assert!(off * 200 < diffs.len(), "差异超过 3 级的像素过多：{off}");
        assert!(max <= 16, "最大差 {max}");
        // 第二帧没有按键提示：叠加层不再绘制，结果仍与 CPU 一致。
        let plain = Plan { keys: None, ..plan };
        let cpu = draw(&composer, &shapes, &plain, &source);
        frames.render(&shapes, &plain, &source, Output::Bgra, &mut gpu).unwrap();
        let corner = |data: &[u8]| data[(190 * 320 + 300) * 4..][..3].to_vec();
        assert!(corner(&cpu.data).iter().zip(corner(&gpu)).all(|(a, b)| a.abs_diff(b) <= 3));
    }

    /// GPU 调色（GIF）：还原出的画面误差不比 CPU 的 NeuQuant 明显更大；第二帧沿用上一帧的调色板，结果不变差。
    #[test]
    fn gpu_palette_is_as_close_as_neuquant() {
        let Some(context) = test_context() else { return };
        let (composer, shapes, plan, source) = scene();
        let mut frames = GpuFrames::new(context, &composer, (300, 180)).unwrap();
        assert!(frames.supports_palette());
        let mut bgra = Vec::new();
        frames.render(&shapes, &plan, &source, Output::Bgra, &mut bgra).unwrap();
        let rgb: Vec<[u8; 3]> = bgra.chunks_exact(4).map(|p| [p[2], p[1], p[0]]).collect();
        let error = |palette: &[u8], indices: &[u8]| {
            let sum: f64 = rgb
                .iter()
                .zip(indices)
                .map(|(want, &i)| (0..3).map(|c| f64::from(want[c].abs_diff(palette[usize::from(i) * 3 + c])).powi(2)).sum::<f64>())
                .sum();
            sum / rgb.len() as f64
        };
        let mut rgba: Vec<u8> = rgb.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect();
        let reference = gif::Frame::from_rgba_speed(320, 200, &mut rgba, 10);
        let neuquant = error(reference.palette.as_deref().unwrap(), &reference.buffer);
        let mut out = Vec::new();
        for frame in 0..2 {
            frames.render(&shapes, &plan, &source, Output::Palette, &mut out).unwrap();
            assert_eq!(out.len(), 768 + 320 * 200);
            let (palette, indices) = out.split_at(768);
            let gpu = error(palette, indices);
            println!("第 {frame} 帧调色均方误差：GPU {gpu:.2}，NeuQuant {neuquant:.2}");
            assert!(gpu <= neuquant, "GPU 调色误差 {gpu:.2} 明显大于 NeuQuant {neuquant:.2}");
        }
    }

    #[test]
    fn gpu_nv12_is_bit_exact_with_the_cpu_conversion() {
        let Some(context) = test_context() else { return };
        let (composer, shapes, plan, source) = scene();
        let mut frames = GpuFrames::new(context, &composer, (300, 180)).unwrap();
        assert!(frames.supports_nv12());
        let mut bgra = Vec::new();
        frames.render(&shapes, &plan, &source, Output::Bgra, &mut bgra).unwrap();
        let mut nv12 = Vec::new();
        frames.render(&shapes, &plan, &source, Output::Nv12, &mut nv12).unwrap();
        let image = BgraImage { width: 320, height: 200, data: bgra };
        let mut expected = vec![0u8; 320 * 300];
        // 已初始化的 u8 可以安全视为 MaybeUninit<u8>。
        let target = unsafe { std::slice::from_raw_parts_mut(expected.as_mut_ptr().cast::<MaybeUninit<u8>>(), expected.len()) };
        crate::recording::encoder::pixels_for_tests::nv12_into(&image, target).unwrap();
        assert_eq!(nv12.len(), expected.len());
        let mismatched = nv12.iter().zip(&expected).filter(|(a, b)| a != b).count();
        assert_eq!(mismatched, 0, "NV12 与 CPU 转换不一致的字节数");
    }

    /// 零拷贝编码：合成器复制进编码纹理的 NV12 与回读的 NV12 逐字节一致（行距 256 对齐、UV 平面偏移都要对）。
    /// 帧数多于纹理张数，覆盖纹理、围栏与命令分配器的复用。
    #[cfg(windows)]
    #[test]
    fn surface_output_matches_the_nv12_readback() {
        let Some(context) = test_context() else { return };
        let Some(adapter) = adapter_luid(&context) else { return };
        let (composer, shapes, plan, source) = scene();
        let mut frames = GpuFrames::new(context, &composer, (300, 180)).unwrap();
        let pool = match crate::recording::surface::SurfacePool::new(adapter, (320, 200)) {
            Ok(pool) => pool,
            Err(error) => {
                eprintln!("跳过：{error}");
                return;
            }
        };
        frames.import_surfaces(&pool).unwrap();
        for i in 0..12u8 {
            let mut image = source.clone();
            for pixel in image.data.chunks_exact_mut(4) {
                pixel[1] = pixel[1].wrapping_add(i.wrapping_mul(20));
            }
            let mut expected = Vec::new();
            frames.render(&shapes, &plan, &image, Output::Nv12, &mut expected).unwrap();
            let surface = pool.acquire().unwrap();
            let output = surface.output();
            frames.submit(&shapes, &plan, &SourceFrame::Bgra(image), output).unwrap();
            frames.finish(&mut Vec::new()).unwrap();
            let actual = surface.read_nv12().unwrap();
            assert_eq!(actual.len(), expected.len());
            let mismatched = actual.iter().zip(&expected).filter(|(a, b)| a != b).count();
            assert_eq!(mismatched, 0, "第 {i} 帧编码纹理与回读 NV12 不一致的字节数");
        }
    }

    /// Linux 零拷贝编码：写进导出 DMA-BUF 的 NV12 与回读的 NV12 一致；帧数多于缓冲块数，
    /// 覆盖 GStreamer 释放内存后缓冲回到池里的路径。需要支持 DMA-BUF 的 Vulkan 驱动，否则跳过。
    #[cfg(target_os = "linux")]
    #[test]
    fn dmabuf_output_matches_the_nv12_readback() {
        let options = ContextOptions { allow_software: false, dmabuf: true, ..ContextOptions::default() };
        let Ok(context) = Context::new(options) else {
            eprintln!("跳过：没有硬件 GPU");
            return;
        };
        if !context.supports_dmabuf() {
            eprintln!("跳过：Vulkan 驱动不能导出 DMA-BUF");
            return;
        }
        let (composer, shapes, plan, source) = scene();
        let mut frames = GpuFrames::new(context, &composer, (300, 180)).unwrap();
        let pool = match frames.export_dmabufs((320, 200)) {
            Ok(pool) => pool,
            Err(error) => {
                eprintln!("跳过：{error}");
                return;
            }
        };
        for i in 0..(crate::recording::surface::SurfacePool::SLOTS as u8 + 4) {
            let mut image = source.clone();
            for pixel in image.data.chunks_exact_mut(4) {
                pixel[1] = pixel[1].wrapping_add(i.wrapping_mul(20));
            }
            let mut nv12 = Vec::new();
            frames.render(&shapes, &plan, &image, Output::Nv12, &mut nv12).unwrap();
            let expected = crate::recording::decoder::Nv12Frame::new(nv12, 320, 200, 320, 200).unwrap().to_bgra().unwrap();
            let surface = pool.acquire().unwrap();
            let output = surface.output();
            frames.submit(&shapes, &plan, &SourceFrame::Bgra(image), output).unwrap();
            frames.finish(&mut Vec::new()).unwrap();
            let actual = surface.read_bgra().unwrap();
            assert!(actual.data == expected.data, "第 {i} 帧 DMA-BUF 与回读 NV12 不一致");
        }
    }

    /// macOS 零拷贝编码：复制进 IOSurface 像素缓冲的画面与回读的 BGRA 一致；帧数多于在途上限，覆盖缓冲复用。
    #[cfg(target_os = "macos")]
    #[test]
    fn iosurface_output_matches_the_bgra_readback() {
        let Some(context) = test_context() else { return };
        let (composer, shapes, plan, source) = scene();
        let mut frames = GpuFrames::new(context, &composer, (300, 180)).unwrap();
        if !frames.supports_iosurface() {
            eprintln!("跳过：显卡不是统一内存");
            return;
        }
        let pool = crate::recording::surface::SurfacePool::new((320, 200)).unwrap();
        for i in 0..6u8 {
            let mut image = source.clone();
            for pixel in image.data.chunks_exact_mut(4) {
                pixel[1] = pixel[1].wrapping_add(i.wrapping_mul(20));
            }
            let mut expected = Vec::new();
            frames.render(&shapes, &plan, &image, Output::Bgra, &mut expected).unwrap();
            let surface = pool.acquire().unwrap();
            frames.submit(&shapes, &plan, &SourceFrame::Bgra(image), surface.output()).unwrap();
            frames.finish(&mut Vec::new()).unwrap();
            let actual = surface.read_bgra().unwrap();
            assert!(actual.data == expected, "第 {i} 帧 IOSurface 与回读不一致");
        }
    }

    #[test]
    fn frames_in_flight_come_back_in_order_and_match_one_at_a_time() {
        let Some(context) = test_context() else { return };
        let (composer, shapes, plan, source) = scene();
        let mut frames = GpuFrames::new(context, &composer, (300, 180)).unwrap();
        // 每帧的画面、视野与按键提示都不同：在途帧共用的纹理与参数缓冲被下一帧改写时，已提交的帧不受影响。
        let inputs: Vec<(Plan, BgraImage)> = (0..snap_gpu::FRAMES_IN_FLIGHT)
            .map(|i| {
                let mut image = source.clone();
                for pixel in image.data.chunks_exact_mut(4) {
                    pixel[0] = pixel[0].wrapping_add(80 * i as u8);
                }
                let shift = 12.0 * i as f64;
                let plan = Plan {
                    views: vec![View { center: (140.0 + shift, 90.0), scale: 1.2 + 0.2 * i as f64 }],
                    keys: (i % 2 == 0).then(|| plan.keys.clone()).flatten(),
                    ..plan.clone()
                };
                (plan, image)
            })
            .collect();
        let expected: Vec<Vec<u8>> = inputs
            .iter()
            .map(|(plan, image)| {
                let mut out = Vec::new();
                frames.render(&shapes, plan, image, Output::Nv12, &mut out).unwrap();
                out
            })
            .collect();
        for (plan, image) in &inputs {
            frames.submit(&shapes, plan, &SourceFrame::Bgra(image.clone()), Output::Nv12).unwrap();
        }
        assert_eq!(frames.in_flight(), snap_gpu::FRAMES_IN_FLIGHT);
        let extra = SourceFrame::Bgra(inputs[0].1.clone());
        assert!(frames.submit(&shapes, &inputs[0].0, &extra, Output::Nv12).is_err(), "在途帧已满时应拒绝提交");
        for want in &expected {
            let mut out = Vec::new();
            frames.finish(&mut out).unwrap();
            assert!(out == *want, "在途帧与逐帧合成的结果不一致");
        }
        assert_eq!(frames.in_flight(), 0);
        assert!(frames.finish(&mut Vec::new()).is_err(), "没有在途帧时应返回错误");
    }

    #[test]
    fn nv12_source_converts_on_the_gpu_exactly_like_the_cpu_decoder() {
        let Some(context) = test_context() else { return };
        let (composer, shapes, plan, source) = scene();
        let (w, h) = (source.width as usize, source.height as usize);
        let mut tight = vec![0u8; w * h * 3 / 2];
        // 已初始化的 u8 可以安全视为 MaybeUninit<u8>。
        let target = unsafe { std::slice::from_raw_parts_mut(tight.as_mut_ptr().cast::<MaybeUninit<u8>>(), tight.len()) };
        crate::recording::encoder::pixels_for_tests::nv12_into(&source, target).unwrap();
        // 模拟解码器的行宽对齐与补高：行宽 +20、多 8 行，补齐部分填杂值，不得出现在画面里。
        let (stride, rows) = (w + 20, h + 8);
        let mut data = vec![0x5au8; stride * (rows + rows / 2)];
        for y in 0..h {
            data[y * stride..y * stride + w].copy_from_slice(&tight[y * w..(y + 1) * w]);
        }
        for y in 0..h / 2 {
            let from = w * h + y * w;
            data[stride * rows + y * stride..][..w].copy_from_slice(&tight[from..from + w]);
        }
        let nv12 = crate::recording::decoder::Nv12Frame::new(data, stride, rows, source.width, source.height).unwrap();
        let converted = nv12.to_bgra().unwrap();
        let mut frames = GpuFrames::new(context, &composer, (300, 180)).unwrap();
        let mut from_bgra = Vec::new();
        frames.submit(&shapes, &plan, &SourceFrame::Bgra(converted), Output::Bgra).unwrap();
        frames.finish(&mut from_bgra).unwrap();
        let mut from_nv12 = Vec::new();
        frames.submit(&shapes, &plan, &SourceFrame::Nv12(nv12), Output::Bgra).unwrap();
        frames.finish(&mut from_nv12).unwrap();
        assert_eq!(from_bgra.len(), from_nv12.len());
        let mismatched = from_bgra.iter().zip(&from_nv12).filter(|(a, b)| a != b).count();
        assert_eq!(mismatched, 0, "GPU 上的 NV12 转换与 CPU 解码转换不一致的字节数");
    }

    #[test]
    fn mismatched_input_is_an_error_not_a_panic() {
        let Some(context) = test_context() else { return };
        let (composer, shapes, plan, _) = scene();
        let mut frames = GpuFrames::new(context, &composer, (300, 180)).unwrap();
        let mut out = Vec::new();
        assert!(frames.render(&shapes, &plan, &pattern(10, 10), Output::Bgra, &mut out).is_err());
        // 出错后仍可继续使用（导出会改用 CPU，这里只确认不会留下坏状态）。
        assert!(frames.render(&shapes, &plan, &pattern(300, 180), Output::Bgra, &mut out).is_ok());
    }
}
