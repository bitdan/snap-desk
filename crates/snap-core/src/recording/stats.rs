//! 录屏诊断计数与滚动 FPS；仅保存有界时间戳，不保留图像或输入事件。
use serde::Serialize;
use std::{
    collections::VecDeque,
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
};

/// 采集线程与编码线程共享的队列水位。采集侧据此暂停取样/合成，编码侧取帧后立即降低水位。
/// 计数器无锁，避免每次查水位都争用录屏状态锁；只用于节流，不承担帧数据同步。
#[derive(Default)]
pub struct QueueGauge {
    depth: AtomicUsize,
    peak: AtomicUsize,
}

impl QueueGauge {
    pub fn is_full(&self, capacity: usize) -> bool {
        self.depth.load(Ordering::Acquire) >= capacity
    }

    /// 成功进入编码队列后调用；峰值只增不减，供结束日志判断是否出现过积压。
    pub fn submitted(&self) {
        let depth = self.depth.fetch_add(1, Ordering::AcqRel) + 1;
        self.peak.fetch_max(depth, Ordering::AcqRel);
    }

    /// 编码线程取走一帧后立即调用，表示队列槽位已释放，而不是编码完成。
    /// 使用饱和递减：异常路径多调一次也不能把水位回绕成极大值而永久判定为满。
    pub fn consumed(&self) {
        // 用 CAS 循环而不是直接 fetch_sub：异常路径多调一次也不会回绕成极大值。
        let mut depth = self.depth.load(Ordering::Acquire);
        loop {
            let next = depth.saturating_sub(1);
            match self
                .depth
                .compare_exchange_weak(depth, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => break,
                Err(current) => depth = current,
            }
        }
    }

    pub fn depth(&self) -> usize {
        self.depth.load(Ordering::Acquire)
    }

    pub fn peak(&self) -> usize {
        self.peak.load(Ordering::Acquire)
    }
}

/// 累计统计不含准备阶段；采集次数包含空取样，节流次数不是编码丢帧。
#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingStats {
    pub capture_polls: usize,
    pub captured_frames: usize,
    /// next_frame 的总耗时，含 GPU 回读和 CPU 拷贝，不含帧事件等待。
    pub capture_millis: f64,
    /// 从映射的屏幕纹理复制到独占 BGRA 图像的累计字节数，不含 GPU 内部复制。
    pub capture_copy_bytes: u64,
    /// 特效重绘复制干净底图的累计字节数，与采集和编码帧数相互独立。
    pub composition_copy_bytes: u64,
    /// BGRA 转换后直接写入 MF 缓冲的 NV12 输出量，不是额外的 memcpy。
    pub nv12_output_bytes: u64,
    /// 有画面或动画需要提交，但被目标帧率拒绝的次数。
    pub throttled_samples: usize,
    pub composed_frames: usize,
    pub composition_millis: f64,
    pub queued_frames: usize,
    pub queue_dropped_frames: usize,
    /// 当前排队帧数与本次录制出现过的峰值；查询时由 QueueGauge 刷新。
    pub queue_depth: usize,
    pub queue_peak: usize,
    /// 队列已满时主动跳过取样/合成的次数；此时尚未生成帧，不计入丢帧。
    pub queue_backpressure_skips: usize,
    /// 编码线程拒绝的旧代次排队帧；与队列满丢弃共同组成旧 droppedFrames。
    pub stale_queued_frames: usize,
    /// 采集后因暂停/停止/过期时间戳未进入处理的源帧。
    pub rejected_capture_frames: usize,
    /// 已完成合成，但提交前遇到暂停/停止的输出帧。
    pub rejected_composed_frames: usize,
    pub recent_fps: f64,
    /// BGRA → NV12（或 BGRx 补边）转换的累计耗时，包含在编码耗时之内；与编码耗时相减即编码器本身的时间。
    pub conversion_millis: f64,
    /// 本次录制期间 GPU → CPU 回读（如 D3D11 暂存纹理 Map）的次数与字节数；结束时由 [`COPIES`] 差值得出。
    pub gpu_readbacks: u64,
    pub gpu_readback_bytes: u64,
    /// 本次录制期间整帧 CPU 复制 / 转换的次数与字节数（去行对齐、合成底图、NV12 转换等）。
    pub cpu_frame_copies: u64,
    pub cpu_frame_copy_bytes: u64,
    /// 结束时进程内存峰值（字节，Windows 为峰值工作集，macOS / Linux 为最大常驻集）；无法读取时为 0。
    pub peak_memory_bytes: u64,
}

