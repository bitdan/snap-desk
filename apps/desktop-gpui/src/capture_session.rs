//! 截图会话的状态变更：吸附层级、选区与自由形状、尺寸换算、取色；不涉及窗口。
use super::*;

impl Session {
    /// 本会话的结构化日志：带会话 id 与截图时的显示器布局。
    #[track_caller]
    pub(super) fn report(&self, event: &str) -> snap_core::diagnostics::report::Report {
        crate::logging::event(event)
            .sid(self.sid.id())
            .field("layout", layout(&self.displays))
            .field("image", format!("{}x{}", self.image.width(), self.image.height()))
    }

    /// 选区所在屏的缩放：按左上角所在屏，找不到时为 1。
    pub(super) fn scale_at(&self, rect: Rect) -> f64 {
        let corner = (i64::from(rect.x), i64::from(rect.y));
        (0..self.displays.len())
            .find(|&i| selection::contains(self.region(i), corner))
            .map_or(1.0, |i| self.displays[i].scale)
    }

    /// 尺寸条单位的换算系数：px 为 1，dp 为选区所在屏的缩放。
    pub(super) fn unit_scale(&self, rect: Rect) -> f64 {
        match self.sizing.unit {
            Unit::Px => 1.0,
            Unit::Dp => self.scale_at(rect),
        }
    }

    /// 选区在尺寸条单位下的 X、Y、宽、高。
    pub(super) fn size_values(&self, rect: Rect) -> [i64; 4] {
        let k = self.unit_scale(rect);
        [rect.x, rect.y, rect.width, rect.height].map(|v| (f64::from(v) / k).round() as i64)
    }

    pub(super) fn ratio(&self) -> Option<selection::Ratio> {
        self.sizing.ratio.map(|r| (r.width, r.height))
    }

    /// 保存尺寸偏好；失败只影响下次截图，记录日志即可。
    pub(super) fn save_sizing(&self) {
        if let Some(path) = sizing::default_path()
            && let Err(error) = sizing::save(&path, &self.sizing)
        {
            crate::logging::event("gpui.capture_sizing_save_failed").message(&error).warn();
        }
    }

    /// 按尺寸条输入改选区。数值为当前单位，空或无效的项沿用原值（未改动的项直接用原物理像素，
    /// 避免 dp 来回换算差 1 像素）；比例锁定时由改动的那一边推出另一边。返回选区是否变化。
    pub(super) fn apply_size(&mut self, typed: [Option<i64>; 4]) -> bool {
        let Some(rect) = self.selection else {
            return false;
        };
        let k = self.unit_scale(rect);
        let current = self.size_values(rect);
        let original = [rect.x, rect.y, rect.width, rect.height].map(i64::from);
        let changed = |i: usize| typed[i].is_some_and(|v| v != current[i]);
        let value = |i: usize| match typed[i] {
            Some(v) if changed(i) => (v as f64 * k).round() as i64,
            _ => original[i],
        };
        let (x, y, mut w, mut h) = (value(0), value(1), value(2), value(3));
        let ratio = self.ratio();
        if let Some((rw, rh)) = ratio {
            let (rw, rh) = (i64::from(rw), i64::from(rh));
            if changed(3) && !changed(2) {
                w = (h * rw / rh).max(1);
            } else {
                h = (w * rh / rw).max(1);
            }
        }
        let Some(next) = selection::placed(x, y, w, h, ratio.is_some(), self.area()) else {
            return false;
        };
        self.selection = Some(next);
        next != rect
    }

    /// 选区被替换（全屏、重新框选、最近选区、回放等）时关闭尺寸条，避免输入框里留着旧数值。
    pub(super) fn drop_size_editor(&mut self) {
        self.size_editor = None;
    }
}

impl Session {
    /// 选区中心所在的最上层窗口（文件名变量）；没有时为 None。
    pub(super) fn source_for(&self, rect: Rect) -> Option<snap_core::export::Source> {
        let center = (i64::from(rect.x) + i64::from(rect.width) / 2, i64::from(rect.y) + i64::from(rect.height) / 2);
        self.sources.iter().find(|(r, _)| selection::contains(*r, center)).map(|(_, s)| s.clone())
    }

