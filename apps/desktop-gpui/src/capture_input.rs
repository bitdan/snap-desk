//! 截图浮层的鼠标、滚轮与键盘处理，以及标注工具栏动作的分发。
use super::*;

impl Overlay {
    pub(super) fn press(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.read(cx).editor.text.is_some() {
            // 点击输入框外完成文字。
            self.commit_text(window, cx);
            return;
        }
        if self.session.read(cx).size_editor.is_some() {
            // 点击尺寸条以外：应用输入并关闭，这次按下不再新建或移动选区。
            self.apply_size_editor(true, window, cx);
            return;
        }
        let p = self.to_image(event.position, cx);
        let point = self.to_point(event.position, cx);
        let tolerance = (HANDLE_HIT * self.scale(cx)).round() as i64;
        let mods = annotate::Mods {
            draw: event.modifiers.alt,
            copy: if cfg!(target_os = "macos") { event.modifiers.platform } else { event.modifiers.control },
            shift: event.modifiers.shift,
        };
        let mut job = None;
        let copy_now = self.session.update(cx, |s, cx| {
            let inside = s.selection.is_some_and(|r| selection::contains(r, p));
            let t = tolerance as f64;
            // 吸管：单击选区内取截图在该处的颜色，不绘制。
            if s.annotating && inside && s.editor.picking {
                let (x, y) = (point.x.floor().max(0.0) as u32, point.y.floor().max(0.0) as u32);
                if let Some(pixel) = s.image.get_pixel_checked(x, y) {
                    job = s.editor.pick([pixel[0], pixel[1], pixel[2]]);
                }
                s.sync();
                cx.notify();
                return false;
            }
            // 标注：选中图形的手柄 → 缩放；标注模式下选区内 → 编辑器（绘制或选中移动）。
            if s.annotating && inside {
                if event.click_count >= 2 {
                    if let Some(i) = s.editor.hit(point, t).filter(|&i| {
                        s.editor.shapes()[i].kind == snap_core::annotations::Kind::Text
                    }) {
                        s.editor.edit_text(i);
                        s.sync();
                        cx.notify();
                        return false;
                    }
                    // 双击弯曲的直线或箭头恢复为直线。
                    if s.editor.straighten_at(point, t) {
                        s.sync();
                        cx.notify();
                        return false;
                    }
                }
                let handle = s.editor.handle_at(point, t);
                // Shift 按在直线或箭头上：拖动线身弯曲（手柄优先）。
                if handle.is_none() && event.modifiers.shift && s.editor.begin_bend(point, t) {
                    s.sync();
                    cx.notify();
                    return false;
                }
                job = s.editor.begin(point, t, handle, mods);
                s.sync();
                cx.notify();
                return false;
            }
            if let Some(handle) = s.editor.handle_at(point, t) {
                job = s.editor.begin(point, t, Some(handle), annotate::Mods::default());
                s.sync();
                cx.notify();
                return false;
            }
            if event.click_count >= 2 && inside {
                return true;
            }
            if !s.recording && s.editor.shapes().is_empty() {
                match s.shape_mode {
                    ShapeMode::Rect => {}
                    ShapeMode::Free => {
                        if inside {
                            return false;
                        }
                        s.selection = None;
                        s.trace = vec![(point.x, point.y)];
                        s.hover = None;
                        s.sync();
                        cx.notify();
                        return false;
                    }
                    ShapeMode::Polyline => {
                        if s.selection.is_some() {
                            if inside {
                                return false;
                            }
                            s.selection = None;
                            s.sync();
                        }
                        let near_start = s
                            .trace
                            .first()
                            .is_some_and(|&(x, y)| (point.x - x).hypot(point.y - y) <= t * 1.5);
                        if s.trace.len() >= 3 && (near_start || event.click_count >= 2) {
                            s.closed = s.close_trace();
                        } else if event.click_count < 2 || s.trace.is_empty() {
                            s.trace.push((point.x, point.y));
                            s.trace_cursor = Some((point.x, point.y));
                        }
                        s.hover = None;
                        cx.notify();
                        return false;
                    }
                    ShapeMode::Windows => {
                        s.drag = Some(Drag::Add { anchor: p, moved: false });
                        s.adding = None;
                        cx.notify();
                        return false;
                    }
                }
            }
            if s.selection_locked() {
                // 已有标注：选区固定，单击只取消选中。
                s.editor.select(None);
                cx.notify();
                return false;
            }
            // 新建选区可跨屏：限制在整张虚拟桌面截图内，拖到其他屏时由该屏浮层继续显示。
            let area = s.area();
            s.drag = Some(match s.selection {
                Some(rect) => match selection::handle_at(rect, p, tolerance) {
                    Some(handle) => Drag::Resize { anchor: p, start: rect, handle },
                    None if selection::contains(rect, p) => Drag::Move { anchor: p, start: rect },
                    None => Drag::Create { anchor: p, moved: false, area },
                },
                None => Drag::Create { anchor: p, moved: false, area },
            });
            cx.notify();
            false
        });
        self.run(job, cx);
        self.after_edit(window, cx);
        if copy_now {
            copy(cx, crate::native::hwnd(window));
        }
    }

