//! 把文件移到系统回收站（废纸篓），可以从回收站还原。
//!
//! 放不进回收站的位置（网络盘、U 盘、不同文件系统且没有 `gio`）返回错误，文件原样保留，
//! 不会退化成永久删除。
use std::path::Path;

/// 移到回收站；成功后文件不在原位置。
pub fn move_to_trash(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    platform::move_to_trash(path)
}

#[cfg(windows)]
mod platform {
    use std::{os::windows::ffi::OsStrExt, path::Path};
    use windows::{
        core::PCWSTR,
        Win32::{
            Foundation::HWND,
            Storage::FileSystem::GetDriveTypeW,
            UI::Shell::{SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FO_DELETE, SHFILEOPSTRUCTW},
        },
    };

    /// GetDriveTypeW：本地硬盘。
    const DRIVE_FIXED: u32 = 3;

    pub fn move_to_trash(path: &Path) -> Result<(), String> {
        let absolute = std::path::absolute(path).map_err(|e| e.to_string())?;
        // 只有本地硬盘有回收站；其他位置 SHFileOperation 会不经确认直接永久删除。
        let root: Vec<u16> = absolute
            .ancestors()
            .last()
            .unwrap_or(&absolute)
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        if unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } != DRIVE_FIXED {
            return Err("这个位置没有回收站。".into());
        }
        // pFrom 是以两个 0 结尾的路径列表。
        let from: Vec<u16> = absolute.as_os_str().encode_wide().chain([0, 0]).collect();
        let mut operation = SHFILEOPSTRUCTW {
            hwnd: HWND::default(),
            wFunc: FO_DELETE,
            pFrom: PCWSTR(from.as_ptr()),
            pTo: PCWSTR::null(),
            fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT).0 as u16,
            ..Default::default()
        };
        let code = unsafe { SHFileOperationW(&mut operation) };
        if code != 0 || operation.fAnyOperationsAborted.as_bool() {
            return Err(format!("移到回收站失败（{code}）。"));
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use crate::macos::{ns_string, Id};
    use objc2::{class, msg_send, runtime::Bool};
    use std::path::Path;

    pub fn move_to_trash(path: &Path) -> Result<(), String> {
        let path = std::path::absolute(path).map_err(|e| e.to_string())?;
        let path = path.to_str().ok_or("路径包含无法识别的字符。")?;
        objc2::rc::autoreleasepool(|_| unsafe {
            let url: Id = msg_send![class!(NSURL), fileURLWithPath: ns_string(path)];
            let manager: Id = msg_send![class!(NSFileManager), defaultManager];
            let mut error: Id = std::ptr::null_mut();
            let moved: Bool =
                msg_send![manager, trashItemAtURL: url, resultingItemURL: std::ptr::null_mut::<Id>(), error: &mut error];
            if moved.as_bool() {
                Ok(())
            } else {
                Err("移到废纸篓失败。".into())
            }
        })
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::{
        io::Write,
        os::unix::ffi::OsStrExt,
        path::{Path, PathBuf},
    };

    /// 先按 freedesktop.org 回收站规范放进主目录的回收站；跨文件系统时交给 `gio trash`。
    pub fn move_to_trash(path: &Path) -> Result<(), String> {
        let path = std::path::absolute(path).map_err(|e| e.to_string())?;
        match home_trash(&path) {
            Ok(()) => Ok(()),
            Err(_) => gio_trash(&path),
        }
    }

    fn trash_dir() -> Option<PathBuf> {
        dirs::data_dir().map(|dir| dir.join("Trash"))
    }

    fn home_trash(path: &Path) -> Result<(), String> {
        let trash = trash_dir().ok_or("找不到回收站。")?;
        let (files, info) = (trash.join("files"), trash.join("info"));
        std::fs::create_dir_all(&files).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&info).map_err(|e| e.to_string())?;
        let name = path.file_name().ok_or("路径无效。")?.to_string_lossy().into_owned();
        let (stem, extension) = match name.rsplit_once('.') {
            Some((stem, extension)) if !stem.is_empty() => (stem.to_string(), format!(".{extension}")),
            _ => (name.clone(), String::new()),
        };
        let date = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S");
        let body = format!("[Trash Info]\nPath={}\nDeletionDate={date}\n", encode(path));
        for n in 1..1000 {
            let candidate = if n == 1 { name.clone() } else { format!("{stem}.{n}{extension}") };
            // 先独占创建 .trashinfo 占住名字，再移动文件。
            let info_path = info.join(format!("{candidate}.trashinfo"));
            let mut file = match std::fs::OpenOptions::new().write(true).create_new(true).open(&info_path) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.to_string()),
            };
            let written = file.write_all(body.as_bytes()).and_then(|_| std::fs::rename(path, files.join(&candidate)));
            if let Err(error) = written {
                let _ = std::fs::remove_file(&info_path);
                return Err(error.to_string());
            }
            return Ok(());
        }
        Err("回收站里同名文件过多。".into())
    }

    fn gio_trash(path: &Path) -> Result<(), String> {
        let status = std::process::Command::new("gio")
            .arg("trash")
            .arg("--")
            .arg(path)
            .stderr(std::process::Stdio::null())
            .status()
            .map_err(|_| "这个位置没有回收站。".to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err("这个位置没有回收站。".into())
        }
    }

    /// .trashinfo 的 Path 按 URL 规则转义（保留 `/`）。
    fn encode(path: &Path) -> String {
        let mut out = String::new();
        for &byte in path.as_os_str().as_bytes() {
            if byte.is_ascii_alphanumeric() || b"/-_.~".contains(&byte) {
                out.push(byte as char);
            } else {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
        out
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn encodes_paths_for_trash_info() {
            assert_eq!(super::encode(std::path::Path::new("/home/a b/录.mp4")), "/home/a%20b/%E5%BD%95.mp4");
        }
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod platform {
    pub fn move_to_trash(_: &std::path::Path) -> Result<(), String> {
        Err("这个系统不支持回收站。".into())
    }
}
