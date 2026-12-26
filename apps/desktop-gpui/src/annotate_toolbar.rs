//! 标注工具栏：工具行、选项行（颜色、粗细、线型、填充等）、调色板与提示、错误行，
//! 以及选中标注的控制点叠加层。界面色随主题变化（见 `theme.rs`）。
use super::*;

pub(super) const OPACITIES: [f64; 4] = [1.0, 0.7, 0.35, 0.15];

/// 界面色随主题变化（见 `theme.rs`）。
pub fn surface() -> u32 {
    crate::theme::c().surface
}
pub fn border() -> u32 {
    crate::theme::c().border
}
pub fn text() -> u32 {
    crate::theme::c().text
}
pub fn muted() -> u32 {
    crate::theme::c().muted
}
pub fn hover() -> u32 {
    crate::theme::c().hover
}
pub fn active_bg() -> u32 {
    crate::theme::c().active_bg
}
pub fn active_fg() -> u32 {
    crate::theme::c().active_fg
}
/// 工具行与样式条高度（逻辑像素）。
pub const ROW_HEIGHT: f32 = 40.0;
pub const OPTIONS_HEIGHT: f32 = 36.0;

pub fn icon(data: &'static [u8], color: u32) -> Icon {
    Icon::default().data(data).size_4().text_color(rgb(color))
}

/// 图标按钮；`pressed` 为选中态，`disabled` 时不响应点击。
pub fn icon_button(
    id: impl Into<ElementId>,
    data: &'static [u8],
    tooltip: String,
    pressed: bool,
    disabled: bool,
) -> Stateful<Div> {
    let color = if pressed { active_fg() } else { text() };
    let mut button = div()
        .id(id)
        .size(px(30.0))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .child(icon(data, color))
        .tooltip(move |_, cx| cx.new(|_| Tooltip(tooltip.clone().into())).into());
    if pressed {
        button = button.bg(rgb(active_bg()));
    }
    if disabled {
        button = button.opacity(0.4);
    } else {
        button = button.cursor_pointer().hover(|s| s.bg(rgb(hover())));
    }
    button
}

/// 极简悬停提示视图。
pub struct Tooltip(pub SharedString);
impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // 提示框：浅色主题深底浅字，深色主题反过来。
        let (bg, fg) = if crate::theme::dark() { (0xf6f8faf2, 0x1f2328) } else { (0x1f2328f2, 0xf6f8fa) };
        div()
            .px(px(8.0))
            .py(px(5.0))
            .rounded(px(6.0))
            .bg(rgba(bg))
            .shadow_md()
            .text_size(px(12.0))
            .line_height(relative(1.45))
            .text_color(rgb(fg))
            .child(self.0.clone())
    }
}

pub fn divider() -> Div {
    div().flex_none().w(px(1.0)).h(px(18.0)).mx(px(5.0)).bg(rgb(border()))
}

pub(super) fn text_button(id: impl Into<ElementId>, label: String, pressed: bool) -> Stateful<Div> {
    let mut b = div()
        .id(id)
        .h(px(24.0))
        .px(px(6.0))
        .flex()
        .flex_none()
        .items_center()
        .rounded(px(5.0))
        .cursor_pointer()
        .text_xs()
        .text_color(rgb(if pressed { active_fg() } else { text() }))
        .hover(|s| s.bg(rgb(hover())))
        .child(label);
    if pressed {
        b = b.bg(rgb(active_bg()));
    }
    b
}

/// 样张按钮：用小块示意图表示线型、箭头、填充与圆角，名称放在悬停提示里，样式条不必逐项加文字标签。
pub(super) fn sample_button(id: impl Into<ElementId>, tooltip: String, pressed: bool, sample: impl IntoElement) -> Stateful<Div> {
    let mut button = div()
        .id(id)
        .size(px(24.0))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(5.0))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(hover())))
        .child(sample)
        .tooltip(move |_, cx| cx.new(|_| Tooltip(tooltip.clone().into())).into());
    if pressed {
        button = button.bg(rgb(active_bg()));
    }
    button
}

/// 折线“两端圆点”样张：两个圆点夹一段线。
pub(super) fn caps_dots_sample(color: u32) -> Div {
    let dot = || div().size(px(5.0)).rounded_full().bg(rgb(color));
    div().flex().items_center().child(dot()).child(div().w(px(6.0)).h(px(2.0)).bg(rgb(color))).child(dot())
}

/// 序号外观样张。
pub(super) fn badge_sample(badge: Badge, color: u32) -> Div {
    let base = div().size(px(13.0)).flex().items_center().justify_center();
    match badge {
        Badge::Circle => base.rounded_full().bg(rgb(color)),
        Badge::Square => base.rounded(px(3.0)).bg(rgb(color)),
        Badge::Ring => base.rounded_full().border_2().border_color(rgb(color)),
        Badge::Bare => base.text_xs().text_color(rgb(color)).child("1"),
    }
}

/// 线型样张：一条实线、三段短划、四个圆点、“划 点 划”或上下错开的短线（波浪），宽度相近，按钮排在一起时对齐。
pub(super) fn line_sample(style: LineStyle, color: u32) -> Div {
    if style == LineStyle::Wavy {
        return div().flex().items_center().gap(px(0.0)).children(
            [-2.0_f32, 2.0, -2.0, 2.0].into_iter().map(move |dy| div().w(px(3.5)).h(px(2.0)).mt(px(dy)).rounded(px(1.0)).bg(rgb(color))),
        );
    }
    let lengths: &[f32] = match style {
        LineStyle::Solid => &[14.0],
        LineStyle::Dashed => &[4.0, 4.0, 4.0],
        LineStyle::Dotted => &[2.0, 2.0, 2.0, 2.0],
        LineStyle::DashDot | LineStyle::Wavy => &[5.0, 2.0, 5.0],
    };
    div()
        .flex()
        .items_center()
        .gap(px(2.0))
        .children(lengths.iter().map(move |&length| div().w(px(length)).h(px(2.0)).rounded(px(1.0)).bg(rgb(color))))
}

