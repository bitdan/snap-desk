//! 设置窗口“识别与翻译”页。
//!
//! - 文字识别：引擎（本地 PP-OCR、系统 OCR、支持图片识别的在线服务）、系统 OCR 语言、识别后自动复制/合并换行。
//! - 翻译：引擎（支持翻译的在线服务）、目标语言、超时、自动复制译文（截图翻译固定原地覆盖原文，不再提供开关）。
//! - 服务管理：服务列表（能力、地址、密钥状态）、按预设新增、编辑名称/地址/模型/图片能力/密钥、删除。
//!   密钥只写入系统凭据库（core `ai_credentials`，键随服务标识与地址变化），配置里只保存密钥标识。
//!
//! 多密钥的列表、逐个测试与删除在 `settings_keys.rs`；服务商目录与品牌图标在 `settings_services.rs`。
use super::{SettingsView, card, col, heading, row};
use gpui_kit::{
    component::input::{Input, InputState},
    *,
};
use snap_core::{
    recognition::{
        ai_credentials,
        ocr_config::OcrLanguage,
        services::{self, RecognitionService},
    },
    settings::Settings,
};
use std::collections::HashMap;

#[path = "settings_keys.rs"]
mod keys;
#[path = "settings_services.rs"]
mod catalog;

/// 新增服务的预设。
struct Preset {
    /// 预设标识（测试中用于定位失败的预设）。
    #[cfg_attr(not(test), allow(dead_code))]
    id: &'static str,
    name: &'static str,
    protocol: &'static str,
    endpoint: &'static str,
    model: &'static str,
    vision: bool,
}

const PRESETS: [Preset; 8] = [
    Preset {
        id: "deepseek",
        name: "DeepSeek",
        protocol: "openai-compatible",
        endpoint: "https://api.deepseek.com/chat/completions",
        model: "deepseek-flash",
        vision: true,
    },
    Preset {
        id: "groq",
        name: "Groq",
        protocol: "openai-compatible",
        endpoint: "https://api.groq.com/openai/v1/chat/completions",
        model: "openai/gpt-oss-120b",
        vision: false,
    },
    Preset {
        id: "groq-vision",
        name: "Groq Vision",
        protocol: "openai-compatible",
        endpoint: "https://api.groq.com/openai/v1/chat/completions",
        model: "qwen/qwen3.8-27b",
        vision: true,
    },
    Preset {
        id: "ocr-space",
        name: "OCR.space",
        protocol: "ocr-space",
        endpoint: "https://api.ocr.space/parse/image",
        model: "2",
        vision: true,
    },
    Preset {
        id: "paddle-ocr",
        name: "PaddleOCR API",
        protocol: "paddle-ocr",
        endpoint: "https://paddleocr.aistudio-app.com/api/v2/ocr/jobs",
        model: "PP-OCRv6",
        vision: true,
    },
    Preset {
        id: "deepl",
        name: "DeepL API Free",
        protocol: "deepl",
        endpoint: "https://api-free.deepl.com/v2/translate",
        model: "",
        vision: false,
    },
    Preset {
        id: "azure-translator",
        name: "Microsoft Translator",
        protocol: "azure-translator",
        endpoint: "https://api.cognitive.microsofttranslator.com/translate",
        model: "",
        vision: false,
    },
    Preset {
        id: "custom",
        name: "自定义兼容服务",
        protocol: "openai-compatible",
        endpoint: "",
        model: "",
        vision: false,
    },
];

const TARGETS: [(&str, &str); 6] = [
    ("zh-CN", "中文"),
    ("en", "英语"),
    ("ja", "日语"),
    ("ko", "韩语"),
    ("fr", "法语"),
    ("de", "德语"),
];

/// 正在编辑（或新增）的服务。
pub(super) struct ServiceEditor {
    /// 已有服务的标识；None 为新增。
    existing: Option<String>,
    protocol: &'static str,
    vision: bool,
    name: Entity<InputState>,
    endpoint: Entity<InputState>,
    model: Entity<InputState>,
    keys: keys::Keys,
}

