//! 识别结果窗口：文字识别（可编辑草稿）、二维码与条形码。截图与贴图共用。
//!
//! - 识别出内容后截图浮层即关闭；用底栏按钮复制文字或打开翻译窗口后，文字识别窗口也会关闭；
//! - OCR 严格使用设置中所选引擎（本地 PP-OCR、系统 OCR、WeChat OCR（实验性，仅 Windows x64）、在线服务），
//!   设置“自动复制”“自动合并换行”；
//! - “翻译文字”把当前草稿交给文字翻译窗口（`translation_window.rs`）；图片翻译在截图浮层与贴图上
//!   原地完成（`crate::inline_translate`），不经过本窗口；
//! - 原图支持缩放：滚轮或 Ctrl +/- 以光标（或中心）为锚点缩放，放大后左键拖动平移，双击或 Ctrl+0 还原；
//! - 二维码 / 条形码逐个列出格式与内容，只在用户确认后才打开 HTTP/HTTPS 链接。
//!
//! “翻译”快捷键先在前台应用复制选中文字（core `recognition::selected_text`；X11 读 PRIMARY 选区），
//! 再打开文字翻译窗口。
#[path = "recognition_ui.rs"]
mod ui;
use gpui_kit::{
    component::input::TextareaState,
    *,
};
use image::RgbaImage;
use snap_core::{
    recognition::{
        self,
        ocr::OcrResult,
        Engines,
        codes::CodeItem,
    },
    settings::Settings,
};
use std::{sync::Arc, time::Duration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Ocr,
    /// 图片翻译：截图的“截图后动作”与贴图菜单项，原地完成；识别窗口按文字识别打开。
    Translate,
    /// 二维码与条形码（沿用 `Qr` 名称，截图与贴图的入口不变）。
    Qr,
}

/// 本地 PP-OCR 与微信 OCR 连接在进程内共享；空闲五分钟后释放模型与连接。
struct SharedEngines(Arc<Engines>);
impl Global for SharedEngines {}

fn local_engine(cx: &mut App) -> Arc<Engines> {
    if let Some(engines) = cx.try_global::<SharedEngines>() {
        return engines.0.clone();
    }
    let local = Arc::new(Engines::default());
    cx.set_global(SharedEngines(local.clone()));
    // 定期检查空闲模型；只持有弱引用不必要：引擎随进程常驻，模型本身按空闲时间释放。
    let sweeper = local.clone();
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(Duration::from_secs(60)).await;
            sweeper.release_idle();
        }
    })
    .detach();
    local
}

/// 框选后要识别文字的截图一开始就在后台加载所选离线引擎，不等框选完成。
pub fn prewarm(cx: &mut App) {
    let settings = crate::shell::settings(cx);
    let engines = local_engine(cx);
    cx.background_executor().spawn(async move { engines.prewarm(&settings) }).detach();
}

/// “翻译”快捷键：记下前台窗口，后台复制其中选中的文字后打开文字翻译窗口；同一时间只执行一次。
pub fn translate_selection(cx: &mut App) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static RUNNING: AtomicBool = AtomicBool::new(false);
    if RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    // 必须在本程序任何窗口取得焦点之前读取前台窗口。
    let target = recognition::selected_text::foreground();
    cx.spawn(async move |cx| {
        let text = cx
            .background_executor()
            .spawn(async move {
                target
                    .and_then(|target| recognition::selected_text::copy(target, recognition::selected_text::clipboard_text))
                    .and_then(recognition::selected_text::validate)
            })
            .await;
        if let Err(error) = &text {
            // 未取得选区也允许手动输入；不以旧剪贴板内容作为自动翻译原文。
            log::info!("event=gpui.translate_selection_empty message={error}");
        }
        cx.update(|cx| open_text(cx, text.ok()));
        RUNNING.store(false, Ordering::Release);
    })
    .detach();
}

/// 打开文字翻译窗口（`translation_window.rs`）；带原文时立即发送翻译（快捷键划词即视为确认）。
pub fn open_text(cx: &mut App, text: Option<String>) -> bool {
    crate::translation_window::open(cx, text)
}

