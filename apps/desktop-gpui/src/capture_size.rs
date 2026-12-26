//! 选区尺寸：尺寸标签、尺寸芯片与尺寸面板（输入坐标与宽高、锁定比例、尺寸预设）的布局与绘制。
use super::*;

/// 选区尺寸标签的文字：当前单位下的宽高与左上角坐标，锁定比例时附上比例。
pub(super) fn size_label(s: &Session, rect: Rect) -> String {
    let [x, y, width, height] = s.size_values(rect);
    let unit = match s.sizing.unit {
        Unit::Px => "px",
        Unit::Dp => "dp",
    };
    let mut label = format!("{width} × {height} {unit} · ({x}, {y})");
    if let Some((w, h)) = s.ratio() {
        label.push_str(&format!(" · {w}:{h}"));
    }
    label
}

/// 尺寸条上的文字小按钮（比例、预设、单位）。
pub(super) fn size_chip(id: impl Into<ElementId>, label: String, on: bool) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(24.0))
        .px(px(7.0))
        .flex()
        .flex_none()
        .items_center()
        .rounded(px(6.0))
        .text_xs()
        .cursor_pointer()
        .text_color(rgb(if on { annotate::active_fg() } else { annotate::text() }))
        .bg(rgb(if on { annotate::active_bg() } else { annotate::surface() }))
        .hover(|b| b.bg(rgb(annotate::hover())))
        .child(label)
}

/// 位置与尺寸条的大小：高度固定三行；预设一行不换行，预设多时按估算宽度加宽（行首标签与“+”另计）。
pub(super) fn size_panel_size(presets: usize) -> Size<Pixels> {
    let presets_row = 14.0 + 52.0 + (presets + 1) as f32 * SIZE_PRESET_WIDTH;
    size(px(SIZE_PANEL_WIDTH.max(presets_row)), px(SIZE_PANEL_HEIGHT))
}

/// 位置与尺寸条的左上角：与选区左边对齐、不超出屏幕；依次尝试选区上方、选区下方、工具栏下方、工具栏上方，
/// 优先避开选区和工具栏；需要放进选区时，仍尽量避开拖动后的工具栏。
pub(super) fn size_panel_origin(
    selection: Bounds<Pixels>,
    viewport: Size<Pixels>,
    panel: Size<Pixels>,
    toolbar: Option<Bounds<Pixels>>,
) -> Point<Pixels> {
    let gap = px(6.0);
    let left = selection.origin.x.min(viewport.width - panel.width - px(4.0)).max(px(4.0));
    let mut tops = vec![selection.origin.y - gap - panel.height, selection.origin.y + selection.size.height + gap];
    if let Some(toolbar) = toolbar {
        tops.push(toolbar.origin.y + toolbar.size.height + gap);
        tops.push(toolbar.origin.y - gap - panel.height);
    }
    let fits = |top: Pixels| {
        let bounds = Bounds::new(point(left, top), panel);
        top >= px(4.0)
            && top + panel.height <= viewport.height - px(4.0)
            && toolbar.is_none_or(|toolbar| !bounds.intersects(&toolbar))
    };
    let inside = (selection.origin.y + gap)
        .min(viewport.height - panel.height - px(4.0))
        .max(px(4.0));
    let top = tops
        .iter()
        .copied()
        .find(|&top| fits(top) && !Bounds::new(point(left, top), panel).intersects(&selection))
        .or_else(|| std::iter::once(inside).chain(tops.iter().copied()).find(|&top| fits(top)))
        .unwrap_or(inside);
    point(left, top)
}

#[cfg(test)]
mod tests {
    use super::size_panel_origin;
    use gpui_kit::{Bounds, point, px, size};

    #[test]
    fn size_panel_avoids_a_toolbar_dragged_to_the_top_of_a_fullscreen_selection() {
        let viewport = size(px(1024.0), px(768.0));
        let selection = Bounds::new(point(px(0.0), px(0.0)), viewport);
        let toolbar = Bounds::new(point(px(8.0), px(8.0)), size(px(900.0), px(86.0)));
        let panel = size(px(550.0), px(96.0));
        assert_eq!(size_panel_origin(selection, viewport, panel, Some(toolbar)), point(px(4.0), px(100.0)));
    }
}

