//! 显示器刷新率：决定录屏能否提供高刷帧率（见 [`HIGH_FPS`]）。
//!
//! 录屏帧率最高只能到显示器刷新率：60Hz 屏选 120 FPS 只会得到重复帧，所以只有刷新率达到
//! [`HIGH_REFRESH_MIN_HZ`] 的显示器才能选高刷。Windows、macOS、Linux（X11 与 Wayland）都读取当前刷新率；读不到时按非高刷处理。
use crate::capture::Rect;

/// 高刷录制的帧率。144Hz 等屏也录 120 FPS：常见播放器与网站都支持，帧间隔整齐。
pub const HIGH_FPS: u32 = 120;

/// 刷新率达到这个值（Hz）才算高刷屏；可变刷新率屏的当前模式常报 100–165。
pub const HIGH_REFRESH_MIN_HZ: u32 = 100;

/// H.264 Level 5.2 每秒最多编码的宏块数（16×16 像素）；超过时硬件编码器多半拒绝或掉回软件编码。
const MAX_MACROBLOCKS_PER_SECOND: u64 = 2_073_600;

/// 这个尺寸（物理像素）能否按 [`HIGH_FPS`] 编码：2560×1600 可以，4K 不行。
pub fn high_fps_fits(width: u32, height: u32) -> bool {
    let blocks = u64::from(width.div_ceil(16)) * u64::from(height.div_ceil(16));
    blocks * u64::from(HIGH_FPS) <= MAX_MACROBLOCKS_PER_SECOND
}

/// 所有显示器中最高的当前刷新率（Hz）；读不到时为 None。
pub fn max_refresh_hz() -> Option<u32> {
    imp::max_refresh_hz()
}

/// 包含虚拟桌面点 `(x, y)`（物理像素）的显示器的当前刷新率（Hz）；读不到时为 None。
pub fn refresh_hz_at(x: i32, y: i32) -> Option<u32> {
    imp::refresh_hz_at(x, y)
}

/// 录制 `region`（物理像素尺寸）时实际能用的 MP4 帧率：选了高刷但显示器不够快或区域太大时退回 60。
/// `origin` 是录制所在显示器的左上角，坐标与截图的显示器坐标相同（macOS 为点，其余为物理像素），
/// 只用它找显示器，不叠加区域偏移（两者单位在 macOS 上不同）。
pub fn effective_fps(fps: u32, origin: (i32, i32), region: Rect) -> u32 {
    if fps != HIGH_FPS {
        return fps;
    }
    let fast = refresh_hz_at(origin.0, origin.1).is_some_and(|hz| hz >= HIGH_REFRESH_MIN_HZ);
    if fast && high_fps_fits(region.width, region.height) { HIGH_FPS } else { 60 }
}

#[cfg(windows)]
mod imp {
    use windows::core::BOOL;
    use windows::Win32::{
        Foundation::{LPARAM, POINT, RECT},
        Graphics::Gdi::{
            EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW, MonitorFromPoint, DEVMODEW,
            ENUM_CURRENT_SETTINGS, HDC, HMONITOR, MONITORINFOEXW, MONITOR_DEFAULTTONULL,
        },
    };

    /// 读取一块显示器当前显示模式的刷新率；1 及以下表示“硬件默认”，视为未知。
    fn monitor_hz(monitor: HMONITOR) -> Option<u32> {
        unsafe {
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if !GetMonitorInfoW(monitor, &mut info.monitorInfo).as_bool() {
                return None;
            }
            let mut mode = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
            if !EnumDisplaySettingsW(windows::core::PCWSTR(info.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut mode).as_bool() {
                return None;
            }
            (mode.dmDisplayFrequency > 1).then_some(mode.dmDisplayFrequency)
        }
    }

    pub fn refresh_hz_at(x: i32, y: i32) -> Option<u32> {
        let monitor = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) };
        (!monitor.0.is_null()).then(|| monitor_hz(monitor)).flatten()
    }

    pub fn max_refresh_hz() -> Option<u32> {
        unsafe extern "system" fn collect(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
            // SAFETY: data 是下面 EnumDisplayMonitors 传入的 &mut Option<u32>，回调期间有效。
            let best = unsafe { &mut *(data.0 as *mut Option<u32>) };
            if let Some(hz) = monitor_hz(monitor) {
                *best = Some(best.map_or(hz, |b| b.max(hz)));
            }
            BOOL(1)
        }
        let mut best: Option<u32> = None;
        unsafe {
            let _ = EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut best as *mut _ as isize));
        }
        best
    }
}

