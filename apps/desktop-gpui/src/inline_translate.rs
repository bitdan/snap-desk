//! 原地翻译：截图浮层与贴图共用。识别原图（标注不参与）→ 按段落布局（`overlay::layout`，缺定位框时
//! 按行序铺满整张图）→ 分批翻译 → 取色、拟合字号，得到一组覆盖块交给标注编辑器
//! （`Editor::translation_overlay`）。译文就是普通标注，可撤销、移动、双击改字。
//! 开启“由大模型直接识别截图”时，识别、分段和翻译都由大模型完成，不启动 OCR 引擎；
//! 模型给的位置只当线索，再按原图的文字像素校准（`text_lines::align`）。
use crate::annotate::OverlayBlock;
use gpui_kit::AsyncApp;
use image::RgbaImage;
use snap_core::{
    annotations::edit::Bounds as ImageBounds,
    recognition::{
        overlay::{self, Paragraph},
        providers::{self, TranslationRequest},
        text_lines,
        translation::AiSettings,
    },
    settings::Settings,
};
use std::sync::Arc;

/// 单次翻译请求的段数与字节上限（`TranslationRequest::validate` 允许 50 段、32 KB）。
const BATCH_TEXTS: usize = 50;
const BATCH_BYTES: usize = 30_000;

/// 当前设置的翻译服务与密钥编号；未配置时立即返回错误，不必先识别。
pub(crate) fn config(settings: &Settings) -> Result<(AiSettings, Vec<String>), String> {
    let ai = snap_core::recognition::services::translation_config(settings).and_then(|ai| ai.ready().map(|_| ai))?;
    let keys = snap_core::recognition::services::key_ids(settings, &ai.service_id);
    Ok((ai, keys))
}

/// 识别并翻译 `image`，返回平移 `origin` 后（编辑器坐标）的覆盖块。
pub(crate) async fn blocks(
    cx: &mut AsyncApp,
    image: Arc<RgbaImage>,
    ai: AiSettings,
    keys: Vec<String>,
    origin: (f64, f64),
) -> Result<Vec<OverlayBlock>, String> {
    if ai.direct_image {
        return image_blocks(cx, image, ai, keys, origin).await;
    }
    let ocr = cx.update(|cx| crate::recognition::recognize_text(cx, image.clone())).await?;
    let paragraphs = overlay::layout(&ocr.lines, ocr.image_width, ocr.image_height);
    if paragraphs.is_empty() {
        return Err("没有识别到文字。".into());
    }
    let texts = translate_all(ai, paragraphs.iter().map(|p| p.text.clone()).collect(), keys).await?;
    let blocks = cx
        .background_executor()
        .spawn(async move { translation_blocks(&image, (ocr.image_width, ocr.image_height), &paragraphs, texts, origin) })
        .await?;
    if blocks.is_empty() {
        return Err("翻译服务没有返回译文。".into());
    }
    log::info!("event=gpui.inline_translate_finished lines={} blocks={}", ocr.lines.len(), blocks.len());
    Ok(blocks)
}

/// 把图片直接交给大模型；失败时不改用 OCR 引擎，由用户决定重试或关闭开关。
async fn image_blocks(
    cx: &mut AsyncApp,
    image: Arc<RgbaImage>,
    ai: AiSettings,
    keys: Vec<String>,
    origin: (f64, f64),
) -> Result<Vec<OverlayBlock>, String> {
    let source = image.clone();
    let encoded = cx.background_executor().spawn(async move { providers::image::encode(&source) }).await?;
    let found = providers::spawn_translate_image(ai, encoded, keys).await?;
    let count = found.len();
    let blocks = cx
        .background_executor()
        .spawn(async move {
            let size = image.dimensions();
            let (paragraphs, texts) = image_paragraphs(found, &image);
            translation_blocks(&image, size, &paragraphs, texts, origin)
        })
        .await?;
    log::info!("event=gpui.inline_translate_finished lines={count} blocks={}", blocks.len());
    Ok(blocks)
}

/// 大模型返回的相对位置换算为原图像素，再贴到图中真实的文字行上；
/// 配不上文字行的段落（如照片里的字）沿用模型的位置，行高由段落高度和原文行数得出。
fn image_paragraphs(found: Vec<providers::image::ImageBlock>, image: &RgbaImage) -> (Vec<Paragraph>, Vec<String>) {
    let (width, height) = (image.width() as f32, image.height() as f32);
    let (places, texts): (Vec<_>, Vec<_>) = found
        .into_iter()
        .map(|block| {
            let r = block.rect;
            let rect = overlay::Rect { x: r.x * width, y: r.y * height, width: r.width * width, height: r.height * height };
            ((rect, block.lines.max(1)), block.text)
        })
        .unzip();
    let aligned = text_lines::align(image, &places);
    log::info!("event=gpui.image_translate_aligned blocks={} matched={}", places.len(), aligned.iter().flatten().count());
    let paragraphs = places
        .into_iter()
        .zip(aligned)
        .map(|((rect, lines), aligned)| {
            let (rect, line_height) = aligned.map_or((rect, rect.height / lines as f32), |a| (a.rect, a.line_height));
            Paragraph { text: String::new(), rect, line_height }
        })
        .collect();
    (paragraphs, texts)
}

