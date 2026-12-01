//! 受限 PNG / JPEG / WebP / GIF 文件解码，用于导入图片贴图；GIF、APNG 与动画 WebP 另外解出逐帧画面
//! 供动态贴图播放（见 [`read_pin_image`]）。
use image::{AnimationDecoder, ImageDecoder, ImageFormat, RgbaImage};
use std::{
    fs::File,
    io::{Cursor, Read},
    path::Path,
};

const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// 动图最多帧数与全部帧合计像素：解码后的帧都常驻内存（逐帧交给 GPU 播放），超过时只贴首帧。
pub const MAX_FRAMES: usize = 600;
pub const MAX_ANIMATION_PIXELS: u64 = 16_000_000;
/// 帧延时短于 20 ms 时按 100 ms 播放：很多 GIF 把 0 写作“尽快”，浏览器也这样处理。
const MIN_DELAY_MS: u32 = 20;
const FALLBACK_DELAY_MS: u32 = 100;
/// 单帧延时上限 60 秒，防止异常数据让动画看起来卡死。
const MAX_DELAY_MS: u32 = 60_000;
const TOO_LARGE: &str = "动图帧数或总像素超过限制。";

/// 动图的一帧：整张画布大小的画面（已按处置方式合成）与显示时长。
pub struct AnimationFrame {
    pub image: RgbaImage,
    pub delay_ms: u32,
}

/// 打开的图片。静态图 `frames` 为空；动图 `frames` 至少两帧，`image` 是首帧，
/// 复制、保存、标注与变换都基于它。`limited` 表示文件是动图但超过帧数或像素限制，只贴了首帧。
pub struct PinImage {
    pub image: RgbaImage,
    pub frames: Vec<AnimationFrame>,
    pub limited: bool,
}

/// 路径仅来自原生打开对话框。限制读取字节数及解码尺寸，避免小压缩文件占用大量内存。
pub fn read_image(path: &Path) -> Result<RgbaImage, String> {
    decode_image(&read_bytes(path)?)
}

/// 同 [`read_image`]，动图另外解出逐帧画面。
pub fn read_pin_image(path: &Path) -> Result<PinImage, String> {
    decode_pin_image(&read_bytes(path)?)
}

fn read_bytes(path: &Path) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|e| format!("无法打开图片：{e}"))?;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
        return Err("请选择不超过 64 MiB 的 PNG、JPEG、WebP 或 GIF 文件。".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err("图片文件超过 64 MiB。".into());
    }
    Ok(bytes)
}

/// 动图解出全部帧；静态图、单帧动图或帧解码失败时退回 [`decode_image`] 的静态首帧。
pub fn decode_pin_image(bytes: &[u8]) -> Result<PinImage, String> {
    let (frames, limited) = match decode_frames(bytes) {
        Ok(frames) => (frames, false),
        Err(error) => {
            log::warn!("event=pin_animation_fallback message={error}");
            (Vec::new(), error == TOO_LARGE)
        }
    };
    if frames.len() >= 2 {
        let image = frames[0].image.clone();
        return Ok(PinImage { image, frames, limited });
    }
    Ok(PinImage { image: decode_image(bytes)?, frames: Vec::new(), limited })
}

