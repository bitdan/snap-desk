//! Windows 图片复制：编码在打开剪贴板之前完成，缩短系统资源占用时间。
//! 同时写入 PNG 与 CF_DIBV5（保留 alpha）。剪贴板必须有所有者窗口（空所有者会让写入失败），
//! 由外壳传入其常驻窗口的 HWND（截图浮层窗口）。
use image::{ImageFormat, RgbaImage};
use std::{io::Cursor, sync::Mutex, time::Duration};

static WRITER: Mutex<()> = Mutex::new(());

/// CF_DIBV5 使用正高度、从底向上的 BGRA；保留 alpha，兼容常见图片粘贴目标。
pub fn dib(image: &RgbaImage) -> Result<Vec<u8>, String> {
    let (width, height) = image.dimensions();
    let size = width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(4))
        .filter(|_| {
            width > 0 && height > 0 && width <= i32::MAX as u32 && height <= i32::MAX as u32
        })
        .ok_or("图片尺寸超出剪贴板支持范围。")?;
    let mut bytes = vec![0u8; 124];
    for (offset, value) in [
        (0, 124),
        (4, width),
        (8, height),
        (16, 3),
        (20, size),
        (40, 0x00ff0000),
        (44, 0x0000ff00),
        (48, 0x000000ff),
        (52, 0xff000000),
        (56, 0x73524742),
        (108, 4),
    ] {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    bytes[12..14].copy_from_slice(&1u16.to_le_bytes());
    bytes[14..16].copy_from_slice(&32u16.to_le_bytes());
    bytes.reserve(size as usize);
    for row in image.as_raw().chunks_exact(width as usize * 4).rev() {
        for pixel in row.chunks_exact(4) {
            bytes.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
        }
    }
    Ok(bytes)
}

/// 从现有后台截图/贴图线程调用；Open、Empty、Set、Close 始终发生于同一线程。
pub fn copy(owner: isize, image: &RgbaImage) -> Result<(), String> {
    let mut png = Cursor::new(Vec::new());
    image
        .write_to(&mut png, ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    copy_png(owner, image, png.get_ref())
}

/// 保存和复制同一张图片时复用已编码 PNG；像素仅用于兼容性 DIB，不再次编码。
pub fn copy_png(owner: isize, image: &RgbaImage, png: &[u8]) -> Result<(), String> {
    copy_png_with_file(owner, image, png, None)
}

/// 附带文件引用时写入的私有标记：本应用的剪贴板历史与贴图据此仍按图片处理，而不是当作复制了一个文件。
const WITH_FILE: &str = "SnapDeskCaptureWithFile";

/// 剪贴板里是否是本应用附带了文件的截图。
pub fn has_capture_with_file() -> bool {
    clipboard_win::register_format(WITH_FILE).is_some_and(|f| clipboard_win::raw::is_format_avail(f.get()))
}

/// 同 [`copy_png`]，另附 `file` 的文件引用（CF_HDROP）。粘贴成图片还是文件由目标程序决定；
/// 图片格式先写入，按顺序取第一种可用格式的程序会得到图片。
pub fn copy_png_with_file(owner: isize, image: &RgbaImage, png: &[u8], file: Option<&str>) -> Result<(), String> {
    let bitmap = dib(image)?;
    let format = clipboard_win::register_format("PNG").ok_or("无法注册 PNG 剪贴板格式。")?;
    let _writer = WRITER.lock().map_err(|e| e.to_string())?;
    let mut last = String::new();
    for delay in [0, 40, 80, 160] {
        if delay != 0 {
            std::thread::sleep(Duration::from_millis(delay));
        }
        // 每次重试重新打开。RAII 在成功和所有错误路径上都关闭剪贴板。
        let attempt = (|| -> Result<(), String> {
            let _clipboard =
                clipboard_win::Clipboard::new_for(owner as _).map_err(|e| e.to_string())?;
            clipboard_win::raw::empty().map_err(|e| e.to_string())?;
            clipboard_win::raw::set_without_clear(format.get(), png)
                .map_err(|e| e.to_string())?;
            // PNG 已写入即有可用输出，补充 DIB 失败不能重试清空已经成功的 PNG。
            if let Err(_error) = clipboard_win::raw::set_without_clear(17, &bitmap) {
                log::warn!("event=clipboard.dib_fallback_failed module=clipboard code=DIB_FALLBACK_FAILED");
            }
            // 图片已可用，文件引用失败同样只记录。先写标记：没有标记就不附文件，避免历史记成文件。
            if let Some(file) = file {
                let marked = clipboard_win::register_format(WITH_FILE)
                    .is_some_and(|f| clipboard_win::raw::set_without_clear(f.get(), &[1]).is_ok());
                if !marked || clipboard_win::raw::set_file_list_with(&[file], clipboard_win::options::NoClear).is_err() {
                    log::warn!("event=clipboard.capture_file_failed module=clipboard");
                }
            }
            Ok(())
        })();
        match attempt {
            Ok(()) => return Ok(()),
            Err(error) => last = error,
        }
    }
    Err(format!("复制图片自动重试后仍失败：{last}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dib_preserves_dimensions_orientation_channels_and_alpha() {
        let image = RgbaImage::from_raw(1, 2, vec![1, 2, 3, 4, 5, 6, 7, 8]).unwrap();
        let bytes = dib(&image).unwrap();
        assert_eq!(bytes.len(), 132);
        assert_eq!(&bytes[4..12], &[1, 0, 0, 0, 2, 0, 0, 0]);
        assert_eq!(&bytes[12..16], &[1, 0, 32, 0]);
        assert_eq!(&bytes[124..], &[7, 6, 5, 8, 3, 2, 1, 4]);
        assert!(dib(&RgbaImage::new(0, 1)).is_err());
    }
}
