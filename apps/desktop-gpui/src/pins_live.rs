//! 画中画：抓帧循环、Windows 实时缩略图的同步，以及取像素操作前换上最新快照。
use super::*;

/// 画中画逐帧重抓（macOS / Linux）的目标间隔：约 10 帧每秒，够看视频、日志滚动，又不会让抓取占满 CPU。
pub(super) const MIRROR_INTERVAL: Duration = Duration::from_millis(100);

/// 抓取再快也至少歇这么久，给目标窗口和主线程留出余地。
pub(super) const MIRROR_REST: Duration = Duration::from_millis(30);

/// 区域画中画的间隔：WGC 只在画面变化时送新帧、只复制区域那一块，约 30 帧每秒，看视频也顺畅。
pub(super) const REGION_INTERVAL: Duration = Duration::from_millis(33);
pub(super) const REGION_REST: Duration = Duration::from_millis(8);

/// 连续失败这么多次（约 2 秒）就停止镜像：窗口已关闭、被替换或一直无响应。
pub(super) const MIRROR_FAILURES: u32 = 20;

/// Windows 画中画查询源窗口状态（关闭、尺寸变化）的间隔；画面本身由 DWM 实时绘制，不受它影响。
#[cfg(windows)]
pub(super) const LIVE_POLL: Duration = Duration::from_millis(500);

impl Mirror {
    /// 画面由 DWM 缩略图实时显示（Windows），底图不是逐帧更新的。
    pub(super) fn live(&self) -> bool {
        #[cfg(windows)]
        return self.thumbnail.is_some();
        #[cfg(not(windows))]
        false
    }
}

/// 镜像换帧的结果：换下的旧画面（交给贴图窗口释放纹理）与窗口尺寸是否变化。
pub(super) struct MirrorTick {
    /// 被替换的画面与（正片叠底重绘时）旧标注图层，由窗口释放纹理。
    pub(super) retired: Vec<Arc<RenderImage>>,
    pub(super) own: Option<AnyWindowHandle>,
    pub(super) resized: bool,
}

/// 建立画中画的来源。返回 Err 时贴图仍贴出截图时的静态画面，并提示原因。
///
/// - 窗口来源在 Windows 上用 DWM 缩略图显示；截图时已经画了标注的例外，缩略图会盖住标注，
///   改为逐帧抓取并把标注合成上去。
/// - 区域来源采集整块显示器再裁出区域，贴图自己必须排除在采集之外，否则会被采进画面、一层层套进去。
///   Windows 逐个窗口设置排除；macOS 的采集过滤器、X11 的逐帧剔除都直接排除本应用的全部窗口，这里无需处理。
pub(super) fn live_mirror(window: &Window, source: LiveSource, annotated: bool) -> Result<Mirror, String> {
    let region = matches!(source, LiveSource::Region { .. });
    if region && cfg!(windows) {
        crate::native::exclude_from_capture(window).map_err(|error| {
            crate::logging::event("gpui.pin_live_exclude_failed").message(&error).warn();
            "当前系统不支持区域画中画，已贴出静态画面".to_string()
        })?;
    }
    #[cfg(windows)]
    let thumbnail = match &source {
        LiveSource::Window(native) if !annotated => snap_core::capture::live::Thumbnail::new(crate::native::hwnd(window), native)
            .inspect_err(|error| crate::logging::event("gpui.pin_live_thumbnail_failed").message(error).warn())
            .ok(),
        _ => None,
    };
    #[cfg(not(windows))]
    let _ = annotated;
    Ok(Mirror {
        #[cfg(windows)]
        thumbnail,
        #[cfg(windows)]
        source_size: None,
        region,
        source: Arc::new(std::sync::Mutex::new(snap_core::capture::Mirror::new(source))),
        running: true,
        failures: 0,
        fresh: false,
        refreshing: false,
        _task: None,
    })
}

