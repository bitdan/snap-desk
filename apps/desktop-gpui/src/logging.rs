//! 日志：`log` 门面 + 追加写入应用日志目录。
//!
//! 与旧版共用日志目录（`snap_core::paths::log_dir`），但写入独立文件 `snap-desk-gpui.log`，
//! 两个程序同时运行时不会交错写同一文件。日志器自身失败（磁盘满、文件被占用）只丢弃该条，
//! 不影响用户操作，也不在失败路径递归记录。
//!
//! 级别：本机偏好 `logging.json`（配置目录，与旧版相同，设置窗口“日志”页可改，立即生效）；
//! 环境变量 `SNAP_DESK_LOG` 存在时以它为准（调试用，可到 trace）。
//!
//! 详细日志（见 `snap_core::diagnostics::report`）：
//! - 每行写入前统一脱敏（主目录 → `~`，URL 查询串与令牌去掉），即使调用处直接格式化了错误文本。
//! - 活动文件超过 [`ROTATE_BYTES`] 时（启动时与运行中）轮转为 `.log.1`…`.log.{KEEP}`，合计约 20MB。
//! - 启动时与本次运行第一次 ERROR 时记录运行环境（系统、显示器布局与缩放、macOS 授权）。
//! - panic：一行记消息、位置、线程与进行中的会话，随后每帧一行，地址记为“程序名+偏移”，
//!   release 构建剥离了符号也能用对应版本的 PDB / dSYM / debug 文件离线还原。
use snap_core::diagnostics::{environment, level, logs::Level, report};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU8, Ordering},
        Mutex,
    },
};

/// 当前阈值（core `level::code` 编码）。
static LEVEL: AtomicU8 = AtomicU8::new(2);
/// 由环境变量固定级别时，运行时修改只写偏好、不改变过滤。
static FIXED: AtomicBool = AtomicBool::new(false);
/// 本次运行已记录过“首次出错”的环境快照。
static ERROR_SNAPSHOT: AtomicBool = AtomicBool::new(false);

/// 日志文件基名（活动文件 `{BASE}.log`，轮转为 `{BASE}.log.1`…）。
pub const BASE: &str = "snap-desk-gpui";

/// 当前生效阈值。
pub fn level() -> Level {
    level::from_code(LEVEL.load(Ordering::Relaxed))
}

/// 先原子写入偏好再更新过滤；环境变量固定级别时只写偏好。
pub fn set_level(value: Level) -> Result<(), String> {
    let path = snap_core::paths::config_dir()
        .ok_or("无法定位配置目录。")?
        .join(level::FILE_NAME);
    level::persist(&path, value)?;
    if !FIXED.load(Ordering::Relaxed) {
        LEVEL.store(level::code(value), Ordering::Relaxed);
    }
    Ok(())
}

/// 环境变量固定了级别（设置页提示修改暂不生效）。
pub fn fixed_by_environment() -> bool {
    FIXED.load(Ordering::Relaxed)
}

/// 活动文件超过此大小即轮转。
const ROTATE_BYTES: u64 = 5 * 1024 * 1024;
/// 保留的轮转归档数量（`.log.1` 最新）。
const KEEP: u8 = 3;
const FILE_NAME: &str = "snap-desk-gpui.log";
/// panic 时最多记录的调用栈帧数。
const MAX_FRAMES: usize = 64;

struct Sink {
    path: PathBuf,
    file: File,
    written: u64,
}

impl Sink {
    fn open(path: PathBuf) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        if fs::metadata(&path).is_ok_and(|meta| meta.len() > ROTATE_BYTES) {
            rotate(&path);
        }
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self { path, file, written })
    }

    fn write(&mut self, line: &str) {
        if self.written > ROTATE_BYTES {
            let _ = self.file.flush();
            rotate(&self.path);
            match OpenOptions::new().create(true).append(true).open(&self.path) {
                Ok(file) => {
                    self.file = file;
                    self.written = 0;
                }
                // 重开失败继续写旧句柄（已改名为 .1），不丢日志。
                Err(_) => self.written = 0,
            }
        }
        if self.file.write_all(line.as_bytes()).is_ok() {
            self.written += line.len() as u64;
        }
    }
}

/// `.log.{KEEP}` 删除，其余序号后移，活动文件成为 `.log.1`；早期版本的 `.log.old` 一并删除。
fn rotate(path: &Path) {
    let archive = |n: u8| PathBuf::from(format!("{}.{n}", path.display()));
    let _ = fs::remove_file(archive(KEEP));
    for n in (1..KEEP).rev() {
        let _ = fs::rename(archive(n), archive(n + 1));
    }
    let _ = fs::rename(path, archive(1));
    let _ = fs::remove_file(path.with_extension("log.old"));
}

