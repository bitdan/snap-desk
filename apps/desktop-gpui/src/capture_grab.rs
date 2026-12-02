//! 拍屏与窗口候选：后台线程拍下整个虚拟桌面并整理吸附候选、录屏窗口来源与原生窗口，
//! Windows 上浮层显示后再补全窗口候选。
use super::*;

/// 在后台线程得到的结果；只含 Send 数据。
pub(super) struct Grabbed {
    pub(super) image: RgbaImage,
    pub(super) origin: (i32, i32),
    pub(super) displays: Vec<Display>,
    pub(super) targets: Vec<Snap>,
    pub(super) windows: Vec<crate::recording::WindowTarget>,
    pub(super) natives: Vec<(Rect, snap_core::capture::NativeWindow)>,
    pub(super) include_cursor: bool,
    pub(super) sources: Vec<(Rect, snap_core::export::Source)>,
    pub(super) probe: Option<snap_core::capture::HoverProbe>,
    /// Windows：只拍了屏，窗口候选在浮层显示后由 [`complete_windows`] 后台枚举、合并
    /// （之后再补 UI Automation 控件）。
    pub(super) pending: bool,
}

/// 由窗口候选派生的会话数据：吸附候选、录屏窗口来源、原生窗口、文件名变量来源。
pub(super) struct WindowParts {
    pub(super) targets: Vec<Snap>,
    pub(super) windows: Vec<crate::recording::WindowTarget>,
    pub(super) natives: Vec<(Rect, snap_core::capture::NativeWindow)>,
    pub(super) sources: Vec<(Rect, snap_core::export::Source)>,
}

pub(super) fn window_parts(targets: &[snap_core::capture::Target], natives: &[snap_core::capture::NativeWindow]) -> WindowParts {
    let windows = || targets.iter().filter(|t| t.kind == "window" && !t.recording_only);
    WindowParts {
        targets: snap_targets(targets),
        // 可吸附的顶层窗口及其原生身份（录屏“整个窗口”来源）；读取失败的窗口跳过。
        windows: windows()
            .filter_map(|t| {
                let native = natives.get(t.window_index)?;
                Some(crate::recording::WindowTarget { rect: t.rect, id: native.id().ok()?, pid: native.pid().ok()? })
            })
            .collect(),
        natives: windows().filter_map(|t| Some((t.rect, natives.get(t.window_index)?.clone()))).collect(),
        // 文件名变量用的来源窗口（前后层次顺序，最上层在前）。
        sources: windows()
            .map(|t| (t.rect, snap_core::export::Source { app: t.app_name.clone(), title: t.title.clone() }))
            .collect(),
    }
}

#[cfg(windows)]
pub(super) type Deferred = snap_core::capture::windows::AccessibilityRequest;
#[cfg(not(windows))]
pub(super) type Deferred = std::convert::Infallible;

pub(super) fn snap_targets(targets: &[snap_core::capture::Target]) -> Vec<Snap> {
    targets
        .iter()
        .filter(|target| !target.recording_only)
        .map(|target| {
            let window = target.kind == "window";
            Snap {
                rect: target.rect,
                kind: if window { SnapKind::Window } else { SnapKind::Element },
                window: target.window_index,
                name: window.then(|| window_name(&target.title, &target.app_name)).flatten(),
            }
        })
        .collect()
}

/// 层级中“整个窗口”的位置。
pub(super) fn window_level(levels: &[Snap]) -> Option<usize> {
    levels.iter().position(|l| l.kind == SnapKind::Window)
}

/// 层级标签上的窗口名：优先标题，过长时截断；没有标题时用应用名。
pub(super) fn window_name(title: &str, app: &str) -> Option<Arc<str>> {
    let source = if title.trim().is_empty() { app.trim() } else { title.trim() };
    if source.is_empty() {
        return None;
    }
    let mut name: String = source.chars().take(40).collect();
    if source.chars().nth(40).is_some() {
        name.push('…');
    }
    Some(name.into())
}

pub(super) fn grab(include_cursor: bool, snap: bool) -> Result<Grabbed, String> {
    // Windows 先只拍屏，窗口在浮层显示后再枚举（与创建浮层并行，不推迟首帧）。
    #[cfg(windows)]
    let desktop = snap_core::capture::capture_screen(false, include_cursor)?;
    #[cfg(not(windows))]
    let desktop = snap_core::capture::capture(false, include_cursor, snap)?;
    let probe = snap_core::capture::hover_probe(&desktop);
    let parts = window_parts(&desktop.targets, &desktop.windows);
    Ok(Grabbed {
        natives: parts.natives,
        sources: parts.sources,
        include_cursor: desktop.include_cursor,
        windows: parts.windows,
        targets: parts.targets,
        image: desktop.image,
        origin: (desktop.x, desktop.y),
        displays: desktop.displays,
        probe,
        pending: cfg!(windows) && snap,
    })
}

/// 浮层显示后在后台枚举窗口，合并为吸附候选并按当前光标刷新高亮，再补充控件候选。
/// 会话已结束、已换成别的会话，或正在回放历史截图时丢弃结果。
#[cfg(windows)]
pub(super) async fn complete_windows(cx: &mut AsyncApp, session: Entity<Session>) {
    let (origin, size) = cx.update(|cx| {
        let s = session.read(cx);
        (s.origin, s.image.dimensions())
    });
    let started = Instant::now();
    let result = cx
        .background_executor()
        .spawn(async move { snap_core::capture::window_snapshot(origin, size) })
        .await;
    let snapshot = match result {
        Ok(snapshot) => snapshot,
        Err(error) => {
            crate::logging::event("gpui.capture_windows_failed").message(&error).warn();
            return;
        }
    };
    let request = cx.update(|cx| {
        if current(cx).is_none_or(|active| active != session) || history::position(cx).is_some() {
            return None;
        }
        session.update(cx, |s, cx| {
            if s.closed {
                return None;
            }
            let parts = window_parts(&snapshot.targets, &snapshot.windows);
            s.natives = parts.natives;
            s.sources = parts.sources;
            s.window_targets = parts.windows;
            s.probe = snapshot.hover_probe().map(Arc::new);
            s.probe_seq += 1;
            // 窗口候选排在最前，与一次性采集的顺序一致。
            let earlier = std::mem::replace(&mut s.targets, parts.targets);
            s.merge_targets(earlier);
            if let Some((x, y)) = snapshot.cursor {
                if s.selection.is_none() && s.drag.is_none() {
                    s.hover_at((i64::from(x - s.origin.0), i64::from(y - s.origin.1)), false);
                }
            }
            log::info!(
                "event=gpui.capture_windows_completed windows={} targets={} elapsed_ms={}",
                snapshot.windows.len(),
                s.targets.len(),
                started.elapsed().as_millis()
            );
            cx.notify();
            Some(snapshot.accessibility)
        })
    });
    if let Some(request) = request {
        complete_targets(cx, session, request).await;
    }
}

#[cfg(not(windows))]
pub(super) async fn complete_windows(_: &mut AsyncApp, _: Entity<Session>) {}