    pub(super) fn motion(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        // 拖动工具栏把手：只移动工具栏，不影响选区与标注。
        let dragging_toolbar = self.session.update(cx, |s, cx| {
            let Some((start, origin)) = s.toolbar_drag else {
                return false;
            };
            if event.pressed_button != Some(MouseButton::Left) {
                s.toolbar_drag = None;
                return false;
            }
            let delta = event.position - start;
            s.toolbar_offset = (origin.0 + f32::from(delta.x), origin.1 + f32::from(delta.y));
            cx.notify();
            true
        });
        if dragging_toolbar {
            return;
        }
        let p = self.to_image(event.position, cx);
        let point = self.to_point(event.position, cx);
        let index = self.index;
        self.session.update(cx, |s, cx| {
            let pixel = (
                (point.x.floor().max(0.0) as u32).min(s.image.width().saturating_sub(1)),
                (point.y.floor().max(0.0) as u32).min(s.image.height().saturating_sub(1)),
            );
            let at = Some((index, pixel.0, pixel.1));
            if s.picker.at != at {
                // 换屏时模式条跟随光标所在屏重画。
                let moved_screen = s.picker.at.map(|(owner, _, _)| owner) != Some(index);
                s.picker.at = at;
                s.picker.copied = false;
                if s.picking() || moved_screen {
                    cx.notify();
                }
            }
        });
        let mut probe_at = None;
        let edited = self.session.update(cx, |s, cx| {
            let pressed = event.pressed_button == Some(MouseButton::Left);
            if pressed && s.drag.is_none() && s.editor.draft.is_some() {
                s.editor.drag(point, event.modifiers.shift);
                s.layers.update(&s.editor);
                cx.notify();
                return true;
            }
            // 自由截图记录轨迹（相邻点至少 2 像素），折线截图让最后一段跟随光标。
            if !s.trace.is_empty() && s.selection.is_none() {
                match s.shape_mode {
                    ShapeMode::Free if pressed => {
                        let last = s.trace[s.trace.len() - 1];
                        if (point.x - last.0).hypot(point.y - last.1) >= 2.0 {
                            s.trace.push((point.x, point.y));
                            cx.notify();
                        }
                    }
                    ShapeMode::Polyline => {
                        s.trace_cursor = Some((point.x, point.y));
                        cx.notify();
                    }
                    _ => {}
                }
                return false;
            }
            match (pressed, s.drag) {
                (true, Some(Drag::Create { anchor, moved, area })) => {
                    let far = (p.0 - anchor.0).abs().max((p.1 - anchor.1).abs()) >= CLICK_SLOP;
                    if !moved && !far {
                        return false;
                    }
                    s.drag = Some(Drag::Create { anchor, moved: true, area });
                    // 锁定比例时按比例拖出；未锁定时按住 Shift 拖出正方形。
                    s.selection = match s.ratio().or(event.modifiers.shift.then_some((1, 1))) {
                        Some(ratio) => selection::from_points_ratio(anchor, p, ratio, area),
                        None => selection::from_points(anchor, p, area),
                    };
                    s.hover = None;
                }
                (true, Some(Drag::Add { anchor, moved })) => {
                    let far = (p.0 - anchor.0).abs().max((p.1 - anchor.1).abs()) >= CLICK_SLOP;
                    if !moved && !far {
                        return false;
                    }
                    s.drag = Some(Drag::Add { anchor, moved: true });
                    s.adding = selection::from_points(anchor, p, s.area());
                    s.hover = None;
                }
                (true, Some(Drag::Move { anchor, start })) => {
                    s.selection = Some(selection::moved(start, p.0 - anchor.0, p.1 - anchor.1, s.area()));
                }
                (true, Some(Drag::Resize { anchor, start, handle })) => {
                    // 锁定比例时保持该比例；未锁定时按住 Shift 保持开始拖动时的宽高比。
                    let (dx, dy) = (p.0 - anchor.0, p.1 - anchor.1);
                    let resized = match s.ratio().or(event.modifiers.shift.then_some((start.width, start.height))) {
                        Some(ratio) => selection::resized_ratio(start, handle, dx, dy, ratio, s.area()),
                        None => selection::resized(start, handle, dx, dy, s.area()),
                    };
                    if let Some(rect) = resized {
                        s.selection = Some(rect);
                    }
                }
                _ if s.hovering() => {
                    probe_at = Some(p);
                    if !s.hover_at(p, event.modifiers.alt) {
                        return false;
                    }
                }
                _ => return false,
            }
            s.sync();
            cx.notify();
            false
        });
        if edited {
            flush(&self.session, Some(window), cx);
        }
        if let Some(p) = probe_at {
            schedule_probe(&self.session, p, cx);
        }
    }