struct FileLogger {
    level: log::LevelFilter,
    /// Mutex 让多线程写入的行不交错；锁中毒后放弃文件输出。
    sink: Option<Mutex<Sink>>,
    /// 调试构建同时输出到 stderr，便于在终端里观察快捷键与托盘事件。
    stderr: bool,
}

impl log::Log for FileLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        if FIXED.load(Ordering::Relaxed) {
            metadata.level() <= self.level
        } else {
            level::allows(level(), metadata.level())
        }
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) || benign(record) {
            return;
        }
        let line = format_line(
            &chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%.3f%:z").to_string(),
            record.level(),
            record.target(),
            &report::redact(&record.args().to_string()),
        );
        if self.stderr {
            let _ = std::io::stderr().write_all(line.as_bytes());
        }
        if let Some(sink) = &self.sink {
            if let Ok(mut sink) = sink.lock() {
                sink.write(&line);
            }
        }
        if record.level() == log::Level::Error && !ERROR_SNAPSHOT.swap(true, Ordering::Relaxed) {
            // 枚举显示器可能较慢，也可能再次写日志：放到独立线程，不在日志锁内进行。
            let _ = std::thread::Builder::new()
                .name("log-environment".into())
                .spawn(|| environment::log_snapshot("first_error", env!("CARGO_PKG_VERSION")));
        }
    }

    fn flush(&self) {
        if let Some(sink) = &self.sink {
            if let Ok(mut sink) = sink.lock() {
                let _ = sink.file.flush();
            }
        }
    }
}

/// 一条日志一行：消息里的换行写成 `\n`，避免续行被当作独立（且无法解析）的记录。
fn format_line(time: &str, level: log::Level, target: &str, message: &str) -> String {
    let message = message.replace('\r', "\\r").replace('\n', "\\n");
    format!("{time} {level:<5} {target} {message}\n")
}

/// 级别取环境变量 `SNAP_DESK_LOG`（error/warn/info/debug/trace）；未设置时读本机偏好，缺省 info。
/// 返回日志文件路径；目录不可用时只输出到 stderr。
pub fn init() -> Option<PathBuf> {
    let fixed = std::env::var("SNAP_DESK_LOG")
        .ok()
        .and_then(|value| value.parse::<log::LevelFilter>().ok());
    FIXED.store(fixed.is_some(), Ordering::Relaxed);
    let preference = snap_core::paths::config_dir()
        .map(|dir| level::read(&dir.join(level::FILE_NAME)).unwrap_or(Level::Info))
        .unwrap_or(Level::Info);
    LEVEL.store(level::code(preference), Ordering::Relaxed);
    // 运行时可调到 Debug，最大级别按可能的上限设置，实际过滤在 enabled 中进行。
    let level = fixed.unwrap_or(log::LevelFilter::Debug);
    let path = snap_core::paths::log_dir().map(|dir| dir.join(FILE_NAME));
    let sink = path.clone().and_then(|path| Sink::open(path).ok());
    let logger = FileLogger {
        level,
        sink: sink.map(Mutex::new),
        stderr: cfg!(debug_assertions),
    };
    // 只在进程启动时调用一次；重复设置会失败，此时沿用已有日志器。
    if log::set_boxed_logger(Box::new(logger)).is_ok() {
        log::set_max_level(level);
    }
    // release 版是 windows 子系统，没有控制台；panic 信息默认写 stderr 会丢失，
    // 窗口回调里的 panic 还会直接中止进程（0xc0000409）。先把位置与调用栈写进日志，再交给默认处理。
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log_panic(info);
        log::logger().flush();
        default(info);
    }));
    path
}

/// 记录 panic：一行概要，随后每帧一行。
fn log_panic(info: &std::panic::PanicHookInfo) {
    let message = info
        .payload()
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| info.payload().downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "<non-string payload>".into());
    let location = info
        .location()
        .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
        .unwrap_or_default();
    let thread = std::thread::current();
    report::report("gpui.panic")
        .text("message", &message)
        .text("location", &location)
        .text("thread", thread.name().unwrap_or("<unnamed>"))
        .field("sessions", report::active_sessions())
        .field("version", env!("CARGO_PKG_VERSION"))
        .field("base", format!("{:#x}", image_base()))
        // `location` 已是 panic 的位置；`at` 只会指向这里。
        .without_location()
        .error();
    let image = image_name();
    let base = image_base();
    let mut index = 0;
    backtrace::trace(|frame| {
        let ip = frame.ip() as usize;
        let mut symbol = None;
        let mut source = None;
        // 剥离符号的 release 构建解析不到名称，只留偏移。
        backtrace::resolve_frame(frame, |s| {
            if symbol.is_none() {
                symbol = s.name().map(|n| n.to_string());
                source = s.filename().map(|f| format!("{}:{}", f.display(), s.lineno().unwrap_or(0)));
            }
        });
        report::report("gpui.panic_frame")
            .field("index", index)
            .field("addr", frame_address(&image, base, ip))
            .some("symbol", symbol)
            .some("location", source)
            .without_location()
            .error();
        index += 1;
        index < MAX_FRAMES
    });
}