    /// 选区正好是某个顶层窗口时返回该窗口。
    pub(super) fn selected_window(&self) -> Option<crate::recording::WindowTarget> {
        let selection = self.selection?;
        self.window_targets
            .iter()
            .find(|w| snap_core::capture::same_bounds(w.rect, selection))
            .copied()
    }
}

impl Session {
    /// 按鼠标位置重算吸附层级。用户手动选过层级且鼠标仍在该区域内时保持（例如切到整个窗口后
    /// 在窗口内移动），否则回到最内层；按住 Alt 时直接选整个窗口。返回高亮是否变化。
    pub(super) fn hover_at(&mut self, p: selection::Point, alt: bool) -> bool {
        let mut levels = selection::snap_levels(&self.targets, p);
        if !self.targets.is_empty() {
            let screen = (0..self.displays.len()).map(|i| self.region(i)).find(|r| selection::contains(*r, p));
            if let Some(rect) = screen.filter(|r| levels.last().is_none_or(|last| last.rect != *r)) {
                levels.push(Snap { rect, kind: SnapKind::Screen, window: usize::MAX, name: None });
            }
        }
        let inner = levels.first().map(|l| l.rect);
        let kept = self
            .hover
            .filter(|_| self.level_manual.is_some() && self.level_manual == inner)
            .and_then(|rect| levels.iter().position(|l| l.rect == rect));
        let level = if alt { window_level(&levels).or(kept) } else { kept };
        self.level_manual = level.and(inner);
        self.set_levels(levels, level.unwrap_or(0))
    }

    /// Tab / 滚轮切换层级：正数向外（更大），负数向内；`wrap` 时到头后从另一端继续。
    pub(super) fn step_level(&mut self, delta: i32, wrap: bool) -> bool {
        let count = self.levels.len() as i32;
        if self.hover.is_none() || count < 2 {
            return false;
        }
        let next = self.level as i32 + delta;
        let next = if wrap { next.rem_euclid(count) } else { next.clamp(0, count - 1) };
        let levels = std::mem::take(&mut self.levels);
        self.level_manual = levels.first().map(|l| l.rect);
        self.set_levels(levels, next as usize)
    }

    /// 追加吸附候选，跳过与已有候选重合的，总数不超过 4096；返回是否有新增。
    pub(super) fn merge_targets(&mut self, found: Vec<Snap>) -> bool {
        let before = self.targets.len();
        for target in found {
            if self.targets.len() >= 4096 {
                break;
            }
            if !self.targets.iter().any(|existing| snap_core::capture::same_bounds(existing.rect, target.rect)) {
                self.targets.push(target);
            }
        }
        self.targets.len() > before
    }

    pub(super) fn set_levels(&mut self, levels: Vec<Snap>, level: usize) -> bool {
        let hover = levels.get(level).map(|l| l.rect);
        let changed = hover != self.hover || level != self.level || levels.len() != self.levels.len();
        self.levels = levels;
        self.level = level;
        self.hover = hover;
        changed
    }

    pub(super) fn area(&self) -> Rect {
        Rect { x: 0, y: 0, width: self.image.width(), height: self.image.height() }
    }

    /// 某屏在截图中的区域（物理像素）。
    pub(super) fn region(&self, index: usize) -> Rect {
        let d = &self.displays[index];
        Rect {
            x: (d.x - self.origin.0).max(0) as u32,
            y: (d.y - self.origin.1).max(0) as u32,
            width: d.width,
            height: d.height,
        }
    }

    pub(super) fn text(&self, message: &'static str) -> String {
        snap_core::i18n::for_language(&self.language, message).to_owned()
    }

    /// 编辑范围跟随选区，然后刷新预览图层。每次修改选区或编辑器后调用。
    pub(super) fn sync(&mut self) {
        let crop = self.selection.unwrap_or(self.area());
        self.editor.crop = ImageBounds {
            x: f64::from(crop.x),
            y: f64::from(crop.y),
            width: f64::from(crop.width),
            height: f64::from(crop.height),
        };
        self.layers.update(&self.editor);
    }

