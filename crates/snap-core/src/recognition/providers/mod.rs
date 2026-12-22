//! 在线翻译 Provider。文本翻译只接收文字；[`image`] 由用户单独开启，把截图交给支持图片的大模型。
pub mod azure;
pub mod deepl;
pub mod image;
mod openai_compatible;
mod terminology;

use crate::network::Route;
use super::translation::AiSettings;
use serde::{Deserialize, Serialize};
use std::{
    future::Future,
    sync::{Mutex, OnceLock},
    time::Duration,
};

/// 数组顺序就是 OCR 单元顺序；目标语言必须与用户确认的配置相同。
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TranslationRequest {
    /// OCR 单元原文；整个 IPC 请求合计最多 32 KB。
    pub texts: Vec<String>,
    /// 空值表示由所选服务自动检测。
    pub source_language: Option<String>,
    pub target_language: String,
    /// 原文直接来自文字识别、未经用户核对：大模型按上下文修正认错的字符，其他服务忽略。
    #[serde(default)]
    pub from_ocr: bool,
}

/// JSON 转义与术语标记可能扩大请求；实际线上正文也必须满足 DeepL 的 128 KiB 上限。
fn json_body(body: &serde_json::Value) -> Result<String, String> {
    let value = body.to_string();
    if value.len() > 128 * 1024 {
        return Err("翻译请求超过 128 KB，请缩小选区。".into());
    }
    Ok(value)
}

impl TranslationRequest {
    pub fn validate(&self) -> Result<(), String> {
        if self.texts.is_empty()
            || self.texts.len() > 50
            || self.texts.iter().any(|text| text.trim().is_empty())
            || self.texts.iter().map(String::len).sum::<usize>() > 32_000
        {
            return Err("一次需要 1～50 段非空文字，合计不超过 32 KB。".into());
        }
        if let Some(source) = &self.source_language {
            language(source)?;
        }
        language(&self.target_language)?;
        Ok(())
    }
}

/// 统一应用语言码与 DeepL 语言码，避免把地区码直接交给服务猜测。
fn language(value: &str) -> Result<&'static str, String> {
    match value {
        "zh-CN" => Ok("ZH"),
        "en" => Ok("EN"),
        "ja" => Ok("JA"),
        "ko" => Ok("KO"),
        "fr" => Ok("FR"),
        "de" => Ok("DE"),
        _ => Err("不支持该目标语言。".into()),
    }
}

/// keys 为服务的密钥顺序；认证失败或额度不足时依次换下一个密钥重试。
pub async fn translate(
    settings: &AiSettings,
    request: &TranslationRequest,
    keys: &[String],
) -> Result<Vec<String>, String> {
    request.validate()?;
    with_keys(settings, keys, |client, secret| async move {
        match settings.provider.as_str() {
            "deepl" => deepl::translate(&client, settings, request, &secret).await,
            "azure-translator" => azure::translate(&client, settings, request, &secret).await,
            "online-llm" => openai_compatible::translate(&client, settings, request, &secret).await,
            _ => Err("不支持此翻译引擎。".into()),
        }
    })
    .await
}

/// 文本与图片翻译共用：读取密钥、准备客户端，密钥被拒绝时换下一个。
async fn with_keys<T, F: Future<Output = Result<T, String>>>(
    settings: &AiSettings,
    keys: &[String],
    call: impl Fn(reqwest::Client, String) -> F,
) -> Result<T, String> {
    let endpoint = super::translation::endpoint_url(&settings.endpoint)?;
    let local = matches!(endpoint.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    let mut secrets = super::services::secrets(&settings.service_id, &settings.endpoint, keys)?;
    if secrets.is_empty() {
        if !local {
            return Err("请先在服务管理中保存此服务的 API Key。".into());
        }
        secrets.push(String::new());
    }
    let client = client(settings.timeout_seconds, Route::to(&endpoint))?;
    let count = secrets.len();
    for (index, secret) in secrets.into_iter().enumerate() {
        match call(client.clone(), secret).await {
            Err(error) if index + 1 < count && super::services::key_rejected(&error) => {
                log::warn!("event=translation.key_fallback module=translation key_index={index}");
            }
            result => return result,
        }
    }
    unreachable!("最后一个密钥的结果总会返回")
}

/// 在共享网络线程上翻译，可在任何执行器中等待（GPUI 执行器不是 tokio）。
/// 连接池随客户端跨请求保留，连续翻译不必每次重新建立 TLS 连接。
pub fn spawn_translate(
    settings: AiSettings,
    request: TranslationRequest,
    keys: Vec<String>,
) -> impl Future<Output = Result<Vec<String>, String>> + Send + 'static {
    spawn(async move { translate(&settings, &request, &keys).await })
}

