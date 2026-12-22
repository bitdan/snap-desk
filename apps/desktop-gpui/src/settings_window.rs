//! 设置窗口。
//!
//! 托盘“打开 Snap Desk”打开。左侧导航分三组：工具（截图、录屏、贴图、剪贴板）、设置（通用、快捷键、
//! 识别与翻译）、支持（日志、关于），见 [`GROUPS`]。每个控件修改后立即
//! 经 [`crate::shell::update_settings`] 写盘（先重读磁盘再只改对应字段，快捷键注册与写盘为一笔事务）；
//! 文本框停顿 500 ms 后保存，内容无效时只显示原因、不写盘。
//!
//! 快捷键录入：点击按键框后注销全部全局快捷键（否则组合会被系统热键吞掉），按下组合即预览，
//! 全部按键松开后保存；Esc 取消，Backspace/Delete 禁用该动作；窗口失焦也会取消并恢复全局快捷键。
//!
//! 截图、录屏的默认保存目录统一在通用页“文件与存储”中更改或恢复默认（目录记录文件与旧版相同）。
//! 通用页：开机自启（core `autostart`，与旧版同一登录项）、配置导出/导入（core `settings::backup`，
//! 导入事务见 `shell::import_backup`）。
use gpui_kit::{
    component::{
        Icon, Sizable,
        input::{Input, InputEvent, InputState},
    },
    *,
};
use snap_core::{
    pins::PinShadow,
    settings::{ExportFormat, Language, Settings, ShortcutAction, Theme},
};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// 设置窗口配色（见 `theme::desk`），随主题变化。
mod col {
    fn d() -> &'static crate::theme::DeskPalette {
        crate::theme::desk()
    }
    /// 卡片、输入框底色。
    pub fn surface() -> u32 {
        d().surface
    }
    /// 内容区底色。
    pub fn page_bg() -> u32 {
        d().bg
    }
    pub fn border() -> u32 {
        d().border
    }
    /// 控件细线框。
    pub fn line() -> u32 {
        d().line
    }
    /// 卡片内行分隔线。
    pub fn sep() -> u32 {
        d().sep
    }
    pub fn text() -> u32 {
        d().text
    }
    pub fn muted() -> u32 {
        d().muted
    }
    pub fn accent() -> u32 {
        d().accent
    }
    /// 强调色文字（深色主题下更亮）。
    pub fn accent_fg() -> u32 {
        d().accent_fg
    }
    pub fn danger() -> u32 {
        d().danger
    }
    pub fn accent_soft() -> u32 {
        d().soft
    }
    pub fn nav() -> u32 {
        d().nav
    }
    pub fn hover() -> u32 {
        d().hover
    }
    pub fn hover_nav() -> u32 {
        d().hover_nav
    }
    pub fn success() -> u32 {
        d().success
    }
    pub fn notice() -> u32 {
        d().notice
    }
    pub fn notice_error() -> u32 {
        d().notice_error
    }
}
/// 设置窗口用到的 Lucide 图标（ISC，见 assets/icons/LICENSE-LUCIDE）。
mod icons {
    macro_rules! icon {
        ($name:ident, $file:literal) => {
            pub const $name: &[u8] = include_bytes!(concat!("../assets/icons/", $file, ".svg"));
        };
    }
    icon!(SCAN, "scan");
    icon!(SEARCH, "search");
    icon!(CAMERA, "camera");
    icon!(VIDEO, "video");
    icon!(PIN, "pin");
    icon!(CLIPBOARD, "clipboard-list");
    icon!(SETTINGS, "settings");
    icon!(KEYBOARD, "keyboard");
    icon!(LANGUAGES, "languages");
    icon!(LOGS, "file-text");
    icon!(INFO, "info");
    icon!(CHEVRON, "chevron-down");
    icon!(CHECK, "check");
    icon!(X, "x");
    icon!(MINUS, "minus");
    icon!(SQUARE, "square");
    icon!(RESTORE, "copy");
}

/// 文本框停顿多久后保存。
const DEBOUNCE: Duration = Duration::from_millis(500);

#[derive(Default)]
struct SettingsState {
    window: Option<AnyWindowHandle>,
}
impl Global for SettingsState {}

/// 打开（或激活已打开的）设置窗口。
pub fn open(cx: &mut App) {
    if let Some(handle) = cx.try_global::<SettingsState>().and_then(|s| s.window) {
        if handle
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
        {
            return;
        }
    }
    let settings = crate::shell::settings(cx);
    let title = snap_core::i18n::for_language(&settings.appearance.language, "设置").to_owned();
    // 820×580，最小 680×500。
    let size = size(px(820.0), px(580.0));
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size, cx))),
        // 自绘标题栏：左上角放应用图标与名称，右侧为系统窗口按钮（gpui-component TitleBar）。
        titlebar: Some(TitlebarOptions {
            title: Some(title.into()),
            ..gpui_kit::component::TitleBar::title_bar_options()
        }),
        app_owns_titlebar_drag: true,
        focus: true,
        show: true,
        kind: WindowKind::Normal,
        is_resizable: true,
        window_min_size: Some(gpui_kit::size(px(680.0), px(500.0))),
        ..Default::default()
    };
    match cx.open_window(options, |window, cx| {
        cx.new(|cx| SettingsView::new(&settings, window, cx))
    }) {
        Ok(handle) => {
            cx.default_global::<SettingsState>().window = Some(handle.into());
            log::info!("event=gpui.settings_opened");
        }
        Err(error) => crate::logging::event("gpui.settings_open_failed").message(&error).error(),
    }
}

/// 打开设置并切到“通用”页（macOS 系统权限卡片所在页），供截图缺少授权时引导用户。
#[cfg(target_os = "macos")]
pub fn open_permissions(cx: &mut App) {
    open_page(cx, Page::General);
}

/// 打开并切到“剪贴板”页（暂存架开关所在）。
pub fn open_shelf(cx: &mut App) {
    open_page(cx, Page::Clipboard);
}

fn open_page(cx: &mut App, page: Page) {
    open(cx);
    let handle = cx
        .try_global::<SettingsState>()
        .and_then(|s| s.window)
        .and_then(|w| w.downcast::<SettingsView>());
    if let Some(handle) = handle {
        let _ = handle.update(cx, |view, _, cx| {
            view.page = page;
            cx.notify();
        });
    }
}

#[path = "settings_about.rs"]
mod about_page;
#[path = "settings_logs.rs"]
mod logs_page;
#[path = "settings_probe.rs"]
pub(crate) mod probe;
#[path = "settings_recognition.rs"]
mod recognition_page;
#[path = "settings_resources.rs"]
mod resources_page;
#[path = "settings_capture.rs"]
mod capture_page;
#[path = "settings_recording.rs"]
mod recording_page;
#[path = "settings_pins_clipboard.rs"]
mod pins_clipboard_page;
#[path = "settings_general.rs"]
mod general_page;
#[path = "settings_shortcuts.rs"]
mod shortcuts_page;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Capture,
    Recording,
    Pins,
    Clipboard,
    General,
    Shortcuts,
    Recognition,
    Logs,
    About,
}

/// 导航分组：名称与页面；关键词让搜索也能命中页面内的设置项。
const GROUPS: [(&str, &[Page]); 3] = [
    (
        "工具",
        &[Page::Capture, Page::Recording, Page::Pins, Page::Clipboard],
    ),
    ("设置", &[Page::General, Page::Shortcuts, Page::Recognition]),
    ("支持", &[Page::Logs, Page::About]),
];

impl Page {
    fn icon(self) -> &'static [u8] {
        match self {
            Page::Capture => icons::CAMERA,
            Page::Recording => icons::VIDEO,
            Page::Pins => icons::PIN,
            Page::Clipboard => icons::CLIPBOARD,
            Page::General => icons::SETTINGS,
            Page::Shortcuts => icons::KEYBOARD,
            Page::Recognition => icons::LANGUAGES,
            Page::Logs => icons::LOGS,
            Page::About => icons::INFO,
        }
    }

    fn keywords(self) -> &'static str {
        match self {
            Page::Capture => "区域 延时 光标 吸附 保存 格式 文件名 capture screenshot delay format",
            Page::Recording => "mp4 gif 帧率 画质 码率 编码 倒计时 键鼠 特效 record video fps",
            Page::Pins => "阴影 边框 圆角 外观 历史 恢复 pin shadow border history restore",
            Page::Clipboard => "历史 记录 清理 粘贴 排除 暂存架 clipboard history shelf",
            Page::General => {
                "外观 主题 深色 语言 开机 自启 字体 目录 导入 导出 配置 备份 网络 代理 proxy network theme language startup font directory import export"
            }
            Page::Shortcuts => "按键 冲突 检测 shortcut hotkey",
            Page::Recognition => {
                "ocr 文字识别 翻译 服务 模型 语言包 密钥 deepl azure microsoft openai deepseek groq paddle translate service"
            }
            Page::Logs => "记录级别 诊断 排错 logs diagnostics",
            Page::About => "版本 更新 测试版 引导 帮助 许可 about help update version",
        }
    }

    /// 搜索：名称（含译文）或关键词包含查询（不区分大小写）。
    fn matches(self, query: &str, label: &str) -> bool {
        let query = query.trim().to_lowercase();
        query.is_empty()
            || self.label().to_lowercase().contains(&query)
            || label.to_lowercase().contains(&query)
            || self.keywords().to_lowercase().contains(&query)
    }

    const ALL: [Page; 9] = [
        Page::Capture,
        Page::Recording,
        Page::Pins,
        Page::Clipboard,
        Page::General,
        Page::Shortcuts,
        Page::Recognition,
        Page::Logs,
        Page::About,
    ];
    fn label(self) -> &'static str {
        match self {
            Page::Capture => "截图",
            Page::Recording => "录屏",
            Page::Pins => "贴图",
            Page::Clipboard => "剪贴板",
            Page::General => "通用",
            Page::Shortcuts => "快捷键",
            Page::Recognition => "识别与翻译",
            Page::Logs => "日志",
            Page::About => "关于与帮助",
        }
    }
}

