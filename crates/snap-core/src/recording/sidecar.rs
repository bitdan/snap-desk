//! 录像的编辑数据：光标轨道、输入轨道与编辑参数。
//!
//! 放在应用本地数据目录的 `recordings/<视频路径摘要>/` 下，保存目录里只留视频本身；
//! 每个目录另存一份视频路径（`video`），视频被删除后由 [`prune`] 清掉对应数据。
//! 视频移动或改名后数据就找不到了，只能按原样导出。
//!
//! 旧版把这些文件写在视频旁（`录屏.cursor`、`录屏.input`、`录屏.polish.json`）：读取时新位置没有就用旧文件，
//! 编辑参数保存到新位置时顺带删掉旧文件。取不到数据目录时仍写在视频旁。
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// 光标轨道（二进制，见 `cursor_track`）。
    Cursor,
    /// 快捷键提示与滚轮（JSON，见 `input_track`）。
    Input,
    /// 编辑窗口的参数（JSON，见 `polish::Params`）。
    Params,
}

impl Kind {
    const ALL: [Kind; 3] = [Kind::Cursor, Kind::Input, Kind::Params];

    fn file_name(self) -> &'static str {
        match self {
            Kind::Cursor => "cursor",
            Kind::Input => "input.json",
            Kind::Params => "polish.json",
        }
    }

    fn legacy_extension(self) -> &'static str {
        match self {
            Kind::Cursor => "cursor",
            Kind::Input => "input",
            Kind::Params => "polish.json",
        }
    }
}

/// 记录视频路径的文件名。
const INDEX: &str = "video";

fn root() -> Option<PathBuf> {
    #[cfg(test)]
    return Some(std::env::temp_dir().join(format!("snap-desk-test-recordings-{}", std::process::id())));
    #[cfg(not(test))]
    crate::paths::local_data_dir().map(|dir| dir.join("recordings"))
}

/// 视频路径的规范形式：绝对路径；Windows 不区分大小写，统一为小写。
fn normalized(video: &Path) -> String {
    let absolute = std::path::absolute(video).unwrap_or_else(|_| video.to_path_buf());
    let text = absolute.to_string_lossy().into_owned();
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text
    }
}

/// 这段录像的数据目录（不保证存在）。
fn folder(video: &Path) -> Option<PathBuf> {
    root().map(|root| folder_in(&root, video))
}

fn folder_in(root: &Path, video: &Path) -> PathBuf {
    let digest = blake3::hash(normalized(video).as_bytes()).to_hex();
    root.join(&digest.as_str()[..32])
}

fn legacy(video: &Path, kind: Kind) -> PathBuf {
    video.with_extension(kind.legacy_extension())
}

/// 读取用的路径：新位置有文件就用它，否则视频旁有旧文件就用旧文件，都没有时为新位置。
pub fn read_path(video: &Path, kind: Kind) -> PathBuf {
    let Some(folder) = folder(video) else {
        return legacy(video, kind);
    };
    let path = folder.join(kind.file_name());
    if path.is_file() {
        return path;
    }
    let old = legacy(video, kind);
    if old.is_file() {
        old
    } else {
        path
    }
}

/// 写入用的路径：建好数据目录并记下视频路径后返回新位置。
pub fn write_path(video: &Path, kind: Kind) -> Result<PathBuf, String> {
    match root() {
        Some(root) => write_path_in(&root, video, kind),
        None => Ok(legacy(video, kind)),
    }
}

