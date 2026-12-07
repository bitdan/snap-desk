//! 截图与录屏选区共用的物理桌面坐标、窗口候选，以及 Windows 桌面采集。
//!
//! 坐标约定：`Rect` 相对虚拟桌面截图左上角，单位为物理像素；`Display` 的 x/y 为全局物理像素，
//! `scale` 只用于界面布局，不参与像素换算。Windows 按物理像素拼接所有显示器；macOS 截取鼠标所在屏
//! （Display 换算见 macOS `capture` 的说明）；Linux 区分 X11 与 Wayland（`desktop_linux.rs`、`wayland/`）。
use image::RgbaImage;
use serde::{Deserialize, Serialize};

#[cfg(windows)]
#[path = "desktop_windows.rs"]
pub mod windows;
/// 画中画的 DWM 缩略图（Windows）。
#[cfg(windows)]
#[path = "live_windows.rs"]
pub mod live;
/// 画中画的 ScreenCaptureKit 采集流（macOS）。
#[cfg(target_os = "macos")]
#[path = "live_macos.rs"]
pub mod live;
pub mod history;
pub mod recent;
pub mod regions;
pub mod sizing;
pub mod shape;
#[cfg(windows)]
pub use windows::{AppWindow as NativeWindow, PhysicalDpi};
#[cfg(not(windows))]
pub type NativeWindow = xcap::Window;

/// 虚拟桌面截图内的选区（物理像素）；字段公开，供外壳与序列化直接构造。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    /// 选区必须非空且完全位于 `width × height` 的截图内。
    pub fn validate(self, width: u32, height: u32) -> Result<Self, String> {
        if self.width == 0
            || self.height == 0
            || self
                .x
                .checked_add(self.width)
                .filter(|right| *right <= width)
                .is_none()
            || self
                .y
                .checked_add(self.height)
                .filter(|bottom| *bottom <= height)
                .is_none()
        {
            return Err("选区为空或超出截图边界，请重新框选。".into());
        }
        Ok(self)
    }
}

/// 主显示器的缩放比例（物理像素 / 逻辑像素），读不到时为 1。只查询显示器属性，不截图；
/// 居中贴图在建窗前据此按物理像素计算尺寸。
pub fn primary_scale() -> f64 {
    #[cfg(windows)]
    let _dpi = windows::PhysicalDpi::enter().ok();
    xcap::Monitor::all()
        .ok()
        .and_then(|monitors| monitors.into_iter().find(|m| m.is_primary().unwrap_or(false)))
        .and_then(|monitor| monitor.scale_factor().ok())
        .map(f64::from)
        .filter(|scale| scale.is_finite() && *scale > 0.0)
        .unwrap_or(1.0)
}

/// 复制、保存与贴图共用的合成：校验选区与标注，裁剪后按选区原点绘制标注，保证各出口像素一致。
pub fn compose(
    source: &RgbaImage,
    rect: Rect,
    annotations: &[crate::annotations::Annotation],
) -> Result<RgbaImage, String> {
    let rect = rect.validate(source.width(), source.height())?;
    crate::annotations::validate(annotations, source.width(), source.height())?;
    let mut image =
        image::imageops::crop_imm(source, rect.x, rect.y, rect.width, rect.height).to_image();
    crate::annotations::render(
        &mut image,
        annotations,
        crate::annotations::Point {
            x: f64::from(rect.x),
            y: f64::from(rect.y),
        },
    )?;
    Ok(image)
}

/// 合成选区后把不规则形状（自由、折线、多窗口截图）以外的像素设为透明；没有形状时同 [`compose`]。
pub fn compose_shaped(
    source: &RgbaImage,
    rect: Rect,
    annotations: &[crate::annotations::Annotation],
    shape: Option<&shape::Shape>,
) -> Result<RgbaImage, String> {
    let mut image = compose(source, rect, annotations)?;
    if let Some(shape) = shape {
        shape.apply(&mut image, (rect.x, rect.y));
    }
    Ok(image)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Display {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
    pub scale: f64,
}

/// 候选坐标相对虚拟桌面左上角；window_index 用于前端按父窗口分组，不暴露 HWND。
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    pub rect: Rect,
    pub kind: &'static str,
    pub window_index: usize,
    /// 仅用于录屏来源选择，在本机界面显示，不写入日志；子控件为空。
    pub title: String,
    pub app_name: String,
    /// 最小化、托盘隐藏或屏幕外的应用仅参与录屏来源列表，不参与截图吸附。
    pub recording_only: bool,
}

pub struct Desktop {
    pub image: RgbaImage,
    pub x: i32,
    pub y: i32,
    pub displays: Vec<Display>,
    pub targets: Vec<Target>,
    pub windows: Vec<NativeWindow>,
    pub include_cursor: bool,
}

/// 减去虚拟桌面原点后再裁剪，支持位于主屏左侧、上方的负坐标屏幕。
pub fn clipped(
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    origin: (i32, i32),
    size: (u32, u32),
) -> Option<Rect> {
    let left = (i64::from(x) - i64::from(origin.0)).max(0);
    let top = (i64::from(y) - i64::from(origin.1)).max(0);
    let right = (i64::from(x) - i64::from(origin.0) + i64::from(width)).min(i64::from(size.0));
    let bottom = (i64::from(y) - i64::from(origin.1) + i64::from(height)).min(i64::from(size.1));
    (right > left && bottom > top).then(|| Rect {
        x: left as u32,
        y: top as u32,
        width: (right - left) as u32,
        height: (bottom - top) as u32,
    })
}

