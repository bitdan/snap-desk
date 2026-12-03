//! 读取已录制的 MP4，供美化导出逐帧重绘：视频解码为 BGRA，音频解码为 48 kHz 立体声 PCM16。
//!
//! Windows 使用 Media Foundation Source Reader：视频输出 NV12（与录制编码同一格式，软硬件解码器都支持），
//! 再按录制编码器的 BT.601 有限范围公式逆变换为 BGRA；解码帧可能按 16 对齐补高，按录制尺寸裁掉。
//! 其他平台暂不支持（美化录制本身也只在 Windows 开启）。
use super::frame::BgraImage;
use std::path::Path;

/// 解码得到的一段数据，按文件中的交错顺序返回。
pub enum Packet {
    /// `pts` 为 100 ns。
    Video { pts: i64, image: BgraImage },
    /// 交错立体声 i16，按到达顺序连续拼接（录制产物的音轨本身连续）。
    Audio { samples: Vec<i16> },
}

pub struct Decoder {
    inner: platform::Reader,
}

impl Decoder {
    /// `size` 为录制画面尺寸（来自光标轨道），解码帧比它大时裁掉补齐的边缘。
    pub fn open(path: &Path, size: (u32, u32)) -> Result<Self, String> {
        Ok(Self { inner: platform::Reader::open(path, size)? })
    }

    /// 时长（100 ns）；读不到时为 None。
    pub fn duration(&self) -> Option<i64> {
        self.inner.duration
    }

    /// 视频帧率（帧/秒，四舍五入）；读不到时为 None。
    pub fn fps(&self) -> Option<u32> {
        self.inner.fps
    }

    pub fn has_audio(&self) -> bool {
        self.inner.audio
    }

    /// 下一段数据；所有流都结束时返回 None。
    pub fn next(&mut self) -> Result<Option<Packet>, String> {
        self.inner.next()
    }

    /// 定位到 `pts`（100 ns）之前最近的关键帧，之后 [`Decoder::next`] 从那里继续；预览单帧用。
    /// 只读画面：定位后不再输出音频。
    pub fn seek(&mut self, pts: i64) -> Result<(), String> {
        self.inner.seek(pts.max(0))
    }
}

/// NV12（BT.601 有限范围）→ BGRA，只输出左上角 `width × height`；`stride` 为 Y 平面行字节数，
/// `rows` 为解码帧的总行数（UV 平面紧接在 `stride × rows` 之后）。
pub fn nv12_to_bgra(data: &[u8], stride: usize, rows: usize, width: u32, height: u32) -> Result<BgraImage, String> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || stride < w || rows < h || data.len() < stride * rows + stride * rows.div_ceil(2) {
        return Err("解码画面数据不完整。".into());
    }
    let mut image = BgraImage::new(width, height);
    let uv = &data[stride * rows..];
    // 按行分块多线程转换；每个块处理偶数行，色度行不跨块。
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 16);
    let per_thread = h.div_ceil(threads).next_multiple_of(2).max(2);
    std::thread::scope(|scope| {
        for (chunk_index, chunk) in image.data.chunks_mut(per_thread * w * 4).enumerate() {
            scope.spawn(move || {
                for (offset, out_row) in chunk.chunks_exact_mut(w * 4).enumerate() {
                    let y = chunk_index * per_thread + offset;
                    let luma = &data[y * stride..y * stride + w];
                    let chroma = &uv[(y / 2) * stride..];
                    for (x, out) in out_row.chunks_exact_mut(4).enumerate() {
                        let c = 298 * (i32::from(luma[x]) - 16);
                        let d = i32::from(chroma[x & !1]) - 128;
                        let e = i32::from(chroma[(x & !1) + 1]) - 128;
                        let clamp = |v: i32| ((v + 128) >> 8).clamp(0, 255) as u8;
                        out[0] = clamp(c + 516 * d);
                        out[1] = clamp(c - 100 * d - 208 * e);
                        out[2] = clamp(c + 409 * e);
                        out[3] = 255;
                    }
                }
            });
        }
    });
    Ok(image)
}

#[cfg(windows)]
mod platform {
    use super::{nv12_to_bgra, Packet};
    use std::{marker::PhantomData, path::Path, rc::Rc};
    use windows::{
        core::HSTRING,
        Win32::{Media::MediaFoundation::*, System::Com::*},
    };

    fn native_error(error: windows::core::Error) -> String {
        format!("无法读取录屏文件：{error}")
    }

