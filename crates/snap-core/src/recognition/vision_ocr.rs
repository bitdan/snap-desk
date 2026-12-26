//! macOS 系统 OCR：Apple Vision 的 VNRecognizeTextRequest，直接识别内存位图，不写临时文件。
//!
//! Vision 的框坐标是归一化值、原点在左下角；这里换算为裁剪原图的像素坐标（原点左上）。
use super::{ocr::{OcrLine, OcrResult, PolygonPoint, APPLE_VISION_ENGINE}, ocr_config::OcrLanguage};
use crate::macos::{array_items, ns_array, ns_string, rust_string, Id};
use objc2::{
    class,
    encode::{Encode, Encoding},
    msg_send,
    rc::{Allocated, Retained},
    runtime::{AnyObject, Bool},
};
use std::ffi::c_void;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
    fn CGColorSpaceRelease(space: *mut c_void);
    fn CGDataProviderCreateWithData(
        info: *mut c_void,
        data: *const c_void,
        size: usize,
        release: *const c_void,
    ) -> *mut c_void;
    fn CGDataProviderRelease(provider: *mut c_void);
    fn CGImageCreate(
        width: usize,
        height: usize,
        bits_per_component: usize,
        bits_per_pixel: usize,
        bytes_per_row: usize,
        space: *mut c_void,
        bitmap_info: u32,
        provider: *mut c_void,
        decode: *const f64,
        interpolate: bool,
        intent: i32,
    ) -> *mut c_void;
    fn CGImageRelease(image: *mut c_void);
}

/// 传给 Objective-C 的 CGImageRef；声明为 `^{CGImage=}` 以匹配方法签名的类型编码。
#[repr(transparent)]
#[derive(Clone, Copy)]
struct CGImageRef(*mut c_void);
unsafe impl Encode for CGImageRef {
    const ENCODING: Encoding = Encoding::Pointer(&Encoding::Struct("CGImage", &[]));
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGPoint {
    x: f64,
    y: f64,
}
unsafe impl Encode for CGPoint {
    const ENCODING: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGSize {
    width: f64,
    height: f64,
}
unsafe impl Encode for CGSize {
    const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}
unsafe impl Encode for CGRect {
    const ENCODING: Encoding = Encoding::Struct("CGRect", &[CGPoint::ENCODING, CGSize::ENCODING]);
}

/// 内存位图包装成 CGImage：像素缓冲由调用方持有，CGImage 释放前不得丢弃。
struct Bitmap {
    image: *mut c_void,
}
impl Bitmap {
    fn new(pixels: &image::RgbImage) -> Result<Self, String> {
        let (width, height) = (pixels.width() as usize, pixels.height() as usize);
        unsafe {
            let space = CGColorSpaceCreateDeviceRGB();
            let provider = CGDataProviderCreateWithData(
                std::ptr::null_mut(),
                pixels.as_raw().as_ptr() as *const c_void,
                pixels.as_raw().len(),
                std::ptr::null(),
            );
            // 8 位 RGB、无 Alpha（kCGImageAlphaNone = 0），默认渲染意图。
            let image = CGImageCreate(
                width,
                height,
                8,
                24,
                width * 3,
                space,
                0,
                provider,
                std::ptr::null(),
                false,
                0,
            );
            CGDataProviderRelease(provider);
            CGColorSpaceRelease(space);
            if image.is_null() {
                return Err("系统 OCR 无法读取图片。".into());
            }
            Ok(Self { image })
        }
    }
}
impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe { CGImageRelease(self.image) }
    }
}

fn new_request() -> Result<Retained<AnyObject>, String> {
    let request: Option<Retained<AnyObject>> =
        unsafe { msg_send![class!(VNRecognizeTextRequest), new] };
    request.ok_or_else(|| "无法创建 Apple Vision 文字识别请求。".into())
}

/// 系统支持的识别语言（随系统版本更新）；名称按当前界面区域本地化。
pub fn languages() -> Result<Vec<OcrLanguage>, String> {
    let request = new_request()?;
    objc2::rc::autoreleasepool(|_| unsafe {
        let mut error: Id = std::ptr::null_mut();
        let tags: Id = msg_send![
            &*request,
            supportedRecognitionLanguagesAndReturnError: &mut error as *mut Id
        ];
        if tags.is_null() {
            return Err("无法读取 Apple Vision 支持的识别语言。".into());
        }
        let locale: Id = msg_send![class!(NSLocale), currentLocale];
        Ok(array_items(tags)
            .into_iter()
            .filter_map(|tag| {
                let code = rust_string(tag)?;
                let name: Id = msg_send![locale, localizedStringForLocaleIdentifier: tag];
                Some(OcrLanguage {
                    name: rust_string(name).unwrap_or_else(|| code.clone()),
                    tag: code,
                })
            })
            .collect())
    })
}

