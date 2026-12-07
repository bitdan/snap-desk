//! Win32 元素边界与光标合成；所有系统资源在失败路径上也由 Drop 释放。
use super::{same_bounds, Elements, Target};
use image::RgbaImage;
#[path = "desktop_accessibility.rs"]
mod accessibility;
use windows::{
    core::{BOOL, PWSTR},
    Win32::{
        Foundation::{CloseHandle, HWND, LPARAM, RECT},
        Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS},
        Graphics::Gdi::*,
        System::Threading::{
            OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
            PROCESS_QUERY_LIMITED_INFORMATION,
        },
        UI::{HiDpi::*, WindowsAndMessaging::*},
    },
};

/// 自己保存 HWND 与首次枚举的 PID，避免枚举库丢弃托盘窗口，也防止句柄被复用后录错应用。
#[derive(Clone)]
pub struct AppWindow {
    id: u32,
    pid: u32,
    title: String,
    app_name: String,
}
impl AppWindow {
    fn hwnd(&self) -> HWND {
        HWND(self.id as usize as *mut _)
    }
    fn validate(&self) -> Result<(), String> {
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(self.hwnd(), Some(&mut pid));
        }
        if pid != self.pid || !unsafe { IsWindow(Some(self.hwnd())) }.as_bool() {
            return Err("应用窗口已关闭或被替换，请重新选择。".into());
        }
        Ok(())
    }
    fn bounds(&self) -> Result<RECT, String> {
        self.validate()?;
        let mut rect = RECT::default();
        unsafe {
            if DwmGetWindowAttribute(
                self.hwnd(),
                DWMWA_EXTENDED_FRAME_BOUNDS,
                &mut rect as *mut RECT as *mut _,
                std::mem::size_of::<RECT>() as u32,
            )
            .is_err()
            {
                GetWindowRect(self.hwnd(), &mut rect).map_err(|e| e.to_string())?;
            }
        }
        if rect.right <= rect.left || rect.bottom <= rect.top {
            return Err("应用窗口尺寸无效。".into());
        }
        Ok(rect)
    }
    pub fn id(&self) -> Result<u32, String> {
        self.validate()?;
        Ok(self.id)
    }
    pub fn pid(&self) -> Result<u32, String> {
        self.validate()?;
        Ok(self.pid)
    }
    pub fn title(&self) -> Result<String, String> {
        Ok(self.title.clone())
    }
    pub fn app_name(&self) -> Result<String, String> {
        Ok(self.app_name.clone())
    }
    pub fn x(&self) -> Result<i32, String> {
        Ok(self.bounds()?.left)
    }
    pub fn y(&self) -> Result<i32, String> {
        Ok(self.bounds()?.top)
    }
    pub fn width(&self) -> Result<u32, String> {
        let r = self.bounds()?;
        Ok((r.right - r.left) as u32)
    }
    pub fn height(&self) -> Result<u32, String> {
        let r = self.bounds()?;
        Ok((r.bottom - r.top) as u32)
    }
    pub fn is_minimized(&self) -> Result<bool, String> {
        self.validate()?;
        Ok(unsafe { IsIconic(self.hwnd()) }.as_bool())
    }
    pub fn is_visible(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd()) }.as_bool()
    }
}

/// 用进程可执行文件名标识应用；查询权限不足时仍保留窗口，标题足以供用户识别。
fn process_name(pid: u32) -> String {
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buffer = vec![0u16; 32768];
        let mut length = buffer.len() as u32;
        let result = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        );
        let _ = CloseHandle(handle);
        if result.is_err() {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buffer[..length as usize]);
        std::path::Path::new(&path)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