/// 位置与尺寸条：第一行输入 X、Y、宽、高与单位，第二行锁定比例，第三行套用 / 保存尺寸预设。
pub(super) fn size_panel(s: &Session, editor: &SizeEditor, panel: Size<Pixels>, view: &Entity<Overlay>, window: &Window) -> Stateful<Div> {
    let field = |label: String, state: &Entity<InputState>| {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.0))
            .child(div().text_color(rgb(annotate::muted())).child(label))
            .child(
                div()
                    .w(px(62.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(rgb(annotate::border()))
                    .bg(rgb(annotate::surface()))
                    .text_size(px(13.0))
                    .child(Input::new(state).appearance(false).small()),
            )
    };
    let unit = match s.sizing.unit {
        Unit::Px => "px",
        Unit::Dp => "dp",
    };
    let inputs = div()
        .h(px(28.0))
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(field("X".into(), &editor.fields[0]))
        .child(field("Y".into(), &editor.fields[1]))
        .child(annotate::divider())
        .child(field(s.text("宽"), &editor.fields[2]))
        .child(field(s.text("高"), &editor.fields[3]))
        .child(
            size_chip("capture-size-unit", unit.into(), false)
                .tooltip({
                    let tip = s.text("切换单位：px 为导出图片的像素，dp 按显示器缩放换算");
                    move |_, cx| cx.new(|_| annotate::Tooltip(tip.clone().into())).into()
                })
                .on_click(window.listener_for(view, |this: &mut Overlay, _: &ClickEvent, window, cx| this.toggle_unit(window, cx))),
        )
        .child(div().flex_1())
        .child(
            annotate::icon_button("capture-size-apply", annotate::icons::CHECK, s.text("应用 Enter"), false, false)
                .on_click(window.listener_for(view, |this: &mut Overlay, _: &ClickEvent, window, cx| {
                    this.apply_size_editor(true, window, cx)
                })),
        )
        .child(
            annotate::icon_button("capture-size-close", annotate::icons::CLOSE, s.text("关闭 Esc"), false, false)
                .on_click(window.listener_for(view, |this: &mut Overlay, _: &ClickEvent, window, cx| {
                    this.close_size_editor(window, cx)
                })),
        );
    let mut ratios = div()
        .h(px(24.0))
        .flex()
        .items_center()
        .gap(px(2.0))
        .child(div().mr(px(4.0)).text_color(rgb(annotate::muted())).child(s.text("比例")))
        .child(
            size_chip("capture-ratio-free", s.text("自由"), s.sizing.ratio.is_none())
                .on_click(window.listener_for(view, |this: &mut Overlay, _: &ClickEvent, window, cx| this.set_ratio(None, window, cx))),
        );
    for (index, ratio) in sizing::RATIOS.into_iter().enumerate() {
        ratios = ratios.child(
            size_chip(("capture-ratio", index), format!("{}:{}", ratio.width, ratio.height), s.sizing.ratio == Some(ratio))
                .on_click(window.listener_for(view, move |this: &mut Overlay, _: &ClickEvent, window, cx| {
                    this.set_ratio(Some(ratio), window, cx)
                })),
        );
    }
    let current = s.selection.map(|rect| Dimensions::new(rect.width, rect.height));
    let mut presets = div()
        .h(px(24.0))
        .flex()
        .items_center()
        .gap(px(2.0))
        .child(div().mr(px(4.0)).text_color(rgb(annotate::muted())).child(s.text("预设")));
    let tip = s.text("单击套用，右键删除");
    for (index, preset) in s.sizing.presets.iter().copied().enumerate() {
        let tip = tip.clone();
        presets = presets.child(
            size_chip(("capture-preset", index), format!("{}×{}", preset.width, preset.height), current == Some(preset))
                .tooltip(move |_, cx| cx.new(|_| annotate::Tooltip(tip.clone().into())).into())
                .on_click(window.listener_for(view, move |this: &mut Overlay, _: &ClickEvent, window, cx| {
                    this.apply_preset(preset, window, cx)
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    window.listener_for(view, move |this: &mut Overlay, _: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.remove_preset(preset, cx)
                    }),
                ),
        );
    }
    let can_save = current.is_some_and(|size| !s.sizing.presets.contains(&size)) && s.sizing.presets.len() < sizing::MAX_PRESETS;
    if can_save {
        presets = presets.child(
            size_chip("capture-preset-add", "+".into(), false)
                .tooltip({
                    let tip = s.text("把当前尺寸存为预设");
                    move |_, cx| cx.new(|_| annotate::Tooltip(tip.clone().into())).into()
                })
                .on_click(window.listener_for(view, |this: &mut Overlay, _: &ClickEvent, _, cx| this.save_preset(cx))),
        );
    }
    div()
        .id("capture-size-panel")
        .absolute()
        .w(panel.width)
        .h(panel.height)
        .p(px(6.0))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(rgb(annotate::border()))
        .bg(rgb(annotate::surface()))
        .shadow_lg()
        .text_size(px(13.0))
        .text_color(rgb(annotate::text()))
        .whitespace_nowrap()
        .cursor_default()
        // 尺寸条上的按下不能冒泡到浮层，否则会被当作新建选区或“点击框外应用”。
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .child(inputs)
        .child(ratios)
        .child(presets)
}

impl Overlay {
    /// 打开位置与尺寸条：四个只收数字的输入框，焦点放在宽度上并全选，直接输入即可替换。
    pub(super) fn open_size_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let values = {
            let s = self.session.read(cx);
            match s.selection {
                Some(rect) if !s.busy && !s.selection_locked() && s.editor.text.is_none() => s.size_values(rect),
                _ => return,
            }
        };
        let fields = values.map(|value| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(value.to_string())
                    .validate(|text, _| text.len() <= 6 && text.chars().all(|c| c.is_ascii_digit()))
            })
        });
        fields[2].update(cx, |state, cx| {
            state.focus(window, cx);
            state.select_all(window, cx);
        });
        let owner = self.index;
        self.session.update(cx, |s, cx| {
            s.size_editor = Some(SizeEditor { owner, fields });
            cx.notify();
        });
    }

    /// 应用输入框里的数值；`close` 时随后关闭尺寸条，否则把输入框同步为应用后的数值。
    pub(super) fn apply_size_editor(&mut self, close: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(fields) = self.session.read(cx).size_editor.as_ref().map(|e| e.fields.clone()) else {
            return;
        };
        let typed = fields.map(|field| field.read(cx).value().trim().parse::<i64>().ok());
        self.session.update(cx, |s, cx| {
            if s.apply_size(typed) {
                s.sync();
            }
            if close {
                s.size_editor = None;
            }
            cx.notify();
        });
        if close {
            window.focus(&self.focus, cx);
        } else {
            self.sync_size_fields(window, cx);
        }
    }

    pub(super) fn close_size_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let closed = self.session.update(cx, |s, cx| {
            cx.notify();
            s.size_editor.take().is_some()
        });
        if closed {
            window.focus(&self.focus, cx);
        }
    }

    /// 比例、预设或单位改动后，把输入框改成当前选区的数值。
    pub(super) fn sync_size_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let synced = {
            let s = self.session.read(cx);
            match (s.size_editor.as_ref(), s.selection) {
                (Some(editor), Some(rect)) => Some((editor.fields.clone(), s.size_values(rect))),
                _ => None,
            }
        };
        let Some((fields, values)) = synced else {
            return;
        };
        for (field, value) in fields.iter().zip(values) {
            field.update(cx, |state, cx| state.set_value(value.to_string(), window, cx));
        }
    }

    /// Tab / Shift+Tab 在 X、Y、宽、高之间循环，进入的输入框全选。
    pub(super) fn focus_size_field(&mut self, delta: i32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(fields) = self.session.read(cx).size_editor.as_ref().map(|e| e.fields.clone()) else {
            return;
        };
        let current = fields.iter().position(|field| field.read(cx).focus_handle(cx).is_focused(window));
        let next = current.map_or(0, |i| (i as i32 + delta).rem_euclid(fields.len() as i32) as usize);
        fields[next].update(cx, |state, cx| {
            state.focus(window, cx);
            state.select_all(window, cx);
        });
    }

    /// 锁定或解除比例。锁定时立即把选区改成该比例（保持左上角与宽度），之后拖动也保持它。
    pub(super) fn set_ratio(&mut self, ratio: Option<Dimensions>, window: &mut Window, cx: &mut Context<Self>) {
        self.session.update(cx, |s, cx| {
            s.sizing.set_ratio(ratio);
            s.save_sizing();
            if let (Some(ratio), Some(rect)) = (s.ratio(), s.selection.filter(|_| !s.selection_locked())) {
                s.selection = Some(selection::with_ratio(rect, ratio, s.area()));
                s.sync();
            }
            cx.notify();
        });
        self.sync_size_fields(window, cx);
    }

    /// 套用尺寸预设：保持左上角，放不下时向内推、仍放不下时等比缩小。锁定了比例时改锁为预设的比例。
    pub(super) fn apply_preset(&mut self, size: Dimensions, window: &mut Window, cx: &mut Context<Self>) {
        self.session.update(cx, |s, cx| {
            let Some(rect) = s.selection.filter(|_| !s.selection_locked() && !s.busy) else {
                return;
            };
            if s.sizing.ratio.is_some() {
                s.sizing.set_ratio(Some(size));
                s.save_sizing();
            }
            let (width, height) = (i64::from(size.width), i64::from(size.height));
            if let Some(next) = selection::placed(i64::from(rect.x), i64::from(rect.y), width, height, true, s.area()) {
                s.selection = Some(next);
                s.sync();
            }
            cx.notify();
        });
        self.sync_size_fields(window, cx);
    }

    /// 把当前选区尺寸存为预设（物理像素）。
    pub(super) fn save_preset(&mut self, cx: &mut Context<Self>) {
        self.session.update(cx, |s, cx| {
            let Some(rect) = s.selection else {
                return;
            };
            if s.sizing.add_preset(Dimensions::new(rect.width, rect.height)) {
                s.save_sizing();
                cx.notify();
            }
        });
    }

    pub(super) fn remove_preset(&mut self, size: Dimensions, cx: &mut Context<Self>) {
        self.session.update(cx, |s, cx| {
            if s.sizing.remove_preset(size) {
                s.save_sizing();
                cx.notify();
            }
        });
    }

    /// 在 px（导出图片像素）与 dp（按显示器缩放换算）之间切换尺寸条的单位。
    pub(super) fn toggle_unit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.session.update(cx, |s, cx| {
            s.sizing.unit = match s.sizing.unit {
                Unit::Px => Unit::Dp,
                Unit::Dp => Unit::Px,
            };
            s.save_sizing();
            cx.notify();
        });
        self.sync_size_fields(window, cx);
    }
}
