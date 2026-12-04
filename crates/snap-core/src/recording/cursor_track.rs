//! 美化录制的光标轨道：录制时画面不带光标，另把光标位置、按键与形状写进与视频同名的 `.cursor` 文件，
//! 由渲染导出阶段重画光标、推导自动缩放。
//!
//! 文件格式（小端）：
//! ```text
//! "SDCT" | u32 头部长度 | 头部 JSON | 记录 × N
//! 记录（10 字节）：t_ms u32 | x i16 | y i16 | buttons u8 | shape u8
//! ```
//! - 时间为媒体时间（毫秒，已扣除暂停），与视频 PTS 同源；坐标为录制区域局部物理像素，可越界。
//! - 头部记录区域尺寸、去重后的光标图像（PNG，Base64）与热点，以及暂停断点（渲染阶段不跨断点插值）。
//! - 采样在录制线程外进行，这里只做纯数据处理：投影到媒体时间、去重、读写与校验。
use base64::{engine::general_purpose::STANDARD, Engine};
use image::ImageEncoder;
use serde::{Deserialize, Serialize};
use std::{io::Write, path::Path};

const MAGIC: &[u8; 4] = b"SDCT";
pub const VERSION: u32 = 1;
const RECORD_BYTES: usize = 10;
/// 头部 JSON 上限：光标图像最多 255 张，单张一般不超过几十 KB。
const MAX_HEADER: usize = 32 * 1024 * 1024;
/// 位置与按键都没变时，最多隔这么久补一条记录，保证插值区间有界。
pub const HEARTBEAT_MS: u32 = 100;

pub const BUTTON_LEFT: u8 = 1;
pub const BUTTON_RIGHT: u8 = 2;
pub const BUTTON_MIDDLE: u8 = 4;
/// 光标处于隐藏状态（全屏视频、游戏、输入时自动隐藏等）。
pub const HIDDEN: u8 = 0x80;

/// 采样线程得到的原始数据：源时间与录制时钟相同（QPC，100 ns），坐标为虚拟桌面物理像素。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RawSample {
    pub source_time: i64,
    pub x: i32,
    pub y: i32,
    /// `BUTTON_*` 按位组合，最高位为 [`HIDDEN`]。
    pub buttons: u8,
    /// 指向 [`CursorShape`] 列表的下标；形状未知时为 0。
    pub shape: u8,
}

/// 一张光标图像：RGBA 非预乘，热点相对左上角。
#[derive(Clone, Debug, PartialEq)]
pub struct CursorShape {
    pub width: u32,
    pub height: u32,
    pub hotspot: (u32, u32),
    pub rgba: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    pub t_ms: u32,
    pub x: i16,
    pub y: i16,
    pub buttons: u8,
    pub shape: u8,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    /// 录制区域（即视频画面）的物理像素尺寸。
    pub width: u32,
    pub height: u32,
    pub shapes: Vec<CursorShape>,
    /// 暂停恢复后的第一条记录下标；渲染阶段不在它与前一条之间插值。
    pub breaks: Vec<u32>,
    pub records: Vec<Record>,
    /// 同一段录像的快捷键提示与滚轮（`.input` 文件，见 `input_track`）；不写进 `.cursor` 文件，
    /// 由美化读取轨道时一并载入，没有时为 None。
    pub input: Option<super::input_track::InputTrack>,
}