struct WindowList {
    windows: Vec<AppWindow>,
    names: std::collections::HashMap<u32, String>,
}
unsafe extern "system" fn application_window(hwnd: HWND, context: LPARAM) -> BOOL {
    // EnumWindows 同步调用；context 仅借用本次枚举栈上的列表，不跨线程保留。
    let state = unsafe { &mut *(context.0 as *mut WindowList) };
    if state.windows.len() >= 256 {
        return BOOL(0);
    }
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 || pid == std::process::id() {
        return BOOL(1);
    }
    let mut title = [0u16; 512];
    let length = unsafe { GetWindowTextW(hwnd, &mut title) }.max(0) as usize;
    let title = String::from_utf16_lossy(&title[..length]);
    let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
    let style = WINDOW_EX_STYLE(unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32);
    if title.trim().is_empty()
        && (style.contains(WS_EX_TOOLWINDOW) || (!visible && !style.contains(WS_EX_APPWINDOW)))
    {
        return BOOL(1);
    }
    // 鼠标点击会穿透的窗口是全屏标注、提示条、屏幕录制指示框之类的覆盖层，不是用户要截的窗口；
    // 若保留，它们会盖在所有窗口之上，吸附只能选中整个屏幕。
    if style.contains(WS_EX_TRANSPARENT) {
        return BOOL(1);
    }
    // 有标题的隐藏窗口同样保留，不按 owner 一刀切，兼容 Qt / 微信的窗口所有者结构。
    let mut class = [0u16; 128];
    let length = unsafe { GetClassNameW(hwnd, &mut class) }.max(0) as usize;
    if matches!(
        String::from_utf16_lossy(&class[..length]).as_str(),
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "tooltips_class32"
    ) {
        return BOOL(1);
    }
    let mut placement = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    if unsafe { GetWindowPlacement(hwnd, &mut placement) }.is_err() {
        return BOOL(1);
    }
    let mut rect = placement.rcNormalPosition;
    if rect.right - rect.left < 64 || rect.bottom - rect.top < 64 {
        // 部分自绘窗口没有正常态位置，不能仅凭 WINDOWPLACEMENT 把它排除。
        if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err()
            || rect.right - rect.left < 64
            || rect.bottom - rect.top < 64
        {
            return BOOL(1);
        }
    }
    let name = state
        .names
        .entry(pid)
        .or_insert_with(|| process_name(pid))
        .clone();
    state.windows.push(AppWindow {
        id: hwnd.0 as usize as u32,
        pid,
        title,
        app_name: name,
    });
    BOOL(1)
}

/// 不使用 xcap 的“可见窗口”过滤；录屏来源同时需要最小化及托盘隐藏的主窗口。
pub fn application_windows() -> Result<Vec<AppWindow>, String> {
    let mut state = WindowList {
        windows: Vec::new(),
        names: Default::default(),
    };
    let result = unsafe {
        EnumWindows(
            Some(application_window),
            LPARAM(&mut state as *mut WindowList as isize),
        )
    };
    if state.windows.len() < 256 {
        result.map_err(|e| e.to_string())?;
    }
    Ok(state.windows)
}

/// 被 DWM 隐藏（cloaked）的窗口：看似可见，屏幕上却不显示，例如铺满全屏的 TextInputHost
/// 输入法宿主、挂起的 UWP 窗口、其他虚拟桌面上的窗口。它们读不到画面，不能作为吸附候选。
pub fn is_cloaked(id: u32) -> bool {
    let mut cloaked = 0u32;
    unsafe {
        DwmGetWindowAttribute(
            HWND(id as usize as *mut _),
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        )
    }
    .is_ok()
        && cloaked != 0
}

/// 后台线程池会复用线程，所以退出采集时必须恢复旧 DPI 上下文。
pub struct PhysicalDpi(DPI_AWARENESS_CONTEXT);
impl PhysicalDpi {
    pub fn enter() -> Result<Self, String> {
        let old =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        if old.0.is_null() {
            Err("无法启用物理像素截图坐标。".into())
        } else {
            Ok(Self(old))
        }
    }
}
impl Drop for PhysicalDpi {
    fn drop(&mut self) {
        unsafe {
            SetThreadDpiAwarenessContext(self.0);
        }
    }
}

impl Elements {
    /// Win32 与 UIA 的边界都是 RECT；裁剪与去重沿用跨平台的 `push_edges`。
    fn push(&mut self, bounds: RECT) {
        self.push_edges(bounds.left, bounds.top, bounds.right, bounds.bottom);
    }
}

