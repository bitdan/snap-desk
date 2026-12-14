//! 翻译配置模型与地址校验；网络请求与凭据在各前端外壳。
//!
//! 翻译只走服务管理里的在线服务（OpenAI 兼容接口、DeepL 或 Azure Translator）。旧版本的本地 CTranslate2 引擎已移除
//! （最后一版见标签 `archive/offline-translation`）：旧配置里的 `local-ctranslate2` 读取时转为
//! 未绑定服务的在线翻译，翻译时提示先添加服务；`localIdleSeconds` 只接受不再保存。
use serde::{Deserialize, Serialize};

/// 已移除的本地翻译引擎在旧配置里的取值。
const RETIRED_LOCAL: &str = "local-ctranslate2";

/// DeepL 只接受官方 Free / Pro 的 `/v2/translate` 地址，避免把密钥发往其他站点。
pub fn deepl_endpoint(value: &str) -> Result<url::Url, String> {
    if ![
        "https://api-free.deepl.com/v2/translate",
        "https://api.deepl.com/v2/translate",
    ]
    .contains(&value)
    {
        return Err("DeepL 仅支持官方 Free 或 Pro 的 /v2/translate 地址。".into());
    }
    url::Url::parse(value).map_err(|_| "服务地址无效。".into())
}

/// Azure Translator 只接受微软官方的 v3 翻译地址：全局 / 地理区域 / Azure 中国，
/// 或资源自定义域名 `https://<名称>.cognitiveservices.azure.com/translator/text/v3.0/translate`。
pub fn azure_endpoint(value: &str) -> Result<url::Url, String> {
    const ERROR: &str = "Azure Translator 仅支持微软官方的翻译接口地址。";
    let url = endpoint_url(value).map_err(|_| ERROR)?;
    let host = url.host_str().unwrap_or_default();
    let official = matches!(
        host,
        "api.cognitive.microsofttranslator.com"
            | "api-apc.cognitive.microsofttranslator.com"
            | "api-eur.cognitive.microsofttranslator.com"
            | "api-nam.cognitive.microsofttranslator.com"
            | "api.translator.azure.cn"
    ) && url.path() == "/translate";
    let custom = host.strip_suffix(".cognitiveservices.azure.com").is_some_and(|name| {
        (2..=64).contains(&name.len())
            && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
    }) && url.path() == "/translator/text/v3.0/translate";
    if url.scheme() != "https" || url.port().is_some() || !(official || custom) {
        return Err(ERROR.into());
    }
    Ok(url)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", from = "AiSettingsWire")]
pub struct AiSettings {
    /// `online-llm`、`deepl` 或 `azure-translator`；由所选服务决定（见 `services::translation_config`）。
    pub provider: String,
    /// 服务管理连接；空字符串兼容旧的地址配置和凭据。
    pub service_id: String,
    /// 完整接口地址；DeepL 仅允许官方 Free/Pro 翻译接口。
    pub endpoint: String,
    pub model: String,
    pub target_language: String,
    pub timeout_seconds: u64,
    /// 翻译完成后自动复制译文；由翻译界面执行。
    pub auto_copy: bool,
    /// 原地翻译时把图片直接交给大模型识别并翻译，不经过 OCR 引擎。默认关闭（会上传截图）；
    /// 运行时只在所选服务支持图片时生效，见 `services::translation_config`。
    pub direct_image: bool,
}
/// 读取时兼容旧字段，继续拒绝未知字段。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
struct AiSettingsWire {
    provider: Option<String>,
    service_id: String,
    endpoint: String,
    model: String,
    target_language: String,
    timeout_seconds: u64,
    /// 兼容旧配置：本地翻译进程的闲置回收秒数，本地翻译已移除。
    #[serde(rename = "localIdleSeconds")]
    _local_idle_seconds: u64,
    auto_copy: bool,
    direct_image: bool,
    /// 兼容旧配置：截图翻译已固定原地覆盖原文，不再保存此开关。
    #[serde(rename = "overlay")]
    _overlay: bool,
    /// 兼容旧配置，右键翻译入口已移除，不再保存此字段。
    #[serde(rename = "selectionContextMenu")]
    _selection_context_menu: bool,
}
impl Default for AiSettingsWire {
    fn default() -> Self {
        let value = AiSettings::default();
        Self {
            provider: None,
            service_id: String::new(),
            endpoint: value.endpoint,
            model: value.model,
            target_language: value.target_language,
            timeout_seconds: value.timeout_seconds,
            _local_idle_seconds: 0,
            auto_copy: value.auto_copy,
            direct_image: value.direct_image,
            _overlay: false,
            _selection_context_menu: false,
        }
    }
}
impl From<AiSettingsWire> for AiSettings {
    fn from(wire: AiSettingsWire) -> Self {
        // 缺省或旧的本地引擎都按在线翻译读取；本地引擎没有服务与地址，清空即为“未选服务”。
        let retired = wire.provider.as_deref() == Some(RETIRED_LOCAL);
        let provider = match wire.provider {
            Some(provider) if !retired => provider,
            _ => "online-llm".into(),
        };
        Self {
            provider,
            service_id: if retired { String::new() } else { wire.service_id },
            endpoint: if retired { String::new() } else { wire.endpoint },
            model: if retired { String::new() } else { wire.model },
            target_language: wire.target_language,
            timeout_seconds: wire.timeout_seconds,
            auto_copy: wire.auto_copy,
            direct_image: wire.direct_image,
        }
    }
}
impl Default for AiSettings {
    fn default() -> Self {
        Self {
            provider: "online-llm".into(),
            service_id: String::new(),
            endpoint: String::new(),
            model: String::new(),
            target_language: "zh-CN".into(),
            timeout_seconds: 45,
            auto_copy: false,
            direct_image: false,
        }
    }
}
impl AiSettings {
    pub fn validate(&self) -> Result<(), String> {
        if !["online-llm", "deepl", "azure-translator"].contains(&self.provider.as_str()) {
            return Err("不支持此翻译引擎。".into());
        }
        if !self.endpoint.is_empty() {
            let _ = match self.provider.as_str() {
                "deepl" => deepl_endpoint(&self.endpoint)?,
                "azure-translator" => azure_endpoint(&self.endpoint)?,
                _ => endpoint_url(&self.endpoint)?,
            };
        }
        if self.model.len() > 200 || self.model.chars().any(char::is_control) {
            return Err("模型名称无效。".into());
        }
        if !["zh-CN", "en", "ja", "ko", "fr", "de"].contains(&self.target_language.as_str()) {
            return Err("不支持该目标语言。".into());
        }
        if !(5..=120).contains(&self.timeout_seconds) {
            return Err("超时必须为 5～120 秒。".into());
        }
        Ok(())
    }
    pub fn ready(&self) -> Result<(), String> {
        self.validate()?;
        if self.endpoint.is_empty()
            || (self.provider == "online-llm" && self.model.trim().is_empty())
        {
            return Err("请先在主窗口的翻译页选择服务，或在服务管理中添加服务。".into());
        }
        Ok(())
    }
}

/// 禁止 URL 内嵌密码、查询参数和重定向；允许 HTTP 以适配内网自建服务（明文传输由用户自行承担）。
pub fn endpoint_url(value: &str) -> Result<url::Url, String> {
    let url = url::Url::parse(value).map_err(|_| "服务地址无效。")?;
    if value.len() > 2048
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.host_str().is_none()
        || !matches!(url.scheme(), "https" | "http")
    {
        return Err("请使用不含凭证、查询参数的 HTTP / HTTPS 完整接口地址。".into());
    }
    Ok(url)
}

/// OpenAI 兼容服务的 Chat Completions 地址。很多服务与网关只给出基础地址（如 `https://host/v1`、
/// 火山方舟的 `/api/v3`、Gemini 的 `/v1beta/openai`），这里补上 `/chat/completions`；
/// 只有主机名时按 `/v1/chat/completions`。其他自定义路径原样使用，已保存的地址与密钥索引不变。
pub fn chat_endpoint(value: &str) -> Result<url::Url, String> {
    let mut url = endpoint_url(value)?;
    let path = url.path().trim_end_matches('/').to_string();
    let last = path.rsplit('/').next().unwrap_or_default();
    let version = last.len() > 1
        && last.starts_with('v')
        && last[1..].starts_with(|c: char| c.is_ascii_digit())
        && last[1..].chars().all(|c| c.is_ascii_alphanumeric());
    let next = if path.ends_with("/chat/completions") {
        return Ok(url);
    } else if path.is_empty() {
        "/v1/chat/completions".to_string()
    } else if version || last == "openai" {
        format!("{path}/chat/completions")
    } else {
        return Ok(url);
    };
    url.set_path(&next);
    Ok(url)
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retired_local_engine_loads_as_an_unbound_online_translator() {
        let old: AiSettings = serde_json::from_str(
            r#"{"provider":"local-ctranslate2","targetLanguage":"en","localIdleSeconds":300,"autoCopy":true}"#,
        )
        .unwrap();
        assert_eq!(old.provider, "online-llm");
        assert!(old.service_id.is_empty() && old.endpoint.is_empty());
        assert_eq!((old.target_language.as_str(), old.auto_copy), ("en", true));
        assert!(old.validate().is_ok());
        assert!(old.ready().is_err(), "没有服务时提示先添加");
        assert!(!serde_json::to_string(&old).unwrap().contains("localIdleSeconds"));
        // 新配置默认同样是未绑定服务的在线翻译。
        assert_eq!(AiSettings::default().provider, "online-llm");
        let mut bad = AiSettings::default();
        bad.provider = RETIRED_LOCAL.into();
        assert!(bad.validate().is_err());
    }
}