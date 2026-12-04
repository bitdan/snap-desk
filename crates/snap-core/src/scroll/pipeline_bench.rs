//! 端到端滚动模拟：真实采集循环 + 模拟滚轮滚动的帧源，测量预览跟随与结束耗时。
//! 帧源按真实时间裁剪长文档并模拟一次系统抓屏的耗时；不依赖桌面。
//! `SNAP_DESK_SCROLL_DOC` 可指向一张真实长截图作为文档，否则使用合成文字页。
use super::*;
use std::sync::atomic::AtomicBool;

const VIEW_HEIGHT: u32 = 600;
const CAPTURE_MS: u64 = 15;

/// 带不规则“文字行”的合成长页：行高、字宽、段落间距由确定性伪随机数决定，无周期纹理。
fn synthetic_document(width: u32, height: u32) -> RgbaImage {
    let mut image = RgbaImage::from_pixel(width, height, image::Rgba([255, 255, 255, 255]));
    let mut seed = 0x9e3779b97f4a7c15u64;
    let mut next = |range: u32| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % u64::from(range)) as u32
    };
    let mut y = 12;
    while y + 20 < height {
        let line_height = 14 + next(6);
        let mut x = 16 + next(24);
        let end = width - 16 - next(width / 3);
        while x + 12 < end {
            let glyph = 5 + next(7);
            let shade = next(90) as u8;
            for gy in y + next(4)..y + line_height - 2 {
                for gx in x..x + glyph {
                    if next(3) != 0 {
                        image.put_pixel(gx, gy, image::Rgba([shade, shade, shade + 40, 255]));
                    }
                }
            }
            x += glyph + 2 + if next(6) == 0 { 8 } else { 0 };
        }
        y += line_height + 6 + if next(5) == 0 { 18 } else { 0 };
    }
    image
}

fn document() -> RgbaImage {
    match std::env::var("SNAP_DESK_SCROLL_DOC") {
        Ok(path) => image::open(path).expect("无法读取 SNAP_DESK_SCROLL_DOC").to_rgba8(),
        Err(_) => synthetic_document(900, 8000),
    }
}

/// 文档纵向位置（像素）随时间（秒）变化的脚本。
type Script = Arc<dyn Fn(f64) -> f64 + Send + Sync>;

struct SimHost {
    state: ScrollState,
    operation: AtomicBool,
    screen: Screen,
    doc: Arc<RgbaImage>,
    width: u32,
    max_y: f64,
    started: Instant,
    script: Script,
    updates: Mutex<Vec<(f64, u32)>>,
    finished: Mutex<Option<Instant>>,
    output: Mutex<Option<RgbaImage>>,
}

impl SimHost {
    fn position(&self, at: Instant) -> u32 {
        let t = at.saturating_duration_since(self.started).as_secs_f64();
        (self.script)(t).clamp(0.0, self.max_y).round() as u32
    }
}

