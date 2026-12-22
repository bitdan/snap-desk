//! 设置窗口“常规”页（语言、主题、开机自启、配置导入导出），以及各页共用的目录行、普通开关和操作按钮。
use super::*;

impl SettingsView {
    pub(super) fn general_page(
        &self,
        s: &Settings,
        t: &dyn Fn(&str) -> String,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        // 文件与存储（日志目录在日志页）。
        let mut directories = Vec::new();
        let data = snap_core::paths::local_data_dir();
        let fixed: [(&'static str, Option<PathBuf>); 2] = [
            ("应用配置目录", crate::shell::settings_dir()),
            ("应用数据目录", data.clone()),
        ];
        for (index, (name, path)) in fixed.into_iter().enumerate() {
            directories.push(self.directory_row(("dir", index), t(name), path, None, t, cx));
        }
        for (index, folder) in [Folder::Captures, Folder::Recordings]
            .into_iter()
            .enumerate()
        {
            let path = folder.current(s).0;
            let name = match folder {
                Folder::Captures => "截图保存目录",
                Folder::Recordings => "录屏保存目录",
            };
            directories.push(self.directory_row(
                ("dir", 10 + index),
                t(name),
                path,
                Some(folder),
                t,
                cx,
            ));
        }
        let clipboard = std::env::var_os("SNAP_DESK_CLIPBOARD_DIR")
            .map(PathBuf::from)
            .or_else(|| data.as_ref().map(|d| d.join("clipboard")));
        for (index, (name, path)) in [
            (
                "滚动截图结果目录",
                snap_core::auto_save::scroll_results_dir(),
            ),
            ("剪贴板历史目录", clipboard),
        ]
        .into_iter()
        .enumerate()
        {
            directories.push(self.directory_row(("dir", 20 + index), t(name), path, None, t, cx));
        }
        let autostart_status = match self.autostart {
            Some(true) => div()
                .flex()
                .items_center()
                .gap(px(4.0))
                .text_xs()
                .text_color(rgb(col::success()))
                .child(
                    Icon::default()
                        .data(icons::CHECK)
                        .size(px(14.0))
                        .text_color(rgb(col::success())),
                )
                .child(t("已开启")),
            Some(false) => div()
                .text_xs()
                .text_color(rgb(col::muted()))
                .child(t("已关闭")),
            None => div()
                .text_xs()
                .text_color(rgb(col::muted()))
                .child(t("状态未读取")),
        };
        let include = self.include_secrets;
        vec![
            heading(t("外观与语言")).into_any_element(),
            card(vec![
                row(
                    t("主题"),
                    None,
                    self.segmented(
                        "theme",
                        match s.appearance.theme {
                            Theme::System => 0,
                            Theme::Light => 1,
                            Theme::Dark => 2,
                        },
                        vec![(0, t("跟随系统")), (1, t("浅色")), (2, t("深色"))],
                        cx,
                        |s, v| {
                            s.appearance.theme =
                                [Theme::System, Theme::Light, Theme::Dark][v].clone()
                        },
                    ),
                ),
                row(
                    t("语言"),
                    None,
                    self.select(
                        "language",
                        matches!(s.appearance.language, Language::English),
                        vec![(false, t("简体中文")), (true, "English".into())],
                        cx,
                        |s, english| {
                            s.appearance.language = if english {
                                Language::English
                            } else {
                                Language::Chinese
                            }
                        },
                    ),
                ),
            ])
            .into_any_element(),
            heading(t("启动")).into_any_element(),
            card(vec![row(
                t("开机自启"),
                None,
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .child(autostart_status)
                    .children(self.autostart.map(|on| {
                        self.plain_toggle("autostart", on, cx, |view, on, cx| {
                            view.set_autostart(on, cx)
                        })
                    })),
            )])
            .into_any_element(),
            // 更新、在线 OCR、翻译与资源下载共用。
            heading(t("网络")).into_any_element(),
            card(vec![row(
                t("网络代理"),
                Some(t("留空时使用系统代理；本机和内网地址始终直连")),
                self.text_input(&self.network_proxy, 240.0),
            )])
            .into_any_element(),
            // macOS 系统权限：屏幕录制、辅助功能、输入监控。
            div().children(self.permission_section(t, cx)).into_any_element(),
            heading(t("文件与存储")).into_any_element(),
            card(directories).into_any_element(),
            heading(t("配置备份")).into_any_element(),
            card(vec![
                row(
                    t("导入或导出全部设置"),
                    None,
                    div()
                        .flex()
                        .gap(px(8.0))
                        .child(
                            self.action_button("config-import", t("导入配置"), !self.transferring)
                                .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                    view.import_config(cx)
                                })),
                        )
                        .child(
                            self.action_button("config-export", t("导出配置"), !self.transferring)
                                .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                    view.export_config(cx)
                                })),
                        ),
                ),
                row(
                    t("导出时包含服务密钥"),
                    // 后果提示（明文密钥）属于 AGENTS.md 要求保留的风险说明，不按“设置行不写说明”删除。
                    Some(t("备份文件将含明文密钥，仅在自己的设备间迁移时使用。")),
                    switch("include-secrets", include, true).on_click(cx.listener(
                        move |view, _: &ClickEvent, _, cx| {
                            view.include_secrets = !include;
                            cx.notify();
                        },
                    )),
                ),
            ])
            .into_any_element(),
            note(t(if include {
                "导出包含服务密钥；不包含历史记录和图片视频。"
            } else {
                "默认不包含密钥、历史记录和图片视频。"
            }))
            .into_any_element(),
        ]
    }

    /// 文件与存储的一行：名称、等宽小字路径；打开、复制路径，保存目录另有选择与恢复默认。
    pub(super) fn directory_row(
        &self,
        id: (&'static str, usize),
        name: String,
        path: Option<PathBuf>,
        folder: Option<Folder>,
        t: &dyn Fn(&str) -> String,
        cx: &mut Context<Self>,
    ) -> Div {
        let text = path.as_ref().map(|p| p.display().to_string());
        let has = path.is_some();
        let mut actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap(px(6.0))
            .child(self.open_button((id.0, id.1 * 4), t("打开"), path.clone(), cx));
        let mut copy = button((id.0, id.1 * 4 + 1), t("复制路径"), ButtonKind::Ghost, has);
        if let Some(value) = text.clone() {
            copy = copy.on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
                view.error = None;
                view.notice = Some("目录路径已复制。".into());
                cx.notify();
            }));
        }
        actions = actions.child(copy);
        if let Some(folder) = folder {
            actions =
                actions
                    .child(
                        button((id.0, id.1 * 4 + 2), t("选择"), ButtonKind::Outline, true)
                            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                                view.choose_folder(folder, cx)
                            })),
                    )
                    .child(
                        button((id.0, id.1 * 4 + 3), t("恢复默认"), ButtonKind::Ghost, true)
                            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                                let settings = crate::shell::settings(cx);
                                let result = folder.configure(None, &settings);
                                view.report(result, cx);
                            })),
                    );
        }
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(16.0))
            .min_h(px(44.0))
            .py(px(7.0))
            .pr(px(12.0))
            .border_b_1()
            .border_color(rgb(col::sep()))
            .child(
                div()
                    .flex_1()
                    .min_w(px(220.0))
                    .flex()
                    .flex_col()
                    .child(name)
                    .child(
                        div()
                            .mt(px(2.0))
                            .text_size(px(11.0))
                            .line_height(relative(1.5))
                            .font_family("Consolas")
                            .text_color(rgb(col::muted()))
                            .child(text.unwrap_or_else(|| t("系统默认位置"))),
                    ),
            )
            .child(actions)
    }

    /// 不经设置保存的本地开关（登录项、导出选项）。
    pub(super) fn plain_toggle(
        &self,
        id: &'static str,
        on: bool,
        cx: &mut Context<Self>,
        change: impl Fn(&mut Self, bool, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        switch(id, on, false)
            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| change(view, !on, cx)))
    }

    pub(super) fn action_button(&self, id: &'static str, label: String, enabled: bool) -> Stateful<Div> {
        button(id, label, ButtonKind::Outline, enabled)
    }
}
