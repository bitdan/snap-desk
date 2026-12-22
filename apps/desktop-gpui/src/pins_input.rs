//! 贴图窗口的鼠标、滚轮与键盘处理。
use super::*;

/// macOS / Linux 贴图拖出的元素拖拽值。
pub(super) struct PinDrag;

impl Pin {
    /// 窗口内逻辑坐标 → 贴图图像像素。
    pub(super) fn to_point(&self, position: Point<Pixels>, scale: f32) -> ImagePoint {
        let layout = PinLayout::load();
        let inset = image_inset(&self.appearance.shadow, f64::from(scale)) as f32 / scale;
        let (w, h) = layout.displayed(self.image.width(), self.image.height(), self.zoom);
        let (w, h) = (w as f32 / scale, h as f32 / scale);
        let top = self.image_top(scale);
        ImagePoint {
            x: f64::from((f32::from(position.x) - inset) * self.image.width() as f32 / w),
            y: f64::from((f32::from(position.y) - top) * self.image.height() as f32 / h),
        }
    }

    pub(super) fn press(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // 菜单失焦时已自行关闭；只有它还开着时，这次按下才只用来关菜单。
        if let Some(menu) = self.menu.take() {
            if menu.update(cx, |_, window, _| window.remove_window()).is_ok() {
                cx.notify();
                return;
            }
        }
        if self.editor.text.is_some() {
            self.commit_text(window, cx);
            return;
        }
        // Windows/Linux 按住 Ctrl，macOS 按住 ⌥ 拖动即拖出内容。
        // 标注模式下 Ctrl/⌘ 按在已有标注上是拖动复制标注，不拖出贴图内容。
        let scale = window.scale_factor();
        let p = self.to_point(event.position, scale);
        let (w, _) = PinLayout::load().displayed(self.image.width(), self.image.height(), self.zoom);
        let tolerance = 6.0 * f64::from(scale) * f64::from(self.image.width()) / f64::from(w.max(1));
        let copy_modifier = if cfg!(target_os = "macos") { event.modifiers.platform } else { event.modifiers.control };
        let copying = copy_modifier && self.annotating && !self.locked && self.editor.hit(p, tolerance).is_some();
        let drag_modifier = if cfg!(target_os = "macos") { event.modifiers.alt } else { event.modifiers.control };
        if drag_modifier && !copying && !self.locked && !self.click_through {
            // macOS / Linux 由根元素的元素拖拽接管（render 里按修饰键挂上），这里不拖动窗口。
            if cfg!(windows) {
                self.drag_out(cx);
            }
            return;
        }
        // 容差按屏幕 6 逻辑像素换算到图像像素（见上方）。
        let crop = image_bounds(&self.image);
        let inside = crop.contains(p);
        if self.press_text(p, tolerance, event.click_count, event.modifiers.shift, cx) {
            return;
        }
        // 吸管：单击贴图取该处颜色，不绘制。
        if self.annotating && !self.locked && inside && self.editor.picking {
            let (x, y) = (p.x.floor().max(0.0) as u32, p.y.floor().max(0.0) as u32);
            let job = self.image.get_pixel_checked(x, y).and_then(|pixel| self.editor.pick([pixel[0], pixel[1], pixel[2]]));
            self.run(job, cx);
            self.after_edit(window, cx);
            return;
        }
        if self.annotating && !self.locked {
            let handle = self.editor.handle_at(p, tolerance);
            if inside || handle.is_some() {
                if event.click_count >= 2 {
                    if let Some(i) = self.editor.hit(p, tolerance).filter(|&i| {
                        self.editor.shapes()[i].kind == snap_core::annotations::Kind::Text
                    }) {
                        self.editor.edit_text(i);
                        self.after_edit(window, cx);
                        return;
                    }
                    // 双击弯曲的直线或箭头恢复为直线。
                    if self.editor.straighten_at(p, tolerance) {
                        self.after_edit(window, cx);
                        return;
                    }
                }
                // Shift 按在直线或箭头上：拖动线身弯曲（手柄优先）。
                if handle.is_none() && event.modifiers.shift && self.editor.begin_bend(p, tolerance) {
                    self.after_edit(window, cx);
                    return;
                }
                let mods = annotate::Mods { draw: event.modifiers.alt, copy: copying, shift: event.modifiers.shift };
                let job = self.editor.begin(p, tolerance, handle, mods);
                self.run(job, cx);
                self.after_edit(window, cx);
                return;
            }
        }
        // 双击图片关闭贴图。锁定、标注和选择文字时双击另有用途或需要防误触，不关闭；
        // 只认图片区域，连点工具栏按钮不会关掉贴图。
        // 自动进入的选择文字模式不算用户主动操作，双击文字以外仍关闭（按在文字上已由 press_text 处理）。
        let selecting = self.text_select.as_ref().is_some_and(|mode| !mode.auto);
        if event.click_count >= 2 && inside && !self.locked && !self.annotating && !selecting {
            window.remove_window();
            return;
        }
        if !self.locked {
            self.move_from = Some(event.position);
        }
    }

