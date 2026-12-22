//! 截图导出：复制、贴图、识别、保存（含另存为对话框、快速保存与自动保存），
//! 以及保存取消后重新打开浮层。都在后台线程合成选区，主线程只负责收尾。
use super::*;

/// 取出待导出的选区、源图与标注并标记忙碌；没有选区、已在导出、文字输入或栅格化未完成时返回 None。
pub(super) fn begin_export(cx: &mut App) -> Option<(Entity<Session>, Arc<RgbaImage>, Rect, Vec<Annotation>, Option<Shape>)> {
    let session = current(cx)?;
    let (image, rect, shapes, mask) = {
        let s = session.read(cx);
        if s.busy || s.editor.pending || s.editor.text.is_some() {
            return None;
        }
        (s.image.clone(), s.selection?, s.editor.shapes().to_vec(), s.active_shape().cloned())
    };
    session.update(cx, |s, _| {
        // 未完成的笔画不导出。
        s.editor.abort();
        s.sync();
        s.busy = true;
    });
    Some((session, image, rect, shapes, mask))
}

pub(crate) fn png(image: &RgbaImage) -> Result<Vec<u8>, String> {
    use image::{codecs::png, ImageEncoder};
    let mut bytes = Vec::new();
    // 剪贴板用快速压缩：体积略大但编码快，粘贴目标不在乎压缩率。
    png::PngEncoder::new_with_quality(&mut bytes, png::CompressionType::Fast, png::FilterType::Adaptive)
        .write_image(image.as_raw(), image.width(), image.height(), image::ExtendedColorType::Rgba8)
        .map_err(|e| format!("图片编码失败：{e}"))?;
    Ok(bytes)
}

/// 复制选区到剪贴板。`owner` 是 Windows 剪贴板所有者窗口（当前浮层），复制完成后才关闭浮层。
pub(super) fn copy(cx: &mut App, owner: isize) {
    let Some((session, image, rect, shapes, mask)) = begin_export(cx) else {
        return;
    };
    // 附带文件只在 Windows 支持：文件名规则同保存，来源窗口在浮层关闭前取。
    let export = crate::shell::settings(cx).export;
    let named = (cfg!(windows) && export.copy_file).then(|| (export, session.read(cx).source_for(rect)));
    cx.spawn(async move |cx| {
        let encoded = cx
            .background_executor()
            .spawn(async move {
                let image = snap_core::capture::compose_shaped(&image, rect, &shapes, mask.as_ref())?;
                let png = png(&image)?;
                let file = named.and_then(|(export, source)| copied_file(&image, &png, export, source.as_ref()));
                Ok::<_, String>((image, png, file))
            })
            .await;
        cx.update(|cx| {
            let result =
                encoded.and_then(|(image, png, file)| write_capture(cx, owner, &image, png, file).map(|_| image));
            match result {
                Ok(image) => {
                    let (width, height) = image.dimensions();
                    log::info!("event=gpui.capture_copied width={width} height={height}");
                    auto_save(cx, Arc::new(image));
                    remember(cx);
                    finish(cx);
                }
                Err(error) => {
                    session.read(cx).report("gpui.capture_copy_failed").field("rect", rect_text(rect)).message(&error).error();
                    session.update(cx, |s, _| s.busy = false);
                }
            }
        });
    })
    .detach();
}

/// 写出复制时附带的 PNG 文件；失败只记录，图片照常复制。
fn copied_file(
    image: &RgbaImage,
    png: &[u8],
    export: ExportSettings,
    source: Option<&snap_core::export::Source>,
) -> Option<std::path::PathBuf> {
    let export = ExportSettings { format: snap_core::settings::ExportFormat::Png, ..export };
    let stamp = snap_core::export::timestamp();
    snap_core::export::filename_from(&export, &stamp, image.width(), image.height(), source)
        .and_then(|name| snap_core::clipboard::copied_file::write(&name, png))
        .inspect_err(|error| crate::logging::event("gpui.copied_file_failed").message(error).warn())
        .ok()
}

