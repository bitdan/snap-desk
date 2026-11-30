//! 标注编辑几何与撤销历史：外接矩形、移动、缩放、命中测试、放大镜镜框、序号与历史。
//!
//! 供截图与贴图共用。
//! 坐标全部是原图物理像素；`crop` 是允许编辑的范围（截图选区或贴图整图）。
use super::{Annotation, ArrowHeads, ArrowTip, Fill, Kind, Point};
use std::collections::HashSet;

/// 原图像素中的浮点矩形；宽高非负。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Bounds {
    pub fn right(&self) -> f64 {
        self.x + self.width
    }
    pub fn bottom(&self) -> f64 {
        self.y + self.height
    }
    /// 把点限制在矩形内。
    pub fn clamp(&self, p: Point) -> Point {
        Point {
            x: clamp(p.x, self.x, self.right()),
            y: clamp(p.y, self.y, self.bottom()),
        }
    }
    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.x && p.y >= self.y && p.x <= self.right() && p.y <= self.bottom()
    }
}

/// 与 JS `Math.min(max, Math.max(min, value))` 一致：min > max 时取 max，不会 panic。
pub fn clamp(value: f64, min: f64, max: f64) -> f64 {
    max.min(min.max(value))
}

/// 缩放手柄：外接矩形八个方位，直线与箭头改用起点/终点；箭头另有曲线中点的弯曲手柄。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    NW,
    N,
    NE,
    E,
    SE,
    S,
    SW,
    W,
    Start,
    End,
    /// 箭头曲线中点：拖动它把箭头弯成二次贝塞尔曲线。
    Control,
}

impl Handle {
    pub const BOX: [Self; 8] = [
        Self::NW,
        Self::N,
        Self::NE,
        Self::E,
        Self::SE,
        Self::S,
        Self::SW,
        Self::W,
    ];

    /// 手柄在外接矩形上的位置；起点/终点不在此列。
    pub fn point(self, b: Bounds) -> Point {
        let (fx, fy) = match self {
            Self::NW => (0.0, 0.0),
            Self::N => (0.5, 0.0),
            Self::NE => (1.0, 0.0),
            Self::E => (1.0, 0.5),
            Self::SE => (1.0, 1.0),
            Self::S => (0.5, 1.0),
            Self::SW => (0.0, 1.0),
            Self::W => (0.0, 0.5),
            Self::Start | Self::End | Self::Control => (0.0, 0.0),
        };
        Point {
            x: b.x + b.width * fx,
            y: b.y + b.height * fy,
        }
    }

    fn west(self) -> bool {
        matches!(self, Self::NW | Self::W | Self::SW)
    }
    fn east(self) -> bool {
        matches!(self, Self::NE | Self::E | Self::SE)
    }
    fn north(self) -> bool {
        matches!(self, Self::NW | Self::N | Self::NE)
    }
    fn south(self) -> bool {
        matches!(self, Self::SW | Self::S | Self::SE)
    }
}

/// 直线与箭头用两个端点编辑，其余图形用外接矩形八向手柄。
pub fn uses_endpoints(kind: Kind) -> bool {
    matches!(kind, Kind::Line | Kind::Arrow)
}

/// 由两点得到归一化矩形。
pub fn normalize(a: Point, b: Point) -> Bounds {
    Bounds {
        x: a.x.min(b.x),
        y: a.y.min(b.y),
        width: (a.x - b.x).abs(),
        height: (a.y - b.y).abs(),
    }
}

/// 拖动手柄后的矩形：手柄所在的边移到 `p`，越过对边时自动翻转。
pub fn resize_bounds(b: Bounds, handle: Handle, p: Point) -> Bounds {
    let mut a = Point { x: b.x, y: b.y };
    let mut c = Point {
        x: b.right(),
        y: b.bottom(),
    };
    if handle.west() {
        a.x = p.x;
    }
    if handle.east() {
        c.x = p.x;
    }
    if handle.north() {
        a.y = p.y;
    }
    if handle.south() {
        c.y = p.y;
    }
    normalize(a, c)
}

