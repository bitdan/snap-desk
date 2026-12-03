//! 美化窗口的实时播放：后台线程从指定时刻连续解码并按导出同样的绘制生成画面，按真实时间节奏送出。
//!
//! 播放画面限制宽度与帧率（默认 960 px、30 帧）以保持流畅：不需要的原片帧让解码器直接丢弃、不做颜色转换
//! （120 帧录屏只转换四分之一）；每帧先画好再等到点送出，帧间隔均匀。跟不上时跳过绘制并瞄准当前时刻，
//! 镜头与光标状态照常推进，画面不会变成慢动作。只有画面，不播放声音。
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
    let frame_ms = 1000.0 / f64::from(FPS);
    let to_pts = |ms: f64| (ms * 10_000.0) as i64;
    // 下一帧要显示的原片时刻；更早的画面让解码器直接丢弃（不转换），高帧率录屏也跟得上。
    let mut wanted = from_ms;
    decoder.skip_video_before(to_pts(wanted - step / 2.0));
    // 时钟从第一帧送出时开始：定位后从关键帧解码到起点要花时间，不能算作落后。
    let mut origin: Option<(Instant, f64)> = None;
    let mut last_sent = Instant::now();
    while let Some(packet) = decoder.next()? {
        if stop.load(Ordering::Acquire) {
            return Ok(());
        }
        let Packet::Video { pts, image } = packet else { continue };
        let at = pts as f64 / 10_000.0;
        if at >= until_ms {
            return Ok(());
        }
        // 光标平滑按时间推进，按原片帧间隔补上跳过的时刻，与导出的运动一致（只算状态，很便宜）。
        while t + step < at {
            t += step;
            renderer.skip_to(t);
        }
        t = at;
        let (zero, zero_at) = *origin.get_or_insert((Instant::now(), at));
        let now = zero_at + zero.elapsed().as_secs_f64() * 1000.0;
        // 落后超过两帧：这帧不画，直接瞄准当前时刻，画面不会变成慢动作（但至少每 200 ms 送一帧）。
        if at + 2.0 * frame_ms < now && last_sent.elapsed() < Duration::from_millis(200) {
            renderer.skip_to(at);
            wanted = now + frame_ms;
            decoder.skip_video_before(to_pts(wanted - step / 2.0));
            continue;
        }
        // 先画好再等到点送出：绘制耗时每帧不同，等到点后再画会让帧间隔忽长忽短。
        let frame = renderer.render(at, &image);
        let due = Duration::from_secs_f64(((at - zero_at) / 1000.0).max(0.0));
        let elapsed = zero.elapsed();
        if due > elapsed {
            std::thread::sleep(due - elapsed);
        }
        if !send(sender, Ok((at, frame)), stop) {
            return Ok(());
        }
        last_sent = Instant::now();
        wanted = wanted.max(at) + frame_ms;
        decoder.skip_video_before(to_pts(wanted - step / 2.0));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 手动验证播放节奏（Release 下运行）：`SNAP_DESK_POLISH_VIDEO=<录屏> cargo test --release -p snap-core playback_file -- --ignored --nocapture`。
    /// 打印送出帧数、相邻帧间隔与相对真实时间的偏差，间隔越均匀、偏差越小越流畅。
    #[test]
    #[ignore]
    fn playback_file_from_env() {
        let video = PathBuf::from(std::env::var("SNAP_DESK_POLISH_VIDEO").expect("设置 SNAP_DESK_POLISH_VIDEO"));
        let params = Params::load(&video);
        let duration = super::super::summary(&video, &params).unwrap().duration_ms;
        let playback = Playback::start(&video, &params, 0.0, duration);
        let started = Instant::now();
        let mut arrivals: Vec<(f64, f64)> = Vec::new();
        loop {
            match playback.next(Duration::from_secs(2)) {
                Poll::Frame(at, _) => arrivals.push((started.elapsed().as_secs_f64() * 1000.0, at)),
                Poll::Waiting => continue,
                Poll::Failed(error) => panic!("{error}"),
                Poll::Finished => break,
            }
        }
        let gaps: Vec<f64> = arrivals.windows(2).map(|w| w[1].0 - w[0].0).collect();
        let media_gaps: Vec<f64> = arrivals.windows(2).map(|w| w[1].1 - w[0].1).collect();
        let lags: Vec<f64> = arrivals.iter().map(|(wall, at)| wall - at).collect();
        let stats = |v: &[f64]| {
            let mean = v.iter().sum::<f64>() / v.len().max(1) as f64;
            let sd = (v.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / v.len().max(1) as f64).sqrt();
            let max = v.iter().cloned().fold(f64::MIN, f64::max);
            format!("mean {mean:.1} sd {sd:.1} max {max:.1}")
        };
        println!("frames {} over {:.0} ms (expected ~{:.0})", arrivals.len(), duration, duration / 1000.0 * f64::from(FPS));
        println!("wall gaps  {}", stats(&gaps));
        println!("media gaps {}", stats(&media_gaps));
        println!("lag        {}", stats(&lags));
        for w in arrivals.windows(2).filter(|w| w[1].0 - w[0].0 > 60.0) {
            println!("stall {:.0} ms before media {:.0} ms", w[1].0 - w[0].0, w[1].1);
        }
    }
}
