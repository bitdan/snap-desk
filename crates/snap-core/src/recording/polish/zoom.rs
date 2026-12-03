//! 自动缩放：只用明确的点击与拖动生成缩放区间，不靠停留时间猜测。
//!
//! 间隔不超过 [`GROUP_GAP_MS`]、且合起来仍能放进同一个放大视野的点击合并为一组；组前留 0.5 秒推近、
//! 组后留 1 秒停留。时间相近但相距太远的两组不合并成一个大范围（那样只能浅浅放大、镜头来回平移），
//! 而是首尾相接：镜头保持放大，直接平移到下一处。焦点为组内
//! 点击与拖动轨迹外接框的中心，倍率让外接框约占视野 60%。相邻区间相隔不足 1.5 秒时合并，避免镜头来回抽动。
use crate::recording::cursor_track::{Track, BUTTON_LEFT, BUTTON_RIGHT};
use serde::{Deserialize, Serialize};

pub const GROUP_GAP_MS: f64 = 2500.0;
const LEAD_MS: f64 = 500.0;
const HOLD_MS: f64 = 1000.0;
const MIN_DURATION_MS: f64 = 1500.0;
/// 两段之间不足这么久就合并：否则镜头刚拉远又推近。分组间隔已超过 2.5 秒，
/// 扣掉推近提前量与停留时间后区间间隔至少 1 秒，因此这里取 1.5 秒。
const MERGE_GAP_MS: f64 = 1500.0;
/// 外接框占视野的比例；越小推得越近。
const FILL: f64 = 0.6;
const MIN_SCALE: f64 = 1.5;
/// 一组点击的外接框最多占最小倍率视野的这个比例，超出就另起一组。
const SPREAD: f64 = 0.6;
/// 录制结束前这段时间内的按下不生成缩放：来不及推近，而且多半是点“停止”。
const TAIL_MS: f64 = 1000.0;

/// 一段缩放：媒体时间（毫秒）、焦点（录制画面像素）与倍率。手动编辑后随美化参数保存。
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Region {
    pub start_ms: f64,
    pub end_ms: f64,
    pub focus: (f64, f64),
    pub scale: f64,
}

/// 一次按下到松开：时间与经过的范围。
#[derive(Clone, Copy, Debug)]
struct Interaction {
    press: f64,
    release: f64,
    bounds: Bounds,
}

#[derive(Clone, Copy, Debug)]
struct Bounds {
    min: (f64, f64),
    max: (f64, f64),
}

impl Bounds {
    fn point(x: f64, y: f64) -> Self {
        Self { min: (x, y), max: (x, y) }
    }
    fn add(&mut self, x: f64, y: f64) {
        self.min = (self.min.0.min(x), self.min.1.min(y));
        self.max = (self.max.0.max(x), self.max.1.max(y));
    }
    /// 外接框能否放进最小倍率的视野（留一些边距）。
    fn fits(&self, size: (f64, f64)) -> bool {
        self.max.0 - self.min.0 <= size.0 / MIN_SCALE * SPREAD && self.max.1 - self.min.1 <= size.1 / MIN_SCALE * SPREAD
    }

    fn union(self, other: Bounds) -> Self {
        let mut out = self;
        out.add(other.min.0, other.min.1);
        out.add(other.max.0, other.max.1);
        out
    }
}

/// 画面内的按下到松开。在画面外按下（点控制条、其他屏幕）或临近结尾的按下不算；
/// 拖动途经画面外的位置夹回画面边缘。
fn interactions(track: &Track) -> Vec<Interaction> {
    let mut out = Vec::new();
    let mut current: Option<Interaction> = None;
    let end = track.records.last().map_or(0.0, |r| f64::from(r.t_ms));
    let (max_x, max_y) = (f64::from(track.width) - 1.0, f64::from(track.height) - 1.0);
    // 按下发生在画面外时，忽略直到松开。
    let mut ignored = false;
    for record in &track.records {
        let (t, x, y) = (f64::from(record.t_ms), f64::from(record.x).clamp(0.0, max_x), f64::from(record.y).clamp(0.0, max_y));
        let pressed = record.buttons & (BUTTON_LEFT | BUTTON_RIGHT) != 0;
        if ignored {
            ignored = pressed;
            continue;
        }
        match (&mut current, pressed) {
            (None, true) if !track.contains(record.x, record.y) || t > end - TAIL_MS => ignored = true,
            (None, true) => current = Some(Interaction { press: t, release: t, bounds: Bounds::point(x, y) }),
            (Some(active), true) => {
                active.bounds.add(x, y);
                active.release = t;
            }
            (Some(active), false) => {
                active.release = t;
                out.push(*active);
                current = None;
            }
            (None, false) => {}
        }
    }
    out.extend(current);
    out
}

/// 最短的手动缩放片段（毫秒）；编辑后短于它的片段删除。
pub const MIN_EDITED_MS: f64 = 300.0;