/// 填充与圆角样张：12 像素小方框，填充用底色深浅表示，圆角用方框圆角表示。
pub(super) fn box_sample(fill: Fill, radius: f32, color: u32) -> Div {
    let square = div().size(px(12.0)).rounded(px(radius)).border_1().border_color(rgb(color));
    match fill {
        Fill::None => square,
        Fill::Translucent => square.bg(rgba((color << 8) | 0x55)),
        Fill::Solid => square.bg(rgb(color)),
    }
}

/// 工具栏所需的上下文：翻译函数与是否禁用。
pub struct ToolbarProps<'a> {
    pub editor: &'a Editor,
    /// `active` 为假时只高亮宿主的“移动/调整选区”按钮（截图的选区模式、贴图的移动模式）。
    pub active: bool,
    pub disabled: bool,
    /// 贴图单行工具栏省去删除/清空按钮（仍可用 Delete 与“图片处理”菜单）。
    pub compact: bool,
    /// 按用途分组显示；`collapsible` 时可切换为全部工具（截图），否则总是分组（贴图）。
    pub grouped: bool,
    pub collapsible: bool,
    /// 分组下拉向上弹出（工具栏在内容下方、下方空间不足时）。
    pub popover_up: bool,
    /// 宿主能在单击处取到画面颜色时显示吸管（录屏标注下面是实时画面，没有可取色的底图）。
    pub can_pick: bool,
    pub text: &'a dyn Fn(&'static str) -> String,
}

pub(super) type Dispatch<T> = fn(&mut T, Action, &mut Window, &mut Context<T>);

/// 宿主视图与当前窗口：用 `Window::listener_for` 构造点击回调，宿主在渲染时可同时借用自身状态。
pub struct Host<'a, T: 'static> {
    pub view: &'a Entity<T>,
    pub window: &'a Window,
    pub dispatch: Dispatch<T>,
}

pub(super) fn on<T: 'static>(element: Stateful<Div>, action: Action, enabled: bool, host: &Host<T>) -> Stateful<Div> {
    if !enabled {
        return element;
    }
    let dispatch = host.dispatch;
    element.on_click(host.window.listener_for(host.view, move |this, _: &ClickEvent, window, cx| {
        dispatch(this, action.clone(), window, cx);
    }))
}

/// 点击时才决定发出的操作（需要读写剪贴板的色板分享）；返回 None 时不发出。
pub(super) fn on_app<T: 'static>(
    element: Stateful<Div>,
    make: impl Fn(&mut App) -> Option<Action> + 'static,
    enabled: bool,
    host: &Host<T>,
) -> Stateful<Div> {
    if !enabled {
        return element;
    }
    let dispatch = host.dispatch;
    element.on_click(host.window.listener_for(host.view, move |this, _: &ClickEvent, window, cx| {
        if let Some(action) = make(cx) {
            dispatch(this, action, window, cx);
        }
    }))
}

/// 右键按下时发出操作（删除色块、保存笔尖）；同时截住事件，不弹出宿主的右键菜单。
pub(super) fn on_right<T: 'static>(element: Stateful<Div>, action: Action, enabled: bool, host: &Host<T>) -> Stateful<Div> {
    if !enabled {
        return element;
    }
    let dispatch = host.dispatch;
    element.on_mouse_down(
        MouseButton::Right,
        host.window.listener_for(host.view, move |this, _: &MouseDownEvent, window, cx| {
            cx.stop_propagation();
            dispatch(this, action.clone(), window, cx);
        }),
    )
}

/// 滚轮微调不透明度（色板与不透明度两组上都可以滚）：向上更不透明，每格 5%。
pub(super) fn on_opacity_wheel<T: 'static>(element: Div, enabled: bool, host: &Host<T>) -> Div {
    if !enabled {
        return element;
    }
    let dispatch = host.dispatch;
    element.on_scroll(host.window.listener_for(host.view, move |this, event: &ScrollEvent, window, cx| {
        let dy = f32::from(event.delta.pixel_delta(px(20.0)).y);
        if dy.abs() < 1.0 {
            return;
        }
        cx.stop_propagation();
        let step = if dy > 0.0 { 0.05 } else { -0.05 };
        dispatch(this, Action::Ui(UiAction::OpacityStep(step)), window, cx);
    }))
}

/// 拖动色块排序时携带的原位置。
#[derive(Clone, Copy)]
pub(super) struct SwatchDrag(usize);

/// 拖动中跟随鼠标的色块。
pub(super) struct SwatchGhost(u32);
impl Render for SwatchGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        crate::color_dot::color_dot(self.0, active_fg(), true)
    }
}

pub(super) fn hex_color(color: &str) -> u32 {
    u32::from_str_radix(color.trim_start_matches('#'), 16).unwrap_or(0)
}

