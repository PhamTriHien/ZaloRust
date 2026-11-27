use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

use http::{HeaderMap, HeaderValue};
use regex::Regex;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::http::ZaloHttp;

/// Fallback `zpw_type` when bundle detection cannot reach Zalo Web.
pub const DEFAULT_API_TYPE: u32 = 30;
/// Fallback `zpw_ver` when bundle detection cannot reach Zalo Web.
pub const DEFAULT_API_VERSION: u32 = 695;
/// Zalo Desktop Windows `api_type` (`26.11.12`).
pub const DESKTOP_WIN_API_TYPE: u32 = 24;
/// Zalo Desktop Windows `api_version` (`26.11.12`).
pub const DESKTOP_WIN_API_VERSION: u32 = 697;
/// Zalo Desktop Windows Electron `User-Agent` (`26.11.12`).
pub const DESKTOP_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Zalo/26.11.12 Chrome/130.0.0.0 Electron/33.0.0 Safari/537.36";

const ZALO_WEB_URL: &str = "https://chat.zalo.me/";

/// API type and version parameters (`zpw_type`, `zpw_ver`) used across Zalo endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiVersionInfo {
    pub api_type: u32,
    pub api_version: u32,
}

impl ApiVersionInfo {
    /// Returns the Zalo Desktop Windows (`26.11.12`) API type and version (`24 / 697`).
    pub const fn desktop_windows() -> Self {
        Self {
            api_type: DESKTOP_WIN_API_TYPE,
            api_version: DESKTOP_WIN_API_VERSION,
        }
    }
}

/// Returns the host computer name used by Zalo Desktop auth requests (`ZANONYMOUS` fallback).
pub fn desktop_computer_name() -> String {
    for key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    "ZANONYMOUS".to_string()
}

impl Default for ApiVersionInfo {
    fn default() -> Self {
        Self {
            api_type: DEFAULT_API_TYPE,
            api_version: DEFAULT_API_VERSION,
        }
    }
}

fn bundle_cache() -> &'static RwLock<HashMap<String, ApiVersionInfo>> {
    static CACHE: OnceLock<RwLock<HashMap<String, ApiVersionInfo>>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OfflineVersionSource {
    Cached(ApiVersionInfo),
    ActiveFallback(ApiVersionInfo),
    Default(ApiVersionInfo),
}

fn resolve_offline_version<'a>(
    cached: impl IntoIterator<Item = &'a ApiVersionInfo>,
    fallback: ApiVersionInfo,
) -> OfflineVersionSource {
    if let Some(cached_info) = cached
        .into_iter()
        .copied()
        .filter(|info| {
            info.api_type != 0
                && info.api_version != 0
                && (fallback.api_type == 0 || info.api_type == fallback.api_type)
                && info.api_version >= fallback.api_version
        })
        .max_by_key(|info| (info.api_version, info.api_type == DEFAULT_API_TYPE))
    {
        return OfflineVersionSource::Cached(cached_info);
    }

    if fallback.api_type != 0 && fallback.api_version != 0 {
        return OfflineVersionSource::ActiveFallback(fallback);
    }

    OfflineVersionSource::Default(ApiVersionInfo::default())
}

/// Fetches `https://chat.zalo.me/` and scrapes its `zalo-chat-static.` script bundles
/// to detect live `apiType` and `apiVersion`. Falls back to `http.api_version()`,
/// cached bundle info, or `30 / 695` if unreachable.
pub async fn fetch_api_version(http: &ZaloHttp) -> ApiVersionInfo {
    fetch_api_version_with_fallback(http, http.api_version()).await
}

/// Fetches live `apiType` and `apiVersion` from `https://chat.zalo.me/`, preserving
/// `fallback` (or a newer cached bundle version of the same `api_type`) when unreachable.
pub async fn fetch_api_version_with_fallback(
    http: &ZaloHttp,
    fallback: ApiVersionInfo,
) -> ApiVersionInfo {
    if let Some(info) = try_fetch_api_version(http).await {
        return info;
    }

    let resolved = match bundle_cache().read() {
        Ok(cache) => resolve_offline_version(cache.values(), fallback),
        Err(_) => resolve_offline_version(std::iter::empty(), fallback),
    };

    match resolved {
        OfflineVersionSource::Cached(info) => {
            tracing::debug!(
                api_type = info.api_type,
                api_version = info.api_version,
                "Could not detect Zalo API version from chat.zalo.me; using cached bundle version"
            );
            info
        }
        OfflineVersionSource::ActiveFallback(info) => {
            tracing::warn!(
                api_type = info.api_type,
                api_version = info.api_version,
                "Could not detect Zalo API version from chat.zalo.me; using active fallback"
            );
            info
        }
        OfflineVersionSource::Default(info) => {
            tracing::warn!(
                api_type = info.api_type,
                api_version = info.api_version,
                "Could not detect Zalo API version from chat.zalo.me; using default fallback"
            );
            info
        }
    }
}

