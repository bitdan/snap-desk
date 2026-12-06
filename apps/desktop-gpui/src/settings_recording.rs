//! 设置窗口“录屏”页：录制方式（录后编辑 / 直接保存）、保存格式、帧率与画质、倒计时、光标等录屏偏好。
//! 键鼠特效（点击光圈、尾迹、按键提示等）只在录后编辑的编辑窗口里添加，录制时不画进画面。
use super::*;

impl SettingsView {
    pub(super) fn recording_page(
        &self,
        s: &Settings,
        t: &dyn Fn(&str) -> String,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        use snap_core::recording::config::{EncodingPreference, OutputFormat, RecordingQuality};
        let e = &s.recording_export;
        let p = crate::recording::preferences();
        let mp4 = p.recording_format() == OutputFormat::Mp4;
        // 录后编辑一律录 MP4，导出时在编辑窗口里再选 MP4 或 GIF，这里不显示保存格式。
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
                {
                    // 120 FPS 总显示；没有高刷显示器时置灰不可选（选过的按 60 显示，录制也按 60）。
                    use snap_core::recording::refresh::HIGH_FPS;
                    let available = crate::recording::high_fps_available();
                    let current = if p.mp4_fps == HIGH_FPS && !available { 60 } else { p.mp4_fps };
                    let options = crate::recording::MP4_FRAME_RATES.into_iter().map(|v| (v, format!("{v} FPS"))).collect();
                    let unavailable = (!available).then(|| (HIGH_FPS, t(crate::recording::HIGH_FPS_UNAVAILABLE)));
                    self.segmented_core("rec-fps", current, options, unavailable, cx, |view, value, cx| {
                        view.change_recording(cx, move |p| p.mp4_fps = value);
                    })
                }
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
        let mut behavior = Vec::new();
        // 录制方式：只在支持录后编辑的平台显示（其他平台总是直接保存）。
        if snap_core::recording::cursor_sampler::supported() {
            behavior.push(row(
                t("录制方式"),
                None,
                self.rec_segmented("rec-mode", p.polish, vec![(true, t("录后编辑")), (false, t("直接保存"))], cx, |p, v| p.polish = v),
            ));
        }
        behavior.push(row(
            t("倒计时"),
            None,
            self.rec_segmented("rec-countdown", p.countdown, vec![(0, t("无延时")), (3, t("{0} 秒").replace("{0}", "3")), (5, t("{0} 秒").replace("{0}", "5"))], cx, |p, v| p.countdown = v),
        ));
        // 录后编辑时光标由编辑窗口重画（可在那里隐藏），这里不再显示“录制光标”。
        if !polish_on {
            behavior.push(row(t("录制光标"), None, self.rec_toggle("rec-cursor", p.capture_cursor, cx, |p, v| p.capture_cursor = v)));
        }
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