/// 程序自身的帧记为 `{image}+0x偏移`；超出（系统库）的帧记绝对地址。
fn frame_address(image: &str, base: usize, ip: usize) -> String {
    // 程序映像不会超过 1GB；超出即视为其他模块。
    match ip.checked_sub(base) {
        Some(offset) if base != 0 && offset < (1 << 30) => format!("{image}+{offset:#x}"),
        _ => format!("{ip:#x}"),
    }
}

fn image_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| BASE.into())
}

/// 主程序映像的加载地址：取链接器定义的映像起点符号。
fn image_base() -> usize {
    #[cfg(windows)]
    unsafe extern "C" {
        static __ImageBase: u8;
    }
    #[cfg(windows)]
    return &raw const __ImageBase as usize;
    #[cfg(target_os = "macos")]
    unsafe extern "C" {
        static _mh_execute_header: u8;
    }
    #[cfg(target_os = "macos")]
    return &raw const _mh_execute_header as usize;
    #[cfg(target_os = "linux")]
    unsafe extern "C" {
        static __executable_start: u8;
    }
    #[cfg(target_os = "linux")]
    return &raw const __executable_start as usize;
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    0
}

/// 结构化日志入口：`logging::event("gpui.capture_failed").sid(..).field(..).message(&error).error()`。
pub use report::report as event;

/// 第一次打开窗口后记录渲染所用的 GPU（GPUI 在 macOS 上不提供，记为 unavailable）。
pub fn log_gpu_once(window: &gpui_kit::Window) {
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Ordering::Relaxed) {
        return;
    }
    match window.gpu_specs() {
        Some(gpu) => event("gpui.gpu")
            .text("device", &gpu.device_name)
            .text("driver", &gpu.driver_name)
            .text("driver_info", &gpu.driver_info)
            .field("software", gpu.is_software_emulated)
            .info(),
        None => event("gpui.gpu").field("device", "unavailable").info(),
    }
}

/// 记录启动时的运行环境（主线程调用）。
pub fn log_environment() {
    environment::log_snapshot("startup", env!("CARGO_PKG_VERSION"));
}

/// 诊断自测：故意触发的 panic 发生在哪里。
#[derive(Clone, Copy, Debug, PartialEq)]
enum TestPanic {
    /// 主线程，启动时立即发生，进程随即退出。
    Main,
    /// 名为 `test-panic` 的后台线程，应用照常运行。
    Thread,
}

/// `SNAP_DESK_TEST_PANIC` 的取值：`1` / `main` → 主线程，`thread` → 后台线程；未设置、空或 `0` 不触发。
/// 其他取值返回 `Err`（记一条警告后忽略），不让拼错的值意外让应用崩溃。
fn test_panic_mode(value: Option<&str>) -> Result<Option<TestPanic>, ()> {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("0") => Ok(None),
        Some("1") | Some("main") => Ok(Some(TestPanic::Main)),
        Some("thread") => Ok(Some(TestPanic::Thread)),
        Some(_) => Err(()),
    }
}

/// 设置了环境变量 `SNAP_DESK_TEST_PANIC` 时故意 panic，用来在 release 构建里实测崩溃记录
/// （消息、位置、线程、进行中的会话与“程序名+偏移”的调用栈）。未设置时什么也不做。
/// 在日志初始化与启动环境记录之后调用。
pub fn test_panic_from_env() {
    let value = std::env::var("SNAP_DESK_TEST_PANIC").ok();
    let mode = match test_panic_mode(value.as_deref()) {
        Ok(Some(mode)) => mode,
        Ok(None) => return,
        Err(()) => {
            event("gpui.test_panic_ignored")
                .text("value", value.as_deref().unwrap_or(""))
                .field("expected", "1|main|thread")
                .warn();
            return;
        }
    };
    event("gpui.test_panic").field("mode", format!("{mode:?}")).warn();
    let trigger = || {
        // 登记一个会话，确认 panic 记录里的 sessions 字段。
        let _session = report::begin("test");
        panic!("SNAP_DESK_TEST_PANIC: deliberate test panic");
    };
    match mode {
        TestPanic::Main => trigger(),
        TestPanic::Thread => {
            let _ = std::thread::Builder::new().name("test-panic".into()).spawn(trigger);
        }
    }
}

