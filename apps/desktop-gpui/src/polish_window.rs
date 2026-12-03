//! 美化窗口：美化录制完成后打开，左侧预览任意时刻的成品画面，右侧调整缩放、背景、外框与光标效果，
//! 确认后导出（参数随视频保存为 `原名.polish.json`，再次打开时恢复）。
//!
//! 预览与导出共用 core 的绘制（`snap_core::recording::polish::preview`），所见即所得。预览在后台生成，
//! 参数或时刻连续变化时只生成最后一次（代次号丢弃过期结果）。时间条由等宽格子组成，单击跳到该时刻，
//! 自动缩放的时段着色显示。同一时间只有一个美化窗口。
use gpui_kit::*;
use snap_core::recording::polish::{self, compose::GRADIENTS, Background, Params, Summary};
use std::{path::PathBuf, sync::Arc, time::Duration};

/// 时间条格数与预览防抖间隔。
const CELLS: usize = 48;
const DEBOUNCE: Duration = Duration::from_millis(120);
const PANEL: f32 = 268.0;
/// 背景可选的纯色：浅灰与深色。
const SOLIDS: [[u8; 3]; 2] = [[0xf3, 0xf4, 0xf6], [0x11, 0x18, 0x27]];

#[derive(Default)]
struct State(Option<AnyWindowHandle>);
impl Global for State {}

/// 命令行 `--polish <录屏.mp4>`：只接受带光标轨道的录屏（美化录制的产物）。
pub fn video_from_args(args: &[String]) -> Option<PathBuf> {
    let index = args.iter().position(|a| a == "--polish")?;
    let video = PathBuf::from(args.get(index + 1)?);
    if crate::polish_export::available(&video) {
        Some(video)
    } else {
        log::warn!("event=gpui.polish_cli_rejected reason=no_cursor_track");
        None
    }
}

/// 打开美化窗口；已打开时先关闭旧窗口。
pub fn open(cx: &mut App, video: PathBuf) {
    if let Some(handle) = cx.default_global::<State>().0.take() {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
    let language = crate::shell::settings(cx).appearance.language;
    let title = snap_core::i18n::for_language(&language, "美化录屏").to_owned();
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1000.0), px(640.0)), cx))),
        titlebar: Some(TitlebarOptions { title: Some(title.into()), ..Default::default() }),
        focus: true,
        show: true,
        kind: WindowKind::Normal,
        is_resizable: true,
        window_min_size: Some(size(px(720.0), px(480.0))),
        ..Default::default()
    };
    let params = Params::load(&video);
    match cx.open_window(options, |_, cx| {
        cx.new(|cx| {
            let mut view = PolishWindow {
                video,
                language,
                params,
                summary: None,
                time_ms: 0.0,
                preview: None,
                loading: true,
                error: None,
                generation: 0,
            };
            view.refresh(true, cx);
            view
        })
    }) {
        Ok(handle) => cx.default_global::<State>().0 = Some(handle.into()),
        Err(error) => crate::logging::event("gpui.polish_window_failed").message(&error).error(),
    }
}

struct PolishWindow {
    video: PathBuf,
    language: snap_core::settings::Language,
    params: Params,
    summary: Option<Summary>,
    time_ms: f64,
    preview: Option<Arc<RenderImage>>,
    loading: bool,
    error: Option<String>,
    /// 每次请求预览加一；后台结果代次不符时丢弃。
    generation: u64,
}

impl PolishWindow {
    fn t(&self, key: &'static str) -> String {
        snap_core::i18n::for_language(&self.language, key).to_owned()
    }