/// 段落按请求上限分批、依次翻译，译文顺序与原文一致。
async fn translate_all(ai: AiSettings, texts: Vec<String>, keys: Vec<String>) -> Result<Vec<String>, String> {
    let mut out = Vec::with_capacity(texts.len());
    for batch in batches(&texts) {
        let request = TranslationRequest {
            texts: batch.to_vec(),
            source_language: None,
            target_language: ai.target_language.clone(),
            from_ocr: true,
        };
        request.validate()?;
        let translated = providers::spawn_translate(ai.clone(), request, keys.clone()).await?;
        if translated.len() != batch.len() {
            return Err("翻译服务返回的段数与原文不符，请重试。".into());
        }
        out.extend(translated);
    }
    Ok(out)
}

fn batches(texts: &[String]) -> Vec<&[String]> {
    let mut out = Vec::new();
    let (mut start, mut bytes) = (0, 0);
    for (i, text) in texts.iter().enumerate() {
        if i > start && (i - start >= BATCH_TEXTS || bytes + text.len() > BATCH_BYTES) {
            out.push(&texts[start..i]);
            (start, bytes) = (i, 0);
        }
        bytes += text.len();
    }
    if start < texts.len() {
        out.push(&texts[start..]);
    }
    out
}

/// 原地翻译的各段：段落框从识别坐标换算到原图像素后取色、拟合字号，再平移到编辑器坐标。
/// 识别坐标与原图宽高比不一致（被裁剪或变形）或段数不符时返回错误；空译文的段落保留原文。
pub(crate) fn translation_blocks(
    image: &RgbaImage,
    ocr_size: (u32, u32),
    paragraphs: &[Paragraph],
    texts: Vec<String>,
    origin: (f64, f64),
) -> Result<Vec<OverlayBlock>, String> {
    use snap_core::recognition::overlay;
    let sx = image.width() as f32 / ocr_size.0.max(1) as f32;
    let sy = image.height() as f32 / ocr_size.1.max(1) as f32;
    if (sx - sy).abs() > sx.max(sy) * 0.02 {
        return Err("识别坐标与原图比例不符，无法原地翻译。".into());
    }
    if texts.len() != paragraphs.len() {
        return Err("翻译服务返回的段数与原文不符，请重试。".into());
    }
    let mut blocks = Vec::new();
    for (paragraph, text) in paragraphs.iter().zip(texts) {
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let r = paragraph.rect;
        let rect = overlay::Rect { x: r.x * sx, y: r.y * sy, width: r.width * sx, height: r.height * sy };
        let colors = overlay::sample_colors(image, rect);
        let (font, _) = overlay::fit_text(text, rect.width, rect.height, paragraph.line_height * sy, 8.0, &overlay::estimate_width);
        // 文字标注最多 500 字：超长译文按句切成几块，同一字号上下堆叠在原段落框里。
        let chunks = split_text(text, TEXT_LIMIT);
        let heights: Vec<f32> = chunks
            .iter()
            .map(|chunk| {
                let (_, lines) = overlay::fit_text(chunk, rect.width, f32::INFINITY, font / 0.85, font, &overlay::estimate_width);
                lines.len().max(1) as f32 * font * overlay::LINE_SPACING
            })
            .collect();
        let count = chunks.len();
        let mut y = rect.y;
        for (index, (chunk, mut height)) in chunks.into_iter().zip(heights).enumerate() {
            // 估算高度合计不足原段落框时，最后一块延伸到框底，底色把原文全部盖住。
            if index + 1 == count {
                height = height.max(rect.y + rect.height - y);
            }
            blocks.push(OverlayBlock {
                bounds: ImageBounds {
                    x: origin.0 + f64::from(rect.x),
                    y: origin.1 + f64::from(y),
                    width: f64::from(rect.width),
                    height: f64::from(height),
                },
                text: chunk,
                font_size: f64::from(font),
                foreground: colors.foreground,
                background: colors.background,
            });
            y += height;
        }
    }
    Ok(blocks)
}

/// 单个文字标注的字数上限（与 `snap_core::annotations` 校验一致）。
const TEXT_LIMIT: usize = 500;

/// 把文字切成每块不超过 `limit` 个字符：优先在句末标点或换行之后断开，块内找不到时硬切。
fn split_text(text: &str, limit: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut chunks = Vec::new();
    let mut start = 0;
    while chars.len() - start > limit {
        let window = &chars[start..start + limit];
        let cut = window
            .iter()
            .rposition(|c| matches!(c, '。' | '！' | '？' | '；' | '.' | '!' | '?' | ';' | '\n'))
            .filter(|&i| i >= limit / 3)
            .map_or(limit, |i| i + 1);
        chunks.push(chars[start..start + cut].iter().collect::<String>());
        start += cut;
    }
    chunks.push(chars[start..].iter().collect());
    chunks.into_iter().map(|c| c.trim().to_owned()).filter(|c| !c.is_empty()).collect()
}