/// 颜色组：标签、色板（单击取色，右键移出色板，拖动排序，滚轮调不透明度）、吸管与色板菜单。
pub(super) fn palette_group<T: 'static>(props: &ToolbarProps, host: &Host<T>, enabled: bool) -> Div {
    let e = props.editor;
    let colors = prefs().colors;
    let removable = colors.len() > 1;
    let tip = (props.text)("单击使用；拖动排序；右键移出色板；滚轮调不透明度");
    let mut group = div()
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(4.0))
        .child(div().flex_none().text_xs().text_color(rgb(muted())).child((props.text)("颜色")));
    // 圆点含选中圈宽 20，间隔 2：每色共占 22，与 [`options_width`] 的估算一致。
    let mut swatches = div().flex().flex_none().items_center().gap(px(2.0));
    for (index, color) in colors.iter().enumerate() {
        let current = e.style.color.eq_ignore_ascii_case(color);
        let value = hex_color(color);
        let tip = format!("{color} · {tip}");
        let mut swatch = crate::color_dot::color_dot(value, active_fg(), current)
            .id(("annotation-color", index))
            .cursor_pointer()
            .tooltip(move |_, cx| cx.new(|_| Tooltip(tip.clone().into())).into());
        if enabled {
            let dispatch = host.dispatch;
            swatch = swatch
                .on_drag(SwatchDrag(index), move |_, _, _, cx| cx.new(|_| SwatchGhost(value)))
                .drag_over::<SwatchDrag>(|style, _, _, _| style.border_color(rgb(active_fg())))
                .on_drop(host.window.listener_for(host.view, move |this, drag: &SwatchDrag, window, cx| {
                    dispatch(this, Action::Ui(UiAction::MoveColor(drag.0, index)), window, cx);
                }));
        }
        let swatch = on(swatch, Action::Style(StylePatch::Color(color.clone())), enabled, host);
        swatches = swatches.child(on_right(swatch, Action::Ui(UiAction::RemoveColor(index)), enabled && removable, host));
    }
    group = group.child(swatches);
    if props.can_pick {
        let pick = icon_button("annotation-pick", icons::PIPETTE, (props.text)("吸管：单击画面取色"), e.picking, !enabled).size(px(24.0));
        group = group.child(on(pick, Action::Ui(UiAction::Pick), enabled, host));
    }
    let menu_button = icon_button("annotation-palette", icons::PALETTE, (props.text)("色板"), e.palette_open, !enabled).size(px(24.0));
    group = group.child(on(menu_button, Action::Ui(UiAction::Palette), enabled, host));
    if e.palette_open && enabled {
        let item = |id: &'static str, name: &'static str| {
            div()
                .id(id)
                .h(px(28.0))
                .px(px(8.0))
                .flex()
                .items_center()
                .rounded(px(6.0))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(hover())))
                .text_xs()
                .text_color(rgb(text()))
                .whitespace_nowrap()
                .child((props.text)(name))
        };
        let shared = prefs::format_palette(&colors);
        let menu = div()
            .absolute()
            .right(px(0.0))
            .p(px(4.0))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(rgb(border()))
            .bg(rgb(surface()))
            .shadow_lg()
            .child(on(item("annotation-palette-add", "把当前颜色加入色板"), Action::Ui(UiAction::AddColor), true, host))
            .child(on_app(
                item("annotation-palette-copy", "复制色板（分享给他人）"),
                move |cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(shared.clone()));
                    Some(Action::Ui(UiAction::Palette))
                },
                true,
                host,
            ))
            .child(on_app(
                item("annotation-palette-paste", "从剪贴板导入色板"),
                |cx| {
                    let text = cx.read_from_clipboard().and_then(|item| item.text()).unwrap_or_default();
                    Some(Action::Ui(UiAction::ImportPalette(text)))
                },
                true,
                host,
            ))
            .child(on(item("annotation-palette-reset", "恢复默认色板"), Action::Ui(UiAction::ResetPalette), true, host));
        let menu = if props.popover_up { menu.bottom(px(30.0)) } else { menu.top(px(30.0)) };
        // 与工具分组下拉一样延后绘制并截住按下，菜单在最上层且不会把按下漏给截图浮层。
        let menu = menu.occlude().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        group = group.child(deferred(menu).with_priority(1));
    }
    on_opacity_wheel(group, enabled, host)
}

/// 笔尖组：5 个保存的粗细，圆点大小示意粗细；单击使用，右键把当前粗细存进该笔尖。
pub(super) fn tips_group<T: 'static>(props: &ToolbarProps, host: &Host<T>, enabled: bool) -> Div {
    let tips = prefs().tips;
    let width = props.editor.style.width;
    let mut group = div().flex().flex_none().items_center().gap(px(1.0));
    for (index, tip) in tips.into_iter().enumerate() {
        let pressed = (width - tip).abs() < 0.01;
        let dot = (tip as f32).clamp(2.0, 14.0);
        let name = format!("{} {} · {}px · {}", (props.text)("笔尖"), index + 1, tip, (props.text)("右键保存当前粗细"));
        let color = if pressed { active_fg() } else { text() };
        let b = sample_button(("annotation-tip", index), name, pressed, div().size(px(dot)).rounded_full().bg(rgb(color)));
        let b = on(b, Action::Ui(UiAction::UseTip(index)), enabled, host);
        group = group.child(on_right(b, Action::Ui(UiAction::SaveTip(index)), enabled, host));
    }
    group
}

