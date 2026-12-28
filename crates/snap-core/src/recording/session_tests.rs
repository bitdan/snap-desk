//! 使用可控的 QPC 数值覆盖到期、取消和恢复，不依赖真实等待或窗口环境。
use super::*;

fn session() -> Session {
    Session {
        hide_main_window: true,
        view: RecordingView {
            id: 1,
            revision: 1,
            phase: Phase::Ready,
            seconds: 0.0,
            frames: 0,
            dropped_frames: 0,
            target_fps: 30,
            system_audio: false,
            microphone: false,
            encoding_millis: 0.0,
            stats: stats::RecordingStats::default(),
            target_bitrate: 8_087_040,
            encoder_kind: encoder::EncoderKind::System,
            encoder_fallback: None,
            countdown_remaining: 0,
            message: String::new(),
            path: None,
        },
        timeline: Timeline::default(),
        fps_window: stats::FpsWindow::default(),
        queue: std::sync::Arc::default(),
        countdown_seconds: 3,
        countdown_until: None,
        stop: false,
        cancel: false,
    }
}

#[test]
fn countdown_starts_only_at_deadline_and_does_not_add_video_time() {
    let mut s = session();
    s.begin(100, 3);
    assert_eq!(s.view.phase, Phase::Countdown);
    assert_eq!(s.timeline.project(101), None);
    s.advance_countdown(10_000_100);
    assert_eq!(s.view.countdown_remaining, 2);
    s.advance_countdown(25_000_099);
    assert_eq!(s.view.countdown_remaining, 1);
    // 最后半秒提示先关闭，开始录制时数字已不在屏幕上。
    s.advance_countdown(25_000_100);
    assert_eq!(s.view.countdown_remaining, 0);
    assert_eq!(s.view.phase, Phase::Countdown);
    s.advance_countdown(30_000_099);
    assert_eq!(s.view.phase, Phase::Countdown);
    assert_eq!(s.view.seconds, 0.0);
    s.advance_countdown(30_000_100);
    assert_eq!(s.view.phase, Phase::Recording);
    assert_eq!(s.view.countdown_remaining, 0);
    assert_eq!(s.timeline.project(30_000_100), Some((1, 0)));
}

#[test]
fn stopping_countdown_cancels_and_late_tick_cannot_start_recording() {
    for cancel in [false, true] {
        let mut s = session();
        s.begin(100, 5);
        s.stop_requested(cancel);
        s.stop_requested(cancel);
        s.advance_countdown(60_000_100);
        assert!(s.stop && s.cancel);
        assert_eq!(s.countdown_until, None);
        assert_eq!(s.timeline.project(60_000_100), None);
        assert_eq!(s.view.frames, 0);
        assert_eq!(s.view.seconds, 0.0);
    }
}

#[test]
fn stop_is_visible_immediately_and_cancel_during_encoding_stays_cancelled() {
    let mut s = session();
    s.begin(0, 0);
    let generation = s.timeline.generation;
    s.stop_requested(false);
    let elapsed = s.timeline.elapsed(i64::MAX);
    assert_eq!(s.view.phase, Phase::Encoding);
    assert!(!s.cancel);
    assert_eq!(s.timeline.generation, generation);
    s.stop_requested(true);
    s.stop_requested(false);
    assert!(s.cancel);
    assert_eq!(s.timeline.elapsed(i64::MAX), elapsed);
    assert!(s.view.message.contains("取消"));
}

#[test]
fn resume_has_no_countdown_and_preserves_elapsed_time() {
    let mut s = session();
    s.begin(100, 0);
    s.fps_window.submitted(5_000_000);
    s.view.stats.captured_frames = 12;
    assert_eq!(s.fps_window.fps(10_000_000), 1.0);
    s.timeline.pause(10_000_100);
    s.view.phase = Phase::Paused;
    s.begin(50_000_100, 0);
    assert_eq!(s.view.phase, Phase::Recording);
    assert_eq!(s.countdown_until, None);
    assert_eq!(s.timeline.project(50_000_100), Some((3, 10_000_000)));
    assert_eq!(s.fps_window.fps(10_000_000), 0.0);
    assert_eq!(s.view.stats.captured_frames, 12);
}

