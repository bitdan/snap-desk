//! 光标轨道的读取与重画效果：插值位置、平滑、点击回弹、随速度倾斜、点击波纹。
//!
//! 位置在相邻记录间线性插值，但不跨暂停断点、也不跨过长的间隔（光标被隐藏或跳变时保持原位）。
//! 平滑与倾斜是按时间推进的弹簧，导出时逐帧顺序调用，结果与帧率无关。
use crate::recording::cursor_track::{Track, BUTTON_LEFT, BUTTON_RIGHT, HIDDEN};

/// 两条记录相隔超过这么久不插值（采样线程每 100 ms 至少一条心跳，超过说明中间有跳变）。
const MAX_GAP_MS: f64 = 250.0;
/// 平滑弹簧角频率：越大越跟手，30 约滞后 60 ms。
const SMOOTH_OMEGA: f64 = 30.0;
const SWAY_OMEGA: f64 = 14.0;
/// 每 1 px/s 水平速度倾斜的角度，以及上限（度）。
const SWAY_PER_SPEED: f64 = 0.012;
const SWAY_MAX: f64 = 12.0;
const BOUNCE_MS: f64 = 280.0;
const BOUNCE_DEPTH: f64 = 0.22;
pub const RIPPLE_MS: f64 = 420.0;

/// 某一时刻的原始状态（录制画面像素）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub position: (f64, f64),
    pub shape: u8,
    pub hidden: bool,
}

pub struct Sampler<'a> {
    track: &'a Track,
    /// 每次按下（左键或右键由无到有）的时间与位置。
    presses: Vec<(f64, (f64, f64))>,
}

impl<'a> Sampler<'a> {
    /// 只记画面内的按下；画面外（控制条、其他屏幕）的点击不画波纹也不回弹。
    pub fn new(track: &'a Track) -> Self {
        let mut presses = Vec::new();
        let mut down = false;
        for record in &track.records {
            let pressed = record.buttons & (BUTTON_LEFT | BUTTON_RIGHT) != 0;
            if pressed && !down && track.contains(record.x, record.y) {
                presses.push((f64::from(record.t_ms), (f64::from(record.x), f64::from(record.y))));
            }
            down = pressed;
        }
        Self { track, presses }
    }

    /// `t_ms` 时刻的光标；第一条记录之前没有数据时为 None。
    pub fn at(&self, t_ms: f64) -> Option<Sample> {
        let records = &self.track.records;
        let next = records.partition_point(|r| f64::from(r.t_ms) <= t_ms);
        let previous = records.get(next.checked_sub(1)?)?;
        let mut position = (f64::from(previous.x), f64::from(previous.y));
        if let Some(following) = records.get(next) {
            let (t0, t1) = (f64::from(previous.t_ms), f64::from(following.t_ms));
            let crosses_break = self.track.breaks.binary_search(&(next as u32)).is_ok();
            if !crosses_break && t1 - t0 <= MAX_GAP_MS && t1 > t0 {
                let u = (t_ms - t0) / (t1 - t0);
                position.0 += (f64::from(following.x) - position.0) * u;
                position.1 += (f64::from(following.y) - position.1) * u;
            }
        }
        Some(Sample { position, shape: previous.shape, hidden: previous.buttons & HIDDEN != 0 })
    }

    /// 最近一次按下（不晚于 `t_ms`）距今的毫秒数与位置。
    pub fn last_press(&self, t_ms: f64) -> Option<(f64, (f64, f64))> {
        let index = self.presses.partition_point(|(t, _)| *t <= t_ms);
        let (t, at) = *self.presses.get(index.checked_sub(1)?)?;
        Some((t_ms - t, at))
    }
}

/// 点击回弹的缩放系数：按下瞬间迅速缩小，随后平滑恢复。
pub fn bounce(since_press_ms: f64) -> f64 {
    if !(0.0..BOUNCE_MS).contains(&since_press_ms) {
        return 1.0;
    }
    let u = since_press_ms / BOUNCE_MS;
    let depth = if u < 0.2 { u / 0.2 } else { ((1.0 - u) / 0.8).powi(2) };
    1.0 - BOUNCE_DEPTH * depth
}

/// 按时间推进的平滑位置与倾斜角。
pub struct Motion {
    position: Option<(f64, f64)>,
    velocity: (f64, f64),
    tilt: f64,
    tilt_velocity: f64,
    t_ms: f64,
}

