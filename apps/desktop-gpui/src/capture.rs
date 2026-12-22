//! 截图浮层：冻结桌面 → 框选（拖动新建、移动、八向缩放、窗口/控件吸附）→ 复制或保存。
//!
//! 流程与所有权：
//! 1. `start` 在后台线程调用 `snap_core::capture::capture` 拍下整个虚拟桌面（Windows 为所有显示器拼接，
//!    物理像素），窗口身份等非 Send 数据留在后台线程丢弃，只把图片、显示器与吸附候选带回主线程。
//! 2. 每个显示器开一个置顶 PopUp 浮层窗口，背景是该屏的冻结画面（`RenderImage`，BGRA，直接交给 GPU，
//!    不经文件或自定义协议）。所有浮层共享一个 [`Session`] 实体，选区存于虚拟桌面物理像素坐标，
//!    任一浮层修改后其他浮层通过 `observe` 重绘。
//! 3. 复制/保存/贴图时在后台线程用 `snap_core::capture::compose` 裁剪合成，再写剪贴板或文件；
//!    结束或取消时关闭全部浮层并丢弃会话，冻结画面随之释放。
//!
//! 坐标：浮层事件位置是窗口内逻辑像素；乘以该屏 `Display::scale` 再加上该屏在截图中的偏移，
//! 即得到截图物理像素。选区可跨屏（坐标是整张虚拟桌面截图），各浮层只画与本屏相交的部分；
//! 取色放大镜见 `magnifier.rs`。贴图窗口见 `pins.rs`。
//!
//! 框选方式（模式条或快捷键，只在还没有选区时切换）：矩形（默认）、自由 F（按住拖出轨迹）、折线 L（单击加顶点，
//! 双击 / 点回起点 / Enter 闭合）、多窗口 M（单击加入或移除窗口，拖动加入一块区域）。不规则选区仍以外接矩形
//! 作为选区，形状存于 `Session::shape`，导出时形状以外透明（`snap_core::capture::shape`）；有形状时选区固定。
//!
//! 标注（`annotate.rs`）：选区下方工具栏选择工具后，选区内的按下交给编辑器；标注坐标与截图同为
//! 物理像素，导出时随选区一起交给 `compose`。已有标注时选区不能再移动或缩放（避免标注被裁掉）。
use crate::annotate::{self, Action, Editor, Job, Layers, Tool, ToolbarProps};
use crate::magnifier::{self, Picker};
use crate::theme::hud;
use crate::recognition::Mode as RecognitionMode;
use crate::selection::{self, Handle, Snap, SnapKind};
use gpui_kit::{
    component::{
        Sizable,
        input::{Input, InputState, Textarea, TextareaState},
    },
    *,
};
use image::RgbaImage;
use snap_core::{
    annotations::{Annotation, Point as ImagePoint, edit::Bounds as ImageBounds},
    capture::{Display, Rect, recent::{self, RecentSelection}, shape::{self, Shape}, sizing::{self, Size as Dimensions, Unit}},
    settings::{ExportSettings, Language, Settings},
};
use std::{sync::Arc, time::{Duration, Instant}};

#[path = "capture_history.rs"]
pub(crate) mod history;
#[path = "capture_grab.rs"]
mod grab;
#[path = "capture_output.rs"]
mod output;
#[path = "capture_size.rs"]
mod size_panel;
#[path = "capture_session.rs"]
mod session;
#[path = "capture_probe.rs"]
mod probe;
#[path = "capture_input.rs"]
mod input;
#[path = "capture_view.rs"]
mod view;
use grab::*;
// 显式导入：与 `gpui_kit::Deferred` 同名，两个通配导入会产生歧义。
#[cfg(windows)]
use grab::Deferred;
pub use output::*;
use size_panel::*;
// 逐个导入：通配导入会与 `gpui_kit::*` 里的同名项产生歧义。
#[cfg(windows)]
use probe::complete_targets;
use probe::schedule_probe;

/// 选区边框、吸附框与手柄边框（#60a5fa）。
const ACCENT: u32 = hud::ACCENT;
/// 选区外的遮罩：半透明黑，保留冻结画面可辨认。
const MASK: u32 = 0x0000_0066;
/// 手柄命中半径与绘制边长（逻辑像素）。
const HANDLE_HIT: f32 = 6.0;
const HANDLE_SIZE: f32 = 8.0;
/// 新建选区前允许的抖动（物理像素）：小于它视为单击，用于选中吸附候选。
const CLICK_SLOP: i64 = 4;
/// 位置与尺寸条（逻辑像素）：最小宽度；固定三行（输入、比例、预设）的高度：
/// 边框 1 + 内边距 6 + 输入行 28 + 间距 4 + 比例行 24 + 间距 4 + 预设行 24 + 内边距 6 + 边框 1。
const SIZE_PANEL_WIDTH: f32 = 560.0;
const SIZE_PANEL_HEIGHT: f32 = 98.0;
/// 一个预设按钮（如“1920×1080”加内边距与间距）的估算宽度，预设多时据此加宽尺寸条、不换行。
const SIZE_PRESET_WIDTH: f32 = 80.0;

/// 拖动中的操作；起点都记录在按下时，移动时总是从起点重新计算，避免累计误差。
#[derive(Clone, Copy)]
enum Drag {
    Create { anchor: selection::Point, moved: bool, area: Rect },
    Move { anchor: selection::Point, start: Rect },
    Resize { anchor: selection::Point, start: Rect, handle: Handle },
    /// 多窗口截图：单击加入 / 移除鼠标下的窗口，拖动加入一块矩形。
    Add { anchor: selection::Point, moved: bool },
}

