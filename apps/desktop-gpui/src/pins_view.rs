//! 贴图窗口的绘制。
use super::*;

impl Render for Pin {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.focused {
            window.focus(&self.focus, cx);
            self.focused = true;
        }
        #[cfg(windows)]
        self.sync_live(window);
        let scale = window.scale_factor();
        let layout = PinLayout::load();
        let inset = image_inset(&self.appearance.shadow, f64::from(scale)) as f32 / scale;
        let top = self.image_top(scale);
        let (w, h) = layout.displayed(self.image.width(), self.image.height(), self.zoom);
        let (w, h) = (w as f32 / scale, h as f32 / scale);
        let border = layout.border as f32;
        // 不规则贴图（含透明像素）不加圆角：圆角按外接矩形裁剪，会切掉贴着外框的形状顶点。
        let radius = if self.transparent { 0.0 } else { (self.appearance.corner_radius as f32).min(w.min(h) / 2.0) };
        // 图片像素 → 图片内容区内的逻辑坐标（标注图层、选中框、输入框共用）。
        let (kx, ky) = (w / self.image.width() as f32, h / self.image.height() as f32);
        // GPUI 的 overflow_hidden 只按矩形裁剪子元素，圆角必须设在图片本身上才会生效。
        let mut content = div()
            .relative()
            .size_full()
            .child(img(self.shown_frame()).absolute().size_full().rounded(px(radius)).object_fit(ObjectFit::Fill));
        for layer in [self.layers.base(), self.layers.draft()].into_iter().flatten() {
            content = content.child(
                img(layer.image.clone())
                    .absolute()
                    .left(px(layer.x as f32 * kx))
                    .top(px(layer.y as f32 * ky))
                    .w(px(layer.width as f32 * kx))
                    .h(px(layer.height as f32 * ky))
                    .object_fit(ObjectFit::Fill),
            );
        }
        let map = |p: ImagePoint| point(px(p.x as f32 * kx), px(p.y as f32 * ky));
        content = content.children(annotate::selection_overlay(&self.editor, &map));
        // 选择文字：每个识别框一块透明区域（鼠标移上去显示文字光标），选区按字符边界画半透明底色。
        // 文字层是图像像素，与标注一样乘 kx / ky，缩放和 DPI 变化后仍贴合文字。
        if let Some(mode) = self.text_select.as_ref() {
            if let Some(layer) = mode.layer.as_ref() {
                let area = |r: snap_core::recognition::overlay::Rect| {
                    div().absolute().left(px(r.x * kx)).top(px(r.y * ky)).w(px(r.width * kx)).h(px(r.height * ky))
                };
                content = content.children(layer.lines().iter().map(|line| area(line.rect).cursor_text()));
                if let Some(selection) = mode.selection.filter(|selection| !selection.is_empty()) {
                    content = content.children(layer.highlights(selection).into_iter().map(|r| area(r).bg(rgba(TEXT_SELECTION))));
                }
            }
        }
        // 不画边框（用户反馈不需要），只保留圆角与阴影。
        let _ = border;
        let mut stage = div()
            .absolute()
            .left(px(inset))
            .top(px(top))
            .w(px(w))
            .h(px(h))
            .rounded(px(radius))
            .overflow_hidden()
            .opacity(self.opacity)
            .child(content);
        // GPUI 的阴影是铺满整块矩形的模糊底色，图片透明处会透出主题色；有透明像素时不画阴影。
        if !self.transparent {
            stage = stage.shadow(pin_shadow(&self.appearance));
        }
        // 轮廓阴影：阴影图比图片每边多 pad 个图片像素，按与图片相同的比例缩放，下移 1 像素与矩形阴影一致。
        let shadow = self.shape_shadow.as_ref().map(|shadow| {
            let (pad_x, pad_y) = (shadow.pad * kx, shadow.pad * ky);
            img(shadow.frame.clone())
                .absolute()
                .left(px(inset - pad_x))
                .top(px(top - pad_y + 1.0))
                .w(px(w + pad_x * 2.0))
                .h(px(h + pad_y * 2.0))
                .opacity(self.opacity)
                .object_fit(ObjectFit::Fill)
        });
        let mut root = div()
            .id("pin")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .on_key_down(cx.listener(Self::key))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::press))
            .on_mouse_move(cx.listener(Self::motion))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::release))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::right_click))
            .on_scroll(cx.listener(Self::wheel))
            // 按下/松开拖出修饰键时重绘，决定是否挂上元素拖拽。
            .on_modifiers_changed(cx.listener(|_, _: &ModifiersChangedEvent, _, cx| cx.notify()))
            .children(shadow)
            .child(stage);
        // macOS / Linux：按住 ⌥（Linux 为 Ctrl）拖出窗口时，把贴图（含标注）或原文字交给系统文件拖拽。
        let held = if cfg!(target_os = "macos") { window.modifiers().alt } else { window.modifiers().control };
        if !cfg!(windows) && held && !self.locked && !self.click_through && !self.busy {
            let (image, shapes, text) = (self.image.clone(), self.editor.shapes().to_vec(), self.drag_text.clone());
            root = root
                .on_drag(PinDrag, |_, _, _, cx| cx.new(|_| crate::drag_out::Ghost))
                .external_drag_payload(move |_: &PinDrag, _, _| {
                    crate::drag_out::files(match &text {
                        Some(text) => Ok(snap_core::drag::Payload::Text(text.clone())),
                        None => composed(&image, &shapes)
                            .and_then(|image| snap_core::drag::image_file(&image))
                            .map(|path| snap_core::drag::Payload::Files(vec![path])),
                    })
                });
        }
        if self.annotating && !self.locked {
            root = root.cursor_crosshair();
        }
        // 文字输入框：放在文字起点，宽度随内容增长，到图片右边缘（最终排版的换行宽度）为止。
        let current = self.editor.text.as_ref().map(|t| t.id);
        let input = self.text_input.as_ref().filter(|(id, _)| Some(*id) == current);
        if let (Some(text), Some((_, state))) = (self.editor.text.as_ref(), input) {
            let at = map(text.shape.start);
            let available = (self.image.width() as f64 - text.shape.start.x).min(2048.0) as f32 * kx;
            let font = (text.shape.font_size.unwrap_or(24.0) as f32 * ky).max(8.0);
            let width = annotate::text_input_width(&state.read(cx).value(), font, available);
            let (color, background) = annotate::text_input_colors(&text.shape);
            root = root.child(
                div()
                    .absolute()
                    .left(px(inset) + at.x)
                    .top(px(top) + at.y)
                    .w(px(width))
                    .border_1()
                    .border_dashed()
                    .border_color(rgb(0x2f80ff))
                    .bg(rgba(background))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(annotate::text_input_font(
                        Textarea::new(state)
                            .appearance(false)
                            .text_size(px(font))
                            .line_height(annotate::text_input_line_height(font))
                            .text_color(rgb(color)),
                        &text.shape,
                    )),
            );
        }
        let badge = |text: String, top: f32| {
            div()
                .absolute()
                .left(px(inset + 8.0))
                .top(px(top))
                // 较长的错误提示在图片宽度内换行，不伸出贴图。
                .max_w(px((w - 16.0).max(48.0)))
                .px_1()
                .rounded_sm()
                .bg(rgba(0x000000b0))
                .text_xs()
                .text_color(rgb(0xffffff))
                .child(text)
        };
        if let Some(text) = self.badge.clone() {
            root = root.child(badge(text, top + 8.0));
        } else if self.text_select.as_ref().is_some_and(|mode| mode.layer.is_none()) {
            root = root.child(badge(self.text("正在识别文字…"), top + 8.0));
        }
        if self.click_through {
            let hint = self.text("鼠标穿透中 · 用全局贴图快捷键或托盘恢复");
            root = root.child(badge(hint, (top + h - 24.0).max(top + 8.0)));
        }
        root
    }
}

impl Pin {
    /// 当前显示的画面：动图为正在播放的帧，否则为底图。
    pub(super) fn shown_frame(&self) -> Arc<RenderImage> {
        match self.animation.as_ref() {
            Some(animation) => animation.frames[animation.index].0.clone(),
            None => self.frame.clone(),
        }
    }
}