/// 工具行与窄屏独立导出行使用相同的胶囊样式。
pub fn toolbar_strip() -> Div {
    div()
        .h(px(ROW_HEIGHT))
        .px(px(5.0))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(2.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(rgb(border()))
        .bg(rgb(surface()))
        .shadow_lg()
}

/// 工具行：全部工具 + 撤销/重做/删除/清空；`leading`、`trailing` 由宿主追加（移动按钮、导出动作等）。
pub fn tool_row<T: 'static>(
    props: &ToolbarProps,
    leading: Vec<AnyElement>,
    trailing: Vec<AnyElement>,
    host: &Host<T>,
) -> Div {
    let e = props.editor;
    let locked = props.disabled || e.pending || e.interacting();
    let mut row = toolbar_strip().children(leading);
    if props.grouped {
        for (index, (name, tools)) in GROUPS.into_iter().enumerate() {
            let current = if tools.contains(&e.tool) { e.tool } else { e.group_tools[index] };
            let pressed = props.active && tools.contains(&e.tool);
            let button = icon_button(("annotation-group", index), current.icon(), (props.text)(current.label()), pressed, locked);
            let mut group = div().relative().flex().flex_none().items_center().child(on(button, Action::Tool(current), !locked, host));
            if tools.len() > 1 {
                let trigger = div()
                    .id(("annotation-group-trigger", index))
                    .w(px(14.0))
                    .h(px(30.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.0))
                    .child(icon(if props.popover_up { icons::CHEVRON_UP } else { icons::CHEVRON_DOWN }, muted()).size(px(12.0)))
                    .tooltip({
                        let name = (props.text)(name);
                        move |_, cx| cx.new(|_| Tooltip(name.clone().into())).into()
                    });
                let trigger = if locked { trigger } else { trigger.cursor_pointer().hover(|s| s.bg(rgb(hover()))) };
                group = group.child(on(trigger, Action::Ui(UiAction::OpenGroup(index)), !locked, host));
                if e.open_group == Some(index) && !locked {
                    let mut menu = div()
                        .absolute()
                        .left(px(0.0))
                        .p(px(4.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(rgb(border()))
                        .bg(rgb(surface()))
                        .shadow_lg();
                    menu = if props.popover_up { menu.bottom(px(36.0)) } else { menu.top(px(36.0)) };
                    for (position, tool) in tools.iter().copied().enumerate() {
                        let item = div()
                            .id(("annotation-group-item", index * 8 + position))
                            .h(px(30.0))
                            .px(px(6.0))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .rounded(px(6.0))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(hover())))
                            .bg(rgb(if props.active && e.tool == tool { active_bg() } else { surface() }))
                            .child(icon(tool.icon(), if props.active && e.tool == tool { active_fg() } else { text() }))
                            .child(div().text_xs().text_color(rgb(text())).whitespace_nowrap().child((props.text)(tool.label())));
                        menu = menu.child(on(item, Action::Tool(tool), true, host));
                    }
                    // 下拉向下展开时会盖住紧随其后绘制的样式栏：延后绘制并遮挡下层，保证菜单在最上层且能点到。
                    // 菜单项在松开时触发；按下必须在菜单内截住，否则落到截图浮层上，在选区外会开始重新框选。
                    let menu = menu.occlude().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
                    group = group.child(deferred(menu).with_priority(1));
                }
            }
            row = row.child(group);
        }
    } else {
        for (index, tool) in Tool::ALL.into_iter().enumerate() {
            let pressed = props.active && e.tool == tool;
            let button = icon_button(("annotation-tool", index), tool.icon(), (props.text)(tool.label()), pressed, locked);
            row = row.child(on(button, Action::Tool(tool), !locked, host));
        }
    }
    if props.collapsible {
        let label = if props.grouped { "展开全部工具" } else { "折叠相似工具" };
        let toggle = div()
            .id("annotation-expand")
            .w(px(30.0))
            .h(px(30.0))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(6.0))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(hover())))
            // 双箭头横向指示整行变长/变短，与各工具旁的单箭头下拉区分。
            .child(icon(if props.grouped { icons::CHEVRONS_RIGHT } else { icons::CHEVRONS_LEFT }, text()))
            .tooltip({
                let label = (props.text)(label);
                move |_, cx| cx.new(|_| Tooltip(label.clone().into())).into()
            });
        row = row.child(on(toggle, Action::Ui(UiAction::ToggleExpanded), !locked, host));
    }
    row = row.child(divider());
    let undo = icon_button("annotation-undo", icons::UNDO, (props.text)("撤销 Ctrl/⌘+Z"), false, locked || !e.can_undo());
    row = row.child(on(undo, Action::Undo, !locked && e.can_undo(), host));
    let redo = icon_button("annotation-redo", icons::REDO, (props.text)("重做 Ctrl/⌘+Shift+Z"), false, locked || !e.can_redo());
    row = row.child(on(redo, Action::Redo, !locked && e.can_redo(), host));
    if !props.compact {
    let delete_ok = !locked && e.selected.is_some();
    let delete = icon_button("annotation-delete", icons::TRASH, (props.text)("删除选中标注 Delete"), false, !delete_ok);
    row = row.child(on(delete, Action::Delete, delete_ok, host));
    let clear_ok = !locked && !e.shapes().is_empty();
    let clear = icon_button("annotation-clear", icons::ERASER, (props.text)("清空标注，可撤销恢复"), false, !clear_ok)
        .w_auto()
        .px(px(6.0))
        .gap(px(4.0))
        .child(div().text_size(px(13.0)).text_color(rgb(text())).child((props.text)("清空")));
    row = row.child(on(clear, Action::Clear, clear_ok, host));
    }
    if !trailing.is_empty() {
        row = row.child(divider()).children(trailing);
    }
    row
}