/// 框选方式。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ShapeMode {
    Rect,
    Free,
    Polyline,
    Windows,
}

/// 一次截图会话；由所有浮层共享。
pub struct Session {
    /// 本次截图的会话 id（`cap-N`），同一次截图的日志都带 `sid=`；随会话丢弃而注销。
    sid: snap_core::diagnostics::report::ActiveSession,
    /// 整个虚拟桌面的冻结画面（RGBA，物理像素）；合成时只读克隆 Arc。
    image: Arc<RgbaImage>,
    /// 截图左上角的全局物理坐标；`Display::x - origin.0` 即该屏在截图中的偏移。
    origin: (i32, i32),
    displays: Vec<Display>,
    /// 可吸附的窗口与控件（截图物理像素），顺序为系统前后层次。
    targets: Vec<Snap>,
    selection: Option<Rect>,
    /// 当前高亮的吸附区域，即 `levels[level]` 的矩形。
    hover: Option<Rect>,
    /// 鼠标下可切换的吸附层级（从内到外，最外层可能是整个屏幕）与当前所选层级。
    levels: Vec<Snap>,
    level: usize,
    /// 触控板滚动的累计量，满一格才切换一次层级。
    wheel: f32,
    /// 用户用滚轮 / Tab / Alt 选过层级时，当时鼠标下最内层目标的区域；鼠标仍在同一个目标上时
    /// 保持所选层级（也不被新探测结果改回），移到别的控件上就回到最内层。
    level_manual: Option<Rect>,
    /// 悬停探测鼠标处的深层控件（一次性枚举有时间上限，深层网页常来不及覆盖）；Wayland 等不支持时为空。
    probe: Option<Arc<snap_core::capture::HoverProbe>>,
    /// 最近一次悬停探测的序号；鼠标继续移动后旧结果只合并候选，不再改动高亮。
    probe_seq: u64,
    /// 最近一次按画面识别的窗口及其区域划分；同一窗口内移动鼠标直接复用。
    regions: Option<(usize, Arc<snap_core::capture::regions::Regions>)>,
    drag: Option<Drag>,
    export: ExportSettings,
    /// 设置“框选完成后的动作”：none / copy / save / pin。
    after: String,
    language: Language,
    windows: Vec<AnyWindowHandle>,
    /// 复制或保存进行中，忽略重复触发。
    busy: bool,
    /// F5 截取当前界面期间为真：浮层暂时不画选区外的遮罩，截进新画面的界面颜色与原画面一致，不会逐次变暗。
    unmasked: bool,
    editor: Editor,
    layers: Layers,
    /// 选择了标注工具：选区内的按下交给编辑器；否则为调整选区模式。
    annotating: bool,
    /// 文字输入框所在的浮层与输入状态。
    /// 文字输入框：所在浮层、所属文字草稿编号（TextDraft::id）与输入状态。
    text_input: Option<(usize, u64, Entity<TextareaState>)>,
    picker: Picker,
    /// 最近一次成功导出的选区（R 恢复；设置“沿用上次选区”时打开即预选）与当前显示器布局键。
    recent: Option<RecentSelection>,
    layout_key: String,
    /// 由“截图识字”快捷键发起：框选完成后直接识别，不执行“截图后动作”。
    purpose: Option<RecognitionMode>,
    /// 工具栏下方的进行中提示（截图翻译时显示进度）；与编辑器错误分开。
    notice: Option<String>,
    /// 录屏框选：工具栏换成录制选项与“开始录屏”，框选完成不执行“截图后动作”。
    recording: bool,
    /// 录制偏好（格式、帧率、倒计时、光标、键鼠、声音），修改即保存。
    record: snap_core::recording::preferences::Preferences,
    /// 截图时的顶层窗口（录屏“整个窗口”来源）；选区与其边界一致时可选。
    window_targets: Vec<crate::recording::WindowTarget>,
    /// 本次录屏选择录制整个窗口（不保存为偏好）。
    record_window: bool,
    /// 已识别的顶层窗口及原生句柄（“画中画”只接受这些窗口）与截图是否含光标。
    natives: Vec<(Rect, snap_core::capture::NativeWindow)>,
    include_cursor: bool,
    /// 截图时的顶层窗口及其进程名、标题（文件名变量），最上层在前。
    sources: Vec<(Rect, snap_core::export::Source)>,
    /// 工具栏被拖动后的偏移（逻辑像素；双击工具栏恢复位置），与拖动起点。
    toolbar_offset: (f32, f32),
    toolbar_drag: Option<(Point<Pixels>, (f32, f32))>,
    /// 按住 Space 时为真：暂时隐藏模式条、提示、工具栏、尺寸标签与放大镜，露出并可操作被它们挡住的画面。
    peek: bool,
    /// 位置与尺寸输入条（单击选区尺寸标签打开）。
    size_editor: Option<SizeEditor>,
    /// 比例锁定、尺寸条单位与尺寸预设（`capture-size.json`），修改即保存。
    sizing: sizing::Sizing,
    /// 框选方式；不规则选区的形状与其外接矩形（选区被替换后自动失效，见 `active_shape`）。
    shape_mode: ShapeMode,
    shape: Option<(Rect, Shape)>,
    /// 正在画的自由轨迹或折线顶点（截图物理像素），折线最后一段跟随光标。
    trace: Vec<(f64, f64)>,
    trace_cursor: Option<(f64, f64)>,
    /// 多窗口截图拖动中的矩形预览。
    adding: Option<Rect>,
    /// 折线刚在按下时闭合：松开时执行“截图后动作”。
    closed: bool,
}

