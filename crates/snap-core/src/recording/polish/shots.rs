//! 分镜头：把自动缩放片段内的光标活动拆成几个镜头，每个镜头对准光标停留最久的地方。
//!
//! 思路参考 Cap（按位置聚类、按停留时间加权）与 Screenize（提前量），只借鉴做法，不含其代码。
//! 录完再剪时光标的去向是已知的，所以镜头在光标到达之前就开始移动（见 [`LOOKAHEAD_MS`]），
//! 而不是等光标贴边再追。为了不让画面一直晃：
//! - 光标在一个镜头的范围（视野的 [`REACH`]）内活动时镜头不动；
//! - 只是路过（不足 [`MIN_STAY_MS`]，且没有点击）的位置不算镜头；
//! - 下一处活动已经在当前画面中央 [`CALM_ZONE`] 内时沿用当前镜头。
use super::{camera::clamp_center, zoom::Region};
use crate::recording::cursor_track::{Track, BUTTON_LEFT, BUTTON_RIGHT};

/// 一个镜头里光标活动范围的上限，占视野宽、高的比例。
const REACH: (f64, f64) = (0.52, 0.55);
/// 停留不足这么久的位置算路过。
const MIN_STAY_MS: f64 = 400.0;
/// 下一处活动整个落在当前视野中央这个比例内时不移动镜头。
const CALM_ZONE: f64 = 0.8;
/// 镜头提前这么久朝下一个镜头移动，平移约一秒到位，光标到时画面基本已经就绪。
pub const LOOKAHEAD_MS: f64 = 350.0;

/// 一个镜头：从 `start_ms` 起视野中心对准 `center`（录制画面像素，已夹在画面内）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shot {
    pub start_ms: f64,
    pub center: (f64, f64),
}

/// 正在累积的一处活动：范围、按停留时间加权的位置和，以及期间有没有按下。
struct Stay {
    start: f64,
    min: (f64, f64),
    max: (f64, f64),
    weight: f64,
    sum: (f64, f64),
    last: (f64, (f64, f64)),
    pressed: bool,
}

impl Stay {
    fn new(t: f64, at: (f64, f64)) -> Self {
        Self { start: t, min: at, max: at, weight: 0.0, sum: (0.0, 0.0), last: (t, at), pressed: false }
    }

    /// 上一个位置一直保持到 `t`，按时长计入。
    fn hold_until(&mut self, t: f64) {
        let (since, at) = self.last;
        let weight = (t - since).max(0.0);
        self.weight += weight;
        self.sum = (self.sum.0 + at.0 * weight, self.sum.1 + at.1 * weight);
        self.last.0 = t;
    }

    fn fits(&self, at: (f64, f64), limit: (f64, f64)) -> bool {
        self.max.0.max(at.0) - self.min.0.min(at.0) <= limit.0 && self.max.1.max(at.1) - self.min.1.min(at.1) <= limit.1
    }

    fn add(&mut self, t: f64, at: (f64, f64)) {
        self.min = (self.min.0.min(at.0), self.min.1.min(at.1));
        self.max = (self.max.0.max(at.0), self.max.1.max(at.1));
        self.last = (t, at);
    }

    fn center(&self) -> (f64, f64) {
        if self.weight > 0.0 {
            (self.sum.0 / self.weight, self.sum.1 / self.weight)
        } else {
            self.last.1
        }
    }
}