/// 样式条：颜色、粗细/直径/边框、线型、箭头、填充与圆角、倍率、不透明度、字号、字体与文字装饰，
/// 末尾的 info 图标悬停显示当前工具的操作提示；选择工具且未选中图形时返回 None。
/// 只列出当前图形支持的项；贴图工具栏窗口按 [`options_width`] 的估算加宽。
pub fn options_row<T: 'static>(props: &ToolbarProps, host: &Host<T>) -> Option<Div> {
    let e = props.editor;
    if !props.active || (e.tool == Tool::Edit && e.selected.is_none()) {
        return None;
    }
    // 输入文字时样式只作用于文字草稿（箭头文字的箭头已经画好），样式条按文字显示。
    let kind = if e.text.is_some() {
        Some(Kind::Text)
    } else {
        e.selected.and_then(|i| e.shapes().get(i)).map(|s| s.kind).or(e.tool.kind())
    };
    let text_mode = matches!(kind, Some(Kind::Text));
    let filter = matches!(kind, Some(Kind::Mosaic | Kind::Blur | Kind::Erase));
    let number = matches!(kind, Some(Kind::Number));
    let spotlight = matches!(kind, Some(Kind::Spotlight));
    let magnify = matches!(kind, Some(Kind::Magnify));
    let enabled = !props.disabled && !e.pending && (!e.interacting() || e.text.is_some());
    let label = |text: String| div().flex_none().text_xs().text_color(rgb(muted())).child(text);
    let mut row = div()
        .h(px(OPTIONS_HEIGHT))
        .px(px(10.0))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(10.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(rgb(border()))
        .bg(rgb(surface()))
        .shadow_lg();
    if !filter {
        row = row.child(palette_group(props, host, enabled));
    }
    let width_control = |name: &'static str| {
        let width = e.style.width;
        let step = if width >= 10.0 { 4.0 } else { 1.0 };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.0))
            .child(label((props.text)(name)))
            .child(on(text_button("annotation-width-down", "−".into(), false), Action::Style(StylePatch::Width((width - step).max(1.0))), enabled, host))
            .child(div().w(px(22.0)).flex().justify_center().text_xs().text_color(rgb(text())).child(format!("{width}")))
            .child(on(text_button("annotation-width-up", "+".into(), false), Action::Style(StylePatch::Width((width + step).min(64.0))), enabled, host))
    };
    // 文字的粗细是描边宽度，放在“描边”开关旁边，只在开启描边时出现。
    if !number && !spotlight && !text_mode {
        let name = if magnify {
            "边框"
        } else if matches!(kind, Some(Kind::Erase)) {
            "直径"
        } else {
            "粗细"
        };
        row = row.child(width_control(name));
    }
    let sample = |pressed: bool| if pressed { active_fg() } else { text() };
    let selected = e.selected.and_then(|i| e.shapes().get(i));
    // 线条、形状与笔刷类有 5 个笔尖可存取常用粗细。
    if kind.is_some_and(|k| {
        matches!(k, Kind::Rectangle | Kind::Ellipse | Kind::Line | Kind::Arrow | Kind::Polyline | Kind::Pen | Kind::Highlighter | Kind::Erase)
    }) {
        row = row.child(tips_group(props, host, enabled));
    }
    // 荧光笔、擦除、马赛克与模糊的范围形状，只作用于接下来新画的标注。
    if let Some(kind) = kind.filter(|k| !k.regions().is_empty() && selected.is_none()) {
        let current = e.style.region(kind);
        let mut group = div().flex().flex_none().items_center().gap(px(2.0));
        for (index, value) in kind.regions().iter().copied().enumerate() {
            let (name, data) = match value {
                Region::Rectangle => ("矩形范围", icons::SQUARE),
                Region::Ellipse => ("椭圆范围", icons::CIRCLE),
                _ => ("画笔涂抹", icons::BRUSH),
            };
            let pressed = current == value;
            let b = sample_button(("annotation-region", index), (props.text)(name), pressed, icon(data, sample(pressed)));
            group = group.child(on(b, Action::Style(StylePatch::Region(value)), enabled, host));
        }
        row = row.child(group);
    }
    // 画笔形态的马赛克、模糊另有笔刷直径（“粗细”仍是块大小 / 模糊半径）。
    let brushed = match selected {
        Some(s) => s.brush > 0.0,
        None => kind.is_some_and(|k| matches!(k, Kind::Mosaic | Kind::Blur) && e.style.region(k) == Region::Brush),
    };
    if brushed {
        let size = e.style.brush;
        row = row.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(2.0))
                .child(label((props.text)("笔刷")))
                .child(on(text_button("annotation-brush-down", "−".into(), false), Action::Style(StylePatch::Brush(size - 8.0)), enabled, host))
                .child(div().w(px(26.0)).flex().justify_center().text_xs().text_color(rgb(text())).child(format!("{size}")))
                .child(on(text_button("annotation-brush-up", "+".into(), false), Action::Style(StylePatch::Brush(size + 8.0)), enabled, host)),
        );
    }
    if kind == Some(Kind::Highlighter) {
        let multiply = e.style.blend == Blend::Multiply;
        let value = if multiply { Blend::Normal } else { Blend::Multiply };
        let b = text_button("annotation-blend", (props.text)("正片叠底"), multiply)
            .tooltip({
                let tip = (props.text)("深色文字保持原样，只给浅色底面染色");
                move |_, cx| cx.new(|_| Tooltip(tip.clone().into())).into()
            });
        row = row.child(on(b, Action::Style(StylePatch::Blend(value)), enabled, host));
    }
    if let Some(kind) = kind.filter(|k| k.has_line_style()) {
        let mut group = div().flex().flex_none().items_center().gap(px(2.0));
        let mut styles = vec![(LineStyle::Solid, "实线"), (LineStyle::Dashed, "虚线"), (LineStyle::Dotted, "点线"), (LineStyle::DashDot, "点划线")];
        if kind.wavy() {
            styles.push((LineStyle::Wavy, "波浪线"));
        }
        for (index, (value, name)) in styles.into_iter().enumerate() {
            let pressed = e.style.line_style == value;
            let b = sample_button(("annotation-line-style", index), (props.text)(name), pressed, line_sample(value, sample(pressed)));
            group = group.child(on(b, Action::Style(StylePatch::LineStyle(value)), enabled, host));
        }
        if kind == Kind::Polyline {
            group = group.child(divider());
            let smooth = e.style.smooth;
            group = group.child(on(text_button("annotation-smooth", (props.text)("平滑"), smooth), Action::Style(StylePatch::Smooth(!smooth)), enabled, host));
            group = group.child(divider());
            for (index, (value, name)) in [(Caps::Plain, "无端点"), (Caps::End, "终点箭头"), (Caps::Both, "两端箭头"), (Caps::Dots, "两端圆点")].into_iter().enumerate() {
                let pressed = e.style.caps == value;
                let color = sample(pressed);
                let glyph = match value {
                    Caps::Plain => icon(icons::MINUS, color).into_any_element(),
                    Caps::End => icon(icons::ARROW_END, color).into_any_element(),
                    Caps::Both => icon(icons::ARROW_BOTH, color).into_any_element(),
                    Caps::Dots => caps_dots_sample(color).into_any_element(),
                };
                let b = sample_button(("annotation-caps", index), (props.text)(name), pressed, glyph);
                group = group.child(on(b, Action::Style(StylePatch::Caps(value)), enabled, host));
            }
        }
        if kind == Kind::Arrow {
            group = group.child(divider());
            for (index, (value, name, data)) in [
                (ArrowHeads::End, "单向箭头", icons::ARROW_END),
                (ArrowHeads::Start, "反向箭头", icons::ARROW_START),
                (ArrowHeads::Both, "双向箭头", icons::ARROW_BOTH),
                (ArrowHeads::Dimension, "尺寸标注线", icons::ARROW_DIMENSION),
            ].into_iter().enumerate() {
                let pressed = e.style.arrow_heads == value;
                let b = sample_button(("annotation-arrow-heads", index), (props.text)(name), pressed, icon(data, sample(pressed)));
                group = group.child(on(b, Action::Style(StylePatch::ArrowHeads(value)), enabled, host));
            }
            group = group.child(divider());
            for (index, (value, name, data)) in [
                (ArrowTip::Open, "线条箭头", icons::ARROW_TIP_OPEN),
                (ArrowTip::Solid, "实心箭头", icons::ARROW_TIP_SOLID),
                (ArrowTip::Outline, "轮廓箭头", icons::ARROW_TIP_OUTLINE),
            ].into_iter().enumerate() {
                let pressed = e.style.arrow_tip == value;
                let b = sample_button(("annotation-arrow-tip", index), (props.text)(name), pressed, icon(data, sample(pressed)));
                group = group.child(on(b, Action::Style(StylePatch::ArrowTip(value)), enabled, host));
            }
        }
        row = row.child(group);
    }
    if let Some(kind) = kind.filter(|k| k.has_fill()) {
        let mut group = div().flex().flex_none().items_center().gap(px(2.0));
        for (index, (value, name)) in [(Fill::None, "无填充"), (Fill::Translucent, "半透明填充"), (Fill::Solid, "实心填充")].into_iter().enumerate() {
            let pressed = e.style.fill == value;
            let b = sample_button(("annotation-fill", index), (props.text)(name), pressed, box_sample(value, 2.0, sample(pressed)));
            group = group.child(on(b, Action::Style(StylePatch::Fill(value)), enabled, host));
        }
        if kind == Kind::Rectangle {
            group = group.child(divider());
            for (index, (radius, name)) in [(0.0, "直角矩形"), (ROUNDED_RADIUS, "圆角矩形")].into_iter().enumerate() {
                let pressed = (e.style.corner_radius > 0.0) == (radius > 0.0);
                let b = sample_button(("annotation-corner", index), (props.text)(name), pressed, box_sample(Fill::None, if radius > 0.0 { 5.0 } else { 0.0 }, sample(pressed)));
                group = group.child(on(b, Action::Style(StylePatch::CornerRadius(radius)), enabled, host));
            }
        }
        if kind == Kind::Ellipse {
            group = group.child(divider());
            let form = e.style.ellipse_form();
            for (index, (value, name, data)) in [
                (EllipseForm::Full, "完整椭圆", icons::CIRCLE),
                (EllipseForm::Sector, "扇形", icons::SECTOR),
                (EllipseForm::Ring, "圆环", icons::RING),
            ].into_iter().enumerate() {
                let pressed = form == value;
                let b = sample_button(("annotation-ellipse-form", index), (props.text)(name), pressed, icon(data, sample(pressed)));
                group = group.child(on(b, Action::Style(StylePatch::EllipseForm(value)), enabled, host));
            }
        }
        row = row.child(group);
    }
    // 选中已旋转的矩形、椭圆时显示角度，并可一键转回水平。
    if let Some(rotation) = e.selected.and_then(|i| e.shapes().get(i)).filter(|s| s.kind.rotatable() && s.rotation != 0.0).map(|s| s.rotation) {
        row = row.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(2.0))
                .child(label(format!("{} {}°", (props.text)("旋转"), rotation.round())))
                .child(on(text_button("annotation-rotation-reset", (props.text)("归零"), false), Action::Style(StylePatch::ResetRotation), enabled, host)),
        );
    }
    if magnify {
        let mut zoom = div().flex().flex_none().items_center().gap(px(2.0)).child(label((props.text)("倍率")));
        for value in [2.0, 3.0, 4.0] {
            let b = text_button(("annotation-zoom", value as usize), format!("{value}×"), e.style.magnification == value);
            zoom = zoom.child(on(b, Action::Style(StylePatch::Magnification(value)), enabled, host));
        }
        row = row.child(zoom);
    }
    if number {
        let mut group = div().flex().flex_none().items_center().gap(px(2.0));
        for (index, (value, glyph, name)) in [
            (NumberStyle::Decimal, "1", "阿拉伯数字"),
            (NumberStyle::Roman, "Ⅰ", "罗马数字"),
            (NumberStyle::Letter, "A", "字母"),
            (NumberStyle::Chinese, "一", "中文数字"),
        ]
        .into_iter()
        .enumerate()
        {
            let pressed = e.style.number_style == value;
            let b = sample_button(("annotation-number-style", index), (props.text)(name), pressed, div().text_xs().text_color(rgb(sample(pressed))).child(glyph));
            group = group.child(on(b, Action::Style(StylePatch::NumberStyle(value)), enabled, host));
        }
        group = group.child(divider());
        for (index, (value, name)) in [(Badge::Circle, "实心圆"), (Badge::Square, "实心方块"), (Badge::Ring, "圆环"), (Badge::Bare, "无底板")].into_iter().enumerate() {
            let pressed = e.style.badge == value;
            let b = sample_button(("annotation-badge", index), (props.text)(name), pressed, badge_sample(value, sample(pressed)));
            group = group.child(on(b, Action::Style(StylePatch::Badge(value)), enabled, host));
        }
        row = row.child(group);
    }
    if !filter {
        let current = e.style.opacity;
        let preset = OPACITIES.iter().any(|v| (current - v).abs() < 0.001);
        let mut opacity = div().flex().flex_none().items_center().gap(px(2.0)).child(label((props.text)("不透明度")));
        // 滚轮调到预设之外的值时显示当前百分比，不让人以为没有生效。
        if !preset {
            opacity = opacity.child(div().text_xs().text_color(rgb(active_fg())).child(format!("{}%", (current * 100.0).round())));
        }
        for (index, value) in OPACITIES.into_iter().enumerate() {
            let b = text_button(("annotation-opacity", index), format!("{}%", (value * 100.0).round()), (current - value).abs() < 0.001);
            opacity = opacity.child(on(b, Action::Style(StylePatch::Opacity(value)), enabled, host));
        }
        let opacity = on_opacity_wheel(opacity, enabled, host);
        row = row.child(opacity);
    }
    if text_mode {
        let size = e.style.font_size;
        row = row.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(2.0))
                .child(label((props.text)("字号")))
                .child(on(text_button("annotation-font-down", "−".into(), false), Action::Style(StylePatch::FontSize((size - 2.0).max(8.0))), enabled, host))
                .child(div().w(px(24.0)).flex().justify_center().text_xs().text_color(rgb(text())).child(format!("{size}")))
                .child(on(text_button("annotation-font-up", "+".into(), false), Action::Style(StylePatch::FontSize((size + 2.0).min(128.0))), enabled, host)),
        );
        let mut family = div().flex().flex_none().items_center().gap(px(2.0));
        for (index, (value, name)) in [("sans", "无衬线"), ("serif", "衬线"), ("mono", "等宽")].into_iter().enumerate() {
            let b = text_button(("annotation-family", index), (props.text)(name), e.style.font_family == value);
            family = family.child(on(b, Action::Style(StylePatch::FontFamily(value.into())), enabled, host));
        }
        row = row.child(family);
        let background = e.style.text_background;
        let outline = e.style.text_outline;
        let mut decoration = div().flex().flex_none().items_center().gap(px(2.0));
        decoration = decoration.child(on(text_button("annotation-text-background", (props.text)("背景"), background), Action::Style(StylePatch::TextBackground(!background)), enabled, host));
        decoration = decoration.child(on(text_button("annotation-text-outline", (props.text)("描边"), outline), Action::Style(StylePatch::TextOutline(!outline)), enabled, host));
        row = row.child(decoration);
        let (bold, italic) = (e.style.bold, e.style.italic);
        row = row.child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(2.0))
                .child(on(text_button("annotation-text-bold", (props.text)("粗体"), bold), Action::Style(StylePatch::Bold(!bold)), enabled, host))
                .child(on(text_button("annotation-text-italic", (props.text)("斜体"), italic), Action::Style(StylePatch::Italic(!italic)), enabled, host)),
        );
        if outline {
            row = row.child(width_control("粗细"));
        }
    }
    let hint = if text_mode {
        "Ctrl+Enter 或点击输入框外完成；Esc 取消；双击文字重新编辑，拖动上方圆点旋转"
    } else if e.tool == Tool::Erase {
        "拖动擦除已有标注并露出底图；可撤销"
    } else if spotlight {
        "拖框保留亮区，框外覆盖遮罩"
    } else if magnify {
        "拖框放大中心底图；移动后重新取样"
    } else if number {
        "点击连续放置序号；选择 / 编辑可移动和缩放"
    } else if e.tool == Tool::Polyline {
        "逐点点击，Enter 完成；按住 Shift 点击按 45° 吸附"
    } else if matches!(e.tool, Tool::Pen | Tool::Highlighter) {
        "松开时自动平滑；按住 Shift 拖出 45° 吸附的直线段；Ctrl/⌘ 拖动已有标注复制"
    } else if kind.is_some_and(edit::curved) {
        "拖动方块手柄弯曲，Shift 拖动线身调整弧度，双击曲线恢复直线；画线时按住 Shift 按 45° 吸附；Ctrl/⌘ 拖动复制，Alt 拖动叠加绘制"
    } else if kind.is_some_and(|k| k.rotatable()) {
        "单击标注拖动；拖动上方圆点旋转，扇形与圆环拖动方块调整；Shift 拖出正方形 / 正圆；Ctrl/⌘ 拖动复制，Alt 拖动叠加绘制"
    } else {
        "单击标注拖动；Ctrl/⌘ 拖动复制；Alt 拖动叠加绘制"
    };
    // 操作提示收进 info 图标（AGENTS.md：次要说明用 info 图标与悬停提示，不常驻），给样式控件让出宽度。
    let hint = (props.text)(hint);
    let info = div()
        .id("annotation-hint")
        .size(px(24.0))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(5.0))
        .hover(|s| s.bg(rgb(hover())))
        .child(icon(icons::INFO, muted()))
        .tooltip(move |_, cx| cx.new(|_| Tooltip(hint.clone().into())).into());
    Some(row.child(info))
}

