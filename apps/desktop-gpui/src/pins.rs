//! 贴图窗口：透明、置顶、不进任务栏的 PopUp 窗口，显示一张图片。
//!
//! 来源：截图选区（原位贴图，图片首像素对准选区）、剪贴板（图片、文件路径、文字，居中显示），
//! 以及剪贴板历史、暂存架和主界面“贴图”页的“打开图片贴图”（[`open_file`]）。
//! 操作：拖动移动、滚轮/±键缩放（10% 步进）、右键菜单（复制、保存、置顶、锁定、鼠标穿透、
//! 变换、不透明度、关闭）、双击图片关闭、Ctrl+C / Ctrl+S / Ctrl+W / Esc、Ctrl+Alt+P 切换穿透。
//! 鼠标穿透后窗口收不到点击，由全局贴图快捷键或托盘“贴图”恢复。
//!
//! 尺寸见 `snap_core::pins::PinLayout`：缩放 1 表示一图像像素对应一物理像素，
//! 窗口只包住图片（不留透明边距）；右键菜单是独立的弹出窗口，不撑大贴图窗口。
//! 像素预算、变换、文字排版同样来自 core。识别文字/二维码/翻译图片打开独立结果窗口（`recognition.rs`）。
//! 按住 Ctrl（macOS 为 ⌥）拖动把内容拖到其他应用：文字贴图拖出文字，其余拖出合成后的 PNG。
//! Windows 用 core 的 OLE 拖拽（`snap_core::drag`）；macOS 与 Linux Wayland 用元素拖拽（`drag_out.rs`），
//! X11 后端不支持拖到窗口外。
//! 剪贴板富文本（CF_HTML）由 core 的白名单排版器转成图片（旧版用 WebView 排版，效果略有差异）。
//!
//! 标注：空格（或右键菜单“显示工具栏”）在图片下方展开工具栏，窗口随之加高、加宽；选择标注工具后
//! 图片上的按下交给编辑器（`annotate.rs`），“移动贴图”按钮回到拖动窗口。标注坐标为贴图图像像素，
//! 复制/保存时合成到底图副本，不改变可编辑对象；旋转/翻转用 core `transform_annotations` 随图变换，
//! “恢复原图”恢复贴图创建时的标注。
//!
//! 选择文字：`T`、工具栏或右键菜单进入。用设置中所选的 OCR 引擎识别底图（不含标注），
//! 把逐行识别框铺成一层不可见的文字层（core `recognition::text_layer`），像网页一样拖选、
//! 双击取词、三击取行、Ctrl/⌘+A 全选、Ctrl/⌘+C 复制文字、`H` 把选区转成荧光笔标注；Esc 退出。
//! 文字层按底图版本缓存，旋转、翻转等变换后作废并按新图重新识别，不推算旧坐标。
//! 坐标与标注相同用图像像素，绘制时随缩放与 DPI 换算，因此缩放后选区仍贴合文字。
use crate::annotate::{self, Action, Editor, Job, Layers, Tool, ToolbarProps};
use gpui_kit::{
    component::input::{Textarea, TextareaState},
    *,
};
use image::RgbaImage;
use snap_core::{
    annotations::{Annotation, Point as ImagePoint, edit::Bounds as ImageBounds},
    capture::LiveSource,
    pins::{self as core_pins, PinAppearance, PinLayout, PinShadow, Transform},
    recognition::{
        ocr::OcrResult,
        text_layer::{self, Selection, TextLayer, Unavailable},
    },
    settings::{ExportSettings, Language},
};
use std::{sync::Arc, time::Duration};

#[path = "pins_live.rs"]
mod live;
#[path = "pins_menu.rs"]
mod menu;
#[path = "pins_toolbar.rs"]
mod toolbar;
#[path = "pins_text.rs"]
mod text;
#[path = "pins_input.rs"]
mod input;
#[path = "pins_view.rs"]
mod view;
// 逐个导入：通配导入会与 `gpui_kit::*` 里的同名项产生歧义。
use live::live_mirror;
use menu::Item;
use text::{TEXT_CURSOR_ICON, TEXT_SELECTION};
use input::PinDrag;

/// 贴图位置：原位（截图选区）或居中（剪贴板）。
pub enum Placement {
    /// `origin` 为图片首像素的全局物理坐标，`scale` 为所在屏缩放。
    Source { origin: (i32, i32), scale: f64, display: Option<DisplayId> },
    Centered,
    /// 从贴图历史恢复：回到关闭时的位置与缩放，不透明度与锁定一并恢复。
    Restored(core_pins::history::State),
}

/// 所有贴图窗口；窗口关闭后弱引用失效，访问时顺手清理。
#[derive(Default)]
struct Registry {
    pins: Vec<(AnyWindowHandle, WeakEntity<Pin>)>,
    /// 用户用“隐藏所有贴图 / 只显示此贴图”藏起来的贴图（与对话框期间的临时隐藏分开记录）。
    user_hidden: Vec<AnyWindowHandle>,
}
impl Global for Registry {}

fn alive(cx: &mut App) -> Vec<(AnyWindowHandle, Entity<Pin>)> {
    let registry = cx.default_global::<Registry>();
    registry.pins.retain(|(_, pin)| pin.upgrade().is_some());
    registry
        .pins
        .iter()
        .filter_map(|(handle, pin)| Some((*handle, pin.upgrade()?)))
        .collect()
}

/// Rust 侧常驻像素：原图 + 与原图不同的当前图 + 动图的逐帧画面。
fn retained(pin: &Pin) -> u64 {
    let pixels = |image: &RgbaImage| u64::from(image.width()) * u64::from(image.height());
    let frames = pin.animation.as_ref().map_or(0, |a| a.frames.len() as u64);
    pixels(&pin.original) * (1 + frames) + if Arc::ptr_eq(&pin.original, &pin.image) { 0 } else { pixels(&pin.image) }
}

/// 动态贴图（GIF、APNG、动画 WebP）的逐帧画面与播放状态。帧已转成 BGRA 直接交给 GPU，不再保留 RGBA；
/// 底图 `image` 是首帧，复制、保存、标注与识别都用它。旋转、翻转等变换只作用于底图，变换后动画停止、帧被释放。
struct Animation {
    frames: Vec<(Arc<RenderImage>, Duration)>,
    index: usize,
    playing: bool,
    /// 等待下一帧的计时任务；替换或丢弃即取消。
    _tick: Option<Task<()>>,
}

/// 在后台线程把解码出的帧转成 GPU 画面与显示时长。
fn animation_frames(frames: &[core_pins::content::AnimationFrame]) -> Vec<(Arc<RenderImage>, Duration)> {
    frames
        .iter()
        .map(|frame| (render_image(&frame.image), Duration::from_millis(u64::from(frame.delay_ms))))
        .collect()
}

fn log_memory(cx: &mut App, reason: &str) {
    let pins = alive(cx);
    let bytes: u64 = pins.iter().map(|(_, pin)| retained(pin.read(cx)) * 4).sum();
    log::info!("event=gpui.pins_memory reason={reason} count={} rgba_bytes={bytes}", pins.len());
}