impl Pin {
    /// 启动或停止抓帧循环。每轮在后台线程抓一帧，回到主线程换上新画面，再按 [`MIRROR_INTERVAL`] 补足间隔；
    /// 换下的旧画面交还贴图窗口释放纹理，长时间镜像不会累积显存。
    /// Windows 的 DWM 画中画不逐帧抓取：循环只按 [`LIVE_POLL`] 查询源窗口，尺寸变了才抓一帧。
    pub(super) fn schedule_mirror(&mut self, cx: &mut Context<Self>) {
        let Some(mirror) = self.mirror.as_mut() else {
            return;
        };
        if !mirror.running {
            mirror._task = None;
            return;
        }
        #[cfg(windows)]
        if mirror.live() {
            mirror._task = Some(cx.spawn(async move |this, cx| {
                loop {
                    let Ok(Some(grab)) = this.update(cx, |pin, cx| pin.poll_live(cx)) else {
                        break;
                    };
                    if grab && Self::grab_frame(this.clone(), cx).await.is_none() {
                        break;
                    }
                    cx.background_executor().timer(LIVE_POLL).await;
                }
            }));
            return;
        }
        let source = mirror.source.clone();
        mirror._task = Some(cx.spawn(async move |this, cx| {
            loop {
                let started = std::time::Instant::now();
                if Self::grab_frame(this.clone(), cx).await.is_none() {
                    break;
                }
                // 持续采集的来源（区域、macOS 窗口）取帧很便宜，按约 30 帧/秒取；逐帧截取窗口时放慢。
                let streaming = source.lock().is_ok_and(|source| source.streaming());
                let (interval, rest) = if streaming { (REGION_INTERVAL, REGION_REST) } else { (MIRROR_INTERVAL, MIRROR_REST) };
                let wait = interval.saturating_sub(started.elapsed()).max(rest);
                cx.background_executor().timer(wait).await;
            }
        }));
    }

    /// 在后台抓一帧换上（见 [`Pin::mirror_frame`]），释放旧纹理，窗口尺寸变了就按新画面重排贴图窗口。
    /// 返回 None 表示贴图已关闭或镜像已停止；Some(true) 表示换上了新画面。
    pub(super) async fn grab_frame(this: WeakEntity<Pin>, cx: &mut AsyncApp) -> Option<bool> {
        let source = this.update(cx, |pin, _| pin.mirror.as_ref().map(|m| m.source.clone())).ok()??;
        let grabbed = cx
            .background_executor()
            .spawn(async move { source.lock().map_err(|_| "镜像来源不可用".to_string())?.frame() })
            .await;
        let tick = this.update(cx, |pin, cx| pin.mirror_frame(grabbed, cx)).ok()??;
        let replaced = !tick.retired.is_empty();
        if let Some(own) = tick.own {
            let _ = cx.update(|cx| {
                own.update(cx, |_, window, cx| {
                    for old in tick.retired {
                        cx.drop_image(old, Some(window));
                    }
                    // 窗口尺寸变了：贴图窗口按新画面重新计算大小。
                    if tick.resized {
                        if let Some(pin) = this.upgrade() {
                            pin.read(cx).fit_window(window);
                        }
                    }
                })
            });
        }
        Some(replaced)
    }

    /// Windows 画中画的定时检查：源窗口关闭时停止（保留最后一张快照），外框尺寸变化时返回 true 要求抓一帧。
    /// 返回 None 表示画中画已停止。
    #[cfg(windows)]
    pub(super) fn poll_live(&mut self, cx: &mut Context<Self>) -> Option<bool> {
        use snap_core::capture::live::SourceState;
        let mirror = self.mirror.as_mut().filter(|m| m.running && m.live())?;
        // 取像素的操作已经用过快照；没用上的（例如被忽略）也不该让下一次操作跳过抓取。
        mirror.fresh = false;
        let state = mirror.thumbnail.as_ref()?.state();
        match state {
            SourceState::Closed => {
                log::info!("event=gpui.pin_live_source_closed");
                self.stop_mirror("窗口已关闭，画中画已停止", cx);
                None
            }
            SourceState::Minimized => Some(false),
            SourceState::Shown(width, height) => {
                let previous = mirror.source_size.replace((width, height));
                Some(previous.is_some_and(|size| size != (width, height)))
            }
        }
    }

