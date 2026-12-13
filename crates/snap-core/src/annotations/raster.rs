//! 在 Rust 侧生成文字、序号与局部滤镜（马赛克、模糊、放大镜）的受限 PNG。
//!
//! 几何、尺寸上限、透明度规则与界面绘制保持一致，
//! 结果写入 `Annotation::raster`，预览与导出都走 `annotations::render`，两者像素一致。
//! 滤镜直接复用录屏实时滤镜 `live_filter` 的取样，避免两套算法。
//! 字体：无衬线/衬线/等宽各取本机字体，缺字时回退到无衬线（中文）字体；字体文件只在栅格化时读取，
//! 用完即释放，不常驻内存。
use super::{
    edit::{bounds, clamp, is_raster, magnifier_source, with_bounds, Bounds},
    live_filter, Annotation, Kind, Point,
};
use ab_glyph::{point, Font, FontRef, PxScale, ScaleFont};
use base64::{engine::general_purpose::STANDARD, Engine};
use image::{Rgba, RgbaImage};

/// 单个标注 PNG 的 base64 长度上限（与 `annotations::raster` 解码检查一致）。
const MAX_RASTER_CHARS: usize = 2_000_000;
/// 行高系数与内边距，与前端 `annotationTextLayout` 一致。
const LINE_HEIGHT: f64 = 1.3;
const PADDING: f64 = 2.0;
/// 文字背景框的水平 / 垂直内边距与圆角半径（单位：字号 em）。行高本身已在字形上下各留约 0.15 em，
/// 垂直内边距因此比水平小。
const BOX_PAD_X: f64 = 0.35;
const BOX_PAD_Y: f64 = 0.15;
const BOX_RADIUS: f64 = 0.25;
/// 描边宽度上限（em）：再粗字形内部的空隙会被填满，文字认不出来。
const MAX_OUTLINE: f64 = 0.3;
/// 合成粗体每侧外扩的宽度（em）。
const BOLD_GROW: f64 = 0.03;
/// 合成斜体的倾斜率（水平位移 / 高度），约 11°，与常见斜体字形相近。
const ITALIC_SLANT: f64 = 0.2;

/// 合成粗体每侧外扩的宽度（原图像素）；非粗体为 0。
fn bold_grow(shape: &Annotation) -> f64 {
    if shape.bold {
        shape.font_size.unwrap_or(24.0) * BOLD_GROW
    } else {
        0.0
    }
}

/// 合成斜体在右侧多占的宽度（原图像素）：行顶相对行底右移的距离；非斜体为 0。
fn italic_room(shape: &Annotation) -> f64 {
    if shape.italic {
        (shape.font_size.unwrap_or(24.0) * LINE_HEIGHT * ITALIC_SLANT).ceil()
    } else {
        0.0
    }
}

/// 有背景框或描边的文字：字形、描边与底色叠在同一张 PNG 里，改色时不能只替换颜色。
pub fn decorated(shape: &Annotation) -> bool {
    shape.background.is_some() || shape.outline.is_some()
}

/// 描边实际宽度（原图像素）：`width` 限制在字号的 [`MAX_OUTLINE`] 以内。
fn outline_width(shape: &Annotation) -> f64 {
    let size = shape.font_size.unwrap_or(24.0);
    shape.width.min(size * MAX_OUTLINE).max(0.5)
}

/// 文字图片四周留白（原图像素，水平、垂直）：基础 2 像素；描边向外扩出描边宽度；
/// 背景框按字号留内边距，内边距不小于描边宽度，描边不会画出框外；粗体再多留加粗的宽度。
pub fn text_inset(shape: &Annotation) -> (f64, f64) {
    let (x, y) = decoration_inset(shape);
    let grow = bold_grow(shape);
    (x + grow, y + grow)
}

fn decoration_inset(shape: &Annotation) -> (f64, f64) {
    let size = shape.font_size.unwrap_or(24.0);
    let outline = if shape.outline.is_some() {
        outline_width(shape)
    } else {
        0.0
    };
    let (x, y) = if shape.background.is_some() {
        (size * BOX_PAD_X, size * BOX_PAD_Y)
    } else {
        (0.0, 0.0)
    };
    (PADDING + outline.max(x), PADDING + outline.max(y))
}

/// 背景框与描边让字形比无装饰文字向右下多偏移的距离（原图像素）。输入框按无装饰文字摆放，
/// 编辑器提交、重新编辑和切换装饰时用它换算起点，字形停在输入时的位置，框和描边向四周展开。
pub fn decoration_offset(shape: &Annotation) -> (f64, f64) {
    let (x, y) = text_inset(shape);
    (x - PADDING, y - PADDING)
}

/// 一组可用字体（原始字节）。`sans` 必须可用，其余缺失时回退 `sans`。
pub struct Fonts {
    pub sans: Vec<u8>,
    pub serif: Option<Vec<u8>>,
    pub mono: Option<Vec<u8>>,
    /// 序号用的粗体；缺失时用 `sans`。
    pub bold: Option<Vec<u8>>,
}

fn read_font(paths: &[std::path::PathBuf]) -> Option<Vec<u8>> {
    paths.iter().find_map(|path| {
        let bytes = std::fs::read(path).ok()?;
        FontRef::try_from_slice(&bytes).is_ok().then_some(bytes)
    })
}

impl Fonts {
    /// 读取本机字体。`sans` 优先用调用方提供的用户字体（“通用设置”里的导出字体），
    /// 否则用 `pins::text::font_bytes` 的系统中文字体；`family` 指定时只额外读取该字体，避免整套常驻。
    pub fn system(
        preferred: Option<Vec<u8>>,
        family: Option<&str>,
        bold: bool,
    ) -> Result<Self, String> {
        let sans = crate::pins::text::font_bytes(preferred)?;
        #[cfg(target_os = "windows")]
        let (serif, mono, heavy) = {
            let root = std::path::PathBuf::from(
                std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into()),
            )
            .join("Fonts");
            (
                vec![root.join("simsun.ttc"), root.join("times.ttf")],
                vec![root.join("consola.ttf"), root.join("cour.ttf")],
                vec![root.join("msyhbd.ttc"), root.join("arialbd.ttf")],
            )
        };
        #[cfg(target_os = "macos")]
        let (serif, mono, heavy) = (
            vec![
                "/System/Library/Fonts/Supplemental/Songti.ttc".into(),
                "/System/Library/Fonts/Supplemental/Times New Roman.ttf".into(),
            ],
            vec![
                "/System/Library/Fonts/Menlo.ttc".into(),
                "/System/Library/Fonts/Monaco.ttf".into(),
            ],
            vec!["/System/Library/Fonts/Supplemental/Arial Bold.ttf".into()],
        );
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let (serif, mono, heavy): (
            Vec<std::path::PathBuf>,
            Vec<std::path::PathBuf>,
            Vec<std::path::PathBuf>,
        ) = (
            vec![
                "/usr/share/fonts/opentype/noto/NotoSerifCJK-Regular.ttc".into(),
                "/usr/share/fonts/truetype/dejavu/DejaVuSerif.ttf".into(),
            ],
            vec!["/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf".into()],
            vec![
                "/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc".into(),
                "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf".into(),
            ],
        );
        Ok(Self {
            sans,
            serif: (family == Some("serif"))
                .then(|| read_font(&serif))
                .flatten(),
            mono: (family == Some("mono")).then(|| read_font(&mono)).flatten(),
            bold: bold.then(|| read_font(&heavy)).flatten(),
        })
    }

    /// 某一字体族的首选字体与中文回退字体。
    pub(crate) fn stack(&self, family: &str) -> Result<Vec<FontRef<'_>>, String> {
        let mut stack = Vec::new();
        let preferred = match family {
            "serif" => self.serif.as_deref(),
            "mono" => self.mono.as_deref(),
            "bold" => self.bold.as_deref(),
            _ => None,
        };
        if let Some(bytes) = preferred {
            stack.push(crate::text_image::font(bytes)?);
        }
        stack.push(crate::text_image::font(&self.sans)?);
        Ok(stack)
    }
}

