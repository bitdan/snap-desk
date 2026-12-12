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
/// 取第一个放得下且不压住选区和工具栏的位置；都不行时放进选区内左上角。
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
    let free = |top: Pixels| {
        let bounds = Bounds::new(point(left, top), panel);
        top >= px(4.0)
            && top + panel.height <= viewport.height - px(4.0)
            && !bounds.intersects(&selection)
            && toolbar.is_none_or(|toolbar| !bounds.intersects(&toolbar))
    };
    let top = tops.into_iter().find(|&top| free(top)).unwrap_or((selection.origin.y + gap).max(px(4.0)));
    point(left, top)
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