impl Host for SimHost {
    fn state(&self) -> &ScrollState {
        &self.state
    }
    fn operation(&self) -> &AtomicBool {
        &self.operation
    }
    fn screen(&self, _x: i32, _y: i32) -> Result<Screen, String> {
        Ok(self.screen.clone())
    }
    fn grabber(
        &self,
        _screen: &Screen,
        _rect: Rect,
        _source_size: (u32, u32),
    ) -> Result<capture::Grabber, String> {
        let doc = self.doc.clone();
        let (started, script, max_y, width) =
            (self.started, self.script.clone(), self.max_y, self.width);
        Ok(Box::new(move || {
            // 抓屏取的是调用开始时的画面，耗时在其后。
            let t = started.elapsed().as_secs_f64();
            let y = script(t).clamp(0.0, max_y).round() as u32;
            let frame = image::imageops::crop_imm(doc.as_ref(), 0, y, width, VIEW_HEIGHT).to_image();
            std::thread::sleep(Duration::from_millis(CAPTURE_MS));
            Ok(frame)
        }))
    }
    fn hide_for_sample(&self, _id: u64, _windows: &[String]) -> Result<Box<dyn Any>, String> {
        Ok(Box::new(()))
    }
    fn updated(&self, view: &ScrollView) {
        let t = self.started.elapsed().as_secs_f64() * 1000.0;
        self.updates.lock().unwrap().push((t, view.height));
    }
    fn hide_windows(&self) {}
    fn show_output(&self) -> Result<(), String> {
        Ok(())
    }
    fn report_error(&self, message: String) {
        panic!("模拟采集出错：{message}");
    }
    fn close_session(&self, id: u64) -> Result<(), String> {
        let mut session = self.state.session.lock().map_err(err)?;
        if session.as_ref().is_some_and(|s| s.id == id) {
            *session = None;
        }
        self.state.collecting.store(false, Ordering::SeqCst);
        Ok(())
    }
    fn results_dir(&self) -> Result<PathBuf, String> {
        Err("模拟不落盘".into())
    }
    fn copy(&self, _image: &RgbaImage, _png: &[u8]) -> Result<(), String> {
        Ok(())
    }
    fn output(&self, image: RgbaImage) {
        *self.output.lock().unwrap() = Some(image);
    }
    fn finished(&self, _result: &ScrollView, _message: String) {
        *self.finished.lock().unwrap() = Some(Instant::now());
    }
}

/// 平滑滚轮：每个刻度 120 px，在 `ease` 秒内缓动完成。
fn notches(start: f64, every: f64, count: u32, ease: f64) -> Script {
    Arc::new(move |t| {
        let mut y = 0.0;
        for i in 0..count {
            let begin = start + f64::from(i) * every;
            let p = ((t - begin) / ease).clamp(0.0, 1.0);
            y += 120.0 * (1.0 - (1.0 - p).powi(3));
        }
        y
    })
}

fn steady(start: f64, speed: f64, seconds: f64) -> Script {
    Arc::new(move |t| speed * (t - start).clamp(0.0, seconds))
}

fn run(name: &str, doc: Arc<RgbaImage>, script: Script, scroll_end: f64) -> serde_json::Value {
    let width = doc.width().min(900);
    let screen = Screen {
        name: None,
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        scale: 1.0f64.to_bits(),
        layout: Vec::new(),
    };
    let rect = Rect {
        x: 0,
        y: 0,
        width,
        height: VIEW_HEIGHT,
    };
    let seed = image::imageops::crop_imm(doc.as_ref(), 0, 0, width, VIEW_HEIGHT).to_image();
    let max_y = f64::from(doc.height() - VIEW_HEIGHT);
    let host = Arc::new(SimHost {
        state: ScrollState::default(),
        operation: AtomicBool::new(false),
        screen: screen.clone(),
        doc: doc.clone(),
        width,
        max_y,
        started: Instant::now(),
        script,
        updates: Mutex::default(),
        finished: Mutex::default(),
        output: Mutex::default(),
    });
    let session = new_session(1, seed, rect, screen, None, ExportBackground::White).unwrap();
    session.direction.lock(false);
    install(&host.state, session).unwrap();
    let worker = {
        let host = host.clone();
        std::thread::spawn(move || collect(host.as_ref(), 1, 0, || {}))
    };
    // 滚动结束后停 0.6 秒再点“完成”。
    let finish_at = host.started + Duration::from_secs_f64(scroll_end + 0.6);
    std::thread::sleep(finish_at.saturating_duration_since(Instant::now()));
    let clicked = Instant::now();
    finish(&host.state, 1, None).unwrap();
    worker.join().unwrap();
    let finished = host.finished.lock().unwrap().expect("未完成输出");
    let output = host.output.lock().unwrap().take().expect("缺少成图");
    // 已提交像素必须与文档逐像素一致（文档自 y=0 开始向下滚动）。
    let mut wrong = 0u64;
    for (x, y, pixel) in output.enumerate_pixels() {
        if *pixel != *doc.get_pixel(x, y) {
            wrong += 1;
        }
    }
    let expected = host.position(finish_at) + VIEW_HEIGHT;
    // 滚动期间预览滞后：每 10 ms 比较可见底边与最近一次发布的画布底边。
    let updates = host.updates.lock().unwrap().clone();
    let (mut lag_sum, mut lag_max, mut lag_n) = (0.0, 0.0f64, 0.0);
    let mut longest_stall = 0.0f64;
    let mut last_growth = 0.0;
    let mut published = VIEW_HEIGHT;
    let mut index = 0;
    let mut t = 0.0;
    while t <= scroll_end * 1000.0 {
        while index < updates.len() && updates[index].0 <= t {
            if updates[index].1 > published {
                published = updates[index].1;
                last_growth = updates[index].0;
            }
            index += 1;
        }
        let visible = host.position(host.started + Duration::from_secs_f64(t / 1000.0)) + VIEW_HEIGHT;
        if visible > published {
            let lag = f64::from(visible - published);
            lag_sum += lag;
            lag_max = lag_max.max(lag);
            lag_n += 1.0;
            longest_stall = longest_stall.max(t - last_growth);
        } else {
            last_growth = t;
        }
        t += 10.0;
    }
    let growth_updates = updates.windows(2).filter(|w| w[1].1 > w[0].1).count();
    serde_json::json!({
        "case": name,
        "height": output.height(),
        "expected_height": expected,
        "wrong_pixels": wrong,
        "growth_updates": growth_updates,
        "mean_lag_px": if lag_n > 0.0 { lag_sum / lag_n } else { 0.0 },
        "max_lag_px": lag_max,
        "longest_stall_ms": longest_stall,
        "finish_ms": finished.duration_since(clicked).as_secs_f64() * 1000.0,
    })
}