/// 位置与尺寸输入条：所在浮层与 X、Y、宽、高四个输入框（数值为尺寸条当前单位）。
/// 输入框属于该浮层窗口，浮层关闭或选区被别的操作替换时随之丢弃。
struct SizeEditor {
    owner: usize,
    fields: [Entity<InputState>; 4],
}

/// 框选完成后要执行的“截图后动作”；录屏框选与回放的截图不执行。
fn after_action(s: &Session, cx: &App) -> Option<String> {
    if s.recording || history::position(cx).is_some() {
        return None;
    }
    s.selection.map(|_| match s.purpose {
        Some(RecognitionMode::Ocr) => "ocr".to_owned(),
        Some(RecognitionMode::Translate) => "translate".to_owned(),
        Some(RecognitionMode::Qr) => "qr".to_owned(),
        None => s.after.clone(),
    })
}

/// 在后台线程栅格化文字/序号/滤镜，完成后写回编辑器。
fn run_job(cx: &mut App, session: Entity<Session>, job: Job) {
    let image = session.read(cx).image.clone();
    cx.spawn(async move |cx| {
        let result = cx
            .background_executor()
            .spawn({
                let job = job.clone();
                async move { job.run(&image, annotate::user_font()) }
            })
            .await;
        if let Err(error) = &result {
            crate::logging::event("gpui.annotation_raster_failed").message(&error).warn();
        }
        cx.update(|cx| {
            session.update(cx, |s, cx| {
                s.editor.complete(job, result);
                s.sync();
                cx.notify();
            });
            flush(&session, None, cx);
        });
    })
    .detach();
}

/// 释放被替换的预览图层纹理。在某个窗口的事件处理中调用时必须传入该窗口（它此时不在应用的窗口表里）。
fn flush(session: &Entity<Session>, window: Option<&mut Window>, cx: &mut App) {
    let retired = session.update(cx, |s, _| s.layers.take_retired());
    match window {
        Some(window) => {
            for image in retired {
                cx.drop_image(image, Some(&mut *window));
            }
        }
        None => {
            for image in retired {
                cx.drop_image(image, None);
            }
        }
    }
}

#[derive(Default)]
struct CaptureState {
    session: Option<Entity<Session>>,
    /// 倒计时或后台拍屏中：此时再次触发截图视为取消（倒计时）或忽略（拍屏）。
    starting: bool,
    /// 延时截图倒计时中的取消句柄。
    countdown: Option<crate::countdown::Countdown>,
    /// 浮层被系统或用户从外部关掉（Alt+F4、显示器断开等）时结束会话；首次打开浮层时注册，常驻。
    closed_watch: Option<Subscription>,
}
impl Global for CaptureState {}

/// 刚隐藏自己的窗口后、拍屏前等桌面合成去掉它们。Windows 先让出一帧（录屏窗口经消息异步隐藏），
/// 再等两次合成；确认不了时（其他平台、合成器不可用）按 `fallback` 固定等待。
pub(crate) async fn settle(cx: &mut AsyncApp, fallback: Duration) {
    let started = Instant::now();
    let frame = Duration::from_millis(16);
    cx.background_executor().timer(frame).await;
    let composed = cx.background_executor().spawn(async { crate::native::wait_for_composition(2) }).await;
    if !composed {
        cx.background_executor().timer(fallback.saturating_sub(frame)).await;
    }
    log::info!("event=gpui.capture_settled composed={composed} elapsed_ms={}", started.elapsed().as_millis());
}

/// 是否已有截图会话（准备中或浮层已显示）。
pub fn active(cx: &App) -> bool {
    cx.try_global::<CaptureState>()
        .is_some_and(|state| state.starting || state.session.is_some())
}

/// 开始截图。`delay` 用于等托盘菜单等短暂界面消失；设置中的截图延时显示倒计时，期间可取消。
pub fn start(cx: &mut App, settings: &Settings, delay: Duration, purpose: Option<RecognitionMode>) {
    begin(cx, settings, delay, purpose, false);
}

/// 录屏框选：与截图共用浮层，确认后交给 `recording`（不使用截图延时，也不预选上次选区）。
pub fn start_recording(cx: &mut App, settings: &Settings) {
    begin(cx, settings, Duration::ZERO, None, true);
}

