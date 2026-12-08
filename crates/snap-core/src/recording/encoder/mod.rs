//! 平台编码器独占写入线程。Drop 即取消，临时文件由管理器清理；finish 才完成封装。
use super::{
    audio::AudioPacket,
    config::{EncodingPreference, OutputFormat},
    frame::BgraImage,
    surface::{Surface, SurfacePool},
};
use serde::Serialize;
use std::{path::Path, sync::Arc};
#[cfg(target_os = "windows")]
mod media_foundation;
#[cfg(target_os = "macos")]
mod avfoundation;
#[cfg(target_os = "linux")]
mod linux;
mod pixels;
/// 手动运行的录屏画质测量（见文件说明）。
#[cfg(all(test, target_os = "windows"))]
mod quality_bench;
/// 解码器测试用编码侧的 NV12 转换验证逆变换。
#[cfg(test)]
pub(crate) mod pixels_for_tests {
    pub(crate) use super::pixels::nv12_into;
}

/// 只有读取到硬件转换器标识才报告硬件；系统未公开信息时保留未知。
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum EncoderKind {
    Hardware,
    Software,
    System,
}

pub trait Encoder {
    fn kind(&self) -> EncoderKind;
    /// 成功转换并交给编码器拥有的 NV12 字节数，不计系统编码器内部拷贝。
    fn converted_bytes(&self) -> u64;
    /// 提交一帧；返回 false 表示时间戳重复、该帧被丢弃（录制继续）。
    fn push(&mut self, image: &BgraImage, pts: i64) -> Result<bool, String>;
    /// 能否直接接收 NV12（GPU 合成在着色器里转换后回读的格式），见 [`accepts_nv12`]。
    fn accepts_nv12(&self) -> bool {
        false
    }
    /// 提交已转换好的 NV12（BT.601 有限范围、紧密排列、偶数宽高），省去 CPU 颜色转换；
    /// 只有 [`Encoder::accepts_nv12`] 为 true 的编码器实现。返回值含义同 [`Encoder::push`]。
    fn push_nv12(&mut self, _nv12: &[u8], _pts: i64) -> Result<bool, String> {
        Err("当前编码器不接收 NV12 画面。".into())
    }
    /// 提交 GPU 调色好的一帧（GIF）：前 768 字节为 256 个 RGB，之后每像素一个序号、按行紧密排列。
    /// 只有 [`accepts_palette`] 为 true 的格式实现。返回值含义同 [`Encoder::push`]。
    fn push_palette(&mut self, _indexed: &[u8], _pts: i64) -> Result<bool, String> {
        Err("当前编码器不接收调色板画面。".into())
    }
    /// 提交 GPU 合成器直接写进编码纹理池的一帧（Windows 零拷贝编码）。不论是否写入都会交还那张纹理；
    /// 编码器没有用纹理池的设备时回读成 NV12 再提交。返回值含义同 [`Encoder::push`]。
    fn push_surface(&mut self, surface: Surface, pts: i64) -> Result<bool, String> {
        #[cfg(windows)]
        {
            let nv12 = surface.read_nv12()?;
            self.push_nv12(&nv12, pts)
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let image = surface.read_bgra()?;
            self.push(&image, pts)
        }
        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        {
            let _ = pts;
            match surface {}
        }
    }
    /// 是否直接编码纹理池里的画面（不回读）。
    fn encodes_surfaces(&self) -> bool {
        false
    }
    /// 颜色转换或补边复制的累计耗时（毫秒），包含在 push 的耗时之内；不单独统计的编码器为 0。
    fn convert_millis(&self) -> f64 {
        0.0
    }
    /// 音视频交给同一个 Sink Writer，时间单位均为 100 ns；GIF 不允许声音。
    fn push_audio(&mut self, _: &AudioPacket) -> Result<(), String> {
        Err("当前编码格式不支持音频。".into())
    }
    /// 静态桌面也要推进视频流，否则 MP4 交织器可能长期缓存音频等待下一视频样本。
    fn advance_video(&mut self, _: i64) -> Result<(), String> { Ok(()) }
    fn finish(&mut self, end: i64) -> Result<(), String>;
}

/// 该格式的编码器是否接收 NV12（导出合成线程在编码器创建前据此选择 GPU 回读格式）。
/// 只有 Windows Media Foundation 以 NV12 为输入；macOS 与 Linux 编码器、GIF 都接收 BGRA。
pub fn accepts_nv12(format: OutputFormat) -> bool {
    cfg!(target_os = "windows") && !matches!(format, OutputFormat::Gif)
}

/// 该格式的编码器是否接收 GPU 调色好的画面（[`Encoder::push_palette`]）：只有 GIF。
pub fn accepts_palette(format: OutputFormat) -> bool {
    matches!(format, OutputFormat::Gif)
}

/// Linux 能否把合成设备导出的 DMA-BUF 直接交给硬件编码器（GStreamer 1.24 起与 vah264enc）。
#[cfg(target_os = "linux")]
pub fn encodes_dmabuf() -> bool {
    linux::dmabuf_encoding_available()
}

pub fn create(
    path: &Path,
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    quality: Option<u32>,
    preference: EncodingPreference,
    format: OutputFormat,
    audio: bool,
) -> Result<Box<dyn Encoder>, String> {
    create_with_surfaces(path, width, height, fps, bitrate, quality, preference, format, audio, None)
}

