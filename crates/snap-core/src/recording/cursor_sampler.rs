//! 美化录制的光标采样线程：只在录制期间运行，约每 8 ms 读一次光标位置、按键与形状。
//!
//! 时间取录制时钟（与 WGC 同源的 QPC），停止后由流水线按暂停区间投影到媒体时间（见 [`super::cursor_track`]）。
//! 位置与状态都没变时只按心跳间隔记录，静止时几乎不产生数据；光标形状按句柄缓存，图像相同的句柄共用一张。
use super::cursor_track::{CursorShape, RawSample};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
};

/// 采样结果：原始样本与去重后的光标图像。
#[derive(Default)]
pub struct Collected {
    pub samples: Vec<RawSample>,
    pub shapes: Vec<CursorShape>,
}

/// Drop 即停止并等待线程退出；正常收尾用 [`Sampler::finish`] 取回数据。
pub struct Sampler {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<Collected>>,
}

impl Sampler {
    pub fn start() -> Result<Self, String> {
        if !supported() {
            return Err("当前平台暂不支持美化录制。".into());
        }
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let worker = std::thread::Builder::new()
            .name("recording-cursor".into())
            .spawn(move || platform::run(&flag))
            .map_err(|e| e.to_string())?;
        Ok(Self { stop, worker: Some(worker) })
    }

    pub fn finish(mut self) -> Collected {
        self.stop.store(true, Ordering::Release);
        self.worker
            .take()
            .and_then(|worker| worker.join().ok())
            .unwrap_or_default()
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// 本平台能否美化录制（采集光标轨道）。
pub fn supported() -> bool {
    cfg!(windows)
}

/// 采样间隔与上限：8 ms 约 120 Hz；样本上限约合连续移动 9 小时，防止异常时无限增长。
const INTERVAL: std::time::Duration = std::time::Duration::from_millis(8);
const MAX_SAMPLES: usize = 4_000_000;

/// 只在状态变化或超过心跳间隔时记录。
struct Recorder {
    collected: Collected,
    last: Option<RawSample>,
}

impl Recorder {
    fn push(&mut self, sample: RawSample) {
        if self.collected.samples.len() >= MAX_SAMPLES {
            return;
        }
        let heartbeat = i64::from(super::cursor_track::HEARTBEAT_MS) * 10_000;
        let unchanged = self.last.is_some_and(|last| {
            (last.x, last.y, last.buttons, last.shape) == (sample.x, sample.y, sample.buttons, sample.shape)
                && sample.source_time - last.source_time < heartbeat
        });
        if !unchanged {
            self.collected.samples.push(sample);
            self.last = Some(sample);
        }
    }

    /// 形状下标：图像相同的光标共用一张；超过 255 张后新形状记为 0。
    fn shape(&mut self, image: CursorShape) -> u8 {
        if let Some(index) = self.collected.shapes.iter().position(|s| *s == image) {
            return index as u8;
        }
        if self.collected.shapes.len() >= 255 {
            return 0;
        }
        self.collected.shapes.push(image);
        (self.collected.shapes.len() - 1) as u8
    }
}

#[cfg(windows)]
mod platform {
    use super::{Collected, Recorder, INTERVAL};
    use crate::recording::cursor_track::{CursorShape, RawSample, BUTTON_LEFT, BUTTON_MIDDLE, BUTTON_RIGHT, HIDDEN};
    use std::{
        collections::HashMap,
        sync::atomic::{AtomicBool, Ordering},
    };
    use windows::Win32::UI::{
        HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2},
        Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON},
        WindowsAndMessaging::{GetSystemMetrics, SM_SWAPBUTTON},
    };

    pub fn run(stop: &AtomicBool) -> Collected {
        // 坐标必须是物理像素，与 WGC 画面和 Raw Input 监听线程一致。
        unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        let mut recorder = Recorder { collected: Collected::default(), last: None };
        // 句柄 → 形状下标；取图失败的句柄记为 None，不反复重试。
        let mut handles: HashMap<isize, Option<u8>> = HashMap::new();
        while !stop.load(Ordering::Acquire) {
            let source_time = crate::recording::capture::now();
            if let Some((x, y, handle, showing)) = crate::capture::windows::cursor_state() {
                let shape = if handle == 0 {
                    0
                } else {
                    *handles
                        .entry(handle)
                        .or_insert_with(|| {
                            crate::capture::windows::cursor_image(handle).ok().map(|(width, height, hotspot, rgba)| {
                                recorder.shape(CursorShape { width, height, hotspot, rgba })
                            })
                        })
                        .as_ref()
                        .unwrap_or(&0)
                };
                let mut buttons = buttons();
                if !showing || handle == 0 {
                    buttons |= HIDDEN;
                }
                recorder.push(RawSample { source_time, x, y, buttons, shape });
            }
            std::thread::sleep(INTERVAL);
        }
        recorder.collected
    }

    /// GetAsyncKeyState 报告物理按键；左右键互换时换回逻辑按键。
    fn buttons() -> u8 {
        let down = |key: u16| unsafe { GetAsyncKeyState(i32::from(key)) } as u16 & 0x8000 != 0;
        let (mut left, mut right) = (down(VK_LBUTTON.0), down(VK_RBUTTON.0));
        if unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0 {
            std::mem::swap(&mut left, &mut right);
        }
        let mut buttons = 0;
        if left {
            buttons |= BUTTON_LEFT;
        }
        if right {
            buttons |= BUTTON_RIGHT;
        }
        if down(VK_MBUTTON.0) {
            buttons |= BUTTON_MIDDLE;
        }
        buttons
    }
}

#[cfg(not(windows))]
mod platform {
    use super::Collected;
    use std::sync::atomic::AtomicBool;

    pub fn run(_: &AtomicBool) -> Collected {
        Collected::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(ms: i64, x: i32) -> RawSample {
        RawSample { source_time: ms * 10_000, x, y: 0, buttons: 0, shape: 0 }
    }

    #[test]
    fn records_changes_and_heartbeats_only() {
        let mut recorder = Recorder { collected: Collected::default(), last: None };
        for (ms, x) in [(0, 1), (8, 1), (16, 2), (24, 2), (120, 2), (128, 2)] {
            recorder.push(sample(ms, x));
        }
        let times: Vec<_> = recorder.collected.samples.iter().map(|s| s.source_time / 10_000).collect();
        assert_eq!(times, [0, 16, 120]);
    }

    #[test]
    fn identical_shapes_share_an_index() {
        let mut recorder = Recorder { collected: Collected::default(), last: None };
        let shape = |v: u8| CursorShape { width: 1, height: 1, hotspot: (0, 0), rgba: vec![v, v, v, 255] };
        assert_eq!(recorder.shape(shape(1)), 0);
        assert_eq!(recorder.shape(shape(2)), 1);
        assert_eq!(recorder.shape(shape(1)), 0);
        assert_eq!(recorder.collected.shapes.len(), 2);
    }
}