#[derive(Serialize, Deserialize)]
struct Header {
    version: u32,
    width: u32,
    height: u32,
    shapes: Vec<ShapeHeader>,
    breaks: Vec<u32>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShapeHeader {
    hotspot_x: u32,
    hotspot_y: u32,
    png: String,
}

impl Track {
    /// 把原始采样投影到媒体时间并去重。
    ///
    /// `project` 把源时间换算为媒体时间（100 ns），暂停区间返回 None；`offset` 为录制区域左上角
    /// 在虚拟桌面中的物理像素位置。投影失败的样本丢弃，之后第一条成功的样本记为断点。
    pub fn build(
        samples: &[RawSample],
        shapes: Vec<CursorShape>,
        size: (u32, u32),
        offset: (i32, i32),
        project: impl Fn(i64) -> Option<i64>,
    ) -> Self {
        let mut track = Track {
            width: size.0,
            height: size.1,
            shapes,
            breaks: Vec::new(),
            records: Vec::new(),
            input: None,
        };
        let mut gap = false;
        let shape_count = track.shapes.len();
        for sample in samples {
            let Some(media) = project(sample.source_time) else {
                gap = !track.records.is_empty();
                continue;
            };
            let t_ms = u32::try_from((media.max(0)) / 10_000).unwrap_or(u32::MAX);
            let clamp = |v: i64| v.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
            let record = Record {
                t_ms,
                x: clamp(i64::from(sample.x) - i64::from(offset.0)),
                y: clamp(i64::from(sample.y) - i64::from(offset.1)),
                buttons: sample.buttons,
                shape: if usize::from(sample.shape) < shape_count { sample.shape } else { 0 },
            };
            if gap {
                track.breaks.push(track.records.len() as u32);
                gap = false;
                track.records.push(record);
                continue;
            }
            match track.records.last() {
                // 时间不能倒退：同一毫秒内的后续样本覆盖前一条，保留最新状态。
                Some(last) if record.t_ms <= last.t_ms => {
                    let last = track.records.last_mut().expect("非空");
                    *last = Record { t_ms: last.t_ms, ..record };
                }
                Some(last)
                    if (last.x, last.y, last.buttons, last.shape)
                        == (record.x, record.y, record.buttons, record.shape)
                        && record.t_ms - last.t_ms < HEARTBEAT_MS => {}
                _ => track.records.push(record),
            }
        }
        track
    }

    /// 位置是否在录制画面内（画面外的按下多半是点控制条、其他屏幕，不算画面里的操作）。
    pub fn contains(&self, x: i16, y: i16) -> bool {
        x >= 0 && y >= 0 && (x as u32) < self.width && (y as u32) < self.height
    }

    pub fn write(&self, path: &Path) -> Result<(), String> {
        let bytes = self.encode()?;
        let parent = path.parent().ok_or("光标轨道路径无效。")?;
        let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
        file.write_all(&bytes).map_err(|e| e.to_string())?;
        file.as_file().sync_all().map_err(|e| e.to_string())?;
        file.persist(path).map_err(|e| e.error.to_string())?;
        Ok(())
    }

    pub fn read(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|_| "无法读取光标轨道文件。".to_string())?;
        Self::decode(&bytes)
    }