/// 画中画：持续显示截图时选中的窗口。
///
/// - Windows：DWM 缩略图（`snap_core::capture::live`）直接把窗口画面画在图片区域上，不逐帧抓取；
///   底图只是最近一次快照。复制、保存、识别、标注、选择文字、图片处理前先抓一帧换上（[`Pin::refresh_live`]），
///   所得即所见。标注和选择文字要在画面上绘制，进入时先换上快照再暂停实时画面；有标注时不能恢复。
/// - macOS：ScreenCaptureKit 持续采集窗口或区域，后台约每秒 30 次取走新帧替换底图；
/// - Linux（X11）：在后台逐帧重抓窗口（约每秒 10 次）或屏幕区域（约每秒 30 次），替换贴图底图；
///   区域画面由 core 逐帧剔除本应用的窗口，需要合成管理器。
/// 逐帧替换底图的平台在选择文字时暂停更新，保证文字层与画面一致。
///
/// 窗口尺寸变化时没有标注就换成新尺寸；窗口关闭或旋转等处理后停止，保留最后一帧。
struct Mirror {
    /// 抓帧来源；可能持有 WGC 会话，贴图关闭时随之释放。
    source: Arc<std::sync::Mutex<snap_core::capture::Mirror>>,
    running: bool,
    failures: u32,
    /// 屏幕区域来源：逐帧抓取更快；贴图及其菜单、工具栏窗口都排除在屏幕采集之外。
    region: bool,
    /// Windows 的 DWM 缩略图；注册失败（如远程桌面关闭了合成）时为 None，退回逐帧重抓。
    #[cfg(windows)]
    thumbnail: Option<snap_core::capture::live::Thumbnail>,
    /// 源窗口上次的外框尺寸：变化时抓一帧，贴图按新尺寸重排。
    #[cfg(windows)]
    source_size: Option<(u32, u32)>,
    /// 刚为一次取像素操作换上了快照：该操作重新进入时不再抓取。
    fresh: bool,
    /// 正在为取像素操作抓快照：期间重复的操作直接忽略。
    refreshing: bool,
    /// 抓帧或状态查询循环；替换或丢弃即取消。
    _task: Option<Task<()>>,
}

/// BGRA 帧交给 GPU；原图 RGBA 仍保留用于导出和变换。
fn render_image(image: &RgbaImage) -> Arc<RenderImage> {
    let mut frame = image.clone();
    for pixel in frame.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![image::Frame::new(frame)]))
}

/// 正在退出：贴图随进程关闭，不记入“已关闭”历史（仍打开的贴图另存为“上次退出”）。
#[derive(Default)]
struct Quitting(bool);
impl Global for Quitting {}

/// 新建贴图。容量不足、窗口创建失败时返回错误，不留下半个窗口。
pub fn create(
    cx: &mut App,
    image: RgbaImage,
    annotations: Vec<Annotation>,
    placement: Placement,
    drag_text: Option<String>,
) -> Result<(), String> {
    create_with(cx, image, annotations, placement, drag_text, Vec::new(), None)
}

/// 画中画：`image` 为截图时的画面，创建后立即开始实时显示 `source`（一个窗口或一块屏幕区域）。
pub fn create_mirror(
    cx: &mut App,
    image: RgbaImage,
    annotations: Vec<Annotation>,
    placement: Placement,
    source: LiveSource,
) -> Result<(), String> {
    create_with(cx, image, annotations, placement, None, Vec::new(), Some(source))
}

/// 同 [`create`]；`frames` 至少两帧时为动态贴图，创建后即开始循环播放；`mirror` 为画中画的来源。
/// 动图帧与镜像的当前帧都计入贴图总容量。
fn create_with(
    cx: &mut App,
    image: RgbaImage,
    annotations: Vec<Annotation>,
    placement: Placement,
    drag_text: Option<String>,
    frames: Vec<(Arc<RenderImage>, Duration)>,
    mirror: Option<LiveSource>,
) -> Result<(), String> {
    snap_core::annotations::validate(&annotations, image.width(), image.height())?;
    let pins = alive(cx);
    let used: u64 = pins.iter().map(|(_, pin)| retained(pin.read(cx))).sum();
    let frames = if frames.len() >= 2 { frames } else { Vec::new() };
    // 镜像时当前帧与原图分开存放，按两份计入容量。
    let current = if mirror.is_some() { 1 } else { 0 };
    let extra = (frames.len() as u64 + current) * u64::from(image.width()) * u64::from(image.height());
    core_pins::validate_capacity(image.width(), image.height(), pins.len(), used + extra)?;
    let settings = crate::shell::settings(cx);
    let layout = PinLayout::load();
    let (width, height) = image.dimensions();
    let mut restored = None;
    let (bounds, display, zoom, scale) = match placement {
        Placement::Restored(state) => {
            let scale = if state.scale.is_finite() && state.scale > 0.0 { state.scale } else { 1.0 };
            let minimum = layout.minimum_zoom(width, height, scale);
            let zoom = if state.zoom.is_finite() && state.zoom > 0.0 { state.zoom.max(minimum) } else { 1.0_f64.max(minimum) };
            let inset = image_inset(&settings.pin_appearance.shadow, scale);
            let size = window_size(width, height, zoom, scale, &settings.pin_appearance.shadow);
            let origin = point(
                px((state.origin.0 - inset) as f32 / scale as f32),
                px((state.origin.1 - inset) as f32 / scale as f32),
            );
            let mut bounds = Bounds::new(origin, size);
            // 显示器布局变了、位置已不在任何屏幕上：改为在主屏居中。
            let visible = cx.displays().iter().any(|d| d.bounds().intersects(&bounds));
            if !visible {
                bounds = Bounds::centered(cx.primary_display().map(|d| d.id()), size, cx);
            }
            restored = Some((state.opacity.clamp(0.1, 1.0), state.locked));
            (bounds, None, zoom, scale)
        }
        Placement::Source { origin, scale, display } => {
            let zoom = 1.0_f64.max(layout.minimum_zoom(width, height, scale));
            let inset = image_inset(&settings.pin_appearance.shadow, scale);
            let size = window_size(width, height, zoom, scale, &settings.pin_appearance.shadow);
            let origin = point(
                px((origin.0 - inset) as f32 / scale as f32),
                px((origin.1 - inset) as f32 / scale as f32),
            );
            (Bounds::new(origin, size), display, zoom, scale)
        }
        Placement::Centered => {
            let primary = cx.primary_display();
            let scale = snap_core::capture::primary_scale();
            let visible = primary.as_ref().map(|d| d.visible_bounds());
            let work = visible
                .map(|b| core_pins::WorkArea {
                    x: (f32::from(b.origin.x) * scale as f32) as i32,
                    y: (f32::from(b.origin.y) * scale as f32) as i32,
                    width: (f32::from(b.size.width) * scale as f32) as i32,
                    height: (f32::from(b.size.height) * scale as f32) as i32,
                })
                .unwrap_or(core_pins::WorkArea { x: 0, y: 0, width: 1920, height: 1040 });
            let zoom = layout.fit_zoom(width, height, scale, work);
            let size = window_size(width, height, zoom, scale, &settings.pin_appearance.shadow);
            let id = primary.map(|d| d.id());
            (Bounds::centered(id, size, cx), id, zoom, scale)
        }
    };
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        display_id: display,
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: true,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };
    let image = Arc::new(image);
    let frame = render_image(&image);
    let transparent = has_transparency(&image);
    let shape_shadow = transparent.then(|| ShapeShadow::new(&image, &settings.pin_appearance, scale)).flatten();
    let mut weak = None;
    let handle = cx
        .open_window(options, |window, cx| {
            let crop = image_bounds(&image);
            let editor = Editor::new(crop, annotations.clone());
            // 截图时画的标注随贴图带过来：创建时就画出图层，否则要等下一次编辑才显示。
            let mut layers = Layers::with_backdrop(image.clone());
            layers.update(&editor);
            let annotated = !annotations.is_empty();
            let (mirror, live_error) = match mirror.map(|source| live_mirror(window, source, annotated)) {
                Some(Ok(mirror)) => (Some(mirror), None),
                Some(Err(error)) => (None, Some(error)),
                None => (None, None),
            };
            let pin = cx.new(|cx| {
                // 关闭（非退出）时存入“已关闭”历史，供“恢复关闭的贴图”使用。
                cx.on_release(|pin: &mut Pin, cx| {
                    if !cx.default_global::<Quitting>().0 {
                        remember_closed(pin, cx);
                    }
                })
                .detach();
                Pin {
                original: image.clone(),
                editor,
                original_annotations: annotations,
                layers,
                annotating: false,
                text_select: None,
                text_cache: None,
                image_serial: 0,
                text_pending: None,
                toolbar: false,
                drag_text: drag_text.clone(),
                hidden: false,
                text_input: None,
                image,
                frame,
                transparent,
                shape_shadow,
                shadow_scale: scale,
                zoom,
                opacity: restored.map_or(1.0, |(opacity, _)| opacity),
                locked: restored.is_some_and(|(_, locked)| locked),
                placed: None,
                topmost: true,
                click_through: false,
                move_from: None,
                appearance: settings.pin_appearance.clone(),
                export: settings.export.clone(),
                language: settings.appearance.language.clone(),
                menu: None,
                badge: None,
                badge_task: None,
                busy: false,
                focus: cx.focus_handle(),
                focused: false,
                own: None,
                toolbar_window: None,
                animation: (!frames.is_empty()).then(|| Animation { frames, index: 0, playing: true, _tick: None }),
                mirror,
                _bounds: None,
            }});
            // 贴图移动或缩放时，工具栏窗口跟着重新定位。
            crate::native::frameless(window);
            pin.update(cx, |pin, cx| {
                if let Some(error) = live_error {
                    let message = snap_core::i18n::for_language(&pin.language, &error).to_owned();
                    pin.flash_for(message, 4000, cx);
                }
                pin.schedule_frame(cx);
                pin.schedule_mirror(cx);
                pin.auto_text_select(cx);
                pin.remember_place(window);
                pin._bounds = Some(cx.observe_window_bounds(window, |pin: &mut Pin, window, cx| {
                    pin.remember_place(window);
                    pin.place_toolbar(window, cx);
                }));
            });
            // 实际所在屏的缩放与预估不同（多屏混合 DPI）时，按实际缩放修正窗口尺寸。
            if (f64::from(window.scale_factor()) - scale).abs() > 0.01 {
                let size = pin.read(cx).base_size(window.scale_factor());
                window.resize(size);
            }
            weak = Some(pin.downgrade());
            pin
        })
        .map_err(|e| e.to_string())?;
    let handle: AnyWindowHandle = handle.into();
    let _ = handle.update(cx, |_, window, _| window.activate_window());
    if let Some(weak) = &weak {
        let _ = weak.update(cx, |pin, _| pin.own = Some(handle));
    }
    if let Some(weak) = weak {
        cx.default_global::<Registry>().pins.push((handle, weak));
    }
    log_memory(cx, "created");
    Ok(())
}

