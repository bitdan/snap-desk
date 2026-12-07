//! 美化画面合成：背景 → 阴影 → 圆角画面 → 光标与点击波纹，全部在 CPU 上用 BGRA 完成。
//!
//! 背景与阴影整段只生成一次（[`Composer::new`]），每帧复制底图后按镜头视野双线性采样录制画面，
//! 画面层按行分块多线程处理。光标图像按缩放与倾斜做逆映射采样，热点对准光标位置。
use super::{camera::View, Background, Params};
use crate::recording::{cursor_track::CursorShape, frame::BgraImage};

/// 内置渐变：左上 → 右下两色（RGB）。
pub const GRADIENTS: [([u8; 3], [u8; 3]); 4] = [
    ([0x4f, 0x46, 0xe5], [0x06, 0xb6, 0xd4]),
    ([0xf9, 0x73, 0x16], [0xec, 0x48, 0x99]),
    ([0x0f, 0x17, 0x2a], [0x33, 0x41, 0x55]),
    ([0x22, 0xc5, 0x5e], [0x14, 0xb8, 0xa6]),
];
const SHADOW_ALPHA: f64 = 0.45;
/// 聚光外圈的最大压暗比例。
const SPOTLIGHT_DIM: f64 = 0.55;

/// 画面在画布中的位置与圆角（输出像素）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub canvas: (u32, u32),
    /// 内框左上角与宽高；与录制画面同宽高比。
    pub inner: (f64, f64, f64, f64),
    pub radius: f64,
}

impl Layout {
    /// 画布与录制画面同尺寸。
    pub fn new(size: (u32, u32), params: &Params) -> Self {
        Self::fit(size, size, params)
    }

    /// 录制画面按自身宽高比放进画布（四周留白后居中）；画布比例不同时多出的部分露出背景。
    pub fn fit(canvas: (u32, u32), source: (u32, u32), params: &Params) -> Self {
        let (w, h) = (f64::from(canvas.0), f64::from(canvas.1));
        let (sw, sh) = (f64::from(source.0.max(1)), f64::from(source.1.max(1)));
        let pad = params.padding.clamp(0.0, 0.25) * w.min(h);
        let scale = ((w - 2.0 * pad) / sw).min((h - 2.0 * pad) / sh).max(0.01);
        let (iw, ih) = (sw * scale, sh * scale);
        let radius = params.radius.clamp(0.0, 0.1) * w.min(h);
        Self { canvas, inner: ((w - iw) / 2.0, (h - ih) / 2.0, iw, ih), radius: radius.min(iw.min(ih) / 2.0) }
    }

    /// 录制画面坐标 → 输出坐标。
    pub fn to_output(&self, view: &View, source: (f64, f64), point: (f64, f64)) -> (f64, f64) {
        let (vx, vy, vw, vh) = view.rect(source);
        let (ix, iy, iw, ih) = self.inner;
        (ix + (point.0 - vx) * iw / vw, iy + (point.1 - vy) * ih / vh)
    }

    /// 圆角矩形在 (x, y) 像素中心的覆盖率（0–1），边缘抗锯齿。
    fn coverage(&self, x: f64, y: f64) -> f64 {
        let (ix, iy, iw, ih) = self.inner;
        let r = self.radius;
        let edge = |v: f64, lo: f64, hi: f64| (v - lo + 0.5).min(hi - v + 0.5).clamp(0.0, 1.0);
        let inside = edge(x, ix, ix + iw).min(edge(y, iy, iy + ih));
        if r <= 0.0 || inside <= 0.0 {
            return inside;
        }
        let cx = x.clamp(ix + r, ix + iw - r);
        let cy = y.clamp(iy + r, iy + ih - r);
        let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
        inside.min((r - d + 0.5).clamp(0.0, 1.0))
    }
}

#[derive(Clone)]
pub struct Composer {
    pub layout: Layout,
    /// 背景与阴影（BGRA）。
    base: Vec<u8>,
    threads: usize,
}

impl Composer {
    pub fn new(size: (u32, u32), params: &Params) -> Self {
        Self::fit(size, size, params)
    }