/// 贴图“选择文字”：在后台用设置中所选引擎识别图片，与识别结果窗口共用常驻的本地引擎；
/// 返回的任务交给调用方等待并建立文字层（`snap_core::recognition::text_layer`）。
pub fn recognize_text(cx: &mut App, image: Arc<RgbaImage>) -> Task<Result<OcrResult, String>> {
    let settings = crate::shell::settings(cx);
    let local = local_engine(cx);
    cx.background_executor().spawn(async move { recognition::recognize(&image, &settings, &local) })
}

/// 打开识别结果窗口并立即开始识别。
pub fn open(cx: &mut App, image: RgbaImage, mode: Mode) {
    let settings = crate::shell::settings(cx);
    let local = local_engine(cx);
    let size = size(px(920.0), px(580.0));
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size, cx))),
        titlebar: Some(TitlebarOptions {
            title: Some(title(&settings, mode).into()),
            ..Default::default()
        }),
        focus: true,
        show: true,
        kind: WindowKind::Normal,
        is_movable: true,
        is_resizable: true,
        is_minimizable: true,
        window_min_size: Some(gpui_kit::size(px(560.0), px(360.0))),
        ..Default::default()
    };
    let image = Arc::new(image);
    let result = cx.open_window(options, |window, cx| {
        cx.new(|cx| {
            let mut panel = Panel::new(Some(image), mode, settings, local, window, cx);
            panel.start(cx);
            panel
        })
    });
    match result {
        Ok(handle) => {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
            log::info!("event=gpui.recognition_opened mode={mode:?}");
        }
        Err(error) => crate::logging::event("gpui.recognition_open_failed").message(&error).error(),
    }
}

fn text(settings: &Settings, key: &'static str) -> String {
    snap_core::i18n::for_language(&settings.appearance.language, key).to_owned()
}

fn title(settings: &Settings, mode: Mode) -> String {
    text(
        settings,
        match mode {
            Mode::Ocr | Mode::Translate => "文字识别结果",
            Mode::Qr => "二维码 / 条形码识别",
        },
    )
}

struct Panel {
    /// 识别的图片；文字翻译窗口没有图片。
    image: Option<Arc<RgbaImage>>,
    preview: Option<Arc<RenderImage>>,
    mode: Mode,
    settings: Settings,
    local: Arc<Engines>,
    /// 识别结果草稿（可编辑）与原始识别结果。
    draft: Entity<TextareaState>,
    ocr: Option<OcrResult>,
    codes: Option<Vec<CodeItem>>,
    /// 待确认打开的码内链接（`codes` 的下标）。
    pending_link: Option<usize>,
    busy: Option<&'static str>,
    error: Option<String>,
    message: Option<String>,
    focus: FocusHandle,
    /// 识别结果首次就绪时填入草稿（需要窗口，留到下次渲染执行）。
    fill: Option<String>,
    /// 窗口置顶；新窗口为普通层级。
    pinned: bool,
    /// 显示左侧原图（“显示/隐藏原图”）。
    show_image: bool,
    /// 原图相对“适应窗口”的缩放倍数（≥ 1）与平移量（逻辑像素，相对原图栏中心）。
    zoom: f32,
    pan: (f32, f32),
    /// 拖动平移时上一次的指针位置（窗口坐标）。
    drag: Option<(f32, f32)>,
    /// 最近一次渲染的原图栏尺寸；原图栏位于窗口左上角，事件坐标可直接换算。
    view: (f32, f32),
}

