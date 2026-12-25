//! 虚拟镜头：视野中心与倍率各用一个临界阻尼弹簧逼近目标，按 1 ms 子步积分，结果与帧率无关。
//! 平移比推拉更慢，整体快慢由“缩放速度”调节。
//!
//! 自动片段按分镜头移动：目标是 `shots` 给出的镜头，光标到达之前就动身，速度也快一些。
//! 手动选过焦点的片段对准焦点，规则见下。
//!
//! 进入缩放区间时目标为（焦点，倍率）；离开时倍率回到 1×，目标中心保持不动（随视野变大自然被夹回画面中央），
//! 不会边拉远边横移。手动片段的焦点是用户选的，跟随只在光标贴近视野边缘
//! （越出 [`EDGE_ZONE`]）并持续 [`FOLLOW_DELAY_MS`] 时才动：目标中心移到刚好让光标回到视野中央
//! [`RECENTER_ZONE`] 范围的边上。在视野内来回点击、光标短暂掠过边缘都不动镜头。
//! （Recordly 全屏 1.8× 视野小，用中央 50% 作触发区；我们的录制区域小、倍率低，同样做法会频繁平移。）
use super::{
    shots::{self, Shot},
    zoom::Region,
};

/// 推拉与平移的弹簧角频率（1/s，速度 1× 时）：推拉约 1.2 秒、平移约 1.6 秒基本到位
/// （Recordly 默认推近约 1.5 秒、拉远约 1 秒）。用户反馈快镜头看着晕，演示视频宁可慢一些。
const SCALE_OMEGA: f64 = 4.0;
const PAN_OMEGA: f64 = 3.0;
/// 分镜头的弹簧：约 1 秒到位。镜头少而明确，可以比手动片段快，又远慢于 Cap（约 14），避免看着晕。
const SHOT_SCALE_OMEGA: f64 = 6.0;
const SHOT_PAN_OMEGA: f64 = 5.0;
const STEP_S: f64 = 0.001;
/// 触发跟随的范围：光标越出视野半宽 / 半高的这个比例（贴近视野边缘）才算要跟随。
const EDGE_ZONE: f64 = 0.9;
/// 跟随后光标所在的位置：视野中央这个比例范围的边上。
const RECENTER_ZONE: f64 = 0.5;
/// 光标贴边持续这么久才移动镜头，过滤掠过边缘的移动。
const FOLLOW_DELAY_MS: f64 = 500.0;

/// 一帧的视野：录制画面中的中心点与倍率（≥ 1）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub center: (f64, f64),
    pub scale: f64,
}

impl View {
    /// 视野左上角与宽高（录制画面像素）。
    pub fn rect(&self, size: (f64, f64)) -> (f64, f64, f64, f64) {
        let (w, h) = (size.0 / self.scale, size.1 / self.scale);
        (self.center.0 - w / 2.0, self.center.1 - h / 2.0, w, h)
    }
}

pub struct Camera {
    size: (f64, f64),
    center: (f64, f64),
    velocity: (f64, f64),
    scale: f64,
    scale_velocity: f64,
    goal: (f64, f64),
    region: Option<usize>,
    /// 最近的片段是否按分镜头移动；拉远时沿用它的速度。
    by_shots: bool,
    /// 光标开始离开安全区的时刻。
    outside_since: Option<f64>,
    t_ms: f64,
    /// 速度倍率（0.3–2），乘到弹簧角频率上。
    speed: f64,
}

impl Camera {
    pub fn new(width: u32, height: u32) -> Self {
        Self::with_speed(width, height, 1.0)
    }

    pub fn with_speed(width: u32, height: u32, speed: f64) -> Self {
        let size = (f64::from(width), f64::from(height));
        let center = (size.0 / 2.0, size.1 / 2.0);
        let speed = if speed.is_finite() { speed.clamp(0.3, 2.0) } else { 1.0 };
        Self { size, center, velocity: (0.0, 0.0), scale: 1.0, scale_velocity: 0.0, goal: center, region: None, by_shots: false, outside_since: None, t_ms: 0.0, speed }
    }

    /// 推进到 `t_ms`（只前进）。`cursor` 为当前光标位置（录制画面像素），用于跟随。
    /// `shots` 与 `regions` 一一对应；某段没有镜头（手动片段、关闭跟随）时对准片段的焦点。
    pub fn advance(&mut self, t_ms: f64, regions: &[Region], shots: &[Vec<Shot>], cursor: Option<(f64, f64)>, follow: bool) -> View {
        let steps = ((t_ms - self.t_ms).max(0.0)).floor() as u64;
        for _ in 0..steps.min(600_000) {
            self.t_ms += 1.0;
            self.step(regions, shots, cursor, follow);
        }
        self.view()
    }

    pub fn view(&self) -> View {
        View { center: clamp_center(self.center, self.scale, self.size), scale: self.scale }
    }

