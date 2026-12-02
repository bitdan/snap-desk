//! 标注编辑几何与撤销历史：外接矩形、移动、缩放、命中测试、放大镜镜框、序号与历史。
//!
//! 供截图与贴图共用。
//! 坐标全部是原图物理像素；`crop` 是允许编辑的范围（截图选区或贴图整图）。
use super::{
    ellipse_point, region, region_coverage, stroke_path, uses_points, Annotation, ArrowHeads, ArrowTip, Caps, Fill, Frame,
    Kind, Point, Region,
};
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

/// 缩放手柄：外接矩形八个方位，直线与箭头改用起点/终点与两个弯曲手柄。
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
    /// 直线与箭头曲线上 t = 1/3、2/3 处的点：拖动把线弯成三次贝塞尔曲线，另一个手柄不动。
    Bend1,
    Bend2,
    /// 矩形、椭圆上边中点外侧：拖动它绕中心旋转。
    Rotate,
    /// 扇形弧线的起点与终点：拖动改起始角与扫角。
    ArcStart,
    ArcEnd,
    /// 圆环内圈：拖动改内外半径比。
    Inner,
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
            Self::Start | Self::End | Self::Bend1 | Self::Bend2 | Self::Rotate | Self::ArcStart | Self::ArcEnd | Self::Inner => {
                (0.0, 0.0)
            }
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

/// 可以弯成曲线的标注：直线与箭头（含箭头文字的箭头）。
pub fn curved(kind: Kind) -> bool {
    matches!(kind, Kind::Line | Kind::Arrow)
}

fn lerp(a: Point, b: Point, t: f64) -> Point {
    Point { x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t }
}

fn distance(a: Point, b: Point) -> f64 {
    (a.x - b.x).hypot(a.y - b.y)
}

/// 曲线的两个三次贝塞尔控制点。三次曲线原样返回；旧版二次曲线升阶为形状完全相同的三次曲线；
/// 直线返回两端点之间的三等分点（此时曲线就是这条直线）。
pub fn cubic_controls(shape: &Annotation) -> (Point, Point) {
    let (a, b) = (shape.start, shape.end);
    match (shape.control.filter(|_| curved(shape.kind)), shape.control2) {
        (Some(c1), Some(c2)) => (c1, c2),
        (Some(c), None) => (lerp(a, c, 2.0 / 3.0), lerp(b, c, 2.0 / 3.0)),
        _ => (lerp(a, b, 1.0 / 3.0), lerp(a, b, 2.0 / 3.0)),
    }
}