/// Vision 定位框，单位为裁剪原图像素。
#[derive(Clone, Copy)]
struct TextBounds {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

struct GridRow {
    top: f32,
    bottom: f32,
    height: f32,
    columns: Vec<TextBounds>,
}

/// 用共同交叠的高度判断同行，避免把逐个相交的框连成一行。只接受有明显列间距的短文本。
fn grid_row<T>(lines: &[(TextBounds, T)]) -> Option<GridRow> {
    let mut row = GridRow {
        top: f32::INFINITY,
        bottom: f32::NEG_INFINITY,
        height: 0.0,
        columns: Vec::with_capacity(lines.len()),
    };
    let mut shared_top = f32::NEG_INFINITY;
    let mut shared_bottom = f32::INFINITY;
    for &(bounds, _) in lines {
        let TextBounds {
            left,
            top,
            right,
            bottom,
        } = bounds;
        let height = bottom - top;
        let width = right - left;
        if ![left, top, right, bottom].into_iter().all(f32::is_finite)
            || height <= 0.0
            || width <= 0.0
            || width > 8.0 * height
        {
            return None;
        }
        row.top = row.top.min(top);
        row.bottom = row.bottom.max(bottom);
        row.height = row.height.max(height);
        shared_top = shared_top.max(top);
        shared_bottom = shared_bottom.min(bottom);
        row.columns.push(bounds);
    }
    if shared_bottom - shared_top < row.height * (2.0 / 3.0) {
        return None;
    }
    row.columns.sort_by(|a, b| a.left.total_cmp(&b.left));
    row.columns
        .windows(2)
        .all(|pair| pair[1].left - pair[0].right >= row.height / 2.0)
        .then_some(row)
}

/// 保留 Vision 结果原有的顶部排序和 4 像素同行规则。只有相邻且分开的短文本行能证实至少三列
/// 对齐时，才按定位框交叠合并误拆的行；这样不会普遍改变独立栏或普通段落的顺序。
fn reading_order<T>(mut lines: Vec<(TextBounds, T)>) -> Vec<T> {
    if lines.is_empty() {
        return Vec::new();
    }
    lines.sort_by(|a, b| a.0.top.total_cmp(&b.0.top));
    let mut starts = vec![0];
    let mut row_top = lines[0].0.top;
    for (index, (bounds, _)) in lines.iter().enumerate().skip(1) {
        if bounds.top - row_top >= 4.0 {
            starts.push(index);
            row_top = bounds.top;
        }
    }
    starts.push(lines.len());

    // 参考行须已经按 4 像素规则成行。仅合并它附近的整组行，避免移走组内单个文字框。
    let mut join_boundary = vec![false; starts.len()];
    for (index, pair) in starts.windows(2).enumerate() {
        let (start, end) = (pair[0], pair[1]);
        let column_count = end - start;
        if column_count < 3 || join_boundary[index] || join_boundary[index + 1] {
            continue;
        }
        let Some(reference) = grid_row(&lines[start..end]) else {
            continue;
        };
        let neighbors = [
            start.checked_sub(column_count).map(|from| from..start),
            end.checked_add(column_count).map(|to| end..to),
        ];
        for range in neighbors.into_iter().flatten() {
            let (Ok(first), Ok(last)) = (
                starts.binary_search(&range.start),
                starts.binary_search(&range.end),
            ) else {
                continue;
            };
            if last - first < 2 || join_boundary[first..=last].contains(&true) {
                continue;
            }
            let Some(candidate) = grid_row(&lines[range]) else {
                continue;
            };
            let row_gap = (candidate.top - reference.bottom).max(reference.top - candidate.bottom);
            let tolerance = reference.height.min(candidate.height) / 2.0;
            if row_gap < tolerance {
                continue;
            }
            let mut columns = reference.columns.iter().zip(&candidate.columns);
            let aligned_left = columns
                .clone()
                .all(|(a, b)| (a.left - b.left).abs() <= tolerance);
            if aligned_left
                || columns.all(|(a, b)| {
                    let center_delta = (a.left + a.right) / 2.0 - (b.left + b.right) / 2.0;
                    center_delta.abs() <= tolerance
                })
            {
                join_boundary[first + 1..last].fill(true);
            }
        }
    }

    let mut start = 0;
    for (index, end) in starts.into_iter().enumerate().skip(1) {
        if !join_boundary[index] {
            lines[start..end].sort_by(|a, b| a.0.left.total_cmp(&b.0.left));
            start = end;
        }
    }
    lines.into_iter().map(|(_, value)| value).collect()
}

pub(super) fn recognize(
    image: &image::RgbaImage,
    language: &str,
    request_id: String,
) -> Result<OcrResult, String> {
    super::ocr::validate_image(image)?;
    // 透明区域铺白底，避免被当成黑色背景影响识别。
    let pixels = crate::export::white_background(image);
    let bitmap = Bitmap::new(&pixels)?;
    let request = new_request()?;
    let (width, height) = (image.width() as f32, image.height() as f32);
    let lines: Vec<(TextBounds, OcrLine)> = objc2::rc::autoreleasepool(|_| unsafe {
        // VNRequestTextRecognitionLevelAccurate = 0：截图文字通常不多，优先准确率。
        let _: () = msg_send![&*request, setRecognitionLevel: 0isize];
        let _: () = msg_send![&*request, setUsesLanguageCorrection: Bool::YES];
        if language == "auto" {
            let _: () = msg_send![&*request, setAutomaticallyDetectsLanguage: Bool::YES];
        } else {
            let tags = ns_array(&[ns_string(language)]);
            let _: () = msg_send![&*request, setRecognitionLanguages: tags];
        }
        let options: Id = msg_send![class!(NSDictionary), dictionary];
        let allocated: Allocated<AnyObject> = msg_send![class!(VNImageRequestHandler), alloc];
        let handler: Option<Retained<AnyObject>> = msg_send![
            allocated,
            initWithCGImage: CGImageRef(bitmap.image),
            options: options
        ];
        let handler = handler.ok_or("无法创建 Apple Vision 识别任务。")?;
        let requests = ns_array(&[Retained::as_ptr(&request) as Id]);
        let mut error: Id = std::ptr::null_mut();
        let performed: Bool =
            msg_send![&*handler, performRequests: requests, error: &mut error as *mut Id];
        if !performed.as_bool() {
            return Err("Apple Vision 文字识别失败。".to_string());
        }
        let results: Id = msg_send![&*request, results];
        let mut lines = Vec::new();
        for observation in array_items(results) {
            let candidates: Id = msg_send![observation, topCandidates: 1usize];
            let Some(&candidate) = array_items(candidates).first() else {
                continue;
            };
            let text_object: Id = msg_send![candidate, string];
            let Some(text) = rust_string(text_object).filter(|t| !t.trim().is_empty()) else {
                continue;
            };
            let confidence: f32 = msg_send![candidate, confidence];
            let rect: CGRect = msg_send![observation, boundingBox];
            let left = (rect.origin.x as f32 * width).clamp(0.0, width);
            let right = ((rect.origin.x + rect.size.width) as f32 * width).clamp(0.0, width);
            let top = ((1.0 - (rect.origin.y + rect.size.height)) as f32 * height).clamp(0.0, height);
            let bottom = ((1.0 - rect.origin.y) as f32 * height).clamp(0.0, height);
            let polygon = [(left, top), (right, top), (right, bottom), (left, bottom)]
                .into_iter()
                .map(|(x, y)| PolygonPoint { x, y })
                .collect();
            lines.push((
                TextBounds {
                    left,
                    top,
                    right,
                    bottom,
                },
                OcrLine {
                    id: String::new(),
                    text,
                    confidence: confidence.is_finite().then_some(confidence),
                    polygon: Some(polygon),
                    language: (language != "auto").then(|| language.to_string()),
                    order: 0,
                    paragraph_id: None,
                },
            ));
        }
        Ok::<_, String>(lines)
    })?;
    drop(bitmap);
    let lines: Vec<OcrLine> = reading_order(lines)
        .into_iter()
        .enumerate()
        .map(|(order, mut line)| {
            line.id = format!("line-{:04}", order + 1);
            line.order = order;
            line
        })
        .collect();
    Ok(OcrResult {
        request_id,
        provider: APPLE_VISION_ENGINE.into(),
        selected_engine: None,
        image_width: image.width(),
        image_height: image.height(),
        full_text: lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        lines,
        elapsed_ms: 0,
        warnings: vec![],
        auto_copy: false,
        merge_lines: false,
    })
}

#[cfg(test)]
mod tests {
    use super::{reading_order, TextBounds};

