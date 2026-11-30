//! 详细错误日志：出错时把操作、参数与底层原因链写成一行 `event=… key=value`，
//! 用户把日志文件发来即可定位问题。
//!
//! 约定：
//! - 值含空白、引号、`=` 或非打印字符时写成 `key="…"`（`\\` `\"` `\n` `\r` `\t` 转义），解析见 [`fields`]。
//! - 写入前脱敏（[`redact`]）：用户主目录换成 `~`，URL 查询串与 Bearer 令牌换成 `<redacted>`；
//!   文件路径只保留目录与扩展名（[`Report::path`]）。截图像素、剪贴板与识别文本、窗口标题、密钥不进入日志。
//! - 原因链（[`chain`]）沿 `Error::source()` 展开；遇到 `io::Error` 同时记 `io_kind` 与 `os_error`。
//! - 会话 id（[`session`]）形如 `cap-12`，同一次截图、录屏、长截图或识别的日志都带 `sid=`。
use std::{
    error::Error,
    fmt::{Display, Write as _},
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        OnceLock,
    },
};

/// 单个值的字节上限（按字符边界截断，末尾加 `…`）。
pub const MAX_VALUE: usize = 512;

/// 新会话 id：`{prefix}-{n}`，进程内单调递增。前缀用 `cap` `rec` `scroll` `ocr` `tr`。
pub fn session(prefix: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!("{prefix}-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

fn active() -> &'static std::sync::Mutex<Vec<String>> {
    static ACTIVE: OnceLock<std::sync::Mutex<Vec<String>>> = OnceLock::new();
    ACTIVE.get_or_init(Default::default)
}

/// 进行中的会话登记；随所属会话一起丢弃即注销。panic 与首次出错的环境快照据此记下当时有哪些会话。
#[must_use]
pub struct ActiveSession(String);

impl ActiveSession {
    pub fn id(&self) -> &str {
        &self.0
    }
}

impl Drop for ActiveSession {
    fn drop(&mut self) {
        if let Ok(mut list) = active().lock() {
            if let Some(index) = list.iter().position(|s| *s == self.0) {
                list.remove(index);
            }
        }
    }
}

/// 分配新会话 id 并登记为进行中。
pub fn begin(prefix: &str) -> ActiveSession {
    let id = session(prefix);
    if let Ok(mut list) = active().lock() {
        list.push(id.clone());
    }
    ActiveSession(id)
}

/// 进行中的会话，逗号分隔；没有时为 `none`。锁被占用（如 panic 发生在登记途中）时为 `unknown`。
pub fn active_sessions() -> String {
    match active().try_lock() {
        Ok(list) if list.is_empty() => "none".into(),
        Ok(list) => list.join(","),
        Err(_) => "unknown".into(),
    }
}

/// 需要时给值加引号并转义；超长的值截断。空值写成 `""`。
pub fn quote(value: &str) -> String {
    let value = truncate(value, MAX_VALUE);
    let plain = !value.is_empty()
        && !value
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '"' || c == '=' || c == '\\');
    if plain {
        return value.into_owned();
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{{{:x}}}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn truncate(value: &str, limit: usize) -> std::borrow::Cow<'_, str> {
    if value.len() <= limit {
        return value.into();
    }
    let mut end = limit;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &value[..end]).into()
}

/// 把 `key=value key="quoted value"` 解析为字段（`event=` 之前的时间、级别、目标不在此列）。
/// 无法解析的片段跳过；未闭合的引号取到行尾。
pub fn fields(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        if chars.peek().is_none() {
            return out;
        }
        let mut key = String::new();
        while let Some(&c) = chars.peek() {
            if c == '=' || c.is_whitespace() {
                break;
            }
            key.push(c);
            chars.next();
        }
        if chars.peek() != Some(&'=') {
            continue;
        }
        chars.next();
        let mut value = String::new();
        if chars.peek() == Some(&'"') {
            chars.next();
            while let Some(c) = chars.next() {
                match c {
                    '"' => break,
                    '\\' => match chars.next() {
                        Some('n') => value.push('\n'),
                        Some('r') => value.push('\r'),
                        Some('t') => value.push('\t'),
                        Some('u') if chars.peek() == Some(&'{') => {
                            chars.next();
                            let hex: String = chars.by_ref().take_while(|c| *c != '}').collect();
                            if let Some(c) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                                value.push(c);
                            }
                        }
                        Some(other) => value.push(other),
                        None => break,
                    },
                    c => value.push(c),
                }
            }
        } else {
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() {
                    break;
                }
                value.push(c);
                chars.next();
            }
        }
        out.push((key, value));
    }
}