fn begin(cx: &mut App, settings: &Settings, delay: Duration, purpose: Option<RecognitionMode>, recording: bool) {
    if active(cx) {
        log::info!("event=gpui.capture_ignored reason=active");
        return;
    }
    // 录屏中允许截图（拍屏前隐藏录屏窗口，见下）；录屏框选本身不能叠加在进行中的录屏上。
    if recording && crate::recording::active(cx) {
        log::info!("event=gpui.capture_ignored reason=recording");
        return;
    }
    // 滚动截图占用屏幕期间不截图（截图键在滚动截图中表示完成，由 shell 先行处理）。
    if crate::scroll::active(cx) {
        log::info!("event=gpui.capture_ignored reason=scroll");
        return;
    }
    // macOS 未授权“屏幕录制”时系统只返回壁纸和本应用窗口，浮层会是一片黑；先拒绝并引导授权。
    // 首次调用会弹出系统授权框；已拒绝或授权记录失效（ad-hoc 签名的应用更新后常见）时打开设置的系统权限卡片。
    #[cfg(target_os = "macos")]
    if !snap_core::macos::screen_capture_granted() {
        log::warn!("event=gpui.capture_refused reason=screen_capture_permission");
        if !snap_core::macos::request_screen_capture() {
            crate::settings_window::open_permissions(cx);
        }
        return;
    }
    cx.default_global::<CaptureState>().starting = true;
    // 截图识字、截图翻译，或“截图后动作”设为识字 / 翻译：框选完必然要识别，趁框选先加载引擎。
    let recognizes = match purpose {
        Some(mode) => mode != RecognitionMode::Qr,
        None => !recording && matches!(settings.screenshot_after.as_str(), "ocr" | "translate"),
    };
    if recognizes {
        crate::recognition::prewarm(cx);
    }
    let include_cursor = settings.screenshot_cursor;
    let snap = settings.screenshot_snap;
    let export = settings.export.clone();
    let after = settings.screenshot_after.clone();
    let reuse_last = settings.screenshot_reuse_last;
    let language = settings.appearance.language.clone();
    let seconds = settings.delay_seconds;
    let hint = snap_core::i18n::for_language(&language, "再次按截图快捷键取消").to_owned();
    cx.spawn(async move |cx| {
        if !delay.is_zero() {
            cx.background_executor().timer(delay).await;
        }
        if seconds > 0 {
            let elapsed = crate::countdown::run(cx, seconds, hint, |cx, countdown| {
                cx.default_global::<CaptureState>().countdown = Some(countdown);
            })
            .await;
            let proceed = cx.update(|cx| {
                let state = cx.default_global::<CaptureState>();
                state.countdown = None;
                if !elapsed {
                    state.starting = false;
                }
                elapsed
            });
            if !proceed {
                return;
            }
        }
        // 展开中的暂存架、录屏中的红框与控制条、“已保存”提示先临时收起，等桌面合成去掉它们再拍屏；会话结束后恢复。
        let hidden = cx.update(|cx| {
            let shelf = crate::shelf::suspend(cx);
            let recording = crate::recording::set_overlays_visible(cx, false);
            let toast = crate::toast::dismiss(cx);
            shelf || recording || toast
        });
        if hidden {
            settle(cx, Duration::from_millis(120)).await;
        }
        let sid = snap_core::diagnostics::report::begin("cap");
        let started = Instant::now();
        let result = cx
            .background_executor()
            .spawn(async move { grab(include_cursor, snap) })
            .await;
        let capture_ms = started.elapsed().as_millis();
        let deferred = cx.update(|cx| {
            cx.global_mut::<CaptureState>().starting = false;
            match result {
                Ok(mut grabbed) => {
                    let pending = grabbed.pending;
                    log::info!(
                        "event=gpui.capture_ready sid={} width={} height={} displays={} targets={} capture_ms={capture_ms}",
                        sid.id(),
                        grabbed.image.width(),
                        grabbed.image.height(),
                        grabbed.displays.len(),
                        grabbed.targets.len()
                    );
                    // 截图同时作正片叠底预览的底图（标注与截图同一套坐标）。
                    let image = Arc::new(grabbed.image);
                    let layers = Layers::with_backdrop(image.clone());
                    let session = cx.new(|_| Session {
                        sid,
                        image,
                        origin: grabbed.origin,
                        displays: grabbed.displays,
                        targets: grabbed.targets,
                        selection: None,
                        sources: grabbed.sources,
                        shape_mode: ShapeMode::Rect,
                        shape: None,
                        trace: Vec::new(),
                        trace_cursor: None,
                        adding: None,
                        closed: false,
                        hover: None,
                        levels: Vec::new(),
                        level: 0,
                        wheel: 0.0,
                        level_manual: None,
                        probe: grabbed.probe.take().map(Arc::new),
                        probe_seq: 0,
                        regions: None,
                        drag: None,
                        export,
                        after,
                        language,
                        windows: Vec::new(),
                        busy: false,
                        unmasked: false,
                        editor: Editor::new(ImageBounds { x: 0.0, y: 0.0, width: 0.0, height: 0.0 }, Vec::new()),
                        layers,
                        annotating: false,
                        text_input: None,
                        picker: Picker::default(),
                        recent: None,
                        layout_key: String::new(),
                        purpose,
                        notice: None,
                        recording,
                        record: crate::recording::preferences(),
                        window_targets: grabbed.windows,
                        record_window: false,
                        natives: grabbed.natives,
                        include_cursor: grabbed.include_cursor,
                        toolbar_offset: (0.0, 0.0),
                        toolbar_drag: None,
                        peek: false,
                        size_editor: None,
                        sizing: sizing::default_path().map(|path| sizing::load(&path)).unwrap_or_default(),
                    });
                    session.update(cx, |s, _| {
                        s.layout_key = recent::layout_key(&s.displays);
                        s.recent = recent::default_path().and_then(|path| recent::load(&path));
                        if reuse_last && purpose.is_none() && !recording {
                            s.selection = recent::restore(s.recent.as_ref(), s.image.width(), s.image.height(), &s.layout_key);
                        }
                    });
                    session.update(cx, |s, _| s.sync());
                    history::reset(cx);
                    cx.global_mut::<CaptureState>().session = Some(session.clone());
                    open_overlays(cx, &session);
                    log::info!(
                        "event=gpui.overlay_shown total_ms={}",
                        started.elapsed().as_millis()
                    );
                    pending.then_some(session)
                }
                Err(error) => {
                    // 失败时记录当前显示器布局与截图选项，排查换屏、改缩放或授权失效。
                    crate::logging::event("gpui.capture_failed")
                        .sid(sid.id())
                        .field("include_cursor", include_cursor)
                        .field("snap", snap)
                        .field("capture_ms", capture_ms)
                        .field("layout", snap_core::diagnostics::environment::layout_summary())
                        .message(&error)
                        .error();
                    crate::shelf::resume(cx);
                    crate::recording::set_overlays_visible(cx, true);
                    None
                }
            }
        });
        if let Some(session) = deferred {
            complete_windows(cx, session).await;
        }
    })
    .detach();
}

