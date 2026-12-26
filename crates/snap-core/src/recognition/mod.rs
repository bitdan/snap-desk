//! 识别与翻译：配置模型（服务目录、翻译与 OCR 设置及地址白名单）、OCR 引擎（本地 PP-OCR、
//! Windows OCR / Apple Vision、在线 OCR 与 PaddleOCR 服务）、二维码与条形码、在线翻译与系统凭据库。
//! 微信 OCR（仅 Windows x64）在 wechat_ocr。
//! 贴图“选择文字”的文字层（命中测试、选区与复制文本）在 text_layer。
pub mod ai_credentials;
pub mod ocr;
pub mod ocr_config;
pub mod overlay;
#[cfg(windows)]
pub mod ocr_runtime;
pub mod online_ocr;
pub mod paddle_ocr;
pub mod providers;
pub mod codes;
pub mod selected_text;
pub mod services;
pub mod text_lines;
pub mod text_layer;
pub mod translation;
#[cfg(target_os = "macos")]
pub mod vision_ocr;
pub mod wechat_ocr;
#[cfg(windows)]
pub mod windows_ocr;

use crate::settings::Settings;
use ocr::{LocalOcr, OcrResult};
use ocr_config::SYSTEM_OCR_SELECTION;
use wechat_ocr::WechatOcr;

/// 进程内常驻的本地识别引擎（由应用外壳持有）。
#[derive(Default)]
pub struct Engines {
    pub local: LocalOcr,
    pub wechat: WechatOcr,
}

impl Engines {
    /// 空闲五分钟后释放本地模型与微信 OCR 连接；正在识别的引擎跳过。
    pub fn release_idle(&self) {
        self.local.release_idle();
        self.wechat.release_idle(wechat_ocr::IDLE);
    }

    /// 截图识字开始框选时调用（阻塞，放在后台线程）：先加载所选离线引擎，框选的时间正好抵掉启动时间。
    /// 系统 OCR 与在线服务没有需要常驻的部分，不处理。失败只记录日志，真正识别时会重试并向用户报告。
    pub fn prewarm(&self, settings: &Settings) {
        let Ok((ocr, None)) = ocr_config::snapshot(settings) else {
            return;
        };
        let result = match ocr.provider.as_str() {
            "local-ppocr" => self.local.prewarm(local_models),
            "wechat-ocr" => self.wechat.prewarm(),
            _ => return,
        };
        if let Err(error) = result {
            log::info!("event=ocr.prewarm_failed module=ocr engine={} message={error}", ocr.provider);
        }
    }
}

/// 已下载并通过校验的本地 OCR 模型目录。
fn local_models() -> Result<std::path::PathBuf, String> {
    crate::resources::ocr_models(&crate::resources::directory().ok_or("无法定位资源目录。")?)
}

/// 由平台路由解析系统 OCR 的选择，成功日志中的实际引擎来自执行结果。
pub fn system_ocr(image: &image::RgbaImage, language: &str) -> Result<OcrResult, String> {
    #[cfg(any(windows, target_os = "macos"))]
    {
        #[cfg(target_os = "macos")]
        let (selected_engine, recognize) = (ocr::APPLE_VISION_ENGINE, vision_ocr::recognize);
        #[cfg(windows)]
        let (selected_engine, recognize) = ("windows-media", windows_ocr::recognize);
        let started = std::time::Instant::now();
        let op = ocr::next_request();
        let mut result = recognize(image, language, format!("ocr-{op}")).inspect_err(|_| {
            // 输入校验也会失败，此时只有所选引擎，没有执行结果可报告。
            log::error!(
                "event=ocr.failed module=ocr selected_engine={selected_engine} op=ocr-{op} code=OCR_SYSTEM_FAILED duration_ms={}",
                started.elapsed().as_millis()
            );
        })?;
        result.selected_engine = Some(selected_engine);
        result.elapsed_ms = started.elapsed().as_millis() as u64;
        log::info!(
            "event=ocr.finished module=ocr selected_engine={selected_engine} engine={} op=ocr-{op} duration_ms={} lines={}",
            result.provider,
            result.elapsed_ms,
            result.lines.len()
        );
        Ok(result)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (image, language);
        Err("Windows 系统 OCR 仅支持 Windows。".into())
    }
}

