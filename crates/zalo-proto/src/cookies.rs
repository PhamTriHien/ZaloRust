use std::cmp::Reverse;
use std::collections::HashSet;
use std::sync::{Arc, RwLock};

use chrono::{DateTime, NaiveDateTime, Utc};
use http::HeaderMap;
use serde::{Deserialize, Serialize};
use url::Url;

/// Serializable cookie entry stored in [`CookieJar`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoredCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub expires_epoch: Option<i64>,
    pub secure: bool,
    pub http_only: bool,
    pub host_only: bool,
}

/// Thread-safe HTTP cookie store supporting multi-domain Zalo sessions.
#[derive(Debug, Clone, Default)]
pub struct CookieJar {
    inner: Arc<RwLock<Vec<StoredCookie>>>,
}

impl CookieJar {
    /// Creates an empty [`CookieJar`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Restores a [`CookieJar`] from previously exported cookies, normalizing domains
    /// and dropping already-expired persistent entries.
    pub fn from_cookies(cookies: Vec<StoredCookie>) -> Self {
        let now = Utc::now().timestamp();
        let mut normalized = Vec::with_capacity(cookies.len());
        for mut cookie in cookies {
            cookie.domain = normalize_domain(&cookie.domain);
            if cookie.path.is_empty() {
                cookie.path = "/".to_string();
            }
            if cookie.expires_epoch.is_some_and(|exp| exp <= now) {
                continue;
            }
            upsert_into_vec(&mut normalized, cookie);
        }
        Self {
            inner: Arc::new(RwLock::new(normalized)),
        }
    }

    /// Exports a snapshot of all currently valid (non-expired) cookies.
    pub fn export_cookies(&self) -> Vec<StoredCookie> {
        let now = Utc::now().timestamp();
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        guard.retain(|c| c.expires_epoch.is_none_or(|exp| exp > now));
        guard.clone()
    }

    /// Inserts or replaces a single normalized cookie.
    pub fn upsert_cookie(&self, mut cookie: StoredCookie) {
        let now = Utc::now().timestamp();
        cookie.domain = normalize_domain(&cookie.domain);
        if cookie.path.is_empty() {
            cookie.path = "/".to_string();
        }
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        guard.retain(|c| c.expires_epoch.is_none_or(|exp| exp > now));
        if cookie.expires_epoch.is_some_and(|exp| exp <= now) {
            remove_matching(&mut guard, &cookie.name, &cookie.domain, &cookie.path);
        } else {
            upsert_into_vec(&mut guard, cookie);
        }
    }

    /// Clears every stored cookie.
    pub fn clear(&self) {
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        guard.clear();
    }

    /// Parses all `Set-Cookie` headers from an `http::HeaderMap` for `request_url`.
    pub fn parse_header_map(&self, headers: &HeaderMap, request_url: &Url) {
        let raw_headers = headers
            .get_all(http::header::SET_COOKIE)
            .iter()
            .filter_map(|val| val.to_str().ok());
        self.parse_set_cookie_headers(raw_headers, request_url);
    }

    /// Parses an iterator of individual `Set-Cookie` header strings for `request_url`.
    ///
    /// Never splits on commas inside `Expires=Wed, 18 Mar 2026 12:00:00 GMT`.
    pub fn parse_set_cookie_headers<I, S>(&self, headers: I, request_url: &Url)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let now = Utc::now().timestamp();
        let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
        guard.retain(|c| c.expires_epoch.is_none_or(|exp| exp > now));

