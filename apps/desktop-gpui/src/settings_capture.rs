//! 设置窗口“截图”页：截图后动作、延时、保存格式与 JPEG 质量、截图历史等选项。
use super::*;

impl SettingsView {
    pub(super) fn capture_page(
        &self,
        s: &Settings,
        t: &dyn Fn(&str) -> String,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let jpeg = s.export.format == ExportFormat::Jpeg;
        let mut export = vec![row(
            t("保存格式"),
            None,
            self.segmented(
                "export-format",
                s.export.format,
                vec![
                    (ExportFormat::Png, "PNG".into()),
                    (ExportFormat::Jpeg, "JPEG".into()),
                    (ExportFormat::Webp, "WebP".into()),
                    (ExportFormat::Pdf, "PDF".into()),
                ],
                cx,
                |s, v| s.export.format = v,
            ),
        )];
        if jpeg {
            export.push(row(
                t("JPEG 质量"),
                None,
                self.number(Number::JpegQuality, t),
            ));
        }
        export.push(row(
            t("文件名前缀"),
            snap_core::export::filename_from(
                &s.export,
                "20260101-120000",
                1920,
                1080,
                Some(&snap_core::export::Source { app: "chrome".into(), title: t("示例页面") }),
            )
                .ok()
                .map(|name| format!("{}{name}", t("示例："))),
            self.text_input(&self.capture_prefix, 180.0),
        ));
        export.push(row(
            t("文件名包含图片尺寸"),
            None,
            self.toggle(
                "export-dimensions",
                s.export.include_dimensions,
                cx,
                |s, v| s.export.include_dimensions = v,
            ),
        ));
        export.push(row(
            t("文件名包含进程名"),
            None,
            self.toggle("export-app", s.export.include_app, cx, |s, v| s.export.include_app = v),
        ));
        export.push(row(
            t("文件名包含窗口标题"),
            None,
            self.toggle("export-title", s.export.include_title, cx, |s, v| s.export.include_title = v),
        ));
        export.push(row(
            t("记住上次保存目录"),
            None,
            self.toggle(
                "export-remember",
                s.export.remember_directory,
                cx,
                |s, v| s.export.remember_directory = v,
            ),
        ));
        // 文件引用依赖 CF_HDROP，只在 Windows 提供。
        if cfg!(windows) {
            export.push(row(
                t("复制截图时附带图片文件"),
                Some(t("可直接粘贴到资源管理器；部分软件会因此粘贴成文件，而不是图片")),
                self.toggle("copy-file", s.export.copy_file, cx, |s, v| s.export.copy_file = v),
            ));
        }
        // 自动保存与快速保存（截图中 Shift+单击保存或 Ctrl/⌘+Shift+S）都存进“通用”页的截图保存目录。
        export.push(row(
            t("复制、贴图或滚动截图后自动保存"),
            None,
            self.toggle("auto-save", s.export.auto_save, cx, |s, v| s.export.auto_save = v),
        ));
        export.push(row(
            t("自动保存的截图保留"),
            None,
            self.segmented(
                "auto-clean",
                s.export.auto_clean_days,
                snap_core::settings::AUTO_CLEAN_DAYS
                    .into_iter()
                    .map(|days| (days, if days == 0 { t("永久") } else { t("{0} 天").replace("{0}", &days.to_string()) }))
                    .collect(),
                cx,
                |s, v| s.export.auto_clean_days = v,
            ),
        ));
        vec![
            hero(
                icons::CAMERA,
                t("区域截图"),
                None,
                s.shortcuts_enabled.then(|| s.shortcuts.capture.clone()),
                vec![
                    button("hero-capture", t("开始截图"), ButtonKind::Primary, true)
                        .on_click(|_, _, cx| {
                            crate::shell::run_action(cx, ShortcutAction::Capture, "settings")
                        })
                        .into_any_element(),
                ],
            )
            .into_any_element(),
            heading(t("截图")).into_any_element(),
            card(vec![
                row(
                    t("延时"),
                    None,
                    self.segmented(
                        "delay",
                        s.delay_seconds,
                        vec![(0, t("无延时")), (3, t("3 秒")), (5, t("5 秒"))],
                        cx,
                        |s, v| s.delay_seconds = v,
                    ),
                ),
                row(
                    t("截图包含光标"),
                    None,
                    self.toggle("cursor", s.screenshot_cursor, cx, |s, v| {
                        s.screenshot_cursor = v
                    }),
                ),
                row(
                    t("窗口 / 元素吸附"),
                    None,
                    self.toggle("snap", s.screenshot_snap, cx, |s, v| s.screenshot_snap = v),
                ),
                row(
                    t("沿用上次选区"),
                    None,
                    self.toggle("reuse", s.screenshot_reuse_last, cx, |s, v| {
                        s.screenshot_reuse_last = v
                    }),
                ),
                row(
                    t("截图历史"),
                    None,
                    self.number(Number::CaptureHistory, t),
                ),
                row(
                    t("重启后保留截图历史"),
                    None,
                    self.toggle("history-persist", s.screenshot_history_persist, cx, |s, v| {
                        s.screenshot_history_persist = v
                    }),
                ),
                row(
                    t("框选完成后"),
                    (s.screenshot_after != "none").then(|| {
                        t("按住 {0} 框选可保留工具栏").replace(
                            "{0}",
                            if cfg!(target_os = "macos") {
                                "⌘"
                            } else {
                                "Ctrl"
                            },
                        )
                    }),
                    self.select(
                        "after",
                        after_index(&s.screenshot_after),
                        vec![
                            (0, t("显示工具栏")),
                            (1, t("直接复制")),
                            (2, t("直接贴图")),
                            (3, t("直接保存")),
                        ],
                        cx,
                        |s, v| s.screenshot_after = AFTER[v].into(),
                    ),
                ),
            ])
            .into_any_element(),
            heading(t("文件与导出")).into_any_element(),
            card(export).into_any_element(),
        ]
    }
}
