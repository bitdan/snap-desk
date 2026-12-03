//! 美化导出：读取美化录制的视频与光标轨道，重新合成为带自动缩放、重画光标和外框背景的新视频。
//!
//! 流程：解码一帧 → 光标轨道插值与平滑 → 镜头推进到该帧时间 → 合成（背景、阴影、圆角画面）→
//! 画光标与点击波纹 → 交给录制同款编码器。音频解码为 PCM 后按样本数连续重新封装。
//! 原片不改动；结果先写同目录临时文件，完成后才改名为 `原名-polished.mp4`，失败或取消时删除。
pub mod camera;
pub mod compose;
pub mod cursor;
pub mod zoom;

use super::{
    audio::{sample_time, AudioPacket, CHANNELS},
    config::{EncodingPreference, OutputFormat, RecorderConfig, RecordingQuality},
    cursor_track::{sidecar_path, Track},
    decoder::{Decoder, Packet},
    encoder,
    frame::BgraImage,
};
use crate::capture::Rect;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Background {
    /// [`compose::GRADIENTS`] 的下标。
    Gradient(usize),
    /// RGB。
    Solid([u8; 3]),
}

/// 美化参数；由美化窗口调整，随视频保存为 `原名.polish.json`（见 [`Params::load`]）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Params {
    pub zoom: bool,
    /// 自动缩放倍率上限。
    pub zoom_scale: f64,
    /// 放大时镜头跟随光标。
    pub follow: bool,
    pub background: Background,
    /// 留白占画布短边的比例（0–0.25）。
    pub padding: f64,
    /// 圆角占画布短边的比例（0–0.1）。
    pub radius: f64,
    pub shadow: bool,
    /// 光标相对原始大小的倍率。
    pub cursor_scale: f64,
    pub smooth: bool,
    pub bounce: bool,
    pub sway: bool,
    pub ripple: bool,
    /// 手动编辑过的缩放片段；None 表示按点击自动生成。
    pub regions: Option<Vec<zoom::Region>>,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            zoom: true,
            zoom_scale: 2.0,
            follow: true,
            background: Background::Gradient(0),
            padding: 0.06,
            radius: 0.015,
            shadow: true,
            cursor_scale: 1.5,
            smooth: true,
            bounce: true,
            sway: true,
            ripple: true,
            regions: None,
        }
    }
}

impl Params {
    /// 视频旁的参数文件：`录屏.mp4` → `录屏.polish.json`。
    pub fn path(video: &Path) -> PathBuf {
        video.with_extension("polish.json")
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
        std::fs::write(Self::path(video), bytes).map_err(|_| "无法保存美化参数。".to_string())
    }

    fn sanitized(self) -> Self {
        let finite = |v: f64, lo: f64, hi: f64, fallback: f64| if v.is_finite() { v.clamp(lo, hi) } else { fallback };
        let defaults = Self::default();
        Self {
            zoom_scale: finite(self.zoom_scale, 1.0, 4.0, defaults.zoom_scale),
            padding: finite(self.padding, 0.0, 0.25, defaults.padding),
            radius: finite(self.radius, 0.0, 0.1, defaults.radius),
            cursor_scale: finite(self.cursor_scale, 0.5, 4.0, defaults.cursor_scale),
            ..self
        }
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
            None => zoom::suggest(track, self.zoom_scale),
        }
    }
}

/// 逐帧绘制美化画面：镜头、光标平滑与倾斜都是按时间推进的状态，必须按时间顺序调用。
/// 导出与预览共用，保证预览与成品一致。
pub struct Renderer<'a> {
    params: Params,
    track: &'a Track,
    regions: Vec<zoom::Region>,
    composer: compose::Composer,
    sampler: cursor::Sampler<'a>,
    camera: camera::Camera,
    motion: cursor::Motion,
    source: (f64, f64),
}

/// 推进到某一时刻后的镜头与光标状态。
struct Moment {
    state: Option<cursor::Sample>,
    smoothed: (f64, f64),
    tilt: f64,
    view: camera::View,
}