    /// 与编码器相同：线程 COM 初始化与 MF 引用计数配对，读取器先于它释放。
    struct Runtime(PhantomData<Rc<()>>);
    impl Runtime {
        fn new() -> Result<Self, String> {
            unsafe {
                CoInitializeEx(None, COINIT_MULTITHREADED).ok().map_err(native_error)?;
                if let Err(error) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
                    CoUninitialize();
                    return Err(native_error(error));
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

    const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;

    pub struct Reader {
        // 字段按声明顺序释放：reader 必须先于 runtime。
        reader: IMFSourceReader,
        size: (u32, u32),
        /// ReadSample 报告的实际流下标中，首个视频流的下标。
        video_stream: u32,
        /// 解码帧尺寸（可能按 16 对齐补高）与 Y 平面行字节数。
        frame: (u32, u32, usize),
        pub duration: Option<i64>,
        pub fps: Option<u32>,
        pub audio: bool,
        video_done: bool,
        audio_done: bool,
        _runtime: Runtime,
    }

    impl Reader {
        pub fn open(path: &Path, size: (u32, u32)) -> Result<Self, String> {
            let runtime = Runtime::new()?;
            unsafe {
                let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), None).map_err(native_error)?;
                let any = MF_SOURCE_READER_ALL_STREAMS.0 as u32;
                reader.SetStreamSelection(any, false).map_err(native_error)?;
                reader.SetStreamSelection(VIDEO, true).map_err(native_error)?;
                let video = MFCreateMediaType().map_err(native_error)?;
                video.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(native_error)?;
                video.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(native_error)?;
                reader.SetCurrentMediaType(VIDEO, None, &video).map_err(native_error)?;
                // 没有音轨或无法转为 PCM 时只处理视频。
                let audio = (|| -> windows::core::Result<()> {
                    reader.SetStreamSelection(AUDIO, true)?;
                    let pcm = MFCreateMediaType()?;
                    pcm.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                    pcm.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
                    pcm.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, crate::recording::audio::CHANNELS as u32)?;
                    pcm.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, crate::recording::audio::RATE)?;
                    pcm.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                    reader.SetCurrentMediaType(AUDIO, None, &pcm)
                })()
                .is_ok();
                if !audio {
                    let _ = reader.SetStreamSelection(AUDIO, false);
                }
                let duration = reader
                    .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
                    .ok()
                    .and_then(|value| u64::try_from(&value).ok())
                    .and_then(|value| i64::try_from(value).ok());
                let video_stream = video_index(&reader)?;
                let mut this = Self {
                    reader,
                    size,
                    video_stream,
                    frame: (0, 0, 0),
                    duration,
                    fps: None,
                    audio,
                    video_done: false,
                    audio_done: !audio,
                    _runtime: runtime,
                };
                this.read_video_type()?;
                Ok(this)
            }
        }

        /// 当前视频输出类型的帧尺寸、行跨度与帧率；类型变化（分辨率改变）时重新读取。
        fn read_video_type(&mut self) -> Result<(), String> {
            unsafe {
                let current = self.reader.GetCurrentMediaType(VIDEO).map_err(native_error)?;
                let packed = current.GetUINT64(&MF_MT_FRAME_SIZE).map_err(native_error)?;
                let (width, height) = ((packed >> 32) as u32, packed as u32);
                if width < self.size.0 || height < self.size.1 {
                    return Err("录屏文件的画面尺寸与光标轨道不一致。".into());
                }
                let stride = current
                    .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                    .ok()
                    .map(|v| (v as i32).unsigned_abs() as usize)
                    .filter(|&s| s >= width as usize)
                    .unwrap_or(width as usize);
                self.frame = (width, height, stride);
                if let Ok(rate) = current.GetUINT64(&MF_MT_FRAME_RATE) {
                    let (num, den) = ((rate >> 32) as u32, rate as u32);
                    if num > 0 && den > 0 {
                        self.fps = Some(((num + den / 2) / den).clamp(1, 240));
                    }
                }
            }
            Ok(())
        }

        pub fn seek(&mut self, pts: i64) -> Result<(), String> {
            unsafe {
                if self.audio {
                    let _ = self.reader.SetStreamSelection(AUDIO, false);
                }
                let position = windows::Win32::System::Com::StructuredStorage::PROPVARIANT::from(pts);
                self.reader.SetCurrentPosition(&windows::core::GUID::zeroed(), &position).map_err(native_error)?;
            }
            self.video_done = false;
            self.audio_done = true;
            Ok(())
        }