/// 样式条的估算宽度（逻辑像素），每组按英文文案留余量。贴图工具栏是贴在图片外的独立小窗口，
/// 按它加宽以免末尾控件被裁掉；截图与录屏标注的浮层足够宽，不需要。分组规则与 [`options_row`] 一致，增删控件时同步。
pub fn options_width(editor: &Editor) -> f32 {
    let kind = if editor.text.is_some() {
        Some(Kind::Text)
    } else {
        editor.selected.and_then(|i| editor.shapes().get(i)).map(|s| s.kind).or(editor.tool.kind())
    };
    // 提示图标总在。
    let mut groups = vec![26.0_f32];
    if !matches!(kind, Some(Kind::Mosaic | Kind::Blur | Kind::Erase)) {
        // 色板（标签、每色 22、吸管与色板菜单）与不透明度（滚轮调出非预设值时多一个百分比）。
        groups.extend([40.0 + 22.0 * prefs().colors.len() as f32 + 56.0, 240.0]);
    }
    let selected = editor.selected.and_then(|i| editor.shapes().get(i));
    if let Some(kind) = kind {
        if matches!(kind, Kind::Rectangle | Kind::Ellipse | Kind::Line | Kind::Arrow | Kind::Polyline | Kind::Pen | Kind::Highlighter | Kind::Erase) {
            groups.push(130.0);
        }
        if !kind.regions().is_empty() && selected.is_none() {
            groups.push(80.0);
        }
        let brushed = match selected {
            Some(s) => s.brush > 0.0,
            None => matches!(kind, Kind::Mosaic | Kind::Blur) && editor.style.region(kind) == Region::Brush,
        };
        if brushed {
            groups.push(100.0);
        }
        match kind {
            Kind::Highlighter => groups.push(110.0),
            // 波浪线一格，折线另有平滑与四种端点。
            Kind::Line | Kind::Arrow => groups.push(26.0),
            Kind::Polyline => groups.push(26.0 + 70.0 + 120.0),
            Kind::Number => groups.push(230.0),
            _ => {}
        }
    }
    match kind {
        Some(Kind::Text) => {
            // 字号、字体、背景与描边、粗体与斜体；开启描边时多一组粗细，旋转过的多一组角度。
            groups.extend([120.0, 190.0, 140.0, 110.0]);
            if editor.style.text_outline {
                groups.push(100.0);
            }
            if editor.selected.and_then(|i| editor.shapes().get(i)).is_some_and(|s| s.rotation != 0.0) {
                groups.push(130.0);
            }
        }
        Some(Kind::Number | Kind::Spotlight) => {}
        Some(kind) => {
            groups.push(100.0);
            if kind.has_line_style() {
                // 箭头另有头部位置与头部形状两组。
                groups.push(if kind == Kind::Arrow { 200.0 } else { 80.0 });
            }
            if kind.has_fill() {
                // 矩形另有直角/圆角，椭圆另有完整/扇形/圆环。
                groups.push(match kind {
                    Kind::Rectangle => 140.0,
                    Kind::Ellipse => 170.0,
                    _ => 80.0,
                });
            }
            let rotated = editor.selected.and_then(|i| editor.shapes().get(i)).is_some_and(|s| s.rotation != 0.0);
            if rotated {
                groups.push(130.0);
            }
            if kind == Kind::Magnify {
                groups.push(130.0);
            }
        }
        None => groups.push(100.0),
    }
    // 组间距 10，左右内边距与边框 22。
    groups.iter().sum::<f32>() + 10.0 * (groups.len() - 1) as f32 + 22.0
}