    pub fn encode(&self) -> Result<Vec<u8>, String> {
        let shapes = self
            .shapes
            .iter()
            .map(|shape| {
                let mut png = Vec::new();
                image::codecs::png::PngEncoder::new(&mut png)
                    .write_image(&shape.rgba, shape.width, shape.height, image::ExtendedColorType::Rgba8)
                    .map_err(|_| "光标图像编码失败。".to_string())?;
                Ok(ShapeHeader {
                    hotspot_x: shape.hotspot.0,
                    hotspot_y: shape.hotspot.1,
                    png: STANDARD.encode(png),
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let header = serde_json::to_vec(&Header {
            version: VERSION,
            width: self.width,
            height: self.height,
            shapes,
            breaks: self.breaks.clone(),
        })
        .map_err(|e| e.to_string())?;
        let mut out = Vec::with_capacity(8 + header.len() + self.records.len() * RECORD_BYTES);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&(header.len() as u32).to_le_bytes());
        out.extend_from_slice(&header);
        for r in &self.records {
            out.extend_from_slice(&r.t_ms.to_le_bytes());
            out.extend_from_slice(&r.x.to_le_bytes());
            out.extend_from_slice(&r.y.to_le_bytes());
            out.push(r.buttons);
            out.push(r.shape);
        }
        Ok(out)
    }

    /// 校验魔数、版本、长度、时间单调、形状下标与断点范围；任何一项不符都拒绝整份文件。
    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        const INVALID: &str = "光标轨道文件已损坏。";
        if bytes.len() < 8 || &bytes[..4] != MAGIC {
            return Err(INVALID.into());
        }
        let header_len = u32::from_le_bytes(bytes[4..8].try_into().expect("4 字节")) as usize;
        if header_len > MAX_HEADER || bytes.len() < 8 + header_len {
            return Err(INVALID.into());
        }
        let header: Header = serde_json::from_slice(&bytes[8..8 + header_len]).map_err(|_| INVALID)?;
        if header.version != VERSION {
            return Err("光标轨道版本不受支持。".into());
        }
        if header.shapes.len() > 255 || header.width == 0 || header.height == 0 {
            return Err(INVALID.into());
        }
        let shapes = header
            .shapes
            .iter()
            .map(|s| {
                let png = STANDARD.decode(&s.png).map_err(|_| INVALID)?;
                let image = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
                    .map_err(|_| INVALID)?
                    .to_rgba8();
                let (width, height) = image.dimensions();
                if width == 0 || height == 0 || width > 256 || height > 256 || s.hotspot_x >= width || s.hotspot_y >= height {
                    return Err(INVALID.to_string());
                }
                Ok(CursorShape { width, height, hotspot: (s.hotspot_x, s.hotspot_y), rgba: image.into_raw() })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let body = &bytes[8 + header_len..];
        if body.len() % RECORD_BYTES != 0 {
            return Err(INVALID.into());
        }
        let mut records = Vec::with_capacity(body.len() / RECORD_BYTES);
        for chunk in body.chunks_exact(RECORD_BYTES) {
            let record = Record {
                t_ms: u32::from_le_bytes(chunk[0..4].try_into().expect("4 字节")),
                x: i16::from_le_bytes(chunk[4..6].try_into().expect("2 字节")),
                y: i16::from_le_bytes(chunk[6..8].try_into().expect("2 字节")),
                buttons: chunk[8],
                shape: chunk[9],
            };
            if records.last().is_some_and(|last: &Record| record.t_ms <= last.t_ms)
                || (!shapes.is_empty() && usize::from(record.shape) >= shapes.len())
            {
                return Err(INVALID.into());
            }
            records.push(record);
        }
        let ordered = header.breaks.windows(2).all(|w| w[0] < w[1]);
        if !ordered || header.breaks.iter().any(|&b| b == 0 || b as usize >= records.len()) {
            return Err(INVALID.into());
        }
        Ok(Track {
            width: header.width,
            height: header.height,
            shapes,
            breaks: header.breaks,
            records,
            input: None,
        })
    }
}

/// 内置箭头光标（黑底白边，热点在尖端），取不到系统光标图像时使用。
///
/// 按 `scale` 放大（物理像素 / 逻辑像素），4×4 超采样抗锯齿。
pub fn default_arrow(scale: f64) -> CursorShape {
    // 经典箭头轮廓（逻辑像素，热点 (0,0)）。
    const OUTLINE: [(f64, f64); 7] = [(0.0, 0.0), (0.0, 16.0), (4.0, 12.5), (7.0, 19.0), (9.5, 18.0), (6.5, 11.5), (11.5, 11.5)];
    let scale = scale.clamp(1.0, 4.0);
    let size = (22.0 * scale).ceil() as u32;
    let inside = |x: f64, y: f64, grow: f64| {
        // 外扩轮廓用于白边：把点向轮廓中心收缩等效于轮廓外扩。
        let (cx, cy) = (4.5, 11.0);
        let (x, y) = (cx + (x - cx) / grow, cy + (y - cy) / grow);
        let mut hit = false;
        for i in 0..OUTLINE.len() {
            let (a, b) = (OUTLINE[i], OUTLINE[(i + 1) % OUTLINE.len()]);
            if (a.1 > y) != (b.1 > y) && x < a.0 + (y - a.1) * (b.0 - a.0) / (b.1 - a.1) {
                hit = !hit;
            }
        }
        hit
    };
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    for py in 0..size {
        for px in 0..size {
            let (mut fill, mut edge) = (0u32, 0u32);
            for sy in 0..4 {
                for sx in 0..4 {
                    let x = (f64::from(px) + (f64::from(sx) + 0.5) / 4.0) / scale - 0.6;
                    let y = (f64::from(py) + (f64::from(sy) + 0.5) / 4.0) / scale - 0.6;
                    if inside(x, y, 1.0) {
                        fill += 1;
                    } else if inside(x, y, 1.18) {
                        edge += 1;
                    }
                }
            }
            let alpha = (fill + edge) * 255 / 16;
            let white = if fill + edge == 0 { 0 } else { edge * 255 / (fill + edge) };
            let index = ((py * size + px) * 4) as usize;
            rgba[index..index + 4].copy_from_slice(&[white as u8, white as u8, white as u8, alpha as u8]);
        }
    }
    CursorShape { width: size, height: size, hotspot: (1, 1), rgba }
}

/// 视频旁的光标轨道路径：`录屏.mp4` → `录屏.cursor`。
pub fn sidecar_path(video: &Path) -> std::path::PathBuf {
    video.with_extension("cursor")
}

/// 由黑底、白底两次绘制推出带透明度的光标图像（兼容单色、反色与彩色光标）。
///
/// 两块缓冲均为 BGRA、同尺寸。像素在黑底为 `a·c`、白底为 `a·c + (1-a)·255`，
/// 因此 `a = 255 - (白 - 黑)`，颜色 `c = 黑 / a`。反色光标在白底变黑，按不透明黑色处理。
pub fn alpha_from_backgrounds(black: &[u8], white: &[u8]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(black.len());
    for (b, w) in black.chunks_exact(4).zip(white.chunks_exact(4)) {
        let diff = |i: usize| i32::from(w[i]) - i32::from(b[i]);
        let spread = (diff(0) + diff(1) + diff(2)) / 3;
        let alpha = (255 - spread).clamp(0, 255);
        let channel = |i: usize| {
            if alpha == 0 {
                0
            } else {
                ((i32::from(b[i]) * 255 + alpha / 2) / alpha).clamp(0, 255) as u8
            }
        };
        // BGRA → RGBA。
        rgba.extend_from_slice(&[channel(2), channel(1), channel(0), alpha as u8]);
    }
    rgba
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(t_ms: i64, x: i32, y: i32, buttons: u8) -> RawSample {
        RawSample { source_time: 1_000_000 + t_ms * 10_000, x, y, buttons, shape: 0 }
    }

    fn arrow() -> CursorShape {
        let mut rgba = vec![0u8; 4 * 4 * 4];
        rgba[3] = 255;
        rgba[4 * 5 + 3] = 128;
        CursorShape { width: 4, height: 4, hotspot: (0, 0), rgba }
    }

    /// 源时间 1_000_000 起录制，不暂停。
    fn identity(source: i64) -> Option<i64> {
        (source >= 1_000_000).then_some(source - 1_000_000)
    }

    #[test]
    fn projects_to_region_and_dedupes_with_heartbeat() {
        let samples = [
            raw(0, 110, 220, 0),
            raw(8, 110, 220, 0),   // 与上一条相同，未到心跳间隔：丢弃
            raw(16, 115, 220, 0),  // 移动
            raw(150, 115, 220, 0), // 静止超过心跳间隔：保留
            raw(158, 115, 220, BUTTON_LEFT),
        ];
        let track = Track::build(&samples, vec![arrow()], (800, 600), (100, 200), identity);
        let points: Vec<_> = track.records.iter().map(|r| (r.t_ms, r.x, r.y, r.buttons)).collect();
        assert_eq!(points, [(0, 10, 20, 0), (16, 15, 20, 0), (150, 15, 20, 0), (158, 15, 20, BUTTON_LEFT)]);
        assert!(track.breaks.is_empty());
    }

    #[test]
    fn pause_drops_samples_and_marks_break() {
        // 0–100 ms 录制，100–500 ms 暂停，之后媒体时间从 100 ms 继续。
        let project = |source: i64| {
            let ms = (source - 1_000_000) / 10_000;
            match ms {
                0..=99 => Some(ms * 10_000),
                100..=499 => None,
                _ => Some((ms - 400) * 10_000),
            }
        };
        let samples = [raw(0, 0, 0, 0), raw(50, 5, 5, 0), raw(200, 9, 9, 0), raw(520, 30, 30, 0), raw(540, 31, 30, 0)];
        let track = Track::build(&samples, Vec::new(), (100, 100), (0, 0), project);
        let times: Vec<_> = track.records.iter().map(|r| r.t_ms).collect();
        assert_eq!(times, [0, 50, 120, 140]);
        assert_eq!(track.breaks, [2]);
    }

    #[test]
    fn same_millisecond_keeps_latest_state_and_clamps_coordinates() {
        let samples = [raw(10, 0, 0, 0), raw(10, 1, 1, BUTTON_RIGHT), raw(20, 100_000, -100_000, 0)];
        let track = Track::build(&samples, Vec::new(), (100, 100), (0, 0), identity);
        assert_eq!(track.records[0], Record { t_ms: 10, x: 1, y: 1, buttons: BUTTON_RIGHT, shape: 0 });
        assert_eq!((track.records[1].x, track.records[1].y), (i16::MAX, i16::MIN));
    }

    #[test]
    fn round_trips_and_rejects_corruption() {
        let samples = [raw(0, 1, 2, 0), raw(30, 3, 4, BUTTON_LEFT | HIDDEN)];
        let track = Track::build(&samples, vec![arrow()], (640, 480), (0, 0), identity);
        let bytes = track.encode().unwrap();
        assert_eq!(Track::decode(&bytes).unwrap(), track);
        assert!(Track::decode(&bytes[..bytes.len() - 1]).is_err(), "截断的记录");
        let mut wrong = bytes.clone();
        wrong[0] = b'X';
        assert!(Track::decode(&wrong).is_err(), "魔数错误");
        // 时间倒退：把第二条记录的时间改成 0。
        let mut reversed = bytes.clone();
        let second = bytes.len() - RECORD_BYTES;
        reversed[second..second + 4].copy_from_slice(&0u32.to_le_bytes());
        assert!(Track::decode(&reversed).is_err(), "时间倒退");
    }

    #[test]
    fn writes_sidecar_next_to_video() {
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("录屏 1.mp4");
        let path = sidecar_path(&video);
        assert_eq!(path.file_name().unwrap(), "录屏 1.cursor");
        let track = Track::build(&[raw(0, 1, 1, 0)], vec![arrow()], (10, 10), (0, 0), identity);
        track.write(&path).unwrap();
        assert_eq!(Track::read(&path).unwrap(), track);
    }

    #[test]
    fn default_arrow_has_a_black_body_and_white_edge() {
        let arrow = default_arrow(2.0);
        assert_eq!((arrow.width, arrow.height), (44, 44));
        let at = |x: u32, y: u32| &arrow.rgba[((y * arrow.width + x) * 4) as usize..][..4];
        assert_eq!(at(5, 14)[3], 255, "箭头内部不透明");
        assert!(at(5, 14)[0] < 40, "箭头主体为黑色");
        assert_eq!(at(40, 2)[3], 0, "右上角透明");
        let edge = (0..arrow.width).map(|x| at(x, 14)).find(|p| p[3] > 0).unwrap();
        assert!(edge[0] > 200, "左缘是白边：{edge:?}");
    }

    #[test]
    fn alpha_recovers_opaque_translucent_and_transparent_pixels() {
        // BGRA：不透明红、50% 白、全透明。
        let black = [0, 0, 255, 255, 128, 128, 128, 255, 0, 0, 0, 255];
        let white = [0, 0, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255];
        let rgba = alpha_from_backgrounds(&black, &white);
        assert_eq!(&rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(rgba[7], 128);
        assert!(rgba[4] >= 254, "半透明白色还原为白");
        assert_eq!(rgba[11], 0);
    }
}
