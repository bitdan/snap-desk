//! Windows Media Foundation Sink Writer：NV12 → H.264，PCM16 → AAC，共用 MP4 时间轴。
//! 所有 COM 对象只在创建它们的后台线程使用，先释放 writer，再关闭 MF 和 COM。
use super::{
    pixels::{nv12_into, nv12_len},
    BgraImage, EncoderKind, EncodingPreference,
};
use crate::recording::{
    stats::COPIES,
    surface::{Surface, SurfacePool},
};
use std::{marker::PhantomData, mem::MaybeUninit, path::Path, rc::Rc, sync::Arc};
use windows::{
    core::{Interface, Result as WinResult, GUID, HSTRING},
    Win32::{Graphics::Direct3D11::ID3D11Texture2D, Media::MediaFoundation::*, System::Com::*},
};

fn native_error(error: windows::core::Error) -> String {
    format!("Windows 系统音视频编码失败：{error}。请检查系统媒体组件、所选分辨率及磁盘空间；Windows N 版本需启用 Media Feature Pack。")
}

/// 配对管理线程 COM 初始化以及进程 MF 引用计数，任何提前返回都会正确清理。
struct Runtime(PhantomData<Rc<()>>);
impl Runtime {
    fn new() -> WinResult<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            if let Err(error) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
                CoUninitialize();
                return Err(error);
            }
        }
        Ok(Self(PhantomData))
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

pub struct MediaFoundation {
    // Rust 按声明顺序释放字段：writer 必须比 runtime 先释放。
    writer: IMFSinkWriter,
    stream: u32,
    audio_stream: Option<u32>,
    audio_end: i64,
    preference: EncodingPreference,
    input_size: u32,
    converted_bytes: u64,
    /// BGRA → NV12 转换累计耗时（毫秒），不含系统编码器本身。
    convert_millis: f64,
    original: (u32, u32),
    /// 100 ns；静止桌面复用像素，但仍按目标帧率提交短样本。
    frame_duration: i64,
    /// 区分乱序采集帧与因静态补帧而稍晚到达的有效帧。
    source_time: Option<i64>,
    /// 每帧拥有独立 MF 缓冲；待下一帧到达后才确定持续时间，不借用 CPU 图像。
    pending: Option<(i64, IMFMediaBuffer)>,
    /// 零拷贝编码：Sink Writer 用的是这个纹理池的设备，GPU 合成的画面直接以纹理提交。
    surfaces: Option<Arc<SurfacePool>>,
    // 包括 pending 在内的全部 COM 对象均先于 MF / COM 运行时释放。
    _runtime: Runtime,
}

/// 即使转换失败或发生 panic，也先解锁再释放缓冲。显式解锁失败由调用者上报。
struct BufferLock<'a> {
    buffer: &'a IMFMediaBuffer,
    locked: bool,
}
impl BufferLock<'_> {
    fn unlock(mut self) -> WinResult<()> {
        self.locked = false;
        unsafe { self.buffer.Unlock() }
    }
}
impl Drop for BufferLock<'_> {
    fn drop(&mut self) {
        if self.locked {
            unsafe {
                let _ = self.buffer.Unlock();
            }
        }
    }
}

/// 分配一块 NV12 大小的 MF 内存并锁定，交给 `fill` 写满全部字节后解锁。
/// 提交以后绝不再次写入或归还到 CPU 缓冲池：Sink Writer 可以异步持有 sample/buffer 的 COM 引用，
/// WriteSample 返回不表示已消费完。
fn filled_buffer(len: usize, fill: impl FnOnce(&mut [MaybeUninit<u8>]) -> Result<(), String>) -> Result<IMFMediaBuffer, String> {
    if len > isize::MAX as usize {
        return Err("NV12 缓冲超过当前进程寻址范围。".into());
    }
    let length = u32::try_from(len).map_err(|_| "NV12 缓冲超过系统编码器容量。")?;
    unsafe {
        let buffer = MFCreateMemoryBuffer(length).map_err(native_error)?;
        let mut pointer = std::ptr::null_mut();
        let mut capacity = 0;
        buffer
            .Lock(&mut pointer, Some(&mut capacity), None)
            .map_err(native_error)?;
        let lock = BufferLock {
            buffer: &buffer,
            locked: true,
        };
        if pointer.is_null() || capacity < length {
            return Err("系统编码缓冲容量不足。".into());
        }
        {
            // MF 内存可能尚未初始化；使用 MaybeUninit 而不是先构造 &[u8]，
            // 写入方只写不读，并覆盖全部 Y/UV（包括奇数尺寸补边），免去预清零。
            let data = std::slice::from_raw_parts_mut(pointer.cast::<MaybeUninit<u8>>(), len);
            fill(data)?;
        }
        lock.unlock().map_err(native_error)?;
        buffer.SetCurrentLength(length).map_err(native_error)?;
        Ok(buffer)
    }
}