/// 阴影的模糊半径与透明边距（逻辑像素）：阴影用主题色、范围小；关闭阴影时窗口正好是图片大小。
fn shadow_size(shadow: &PinShadow) -> (f32, f32) {
    match shadow {
        PinShadow::None => (0.0, 0.0),
        PinShadow::Soft => (4.0, 5.0),
        PinShadow::Auto => (6.0, 8.0),
    }
}

/// 图片首像素到窗口原点的物理距离：只留出阴影需要的边距。
fn image_inset(shadow: &PinShadow, scale: f64) -> i32 {
    (f64::from(shadow_size(shadow).1) * scale).round() as i32
}

/// 阴影颜色取设置（默认主题色 #3b5bdb），按档位调整浓淡。
fn pin_shadow(appearance: &PinAppearance) -> Vec<BoxShadow> {
    let shadow = &appearance.shadow;
    let (blur, _) = shadow_size(shadow);
    if blur == 0.0 {
        return Vec::new();
    }
    let alpha = if matches!(shadow, PinShadow::Auto) { 0x66 } else { 0x40 };
    let color = u32::from_str_radix(appearance.shadow_color.trim_start_matches('#'), 16)
        .unwrap_or_else(|_| u32::from_str_radix(&core_pins::DEFAULT_SHADOW_COLOR[1..], 16).unwrap_or(0x3b5bdb));
    vec![BoxShadow {
        color: rgba((color << 8) | alpha).into(),
        offset: point(px(0.0), px(1.0)),
        blur_radius: px(blur),
        spread_radius: px(0.0),
        inset: false,
    }]
}

/// 透明贴图沿图片轮廓的阴影：图片 alpha 当遮罩，模糊后按阴影颜色与浓淡着色（与矩形阴影的颜色、半径一致）。
struct ShapeShadow {
    frame: Arc<RenderImage>,
    /// 阴影图每边比图片多出的范围（图片像素）。
    pad: f32,
}

impl ShapeShadow {
    /// 阴影本身是模糊的，大图先按最长边约 768 像素缩小再模糊，避免 4K 贴图在创建时卡顿。
    fn new(image: &RgbaImage, appearance: &PinAppearance, scale: f64) -> Option<Self> {
        let (blur, pad) = shadow_size(&appearance.shadow);
        if blur == 0.0 {
            return None;
        }
        let alpha = if matches!(appearance.shadow, PinShadow::Auto) { 0x66u32 } else { 0x40 };
        let color = u32::from_str_radix(appearance.shadow_color.trim_start_matches('#'), 16)
            .unwrap_or_else(|_| u32::from_str_radix(&core_pins::DEFAULT_SHADOW_COLOR[1..], 16).unwrap_or(0x3b5bdb));
        let (r, g, b) = ((color >> 16) as u8, (color >> 8) as u8, color as u8);
        let pad = (f64::from(pad) * scale).ceil();
        let (w, h) = (f64::from(image.width()), f64::from(image.height()));
        let step = ((w.max(h) + pad * 2.0) / 768.0).max(1.0);
        let (bw, bh) = (((w + pad * 2.0) / step).ceil() as u32, ((h + pad * 2.0) / step).ceil() as u32);
        let mut mask = image::GrayImage::new(bw, bh);
        for (x, y, value) in mask.enumerate_pixels_mut() {
            let ix = (f64::from(x) + 0.5) * step - pad;
            let iy = (f64::from(y) + 0.5) * step - pad;
            if ix >= 0.0 && iy >= 0.0 && ix < w && iy < h {
                value.0[0] = image.get_pixel(ix as u32, iy as u32).0[3];
            }
        }
        // GPUI 的 blur_radius 与 CSS 相同，约等于两倍高斯 σ。
        let sigma = (f64::from(blur) * scale / 2.0 / step).max(0.5) as f32;
        let blurred = image::imageops::blur(&mask, sigma);
        // RenderImage 为 BGRA。
        let mut frame = RgbaImage::new(bw, bh);
        for (pixel, value) in frame.pixels_mut().zip(blurred.pixels()) {
            *pixel = image::Rgba([b, g, r, (u32::from(value.0[0]) * alpha / 255) as u8]);
        }
        // 缓冲区按 step 取整放大后可能略大于图片加外扩，按实际覆盖范围换算回图片像素。
        let covered = f64::from(bw) * step;
        let pad = (pad + (covered - (w + pad * 2.0)) / 2.0) as f32;
        Some(Self { frame: Arc::new(RenderImage::new(vec![image::Frame::new(frame)])), pad })
    }
}

