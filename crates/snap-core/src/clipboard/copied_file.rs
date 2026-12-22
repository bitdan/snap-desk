//! 复制截图时附带的 PNG 文件：剪贴板只能引用磁盘上的文件，所以先存到数据目录的 `copied-captures`。
//! 每次复制时清掉一天前的旧文件；最近的留着，避免对方程序还没读完就被删。
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

const KEEP: Duration = Duration::from_secs(24 * 60 * 60);

/// 写入 `name`（重名自动加编号），返回可放进剪贴板的路径。
pub fn write(name: &str, png: &[u8]) -> Result<PathBuf, String> {
    let directory = crate::paths::local_data_dir().ok_or("无法定位数据目录。")?.join("copied-captures");
    write_in(&directory, name, png, SystemTime::now())
}

fn write_in(directory: &Path, name: &str, png: &[u8], now: SystemTime) -> Result<PathBuf, String> {
    fs::create_dir_all(directory).map_err(|e| e.to_string())?;
    clean(directory, now);
    let path = crate::export::unique_path(directory, name);
    fs::write(&path, png).map_err(|e| e.to_string())?;
    Ok(path)
}

fn clean(directory: &Path, now: SystemTime) {
    for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
        let expired = entry.metadata().is_ok_and(|m| {
            m.is_file() && m.modified().is_ok_and(|t| now.duration_since(t).is_ok_and(|age| age > KEEP))
        });
        if expired && entry.path().extension().is_some_and(|e| e == "png") {
            // 被占用时留到下次再删。
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_recent_files_and_removes_day_old_ones() {
        let root = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let first = write_in(root.path(), "a.png", b"1", now).unwrap();
        let second = write_in(root.path(), "a.png", b"2", now).unwrap();
        assert_ne!(first, second);
        assert_eq!(fs::read(&first).unwrap(), b"1");
        let later = now + KEEP + Duration::from_secs(60);
        let third = write_in(root.path(), "b.png", b"3", later).unwrap();
        assert!(!first.exists() && !second.exists() && third.exists());
    }
}