/// GPUI 框架已知无害的错误日志（目标为空）：关闭窗口后迟到的激活 / 悬停状态通知找不到窗口；
/// 未安装 DirectX 调试层时取调试接口失败（随后另有 WARN 说明）。它们不代表故障，只会淹没真正的错误。
fn benign(record: &log::Record) -> bool {
    if record.level() != log::Level::Error || !record.target().is_empty() {
        return false;
    }
    let message = record.args().to_string();
    ((message.starts_with("handling active status change for window")
        || message.starts_with("handling hover status change for window"))
        && message.contains("window not found"))
        || message.contains("0x887A002D")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_panic_switch_needs_an_explicit_value() {
        assert_eq!(test_panic_mode(None), Ok(None));
        assert_eq!(test_panic_mode(Some("")), Ok(None));
        assert_eq!(test_panic_mode(Some("0")), Ok(None));
        assert_eq!(test_panic_mode(Some("1")), Ok(Some(TestPanic::Main)));
        assert_eq!(test_panic_mode(Some(" Main ")), Ok(Some(TestPanic::Main)));
        assert_eq!(test_panic_mode(Some("thread")), Ok(Some(TestPanic::Thread)));
        assert_eq!(test_panic_mode(Some("yes")), Err(()));
    }

    #[test]
    fn filters_only_known_framework_noise() {
        let check = |level, target: &str, message: std::fmt::Arguments| {
            super::benign(&log::Record::builder().level(level).target(target).args(message).build())
        };
        assert!(check(log::Level::Error, "", format_args!("handling active status change for window WindowId(3): window not found")));
        assert!(check(log::Level::Error, "", format_args!("handling hover status change for window WindowId(2v1): window not found")));
        assert!(check(log::Level::Error, "", format_args!("缺失的 SDK 组件。 (0x887A002D)")));
        assert!(!check(log::Level::Error, "", format_args!("handling active status change for window WindowId(3): other")));
        assert!(!check(log::Level::Error, "snap_desk_gpui", format_args!("window not found 0x887A002D")));
        assert!(!check(log::Level::Warn, "", format_args!("0x887A002D")));
    }

    #[test]
    fn lines_stay_single_and_parse_back() {
        let line = format_line("2026-11-29T10:00:00.000+08:00", log::Level::Error, "x", "event=gpui.a message=first\r\nsecond");
        assert_eq!(line.matches('\n').count(), 1);
        let entry = snap_core::diagnostics::logs::sanitize(line.trim_end(), &[]).unwrap();
        assert!(entry.message.starts_with("event=gpui.a"));
    }

    #[test]
    fn rotation_shifts_archives_and_drops_the_oldest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let name = |suffix: &str| dir.path().join(format!("{FILE_NAME}{suffix}"));
        for (suffix, body) in [("", "active"), (".1", "one"), (".2", "two"), (".3", "three"), (".old", "legacy")] {
            fs::write(name(suffix), body).unwrap();
        }
        rotate(&path);
        assert!(!path.exists());
        assert_eq!(fs::read_to_string(name(".1")).unwrap(), "active");
        assert_eq!(fs::read_to_string(name(".2")).unwrap(), "one");
        assert_eq!(fs::read_to_string(name(".3")).unwrap(), "two");
        assert!(!name(".old").exists());
        assert!(!name(".4").exists());
    }

    #[test]
    fn sink_rotates_while_running() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let mut sink = Sink::open(path.clone()).unwrap();
        sink.written = ROTATE_BYTES + 1;
        sink.write("after\n");
        drop(sink);
        assert_eq!(fs::read_to_string(&path).unwrap(), "after\n");
        assert!(dir.path().join(format!("{FILE_NAME}.1")).exists());
    }

    #[test]
    fn frame_addresses_are_relative_to_the_image() {
        assert_eq!(frame_address("app.exe", 0x1000, 0x1234), "app.exe+0x234");
        assert_eq!(frame_address("app.exe", 0x1000, 0x10), "0x10");
        assert_eq!(frame_address("app.exe", 0, 0x10), "0x10");
        let base = image_base();
        let here = frame_address as fn(&str, usize, usize) -> String as usize;
        assert!(frame_address("x", base, here).starts_with("x+0x"), "base={base:#x} here={here:#x}");
    }
}
