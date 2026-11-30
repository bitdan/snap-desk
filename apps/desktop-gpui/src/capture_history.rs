//! 截图会话回放：成功截图的整屏底图存在磁盘（[`snap_core::capture::history`]），内存只留选区、标注等元数据，
//! 独立于剪贴板历史。设置“重启后保留截图历史”关闭时，启动与退出都清空磁盘记录。`,` 回到上一张、`.` 前往下一张，越过最新一张时回到本次现场，不重新抓屏。
//! F5 刷新（[`refresh`]）则重新抓屏替换现场画面，与回放共用换图逻辑。
//!
//! 回放的画面没有吸附候选与窗口来源（历史 HWND 已失效），不执行“截图后动作”，也不再计入历史。
use super::{current, display_frame, open_overlays, Overlay, Session};
use gpui_kit::*;
use image::RgbaImage;
use snap_core::{
    annotations::{edit::Bounds as ImageBounds, Annotation},
    capture::{history::Store, Display, Rect},
};
use std::sync::Arc;

/// 超过该像素数的截图不加入历史。
const MAX_PIXELS: u64 = 32_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Previous,
    Next,
}

/// 冻结画面与其坐标系；回放与返回现场时整体替换。
#[derive(Clone)]
struct Frame {
    origin: (i32, i32),
    displays: Vec<Display>,
    layout_key: String,
}

/// 一条磁盘记录的元数据；底图回看时再从磁盘读取。
struct Snapshot {
    id: String,
    frame: Frame,
    rect: Rect,
    shapes: Vec<Annotation>,
}

impl Snapshot {
    fn from_saved((id, state): (String, snap_core::capture::history::State)) -> Self {
        Self {
            id,
            frame: Frame { origin: state.origin, displays: state.displays, layout_key: state.layout_key },
            rect: state.rect,
            shapes: state.shapes,
        }
    }
}

/// 开始回放前的现场；向前越过最新历史时恢复。
struct Live {
    frame: Frame,
    image: Arc<RgbaImage>,
    targets: Vec<crate::selection::Snap>,
    window_targets: Vec<crate::recording::WindowTarget>,
    selection: Option<Rect>,
    shapes: Vec<Annotation>,
}

/// 最旧的在前。
#[derive(Default)]
struct History {
    entries: Vec<Snapshot>,
    cursor: Option<usize>,
    live: Option<Live>,
}
impl Global for History {}

/// 启动时调用：保留历史时读入磁盘记录（按当前张数上限裁剪），否则清空上次运行留下的记录。
pub fn init(cx: &mut App, persist: bool, limit: u32) {
    let Some(store) = Store::default_location() else {
        return;
    };
    cx.spawn(async move |cx| {
        let entries = cx
            .background_executor()
            .spawn(async move {
                if persist {
                    store.trim(limit as usize);
                    store.list()
                } else {
                    if let Err(error) = store.clear() {
                        crate::logging::event("gpui.capture_history_clear_failed").message(&error).warn();
                    }
                    Vec::new()
                }
            })
            .await;
        cx.update(|cx| {
            log::info!("event=gpui.capture_history_loaded entries={} persist={persist}", entries.len());
            cx.default_global::<History>().entries = entries.into_iter().map(Snapshot::from_saved).collect();
        });
    })
    .detach();
}

/// 退出前调用：不保留历史时清空磁盘记录。
pub fn shutdown(cx: &App) {
    if crate::shell::settings(cx).screenshot_history_persist {
        return;
    }
    if let Some(Err(error)) = Store::default_location().map(|store| store.clear()) {
        crate::logging::event("gpui.capture_history_clear_failed").message(&error).warn();
    }
}

/// 下一个位置：`None` 为现场。
fn destination(len: usize, cursor: Option<usize>, direction: Direction) -> Option<usize> {
    match (direction, cursor) {
        (Direction::Previous, None) => len.checked_sub(1),
        (Direction::Previous, Some(index)) => Some(index.saturating_sub(1)),
        (Direction::Next, Some(index)) if index + 1 < len => Some(index + 1),
        (Direction::Next, _) => None,
    }
}

/// 回放中显示的位置（从 1 开始）与总数。
pub fn position(cx: &App) -> Option<(usize, usize)> {
    let history = cx.try_global::<History>()?;
    history
        .cursor
        .map(|index| (index + 1, history.entries.len()))
}