/// BGRA 直接转换到 MF 独占内存，省去 Vec → MF 的整帧复制。
fn converted_buffer(image: &BgraImage) -> Result<IMFMediaBuffer, String> {
    let len = nv12_len(image.width, image.height)?;
    let buffer = filled_buffer(len, |data| nv12_into(image, data))?;
    COPIES.cpu_copy(len);
    Ok(buffer)
}

/// 已转换好的 NV12（GPU 合成回读）复制到 MF 独占内存：一次 memcpy，代替整帧颜色转换。
fn copied_buffer(nv12: &[u8], width: u32, height: u32) -> Result<IMFMediaBuffer, String> {
    let len = nv12_len(width, height)?;
    if nv12.len() != len {
        return Err("NV12 数据长度与编码尺寸不一致。".into());
    }
    let buffer = filled_buffer(len, |data| {
        // SAFETY: 两段内存长度都是 len 且互不重叠；目标是刚锁定的 MF 独占内存。
        unsafe { std::ptr::copy_nonoverlapping(nv12.as_ptr(), data.as_mut_ptr().cast::<u8>(), len) };
        Ok(())
    })?;
    COPIES.cpu_copy(len);
    Ok(buffer)
}

/// 把编码器独占的 NV12 纹理包装成 MF 缓冲（长度为整帧 NV12）。
unsafe fn surface_buffer(texture: &ID3D11Texture2D) -> WinResult<IMFMediaBuffer> {
    let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false)?;
    let length = buffer.cast::<IMF2DBuffer>()?.GetContiguousLength()?;
    buffer.SetCurrentLength(length)?;
    Ok(buffer)
}

/// 视频时间戳必须递增；重复或回退的帧只丢弃该帧，不终止整段录制。
/// 采集侧已按代次与采样槽过滤，这里保留最后一道防线，驱动偶发乱序时不留下半段成品。
fn accept_video_pts(last: Option<i64>, pts: i64) -> bool {
    last.is_none_or(|time| pts > time)
}

impl MediaFoundation {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new(
        path: &Path,
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
        quality: Option<u32>,
        preference: EncodingPreference,
        audio: bool,
    ) -> WinResult<Self> {
        Self::open(path, width, height, fps, bitrate, quality, preference, audio, None)
    }

