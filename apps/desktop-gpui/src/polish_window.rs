//! 美化窗口：美化录制完成后打开，左侧预览任意时刻的成品画面，右侧调整缩放、背景、外框与光标效果，
//! 确认后导出（参数随视频保存为 `原名.polish.json`，再次打开时恢复）。
//!
//! 预览与导出共用 core 的绘制（`snap_core::recording::polish::preview`），所见即所得。预览在后台生成，
//! 参数或时刻连续变化时只生成最后一次（代次号丢弃过期结果）。时间条由等宽格子组成，单击跳到该时刻，
//! 自动缩放的时段着色显示；单击着色格子选中该缩放片段，可改倍率、调整起止、移动焦点或删除，
//! 也可在当前时刻添加片段。编辑过的片段随参数保存，“重新自动生成”恢复按点击推算。同一时间只有一个美化窗口。
//!
//! 播放：从当前时刻连续播放到裁剪结尾（core `polish::playback`，限宽限帧率、只有画面）；播放中单击时间条
//! 跳转、修改参数都会从当前时刻按新设置重新播放。
use gpui_kit::*;
use snap_core::recording::polish::{
    self,
    compose::GRADIENTS,
    playback::{Playback, Poll},
    zoom::Region,
    Aspect, Background, Emphasis, Format, Params, Summary,
};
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
                selected: None,
                playing: None,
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
    /// 选中的缩放片段（`summary.regions` 的下标）。
    selected: Option<usize>,
    /// 播放中的任务；丢弃即停止播放。
    playing: Option<Task<()>>,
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
        let (video, params, time) = (self.video.clone(), self.params.clone(), self.time_ms);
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
                            view.selected = view.selected.filter(|&i| i < summary.regions.len());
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
        let before = self.params.clone();
        update(&mut self.params);
        if self.params == before {
            return;
        }
        if let Err(error) = self.params.save(&self.video) {
            crate::logging::event("gpui.polish_params_save_failed").message(&error).warn();
        }
        let zoom_changed = (before.zoom, before.zoom_scale, &before.regions) != (self.params.zoom, self.params.zoom_scale, &self.params.regions);
        if self.playing.is_some() {
            // 播放中：时段可能变了，先刷新概要，再从当前时刻按新设置重新播放。
            if zoom_changed {
                self.refresh(true, cx);
            }
            self.play(cx);
        } else {
            self.refresh(zoom_changed, cx);
        }
    }

    /// 从当前时刻播放到裁剪结尾；已在结尾时从裁剪开头播放。
    fn play(&mut self, cx: &mut Context<Self>) {
        self.playing = None;
        let Some(duration) = self.summary.as_ref().map(|s| s.duration_ms) else { return };
        let (from, until) = self.params.trim(duration);
        let start = if self.time_ms < from || self.time_ms >= until - 100.0 { from } else { self.time_ms };
        let playback = Playback::start(&self.video, &self.params, start, until);
        self.generation += 1; // 丢弃尚未返回的单帧预览
        self.loading = false;
        self.playing = Some(cx.spawn(async move |this, cx| {
            let mut playback = playback;
            loop {
                let (back, poll) = cx
                    .background_executor()
                    .spawn(async move {
                        let poll = playback.next(Duration::from_millis(500));
                        (playback, poll)
                    })
                    .await;
                playback = back;
                let image = match poll {
                    Poll::Frame(at, frame) => image::RgbaImage::from_raw(frame.width, frame.height, frame.data).map(|image| (at, image)),
                    Poll::Waiting => continue,
                    Poll::Failed(error) => {
                        crate::logging::event("gpui.polish_playback_failed").message(&error).warn();
                        let _ = this.update(cx, |view, cx| {
                            view.error = Some(error);
                            cx.notify();
                        });
                        break;
                    }
                    Poll::Finished => break,
                };
                let Some((at, image)) = image else { continue };
                let alive = this
                    .update(cx, |view, cx| {
                        view.time_ms = at;
                        // RenderImage 直接使用 BGRA，解码帧本身就是 BGRA，不必换通道。
                        if let Some(old) = view.preview.replace(Arc::new(RenderImage::new(vec![image::Frame::new(image)]))) {
                            cx.drop_image(old, None);
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
            let _ = this.update(cx, |view, cx| {
                view.playing = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn toggle_play(&mut self, cx: &mut Context<Self>) {
        if self.playing.take().is_some() {
            // 暂停：停在当前时刻，补一张原尺寸的预览。
            self.refresh(false, cx);
        } else {
            self.play(cx);
        }
    }

    fn seek(&mut self, time_ms: f64, cx: &mut Context<Self>) {
        self.time_ms = time_ms;
        self.selected = self.regions().iter().position(|r| (r.start_ms..r.end_ms).contains(&time_ms));
        if self.playing.is_some() {
            self.play(cx);
        } else {
            self.refresh(false, cx);
        }
    }

    fn regions(&self) -> &[Region] {
        self.summary.as_ref().map_or(&[], |s| s.regions.as_slice())
    }

    /// 编辑缩放片段：第一次编辑时以当前自动结果为起点，之后保存为手动片段。
    /// 编辑后按时刻重新选中包含当前时刻的片段（片段可能被删除或重排）。
    fn edit_regions(&mut self, cx: &mut Context<Self>, update: impl FnOnce(&mut Vec<Region>, Option<usize>)) {
        let Some(summary) = self.summary.as_ref() else { return };
        let mut regions = self.params.regions.clone().unwrap_or_else(|| summary.regions.clone());
        let size = (f64::from(summary.size.0), f64::from(summary.size.1));
        let duration = summary.duration_ms;
        update(&mut regions, self.selected);
        polish::zoom::normalize(&mut regions, size, duration);
        let time = self.time_ms;
        self.selected = regions.iter().position(|r| (r.start_ms..r.end_ms).contains(&time));
        self.change(cx, |p| p.regions = Some(regions));
    }

    /// 在当前时刻添加 2 秒、2× 的片段，焦点为此刻光标位置。
    fn add_region(&mut self, cx: &mut Context<Self>) {
        let time = self.time_ms;
        let focus = match polish::cursor_at(&self.video, time) {
            Ok(focus) => focus,
            Err(error) => {
                self.error = Some(error);
                cx.notify();
                return;
            }
        };
        self.edit_regions(cx, |regions, _| {
            // 与已有片段重叠时让出位置：从当前片段结束处开始。
            let start = regions.iter().find(|r| (r.start_ms..r.end_ms).contains(&time)).map_or(time, |r| r.end_ms);
            regions.push(Region { start_ms: start, end_ms: start + 2000.0, focus, scale: 2.0 });
        });
    }

    fn move_focus_to_cursor(&mut self, cx: &mut Context<Self>) {
        let Ok(focus) = polish::cursor_at(&self.video, self.time_ms) else { return };
        self.edit_regions(cx, |regions, selected| {
            if let Some(region) = selected.and_then(|i| regions.get_mut(i)) {
                region.focus = focus;
            }
        });
    }

    fn export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.playing = None;
        let _ = self.params.save(&self.video);
        let (video, params) = (self.video.clone(), self.params.clone());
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

/// 精确到 0.1 秒，用于缩放片段起止。
fn clock_tenths(ms: f64) -> String {
    let tenths = (ms / 100.0).max(0.0).round() as u64;
    format!("{}:{:02}.{}", tenths / 600, tenths / 10 % 60, tenths % 10)
}

impl Render for PolishWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = crate::theme::c();
        let p = self.params.clone();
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
            let hit = regions.iter().position(|r| r.start_ms < end && r.end_ms > start);
            let zoomed = hit.is_some();
            let selected = hit.is_some() && hit == self.selected;
            let current = duration > 0.0 && (start..end).contains(&self.time_ms.min(duration - 1.0));
            let middle = (start + end) / 2.0;
            let (keep_from, keep_to) = self.params.trim(duration);
            let trimmed = duration > 0.0 && (end <= keep_from || start >= keep_to);
            div()
                .id(("polish-cell", i))
                .flex_1()
                .h(px(if current { 22.0 } else { 14.0 }))
                .rounded(px(2.0))
                .cursor_pointer()
                .bg(rgb(if current { c.active_fg } else if selected { 0x3b82f6 } else if zoomed { 0x93c5fd } else { c.border }))
                .hover(|s| s.bg(rgb(c.muted)))
                .opacity(if trimmed { 0.3 } else { 1.0 })
                .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.seek(middle, cx)))
        });
        let playing = self.playing.is_some();
        let play = chip("play", if playing { self.t("暂停") } else { self.t("播放") }, playing)
            .w(px(64.0))
            .on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.toggle_play(cx)));
        let timeline = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(play)
            .child(div().flex_1().h(px(24.0)).flex().items_center().gap(px(2.0)).children(cells))
            .child(
                div()
                    .w(px(96.0))
                    .text_xs()
                    .text_color(rgb(c.muted))
                    .child(format!("{} / {}", clock(self.time_ms), clock(duration))),
            );
        // 裁剪：以当前时刻为开头或结尾，变暗的格子不导出。
        let (keep_from, keep_to) = self.params.trim(duration);
        let trimming = self.params.trim_start_ms > 0.0 || self.params.trim_end_ms.is_some();
        let trim_row = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(chip("trim-start", self.t("设为开头"), false).on_click(cx.listener(|v, _: &ClickEvent, _, cx| {
                let time = v.time_ms;
                v.change(cx, |p| p.trim_start_ms = time)
            })))
            .child(chip("trim-end", self.t("设为结尾"), false).on_click(cx.listener(|v, _: &ClickEvent, _, cx| {
                let time = v.time_ms;
                v.change(cx, |p| p.trim_end_ms = Some(time))
            })))
            .children(trimming.then(|| {
                chip("trim-clear", self.t("清除裁剪"), false).on_click(cx.listener(|v, _: &ClickEvent, _, cx| {
                    v.change(cx, |p| {
                        p.trim_start_ms = 0.0;
                        p.trim_end_ms = None;
                    })
                }))
            }))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(c.muted))
                    .child(format!("{} {}", self.t("导出时长"), clock(keep_to - keep_from))),
            );

        let section = |title: String| div().mt(px(14.0)).mb(px(6.0)).text_xs().font_weight(FontWeight::SEMIBOLD).text_color(rgb(c.muted)).child(title);
        let row = || div().flex().flex_wrap().gap(px(6.0));

        // 缩放。
        let mut zoom = row().child(chip("zoom-on", self.t("自动缩放"), p.zoom).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.zoom = !p.zoom))));
        if p.zoom {
            // 强调方式：推近镜头，或镜头不动只聚光（保留整体画面）。
            zoom = zoom
                .child(chip("emphasis-zoom", self.t("推近"), p.emphasis == Emphasis::Zoom).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.emphasis = Emphasis::Zoom))))
                .child(chip("emphasis-spotlight", self.t("聚光"), p.emphasis == Emphasis::Spotlight).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.emphasis = Emphasis::Spotlight))));
            for (index, scale) in [1.25, 1.5, 1.8, 2.2].into_iter().enumerate() {
                zoom = zoom.child(
                    chip(("zoom-scale", index), format!("{scale}×"), (p.zoom_scale - scale).abs() < 1e-9)
                        .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| v.change(cx, |p| p.zoom_scale = scale))),
                );
            }
            // 缩放速度：慢、中、快。
            for (index, (key, speed)) in [("慢", 0.6), ("中", 1.0), ("快", 1.5)].into_iter().enumerate() {
                zoom = zoom.child(
                    chip(("zoom-speed", index), format!("{} {}", self.t("速度"), self.t(key)), (p.zoom_speed - speed).abs() < 1e-9)
                        .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| v.change(cx, |p| p.zoom_speed = speed))),
                );
            }
            zoom = zoom
                .child(chip("zoom-follow", self.t("跟随光标"), p.follow).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.follow = !p.follow))))
                .child(chip("zoom-blur", self.t("运动模糊"), p.motion_blur).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.motion_blur = !p.motion_blur))));
        }

        // 缩放片段：添加、重新自动生成；选中片段时可改倍率、起止、焦点或删除。
        let mut spans = div().flex().flex_col().gap(px(6.0));
        if p.zoom {
            let mut global = row().child(chip("span-add", self.t("在此处添加"), false).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.add_region(cx))));
            if p.regions.is_some() {
                global = global.child(
                    chip("span-auto", self.t("重新自动生成"), false).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.regions = None))),
                );
            }
            spans = spans.child(global);
            if let Some(region) = self.selected.and_then(|i| regions.get(i)).copied() {
                spans = spans.child(
                    div()
                        .text_xs()
                        .text_color(rgb(c.muted))
                        .child(format!("{} – {}", clock_tenths(region.start_ms), clock_tenths(region.end_ms))),
                );
                let mut scales = row();
                for (index, scale) in [1.25, 1.5, 2.0, 2.5, 3.0].into_iter().enumerate() {
                    scales = scales.child(
                        chip(("span-scale", index), format!("{scale}×"), (region.scale - scale).abs() < 1e-9).on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                            v.edit_regions(cx, |regions, selected| {
                                if let Some(r) = selected.and_then(|i| regions.get_mut(i)) {
                                    r.scale = scale;
                                }
                            })
                        })),
                    );
                }
                let mut timing = row();
                for (index, (key, start_delta, end_delta)) in
                    [("开始提前", -500.0, 0.0), ("开始推后", 500.0, 0.0), ("结束提前", 0.0, -500.0), ("结束推后", 0.0, 500.0)].into_iter().enumerate()
                {
                    timing = timing.child(chip(("span-time", index), self.t(key), false).on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                        v.edit_regions(cx, |regions, selected| {
                            if let Some(r) = selected.and_then(|i| regions.get_mut(i)) {
                                r.start_ms += start_delta;
                                r.end_ms += end_delta;
                            }
                        })
                    })));
                }
                spans = spans.child(scales).child(timing).child(
                    row()
                        .child(chip("span-focus", self.t("焦点移到此刻光标"), false).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.move_focus_to_cursor(cx))))
                        .child(chip("span-delete", self.t("删除片段"), false).on_click(cx.listener(|v, _: &ClickEvent, _, cx| {
                            v.edit_regions(cx, |regions, selected| {
                                if let Some(i) = selected.filter(|&i| i < regions.len()) {
                                    regions.remove(i);
                                }
                            })
                        }))),
                );
            } else if !regions.is_empty() {
                spans = spans.child(div().text_xs().text_color(rgb(c.muted)).child(self.t("单击时间条上的蓝色片段进行编辑")));
            }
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

        // 输出：画面比例、格式与 GIF 帧率。
        let mut aspects = row();
        for (index, (label, aspect)) in [
            (self.t("原始"), Aspect::Source),
            ("16:9".to_string(), Aspect::Wide),
            ("1:1".to_string(), Aspect::Square),
            ("9:16".to_string(), Aspect::Portrait),
            ("4:3".to_string(), Aspect::Classic),
        ]
        .into_iter()
        .enumerate()
        {
            aspects = aspects.child(
                chip(("aspect", index), label, p.aspect == aspect).on_click(cx.listener(move |v, _: &ClickEvent, _, cx| v.change(cx, |p| p.aspect = aspect))),
            );
        }
        let mut formats = row()
            .child(chip("format-mp4", "MP4", p.format == Format::Mp4).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.format = Format::Mp4))))
            .child(chip("format-gif", "GIF", p.format == Format::Gif).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.format = Format::Gif))));
        if p.format == Format::Gif {
            for (index, fps) in [10u32, 15, 20].into_iter().enumerate() {
                formats = formats.child(
                    chip(("gif-fps", index), format!("{fps} FPS"), p.gif_fps == fps).on_click(cx.listener(move |v, _: &ClickEvent, _, cx| v.change(cx, |p| p.gif_fps = fps))),
                );
            }
        }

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
            .children(p.zoom.then(|| section(self.t("缩放片段"))))
            .child(spans)
            .child(section(self.t("背景")))
            .child(backgrounds)
            .child(section(self.t("留白")))
            .child(padding)
            .child(section(self.t("圆角")))
            .child(corners)
            .child(section(self.t("光标")))
            .child(cursor_size)
            .child(div().mt(px(6.0)).child(effects))
            .child(section(self.t("输出")))
            .child(aspects)
            .child(div().mt(px(6.0)).child(formats))
            .children(self.loading.then(|| div().mt(px(12.0)).text_xs().text_color(rgb(c.muted)).child(self.t("正在生成预览…"))))
            .child(actions);

        div()
            .size_full()
            .p(px(14.0))
            .flex()
            .gap(px(14.0))
            .bg(rgb(c.surface))
            .text_color(rgb(c.text))
            .child(div().flex_1().min_w(px(0.0)).h_full().flex().flex_col().gap(px(10.0)).child(stage).child(timeline).child(trim_row))
            .child(panel)
    }
}

#[cfg(test)]
mod tests {
    use super::{clock, clock_tenths, video_from_args};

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
        assert_eq!(clock_tenths(3_240.0), "0:03.2");
        assert_eq!(clock_tenths(75_960.0), "1:16.0");
    }
}
