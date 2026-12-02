//! 设置窗口“贴图”与“剪贴板”页：贴图外观（圆角、阴影），剪贴板历史的记录、条目与容量上限、自动清理与暂存架。
use super::*;

impl SettingsView {
    pub(super) fn pins_page(
        &self,
        s: &Settings,
        t: &dyn Fn(&str) -> String,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let a = &s.pin_appearance;
        let has_closed = cx.try_global::<crate::pins::HistoryList>().is_some_and(|list| !list.0.is_empty());
        vec![
            hero(
                icons::PIN,
                t("剪贴板贴图"),
                None,
                s.shortcuts_enabled.then(|| s.shortcuts.pin.clone()),
                vec![
                    button(
                        "hero-pin-file",
                        t("打开图片贴图"),
                        ButtonKind::Outline,
                        true,
                    )
                    .on_click(|_, _, cx| crate::pins::open_file(cx))
                    .into_any_element(),
                    button("hero-pin-restore", t("恢复关闭的贴图"), ButtonKind::Outline, has_closed)
                        .on_click(|_, _, cx| {
                            crate::pins::restore_last(cx);
                        })
                        .into_any_element(),
                    button("hero-pin", t("剪贴板贴图"), ButtonKind::Primary, true)
                        .on_click(|_, _, cx| {
                            crate::shell::run_action(cx, ShortcutAction::Pin, "settings")
                        })
                        .into_any_element(),
                ],
            )
            .into_any_element(),
            heading(t("贴图外观")).into_any_element(),
            card(vec![
                row(
                    t("阴影"),
                    None,
                    self.segmented(
                        "pin-shadow",
                        shadow_index(&a.shadow),
                        vec![(0, t("自动")), (1, t("柔和")), (2, t("无"))],
                        cx,
                        |s, v| {
                            s.pin_appearance.shadow =
                                [PinShadow::Auto, PinShadow::Soft, PinShadow::None][v].clone()
                        },
                    ),
                ),
                // 阴影颜色（关闭阴影时隐藏）：色板，首个为主题色。
                row(t("阴影颜色"), None, self.shadow_swatches(a, cx)),
                row(
                    t("圆角"),
                    None,
                    self.number(Number::PinRadius, t),
                ),
            ])
            .into_any_element(),
            heading(t("启动")).into_any_element(),
            card(vec![row(
                t("启动时恢复贴图"),
                Some(t("退出时仍打开的贴图，下次启动时原位贴回")),
                self.toggle("pin-restore-startup", s.pin_restore_on_startup, cx, |s, v| s.pin_restore_on_startup = v),
            )])
            .into_any_element(),
        ]
    }