/// GIF、APNG、动画 WebP 的逐帧画面；其他图片返回空。先按文件头检查画布尺寸再逐帧解码，
/// 累计帧数与像素超限立即停止，不会先把整段动画解进内存。
fn decode_frames(bytes: &[u8]) -> Result<Vec<AnimationFrame>, String> {
    use image::codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder};
    let failed = |e: image::ImageError| format!("动图解码失败：{e}");
    let check = |(width, height): (u32, u32)| {
        let pixels = u64::from(width) * u64::from(height);
        if pixels == 0 || pixels > super::MAX_IMAGE_PIXELS {
            Err("图片为空或超过 1600 万像素。".to_owned())
        } else {
            Ok(())
        }
    };
    let frames = match image::guess_format(bytes).map_err(|_| "无法识别图片格式。")? {
        ImageFormat::Gif => {
            let decoder = GifDecoder::new(Cursor::new(bytes)).map_err(failed)?;
            check(decoder.dimensions())?;
            decoder.into_frames()
        }
        ImageFormat::Png => {
            let decoder = PngDecoder::new(Cursor::new(bytes)).map_err(failed)?;
            check(decoder.dimensions())?;
            if !decoder.is_apng().map_err(failed)? {
                return Ok(Vec::new());
            }
            decoder.apng().map_err(failed)?.into_frames()
        }
        ImageFormat::WebP => {
            let decoder = WebPDecoder::new(Cursor::new(bytes)).map_err(failed)?;
            check(decoder.dimensions())?;
            if !decoder.has_animation() {
                return Ok(Vec::new());
            }
            decoder.into_frames()
        }
        _ => return Ok(Vec::new()),
    };
    let mut out: Vec<AnimationFrame> = Vec::new();
    let mut total = 0u64;
    for frame in frames {
        let frame = frame.map_err(failed)?;
        let (numer, denom) = frame.delay().numer_denom_ms();
        let millis = if denom == 0 { 0 } else { numer / denom };
        let image = frame.into_buffer();
        total += u64::from(image.width()) * u64::from(image.height());
        if out.len() >= MAX_FRAMES || total > MAX_ANIMATION_PIXELS {
            return Err(TOO_LARGE.into());
        }
        if out.first().is_some_and(|first| first.image.dimensions() != image.dimensions()) {
            return Err("动图各帧尺寸不一致。".into());
        }
        let delay_ms = if millis < MIN_DELAY_MS { FALLBACK_DELAY_MS } else { millis.min(MAX_DELAY_MS) };
        out.push(AnimationFrame { image, delay_ms });
    }
    Ok(out)
}