/// 系统 OCR 已安装的识别语言（每次查询，安装语言包后刷新即可看到）。
pub fn system_ocr_languages() -> Result<Vec<ocr_config::OcrLanguage>, String> {
    #[cfg(windows)]
    return windows_ocr::languages();
    #[cfg(target_os = "macos")]
    return vision_ocr::languages();
    #[cfg(not(any(windows, target_os = "macos")))]
    Err("Windows 系统 OCR 仅支持 Windows。".into())
}

/// 所选引擎是否返回逐行位置（贴图“选择文字”依赖）。在线 OCR 只返回文字，据此在上传前就能提示，
/// 不必白白上传一次；配置无效时返回与识别相同的错误。
pub fn locates_text(settings: &Settings) -> Result<bool, String> {
    let (ocr, service) = ocr_config::snapshot(settings)?;
    Ok(service.is_none() && matches!(ocr.provider.as_str(), "local-ppocr" | SYSTEM_OCR_SELECTION | "wechat-ocr"))
}

/// 按已保存的 OCR 设置识别；严格使用所选引擎，不跨引擎重试或自动联网。
/// 识别后的动作开关（自动复制、合并行）随结果返回。
pub fn recognize(image: &image::RgbaImage, settings: &Settings, engines: &Engines) -> Result<OcrResult, String> {
    let (ocr, service) = ocr_config::snapshot(settings)?;
    let mut result = match (service, ocr.provider.as_str()) {
        (Some(service), _) => online_ocr::recognize(image, &service)?,
        (None, "local-ppocr") => engines.local.recognize(image, local_models)?,
        (None, SYSTEM_OCR_SELECTION) => system_ocr(image, &ocr.language)?,
        (None, "wechat-ocr") => engines.wechat.recognize(image)?,
        _ => return Err("此 OCR 引擎尚未接入。".into()),
    };
    result.auto_copy = ocr.auto_copy;
    result.merge_lines = ocr.merge_lines;
    Ok(result)
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_offline_engines_locate_text() {
        let mut settings = crate::settings::Settings::default();
        assert_eq!(super::locates_text(&settings), Ok(true));
        settings.ocr.provider = "wechat-ocr".into();
        assert_eq!(super::locates_text(&settings), Ok(true));
        // 在线服务未选中有效连接：与识别时相同的配置错误，不进入上传。
        settings.ocr.provider = "service".into();
        settings.ocr.service_id = "missing".into();
        assert!(super::locates_text(&settings).is_err());
    }

    /// 依赖本机已下载的 OCR 资源与系统字体，CI 不跑：
    /// `cargo test -p snap-core recognizes_rendered_text -- --ignored --nocapture`。
    #[test]
    #[ignore]
    fn recognizes_rendered_text_with_local_and_system_engines() {
        let font = crate::pins::text::font_bytes(None).unwrap();
        let image = crate::text_image::render("Snap Desk 文字识别 2026", &font, 640, 16_000_000).unwrap();
        let mut settings = crate::settings::Settings::default();
        let engines = super::Engines::default();
        let result = super::recognize(&image, &settings, &engines).unwrap();
        eprintln!("local: {:?} ({} ms)", result.full_text, result.elapsed_ms);
        assert!(result.full_text.contains("Snap") && result.full_text.contains("2026"));
        settings.ocr.provider = "windows-media".into();
        let system = super::recognize(&image, &settings, &engines);
        eprintln!("system: {:?}", system.as_ref().map(|r| &r.full_text));
        settings.ocr.provider = "wechat-ocr".into();
        let wechat = super::recognize(&image, &settings, &engines);
        eprintln!("wechat: {:?}", wechat.as_ref().map(|r| &r.full_text));
    }
}
