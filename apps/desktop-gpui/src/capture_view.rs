//! 截图浮层的绘制：冻结画面与遮罩、模式条、操作提示、选区与导出工具栏、录屏选项。
use super::*;

/// 模式条占据的大致范围（逻辑像素，从屏幕左上角量起）；宽度按最长的语言估算，选区与它重叠时隐藏模式条。
pub(super) const MODE_BAR_EXTENT: (f32, f32) = (720.0, 56.0);

/// 选区（本屏逻辑坐标）是否压到左上角的模式条。
pub(super) fn covers_mode_bar(b: Bounds<Pixels>) -> bool {
    b.origin.x < px(MODE_BAR_EXTENT.0) && b.origin.y < px(MODE_BAR_EXTENT.1)
}

/// 截图历史模式条：上一张、位置、下一张。
pub(super) fn mode_bar(s: &Session, position: Option<(usize, usize)>, has_history: bool) -> Stateful<Div> {
    let enabled = !s.busy && !s.editor.pending && !s.editor.interacting();
    // 按钮文字后的快捷键用次要文字色，与名称分开。
    let button = |id: &'static str, label: String, key: &'static str, on: bool| {
        let button = div()
            .id(id)
            .h(px(30.0))
            .px(px(8.0))
            .flex()
            .items_center()
            .gap(px(5.0))
            .rounded(px(6.0))
            .cursor_default()
            // 只有按钮拦截按下；按钮之间的空隙与模式条内边距照常穿到浮层，可以吸附或开始框选。
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(label)
            .children((!key.is_empty()).then(|| div().text_color(rgb(annotate::muted())).child(key)));
        if on {
            button.cursor_pointer().hover(|b| b.bg(rgb(annotate::hover())))
        } else {
            button.opacity(0.4)
        }
    };
    let mut bar = div()
        .id("capture-modebar")
        .absolute()
        .left(px(8.0))
        .top(px(8.0))
        .min_h(px(40.0))
        .px(px(6.0))
        .py(px(4.0))
        .flex()
        .items_center()
        .gap(px(2.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(rgb(annotate::border()))
        .bg(rgb(annotate::surface()))
        .shadow_lg()
        .text_size(px(13.0))
        .text_color(rgb(annotate::text()));
    if !s.recording {
        let previous = enabled && has_history;
        let mut back = button("capture-replay-previous", s.text("上一张"), ",", previous);
        if previous {
            back = back.on_click(|_, _, cx| history::replay(cx, history::Direction::Previous));
        }
        bar = bar.child(back);
        if let Some((index, total)) = position {
            bar = bar.child(
                div()
                    .px(px(6.0))
                    .text_color(rgb(annotate::muted()))
                    .child(s.text("截图历史 {0}/{1}").replace("{0}", &index.to_string()).replace("{1}", &total.to_string())),
            );
        }
        let next = enabled && position.is_some();
        let mut forward = button("capture-replay-next", s.text("下一张"), ".", next);
        if next {
            forward = forward.on_click(|_, _, cx| history::replay(cx, history::Direction::Next));
        }
        bar = bar.child(forward);
    }
    if !s.recording {
        let live = enabled && position.is_none();
        let mut refresh = button("capture-refresh", s.text("截取界面"), "F5", live);
        if live {
            refresh = refresh.on_click(|_, _, cx| history::refresh(cx));
        }
        bar = bar.child(refresh);
    }
    if !s.recording {
        let switchable = enabled && s.can_switch_shape();
        bar = bar.child(annotate::divider());
        for (id, label, key, mode) in [
            ("capture-shape-rect", "矩形", "", ShapeMode::Rect),
            ("capture-shape-free", "自由", "F", ShapeMode::Free),
            ("capture-shape-polyline", "折线", "L", ShapeMode::Polyline),
            ("capture-shape-windows", "多窗口", "M", ShapeMode::Windows),
        ] {
            let active = s.shape_mode == mode;
            let mut item = button(id, s.text(label), key, switchable || active);
            if active {
                // 选中态与标注工具栏一致：淡色强调底 + 强调色文字。
                item = item.bg(rgb(annotate::active_bg())).text_color(rgb(annotate::active_fg()));
            }
            if switchable {
                item = item.on_click(move |_, _, cx| {
                    if let Some(session) = current(cx) {
                        session.update(cx, |s, cx| {
                            s.set_shape_mode(mode);
                            cx.notify();
                        });
                    }
                });
            }
            bar = bar.child(item);
        }
        bar = bar.child(annotate::divider());
    }
    let recent = enabled
        && !s.selection_locked()
        && recent::restore(s.recent.as_ref(), s.image.width(), s.image.height(), &s.layout_key).is_some();
    let mut restore = button("capture-recent", s.text("最近选区"), "R", recent)
        .child(annotate::icon(annotate::icons::FOCUS, annotate::text()).size(px(15.0)));
    if recent {
        restore = restore.on_click(|_, _, cx| {
            if let Some(session) = current(cx) {
                session.update(cx, |s, cx| {
                    if let Some(rect) = recent::restore(s.recent.as_ref(), s.image.width(), s.image.height(), &s.layout_key) {
                        s.selection = Some(rect);
                        s.drop_size_editor();
                        s.drag = None;
                        s.hover = None;
                        s.sync();
                        cx.notify();
                    }
                });
            }
        });
    }
    bar.child(restore)
}

/// 未框选时的提示：显示器顶部居中的深色圆角框。
pub(super) fn capture_tip(s: &Session) -> Div {
    let (main, keys) = if s.recording {
        ("拖动选择录屏范围", "Esc 退出 · Ctrl / ⌘ + A 全屏 · R 最近选区")
    } else if s.shape_mode == ShapeMode::Free {
        ("按住拖动，画出截图范围", "F 回到矩形 · Esc 取消")
    } else if s.shape_mode == ShapeMode::Polyline {
        ("单击添加顶点，双击或点回起点闭合", "Backspace / 右键 撤销顶点 · Enter 闭合 · L 回到矩形")
    } else if s.shape_mode == ShapeMode::Windows {
        ("单击窗口加入截图，再次单击移除 · 拖动加入区域", "双击或 Enter 完成 · M 回到矩形")
    } else if !s.targets.is_empty() {
        ("点击吸附 · 滚轮 / Tab 切换层级 · Alt 整个窗口 · 拖动框选", "C 取色 · Esc 取消 · Ctrl / ⌘ + A 全屏 · R 最近选区 · 按住 Space 隐藏浮层")
    } else {
        ("拖动框选屏幕", "C 取色 · Esc 取消 · Ctrl / ⌘ + A 全屏 · R 最近选区 · 按住 Space 隐藏浮层")
    };
    div()
        .absolute()
        .top(px(64.0))
        .left_0()
        .right_0()
        .flex()
        .justify_center()
        .child(
            // 光标移到提示上时隐藏，露出下面的画面与吸附高亮；提示不接收按下，单击照常穿到浮层。
            div()
                .id("capture-tip")
                .hover(|tip| tip.opacity(0.0))
                .px(px(24.0))
                .py(px(14.0))
                .rounded(px(hud::RADIUS))
                .bg(rgba(hud::BG))
                .text_size(px(14.0))
                .text_color(rgb(hud::TEXT))
                .flex()
                .flex_wrap()
                .items_baseline()
                .justify_center()
                .gap_x(px(20.0))
                .child(s.text(main))
                .child(div().text_xs().text_color(rgb(hud::MUTED)).child(s.text(keys)))
                // 锁定了比例时提示：拖动会保持该比例（在选区尺寸标签打开的尺寸条里解除）。
                .children(s.ratio().map(|(w, h)| {
                    div().text_xs().text_color(rgb(ACCENT)).child(s.text("比例 {0}").replace("{0}", &format!("{w}:{h}")))
                })),
        )
}

/// 高亮区域左上角的层级标签：种类、窗口名、物理尺寸与“当前层 / 总层数”，
/// 让用户知道吸附到了什么、还能不能用滚轮或 Tab 换一层。
pub(super) fn level_label(s: &Session, b: Bounds<Pixels>, viewport: Size<Pixels>) -> Div {
    const HEIGHT: f32 = 22.0;
    let Some(snap) = s.levels.get(s.level) else {
        return div();
    };
    let kind = match snap.kind {
        SnapKind::Element => s.text("控件"),
        SnapKind::Region => s.text("区域"),
        SnapKind::Window => s.text("窗口"),
        SnapKind::Screen => s.text("整个屏幕"),
    };
    let mut parts = vec![kind];
    if let Some(name) = &snap.name {
        parts.push(name.to_string());
    }
    parts.push(format!("{} × {}", snap.rect.width, snap.rect.height));
    if s.levels.len() > 1 {
        parts.push(format!("{} / {}", s.level + 1, s.levels.len()));
    }
    // 上方放得下就贴在边框外，否则放进区域内左上角；水平方向不超出屏幕右侧。
    let top = if f32::from(b.origin.y) >= HEIGHT + 2.0 { b.origin.y - px(HEIGHT + 2.0) } else { b.origin.y + px(4.0) };
    let left = b.origin.x.max(px(0.0)).min((viewport.width - px(320.0)).max(px(0.0)));
    div()
        .absolute()
        .left(left)
        .top(top)
        .h(px(HEIGHT))
        .max_w(px(480.0))
        .px(px(8.0))
        .flex()
        .items_center()
        .rounded(px(hud::RADIUS))
        .bg(rgba(hud::BG))
        .text_size(px(12.0))
        .text_color(rgb(hud::TEXT))
        .whitespace_nowrap()
        .overflow_hidden()
        .child(parts.join(" · "))
}

/// 截图物理像素矩形 → 本屏窗口内逻辑像素边界。
pub(super) fn local(rect: Rect, region: Rect, scale: f32) -> Bounds<Pixels> {
    Bounds::new(
        point(
            px((rect.x as f32 - region.x as f32) / scale),
            px((rect.y as f32 - region.y as f32) / scale),
        ),
        size(px(rect.width as f32 / scale), px(rect.height as f32 / scale)),
    )
}

/// 把显示器工作区换算到截图窗口内的逻辑坐标。窗口可能伸出工作区（如 macOS 的菜单栏或 Dock），
/// 冻结画面仍铺满整个窗口，可点击的工具栏只使用两者相交的范围。
fn toolbar_viewport(
    viewport: Bounds<Pixels>,
    window_origin: Point<Pixels>,
    work_area: Bounds<Pixels>,
) -> Bounds<Pixels> {
    let origin = work_area.origin - window_origin;
    let left = origin.x.max(viewport.origin.x);
    let top = origin.y.max(viewport.origin.y);
    let right = (origin.x + work_area.size.width).min(viewport.right());
    let bottom = (origin.y + work_area.size.height).min(viewport.bottom());
    if right <= left || bottom <= top {
        return viewport;
    }
    Bounds::new(point(left, top), size(right - left, bottom - top))
}

/// 优先放在选区下方，再翻到上方，最后贴近选区的内侧底边。拖动后按可见范围约束位置。
fn toolbar_bounds(
    selection: Bounds<Pixels>,
    viewport: Bounds<Pixels>,
    dimensions: Size<Pixels>,
    offset: Point<Pixels>,
) -> Bounds<Pixels> {
    let gap = px(6.0);
    let margin = px(8.0);
    let width = dimensions.width.min((viewport.size.width - margin * 2.0).max(px(0.0)));
    let min_x = viewport.origin.x + margin;
    let min_y = viewport.origin.y + margin;
    let max_x = (viewport.right() - margin - width).max(min_x);
    let max_y = (viewport.bottom() - margin - dimensions.height).max(min_y);
    let below = selection.bottom() + gap;
    let above = selection.origin.y - gap - dimensions.height;
    let top = if below <= max_y {
        below
    } else if above >= min_y {
        above
    } else {
        selection.bottom().min(viewport.bottom()) - margin - dimensions.height
    };
    let left = (selection.right() - width).max(min_x).min(max_x);
    let top = top.max(min_y).min(max_y);
    let left = (left + offset.x).max(min_x).min(max_x);
    let top = (top + offset.y).max(min_y).min(max_y);
    Bounds::new(point(left, top), size(width, dimensions.height))
}

struct ToolbarRows {
    split: bool,
    wrap_tools: bool,
    tools_width: Pixels,
    tools_height: Pixels,
    exports_width: Pixels,
}

impl ToolbarRows {
    fn width(&self) -> Pixels {
        self.tools_width.max(self.exports_width)
    }

    fn height(&self) -> Pixels {
        self.tools_height + if self.split { px(annotate::ROW_HEIGHT + 6.0) } else { px(0.0) }
    }
}

/// 常用宽度保留一行，窄屏先把导出按钮分到单独一行，再按需要将标注工具排成两行。
fn toolbar_rows(available: Pixels, grouped: bool, exports: usize) -> ToolbarRows {
    let tools = px(if grouped { 650.0 } else { 900.0 });
    // 按钮 30、间隔 2、胶囊内边距与边框 12。合并时另有分隔线，但只需一套胶囊边框。
    let exports_width = px(10.0 + 32.0 * exports as f32);
    let inline = tools + exports_width + px(3.0);
    let split = inline > available;
    // 520px 足以把最长的工具行排成两行，且分组按钮都能留在第一行。
    let wrap_tools = split && available >= px(520.0) && tools > available;
    ToolbarRows {
        split,
        wrap_tools,
        tools_width: if wrap_tools { available } else if split { tools } else { inline },
        tools_height: px(if wrap_tools { 74.0 } else { annotate::ROW_HEIGHT }),
        exports_width: if split { exports_width } else { px(0.0) },
    }
}

fn toolbar_popover_up(viewport: Bounds<Pixels>, row_top: Pixels, row_height: Pixels) -> bool {
    let below = viewport.bottom() - row_top - row_height;
    let above = row_top - viewport.origin.y;
    // 两边都放不下时选空间较多的一边。
    below < px(150.0) && above > below
}

pub(super) fn shade(bounds: Bounds<Pixels>, mask: u32) -> Div {
    div()
        .absolute()
        .left(bounds.origin.x)
        .top(bounds.origin.y)
        .w(bounds.size.width)
        .h(bounds.size.height)
        .bg(rgba(mask))
}

/// 导出动作按钮（取消、贴图、保存、复制），在工具行末尾。
pub(super) fn export_button(
    id: &'static str,
    icon: &'static [u8],
    label: String,
    primary: bool,
    action: fn(&mut App, isize),
) -> AnyElement {
    let button = if primary {
        // 主操作（复制）：蓝底白色图标。
        div()
            .id(id)
            .size(px(30.0))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(6.0))
            .bg(rgb(0x2563eb))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(0x1d4ed8)))
            .child(annotate::icon(icon, 0xffffff))
            .tooltip(move |_, cx| cx.new(|_| annotate::Tooltip(label.clone().into())).into())
    } else {
        annotate::icon_button(id, icon, label, false, false)
    };
    button
        .on_click(move |_, window, cx| action(cx, crate::native::hwnd(window)))
        .into_any_element()
}