/// 显示器布局摘要：`0:0,0,2560x1440@1.5*;1:2560,0,1920x1080@1`（物理像素，`*` 为主屏）。
fn layout(displays: &[Display]) -> String {
    displays
        .iter()
        .enumerate()
        .map(|(i, d)| format!("{i}:{},{},{}x{}@{}{}", d.x, d.y, d.width, d.height, d.scale, if d.primary { "*" } else { "" }))
        .collect::<Vec<_>>()
        .join(";")
}

/// 选区摘要 `x,y,宽x高`（截图物理像素）。
fn rect_text(rect: Rect) -> String {
    format!("{},{},{}x{}", rect.x, rect.y, rect.width, rect.height)
}

/// 截图里某屏的画面转为 GPUI 需要的 BGRA 帧。
fn display_frame(image: &RgbaImage, region: Rect) -> Arc<RenderImage> {
    let mut frame =
        image::imageops::crop_imm(image, region.x, region.y, region.width, region.height).to_image();
    for pixel in frame.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![image::Frame::new(frame)]))
}

/// 每屏一个浮层。GPUI 的显示器边界是“物理像素 ÷ 该屏缩放”的逻辑坐标，据此匹配截图里的显示器；
/// 匹配不到时按同样规则自行换算，不指定显示器。
fn open_overlays(cx: &mut App, session: &Entity<Session>) {
    let (displays, regions, image, sid) = {
        let s = session.read(cx);
        let regions: Vec<_> = (0..s.displays.len()).map(|i| s.region(i)).collect();
        (s.displays.clone(), regions, s.image.clone(), s.sid.id().to_string())
    };
    let platform_displays = cx.displays();
    let mut handles: Vec<AnyWindowHandle> = Vec::new();
    for (index, display) in displays.iter().enumerate() {
        let scale = display.scale as f32;
        let logical = Bounds::new(
            point(px(display.x as f32 / scale), px(display.y as f32 / scale)),
            size(px(display.width as f32 / scale), px(display.height as f32 / scale)),
        );
        let matched = match_display(&platform_displays, logical);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(
                matched.map(|d| d.bounds()).unwrap_or(logical),
            )),
            display_id: matched.map(|d| d.id()),
            titlebar: None,
            focus: true,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            // 与原型一致：透明背景的 PopUp 窗口走 DirectComposition 合成，冻结画面铺满后与不透明无异。
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        };
        let frame = display_frame(&image, regions[index]);
        let shared = session.clone();
        // 录屏中截图：浮层不进入录像，录下来的仍是实际桌面。
        let exclude = crate::recording::active(cx);
        match cx.open_window(options, |window, cx| {
            // 复制、保存等完成后浮层立即消失，不淡出。
            crate::native::disable_transitions(window);
            if exclude {
                if let Err(error) = crate::native::exclude_from_capture(window) {
                    crate::logging::event("gpui.overlay_exclude_failed").sid(&sid).field("display", index).message(&error).warn();
                }
            }
            cx.new(|cx| Overlay::new(shared, index, frame, cx))
        }) {
            Ok(handle) => {
                let rect = (display.x, display.y, display.width, display.height);
                let _ = handle.update(cx, |_, window, _| {
                    crate::logging::log_gpu_once(window);
                    crate::native::cover_display(window, rect, display.scale)
                });
                handles.push(handle.into());
            }
            Err(error) => crate::logging::event("gpui.overlay_failed")
                .sid(&sid)
                .field("display", index)
                .field("bounds", format!("{},{},{}x{}@{}", display.x, display.y, display.width, display.height, display.scale))
                .field("matched", matched.is_some())
                .field("platform_displays", platform_displays.len())
                .message(&error)
                .error(),
        }
    }
    // 一个浮层都没打开时会话无处可操作，却仍算“截图中”：快捷键只会取消一个看不见的会话，
    // 导入配置、安装更新等也会被拒绝。直接结束会话（issue #71）。
    if handles.is_empty() {
        crate::logging::event("gpui.capture_aborted").sid(&sid).field("reason", "no_overlay").field("layout", layout(&displays)).error();
        finish(cx);
        return;
    }
    // focus: true 只在本进程已是前台时生效；从命令行转交、或保存对话框关闭后系统把焦点还给了
    // 原来的应用，浮层就收不到 Esc / 回车 / Ctrl+S。主动激活一个浮层（所有浮层共享会话，激活哪个都行）。
    if let Some(first) = handles.first() {
        let _ = first.update(cx, |_, window, _| window.activate_window());
    }
    session.update(cx, |s, _| s.windows = handles);
    watch_closed(cx);
}