    pub(super) fn release(&mut self, _event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.update(cx, |s, _| s.toolbar_drag.take().is_some()) {
            return;
        }
        let (after, job) = self.session.update(cx, |s, cx| {
            if s.drag.is_none() && s.editor.draft.is_some() {
                let job = s.editor.finish(false);
                s.sync();
                cx.notify();
                return (None, job);
            }
            // 自由截图：松开即闭合轨迹；折线截图在按下时已闭合。
            if s.shape_mode == ShapeMode::Free && !s.trace.is_empty() && s.selection.is_none() {
                s.trace = shape::simplify(&s.trace, 2.0);
                let created = s.close_trace();
                cx.notify();
                return (created.then(|| after_action(s, cx)).flatten(), None);
            }
            if std::mem::take(&mut s.closed) {
                cx.notify();
                return (after_action(s, cx), None);
            }
            let drag = s.drag.take();
            if let Some(Drag::Add { moved, .. }) = drag {
                let rect = if moved { s.adding.take() } else { s.hover };
                s.adding = None;
                if let Some(rect) = rect {
                    s.toggle_rect(rect);
                }
                cx.notify();
                return (None, None);
            }
            // 单击（没有拖动）选中鼠标下的窗口或控件。
            if let Some(Drag::Create { moved: false, .. }) = drag {
                s.selection = s.hover;
            }
            s.sync();
            cx.notify();
            let after = matches!(drag, Some(Drag::Create { .. })).then(|| after_action(s, cx)).flatten();
            (after, None)
        });
        self.run(job, cx);
        self.after_edit(window, cx);
        match after.as_deref() {
            Some("copy") => copy(cx, crate::native::hwnd(window)),
            Some("save") => save(cx),
            Some("pin") => pin(cx),
            Some("ocr") => recognize(cx, RecognitionMode::Ocr),
            Some("translate") => translate(cx),
            Some("qr") => recognize(cx, RecognitionMode::Qr),
            _ => {}
        }
    }