/// 主目录的几种写法（原样、正斜杠、反斜杠），最长的在前。
fn home_variants() -> &'static [String] {
    static HOME: OnceLock<Vec<String>> = OnceLock::new();
    HOME.get_or_init(|| {
        let Some(home) = dirs::home_dir().map(|p| p.display().to_string()) else {
            return Vec::new();
        };
        home_forms(&home)
    })
}

fn home_forms(home: &str) -> Vec<String> {
    let home = home.trim_end_matches(['/', '\\']);
    // 根目录或过短的主目录（如 `/`）替换会误伤普通路径。
    if home.len() < 3 {
        return Vec::new();
    }
    let mut forms = vec![home.to_string(), home.replace('\\', "/"), home.replace('/', "\\")];
    forms.sort();
    forms.dedup();
    forms
}

/// 写入前脱敏：主目录 → `~`，URL 查询串与 `Bearer` 令牌 → `<redacted>`。
pub fn redact(text: &str) -> String {
    redact_with(text, home_variants())
}

fn redact_with(text: &str, homes: &[String]) -> String {
    let mut text = text.to_string();
    for home in homes {
        text = replace_ignore_ascii_case(&text, home, "~");
    }
    redact_tokens(&text)
}

/// Windows 路径大小写不敏感；非 ASCII 字符要求逐字节相同。
fn replace_ignore_ascii_case(text: &str, needle: &str, with: &str) -> String {
    if needle.is_empty() || text.len() < needle.len() {
        return text.to_string();
    }
    let (hay, pat) = (text.as_bytes(), needle.as_bytes());
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    let mut i = 0;
    while i + pat.len() <= hay.len() {
        if text.is_char_boundary(i) && text.is_char_boundary(i + pat.len()) && hay[i..i + pat.len()].eq_ignore_ascii_case(pat) {
            out.push_str(&text[last..i]);
            out.push_str(with);
            i += pat.len();
            last = i;
        } else {
            i += 1;
        }
    }
    out.push_str(&text[last..]);
    out
}

fn redact_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        // 依次找最早出现的 URL 或 Bearer。
        let url = rest.find("://");
        let bearer = find_ignore_ascii_case(rest, "bearer ");
        let next = match (url, bearer) {
            (Some(u), Some(b)) => Some(u.min(b)),
            (u, b) => u.or(b),
        };
        let Some(at) = next else {
            out.push_str(rest);
            return out;
        };
        let end_of_token = |s: &str| s.find(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == '>' || c == ')').unwrap_or(s.len());
        if Some(at) == bearer {
            let start = at + "bearer ".len();
            out.push_str(&rest[..start]);
            out.push_str("<redacted>");
            rest = &rest[start..];
            rest = &rest[end_of_token(rest)..];
        } else {
            let start = at + 3;
            out.push_str(&rest[..start]);
            rest = &rest[start..];
            let end = end_of_token(rest);
            let url = &rest[..end];
            match url.find(['?', '#']) {
                Some(q) => {
                    // 主机与路径保留，用户信息（user:pass@）与查询串去掉。
                    let host_path = &url[..q];
                    out.push_str(strip_userinfo(host_path));
                    out.push_str("?<redacted>");
                }
                None => out.push_str(strip_userinfo(url)),
            }
            rest = &rest[end..];
        }
    }
}