impl Panel {
    fn new(
        image: Option<Arc<RgbaImage>>,
        mode: Mode,
        settings: Settings,
        local: Arc<Engines>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let preview = image.as_ref().map(|image| {
            let mut frame = (**image).clone();
            for pixel in frame.pixels_mut() {
                pixel.0.swap(0, 2);
            }
            Arc::new(RenderImage::new(vec![image::Frame::new(frame)]))
        });
        // 新窗口没有任何元素持有焦点时按键无处投递，Esc 关不掉窗口；先聚焦面板根节点，
        // 按键沿焦点路径冒泡到 `key`。点进文本框后焦点移入文本框，Esc 仍会冒泡上来。
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            image,
            preview,
            mode,
            draft: cx.new(|cx| TextareaState::new(window, cx)),
            settings,
            local,
            ocr: None,
            codes: None,
            pending_link: None,
            busy: None,
            error: None,
            message: None,
            focus,
            fill: None,
            pinned: false,
            show_image: true,
            zoom: 1.0,
            pan: (0.0, 0.0),
            drag: None,
            view: (0.0, 0.0),
        }
    }

    /// “适应窗口”时原图的显示比例（原图栏留 12 像素边距、底部留提示行）。
    fn fit_scale(&self) -> Option<f32> {
        let image = self.image.as_ref()?;
        let (width, height) = self.view;
        let k = ((width - 24.0) / image.width().max(1) as f32)
            .min((height - 48.0) / image.height().max(1) as f32)
            .min(1.0);
        (k > 0.0).then_some(k)
    }

    /// 以 `anchor`（窗口坐标；None 为原图栏中心）为不动点缩放；最大放大到原图像素的 8 倍。
    fn zoom_at(&mut self, factor: f32, anchor: Option<(f32, f32)>, cx: &mut Context<Self>) {
        let Some(fit) = self.fit_scale() else {
            return;
        };
        let next = (self.zoom * factor).clamp(1.0, (8.0 / fit).max(1.0));
        if (next - self.zoom).abs() < f32::EPSILON {
            return;
        }
        let (width, height) = self.view;
        let (ax, ay) = anchor.unwrap_or((width / 2.0, height / 2.0));
        let (cx0, cy0) = (ax - width / 2.0, ay - height / 2.0);
        let ratio = next / self.zoom;
        self.pan = (cx0 - (cx0 - self.pan.0) * ratio, cy0 - (cy0 - self.pan.1) * ratio);
        self.zoom = next;
        self.pan = self.clamped_pan();
        cx.notify();
    }

    fn reset_zoom(&mut self, cx: &mut Context<Self>) {
        self.zoom = 1.0;
        self.pan = (0.0, 0.0);
        self.drag = None;
        cx.notify();
    }

    /// 平移不超出原图边缘：原图比原图栏小的方向保持居中。
    fn clamped_pan(&self) -> (f32, f32) {
        let (Some(fit), Some(image)) = (self.fit_scale(), self.image.as_ref()) else {
            return (0.0, 0.0);
        };
        let k = fit * self.zoom;
        let (width, height) = self.view;
        let limit = |size: f32, view: f32| ((size * k - view) / 2.0).max(0.0);
        let lx = limit(image.width() as f32, width - 24.0);
        let ly = limit(image.height() as f32, height - 48.0);
        (self.pan.0.clamp(-lx, lx), self.pan.1.clamp(-ly, ly))
    }

    fn t(&self, key: &'static str) -> String {
        text(&self.settings, key)
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        match self.mode {
            Mode::Qr => self.scan_codes(cx),
            Mode::Ocr | Mode::Translate => self.recognize(cx),
        }
    }

    fn recognize(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(image) = self.image.clone() else {
            return;
        };
        self.busy = Some("正在识别文字…");
        self.error = None;
        self.message = None;
        let (settings, local) = (self.settings.clone(), self.local.clone());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { recognition::recognize(&image, &settings, &local) })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.busy = None;
                match result {
                    Ok(result) => {
                        log::info!(
                            "event=gpui.ocr_finished provider={} op={} lines={} elapsed_ms={}",
                            result.provider,
                            result.request_id,
                            result.lines.len(),
                            result.elapsed_ms
                        );
                        let text = recognition::ocr::initial_text(&result);
                        if text.trim().is_empty() {
                            panel.message = Some(panel.t("未识别到文字。"));
                        } else if result.auto_copy {
                            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                            panel.message = Some(panel.t("已复制识别文字"));
                        }
                        panel.fill = Some(text.clone());
                        panel.ocr = Some(result);
                    }
                    Err(error) => {
                        crate::logging::event("gpui.ocr_failed").message(&error).warn();
                        panel.error = Some(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 识别二维码 / 条形码；“重新识别”时清掉上次的提示与待确认链接（下标可能对应到新结果里的别的码）。
    fn scan_codes(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(image) = self.image.clone() else {
            return;
        };
        self.busy = Some("正在识别二维码 / 条形码…");
        self.error = None;
        self.message = None;
        self.pending_link = None;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { recognition::codes::decode(&image) })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.busy = None;
                match result {
                    Ok(items) => {
                        log::info!("event=gpui.codes_finished items={}", items.len());
                        if items.is_empty() {
                            panel.message = Some(panel.t("未识别到二维码或条形码。"));
                        }
                        panel.codes = Some(items);
                    }
                    Err(error) => {
                        log::warn!("event=gpui.codes_failed");
                        panel.error = Some(
                            snap_core::i18n::for_language(&panel.settings.appearance.language, &error).to_owned(),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 底栏按钮置灰时仍可能收到点击，执行前再检查当前草稿。
    fn ready_draft(&self, cx: &App) -> Option<String> {
        let text = self.draft.read(cx).value().to_string();
        (self.busy.is_none() && !text.trim().is_empty()).then_some(text)
    }

    /// 翻译窗口接收草稿后再关闭识别窗口，打开失败时保留手动修正的文字。
    fn open_translation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = self.ready_draft(cx) else {
            return;
        };
        if open_text(cx, Some(text)) {
            window.remove_window();
        } else {
            self.message = None;
            self.error = Some(self.t("无法打开翻译窗口。"));
            cx.notify();
        }
    }

    /// 复制后关闭窗口；置顶的窗口保留并提示“已复制”，可以接着复制别的内容。
    fn copy_and_close(&mut self, value: String, window: &mut Window, cx: &mut Context<Self>) {
        if value.trim().is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(value));
        if !self.pinned {
            window.remove_window();
            return;
        }
        self.message = Some(self.t("已复制"));
        self.error = None;
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = &event.keystroke.modifiers;
        if (modifiers.control || modifiers.platform) && self.show_image && self.preview.is_some() {
            match event.keystroke.key.as_str() {
                "=" | "+" => return self.zoom_at(1.25, None, cx),
                "-" => return self.zoom_at(0.8, None, cx),
                "0" => return self.reset_zoom(cx),
                _ => {}
            }
        }
        if event.keystroke.key == "escape" {
            if self.pending_link.take().is_some() {
                cx.notify();
            } else {
                window.remove_window();
            }
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use image::RgbaImage;
    use snap_core::{
        recognition::{self, Engines},
        settings::Settings,
    };

    #[test]
    fn system_ocr_returns_its_input_error() {
        let mut settings = Settings::default();
        settings.ocr.provider = recognition::ocr_config::SYSTEM_OCR_SELECTION.into();
        let result = recognition::recognize(&RgbaImage::new(0, 1), &settings, &Engines::default());
        assert_eq!(result.unwrap_err(), "OCR 选区不能为空。");
    }

    /// 需要本机 Vision 和系统字体；桌面目标已链接 Vision 框架。
    #[test]
    #[ignore]
    fn saved_system_ocr_selection_runs_apple_vision() {
        let mut settings = Settings::default();
        // 读入旧版保存的值，经过与截图和 CLI 相同的引擎调度入口。
        settings.ocr = serde_json::from_str(r#"{"provider":"windows-media"}"#).unwrap();
        let font = snap_core::pins::text::font_bytes(None).unwrap();
        let image = snap_core::text_image::render("Snap Desk 2026", &font, 640, 16_000_000).unwrap();
        let result = recognition::recognize(&image, &settings, &Engines::default()).unwrap();
        assert!(result.full_text.contains("2026"));
        assert!(result.lines.iter().any(|line| line.polygon.is_some()));
        let json = serde_json::to_value(result).unwrap();
        assert_eq!(json["selectedEngine"], "apple-vision");
        assert_eq!(json["provider"], "apple-vision");
    }
}