#[cfg(windows)]
fn write_capture(
    _cx: &App,
    owner: isize,
    image: &RgbaImage,
    png: Vec<u8>,
    file: Option<std::path::PathBuf>,
) -> Result<(), String> {
    let file = file.as_deref().and_then(|path| path.to_str());
    snap_core::clipboard::windows_image::copy_png_with_file(owner, image, &png, file)
}

#[cfg(not(windows))]
fn write_capture(
    cx: &App,
    owner: isize,
    image: &RgbaImage,
    png: Vec<u8>,
    _file: Option<std::path::PathBuf>,
) -> Result<(), String> {
    write_clipboard(cx, owner, image, png)
}

#[cfg(windows)]
pub(crate) fn write_clipboard(_cx: &App, owner: isize, image: &RgbaImage, png: Vec<u8>) -> Result<(), String> {
    // 同时写 PNG 与保留 alpha 的 DIBV5，兼容只认位图的老程序。
    snap_core::clipboard::windows_image::copy_png(owner, image, &png)
}

#[cfg(not(windows))]
pub(crate) fn write_clipboard(cx: &App, _owner: isize, _image: &RgbaImage, png: Vec<u8>) -> Result<(), String> {
    cx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(ImageFormat::Png, png)));
    Ok(())
}

/// 把选区贴到屏幕上：图片首像素对准选区原位置，然后结束截图。
/// 截图中按全局贴图键、工具栏“贴图”或“截图后动作 = 贴图”都走这里。
pub fn pin(cx: &mut App) {
    pin_with(cx, None);
}

/// 画中画：贴出后持续显示选中的窗口或屏幕区域的实时画面（来源见 `live_source`，显示见 `pins::create_mirror`）。
pub(super) fn mirror_pin(cx: &mut App) {
    let source = current(cx).and_then(|session| live_source(session.read(cx)));
    if let Some(source) = source {
        pin_with(cx, Some(source));
    }
}

pub(super) fn pin_with(cx: &mut App, mirror: Option<snap_core::capture::LiveSource>) {
    let Some((session, image, rect, shapes, mask)) = begin_export(cx) else {
        return;
    };
    // 自动保存的那一份带上标注（贴图本身的标注仍可编辑，底图不合成）。
    let annotated = crate::shell::settings(cx).export.auto_save.then(|| (image.clone(), shapes.clone(), mask.clone()));
    // 贴图保留可编辑的标注：底图不合成，标注坐标换算到贴图图像（减去选区原点）。
    let (ox, oy) = (f64::from(rect.x), f64::from(rect.y));
    let shapes: Vec<Annotation> = shapes
        .iter()
        .map(|s| {
            snap_core::annotations::edit::map_shape(s, |p| ImagePoint {
                x: p.x - ox,
                y: p.y - oy,
            })
        })
        .collect();
    let (origin, scale, logical) = {
        let s = session.read(cx);
        let global = (s.origin.0 + rect.x as i32, s.origin.1 + rect.y as i32);
        // 选区所在屏：包含选区左上角的那块（跨屏选区按左上角所在屏贴图）。
        let display = s
            .displays
            .iter()
            .find(|d| {
                global.0 >= d.x
                    && global.1 >= d.y
                    && global.0 < d.x + d.width as i32
                    && global.1 < d.y + d.height as i32
            })
            .or(s.displays.first())
            .cloned();
        let scale = display.as_ref().map(|d| d.scale).unwrap_or(1.0);
        let logical = display.map(|d| {
            let k = d.scale as f32;
            Bounds::new(
                point(px(d.x as f32 / k), px(d.y as f32 / k)),
                size(px(d.width as f32 / k), px(d.height as f32 / k)),
            )
        });
        (global, scale, logical)
    };
    let displays = cx.displays();
    let display = logical.and_then(|logical| match_display(&displays, logical).map(|d| d.id()));
    cx.spawn(async move |cx| {
        let composed = cx
            .background_executor()
            .spawn(async move { snap_core::capture::compose_shaped(&image, rect, &[], mask.as_ref()) })
            .await;
        cx.update(|cx| {
            let mirrored = mirror.is_some();
            let result = composed.and_then(|image| {
                let placement = crate::pins::Placement::Source { origin, scale, display };
                match mirror {
                    Some(source) => crate::pins::create_mirror(cx, image, shapes, placement, source),
                    None => crate::pins::create(cx, image, shapes, placement, None),
                }
            });
            match result {
                Ok(()) => {
                    log::info!("event=gpui.capture_pinned width={} height={} mirror={mirrored}", rect.width, rect.height);
                    if let Some((source, shapes, mask)) = annotated {
                        auto_save_composed(cx, source, rect, shapes, mask);
                    }
                    remember(cx);
                    finish(cx);
                }
                Err(error) => {
                    session.read(cx).report("gpui.capture_pin_failed").field("rect", rect_text(rect)).message(&error).error();
                    session.update(cx, |s, _| s.busy = false);
                }
            }
        });
    })
    .detach();
}