/// 箭头曲线中点（t = 0.5）：弯曲手柄的位置；直线箭头为两端点的中点。
pub fn curve_midpoint(shape: &Annotation) -> Point {
    let (a, b) = (shape.start, shape.end);
    let c = shape.control.unwrap_or(Point { x: (a.x + b.x) / 2.0, y: (a.y + b.y) / 2.0 });
    Point {
        x: 0.25 * a.x + 0.5 * c.x + 0.25 * b.x,
        y: 0.25 * a.y + 0.5 * c.y + 0.25 * b.y,
    }
}

/// 让曲线在 t = 0.5 处经过 `m` 的控制点；离直线中点不到 2 像素时视为拉直，返回 None。
pub fn control_through(start: Point, end: Point, m: Point) -> Option<Point> {
    let mid = Point { x: (start.x + end.x) / 2.0, y: (start.y + end.y) / 2.0 };
    ((m.x - mid.x).hypot(m.y - mid.y) >= 2.0).then_some(Point { x: 2.0 * m.x - mid.x, y: 2.0 * m.y - mid.y })
}

/// 箭头主线经过的点：直线为起止两点，曲线按长度采样二次贝塞尔曲线（约每 4 像素一段）。
/// 其他标注返回起止两点。
pub fn curve_points(shape: &Annotation) -> Vec<Point> {
    let (a, b) = (shape.start, shape.end);
    let Some(c) = shape.control.filter(|_| shape.kind == Kind::Arrow) else {
        return vec![a, b];
    };
    let length = (c.x - a.x).hypot(c.y - a.y) + (b.x - c.x).hypot(b.y - c.y);
    let count = ((length / 4.0).ceil() as usize).clamp(8, 512);
    (0..=count)
        .map(|i| {
            let t = i as f64 / count as f64;
            let u = 1.0 - t;
            Point {
                x: u * u * a.x + 2.0 * u * t * c.x + t * t * b.x,
                y: u * u * a.y + 2.0 * u * t * c.y + t * t * b.y,
            }
        })
        .collect()
}

/// 闭合头部（实心、轮廓）时把主线两端缩到三角形底边，避免线头从尖端或空心三角里露出来。
pub fn trim_tips(shape: &Annotation, mut points: Vec<Point>) -> Vec<Point> {
    if shape.kind != Kind::Arrow || shape.arrow_tip == ArrowTip::Open || points.len() < 2 {
        return points;
    }
    let size = tip_size(shape);
    let (at_end, at_start) = match shape.arrow_heads {
        ArrowHeads::End => (true, false),
        ArrowHeads::Start => (false, true),
        ArrowHeads::Both | ArrowHeads::Dimension => (true, true),
    };
    if at_end {
        points = trim_from_end(points, size);
    }
    if at_start {
        points.reverse();
        points = trim_from_end(points, size);
        points.reverse();
    }
    points
}

/// 从折线末端剪掉 `length` 长度；不足时只留起点。
fn trim_from_end(mut points: Vec<Point>, mut length: f64) -> Vec<Point> {
    while points.len() >= 2 && length > 0.0 {
        let b = points[points.len() - 1];
        let a = points[points.len() - 2];
        let segment = (b.x - a.x).hypot(b.y - a.y);
        if segment > length {
            let t = (segment - length) / segment;
            let last = points.len() - 1;
            points[last] = Point { x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t };
            return points;
        }
        length -= segment;
        points.pop();
    }
    if points.len() < 2 {
        let p = points[0];
        points.push(p);
    }
    points
}

/// 路径类标注取全部路径点，曲线箭头取曲线采样点，其他取起止点。
pub fn bounds(shape: &Annotation) -> Bounds {
    let curve;
    let points: &[Point] = if !shape.points.is_empty() {
        &shape.points
    } else {
        curve = curve_points(shape);
        &curve
    };
    let (mut left, mut top) = (f64::INFINITY, f64::INFINITY);
    let (mut right, mut bottom) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for p in points {
        left = left.min(p.x);
        top = top.min(p.y);
        right = right.max(p.x);
        bottom = bottom.max(p.y);
    }
    Bounds {
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
    }
}