/// 字体栈中第一个含该字形的字体；都没有时报错，不能静默导出方框。
pub(crate) fn glyph_font<'a>(stack: &'a [FontRef<'a>], c: char) -> Result<&'a FontRef<'a>, String> {
    stack
        .iter()
        .find(|font| font.glyph_id(c).0 != 0)
        .ok_or_else(|| format!("所选字体缺少 U+{:04X} 字形，请更换字体。", c as u32))
}

/// ab_glyph 的 PxScale 是字形高度（ascent - descent），换算成 CSS 字号（em）。
pub(crate) fn em_scale(font: &FontRef<'_>, size: f64) -> PxScale {
    let units = font.units_per_em().unwrap_or(1000.0);
    PxScale::from(size as f32 * font.height_unscaled() / units)
}

pub(crate) fn advance(stack: &[FontRef<'_>], c: char, size: f64) -> Result<f64, String> {
    if c == '\t' {
        return Ok(advance(stack, ' ', size)? * 4.0);
    }
    let font = glyph_font(stack, c)?;
    Ok(f64::from(
        font.as_scaled(em_scale(font, size))
            .h_advance(font.glyph_id(c)),
    ))
}

/// 文字排版结果：原图像素中的行、宽、高。
pub struct TextLayout {
    pub lines: Vec<String>,
    pub width: f64,
    pub height: f64,
}

/// 换行排版，保留空行；宽度上限 2048。中日韩文字可在任意两字之间断开，连续的字母、数字和符号
/// （`145°C`、`0.1μF`、`v3.0`）作为一个整体不拆开，空格处断开；`，。）` 等收尾标点不放在行首，
/// `（「` 等开头标点不留在行尾。一串字符比整行还宽时才逐字断开。
/// `inset` 为四周留白（见 [`text_inset`]），无装饰文字为 2 像素；`spacing` 为每个字额外的字距（粗体用）。
pub fn text_layout(
    text: &str,
    size: f64,
    available_width: f64,
    fonts: &Fonts,
    family: &str,
    inset: (f64, f64),
    spacing: f64,
) -> Result<TextLayout, String> {
    let stack = fonts.stack(family)?;
    let max_width = available_width.floor().clamp(1.0, 2048.0);
    let limit = max_width - inset.0 * 2.0;
    let width_of = |unit: &str| -> Result<f64, String> {
        unit.chars().map(|c| Ok(advance(&stack, c, size)? + spacing)).sum()
    };
    let mut lines = Vec::new();
    let mut widest = 0.0_f64;
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    for paragraph in text.split('\n') {
        // `filled`：本行已有文字（段首缩进的空格不算）。`gap`：行内待定的空格，后面接上文字才计入，
        // 换行处的空格直接丢掉。
        let (mut line, mut used, mut filled) = (String::new(), 0.0, false);
        let (mut gap, mut gap_width) = (String::new(), 0.0);
        let mut first = true;
        for unit in break_units(paragraph) {
            let width = width_of(&unit)?;
            if unit.starts_with(char::is_whitespace) {
                if filled {
                    gap.push_str(&unit);
                    gap_width += width;
                } else if first {
                    line.push_str(&unit);
                    used += width;
                }
                continue;
            }
            if filled && used + gap_width + width > limit {
                widest = widest.max(used);
                lines.push(std::mem::take(&mut line));
                (used, filled, first) = (0.0, false, false);
            } else {
                line.push_str(&gap);
                used += gap_width;
            }
            gap.clear();
            gap_width = 0.0;
            if used + width <= limit {
                line.push_str(&unit);
                used += width;
            } else {
                // 一整串放不下一行：逐字断开。
                for c in unit.chars() {
                    let w = advance(&stack, c, size)? + spacing;
                    if filled && used + w > limit {
                        widest = widest.max(used);
                        lines.push(std::mem::take(&mut line));
                        used = 0.0;
                    }
                    line.push(c);
                    used += w;
                    filled = true;
                }
            }
            filled = true;
        }
        widest = widest.max(used);
        lines.push(line);
    }
    Ok(TextLayout {
        width: max_width.min((widest + inset.0 * 2.0).ceil().max(1.0)),
        height: (lines.len() as f64 * size * LINE_HEIGHT + inset.1 * 2.0)
            .ceil()
            .max(1.0),
        lines,
    })
}

/// 不放在行首的收尾标点（含半角，半角在中文后面时同样适用）。
fn closing(c: char) -> bool {
    "，。、；：！？）」』》〉】〕”’…％,.;:!?)]}%".contains(c)
}

/// 不留在行尾的开头标点。
fn opening(c: char) -> bool {
    "（「『《〈【〔“‘([{".contains(c)
}

/// 段落切成换行单位：每段连续空白一个单位；中日韩文字每字一个单位；其他连续字符合成一个单位。
/// 收尾标点并入前一个单位，开头标点之后的字并入同一单位。
fn break_units(paragraph: &str) -> Vec<String> {
    let mut units: Vec<String> = Vec::new();
    for c in paragraph.chars() {
        let space = c.is_whitespace();
        let joined = units.last().is_some_and(|last| {
            let tail = last.chars().last().unwrap_or(' ');
            if space || tail.is_whitespace() {
                space && tail.is_whitespace()
            } else {
                closing(c)
                    || opening(tail)
                    || (!crate::recognition::ocr::cjk(c) && !crate::recognition::ocr::cjk(tail))
            }
        });
        match units.last_mut() {
            Some(last) if joined => last.push(c),
            _ => units.push(c.to_string()),
        }
    }
    units
}

/// 文字按 `crop` 宽度换行后高过 `crop` 时，只保留从头放得下的整行，换行连接后连同新的排版高度返回；
/// 放得下时返回 None。至少保留一行：一行也放不下时，调用方按返回的高度放宽排版范围。
///
/// 原地翻译用：译文常比原文长，排到选区底边以外的部分直接丢掉，而不是整次翻译失败。
/// 手动输入的文字仍按 [`rasterize`] 的规则在超出时报错，提醒用户自己调整。
pub fn trim_text_to_fit(shape: &Annotation, crop: Bounds, fonts: &Fonts) -> Result<Option<(String, f64)>, String> {
    let Some(text) = shape.text.as_deref() else {
        return Ok(None);
    };
    let size = shape.font_size.unwrap_or(24.0);
    if !size.is_finite() || !(8.0..=128.0).contains(&size) {
        return Ok(None);
    }
    let family = shape.font_family.as_deref().unwrap_or("sans");
    let inset = text_inset(shape);
    let available = (crop.width - italic_room(shape)).max(1.0);
    let layout = text_layout(text, size, available, fonts, family, inset, bold_grow(shape) * 2.0)?;
    if layout.height <= crop.height + 0.5 {
        return Ok(None);
    }
    // 排版高度 = ceil(行数 × 行高 + 上下留白)，不超过 floor(crop 高 + 0.5) 即放得下。
    let room = (crop.height + 0.5).floor() - inset.1 * 2.0;
    let keep = ((room / (size * LINE_HEIGHT)).floor().max(1.0) as usize).min(layout.lines.len());
    let trimmed = layout.lines[..keep].join("\n").trim_end().to_owned();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let height = (keep as f64 * size * LINE_HEIGHT + inset.1 * 2.0).ceil().max(1.0);
    Ok(Some((trimmed, height)))
}

fn parse_color(text: &str) -> Result<[u8; 3], String> {
    super::color(text)
}

/// 用覆盖率以 max 方式写入单色字形，重叠字形不会加深。
pub(crate) fn draw_text(
    image: &mut RgbaImage,
    stack: &[FontRef<'_>],
    text: &str,
    size: f64,
    origin: (f64, f64),
    rgb: [u8; 3],
) -> Result<f64, String> {
    draw_spaced(image, stack, text, size, origin, rgb, 0.0)
}

/// 同 [`draw_text`]，每个字后再加 `spacing` 字距（PNG 像素）。
fn draw_spaced(
    image: &mut RgbaImage,
    stack: &[FontRef<'_>],
    text: &str,
    size: f64,
    origin: (f64, f64),
    rgb: [u8; 3],
    spacing: f64,
) -> Result<f64, String> {
    let mut x = origin.0;
    for c in text.chars() {
        if c == '\t' {
            x += advance(stack, ' ', size)? * 4.0 + spacing;
            continue;
        }
        let font = glyph_font(stack, c)?;
        let scale = em_scale(font, size);
        let scaled = font.as_scaled(scale);
        // 每个字体按自己的上下伸部在行内垂直居中，混排中英文基线一致。
        let baseline = origin.1 + f64::from(scaled.ascent());
        let id = font.glyph_id(c);
        let glyph = id.with_scale_and_position(scale, point(x as f32, baseline as f32));
        if let Some(outline) = font.outline_glyph(glyph) {
            let b = outline.px_bounds();
            outline.draw(|gx, gy, coverage| {
                let px = gx as i64 + b.min.x as i64;
                let py = gy as i64 + b.min.y as i64;
                if px < 0
                    || py < 0
                    || px >= i64::from(image.width())
                    || py >= i64::from(image.height())
                {
                    return;
                }
                let pixel = image.get_pixel_mut(px as u32, py as u32);
                let alpha = (coverage.clamp(0.0, 1.0) * 255.0).round() as u8;
                if alpha > pixel[3] {
                    *pixel = Rgba([rgb[0], rgb[1], rgb[2], alpha]);
                }
            });
        }
        x += f64::from(scaled.h_advance(id)) + spacing;
    }
    Ok(x)
}

/// 行高内垂直居中时字形顶部到行顶的偏移（按首选字体度量）。
fn line_offset(stack: &[FontRef<'_>], size: f64) -> f64 {
    let font = &stack[0];
    let scaled = font.as_scaled(em_scale(font, size));
    let glyph_height = f64::from(scaled.ascent() - scaled.descent());
    ((size * LINE_HEIGHT - glyph_height) / 2.0).max(0.0)
}

fn encode(image: &RgbaImage) -> Result<String, String> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut bytes, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    let raster = STANDARD.encode(bytes.into_inner());
    if raster.len() > MAX_RASTER_CHARS {
        return Err("此标注图片过大，请缩小区域。".into());
    }
    Ok(raster)
}

/// 序号：144×144 的底板 + 居中文字。实心圆与方块配黑白中对比更强的字色；圆环与无底板时字用标注颜色。
/// 罗马数字、字母与中文较长，按宽度缩小字号，始终放进底板内。
fn number_image(shape: &Annotation, fonts: &Fonts) -> Result<RgbaImage, String> {
    use super::{Badge, NumberStyle};
    let digits = shape.text.as_deref().unwrap_or_default();
    let Some(value) = digits
        .parse::<u16>()
        .ok()
        .filter(|value| (1..=999).contains(value) && value.to_string() == digits)
    else {
        return Err("序号须为 1～999。".into());
    };
    let label = super::number_label(value, shape.number_style);
    let text = label.as_str();
    let rgb = parse_color(&shape.color)?;
    let mut image = RgbaImage::new(144, 144);
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        let (px, py) = (f64::from(x) + 0.5 - 72.0, f64::from(y) + 0.5 - 72.0);
        let distance = px.hypot(py);
        let coverage = match shape.badge {
            Badge::Circle => (70.5 - distance).clamp(0.0, 1.0),
            // 圆环 12 像素粗：外缘与实心圆相同，内缘向内收。
            Badge::Ring => (70.5 - distance).clamp(0.0, 1.0).min((distance - 57.5).clamp(0.0, 1.0)),
            // 圆角方块：半边长 66、圆角 26，按有符号距离抗锯齿。
            Badge::Square => {
                let (qx, qy) = (px.abs() - 40.0, py.abs() - 40.0);
                let outside = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - 26.0;
                (0.5 - outside).clamp(0.0, 1.0)
            }
            Badge::Bare => 0.0,
        };
        if coverage > 0.0 {
            *pixel = Rgba([rgb[0], rgb[1], rgb[2], (coverage * 255.0).round() as u8]);
        }
    }
    let ink = match shape.badge {
        Badge::Circle | Badge::Square => super::contrast_ink(rgb),
        Badge::Ring | Badge::Bare => rgb,
    };
    let stack = fonts.stack("bold")?;
    let measure = |size: f64| -> Result<f64, String> { text.chars().map(|c| advance(&stack, c, size)).sum() };
    // 两位以内的阿拉伯数字沿用旧字号；其余按可用宽度（圆环内缘约 104，无底板可到 132）缩小，最小 24。
    let room = if shape.badge == Badge::Bare { 132.0 } else { 104.0 };
    let mut size = if digits.len() == 3 && shape.number_style == NumberStyle::Decimal { 60.0 } else { 76.0 };
    let measured = measure(size)?;
    if measured > room {
        size = (size * room / measured).max(24.0);
    }
    let width = measure(size)?;
    let font = glyph_font(&stack, text.chars().next().unwrap_or('1'))?;
    let scaled = font.as_scaled(em_scale(font, size));
    // 数字与大写字母没有下伸部，字高约 0.7 em；中文字面更高，约 0.84 em。让字面中线落在 y=76，
    // 与前端 middle 基线视觉一致。
    let face = if shape.number_style == NumberStyle::Chinese { 0.42 } else { 0.35 };
    let glyph_top = 76.0 + size * face - f64::from(scaled.ascent());
    let mut layer = RgbaImage::new(144, 144);
    draw_text(
        &mut layer,
        &stack,
        text,
        size,
        (72.0 - width / 2.0, glyph_top),
        ink,
    )?;
    // 文字压在底板上：实心底板按覆盖率混入字色，底板的透明边缘保持不变；
    // 圆环与无底板时字落在透明处，按普通叠加写入不透明度。
    let solid = matches!(shape.badge, super::Badge::Circle | super::Badge::Square);
    for (base, glyph) in image.pixels_mut().zip(layer.pixels()) {
        let a = f64::from(glyph[3]) / 255.0;
        if solid {
            for channel in 0..3 {
                base[channel] = (f64::from(glyph[channel]) * a + f64::from(base[channel]) * (1.0 - a))
                    .round() as u8;
            }
        } else {
            super::blend(base, [glyph[0], glyph[1], glyph[2]], a);
        }
    }
    Ok(image)
}

/// 文字：按 `crop` 宽度换行，高度超出时报错；超大字形只降低 PNG 采样率，原图上的尺寸不变。
fn text_image(
    shape: &Annotation,
    crop: Bounds,
    fonts: &Fonts,
) -> Result<(RgbaImage, Bounds), String> {
    let text = shape.text.as_deref().unwrap_or_default();
    if text.trim().is_empty() {
        return Err("文字不能为空。".into());
    }
    if text.chars().count() > 500 {
        return Err("文字最多 500 个字符。".into());
    }
    let size = shape.font_size.unwrap_or(24.0);
    if !size.is_finite() || !(8.0..=128.0).contains(&size) {
        return Err("文字或字体参数无效。".into());
    }
    let family = shape.font_family.as_deref().unwrap_or("sans");
    let inset = text_inset(shape);
    let grow = bold_grow(shape);
    // 斜体向右倾斜，换行宽度先扣掉倾斜多占的宽度，排好后再加回去。
    let room = italic_room(shape);
    let mut layout = text_layout(text, size, (crop.width - room).max(1.0), fonts, family, inset, grow * 2.0)?;
    layout.width = (layout.width + room).min(2048.0);
    if layout.height > crop.height + 0.5 {
        return Err("文字超出区域，请减少文字、缩小字号或扩大选区。".into());
    }
    let scale = 1.0_f64
        .min(2048.0 / layout.height)
        .min((1_048_576.0 / (layout.width * layout.height)).sqrt());
    let width = ((layout.width * scale).floor() as u32).max(1);
    let height = ((layout.height * scale).floor() as u32).max(1);
    let rgb = parse_color(&shape.color)?;
    let stack = fonts.stack(family)?;
    let mut image = RgbaImage::new(width, height);
    let offset = line_offset(&stack, size);
    for (index, line) in layout.lines.iter().enumerate() {
        let top = inset.1 + index as f64 * size * LINE_HEIGHT + offset;
        draw_spaced(
            &mut image,
            &stack,
            line,
            size * scale,
            (inset.0 * scale, top * scale),
            rgb,
            grow * 2.0 * scale,
        )?;
    }
    if shape.italic {
        image = slant(&image, inset.1 * scale, size * LINE_HEIGHT * scale, layout.lines.len());
    }
    if shape.bold {
        embolden(&mut image, grow * scale, rgb);
    }
    if decorated(shape) {
        image = decorate(&image, shape, scale)?;
    }
    let placed = if shape.rotation != 0.0 {
        // 旋转的文字以中心为锚点：改字、改字号后整体仍绕原来的中心，不会沿旋转方向漂移。
        let center = crop.clamp(Point {
            x: (shape.start.x + shape.end.x) / 2.0,
            y: (shape.start.y + shape.end.y) / 2.0,
        });
        Bounds {
            x: center.x - layout.width / 2.0,
            y: center.y - layout.height / 2.0,
            width: layout.width,
            height: layout.height,
        }
    } else {
        let b = bounds(shape);
        Bounds {
            x: clamp(b.x, crop.x, crop.right() - layout.width),
            y: clamp(b.y, crop.y, crop.bottom() - layout.height),
            width: layout.width,
            height: layout.height,
        }
    };
    Ok((image, placed))
}

/// 合成斜体：每行以行底为轴，行内越靠上的像素向右平移越多（`ITALIC_SLANT` × 到行底的距离），
/// 小数位移按相邻像素线性插值，倾斜后的笔画边缘仍抗锯齿。`top` 为首行顶部、`line` 为行高（PNG 像素）。
fn slant(glyphs: &RgbaImage, top: f64, line: f64, lines: usize) -> RgbaImage {
    let (w, h) = (glyphs.width(), glyphs.height());
    let mut out = RgbaImage::new(w, h);
    let last = lines.max(1) - 1;
    for y in 0..h {
        let center = f64::from(y) + 0.5;
        let index = (((center - top) / line).floor().max(0.0) as usize).min(last);
        let bottom = top + (index + 1) as f64 * line;
        let shift = ((bottom - center) * ITALIC_SLANT).clamp(0.0, line * ITALIC_SLANT);
        let whole = shift.floor();
        let fraction = shift - whole;
        for x in 0..w {
            // 输出像素 x 取自源像素 x - shift，落在 x0 与 x0 + 1 之间。
            let x0 = f64::from(x) - whole - 1.0;
            let sample = |sx: f64| {
                if sx < 0.0 || sx >= f64::from(w) {
                    Rgba([0, 0, 0, 0])
                } else {
                    *glyphs.get_pixel(sx as u32, y)
                }
            };
            let (a, b) = (sample(x0), sample(x0 + 1.0));
            let alpha = f64::from(a[3]) * fraction + f64::from(b[3]) * (1.0 - fraction);
            if alpha <= 0.0 {
                continue;
            }
            // 字形层是单色的，颜色取任一有覆盖的像素即可。
            let color = if b[3] > 0 { b } else { a };
            out.put_pixel(x, y, Rgba([color[0], color[1], color[2], alpha.round().min(255.0) as u8]));
        }
    }
    out
}

/// 合成粗体：字形向外扩 `radius`（PNG 像素），复用描边的距离变换，外缘保持抗锯齿。
fn embolden(glyphs: &mut RgbaImage, radius: f64, rgb: [u8; 3]) {
    if radius <= 0.0 {
        return;
    }
    let distance = glyph_distance(glyphs);
    for (pixel, d) in glyphs.pixels_mut().zip(distance) {
        let alpha = ((radius + 1.0 - f64::from(d)).clamp(0.0, 1.0) * 255.0).round() as u8;
        if alpha > pixel[3] {
            *pixel = Rgba([rgb[0], rgb[1], rgb[2], alpha]);
        }
    }
}

/// 在单色字形层下垫背景框与描边，自下而上：圆角背景框 → 描边 → 字形，三层按覆盖率依次混色。
/// `scale` 为 PNG 相对原图的采样比例，描边宽度与圆角都按它换算到 PNG 像素。
fn decorate(glyphs: &RgbaImage, shape: &Annotation, scale: f64) -> Result<RgbaImage, String> {
    let size = shape.font_size.unwrap_or(24.0);
    let (w, h) = (f64::from(glyphs.width()), f64::from(glyphs.height()));
    let mut image = RgbaImage::new(glyphs.width(), glyphs.height());
    if let Some(background) = &shape.background {
        let rgb = parse_color(background)?;
        let radius = (size * BOX_RADIUS * scale).min(w / 2.0).min(h / 2.0);
        for (x, y, pixel) in image.enumerate_pixels_mut() {
            let coverage = super::rounded_rect_coverage(
                f64::from(x) + 0.5,
                f64::from(y) + 0.5,
                0.0,
                0.0,
                w,
                h,
                radius,
            );
            super::blend(pixel, rgb, coverage);
        }
    }
    if let Some(outline) = &shape.outline {
        let rgb = parse_color(outline)?;
        let radius = outline_width(shape) * scale;
        let distance = glyph_distance(glyphs);
        // 距离按像素中心计；字形实际边缘约在半像素外，覆盖率在 radius～radius+1 之间过渡，外缘保持抗锯齿。
        for (pixel, d) in image.pixels_mut().zip(distance) {
            super::blend(pixel, rgb, (radius + 1.0 - f64::from(d)).clamp(0.0, 1.0));
        }
    }
    for (pixel, glyph) in image.pixels_mut().zip(glyphs.pixels()) {
        super::blend(
            pixel,
            [glyph[0], glyph[1], glyph[2]],
            f64::from(glyph[3]) / 255.0,
        );
    }
    Ok(image)
}

/// 每个像素中心到最近字形像素（覆盖率不低于一半）中心的欧氏距离。
/// 用 Felzenszwalb–Huttenlocher 平方距离变换：先逐列、再逐行求一维下包络，耗时只与像素数成正比，
/// 描边加粗也不会变慢（逐像素按半径搜索在 1024×1024 的大字上会慢到秒级）。
fn glyph_distance(glyphs: &RgbaImage) -> Vec<f32> {
    // 有限的“无穷远”：参与抛物线交点运算时不会出现 INF - INF。
    const FAR: f64 = 1e20;
    let (w, h) = (glyphs.width() as usize, glyphs.height() as usize);
    let mut grid: Vec<f64> = glyphs
        .pixels()
        .map(|p| if p[3] >= 128 { 0.0 } else { FAR })
        .collect();
    let n = w.max(h);
    let (mut f, mut d) = (vec![0.0; n], vec![0.0; n]);
    let (mut v, mut z) = (vec![0usize; n], vec![0.0; n + 1]);
    for x in 0..w {
        for y in 0..h {
            f[y] = grid[y * w + x];
        }
        squared_distance_1d(&f[..h], &mut d[..h], &mut v, &mut z);
        for y in 0..h {
            grid[y * w + x] = d[y];
        }
    }
    for y in 0..h {
        f[..w].copy_from_slice(&grid[y * w..(y + 1) * w]);
        squared_distance_1d(&f[..w], &mut d[..w], &mut v, &mut z);
        grid[y * w..(y + 1) * w].copy_from_slice(&d[..w]);
    }
    grid.into_iter().map(|value| value.sqrt() as f32).collect()
}

/// 一维平方距离变换：`d[q] = min_p (q - p)² + f[p]`。`v`、`z` 为下包络抛物线的顶点与分界，由调用方复用。
fn squared_distance_1d(f: &[f64], d: &mut [f64], v: &mut [usize], z: &mut [f64]) {
    if f.is_empty() {
        return;
    }
    let parabola = |q: usize, p: usize| {
        ((f[q] + (q * q) as f64) - (f[p] + (p * p) as f64)) / (2.0 * (q as f64 - p as f64))
    };
    let mut k = 0;
    v[0] = 0;
    z[0] = f64::NEG_INFINITY;
    z[1] = f64::INFINITY;
    for q in 1..f.len() {
        let mut s = parabola(q, v[k]);
        // z[0] 为负无穷，k 回退到 0 时循环必然结束。
        while s <= z[k] {
            k -= 1;
            s = parabola(q, v[k]);
        }
        k += 1;
        v[k] = q;
        z[k] = s;
        z[k + 1] = f64::INFINITY;
    }
    k = 0;
    for (q, out) in d.iter_mut().enumerate() {
        while z[k + 1] < q as f64 {
            k += 1;
        }
        let offset = q as f64 - v[k] as f64;
        *out = offset * offset + f[v[k]];
    }
}

/// 已有字形改色：保留覆盖率（alpha），只替换颜色；旋转/翻转后的文字不会被重新排成水平行。
fn recolor(shape: &Annotation) -> Result<RgbaImage, String> {
    let rgb = parse_color(&shape.color)?;
    let mut image = super::raster(shape)?;
    for pixel in image.pixels_mut() {
        pixel.0[..3].copy_from_slice(&rgb);
    }
    Ok(image)
}

/// 为文字、序号与滤镜标注生成像素数据并返回新标注；其他类型原样返回。
///
/// - `source`：标注坐标所在的原图（截图为整张虚拟桌面截图，贴图为贴图当前图像）。
/// - `crop`：允许放置的范围；文字按其宽度换行并被平移回范围内。
/// - `preserve_geometry`：只改样式（颜色/透明度）时为真，文字复用已有字形只换色、不重新排版。
///   有背景框或描边的文字三层颜色叠在一张 PNG 里，无法只换色，总是按当前字号与装饰重新排版；
///   因此这类文字在贴图旋转 / 翻转后改样式会回到水平排列。调用方切换装饰前后都须要求重新排版。
pub fn rasterize(
    shape: &Annotation,
    source: &RgbaImage,
    crop: Bounds,
    fonts: &Fonts,
    preserve_geometry: bool,
) -> Result<Annotation, String> {
    if !is_raster(shape.kind) {
        return Ok(shape.clone());
    }
    let (image, placed) = match shape.kind {
        Kind::Number => (number_image(shape, fonts)?, bounds(shape)),
        Kind::Text if preserve_geometry && shape.raster.is_some() && !decorated(shape) => {
            (recolor(shape)?, bounds(shape))
        }
        Kind::Text => text_image(shape, crop, fonts)?,
        _ => {
            // 画笔形态的范围按笔刷外扩，靠近边缘时会伸出原图，先裁回原图内。
            let b = bounds(shape);
            let (right, bottom) = (b.right().min(f64::from(source.width())), b.bottom().min(f64::from(source.height())));
            let (x, y) = (b.x.max(0.0), b.y.max(0.0));
            let b = Bounds { x, y, width: (right - x).max(0.0), height: (bottom - y).max(0.0) };
            if b.width < 1.0 || b.height < 1.0 || source.width() == 0 || source.height() == 0 {
                return Err("文字或滤镜范围为空。".into());
            }
            if matches!(shape.kind, Kind::Magnify) {
                magnifier_source(shape)?;
            }
            let normalized = with_bounds(shape, b);
            (live_filter(source, &normalized)?, b)
        }
    };
    let opacity = if matches!(shape.kind, Kind::Text | Kind::Number | Kind::Magnify) {
        shape.opacity
    } else {
        // 遮挡滤镜固定不透明，避免敏感内容透出。
        1.0
    };
    Ok(Annotation {
        raster: Some(encode(&image)?),
        opacity,
        ..with_bounds(shape, placed)
    })
}

/// 判断某标注是否需要（重新）栅格化：新建的文字/序号/滤镜，以及移动或缩放后的滤镜
/// （滤镜要按新位置重新取样）。文字与序号的几何编辑直接缩放已有 PNG。
pub fn needs_raster(shape: &Annotation, editing: bool) -> bool {
    match shape.kind {
        Kind::Mosaic | Kind::Blur | Kind::Magnify => true,
        Kind::Text | Kind::Number => !editing || shape.raster.is_none(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annotations::{render, validate, Point};
    const FONT: &[u8] = include_bytes!("../../tests/fixtures/export-test.ttf");

    fn fonts() -> Fonts {
        Fonts {
            sans: FONT.to_vec(),
            serif: None,
            mono: None,
            bold: None,
        }
    }
    fn shape(kind: Kind, a: (f64, f64), b: (f64, f64)) -> Annotation {
        Annotation {
            kind,
            start: Point { x: a.0, y: a.1 },
            end: Point { x: b.0, y: b.1 },
            color: "#ff0000".into(),
            width: 8.0,
            opacity: 0.5,
            magnification: None,
            points: vec![],
            text: None,
            font_size: None,
            font_family: None,
            raster: None,
            line_style: Default::default(),
            arrow_heads: Default::default(),
            arrow_tip: Default::default(),
            control: None,
            control2: None,
            fill: Default::default(),
            corner_radius: 0.0,
            rotation: 0.0,
            arc_start: 0.0,
            arc_sweep: 0.0,
            inner_ratio: 0.0,
            background: None,
            outline: None,
            bold: false,
            italic: false,
            region: Default::default(),
            brush: 0.0,
            blend: Default::default(),
            smooth: false,
            caps: Default::default(),
            number_style: Default::default(),
            badge: Default::default(),
        }
    }
    const CROP: Bounds = Bounds {
        x: 0.0,
        y: 0.0,
        width: 200.0,
        height: 120.0,
    };

    /// 渲染到 200×120 的透明图上，返回 (总覆盖率, 有墨像素的外接框宽, 高)。
    fn ink(shape: &Annotation) -> (u64, u32, u32) {
        let mut image = RgbaImage::new(200, 120);
        render(&mut image, std::slice::from_ref(shape), Point { x: 0.0, y: 0.0 }).unwrap();
        let (mut sum, mut x0, mut y0, mut x1, mut y1) = (0u64, u32::MAX, u32::MAX, 0, 0);
        for (x, y, p) in image.enumerate_pixels() {
            if p[3] > 64 {
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
            }
            sum += u64::from(p[3]);
        }
        (sum, x1.saturating_sub(x0), y1.saturating_sub(y0))
    }

    #[test]
    fn bold_italic_and_rotated_text_render_validate_and_round_trip() {
        let mut plain = shape(Kind::Text, (20.0, 40.0), (20.0, 40.0));
        plain.text = Some("Hello".into());
        plain.font_size = Some(24.0);
        plain.font_family = Some("sans".into());
        plain.opacity = 1.0;
        let base = rasterize(&plain, &RgbaImage::new(1, 1), CROP, &fonts(), false).unwrap();
        let bold = rasterize(&Annotation { bold: true, ..plain.clone() }, &RgbaImage::new(1, 1), CROP, &fonts(), false).unwrap();
        let italic = rasterize(&Annotation { italic: true, ..plain.clone() }, &RgbaImage::new(1, 1), CROP, &fonts(), false).unwrap();
        // 粗体：字距和留白都加宽，墨量明显增加；斜体：多出倾斜的宽度，墨量基本不变。
        assert!(bold.end.x - bold.start.x > base.end.x - base.start.x);
        assert!(ink(&bold).0 > ink(&base).0 * 11 / 10);
        assert!(italic.end.x - italic.start.x >= base.end.x - base.start.x + (24.0 * 1.3 * 0.2_f64).ceil() - 1.0);
        let (base_ink, italic_ink) = (ink(&base).0 as f64, ink(&italic).0 as f64);
        assert!((italic_ink / base_ink - 1.0).abs() < 0.1);
        // 旋转 90°：水平的一行字竖了过来，中心不动。
        let turned = Annotation { rotation: 90.0, ..base.clone() };
        let (_, w, h) = ink(&base);
        let (_, tw, th) = ink(&turned);
        assert!(w > h && th > tw && th + 3 >= w && tw <= h + 3);
        validate(&[bold.clone(), italic.clone(), turned.clone()], 200, 120).unwrap();
        // 旋转后改内容重新排版：以中心为锚点。
        let relaid = rasterize(&Annotation { text: Some("Hello world".into()), ..turned.clone() }, &RgbaImage::new(1, 1), CROP, &fonts(), false).unwrap();
        let center = |s: &Annotation| ((s.start.x + s.end.x) / 2.0, (s.start.y + s.end.y) / 2.0);
        let (a, b) = (center(&turned), center(&relaid));
        assert!((a.0 - b.0).abs() < 0.01 && (a.1 - b.1).abs() < 0.01 && relaid.rotation == 90.0);
        // 序列化只在开启时写出，读回不变；粗体只允许用在文字上。
        let json = serde_json::to_string(&bold).unwrap();
        assert!(json.contains("\"bold\":true") && !json.contains("italic"));
        let back: Annotation = serde_json::from_str(&json).unwrap();
        assert!(back.bold && !back.italic);
        let mut rect = shape(Kind::Rectangle, (10.0, 10.0), (50.0, 50.0));
        rect.bold = true;
        assert!(validate(&[rect], 200, 120).is_err());
    }

    #[test]
    fn text_is_laid_out_inside_crop_and_exports_visible_pixels() {
        let mut s = shape(Kind::Text, (190.0, 10.0), (190.0, 10.0));
        s.text = Some("中文 text\nEnglish".into());
        s.font_size = Some(20.0);
        s.font_family = Some("serif".into());
        let out = rasterize(&s, &RgbaImage::new(1, 1), CROP, &fonts(), false).unwrap();
        // 靠近右边缘放置的文字被平移回选区；高度为两行。
        assert!(out.end.x <= 200.0 && out.start.x < 190.0);
        assert_eq!(out.end.y - out.start.y, (2.0 * 20.0 * 1.3 + 4.0_f64).ceil());
        assert_eq!(out.opacity, 0.5);
        validate(std::slice::from_ref(&out), 200, 120).unwrap();
        let mut image = RgbaImage::new(200, 120);
        render(
            &mut image,
            std::slice::from_ref(&out),
            Point { x: 0.0, y: 0.0 },
        )
        .unwrap();
        assert!(image.pixels().any(|p| p[3] > 0 && p[0] > 0));
        // 改色复用字形：覆盖率不变，颜色替换。
        let mut blue = out.clone();
        blue.color = "#0000ff".into();
        let recolored = rasterize(&blue, &RgbaImage::new(1, 1), CROP, &fonts(), true).unwrap();
        let (a, b) = (
            crate::annotations::raster(&out).unwrap(),
            crate::annotations::raster(&recolored).unwrap(),
        );
        assert_eq!(a.dimensions(), b.dimensions());
        assert!(b
            .pixels()
            .zip(a.pixels())
            .all(|(b, a)| b[3] == a[3] && (b[3] == 0 || b.0[..3] == [0, 0, 255])));
    }

    #[test]
    fn text_background_and_outline_grow_the_box_and_bake_three_layers() {
        let fonts = fonts();
        let none = RgbaImage::new(1, 1);
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        let mut plain = shape(Kind::Text, (20.0, 20.0), (20.0, 20.0));
        plain.text = Some("Ab 中".into());
        plain.font_size = Some(20.0);
        plain.font_family = Some("sans".into());
        plain.opacity = 1.0;
        let base = rasterize(&plain, &none, CROP, &fonts, false).unwrap();
        let size = |s: &Annotation| (s.end.x - s.start.x, s.end.y - s.start.y);
        assert_eq!(decoration_offset(&plain), (0.0, 0.0));
        // 背景框：左右各多 0.35 em、上下各多 0.15 em（向上取整最多差 1 像素）；
        // 框内是背景色，圆角外透明，字形为字色。
        let mut boxed = plain.clone();
        boxed.color = "#ffffff".into();
        boxed.background = Some("#ef4444".into());
        let (dx, dy) = decoration_offset(&boxed);
        assert!(near(dx, 7.0) && near(dy, 3.0));
        let out = rasterize(&boxed, &none, CROP, &fonts, false).unwrap();
        validate(std::slice::from_ref(&out), 200, 120).unwrap();
        assert!((size(&out).0 - size(&base).0 - 14.0).abs() <= 1.0);
        assert!((size(&out).1 - size(&base).1 - 6.0).abs() <= 1.0);
        assert_eq!((out.start.x, out.start.y), (20.0, 20.0));
        let image = crate::annotations::raster(&out).unwrap();
        assert_eq!(image.get_pixel(0, 0)[3], 0);
        assert_eq!(image.get_pixel(1, image.height() / 2).0, [0xef, 0x44, 0x44, 255]);
        assert!(image.pixels().any(|p| p.0 == [255, 255, 255, 255]));
        // 有装饰时不能只换色（背景会被染成字色），即使要求保留几何也重新排版。
        let mut blue = out.clone();
        blue.background = Some("#3b82f6".into());
        let restyled = rasterize(&blue, &none, CROP, &fonts, true).unwrap();
        let image = crate::annotations::raster(&restyled).unwrap();
        assert_eq!(image.get_pixel(1, image.height() / 2).0, [0x3b, 0x82, 0xf6, 255]);
        assert!(image.pixels().any(|p| p.0 == [255, 255, 255, 255]));
        // 描边：四周各多出描边宽度；字形外圈为描边色，字形本身仍是字色。
        let mut outlined = plain.clone();
        outlined.width = 3.0;
        outlined.outline = Some("#ffffff".into());
        assert_eq!(decoration_offset(&outlined), (3.0, 3.0));
        let out = rasterize(&outlined, &none, CROP, &fonts, false).unwrap();
        validate(std::slice::from_ref(&out), 200, 120).unwrap();
        assert!((size(&out).0 - size(&base).0 - 6.0).abs() <= 1.0);
        let image = crate::annotations::raster(&out).unwrap();
        let white = image.pixels().filter(|p| p.0 == [255, 255, 255, 255]).count();
        let red = image.pixels().filter(|p| p.0 == [255, 0, 0, 255]).count();
        assert!(white > red && red > 0, "white={white} red={red}");
        // 描边宽度不超过 0.3 em，避免把字形内部的空隙填满。
        outlined.width = 64.0;
        let (dx, dy) = decoration_offset(&outlined);
        assert!(near(dx, 6.0) && near(dy, 6.0));
    }

    #[test]
    fn glyph_distance_is_euclidean_and_ignores_faint_fringe() {
        let mut glyphs = RgbaImage::new(12, 12);
        glyphs.put_pixel(2, 3, Rgba([0, 0, 0, 255]));
        // 覆盖率不足一半的抗锯齿边缘不算字形。
        glyphs.put_pixel(9, 9, Rgba([0, 0, 0, 100]));
        let distance = glyph_distance(&glyphs);
        assert_eq!(distance[3 * 12 + 2], 0.0);
        assert_eq!(distance[7 * 12 + 5], 5.0);
        assert!((distance[9 * 12 + 9] - 85f32.sqrt()).abs() < 1e-4);
    }

    #[test]
    fn text_wraps_and_rejects_overflow_empty_and_missing_glyphs() {
        let fonts = fonts();
        let layout = text_layout(&"word ".repeat(40), 16.0, 120.0, &fonts, "sans", (PADDING, PADDING), 0.0).unwrap();
        assert!(layout.lines.len() > 3 && layout.width <= 120.0);
        let mut s = shape(Kind::Text, (0.0, 0.0), (0.0, 0.0));
        s.text = Some("x\n".repeat(30));
        assert!(rasterize(&s, &RgbaImage::new(1, 1), CROP, &fonts, false).is_err());
        s.text = Some("  ".into());
        assert!(rasterize(&s, &RgbaImage::new(1, 1), CROP, &fonts, false).is_err());
        s.text = Some("\u{10ffff}".into());
        assert!(rasterize(&s, &RgbaImage::new(1, 1), CROP, &fonts, false).is_err());
    }

    #[test]
    fn wrapping_keeps_numbers_units_and_words_together() {
        assert_eq!(
            break_units("高于145°C时，关断（0.1 μF）。"),
            ["高", "于", "145°C", "时，", "关", "断", "（0.1", " ", "μF）。"]
        );
        let fonts = fonts();
        let layout = |text: &str, width: f64| {
            text_layout(text, 16.0, width, &fonts, "sans", (PADDING, PADDING), 0.0).unwrap().lines
        };
        assert_eq!(break_units("温度过高。"), ["温", "度", "过", "高。"]);
        // 数字串不拆开：放不下时整串移到下一行。
        let lines = layout("ab 1234567890", 16.0 * 6.0);
        assert_eq!(lines, ["ab", "1234567890"]);
        // 英文在空格处断开，换行处的空格丢掉。
        let lines = layout(&"word ".repeat(40), 120.0);
        assert!(lines.iter().all(|l| l.split(' ').all(|w| w.is_empty() || w == "word")), "{lines:?}");
        assert!(lines.iter().all(|l| !l.starts_with(' ') && !l.ends_with(' ')), "{lines:?}");
        // 比整行还宽的一串仍然逐字断开；空行与段首缩进保留。
        let lines = layout(&"x".repeat(80), 120.0);
        assert!(lines.len() > 1 && lines.iter().all(|l| !l.is_empty()));
        assert_eq!(layout("  a\n\nb", 400.0), ["  a", "", "b"]);
    }

    #[test]
    fn overflowing_text_keeps_only_the_lines_that_fit() {
        let fonts = fonts();
        let mut s = shape(Kind::Text, (0.0, 0.0), (0.0, 0.0));
        s.font_size = Some(24.0);
        // 放得下的不改。
        s.text = Some("one\ntwo".into());
        assert!(trim_text_to_fit(&s, CROP, &fonts).unwrap().is_none());
        // 30 行放不进 120 高：只留前面放得下的整行，截短后排版成功。
        s.text = Some((1..=30).map(|i| format!("line{i}")).collect::<Vec<_>>().join("\n"));
        let (text, height) = trim_text_to_fit(&s, CROP, &fonts).unwrap().unwrap();
        assert!(text.starts_with("line1\nline2") && !text.contains("line30"));
        assert!(height <= CROP.height + 0.5);
        s.text = Some(text);
        assert!(rasterize(&s, &RgbaImage::new(1, 1), CROP, &fonts, false).is_ok());
        // 一行都放不下时保留第一行，并给出放宽后的高度。
        let short = Bounds { height: 10.0, ..CROP };
        s.text = Some("first\nsecond".into());
        let (text, height) = trim_text_to_fit(&s, short, &fonts).unwrap().unwrap();
        assert_eq!(text, "first");
        assert!(height > short.height);
    }

    #[test]
    fn number_styles_fit_their_badges() {
        use crate::annotations::{Badge, NumberStyle};
        let mut s = shape(Kind::Number, (0.0, 0.0), (36.0, 36.0));
        (s.text, s.color) = (Some("999".into()), "#2563eb".into());
        let image = |s: &Annotation| number_image(s, &fonts()).unwrap();
        // 实心圆角上透明；圆角方块的 (20, 20) 在方块内、在圆外；圆环中间留空。
        let circle = image(&s);
        assert_eq!(circle.get_pixel(20, 20)[3], 0);
        s.badge = Badge::Square;
        assert_eq!(image(&s).get_pixel(20, 20)[3], 255);
        s.badge = Badge::Ring;
        let ring = image(&s);
        assert_eq!(ring.get_pixel(8, 72)[3], 255, "圆环的环身");
        assert_eq!(ring.get_pixel(72, 20)[3], 0, "圆环内部、文字上方留空");
        // 罗马数字最长（CMXCIX）也缩小放进底板，不会画出 144 像素的边界。
        (s.badge, s.number_style) = (Badge::Bare, NumberStyle::Roman);
        let bare = image(&s);
        assert!(bare.pixels().any(|p| p[3] > 0 && p.0[..3] == [0x25, 0x63, 0xeb]), "无底板时字用标注颜色");
        assert!((0..144).all(|y| bare.get_pixel(0, y)[3] == 0 && bare.get_pixel(143, y)[3] == 0));
        s.number_style = NumberStyle::Letter;
        let out = rasterize(&s, &RgbaImage::new(1, 1), CROP, &fonts(), false).unwrap();
        validate(&[out], 100, 100).unwrap();
    }

    #[test]
    fn numbers_keep_geometry_and_validate() {
        let mut s = shape(Kind::Number, (10.0, 10.0), (46.0, 46.0));
        s.text = Some("12".into());
        s.color = "#fde047".into();
        let out = rasterize(&s, &RgbaImage::new(1, 1), CROP, &fonts(), false).unwrap();
        assert_eq!((out.start.x, out.end.x), (10.0, 46.0));
        validate(std::slice::from_ref(&out), 200, 120).unwrap();
        let image = crate::annotations::raster(&out).unwrap();
        assert_eq!(image.dimensions(), (144, 144));
        // 浅色底用深色字：圆内出现明显暗于底色的像素。
        assert!(image.pixels().any(|p| p[3] == 255 && p[0] < 0x80));
        s.text = Some("0".into());
        assert!(rasterize(&s, &RgbaImage::new(1, 1), CROP, &fonts(), false).is_err());
    }

    #[test]
    fn filters_sample_source_are_opaque_and_match_export() {
        let mut source = RgbaImage::from_pixel(200, 120, Rgba([200, 30, 30, 255]));
        for x in 0..100 {
            for y in 0..120 {
                source.put_pixel(x, y, Rgba([10, 20, 250, 255]));
            }
        }
        for kind in [Kind::Mosaic, Kind::Blur, Kind::Magnify] {
            let mut s = shape(kind, (120.0, 60.0), (60.0, 20.0));
            if matches!(kind, Kind::Magnify) {
                s.magnification = Some(2.0);
            }
            let out = rasterize(&s, &source, CROP, &fonts(), false).unwrap();
            assert_eq!(
                (out.start.x, out.start.y, out.end.x, out.end.y),
                (60.0, 20.0, 120.0, 60.0)
            );
            validate(std::slice::from_ref(&out), 200, 120).unwrap();
            if !matches!(kind, Kind::Magnify) {
                assert_eq!(out.opacity, 1.0);
            }
            let mut composed = source.clone();
            render(
                &mut composed,
                std::slice::from_ref(&out),
                Point { x: 0.0, y: 0.0 },
            )
            .unwrap();
            assert_eq!(composed.get_pixel(5, 5), source.get_pixel(5, 5));
        }
        let empty = shape(Kind::Blur, (10.0, 10.0), (10.0, 40.0));
        assert!(rasterize(&empty, &source, CROP, &fonts(), false).is_err());
        let plain = shape(Kind::Rectangle, (10.0, 10.0), (40.0, 40.0));
        assert!(rasterize(&plain, &source, CROP, &fonts(), false)
            .unwrap()
            .raster
            .is_none());
    }
}

#[cfg(test)]
mod system_tests {
    use super::*;
    use crate::annotations::Point;

    /// 依赖本机字体，CI 不跑：`cargo test -p snap-core system_fonts -- --ignored`。
    #[test]
    #[ignore]
    fn system_fonts_render_every_family_and_numbers() {
        for family in ["sans", "serif", "mono"] {
            let fonts = Fonts::system(None, Some(family), true).unwrap();
            let shape = Annotation {
                kind: Kind::Text,
                start: Point { x: 0.0, y: 0.0 },
                end: Point { x: 0.0, y: 0.0 },
                color: "#ef4444".into(),
                width: 3.0,
                opacity: 1.0,
                magnification: None,
                points: vec![],
                text: Some("中文标注 Text 123".into()),
                font_size: Some(24.0),
                font_family: Some(family.into()),
                raster: None,
                line_style: Default::default(),
                arrow_heads: Default::default(),
                arrow_tip: Default::default(),
                control: None,
                control2: None,
                fill: Default::default(),
                corner_radius: 0.0,
                rotation: 0.0,
                arc_start: 0.0,
                arc_sweep: 0.0,
                inner_ratio: 0.0,
                background: None,
                outline: None,
                bold: false,
                italic: false,
                region: Default::default(),
                brush: 0.0,
                blend: Default::default(),
                smooth: false,
                caps: Default::default(),
                number_style: Default::default(),
                badge: Default::default(),
            };
            let crop = Bounds {
                x: 0.0,
                y: 0.0,
                width: 800.0,
                height: 200.0,
            };
            let out = rasterize(&shape, &RgbaImage::new(1, 1), crop, &fonts, false).unwrap();
            let image = crate::annotations::raster(&out).unwrap();
            assert!(
                image.pixels().filter(|p| p[3] > 128).count() > 200,
                "{family}"
            );
            if let Ok(dir) = std::env::var("SNAP_RASTER_DUMP") {
                image.save(format!("{dir}/text-{family}.png")).unwrap();
            }
            let number = Annotation {
                kind: Kind::Number,
                text: Some("7".into()),
                start: Point { x: 0.0, y: 0.0 },
                end: Point { x: 36.0, y: 36.0 },
                font_size: None,
                font_family: None,
                ..shape
            };
            let out = rasterize(&number, &RgbaImage::new(1, 1), crop, &fonts, false).unwrap();
            if let Ok(dir) = std::env::var("SNAP_RASTER_DUMP") {
                crate::annotations::raster(&out)
                    .unwrap()
                    .save(format!("{dir}/number.png"))
                    .unwrap();
            }
        }
    }
}
