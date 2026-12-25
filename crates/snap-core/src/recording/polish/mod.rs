//! 美化导出：读取美化录制的视频与光标轨道，重新合成为带自动缩放、重画光标和外框背景的新视频。
//!
//! 流程：解码一帧 → 光标轨道插值与平滑 → 镜头推进到该帧时间 → 合成（背景、阴影、圆角画面）→
//! 画光标与点击波纹 → 交给录制同款编码器。音频解码为 PCM 后按样本数连续重新封装。
//! 原片不改动；结果先写同目录临时文件，完成后才改名为 `原名-polished.mp4`，失败或取消时删除。
pub mod camera;
pub mod compose;
pub mod cursor;
mod gpu;
pub mod playback;
pub mod scrub;
pub mod shots;
pub mod zoom;

use super::{
    audio::{sample_time, AudioPacket, CHANNELS},
    compositor,
    config::{EncodingPreference, KeyPosition, OutputFormat, RecorderConfig, RecordingQuality},
    cursor_track::{sidecar_path, CursorShape, Track},
    input_track::{self, InputTrack},
    decoder::{DecodeOptions, Decoder, Nv12Frame, Packet, SharedFrame, SharedHandles},
    encoder,
    frame::BgraImage,
    sidecar,
    stats,
    surface::{Surface, SurfacePool},
};
use crate::capture::Rect;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::Instant,
};

/// 导出用的 GPU 设备空闲五分钟后释放；正在导出时只重新计时。返回是否仍持有设备（为 false 时可停止定时检查）。
pub fn release_idle_gpu() -> bool {
    gpu::release_idle(gpu::IDLE)
}

/// 输出画面比例；非原始比例时录制画面居中，两侧或上下露出背景。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Aspect {
    #[default]
    Source,
    Wide,
    Square,
    Portrait,
    Classic,
}

impl Aspect {
    /// 宽 : 高；原始比例为 None。
    pub fn ratio(self) -> Option<(u32, u32)> {
        match self {
            Aspect::Source => None,
            Aspect::Wide => Some((16, 9)),
            Aspect::Square => Some((1, 1)),
            Aspect::Portrait => Some((9, 16)),
            Aspect::Classic => Some((4, 3)),
        }
    }
}

/// 点击时刻的强调方式：推近镜头，或镜头不动、只把光标附近照亮、其余压暗（保留整体画面，
/// 适合讲解按钮等小目标；竖屏 / 手机观看时推近更清楚）。两种方式共用同一组缩放片段。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Emphasis {
    #[default]
    Zoom,
    Spotlight,
}

/// 导出格式：MP4（含声音）或 GIF（无声，降帧并限制宽度）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Format {
    #[default]
    Mp4,
    Gif,
}

/// 裁剪后至少保留这么长（毫秒）。
pub const MIN_TRIMMED_MS: f64 = 500.0;

/// GIF 最大宽度：再大文件体积与编码时间都不划算。
pub const GIF_MAX_WIDTH: u32 = 960;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Background {
    /// [`compose::GRADIENTS`] 的下标。
    Gradient(usize),
    /// RGB。
    Solid([u8; 3]),
}

/// 点击光圈等键鼠特效的默认颜色：左键、右键、双击。
pub const DEFAULT_CLICK_COLORS: [[u8; 3]; 3] = [[0x40, 0xa0, 0xff], [0xff, 0x70, 0x50], [0xbe, 0x64, 0xff]];

/// 美化参数；由美化窗口调整，保存在这段录像的编辑数据里（见 [`Params::load`]）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Params {
    pub zoom: bool,
    /// 自动缩放倍率上限（全屏等效：录制区域短边小于 1080 时按比例减弱）。
    pub zoom_scale: f64,
    /// 镜头推拉与平移的速度倍率（0.3–2，1 为默认）。
    pub zoom_speed: f64,
    /// 片段期间推近镜头还是聚光。
    pub emphasis: Emphasis,
    /// 放大时镜头跟随光标。
    pub follow: bool,
    pub background: Background,
    /// 留白占画布短边的比例（0–0.25）。
    pub padding: f64,
    /// 圆角占画布短边的比例（0–0.1）。
    pub radius: f64,
    pub shadow: bool,
    /// 画出光标（关闭后成品里没有光标，点击光圈等效果照常）。
    pub cursor: bool,
    /// 光标相对原始大小的倍率。
    pub cursor_scale: f64,
    pub smooth: bool,
    pub bounce: bool,
    pub sway: bool,
    /// 点击光圈：按左键、右键、双击分色（[`Params::click_colors`]）。
    pub ripple: bool,
    /// 点击光圈与移动尾迹、拖动轨迹、滚轮提示的颜色：左键 / 移动 / 滚轮、右键 / 拖动、双击（RGB）。
    pub click_colors: [[u8; 3]; 3],
    /// 鼠标移动尾迹。
    pub trail: bool,
    /// 按住左键拖动的轨迹。
    pub drag_path: bool,
    /// 滚轮方向提示（录像带输入文件时）。
    pub wheel_hint: bool,
    /// 键鼠特效的尺寸（录制画面像素，随镜头缩放）与停留时长（毫秒）。
    pub effect_size: u32,
    pub effect_duration_ms: u32,
    /// 镜头推拉平移时加运动模糊。
    pub motion_blur: bool,
    /// 画出录制时记下的快捷键提示（录像带按键文件时）。
    pub keys: bool,
    /// 按键提示的位置；None 沿用录制时的设置。
    pub key_position: Option<KeyPosition>,
    pub aspect: Aspect,
    pub format: Format,
    /// GIF 帧率（10 / 15 / 20）。
    pub gif_fps: u32,
    /// 剪掉开头：从这一刻（毫秒）开始输出。
    pub trim_start_ms: f64,
    /// 剪掉结尾：到这一刻（毫秒）为止；None 表示到结束。
    pub trim_end_ms: Option<f64>,
    /// 手动编辑过的缩放片段；None 表示按点击自动生成。
    pub regions: Option<Vec<zoom::Region>>,
    /// 导出成功后把原片移到回收站，这段录像的编辑数据一并删除。
    pub delete_original: bool,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            zoom: true,
            // 用户反馈 1.8× 仍嫌放得太大。按全屏等效理解（小区域录制会再减弱，见 zoom::effective_scale），
            // 取 Recordly 自动片段常见的 1.5×。
            zoom_scale: 1.5,
            zoom_speed: 1.0,
            emphasis: Emphasis::Zoom,
            follow: true,
            background: Background::Gradient(0),
            padding: 0.06,
            radius: 0.015,
            shadow: true,
            cursor: true,
            cursor_scale: 1.5,
            smooth: true,
            bounce: true,
            sway: true,
            ripple: true,
            click_colors: DEFAULT_CLICK_COLORS,
            trail: false,
            drag_path: false,
            wheel_hint: false,
            effect_size: 24,
            effect_duration_ms: 400,
            motion_blur: true,
            keys: true,
            key_position: None,
            aspect: Aspect::Source,
            format: Format::Mp4,
            gif_fps: 15,
            trim_start_ms: 0.0,
            trim_end_ms: None,
            regions: None,
            delete_original: false,
        }
    }
}

impl Params {
    /// 读取这段录像参数用的路径（见 [`sidecar`]）。
    pub fn path(video: &Path) -> PathBuf {
        sidecar::read_path(video, sidecar::Kind::Params)
    }

    /// 读取保存的参数；不存在或损坏时用默认值。数值逐项夹到合法范围。
    pub fn load(video: &Path) -> Self {
        std::fs::read(Self::path(video))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Params>(&bytes).ok())
            .map(Params::sanitized)
            .unwrap_or_default()
    }

    pub fn save(&self, video: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        let path = sidecar::write_path(video, sidecar::Kind::Params).map_err(|_| "无法保存美化参数。".to_string())?;
        std::fs::write(path, bytes).map_err(|_| "无法保存美化参数。".to_string())?;
        // 旧版写在视频旁的参数文件已迁到新位置。
        sidecar::remove_legacy(video, sidecar::Kind::Params);
        Ok(())
    }

    /// 作为新录像默认值的部分：去掉只属于这段录像的裁剪与手动缩放片段。
    pub fn as_template(&self) -> Self {
        Self { trim_start_ms: 0.0, trim_end_ms: None, regions: None, ..self.clone() }
    }

    /// 读取“设为默认”保存的参数（`path` 为设置目录下的文件）；不存在或损坏时为 None。
    pub fn load_template(path: &Path) -> Option<Self> {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Params>(&bytes).ok())
            .map(|params| params.sanitized().as_template())
    }

    /// 保存为新录像的默认参数（只存 [`Params::as_template`] 的部分）。
    pub fn save_template(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let bytes = serde_json::to_vec_pretty(&self.as_template()).map_err(|e| e.to_string())?;
        std::fs::write(path, bytes).map_err(|_| "无法保存默认编辑参数。".to_string())
    }

    fn sanitized(self) -> Self {
        let finite = |v: f64, lo: f64, hi: f64, fallback: f64| if v.is_finite() { v.clamp(lo, hi) } else { fallback };
        let defaults = Self::default();
        Self {
            zoom_scale: finite(self.zoom_scale, 1.0, 4.0, defaults.zoom_scale),
            zoom_speed: finite(self.zoom_speed, 0.3, 2.0, defaults.zoom_speed),
            padding: finite(self.padding, 0.0, 0.25, defaults.padding),
            radius: finite(self.radius, 0.0, 0.1, defaults.radius),
            cursor_scale: finite(self.cursor_scale, 0.5, 4.0, defaults.cursor_scale),
            gif_fps: self.gif_fps.clamp(5, 30),
            effect_size: self.effect_size.clamp(8, 96),
            effect_duration_ms: self.effect_duration_ms.clamp(100, 5000),
            trim_start_ms: finite(self.trim_start_ms, 0.0, f64::MAX, 0.0),
            trim_end_ms: self.trim_end_ms.filter(|v| v.is_finite() && *v > 0.0),
            ..self
        }
    }

    /// 实际保留的时段（毫秒）：结尾不早于开头 + [`MIN_TRIMMED_MS`]，否则忽略结尾裁剪。
    pub fn trim(&self, duration_ms: f64) -> (f64, f64) {
        let start = self.trim_start_ms.clamp(0.0, (duration_ms - MIN_TRIMMED_MS).max(0.0));
        let end = self.trim_end_ms.filter(|end| *end >= start + MIN_TRIMMED_MS).map_or(duration_ms, |end| end.min(duration_ms));
        (start, end.max(start))
    }

    /// 输出画布尺寸（偶数）：按比例扩展录制画面的一边，GIF 再等比缩到不超过 [`GIF_MAX_WIDTH`]。
    pub fn canvas(&self, source: (u32, u32)) -> (u32, u32) {
        let (sw, sh) = (f64::from(source.0.max(2)), f64::from(source.1.max(2)));
        let (mut w, mut h) = match self.aspect.ratio() {
            None => (sw, sh),
            Some((a, b)) => {
                let ratio = f64::from(a) / f64::from(b);
                if sw / sh > ratio { (sw, sw / ratio) } else { (sh * ratio, sh) }
            }
        };
        if self.format == Format::Gif && w > f64::from(GIF_MAX_WIDTH) {
            h *= f64::from(GIF_MAX_WIDTH) / w;
            w = f64::from(GIF_MAX_WIDTH);
        }
        let even = |v: f64| ((v.round() as u32).max(2) + 1) & !1;
        (even(w), even(h))
    }

    /// 实际使用的缩放片段：关闭缩放时为空；手动编辑过就用编辑结果（整理后），否则按点击自动生成。
    pub fn zoom_regions(&self, track: &Track, duration_ms: f64) -> Vec<zoom::Region> {
        if !self.zoom {
            return Vec::new();
        }
        match &self.regions {
            Some(edited) => {
                let mut regions = edited.clone();
                zoom::normalize(&mut regions, (f64::from(track.width), f64::from(track.height)), duration_ms);
                regions
            }
            None => zoom::suggest(track, self.zoom_scale, self.follow),
        }
    }
}

/// 逐帧绘制美化画面：镜头、光标平滑与倾斜都是按时间推进的状态，必须按时间顺序调用。
/// 导出与预览共用，保证预览与成品一致。
pub struct Renderer<'a> {
    params: Params,
    track: &'a Track,
    regions: Vec<zoom::Region>,
    /// 与 `regions` 一一对应的分镜头；手动片段、关闭跟随时为空。
    shots: Vec<Vec<shots::Shot>>,
    composer: compose::Composer,
    sampler: cursor::Sampler<'a>,
    camera: camera::Camera,
    motion: cursor::Motion,
    source: (f64, f64),
    /// 上一帧的视野，用于运动模糊。
    last_view: Option<camera::View>,
    /// 聚光模式的淡入淡出程度与当前半径（录制画面像素）。
    spotlight: Fade,
    spotlight_radius: f64,
}