/// macOS：坐标为全局“点”（与 xcap / CGDisplayBounds 一致）。ProMotion 等可变刷新率屏的显示模式
/// 常报 0 Hz，这时改读 CoreVideo 显示链路的标称刷新周期。
#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CVTime {
        time_value: i64,
        time_scale: i32,
        flags: i32,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
        fn CGGetDisplaysWithPoint(point: CGPoint, max: u32, displays: *mut u32, count: *mut u32) -> i32;
        fn CGDisplayCopyDisplayMode(display: u32) -> *mut c_void;
        fn CGDisplayModeGetRefreshRate(mode: *mut c_void) -> f64;
        fn CGDisplayModeRelease(mode: *mut c_void);
    }

    #[link(name = "CoreVideo", kind = "framework")]
    extern "C" {
        fn CVDisplayLinkCreateWithCGDisplay(display: u32, link: *mut *mut c_void) -> i32;
        fn CVDisplayLinkGetNominalOutputVideoRefreshPeriod(link: *mut c_void) -> CVTime;
        fn CVDisplayLinkRelease(link: *mut c_void);
    }

    /// kCVTimeIsIndefinite：周期未知。
    const INDEFINITE: i32 = 1;

    fn display_hz(display: u32) -> Option<u32> {
        unsafe {
            let mode = CGDisplayCopyDisplayMode(display);
            if !mode.is_null() {
                let hz = CGDisplayModeGetRefreshRate(mode);
                CGDisplayModeRelease(mode);
                if hz > 1.0 {
                    return Some(hz.round() as u32);
                }
            }
            let mut link = std::ptr::null_mut();
            if CVDisplayLinkCreateWithCGDisplay(display, &mut link) != 0 || link.is_null() {
                return None;
            }
            let period = CVDisplayLinkGetNominalOutputVideoRefreshPeriod(link);
            CVDisplayLinkRelease(link);
            (period.flags & INDEFINITE == 0 && period.time_value > 0)
                .then(|| (f64::from(period.time_scale) / period.time_value as f64).round() as u32)
                .filter(|&hz| hz > 1)
        }
    }

    pub fn refresh_hz_at(x: i32, y: i32) -> Option<u32> {
        let (mut display, mut count) = (0u32, 0u32);
        let point = CGPoint { x: f64::from(x), y: f64::from(y) };
        let found = unsafe { CGGetDisplaysWithPoint(point, 1, &mut display, &mut count) };
        (found == 0 && count > 0).then(|| display_hz(display)).flatten()
    }

    pub fn max_refresh_hz() -> Option<u32> {
        let mut displays = [0u32; 16];
        let mut count = 0u32;
        if unsafe { CGGetActiveDisplayList(16, displays.as_mut_ptr(), &mut count) } != 0 {
            return None;
        }
        displays[..count.min(16) as usize].iter().filter_map(|&d| display_hz(d)).max()
    }
}

/// Linux：X11 经 RandR 读取各 CRTC 当前模式（物理像素坐标）；Wayland 经 wl_output 的当前模式。
/// XWayland 下 RandR 只给出模拟的 60 Hz，所以按会话类型分开读。
#[cfg(target_os = "linux")]
mod imp {
    /// 一块显示器：左上角（与截图使用的显示器坐标相同）和当前刷新率。
    struct Screen {
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        hz: u32,
    }

    fn screens() -> Vec<Screen> {
        let found = if crate::x11::wayland() { wayland() } else { x11() };
        found.unwrap_or_default()
    }

    pub fn refresh_hz_at(x: i32, y: i32) -> Option<u32> {
        let screens = screens();
        screens
            .iter()
            .find(|s| x >= s.x && y >= s.y && x < s.x + s.width && y < s.y + s.height)
            // Wayland 的 wl_output 位置不一定与逻辑布局一致；只有一块屏时不必匹配位置。
            .or_else(|| (screens.len() == 1).then(|| &screens[0]))
            .map(|s| s.hz)
    }

    pub fn max_refresh_hz() -> Option<u32> {
        screens().iter().map(|s| s.hz).max()
    }

    /// 与 xrandr 相同的算法：像素时钟 ÷（行总长 × 场总长），并按倍扫描 / 隔行修正场总长。
    fn mode_hz(mode: &xcb::randr::ModeInfo) -> Option<u32> {
        use xcb::randr::ModeFlag;
        let mut vtotal = u32::from(mode.vtotal);
        if mode.mode_flags.contains(ModeFlag::DOUBLE_SCAN) {
            vtotal *= 2;
        }
        if mode.mode_flags.contains(ModeFlag::INTERLACE) {
            vtotal /= 2;
        }
        let total = u64::from(vtotal) * u64::from(mode.htotal);
        (total > 0)
            .then(|| (f64::from(mode.dot_clock) / total as f64).round() as u32)
            .filter(|&hz| hz > 1)
    }

