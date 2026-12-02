//! 标注偏好：自定义色板、5 个笔尖粗细与各类标注最近使用的颜色，截图、贴图与录屏标注共用。
//!
//! 存为数据目录下的 `annotation-prefs.json`。文件可能被旧版本或手工修改：读取时逐项校验，
//! 无效的颜色、粗细直接丢弃并回到默认值，不会让标注工具栏因为一份坏文件而无法使用。
use super::Kind;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// 默认色板：GPUI 没有原生取色控件，提供常用色。
pub const DEFAULT_COLORS: [&str; 9] = [
    "#ef4444", "#f97316", "#facc15", "#22c55e", "#3b82f6", "#a855f7", "#ec4899", "#000000", "#ffffff",
];
/// 色板颜色数上限：样式条一行放得下，又足够放一套品牌色。
pub const MAX_COLORS: usize = 16;
/// 默认的 5 个笔尖粗细（原图像素）。
pub const DEFAULT_TIPS: [f64; 5] = [2.0, 4.0, 8.0, 16.0, 32.0];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Prefs {
    pub version: u32,
    /// 色板颜色 `#rrggbb`，按显示顺序。
    pub colors: Vec<String>,
    /// 5 个笔尖粗细，单击使用、右键把当前粗细存进该笔尖。
    pub tips: [f64; 5],
    /// 各类标注最近使用的颜色，键为标注类型（与 `Annotation::kind` 序列化一致）。
    #[serde(default)]
    pub kind_colors: BTreeMap<String, String>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            version: 1,
            colors: DEFAULT_COLORS.iter().map(|c| (*c).to_owned()).collect(),
            tips: DEFAULT_TIPS,
            kind_colors: BTreeMap::new(),
        }
    }
}

/// 规范的颜色写法：`#` 加 6 位小写十六进制；也接受不带 `#` 或 3 位缩写的写法。
pub fn normalize_color(text: &str) -> Option<String> {
    let hex = text.trim().trim_start_matches('#');
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let full = match hex.len() {
        6 => hex.to_owned(),
        3 => hex.chars().flat_map(|c| [c, c]).collect(),
        _ => return None,
    };
    Some(format!("#{}", full.to_ascii_lowercase()))
}

/// 类型键：与 `Annotation::kind` 的序列化写法相同。
fn kind_key(kind: Kind) -> String {
    serde_json::to_value(kind).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()
}

impl Prefs {
    /// 去掉无效项、重复色与越界的粗细；色板为空时回到默认色板。
    fn sanitized(mut self) -> Self {
        let mut colors: Vec<String> = Vec::new();
        for color in self.colors.iter().filter_map(|c| normalize_color(c)) {
            if !colors.contains(&color) && colors.len() < MAX_COLORS {
                colors.push(color);
            }
        }
        self.colors = if colors.is_empty() { Prefs::default().colors } else { colors };
        for (tip, fallback) in self.tips.iter_mut().zip(DEFAULT_TIPS) {
            if !tip.is_finite() || !(1.0..=64.0).contains(tip) {
                *tip = fallback;
            }
        }
        self.kind_colors = self
            .kind_colors
            .into_iter()
            .filter_map(|(kind, color)| Some((kind, normalize_color(&color)?)))
            .collect();
        self.version = 1;
        self
    }

    pub fn kind_color(&self, kind: Kind) -> Option<&str> {
        self.kind_colors.get(&kind_key(kind)).map(String::as_str)
    }

    pub fn remember_color(&mut self, kind: Kind, color: &str) {
        if let Some(color) = normalize_color(color) {
            self.kind_colors.insert(kind_key(kind), color);
        }
    }

    /// 把颜色加到色板末尾；已在色板中或色板已满时返回 false。
    pub fn add_color(&mut self, color: &str) -> bool {
        let Some(color) = normalize_color(color) else {
            return false;
        };
        if self.colors.contains(&color) || self.colors.len() >= MAX_COLORS {
            return false;
        }
        self.colors.push(color);
        true
    }

    /// 从色板删除一色；至少保留一色。
    pub fn remove_color(&mut self, index: usize) -> bool {
        if index >= self.colors.len() || self.colors.len() <= 1 {
            return false;
        }
        self.colors.remove(index);
        true
    }