/// 用新的外接矩形替换起止点，其余样式不变。
pub fn with_bounds(shape: &Annotation, b: Bounds) -> Annotation {
    Annotation {
        start: Point { x: b.x, y: b.y },
        end: Point {
            x: b.right(),
            y: b.bottom(),
        },
        ..shape.clone()
    }
}

pub fn map_shape(shape: &Annotation, map: impl Fn(Point) -> Point) -> Annotation {
    Annotation {
        start: map(shape.start),
        end: map(shape.end),
        points: shape.points.iter().copied().map(&map).collect(),
        control: shape.control.map(&map),
        ..shape.clone()
    }
}

/// 整体平移；位移先限制在 `crop` 内，图形不会被拖出可编辑范围。
pub fn move_shape(shape: &Annotation, dx: f64, dy: f64, crop: Bounds) -> Annotation {
    let b = bounds(shape);
    let dx = clamp(dx, crop.x - b.x, crop.right() - b.right());
    let dy = clamp(dy, crop.y - b.y, crop.bottom() - b.bottom());
    map_shape(shape, |p| Point {
        x: p.x + dx,
        y: p.y + dy,
    })
}

/// 仿射缩放全部路径点；外接矩形某一维为 0（水平/垂直线）时落在新矩形中线，避免除以零。
pub fn resize_shape(shape: &Annotation, handle: Handle, p: Point, crop: Bounds) -> Annotation {
    let p = crop.clamp(p);
    match handle {
        Handle::Start => Annotation {
            start: p,
            ..shape.clone()
        },
        Handle::End => Annotation {
            end: p,
            ..shape.clone()
        },
        Handle::Control => Annotation {
            control: control_through(shape.start, shape.end, p),
            ..shape.clone()
        },
        _ => {
            let b = bounds(shape);
            let next = resize_bounds(b, handle, p);
            map_shape(shape, |v| Point {
                x: next.x
                    + if b.width != 0.0 {
                        (v.x - b.x) / b.width
                    } else {
                        0.5
                    } * next.width,
                y: next.y
                    + if b.height != 0.0 {
                        (v.y - b.y) / b.height
                    } else {
                        0.5
                    } * next.height,
            })
        }
    }
}

/// 箭头头部 `(尖端, 两翼端点)`：单向在终点，反向在起点，双向与尺寸标注线两端都有；`render` 与命中测试共用。
/// 曲线箭头的头部沿端点处的切线方向（从控制点指向端点）。
pub fn arrow_heads(shape: &Annotation) -> Vec<(Point, [Point; 2])> {
    let (a, b) = (shape.start, shape.end);
    let size = tip_size(shape);
    let end = (b, wings(direction_from(shape, b, a), b, size));
    let start = (a, wings(direction_from(shape, a, b), a, size));
    match shape.arrow_heads {
        ArrowHeads::End => vec![end],
        ArrowHeads::Start => vec![start],
        ArrowHeads::Both | ArrowHeads::Dimension => vec![end, start],
    }
}

/// 尺寸标注线两端垂直于主线的界线（以端点为中点，长度约为箭头翼长的 2.4 倍）；其他箭头为空。
pub fn dimension_ticks(shape: &Annotation) -> Vec<(Point, Point)> {
    if shape.arrow_heads != ArrowHeads::Dimension {
        return Vec::new();
    }
    let (a, b) = (shape.start, shape.end);
    let half = (shape.width * 4.0).max(10.0) * 1.2;
    // 每端的界线垂直于该端点处的切线；直线时就是主线方向。
    [(a, direction_from(shape, a, b)), (b, direction_from(shape, b, a))]
        .into_iter()
        .filter_map(|(p, from)| {
            let (dx, dy) = (p.x - from.x, p.y - from.y);
            let length = dx.hypot(dy);
            if length == 0.0 {
                return None;
            }
            let (nx, ny) = (-dy / length * half, dx / length * half);
            Some((Point { x: p.x + nx, y: p.y + ny }, Point { x: p.x - nx, y: p.y - ny }))
        })
        .collect()
}