/// 按参数与宽度上限准备背景、阴影与画面位置。
fn composer_for(track: &Track, params: &Params, max_width: u32) -> compose::Composer {
    let size = (track.width, track.height);
    let (mut w, mut h) = params.canvas(size);
    if w > max_width.max(2) {
        h = ((u64::from(h) * u64::from(max_width) / u64::from(w)) as u32 + 1) & !1;
        w = (max_width + 1) & !1;
    }
    compose::Composer::fit((w, h.max(2)), size, params)
}

/// 聚光淡入淡出：临界阻尼弹簧，约 0.5 秒到位（乘缩放速度）。
struct Fade {
    level: f64,
    velocity: f64,
    t_ms: f64,
}

impl Fade {
    fn advance(&mut self, t_ms: f64, target: f64, speed: f64) -> f64 {
        let omega = 9.0 * speed.clamp(0.3, 2.0);
        let steps = (t_ms - self.t_ms).max(0.0).floor() as u64;
        for _ in 0..steps.min(600_000) {
            let a = omega * omega * (target - self.level) - 2.0 * omega * self.velocity;
            self.velocity += a * 0.001;
            self.level = (self.level + self.velocity * 0.001).clamp(0.0, 1.0);
        }
        self.t_ms += steps as f64;
        self.level
    }
}

/// 移动尾迹的取样间隔（毫秒）。
const TRAIL_STEP_MS: f64 = 8.0;

/// 运动模糊：视野边缘在一帧内移动超过这么多输出像素才模糊；每 2 像素一个采样，最多 8 个。
const BLUR_THRESHOLD: f64 = 2.0;
const BLUR_SAMPLES: usize = 8;

/// 快门打开半帧：在上一帧与本帧视野的中点到本帧之间均匀取样。
fn shutter_views(previous: camera::View, current: camera::View, size: (f64, f64), inner_width: f64) -> Vec<camera::View> {
    let (a, b) = (previous.rect(size), current.rect(size));
    let k = inner_width / b.2;
    let moved = [(a.0 - b.0), (a.1 - b.1), (a.0 + a.2 - b.0 - b.2), (a.1 + a.3 - b.1 - b.3)]
        .iter()
        .fold(0.0f64, |m, d| m.max(d.abs()))
        * k
        / 2.0;
    if moved < BLUR_THRESHOLD {
        return vec![current];
    }
    let n = ((moved / BLUR_THRESHOLD).ceil() as usize).clamp(2, BLUR_SAMPLES);
    (0..n)
        .map(|i| {
            let u = 0.5 + 0.5 * i as f64 / (n - 1) as f64;
            let lerp = |x: f64, y: f64| x + (y - x) * u;
            camera::View {
                center: (lerp(previous.center.0, current.center.0), lerp(previous.center.1, current.center.1)),
                scale: lerp(previous.scale, current.scale),
            }
        })
        .collect()
}

/// 推进到某一时刻后的镜头与光标状态。
struct Moment {
    state: Option<cursor::Sample>,
    smoothed: (f64, f64),
    tilt: f64,
    view: camera::View,
    /// 聚光：（圆心，半径，强度），录制画面像素；推近模式为 None。
    spotlight: Option<((f64, f64), f64, f64)>,
}

impl<'a> Renderer<'a> {
    pub fn new(track: &'a Track, params: &Params) -> Self {
        Self::with_max_width(track, params, u32::MAX)
    }

    /// 输出宽度超过 `max_width` 时等比缩小（实时播放用较小的画面保持流畅）。
    pub fn with_max_width(track: &'a Track, params: &Params, max_width: u32) -> Self {
        Self::with_composer(track, params, composer_for(track, params, max_width))
    }

    /// 使用已经准备好的背景与阴影（拖动时连续取帧，设置不变就不必每帧重算）。
    fn with_composer(track: &'a Track, params: &Params, composer: compose::Composer) -> Self {
        let size = (track.width, track.height);
        let end = track.records.last().map_or(f64::MAX, |r| f64::from(r.t_ms));
        let regions = params.zoom_regions(track, end.max(1.0));
        let shots = regions
            .iter()
            .map(|region| if params.follow && region.auto { shots::plan(track, region) } else { Vec::new() })
            .collect();
        Self {
            params: params.clone(),
            track,
            regions,
            shots,
            composer,
            sampler: cursor::Sampler::new(track),
            camera: camera::Camera::with_speed(size.0, size.1, params.zoom_speed),
            motion: cursor::Motion::new(),
            source: (f64::from(size.0), f64::from(size.1)),
            last_view: None,
            spotlight: Fade { level: 0.0, velocity: 0.0, t_ms: 0.0 },
            spotlight_radius: 0.0,
        }
    }

    pub fn regions(&self) -> &[zoom::Region] {
        &self.regions
    }

    fn advance(&mut self, t_ms: f64) -> Moment {
        let state = self.sampler.at(t_ms);
        let (smoothed, tilt) = match state {
            Some(s) => self.motion.advance(t_ms, s.position, self.params.smooth, self.params.sway),
            None => (self.source, 0.0),
        };
        let spotlight_mode = self.params.emphasis == Emphasis::Spotlight;
        // 聚光模式镜头不动；片段只决定何时照亮、照多大。
        let camera_regions: &[zoom::Region] = if spotlight_mode { &[] } else { &self.regions };
        let view = self.camera.advance(t_ms, camera_regions, &self.shots, state.map(|_| smoothed), self.params.follow);
        let spotlight = spotlight_mode.then(|| {
            let active = self.regions.iter().find(|r| (r.start_ms..r.end_ms).contains(&t_ms));
            if let Some(region) = active {
                // 半径取该片段推近时视野的一半左右：倍率越大，照亮的范围越小。
                self.spotlight_radius = self.source.0.min(self.source.1) / (2.0 * region.scale) * 0.75;
            }
            let level = self.spotlight.advance(t_ms, if active.is_some() { 1.0 } else { 0.0 }, self.params.zoom_speed);
            let center = active.filter(|_| state.is_none()).map_or(smoothed, |r| r.focus);
            (center, self.spotlight_radius, level)
        });
        Moment { state, smoothed, tilt, view, spotlight }
    }

    /// 只推进状态不绘制（预览跳到某一时刻前，按帧间隔追上镜头与光标）。
    pub fn skip_to(&mut self, t_ms: f64) {
        self.last_view = Some(self.advance(t_ms).view);
    }

    /// 绘制 `t_ms` 时刻的一帧，`image` 为该时刻的录制画面（CPU 合成）。
    pub fn render(&mut self, t_ms: f64, image: &BgraImage) -> BgraImage {
        let plan = self.plan(t_ms);
        draw(&self.composer, &self.track.shapes, &plan, image)
    }

    /// 背景、阴影与画面位置（GPU 合成以同一底图为常驻纹理）。
    pub(crate) fn composer(&self) -> &compose::Composer {
        &self.composer
    }

    /// 推进到 `t_ms` 并列出这一帧要画的全部内容（输出像素）；CPU 与 GPU 合成执行同一份计划。
    pub(crate) fn plan(&mut self, t_ms: f64) -> Plan {
        let Moment { state, smoothed, tilt, view, spotlight } = self.advance(t_ms);
        let previous = self.last_view.replace(view);
        let (source, layout, params) = (self.source, self.composer.layout, &self.params);
        let width = layout.canvas.0;
        let views = match previous.filter(|_| params.motion_blur) {
            Some(previous) => shutter_views(previous, view, source, layout.inner.2),
            None => vec![view],
        };
        let zoom = layout.inner.2 / view.rect(source).2;
        let spotlight = spotlight.map(|(center, radius, strength)| {
            (layout.to_output(&view, source, center), radius * layout.inner.2 / source.0, strength)
        });
        // 光标移出录制画面（去点控制条、其他屏幕）时不画，不压在外框背景上。
        let inside = |s: &cursor::Sample| (0.0..source.0).contains(&s.position.0) && (0.0..source.1).contains(&s.position.1);
        // 键鼠特效画在录制画面坐标上，随镜头一起缩放平移；尺寸单位为录制画面像素。
        let span = f64::from(params.effect_duration_ms.max(1));
        let size = f64::from(params.effect_size);
        let [left_color, right_color, double_color] = params.click_colors;
        let output = |point: (f64, f64)| layout.to_output(&view, source, point);
        let mut marks = Vec::new();
        if params.trail || params.drag_path {
            // 最近一段停留时长内的光标路径，越旧越淡；按住左键的部分画成拖动轨迹。
            let steps = (span / TRAIL_STEP_MS).ceil().max(1.0) as usize;
            let mut previous: Option<((f64, f64), bool)> = None;
            for i in 0..=steps {
                let at = t_ms - span + span * i as f64 / steps as f64;
                let sample = (at >= 0.0).then(|| self.sampler.at(at)).flatten().filter(|s| !s.hidden && inside(s));
                let point = sample.map(|s| (if i == steps { smoothed } else { s.position }, s.pressed));
                if let (Some((from, held)), Some((to, pressed))) = (previous, point) {
                    let dragging = held && pressed;
                    if if dragging { params.drag_path } else { params.trail } {
                        let alpha = 0.85 * (at - (t_ms - span)) / span;
                        let (width, color) = if dragging { ((size / 6.0).max(3.0), right_color) } else { ((size / 12.0).max(1.5), left_color) };
                        marks.push(PlanMark::Segment { from: output(from), to: output(to), width: width * zoom, color, alpha });
                    }
                }
                previous = point;
            }
        }
        if let Some(input) = self.track.input.as_ref().filter(|_| params.wheel_hint) {
            // 滚轮：滚动处的箭头，向上滚指向上方。
            for wheel in input.wheels.iter().filter(|w| (0.0..span).contains(&(t_ms - f64::from(w.t_ms)))) {
                let alpha = 0.85 * (1.0 - (t_ms - f64::from(wheel.t_ms)) / span);
                let (x, y) = output((f64::from(wheel.x), f64::from(wheel.y)));
                let step = size / 2.0 * zoom;
                let direction = if wheel.delta > 0 { -1.0 } else { 1.0 };
                let tip = (x, y + direction * step);
                let width = (size / 10.0).max(2.0) * zoom;
                marks.push(PlanMark::Segment { from: (x, y - direction * step), to: tip, width, color: left_color, alpha });
                marks.push(PlanMark::Segment { from: tip, to: (x - step / 2.0, tip.1 - direction * step / 2.0), width, color: left_color, alpha });
                marks.push(PlanMark::Segment { from: tip, to: (x + step / 2.0, tip.1 - direction * step / 2.0), width, color: left_color, alpha });
            }
        }
        if params.ripple {
            if let Some((since, at, click)) = self.sampler.last_click(t_ms) {
                let center = output(at);
                let progress = since / span;
                let color = match click {
                    cursor::Click::Left => left_color,
                    cursor::Click::Right => right_color,
                    cursor::Click::Double => double_color,
                };
                marks.push(PlanMark::Ripple { center, progress, size: size * zoom, color });
                if click == cursor::Click::Double {
                    marks.push(PlanMark::Ripple { center, progress, size: size * 0.65 * zoom, color });
                }
            }
        }
        let cursor = state.filter(|s| params.cursor && !s.hidden && inside(s)).and_then(|state| {
            let shape = usize::from(state.shape);
            self.track.shapes.get(shape)?;
            let press = self.sampler.last_press(t_ms).map(|(since, _)| since);
            let bounce = if params.bounce { press.map_or(1.0, cursor::bounce) } else { 1.0 };
            Some(PlanCursor { shape, at: output(smoothed), scale: params.cursor_scale * zoom * bounce, tilt })
        });
        // 按键提示画在整幅成品的角落，不随镜头缩放；尺寸按成品与录制画面的宽度比例换算。
        let keys = self.track.input.as_ref().filter(|_| params.keys).and_then(|input| {
            let scaled = ((size * f64::from(width) / source.0).round() as u32).max(1);
            let style = InputTrack::key_style(scaled, params.effect_duration_ms, params.key_position.unwrap_or(input.position));
            let pts = (t_ms * 10_000.0) as i64;
            let window = i64::from(style.duration_ms) * 10_000;
            let visible: Vec<(i64, String)> = input
                .keys
                .iter()
                .map(|k| (i64::from(k.t_ms) * 10_000, k.label.as_str()))
                .filter(|(at, _)| *at <= pts && pts - at < window)
                .map(|(at, label)| (at, label.to_string()))
                .collect();
            (!visible.is_empty()).then_some(KeyHints { keys: visible, pts, style })
        });
        Plan { views, spotlight, marks, cursor, keys }
    }
}

/// 一帧要画的内容，坐标与尺寸均为输出像素。
#[derive(Clone)]
pub(crate) struct Plan {
    /// 快门期间的视野（1–8 个，多于一个即运动模糊）。
    pub views: Vec<camera::View>,
    /// 聚光：（圆心，半径，强度）。
    pub spotlight: Option<((f64, f64), f64, f64)>,
    /// 尾迹、滚轮箭头与点击波纹，按绘制顺序排列。
    pub marks: Vec<PlanMark>,
    pub cursor: Option<PlanCursor>,
    pub keys: Option<KeyHints>,
}

