//! 自动缩放：只用明确的点击与拖动生成缩放区间，不靠停留时间猜测。
//!
//! 开启“跟随光标”时（见 [`following`]），点击只决定何时推近：间隔不长就一直保持推近，倍率固定为设定值，
//! 不因为点击分散而降低；片段内对准哪里由分镜头决定（见 `shots`）。
//!
//! 关闭跟随时镜头在片段内不动，只能用一个焦点装下所有点击（见 [`fixed`]）。规则参考 Recordly 的思路（只借鉴参数量级，不含其代码）：按时间把点击分组——下一次按下距上一次松开不超过
//! [`GROUP_GAP_MS`] 就算同一组，不按位置拆分；组前留 0.5 秒推近、组后留 1 秒停留，片段至少 2 秒，
//! 相邻片段相隔不足 1.5 秒时合并。一组只有一个焦点（点击外接框中心）。
//!
//! 倍率按“全屏等效”理解：Recordly 默认录整个屏幕，而 Snap Desk 常录一个窗口或小区域，同样 1.8× 在小区域上
//! 看到的界面范围小得多。因此推近幅度按画面短边取对数衰减：短边不超过 480 像素不缩放，到 1080 像素（全屏）
//! 时设定倍率原样生效，中间按 log(短边 / 480) 过渡，见 [`effective_scale`]。外接框太宽时再降低倍率让它放得下，
//! 但不低于 [`MIN_SCALE`]；算出的倍率低于它就不缩放。
use crate::recording::cursor_track::{Track, BUTTON_LEFT, BUTTON_RIGHT};
use serde::{Deserialize, Serialize};

pub const GROUP_GAP_MS: f64 = 2500.0;
const LEAD_MS: f64 = 500.0;
const HOLD_MS: f64 = 1000.0;
/// 自动片段最短时长：太短的片段刚推近就拉远，镜头一直在动。
const MIN_DURATION_MS: f64 = 2000.0;
/// 两段之间不足这么久就合并：否则镜头刚拉远又推近。
const MERGE_GAP_MS: f64 = 1500.0;
/// 外接框最多占视野的比例；超过就降低倍率。
const FILL: f64 = 0.85;
/// 自动缩放的最低倍率：再低几乎看不出推近，只剩镜头晃动。
pub const MIN_SCALE: f64 = 1.15;
/// 全屏等效的参考短边（像素）：短边达到它时设定倍率原样生效。
const FULL_SHORT_SIDE: f64 = 1080.0;
/// 短边不超过它时不缩放：区域本身已经很小，再推近只剩镜头晃动。
const NO_ZOOM_SHORT_SIDE: f64 = 480.0;
/// 录制结束前这段时间内的按下不生成缩放：来不及推近，而且多半是点“停止”。
const TAIL_MS: f64 = 1000.0;
/// 跟随时：点击前这么久开始推近（推近约一秒到位），松开后停留这么久，两段间隔不足这么久就保持推近。
const FOLLOW_LEAD_MS: f64 = 900.0;
const FOLLOW_HOLD_MS: f64 = 1700.0;
const FOLLOW_MERGE_GAP_MS: f64 = 2000.0;

/// 设定倍率在这个画面尺寸上的实际倍率：录制区域越小推得越少，按短边对数过渡。
pub fn effective_scale(max_scale: f64, size: (f64, f64)) -> f64 {
    let max_scale = if max_scale.is_finite() { max_scale.max(1.0) } else { 1.0 };
    let short = size.0.min(size.1).max(1.0);
    let factor = ((short / NO_ZOOM_SHORT_SIDE).ln() / (FULL_SHORT_SIDE / NO_ZOOM_SHORT_SIDE).ln()).clamp(0.0, 1.0);
    1.0 + (max_scale - 1.0) * factor
}

