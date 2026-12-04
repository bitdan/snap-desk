//! 美化录制的按键轨道：录制时只记录快捷键提示的文字与时刻（不画进画面），保存为视频旁的
//! `.keys` 文件；美化导出时画在成片角落，不随镜头缩放被裁掉。只有录屏设置里开启“按键提示”时才记录，
//! 普通文字输入本来就不会产生提示（见 `input`）。
use super::config::{InputEffects, KeyPosition};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const VERSION: u32 = 1;

/// 一次按键提示：媒体时间（毫秒）与显示的文字（如 `CTRL+S`）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyPress {
    pub t_ms: u32,
    pub label: String,
}

/// 按键提示与录制时的样式（尺寸、停留时长、默认位置）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyTrack {
    pub version: u32,
    pub size: u32,
    pub duration_ms: u32,
    pub position: KeyPosition,
    pub keys: Vec<KeyPress>,
}

/// 视频旁的按键文件：`录屏.mp4` → `录屏.keys`。
pub fn sidecar_path(video: &Path) -> PathBuf {
    video.with_extension("keys")
}

impl KeyTrack {
    /// 由录制时收集的（源时刻，文字）生成；`project` 把源时刻换成媒体时间（100 ns），
    /// 暂停与倒计时期间返回 None 的按键丢弃。
    pub fn build(raw: &[(i64, String)], effects: &InputEffects, project: impl Fn(i64) -> Option<i64>) -> Self {
        let keys = raw
            .iter()
            .filter_map(|(source, label)| {
                let media = project(*source)?;
                Some(KeyPress { t_ms: u32::try_from(media.max(0) / 10_000).unwrap_or(u32::MAX), label: label.clone() })
            })
            .collect();
        Self { version: VERSION, size: effects.size, duration_ms: effects.duration_ms, position: effects.position, keys }
    }

    pub fn write(&self, path: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        std::fs::write(path, bytes).map_err(|e| e.to_string())
    }

    pub fn read(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        let track: Self = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        if track.version != VERSION {
            return Err("按键轨道版本不受支持。".into());
        }
        Ok(track)
    }

    /// 绘制样式：录制时的尺寸与停留时长，位置可由美化参数改写。
    pub fn effects(&self, position: Option<KeyPosition>) -> InputEffects {
        InputEffects {
            keyboard: true,
            clicks: false,
            movement: false,
            drag: false,
            wheel: false,
            size: self.size,
            duration_ms: self.duration_ms.max(1),
            position: position.unwrap_or(self.position),
            ..InputEffects::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_drop_paused_presses_and_round_trip() {
        let effects = InputEffects { size: 24, duration_ms: 800, position: KeyPosition::BottomRight, ..InputEffects::default() };
        let raw = vec![(1_000_000, "CTRL+C".to_string()), (5_000_000, "PAUSED".to_string()), (9_000_000, "CTRL+V".to_string())];
        // 源时刻 5 000 000 落在暂停里。
        let track = KeyTrack::build(&raw, &effects, |source| (source != 5_000_000).then_some(source - 1_000_000));
        assert_eq!(track.keys, vec![KeyPress { t_ms: 0, label: "CTRL+C".into() }, KeyPress { t_ms: 800, label: "CTRL+V".into() }]);
        let dir = tempfile::tempdir().unwrap();
        let path = sidecar_path(&dir.path().join("录屏.mp4"));
        assert_eq!(path.file_name().unwrap(), "录屏.keys");
        track.write(&path).unwrap();
        assert_eq!(KeyTrack::read(&path).unwrap(), track);
        let style = track.effects(Some(KeyPosition::TopLeft));
        assert!(style.keyboard && !style.clicks);
        assert_eq!((style.size, style.duration_ms, style.position), (24, 800, KeyPosition::TopLeft));
    }
}