/// 进程级的帧数据搬运计数（无锁原子量）：每处 CPU↔GPU 传输与整帧 CPU 复制各记一次。
///
/// 采集后端、解码器、编码器与 GPU 合成分散在不同线程和模块，逐个传递统计对象会侵入所有平台实现；
/// 这里用全局计数，录制或导出开始时取快照，结束时用 [`CopySnapshot::since`] 得出本次的增量。
/// 录制与导出同时进行时两者的增量会互相包含，只用于诊断与性能对比。
pub struct CopyCounters {
    gpu_readbacks: AtomicU64,
    gpu_readback_bytes: AtomicU64,
    gpu_uploads: AtomicU64,
    gpu_upload_bytes: AtomicU64,
    cpu_copies: AtomicU64,
    cpu_copy_bytes: AtomicU64,
}

pub static COPIES: CopyCounters = CopyCounters {
    gpu_readbacks: AtomicU64::new(0),
    gpu_readback_bytes: AtomicU64::new(0),
    gpu_uploads: AtomicU64::new(0),
    gpu_upload_bytes: AtomicU64::new(0),
    cpu_copies: AtomicU64::new(0),
    cpu_copy_bytes: AtomicU64::new(0),
};

impl CopyCounters {
    /// GPU → CPU：映射暂存纹理 / 回读缓冲后复制出整帧。
    pub fn gpu_readback(&self, bytes: usize) {
        self.gpu_readbacks.fetch_add(1, Ordering::Relaxed);
        self.gpu_readback_bytes.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    /// CPU → GPU：整帧上传到纹理。
    pub fn gpu_upload(&self, bytes: usize) {
        self.gpu_uploads.fetch_add(1, Ordering::Relaxed);
        self.gpu_upload_bytes.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    /// CPU 内整帧复制或颜色转换（写出 `bytes` 字节）。
    pub fn cpu_copy(&self, bytes: usize) {
        self.cpu_copies.fetch_add(1, Ordering::Relaxed);
        self.cpu_copy_bytes.fetch_add(bytes as u64, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> CopySnapshot {
        CopySnapshot {
            gpu_readbacks: self.gpu_readbacks.load(Ordering::Relaxed),
            gpu_readback_bytes: self.gpu_readback_bytes.load(Ordering::Relaxed),
            gpu_uploads: self.gpu_uploads.load(Ordering::Relaxed),
            gpu_upload_bytes: self.gpu_upload_bytes.load(Ordering::Relaxed),
            cpu_copies: self.cpu_copies.load(Ordering::Relaxed),
            cpu_copy_bytes: self.cpu_copy_bytes.load(Ordering::Relaxed),
        }
    }
}

/// [`COPIES`] 某一时刻的读数。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CopySnapshot {
    pub gpu_readbacks: u64,
    pub gpu_readback_bytes: u64,
    pub gpu_uploads: u64,
    pub gpu_upload_bytes: u64,
    pub cpu_copies: u64,
    pub cpu_copy_bytes: u64,
}

impl CopySnapshot {
    /// 从 `earlier` 到此刻的增量。
    pub fn since(&self, earlier: &CopySnapshot) -> CopySnapshot {
        CopySnapshot {
            gpu_readbacks: self.gpu_readbacks.saturating_sub(earlier.gpu_readbacks),
            gpu_readback_bytes: self.gpu_readback_bytes.saturating_sub(earlier.gpu_readback_bytes),
            gpu_uploads: self.gpu_uploads.saturating_sub(earlier.gpu_uploads),
            gpu_upload_bytes: self.gpu_upload_bytes.saturating_sub(earlier.gpu_upload_bytes),
            cpu_copies: self.cpu_copies.saturating_sub(earlier.cpu_copies),
            cpu_copy_bytes: self.cpu_copy_bytes.saturating_sub(earlier.cpu_copy_bytes),
        }
    }

    /// 平均每帧的次数（帧数为 0 时为 0），日志里按帧对比不同分辨率与合成方式。
    pub fn per_frame(count: u64, frames: u64) -> f64 {
        if frames == 0 {
            0.0
        } else {
            count as f64 / frames as f64
        }
    }
}

/// 进程启动以来的内存峰值（字节）：Windows 为峰值工作集，macOS / Linux 为最大常驻集；无法读取时为 None。
pub fn peak_memory_bytes() -> Option<u64> {
    #[cfg(windows)]
    {
        use windows::Win32::System::{
            ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Threading::GetCurrentProcess,
        };
        let mut counters = PROCESS_MEMORY_COUNTERS {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };
        // 当前进程伪句柄无需关闭；结构体由调用方分配并写明大小。
        unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) }.ok()?;
        Some(counters.PeakWorkingSetSize as u64)
    }
    #[cfg(unix)]
    {
        let mut usage = unsafe { std::mem::zeroed::<libc::rusage>() };
        // SAFETY: rusage 由本函数持有，getrusage 只写入该结构体。
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) } != 0 {
            return None;
        }
        let max = u64::try_from(usage.ru_maxrss).ok()?;
        // ru_maxrss 在 macOS 上以字节为单位，Linux 上以 KiB 为单位。
        Some(if cfg!(target_os = "macos") { max } else { max * 1024 })
    }
    #[cfg(not(any(windows, unix)))]
    {
        None
    }
}