/// 端点 `p` 处切线的来向：曲线为控制点（与端点重合时退回另一端），直线为另一端 `other`。
fn direction_from(shape: &Annotation, p: Point, other: Point) -> Point {
    shape.control.filter(|c| shape.kind == Kind::Arrow && (c.x, c.y) != (p.x, p.y)).unwrap_or(other)
}

/// 箭头翼长：随线宽变大，至少 10 像素；短箭头的翼不超过两端点距离的 45%，双向箭头两端合计也不会重叠。
fn tip_size(shape: &Annotation) -> f64 {
    let chord = (shape.end.x - shape.start.x).hypot(shape.end.y - shape.start.y);
    (shape.width * 4.0).max(10.0).min(chord * 0.45)
}

/// 从 `a` 方向指向尖端 `b` 的两翼端点，翼长 `size`。
fn wings(a: Point, b: Point, size: f64) -> [Point; 2] {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let length = dx.hypot(dy);
    if length == 0.0 || size <= 0.0 {
        return [b, b];
    }
    let (ux, uy) = (dx / length, dy / length);
    [
        Point {
            x: b.x - ux * size + uy * size * 0.5,
            y: b.y - uy * size - ux * size * 0.5,
        },
        Point {
            x: b.x - ux * size - uy * size * 0.5,
            y: b.y - uy * size + ux * size * 0.5,
        },
    ]
}

fn segment_distance(p: Point, a: Point, b: Point) -> f64 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let squared = dx * dx + dy * dy;
    let t = clamp(
        ((p.x - a.x) * dx + (p.y - a.y) * dy) / if squared == 0.0 { 1.0 } else { squared },
        0.0,
        1.0,
    );
    (p.x - a.x - t * dx).hypot(p.y - a.y - t * dy)
}

/// 从最后绘制的图形开始命中。`interiors` 为真时封闭图形内部也算命中（选择/移动），
/// 删除整项时只按实际笔迹命中；`skip_erase` 跳过局部擦除笔迹。
pub fn hit_test(
    shapes: &[Annotation],
    p: Point,
    tolerance: f64,
    skip_erase: bool,
    interiors: bool,
) -> Option<usize> {
    let hit = |s: &Annotation| {
        let b = bounds(s);
        let t = tolerance + s.width / 2.0;
        if matches!(s.kind, Kind::Erase) && s.points.len() == 1 {
            return (p.x - s.start.x).hypot(p.y - s.start.y) <= t;
        }
        if !s.points.is_empty() {
            return s
                .points
                .windows(2)
                .any(|w| segment_distance(p, w[0], w[1]) <= t);
        }
        if matches!(s.kind, Kind::Line | Kind::Arrow) {
            return curve_points(s).windows(2).any(|w| segment_distance(p, w[0], w[1]) <= t)
                || (matches!(s.kind, Kind::Arrow)
                    && arrow_heads(s).iter().any(|(tip, wings)| {
                        wings.iter().any(|w| segment_distance(p, *w, *tip) <= t)
                    }));
        }
        // 填充过的内部也是实际笔迹，整项删除时点在内部同样命中。
        let interiors = interiors || s.fill != Fill::None;
        if matches!(s.kind, Kind::Ellipse) {
            let (rx, ry) = (b.width / 2.0, b.height / 2.0);
            if rx <= 0.0 || ry <= 0.0 {
                return false;
            }
            let radius = ((p.x - b.x - rx) / rx).hypot((p.y - b.y - ry) / ry);
            return if interiors {
                radius <= 1.0 + t / rx.min(ry)
            } else {
                (radius - 1.0).abs() <= t / rx.min(ry)
            };
        }
        let inside =
            p.x >= b.x - t && p.x <= b.right() + t && p.y >= b.y - t && p.y <= b.bottom() + t;
        inside
            && (!matches!(s.kind, Kind::Rectangle)
                || interiors
                || (p.x - b.x)
                    .abs()
                    .min((p.x - b.right()).abs())
                    .min((p.y - b.y).abs())
                    .min((p.y - b.bottom()).abs())
                    <= t)
    };
    (0..shapes.len())
        .rev()
        .find(|&i| !(skip_erase && matches!(shapes[i].kind, Kind::Erase)) && hit(&shapes[i]))
}