/// 页面后台读取的状态：系统 OCR 语言、WeChat OCR 组件与各服务已保存的密钥数。
#[derive(Default)]
pub(super) struct RecognitionState {
    languages: Option<Result<Vec<OcrLanguage>, String>>,
    wechat: Option<snap_core::recognition::wechat_ocr::WechatOcrStatus>,
    credentials: HashMap<String, usize>,
    pub(super) loading: bool,
}

/// 服务能力说明。
fn service_kind(service: &RecognitionService) -> &'static str {
    match service.protocol.as_str() {
        "deepl" | "azure-translator" => "在线翻译",
        "ocr-space" | "paddle-ocr" => "在线 OCR",
        _ if url::Url::parse(&service.endpoint)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .is_some_and(|h| ["localhost", "127.0.0.1", "[::1]"].contains(&h.as_str())) =>
        {
            "本机 AI"
        }
        _ if service.vision => "AI 视觉 / 翻译",
        _ => "AI 翻译",
    }
}

/// 服务商的密钥页面；按协议与地址识别，自定义服务没有。
fn portal(protocol: &str, endpoint: &str) -> Option<&'static str> {
    let host = url::Url::parse(endpoint).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default();
    match protocol {
        "deepl" => Some("https://www.deepl.com/your-account/keys"),
        "azure-translator" => Some("https://portal.azure.com/#create/Microsoft.CognitiveServicesTextTranslation"),
        "ocr-space" => Some("https://ocr.space/ocrapi"),
        "paddle-ocr" => Some("https://aistudio.baidu.com/paddleocr/task"),
        _ if host.ends_with("groq.com") => Some("https://console.groq.com/keys"),
        _ if host.ends_with("deepseek.com") => Some("https://platform.deepseek.com/api_keys"),
        _ => None,
    }
}