/// 假采集器依次返回空取样、真实帧和设备错误，验证统计不会把空取样算成丢帧。
#[test]
fn capture_statistics_count_polls_separately_and_preserve_errors() {
    struct FakeCapture(usize);
    impl capture::CaptureBackend for FakeCapture {
        fn next_frame(&mut self) -> Result<Option<frame::VideoFrame>, String> {
            self.0 += 1;
            match self.0 {
                1 => Ok(None),
                2 => Ok(Some(frame::VideoFrame {
                    source_time: 123,
                    image: frame::BgraImage::new(2, 2),
                })),
                _ => Err("设备丢失".into()),
            }
        }
        fn wait_for_frame(&self, _: Duration) {}
        fn refresh(&mut self) -> Result<(), String> {
            Ok(())
        }
    }
    let state = RecordingState::default();
    *state.0.lock().unwrap() = Some(session());
    let mut backend = FakeCapture(0);
    assert!(measured_capture(&state, 1, &mut backend).unwrap().is_none());
    assert_eq!(
        measured_capture(&state, 1, &mut backend)
            .unwrap()
            .unwrap()
            .source_time,
        123
    );
    assert!(matches!(measured_capture(&state, 1, &mut backend), Err(e) if e == "设备丢失"));
    let guard = state.0.lock().unwrap();
    let view = &guard.as_ref().unwrap().view;
    assert_eq!(view.stats.capture_polls, 3);
    assert_eq!(view.stats.captured_frames, 1);
    assert_eq!(view.stats.capture_copy_bytes, 16);
    assert_eq!(view.dropped_frames, 0);
    assert_eq!(view.frames, 0);
    assert_eq!(view.revision, 4);
}

#[test]
fn audio_backend_reflects_compiled_worker() {
    let summary = diagnostic_summary();
    let expected = if cfg!(target_os = "windows") {
        "wasapi"
    } else if cfg!(target_os = "macos") {
        "screencapturekit+avfoundation"
    } else {
        "pulseaudio"
    };
    assert_eq!(summary["audioBackend"], expected);
    assert_eq!(summary["audioBackendSupported"], true);
    // 未打开设备检测时不能把设备报告成不可用。
    assert_eq!(summary["audioProbed"], false);
    assert!(summary["microphonePermission"].is_string());
}

#[test]
fn control_pauses_resumes_and_closes_completed_sessions() {
    let state = RecordingState::default();
    *state.0.lock().unwrap() = Some(session());
    let mut hidden = None;
    assert_eq!(
        state
            .control(Some(1), RecordingAction::Start, |hide| {
                hidden = Some(hide);
                Ok(())
            })
            .unwrap(),
        ControlOutcome::Started
    );
    assert_eq!(hidden, Some(true));
    // 倒计时 3 秒；暂停只在录制中可用。
    assert!(state
        .control(Some(1), RecordingAction::Pause, |_| Ok(()))
        .is_err());
    assert!(state
        .control(Some(2), RecordingAction::Stop, |_| Ok(()))
        .is_err());
    assert_eq!(
        state
            .control(None, RecordingAction::Stop, |_| Ok(()))
            .unwrap(),
        ControlOutcome::Stopping
    );
    state.0.lock().unwrap().as_mut().unwrap().view.phase = Phase::Cancelled;
    assert!(!state.is_active());
    assert_eq!(state.completed_id(), Some(1));
    assert_eq!(
        state
            .control(Some(1), RecordingAction::Stop, |_| Ok(()))
            .unwrap(),
        ControlOutcome::Unchanged
    );
    assert_eq!(
        state
            .control(Some(1), RecordingAction::Cancel, |_| Ok(()))
            .unwrap(),
        ControlOutcome::Closed
    );
    assert!(state
        .control(Some(1), RecordingAction::Resume, |_| Ok(()))
        .is_err());
}