/// 文字、序号与局部滤镜携带受限 PNG（见 `raster` 模块）。
pub fn is_raster(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Text | Kind::Number | Kind::Mosaic | Kind::Blur | Kind::Magnify
    )
}

fn valid_zoom(zoom: f64) -> Result<f64, String> {
    if zoom.is_finite() && (2.0..=4.0).contains(&zoom) {
        Ok(zoom)
    } else {
        Err("放大倍数须为 2～4。".into())
    }
}

/// 放大镜采样区域：镜框中心按倍数缩小的部分，始终在镜框内部。
pub fn magnifier_source(shape: &Annotation) -> Result<Bounds, String> {
    let b = bounds(shape);
    let zoom = valid_zoom(shape.magnification.unwrap_or(2.0))?;
    let (width, height) = (b.width / zoom, b.height / zoom);
    Ok(Bounds {
        x: b.x + (b.width - width) / 2.0,
        y: b.y + (b.height - height) / 2.0,
        width,
        height,
    })
}

/// 由框出的内容生成镜框：以内容为中心按倍数展开；放不下时先等比缩小，再平移回 `crop` 内。
pub fn magnifier_lens(source: Bounds, zoom: f64, crop: Bounds) -> Result<Bounds, String> {
    let zoom = valid_zoom(zoom)?;
    let fit = 1.0_f64
        .min(crop.width / (source.width * zoom))
        .min(crop.height / (source.height * zoom));
    let (width, height) = (source.width * zoom * fit, source.height * zoom * fit);
    Ok(Bounds {
        x: clamp(
            source.x + (source.width - width) / 2.0,
            crop.x,
            crop.right() - width,
        ),
        y: clamp(
            source.y + (source.height - height) / 2.0,
            crop.y,
            crop.bottom() - height,
        ),
        width,
        height,
    })
}

/// 序号由当前图层推导：撤销/删除末项后可复用，删除中间项不重排已有序号。
pub fn next_number(shapes: &[Annotation]) -> u32 {
    shapes
        .iter()
        .filter(|s| matches!(s.kind, Kind::Number))
        .filter_map(|s| s.text.as_deref()?.parse::<u32>().ok())
        .max()
        .unwrap_or(0)
        + 1
}

/// 比较可见几何与样式；跳过 raster，避免逐字符比较 base64 PNG。
pub fn same_shape(a: &Annotation, b: &Annotation) -> bool {
    let point = |p: Point, q: Point| p.x == q.x && p.y == q.y;
    std::mem::discriminant(&a.kind) == std::mem::discriminant(&b.kind)
        && a.color == b.color
        && a.width == b.width
        && a.opacity == b.opacity
        && a.magnification.unwrap_or(2.0) == b.magnification.unwrap_or(2.0)
        && point(a.start, b.start)
        && point(a.end, b.end)
        && a.text == b.text
        && a.font_size == b.font_size
        && a.font_family == b.font_family
        && a.line_style == b.line_style
        && a.arrow_heads == b.arrow_heads
        && a.arrow_tip == b.arrow_tip
        && match (a.control, b.control) {
            (Some(x), Some(y)) => point(x, y),
            (x, y) => x.is_none() && y.is_none(),
        }
        && a.fill == b.fill
        && a.corner_radius == b.corner_radius
        && a.background == b.background
        && a.outline == b.outline
        && a.points.len() == b.points.len()
        && a.points.iter().zip(&b.points).all(|(p, q)| point(*p, *q))
}

/// 撤销历史最多 50 步；唯一栅格字符串总量（按每字符两字节保守估算，与前端一致）不超过 32 MiB。
pub const HISTORY_STEPS: usize = 50;
pub const HISTORY_RASTER_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Default)]
pub struct History {
    past: Vec<Vec<Annotation>>,
    present: Vec<Annotation>,
    future: Vec<Vec<Annotation>>,
}