impl<'a> Renderer<'a> {
    pub fn new(track: &'a Track, params: &Params) -> Self {
        let size = (track.width, track.height);
        let end = track.records.last().map_or(f64::MAX, |r| f64::from(r.t_ms));
        Self {
            params: params.clone(),
            track,
            regions: params.zoom_regions(track, end.max(1.0)),
            composer: compose::Composer::new(size, params),
            sampler: cursor::Sampler::new(track),
            camera: camera::Camera::new(size.0, size.1),
            motion: cursor::Motion::new(),
            source: (f64::from(size.0), f64::from(size.1)),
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
        let view = self.camera.advance(t_ms, &self.regions, state.map(|_| smoothed), self.params.follow);
        Moment { state, smoothed, tilt, view }
    }

    /// 只推进状态不绘制（预览跳到某一时刻前，按帧间隔追上镜头与光标）。
    pub fn skip_to(&mut self, t_ms: f64) {
        self.advance(t_ms);
    }

    /// 绘制 `t_ms` 时刻的一帧，`image` 为该时刻的录制画面。
    pub fn render(&mut self, t_ms: f64, image: &BgraImage) -> BgraImage {
        let Moment { state, smoothed, tilt, view } = self.advance(t_ms);
        let (source, composer, params) = (self.source, &self.composer, &self.params);
        let mut frame = BgraImage::new(self.track.width, self.track.height);
        composer.render(image, &view, &mut frame);
        let zoom = composer.layout.inner.2 / view.rect(source).2;
        if params.ripple {
            if let Some((since, at)) = self.sampler.last_press(t_ms) {
                let center = composer.layout.to_output(&view, source, at);
                composer.draw_ripple(&mut frame, center, since / cursor::RIPPLE_MS, 22.0 * zoom);
            }
        }
        // 光标移出录制画面（去点控制条、其他屏幕）时不画，不压在外框背景上。
        let inside = |s: &cursor::Sample| (0.0..source.0).contains(&s.position.0) && (0.0..source.1).contains(&s.position.1);
        if let Some(state) = state.filter(|s| !s.hidden && inside(s)) {
            if let Some(shape) = self.track.shapes.get(usize::from(state.shape)) {
                let press = self.sampler.last_press(t_ms).map(|(since, _)| since);
                let bounce = if params.bounce { press.map_or(1.0, cursor::bounce) } else { 1.0 };
                let at = composer.layout.to_output(&view, source, smoothed);
                composer.draw_cursor(&mut frame, shape, at, params.cursor_scale * zoom * bounce, tilt);
            }
        }
        frame
    }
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
    let mut renderer = Renderer::new(&track, params);
    let step = 1000.0 / f64::from(decoder.fps().unwrap_or(60));
    // 不能定位到结尾之后：夹到最后一帧。
    let end = decoder.duration().map_or(f64::MAX, |d| d as f64 / 10_000.0 - step);
    let target = t_ms.min(end).max(0.0);
    let mut t = 0.0;
    while t + step < target {
        renderer.skip_to(t);
        t += step;
    }
    decoder.seek((target * 10_000.0) as i64)?;
    // 定位落在目标之前的关键帧，向后解码到不早于目标前半帧的第一帧；越过结尾时用最后一帧。
    let mut last = None;
    while let Some(packet) = decoder.next()? {
        if let Packet::Video { pts, image } = packet {
            let at = pts as f64 / 10_000.0;
            if at + step / 2.0 >= target {
                return Ok(renderer.render(at, &image));
            }
            last = Some((at, image));
        }
    }
    let (at, image) = last.ok_or("录屏文件没有可用的视频帧。")?;
    Ok(renderer.render(at, &image))
}

fn read_track(video: &Path) -> Result<Track, String> {
    Track::read(&sidecar_path(video)).map_err(|_| "这段录像没有光标轨道，请开启“美化录制”后重新录制。".to_string())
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
    Audio(AudioPacket),
}

/// 美化导出 `video`，返回成品路径。`progress` 收到 0–1 的进度；`cancel` 置位后尽快停止并清理。
///
/// 解码、合成、编码分三个线程流水线进行，彼此之间各有两三帧的有界队列：最慢的一段决定整体速度，
/// 内存占用恒定。解码器与编码器的 COM 对象各自只在创建它们的线程上使用。
pub fn export(
    video: &Path,
    params: &Params,
    preference: EncodingPreference,
    cancel: &AtomicBool,
    mut progress: impl FnMut(f64),
) -> Result<PathBuf, String> {
    let track = read_track(video)?;
    let size = (track.width, track.height);
    let output = available_path(video);
    let partial_path = output.with_file_name(format!(
        ".{}.{}.partial.mp4",
        output.file_stem().and_then(|s| s.to_str()).unwrap_or("polished"),
        std::process::id()
    ));
    let mut partial = Partial(Some(partial_path.clone()));
    let (meta_tx, meta_rx) = std::sync::mpsc::sync_channel::<Result<(u32, Option<i64>, bool), String>>(1);
    let (packet_tx, packet_rx) = std::sync::mpsc::sync_channel::<Result<Packet, String>>(3);
    let (job_tx, job_rx) = std::sync::mpsc::sync_channel::<Job>(2);
    let (encoder_meta_tx, encoder_meta_rx) = std::sync::mpsc::sync_channel::<(u32, bool)>(1);
    let result = std::thread::scope(|scope| -> Result<(), String> {
        // 解码线程：先报告帧率、时长与是否有音轨，再逐段送出数据；接收端放弃时结束。
        scope.spawn(move || {
            let mut decoder = match Decoder::open(video, size) {
                Ok(decoder) => decoder,
                Err(error) => {
                    let _ = meta_tx.send(Err(error));
                    return;
                }
            };
            if meta_tx.send(Ok((decoder.fps().unwrap_or(60), decoder.duration(), decoder.has_audio()))).is_err() {
                return;
            }
            while let Some(next) = decoder.next().transpose() {
                let failed = next.is_err();
                if packet_tx.send(next).is_err() || failed {
                    return;
                }
            }
        });
        // 编码线程：收到帧率与音轨信息后创建编码器，按顺序写入；返回封装结果。
        let target = partial_path.as_path();
        let encoding = scope.spawn(move || -> Result<(), String> {
            let Ok((fps, audio)) = encoder_meta_rx.recv() else {
                return Ok(());
            };
            let mut config = RecorderConfig::for_region(Rect { x: 0, y: 0, width: size.0, height: size.1 });
            config.fps = fps;
            // 重新编码会再损失一次画质，按“高”档码率输出。
            config.quality = RecordingQuality::High;
            let create = |preference| {
                encoder::create(target, size.0, size.1, fps, config.target_bitrate(), preference, OutputFormat::Mp4, audio)
            };
            let mut encoder = match create(preference) {
                Err(_) if preference == EncodingPreference::Auto => create(EncodingPreference::Software)?,
                result => result?,
            };
            let frame_duration = 10_000_000 / i64::from(fps.max(1));
            let mut end = 0i64;
            for job in job_rx {
                match job {
                    Job::Video { pts, image } => {
                        encoder.push(&image, pts)?;
                        end = end.max(pts + frame_duration);
                    }
                    Job::Audio(packet) => encoder.push_audio(&packet)?,
                }
            }
            if end == 0 {
                return Err("录屏文件没有可用的视频帧。".into());
            }
            encoder.finish(end)
        });

        let composed = (|| -> Result<(), String> {
            let (fps, total, audio) = meta_rx.recv().map_err(|_| "无法读取录屏文件。".to_string())??;
            let total = total.or_else(|| track.records.last().map(|r| i64::from(r.t_ms) * 10_000)).filter(|d| *d > 0);
            let _ = encoder_meta_tx.send((fps, audio));
            let mut renderer = Renderer::new(&track, params);
            let mut audio_frames = 0i64;
            for packet in &packet_rx {
                if cancel.load(Ordering::Acquire) {
                    return Err("已取消美化导出。".into());
                }
                let job = match packet? {
                    Packet::Audio { samples } => {
                        if samples.is_empty() || samples.len() % CHANNELS != 0 {
                            continue;
                        }
                        let count = (samples.len() / CHANNELS) as i64;
                        let pts = sample_time(audio_frames);
                        let duration = sample_time(audio_frames + count) - pts;
                        audio_frames += count;
                        Job::Audio(AudioPacket { pts, duration, samples })
                    }
                    Packet::Video { pts, image } => {
                        let frame = renderer.render(pts as f64 / 10_000.0, &image);
                        if let Some(total) = total {
                            progress((pts as f64 / total as f64).clamp(0.0, 1.0));
                        }
                        Job::Video { pts, image: frame }
                    }
                };
                // 编码线程提前失败时发送会失败，下面取它的错误。
                if job_tx.send(job).is_err() {
                    break;
                }
            }
            Ok(())
        })();
        // 关闭队列让编码线程收尾（未收到帧率时直接退出）；取消或出错时也先等它释放文件，再由 Partial 删除。
        drop(encoder_meta_tx);
        drop(job_tx);
        drop(packet_rx);
        let encoded = encoding.join().map_err(|_| "美化导出编码线程异常退出。".to_string())?;
        composed?;
        encoded
    });
    result?;
    std::fs::rename(&partial_path, &output).map_err(|_| "无法保存美化后的视频。".to_string())?;
    partial.0 = None;
    progress(1.0);
    Ok(output)
}

/// `录屏.mp4` → `录屏-polished.mp4`；已存在时依次尝试 `录屏-polished (2).mp4`……
pub fn available_path(video: &Path) -> PathBuf {
    let stem = video.file_stem().and_then(|s| s.to_str()).unwrap_or("recording");
    let candidate = |n: u32| {
        let name = if n == 1 { format!("{stem}-polished.mp4") } else { format!("{stem}-polished ({n}).mp4") };
        video.with_file_name(name)
    };
    (1..1000).map(candidate).find(|p| !p.exists()).unwrap_or_else(|| candidate(1000))
}

#[cfg(test)]
mod tests {
    use super::*;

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
    #[cfg(windows)]
    fn sample_recording(dir: &Path, size: (u32, u32), fps: u32, seconds: u32) -> PathBuf {
        use crate::recording::cursor_track::{CursorShape, RawSample, BUTTON_LEFT};
        let video = dir.join("录屏.mp4");
        let mut config = RecorderConfig::for_region(Rect { x: 0, y: 0, width: size.0, height: size.1 });
        config.fps = fps;
        let mut encoder = encoder::create(&video, size.0, size.1, fps, config.target_bitrate(), EncodingPreference::Auto, OutputFormat::Mp4, true).unwrap();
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
        Track::build(&samples, vec![arrow], size, (0, 0), Some).write(&sidecar_path(&video)).unwrap();
        video
    }