/// 三次贝塞尔曲线在 `t` 处的点。
fn cubic_at(shape: &Annotation, t: f64) -> Point {
    let (a, b) = (shape.start, shape.end);
    let (c1, c2) = cubic_controls(shape);
    let u = 1.0 - t;
    let (k0, k1, k2, k3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
    Point {
        x: k0 * a.x + k1 * c1.x + k2 * c2.x + k3 * b.x,
        y: k0 * a.y + k1 * c1.y + k2 * c2.y + k3 * b.y,
    }
}

/// 两个弯曲手柄：曲线上 t = 1/3 与 t = 2/3 处的点，直线时为三等分点。
pub fn curve_handles(shape: &Annotation) -> [Point; 2] {
    [cubic_at(shape, 1.0 / 3.0), cubic_at(shape, 2.0 / 3.0)]
}

/// 让曲线在 t = 1/3、2/3 处分别经过 `m1`、`m2` 的控制点（解二元一次方程组）。
/// 两点都离直线三等分点不到 2 像素时视为拉直，控制点清空。
fn through(shape: &Annotation, m1: Point, m2: Point) -> Annotation {
    let (a, b) = (shape.start, shape.end);
    let straight = distance(m1, lerp(a, b, 1.0 / 3.0)) < 2.0 && distance(m2, lerp(a, b, 2.0 / 3.0)) < 2.0;
    if straight {
        return straighten(shape);
    }
    // B(1/3) = (8a + 12c1 + 6c2 + b) / 27，B(2/3) = (a + 6c1 + 12c2 + 8b) / 27。
    let r1 = Point { x: 27.0 * m1.x - 8.0 * a.x - b.x, y: 27.0 * m1.y - 8.0 * a.y - b.y };
    let r2 = Point { x: 27.0 * m2.x - a.x - 8.0 * b.x, y: 27.0 * m2.y - a.y - 8.0 * b.y };
    Annotation {
        control: Some(Point { x: (2.0 * r1.x - r2.x) / 18.0, y: (2.0 * r1.y - r2.y) / 18.0 }),
        control2: Some(Point { x: (2.0 * r2.x - r1.x) / 18.0, y: (2.0 * r2.y - r1.y) / 18.0 }),
        ..shape.clone()
    }
}

/// 恢复为直线（双击曲线）。
pub fn straighten(shape: &Annotation) -> Annotation {
    Annotation { control: None, control2: None, ..shape.clone() }
}

/// 曲线上离 `p` 最近处的参数 t（按 64 段采样，Shift 拖动线身时决定从哪里弯）。
pub fn nearest_t(shape: &Annotation, p: Point) -> f64 {
    (0..=64)
        .map(|i| f64::from(i) / 64.0)
        .min_by(|x, y| distance(cubic_at(shape, *x), p).total_cmp(&distance(cubic_at(shape, *y), p)))
        .unwrap_or(0.5)
}

/// Shift 拖动线身：让曲线 t 处的点跟着鼠标移动 (dx, dy)，两端点不动。
/// 两个控制点按各自对该点的影响权重分摊位移（满足约束的最小改动），t 越靠近哪一端，那一侧弯得越多。
pub fn bend_shape(shape: &Annotation, t: f64, dx: f64, dy: f64) -> Annotation {
    let t = clamp(t, 0.15, 0.85);
    let (c1, c2) = cubic_controls(shape);
    let (w1, w2) = (3.0 * (1.0 - t) * (1.0 - t) * t, 3.0 * (1.0 - t) * t * t);
    let k = 1.0 / (w1 * w1 + w2 * w2);
    let next = Annotation {
        control: Some(Point { x: c1.x + w1 * k * dx, y: c1.y + w1 * k * dy }),
        control2: Some(Point { x: c2.x + w2 * k * dx, y: c2.y + w2 * k * dy }),
        ..shape.clone()
    };
    let [m1, m2] = curve_handles(&next);
    through(&next, m1, m2)
}

/// 端点移动后控制点随两端连线一起平移、旋转、缩放，曲线保持原来的弯曲形状。
fn carry_controls(shape: &Annotation, start: Point, end: Point) -> Annotation {
    let (a, b) = (shape.start, shape.end);
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let squared = dx * dx + dy * dy;
    let (ex, ey) = (end.x - start.x, end.y - start.y);
    let carry = |c: Point| {
        // c - a = u·d + v·d⊥，换到新的连线上。
        let (rx, ry) = (c.x - a.x, c.y - a.y);
        let (u, v) = ((rx * dx + ry * dy) / squared, (ry * dx - rx * dy) / squared);
        Point { x: start.x + u * ex - v * ey, y: start.y + u * ey + v * ex }
    };
    let follow = squared > 1e-9 && curved(shape.kind);
    Annotation {
        start,
        end,
        control: if follow { shape.control.map(carry) } else { shape.control },
        control2: if follow { shape.control2.map(carry) } else { shape.control2 },
        ..shape.clone()
    }
}

/// 直线与箭头主线经过的点：直的为起止两点，曲线按长度采样三次贝塞尔曲线（约每 4 像素一段）。
/// 其他标注返回起止两点。
pub fn curve_points(shape: &Annotation) -> Vec<Point> {
    let (a, b) = (shape.start, shape.end);
    if !curved(shape.kind) || shape.control.is_none() {
        return vec![a, b];
    }
    let (c1, c2) = cubic_controls(shape);
    let length = distance(a, c1) + distance(c1, c2) + distance(c2, b);
    let count = ((length / 4.0).ceil() as usize).clamp(8, 512);
    (0..=count).map(|i| cubic_at(shape, i as f64 / count as f64)).collect()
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

/// 平滑折线：均匀 Catmull-Rom 样条经过每个点，两端按首尾点复制补出切线。
/// 每段按长度约 4 像素取一点（2～32 段），总点数有上限，导出与命中测试的耗时都有界。
pub fn spline(points: &[Point]) -> Vec<Point> {
    if points.len() < 3 {
        return points.to_vec();
    }
    let at = |i: isize| points[i.clamp(0, points.len() as isize - 1) as usize];
    let mut out = vec![points[0]];
    for i in 0..points.len() as isize - 1 {
        let (p0, p1, p2, p3) = (at(i - 1), at(i), at(i + 1), at(i + 2));
        let steps = ((distance(p1, p2) / 4.0).ceil() as usize).clamp(2, 32);
        for step in 1..=steps {
            let t = step as f64 / steps as f64;
            let (t2, t3) = (t * t, t * t * t);
            let axis = |a: f64, b: f64, c: f64, d: f64| {
                0.5 * (2.0 * b + (c - a) * t + (2.0 * a - 5.0 * b + 4.0 * c - d) * t2 + (3.0 * b - a - 3.0 * c + d) * t3)
            };
            out.push(Point { x: axis(p0.x, p1.x, p2.x, p3.x), y: axis(p0.y, p1.y, p2.y, p3.y) });
        }
        if out.len() >= 16_384 {
            break;
        }
    }
    out
}

/// 折线实际经过的点（平滑时为样条采样点）。
fn polyline_path(shape: &Annotation) -> Vec<Point> {
    if shape.smooth {
        spline(&shape.points)
    } else {
        shape.points.clone()
    }
}

/// 折线端点箭头 `(尖端, 两翼端点)`，方向沿末段切线；翼长与箭头一致，短折线不超过总长的 45%。
pub fn polyline_heads(shape: &Annotation) -> Vec<(Point, [Point; 2])> {
    if shape.kind != Kind::Polyline || !matches!(shape.caps, Caps::End | Caps::Both) {
        return Vec::new();
    }
    let path = polyline_path(shape);
    let total: f64 = path.windows(2).map(|w| distance(w[0], w[1])).sum();
    let size = (shape.width * 4.0).max(10.0).min(total * 0.45);
    // 尖端前第一个与它不重合的点给出方向。
    let head = |points: Vec<Point>| {
        let tip = *points.first()?;
        let from = *points.iter().find(|p| (p.x, p.y) != (tip.x, tip.y))?;
        Some((tip, wings(from, tip, size)))
    };
    let mut out: Vec<_> = head(path.iter().rev().copied().collect()).into_iter().collect();
    if shape.caps == Caps::Both {
        out.extend(head(path));
    }
    out
}

/// 折线两端圆点 `(圆心, 直径)`：直径约 2.5 倍线宽，至少 6 像素。
pub fn cap_dots(shape: &Annotation) -> Vec<(Point, f64)> {
    if shape.kind != Kind::Polyline || shape.caps != Caps::Dots || shape.points.is_empty() {
        return Vec::new();
    }
    let diameter = (shape.width * 2.5).max(6.0);
    let (first, last) = (shape.points[0], shape.points[shape.points.len() - 1]);
    vec![(first, diameter), (last, diameter)]
}

/// 画笔路径平滑：先按 2 像素等距重采样，再用前后各 3 个采样点的滑动平均消除手抖，
/// 最后用 Douglas-Peucker（0.5 像素）去掉多余的点。两端点保持不动；Shift 画出的直线段只在拐角处略圆。
pub fn smooth_points(points: &[Point]) -> Vec<Point> {
    if points.len() < 3 {
        return points.to_vec();
    }
    let mut samples = vec![points[0]];
    let mut carry = 0.0_f64;
    for w in points.windows(2) {
        let length = distance(w[0], w[1]);
        let mut at = 2.0 - carry;
        while at <= length {
            samples.push(lerp(w[0], w[1], at / length));
            at += 2.0;
        }
        carry = (carry + length) % 2.0;
        if samples.len() > 16_384 {
            return points.to_vec();
        }
    }
    let last = points[points.len() - 1];
    samples.push(last);
    let n = samples.len();
    let averaged: Vec<Point> = (0..n)
        .map(|i| {
            if i == 0 || i == n - 1 {
                return samples[i];
            }
            // 靠近两端时窗口收窄，端点附近不会被拉向内侧。
            let reach = 3.min(i).min(n - 1 - i);
            let window = &samples[i - reach..=i + reach];
            let count = window.len() as f64;
            Point {
                x: window.iter().map(|p| p.x).sum::<f64>() / count,
                y: window.iter().map(|p| p.y).sum::<f64>() / count,
            }
        })
        .collect();
    let simplified = simplify(&averaged, 0.5);
    if simplified.len() > 2048 {
        points.to_vec()
    } else {
        simplified
    }
}

/// Douglas-Peucker 折线化简，保留首尾点。
fn simplify(points: &[Point], tolerance: f64) -> Vec<Point> {
    if points.len() < 3 {
        return points.to_vec();
    }
    let mut keep = vec![false; points.len()];
    keep[0] = true;
    keep[points.len() - 1] = true;
    let mut stack = vec![(0, points.len() - 1)];
    while let Some((a, b)) = stack.pop() {
        let (index, far) = (a + 1..b)
            .map(|i| (i, segment_distance(points[i], points[a], points[b])))
            .fold((a, 0.0), |best, item| if item.1 > best.1 { item } else { best });
        if far > tolerance {
            keep[index] = true;
            stack.push((a, index));
            stack.push((index, b));
        }
    }
    points.iter().zip(keep).filter_map(|(p, k)| k.then_some(*p)).collect()
}

/// Shift 吸附：从 `from` 指向 `to` 的方向取最近的 45° 整数倍，长度为在该方向上的投影。
pub fn snap_direction(from: Point, to: Point) -> Point {
    let (dx, dy) = (to.x - from.x, to.y - from.y);
    let angle = (dy.atan2(dx) / std::f64::consts::FRAC_PI_4).round() * std::f64::consts::FRAC_PI_4;
    let (ux, uy) = (angle.cos(), angle.sin());
    let length = dx * ux + dy * uy;
    Point { x: from.x + ux * length, y: from.y + uy * length }
}

/// Shift 拖出正方形、正圆：短边跟随长边，保持拖动方向。
pub fn snap_square(from: Point, to: Point) -> Point {
    let (dx, dy) = (to.x - from.x, to.y - from.y);
    let side = dx.abs().max(dy.abs());
    Point { x: from.x + side * dx.signum(), y: from.y + side * dy.signum() }
}

/// 画笔形态的马赛克与模糊：笔迹外扩半个笔刷直径才是实际范围。
fn brushed(shape: &Annotation) -> bool {
    matches!(shape.kind, Kind::Mosaic | Kind::Blur) && region(shape) == Region::Brush
}

/// 命中测试与预览留白用的笔迹宽度：画笔形态的遮挡取笔刷直径，其余取线宽。
pub fn stroke_width(shape: &Annotation) -> f64 {
    if brushed(shape) {
        shape.brush
    } else {
        shape.width
    }
}

/// 路径类标注取全部路径点，曲线箭头取曲线采样点，旋转的矩形、椭圆取旋转后四角，其他取起止点。
/// 画笔形态的遮挡再外扩半个笔刷直径。
pub fn bounds(shape: &Annotation) -> Bounds {
    let b = path_bounds(shape);
    if brushed(shape) && !shape.points.is_empty() {
        let r = shape.brush / 2.0;
        return Bounds { x: b.x - r, y: b.y - r, width: b.width + shape.brush, height: b.height + shape.brush };
    }
    b
}

fn path_bounds(shape: &Annotation) -> Bounds {
    let curve;
    let points: &[Point] = if !shape.points.is_empty() {
        &shape.points
    } else if shape.kind.rotatable() && shape.rotation != 0.0 {
        curve = corners(shape).to_vec();
        &curve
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
        control2: shape.control2.map(&map),
        ..shape.clone()
    }
}

/// 矩形、椭圆旋转后外接矩形的四角（局部坐标 NW、NE、SE、SW 转到原图）。
pub fn corners(shape: &Annotation) -> [Point; 4] {
    let frame = Frame::of(shape);
    let (hx, hy) = frame.half;
    [(-hx, -hy), (hx, -hy), (hx, hy), (-hx, hy)].map(|(x, y)| frame.world(Point { x, y }))
}

/// 整体平移；位移先限制在 `crop` 内，图形不会被拖出可编辑范围。
/// 旋转后已经探出范围的图形可以往回拖，但不会被拖得更远。
pub fn move_shape(shape: &Annotation, dx: f64, dy: f64, crop: Bounds) -> Annotation {
    let b = bounds(shape);
    let dx = clamp(dx, (crop.x - b.x).min(0.0), (crop.right() - b.right()).max(0.0));
    let dy = clamp(dy, (crop.y - b.y).min(0.0), (crop.bottom() - b.bottom()).max(0.0));
    map_shape(shape, |p| Point {
        x: p.x + dx,
        y: p.y + dy,
    })
}

/// 仿射缩放全部路径点；外接矩形某一维为 0（水平/垂直线）时落在新矩形中线，避免除以零。
pub fn resize_shape(shape: &Annotation, handle: Handle, p: Point, crop: Bounds) -> Annotation {
    let p = crop.clamp(p);
    match handle {
        Handle::Start => carry_controls(shape, p, shape.end),
        Handle::End => carry_controls(shape, shape.start, p),
        Handle::Bend1 | Handle::Bend2 => {
            let [m1, m2] = curve_handles(shape);
            if handle == Handle::Bend1 {
                through(shape, p, m2)
            } else {
                through(shape, m1, p)
            }
        }
        Handle::Rotate | Handle::ArcStart | Handle::ArcEnd | Handle::Inner => fit_unrotated(&turn_shape(shape, handle, p), crop),
        _ if shape.kind.rotatable() => fit_unrotated(&resize_local(shape, handle, p, crop), crop),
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

/// 矩形、椭圆按局部坐标缩放：手柄所在的边跟随鼠标，对边在原图中保持不动，旋转角不变。
/// 中心限制在 `crop` 内，旋转后探出范围的图形仍可导出。
fn resize_local(shape: &Annotation, handle: Handle, p: Point, crop: Bounds) -> Annotation {
    let frame = Frame::of(shape);
    let (hx, hy) = frame.half;
    let local = Bounds { x: -hx, y: -hy, width: hx * 2.0, height: hy * 2.0 };
    let next = resize_bounds(local, handle, frame.local(p));
    let center = crop.clamp(frame.world(Point { x: next.x + next.width / 2.0, y: next.y + next.height / 2.0 }));
    let (w, h) = (next.width / 2.0, next.height / 2.0);
    Annotation {
        start: Point { x: center.x - w, y: center.y - h },
        end: Point { x: center.x + w, y: center.y + h },
        ..shape.clone()
    }
}

/// 未旋转的矩形、椭圆须完整落在 `crop` 内（只有旋转后的才允许探出）：转回 0° 或取消旋转时
/// 先整体平移回范围内，仍放不下再把两角裁到范围内。其他图形与旋转中的图形原样返回。
pub fn fit_unrotated(shape: &Annotation, crop: Bounds) -> Annotation {
    if !shape.kind.rotatable() || shape.rotation != 0.0 {
        return shape.clone();
    }
    let b = normalize(shape.start, shape.end);
    let dx = clamp(0.0, crop.x - b.x, crop.right() - b.right());
    let dy = clamp(0.0, crop.y - b.y, crop.bottom() - b.bottom());
    let moved = map_shape(shape, |p| Point { x: p.x + dx, y: p.y + dy });
    Annotation { start: crop.clamp(moved.start), end: crop.clamp(moved.end), ..moved }
}

/// 角度靠近 45° 的整数倍（4° 以内）时吸附过去，转回水平或常用角度不必对得很准。
fn snap_angle(degrees: f64) -> f64 {
    let nearest = (degrees / 45.0).round() * 45.0;
    if (degrees - nearest).abs() <= 4.0 {
        nearest
    } else {
        degrees
    }
}

/// 把角度规范到 (-180, 180]。
fn wrap_angle(degrees: f64) -> f64 {
    let d = degrees.rem_euclid(360.0);
    if d > 180.0 {
        d - 360.0
    } else {
        d
    }
}

/// 旋转手柄与扇形、圆环手柄：鼠标换算到局部坐标后求角度或半径比。
fn turn_shape(shape: &Annotation, handle: Handle, p: Point) -> Annotation {
    use super::{MAX_ARC_SWEEP, MAX_INNER_RATIO, MIN_ARC_SWEEP, MIN_INNER_RATIO};
    let frame = Frame::of(shape);
    let (hx, hy) = frame.half;
    let mut next = shape.clone();
    let local = frame.local(p);
    // 鼠标所在的椭圆参数角；半轴为 0 时退化成方向角。
    let parametric = || (local.y / hy.max(1e-9)).atan2(local.x / hx.max(1e-9)).to_degrees();
    match handle {
        Handle::Rotate if shape.kind.rotatable() => {
            let (dx, dy) = (p.x - frame.center.x, p.y - frame.center.y);
            if dx.hypot(dy) >= 1.0 {
                // 手柄在上方：鼠标正上方为 0°。
                next.rotation = wrap_angle(snap_angle(wrap_angle(dy.atan2(dx).to_degrees() + 90.0)));
            }
        }
        Handle::ArcStart if shape.kind == Kind::Ellipse && shape.arc_sweep > 0.0 => {
            let end = shape.arc_start + shape.arc_sweep;
            let start = snap_angle(parametric());
            next.arc_sweep = clamp((end - start).rem_euclid(360.0), MIN_ARC_SWEEP, MAX_ARC_SWEEP);
            next.arc_start = (end - next.arc_sweep).rem_euclid(360.0);
        }
        Handle::ArcEnd if shape.kind == Kind::Ellipse && shape.arc_sweep > 0.0 => {
            let end = snap_angle(parametric());
            next.arc_sweep = clamp((end - shape.arc_start).rem_euclid(360.0), MIN_ARC_SWEEP, MAX_ARC_SWEEP);
        }
        Handle::Inner if shape.kind == Kind::Ellipse && shape.inner_ratio > 0.0 && hx > 0.0 && hy > 0.0 => {
            next.inner_ratio = clamp((local.x / hx).hypot(local.y / hy), MIN_INNER_RATIO, MAX_INNER_RATIO);
        }
        _ => {}
    }
    next
}

/// 圆环内圈手柄所在的参数角：扇形取弧线中间，完整圆环取右下方，避开外接矩形的八个手柄。
fn inner_angle(shape: &Annotation) -> f64 {
    if shape.arc_sweep > 0.0 {
        shape.arc_start + shape.arc_sweep / 2.0
    } else {
        45.0
    }
}

/// 选中图形的编辑手柄与位置（原图像素），命中时按此顺序优先。`rotate_offset` 为旋转手柄到上边的距离，
/// 由宿主按屏幕像素换算，缩放后手柄离图形的距离不变。
pub fn handles(shape: &Annotation, rotate_offset: f64) -> Vec<(Handle, Point)> {
    if uses_endpoints(shape.kind) {
        // 端点优先：极短的箭头上弯曲手柄与端点重叠时仍能拖动端点。
        let [m1, m2] = curve_handles(shape);
        return vec![(Handle::Start, shape.start), (Handle::End, shape.end), (Handle::Bend1, m1), (Handle::Bend2, m2)];
    }
    if !shape.kind.rotatable() {
        let b = bounds(shape);
        return Handle::BOX.into_iter().map(|h| (h, h.point(b))).collect();
    }
    let frame = Frame::of(shape);
    let (hx, hy) = frame.half;
    let mut out = Vec::new();
    if shape.kind == Kind::Ellipse {
        if shape.arc_sweep > 0.0 {
            out.push((Handle::ArcStart, frame.world(ellipse_point(hx, hy, 1.0, shape.arc_start))));
            out.push((Handle::ArcEnd, frame.world(ellipse_point(hx, hy, 1.0, shape.arc_start + shape.arc_sweep))));
        }
        if shape.inner_ratio > 0.0 {
            out.push((Handle::Inner, frame.world(ellipse_point(hx, hy, shape.inner_ratio, inner_angle(shape)))));
        }
    }
    let local = Bounds { x: -hx, y: -hy, width: hx * 2.0, height: hy * 2.0 };
    out.extend(Handle::BOX.into_iter().map(|h| (h, frame.world(h.point(local)))));
    out.push((Handle::Rotate, frame.world(Point { x: 0.0, y: -hy - rotate_offset })));
    out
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

/// 端点 `p` 处切线的来向：曲线为该端的控制点（与端点重合时依次退回另一个控制点、另一端），直线为另一端 `other`。
fn direction_from(shape: &Annotation, p: Point, other: Point) -> Point {
    if !curved(shape.kind) || shape.control.is_none() {
        return other;
    }
    let (c1, c2) = cubic_controls(shape);
    let at_end = (p.x, p.y) == (shape.end.x, shape.end.y);
    let (near, far) = if at_end { (c2, c1) } else { (c1, c2) };
    [near, far].into_iter().find(|c| (c.x, c.y) != (p.x, p.y)).unwrap_or(other)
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
        let t = tolerance + stroke_width(s) / 2.0;
        // 单击落下的擦除点、遮挡笔刷点只有一个路径点。
        if uses_points(s) && s.points.len() == 1 {
            return distance(p, s.points[0]) <= t;
        }
        if !s.points.is_empty() {
            let path = if s.kind == Kind::Polyline { polyline_path(s) } else { s.points.clone() };
            return path.windows(2).any(|w| segment_distance(p, w[0], w[1]) <= t)
                || polyline_heads(s).iter().any(|(tip, wings)| wings.iter().any(|w| segment_distance(p, *w, *tip) <= t));
        }
        // 椭圆形态的荧光笔、擦除与遮挡按椭圆内部命中。
        if region(s) == Region::Ellipse {
            let frame = Frame::of(s);
            let grown = Annotation { start: Point { x: b.x - t, y: b.y - t }, end: Point { x: b.right() + t, y: b.bottom() + t }, ..s.clone() };
            return region_coverage(&grown, &Frame::of(&grown), frame.local(p)) > 0.0;
        }
        if matches!(s.kind, Kind::Line | Kind::Arrow) {
            return curve_points(s).windows(2).any(|w| segment_distance(p, w[0], w[1]) <= t)
                || (matches!(s.kind, Kind::Arrow)
                    && arrow_heads(s).iter().any(|(tip, wings)| {
                        wings.iter().any(|w| segment_distance(p, *w, *tip) <= t)
                    }));
        }
        // 矩形、椭圆（含旋转、扇形、圆环）：靠近轮廓即命中；内部只在选择/移动或有填充时算命中
        // （填充过的内部也是实际笔迹，整项删除时点在内部同样命中）。
        // 文字整块都算笔迹：落在（可能旋转的）外接矩形内即命中。
        if s.kind == Kind::Text {
            let frame = Frame::of(s);
            let q = frame.local(p);
            return q.x.abs() <= frame.half.0 + t && q.y.abs() <= frame.half.1 + t;
        }
        if s.kind.rotatable() {
            if stroke_path(s).0.iter().any(|(a, c)| segment_distance(p, *a, *c) <= t) {
                return true;
            }
            let frame = Frame::of(s);
            return (interiors || s.fill != Fill::None) && region_coverage(s, &frame, frame.local(p)) > 0.0;
        }
        p.x >= b.x - t && p.x <= b.right() + t && p.y >= b.y - t && p.y <= b.bottom() + t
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

/// 删除第 `index` 项序号后补号：数值比它大的序号各减一，返回需要重新栅格化的下标与改好的标注
/// （仍在原数组中的下标，调用方删除 `index` 后再写回）。删的不是序号时为空。
pub fn renumber_after_removal(shapes: &[Annotation], index: usize) -> Vec<(usize, Annotation)> {
    let value = |s: &Annotation| s.text.as_deref().and_then(|t| t.parse::<u16>().ok());
    let Some(removed) = shapes.get(index).filter(|s| s.kind == Kind::Number).and_then(value) else {
        return Vec::new();
    };
    shapes
        .iter()
        .enumerate()
        .filter(|(i, s)| *i != index && s.kind == Kind::Number)
        .filter_map(|(i, s)| {
            let current = value(s).filter(|v| *v > removed)?;
            Some((i, Annotation { text: Some((current - 1).to_string()), raster: None, ..s.clone() }))
        })
        .collect()
}

/// 序号由当前图层推导：撤销/删除末项后可复用；删除中间项时由 [`renumber_after_removal`] 补号。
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
        && [(a.control, b.control), (a.control2, b.control2)].into_iter().all(|pair| match pair {
            (Some(x), Some(y)) => point(x, y),
            (x, y) => x.is_none() && y.is_none(),
        })
        && a.fill == b.fill
        && a.corner_radius == b.corner_radius
        && a.rotation == b.rotation
        && a.arc_start == b.arc_start
        && a.arc_sweep == b.arc_sweep
        && a.inner_ratio == b.inner_ratio
        && a.background == b.background
        && a.outline == b.outline
        && a.bold == b.bold
        && a.italic == b.italic
        && a.region == b.region
        && a.brush == b.brush
        && a.blend == b.blend
        && a.smooth == b.smooth
        && a.caps == b.caps
        && a.number_style == b.number_style
        && a.badge == b.badge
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

    #[test]
    fn smoothing_keeps_ends_removes_jitter_and_keeps_straight_runs_straight() {
        // 沿 y=10 的手抖折线：平滑后两端不动，各点更靠近中线，直线段化简成很少的点。
        let jitter: Vec<Point> = (0..=60).map(|i| Point { x: f64::from(i), y: 10.0 + if i % 2 == 0 { 1.5 } else { -1.5 } }).collect();
        let smooth = smooth_points(&jitter);
        assert_eq!((smooth[0].x, smooth[0].y), (jitter[0].x, jitter[0].y));
        let (last, end) = (smooth[smooth.len() - 1], jitter[jitter.len() - 1]);
        assert_eq!((last.x, last.y), (end.x, end.y));
        let inner = &smooth[1..smooth.len() - 1];
        assert!(inner.iter().all(|p| (p.y - 10.0).abs() < 1.0), "抖动被抹平");
        let straight = smooth_points(&[Point { x: 0.0, y: 0.0 }, Point { x: 50.0, y: 0.0 }, Point { x: 100.0, y: 0.0 }]);
        assert_eq!(straight.len(), 2, "直线只留两端");
        assert!(smooth_points(&[Point { x: 1.0, y: 1.0 }]).len() == 1);
    }

    #[test]
    fn shift_snaps_directions_and_squares() {
        let o = Point { x: 0.0, y: 0.0 };
        let p = snap_direction(o, Point { x: 10.0, y: 1.0 });
        assert!((p.y).abs() < 1e-9 && (p.x - 10.0).abs() < 0.1);
        let p = snap_direction(o, Point { x: 10.0, y: 9.0 });
        assert!((p.x - p.y).abs() < 1e-9, "接近对角线时吸附到 45°");
        let p = snap_square(o, Point { x: -4.0, y: 9.0 });
        assert_eq!((p.x, p.y), (-9.0, 9.0));
    }

    #[test]
    fn deleting_a_number_renumbers_only_larger_numbers() {
        let number = |value: &str| Annotation { text: Some(value.into()), raster: Some("x".into()), ..shape(Kind::Number, (0.0, 0.0), (10.0, 10.0)) };
        let shapes = vec![number("1"), number("2"), shape(Kind::Line, (0.0, 0.0), (5.0, 5.0)), number("3"), number("4")];
        let renumbered = renumber_after_removal(&shapes, 1);
        let values: Vec<_> = renumbered.iter().map(|(i, s)| (*i, s.text.clone().unwrap(), s.raster.is_none())).collect();
        assert_eq!(values, vec![(3, "2".into(), true), (4, "3".into(), true)]);
        assert!(renumber_after_removal(&shapes, 4).is_empty(), "删除最大的序号不用补号");
        assert!(renumber_after_removal(&shapes, 2).is_empty(), "删除的不是序号");
    }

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

    #[test]
    fn rotate_handle_turns_and_box_handles_resize_in_the_rotated_frame() {
        let near = |a: Point, x: f64, y: f64| (a.x - x).abs() < 1e-9 && (a.y - y).abs() < 1e-9;
        let s = shape(Kind::Ellipse, (20.0, 40.0), (60.0, 60.0));
        let at = |s: &Annotation, h: Handle| handles(s, 8.0).into_iter().find(|(k, _)| *k == h).map(|(_, p)| p).unwrap();
        // 旋转手柄在上边中点上方 8 像素；拖到右侧（偏 3° 内）吸附为 90°。
        assert!(near(at(&s, Handle::Rotate), 40.0, 32.0));
        let turned = resize_shape(&s, Handle::Rotate, Point { x: 60.0, y: 51.0 }, CROP);
        assert_eq!(turned.rotation, 90.0);
        assert_eq!(bounds(&turned), Bounds { x: 30.0, y: 30.0, width: 20.0, height: 40.0 });
        let free = resize_shape(&s, Handle::Rotate, Point { x: 60.0, y: 40.0 }, CROP);
        assert!((free.rotation - 63.43).abs() < 0.01);
        // 命中测试跟着旋转：竖起来后上方在内部，原来右侧不再命中。
        let list = std::slice::from_ref(&turned);
        assert!(hit_test(list, Point { x: 40.0, y: 35.0 }, 1.0, false, true).is_some());
        assert!(hit_test(list, Point { x: 55.0, y: 50.0 }, 1.0, false, true).is_none());
        // 转 90° 后局部 E 手柄在下方；向下拖 10 像素，对边（局部 W，上方）不动。
        assert!(near(at(&turned, Handle::E), 40.0, 70.0));
        let longer = resize_shape(&turned, Handle::E, Point { x: 40.0, y: 80.0 }, CROP);
        assert!(near(at(&longer, Handle::W), 40.0, 30.0) && near(at(&longer, Handle::E), 40.0, 80.0));
        assert_eq!(longer.rotation, 90.0);
        // 转回 0° 时外接矩形若探出范围会被移回来。
        let mut edge = shape(Kind::Rectangle, (0.0, 0.0), (100.0, 10.0));
        edge.rotation = 90.0;
        edge = move_shape(&edge, -45.0, 0.0, CROP);
        let flat = resize_shape(&edge, Handle::Rotate, Point { x: edge.start.x + 50.0, y: -100.0 }, CROP);
        assert_eq!(flat.rotation, 0.0);
        assert!(CROP.contains(flat.start) && CROP.contains(flat.end));
    }

    #[test]
    fn sector_and_ring_handles_change_angles_and_thickness() {
        let mut s = shape(Kind::Ellipse, (20.0, 20.0), (60.0, 60.0));
        s.arc_sweep = 90.0;
        let at = |s: &Annotation, h: Handle| handles(s, 8.0).into_iter().find(|(k, _)| *k == h).map(|(_, p)| p);
        let start = at(&s, Handle::ArcStart).unwrap();
        assert!((start.x - 60.0).abs() < 1e-9 && (start.y - 40.0).abs() < 1e-9);
        // 终点拖到左侧：扫角 180°；起点拖到上方：终点不动，扫角变为 270°。
        let half = resize_shape(&s, Handle::ArcEnd, Point { x: 10.0, y: 41.0 }, CROP);
        assert_eq!((half.arc_start, half.arc_sweep), (0.0, 180.0));
        let wide = resize_shape(&half, Handle::ArcStart, Point { x: 40.0, y: 0.0 }, CROP);
        assert_eq!((wide.arc_start, wide.arc_sweep), (270.0, 270.0));
        assert!(at(&s, Handle::Inner).is_none());
        s.inner_ratio = 0.5;
        s.arc_sweep = 0.0;
        assert!(at(&s, Handle::ArcStart).is_none());
        let inner = at(&s, Handle::Inner).unwrap();
        let thin = resize_shape(&s, Handle::Inner, Point { x: 40.0 + (inner.x - 40.0) * 1.6, y: 40.0 + (inner.y - 40.0) * 1.6 }, CROP);
        assert!((thin.inner_ratio - 0.8).abs() < 1e-9);
        let clamped = resize_shape(&s, Handle::Inner, Point { x: 40.0, y: 40.0 }, CROP);
        assert_eq!(clamped.inner_ratio, crate::annotations::MIN_INNER_RATIO);
    }
}
