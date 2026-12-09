//! Windows 控制台启动器，打包时复制为安装目录里的 `snap-desk.com`，与 `snap-desk.exe` 并排。
//!
//! 为什么需要：`snap-desk.exe` 是 GUI 子系统程序（双击、开机自启不弹黑框），PowerShell 不会等待这类程序结束，
//! 即使把输出赋给变量也会提前关闭管道，脚本拿不到结果和退出码。本程序是控制台子系统程序，终端会等它；
//! 它再启动同目录的 `snap-desk.exe` 并等待，子进程继承本进程的标准句柄，结果直接写进终端、管道或文件。
//!
//! 如何被选中：在终端输入 `snap-desk`（不带扩展名）时，Windows 按 PATHEXT 顺序先找到 `.com`。
//! 双击、快捷方式与开机自启指向 `.exe`，不经过本程序。
//!
//! 只有脚本用子命令（见 `snap_core::cli::parse`）才等待：其他参数（不带参数启动、`--action` 等）会启动或唤起托盘程序，
//! 等它就会让终端一直挂起，所以启动后立即返回。

/// 需要等待结果的子命令，与 `snap_core::cli::parse` 识别的第一个参数一致（本程序不依赖 snap-core，保持体积小）。
const WAITED: [&str; 7] = ["capture", "ocr", "help", "-h", "--help", "version", "--version"];

/// 第一个参数是脚本用子命令时返回 true。
fn waits_for(first: Option<&std::ffi::OsStr>) -> bool {
    first.and_then(|arg| arg.to_str()).is_some_and(|arg| WAITED.contains(&arg))
}

#[cfg(windows)]
fn main() {
    use std::process::{exit, Command};

    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    // 主程序与本程序同目录同名，只是扩展名为 .exe（snap-desk.com → snap-desk.exe）。
    let target = match std::env::current_exe() {
        Ok(path) => path.with_extension("exe"),
        Err(error) => {
            eprintln!("snap-desk: 无法定位程序位置：{error}");
            exit(1);
        }
    };
    let mut command = Command::new(&target);
    command.args(&args);
    if !waits_for(args.first().map(|arg| arg.as_os_str())) {
        // 启动界面：不等待，也不让托盘程序继承终端句柄（否则终端关闭前句柄一直被占用）。
        use std::process::Stdio;
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        match command.spawn() {
            Ok(_) => exit(0),
            Err(error) => {
                eprintln!("snap-desk: 无法启动 {}：{error}", target.display());
                exit(1);
            }
        }
    }
    // 默认继承标准输入、输出与错误：子进程的 cli 入口看到有效句柄，不会再去附加控制台。
    match command.status() {
        Ok(status) => exit(status.code().unwrap_or(1)),
        Err(error) => {
            eprintln!("snap-desk: 无法启动 {}：{error}", target.display());
            exit(1);
        }
    }
}

/// macOS、Linux 的主程序本身就能在终端里等待与输出，不需要启动器。
#[cfg(not(windows))]
fn main() {
    eprintln!("snap-desk 控制台启动器只用于 Windows，请直接运行 snap-desk。");
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    use super::waits_for;
    use std::ffi::OsStr;

    #[test]
    fn waits_only_for_script_subcommands() {
        for arg in ["capture", "ocr", "help", "--help", "version"] {
            assert!(waits_for(Some(OsStr::new(arg))), "{arg}");
        }
        for arg in ["--action", "--capture", "--autostart", "--polish"] {
            assert!(!waits_for(Some(OsStr::new(arg))), "{arg}");
        }
        assert!(!waits_for(None));
    }
}