/// 是否有不完全不透明的像素。
fn has_transparency(image: &RgbaImage) -> bool {
    image.pixels().any(|p| p.0[3] < u8::MAX)
}

fn image_bounds(image: &RgbaImage) -> ImageBounds {
    ImageBounds { x: 0.0, y: 0.0, width: f64::from(image.width()), height: f64::from(image.height()) }
}

/// 图片 + 两侧透明边距的窗口逻辑尺寸；边距按物理像素取整，首像素落在整数屏幕坐标上。
fn window_size(width: u32, height: u32, zoom: f64, scale: f64, shadow: &PinShadow) -> Size<Pixels> {
    let layout = PinLayout::load();
    let inset = image_inset(shadow, scale);
    let (w, h) = layout.displayed(width, height, zoom);
    size(
        px((w + inset * 2) as f32 / scale as f32),
        px((h + inset * 2) as f32 / scale as f32),
    )
}

/// 打开/保存对话框期间临时隐藏可见贴图，防止置顶贴图盖住系统对话框。
/// `except` 为对话框的父贴图（对话框归它所有，总在它上面）。返回本次隐藏的窗口，只恢复这些。
pub fn hide_pins(cx: &mut App, except: Option<AnyWindowHandle>) -> Vec<AnyWindowHandle> {
    let mut hidden = Vec::new();
    for (handle, pin) in alive(cx) {
        // 先比较句柄：调用方可能正处于自身贴图的事件处理中，不能读取它的实体。
        if Some(handle) == except || pin.read(cx).hidden {
            continue;
        }
        let result = handle.update(cx, |_, window, _| crate::native::set_visible(window, false));
        if let Some(toolbar) = pin.read(cx).toolbar_window {
            let _ = toolbar.update(cx, |_, window, _| crate::native::set_visible(window, false));
        }
        match result {
            Ok(Ok(())) => {
                pin.update(cx, |pin, _| pin.hidden = true);
                hidden.push(handle);
            }
            Ok(Err(error)) => crate::logging::event("gpui.pin_hide_failed").message(&error).warn(),
            Err(_) => {}
        }
    }
    if !hidden.is_empty() {
        log::info!("event=gpui.pins_hidden count={}", hidden.len());
    }
    hidden
}

/// 恢复 [`hide_pins`] 隐藏的贴图（不抢焦点）；已关闭的窗口跳过。
pub fn show_pins(cx: &mut App, hidden: Vec<AnyWindowHandle>) {
    for (handle, pin) in alive(cx) {
        if !hidden.contains(&handle) {
            continue;
        }
        let result = handle.update(cx, |_, window, _| crate::native::set_visible(window, true));
        if let Some(toolbar) = pin.read(cx).toolbar_window {
            let _ = toolbar.update(cx, |_, window, _| crate::native::set_visible(window, true));
        }
        if let Ok(Err(error)) = result {
            crate::logging::event("gpui.pin_show_failed").message(&error).warn();
        }
        pin.update(cx, |pin, _| pin.hidden = false);
    }
}

/// 用户隐藏的贴图中仍然存在的。
fn user_hidden(cx: &mut App) -> Vec<AnyWindowHandle> {
    let alive: Vec<AnyWindowHandle> = alive(cx).into_iter().map(|(handle, _)| handle).collect();
    let registry = cx.default_global::<Registry>();
    registry.user_hidden.retain(|handle| alive.contains(handle));
    registry.user_hidden.clone()
}

/// 有被用户隐藏的贴图时全部显示，否则隐藏所有贴图（托盘与贴图菜单）。
/// 不能在某个贴图自身的事件处理中直接调用（会读取它的实体），由调用方 `defer`。
pub fn toggle_all(cx: &mut App) {
    let hidden = user_hidden(cx);
    if hidden.is_empty() {
        let hidden = hide_pins(cx, None);
        cx.default_global::<Registry>().user_hidden = hidden;
    } else {
        cx.default_global::<Registry>().user_hidden.clear();
        show_pins(cx, hidden);
        log::info!("event=gpui.pins_shown");
    }
}

/// 只显示 `keep`：其余可见贴图隐藏；已经只显示它时恢复全部。
fn solo(cx: &mut App, keep: AnyWindowHandle) {
    let hidden = user_hidden(cx);
    if hidden.is_empty() {
        let hidden = hide_pins(cx, Some(keep));
        cx.default_global::<Registry>().user_hidden = hidden;
    } else {
        cx.default_global::<Registry>().user_hidden.clear();
        show_pins(cx, hidden);
    }
}

/// 全局贴图键：先恢复穿透中的贴图（它们收不到鼠标，只能这样找回来）；返回是否恢复了任何贴图。
pub fn restore_click_through(cx: &mut App) -> bool {
    let mut restored = 0;
    for (handle, pin) in alive(cx) {
        if !pin.read(cx).click_through {
            continue;
        }
        let _ = handle.update(cx, |_, window, cx| {
            pin.update(cx, |pin, cx| pin.set_click_through(false, window, cx));
        });
        restored += 1;
    }
    if restored > 0 {
        log::info!("event=gpui.pins_click_through_restored count={restored}");
    }
    restored > 0
}

/// “已关闭”贴图历史的列表缓存；磁盘写入完成后刷新，设置窗口观察它重绘。
#[derive(Default)]
pub struct HistoryList(pub Vec<core_pins::history::Entry>);
impl Global for HistoryList {}

/// 启动时调用：读取贴图历史列表；开启“启动时恢复贴图”时重新贴出上次退出时打开的贴图。
pub fn init(cx: &mut App, restore_session: bool) {
    refresh_history(cx);
    let Some(session) = core_pins::history::Store::session() else {
        return;
    };
    if !restore_session {
        // 关闭了该选项：不保留旧的退出现场，免得以后再开启时恢复很久以前的贴图。
        let _ = session.clear();
        return;
    }
    cx.spawn(async move |cx| {
        let records = cx
            .background_executor()
            .spawn(async move {
                let records: Vec<_> = session.list().iter().rev().filter_map(|entry| session.load(&entry.id).ok()).collect();
                let _ = session.clear();
                records
            })
            .await;
        cx.update(|cx| {
            let count = records.len();
            for (image, state) in records {
                if let Err(error) = create(cx, image, state.annotations.clone(), Placement::Restored(state.clone()), state.drag_text) {
                    crate::logging::event("gpui.pin_session_restore_failed").message(&error).warn();
                }
            }
            if count > 0 {
                log::info!("event=gpui.pins_session_restored count={count}");
            }
        });
    })
    .detach();
}

fn refresh_history(cx: &mut App) {
    let entries = core_pins::history::Store::closed().map(|store| store.list()).unwrap_or_default();
    cx.set_global(HistoryList(entries));
}