    /// 重新生成预览；`with_summary` 时同时刷新时长与缩放时段（缩放参数变化时需要）。
    fn refresh(&mut self, with_summary: bool, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.loading = true;
        let (video, params, time) = (self.video.clone(), self.params, self.time_ms);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            let current = this.update(cx, |view, _| view.generation == generation).unwrap_or(false);
            if !current {
                return;
            }
            let result = cx
                .background_executor()
                .spawn(async move {
                    let summary = if with_summary { Some(polish::summary(&video, &params)?) } else { None };
                    let frame = polish::preview(&video, &params, time)?;
                    let image = image::RgbaImage::from_raw(frame.width, frame.height, frame.data).ok_or("预览画面无效。")?;
                    // RenderImage 直接使用 BGRA，解码帧本身就是 BGRA，不必换通道。
                    Ok::<_, String>((summary, Arc::new(RenderImage::new(vec![image::Frame::new(image)]))))
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.generation != generation {
                    return;
                }
                view.loading = false;
                match result {
                    Ok((summary, image)) => {
                        if let Some(summary) = summary {
                            view.summary = Some(summary);
                        }
                        if let Some(old) = view.preview.replace(image) {
                            cx.drop_image(old, None);
                        }
                        view.error = None;
                    }
                    Err(error) => {
                        crate::logging::event("gpui.polish_preview_failed").message(&error).warn();
                        view.error = Some(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn change(&mut self, cx: &mut Context<Self>, update: impl FnOnce(&mut Params)) {
        let before = self.params;
        update(&mut self.params);
        if self.params == before {
            return;
        }
        if let Err(error) = self.params.save(&self.video) {
            crate::logging::event("gpui.polish_params_save_failed").message(&error).warn();
        }
        let zoom_changed = (before.zoom, before.zoom_scale) != (self.params.zoom, self.params.zoom_scale);
        self.refresh(zoom_changed, cx);
    }

    fn seek(&mut self, time_ms: f64, cx: &mut Context<Self>) {
        self.time_ms = time_ms;
        self.refresh(false, cx);
    }

    fn export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.params.save(&self.video);
        let (video, params) = (self.video.clone(), self.params);
        cx.defer(move |cx| crate::polish_export::start(cx, video, params));
        cx.global_mut::<State>().0 = None;
        window.remove_window();
    }
}

/// 选项按钮：选中时强调色底。
fn chip(id: impl Into<ElementId>, label: impl Into<SharedString>, on: bool) -> Stateful<Div> {
    let c = crate::theme::c();
    div()
        .id(id)
        .h(px(26.0))
        .px(px(10.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .text_xs()
        .cursor_pointer()
        .border_1()
        .border_color(rgb(if on { c.active_fg } else { c.border }))
        .text_color(rgb(if on { c.active_fg } else { c.text }))
        .bg(rgb(if on { c.active_bg } else { c.surface }))
        .hover(|s| s.bg(rgb(c.hover)))
        .child(label.into())
}

/// 背景色块：渐变两端色或纯色，选中时加粗边框。
fn swatch(id: impl Into<ElementId>, from: [u8; 3], to: [u8; 3], on: bool) -> Stateful<Div> {
    let color = |c: [u8; 3]| rgb(u32::from(c[0]) << 16 | u32::from(c[1]) << 8 | u32::from(c[2]));
    let border = crate::theme::c();
    div()
        .id(id)
        .size(px(30.0))
        .rounded(px(7.0))
        .cursor_pointer()
        .border_2()
        .border_color(rgb(if on { border.active_fg } else { border.border }))
        .bg(linear_gradient(135.0, linear_color_stop(color(from), 0.0), linear_color_stop(color(to), 1.0)))
}

fn clock(ms: f64) -> String {
    let seconds = (ms / 1000.0).max(0.0) as u64;
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

impl Render for PolishWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = crate::theme::c();
        let p = self.params;
        let duration = self.summary.as_ref().map_or(0.0, |s| s.duration_ms);
        let regions = self.summary.as_ref().map(|s| s.regions.clone()).unwrap_or_default();

        // 预览区：成品画面、加载与错误提示。
        let stage = div()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.0))
            .bg(rgb(0x18181b))
            .overflow_hidden()
            .children(self.preview.clone().map(|image| img(image).size_full().object_fit(ObjectFit::Contain)))
            .children(self.preview.is_none().then(|| {
                div().text_sm().text_color(rgb(0xa1a1aa)).child(self.error.clone().unwrap_or_else(|| self.t("正在生成预览…")))
            }));

        // 时间条：等宽格子，缩放时段着色，当前位置高亮；单击跳转。
        let cells = (0..CELLS).map(|i| {
            let start = duration * i as f64 / CELLS as f64;
            let end = duration * (i + 1) as f64 / CELLS as f64;
            let zoomed = regions.iter().any(|r| r.start_ms < end && r.end_ms > start);
            let current = duration > 0.0 && (start..end).contains(&self.time_ms.min(duration - 1.0));
            let middle = (start + end) / 2.0;
            div()
                .id(("polish-cell", i))
                .flex_1()
                .h(px(if current { 22.0 } else { 14.0 }))
                .rounded(px(2.0))
                .cursor_pointer()
                .bg(rgb(if current { c.active_fg } else if zoomed { 0x93c5fd } else { c.border }))
                .hover(|s| s.bg(rgb(c.muted)))
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.seek(middle, cx)))
        });
        let timeline = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(div().flex_1().h(px(24.0)).flex().items_center().gap(px(2.0)).children(cells))
            .child(
                div()
                    .w(px(96.0))
                    .text_xs()
                    .text_color(rgb(c.muted))
                    .child(format!("{} / {}", clock(self.time_ms), clock(duration))),
            );

        let section = |title: String| div().mt(px(14.0)).mb(px(6.0)).text_xs().font_weight(FontWeight::SEMIBOLD).text_color(rgb(c.muted)).child(title);
        let row = || div().flex().flex_wrap().gap(px(6.0));

        // 缩放。
        let mut zoom = row().child(chip("zoom-on", self.t("自动缩放"), p.zoom).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.zoom = !p.zoom))));
        if p.zoom {
            for (index, scale) in [1.5, 2.0, 2.5].into_iter().enumerate() {
                zoom = zoom.child(
                    chip(("zoom-scale", index), format!("{scale}×"), (p.zoom_scale - scale).abs() < 1e-9)
                        .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| v.change(cx, |p| p.zoom_scale = scale))),
                );
            }
            zoom = zoom.child(chip("zoom-follow", self.t("跟随光标"), p.follow).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.follow = !p.follow))));
        }

        // 背景：渐变与纯色。
        let mut backgrounds = row();
        for (index, (from, to)) in GRADIENTS.into_iter().enumerate() {
            backgrounds = backgrounds.child(
                swatch(("bg-gradient", index), from, to, p.background == Background::Gradient(index))
                    .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| v.change(cx, |p| p.background = Background::Gradient(index)))),
            );
        }
        for (index, color) in SOLIDS.into_iter().enumerate() {
            backgrounds = backgrounds.child(
                swatch(("bg-solid", index), color, color, p.background == Background::Solid(color))
                    .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| v.change(cx, |p| p.background = Background::Solid(color)))),
            );
        }

        // 外框：留白、圆角、阴影。
        let mut padding = row();
        for (index, (key, value)) in [("无", 0.0), ("小", 0.03), ("中", 0.06), ("大", 0.1)].into_iter().enumerate() {
            padding = padding.child(
                chip(("padding", index), self.t(key), (p.padding - value).abs() < 1e-9)
                    .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| v.change(cx, |p| p.padding = value))),
            );
        }
        let mut corners = row();
        for (index, (key, value)) in [("无", 0.0), ("小", 0.015), ("大", 0.03)].into_iter().enumerate() {
            corners = corners.child(
                chip(("radius", index), self.t(key), (p.radius - value).abs() < 1e-9)
                    .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| v.change(cx, |p| p.radius = value))),
            );
        }
        corners = corners.child(chip("shadow", self.t("阴影"), p.shadow).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.shadow = !p.shadow))));

        // 光标。
        let mut cursor_size = row();
        for (index, scale) in [1.0, 1.5, 2.0].into_iter().enumerate() {
            cursor_size = cursor_size.child(
                chip(("cursor-scale", index), format!("{scale}×"), (p.cursor_scale - scale).abs() < 1e-9)
                    .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| v.change(cx, |p| p.cursor_scale = scale))),
            );
        }
        let effects = row()
            .child(chip("smooth", self.t("平滑"), p.smooth).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.smooth = !p.smooth))))
            .child(chip("bounce", self.t("点击回弹"), p.bounce).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.bounce = !p.bounce))))
            .child(chip("sway", self.t("随速度倾斜"), p.sway).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.sway = !p.sway))))
            .child(chip("ripple", self.t("点击波纹"), p.ripple).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.ripple = !p.ripple))));

        let actions = div()
            .mt_auto()
            .pt(px(14.0))
            .flex()
            .gap(px(8.0))
            .child(chip("reset", self.t("恢复默认"), false).flex_1().on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| *p = Params::default()))))
            .child(
                chip("export", self.t("导出"), true)
                    .flex_1()
                    .on_click(cx.listener(|v, _: &ClickEvent, window, cx| v.export(window, cx))),
            );

        let panel = div()
            .id("polish-panel")
            .w(px(PANEL))
            .h_full()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .child(section(self.t("缩放")).mt(px(0.0)))
            .child(zoom)
            .child(section(self.t("背景")))
            .child(backgrounds)
            .child(section(self.t("留白")))
            .child(padding)
            .child(section(self.t("圆角")))
            .child(corners)
            .child(section(self.t("光标")))
            .child(cursor_size)
            .child(div().mt(px(6.0)).child(effects))
            .children(self.loading.then(|| div().mt(px(12.0)).text_xs().text_color(rgb(c.muted)).child(self.t("正在生成预览…"))))
            .child(actions);

        div()
            .size_full()
            .p(px(14.0))
            .flex()
            .gap(px(14.0))
            .bg(rgb(c.surface))
            .text_color(rgb(c.text))
            .child(div().flex_1().min_w(px(0.0)).h_full().flex().flex_col().gap(px(10.0)).child(stage).child(timeline))
            .child(panel)
    }
}

#[cfg(test)]
mod tests {
    use super::{clock, video_from_args};

    #[test]
    fn cli_accepts_only_recordings_with_a_cursor_track() {
        let dir = tempfile::tempdir().unwrap();
        let video = dir.path().join("录屏.mp4");
        std::fs::write(&video, b"").unwrap();
        let args = |path: &std::path::Path| vec!["--polish".to_string(), path.to_string_lossy().into_owned()];
        assert_eq!(video_from_args(&args(&video)), None, "没有光标轨道");
        std::fs::write(dir.path().join("录屏.cursor"), b"").unwrap();
        assert_eq!(video_from_args(&args(&video)), Some(video.clone()));
        assert_eq!(video_from_args(&["--polish".to_string()]), None);
        assert_eq!(video_from_args(&["--capture".to_string()]), None);
    }

    #[test]
    fn clock_shows_minutes_and_seconds() {
        assert_eq!(clock(0.0), "00:00");
        assert_eq!(clock(75_900.0), "01:15");
    }
}
