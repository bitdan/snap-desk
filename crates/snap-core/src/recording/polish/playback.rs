//! 美化窗口的实时播放：后台线程从指定时刻连续解码并按导出同样的绘制生成画面，按真实时间节奏送出。
//!
//! 播放画面限制宽度与帧率（默认 960 px、30 帧）以保持流畅；绘制跟不上时跳过这一帧的绘制，
//! 但镜头与光标状态照常推进，画面不会变成慢动作。只有画面，不播放声音。
//! 丢弃 [`Playback`] 即停止：设置停止标志并等待线程退出。
use super::{read_track, Params, Renderer};
use crate::recording::{
    decoder::{Decoder, Packet},
    frame::BgraImage,
};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
        Arc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// 播放画面的最大宽度与帧率。
pub const MAX_WIDTH: u32 = 960;
pub const FPS: u32 = 30;

/// 播放中的一帧：原片时间（毫秒）与画面；`Err` 为读取失败，之后不再有画面。
pub type Frame = Result<(f64, BgraImage), String>;

/// [`Playback::next`] 的结果。
pub enum Poll {
    /// 原片时间（毫秒）与画面。
    Frame(f64, BgraImage),
    /// 读取失败，之后不再有画面。
    Failed(String),
    /// 这段时间内还没有新画面，播放仍在进行。
    Waiting,
    /// 播放到结尾或已停止。
    Finished,
}

pub struct Playback {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    frames: Receiver<Frame>,
}

impl Playback {
    /// 从 `from_ms` 开始播放到 `until_ms`（不含，通常为裁剪结尾或时长）。
    pub fn start(video: &Path, params: &Params, from_ms: f64, until_ms: f64) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, frames) = mpsc::sync_channel(2);
        let (video, params, flag) = (video.to_path_buf(), params.clone(), stop.clone());
        let worker = std::thread::Builder::new()
            .name("polish-playback".into())
            .spawn(move || {
                if let Err(error) = run(&video, &params, from_ms, until_ms, &flag, &sender) {
                    let _ = sender.try_send(Err(error));
                }
            })
            .ok();
        Self { stop, worker, frames }
    }

    /// 等待下一帧（最多 `timeout`）。
    pub fn next(&self, timeout: Duration) -> Poll {
        match self.frames.recv_timeout(timeout) {
            Ok(Ok((at, image))) => Poll::Frame(at, image),
            Ok(Err(error)) => Poll::Failed(error),
            Err(mpsc::RecvTimeoutError::Timeout) => Poll::Waiting,
            Err(mpsc::RecvTimeoutError::Disconnected) => Poll::Finished,
        }
    }

    /// 播放线程是否仍在运行。
    pub fn running(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| !w.is_finished())
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// 发送一帧；队列满时稍等重试，停止后放弃。返回 false 表示应当结束。
fn send(sender: &SyncSender<Frame>, frame: Frame, stop: &AtomicBool) -> bool {
    let mut frame = frame;
    loop {
        if stop.load(Ordering::Acquire) {
            return false;
        }
        match sender.try_send(frame) {
            Ok(()) => return true,
            Err(TrySendError::Disconnected(_)) => return false,
            Err(TrySendError::Full(back)) => {
                frame = back;
                std::thread::sleep(Duration::from_millis(4));
            }
        }
    }
}

fn run(video: &PathBuf, params: &Params, from_ms: f64, until_ms: f64, stop: &AtomicBool, sender: &SyncSender<Frame>) -> Result<(), String> {
    let track = read_track(video)?;
    let mut decoder = Decoder::open(video, (track.width, track.height))?;
    let mut renderer = Renderer::with_max_width(&track, params, MAX_WIDTH);
    let step = 1000.0 / f64::from(decoder.fps().unwrap_or(60));
    // 与预览一致：按帧间隔把镜头与光标追到起点。
    let mut t = 0.0;
    while t + step < from_ms {
        renderer.skip_to(t);
        t += step;
    }
    decoder.seek((from_ms.max(0.0) * 10_000.0) as i64)?;
    let started = Instant::now();
    let frame_ms = 1000.0 / f64::from(FPS);
    let mut last_slot: Option<i64> = None;
    let mut last_sent = Instant::now();
    while let Some(packet) = decoder.next()? {
        if stop.load(Ordering::Acquire) {
            return Ok(());
        }
        let Packet::Video { pts, image } = packet else { continue };
        let at = pts as f64 / 10_000.0;
        if at + step / 2.0 < from_ms {
            renderer.skip_to(at);
            continue;
        }
        if at >= until_ms {
            return Ok(());
        }
        // 限制帧率：同一时段只画一帧。
        let slot = (at / frame_ms) as i64;
        if last_slot.is_some_and(|last| slot <= last) {
            renderer.skip_to(at);
            continue;
        }
        last_slot = Some(slot);
        let due = Duration::from_secs_f64(((at - from_ms) / 1000.0).max(0.0));
        let now = started.elapsed();
        // 落后超过两帧就跳过绘制（但至少每 200 ms 送一帧，避免一直不更新）。
        if now > due + Duration::from_secs_f64(2.0 * frame_ms / 1000.0) && last_sent.elapsed() < Duration::from_millis(200) {
            renderer.skip_to(at);
            continue;
        }
        if due > now {
            std::thread::sleep(due - now);
        }
        let frame = renderer.render(at, &image);
        if !send(sender, Ok((at, frame)), stop) {
            return Ok(());
        }
        last_sent = Instant::now();
    }
    Ok(())
}