/// 某个窗口内的控件候选：边界先换算为截图像素，再裁剪到父窗口并去重。
/// Windows（Win32 子窗口、UIA）、macOS（辅助功能）与 Linux（AT-SPI）共用这套规则。
pub struct Elements {
    pub targets: Vec<Target>,
    pub index: usize,
    pub parent: Rect,
    pub origin: (i32, i32),
    pub size: (u32, u32),
}
impl Elements {
    /// 参数为截图所用的全局像素坐标（右、下边界不含）。
    pub fn push_edges(&mut self, left: i32, top: i32, right: i32, bottom: i32) {
        if right <= left || bottom <= top {
            return;
        }
        let Some(mut rect) = clipped(
            left,
            top,
            (i64::from(right) - i64::from(left)).min(u32::MAX as i64) as u32,
            (i64::from(bottom) - i64::from(top)).min(u32::MAX as i64) as u32,
            self.origin,
            self.size,
        ) else {
            return;
        };
        let right = (rect.x + rect.width).min(self.parent.x + self.parent.width);
        let bottom = (rect.y + rect.height).min(self.parent.y + self.parent.height);
        rect.x = rect.x.max(self.parent.x);
        rect.y = rect.y.max(self.parent.y);
        if right <= rect.x || bottom <= rect.y {
            return;
        }
        rect.width = right - rect.x;
        rect.height = bottom - rect.y;
        // 忽略文本碎片、与整窗重合的容器和重复边界，但遍历器仍会深入这些容器。
        if rect.width < 12
            || rect.height < 12
            || same_bounds(rect, self.parent)
            || self
                .targets
                .iter()
                .any(|target| same_bounds(target.rect, rect))
        {
            return;
        }
        self.targets.push(Target {
            rect,
            kind: "element",
            window_index: self.index,
            title: String::new(),
            app_name: String::new(),
            recording_only: false,
        });
    }
}

/// 悬停时按鼠标位置补全控件链的请求：只含窗口身份与几何，可跨线程、可反复使用。
/// 一次性枚举控件有时间上限，复杂网页与深层界面常来不及覆盖，悬停探测只查鼠标处这一条链。
/// Windows 用 UI Automation，macOS 用辅助功能（需已授权），Linux X11 用 AT-SPI（需开启无障碍服务）；
/// Wayland 没有全局坐标，不提供。
#[derive(Clone, Debug)]
pub struct HoverProbe {
    #[cfg(windows)]
    inner: windows::AccessibilityRequest,
    #[cfg(target_os = "macos")]
    inner: accessibility::Probe,
    #[cfg(not(any(windows, target_os = "macos")))]
    inner: accessibility_linux::Probe,
}

impl HoverProbe {
    /// 截图像素 `point` 处、属于 `window_index` 窗口的控件候选（阻塞，通常几十毫秒，上限约 250 毫秒，
    /// 应在后台线程调用）；查不到时为空。
    pub fn probe(&self, window_index: usize, point: (u32, u32)) -> Vec<Target> {
        self.inner.probe(window_index, point)
    }
}

/// 为一次截图生成悬停探测请求；没有窗口候选或平台不支持时为 None。
pub fn hover_probe(desktop: &Desktop) -> Option<HoverProbe> {
    let origin = (desktop.x, desktop.y);
    let size = desktop.image.dimensions();
    #[cfg(windows)]
    let inner = Some(windows::accessibility_request(&desktop.windows, &desktop.targets, origin, size))
        .filter(|request| request.has_roots());
    #[cfg(target_os = "macos")]
    let inner = accessibility::probe_request(
        &desktop.windows,
        &desktop.targets,
        origin,
        size,
        desktop.displays.first().map_or(1.0, |d| d.scale),
    );
    #[cfg(not(any(windows, target_os = "macos")))]
    let inner = accessibility_linux::probe_request(&desktop.windows, &desktop.targets, origin, size);
    inner.map(|inner| HoverProbe { inner })
}

pub fn same_bounds(a: Rect, b: Rect) -> bool {
    a.x.abs_diff(b.x) <= 2
        && a.y.abs_diff(b.y) <= 2
        && (a.x + a.width).abs_diff(b.x + b.width) <= 2
        && (a.y + a.height).abs_diff(b.y + b.height) <= 2
}

/// 将虚拟桌面选区转换为单屏局部像素，跨屏或空选区必须拒绝。
pub fn within_display(
    rect: Rect,
    origin: (i32, i32),
    display: &Display,
) -> Option<Rect> {
    let x = i64::from(rect.x) + i64::from(origin.0) - i64::from(display.x);
    let y = i64::from(rect.y) + i64::from(origin.1) - i64::from(display.y);
    if rect.width == 0
        || rect.height == 0
        || x < 0
        || y < 0
        || x + i64::from(rect.width) > i64::from(display.width)
        || y + i64::from(rect.height) > i64::from(display.height)
    {
        return None;
    }
    Some(Rect {
        x: x as u32,
        y: y as u32,
        ..rect
    })
}

/// 跨屏窗口的控制条放在可见面积最大的显示器上；返回虚拟桌面图片内的交集。
/// 该裁剪仅用于辅助窗口布局，WGC 仍采集完整窗口，不能据此裁剪视频。
pub fn display_intersection(
    rect: Rect,
    origin: (i32, i32),
    displays: &[Display],
) -> Option<Rect> {
    displays
        .iter()
        .filter_map(|d| {
            let left = i64::from(rect.x).max(i64::from(d.x) - i64::from(origin.0));
            let top = i64::from(rect.y).max(i64::from(d.y) - i64::from(origin.1));
            let right = (i64::from(rect.x) + i64::from(rect.width))
                .min(i64::from(d.x) - i64::from(origin.0) + i64::from(d.width));
            let bottom = (i64::from(rect.y) + i64::from(rect.height))
                .min(i64::from(d.y) - i64::from(origin.1) + i64::from(d.height));
            (right > left && bottom > top).then(|| Rect {
                x: left as u32,
                y: top as u32,
                width: (right - left) as u32,
                height: (bottom - top) as u32,
            })
        })
        .max_by_key(|r| u64::from(r.width) * u64::from(r.height))
}

/// Windows 使用物理像素拼接，不按各屏 DPI 再缩放位图。
/// 其他平台暂沿用主屏路径，避免将 macOS 点坐标与 Retina 像素直接混合。
#[cfg(windows)]
pub fn capture(primary_only: bool, include_cursor: bool, snap: bool) -> Result<Desktop, String> {
    let (mut desktop, request) = capture_deferred(primary_only, include_cursor, snap)?;
    if let Some(request) = request {
        let found = request.collect();
        windows::merge_accessibility(&mut desktop.targets, found);
    }
    Ok(desktop)
}