    /// 右键：放弃未完成的笔画 → 退出标注模式 → 清除选区重新框选 → 退出截图。
    pub(super) fn right_click(&mut self, _: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.read(cx).size_editor.is_some() {
            self.close_size_editor(window, cx);
            return;
        }
        // 正在画折线：右键撤销最后一个顶点；自由轨迹直接放弃。
        let undone = self.session.update(cx, |s, cx| {
            if s.trace.is_empty() {
                return false;
            }
            if s.shape_mode == ShapeMode::Polyline && s.trace.len() > 1 {
                s.trace.pop();
            } else {
                s.trace.clear();
                s.trace_cursor = None;
            }
            cx.notify();
            true
        });
        if undone {
            return;
        }
        let cleared = self.session.update(cx, |s, cx| {
            cx.notify();
            if s.editor.text.is_some() {
                s.editor.cancel_text();
            } else if s.editor.interacting() {
                s.editor.abort();
            } else if s.annotating {
                s.annotating = false;
                s.editor.set_tool(Tool::Edit);
            } else {
                let had = s.selection.is_some() || s.drag.is_some();
                s.selection = None;
                s.drag = None;
                s.editor.reset(Vec::new());
                s.sync();
                return had;
            }
            s.sync();
            true
        });
        self.after_edit(window, cx);
        if !cleared {
            cancel(cx);
        }
    }

