//! 显示器刷新率：决定录屏能否提供高刷帧率（见 [`HIGH_FPS`]）。
//!
//! 录屏帧率最高只能到显示器刷新率：60Hz 屏选 120 FPS 只会得到重复帧，所以只有刷新率达到
//! [`HIGH_REFRESH_MIN_HZ`] 的显示器才提供高刷选项。目前只在 Windows 上读取；其他平台返回 None，不提供高刷。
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

/// 录制 `region`（`origin` 为显示器在虚拟桌面的原点）时实际能用的 MP4 帧率：
/// 选了高刷但显示器不够快或区域太大时退回 60。
pub fn effective_fps(fps: u32, origin: (i32, i32), region: Rect) -> u32 {
    if fps != HIGH_FPS {
        return fps;
    }
    let fast = refresh_hz_at(origin.0 + region.x as i32, origin.1 + region.y as i32)
        .is_some_and(|hz| hz >= HIGH_REFRESH_MIN_HZ);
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

#[cfg(not(windows))]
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