/// 错误提示条。
pub fn error_row(message: String) -> Div {
    div()
        .max_w(px(640.0))
        .px_2()
        .py_1()
        .rounded(px(6.0))
        .bg(rgb(surface()))
        .text_xs()
        .text_color(rgb(crate::theme::c().error_text))
        .child(message)
}

/// 进行中的提示（例如截图翻译时的“正在识别并翻译…”），样式同错误行但用次要文字色。
pub fn notice_row(message: String) -> Div {
    error_row(message).text_color(rgb(muted()))
}

/// 由宿主选中图形在屏幕上的外接框与手柄（逻辑像素）。`map` 把原图像素换算为窗口坐标。
pub fn selection_overlay(editor: &Editor, map: &dyn Fn(Point) -> gpui_kit::Point<Pixels>) -> Vec<AnyElement> {
    let mut elements = Vec::new();
    let shape = match (editor.draft.as_ref(), editor.selected) {
        (Some(draft), Some(_)) if editor.editing_index().is_some() => draft,
        (None, Some(i)) => match editor.shapes().get(i) {
            Some(shape) => shape,
            None => return elements,
        },
        _ => {
            // 栅格类草稿尚无像素时画虚线框表示范围。
            if let Some(draft) = editor.draft.as_ref().filter(|d| !drawable(d)) {
                let b = edit::bounds(draft);
                let (a, c) = (map(Point { x: b.x, y: b.y }), map(Point { x: b.right(), y: b.bottom() }));
                elements.push(
                    div()
                        .absolute()
                        .left(a.x)
                        .top(a.y)
                        .w(c.x - a.x)
                        .h(c.y - a.y)
                        .border_1()
                        .border_dashed()
                        .border_color(rgb(0x2f80ff))
                        .into_any_element(),
                );
            }
            return elements;
        }
    };
    // 原图一像素对应的屏幕长度：旋转手柄离图形 24 个屏幕像素（与 Editor::handle_at 一致）。
    let origin = map(Point { x: 0.0, y: 0.0 });
    let unit = f64::from((map(Point { x: 1.0, y: 0.0 }).x - origin.x) / px(1.0)).abs().max(1e-6);
    let handles = edit::handles(shape, 24.0 / unit);
    if shape.kind.rotatable() && shape.rotation != 0.0 {
        // 旋转后的外框画成跟随图形的多边形；div 边框只能画轴对齐矩形。
        let corners: Vec<_> = edit::corners(shape).iter().map(|p| map(*p)).collect();
        elements.push(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let points: Vec<_> = corners.iter().map(|p| *p + bounds.origin).collect();
                    let mut path = PathBuilder::stroke(px(1.0));
                    path.add_polygon(&points, true);
                    if let Ok(path) = path.build() {
                        window.paint_path(path, rgb(0x2f80ff));
                    }
                },
            )
            .absolute()
            .size_full()
            .into_any_element(),
        );
    } else {
        let b = edit::bounds(shape);
        let (a, c) = (map(Point { x: b.x, y: b.y }), map(Point { x: b.right(), y: b.bottom() }));
        elements.push(
            div()
                .absolute()
                .left(a.x - px(2.0))
                .top(a.y - px(2.0))
                .w(c.x - a.x + px(4.0))
                .h(c.y - a.y + px(4.0))
                .border_1()
                .border_dashed()
                .border_color(rgb(0x2f80ff))
                .into_any_element(),
        );
    }
    // 旋转手柄与上边中点之间的连线。
    if let (Some((_, top)), Some((_, knob))) = (
        handles.iter().find(|(h, _)| *h == Handle::N),
        handles.iter().find(|(h, _)| *h == Handle::Rotate),
    ) {
        let (top, knob) = (map(*top), map(*knob));
        elements.push(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let mut path = PathBuilder::stroke(px(1.0));
                    path.add_polygon(&[top + bounds.origin, knob + bounds.origin], false);
                    if let Ok(path) = path.build() {
                        window.paint_path(path, rgb(0x2f80ff));
                    }
                },
            )
            .absolute()
            .size_full()
            .into_any_element(),
        );
    }
    for (handle, p) in handles {
        let q = map(p);
        let knob = div().absolute().left(q.x - px(4.0)).top(q.y - px(4.0)).size(px(8.0)).border_1();
        // 位置、大小手柄为白色圆点；弯曲、扇形与圆环手柄是实心小方块；旋转手柄是实心圆点。
        let knob = match handle {
            Handle::Bend1 | Handle::Bend2 | Handle::ArcStart | Handle::ArcEnd | Handle::Inner => {
                knob.rounded_sm().bg(rgb(0x2f80ff)).border_color(rgb(0xffffff))
            }
            Handle::Rotate => knob.rounded_full().bg(rgb(0x2f80ff)).border_color(rgb(0xffffff)),
            _ => knob.rounded_full().bg(rgb(0xffffff)).border_color(rgb(0x2f80ff)),
        };
        elements.push(knob.into_any_element());
    }
    elements
}
