//! 应用版本发现：找出比当前版本新、且带固定更新清单的应用发布。
//!
//! 先读静态渠道索引，不消耗 GitHub API 限额（未认证时每个 IP 每小时 60 次，共用出口的网络很快用完）：
//! 1. 官网（GitHub Pages）上的 `updates/{stable,preview}.json`，由 `scripts/distribute/update-channels.mjs` 在部署时生成；
//! 2. 正式版渠道再试 `releases/latest/download/updater.json`（github.com 的跳转，不走 API；设置了镜像时也经镜像）；
//! 3. 都失败才回退到 GitHub API 的发布列表。
//!
//! 索引只提供版本号，清单地址按版本固定拼出，索引或镜像被篡改也只能指向本仓库同版本的附件，签名照常校验。
//! 同一仓库还发布翻译模型/引擎等资源，只匹配 SemVer 标签与固定清单地址；测试版是否纳入由调用方决定。
//! 下载与签名校验：用这里的 `download`（断点续传、镜像）与 `package`
//! （读取固定清单、校验地址与 minisign 签名）。安装（运行 NSIS 安装器或替换独立 EXE）由外壳完成。
pub mod download;
pub mod package;
use download::Network;
use reqwest::{StatusCode, Url};
use semver::Version;
use serde::Deserialize;
use std::time::Duration;

/// 在当前线程上运行异步下载（调用方在后台线程）；reqwest 需要带 IO 与计时器的 tokio 运行时。
pub fn block_on<F: std::future::Future>(future: F) -> Result<F::Output, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("无法启动更新下载：{e}"))?;
    Ok(runtime.block_on(future))
}

pub const REPOSITORY: &str = "bitdan/snap-desk";
/// 官网上的渠道索引目录（见 `scripts/distribute/update-channels.mjs`）。
pub const CHANNELS: &str = "https://bitdan.github.io/snap-desk/updates";
/// 渠道索引只有几十字节；API 发布列表每页可达数 MiB。
const MAX_INDEX: usize = 64 * 1024;
const MAX_LISTING: usize = 8 * 1024 * 1024;

#[derive(Deserialize)]
pub struct ReleaseAsset {
    pub name: String,
    pub browser_download_url: String,
}
#[derive(Deserialize)]
pub struct Release {
    pub tag_name: String,
    pub draft: bool,
    pub prerelease: bool,
    pub assets: Vec<ReleaseAsset>,
    #[serde(default)]
    pub body: Option<String>,
}

/// 仅匹配应用 SemVer 标签和固定清单名称，跳过翻译模型/引擎等独立发布。返回版本与清单地址。
pub fn candidate(
    release: &Release,
    current: &Version,
    include_preview: bool,
) -> Option<(Version, String)> {
    if release.draft {
        return None;
    }
    let version = Version::parse(release.tag_name.strip_prefix('v')?).ok()?;
    if version <= *current || (!include_preview && (release.prerelease || !version.pre.is_empty()))
    {
        return None;
    }
    let expected = format!(
        "https://github.com/{REPOSITORY}/releases/download/{}/updater.json",
        release.tag_name
    );
    release
        .assets
        .iter()
        .find(|asset| asset.name == "updater.json" && asset.browser_download_url == expected)
        .map(|_| (version, expected))
}

/// 候选版本的发布页；没有候选版本时打开最新发布。版本号来自已校验的清单，只含 SemVer 字符。
pub fn release_page(version: Option<&str>) -> String {
    match version {
        Some(version) => format!("https://github.com/{REPOSITORY}/releases/tag/v{version}"),
        None => format!("https://github.com/{REPOSITORY}/releases/latest"),
    }
}

/// 在浏览器中打开发布页；版本号须为合法 SemVer（不接受任意地址）。
pub fn open_release_page(version: Option<&str>) -> Result<(), String> {
    if let Some(version) = version {
        Version::parse(version).map_err(|_| "版本号无效。".to_string())?;
    }
    crate::platform::open_trusted(&release_page(version))
}

/// 找到的新版本。
pub struct Found {
    pub version: Version,
    /// 固定的更新清单地址（安装流程使用）。
    pub manifest: String,
    pub notes: Option<String>,
}

/// 固定的更新清单地址。
fn manifest_url(version: &Version) -> String {
    format!("https://github.com/{REPOSITORY}/releases/download/v{version}/updater.json")
}

