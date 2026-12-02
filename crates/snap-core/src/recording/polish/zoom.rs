//! 自动缩放：只用明确的点击与拖动生成缩放区间，不靠停留时间猜测。
//!
//! 间隔不超过 [`GROUP_GAP_MS`] 的点击合并为一组；组前留 0.5 秒推近、组后留 1 秒停留。焦点为组内
//! 点击与拖动轨迹外接框的中心，倍率让外接框约占视野 60%。相邻区间相隔不足 1.5 秒时合并，避免镜头来回抽动。
use crate::recording::cursor_track::{Track, BUTTON_LEFT, BUTTON_RIGHT};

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

/// 一段缩放：媒体时间（毫秒）、焦点（录制画面像素）与倍率。
#[derive(Clone, Copy, Debug, PartialEq)]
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
    fn union(self, other: Bounds) -> Self {
        let mut out = self;
        out.add(other.min.0, other.min.1);
        out.add(other.max.0, other.max.1);
        out
    }
}

fn interactions(track: &Track) -> Vec<Interaction> {
    let mut out = Vec::new();
    let mut current: Option<Interaction> = None;
    for record in &track.records {
        let (t, x, y) = (f64::from(record.t_ms), f64::from(record.x), f64::from(record.y));
        let pressed = record.buttons & (BUTTON_LEFT | BUTTON_RIGHT) != 0;
        match (&mut current, pressed) {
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
    // 先按点击间隔分组，再把彼此太近的区间合并。
    let mut groups: Vec<(f64, f64, Bounds)> = Vec::new();
    for item in interactions(track) {
        match groups.last_mut() {
            Some((_, end, bounds)) if item.press - *end <= GROUP_GAP_MS => {
                *end = end.max(item.release);
                *bounds = bounds.union(item.bounds);
            }
            _ => groups.push((item.press, item.release, item.bounds)),
        }
    }
    let mut regions: Vec<(Region, Bounds, f64)> = Vec::new();
    for (start, end, bounds) in groups {
        let (region, bounds) = region_for(start, end, bounds);
        if let Some((previous, previous_bounds, previous_start)) = regions.last_mut() {
            if region.start_ms - previous.end_ms < MERGE_GAP_MS {
                let merged = previous_bounds.union(bounds);
                (*previous, *previous_bounds) = region_for(*previous_start, end, merged);
                continue;
            }
        }
        regions.push((region, bounds, start));
    }
    regions.into_iter().map(|(region, _, _)| region).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::cursor_track::Record;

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
        let t = track(&[(1000, 100, 100, 1), (1050, 100, 100, 0), (3000, 200, 150, 1), (3050, 200, 150, 0)]);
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
        let t = track(&[(1000, 100, 100, 1), (1010, 100, 100, 0), (3610, 120, 100, 1), (3620, 120, 100, 0)]);
        let regions = suggest(&t, 2.0);
        assert_eq!(regions.len(), 1);
        assert_eq!((regions[0].start_ms, regions[0].end_ms), (500.0, 4620.0));
        let single = suggest(&track(&[(100, 10, 10, 1), (110, 10, 10, 0)]), 2.0);
        assert_eq!(single[0].start_ms, 0.0);
        assert!(single[0].end_ms - single[0].start_ms >= MIN_DURATION_MS);
        assert!(suggest(&track(&[(0, 1, 1, 0), (500, 2, 2, 0)]), 2.0).is_empty(), "没有点击就不缩放");
    }
}