    /// 同 [`MediaFoundation::new`]；自动编码时让 Sink Writer 使用纹理池的设备，选中硬件编码器才保留（直接编码纹理），
    /// 否则（软件编码器或设置失败）按普通方式重新创建，纹理画面回读后提交。
    #[allow(clippy::too_many_arguments)]
    pub fn with_surfaces(
        path: &Path,
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
        quality: Option<u32>,
        preference: EncodingPreference,
        audio: bool,
        surfaces: Option<Arc<SurfacePool>>,
    ) -> WinResult<Self> {
        if let Some(pool) = surfaces.filter(|_| preference == EncodingPreference::Auto) {
            match Self::open(path, width, height, fps, bitrate, quality, preference, audio, Some(pool)) {
                Ok(encoder) if matches!(super::Encoder::kind(&encoder), EncoderKind::Hardware) => return Ok(encoder),
                Ok(_) => log::info!("event=encoder.surfaces_unused module=recording reason=software_encoder"),
                Err(error) => log::info!("event=encoder.surfaces_unused module=recording reason={error:?}"),
            }
        }
        Self::open(path, width, height, fps, bitrate, quality, preference, audio, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn open(
        path: &Path,
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
        quality: Option<u32>,
        preference: EncodingPreference,
        audio: bool,
        surfaces: Option<Arc<SurfacePool>>,
    ) -> WinResult<Self> {
        let runtime = Runtime::new()?;
        let original = (width, height);
        let width = (width + 1) & !1;
        let height = (height + 1) & !1;
        unsafe {
            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 4)?;
            let attributes = attributes.unwrap();
            if let Some(pool) = surfaces.as_ref() {
                // 编码器与 GPU 合成写入的纹理池在同一个 D3D11 设备上，样本直接是显存纹理。
                attributes.SetUnknown(&MF_SINK_WRITER_D3D_MANAGER, pool.manager())?;
            }
            // 临时输出路径不一定有扩展名；显式声明 MP4 容器，避免系统根据文件名猜测格式。
            attributes.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
            // 采集线程负责节奏；写入线程不按播放速度限流，拥堵由有界队列丢帧。
            attributes.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
            attributes.SetUINT32(
                &MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
                u32::from(preference == EncodingPreference::Auto),
            )?;
            let writer =
                MFCreateSinkWriterFromURL(&HSTRING::from(path.as_os_str()), None, &attributes)?;
            let output = media_type(width, height, fps, &MFVideoFormat_H264)?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
            // 不指定时系统编码器多用 Baseline（无 CABAC、无 8×8 变换），同样码率下文字边缘更糊。
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            let stream = writer.AddStream(&output)?;
            let input = media_type(width, height, fps, &MFVideoFormat_NV12)?;
            input.SetUINT32(&MF_MT_DEFAULT_STRIDE, width)?;
            input.SetUINT32(&MF_MT_SAMPLE_SIZE, width * height * 3 / 2)?;
            // 编码参数：质量优先于速度。个别编码器不接受这些参数时去掉参数重试，不让录屏因此失败。
            let parameters = encoding_parameters(quality)?;
            if writer.SetInputMediaType(stream, &input, &parameters).is_err() {
                writer.SetInputMediaType(stream, &input, None)?;
            }
            let audio_stream = if audio {
                let output = audio_type(&MFAudioFormat_AAC)?;
                // AAC-LC，48 kHz 双声道、160 kbit/s；MP4 使用 raw AAC payload。
                output.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 20_000)?;
                output.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
                output.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?;
                let index = writer.AddStream(&output)?;
                let input = audio_type(&MFAudioFormat_PCM)?;
                input.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
                input.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, super::super::audio::RATE * 4)?;
                writer.SetInputMediaType(index, &input, None)?;
                Some(index)
            } else { None };
            writer.BeginWriting()?;
            Ok(Self {
                writer,
                _runtime: runtime,
                stream,
                audio_stream,
                audio_end: 0,
                preference,
                input_size: width * height * 3 / 2,
                converted_bytes: 0,
                convert_millis: 0.0,
                original,
                frame_duration: (10_000_000 / i64::from(fps.max(1))).max(1),
                source_time: None,
                pending: None,
                surfaces,
            })
        }
    }

    fn write(&self, buffer: &IMFMediaBuffer, time: i64, duration: i64) -> WinResult<()> {
        // WGC 仅在桌面变化时给帧；不能把几秒静止区间作为一个 H.264 样本。
        // 复用只读 NV12 缓冲，补齐媒体时间轴，无需重新转换或复制整幅图像。
        let mut offset = 0;
        while offset < duration {
            // 合并不足 1ms 的尾数，避免 MP4 时间刻度把尾帧舍入成零时长。
            let remaining = duration - offset;
            let span = if remaining <= self.frame_duration + 10_000 {
                remaining
            } else {
                self.frame_duration
            };
            unsafe {
                let sample = MFCreateSample()?;
                sample.AddBuffer(buffer)?;
                sample.SetSampleTime(time + offset)?;
                sample.SetSampleDuration(span)?;
                self.writer.WriteSample(self.stream, &sample)?;
            }
            offset += span;
        }
        Ok(())
    }

    fn finish(&self) -> WinResult<()> {
        unsafe { self.writer.Finalize() }
    }
}