    pub(super) fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let command = keystroke.modifiers.control || keystroke.modifiers.platform;
        let key = keystroke.key.as_str();
        if self.session.read(cx).editor.text.is_some() {
            // 输入中只处理取消与完成，其余按键交给输入框。
            match key {
                "escape" => {
                    self.session.update(cx, |s, cx| {
                        s.editor.cancel_text();
                        s.sync();
                        cx.notify();
                    });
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
        if self.session.read(cx).size_editor.is_some() {
            // 尺寸条打开时只处理应用、关闭与切换输入框；数字等其余按键交给输入框，不触发截图快捷键。
            match key {
                "enter" => self.apply_size_editor(true, window, cx),
                "escape" => self.close_size_editor(window, cx),
                "tab" => self.focus_size_field(if keystroke.modifiers.shift { -1 } else { 1 }, window, cx),
                _ => return,
            }
            cx.stop_propagation();
            return;
        }
        // 按住 Space：暂时隐藏浮在画面上的模式条、提示、工具栏、尺寸标签与放大镜，松开恢复。
        if key == "space" && !command && !keystroke.modifiers.alt {
            if !event.is_held {
                self.session.update(cx, |s, cx| {
                    if !s.peek {
                        s.peek = true;
                        cx.notify();
                    }
                });
            }
            cx.stop_propagation();
            return;
        }
        // 框选方式：F 自由、L 折线、M 多窗口（再按一次回到矩形）；画折线时 Enter 闭合、Backspace 撤销顶点，
        // 正在画时 Esc 只放弃这次轨迹。
        if !command && !keystroke.modifiers.alt {
            let handled = self.session.update(cx, |s, cx| {
                let handled = match key {
                    "f" | "l" | "m" if s.can_switch_shape() => {
                        let mode = match key {
                            "f" => ShapeMode::Free,
                            "l" => ShapeMode::Polyline,
                            _ => ShapeMode::Windows,
                        };
                        s.set_shape_mode(if s.shape_mode == mode { ShapeMode::Rect } else { mode });
                        true
                    }
                    "enter" if s.shape_mode == ShapeMode::Polyline && s.trace.len() >= 3 => {
                        s.close_trace();
                        true
                    }
                    "backspace" | "delete" if !s.trace.is_empty() => {
                        s.trace.pop();
                        if s.trace.is_empty() {
                            s.trace_cursor = None;
                        }
                        true
                    }
                    "escape" if !s.trace.is_empty() => {
                        s.trace.clear();
                        s.trace_cursor = None;
                        true
                    }
                    _ => false,
                };
                if handled {
                    cx.notify();
                }
                handled
            });
            if handled {
                cx.stop_propagation();
                return;
            }
        }
        // 取色快捷键：C 复制色值、P 切换全局/相对坐标（Shift 切换格式见 modifiers）。
        if !command && !keystroke.modifiers.alt && matches!(key, "c" | "p") && self.session.read(cx).picking() {
            self.session.update(cx, |s, cx| {
                if key == "c" {
                    s.copy_color(cx);
                } else {
                    s.picker.relative = !s.picker.relative;
                }
                cx.notify();
            });
            return;
        }
        // F5：截取当前界面（含选框、工具栏），在新画面上重新框选。
        if key == "f5" && !command && !keystroke.modifiers.alt {
            history::refresh(cx);
            return;
        }
        // , / .：截图历史上一张、下一张（越过最新一张回到现场）。
        if matches!(key, "," | ".") && !command && !keystroke.modifiers.alt {
            let direction = if key == "," { history::Direction::Previous } else { history::Direction::Next };
            history::replay(cx, direction);
            return;
        }
        // Tab / Shift+Tab：在鼠标下的吸附层级间向外 / 向内循环。
        if key == "tab" && !command && !keystroke.modifiers.alt {
            let delta = if keystroke.modifiers.shift { -1 } else { 1 };
            self.session.update(cx, |s, cx| {
                if s.selection.is_none() && s.drag.is_none() && s.step_level(delta, true) {
                    cx.notify();
                }
            });
            cx.stop_propagation();
            return;
        }
        if key == "a" && command && !keystroke.modifiers.alt {
            select_screen(cx, 0);
            return;
        }
        // R：恢复最近选区（已有标注或正在编辑时选区固定）。
        if key == "r" && !command && !keystroke.modifiers.alt {
            self.session.update(cx, |s, cx| {
                if s.selection_locked() || s.busy {
                    return;
                }
                match recent::restore(s.recent.as_ref(), s.image.width(), s.image.height(), &s.layout_key) {
                    Some(rect) => {
                        s.selection = Some(rect);
                        s.drag = None;
                        s.hover = None;
                        s.sync();
                        cx.notify();
                    }
                    None => log::info!("event=gpui.recent_selection_unavailable"),
                }
            });
            self.after_edit(window, cx);
            return;
        }
        let mut job = None;
        let mut handled = true;
        self.session.update(cx, |s, cx| {
            let e = &mut s.editor;
            match key {
                "z" if command && keystroke.modifiers.shift => e.redo(),
                "z" if command => e.undo(),
                "y" if command => e.redo(),
                "delete" | "backspace" => job = e.remove(),
                "escape" if e.picking => e.picking = false,
                "escape" if e.interacting() => e.abort(),
                "enter" if e.tool == Tool::Polyline && e.draft.is_some() => job = e.finish(true),
                "left" | "right" | "up" | "down" if e.selected.is_some() => {
                    let step = if keystroke.modifiers.shift { 10.0 } else { 1.0 };
                    let (dx, dy) = match key {
                        "left" => (-step, 0.0),
                        "right" => (step, 0.0),
                        "up" => (0.0, -step),
                        _ => (0.0, step),
                    };
                    job = e.nudge(dx, dy).1;
                }
                _ => handled = false,
            }
            if handled {
                s.sync();
                cx.notify();
            }
        });
        self.run(job, cx);
        self.after_edit(window, cx);
        if handled {
            return;
        }
        let recording = self.session.read(cx).recording;
        match key {
            "escape" => cancel(cx),
            "enter" if recording => record(cx, 0),
            "enter" => copy(cx, crate::native::hwnd(window)),
            "c" if command => copy(cx, crate::native::hwnd(window)),
            "s" if command && keystroke.modifiers.shift => quick_save(cx),
            "s" if command => save(cx),
            // 与工具栏“贴图 Ctrl/⌘+P”提示一致；录屏选区没有贴图按钮。
            "p" if command && !recording => pin(cx),
            // 方向键微调选区（已有标注时选区固定）：单按移动 1 像素，Shift 移动 10 像素；
            // Ctrl/⌘ 把方向键所指的边向外扩 1 像素，Ctrl/⌘+Shift 向内收 1 像素；再加 Alt 时对边同步（对称缩放）。
            "left" | "right" | "up" | "down" => {
                let side = match key {
                    "left" => selection::Side::Left,
                    "right" => selection::Side::Right,
                    "up" => selection::Side::Up,
                    _ => selection::Side::Down,
                };
                let shift = keystroke.modifiers.shift;
                let (nudge, step) = match (command, shift) {
                    (true, false) => (selection::Nudge::Grow, 1),
                    (true, true) => (selection::Nudge::Shrink, 1),
                    (false, true) => (selection::Nudge::Move, 10),
                    (false, false) => (selection::Nudge::Move, 1),
                };
                let symmetric = command && keystroke.modifiers.alt;
                self.session.update(cx, |s, cx| {
                    if s.selection_locked() || s.busy {
                        return;
                    }
                    if let Some(rect) = s.selection {
                        let area = s.area();
                        s.selection = Some(selection::nudged(rect, side, nudge, step, symmetric, area));
                        s.sync();
                        cx.notify();
                    }
                });
            }
            _ => {}
        }
    }

    /// 松开 Space 时恢复被暂时隐藏的浮层。
    pub(super) fn key_up(&mut self, event: &KeyUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "space" {
            self.session.update(cx, |s, cx| {
                if s.peek {
                    s.peek = false;
                    cx.notify();
                }
            });
        }
    }

    /// 单独按下 Shift 切换色值格式；按下 Alt 时吸附切到整个窗口。
    pub(super) fn modifiers(&mut self, event: &ModifiersChangedEvent, _: &mut Window, cx: &mut Context<Self>) {
        let shift = event.modifiers.shift;
        let only_shift = shift && !event.modifiers.control && !event.modifiers.alt && !event.modifiers.platform;
        self.session.update(cx, |s, cx| {
            if only_shift && s.picking() && s.drag.is_none() {
                s.picker.format = s.picker.format.next();
                s.picker.copied = false;
                cx.notify();
            }
            if event.modifiers.alt
                && s.selection.is_none()
                && s.drag.is_none()
                && let Some(level) = window_level(&s.levels).filter(|&level| level != s.level)
            {
                let levels = std::mem::take(&mut s.levels);
                s.level_manual = levels.first().map(|l| l.rect);
                s.set_levels(levels, level);
                cx.notify();
            }
        });
    }

    /// 未框选时滚轮切换吸附层级：向上滚向外（更大），向下滚向内。
    /// 鼠标滚轮（按行滚动）每格一个事件，每个事件切一级，不管系统设置一格滚几行；
    /// 触控板（按像素滚动）累计满一格的距离切一级。
    pub(super) fn wheel(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        const NOTCH: f32 = 40.0;
        self.session.update(cx, |s, cx| {
            if s.selection.is_some() || s.drag.is_some() || s.hover.is_none() {
                s.wheel = 0.0;
                return;
            }
            let step = match event.delta {
                ScrollDelta::Lines(lines) => {
                    s.wheel = 0.0;
                    if lines.y == 0.0 { 0 } else { lines.y.signum() as i32 }
                }
                ScrollDelta::Pixels(pixels) => {
                    s.wheel += f32::from(pixels.y);
                    let steps = (s.wheel / NOTCH).trunc();
                    s.wheel -= steps * NOTCH;
                    steps.clamp(-8.0, 8.0) as i32
                }
            };
            if step != 0 && s.step_level(step, false) {
                cx.notify();
            }
        });
    }

    /// 工具栏与样式条的操作。
    pub(super) fn action(this: &mut Self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let job = this.session.update(cx, |s, cx| {
            let e = &mut s.editor;
            let job = match action {
                Action::Tool(tool) => {
                    s.annotating = true;
                    e.set_tool(tool);
                    None
                }
                Action::Ui(ui) => e.ui(ui),
                Action::Undo => {
                    e.undo();
                    None
                }
                Action::Redo => {
                    e.redo();
                    None
                }
                Action::Delete => e.remove(),
                Action::Clear => {
                    e.clear();
                    None
                }
                Action::Style(patch) => e.style(patch),
            };
            s.sync();
            cx.notify();
            job
        });
        this.run(job, cx);
        this.after_edit(window, cx);
    }

    /// 回到调整选区模式（不再把选区内的按下交给编辑器）。
    pub(super) fn select_mode(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.session.update(cx, |s, cx| {
            if s.editor.interacting() || s.editor.pending {
                return;
            }
            s.annotating = false;
            s.editor.set_tool(Tool::Edit);
            s.sync();
            cx.notify();
        });
        self.after_edit(window, cx);
    }
}
