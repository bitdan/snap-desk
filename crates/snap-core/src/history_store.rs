//! 磁盘历史的通用存储，贴图历史与截图历史共用。
//!
//! 每条记录一个目录：`image.png` 为图片，`state.json` 为该历史自己的状态。目录名是毫秒时间戳补零加序号，
//! 按字符串排序即按时间排序，越大越新。先写临时目录再改名，中途失败不会留下缺文件的记录。
use serde::{de::DeserializeOwned, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const IMAGE: &str = "image.png";
const STATE: &str = "state.json";

#[derive(Clone, Debug)]
pub struct DirStore {
    dir: PathBuf,
    /// 错误提示里的名称，例如“贴图历史”。
    label: &'static str,
}

impl DirStore {
    pub fn new(dir: impl Into<PathBuf>, label: &'static str) -> Self {
        Self {
            dir: dir.into(),
            label,
        }
    }

    /// 写入一条记录，返回 id。`write_image` 负责把图片写到给定路径。
    pub fn write<S: Serialize>(
        &self,
        at: i64,
        state: &S,
        write_image: impl FnOnce(&Path) -> Result<(), String>,
    ) -> Result<String, String> {
        let label = self.label;
        let id = unique_id(at);
        let dir = self.dir.join(&id);
        let partial = self.dir.join(format!(".{id}.partial"));
        let _ = fs::remove_dir_all(&partial);
        fs::create_dir_all(&partial).map_err(|e| format!("无法创建{label}目录：{e}"))?;
        let result = (|| {
            write_image(&partial.join(IMAGE))?;
            let json = serde_json::to_vec(state).map_err(|e| e.to_string())?;
            fs::write(partial.join(STATE), json).map_err(|e| format!("无法保存{label}：{e}"))?;
            fs::rename(&partial, &dir).map_err(|e| format!("无法保存{label}：{e}"))
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(&partial);
        }
        result.map(|()| id)
    }

    /// 全部记录 id，最新的在前；跳过写入中的临时目录。
    pub fn ids(&self) -> Vec<String> {
        let Ok(read) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut ids: Vec<String> = read
            .flatten()
            .filter(|item| item.path().is_dir())
            .filter_map(|item| item.file_name().to_str().map(str::to_owned))
            .filter(|id| !id.starts_with('.'))
            .collect();
        ids.sort_by(|a, b| b.cmp(a));
        ids
    }

    pub fn read_state<S: DeserializeOwned>(&self, id: &str) -> Result<S, String> {
        let label = self.label;
        let bytes = fs::read(self.entry_dir(id)?.join(STATE))
            .map_err(|e| format!("无法读取{label}：{e}"))?;
        serde_json::from_slice(&bytes).map_err(|e| format!("{label}已损坏：{e}"))
    }

    pub fn image_path(&self, id: &str) -> Result<PathBuf, String> {
        Ok(self.entry_dir(id)?.join(IMAGE))
    }

    pub fn remove(&self, id: &str) -> Result<(), String> {
        let label = self.label;
        fs::remove_dir_all(self.entry_dir(id)?).map_err(|e| format!("无法删除{label}：{e}"))
    }

    pub fn clear(&self) -> Result<(), String> {
        match fs::remove_dir_all(&self.dir) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("无法清空{}：{error}", self.label)),
        }
    }

    /// 全部记录的总字节数。
    pub fn bytes(&self) -> u64 {
        self.ids()
            .iter()
            .map(|id| dir_size(&self.dir.join(id)))
            .sum()
    }

    /// 保留最新的 `entries` 条，且总大小不超过 `bytes`（最新一条总是保留）。
    pub fn trim(&self, entries: usize, bytes: u64) {
        let mut used = 0;
        for (index, id) in self.ids().into_iter().enumerate() {
            used += dir_size(&self.dir.join(&id));
            if index >= entries || (index > 0 && used > bytes) {
                let _ = self.remove(&id);
            }
        }
    }

    /// id 只能是本目录下的条目名，不能借此访问其他路径。
    fn entry_dir(&self, id: &str) -> Result<PathBuf, String> {
        if id.is_empty()
            || id.starts_with('.')
            || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            return Err(format!("{}条目无效。", self.label));
        }
        Ok(self.dir.join(id))
    }
}

fn dir_size(dir: &Path) -> u64 {
    fs::read_dir(dir)
        .map(|read| {
            read.flatten()
                .filter_map(|item| item.metadata().ok())
                .map(|m| m.len())
                .sum()
        })
        .unwrap_or(0)
}

/// 毫秒时间戳补零到 16 位（按字符串排序即按时间排序），同一毫秒内再加序号。
fn unique_id(at: i64) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed) % 10_000;
    format!("{:016}-{sequence:04}", at.max(0))
}

/// 当前 Unix 毫秒。
pub fn now_millis() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(store: &DirStore, at: i64, size: usize) -> String {
        store
            .write(at, &at, |path| {
                fs::write(path, vec![0u8; size]).map_err(|e| e.to_string())
            })
            .unwrap()
    }

    #[test]
    fn writes_lists_newest_first_and_trims_by_count_and_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let store = DirStore::new(dir.path().join("h"), "测试历史");
        let ids: Vec<_> = (1..=5).map(|at| write(&store, at, 100)).collect();
        assert_eq!(store.ids(), ids.iter().rev().cloned().collect::<Vec<_>>());
        assert_eq!(store.read_state::<i64>(&ids[2]).unwrap(), 3);
        store.trim(3, u64::MAX);
        assert_eq!(store.ids().len(), 3);
        // 每条约 100 字节图片加 1 字节状态：上限 250 只够两条。
        store.trim(10, 250);
        assert_eq!(store.ids(), vec![ids[4].clone(), ids[3].clone()]);
        assert!(store.image_path("../x").is_err());
        store.clear().unwrap();
        assert!(store.ids().is_empty());
    }

    #[test]
    fn failed_image_write_leaves_no_entry() {
        let dir = tempfile::tempdir().unwrap();
        let store = DirStore::new(dir.path(), "测试历史");
        assert!(store.write(1, &1, |_| Err("boom".into())).is_err());
        assert!(store.ids().is_empty());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