impl History {
    pub fn new(present: Vec<Annotation>) -> Self {
        Self {
            past: Vec::new(),
            present,
            future: Vec::new(),
        }
    }
    pub fn present(&self) -> &[Annotation] {
        &self.present
    }
    pub fn can_undo(&self) -> bool {
        !self.past.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.future.is_empty()
    }

    /// 提交新结果并清空重做栈；始终保留当前结果，超出预算时优先淘汰最旧的步骤。
    pub fn commit(&mut self, shapes: Vec<Annotation>) {
        let mut seen = HashSet::new();
        let mut bytes = 0usize;
        let mut include = |snapshot: &[Annotation], seen: &mut HashSet<String>| {
            for raster in snapshot.iter().filter_map(|s| s.raster.as_ref()) {
                if seen.insert(raster.clone()) {
                    bytes += raster.len() * 2;
                }
            }
            bytes
        };
        include(&shapes, &mut seen);
        let mut candidates = std::mem::take(&mut self.past);
        candidates.push(std::mem::replace(&mut self.present, shapes));
        let skip = candidates.len().saturating_sub(HISTORY_STEPS);
        let candidates: Vec<_> = candidates.into_iter().skip(skip).collect();
        let mut start = candidates.len();
        for index in (0..candidates.len()).rev() {
            if include(&candidates[index], &mut seen) > HISTORY_RASTER_BYTES {
                break;
            }
            start = index;
        }
        self.past = candidates.into_iter().skip(start).collect();
        self.future.clear();
    }

