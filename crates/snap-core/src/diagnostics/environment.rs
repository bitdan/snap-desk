//! 运行环境快照：版本、系统、显示器布局与缩放、macOS 隐私授权。启动时与本次运行第一次出错时各记一次，
//! 排查“换屏 / 改缩放 / 撤销授权之后出错”这类问题。只记录硬件与系统属性，不含用户数据。
use super::report::report;

/// 一块显示器的属性（坐标与尺寸为系统报告的值：Windows 物理像素，macOS 点）。
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayInfo {
    pub index: usize,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub rotation: f32,
    pub frequency: f32,
    pub primary: bool,
}

/// 枚举显示器；单个属性读取失败时记为 0 / 空，不影响其余显示器。
pub fn displays() -> Result<Vec<DisplayInfo>, String> {
    #[cfg(windows)]
    let _dpi = crate::capture::PhysicalDpi::enter().ok();
    let monitors = xcap::Monitor::all().map_err(|e| e.to_string())?;
    Ok(monitors
        .iter()
        .enumerate()
        .map(|(index, m)| DisplayInfo {
            index,
            name: m.friendly_name().or_else(|_| m.name()).unwrap_or_default(),
            x: m.x().unwrap_or(0),
            y: m.y().unwrap_or(0),
            width: m.width().unwrap_or(0),
            height: m.height().unwrap_or(0),
            scale: m.scale_factor().unwrap_or(0.0),
            rotation: m.rotation().unwrap_or(0.0),
            frequency: m.frequency().unwrap_or(0.0),
            primary: m.is_primary().unwrap_or(false),
        })
        .collect())
}

/// 系统名称与版本，如 `Windows 10.0.19045`、`macOS 14.5 (23F79)`、`Ubuntu 24.04 LTS`。
pub fn os_version() -> String {
    os_version_impl().unwrap_or_else(|| std::env::consts::OS.to_string())
}

#[cfg(windows)]
fn os_version_impl() -> Option<String> {
    // GetVersionExW 受兼容性清单影响会返回 6.2；RtlGetVersion 总是返回真实版本。
    #[repr(C)]
    struct OsVersionInfo {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        service_pack: [u16; 128],
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(info: *mut OsVersionInfo) -> i32;
    }
    let mut info = OsVersionInfo {
        size: std::mem::size_of::<OsVersionInfo>() as u32,
        major: 0,
        minor: 0,
        build: 0,
        platform: 0,
        service_pack: [0; 128],
    };
    // SAFETY: 结构体布局与 OSVERSIONINFOW 一致，size 字段已按要求填写。
    if unsafe { RtlGetVersion(&mut info) } != 0 {
        return None;
    }
    Some(format!("Windows {}.{}.{}", info.major, info.minor, info.build))
}

#[cfg(target_os = "macos")]
fn os_version_impl() -> Option<String> {
    let plist = std::fs::read_to_string("/System/Library/CoreServices/SystemVersion.plist").ok()?;
    let version = plist_value(&plist, "ProductVersion")?;
    Some(match plist_value(&plist, "ProductBuildVersion") {
        Some(build) => format!("macOS {version} ({build})"),
        None => format!("macOS {version}"),
    })
}

