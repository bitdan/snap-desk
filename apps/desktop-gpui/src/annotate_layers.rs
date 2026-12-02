//! 标注预览图层：已提交的图形缓存为底层，拖动中的草稿只在外接范围内重绘，
//! 换下的旧图像交还窗口释放纹理。
use super::*;

/// 预览图层：底层（已提交、未在拖动的图形）缓存到历史变化为止；草稿只在其外接范围内绘制。
/// 聚光灯与局部擦除影响整层，拖动时与底层合并重绘。被替换的图像放进 `retired`，
/// 由宿主调用 `cx.drop_image` 释放 GPU 纹理。
#[derive(Default)]
pub struct Layers {
    pub(super) base: Option<(LayerKey, Layer)>,
    pub(super) draft: Option<(u64, Layer)>,
    pub(super) retired: Vec<Arc<RenderImage>>,
    /// 标注所在的底图（与标注同一套原图坐标）：正片叠底的荧光笔据此算出与导出一致的颜色。
    /// 录屏标注下面是实时画面，没有底图，正片叠底预览按普通叠加显示（录像里仍按实际画面相乘）。
    pub(super) backdrop: Option<Arc<RgbaImage>>,
}

#[derive(Clone, PartialEq)]
pub(super) struct LayerKey {
    pub(super) version: u64,
    pub(super) excluded: Option<usize>,
    pub(super) crop: (i64, i64, u32, u32),
    /// 合并草稿时为草稿版本。
    pub(super) merged: Option<u64>,
    /// 见 [`Layers::backdrop_key`]。
    pub(super) backdrop: Option<usize>,
}

/// 一张预览图与其在原图中的位置（物理像素）。
#[derive(Clone)]
pub struct Layer {
    pub image: Arc<RenderImage>,
    pub x: i64,
    pub y: i64,
    pub width: u32,
    pub height: u32,
}

pub(super) fn pixel_rect(b: Bounds) -> (i64, i64, u32, u32) {
    let x = b.x.floor() as i64;
    let y = b.y.floor() as i64;
    let right = b.right().ceil() as i64;
    let bottom = b.bottom().ceil() as i64;
    (x, y, (right - x).max(0) as u32, (bottom - y).max(0) as u32)
}

pub(super) fn to_layer(mut image: RgbaImage, rect: (i64, i64, u32, u32)) -> Layer {
    for pixel in image.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Layer {
        image: Arc::new(RenderImage::new(vec![image::Frame::new(image)])),
        x: rect.0,
        y: rect.1,
        width: rect.2,
        height: rect.3,
    }
}

pub(super) fn draw(shapes: &[Annotation], rect: (i64, i64, u32, u32), backdrop: Option<&RgbaImage>) -> Option<RgbaImage> {
    if rect.2 == 0 || rect.3 == 0 || shapes.is_empty() {
        return None;
    }
    let mut image = RgbaImage::new(rect.2, rect.3);
    let origin = Point { x: rect.0 as f64, y: rect.1 as f64 };
    // 只有正片叠底需要底图；层上 (x, y) 对应底图 (x + rect.x, y + rect.y)。
    let multiply = shapes.iter().any(|s| s.blend == Blend::Multiply);
    let result = match backdrop.filter(|_| multiply) {
        Some(image_below) => {
            let backdrop = annotations::Backdrop { image: image_below, dx: rect.0, dy: rect.1 };
            annotations::render_over(&mut image, shapes, origin, backdrop)
        }
        None => annotations::render(&mut image, shapes, origin),
    };
    match result {
        Ok(()) => Some(image),
        Err(error) => {
            crate::logging::event("gpui.annotation_preview_failed").message(&error).warn();
            None
        }
    }
}

/// 栅格类草稿还没有像素数据（刚拖出的马赛克区域等）时不能交给 render，改画虚线框。
pub fn drawable(shape: &Annotation) -> bool {
    !edit::is_raster(shape.kind) || shape.raster.is_some()
}

impl Layers {
    pub fn base(&self) -> Option<&Layer> {
        self.base.as_ref().map(|(_, layer)| layer)
    }
    pub fn draft(&self) -> Option<&Layer> {
        self.draft.as_ref().map(|(_, layer)| layer)
    }
    pub fn take_retired(&mut self) -> Vec<Arc<RenderImage>> {
        std::mem::take(&mut self.retired)
    }