/// 录屏框选时工具栏上方的录制选项：录制方式、格式、帧率、倒计时、光标、声音。
pub(super) fn record_options(
    session: &Entity<Session>,
    p: &snap_core::recording::preferences::Preferences,
    window: Option<bool>,
    text: &dyn Fn(&'static str) -> String,
) -> AnyElement {
    use snap_core::recording::config::OutputFormat;
    let chip = |id: &'static str, label: String, on: bool, change: Box<dyn Fn(&mut snap_core::recording::preferences::Preferences)>| {
        let session = session.clone();
        div()
            .id(id)
            .h(px(24.0))
            .px(px(8.0))
            .flex()
            .items_center()
            .rounded(px(5.0))
            .text_xs()
            .cursor_pointer()
            .text_color(rgb(if on { annotate::active_fg() } else { annotate::muted() }))
            .bg(rgb(if on { annotate::active_bg() } else { annotate::surface() }))
            .hover(|s| s.text_color(rgb(annotate::text())))
            .child(label)
            .on_click(move |_, _, cx| set_record(&session, cx, |p| change(p)))
            .into_any_element()
    };
    let gif = p.recording_format() == OutputFormat::Gif;
    // 美化录制一律录 MP4，导出时再选格式，录制前不显示格式。
    let polish_on = snap_core::recording::cursor_sampler::supported() && p.polish;
    let fps = if gif { vec![10, 20] } else { crate::recording::MP4_FRAME_RATES.to_vec() };
    let high_fps_available = gif || crate::recording::high_fps_available();
    // 选过 120 但现在没有高刷屏：录制会按 60 进行，选中状态也显示 60。
    let current_fps = match p.fps() {
        snap_core::recording::refresh::HIGH_FPS if !high_fps_available => 60,
        fps => fps,
    };
    let mut row = div()
        .h(px(annotate::OPTIONS_HEIGHT))
        .px(px(8.0))
        .flex()
        .items_center()
        .gap(px(4.0))
        .rounded(px(8.0))
        .bg(rgb(annotate::surface()))
        .border_1()
        .border_color(rgb(annotate::border()))
        .children(window.map(|on| {
            // 选区正好是吸附到的窗口：可改为录制整个窗口（跟随窗口移动）。
            let session = session.clone();
            div()
                .id("rec-window")
                .h(px(24.0))
                .px(px(8.0))
                .flex()
                .items_center()
                .rounded(px(5.0))
                .text_xs()
                .cursor_pointer()
                .text_color(rgb(if on { annotate::active_fg() } else { annotate::muted() }))
                .bg(rgb(if on { annotate::active_bg() } else { annotate::surface() }))
                .hover(|s| s.text_color(rgb(annotate::text())))
                .child(text("整个窗口"))
                .on_click(move |_, _, cx| {
                    session.update(cx, |s, cx| {
                        s.record_window = !s.record_window;
                        cx.notify();
                    })
                })
        }))
        .children(window.map(|_| annotate::divider()));
    // 录制方式：录后编辑（美化录制，默认）或直接保存。录后编辑只支持显示器 / 区域录制：
    // 录整个窗口或平台不支持时总是直接保存。
    let polish_supported = snap_core::recording::cursor_sampler::supported();
    let polish_available = polish_supported && window != Some(true);
    let polish = polish_available && p.polish;
    if polish_available {
        row = row
            .child(chip("rec-mode-edit", text("录后编辑"), polish, Box::new(|p| p.polish = true)))
            .child(chip("rec-mode-direct", text("直接保存"), !polish, Box::new(|p| p.polish = false)))
            .child(annotate::divider());
    } else if polish_supported {
        row = row
            .child(div().px(px(6.0)).text_xs().text_color(rgb(annotate::muted())).child(text("整个窗口仅支持直接保存")))
            .child(annotate::divider());
    }
    if !polish_on {
        row = row
            .child(chip("rec-mp4", "MP4".into(), !gif, Box::new(|p| p.format = OutputFormat::Mp4)))
            .child(chip("rec-gif", "GIF".into(), gif, Box::new(|p| p.format = OutputFormat::Gif)))
            .child(annotate::divider());
    }
    for (index, value) in fps.into_iter().enumerate() {
        let id = ["rec-fps-low", "rec-fps-high", "rec-fps-max"][index.min(2)];
        // 高刷帧率总显示；没有高刷显示器时置灰、不能点，悬停说明原因。
        if value == snap_core::recording::refresh::HIGH_FPS && !high_fps_available {
            let tip = text(crate::recording::HIGH_FPS_UNAVAILABLE);
            row = row.child(
                div()
                    .id(id)
                    .h(px(24.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .rounded(px(5.0))
                    .text_xs()
                    .opacity(0.4)
                    .text_color(rgb(annotate::muted()))
                    .child(format!("{value} FPS"))
                    .tooltip(move |_, cx| cx.new(|_| annotate::Tooltip(tip.clone().into())).into()),
            );
            continue;
        }
        row = row.child(chip(id, format!("{value} FPS"), current_fps == value, Box::new(move |p| {
            if p.recording_format() == OutputFormat::Gif { p.gif_fps = value } else { p.mp4_fps = value }
        })));
    }
    row = row.child(annotate::divider());
    for (id, seconds) in [("rec-countdown-0", 0u8), ("rec-countdown-3", 3), ("rec-countdown-5", 5)] {
        let label = if seconds == 0 { text("立即开始") } else { format!("{seconds}s") };
        row = row.child(chip(id, label, p.countdown == seconds, Box::new(move |p| p.countdown = seconds)));
    }
    // 录后编辑时光标在编辑窗口里重画，录制本身不带；键鼠特效也只在编辑窗口里添加。
    if !polish {
        let cursor = p.capture_cursor;
        row = row
            .child(annotate::divider())
            .child(chip("rec-cursor", text("鼠标指针"), cursor, Box::new(move |p| p.capture_cursor = !cursor)));
    }
    if p.audio_supported() {
        let (system, mic) = (p.system_audio, p.microphone);
        row = row
            .child(annotate::divider())
            .child(chip("rec-system-audio", text("系统声音"), system, Box::new(move |p| p.system_audio = !system)))
            .child(chip("rec-microphone", text("麦克风"), mic, Box::new(move |p| p.microphone = !mic)));
    }
    row.into_any_element()
}

impl Render for Overlay {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.focused {
            window.focus(&self.focus, cx);
            self.focused = true;
        }
        let viewport = window.viewport_size();
        let view = cx.entity();
        let session = self.session.clone();
        let s = session.read(cx);
        let region = s.region(self.index);
        let scale = s.displays[self.index].scale as f32;
        let (selection, hover, dragging) = (s.selection, s.hover, s.drag.is_some());
        let mut root = div()
            .id("capture-overlay")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .overflow_hidden()
            .cursor_crosshair()
            .on_key_down(cx.listener(Self::key))
            .on_key_up(cx.listener(Self::key_up))
            .on_modifiers_changed(cx.listener(Self::modifiers))
            .on_scroll(cx.listener(Self::wheel))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::press))
            .on_mouse_move(cx.listener(Self::motion))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::release))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::right_click))
            .child(img(self.frame.clone()).absolute().size_full().object_fit(ObjectFit::Fill));

        let full = Bounds::new(point(px(0.0), px(0.0)), viewport);
        // F5 截取当前界面时不画遮罩（完全透明），见 `Session::unmasked`。
        let mask = if s.unmasked { 0 } else { MASK };
        let visible = selection.and_then(|rect| selection::intersect(rect, region));
        match visible.map(|rect| local(rect, region, scale)) {
            None => root = root.child(shade(full, mask)),
            Some(b) => {
                let (left, top) = (b.origin.x, b.origin.y);
                let (right, bottom) = (b.origin.x + b.size.width, b.origin.y + b.size.height);
                root = root
                    .child(shade(Bounds::new(point(px(0.0), px(0.0)), size(viewport.width, top)), mask))
                    .child(shade(Bounds::new(point(px(0.0), bottom), size(viewport.width, viewport.height - bottom)), mask))
                    .child(shade(Bounds::new(point(px(0.0), top), size(left, b.size.height)), mask))
                    .child(shade(Bounds::new(point(right, top), size(viewport.width - right, b.size.height)), mask));
            }
        }

        let to_local = move |x: f64, y: f64| {
            point(px((x as f32 - region.x as f32) / scale), px((y as f32 - region.y as f32) / scale))
        };
        // 不规则选区：外接矩形内、形状外同样遮住，并描出形状边线。
        if let (Some(rect), Some(shape)) = (selection.filter(|_| visible.is_some()), s.active_shape()) {
            match shape {
                Shape::Polygon(points) => {
                    let b = local(rect, region, scale);
                    let corners = [
                        b.origin,
                        point(b.origin.x + b.size.width, b.origin.y),
                        point(b.origin.x + b.size.width, b.origin.y + b.size.height),
                        point(b.origin.x, b.origin.y + b.size.height),
                    ];
                    let outline: Vec<Point<Pixels>> = points.iter().map(|&(x, y)| to_local(x, y)).collect();
                    root = root.child(
                        canvas(
                            |_, _, _| (),
                            move |_, _, window, _| {
                                let mut fill = PathBuilder::fill().with_style(PathStyle::Fill(FillOptions::even_odd()));
                                fill.add_polygon(&corners, true);
                                fill.add_polygon(&outline, true);
                                if let Ok(path) = fill.build() {
                                    window.paint_path(path, rgba(mask));
                                }
                                let mut line = PathBuilder::stroke(px(1.5));
                                line.add_polygon(&outline, true);
                                if let Ok(path) = line.build() {
                                    window.paint_path(path, rgb(ACCENT));
                                }
                            },
                        )
                        .absolute()
                        .size_full(),
                    );
                }
                Shape::Rects(rects) => {
                    // 按各矩形的边把外接矩形切成网格，没被任何矩形覆盖的格子遮住。
                    let edges = |pick: fn(&Rect) -> (u32, u32), lo: u32, hi: u32| {
                        let mut v: Vec<u32> = rects.iter().flat_map(|r| { let (a, b) = pick(r); [a, b] }).collect();
                        v.extend([lo, hi]);
                        v.retain(|x| (lo..=hi).contains(x));
                        v.sort_unstable();
                        v.dedup();
                        v
                    };
                    let xs = edges(|r| (r.x, r.x + r.width), rect.x, rect.x + rect.width);
                    let ys = edges(|r| (r.y, r.y + r.height), rect.y, rect.y + rect.height);
                    for row in ys.windows(2) {
                        for col in xs.windows(2) {
                            let cx0 = f64::from(col[0] + col[1]) / 2.0;
                            let cy0 = f64::from(row[0] + row[1]) / 2.0;
                            if !shape.contains(cx0, cy0) {
                                let cell = Rect { x: col[0], y: row[0], width: col[1] - col[0], height: row[1] - row[0] };
                                if let Some(cell) = selection::intersect(cell, region) {
                                    root = root.child(shade(local(cell, region, scale), mask));
                                }
                            }
                        }
                    }
                    for r in rects {
                        if let Some(r) = selection::intersect(*r, region) {
                            let b = local(r, region, scale);
                            root = root.child(
                                div()
                                    .absolute()
                                    .left(b.origin.x)
                                    .top(b.origin.y)
                                    .w(b.size.width)
                                    .h(b.size.height)
                                    .border_1()
                                    .border_color(rgb(ACCENT)),
                            );
                        }
                    }
                }
            }
        }
        // 正在画的自由轨迹 / 折线（含跟随光标的最后一段与顶点）。
        if selection.is_none() && !s.trace.is_empty() {
            let polyline = s.shape_mode == ShapeMode::Polyline;
            let vertices: Vec<Point<Pixels>> = s.trace.iter().map(|&(x, y)| to_local(x, y)).collect();
            let mut line = vertices.clone();
            if let Some((x, y)) = s.trace_cursor.filter(|_| polyline) {
                line.push(to_local(x, y));
            }
            root = root.child(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        if line.len() < 2 {
                            return;
                        }
                        let mut path = PathBuilder::stroke(px(2.0));
                        path.add_polygon(&line, false);
                        if let Ok(path) = path.build() {
                            window.paint_path(path, rgb(ACCENT));
                        }
                    },
                )
                .absolute()
                .size_full(),
            );
            if polyline {
                for (i, v) in vertices.iter().enumerate() {
                    let size_px = if i == 0 { 10.0 } else { 7.0 };
                    root = root.child(
                        div()
                            .absolute()
                            .left(v.x - px(size_px / 2.0))
                            .top(v.y - px(size_px / 2.0))
                            .size(px(size_px))
                            .rounded_full()
                            .border_1()
                            .border_color(rgb(ACCENT))
                            .bg(rgb(0xffffff)),
                    );
                }
            }
        }
        // 多窗口截图：拖动中的区域预览。
        if let Some(rect) = s.adding.and_then(|rect| selection::intersect(rect, region)) {
            let b = local(rect, region, scale);
            root = root.child(
                div()
                    .absolute()
                    .left(b.origin.x)
                    .top(b.origin.y)
                    .w(b.size.width)
                    .h(b.size.height)
                    .border_2()
                    .border_color(rgb(ACCENT)),
            );
        }

        if s.hovering() && s.adding.is_none() {
            if let Some(rect) = hover.and_then(|rect| selection::intersect(rect, region)) {
                let b = local(rect, region, scale);
                root = root.child(
                    div()
                        .absolute()
                        .left(b.origin.x)
                        .top(b.origin.y)
                        .w(b.size.width)
                        .h(b.size.height)
                        .border_2()
                        .border_color(rgb(ACCENT)),
                );
                if !dragging && !s.peek {
                    root = root.child(level_label(s, b, viewport));
                }
            }
        }

        // 左上角模式条：截图历史上一张 / 下一张（录屏框选时不显示），只画在光标所在屏。
        // 选区压到模式条时不画（与 Snow Shot 一致），快捷键照常可用；按住 Space 时也不画。
        let active = s.picker.at.map_or(0, |(owner, _, _)| owner);
        if active == self.index && !dragging && !s.peek {
            if selection.is_none() {
                root = root.child(capture_tip(s));
            }
            if !visible.is_some_and(|rect| covers_mode_bar(local(rect, region, scale))) {
                root = root.child(mode_bar(s, history::position(cx), history::has_entries(cx)));
            }
        }
                // 取色放大镜画在最上层（工具栏之后追加），光标在本屏时才显示。
        let picker = s.picker;
        let loupe = picker.at.filter(|(owner, _, _)| *owner == self.index && s.picking() && !s.peek).map(|(_, x, y)| {
            let pointer = (
                (x as f32 + 0.5 - region.x as f32) / scale,
                (y as f32 + 0.5 - region.y as f32) / scale,
            );
            let origin = selection.map_or((0, 0), |r| (r.x, r.y));
            let text = |key: &'static str| s.text(key);
            magnifier::element(
                &s.image,
                &picker,
                (x, y),
                pointer,
                (f32::from(viewport.width), f32::from(viewport.height)),
                origin,
                &text,
            )
        });
        let Some(rect) = selection.filter(|_| visible.is_some()) else {
            return root.children(loupe);
        };
        let b = local(rect, region, scale);
        // 标注预览：底层与草稿图层都在截图物理像素坐标中，按本屏缩放换算后叠在冻结画面上。
        for layer in [s.layers.base(), s.layers.draft()].into_iter().flatten() {
            let lb = local(
                Rect { x: layer.x.max(0) as u32, y: layer.y.max(0) as u32, width: layer.width, height: layer.height },
                region,
                scale,
            );
            root = root.child(
                img(layer.image.clone())
                    .absolute()
                    .left(lb.origin.x)
                    .top(lb.origin.y)
                    .w(lb.size.width)
                    .h(lb.size.height)
                    .object_fit(ObjectFit::Fill),
            );
        }
        let map = |p: ImagePoint| {
            point(
                px((p.x as f32 - region.x as f32) / scale),
                px((p.y as f32 - region.y as f32) / scale),
            )
        };
        root = root.children(annotate::selection_overlay(&s.editor, &map));
        if s.active_shape().is_none() {
            root = root.child(
                div()
                    .absolute()
                    .left(b.origin.x)
                    .top(b.origin.y)
                    .w(b.size.width)
                    .h(b.size.height)
                    .border_1()
                    .border_color(rgb(ACCENT)),
            );
        }
        // 位置与尺寸条替代尺寸标签；这里只构建，等工具栏定好位置后再放（避开选区与工具栏），
        // 并且最后加入，画在选区手柄之上。
        let panel_size = size_panel_size(s.sizing.presets.len());
        let mut panel = s
            .size_editor
            .as_ref()
            .filter(|editor| editor.owner == self.index)
            .map(|editor| size_panel(s, editor, panel_size, &view, window));
        if panel.is_none() && !s.peek {
            // 尺寸标签：px 与导出图片一致，dp 按显示器缩放换算；单击打开位置与尺寸条。顶部放不下时放进选区内。
            let label_top = if b.origin.y >= px(30.0) { b.origin.y - px(28.0) } else { b.origin.y + px(6.0) };
            let mut label = div()
                .id("capture-size-label")
                .absolute()
                .left(b.origin.x)
                .top(label_top)
                .h(px(22.0))
                .px(px(8.0))
                .flex()
                .items_center()
                .rounded(px(hud::RADIUS))
                .bg(rgba(hud::BG))
                .text_size(px(12.0))
                .text_color(rgb(hud::TEXT))
                .whitespace_nowrap()
                .child(size_label(s, rect));
            if !s.selection_locked() && !s.busy {
                let tip = s.text("输入位置和尺寸");
                label = label
                    .cursor_pointer()
                    .hover(|label| label.bg(rgba(hud::HOVER)))
                    .tooltip(move |_, cx| cx.new(|_| annotate::Tooltip(tip.clone().into())).into())
                    // 标签可能在选区内：按下不能冒泡成移动选区。
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(window.listener_for(&view, |this: &mut Self, _: &ClickEvent, window, cx| {
                        this.open_size_editor(window, cx)
                    }));
            }
            root = root.child(label);
        }
        if !s.selection_locked() {
            for handle in Handle::ALL {
                let (x, y) = selection::handle_point(rect, handle);
                let center = point(
                    px((x as f32 - region.x as f32) / scale),
                    px((y as f32 - region.y as f32) / scale),
                );
                root = root.child(
                    div()
                        .absolute()
                        .left(center.x - px(HANDLE_SIZE / 2.0))
                        .top(center.y - px(HANDLE_SIZE / 2.0))
                        .size(px(HANDLE_SIZE))
                        .bg(rgb(0xffffff))
                        .border_1()
                        .border_color(rgb(ACCENT)),
                );
            }
        }
        // 文字输入框：放在文字起点，宽度随内容增长，到选区右边缘（最终排版的换行宽度）为止。
        if let (Some(text), Some((owner, id, state))) = (s.editor.text.as_ref(), s.text_input.as_ref()) {
            if *owner == self.index && *id == text.id {
                let at = map(text.shape.start);
                let crop = s.editor.crop;
                let available = (crop.x + crop.width - text.shape.start.x).min(2048.0) as f32 / scale;
                let font = text.shape.font_size.unwrap_or(24.0) as f32 / scale;
                let width = annotate::text_input_width(&state.read(cx).value(), font, available);
                let (color, background) = annotate::text_input_colors(&text.shape);
                root = root.child(
                    div()
                        .absolute()
                        .left(at.x)
                        .top(at.y)
                        .w(px(width))
                        .border_1()
                        .border_dashed()
                        .border_color(rgb(ACCENT))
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
        }
        // 工具栏只画在选区右下角所在的屏幕上；下方放不下时放到选区上方，再不行贴着底边放在内侧。
        let corner = (i64::from(rect.x + rect.width) - 1, i64::from(rect.y + rect.height) - 1);
        if dragging || s.peek || !selection::contains(region, corner) {
            if let Some(panel) = panel.take() {
                let origin = size_panel_origin(b, viewport, panel_size, None);
                root = root.child(panel.left(origin.x).top(origin.y));
            }
            return root.children(loupe);
        }
        let text = |key: &'static str| s.text(key);
        let grouped = !annotate::expanded();
        let visible_area = window.display(cx).map_or(full, |display| {
            toolbar_viewport(full, window.bounds().origin, display.visible_bounds())
        });
        let trailing = if s.recording {
            vec![
                export_button("capture-cancel", annotate::icons::CLOSE, s.text("取消"), false, |cx, _| cancel(cx)),
                export_button("capture-record-start", annotate::icons::VIDEO, s.text("开始录屏"), true, record),
            ]
        } else {
            // 顺序：重新框选、全屏、滚动截图、录屏 | 贴图、截图翻译、识别文字、二维码 / 条形码、保存、复制（主色）、取消。
            // 回放中的画面不是现场，不能开始滚动截图或录屏。
            let replaying = history::position(cx).is_some();
            let mut actions = vec![
                export_button("capture-reselect", annotate::icons::RESELECT, s.text("清空标注并重新框选"), false, reselect),
                export_button("capture-fullscreen", annotate::icons::MONITOR, s.text("选择整个屏幕 Ctrl/⌘+A"), false, select_screen),
            ];
            if !replaying && !s.selection_locked() && live_source(s).is_some() {
                actions.push(export_button("capture-mirror", annotate::icons::PICTURE_IN_PICTURE, s.text("画中画"), false, |cx, _| mirror_pin(cx)));
            }
            if !replaying {
                actions.push(export_button("capture-scroll", annotate::icons::SCROLL, s.text("滚动截图：框选正文后慢慢滚动"), false, scroll));
                actions.push(export_button("capture-record", annotate::icons::VIDEO, s.text("切换到录屏"), false, |cx, _| enter_recording(cx)));
            }
            actions.extend([
                export_button("capture-pin", annotate::icons::PIN, s.text("贴图 Ctrl/⌘+P"), false, |cx, _| pin(cx)),
                export_button("capture-translate", annotate::icons::TRANSLATE_TEXT, s.text("翻译"), false, |cx, _| translate(cx)),
                export_button("capture-ocr", annotate::icons::SCAN_CHINESE, s.text("识别文字"), false, |cx, _| recognize(cx, RecognitionMode::Ocr)),
                export_button("capture-qr", annotate::icons::QR_CODE, s.text("识别二维码 / 条形码"), false, |cx, _| recognize(cx, RecognitionMode::Qr)),
                // 按住 Shift 单击为快速保存（与 Snipaste、PixPin 一致）。
                annotate::icon_button("capture-save", annotate::icons::SAVE, s.text("保存图片 Ctrl/⌘+S · 快速保存 Shift+单击 或 Ctrl/⌘+Shift+S"), false, false)
                    .on_click(|event: &ClickEvent, _, cx| if event.modifiers().shift { quick_save(cx) } else { save(cx) })
                    .into_any_element(),
                export_button("capture-copy", annotate::icons::COPY, s.text("复制图片 Enter"), true, copy),
                export_button("capture-cancel", annotate::icons::CLOSE, s.text("取消截图"), false, |cx, _| cancel(cx)),
            ]);
            actions
        };
        let available = (visible_area.size.width - px(16.0)).max(px(0.0));
        let rows = toolbar_rows(available, grouped, trailing.len());
        let show_options = s.annotating && (s.editor.tool != Tool::Edit || s.editor.selected.is_some());
        let options_width = if show_options { px(annotate::options_width(&s.editor)) } else { px(0.0) };
        let record_width = if s.recording { px(900.0) } else { px(0.0) };
        let record_height = if s.recording { px(annotate::OPTIONS_HEIGHT + 6.0) } else { px(0.0) };
        let support_height = px(annotate::OPTIONS_HEIGHT + 6.0);
        let status_height = px(56.0);
        let status_rows = u8::from(s.editor.error.is_some()) + u8::from(s.notice.is_some());
        // 提示支持多行。预留上限和行间距，避免长错误把按钮或提示挤出工作区。
        let height = record_height + rows.height()
            + if show_options { support_height } else { px(0.0) }
            + (status_height + px(6.0)) * f32::from(status_rows);
        let dimensions = size(rows.width().max(record_width).max(options_width), height);
        let base = toolbar_bounds(b, visible_area, dimensions, point(px(0.0), px(0.0)));
        let area = toolbar_bounds(b, visible_area, dimensions, point(px(s.toolbar_offset.0), px(s.toolbar_offset.1)));
        let offset = area.origin - base.origin;
        // 分组按钮与色板位于不同的行，各自按对应行到屏幕边缘的距离选择弹出方向。
        let tools_top = area.origin.y + record_height;
        let options_top = tools_top + rows.height() + px(6.0);
        let props = ToolbarProps {
            editor: &s.editor,
            active: s.annotating,
            disabled: s.busy,
            compact: false,
            grouped,
            collapsible: true,
            popover_up: toolbar_popover_up(visible_area, tools_top, px(annotate::ROW_HEIGHT)),
            can_pick: true,
            text: &text,
        };
        let host = annotate::Host { view: &view, window, dispatch: Self::action };
        let grip = annotate::icon_button("capture-grip", annotate::icons::GRIP, s.text("拖动工具栏；双击恢复位置"), false, false)
            .w(px(20.0))
            .cursor_grab()
            .on_mouse_down(MouseButton::Left, window.listener_for(&view, move |this: &mut Self, event: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                this.session.update(cx, |s, _| {
                    if event.click_count >= 2 {
                        s.toolbar_offset = (0.0, 0.0);
                        s.toolbar_drag = None;
                    } else {
                        s.toolbar_drag = Some((event.position, (f32::from(offset.x), f32::from(offset.y))));
                    }
                });
                cx.notify();
            }));
        let leading = vec![
            grip.into_any_element(),
            annotate::icon_button("capture-select", annotate::icons::MOVE, s.text("调整选区"), !s.annotating, false)
                .on_click(window.listener_for(&view, Self::select_mode))
                .into_any_element(),
            annotate::divider().into_any_element(),
        ];
        let (inline, exports) = if rows.split {
            (Vec::new(), Some(annotate::toolbar_strip().children(trailing)))
        } else {
            (trailing, None)
        };
        let tools = annotate::tool_row(&props, leading, inline, &host);
        let tools = if rows.wrap_tools {
            tools
                .w(available)
                .h(rows.tools_height)
                .py(px(5.0))
                .flex_wrap()
        } else {
            tools
        };
        let options_props = ToolbarProps {
            popover_up: toolbar_popover_up(visible_area, options_top, px(annotate::OPTIONS_HEIGHT)),
            ..props
        };
        let options = annotate::options_row(&options_props, &host);
        let window_choice = s.selected_window().map(|_| s.record_window);
        let record_row = s.recording.then(|| record_options(&self.session, &s.record, window_choice, &text));
        // 极窄的工作区可横向滚动单行；行间和短行旁的空白仍把点击交还给浮层。
        let row = |id: &'static str, element: AnyElement, width: Pixels| {
            let row = div()
                .id(id)
                .flex()
                .flex_none()
                .cursor_default()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .child(div().flex_none().child(element));
            if width > available {
                row.w(available).overflow_x_scroll()
            } else {
                row
            }
        };
        let status = |id: &'static str, content: Div| {
            row(
                id,
                content
                    .id("message")
                    .max_w(available.min(px(640.0)))
                    .max_h(status_height)
                    .overflow_y_scroll()
                    .into_any_element(),
                px(0.0),
            )
        };
        let mut toolbar = div()
            .id("capture-toolbar")
            .absolute()
            .top(area.origin.y)
            .flex()
            .flex_col()
            .items_end()
            .gap(px(6.0))
            .children(record_row.map(|r| row("capture-record-options", r, record_width)))
            .child(row("capture-tools", tools.into_any_element(), rows.tools_width))
            .children(exports.map(|r| row("capture-exports", r.into_any_element(), rows.exports_width)))
            .children(options.map(|r| row("capture-style-options", r.into_any_element(), options_width)))
            .children(s.editor.error.clone().map(|e| status("capture-error", annotate::error_row(e))))
            .children(s.notice.clone().map(|n| status("capture-notice", annotate::notice_row(n))));
        // 选区放不下工具栏、它被放进选区里时，画图或拖动图形经过它也要看得见：按住期间淡出。
        if s.editor.pressing() {
            toolbar = toolbar.opacity(0.12);
        }
        // 右对齐到选区右边；选区太靠左时从左起排。滚动行按工作区宽度右对齐。
        toolbar = if area.size.width < dimensions.width || base.origin.x > visible_area.origin.x + px(8.0) {
            toolbar.right(viewport.width - area.right())
        } else {
            toolbar.left(area.origin.x).items_start()
        };
        root = root.child(toolbar);
        if let Some(panel) = panel {
            let origin = size_panel_origin(b, viewport, panel_size, Some(area));
            root = root.child(panel.left(origin.x).top(origin.y));
        }
        root.children(loupe)
    }
}

