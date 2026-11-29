//! 截图历史：复制、保存或贴图成功后的整屏底图、选区与标注，供截图浮层里按 `,` `.` 回看。
//!
//! 存在磁盘（`app_local_data_dir/capture/history`），内存里只留元数据；存储格式见 [`crate::history_store`]。
//! 是否跨重启保留由设置决定，不保留时外壳在启动与退出时清空。
use super::{Display, Rect};
use crate::{annotations::Annotation, history_store::DirStore};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// 无论张数设为多少，磁盘占用都不超过该上限（超出时先删最旧的）。
pub const MAX_BYTES: u64 = 1024 * 1024 * 1024;

/// 回看所需的坐标系、选区与标注。
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    pub origin: (i32, i32),
    pub displays: Vec<Display>,
    pub layout_key: String,
    pub rect: Rect,
    #[serde(default)]
    pub shapes: Vec<Annotation>,
    /// 记录时刻，Unix 毫秒。
    pub saved_at: i64,
}

#[derive(Clone, Debug)]
pub struct Store {
    inner: DirStore,
}

impl Store {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            inner: DirStore::new(dir, "截图历史"),
        }
    }

    pub fn default_location() -> Option<Self> {
        crate::paths::local_data_dir().map(|dir| Self::new(dir.join("capture").join("history")))
    }

    /// 写入已编码的 PNG 与状态，再按 `limit` 张与字节上限删去最旧的记录。返回 id。
    pub fn push(&self, png: &[u8], state: &State, limit: usize) -> Result<String, String> {
        let id = self.inner.write(state.saved_at, state, |path| {
            std::fs::write(path, png).map_err(|e| format!("无法保存截图历史图片：{e}"))
        })?;
        self.trim(limit);
        Ok(id)
    }

    /// 只保留最新的 `limit` 张（用户调小张数后，启动时即生效）。
    pub fn trim(&self, limit: usize) {
        self.inner.trim(limit.max(1), MAX_BYTES);
    }

    /// 全部记录，最旧的在前（与回看时 `,` 向前、`.` 向后的顺序一致）；损坏的记录跳过。
    pub fn list(&self) -> Vec<(String, State)> {
        let mut entries: Vec<_> = self
            .inner
            .ids()
            .into_iter()
            .filter_map(|id| self.inner.read_state(&id).ok().map(|state| (id, state)))
            .collect();
        entries.reverse();
        entries
    }

    pub fn load_png(&self, id: &str) -> Result<Vec<u8>, String> {
        std::fs::read(self.inner.image_path(id)?).map_err(|e| format!("读取截图历史失败：{e}"))
    }

    pub fn bytes(&self) -> u64 {
        self.inner.bytes()
    }

    pub fn clear(&self) -> Result<(), String> {
        self.inner.clear()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(saved_at: i64) -> State {
        State {
            origin: (-1920, 0),
            displays: vec![Display {
                x: -1920,
                y: 0,
                width: 1920,
                height: 1080,
                primary: false,
                scale: 1.0,
            }],
            layout_key: "k".into(),
            rect: Rect {
                x: 1,
                y: 2,
                width: 3,
                height: 4,
            },
            shapes: Vec::new(),
            saved_at,
        }
    }

    #[test]
    fn push_lists_oldest_first_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("history"));
        let first = store.push(b"one", &state(1), 20).unwrap();
        let second = store.push(b"two", &state(2), 20).unwrap();
        let list = store.list();
        assert_eq!(
            list.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
            [first.as_str(), second.as_str()]
        );
        assert_eq!(list[0].1.origin, (-1920, 0));
        assert_eq!(list[0].1.displays[0].width, 1920);
        assert_eq!(
            list[1].1.rect,
            Rect {
                x: 1,
                y: 2,
                width: 3,
                height: 4
            }
        );
        assert_eq!(store.load_png(&second).unwrap(), b"two");
        assert!(store.bytes() > 6);
        store.push(b"three", &state(3), 2).unwrap();
        assert_eq!(
            store
                .list()
                .iter()
                .map(|(_, s)| s.saved_at)
                .collect::<Vec<_>>(),
            [2, 3]
        );
        store.clear().unwrap();
        assert!(store.list().is_empty());
    }
}
