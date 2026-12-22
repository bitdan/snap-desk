//! 贴图“选择文字”：识别底图建立文字层，拖选、复制与高亮。
use super::*;

/// 选中文字的底色：主题强调色 #3b5bdb，约 35% 不透明，下面的文字仍清晰可读。
pub(super) const TEXT_SELECTION: u32 = 0x3b5bdb59;

/// “高亮所选文字”生成的荧光笔：色板里的黄色，透明度与荧光笔工具默认值一致。
pub(super) const TEXT_HIGHLIGHT_COLOR: &str = "#facc15";
pub(super) const TEXT_HIGHLIGHT_OPACITY: f64 = 0.35;

/// “选择文字”按钮图标（Lucide text-cursor，ISC 许可，见 assets/icons/LICENSE-LUCIDE）。
pub(super) const TEXT_CURSOR_ICON: &[u8] = include_bytes!("../assets/icons/text-cursor.svg");

impl Pin {
    /// 进入或退出选择文字模式。进入时退出标注工具；同一张图已识别过就直接用缓存，
    /// 否则先确认所选引擎会返回文字位置（在线 OCR 不返回，提前提示，不上传图片），再在后台识别。
    pub(super) fn toggle_text_select(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.text_select.is_some() {
            self.leave_text_select(cx);
            return;
        }
        if self.editor.pending || self.editor.interacting() || self.click_through {
            return;
        }
        // 文字层画在图片上：Windows 画中画先换上当前画面并暂停。
        if self.freeze_live(cx, |pin, window, cx| pin.toggle_text_select(window, cx)) {
            return;
        }
        let cached = self.text_cache.as_ref().filter(|(serial, _)| *serial == self.image_serial).map(|(_, layer)| layer.clone());
        if cached.is_none() && self.text_pending.is_none() {
            let settings = crate::shell::settings(cx);
            let error = match snap_core::recognition::locates_text(&settings) {
                Ok(true) => None,
                Ok(false) => Some(Unavailable::NoPositions.message().to_owned()),
                Err(error) => Some(error),
            };
            if let Some(error) = error {
                log::info!("event=gpui.pin_text_select_unavailable message={error}");
                let message = snap_core::i18n::for_language(&self.language, &error).to_owned();
                self.flash_for(message, 3000, cx);
                return;
            }
        }
        self.annotating = false;
        self.editor.select(None);
        let ready = cached.is_some();
        self.text_select = Some(TextSelect { layer: cached, selection: None, dragging: false, auto: false });
        if !ready {
            self.recognize_text(cx);
        }
        log::info!("event=gpui.pin_text_select_entered cached={ready}");
        self.after_edit(window, cx);
    }

    /// 贴图打开后默认就能选择文字（issue #158，与 PixPin 一致）：在后台识别，识别完成后按在文字上即可拖选、
    /// Ctrl+C 复制，按在别处照常拖动贴图。只在所选引擎离线返回文字位置时开启（在线 OCR 不返回位置，
    /// 也不应在用户没要求时上传图片）；实时镜像与动图逐帧换画面，不自动识别。
    pub(super) fn auto_text_select(&mut self, cx: &mut Context<Self>) {
        if self.text_select.is_some() || self.mirror.is_some() || self.animation.is_some() || self.click_through {
            return;
        }
        if !matches!(snap_core::recognition::locates_text(&crate::shell::settings(cx)), Ok(true)) {
            return;
        }
        let cached = self.text_cache.as_ref().filter(|(serial, _)| *serial == self.image_serial).map(|(_, layer)| layer.clone());
        let ready = cached.is_some();
        self.text_select = Some(TextSelect { layer: cached, selection: None, dragging: false, auto: true });
        if !ready {
            self.recognize_text(cx);
        }
        log::info!("event=gpui.pin_text_select_auto cached={ready}");
    }

    pub(super) fn leave_text_select(&mut self, cx: &mut Context<Self>) {
        if self.text_select.take().is_some() {
            cx.notify();
        }
    }