/// 数字设置项（输入框：回车或离开输入框时保存，超出范围按上下限修正）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Number {
    ClipItems,
    ClipStorage,
    ClipDays,
    Timeout,
    JpegQuality,
    PinRadius,
    CaptureHistory,
}

impl Number {
    const ALL: [Number; 7] = [
        Number::ClipItems,
        Number::ClipStorage,
        Number::ClipDays,
        Number::Timeout,
        Number::JpegQuality,
        Number::PinRadius,
        Number::CaptureHistory,
    ];
    fn range(self) -> (u32, u32) {
        match self {
            Number::ClipItems => (100, 5000),
            Number::ClipStorage => (50, 2048),
            Number::ClipDays => (0, 3650),
            Number::Timeout => (5, 120),
            Number::JpegQuality => (1, 100),
            Number::PinRadius => (0, 24),
            Number::CaptureHistory => (
                *snap_core::settings::SCREENSHOT_HISTORY_LIMITS.start(),
                *snap_core::settings::SCREENSHOT_HISTORY_LIMITS.end(),
            ),
        }
    }
    fn suffix(self) -> &'static str {
        match self {
            Number::ClipStorage => "MiB",
            Number::ClipDays => "天",
            Number::Timeout => "秒",
            Number::PinRadius => "px",
            Number::CaptureHistory => "张",
            _ => "",
        }
    }
    fn get(self, s: &Settings) -> u32 {
        match self {
            Number::ClipItems => s.clipboard.max_items,
            Number::ClipStorage => s.clipboard.max_storage_mb,
            Number::ClipDays => s.clipboard.retain_days,
            Number::Timeout => s.ai.timeout_seconds as u32,
            Number::JpegQuality => u32::from(s.export.jpeg_quality),
            Number::PinRadius => u32::from(s.pin_appearance.corner_radius),
            Number::CaptureHistory => s.screenshot_history_limit,
        }
    }
    fn set(self, s: &mut Settings, value: u32) {
        match self {
            Number::ClipItems => s.clipboard.max_items = value,
            Number::ClipStorage => s.clipboard.max_storage_mb = value,
            Number::ClipDays => s.clipboard.retain_days = value,
            Number::Timeout => s.ai.timeout_seconds = u64::from(value),
            Number::JpegQuality => s.export.jpeg_quality = value as u8,
            Number::PinRadius => s.pin_appearance.corner_radius = value as u8,
            Number::CaptureHistory => s.screenshot_history_limit = value,
        }
    }
}

/// 防抖保存的文本字段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    CapturePrefix,
    RecordingPrefix,
    ExcludedApps,
    UpdateMirror,
    NetworkProxy,
}

impl Field {
    fn apply(self, settings: &mut Settings, value: &str) {
        match self {
            Field::CapturePrefix => settings.export.filename_prefix = value.to_owned(),
            Field::RecordingPrefix => settings.recording_export.filename_prefix = value.to_owned(),
            Field::ExcludedApps => settings.clipboard.excluded_apps = excluded_apps(value),
            Field::UpdateMirror => settings.update_network.mirror = value.trim().to_owned(),
            Field::NetworkProxy => settings.update_network.proxy = value.trim().to_owned(),
        }
    }
}

