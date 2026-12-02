//! 设置窗口“快捷键”页：全局快捷键的录入、占用提示与恢复默认。
use super::*;

impl SettingsView {
    pub(super) fn shortcuts_page(
        &self,
        s: &Settings,
        t: &dyn Fn(&str) -> String,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let unavailable = crate::shell::unavailable_shortcuts(cx);
        let mut rows = Vec::new();
        for (index, (action, name, value)) in s.shortcuts.entries().into_iter().enumerate() {
            let capturing = self.capture.as_ref().filter(|c| c.action == action);
            let editing = capturing.is_some();
            // 按键框：每个键一个 kbd；录入中显示预览与帮助。
            let mut field = div()
                .id(("shortcut", index))
                .min_w(px(120.0))
                .h(px(26.0))
                .px(px(4.0))
                .flex()
                .items_center()
                .gap(px(3.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(rgb(if editing { col::accent() } else { col::line() }))
                .bg(rgb(if editing {
                    col::accent_soft()
                } else {
                    col::surface()
                }))
                .cursor_pointer()
                .hover(|s| s.border_color(rgb(col::muted())))
                .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                    view.begin_capture(action, window, cx)
                }));
            let placeholder = |text: String| {
                div()
                    .px(px(4.0))
                    .text_xs()
                    .text_color(rgb(col::muted()))
                    .child(text)
            };
            field = match capturing {
                Some(c) if c.preview.is_empty() => field.child(placeholder(t("请按快捷键…"))),
                Some(c) => field.child(placeholder(shortcut_label(&c.preview))),
                None if value.is_empty() => field.child(placeholder(t("未设置"))),
                None => field.children(value.split('+').map(|key| {
                    div()
                        .h(px(18.0))
                        .min_w(px(18.0))
                        .px(px(5.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(5.0))
                        .bg(rgb(col::hover()))
                        .text_size(px(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(key.to_owned())
                })),
            };
            let control = div()
                .flex()
                .flex_col()
                .items_end()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(field)
                        .children((!value.is_empty()).then(|| {
                            let text = col::text();
                            div()
                                .id(("shortcut-clear", index))
                                .size(px(18.0))
                                .flex()
                                .flex_none()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .bg(rgb(col::hover()))
                                .text_color(rgb(col::muted()))
                                .cursor_pointer()
                                .hover(move |s| s.text_color(rgb(text)))
                                .child(Icon::default().data(icons::X).size(px(12.0)))
                                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                                    view.change(cx, |s| set_shortcut(s, action, String::new()))
                                }))
                        })),
                )
                .children(editing.then(|| {
                    div()
                        .mt(px(4.0))
                        .text_size(px(11.0))
                        .text_color(rgb(col::muted()))
                        .child(t("单按 Esc 取消 · 单按 Backspace / Delete 禁用"))
                }));
            let label = div().flex().items_center().child(t(name)).children(
                unavailable.contains(&action).then(|| {
                    div()
                        .ml(px(8.0))
                        .text_xs()
                        .text_color(rgb(col::danger()))
                        .child(t("已被占用"))
                }),
            );
            rows.push(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(16.0))
                    .min_h(px(44.0))
                    .py(px(7.0))
                    .pr(px(12.0))
                    .border_b_1()
                    .border_color(rgb(col::sep()))
                    .child(label)
                    .child(control),
            );
        }
        let reset = div()
            .id("shortcuts-reset")
            .text_xs()
            .font_weight(FontWeight::NORMAL)
            .text_color(rgb(col::accent_fg()))
            .cursor_pointer()
            .child(t("恢复默认"))
            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                view.change(cx, |s| {
                    s.shortcuts = snap_core::settings::Shortcuts::default()
                })
            }));
        let mut elements = Vec::new();
        // Linux（Wayland 或全局快捷键不可用）：列出可在桌面/合成器里绑定的命令。
        if cfg!(target_os = "linux") {
            let support = snap_core::desktop_support::current();
            if support.shortcut_commands_needed() {
                let commands = s
                    .shortcuts
                    .entries()
                    .into_iter()
                    .map(|(action, name, _)| {
                        row(
                            t(name),
                            None,
                            div()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(4.0))
                                .bg(rgb(col::page_bg()))
                                .font_family("Consolas")
                                .text_xs()
                                .child(format!("{} --{}", support.command_line(), action.id())),
                        )
                    })
                    .collect();
                elements.push(heading(t("系统快捷键命令")).into_any_element());
                elements.push(card(commands).into_any_element());
            }
        }
        elements.extend([
            heading(t("全局快捷键")).child(reset).into_any_element(),
            card(rows).into_any_element(),
            heading(t("排查")).into_any_element(),
            card(self.probe_rows(t, cx)).into_any_element(),
        ]);
        elements
    }
}