#[test]
#[ignore = "显式运行端到端滚动模拟（约 20 秒），输出预览跟随与结束耗时"]
fn benchmark_pipeline() {
    let doc = Arc::new(document());
    let cases: [(&str, Script, f64); 4] = [
        ("steady_800", steady(0.3, 800.0, 4.0), 4.3),
        ("steady_1500", steady(0.3, 1500.0, 3.0), 3.3),
        ("wheel_notches", notches(0.3, 0.12, 30, 0.15), 0.3 + 0.12 * 30.0),
        ("notch_pauses", notches(0.3, 0.45, 10, 0.15), 0.3 + 0.45 * 10.0),
    ];
    for (name, script, end) in cases {
        let result = run(name, doc.clone(), script, end);
        println!("BENCH {result}");
        assert_eq!(result["wrong_pixels"], 0, "{name} 写入了错误像素");
    }
}

/// 每轮固定开销：三次来源屏幕复查与取帧函数创建（各含一次显示器枚举）。
#[test]
#[ignore = "需要真实桌面，测量每轮采样的固定开销"]
fn round_overhead_on_desktop() {
    let first = xcap::Monitor::all().unwrap().into_iter().next().expect("需要显示器");
    let screen = crate::scroll::screen_at(first.x().unwrap(), first.y().unwrap()).unwrap();
    let rect = Rect { x: 0, y: 0, width: 900, height: 600 };
    for _ in 0..5 {
        let start = Instant::now();
        for _ in 0..3 {
            crate::scroll::screen_at(screen.x, screen.y).unwrap();
        }
        let screens = start.elapsed().as_secs_f64() * 1000.0;
        let start = Instant::now();
        let mut grab = capture::native_grabber(&screen, rect, screen.pixels()).unwrap();
        let create = start.elapsed().as_secs_f64() * 1000.0;
        let start = Instant::now();
        let grabbed = grab().is_ok();
        let first_grab = start.elapsed().as_secs_f64() * 1000.0;
        println!("BENCH {}", serde_json::json!({"case":"round_overhead","screen_checks_ms":screens,"grabber_ms":create,"grab_ms":first_grab,"grab_ok":grabbed}));
    }
}

