//! Microsoft Azure Translator v3 文本协议，与 Chat Completions 分离；仅允许微软官方地址。
//! 服务配置的 `model` 字段在此协议下保存资源区域（如 `eastasia`），空值表示全局资源。
use super::{send, TranslationRequest};
use crate::recognition::translation::AiSettings;
use serde::Deserialize;

/// 官方地址白名单在 core，设置校验与发送请求共用。
pub use crate::recognition::translation::azure_endpoint as endpoint;

pub async fn translate(
    client: &reqwest::Client,
    settings: &AiSettings,
    request: &TranslationRequest,
    secret: &str,
) -> Result<Vec<String>, String> {
    let mut url = endpoint(&settings.endpoint)?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("api-version", "3.0");
        query.append_pair("to", language(&request.target_language)?);
        if let Some(source) = &request.source_language {
            query.append_pair("from", language(source)?);
        }
    }
    let body: Vec<_> = request
        .texts
        .iter()
        .map(|text| serde_json::json!({ "Text": text }))
        .collect();
    let mut builder = client
        .post(url)
        .header("Ocp-Apim-Subscription-Key", secret)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(super::json_body(&serde_json::Value::Array(body))?);
    let region = region(&settings.model)?;
    if !region.is_empty() {
        builder = builder.header("Ocp-Apim-Subscription-Region", region);
    }
    // 区域资源缺少区域头时 Azure 返回 401，提示里点出区域；保留“认证”字样以便换下一个密钥。
    let bytes = send(builder).await.map_err(|error| {
        if error.contains("认证") {
            "服务拒绝认证，请检查密钥与区域。".into()
        } else {
            error
        }
    })?;
    parse_response(&bytes, request.texts.len())
}

/// 区域名只含字母数字（如 `eastasia`、`westeurope`），统一转小写；空值表示全局资源。
pub fn region(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.len() > 40 || !value.bytes().all(|c| c.is_ascii_alphanumeric()) {
        return Err("Azure 区域只能包含字母和数字，例如 eastasia。".into());
    }
    Ok(value.to_ascii_lowercase())
}

/// 应用语言码转 Translator 语言码；简体中文须为 `zh-Hans`。
fn language(value: &str) -> Result<&'static str, String> {
    match value {
        "zh-CN" => Ok("zh-Hans"),
        "en" => Ok("en"),
        "ja" => Ok("ja"),
        "ko" => Ok("ko"),
        "fr" => Ok("fr"),
        "de" => Ok("de"),
        _ => Err("不支持该目标语言。".into()),
    }
}

#[derive(Deserialize)]
struct Item {
    translations: Vec<Translation>,
}
#[derive(Deserialize)]
struct Translation {
    text: String,
}

/// 返回数组与请求顺序一一对应；数量不符或译文为空时整体拒绝，不把译文错贴到另一个 OCR 框。
fn parse_response(bytes: &[u8], count: usize) -> Result<Vec<String>, String> {
    let items: Vec<Item> = serde_json::from_slice(bytes).map_err(|_| "翻译响应格式不兼容。")?;
    if items.len() != count {
        return Err("翻译结果数量不匹配或为空。".into());
    }
    items
        .into_iter()
        .map(|item| {
            item.translations
                .into_iter()
                .next()
                .map(|t| t.text)
                .filter(|text| !text.trim().is_empty())
                .ok_or_else(|| "翻译结果数量不匹配或为空。".to_string())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_hosts_only() {
        for url in [
            "https://api.cognitive.microsofttranslator.com/translate",
            "https://api-apc.cognitive.microsofttranslator.com/translate",
            "https://api-eur.cognitive.microsofttranslator.com/translate",
            "https://api-nam.cognitive.microsofttranslator.com/translate",
            "https://api.translator.azure.cn/translate",
            "https://my-res.cognitiveservices.azure.com/translator/text/v3.0/translate",
        ] {
            assert!(endpoint(url).is_ok(), "{url}");
        }
        for url in [
            "http://api.cognitive.microsofttranslator.com/translate",
            "https://api.cognitive.microsofttranslator.com/translate?to=en",
            "https://api.cognitive.microsofttranslator.com/detect",
            "https://api.cognitive.microsofttranslator.com.evil.test/translate",
            "https://api-xyz.cognitive.microsofttranslator.com/translate",
            "https://a.b.cognitiveservices.azure.com/translator/text/v3.0/translate",
            "https://my-res.cognitiveservices.azure.com/translate",
            "https://user:pw@api.cognitive.microsofttranslator.com/translate",
        ] {
            assert!(endpoint(url).is_err(), "{url}");
        }
    }

    #[test]
    fn regions_and_languages() {
        assert_eq!(region(" EastAsia ").unwrap(), "eastasia");
        assert_eq!(region("").unwrap(), "");
        assert!(region("east asia").is_err());
        assert!(region("east-asia").is_err());
        assert_eq!(language("zh-CN").unwrap(), "zh-Hans");
        assert_eq!(language("de").unwrap(), "de");
        assert!(language("zh-TW").is_err());
    }

    #[test]
    fn responses_keep_order_and_count() {
        let bytes = br#"[{"detectedLanguage":{"language":"en","score":1.0},"translations":[{"text":"first","to":"zh-Hans"}]},{"translations":[{"text":"second","to":"zh-Hans"}]}]"#;
        assert_eq!(parse_response(bytes, 2).unwrap(), vec!["first", "second"]);
        assert!(parse_response(bytes, 1).is_err());
        assert!(parse_response(br#"[{"translations":[]}]"#, 1).is_err());
        assert!(parse_response(br#"[{"translations":[{"text":" "}]}]"#, 1).is_err());
        assert!(parse_response(br#"{"error":{"code":401000}}"#, 1).is_err());
    }
}