/// 排除应用：逗号、分号或换行分隔，去掉首尾空白与空项。
fn excluded_apps(value: &str) -> Vec<String> {
    value
        .split([',', ';', '\n', '，', '；'])
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

/// 正在录入的快捷键。
struct Capture {
    action: ShortcutAction,
    /// 已按下的有效组合（等全部松开再保存）。
    candidate: Option<String>,
    preview: String,
}

struct SettingsView {
    page: Page,
    /// 侧栏搜索框与当前打开的下拉选择。
    nav_search: Entity<InputState>,
    open_select: Option<&'static str>,
    /// 识别与翻译页的页签（0 文字识别、1 翻译、2 服务管理）。
    recognition_tab: usize,
    _nav_search: Subscription,
    focus: FocusHandle,
    capture_prefix: Entity<InputState>,
    recording_prefix: Entity<InputState>,
    excluded: Entity<InputState>,
    update_mirror: Entity<InputState>,
    /// 数字设置项的输入框。
    numbers: Vec<(Number, Entity<InputState>)>,
    /// 下次渲染时把未聚焦的数字输入框同步为设置中的值（保存、修正或外部改动后）。
    sync_numbers: bool,
    network_proxy: Entity<InputState>,
    /// 关于页的检查更新结果。
    /// 识别与翻译页：后台读取的语言与密钥状态、正在编辑的服务。
    recognition: recognition_page::RecognitionState,
    service_editor: Option<recognition_page::ServiceEditor>,
    /// 服务管理页：展开管理区的本地引擎（0 PaddleOCR、1 系统 OCR、2 WeChat OCR）。
    managing_local: Option<usize>,
    /// 服务管理页：“添加服务”预设面板是否展开。
    service_picker: bool,
    /// 录屏页在录屏进行中每秒刷新一次（阶段由录屏线程推进）。
    recording_poll: bool,
    /// 资源状态、下载中标记与进度（识别页、通用页共用）。
    resources: Option<snap_core::resources::Status>,
    resource_busy: bool,
    resource_progress: resources_page::Progress,
    /// 快捷键兼容测试。
    probe: probe::Probe,
    /// 每次文本修改加一；防抖任务只保存最新一次。
    generation: u64,
    capture: Option<Capture>,
    error: Option<String>,
    /// 最近一次保存成功（显示“已自动保存”）。
    saved: bool,
    /// 系统登录项状态；None 为尚未读取或读取失败。
    autostart: Option<bool>,
    /// 导出配置时包含服务密钥（明文）。
    include_secrets: bool,
    /// 配置导入、导出进行中。
    transferring: bool,
    /// 操作成功提示（导出/导入完成）。
    notice: Option<String>,
    /// 导入后文本框需要按新设置重填（需要窗口，在渲染时执行）。
    reload_inputs: bool,
    /// 日志页的最近一次读取结果与筛选。
    logs: Option<logs_page::LogsView>,
    logs_loading: bool,
    log_filter: Option<snap_core::diagnostics::logs::Level>,
    /// 日志页：模块筛选、搜索框与自动刷新。
    log_module: Option<snap_core::diagnostics::logs::Module>,
    log_search: Entity<InputState>,
    log_live: bool,
    _subscriptions: Vec<Subscription>,
}

impl SettingsView {
    fn new(settings: &Settings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_placeholder =
            snap_core::i18n::for_language(&settings.appearance.language, "搜索").to_owned();
        let nav_search = cx.new(|cx| InputState::new(window, cx).placeholder(search_placeholder));
        let search_changed =
            cx.subscribe(&nav_search, |_: &mut Self, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            });
        let input = |value: String, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).default_value(value))
        };
        let capture_prefix = input(settings.export.filename_prefix.clone(), window, cx);
        let recording_prefix = input(
            settings.recording_export.filename_prefix.clone(),
            window,
            cx,
        );
        let placeholder = |key: &str| snap_core::i18n::for_language(&settings.appearance.language, key).to_owned();
        // 设置行不写说明小字，填写格式放进占位文字。
        let excluded_hint = placeholder("程序文件名，逗号分隔");
        let excluded = cx.new(|cx| {
            InputState::new(window, cx).placeholder(excluded_hint).default_value(settings.clipboard.excluded_apps.join(", "))
        });
        let (mirror_hint, proxy_hint) = (placeholder("可选，如 https://mirror.example/"), placeholder("可选，如 http://127.0.0.1:7890"));
        let update_mirror = cx.new(|cx| {
            InputState::new(window, cx).placeholder(mirror_hint).default_value(settings.update_network.mirror.clone())
        });
        let network_proxy = cx.new(|cx| {
            InputState::new(window, cx).placeholder(proxy_hint).default_value(settings.update_network.proxy.clone())
        });
        let log_search = {
            let placeholder = snap_core::i18n::for_language(&settings.appearance.language, "搜索事件名、错误码").to_owned();
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let mut subscriptions = Vec::new();
        subscriptions.push(cx.observe_global::<crate::pins::HistoryList>(|_, cx| cx.notify()));
        let numbers: Vec<(Number, Entity<InputState>)> = Number::ALL
            .into_iter()
            .map(|number| {
                let value = number.get(settings).to_string();
                (number, cx.new(|cx| InputState::new(window, cx).default_value(value)))
            })
            .collect();
        for (number, state) in &numbers {
            let number = *number;
            subscriptions.push(cx.subscribe(state, move |view: &mut Self, state, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                    let text = state.read(cx).value().trim().to_string();
                    view.commit_number(number, &text, cx);
                }
            }));
        }
        subscriptions.push(cx.subscribe(&log_search, |_: &mut Self, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        }));
        for (state, field) in [
            (&capture_prefix, Field::CapturePrefix),
            (&recording_prefix, Field::RecordingPrefix),
            (&excluded, Field::ExcludedApps),
            (&update_mirror, Field::UpdateMirror),
            (&network_proxy, Field::NetworkProxy),
        ] {
            subscriptions.push(cx.subscribe(
                state,
                move |view: &mut Self, state, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        let value = state.read(cx).value().to_string();
                        view.schedule(field, value, cx);
                    }
                },
            ));
        }
        // 窗口失焦时取消快捷键录入，恢复全局快捷键。
        subscriptions.push(
            cx.observe_window_activation(window, |view: &mut Self, window, cx| {
                if !window.is_window_active() && view.capture.is_some() {
                    view.end_capture(None, cx);
                }
            }),
        );
        Self {
            page: Page::Capture,
            focus: cx.focus_handle(),
            capture_prefix,
            recording_prefix,
            excluded,
            update_mirror,
            numbers,
            sync_numbers: false,
            network_proxy,
            recognition: Default::default(),
            service_editor: None,
            managing_local: None,
            service_picker: false,
            recording_poll: false,
            resources: None,
            resource_busy: false,
            resource_progress: Default::default(),
            probe: Default::default(),
            nav_search,
            open_select: None,
            recognition_tab: 0,
            _nav_search: search_changed,
            generation: 0,
            capture: None,
            error: None,
            saved: false,
            autostart: None,
            include_secrets: false,
            transferring: false,
            notice: None,
            reload_inputs: false,
            logs: None,
            logs_loading: false,
            log_filter: None,
            log_module: None,
            log_search,
            log_live: false,
            _subscriptions: subscriptions,
        }
        .with_autostart(cx)
    }

    /// 后台读取登录项状态。
    fn with_autostart(self, cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let state = cx
                .background_executor()
                .spawn(async { snap_core::autostart::enabled() })
                .await;
            let _ = this.update(cx, |view, cx| {
                match state {
                    Ok(on) => view.autostart = Some(on),
                    Err(error) => view.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        self
    }

    fn set_autostart(&mut self, on: bool, cx: &mut Context<Self>) {
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = cx
                .background_executor()
                .spawn(async move { snap_core::autostart::set(on) })
                .await;
            let fresh = cx
                .background_executor()
                .spawn(async { snap_core::autostart::enabled() })
                .await;
            let _ = this.update(cx, |view, cx| {
                // 写入失败也可能已部分生效，以重新查询的状态为准。
                view.autostart = fresh.ok();
                match result {
                    Ok(_) => {
                        view.error = None;
                        view.saved = true;
                    }
                    Err(error) => view.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 导出完整配置（可选包含服务密钥）。
    fn export_config(&mut self, cx: &mut Context<Self>) {
        if self.transferring {
            return;
        }
        self.transferring = true;
        self.notice = None;
        let settings = crate::shell::settings(cx);
        let include = self.include_secrets;
        let active = crate::shell::active_config_files(cx);
        let title =
            snap_core::i18n::for_language(&settings.appearance.language, "导出配置").to_owned();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = async {
                let remember = settings.recording_export.remember_directory;
                let document = cx
                    .background_executor()
                    .spawn(async move {
                        let directories = snap_core::settings::backup::Directories {
                            captures: snap_core::export::directory_record()
                                .and_then(|record| snap_core::export::read_directory(&record)),
                            recordings: match crate::shell::recording_record() {
                                Some(record) => snap_core::recording::output::configured_directory(
                                    &record, remember,
                                )?,
                                None => None,
                            },
                        };
                        snap_core::settings::backup::export_document(settings, directories, include)
                    })
                    .await?;
                let hidden = cx.update(|cx| crate::pins::hide_pins(cx, None));
                let picked = rfd::AsyncFileDialog::new()
                    .set_title(title)
                    .set_file_name("snap-desk-settings.json")
                    .add_filter("JSON", &["json"])
                    .save_file()
                    .await;
                cx.update(|cx| crate::pins::show_pins(cx, hidden));
                let Some(file) = picked else {
                    return Ok(false);
                };
                let destination = file.path().to_path_buf();
                cx.background_executor()
                    .spawn(async move {
                        snap_core::settings::backup::guard_destination(&destination, &active)?;
                        snap_core::settings::backup::write_bytes(&destination, &document)
                    })
                    .await?;
                Ok::<_, String>(true)
            }
            .await;
            let _ = this.update(cx, |view, cx| {
                view.transferring = false;
                match result {
                    Ok(true) => {
                        view.error = None;
                        view.notice = Some("已导出配置。".into());
                    }
                    Ok(false) => {}
                    Err(error) => view.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 导入完整配置：校验后作为一笔事务替换设置与目录记录，失败时原样恢复。
    fn import_config(&mut self, cx: &mut Context<Self>) {
        if self.transferring || self.capture.is_some() {
            return;
        }
        self.transferring = true;
        self.notice = None;
        let language = crate::shell::settings(cx).appearance.language;
        let title = snap_core::i18n::for_language(&language, "导入配置").to_owned();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let hidden = cx.update(|cx| crate::pins::hide_pins(cx, None));
            let picked = rfd::AsyncFileDialog::new()
                .set_title(title)
                .add_filter("JSON", &["json"])
                .pick_file()
                .await;
            cx.update(|cx| crate::pins::show_pins(cx, hidden));
            let result = match picked {
                None => Ok(None),
                Some(file) => {
                    let path = file.path().to_path_buf();
                    let parsed = cx
                        .background_executor()
                        .spawn(async move {
                            snap_core::settings::backup::parse(
                                &snap_core::settings::backup::read_bounded(&path)?,
                            )
                        })
                        .await;
                    match parsed {
                        Ok(backup) => cx
                            .update(|cx| crate::shell::import_backup(cx, backup))
                            .map(Some),
                        Err(error) => Err(error),
                    }
                }
            };
            let _ = this.update(cx, |view, cx| {
                view.transferring = false;
                match result {
                    Ok(Some(_)) => {
                        view.error = None;
                        view.notice = Some("已导入配置。".into());
                        view.reload_inputs = true;
                    }
                    Ok(None) => {}
                    // 导入本身成功但密钥写回失败时，设置已更新，同样重填文本框。
                    Err(error) => {
                        view.reload_inputs = true;
                        view.error = Some(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn language(cx: &App) -> Language {
        crate::shell::settings(cx).appearance.language
    }

    /// 修改并保存；失败时显示原因（设置保持原状）。
    fn change(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Settings)) {
        match crate::shell::update_settings(cx, change) {
            Ok(_) => {
                self.error = None;
                self.saved = true;
            }
            Err(error) => {
                crate::logging::event("gpui.settings_rejected").message(&error).warn();
                self.error = Some(error);
                self.saved = false;
            }
        }
        cx.notify();
    }

    fn schedule(&mut self, field: Field, value: String, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            cx.background_executor().timer(DEBOUNCE).await;
            let _ = this.update(cx, |view, cx| {
                if view.generation == generation {
                    view.change(cx, |s| field.apply(s, &value));
                }
            });
        })
        .detach();
    }

    fn begin_capture(
        &mut self,
        action: ShortcutAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.capture.is_some() {
            self.end_capture(None, cx);
        }
        crate::shell::suspend_shortcuts(cx, true);
        self.capture = Some(Capture {
            action,
            candidate: None,
            preview: String::new(),
        });
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// 结束录入：先恢复全局快捷键，再保存新组合（`Some("")` 为禁用）。
    fn end_capture(&mut self, value: Option<String>, cx: &mut Context<Self>) {
        let Some(capture) = self.capture.take() else {
            return;
        };
        crate::shell::suspend_shortcuts(cx, false);
        if let Some(value) = value {
            self.change(cx, |s| set_shortcut(s, capture.action, value));
        }
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(capture) = self.capture.as_mut() else {
            // Esc：先收起展开的下拉/预设面板，否则关闭设置窗口。
            let k = &event.keystroke;
            if k.key == "escape" && !event.is_held && !k.modifiers.modified() {
                cx.stop_propagation();
                if self.open_select.take().is_some()
                    || std::mem::take(&mut self.service_picker)
                    || self.service_editor.take().is_some()
                {
                    cx.notify();
                } else {
                    window.remove_window();
                }
            }
            return;
        };
        cx.stop_propagation();
        if event.is_held {
            return;
        }
        match shortcut_from_keystroke(&event.keystroke) {
            KeyResult::Cancel => self.end_capture(None, cx),
            KeyResult::Disable => self.end_capture(Some(String::new()), cx),
            KeyResult::Modifiers(preview) => {
                capture.preview = preview;
                capture.candidate = None;
                cx.notify();
            }
            KeyResult::Unsupported => {
                self.error = Some("不支持此按键，请使用其他按键。".into());
                capture.candidate = None;
                cx.notify();
            }
            KeyResult::Shortcut(value) => {
                // 先按完整设置校验（格式、与其他动作冲突），通过后等松开再保存。
                let mut draft = crate::shell::settings(cx);
                set_shortcut(&mut draft, capture.action, value.clone());
                match draft.validate() {
                    Ok(()) => {
                        self.error = None;
                        capture.preview = value.clone();
                        capture.candidate = Some(value);
                    }
                    Err(error) => {
                        self.error = Some(error);
                        capture.candidate = None;
                    }
                }
                cx.notify();
            }
        }
    }

    /// 组合键全部松开后保存，避免把仍按住的按键当成新的全局触发。
    fn modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let released = !(event.modifiers.control
            || event.modifiers.alt
            || event.modifiers.shift
            || event.modifiers.platform);
        if let Some(value) = self
            .capture
            .as_ref()
            .and_then(|c| c.candidate.clone())
            .filter(|_| released)
        {
            self.end_capture(Some(value), cx);
        }
    }

    fn key_up(&mut self, _: &KeyUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(capture) = self.capture.as_ref() else {
            return;
        };
        cx.stop_propagation();
        // 主键松开且没有修饰键仍按住时保存；仍按住修饰键时等 ModifiersChanged。
        if let Some(value) = capture.candidate.clone() {
            let modifiers = window.modifiers();
            if !(modifiers.control || modifiers.alt || modifiers.shift || modifiers.platform) {
                self.end_capture(Some(value), cx);
            }
        }
    }
}

fn set_shortcut(settings: &mut Settings, action: ShortcutAction, value: String) {
    let keys = &mut settings.shortcuts;
    let slot = match action {
        ShortcutAction::Capture => &mut keys.capture,
        ShortcutAction::Pin => &mut keys.pin,
        ShortcutAction::Record => &mut keys.record,
        ShortcutAction::History => &mut keys.history,
        ShortcutAction::Translate => &mut keys.translate,
        ShortcutAction::Shelf => &mut keys.shelf,
        ShortcutAction::Ocr => &mut keys.ocr,
    };
    *slot = value;
}

#[derive(Debug, PartialEq)]
enum KeyResult {
    Cancel,
    Disable,
    /// 只按下了修饰键：显示已按下的部分。
    Modifiers(String),
    Unsupported,
    Shortcut(String),
}

/// GPUI 按键 → 设置中的快捷键写法（`Ctrl+Alt+Shift+Super+主键`）。
fn shortcut_from_keystroke(keystroke: &Keystroke) -> KeyResult {
    let m = &keystroke.modifiers;
    let modifiers: Vec<&str> = [
        (m.control, "Ctrl"),
        (m.alt, "Alt"),
        (m.shift, "Shift"),
        (m.platform, "Super"),
    ]
    .into_iter()
    .filter_map(|(on, name)| on.then_some(name))
    .collect();
    let key = keystroke.key.as_str();
    if modifiers.is_empty() && key == "escape" {
        return KeyResult::Cancel;
    }
    if modifiers.is_empty() && matches!(key, "backspace" | "delete") {
        return KeyResult::Disable;
    }
    if matches!(
        key,
        "control" | "alt" | "shift" | "platform" | "cmd" | "win" | "super" | "fn" | ""
    ) {
        return KeyResult::Modifiers(modifiers.join(" + "));
    }
    let Some(main) = main_key(key) else {
        return KeyResult::Unsupported;
    };
    let value = modifiers
        .into_iter()
        .chain([main.as_str()])
        .collect::<Vec<_>>()
        .join("+");
    // 最终以 core 的解析为准（与全局快捷键库支持的主键一致）。
    match snap_core::settings::parse_shortcut(&value) {
        Ok(Some(_)) => KeyResult::Shortcut(value),
        _ => KeyResult::Unsupported,
    }
}

fn main_key(key: &str) -> Option<String> {
    let named = match key {
        "space" => "Space",
        "enter" => "Enter",
        "tab" => "Tab",
        "up" => "ArrowUp",
        "down" => "ArrowDown",
        "left" => "ArrowLeft",
        "right" => "ArrowRight",
        "home" => "Home",
        "end" => "End",
        "pageup" => "PageUp",
        "pagedown" => "PageDown",
        "insert" => "Insert",
        "-" => "Minus",
        "=" => "Equal",
        "," => "Comma",
        "." => "Period",
        "/" => "Slash",
        ";" => "Semicolon",
        "'" => "Quote",
        "[" => "BracketLeft",
        "]" => "BracketRight",
        "\\" => "Backslash",
        "`" => "Backquote",
        _ => "",
    };
    if !named.is_empty() {
        return Some(named.to_owned());
    }
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphanumeric() => Some(c.to_ascii_uppercase().to_string()),
        _ if key.len() <= 3
            && key.starts_with('f')
            && key[1..].parse::<u8>().is_ok_and(|n| (1..=24).contains(&n)) =>
        {
            Some(key.to_ascii_uppercase())
        }
        _ => None,
    }
}

/// 快捷键的显示写法（Ctrl + Shift + A）。
fn shortcut_label(value: &str) -> String {
    value.split('+').collect::<Vec<_>>().join(" + ")
}

// ---- 控件 ----

/// 设置行（`.setting-row`）：左侧标签与一行说明，右侧控件；最小高 44，行间细分隔线（最后一行由卡片裁掉）。
fn row(label: String, hint: Option<String>, control: impl IntoElement) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.0))
        .min_h(px(44.0))
        .py(px(7.0))
        .pr(px(12.0))
        .border_b_1()
        .border_color(rgb(col::sep()))
        .text_size(px(13.0))
        .child(
            div()
                .flex()
                .flex_col()
                .justify_center()
                .gap(px(2.0))
                .flex_1()
                .min_w_0()
                .child(div().child(label))
                .children(hint.map(|h| {
                    div()
                        .text_size(px(11.0))
                        .line_height(relative(1.5))
                        .text_color(rgb(col::muted()))
                        .child(h)
                })),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(control),
        )
}

/// 分组卡片（`.settings-card`）：左内边距 12，1px 边框，8 像素圆角；最后一行不画分隔线。
fn card(rows: Vec<Div>) -> Div {
    let count = rows.len();
    div()
        .flex()
        .flex_col()
        .pl(px(12.0))
        .rounded(px(8.0))
        .bg(rgb(col::surface()))
        .border_1()
        .border_color(rgb(col::border()))
        .overflow_hidden()
        .children(rows.into_iter().enumerate().map(move |(index, row)| {
            if index + 1 == count {
                row.border_b_0()
            } else {
                row
            }
        }))
}

/// 分组标题（`.section-heading`）：12 像素灰色粗体。
fn heading(text: String) -> Div {
    div()
        .flex()
        .items_baseline()
        .justify_between()
        .gap(px(8.0))
        .mt(px(20.0))
        .mx(px(4.0))
        .mb(px(6.0))
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(col::muted()))
        .child(text)
}

/// 分组下的说明文字（`.section-note`）。
fn note(text: String) -> Div {
    div()
        .mt(px(6.0))
        .mx(px(4.0))
        .text_size(px(11.0))
        .line_height(relative(1.5))
        .text_color(rgb(col::muted()))
        .child(text)
}

/// 按钮样式（default / outline / ghost / destructive，28 像素高）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ButtonKind {
    Primary,
    Outline,
    Ghost,
}

fn button(
    id: impl Into<ElementId>,
    label: String,
    kind: ButtonKind,
    enabled: bool,
) -> Stateful<Div> {
    let base = div()
        .id(id)
        .h(px(28.0))
        .px(px(12.0))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .rounded(px(6.0))
        .text_size(px(13.0))
        .child(label);
    let base = match kind {
        ButtonKind::Primary => base
            .bg(rgb(col::accent()))
            .text_color(rgb(0xffffff))
            .font_weight(FontWeight::MEDIUM),
        ButtonKind::Outline => base
            .border_1()
            .border_color(rgb(col::line()))
            .bg(rgb(col::surface()))
            .text_color(rgb(col::text())),
        ButtonKind::Ghost => base.text_color(rgb(col::muted())),
    };
    if !enabled {
        return base.opacity(0.45);
    }
    let hover = col::hover();
    let text = col::text();
    base.cursor_pointer().hover(move |s| match kind {
        ButtonKind::Primary => s.opacity(0.9),
        ButtonKind::Ghost => s.bg(rgb(hover)).text_color(rgb(text)),
        _ => s.bg(rgb(hover)),
    })
}

/// 快捷键标签（`.app-shell kbd`）。
fn kbd(text: String) -> Div {
    div()
        .h(px(20.0))
        .min_w(px(20.0))
        .px(px(6.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.0))
        .bg(rgb(col::hover()))
        .text_size(px(11.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(col::text()))
        .child(text)
}

/// 工具页顶部卡片：图标、名称与可选说明、快捷键与操作。
fn hero(
    icon: &'static [u8],
    title: String,
    meta: Option<String>,
    shortcut: Option<String>,
    actions: Vec<AnyElement>,
) -> Div {
    // 允许换行：英文按钮较长或窗口较窄时，按钮整组换到下一行靠右，标题不被挤成逐字竖排。
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(14.0))
        .mt(px(18.0))
        .px(px(16.0))
        .py(px(14.0))
        .rounded(px(10.0))
        .border_1()
        .border_color(rgb(col::border()))
        .bg(rgb(col::surface()))
        .child(
            div()
                .size(px(40.0))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .rounded(px(8.0))
                .bg(rgb(col::accent_soft()))
                .child(
                    Icon::default()
                        .data(icon)
                        .size(px(22.0))
                        .text_color(rgb(col::accent_fg())),
                ),
        )
        .child(
            // 标题区至少按 160 像素参与排版，放不下时由按钮组换行让位。
            div()
                .flex_grow(1.0)
                .flex_basis(px(160.0))
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .children(meta.map(|m| div().text_xs().text_color(rgb(col::muted())).child(m))),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .justify_end()
                .items_center()
                .gap(px(8.0))
                .ml_auto()
                .max_w_full()
                .children(
                    shortcut
                        .filter(|s| !s.is_empty())
                        .map(|s| kbd(shortcut_label(&s))),
                )
                .children(actions),
        )
}

impl SettingsView {
    /// 开关（`.switch-control`，34×20）。
    fn toggle(
        &self,
        id: impl Into<ElementId>,
        on: bool,
        cx: &mut Context<Self>,
        change: impl Fn(&mut Settings, bool) + 'static,
    ) -> Stateful<Div> {
        switch(id, on, false).on_click(
            cx.listener(move |view, _: &ClickEvent, _, cx| view.change(cx, |s| change(s, !on))),
        )
    }

    /// 分段控件（`.segmented-control`）：细线框，选中项淡色强调底。修改写入设置。
    fn segmented<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        current: T,
        options: Vec<(T, String)>,
        cx: &mut Context<Self>,
        change: impl Fn(&mut Settings, T) + Clone + 'static,
    ) -> Div {
        self.segmented_with(id, current, options, cx, move |view, value, cx| {
            let change = change.clone();
            view.change(cx, move |s| change(s, value));
        })
    }

    /// 分段控件本体：选中新值时调用 `pick`。
    fn segmented_with<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        current: T,
        options: Vec<(T, String)>,
        cx: &mut Context<Self>,
        pick: impl Fn(&mut Self, T, &mut Context<Self>) + Clone + 'static,
    ) -> Div {
        self.segmented_core(id, current, options, None, cx, pick)
    }

    /// 分段控件；`unavailable` 中的选项照常显示但置灰、不能点，悬停显示原因。
    pub(super) fn segmented_core<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        current: T,
        options: Vec<(T, String)>,
        unavailable: Option<(T, String)>,
        cx: &mut Context<Self>,
        pick: impl Fn(&mut Self, T, &mut Context<Self>) + Clone + 'static,
    ) -> Div {
        let mut group = div()
            .flex()
            .flex_wrap()
            .p(px(2.0))
            .gap(px(2.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(rgb(col::line()))
            .bg(rgb(col::surface()));
        for (index, (value, label)) in options.into_iter().enumerate() {
            let selected = value == current;
            let pick = pick.clone();
            let text = col::text();
            let mut item = div()
                .id((id, index))
                .min_h(px(22.0))
                .px(px(11.0))
                .flex()
                .items_center()
                .rounded(px(4.0))
                .text_xs()
                .child(label);
            if let Some((_, reason)) = unavailable.as_ref().filter(|(v, _)| *v == value) {
                let reason = reason.clone();
                group = group.child(
                    item.opacity(0.4)
                        .text_color(rgb(col::muted()))
                        .tooltip(move |_, cx| cx.new(|_| crate::annotate::Tooltip(reason.clone().into())).into()),
                );
                continue;
            }
            item = item.cursor_pointer();
            item = if selected {
                item.bg(rgb(col::accent_soft())).text_color(rgb(col::accent_fg()))
            } else {
                item.text_color(rgb(col::muted())).hover(move |s| s.text_color(rgb(text)))
            };
            group = group.child(item.on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                if !selected {
                    pick(view, value, cx);
                }
            })));
        }
        group
    }

    /// 修改录制偏好（与录屏框选选项行共用 recording-preferences.json）。
    fn change_recording(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut snap_core::recording::preferences::Preferences)) {
        let mut preferences = crate::recording::preferences();
        change(&mut preferences);
        crate::recording::save_preferences(&preferences);
        self.error = None;
        self.saved = true;
        cx.notify();
    }

    fn rec_segmented<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        current: T,
        options: Vec<(T, String)>,
        cx: &mut Context<Self>,
        change: impl Fn(&mut snap_core::recording::preferences::Preferences, T) + Clone + 'static,
    ) -> Div {
        self.segmented_with(id, current, options, cx, move |view, value, cx| {
            let change = change.clone();
            view.change_recording(cx, move |p| change(p, value));
        })
    }

    fn rec_toggle(
        &self,
        id: &'static str,
        on: bool,
        cx: &mut Context<Self>,
        change: impl Fn(&mut snap_core::recording::preferences::Preferences, bool) + 'static,
    ) -> Stateful<Div> {
        switch(id, on, false).on_click(cx.listener(move |view, _: &ClickEvent, _, cx| view.change_recording(cx, |p| change(p, !on))))
    }

    /// 下拉选择：细线框触发器 + 浮层列表，选中项强调色。
    fn select<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        current: T,
        options: Vec<(T, String)>,
        cx: &mut Context<Self>,
        change: impl Fn(&mut Settings, T) + Clone + 'static,
    ) -> Div {
        self.select_with(id, current, options, cx, move |view, value, cx| {
            let change = change.clone();
            view.change(cx, move |s| change(s, value));
        })
    }

    /// 下拉选择本体：选中新值时调用 `pick`（可修改视图状态而非设置）。
    fn select_with<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        current: T,
        options: Vec<(T, String)>,
        cx: &mut Context<Self>,
        pick: impl Fn(&mut Self, T, &mut Context<Self>) + Clone + 'static,
    ) -> Div {
        self.select_core(id, current, options, None, cx, pick)
    }

    /// 带图标与连接方式的下拉（识别/翻译引擎）。`decor(value)` 返回 (图标, 连接方式文字)。
    fn select_decorated<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        current: T,
        options: Vec<(T, String)>,
        decor: &dyn Fn(T) -> (Div, Option<String>),
        cx: &mut Context<Self>,
        pick: impl Fn(&mut Self, T, &mut Context<Self>) + Clone + 'static,
    ) -> Div {
        self.select_core(id, current, options, Some(decor), cx, pick)
    }

    fn select_core<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        current: T,
        options: Vec<(T, String)>,
        decor: Option<&dyn Fn(T) -> (Div, Option<String>)>,
        cx: &mut Context<Self>,
        pick: impl Fn(&mut Self, T, &mut Context<Self>) + Clone + 'static,
    ) -> Div {
        let open = self.open_select == Some(id);
        let label = options
            .iter()
            .find(|(v, _)| *v == current)
            .map(|(_, l)| l.clone())
            .unwrap_or_default();
        let trigger = div()
            .id(id)
            .min_w(px(150.0))
            .min_h(px(28.0))
            .px(px(9.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(rgb(if open { col::accent() } else { col::line() }))
            .bg(rgb(col::surface()))
            .text_size(px(13.0))
            .cursor_pointer()
            .hover(|s| s.border_color(rgb(col::muted())));
        let trigger = match decor {
            Some(decor) => {
                let (icon, meta) = decor(current);
                trigger
                    .min_w(px(200.0))
                    .max_w(px(280.0))
                    .gap(px(8.0))
                    .child(icon)
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .children(meta.map(|m| div().flex_none().text_size(px(11.0)).text_color(rgb(col::muted())).child(m)))
            }
            None => trigger.child(div().truncate().child(label)),
        };
        let trigger = trigger
            .child(
                Icon::default()
                    .data(icons::CHEVRON)
                    .size(px(14.0))
                    .text_color(rgb(col::muted())),
            )
            .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                view.open_select = if view.open_select == Some(id) {
                    None
                } else {
                    Some(id)
                };
                cx.notify();
            }));
        let mut container = div().relative().child(trigger);
        if open {
            let mut list = div()
                .id((id, 1000usize))
                .absolute()
                .top(px(32.0))
                .right_0()
                .min_w(px(150.0))
                .p(px(5.0))
                .flex()
                .flex_col()
                .rounded(px(9.0))
                .border_1()
                .border_color(rgb(col::line()))
                .bg(rgb(col::surface()))
                .shadow_lg()
                .occlude();
            for (index, (value, label)) in options.into_iter().enumerate() {
                let selected = value == current;
                let pick = pick.clone();
                let hover = col::hover();
                let mut item = div()
                    .id((id, index))
                    .min_h(px(32.0))
                    .px(px(10.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(20.0))
                    .rounded(px(5.0))
                    .text_size(px(13.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(rgb(hover)));
                item = match decor {
                    Some(decor) => {
                        let (icon, meta) = decor(value);
                        item.min_w(px(260.0))
                            .gap(px(8.0))
                            .child(icon)
                            .child(div().flex_1().min_w_0().truncate().child(label))
                            .children(meta.map(|m| div().flex_none().text_size(px(11.0)).text_color(rgb(col::muted())).child(m)))
                    }
                    None => item.child(label),
                };
                if selected {
                    item = item
                        .bg(rgb(col::accent_soft()))
                        .text_color(rgb(col::accent_fg()))
                        .font_weight(FontWeight::MEDIUM)
                        .child(
                            Icon::default()
                                .data(icons::CHECK)
                                .size(px(14.0))
                                .text_color(rgb(col::accent_fg())),
                        );
                }
                list = list.child(item.on_click(cx.listener(
                    move |view, _: &ClickEvent, _, cx| {
                        view.open_select = None;
                        if !selected {
                            pick(view, value, cx);
                        } else {
                            cx.notify();
                        }
                    },
                )));
            }
            container = container.child(deferred(list).with_priority(1));
        }
        container
    }

    fn shadow_swatches(&self, a: &snap_core::pins::PinAppearance, cx: &mut Context<Self>) -> Div {
        const COLORS: [&str; 8] = ["#3b5bdb", "#18181b", "#71717a", "#ef4444", "#f59e0b", "#22c55e", "#0ea5e9", "#a855f7"];
        let enabled = !matches!(a.shadow, PinShadow::None);
        let mut swatches = div().flex().items_center().gap(px(6.0));
        if !enabled {
            swatches = swatches.opacity(0.45);
        }
        for (index, color) in COLORS.iter().enumerate() {
            let selected = a.shadow_color.eq_ignore_ascii_case(color);
            let value = u32::from_str_radix(&color[1..], 16).unwrap_or(0);
            let mut swatch = div()
                .id(("pin-shadow-color", index))
                .size(px(20.0))
                .rounded_full()
                .bg(rgb(value))
                .border_2()
                .border_color(rgb(if selected { col::accent() } else { col::border() }));
            if enabled {
                swatch = swatch.cursor_pointer().on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                    view.change(cx, |s| s.pin_appearance.shadow_color = (*color).to_owned())
                }));
            }
            swatches = swatches.child(swatch);
        }
        swatches
    }

    /// macOS 系统权限卡片；其他平台为空。状态每次渲染实时查询（系统调用很轻）。
    fn permission_section(&self, t: &dyn Fn(&str) -> String, cx: &mut Context<Self>) -> Vec<AnyElement> {
        #[cfg(target_os = "macos")]
        {
            use snap_core::macos::{self, PrivacyPane};
            let screen = macos::screen_capture_granted();
            let input = macos::input_monitoring_granted();
            let rows = [
                ("录屏与系统录音", screen, PrivacyPane::ScreenCapture),
                ("辅助功能", macos::accessibility_trusted(), PrivacyPane::Accessibility),
                ("输入监控", input, PrivacyPane::InputMonitoring),
            ]
            .into_iter()
            .enumerate()
            .map(|(index, (label, granted, pane))| {
                let status = div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_xs()
                    .text_color(rgb(if granted { col::success() } else { col::muted() }))
                    .children(granted.then(|| Icon::default().data(icons::CHECK).size(px(14.0)).text_color(rgb(col::success()))))
                    .child(t(if granted { "已授权" } else { "未授权" }));
                let control = div().flex().items_center().gap(px(12.0)).child(status).children((!granted).then(|| {
                    button(("permission", index), t("前往授权…"), ButtonKind::Outline, true).on_click(cx.listener(
                        move |view, _: &ClickEvent, _, cx| {
                            // 屏幕录制与输入监控先发系统请求，让应用出现在授权列表里；系统弹窗已处理时不再打开设置。
                            let granted = match pane {
                                PrivacyPane::ScreenCapture => macos::request_screen_capture(),
                                PrivacyPane::InputMonitoring => macos::request_input_monitoring(),
                                _ => false,
                            };
                            let result = if granted { Ok(()) } else { macos::open_privacy_pane(pane) };
                            if result.is_ok() && !matches!(pane, PrivacyPane::Accessibility) {
                                view.notice = Some("在系统设置中允许 Snap Desk 后，请退出并重新打开应用。".into());
                            }
                            view.report(result, cx);
                        },
                    ))
                }));
                row(t(label), None, control)
            })
            .collect();
            let mut elements = vec![heading(t("系统权限")).into_any_element(), card(rows).into_any_element()];
            if !screen {
                elements.push(
                    note(t("已开启仍显示未授权时：在“录屏与系统录音”列表中移除 Snap Desk，重新打开应用后再授权。"))
                        .into_any_element(),
                );
            }
            elements
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (t, cx);
            Vec::new()
        }
    }

    /// 数字输入框 + 单位；保存时机见 [`Self::commit_number`]。
    fn number(&self, number: Number, t: &dyn Fn(&str) -> String) -> Div {
        let state = self.numbers.iter().find(|(n, _)| *n == number).map(|(_, s)| s.clone());
        let suffix = number.suffix();
        div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .children(state.map(|state| self.text_input(&state, 96.0)))
            // 单位栏至少 28 像素，有无单位的输入框右对齐；英文单位较长时撑开而不折行。
            .child(div().min_w(px(28.0)).whitespace_nowrap().text_xs().text_color(rgb(col::muted())).child(if suffix.is_empty() { String::new() } else { t(suffix) }))
    }

    /// 解析并按上下限修正后保存；非数字时恢复为当前值。输入框随后在渲染时同步成保存后的值。
    fn commit_number(&mut self, number: Number, text: &str, cx: &mut Context<Self>) {
        let (min, max) = number.range();
        let current = number.get(&crate::shell::settings(cx));
        let value = text.parse::<u64>().map(|v| v.clamp(u64::from(min), u64::from(max)) as u32).unwrap_or(current);
        if value != current {
            self.change(cx, |s| number.set(s, value));
        }
        self.sync_numbers = true;
        cx.notify();
    }

    fn text_input(&self, state: &Entity<InputState>, width: f32) -> Div {
        div()
            .w(px(width))
            .min_h(px(28.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(rgb(col::line()))
            .bg(rgb(col::surface()))
            .text_size(px(13.0))
            .hover(|s| s.border_color(rgb(col::muted())))
            .child(Input::new(state).appearance(false).small())
    }

    /// 系统文件夹选择器（期间隐藏置顶贴图，避免盖住对话框）。
    fn choose_folder(&mut self, folder: Folder, cx: &mut Context<Self>) {
        let settings = crate::shell::settings(cx);
        let language = settings.appearance.language.clone();
        let title = snap_core::i18n::for_language(
            &language,
            match folder {
                Folder::Captures => "选择截图保存文件夹",
                Folder::Recordings => "选择录屏保存文件夹",
            },
        )
        .to_owned();
        let mut dialog = rfd::AsyncFileDialog::new().set_title(title);
        if let Some(current) = folder.current(&settings).0.filter(|p| p.is_dir()) {
            dialog = dialog.set_directory(current);
        }
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let hidden = cx.update(|cx| crate::pins::hide_pins(cx, None));
            let picked = dialog.pick_folder().await;
            cx.update(|cx| crate::pins::show_pins(cx, hidden));
            let Some(picked) = picked else {
                return;
            };
            let path = picked.path().to_path_buf();
            let _ = this.update(cx, |view, cx| {
                let settings = crate::shell::settings(cx);
                let result = folder.configure(Some(&path), &settings);
                view.report(result, cx);
            });
        })
        .detach();
    }

    fn report(&mut self, result: Result<(), String>, cx: &mut Context<Self>) {
        match result {
            Ok(()) => {
                self.error = None;
                self.saved = true;
            }
            Err(error) => {
                self.error = Some(error);
                self.saved = false;
            }
        }
        cx.notify();
    }

    fn open_button(
        &self,
        id: impl Into<ElementId>,
        label: String,
        path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        button(id, label, ButtonKind::Outline, true).on_click(cx.listener(
            move |view, _: &ClickEvent, _, cx| {
                let result = path
                    .clone()
                    .ok_or_else(|| "目录不可用。".to_owned())
                    .and_then(|p| {
                        std::fs::create_dir_all(&p).map_err(|e| e.to_string())?;
                        snap_core::platform::open_directory(&p)
                    });
                if let Err(error) = result {
                    view.error = Some(error);
                    cx.notify();
                }
            },
        ))
    }
}

