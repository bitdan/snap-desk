//! 脚本用子命令的应用入口（`snap-desk capture`、`snap-desk ocr` 等，解析与执行见 `snap_core::cli`）。
//!
//! 在 `main` 最前面调用，早于日志与单实例：子命令在当前进程里完成后直接退出，
//! 不打开界面、不把参数转交给正在运行的托盘实例，也不轮转正在运行的实例所写的日志文件。
//!
//! Windows 发布版是 GUI 子系统程序，从终端启动时没有控制台：标准输出被重定向（管道、文件、
//! PowerShell 变量赋值）时句柄由父进程继承，可以直接写；没有重定向时才接到父进程的控制台上。
use snap_core::cli::{self, Command, Context, Error, Output};
use std::io::{IsTerminal, Write};

/// 参数是子命令时执行并返回退出码；否则返回 None，按原流程启动界面。
pub fn run(args: &[String]) -> Option<i32> {
    let parsed = match cli::parse(args) {
        Ok(None) => return None,
        Ok(Some(command)) => Ok(command),
        Err(error) => Err(error),
    };
    attach_console();
    let result = parsed.and_then(|command| {
        // 图片字节写进终端只会是乱码，要求重定向到文件或管道。
        if matches!(command, Command::Capture { output: Output::Stdout, .. }) && std::io::stdout().is_terminal() {
            return Err(Error::Usage("-o - 会把图片字节写到标准输出，请重定向到文件或管道，或用 -o <文件>。".into()));
        }
        let settings_path = crate::shell::settings_path();
        let context = Context {
            settings_path: settings_path.as_deref(),
            version: env!("CARGO_PKG_VERSION"),
        };
        cli::run(&command, &context, &mut std::io::stdout().lock(), &mut std::io::stderr().lock())
    });
    let mut err = std::io::stderr().lock();
    Some(match result {
        Ok(()) => 0,
        Err(error) => {
            let _ = writeln!(err, "snap-desk: {}", error.message());
            if matches!(error, Error::Usage(_)) {
                let _ = writeln!(err, "\n{}", cli::USAGE);
            }
            error.exit_code()
        }
    })
}

/// 标准句柄为空（GUI 子系统程序从终端直接启动、没有重定向）时接到父进程的控制台。
/// 已重定向的句柄保持不动，结果才能进入管道或文件。父进程没有控制台（如资源管理器双击）时什么也不做。
/// Rust 标准库每次写出都重新取标准句柄，所以这里换上的句柄对之后的 `stdout()` / `stderr()` 生效。
#[cfg(windows)]
fn attach_console() {
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    use windows_sys::Win32::System::Console::{
        AttachConsole, GetStdHandle, SetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE, STD_HANDLE,
        STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };

    let missing = |id: STD_HANDLE| {
        // SAFETY: 只查询本进程的标准句柄，不转移所有权。
        let handle = unsafe { GetStdHandle(id) };
        handle.is_null() || handle == INVALID_HANDLE_VALUE
    };
    let wanted: Vec<(STD_HANDLE, &str)> = [
        (STD_INPUT_HANDLE, "CONIN$"),
        (STD_OUTPUT_HANDLE, "CONOUT$"),
        (STD_ERROR_HANDLE, "CONOUT$"),
    ]
    .into_iter()
    .filter(|(id, _)| missing(*id))
    .collect();
    // SAFETY: 本进程此时还没有控制台；附加失败（父进程无控制台）时保持原状。
    if wanted.is_empty() || unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } == 0 {
        return;
    }
    for (id, name) in wanted {
        // 较新的 Windows 在附加时会自动补上空的标准句柄；仍为空的才手动打开控制台设备。
        if !missing(id) {
            continue;
        }
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        // SAFETY: 名称以 0 结尾；句柄交给 SetStdHandle 后在进程生命周期内一直使用，进程退出时由系统回收。
        unsafe {
            let handle = CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            if handle != INVALID_HANDLE_VALUE {
                SetStdHandle(id, handle);
            }
        }
    }
}

/// macOS、Linux 的程序始终继承终端的标准句柄，无需处理。
#[cfg(not(windows))]
fn attach_console() {}
