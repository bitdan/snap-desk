//! 美化导出的外壳：编辑窗口确认后在后台导出，右下角显示进度卡片（单击取消），
//! 完成后提示“美化完成”并可定位文件。导出本身在 `snap_core::recording::polish`，这里只负责线程与提示。
//!
//! 同时只运行一个导出；新的导出请求在上一个结束前忽略（记录日志）。
use gpui_kit::*;
use snap_core::recording::{config::EncodingPreference, cursor_track, polish};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc,
    },
    time::Duration,
};

const WIDTH: f32 = 340.0;
const HEIGHT: f32 = 68.0;
const MARGIN: f32 = 16.0;
const POLL: Duration = Duration::from_millis(200);

#[derive(Default)]
struct Running(Option<AnyWindowHandle>);
impl Global for Running {}

/// 释放空闲 GPU 设备的定时检查是否在运行；设备释放后检查随之结束，下次导出再启动。
#[derive(Default)]
struct GpuSweeper(bool);
impl Global for GpuSweeper {}

/// 每分钟检查一次导出用的 GPU 设备，空闲五分钟后释放（与 OCR 引擎一致）。
fn sweep_gpu(cx: &mut App) {
    if std::mem::replace(&mut cx.default_global::<GpuSweeper>().0, true) {
        return;
    }
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(Duration::from_secs(60)).await;
            let held = cx.background_executor().spawn(async { polish::release_idle_gpu() }).await;
            if !held {
                break;
            }
        }
        cx.update(|cx| cx.default_global::<GpuSweeper>().0 = false);
    })
    .detach();
}

/// 这段录像是否带光标轨道（即美化录制的产物）。
pub fn available(video: &std::path::Path) -> bool {
    cursor_track::sidecar_path(video).is_file()
}

struct Card {
    title: String,
    name: String,
    hint: String,
    /// 进度（0–1000），由导出线程写入。
    progress: Arc<AtomicU32>,
    cancel: Arc<AtomicBool>,
}

impl Render for Card {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let value = self.progress.load(Ordering::Relaxed).min(1000);
        let percent = value / 10;
        div()
            .id("polish-card")
            .size_full()
            .px(px(14.0))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(4.0))
            // 与保存提示同一套深色圆角框。
            .rounded(px(10.0))
            .bg(rgba(0x242330ed))
            .text_color(rgb(0xffffff))
            .cursor_pointer()
            .hover(|s| s.bg(rgba(0x2f2d3ef2)))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!("{} {percent}%", self.title))
                    .child(div().text_xs().font_weight(FontWeight::NORMAL).text_color(rgb(0xb7b4c8)).child(self.hint.clone())),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(0xb7b4c8))
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(self.name.clone()),
            )
            .child(
                div()
                    .h(px(4.0))
                    .w_full()
                    .rounded(px(2.0))
                    .bg(rgba(0xffffff26))
                    .child(div().h_full().rounded(px(2.0)).bg(rgb(0x60a5fa)).w(relative(value as f32 / 1000.0))),
            )
            .on_click(cx.listener(|card, _: &ClickEvent, _, _| {
                card.cancel.store(true, Ordering::Release);
            }))
    }
}

/// 按 `params` 开始美化导出 `video`；已有导出在运行时忽略。
pub fn start(cx: &mut App, video: PathBuf, params: polish::Params) {
    if cx.default_global::<Running>().0.is_some() {
        log::warn!("event=gpui.polish_skipped reason=busy");
        return;
    }
    let language = crate::shell::settings(cx).appearance.language;
    let t = |key: &str| snap_core::i18n::for_language(&language, key).to_owned();
    let progress = Arc::new(AtomicU32::new(0));
    let cancel = Arc::new(AtomicBool::new(false));
    let name = video.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let display = cx.primary_display();
    let Some(area) = display.as_ref().map(|d| d.visible_bounds()) else {
        return;
    };
    let origin = point(
        area.origin.x + area.size.width - px(WIDTH + MARGIN),
        area.origin.y + area.size.height - px(HEIGHT + MARGIN),
    );
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, size(px(WIDTH), px(HEIGHT))))),
        display_id: display.map(|d| d.id()),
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
    let card = Card {
        title: t("正在导出录屏"),
        name,
        hint: t("单击取消"),
        progress: progress.clone(),
        cancel: cancel.clone(),
    };
    let opened = cx.open_window(options, |window, cx| {
        // 去掉系统给无边框弹窗画的边框，只显示圆角卡片。
        crate::native::frameless(window);
        if let Err(error) = crate::native::set_topmost(window, true) {
            crate::logging::event("gpui.polish_topmost_failed").message(&error).warn();
        }
        cx.new(|_| card)
    });
    let handle: AnyWindowHandle = match opened {
        Ok(handle) => handle.into(),
        Err(error) => {
            crate::logging::event("gpui.polish_card_failed").message(&error).warn();
            return;
        }
    };
    cx.default_global::<Running>().0 = Some(handle);
    log::info!("event=gpui.polish_started");
    let started = std::time::Instant::now();
    let delete_original = params.delete_original;
    let job = {
        let (video, progress, cancel) = (video.clone(), progress.clone(), cancel.clone());
        cx.background_executor().spawn(async move {
            polish::export(&video, &params, EncodingPreference::Auto, &cancel, |value| {
                progress.store((value * 1000.0) as u32, Ordering::Relaxed);
            })
        })
    };
    cx.spawn(async move |cx| {
        // 导出期间定时刷新进度卡片；任务结束后再取结果。
        let ticker = async {
            loop {
                cx.background_executor().timer(POLL).await;
                cx.update(|cx| {
                    let _ = handle.update(cx, |_, window, _| window.refresh());
                });
            }
        };
        let result = futures::future::select(Box::pin(job), Box::pin(ticker)).await;
        let result = match result {
            futures::future::Either::Left((result, _)) => result,
            futures::future::Either::Right(_) => unreachable!("刷新循环不会结束"),
        };
        let cancelled = cancel.load(Ordering::Acquire);
        cx.update(|cx| {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
            cx.default_global::<Running>().0 = None;
            sweep_gpu(cx);
            match result {
                Ok(output) => {
                    log::info!("event=gpui.polish_finished elapsed_ms={}", started.elapsed().as_millis());
                    if delete_original {
                        match snap_core::trash::move_to_trash(&video) {
                            Ok(()) => {
                                snap_core::recording::sidecar::remove(&video);
                                log::info!("event=gpui.polish_original_trashed");
                            }
                            Err(error) => {
                                crate::logging::event("gpui.polish_trash_failed").message(&error).warn();
                                crate::toast::show(cx, "导出完成，原片未能移到回收站，已保留", output);
                                return;
                            }
                        }
                    }
                    crate::toast::show(cx, "导出完成，单击在文件夹中显示", output);
                }
                Err(_) if cancelled => log::info!("event=gpui.polish_cancelled"),
                Err(error) => {
                    crate::logging::event("gpui.polish_failed").message(&error).error();
                    crate::toast::show(cx, "导出失败，单击查看原录屏", video);
                }
            }
        });
    })
    .detach();
}