pub fn has_entries(cx: &App) -> bool {
    cx.try_global::<History>()
        .is_some_and(|h| !h.entries.is_empty())
}

/// 新会话开始或会话结束：回到现场状态。
pub fn reset(cx: &mut App) {
    if cx.has_global::<History>() {
        let history = cx.global_mut::<History>();
        history.cursor = None;
        history.live = None;
    }
}

/// 复制、保存或贴图成功后记住本次截图；压缩在后台进行，失败只记日志，不影响导出结果。
pub fn remember(cx: &mut App, session: &Entity<Session>) {
    let s = session.read(cx);
    let Some(rect) = s.selection else {
        return;
    };
    if s.recording || position(cx).is_some() {
        return;
    }
    let image = s.image.clone();
    if u64::from(image.width()) * u64::from(image.height()) > MAX_PIXELS {
        return;
    }
    let frame = Frame {
        origin: s.origin,
        displays: s.displays.clone(),
        layout_key: s.layout_key.clone(),
    };
    let shapes = s.editor.shapes().to_vec();
    let Some(store) = Store::default_location() else {
        return;
    };
    let limit = crate::shell::settings(cx).screenshot_history_limit as usize;
    cx.spawn(async move |cx| {
        // 编码、写盘与按上限清理都在后台；完成后用磁盘上的列表替换内存元数据。
        let saved = cx
            .background_executor()
            .spawn(async move {
                let png = super::png(&image)?;
                if png.len() as u64 > snap_core::capture::history::MAX_BYTES {
                    return Ok(None);
                }
                let state = snap_core::capture::history::State {
                    origin: frame.origin,
                    displays: frame.displays,
                    layout_key: frame.layout_key,
                    rect,
                    shapes,
                    saved_at: snap_core::history_store::now_millis(),
                };
                store.push(&png, &state, limit)?;
                Ok::<_, String>(Some((store.list(), store.bytes())))
            })
            .await;
        match saved {
            Ok(Some((entries, bytes))) => cx.update(|cx| {
                // 回看中不替换列表，免得游标指向别的记录；本次运行结束前不会出现（回看时不记录）。
                if position(cx).is_some() {
                    return;
                }
                let history = cx.default_global::<History>();
                history.entries = entries.into_iter().map(Snapshot::from_saved).collect();
                log::info!(
                    "event=gpui.capture_history_added entries={} bytes={bytes}",
                    history.entries.len()
                );
            }),
            Ok(None) => log::info!("event=gpui.capture_history_skipped reason=too_large"),
            Err(error) => crate::logging::event("gpui.capture_history_failed").message(&error).warn(),
        }
    })
    .detach();
}

/// 切换到上一张或下一张。只在空闲的截图会话中生效（录屏框选、导出中、正在绘制或输入时忽略）。
pub fn replay(cx: &mut App, direction: Direction) {
    let Some(session) = current(cx) else {
        return;
    };
    {
        let s = session.read(cx);
        if s.recording || s.busy || s.drag.is_some() || s.editor.pending || s.editor.interacting() {
            return;
        }
    }
    let Some(history) = cx.try_global::<History>() else {
        return;
    };
    let next = destination(history.entries.len(), history.cursor, direction);
    if history.entries.is_empty() || next == history.cursor {
        return;
    }
    match next {
        Some(index) => {
            let id = history.entries[index].id.clone();
            let Some(store) = Store::default_location() else {
                return;
            };
            session.update(cx, |s, _| s.busy = true);
            cx.spawn(async move |cx| {
                let decoded = cx
                    .background_executor()
                    .spawn(async move {
                        let png = store.load_png(&id)?;
                        image::load_from_memory(&png)
                            .map(|image| image.to_rgba8())
                            .map_err(|e| format!("读取截图历史失败：{e}"))
                    })
                    .await;
                cx.update(|cx| {
                    session.update(cx, |s, _| s.busy = false);
                    match decoded {
                        Ok(image) => show_entry(cx, &session, index, image),
                        Err(error) => {
                            crate::logging::event("gpui.capture_replay_failed").message(&error).warn()
                        }
                    }
                });
            })
            .detach();
        }
        None => show_live(cx, &session),
    }
}