async fn try_fetch_api_version(http: &ZaloHttp) -> Option<ApiVersionInfo> {
    let url = Url::parse(ZALO_WEB_URL).ok()?;
    let mut headers = HeaderMap::new();
    headers.insert(
        http::header::ACCEPT,
        HeaderValue::from_static(
            "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8",
        ),
    );
    headers.insert(
        http::header::ACCEPT_LANGUAGE,
        HeaderValue::from_static("vi-VN,vi;q=0.9,fr-FR;q=0.8,fr;q=0.7,en-US;q=0.6,en;q=0.5"),
    );
    headers.insert(
        http::header::CACHE_CONTROL,
        HeaderValue::from_static("max-age=0"),
    );

    let resp = http.get(url, Some(headers)).await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let html = resp.text().await.ok()?;

    let bundle_re = Regex::new(r#"__ZaBUNDLENAME__\s*=\s*['"](\w+)['"]"#).ok()?;
    let bundle_name = bundle_re
        .captures(&html)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str())
        .unwrap_or("WEB");

    let script_urls = extract_static_script_urls(&html);
    {
        let cache = bundle_cache().read().ok()?;
        for u in &script_urls {
            if let Some(info) = cache.get(u) {
                return Some(*info);
            }
        }
    }

    for script_url_str in script_urls {
        let Ok(script_url) = Url::parse(&script_url_str) else {
            continue;
        };
        let mut s_headers = HeaderMap::new();
        s_headers.insert(http::header::ACCEPT, HeaderValue::from_static("*/*"));
        let Ok(resp) = http.get(script_url, Some(s_headers)).await else {
            continue;
        };
        if !resp.status().is_success() {
            continue;
        }
        let Ok(script) = resp.text().await else {
            continue;
        };
        if let Some(info) = parse_api_version_from_script(&script, bundle_name) {
            if let Ok(mut cache) = bundle_cache().write() {
                cache.insert(script_url_str, info);
            }
            return Some(info);
        }
    }

    None
}