    /// 取色放大镜只在框出选区之前（含拖出新选区的过程中）显示，选区确定后隐藏；
    /// 标注、导出时也不显示。取色快捷键同样只在此时有效。
    pub(super) fn picking(&self) -> bool {
        let choosing = self.selection.is_none() || matches!(self.drag, Some(Drag::Create { .. }));
        choosing && !self.busy && !self.annotating && self.editor.shapes().is_empty() && !self.editor.interacting()
    }

    /// 复制光标处色值；保留截图会话，可继续取色或框选。
    pub(super) fn copy_color(&mut self, cx: &mut App) {
        let Some((_, x, y)) = self.picker.at else {
            return;
        };
        if let Some(text) = magnifier::color_text(&self.image, x, y, self.picker.format) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.picker.copied = true;
            log::info!("event=gpui.capture_color_copied");
        }
    }

    /// 已有标注、正在编辑或是不规则选区时锁定选区。
    pub(super) fn selection_locked(&self) -> bool {
        !self.editor.shapes().is_empty() || self.editor.interacting() || self.active_shape().is_some()
    }

    /// 当前选区的不规则形状；选区被别的操作（全屏、最近选区、重新框选）替换后旧形状失效。
    pub(super) fn active_shape(&self) -> Option<&Shape> {
        self.shape.as_ref().filter(|(rect, _)| Some(*rect) == self.selection).map(|(_, shape)| shape)
    }

    /// 以形状的外接矩形作为选区；太小（任一边不足 4 像素）时清空。返回是否得到选区。
    pub(super) fn set_shape(&mut self, shape: Shape) -> bool {
        match shape.bounds(self.area()) {
            Some(rect) if rect.width >= 4 && rect.height >= 4 => {
                self.selection = Some(rect);
                self.shape = Some((rect, shape));
            }
            _ => {
                self.selection = None;
                self.shape = None;
            }
        }
        self.trace.clear();
        self.trace_cursor = None;
        self.hover = None;
        self.drop_size_editor();
        self.sync();
        self.selection.is_some()
    }

    /// 闭合自由轨迹或折线。
    pub(super) fn close_trace(&mut self) -> bool {
        let points = std::mem::take(&mut self.trace);
        self.trace_cursor = None;
        points.len() >= 3 && self.set_shape(Shape::Polygon(points))
    }

    /// 还没有选区、不在录屏框选、没有标注时才能切换框选方式。
    pub(super) fn can_switch_shape(&self) -> bool {
        !self.recording && !self.busy && self.selection.is_none() && self.drag.is_none() && self.trace.is_empty()
            && self.editor.shapes().is_empty()
    }

    pub(super) fn set_shape_mode(&mut self, mode: ShapeMode) {
        self.shape_mode = mode;
        self.trace.clear();
        self.trace_cursor = None;
        self.hover = None;
    }

    /// 鼠标下的窗口 / 控件是否高亮：矩形与多窗口截图在选择时，多窗口截图已选了一部分时也继续。
    pub(super) fn hovering(&self) -> bool {
        if self.recording {
            return self.selection.is_none();
        }
        match self.shape_mode {
            ShapeMode::Rect => self.selection.is_none(),
            ShapeMode::Windows => {
                self.selection.is_none() || (self.active_shape().is_some() && self.editor.shapes().is_empty())
            }
            ShapeMode::Free | ShapeMode::Polyline => false,
        }
    }

    /// 多窗口截图：加入矩形；与已选的某个重合时改为移除。
    pub(super) fn toggle_rect(&mut self, rect: Rect) {
        let mut rects = match self.active_shape() {
            Some(Shape::Rects(rects)) => rects.clone(),
            _ => Vec::new(),
        };
        match rects.iter().position(|r| snap_core::capture::same_bounds(*r, rect)) {
            Some(index) => {
                rects.remove(index);
            }
            None => rects.push(rect),
        }
        if rects.is_empty() {
            self.selection = None;
            self.shape = None;
            self.sync();
        } else {
            self.set_shape(Shape::Rects(rects));
        }
    }
}