#[cfg(target_os = "linux")]
fn os_version_impl() -> Option<String> {
    let release = std::fs::read_to_string("/etc/os-release").ok()?;
    os_release_name(&release)
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn os_version_impl() -> Option<String> {
    None
}

/// 取 plist 中 `<key>{key}</key>` 之后的第一个 `<string>` 值。
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn plist_value(plist: &str, key: &str) -> Option<String> {
    let after = &plist[plist.find(&format!("<key>{key}</key>"))?..];
    let start = after.find("<string>")? + "<string>".len();
    let end = after[start..].find("</string>")? + start;
    Some(after[start..end].trim().to_string())
}

#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
fn os_release_name(release: &str) -> Option<String> {
    let value = |key: &str| {
        release.lines().find_map(|line| {
            line.strip_prefix(key)?
                .strip_prefix('=')
                .map(|v| v.trim().trim_matches('"').to_string())
        })
    };
    value("PRETTY_NAME").or_else(|| value("NAME")).filter(|v| !v.is_empty())
}

/// 记录一次环境快照：`event=core.environment` 一行，再每块显示器一行 `event=core.display`。
/// `reason` 为 `startup` 或 `first_error`。
pub fn log_snapshot(reason: &str, version: &str) {
    #[allow(unused_mut)]
    let mut line = report("core.environment")
        .field("reason", reason)
        .field("version", version)
        .field("build", if cfg!(debug_assertions) { "debug" } else { "release" })
        .text("os", &os_version())
        .field("arch", std::env::consts::ARCH)
        .field("sessions", super::report::active_sessions());
    #[cfg(target_os = "macos")]
    {
        line = line
            .field("screen_capture", crate::macos::screen_capture_granted())
            .field("accessibility", crate::macos::accessibility_trusted())
            .field("input_monitoring", crate::macos::input_monitoring_granted());
    }
    #[cfg(target_os = "linux")]
    {
        for (key, var) in [("session_type", "XDG_SESSION_TYPE"), ("desktop", "XDG_CURRENT_DESKTOP")] {
            line = line.some(key, std::env::var(var).ok());
        }
    }
    match displays() {
        Ok(displays) => {
            line.field("displays", displays.len()).info();
            for d in displays {
                report("core.display")
                    .field("reason", reason)
                    .field("index", d.index)
                    .text("name", &d.name)
                    .field("x", d.x)
                    .field("y", d.y)
                    .field("width", d.width)
                    .field("height", d.height)
                    .field("scale", d.scale)
                    .field("rotation", d.rotation)
                    .field("frequency", d.frequency)
                    .field("primary", d.primary)
                    .info();
            }
        }
        Err(error) => line.text("displays_error", &error).warn(),
    }
}

/// 诊断包元数据中的环境部分：系统版本、显示器布局与缩放、macOS 授权。
pub fn summary_json() -> serde_json::Value {
    let displays = match displays() {
        Ok(list) => serde_json::Value::Array(
            list.iter()
                .map(|d| {
                    serde_json::json!({
                        "index": d.index, "x": d.x, "y": d.y, "width": d.width, "height": d.height,
                        "scale": d.scale, "rotation": d.rotation, "frequency": d.frequency, "primary": d.primary
                    })
                })
                .collect(),
        ),
        Err(error) => serde_json::json!({ "error": super::report::redact(&error) }),
    };
    #[allow(unused_mut)]
    let mut value = serde_json::json!({ "osVersion": os_version(), "displays": displays });
    #[cfg(target_os = "macos")]
    {
        value["permissions"] = serde_json::json!({
            "screenCapture": crate::macos::screen_capture_granted(),
            "accessibility": crate::macos::accessibility_trusted(),
            "inputMonitoring": crate::macos::input_monitoring_granted(),
        });
    }
    value
}

/// 显示器布局摘要，供出错日志附带：`0:0,0,2560x1440@1.5*;1:2560,0,1920x1080@1`（`*` 为主屏）。
pub fn layout_summary() -> String {
    match displays() {
        Ok(displays) => summarize(&displays),
        Err(_) => "unavailable".into(),
    }
}

fn summarize(displays: &[DisplayInfo]) -> String {
    displays
        .iter()
        .map(|d| {
            format!(
                "{}:{},{},{}x{}@{}{}",
                d.index,
                d.x,
                d.y,
                d.width,
                d.height,
                d.scale,
                if d.primary { "*" } else { "" }
            )
        })
        .collect::<Vec<_>>()
        .join(";")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plist_and_os_release_values_are_read() {
        let plist = "<dict>\n\t<key>ProductBuildVersion</key>\n\t<string>23F79</string>\n\t<key>ProductVersion</key>\n\t<string>14.5</string>\n</dict>";
        assert_eq!(plist_value(plist, "ProductVersion").as_deref(), Some("14.5"));
        assert_eq!(plist_value(plist, "ProductBuildVersion").as_deref(), Some("23F79"));
        assert_eq!(plist_value(plist, "Missing"), None);
        let release = "NAME=\"Ubuntu\"\nPRETTY_NAME=\"Ubuntu 24.04 LTS\"\n";
        assert_eq!(os_release_name(release).as_deref(), Some("Ubuntu 24.04 LTS"));
        assert_eq!(os_release_name("NAME=Arch\n").as_deref(), Some("Arch"));
    }

    #[test]
    fn layout_summary_marks_the_primary_display() {
        let display = |index, x, primary| DisplayInfo {
            index,
            name: String::new(),
            x,
            y: 0,
            width: 1920,
            height: 1080,
            scale: 1.5,
            rotation: 0.0,
            frequency: 60.0,
            primary,
        };
        assert_eq!(
            summarize(&[display(0, 0, true), display(1, -1920, false)]),
            "0:0,0,1920x1080@1.5*;1:-1920,0,1920x1080@1.5"
        );
    }

    #[test]
    fn os_version_is_never_empty() {
        assert!(!os_version().is_empty());
        let summary = summary_json();
        assert!(summary["osVersion"].is_string());
        assert!(summary["displays"].is_array() || summary["displays"]["error"].is_string());
    }
}