fn write_path_in(root: &Path, video: &Path, kind: Kind) -> Result<PathBuf, String> {
    let folder = folder_in(root, video);
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let index = folder.join(INDEX);
    if !index.is_file() {
        let absolute = std::path::absolute(video).unwrap_or_else(|_| video.to_path_buf());
        std::fs::write(&index, absolute.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
    }
    Ok(folder.join(kind.file_name()))
}

/// 视频旁的旧文件（迁移到新位置后删除）。
pub fn remove_legacy(video: &Path, kind: Kind) {
    let old = legacy(video, kind);
    if old.is_file() {
        let _ = std::fs::remove_file(old);
    }
}

/// 删除这段录像的全部编辑数据（新位置与视频旁的旧文件）。
pub fn remove(video: &Path) {
    if let Some(folder) = folder(video) {
        let _ = std::fs::remove_dir_all(folder);
    }
    for kind in Kind::ALL {
        remove_legacy(video, kind);
    }
}

/// 清掉视频已经不在的数据目录；返回清掉的个数。
///
/// 视频所在的目录也不在时（移动硬盘未接入、网络盘断开）保留数据，免得误删。
pub fn prune() -> usize {
    root().map_or(0, |root| prune_in(&root))
}

/// 启动时在后台执行 [`prune`]。
pub fn prune_in_background() {
    let spawned = std::thread::Builder::new().name("recording-data-prune".into()).spawn(|| {
        let removed = prune();
        if removed > 0 {
            log::info!("event=recording.data_pruned module=recording count={removed}");
        }
    });
    if let Err(error) = spawned {
        log::warn!("event=recording.data_prune_failed module=recording error={error}");
    }
}

fn prune_in(root: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else { return 0 };
    let mut removed = 0;
    for entry in entries.flatten() {
        let folder = entry.path();
        if !folder.is_dir() {
            continue;
        }
        let video = match std::fs::read_to_string(folder.join(INDEX)) {
            Ok(text) => PathBuf::from(text),
            // 没有索引的目录是写到一半的残留。
            Err(_) => {
                if std::fs::remove_dir_all(&folder).is_ok() {
                    removed += 1;
                }
                continue;
            }
        };
        let parent_present = video.parent().is_some_and(Path::is_dir);
        if parent_present && !video.exists() && std::fs::remove_dir_all(&folder).is_ok() {
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_data_out_of_the_video_folder() {
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("录屏 1.mp4");
        std::fs::write(&video, b"").unwrap();
        let path = write_path(&video, Kind::Params).unwrap();
        std::fs::write(&path, b"{}").unwrap();
        assert!(!path.starts_with(dir.path()), "数据不放在保存目录里");
        assert_eq!(read_path(&video, Kind::Params), path);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "保存目录里只有视频");
        remove(&video);
        assert!(!path.exists());
    }

    #[test]
    fn falls_back_to_legacy_files_beside_the_video() {
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("录屏.mp4");
        let old = dir.path().join("录屏.cursor");
        assert_ne!(read_path(&video, Kind::Cursor), old, "没有旧文件时用新位置");
        std::fs::write(&old, b"x").unwrap();
        assert_eq!(read_path(&video, Kind::Cursor), old);
        let new = write_path(&video, Kind::Cursor).unwrap();
        std::fs::write(&new, b"y").unwrap();
        assert_eq!(read_path(&video, Kind::Cursor), new, "新位置优先");
        remove(&video);
        assert!(!old.exists() && !new.exists());
    }

    #[test]
    fn prune_drops_data_of_deleted_videos_only() {
        // 单独的数据根目录：并行的其他测试的数据不受影响。
        let root = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let kept = dir.path().join("保留.mp4");
        let gone = dir.path().join("已删.mp4");
        let offline = dir.path().join("不在的盘").join("录屏.mp4");
        std::fs::write(&kept, b"").unwrap();
        for video in [&kept, &gone, &offline] {
            std::fs::write(write_path_in(root.path(), video, Kind::Input).unwrap(), b"{}").unwrap();
        }
        std::fs::create_dir(root.path().join("残留")).unwrap();
        assert_eq!(prune_in(root.path()), 2);
        assert!(folder_in(root.path(), &kept).is_dir());
        assert!(!folder_in(root.path(), &gone).exists());
        assert!(folder_in(root.path(), &offline).is_dir(), "所在目录不在时保留");
    }
}