fn show_entry(cx: &mut App, session: &Entity<Session>, index: usize, image: RgbaImage) {
    // 解码期间会话可能已结束或换了新会话。
    if current(cx).is_none_or(|active| active != *session) {
        return;
    }
    let history = cx.default_global::<History>();
    let Some(saved) = history.entries.get(index) else {
        return;
    };
    let (frame, rect, shapes) = (saved.frame.clone(), saved.rect, saved.shapes.clone());
    let total = history.entries.len();
    let leaving_live = history.cursor.is_none();
    history.cursor = Some(index);
    if leaving_live {
        let s = session.read(cx);
        let live = Live {
            frame: Frame {
                origin: s.origin,
                displays: s.displays.clone(),
                layout_key: s.layout_key.clone(),
            },
            image: s.image.clone(),
            targets: s.targets.clone(),
            window_targets: s.window_targets.clone(),
            selection: s.selection,
            shapes: s.editor.shapes().to_vec(),
        };
        cx.global_mut::<History>().live = Some(live);
    }
    log::info!(
        "event=gpui.capture_replay index={} total={total}",
        index + 1
    );
    apply(
        cx,
        session,
        frame,
        Arc::new(image),
        Vec::new(),
        Vec::new(),
        Some(rect),
        shapes,
    );
}

fn show_live(cx: &mut App, session: &Entity<Session>) {
    let history = cx.default_global::<History>();
    history.cursor = None;
    let Some(live) = history.live.take() else {
        return;
    };
    log::info!("event=gpui.capture_replay_live");
    apply(
        cx,
        session,
        live.frame,
        live.image,
        live.targets,
        live.window_targets,
        live.selection,
        live.shapes,
    );
}

/// 刷新截图（F5）：隐藏浮层重新拍屏，换上最新画面，保留选区与标注；显示器布局变了则清空重选。
/// 回放历史、录屏框选、导出中、正在绘制或输入时忽略。
pub fn refresh(cx: &mut App) {
    let Some(session) = current(cx) else {
        return;
    };
    {
        let s = session.read(cx);
        if s.recording || s.busy || s.drag.is_some() || s.editor.pending || s.editor.interacting() || s.editor.text.is_some() {
            return;
        }
    }
    if position(cx).is_some() {
        return;
    }
    let include_cursor = session.read(cx).include_cursor;
    let snap = crate::shell::settings(cx).screenshot_snap;
    // 不隐藏浮层：先撤掉选区外的遮罩重绘，再连同选框、工具栏一起截屏。遮罩若留着，
    // 每按一次就多压一层半透明黑，画面越来越暗。
    session.update(cx, |s, cx| {
        s.busy = true;
        s.unmasked = true;
        cx.notify();
    });
    cx.spawn(async move |cx| {
        // 等撤掉遮罩的一帧合成上屏。浮层是 DirectComposition 透明窗口，两次 DwmFlush 后截屏仍可能
        // 拿到上一帧，因此在合成等待之外至少等满 150 毫秒。
        let redrawn = std::time::Instant::now();
        let minimum = std::time::Duration::from_millis(150);
        super::settle(cx, minimum).await;
        if let Some(rest) = minimum.checked_sub(redrawn.elapsed()) {
            cx.background_executor().timer(rest).await;
        }
        let started = std::time::Instant::now();
        let result = cx.background_executor().spawn(async move { super::grab(include_cursor, snap) }).await;
        let deferred = cx.update(|cx| {
            session.update(cx, |s, cx| {
                s.busy = false;
                s.unmasked = false;
                cx.notify();
            });
            // 拍屏期间会话可能已被取消。
            if current(cx).is_none_or(|active| active != session) {
                return None;
            }
            let deferred = match result {
                Ok(mut grabbed) => {
                    let pending = grabbed.pending;
                    let layout_key = super::recent::layout_key(&grabbed.displays);
                    // 原来的选框、标注已经画进新画面，再叠一份会重影：从空选区开始重新框选。
                    let (selection, shapes) = (None, Vec::new());
                    log::info!(
                        "event=gpui.capture_refreshed width={} height={} kept_selection={} capture_ms={}",
                        grabbed.image.width(),
                        grabbed.image.height(),
                        selection.is_some(),
                        started.elapsed().as_millis()
                    );
                    let frame = Frame { origin: grabbed.origin, displays: grabbed.displays, layout_key };
                    session.update(cx, |s, _| {
                        s.natives = grabbed.natives;
                        s.sources = grabbed.sources;
                        s.include_cursor = grabbed.include_cursor;
                        s.probe = grabbed.probe.take().map(Arc::new);
                        s.probe_seq += 1;
                        s.regions = None;
                    });
                    apply(cx, &session, frame, Arc::new(grabbed.image), grabbed.targets, grabbed.windows, selection, shapes);
                    pending
                }
                Err(error) => {
                    crate::logging::event("gpui.capture_refresh_failed").message(&error).warn();
                    false
                }
            };
            // 布局不变时浮层就地换图，需重新显示；重建的浮层本就可见。
            let windows = session.read(cx).windows.clone();
            for handle in &windows {
                let _ = handle.update(cx, |_, window, _| crate::native::set_visible(window, true));
            }
            if let Some(handle) = windows.first() {
                let _ = handle.update(cx, |_, window, _| window.activate_window());
            }
            deferred.then_some(session)
        });
        if let Some(session) = deferred {
            super::complete_windows(cx, session).await;
        }
    })
    .detach();
}