    /// Windows 画中画里，取像素的操作（复制、保存、识别、标注、选择文字、图片处理）先抓一帧换上，
    /// 再重新执行 `then`：底图只是上次快照，直接用会拿到旧画面。返回 true 表示已转为异步，调用方应直接返回；
    /// 没有显示实时画面（其他平台、已暂停或提示遮住了缩略图）时返回 false，按当前底图继续。
    pub(super) fn refresh_live(&mut self, cx: &mut Context<Self>, then: impl FnOnce(&mut Pin, &mut Window, &mut Context<Pin>) + 'static) -> bool {
        if !self.showing_live() {
            return false;
        }
        let Some(mirror) = self.mirror.as_mut() else {
            return false;
        };
        if std::mem::take(&mut mirror.fresh) {
            return false;
        }
        if mirror.refreshing {
            return true;
        }
        mirror.refreshing = true;
        cx.spawn(async move |this, cx| {
            let replaced = Self::grab_frame(this.clone(), cx).await;
            let _ = this.update(cx, |pin, cx| {
                let Some(mirror) = pin.mirror.as_mut() else {
                    return;
                };
                mirror.refreshing = false;
                if replaced == Some(true) {
                    mirror.fresh = true;
                    pin.in_own_window(cx, then);
                } else {
                    // 抓不到画面（受保护内容、窗口无响应）：不拿旧快照冒充当前画面。
                    let message = pin.text("无法读取该窗口的当前画面");
                    pin.flash_for(message, 3000, cx);
                }
            });
        })
        .detach();
        true
    }

    /// 区域画中画采集的是整块显示器：贴图的菜单、工具栏盖在区域上时也会被采进画面，同样排除。
    pub(super) fn excluded_from_capture(&self) -> bool {
        self.mirror.as_ref().is_some_and(|m| m.region)
    }

    /// 图片区域上正显示着 DWM 实时画面（而不是界面框架画的底图）。提示文字要画在图片上，
    /// 显示提示期间隐藏缩略图，露出底图与提示。
    pub(super) fn showing_live(&self) -> bool {
        self.badge.is_none() && self.mirror.as_ref().is_some_and(|m| m.running && m.live())
    }

