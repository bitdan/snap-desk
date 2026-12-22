//! 贴图标注工具栏：独立工具栏窗口的开合与摆放、标注动作与后台栅格化。
use super::*;

/// 工具栏完整显示所需宽度（逻辑像素）：移动 + 7 个工具分组 + 撤销/重做 + 缩放、选择文字、识别、处理、
/// 置顶、保存、关闭、复制，以及展开 / 折叠工具的按钮。选择文字模式下多一个“高亮”按钮，另加 [`TEXT_BUTTON_WIDTH`]。
pub(super) const TOOLBAR_WIDTH: f32 = 744.0;

/// 展开全部工具比按分组显示多出的宽度：17 个工具（30 + 间距 2）共 542，7 个分组（6 组带 14 宽的下拉箭头）共 306。
pub(super) const EXPANDED_EXTRA: f32 = 236.0;

/// 工具栏一个图标按钮占的宽度（30 + 间距）。
pub(super) const TEXT_BUTTON_WIDTH: f32 = 32.0;

/// 分组下拉展开时工具栏窗口加高的量（最多一组 6 个工具）。
pub(super) const TOOLBAR_POPOVER: f32 = 210.0;

/// 贴图的独立工具栏窗口：内容由贴图生成，贴图变化时重绘并调整位置；贴图关闭时随之关闭。
pub(super) struct PinToolbar {
    /// 弱引用：工具栏不能让贴图在关闭后继续存活（否则收不到释放通知，工具栏关不掉）。
    pub(super) pin: WeakEntity<Pin>,
}

/// 工具栏窗口四周的透明边距，容纳工具条的阴影（太窄时阴影被窗口边缘截断，像多了一层边框）。
pub(super) const TOOLBAR_SHADOW: f32 = 16.0;

impl PinToolbar {
    pub(super) fn new(pin: Entity<Pin>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        crate::native::frameless(window);
        cx.observe_in(&pin, window, |_, pin, _, cx| {
            // 分组下拉的开合改变窗口高度。
            pin.update(cx, |pin, cx| {
                if let Some(own) = pin.own {
                    let weak = cx.entity().downgrade();
                    cx.defer(move |cx| {
                        let _ = own.update(cx, |_, window, cx| {
                            let _ = weak.update(cx, |pin, cx| pin.place_toolbar(window, cx));
                        });
                    });
                }
            });
            cx.notify();
        })
        .detach();
        cx.observe_release_in(&pin, window, |_, _, window, _| window.remove_window()).detach();
        Self { pin: pin.downgrade() }
    }
}

impl Render for PinToolbar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Ok(toolbar) = self.pin.update(cx, |pin, cx| pin.toolbar(window, cx)) else {
            window.remove_window();
            return div();
        };
        let pin = self.pin.clone();
        div()
            .size_full()
            .p(px(TOOLBAR_SHADOW))
            // 焦点落在工具栏时，快捷键（空格、Ctrl+C、Esc 等）仍交给贴图处理。
            .on_key_down(move |event: &KeyDownEvent, _, cx| {
                let event = event.clone();
                let _ = pin.update(cx, |pin, cx| pin.in_own_window(cx, move |pin, window, cx| pin.key(&event, window, cx)));
            })
            .child(toolbar)
    }
}

