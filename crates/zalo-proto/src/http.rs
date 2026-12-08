use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use http::{HeaderMap, HeaderValue, Method};
use reqwest::Client;
use reqwest::multipart::Form;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use url::Url;

use crate::cookies::CookieJar;
use crate::crypto;
use crate::error::{Result, ZaloError};
use crate::version::ApiVersionInfo;

const MAX_REDIRECTS: usize = 10;
const DEFAULT_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:133.0) Gecko/20100101 Firefox/133.0";

/// Ensures `rustls` default crypto provider (`aws-lc-rs`) is installed once per process.
pub fn ensure_rustls_provider() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
}

/// Shared HTTP client wrapper handling Zalo's multi-domain cookies, manual redirects,
/// compression, browser headers, and `zpw_ver` / `zpw_type` query tagging.
#[derive(Debug, Clone)]
pub struct ZaloHttp {
    client: Client,
    cookies: CookieJar,
    user_agent: String,
    api_version: Arc<RwLock<ApiVersionInfo>>,
    proxy_url: Option<String>,
}

enum BodyKind<'a> {
    None,
    Form(&'a [(&'a str, &'a str)]),
    Multipart(Form),
}

#[derive(Debug, Deserialize)]
struct ZaloEnvelope {
    #[serde(default, deserialize_with = "crate::models::de_i64_from_any")]
    error_code: i64,
    #[serde(default, deserialize_with = "crate::models::de_string_from_any")]
    error_message: String,
    #[serde(default)]
    data: serde_json::Value,
}

impl ZaloHttp {
    /// Creates a new [`ZaloHttp`] instance with the given cookie jar, user agent, and API version.
    pub fn new(
        cookies: CookieJar,
        user_agent: Option<String>,
        api_version: ApiVersionInfo,
    ) -> Result<Self> {
        Self::with_proxy(cookies, user_agent, api_version, None)
    }

