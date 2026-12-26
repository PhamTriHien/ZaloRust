use std::time::Duration;

use reqwest::Client;
use serde::Deserialize;
use url::Url;

use crate::error::{Result, ZaloError};
use crate::http::ensure_rustls_provider;
use crate::models::ClientUpdateInfo;

pub const GITHUB_RELEASES_LATEST_API: &str =
    "https://api.github.com/repos/PhamTriHien/ZaloRust/releases/latest";
pub const GITHUB_RELEASES_FALLBACK_URL: &str =
    "https://github.com/PhamTriHien/ZaloRust/releases/latest";

#[derive(Debug, Clone, Deserialize)]
pub struct GitHubReleaseAsset {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub browser_download_url: String,
}

#[derive(Debug, Clone, Deserialize)]
struct GitHubReleasePayload {
    #[serde(default)]
    tag_name: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GitHubReleaseAsset>,
}

pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?.trim();
    if core.is_empty() {
        return None;
    }
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

pub fn is_newer_version(latest: &str, current: &str) -> bool {
    match (parse_semver(latest), parse_semver(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

pub fn select_platform_download_url(
    assets: &[GitHubReleaseAsset],
    release_html_url: &str,
    os: &str,
    arch: &str,
) -> String {
    let preferred_suffixes: &[&str] = match (os, arch) {
        ("windows", "x86_64") => &["-windows-x86_64-setup.exe", "-windows-x86_64.zip"],
        ("windows", "aarch64") => &["-windows-aarch64.zip"],
        ("macos", "aarch64") => &["-macos-arm64.dmg", "-macos-arm64.tar.gz"],
        ("macos", "x86_64") => &["-macos-x86_64.dmg", "-macos-x86_64.tar.gz"],
        ("linux", "x86_64") => &["-linux-x86_64.deb", "-linux-x86_64.tar.gz"],
        _ => &[],
    };

    for suffix in preferred_suffixes {
        if let Some(asset) = assets.iter().find(|a| {
            !a.browser_download_url.trim().is_empty()
                && a.name.to_ascii_lowercase().ends_with(suffix)
        }) {
            return asset.browser_download_url.trim().to_string();
        }
    }

    let html = release_html_url.trim();
    if !html.is_empty() {
        html.to_string()
    } else {
        GITHUB_RELEASES_FALLBACK_URL.to_string()
    }
}

fn summarize_release_body(body: &str) -> String {
    let mut lines = Vec::new();
    for raw_line in body.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('#')
            || trimmed.starts_with("```")
            || trimmed.starts_with("**Full Changelog**")
        {
            continue;
        }
        let cleaned = trimmed
            .trim_start_matches(['-', '*', '•', ' '])
            .replace("**", "")
            .replace('`', "");
        let cleaned = cleaned.trim();
        if !cleaned.is_empty() {
            lines.push(cleaned.to_string());
        }
        if lines.len() >= 2 {
            break;
        }
    }
    let joined = lines.join(" • ");
    if joined.chars().count() > 220 {
        let mut out: String = joined.chars().take(217).collect();
        out.push_str("...");
        out
    } else {
        joined
    }
}

pub fn parse_github_release_update(
    payload: &serde_json::Value,
    current_version: &str,
    os: &str,
    arch: &str,
) -> Result<ClientUpdateInfo> {
    let release: GitHubReleasePayload = serde_json::from_value(payload.clone())?;
    let raw_tag = if !release.tag_name.trim().is_empty() {
        release.tag_name.trim()
    } else {
        release.name.trim()
    };
    let clean_ver = raw_tag.trim_start_matches(['v', 'V']).trim().to_string();
    let display_tag = if clean_ver.is_empty() {
        String::new()
    } else {
        format!("v{clean_ver}")
    };
    let release_url = if release.html_url.trim().is_empty() {
        GITHUB_RELEASES_FALLBACK_URL.to_string()
    } else {
        release.html_url.trim().to_string()
    };

    let has_update =
        !release.draft && !release.prerelease && is_newer_version(raw_tag, current_version);
    let update_url = if has_update {
        select_platform_download_url(&release.assets, &release_url, os, arch)
    } else {
        String::new()
    };
    let description = if has_update {
        summarize_release_body(&release.body)
    } else {
        String::new()
    };

    Ok(ClientUpdateInfo {
        error_code: 0,
        has_update,
        update_url,
        update_version: clean_ver,
        update_version_text: display_tag,
        description,
        extra: serde_json::json!({
            "release_url": release_url,
            "current_version": current_version.trim_start_matches(['v', 'V']),
        }),
        ..Default::default()
    })
}

pub async fn check_github_release_update(
    current_version: &str,
    proxy_url: Option<&str>,
) -> Result<ClientUpdateInfo> {
    check_github_release_update_from_url(
        GITHUB_RELEASES_LATEST_API,
        current_version,
        proxy_url,
    )
    .await
}

pub async fn check_github_release_update_from_url(
    endpoint: &str,
    current_version: &str,
    proxy_url: Option<&str>,
) -> Result<ClientUpdateInfo> {
    ensure_rustls_provider();
    let mut builder = Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(12));
    if let Some(raw) = proxy_url {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let parsed = Url::parse(trimmed)?;
            let scheme = parsed.scheme().to_ascii_lowercase();
            if !matches!(scheme.as_str(), "http" | "https" | "socks5" | "socks5h") {
                return Err(ZaloError::InvalidArgument(format!(
                    "Unsupported proxy scheme '{}'",
                    parsed.scheme()
                )));
            }
            builder = builder.proxy(reqwest::Proxy::all(trimmed)?);
        }
    }
    let client = builder.build()?;
    let ua = format!("ZaloRust/{}", current_version.trim_start_matches(['v', 'V']));
    let resp = client
        .get(endpoint)
        .header(http::header::USER_AGENT, ua)
        .header(http::header::ACCEPT, "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .await?;
    if !resp.status().is_success() {
        return Err(ZaloError::api(
            Some(i64::from(resp.status().as_u16())),
            format!("Release check HTTP {}", resp.status()),
        ));
    }
    let val: serde_json::Value = resp.json().await?;
    parse_github_release_update(
        &val,
        current_version,
        std::env::consts::OS,
        std::env::consts::ARCH,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_v_prefix_and_ordering() {
        assert_eq!(parse_semver("v1.1.15"), Some((1, 1, 15)));
        assert_eq!(parse_semver("V2.0"), Some((2, 0, 0)));
        assert_eq!(parse_semver("1.2.3-rc.1"), Some((1, 2, 3)));
        assert_eq!(parse_semver("invalid"), None);

        assert!(is_newer_version("v1.1.15", "1.1.14"));
        assert!(is_newer_version("1.2.0", "1.1.99"));
        assert!(is_newer_version("2.0.0", "1.9.9"));
        assert!(!is_newer_version("v1.1.14", "1.1.14"));
        assert!(!is_newer_version("v1.1.13", "1.1.14"));
    }

    #[test]
    fn select_platform_download_url_matches_release_workflow_assets() {
        let assets = vec![
            GitHubReleaseAsset {
                name: "ZaloRust-v1.1.15-windows-x86_64.zip".into(),
                browser_download_url: "https://example.invalid/win-x64.zip".into(),
            },
            GitHubReleaseAsset {
                name: "ZaloRust-v1.1.15-windows-x86_64-setup.exe".into(),
                browser_download_url: "https://example.invalid/win-x64-setup.exe".into(),
            },
            GitHubReleaseAsset {
                name: "ZaloRust-v1.1.15-windows-aarch64.zip".into(),
                browser_download_url: "https://example.invalid/win-arm64.zip".into(),
            },
            GitHubReleaseAsset {
                name: "ZaloRust-v1.1.15-macos-arm64.dmg".into(),
                browser_download_url: "https://example.invalid/mac-arm64.dmg".into(),
            },
            GitHubReleaseAsset {
                name: "ZaloRust-v1.1.15-macos-x86_64.dmg".into(),
                browser_download_url: "https://example.invalid/mac-x64.dmg".into(),
            },
            GitHubReleaseAsset {
                name: "ZaloRust-v1.1.15-linux-x86_64.deb".into(),
                browser_download_url: "https://example.invalid/linux-x64.deb".into(),
            },
        ];
        let html = "https://github.com/PhamTriHien/ZaloRust/releases/tag/v1.1.15";
        assert_eq!(
            select_platform_download_url(&assets, html, "windows", "x86_64"),
            "https://example.invalid/win-x64-setup.exe"
        );
        assert_eq!(
            select_platform_download_url(&assets, html, "windows", "aarch64"),
            "https://example.invalid/win-arm64.zip"
        );
        assert_eq!(
            select_platform_download_url(&assets, html, "macos", "aarch64"),
            "https://example.invalid/mac-arm64.dmg"
        );
        assert_eq!(
            select_platform_download_url(&assets, html, "macos", "x86_64"),
            "https://example.invalid/mac-x64.dmg"
        );
        assert_eq!(
            select_platform_download_url(&assets, html, "linux", "x86_64"),
            "https://example.invalid/linux-x64.deb"
        );
        assert_eq!(
            select_platform_download_url(&[], html, "windows", "x86_64"),
            html
        );
    }

    #[test]
    fn parse_github_release_json_detects_newer_same_and_prerelease() {
        let payload = serde_json::json!({
            "tag_name": "v1.1.15",
            "html_url": "https://github.com/PhamTriHien/ZaloRust/releases/tag/v1.1.15",
            "body": "## Changes\n- Fix Mobile Sync2\n- Improve notifications\n",
            "draft": false,
            "prerelease": false,
            "assets": [
                {
                    "name": "ZaloRust-v1.1.15-windows-x86_64-setup.exe",
                    "browser_download_url": "https://github.com/PhamTriHien/ZaloRust/releases/download/v1.1.15/ZaloRust-v1.1.15-windows-x86_64-setup.exe"
                }
            ]
        });

        let newer = parse_github_release_update(&payload, "1.1.14", "windows", "x86_64")
            .expect("parse newer");
        assert!(newer.has_update);
        assert_eq!(newer.update_version, "1.1.15");
        assert_eq!(newer.update_version_text, "v1.1.15");
        assert!(newer.update_url.ends_with("-windows-x86_64-setup.exe"));
        assert_eq!(
            newer.extra.get("release_url").and_then(|v| v.as_str()),
            Some("https://github.com/PhamTriHien/ZaloRust/releases/tag/v1.1.15")
        );
        assert!(newer.description.contains("Fix Mobile Sync2"));

        let same = parse_github_release_update(&payload, "1.1.15", "windows", "x86_64")
            .expect("parse same");
        assert!(!same.has_update);
        assert!(same.update_url.is_empty());

        let mut pre_payload = payload.clone();
        pre_payload["prerelease"] = serde_json::json!(true);
        let pre = parse_github_release_update(&pre_payload, "1.1.14", "windows", "x86_64")
            .expect("parse prerelease");
        assert!(!pre.has_update);
    }
}