    /// 后台识别当前底图（不含标注：标注不是图片里的文字，荧光笔也会干扰识别）。
    /// 已有识别在进行时不再发起，完成后若底图已变，由 [`Pin::text_recognized`] 按新图补一次。
    pub(super) fn recognize_text(&mut self, cx: &mut Context<Self>) {
        if self.text_pending.is_some() {
            return;
        }
        let serial = self.image_serial;
        self.text_pending = Some(serial);
        let (width, height) = self.image.dimensions();
        let task = crate::recognition::recognize_text(cx, self.image.clone());
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |pin, cx| pin.text_recognized(serial, width, height, result, cx));
        })
        .detach();
        cx.notify();
    }

    pub(super) fn text_recognized(&mut self, serial: u64, width: u32, height: u32, result: Result<OcrResult, String>, cx: &mut Context<Self>) {
        self.text_pending = None;
        let waiting = self.text_select.as_ref().is_some_and(|mode| mode.layer.is_none());
        if serial != self.image_serial {
            // 识别期间图片已变换：旧坐标不适用新图，丢弃结果；仍在等待文字层时按新图重新识别。
            if waiting {
                self.recognize_text(cx);
            }
            return;
        }
        let layer = match result {
            Ok(result) => {
                log::info!(
                    "event=gpui.pin_text_recognized provider={} lines={} elapsed_ms={}",
                    result.provider,
                    result.lines.len(),
                    result.elapsed_ms
                );
                TextLayer::new(&result, width, height).map_err(|reason| self.text(reason.message()))
            }
            Err(error) => {
                crate::logging::event("gpui.pin_text_recognize_failed").message(&error).warn();
                Err(snap_core::i18n::for_language(&self.language, &error).to_owned())
            }
        };
        match layer {
            Ok(layer) => {
                let layer = Arc::new(layer);
                let count = layer.lines().len();
                self.text_cache = Some((serial, layer.clone()));
                if let Some(mode) = self.text_select.as_mut().filter(|mode| mode.layer.is_none()) {
                    mode.layer = Some(layer);
                    if !mode.auto {
                        let message = self.text("已识别 {0} 行文字").replace("{0}", &count.to_string());
                        self.flash(message, cx);
                    }
                }
            }
            // 失败只在仍等待结果时提示并退出模式；用户已退出模式、或是自动进入的就不打扰。
            Err(message) if waiting => {
                let auto = self.text_select.take().is_some_and(|mode| mode.auto);
                if !auto {
                    self.flash_for(message, 3000, cx);
                }
            }
            Err(_) => {}
        }
        cx.notify();
    }

    /// 底图换了（变换或恢复原图）：文字层作废；仍在选择文字模式时清空选区并按新图重新识别。
    pub(super) fn image_changed(&mut self, cx: &mut Context<Self>) {
        self.image_serial = self.image_serial.wrapping_add(1);
        self.text_cache = None;
        if let Some(mode) = self.text_select.as_mut() {
            mode.layer = None;
            mode.selection = None;
            mode.dragging = false;
            self.recognize_text(cx);
        }
    }

    /// 文字层与非空选区（选择文字模式、识别完成且选中了内容时才有）。
    pub(super) fn text_selection(&self) -> Option<(&TextLayer, Selection)> {
        let mode = self.text_select.as_ref()?;
        let selection = mode.selection.filter(|selection| !selection.is_empty())?;
        Some((mode.layer.as_deref()?, selection))
    }

    /// 选中的文字；只有空白时视为没有选中。
    pub(super) fn selected_text(&self) -> Option<String> {
        let (layer, selection) = self.text_selection()?;
        Some(layer.text(selection)).filter(|text| !text.trim().is_empty())
    }

    /// 选择文字模式下的按下：落在文字上（或按住 Shift 扩展选区）时开始拖选，双击取词、三击取行，返回 true；
    /// 识别中或落在文字以外时清除选区并返回 false，按下照常拖动贴图。`p` 与 `tolerance` 为图像像素。
    pub(super) fn press_text(&mut self, p: ImagePoint, tolerance: f64, clicks: usize, extend: bool, cx: &mut Context<Self>) -> bool {
        let Some(mode) = self.text_select.as_mut() else {
            return false;
        };
        let Some(layer) = mode.layer.clone() else {
            return false;
        };
        let extend = extend && mode.selection.is_some();
        if !extend && !layer.hit(p, tolerance) {
            if mode.selection.take().is_some() {
                cx.notify();
            }
            return false;
        }
        mode.selection = match clicks {
            2 => layer.word_at(p),
            n if n >= 3 => layer.line_at(p),
            _ => layer.caret_at(p).map(|caret| match mode.selection {
                Some(current) if extend => Selection { anchor: current.anchor, focus: caret },
                _ => Selection::at(caret),
            }),
        };
        mode.dragging = clicks < 2;
        cx.notify();
        true
    }

    /// 拖选：焦点跟随指针，拖出文字范围时停在最近一行的行首或行尾。松开左键后结束。
    pub(super) fn drag_text_selection(&mut self, p: ImagePoint, pressed: bool, cx: &mut Context<Self>) {
        let Some(mode) = self.text_select.as_mut() else {
            return;
        };
        if !pressed {
            mode.dragging = false;
            return;
        }
        let caret = mode.layer.as_ref().and_then(|layer| layer.caret_at(p));
        if let (Some(caret), Some(selection)) = (caret, mode.selection.as_mut()) {
            if selection.focus != caret {
                selection.focus = caret;
                cx.notify();
            }
        }
    }

    pub(super) fn select_all_text(&mut self, cx: &mut Context<Self>) {
        if let Some(mode) = self.text_select.as_mut() {
            if let Some(layer) = mode.layer.as_ref() {
                mode.selection = layer.select_all();
                mode.dragging = false;
                cx.notify();
            }
        }
    }

    /// 复制选中的文字：按阅读顺序，换行保留（拼接规则见 core `TextLayer::text`）。
    pub(super) fn copy_text(&mut self, cx: &mut Context<Self>) {
        let Some(text) = self.selected_text() else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        let message = self.text("已复制文字");
        self.flash(message, cx);
    }

    /// 把选区转成荧光笔标注（每段文字一笔，一步撤销），之后可用标注工具改色、移动或删除；
    /// 完成后清除选区，露出高亮效果。数量超限等校验失败时只提示，不改标注。
    pub(super) fn highlight_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.locked || self.busy || self.editor.pending || self.editor.interacting() {
            return;
        }
        let Some((layer, selection)) = self.text_selection() else {
            return;
        };
        let (width, height) = self.image.dimensions();
        let marks = text_layer::highlighter_marks(&layer.highlights(selection), TEXT_HIGHLIGHT_COLOR, TEXT_HIGHLIGHT_OPACITY, width, height);
        let mut combined = self.editor.shapes().to_vec();
        combined.extend(marks.iter().cloned());
        if let Err(error) = snap_core::annotations::validate(&combined, width, height) {
            let message = snap_core::i18n::for_language(&self.language, &error).to_owned();
            self.flash_for(message, 3000, cx);
            return;
        }
        if self.editor.append(marks) {
            if let Some(mode) = self.text_select.as_mut() {
                mode.selection = None;
            }
        }
        self.after_edit(window, cx);
    }
}