fn strip_userinfo(url: &str) -> &str {
    let host_end = url.find('/').unwrap_or(url.len());
    match url[..host_end].rfind('@') {
        Some(at) => &url[at + 1..],
        None => url,
    }
}

fn find_ignore_ascii_case(text: &str, needle: &str) -> Option<usize> {
    let (hay, pat) = (text.as_bytes(), needle.as_bytes());
    (0..=hay.len().checked_sub(pat.len())?).find(|&i| hay[i..i + pat.len()].eq_ignore_ascii_case(pat))
}

/// 文件路径脱敏：目录照常脱敏，文件名主体换成 `*`，只留扩展名，如 `~/Pictures/*.png`。
pub fn file_path(path: &Path) -> String {
    let parent = path.parent().map(|p| redact(&p.display().to_string())).unwrap_or_default();
    let name = match path.extension().and_then(|e| e.to_str()) {
        Some(ext) => format!("*.{ext}"),
        None if path.file_name().is_some() => "*".to_string(),
        None => String::new(),
    };
    if parent.is_empty() {
        return name;
    }
    let separator = if parent.contains('\\') && !parent.contains('/') { '\\' } else { '/' };
    format!("{}{separator}{name}", parent.trim_end_matches(['/', '\\']))
}

/// 错误原因链：`外层 <- 内层 <- …`，相邻重复的描述只保留一次。
pub fn chain(error: &(dyn Error + 'static)) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut current = Some(error);
    while let Some(error) = current {
        let text = error.to_string();
        if parts.last() != Some(&text) && !text.is_empty() {
            parts.push(text);
        }
        current = error.source();
        if parts.len() >= 8 {
            break;
        }
    }
    parts.join(" <- ")
}

/// 沿原因链找 `io::Error`，返回 `(kind, os 错误码)`。kind 取最外层的 io 错误；
/// 外层没有错误码时（如 tempfile 把系统错误包成“… at path …”）继续往里找被包住的系统错误。
pub fn io_detail(error: &(dyn Error + 'static)) -> Option<(std::io::ErrorKind, Option<i32>)> {
    let mut kind = None;
    let mut current = Some(error);
    for _ in 0..16 {
        let Some(error) = current else {
            break;
        };
        if let Some(io) = error.downcast_ref::<std::io::Error>() {
            let kind = *kind.get_or_insert(io.kind());
            if let Some(code) = io.raw_os_error() {
                return Some((kind, Some(code)));
            }
            // 自定义 io 错误的 source() 跳过了被包住的错误本身，从 get_ref 进入。
            if let Some(inner) = io.get_ref() {
                current = Some(inner as &(dyn Error + 'static));
                continue;
            }
        }
        current = error.source();
    }
    // 有的包装（tempfile 的 PathError）在 source() 里跳过了内层 io 错误、字段又是私有的，
    // 链上拿不到错误码；std 的系统错误文本固定以 `(os error N)` 结尾，退而从文字里取。
    kind.map(|kind| (kind, os_error_in_text(&error.to_string())))
}

/// 从错误文字中取 `(os error N)` 的 N（取第一个）。
fn os_error_in_text(text: &str) -> Option<i32> {
    let start = text.find("(os error ")? + "(os error ".len();
    let rest = &text[start..];
    let end = rest.find(')')?;
    rest[..end].trim().parse().ok()
}

/// Windows 路径分隔符写成 `/`（Windows 同样认），避免转义后满屏反斜杠。
/// Debug 格式留下的成对反斜杠合成一个 `/`，单个反斜杠也换成 `/`；转义引号的反斜杠保留。
pub fn forward_slashes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some('"') => out.push('\\'),
            Some('\\') => {
                chars.next();
                out.push('/');
            }
            _ => out.push('/'),
        }
    }
    out
}

/// 只在 Windows 上换分隔符：其他系统的路径不含反斜杠，文本里的反斜杠另有含义。
/// 说明文字按 [`forward_slashes`] 处理；路径字段本身是原始路径，逐个替换（保住 UNC 的 `//server`）。
fn native_slashes(text: String, raw_path: bool) -> String {
    match (cfg!(windows), raw_path) {
        (false, _) => text,
        (true, true) => text.replace('\\', "/"),
        (true, false) => forward_slashes(&text),
    }
}

/// 一条结构化日志。字段按添加顺序输出，`event` 总在最前，`at`（调用位置）在最后。
#[must_use = "调用 error()/warn()/info() 才会写日志"]
pub struct Report {
    event: String,
    fields: Vec<(&'static str, String)>,
    /// `None`：不输出 `at`（见 [`Report::without_location`]）。
    at: Option<&'static std::panic::Location<'static>>,
}

/// 开始一条日志：`event` 为代码常量，如 `gpui.capture_failed`、`core.font_read_failed`。
#[track_caller]
pub fn report(event: &str) -> Report {
    Report {
        event: event.to_string(),
        fields: Vec::new(),
        at: Some(std::panic::Location::caller()),
    }
}

impl Report {
    /// 不写 `at`：记录本身已带位置（如 panic 的 `location`、调用栈帧），日志器内部的调用位置只是噪声。
    pub fn without_location(mut self) -> Self {
        self.at = None;
        self
    }

    /// 数字、枚举等不含用户数据的值（仍会按需加引号）。
    pub fn field(mut self, key: &'static str, value: impl Display) -> Self {
        self.fields.push((key, quote(&value.to_string())));
        self
    }

    /// 可选字段：`None` 时不输出。
    pub fn some(self, key: &'static str, value: Option<impl Display>) -> Self {
        match value {
            Some(value) => self.field(key, value),
            None => self,
        }
    }

    /// 会话 id。
    pub fn sid(self, sid: &str) -> Self {
        self.field("sid", sid)
    }

    /// 自由文本（错误提示、外部返回的说明）：先脱敏再写入。
    pub fn text(mut self, key: &'static str, value: &str) -> Self {
        self.fields.push((key, quote(&native_slashes(redact(value), false))));
        self
    }

    /// 提示文本，等同 `text("message", …)`。
    pub fn message(self, value: impl Display) -> Self {
        self.text("message", &value.to_string())
    }

    /// 文件路径：只保留脱敏后的目录与扩展名。
    pub fn path(mut self, key: &'static str, path: &Path) -> Self {
        self.fields.push((key, quote(&native_slashes(file_path(path), true))));
        self
    }

    /// 目录路径：完整写入（主目录换成 `~`）。
    pub fn dir(mut self, key: &'static str, path: &Path) -> Self {
        self.fields.push((key, quote(&native_slashes(redact(&path.display().to_string()), true))));
        self
    }

    /// 底层错误：原因链写入 `cause`，链上有 io 错误时再写 `io_kind` 与 `os_error`。
    pub fn cause(self, error: &(dyn Error + 'static)) -> Self {
        let mut this = self.text("cause", &chain(error));
        if let Some((kind, code)) = io_detail(error) {
            this = this.field("io_kind", format!("{kind:?}")).some("os_error", code);
        }
        this
    }

    /// 拼成日志行（不含时间、级别与目标）。
    pub fn line(&self) -> String {
        let mut line = format!("event={}", self.event);
        for (key, value) in &self.fields {
            let _ = write!(line, " {key}={value}");
        }
        if let Some(at) = self.at {
            let file = at.file().rsplit(['/', '\\']).next().unwrap_or("");
            let _ = write!(line, " at={file}:{}", at.line());
        }
        line
    }

    pub fn error(self) {
        log::error!("{}", self.line());
    }

    pub fn warn(self) {
        log::warn!("{}", self.line());
    }

    pub fn info(self) {
        log::info!("{}", self.line());
    }

    pub fn debug(self) {
        log::debug!("{}", self.line());
    }
}

/// 在出错点记录底层原因并返回原来的用户提示，函数签名保持 `Result<_, String>`：
/// `.map_err(|e| fail("core.font_read_failed", "读取字体失败。", e))?`
#[track_caller]
pub fn fail<E: Error + 'static>(event: &str, message: &str, error: E) -> String {
    report(event).message(message).cause(&error).warn();
    message.to_string()
}

/// 文件操作失败：记录阶段、脱敏路径与 io 原因，返回系统错误文本（与原先 `e.to_string()` 一致）。
#[track_caller]
pub fn fail_io(event: &str, stage: &str, path: &Path, error: std::io::Error) -> String {
    report(event).field("stage", stage).path("path", path).cause(&error).warn();
    error.to_string()
}

/// 同 [`fail`]，原因只有文字（如外部库返回的 `String`）。
#[track_caller]
pub fn fail_text(event: &str, message: &str, cause: impl Display) -> String {
    report(event).message(message).text("cause", &cause.to_string()).warn();
    message.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_round_trips_through_the_parser() {
        let tricky = "拒绝访问。 (os error 5) \"x\"=y\\z\nnext\u{1}";
        let line = format!("event=gpui.x a=1 b={} c={} d=", quote(tricky), quote(""));
        let parsed = fields(&line);
        assert_eq!(parsed[0], ("event".into(), "gpui.x".into()));
        assert_eq!(parsed[1], ("a".into(), "1".into()));
        assert_eq!(parsed[2].1, tricky);
        assert_eq!(parsed[3].1, "");
        assert_eq!(parsed[4], ("d".into(), "".into()));
        assert_eq!(quote("plain_value-1.5"), "plain_value-1.5");
        assert!(quote(&"长".repeat(400)).ends_with('…'));
        assert!(quote(&"长".repeat(400)).len() <= MAX_VALUE + 4);
    }

    #[test]
    fn unterminated_quotes_and_stray_words_are_tolerated() {
        let parsed = fields("word event=a b=\"open ended");
        assert_eq!(parsed, vec![("event".into(), "a".into()), ("b".into(), "open ended".into())]);
    }

    #[test]
    fn home_directory_urls_and_tokens_are_redacted() {
        let homes = home_forms(r"C:\Users\Alice");
        let text = r"无法写入 c:\users\alice\Pictures\a.png 与 C:/Users/Alice/x，https://bob:pw@api.example.com/v1/ocr?key=SECRET#f 授权 Bearer abc.def 结束";
        let out = redact_with(text, &homes);
        assert!(!out.to_lowercase().contains("alice"), "{out}");
        assert!(out.contains(r"~\Pictures\a.png") && out.contains("~/x"), "{out}");
        assert!(out.contains("https://api.example.com/v1/ocr?<redacted>"), "{out}");
        assert!(!out.contains("SECRET") && !out.contains("pw@") && !out.contains("abc.def"), "{out}");
        assert!(out.ends_with("Bearer <redacted> 结束"), "{out}");
        assert!(home_forms("/").is_empty());
        assert_eq!(redact_with("/home/bo/x and /home/bob", &home_forms("/home/bob")), "/home/bo/x and ~");
    }

    #[test]
    fn windows_separators_become_forward_slashes() {
        assert_eq!(forward_slashes(r"C:\snap\a.png"), "C:/snap/a.png");
        // Debug 格式的路径（反斜杠成对）。
        assert_eq!(
            forward_slashes(r#"拒绝访问。 (os error 5) at path "C:\\snap\\.tmp1""#),
            r#"拒绝访问。 (os error 5) at path "C:/snap/.tmp1""#
        );
        // 转义引号的反斜杠保留。
        assert_eq!(forward_slashes(r#"say \"hi\""#), r#"say \"hi\""#);
        // 说明文字里的成对反斜杠视为 Debug 转义；原始路径字段逐个替换，UNC 仍是 `//server`。
        assert_eq!(forward_slashes(r"\\\\server\\share"), "//server/share");
        #[cfg(windows)]
        assert_eq!(native_slashes(r"\\server\share".into(), true), "//server/share");
        let parsed = fields(&format!("v={}", quote(&forward_slashes(r"C:\new folder\x"))));
        assert_eq!(parsed[0].1, "C:/new folder/x");
        #[cfg(windows)]
        {
            let line = report("core.test").path("path", Path::new(r"C:\snap-test\secret.png")).line();
            assert!(line.contains("path=C:/snap-test/*.png "), "{line}");
        }
    }

    #[test]
    fn file_paths_keep_only_directory_and_extension() {
        assert_eq!(file_path(Path::new("/tmp/secret name.png")), "/tmp/*.png");
        assert_eq!(file_path(Path::new("noext")), "*");
    }

    #[derive(Debug)]
    struct Outer(std::io::Error);
    impl Display for Outer {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("保存失败")
        }
    }
    impl Error for Outer {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            Some(&self.0)
        }
    }

    /// 与 tempfile 3 的 `PathError` 相同：Display 带内层文字，source() 跳过内层 io 错误。
    #[derive(Debug)]
    struct HidingPathError(std::io::Error);
    impl Display for HidingPathError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{} at path \"C:\\\\.tmp1\"", self.0)
        }
    }
    impl Error for HidingPathError {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            self.0.source()
        }
    }

    #[test]
    fn cause_chain_and_io_codes_are_recorded() {
        let error = Outer(std::io::Error::from_raw_os_error(5));
        let line = report("core.test").sid("cap-3").field("width", 2560).cause(&error).line();
        let parsed: std::collections::HashMap<_, _> = fields(&line).into_iter().collect();
        assert_eq!(parsed["event"], "core.test");
        assert_eq!(parsed["sid"], "cap-3");
        assert_eq!(parsed["width"], "2560");
        assert!(parsed["cause"].starts_with("保存失败 <- "), "{line}");
        assert_eq!(parsed["os_error"], "5");
        assert!(parsed.contains_key("io_kind"));
        assert!(parsed["at"].starts_with("report.rs:"), "{line}");
        let bare = report("core.test").field("index", 3).without_location().line();
        assert_eq!(bare, "event=core.test index=3");
        let plain = std::io::Error::other("x");
        assert_eq!(io_detail(&plain).map(|d| d.1), Some(None));
        // tempfile 的写法：外层自定义 io 错误包住带错误码的系统错误。
        let wrapped = std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            std::io::Error::from_raw_os_error(5),
        );
        assert_eq!(io_detail(&wrapped), Some((std::io::ErrorKind::PermissionDenied, Some(5))));
        let line = report("core.test").cause(&Outer(wrapped)).line();
        assert!(line.contains(" os_error=5 "), "{line}");
        // tempfile 的 PathError：source() 跳过内层 io 错误，只能从文字里取错误码。
        let hidden = std::io::Error::new(
            std::io::ErrorKind::Other,
            HidingPathError(std::io::Error::from_raw_os_error(1314)),
        );
        assert_eq!(io_detail(&hidden).and_then(|d| d.1), Some(1314));
        let line = report("core.test").cause(&hidden).line();
        assert!(line.contains(" os_error=1314 "), "{line}");
        assert_eq!(os_error_in_text("no code here"), None);
        assert_eq!(os_error_in_text("x (os error -3) y"), Some(-3));
    }

    #[test]
    fn fail_returns_the_user_message() {
        let message = fail("core.test", "读取字体失败。", std::io::Error::other("boom"));
        assert_eq!(message, "读取字体失败。");
        assert_eq!(fail_text("core.test", "失败。", "detail"), "失败。");
    }

    #[test]
    fn sessions_are_unique() {
        let (a, b) = (session("cap"), session("cap"));
        assert!(a.starts_with("cap-") && a != b);
        let guard = begin("rec");
        let id = guard.id().to_string();
        assert!(active_sessions().split(',').any(|s| s == id));
        drop(guard);
        assert!(!active_sessions().split(',').any(|s| s == id));
    }
}