/// 浮层窗口被外部关掉时结束会话。自己关闭浮层（`close_overlays`）会先把句柄从 `windows` 取走，
/// 因此这里仍能在 `windows` 中找到的窗口，一定不是本模块关闭的；剩下的浮层随会话一起关闭。
fn watch_closed(cx: &mut App) {
    if cx.default_global::<CaptureState>().closed_watch.is_some() {
        return;
    }
    let subscription = cx.on_window_closed(|cx, closed| {
        let Some(session) = current(cx) else {
            return;
        };
        if session.read(cx).windows.iter().any(|handle| handle.window_id() == closed) {
            log::warn!("event=gpui.capture_aborted reason=overlay_closed");
            // 回调在窗口移除流程中执行，结束会话延后到当前更新完成。
            cx.defer(finish);
        }
    });
    cx.global_mut::<CaptureState>().closed_watch = Some(subscription);
}

/// 截图显示器对应的 GPUI 显示器（录屏红框与控制条定位）。
pub fn matched_display(cx: &App, display: &Display) -> Option<std::rc::Rc<dyn PlatformDisplay>> {
    let scale = display.scale as f32;
    let logical = Bounds::new(
        point(px(display.x as f32 / scale), px(display.y as f32 / scale)),
        size(px(display.width as f32 / scale), px(display.height as f32 / scale)),
    );
    match_display(&cx.displays(), logical).cloned()
}

/// 按逻辑边界（物理像素 ÷ 该屏缩放）找到对应的 GPUI 显示器。
fn match_display(
    displays: &[std::rc::Rc<dyn PlatformDisplay>],
    logical: Bounds<Pixels>,
) -> Option<&std::rc::Rc<dyn PlatformDisplay>> {
    let near = |a: Pixels, b: Pixels| (f32::from(a) - f32::from(b)).abs() <= 2.0;
    displays.iter().find(|candidate| {
        let bounds = candidate.bounds();
        near(bounds.origin.x, logical.origin.x)
            && near(bounds.origin.y, logical.origin.y)
            && near(bounds.size.width, logical.size.width)
            && near(bounds.size.height, logical.size.height)
    })
}