/// 传给 H.264 编码器的 CODECAPI 参数（Sink Writer 转交给编码器的 ICodecAPI）。
///
/// `quality` 为 Some 时按固定画质编码（0–100，见 `RecorderConfig::target_quality`），None 时保持
/// 编码器默认的恒定码率（`MF_MT_AVG_BITRATE`）。实测峰值受限可变码率在静止文字上不比恒定码率好，没有采用。
unsafe fn encoding_parameters(quality: Option<u32>) -> WinResult<IMFAttributes> {
    let mut attributes = None;
    MFCreateAttributes(&mut attributes, 4)?;
    let attributes = attributes.unwrap();
    // 0–100，越大越偏向画质（更充分的运动搜索与模式选择）；录屏画面小、变化少，硬件编码器余量充足。
    attributes.SetUINT32(&CODECAPI_AVEncCommonQualityVsSpeed, 100)?;
    // 不用 B 帧：High 档次下软件编码器会插入 B 帧，解码时间戳随之偏移一帧，美化导出按时间对齐画面会错位。
    attributes.SetUINT32(&CODECAPI_AVEncMPVDefaultBPictureCount, 0)?;
    if let Some(quality) = quality {
        attributes.SetUINT32(&CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_Quality.0 as u32)?;
        attributes.SetUINT32(&CODECAPI_AVEncCommonQuality, quality.min(100))?;
    }
    Ok(attributes)
}

/// PCM 与 AAC 的公共格式；系统 AAC 编码器要求 16-bit 输入。
unsafe fn audio_type(subtype: &GUID) -> WinResult<IMFMediaType> {
    let media = MFCreateMediaType()?;
    media.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
    media.SetGUID(&MF_MT_SUBTYPE, subtype)?;
    media.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, super::super::audio::RATE)?;
    media.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
    media.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
    Ok(media)
}

/// MFSetAttributeSize / Ratio 是 SDK 内联函数；其等价编码为高 32 位 / 低 32 位。
unsafe fn media_type(
    width: u32,
    height: u32,
    fps: u32,
    subtype: &windows::core::GUID,
) -> WinResult<IMFMediaType> {
    let media = MFCreateMediaType()?;
    media.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    media.SetGUID(&MF_MT_SUBTYPE, subtype)?;
    media.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    media.SetUINT64(
        &MF_MT_FRAME_SIZE,
        (u64::from(width) << 32) | u64::from(height),
    )?;
    media.SetUINT64(&MF_MT_FRAME_RATE, (u64::from(fps) << 32) | 1)?;
    media.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
    media.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT601.0 as u32)?;
    media.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
    Ok(media)
}

impl super::Encoder for MediaFoundation {
    fn advance_video(&mut self, end: i64) -> Result<(), String> {
        if let Some((time, buffer)) = self.pending.take() {
            // 每 100 ms 推进一次，再按目标帧率提交短样本；MF 只读持有缓冲，无须重复转换。
            // 留下同一缓冲作为后续静态区间底图，同时避免音轨堆积和停止时集中补帧。
            if end - time >= 1_000_000 {
                self.write(&buffer, time, end - time).map_err(native_error)?;
                self.pending = Some((end, buffer));
            } else {
                self.pending = Some((time, buffer));
            }
        }
        Ok(())
    }

