//! 悬停探测：鼠标停稳后补全鼠标处的控件层级，没有控件信息时按画面识别区域；以及浮层显示后补充控件候选。
use super::*;

/// 挡在 `window` 上面的窗口（前后层次靠前）与它重叠的部分；这部分画面不属于这个窗口。
pub(super) fn covered_by(s: &Session, window: &Snap) -> Vec<Rect> {
    s.targets
        .iter()
        .filter(|t| t.kind == SnapKind::Window && t.window < window.window)
        .filter_map(|t| selection::intersect(t.rect, window.rect))
        .collect()
}

/// 鼠标停稳后再探测，移动中不发起跨进程调用。
pub(super) const PROBE_DELAY: Duration = Duration::from_millis(60);

/// 悬停探测：鼠标停稳后在后台补全鼠标处的层级，鼠标仍停在原处时立即刷新高亮。
/// 先用系统辅助功能查出由外到内的控件链（Windows、macOS、Linux X11）；鼠标处仍没有控件时按画面识别界面区域，
/// 照顾 Java / Compose、Qt、游戏等不提供控件信息的应用。回放历史截图时不探测。
pub(super) fn schedule_probe(session: &Entity<Session>, p: selection::Point, cx: &mut App) {
    if history::position(cx).is_some() || p.0 < 0 || p.1 < 0 {
        return;
    }
    let job = session.update(cx, |s, _| {
        let window = s.levels.iter().find(|l| l.kind == SnapKind::Window)?.clone();
        s.probe_seq += 1;
        Some((s.probe.clone(), window, s.probe_seq))
    });
    let Some((request, window, seq)) = job else {
        return;
    };
    let session = session.clone();
    let point = (p.0 as u32, p.1 as u32);
    cx.spawn(async move |cx| {
        cx.background_executor().timer(PROBE_DELAY).await;
        if cx.update(|cx| session.read(cx).probe_seq != seq) {
            return;
        }
        // 鼠标处还没有控件、这个窗口也没算过区域时，按画面识别与控件探测同时开始，
        // 不必等探测落空再算（首次划分约百毫秒）。探测查到控件时结果仍留作这个窗口的缓存。
        let rect = window.rect;
        let early = cx.update(|cx| {
            let s = session.read(cx);
            let bare = !selection::snap_levels(&s.targets, p).iter().any(|l| l.kind == SnapKind::Element);
            let cached = s.regions.as_ref().is_some_and(|(index, _)| *index == window.window);
            (bare && !cached).then(|| (s.image.clone(), covered_by(s, &window)))
        });
        let building = early.map(|(image, covered)| {
            cx.background_executor().spawn(async move {
                let started = Instant::now();
                let regions = Arc::new(snap_core::capture::regions::Regions::build(&image, rect, &covered));
                log::info!(
                    "event=gpui.capture_regions_built covered={} elapsed_ms={}",
                    covered.len(),
                    started.elapsed().as_millis()
                );
                regions
            })
        });
        let probe_started = Instant::now();
        let found = match request {
            Some(request) => {
                let index = window.window;
                cx.background_executor().spawn(async move { request.probe(index, point) }).await
            }
            None => Vec::new(),
        };
        log::info!(
            "event=gpui.capture_probe found={} elapsed_ms={}",
            found.len(),
            probe_started.elapsed().as_millis()
        );
        let built = match building {
            Some(task) => Some(task.await),
            None => None,
        };
        let visual = cx.update(|cx| {
            session.update(cx, |s, cx| {
                if let Some(regions) = &built {
                    s.regions = Some((window.window, regions.clone()));
                }
                let added = s.merge_targets(snap_targets(&found));
                let fresh = s.probe_seq == seq && s.selection.is_none() && s.drag.is_none();
                if added && fresh && s.hover_at(p, false) {
                    cx.notify();
                }
                // 鼠标处没有真正的控件时按画面识别；已有的区域可能只是别处算出的外层，
                // 每个位置都要算出自己的内层链（同一窗口复用划分，单次查询只需微秒）。
                let bare = !selection::snap_levels(&s.targets, p).iter().any(|l| l.kind == SnapKind::Element);
                (fresh && bare).then(|| {
                    let cached = s.regions.as_ref().filter(|(index, _)| *index == window.window).map(|(_, r)| r.clone());
                    (s.image.clone(), cached, covered_by(s, &window))
                })
            })
        });
        let Some((image, cached, covered)) = visual else {
            return;
        };
        let (regions, levels) = cx
            .background_executor()
            .spawn(async move {
                let started = Instant::now();
                let regions = cached
                    .unwrap_or_else(|| Arc::new(snap_core::capture::regions::Regions::build(&image, rect, &covered)));
                let levels = regions.levels(point);
                log::info!(
                    "event=gpui.capture_regions levels={} covered={} elapsed_ms={}",
                    levels.len(),
                    covered.len(),
                    started.elapsed().as_millis()
                );
                (regions, levels)
            })
            .await;
        cx.update(|cx| {
            session.update(cx, |s, cx| {
                s.regions = Some((window.window, regions));
                let snaps = levels
                    .into_iter()
                    .map(|rect| Snap { rect, kind: SnapKind::Region, window: window.window, name: None });
                let added = s.merge_targets(snaps.collect());
                let fresh = s.probe_seq == seq && s.selection.is_none() && s.drag.is_none();
                if added && fresh && s.hover_at(p, false) {
                    cx.notify();
                }
            });
        });
    })
    .detach();
}

/// 浮层显示后在后台补充控件候选，追加到吸附列表（窗口候选之后，与一次性采集的顺序一致）。
#[cfg(windows)]
pub(super) async fn complete_targets(cx: &mut AsyncApp, session: Entity<Session>, request: Deferred) {
    let started = Instant::now();
    let found = cx.background_executor().spawn(async move { request.collect() }).await;
    cx.update(|cx| {
        session.update(cx, |s, cx| {
            let before = s.targets.len();
            s.merge_targets(snap_targets(&found));
            log::info!(
                "event=gpui.capture_targets_completed added={} elements_ms={}",
                s.targets.len() - before,
                started.elapsed().as_millis()
            );
            cx.notify();
        });
    });
}