/// 贴图关闭：后台把当前底图与标注写入“已关闭”历史。
fn remember_closed(pin: &Pin, cx: &mut App) {
    let Some(store) = core_pins::history::Store::closed() else {
        return;
    };
    let image = pin.image.clone();
    let state = pin.history_state(core_pins::history::now_millis());
    cx.spawn(async move |cx| {
        let result = cx.background_executor().spawn(async move { store.push(&image, &state) }).await;
        cx.update(|cx| match result {
            Ok(_) => refresh_history(cx),
            Err(error) => crate::logging::event("gpui.pin_history_save_failed").message(&error).warn(),
        });
    })
    .detach();
}

/// 退出前调用：开启“启动时恢复贴图”时保存仍打开的贴图；之后关闭的窗口不再记入“已关闭”历史。
pub fn save_session(cx: &mut App) {
    cx.set_global(Quitting(true));
    if !crate::shell::settings(cx).pin_restore_on_startup {
        return;
    }
    let Some(session) = core_pins::history::Store::session() else {
        return;
    };
    let now = core_pins::history::now_millis();
    // 按创建顺序编号，恢复时保持原来的叠放次序。
    let records: Vec<_> = alive(cx)
        .iter()
        .enumerate()
        .map(|(index, (_, pin))| {
            let pin = pin.read(cx);
            (pin.image.clone(), pin.history_state(now + index as i64))
        })
        .collect();
    let refs: Vec<_> = records.iter().map(|(image, state)| (image.as_ref(), state)).collect();
    match session.replace(&refs) {
        Ok(()) => log::info!("event=gpui.pins_session_saved count={}", refs.len()),
        Err(error) => crate::logging::event("gpui.pins_session_save_failed").message(&error).warn(),
    }
}

/// 重新贴出一条“已关闭”历史；贴出后从历史移除（再次关闭时重新记入）。
pub fn restore(cx: &mut App, id: String) {
    let Some(store) = core_pins::history::Store::closed() else {
        return;
    };
    cx.spawn(async move |cx| {
        let loaded = cx
            .background_executor()
            .spawn(async move {
                let loaded = store.load(&id);
                if loaded.is_ok() {
                    let _ = store.remove(&id);
                }
                loaded
            })
            .await;
        cx.update(|cx| {
            let result = loaded.and_then(|(image, state)| {
                create(cx, image, state.annotations.clone(), Placement::Restored(state.clone()), state.drag_text)
            });
            match result {
                Ok(()) => log::info!("event=gpui.pin_created source=history"),
                Err(error) => crate::logging::event("gpui.pin_failed").field("source", "history").message(&error).error(),
            }
            refresh_history(cx);
        });
    })
    .detach();
}

/// 恢复最近关闭的一张贴图；没有历史时返回 false。
pub fn restore_last(cx: &mut App) -> bool {
    let Some(id) = cx.default_global::<HistoryList>().0.first().map(|entry| entry.id.clone()) else {
        log::info!("event=gpui.pin_history_empty");
        return false;
    };
    restore(cx, id);
    true
}

/// 剪贴板贴图：图片优先，其次文件路径、文字（排成图片）。解码与排版在后台线程进行。
pub fn from_clipboard(cx: &mut App) {
    enum Source {
        Image(Vec<u8>),
        Text(String),
        /// 富文本与其纯文字（拖出时提供文字）。
        Html(String, Option<String>),
    }
    // 顺序：文件路径 → 图片 → 富文本 → 纯文字。
    let item = cx.read_from_clipboard();
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut entries = item.as_ref().map(|item| item.entries().to_vec()).unwrap_or_default();
    // 本应用附带了文件的截图仍贴图片，不贴文件路径。
    #[cfg(windows)]
    if snap_core::clipboard::windows_image::has_capture_with_file() {
        entries.retain(|entry| !matches!(entry, ClipboardEntry::ExternalPaths(_)));
    }
    let plain = entries.iter().find_map(|entry| match entry {
        ClipboardEntry::String(text) => Some(text.text().to_string()),
        _ => None,
    });
    let source = entries
        .iter()
        .find_map(|entry| match entry {
            ClipboardEntry::ExternalPaths(paths) => Some(Source::Text(
                paths.paths().iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n"),
            )),
            _ => None,
        })
        .or_else(|| {
            entries.iter().find_map(|entry| match entry {
                ClipboardEntry::Image(image) => Some(Source::Image(image.bytes.clone())),
                _ => None,
            })
        })
        .or_else(|| match snap_core::pins::html::read() {
            Ok(Some(html)) => Some(Source::Html(html, plain.clone())),
            Ok(None) => None,
            Err(error) => {
                crate::logging::event("gpui.pin_clipboard_html_unreadable").message(&error).warn();
                None
            }
        })
        .or_else(|| plain.clone().map(Source::Text));
    let Some(source) = source else {
        log::warn!("event=gpui.pin_clipboard_empty message=剪贴板没有可读取的图片或文字。");
        return;
    };
    cx.spawn(async move |cx| {
        let image = cx
            .background_executor()
            .spawn(async move {
                match source {
                    Source::Image(bytes) => decode_clipboard_image(&bytes).map(|image| (image, None)),
                    Source::Text(text) => {
                        let font = core_pins::text::font_bytes(annotate::user_font())?;
                        let drag = core_pins::text::drag_text(&text);
                        core_pins::text::render(&text, &font).map(|image| (image, Some(drag)))
                    }
                    Source::Html(html, text) => {
                        // 没有 WebView：用 core 的白名单排版器（常规 / 粗体 / 等宽字体，缺字回退中文字体）。
                        let fonts = snap_core::annotations::Fonts::system(annotate::user_font(), Some("mono"), true)?;
                        let drag = text.map(|text| core_pins::text::drag_text(&text));
                        core_pins::html::render(&html, &fonts).map(|image| (image, drag))
                    }
                }
            })
            .await;
        cx.update(|cx| match image.and_then(|(image, drag)| create(cx, image, Vec::new(), Placement::Centered, drag)) {
            Ok(()) => log::info!("event=gpui.pin_created source=clipboard"),
            Err(error) => crate::logging::event("gpui.pin_failed").field("source", "clipboard").message(&error).error(),
        });
    })
    .detach();
}