    pub fn undo(&mut self) -> bool {
        let Some(last) = self.past.pop() else {
            return false;
        };
        self.future.push(std::mem::replace(&mut self.present, last));
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(last) = self.future.pop() else {
            return false;
        };
        self.past.push(std::mem::replace(&mut self.present, last));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(kind: Kind, a: (f64, f64), b: (f64, f64)) -> Annotation {
        Annotation {
            kind,
            start: Point { x: a.0, y: a.1 },
            end: Point { x: b.0, y: b.1 },
            color: "#ff0000".into(),
            width: 2.0,
            opacity: 1.0,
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
            fill: Default::default(),
            corner_radius: 0.0,
            background: None,
            outline: None,
        }
    }
    const CROP: Bounds = Bounds {
        x: 0.0,
        y: 0.0,
        width: 100.0,
        height: 100.0,
    };

    #[test]
    fn move_is_clamped_to_crop_and_resize_flips_past_opposite_edge() {
        let s = shape(Kind::Rectangle, (10.0, 10.0), (30.0, 20.0));
        let moved = move_shape(&s, 200.0, -50.0, CROP);
        assert_eq!(
            bounds(&moved),
            Bounds {
                x: 80.0,
                y: 0.0,
                width: 20.0,
                height: 10.0
            }
        );
        let resized = resize_shape(&s, Handle::E, Point { x: 0.0, y: 15.0 }, CROP);
        assert_eq!(
            bounds(&resized),
            Bounds {
                x: 0.0,
                y: 10.0,
                width: 10.0,
                height: 10.0
            }
        );
        let line = shape(Kind::Line, (10.0, 10.0), (50.0, 10.0));
        let end = resize_shape(&line, Handle::End, Point { x: 150.0, y: 40.0 }, CROP);
        assert_eq!((end.end.x, end.end.y), (100.0, 40.0));
        // 水平线按外接矩形缩放时 y 落在新矩形中线，不出现 NaN。
        let scaled = resize_shape(&line, Handle::S, Point { x: 0.0, y: 30.0 }, CROP);
        assert!(scaled.start.y.is_finite() && scaled.start.y == 20.0);
    }

    #[test]
    fn hit_test_prefers_topmost_and_respects_interiors() {
        let a = shape(Kind::Rectangle, (10.0, 10.0), (50.0, 50.0));
        let b = shape(Kind::Ellipse, (20.0, 20.0), (40.0, 40.0));
        let shapes = vec![a, b];
        assert_eq!(
            hit_test(&shapes, Point { x: 30.0, y: 30.0 }, 2.0, true, true),
            Some(1)
        );
        // 不含内部时，椭圆中心与矩形中心都不算命中。
        assert_eq!(
            hit_test(&shapes, Point { x: 30.0, y: 30.0 }, 2.0, true, false),
            None
        );
        assert_eq!(
            hit_test(&shapes, Point { x: 10.0, y: 30.0 }, 2.0, true, false),
            Some(0)
        );
        let mut erase = shape(Kind::Erase, (70.0, 70.0), (70.0, 70.0));
        erase.points = vec![erase.start];
        let shapes = vec![erase];
        assert_eq!(
            hit_test(&shapes, Point { x: 70.0, y: 70.0 }, 2.0, true, true),
            None
        );
        assert_eq!(
            hit_test(&shapes, Point { x: 70.0, y: 70.0 }, 2.0, false, false),
            Some(0)
        );
    }

    #[test]
    fn magnifier_lens_expands_around_source_and_fits_crop() {
        let source = Bounds {
            x: 40.0,
            y: 40.0,
            width: 10.0,
            height: 10.0,
        };
        let lens = magnifier_lens(source, 2.0, CROP).unwrap();
        assert_eq!(
            lens,
            Bounds {
                x: 35.0,
                y: 35.0,
                width: 20.0,
                height: 20.0
            }
        );
        let big = Bounds {
            x: 0.0,
            y: 0.0,
            width: 80.0,
            height: 40.0,
        };
        let lens = magnifier_lens(big, 4.0, CROP).unwrap();
        assert!(lens.width <= 100.0 && lens.x >= 0.0 && lens.right() <= 100.0);
        assert!(magnifier_lens(source, 5.0, CROP).is_err());
        let mut s = with_bounds(&shape(Kind::Magnify, (0.0, 0.0), (0.0, 0.0)), lens);
        s.magnification = Some(4.0);
        let back = magnifier_source(&s).unwrap();
        assert!((back.width - lens.width / 4.0).abs() < 1e-9);
    }

    #[test]
    fn numbers_continue_from_maximum_and_history_undoes_and_redoes() {
        let mut one = shape(Kind::Number, (0.0, 0.0), (10.0, 10.0));
        one.text = Some("1".into());
        let mut five = one.clone();
        five.text = Some("5".into());
        assert_eq!(next_number(&[one.clone(), five]), 6);
        assert_eq!(next_number(&[]), 1);
        let mut history = History::default();
        history.commit(vec![one.clone()]);
        history.commit(vec![]);
        assert!(history.undo());
        assert_eq!(history.present().len(), 1);
        assert!(history.redo());
        assert!(history.present().is_empty());
        assert!(!history.redo());
        for _ in 0..80 {
            history.commit(vec![one.clone()]);
        }
        let mut steps = 0;
        while history.undo() {
            steps += 1;
        }
        assert_eq!(steps, HISTORY_STEPS);
    }

    #[test]
    fn history_drops_oldest_steps_when_raster_budget_is_exceeded() {
        let mut history = History::default();
        for index in 0..6 {
            let mut s = shape(Kind::Mosaic, (0.0, 0.0), (10.0, 10.0));
            // 每步一个 8 MiB（按两字节/字符计 16 MiB）的不同栅格。
            s.raster = Some(format!("{index}{}", "a".repeat(4 * 1024 * 1024)));
            history.commit(vec![s]);
        }
        let mut steps = 0;
        while history.undo() {
            steps += 1;
        }
        assert!(steps <= 2, "steps={steps}");
    }

    #[test]
    fn same_shape_ignores_raster_but_not_geometry() {
        let a = shape(Kind::Blur, (0.0, 0.0), (10.0, 10.0));
        let mut b = a.clone();
        b.raster = Some("x".into());
        assert!(same_shape(&a, &b));
        b.end.x = 11.0;
        assert!(!same_shape(&a, &b));
    }
}