/// 开关（`.switch-control`）：34×20，`small` 为顶栏的 28×16；关闭时轨道为细线色。
fn switch(id: impl Into<ElementId>, on: bool, small: bool) -> Stateful<Div> {
    let (w, h, knob) = if small {
        (28.0, 16.0, 12.0)
    } else {
        (34.0, 20.0, 16.0)
    };
    let track = div()
        .id(id)
        .w(px(w))
        .h(px(h))
        .flex_none()
        .flex()
        .items_center()
        .rounded(px(h / 2.0))
        .p(px(2.0))
        .cursor_pointer()
        .bg(rgb(if on { col::accent() } else { col::line() }));
    let track = if on {
        track.justify_end()
    } else {
        track.justify_start()
    };
    track.child(
        div()
            .size(px(knob))
            .rounded_full()
            .bg(rgb(0xffffff))
            .shadow_sm(),
    )
}

const AFTER: [&str; 4] = ["none", "copy", "pin", "save"];

fn after_index(value: &str) -> usize {
    AFTER.iter().position(|v| *v == value).unwrap_or(0)
}

fn shadow_index(value: &PinShadow) -> usize {
    match value {
        PinShadow::Auto => 0,
        PinShadow::Soft => 1,
        PinShadow::None => 2,
    }
}

