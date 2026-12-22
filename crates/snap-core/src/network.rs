//! 在线 OCR、翻译、资源下载与应用更新共用的出站代理。
//!
//! 设置里填了代理就只走该代理，留空时沿用系统代理与环境变量。本机和内网地址（如 Ollama）始终直连：
//! 代理程序通常访问不到用户的内网，系统代理的例外列表也不一定包含它们。
use reqwest::Proxy;
use std::{net::IpAddr, sync::RwLock};
use url::{Host, Url};

static PROXY: RwLock<String> = RwLock::new(String::new());

/// 设置加载、保存或导入后由外壳调用；空串表示沿用系统代理。
pub fn set_proxy(value: &str) {
    let mut proxy = PROXY.write().unwrap_or_else(|e| e.into_inner());
    if *proxy != value {
        *proxy = value.to_owned();
    }
}

/// 一次请求的出口；客户端按它缓存，改了代理后下一次请求就用新客户端。
#[derive(Clone, Debug, PartialEq)]
pub enum Route {
    Direct,
    System,
    Proxy(String),
}

impl Route {
    /// 访问公网地址时的出口。
    pub fn external() -> Self {
        let proxy = PROXY.read().unwrap_or_else(|e| e.into_inner());
        if proxy.is_empty() {
            Self::System
        } else {
            Self::Proxy(proxy.clone())
        }
    }

    pub fn to(url: &Url) -> Self {
        if is_local(url) {
            Self::Direct
        } else {
            Self::external()
        }
    }

    pub fn apply(&self, builder: reqwest::ClientBuilder) -> Result<reqwest::ClientBuilder, String> {
        Ok(match self {
            Self::Direct => builder.no_proxy(),
            Self::System => builder,
            Self::Proxy(value) => builder.proxy(proxy(value)?),
        })
    }

    pub fn apply_blocking(
        &self,
        builder: reqwest::blocking::ClientBuilder,
    ) -> Result<reqwest::blocking::ClientBuilder, String> {
        Ok(match self {
            Self::Direct => builder.no_proxy(),
            Self::System => builder,
            Self::Proxy(value) => builder.proxy(proxy(value)?),
        })
    }
}

fn proxy(value: &str) -> Result<Proxy, String> {
    Proxy::all(value).map_err(|_| "代理地址无效。".into())
}

/// 本机、局域网与链路本地地址。域名不解析，只认 `localhost`。
fn is_local(url: &Url) -> bool {
    let ip = match url.host() {
        Some(Host::Domain(name)) => return name == "localhost" || name.ends_with(".localhost"),
        Some(Host::Ipv4(ip)) => IpAddr::V4(ip),
        Some(Host::Ipv6(ip)) => IpAddr::V6(ip),
        None => return false,
    };
    match ip {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_services_bypass_the_proxy() {
        for local in [
            "http://localhost:11434/v1",
            "http://127.0.0.1:11434",
            "http://[::1]:8080",
            "http://192.168.1.20:8000",
            "http://10.0.0.5",
            "http://[fd00::1]",
        ] {
            assert!(is_local(&Url::parse(local).unwrap()), "{local}");
        }
        for external in ["https://api.openai.com/v1", "https://8.8.8.8", "https://localhost.example.com"] {
            assert!(!is_local(&Url::parse(external).unwrap()), "{external}");
        }
    }

    #[test]
    fn invalid_proxies_are_reported_and_valid_ones_build() {
        for value in ["http://127.0.0.1:7890", "socks5h://user:pw@127.0.0.1:1080"] {
            assert!(Route::Proxy(value.into()).apply(reqwest::Client::builder()).is_ok(), "{value}");
        }
        assert!(Route::Proxy("http://".into()).apply(reqwest::Client::builder()).is_err());
    }
}