    /// 画布尺寸可与录制画面不同（输出比例、GIF 缩小）。
    pub fn fit(size: (u32, u32), source: (u32, u32), params: &Params) -> Self {
        let layout = Layout::fit(size, source, params);
        let (w, h) = (size.0 as usize, size.1 as usize);
        let mut base = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let color = match params.background {
                    Background::Solid(color) => color,
                    Background::Gradient(index) => {
                        let (a, b) = GRADIENTS[index % GRADIENTS.len()];
                        let u = (x as f64 / w.max(1) as f64 + y as f64 / h.max(1) as f64) / 2.0;
                        let mix = |i: usize| (f64::from(a[i]) + (f64::from(b[i]) - f64::from(a[i])) * u).round() as u8;
                        [mix(0), mix(1), mix(2)]
                    }
                };
                base[(y * w + x) * 4..][..4].copy_from_slice(&[color[2], color[1], color[0], 255]);
            }
        }
        if params.shadow {
            let shadow = shadow_mask(&layout, w, h);
            for (pixel, alpha) in base.chunks_exact_mut(4).zip(shadow) {
                let keep = 1.0 - f64::from(alpha) * SHADOW_ALPHA;
                for channel in &mut pixel[..3] {
                    *channel = (f64::from(*channel) * keep).round() as u8;
                }
            }
        }
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 16);
        Self { layout, base, threads }
    }

    /// 背景与阴影（BGRA，画布尺寸）；GPU 合成把它上传为常驻纹理。
    pub fn base(&self) -> &[u8] {
        &self.base
    }

    /// 合成一帧：底图 + 按视野采样的录制画面（圆角外透出底图）。
    pub fn render(&self, source: &BgraImage, view: &View, out: &mut BgraImage) {
        self.render_views(source, std::slice::from_ref(view), out);
    }

    /// 运动模糊：对快门期间的多个视野分别采样后取平均；只有一个视野时与 [`Composer::render`] 相同。
    pub fn render_views(&self, source: &BgraImage, views: &[View], out: &mut BgraImage) {
        let (w, h) = self.layout.canvas;
        if out.width != w || out.height != h {
            *out = BgraImage::new(w, h);
        }
        out.data.copy_from_slice(&self.base);
        crate::recording::stats::COPIES.cpu_copy(self.base.len());
        if views.is_empty() {
            return;
        }
        let size = (f64::from(source.width), f64::from(source.height));
        let (ix, iy, iw, ih) = self.layout.inner;
        let row_bytes = w as usize * 4;
        let first = iy.floor().max(0.0) as usize;
        let last = ((iy + ih).ceil() as usize).min(h as usize);
        let (x0, x1) = (ix.floor().max(0.0) as usize, ((ix + iw).ceil() as usize).min(w as usize));
        // 每个视野每列的采样位置与权重整帧相同，只算一次：(左像素, 右像素, 右侧权重 0–256)。
        let (sw, sh) = (source.width as i64, source.height as i64);
        let axis = |p: f64, origin: f64, k: f64, start: f64, limit: i64| {
            let s = start + (p + 0.5 - origin) * k - 0.5;
            let lo = s.floor();
            let weight = ((s - lo) * 256.0).round() as u32;
            let lo = lo as i64;
            (lo.clamp(0, limit - 1) as usize, (lo + 1).clamp(0, limit - 1) as usize, weight)
        };
        // 每个视野：(左上 x, 左上 y, 横向比例, 纵向比例)。
        let rects: Vec<(f64, f64, f64, f64)> = views
            .iter()
            .map(|view| {
                let (vx, vy, vw, vh) = view.rect(size);
                (vx, vy, vw / iw, vh / ih)
            })
            .collect();
        let columns: Vec<Vec<(usize, usize, u32)>> =
            rects.iter().map(|&(vx, _, kx, _)| (x0..x1).map(|x| axis(x as f64, ix, kx, vx, sw)).collect()).collect();
        let count = views.len() as u32;
        // 只有距内框边缘不足圆角半径（加 1 像素抗锯齿）的位置需要算覆盖率。
        let r = self.layout.radius + 1.0;
        let rows = &mut out.data[first * row_bytes..last * row_bytes];
        let per_thread = (last - first).div_ceil(self.threads).max(1);
        let stride = source.width as usize * 4;
        std::thread::scope(|scope| {
            for (chunk_index, chunk) in rows.chunks_mut(per_thread * row_bytes).enumerate() {
                let (layout, columns, rects, axis) = (&self.layout, &columns, &rects, &axis);
                scope.spawn(move || {
                    let mut lines = Vec::with_capacity(rects.len());
                    for (offset, row) in chunk.chunks_exact_mut(row_bytes).enumerate() {
                        let y = first + chunk_index * per_thread + offset;
                        let py = y as f64 + 0.5;
                        lines.clear();
                        lines.extend(rects.iter().map(|&(_, vy, _, ky)| {
                            let (top, bottom, fy) = axis(y as f64, iy, ky, vy, sh);
                            (&source.data[top * stride..][..stride], &source.data[bottom * stride..][..stride], fy)
                        }));
                        let edge_row = py < iy + r || py > iy + ih - r;
                        for column in 0..x1 - x0 {
                            let x = x0 + column;
                            let px = x as f64 + 0.5;
                            let cover = if edge_row || px < ix + r || px > ix + iw - r { layout.coverage(px, py) } else { 1.0 };
                            if cover <= 0.0 {
                                continue;
                            }
                            let pixel = &mut row[x * 4..x * 4 + 4];
                            for c in 0..3 {
                                let mut sum = 0u32;
                                for (&(top, bottom, fy), columns) in lines.iter().zip(columns) {
                                    let (left, right, fx) = columns[column];
                                    let mix = |line: &[u8]| u32::from(line[left * 4 + c]) * (256 - fx) + u32::from(line[right * 4 + c]) * fx;
                                    sum += (mix(top) * (256 - fy) + mix(bottom) * fy + 32_768) >> 16;
                                }
                                let value = ((sum + count / 2) / count) as u8;
                                pixel[c] = if cover >= 1.0 { value } else { (f64::from(value) * cover + f64::from(pixel[c]) * (1.0 - cover)).round() as u8 };
                            }
                        }
                    }
                });
            }
        });
    }

    /// 聚光：以 `center` 为圆心、`radius` 为半径保持原样，外圈逐渐压暗；`strength` 0–1 为淡入淡出程度。
    /// 只作用于画面内框，边缘柔和过渡（半径的 35%）。
    pub fn draw_spotlight(&self, out: &mut BgraImage, center: (f64, f64), radius: f64, strength: f64) {
        let strength = strength.clamp(0.0, 1.0);
        if strength < 0.01 || radius <= 0.0 {
            return;
        }
        let (x0, y0, x1, y1) = self.clip(out);
        let (x0, y0, x1, y1) = (x0 as usize, y0 as usize, x1 as usize, y1 as usize);
        let feather = radius * 0.35;
        let width = out.width as usize;
        let row_bytes = width * 4;
        let rows = &mut out.data[y0 * row_bytes..y1 * row_bytes];
        let per_thread = (y1 - y0).div_ceil(self.threads).max(1);
        std::thread::scope(|scope| {
            for (chunk_index, chunk) in rows.chunks_mut(per_thread * row_bytes).enumerate() {
                scope.spawn(move || {
                    for (offset, row) in chunk.chunks_exact_mut(row_bytes).enumerate() {
                        let dy = (y0 + chunk_index * per_thread + offset) as f64 + 0.5 - center.1;
                        for x in x0..x1 {
                            let dx = x as f64 + 0.5 - center.0;
                            let d = (dx * dx + dy * dy).sqrt();
                            if d <= radius {
                                continue;
                            }
                            let t = ((d - radius) / feather).min(1.0);
                            let mask = t * t * (3.0 - 2.0 * t);
                            let keep = 1.0 - SPOTLIGHT_DIM * strength * mask;
                            for channel in &mut row[x * 4..x * 4 + 3] {
                                *channel = (f64::from(*channel) * keep).round() as u8;
                            }
                        }
                    }
                });
            }
        });
    }

    /// 光标与波纹的绘制范围：画面内框与输出图像的交集（像素边界）。
    fn clip(&self, out: &BgraImage) -> (f64, f64, f64, f64) {
        let (ix, iy, iw, ih) = self.layout.inner;
        (
            ix.floor().max(0.0),
            iy.floor().max(0.0),
            (ix + iw).ceil().min(f64::from(out.width)),
            (iy + ih).ceil().min(f64::from(out.height)),
        )
    }

    /// 画光标：`at` 为热点的输出位置，`scale` 为相对原始光标的倍率，`tilt` 为倾斜角度（度）。
    pub fn draw_cursor(&self, out: &mut BgraImage, shape: &CursorShape, at: (f64, f64), scale: f64, tilt: f64) {
        if scale <= 0.0 {
            return;
        }
        let (sin, cos) = tilt.to_radians().sin_cos();
        let (hx, hy) = (f64::from(shape.hotspot.0), f64::from(shape.hotspot.1));
        // 光标四角经缩放、绕热点旋转后的外接框。
        let corners = [(0.0, 0.0), (f64::from(shape.width), 0.0), (0.0, f64::from(shape.height)), (f64::from(shape.width), f64::from(shape.height))];
        let mapped = corners.map(|(cx, cy)| {
            let (dx, dy) = ((cx - hx) * scale, (cy - hy) * scale);
            (at.0 + dx * cos - dy * sin, at.1 + dx * sin + dy * cos)
        });
        // 只画在画面内框里：光标在录制区域内但不在放大视野里时，不压到外框背景上。
        let (cx0, cy0, cx1, cy1) = self.clip(out);
        let min_x = mapped.iter().map(|p| p.0).fold(f64::MAX, f64::min).floor().max(cx0) as i64;
        let max_x = mapped.iter().map(|p| p.0).fold(f64::MIN, f64::max).ceil().min(cx1) as i64;
        let min_y = mapped.iter().map(|p| p.1).fold(f64::MAX, f64::min).floor().max(cy0) as i64;
        let max_y = mapped.iter().map(|p| p.1).fold(f64::MIN, f64::max).ceil().min(cy1) as i64;
        for y in min_y..max_y {
            for x in min_x..max_x {
                // 逆映射：输出像素中心 → 光标图像坐标。
                let (dx, dy) = (x as f64 + 0.5 - at.0, y as f64 + 0.5 - at.1);
                let (ux, uy) = ((dx * cos + dy * sin) / scale + hx - 0.5, (-dx * sin + dy * cos) / scale + hy - 0.5);
                let [r, g, b, a] = sprite_sample(shape, ux, uy);
                if a <= 0.0 {
                    continue;
                }
                let index = (y as usize * out.width as usize + x as usize) * 4;
                let pixel = &mut out.data[index..index + 4];
                for (c, value) in [(0, b), (1, g), (2, r)] {
                    pixel[c] = (value + f64::from(pixel[c]) * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }

    /// 点击波纹：从按下位置扩散的圆环，`progress` 0–1，`size` 为最大半径（输出像素）。
    pub fn draw_ripple(&self, out: &mut BgraImage, center: (f64, f64), progress: f64, size: f64, color: [u8; 3]) {
        if !(0.0..1.0).contains(&progress) {
            return;
        }
        let radius = size * (0.25 + 0.75 * progress);
        let thickness = (size * 0.12).max(1.5);
        let alpha = 0.7 * (1.0 - progress);
        let reach = radius + thickness;
        let (cx0, cy0, cx1, cy1) = self.clip(out);
        let (x0, x1) = ((center.0 - reach).floor().max(cx0) as i64, ((center.0 + reach).ceil()).min(cx1) as i64);
        let (y0, y1) = ((center.1 - reach).floor().max(cy0) as i64, ((center.1 + reach).ceil()).min(cy1) as i64);
        for y in y0..y1 {
            for x in x0..x1 {
                let d = ((x as f64 + 0.5 - center.0).powi(2) + (y as f64 + 0.5 - center.1).powi(2)).sqrt();
                let cover = (1.0 - (d - radius).abs() / (thickness / 2.0)).clamp(0.0, 1.0) * alpha;
                if cover <= 0.0 {
                    continue;
                }
                blend_rgb(out, x, y, color, cover);
            }
        }
    }

    /// 抗锯齿线段（移动尾迹、拖动轨迹、滚轮箭头）：只画在录制画面范围内。
    pub fn draw_segment(&self, out: &mut BgraImage, from: (f64, f64), to: (f64, f64), width: f64, color: [u8; 3], alpha: f64) {
        if alpha <= 0.0 {
            return;
        }
        let half = (width / 2.0).max(0.5);
        let reach = half + 1.0;
        let (cx0, cy0, cx1, cy1) = self.clip(out);
        let (x0, x1) = ((from.0.min(to.0) - reach).floor().max(cx0) as i64, (from.0.max(to.0) + reach).ceil().min(cx1) as i64);
        let (y0, y1) = ((from.1.min(to.1) - reach).floor().max(cy0) as i64, (from.1.max(to.1) + reach).ceil().min(cy1) as i64);
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        let length2 = dx * dx + dy * dy;
        for y in y0..y1 {
            for x in x0..x1 {
                let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
                let u = if length2 > 0.0 { (((px - from.0) * dx + (py - from.1) * dy) / length2).clamp(0.0, 1.0) } else { 0.0 };
                let d = ((px - from.0 - u * dx).powi(2) + (py - from.1 - u * dy).powi(2)).sqrt();
                let cover = (half + 0.5 - d).clamp(0.0, 1.0) * alpha;
                if cover > 0.0 {
                    blend_rgb(out, x, y, color, cover);
                }
            }
        }
    }
}

/// 按覆盖率把 RGB 颜色混进 BGRA 像素。
fn blend_rgb(out: &mut BgraImage, x: i64, y: i64, color: [u8; 3], cover: f64) {
    let index = (y as usize * out.width as usize + x as usize) * 4;
    let pixel = &mut out.data[index..index + 4];
    for (c, value) in [(0, color[2]), (1, color[1]), (2, color[0])] {
        pixel[c] = (f64::from(value) * cover + f64::from(pixel[c]) * (1.0 - cover)).round() as u8;
    }
}

/// 光标图像双线性采样，返回预乘后的 [r, g, b]（0–255）与透明度（0–1）；图像外为透明。
fn sprite_sample(shape: &CursorShape, x: f64, y: f64) -> [f64; 4] {
    let (fx, fy) = (x.floor(), y.floor());
    let (tx, ty) = (x - fx, y - fy);
    let at = |px: i64, py: i64| -> [f64; 4] {
        if px < 0 || py < 0 || px >= i64::from(shape.width) || py >= i64::from(shape.height) {
            return [0.0; 4];
        }
        let i = (py as usize * shape.width as usize + px as usize) * 4;
        let a = f64::from(shape.rgba[i + 3]) / 255.0;
        [f64::from(shape.rgba[i]) * a, f64::from(shape.rgba[i + 1]) * a, f64::from(shape.rgba[i + 2]) * a, a]
    };
    let (x0, y0) = (fx as i64, fy as i64);
    let (a, b, c, d) = (at(x0, y0), at(x0 + 1, y0), at(x0, y0 + 1), at(x0 + 1, y0 + 1));
    let mut out = [0.0; 4];
    for i in 0..4 {
        out[i] = (a[i] * (1.0 - tx) + b[i] * tx) * (1.0 - ty) + (c[i] * (1.0 - tx) + d[i] * tx) * ty;
    }
    out
}

/// 阴影遮罩：内框下移少许后做三次盒式模糊（近似高斯），值 0–1。
fn shadow_mask(layout: &Layout, w: usize, h: usize) -> Vec<f32> {
    let offset = f64::from(layout.canvas.1) * 0.012;
    let shifted = Layout { inner: (layout.inner.0, layout.inner.1 + offset, layout.inner.2, layout.inner.3), ..*layout };
    let mut mask: Vec<f32> = (0..w * h)
        .map(|i| shifted.coverage((i % w) as f64 + 0.5, (i / w) as f64 + 0.5) as f32)
        .collect();
    let radius = ((w.min(h) as f64) * 0.012).round().max(1.0) as usize;
    let mut scratch = vec![0f32; mask.len()];
    for _ in 0..3 {
        box_blur(&mask, &mut scratch, w, h, radius, true);
        box_blur(&scratch, &mut mask, w, h, radius, false);
    }
    mask
}

/// 一维盒式模糊（滑动窗口求和）；`horizontal` 选择方向，边缘按零延伸。
fn box_blur(src: &[f32], dst: &mut [f32], w: usize, h: usize, radius: usize, horizontal: bool) {
    let (lines, len) = if horizontal { (h, w) } else { (w, h) };
    let index = |line: usize, i: usize| if horizontal { line * w + i } else { i * w + line };
    let norm = 1.0 / (2 * radius + 1) as f32;
    for line in 0..lines {
        let mut sum = 0f32;
        for i in 0..=radius.min(len - 1) {
            sum += src[index(line, i)];
        }
        for i in 0..len {
            dst[index(line, i)] = sum * norm;
            if i + radius + 1 < len {
                sum += src[index(line, i + radius + 1)];
            }
            if i >= radius {
                sum -= src[index(line, i - radius)];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params() -> Params {
        Params { background: Background::Solid([10, 20, 30]), shadow: false, ..Params::default() }
    }

    #[test]
    fn layout_keeps_aspect_and_padding() {
        let layout = Layout::new((1000, 500), &Params { padding: 0.1, ..params() });
        let (x, y, w, h) = layout.inner;
        assert!((w / h - 2.0).abs() < 1e-9, "宽高比不变");
        assert!((y - 50.0).abs() < 1e-9 && x > 0.0);
        let full = View { center: (500.0, 250.0), scale: 1.0 };
        assert_eq!(layout.to_output(&full, (1000.0, 500.0), (0.0, 0.0)), (x, y));
    }

    #[test]
    fn other_aspect_ratios_letterbox_the_recording_on_the_background() {
        // 4:3 的录制放进 16:9 画布：高度占满（扣留白），左右露出背景。
        let layout = Layout::fit((1600, 900), (800, 600), &Params { padding: 0.0, ..params() });
        let (x, y, w, h) = layout.inner;
        assert_eq!((y, h), (0.0, 900.0));
        assert_eq!((x, w), (200.0, 1200.0));
        assert_eq!(Layout::fit((800, 600), (800, 600), &params()), Layout::new((800, 600), &params()));
    }

    #[test]
    fn renders_source_inside_and_background_outside_rounded_corners() {
        let p = Params { padding: 0.1, radius: 0.05, ..params() };
        let composer = Composer::new((200, 100), &p);
        let mut source = BgraImage::new(200, 100);
        for pixel in source.data.chunks_exact_mut(4) {
            pixel.copy_from_slice(&[255, 255, 255, 255]);
        }
        let mut out = BgraImage::new(1, 1);
        composer.render(&source, &View { center: (100.0, 50.0), scale: 1.0 }, &mut out);
        let at = |x: usize, y: usize| out.data[(y * 200 + x) * 4..][..3].to_vec();
        assert_eq!(at(100, 50), [255, 255, 255], "中心是录制画面");
        assert_eq!(at(1, 1), [30, 20, 10], "留白处是背景（BGRA）");
        let (ix, iy, _, _) = composer.layout.inner;
        assert_eq!(at(ix as usize, iy as usize), [30, 20, 10], "圆角外透出背景");
    }

    #[test]
    fn zoomed_view_samples_the_focused_area() {
        let composer = Composer::new((100, 100), &Params { padding: 0.0, radius: 0.0, ..params() });
        let mut source = BgraImage::new(100, 100);
        // 左半黑、右半白；放大 2× 看右半部分应全白。
        for (i, pixel) in source.data.chunks_exact_mut(4).enumerate() {
            let v = if i % 100 >= 50 { 255 } else { 0 };
            pixel.copy_from_slice(&[v, v, v, 255]);
        }
        let mut out = BgraImage::new(100, 100);
        composer.render(&source, &View { center: (75.0, 50.0), scale: 2.0 }, &mut out);
        // 第 0 列采样到 x=49.75，正好跨黑白分界，双线性混合；其余列全白。
        assert!(out.data.chunks_exact(4).enumerate().filter(|(i, _)| i % 100 != 0).all(|(_, p)| p[0] == 255));
    }

    #[test]
    fn motion_blur_averages_views_and_single_view_matches_render() {
        let composer = Composer::new((100, 100), &Params { padding: 0.0, radius: 0.0, ..params() });
        let mut source = BgraImage::new(100, 100);
        for (i, pixel) in source.data.chunks_exact_mut(4).enumerate() {
            let v = if i % 100 >= 50 { 255 } else { 0 };
            pixel.copy_from_slice(&[v, v, v, 255]);
        }
        let view = View { center: (50.0, 50.0), scale: 2.0 };
        let (mut one, mut many) = (BgraImage::new(100, 100), BgraImage::new(100, 100));
        composer.render(&source, &view, &mut one);
        composer.render_views(&source, &[view], &mut many);
        assert_eq!(one.data, many.data, "单视野与普通合成一致");
        // 两个视野左右各偏 10 像素：分界附近出现过渡灰，远处保持纯黑白。
        let views = [View { center: (45.0, 50.0), scale: 2.0 }, View { center: (55.0, 50.0), scale: 2.0 }];
        composer.render_views(&source, &views, &mut many);
        let at = |x: usize| many.data[(50 * 100 + x) * 4];
        assert_eq!((at(0), at(99)), (0, 255));
        assert!((100..=155).contains(&at(50)), "分界处混合：{}", at(50));
    }

    #[test]
    fn spotlight_keeps_the_center_and_dims_the_rest_of_the_frame() {
        let composer = Composer::new((200, 100), &Params { padding: 0.0, radius: 0.0, ..params() });
        let mut out = BgraImage::new(200, 100);
        out.data.fill(200);
        composer.draw_spotlight(&mut out, (50.0, 50.0), 20.0, 1.0);
        let at = |x: usize, y: usize| out.data[(y * 200 + x) * 4];
        assert_eq!(at(50, 50), 200, "圈内不变");
        assert_eq!(at(150, 50), 90, "远处压暗 55%");
        assert!(at(72, 50) > 90 && at(72, 50) < 200, "边缘柔和过渡");
        let mut faded = BgraImage::new(200, 100);
        faded.data.fill(200);
        composer.draw_spotlight(&mut faded, (50.0, 50.0), 20.0, 0.0);
        assert!(faded.data.iter().all(|v| *v == 200), "强度为 0 时不画");
    }

    #[test]
    fn cursor_is_clipped_to_the_frame() {
        let composer = Composer::new((100, 100), &Params { padding: 0.2, ..params() });
        let mut out = BgraImage::new(100, 100);
        let shape = CursorShape { width: 8, height: 8, hotspot: (0, 0), rgba: [255, 0, 0, 255].repeat(64) };
        // 热点在内框右侧之外（内框 x 20..80）：一个像素都不画。
        composer.draw_cursor(&mut out, &shape, (85.0, 50.0), 1.0, 0.0);
        assert!(out.data.chunks_exact(4).all(|p| p[2] == 0));
        // 跨在内框右边缘：只画内框里的部分。
        composer.draw_cursor(&mut out, &shape, (76.0, 50.0), 1.0, 0.0);
        let red = |x: usize| out.data[(52 * 100 + x) * 4 + 2];
        assert_eq!((red(78), red(81)), (255, 0));
    }

    #[test]
    fn cursor_hotspot_lands_on_position_and_ripple_fades() {
        let composer = Composer::new((50, 50), &params());
        let mut out = BgraImage::new(50, 50);
        let shape = CursorShape { width: 2, height: 2, hotspot: (0, 0), rgba: [255, 0, 0, 255].repeat(4) };
        composer.draw_cursor(&mut out, &shape, (10.0, 10.0), 2.0, 0.0);
        let at = |x: usize, y: usize| out.data[(y * 50 + x) * 4..][..3].to_vec();
        assert_eq!(at(11, 11), [0, 0, 255], "热点右下方是光标（红，BGRA）；(10,10) 为抗锯齿边缘");
        assert_eq!(at(9, 9), [0, 0, 0], "热点左上方不画");
        let mut ripple = BgraImage::new(50, 50);
        composer.draw_ripple(&mut ripple, (25.0, 25.0), 1.0, 10.0, [0x3b, 0x82, 0xf6]);
        assert!(ripple.data.chunks_exact(4).all(|p| p[..3] == [0, 0, 0]), "结束时不画");
    }
}