#[cfg(test)]
mod tests {
    use super::{toolbar_bounds, toolbar_popover_up, toolbar_rows, toolbar_viewport};
    use gpui_kit::{Bounds, point, px, size};

    #[test]
    fn toolbar_fits_inside_fullscreen_selection_when_window_exceeds_work_area() {
        // 报告中的 2940 × 1912 物理像素全屏选区，按 2x 换算到浮层逻辑坐标。
        let overlay = Bounds::new(point(px(0.0), px(0.0)), size(px(1470.0), px(956.0)));
        // 验证机上的工作区避开菜单栏与 Dock，窗口可能被系统挪到菜单栏下方。
        let work_area = Bounds::new(point(px(0.0), px(33.0)), size(px(1470.0), px(843.0)));
        for window_y in [0.0, 33.0] {
            let visible = toolbar_viewport(overlay, point(px(0.0), px(window_y)), work_area);
            let rows = toolbar_rows(visible.size.width - px(16.0), true, 12);
            assert!(!rows.split);
            let dimensions = size(rows.width(), rows.height());
            let area = toolbar_bounds(overlay, visible, dimensions, point(px(0.0), px(0.0)));
            assert_eq!(area.right(), px(1462.0));
            assert_eq!(area.bottom() + px(window_y), px(868.0));
        }
    }