    fn observed(text: &str, left: f32, top: f32, width: f32, height: f32) -> (TextBounds, &str) {
        (
            TextBounds {
                left,
                top,
                right: left + width,
                bottom: top + height,
            },
            text,
        )
    }

    #[test]
    fn lines_follow_rows_then_columns() {
        let lines = vec![
            observed("c", 5.0, 30.0, 10.0, 10.0),
            observed("b", 50.0, 1.0, 10.0, 10.0),
            observed("a", 10.0, 0.0, 10.0, 10.0),
            observed("d", 1.0, 31.0, 10.0, 10.0),
        ];
        assert_eq!(reading_order(lines), ["a", "b", "d", "c"]);
    }

    const GRID_TEXT: [&str; 9] = [
        "English",
        "French",
        "Chinese",
        "Italian",
        "German",
        "Spanish",
        "Japanese",
        "Korean",
        "Portuguese",
    ];

    fn grid(italian_top: f32, scale: f32) -> Vec<(TextBounds, &'static str)> {
        [
            ("Spanish", 230.0, 47.0, 75.0, 21.0),
            ("German", 120.0, 45.0, 70.0, 22.0),
            ("Korean", 120.0, 85.0, 63.0, 22.0),
            ("English", 10.0, 5.0, 60.0, 22.0),
            ("Italian", 10.0, italian_top, 49.0, 16.0),
            ("Japanese", 10.0, 85.0, 68.0, 22.0),
            ("Portuguese", 230.0, 85.0, 90.0, 22.0),
            ("Chinese", 230.0, 5.0, 64.0, 22.0),
            ("French", 120.0, 5.0, 57.0, 22.0),
        ]
        .into_iter()
        .map(|(label, x, y, w, h)| observed(label, x * scale, y * scale, w * scale, h * scale))
        .collect()
    }