    pub(super) fn clipboard_page(
        &self,
        s: &Settings,
        t: &dyn Fn(&str) -> String,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        use snap_core::shelf::ShelfCategory;
        let c = &s.clipboard;
        let status = crate::clipboard::service(cx).map(|service| service.status());
        let meta = status.as_ref().map(|status| {
            format!("{} {} {:.1} MiB", status.count, t("条 ·"), status.byte_size as f64 / 1_048_576.0)
        });
        // 记录状态：正在记录 / 已暂停 / 当前平台不支持。
        let recording_status = match &status {
            Some(st) if st.supported && st.enabled => div()
                .flex()
                .items_center()
                .gap(px(4.0))
                .text_xs()
                .text_color(rgb(col::success()))
                .child(Icon::default().data(icons::CHECK).size(px(14.0)).text_color(rgb(col::success())))
                .child(t("正在记录")),
            Some(st) if !st.supported => div().text_xs().text_color(rgb(col::muted())).child(t("当前平台不支持")),
            Some(_) => div().text_xs().text_color(rgb(col::muted())).child(t("已暂停")),
            None => div().text_xs().text_color(rgb(col::muted())).child(t("状态未读取")),
        };
        // 顶部暂存架。
        let shelf = crate::shelf::settings(cx);
        let mut shelf_rows = Vec::new();
        if let Some(shelf) = shelf {
            let enabled = shelf.enabled;
            let hover = shelf.top_hover;
            let toggle_enabled = shelf.clone();
            let toggle_hover = shelf.clone();
            shelf_rows.push(row(
                t("开启顶部暂存架"),
                None,
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .child(button("shelf-open", t("展开暂存架"), ButtonKind::Outline, enabled).on_click(|_, _, cx| crate::shelf::open(cx)))
                    .child(switch("shelf-enabled", enabled, false).on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                        let mut next = toggle_enabled.clone();
                        next.enabled = !enabled;
                        let result = crate::shelf::set_settings(cx, next);
                        view.report(result, cx);
                    }))),
            ));
            let mut hover_switch = switch("shelf-hover", hover, false);
            hover_switch = if enabled {
                hover_switch.on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                    let mut next = toggle_hover.clone();
                    next.top_hover = !hover;
                    let result = crate::shelf::set_settings(cx, next);
                    view.report(result, cx);
                }))
            } else {
                hover_switch.opacity(0.45)
            };
            shelf_rows.push(row(t("鼠标停留屏幕顶部中央时展开"), None, hover_switch));
            const CATEGORIES: [(ShelfCategory, &str); 7] = [
                (ShelfCategory::Text, "文本"),
                (ShelfCategory::Image, "图片"),
                (ShelfCategory::File, "文件"),
                (ShelfCategory::Link, "链接"),
                (ShelfCategory::Path, "文件路径"),
                (ShelfCategory::Color, "颜色"),
                (ShelfCategory::Favorites, "收藏"),
            ];
            let mut options = div().flex().flex_wrap().justify_end().gap(px(10.0)).max_w(px(420.0));
            for (index, (category, label)) in CATEGORIES.into_iter().enumerate() {
                let checked = shelf.categories.contains(&category);
                let current = shelf.clone();
                let (border, fill) = if checked { (col::success(), col::notice()) } else { (col::line(), col::surface()) };
                options = options.child(
                    div()
                        .id(("shelf-category", index))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .text_xs()
                        .cursor_pointer()
                        .child(
                            div()
                                .size(px(14.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(3.0))
                                .border_1()
                                .border_color(rgb(border))
                                .bg(rgb(fill))
                                .children(checked.then(|| Icon::default().data(icons::CHECK).size(px(10.0)).text_color(rgb(col::success())))),
                        )
                        .child(t(label))
                        .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                            let mut next = current.clone();
                            if checked {
                                next.categories.retain(|c| *c != category);
                            } else {
                                next.categories.push(category);
                            }
                            let result = crate::shelf::set_settings(cx, next);
                            view.report(result, cx);
                        })),
                );
            }
            shelf_rows.push(row(t("放置类别"), None, options));
        }
        let mut elements = vec![
            hero(
                icons::CLIPBOARD,
                t("剪贴板历史"),
                meta,
                s.shortcuts_enabled.then(|| s.shortcuts.history.clone()),
                vec![button("hero-clipboard", t("打开剪贴板"), ButtonKind::Primary, true)
                    .on_click(|_, _, cx| crate::shell::run_action(cx, ShortcutAction::History, "settings"))
                    .into_any_element()],
            )
            .into_any_element(),
            heading(t("记录")).into_any_element(),
            card(vec![
                row(
                    t("记录剪贴板历史"),
                    None,
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.0))
                        .child(recording_status)
                        .child(self.toggle("clip-enabled", c.enabled, cx, |s, v| s.clipboard.enabled = v)),
                ),
                row(t("记录文本"), None, self.toggle("clip-text", c.save_copied_text, cx, |s, v| s.clipboard.save_copied_text = v)),
                row(t("记录图片"), None, self.toggle("clip-images", c.save_copied_images, cx, |s, v| s.clipboard.save_copied_images = v)),
                row(t("记录文件"), None, self.toggle("clip-files", c.save_copied_files, cx, |s, v| s.clipboard.save_copied_files = v)),
            ])
            .into_any_element(),
            heading(t("自动清理")).into_any_element(),
            card(vec![
                row(t("最多条目"), None, self.number(Number::ClipItems, t)),
                row(t("容量上限"), None, self.number(Number::ClipStorage, t)),
                row(t("保留天数（0 为不限）"), None, self.number(Number::ClipDays, t)),
            ])
            .into_any_element(),
            heading(t("使用")).into_any_element(),
            card(vec![
                row(
                    t("回车或双击后直接粘贴到原窗口"),
                    None,
                    self.toggle("clip-paste", c.paste_on_activate, cx, |s, v| s.clipboard.paste_on_activate = v),
                ),
                row(
                    t("不记录这些程序复制的内容"),
                    Some(t("填写程序文件名，用逗号分隔")),
                    self.text_input(&self.excluded, 240.0),
                ),
            ])
            .into_any_element(),
        ];
        if !shelf_rows.is_empty() {
            elements.push(heading(t("顶部暂存架")).into_any_element());
            elements.push(card(shelf_rows).into_any_element());
        }
        elements
    }
}
