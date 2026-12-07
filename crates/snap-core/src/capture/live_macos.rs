//! 画中画（macOS）：用 ScreenCaptureKit 持续采集一个窗口或一块屏幕区域，供贴图逐帧取用。
//!
//! - 窗口来源用独立窗口过滤器，只采集窗口本身：被其他窗口挡住、移到其他桌面空间时画面照常更新；
//! - 区域来源采集区域所在的显示器并由系统裁出区域，排除 Snap Desk 自己的所有窗口，
//!   贴图及其菜单、工具栏不会被采进画面（不依赖 NSWindow.sharingType，macOS 15 起它对
//!   ScreenCaptureKit 不再生效）。
//!
//! 系统只在画面变化时交付完整帧；回调队列上把最新一帧转成 RGBA 留着，贴图取走后清空，
//! 没有新帧时 [`Stream::frame`] 返回 `Ok(None)`，贴图保留上一帧。多张画中画各有一条流，
//! 回调按流对象的地址找到各自的共享状态。
use crate::macos::{array_items, completed, completion, dispatch_queue, error_text, CMTime, Handoff, Id};
use block2::RcBlock;
use image::RgbaImage;
use objc2::{
    class,
    encode::{Encode, Encoding},
    msg_send,
    rc::{Allocated, Retained},
    runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel},
    sel,
};
use std::{
    collections::HashMap,
    ffi::c_void,
    sync::{mpsc, Arc, Condvar, Mutex, OnceLock},
    time::Duration,
};

#[link(name = "CoreMedia", kind = "framework")]
extern "C" {
    fn CMSampleBufferGetImageBuffer(buffer: *mut c_void) -> *mut c_void;
    fn CMSampleBufferGetSampleAttachmentsArray(buffer: *mut c_void, create: bool) -> Id;
}

#[link(name = "CoreVideo", kind = "framework")]
extern "C" {
    fn CVPixelBufferLockBaseAddress(buffer: *mut c_void, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(buffer: *mut c_void, flags: u64) -> i32;
    fn CVPixelBufferGetBaseAddress(buffer: *mut c_void) -> *mut c_void;
    fn CVPixelBufferGetBytesPerRow(buffer: *mut c_void) -> usize;
    fn CVPixelBufferGetWidth(buffer: *mut c_void) -> usize;
    fn CVPixelBufferGetHeight(buffer: *mut c_void) -> usize;
}

#[link(name = "ScreenCaptureKit", kind = "framework")]
extern "C" {
    static SCStreamFrameInfoStatus: Id;
}

/// SCStreamOutputTypeScreen 与 SCFrameStatusComplete。
const STREAM_SCREEN: isize = 0;
const FRAME_COMPLETE: isize = 0;
/// kCVPixelFormatType_32BGRA。
const BGRA: u32 = 0x4247_5241;
/// kCVPixelBufferLock_ReadOnly。
const READ_ONLY: u64 = 1;
/// 约每秒 30 帧，与 Windows 的区域画中画一致。
const FPS: i32 = 30;
const CLOSED: &str = "窗口已关闭，画中画已停止。";

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Point {
    x: f64,
    y: f64,
}
unsafe impl Encode for Point {
    const ENCODING: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Size {
    width: f64,
    height: f64,
}
unsafe impl Encode for Size {
    const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
}
/// CGRect；ScreenCaptureKit 的显示器边界与采集范围都用点坐标，原点在主屏左上角。
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Frame {
    origin: Point,
    size: Size,
}
unsafe impl Encode for Frame {
    const ENCODING: Encoding = Encoding::Struct("CGRect", &[Point::ENCODING, Size::ENCODING]);
}

/// 回调队列与贴图共享的状态。
struct Shared {
    latest: Mutex<Option<RgbaImage>>,
    arrived: Condvar,
    failure: Mutex<Option<String>>,
    /// 区域画面统一视为不透明；窗口保留圆角外的透明像素，与静态截图一致。
    opaque: bool,
}

impl Shared {
    fn fail(&self, message: String) {
        if let Ok(mut slot) = self.failure.lock() {
            slot.get_or_insert(message);
        }
        self.arrived.notify_all();
    }

    /// 只接受完整帧；空闲帧（画面未变化）不带新内容。
    unsafe fn receive(&self, sample: *mut c_void) {
        let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, false);
        if let Some(first) = array_items(attachments).first() {
            let status: Id = msg_send![*first, objectForKey: SCStreamFrameInfoStatus];
            if !status.is_null() {
                let status: isize = msg_send![status, integerValue];
                if status != FRAME_COMPLETE {
                    return;
                }
            }
        }
        let buffer = CMSampleBufferGetImageBuffer(sample);
        if buffer.is_null() || CVPixelBufferLockBaseAddress(buffer, READ_ONLY) != 0 {
            return;
        }
        let (width, height) = (CVPixelBufferGetWidth(buffer), CVPixelBufferGetHeight(buffer));
        let base = CVPixelBufferGetBaseAddress(buffer) as *const u8;
        let stride = CVPixelBufferGetBytesPerRow(buffer);
        let image = (!base.is_null() && width > 0 && height > 0 && stride >= width * 4).then(|| {
            let row = width * 4;
            let mut data = vec![0u8; row * height];
            for y in 0..height {
                let source = std::slice::from_raw_parts(base.add(y * stride), row);
                let target = &mut data[y * row..(y + 1) * row];
                for (to, from) in target.chunks_exact_mut(4).zip(source.chunks_exact(4)) {
                    to[0] = from[2];
                    to[1] = from[1];
                    to[2] = from[0];
                    to[3] = if self.opaque { 255 } else { from[3] };
                }
            }
            RgbaImage::from_raw(width as u32, height as u32, data)
        });
        CVPixelBufferUnlockBaseAddress(buffer, READ_ONLY);
        if let (Some(Some(image)), Ok(mut latest)) = (image, self.latest.lock()) {
            *latest = Some(image);
            self.arrived.notify_all();
        }
    }
}

/// 正在运行的流，按 SCStream 对象地址索引。
fn streams() -> &'static Mutex<HashMap<usize, Arc<Shared>>> {
    static STREAMS: OnceLock<Mutex<HashMap<usize, Arc<Shared>>>> = OnceLock::new();
    STREAMS.get_or_init(Default::default)
}