/// 关闭全部浮层。延后到当前事件处理结束再执行：正在分发事件的窗口此时不能被 update。
fn close_overlays(cx: &mut App, session: &Entity<Session>) {
    let handles = session.update(cx, |s, _| std::mem::take(&mut s.windows));
    cx.defer(move |cx| {
        for handle in handles {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    });
}

/// 记住成功导出的选区（复制、保存、贴图）；写入失败只记日志。
fn remember(cx: &mut App) {
    let Some(session) = current(cx) else {
        return;
    };
    history::remember(cx, &session);
    let s = session.read(cx);
    let (Some(rect), Some(path)) = (s.selection, recent::default_path()) else {
        return;
    };
    if let Err(error) = recent::save(&path, rect, s.image.width(), s.image.height(), s.layout_key.clone()) {
        crate::logging::event("gpui.recent_selection_save_failed").message(&error).warn();
    }
}

/// 结束会话：关闭浮层并释放冻结画面。
fn finish(cx: &mut App) {
    let Some(session) = cx.global_mut::<CaptureState>().session.take() else {
        return;
    };
    close_overlays(cx, &session);
    history::reset(cx);
    crate::shelf::resume(cx);
    // 录屏中截图结束：重新显示录屏红框与控制条。
    crate::recording::set_overlays_visible(cx, true);
    // 等浮层窗口销毁、截图历史压缩完成后再归还空闲堆页；期间又开了新截图就跳过。
    if cfg!(target_os = "macos") {
        cx.spawn(async move |cx| {
            cx.background_executor().timer(Duration::from_secs(3)).await;
            let idle = cx.update(|cx| current(cx).is_none());
            if idle {
                cx.background_executor().spawn(async { crate::native::release_free_memory() }).await;
            }
        })
        .detach();
    }
}

/// 选择光标所在的整个屏幕（Ctrl/⌘+A 或工具栏）；已有标注时选区固定。
fn select_screen(cx: &mut App, _owner: isize) {
    if let Some(session) = current(cx) {
        session.update(cx, |s, cx| {
            if s.selection_locked() || s.busy {
                return;
            }
            let index = s.picker.at.map_or(0, |(owner, _, _)| owner).min(s.displays.len().saturating_sub(1));
            s.selection = Some(s.region(index));
            s.drop_size_editor();
            s.hover = None;
            s.drag = None;
            s.sync();
            cx.notify();
        });
    }
}

/// 选区正好是已识别窗口时的原生句柄（选中的吸附目标是窗口时才显示“画中画”）。
fn selected_native(s: &Session) -> Option<(Rect, snap_core::capture::NativeWindow)> {
    let selection = s.selection?;
    s.natives.iter().find(|(rect, _)| snap_core::capture::same_bounds(*rect, selection)).cloned()
}

/// 画中画的来源：选区正好是已识别窗口时跟随窗口（被遮挡也能显示）；否则在支持的平台上，
/// 矩形选区整个落在一块显示器内时显示这块屏幕区域。异形选区和跨屏选区没有画中画。
fn live_source(s: &Session) -> Option<snap_core::capture::LiveSource> {
    if let Some((_, native)) = selected_native(s) {
        return Some(snap_core::capture::LiveSource::Window(native));
    }
    if !snap_core::capture::live_region_supported() || s.active_shape().is_some() {
        return None;
    }
    let rect = s.selection?;
    if rect.width < 2 || rect.height < 2 {
        return None;
    }
    // 选区坐标相对截图原点，换算成全局物理像素再与各显示器比较。
    let (x, y) = (s.origin.0 + rect.x as i32, s.origin.1 + rect.y as i32);
    let (right, bottom) = (i64::from(x) + i64::from(rect.width), i64::from(y) + i64::from(rect.height));
    let display = s.displays.iter().find(|d| {
        x >= d.x && y >= d.y && right <= i64::from(d.x) + i64::from(d.width) && bottom <= i64::from(d.y) + i64::from(d.height)
    })?;
    Some(snap_core::capture::LiveSource::Region { x, y, width: rect.width, height: rect.height, scale: display.scale })
}

/// 清空标注并重新框选。
fn reselect(cx: &mut App, _owner: isize) {
    let Some(session) = current(cx) else {
        return;
    };
    session.update(cx, |s, cx| {
        if s.busy {
            return;
        }
        s.editor.reset(Vec::new());
        s.annotating = false;
        s.text_input = None;
        s.selection = None;
        s.drop_size_editor();
        s.drag = None;
        s.layers.clear();
        s.sync();
        cx.notify();
    });
    flush(&session, None, cx);
}

/// 截图中按录屏快捷键或点“录屏”：工具栏切换为录制选项。
pub fn enter_recording(cx: &mut App) {
    if let Some(session) = current(cx) {
        session.update(cx, |s, cx| {
            s.recording = true;
            s.purpose = None;
            cx.notify();
        });
    }
}

/// 修改录制偏好并保存。
fn set_record(session: &Entity<Session>, cx: &mut App, change: impl FnOnce(&mut snap_core::recording::preferences::Preferences)) {
    session.update(cx, |s, cx| {
        change(&mut s.record);
        crate::recording::save_preferences(&s.record);
        cx.notify();
    });
}

/// 开始录屏：后台准备编码器与采集，成功后收起浮层交给录屏控制条（暂存架保持收起，录屏结束再恢复）；
/// 失败时浮层保留并在工具栏下显示原因。
fn record(cx: &mut App, _owner: isize) {
    // 录屏中打开的截图会话不能再开始第二段录屏。
    if crate::recording::active(cx) {
        if let Some(session) = current(cx) {
            session.update(cx, |s, cx| {
                s.editor.error = Some("正在录屏，请先结束当前录屏。".into());
                cx.notify();
            });
        }
        return;
    }
    let Some((session, _, rect, shapes, _)) = begin_export(cx) else {
        return;
    };
    let request = {
        let s = session.read(cx);
        crate::recording::Request {
            rect,
            origin: s.origin,
            displays: s.displays.clone(),
            window: s.record_window.then(|| s.selected_window()).flatten(),
            shapes,
            preferences: s.record,
            language: s.language.clone(),
        }
    };
    cx.spawn(async move |cx| {
        let prepared = crate::recording::prepare(cx, request).await;
        cx.update(|cx| match prepared {
            Ok(prepared) => {
                if let Some(session) = cx.global_mut::<CaptureState>().session.take() {
                    close_overlays(cx, &session);
                }
                crate::recording::launch(cx, prepared);
            }
            Err(error) => session.update(cx, |s, cx| {
                s.busy = false;
                s.editor.error = Some(error);
                cx.notify();
            }),
        });
    })
    .detach();
}

/// 滚动截图：以选区为首帧开始采集，成功后收起浮层（暂存架保持收起，结束后恢复）；
/// 已有标注时不可用（滚动截图只输出拼接结果）。失败时浮层保留并显示原因。
fn scroll(cx: &mut App, _owner: isize) {
    let Some(session) = current(cx) else {
        return;
    };
    let request = {
        let s = session.read(cx);
        if s.busy || s.editor.pending || s.editor.text.is_some() {
            return;
        }
        if !s.editor.shapes().is_empty() {
            session.update(cx, |s, cx| {
                s.editor.error = Some("滚动截图不包含标注，请先清除标注。".into());
                cx.notify();
            });
            return;
        }
        let Some(rect) = s.selection else {
            return;
        };
        crate::scroll::Request {
            image: s.image.clone(),
            rect,
            origin: s.origin,
            displays: s.displays.clone(),
            language: s.language.clone(),
        }
    };
    match crate::scroll::start(cx, request) {
        Ok(()) => {
            if let Some(session) = cx.global_mut::<CaptureState>().session.take() {
                close_overlays(cx, &session);
            }
        }
        Err(error) => session.update(cx, |s, cx| {
            s.editor.error = Some(error);
            cx.notify();
        }),
    }
}

pub fn cancel(cx: &mut App) {
    // 倒计时中：只设置取消标志，由倒计时任务关闭提示窗并结束流程。
    if let Some(countdown) = cx.try_global::<CaptureState>().and_then(|s| s.countdown.clone()) {
        countdown.cancel();
        return;
    }
    if cx.try_global::<CaptureState>().is_some_and(|s| s.session.is_some()) {
        log::info!("event=gpui.capture_cancelled");
        finish(cx);
    }
}

fn current(cx: &App) -> Option<Entity<Session>> {
    cx.try_global::<CaptureState>()?.session.clone()
}

/// 单个显示器上的浮层视图。
struct Overlay {
    session: Entity<Session>,
    index: usize,
    frame: Arc<RenderImage>,
    focus: FocusHandle,
    focused: bool,
    _observe: Subscription,
}

impl Overlay {
    fn new(session: Entity<Session>, index: usize, frame: Arc<RenderImage>, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&session, |_, _, cx| cx.notify());
        Self { session, index, frame, focus: cx.focus_handle(), focused: false, _observe: observe }
    }

    fn scale(&self, cx: &App) -> f32 {
        self.session.read(cx).displays[self.index].scale as f32
    }

    /// 窗口内逻辑坐标 → 截图物理像素。
    fn to_image(&self, position: Point<Pixels>, cx: &App) -> selection::Point {
        let p = self.to_point(position, cx);
        (p.x.round() as i64, p.y.round() as i64)
    }

    /// 窗口内逻辑坐标 → 截图物理像素（浮点，供标注使用）。
    fn to_point(&self, position: Point<Pixels>, cx: &App) -> ImagePoint {
        let s = self.session.read(cx);
        let region = s.region(self.index);
        let scale = s.displays[self.index].scale;
        ImagePoint {
            x: f64::from(region.x) + f64::from(f32::from(position.x)) * scale,
            y: f64::from(region.y) + f64::from(f32::from(position.y)) * scale,
        }
    }

    /// 编辑器状态变化后：释放旧纹理，按需创建或移除文字输入框。
    fn after_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        flush(&self.session, Some(window), cx);
        let (wanted, has) = {
            let s = self.session.read(cx);
            (
                s.editor.text.as_ref().map(|t| (t.id, t.shape.text.clone().unwrap_or_default())),
                s.text_input.as_ref().map(|(_, id, _)| *id),
            )
        };
        // 文字提交后要等栅格化完成才结束草稿，期间输入框不会被移除；
        // 因此按草稿编号判断，下一段文字总是换一个新的空输入框，而不是沿用上一段的内容。
        match (wanted, has) {
            (Some((id, value)), has) if has != Some(id) => {
                let state = cx.new(|cx| {
                    let mut state = TextareaState::new(window, cx);
                    state.set_auto_grow(1, 20, cx);
                    state.set_value(value, window, cx);
                    state
                });
                state.update(cx, |state, cx| state.focus(window, cx));
                // 输入框在按下鼠标时创建；阻止 GPUI 随后把焦点交还给浮层，否则还要再点一次输入框才能打字。
                window.prevent_default();
                let index = self.index;
                self.session.update(cx, |s, _| s.text_input = Some((index, id, state)));
            }
            (None, Some(_)) => {
                self.session.update(cx, |s, _| s.text_input = None);
                window.focus(&self.focus, cx);
            }
            _ => {}
        }
    }

    fn run(&self, job: Option<Job>, cx: &mut App) {
        if let Some(job) = job {
            run_job(cx, self.session.clone(), job);
        }
    }

    /// 完成文字输入：读取输入框内容交给编辑器栅格化。
    fn commit_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self
            .session
            .read(cx)
            .text_input
            .as_ref()
            .map(|(_, _, state)| state.read(cx).value().to_string())
            .unwrap_or_default();
        let job = self.session.update(cx, |s, cx| {
            let job = s.editor.finish_text(&value);
            s.sync();
            cx.notify();
            job
        });
        self.run(job, cx);
        self.after_edit(window, cx);
    }
}