/// 一段缩放：媒体时间（毫秒）、焦点（录制画面像素）与倍率。手动编辑后随美化参数保存。
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Region {
    pub start_ms: f64,
    pub end_ms: f64,
    pub focus: (f64, f64),
    pub scale: f64,
    /// 自动生成且没有手动改过焦点：跟随光标时按分镜头移动。手动选的焦点与旧版保存的片段为 false，
    /// 镜头对准焦点，光标贴边才跟过去。
    #[serde(default)]
    pub auto: bool,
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
    fn center(self) -> (f64, f64) {
        ((self.min.0 + self.max.0) / 2.0, (self.min.1 + self.max.1) / 2.0)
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

/// 由光标轨道生成缩放区间（按时间排序、互不重叠）。`max_scale` 为全屏等效的倍率上限（≥ 1），
/// `follow` 为是否跟随光标。
pub fn suggest(track: &Track, max_scale: f64, follow: bool) -> Vec<Region> {
    let size = (f64::from(track.width), f64::from(track.height));
    let top = effective_scale(max_scale, size);
    if top < MIN_SCALE {
        Vec::new()
    } else if follow {
        following(track, top)
    } else {
        fixed(track, size, top)
    }
}

/// 跟随光标的片段：倍率固定；焦点取第一次点击的位置，供聚光与时间轴上手动调整时作起点。
fn following(track: &Track, scale: f64) -> Vec<Region> {
    let end = track.records.last().map_or(0.0, |r| f64::from(r.t_ms));
    let mut regions: Vec<Region> = Vec::new();
    for item in interactions(track) {
        let (start_ms, end_ms) = ((item.press - FOLLOW_LEAD_MS).max(0.0), (item.release + FOLLOW_HOLD_MS).min(end));
        match regions.last_mut() {
            Some(previous) if start_ms - previous.end_ms <= FOLLOW_MERGE_GAP_MS => previous.end_ms = previous.end_ms.max(end_ms),
            _ => regions.push(Region { start_ms, end_ms, focus: item.bounds.center(), scale, auto: true }),
        }
    }
    regions
}

/// 镜头不动的片段：一个焦点装下整组点击。
fn fixed(track: &Track, size: (f64, f64), top: f64) -> Vec<Region> {
    let region_for = |start: f64, end: f64, bounds: Bounds| {
        let extent = ((bounds.max.0 - bounds.min.0).max(1.0), (bounds.max.1 - bounds.min.1).max(1.0));
        let scale = (FILL * size.0 / extent.0).min(FILL * size.1 / extent.1).clamp(MIN_SCALE, top);
        let (mut start, mut end) = (start - LEAD_MS, end + HOLD_MS);
        // 太短就以操作为中心向两侧补足。
        if end - start < MIN_DURATION_MS {
            let middle = (start + end) / 2.0;
            (start, end) = (middle - MIN_DURATION_MS / 2.0, middle + MIN_DURATION_MS / 2.0);
        }
        if start < 0.0 {
            (start, end) = (0.0, end - start);
        }
        Region { start_ms: start, end_ms: end, focus: bounds.center(), scale, auto: true }
    };
    // 只按时间分组：位置不同也不拆，避免镜头在两处之间来回平移。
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
    // 相邻片段间隔太短就合并成一段（焦点与倍率按合并后的范围重算）。
    let mut regions: Vec<(Region, f64, f64, Bounds)> = Vec::new();
    for (start, end, bounds) in groups {
        let region = region_for(start, end, bounds);
        if let Some((previous, first, last, previous_bounds)) = regions.last_mut() {
            if region.start_ms - previous.end_ms < MERGE_GAP_MS {
                *previous_bounds = previous_bounds.union(bounds);
                *last = end;
                *previous = region_for(*first, *last, *previous_bounds);
                continue;
            }
        }
        regions.push((region, start, end, bounds));
    }
    regions.into_iter().map(|(region, ..)| region).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::cursor_track::Record;

    /// 1920×1080 的测试轨道（全屏，设定倍率原样生效）；录制通常在最后一次点击后还会持续一会儿，需要时在末尾补一条空闲记录。
    fn track(events: &[(u32, i16, i16, u8)]) -> Track {
        sized_track((1920, 1080), events)
    }

    fn sized_track(size: (u32, u32), events: &[(u32, i16, i16, u8)]) -> Track {
        Track {
            width: size.0,
            height: size.1,
            shapes: Vec::new(),
            input: None,
            breaks: Vec::new(),
            records: events.iter().map(|&(t_ms, x, y, buttons)| Record { t_ms, x, y, buttons, shape: 0 }).collect(),
        }
    }

    #[test]
    fn following_keeps_the_set_scale_and_stays_zoomed_between_clicks() {
        // 左上、右下相隔 4 秒点击：倍率不降低，也不在中间拉远；10 秒后的点击另起一段。
        let t = track(&[
            (2000, 100, 100, 1),
            (2050, 100, 100, 0),
            (6000, 1800, 1000, 1),
            (6050, 1800, 1000, 0),
            (16_000, 900, 500, 1),
            (16_050, 900, 500, 0),
            (17_400, 0, 0, 0),
        ]);
        let regions = suggest(&t, 1.8, true);
        let spans: Vec<_> = regions.iter().map(|r| (r.start_ms, r.end_ms, r.scale, r.auto)).collect();
        assert_eq!(spans, [(1100.0, 7750.0, 1.8, true), (15_100.0, 17_400.0, 1.8, true)], "结尾不超出录像");
        assert_eq!(regions[0].focus, (100.0, 100.0));
        assert!(suggest(&sized_track((300, 200), &[(1000, 100, 100, 1), (1050, 100, 100, 0), (9000, 0, 0, 0)]), 1.8, true).is_empty());
        let saved: Region = serde_json::from_str(r#"{"startMs":0,"endMs":1000,"focus":[1,2],"scale":2}"#).unwrap();
        assert!(!saved.auto, "旧版保存的片段按手动片段处理");
    }

    #[test]
    fn clicks_close_together_form_one_region_with_lead_and_hold() {
        let t = track(&[(1000, 100, 100, 1), (1050, 100, 100, 0), (3000, 200, 150, 1), (3050, 200, 150, 0), (20_000, 0, 0, 0)]);
        let regions = suggest(&t, 2.5, false);
        assert_eq!(regions.len(), 1);
        let r = regions[0];
        assert_eq!((r.start_ms, r.end_ms), (500.0, 4050.0));
        assert_eq!(r.focus, (150.0, 125.0));
        assert_eq!(r.scale, 2.5, "小范围点击推到上限");
    }

    #[test]
    fn far_apart_clicks_in_one_burst_share_one_calm_region() {
        // 左上与右下来回点击，间隔都不到 2.5 秒：原先拆成首尾相接的三段、镜头来回平移；现在只有一段、一个焦点。
        let t = track(&[
            (1000, 100, 100, 1),
            (1050, 100, 100, 0),
            (2000, 1800, 1000, 1),
            (2050, 1800, 1000, 0),
            (3000, 120, 110, 1),
            (3050, 120, 110, 0),
            (20_000, 0, 0, 0),
        ]);
        let regions = suggest(&t, 2.0, false);
        assert_eq!(regions.len(), 1, "{regions:?}");
        assert_eq!((regions[0].start_ms, regions[0].end_ms), (500.0, 4050.0));
        assert_eq!(regions[0].focus, (950.0, 550.0));
        assert_eq!(regions[0].scale, MIN_SCALE, "范围几乎占满画面，只轻微推近");
    }

    #[test]
    fn separate_bursts_split_and_wide_drags_zoom_less() {
        let t = track(&[
            (1000, 100, 100, 1),
            (1100, 100, 100, 0),
            // 7 秒后的大范围拖动：从 100 拖到 1700。
            (8000, 100, 200, 1),
            (8200, 1700, 260, 1),
            (8300, 1700, 260, 0),
            (20_000, 0, 0, 0),
        ]);
        let regions = suggest(&t, 2.5, false);
        assert_eq!(regions.len(), 2);
        // 单击只有 1.6 秒，以操作为中心补足到 2 秒。
        assert_eq!((regions[0].start_ms, regions[0].end_ms), (300.0, 2300.0));
        let drag = regions[1];
        assert_eq!(drag.focus, (900.0, 230.0));
        assert_eq!(drag.scale, MIN_SCALE, "拖动范围宽，倍率取下限");
    }

    #[test]
    fn nearby_regions_merge_and_respect_minimum_duration() {
        // 两组间隔 2.6 秒（超过分组间隔），区间之间不足 1.5 秒：合并为一段。
        let t = track(&[(1000, 100, 100, 1), (1010, 100, 100, 0), (3610, 120, 100, 1), (3620, 120, 100, 0), (20_000, 0, 0, 0)]);
        let regions = suggest(&t, 2.0, false);
        assert_eq!(regions.len(), 1);
        assert_eq!((regions[0].start_ms, regions[0].end_ms), (500.0, 4620.0));
        let single = suggest(&track(&[(100, 10, 10, 1), (110, 10, 10, 0), (20_000, 0, 0, 0)]), 2.0, false);
        assert_eq!((single[0].start_ms, single[0].end_ms), (0.0, MIN_DURATION_MS), "开头处向后补足");
        assert!(suggest(&track(&[(0, 1, 1, 0), (500, 2, 2, 0)]), 2.0, false).is_empty(), "没有点击就不缩放");
    }

    #[test]
    fn small_captures_zoom_less_than_full_screen() {
        // 全屏原样生效；1115×729 的窗口区域约为设定的一半幅度；越小越少，480 像素以下不缩放。
        assert_eq!(effective_scale(1.8, (1920.0, 1080.0)), 1.8);
        assert_eq!(effective_scale(1.8, (3840.0, 2160.0)), 1.8);
        assert!((effective_scale(1.8, (1115.0, 729.0)) - 1.41).abs() < 0.01);
        assert!(effective_scale(1.8, (800.0, 600.0)) < effective_scale(1.8, (1115.0, 729.0)));
        assert_eq!(effective_scale(1.8, (640.0, 480.0)), 1.0);
        let click = [(1000, 100, 100, 1), (1050, 100, 100, 0), (20_000, 0, 0, 0)];
        let regions = suggest(&sized_track((1115, 729), &click), 1.8, false);
        assert!((regions[0].scale - effective_scale(1.8, (1115.0, 729.0))).abs() < 1e-9);
        assert!(suggest(&sized_track((300, 200), &click), 1.5, false).is_empty());
    }

    #[test]
    fn normalize_sorts_trims_overlaps_and_drops_invalid_or_tiny_regions() {
        let region = |start_ms, end_ms| Region { start_ms, end_ms, focus: (50.0, 50.0), scale: 2.0, auto: false };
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
    fn ignores_presses_outside_the_frame_and_the_closing_stop_click() {
        let t = track(&[
            (1000, 100, 100, 1),
            (1050, 100, 100, 0),
            // 画面外（控制条在画面下方）按下：不缩放，也不把画面内的点击合并到画面外。
            (2000, 300, 1100, 1),
            (2050, 300, 1100, 0),
            (9000, 400, 300, 0),
            // 最后一秒内按下“停止”：即使在画面内也不缩放。
            (9500, 400, 300, 1),
            (9600, 400, 300, 1),
        ]);
        let regions = suggest(&t, 2.0, false);
        assert_eq!(regions.len(), 1);
        assert_eq!((regions[0].start_ms, regions[0].end_ms, regions[0].focus), (275.0, 2275.0, (100.0, 100.0)));
    }
}