fn shared_of(stream: Id) -> Option<Arc<Shared>> {
    streams().lock().ok()?.get(&(stream as usize)).cloned()
}

extern "C-unwind" fn screen_output(_: &AnyObject, _: Sel, stream: Id, sample: *mut c_void, kind: isize) {
    if kind == STREAM_SCREEN {
        if let Some(shared) = shared_of(stream) {
            unsafe { shared.receive(sample) };
        }
    }
}

/// 窗口关闭、显示器移除或录屏授权被撤销时系统中止采集。
extern "C-unwind" fn stream_stopped(_: &AnyObject, _: Sel, stream: Id, error: Id) {
    if let Some(shared) = shared_of(stream) {
        let reason = unsafe { error_text(error) };
        shared.fail(format!("画中画采集已被系统中止：{reason}"));
    }
}

/// 所有画中画共用的回调对象（无状态，按流地址分发）。
unsafe fn receiver() -> Result<Id, String> {
    static RECEIVER: OnceLock<usize> = OnceLock::new();
    if let Some(receiver) = RECEIVER.get() {
        return Ok(*receiver as Id);
    }
    let class = match AnyClass::get(c"SnapDeskLiveReceiver") {
        Some(class) => class,
        None => {
            let mut builder =
                ClassBuilder::new(c"SnapDeskLiveReceiver", class!(NSObject)).ok_or("无法注册画中画回调。")?;
            builder.add_method(
                sel!(stream:didOutputSampleBuffer:ofType:),
                screen_output as extern "C-unwind" fn(_, _, _, _, _),
            );
            builder.add_method(sel!(stream:didStopWithError:), stream_stopped as extern "C-unwind" fn(_, _, _, _));
            builder.register()
        }
    };
    let instance: Option<Retained<AnyObject>> = msg_send![class, new];
    let pointer = Retained::into_raw(instance.ok_or("无法创建画中画回调。")?) as usize;
    Ok(*RECEIVER.get_or_init(|| pointer) as Id)
}

/// 当前可采集的内容（窗口、显示器、应用）。
unsafe fn shareable_content() -> Result<Retained<AnyObject>, String> {
    let (sender, content) = mpsc::sync_channel::<Result<Handoff, String>>(1);
    let block = RcBlock::new(move |shareable: Id, error: Id| {
        let result = if shareable.is_null() {
            Err(unsafe { error_text(error) })
        } else {
            unsafe { Retained::retain(shareable) }.map(Handoff).ok_or_else(|| "未知错误".to_string())
        };
        let _ = sender.try_send(result);
    });
    let _: () = msg_send![
        class!(SCShareableContent),
        getShareableContentExcludingDesktopWindows: Bool::YES,
        onScreenWindowsOnly: Bool::NO,
        completionHandler: &*block
    ];
    Ok(content
        .recv_timeout(Duration::from_secs(10))
        .map_err(|_| "读取可采集的画面超时。".to_string())?
        .map_err(|e| format!("无法读取屏幕画面，请确认已在“系统设置 → 隐私与安全性 → 录屏与系统录音”中允许 Snap Desk：{e}"))?
        .0)
}