    fn step(&mut self, regions: &[Region], shots: &[Vec<Shot>], cursor: Option<(f64, f64)>, follow: bool) {
        let active = regions.iter().position(|r| (r.start_ms..r.end_ms).contains(&self.t_ms));
        let (target_scale, goal) = match active {
            Some(index) => {
                let region = regions[index];
                if self.region != Some(index) {
                    self.goal = region.focus;
                    self.outside_since = None;
                }
                let shot = shots.get(index).and_then(|shots| shots::target(shots, self.t_ms));
                self.by_shots = shot.is_some();
                if let Some(center) = shot {
                    self.goal = center;
                } else if let (true, Some(cursor)) = (follow, cursor) {
                    if inside(self.goal, cursor, region.scale, self.size, EDGE_ZONE) {
                        self.outside_since = None;
                    } else {
                        let since = *self.outside_since.get_or_insert(self.t_ms);
                        if self.t_ms - since >= FOLLOW_DELAY_MS {
                            self.goal = recenter(self.goal, cursor, region.scale, self.size);
                            self.outside_since = None;
                        }
                    }
                }
                self.goal = clamp_center(self.goal, region.scale, self.size);
                (region.scale, self.goal)
            }
            // 拉远时不另设中心目标：原目标随视野变大被夹回，视野自然回到画面中央。
            None => {
                self.goal = clamp_center(self.goal, self.scale, self.size);
                (1.0, self.goal)
            }
        };
        self.region = active;
        let spring = |x: &mut f64, v: &mut f64, target: f64, omega: f64| {
            let a = omega * omega * (target - *x) - 2.0 * omega * *v;
            *v += a * STEP_S;
            *x += *v * STEP_S;
        };
        let (scale_omega, pan_omega) = if self.by_shots { (SHOT_SCALE_OMEGA, SHOT_PAN_OMEGA) } else { (SCALE_OMEGA, PAN_OMEGA) };
        let (scale_omega, pan_omega) = (scale_omega * self.speed, pan_omega * self.speed);
        spring(&mut self.scale, &mut self.scale_velocity, target_scale, scale_omega);
        self.scale = self.scale.max(1.0);
        spring(&mut self.center.0, &mut self.velocity.0, goal.0, pan_omega);
        spring(&mut self.center.1, &mut self.velocity.1, goal.1, pan_omega);
        let clamped = clamp_center(self.center, self.scale, self.size);
        // 顶到画面边缘的方向不保留速度，免得下次移动先被旧速度带偏。
        if clamped.0 != self.center.0 {
            self.velocity.0 = 0.0;
        }
        if clamped.1 != self.center.1 {
            self.velocity.1 = 0.0;
        }
        self.center = clamped;
    }
}

/// 视野不出画面：中心限制在 [半宽, 宽 - 半宽] 内。
pub(super) fn clamp_center(center: (f64, f64), scale: f64, size: (f64, f64)) -> (f64, f64) {
    let half = (size.0 / (2.0 * scale), size.1 / (2.0 * scale));
    (center.0.clamp(half.0, size.0 - half.0), center.1.clamp(half.1, size.1 - half.1))
}

/// 光标是否在以 `center` 为中心、`scale` 倍视野的中央 `zone` 比例范围内。
fn inside(center: (f64, f64), cursor: (f64, f64), scale: f64, size: (f64, f64), zone: f64) -> bool {
    let reach = (size.0 / (2.0 * scale) * zone, size.1 / (2.0 * scale) * zone);
    (cursor.0 - center.0).abs() <= reach.0 && (cursor.1 - center.1).abs() <= reach.1
}

