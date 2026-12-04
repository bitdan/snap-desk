//! 设置窗口“录屏”页：保存格式、帧率与画质、倒计时、光标与按键显示等录屏偏好。
use super::*;

impl SettingsView {
    pub(super) fn recording_page(
        &self,
        s: &Settings,
        t: &dyn Fn(&str) -> String,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        use snap_core::recording::config::{EncodingPreference, KeyPosition, OutputFormat, RecordingQuality};
        let e = &s.recording_export;
        let p = crate::recording::preferences();
        let mp4 = p.recording_format() == OutputFormat::Mp4;
        // 美化录制一律录 MP4，导出时在美化窗口里再选 MP4 或 GIF，这里不显示保存格式。
        let polish_on = snap_core::recording::cursor_sampler::supported() && p.polish;
        // 视频与导出、录制行为。
        let mut video = Vec::new();
        if !polish_on {
            video.push(row(
                t("保存格式"),
                None,
                self.rec_segmented("rec-format", p.format, vec![(OutputFormat::Mp4, "MP4".into()), (OutputFormat::Gif, "GIF".into())], cx, |p, v| p.format = v),
            ));
        }
        video.push(row(
                t("帧率"),
                None,
                if mp4 {
                    self.rec_segmented("rec-fps", p.mp4_fps, vec![(30, "30 FPS".into()), (60, "60 FPS".into())], cx, |p, v| p.mp4_fps = v)
                } else {
                    self.rec_segmented("rec-fps", p.gif_fps, vec![(10, "10 FPS".into()), (20, "20 FPS".into())], cx, |p, v| p.gif_fps = v)
                },
        ));
        if mp4 {
            video.push(row(
                t("画质"),
                None,
                self.rec_segmented(
                    "rec-quality",
                    p.quality,
                    vec![(RecordingQuality::Economy, t("节省空间")), (RecordingQuality::Balanced, t("均衡")), (RecordingQuality::High, t("高清"))],
                    cx,
                    |p, v| {
                        p.quality = v;
                        p.mbps = None;
                    },
                ),
            ));
            video.push(row(
                t("编码方式"),
                None,
                self.rec_segmented(
                    "rec-encoding",
                    p.encoding,
                    vec![(EncodingPreference::Auto, t("自动编码")), (EncodingPreference::Software, t("软件兼容"))],
                    cx,
                    |p, v| p.encoding = v,
                ),
            ));
        }
        let behavior = vec![
            row(
                t("倒计时"),
                None,
                self.rec_segmented("rec-countdown", p.countdown, vec![(0, t("无延时")), (3, t("{0} 秒").replace("{0}", "3")), (5, t("{0} 秒").replace("{0}", "5"))], cx, |p, v| p.countdown = v),
            ),
            row(t("录制光标"), None, self.rec_toggle("rec-cursor", p.capture_cursor, cx, |p, v| p.capture_cursor = v)),
        ];
        let mut behavior = behavior;
        // 美化录制：只在支持的平台显示；说明它会接管光标与点击效果。
        if snap_core::recording::cursor_sampler::supported() {
            behavior.push(row(
                t("美化录制"),
                Some(t("画面不带光标，另存光标轨道，录完在美化窗口里调整并选择 MP4 或 GIF 导出（不含窗口录制）")),
                self.rec_toggle("rec-polish", p.polish, cx, |p, v| p.polish = v),
            ));
        }
        // 键鼠特效。
        let fx = &p.effects;
        let mut effects = Vec::new();
        for (index, (label, on)) in [("点击光圈", fx.clicks), ("鼠标移动尾迹", fx.movement), ("按住拖动轨迹", fx.drag), ("滚轮方向提示", fx.wheel)].into_iter().enumerate() {
            let id: &'static str = ["fx-clicks", "fx-movement", "fx-drag", "fx-wheel"][index];
            effects.push(row(
                t(label),
                None,
                self.rec_toggle(id, on, cx, move |p, v| match index {
                    0 => p.effects.clicks = v,
                    1 => p.effects.movement = v,
                    2 => p.effects.drag = v,
                    _ => p.effects.wheel = v,
                }),
            ));
        }
        effects.push(row(t("按键提示"), Some(t("不记录普通文字输入")), self.rec_toggle("fx-keyboard", fx.keyboard, cx, |p, v| p.effects.keyboard = v)));
        if fx.keyboard {
            effects.push(row(
                t("按键位置"),
                None,
                self.rec_segmented(
                    "fx-position",
                    fx.position,
                    vec![(KeyPosition::TopLeft, t("左上角")), (KeyPosition::BottomLeft, t("左下角")), (KeyPosition::BottomRight, t("右下角"))],
                    cx,
                    |p, v| p.effects.position = v,
                ),
            ));
        }
        if fx.keyboard || fx.clicks || fx.movement || fx.drag || fx.wheel {
            effects.push(row(
                t("效果尺寸"),
                None,
                self.rec_segmented("fx-size", fx.size, [16, 24, 32, 48, 64].into_iter().map(|v| (v, format!("{v} px"))).collect(), cx, |p, v| p.effects.size = v),
            ));
            effects.push(row(
                t("持续时间"),
                None,
                self.rec_segmented("fx-duration", fx.duration_ms, [400, 800, 1200, 2000].into_iter().map(|v| (v, format!("{v} ms"))).collect(), cx, |p, v| p.effects.duration_ms = v),
            ));
        }
        // 特效颜色：GPUI 没有原生取色控件，用色板（含各自的默认色）。
        const FX_COLORS: [[u8; 3]; 8] = [
            [64, 160, 255],
            [255, 112, 80],
            [190, 100, 255],
            [34, 197, 94],
            [250, 204, 21],
            [236, 72, 153],
            [255, 255, 255],
            [24, 24, 27],
        ];
        let colors: [(&str, [u8; 3], bool); 3] = [
            ("左键 / 移动 / 滚轮", fx.left_color, fx.clicks || fx.movement || fx.wheel),
            ("右键 / 拖动", fx.right_color, fx.clicks || fx.drag),
            ("双击", fx.double_color, fx.clicks),
        ];
        for (field, (label, current, shown)) in colors.into_iter().enumerate() {
            if !shown {
                continue;
            }
            let mut swatches = div().flex().items_center().gap(px(6.0));
            for (index, color) in FX_COLORS.into_iter().enumerate() {
                let selected = color == current;
                let value = (u32::from(color[0]) << 16) | (u32::from(color[1]) << 8) | u32::from(color[2]);
                swatches = swatches.child(
                    div()
                        .id(("fx-color", field * 16 + index))
                        .size(px(20.0))
                        .rounded_full()
                        .bg(rgb(value))
                        .border_2()
                        .border_color(rgb(if selected { col::accent() } else { col::border() }))
                        .cursor_pointer()
                        .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                            view.change_recording(cx, |p| match field {
                                0 => p.effects.left_color = color,
                                1 => p.effects.right_color = color,
                                _ => p.effects.double_color = color,
                            })
                        })),
                );
            }
            let hex = format!("#{:02X}{:02X}{:02X}", current[0], current[1], current[2]);
            effects.push(row(
                t(label),
                None,
                swatches.child(div().min_w(px(56.0)).text_xs().text_color(rgb(col::muted())).child(hex)),
            ));
        }
        // 美化录制：键鼠特效不画进画面，改在美化窗口里调整；这里只决定录制时要不要记下快捷键。
        if polish_on {
            effects = vec![
                row(
                    t("按键提示"),
                    Some(t("美化录制时只记下快捷键，样式在美化窗口里调整；不记录普通文字输入")),
                    self.rec_toggle("fx-keyboard", fx.keyboard, cx, |p, v| p.effects.keyboard = v),
                ),
                row(t("点击光圈、尾迹与滚轮提示"), Some(t("美化录制时在美化窗口的“光标”页里调整，录完也能随时改")), div()),
            ];
        }
        let reset = div()
            .id("fx-reset")
            .text_xs()
            .font_weight(FontWeight::NORMAL)
            .text_color(rgb(col::accent_fg()))
            .cursor_pointer()
            .child(t("恢复默认"))
            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.change_recording(cx, |p| p.effects = Default::default())));
        // 录屏进行中：主操作换成开始/暂停/恢复/停止并导出/取消并清理。
        use snap_core::recording::{Phase, RecordingAction};
        let control = |id: &'static str, label: &str, kind: ButtonKind, action: RecordingAction, cx: &mut Context<Self>| {
            button(id, t(label), kind, true)
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                    let result = crate::recording::control(cx, action);
                    view.report(result, cx);
                }))
                .into_any_element()
        };
        let record_actions = match crate::recording::phase(cx) {
            None => vec![button("hero-record", t("选择录制范围"), ButtonKind::Primary, true)
                .on_click(|_, _, cx| crate::shell::run_action(cx, ShortcutAction::Record, "settings"))
                .into_any_element()],
            Some(phase) => {
                let mut actions = Vec::new();
                if phase == Phase::Ready {
                    actions.push(control("rec-start", "开始录制", ButtonKind::Primary, RecordingAction::Start, cx));
                }
                if phase == Phase::Recording {
                    actions.push(control("rec-pause", "暂停", ButtonKind::Outline, RecordingAction::Pause, cx));
                }
                if phase == Phase::Paused {
                    actions.push(control("rec-resume", "恢复", ButtonKind::Outline, RecordingAction::Resume, cx));
                }
                if matches!(phase, Phase::Recording | Phase::Paused) {
                    actions.push(control("rec-stop", "停止并导出", ButtonKind::Primary, RecordingAction::Stop, cx));
                }
                if phase != Phase::Encoding {
                    actions.push(control("rec-cancel", "取消并清理", ButtonKind::Outline, RecordingAction::Cancel, cx));
                }
                actions
            }
        };
        vec![
            hero(
                icons::VIDEO,
                t("录屏"),
                None,
                s.shortcuts_enabled.then(|| s.shortcuts.record.clone()),
                record_actions,
            )
            .into_any_element(),
            heading(t("视频与导出")).into_any_element(),
            card(video).into_any_element(),
            heading(t("录制行为")).into_any_element(),
            card(behavior).into_any_element(),
            heading(t("键鼠特效")).child(reset).into_any_element(),
            card(effects).into_any_element(),
            heading(t("文件")).into_any_element(),
            card(vec![
                row(t("文件名前缀"), None, self.text_input(&self.recording_prefix, 180.0)),
                row(
                    t("文件名包含视频尺寸"),
                    None,
                    self.toggle("rec-dimensions", e.include_dimensions, cx, |s, v| s.recording_export.include_dimensions = v),
                ),
                row(
                    t("记住上次保存目录"),
                    None,
                    self.toggle("rec-remember", e.remember_directory, cx, |s, v| s.recording_export.remember_directory = v),
                ),
            ])
            .into_any_element(),
        ]
    }
}