    /// 拖动排序：把 `from` 处的颜色移到 `to` 处。
    pub fn move_color(&mut self, from: usize, to: usize) -> bool {
        if from >= self.colors.len() || to >= self.colors.len() || from == to {
            return false;
        }
        let color = self.colors.remove(from);
        self.colors.insert(to, color);
        true
    }
}

/// 分享色板用的文本：逗号分隔的颜色，粘贴给别人后可原样导入。
pub fn format_palette(colors: &[String]) -> String {
    colors.join(", ")
}

/// 解析分享的色板：逗号、分号、冒号、空白或换行分隔，忽略无法识别的片段，去重后最多 [`MAX_COLORS`] 色。
/// 只认带 `#` 的颜色或 6 位十六进制：普通单词（如 bad、fee）恰好是 3 位十六进制，不能当成颜色。
pub fn parse_palette(text: &str) -> Result<Vec<String>, String> {
    let mut colors: Vec<String> = Vec::new();
    let tokens = text
        .split(|c: char| matches!(c, ',' | ';' | ':' | '，' | '；' | '：') || c.is_whitespace())
        .filter(|token| token.starts_with('#') || token.len() == 6);
    for color in tokens.filter_map(normalize_color) {
        if !colors.contains(&color) && colors.len() < MAX_COLORS {
            colors.push(color);
        }
    }
    if colors.is_empty() {
        return Err("剪贴板中没有可识别的颜色（如 #ef4444）。".into());
    }
    Ok(colors)
}

pub fn default_path() -> Option<PathBuf> {
    Some(crate::paths::data_dir()?.join("annotation-prefs.json"))
}

/// 文件缺失或损坏时返回默认偏好。
pub fn load(path: &Path) -> Prefs {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Prefs>(&bytes).ok())
        .map(Prefs::sanitized)
        .unwrap_or_default()
}

/// 写入失败只影响下次启动，调用方记录日志即可。
pub fn save(path: &Path, prefs: &Prefs) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let bytes = serde_json::to_vec_pretty(&prefs.clone().sanitized()).map_err(|e| e.to_string())?;
    std::fs::write(path, bytes).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_round_trips_through_text_and_keeps_order() {
        let mut prefs = Prefs::default();
        assert!(prefs.add_color("#ABC"));
        assert!(!prefs.add_color("#aabbcc"), "重复色不再加入");
        assert!(prefs.move_color(prefs.colors.len() - 1, 0));
        assert_eq!(prefs.colors[0], "#aabbcc");
        let text = format_palette(&prefs.colors);
        assert_eq!(parse_palette(&text).unwrap(), prefs.colors);
        assert_eq!(parse_palette("色板：#112233; 445566\nbad fee not-a-color").unwrap(), vec!["#112233", "#445566"]);
        assert!(parse_palette("nothing here").is_err());
        while prefs.colors.len() > 1 {
            assert!(prefs.remove_color(0));
        }
        assert!(!prefs.remove_color(0), "至少保留一色");
    }

    #[test]
    fn load_sanitizes_and_save_writes_kind_colors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("prefs.json");
        assert_eq!(load(&path), Prefs::default());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            br##"{"version":1,"colors":["#FFF","nope","#ffffff"],"tips":[0,4,8,999,32],"kindColors":{"pen":"#123456","arrow":"oops"}}"##,
        )
        .unwrap();
        let prefs = load(&path);
        assert_eq!(prefs.colors, vec!["#ffffff"]);
        assert_eq!(prefs.tips, [2.0, 4.0, 8.0, 16.0, 32.0]);
        assert_eq!(prefs.kind_color(Kind::Pen), Some("#123456"));
        assert_eq!(prefs.kind_color(Kind::Arrow), None);
        let mut next = prefs.clone();
        next.remember_color(Kind::Highlighter, "#FACC15");
        save(&path, &next).unwrap();
        assert_eq!(load(&path).kind_color(Kind::Highlighter), Some("#facc15"));
        std::fs::write(&path, b"not json").unwrap();
        assert_eq!(load(&path), Prefs::default());
    }
}