/// 片段内的镜头，按时间排序；片段内没有画面内的光标位置时为空（镜头改用片段的焦点）。
pub fn plan(track: &Track, region: &Region) -> Vec<Shot> {
    let size = (f64::from(track.width), f64::from(track.height));
    let scale = region.scale.max(1.0);
    let view = (size.0 / scale, size.1 / scale);
    let limit = (view.0 * REACH.0, view.1 * REACH.1);
    // 从片段开始前的最后一条记录算起：光标可能早已停在那里。
    let first = track.records.partition_point(|r| f64::from(r.t_ms) <= region.start_ms).saturating_sub(1);
    let mut stays: Vec<Stay> = Vec::new();
    let mut down = false;
    for record in &track.records[first.min(track.records.len())..] {
        let t = f64::from(record.t_ms).max(region.start_ms);
        if t >= region.end_ms {
            break;
        }
        let pressed = record.buttons & (BUTTON_LEFT | BUTTON_RIGHT) != 0;
        let press = pressed && !down;
        down = pressed;
        // 光标在画面外（点控制条、去了别的屏幕）时镜头留在原处。
        if !track.contains(record.x, record.y) {
            continue;
        }
        let at = (f64::from(record.x), f64::from(record.y));
        if let Some(stay) = stays.last_mut() {
            stay.hold_until(t);
        }
        match stays.last_mut().filter(|stay| stay.fits(at, limit)) {
            Some(stay) => stay.add(t, at),
            None => stays.push(Stay::new(t, at)),
        }
        if let Some(stay) = stays.last_mut() {
            stay.pressed |= press;
        }
    }
    if let Some(stay) = stays.last_mut() {
        stay.hold_until(region.end_ms);
    }
    let lasting = |stay: &Stay| stay.pressed || stay.weight >= MIN_STAY_MS;
    // 全是路过时保留第一处，镜头总要有个去处。
    if !stays.iter().any(lasting) {
        stays.truncate(1);
    } else {
        stays.retain(lasting);
    }
    let calm = (view.0 / 2.0 * CALM_ZONE, view.1 / 2.0 * CALM_ZONE);
    let mut shots: Vec<Shot> = Vec::new();
    for stay in &stays {
        let visible = shots.last().is_some_and(|shot| {
            let (x, y) = shot.center;
            stay.min.0 >= x - calm.0 && stay.max.0 <= x + calm.0 && stay.min.1 >= y - calm.1 && stay.max.1 <= y + calm.1
        });
        if !visible {
            shots.push(Shot { start_ms: stay.start, center: clamp_center(stay.center(), scale, size) });
        }
    }
    shots
}

/// `t_ms` 时刻应当对准的镜头（已计入提前量）；还没到第一个镜头时先对准第一个。
pub fn target(shots: &[Shot], t_ms: f64) -> Option<(f64, f64)> {
    let next = shots.partition_point(|shot| shot.start_ms <= t_ms + LOOKAHEAD_MS);
    shots.get(next.saturating_sub(1)).map(|shot| shot.center)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::cursor_track::Record;

    /// 1000×1000 画面、2× 片段：视野 500×500，一个镜头的活动范围上限 260×275，画面中央 80% 为 ±200。
    fn plan_for(events: &[(u32, i16, i16, u8)]) -> Vec<Shot> {
        let track = Track {
            width: 1000,
            height: 1000,
            shapes: Vec::new(),
            input: None,
            breaks: Vec::new(),
            records: events.iter().map(|&(t_ms, x, y, buttons)| Record { t_ms, x, y, buttons, shape: 0 }).collect(),
        };
        plan(&track, &Region { start_ms: 0.0, end_ms: 10_000.0, focus: (500.0, 500.0), scale: 2.0, auto: true })
    }

    #[test]
    fn each_place_the_cursor_stays_gets_its_own_shot() {
        let shots = plan_for(&[(0, 300, 300, 0), (3000, 700, 700, 0)]);
        assert_eq!(shots, [Shot { start_ms: 0.0, center: (300.0, 300.0) }, Shot { start_ms: 3000.0, center: (700.0, 700.0) }]);
        // 提前量：光标 3 秒才到，镜头 2.65 秒就朝那里移动。
        assert_eq!(target(&shots, 2600.0), Some((300.0, 300.0)));
        assert_eq!(target(&shots, 2650.0), Some((700.0, 700.0)));
        assert_eq!(target(&[], 0.0), None);
    }

    #[test]
    fn center_follows_dwell_time_and_stays_inside_the_frame() {
        // 300 处停 9 秒、400 处停 1 秒：重心靠近停留久的一侧。
        assert_eq!(plan_for(&[(0, 300, 500, 0), (9000, 400, 500, 0)])[0].center, (310.0, 500.0));
        assert_eq!(plan_for(&[(0, 5, 995, 0)])[0].center, (250.0, 750.0), "角落里的镜头夹在画面内");
    }

    #[test]
    fn passing_by_is_ignored_unless_it_was_clicked() {
        let pass = [(0, 300, 300, 0), (3000, 700, 300, 0), (3200, 700, 700, 0)];
        assert_eq!(plan_for(&pass).len(), 2);
        let click = [(0, 300, 300, 0), (3000, 700, 300, BUTTON_LEFT), (3200, 700, 700, 0)];
        assert_eq!(plan_for(&click).len(), 3);
    }

    #[test]
    fn nearby_activity_and_leaving_the_frame_keep_the_camera_still() {
        // 先停在 (400,400)，再到 (590,400) 附近：都在当前画面中央 80% 内。
        assert_eq!(plan_for(&[(0, 400, 400, 0), (3000, 300, 400, 0), (3100, 590, 400, 0)]).len(), 1);
        assert_eq!(plan_for(&[(0, 400, 400, 0), (3000, 1500, 400, 0), (6000, 400, 400, 0)]).len(), 1);
        assert!(plan_for(&[(0, 1500, 400, 0)]).is_empty());
    }
}