/// 识别选区：文字识别与翻译用原始像素（标注可能遮挡文字），二维码 / 条形码包含标注。
/// 识别在结果窗口中进行；浮层随即关闭，结果窗口独立存活。
pub fn recognize(cx: &mut App, mode: RecognitionMode) {
    let Some((session, image, rect, shapes, mask)) = begin_export(cx) else {
        return;
    };
    let shapes = if mode == RecognitionMode::Qr { shapes } else { Vec::new() };
    cx.spawn(async move |cx| {
        let composed = cx
            .background_executor()
            .spawn(async move { snap_core::capture::compose_shaped(&image, rect, &shapes, mask.as_ref()) })
            .await;
        cx.update(|cx| match composed {
            Ok(image) => {
                log::info!("event=gpui.capture_recognize mode={mode:?} width={} height={}", rect.width, rect.height);
                finish(cx);
                crate::recognition::open(cx, image, mode);
            }
            Err(error) => {
                session.read(cx).report("gpui.capture_recognize_failed").field("rect", rect_text(rect)).message(&error).error();
                session.update(cx, |s, _| s.busy = false);
            }
        });
    })
    .detach();
}

/// 截图翻译：在浮层里原地完成——识别原始像素（标注不参与），按段落翻译，再把译文作为一组标注
/// 盖在原文位置（见 `crate::inline_translate`）。浮层保持打开，译文可以撤销、移动、双击改字，
/// 再复制、保存或贴图。
pub fn translate(cx: &mut App) {
    let Some((session, image, rect, _shapes, mask)) = begin_export(cx) else {
        return;
    };
    let settings = crate::shell::settings(cx);
    // 未配置翻译服务时立即提示，不必先识别。
    let (ai, keys) = match crate::inline_translate::config(&settings) {
        Ok(config) => config,
        Err(error) => {
            session.update(cx, |s, cx| {
                s.busy = false;
                s.editor.error = Some(error);
                cx.notify();
            });
            return;
        }
    };
    session.update(cx, |s, cx| {
        s.notice = Some(s.text("正在识别并翻译…"));
        s.editor.error = None;
        cx.notify();
    });
    let origin = (f64::from(rect.x), f64::from(rect.y));
    cx.spawn(async move |cx| {
        let composed = cx
            .background_executor()
            .spawn(async move { snap_core::capture::compose_shaped(&image, rect, &[], mask.as_ref()) })
            .await;
        let blocks = match composed {
            Ok(image) => crate::inline_translate::blocks(cx, Arc::new(image), ai, keys, origin).await,
            Err(error) => Err(error),
        };
        cx.update(|cx| {
            // 期间按 Esc 关闭了浮层或开始了新的截图：不再写回。
            if current(cx).is_none_or(|c| c != session) {
                return;
            }
            let blocks = match blocks {
                Ok(blocks) => blocks,
                Err(error) => return translate_failed(cx, &session, error),
            };
            let job = session.update(cx, |s, cx| {
                s.busy = false;
                s.notice = None;
                let job = s.editor.translation_overlay(blocks);
                s.sync();
                cx.notify();
                job
            });
            log::info!("event=gpui.capture_translate_inline width={} height={}", rect.width, rect.height);
            if let Some(job) = job {
                run_job(cx, session, job);
            }
        });
    })
    .detach();
}