    /// Creates a new [`ZaloHttp`] instance with an optional HTTP/HTTPS/SOCKS proxy URL.
    pub fn with_proxy(
        cookies: CookieJar,
        user_agent: Option<String>,
        api_version: ApiVersionInfo,
        proxy_url: Option<&str>,
    ) -> Result<Self> {
        ensure_rustls_provider();
        let mut builder = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(90))
            .pool_idle_timeout(Duration::from_secs(20))
            .pool_max_idle_per_host(4)
            .tcp_keepalive(Duration::from_secs(30))
            .http2_keep_alive_interval(Duration::from_secs(25))
            .http2_keep_alive_timeout(Duration::from_secs(10));
        let mut stored_proxy: Option<String> = None;
        if let Some(raw) = proxy_url {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                let parsed = Url::parse(trimmed)?;
                let scheme = parsed.scheme().to_ascii_lowercase();
                if !matches!(scheme.as_str(), "http" | "https" | "socks5" | "socks5h") {
                    return Err(ZaloError::InvalidArgument(format!(
                        "Unsupported proxy scheme '{}': expected http, https, socks5, or socks5h",
                        parsed.scheme()
                    )));
                }
                if parsed.host_str().is_none_or(|h| h.trim().is_empty()) {
                    return Err(ZaloError::InvalidArgument(
                        "Proxy URL is missing a host".into(),
                    ));
                }
                builder = builder.proxy(reqwest::Proxy::all(trimmed)?);
                stored_proxy = Some(trimmed.to_string());
            }
        }
        let client = builder.build()?;

        Ok(Self {
            client,
            cookies,
            user_agent: user_agent
                .filter(|ua| !ua.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_USER_AGENT.to_string()),
            api_version: Arc::new(RwLock::new(api_version)),
            proxy_url: stored_proxy,
        })
    }

    /// Returns the configured proxy URL, if any.
    pub fn proxy_url(&self) -> Option<&str> {
        self.proxy_url.as_deref()
    }

    /// Returns a reference to the shared cookie jar.
    pub fn cookies(&self) -> &CookieJar {
        &self.cookies
    }

    /// Returns the active browser `User-Agent` string.
    pub fn user_agent(&self) -> &str {
        &self.user_agent
    }

    /// Returns the active [`ApiVersionInfo`].
    pub fn api_version(&self) -> ApiVersionInfo {
        *self.api_version.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Updates the active [`ApiVersionInfo`].
    pub fn set_api_version(&self, info: ApiVersionInfo) {
        let mut guard = self.api_version.write().unwrap_or_else(|e| e.into_inner());
        *guard = info;
    }

    /// Appends query parameters to `base_url` and optionally injects `zpw_ver` & `zpw_type`.
    pub fn make_url(
        &self,
        base_url: &str,
        params: &[(&str, &str)],
        include_api_version: bool,
    ) -> Result<Url> {
        let mut url = Url::parse(base_url)?;
        if !params.is_empty() {
            let mut merged: Vec<(String, String)> = url
                .query_pairs()
                .filter(|(existing_k, _)| !params.iter().any(|(k, _)| *k == existing_k.as_ref()))
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            for (k, v) in params {
                if let Some(pos) = merged.iter().position(|(mk, _)| mk == k) {
                    merged.remove(pos);
                }
                merged.push(((*k).to_string(), (*v).to_string()));
            }
            url.query_pairs_mut().clear().extend_pairs(merged);
        }

        if include_api_version {
            let ver = self.api_version();
            let has_ver = url.query_pairs().any(|(k, _)| k == "zpw_ver");
            let has_type = url.query_pairs().any(|(k, _)| k == "zpw_type");
            let mut pairs = url.query_pairs_mut();
            if !has_ver {
                pairs.append_pair("zpw_ver", &ver.api_version.to_string());
            }
            if !has_type {
                pairs.append_pair("zpw_type", &ver.api_type.to_string());
            }
        }

        Ok(url)
    }

    /// Sends a GET request following redirects manually with per-hop cookie capture.
    pub async fn get(
        &self,
        url: Url,
        extra_headers: Option<HeaderMap>,
    ) -> Result<reqwest::Response> {
        self.send_with_redirects_timeout(Method::GET, url, extra_headers, BodyKind::None, None)
            .await
    }

    /// Sends a GET request with an explicit per-request timeout, following redirects manually.
    pub async fn get_with_timeout(
        &self,
        url: Url,
        extra_headers: Option<HeaderMap>,
        timeout: Duration,
    ) -> Result<reqwest::Response> {
        self.send_with_redirects_timeout(
            Method::GET,
            url,
            extra_headers,
            BodyKind::None,
            Some(timeout),
        )
        .await
    }

    /// Sends a POST `application/x-www-form-urlencoded` request.
    pub async fn post_form(
        &self,
        url: Url,
        form: &[(&str, &str)],
        extra_headers: Option<HeaderMap>,
    ) -> Result<reqwest::Response> {
        self.send_with_redirects_timeout(
            Method::POST,
            url,
            extra_headers,
            BodyKind::Form(form),
            None,
        )
        .await
    }

    /// Sends a POST request with an empty body.
    pub async fn post_empty(
        &self,
        url: Url,
        extra_headers: Option<HeaderMap>,
    ) -> Result<reqwest::Response> {
        self.send_with_redirects_timeout(Method::POST, url, extra_headers, BodyKind::None, None)
            .await
    }

    /// Sends a POST `multipart/form-data` request.
    pub async fn post_multipart(
        &self,
        url: Url,
        form: Form,
        extra_headers: Option<HeaderMap>,
    ) -> Result<reqwest::Response> {
        self.send_with_redirects_timeout(
            Method::POST,
            url,
            extra_headers,
            BodyKind::Multipart(form),
            None,
        )
        .await
    }

    async fn send_with_redirects_timeout(
        &self,
        mut method: Method,
        mut current_url: Url,
        mut extra_headers: Option<HeaderMap>,
        mut body: BodyKind<'_>,
        per_request_timeout: Option<Duration>,
    ) -> Result<reqwest::Response> {
        const TRANSIENT_RETRY_DELAYS_MS: [u64; 2] = [150, 350];
        let mut hop = 0usize;
        let mut transient_retries = 0usize;
        loop {
            let mut headers = self.default_headers();
            if let Some(ref extra) = extra_headers {
                for (name, value) in extra.iter() {
                    headers.insert(name, value.clone());
                }
            }

            let cookie_header = self.cookies.cookie_header_for_url(&current_url);
            if !cookie_header.is_empty()
                && let Ok(val) = HeaderValue::from_str(&cookie_header)
            {
                headers.insert(http::header::COOKIE, val);
            }

            let mut req = self.client.request(method.clone(), current_url.clone()).headers(headers);
            if let Some(timeout) = per_request_timeout {
                req = req.timeout(timeout);
            }
            let mut was_multipart = false;
            let preserve_body = match std::mem::replace(&mut body, BodyKind::None) {
                BodyKind::None => BodyKind::None,
                BodyKind::Form(pairs) => {
                    req = req.form(pairs);
                    BodyKind::Form(pairs)
                }
                BodyKind::Multipart(form) => {
                    was_multipart = true;
                    req = req.multipart(form);
                    BodyKind::None
                }
            };

            let resp = match req.send().await {
                Ok(resp) => resp,
                Err(err)
                    if !was_multipart
                        && per_request_timeout.is_none()
                        && transient_retries < TRANSIENT_RETRY_DELAYS_MS.len()
                        && (err.is_connect()
                            || err.is_request()
                            || err.is_timeout()
                            || err.is_body()) =>
                {
                    let delay_ms = TRANSIENT_RETRY_DELAYS_MS[transient_retries];
                    transient_retries += 1;
                    body = preserve_body;
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    continue;
                }
                Err(err) => return Err(err.into()),
            };
            self.cookies.parse_header_map(resp.headers(), &current_url);

            let status = resp.status();
            let is_redirect = matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308);
            if is_redirect
                && let Some(loc_hdr) = resp.headers().get(http::header::LOCATION)
                && let Ok(loc_str) = loc_hdr.to_str()
            {
                if hop == MAX_REDIRECTS {
                    return Err(ZaloError::Cookie(format!(
                        "Exceeded maximum redirects ({MAX_REDIRECTS}) at {current_url}"
                    )));
                }
                let is_preserve = matches!(status.as_u16(), 307 | 308);
                if is_preserve && was_multipart {
                    return Err(ZaloError::api(
                        Some(i64::from(status.as_u16())),
                        format!("Cannot replay multipart request across HTTP {} redirect", status.as_u16()),
                    ));
                }
                let from_id_zalo = current_url
                    .host_str()
                    .is_some_and(|h| h.eq_ignore_ascii_case("id.zalo.me"));
                current_url = current_url.join(loc_str)?;
                let mut redirect_headers = extra_headers.take().unwrap_or_default();
                if is_preserve {
                    body = preserve_body;
                } else {
                    method = Method::GET;
                    redirect_headers.remove(http::header::CONTENT_TYPE);
                }
                if from_id_zalo {
                    redirect_headers.insert(
                        http::header::REFERER,
                        HeaderValue::from_static("https://id.zalo.me/"),
                    );
                }
                extra_headers = (!redirect_headers.is_empty()).then_some(redirect_headers);
                hop += 1;
                continue;
            }

            return Ok(resp);
        }
    }

    fn default_headers(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            http::header::ACCEPT,
            HeaderValue::from_static("application/json, text/plain, */*"),
        );
        headers.insert(
            http::header::ACCEPT_LANGUAGE,
            HeaderValue::from_static("en-US,en;q=0.9"),
        );
        headers.insert(
            http::header::ORIGIN,
            HeaderValue::from_static("https://chat.zalo.me"),
        );
        headers.insert(
            http::header::REFERER,
            HeaderValue::from_static("https://chat.zalo.me/"),
        );
        if let Ok(ua) = HeaderValue::from_str(&self.user_agent) {
            headers.insert(http::header::USER_AGENT, ua);
        }
        headers
    }

    async fn resolve_zalo_value_allowing_codes(
        &self,
        response: reqwest::Response,
        secret_key: Option<&str>,
        allowed_inner_codes: &[i64],
    ) -> Result<serde_json::Value> {
        let status = response.status();
        let text = response.text().await?;
        if !status.is_success() {
            return Err(ZaloError::api(
                Some(i64::from(status.as_u16())),
                format!("HTTP request failed with status {status}: {text}"),
            ));
        }

        let outer: ZaloEnvelope = serde_json::from_str(&text)?;
        if outer.error_code != 0 {
            return Err(ZaloError::api(Some(outer.error_code), outer.error_message));
        }

        match secret_key {
            Some(sk) => {
                let Some(encoded_str) = outer.data.as_str() else {
                    return Ok(normalize_empty_data(outer.data));
                };
                if encoded_str.trim().is_empty() {
                    return Ok(serde_json::Value::Null);
                }
                let decrypted = crypto::decode_aes(sk, encoded_str)?;
                let inner: ZaloEnvelope = serde_json::from_str(&decrypted)?;
                if !allowed_inner_codes.contains(&inner.error_code) {
                    return Err(ZaloError::api(Some(inner.error_code), inner.error_message));
                }
                Ok(normalize_empty_data(inner.data))
            }
            None => Ok(normalize_empty_data(outer.data)),
        }
    }

    /// Parses and optionally AES-decrypts a standard Zalo REST envelope into `serde_json::Value`.
    pub async fn resolve_zalo_value(
        &self,
        response: reqwest::Response,
        secret_key: Option<&str>,
    ) -> Result<serde_json::Value> {
        self.resolve_zalo_value_allowing_codes(response, secret_key, &[0])
            .await
    }

    /// Parses, decrypts, and deserializes a standard Zalo REST envelope into `T`.
    pub async fn resolve_zalo_json<T: DeserializeOwned>(
        &self,
        response: reqwest::Response,
        secret_key: Option<&str>,
    ) -> Result<T> {
        let value = self.resolve_zalo_value(response, secret_key).await?;
        Ok(serde_json::from_value(value)?)
    }

    /// Parses, decrypts, and deserializes an upload chunk response into `T`,
    /// accepting inner status code `0` or `1` (already uploaded / direct URL).
    pub async fn resolve_zalo_upload_json<T: DeserializeOwned>(
        &self,
        response: reqwest::Response,
        secret_key: Option<&str>,
    ) -> Result<T> {
        let value = self
            .resolve_zalo_value_allowing_codes(response, secret_key, &[0, 1])
            .await?;
        Ok(serde_json::from_value(value)?)
    }
}