/// 主界面“贴图”页的“打开图片贴图”：选择 PNG / JPEG / WebP / GIF，解码与像素上限检查见 core `read_pin_image`，
/// 居中显示；GIF、APNG 与动画 WebP 贴成动态贴图。取消不创建贴图。
pub fn open_file(cx: &mut App) {
    let language = crate::shell::settings(cx).appearance.language;
    let text = |key: &'static str| snap_core::i18n::for_language(&language, key).to_owned();
    let dialog = rfd::AsyncFileDialog::new()
        .set_title(text("打开图片贴图"))
        .add_filter(text("图片（PNG / JPEG / WebP / GIF）"), &["png", "apng", "jpg", "jpeg", "webp", "gif"]);
    let hidden = hide_pins(cx, None);
    cx.spawn(async move |cx| {
        let picked = dialog.pick_file().await;
        cx.update(|cx| show_pins(cx, hidden));
        let Some(file) = picked else {
            log::info!("event=gpui.pin_file_cancelled");
            return;
        };
        let path = file.path().to_path_buf();
        // 解码与逐帧转换都在后台线程完成，主线程只创建窗口。
        let loaded = cx
            .background_executor()
            .spawn(async move {
                core_pins::content::read_pin_image(&path).map(|pin| {
                    let frames = animation_frames(&pin.frames);
                    (pin.image, frames, pin.limited)
                })
            })
            .await;
        cx.update(|cx| {
            let result = loaded.and_then(|(image, frames, limited)| {
                let animated = !frames.is_empty();
                create_with(cx, image, Vec::new(), Placement::Centered, None, frames, None).map(|()| (animated, limited))
            });
            match result {
                Ok((animated, limited)) => {
                    log::info!("event=gpui.pin_created source=file animated={animated} limited={limited}");
                    // 超出帧数或像素上限的动图只贴了首帧：在新贴图上提示，免得以为动图坏了。
                    if limited {
                        if let Some((_, pin)) = alive(cx).last() {
                            pin.update(cx, |pin, cx| {
                                let message = pin.text("动图过大，只显示首帧");
                                pin.flash_for(message, 3000, cx);
                            });
                        }
                    }
                }
                Err(error) => crate::logging::event("gpui.pin_failed").field("source", "file").message(&error).error(),
            }
        });
    })
    .detach();
}

/// 剪贴板图片可能是 PNG、JPEG 或由 CF_DIB 转来的 BMP。32 位 DIB 常把 alpha 全写成 0，
/// 此时按不透明处理，避免贴出一张全透明的图。
fn decode_clipboard_image(bytes: &[u8]) -> Result<RgbaImage, String> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let mut image = reader.decode().map_err(|e| format!("剪贴板图片解码失败：{e}"))?.to_rgba8();
    if u64::from(image.width()) * u64::from(image.height()) > core_pins::MAX_IMAGE_PIXELS {
        return Err("图片为空或超过 1600 万像素限制。".into());
    }
    if image.pixels().all(|p| p.0[3] == 0) {
        for pixel in image.pixels_mut() {
            pixel.0[3] = 255;
        }
    }
    Ok(image)
}

/// “选择文字”模式的状态；文字层在识别完成前为空（显示“正在识别文字…”）。
struct TextSelect {
    layer: Option<Arc<TextLayer>>,
    selection: Option<Selection>,
    /// 按下落在文字上、正在拖选；双击取词、三击取行后拖动不再改成逐字选择。
    dragging: bool,
    /// 贴图打开时自动进入（见 [`Pin::auto_text_select`]），不是用户点的：识别完成或失败都不提示，
    /// 双击文字以外仍关闭贴图，Esc 没有选区时直接关闭贴图，用起来和普通贴图一样。
    auto: bool,
}

pub struct Pin {
    original: Arc<RgbaImage>,
    editor: Editor,
    /// 贴图创建时的标注，“恢复原图”时还原。
    original_annotations: Vec<Annotation>,
    layers: Layers,
    /// 选择了标注工具：图片上的按下交给编辑器，否则拖动窗口。
    annotating: bool,
    /// 选择文字模式（与标注工具互斥）；None 为普通模式。
    text_select: Option<TextSelect>,
    /// 按底图版本缓存的文字层：同一张图再次进入模式时不重复识别。
    text_cache: Option<(u64, Arc<TextLayer>)>,
    /// 底图版本，每次变换（旋转、翻转、灰度、反色、恢复原图）加一，旧文字层随之作废。
    image_serial: u64,
    /// 正在识别的底图版本；同一时间只识别一次（本地引擎不允许并发识别）。
    text_pending: Option<u64>,
    /// 外置工具栏是否显示（空格切换）。
    toolbar: bool,
    /// 被 [`hide_pins`] 临时隐藏（对话框期间）。
    hidden: bool,
    /// 文字/文件路径贴图拖出时提供的文字（颜色值规范化为 HEX，见 core `drag_text`）。
    drag_text: Option<String>,
    /// 文字输入框与所属文字草稿编号（TextDraft::id）。
    text_input: Option<(u64, Entity<TextareaState>)>,
    image: Arc<RgbaImage>,
    frame: Arc<RenderImage>,
    /// 底图含透明像素（自由/折线/多窗口截图、透明 PNG）：此时不画矩形阴影，否则阴影会从透明处透出来，
    /// 改用沿图片轮廓的 [`ShapeShadow`]。
    transparent: bool,
    /// 透明贴图的轮廓阴影；关闭阴影或底图不透明时为 None。
    shape_shadow: Option<ShapeShadow>,
    /// 生成轮廓阴影时使用的屏幕缩放（模糊半径按物理像素换算）；变换底图后按它重新生成。
    shadow_scale: f64,
    zoom: f64,
    opacity: f32,
    locked: bool,
    topmost: bool,
    click_through: bool,
    /// 按下图片时的位置（窗口内逻辑像素）：拖出几个像素后才交给系统移动窗口。按下就进入系统移动循环会吞掉
    /// 抬起，第二次按下认不出双击，双击关闭就失效了。
    move_from: Option<Point<Pixels>>,
    appearance: PinAppearance,
    export: ExportSettings,
    language: Language,
    /// 右键菜单在窗口内的位置（逻辑像素）。
    /// 右键菜单（独立弹出窗口，不撑大贴图窗口）。
    menu: Option<AnyWindowHandle>,
    /// 缩放比例、“已复制”等短暂提示。
    badge: Option<String>,
    badge_task: Option<Task<()>>,
    busy: bool,
    focus: FocusHandle,
    focused: bool,
    /// 自身窗口（工具栏窗口里的操作转回这里执行）。
    own: Option<AnyWindowHandle>,
    /// 图片首像素的全局物理坐标与所在屏缩放；随窗口移动更新，存入贴图历史。
    placed: Option<((i32, i32), f64)>,
    /// 空格展开的工具栏：独立的弹出窗口，跟随贴图移动。
    toolbar_window: Option<AnyWindowHandle>,
    /// 动态贴图的逐帧画面；静态贴图或变换后为 None。
    animation: Option<Animation>,
    /// 画中画的来源；普通贴图或画中画停止后为 None。
    mirror: Option<Mirror>,
    _bounds: Option<Subscription>,
}

impl Pin {
    fn text(&self, message: &'static str) -> String {
        snap_core::i18n::for_language(&self.language, message).to_owned()
    }

    /// 图片左上角距窗口顶边（逻辑像素）：透明边距，工具栏在上方时再加工具栏区域。
    fn image_top(&self, scale: f32) -> f32 {
        let inset = image_inset(&self.appearance.shadow, f64::from(scale)) as f32 / scale;
        inset
    }

    fn remember_place(&mut self, window: &Window) {
        let scale = f64::from(window.scale_factor());
        let origin = window.bounds().origin;
        let inset = image_inset(&self.appearance.shadow, scale);
        let x = (f64::from(f32::from(origin.x)) * scale).round() as i32 + inset;
        let y = (f64::from(f32::from(origin.y)) * scale).round() as i32 + inset;
        self.placed = Some(((x, y), scale));
    }

    /// 重新贴出所需的状态：当前底图之外的部分。
    fn history_state(&self, closed_at: i64) -> core_pins::history::State {
        let (origin, scale) = self.placed.unwrap_or(((0, 0), 1.0));
        core_pins::history::State {
            annotations: self.editor.shapes().to_vec(),
            drag_text: self.drag_text.clone(),
            origin,
            scale,
            zoom: self.zoom,
            opacity: self.opacity,
            locked: self.locked,
            closed_at,
        }
    }