/// 键鼠特效（参数与 [`compose::Composer`] 的绘制函数一一对应）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PlanMark {
    Segment { from: (f64, f64), to: (f64, f64), width: f64, color: [u8; 3], alpha: f64 },
    Ripple { center: (f64, f64), progress: f64, size: f64, color: [u8; 3] },
}

/// 光标：`shape` 为光标轨道中的形状下标，`at` 为热点的输出位置。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PlanCursor {
    pub shape: usize,
    pub at: (f64, f64),
    pub scale: f64,
    pub tilt: f64,
}

/// 这一帧可见的按键提示：（按下时刻，键名），时间单位 100 ns。
#[derive(Clone)]
pub(crate) struct KeyHints {
    pub keys: Vec<(i64, String)>,
    pub pts: i64,
    pub style: super::config::InputEffects,
}

impl KeyHints {
    pub fn draw(&self, image: &mut BgraImage) {
        compositor::draw_keys(image, self.keys.iter().map(|(at, label)| (*at, label.as_str())), self.pts, self.style);
    }
}

/// CPU 合成：按计划依次画视野、聚光、特效、光标与按键提示。
pub(crate) fn draw(composer: &compose::Composer, shapes: &[CursorShape], plan: &Plan, image: &BgraImage) -> BgraImage {
    let (width, height) = composer.layout.canvas;
    let mut frame = BgraImage::new(width, height);
    composer.render_views(image, &plan.views, &mut frame);
    if let Some((at, radius, strength)) = plan.spotlight {
        composer.draw_spotlight(&mut frame, at, radius, strength);
    }
    for mark in &plan.marks {
        match *mark {
            PlanMark::Segment { from, to, width, color, alpha } => composer.draw_segment(&mut frame, from, to, width, color, alpha),
            PlanMark::Ripple { center, progress, size, color } => composer.draw_ripple(&mut frame, center, progress, size, color),
        }
    }
    if let Some(cursor) = plan.cursor {
        if let Some(shape) = shapes.get(cursor.shape) {
            composer.draw_cursor(&mut frame, shape, cursor.at, cursor.scale, cursor.tilt);
        }
    }
    if let Some(keys) = &plan.keys {
        keys.draw(&mut frame);
    }
    frame
}

/// 美化窗口需要的概要：时长（毫秒）、录制画面尺寸与按当前参数实际使用的缩放片段。
#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    pub duration_ms: f64,
    pub size: (u32, u32),
    pub regions: Vec<zoom::Region>,
}

/// 读取时长与缩放区间，不解码画面。
pub fn summary(video: &Path, params: &Params) -> Result<Summary, String> {
    let track = read_track(video)?;
    let decoder = Decoder::open(video, (track.width, track.height))?;
    let duration_ms = decoder
        .duration()
        .map(|d| d as f64 / 10_000.0)
        .or_else(|| track.records.last().map(|r| f64::from(r.t_ms)))
        .unwrap_or(0.0);
    let regions = params.zoom_regions(&track, duration_ms);
    Ok(Summary { duration_ms, size: (track.width, track.height), regions })
}

/// `t_ms` 时刻光标在录制画面中的位置（在当前时刻添加缩放时作为焦点）；没有数据时为画面中心。
pub fn cursor_at(video: &Path, t_ms: f64) -> Result<(f64, f64), String> {
    let track = read_track(video)?;
    let center = (f64::from(track.width) / 2.0, f64::from(track.height) / 2.0);
    let sample = cursor::Sampler::new(&track).at(t_ms);
    Ok(sample.map_or(center, |s| {
        (s.position.0.clamp(0.0, f64::from(track.width)), s.position.1.clamp(0.0, f64::from(track.height)))
    }))
}

/// 预览 `t_ms` 时刻的美化画面：按 60 帧间隔推进镜头与光标到该时刻（与导出一致），
/// 再定位解码这一帧绘制。只解码目标附近的画面，长录像也能很快出图。
pub fn preview(video: &Path, params: &Params, t_ms: f64) -> Result<BgraImage, String> {
    let track = read_track(video)?;
    let mut decoder = Decoder::open(video, (track.width, track.height))?;
    render_at(&track, &mut decoder, params, t_ms, u32::MAX)
}

/// 拖动时间条时连续取画面：光标轨道与解码器只打开一次，画面按播放尺寸（[`playback::MAX_WIDTH`]）绘制。
///
/// 向后拖动不远时接着当前位置往下解码，不再定位；需要定位时先把落到的关键帧画出来（立刻有反馈），
/// 再解码到目标帧。新的位置到来时放弃手头的解码（`cancelled` 返回 true），从已解码到的位置继续。
pub struct Scrubber {
    track: Track,
    decoder: Decoder,
    /// 解码器最后交出的画面时刻；None 表示必须重新定位。
    position: Option<f64>,
    /// 上次的参数与对应的背景、阴影：参数不变时直接复用。
    composer: Option<(Params, compose::Composer)>,
}

/// 不定位、直接往下解码的最大距离（毫秒）：约一个关键帧间隔。
const SCRUB_FORWARD_MS: f64 = 1500.0;

impl Scrubber {
    pub fn open(video: &Path) -> Result<Self, String> {
        let track = read_track(video)?;
        let decoder = Decoder::open(video, (track.width, track.height))?;
        Ok(Self { track, decoder, position: None, composer: None })
    }

    /// 取 `t_ms` 时刻的画面。`interim` 收到定位后的第一帧（关键帧）；`cancelled` 为 true 时放弃并返回 None。
    pub fn frame(
        &mut self,
        params: &Params,
        t_ms: f64,
        mut interim: impl FnMut(f64, BgraImage),
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<Option<(f64, BgraImage)>, String> {
        let step = 1000.0 / f64::from(self.decoder.fps().unwrap_or(60));
        let end = self.decoder.duration().map_or(f64::MAX, |d| d as f64 / 10_000.0 - step);
        let target = t_ms.min(end).max(0.0);
        if self.composer.as_ref().is_none_or(|(cached, _)| cached != params) {
            self.composer = Some((params.clone(), composer_for(&self.track, params, playback::MAX_WIDTH)));
        }
        let Some((_, composer)) = self.composer.as_ref() else { unreachable!("刚准备好") };
        let render = |track: &Track, at: f64, image: &BgraImage| {
            let mut renderer = Renderer::with_composer(track, params, composer.clone());
            let mut t = 0.0;
            while t + step < at {
                renderer.skip_to(t);
                t += step;
            }
            renderer.render(at, image)
        };
        let seeking = !self.position.is_some_and(|p| target + step / 2.0 >= p && target - p <= SCRUB_FORWARD_MS);
        let skip_before = ((target - 1.5 * step) * 10_000.0) as i64;
        if seeking {
            // 定位后的第一帧（关键帧）要画出来，之后再跳过。
            self.decoder.seek((target * 10_000.0) as i64)?;
            self.decoder.skip_video_before(i64::MIN);
            self.position = None;
        } else {
            self.decoder.skip_video_before(skip_before);
        }
        let mut first = seeking;
        let mut last: Option<(f64, BgraImage)> = None;
        loop {
            if cancelled() {
                return Ok(None);
            }
            let Some(packet) = self.decoder.next()? else {
                // 到结尾：用最后一帧，下次重新定位。
                self.position = None;
                return Ok(last.map(|(at, image)| (at, render(&self.track, at, &image))));
            };
            let Packet::Video { pts, image } = packet else { continue };
            let at = pts as f64 / 10_000.0;
            self.position = Some(at);
            if at + step / 2.0 >= target {
                return Ok(Some((at, render(&self.track, at, &image))));
            }
            if first {
                first = false;
                interim(at, render(&self.track, at, &image));
                // 关键帧之后到目标前一帧半以前的画面不做颜色转换。
                self.decoder.skip_video_before(skip_before);
            }
            last = Some((at, image));
        }
    }
}

/// 绘制 `t_ms` 时刻的一帧，宽度不超过 `max_width`。定位落在目标之前的关键帧，向后解码到不早于目标前半帧的
/// 第一帧；目标前一帧半以前的画面不做颜色转换。越过结尾时用最后一帧。
fn render_at(track: &Track, decoder: &mut Decoder, params: &Params, t_ms: f64, max_width: u32) -> Result<BgraImage, String> {
    let mut renderer = Renderer::with_max_width(track, params, max_width);
    let step = 1000.0 / f64::from(decoder.fps().unwrap_or(60));
    // 不能定位到结尾之后：夹到最后一帧。
    let end = decoder.duration().map_or(f64::MAX, |d| d as f64 / 10_000.0 - step);
    let target = t_ms.min(end).max(0.0);
    let mut t = 0.0;
    while t + step < target {
        renderer.skip_to(t);
        t += step;
    }
    let mut decode = |skip_before: f64| -> Result<Option<(f64, BgraImage)>, String> {
        decoder.seek((target * 10_000.0) as i64)?;
        decoder.skip_video_before((skip_before * 10_000.0) as i64);
        let mut last = None;
        while let Some(packet) = decoder.next()? {
            if let Packet::Video { pts, image } = packet {
                let at = pts as f64 / 10_000.0;
                if at + step / 2.0 >= target {
                    return Ok(Some((at, image)));
                }
                last = Some((at, image));
            }
        }
        Ok(last)
    };
    // 帧时间不规则时可能全被跳过，再不跳过地解码一次。
    let found = match decode(target - 1.5 * step)? {
        Some(found) => Some(found),
        None => decode(f64::MIN)?,
    };
    let (at, image) = found.ok_or("录屏文件没有可用的视频帧。")?;
    Ok(renderer.render(at, &image))
}

/// 读取光标轨道，并载入同名的按键文件（没有或损坏时不画按键提示）。
fn read_track(video: &Path) -> Result<Track, String> {
    let mut track = Track::read(&sidecar_path(video)).map_err(|_| "这段录像没有光标轨道，请开启“美化录制”后重新录制。".to_string())?;
    track.input = InputTrack::read(&input_track::sidecar_path(video)).ok();
    Ok(track)
}

/// 这段录像记下的按键与滚轮；没有输入文件时为 None（美化窗口据此显示按键与滚轮提示选项）。
pub fn recorded_input(video: &Path) -> Option<InputTrack> {
    InputTrack::read(&input_track::sidecar_path(video)).ok()
}

/// 失败或取消时删除未完成的输出。
struct Partial(Option<PathBuf>);
impl Drop for Partial {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// 编码线程收到的工作，按解码顺序排列。
enum Job {
    Video { pts: i64, image: BgraImage },
    /// GPU 合成后直接回读的 NV12（只发给接收 NV12 的编码器）。
    Nv12 { pts: i64, data: Vec<u8> },
    /// GPU 合成并调色后回读的调色板与序号（GIF）。
    Palette { pts: i64, data: Vec<u8> },
    /// GPU 合成后直接写进编码纹理池的一帧（Windows 零拷贝编码），不经过内存。
    Surface { pts: i64, surface: Surface },
    Audio(AudioPacket),
}

/// 一帧录制画面：软件解码转好的 BGRA，或交给 GPU 转换的 NV12。
pub(crate) enum SourceFrame {
    Bgra(BgraImage),
    Nv12(Nv12Frame),
    /// 留在显存里的硬件解码帧（Windows 零拷贝）；GPU 读完后释放才能复用那张共享纹理。
    Shared(SharedFrame),
}

impl SourceFrame {
    pub fn size(&self) -> (u32, u32) {
        match self {
            Self::Bgra(image) => image.dimensions(),
            Self::Nv12(frame) => (frame.width, frame.height),
            Self::Shared(frame) => frame.visible(),
        }
    }