impl Motion {
    pub fn new() -> Self {
        Self { position: None, velocity: (0.0, 0.0), tilt: 0.0, tilt_velocity: 0.0, t_ms: 0.0 }
    }

    /// 推进到 `t_ms`，返回（平滑后的位置，倾斜角度）。`smooth` 关闭时直接使用原始位置。
    pub fn advance(&mut self, t_ms: f64, target: (f64, f64), smooth: bool, sway: bool) -> ((f64, f64), f64) {
        let Some(mut position) = self.position else {
            self.position = Some(target);
            self.t_ms = t_ms;
            return (target, 0.0);
        };
        let steps = (t_ms - self.t_ms).max(0.0).floor() as u64;
        // 停顿很久（暂停、隐藏）后直接跳到目标，不从远处滑过来。
        if steps > 1000 {
            position = target;
            self.velocity = (0.0, 0.0);
        }
        let dt = 0.001;
        for _ in 0..steps.min(1000) {
            let spring = |x: &mut f64, v: &mut f64, goal: f64, omega: f64| {
                let a = omega * omega * (goal - *x) - 2.0 * omega * *v;
                *v += a * dt;
                *x += *v * dt;
            };
            spring(&mut position.0, &mut self.velocity.0, target.0, SMOOTH_OMEGA);
            spring(&mut position.1, &mut self.velocity.1, target.1, SMOOTH_OMEGA);
            let goal = if sway { (self.velocity.0 * SWAY_PER_SPEED).clamp(-SWAY_MAX, SWAY_MAX) } else { 0.0 };
            spring(&mut self.tilt, &mut self.tilt_velocity, goal, SWAY_OMEGA);
        }
        self.t_ms += steps as f64;
        self.position = Some(position);
        (if smooth { position } else { target }, self.tilt)
    }
}

impl Default for Motion {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::cursor_track::Record;

    fn track() -> Track {
        let record = |t_ms, x, y, buttons| Record { t_ms, x, y, buttons, shape: 0 };
        Track {
            width: 100,
            height: 100,
            shapes: Vec::new(),
            keys: None,
            breaks: vec![3],
            records: vec![
                record(0, 0, 0, 0),
                record(100, 10, 20, BUTTON_LEFT),
                record(200, 10, 20, HIDDEN),
                // 断点：暂停恢复后的第一条，与上一条之间不插值。
                record(250, 90, 90, 0),
            ],
        }
    }

    #[test]
    fn interpolates_within_segments_but_not_across_breaks() {
        let track = track();
        let sampler = Sampler::new(&track);
        assert_eq!(sampler.at(-1.0), None);
        assert_eq!(sampler.at(50.0).unwrap().position, (5.0, 10.0));
        let hidden = sampler.at(225.0).unwrap();
        assert_eq!(hidden.position, (10.0, 20.0), "断点前保持原位");
        assert!(hidden.hidden);
        assert_eq!(sampler.at(1000.0).unwrap().position, (90.0, 90.0));
        assert_eq!(sampler.last_press(150.0), Some((50.0, (10.0, 20.0))));
        assert_eq!(sampler.last_press(50.0), None);
    }

    #[test]
    fn bounce_dips_then_recovers() {
        assert_eq!(bounce(-1.0), 1.0);
        assert!((bounce(BOUNCE_MS * 0.2) - (1.0 - BOUNCE_DEPTH)).abs() < 1e-9);
        assert!(bounce(BOUNCE_MS * 0.6) > bounce(BOUNCE_MS * 0.2));
        assert_eq!(bounce(BOUNCE_MS), 1.0);
    }

    #[test]
    fn smoothing_lags_then_catches_up_and_tilts_with_speed() {
        let mut motion = Motion::new();
        motion.advance(0.0, (0.0, 0.0), true, true);
        let (early, tilt) = motion.advance(30.0, (300.0, 0.0), true, true);
        assert!(early.0 > 0.0 && early.0 < 300.0, "滞后：{early:?}");
        assert!(tilt > 0.0, "向右移动时向右倾斜");
        let (late, settled) = motion.advance(1000.0, (300.0, 0.0), true, true);
        assert!((late.0 - 300.0).abs() < 0.5 && settled.abs() < 0.5);
        let (raw, _) = motion.advance(1010.0, (10.0, 10.0), false, false);
        assert_eq!(raw, (10.0, 10.0));
    }
}