    fn base_size(&self, scale: f32) -> Size<Pixels> {
        window_size(self.image.width(), self.image.height(), self.zoom, f64::from(scale), &self.appearance.shadow)
    }

    /// 工具栏或菜单打开时窗口扩到能放下它们；图片左上角不动（窗口只向右下扩展）。
    fn fit_window(&self, window: &mut Window) {
        let scale = window.scale_factor();
        window.resize(self.base_size(scale));
    }

    /// 播放中时按当前帧的时长排下一帧；暂停时取消计时。每帧只重绘贴图窗口本身。
    fn schedule_frame(&mut self, cx: &mut Context<Self>) {
        let Some(animation) = self.animation.as_mut() else {
            return;
        };
        if !animation.playing {
            animation._tick = None;
            return;
        }
        let delay = animation.frames[animation.index].1;
        animation._tick = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |pin, cx| {
                if let Some(animation) = pin.animation.as_mut() {
                    animation.index = (animation.index + 1) % animation.frames.len();
                }
                cx.notify();
                pin.schedule_frame(cx);
            });
        }));
    }

    fn toggle_animation(&mut self, cx: &mut Context<Self>) {
        if let Some(animation) = self.animation.as_mut() {
            animation.playing = !animation.playing;
        }
        self.schedule_frame(cx);
        cx.notify();
    }

    fn flash(&mut self, message: String, cx: &mut Context<Self>) {
        self.flash_for(message, 1200, cx);
    }

    /// 错误提示停留更久，来得及读完；仍是贴图内的短提示，不弹模态框。
    fn flash_for(&mut self, message: String, millis: u64, cx: &mut Context<Self>) {
        self.badge = Some(message);
        self.badge_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(millis)).await;
            let _ = this.update(cx, |pin, cx| {
                pin.badge = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn zoom_by(&mut self, direction: i32, window: &mut Window, cx: &mut Context<Self>) {
        if self.locked {
            return;
        }
        let scale = f64::from(window.scale_factor());
        let minimum = PinLayout::load().minimum_zoom(self.image.width(), self.image.height(), scale);
        let next = core_pins::step_zoom(self.zoom, direction, minimum);
        if next != self.zoom {
            self.zoom = next;
            self.fit_window(window);
        }
        // 实时画面上不弹缩放比例：提示会让缩略图让位给旧快照，画面跳回上一帧。
        if !self.showing_live() {
            self.flash(format!("{}%", (self.zoom * 100.0).round()), cx);
        }
    }

    fn set_click_through(&mut self, enabled: bool, window: &mut Window, cx: &mut Context<Self>) {
        match crate::native::set_click_through(window, enabled) {
            Ok(()) => self.click_through = enabled,
            Err(error) => crate::logging::event("gpui.pin_click_through_failed").message(&error).warn(),
        }
        cx.notify();
    }

    /// 系统拖出：后台准备内容（合成 PNG 写入临时文件），回到主线程在框架状态借用之外发起拖拽；
    /// 准备期间已松开左键则不拖出（core 内检查）。
    fn drag_out(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.editor.pending || self.editor.interacting() {
            return;
        }
        if !cfg!(windows) {
            return;
        }
        if self.refresh_live(cx, |pin, _, cx| pin.drag_out(cx)) {
            return;
        }
        let (image, shapes, text) = (self.image.clone(), self.editor.shapes().to_vec(), self.drag_text.clone());
        cx.spawn(async move |this, cx| {
            let payload = match text {
                Some(text) => Ok(snap_core::drag::Payload::Text(text)),
                None => cx
                    .background_executor()
                    .spawn(async move {
                        let image = composed(&image, &shapes)?;
                        snap_core::drag::image_file(&image).map(|path| snap_core::drag::Payload::Files(vec![path]))
                    })
                    .await,
            };
            #[cfg(windows)]
            let result = payload.and_then(snap_core::drag::start);
            #[cfg(not(windows))]
            let result = payload.map(|_| ());
            match result {
                Ok(()) => log::info!("event=gpui.pin_drag_finished"),
                Err(error) => {
                    crate::logging::event("gpui.pin_drag_failed").message(&error).warn();
                    let _ = this.update(cx, |pin, cx| pin.flash(error, cx));
                }
            }
        })
        .detach();
    }

    /// 翻译图片：在贴图上原地完成（与截图翻译共用 `crate::inline_translate`）——识别原图（标注不参与），
    /// 按段落翻译，再把译文作为一组标注盖在原文位置；可撤销、移动、双击改字，再复制或保存。
    fn translate(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.editor.pending || self.editor.interacting() {
            return;
        }
        if self.refresh_live(cx, |pin, _, cx| pin.translate(cx)) {
            return;
        }
        let (ai, keys) = match crate::inline_translate::config(&crate::shell::settings(cx)) {
            Ok(config) => config,
            Err(error) => {
                let message = snap_core::i18n::for_language(&self.language, &error).to_owned();
                self.flash_for(message, 3000, cx);
                return;
            }
        };
        self.busy = true;
        // 识别与翻译可能要几秒：提示一直显示到完成。
        self.badge_task = None;
        self.badge = Some(self.text("正在识别并翻译…"));
        cx.notify();
        let image = self.image.clone();
        cx.spawn(async move |this, cx| {
            let blocks = crate::inline_translate::blocks(cx, image.clone(), ai, keys, (0.0, 0.0)).await;
            let _ = this.update(cx, |pin, cx| {
                pin.busy = false;
                pin.badge = None;
                match blocks {
                    // 翻译期间旋转、翻转或替换了图片：坐标已不对应，丢弃结果。
                    Ok(_) if !Arc::ptr_eq(&pin.image, &image) => {}
                    Ok(blocks) => {
                        log::info!("event=gpui.pin_translate_inline width={} height={}", image.width(), image.height());
                        let job = pin.editor.translation_overlay(blocks);
                        pin.layers.update(&pin.editor);
                        pin.run(job, cx);
                    }
                    Err(error) => {
                        crate::logging::event("gpui.pin_translate_failed").message(&error).warn();
                        let message = snap_core::i18n::for_language(&pin.language, &error).to_owned();
                        pin.flash_for(message, 3000, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 识别当前图像（含标注，与复制/保存看到的一致）；结果在独立窗口中显示，贴图保持不变。
    fn recognize(&mut self, mode: crate::recognition::Mode, cx: &mut Context<Self>) {
        if self.busy || self.editor.pending || self.editor.interacting() {
            return;
        }
        if self.refresh_live(cx, move |pin, _, cx| pin.recognize(mode, cx)) {
            return;
        }
        let (image, shapes) = (self.image.clone(), self.editor.shapes().to_vec());
        cx.spawn(async move |_, cx| {
            let composed = cx.background_executor().spawn(async move { composed(&image, &shapes) }).await;
            cx.update(|cx| match composed {
                Ok(image) => crate::recognition::open(cx, image, mode),
                Err(error) => crate::logging::event("gpui.pin_recognize_failed").message(&error).error(),
            });
        })
        .detach();
    }

    fn copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if self.refresh_live(cx, |pin, window, cx| pin.copy(window, cx)) {
            return;
        }
        self.busy = true;
        let owner = crate::native::hwnd(window);
        let (image, shapes) = (self.image.clone(), self.editor.shapes().to_vec());
        cx.spawn(async move |this, cx| {
            let encoded = cx.background_executor().spawn(async move {
                let image = composed(&image, &shapes)?;
                let png = crate::capture::png(&image)?;
                Ok::<_, String>((image, png))
            }).await;
            let _ = this.update(cx, |pin, cx| {
                pin.busy = false;
                match encoded.and_then(|(image, png)| crate::capture::write_clipboard(cx, owner, &image, png)) {
                    Ok(()) => {
                        let message = pin.text("已复制");
                        pin.flash(message, cx);
                    }
                    Err(error) => crate::logging::event("gpui.pin_copy_failed").message(&error).error(),
                }
            });
        })
        .detach();
    }

    /// 保存对话框以贴图窗口为父窗口，显示在置顶贴图之上；文件名、格式与目录记忆来自 core。
    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if self.editor.pending || self.editor.text.is_some() {
            return;
        }
        if self.refresh_live(cx, |pin, window, cx| pin.save(window, cx)) {
            return;
        }
        let (image, shapes) = (self.image.clone(), self.editor.shapes().to_vec());
        let export = self.export.clone();
        let name = match snap_core::export::filename(
            &export,
            &snap_core::export::timestamp(),
            image.width(),
            image.height(),
        ) {
            Ok(name) => name,
            Err(error) => {
                crate::logging::event("gpui.pin_save_failed").message(&error).error();
                return;
            }
        };
        self.busy = true;
        let record = snap_core::export::directory_record();
        let directory = record
            .as_deref()
            .and_then(|path| snap_core::export::preferred_directory(path, export.remember_directory));
        let dialog = crate::capture::SaveDialog::new(
            self.text("保存图片"),
            name,
            directory,
            export.format,
            &self.language,
            Some(window),
        );
        let hidden = hide_pins(cx, Some(window.window_handle()));
        cx.spawn(async move |this, cx| {
            let picked = dialog.pick().await;
            cx.update(|cx| show_pins(cx, hidden));
            let Some(path) = picked else {
                let _ = this.update(cx, |pin, _| pin.busy = false);
                return;
            };
            let written = cx
                .background_executor()
                .spawn({
                    let (path, export) = (path.clone(), export.clone());
                    async move {
                        let image = composed(&image, &shapes)?;
                        snap_core::export::write_file(&path, &image, &export)
                    }
                })
                .await;
            let _ = this.update(cx, |pin, cx| {
                pin.busy = false;
                match written {
                    Ok(()) => {
                        if export.remember_directory {
                            if let (Some(record), Some(parent)) = (record, path.parent()) {
                                let _ = snap_core::export::remember_directory(&record, parent);
                            }
                        }
                        let message = pin.text("图片已保存");
                        pin.flash(message, cx);
                    }
                    Err(error) => crate::logging::event("gpui.pin_save_failed").message(&error).error(),
                }
            });
        })
        .detach();
    }

    /// 像素变换在后台线程计算；预先检查像素预算，恢复原图直接共享原缓冲。
    fn transform(&mut self, action: Transform, cx: &mut Context<Self>) {
        if self.locked || self.busy {
            return;
        }
        let pixels = |image: &RgbaImage| u64::from(image.width()) * u64::from(image.height());
        let me = cx.entity();
        let others: u64 = alive(cx)
            .iter()
            .filter(|(_, pin)| *pin != me)
            .map(|(_, pin)| retained(pin.read(cx)))
            .sum();
        let next = pixels(&self.original) + if action == Transform::Reset { 0 } else { pixels(&self.image) };
        if others.saturating_add(next) > core_pins::MAX_TOTAL_PIXELS {
            log::warn!("event=gpui.pin_transform_rejected reason=budget");
            return;
        }
        if self.editor.pending || self.editor.interacting() {
            return;
        }
        if self.refresh_live(cx, move |pin, _, cx| pin.transform(action, cx)) {
            return;
        }
        // 标注随图变换；恢复原图时还原创建时的标注。几何变换前先校验，失败不改图。
        let shapes = if action == Transform::Reset {
            self.original_annotations.clone()
        } else {
            match core_pins::transform_annotations(self.editor.shapes(), self.image.width(), self.image.height(), action) {
                Ok(shapes) => shapes,
                Err(error) => {
                    crate::logging::event("gpui.pin_transform_rejected").message(&error).warn();
                    return;
                }
            }
        };
        self.busy = true;
        let (image, original) = (self.image.clone(), self.original.clone());
        let (appearance, shadow_scale) = (self.appearance.clone(), self.shadow_scale);
        cx.spawn(async move |this, cx| {
            let (image, frame, transparent, shape_shadow) = cx
                .background_executor()
                .spawn(async move {
                    let image = if action == Transform::Reset {
                        original
                    } else {
                        Arc::new(core_pins::transform(&image, &original, action))
                    };
                    let frame = render_image(&image);
                    let transparent = has_transparency(&image);
                    let shape_shadow = transparent.then(|| ShapeShadow::new(&image, &appearance, shadow_scale)).flatten();
                    (image, frame, transparent, shape_shadow)
                })
                .await;
            let old = this
                .update(cx, |pin, cx| {
                    pin.busy = false;
                    pin.image = image;
                    pin.transparent = transparent;
                    let old_shadow = std::mem::replace(&mut pin.shape_shadow, shape_shadow).map(|shadow| shadow.frame);
                    let old = std::mem::replace(&mut pin.frame, frame);
                    // 变换只作用于底图（首帧）：动画停在变换后的静态画面，释放逐帧画面。
                    let stopped = pin.animation.take().map(|a| a.frames).unwrap_or_default();
                    // 处理后的画面不再是窗口原样：停止镜像，保留处理结果。
                    pin.mirror = None;
                    pin.editor.crop = image_bounds(&pin.image);
                    pin.editor.reset(shapes);
                    pin.layers.set_backdrop(Some(pin.image.clone()));
                    pin.layers.update(&pin.editor);
                    pin.image_changed(cx);
                    cx.notify();
                    std::iter::once(old).chain(old_shadow).chain(stopped.into_iter().map(|(frame, _)| frame)).collect::<Vec<_>>()
                })
                .ok()
                .unwrap_or_default();
            // 旋转会交换宽高：按新尺寸重设窗口；释放旧画面与旧标注图层的纹理。
            let _ = cx.update(|cx| {
                let windows = alive(cx);
                if let Some((handle, pin)) = windows.into_iter().find(|(_, pin)| this.upgrade().as_ref() == Some(pin)) {
                    let _ = handle.update(cx, |_, window, cx| {
                        pin.read(cx).fit_window(window);
                        let retired = pin.update(cx, |pin, _| pin.layers.take_retired());
                        for image in retired.into_iter().chain(old) {
                            cx.drop_image(image, Some(window));
                        }
                    });
                }
                log_memory(cx, "transformed");
            });
        })
        .detach();
    }
}

/// 导出用的合成图：底图副本 + 标注，不改变可编辑对象。
fn composed(image: &RgbaImage, shapes: &[Annotation]) -> Result<RgbaImage, String> {
    let mut output = image.clone();
    if !shapes.is_empty() {
        snap_core::annotations::render(&mut output, shapes, ImagePoint { x: 0.0, y: 0.0 })?;
    }
    Ok(output)
}