#[derive(Deserialize)]
struct Index {
    version: String,
}

/// 解析渠道索引（也接受完整的 updater.json，只取其中的版本）；正式版渠道不接受测试版本。
/// 返回比当前版本新的版本，已是最新时为 None。
fn from_index(
    bytes: &[u8],
    current: &Version,
    include_preview: bool,
) -> Result<Option<Found>, String> {
    let index: Index =
        serde_json::from_slice(bytes).map_err(|_| "更新渠道格式无效。".to_string())?;
    let version = Version::parse(index.version.trim_start_matches('v'))
        .map_err(|_| "更新渠道版本无效。".to_string())?;
    if !include_preview && !version.pre.is_empty() {
        return Err("正式版渠道给出了测试版本。".into());
    }
    Ok((version > *current).then(|| Found {
        manifest: manifest_url(&version),
        version,
        notes: None,
    }))
}

/// 静态索引的尝试顺序：官网索引；正式版渠道再试 GitHub 的最新清单跳转，以及它的镜像地址。
fn index_routes(network: &Network, include_preview: bool) -> Vec<Url> {
    let channel = if include_preview { "preview" } else { "stable" };
    let mut routes: Vec<Url> = Url::parse(&format!("{CHANNELS}/{channel}.json"))
        .into_iter()
        .collect();
    if !include_preview {
        if let Ok(latest) = Url::parse(&format!(
            "https://github.com/{REPOSITORY}/releases/latest/download/updater.json"
        )) {
            let mirrored = network.mirrored(&latest);
            routes.push(latest);
            routes.extend(mirrored);
        }
    }
    routes
}

/// 读取小文件；403/429 视为 GitHub 限流并给出办法。
async fn fetch_small(client: &reqwest::Client, url: &Url, limit: usize) -> Result<Vec<u8>, String> {
    let response = client
        .get(url.clone())
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = response.status();
    if status == StatusCode::FORBIDDEN || status == StatusCode::TOO_MANY_REQUESTS {
        return Err(
            "GitHub 接口访问次数已达上限，请稍后重试，或在“设置 → 通用”中填写网络代理。".into(),
        );
    }
    if !status.is_success() {
        return Err(format!("服务器返回 HTTP {}", status.as_u16()));
    }
    if response.content_length().is_some_and(|n| n > limit as u64) {
        return Err("响应过大。".into());
    }
    let bytes = response.bytes().await.map_err(|e| e.to_string())?;
    if bytes.len() > limit {
        return Err("响应过大。".into());
    }
    Ok(bytes.to_vec())
}

/// 阻塞查询（在后台线程调用）：先读静态渠道索引，全部失败才回退到 GitHub API 的发布列表。
pub fn latest(
    current: &Version,
    include_preview: bool,
    network: &Network,
) -> Result<Option<Found>, String> {
    let client = network.client(Some(Duration::from_secs(30)))?;
    block_on(async {
        for route in index_routes(network, include_preview) {
            let result = match fetch_small(&client, &route, MAX_INDEX).await {
                Ok(bytes) => from_index(&bytes, current, include_preview),
                Err(error) => Err(error),
            };
            match result {
                Ok(found) => return Ok(found),
                Err(error) => log::warn!(
                    "event=app_update.channel_failed module=updater host={} reason={error}",
                    route.host_str().unwrap_or("")
                ),
            }
        }
        from_api(&client, current, include_preview).await
    })?
}