/// 近两秒成功编码提交帧的媒体时间戳；暂停后恢复清空窗口，累计计数不清空。
/// 当前最高 60 FPS，窗口通常最多 121 帧；额外硬上限避免未来扩展导致无界增长。
#[derive(Default)]
pub struct FpsWindow {
    start: i64,
    samples: VecDeque<i64>,
}
impl FpsWindow {
    pub fn reset(&mut self, media_time: i64) {
        self.start = media_time;
        self.samples.clear();
    }

    pub fn submitted(&mut self, pts: i64) {
        self.samples.retain(|time| *time > pts - 20_000_000);
        if self.samples.len() == 256 {
            self.samples.pop_front();
        }
        self.samples.push_back(pts);
    }

    /// 查询时也裁除静态画面留下的旧样本；启动前 100ms 使用最小分母避免瞬间尖峰。
    pub fn fps(&self, now: i64) -> f64 {
        let span = (now - self.start).clamp(1_000_000, 20_000_000);
        let count = self
            .samples
            .iter()
            .filter(|time| **time > now - 20_000_000 && **time <= now)
            .count();
        count as f64 * 10_000_000.0 / span as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_expires_without_new_frames_and_resets_on_resume() {
        let mut window = FpsWindow::default();
        assert_eq!(window.fps(0), 0.0);
        for i in 1..=60 {
            window.submitted(i * 10_000_000 / 30);
        }
        assert_eq!(window.fps(20_000_000), 30.0);
        assert_eq!(window.fps(30_000_000), 15.0);
        assert_eq!(window.fps(40_000_000), 0.0);
        window.reset(40_000_000);
        assert_eq!(window.fps(40_000_000), 0.0);
        window.submitted(40_000_000);
        assert_eq!(window.fps(40_000_000), 10.0);
        assert_eq!(window.fps(50_000_000), 1.0);
    }

    #[test]
    fn queue_gauge_tracks_capacity_and_peak_without_going_negative() {
        let queue = QueueGauge::default();
        assert!(!queue.is_full(2));
        queue.submitted();
        assert!(!queue.is_full(2));
        queue.submitted();
        assert!(queue.is_full(2));
        assert_eq!(queue.peak(), 2);
        queue.consumed();
        assert!(!queue.is_full(2));
        queue.consumed();
        assert_eq!(queue.depth(), 0);
        queue.consumed();
        assert_eq!(queue.depth(), 0);
        assert_eq!(queue.peak(), 2);
    }

    #[test]
    fn copy_snapshots_report_increments_and_peak_memory_is_readable() {
        let before = COPIES.snapshot();
        COPIES.gpu_readback(100);
        COPIES.cpu_copy(40);
        COPIES.gpu_upload(8);
        let delta = COPIES.snapshot().since(&before);
        // 其他测试可能并行计数，只检查至少包含本测试的增量。
        assert!(delta.gpu_readbacks >= 1 && delta.gpu_readback_bytes >= 100);
        assert!(delta.cpu_copies >= 1 && delta.cpu_copy_bytes >= 40);
        assert!(delta.gpu_uploads >= 1 && delta.gpu_upload_bytes >= 8);
        assert_eq!(before.since(&COPIES.snapshot()), CopySnapshot::default(), "倒减不回绕");
        assert_eq!(CopySnapshot::per_frame(3, 0), 0.0);
        assert_eq!(CopySnapshot::per_frame(3, 2), 1.5);
        assert!(peak_memory_bytes().is_some_and(|bytes| bytes > 0));
    }

    #[test]
    fn samples_remain_bounded_even_with_identical_timestamps() {
        let mut window = FpsWindow::default();
        for _ in 0..1000 {
            window.submitted(0);
        }
        assert_eq!(window.samples.len(), 256);
        window.submitted(20_000_000);
        assert_eq!(window.samples.len(), 1);
    }
}
