//! 美化录制的键盘与滚轮轨道：录制时只记录快捷键提示的文字与滚轮转动（不画进画面），保存为视频旁的
//! `.input` 文件；美化导出时按键提示画在成片角落、滚轮提示画在滚动处，都不会被镜头缩放裁掉。
//! 快捷键只在录屏设置开启“按键提示”时记录，普通文字输入本来就不会产生提示（见 `input`）。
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

/// 一次滚轮转动：媒体时间（毫秒）、录制画面内的位置（像素）与滚动量（正数向上）。
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WheelTurn {
    pub t_ms: u32,
    pub x: i32,
    pub y: i32,
    pub delta: i32,
}

/// 录制时记下的按键与滚轮，以及按键提示的默认位置。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InputTrack {
    pub version: u32,
    pub position: KeyPosition,
    #[serde(default)]
    pub keys: Vec<KeyPress>,
    #[serde(default)]
    pub wheels: Vec<WheelTurn>,
}

/// 视频旁的输入文件：`录屏.mp4` → `录屏.input`。
pub fn sidecar_path(video: &Path) -> PathBuf {
    video.with_extension("input")
}

/// 录制时收集的原始输入（源时刻，单位 100 ns；滚轮位置为虚拟桌面物理像素）。
#[derive(Default)]
pub struct Collected {
    pub keys: Vec<(i64, String)>,
    pub wheels: Vec<(i64, (i32, i32), i32)>,
}

impl InputTrack {
    /// `project` 把源时刻换成媒体时间（100 ns），暂停与倒计时期间返回 None 的输入丢弃；
    /// `offset` 为录制画面左上角的桌面坐标，滚轮位置换成画面内坐标，落在画面外的丢弃。
    pub fn build(
        raw: &Collected,
        position: KeyPosition,
        size: (u32, u32),
        offset: (i32, i32),
        project: impl Fn(i64) -> Option<i64>,
    ) -> Self {
        let media_ms = |source: i64| project(source).map(|media| u32::try_from(media.max(0) / 10_000).unwrap_or(u32::MAX));
        let keys = raw
            .keys
            .iter()
            .filter_map(|(source, label)| Some(KeyPress { t_ms: media_ms(*source)?, label: label.clone() }))
            .collect();
        let wheels = raw
            .wheels
            .iter()
            .filter_map(|&(source, (x, y), delta)| {
                let (x, y) = (i64::from(x) - i64::from(offset.0), i64::from(y) - i64::from(offset.1));
                let inside = (0..i64::from(size.0)).contains(&x) && (0..i64::from(size.1)).contains(&y);
                (inside && delta != 0).then_some(())?;
                Some(WheelTurn { t_ms: media_ms(source)?, x: x as i32, y: y as i32, delta })
            })
            .collect();
        Self { version: VERSION, position, keys, wheels }
    }

    pub fn write(&self, path: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        std::fs::write(path, bytes).map_err(|e| e.to_string())
    }

    pub fn read(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        let track: Self = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        if track.version != VERSION {
            return Err("输入轨道版本不受支持。".into());
        }
        Ok(track)
    }

    /// 按键提示的绘制样式：只开键盘，尺寸、停留时长与位置由调用方给出。
    pub fn key_style(size: u32, duration_ms: u32, position: KeyPosition) -> InputEffects {
        InputEffects {
            keyboard: true,
            clicks: false,
            movement: false,
            drag: false,
            wheel: false,
            size,
            duration_ms: duration_ms.max(1),
            position,
            ..InputEffects::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_drops_paused_presses_and_outside_wheels_and_round_trips() {
        let raw = Collected {
            keys: vec![(1_000_000, "CTRL+C".to_string()), (5_000_000, "PAUSED".to_string()), (9_000_000, "CTRL+V".to_string())],
            wheels: vec![(2_000_000, (110, 70), 120), (3_000_000, (5, 5), -120), (5_000_000, (120, 80), 120)],
        };
        // 源时刻 5 000 000 落在暂停里；画面左上角在桌面 (100, 50)，大小 200×100。
        let track = InputTrack::build(&raw, KeyPosition::BottomRight, (200, 100), (100, 50), |source| {
            (source != 5_000_000).then_some(source - 1_000_000)
        });
        assert_eq!(track.keys, vec![KeyPress { t_ms: 0, label: "CTRL+C".into() }, KeyPress { t_ms: 800, label: "CTRL+V".into() }]);
        assert_eq!(track.wheels, vec![WheelTurn { t_ms: 100, x: 10, y: 20, delta: 120 }], "画面外与暂停中的滚动丢弃");
        let dir = tempfile::tempdir().unwrap();
        let path = sidecar_path(&dir.path().join("录屏.mp4"));
        assert_eq!(path.file_name().unwrap(), "录屏.input");
        track.write(&path).unwrap();
        assert_eq!(InputTrack::read(&path).unwrap(), track);
        let style = InputTrack::key_style(24, 800, KeyPosition::TopLeft);
        assert!(style.keyboard && !style.clicks);
        assert_eq!((style.size, style.duration_ms, style.position), (24, 800, KeyPosition::TopLeft));
    }
}