/// 与 [`capture`] 相同，但不立即枚举 UI Automation 控件候选，而是返回采集请求，
/// 让调用方先显示截图浮层、再在后台补充（控件枚举常占拍屏总耗时的大半）。
#[cfg(windows)]
pub fn capture_deferred(
    primary_only: bool,
    include_cursor: bool,
    snap: bool,
) -> Result<(Desktop, Option<windows::AccessibilityRequest>), String> {
    let mut desktop = capture_screen(primary_only, include_cursor)?;
    if primary_only || !snap {
        return Ok((desktop, None));
    }
    let snapshot = window_snapshot((desktop.x, desktop.y), desktop.image.dimensions())?;
    desktop.targets = snapshot.targets;
    desktop.windows = snapshot.windows;
    Ok((desktop, Some(snapshot.accessibility)))
}

/// 一台显示器的画面；屏幕尺寸或坐标与枚举结果不一致时报错，避免拼错位置。
#[cfg(windows)]
fn monitor_shot(monitor: &xcap::Monitor, expected: &Display) -> Result<RgbaImage, String> {
    let shot = monitor.capture_image().map_err(|e| e.to_string())?;
    let now = (
        monitor.x().map_err(|e| e.to_string())?,
        monitor.y().map_err(|e| e.to_string())?,
        monitor.width().map_err(|e| e.to_string())?,
        monitor.height().map_err(|e| e.to_string())?,
    );
    if now != (expected.x, expected.y, expected.width, expected.height)
        || shot.dimensions() != (expected.width, expected.height)
    {
        return Err("显示器尺寸发生变化或像素坐标不匹配，请重新截图。".into());
    }
    Ok(shot)
}