/// 可更改的默认保存目录。记录文件在配置目录下，与旧版相同。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Folder {
    Captures,
    Recordings,
}

impl Folder {
    /// 当前目录与是否为默认。截图显示快速保存与自动保存实际使用的目录：未选择时为“图片/Snap Desk”
    /// （手动保存的对话框此时仍由系统决定起始位置）。
    fn current(self, s: &Settings) -> (Option<PathBuf>, bool) {
        match self {
            Folder::Captures => {
                let selected = snap_core::export::directory_record().and_then(|record| {
                    snap_core::export::preferred_directory(&record, s.export.remember_directory)
                });
                let is_default = selected.is_none();
                (selected.or_else(|| snap_core::export::save_directory(s.export.remember_directory)), is_default)
            }
            Folder::Recordings => {
                let (Some(record), Some(data)) = (
                    crate::shell::recording_record(),
                    snap_core::paths::local_data_dir(),
                ) else {
                    return (None, true);
                };
                match snap_core::recording::output::resolve(
                    &record,
                    s.recording_export.remember_directory,
                    data.join("recordings"),
                ) {
                    Ok((path, is_default)) => (Some(path), is_default),
                    Err(_) => (None, true),
                }
            }
        }
    }

    /// 设为 `directory`（None 为恢复默认）；目录须可写，失败不改记录。
    fn configure(self, directory: Option<&Path>, s: &Settings) -> Result<(), String> {
        match self {
            Folder::Captures => {
                let record = snap_core::export::directory_record().ok_or("无法定位配置目录。")?;
                snap_core::export::configure_directory_record(&record, directory)
            }
            Folder::Recordings => {
                let record = crate::shell::recording_record().ok_or("无法定位配置目录。")?;
                snap_core::recording::output::configure_directory(
                    &record,
                    directory,
                    s.recording_export.remember_directory,
                )
            }
        }
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // “跟随系统”时系统外观可能已切换；其他窗口在保存设置时统一重绘。
        crate::theme::refresh(cx);
        let settings = crate::shell::settings(cx);
        if std::mem::take(&mut self.sync_numbers) || self.reload_inputs {
            for (number, state) in &self.numbers {
                let value = number.get(&settings).to_string();
                if !state.read(cx).focus_handle(cx).is_focused(window) && state.read(cx).value().trim() != value {
                    state.update(cx, |state, cx| state.set_value(value, window, cx));
                }
            }
        }
        if std::mem::take(&mut self.reload_inputs) {
            // set_value 不触发 Change，不会把重填当成编辑再次保存。
            for (state, value) in [
                (
                    &self.capture_prefix,
                    settings.export.filename_prefix.clone(),
                ),
                (
                    &self.recording_prefix,
                    settings.recording_export.filename_prefix.clone(),
                ),
                (&self.excluded, settings.clipboard.excluded_apps.join(", ")),
                (&self.update_mirror, settings.update_network.mirror.clone()),
                (&self.network_proxy, settings.update_network.proxy.clone()),
            ] {
                state.update(cx, |state, cx| state.set_value(value, window, cx));
            }
        }
        let language = Self::language(cx);
        let words = language.clone();
        let update = crate::updater::view(cx);
        let has_update = update.has_update();
        if self.page == Page::Recording && !self.recording_poll && crate::recording::phase(cx).is_some() {
            self.recording_poll = true;
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let keep = this
                    .update(cx, |view, cx| {
                        cx.notify();
                        let keep = view.page == Page::Recording && crate::recording::phase(cx).is_some();
                        view.recording_poll = keep;
                        keep
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            })
            .detach();
        }
        let t = move |key: &str| snap_core::i18n::for_language(&words, key).to_owned();
        let query = self.nav_search.read(cx).value().to_string();
        let mut nav = div()
            .id("settings-sidebar")
            .w(px(196.0))
            .flex_none()
            .flex()
            .flex_col()
            .pt(px(10.0))
            .px(px(10.0))
            .pb(px(12.0))
            .border_r_1()
            .border_color(rgb(col::border()))
            .bg(rgb(col::nav()))
            .overflow_y_scroll()
            .child(
                div()
                    .h(px(30.0))
                    .mb(px(6.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(rgb(col::line()))
                    .bg(rgb(col::surface()))
                    .text_size(px(13.0))
                    .child(
                        Icon::default()
                            .data(icons::SEARCH)
                            .size(px(14.0))
                            .text_color(rgb(col::muted())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.nav_search).appearance(false).small()),
                    ),
            );
        let mut any = false;
        for (group, pages) in GROUPS {
            let visible: Vec<Page> = pages
                .iter()
                .copied()
                .filter(|p| p.matches(&query, &t(p.label())))
                .collect();
            if visible.is_empty() {
                continue;
            }
            any = true;
            nav = nav.child(
                div()
                    .mt(px(12.0))
                    .mx(px(8.0))
                    .mb(px(4.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(col::muted()))
                    .child(t(group)),
            );
            for page in visible {
                let active = page == self.page;
                let index = Page::ALL.iter().position(|p| *p == page).unwrap_or(0);
                let hover = col::hover_nav();
                let mut item = div()
                    .id(("nav", index))
                    .min_h(px(30.0))
                    .mb(px(1.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .gap(px(9.0))
                    .rounded(px(6.0))
                    .text_size(px(13.0))
                    .cursor_pointer()
                    .child(
                        Icon::default()
                            .data(page.icon())
                            .size(px(16.0))
                            .text_color(rgb(if active {
                                col::accent_fg()
                            } else {
                                col::muted()
                            })),
                    )
                    .child(t(page.label()))
                    // 有新版本时“关于与帮助”带红点。
                    .children((page == Page::About && has_update).then(|| {
                        div().ml_auto().size(px(6.0)).flex_none().rounded_full().bg(rgb(0xdc2626))
                    }));
                item = if active {
                    item.bg(rgb(col::accent_soft()))
                        .text_color(rgb(col::accent_fg()))
                        .font_weight(FontWeight::MEDIUM)
                } else {
                    item.text_color(rgb(col::text()))
                        .hover(move |s| s.bg(rgb(hover)))
                };
                nav = nav.child(
                    item.on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                        if view.capture.is_some() {
                            view.end_capture(None, cx);
                        }
                        view.page = page;
                        view.open_select = None;
                        if page == Page::Logs {
                            view.load_logs(cx);
                        }
                        if page == Page::Recognition {
                            view.load_recognition(cx);
                        }
                        if page == Page::Recognition {
                            view.load_resources(cx);
                        }
                        view.error = None;
                        view.saved = false;
                        view.notice = None;
                        cx.notify();
                    })),
                );
            }
        }
        if !any {
            nav = nav.child(
                div()
                    .m(px(12.0))
                    .text_xs()
                    .text_color(rgb(col::muted()))
                    .child(t("没有匹配的页面")),
            );
        }
        let version = crate::updater::current_version();
        nav = nav.child(
            div()
                .mt_auto()
                .pt(px(12.0))
                .px(px(8.0))
                .flex()
                .items_center()
                .gap(px(6.0))
                .text_size(px(11.0))
                .text_color(rgb(col::muted()))
                .child(
                    div()
                        .size(px(6.0))
                        .flex_none()
                        .rounded_full()
                        .bg(rgb(col::success())),
                )
                .child(format!("v{version}")),
        );
        let body = match self.page {
            Page::Capture => self.capture_page(&settings, &t, cx),
            Page::Recording => self.recording_page(&settings, &t, cx),
            Page::Pins => self.pins_page(&settings, &t, cx),
            Page::Clipboard => self.clipboard_page(&settings, &t, cx),
            Page::General => self.general_page(&settings, &t, cx),
            Page::Shortcuts => self.shortcuts_page(&settings, &t, cx),
            Page::Recognition => self.recognition_page(&settings, &t, window, cx),
            Page::Logs => self.logs_page(&t, cx),
            Page::About => self.about_page(&settings, &t, cx),
        };
        let notice = |text: String, error: bool| {
            div()
                .mt(px(16.0))
                .px(px(14.0))
                .py(px(10.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(rgb(if error { col::danger() } else { col::line() }))
                .bg(rgb(if error {
                    col::notice_error()
                } else {
                    col::notice()
                }))
                .text_xs()
                .line_height(relative(1.6))
                .text_color(rgb(if error { col::danger() } else { col::text() }))
                .child(text)
        };
        let status = match (&self.error, self.saved) {
            (Some(error), _) => Some(notice(
                snap_core::i18n::for_language(&language, error).to_owned(),
                true,
            )),
            (None, _) if self.notice.is_some() => Some(
                div()
                    .mt(px(6.0))
                    .mx(px(4.0))
                    .text_xs()
                    .text_color(rgb(col::success()))
                    .child(t(self.notice.as_deref().unwrap_or_default())),
            ),
            (None, true) => Some(
                div()
                    .mt(px(6.0))
                    .mx(px(4.0))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_xs()
                    .text_color(rgb(col::success()))
                    .child(
                        Icon::default()
                            .data(icons::CHECK)
                            .size(px(14.0))
                            .text_color(rgb(col::success())),
                    )
                    .child(t("已自动保存")),
            ),
            _ => None,
        };
        let shortcuts_on = settings.shortcuts_enabled;
        let unavailable = !crate::shell::unavailable_shortcuts(cx).is_empty();
        let topbar = div()
            .h(px(52.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .px(px(24.0))
            .border_b_1()
            .border_color(rgb(col::border()))
            .text_xs()
            .text_color(rgb(col::muted()))
            .child(
                div()
                    .text_size(px(15.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(col::text()))
                    .child(t(self.page.label())),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    // 更新包已就绪：顶部“重启并更新”一键安装（被截图、录屏等拦下时转到“关于与帮助”显示原因）。
                    // 只发现新版本（后台下载失败）：“有更新”打开更新面板；后台下载中不打扰。
                    .children((update.ready_to_install() && self.page != Page::About).then(|| {
                        about_page::dot_button("update-notice", format!("{} · v{}", t("重启并更新"), update.version.clone().unwrap_or_default()), true)
                            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                crate::updater::install(cx);
                                if crate::updater::view(cx).phase != crate::updater::Phase::Installing {
                                    view.page = Page::About;
                                    view.open_select = None;
                                    cx.notify();
                                }
                            }))
                    }))
                    .children((has_update
                        && self.page != Page::About
                        && matches!(update.phase, crate::updater::Phase::Available | crate::updater::Phase::Error))
                    .then(|| {
                        about_page::dot_button("update-notice", t("有更新"), true)
                            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                view.page = Page::About;
                                view.open_select = None;
                                cx.notify();
                            }))
                    }))
                    .children(
                        unavailable
                            .then(|| div().text_color(rgb(col::danger())).child(t("注册异常"))),
                    )
                    .child(t("全局快捷键"))
                    .child(
                        switch("shortcuts-enabled-top", shortcuts_on, true).on_click(cx.listener(
                            move |view, _: &ClickEvent, _, cx| {
                                view.change(cx, |s| s.shortcuts_enabled = !shortcuts_on)
                            },
                        )),
                    ),
            );
        let dialog = (self.page == Page::Recognition)
            .then(|| self.service_dialog(&settings, &t, cx))
            .flatten();
        div()
            .id("settings")
            .track_focus(&self.focus)
            .relative()
            .children(dialog)
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(col::page_bg()))
            .text_color(rgb(col::text()))
            .text_size(px(13.0))
            .line_height(relative(1.5))
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(Self::key_up))
            .on_modifiers_changed(cx.listener(Self::modifiers_changed))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _: &MouseDownEvent, _, cx| {
                    if view.open_select.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .child(title_bar(window))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(nav)
                    .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(topbar)
                    .child(
                        div()
                            .id("settings-page")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .pt(px(2.0))
                            .px(px(24.0))
                            .pb(px(28.0))
                            .child(
                                div()
                                    .w_full()
                                    .max_w(px(760.0))
                                    .mx_auto()
                                    .children(body)
                                    .children(status),
                            ),
                    ),
                    ),
            )
    }
}