    /// 让 DWM 缩略图对齐当前的图片区域、不透明度与显示状态；每次绘制时调用，参数未变时不提交。
    #[cfg(windows)]
    pub(super) fn sync_live(&mut self, window: &Window) {
        let visible = self.showing_live();
        let layout = PinLayout::load();
        let scale = f64::from(window.scale_factor());
        let inset = image_inset(&self.appearance.shadow, scale);
        let (width, height) = layout.displayed(self.image.width(), self.image.height(), self.zoom);
        let opacity = (self.opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        let Some(thumbnail) = self.mirror.as_mut().and_then(|m| m.thumbnail.as_mut()) else {
            return;
        };
        let view = snap_core::capture::live::View { dest: (inset, inset, width as i32, height as i32), opacity, visible };
        if let Err(error) = thumbnail.show(view) {
            crate::logging::event("gpui.pin_live_update_failed").message(&error).warn();
        }
    }

    /// 换上镜像抓到的一帧。返回 None 表示镜像已停止。最小化或选择文字时保留当前画面；
    /// 连续失败时停止并提示。窗口尺寸变化时，没有标注就跟着换成新尺寸，有标注则停止（标注坐标与尺寸绑定）。
    pub(super) fn mirror_frame(&mut self, grabbed: Result<Option<RgbaImage>, String>, cx: &mut Context<Self>) -> Option<MirrorTick> {
        let idle = MirrorTick { retired: Vec::new(), own: self.own, resized: false };
        let mirror = self.mirror.as_mut().filter(|m| m.running)?;
        let image = match grabbed {
            Ok(image) => {
                mirror.failures = 0;
                image
            }
            Err(error) => {
                mirror.failures += 1;
                if mirror.failures < MIRROR_FAILURES {
                    return Some(idle);
                }
                crate::logging::event("gpui.pin_mirror_stopped").message(&error).warn();
                self.stop_mirror("画面已无法读取，画中画已停止", cx);
                return None;
            }
        };
        let Some(image) = image.filter(|_| self.text_select.is_none() && !self.busy && !self.editor.interacting()) else {
            return Some(idle);
        };
        let resized = image.dimensions() != self.image.dimensions();
        if resized {
            let total = u64::from(image.width()) * u64::from(image.height());
            if !self.editor.shapes().is_empty() || total > core_pins::MAX_IMAGE_PIXELS {
                self.stop_mirror("窗口尺寸已变化，画中画已停止；重新截图可再次贴出", cx);
                return None;
            }
        }
        let image = Arc::new(image);
        let frame = render_image(&image);
        self.image = image;
        if resized {
            self.editor.crop = image_bounds(&self.image);
        }
        // 镜像时底图逐帧变化：只有含正片叠底荧光笔的底层依赖底图，update 只在那时重绘。
        self.layers.set_backdrop(Some(self.image.clone()));
        self.layers.update(&self.editor);
        // 画面变了：识别过的文字层作废（选择文字时不会走到这里）。
        self.image_serial = self.image_serial.wrapping_add(1);
        self.text_cache = None;
        let old = std::mem::replace(&mut self.frame, frame);
        cx.notify();
        let mut retired = vec![old];
        retired.extend(self.layers.take_retired());
        Some(MirrorTick { retired, own: self.own, resized })
    }

    pub(super) fn stop_mirror(&mut self, message: &'static str, cx: &mut Context<Self>) {
        self.mirror = None;
        let message = self.text(message);
        self.flash_for(message, 4000, cx);
    }

    /// 暂停或继续实时画面。Windows 暂停前先换上当前画面，停住的就是看到的那一帧；
    /// 继续时退出标注与选择文字（它们画在缩略图下面会被盖住），已有标注时不能继续。
    pub(super) fn toggle_mirror(&mut self, cx: &mut Context<Self>) {
        let Some(mirror) = self.mirror.as_ref() else {
            return;
        };
        let (running, live) = (mirror.running, mirror.live());
        if running {
            if self.refresh_live(cx, |pin, _, cx| pin.toggle_mirror(cx)) {
                return;
            }
        } else if live {
            if !self.editor.shapes().is_empty() {
                let message = self.text("清空标注后才能恢复实时画面");
                self.flash_for(message, 3000, cx);
                return;
            }
            self.leave_text_select(cx);
            self.annotating = false;
            self.editor.select(None);
        }
        if let Some(mirror) = self.mirror.as_mut() {
            mirror.running = !running;
            mirror.failures = 0;
        }
        self.schedule_mirror(cx);
        cx.notify();
    }

    /// 标注、选择文字前调用：Windows 画中画先换上当前画面再暂停，返回 true 表示正在抓取，
    /// 抓完后重新执行 `then`，调用方应直接返回。其他情况返回 false，照常继续。
    pub(super) fn freeze_live(&mut self, cx: &mut Context<Self>, then: impl FnOnce(&mut Pin, &mut Window, &mut Context<Pin>) + 'static) -> bool {
        if !self.mirror.as_ref().is_some_and(|m| m.running && m.live()) {
            return false;
        }
        if self.refresh_live(cx, then) {
            return true;
        }
        if let Some(mirror) = self.mirror.as_mut() {
            mirror.running = false;
        }
        self.schedule_mirror(cx);
        cx.notify();
        false
    }
}