#[cfg(test)]
mod element_tests {
    use super::*;

    #[test]
    fn negative_screen_origin_and_parent_clip_preserve_physical_pixels() {
        let mut state = Elements {
            targets: Vec::new(),
            index: 3,
            parent: crate::capture::Rect {
                x: 100,
                y: 50,
                width: 500,
                height: 400,
            },
            origin: (-1920, -200),
            size: (4480, 1640),
        };
        state.push(RECT {
            left: -1900,
            top: -180,
            right: -1600,
            bottom: 100,
        });
        let rect = state.targets[0].rect;
        assert_eq!(
            (rect.x, rect.y, rect.width, rect.height),
            (100, 50, 220, 250)
        );
        assert_eq!(state.targets[0].window_index, 3);
    }

    #[test]
    fn whole_window_duplicates_fragments_and_outside_controls_are_ignored() {
        let mut state = Elements {
            targets: Vec::new(),
            index: 0,
            parent: crate::capture::Rect {
                x: 100,
                y: 100,
                width: 500,
                height: 400,
            },
            origin: (0, 0),
            size: (1920, 1080),
        };
        state.push(RECT {
            left: 100,
            top: 100,
            right: 600,
            bottom: 500,
        });
        state.push(RECT {
            left: 120,
            top: 120,
            right: 124,
            bottom: 150,
        });
        state.push(RECT {
            left: 800,
            top: 800,
            right: 900,
            bottom: 900,
        });
        assert!(state.targets.is_empty());
        state.push(RECT {
            left: 120,
            top: 120,
            right: 320,
            bottom: 200,
        });
        state.push(RECT {
            left: 121,
            top: 121,
            right: 320,
            bottom: 200,
        });
        assert_eq!(state.targets.len(), 1);
    }
}
unsafe extern "system" fn child(hwnd: HWND, context: LPARAM) -> BOOL {
    // EnumChildWindows 同步回调，context 指向本次调用栈中的独占状态。
    let state = unsafe { &mut *(context.0 as *mut Elements) };
    if state.targets.len() >= 128 {
        return BOOL(0);
    }
    let mut r = RECT::default();
    if !unsafe { IsWindowVisible(hwnd) }.as_bool()
        || unsafe { GetWindowRect(hwnd, &mut r) }.is_err()
        || r.right <= r.left
        || r.bottom <= r.top
    {
        return BOOL(1);
    }
    state.push(r);
    BOOL(1)
}

/// 保留 Win32 控件回退；无独立 HWND 的面板和控件由 UI Automation 补充。
pub fn elements(
    id: u32,
    index: usize,
    parent: crate::capture::Rect,
    origin: (i32, i32),
    size: (u32, u32),
) -> Vec<Target> {
    let mut state = Elements {
        targets: Vec::new(),
        index,
        parent,
        origin,
        size,
    };
    unsafe {
        let _ = EnumChildWindows(
            Some(HWND(id as usize as *mut _)),
            Some(child),
            LPARAM(&mut state as *mut _ as isize),
        );
    }
    state.targets
}

/// UI Automation 控件候选的采集请求：只含窗口身份与几何（可跨线程），不持有系统接口。
/// 截图浮层可先用不含控件的候选显示，再在后台执行 [`AccessibilityRequest::collect`] 补充。
#[derive(Clone, Debug)]
pub struct AccessibilityRequest {
    roots: Vec<(u32, usize, crate::capture::Rect)>,
    origin: (i32, i32),
    size: (u32, u32),
}

impl AccessibilityRequest {
    /// 枚举控件（较慢，通常数百毫秒）；结果用 [`merge_accessibility`] 合并进已有候选。
    pub fn collect(self) -> Vec<Target> {
        accessibility::collect(self.roots, self.origin, self.size)
    }

    pub(crate) fn has_roots(&self) -> bool {
        !self.roots.is_empty()
    }