        for header in headers {
            if let Some(cookie) = parse_single_set_cookie(header.as_ref(), request_url, now) {
                if cookie.expires_epoch.is_some_and(|exp| exp <= now) {
                    remove_matching(&mut guard, &cookie.name, &cookie.domain, &cookie.path);
                } else {
                    upsert_into_vec(&mut guard, cookie);
                }
            }
        }
    }

    /// Builds the `Cookie` HTTP header value matching `url`.
    pub fn cookie_header_for_url(&self, url: &Url) -> String {
        let Some(req_host) = url.host_str().map(|h| h.to_ascii_lowercase()) else {
            return String::new();
        };
        let is_secure_scheme = matches!(url.scheme(), "https" | "wss");
        let req_path = if url.path().is_empty() { "/" } else { url.path() };
        let now = Utc::now().timestamp();

        let guard = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let mut matched: Vec<&StoredCookie> = guard
            .iter()
            .filter(|c| {
                if c.expires_epoch.is_some_and(|exp| exp <= now) {
                    return false;
                }
                if c.secure && !is_secure_scheme {
                    return false;
                }
                if c.host_only {
                    if req_host != c.domain {
                        return false;
                    }
                } else if !domain_matches(&req_host, &c.domain) {
                    return false;
                }
                path_matches(req_path, &c.path)
            })
            .collect();

        matched.sort_by_key(|c| {
            (
                Reverse(c.domain.len()),
                Reverse(c.path.len()),
                Reverse(c.host_only),
            )
        });
        let mut seen = HashSet::new();
        matched
            .into_iter()
            .filter(|c| seen.insert(c.name.as_str()))
            .map(|c| format!("{}={}", c.name, c.value))
            .collect::<Vec<_>>()
            .join("; ")
    }
}

fn normalize_domain(domain: &str) -> String {
    domain.trim().trim_start_matches('.').to_ascii_lowercase()
}

fn domain_matches(request_host: &str, cookie_domain: &str) -> bool {
    if request_host == cookie_domain {
        return true;
    }
    request_host.len() > cookie_domain.len()
        && request_host.ends_with(cookie_domain)
        && request_host.as_bytes()[request_host.len() - cookie_domain.len() - 1] == b'.'
}

fn path_matches(request_path: &str, cookie_path: &str) -> bool {
    if request_path == cookie_path || cookie_path == "/" {
        return true;
    }
    if let Some(rest) = request_path.strip_prefix(cookie_path) {
        return cookie_path.ends_with('/') || rest.starts_with('/');
    }
    false
}

fn default_cookie_path(uri_path: &str) -> String {
    if uri_path.is_empty() || !uri_path.starts_with('/') {
        return "/".to_string();
    }
    match uri_path.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(idx) => uri_path[..idx].to_string(),
    }
}

fn remove_matching(cookies: &mut Vec<StoredCookie>, name: &str, domain: &str, path: &str) {
    cookies.retain(|c| !(c.name == name && c.domain.eq_ignore_ascii_case(domain) && c.path == path));
}

fn upsert_into_vec(cookies: &mut Vec<StoredCookie>, cookie: StoredCookie) {
    cookies.retain(|c| {
        !(c.name == cookie.name
            && c.domain.eq_ignore_ascii_case(&cookie.domain)
            && c.path == cookie.path
            && c.host_only == cookie.host_only)
    });
    cookies.push(cookie);
}

