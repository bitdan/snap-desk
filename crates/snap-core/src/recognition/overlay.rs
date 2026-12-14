//! 原地翻译（截图与贴图）“覆盖原文”的纯逻辑：识别行合并为段落、原图取色与译文排版。
//!
//! 坐标单位均为识别输入图片的像素（`OcrResult::image_width/height` 所在坐标系）；
//! 界面层按显示缩放比换算后绘制。[`layout`] 供原地翻译使用，缺坐标或倾斜时也给出可覆盖的布局。
use super::ocr::{OcrLine, merge_lines};
use image::RgbaImage;

/// 译文行距（字号的倍数）。
pub const LINE_SPACING: f32 = 1.2;

/// 轴对齐矩形（识别像素）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// 一个覆盖段落：合并后的原文、外接框与中位行高。
#[derive(Clone, Debug, PartialEq)]
pub struct Paragraph {
    pub text: String,
    pub rect: Rect,
    pub line_height: f32,
}

/// 覆盖块的背景色与文字色（RGB）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colors {
    pub background: [u8; 3],
    pub foreground: [u8; 3],
}

fn line_rect(line: &OcrLine) -> Option<Rect> {
    let points = line.polygon.as_ref()?;
    if points.len() < 3 || points.iter().any(|p| !p.x.is_finite() || !p.y.is_finite()) {
        return None;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in points {
        x0 = x0.min(p.x);
        y0 = y0.min(p.y);
        x1 = x1.max(p.x);
        y1 = y1.max(p.y);
    }
    Some(Rect { x: x0, y: y0, width: x1 - x0, height: y1 - y0 })
}

/// 原地翻译单段原文的字数上限：更长的段落拆开，单次请求不会超出服务限制。
const LAYOUT_CHARS: usize = 1200;

/// 截图 / 贴图原地翻译的段落布局，总能给出可覆盖的结果（没有文字时为空）：
/// - 每行都有定位框时把相邻行合段（行高相近、上下间距小且水平方向重叠，逐行翻译会把句子拆碎），
///   章节编号标题与短标题单独成段，倾斜或竖排的行用外接框，段数不设上限；
/// - 有行缺少定位框（引擎不返回坐标）时按阅读顺序把整张图从上到下切成几条，每条按行数分得高度。
///
/// `width` / `height` 是识别坐标系的图片尺寸。
pub fn layout(lines: &[OcrLine], width: u32, height: u32) -> Vec<Paragraph> {
    let mut sorted: Vec<&OcrLine> = lines.iter().filter(|l| !l.text.trim().is_empty()).collect();
    sorted.sort_by_key(|l| l.order);
    let boxed: Option<Vec<_>> = sorted
        .iter()
        .map(|line| line_rect(line).filter(|r| r.width > 0.0 && r.height > 0.0).map(|r| (*line, r)))
        .collect();
    match boxed {
        Some(boxed) => group(boxed, LAYOUT_CHARS),
        None => stacked(&sorted, width.max(1) as f32, height.max(1) as f32),
    }
}

/// 没有定位框：相邻行按字数凑成不超过上限的几条，自上而下占满图片（左右各留 2%）。
fn stacked(lines: &[&OcrLine], width: f32, height: f32) -> Vec<Paragraph> {
    if lines.is_empty() {
        return Vec::new();
    }
    let slot = height / lines.len() as f32;
    let mut out = Vec::new();
    let mut start = 0;
    while start < lines.len() {
        let mut end = start;
        let mut chars = 0;
        while end < lines.len() && (end == start || chars + lines[end].text.chars().count() <= LAYOUT_CHARS) {
            chars += lines[end].text.chars().count();
            end += 1;
        }
        let text = lines[start..end].iter().map(|l| l.text.trim()).collect::<Vec<_>>().join("\n");
        out.push(Paragraph {
            text: merge_lines(&text),
            rect: Rect { x: width * 0.02, y: start as f32 * slot, width: width * 0.96, height: (end - start) as f32 * slot },
            line_height: slot,
        });
        start = end;
    }
    out
}

fn starts_lowercase(text: &str) -> bool {
    text.trim_start().starts_with(|c: char| c.is_ascii_lowercase())
}

fn ends_sentence(text: &str) -> bool {
    text.trim_end().ends_with(['。', '！', '？', '；', '.', '!', '?', ';'])
}

/// 句子明显没写完：以逗号、顿号、连字符或左括号结尾。
fn ends_open(text: &str) -> bool {
    text.trim_end().ends_with(['，', '、', ',', '-', '(', '（'])
}

/// 以章节编号开头的标题，如 `8.3.3 Thermal Shutdown`、`8.3.3过温保护`、`7.2 Overview`。
/// 两级编号和小数写法相同（`3.3 V supply`），要求后面是空格加一个真正的词，单位不算。
fn numbered_heading(text: &str) -> bool {
    let text = text.trim();
    let end = text.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(text.len());
    let (number, rest) = text.split_at(end);
    let levels: Vec<&str> = number.trim_end_matches('.').split('.').collect();
    if !(2..=5).contains(&levels.len())
        || levels[0].starts_with('0')
        || levels.iter().any(|l| l.is_empty() || l.len() > 2)
        || ends_sentence(text)
        || ends_open(text)
    {
        return false;
    }
    let title = rest.trim_start();
    let Some(first) = title.chars().next() else {
        return false;
    };
    if levels.len() > 2 {
        return is_cjk(first) || first.is_ascii_uppercase();
    }
    if rest.len() == title.len() {
        return false;
    }
    if is_cjk(first) {
        return !"倍伏安瓦欧赫米秒度毫微千兆个年月％".contains(first);
    }
    let word: String = title.chars().take_while(char::is_ascii_alphabetic).collect();
    first.is_ascii_uppercase() && word.len() >= 4 && !["Mbps", "Gbps", "Volt", "Volts", "Watt", "Watts"].contains(&word.as_str())
}

/// 一段的首行 `last` 是否为独立的短标题：左边缘对齐、明显比下一行短，而且下一行的第一个词本来放得下，
/// 说明是主动换行而不是排满后折行。
fn short_heading(last: (&str, Rect), next: (&str, Rect)) -> bool {
    let ((text, a), (following, b)) = (last, next);
    let height = a.height.min(b.height);
    if a.width < a.height || b.width < b.height || ends_sentence(text) || ends_open(text) {
        return false;
    }
    let first = tokens(following).into_iter().next().unwrap_or_default();
    let word = b.width * estimate_width(first.trim_end()) / estimate_width(following.trim()).max(0.1);
    let room = (b.x + b.width) - (a.x + a.width);
    (a.x - b.x).abs() <= height * 1.2 && a.width <= b.width * 0.72 && room >= word + height * 0.5
}

/// 行距相近的相邻两行是否仍应分段。`first` 表示 `last` 是当前段落的首行。
fn heading_break(first: bool, last: (&str, Rect), next: (&str, Rect)) -> bool {
    // 小写字母开头是上一行的延续。
    if starts_lowercase(next.0) {
        return false;
    }
    if first && (numbered_heading(last.0) || short_heading(last, next)) {
        return true;
    }
    // 正文折行也可能以编号开头（“see section / 8.3.3 Thermal…”）：上一行排满且句子没完时不算标题。
    let height = last.1.height.min(next.1.height);
    let unfinished = !ends_sentence(last.0) && last.1.x + last.1.width >= next.1.x + next.1.width - height;
    numbered_heading(next.0) && !unfinished
}

/// 已按阅读顺序排好、带外接框的行合成段落；标题单独成段（见 [`heading_break`]），
/// 累计字数超过 `max_chars` 时另起一段。
/// 行高取外接框较短的一边，竖排文字按列宽估计字号。
fn group(lines: Vec<(&OcrLine, Rect)>, max_chars: usize) -> Vec<Paragraph> {
    let mut groups: Vec<Vec<(&OcrLine, Rect)>> = Vec::new();
    let mut chars = 0;
    for (line, rect) in lines {
        let count = line.text.chars().count();
        if let Some(group) = groups.last_mut() {
            let first = group.len() == 1;
            let (last_text, last) = group.last().map_or(("", rect), |(l, r)| (l.text.as_str(), *r));
            let small = last.height.min(rect.height);
            let large = last.height.max(rect.height);
            let gap = rect.y - (last.y + last.height);
            let overlap = (last.x + last.width).min(rect.x + rect.width) - last.x.max(rect.x);
            if large / small <= 1.6
                && gap <= small * 0.8
                && gap >= -small * 0.5
                && overlap > -small
                && chars + count <= max_chars
                && !heading_break(first, (last_text, last), (&line.text, rect))
            {
                group.push((line, rect));
                chars += count;
                continue;
            }
        }
        groups.push(vec![(line, rect)]);
        chars = count;
    }
    groups
        .into_iter()
        .map(|group| {
            let x = group.iter().map(|(_, r)| r.x).fold(f32::MAX, f32::min);
            let y = group.iter().map(|(_, r)| r.y).fold(f32::MAX, f32::min);
            let right = group.iter().map(|(_, r)| r.x + r.width).fold(f32::MIN, f32::max);
            let bottom = group.iter().map(|(_, r)| r.y + r.height).fold(f32::MIN, f32::max);
            let mut heights: Vec<f32> = group.iter().map(|(_, r)| r.height.min(r.width)).collect();
            heights.sort_by(f32::total_cmp);
            let text = group.iter().map(|(l, _)| l.text.trim()).collect::<Vec<_>>().join("\n");
            Paragraph {
                text: merge_lines(&text),
                rect: Rect { x, y, width: right - x, height: bottom - y },
                line_height: heights[heights.len() / 2],
            }
        })
        .collect()
}

/// 取色：背景取段落外沿一圈最常见的颜色（量化后取众数再求均值），可抵抗相邻文字和抗锯齿；
/// 文字色取框内与背景差异最大那部分像素的均值。`rect` 与 `image` 同一像素坐标系。
pub fn sample_colors(image: &RgbaImage, rect: Rect) -> Colors {
    let (width, height) = (image.width() as i64, image.height() as i64);
    if width == 0 || height == 0 {
        return Colors { background: [255; 3], foreground: [17; 3] };
    }
    let clamp_x = |v: i64| v.clamp(0, width - 1);
    let clamp_y = |v: i64| v.clamp(0, height - 1);
    let pad = ((rect.width.min(rect.height) * 0.15).round() as i64).max(2);
    let left = clamp_x(rect.x.floor() as i64 - pad);
    let top = clamp_y(rect.y.floor() as i64 - pad);
    let right = clamp_x((rect.x + rect.width).ceil() as i64 + pad - 1);
    let bottom = clamp_y((rect.y + rect.height).ceil() as i64 + pad - 1);
    let pixel = |x: i64, y: i64| image.get_pixel(x as u32, y as u32).0;

    let mut buckets: std::collections::HashMap<u16, [u64; 4]> = std::collections::HashMap::new();
    let mut add = |x: i64, y: i64| {
        let [r, g, b, _] = pixel(x, y);
        let key = (u16::from(r >> 4) << 8) | (u16::from(g >> 4) << 4) | u16::from(b >> 4);
        let bucket = buckets.entry(key).or_default();
        bucket[0] += u64::from(r);
        bucket[1] += u64::from(g);
        bucket[2] += u64::from(b);
        bucket[3] += 1;
    };
    for x in left..=right {
        add(x, top);
        if bottom != top {
            add(x, bottom);
        }
    }
    for y in (top + 1)..bottom {
        add(left, y);
        if right != left {
            add(right, y);
        }
    }
    let best = buckets.values().max_by_key(|b| b[3]).copied().unwrap_or([255, 255, 255, 1]);
    let bg = [0, 1, 2].map(|i| best[i] as f32 / best[3] as f32);
    let background = bg.map(|v| v.round() as u8);

    let x0 = clamp_x(rect.x.floor() as i64);
    let y0 = clamp_y(rect.y.floor() as i64);
    let x1 = clamp_x((rect.x + rect.width).ceil() as i64 - 1);
    let y1 = clamp_y((rect.y + rect.height).ceil() as i64 - 1);
    let distance = |p: [u8; 4]| {
        let d = [0, 1, 2].map(|i| f32::from(p[i]) - bg[i]);
        (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
    };
    // 两遍扫描：先求最大色差，再对色差较大的“墨迹”像素求均值。
    let mut max_distance = 0.0f32;
    for y in y0..=y1 {
        for x in x0..=x1 {
            max_distance = max_distance.max(distance(pixel(x, y)));
        }
    }
    // 框内几乎没有对比（纯色块）时按背景亮度给出可读的黑或白。
    if max_distance < 48.0 {
        let luma = 0.299 * bg[0] + 0.587 * bg[1] + 0.114 * bg[2];
        return Colors { background, foreground: if luma > 140.0 { [17; 3] } else { [245; 3] } };
    }
    let (mut sum, mut count) = ([0u64; 3], 0u64);
    for y in y0..=y1 {
        for x in x0..=x1 {
            let p = pixel(x, y);
            if distance(p) >= max_distance * 0.6 {
                for i in 0..3 {
                    sum[i] += u64::from(p[i]);
                }
                count += 1;
            }
        }
    }
    let count = count.max(1);
    Colors { background, foreground: sum.map(|v| (v / count) as u8) }
}

fn is_cjk(c: char) -> bool {
    // 0x2e80..=0x9fff 已包含 CJK 标点（0x3000..=0x303f）。
    matches!(c as u32, 0x2e80..=0x9fff | 0xac00..=0xd7af | 0xff00..=0xffef)
}

/// 中日韩逐字断行，其他文字按单词（含尾随空格）断行。
fn tokens(text: &str) -> Vec<String> {
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: Vec<String> = Vec::new();
    let mut word = String::new();
    for c in normalized.chars() {
        if is_cjk(c) {
            if !word.is_empty() {
                out.push(std::mem::take(&mut word));
            }
            out.push(c.to_string());
        } else if c == ' ' {
            word.push(' ');
            out.push(std::mem::take(&mut word));
        } else {
            word.push(c);
        }
    }
    if !word.is_empty() {
        out.push(word);
    }
    out
}

fn wrap(text: &str, max_width: f32, measure: &dyn Fn(&str) -> f32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for token in tokens(text) {
        let next = format!("{current}{token}");
        if current.is_empty() || measure(next.trim_end()) <= max_width {
            if !current.is_empty() || measure(token.trim_end()) <= max_width {
                current = next;
                continue;
            }
        } else {
            lines.push(current.trim_end().to_owned());
            current.clear();
            if measure(token.trim_end()) <= max_width {
                current = token.trim_start().to_owned();
                continue;
            }
        }
        // 单个单词比框还宽：逐字放入，避免整段溢出。
        for c in token.chars() {
            let candidate = format!("{current}{c}");
            if !current.is_empty() && measure(candidate.trim_end()) > max_width {
                lines.push(current.trim_end().to_owned());
                current.clear();
            }
            current.push(c);
        }
    }
    if !current.trim().is_empty() {
        lines.push(current.trim_end().to_owned());
    }
    lines
}

/// 粗略文字宽度（字号 1 时）：中日韩全角约 1em，其余约 0.55em。界面没有逐字测量时使用。
pub fn estimate_width(text: &str) -> f32 {
    text.chars()
        .map(|c| if is_cjk(c) { 1.0 } else if c == ' ' { 0.3 } else { 0.56 })
        .sum()
}

/// 译文放进原文所在的框：从原文行高起步逐步缩小字号直到全部行放得下；
/// 最小字号仍放不下时保留最小字号（允许少量溢出）。`measure(text)` 返回字号 1 时的宽度。
pub fn fit_text(
    text: &str,
    width: f32,
    height: f32,
    line_height: f32,
    min_font: f32,
    measure: &dyn Fn(&str) -> f32,
) -> (f32, Vec<String>) {
    let mut size = (line_height * 0.85).min(height / LINE_SPACING).max(min_font);
    loop {
        let lines = wrap(text, width, &|value| measure(value) * size);
        if lines.len() as f32 * size * LINE_SPACING <= height * 1.05 || size <= min_font {
            return (size, lines);
        }
        size = (size * 0.92).max(min_font);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recognition::ocr::PolygonPoint;

    fn line(order: usize, text: &str, x: f32, y: f32, w: f32, h: f32) -> OcrLine {
        OcrLine {
            id: order.to_string(),
            text: text.into(),
            confidence: None,
            polygon: Some(vec![
                PolygonPoint { x, y },
                PolygonPoint { x: x + w, y },
                PolygonPoint { x: x + w, y: y + h },
                PolygonPoint { x, y: y + h },
            ]),
            language: None,
            order,
            paragraph_id: None,
        }
    }

    #[test]
    fn adjacent_lines_merge_and_distant_lines_split() {
        let lines = [
            line(0, "Hello", 10.0, 10.0, 100.0, 20.0),
            line(1, "world", 10.0, 34.0, 90.0, 20.0),
            line(2, "Footer", 10.0, 200.0, 80.0, 20.0),
        ];
        let result = layout(&lines, 300, 300);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].text, "Hello world");
        assert_eq!(result[0].rect, Rect { x: 10.0, y: 10.0, width: 100.0, height: 44.0 });
        assert_eq!(result[1].text, "Footer");
    }

    #[test]
    fn headings_stay_apart_from_body_text() {
        let texts = |rows: &[(&str, f32)]| -> Vec<String> {
            let lines: Vec<OcrLine> =
                rows.iter().enumerate().map(|(i, (t, w))| line(i, t, 10.0, 10.0 + i as f32 * 24.0, *w, 20.0)).collect();
            layout(&lines, 800, 800).into_iter().map(|p| p.text).collect()
        };
        // 编号标题夹在两段正文之间。
        assert_eq!(
            texts(&[
                ("The output is disabled until the supply recovers.", 480.0),
                ("8.3.3 Thermal Shutdown", 220.0),
                ("The device shuts down when the junction temperature", 500.0),
                ("exceeds 145°C.", 130.0),
            ]),
            [
                "The output is disabled until the supply recovers.",
                "8.3.3 Thermal Shutdown",
                "The device shuts down when the junction temperature exceeds 145°C.",
            ]
        );
        assert_eq!(texts(&[("8.3.3过温保护", 120.0), ("结温超过阈值时关断", 180.0)]).len(), 2);
        // 没有编号的短标题。
        assert_eq!(
            texts(&[("Thermal Shutdown", 160.0), ("The device shuts down when the junction", 400.0)]).len(),
            2
        );
        // 正文折行：电压值、章节引用、小写续行、放不下的长词都不拆。
        for rows in [
            [("The regulator generates an internal", 340.0), ("3.3 V supply for the logic", 260.0)],
            [("For more information see section", 340.0), ("8.3.3 Thermal Shutdown on page", 300.0)],
            [("The device", 100.0), ("shuts down when the junction is hot", 350.0)],
            [("Refer to", 80.0), ("Electromagnetic-compatibility", 290.0)],
            [("短句，", 60.0), ("后面接着写完这一整句话", 220.0)],
        ] {
            assert_eq!(texts(&rows).len(), 1, "{rows:?}");
        }
    }

    #[test]
    fn section_numbers_are_told_apart_from_values() {
        for text in ["8.3.3 Thermal Shutdown", "8.3.3过温保护", "7.2 Overview", "7.2 概述", "10.1.2. Layout"] {
            assert!(numbered_heading(text), "{text}");
        }
        for text in ["3.3 V supply", "3.3V", "0.1 μF", "1.5 MHz", "2.5 倍", "2026.12.13 Release", "8.3.3", "5 Volts", "1.8 Volts"] {
            assert!(!numbered_heading(text), "{text}");
        }
    }

    /// 缺少定位框时按行序把整张图切成几条：条带上下相接、占满高度，字数超出上限另起一条。
    #[test]
    fn layout_stacks_lines_without_boxes_over_the_whole_image() {
        let mut lines: Vec<OcrLine> = (0..4).map(|i| line(i, "Hello", 0.0, 0.0, 1.0, 1.0)).collect();
        for l in &mut lines {
            l.polygon = None;
        }
        lines[3].text = "x".repeat(LAYOUT_CHARS);
        let result = layout(&lines, 200, 100);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].text, "Hello Hello Hello");
        assert_eq!(result[0].rect, Rect { x: 4.0, y: 0.0, width: 192.0, height: 75.0 });
        assert_eq!(result[1].rect.y, 75.0);
        assert_eq!(result[1].rect.y + result[1].rect.height, 100.0);
        assert_eq!(result[0].line_height, 25.0);
    }

    /// 倾斜的行和超过 50 段的结果也能原地覆盖。
    #[test]
    fn layout_accepts_tilted_lines_and_many_paragraphs() {
        let mut tilted = line(0, "Slanted", 0.0, 0.0, 100.0, 20.0);
        tilted.polygon.as_mut().unwrap()[1].y = 50.0;
        assert_eq!(layout(&[tilted], 200, 200).len(), 1);
        let many: Vec<OcrLine> = (0..60).map(|i| line(i, "Row", 0.0, i as f32 * 100.0, 50.0, 20.0)).collect();
        assert_eq!(layout(&many, 100, 6000).len(), 60);
        assert!(layout(&[], 10, 10).is_empty());
    }

    #[test]
    fn samples_background_and_ink() {
        let mut image = RgbaImage::from_pixel(40, 20, image::Rgba([250, 250, 250, 255]));
        for x in 12..28 {
            for y in 8..12 {
                image.put_pixel(x, y, image::Rgba([10, 20, 30, 255]));
            }
        }
        let colors = sample_colors(&image, Rect { x: 10.0, y: 6.0, width: 20.0, height: 8.0 });
        assert_eq!(colors.background, [250, 250, 250]);
        assert_eq!(colors.foreground, [10, 20, 30]);
    }

    #[test]
    fn fit_shrinks_until_lines_fit() {
        let (size, lines) = fit_text("你好世界你好世界", 40.0, 24.0, 20.0, 8.0, &estimate_width);
        assert!(size < 17.0);
        assert!(lines.len() as f32 * size * LINE_SPACING <= 24.0 * 1.05 || size <= 8.0);
        assert_eq!(lines.concat(), "你好世界你好世界");
    }
}