/// 根据文件内容识别格式，不信任扩展名；动图只读取首帧作为静态贴图。
pub fn decode_image(bytes: &[u8]) -> Result<RgbaImage, String> {
    let format = image::guess_format(bytes)
        .map_err(|_| "文件不是有效的 PNG、JPEG、WebP 或 GIF 图片。")?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif
    ) {
        return Err("仅支持 PNG、JPEG、WebP 和 GIF 图片。".into());
    }
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let (width, height) = reader
        .into_dimensions()
        .map_err(|_| "图片头无效或文件已损坏。")?;
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > 16_000_000 {
        return Err("图片为空或超过 1600 万像素。".into());
    }
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| format!("图片解码失败：{e}"))?;
    // 先约束解码输出，再读取 EXIF 方向；手机照片按拍摄方向显示，导出与预览一致。
    if decoder.total_bytes() > 128 * 1024 * 1024 {
        return Err("图片解码所需内存超过限制。".into());
    }
    let orientation = decoder
        .orientation()
        .map_err(|e| format!("图片方向信息无效：{e}"))?;
    let mut image =
        image::DynamicImage::from_decoder(decoder).map_err(|e| format!("图片解码失败：{e}"))?;
    image.apply_orientation(orientation);
    Ok(image.to_rgba8())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn png_import_preserves_alpha_and_rejects_invalid_data() {
        let image = RgbaImage::from_pixel(2, 3, Rgba([1, 2, 3, 70]));
        let mut png = Cursor::new(Vec::new());
        image.write_to(&mut png, ImageFormat::Png).unwrap();
        assert_eq!(decode_image(png.get_ref()).unwrap(), image);
        assert!(decode_image(b"not an image").is_err());
        assert!(decode_image(b"GIF89a").is_err());
        assert!(decode_image(&png.get_ref()[..20]).is_err());
        let huge = RgbaImage::new(4001, 4000);
        let mut png = Cursor::new(Vec::new());
        huge.write_to(&mut png, ImageFormat::Png).unwrap();
        assert!(decode_image(png.get_ref()).is_err());
    }

    /// 编码一段 GIF：每帧一种纯色，延时 `delay` 毫秒。
    fn gif(colors: &[[u8; 4]], delay: u32) -> Vec<u8> {
        use image::{codecs::gif::GifEncoder, Delay, Frame};
        let mut bytes = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut bytes);
            let frames = colors.iter().map(|c| {
                Frame::from_parts(RgbaImage::from_pixel(3, 2, Rgba(*c)), 0, 0, Delay::from_numer_denom_ms(delay, 1))
            });
            encoder.encode_frames(frames).unwrap();
        }
        bytes
    }

    #[test]
    fn animated_gif_decodes_every_frame_and_falls_back_to_the_first_frame_when_too_large() {
        let red = [255, 0, 0, 255];
        let blue = [0, 0, 255, 255];
        let bytes = gif(&[red, blue, red], 80);
        let pin = decode_pin_image(&bytes).unwrap();
        assert_eq!(pin.frames.len(), 3);
        assert!(!pin.limited);
        assert_eq!(pin.image.dimensions(), (3, 2));
        assert_eq!(pin.frames[1].image.get_pixel(1, 1).0, blue);
        assert!(pin.frames.iter().all(|f| f.delay_ms == 80));
        assert_eq!(pin.image, pin.frames[0].image);
        // 延时为 0 的帧按 100 ms 播放。
        assert!(decode_pin_image(&gif(&[red, blue], 0)).unwrap().frames.iter().all(|f| f.delay_ms == 100));
        // 单帧 GIF 与静态 PNG 都是静态贴图。
        let single = decode_pin_image(&gif(&[blue], 50)).unwrap();
        assert!(single.frames.is_empty() && single.image.get_pixel(0, 0).0 == blue);
        let mut png = Cursor::new(Vec::new());
        RgbaImage::from_pixel(2, 2, Rgba(red)).write_to(&mut png, ImageFormat::Png).unwrap();
        assert!(decode_pin_image(png.get_ref()).unwrap().frames.is_empty());
        // 超过帧数上限：只贴首帧并标记。
        let many: Vec<[u8; 4]> = (0..=MAX_FRAMES).map(|i| if i % 2 == 0 { red } else { blue }).collect();
        let limited = decode_pin_image(&gif(&many, 50)).unwrap();
        assert!(limited.limited && limited.frames.is_empty() && limited.image.get_pixel(0, 0).0 == red);
    }

    #[test]
    fn webp_import_keeps_transparency() {
        let image = RgbaImage::from_pixel(2, 3, Rgba([40, 80, 120, 70]));
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, ImageFormat::WebP).unwrap();
        assert_eq!(decode_image(bytes.get_ref()).unwrap(), image);
        assert!(decode_image(&bytes.get_ref()[..20]).is_err());
    }

    #[test]
    fn jpeg_import_applies_exif_orientation() {
        let image = image::RgbImage::from_pixel(2, 3, image::Rgb([40, 80, 120]));
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, ImageFormat::Jpeg).unwrap();
        let decoded = decode_image(bytes.get_ref()).unwrap();
        assert_eq!(decoded.dimensions(), (2, 3));
        assert!(decoded.pixels().all(|p| p.0[3] == 255));
        // SOI 后插入 EXIF APP1：小端 TIFF 的方向标签 6 表示顺时针旋转 90°。
        let exif = b"Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
        let mut oriented = vec![0xff, 0xd8, 0xff, 0xe1];
        oriented.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
        oriented.extend_from_slice(exif);
        oriented.extend_from_slice(&bytes.get_ref()[2..]);
        assert_eq!(
            decode_image(&oriented).unwrap(),
            image::imageops::rotate90(&decoded)
        );
        assert!(decode_image(&bytes.get_ref()[..20]).is_err());
    }

    #[test]
    fn file_import_uses_content_and_rejects_oversized_files() {
        // 文件名故意使用错误扩展名，验证解码器只依据内容判别格式。
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("photo.jpg");
        let image = RgbaImage::from_pixel(2, 3, Rgba([1, 2, 3, 70]));
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, ImageFormat::Png).unwrap();
        std::fs::write(&path, bytes.into_inner()).unwrap();
        assert_eq!(read_image(&path).unwrap(), image);
        File::create(&path)
            .unwrap()
            .set_len(MAX_FILE_BYTES + 1)
            .unwrap();
        assert!(read_image(&path).unwrap_err().contains("64 MiB"));
        assert!(read_image(&directory.path().join("missing.png")).is_err());
    }
}