    fn x11() -> Option<Vec<Screen>> {
        use xcb::{randr, Xid};
        let (conn, index) =
            xcb::Connection::connect_with_extensions(None, &[xcb::Extension::RandR], &[]).ok()?;
        let root = conn.get_setup().roots().nth(usize::try_from(index).ok()?)?.root();
        let resources = conn
            .wait_for_reply(conn.send_request(&randr::GetScreenResourcesCurrent { window: root }))
            .ok()?;
        let cookies: Vec<_> = resources
            .crtcs()
            .iter()
            .map(|&crtc| {
                conn.send_request(&randr::GetCrtcInfo {
                    crtc,
                    config_timestamp: resources.config_timestamp(),
                })
            })
            .collect();
        let mut screens = Vec::new();
        for cookie in cookies {
            let Ok(crtc) = conn.wait_for_reply(cookie) else { continue };
            if crtc.width() == 0 || crtc.height() == 0 {
                continue;
            }
            let id = crtc.mode().resource_id();
            let Some(hz) = resources.modes().iter().find(|m| m.id == id).and_then(mode_hz) else {
                continue;
            };
            screens.push(Screen {
                x: i32::from(crtc.x()),
                y: i32::from(crtc.y()),
                width: i32::from(crtc.width()),
                height: i32::from(crtc.height()),
                hz,
            });
        }
        Some(screens)
    }

    fn wayland() -> Option<Vec<Screen>> {
        use wayland_client::{
            protocol::{wl_output, wl_registry},
            Connection, Dispatch, QueueHandle, WEnum,
        };

        #[derive(Default)]
        struct Outputs(Vec<Option<Screen>>);

        impl Dispatch<wl_registry::WlRegistry, ()> for Outputs {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global { name, interface, version } = event {
                    // 异常合成器可能公布大量对象；最多读 16 块显示器。
                    if interface == "wl_output" && state.0.len() < 16 {
                        let index = state.0.len();
                        state.0.push(None);
                        registry.bind::<wl_output::WlOutput, _, _>(name, version.min(2), qh, index);
                    }
                }
            }
        }

        impl Dispatch<wl_output::WlOutput, usize> for Outputs {
            fn event(
                state: &mut Self,
                _: &wl_output::WlOutput,
                event: wl_output::Event,
                index: &usize,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                let Some(slot) = state.0.get_mut(*index) else { return };
                let screen = slot.get_or_insert(Screen { x: 0, y: 0, width: 0, height: 0, hz: 0 });
                match event {
                    wl_output::Event::Geometry { x, y, .. } => (screen.x, screen.y) = (x, y),
                    wl_output::Event::Mode { flags: WEnum::Value(flags), width, height, refresh }
                        if flags.contains(wl_output::Mode::Current) =>
                    {
                        // refresh 单位为 mHz。
                        screen.width = width;
                        screen.height = height;
                        screen.hz = u32::try_from((refresh + 500) / 1000).unwrap_or(0);
                    }
                    _ => {}
                }
            }
        }

        let conn = Connection::connect_to_env().ok()?;
        let mut queue = conn.new_event_queue();
        let _registry = conn.display().get_registry(&queue.handle(), ());
        let mut outputs = Outputs::default();
        // 第一次往返拿到全局对象并绑定显示器，第二次收到各显示器的位置与模式。
        queue.roundtrip(&mut outputs).ok()?;
        queue.roundtrip(&mut outputs).ok()?;
        Some(outputs.0.into_iter().flatten().filter(|s| s.hz > 1 && s.width > 0).collect())
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod imp {
    pub fn refresh_hz_at(_: i32, _: i32) -> Option<u32> {
        None
    }
    pub fn max_refresh_hz() -> Option<u32> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn high_fps_fits_up_to_1600p_but_not_4k() {
        assert!(high_fps_fits(1920, 1080));
        assert!(high_fps_fits(2560, 1600));
        assert!(!high_fps_fits(3840, 2160));
    }

    #[test]
    fn effective_fps_keeps_other_rates_and_falls_back_to_60() {
        let region = Rect { x: 0, y: 0, width: 640, height: 480 };
        assert_eq!(effective_fps(30, (0, 0), region), 30);
        assert_eq!(effective_fps(60, (0, 0), region), 60);
        let big = Rect { x: 0, y: 0, width: 3840, height: 2160 };
        assert_eq!(effective_fps(HIGH_FPS, (0, 0), big), 60, "4K 超出 H.264 编码能力");
        // 120 只在显示器真的达到高刷时保留。
        let fast = refresh_hz_at(0, 0).is_some_and(|hz| hz >= HIGH_REFRESH_MIN_HZ);
        assert_eq!(effective_fps(HIGH_FPS, (0, 0), region), if fast { HIGH_FPS } else { 60 });
    }
}