    pub(super) fn motion(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(from) = self.move_from {
            if event.pressed_button != Some(MouseButton::Left) {
                self.move_from = None;
            } else if (event.position.x - from.x).abs() > px(3.0) || (event.position.y - from.y).abs() > px(3.0) {
                self.move_from = None;
                crate::native::start_move(window);
                return;
            }
        }
        if self.text_select.as_ref().is_some_and(|mode| mode.dragging) {
            let p = self.to_point(event.position, window.scale_factor());
            self.drag_text_selection(p, event.pressed_button == Some(MouseButton::Left), cx);
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) || self.editor.draft.is_none() || self.editor.text.is_some() {
            return;
        }
        let p = self.to_point(event.position, window.scale_factor());
        self.editor.drag(p, event.modifiers.shift);
        self.layers.update(&self.editor);
        for image in self.layers.take_retired() {
            cx.drop_image(image, Some(window));
        }
        cx.notify();
    }

    pub(super) fn release(&mut self, _: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.move_from = None;
        if let Some(mode) = self.text_select.as_mut() {
            mode.dragging = false;
        }
        if self.editor.draft.is_none() {
            return;
        }
        let job = self.editor.finish(false);
        self.run(job, cx);
        self.after_edit(window, cx);
    }

    pub(super) fn right_click(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // 右键先放弃未完成的笔画或输入；完成后再次右键才显示菜单。
        if self.editor.text.is_some() {
            self.editor.cancel_text();
            self.after_edit(window, cx);
            return;
        }
        if self.editor.interacting() {
            self.editor.abort();
            self.after_edit(window, cx);
            return;
        }
        self.open_menu(event.position, window, cx);
    }

    pub(super) fn wheel(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let dy = f32::from(event.delta.pixel_delta(px(20.0)).y);
        if dy != 0.0 {
            self.zoom_by(if dy > 0.0 { 1 } else { -1 }, window, cx);
        }
    }

    pub(super) fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let command = keystroke.modifiers.control || keystroke.modifiers.platform;
        let key = keystroke.key.as_str();
        if self.editor.text.is_some() {
            // 输入中只处理取消与完成，其余按键交给输入框。
            match key {
                "escape" => {
                    self.editor.cancel_text();
                    self.after_edit(window, cx);
                    cx.stop_propagation();
                }
                "enter" if command => {
                    self.commit_text(window, cx);
                    cx.stop_propagation();
                }
                _ => {}
            }
            return;
        }
        let editable = !self.locked && !self.busy;
        match key {
            "escape" if self.menu.is_some() => self.close_menu(window, cx),
            "escape" if self.editor.picking => {
                self.editor.picking = false;
                cx.notify();
            }
            "escape" if self.editor.interacting() => {
                self.editor.abort();
                self.after_edit(window, cx);
            }
            // 选择文字模式中先退出模式，再按一次才关闭贴图。
            // 自动进入时 Esc 先清掉选区，没有选区就直接关闭贴图；主动进入的先退出模式。
            "escape" if self.text_select.as_ref().is_some_and(|mode| mode.auto && mode.selection.is_some()) => {
                if let Some(mode) = self.text_select.as_mut() {
                    mode.selection = None;
                    mode.dragging = false;
                }
                cx.notify();
            }
            "escape" if self.text_select.as_ref().is_some_and(|mode| !mode.auto) => self.leave_text_select(cx),
            "escape" => window.remove_window(),
            "t" if !command && !keystroke.modifiers.alt => self.toggle_text_select(window, cx),
            "a" if command && self.text_select.is_some() => self.select_all_text(cx),
            "h" if !command && !keystroke.modifiers.alt && self.selected_text().is_some() => self.highlight_text(window, cx),
            "space" if !command => self.toggle_toolbar(window, cx),
            "z" if command && editable => {
                if keystroke.modifiers.shift {
                    self.editor.redo();
                } else {
                    self.editor.undo();
                }
                self.after_edit(window, cx);
            }
            "y" if command && editable => {
                self.editor.redo();
                self.after_edit(window, cx);
            }
            "delete" | "backspace" if editable => {
                let job = self.editor.remove();
                self.run(job, cx);
                self.after_edit(window, cx);
            }
            "enter" if self.editor.tool == Tool::Polyline && self.editor.draft.is_some() => {
                let job = self.editor.finish(true);
                self.run(job, cx);
                self.after_edit(window, cx);
            }
            "left" | "right" | "up" | "down" if editable && self.editor.selected.is_some() => {
                let step = if keystroke.modifiers.shift { 10.0 } else { 1.0 };
                let (dx, dy) = match key {
                    "left" => (-step, 0.0),
                    "right" => (step, 0.0),
                    "up" => (0.0, -step),
                    _ => (0.0, step),
                };
                let job = self.editor.nudge(dx, dy).1;
                self.run(job, cx);
                self.after_edit(window, cx);
            }
            // 有选中文字时复制文字，否则复制图片。
            "c" if command && self.selected_text().is_some() => self.copy_text(cx),
            "c" if command => self.copy(window, cx),
            "s" if command => self.save(window, cx),
            "w" if command => window.remove_window(),
            "p" if command && keystroke.modifiers.alt => {
                self.set_click_through(!self.click_through, window, cx)
            }
            "+" | "=" => self.zoom_by(1, window, cx),
            "-" => self.zoom_by(-1, window, cx),
            _ => {}
        }
    }
}