#[cfg(test)]
mod tests {
    // 不用 `super::*`：其中的 `gpui_kit::*` 带有 GPUI 自己的 `test` 宏，会遮住标准的 `#[test]`。
    use super::{size_panel_origin, size_panel_size, SIZE_PANEL_HEIGHT};
    use gpui_kit::{point, px, size, Bounds};

    #[test]
    fn size_panel_goes_above_then_below_avoiding_the_toolbar_then_inside() {
        let panel = size_panel_size(5);
        assert_eq!(panel.height, px(SIZE_PANEL_HEIGHT));
        let screen = size(px(1920.0), px(1080.0));
        // 上方放得下：贴在选区上方。
        let low = Bounds::new(point(px(200.0), px(300.0)), size(px(800.0), px(300.0)));
        assert_eq!(size_panel_origin(low, screen, panel, None), point(px(200.0), px(300.0 - 6.0 - SIZE_PANEL_HEIGHT)));
        // 上方放不下，选区下方被工具栏占着：排到工具栏下面。
        let tall = Bounds::new(point(px(20.0), px(90.0)), size(px(1000.0), px(667.0)));
        let toolbar = Bounds::new(point(px(260.0), px(763.0)), size(px(760.0), px(40.0)));
        assert_eq!(size_panel_origin(tall, screen, panel, Some(toolbar)), point(px(20.0), px(809.0)));
        // 哪里都放不下：放进选区内左上角。
        let short = size(px(1920.0), px(856.0));
        assert_eq!(size_panel_origin(tall, short, panel, Some(toolbar)), point(px(20.0), px(96.0)));
        // 靠近右边缘：向左收回屏幕内。
        let right = Bounds::new(point(px(1700.0), px(500.0)), size(px(200.0), px(200.0)));
        assert_eq!(size_panel_origin(right, screen, panel, None).x, px(1920.0 - 4.0) - panel.width);
    }
}