#[cfg(test)]
mod translation_tests {
    // 不能 `use super::*`：gpui 的 `test` 宏会遮蔽标准库 #[test]。
    use super::{split_text, translation_blocks};
    use image::RgbaImage;
    use snap_core::recognition::overlay::{Paragraph, Rect as OcrRect};

    fn page() -> RgbaImage {
        // 白底，(20,20)–(220,60) 一段深色“文字”。
        RgbaImage::from_fn(400, 200, |x, y| {
            let ink = (20..220).contains(&x) && (20..60).contains(&y) && (x + y) % 3 == 0;
            image::Rgba(if ink { [20, 20, 20, 255] } else { [255, 255, 255, 255] })
        })
    }

    fn paragraph() -> Paragraph {
        // 识别引擎把图片缩小了一半。
        Paragraph { text: "Hello world".into(), rect: OcrRect { x: 10.0, y: 10.0, width: 100.0, height: 20.0 }, line_height: 20.0 }
    }

    /// 段落框按识别缩放换算回原图，再平移到选区在整屏截图里的位置；底色取白、字色取深色。
    #[test]
    fn blocks_map_ocr_boxes_to_editor_coordinates_and_sample_colors() {
        let blocks = translation_blocks(&page(), (200, 100), &[paragraph()], vec![" 你好，世界 ".into()], (1000.0, 500.0)).unwrap();
        assert_eq!(blocks.len(), 1);
        let b = &blocks[0];
        assert_eq!((b.bounds.x, b.bounds.y, b.bounds.width, b.bounds.height), (1020.0, 520.0, 200.0, 40.0));
        assert_eq!(b.text, "你好，世界");
        assert_eq!(b.background, [255, 255, 255]);
        assert!(b.foreground.iter().all(|&c| c < 128));
        assert!((8.0..=40.0).contains(&b.font_size));
    }

    /// 比例不符、段数不符时报错，不再交回翻译窗口；空译文的段落保留原文。
    #[test]
    fn blocks_report_errors_when_overlay_would_be_wrong() {
        let p = [paragraph()];
        assert!(translation_blocks(&page(), (300, 100), &p, vec!["x".into()], (0.0, 0.0)).is_err());
        assert!(translation_blocks(&page(), (200, 100), &p, vec![], (0.0, 0.0)).is_err());
        assert_eq!(translation_blocks(&page(), (200, 100), &p, vec!["  ".into()], (0.0, 0.0)).unwrap().len(), 0);
    }

    /// 超过 500 字的译文拆成几块：每块不超过上限、上下相接、同一字号，合起来覆盖整个段落框。
    #[test]
    fn long_translations_split_into_stacked_blocks() {
        let text = "这是一句很长的译文。".repeat(120);
        let blocks = translation_blocks(&page(), (200, 100), &[paragraph()], vec![text.clone()], (0.0, 0.0)).unwrap();
        assert!(blocks.len() >= 3);
        assert!(blocks.iter().all(|b| b.text.chars().count() <= 500 && b.text.ends_with('。')));
        assert_eq!(blocks.iter().map(|b| b.text.as_str()).collect::<String>(), text);
        for pair in blocks.windows(2) {
            assert!((pair[0].bounds.y + pair[0].bounds.height - pair[1].bounds.y).abs() < 1e-6);
            assert_eq!(pair[0].font_size, pair[1].font_size);
        }
        let last = blocks.last().unwrap();
        assert!(last.bounds.y + last.bounds.height >= 60.0 - 1e-6);
    }

    #[test]
    fn model_positions_map_to_image_pixels() {
        let found = vec![snap_core::recognition::providers::image::ImageBlock {
            rect: OcrRect { x: 0.05, y: 0.1, width: 0.5, height: 0.2 },
            lines: 2,
            text: "你好".into(),
        }];
        let (paragraphs, texts) = super::image_paragraphs(found, &RgbaImage::from_pixel(400, 200, image::Rgba([255; 4])));
        let r = paragraphs[0].rect;
        assert_eq!((r.x, r.y, r.width, r.height), (20.0, 20.0, 200.0, 40.0));
        assert_eq!(paragraphs[0].line_height, 20.0);
        let blocks = translation_blocks(&page(), (400, 200), &paragraphs, texts, (1000.0, 500.0)).unwrap();
        assert_eq!((blocks[0].bounds.x, blocks[0].bounds.y, blocks[0].text.as_str()), (1020.0, 520.0, "你好"));
    }

    #[test]
    fn batches_respect_count_and_byte_limits() {
        let texts: Vec<String> = (0..120).map(|_| "x".into()).collect();
        assert_eq!(super::batches(&texts).iter().map(|b| b.len()).collect::<Vec<_>>(), vec![50, 50, 20]);
        let big: Vec<String> = (0..3).map(|_| "y".repeat(20_000)).collect();
        assert_eq!(super::batches(&big).len(), 3);
        assert!(super::batches(&[]).is_empty());
    }

    #[test]
    fn split_text_hard_cuts_without_punctuation() {
        let chunks = split_text(&"字".repeat(1001), 500);
        assert_eq!(chunks.iter().map(|c| c.chars().count()).collect::<Vec<_>>(), vec![500, 500, 1]);
    }
}
