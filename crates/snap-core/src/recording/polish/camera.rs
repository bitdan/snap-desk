//! 虚拟镜头：视野中心与倍率各用一个临界阻尼弹簧逼近目标，按 1 ms 子步积分，结果与帧率无关。
//! 平移比推拉更慢，避免镜头在两处之间来回时显得晃；整体快慢由“缩放速度”调节。
//!
//! 进入缩放区间时目标为（焦点，倍率），离开时回到（画面中心，1×）。放大期间开启跟随时，
//! 光标离开视野内部 [`SAFE_ZONE`] 范围才平移目标中心，而且只移到刚好让光标回到安全区，画面不会一直晃。
use super::zoom::Region;

/// 推拉与平移的弹簧角频率（1/s，速度 1× 时）：推拉约 1 秒、平移约 1.2 秒基本到位。
/// 用户反馈原先 0.6 秒到位的镜头看着晕，演示视频宁可慢一些。
const SCALE_OMEGA: f64 = 5.0;
const PAN_OMEGA: f64 = 4.0;
const STEP_S: f64 = 0.001;
/// 安全区占视野半宽 / 半高的比例。
const SAFE_ZONE: f64 = 0.6;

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
        Self { size, center, velocity: (0.0, 0.0), scale: 1.0, scale_velocity: 0.0, goal: center, region: None, t_ms: 0.0, speed }
    }

    /// 推进到 `t_ms`（只前进）。`cursor` 为当前光标位置（录制画面像素），用于跟随。
    pub fn advance(&mut self, t_ms: f64, regions: &[Region], cursor: Option<(f64, f64)>, follow: bool) -> View {
        let steps = ((t_ms - self.t_ms).max(0.0)).floor() as u64;
        for _ in 0..steps.min(600_000) {
            self.t_ms += 1.0;
            self.step(regions, cursor, follow);
        }
        self.view()
    }

    pub fn view(&self) -> View {
        View { center: clamp_center(self.center, self.scale, self.size), scale: self.scale }
    }

    fn step(&mut self, regions: &[Region], cursor: Option<(f64, f64)>, follow: bool) {
        let active = regions.iter().position(|r| (r.start_ms..r.end_ms).contains(&self.t_ms));
        let (target_scale, goal) = match active {
            Some(index) => {
                let region = regions[index];
                if self.region != Some(index) {
                    self.goal = region.focus;
                }
                if follow {
                    if let Some(cursor) = cursor {
                        self.goal = keep_in_safe_zone(self.goal, cursor, region.scale, self.size);
                    }
                }
                self.goal = clamp_center(self.goal, region.scale, self.size);
                (region.scale, self.goal)
            }
            None => (1.0, (self.size.0 / 2.0, self.size.1 / 2.0)),
        };
        self.region = active;
        let spring = |x: &mut f64, v: &mut f64, target: f64, omega: f64| {
            let a = omega * omega * (target - *x) - 2.0 * omega * *v;
            *v += a * STEP_S;
            *x += *v * STEP_S;
        };
        let (scale_omega, pan_omega) = (SCALE_OMEGA * self.speed, PAN_OMEGA * self.speed);
        spring(&mut self.scale, &mut self.scale_velocity, target_scale, scale_omega);
        self.scale = self.scale.max(1.0);
        spring(&mut self.center.0, &mut self.velocity.0, goal.0, pan_omega);
        spring(&mut self.center.1, &mut self.velocity.1, goal.1, pan_omega);
        self.center = clamp_center(self.center, self.scale, self.size);
    }
}

/// 视野不出画面：中心限制在 [半宽, 宽 - 半宽] 内。
fn clamp_center(center: (f64, f64), scale: f64, size: (f64, f64)) -> (f64, f64) {
    let half = (size.0 / (2.0 * scale), size.1 / (2.0 * scale));
    (center.0.clamp(half.0, size.0 - half.0), center.1.clamp(half.1, size.1 - half.1))
}

/// 光标越出安全区时，只把中心移到刚好让光标回到安全区边缘。
fn keep_in_safe_zone(goal: (f64, f64), cursor: (f64, f64), scale: f64, size: (f64, f64)) -> (f64, f64) {
    let reach = (size.0 / (2.0 * scale) * SAFE_ZONE, size.1 / (2.0 * scale) * SAFE_ZONE);
    let axis = |goal: f64, cursor: f64, reach: f64| {
        if cursor > goal + reach {
            cursor - reach
        } else if cursor < goal - reach {
            cursor + reach
        } else {
            goal
        }
    };
    (axis(goal.0, cursor.0, reach.0), axis(goal.1, cursor.1, reach.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region() -> Region {
        Region { start_ms: 1000.0, end_ms: 4000.0, focus: (200.0, 150.0), scale: 2.0 }
    }

    #[test]
    fn zooms_in_settles_and_returns_to_full_view() {
        let mut camera = Camera::new(1000, 600);
        let regions = [region()];
        assert_eq!(camera.advance(900.0, &regions, None, false).scale, 1.0);
        let midway = camera.advance(1150.0, &regions, None, false).scale;
        assert!(midway > 1.0 && midway < 2.0, "过渡中：{midway}");
        let settled = camera.advance(3900.0, &regions, None, false);
        assert!((settled.scale - 2.0).abs() < 0.01);
        // 焦点 (200,150) 太靠左上，视野被夹紧在画面内：半宽 250、半高 150。
        assert!((settled.center.0 - 250.0).abs() < 1.0 && (settled.center.1 - 150.0).abs() < 1.0);
        let back = camera.advance(7000.0, &regions, None, false);
        assert!((back.scale - 1.0).abs() < 0.01 && (back.center.0 - 500.0).abs() < 1.0);
    }

    #[test]
    fn slower_speed_takes_longer_to_arrive() {
        let regions = [region()];
        let progress = |speed: f64| {
            let mut camera = Camera::with_speed(1000, 600, speed);
            camera.advance(1500.0, &regions, None, false).scale - 1.0
        };
        assert!(progress(0.6) < progress(1.0) && progress(1.0) < progress(1.5));
        // 默认速度下推拉在区间开始后约 1 秒到位（误差 5% 以内）。
        let mut camera = Camera::new(1000, 600);
        assert!(camera.advance(2000.0, &regions, None, false).scale > 1.95);
    }

    #[test]
    fn view_never_leaves_the_frame() {
        let mut camera = Camera::new(800, 600);
        let regions = [Region { focus: (790.0, 590.0), ..region() }];
        for t in (0..4000).step_by(16) {
            let view = camera.advance(f64::from(t), &regions, Some((799.0, 599.0)), true);
            let (x, y, w, h) = view.rect((800.0, 600.0));
            assert!(x >= -1e-6 && y >= -1e-6 && x + w <= 800.0 + 1e-6 && y + h <= 600.0 + 1e-6, "t={t}");
        }
    }

    #[test]
    fn follow_moves_only_when_cursor_leaves_safe_zone() {
        let size = (1000.0, 600.0);
        // 2× 视野半宽 250，安全区 150：光标在 (600, 300) 未越界。
        assert_eq!(keep_in_safe_zone((500.0, 300.0), (600.0, 300.0), 2.0, size), (500.0, 300.0));
        // 越界到 700：中心右移到 550，光标恰在安全区边缘。
        assert_eq!(keep_in_safe_zone((500.0, 300.0), (700.0, 300.0), 2.0, size), (550.0, 300.0));
        assert_eq!(keep_in_safe_zone((500.0, 300.0), (100.0, 300.0), 2.0, size), (250.0, 300.0));
    }
}