    #[cfg(windows)]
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
            }
        }
        assert!((58..=61).contains(&frames), "帧数与原片一致：{frames}");
        let seconds = audio as f64 / CHANNELS as f64 / f64::from(crate::recording::audio::RATE);
        assert!((seconds - 2.0).abs() < 0.1, "音频时长与原片一致：{seconds}");
    }

    #[cfg(windows)]
    #[test]
    fn cancel_stops_and_leaves_no_output() {
        let dir = tempfile::tempdir().unwrap();
        let video = sample_recording(dir.path(), (160, 120), 30, 1);
        let cancel = AtomicBool::new(true);
        assert!(export(&video, &Params::default(), EncodingPreference::Auto, &cancel, |_| {}).is_err());
        let names: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names.len(), 2, "只剩原片与轨道：{names:?}");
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
        let output = export(&video, &Params::default(), EncodingPreference::Auto, &AtomicBool::new(false), |_| {}).unwrap();
        println!("polished: {}", output.display());
    }

    #[test]
    fn params_round_trip_next_to_video_and_are_sanitized() {
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("录屏.mp4");
        assert_eq!(Params::path(&video).file_name().unwrap(), "录屏.polish.json");
        assert_eq!(Params::load(&video), Params::default(), "没有文件时用默认值");
        let edited = vec![zoom::Region { start_ms: 100.0, end_ms: 900.0, focus: (10.0, 20.0), scale: 2.5 }];
        let custom = Params { zoom_scale: 2.5, background: Background::Solid([1, 2, 3]), ripple: false, regions: Some(edited), ..Params::default() };
        custom.save(&video).unwrap();
        assert_eq!(Params::load(&video), custom);
        std::fs::write(Params::path(&video), r#"{"padding": 9.0, "cursorScale": -1}"#).unwrap();
        let clamped = Params::load(&video);
        assert_eq!((clamped.padding, clamped.cursor_scale), (0.25, 0.5));
        std::fs::write(Params::path(&video), b"not json").unwrap();
        assert_eq!(Params::load(&video), Params::default(), "损坏时用默认值");
    }

    /// 预览与导出共用绘制：同一时刻的预览帧与成品解码出的帧只差编码损失。
    #[cfg(windows)]
    #[test]
    fn preview_matches_exported_frame_and_summary_lists_regions() {
        let dir = tempfile::tempdir().unwrap();
        let video = sample_recording(dir.path(), (320, 240), 30, 2);
        let params = Params::default();
        let summary = summary(&video, &params).unwrap();
        assert!((summary.duration_ms - 2000.0).abs() < 50.0, "{}", summary.duration_ms);
        assert_eq!(summary.regions.len(), 1, "两次点击间隔 0.7 秒，合成一段");
        let target = 1300.0;
        let preview = preview(&video, &params, target).unwrap();
        assert_eq!(preview.dimensions(), (320, 240));
        let output = export(&video, &params, EncodingPreference::Auto, &AtomicBool::new(false), |_| {}).unwrap();
        let mut decoder = Decoder::open(&output, (320, 240)).unwrap();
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

    #[test]
    fn params_load_with_defaults_for_missing_fields() {
        let params: Params = serde_json::from_str(r#"{"zoomScale": 2.5, "background": {"solid": [1, 2, 3]}}"#).unwrap();
        assert_eq!(params.zoom_scale, 2.5);
        assert_eq!(params.background, Background::Solid([1, 2, 3]));
        assert!(params.zoom && params.shadow);
    }
}