/// 同 [`create`]；`surfaces` 为 GPU 合成器写入的编码纹理池（Windows 零拷贝编码）。只有自动编码（允许硬件）时
/// 系统编码器才用纹理池的设备，并且实际选中硬件编码器时才直接编码纹理，否则 [`Encoder::push_surface`] 回读后提交。
#[allow(clippy::too_many_arguments)]
pub fn create_with_surfaces(
    path: &Path,
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    quality: Option<u32>,
    preference: EncodingPreference,
    format: OutputFormat,
    audio: bool,
    surfaces: Option<Arc<SurfacePool>>,
) -> Result<Box<dyn Encoder>, String> {
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    let _ = surfaces;
    // 固定画质只有 Windows 系统编码器支持；其他平台按码率。
    #[cfg(not(target_os = "windows"))]
    let _ = quality;
    if matches!(format, OutputFormat::Gif) {
        if audio { return Err("GIF 不支持音频。".into()); }
        return Ok(Box::new(super::gif::GifEncoder::new(path, width, height)?));
    }
    #[cfg(target_os = "windows")]
    return Ok(Box::new(
        media_foundation::MediaFoundation::with_surfaces(path, width, height, fps, bitrate, quality, preference, audio, surfaces)
            .map_err(|e| {
                format!("无法初始化系统 H.264 / AAC 编码器：{e}。请检查媒体组件、分辨率和磁盘空间。")
            })?,
    ));
    // macOS 由 VideoToolbox 自行选择硬件或软件编码，编码偏好不适用。
    #[cfg(target_os = "macos")]
    {
        let _ = preference;
        return Ok(Box::new(
            avfoundation::AvFoundation::new(path, width, height, fps, bitrate, audio)
                .map_err(|e| format!("无法初始化系统 H.264 / AAC 编码器：{e}"))?,
        ));
    }
    #[cfg(target_os = "linux")]
    return Ok(Box::new(
        linux::GStreamer::with_surfaces(path, width, height, fps, bitrate, preference, audio, surfaces)
            .map_err(|e| format!("无法初始化 H.264 / AAC 编码器：{e}"))?,
    ));
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = (path, width, height, fps, bitrate, preference, audio);
        Err("UnsupportedPlatform：当前平台尚未实现原生录屏编码。".into())
    }
}

/// 只在准备阶段回退，不在已经接收视频帧后重启编码器，避免丢失已录内容。
fn with_fallback<T>(
    preference: EncodingPreference,
    mut attempt: impl FnMut(EncodingPreference) -> Result<T, String>,
) -> Result<(T, EncodingPreference, Option<String>), String> {
    match attempt(preference) {
        Ok(value) => Ok((value, preference, None)),
        Err(first) if preference == EncodingPreference::Auto => {
            let value = attempt(EncodingPreference::Software).map_err(|second| {
                format!("自动编码试写失败：{first}；软件编码试写也失败：{second}")
            })?;
            Ok((
                value,
                EncodingPreference::Software,
                Some(format!("自动编码试写失败，已切换软件编码：{first}")),
            ))
        }
        Err(error) => Err(error),
    }
}

/// 使用独立临时文件验证所选尺寸的写入和封装；失败释放全部资源后再试软件。
pub fn probe(
    root: &Path,
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    quality: Option<u32>,
    preference: EncodingPreference,
    format: OutputFormat,
    audio: bool,
) -> Result<(EncoderKind, EncodingPreference, Option<String>), String> {
    with_fallback(preference, |mode| {
        let temp = tempfile::tempdir_in(root).map_err(|e| e.to_string())?;
        let mut encoder = create(
            &temp.path().join(format!("probe.{}", format.extension())),
            width,
            height,
            fps,
            bitrate,
            quality,
            mode,
            format,
            audio,
        )?;
        let _ = encoder.push(&BgraImage::new(width, height), 0)?;
        if audio {
            // 试写 AAC 使用合成静音，不打开麦克风或录制系统播放。
            let mut mixer = super::audio::Mixer::default();
            while let Some(packet) = mixer.next_packet(10_000_000 / i64::from(fps)) {
                encoder.push_audio(&packet)?;
            }
        }
        encoder.finish(10_000_000 / i64::from(fps))?;
        Ok(encoder.kind())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn automatic_failure_retries_software_and_preserves_reason() {
        let mut modes = Vec::new();
        let (value, mode, reason) = with_fallback(EncodingPreference::Auto, |mode| {
            modes.push(mode);
            if mode == EncodingPreference::Auto {
                Err("driver".into())
            } else {
                Ok(7)
            }
        })
        .unwrap();
        assert_eq!(
            modes,
            [EncodingPreference::Auto, EncodingPreference::Software]
        );
        assert_eq!(value, 7);
        assert_eq!(mode, EncodingPreference::Software);
        assert!(reason.unwrap().contains("driver"));
    }
    #[test]
    fn successful_auto_and_forced_software_do_not_retry() {
        for mode in [EncodingPreference::Auto, EncodingPreference::Software] {
            let mut calls = 0;
            let (_, selected, reason) = with_fallback(mode, |_| {
                calls += 1;
                Ok(())
            })
            .unwrap();
            assert_eq!(calls, 1);
            assert_eq!(selected, mode);
            assert!(reason.is_none());
        }
        let mut calls = 0;
        assert!(with_fallback::<()>(EncodingPreference::Software, |_| {
            calls += 1;
            Err("software".into())
        })
        .is_err());
        assert_eq!(calls, 1);
        let error = with_fallback::<()>(EncodingPreference::Auto, |mode| Err(format!("{mode:?}")))
            .unwrap_err();
        assert!(error.contains("Auto") && error.contains("Software"));
    }
}
