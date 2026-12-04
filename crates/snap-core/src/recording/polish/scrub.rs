//! 拖动时间条时的连续取帧：后台线程持有解码器（Windows 上解码器绑定创建它的线程），
//! 每次只画最新请求的时刻：拖动中积压的旧位置直接丢弃，正在解码的位置一旦有新请求也立刻放弃，
//! 画面紧跟播放头（定位与解码策略见 [`Scrubber`]）。
//! 丢弃 [`Scrub`] 即停止：请求通道关闭后线程画完手头这一帧就退出（不在界面线程上等它）。
use super::{playback::Poll, Params, Scrubber};
use crate::recording::frame::BgraImage;
use std::{
    path::Path,
    sync::{
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
        Mutex,
    },
    time::Duration,
};

type Frame = Result<(f64, BgraImage), String>;

/// 可在线程间共享：界面线程发请求，后台任务等画面。
pub struct Scrub {
    requests: Mutex<Sender<(f64, Params)>>,
    frames: Mutex<Receiver<Frame>>,
}

impl Scrub {
    pub fn start(video: &Path) -> Self {
        let (requests, inbox) = mpsc::channel::<(f64, Params)>();
        let (sender, frames) = mpsc::channel::<Frame>();
        let video = video.to_path_buf();
        let _ = std::thread::Builder::new()
            .name("polish-scrub".into())
            .spawn(move || {
                let mut scrubber = match Scrubber::open(&video) {
                    Ok(scrubber) => scrubber,
                    Err(error) => {
                        let _ = sender.send(Err(error));
                        return;
                    }
                };
                let mut pending = None;
                loop {
                    let mut request = match pending.take() {
                        Some(request) => request,
                        None => match inbox.recv() {
                            Ok(request) => request,
                            Err(_) => return,
                        },
                    };
                    // 只画最新的位置。
                    while let Ok(newer) = inbox.try_recv() {
                        request = newer;
                    }
                    let (t_ms, params) = request;
                    let result = scrubber.frame(
                        &params,
                        t_ms,
                        |at, image| {
                            let _ = sender.send(Ok((at, image)));
                        },
                        // 拖到了新位置：放弃这一帧，从已解码到的地方接着处理新请求。
                        || match inbox.try_recv() {
                            Ok(newer) => {
                                pending = Some(newer);
                                true
                            }
                            Err(_) => false,
                        },
                    );
                    let frame = match result {
                        Ok(Some(frame)) => Ok(frame),
                        Ok(None) => continue,
                        Err(error) => Err(error),
                    };
                    if sender.send(frame).is_err() {
                        return;
                    }
                }
            });
        Self { requests: Mutex::new(requests), frames: Mutex::new(frames) }
    }

    /// 请求 `t_ms` 时刻的画面（替换尚未开始绘制的旧请求）。
    pub fn request(&self, t_ms: f64, params: &Params) {
        if let Ok(requests) = self.requests.lock() {
            let _ = requests.send((t_ms, params.clone()));
        }
    }

    /// 等待下一张画面（最多 `timeout`）。
    pub fn next(&self, timeout: Duration) -> Poll {
        let Ok(frames) = self.frames.lock() else { return Poll::Finished };
        match frames.recv_timeout(timeout) {
            Ok(Ok((at, image))) => Poll::Frame(at, image),
            Ok(Err(error)) => Poll::Failed(error),
            Err(RecvTimeoutError::Timeout) => Poll::Waiting,
            Err(RecvTimeoutError::Disconnected) => Poll::Finished,
        }
    }
}