/// 新服务标识：时间 + 序号，只含字母数字与连字符。
fn new_id() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("svc-{nanos:x}-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// 删除服务后，引用它的识别/翻译选择回到不依赖服务的状态，保证整份设置仍然合法。
fn remove_service(settings: &mut Settings, id: &str) {
    settings.recognition_services.retain(|s| s.id != id);
    if settings.ocr.provider == "service" && settings.ocr.service_id == id {
        settings.ocr.provider = "local-ppocr".into();
        settings.ocr.service_id.clear();
    }
    // 正在使用的翻译服务被删：换成下一个翻译服务，没有时清空选择（翻译时提示添加服务）。只清空服务标识
    // 会留下旧版“按地址直接配置”的运行时字段，翻译时去找按地址保存的旧密钥，提示缺少 API Key。
    if settings.ai.service_id == id {
        match settings.recognition_services.iter().find(|s| s.supports_translation()).cloned() {
            Some(next) => bind_translation(settings, &next),
            None => clear_translation(settings),
        }
    }
}

/// 翻译引擎指向 `service`，同步运行时使用的协议、地址与模型。
pub(super) fn bind_translation(settings: &mut Settings, service: &RecognitionService) {
    settings.ai.service_id = service.id.clone();
    settings.ai.provider = snap_core::recognition::services::translation_provider(&service.protocol).into();
    settings.ai.endpoint = service.endpoint.clone();
    settings.ai.model = service.model.clone();
}

/// 没有可用的翻译服务：清空选择，翻译时提示先添加服务。
fn clear_translation(settings: &mut Settings) {
    settings.ai.provider = "online-llm".into();
    settings.ai.service_id.clear();
    settings.ai.endpoint.clear();
    settings.ai.model.clear();
}

/// 保存翻译服务时，翻译还没有绑定服务（例如首次添加）就直接用它，免得保存、测试都成功后翻译仍报缺少密钥。
pub(super) fn adopt_translation(settings: &mut Settings, service: &RecognitionService) {
    if service.supports_translation() && settings.ai.service_id.is_empty() {
        bind_translation(settings, service);
    }
}

impl SettingsView {
    /// 后台读取系统 OCR 语言与服务密钥状态。
    pub(super) fn load_recognition(&mut self, cx: &mut Context<Self>) {
        if self.recognition.loading {
            return;
        }
        self.recognition.loading = true;
        cx.notify();
        let services = crate::shell::settings(cx).recognition_services;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let (languages, wechat, credentials) = cx
                .background_executor()
                .spawn(async move {
                    let languages = snap_core::recognition::system_ocr_languages();
                    let wechat = snap_core::recognition::wechat_ocr::status();
                    let credentials = services
                        .iter()
                        .map(|s| {
                            let count = services::secrets(&s.id, &s.endpoint, &s.keys)
                                .map_or(0, |v| v.len());
                            (s.id.clone(), count)
                        })
                        .collect::<HashMap<_, _>>();
                    (languages, wechat, credentials)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.recognition.loading = false;
                view.recognition.languages = Some(languages);
                view.recognition.wechat = Some(wechat);
                view.recognition.credentials = credentials;
                cx.notify();
            });
        })
        .detach();
    }

    fn edit_service(
        &mut self,
        preset: Option<&Preset>,
        existing: Option<&RecognitionService>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let language = crate::shell::settings(cx).appearance.language;
        let input = |value: String, masked: bool, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(value)
                    .masked(masked)
            })
        };
        let (protocol, vision, name, endpoint, model) = match (existing, preset) {
            (Some(s), _) => (
                PRESETS
                    .iter()
                    .find(|p| p.protocol == s.protocol)
                    .map_or("openai-compatible", |p| p.protocol),
                s.vision,
                s.name.clone(),
                s.endpoint.clone(),
                s.model.clone(),
            ),
            (None, Some(p)) => (
                p.protocol,
                p.vision,
                snap_core::i18n::for_language(&language, p.name).to_owned(),
                p.endpoint.to_owned(),
                p.model.to_owned(),
            ),
            (None, None) => return,
        };
        self.service_editor = Some(ServiceEditor {
            existing: existing.map(|s| s.id.clone()),
            protocol,
            vision,
            name: input(name, false, window, cx),
            endpoint: input(endpoint, false, window, cx),
            model: input(model, false, window, cx),
            keys: keys::Keys::new(existing, window, cx),
        });
        // 编辑器在“服务管理”页签。
        self.recognition_tab = 2;
        self.error = None;
        self.load_keys(cx);
        cx.notify();
    }

    fn delete_service(&mut self, id: String, cx: &mut Context<Self>) {
        let current = crate::shell::settings(cx);
        let Some(service) = current
            .recognition_services
            .iter()
            .find(|s| s.id == id)
            .cloned()
        else {
            return;
        };
        let target = id.clone();
        if let Err(error) = crate::shell::update_settings(cx, move |s| remove_service(s, &target)) {
            self.error = Some(error);
            cx.notify();
            return;
        }
        // 删除凭据失败只提示，不恢复服务。
        for key in &service.keys {
            if let Err(error) = ai_credentials::write(
                &services::secret_key(&service.id, &service.endpoint, key),
                None,
            ) {
                self.error = Some(error);
            }
        }
        self.service_editor = None;
        self.saved = self.error.is_none();
        log::info!("event=gpui.recognition_service_deleted");
        self.load_recognition(cx);
        cx.notify();
    }

    pub(super) fn recognition_page(
        &self,
        s: &Settings,
        t: &dyn Fn(&str) -> String,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let _ = window;
        let credentials = &self.recognition.credentials;
        let key_hint = |service: &RecognitionService| -> String {
            match credentials.get(&service.id) {
                Some(0) => t("未配置密钥，请在服务管理中填写。"),
                Some(_) => t("已配置密钥"),
                None => t("凭据状态未读取"),
            }
        };
        // ---- 文字识别：OCR 引擎下拉 ----
        let system_label = if cfg!(target_os = "macos") { "macOS 系统 OCR" } else { "Windows 系统 OCR" };
        // (provider, service_id, 名称, 说明)；不支持的引擎不列出。
        let mut choices: Vec<(String, String, String, String)> = vec![(
            "local-ppocr".into(),
            String::new(),
            t("本地 PP-OCR"),
            t("离线识别，需先下载识别资源"),
        )];
        if cfg!(any(windows, target_os = "macos")) {
            choices.push(("windows-media".into(), String::new(), t(system_label), t("使用系统自带的识别语言包")));
        }
        if cfg!(all(windows, target_arch = "x86_64")) {
            choices.push(("wechat-ocr".into(), String::new(), t("WeChat OCR（实验性）"), t("实验性 · 离线")));
        }
        for service in s.recognition_services.iter().filter(|x| x.supports_ocr()) {
            choices.push((
                "service".into(),
                service.id.clone(),
                service.name.clone(),
                format!("{} · {}", t(service_kind(service)), key_hint(service)),
            ));
        }
        // 没有匹配项时不标记任何一项为已选（usize::MAX），否则点击显示为已选的那项不会保存。
        let current = choices
            .iter()
            .position(|(provider, id, _, _)| *provider == s.ocr.provider && (provider != "service" || *id == s.ocr.service_id))
            .unwrap_or(usize::MAX);
        let engine_hint = choices.get(current).map(|c| c.3.clone());
        let picked = choices.clone();
        let decor = |index: usize| {
            let Some((provider, id, _, _)) = choices.get(index) else {
                return (div(), None);
            };
            let service = s.recognition_services.iter().find(|x| provider == "service" && x.id == *id);
            catalog::provider_icon(provider, service, t)
        };
        let select = self.select_decorated(
            "ocr-engine",
            current,
            choices.iter().enumerate().map(|(index, c)| (index, c.2.clone())).collect(),
            &decor,
            cx,
            move |view, index, cx| {
                let choice = picked.get(index).cloned();
                view.change(cx, move |s| {
                    if let Some((provider, id, _, _)) = choice {
                        s.ocr.provider = provider;
                        s.ocr.service_id = id;
                    }
                })
            },
        );
        let engines = div().pl(px(12.0)).child(row(t("OCR 引擎"), engine_hint, select).border_b_0());
        let mut ocr_rows: Vec<Div> = Vec::new();
        if s.ocr.provider == "local-ppocr" {
            ocr_rows.push(self.ocr_resource_row(t, cx));
        }
        if s.ocr.provider == "wechat-ocr" {
            let status = match (&self.recognition.wechat, self.recognition.loading) {
                (_, true) => t("正在检测 WeChat OCR…"),
                (None, _) => t("状态未读取"),
                (Some(w), _) => match &w.error {
                    Some(error) => {
                        snap_core::i18n::for_language(&s.appearance.language, error).to_owned()
                    }
                    None if w.detected => t("已找到 WeChat OCR 组件"),
                    None => t("未找到 WeChat OCR 组件"),
                },
            };
            let idle = !self.recognition.loading;
            let mut recheck = self.action_button("wechat-recheck", t("重新检测"), idle);
            if idle {
                recheck = recheck
                    .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.load_recognition(cx)));
            }
            ocr_rows.push(row(t("WeChat OCR"), Some(status), recheck));
        }
        if s.ocr.provider == "windows-media" {
            let mut languages = div().flex().flex_wrap().gap(px(4.0)).max_w(px(360.0));
            let mut options: Vec<(String, String)> = vec![("auto".into(), t("跟随系统"))];
            let status = match &self.recognition.languages {
                Some(Ok(list)) => {
                    options.extend(list.iter().map(|l| (l.tag.clone(), l.name.clone())));
                    if list.is_empty() {
                        t("未安装 Windows OCR 语言包，请在 Windows 语言设置中安装。")
                    } else {
                        format!("{} {}", list.len(), t("个可用识别语言"))
                    }
                }
                Some(Err(error)) => {
                    snap_core::i18n::for_language(&s.appearance.language, error).to_owned()
                }
                None => t("正在检查系统语言包…"),
            };
            for (index, (tag, name)) in options.into_iter().enumerate() {
                let selected = s.ocr.language == tag;
                languages = languages.child(
                    div()
                        .id(("ocr-language", index))
                        .h(px(26.0))
                        .px(px(8.0))
                        .flex()
                        .items_center()
                        .rounded(px(5.0))
                        .text_xs()
                        .cursor_pointer()
                        .text_color(rgb(if selected { col::accent() } else { col::text() }))
                        .bg(rgb(if selected {
                            col::accent_soft()
                        } else {
                            col::page_bg()
                        }))
                        .child(name)
                        .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                            let tag = tag.clone();
                            view.change(cx, move |s| s.ocr.language = tag)
                        })),
                );
            }
            ocr_rows.push(row(t("识别语言"), Some(status), languages));
        }
        ocr_rows.push(row(
            t("识别后自动复制文字"),
            None,
            self.toggle("ocr-auto-copy", s.ocr.auto_copy, cx, |s, v| {
                s.ocr.auto_copy = v
            }),
        ));
        ocr_rows.push(row(
            t("识别后自动合并换行"),
            None,
            self.toggle("ocr-merge", s.ocr.merge_lines, cx, |s, v| {
                s.ocr.merge_lines = v
            }),
        ));
        // ---- 翻译：翻译引擎下拉 ----
        // (服务标识, 名称, 说明, 服务)；翻译只走服务管理里支持翻译的服务。
        let engines_tr: Vec<(String, String, String, RecognitionService)> = s
            .recognition_services
            .iter()
            .filter(|x| x.supports_translation())
            .map(|service| {
                (
                    service.id.clone(),
                    service.name.clone(),
                    format!("{} · {}", t(service_kind(service)), key_hint(service)),
                    service.clone(),
                )
            })
            .collect();
        let current_tr = engines_tr
            .iter()
            .position(|(id, ..)| !s.ai.service_id.is_empty() && *id == s.ai.service_id)
            .unwrap_or(usize::MAX);
        // 未选服务时提示去服务管理添加。
        let translator_hint = match engines_tr.get(current_tr) {
            Some(engine) => Some(engine.2.clone()),
            None => Some(t("请先在“服务管理”中添加翻译服务。")),
        };
        let picked_tr = engines_tr.clone();
        // 没有翻译服务时列表为空，下拉框仍按第 0 项取图标。
        let decor_tr = |index: usize| match engines_tr.get(index) {
            Some(engine) => catalog::provider_icon("service", Some(&engine.3), t),
            None => (div(), None),
        };
        let translator_select = self.select_decorated(
            "tr-engine",
            current_tr,
            engines_tr.iter().enumerate().map(|(index, e)| (index, e.1.clone())).collect(),
            &decor_tr,
            cx,
            move |view, index, cx| {
                if let Some(chosen) = picked_tr.get(index).map(|e| e.3.clone()) {
                    view.change(cx, move |s| bind_translation(s, &chosen))
                }
            },
        );
        let translators = div().pl(px(12.0)).child(row(t("翻译引擎"), translator_hint, translator_select).border_b_0());
        let sees_images = engines_tr.get(current_tr).is_some_and(|engine| engine.3.supports_image_translation());
        let targets = self.segmented(
            "tr-target",
            TARGETS
                .iter()
                .position(|(code, _)| *code == s.ai.target_language)
                .unwrap_or(0),
            TARGETS
                .iter()
                .enumerate()
                .map(|(index, (_, label))| (index, t(label)))
                .collect(),
            cx,
            |s, v| s.ai.target_language = TARGETS[v].0.into(),
        );
        let mut translation_rows = Vec::new();
        // 只有支持图片的大模型才能直接看图翻译，其他服务不显示此项。
        if sees_images {
            translation_rows.push(row(
                t("由大模型直接识别截图"),
                Some(t("截图和贴图翻译时把图片发送给所选服务，不再使用 OCR 引擎")),
                self.toggle("tr-direct-image", s.ai.direct_image, cx, |s, v| {
                    s.ai.direct_image = v
                }),
            ));
        }
        translation_rows.extend([
            row(t("默认目标语言"), None, targets),
            row(
                t("超时"),
                None,
                self.number(super::Number::Timeout, t),
            ),
            row(
                t("翻译后自动复制译文"),
                None,
                self.toggle("tr-auto-copy", s.ai.auto_copy, cx, |s, v| {
                    s.ai.auto_copy = v
                }),
            ),
        ]);
        // 页签：文字识别 / 翻译 / 服务管理，居中的分段控件。
        let tab = self.recognition_tab;
        let mut tabs = div()
            .flex()
            .gap(px(2.0))
            .p(px(2.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(rgb(col::line()))
            .bg(rgb(col::surface()));
        for (index, label) in ["文字识别", "翻译", "服务管理"].into_iter().enumerate() {
            let selected = tab == index;
            let text = col::text();
            let mut item = div()
                .id(("recognition-tab", index))
                .min_w(px(88.0))
                .min_h(px(24.0))
                .px(px(11.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.0))
                .text_xs()
                .cursor_pointer()
                .child(t(label));
            item = if selected {
                item.bg(rgb(col::accent_soft()))
                    .text_color(rgb(col::accent_fg()))
            } else {
                item.text_color(rgb(col::muted()))
                    .hover(move |s| s.text_color(rgb(text)))
            };
            tabs = tabs.child(
                item.on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                    view.recognition_tab = index;
                    cx.notify();
                })),
            );
        }
        let boxed = |content: Div| {
            div()
                .rounded(px(8.0))
                .bg(rgb(col::surface()))
                .border_1()
                .border_color(rgb(col::border()))
                .overflow_hidden()
                .child(content)
        };
        let mut elements = vec![
            div()
                .mt(px(16.0))
                .flex()
                .justify_center()
                .child(tabs)
                .into_any_element(),
        ];
        match tab {
            0 => {
                // 引擎卡片下接当前引擎的详情（资源、语言、凭据）；识别后的动作单列一组。
                let after = ocr_rows.split_off(ocr_rows.len().saturating_sub(2));
                elements.push(heading(t("引擎")).into_any_element());
                // 当前引擎的详情排在同一张卡片里。
                let count = ocr_rows.len();
                let detail = (count > 0).then(|| {
                    div().pl(px(12.0)).border_t_1().border_color(rgb(col::sep())).children(
                        ocr_rows.into_iter().enumerate().map(|(i, r)| if i + 1 == count { r.border_b_0() } else { r }),
                    )
                });
                elements.push(boxed(div().child(engines).children(detail)).into_any_element());
                elements.push(heading(t("识别后")).into_any_element());
                elements.push(card(after).into_any_element());
            }
            1 => {
                elements.push(heading(t("引擎")).into_any_element());
                elements.push(boxed(translators).into_any_element());
                elements.push(heading(t("翻译设置")).into_any_element());
                elements.push(card(translation_rows).into_any_element());
            }
            _ => elements.extend(self.services_tab(s, t, cx)),
        }
        elements
    }

    fn service_editor_card(
        &self,
        editor: &ServiceEditor,
        t: &dyn Fn(&str) -> String,
        cx: &mut Context<Self>,
    ) -> Div {
        let field = |label: String, state: &Entity<InputState>| {
            row(
                label,
                None,
                div()
                    .w(px(300.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(rgb(col::border()))
                    .bg(rgb(col::surface()))
                    .child(Input::new(state)),
            )
        };
        let protocol_label = match editor.protocol {
            "deepl" => "DeepL",
            "azure-translator" => "Microsoft Translator",
            "ocr-space" => "OCR.space",
            "paddle-ocr" => "PaddleOCR",
            _ => "OpenAI 兼容",
        };
        let mut rows = vec![
            row(
                t("协议"),
                None,
                div()
                    .text_xs()
                    .text_color(rgb(col::muted()))
                    .child(t(protocol_label)),
            ),
            field(t("名称"), &editor.name),
            field(t("接口地址"), &editor.endpoint),
        ];
        match editor.protocol {
            "deepl" => {}
            // Azure 没有模型，同一字段保存资源区域；全局资源留空。
            "azure-translator" => rows.push(
                row(
                    t("区域"),
                    Some(t("Azure 资源所在区域，例如 eastasia；全局资源留空。")),
                    div()
                        .w(px(300.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(rgb(col::border()))
                        .bg(rgb(col::surface()))
                        .child(Input::new(&editor.model)),
                ),
            ),
            _ => rows.push(field(t("模型"), &editor.model)),
        }
        if editor.protocol == "openai-compatible" {
            let vision = editor.vision;
            rows.push(row(
                t("支持图片识别"),
                None,
                self.plain_toggle("service-vision", vision, cx, |view, on, cx| {
                    if let Some(editor) = view.service_editor.as_mut() {
                        editor.vision = on;
                    }
                    cx.notify();
                }),
            ));
        }
        rows.push(self.key_rows(editor, t, cx));
        let button = |id: &'static str, primary: bool, danger: bool| {
            div()
                .id(id)
                .h(px(28.0))
                .px(px(12.0))
                .flex()
                .items_center()
                .rounded(px(6.0))
                .text_xs()
                .cursor_pointer()
                .text_color(rgb(if primary {
                    0xffffff
                } else if danger {
                    col::danger()
                } else {
                    col::text()
                }))
                .bg(rgb(if primary {
                    col::accent()
                } else {
                    col::surface()
                }))
                .border_1()
                .border_color(rgb(if primary {
                    col::accent()
                } else {
                    col::border()
                }))
        };
        let mut actions = div()
            .flex()
            .gap(px(6.0))
            .child(
                button("service-save", true, false)
                    .child(t("保存"))
                    .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                        view.save_service(false, window, cx);
                    })),
            )
            .child(
                button("service-cancel", false, false)
                    .child(t("取消"))
                    .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                        view.service_editor = None;
                        cx.notify();
                    })),
            );
        let (test, result) = self.test_controls(editor, t, cx);
        actions = actions.child(test);
        // 浏览器登录只用于获取凭据，不会自动授权 Snap Desk。
        if let Some(url) = portal(editor.protocol, &editor.endpoint.read(cx).value()) {
            actions = actions.child(
                div()
                    .id("service-portal")
                    .h(px(28.0))
                    .flex()
                    .items_center()
                    .text_xs()
                    .text_color(rgb(col::accent_fg()))
                    .cursor_pointer()
                    .child(t("获取 API Key / Token"))
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                        if let Err(error) = snap_core::platform::open_web_page(url) {
                            view.error = Some(error);
                            cx.notify();
                        }
                    })),
            );
        }
        if let Some(id) = editor.existing.clone() {
            actions = actions.child(
                button("service-delete", false, true)
                    .child(t("删除"))
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                        view.delete_service(id.clone(), cx)
                    })),
            );
        }
        rows.push(row(
            String::new(),
            None,
            actions,
        ));
        if let Some(result) = result {
            rows.push(div().px(px(14.0)).pb(px(10.0)).child(result));
        }
        // 标题由弹窗提供。
        card(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::{PRESETS, adopt_translation, bind_translation, new_id, portal, remove_service, service_kind};

    #[test]
    fn key_pages_follow_protocol_and_host() {
        assert_eq!(portal("deepl", ""), Some("https://www.deepl.com/your-account/keys"));
        assert!(portal("azure-translator", "").is_some_and(|url| url.starts_with("https://portal.azure.com/")));
        assert_eq!(portal("openai-compatible", "https://api.groq.com/openai/v1/chat/completions"), Some("https://console.groq.com/keys"));
        assert_eq!(portal("openai-compatible", "https://api.deepseek.com/chat/completions"), Some("https://platform.deepseek.com/api_keys"));
        assert_eq!(portal("openai-compatible", "http://127.0.0.1:11434/v1"), None);
    }
    use snap_core::{recognition::services::RecognitionService, settings::Settings};

    fn service(protocol: &str, endpoint: &str, vision: bool) -> RecognitionService {
        RecognitionService {
            id: new_id(),
            name: "x".into(),
            protocol: protocol.into(),
            endpoint: endpoint.into(),
            model: "m".into(),
            vision,
            keys: vec!["default".into()],
        }
    }

    #[test]
    fn presets_and_ids_pass_core_validation() {
        for preset in PRESETS.iter().filter(|p| !p.endpoint.is_empty()) {
            let mut s = service(preset.protocol, preset.endpoint, preset.vision);
            s.model = preset.model.into();
            assert!(s.validate().is_ok(), "{}", preset.id);
        }
        assert_ne!(new_id(), new_id());
    }

    #[test]
    fn kinds_follow_protocol_and_location() {
        assert_eq!(
            service_kind(&service(
                "deepl",
                "https://api-free.deepl.com/v2/translate",
                false
            )),
            "在线翻译"
        );
        assert_eq!(
            service_kind(&service(
                "openai-compatible",
                "http://127.0.0.1:11434/v1/chat/completions",
                false
            )),
            "本机 AI"
        );
        assert_eq!(
            service_kind(&service(
                "openai-compatible",
                "https://api.example.com/v1",
                true
            )),
            "AI 视觉 / 翻译"
        );
    }

    #[test]
    fn removing_a_used_service_keeps_settings_valid() {
        let mut settings = Settings::default();
        let s = service(
            "openai-compatible",
            "https://api.example.com/v1/chat/completions",
            true,
        );
        settings.recognition_services.push(s.clone());
        settings.ocr.provider = "service".into();
        settings.ocr.service_id = s.id.clone();
        settings.ai.service_id = s.id.clone();
        settings.ai.provider = "online-llm".into();
        settings.ai.endpoint = s.endpoint.clone();
        settings.ai.model = s.model.clone();
        assert!(settings.validate().is_ok());
        remove_service(&mut settings, &s.id);
        assert!(settings.recognition_services.is_empty());
        assert_eq!(settings.ocr.provider, "local-ppocr");
        assert_eq!(settings.ai.provider, "online-llm");
        assert!(settings.ai.service_id.is_empty() && settings.ai.endpoint.is_empty());
        assert!(settings.ai.ready().is_err(), "没有翻译服务时提示先添加");
        assert!(settings.validate().is_ok());
    }

    #[test]
    fn removing_the_used_translator_moves_to_the_next_one() {
        let mut settings = Settings::default();
        let first = service("deepl", "https://api-free.deepl.com/v2/translate", false);
        let second = service("openai-compatible", "https://api.example.com/v1/chat/completions", false);
        settings.recognition_services = vec![first.clone(), second.clone()];
        bind_translation(&mut settings, &first);
        remove_service(&mut settings, &first.id);
        assert_eq!(settings.ai.service_id, second.id);
        assert_eq!(settings.ai.provider, "online-llm");
        assert_eq!(settings.ai.endpoint, second.endpoint);
        assert!(settings.validate().is_ok());
    }

    #[test]
    fn saving_a_translator_binds_it_only_when_nothing_usable_is_selected() {
        let deepl = service("deepl", "https://api-free.deepl.com/v2/translate", false);
        let mut ocr_only = service("ocr-space", "https://api.ocr.space/parse/image", true);
        ocr_only.model = "2".into();
        // 还没有翻译服务时，新存的翻译服务直接启用；仅 OCR 的服务不绑定。
        let mut fresh = Settings::default();
        adopt_translation(&mut fresh, &ocr_only);
        assert!(fresh.ai.service_id.is_empty());
        adopt_translation(&mut fresh, &deepl);
        assert_eq!((fresh.ai.service_id.as_str(), fresh.ai.provider.as_str()), (deepl.id.as_str(), "deepl"));
        // 旧版删除服务后留下的“按地址直接配置”同样视为未绑定。
        let mut stale = Settings::default();
        stale.ai.provider = "deepl".into();
        stale.ai.endpoint = deepl.endpoint.clone();
        adopt_translation(&mut stale, &deepl);
        assert_eq!(stale.ai.service_id, deepl.id);
        // 已选其他服务时不改动。
        let mut bound = Settings::default();
        let other = service("openai-compatible", "https://api.example.com/v1/chat/completions", false);
        bind_translation(&mut bound, &other);
        adopt_translation(&mut bound, &deepl);
        assert_eq!(bound.ai.service_id, other.id);
    }
}