fn translate_failed(cx: &mut App, session: &Entity<Session>, error: String) {
    session.read(cx).report("gpui.capture_translate_failed").message(&error).warn();
    session.update(cx, |s, cx| {
        s.busy = false;
        s.notice = None;
        s.editor.error = Some(error);
        cx.notify();
    });
}

/// 保存选区。置顶浮层会挡住系统保存对话框，因此先关闭浮层但保留会话；取消或失败时重新打开浮层，
/// 选区保持不变。文件名、格式、目录记忆见 `snap_core::export`。
pub(super) fn save(cx: &mut App) {
    let Some((session, image, rect, shapes, mask)) = begin_export(cx) else {
        return;
    };
    let (export, title, language, source) = {
        let s = session.read(cx);
        (s.export.clone(), s.text("保存图片"), s.language.clone(), s.source_for(rect))
    };
    close_overlays(cx, &session);
    cx.spawn(async move |cx| {
        let composed = cx
            .background_executor()
            .spawn(async move { snap_core::capture::compose_shaped(&image, rect, &shapes, mask.as_ref()) })
            .await;
        let image = match composed {
            Ok(image) => image,
            Err(error) => {
                cx.update(|cx| {
                    session.read(cx).report("gpui.capture_save_failed").field("stage", "compose").field("rect", rect_text(rect)).message(&error).error();
                    reopen(cx, &session)
                });
                return;
            }
        };
        let name = match snap_core::export::filename_from(
            &export,
            &snap_core::export::timestamp(),
            image.width(),
            image.height(),
            source.as_ref(),
        ) {
            Ok(name) => name,
            Err(error) => {
                cx.update(|cx| {
                    session.read(cx).report("gpui.capture_save_failed").field("stage", "filename").field("format", format!("{:?}", export.format)).message(&error).error();
                    reopen(cx, &session)
                });
                return;
            }
        };
        let record = snap_core::export::directory_record();
        let directory = record
            .as_deref()
            .and_then(|path| snap_core::export::preferred_directory(path, export.remember_directory));
        let dialog = SaveDialog::new(title, name, directory, export.format, &language, None);
        // 浮层已关闭；置顶贴图同样会盖住对话框，期间临时隐藏。
        let hidden = cx.update(|cx| crate::pins::hide_pins(cx, None));
        let picked = dialog.pick().await;
        cx.update(|cx| crate::pins::show_pins(cx, hidden));
        let Some(path) = picked else {
            cx.update(|cx| reopen(cx, &session));
            return;
        };
        let (width, height) = image.dimensions();
        let written = cx
            .background_executor()
            .spawn({
                let export = export.clone();
                let path = path.clone();
                async move { snap_core::export::write_file(&path, &image, &export) }
            })
            .await;
        cx.update(|cx| match written {
            Ok(()) => {
                if export.remember_directory {
                    if let (Some(record), Some(parent)) = (record, path.parent()) {
                        // 图片已保存；目录记忆失败只记录，不把保存报告为失败。
                        if snap_core::export::remember_directory(&record, parent).is_err() {
                            log::warn!("event=gpui.directory_memory_failed");
                        }
                    }
                }
                log::info!("event=gpui.capture_saved width={width} height={height}");
                remember(cx);
                finish(cx);
            }
            Err(error) => {
                session
                    .read(cx)
                    .report("gpui.capture_save_failed")
                    .field("stage", "write")
                    .field("format", format!("{:?}", export.format))
                    .field("size", format!("{width}x{height}"))
                    .path("path", &path)
                    .message(&error)
                    .error();
                reopen(cx, &session);
            }
        });
    })
    .detach();
}