/// 一条画中画采集流。Drop 时停止采集。
pub struct Stream {
    stream: Retained<AnyObject>,
    _queue: Retained<AnyObject>,
    shared: Arc<Shared>,
    /// 创建时窗口的点尺寸（宽, 高）；窗口来源据此判断窗口是否改变了大小。区域来源为 None。
    points: Option<(u32, u32)>,
    /// 已交出过至少一帧：之后取帧不再等待。
    delivered: bool,
}

impl Stream {
    /// 采集窗口 `id`（CGWindowID）。`points` 为窗口的点尺寸，`scale` 为所在屏的像素/点之比，
    /// 输出尺寸取二者乘积并按截图时的同一规则取整，与原截图逐像素一致。
    pub fn window(id: u32, points: (u32, u32), scale: f64) -> Result<Self, String> {
        let pixels = |value: u32| (f64::from(value) * scale).round().max(1.0) as usize;
        objc2::rc::autoreleasepool(|_| unsafe {
            let content = shareable_content()?;
            let windows: Id = msg_send![&*content, windows];
            let window = array_items(windows)
                .into_iter()
                .find(|window| {
                    let window_id: u32 = msg_send![*window, windowID];
                    window_id == id
                })
                .ok_or(CLOSED)?;
            let allocated: Allocated<AnyObject> = msg_send![class!(SCContentFilter), alloc];
            let filter: Option<Retained<AnyObject>> = msg_send![allocated, initWithDesktopIndependentWindow: window];
            let filter = filter.ok_or("无法创建画中画采集范围。")?;
            let settings = configuration(pixels(points.0), pixels(points.1))?;
            Self::start(&filter, &settings, false, Some(points))
        })
    }

    /// 采集屏幕区域：`x`、`y`、`width`、`height` 为全局物理像素（点坐标 × `scale`，与截图坐标一致），
    /// 区域须在一块显示器内。Snap Desk 自己的窗口不在画面中。
    pub fn region(x: i32, y: i32, width: u32, height: u32, scale: f64) -> Result<Self, String> {
        if width < 2 || height < 2 {
            return Err("画中画区域太小。".into());
        }
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        let area = Frame {
            origin: Point { x: f64::from(x) / scale, y: f64::from(y) / scale },
            size: Size { width: f64::from(width) / scale, height: f64::from(height) / scale },
        };
        objc2::rc::autoreleasepool(|_| unsafe {
            let content = shareable_content()?;
            let displays: Id = msg_send![&*content, displays];
            // 取区域中心所在的显示器；选区已限制在单屏内，中心足以确定。
            let (center_x, center_y) = (area.origin.x + area.size.width / 2.0, area.origin.y + area.size.height / 2.0);
            let (display, bounds) = array_items(displays)
                .into_iter()
                .map(|display| {
                    let bounds: Frame = msg_send![display, frame];
                    (display, bounds)
                })
                .find(|(_, b)| {
                    center_x >= b.origin.x
                        && center_y >= b.origin.y
                        && center_x < b.origin.x + b.size.width
                        && center_y < b.origin.y + b.size.height
                })
                .ok_or("画中画区域所在的显示器已移除。")?;
            // 排除本进程的全部窗口：贴图、菜单、工具栏都不进入画面。
            let own = std::process::id() as i32;
            let applications: Id = msg_send![&*content, applications];
            let excluded: Vec<Id> = array_items(applications)
                .into_iter()
                .filter(|application| {
                    let pid: i32 = msg_send![*application, processID];
                    pid == own
                })
                .collect();
            let allocated: Allocated<AnyObject> = msg_send![class!(SCContentFilter), alloc];
            let filter: Option<Retained<AnyObject>> = msg_send![
                allocated,
                initWithDisplay: display,
                excludingApplications: crate::macos::ns_array(&excluded),
                exceptingWindows: crate::macos::ns_array(&[])
            ];
            let filter = filter.ok_or("无法创建画中画采集范围。")?;
            let settings = configuration(width as usize, height as usize)?;
            // 采集范围相对显示器左上角，单位为点；裁掉越界部分，避免系统拒绝配置。
            let left = (area.origin.x - bounds.origin.x).max(0.0);
            let top = (area.origin.y - bounds.origin.y).max(0.0);
            let source = Frame {
                origin: Point { x: left, y: top },
                size: Size {
                    width: area.size.width.min(bounds.size.width - left),
                    height: area.size.height.min(bounds.size.height - top),
                },
            };
            let _: () = msg_send![&*settings, setSourceRect: source];
            Self::start(&filter, &settings, true, None)
        })
    }