    fn push_audio(&mut self, packet: &super::AudioPacket) -> Result<(), String> {
        let stream = self.audio_stream.ok_or("本次录制未启用 AAC 音轨。")?;
        if packet.pts != self.audio_end || packet.duration <= 0
            || packet.samples.is_empty() || packet.samples.len() % 2 != 0
        {
            return Err("AAC 输入时间戳不连续或 PCM 数据无效。".into());
        }
        let length = u32::try_from(packet.samples.len() * 2).map_err(|_| "音频包过大。")?;
        unsafe {
            let buffer = MFCreateMemoryBuffer(length).map_err(native_error)?;
            let mut pointer = std::ptr::null_mut();
            let mut capacity = 0;
            buffer.Lock(&mut pointer, Some(&mut capacity), None).map_err(native_error)?;
            let lock = BufferLock { buffer: &buffer, locked: true };
            if pointer.is_null() || capacity < length {
                return Err("系统音频编码缓冲容量不足。".into());
            }
            for (index, value) in packet.samples.iter().enumerate() {
                std::ptr::copy_nonoverlapping(value.to_le_bytes().as_ptr(), pointer.add(index * 2), 2);
            }
            lock.unlock().map_err(native_error)?;
            buffer.SetCurrentLength(length).map_err(native_error)?;
            let sample = MFCreateSample().map_err(native_error)?;
            sample.AddBuffer(&buffer).map_err(native_error)?;
            sample.SetSampleTime(packet.pts).map_err(native_error)?;
            sample.SetSampleDuration(packet.duration).map_err(native_error)?;
            self.writer.WriteSample(stream, &sample).map_err(native_error)?;
        }
        self.audio_end = packet.pts + packet.duration;
        Ok(())
    }

    fn converted_bytes(&self) -> u64 {
        self.converted_bytes
    }

    fn kind(&self) -> EncoderKind {
        if self.preference == EncodingPreference::Software {
            return EncoderKind::Software;
        }
        // 开启硬件许可不等于实际使用硬件；无法枚举或未提供标识时不猜测。
        unsafe {
            if let Ok(writer) = self.writer.cast::<IMFSinkWriterEx>() {
                for index in 0..16 {
                    let mut category = GUID::zeroed();
                    let mut transform = None;
                    if writer
                        .GetTransformForStream(
                            self.stream,
                            index,
                            Some(&mut category),
                            &mut transform,
                        )
                        .is_err()
                    {
                        break;
                    }
                    if category == MFT_CATEGORY_VIDEO_ENCODER {
                        if let Some(transform) = transform {
                            if let Ok(attributes) = transform.GetAttributes() {
                                if attributes
                                    .GetStringLength(&MFT_ENUM_HARDWARE_URL_Attribute)
                                    .is_ok_and(|length| length > 0)
                                {
                                    return EncoderKind::Hardware;
                                }
                            }
                        }
                    }
                }
            }
        }
        EncoderKind::System
    }

    fn push(&mut self, image: &BgraImage, pts: i64) -> Result<bool, String> {
        if image.dimensions() != self.original {
            return Err("编码帧尺寸发生变化。".into());
        }
        // 同一采样点重复上报或驱动偶发回退时只丢弃该帧；保留整段录制而不是让封装失败。
        if !accept_video_pts(self.source_time, pts) {
            return Ok(false);
        }
        let started = std::time::Instant::now();
        let converted = converted_buffer(image)?;
        self.convert_millis += started.elapsed().as_secs_f64() * 1000.0;
        self.queue_video(converted, pts)
    }

    fn accepts_nv12(&self) -> bool {
        true
    }

    fn push_nv12(&mut self, nv12: &[u8], pts: i64) -> Result<bool, String> {
        if !accept_video_pts(self.source_time, pts) {
            return Ok(false);
        }
        let started = std::time::Instant::now();
        let copied = copied_buffer(nv12, self.original.0, self.original.1)?;
        self.convert_millis += started.elapsed().as_secs_f64() * 1000.0;
        self.queue_video(copied, pts)
    }

    fn push_surface(&mut self, surface: Surface, pts: i64) -> Result<bool, String> {
        if !accept_video_pts(self.source_time, pts) {
            surface.release()?;
            return Ok(false);
        }
        if self.surfaces.is_none() {
            let nv12 = surface.read_nv12()?;
            return self.push_nv12(&nv12, pts);
        }
        let started = std::time::Instant::now();
        let texture = surface.take_texture()?;
        let buffer = unsafe { surface_buffer(&texture) }.map_err(native_error)?;
        self.convert_millis += started.elapsed().as_secs_f64() * 1000.0;
        self.queue_video(buffer, pts)
    }