/// 只拍屏（不枚举窗口）：多台显示器并行抓取后按物理像素拼接；只有一台时直接使用其画面，省去整幅复制。
#[cfg(windows)]
pub fn capture_screen(primary_only: bool, include_cursor: bool) -> Result<Desktop, String> {
    let _dpi = windows::PhysicalDpi::enter()?;
    let monitors = xcap::Monitor::all().map_err(|e| e.to_string())?;
    let mut chosen = Vec::new();
    for monitor in monitors {
        let primary = monitor.is_primary().map_err(|e| e.to_string())?;
        if primary_only && !primary {
            continue;
        }
        let display = Display {
            x: monitor.x().map_err(|e| e.to_string())?,
            y: monitor.y().map_err(|e| e.to_string())?,
            width: monitor.width().map_err(|e| e.to_string())?,
            height: monitor.height().map_err(|e| e.to_string())?,
            primary,
            scale: f64::from(monitor.scale_factor().map_err(|e| e.to_string())?),
        };
        chosen.push((monitor, display));
    }
    chosen.sort_by_key(|(_, d)| (d.x, d.y, d.width, d.height));
    let displays: Vec<Display> = chosen.iter().map(|(_, d)| d.clone()).collect();
    let x = displays.iter().map(|d| d.x).min().ok_or("没有可用显示器。")?;
    let y = displays.iter().map(|d| d.y).min().ok_or("没有可用显示器。")?;
    let right = displays
        .iter()
        .map(|d| i64::from(d.x) + i64::from(d.width))
        .max()
        .unwrap();
    let bottom = displays
        .iter()
        .map(|d| i64::from(d.y) + i64::from(d.height))
        .max()
        .unwrap();
    let width = u32::try_from(right - i64::from(x)).map_err(|_| "桌面宽度超出限制。")?;
    let height = u32::try_from(bottom - i64::from(y)).map_err(|_| "桌面高度超出限制。")?;
    if u64::from(width) * u64::from(height) > 64_000_000 || width == 0 || height == 0 {
        return Err("虚拟桌面超过 6400 万像素，请降低屏幕分辨率或减少显示器。".into());
    }
    let mut image = if let [(monitor, display)] = chosen.as_slice() {
        // 唯一一台显示器的画面就是整个桌面。
        monitor_shot(monitor, display)?
    } else {
        // HMONITOR 不能跨线程传递：各线程按坐标重新找到自己的显示器；DPI 上下文按线程生效，需各自进入。
        let shots = std::thread::scope(|scope| {
            let workers: Vec<_> = displays
                .iter()
                .map(|display| {
                    scope.spawn(move || -> Result<RgbaImage, String> {
                        let _dpi = windows::PhysicalDpi::enter()?;
                        let monitors = xcap::Monitor::all().map_err(|e| e.to_string())?;
                        let monitor = monitors
                            .iter()
                            .find(|m| {
                                (m.x().ok(), m.y().ok(), m.width().ok(), m.height().ok())
                                    == (Some(display.x), Some(display.y), Some(display.width), Some(display.height))
                            })
                            .ok_or("显示器尺寸发生变化或像素坐标不匹配，请重新截图。")?;
                        monitor_shot(monitor, display)
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap_or_else(|_| Err("抓取显示器画面时出错。".into())))
                .collect::<Result<Vec<_>, String>>()
        })?;
        let mut image = RgbaImage::from_pixel(width, height, image::Rgba([0, 0, 0, 255]));
        for (shot, display) in shots.iter().zip(&displays) {
            image::imageops::replace(
                &mut image,
                shot,
                i64::from(display.x) - i64::from(x),
                i64::from(display.y) - i64::from(y),
            );
        }
        image
    };
    if include_cursor {
        windows::draw_cursor(&mut image, x, y)?;
    }
    Ok(Desktop {
        image,
        x,
        y,
        displays,
        targets: Vec::new(),
        windows: Vec::new(),
        include_cursor,
    })
}

/// 截图吸附用的窗口候选（前后层次顺序）、其 Win32 子控件，以及后台补充 UI Automation 控件的请求。
#[cfg(windows)]
pub struct WindowSnapshot {
    pub targets: Vec<Target>,
    pub windows: Vec<NativeWindow>,
    pub accessibility: windows::AccessibilityRequest,
    /// 枚举结束时的光标位置（全局物理像素），供浮层先显示、候选后到时刷新高亮。
    pub cursor: Option<(i32, i32)>,
}

#[cfg(windows)]
impl WindowSnapshot {
    /// 悬停探测请求；没有窗口候选时为 None。
    pub fn hover_probe(&self) -> Option<HoverProbe> {
        Some(self.accessibility.clone())
            .filter(|request| request.has_roots())
            .map(|inner| HoverProbe { inner })
    }
}

/// 枚举 `origin`、`size` 所示虚拟桌面内的可见窗口。可在截图浮层显示后再调用：本应用自己的窗口不参与吸附。
#[cfg(windows)]
pub fn window_snapshot(origin: (i32, i32), size: (u32, u32)) -> Result<WindowSnapshot, String> {
    let _dpi = windows::PhysicalDpi::enter()?;
    let mut targets = Vec::new();
    let mut found = Vec::new();
    for window in windows::application_windows()?.into_iter().take(256) {
        let visible = window.is_visible()
            && !window.is_minimized().unwrap_or(true)
            && !window.id().is_ok_and(windows::is_cloaked);
        let on_screen = if visible {
            window
                .x()
                .and_then(|wx| Ok((wx, window.y()?, window.width()?, window.height()?)))
                .ok()
                .and_then(|(wx, wy, ww, wh)| clipped(wx, wy, ww, wh, origin, size))
        } else {
            None
        };
        let Some(rect) = on_screen else {
            continue;
        };
        let index = found.len();
        targets.push(Target {
            rect,
            kind: "window",
            window_index: index,
            recording_only: false,
            title: window.title().unwrap_or_default().chars().take(160).collect(),
            app_name: window.app_name().unwrap_or_default().chars().take(80).collect(),
        });
        if let Ok(id) = window.id() {
            let budget = 4096usize.saturating_sub(targets.len());
            targets.extend(windows::elements(id, index, rect, origin, size).into_iter().take(budget));
        }
        found.push(window);
    }
    let accessibility = windows::accessibility_request(&found, &targets, origin, size);
    Ok(WindowSnapshot { targets, windows: found, accessibility, cursor: windows::cursor_position() })
}

#[cfg(target_os = "macos")]
#[path = "desktop_cursor_macos.rs"]
mod cursor;
#[cfg(target_os = "macos")]
#[path = "desktop_accessibility_macos.rs"]
mod accessibility;
#[cfg(not(any(windows, target_os = "macos")))]
#[path = "desktop_linux.rs"]
mod linux;
#[cfg(not(any(windows, target_os = "macos")))]
pub use linux::capture;
#[cfg(not(any(windows, target_os = "macos")))]
#[path = "desktop_accessibility_linux.rs"]
mod accessibility_linux;
#[cfg(target_os = "linux")]
#[path = "wayland/mod.rs"]
pub mod wayland;
#[cfg(not(any(windows, target_os = "macos")))]
pub use linux::window_frame_of as linux_window_frame;

/// 把当前光标叠加到截图上；`origin` 为截图左上角的全局点坐标。读不到光标时保持原图。
#[cfg(target_os = "macos")]
fn draw_cursor(image: &mut RgbaImage, origin: (f64, f64), scale: f64) {
    if let Some(cursor) = cursor::current(origin, scale) {
        image::imageops::overlay(image, &cursor.image, cursor.left, cursor.top);
    }
}

/// macOS 截取鼠标所在的那块屏幕（无鼠标位置时回退主屏）。
/// 一个蒙层窗口不能跨越多块各自拥有桌面空间的显示器，因此先按屏截取，跨屏框选另行实现。
/// Display 的 x/y 为“点坐标 × 该屏实际缩放”，宽高为 Retina 像素，scale 为像素/点之比；
/// 调用方据此把蒙层放到点坐标 (x/scale, y/scale)，不依赖窗口当前所在屏的缩放。
#[cfg(target_os = "macos")]
pub fn capture(primary_only: bool, include_cursor: bool, snap: bool) -> Result<Desktop, String> {
    let monitors = xcap::Monitor::all().map_err(crate::platform::capture_error)?;
    let cursor = (!primary_only)
        .then(crate::macos::cursor_point)
        .flatten();
    // 点坐标的屏幕边界；任一属性读取失败的显示器直接跳过，不影响其余屏幕。
    let bounds = |m: &xcap::Monitor| -> Option<(f64, f64, f64, f64)> {
        Some((
            f64::from(m.x().ok()?),
            f64::from(m.y().ok()?),
            f64::from(m.width().ok()?),
            f64::from(m.height().ok()?),
        ))
    };
    let under_cursor = cursor.and_then(|(cx, cy)| {
        monitors.iter().find(|&m| {
            bounds(m).is_some_and(|(x, y, w, h)| cx >= x && cx < x + w && cy >= y && cy < y + h)
        })
    });
    let monitor = under_cursor
        .or_else(|| monitors.iter().find(|m| m.is_primary().unwrap_or(false)))
        .or(monitors.first())
        .ok_or("未找到可用显示器，请检查显示器连接。")?;
    let (x, y, width, _) = bounds(monitor).ok_or("读取显示器位置失败。")?;
    let mut image = monitor
        .capture_image()
        .map_err(crate::platform::capture_error)?;
    // 以实际像素宽度反推缩放，比系统报告的 scale_factor 更贴合截图位图（含缩放分辨率模式）。
    let scale = if width > 0.0 {
        f64::from(image.width()) / width
    } else {
        1.0
    };
    let (origin_x, origin_y) = ((x * scale).round() as i32, (y * scale).round() as i32);
    if include_cursor {
        draw_cursor(&mut image, (x, y), scale);
    }
    let size = image.dimensions();
    let mut desktop = Desktop {
        x: origin_x,
        y: origin_y,
        displays: vec![Display {
            x: origin_x,
            y: origin_y,
            width: image.width(),
            height: image.height(),
            primary: monitor.is_primary().unwrap_or(false),
            scale,
        }],
        image,
        targets: Vec::new(),
        windows: Vec::new(),
        include_cursor,
    };
    if snap && !primary_only {
        snap_windows(&mut desktop, scale, size);
    }
    Ok(desktop)
}

/// 点坐标的窗口边界换算为截图像素：与蒙层原点使用同一缩放和取整，
/// 原生窗口截图（native_window_inner）也按此换算，两者才能逐像素对齐。
#[cfg(target_os = "macos")]
fn window_pixels(window: &NativeWindow, scale: f64) -> Option<(i32, i32, u32, u32)> {
    let px = |value: f64| (value * scale).round();
    Some((
        px(f64::from(window.x().ok()?)) as i32,
        px(f64::from(window.y().ok()?)) as i32,
        px(f64::from(window.width().ok()?)) as u32,
        px(f64::from(window.height().ok()?)) as u32,
    ))
}

/// 吸附候选只取普通层级、位于本屏且未最小化的窗口；顺序沿用系统的前后层次（前者在上）。
/// 授予“辅助功能”权限后，再从这些窗口的辅助功能树补充控件候选。
#[cfg(target_os = "macos")]
fn snap_windows(desktop: &mut Desktop, scale: f64, size: (u32, u32)) {
    let Ok(windows) = xcap::Window::all() else {
        return;
    };
    let normal = crate::macos::normal_window_ids();
    let own = std::process::id();
    for window in windows.into_iter().take(256) {
        let eligible = window.id().is_ok_and(|id| normal.contains(&id))
            && window.pid().is_ok_and(|pid| pid != own)
            && !window.is_minimized().unwrap_or(true);
        // 小于 40 点的窗口多为工具提示或浮标，吸附反而干扰框选。
        let Some(rect) = eligible
            .then(|| window_pixels(&window, scale))
            .flatten()
            .filter(|(_, _, w, h)| f64::from(*w) >= 40.0 * scale && f64::from(*h) >= 40.0 * scale)
            .and_then(|(wx, wy, ww, wh)| clipped(wx, wy, ww, wh, (desktop.x, desktop.y), size))
        else {
            continue;
        };
        let index = desktop.windows.len();
        desktop.targets.push(Target {
            rect,
            kind: "window",
            window_index: index,
            recording_only: false,
            title: window.title().unwrap_or_default().chars().take(160).collect(),
            app_name: window.app_name().unwrap_or_default().chars().take(80).collect(),
        });
        desktop.windows.push(window);
    }
    let origin = (desktop.x, desktop.y);
    accessibility::collect(&desktop.windows, &mut desktop.targets, origin, size, scale);
}

/// 画中画的抓帧来源：先用 PrintWindow；画面全黑（硬件加速的全屏视频、游戏、UWP 等）时改用
/// Windows Graphics Capture，并保留该会话逐帧取画面。贴图关闭时随之释放。
/// Windows 上实时画面由 DWM 缩略图（[`live`]）显示，这里只在复制、保存等需要像素时抓一帧；
/// 其他平台由贴图逐帧调用。只接受截图会话已识别的窗口，不接受任意窗口句柄。
/// 屏幕区域来源用 WGC（Windows）或 ScreenCaptureKit（macOS）采集区域所在的显示器并裁出区域，
/// 由贴图逐帧调用。macOS 的窗口来源同样用 ScreenCaptureKit 持续采集，建立失败时退回逐帧截取窗口。
pub struct Mirror {
    source: LiveSource,
    #[cfg(windows)]
    grabber: Option<crate::recording::capture::WindowGrabber>,
    #[cfg(target_os = "linux")]
    grabber: Option<crate::recording::capture::RegionGrabber>,
    #[cfg(target_os = "macos")]
    stream: Option<live::Stream>,
    /// 窗口来源建立采集流失败（例如系统拒绝）：之后逐帧截取窗口，不再反复尝试。
    #[cfg(target_os = "macos")]
    polling: bool,
    /// 窗口来源曾成功建立过采集流。
    #[cfg(target_os = "macos")]
    streamed: bool,
}

/// 画中画显示什么。
#[derive(Clone)]
pub enum LiveSource {
    /// 截图会话识别出的窗口：跟随窗口内容，被遮挡也能显示。
    Window(NativeWindow),
    /// 屏幕上的固定区域（全局物理像素）：显示该区域当前的桌面画面，被遮挡时显示遮挡它的窗口。
    /// 只支持 Windows 与 macOS，且区域须在一块显示器内；`scale` 为该显示器的像素/点之比
    /// （macOS 据此换算回点坐标，Windows 不使用）。
    Region { x: i32, y: i32, width: u32, height: u32, scale: f64 },
}

/// 当前平台是否支持屏幕区域的画中画：贴图自身必须能排除在采集之外
/// （Windows 10 2004 起的 WDA_EXCLUDEFROMCAPTURE，macOS 的 ScreenCaptureKit 过滤器，
/// X11 在运行合成管理器时逐帧剔除本应用窗口；Wayland 不支持）。
pub fn live_region_supported() -> bool {
    #[cfg(target_os = "linux")]
    return x11_composited();
    #[cfg(not(target_os = "linux"))]
    cfg!(any(windows, target_os = "macos"))
}

/// X11 会话是否运行着合成管理器。截图工具栏每次绘制都会询问，结果缓存几秒；
/// 合成管理器可以随时启停，过期后重新查询。
#[cfg(target_os = "linux")]
fn x11_composited() -> bool {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    let Ok(mut cache) = CACHE.lock() else {
        return false;
    };
    if let Some((at, composited)) = *cache {
        if at.elapsed() < Duration::from_secs(5) {
            return composited;
        }
    }
    let composited = !crate::x11::wayland() && crate::x11::X11::connect().is_ok_and(|x11| x11.composited());
    *cache = Some((Instant::now(), composited));
    composited
}

impl Mirror {
    pub fn new(source: LiveSource) -> Self {
        Self {
            source,
            #[cfg(any(windows, target_os = "linux"))]
            grabber: None,
            #[cfg(target_os = "macos")]
            stream: None,
            #[cfg(target_os = "macos")]
            polling: false,
            #[cfg(target_os = "macos")]
            streamed: false,
        }
    }

    /// 画面来自持续采集的流，可以高频取帧；逐帧截取窗口时为 false，调用方应放慢节奏。
    pub fn streaming(&self) -> bool {
        #[cfg(target_os = "macos")]
        return matches!(self.source, LiveSource::Region { .. }) || !self.polling;
        #[cfg(not(target_os = "macos"))]
        matches!(self.source, LiveSource::Region { .. })
    }

    /// 取一帧。窗口来源语义同 [`mirror_window`]；区域来源返回区域当前画面。
    /// 持续采集的来源在画面没有变化时返回 `Ok(None)`，调用方保留上一帧。
    pub fn frame(&mut self) -> Result<Option<RgbaImage>, String> {
        let window = match &self.source {
            LiveSource::Window(window) => window,
            LiveSource::Region { x, y, width, height, scale } => {
                let (x, y, width, height, scale) = (*x, *y, *width, *height, *scale);
                return self.region_frame(x, y, width, height, scale);
            }
        };
        #[cfg(target_os = "macos")]
        if !self.polling {
            let window = window.clone();
            return self.window_stream_frame(&window);
        }
        #[cfg(windows)]
        if self.grabber.is_some() {
            if window.is_minimized().map_err(|e| e.to_string())? {
                return Ok(None);
            }
            let size = (window.width().map_err(|e| e.to_string())?, window.height().map_err(|e| e.to_string())?);
            let grabber = self.grabber.as_mut().expect("grabber");
            return match grabber.frame(std::time::Duration::from_millis(500)) {
                Ok(image) => Ok(Some(fit_window(image, size))),
                // 会话失效：下一帧重新从 PrintWindow 判断。
                Err(error) => {
                    self.grabber = None;
                    Err(error)
                }
            };
        }
        let image = mirror_window(window)?;
        #[cfg(windows)]
        if image.as_ref().is_some_and(looks_blank) {
            let (id, pid) = (window.id()?, window.pid()?);
            match crate::recording::capture::WindowGrabber::new(id, pid) {
                Ok(grabber) => {
                    self.grabber = Some(grabber);
                    return self.frame();
                }
                // 两种方式都读不到画面：报错让贴图保留上一帧，不换成黑图。
                Err(error) => {
                    log::warn!("event=capture.mirror_wgc_failed error={error}");
                    return Err(UNREADABLE.into());
                }
            }
        }
        Ok(image)
    }

    /// 区域来源的一帧：首次调用时建立显示器采集会话，之后复用；会话失效时下一帧重建。
    #[cfg(windows)]
    fn region_frame(&mut self, x: i32, y: i32, width: u32, height: u32, _scale: f64) -> Result<Option<RgbaImage>, String> {
        if self.grabber.is_none() {
            self.grabber = Some(crate::recording::capture::WindowGrabber::region(x, y, width, height)?);
        }
        let grabber = self.grabber.as_mut().expect("grabber");
        match grabber.frame(std::time::Duration::from_millis(500)) {
            Ok(image) => Ok(Some(image)),
            Err(error) => {
                self.grabber = None;
                Err(error)
            }
        }
    }

    /// 区域来源（macOS）：首次调用时建立采集流，之后复用；流失效时下一帧重建。
    #[cfg(target_os = "macos")]
    fn region_frame(&mut self, x: i32, y: i32, width: u32, height: u32, scale: f64) -> Result<Option<RgbaImage>, String> {
        if self.stream.is_none() {
            self.stream = Some(live::Stream::region(x, y, width, height, scale)?);
        }
        self.stream_frame()
    }

    /// 区域来源（X11）：首次调用时连接 X 服务器并准备取样，之后复用；失败时下一帧重建。
    #[cfg(target_os = "linux")]
    fn region_frame(&mut self, x: i32, y: i32, width: u32, height: u32, _scale: f64) -> Result<Option<RgbaImage>, String> {
        if self.grabber.is_none() {
            self.grabber = Some(crate::recording::capture::RegionGrabber::new(x, y, width, height)?);
        }
        let grabber = self.grabber.as_mut().expect("grabber");
        match grabber.frame() {
            Ok(image) => Ok(Some(image)),
            Err(error) => {
                self.grabber = None;
                Err(error)
            }
        }
    }

    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    fn region_frame(&mut self, _x: i32, _y: i32, _width: u32, _height: u32, _scale: f64) -> Result<Option<RgbaImage>, String> {
        Err("当前平台暂不支持区域画中画。".into())
    }

    /// 窗口来源（macOS）：ScreenCaptureKit 持续采集窗口本身。窗口最小化时保留上一帧；
    /// 窗口改变大小时按新尺寸重建流，贴图随新画面重排。首次建立失败就改为逐帧截取窗口。
    #[cfg(target_os = "macos")]
    fn window_stream_frame(&mut self, window: &NativeWindow) -> Result<Option<RgbaImage>, String> {
        if window.is_minimized().map_err(|e| e.to_string())? {
            return Ok(None);
        }
        let points = (window.width().map_err(|e| e.to_string())?, window.height().map_err(|e| e.to_string())?);
        if self.stream.as_ref().is_some_and(|stream| stream.points() != Some(points)) {
            self.stream = None;
        }
        if self.stream.is_none() {
            let scale = window
                .current_monitor()
                .ok()
                .and_then(|monitor| monitor.scale_factor().ok())
                .map(f64::from)
                .filter(|scale| *scale > 0.0)
                .unwrap_or(1.0);
            match live::Stream::window(window.id().map_err(|e| e.to_string())?, points, scale) {
                Ok(stream) => {
                    self.stream = Some(stream);
                    self.streamed = true;
                }
                // 用过采集流之后的重建失败（窗口刚关闭等）照常报错，由贴图累计失败次数。
                Err(error) if self.streamed => return Err(error),
                Err(error) => {
                    log::warn!("event=capture.mirror_stream_failed error={error}");
                    self.polling = true;
                    return mirror_window(window);
                }
            }
        }
        self.stream_frame()
    }

    #[cfg(target_os = "macos")]
    fn stream_frame(&mut self) -> Result<Option<RgbaImage>, String> {
        let stream = self.stream.as_mut().expect("stream");
        match stream.frame(std::time::Duration::from_millis(1000)) {
            Ok(image) => Ok(image),
            // 流失效：下一帧重建。
            Err(error) => {
                self.stream = None;
                Err(error)
            }
        }
    }
}

/// PrintWindow 只给黑图、WGC 也取不到时的提示：保留原截图，不换成黑图。
#[cfg(windows)]
const UNREADABLE: &str = "无法读取该窗口的画面（硬件加速或受保护内容），已保留原截图。";

/// PrintWindow 的结果内容区几乎全黑：硬件加速画面常见，换 WGC 重取（真是黑色窗口时结果相同）。
/// 只看四边各内缩 1/8 的内部：PrintWindow 常常画出标题栏、边框或状态栏，内容区却是黑的，
/// 按整图统计会被这些边缘拉过阈值而漏判。
#[cfg(windows)]
fn looks_blank(image: &RgbaImage) -> bool {
    let (w, h) = image.dimensions();
    let (x0, x1) = (w / 8, w - w / 8);
    let (y0, y1) = (h / 8, h - h / 8);
    let step_x = ((x1 - x0) / 64).max(1);
    let step_y = ((y1 - y0) / 64).max(1);
    let (mut total, mut lit) = (0u32, 0u32);
    for y in (y0..y1).step_by(step_y as usize) {
        for x in (x0..x1).step_by(step_x as usize) {
            let p = image.get_pixel(x, y);
            total += 1;
            if p[0] > 8 || p[1] > 8 || p[2] > 8 {
                lit += 1;
            }
        }
    }
    total > 0 && lit * 200 < total
}

/// WGC 帧与窗口可见尺寸对齐：更大时裁掉右下多出的部分；更小（窗口刚放大、新帧未到）时先拉伸补齐。
#[cfg(windows)]
fn fit_window(image: RgbaImage, (width, height): (u32, u32)) -> RgbaImage {
    if image.dimensions() == (width, height) {
        image
    } else if image.width() >= width && image.height() >= height {
        image::imageops::crop_imm(&image, 0, 0, width, height).to_image()
    } else {
        image::imageops::resize(&image, width, height, image::imageops::FilterType::Triangle)
    }
}

/// 用 WGC 取窗口当前画面一帧（原生窗口截图在 PrintWindow 给出黑图时使用）。
#[cfg(windows)]
fn grab_window(window: &NativeWindow, size: (u32, u32)) -> Result<RgbaImage, String> {
    let mut grabber = crate::recording::capture::WindowGrabber::new(window.id()?, window.pid()?)?;
    Ok(fit_window(grabber.frame(std::time::Duration::from_millis(1500))?, size))
}

/// 画中画的一帧：重抓窗口内容（被遮挡的部分也能取到），不含光标。
/// 由贴图自己的后台任务调用，目标无响应时只卡住这一张贴图的下一帧。
/// 窗口最小化时返回 `Ok(None)`，调用方保留上一帧。
pub fn mirror_window(window: &NativeWindow) -> Result<Option<RgbaImage>, String> {
    if window.is_minimized().map_err(|e| e.to_string())? {
        return Ok(None);
    }
    native_window_inner(window, false).map(|(image, _, _)| Some(image))
}

fn native_window_inner(
    window: &NativeWindow,
    include_cursor: bool,
) -> Result<(RgbaImage, i32, i32), String> {
    #[cfg(windows)]
    let _dpi = windows::PhysicalDpi::enter()?;
    if window.is_minimized().map_err(|e| e.to_string())? {
        return Err("目标窗口已最小化，请重新截图。".into());
    }
    // macOS 的点坐标需换算为像素，单独处理；X11 需按外框补齐窗口装饰。
    #[cfg(target_os = "macos")]
    return native_window_points(window, include_cursor);
    #[cfg(not(any(windows, target_os = "macos")))]
    return linux::native_window(window, include_cursor);
    #[cfg(windows)]
    let x = window.x().map_err(|e| e.to_string())?;
    #[cfg(windows)]
    let y = window.y().map_err(|e| e.to_string())?;
    #[cfg(windows)]
    if u64::from(window.width().map_err(|e| e.to_string())?)
        * u64::from(window.height().map_err(|e| e.to_string())?)
        > 64_000_000
    {
        return Err("窗口超过 6400 万像素，请缩小窗口后重试。".into());
    }
    #[cfg(windows)]
    let size = (window.width().map_err(|e| e.to_string())?, window.height().map_err(|e| e.to_string())?);
    // PrintWindow 失败或只给出黑图（硬件加速的全屏画面）时，改用 WGC 取合成后的画面。
    #[cfg(windows)]
    let mut image = match windows::capture_window(window.id().map_err(|e| e.to_string())?, x, y, size.0, size.1) {
        Ok(image) if !looks_blank(&image) => image,
        printed => match grab_window(window, size) {
            Ok(image) => image,
            Err(error) => {
                log::warn!("event=capture.native_wgc_failed error={error}");
                // PrintWindow 本身失败时报它的错；只给出黑图时也报错，调用方保留原截图，不贴回黑图。
                printed?;
                return Err(UNREADABLE.into());
            }
        },
    };
    #[cfg(windows)]
    if image.dimensions()
        != (
            window.width().map_err(|e| e.to_string())?,
            window.height().map_err(|e| e.to_string())?,
        )
    {
        return Err("原生窗口图片与窗口尺寸不一致，请使用区域截图。".into());
    }
    #[cfg(windows)]
    if include_cursor {
        windows::draw_cursor(&mut image, x, y)?;
    }
    #[cfg(windows)]
    return Ok((image, x, y));
}

/// macOS 的窗口边界是点坐标，截图位图却是 Retina 像素：按位图宽度反推该屏缩放，
/// 再用 window_pixels 的同一取整规则得到像素位置，与截图会话中的候选框逐像素一致。
#[cfg(target_os = "macos")]
fn native_window_points(
    window: &NativeWindow,
    include_cursor: bool,
) -> Result<(RgbaImage, i32, i32), String> {
    let image = window
        .capture_image()
        .map_err(|e| format!("原生窗口截图失败：{e}"))?;
    let width = window.width().map_err(|e| e.to_string())?;
    if width == 0 {
        return Err("原生窗口图片与窗口尺寸不一致，请使用区域截图。".into());
    }
    let scale = f64::from(image.width()) / f64::from(width);
    let (x, y, w, h) = window_pixels(window, scale).ok_or("读取窗口位置失败。")?;
    // 宽度按定义一致；高度允许 1 像素取整误差，超出说明窗口在截图过程中改变了尺寸。
    if w != image.width() || h.abs_diff(image.height()) > 1 {
        return Err("原生窗口图片与窗口尺寸不一致，请使用区域截图。".into());
    }
    let mut image = if h == image.height() {
        image
    } else {
        image::imageops::resize(&image, w, h, image::imageops::FilterType::Nearest)
    };
    if include_cursor {
        // 与 window_pixels 一致：窗口原点的全局点坐标即像素位置除以缩放。
        let origin = (f64::from(x) / scale, f64::from(y) / scale);
        draw_cursor(&mut image, origin, scale);
    }
    Ok((image, x, y))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn black_print_window_results_switch_to_wgc_and_frames_fit_the_window() {
        let mut image = RgbaImage::from_pixel(400, 300, image::Rgba([0, 0, 0, 255]));
        assert!(looks_blank(&image), "全黑画面改用 WGC");
        for x in 0..400 {
            for y in 0..30 {
                image.put_pixel(x, y, image::Rgba([240, 240, 240, 255]));
            }
        }
        assert!(looks_blank(&image), "只有标题栏、内容区全黑时也改用 WGC");
        for x in 100..300 {
            for y in 120..180 {
                image.put_pixel(x, y, image::Rgba([240, 240, 240, 255]));
            }
        }
        assert!(!looks_blank(&image), "内容区有画面时沿用 PrintWindow");
        assert_eq!(fit_window(image.clone(), (400, 300)).dimensions(), (400, 300));
        let cropped = fit_window(image.clone(), (390, 290));
        assert_eq!((cropped.dimensions(), cropped.get_pixel(0, 0)[0]), ((390, 290), 240), "多出的右下部分裁掉");
        assert_eq!(fit_window(image, (420, 310)).dimensions(), (420, 310), "偏小时补齐到窗口尺寸");
    }
    #[test]
    fn cross_screen_window_placement_uses_largest_visible_intersection() {
        let displays = vec![
            Display {
                x: -1920,
                y: -200,
                width: 1920,
                height: 1080,
                primary: false,
                scale: 1.25,
            },
            Display {
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
                primary: true,
                scale: 1.5,
            },
        ];
        let window = Rect {
            x: 1800,
            y: 100,
            width: 600,
            height: 500,
        };
        let placement = display_intersection(window, (-1920, -200), &displays).unwrap();
        assert_eq!(
            (placement.x, placement.y, placement.width, placement.height),
            (1920, 200, 480, 400)
        );
        assert!(within_display(placement, (-1920, -200), &displays[1]).is_some());
        assert!(display_intersection(
            Rect {
                x: 2100,
                y: 0,
                width: 40,
                height: 40
            },
            (-1920, -200),
            &displays
        )
        .is_none());
    }
    #[test]
    fn secondary_region_uses_physical_pixels_with_negative_xy_and_mixed_dpi() {
        let display = Display {
            x: -1920,
            y: -200,
            width: 1920,
            height: 1080,
            primary: false,
            scale: 1.25,
        };
        let rect = Rect {
            x: 80,
            y: 40,
            width: 400,
            height: 300,
        };
        let local = within_display(rect, (-1920, -200), &display).unwrap();
        assert_eq!(
            (local.x, local.y, local.width, local.height),
            (80, 40, 400, 300)
        );
        assert!(within_display(
            Rect { x: 1800, ..rect },
            (-1920, -200),
            &display
        )
        .is_none());
        // DPI 只用于浮窗布局，不能改变截图像素和来源内偏移。
        let other_scale = Display {
            scale: 1.75,
            ..display
        };
        let other = within_display(rect, (-1920, -200), &other_scale).unwrap();
        assert_eq!(
            (other.x, other.y, other.width, other.height),
            (80, 40, 400, 300)
        );
    }
    #[test]
    fn clips_negative_origin_and_offscreen_window() {
        let r = clipped(-2000, -100, 300, 200, (-1920, 0), (4480, 1440)).unwrap();
        assert_eq!((r.x, r.y, r.width, r.height), (0, 0, 220, 100));
        assert!(clipped(5000, 0, 20, 20, (-1920, 0), (4480, 1440)).is_none());
    }
    #[test]
    fn primary_region_translates_and_rejects_cross_screen() {
        let display = Display {
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
            primary: true,
            scale: 1.5,
        };
        let rect = Rect {
            x: 2000,
            y: 200,
            width: 400,
            height: 300,
        };
        let local = within_display(rect, (-1920, -100), &display).unwrap();
        assert_eq!(
            (local.x, local.y, local.width, local.height),
            (80, 100, 400, 300)
        );
        assert!(within_display(
            Rect { x: 1800, ..rect },
            (-1920, -100),
            &display
        )
        .is_none());
        assert!(within_display(
            Rect {
                width: 3000,
                ..rect
            },
            (-1920, -100),
            &display
        )
        .is_none());
    }
}