fn normalize_empty_data(val: serde_json::Value) -> serde_json::Value {
    match val {
        serde_json::Value::String(ref s) if s.trim().is_empty() => serde_json::Value::Null,
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn envelope_tolerates_null_error_message_and_string_error_code() {
        let env: ZaloEnvelope = serde_json::from_str(
            r#"{"error_code":"0","error_message":null,"data":""}"#,
        )
        .unwrap();
        assert_eq!(env.error_code, 0);
        assert_eq!(env.error_message, "");
        assert_eq!(normalize_empty_data(env.data), serde_json::Value::Null);
    }

    #[tokio::test]
    async fn resolve_zalo_value_normalizes_empty_decrypted_data() {
        let key = "0123456789abcdef0123456789abcdef";
        let key_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, key.as_bytes());
        let cipher = crypto::encode_aes(&key_b64, r#"{"error_code":0,"error_message":null,"data":""}"#).unwrap();
        let body = serde_json::json!({
            "error_code": 0,
            "error_message": null,
            "data": cipher,
        })
        .to_string();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let http_client = ZaloHttp::new(CookieJar::new(), None, ApiVersionInfo::default()).unwrap();
        let url = Url::parse(&format!("http://{addr}/test")).unwrap();
        let resp = http_client.get(url, None).await.unwrap();
        let val = http_client.resolve_zalo_value(resp, Some(&key_b64)).await.unwrap();
        assert_eq!(val, serde_json::Value::Null);
    }

    #[tokio::test]
    async fn send_with_redirects_preserves_307_post_and_explicit_referer() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            for idx in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req_str = String::from_utf8_lossy(&buf[..n]).to_string();
                if idx == 0 {
                    let resp = format!(
                        "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{addr}/target\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else {
                    let is_post = req_str.starts_with("POST /target ");
                    let has_ref = req_str.to_ascii_lowercase().contains("referer: https://custom.example/");
                    let has_body = req_str.contains("k=v");
                    let payload = format!("{{\"post\":{is_post},\"referer\":{has_ref},\"body\":{has_body}}}");
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        payload.len(),
                        payload
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            }
        });

        let http_client = ZaloHttp::new(CookieJar::new(), None, ApiVersionInfo::default()).unwrap();
        let mut hdrs = HeaderMap::new();
        hdrs.insert(http::header::REFERER, HeaderValue::from_static("https://custom.example/"));
        let url = Url::parse(&format!("http://{addr}/start")).unwrap();
        let resp = http_client.post_form(url, &[("k", "v")], Some(hdrs)).await.unwrap();
        let json: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(json["post"], true);
        assert_eq!(json["referer"], true);
        assert_eq!(json["body"], true);
    }

    #[test]
    fn with_proxy_accepts_http_socks_and_empty_proxy() {
        let none_http =
            ZaloHttp::with_proxy(CookieJar::new(), None, ApiVersionInfo::default(), None).unwrap();
        assert_eq!(none_http.proxy_url(), None);

        let blank_http =
            ZaloHttp::with_proxy(CookieJar::new(), None, ApiVersionInfo::default(), Some("  "))
                .unwrap();
        assert_eq!(blank_http.proxy_url(), None);

        let http_proxy = ZaloHttp::with_proxy(
            CookieJar::new(),
            None,
            ApiVersionInfo::default(),
            Some("http://127.0.0.1:8888"),
        )
        .unwrap();
        assert_eq!(http_proxy.proxy_url(), Some("http://127.0.0.1:8888"));

        let https_auth_proxy = ZaloHttp::with_proxy(
            CookieJar::new(),
            None,
            ApiVersionInfo::default(),
            Some("https://alice:s3cr3t@127.0.0.1:8443"),
        )
        .unwrap();
        assert_eq!(
            https_auth_proxy.proxy_url(),
            Some("https://alice:s3cr3t@127.0.0.1:8443")
        );

        let socks5_proxy = ZaloHttp::with_proxy(
            CookieJar::new(),
            None,
            ApiVersionInfo::default(),
            Some("socks5://127.0.0.1:1080"),
        )
        .unwrap();
        assert_eq!(socks5_proxy.proxy_url(), Some("socks5://127.0.0.1:1080"));

        let socks5h_auth = ZaloHttp::with_proxy(
            CookieJar::new(),
            None,
            ApiVersionInfo::default(),
            Some("socks5h://bob:pw@proxy.local:1080"),
        )
        .unwrap();
        assert_eq!(
            socks5h_auth.proxy_url(),
            Some("socks5h://bob:pw@proxy.local:1080")
        );

        assert!(
            ZaloHttp::with_proxy(
                CookieJar::new(),
                None,
                ApiVersionInfo::default(),
                Some("://bad-proxy")
            )
            .is_err()
        );
        assert!(
            ZaloHttp::with_proxy(
                CookieJar::new(),
                None,
                ApiVersionInfo::default(),
                Some("ftp://127.0.0.1:21")
            )
            .is_err()
        );
        assert!(
            ZaloHttp::with_proxy(
                CookieJar::new(),
                None,
                ApiVersionInfo::default(),
                Some("http://")
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn send_with_redirects_retries_once_on_transient_reset_and_never_retries_multipart() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let form_hits = Arc::new(AtomicUsize::new(0));
        let form_hits_srv = Arc::clone(&form_hits);

        let srv_form = tokio::spawn(async move {
            for attempt in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                form_hits_srv.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if attempt == 0 {
                    drop(sock);
                    continue;
                }
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let has_body = req_str.contains("k=v");
                let payload = format!("{{\"ok\":{has_body}}}");
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let http_client = ZaloHttp::new(CookieJar::new(), None, ApiVersionInfo::default()).unwrap();
        let url = Url::parse(&format!("http://{addr}/retry")).unwrap();
        let resp = http_client
            .post_form(url, &[("k", "v")], None)
            .await
            .unwrap();
        let json: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(json["ok"], true);
        assert_eq!(form_hits.load(Ordering::SeqCst), 2);
        let _ = srv_form.await;

        let mp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mp_addr = mp_listener.local_addr().unwrap();
        let mp_hits = Arc::new(AtomicUsize::new(0));
        let mp_hits_srv = Arc::clone(&mp_hits);

        let srv_mp = tokio::spawn(async move {
            while let Ok((mut sock, _)) = mp_listener.accept().await {
                mp_hits_srv.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                drop(sock);
            }
        });

        let mp_url = Url::parse(&format!("http://{mp_addr}/upload")).unwrap();
        let form = Form::new().text("field", "value");
        let mp_res = http_client.post_multipart(mp_url, form, None).await;
        assert!(mp_res.is_err());
        assert_eq!(mp_hits.load(Ordering::SeqCst), 1);
        srv_mp.abort();
    }

    #[tokio::test]
    async fn send_with_redirects_retries_twice_on_transient_errors() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);

        let srv = tokio::spawn(async move {
            for attempt in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if attempt < 2 {
                    drop(sock);
                    continue;
                }
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let has_body = req_str.contains("k=v");
                let payload = format!("{{\"ok\":{has_body}}}");
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let http_client = ZaloHttp::new(CookieJar::new(), None, ApiVersionInfo::default()).unwrap();
        let url = Url::parse(&format!("http://{addr}/retry2")).unwrap();
        let resp = http_client
            .post_form(url, &[("k", "v")], None)
            .await
            .unwrap();
        let json: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(json["ok"], true);
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        let _ = srv.await;
    }

    #[test]
    fn make_url_replaces_existing_query_params_without_duplication() {
        let http_client = ZaloHttp::new(
            CookieJar::new(),
            None,
            ApiVersionInfo {
                api_type: 30,
                api_version: 663,
            },
        )
        .unwrap();

        let url = http_client
            .make_url(
                "https://ws1.chat.zalo.me/?t=111&e=1",
                &[("t", "222"), ("foo", "bar")],
                true,
            )
            .unwrap();
        let pairs: Vec<(String, String)> = url
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert_eq!(pairs.iter().filter(|(k, _)| k == "t").count(), 1);
        assert!(pairs.contains(&("t".to_string(), "222".to_string())));
        assert!(pairs.contains(&("e".to_string(), "1".to_string())));
        assert!(pairs.contains(&("foo".to_string(), "bar".to_string())));
        assert_eq!(pairs.iter().filter(|(k, _)| k == "zpw_ver").count(), 1);
        assert_eq!(pairs.iter().filter(|(k, _)| k == "zpw_type").count(), 1);

        let override_ver = http_client
            .make_url(
                "https://wpa.chat.zalo.me/api/test?zpw_ver=999",
                &[("zpw_ver", "650"), ("k", "1"), ("k", "2")],
                true,
            )
            .unwrap();
        let override_pairs: Vec<(String, String)> = override_ver
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert_eq!(
            override_pairs.iter().filter(|(k, _)| k == "zpw_ver").count(),
            1
        );
        assert!(override_pairs.contains(&("zpw_ver".to_string(), "650".to_string())));
        assert_eq!(override_pairs.iter().filter(|(k, _)| k == "k").count(), 1);
        assert!(override_pairs.contains(&("k".to_string(), "2".to_string())));
        assert_eq!(
            override_pairs
                .iter()
                .filter(|(k, _)| k == "zpw_type")
                .count(),
            1
        );

        let plain = http_client
            .make_url("https://wpa.chat.zalo.me/api/plain", &[], false)
            .unwrap();
        assert_eq!(plain.as_str(), "https://wpa.chat.zalo.me/api/plain");
    }
}