impl Pin {
    /// 编辑器状态变化后：刷新图层、释放旧纹理、按需创建或移除文字输入框。
    pub(super) fn after_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.layers.update(&self.editor);
        for image in self.layers.take_retired() {
            cx.drop_image(image, Some(window));
        }
        if let Some(error) = self.editor.error.take() {
            self.flash(error, cx);
        }
        // 按草稿编号判断：提交后栅格化期间输入框仍在，下一段文字要换新的空输入框（见 TextDraft::id）。
        match (self.editor.text.as_ref(), self.text_input.as_ref().map(|(id, _)| *id)) {
            (Some(text), has) if has != Some(text.id) => {
                let value = text.shape.text.clone().unwrap_or_default();
                let state = cx.new(|cx| {
                    let mut state = TextareaState::new(window, cx);
                    state.set_auto_grow(1, 20, cx);
                    state.set_value(value, window, cx);
                    state
                });
                state.update(cx, |state, cx| state.focus(window, cx));
                // 输入框在按下鼠标时创建；阻止 GPUI 随后把焦点交还给贴图，否则还要再点一次输入框才能打字。
                window.prevent_default();
                self.text_input = Some((text.id, state));
            }
            (None, Some(_)) => {
                self.text_input = None;
                window.focus(&self.focus, cx);
            }
            _ => {}
        }
        cx.notify();
    }

    /// 在后台线程栅格化，完成后写回编辑器。
    pub(super) fn run(&mut self, job: Option<Job>, cx: &mut Context<Self>) {
        let Some(job) = job else {
            return;
        };
        let image = self.image.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn({
                    let job = job.clone();
                    async move { job.run(&image, annotate::user_font()) }
                })
                .await;
            let _ = this.update(cx, |pin, cx| {
                pin.editor.complete(job, result);
                pin.layers.update(&pin.editor);
                // 不在窗口事件中：所有窗口都在应用的窗口表里，可直接释放。
                for image in pin.layers.take_retired() {
                    cx.drop_image(image, None);
                }
                if let Some(error) = pin.editor.error.take() {
                    pin.flash(error, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn commit_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.text_input.as_ref().map(|(_, state)| state.read(cx).value().to_string()).unwrap_or_default();
        let job = self.editor.finish_text(&value);
        self.run(job, cx);
        self.after_edit(window, cx);
    }

    pub(super) fn toggle_toolbar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.pending || self.editor.interacting() {
            return;
        }
        self.toolbar = !self.toolbar;
        if self.toolbar {
            self.open_toolbar(window, cx);
        } else {
            self.annotating = false;
            self.editor.select(None);
            if let Some(toolbar) = self.toolbar_window.take() {
                let _ = toolbar.update(cx, |_, window, _| window.remove_window());
            }
        }
        self.after_edit(window, cx);
    }

    /// 工具栏窗口的位置与大小：贴图下方，放不下时放上方；左缘对齐贴图并收进屏幕。
    pub(super) fn toolbar_bounds(&self, window: &Window, cx: &App) -> Bounds<Pixels> {
        let margin = px(shadow_size(&self.appearance.shadow).1);
        let outer = window.bounds();
        let pin = Bounds::new(outer.origin + point(margin, margin), size(outer.size.width - margin * 2.0, outer.size.height - margin * 2.0));
        // 分组下拉或色板菜单展开时窗口向下加高，容纳下拉列表。
        let extra = if self.editor.open_group.is_some() || self.editor.palette_open { TOOLBAR_POPOVER } else { 0.0 };
        // 窗口贴合工具栏：工具行 40 + 上下边距；选了标注工具时多一行样式条（行距 6）。
        let options = self.annotating && !(self.editor.tool == Tool::Edit && self.editor.selected.is_none());
        // 文字、矩形、箭头的样式条比工具行宽，按样式条估算宽度加宽；工具栏随贴图状态变化重新定位时一并更新。
        // 选择文字模式时工具行多一个按钮。
        let text_button = if self.text_select.is_some() { TEXT_BUTTON_WIDTH } else { 0.0 };
        // 展开全部工具时工具行更宽（展开状态与截图工具栏共用，见 annotate::expanded）。
        let row = TOOLBAR_WIDTH + if annotate::expanded() { EXPANDED_EXTRA } else { 0.0 };
        let width = text_button
            + if options {
                (row + 72.0).max(annotate::options_width(&self.editor) + 32.0)
            } else {
                row + 32.0
            };
        let height = 40.0 + if options { 46.0 } else { 0.0 } + extra;
        // 窗口比工具条大一圈透明边距放阴影；定位按工具条本身计算。
        let margin = px(TOOLBAR_SHADOW);
        let size = size(px(width) + margin * 2.0, px(height) + margin * 2.0);
        let gap = px(PinLayout::load().gap as f32);
        let screen = window.display(cx).map(|d| d.visible_bounds());
        let mut at = point(pin.origin.x - margin, pin.bottom() + gap - margin);
        if let Some(screen) = screen {
            if at.y + size.height - margin > screen.bottom() {
                at.y = (pin.origin.y - gap - size.height + margin).max(screen.origin.y - margin);
            }
            at.x = at.x.min(screen.right() - size.width + margin).max(screen.origin.x - margin);
        }
        Bounds::new(at, size)
    }

    pub(super) fn open_toolbar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let bounds = self.toolbar_bounds(window, cx);
        let pin = cx.entity();
        let exclude = self.excluded_from_capture();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            display_id: window.display(cx).map(|d| d.id()),
            titlebar: None,
            focus: false,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        };
        // 新窗口创建时立即绘制，绘制要读贴图；贴图此刻正在处理按键（被借用），所以等这次更新结束再打开。
        cx.defer(move |cx| {
            if !pin.read(cx).toolbar || pin.read(cx).toolbar_window.is_some() {
                return;
            }
            let view = pin.clone();
            match cx.open_window(options, |window, cx| {
                if exclude {
                    let _ = crate::native::exclude_from_capture(window);
                }
                cx.new(|cx| PinToolbar::new(view, window, cx))
            }) {
                Ok(handle) => pin.update(cx, |pin, _| pin.toolbar_window = Some(handle.into())),
                Err(error) => {
                    crate::logging::event("gpui.pin_toolbar_failed").message(&error).warn();
                    pin.update(cx, |pin, cx| {
                        pin.toolbar = false;
                        cx.notify();
                    });
                }
            }
        });
    }

    /// 贴图移动、缩放或下拉展开后重新放置工具栏窗口。
    pub(super) fn place_toolbar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(toolbar) = self.toolbar_window else {
            return;
        };
        let bounds = self.toolbar_bounds(window, cx);
        // 调整大小会让工具栏窗口重绘（读贴图），同样等贴图的这次更新结束再做。
        let pin = cx.entity().downgrade();
        cx.defer(move |cx| {
            let alive = toolbar.update(cx, |_, window, _| {
                let current = window.bounds();
                if current.size != bounds.size {
                    window.resize(bounds.size);
                }
                let moved = (current.origin.x - bounds.origin.x).abs() > px(0.5) || (current.origin.y - bounds.origin.y).abs() > px(0.5);
                if moved {
                    crate::native::move_to(window, bounds.origin);
                }
            });
            if alive.is_err() {
                let _ = pin.update(cx, |pin, _| {
                    if pin.toolbar_window == Some(toolbar) {
                        pin.toolbar_window = None;
                        pin.toolbar = false;
                    }
                });
            }
        });
    }

    /// 工具栏窗口里的操作在贴图自己的窗口里执行（缩放、菜单、关闭等都以贴图窗口为准）。
    pub(super) fn in_own_window(&self, cx: &mut Context<Self>, f: impl FnOnce(&mut Pin, &mut Window, &mut Context<Pin>) + 'static) {
        let (Some(handle), weak) = (self.own, cx.entity().downgrade()) else {
            return;
        };
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                let _ = weak.update(cx, |pin, cx| f(pin, window, cx));
            });
        });
    }

    pub(super) fn remote_action(this: &mut Self, action: Action, _: &mut Window, cx: &mut Context<Self>) {
        this.in_own_window(cx, move |pin, window, cx| Self::action(pin, action, window, cx));
    }

    /// 工具栏与样式条的操作；选择工具时进入标注模式。
    pub(super) fn action(this: &mut Self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if this.locked || this.busy {
            return;
        }
        // 标注画在图片上：Windows 画中画先换上当前画面并暂停，否则会被缩略图盖住。
        if matches!(action, Action::Tool(_)) {
            let retry = action.clone();
            if this.freeze_live(cx, move |pin, window, cx| Self::action(pin, retry, window, cx)) {
                return;
            }
        }
        let e = &mut this.editor;
        let job = match action {
            Action::Tool(tool) => {
                this.annotating = true;
                this.text_select = None;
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
        this.run(job, cx);
        this.after_edit(window, cx);
    }

    /// 图片下方的外置工具栏：移动、标注工具、撤销重做 + 缩放比例、图片处理、置顶、保存、关闭、复制。
    pub(super) fn toolbar(&self, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let view = cx.entity();
        let text = |key: &'static str| self.text(key);
        let disabled = self.locked || self.busy;
        let props = ToolbarProps { editor: &self.editor, active: self.annotating, disabled, compact: true, grouped: !annotate::expanded(), collapsible: true, popover_up: false, can_pick: true, text: &text };
        let host = annotate::Host { view: &view, window, dispatch: Self::remote_action };
        let selecting = self.text_select.is_some();
        let leading = vec![
            annotate::icon_button("pin-move", annotate::icons::MOVE, self.text("移动贴图"), !self.annotating && !selecting, disabled)
                .on_click(cx.listener(|pin, _: &ClickEvent, _, cx| {
                    pin.in_own_window(cx, |pin, window, cx| {
                        if pin.editor.interacting() || pin.editor.pending {
                            return;
                        }
                        let was_annotating = pin.annotating;
                        pin.leave_text_select(cx);
                        pin.annotating = false;
                        pin.editor.select(None);
                        // 标注完回到移动模式时恢复默认的选择文字；主动退出选择文字时不再自动打开。
                        if was_annotating {
                            pin.auto_text_select(cx);
                        }
                        pin.after_edit(window, cx);
                    })
                }))
                .into_any_element(),
            annotate::divider().into_any_element(),
        ];
        let zoom = div()
            .id("pin-zoom")
            .h(px(30.0))
            .px(px(6.0))
            .flex()
            .flex_none()
            .items_center()
            .rounded(px(6.0))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(annotate::hover())))
            .text_xs()
            .text_color(rgb(annotate::text()))
            .child(format!("{}%", (self.zoom * 100.0).round()))
            .on_click(cx.listener(|pin, _: &ClickEvent, _, cx| {
                pin.in_own_window(cx, |pin, window, cx| {
                    if pin.locked {
                        return;
                    }
                    pin.zoom = 1.0_f64.max(PinLayout::load().minimum_zoom(pin.image.width(), pin.image.height(), f64::from(window.scale_factor())));
                    pin.fit_window(window);
                    cx.notify();
                })
            }));
        let mut trailing = vec![
            zoom.into_any_element(),
            annotate::icon_button("pin-select-text", TEXT_CURSOR_ICON, self.text("选择文字 T"), selecting, self.click_through)
                .on_click(cx.listener(|pin, _: &ClickEvent, _, cx| {
                    pin.in_own_window(cx, |pin, window, cx| pin.toggle_text_select(window, cx))
                }))
                .into_any_element(),
        ];
        if selecting {
            // 只在选择文字模式里出现；没有选中文字时置灰。
            let empty = self.selected_text().is_none() || disabled;
            trailing.push(
                annotate::icon_button("pin-highlight-text", annotate::icons::HIGHLIGHTER, self.text("高亮所选文字 H"), false, empty)
                    .on_click(cx.listener(move |pin, _: &ClickEvent, _, cx| {
                        if !empty {
                            pin.in_own_window(cx, |pin, window, cx| pin.highlight_text(window, cx));
                        }
                    }))
                    .into_any_element(),
            );
        }
        trailing.extend([
            annotate::icon_button("pin-recognize", annotate::icons::SCAN_CHINESE, self.text("识别"), false, self.busy)
                .on_click(cx.listener(|pin, event: &ClickEvent, window, cx| {
                    // 识别菜单与右键菜单共用（识别项在最上方）；按屏幕位置换算回贴图窗口坐标。
                    let global = window.bounds().origin + event.position();
                    pin.in_own_window(cx, move |pin, window, cx| {
                        let local = global - window.bounds().origin;
                        pin.open_menu(local, window, cx)
                    })
                }))
                .into_any_element(),
            annotate::icon_button("pin-adjust", annotate::icons::SLIDERS, self.text("图片处理"), false, disabled)
                .on_click(cx.listener(|pin, event: &ClickEvent, window, cx| {
                    let global = window.bounds().origin + event.position();
                    pin.in_own_window(cx, move |pin, window, cx| {
                        let local = global - window.bounds().origin;
                        pin.open_menu(local, window, cx)
                    })
                }))
                .into_any_element(),
            annotate::divider().into_any_element(),
            annotate::icon_button(
                "pin-topmost",
                if self.topmost { annotate::icons::PIN } else { annotate::icons::PIN_OFF },
                self.text(if self.topmost { "取消置顶" } else { "窗口置顶" }),
                self.topmost,
                self.busy,
            )
            .on_click(cx.listener(|pin, _: &ClickEvent, _, cx| pin.in_own_window(cx, |pin, window, cx| pin.select(Item::Topmost, window, cx))))
            .into_any_element(),
            annotate::icon_button("pin-save", annotate::icons::SAVE, self.text("保存图片 Ctrl/⌘+S"), false, self.busy)
                .on_click(cx.listener(|pin, _: &ClickEvent, _, cx| pin.in_own_window(cx, |pin, window, cx| pin.save(window, cx))))
                .into_any_element(),
            annotate::icon_button("pin-close", annotate::icons::CLOSE, self.text("关闭贴图 Esc"), false, false)
                .on_click(cx.listener(|pin, _: &ClickEvent, _, cx| pin.in_own_window(cx, |_, window, _| window.remove_window())))
                .into_any_element(),
            annotate::icon_button("pin-copy", annotate::icons::COPY, self.text("复制图片 Ctrl/⌘+C"), false, self.busy)
                .bg(rgb(0x2563eb))
                .on_click(cx.listener(|pin, _: &ClickEvent, _, cx| pin.in_own_window(cx, |pin, window, cx| pin.copy(window, cx))))
                .into_any_element(),
        ]);
        div()
            .id("pin-toolbar")
            .flex()
            .flex_col()
            .items_start()
            .gap(px(6.0))
            .cursor_default()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(annotate::tool_row(&props, leading, trailing, &host))
            .children(annotate::options_row(&props, &host))
    }
}