/// 快速保存：不弹对话框，按默认格式与文件名规则存进截图保存目录（重名加 -2、-3），然后结束截图并提示已保存，
/// 单击提示在文件夹中定位文件。失败时保留浮层与选区，在工具栏下方显示原因。
pub(crate) fn quick_save(cx: &mut App) {
    let Some((session, image, rect, shapes, mask)) = begin_export(cx) else {
        return;
    };
    let (export, source) = {
        let s = session.read(cx);
        (s.export.clone(), s.source_for(rect))
    };
    let export_remember = export.remember_directory;
    cx.spawn(async move |cx| {
        let saved = cx
            .background_executor()
            .spawn(async move {
                let image = snap_core::capture::compose_shaped(&image, rect, &shapes, mask.as_ref())?;
                let directory = snap_core::export::save_directory(export.remember_directory)
                    .ok_or("无法确定截图保存目录，请在设置中选择。")?;
                snap_core::export::quick_save_from(&image, &export, &directory, source.as_ref())
            })
            .await;
        cx.update(|cx| match saved {
            Ok(path) => {
                log::info!("event=gpui.capture_quick_saved width={} height={}", rect.width, rect.height);
                remember(cx);
                finish(cx);
                crate::toast::saved(cx, path);
            }
            Err(error) => {
                session.read(cx).report("gpui.capture_quick_save_failed").field("rect", rect_text(rect)).field("remember_directory", export_remember).message(&error).error();
                session.update(cx, |s, cx| {
                    s.busy = false;
                    s.editor.error = Some(snap_core::i18n::for_language(&s.language, &error).to_owned());
                    cx.notify();
                });
            }
        });
    })
    .detach();
}

/// 设置开启“自动保存”时，在后台把成图另存一份到截图保存目录，并按保留天数清理到期的自动保存文件。
/// 复制、贴图、滚动截图完成后调用；失败只记录日志，不影响已完成的操作。
pub(crate) fn auto_save(cx: &App, image: Arc<RgbaImage>) {
    let export = crate::shell::settings(cx).export;
    if !export.auto_save {
        return;
    }
    cx.background_executor()
        .spawn(async move {
            let Some(directory) = snap_core::export::save_directory(export.remember_directory) else {
                log::warn!("event=gpui.auto_save_failed message=no_directory");
                return;
            };
            match snap_core::auto_save::save(&image, &export, &directory) {
                Ok(_) => log::info!("event=gpui.auto_saved width={} height={}", image.width(), image.height()),
                Err(error) => crate::logging::event("gpui.auto_save_failed").message(&error).warn(),
            }
            clean_expired(export.auto_clean_days);
        })
        .detach();
}

/// 贴图时的自动保存：成图要先把标注合成进去，合成也放在后台线程。
pub(super) fn auto_save_composed(cx: &App, source: Arc<RgbaImage>, rect: Rect, shapes: Vec<Annotation>, mask: Option<Shape>) {
    let export = crate::shell::settings(cx).export;
    cx.background_executor()
        .spawn(async move {
            let composed = snap_core::capture::compose_shaped(&source, rect, &shapes, mask.as_ref());
            let directory = snap_core::export::save_directory(export.remember_directory);
            match (composed, directory) {
                (Ok(image), Some(directory)) => match snap_core::auto_save::save(&image, &export, &directory) {
                    Ok(_) => log::info!("event=gpui.auto_saved width={} height={}", image.width(), image.height()),
                    Err(error) => crate::logging::event("gpui.auto_save_failed").message(&error).warn(),
                },
                (Err(error), _) => crate::logging::event("gpui.auto_save_failed").message(&error).warn(),
                (_, None) => log::warn!("event=gpui.auto_save_failed message=no_directory"),
            }
            clean_expired(export.auto_clean_days);
        })
        .detach();
}

/// 按保留天数删除到期的自动保存文件与滚动截图结果（启动时、每次自动保存与滚动截图完成后调用，在后台线程执行）。
pub(crate) fn clean_expired(days: u16) {
    match snap_core::auto_save::clean(days) {
        Ok(0) => {}
        Ok(count) => log::info!("event=gpui.auto_save_cleaned count={count}"),
        Err(error) => crate::logging::event("gpui.auto_save_clean_failed").message(&error).warn(),
    }
    match snap_core::auto_save::clean_scroll_results(days) {
        Ok(0) => {}
        Ok(count) => log::info!("event=gpui.scroll_results_cleaned count={count}"),
        Err(error) => crate::logging::event("gpui.scroll_results_clean_failed").message(&error).warn(),
    }
}

