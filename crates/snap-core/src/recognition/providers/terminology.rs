//! 大模型术语保护：代码、URL、占位符和常见变量先替换，返回后严格校验并原样恢复。
pub struct ProtectedText {
    pub text: String,
    tokens: Vec<(String, String)>,
}
impl ProtectedText {
    pub fn new(source: &str) -> Self {
        Self::build(source, false)
    }
    /// 识别得到的原文：数字后的短单位（`0.1 uF`、`10kO`）留给模型按上下文修正，不换成占位符。
    pub fn from_ocr(source: &str) -> Self {
        Self::build(source, true)
    }
    fn build(source: &str, ocr: bool) -> Self {
        let prefix = format!("SDKEEP{}", &blake3::hash(source.as_bytes()).to_hex()[..16]);
        let mut value = Self {
            text: String::new(),
            tokens: Vec::new(),
        };
        let mut rest = source;
        while !rest.is_empty() {
            let special = if rest.starts_with('`') {
                let ticks = rest.chars().take_while(|c| *c == '`').count();
                rest[ticks..]
                    .find(&"`".repeat(ticks))
                    .map(|end| ticks + end + ticks)
            } else if rest.starts_with("https://") || rest.starts_with("http://") {
                Some(rest.find(char::is_whitespace).unwrap_or(rest.len()))
            } else if rest.starts_with('{') {
                rest.find('}').map(|end| end + 1)
            } else {
                None
            };
            if let Some(end) = special {
                let token = format!("{prefix}N{}X", value.tokens.len());
                value.text.push_str(&token);
                value.tokens.push((token, rest[..end].into()));
                rest = &rest[end..];
            } else {
                let length = rest
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .map(char::len_utf8)
                    .sum::<usize>();
                let word = &rest[..length];
                let before = &source[..source.len() - rest.len()];
                if length > 1
                    && !(ocr && is_unit(before, word))
                    && (word.contains('_')
                        || word.chars().skip(1).any(|c| c.is_ascii_uppercase())
                            && word.chars().any(|c| c.is_ascii_lowercase()))
                {
                    let token = format!("{prefix}N{}X", value.tokens.len());
                    value.text.push_str(&token);
                    value.tokens.push((token, word.into()));
                    rest = &rest[length..];
                } else {
                    let end = if length > 0 {
                        length
                    } else {
                        rest.chars().next().unwrap().len_utf8()
                    };
                    value.text.push_str(&rest[..end]);
                    rest = &rest[end..];
                }
            }
        }
        value
    }
    pub fn restore(&self, mut text: String) -> Result<String, String> {
        for (token, original) in &self.tokens {
            if text.matches(token).count() != 1 {
                return Err("服务未保留受保护术语，请缩小选区或更换模型。".into());
            }
            text = text.replace(token, original);
        }
        Ok(text)
    }
}

/// `word` 是否为紧跟数字（可隔一个空格）、以字母开头的 1～3 个字符（`kS2` 是认错的 kΩ）；
/// 数字也可能连在 `word` 开头。
fn is_unit(before: &str, word: &str) -> bool {
    let unit = word.trim_start_matches(|c: char| c.is_ascii_digit());
    let after_number = unit.len() < word.len()
        || before.strip_suffix(' ').unwrap_or(before).ends_with(|c: char| c.is_ascii_digit());
    after_number && (1..=3).contains(&unit.len()) && !unit.contains('_')
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn terms_round_trip_and_missing_tokens_fail() {
        let source = "打开 https://example.com/a 并运行 `let foo = 1` {name} userId user_name";
        let protected = ProtectedText::new(source);
        assert!(!protected.text.contains("example.com"));
        assert_eq!(protected.restore(protected.text.clone()).unwrap(), source);
        assert!(protected.restore("lost".into()).is_err());
    }
    #[test]
    fn recognized_units_stay_visible_to_the_model() {
        let source = "a 0.1uF cap, 10 kS2 and 5 mV on userId, uF";
        assert!(!ProtectedText::new(source).text.contains("kS2"));
        let protected = ProtectedText::from_ocr(source);
        assert!(protected.text.starts_with("a 0.1uF cap, 10 kS2 and 5 mV on SDKEEP"));
        assert!(!protected.text.contains("userId"));
        assert_eq!(protected.restore(protected.text.clone()).unwrap(), source);
    }
}