fn parse_single_set_cookie(raw: &str, request_url: &Url, now_epoch: i64) -> Option<StoredCookie> {
    let req_host = request_url.host_str()?.to_ascii_lowercase();
    let mut parts = raw.split(';');
    let name_value = parts.next()?.trim();
    let (raw_name, raw_value) = name_value.split_once('=')?;
    let name = raw_name.trim().to_string();
    if name.is_empty() {
        return None;
    }
    let value = raw_value.trim().to_string();

    let mut domain = req_host.clone();
    let mut host_only = true;
    let mut path = default_cookie_path(request_url.path());
    let mut expires_epoch: Option<i64> = None;
    let mut has_max_age = false;
    let mut secure = false;
    let mut http_only = false;

    for attr in parts {
        let attr = attr.trim();
        if attr.is_empty() {
            continue;
        }
        let (k, v) = match attr.split_once('=') {
            Some((k, v)) => (k.trim(), v.trim()),
            None => (attr, ""),
        };

        if k.eq_ignore_ascii_case("Domain") {
            let normalized = normalize_domain(v);
            if !normalized.is_empty() && domain_matches(&req_host, &normalized) {
                domain = normalized;
                host_only = false;
            }
        } else if k.eq_ignore_ascii_case("Path") {
            if v.starts_with('/') {
                path = v.to_string();
            }
        } else if k.eq_ignore_ascii_case("Max-Age") {
            if let Ok(secs) = v.parse::<i64>() {
                has_max_age = true;
                expires_epoch = Some(if secs <= 0 { 0 } else { now_epoch.saturating_add(secs) });
            }
        } else if k.eq_ignore_ascii_case("Expires") {
            if !has_max_age && let Some(ts) = parse_http_date(v) {
                expires_epoch = Some(ts);
            }
        } else if k.eq_ignore_ascii_case("Secure") {
            secure = true;
        } else if k.eq_ignore_ascii_case("HttpOnly") {
            http_only = true;
        }
    }

    Some(StoredCookie {
        name,
        value,
        domain,
        path,
        expires_epoch,
        secure,
        http_only,
        host_only,
    })
}

