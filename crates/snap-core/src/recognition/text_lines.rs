//! 从原图像素找出文字行，用来校准大模型给出的文字位置。
//!
//! 看图翻译时，模型返回的框常偏移半行左右，直接使用会盖不住原文、字号也偏小。这里只看像素、不识别内容：
//! 明暗突变的像素连成字形，字形连成行，再把每段译文的各行与真实的文字行一一配对，用配上的行重新确定外接框。
//! 照片等找不到清晰文字行的地方配不上，调用方保留模型给的位置。
use super::overlay::Rect;
use image::RgbaImage;

/// 相邻像素亮度差超过此值才算笔画边缘。
const EDGE: u8 = 32;
/// 文字行高度范围（像素）；更小的是标点或分隔线，更大的是插图、边框。
const MIN_HEIGHT: f32 = 4.0;
const MAX_HEIGHT: f32 = 200.0;
/// 一行文字与模型给的位置最多相差多少（按行高计），再远就不是同一行。
const MAX_OFFSET: f32 = 1.3;
/// 行位空着的代价：远大于一行的偏移，长列表整体偏移时才不会漏掉首尾一行、其余全部错位。
const UNMATCHED: f32 = 6.0;
/// 相差太远、不允许配对的代价。
const FORBIDDEN: f32 = 100.0;
/// 同一行内允许的间隔（按字高计）：字与词之间，以及全角标点之后。
const WORD_GAP: f32 = 1.0;
const MARK_GAP: f32 = 1.5;
/// 数量上限：照片会产生大量碎块，超过时放弃校准，避免计算过久。
const MAX_SHAPES: usize = 30_000;
const MAX_LINES: usize = 1_200;
const MAX_SLOTS: usize = 400;

/// 校准后的一段：外接框与行高（含上下留白，与 OCR 行框相当）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aligned {
    pub rect: Rect,
    pub line_height: f32,
}