/// 整理手动编辑的片段：丢弃非法值，夹到画面与时长内，按开始排序，重叠部分让给前一段。
pub fn normalize(regions: &mut Vec<Region>, size: (f64, f64), duration_ms: f64) {
    regions.retain(|r| [r.start_ms, r.end_ms, r.focus.0, r.focus.1, r.scale].iter().all(|v| v.is_finite()));
    for r in regions.iter_mut() {
        r.start_ms = r.start_ms.clamp(0.0, duration_ms);
        r.end_ms = r.end_ms.clamp(0.0, duration_ms);
        r.focus = (r.focus.0.clamp(0.0, size.0), r.focus.1.clamp(0.0, size.1));
        r.scale = r.scale.clamp(1.0, 4.0);
    }
    regions.sort_by(|a, b| a.start_ms.total_cmp(&b.start_ms));
    let mut previous_end = f64::MIN;
    for r in regions.iter_mut() {
        r.start_ms = r.start_ms.max(previous_end);
        previous_end = previous_end.max(r.end_ms);
    }
    regions.retain(|r| r.end_ms - r.start_ms >= MIN_EDITED_MS);
}

/// 由光标轨道生成缩放区间（按时间排序、互不重叠）。`max_scale` 为倍率上限（≥ 1）。
pub fn suggest(track: &Track, max_scale: f64) -> Vec<Region> {
    let (width, height) = (f64::from(track.width), f64::from(track.height));
    let max_scale = max_scale.max(1.0);
    let region_for = |start: f64, end: f64, bounds: Bounds| {
        let size = ((bounds.max.0 - bounds.min.0).max(1.0), (bounds.max.1 - bounds.min.1).max(1.0));
        let scale = (FILL * width / size.0).min(FILL * height / size.1).clamp(MIN_SCALE.min(max_scale), max_scale);
        let focus = ((bounds.min.0 + bounds.max.0) / 2.0, (bounds.min.1 + bounds.max.1) / 2.0);
        let start = (start - LEAD_MS).max(0.0);
        let end = (end + HOLD_MS).max(start + MIN_DURATION_MS);
        (Region { start_ms: start, end_ms: end, focus, scale }, bounds)
    };
    let size = (width, height);
    // 先按点击间隔与距离分组。
    let mut groups: Vec<(f64, f64, Bounds)> = Vec::new();
    for item in interactions(track) {
        match groups.last_mut() {
            Some((_, end, bounds)) if item.press - *end <= GROUP_GAP_MS && bounds.union(item.bounds).fits(size) => {
                *end = end.max(item.release);
                *bounds = bounds.union(item.bounds);
            }
            _ => groups.push((item.press, item.release, item.bounds)),
        }
    }
    // 再处理相邻区间：离得近且合起来放得下就合并；放不下就首尾相接，镜头不拉远直接平移过去。
    // 元素：（区间，外接框，组内首次按下，组内最后松开）。
    let mut regions: Vec<(Region, Bounds, f64, f64)> = Vec::new();
    for (start, end, bounds) in groups {
        let (mut region, bounds) = region_for(start, end, bounds);
        if let Some((previous, previous_bounds, previous_start, previous_end)) = regions.last_mut() {
            if region.start_ms - previous.end_ms < MERGE_GAP_MS {
                let merged = previous_bounds.union(bounds);
                if merged.fits(size) {
                    (*previous, *previous_bounds) = region_for(*previous_start, end, merged);
                    *previous_end = end;
                    continue;
                }
                // 交接点：两段原本重叠时取上一组松开与下一组按下的中点，否则取下一段的起点。
                let handoff = if region.start_ms < previous.end_ms { (*previous_end + start) / 2.0 } else { region.start_ms };
                previous.end_ms = handoff;
                region.start_ms = handoff;
            }
        }
        regions.push((region, bounds, start, end));
    }
    regions.into_iter().map(|(region, _, _, _)| region).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::cursor_track::Record;

    /// 测试轨道；录制通常在最后一次点击后还会持续一会儿，需要时在末尾补一条空闲记录。
    fn track(events: &[(u32, i16, i16, u8)]) -> Track {
        Track {
            width: 1000,
            height: 500,
            shapes: Vec::new(),
            breaks: Vec::new(),
            records: events.iter().map(|&(t_ms, x, y, buttons)| Record { t_ms, x, y, buttons, shape: 0 }).collect(),
        }
    }

    #[test]
    fn clicks_close_together_form_one_region_with_lead_and_hold() {
        let t = track(&[(1000, 100, 100, 1), (1050, 100, 100, 0), (3000, 200, 150, 1), (3050, 200, 150, 0), (20_000, 0, 0, 0)]);
        let regions = suggest(&t, 2.5);
        assert_eq!(regions.len(), 1);
        let r = regions[0];
        assert_eq!((r.start_ms, r.end_ms), (500.0, 4050.0));
        assert_eq!(r.focus, (150.0, 125.0));
        assert_eq!(r.scale, 2.5, "小范围点击推到上限");
    }

    #[test]
    fn distant_clicks_split_and_wide_drags_zoom_less() {
        let t = track(&[
            (1000, 100, 100, 1),
            (1100, 100, 100, 0),
            // 6 秒后的大范围拖动：从 100 拖到 700。
            (8000, 100, 200, 1),
            (8200, 700, 260, 1),
            (8300, 700, 260, 0),
            (20_000, 0, 0, 0),
        ]);
        let regions = suggest(&t, 2.5);
        assert_eq!(regions.len(), 2);
        assert_eq!((regions[0].start_ms, regions[0].end_ms), (500.0, 2100.0));
        let drag = regions[1];
        assert_eq!(drag.focus, (400.0, 230.0));
        assert_eq!(drag.scale, 1.5, "拖动范围宽，倍率取下限");
    }

    #[test]
    fn nearby_regions_merge_and_respect_minimum_duration() {
        // 两组间隔 2.6 秒（超过分组间隔），区间之间只隔 1.1 秒：合并为一段。
        let t = track(&[(1000, 100, 100, 1), (1010, 100, 100, 0), (3610, 120, 100, 1), (3620, 120, 100, 0), (20_000, 0, 0, 0)]);
        let regions = suggest(&t, 2.0);
        assert_eq!(regions.len(), 1);
        assert_eq!((regions[0].start_ms, regions[0].end_ms), (500.0, 4620.0));
        let single = suggest(&track(&[(100, 10, 10, 1), (110, 10, 10, 0), (20_000, 0, 0, 0)]), 2.0);
        assert_eq!(single[0].start_ms, 0.0);
        assert!(single[0].end_ms - single[0].start_ms >= MIN_DURATION_MS);
        assert!(suggest(&track(&[(0, 1, 1, 0), (500, 2, 2, 0)]), 2.0).is_empty(), "没有点击就不缩放");
    }

    #[test]
    fn normalize_sorts_trims_overlaps_and_drops_invalid_or_tiny_regions() {
        let region = |start_ms, end_ms| Region { start_ms, end_ms, focus: (50.0, 50.0), scale: 2.0 };
        let mut regions = vec![
            region(3000.0, 5000.0),
            region(1000.0, 3500.0),
            Region { scale: f64::NAN, ..region(6000.0, 7000.0) },
            region(4900.0, 5100.0),
            Region { focus: (-5.0, 900.0), scale: 9.0, ..region(8000.0, 99_000.0) },
        ];
        normalize(&mut regions, (100.0, 100.0), 10_000.0);
        let spans: Vec<_> = regions.iter().map(|r| (r.start_ms, r.end_ms)).collect();
        assert_eq!(spans, [(1000.0, 3500.0), (3500.0, 5000.0), (8000.0, 10_000.0)]);
        assert_eq!((regions[2].focus, regions[2].scale), ((0.0, 100.0), 4.0));
    }

    #[test]
    fn far_apart_clicks_become_adjacent_regions_instead_of_one_wide_zoom() {
        // 画面 1000×500：左侧与右侧来回点击，间隔都不到 2.5 秒。
        let t = track(&[
            (1000, 100, 100, 1),
            (1050, 100, 100, 0),
            (2000, 900, 400, 1),
            (2050, 900, 400, 0),
            (3000, 120, 110, 1),
            (3050, 120, 110, 0),
            (20_000, 0, 0, 0),
        ]);
        let regions = suggest(&t, 2.0);
        assert_eq!(regions.len(), 3, "{regions:?}");
        assert_eq!(regions[0].focus, (100.0, 100.0));
        assert_eq!(regions[1].focus, (900.0, 400.0));
        // 首尾相接：交接点在上一次松开与下一次按下之间，镜头一直保持放大。
        assert_eq!(regions[0].end_ms, regions[1].start_ms);
        assert_eq!(regions[1].end_ms, regions[2].start_ms);
        assert!(regions[0].end_ms > 1050.0 && regions[0].end_ms < 2000.0);
        assert!(regions.iter().all(|r| r.scale == 2.0), "每处都按局部范围放大");
    }

    #[test]
    fn ignores_presses_outside_the_frame_and_the_closing_stop_click() {
        let t = track(&[
            (1000, 100, 100, 1),
            (1050, 100, 100, 0),
            // 画面外（控制条在画面下方）按下：不缩放，也不把画面内的点击合并到画面外。
            (2000, 300, 520, 1),
            (2050, 300, 520, 0),
            (9000, 400, 300, 0),
            // 最后一秒内按下“停止”：即使在画面内也不缩放。
            (9500, 400, 300, 1),
            (9600, 400, 300, 1),
        ]);
        let regions = suggest(&t, 2.0);
        assert_eq!(regions.len(), 1);
        assert_eq!((regions[0].start_ms, regions[0].end_ms, regions[0].focus), (500.0, 2050.0, (100.0, 100.0)));
    }
}