    #[test]
    fn toolbar_flips_at_work_area_edge_and_clamps_dragging() {
        // 第二屏工作区在全局坐标中位于主屏左侧，下方预留了系统区域。
        let overlay = Bounds::new(point(px(0.0), px(0.0)), size(px(1280.0), px(800.0)));
        let work_area = Bounds::new(point(px(-1280.0), px(24.0)), size(px(1280.0), px(728.0)));
        let visible = toolbar_viewport(overlay, point(px(-1280.0), px(0.0)), work_area);
        assert_eq!(visible.origin, point(px(0.0), px(24.0)));
        let dimensions = size(px(1040.0), px(82.0));
        let high = Bounds::new(point(px(400.0), px(90.0)), size(px(700.0), px(350.0)));
        let low = Bounds::new(point(px(400.0), px(300.0)), size(px(700.0), px(400.0)));
        assert_eq!(toolbar_bounds(high, visible, dimensions, point(px(0.0), px(0.0))).origin.y, px(446.0));
        assert_eq!(toolbar_bounds(low, visible, dimensions, point(px(0.0), px(0.0))).bottom(), px(294.0));
        let dragged_down = toolbar_bounds(low, visible, dimensions, point(px(999.0), px(999.0)));
        assert_eq!(dragged_down.right(), px(1272.0));
        assert_eq!(dragged_down.bottom(), px(744.0));
        let dragged_up = toolbar_bounds(low, visible, dimensions, point(px(-999.0), px(-999.0)));
        assert_eq!(dragged_up.origin, point(px(8.0), px(32.0)));
    }