        pub fn next(&mut self) -> Result<Option<Packet>, String> {
            loop {
                if self.video_done && self.audio_done {
                    return Ok(None);
                }
                let (mut stream, mut flags, mut pts, mut sample) = (0u32, 0u32, 0i64, None);
                unsafe {
                    self.reader
                        .ReadSample(
                            MF_SOURCE_READER_ANY_STREAM.0 as u32,
                            0,
                            Some(&mut stream),
                            Some(&mut flags),
                            Some(&mut pts),
                            Some(&mut sample),
                        )
                        .map_err(native_error)?;
                }
                if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                    return Err("录屏文件解码失败。".into());
                }
                let video = stream == self.video_stream;
                if video && flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                    self.read_video_type()?;
                }
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    if video {
                        self.video_done = true;
                    } else {
                        self.audio_done = true;
                    }
                }
                let Some(sample) = sample else { continue };
                let bytes = unsafe { contiguous(&sample)? };
                if video {
                    let (_, rows, stride) = self.frame;
                    let image = nv12_to_bgra(&bytes, stride, rows as usize, self.size.0, self.size.1)?;
                    return Ok(Some(Packet::Video { pts, image }));
                }
                let samples = bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
                return Ok(Some(Packet::Audio { samples }));
            }
        }

    }

    /// Source Reader 返回的是实际流下标；首个视频流下标在打开后固定。
    fn video_index(reader: &IMFSourceReader) -> Result<u32, String> {
        unsafe {
            let mut index = 0;
            while let Ok(native) = reader.GetNativeMediaType(index, 0) {
                if native.GetMajorType().map_err(native_error)? == MFMediaType_Video {
                    return Ok(index);
                }
                index += 1;
            }
        }
        Err("录屏文件没有视频流。".into())
    }

    /// 复制样本内容后立即解锁，返回的数据不再引用 MF 缓冲。
    unsafe fn contiguous(sample: &IMFSample) -> Result<Vec<u8>, String> {
        let buffer = sample.ConvertToContiguousBuffer().map_err(native_error)?;
        let mut pointer = std::ptr::null_mut();
        let mut length = 0;
        buffer.Lock(&mut pointer, None, Some(&mut length)).map_err(native_error)?;
        let bytes = if pointer.is_null() { Vec::new() } else { std::slice::from_raw_parts(pointer, length as usize).to_vec() };
        buffer.Unlock().map_err(native_error)?;
        Ok(bytes)
    }
}

#[cfg(not(windows))]
mod platform {
    use super::Packet;
    use std::path::Path;

    pub struct Reader {
        pub duration: Option<i64>,
        pub fps: Option<u32>,
        pub audio: bool,
    }

    impl Reader {
        pub fn open(_: &Path, _: (u32, u32)) -> Result<Self, String> {
            Err("当前平台暂不支持美化导出。".into())
        }

        pub fn next(&mut self) -> Result<Option<Packet>, String> {
            Ok(None)
        }

        pub fn seek(&mut self, _: i64) -> Result<(), String> {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_round_trips_encoder_colors_and_crops_padding() {
        // 用录制编码器把纯色画面转成 NV12，再逆变换回来：误差在量化范围内。
        let colors = [[255u8, 0, 0], [0, 255, 0], [0, 0, 255], [128, 128, 128], [255, 255, 255], [0, 0, 0]];
        for [r, g, b] in colors {
            let mut source = BgraImage::new(4, 4);
            for pixel in source.data.chunks_exact_mut(4) {
                pixel.copy_from_slice(&[b, g, r, 255]);
            }
            let mut nv12 = vec![std::mem::MaybeUninit::new(0u8); 24];
            crate::recording::encoder::pixels_for_tests::nv12_into(&source, &mut nv12).unwrap();
            let bytes: Vec<u8> = nv12.iter().map(|v| unsafe { v.assume_init() }).collect();
            let image = nv12_to_bgra(&bytes, 4, 4, 3, 3).unwrap();
            assert_eq!(image.dimensions(), (3, 3));
            for pixel in image.data.chunks_exact(4) {
                for (got, want) in [pixel[2], pixel[1], pixel[0]].into_iter().zip([r, g, b]) {
                    assert!((i32::from(got) - i32::from(want)).abs() <= 3, "{r},{g},{b} → {pixel:?}");
                }
            }
        }
        assert!(nv12_to_bgra(&[0; 10], 4, 4, 4, 4).is_err(), "数据不足");
    }
}
