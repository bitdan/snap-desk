//! 美化窗口：美化录制完成后打开，左侧预览任意时刻的成品画面，右侧调整缩放、背景、外框与光标效果，
//! 确认后导出（参数存进这段录像的编辑数据，再次打开时恢复）。
//!
//! 右侧设置按类别分页：最右侧一列图标（缩放、外观、光标）切换，每次只展开一类；“光标”页还有键鼠特效
//! （点击光圈、移动尾迹、拖动轨迹、滚轮与按键提示，及尺寸、时长、颜色；滚轮与快捷键记在录像的输入轨道
//! 文件，按键提示画在成品角落）。第一次打开时特效沿用录屏设置里的选择；下方固定导出区，
//! 在导出按钮旁选择 MP4 或 GIF（美化录制一律录 MP4，录制前不再区分格式）。
//!
//! 预览与导出共用 core 的绘制（`snap_core::recording::polish::preview`），所见即所得。预览在后台生成，
//! 参数或时刻连续变化时只生成最后一次（代次号丢弃过期结果）。
//!
//! 播放器（参照 Recordly 编辑器的样式）：上方是时刻、上一处 / 播放 / 下一处；下方是时间刻度、视频轨（裁掉的
//! 部分变暗）与缩放片段轨（紫色块标出倍率），一条播放头贯穿三者。在刻度或轨道上按下并拖动即可自由拖动播放：
//! 拖动中由 core `polish::scrub` 的后台线程按播放尺寸只画最新位置，松开后补一张原尺寸预览（拖动前在播放则继续播放）。
//! 播放头落在缩放片段内（或在时间轴上按下紫色块）即选中该片段，可改倍率、调整起止、移动焦点或删除，也可在当前时刻添加片段。
//! 时间轴上拖紫色块两端改起止、拖中间整体平移；“在画面上调整焦点”时预览改为不缩放的整幅画面，拖动方框设置放大位置。
//! 拖动中只改显示，松开后一次写入参数。全局倍率与片段倍率共用一套档位，新添加的片段按全局倍率折算。
//! 编辑过的片段随参数保存，“重新自动生成”恢复按点击推算。同一时间只有一个美化窗口。
//!
//! 播放：从当前时刻连续播放到裁剪结尾（core `polish::playback`，限宽限帧率、只有画面）；播放中跳转、
//! 修改参数都会从当前时刻按新设置重新播放。
use gpui_kit::{component::Icon, *};
use snap_core::recording::polish::{
    self,
    compose::GRADIENTS,
    playback::{Playback, Poll},
    scrub::Scrub,
    zoom::Region,
    Aspect, Background, Emphasis, Format, Params, Summary,
};
use snap_core::recording::config::KeyPosition;
use std::{cell::Cell, path::PathBuf, rc::Rc, sync::Arc, time::Duration};

const PLAY_ICON: &[u8] = include_bytes!("../assets/icons/play.svg");
const PAUSE_ICON: &[u8] = include_bytes!("../assets/icons/pause.svg");
const PREVIOUS_ICON: &[u8] = include_bytes!("../assets/icons/chevrons-left.svg");
const NEXT_ICON: &[u8] = include_bytes!("../assets/icons/chevrons-right.svg");
const ZOOM_ICON: &[u8] = include_bytes!("../assets/icons/zoom-in.svg");
const VIDEO_ICON: &[u8] = include_bytes!("../assets/icons/video.svg");
const PALETTE_ICON: &[u8] = include_bytes!("../assets/icons/palette.svg");
const POINTER_ICON: &[u8] = include_bytes!("../assets/icons/mouse-pointer-2.svg");
/// 视频轨与缩放片段轨的颜色（浅底、描边、选中）。
const CLIP_COLORS: (u32, u32) = (0xdbeafe, 0x93c5fd);
const ZOOM_COLORS: (u32, u32, u32) = (0xf3e8ff, 0xd8b4fe, 0xc084fc);
/// 预览防抖间隔。
const DEBOUNCE: Duration = Duration::from_millis(120);
const PANEL: f32 = 268.0;
/// 缩放倍率档位：全局上限与单个片段共用一套。
const SCALES: [f64; 5] = [1.25, 1.5, 1.8, 2.2, 3.0];
/// 时间轴上缩放块两端可拖动改起止的宽度。
const EDGE_GRAB: f32 = 6.0;
/// 键鼠特效可选的颜色（含各自的默认色）。
const FX_COLORS: [[u8; 3]; 8] = [[64, 160, 255], [255, 112, 80], [190, 100, 255], [34, 197, 94], [250, 204, 21], [236, 72, 153], [255, 255, 255], [24, 24, 27]];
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

/// “设为默认”的编辑参数存放位置（设置目录下）。
fn template_path() -> Option<PathBuf> {
    crate::shell::settings_dir().map(|dir| dir.join("polish-defaults.json"))
}