/// 替换会话画面、选区与标注；显示器布局不变时就地换图，否则重建浮层。
#[allow(clippy::too_many_arguments)]
fn apply(
    cx: &mut App,
    session: &Entity<Session>,
    frame: Frame,
    image: Arc<RgbaImage>,
    targets: Vec<crate::selection::Snap>,
    window_targets: Vec<crate::recording::WindowTarget>,
    selection: Option<Rect>,
    shapes: Vec<Annotation>,
) {
    let same_layout = {
        let s = session.read(cx);
        s.layout_key == frame.layout_key
            && s.origin == frame.origin
            && s.displays.len() == frame.displays.len()
    };
    session.update(cx, |s, cx| {
        s.image = image;
        s.origin = frame.origin;
        s.displays = frame.displays;
        s.layout_key = frame.layout_key;
        s.targets = targets;
        s.window_targets = window_targets;
        s.record_window = false;
        s.selection = selection;
        s.hover = None;
        s.drag = None;
        s.text_input = None;
        s.drop_size_editor();
        s.editor = annotate_editor(shapes);
        s.layers.clear();
        s.sync();
        cx.notify();
    });
    if same_layout {
        let (handles, frames) = {
            let s = session.read(cx);
            let frames: Vec<_> = (0..s.displays.len())
                .map(|i| display_frame(&s.image, s.region(i)))
                .collect();
            (s.windows.clone(), frames)
        };
        for (handle, frame) in handles.into_iter().zip(frames) {
            if let Some(overlay) = handle.downcast::<Overlay>() {
                let _ = overlay.update(cx, |overlay, _, cx| {
                    overlay.frame = frame;
                    cx.notify();
                });
            }
        }
        super::flush(session, None, cx);
    } else {
        // 旧窗口的纹理随窗口释放；新布局按回放画面的显示器重建浮层。
        super::close_overlays(cx, session);
        session.update(cx, |s, _| {
            let _ = s.layers.take_retired();
        });
        open_overlays(cx, session);
    }
}

fn annotate_editor(shapes: Vec<Annotation>) -> crate::annotate::Editor {
    // 编辑范围由 `sync` 按选区重设。
    crate::annotate::Editor::new(
        ImageBounds {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        },
        shapes,
    )
}

#[cfg(test)]
mod tests {
    // 不用 `super::*`：gpui 的 glob 导入带有同名 `test` 宏。
    use super::{destination, Direction};

    #[test]
    fn previous_and_next_walk_entries_then_return_to_live() {
        assert_eq!(destination(0, None, Direction::Previous), None);
        assert_eq!(destination(3, None, Direction::Previous), Some(2));
        assert_eq!(destination(3, Some(2), Direction::Previous), Some(1));
        assert_eq!(destination(3, Some(0), Direction::Previous), Some(0));
        assert_eq!(destination(3, Some(1), Direction::Next), Some(2));
        assert_eq!(destination(3, Some(2), Direction::Next), None);
        assert_eq!(destination(3, None, Direction::Next), None);
    }
}