    /// CPU 合成用的 BGRA；NV12 在这里才转换（GPU 不可用或失败时）。
    fn bgra(&self) -> std::borrow::Cow<'_, BgraImage> {
        match self {
            Self::Bgra(image) => std::borrow::Cow::Borrowed(image),
            // 构造 Nv12Frame 时已检查长度，转换不会失败；万一失败用黑帧代替，不中断导出。
            Self::Nv12(frame) => std::borrow::Cow::Owned(frame.to_bgra().unwrap_or_else(|_| BgraImage::new(frame.width, frame.height))),
            // 显存里的帧先回读；回读失败时同样用黑帧代替。
            Self::Shared(frame) => {
                let (width, height) = frame.visible();
                std::borrow::Cow::Owned(frame.read_bgra().unwrap_or_else(|_| BgraImage::new(width, height)))
            }
        }
    }
}

/// 等着按顺序发给编码线程的工作。GPU 帧保留计划与原画面：取回失败时用 CPU 照同一计划重画。
/// `surface` 是这一帧写入的编码纹理（零拷贝编码）；没有时回读。
enum Queued {
    Ready(Job),
    Gpu { pts: i64, plan: Plan, frame: SourceFrame, surface: Option<Surface> },
}

/// 合成线程的出队顺序：GPU 帧在途时，后面的音频与 CPU 帧排在它之后，编码器收到的顺序与解码顺序一致。
struct Outbox {
    queue: std::collections::VecDeque<Queued>,
    gpu: Option<gpu::GpuFrames>,
    output: snap_gpu::Output,
    canvas: (u32, u32),
}

impl Outbox {
    /// 发出队首的工作，直到队首是 GPU 帧且在途帧不超过 `keep` 个（`keep` 为 0 时全部取回）。
    /// GPU 取回失败时这一帧和后面在途的帧都按计划用 CPU 重画，并停用 GPU。编码线程已退出时返回 false。
    fn flush(
        &mut self,
        keep: usize,
        composer: &compose::Composer,
        shapes: &[CursorShape],
        recycle: &std::sync::mpsc::Receiver<Vec<u8>>,
        report: &mut ExportReport,
        jobs: &std::sync::mpsc::SyncSender<Job>,
    ) -> bool {
        loop {
            match self.queue.front() {
                None => return true,
                Some(Queued::Gpu { .. }) if self.gpu.as_ref().is_some_and(|gpu| gpu.in_flight() <= keep) => return true,
                Some(_) => {}
            }
            let job = match self.queue.pop_front() {
                Some(Queued::Ready(job)) => job,
                Some(Queued::Gpu { pts, plan, frame, surface }) => {
                    let started = Instant::now();
                    let mut data = recycle.try_recv().unwrap_or_default();
                    let fetched = match self.gpu.as_mut().map(|gpu| gpu.finish(&mut data)) {
                        Some(Ok(stats)) => {
                            report.gpu_frames += 1;
                            report.gpu_wait_millis += stats.gpu_millis;
                            true
                        }
                        Some(Err(error)) => {
                            log::warn!("event=polish.gpu_failed module=recording frame={} reason={error:?}", report.gpu_frames);
                            report.fallback = Some(error);
                            self.gpu = None;
                            false
                        }
                        None => false,
                    };
                    // 取回失败时编码纹理不交给编码线程，直接丢弃（不再复用，见 surface 模块说明）。
                    let job = match (fetched, surface) {
                        (true, Some(surface)) => Job::Surface { pts, surface },
                        (true, None) if self.output == snap_gpu::Output::Nv12 => Job::Nv12 { pts, data },
                        (true, None) if self.output == snap_gpu::Output::Palette => Job::Palette { pts, data },
                        (true, None) => Job::Video { pts, image: BgraImage { width: self.canvas.0, height: self.canvas.1, data } },
                        (false, _) => Job::Video { pts, image: draw(composer, shapes, &plan, &frame.bgra()) },
                    };
                    report.compose_millis += started.elapsed().as_secs_f64() * 1000.0;
                    job
                }
                None => return true,
            };
            if jobs.send(job).is_err() {
                return false;
            }
        }
    }
}

/// 导出使用的合成方式：自动（GPU 可用时用 GPU，否则 CPU）或强制 CPU。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Backend {
    Auto,
    /// 只有测试与基准用它和 GPU 结果对比，正式构建不编译，避免“从未使用”警告。
    #[cfg(test)]
    Cpu,
}

/// 一次导出的分阶段统计；耗时为累计毫秒，按帧数平均后写进 `event=polish.export_finished` 日志。
#[derive(Clone, Debug, Default)]
pub(crate) struct ExportReport {
    pub fps: u32,
    pub canvas: (u32, u32),
    /// 交给编码器的视频帧数与编码器拒绝的帧数（时间戳重复）。
    pub frames: u64,
    pub dropped: u64,
    pub decoded_frames: u64,
    pub decode_millis: f64,
    /// 计划 + 绘制（GPU 时含上传、等待与回读）。
    pub compose_millis: f64,
    /// GPU 帧中提交到回读完成的等待时间。
    pub gpu_wait_millis: f64,
    pub gpu_frames: u64,
    /// 编码线程 push 的总耗时（含颜色转换）与其中的颜色转换 / NV12 复制耗时。
    pub encode_millis: f64,
    pub convert_millis: f64,
    pub elapsed_millis: f64,
    /// GPU 适配器（名称与后端）；没有使用 GPU 时为 None。
    pub adapter: Option<String>,
    /// GPU 不可用或中途失败而改用 CPU 的原因。
    pub fallback: Option<String>,
    /// 解码是否用了硬件（Windows D3D11）。
    pub hardware_decode: bool,
    /// 解码帧是否留在显存里直接交给 GPU 合成（Windows 零拷贝）。
    pub zero_copy: bool,
    /// 合成结果是否直接以纹理交给硬件编码器（Windows 零拷贝编码）。
    pub zero_copy_encode: bool,
    pub copies: stats::CopySnapshot,
    pub peak_memory_bytes: u64,
}

impl ExportReport {
    fn per_frame(&self, millis: f64) -> f64 {
        if self.frames == 0 {
            0.0
        } else {
            millis / self.frames as f64
        }
    }

    fn log(&self) {
        let frames = self.frames;
        let copies = &self.copies;
        let per = stats::CopySnapshot::per_frame;
        let speed = if self.elapsed_millis > 0.0 && self.fps > 0 {
            frames as f64 / f64::from(self.fps) * 1000.0 / self.elapsed_millis
        } else {
            0.0
        };
        log::info!(
            "event=polish.export_finished module=recording backend={} hardware_decode={} zero_copy={} zero_copy_encode={} adapter={:?} canvas={}x{} fps={} frames={} dropped={} elapsed_ms={:.0} speed={:.2}x decode_ms_per_frame={:.2} compose_ms_per_frame={:.2} gpu_wait_ms_per_frame={:.2} convert_ms_per_frame={:.2} encode_ms_per_frame={:.2} gpu_uploads_per_frame={:.2} gpu_readbacks_per_frame={:.2} cpu_copies_per_frame={:.2} upload_mb={:.1} readback_mb={:.1} cpu_copy_mb={:.1} peak_memory_mb={:.0} fallback={:?}",
            if self.gpu_frames > 0 { "gpu" } else { "cpu" },
            self.hardware_decode,
            self.zero_copy,
            self.zero_copy_encode,
            self.adapter.as_deref().unwrap_or(""),
            self.canvas.0,
            self.canvas.1,
            self.fps,
            frames,
            self.dropped,
            self.elapsed_millis,
            speed,
            if self.decoded_frames == 0 { 0.0 } else { self.decode_millis / self.decoded_frames as f64 },
            self.per_frame(self.compose_millis),
            if self.gpu_frames == 0 { 0.0 } else { self.gpu_wait_millis / self.gpu_frames as f64 },
            self.per_frame(self.convert_millis),
            self.per_frame(self.encode_millis - self.convert_millis),
            per(copies.gpu_uploads, frames),
            per(copies.gpu_readbacks, frames),
            per(copies.cpu_copies, frames),
            copies.gpu_upload_bytes as f64 / 1_048_576.0,
            copies.gpu_readback_bytes as f64 / 1_048_576.0,
            copies.cpu_copy_bytes as f64 / 1_048_576.0,
            self.peak_memory_bytes as f64 / 1_048_576.0,
            self.fallback.as_deref().unwrap_or(""),
        );
    }
}

/// 美化导出 `video`，返回成品路径。`progress` 收到 0–1 的进度；`cancel` 置位后尽快停止并清理。
///
/// 解码、合成、编码分三个线程流水线进行，彼此之间各有两三帧的有界队列：最慢的一段决定整体速度，
/// 内存占用恒定。解码器与编码器的 COM 对象各自只在创建它们的线程上使用。
/// 合成优先用 GPU（见 [`gpu`]），不可用或任何一帧失败时改用 CPU 合成，导出照常完成。
/// 导出用的 GPU 设备在导出之间复用，调用方应定期调用 [`release_idle_gpu`] 释放空闲设备。
pub fn export(
    video: &Path,
    params: &Params,
    preference: EncodingPreference,
    cancel: &AtomicBool,
    progress: impl FnMut(f64),
) -> Result<PathBuf, String> {
    export_with(video, params, preference, cancel, progress, Backend::Auto).map(|(path, _)| path)
}