/// 回退：分页读取 GitHub API 的发布列表，取最新的候选。
async fn from_api(
    client: &reqwest::Client,
    current: &Version,
    include_preview: bool,
) -> Result<Option<Found>, String> {
    let mut newest: Option<Found> = None;
    // 同仓库还发布模型资源，需要分页，不能依赖 /latest 或列表第一项。
    for page in 1..=20 {
        let url = Url::parse(&format!(
            "https://api.github.com/repos/{REPOSITORY}/releases?per_page=100&page={page}"
        ))
        .map_err(|_| "检查更新失败。".to_string())?;
        let bytes = fetch_small(client, &url, MAX_LISTING)
            .await
            .map_err(|e| format!("检查更新失败：{e}"))?;
        let releases: Vec<Release> =
            serde_json::from_slice(&bytes).map_err(|_| "更新列表格式无效。".to_string())?;
        for release in &releases {
            if let Some((version, manifest)) = candidate(release, current, include_preview) {
                if newest.as_ref().is_none_or(|old| version > old.version) {
                    newest = Some(Found {
                        version,
                        manifest,
                        notes: release.body.clone(),
                    });
                }
            }
        }
        if releases.len() < 100 {
            break;
        }
        if page == 20 {
            return Err("更新列表超出查询范围，请稍后重试。".into());
        }
    }
    Ok(newest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, prerelease: bool) -> Release {
        Release {
            tag_name: tag.into(),
            draft: false,
            prerelease,
            assets: vec![ReleaseAsset {
                name: "updater.json".into(),
                browser_download_url: format!(
                    "https://github.com/{REPOSITORY}/releases/download/{tag}/updater.json"
                ),
            }],
            body: None,
        }
    }

    #[test]
    fn release_page_points_at_the_candidate_or_latest_release() {
        assert_eq!(
            release_page(Some("0.2.6-beta.2")),
            format!("https://github.com/{REPOSITORY}/releases/tag/v0.2.6-beta.2")
        );
        assert_eq!(
            release_page(None),
            format!("https://github.com/{REPOSITORY}/releases/latest")
        );
    }

    #[test]
    fn channels_use_semver_and_ignore_resource_releases() {
        let current = Version::parse("0.2.0-beta.2").unwrap();
        assert!(candidate(&release("v0.2.0-beta.10", true), &current, false).is_none());
        assert!(candidate(&release("v0.2.0-beta.10", true), &current, true).is_some());
        assert!(candidate(&release("v0.2.0", false), &current, false).is_some());
        assert!(candidate(&release("v0.1.9", false), &current, false).is_none());
        assert!(candidate(&release("translation-engine-v3", true), &current, true).is_none());
        let mut forged = release("v0.2.1", false);
        forged.assets[0].browser_download_url = "https://example.com/updater.json".into();
        assert!(candidate(&forged, &current, true).is_none());
        forged = release("v0.2.1", false);
        forged.draft = true;
        assert!(candidate(&forged, &current, true).is_none());
    }

    #[test]
    fn channel_index_gives_a_fixed_manifest_for_newer_versions() {
        let current = Version::parse("0.3.2").unwrap();
        let found = from_index(br#"{"version":"0.3.3-beta.1"}"#, &current, true)
            .unwrap()
            .unwrap();
        assert_eq!(found.version, Version::parse("0.3.3-beta.1").unwrap());
        assert_eq!(
            found.manifest,
            format!("https://github.com/{REPOSITORY}/releases/download/v0.3.3-beta.1/updater.json")
        );
        // 完整的 updater.json 也能当索引读；不比当前新时为已是最新。
        let manifest = br#"{"version":"v0.3.2","notes":"x","platforms":{}}"#;
        assert!(from_index(manifest, &current, false).unwrap().is_none());
        // 正式版渠道拒绝测试版本；格式不对的索引报错，换下一个地址。
        assert!(from_index(br#"{"version":"0.3.3-beta.1"}"#, &current, false).is_err());
        assert!(from_index(br#"{"version":"../evil"}"#, &current, true).is_err());
        assert!(from_index(b"<html>", &current, true).is_err());
    }

    #[test]
    fn static_routes_try_pages_then_github_and_the_mirror() {
        let network = Network::from_settings(&crate::settings::UpdateNetwork {
            mirror: "https://mirror.example/".into(),
            proxy: String::new(),
        })
        .unwrap();
        let latest =
            format!("https://github.com/{REPOSITORY}/releases/latest/download/updater.json");
        let stable: Vec<String> = index_routes(&network, false)
            .iter()
            .map(|u| u.to_string())
            .collect();
        assert_eq!(
            stable,
            [
                format!("{CHANNELS}/stable.json"),
                latest.clone(),
                format!("https://mirror.example/{latest}"),
            ]
        );
        let preview: Vec<String> = index_routes(&network, true)
            .iter()
            .map(|u| u.to_string())
            .collect();
        assert_eq!(preview, [format!("{CHANNELS}/preview.json")]);
    }

    #[test]
    fn release_bodies_are_optional_in_the_listing() {
        let json = r#"[{"tag_name":"v9.0.0","draft":false,"prerelease":false,"assets":[]}]"#;
        let releases: Vec<Release> = serde_json::from_str(json).unwrap();
        assert!(releases[0].body.is_none());
    }
}