    /// 截图像素 `point` 处、属于 `window_index` 窗口的由外到内控件链（阻塞，通常几十毫秒，
    /// 上限约 250 毫秒）；用于悬停时补全一次性枚举来不及覆盖的深层控件。
    pub fn probe(&self, window_index: usize, point: (u32, u32)) -> Vec<Target> {
        let Some(root) = self.roots.iter().find(|(_, index, _)| *index == window_index).copied() else {
            return Vec::new();
        };
        let global = (
            self.origin.0.saturating_add(point.0 as i32),
            self.origin.1.saturating_add(point.1 as i32),
        );
        accessibility::probe(root, global, self.origin, self.size)
    }
}

pub fn accessibility_request(
    windows: &[AppWindow],
    targets: &[Target],
    origin: (i32, i32),
    size: (u32, u32),
) -> AccessibilityRequest {
    let roots = targets
        .iter()
        .filter(|target| target.kind == "window")
        .filter_map(|target| {
            windows
                .get(target.window_index)
                .map(|window| (window.id, target.window_index, target.rect))
        })
        .collect();
    AccessibilityRequest { roots, origin, size }
}

/// 去掉与同一窗口已有候选重合的控件，总数不超过 4096。
pub fn merge_accessibility(targets: &mut Vec<Target>, found: Vec<Target>) {
    for target in found {
        if targets.len() >= 4096 {
            break;
        }
        if !targets.iter().any(|existing| {
            existing.window_index == target.window_index && same_bounds(existing.rect, target.rect)
        }) {
            targets.push(target);
        }
    }
}

struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
}
impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            if !self.old.0.is_null() {
                SelectObject(self.dc, self.old);
            }
            if !self.bitmap.0.is_null() {
                let _ = DeleteObject(self.bitmap.into());
            }
            let _ = DeleteDC(self.dc);
        }
    }
}
struct IconInfo(ICONINFO);
impl Drop for IconInfo {
    fn drop(&mut self) {
        unsafe {
            if !self.0.hbmMask.0.is_null() {
                let _ = DeleteObject(self.0.hbmMask.into());
            }
            if !self.0.hbmColor.0.is_null() {
                let _ = DeleteObject(self.0.hbmColor.into());
            }
        }
    }
}