#[derive(Clone, Copy, Debug)]
struct Span {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl Span {
    fn of(r: Rect) -> Self {
        Self { left: r.x, top: r.y, right: r.x + r.width, bottom: r.y + r.height }
    }
    fn width(&self) -> f32 {
        self.right - self.left
    }
    fn height(&self) -> f32 {
        self.bottom - self.top
    }
    fn middle(&self) -> (f32, f32) {
        ((self.left + self.right) / 2.0, (self.top + self.bottom) / 2.0)
    }
    fn union(&self, o: &Self) -> Self {
        Self {
            left: self.left.min(o.left),
            top: self.top.min(o.top),
            right: self.right.max(o.right),
            bottom: self.bottom.max(o.bottom),
        }
    }
    fn contains(&self, (x, y): (f32, f32)) -> bool {
        (self.left..=self.right).contains(&x) && (self.top..=self.bottom).contains(&y)
    }
    /// 水平间隔；重叠时为负。
    fn gap(&self, o: &Self) -> f32 {
        self.left.max(o.left) - self.right.min(o.right)
    }
    /// 垂直重叠占较矮一方的比例。
    fn overlap(&self, o: &Self) -> f32 {
        (self.bottom.min(o.bottom) - self.top.max(o.top)) / self.height().min(o.height()).max(1.0)
    }
}

/// 按模型给出的位置和行数（`blocks`，原图像素）逐段校准；返回 None 的段没有配上文字行。
pub fn align(image: &RgbaImage, blocks: &[(Rect, u32)]) -> Vec<Option<Aligned>> {
    let none = vec![None; blocks.len()];
    let lines = find_lines(image);
    // 每段按行数等分成若干行位。
    let slots: Vec<(usize, Span)> = blocks
        .iter()
        .enumerate()
        .flat_map(|(index, (rect, count))| {
            let count = (*count).max(1);
            let height = rect.height / count as f32;
            let rect = *rect;
            (0..count).map(move |i| (index, Span::of(Rect { y: rect.y + height * i as f32, height, ..rect })))
        })
        .take(MAX_SLOTS + 1)
        .collect();
    if lines.is_empty() || slots.is_empty() || lines.len() > MAX_LINES || slots.len() > MAX_SLOTS {
        return none;
    }
    let mut owned: Vec<Vec<usize>> = vec![Vec::new(); blocks.len()];
    let mut used = vec![false; lines.len()];
    for (slot, line) in assign(&slots, &lines).into_iter().enumerate() {
        if let Some(line) = line {
            owned[slots[slot].0].push(line);
            used[line] = true;
        }
    }
    // 模型少报行数，或一行中间空白较大被分成几截：补上落在本段范围内、没有归属的行。
    for (index, (rect, _)) in blocks.iter().enumerate() {
        if owned[index].is_empty() {
            continue;
        }
        let matched = owned[index].iter().map(|&i| lines[i]).reduce(|a, b| a.union(&b)).unwrap_or(lines[0]);
        let model = Span::of(*rect);
        for (i, line) in lines.iter().enumerate() {
            let middle = line.middle();
            let same_row = matched.overlap(line) >= 0.6 && (model.left..=model.right).contains(&middle.0);
            if !used[i] && (same_row || matched.contains(middle) || model.contains(middle)) {
                owned[index].push(i);
                used[i] = true;
            }
        }
    }
    let (width, height) = (image.width() as f32, image.height() as f32);
    owned
        .into_iter()
        .map(|owned| {
            let ink = owned.iter().map(|&i| lines[i]).reduce(|a, b| a.union(&b))?;
            let mut heights: Vec<f32> = owned.iter().map(|&i| lines[i].height()).collect();
            heights.sort_by(f32::total_cmp);
            let line = heights[heights.len() / 2];
            // 笔画高度加上下留白，才是排版用的行高。
            let pad = line * 0.15;
            let (top, bottom) = ((ink.top - pad).max(0.0), (ink.bottom + pad).min(height));
            let right = ink.right.min(width);
            Some(Aligned {
                rect: Rect { x: ink.left, y: top, width: right - ink.left, height: bottom - top },
                line_height: line * 1.2,
            })
        })
        .collect()
}

/// 行位与文字行一一配对，总偏移最小（匈牙利算法）。整页一起偏移半行时，逐行找最近的会串行，整体配对不会。
/// 偏移超过 [`MAX_OFFSET`] 的行位不配对。
fn assign(slots: &[(usize, Span)], lines: &[Span]) -> Vec<Option<usize>> {
    let (n, m) = (slots.len(), lines.len() + slots.len());
    let cost = |slot: usize, line: usize| -> f32 {
        let Some(l) = lines.get(line) else {
            return UNMATCHED;
        };
        let s = &slots[slot].1;
        let unit = l.height().max(s.height()).max(1.0);
        let vertical = (l.middle().1 - s.middle().1).abs() / unit;
        let horizontal = s.gap(l).max(0.0) / unit;
        // 左边缘差距只用来在并排的几栏之间取舍。
        let edge = ((l.left - s.left).abs() / unit).min(4.0) * 0.05;
        let total = vertical + horizontal + edge;
        if total < MAX_OFFSET { total } else { FORBIDDEN }
    };
    let mut row_potential = vec![0.0f32; n + 1];
    let mut column_potential = vec![0.0f32; m + 1];
    let mut matched = vec![0usize; m + 1];
    let mut way = vec![0usize; m + 1];
    for row in 1..=n {
        matched[0] = row;
        let mut column = 0;
        let mut least = vec![f32::INFINITY; m + 1];
        let mut seen = vec![false; m + 1];
        loop {
            seen[column] = true;
            let current = matched[column];
            let (mut delta, mut next) = (f32::INFINITY, 0);
            for j in 1..=m {
                if seen[j] {
                    continue;
                }
                let value = cost(current - 1, j - 1) - row_potential[current] - column_potential[j];
                if value < least[j] {
                    least[j] = value;
                    way[j] = column;
                }
                if least[j] < delta {
                    delta = least[j];
                    next = j;
                }
            }
            for j in 0..=m {
                if seen[j] {
                    row_potential[matched[j]] += delta;
                    column_potential[j] -= delta;
                } else {
                    least[j] -= delta;
                }
            }
            column = next;
            if matched[column] == 0 {
                break;
            }
        }
        while column != 0 {
            matched[column] = matched[way[column]];
            column = way[column];
        }
    }
    let mut out = vec![None; n];
    for j in 1..=lines.len() {
        if matched[j] > 0 {
            out[matched[j] - 1] = Some(j - 1);
        }
    }
    out
}

/// 图中的文字行（笔画外接框）。
fn find_lines(image: &RgbaImage) -> Vec<Span> {
    let shapes = find_shapes(image);
    if shapes.len() > MAX_SHAPES {
        return Vec::new();
    }
    let (mut glyphs, small): (Vec<Span>, Vec<Span>) = shapes
        .iter()
        .filter(|s| s.height() <= MAX_HEIGHT)
        // 分隔线、下划线；40 像素以内的可能是“一”“二”的横画。
        .filter(|s| !(s.height() <= 6.0 && s.width() > (s.height() * 12.0).max(40.0)))
        // 按钮、表格、卡片的边框：里面装着一串其他字形。字母内圈和偏旁不会有这么多。
        .filter(|s| {
            (s.height() < 14.0 && s.width() < 40.0)
                || shapes.iter().filter(|o| s.width() > o.width() && s.height() > o.height() && s.contains(o.middle())).take(6).count() < 6
        })
        .partition(|s| s.height() >= MIN_HEIGHT);
    glyphs.sort_by(|a, b| a.left.total_cmp(&b.left));
    let mut lines: Vec<Span> = Vec::new();
    for glyph in glyphs {
        match lines.iter_mut().filter(|line| joins(line, &glyph, WORD_GAP)).min_by(|a, b| a.gap(&glyph).total_cmp(&b.gap(&glyph))) {
            Some(line) => *line = line.union(&glyph),
            None => lines.push(glyph),
        }
        if lines.len() > MAX_LINES * 4 {
            return Vec::new();
        }
    }
    // 汉字的上下部件可能先各成一行，行高变完整后再合并。
    lines = merge(lines, WORD_GAP);
    // 句号、破折号，以及“二”“三”这类只有横画的字并入所在的行。
    for mark in small {
        if let Some(line) = lines.iter_mut().find(|l| {
            let y = mark.middle().1;
            mark.width() <= l.height() * 3.0 && y >= l.top && y <= l.bottom + l.height() * 0.2 && l.gap(&mark) <= l.height() * WORD_GAP
        }) {
            *line = line.union(&mark);
        }
    }
    // 全角标点右侧的空白比字间距大，标点并入后再接上后半行。
    merge(lines, MARK_GAP)
}

/// 反复合并同一行的片段，直到不再变化。
fn merge(mut lines: Vec<Span>, gap: f32) -> Vec<Span> {
    loop {
        let before = lines.len();
        let mut merged: Vec<Span> = Vec::with_capacity(before);
        for line in lines {
            match merged.iter_mut().find(|other| joins(other, &line, gap)) {
                Some(other) => *other = other.union(&line),
                None => merged.push(line),
            }
        }
        lines = merged;
        if lines.len() == before {
            return lines;
        }
    }
}

/// 两块笔画属于同一行：垂直方向重叠、间隔不超过 `gap` 个字高，合并后不会明显变高（避免串起上下两行）。
fn joins(a: &Span, b: &Span, gap: f32) -> bool {
    let tallest = a.height().max(b.height());
    a.overlap(b) >= 0.4 && a.gap(b) <= tallest * gap && a.union(b).height() <= tallest * 1.6
}

/// 明暗突变的像素按八邻域连通成块，返回各块笔画的外接框。
fn find_shapes(image: &RgbaImage) -> Vec<Span> {
    let (width, height) = (image.width() as usize, image.height() as usize);
    // 透明处按白底处理，与上传给模型的图片一致。
    let luma: Vec<u8> = image
        .pixels()
        .map(|p| {
            let [r, g, b, a] = p.0.map(u32::from);
            (((r * 299 + g * 587 + b * 114) / 1000 * a + 255 * (255 - a)) / 255) as u8
        })
        .collect();
    let mut edge = vec![false; width * height];
    for y in 0..height {
        for x in 0..width {
            let i = y * width + x;
            for j in [(x + 1 < width).then_some(i + 1), (y + 1 < height).then_some(i + width)].into_iter().flatten() {
                if luma[i].abs_diff(luma[j]) > EDGE {
                    edge[i] = true;
                    edge[j] = true;
                }
            }
        }
    }
    let mut shapes = Vec::new();
    let mut stack = Vec::new();
    for start in 0..edge.len() {
        if !std::mem::take(&mut edge[start]) {
            continue;
        }
        let (mut x0, mut y0, mut x1, mut y1) = (width, height, 0, 0);
        stack.push(start);
        while let Some(i) = stack.pop() {
            let (x, y) = (i % width, i / width);
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
            for ny in y.saturating_sub(1)..=(y + 1).min(height - 1) {
                for nx in x.saturating_sub(1)..=(x + 1).min(width - 1) {
                    if std::mem::take(&mut edge[ny * width + nx]) {
                        stack.push(ny * width + nx);
                    }
                }
            }
        }
        // 边缘两侧的像素都有标记，四周各收回 1 像素才是笔画本身。
        let span = Span { left: x0 as f32 + 1.0, top: y0 as f32 + 1.0, right: x1 as f32, bottom: y1 as f32 };
        if span.width() >= 1.0 && span.height() >= 1.0 {
            shapes.push(span);
            if shapes.len() > MAX_SHAPES {
                break;
            }
        }
    }
    shapes
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAPER: [u8; 4] = [255, 255, 255, 255];

    /// 画一行“文字”：宽 6、高 12 的竖条，间隔 4 像素。
    fn write(image: &mut RgbaImage, x: u32, y: u32, letters: u32) {
        for i in 0..letters {
            for dx in 0..6 {
                for dy in 0..12 {
                    image.put_pixel(x + i * 10 + dx, y + dy, image::Rgba([30, 30, 30, 255]));
                }
            }
        }
    }
    fn rect(x: f32, y: f32, width: f32, height: f32) -> Rect {
        Rect { x, y, width, height }
    }
    /// 去掉留白后的笔画范围：左、上、右、下。
    fn ink(a: Option<Aligned>) -> [i32; 4] {
        let r = a.unwrap().rect;
        let pad = 12.0 * 0.15;
        [r.x, r.y + pad, r.x + r.width, r.y + r.height - pad].map(|v| v.round() as i32)
    }

    /// 用户反馈的情况：框整体偏上半行多、略窄，两行的段落和单行都要贴回真实位置。
    #[test]
    fn shifted_boxes_snap_to_the_text() {
        let mut image = RgbaImage::from_pixel(500, 160, image::Rgba(PAPER));
        write(&mut image, 20, 20, 40);
        write(&mut image, 20, 42, 30);
        write(&mut image, 20, 84, 20);
        write(&mut image, 20, 126, 35);
        let found = align(&image, &[(rect(28.0, 14.0, 370.0, 30.0), 2), (rect(28.0, 74.0, 180.0, 10.0), 1), (rect(28.0, 116.0, 330.0, 10.0), 1)]);
        assert_eq!(ink(found[0]), [20, 20, 416, 54]);
        assert_eq!(ink(found[1]), [20, 84, 216, 96]);
        assert_eq!(ink(found[2]), [20, 126, 366, 138]);
        assert!((found[1].unwrap().line_height - 14.4).abs() < 0.01);
    }

    /// 紧密的列表整体偏移大半行：逐行找最近会错位，整体配对仍一一对应。
    #[test]
    fn dense_lists_keep_their_order() {
        let mut image = RgbaImage::from_pixel(300, 200, image::Rgba(PAPER));
        for i in 0..6 {
            write(&mut image, 20, 20 + i * 20, 10 + i);
        }
        let blocks: Vec<_> = (0..6).map(|i| (rect(20.0, 20.0 + i as f32 * 20.0 - 11.0, 100.0, 12.0), 1)).collect();
        for (i, found) in align(&image, &blocks).into_iter().enumerate() {
            assert_eq!(ink(found)[1], 20 + i as i32 * 20, "{i}");
        }
    }

    /// 全角逗号后的空白不会把一行断成两截，占掉下一行的位置。
    #[test]
    fn full_width_marks_do_not_split_a_line() {
        let mut image = RgbaImage::from_pixel(300, 100, image::Rgba(PAPER));
        write(&mut image, 20, 20, 5);
        for (x, y) in [(70, 30), (71, 30), (70, 31), (71, 31)] {
            image.put_pixel(x, y, image::Rgba([30, 30, 30, 255]));
        }
        write(&mut image, 88, 20, 12);
        write(&mut image, 20, 42, 10);
        let found = align(&image, &[(rect(24.0, 12.0, 180.0, 32.0), 2)]);
        assert_eq!(ink(found[0]), [20, 20, 204, 54]);
    }

    /// 并排两栏不串栏；边框和分隔线不算文字。
    #[test]
    fn columns_and_borders_stay_apart() {
        let mut image = RgbaImage::from_pixel(400, 100, image::Rgba(PAPER));
        for x in 5..395 {
            for y in [5, 60, 95] {
                image.put_pixel(x, y, image::Rgba([120, 120, 120, 255]));
            }
        }
        for y in 5..=95 {
            for x in [5, 394] {
                image.put_pixel(x, y, image::Rgba([120, 120, 120, 255]));
            }
        }
        write(&mut image, 20, 30, 10);
        write(&mut image, 220, 30, 12);
        let found = align(&image, &[(rect(220.0, 24.0, 110.0, 12.0), 1), (rect(22.0, 24.0, 90.0, 12.0), 1)]);
        assert_eq!(ink(found[0]), [220, 30, 336, 42]);
        assert_eq!(ink(found[1]), [20, 30, 116, 42]);
    }

    /// 模型少报行数时，落在框内的行仍一起盖住；附近没有文字时不改动。
    #[test]
    fn missing_lines_are_added_and_empty_areas_ignored() {
        let mut image = RgbaImage::from_pixel(300, 300, image::Rgba(PAPER));
        for i in 0..3 {
            write(&mut image, 20, 20 + i * 20, 20);
        }
        let found = align(&image, &[(rect(20.0, 18.0, 200.0, 56.0), 1), (rect(20.0, 200.0, 100.0, 14.0), 1)]);
        assert_eq!(ink(found[0]), [20, 20, 216, 72]);
        assert_eq!(found[1], None);
        assert_eq!(align(&RgbaImage::from_pixel(50, 50, image::Rgba(PAPER)), &[(rect(0.0, 0.0, 10.0, 10.0), 1)]), [None]);
        assert!(align(&image, &[]).is_empty());
    }
}