/// 端到端：不经任何界面外壳，用测试 Host 录制主屏左上角 1.5 秒并发布 MP4。
/// 需要真实桌面与编码器，默认忽略：`cargo test -p snap-core recording_pipeline -- --ignored`。
/// 成品写在临时目录，测试结束即删除。
#[test]
#[ignore]
fn recording_pipeline_publishes_video_without_ui_shell() {
    struct TestHost(RecordingState, crate::settings::RecordingExportSettings);
    impl Host for TestHost {
        fn state(&self) -> &RecordingState {
            &self.0
        }
        fn screen_changed(&self) -> Result<bool, String> {
            Ok(false)
        }
        fn export_settings(&self) -> Result<crate::settings::RecordingExportSettings, String> {
            Ok(self.1.clone())
        }
        fn changed(&self) {}
        fn finished(&self, _: u64, _: &str) {}
    }
    let root = tempfile::tempdir().unwrap();
    let region = crate::capture::Rect { x: 0, y: 0, width: 320, height: 240 };
    let mut config = RecorderConfig::for_region(region);
    config.source = CaptureSource::SelectedMonitor;
    config.fps = 30;
    config.polish = true;
    config.capture_cursor = false;
    #[cfg(windows)]
    let _dpi = crate::capture::PhysicalDpi::enter().unwrap();
    let monitor = xcap::Monitor::all()
        .unwrap()
        .into_iter()
        .find(|m| m.is_primary().unwrap_or(false))
        .unwrap();
    let (x, y) = (monitor.x().unwrap(), monitor.y().unwrap());
    let size = capture::source_dimensions(capture::NativeSource::Monitor { x, y }).unwrap();
    capture::supported().unwrap();
    let (kind, encoding, fallback) = encoder::probe(
        root.path(), 320, 240, 30, config.target_bitrate(), config.target_quality(), config.encoding, config.format, false,
    )
    .unwrap();
    config.encoding = encoding;
    let queue = Arc::new(stats::QueueGauge::default());
    let pool = frame::FramePool::new(QUEUE_CAPACITY + 2);
    let host = Arc::new(TestHost(RecordingState::default(), Default::default()));
    *host.0 .0.lock().unwrap() = Some(Session::prepared(7, &config, kind, fallback, queue.clone()));
    let worker_host = host.clone();
    let directory = root.path().to_owned();
    let worker = std::thread::spawn(move || {
        let backend = capture::prepare(
            &config,
            size,
            capture::NativeSource::Monitor { x, y },
            pool.clone(),
        )
        .unwrap();
        collect(worker_host, 7, config, (x, y), directory, backend, None, queue, pool);
    });
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        host.0.control(Some(7), RecordingAction::Start, |_| Ok(())).unwrap(),
        ControlOutcome::Started
    );
    std::thread::sleep(Duration::from_millis(1500));
    assert!(host.0.request_stop(false));
    // 界面看到终态就决定要不要打开编辑窗口，所以在终态出现的那一刻检查轨道，不等流水线线程结束。
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let view = loop {
        let view = host.0.current().unwrap().unwrap();
        if !view.phase.active() {
            break view;
        }
        assert!(std::time::Instant::now() < deadline, "录屏没有在限时内收尾");
        std::thread::yield_now();
    };
    let tracks_ready = view.path.as_ref().is_some_and(|path| {
        let video = std::path::Path::new(path);
        [sidecar::Kind::Cursor, sidecar::Kind::Input].into_iter().all(|kind| sidecar::read_path(video, kind).exists())
    });
    worker.join().unwrap();
    assert_eq!(view.phase, Phase::Completed, "{}", view.message);
    let path = std::path::PathBuf::from(view.path.unwrap());
    sidecar::remove(&path);
    assert!(tracks_ready, "状态变为已完成时，光标与输入轨道必须已经写好");
    assert!(path.starts_with(root.path()));
    assert!(std::fs::metadata(&path).unwrap().len() > 1000);
    assert!(view.frames > 0);
}
