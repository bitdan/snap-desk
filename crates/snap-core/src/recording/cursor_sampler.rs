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

    /// 停止并取回数据；一张光标图像都没取到时补上内置箭头（样本的形状下标都是 0）。
    pub fn finish(mut self) -> Collected {
        self.stop.store(true, Ordering::Release);
        let mut collected = self.worker.take().and_then(|worker| worker.join().ok()).unwrap_or_default();
        if collected.shapes.is_empty() {
            collected.shapes.push(super::cursor_track::default_arrow(platform::arrow_scale()));
        }
        collected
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

/// 本平台能否美化录制（采集光标轨道）：Windows、macOS 与 Linux X11；Wayland 读不到全局光标。
pub fn supported() -> bool {
    cfg!(any(windows, target_os = "macos")) || (cfg!(target_os = "linux") && !super::wayland_session())
}

/// 采样间隔与上限：8 ms 约 120 Hz；样本上限约合连续移动 9 小时，防止异常时无限增长。
#[cfg_attr(not(any(windows, target_os = "macos", target_os = "linux")), allow(dead_code))]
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

    /// Windows 的光标图像总能取到，内置箭头只是兜底，按 1× 绘制。
    pub fn arrow_scale() -> f64 {
        1.0
    }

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

/// 形状每隔这么久检查一次（macOS / X11 取图开销较大，位置仍按 [`INTERVAL`] 采样）。
#[cfg(any(target_os = "macos", target_os = "linux"))]
const SHAPE_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

#[cfg(target_os = "macos")]
mod platform {
    use super::{Collected, Recorder, INTERVAL, SHAPE_INTERVAL};
    use crate::macos::Id;
    use crate::recording::cursor_track::{CursorShape, RawSample, BUTTON_LEFT, BUTTON_MIDDLE, BUTTON_RIGHT};
    use objc2::{class, encode::{Encode, Encoding}, msg_send};
    use std::sync::atomic::{AtomicBool, Ordering};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Point {
        x: f64,
        y: f64,
    }
    unsafe impl Encode for Point {
        const ENCODING: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Size {
        width: f64,
        height: f64,
    }
    unsafe impl Encode for Size {
        const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        /// kCGEventSourceStateCombinedSessionState = 0；按键 0 左、1 右、2 中。
        fn CGEventSourceButtonState(state: i32, button: u32) -> bool;
    }

    /// 显示器边界（点）与缩放，把全局点坐标换算为物理像素（与键鼠监听一致）。
    fn screens() -> Vec<(f64, f64, f64, f64, f64)> {
        xcap::Monitor::all()
            .unwrap_or_default()
            .iter()
            .filter_map(|m| {
                Some((
                    f64::from(m.x().ok()?),
                    f64::from(m.y().ok()?),
                    f64::from(m.width().ok()?),
                    f64::from(m.height().ok()?),
                    f64::from(m.scale_factor().ok()?),
                ))
            })
            .collect()
    }

    fn scale_at(screens: &[(f64, f64, f64, f64, f64)], x: f64, y: f64) -> f64 {
        screens
            .iter()
            .find(|(sx, sy, w, h, _)| x >= *sx && x < sx + w && y >= *sy && y < sy + h)
            .map_or(1.0, |s| s.4)
    }

    pub fn arrow_scale() -> f64 {
        screens().iter().map(|s| s.4).fold(1.0, f64::max)
    }

    pub fn run(stop: &AtomicBool) -> Collected {
        let screens = screens();
        let mut recorder = Recorder { collected: Collected::default(), last: None };
        let mut shape = 0u8;
        let mut checked = std::time::Instant::now() - SHAPE_INTERVAL;
        while !stop.load(Ordering::Acquire) {
            let source_time = crate::recording::capture::now();
            if checked.elapsed() >= SHAPE_INTERVAL {
                checked = std::time::Instant::now();
                if let Some(image) = current_cursor() {
                    shape = recorder.shape(image);
                }
            }
            if let Some((x, y)) = crate::macos::cursor_point() {
                let scale = scale_at(&screens, x, y);
                let down = |button| unsafe { CGEventSourceButtonState(0, button) };
                let mut buttons = 0;
                if down(0) {
                    buttons |= BUTTON_LEFT;
                }
                if down(1) {
                    buttons |= BUTTON_RIGHT;
                }
                if down(2) {
                    buttons |= BUTTON_MIDDLE;
                }
                let (x, y) = ((x * scale).round() as i32, (y * scale).round() as i32);
                recorder.push(RawSample { source_time, x, y, buttons, shape });
            }
            std::thread::sleep(INTERVAL);
        }
        recorder.collected
    }

    /// 当前系统光标图像：NSImage 经 NSBitmapImageRep 转为 PNG 再解码；热点按像素 / 点的比例换算。
    fn current_cursor() -> Option<CursorShape> {
        objc2::rc::autoreleasepool(|_| unsafe {
            let cursor: Id = msg_send![class!(NSCursor), currentSystemCursor];
            if cursor.is_null() {
                return None;
            }
            let image: Id = msg_send![cursor, image];
            if image.is_null() {
                return None;
            }
            let hotspot: Point = msg_send![cursor, hotSpot];
            let size: Size = msg_send![image, size];
            let tiff: Id = msg_send![image, TIFFRepresentation];
            if tiff.is_null() {
                return None;
            }
            let rep: Id = msg_send![class!(NSBitmapImageRep), imageRepWithData: tiff];
            if rep.is_null() {
                return None;
            }
            let properties: Id = msg_send![class!(NSDictionary), dictionary];
            // NSBitmapImageFileTypePNG = 4。
            let png: Id = msg_send![rep, representationUsingType: 4usize, properties: properties];
            let bytes = crate::macos::data_bytes(png, 4 * 1024 * 1024).ok()??;
            let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png).ok()?.to_rgba8();
            let (width, height) = decoded.dimensions();
            if width == 0 || height == 0 || width > 256 || height > 256 || size.width <= 0.0 {
                return None;
            }
            let ratio = f64::from(width) / size.width;
            let hotspot = (
                ((hotspot.x * ratio).round() as u32).min(width - 1),
                ((hotspot.y * ratio).round() as u32).min(height - 1),
            );
            Some(CursorShape { width, height, hotspot, rgba: decoded.into_raw() })
        })
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::{Collected, Recorder, INTERVAL, SHAPE_INTERVAL};
    use crate::recording::cursor_track::{CursorShape, RawSample, BUTTON_LEFT, BUTTON_MIDDLE, BUTTON_RIGHT};
    use std::sync::atomic::{AtomicBool, Ordering};
    use xcb::{x, xfixes};

    pub fn arrow_scale() -> f64 {
        1.0
    }

    /// X11：QueryPointer 读位置与按键（根窗口物理像素），XFixes 读光标图像（按序号去重）。
    pub fn run(stop: &AtomicBool) -> Collected {
        let mut recorder = Recorder { collected: Collected::default(), last: None };
        let Ok((conn, index)) = xcb::Connection::connect_with_extensions(None, &[xcb::Extension::XFixes], &[]) else {
            return recorder.collected;
        };
        let Some(root) = conn.get_setup().roots().nth(usize::try_from(index).unwrap_or(0)).map(|s| s.root()) else {
            return recorder.collected;
        };
        // XFixes 要求先协商版本才能取光标图像。
        let fixes = conn
            .wait_for_reply(conn.send_request(&xfixes::QueryVersion { client_major_version: 4, client_minor_version: 0 }))
            .is_ok();
        let mut shape = 0u8;
        let mut serial = None;
        let mut checked = std::time::Instant::now() - SHAPE_INTERVAL;
        while !stop.load(Ordering::Acquire) {
            let source_time = crate::recording::capture::now();
            if fixes && checked.elapsed() >= SHAPE_INTERVAL {
                checked = std::time::Instant::now();
                if let Ok(cursor) = conn.wait_for_reply(conn.send_request(&xfixes::GetCursorImage {})) {
                    if serial != Some(cursor.cursor_serial()) {
                        serial = Some(cursor.cursor_serial());
                        if let Some(image) = shape_from_argb(cursor.cursor_image(), u32::from(cursor.width()), u32::from(cursor.height()), (u32::from(cursor.xhot()), u32::from(cursor.yhot()))) {
                            shape = recorder.shape(image);
                        }
                    }
                }
            }
            if let Ok(pointer) = conn.wait_for_reply(conn.send_request(&x::QueryPointer { window: root })) {
                if pointer.same_screen() {
                    let mask = pointer.mask();
                    let mut buttons = 0;
                    if mask.contains(x::KeyButMask::BUTTON1) {
                        buttons |= BUTTON_LEFT;
                    }
                    if mask.contains(x::KeyButMask::BUTTON3) {
                        buttons |= BUTTON_RIGHT;
                    }
                    if mask.contains(x::KeyButMask::BUTTON2) {
                        buttons |= BUTTON_MIDDLE;
                    }
                    recorder.push(RawSample {
                        source_time,
                        x: i32::from(pointer.root_x()),
                        y: i32::from(pointer.root_y()),
                        buttons,
                        shape,
                    });
                }
            }
            std::thread::sleep(INTERVAL);
        }
        recorder.collected
    }

    /// XFixes 光标为预乘 alpha 的 ARGB32（每像素一个 u32），转为非预乘 RGBA。
    fn shape_from_argb(pixels: &[u32], width: u32, height: u32, hotspot: (u32, u32)) -> Option<CursorShape> {
        if width == 0 || height == 0 || width > 256 || height > 256 || pixels.len() < (width * height) as usize {
            return None;
        }
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for &pixel in &pixels[..(width * height) as usize] {
            let a = (pixel >> 24) & 0xff;
            let channel = |shift: u32| {
                let value = (pixel >> shift) & 0xff;
                if a == 0 { 0 } else { ((value * 255 + a / 2) / a).min(255) as u8 }
            };
            rgba.extend_from_slice(&[channel(16), channel(8), channel(0), a as u8]);
        }
        Some(CursorShape { width, height, hotspot: (hotspot.0.min(width - 1), hotspot.1.min(height - 1)), rgba })
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod platform {
    use super::Collected;
    use std::sync::atomic::AtomicBool;

    pub fn arrow_scale() -> f64 {
        1.0
    }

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