    #[test]
    fn grid_order_handles_same_row_top_edge_drift() {
        for scale in [1.0, 2.0] {
            assert_eq!(reading_order(grid(51.0, scale)), GRID_TEXT);
        }
    }

    #[test]
    fn grid_order_handles_centered_labels_of_different_widths() {
        let mut lines = grid(51.0, 1.0);
        for (bounds, label) in &mut lines {
            if *label == "German" {
                bounds.right = bounds.left + 100.0;
            }
            let offset = 50.0 - (bounds.right - bounds.left) / 2.0;
            bounds.left += offset;
            bounds.right += offset;
        }
        assert_eq!(reading_order(lines), GRID_TEXT);
    }

    #[test]
    fn keeps_order_of_the_aligned_grid_control() {
        assert_eq!(reading_order(grid(45.0, 1.0)), GRID_TEXT);
    }

    #[test]
    fn keeps_ordinary_wrapped_lines() {
        let lines = vec![
            observed("wrapped line", 0.0, 22.0, 130.0, 18.0),
            observed("last line", 0.0, 42.0, 98.0, 18.0),
            observed("indented first line", 24.0, 5.0, 190.0, 18.0),
        ];
        assert_eq!(
            reading_order(lines),
            ["indented first line", "wrapped line", "last line"],
        );
    }

    #[test]
    fn keeps_independent_columns_with_staggered_lines() {
        let lines = vec![
            observed("left 2", 0.0, 56.0, 205.0, 20.0),
            observed("right 2", 480.0, 51.0, 180.0, 20.0),
            observed("center 2", 240.0, 50.0, 150.0, 20.0),
            observed("left 1", 0.0, 10.0, 185.0, 20.0),
            observed("center 1", 240.0, 10.0, 162.0, 20.0),
            observed("right 1", 480.0, 10.0, 190.0, 20.0),
        ];
        assert_eq!(
            reading_order(lines),
            ["left 1", "center 1", "right 1", "center 2", "right 2", "left 2"],
        );
    }

    #[test]
    fn keeps_two_independent_columns_of_short_labels() {
        let lines = vec![
            observed("left 2", 0.0, 56.0, 50.0, 20.0),
            observed("right 2", 240.0, 50.0, 60.0, 20.0),
            observed("left 1", 0.0, 10.0, 54.0, 20.0),
            observed("right 1", 240.0, 10.0, 58.0, 20.0),
        ];
        assert_eq!(reading_order(lines), ["left 1", "right 1", "right 2", "left 2"]);
    }

    #[test]
    fn a_staggered_row_without_aligned_neighbors_keeps_order() {
        let lines = vec![
            observed("Italian", 10.0, 51.0, 49.0, 16.0),
            observed("German", 120.0, 45.0, 70.0, 22.0),
            observed("Spanish", 230.0, 47.0, 75.0, 21.0),
        ];
        assert_eq!(reading_order(lines), ["German", "Spanish", "Italian"]);
    }
}