/// 自绘标题栏：左上角应用图标与名称（拖动区域，双击最大化）；右侧最小化、最大化/还原、关闭。
/// Windows 用窗口命中区域交给系统处理（贴边吸附、悬停等行为与系统一致）；macOS 保留系统红绿灯，左侧让出位置。
fn title_bar(window: &Window) -> Div {
    let macos = cfg!(target_os = "macos");
    let control = |id: &'static str, icon: &'static [u8], area: WindowControlArea, close: bool| {
        let (hover_bg, hover_fg) = if close { (0xe81123, 0xffffff) } else { (col::hover(), col::text()) };
        let button = div()
            .id(id)
            .w(px(46.0))
            .h_full()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .text_color(rgb(col::muted()))
            .hover(move |s| s.bg(rgb(hover_bg)).text_color(rgb(hover_fg)))
            .child(Icon::default().data(icon).size(px(14.0)));
        if cfg!(target_os = "linux") {
            button.on_click(move |_, window, _| match area {
                WindowControlArea::Min => window.minimize_window(),
                WindowControlArea::Max => window.zoom_window(),
                _ => window.remove_window(),
            })
        } else {
            button.window_control_area(area)
        }
    };
    let maximized = window.is_maximized();
    let mut bar = div()
        .id("settings-title-bar")
        .h(px(36.0))
        .flex_none()
        .flex()
        .items_center()
        .border_b_1()
        .border_color(rgb(col::border()))
        .bg(rgb(col::nav()))
        .child(
            div()
                .id("settings-title-drag")
                .flex_1()
                .h_full()
                .flex()
                .items_center()
                .gap(px(8.0))
                .pl(px(if macos { 78.0 } else { 14.0 }))
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(col::text()))
                .window_control_area(WindowControlArea::Drag)
                .child(img(app_icon()).size(px(18.0)))
                .child("Snap Desk"),
        );
    if !macos {
        bar = bar
            .child(control("title-min", icons::MINUS, WindowControlArea::Min, false))
            .child(control("title-max", if maximized { icons::RESTORE } else { icons::SQUARE }, WindowControlArea::Max, false))
            .child(control("title-close", icons::X, WindowControlArea::Close, true));
    }
    div().child(bar)
}