/// Extracts `zalo-chat-static.` `<script src="...">` URLs, prioritizing `default-embed-render.<hash>.js`.
pub fn extract_static_script_urls(html: &str) -> Vec<String> {
    let base = Url::parse(ZALO_WEB_URL).expect("valid base URL");
    let script_re = Regex::new(r#"<script[^>]+src=["']([^"']+\.js)["']"#).expect("valid regex");
    let config_re = Regex::new(r#"/default-embed-render\.[0-9a-f]+\.js$"#).expect("valid regex");

    let mut prioritized = Vec::new();
    let mut others = Vec::new();

    for caps in script_re.captures_iter(html) {
        let Some(src) = caps.get(1).map(|m| m.as_str()) else {
            continue;
        };
        let Ok(resolved) = base.join(src) else {
            continue;
        };
        if resolved
            .host_str()
            .is_some_and(|h| h.starts_with("zalo-chat-static."))
        {
            let href = resolved.to_string();
            if config_re.is_match(&href) {
                prioritized.push(href);
            } else {
                others.push(href);
            }
        }
    }

    prioritized.extend(others);
    prioritized
}

/// Parses `apiVersion` and `apiType` from a Zalo Web JS bundle string.
pub fn parse_api_version_from_script(script: &str, bundle_name: &str) -> Option<ApiVersionInfo> {
    let version_re = Regex::new(r"\bapiVersion:(\d+)").ok()?;
    let type_re =
        Regex::new(r#"\bapiType:(?:"embed"===__ZaBUNDLENAME__\?(\d+):(\d+)|(\d+))"#).ok()?;

    let api_version = version_re
        .captures(script)?
        .get(1)?
        .as_str()
        .parse::<u32>()
        .ok()?;

    let type_caps = type_re.captures(script)?;
    let api_type_str = if let Some(lit) = type_caps.get(3) {
        lit.as_str()
    } else if bundle_name.eq_ignore_ascii_case("embed") {
        type_caps.get(1)?.as_str()
    } else {
        type_caps.get(2)?.as_str()
    };
    let api_type = api_type_str.parse::<u32>().ok()?;

    if api_type == 0 || api_version == 0 {
        return None;
    }

    Some(ApiVersionInfo {
        api_type,
        api_version,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prioritizes_default_embed_render_and_parses_version() {
        let html = r#"
            <script>window.__ZaBUNDLENAME__='WEB';</script>
            <script src="https://zalo-chat-static.zdn.vn/v1/other.abcdef12.js"></script>
            <script src="https://example.com/analytics.js"></script>
            <script src="https://zalo-chat-static.zdn.vn/v1/default-embed-render.1234abcd.js"></script>
        "#;
        let urls = extract_static_script_urls(html);
        assert_eq!(
            urls,
            vec![
                "https://zalo-chat-static.zdn.vn/v1/default-embed-render.1234abcd.js",
                "https://zalo-chat-static.zdn.vn/v1/other.abcdef12.js",
            ]
        );

        let bundle = r#"foo:1,apiVersion:695,apiType:"embed"===__ZaBUNDLENAME__?31:30,bar:2"#;
        assert_eq!(
            parse_api_version_from_script(bundle, "WEB"),
            Some(ApiVersionInfo {
                api_type: 30,
                api_version: 695
            })
        );
        assert_eq!(
            parse_api_version_from_script(bundle, "embed"),
            Some(ApiVersionInfo {
                api_type: 31,
                api_version: 695
            })
        );
    }

    #[test]
    fn desktop_windows_version_and_computer_name_are_valid() {
        let info = ApiVersionInfo::desktop_windows();
        assert_eq!(info.api_type, DESKTOP_WIN_API_TYPE);
        assert_eq!(info.api_version, DESKTOP_WIN_API_VERSION);
        assert_eq!(info.api_type, 24);
        assert_eq!(info.api_version, 697);
        assert!(DESKTOP_USER_AGENT.contains("Zalo/26.11.12"));

        let comp = desktop_computer_name();
        assert!(!comp.trim().is_empty());
    }

    #[test]
    fn offline_fallback_preserves_active_version_over_default() {
        let active = ApiVersionInfo {
            api_type: 30,
            api_version: 698,
        };
        assert_eq!(
            resolve_offline_version(std::iter::empty(), active),
            OfflineVersionSource::ActiveFallback(active)
        );
    }

    #[test]
    fn offline_fallback_prefers_higher_cached_same_type_and_ignores_stale_or_other_type() {
        let active = ApiVersionInfo {
            api_type: 30,
            api_version: 698,
        };
        let stale_same_type = ApiVersionInfo {
            api_type: 30,
            api_version: 695,
        };
        let higher_other_type = ApiVersionInfo {
            api_type: 24,
            api_version: 700,
        };
        assert_eq!(
            resolve_offline_version([&stale_same_type, &higher_other_type], active),
            OfflineVersionSource::ActiveFallback(active)
        );

        let newer_same_type = ApiVersionInfo {
            api_type: 30,
            api_version: 699,
        };
        assert_eq!(
            resolve_offline_version([&stale_same_type, &newer_same_type, &higher_other_type], active),
            OfflineVersionSource::Cached(newer_same_type)
        );
    }

    #[test]
    fn offline_fallback_zero_resolves_to_default_or_valid_cache() {
        let zero = ApiVersionInfo {
            api_type: 0,
            api_version: 0,
        };
        assert_eq!(
            resolve_offline_version(std::iter::empty(), zero),
            OfflineVersionSource::Default(ApiVersionInfo::default())
        );
        assert_eq!(
            resolve_offline_version(std::iter::empty(), zero),
            OfflineVersionSource::Default(ApiVersionInfo {
                api_type: 30,
                api_version: 695,
            })
        );

        let cached = ApiVersionInfo {
            api_type: 30,
            api_version: 698,
        };
        assert_eq!(
            resolve_offline_version([&cached], zero),
            OfflineVersionSource::Cached(cached)
        );
    }
}