/// 同 [`export`]，可指定合成方式，并返回分阶段统计（基准测试用）。
pub(crate) fn export_with(
    video: &Path,
    params: &Params,
    preference: EncodingPreference,
    cancel: &AtomicBool,
    mut progress: impl FnMut(f64),
    backend: Backend,
) -> Result<(PathBuf, ExportReport), String> {
    let started = Instant::now();
    let copies_before = stats::COPIES.snapshot();
    let track = read_track(video)?;
    let size = (track.width, track.height);
    let canvas = params.canvas(size);
    let gif = params.format == Format::Gif;
    let extension = if gif { "gif" } else { "mp4" };
    let output = available_output(video, extension);
    let partial_path = output.with_file_name(format!(
        ".{}.{}.partial.{extension}",
        output.file_stem().and_then(|s| s.to_str()).unwrap_or("polished"),
        std::process::id()
    ));
    let mut partial = Partial(Some(partial_path.clone()));
    let (meta_tx, meta_rx) = std::sync::mpsc::sync_channel::<Result<(u32, Option<i64>, bool), String>>(1);
    let (packet_tx, packet_rx) = std::sync::mpsc::sync_channel::<Result<Packet, String>>(3);
    let (job_tx, job_rx) = std::sync::mpsc::sync_channel::<Job>(2);
    // 帧率、是否有音轨与编码纹理池（零拷贝编码；没有时为 None）。
    let (encoder_meta_tx, encoder_meta_rx) = std::sync::mpsc::sync_channel::<(u32, bool, Option<std::sync::Arc<SurfacePool>>)>(1);
    // 编码完的帧缓冲送回合成线程，GPU 回读直接写进去，避免逐帧分配大块内存。
    let (recycle_tx, recycle_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(4);
    let decode_nanos = AtomicU64::new(0);
    let decoded_frames = AtomicU64::new(0);
    let hardware_decode = AtomicBool::new(false);
    // GPU 合成可用时让解码器直接给 NV12（Windows 硬件解码），颜色转换留给 GPU；GPU 之后失败时由合成线程在 CPU 上转换。
    let gpu_wanted = backend == Backend::Auto && gpu::enabled();
    let gpu_context = if gpu_wanted { gpu::context().ok() } else { None };
    let decode_options = DecodeOptions {
        hardware: gpu_wanted,
        nv12: gpu_context.is_some(),
        // 零拷贝：在合成器的显卡上解码，画面留在显存里共享给 GPU 合成。
        gpu_adapter: gpu_context.as_ref().and_then(|context| gpu::adapter_luid(context)),
        // macOS 零拷贝：画面放在 IOSurface 上直接交给 GPU 合成。
        iosurface: cfg!(target_os = "macos") && gpu_context.is_some(),
        // Linux 零拷贝：硬件解码器导出 DMA-BUF，GPU 合成直接导入。
        dmabuf: cfg!(target_os = "linux") && gpu_context.as_ref().is_some_and(|context| context.supports_dmabuf()),
    };
    let gpu_adapter = decode_options.gpu_adapter;
    // 解码线程把共享纹理池的句柄交给合成线程导入（没有时为 None）。
    let (shared_tx, shared_rx) = std::sync::mpsc::sync_channel::<Option<SharedHandles>>(1);
    let mut report = ExportReport { canvas, ..ExportReport::default() };
    let format = if gif { OutputFormat::Gif } else { OutputFormat::Mp4 };
    let result = std::thread::scope(|scope| -> Result<(), String> {
        // 解码线程：先报告帧率、时长与是否有音轨，再逐段送出数据；接收端放弃时结束。
        let (decode_nanos, decoded_frames, hardware_decode) = (&decode_nanos, &decoded_frames, &hardware_decode);
        scope.spawn(move || {
            let mut decoder = match Decoder::open_with(video, size, decode_options) {
                Ok(decoder) => decoder,
                Err(error) => {
                    let _ = meta_tx.send(Err(error));
                    return;
                }
            };
            hardware_decode.store(decoder.hardware(), Ordering::Relaxed);
            let _ = shared_tx.send(decoder.shared_handles());
            if meta_tx.send(Ok((decoder.fps().unwrap_or(60), decoder.duration(), decoder.has_audio()))).is_err() {
                return;
            }
            loop {
                let started = Instant::now();
                let Some(next) = decoder.next().transpose() else { break };
                if matches!(next, Ok(Packet::Video { .. } | Packet::Nv12 { .. } | Packet::Shared { .. })) {
                    decode_nanos.fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
                    decoded_frames.fetch_add(1, Ordering::Relaxed);
                }
                let failed = next.is_err();
                if packet_tx.send(next).is_err() || failed {
                    return;
                }
            }
        });
        // 编码线程：收到帧率与音轨信息后创建编码器，按顺序写入；返回封装结果与编码耗时。
        let target = partial_path.as_path();
        let encoding = scope.spawn(move || -> Result<(f64, f64, u64, u64, bool), String> {
            let Ok((fps, audio, surfaces)) = encoder_meta_rx.recv() else {
                return Ok((0.0, 0.0, 0, 0, false));
            };
            let fps = if gif { params.gif_fps } else { fps };
            let mut config = RecorderConfig::for_region(Rect { x: 0, y: 0, width: canvas.0, height: canvas.1 });
            config.fps = fps;
            // 重新编码会再损失一次画质，按“高清”档输出。
            config.quality = RecordingQuality::High;
            config.format = format;
            let create = |preference| {
                encoder::create_with_surfaces(
                    target,
                    canvas.0,
                    canvas.1,
                    fps,
                    config.target_bitrate(),
                    config.target_quality(),
                    preference,
                    format,
                    audio && !gif,
                    surfaces.clone(),
                )
            };
            let mut encoder = match create(preference) {
                Err(_) if preference == EncodingPreference::Auto => create(EncodingPreference::Software)?,
                result => result?,
            };
            let frame_duration = 10_000_000 / i64::from(fps.max(1));
            let mut end = 0i64;
            let (mut encode_millis, mut frames, mut dropped) = (0.0, 0u64, 0u64);
            for job in job_rx {
                let started = Instant::now();
                let (pts, written, buffer) = match job {
                    Job::Video { pts, image } => (pts, encoder.push(&image, pts)?, image.data),
                    Job::Nv12 { pts, data } => (pts, encoder.push_nv12(&data, pts)?, data),
                    Job::Palette { pts, data } => (pts, encoder.push_palette(&data, pts)?, data),
                    Job::Surface { pts, surface } => (pts, encoder.push_surface(surface, pts)?, Vec::new()),
                    Job::Audio(packet) => {
                        encoder.push_audio(&packet)?;
                        continue;
                    }
                };
                encode_millis += started.elapsed().as_secs_f64() * 1000.0;
                if written {
                    frames += 1;
                } else {
                    dropped += 1;
                }
                end = end.max(pts + frame_duration);
                // 编码器已复制到自有缓冲，帧内存可以交回合成线程复用；队列满时直接释放。
                if buffer.capacity() > 0 {
                    let _ = recycle_tx.try_send(buffer);
                }
            }
            if end == 0 {
                return Err("录屏文件没有可用的视频帧。".into());
            }
            encoder.finish(end)?;
            Ok((encode_millis, encoder.convert_millis(), frames, dropped, encoder.encodes_surfaces()))
        });

        let composed = (|| -> Result<(), String> {
            let (fps, total, audio) = meta_rx.recv().map_err(|_| "无法读取录屏文件。".to_string())??;
            report.fps = if gif { params.gif_fps } else { fps };
            let total = total.or_else(|| track.records.last().map(|r| i64::from(r.t_ms) * 10_000)).filter(|d| *d > 0);
            // 裁剪：开头之前的帧只推进镜头与光标；到结尾即停止读取。音视频统一减去开头时间。
            let (trim_start, trim_end) = params.trim(total.map_or(f64::MAX / 4.0, |d| d as f64 / 10_000.0));
            let offset = (trim_start * 10_000.0) as i64;
            let end_pts = (trim_end * 10_000.0) as i64;
            let total = total.map(|d| d.min(end_pts) - offset).filter(|d| *d > 0);
            let rate = i64::from(crate::recording::audio::RATE);
            let (audio_from, audio_to) = (offset * rate / 10_000_000, end_pts.saturating_mul(rate) / 10_000_000);
            // 已解码的音频样本帧数（原片时间轴）。
            let mut decoded_frames = 0i64;
            let mut renderer = Renderer::new(&track, params);
            // GPU 合成：设备与本次导出的纹理、管线一次准备好；失败时整段用 CPU。
            let mut gpu_frames: Option<gpu::GpuFrames> = None;
            if backend == Backend::Auto && gpu::enabled() {
                match gpu::context().and_then(|context| gpu::GpuFrames::new(context, renderer.composer(), size)) {
                    Ok(mut ready) => {
                        let adapter = ready.adapter();
                        report.adapter = Some(format!("{} ({})", adapter.name, adapter.backend));
                        // 零拷贝：导入解码器的共享纹理池；失败时共享帧逐帧回读成 NV12 再上传，画面不受影响。
                        if let Ok(Some(handles)) = shared_rx.recv() {
                            match ready.import_shared(&handles) {
                                Ok(()) => report.zero_copy = true,
                                Err(error) => log::info!("event=polish.gpu_shared_unavailable module=recording reason={error:?}"),
                            }
                        }
                        if (decode_options.iosurface && ready.supports_iosurface()) || decode_options.dmabuf {
                            report.zero_copy = true;
                        }
                        gpu_frames = Some(ready);
                    }
                    Err(error) => {
                        log::info!("event=polish.gpu_unavailable module=recording reason={error:?}");
                        report.fallback = Some(error);
                    }
                }
            }
            // Windows 编码器直接收 NV12：颜色转换也在 GPU 上完成，回读量只有 BGRA 的 3/8。
            // GIF：调色也在 GPU 上完成，回读只有每像素一个序号，编码线程省去 NeuQuant 量化。
            let output = if encoder::accepts_palette(format) && gpu_frames.as_ref().is_some_and(|f| f.supports_palette()) {
                snap_gpu::Output::Palette
            } else if encoder::accepts_nv12(format) && gpu_frames.as_ref().is_some_and(|f| f.supports_nv12()) {
                snap_gpu::Output::Nv12
            } else {
                snap_gpu::Output::Bgra
            };
            let canvas_size = renderer.composer().layout.canvas;
            // 零拷贝编码：合成器把 NV12 直接复制进编码器设备上的纹理，硬件编码器不经内存编码。
            // 编码器要在创建时拿到纹理池的设备，所以先准备好 GPU 再通知编码线程创建编码器。
            let mut surfaces: Option<std::sync::Arc<SurfacePool>> = None;
            #[cfg(windows)]
            if output == snap_gpu::Output::Nv12 && preference == EncodingPreference::Auto {
                if let (Some(gpu), Some(adapter)) = (gpu_frames.as_mut(), gpu_adapter) {
                    match SurfacePool::new(adapter, canvas_size).and_then(|pool| gpu.import_surfaces(&pool).map(|()| pool)) {
                        Ok(pool) => surfaces = Some(pool),
                        Err(error) => log::info!("event=polish.gpu_surfaces_unavailable module=recording reason={error:?}"),
                    }
                }
            }
            // macOS：编码器直接接收 IOSurface 上的像素缓冲，合成器把结果复制进去。
            #[cfg(target_os = "macos")]
            if !gif && gpu_frames.as_ref().is_some_and(|f| f.supports_iosurface()) {
                match SurfacePool::new(canvas_size) {
                    Ok(pool) => surfaces = Some(pool),
                    Err(error) => log::info!("event=polish.gpu_surfaces_unavailable module=recording reason={error:?}"),
                }
            }
            // Linux：合成器把 NV12 写进导出的 DMA-BUF，VA-API 编码器直接读取。
            #[cfg(target_os = "linux")]
            if !gif && preference == EncodingPreference::Auto && encoder::encodes_dmabuf() {
                if let Some(gpu) = gpu_frames.as_mut() {
                    match gpu.export_dmabufs(canvas_size) {
                        Ok(pool) => surfaces = Some(pool),
                        Err(error) => log::info!("event=polish.gpu_surfaces_unavailable module=recording reason={error:?}"),
                    }
                }
            }
            #[cfg(not(windows))]
            let _ = gpu_adapter;
            let _ = encoder_meta_tx.send((fps, audio, surfaces.clone()));
            let mut outbox = Outbox { queue: std::collections::VecDeque::new(), gpu: gpu_frames, output, canvas: canvas_size };
            // 提交后保留的在途帧数：留一个空位给下一帧，GPU 画这几帧时合成线程去准备下一帧。
            let keep = snap_gpu::FRAMES_IN_FLIGHT - 1;
            let mut audio_frames = 0i64;
            // GIF 按目标帧率分时段取帧；跳过的帧只推进镜头与光标状态。
            let mut last_slot: Option<i64> = None;
            for packet in &packet_rx {
                if cancel.load(Ordering::Acquire) {
                    return Err("已取消美化导出。".into());
                }
                let queued = match packet? {
                    Packet::Audio { samples } => {
                        if gif || samples.is_empty() || samples.len() % CHANNELS != 0 {
                            continue;
                        }
                        // 只保留裁剪时段内的样本。
                        let frames = (samples.len() / CHANNELS) as i64;
                        let (first, last) = (decoded_frames, decoded_frames + frames);
                        decoded_frames = last;
                        let (keep_from, keep_to) = (first.max(audio_from), last.min(audio_to));
                        if keep_to <= keep_from {
                            continue;
                        }
                        let samples = samples[((keep_from - first) as usize) * CHANNELS..((keep_to - first) as usize) * CHANNELS].to_vec();
                        let count = (samples.len() / CHANNELS) as i64;
                        let pts = sample_time(audio_frames);
                        let duration = sample_time(audio_frames + count) - pts;
                        audio_frames += count;
                        Queued::Ready(Job::Audio(AudioPacket { pts, duration, samples }))
                    }
                    video => {
                        let (pts, frame) = match video {
                            Packet::Video { pts, image } => (pts, SourceFrame::Bgra(image)),
                            Packet::Nv12 { pts, frame } => (pts, SourceFrame::Nv12(frame)),
                            Packet::Shared { pts, frame } => (pts, SourceFrame::Shared(frame)),
                            Packet::Audio { .. } => continue,
                        };
                        let t_ms = pts as f64 / 10_000.0;
                        if pts >= end_pts {
                            break;
                        }
                        if pts < offset {
                            renderer.skip_to(t_ms);
                            continue;
                        }
                        let source_pts = pts;
                        let pts = pts - offset;
                        if gif {
                            let slot = pts * i64::from(params.gif_fps) / 10_000_000;
                            if last_slot.is_some_and(|last| slot <= last) {
                                renderer.skip_to(t_ms);
                                continue;
                            }
                            last_slot = Some(slot);
                        }
                        let composing = Instant::now();
                        let plan = renderer.plan(source_pts as f64 / 10_000.0);
                        // 零拷贝编码：每帧取一张空闲编码纹理；编码线程迟迟不交还时停用，改回读。
                        let surface = match surfaces.as_ref().filter(|_| outbox.gpu.is_some()).map(|pool| pool.acquire()) {
                            Some(Ok(surface)) => Some(surface),
                            Some(Err(error)) => {
                                log::warn!("event=polish.gpu_surfaces_failed module=recording reason={error:?}");
                                surfaces = None;
                                None
                            }
                            None => None,
                        };
                        let frame_output = surface
                            .as_ref()
                            .map_or(output, |surface| surface.output());
                        let submitted = match outbox.gpu.as_mut().map(|gpu| gpu.submit(&track.shapes, &plan, &frame, frame_output)) {
                            Some(Ok(())) => true,
                            Some(Err(error)) => {
                                // 这一帧及之后都用 CPU（在途帧出队时按各自计划重画）；镜头与光标状态在计划里已推进，衔接无跳变。
                                log::warn!("event=polish.gpu_failed module=recording frame={} reason={error:?}", report.gpu_frames);
                                report.fallback = Some(error);
                                outbox.gpu = None;
                                false
                            }
                            None => false,
                        };
                        let queued = if submitted {
                            Queued::Gpu { pts, plan, frame, surface }
                        } else {
                            Queued::Ready(Job::Video { pts, image: draw(renderer.composer(), &track.shapes, &plan, &frame.bgra()) })
                        };
                        report.compose_millis += composing.elapsed().as_secs_f64() * 1000.0;
                        if let Some(total) = total {
                            progress((pts as f64 / total as f64).clamp(0.0, 1.0));
                        }
                        queued
                    }
                };
                outbox.queue.push_back(queued);
                // 编码线程提前失败时发送会失败，下面取它的错误。
                if !outbox.flush(keep, renderer.composer(), &track.shapes, &recycle_rx, &mut report, &job_tx) {
                    break;
                }
            }
            outbox.flush(0, renderer.composer(), &track.shapes, &recycle_rx, &mut report, &job_tx);
            Ok(())
        })();
        // 关闭队列让编码线程收尾（未收到帧率时直接退出）；取消或出错时也先等它释放文件，再由 Partial 删除。
        drop(encoder_meta_tx);
        drop(job_tx);
        drop(packet_rx);
        let encoded = encoding.join().map_err(|_| "美化导出编码线程异常退出。".to_string())?;
        composed?;
        let (encode_millis, convert_millis, frames, dropped, zero_copy_encode) = encoded?;
        report.zero_copy_encode = zero_copy_encode && report.gpu_frames > 0;
        report.encode_millis = encode_millis;
        report.convert_millis = convert_millis;
        report.frames = frames;
        report.dropped = dropped;
        Ok(())
    });
    result?;
    std::fs::rename(&partial_path, &output).map_err(|_| "无法保存美化后的视频。".to_string())?;
    partial.0 = None;
    progress(1.0);
    report.decode_millis = decode_nanos.load(Ordering::Relaxed) as f64 / 1_000_000.0;
    report.decoded_frames = decoded_frames.load(Ordering::Relaxed);
    report.hardware_decode = hardware_decode.load(Ordering::Relaxed);
    report.elapsed_millis = started.elapsed().as_secs_f64() * 1000.0;
    report.copies = stats::COPIES.snapshot().since(&copies_before);
    report.peak_memory_bytes = stats::peak_memory_bytes().unwrap_or(0);
    report.log();
    Ok((output, report))
}

/// `录屏.mp4` → `录屏-polished.mp4`；已存在时依次尝试 `录屏-polished (2).mp4`……
pub fn available_path(video: &Path) -> PathBuf {
    available_output(video, "mp4")
}

/// 同 [`available_path`]，扩展名可为 `mp4` 或 `gif`。
pub fn available_output(video: &Path, extension: &str) -> PathBuf {
    let stem = video.file_stem().and_then(|s| s.to_str()).unwrap_or("recording");
    let candidate = |n: u32| {
        let name = if n == 1 { format!("{stem}-polished.{extension}") } else { format!("{stem}-polished ({n}).{extension}") };
        video.with_file_name(name)
    };
    (1..1000).map(candidate).find(|p| !p.exists()).unwrap_or_else(|| candidate(1000))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_template_keeps_effects_but_not_trim_or_spans() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings").join("polish-defaults.json");
        assert!(Params::load_template(&path).is_none());
        let params = Params {
            keys: false,
            trail: true,
            zoom_scale: 2.2,
            trim_start_ms: 1200.0,
            trim_end_ms: Some(5000.0),
            regions: Some(Vec::new()),
            ..Params::default()
        };
        params.save_template(&path).unwrap();
        let template = Params::load_template(&path).unwrap();
        assert!(!template.keys && template.trail);
        assert_eq!(template.zoom_scale, 2.2);
        assert_eq!((template.trim_start_ms, template.trim_end_ms, template.regions.is_none()), (0.0, None, true));
        assert_eq!(template, params.as_template());
        std::fs::write(&path, "broken").unwrap();
        assert!(Params::load_template(&path).is_none());
    }

    #[test]
    fn output_name_avoids_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("录屏.mp4");
        assert_eq!(available_path(&video).file_name().unwrap(), "录屏-polished.mp4");
        std::fs::write(dir.path().join("录屏-polished.mp4"), b"").unwrap();
        assert_eq!(available_path(&video).file_name().unwrap(), "录屏-polished (2).mp4");
    }

    #[test]
    fn missing_track_explains_how_to_record_one() {
        let dir = tempfile::tempdir().unwrap();
        let error = export(&dir.path().join("a.mp4"), &Params::default(), EncodingPreference::Auto, &AtomicBool::new(false), |_| {})
            .unwrap_err();
        assert!(error.contains("美化录制"));
    }

    /// 用录制编码器生成带声音的测试视频与光标轨道（含两次点击）。
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    fn sample_recording(dir: &Path, size: (u32, u32), fps: u32, seconds: u32) -> PathBuf {
        use crate::recording::cursor_track::{CursorShape, RawSample, BUTTON_LEFT};
        let video = dir.join("录屏.mp4");
        let mut config = RecorderConfig::for_region(Rect { x: 0, y: 0, width: size.0, height: size.1 });
        config.fps = fps;
        let mut encoder = encoder::create(&video, size.0, size.1, fps, config.target_bitrate(), config.target_quality(), EncodingPreference::Auto, OutputFormat::Mp4, true).unwrap();
        let frames = i64::from(fps * seconds);
        let step = 10_000_000 / i64::from(fps);
        let mut image = BgraImage::new(size.0, size.1);
        for i in 0..frames {
            for (n, pixel) in image.data.chunks_exact_mut(4).enumerate() {
                let x = (n as u32 % size.0) as i64;
                let v = ((x + i * 4) % 256) as u8;
                pixel.copy_from_slice(&[v, 255 - v, 128, 255]);
            }
            encoder.push(&image, i * step).unwrap();
            // 每帧配一段 PCM，保持音轨连续。
            let (start, count) = (sample_time_frames(i, fps), sample_time_frames(i + 1, fps) - sample_time_frames(i, fps));
            let samples = vec![0i16; count as usize * CHANNELS];
            encoder.push_audio(&AudioPacket { pts: sample_time(start), duration: sample_time(start + count) - sample_time(start), samples }).unwrap();
        }
        encoder.finish(frames * step).unwrap();
        drop(encoder);
        let ms = |t: i64| t * 10_000;
        let raw = |t, x, y, buttons| RawSample { source_time: ms(t), x, y, buttons, shape: 0 };
        let samples = [
            raw(0, 10, 10, 0),
            raw(500, 60, 40, 0),
            raw(600, 60, 40, BUTTON_LEFT),
            raw(650, 60, 40, 0),
            raw(1200, 200, 150, 0),
            raw(1300, 200, 150, BUTTON_LEFT),
            raw(1350, 200, 150, 0),
            // 真实轨道每 100 ms 至少一条心跳，一直记到停止录制。
            raw(i64::from(seconds) * 1000 - 20, 200, 150, 0),
        ];
        let arrow = CursorShape { width: 8, height: 8, hotspot: (0, 0), rgba: [255, 255, 255, 255].repeat(64) };
        Track::build(&samples, vec![arrow], size, (0, 0), Some).write(&sidecar::write_path(&video, sidecar::Kind::Cursor).unwrap()).unwrap();
        video
    }

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    fn sample_time_frames(frame: i64, fps: u32) -> i64 {
        frame * i64::from(crate::recording::audio::RATE) / i64::from(fps)
    }

    #[cfg(windows)]
    #[test]
    fn exports_polished_video_with_same_frames_and_audio() {
        let dir = tempfile::tempdir().unwrap();
        let video = sample_recording(dir.path(), (320, 240), 30, 2);
        let mut last = 0.0;
        let output = export(&video, &Params::default(), EncodingPreference::Auto, &AtomicBool::new(false), |p| {
            assert!(p >= last, "进度只增不减");
            last = p;
        })
        .unwrap();
        assert_eq!(output.file_name().unwrap(), "录屏-polished.mp4");
        assert_eq!(last, 1.0);
        let leftovers: Vec<_> = std::fs::read_dir(dir.path()).unwrap().filter_map(|e| e.ok()).filter(|e| e.file_name().to_string_lossy().contains("partial")).collect();
        assert!(leftovers.is_empty(), "不留临时文件");
        let mut decoder = Decoder::open(&output, (320, 240)).unwrap();
        assert!(decoder.has_audio());
        let (mut frames, mut audio) = (0, 0usize);
        while let Some(packet) = decoder.next().unwrap() {
            match packet {
                Packet::Video { image, .. } => {
                    assert_eq!(image.dimensions(), (320, 240));
                    frames += 1;
                }
                Packet::Audio { samples } => audio += samples.len(),
                Packet::Nv12 { .. } | Packet::Shared { .. } => panic!("默认解码只返回 BGRA"),
            }
        }
        assert!((58..=61).contains(&frames), "帧数与原片一致：{frames}");
        let seconds = audio as f64 / CHANNELS as f64 / f64::from(crate::recording::audio::RATE);
        assert!((seconds - 2.0).abs() < 0.1, "音频时长与原片一致：{seconds}");
    }

    #[cfg(windows)]
    #[test]
    fn playback_streams_scaled_frames_in_order_and_stops_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let video = sample_recording(dir.path(), (1280, 720), 30, 2);
        let playback = playback::Playback::start(&video, &Params::default(), 500.0, 1500.0);
        let started = std::time::Instant::now();
        let mut times = Vec::new();
        loop {
            match playback.next(std::time::Duration::from_secs(10)) {
                playback::Poll::Frame(at, image) => {
                    assert_eq!(image.width, playback::MAX_WIDTH, "播放画面限宽");
                    times.push(at);
                }
                playback::Poll::Failed(error) => panic!("{error}"),
                playback::Poll::Waiting => panic!("等待超时"),
                playback::Poll::Finished => break,
            }
        }
        assert!(times.windows(2).all(|w| w[0] < w[1]), "按时间顺序");
        assert!(times.first().is_some_and(|t| (*t - 500.0).abs() < 50.0) && times.iter().all(|t| *t < 1500.0));
        // 1 秒内容按真实时间节奏播放（调试版绘制慢时会跳帧，但不会比实时快）。
        assert!(started.elapsed() >= std::time::Duration::from_millis(900));
        // 中途丢弃立即停止。
        let early = playback::Playback::start(&video, &Params::default(), 0.0, 2000.0);
        let _ = early.next(std::time::Duration::from_secs(10));
        drop(early);
    }

    #[test]
    fn trim_keeps_a_valid_range() {
        let params = |start, end| Params { trim_start_ms: start, trim_end_ms: end, ..Params::default() };
        assert_eq!(params(0.0, None).trim(10_000.0), (0.0, 10_000.0));
        assert_eq!(params(1000.0, Some(8000.0)).trim(10_000.0), (1000.0, 8000.0));
        assert_eq!(params(1000.0, Some(1200.0)).trim(10_000.0), (1000.0, 10_000.0), "过短的结尾裁剪忽略");
        assert_eq!(params(99_000.0, None).trim(10_000.0), (9500.0, 10_000.0), "开头不能越过结尾");
    }

    #[cfg(windows)]
    #[test]
    fn trimmed_export_keeps_only_the_chosen_span_with_audio() {
        let dir = tempfile::tempdir().unwrap();
        let video = sample_recording(dir.path(), (160, 120), 30, 3);
        let params = Params { trim_start_ms: 500.0, trim_end_ms: Some(2000.0), ..Params::default() };
        let output = export(&video, &params, EncodingPreference::Auto, &AtomicBool::new(false), |_| {}).unwrap();
        let mut decoder = Decoder::open(&output, (160, 120)).unwrap();
        let (mut frames, mut first, mut audio) = (0, None, 0usize);
        while let Some(packet) = decoder.next().unwrap() {
            match packet {
                Packet::Video { pts, .. } => {
                    first.get_or_insert(pts);
                    frames += 1;
                }
                Packet::Audio { samples } => audio += samples.len(),
                Packet::Nv12 { .. } | Packet::Shared { .. } => panic!("默认解码只返回 BGRA"),
            }
        }
        assert!((44..=46).contains(&frames), "1.5 秒 × 30 帧：{frames}");
        assert!(first.unwrap() < 400_000, "从 0 附近开始：{first:?}");
        let seconds = audio as f64 / CHANNELS as f64 / f64::from(crate::recording::audio::RATE);
        assert!((seconds - 1.5).abs() < 0.1, "音频随画面裁剪：{seconds}");
    }

    #[cfg(windows)]
    #[test]
    fn cancel_stops_and_leaves_no_output() {
        let dir = tempfile::tempdir().unwrap();
        let video = sample_recording(dir.path(), (160, 120), 30, 1);
        let cancel = AtomicBool::new(true);
        assert!(export(&video, &Params::default(), EncodingPreference::Auto, &cancel, |_| {}).is_err());
        let names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        // 轨道在应用数据目录，保存目录里只剩原片。
        assert_eq!(names, ["录屏.mp4"], "只剩原片：{names:?}");
        sidecar::remove(&video);
    }

    /// 性能：1080p60 导出速度（`cargo test --release -- --ignored polish_speed --nocapture`）。
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn polish_speed_1080p60() {
        let dir = tempfile::tempdir().unwrap();
        let video = sample_recording(dir.path(), (1920, 1080), 60, 5);
        let started = std::time::Instant::now();
        export(&video, &Params::default(), EncodingPreference::Auto, &AtomicBool::new(false), |_| {}).unwrap();
        let elapsed = started.elapsed().as_secs_f64();
        println!("5 s of 1080p60 exported in {elapsed:.2} s ({:.1}x realtime)", 5.0 / elapsed);
        // 分解：只解码、只合成各需多久。
        let started = std::time::Instant::now();
        let mut decoder = Decoder::open(&video, (1920, 1080)).unwrap();
        let mut frames = Vec::new();
        while let Some(packet) = decoder.next().unwrap() {
            if let Packet::Video { image, .. } = packet {
                if frames.len() < 30 {
                    frames.push(image);
                }
            }
        }
        println!("decode only: {:.2} s", started.elapsed().as_secs_f64());
        let composer = compose::Composer::new((1920, 1080), &Params::default());
        let mut out = BgraImage::new(1920, 1080);
        let view = camera::View { center: (900.0, 500.0), scale: 1.7 };
        let started = std::time::Instant::now();
        for frame in &frames {
            composer.render(frame, &view, &mut out);
        }
        println!("compose: {:.1} ms/frame", started.elapsed().as_secs_f64() * 1000.0 / frames.len() as f64);
    }

    /// 性能矩阵：1080p / 2K / 4K × 30 / 60 / 120 帧，CPU 与 GPU 合成各导出一次 3 秒录像，打印分阶段每帧耗时
    /// （`cargo test --release -p snap-core polish_matrix -- --ignored --nocapture --test-threads=1`）。
    /// 4K120 是压力项，不设通过线；生成样片或编码器不支持该规格时打印原因后继续。
    /// 硬件解码直接给出的 NV12 在 CPU 上转换后，与软件解码的 BGRA 一致（H.264 解码按标准逐位确定）。
    #[cfg(windows)]
    #[test]
    fn hardware_nv12_decoding_matches_software_decoding() {
        let dir = tempfile::tempdir().unwrap();
        let video = sample_recording(dir.path(), (320, 240), 30, 1);
        let mut software = Decoder::open(&video, (320, 240)).unwrap();
        let mut hardware = Decoder::open_with(&video, (320, 240), DecodeOptions { hardware: true, nv12: true, ..DecodeOptions::default() }).unwrap();
        if !hardware.hardware() {
            eprintln!("没有可用的 D3D11 硬件解码，只检查软件解码的 NV12 输出");
        }
        let mut compared = 0;
        while compared < 10 {
            let expected = loop {
                match software.next().unwrap() {
                    Some(Packet::Video { pts, image }) => break Some((pts, image)),
                    Some(_) => continue,
                    None => break None,
                }
            };
            let actual = loop {
                match hardware.next().unwrap() {
                    Some(Packet::Nv12 { pts, frame }) => break Some((pts, frame)),
                    Some(Packet::Video { .. } | Packet::Shared { .. }) => panic!("只要求 NV12 时不应返回 BGRA 或共享帧"),
                    Some(Packet::Audio { .. }) => continue,
                    None => break None,
                }
            };
            let (Some((pts, image)), Some((nv12_pts, frame))) = (expected, actual) else { break };
            assert_eq!(pts, nv12_pts);
            let converted = frame.to_bgra().unwrap();
            assert_eq!(converted.dimensions(), image.dimensions());
            let max = image.data.iter().zip(&converted.data).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert!(max <= 2, "第 {compared} 帧硬件与软件解码最大差 {max}");
            compared += 1;
        }
        assert!(compared >= 10, "只比较了 {compared} 帧");
    }

    /// 零拷贝：显存里的共享帧直接合成，结果与同一帧回读成 NV12 再上传逐字节一致；
    /// 解码帧数超过共享纹理池的张数，确认用完的纹理会回到池里（否则解码线程会卡住）。
    #[cfg(windows)]
    #[test]
    fn shared_decoder_frames_compose_like_uploaded_frames() {
        let Ok(context) = snap_gpu::Context::new(snap_gpu::ContextOptions::default()) else {
            eprintln!("跳过：没有硬件 GPU");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let video = sample_recording(dir.path(), (320, 240), 30, 1);
        let options = DecodeOptions { hardware: true, nv12: true, gpu_adapter: gpu::adapter_luid(&context), ..DecodeOptions::default() };
        let mut decoder = Decoder::open_with(&video, (320, 240), options).unwrap();
        let Some(handles) = decoder.shared_handles() else {
            eprintln!("跳过：这块显卡不能共享解码画面");
            return;
        };
        let params = Params::default();
        let composer = compose::Composer::fit(params.canvas((320, 240)), (320, 240), &params);
        let mut frames = gpu::GpuFrames::new(context.clone(), &composer, (320, 240)).unwrap();
        frames.import_shared(&handles).unwrap();
        let mut uploaded = gpu::GpuFrames::new(context, &composer, (320, 240)).unwrap();
        let plan = Plan {
            views: vec![camera::View { center: (150.0, 110.0), scale: 1.4 }],
            spotlight: None,
            marks: Vec::new(),
            cursor: None,
            keys: None,
        };
        let mut compared = 0;
        while let Some(packet) = decoder.next().unwrap() {
            let Packet::Shared { frame, .. } = packet else { continue };
            let nv12 = frame.read_nv12().unwrap();
            let (mut zero_copy, mut expected) = (Vec::new(), Vec::new());
            // 共享帧要等 GPU 读完（finish）才能释放，和导出时一样。
            let source = SourceFrame::Shared(frame);
            frames.submit(&[], &plan, &source, snap_gpu::Output::Bgra).unwrap();
            frames.finish(&mut zero_copy).unwrap();
            drop(source);
            uploaded.submit(&[], &plan, &SourceFrame::Nv12(nv12), snap_gpu::Output::Bgra).unwrap();
            uploaded.finish(&mut expected).unwrap();
            assert!(zero_copy == expected, "第 {compared} 帧零拷贝合成与上传路径不一致");
            compared += 1;
        }
        assert!(compared >= 25, "共享帧数 {compared}，应超过纹理池张数且接近 30");
    }

    /// macOS 零拷贝解码：IOSurface 上的解码帧与复制到内存的同一帧合成结果一致。
    #[cfg(target_os = "macos")]
    #[test]
    fn iosurface_decoder_frames_compose_like_uploaded_frames() {
        let Ok(context) = snap_gpu::Context::new(snap_gpu::ContextOptions::default()) else {
            eprintln!("跳过：没有硬件 GPU");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let video = sample_recording(dir.path(), (320, 240), 30, 1);
        let params = Params::default();
        let composer = compose::Composer::fit(params.canvas((320, 240)), (320, 240), &params);
        let mut frames = gpu::GpuFrames::new(context, &composer, (320, 240)).unwrap();
        if !frames.supports_iosurface() {
            eprintln!("跳过：显卡不是统一内存");
            return;
        }
        let mut decoder = Decoder::open_with(&video, (320, 240), DecodeOptions { iosurface: true, ..DecodeOptions::default() }).unwrap();
        let plan = Plan {
            views: vec![camera::View { center: (150.0, 110.0), scale: 1.4 }],
            spotlight: None,
            marks: Vec::new(),
            cursor: None,
            keys: None,
        };
        let mut compared = 0;
        while let Some(packet) = decoder.next().unwrap() {
            let Packet::Shared { frame, .. } = packet else { continue };
            let image = frame.read_bgra().unwrap();
            let (mut zero_copy, mut expected) = (Vec::new(), Vec::new());
            let source = SourceFrame::Shared(frame);
            frames.submit(&[], &plan, &source, snap_gpu::Output::Bgra).unwrap();
            frames.finish(&mut zero_copy).unwrap();
            drop(source);
            frames.submit(&[], &plan, &SourceFrame::Bgra(image), snap_gpu::Output::Bgra).unwrap();
            frames.finish(&mut expected).unwrap();
            assert!(zero_copy == expected, "第 {compared} 帧零拷贝合成与上传路径不一致");
            compared += 1;
        }
        assert!(compared >= 25, "共享帧数 {compared}");
    }

    /// Linux 零拷贝解码：DMA-BUF 解码帧与映射到内存的同一帧合成结果一致。需要能导出 DMA-BUF 的硬件解码器
    /// （GStreamer 1.24 起的 va 插件）与支持 DMA-BUF 导入的 Vulkan 驱动，否则跳过。
    #[cfg(target_os = "linux")]
    #[test]
    fn dmabuf_decoder_frames_compose_like_uploaded_frames() {
        let options = snap_gpu::ContextOptions { dmabuf: true, ..snap_gpu::ContextOptions::default() };
        let Ok(context) = snap_gpu::Context::new(options) else {
            eprintln!("跳过：没有硬件 GPU");
            return;
        };
        if !context.supports_dmabuf() {
            eprintln!("跳过：Vulkan 驱动不能导入 DMA-BUF");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let video = sample_recording(dir.path(), (320, 240), 30, 1);
        let params = Params::default();
        let composer = compose::Composer::fit(params.canvas((320, 240)), (320, 240), &params);
        let mut frames = gpu::GpuFrames::new(context, &composer, (320, 240)).unwrap();
        let mut decoder = Decoder::open_with(&video, (320, 240), DecodeOptions { dmabuf: true, ..DecodeOptions::default() }).unwrap();
        let plan = Plan {
            views: vec![camera::View { center: (150.0, 110.0), scale: 1.4 }],
            spotlight: None,
            marks: Vec::new(),
            cursor: None,
            keys: None,
        };
        let mut compared = 0;
        while let Some(packet) = decoder.next().unwrap() {
            let Packet::Shared { frame, .. } = packet else { continue };
            let image = frame.read_bgra().unwrap();
            let (mut zero_copy, mut expected) = (Vec::new(), Vec::new());
            let source = SourceFrame::Shared(frame);
            frames.submit(&[], &plan, &source, snap_gpu::Output::Bgra).unwrap();
            frames.finish(&mut zero_copy).unwrap();
            drop(source);
            frames.submit(&[], &plan, &SourceFrame::Bgra(image), snap_gpu::Output::Bgra).unwrap();
            frames.finish(&mut expected).unwrap();
            assert!(zero_copy == expected, "第 {compared} 帧零拷贝合成与上传路径不一致");
            compared += 1;
        }
        if compared == 0 {
            eprintln!("跳过：解码器没有导出 DMA-BUF");
        }
    }

    /// 零拷贝编码的导出与 CPU 导出逐帧接近（两次有损编码，允许小误差），帧数一致。
    #[cfg(windows)]
    #[test]
    fn zero_copy_encoded_export_matches_the_cpu_export() {
        let dir = tempfile::tempdir().unwrap();
        let video = sample_recording(dir.path(), (320, 240), 30, 1);
        let export = |backend| export_with(&video, &Params::default(), EncodingPreference::Auto, &AtomicBool::new(false), |_| {}, backend).unwrap();
        let (gpu_output, report) = export(Backend::Auto);
        if !report.zero_copy_encode {
            eprintln!("提示：这台机器没有用零拷贝编码（{:?}），仍比较导出结果", report.fallback);
        }
        let (cpu_output, _) = export(Backend::Cpu);
        let frames = |path: &Path| {
            let mut decoder = Decoder::open(path, report.canvas).unwrap();
            let mut images = Vec::new();
            while let Some(packet) = decoder.next().unwrap() {
                if let Packet::Video { image, .. } = packet {
                    images.push(image);
                }
            }
            images
        };
        let (gpu, cpu) = (frames(&gpu_output), frames(&cpu_output));
        assert_eq!(gpu.len(), cpu.len(), "帧数一致");
        assert!(gpu.len() >= 28, "帧数 {}", gpu.len());
        for (i, (a, b)) in gpu.iter().zip(&cpu).enumerate() {
            let total: u64 = a.data.iter().zip(&b.data).map(|(x, y)| u64::from(x.abs_diff(*y))).sum();
            let mean = total as f64 / a.data.len() as f64;
            assert!(mean < 3.0, "第 {i} 帧平均误差 {mean:.2}");
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore]
    fn polish_matrix_benchmark() {
        for (name, size) in [("1080p", (1920, 1080)), ("2K", (2560, 1440)), ("4K", (3840, 2160))] {
            for fps in [30, 60, 120] {
                let dir = tempfile::tempdir().unwrap();
                let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sample_recording(dir.path(), size, fps, 3)));
                let Ok(video) = made else {
                    println!("{name}@{fps}: 无法生成样片（编码器不支持该规格）");
                    continue;
                };
                for backend in [Backend::Cpu, Backend::Auto] {
                    match export_with(&video, &Params::default(), EncodingPreference::Auto, &AtomicBool::new(false), |_| {}, backend) {
                        Ok((output, r)) => {
                            let speed = r.frames as f64 / f64::from(r.fps.max(1)) * 1000.0 / r.elapsed_millis.max(1.0);
                            println!(
                                "{name}@{fps} {:<4} {:<2} {speed:>5.2}x realtime | decode {:>5.2} compose {:>6.2} (gpu wait {:>5.2}) convert {:>5.2} encode {:>5.2} ms/frame | uploads {:.1} readbacks {:.1} cpu copies {:.1} /frame | peak {:.0} MB | {} {}",
                                if r.gpu_frames > 0 { "gpu" } else { "cpu" },
                                if r.zero_copy { "zc" } else if r.hardware_decode { "hw" } else { "sw" },
                                if r.decoded_frames == 0 { 0.0 } else { r.decode_millis / r.decoded_frames as f64 },
                                r.per_frame(r.compose_millis),
                                if r.gpu_frames == 0 { 0.0 } else { r.gpu_wait_millis / r.gpu_frames as f64 },
                                r.per_frame(r.convert_millis),
                                r.per_frame(r.encode_millis - r.convert_millis),
                                stats::CopySnapshot::per_frame(r.copies.gpu_uploads, r.frames),
                                stats::CopySnapshot::per_frame(r.copies.gpu_readbacks, r.frames),
                                stats::CopySnapshot::per_frame(r.copies.cpu_copies, r.frames),
                                r.peak_memory_bytes as f64 / 1_048_576.0,
                                r.adapter.as_deref().unwrap_or(""),
                                r.fallback.as_deref().unwrap_or(""),
                            );
                            let _ = std::fs::remove_file(output);
                        }
                        Err(error) => println!("{name}@{fps} {backend:?}: 导出失败：{error}"),
                    }
                }
            }
        }
    }

    /// 手动验证：导出 `SNAP_DESK_POLISH_VIDEO` 指定的录屏（`cargo test -- --ignored polish_file`）。
    #[test]
    #[ignore]
    fn polish_file_from_env() {
        let video = PathBuf::from(std::env::var("SNAP_DESK_POLISH_VIDEO").expect("设置 SNAP_DESK_POLISH_VIDEO"));
        for region in summary(&video, &Params::default()).unwrap().regions {
            println!("zoom {:>6.0}–{:>6.0} ms at ({:.0}, {:.0}) × {:.2}", region.start_ms, region.end_ms, region.focus.0, region.focus.1, region.scale);
        }
        if std::env::var_os("SNAP_DESK_POLISH_REGIONS_ONLY").is_some() {
            return;
        }
        // 使用这段录像保存的参数（没有时为默认值），便于对比不同设置。
        let output = export(&video, &Params::load(&video), EncodingPreference::Auto, &AtomicBool::new(false), |_| {}).unwrap();
        println!("polished: {}", output.display());
    }

    #[cfg(windows)]
    #[test]
    fn scrubber_jumps_steps_forward_and_gives_up_on_newer_positions() {
        let dir = tempfile::tempdir().unwrap();
        let video = sample_recording(dir.path(), (320, 240), 30, 2);
        let params = Params::default();
        let mut scrubber = Scrubber::open(&video).unwrap();
        let near = |at: f64, target: f64| (at - target).abs() <= 1000.0 / 30.0;
        // 往回跳：重新定位，落到的关键帧先作为过渡画面交出。
        let (at, image) = scrubber.frame(&params, 1500.0, |_, _| {}, || false).unwrap().unwrap();
        assert!(near(at, 1500.0) && image.width == 320, "{at}");
        let mut interim = Vec::new();
        let (at, _) = scrubber.frame(&params, 600.0, |at, _| interim.push(at), || false).unwrap().unwrap();
        assert!(near(at, 600.0), "{at}");
        assert!(interim.iter().all(|t| *t < 600.0), "过渡画面早于目标：{interim:?}");
        // 小步往后：接着解码，不再出过渡画面。
        let mut interim = Vec::new();
        let (at, _) = scrubber.frame(&params, 700.0, |at, _| interim.push(at), || false).unwrap().unwrap();
        assert!(near(at, 700.0) && interim.is_empty(), "{at} {interim:?}");
        // 有新位置时放弃。
        assert!(scrubber.frame(&params, 1900.0, |_, _| {}, || true).unwrap().is_none());
        // 越过结尾时给最后一帧。
        let (at, _) = scrubber.frame(&params, 60_000.0, |_, _| {}, || false).unwrap().unwrap();
        assert!(at > 1900.0, "{at}");
    }

    /// 手动验证拖动取帧耗时（Release）：`SNAP_DESK_POLISH_VIDEO=<录屏> cargo test --release -p snap-core scrub_timing -- --ignored --nocapture`。
    #[test]
    #[ignore]
    fn scrub_timing_from_env() {
        let video = PathBuf::from(std::env::var("SNAP_DESK_POLISH_VIDEO").expect("设置 SNAP_DESK_POLISH_VIDEO"));
        let params = Params::load(&video);
        let duration = summary(&video, &params).unwrap().duration_ms;
        let mut scrubber = Scrubber::open(&video).unwrap();
        let mut times = Vec::new();
        for i in 0..20 {
            let t = duration * f64::from(i) / 20.0;
            let started = std::time::Instant::now();
            scrubber.frame(&params, t, |_, _| {}, || false).unwrap();
            times.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        let started = std::time::Instant::now();
        preview(&video, &params, duration / 2.0).unwrap();
        // 拖动常见的小步前进：每次往后 1/30 秒。
        let mut forward = Vec::new();
        for i in 0..20 {
            let started = std::time::Instant::now();
            scrubber.frame(&params, duration / 2.0 + f64::from(i) * 33.0, |_, _| {}, || false).unwrap();
            forward.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        println!("scrub jump ms: {:?}", times.iter().map(|t| t.round()).collect::<Vec<_>>());
        println!("scrub forward ms: {:?}", forward.iter().map(|t| t.round()).collect::<Vec<_>>());
        println!("full preview ms: {:.0}", started.elapsed().as_secs_f64() * 1000.0);
    }

    #[test]
    fn canvas_follows_aspect_ratio_and_caps_gif_width() {
        let source = (1047, 642);
        assert_eq!(Params::default().canvas(source), (1048, 642), "原始比例，取偶数");
        let wide = Params { aspect: Aspect::Wide, ..Params::default() };
        assert_eq!(wide.canvas(source), (1142, 642), "按高度扩宽到 16:9");
        let portrait = Params { aspect: Aspect::Portrait, ..Params::default() };
        assert_eq!(portrait.canvas(source), (1048, 1862), "按宽度加高到 9:16");
        let gif = Params { format: Format::Gif, ..Params::default() };
        let (w, h) = gif.canvas((1920, 1080));
        assert_eq!((w, h), (960, 540));
    }

    #[cfg(windows)]
    #[test]
    fn exports_gif_at_the_chosen_frame_rate() {
        let dir = tempfile::tempdir().unwrap();
        let video = sample_recording(dir.path(), (320, 240), 30, 2);
        let params = Params { format: Format::Gif, gif_fps: 10, aspect: Aspect::Square, ..Params::default() };
        let output = export(&video, &params, EncodingPreference::Auto, &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(output.file_name().unwrap(), "录屏-polished.gif");
        let decoder = image::codecs::gif::GifDecoder::new(std::io::BufReader::new(std::fs::File::open(&output).unwrap())).unwrap();
        use image::AnimationDecoder;
        let frames = decoder.into_frames().collect_frames().unwrap();
        assert!((19..=21).contains(&frames.len()), "2 秒 × 10 帧：{}", frames.len());
        assert_eq!(frames[0].buffer().dimensions(), (320, 320), "1:1 画布");
    }

    #[test]
    fn shutter_samples_only_when_the_camera_moves() {
        let size = (1000.0, 500.0);
        let still = camera::View { center: (500.0, 250.0), scale: 2.0 };
        assert_eq!(shutter_views(still, still, size, 1000.0), vec![still]);
        let moved = camera::View { center: (540.0, 250.0), ..still };
        let views = shutter_views(still, moved, size, 1000.0);
        // 视野左移 40 px，输出放大 2×，半帧快门 → 40 px 位移，8 个采样（上限）。
        assert_eq!(views.len(), BLUR_SAMPLES);
        assert_eq!(views[0].center.0, 520.0, "从中点开始");
        assert_eq!(*views.last().unwrap(), moved, "到本帧结束");
    }

    #[test]
    fn params_round_trip_and_are_sanitized() {
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("录屏.mp4");
        assert_eq!(Params::load(&video), Params::default(), "没有文件时用默认值");
        // 旧版写在视频旁的参数：能读取，保存后迁走。
        let legacy = dir.path().join("录屏.polish.json");
        std::fs::write(&legacy, r#"{"zoomScale": 2.0}"#).unwrap();
        assert_eq!(Params::load(&video).zoom_scale, 2.0);
        let edited = vec![zoom::Region { start_ms: 100.0, end_ms: 900.0, focus: (10.0, 20.0), scale: 2.5, auto: false }];
        let custom = Params { zoom_scale: 2.5, background: Background::Solid([1, 2, 3]), ripple: false, regions: Some(edited), ..Params::default() };
        custom.save(&video).unwrap();
        assert!(!legacy.exists(), "保存后旧文件删除");
        assert_eq!(Params::load(&video), custom);
        std::fs::write(Params::path(&video), r#"{"padding": 9.0, "cursorScale": -1}"#).unwrap();
        let clamped = Params::load(&video);
        assert_eq!((clamped.padding, clamped.cursor_scale), (0.25, 0.5));
        std::fs::write(Params::path(&video), b"not json").unwrap();
        assert_eq!(Params::load(&video), Params::default(), "损坏时用默认值");
        sidecar::remove(&video);
    }

    /// 预览与导出共用绘制：同一时刻的预览帧与成品解码出的帧只差编码损失。
    #[cfg(windows)]
    #[test]
    fn preview_matches_exported_frame_and_summary_lists_regions() {
        let dir = tempfile::tempdir().unwrap();
        // 录制区域太小（短边 ≤ 480）时不自动缩放，这里用 960×720 才有缩放片段。
        let video = sample_recording(dir.path(), (960, 720), 30, 2);
        let params = Params::default();
        let summary = summary(&video, &params).unwrap();
        assert!((summary.duration_ms - 2000.0).abs() < 50.0, "{}", summary.duration_ms);
        assert_eq!(summary.regions.len(), 1, "两次点击间隔 0.7 秒，合成一段");
        let target = 1300.0;
        let preview = preview(&video, &params, target).unwrap();
        assert_eq!(preview.dimensions(), (960, 720));
        let output = export(&video, &params, EncodingPreference::Auto, &AtomicBool::new(false), |_| {}).unwrap();
        let mut decoder = Decoder::open(&output, (960, 720)).unwrap();
        let exported = loop {
            match decoder.next().unwrap() {
                Some(Packet::Video { pts, image }) if pts as f64 / 10_000.0 + 1000.0 / 60.0 >= target => break image,
                Some(_) => {}
                None => panic!("成品没有目标时刻的帧"),
            }
        };
        let diff: u64 = preview.data.iter().zip(&exported.data).map(|(a, b)| u64::from(a.abs_diff(*b))).sum();
        let mean = diff as f64 / preview.data.len() as f64;
        assert!(mean < 6.0, "预览与成品差异过大：{mean}");
        // 越过结尾时返回最后一帧，不报错。
        assert!(super::preview(&video, &params, 60_000.0).is_ok());
    }

    /// 按键文件：美化窗口能读到录制时的位置，预览把提示画在成品角落，关闭后不画。
    #[cfg(windows)]
    #[test]
    fn recorded_keys_draw_in_the_output_corner_and_can_be_hidden() {
        let dir = tempfile::tempdir().unwrap();
        let video = sample_recording(dir.path(), (320, 240), 30, 1);
        assert_eq!(recorded_input(&video), None, "没有输入文件");
        let raw = input_track::Collected { keys: vec![(1_000_000, "CTRL+S".into())], wheels: vec![(1_000_000, (100, 120), 120)] };
        InputTrack::build(&raw, KeyPosition::BottomRight, (320, 240), (0, 0), Some).write(&sidecar::write_path(&video, sidecar::Kind::Input).unwrap()).unwrap();
        assert_eq!(recorded_input(&video).map(|input| input.position), Some(KeyPosition::BottomRight));
        let params = Params { zoom: false, padding: 0.0, effect_duration_ms: 800, ..Params::default() };
        let shown = preview(&video, &params, 500.0).unwrap();
        let hidden = preview(&video, &Params { keys: false, ..params.clone() }, 500.0).unwrap();
        let changed = |x: std::ops::Range<u32>, y: std::ops::Range<u32>| {
            y.clone().flat_map(|py| x.clone().map(move |px| (px, py))).filter(|&(px, py)| {
                let i = ((py * shown.width + px) * 4) as usize;
                shown.data[i..i + 3] != hidden.data[i..i + 3]
            }).count()
        };
        let (w, h) = shown.dimensions();
        assert!(changed(w / 2..w, h / 2..h) > 50, "右下角有提示");
        assert_eq!(changed(0..w / 2, 0..h / 2), 0, "其他位置不受影响");
        // 位置可改，按键过了停留时长后不再显示。
        let moved = preview(&video, &Params { key_position: Some(KeyPosition::TopLeft), ..params.clone() }, 500.0).unwrap();
        assert_ne!(moved.data[..moved.data.len() / 4], hidden.data[..hidden.data.len() / 4]);
        let later = preview(&video, &params, 950.0).unwrap();
        let after = preview(&video, &Params { keys: false, ..params.clone() }, 950.0).unwrap();
        assert_eq!(later.data, after.data);
        // 滚轮提示画在滚动处（画面左半边中部），移动尾迹画在光标走过的路径上。
        let plain = Params { keys: false, ripple: false, ..params };
        let base = preview(&video, &plain, 500.0).unwrap();
        let differs = |image: &BgraImage, x: std::ops::Range<u32>, y: std::ops::Range<u32>| {
            y.clone().flat_map(|py| x.clone().map(move |px| (px, py))).any(|(px, py)| {
                let i = ((py * image.width + px) * 4) as usize;
                image.data[i..i + 3] != base.data[i..i + 3]
            })
        };
        let wheel = preview(&video, &Params { wheel_hint: true, ..plain.clone() }, 500.0).unwrap();
        assert!(differs(&wheel, 80..120, 95..145), "滚轮箭头");
        assert!(!differs(&wheel, 200..320, 0..90), "别处不受影响");
        let trail = preview(&video, &Params { trail: true, ..plain.clone() }, 500.0).unwrap();
        assert!(differs(&trail, 0..w, 0..h), "移动尾迹");
        // 隐藏光标：光标附近（500 ms 时平滑后的位置在 (60, 40) 附近）不再画光标。
        let no_cursor = preview(&video, &Params { cursor: false, ..plain }, 500.0).unwrap();
        assert!(differs(&no_cursor, 20..90, 10..70), "光标被隐藏");
    }

    #[test]
    fn params_load_with_defaults_for_missing_fields() {
        let params: Params = serde_json::from_str(r#"{"zoomScale": 2.5, "background": {"solid": [1, 2, 3]}}"#).unwrap();
        assert_eq!(params.zoom_scale, 2.5);
        assert_eq!(params.background, Background::Solid([1, 2, 3]));
        assert!(params.zoom && params.shadow);
    }
}