/// 图片保存对话框（截图、贴图、滚动截图结果共用）。类型列表为设置中的默认格式在前、默认选中，其余格式随后；
/// 实际编码按返回路径的扩展名决定（`snap_core::export::write_file`）。
/// Windows 用 `snap_core::save_dialog`，默认文件名不带扩展名，按所选类型补上，选 PDF 就得到 .pdf，对话框在独立线程中显示；
/// 其他平台用 rfd，默认文件名带默认格式的扩展名，可直接改写。
pub(crate) struct SaveDialog {
    #[cfg(windows)]
    pub(super) request: snap_core::save_dialog::SaveRequest,
    #[cfg(not(windows))]
    pub(super) dialog: rfd::AsyncFileDialog,
}

impl SaveDialog {
    /// `owner` 为对话框所属窗口（贴图、结果窗口）；截图浮层已关闭时传 None。
    pub(crate) fn new(
        title: String,
        file_name: String,
        directory: Option<std::path::PathBuf>,
        default: snap_core::settings::ExportFormat,
        language: &Language,
        owner: Option<&Window>,
    ) -> Self {
        let types = default.dialog_order().map(|format| {
            let (label, extensions) = format.filter();
            (snap_core::i18n::for_language(language, label).to_owned(), extensions)
        });
        #[cfg(windows)]
        {
            let types = types
                .map(|(name, extensions)| snap_core::save_dialog::FileType {
                    name,
                    extensions: extensions.iter().map(|e| (*e).to_owned()).collect(),
                })
                .collect();
            let owner = owner.map(crate::native::hwnd);
            // 文件名不带扩展名：扩展名由“保存类型”决定，关闭后按所选类型补上（见 `snap_core::save_dialog`），
            // 免得选了 PDF 时文件名里仍显示 .png。
            let file_name = file_name.rsplit_once('.').map_or(file_name.as_str(), |(stem, _)| stem).to_owned();
            let replace_prompt = snap_core::i18n::for_language(language, "“{0}”已存在，要替换吗？").to_owned();
            Self { request: snap_core::save_dialog::SaveRequest { title, file_name, directory, types, owner, replace_prompt } }
        }
        #[cfg(not(windows))]
        {
            let mut dialog = rfd::AsyncFileDialog::new().set_title(title).set_file_name(file_name);
            for (name, extensions) in types {
                dialog = dialog.add_filter(name, extensions);
            }
            if let Some(directory) = directory {
                dialog = dialog.set_directory(directory);
            }
            if let Some(window) = owner {
                dialog = dialog.set_parent(window);
            }
            Self { dialog }
        }
    }

    /// 显示对话框并返回选定的路径；取消或对话框出错时为 None（出错记录日志）。
    pub(crate) async fn pick(self) -> Option<std::path::PathBuf> {
        #[cfg(windows)]
        {
            // 模态对话框会阻塞所在线程直到关闭，不能占用界面线程或后台执行器。
            let (sender, receiver) = futures::channel::oneshot::channel();
            let request = self.request;
            std::thread::spawn(move || {
                let _ = sender.send(snap_core::save_dialog::show(&request));
            });
            match receiver.await {
                Ok(Ok(path)) => path,
                Ok(Err(error)) => {
                    crate::logging::event("gpui.save_dialog_failed").message(&error).error();
                    None
                }
                Err(_) => None,
            }
        }
        #[cfg(not(windows))]
        {
            self.dialog.save_file().await.map(|file| file.path().to_path_buf())
        }
    }
}

/// 保存取消或失败后重新显示浮层，沿用原选区。
pub(super) fn reopen(cx: &mut App, session: &Entity<Session>) {
    let still_current = current(cx).is_some_and(|active| active == *session);
    if !still_current {
        return;
    }
    session.update(cx, |s, _| {
        s.busy = false;
        s.drag = None;
        // 输入框属于已关闭的浮层窗口，随之丢弃；旧窗口的纹理已随窗口释放，图层需重建。
        s.text_input = None;
        s.drop_size_editor();
        s.layers.clear();
        let _ = s.layers.take_retired();
        s.sync();
    });
    open_overlays(cx, session);
}