    unsafe fn start(
        filter: &AnyObject,
        settings: &AnyObject,
        opaque: bool,
        points: Option<(u32, u32)>,
    ) -> Result<Self, String> {
        let receiver = receiver()?;
        let allocated: Allocated<AnyObject> = msg_send![class!(SCStream), alloc];
        let stream: Option<Retained<AnyObject>> =
            msg_send![allocated, initWithFilter: filter, configuration: settings, delegate: receiver];
        let stream = stream.ok_or("无法创建画中画采集流。")?;
        let queue = dispatch_queue(c"io.snapdesk.pin.live")?;
        let mut error: Id = std::ptr::null_mut();
        let added: Bool = msg_send![
            &*stream,
            addStreamOutput: receiver,
            type: STREAM_SCREEN,
            sampleHandlerQueue: &*queue,
            error: &mut error as *mut Id
        ];
        if !added.as_bool() {
            return Err(format!("无法注册画中画输出：{}", error_text(error)));
        }
        let shared = Arc::new(Shared {
            latest: Mutex::new(None),
            arrived: Condvar::new(),
            failure: Mutex::new(None),
            opaque,
        });
        let key = Retained::as_ptr(&stream) as usize;
        streams().lock().map_err(|e| e.to_string())?.insert(key, shared.clone());
        let (block, done) = completion();
        let _: () = msg_send![&*stream, startCaptureWithCompletionHandler: &*block];
        if let Err(error) = completed(done, Duration::from_secs(10), "无法开始画中画采集") {
            if let Ok(mut streams) = streams().lock() {
                streams.remove(&key);
            }
            return Err(error);
        }
        Ok(Self { stream, _queue: queue, shared, points, delivered: false })
    }

    /// 窗口来源创建时的点尺寸；窗口大小变化后调用方重建流。
    pub fn points(&self) -> Option<(u32, u32)> {
        self.points
    }

    /// 取走最新一帧；没有新帧时返回 `Ok(None)`。首帧最多等待 `wait`，之后不等待。
    pub fn frame(&mut self, wait: Duration) -> Result<Option<RgbaImage>, String> {
        if let Some(error) = self.shared.failure.lock().map_err(|e| e.to_string())?.clone() {
            return Err(error);
        }
        let mut latest = self.shared.latest.lock().map_err(|e| e.to_string())?;
        if latest.is_none() && !self.delivered {
            latest = self.shared.arrived.wait_timeout(latest, wait).map_err(|e| e.to_string())?.0;
        }
        let image = latest.take();
        drop(latest);
        if image.is_none() && !self.delivered {
            if let Some(error) = self.shared.failure.lock().map_err(|e| e.to_string())?.clone() {
                return Err(error);
            }
        }
        self.delivered |= image.is_some();
        Ok(image)
    }
}

/// 输出 `width × height` 像素的 BGRA 帧，约 30 帧/秒，不含光标。
unsafe fn configuration(width: usize, height: usize) -> Result<Retained<AnyObject>, String> {
    let settings: Option<Retained<AnyObject>> = msg_send![class!(SCStreamConfiguration), new];
    let settings = settings.ok_or("无法创建画中画采集配置。")?;
    let _: () = msg_send![&*settings, setWidth: width];
    let _: () = msg_send![&*settings, setHeight: height];
    let _: () = msg_send![&*settings, setPixelFormat: BGRA];
    let interval = CMTime { value: 1, timescale: FPS, flags: 1, epoch: 0 };
    let _: () = msg_send![&*settings, setMinimumFrameInterval: interval];
    let _: () = msg_send![&*settings, setShowsCursor: Bool::NO];
    let _: () = msg_send![&*settings, setQueueDepth: 3isize];
    Ok(settings)
}

impl Drop for Stream {
    fn drop(&mut self) {
        let (block, done) = completion();
        let _: () = unsafe { msg_send![&*self.stream, stopCaptureWithCompletionHandler: &*block] };
        let _ = completed(done, Duration::from_secs(3), "停止画中画采集");
        if let Ok(mut streams) = streams().lock() {
            streams.remove(&(Retained::as_ptr(&self.stream) as usize));
        }
    }
}

// SCStream 及其回调队列可在任意线程停止和释放；贴图把流放在 Mutex 里跨线程使用。
unsafe impl Send for Stream {}