    pub fn with_backdrop(image: Arc<RgbaImage>) -> Self {
        Self { backdrop: Some(image), ..Self::default() }
    }

    /// 设置底图（宿主打开或替换图片时调用）。只有含正片叠底的底层依赖它，下次 `update` 时才按新底图重绘。
    pub fn set_backdrop(&mut self, image: Option<Arc<RgbaImage>>) {
        self.backdrop = image;
    }

    /// 底层键里的底图标识：底层含正片叠底时为底图地址，换底图即重绘；不含时为 None，换底图不重绘。
    fn backdrop_key(&self, multiply: bool) -> Option<usize> {
        self.backdrop.as_ref().filter(|_| multiply).map(|image| Arc::as_ptr(image) as usize)
    }

    /// 按编辑器状态更新图层；未变化时不重绘。
    pub fn update(&mut self, editor: &Editor) {
        let crop = pixel_rect(editor.crop);
        let excluded = editor.editing_index();
        let draft = editor.draft.as_ref().filter(|d| drawable(d));
        // 正片叠底的草稿要压在已有标注上相乘，和聚光灯、擦除一样与底层合并重绘。
        let merged = draft.filter(|d| matches!(d.kind, Kind::Spotlight | Kind::Erase) || d.blend == Blend::Multiply);
        let multiply = merged.is_some_and(|d| d.blend == Blend::Multiply)
            || editor.shapes().iter().any(|s| s.blend == Blend::Multiply);
        let key = LayerKey {
            version: editor.version,
            excluded,
            crop,
            merged: merged.map(|_| editor.draft_version),
            backdrop: self.backdrop_key(multiply),
        };
        if self.base.as_ref().map(|(k, _)| k) != Some(&key) {
            let mut shapes: Vec<Annotation> = editor
                .shapes()
                .iter()
                .enumerate()
                // 录制中的实时滤镜不带像素（编码线程逐帧取样），预览跳过，由宿主画范围框。
                .filter(|(i, s)| Some(*i) != excluded && drawable(s))
                .map(|(_, s)| s.clone())
                .collect();
            if let Some(d) = merged {
                shapes.push(d.clone());
            }
            let layer = draw(&shapes, crop, self.backdrop.as_deref()).map(|image| to_layer(image, crop));
            if let Some((_, old)) = self.base.take() {
                self.retired.push(old.image);
            }
            self.base = layer.map(|layer| (key, layer));
        }
        let wanted = draft.filter(|_| merged.is_none());
        if wanted.is_none() {
            if let Some((_, old)) = self.draft.take() {
                self.retired.push(old.image);
            }
            return;
        }
        if self.draft.as_ref().is_some_and(|(v, _)| *v == editor.draft_version) {
            return;
        }
        let shape = wanted.expect("checked above");
        // 线宽与箭头翼会超出外接矩形；按线宽外扩后裁到可编辑范围。
        let b = edit::bounds(shape);
        let pad = shape.width * 4.0 + 12.0;
        let grown = Bounds {
            x: (b.x - pad).max(editor.crop.x),
            y: (b.y - pad).max(editor.crop.y),
            width: 0.0,
            height: 0.0,
        };
        let grown = Bounds {
            width: ((b.right() + pad).min(editor.crop.right()) - grown.x).max(0.0),
            height: ((b.bottom() + pad).min(editor.crop.bottom()) - grown.y).max(0.0),
            ..grown
        };
        let rect = pixel_rect(grown);
        let layer = draw(std::slice::from_ref(shape), rect, self.backdrop.as_deref()).map(|image| to_layer(image, rect));
        if let Some((_, old)) = self.draft.take() {
            self.retired.push(old.image);
        }
        self.draft = layer.map(|layer| (editor.draft_version, layer));
    }

    /// 宿主关闭时释放全部纹理。
    pub fn clear(&mut self) {
        if let Some((_, layer)) = self.base.take() {
            self.retired.push(layer.image);
        }
        if let Some((_, layer)) = self.draft.take() {
            self.retired.push(layer.image);
        }
    }
}