    #[test]
    fn narrow_work_area_splits_exports_and_keeps_both_rows_on_screen() {
        let visible = Bounds::new(point(px(40.0), px(0.0)), size(px(1024.0), px(768.0)));
        let available = visible.size.width - px(16.0);
        let rows = toolbar_rows(available, false, 12);
        assert!(rows.split);
        assert!(!rows.wrap_tools);
        assert!(rows.tools_width <= available);
        assert!(rows.exports_width <= available);
        assert_eq!(rows.height(), px(86.0));
        let area = toolbar_bounds(visible, visible, size(rows.width(), rows.height()), point(px(0.0), px(0.0)));
        assert!(area.origin.x >= px(48.0));
        assert_eq!(area.right(), px(1056.0));
        assert_eq!(area.bottom(), px(760.0));
    }

    #[test]
    fn narrower_area_wraps_tools_before_falling_back_to_scroll() {
        let wrapped = toolbar_rows(px(600.0), false, 12);
        assert!(wrapped.split && wrapped.wrap_tools);
        assert_eq!(wrapped.tools_width, px(600.0));
        assert_eq!(wrapped.height(), px(120.0));

        let scroll = toolbar_rows(px(500.0), false, 12);
        assert!(scroll.split && !scroll.wrap_tools);
        assert!(scroll.tools_width > px(500.0));
        assert!(scroll.exports_width < px(500.0));
    }

    #[test]
    fn tool_and_style_popovers_use_their_own_row_positions() {
        let visible = Bounds::new(point(px(0.0), px(24.0)), size(px(1024.0), px(768.0)));
        assert!(!toolbar_popover_up(visible, px(580.0), px(40.0)));
        assert!(toolbar_popover_up(visible, px(626.0), px(36.0)));
        assert!(toolbar_popover_up(visible, px(730.0), px(40.0)));
    }
}