/// 应用图标（与托盘、安装包同一张，`resources/icons/32x32.png`）。
fn app_icon() -> std::sync::Arc<Image> {
    static ICON: std::sync::OnceLock<std::sync::Arc<Image>> = std::sync::OnceLock::new();
    ICON.get_or_init(|| {
        std::sync::Arc::new(Image::from_bytes(ImageFormat::Png, include_bytes!("../../../resources/icons/32x32.png").to_vec()))
    })
    .clone()
}

#[cfg(test)]
mod tests {
    use super::{excluded_apps, main_key, shortcut_label};

    #[test]
    fn keys_map_to_settings_names() {
        assert_eq!(main_key("a").as_deref(), Some("A"));
        assert_eq!(main_key("7").as_deref(), Some("7"));
        assert_eq!(main_key("f12").as_deref(), Some("F12"));
        assert_eq!(main_key("space").as_deref(), Some("Space"));
        assert_eq!(main_key("up").as_deref(), Some("ArrowUp"));
        assert_eq!(main_key("f25"), None);
        assert_eq!(main_key("é"), None);
        assert_eq!(shortcut_label("Ctrl+Shift+A"), "Ctrl + Shift + A");
    }

    #[test]
    fn excluded_apps_split_and_trim() {
        assert_eq!(
            excluded_apps(" KeePass.exe, 1Password.exe；\nfoo.exe ,, "),
            ["KeePass.exe", "1Password.exe", "foo.exe"]
        );
        assert!(excluded_apps("  ").is_empty());
    }
}