fn parse_http_date(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if let Ok(dt) = DateTime::parse_from_rfc2822(trimmed) {
        return Some(dt.timestamp());
    }

    let normalized = trimmed
        .strip_suffix(" UTC")
        .or_else(|| trimmed.strip_suffix(" GMT"))
        .unwrap_or(trimmed);

    for fmt in [
        "%a, %d %b %Y %H:%M:%S",
        "%a, %d-%b-%Y %H:%M:%S",
        "%A, %d-%b-%y %H:%M:%S",
        "%a, %d-%b-%y %H:%M:%S",
        "%d %b %Y %H:%M:%S",
        "%d-%b-%Y %H:%M:%S",
    ] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(normalized, fmt) {
            return Some(ndt.and_utc().timestamp());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_expires_with_commas_and_multi_domain_matching() {
        let jar = CookieJar::new();
        let id_url = Url::parse("https://id.zalo.me/account/checksession").unwrap();
        jar.parse_set_cookie_headers(
            [
                "zpw_sek=secret123; Path=/; Domain=.zalo.me; Expires=Wed, 18 Mar 2099 12:00:00 GMT; Secure; HttpOnly",
                "zpsid=sid456; Path=/; Domain=.zalo.me; Expires=Fri, 31-Dec-2099 23:59:59 GMT; Secure",
                "id_only=abc; Path=/account; HttpOnly",
            ],
            &id_url,
        );

        for host in [
            "https://chat.zalo.me/",
            "https://wpa.chat.zalo.me/api/login/getLoginInfo",
            "https://jr.chat.zalo.me/jr/userinfo",
            "https://group-wpa.chat.zalo.me/api/group/getmg-v2",
            "wss://ws1-msg.chat.zalo.me/",
        ] {
            let hdr = jar.cookie_header_for_url(&Url::parse(host).unwrap());
            assert!(hdr.contains("zpw_sek=secret123"), "missing zpw_sek for {host}: {hdr}");
            assert!(hdr.contains("zpsid=sid456"), "missing zpsid for {host}: {hdr}");
            assert!(!hdr.contains("id_only=abc"), "host_only leaked to {host}: {hdr}");
        }

        let id_hdr = jar.cookie_header_for_url(&id_url);
        assert!(id_hdr.contains("id_only=abc"));
        assert!(id_hdr.contains("zpw_sek=secret123"));

        // Non-matching domain and insecure HTTP scheme checks
        assert_eq!(
            jar.cookie_header_for_url(&Url::parse("https://evilzalo.me/").unwrap()),
            ""
        );
        assert_eq!(
            jar.cookie_header_for_url(&Url::parse("http://chat.zalo.me/").unwrap()),
            ""
        );
    }

    #[test]
    fn replaces_existing_expires_prunes_and_roundtrips() {
        let jar = CookieJar::new();
        let req_url = Url::parse("https://chat.zalo.me/").unwrap();
        jar.parse_set_cookie_headers(
            [
                "zpw_sek=v1; Path=/; Domain=.zalo.me",
                "temp=val; Path=/; Domain=.zalo.me",
            ],
            &req_url,
        );
        // Replace zpw_sek and expire temp via Max-Age=0
        jar.parse_set_cookie_headers(
            [
                "zpw_sek=v2; Path=/; Domain=zalo.me",
                "temp=deleted; Path=/; Domain=.zalo.me; Max-Age=0",
            ],
            &req_url,
        );

        let exported = jar.export_cookies();
        assert_eq!(exported.len(), 1);
        assert_eq!(exported[0].name, "zpw_sek");
        assert_eq!(exported[0].value, "v2");
        assert_eq!(exported[0].domain, "zalo.me");
        assert!(!exported[0].host_only);

        let json = serde_json::to_string(&exported).unwrap();
        let decoded: Vec<StoredCookie> = serde_json::from_str(&json).unwrap();
        let restored = CookieJar::from_cookies(decoded);
        assert_eq!(restored.cookie_header_for_url(&req_url), "zpw_sek=v2");
    }

    #[test]
    fn deduplicates_same_name_across_parent_subdomain_and_host_only() {
        let jar = CookieJar::new();
        for cookie in [
            StoredCookie {
                name: "zpw_sek".to_string(),
                value: "parent_val".to_string(),
                domain: ".zalo.me".to_string(),
                path: "/".to_string(),
                expires_epoch: None,
                secure: true,
                http_only: true,
                host_only: false,
            },
            StoredCookie {
                name: "zpw_sek".to_string(),
                value: "sub_val".to_string(),
                domain: ".chat.zalo.me".to_string(),
                path: "/".to_string(),
                expires_epoch: None,
                secure: true,
                http_only: true,
                host_only: false,
            },
            StoredCookie {
                name: "zpw_sek".to_string(),
                value: "host_root_val".to_string(),
                domain: "wpa.chat.zalo.me".to_string(),
                path: "/".to_string(),
                expires_epoch: None,
                secure: true,
                http_only: true,
                host_only: true,
            },
            StoredCookie {
                name: "zpw_sek".to_string(),
                value: "host_api_val".to_string(),
                domain: "wpa.chat.zalo.me".to_string(),
                path: "/api".to_string(),
                expires_epoch: None,
                secure: true,
                http_only: true,
                host_only: true,
            },
            StoredCookie {
                name: "zpw_sek".to_string(),
                value: "chat_host_only_val".to_string(),
                domain: "chat.zalo.me".to_string(),
                path: "/".to_string(),
                expires_epoch: None,
                secure: true,
                http_only: true,
                host_only: true,
            },
            StoredCookie {
                name: "zpsid".to_string(),
                value: "sid_1".to_string(),
                domain: ".zalo.me".to_string(),
                path: "/".to_string(),
                expires_epoch: None,
                secure: true,
                http_only: true,
                host_only: false,
            },
        ] {
            jar.upsert_cookie(cookie);
        }

        let api_hdr = jar.cookie_header_for_url(&Url::parse("https://wpa.chat.zalo.me/api/get").unwrap());
        assert_eq!(api_hdr, "zpw_sek=host_api_val; zpsid=sid_1");

        let root_hdr = jar.cookie_header_for_url(&Url::parse("https://wpa.chat.zalo.me/other").unwrap());
        assert_eq!(root_hdr, "zpw_sek=host_root_val; zpsid=sid_1");

        let jr_hdr = jar.cookie_header_for_url(&Url::parse("https://jr.chat.zalo.me/").unwrap());
        assert_eq!(jr_hdr, "zpw_sek=sub_val; zpsid=sid_1");

        let chat_hdr = jar.cookie_header_for_url(&Url::parse("https://chat.zalo.me/").unwrap());
        assert_eq!(chat_hdr, "zpw_sek=chat_host_only_val; zpsid=sid_1");
    }
}