/// 打开编辑窗口；已打开时先关闭旧窗口。
pub fn open(cx: &mut App, video: PathBuf) {
    if let Some(handle) = cx.default_global::<State>().0.take() {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
    let language = crate::shell::settings(cx).appearance.language;
    let title = snap_core::i18n::for_language(&language, "录屏编辑").to_owned();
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
    // 第一次打开（还没有保存的参数）用“设为默认”保存的参数，没有时用内置默认值；键鼠特效只在这里调整。
    let template = template_path().and_then(|path| Params::load_template(&path));
    let params = if Params::path(&video).exists() {
        Params::load(&video)
    } else {
        template.clone().unwrap_or_default()
    };
    let input = polish::recorded_input(&video).map(|input| (input.position, !input.keys.is_empty()));
    match cx.open_window(options, |_, cx| {
        cx.new(|cx| {
            let mut view = PolishWindow {
                video,
                language,
                params,
                template,
                summary: None,
                time_ms: 0.0,
                preview: None,
                loading: true,
                error: None,
                generation: 0,
                selected: None,
                playing: None,
                tracks: Rc::new(Cell::new(Bounds::default())),
                scrubber: None,
                scrub: None,
                block: None,
                stage: Rc::new(Cell::new(Bounds::default())),
                focus_edit: false,
                focus_drag: false,
                tab: Tab::Zoom,
                input,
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
    /// “设为默认”保存的参数（新录像打开时套用）。
    template: Option<Params>,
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
    /// 刻度与轨道区域在窗口中的位置（绘制时记录），把指针横坐标换算成时刻。
    tracks: Rc<Cell<Bounds<Pixels>>>,
    /// 拖动取帧的后台会话与接收画面的任务：第一次拖动时创建，之后一直复用（不必每次重新打开解码器）。
    scrubber: Option<(Arc<Scrub>, Task<()>)>,
    /// 拖动播放头中；值为拖动前是否在播放（松开后继续播放）。
    scrub: Option<bool>,
    /// 正在时间轴上拖动的缩放块。
    block: Option<BlockDrag>,
    /// 预览区在窗口中的位置（绘制时记录），换算焦点方框的位置。
    stage: Rc<Cell<Bounds<Pixels>>>,
    /// 在预览上调整选中片段的焦点：预览改为不缩放的整幅画面，叠加放大范围的方框。
    focus_edit: bool,
    /// 正在拖动焦点方框。
    focus_drag: bool,
    /// 右侧图标栏选中的设置类别。
    tab: Tab,
    /// 录制时记下的输入文件：按键提示的默认位置、有没有按键；没有文件时不显示按键与滚轮提示选项。
    input: Option<(KeyPosition, bool)>,
}

/// 右侧设置的类别：图标栏每次只展开一类。
#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Zoom,
    Look,
    Cursor,
}

/// 缩放块被拖动的部位。
#[derive(Clone, Copy, PartialEq)]
enum Part {
    Start,
    End,
    Body,
}

/// 时间轴上拖动缩放块：拖动中只改显示，松开后一次写入参数。
struct BlockDrag {
    index: usize,
    part: Part,
    /// 按下处的时刻与横坐标。
    grab_ms: f64,
    grab_x: Pixels,
    original: Region,
    /// 移动超过几个像素才算拖动；否则松开按单击处理（播放头跳到这里）。
    moved: bool,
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
        let mut frame_params = params.clone();
        // 调整焦点时看整幅画面：不缩放，方框标出放大后的范围。
        frame_params.zoom &= !self.focus_edit;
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
                    let frame = polish::preview(&video, &frame_params, time)?;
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
        // 只改了导出后是否删除原片：画面不变，不必重画预览。
        if (Params { delete_original: self.params.delete_original, ..before.clone() }) == self.params {
            cx.notify();
            return;
        }
        // 是否跟随光标决定自动片段怎么划分（见 `zoom::suggest`）。
        let zoom_key = |p: &Params| (p.zoom, p.zoom_scale, p.follow, p.regions.clone());
        let zoom_changed = zoom_key(&before) != zoom_key(&self.params);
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
        self.focus_edit = false;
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
        self.focus_edit = false;
        self.selected = self.regions().iter().position(|r| (r.start_ms..r.end_ms).contains(&time_ms));
        if self.playing.is_some() {
            self.play(cx);
        } else {
            self.refresh(false, cx);
        }
    }

    /// 指针横坐标对应的时刻（夹在时长内）。
    fn time_at(&self, x: Pixels) -> f64 {
        let bounds = self.tracks.get();
        let duration = self.summary.as_ref().map_or(0.0, |s| s.duration_ms);
        if bounds.size.width <= px(0.0) {
            return self.time_ms;
        }
        let fraction = f64::from((x - bounds.origin.x) / bounds.size.width).clamp(0.0, 1.0);
        fraction * duration
    }

    /// 拖动取帧会话；没有时创建，并启动接收画面的任务（只在拖动中更新预览，松开后迟到的画面丢弃）。
    fn scrub_session(&mut self, cx: &mut Context<Self>) -> Arc<Scrub> {
        if let Some((session, _)) = &self.scrubber {
            return session.clone();
        }
        let session = Arc::new(Scrub::start(&self.video));
        let frames = session.clone();
        let task = cx.spawn(async move |this, cx| loop {
            let source = frames.clone();
            let poll = cx.background_executor().spawn(async move { source.next(Duration::from_millis(500)) }).await;
            let frame = match poll {
                Poll::Frame(_, frame) => frame,
                Poll::Waiting => continue,
                Poll::Failed(error) => {
                    crate::logging::event("gpui.polish_scrub_failed").message(&error).warn();
                    let _ = this.update(cx, |view, _| view.scrubber = None);
                    break;
                }
                Poll::Finished => break,
            };
            let Some(image) = image::RgbaImage::from_raw(frame.width, frame.height, frame.data) else { continue };
            let alive = this
                .update(cx, |view, cx| {
                    if view.scrub.is_none() {
                        return;
                    }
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
        });
        self.scrubber = Some((session.clone(), task));
        session
    }

    /// 在刻度或轨道上按下：暂停播放，开始拖动播放头。
    fn scrub_begin(&mut self, x: Pixels, cx: &mut Context<Self>) {
        if self.summary.is_none() {
            return;
        }
        let resume = self.playing.take().is_some();
        self.focus_edit = false;
        self.generation += 1; // 丢弃尚未返回的单帧预览
        self.loading = false;
        self.scrub = Some(resume);
        // 先放一个不可能的时刻，保证按下处一定发出请求；取不到位置时恢复原时刻。
        let previous = self.time_ms;
        self.time_ms = -1.0;
        self.scrub_move(x, cx);
        if self.time_ms < 0.0 {
            self.time_ms = previous;
        }
    }

    fn scrub_move(&mut self, x: Pixels, cx: &mut Context<Self>) {
        if self.scrub.is_none() {
            return;
        }
        let time = self.time_at(x);
        if (time - self.time_ms).abs() < 0.5 {
            return;
        }
        self.time_ms = time;
        self.selected = self.regions().iter().position(|r| (r.start_ms..r.end_ms).contains(&time));
        self.scrub_session(cx).request(time, &self.params);
        cx.notify();
    }

    /// 松开：补一张原尺寸预览，拖动前在播放则从这里继续播放。
    fn scrub_end(&mut self, cx: &mut Context<Self>) {
        let Some(resume) = self.scrub.take() else { return };
        if resume {
            self.play(cx);
        } else {
            self.refresh(false, cx);
        }
    }

    /// 上一处 / 下一处：裁剪起止与各缩放片段的开头。
    fn jump(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(duration) = self.summary.as_ref().map(|s| s.duration_ms) else { return };
        let (from, until) = self.params.trim(duration);
        let mut marks: Vec<f64> = self.regions().iter().map(|r| r.start_ms).filter(|t| (from..until).contains(t)).collect();
        marks.extend([from, until]);
        let now = self.time_ms;
        let target = if forward {
            marks.iter().copied().filter(|t| *t > now + 50.0).fold(until, f64::min)
        } else {
            marks.iter().copied().filter(|t| *t < now - 50.0).fold(from, f64::max)
        };
        self.seek(target, cx);
    }

    /// 在缩放块上按下：两端改起止，中间整体平移；没移动就松开时按单击处理。
    fn block_begin(&mut self, index: usize, part: Part, x: Pixels, cx: &mut Context<Self>) {
        let Some(original) = self.regions().get(index).copied() else { return };
        if self.playing.take().is_some() {
            self.refresh(false, cx);
        }
        self.selected = Some(index);
        self.tab = Tab::Zoom;
        self.block = Some(BlockDrag { index, part, grab_ms: self.time_at(x), grab_x: x, original, moved: false });
        cx.notify();
    }

    fn block_move(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let time = self.time_at(x);
        let Some(drag) = self.block.as_mut() else { return };
        if !drag.moved && (x - drag.grab_x).abs() < px(3.0) {
            return;
        }
        drag.moved = true;
        let (index, part, original, delta) = (drag.index, drag.part, drag.original, time - drag.grab_ms);
        let Some(summary) = self.summary.as_mut() else { return };
        // 不越过相邻片段与视频首尾，片段不短于可编辑的最短时长。
        let before = if index > 0 { summary.regions.get(index - 1).map_or(0.0, |r| r.end_ms) } else { 0.0 };
        let after = summary.regions.get(index + 1).map_or(summary.duration_ms, |r| r.start_ms);
        let least = polish::zoom::MIN_EDITED_MS;
        let Some(region) = summary.regions.get_mut(index) else { return };
        match part {
            Part::Start => region.start_ms = (original.start_ms + delta).clamp(before, (original.end_ms - least).max(before)),
            Part::End => region.end_ms = (original.end_ms + delta).clamp((original.start_ms + least).min(after), after),
            Part::Body => {
                let shift = delta.clamp(before - original.start_ms, (after - original.end_ms).max(before - original.start_ms));
                region.start_ms = original.start_ms + shift;
                region.end_ms = original.end_ms + shift;
            }
        }
        cx.notify();
    }

    /// 松开：拖动过就保存新的起止；只是单击中间则把播放头移到这里。
    fn block_end(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let Some(drag) = self.block.take() else { return };
        if !drag.moved {
            if drag.part == Part::Body {
                self.seek(self.time_at(x), cx);
            }
            return;
        }
        let edited = self.regions().to_vec();
        self.edit_regions(cx, |regions, _| *regions = edited);
        self.selected = Some(drag.index);
        cx.notify();
    }

    /// 预览画面中录制画面所在的矩形（窗口坐标）与录制尺寸。
    fn video_rect(&self) -> Option<(Bounds<Pixels>, (f64, f64))> {
        let image = self.preview.as_ref()?;
        let summary = self.summary.as_ref()?;
        let stage = self.stage.get();
        let pixels = image.size(0);
        let (iw, ih) = (f64::from(pixels.width.0), f64::from(pixels.height.0));
        let (sw, sh) = (f64::from(f32::from(stage.size.width)), f64::from(f32::from(stage.size.height)));
        if iw <= 0.0 || ih <= 0.0 || sw <= 0.0 || sh <= 0.0 {
            return None;
        }
        // 预览按 contain 居中显示。
        let fit = (sw / iw).min(sh / ih);
        let ox = f64::from(f32::from(stage.origin.x)) + (sw - iw * fit) / 2.0;
        let oy = f64::from(f32::from(stage.origin.y)) + (sh - ih * fit) / 2.0;
        let layout = polish::compose::Layout::fit((iw as u32, ih as u32), summary.size, &self.params);
        let (x, y, w, h) = layout.inner;
        let rect = Bounds::new(
            point(px((ox + x * fit) as f32), px((oy + y * fit) as f32)),
            size(px((w * fit) as f32), px((h * fit) as f32)),
        );
        Some((rect, (f64::from(summary.size.0), f64::from(summary.size.1))))
    }

    /// 选中片段放大后的范围（窗口坐标）。
    fn focus_box(&self) -> Option<Bounds<Pixels>> {
        let region = self.selected.and_then(|i| self.regions().get(i))?;
        let (rect, source) = self.video_rect()?;
        let scale = region.scale.max(1.0) as f32;
        let (w, h) = (rect.size.width / scale, rect.size.height / scale);
        let cx = rect.origin.x + rect.size.width * (region.focus.0 / source.0) as f32;
        let cy = rect.origin.y + rect.size.height * (region.focus.1 / source.1) as f32;
        let left = (cx - w / 2.0).clamp(rect.origin.x, rect.origin.x + rect.size.width - w);
        let top = (cy - h / 2.0).clamp(rect.origin.y, rect.origin.y + rect.size.height - h);
        Some(Bounds::new(point(left, top), size(w, h)))
    }

    fn toggle_focus_edit(&mut self, cx: &mut Context<Self>) {
        let editing = !self.focus_edit;
        if self.playing.take().is_some() {
            cx.notify();
        }
        self.focus_edit = editing;
        self.refresh(false, cx);
    }

    /// 拖动焦点方框：方框中心跟随指针，夹在画面内（与镜头的夹取一致），松开后保存。
    fn focus_move(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some((rect, source)) = self.video_rect() else { return };
        let Some(index) = self.selected else { return };
        let Some(region) = self.summary.as_mut().and_then(|s| s.regions.get_mut(index)) else { return };
        let fraction = |offset: Pixels, extent: Pixels| f64::from((offset / extent).clamp(0.0, 1.0));
        let half = |extent: f64| extent / region.scale.max(1.0) / 2.0;
        let x = fraction(position.x - rect.origin.x, rect.size.width) * source.0;
        let y = fraction(position.y - rect.origin.y, rect.size.height) * source.1;
        // 手动选了位置，这一段不再按光标自动分镜头。
        region.auto = false;
        region.focus = (x.clamp(half(source.0), source.0 - half(source.0)), y.clamp(half(source.1), source.1 - half(source.1)));
        cx.notify();
    }

    fn focus_end(&mut self, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.focus_drag) {
            return;
        }
        let Some(index) = self.selected else { return };
        // 显示用的片段已是规整后的结果，整体写回即可（下标与参数里的未规整列表可能不一致）。
        let edited = self.regions().to_vec();
        self.edit_regions(cx, |regions, _| *regions = edited);
        self.selected = Some(index);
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
        // 倍率与自动片段一致：全局上限按录制区域大小折算，但至少是最低一档。
        let Some(size) = self.summary.as_ref().map(|s| (f64::from(s.size.0), f64::from(s.size.1))) else { return };
        let scale = polish::zoom::effective_scale(self.params.zoom_scale, size).max(SCALES[0]);
        self.edit_regions(cx, |regions, _| {
            // 与已有片段重叠时让出位置：从当前片段结束处开始。
            let start = regions.iter().find(|r| (r.start_ms..r.end_ms).contains(&time)).map_or(time, |r| r.end_ms);
            regions.push(Region { start_ms: start, end_ms: start + 2000.0, focus, scale, auto: false });
        });
    }

    fn move_focus_to_cursor(&mut self, cx: &mut Context<Self>) {
        let Ok(focus) = polish::cursor_at(&self.video, self.time_ms) else { return };
        self.edit_regions(cx, |regions, selected| {
            if let Some(region) = selected.and_then(|i| regions.get_mut(i)) {
                region.focus = focus;
                region.auto = false;
            }
        });
    }

    /// 把当前参数存为以后新录像的默认值。
    fn save_template(&mut self, cx: &mut Context<Self>) {
        let Some(path) = template_path() else { return };
        match self.params.save_template(&path) {
            Ok(()) => self.template = Some(self.params.as_template()),
            Err(error) => crate::logging::event("gpui.polish_template_save_failed").message(&error).warn(),
        }
        cx.notify();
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

/// 精确到 0.1 秒，用于缩放片段起止。
fn clock_tenths(ms: f64) -> String {
    let tenths = (ms / 100.0).max(0.0).round() as u64;
    format!("{}:{:02}.{}", tenths / 600, tenths / 10 % 60, tenths % 10)
}

/// 刻度间隔（毫秒）：让整条时间轴大约 5–10 格。
fn tick_interval(duration_ms: f64) -> f64 {
    [500.0, 1000.0, 2000.0, 5000.0, 10_000.0, 15_000.0, 30_000.0, 60_000.0, 120_000.0, 300_000.0]
        .into_iter()
        .find(|step| duration_ms / step <= 10.0)
        .unwrap_or(600_000.0)
}

/// 刻度文字：间隔不足 1 秒时带十分位。
fn tick_label(ms: f64, interval: f64) -> String {
    if interval < 1000.0 {
        clock_tenths(ms)
    } else {
        let seconds = (ms / 1000.0).round() as u64;
        format!("{}:{:02}", seconds / 60, seconds % 60)
    }
}

impl Render for PolishWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = crate::theme::c();
        let p = self.params.clone();
        let duration = self.summary.as_ref().map_or(0.0, |s| s.duration_ms);
        let regions = self.summary.as_ref().map(|s| s.regions.clone()).unwrap_or_default();

        // 预览区：成品画面、加载与错误提示。
        let stage_bounds = self.stage.clone();
        let focus_box = self.focus_edit.then(|| self.focus_box()).flatten().map(|area| {
            let origin = self.stage.get().origin;
            let scale = self.selected.and_then(|i| regions.get(i)).map_or(1.0, |r| r.scale);
            div()
                .absolute()
                .left(area.origin.x - origin.x)
                .top(area.origin.y - origin.y)
                .w(area.size.width)
                .h(area.size.height)
                .rounded(px(4.0))
                .border_2()
                .border_color(rgb(0xffffff))
                .bg(rgba(0xffffff_22))
                .child(div().m(px(4.0)).text_xs().text_color(rgb(0xffffff)).child(format!("{}×", (scale * 100.0).round() / 100.0)))
        });
        let editing_focus = self.focus_edit && self.selected.is_some();
        let mut stage = div()
            .id("polish-stage")
            .relative()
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
            }))
            .child(canvas(move |area, _, _| stage_bounds.set(area), |_, _, _, _| {}).absolute().size_full())
            .children(focus_box);
        if editing_focus {
            stage = stage.cursor(CursorStyle::Crosshair).on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, event: &MouseDownEvent, _, cx| {
                    v.focus_drag = true;
                    v.focus_move(event.position, cx);
                }),
            );
        }

        let (keep_from, keep_to) = self.params.trim(duration);
        let fraction = |ms: f64| if duration > 0.0 { (ms / duration).clamp(0.0, 1.0) as f32 } else { 0.0 };

        // 控制条按裁剪、播放、导出时长三组排布，窄窗口时整组换行。
        let playing = self.playing.is_some();
        let round = |id: &'static str, icon: &'static [u8], size: f32, primary: bool| {
            div()
                .id(id)
                .size(px(size))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .cursor_pointer()
                .bg(rgb(if primary { c.text } else { c.surface }))
                .hover(|s| s.opacity(0.8))
                .child(Icon::default().data(icon).size(px(size * 0.45)).text_color(rgb(if primary { c.surface } else { c.text })))
        };
        let time_label = |ms: f64| div().min_w(px(52.0)).whitespace_nowrap().text_xs().text_color(rgb(c.muted)).child(clock_tenths(ms));
        let trimming = self.params.trim_start_ms > 0.0 || self.params.trim_end_ms.is_some();
        let controls = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .whitespace_nowrap()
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
                    })),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(time_label(self.time_ms).text_right())
                    .child(round("jump-back", PREVIOUS_ICON, 28.0, false).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.jump(false, cx))))
                    .child(
                        round("play", if playing { PAUSE_ICON } else { PLAY_ICON }, 34.0, true)
                            .on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.toggle_play(cx))),
                    )
                    .child(round("jump-next", NEXT_ICON, 28.0, false).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.jump(true, cx))))
                    .child(time_label(duration)),
            )
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(rgb(c.muted))
                    .child(format!("{} {}", self.t("导出时长"), clock_tenths(keep_to - keep_from))),
            );

        // 时间刻度：按时长挑间隔，最多约 10 格。
        let interval = tick_interval(duration);
        let ticks = (0..=(duration / interval).floor() as usize).map(|i| {
            let at = i as f64 * interval;
            div()
                .absolute()
                .top_0()
                .left(relative(fraction(at)))
                .flex()
                .flex_col()
                .items_start()
                .child(div().w(px(1.0)).h(px(5.0)).bg(rgb(c.border)))
                .child(div().ml(px(-12.0)).w(px(24.0)).flex().justify_center().text_size(px(10.0)).text_color(rgb(c.muted)).child(tick_label(at, interval)))
        });
        let ruler = div().relative().h(px(22.0)).children(ticks);

        // 视频轨：裁掉的部分盖一层暗色。
        let shade = |from: f64, to: f64| {
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(fraction(from)))
                .w(relative(fraction(to) - fraction(from)))
                .bg(rgba(0x0000_0055))
        };
        let clip = div()
            .relative()
            .h(px(28.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(rgb(CLIP_COLORS.1))
            .bg(rgb(CLIP_COLORS.0))
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .child(Icon::default().data(VIDEO_ICON).size(px(14.0)).text_color(rgb(0x3b82f6)))
            .children((keep_from > 0.0).then(|| shade(0.0, keep_from)))
            .children((keep_to < duration).then(|| shade(keep_to, duration)));

        // 缩放片段轨：每段一个紫色块，标出倍率；播放头所在的片段为选中。
        // 拖两端改起止，拖中间整体平移，单击中间把播放头移到这里。
        let grab = |part: Part, index: usize| {
            cx.listener(move |v: &mut Self, event: &MouseDownEvent, _, cx: &mut Context<Self>| {
                cx.stop_propagation();
                v.block_begin(index, part, event.position.x, cx);
            })
        };
        let edge = |id: &'static str, index: usize, part: Part| {
            let handle = div().id((id, index)).absolute().top_0().bottom_0().w(px(EDGE_GRAB)).cursor(CursorStyle::ResizeLeftRight);
            let handle = if part == Part::Start { handle.left_0() } else { handle.right_0() };
            handle.on_mouse_down(MouseButton::Left, grab(part, index))
        };
        let blocks = regions.iter().enumerate().map(|(index, region)| {
            let selected = self.selected == Some(index);
            div()
                .id(("zoom-block", index))
                .cursor(CursorStyle::OpenHand)
                .on_mouse_down(MouseButton::Left, grab(Part::Body, index))
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(fraction(region.start_ms)))
                .w(relative(fraction(region.end_ms) - fraction(region.start_ms)))
                .rounded(px(6.0))
                .border_1()
                .border_color(rgb(ZOOM_COLORS.2))
                .bg(rgb(if selected { ZOOM_COLORS.1 } else { ZOOM_COLORS.0 }))
                .overflow_hidden()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(4.0))
                .text_xs()
                .text_color(rgb(0x6b21a8))
                .child(Icon::default().data(ZOOM_ICON).size(px(12.0)).text_color(rgb(0x7e22ce)))
                .child(format!("{}×", (region.scale * 100.0).round() / 100.0))
                .child(edge("zoom-start", index, Part::Start))
                .child(edge("zoom-end", index, Part::End))
        });
        let zoom_track = div().relative().h(px(28.0)).children(blocks);

        // 播放头：贯穿刻度与两条轨道，顶部一个圆点。
        let playhead = div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(relative(fraction(self.time_ms)))
            .ml(px(-5.0))
            .w(px(10.0))
            .flex()
            .flex_col()
            .items_center()
            .child(div().size(px(10.0)).rounded_full().bg(rgb(c.active_fg)))
            .child(div().flex_1().w(px(2.0)).bg(rgb(c.active_fg)));
        let bounds = self.tracks.clone();
        let tracks = div()
            .id("polish-tracks")
            .relative()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .cursor(CursorStyle::PointingHand)
            .child(canvas(move |area, _, _| bounds.set(area), |_, _, _, _| {}).absolute().size_full())
            .child(ruler)
            .child(clip)
            .children(p.zoom.then_some(zoom_track))
            .child(playhead)
            .on_mouse_down(MouseButton::Left, cx.listener(|v, event: &MouseDownEvent, _, cx| v.scrub_begin(event.position.x, cx)));
        let player = div().flex_none().flex().flex_col().gap(px(8.0)).child(controls).child(tracks);

        let section = |title: String| div().mt(px(14.0)).mb(px(6.0)).text_xs().font_weight(FontWeight::SEMIBOLD).text_color(rgb(c.muted)).child(title);
        let row = || div().flex().flex_wrap().gap(px(6.0));

        // 缩放。
        let mut zoom = row().child(chip("zoom-on", self.t("自动缩放"), p.zoom).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.zoom = !p.zoom))));
        if p.zoom {
            // 强调方式：推近镜头，或镜头不动只聚光（保留整体画面）。
            zoom = zoom
                .child(chip("emphasis-zoom", self.t("推近"), p.emphasis == Emphasis::Zoom).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.emphasis = Emphasis::Zoom))))
                .child(chip("emphasis-spotlight", self.t("聚光"), p.emphasis == Emphasis::Spotlight).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.emphasis = Emphasis::Spotlight))));
            for (index, scale) in SCALES.into_iter().enumerate() {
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
            if p.regions.is_some() {
                // 手动编辑后片段各自保存倍率，上方的全局倍率不再改动它们。
                spans = spans.child(div().text_xs().text_color(rgb(c.muted)).child(self.t("片段已手动编辑，上方倍率在重新自动生成后生效")));
            }
            if let Some(region) = self.selected.and_then(|i| regions.get(i)).copied() {
                spans = spans.child(
                    div()
                        .text_xs()
                        .text_color(rgb(c.muted))
                        .child(format!("{} – {}", clock_tenths(region.start_ms), clock_tenths(region.end_ms))),
                );
                let mut scales = row();
                for (index, scale) in SCALES.into_iter().enumerate() {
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
                        .child(
                            chip("span-focus-edit", self.t("在画面上调整焦点"), self.focus_edit)
                                .on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.toggle_focus_edit(cx))),
                        )
                        .child(chip("span-focus", self.t("焦点移到此刻光标"), false).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.move_focus_to_cursor(cx))))
                        .child(chip("span-delete", self.t("删除片段"), false).on_click(cx.listener(|v, _: &ClickEvent, _, cx| {
                            v.edit_regions(cx, |regions, selected| {
                                if let Some(i) = selected.filter(|&i| i < regions.len()) {
                                    regions.remove(i);
                                }
                            })
                        }))),
                );
                if self.focus_edit {
                    spans = spans.child(div().text_xs().text_color(rgb(c.muted)).child(self.t("拖动画面上的方框，设置这一段放大的位置")));
                }
            } else if !regions.is_empty() {
                spans = spans.child(div().text_xs().text_color(rgb(c.muted)).child(self.t("把播放头拖到紫色缩放片段上即可编辑")));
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
        let mut cursor_size = row().child(chip("cursor-on", self.t("显示光标"), p.cursor).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.cursor = !p.cursor))));
        for (index, scale) in [1.0, 1.5, 2.0].into_iter().enumerate() {
            cursor_size = cursor_size.child(
                chip(("cursor-scale", index), format!("{scale}×"), (p.cursor_scale - scale).abs() < 1e-9)
                    .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| v.change(cx, |p| p.cursor_scale = scale))),
            );
        }
        let effects = row()
            .child(chip("smooth", self.t("平滑"), p.smooth).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.smooth = !p.smooth))))
            .child(chip("bounce", self.t("点击回弹"), p.bounce).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.bounce = !p.bounce))))
            .child(chip("sway", self.t("随速度倾斜"), p.sway).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.sway = !p.sway))));

        // 键鼠特效：点击光圈、移动尾迹、拖动轨迹、滚轮提示（录像带输入文件时），随镜头一起缩放。
        let mut mouse = row()
            .child(chip("ripple", self.t("点击光圈"), p.ripple).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.ripple = !p.ripple))))
            .child(chip("trail", self.t("鼠标移动尾迹"), p.trail).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.trail = !p.trail))))
            .child(chip("drag-path", self.t("按住拖动轨迹"), p.drag_path).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.drag_path = !p.drag_path))));
        if self.input.is_some() {
            mouse = mouse.child(
                chip("wheel-hint", self.t("滚轮方向提示"), p.wheel_hint).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.wheel_hint = !p.wheel_hint))),
            );
        }
        let keys_shown = self.input.is_some_and(|(_, keys)| keys) && p.keys;
        let any_effect = p.ripple || p.trail || p.drag_path || (p.wheel_hint && self.input.is_some()) || keys_shown;
        let mut style = div().flex().flex_col().gap(px(6.0));
        if any_effect {
            let mut sizes = row();
            for (index, size) in [16u32, 24, 32, 48, 64].into_iter().enumerate() {
                sizes = sizes.child(
                    chip(("fx-size", index), format!("{size} px"), p.effect_size == size)
                        .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| v.change(cx, |p| p.effect_size = size))),
                );
            }
            let mut durations = row();
            for (index, duration) in [400u32, 800, 1200, 2000].into_iter().enumerate() {
                durations = durations.child(
                    chip(("fx-duration", index), format!("{duration} ms"), p.effect_duration_ms == duration)
                        .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| v.change(cx, |p| p.effect_duration_ms = duration))),
                );
            }
            style = style
                .child(div().text_xs().text_color(rgb(c.muted)).child(self.t("效果尺寸")))
                .child(sizes)
                .child(div().text_xs().text_color(rgb(c.muted)).child(self.t("持续时间")))
                .child(durations);
            // 颜色：用到哪种才显示哪一行。
            let wheel = p.wheel_hint && self.input.is_some();
            let rows: [(&str, bool); 3] = [("左键 / 移动 / 滚轮", p.ripple || p.trail || wheel), ("右键 / 拖动", p.ripple || p.drag_path), ("双击", p.ripple)];
            for (field, (label, shown)) in rows.into_iter().enumerate() {
                if !shown {
                    continue;
                }
                let current = p.click_colors[field];
                let mut swatches = div().flex().flex_wrap().items_center().gap(px(4.0));
                for (index, color) in FX_COLORS.into_iter().enumerate() {
                    let value = (u32::from(color[0]) << 16) | (u32::from(color[1]) << 8) | u32::from(color[2]);
                    swatches = swatches.child(
                        crate::color_dot::color_dot(value, c.active_fg, color == current)
                            .id(("fx-color", field * 16 + index))
                            .cursor_pointer()
                            .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| v.change(cx, |p| p.click_colors[field] = color))),
                    );
                }
                style = style.child(div().text_xs().text_color(rgb(c.muted)).child(self.t(label))).child(swatches);
            }
        }

        // 按键提示：录制时记下的快捷键，画在成品角落。
        let key_hints = self.input.filter(|(_, keys)| *keys).map(|(recorded, _)| {
            let mut options = row().child(chip("keys-on", self.t("显示"), p.keys).on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.keys = !p.keys))));
            if p.keys {
                let current = p.key_position.unwrap_or(recorded);
                for (index, (key, position)) in
                    [("左上角", KeyPosition::TopLeft), ("左下角", KeyPosition::BottomLeft), ("右下角", KeyPosition::BottomRight)].into_iter().enumerate()
                {
                    options = options.child(
                        chip(("keys-position", index), self.t(key), current == position)
                            .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| v.change(cx, |p| p.key_position = Some(position)))),
                    );
                }
            }
            options
        });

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

        let is_default = self.template.as_ref() == Some(&self.params.as_template());
        // 导出：格式在导出按钮旁选择（录制时不再区分格式）。
        let actions = div()
            .pt(px(10.0))
            .border_t_1()
            .border_color(rgb(c.border))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(rgb(c.muted)).child(self.t("导出格式")))
            .child(formats)
            .child(row().child(
                chip("delete-original", self.t("导出后把原片移到回收站"), p.delete_original)
                    .on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| p.delete_original = !p.delete_original))),
            ))
            .children(self.loading.then(|| div().text_xs().text_color(rgb(c.muted)).child(self.t("正在生成预览…"))))
            .child(
                div()
                    .flex()
                    .gap(px(8.0))
                    // 恢复内置默认值，只改这段录像（裁剪与手动缩放片段也清掉）。
                    .child(chip("reset", self.t("恢复默认"), false).flex_1().on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.change(cx, |p| *p = Params::default()))))
                    // 把当前参数存为新录像的默认值（不含裁剪与缩放片段）；已是默认时按钮显示为选中。
                    .child(
                        chip("set-default", self.t(if is_default { "已是默认" } else { "设为默认" }), is_default)
                            .flex_1()
                            .on_click(cx.listener(|v, _: &ClickEvent, _, cx| v.save_template(cx))),
                    ),
            )
            .child(chip("export", self.t("导出"), true).on_click(cx.listener(|v, _: &ClickEvent, window, cx| v.export(window, cx))));

        // 当前类别的设置（可滚动），下方固定导出区。
        let content = div().id("polish-panel").flex_1().min_h(px(0.0)).flex().flex_col().overflow_y_scroll();
        let content = match self.tab {
            Tab::Zoom => content
                .child(section(self.t("缩放")).mt(px(0.0)))
                .child(zoom)
                .children(p.zoom.then(|| section(self.t("缩放片段"))))
                .child(spans),
            Tab::Look => content
                .child(section(self.t("背景")).mt(px(0.0)))
                .child(backgrounds)
                .child(section(self.t("画面比例")))
                .child(aspects)
                .child(section(self.t("留白")))
                .child(padding)
                .child(section(self.t("圆角")))
                .child(corners),
            Tab::Cursor => content
                .child(section(self.t("光标")).mt(px(0.0)))
                .child(cursor_size)
                .child(section(self.t("光标效果")))
                .child(effects)
                .child(section(self.t("键鼠特效")))
                .child(mouse)
                .children(key_hints.is_some().then(|| section(self.t("按键提示"))))
                .children(key_hints)
                .child(div().mt(px(10.0)).child(style)),
        };
        let panel = div().w(px(PANEL)).h_full().flex().flex_col().gap(px(10.0)).child(content).child(actions);

        // 图标栏：由最宽的本地化标签决定宽度，所有按钮等宽。
        let rail_item = |tab: Tab, icon: &'static [u8], label: String, id: &'static str| {
            let on = self.tab == tab;
            div()
                .id(id)
                .min_w(px(52.0))
                .px(px(8.0))
                .py(px(8.0))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(4.0))
                .rounded(px(8.0))
                .cursor_pointer()
                .text_size(px(10.0))
                .whitespace_nowrap()
                .text_color(rgb(if on { c.active_fg } else { c.muted }))
                .bg(rgb(if on { c.active_bg } else { c.surface }))
                .hover(|s| s.bg(rgb(c.hover)))
                .child(Icon::default().data(icon).size(px(18.0)).text_color(rgb(if on { c.active_fg } else { c.muted })))
                .child(label)
                .on_click(cx.listener(move |v, _: &ClickEvent, _, cx| {
                    v.tab = tab;
                    cx.notify();
                }))
        };
        let rail = div()
            .h_full()
            .flex_none()
            .pl(px(10.0))
            .border_l_1()
            .border_color(rgb(c.border))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(rail_item(Tab::Zoom, ZOOM_ICON, self.t("缩放"), "tab-zoom"))
            .child(rail_item(Tab::Look, PALETTE_ICON, self.t("外观"), "tab-look"))
            .child(rail_item(Tab::Cursor, POINTER_ICON, self.t("光标"), "tab-cursor"));

        div()
            .size_full()
            .p(px(14.0))
            .flex()
            .gap(px(14.0))
            .bg(rgb(c.surface))
            .text_color(rgb(c.text))
            // 拖动播放头：在窗口内任意位置移动都跟随，松开（或在窗口外松开后回来）结束。
            .on_mouse_move(cx.listener(|v, event: &MouseMoveEvent, _, cx| {
                let pressed = event.pressed_button == Some(MouseButton::Left);
                if v.block.is_some() {
                    if pressed {
                        v.block_move(event.position.x, cx);
                    } else {
                        v.block_end(event.position.x, cx);
                    }
                }
                if v.focus_drag {
                    if pressed {
                        v.focus_move(event.position, cx);
                    } else {
                        v.focus_end(cx);
                    }
                }
                if v.scrub.is_some() {
                    if event.pressed_button == Some(MouseButton::Left) {
                        v.scrub_move(event.position.x, cx);
                    } else {
                        v.scrub_end(cx);
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|v, event: &MouseUpEvent, _, cx| {
                    v.block_end(event.position.x, cx);
                    v.focus_end(cx);
                    v.scrub_end(cx);
                }),
            )
            .child(div().flex_1().min_w(px(0.0)).h_full().flex().flex_col().gap(px(10.0)).child(stage).child(player))
            .child(panel)
            .child(rail)
    }
}

#[cfg(test)]
mod tests {
    use super::{clock_tenths, tick_interval, tick_label, video_from_args};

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
    fn clock_shows_minutes_seconds_and_tenths() {
        assert_eq!(clock_tenths(3_240.0), "0:03.2");
        assert_eq!(clock_tenths(75_960.0), "1:16.0");
    }

    #[test]
    fn ruler_picks_readable_tick_intervals() {
        // 5 秒录屏每 0.5 秒一格（与 Recordly 相同），长录屏逐级放宽，始终不超过 10 格。
        assert_eq!(tick_interval(5_000.0), 500.0);
        assert_eq!(tick_interval(13_000.0), 2000.0);
        assert_eq!(tick_interval(90_000.0), 10_000.0);
        assert_eq!(tick_label(1500.0, 500.0), "0:01.5");
        assert_eq!(tick_label(62_000.0, 2000.0), "1:02");
    }
}