    fn encodes_surfaces(&self) -> bool {
        self.surfaces.is_some()
    }

    fn convert_millis(&self) -> f64 {
        self.convert_millis
    }

    fn finish(&mut self, end: i64) -> Result<(), String> {
        self.finish_video(end)
    }
}

impl MediaFoundation {
    /// 新帧的缓冲先挂起，下一帧到达后才知道它的持续时间并写入。
    fn queue_video(&mut self, converted: IMFMediaBuffer, pts: i64) -> Result<bool, String> {
        if let Some((time, buffer)) = self.pending.take() {
            if pts <= time {
                // 有声/无声录屏都可能先推进静止画面；有效新帧从尚未提交处生效。
                self.pending = Some((time, converted));
            } else {
                self.write(&buffer, time, pts - time)
                    .map_err(native_error)?;
                self.pending = Some((pts, converted));
            }
        } else {
            // 首帧覆盖开始到首次采集之间的短间隔，输出时长与有效录制时间一致。
            self.pending = Some((0, converted));
        }
        self.source_time = Some(pts);
        self.converted_bytes += u64::from(self.input_size);
        Ok(true)
    }

    fn finish_video(&mut self, end: i64) -> Result<(), String> {
        let (time, data) = self
            .pending
            .take()
            .ok_or("录制时间过短，没有可编码画面。")?;
        // 音频泵可能已把静态视频恰好提交到停止时间，此时 pending 只是复用底图。
        // 不再追加 1 个 100 ns 的样本：MP4 时间刻度会将其舍入成零时长帧。
        if end > time || time == 0 {
            self.write(&data, time, (end - time).max(1))
                .map_err(native_error)?;
        }
        MediaFoundation::finish(self).map_err(native_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 重现短录屏只有几帧的输入：成品从零时刻可解码，静止区间保持短样本。
    #[test]
    fn sparse_silent_capture_has_visible_first_frame_and_bounded_sample_durations() {
        use super::super::Encoder;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("sparse.mp4");
        let mut encoder = MediaFoundation::new(
            &path, 64, 64, 30, 1_000_000, None, EncodingPreference::Software, false,
        ).unwrap();
        let mut image = BgraImage::new(64, 64);
        image.data.fill(255);
        encoder.push(&image, 0).unwrap();
        encoder.advance_video(2_000_000).unwrap();
        // 模拟静止补帧刚推进后，采集队列中稍早的有效帧到达；不应报乱序错误。
        encoder.push(&image, 1_900_000).unwrap();
        // 更早的时间戳降级为丢弃，后续正常帧仍可继续封装整段录制。
        assert!(!encoder.push(&image, 1_800_000).unwrap());
        encoder.push(&image, 50_000_000).unwrap();
        Encoder::finish(&mut encoder, 51_000_000).unwrap();
        drop(encoder);

        let _runtime = Runtime::new().unwrap();
        unsafe {
            let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), None).unwrap();
            let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
            let decoded = MFCreateMediaType().unwrap();
            decoded.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).unwrap();
            decoded.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).unwrap();
            reader.SetCurrentMediaType(stream, None, &decoded).unwrap();
            let (mut count, mut end) = (0, 0);
            loop {
                let (mut flags, mut pts, mut sample) = (0, 0, None);
                reader.ReadSample(stream, 0, None, Some(&mut flags), Some(&mut pts), Some(&mut sample)).unwrap();
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 { break; }
                if let Some(sample) = sample {
                    if count == 0 {
                        assert_eq!(pts, 0);
                        let pixels = bytes(&sample.ConvertToContiguousBuffer().unwrap());
                        assert!(pixels[..64 * 64].iter().all(|value| *value > 200));
                    }
                    let duration = sample.GetSampleDuration().unwrap();
                    assert!(duration > 0 && duration <= 350_000);
                    assert!((pts - end).abs() <= 1_000);
                    end = pts + duration;
                    count += 1;
                }
            }
            assert!(count >= 150);
            assert!((end - 51_000_000).abs() <= 1_000);
        }
    }

    fn bytes(buffer: &IMFMediaBuffer) -> Vec<u8> {
        unsafe {
            let mut pointer = std::ptr::null_mut();
            let mut length = 0;
            buffer.Lock(&mut pointer, None, Some(&mut length)).unwrap();
            let lock = BufferLock {
                buffer,
                locked: true,
            };
            let result = std::slice::from_raw_parts(pointer, length as usize).to_vec();
            lock.unlock().unwrap();
            result
        }
    }

    #[test]
    fn later_conversion_does_not_overwrite_retained_mf_buffer() {
        let _runtime = Runtime::new().unwrap();
        let mut image = BgraImage::new(3, 3);
        for pixel in image.data.chunks_exact_mut(4) {
            pixel.copy_from_slice(&[0, 0, 255, 255]);
        }
        let first = converted_buffer(&image).unwrap();
        let expected = bytes(&first);
        assert_eq!(expected.len(), 24);
        // 模拟编码器继续持有上一帧的 COM 引用，采集端已改写并释放原始图像。
        let retained = first.clone();
        drop(first);
        image.data.fill(0);
        let second = converted_buffer(&image).unwrap();
        drop(image);
        assert_eq!(bytes(&retained), expected);
        assert_ne!(bytes(&retained), bytes(&second));
        assert_eq!(&bytes(&second)[..16], &[16; 16]);
        assert_eq!(&bytes(&second)[16..], &[128; 8]);
    }

    #[test]
    fn duplicate_and_regressed_video_timestamps_drop_only_that_frame() {
        assert!(accept_video_pts(None, 0));
        assert!(accept_video_pts(Some(10), 11));
        assert!(!accept_video_pts(Some(10), 10));
        assert!(!accept_video_pts(Some(10), 9));
    }

    /// 合成音频验证真实 AAC/H.264 封装，不访问用户设备；需要 Windows 媒体组件。
    #[test]
    fn extensionless_output_muxes_aac_and_static_video_with_monotonic_timestamps() {
        use super::super::Encoder;
        let root = tempfile::tempdir().unwrap();
        // 临时输出也显式声明容器，不允许依赖 .mp4 后缀才能初始化。
        let path = root.path().join("snapdesk-pending-audio-video");
        assert!(path.extension().is_none());
        let mut encoder = MediaFoundation::new(&path, 64, 64, 30, 1_000_000, None,
            EncodingPreference::Software, true).unwrap();
        encoder.push(&BgraImage::new(64, 64), 0).unwrap();
        let mut mixer = super::super::super::audio::Mixer::default();
        while let Some(packet) = mixer.next_packet(5_000_000) {
            encoder.advance_video(packet.pts + packet.duration).unwrap();
            encoder.push_audio(&packet).unwrap();
        }
        Encoder::finish(&mut encoder, 5_000_000).unwrap();
        drop(encoder);
        let _runtime = Runtime::new().unwrap();
        unsafe {
            let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), None).unwrap();
            // MP4 读取端的流序号不保证与 Sink Writer 的添加顺序一致；
            // 按媒体类别定位轨道，验证真实输出而不假定视频一定是第 0 轨。
            for (index, expected) in [
                (MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, MFMediaType_Video),
                (MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32, MFMediaType_Audio),
            ] {
                assert_eq!(reader.GetNativeMediaType(index, 0).unwrap().GetGUID(&MF_MT_MAJOR_TYPE).unwrap(), expected);
                let (mut previous, mut count) = (None, 0);
                loop {
                    let (mut flags, mut pts, mut sample) = (0, 0, None);
                    reader.ReadSample(index, 0, None, Some(&mut flags), Some(&mut pts), Some(&mut sample)).unwrap();
                    if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 { break; }
                    if let Some(sample) = sample {
                        assert!(previous.is_none_or(|last| pts > last));
                        assert!(sample.GetSampleDuration().unwrap() > 0);
                        previous = Some(pts);
                        count += 1;
                    }
                }
                assert!(count > 1);
            }
        }
    }
}