/// 同 [`spawn_translate`]，把整张图片交给大模型识别并翻译。
pub fn spawn_translate_image(
    settings: AiSettings,
    image: image::EncodedImage,
    keys: Vec<String>,
) -> impl Future<Output = Result<Vec<image::ImageBlock>, String>> + Send + 'static {
    spawn(async move { image::translate(&settings, &image, &keys).await })
}

fn spawn<T: Send + 'static>(
    work: impl Future<Output = Result<T, String>> + Send + 'static,
) -> impl Future<Output = Result<T, String>> + Send + 'static {
    let task = runtime().map(|handle| handle.spawn(work));
    async move {
        task?
            .await
            .map_err(|_| "翻译请求意外中断。".to_string())?
    }
}

/// 翻译请求共用的单线程 tokio 运行时：首次翻译时在专用线程上启动，空闲时线程挂起，不占 CPU。
fn runtime() -> Result<&'static tokio::runtime::Handle, String> {
    static HANDLE: OnceLock<Result<tokio::runtime::Handle, String>> = OnceLock::new();
    HANDLE
        .get_or_init(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|_| "无法初始化翻译网络客户端。".to_string())?;
            let handle = runtime.handle().clone();
            std::thread::Builder::new()
                .name("translation-net".into())
                .spawn(move || runtime.block_on(std::future::pending::<()>()))
                .map_err(|_| "无法初始化翻译网络客户端。".to_string())?;
            Ok(handle)
        })
        .as_ref()
        .map_err(Clone::clone)
}

/// 按超时设置与出口复用的翻译客户端；任一改变时重建（旧连接池随旧客户端释放）。
fn client(timeout_seconds: u64, route: Route) -> Result<reqwest::Client, String> {
    static CLIENT: Mutex<Option<(u64, Route, reqwest::Client)>> = Mutex::new(None);
    let mut cached = CLIENT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((timeout, cached_route, client)) = cached.as_ref() {
        if *timeout == timeout_seconds && *cached_route == route {
            return Ok(client.clone());
        }
    }
    let client = route
        .apply(reqwest::Client::builder())?
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(timeout_seconds))
        .build()
        .map_err(|_| "无法初始化翻译网络客户端。")?;
    *cached = Some((timeout_seconds, route, client.clone()));
    Ok(client)
}

/// 错误只保留状态码，不回传可能含原文或凭证的服务正文；禁止重试和重定向。
async fn send(builder: reqwest::RequestBuilder) -> Result<Vec<u8>, String> {
    let mut response = builder.send().await.map_err(network_error)?;
    if !response.status().is_success() {
        return Err(match response.status().as_u16() {
            401 | 403 => "服务拒绝认证，请检查密钥与模型权限。".into(),
            429 => "服务请求受限或额度不足，请稍后重试。".into(),
            456 => "DeepL 翻译额度已用尽，请检查账户用量。".into(),
            code => format!("翻译服务返回 HTTP {code}，请检查地址和模型。"),
        });
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network_error)? {
        if bytes.len() + chunk.len() > 256 * 1024 {
            return Err("翻译响应超过 256 KB。".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn network_error(error: reqwest::Error) -> String {
    if error.is_timeout() {
        "翻译超时，请重试或调整超时时间。"
    } else {
        "连接翻译服务失败，请检查网络与服务地址。"
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn limits_count_utf8_bytes_and_reject_unknown_languages() {
        let mut request = TranslationRequest {
            texts: vec!["hello".into()],
            source_language: None,
            target_language: "zh-CN".into(),
            from_ocr: false,
        };
        assert!(request.validate().is_ok());
        request.texts = vec!["中".repeat(10_667)];
        assert!(request.validate().is_err());
        request.texts = vec!["hello".into(); 51];
        assert!(request.validate().is_err());
        request.texts = vec![" ".into()];
        assert!(request.validate().is_err());
        request.texts = vec!["hello".into()];
        request.source_language = Some("invalid".into());
        assert!(request.validate().is_err());
        assert!(json_body(&serde_json::json!({"text": "x".repeat(128 * 1024)})).is_err());
    }
}