/// 通过系统窗口重绘接口获取完整窗口位图，再裁掉 DWM 不可见边框。
/// 不使用桌面区域回退，目标拒绝原生抓取时让用户明确选择普通区域截图。
pub fn capture_window(
    id: u32,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> Result<RgbaImage, String> {
    use ::windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
    unsafe {
        let hwnd = HWND(id as usize as *mut _);
        if !IsWindow(Some(hwnd)).as_bool() || IsHungAppWindow(hwnd).as_bool() {
            return Err("目标窗口已关闭或无响应，请使用区域截图。".into());
        }
        let mut outer = RECT::default();
        GetWindowRect(hwnd, &mut outer).map_err(|e| e.to_string())?;
        let w = outer.right - outer.left;
        let h = outer.bottom - outer.top;
        if w <= 0 || h <= 0 || i64::from(w) * i64::from(h) > 64_000_000 {
            return Err("原生窗口尺寸无效或过大。".into());
        }
        let left = x - outer.left;
        let top = y - outer.top;
        if left < 0
            || top < 0
            || i64::from(left) + i64::from(width) > i64::from(w)
            || i64::from(top) + i64::from(height) > i64::from(h)
        {
            return Err("窗口边界已变化，请重新截图。".into());
        }
        let dc = CreateCompatibleDC(None);
        if dc.0.is_null() {
            return Err("无法创建窗口截图画布。".into());
        }
        let mut surface = Surface {
            dc,
            bitmap: HBITMAP::default(),
            old: HGDIOBJ::default(),
        };
        let header = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        surface.bitmap = CreateDIBSection(Some(dc), &header, DIB_RGB_COLORS, &mut bits, None, 0)
            .map_err(|e| e.to_string())?;
        surface.old = SelectObject(dc, surface.bitmap.into());
        if surface.old.0.is_null() || surface.old.0 as isize == -1 || bits.is_null() {
            surface.old = HGDIOBJ::default();
            return Err("无法选择窗口截图位图。".into());
        }
        if !PrintWindow(hwnd, dc, PRINT_WINDOW_FLAGS(2)).as_bool() {
            return Err("目标不支持原生窗口截图，请使用区域截图。".into());
        }
        let _ = GdiFlush();
        let buffer = std::slice::from_raw_parts(bits as *const u8, w as usize * h as usize * 4);
        let mut image = RgbaImage::new(width, height);
        for (px, py, pixel) in image.enumerate_pixels_mut() {
            let offset =
                ((py as usize + top as usize) * w as usize + px as usize + left as usize) * 4;
            *pixel = image::Rgba([buffer[offset + 2], buffer[offset + 1], buffer[offset], 255]);
        }
        Ok(image)
    }
}

/// 当前光标位置（全局物理像素，需在物理 DPI 上下文中调用）；读不到时为 None。
pub fn cursor_position() -> Option<(i32, i32)> {
    let mut point = windows::Win32::Foundation::POINT::default();
    unsafe { GetCursorPos(&mut point) }.ok().map(|_| (point.x, point.y))
}

/// 当前光标状态：位置（全局物理像素）、句柄与是否显示；读不到时为 None。录屏光标轨道按此采样。
pub fn cursor_state() -> Option<(i32, i32, isize, bool)> {
    let mut cursor = CURSORINFO {
        cbSize: std::mem::size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetCursorInfo(&mut cursor) }.ok()?;
    Some((
        cursor.ptScreenPos.x,
        cursor.ptScreenPos.y,
        cursor.hCursor.0 as isize,
        cursor.flags == CURSOR_SHOWING,
    ))
}

/// 取出光标图像：返回 (宽, 高, 热点, RGBA 非预乘)。
///
/// 分别画到黑底和白底，再由两次结果推出透明度，单色、反色（按黑色处理）与彩色光标都适用。
/// 尺寸取自光标位图：有彩色位图时为其尺寸，单色光标的掩码位图上下两半分别为 AND / XOR，高度减半。
pub fn cursor_image(handle: isize) -> Result<(u32, u32, (u32, u32), Vec<u8>), String> {
    unsafe {
        let icon = HICON(handle as *mut _);
        let mut info = IconInfo(ICONINFO::default());
        GetIconInfo(icon, &mut info.0).map_err(|e| e.to_string())?;
        let mut bitmap = BITMAP::default();
        let source = if info.0.hbmColor.0.is_null() { info.0.hbmMask } else { info.0.hbmColor };
        if GetObjectW(source.into(), std::mem::size_of::<BITMAP>() as i32, Some((&mut bitmap as *mut BITMAP).cast())) == 0 {
            return Err("无法读取光标位图尺寸。".into());
        }
        let width = bitmap.bmWidth;
        let height = if info.0.hbmColor.0.is_null() { bitmap.bmHeight / 2 } else { bitmap.bmHeight };
        if !(1..=256).contains(&width) || !(1..=256).contains(&height) {
            return Err("光标尺寸无效。".into());
        }
        let draw = |fill: u8| -> Result<Vec<u8>, String> {
            let dc = CreateCompatibleDC(None);
            if dc.0.is_null() {
                return Err("无法创建光标画布。".into());
            }
            let mut surface = Surface { dc, bitmap: HBITMAP::default(), old: HGDIOBJ::default() };
            let header = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            surface.bitmap = CreateDIBSection(Some(dc), &header, DIB_RGB_COLORS, &mut bits, None, 0)
                .map_err(|e| e.to_string())?;
            surface.old = SelectObject(dc, surface.bitmap.into());
            if surface.old.0.is_null() || surface.old.0 as isize == -1 || bits.is_null() {
                surface.old = HGDIOBJ::default();
                return Err("无法选择光标位图。".into());
            }
            let len = width as usize * height as usize * 4;
            std::slice::from_raw_parts_mut(bits as *mut u8, len).fill(fill);
            DrawIconEx(dc, 0, 0, icon, width, height, 0, None, DI_NORMAL).map_err(|e| e.to_string())?;
            let _ = GdiFlush();
            Ok(std::slice::from_raw_parts(bits as *const u8, len).to_vec())
        };
        let black = draw(0)?;
        let white = draw(255)?;
        let rgba = crate::recording::cursor_track::alpha_from_backgrounds(&black, &white);
        let hotspot = (
            info.0.xHotspot.min(width as u32 - 1),
            info.0.yHotspot.min(height as u32 - 1),
        );
        Ok((width as u32, height as u32, hotspot, rgba))
    }
}

/// 直接在已有像素的 DIB 上绘制，兼容彩色、半透明及单色 XOR 光标。
/// 图标热点从屏幕位置扣除后再减去虚拟桌面原点；系统负责边缘裁剪。
pub fn draw_cursor(image: &mut RgbaImage, origin_x: i32, origin_y: i32) -> Result<(), String> {
    unsafe {
        let mut cursor = CURSORINFO {
            cbSize: std::mem::size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        GetCursorInfo(&mut cursor).map_err(|e| e.to_string())?;
        if cursor.flags != CURSOR_SHOWING {
            return Ok(());
        }
        let mut info = IconInfo(ICONINFO::default());
        GetIconInfo(HICON(cursor.hCursor.0), &mut info.0).map_err(|e| e.to_string())?;
        let dc = CreateCompatibleDC(None);
        if dc.0.is_null() {
            return Err("无法创建光标合成画布。".into());
        }
        let mut surface = Surface {
            dc,
            bitmap: HBITMAP::default(),
            old: HGDIOBJ::default(),
        };
        let header = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: image.width() as i32,
                biHeight: -(image.height() as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        surface.bitmap = CreateDIBSection(Some(dc), &header, DIB_RGB_COLORS, &mut bits, None, 0)
            .map_err(|e| e.to_string())?;
        surface.old = SelectObject(dc, surface.bitmap.into());
        if surface.old.0.is_null() || surface.old.0 as isize == -1 || bits.is_null() {
            surface.old = HGDIOBJ::default();
            return Err("无法选择光标合成位图。".into());
        }
        {
            let buffer = std::slice::from_raw_parts_mut(bits as *mut u8, image.as_raw().len());
            for (out, pixel) in buffer.chunks_exact_mut(4).zip(image.pixels()) {
                out.copy_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
            }
        }
        DrawIconEx(
            dc,
            cursor.ptScreenPos.x - origin_x - info.0.xHotspot as i32,
            cursor.ptScreenPos.y - origin_y - info.0.yHotspot as i32,
            HICON(cursor.hCursor.0),
            0,
            0,
            0,
            None,
            DI_NORMAL,
        )
        .map_err(|e| e.to_string())?;
        let _ = GdiFlush();
        // GDI 完成写入之后重新借用内存，避免与上面的可变切片同时访问。
        let buffer = std::slice::from_raw_parts(bits as *const u8, image.as_raw().len());
        for (pixel, source) in image.pixels_mut().zip(buffer.chunks_exact(4)) {
            *pixel = image::Rgba([source[2], source[1], source[0], 255]);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    /// 需要交互桌面：读取当前光标并取出图像（`cargo test -- --ignored live_cursor`）。
    #[test]
    #[ignore]
    fn live_cursor_image_has_visible_pixels() {
        let (_, _, handle, _) = super::cursor_state().expect("读取光标");
        let (width, height, hotspot, rgba) = super::cursor_image(handle).expect("光标图像");
        assert_eq!(rgba.len(), width as usize * height as usize * 4);
        assert!(hotspot.0 < width && hotspot.1 < height);
        let opaque = rgba.chunks_exact(4).filter(|p| p[3] > 200).count();
        println!("cursor {width}x{height} hotspot={hotspot:?} opaque={opaque}");
        assert!(opaque > 10, "光标应有可见像素");
    }
}