/// 把中心移到刚好让光标落在视野中央 [`RECENTER_ZONE`] 范围的边上（已在范围内的方向不动）。
fn recenter(center: (f64, f64), cursor: (f64, f64), scale: f64, size: (f64, f64)) -> (f64, f64) {
    let reach = (size.0 / (2.0 * scale) * RECENTER_ZONE, size.1 / (2.0 * scale) * RECENTER_ZONE);
    let axis = |center: f64, cursor: f64, reach: f64| center.clamp(cursor - reach, cursor + reach);
    (axis(center.0, cursor.0, reach.0), axis(center.1, cursor.1, reach.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region() -> Region {
        Region { start_ms: 1000.0, end_ms: 4000.0, focus: (200.0, 150.0), scale: 2.0, auto: false }
    }

    #[test]
    fn shots_move_the_camera_before_the_cursor_arrives() {
        let regions = [Region { start_ms: 0.0, end_ms: 10_000.0, focus: (0.0, 0.0), scale: 2.0, auto: true }];
        let shots = [vec![Shot { start_ms: 0.0, center: (300.0, 200.0) }, Shot { start_ms: 4000.0, center: (700.0, 400.0) }]];
        let mut camera = Camera::new(1000, 600);
        let cursor = Some((300.0, 200.0));
        let first = camera.advance(3600.0, &regions, &shots, cursor, true);
        assert!((first.center.0 - 300.0).abs() < 1.0 && (first.scale - 2.0).abs() < 0.01, "{first:?}");
        // 光标还在原处，镜头已经动身；到达后约一秒内就位。
        assert!(camera.advance(4000.0, &regions, &shots, cursor, true).center.0 > 400.0);
        let arrived = camera.advance(4900.0, &regions, &shots, Some((700.0, 400.0)), true);
        assert!((arrived.center.0 - 700.0).abs() < 10.0, "{arrived:?}");
    }

    #[test]
    fn zooms_in_settles_and_returns_to_full_view() {
        let mut camera = Camera::new(1000, 600);
        let regions = [region()];
        assert_eq!(camera.advance(900.0, &regions, &[], None, false).scale, 1.0);
        let midway = camera.advance(1150.0, &regions, &[], None, false).scale;
        assert!(midway > 1.0 && midway < 2.0, "过渡中：{midway}");
        let settled = camera.advance(3900.0, &regions, &[], None, false);
        assert!((settled.scale - 2.0).abs() < 0.01);
        // 焦点 (200,150) 太靠左上，视野被夹紧在画面内：半宽 250、半高 150。
        assert!((settled.center.0 - 250.0).abs() < 1.0 && (settled.center.1 - 150.0).abs() < 1.0);
        let back = camera.advance(7000.0, &regions, &[], None, false);
        assert!((back.scale - 1.0).abs() < 0.01 && (back.center.0 - 500.0).abs() < 1.0);
    }

    #[test]
    fn slower_speed_takes_longer_to_arrive() {
        let regions = [region()];
        let progress = |speed: f64| {
            let mut camera = Camera::with_speed(1000, 600, speed);
            camera.advance(1500.0, &regions, &[], None, false).scale - 1.0
        };
        assert!(progress(0.6) < progress(1.0) && progress(1.0) < progress(1.5));
        // 默认速度下推拉在区间开始后约 1.5 秒到位（误差 5% 以内），1 秒时还没到：比原先慢，看着不晕。
        let mut camera = Camera::new(1000, 600);
        assert!(camera.advance(2000.0, &regions, &[], None, false).scale < 1.95);
        assert!(camera.advance(2500.0, &regions, &[], None, false).scale > 1.95);
    }

    #[test]
    fn view_never_leaves_the_frame() {
        let mut camera = Camera::new(800, 600);
        let regions = [Region { focus: (790.0, 590.0), ..region() }];
        for t in (0..4000).step_by(16) {
            let view = camera.advance(f64::from(t), &regions, &[], Some((799.0, 599.0)), true);
            let (x, y, w, h) = view.rect((800.0, 600.0));
            assert!(x >= -1e-6 && y >= -1e-6 && x + w <= 800.0 + 1e-6 && y + h <= 600.0 + 1e-6, "t={t}");
        }
    }

    #[test]
    fn follow_moves_only_after_cursor_stays_near_the_view_edge() {
        let size = (1000.0, 600.0);
        // 2× 视野半宽 250、半高 150：触发范围 225 × 135，跟随后光标落在 125 × 75 的边上。
        assert!(inside((500.0, 300.0), (720.0, 300.0), 2.0, size, EDGE_ZONE));
        assert!(!inside((500.0, 300.0), (730.0, 300.0), 2.0, size, EDGE_ZONE));
        assert_eq!(recenter((500.0, 300.0), (730.0, 300.0), 2.0, size), (605.0, 300.0));
        assert_eq!(recenter((500.0, 300.0), (200.0, 320.0), 2.0, size), (325.0, 300.0));

        let regions = [Region { start_ms: 0.0, end_ms: 10_000.0, focus: (500.0, 300.0), scale: 2.0, auto: false }];
        let mut camera = Camera::new(1000, 600);
        camera.advance(3000.0, &regions, &[], Some((500.0, 300.0)), true);
        // 光标在视野内来回（不贴边）：镜头不动。
        let still = camera.advance(4000.0, &regions, &[], Some((700.0, 420.0)), true);
        assert!((still.center.0 - 500.0).abs() < 0.5 && (still.center.1 - 300.0).abs() < 0.5);
        // 短暂贴边（不足 0.5 秒）后回来：镜头仍不动。
        camera.advance(4400.0, &regions, &[], Some((900.0, 300.0)), true);
        let back = camera.advance(5000.0, &regions, &[], Some((550.0, 300.0)), true);
        assert!((back.center.0 - 500.0).abs() < 0.5, "{back:?}");
        // 持续贴边：目标移到让光标回到中央一半范围的边上，镜头缓慢平移过去。
        let moving = camera.advance(5700.0, &regions, &[], Some((800.0, 300.0)), true);
        assert!(moving.center.0 > 500.0 && moving.center.0 < 675.0, "{moving:?}");
        let arrived = camera.advance(8000.0, &regions, &[], Some((800.0, 300.0)), true);
        assert!((arrived.center.0 - 675.0).abs() < 2.0, "{arrived:?}");
    }
}
