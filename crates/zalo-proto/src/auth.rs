use std::collections::BTreeMap;
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use chrono::Utc;
use http::{HeaderMap, HeaderValue};
use regex::Regex;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};
use url::Url;

use crate::client::ZaloClient;
use crate::cookies::{CookieJar, StoredCookie};
use crate::crypto::{self, ParamsEncryptor, PasswordCipher};
use crate::error::{Result, ZaloError};
use crate::http::ZaloHttp;
use crate::models::{
    ClientUpdateInfo, KeepAliveResponse, LoginInfo, ServerInfo, SessionKickoutInfo, StatusResponse,
};
use crate::version::{self, ApiVersionInfo};

pub(crate) const DEFAULT_AUTH_BASE: &str = "https://wpa.chat.zalo.me";
const DEFAULT_ZALOAPP_AUTH_BASE: &str = "https://wpa.zaloapp.com";
const DEFAULT_AEXT_BASE: &str = "https://aextra-wpa.chat.zalo.me";
const DEFAULT_QR_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:133.0) Gecko/20100101 Firefox/133.0";
const QR_EXPIRE_DURATION: Duration = Duration::from_secs(100);
const ZPW_SEK_TTL_SECS: i64 = 604_800;

/// Serializable snapshot of credentials needed to restore a session without re-scanning QR.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SavedCredentials {
    pub uid: String,
    pub imei: String,
    pub cookies: Vec<StoredCookie>,
    pub user_agent: String,
    pub language: String,
    #[serde(default)]
    pub api_type: u32,
    #[serde(default)]
    pub api_version: u32,
    #[serde(default)]
    pub computer_name: String,
}

/// Complete authenticated Zalo session metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZaloSession {
    pub uid: String,
    pub imei: String,
    pub secret_key: String,
    pub user_agent: String,
    pub language: String,
    pub api_version: ApiVersionInfo,
    #[serde(default)]
    pub computer_name: String,
    pub cookies: Vec<StoredCookie>,
    pub login_info: LoginInfo,
    pub server_info: ServerInfo,
    #[serde(default)]
    pub zpw_chts_new: Vec<String>,
    #[serde(default)]
    pub zpw_ctrs_new: Vec<String>,
}

/// Configuration for Zalo Desktop (`26.11.12`) QR code authentication.
#[derive(Debug, Clone, Default)]
pub struct DesktopQrLoginConfig {
    pub user_agent: Option<String>,
    pub language: Option<String>,
    pub imei: Option<String>,
    pub computer_name: Option<String>,
    pub logged_uids: Vec<String>,
    pub proxy_url: Option<String>,
}

/// Single country dialing entry returned by `/api/login/getSupportCountry`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SupportCountry {
    #[serde(default, deserialize_with = "crate::models::de_string_from_any")]
    pub country_code: String,
    #[serde(default, deserialize_with = "crate::models::de_string_from_any")]
    pub iso_country_code: String,
    #[serde(default, deserialize_with = "crate::models::de_string_from_any")]
    pub country_name: String,
}

/// Supported dialing countries grouped into frequent and full lists.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SupportCountries {
    #[serde(default, deserialize_with = "crate::models::de_vec_lenient")]
    pub often_countries: Vec<SupportCountry>,
    #[serde(default, deserialize_with = "crate::models::de_vec_lenient")]
    pub countries: Vec<SupportCountry>,
}

/// Captcha challenge data returned by `/api/login/getCaptcha`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginCaptchaData {
    pub token: String,
    pub image_bytes: Vec<u8>,
    pub expiration_time: u64,
}

/// Selectable choice inside a Zalo Desktop `18036` security question challenge.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SecurityQuestionChoice {
    #[serde(default, deserialize_with = "crate::models::de_string_from_any")]
    pub id: String,
    #[serde(default, deserialize_with = "crate::models::de_string_from_any")]
    pub label: String,
    #[serde(default, deserialize_with = "crate::models::de_string_from_any")]
    pub avatar: String,
}

/// Security verification challenge returned when `/api/login/loginByPasswv2` returns `18036`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SecurityQuestionChallenge {
    pub question_type: i32,
    pub answer_type: i32,
    #[serde(default)]
    pub question_format: i32,
    pub title: String,
    pub choices: Vec<SecurityQuestionChoice>,
    pub message: String,
    #[serde(default)]
    pub cptch_cert: Option<String>,
}

/// User-selected security question response submitted on retry of `loginByPasswv2`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SecurityQuestionAnswer {
    pub question_type: i32,
    pub answer_type: i32,
    pub answers: Vec<String>,
}

/// Result returned by `/api/register/validateActiveCode`.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct OtpValidationResult {
    #[serde(default, deserialize_with = "crate::models::de_string_from_any")]
    pub enk: String,
    #[serde(default, deserialize_with = "crate::models::de_string_from_any")]
    pub token: String,
    #[serde(default, deserialize_with = "crate::models::de_bool_from_any")]
    pub require_seq: bool,
    #[serde(default)]
    pub question: Option<SecurityQuestionChallenge>,
}

/// Outcome returned by Desktop enterprise email, reset-password, and password-signup auth flows.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum DesktopLoginOutcome {
    Success {
        client: ZaloClient,
        session: ZaloSession,
        quest_cert: Option<String>,
        cptch_cert: Option<String>,
    },
    SecurityQuestionRequired {
        challenge: SecurityQuestionChallenge,
    },
    CaptchaRequired {
        error_code: i64,
        message: String,
    },
    RequireQrLogin {
        error_code: i64,
        message: String,
    },
    Failed {
        error_code: i64,
        message: String,
        reload_captcha: bool,
    },
}

impl DesktopLoginOutcome {
    /// Extracts the authenticated [`ZaloClient`] on `Success`, or maps non-success outcomes to [`ZaloError`].
    pub fn into_client(self) -> Result<ZaloClient> {
        match self {
            Self::Success { client, .. } => Ok(client),
            Self::SecurityQuestionRequired { challenge } => Err(ZaloError::api(
                Some(18036),
                if challenge.message.is_empty() {
                    challenge.title
                } else {
                    challenge.message
                },
            )),
            Self::CaptchaRequired { error_code, message }
            | Self::RequireQrLogin { error_code, message }
            | Self::Failed {
                error_code, message, ..
            } => Err(ZaloError::api(Some(error_code), message)),
        }
    }

    /// Returns a reference to the authenticated [`ZaloSession`] when `Success`.
    pub fn session(&self) -> Option<&ZaloSession> {
        match self {
            Self::Success { session, .. } => Some(session),
            _ => None,
        }
    }
}

/// Request parameters for Zalo Desktop (`26.11.12`) phone + password authentication.
#[derive(Debug, Clone, Default)]
pub struct DesktopPasswordLoginRequest {
    pub phone_num: String,
    pub iso_country_code: String,
    pub password: String,
    pub captcha_token: String,
    pub captcha_answer: String,
    pub imei: String,
    pub computer_name: String,
    pub language: String,
    pub logged_uids: Vec<String>,
    pub quest_cert: Option<String>,
    pub cptch_cert: Option<String>,
    pub security_answer: Option<SecurityQuestionAnswer>,
    pub proxy_url: Option<String>,
}

/// Structured result of `/api/login/loginByPasswv2`.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum PasswordLoginOutcome {
    Success {
        client: ZaloClient,
        quest_cert: Option<String>,
        cptch_cert: Option<String>,
    },
    SecurityQuestionRequired {
        challenge: SecurityQuestionChallenge,
    },
    CaptchaRequired {
        error_code: i64,
        message: String,
    },
    RequireQrLogin {
        error_code: i64,
        message: String,
    },
    Failed {
        error_code: i64,
        message: String,
        reload_captcha: bool,
    },
}

/// Streaming events emitted during a QR login flow.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum QrLoginEvent {
    QrGenerated {
        png_bytes: Vec<u8>,
        code: String,
        token: String,
    },
    QrReadyDesktop {
        png_bytes: Vec<u8>,
        code: String,
        token: String,
        timeout_secs: u64,
    },
    QrScanned {
        avatar: String,
        display_name: String,
    },
    QrExpired,
    QrDeclined {
        code: String,
    },
    QrRateLimited {
        retry_after_secs: u64,
        message: String,
    },
    LoggedIn(ZaloSession),
    LoggedInDesktop {
        session: Box<ZaloSession>,
        cptch_cert: Option<String>,
        recent_phone: Option<String>,
    },
    Error(String),
}

/// Handle controlling a running QR login flow with cooperative cancellation.
pub struct QrLoginSession {
    cancel_tx: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl QrLoginSession {
    /// Starts an asynchronous QR login flow, returning the control handle and event stream.
    pub fn start(
        user_agent: Option<String>,
        language: Option<String>,
    ) -> (Self, mpsc::UnboundedReceiver<QrLoginEvent>) {
        Self::start_with_proxy(user_agent, language, None)
    }

    /// Starts an asynchronous QR login flow using an optional HTTP/HTTPS/SOCKS proxy URL.
    pub fn start_with_proxy(
        user_agent: Option<String>,
        language: Option<String>,
        proxy_url: Option<&str>,
    ) -> (Self, mpsc::UnboundedReceiver<QrLoginEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let (cancel_tx, cancel_rx) = watch::channel(false);

        let ua = user_agent
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_QR_USER_AGENT.to_string());
        let lang = language
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "vi".to_string());
        let proxy = proxy_url.map(str::to_owned);

        let task = tokio::spawn(async move {
            if let Err(err) = run_qr_flow(ua, lang, proxy, tx.clone(), cancel_rx).await {
                match err {
                    ZaloError::LoginQrAborted => {}
                    ZaloError::LoginQrExpired => {
                        let _ = tx.send(QrLoginEvent::QrExpired);
                    }
                    ZaloError::LoginQrDeclined { code } => {
                        let _ = tx.send(QrLoginEvent::QrDeclined { code });
                    }
                    other => {
                        tracing::error!(error = %other, "QR login flow failed");
                        let _ = tx.send(QrLoginEvent::Error(other.to_string()));
                    }
                }
            }
        });

        (Self { cancel_tx, task }, rx)
    }

    /// Starts an asynchronous Zalo Desktop (`26.11.12`) QR login flow.
    pub fn start_desktop(
        config: DesktopQrLoginConfig,
    ) -> (Self, mpsc::UnboundedReceiver<QrLoginEvent>) {
        Self::start_desktop_with_base(config, DEFAULT_AUTH_BASE.to_string(), None)
    }

    fn start_desktop_with_base(
        config: DesktopQrLoginConfig,
        auth_base: String,
        poll_timeout_override: Option<Duration>,
    ) -> (Self, mpsc::UnboundedReceiver<QrLoginEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let (cancel_tx, cancel_rx) = watch::channel(false);

        let task = tokio::spawn(async move {
            if let Err(err) =
                run_desktop_qr_flow(config, &auth_base, poll_timeout_override, tx.clone(), cancel_rx)
                    .await
            {
                match err {
                    ZaloError::LoginQrAborted => {}
                    ZaloError::LoginQrExpired => {
                        let _ = tx.send(QrLoginEvent::QrExpired);
                    }
                    ZaloError::LoginQrDeclined { code } => {
                        let _ = tx.send(QrLoginEvent::QrDeclined { code });
                    }
                    other => {
                        tracing::error!(error = %other, "Desktop QR login flow failed");
                        let _ = tx.send(QrLoginEvent::Error(other.to_string()));
                    }
                }
            }
        });

        (Self { cancel_tx, task }, rx)
    }

    /// Cancels the in-flight QR login session.
    pub fn cancel(&self) {
        let _ = self.cancel_tx.send(true);
        self.task.abort();
    }
}

/// Starts a QR login session and awaits completion, invoking `on_event` for each state transition.
pub async fn login_qr<F>(
    user_agent: Option<String>,
    language: Option<String>,
    mut on_event: F,
) -> Result<ZaloClient>
where
    F: FnMut(QrLoginEvent),
{
    let (session_handle, mut rx) = QrLoginSession::start(user_agent, language);
    while let Some(ev) = rx.recv().await {
        match ev {
            QrLoginEvent::LoggedIn(session) => {
                on_event(QrLoginEvent::LoggedIn(session.clone()));
                return ZaloClient::from_session(session);
            }
            QrLoginEvent::LoggedInDesktop { session, .. } => {
                let sess = *session;
                on_event(QrLoginEvent::LoggedIn(sess.clone()));
                return ZaloClient::from_session(sess);
            }
            QrLoginEvent::QrExpired => {
                on_event(QrLoginEvent::QrExpired);
                return Err(ZaloError::LoginQrExpired);
            }
            QrLoginEvent::QrDeclined { code } => {
                on_event(QrLoginEvent::QrDeclined { code: code.clone() });
                return Err(ZaloError::LoginQrDeclined { code });
            }
            QrLoginEvent::QrRateLimited { message, .. } => {
                on_event(QrLoginEvent::Error(message.clone()));
                return Err(ZaloError::api(Some(18012), message));
            }
            QrLoginEvent::Error(msg) => {
                on_event(QrLoginEvent::Error(msg.clone()));
                return Err(ZaloError::api(None, msg));
            }
            other => on_event(other),
        }
    }
    session_handle.cancel();
    Err(ZaloError::LoginQrAborted)
}

/// Logs in using saved cookies, `imei`, `user_agent`, and `language`.
pub async fn login_with_credentials(
    cookies: Vec<StoredCookie>,
    imei: impl Into<String>,
    user_agent: impl Into<String>,
    language: Option<String>,
) -> Result<ZaloClient> {
    let imei = imei.into();
    let user_agent = user_agent.into();
    if imei.trim().is_empty() {
        return Err(ZaloError::MissingCredentials("imei"));
    }
    if user_agent.trim().is_empty() {
        return Err(ZaloError::MissingCredentials("user_agent"));
    }
    if cookies.is_empty() {
        return Err(ZaloError::MissingCredentials("cookies"));
    }

    let lang = language
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "vi".to_string());
    let jar = CookieJar::from_cookies(cookies);
    let http = ZaloHttp::new(jar, Some(user_agent.clone()), ApiVersionInfo::default())?;
    let session = perform_credential_handshake(&http, &imei, &user_agent, &lang).await?;
    ZaloClient::from_session(session)
}

/// Logs in using saved cookies, explicit API version, computer name, and optional proxy.
#[allow(clippy::too_many_arguments)]
pub async fn login_with_credentials_full(
    cookies: Vec<StoredCookie>,
    imei: impl Into<String>,
    user_agent: impl Into<String>,
    language: Option<String>,
    api_type: Option<u32>,
    api_version: Option<u32>,
    computer_name: Option<String>,
    proxy_url: Option<&str>,
) -> Result<ZaloClient> {
    login_with_credentials_full_with_base(
        cookies,
        imei,
        user_agent,
        language,
        api_type,
        api_version,
        computer_name,
        proxy_url,
        DEFAULT_AUTH_BASE,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn login_with_credentials_full_with_base(
    cookies: Vec<StoredCookie>,
    imei: impl Into<String>,
    user_agent: impl Into<String>,
    language: Option<String>,
    api_type: Option<u32>,
    api_version: Option<u32>,
    computer_name: Option<String>,
    proxy_url: Option<&str>,
    auth_base: &str,
) -> Result<ZaloClient> {
    let imei = imei.into();
    if imei.trim().is_empty() {
        return Err(ZaloError::MissingCredentials("imei"));
    }
    if cookies.is_empty() {
        return Err(ZaloError::MissingCredentials("cookies"));
    }

    let is_desktop = api_type == Some(version::DESKTOP_WIN_API_TYPE);
    let raw_ua = user_agent.into();
    let ua = if raw_ua.trim().is_empty() {
        if is_desktop {
            version::DESKTOP_USER_AGENT.to_string()
        } else {
            DEFAULT_QR_USER_AGENT.to_string()
        }
    } else {
        raw_ua
    };

    let lang = language
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "vi".to_string());
    let initial_ver = match (api_type, api_version) {
        (Some(t), Some(v)) if t > 0 && v > 0 => ApiVersionInfo {
            api_type: t,
            api_version: v,
        },
        _ if is_desktop => ApiVersionInfo::desktop_windows(),
        _ => ApiVersionInfo::default(),
    };

    let jar = CookieJar::from_cookies(cookies);
    let http = ZaloHttp::with_proxy(jar, Some(ua.clone()), initial_ver, proxy_url)?;

    let session = if is_desktop {
        let comp = computer_name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(version::desktop_computer_name);
        perform_desktop_handshake_with_base(&http, auth_base, &imei, &ua, &comp, &lang).await?
    } else {
        perform_credential_handshake(&http, &imei, &ua, &lang).await?
    };

    ZaloClient::from_session_with_proxy(session, proxy_url)
}

/// Applies the `zpw_sek` session cookie across `zaloapp.com`, `zalo.me`, and `chat.zalo.me`.
pub fn apply_desktop_zpw_sek_cookies(jar: &CookieJar, zpw_sek: &str) {
    let expires = Utc::now().timestamp() + ZPW_SEK_TTL_SECS;
    for domain in ["zaloapp.com", "zalo.me", "chat.zalo.me"] {
        jar.upsert_cookie(StoredCookie {
            name: "zpw_sek".to_string(),
            value: zpw_sek.to_string(),
            domain: domain.to_string(),
            path: "/".to_string(),
            expires_epoch: Some(expires),
            secure: true,
            http_only: true,
            host_only: false,
        });
    }
}

/// Returns built-in fallback dialing country entries matching Zalo Desktop's defaults.
pub fn default_support_countries() -> SupportCountries {
    let vn = SupportCountry {
        country_code: "84".to_string(),
        iso_country_code: "VN".to_string(),
        country_name: "Vietnam".to_string(),
    };
    let tw = SupportCountry {
        country_code: "886".to_string(),
        iso_country_code: "TW".to_string(),
        country_name: "Taiwan".to_string(),
    };
    let kr = SupportCountry {
        country_code: "82".to_string(),
        iso_country_code: "KR".to_string(),
        country_name: "South Korea".to_string(),
    };
    let cn = SupportCountry {
        country_code: "86".to_string(),
        iso_country_code: "CN".to_string(),
        country_name: "China".to_string(),
    };
    let countries = vec![
        SupportCountry {
            country_code: "61".to_string(),
            iso_country_code: "AU".to_string(),
            country_name: "Australia".to_string(),
        },
        SupportCountry {
            country_code: "1".to_string(),
            iso_country_code: "CA".to_string(),
            country_name: "Canada".to_string(),
        },
        cn.clone(),
        SupportCountry {
            country_code: "33".to_string(),
            iso_country_code: "FR".to_string(),
            country_name: "France".to_string(),
        },
        SupportCountry {
            country_code: "49".to_string(),
            iso_country_code: "DE".to_string(),
            country_name: "Germany".to_string(),
        },
        SupportCountry {
            country_code: "62".to_string(),
            iso_country_code: "ID".to_string(),
            country_name: "Indonesia".to_string(),
        },
        SupportCountry {
            country_code: "81".to_string(),
            iso_country_code: "JP".to_string(),
            country_name: "Japan".to_string(),
        },
        SupportCountry {
            country_code: "60".to_string(),
            iso_country_code: "MY".to_string(),
            country_name: "Malaysia".to_string(),
        },
        SupportCountry {
            country_code: "65".to_string(),
            iso_country_code: "SG".to_string(),
            country_name: "Singapore".to_string(),
        },
        kr.clone(),
        tw.clone(),
        SupportCountry {
            country_code: "66".to_string(),
            iso_country_code: "TH".to_string(),
            country_name: "Thailand".to_string(),
        },
        SupportCountry {
            country_code: "44".to_string(),
            iso_country_code: "GB".to_string(),
            country_name: "United Kingdom".to_string(),
        },
        SupportCountry {
            country_code: "1".to_string(),
            iso_country_code: "US".to_string(),
            country_name: "United States".to_string(),
        },
        vn.clone(),
    ];
    SupportCountries {
        often_countries: vec![vn, tw, kr, cn],
        countries,
    }
}

/// Fetches supported dialing countries from `/api/login/getSupportCountry`.
pub async fn fetch_support_countries(
    imei: &str,
    computer_name: &str,
    proxy_url: Option<&str>,
) -> Result<SupportCountries> {
    fetch_support_countries_with_base(DEFAULT_AUTH_BASE, imei, computer_name, proxy_url).await
}

async fn fetch_support_countries_with_base(
    auth_base: &str,
    imei: &str,
    computer_name: &str,
    proxy_url: Option<&str>,
) -> Result<SupportCountries> {
    let comp = normalize_computer_name(computer_name);
    let effective_imei = if imei.trim().is_empty() {
        crypto::generate_zalo_uuid(version::DESKTOP_USER_AGENT)
    } else {
        imei.trim().to_string()
    };
    let http = ZaloHttp::with_proxy(
        CookieJar::new(),
        Some(version::DESKTOP_USER_AGENT.to_string()),
        ApiVersionInfo::desktop_windows(),
        proxy_url,
    )?;

    let api_type_str = version::DESKTOP_WIN_API_TYPE.to_string();
    let api_ver_str = version::DESKTOP_WIN_API_VERSION.to_string();
    let url = http.make_url(
        &format!("{auth_base}/api/login/getSupportCountry"),
        &[
            ("language", "VN"),
            ("computer_name", &comp),
            ("imei", &effective_imei),
            ("type", &api_type_str),
            ("client_version", &api_ver_str),
        ],
        true,
    )?;
    let resp = http.get(url, None).await?;
    if !resp.status().is_success() {
        return Err(ZaloError::api(
            Some(i64::from(resp.status().as_u16())),
            format!("Failed to fetch support countries: {}", resp.status()),
        ));
    }

    let env: DesktopEnvelope = resp.json().await?;
    if env.error_code != 0 {
        return Err(ZaloError::api(Some(env.error_code), env.best_message()));
    }
    let countries: SupportCountries = serde_json::from_value(env.data)?;
    Ok(countries)
}

/// Fetches a login captcha image and token from `/api/login/getCaptcha`.
pub async fn fetch_login_captcha(
    imei: &str,
    computer_name: &str,
    proxy_url: Option<&str>,
) -> Result<LoginCaptchaData> {
    fetch_login_captcha_with_base(DEFAULT_AUTH_BASE, imei, computer_name, proxy_url).await
}

async fn fetch_login_captcha_with_base(
    auth_base: &str,
    imei: &str,
    computer_name: &str,
    proxy_url: Option<&str>,
) -> Result<LoginCaptchaData> {
    let imei = imei.trim();
    if imei.is_empty() {
        return Err(ZaloError::MissingCredentials("imei"));
    }
    let comp = normalize_computer_name(computer_name);
    let http = ZaloHttp::with_proxy(
        CookieJar::new(),
        Some(version::DESKTOP_USER_AGENT.to_string()),
        ApiVersionInfo::desktop_windows(),
        proxy_url,
    )?;
    let payload = serde_json::json!({
        "client_time": Utc::now().timestamp(),
        "imei": imei,
        "computer_name": comp,
    });
    let env = encrypt_desktop_get(
        &http,
        &format!("{auth_base}/api/login/getCaptcha"),
        "getcaptcha",
        imei,
        &payload,
    )
    .await?;
    if env.error_code != 0 {
        return Err(ZaloError::api(Some(env.error_code), env.best_message()));
    }

    let parsed: RawCaptchaData = serde_json::from_value(env.data)?;
    let raw_img = parsed.image_str();
    if parsed.token.is_empty() || raw_img.is_empty() {
        return Err(ZaloError::api(
            None,
            "Desktop getCaptcha response missing token or image",
        ));
    }
    let image_bytes = decode_base64_image(raw_img)?;
    Ok(LoginCaptchaData {
        token: parsed.token,
        image_bytes,
        expiration_time: parsed.expiration_time,
    })
}

/// Authenticates using Zalo Desktop (`26.11.12`) phone number + password (`/api/login/loginByPasswv2`).
pub async fn login_with_password_desktop(
    req: DesktopPasswordLoginRequest,
) -> Result<PasswordLoginOutcome> {
    login_with_password_desktop_with_base(DEFAULT_AUTH_BASE, req).await
}

async fn login_with_password_desktop_with_base(
    auth_base: &str,
    req: DesktopPasswordLoginRequest,
) -> Result<PasswordLoginOutcome> {
    let phone_num = req.phone_num.trim();
    let imei = req.imei.trim();
    if phone_num.is_empty() {
        return Err(ZaloError::MissingCredentials("phone_num"));
    }
    if req.password.is_empty() {
        return Err(ZaloError::MissingCredentials("password"));
    }
    if imei.is_empty() {
        return Err(ZaloError::MissingCredentials("imei"));
    }

    let iso_country_code = if req.iso_country_code.trim().is_empty() {
        "VN".to_string()
    } else {
        req.iso_country_code.trim().to_ascii_uppercase()
    };
    let computer_name = normalize_computer_name(&req.computer_name);
    let language = if req.language.trim().is_empty() {
        "vi".to_string()
    } else {
        req.language.trim().to_string()
    };

    let cipher = PasswordCipher::new(phone_num, imei)?;
    let enc_pw = cipher.encrypt_password(&req.password)?;

    let mut payload = serde_json::Map::new();
    payload.insert("phone_num".into(), serde_json::json!(phone_num));
    payload.insert("iso_country_code".into(), serde_json::json!(iso_country_code));
    payload.insert("password".into(), serde_json::json!(enc_pw));
    payload.insert("salt".into(), serde_json::json!(cipher.salt));
    payload.insert("cptch_token".into(), serde_json::json!(req.captcha_token));
    payload.insert("cptch_answer".into(), serde_json::json!(req.captcha_answer));
    payload.insert(
        "make_answer".into(),
        serde_json::json!(if req.security_answer.is_some() { 1 } else { 0 }),
    );
    payload.insert("language".into(), serde_json::json!(language));
    payload.insert("logged_uids".into(), serde_json::json!(req.logged_uids.join(",")));
    payload.insert("computer_name".into(), serde_json::json!(computer_name));
    payload.insert("imei".into(), serde_json::json!(imei));

    if req.security_answer.is_none()
        && let Some(ref cert) = req.quest_cert
        && !cert.trim().is_empty()
    {
        payload.insert("quest_cert".into(), serde_json::json!(cert));
    }
    if (req.captcha_answer.trim().is_empty() || req.security_answer.is_some())
        && let Some(ref cert) = req.cptch_cert
        && !cert.trim().is_empty()
    {
        payload.insert("cptch_cert".into(), serde_json::json!(cert));
    }
    if let Some(ref sec_ans) = req.security_answer {
        payload.insert("question_type".into(), serde_json::json!(sec_ans.question_type));
        payload.insert("answer_type".into(), serde_json::json!(sec_ans.answer_type));
        payload.insert("answers".into(), serde_json::json!(sec_ans.answers.join(",")));
    }

    let ua = version::DESKTOP_USER_AGENT.to_string();
    let http = ZaloHttp::with_proxy(
        CookieJar::new(),
        Some(ua.clone()),
        ApiVersionInfo::desktop_windows(),
        req.proxy_url.as_deref(),
    )?;

    let env = encrypt_desktop_post(
        &http,
        &format!("{auth_base}/api/login/loginByPasswv2"),
        "loginbypasswv2",
        imei,
        &serde_json::Value::Object(payload),
    )
    .await?;

    match env.error_code {
        0 => {
            let zpw_sek = extract_non_empty_str(&env.data, "zpw_sek").ok_or_else(|| {
                ZaloError::api(None, "Desktop password login response missing zpw_sek")
            })?;
            let quest_cert = extract_non_empty_str(&env.data, "quest_cert");
            let cptch_cert = extract_non_empty_str(&env.data, "cptch_cert");
            apply_desktop_zpw_sek_cookies(http.cookies(), &zpw_sek);
            let session = perform_desktop_handshake_with_base(
                &http,
                auth_base,
                imei,
                &ua,
                &computer_name,
                &language,
            )
            .await?;
            let client = ZaloClient::from_session_with_proxy(session, req.proxy_url.as_deref())?;
            Ok(PasswordLoginOutcome::Success {
                client,
                quest_cert,
                cptch_cert,
            })
        }
        18036 => {
            let mut challenge = parse_security_question_challenge(&env.data)?;
            if challenge.message.is_empty() {
                challenge.message = env.best_message();
            }
            Ok(PasswordLoginOutcome::SecurityQuestionRequired { challenge })
        }
        18023 | 18027 | 18028 | 18029 => Ok(PasswordLoginOutcome::CaptchaRequired {
            error_code: env.error_code,
            message: env.best_message(),
        }),
        18077 | 18070 | 18071 | 18072 | 18040 => Ok(PasswordLoginOutcome::RequireQrLogin {
            error_code: env.error_code,
            message: env.best_message(),
        }),
        other => Ok(PasswordLoginOutcome::Failed {
            error_code: other,
            message: env.best_message(),
            reload_captcha: true,
        }),
    }
}

/// Authenticates an enterprise Zalo account via email and password (`POST /api/enterprise/loginEmailPassword`).
#[allow(clippy::too_many_arguments)]
pub async fn login_enterprise_email_password(
    email: &str,
    password: &str,
    cptch_token: &str,
    cptch_answer: &str,
    imei: &str,
    computer_name: &str,
    language: &str,
    logged_uids: &[String],
    proxy_url: Option<&str>,
) -> Result<DesktopLoginOutcome> {
    login_enterprise_email_password_with_base(
        DEFAULT_ZALOAPP_AUTH_BASE,
        DEFAULT_AUTH_BASE,
        email,
        password,
        cptch_token,
        cptch_answer,
        imei,
        computer_name,
        language,
        logged_uids,
        proxy_url,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn login_enterprise_email_password_with_base(
    zaloapp_base: &str,
    handshake_base: &str,
    email: &str,
    password: &str,
    cptch_token: &str,
    cptch_answer: &str,
    imei: &str,
    computer_name: &str,
    language: &str,
    logged_uids: &[String],
    proxy_url: Option<&str>,
) -> Result<DesktopLoginOutcome> {
    let clean_email = email.trim();
    let clean_imei = imei.trim();
    if clean_email.is_empty() {
        return Err(ZaloError::MissingCredentials("email"));
    }
    if password.is_empty() {
        return Err(ZaloError::MissingCredentials("password"));
    }
    if clean_imei.is_empty() {
        return Err(ZaloError::MissingCredentials("imei"));
    }

    let comp = normalize_computer_name(computer_name);
    let lang = normalize_auth_lang(language);
    let payload = serde_json::json!({
        "email": clean_email,
        "password": password,
        "cptch_token": cptch_token.trim(),
        "cptch_answer": cptch_answer.trim(),
        "language": lang,
        "logged_uids": logged_uids.join(","),
        "computer_name": comp,
        "imei": clean_imei,
    });

    let (http, ua) = build_desktop_http(proxy_url)?;
    let url = format!("{}/api/enterprise/loginEmailPassword", zaloapp_base.trim_end_matches('/'));
    let env = encrypt_desktop_post(&http, &url, "loginemailpassword", clean_imei, &payload).await?;
    resolve_desktop_login_outcome(
        &http,
        handshake_base,
        clean_imei,
        &ua,
        &comp,
        lang,
        proxy_url,
        env,
    )
    .await
}

/// Verifies a phone number before registration or password reset (`GET /api/register/verifyPhone`).
#[allow(clippy::too_many_arguments)]
pub async fn verify_phone_for_auth(
    phone_num: &str,
    iso_code: &str,
    active_type: i32,
    cptch_token: &str,
    cptch_answer: &str,
    imei: &str,
    computer_name: &str,
    language: &str,
    proxy_url: Option<&str>,
) -> Result<StatusResponse> {
    verify_phone_for_auth_with_base(
        DEFAULT_ZALOAPP_AUTH_BASE,
        phone_num,
        iso_code,
        active_type,
        cptch_token,
        cptch_answer,
        imei,
        computer_name,
        language,
        proxy_url,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn verify_phone_for_auth_with_base(
    zaloapp_base: &str,
    phone_num: &str,
    iso_code: &str,
    active_type: i32,
    cptch_token: &str,
    cptch_answer: &str,
    imei: &str,
    computer_name: &str,
    language: &str,
    proxy_url: Option<&str>,
) -> Result<StatusResponse> {
    let clean_phone = phone_num.trim();
    let clean_imei = imei.trim();
    if clean_phone.is_empty() {
        return Err(ZaloError::MissingCredentials("phone_num"));
    }
    if clean_imei.is_empty() {
        return Err(ZaloError::MissingCredentials("imei"));
    }

    let comp = normalize_computer_name(computer_name);
    let lang = normalize_auth_lang(language);
    let iso = normalize_iso_code(iso_code);
    let payload = serde_json::json!({
        "imei": clean_imei,
        "phone_num": clean_phone,
        "iso_code": iso,
        "active_type": active_type,
        "computer_name": comp,
        "language": lang,
        "context": 2,
        "cptch_token": cptch_token.trim(),
        "cptch_answer": cptch_answer.trim(),
    });

    let (http, _) = build_desktop_http(proxy_url)?;
    let url = format!("{}/api/register/verifyPhone", zaloapp_base.trim_end_matches('/'));
    let env = encrypt_desktop_get(&http, &url, "verifyphone", clean_imei, &payload).await?;
    parse_desktop_status_envelope(env)
}

/// Requests an SMS OTP activation code (`GET /api/register/getActiveCodeBySms`).
#[allow(clippy::too_many_arguments)]
pub async fn request_sms_otp_code(
    phone_num: &str,
    iso_code: &str,
    active_type: i32,
    cptch_cert: Option<&str>,
    cptch_token: &str,
    cptch_answer: &str,
    imei: &str,
    computer_name: &str,
    language: &str,
    proxy_url: Option<&str>,
) -> Result<StatusResponse> {
    request_sms_otp_code_with_base(
        DEFAULT_ZALOAPP_AUTH_BASE,
        phone_num,
        iso_code,
        active_type,
        cptch_cert,
        cptch_token,
        cptch_answer,
        imei,
        computer_name,
        language,
        proxy_url,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn request_sms_otp_code_with_base(
    zaloapp_base: &str,
    phone_num: &str,
    iso_code: &str,
    active_type: i32,
    cptch_cert: Option<&str>,
    cptch_token: &str,
    cptch_answer: &str,
    imei: &str,
    computer_name: &str,
    language: &str,
    proxy_url: Option<&str>,
) -> Result<StatusResponse> {
    let clean_phone = phone_num.trim();
    let clean_imei = imei.trim();
    if clean_phone.is_empty() {
        return Err(ZaloError::MissingCredentials("phone_num"));
    }
    if clean_imei.is_empty() {
        return Err(ZaloError::MissingCredentials("imei"));
    }

    let comp = normalize_computer_name(computer_name);
    let lang = normalize_auth_lang(language);
    let iso = normalize_iso_code(iso_code);
    let payload = serde_json::json!({
        "imei": clean_imei,
        "phone_num": clean_phone,
        "iso_code": iso,
        "active_type": active_type,
        "cptch_cert": cptch_cert.unwrap_or("").trim(),
        "computer_name": comp,
        "language": lang,
        "context": 2,
        "cptch_token": cptch_token.trim(),
        "cptch_answer": cptch_answer.trim(),
    });

    let (http, _) = build_desktop_http(proxy_url)?;
    let url = format!("{}/api/register/getActiveCodeBySms", zaloapp_base.trim_end_matches('/'));
    let env = encrypt_desktop_get(&http, &url, "getactivecodebysms", clean_imei, &payload).await?;
    parse_desktop_status_envelope(env)
}

/// Validates an SMS OTP activation code and returns session `enk` + flow `token` (`GET /api/register/validateActiveCode`).
#[allow(clippy::too_many_arguments)]
pub async fn validate_otp_active_code(
    phone_num: &str,
    iso_code: &str,
    otp_code: &str,
    reset_passw: bool,
    active_type: i32,
    imei: &str,
    computer_name: &str,
    language: &str,
    proxy_url: Option<&str>,
) -> Result<OtpValidationResult> {
    validate_otp_active_code_with_base(
        DEFAULT_ZALOAPP_AUTH_BASE,
        phone_num,
        iso_code,
        otp_code,
        reset_passw,
        active_type,
        imei,
        computer_name,
        language,
        proxy_url,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn validate_otp_active_code_with_base(
    zaloapp_base: &str,
    phone_num: &str,
    iso_code: &str,
    otp_code: &str,
    reset_passw: bool,
    active_type: i32,
    imei: &str,
    computer_name: &str,
    language: &str,
    proxy_url: Option<&str>,
) -> Result<OtpValidationResult> {
    let clean_phone = phone_num.trim();
    let clean_otp = otp_code.trim();
    let clean_imei = imei.trim();
    if clean_phone.is_empty() {
        return Err(ZaloError::MissingCredentials("phone_num"));
    }
    if clean_otp.is_empty() {
        return Err(ZaloError::InvalidArgument("otp_code cannot be empty".into()));
    }
    if clean_imei.is_empty() {
        return Err(ZaloError::MissingCredentials("imei"));
    }

    let comp = normalize_computer_name(computer_name);
    let lang = normalize_auth_lang(language);
    let iso = normalize_iso_code(iso_code);
    let payload = serde_json::json!({
        "imei": clean_imei,
        "computer_name": comp,
        "phone_num": clean_phone,
        "iso_code": iso,
        "otp_code": clean_otp,
        "time_zone": "+07:00",
        "reset_passw": i32::from(reset_passw),
        "active_type": active_type,
        "language": lang,
    });

    let (http, _) = build_desktop_http(proxy_url)?;
    let url = format!("{}/api/register/validateActiveCode", zaloapp_base.trim_end_matches('/'));
    let env = encrypt_desktop_get(&http, &url, "validateactivecode", clean_imei, &payload).await?;
    parse_otp_validation_envelope(env)
}

/// Resets an account password using OTP-validated `resetpwd_token` + `enk` and logs in (`GET /api/login/loginByResetPwd`).
#[allow(clippy::too_many_arguments)]
pub async fn login_by_reset_password(
    phone_num: &str,
    iso_code: &str,
    passwd: &str,
    resetpwd_token: &str,
    enk: &str,
    imei: &str,
    computer_name: &str,
    language: &str,
    proxy_url: Option<&str>,
) -> Result<DesktopLoginOutcome> {
    login_by_reset_password_with_base(
        DEFAULT_ZALOAPP_AUTH_BASE,
        DEFAULT_AUTH_BASE,
        phone_num,
        iso_code,
        passwd,
        resetpwd_token,
        enk,
        imei,
        computer_name,
        language,
        proxy_url,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn login_by_reset_password_with_base(
    zaloapp_base: &str,
    handshake_base: &str,
    phone_num: &str,
    iso_code: &str,
    passwd: &str,
    resetpwd_token: &str,
    enk: &str,
    imei: &str,
    computer_name: &str,
    language: &str,
    proxy_url: Option<&str>,
) -> Result<DesktopLoginOutcome> {
    let clean_phone = phone_num.trim();
    let clean_token = resetpwd_token.trim();
    let clean_enk = enk.trim();
    let clean_imei = imei.trim();
    if clean_phone.is_empty() {
        return Err(ZaloError::MissingCredentials("phone_num"));
    }
    if passwd.is_empty() {
        return Err(ZaloError::MissingCredentials("password"));
    }
    if clean_token.is_empty() {
        return Err(ZaloError::InvalidArgument("resetpwd_token cannot be empty".into()));
    }
    if clean_enk.is_empty() {
        return Err(ZaloError::MissingCredentials("enk"));
    }
    if clean_imei.is_empty() {
        return Err(ZaloError::MissingCredentials("imei"));
    }

    let comp = normalize_computer_name(computer_name);
    let lang = normalize_auth_lang(language);
    let iso = normalize_iso_code(iso_code);
    let enc_pw = crypto::encode_aes(clean_enk, passwd)?;
    let payload = serde_json::json!({
        "phone_num": clean_phone,
        "iso_code": iso,
        "passwd": enc_pw,
        "re_passwd": enc_pw,
        "imei": clean_imei,
        "time_zone": "+07:00",
        "language": lang,
        "computer_name": comp,
        "resetpwd_token": clean_token,
    });

    let (http, ua) = build_desktop_http(proxy_url)?;
    let url = format!("{}/api/login/loginByResetPwd", zaloapp_base.trim_end_matches('/'));
    let env = encrypt_desktop_get(&http, &url, "loginbyresetpwd", clean_imei, &payload).await?;
    resolve_desktop_login_outcome(
        &http,
        handshake_base,
        clean_imei,
        &ua,
        &comp,
        lang,
        proxy_url,
        env,
    )
    .await
}

/// Registers a new Zalo account with password using OTP-validated `signup_token` + `enk` and logs in (`GET /api/register/signUpWithPwd`).
#[allow(clippy::too_many_arguments)]
pub async fn sign_up_with_password(
    phone_num: &str,
    iso_code: &str,
    passwd: &str,
    signup_token: &str,
    enk: &str,
    imei: &str,
    computer_name: &str,
    language: &str,
    proxy_url: Option<&str>,
) -> Result<DesktopLoginOutcome> {
    sign_up_with_password_with_base(
        DEFAULT_ZALOAPP_AUTH_BASE,
        DEFAULT_AUTH_BASE,
        phone_num,
        iso_code,
        passwd,
        signup_token,
        enk,
        imei,
        computer_name,
        language,
        proxy_url,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn sign_up_with_password_with_base(
    zaloapp_base: &str,
    handshake_base: &str,
    phone_num: &str,
    iso_code: &str,
    passwd: &str,
    signup_token: &str,
    enk: &str,
    imei: &str,
    computer_name: &str,
    language: &str,
    proxy_url: Option<&str>,
) -> Result<DesktopLoginOutcome> {
    let clean_phone = phone_num.trim();
    let clean_token = signup_token.trim();
    let clean_enk = enk.trim();
    let clean_imei = imei.trim();
    if clean_phone.is_empty() {
        return Err(ZaloError::MissingCredentials("phone_num"));
    }
    if passwd.is_empty() {
        return Err(ZaloError::MissingCredentials("password"));
    }
    if clean_token.is_empty() {
        return Err(ZaloError::InvalidArgument("signup_token cannot be empty".into()));
    }
    if clean_enk.is_empty() {
        return Err(ZaloError::MissingCredentials("enk"));
    }
    if clean_imei.is_empty() {
        return Err(ZaloError::MissingCredentials("imei"));
    }

    let comp = normalize_computer_name(computer_name);
    let lang = normalize_auth_lang(language);
    let iso = normalize_iso_code(iso_code);
    let enc_pw = crypto::encode_aes(clean_enk, passwd)?;
    let payload = serde_json::json!({
        "phone_num": clean_phone,
        "iso_code": iso,
        "passwd": enc_pw,
        "re_passwd": enc_pw,
        "imei": clean_imei,
        "signup_token": clean_token,
        "time_zone": "+07:00",
        "language": lang,
        "computer_name": comp,
    });

    let (http, ua) = build_desktop_http(proxy_url)?;
    let url = format!("{}/api/register/signUpWithPwd", zaloapp_base.trim_end_matches('/'));
    let env = encrypt_desktop_get(&http, &url, "signupwithpwd", clean_imei, &payload).await?;
    resolve_desktop_login_outcome(
        &http,
        handshake_base,
        clean_imei,
        &ua,
        &comp,
        lang,
        proxy_url,
        env,
    )
    .await
}

fn build_desktop_http(proxy_url: Option<&str>) -> Result<(ZaloHttp, String)> {
    let ua = version::DESKTOP_USER_AGENT.to_string();
    let http = ZaloHttp::with_proxy(
        CookieJar::new(),
        Some(ua.clone()),
        ApiVersionInfo::desktop_windows(),
        proxy_url,
    )?;
    Ok((http, ua))
}

fn normalize_auth_lang(language: &str) -> &str {
    let trimmed = language.trim();
    if trimmed.is_empty() { "vi" } else { trimmed }
}

fn normalize_iso_code(iso_code: &str) -> String {
    let trimmed = iso_code.trim();
    if trimmed.is_empty() {
        "VN".to_string()
    } else {
        trimmed.to_ascii_uppercase()
    }
}

#[allow(clippy::too_many_arguments)]
async fn resolve_desktop_login_outcome(
    http: &ZaloHttp,
    handshake_base: &str,
    imei: &str,
    ua: &str,
    computer_name: &str,
    language: &str,
    proxy_url: Option<&str>,
    env: DesktopEnvelope,
) -> Result<DesktopLoginOutcome> {
    match env.error_code {
        0 => {
            if let Some(zpw_sek) = extract_non_empty_str(&env.data, "zpw_sek") {
                apply_desktop_zpw_sek_cookies(http.cookies(), &zpw_sek);
            }
            let quest_cert = extract_non_empty_str(&env.data, "quest_cert");
            let cptch_cert = extract_non_empty_str(&env.data, "cptch_cert");
            let session = perform_desktop_handshake_with_base(
                http,
                handshake_base,
                imei,
                ua,
                computer_name,
                language,
            )
            .await?;
            let client = ZaloClient::from_session_with_proxy(session.clone(), proxy_url)?;
            Ok(DesktopLoginOutcome::Success {
                client,
                session,
                quest_cert,
                cptch_cert,
            })
        }
        18036 => {
            let mut challenge = parse_security_question_challenge(&env.data)?;
            if challenge.message.is_empty() {
                challenge.message = env.best_message();
            }
            Ok(DesktopLoginOutcome::SecurityQuestionRequired { challenge })
        }
        18023 | 18027 | 18028 | 18029 => Ok(DesktopLoginOutcome::CaptchaRequired {
            error_code: env.error_code,
            message: env.best_message(),
        }),
        18077 | 18070 | 18071 | 18072 | 18040 => Ok(DesktopLoginOutcome::RequireQrLogin {
            error_code: env.error_code,
            message: env.best_message(),
        }),
        other => Ok(DesktopLoginOutcome::Failed {
            error_code: other,
            message: env.best_message(),
            reload_captcha: true,
        }),
    }
}

fn parse_desktop_status_envelope(env: DesktopEnvelope) -> Result<StatusResponse> {
    if env.error_code != 0 {
        return Err(ZaloError::api(Some(env.error_code), env.best_message()));
    }
    if env.data.is_null() {
        return Ok(StatusResponse::default());
    }
    if let Some(s) = env.data.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
            return Ok(StatusResponse::default());
        }
        return Ok(serde_json::from_str(trimmed)?);
    }
    Ok(serde_json::from_value(env.data)?)
}

fn json_value_as_bool(v: &serde_json::Value) -> bool {
    match v {
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::Number(n) => n.as_i64().unwrap_or(0) != 0,
        serde_json::Value::String(s) => {
            let t = s.trim();
            t == "1" || t.eq_ignore_ascii_case("true")
        }
        _ => false,
    }
}

fn parse_otp_validation_envelope(env: DesktopEnvelope) -> Result<OtpValidationResult> {
    match env.error_code {
        0 => {
            let enk = extract_non_empty_str(&env.data, "enk").unwrap_or_default();
            let token = ["token", "resetpwd_token", "signup_token"]
                .iter()
                .find_map(|k| extract_non_empty_str(&env.data, k))
                .unwrap_or_default();
            let require_seq = env
                .data
                .get("require_seq")
                .or_else(|| env.data.get("require_sec"))
                .or_else(|| env.data.get("requireSeq"))
                .is_some_and(json_value_as_bool);
            let question = if let Some(q) = env.data.get("question").filter(|v| v.is_object()) {
                Some(parse_security_question_challenge(q)?)
            } else if require_seq
                && (env.data.get("choices").is_some()
                    || env.data.get("question_type").is_some()
                    || env.data.get("questionType").is_some())
            {
                Some(parse_security_question_challenge(&env.data)?)
            } else {
                None
            };
            Ok(OtpValidationResult {
                enk,
                token,
                require_seq,
                question,
            })
        }
        18036 => {
            let mut challenge = parse_security_question_challenge(&env.data)?;
            if challenge.message.is_empty() {
                challenge.message = env.best_message();
            }
            let enk = extract_non_empty_str(&env.data, "enk").unwrap_or_default();
            let token = ["token", "resetpwd_token", "signup_token"]
                .iter()
                .find_map(|k| extract_non_empty_str(&env.data, k))
                .unwrap_or_default();
            Ok(OtpValidationResult {
                enk,
                token,
                require_seq: true,
                question: Some(challenge),
            })
        }
        code => Err(ZaloError::api(Some(code), env.best_message())),
    }
}

/// Logs out a Zalo Desktop session via `/api/v2/login/logOut` and `/api/login/logOut`,
/// and always clears stored session cookies.
pub async fn logout_desktop_request(
    http: &ZaloHttp,
    secret_key: &str,
    imei: &str,
    computer_name: &str,
    language: &str,
) -> Result<()> {
    logout_desktop_request_with_base(
        http,
        DEFAULT_AUTH_BASE,
        secret_key,
        imei,
        computer_name,
        language,
    )
    .await
}

async fn logout_desktop_request_with_base(
    http: &ZaloHttp,
    auth_base: &str,
    secret_key: &str,
    imei: &str,
    computer_name: &str,
    language: &str,
) -> Result<()> {
    let comp = normalize_computer_name(computer_name);
    let lang = if language.trim().is_empty() {
        "vi"
    } else {
        language.trim()
    };
    let unix_secs = Utc::now().timestamp();

    let result = async {
        http.set_api_version(ApiVersionInfo::desktop_windows());
        if !secret_key.trim().is_empty() {
            let payload = serde_json::json!({
                "time": unix_secs,
                "imei": imei,
                "computer_name": comp,
                "language": lang,
            });
            let encrypted = crypto::encode_aes(secret_key, &payload.to_string())?;
            let post_url = http.make_url(&format!("{auth_base}/api/v2/login/logOut"), &[], true)?;
            let post_resp = http
                .post_form(post_url, &[("params", encrypted.as_str())], None)
                .await?;
            if !post_resp.status().is_success() {
                return Err(ZaloError::api(
                    Some(i64::from(post_resp.status().as_u16())),
                    format!("Desktop v2 logout failed: {}", post_resp.status()),
                ));
            }
        }

        let time_str = unix_secs.to_string();
        let ver_str = version::DESKTOP_WIN_API_VERSION.to_string();
        let type_str = version::DESKTOP_WIN_API_TYPE.to_string();
        let get_url = http.make_url(
            &format!("{auth_base}/api/login/logOut"),
            &[
                ("time", &time_str),
                ("client_version", &ver_str),
                ("type", &type_str),
                ("imei", imei),
                ("computer_name", &comp),
            ],
            true,
        )?;
        let get_resp = http.get(get_url, None).await?;
        if !get_resp.status().is_success() {
            return Err(ZaloError::api(
                Some(i64::from(get_resp.status().as_u16())),
                format!("Desktop logout failed: {}", get_resp.status()),
            ));
        }

        Ok(())
    }
    .await;

    http.cookies().clear();
    result
}

/// Calls Zalo's `/keepalive` endpoint for an authenticated HTTP context.
pub async fn keep_alive_request(
    http: &ZaloHttp,
    chat_base_url: &str,
    imei: &str,
    secret_key: &str,
) -> Result<KeepAliveResponse> {
    let payload = serde_json::json!({ "imei": imei });
    let encrypted = crypto::encode_aes(secret_key, &payload.to_string())?;
    let url = http.make_url(
        &format!("{chat_base_url}/keepalive"),
        &[("params", &encrypted)],
        true,
    )?;
    let resp = http.get(url, None).await?;
    http.resolve_zalo_json(resp, None).await
}

/// Logs out the current session on `id.zalo.me` and expires cookies across Zalo domains.
pub async fn logout_request(http: &ZaloHttp) -> Result<()> {
    logout_request_with_base(http, "https://id.zalo.me").await
}

async fn logout_request_with_base(http: &ZaloHttp, id_base: &str) -> Result<()> {
    let base = id_base.trim_end_matches('/');
    let result: Result<()> = async {
        let token_url = Url::parse(&format!("{base}/jr/logout-token"))?;
        let token_resp = http
            .post_form(token_url, &[("continue", "https://chat.zalo.me/")], None)
            .await?;
        if !token_resp.status().is_success() {
            return Err(ZaloError::api(
                Some(i64::from(token_resp.status().as_u16())),
                format!("Failed to get logout token: {}", token_resp.status()),
            ));
        }

        #[derive(Deserialize)]
        struct TokenEnvelope {
            #[serde(default, deserialize_with = "crate::models::de_i64_from_any")]
            error_code: i64,
            #[serde(default, deserialize_with = "crate::models::de_string_from_any")]
            error_message: String,
            #[serde(default)]
            data: Option<TokenData>,
        }
        #[derive(Deserialize)]
        struct TokenData {
            #[serde(default, deserialize_with = "crate::models::de_opt_string_from_any")]
            token: Option<String>,
        }

        let token_json: TokenEnvelope = token_resp.json().await?;
        let token = token_json
            .data
            .and_then(|d| d.token)
            .filter(|t| !t.is_empty() && token_json.error_code == 0)
            .ok_or_else(|| {
                ZaloError::api(
                    Some(token_json.error_code),
                    if token_json.error_message.is_empty() {
                        "Failed to obtain logout token".to_string()
                    } else {
                        token_json.error_message
                    },
                )
            })?;

        let logout_url = Url::parse(&format!("{base}/account/logout"))?;
        let logout_resp = http.post_form(logout_url, &[("token", &token)], None).await?;
        if !logout_resp.status().is_success() {
            return Err(ZaloError::api(
                Some(i64::from(logout_resp.status().as_u16())),
                format!("Failed to logout: {}", logout_resp.status()),
            ));
        }

        let html = logout_resp.text().await?;
        let re = Regex::new(r"listSetSidUrls\s*:\s*(\[[^\]]*\])").expect("valid regex");
        if let Some(caps) = re.captures(&html)
            && let Some(arr_str) = caps.get(1).map(|m| m.as_str())
            && let Ok(urls) = serde_json::from_str::<Vec<String>>(arr_str)
        {
            for raw_url in urls {
                if let Ok(parsed) = Url::parse(&raw_url) {
                    let mut headers = HeaderMap::new();
                    headers.insert(
                        http::header::REFERER,
                        HeaderValue::from_static("https://id.zalo.me/"),
                    );
                    let _ = http.get(parsed, Some(headers)).await;
                }
            }
        }

        Ok(())
    }
    .await;

    http.cookies().clear();
    result
}

/// Fetches the QR login page version and generates a fresh QR code from `id.zalo.me`.
///
/// Exposed for integration verification and custom QR login orchestration.
pub async fn fetch_qr_generate(http: &ZaloHttp) -> Result<(String, Vec<u8>, String, String)> {
    let login_version = load_login_page(http).await?;
    let _ = get_id_login_info(http, &login_version).await;
    let _ = verify_client(http, &login_version).await;
    let qr_data = generate_qr(http, &login_version).await?;

    let b64 = qr_data
        .image
        .strip_prefix("data:image/png;base64,")
        .unwrap_or(&qr_data.image);
    let png_bytes = STANDARD
        .decode(b64.trim())
        .map_err(|e| ZaloError::Crypto(format!("Invalid QR base64 PNG: {e}")))?;

    Ok((login_version, png_bytes, qr_data.code, qr_data.token))
}

async fn run_qr_flow(
    user_agent: String,
    language: String,
    proxy_url: Option<String>,
    tx: mpsc::UnboundedSender<QrLoginEvent>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<()> {
    if *cancel_rx.borrow() {
        return Err(ZaloError::LoginQrAborted);
    }

    let jar = CookieJar::new();
    let http = ZaloHttp::with_proxy(
        jar,
        Some(user_agent.clone()),
        ApiVersionInfo::default(),
        proxy_url.as_deref(),
    )?;
    let (login_version, png_bytes, code, token) = fetch_qr_generate(&http).await?;

    if tx
        .send(QrLoginEvent::QrGenerated {
            png_bytes,
            code: code.clone(),
            token,
        })
        .is_err()
    {
        return Err(ZaloError::LoginQrAborted);
    }

    let expiry = tokio::time::sleep(QR_EXPIRE_DURATION);
    tokio::pin!(expiry);

    let scan_data = tokio::select! {
        res = waiting_scan_loop(&http, &login_version, &code) => res?,
        _ = &mut expiry => return Err(ZaloError::LoginQrExpired),
        _ = cancel_rx.changed() => return Err(ZaloError::LoginQrAborted),
    };

    if tx
        .send(QrLoginEvent::QrScanned {
            avatar: scan_data.avatar,
            display_name: scan_data.display_name,
        })
        .is_err()
    {
        return Err(ZaloError::LoginQrAborted);
    }

    tokio::select! {
        res = waiting_confirm_loop(&http, &login_version, &code) => res?,
        _ = &mut expiry => return Err(ZaloError::LoginQrExpired),
        _ = cancel_rx.changed() => return Err(ZaloError::LoginQrAborted),
    }

    check_session(&http).await?;
    let logged_in = check_jr_user_info(&http).await?;
    if !logged_in {
        return Err(ZaloError::NotLoggedIn);
    }

    let imei = crypto::generate_zalo_uuid(&user_agent);
    let session = perform_credential_handshake(&http, &imei, &user_agent, &language).await?;
    let _ = tx.send(QrLoginEvent::LoggedIn(session));
    Ok(())
}

async fn perform_credential_handshake(
    http: &ZaloHttp,
    imei: &str,
    user_agent: &str,
    language: &str,
) -> Result<ZaloSession> {
    let detected = version::fetch_api_version(http).await;
    http.set_api_version(detected);

    let login_info = fetch_wpa_login_info(http, imei, language).await?;
    let server_info = fetch_wpa_server_info(http, imei).await?;

    if login_info.uid.is_empty() || login_info.zpw_enk.is_empty() {
        return Err(ZaloError::api(
            None,
            "Zalo login response missing uid or zpw_enk",
        ));
    }

    Ok(ZaloSession {
        uid: login_info.uid.clone(),
        imei: imei.to_string(),
        secret_key: login_info.zpw_enk.clone(),
        user_agent: user_agent.to_string(),
        language: language.to_string(),
        api_version: detected,
        computer_name: "Web".to_string(),
        cookies: http.cookies().export_cookies(),
        zpw_chts_new: login_info.zpw_chts_new.clone(),
        zpw_ctrs_new: login_info.zpw_ctrs_new.clone(),
        login_info,
        server_info,
    })
}

/// Performs the Zalo Desktop Windows (`24 / 697`) login info & server info handshake.
pub async fn perform_desktop_handshake(
    http: &ZaloHttp,
    imei: &str,
    user_agent: &str,
    computer_name: &str,
    language: &str,
) -> Result<ZaloSession> {
    perform_desktop_handshake_with_base(
        http,
        DEFAULT_AUTH_BASE,
        imei,
        user_agent,
        computer_name,
        language,
    )
    .await
}

async fn perform_desktop_handshake_with_base(
    http: &ZaloHttp,
    auth_base: &str,
    imei: &str,
    user_agent: &str,
    computer_name: &str,
    language: &str,
) -> Result<ZaloSession> {
    let desktop_ver = ApiVersionInfo::desktop_windows();
    http.set_api_version(desktop_ver);

    let comp = normalize_computer_name(computer_name);
    let lang = if language.trim().is_empty() {
        "vi"
    } else {
        language.trim()
    };

    let login_info =
        fetch_wpa_login_info_with_base(http, auth_base, imei, lang, &comp).await?;
    let server_info = fetch_wpa_server_info_with_base(http, auth_base, imei, &comp).await?;

    if login_info.uid.is_empty() || login_info.zpw_enk.is_empty() {
        return Err(ZaloError::api(
            None,
            "Zalo desktop login response missing uid or zpw_enk",
        ));
    }

    Ok(ZaloSession {
        uid: login_info.uid.clone(),
        imei: imei.to_string(),
        secret_key: login_info.zpw_enk.clone(),
        user_agent: user_agent.to_string(),
        language: lang.to_string(),
        api_version: desktop_ver,
        computer_name: comp,
        cookies: http.cookies().export_cookies(),
        zpw_chts_new: login_info.zpw_chts_new.clone(),
        zpw_ctrs_new: login_info.zpw_ctrs_new.clone(),
        login_info,
        server_info,
    })
}

async fn run_desktop_qr_flow(
    config: DesktopQrLoginConfig,
    auth_base: &str,
    poll_timeout_override: Option<Duration>,
    tx: mpsc::UnboundedSender<QrLoginEvent>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<()> {
    if *cancel_rx.borrow() {
        return Err(ZaloError::LoginQrAborted);
    }

    let ua = config
        .user_agent
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| version::DESKTOP_USER_AGENT.to_string());
    let lang = config
        .language
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "vi".to_string());
    let imei = config
        .imei
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| crypto::generate_zalo_uuid(&ua));
    let computer_name = normalize_computer_name(config.computer_name.as_deref().unwrap_or(""));

    let http = ZaloHttp::with_proxy(
        CookieJar::new(),
        Some(ua.clone()),
        ApiVersionInfo::desktop_windows(),
        config.proxy_url.as_deref(),
    )?;

    let reqqr_payload = serde_json::json!({
        "language": lang,
        "client_time": Utc::now().timestamp(),
        "imei": imei,
        "computer_name": computer_name,
        "logged_uids": config.logged_uids,
        "self_g": 0,
        "qr_form": 0,
    });

    let reqqr_url = format!("{auth_base}/api/login/reqqr");
    let reqqr_outcome = tokio::select! {
        res = send_desktop_encrypted_raw(&http, &reqqr_url, DesktopMethod::Get, "reqqr", &imei, &reqqr_payload) => res?,
        _ = cancel_rx.changed() => return Err(ZaloError::LoginQrAborted),
    };

    let reqqr_env = reqqr_outcome.into_envelope();
    if reqqr_env.error_code == 18012 {
        emit_qr_rate_limited(&tx, &reqqr_env);
        return Ok(());
    }
    if reqqr_env.error_code != 0 {
        return Err(ZaloError::api(
            Some(reqqr_env.error_code),
            reqqr_env.best_message(),
        ));
    }

    let mut qr_state = parse_desktop_qr_data(reqqr_env.data, None)?;
    if tx
        .send(QrLoginEvent::QrReadyDesktop {
            png_bytes: qr_state.png_bytes.clone(),
            code: qr_state.code.clone(),
            token: qr_state.token.clone(),
            timeout_secs: qr_state.qr_timeout,
        })
        .is_err()
    {
        return Err(ZaloError::LoginQrAborted);
    }

    let mut scan_attempts = qr_state.qr_retry.max(1);
    let scan_data = loop {
        let scan_url_raw = resolve_poll_url(auth_base, &qr_state.chk_wait_scan);
        let scan_url_str = append_lang_query(&scan_url_raw, &lang);
        let scan_url = Url::parse(&scan_url_str)?;
        let timeout = poll_timeout_override
            .unwrap_or_else(|| Duration::from_secs(qr_state.qr_timeout.max(30)));

        match desktop_poll_once(&http, scan_url, timeout, &mut cancel_rx).await? {
            None => {
                scan_attempts -= 1;
                if scan_attempts == 0 {
                    return Err(ZaloError::LoginQrExpired);
                }
            }
            Some(env) => match env.error_code {
                0 => {
                    let scan: QrScanData = serde_json::from_value(env.data)?;
                    break scan;
                }
                -20 => {
                    qr_state = parse_desktop_qr_data(env.data, Some(&qr_state))?;
                    scan_attempts = qr_state.qr_retry.max(1);
                    if tx
                        .send(QrLoginEvent::QrReadyDesktop {
                            png_bytes: qr_state.png_bytes.clone(),
                            code: qr_state.code.clone(),
                            token: qr_state.token.clone(),
                            timeout_secs: qr_state.qr_timeout,
                        })
                        .is_err()
                    {
                        return Err(ZaloError::LoginQrAborted);
                    }
                }
                18012 => {
                    emit_qr_rate_limited(&tx, &env);
                    return Ok(());
                }
                -21 => return Err(ZaloError::LoginQrExpired),
                18010 | -13 => {
                    return Err(ZaloError::LoginQrDeclined {
                        code: qr_state.code.clone(),
                    });
                }
                other => return Err(ZaloError::api(Some(other), env.best_message())),
            },
        }
    };

    if tx
        .send(QrLoginEvent::QrScanned {
            avatar: scan_data.avatar,
            display_name: scan_data.display_name,
        })
        .is_err()
    {
        return Err(ZaloError::LoginQrAborted);
    }

    let mut cfirm_attempts = qr_state.qr_retry.max(1);
    let cfirm_data = loop {
        let cfirm_url_str = resolve_poll_url(auth_base, &qr_state.chk_wait_cfirm);
        let cfirm_url = Url::parse(&cfirm_url_str)?;
        let timeout = poll_timeout_override
            .unwrap_or_else(|| Duration::from_secs(qr_state.qr_timeout.max(30)));

        match desktop_poll_once(&http, cfirm_url, timeout, &mut cancel_rx).await? {
            None => {
                cfirm_attempts -= 1;
                if cfirm_attempts == 0 {
                    return Err(ZaloError::LoginQrExpired);
                }
            }
            Some(env) => match env.error_code {
                0 => break env.data,
                18010 | -13 => {
                    return Err(ZaloError::LoginQrDeclined {
                        code: qr_state.code.clone(),
                    });
                }
                -21 => return Err(ZaloError::LoginQrExpired),
                18012 => {
                    emit_qr_rate_limited(&tx, &env);
                    return Ok(());
                }
                other => return Err(ZaloError::api(Some(other), env.best_message())),
            },
        }
    };

    let zpw_sek = extract_non_empty_str(&cfirm_data, "zpw_sek").ok_or_else(|| {
        ZaloError::api(None, "Desktop QR confirm response missing zpw_sek")
    })?;
    let cptch_cert = extract_non_empty_str(&cfirm_data, "cptch_cert");
    let recent_phone = cfirm_data
        .get("profile")
        .and_then(|p| extract_non_empty_str(p, "phonenum").or_else(|| extract_non_empty_str(p, "phone_num")));

    apply_desktop_zpw_sek_cookies(http.cookies(), &zpw_sek);
    let session = perform_desktop_handshake_with_base(
        &http,
        auth_base,
        &imei,
        &ua,
        &computer_name,
        &lang,
    )
    .await?;

    let _ = tx.send(QrLoginEvent::LoggedInDesktop {
        session: Box::new(session),
        cptch_cert,
        recent_phone,
    });
    Ok(())
}

async fn desktop_poll_once(
    http: &ZaloHttp,
    url: Url,
    timeout: Duration,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<Option<DesktopEnvelope>> {
    let resp = tokio::select! {
        res = http.get_with_timeout(url, None, timeout) => match res {
            Ok(resp) => resp,
            Err(ZaloError::Http(err)) if err.is_timeout() => return Ok(None),
            Err(err) => return Err(err),
        },
        _ = cancel_rx.changed() => return Err(ZaloError::LoginQrAborted),
    };

    if resp.status().as_u16() == 408 {
        return Ok(None);
    }
    if !resp.status().is_success() {
        return Err(ZaloError::api(
            Some(i64::from(resp.status().as_u16())),
            format!("Desktop QR poll failed with status {}", resp.status()),
        ));
    }

    let env: DesktopEnvelope = resp.json().await?;
    Ok(Some(env))
}

fn emit_qr_rate_limited(tx: &mpsc::UnboundedSender<QrLoginEvent>, env: &DesktopEnvelope) {
    let ms = extract_time_left_ms(&env.data);
    let retry_after_secs = ((ms + 500) / 1000).max(20);
    let message = if env.best_message().is_empty() {
        format!("Too many QR requests. Retry after {retry_after_secs}s")
    } else {
        env.best_message()
    };
    let _ = tx.send(QrLoginEvent::QrRateLimited {
        retry_after_secs,
        message,
    });
}

#[derive(Clone, Copy)]
enum DesktopMethod {
    Get,
    Post,
}

enum DesktopRawResponse {
    OuterError(DesktopEnvelope),
    Inner(DesktopEnvelope),
}

impl DesktopRawResponse {
    fn into_envelope(self) -> DesktopEnvelope {
        match self {
            Self::OuterError(env) | Self::Inner(env) => env,
        }
    }
}

async fn encrypt_desktop_get(
    http: &ZaloHttp,
    url: &str,
    req_type: &str,
    imei: &str,
    payload: &serde_json::Value,
) -> Result<DesktopEnvelope> {
    match send_desktop_encrypted_raw(http, url, DesktopMethod::Get, req_type, imei, payload).await?
    {
        DesktopRawResponse::OuterError(outer) => {
            Err(ZaloError::api(Some(outer.error_code), outer.best_message()))
        }
        DesktopRawResponse::Inner(inner) => Ok(inner),
    }
}

async fn encrypt_desktop_post(
    http: &ZaloHttp,
    url: &str,
    req_type: &str,
    imei: &str,
    payload: &serde_json::Value,
) -> Result<DesktopEnvelope> {
    match send_desktop_encrypted_raw(http, url, DesktopMethod::Post, req_type, imei, payload)
        .await?
    {
        DesktopRawResponse::OuterError(outer) => {
            Err(ZaloError::api(Some(outer.error_code), outer.best_message()))
        }
        DesktopRawResponse::Inner(inner) => Ok(inner),
    }
}

async fn send_desktop_encrypted_raw(
    http: &ZaloHttp,
    url: &str,
    method: DesktopMethod,
    req_type: &str,
    imei: &str,
    payload: &serde_json::Value,
) -> Result<DesktopRawResponse> {
    let now_ms = Utc::now().timestamp_millis().max(1);
    let encryptor = ParamsEncryptor::new(version::DESKTOP_WIN_API_TYPE, imei, now_ms)?;
    let encrypted = encryptor.encode_resp_aes_base64(&payload.to_string())?;

    let mut map = encryptor.params_map();
    map.insert("params".to_string(), encrypted);
    map.insert("type".to_string(), version::DESKTOP_WIN_API_TYPE.to_string());
    map.insert(
        "client_version".to_string(),
        version::DESKTOP_WIN_API_VERSION.to_string(),
    );
    let signkey = crypto::get_sign_key(req_type, &map);

    let mut pairs: Vec<(&str, &str)> = map.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    pairs.push(("signkey", &signkey));

    let resp = match method {
        DesktopMethod::Get => {
            let full_url = http.make_url(url, &pairs, false)?;
            http.get(full_url, None).await?
        }
        DesktopMethod::Post => {
            let parsed = Url::parse(url)?;
            http.post_form(parsed, &pairs, None).await?
        }
    };

    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        return Err(ZaloError::api(
            Some(i64::from(status.as_u16())),
            format!("HTTP request failed with status {status}: {text}"),
        ));
    }

    let outer: DesktopEnvelope = serde_json::from_str(&text)?;
    if outer.error_code != 0 {
        return Ok(DesktopRawResponse::OuterError(outer));
    }

    if let Some(encoded_str) = outer.data.as_str() {
        if encoded_str.trim().is_empty() {
            return Ok(DesktopRawResponse::Inner(DesktopEnvelope {
                error_code: 0,
                error_message: outer.error_message,
                error_message_localize: outer.error_message_localize,
                data: serde_json::Value::Null,
            }));
        }
        let decrypted = encryptor.decode_resp_aes(encoded_str)?;
        let inner: DesktopEnvelope = serde_json::from_str(&decrypted)?;
        Ok(DesktopRawResponse::Inner(inner))
    } else {
        Ok(DesktopRawResponse::Inner(outer))
    }
}

/// Fetches session kickout details (`POST /api/session/kickout-info` on `aext`), decrypting outer `data` with `enk`.
pub async fn get_session_kickout_info_with_http(
    http: &ZaloHttp,
    aext_base: Option<&str>,
    viewer_key: &str,
    enk: &str,
) -> Result<SessionKickoutInfo> {
    let clean_token = viewer_key.trim();
    let clean_enk = enk.trim();
    if clean_token.is_empty() || clean_enk.is_empty() {
        return Err(ZaloError::InvalidArgument(
            "viewer_key and enk cannot be empty".into(),
        ));
    }
    let base = aext_base
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_AEXT_BASE)
        .trim_end_matches('/');
    let url_str = format!("{base}/api/session/kickout-info");
    let url = http.make_url(&url_str, &[], true)?;
    let resp = http
        .post_form(url, &[("token", clean_token)], None)
        .await?;
    let raw_val = http.resolve_zalo_value(resp, None).await?;
    let decoded_val = match raw_val {
        serde_json::Value::String(ref enc) if !enc.trim().is_empty() => {
            let plain = crypto::decode_aes(clean_enk, enc.trim())?;
            serde_json::from_str::<serde_json::Value>(&plain)?
        }
        other => other,
    };
    let payload = if let Some(inner_data) = decoded_val.get("data").filter(|v| !v.is_null())
        && decoded_val.get("error_code").is_some()
    {
        if let Some(code) = decoded_val.get("error_code").and_then(|v| v.as_i64())
            && code != 0
        {
            let msg = decoded_val
                .get("error_message")
                .and_then(|v| v.as_str())
                .unwrap_or("Session kickout info failed");
            return Err(ZaloError::api(Some(code), msg));
        }
        inner_data.clone()
    } else {
        decoded_val
    };
    Ok(serde_json::from_value(payload)?)
}

#[derive(Debug, Deserialize)]
struct DesktopEnvelope {
    #[serde(default, deserialize_with = "crate::models::de_i64_from_any")]
    error_code: i64,
    #[serde(default, deserialize_with = "crate::models::de_string_from_any")]
    error_message: String,
    #[serde(default, deserialize_with = "crate::models::de_string_from_any")]
    error_message_localize: String,
    #[serde(default)]
    data: serde_json::Value,
}

impl DesktopEnvelope {
    fn best_message(&self) -> String {
        let loc = self.error_message_localize.trim();
        if !loc.is_empty() {
            return loc.to_string();
        }
        self.error_message.trim().to_string()
    }
}

#[derive(Debug, Default, Deserialize)]
struct RawDesktopQrData {
    #[serde(default, deserialize_with = "crate::models::de_string_from_any")]
    base64_qr: String,
    #[serde(default, deserialize_with = "crate::models::de_string_from_any")]
    chk_wait_scan: String,
    #[serde(default, deserialize_with = "crate::models::de_string_from_any")]
    chk_wait_cfirm: String,
    #[serde(default, deserialize_with = "crate::models::de_u64_from_any")]
    qr_timeout: u64,
    #[serde(default, deserialize_with = "crate::models::de_u32_from_any")]
    qr_retry: u32,
    #[serde(default, deserialize_with = "crate::models::de_string_from_any")]
    token: String,
    #[serde(default, deserialize_with = "crate::models::de_string_from_any")]
    code: String,
}

struct ParsedDesktopQr {
    png_bytes: Vec<u8>,
    chk_wait_scan: String,
    chk_wait_cfirm: String,
    qr_timeout: u64,
    qr_retry: u32,
    token: String,
    code: String,
}

fn parse_desktop_qr_data(
    value: serde_json::Value,
    prev: Option<&ParsedDesktopQr>,
) -> Result<ParsedDesktopQr> {
    let raw: RawDesktopQrData = serde_json::from_value(value)?;
    if raw.base64_qr.trim().is_empty() {
        return Err(ZaloError::api(
            None,
            "Desktop QR response missing base64_qr",
        ));
    }
    let png_bytes = decode_base64_image(&raw.base64_qr)?;

    let chk_wait_scan = if raw.chk_wait_scan.trim().is_empty() {
        prev.map(|p| p.chk_wait_scan.clone()).unwrap_or_default()
    } else {
        raw.chk_wait_scan.trim().to_string()
    };
    let chk_wait_cfirm = if raw.chk_wait_cfirm.trim().is_empty() {
        prev.map(|p| p.chk_wait_cfirm.clone()).unwrap_or_default()
    } else {
        raw.chk_wait_cfirm.trim().to_string()
    };
    if chk_wait_scan.is_empty() || chk_wait_cfirm.is_empty() {
        return Err(ZaloError::api(
            None,
            "Desktop QR response missing poll URLs",
        ));
    }

    let qr_timeout = if raw.qr_timeout > 0 {
        raw.qr_timeout
    } else {
        prev.map_or(180, |p| p.qr_timeout)
    };
    let qr_retry = if raw.qr_retry > 0 {
        raw.qr_retry
    } else {
        prev.map_or(3, |p| p.qr_retry)
    };

    let token = if !raw.token.trim().is_empty() {
        raw.token.trim().to_string()
    } else if let Some(qtok) = extract_url_token(&chk_wait_cfirm)
        .or_else(|| extract_url_token(&chk_wait_scan))
    {
        qtok
    } else {
        chk_wait_cfirm.clone()
    };

    let code = if !raw.code.trim().is_empty() {
        raw.code.trim().to_string()
    } else {
        token.clone()
    };

    Ok(ParsedDesktopQr {
        png_bytes,
        chk_wait_scan,
        chk_wait_cfirm,
        qr_timeout,
        qr_retry,
        token,
        code,
    })
}

fn extract_url_token(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    for key in ["token", "code", "qr_id"] {
        if let Some((_, val)) = parsed.query_pairs().find(|(k, _)| k == key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

#[derive(Debug, Default, Deserialize)]
struct RawCaptchaData {
    #[serde(
        alias = "cptch_token",
        default,
        deserialize_with = "crate::models::de_string_from_any"
    )]
    token: String,
    #[serde(
        alias = "captcha_img",
        alias = "captcha",
        alias = "base64_image",
        alias = "img",
        default,
        deserialize_with = "crate::models::de_string_from_any"
    )]
    image: String,
    #[serde(
        alias = "base64",
        default,
        deserialize_with = "crate::models::de_string_from_any"
    )]
    image_base64: String,
    #[serde(
        alias = "expire_time",
        default,
        deserialize_with = "crate::models::de_u64_from_any"
    )]
    expiration_time: u64,
}

impl RawCaptchaData {
    fn image_str(&self) -> &str {
        if !self.image.trim().is_empty() {
            &self.image
        } else {
            &self.image_base64
        }
    }
}

fn extract_i32_any(data: &serde_json::Value, keys: &[&str]) -> i32 {
    keys.iter()
        .find_map(|k| data.get(*k))
        .and_then(|v| {
            v.as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i32>().ok()))
        })
        .unwrap_or(0)
}

fn parse_security_question_challenge(data: &serde_json::Value) -> Result<SecurityQuestionChallenge> {
    let question_type = extract_i32_any(data, &["question_type", "questionType"]);
    let answer_type = extract_i32_any(data, &["answer_type", "answerType"]);
    let question_format = extract_i32_any(data, &["question_format", "questionFormat"]);
    let title = ["content", "title", "question", "desc"]
        .iter()
        .find_map(|k| extract_non_empty_str(data, k))
        .unwrap_or_default();
    let message = extract_non_empty_str(data, "message").unwrap_or_default();
    let cptch_cert = extract_non_empty_str(data, "cptch_cert");

    let raw_choices = ["choices", "answers", "list_answers", "options", "friends"]
        .iter()
        .find_map(|k| data.get(*k))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let mut choices = Vec::with_capacity(raw_choices.len());
    for item in raw_choices {
        match item {
            serde_json::Value::String(s) => {
                let trimmed = s.trim().to_string();
                if !trimmed.is_empty() {
                    choices.push(SecurityQuestionChoice {
                        id: trimmed.clone(),
                        label: trimmed,
                        avatar: String::new(),
                    });
                }
            }
            serde_json::Value::Number(n) => {
                let s = n.to_string();
                choices.push(SecurityQuestionChoice {
                    id: s.clone(),
                    label: s,
                    avatar: String::new(),
                });
            }
            serde_json::Value::Object(ref map) => {
                let obj = serde_json::Value::Object(map.clone());
                let id = ["id", "uid", "key", "value"]
                    .iter()
                    .find_map(|k| extract_non_empty_str(&obj, k))
                    .unwrap_or_default();
                let label = ["label", "display_name", "dName", "name", "title", "text"]
                    .iter()
                    .find_map(|k| extract_non_empty_str(&obj, k))
                    .unwrap_or_else(|| id.clone());
                let avatar = ["avatar", "avt", "thumb"]
                    .iter()
                    .find_map(|k| extract_non_empty_str(&obj, k))
                    .unwrap_or_default();
                if !id.is_empty() || !label.is_empty() {
                    choices.push(SecurityQuestionChoice { id, label, avatar });
                }
            }
            _ => {}
        }
    }

    Ok(SecurityQuestionChallenge {
        question_type,
        answer_type,
        question_format,
        title,
        choices,
        message,
        cptch_cert,
    })
}

fn decode_base64_image(raw: &str) -> Result<Vec<u8>> {
    let trimmed = raw.trim();
    let b64 = if let Some((_, payload)) = trimmed.split_once(";base64,") {
        payload
    } else {
        trimmed
    };
    STANDARD
        .decode(b64.trim())
        .map_err(|e| ZaloError::Crypto(format!("Invalid base64 image payload: {e}")))
}

fn extract_non_empty_str(obj: &serde_json::Value, key: &str) -> Option<String> {
    match obj.get(key)? {
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn extract_time_left_ms(data: &serde_json::Value) -> u64 {
    match data.get("time_left") {
        Some(serde_json::Value::Number(n)) => n.as_u64().unwrap_or(0),
        Some(serde_json::Value::String(s)) => s.trim().parse::<u64>().unwrap_or(0),
        _ => 0,
    }
}

fn append_lang_query(raw_url: &str, lang: &str) -> String {
    let lower_lang = lang.to_ascii_lowercase();
    if let Ok(parsed) = Url::parse(raw_url)
        && parsed.query_pairs().any(|(k, _)| k == "lang")
    {
        return raw_url.to_string();
    }
    let sep = if raw_url.contains('?') { '&' } else { '?' };
    format!("{raw_url}{sep}lang={lower_lang}")
}

fn resolve_poll_url(auth_base: &str, raw_url: &str) -> String {
    let trimmed = raw_url.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else if trimmed.starts_with('/') {
        format!("{}{}", auth_base.trim_end_matches('/'), trimmed)
    } else {
        format!("{}/{}", auth_base.trim_end_matches('/'), trimmed)
    }
}

fn normalize_computer_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        version::desktop_computer_name()
    } else {
        trimmed.to_string()
    }
}

#[derive(Debug, Deserialize)]
struct GenericEnvelope<T> {
    #[serde(default, deserialize_with = "crate::models::de_i64_from_any")]
    error_code: i64,
    #[serde(default, deserialize_with = "crate::models::de_string_from_any")]
    error_message: String,
    #[serde(default)]
    data: Option<T>,
}

#[derive(Debug, Default, Deserialize)]
struct QrGenerateData {
    #[serde(default, deserialize_with = "crate::models::de_string_from_any")]
    code: String,
    #[serde(default, deserialize_with = "crate::models::de_string_from_any")]
    image: String,
    #[serde(default, deserialize_with = "crate::models::de_string_from_any")]
    token: String,
}

#[derive(Debug, Default, Deserialize)]
struct QrScanData {
    #[serde(default, deserialize_with = "crate::models::de_string_from_any")]
    avatar: String,
    #[serde(default, deserialize_with = "crate::models::de_string_from_any")]
    display_name: String,
}

#[derive(Debug, Default, Deserialize)]
struct JrUserInfoData {
    #[serde(default, deserialize_with = "crate::models::de_bool_from_any")]
    logged: bool,
}

fn id_zalo_headers(referer: &'static str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(http::header::ACCEPT, HeaderValue::from_static("*/*"));
    headers.insert(
        http::header::ACCEPT_LANGUAGE,
        HeaderValue::from_static("vi-VN,vi;q=0.9,fr-FR;q=0.8,fr;q=0.7,en-US;q=0.6,en;q=0.5"),
    );
    headers.insert(http::header::REFERER, HeaderValue::from_static(referer));
    headers
}

async fn load_login_page(http: &ZaloHttp) -> Result<String> {
    let url = Url::parse("https://id.zalo.me/account?continue=https%3A%2F%2Fchat.zalo.me%2F")?;
    let mut headers = HeaderMap::new();
    headers.insert(
        http::header::ACCEPT,
        HeaderValue::from_static(
            "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8",
        ),
    );
    headers.insert(
        http::header::ACCEPT_LANGUAGE,
        HeaderValue::from_static("vi-VN,vi;q=0.9,fr-FR;q=0.8,fr;q=0.7,en-US;q=0.6,en;q=0.5"),
    );
    headers.insert(
        http::header::REFERER,
        HeaderValue::from_static("https://chat.zalo.me/"),
    );

    let resp = http.get(url, Some(headers)).await?;
    let html = resp.text().await?;
    let re = Regex::new(r"https://stc-zlogin\.zdn\.vn/main-([\d.]+)\.js").expect("valid regex");
    re.captures(&html)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
        .ok_or_else(|| ZaloError::api(None, "Cannot extract Zalo login page version"))
}

async fn get_id_login_info(http: &ZaloHttp, version: &str) -> Result<()> {
    let url = Url::parse("https://id.zalo.me/account/logininfo")?;
    let headers = id_zalo_headers("https://id.zalo.me/account?continue=https%3A%2F%2Fzalo.me%2Fpc");
    let _ = http
        .post_form(
            url,
            &[("continue", "https://zalo.me/pc"), ("v", version)],
            Some(headers),
        )
        .await?;
    Ok(())
}

async fn verify_client(http: &ZaloHttp, version: &str) -> Result<()> {
    let url = Url::parse("https://id.zalo.me/account/verify-client")?;
    let headers = id_zalo_headers("https://id.zalo.me/account?continue=https%3A%2F%2Fzalo.me%2Fpc");
    let _ = http
        .post_form(
            url,
            &[
                ("type", "device"),
                ("continue", "https://zalo.me/pc"),
                ("v", version),
            ],
            Some(headers),
        )
        .await?;
    Ok(())
}

async fn generate_qr(http: &ZaloHttp, version: &str) -> Result<QrGenerateData> {
    let url = Url::parse("https://id.zalo.me/account/authen/qr/generate")?;
    let headers = id_zalo_headers("https://id.zalo.me/account?continue=https%3A%2F%2Fzalo.me%2Fpc");
    let resp = http
        .post_form(
            url,
            &[("continue", "https://zalo.me/pc"), ("v", version)],
            Some(headers),
        )
        .await?;
    let env: GenericEnvelope<QrGenerateData> = resp.json().await?;
    if env.error_code != 0 {
        return Err(ZaloError::api(Some(env.error_code), env.error_message));
    }
    env.data
        .ok_or_else(|| ZaloError::api(None, "QR generate returned empty data"))
}

async fn throttle_fast_qr_poll(started: tokio::time::Instant) {
    if started.elapsed() < Duration::from_millis(300) {
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

async fn waiting_scan_loop(http: &ZaloHttp, version: &str, code: &str) -> Result<QrScanData> {
    let url = Url::parse("https://id.zalo.me/account/authen/qr/waiting-scan")?;
    waiting_scan_loop_with_url(http, url, version, code).await
}

async fn waiting_scan_loop_with_url(
    http: &ZaloHttp,
    url: Url,
    version: &str,
    code: &str,
) -> Result<QrScanData> {
    loop {
        let poll_started = tokio::time::Instant::now();
        let headers =
            id_zalo_headers("https://id.zalo.me/account?continue=https%3A%2F%2Fchat.zalo.me%2F");
        let resp = http
            .post_form(
                url.clone(),
                &[
                    ("code", code),
                    ("continue", "https://chat.zalo.me/"),
                    ("v", version),
                ],
                Some(headers),
            )
            .await?;
        let env: GenericEnvelope<QrScanData> = resp.json().await?;
        if env.error_code == 8 {
            throttle_fast_qr_poll(poll_started).await;
            continue;
        }
        if env.error_code != 0 {
            return Err(ZaloError::api(Some(env.error_code), env.error_message));
        }
        return env
            .data
            .ok_or_else(|| ZaloError::api(None, "QR waiting-scan returned null data"));
    }
}

async fn waiting_confirm_loop(http: &ZaloHttp, version: &str, code: &str) -> Result<()> {
    let url = Url::parse("https://id.zalo.me/account/authen/qr/waiting-confirm")?;
    waiting_confirm_loop_with_url(http, url, version, code).await
}

async fn waiting_confirm_loop_with_url(
    http: &ZaloHttp,
    url: Url,
    version: &str,
    code: &str,
) -> Result<()> {
    loop {
        let poll_started = tokio::time::Instant::now();
        let headers =
            id_zalo_headers("https://id.zalo.me/account?continue=https%3A%2F%2Fchat.zalo.me%2F");
        let resp = http
            .post_form(
                url.clone(),
                &[
                    ("code", code),
                    ("gToken", ""),
                    ("gAction", "CONFIRM_QR"),
                    ("continue", "https://chat.zalo.me/"),
                    ("v", version),
                ],
                Some(headers),
            )
            .await?;
        let env: GenericEnvelope<serde_json::Value> = resp.json().await?;
        if env.error_code == 8 {
            throttle_fast_qr_poll(poll_started).await;
            continue;
        }
        if env.error_code == -13 {
            return Err(ZaloError::LoginQrDeclined {
                code: code.to_string(),
            });
        }
        if env.error_code != 0 {
            return Err(ZaloError::api(Some(env.error_code), env.error_message));
        }
        return Ok(());
    }
}

async fn check_session(http: &ZaloHttp) -> Result<()> {
    let url = Url::parse(
        "https://id.zalo.me/account/checksession?continue=https%3A%2F%2Fchat.zalo.me%2Findex.html",
    )?;
    let mut headers = HeaderMap::new();
    headers.insert(
        http::header::ACCEPT,
        HeaderValue::from_static(
            "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,*/*;q=0.8",
        ),
    );
    headers.insert(
        http::header::REFERER,
        HeaderValue::from_static(
            "https://id.zalo.me/account?continue=https%3A%2F%2Fchat.zalo.me%2F",
        ),
    );
    let resp = http.get(url, Some(headers)).await?;
    let _ = resp.bytes().await?;
    Ok(())
}

async fn check_jr_user_info(http: &ZaloHttp) -> Result<bool> {
    let url = Url::parse("https://jr.chat.zalo.me/jr/userinfo")?;
    let headers = id_zalo_headers("https://chat.zalo.me/");
    let resp = http.get(url, Some(headers)).await?;
    let env: GenericEnvelope<JrUserInfoData> = resp.json().await?;
    if env.error_code != 0 {
        return Err(ZaloError::api(Some(env.error_code), env.error_message));
    }
    Ok(env.data.is_some_and(|d| d.logged))
}

fn map_wpa_http_status_error(context: &str, status: reqwest::StatusCode) -> ZaloError {
    if status == reqwest::StatusCode::REQUEST_TIMEOUT
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error()
    {
        ZaloError::Timeout(format!("{context}: transient HTTP {status}"))
    } else {
        ZaloError::api(Some(i64::from(status.as_u16())), format!("{context}: {status}"))
    }
}

async fn fetch_wpa_login_info(http: &ZaloHttp, imei: &str, language: &str) -> Result<LoginInfo> {
    fetch_wpa_login_info_with_computer(http, imei, language, "Web").await
}

async fn fetch_wpa_login_info_with_computer(
    http: &ZaloHttp,
    imei: &str,
    language: &str,
    computer_name: &str,
) -> Result<LoginInfo> {
    fetch_wpa_login_info_with_base(http, DEFAULT_AUTH_BASE, imei, language, computer_name).await
}

async fn fetch_wpa_login_info_with_base(
    http: &ZaloHttp,
    auth_base: &str,
    imei: &str,
    language: &str,
    computer_name: &str,
) -> Result<LoginInfo> {
    let ver = http.api_version();
    let now_ms = Utc::now().timestamp_millis();
    let payload = serde_json::json!({
        "computer_name": computer_name,
        "imei": imei,
        "language": language,
        "ts": now_ms,
    });
    let encryptor = ParamsEncryptor::new(ver.api_type, imei, now_ms)?;
    let encrypted_data = encryptor.encode_resp_aes_base64(&payload.to_string())?;

    let mut sign_params = encryptor.params_map();
    sign_params.insert("params".to_string(), encrypted_data.clone());
    sign_params.insert("type".to_string(), ver.api_type.to_string());
    sign_params.insert("client_version".to_string(), ver.api_version.to_string());
    let signkey = crypto::get_sign_key("getlogininfo", &sign_params);

    let mut query_pairs: Vec<(&str, String)> = sign_params
        .iter()
        .map(|(k, v)| (k.as_str(), v.clone()))
        .collect();
    query_pairs.push(("signkey", signkey));
    query_pairs.push(("nretry", "0".to_string()));
    let refs: Vec<(&str, &str)> = query_pairs.iter().map(|(k, v)| (*k, v.as_str())).collect();

    let url = http.make_url(&format!("{auth_base}/api/login/getLoginInfo"), &refs, true)?;
    let resp = http.get(url, None).await?;
    if !resp.status().is_success() {
        return Err(map_wpa_http_status_error(
            "Failed to fetch login info",
            resp.status(),
        ));
    }

    let outer: GenericEnvelope<String> = resp.json().await?;
    if outer.error_code != 0 {
        return Err(ZaloError::api(Some(outer.error_code), outer.error_message));
    }
    let encrypted_resp = outer
        .data
        .ok_or_else(|| ZaloError::api(None, "Missing encrypted getLoginInfo data"))?;
    let decrypted = encryptor.decode_resp_aes(&encrypted_resp)?;
    let inner: GenericEnvelope<LoginInfo> = serde_json::from_str(&decrypted)?;
    if inner.error_code != 0 {
        return Err(ZaloError::api(Some(inner.error_code), inner.error_message));
    }
    inner
        .data
        .ok_or_else(|| ZaloError::api(None, "Decrypted getLoginInfo contained null data"))
}

async fn fetch_wpa_server_info(http: &ZaloHttp, imei: &str) -> Result<ServerInfo> {
    fetch_wpa_server_info_with_computer(http, imei, "Web").await
}

async fn fetch_wpa_server_info_with_computer(
    http: &ZaloHttp,
    imei: &str,
    computer_name: &str,
) -> Result<ServerInfo> {
    fetch_wpa_server_info_with_base(http, DEFAULT_AUTH_BASE, imei, computer_name).await
}

async fn fetch_wpa_server_info_with_base(
    http: &ZaloHttp,
    auth_base: &str,
    imei: &str,
    computer_name: &str,
) -> Result<ServerInfo> {
    let ver = http.api_version();
    let api_type_str = ver.api_type.to_string();
    let api_ver_str = ver.api_version.to_string();

    let mut sign_params = BTreeMap::new();
    sign_params.insert("imei".to_string(), imei.to_string());
    sign_params.insert("type".to_string(), api_type_str.clone());
    sign_params.insert("client_version".to_string(), api_ver_str.clone());
    sign_params.insert("computer_name".to_string(), computer_name.to_string());
    let signkey = crypto::get_sign_key("getserverinfo", &sign_params);

    let url = http.make_url(
        &format!("{auth_base}/api/login/getServerInfo"),
        &[
            ("imei", imei),
            ("type", &api_type_str),
            ("client_version", &api_ver_str),
            ("computer_name", computer_name),
            ("signkey", &signkey),
        ],
        false,
    )?;
    let resp = http.get(url, None).await?;
    if !resp.status().is_success() {
        return Err(map_wpa_http_status_error(
            "Failed to fetch server info",
            resp.status(),
        ));
    }

    let env: GenericEnvelope<ServerInfo> = resp.json().await?;
    if env.error_code != 0 {
        return Err(ZaloError::api(Some(env.error_code), env.error_message));
    }
    env.data
        .ok_or_else(|| ZaloError::api(None, "getServerInfo returned null data"))
}

/// Checks for available Zalo Desktop client updates (`/api/login/chkUpdate`).
pub async fn check_client_update(
    imei: &str,
    api_version: Option<ApiVersionInfo>,
    proxy_url: Option<&str>,
) -> Result<ClientUpdateInfo> {
    let ver = api_version.unwrap_or_else(ApiVersionInfo::desktop_windows);
    let http = ZaloHttp::with_proxy(
        CookieJar::new(),
        Some(version::DESKTOP_USER_AGENT.to_string()),
        ver,
        proxy_url,
    )?;
    let effective_imei = if imei.trim().is_empty() {
        crypto::generate_zalo_uuid(version::DESKTOP_USER_AGENT)
    } else {
        imei.trim().to_string()
    };
    check_client_update_with_base(&http, DEFAULT_AUTH_BASE, &effective_imei).await
}

pub(crate) async fn check_client_update_request(
    http: &ZaloHttp,
    imei: &str,
) -> Result<ClientUpdateInfo> {
    check_client_update_with_base(http, DEFAULT_AUTH_BASE, imei).await
}

async fn check_client_update_with_base(
    http: &ZaloHttp,
    auth_base: &str,
    imei: &str,
) -> Result<ClientUpdateInfo> {
    let clean_imei = imei.trim();
    if clean_imei.is_empty() {
        return Err(ZaloError::InvalidArgument(
            "Missing imei for check_client_update".into(),
        ));
    }
    let ver = http.api_version();
    let api_type_str = ver.api_type.to_string();
    let api_ver_str = ver.api_version.to_string();
    let url = http.make_url(
        &format!("{auth_base}/api/login/chkUpdate"),
        &[
            ("imei", clean_imei),
            ("type", &api_type_str),
            ("client_version", &api_ver_str),
        ],
        false,
    )?;
    let resp = http.get(url, None).await?;
    if !resp.status().is_success() {
        return Err(ZaloError::api(
            Some(i64::from(resp.status().as_u16())),
            format!("Failed to check client update: {}", resp.status()),
        ));
    }
    let env: DesktopEnvelope = resp.json().await?;
    parse_client_update_envelope(env)
}

fn parse_client_update_envelope(env: DesktopEnvelope) -> Result<ClientUpdateInfo> {
    match env.error_code {
        0 => {
            let mut info: ClientUpdateInfo = if env.data.is_null() {
                ClientUpdateInfo::default()
            } else {
                serde_json::from_value(env.data)?
            };
            info.error_code = 0;
            if !info.has_update && !info.update_url.trim().is_empty() {
                info.has_update = true;
            }
            Ok(info)
        }
        1001 | 1002 => Ok(ClientUpdateInfo {
            error_code: env.error_code,
            has_update: false,
            description: env.best_message(),
            ..Default::default()
        }),
        code => Err(ZaloError::api(Some(code), env.best_message())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::{BlockDecryptMut, KeyIvInit};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    struct TestHttpRequest {
        method: String,
        path: String,
        query: BTreeMap<String, String>,
        body: String,
    }

    async fn read_http_request(sock: &mut TcpStream) -> TestHttpRequest {
        let mut buf = Vec::with_capacity(4096);
        let mut tmp = [0u8; 2048];
        let header_end;
        loop {
            let n = sock.read(&mut tmp).await.unwrap();
            if n == 0 {
                header_end = buf.len();
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = pos + 4;
                break;
            }
        }
        let header_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let content_length = header_str
            .lines()
            .find_map(|line| {
                let (k, v) = line.split_once(':')?;
                k.trim()
                    .eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while buf.len() < header_end + content_length {
            let n = sock.read(&mut tmp).await.unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }

        let first_line = header_str.lines().next().unwrap_or("");
        let mut parts = first_line.split_whitespace();
        let method = parts.next().unwrap_or("").to_string();
        let target = parts.next().unwrap_or("/");
        let (path, raw_query) = target.split_once('?').unwrap_or((target, ""));
        let query: BTreeMap<String, String> = url::form_urlencoded::parse(raw_query.as_bytes())
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        let body_end = (header_end + content_length).min(buf.len());
        let body = String::from_utf8_lossy(&buf[header_end..body_end]).to_string();
        TestHttpRequest {
            method,
            path: path.to_string(),
            query,
            body,
        }
    }

    async fn write_http_response(sock: &mut TcpStream, status: &str, body: &str) {
        let resp = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = sock.write_all(resp.as_bytes()).await;
    }

    fn decrypt_req_params(params_map: &BTreeMap<String, String>) -> (ParamsEncryptor, serde_json::Value) {
        let zcid = params_map.get("zcid").unwrap();
        let zcid_ext = params_map.get("zcid_ext").unwrap();
        let raw_zcid = hex::decode(zcid).unwrap();
        let key = b"3FC4F0D2AB50057BCE0D90D9187A22B1";
        let dec = cbc::Decryptor::<aes::Aes256>::new_from_slices(key, &[0u8; 16])
            .unwrap()
            .decrypt_padded_vec_mut::<aes::cipher::block_padding::Pkcs7>(&raw_zcid)
            .unwrap();
        let dec_str = String::from_utf8(dec).unwrap();
        let mut segs = dec_str.splitn(3, ',');
        let api_type: u32 = segs.next().unwrap().parse().unwrap();
        let imei = segs.next().unwrap();
        let ts: i64 = segs.next().unwrap().parse().unwrap();
        let encryptor = ParamsEncryptor::new_with_ext(api_type, imei, ts, zcid_ext).unwrap();
        assert_eq!(&encryptor.zcid, zcid);

        let pt = encryptor.decode_resp_aes(params_map.get("params").unwrap()).unwrap();
        let val: serde_json::Value = serde_json::from_str(&pt).unwrap();
        (encryptor, val)
    }

    fn sample_login_info_json(uid: &str, secret_key_b64: &str) -> serde_json::Value {
        serde_json::json!({
            "error_code": 0,
            "error_message": "Successful.",
            "data": {
                "uid": uid,
                "zpw_enk": secret_key_b64,
                "send2me_id": uid,
                "zpw_ws": ["wss://ws1.chat.zalo.me/"],
                "zpw_chts_new": ["https://lp1.chat.zalo.me"],
                "zpw_ctrs_new": ["https://ctrl1.chat.zalo.me"],
                "zpw_service_map_v3": {
                    "chat": ["https://wpa.chat.zalo.me"]
                },
                "language": "vi"
            }
        })
    }

    fn sample_server_info_json() -> serde_json::Value {
        serde_json::json!({
            "error_code": 0,
            "error_message": "Successful.",
            "data": {
                "settings": {}
            }
        })
    }

    #[test]
    fn apply_desktop_zpw_sek_cookies_sets_all_three_domains() {
        let jar = CookieJar::new();
        apply_desktop_zpw_sek_cookies(&jar, "sek_desktop_token");

        let exported = jar.export_cookies();
        assert_eq!(exported.len(), 3);
        for domain in ["zaloapp.com", "zalo.me", "chat.zalo.me"] {
            let cookie = exported.iter().find(|c| c.domain == domain).unwrap();
            assert_eq!(cookie.name, "zpw_sek");
            assert_eq!(cookie.value, "sek_desktop_token");
            assert_eq!(cookie.path, "/");
            assert!(cookie.secure);
            assert!(cookie.http_only);
            assert!(!cookie.host_only);
            assert!(cookie.expires_epoch.unwrap() > Utc::now().timestamp() + 600_000);
        }

        assert!(
            jar.cookie_header_for_url(&Url::parse("https://zaloapp.com/api").unwrap())
                .contains("zpw_sek=sek_desktop_token")
        );
        assert!(
            jar.cookie_header_for_url(&Url::parse("https://wpa.chat.zalo.me/api").unwrap())
                .contains("zpw_sek=sek_desktop_token")
        );
        assert_eq!(
            jar.cookie_header_for_url(&Url::parse("http://chat.zalo.me/").unwrap()),
            ""
        );
    }

    #[tokio::test]
    async fn desktop_qr_login_direct_scan_and_confirm() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let key_b64 = STANDARD.encode(b"0123456789abcdef0123456789abcdef");

        let server_base = base_url.clone();
        let server_key = key_b64.clone();
        tokio::spawn(async move {
            for _ in 0..5 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut sock).await;
                match req.path.as_str() {
                    "/api/login/reqqr" => {
                        assert_eq!(req.query.get("type").map(String::as_str), Some("24"));
                        assert_eq!(
                            req.query.get("client_version").map(String::as_str),
                            Some("697")
                        );
                        let (enc, payload) = decrypt_req_params(&req.query);
                        assert_eq!(payload["self_g"], 0);
                        assert_eq!(payload["qr_form"], 0);
                        assert_eq!(payload["computer_name"], "MY-WIN-PC");

                        let inner = serde_json::json!({
                            "error_code": 0,
                            "data": {
                                "base64_qr": STANDARD.encode(b"\x89PNG\r\n\x1a\nQR1"),
                                "chk_wait_scan": format!("{server_base}/scan?token=tok1"),
                                "chk_wait_cfirm": format!("{server_base}/cfirm?token=tok1"),
                                "qr_timeout": 180,
                                "qr_retry": 3
                            }
                        });
                        let outer = serde_json::json!({
                            "error_code": 0,
                            "data": enc.encode_resp_aes_base64(&inner.to_string()).unwrap()
                        });
                        write_http_response(&mut sock, "200 OK", &outer.to_string()).await;
                    }
                    "/scan" => {
                        assert_eq!(req.query.get("lang").map(String::as_str), Some("vi"));
                        let body = serde_json::json!({
                            "error_code": 0,
                            "data": {
                                "avatar": "https://cdn/avt.jpg",
                                "display_name": "Alice Desktop"
                            }
                        });
                        write_http_response(&mut sock, "200 OK", &body.to_string()).await;
                    }
                    "/cfirm" => {
                        let body = serde_json::json!({
                            "error_code": 0,
                            "data": {
                                "zpw_sek": "sek_qr_confirmed",
                                "cptch_cert": "cert_qr_1",
                                "profile": { "phonenum": "0909123456" }
                            }
                        });
                        write_http_response(&mut sock, "200 OK", &body.to_string()).await;
                    }
                    "/api/login/getLoginInfo" => {
                        assert_eq!(req.query.get("type").map(String::as_str), Some("24"));
                        assert_eq!(
                            req.query.get("client_version").map(String::as_str),
                            Some("697")
                        );
                        let (enc, payload) = decrypt_req_params(&req.query);
                        assert_eq!(payload["computer_name"], "MY-WIN-PC");
                        let inner = sample_login_info_json("990011", &server_key);
                        let outer = serde_json::json!({
                            "error_code": 0,
                            "data": enc.encode_resp_aes_base64(&inner.to_string()).unwrap()
                        });
                        write_http_response(&mut sock, "200 OK", &outer.to_string()).await;
                    }
                    "/api/login/getServerInfo" => {
                        assert_eq!(req.query.get("type").map(String::as_str), Some("24"));
                        assert_eq!(
                            req.query.get("computer_name").map(String::as_str),
                            Some("MY-WIN-PC")
                        );
                        write_http_response(
                            &mut sock,
                            "200 OK",
                            &sample_server_info_json().to_string(),
                        )
                        .await;
                    }
                    other => panic!("unexpected path: {other}"),
                }
            }
        });

        let (_handle, mut rx) = QrLoginSession::start_desktop_with_base(
            DesktopQrLoginConfig {
                computer_name: Some("MY-WIN-PC".into()),
                language: Some("VI".into()),
                ..Default::default()
            },
            base_url,
            None,
        );

        let mut events = Vec::new();
        while let Some(ev) = rx.recv().await {
            let done = matches!(ev, QrLoginEvent::LoggedInDesktop { .. });
            events.push(ev);
            if done {
                break;
            }
        }
        assert_eq!(events.len(), 3);
        match &events[0] {
            QrLoginEvent::QrReadyDesktop {
                png_bytes,
                token,
                timeout_secs,
                ..
            } => {
                assert_eq!(png_bytes, b"\x89PNG\r\n\x1a\nQR1");
                assert_eq!(token, "tok1");
                assert_eq!(*timeout_secs, 180);
            }
            other => panic!("expected QrReadyDesktop, got {other:?}"),
        }
        match &events[1] {
            QrLoginEvent::QrScanned {
                avatar,
                display_name,
            } => {
                assert_eq!(avatar, "https://cdn/avt.jpg");
                assert_eq!(display_name, "Alice Desktop");
            }
            other => panic!("expected QrScanned, got {other:?}"),
        }
        match &events[2] {
            QrLoginEvent::LoggedInDesktop {
                session,
                cptch_cert,
                recent_phone,
            } => {
                assert_eq!(session.uid, "990011");
                assert_eq!(session.api_version, ApiVersionInfo::desktop_windows());
                assert_eq!(session.computer_name, "MY-WIN-PC");
                assert_eq!(cptch_cert.as_deref(), Some("cert_qr_1"));
                assert_eq!(recent_phone.as_deref(), Some("0909123456"));
                assert_eq!(session.cookies.len(), 3);
            }
            other => panic!("expected LoggedInDesktop, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn desktop_qr_login_multilayer_renew_and_decline() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let server_base = base_url.clone();

        tokio::spawn(async move {
            for _ in 0..4 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut sock).await;
                match req.path.as_str() {
                    "/api/login/reqqr" => {
                        let (enc, _) = decrypt_req_params(&req.query);
                        let inner = serde_json::json!({
                            "error_code": 0,
                            "data": {
                                "base64_qr": STANDARD.encode(b"QR_LAYER_1"),
                                "chk_wait_scan": format!("{server_base}/scan1"),
                                "chk_wait_cfirm": format!("{server_base}/cfirm1"),
                                "qr_timeout": 0,
                                "qr_retry": 0
                            }
                        });
                        let outer = serde_json::json!({
                            "error_code": 0,
                            "data": enc.encode_resp_aes_base64(&inner.to_string()).unwrap()
                        });
                        write_http_response(&mut sock, "200 OK", &outer.to_string()).await;
                    }
                    "/scan1" => {
                        let body = serde_json::json!({
                            "error_code": -20,
                            "data": {
                                "base64_qr": STANDARD.encode(b"QR_LAYER_2"),
                                "chk_wait_scan": format!("{server_base}/scan2"),
                                "chk_wait_cfirm": format!("{server_base}/cfirm2?token=tok2"),
                                "qr_timeout": 120,
                                "qr_retry": 2
                            }
                        });
                        write_http_response(&mut sock, "200 OK", &body.to_string()).await;
                    }
                    "/scan2" => {
                        let body = serde_json::json!({
                            "error_code": 0,
                            "data": { "avatar": "av2", "display_name": "Bob" }
                        });
                        write_http_response(&mut sock, "200 OK", &body.to_string()).await;
                    }
                    "/cfirm2" => {
                        let body = serde_json::json!({
                            "error_code": 18010,
                            "error_message": "User declined"
                        });
                        write_http_response(&mut sock, "200 OK", &body.to_string()).await;
                    }
                    other => panic!("unexpected path: {other}"),
                }
            }
        });

        let (_handle, mut rx) =
            QrLoginSession::start_desktop_with_base(DesktopQrLoginConfig::default(), base_url, None);
        let mut events = Vec::new();
        while let Some(ev) = rx.recv().await {
            events.push(ev);
        }
        assert_eq!(events.len(), 4);
        assert!(matches!(
            &events[0],
            QrLoginEvent::QrReadyDesktop { png_bytes, timeout_secs: 180, .. } if png_bytes == b"QR_LAYER_1"
        ));
        assert!(matches!(
            &events[1],
            QrLoginEvent::QrReadyDesktop { png_bytes, token, timeout_secs: 120, .. }
                if png_bytes == b"QR_LAYER_2" && token == "tok2"
        ));
        assert!(matches!(&events[2], QrLoginEvent::QrScanned { display_name, .. } if display_name == "Bob"));
        assert!(matches!(&events[3], QrLoginEvent::QrDeclined { code } if code == "tok2"));
    }

    #[tokio::test]
    async fn desktop_qr_login_rate_limited_18012_and_timeout_408_expired() {
        // Part 1: 18012 rate limit from reqqr outer envelope
        let listener1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr1 = listener1.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut sock, _) = listener1.accept().await.unwrap();
            let _req = read_http_request(&mut sock).await;
            let body = serde_json::json!({
                "error_code": 18012,
                "error_message_localize": "Quá nhiều yêu cầu",
                "data": { "time_left": 45000 }
            });
            write_http_response(&mut sock, "200 OK", &body.to_string()).await;
        });

        let (_h1, mut rx1) = QrLoginSession::start_desktop_with_base(
            DesktopQrLoginConfig::default(),
            format!("http://{addr1}"),
            None,
        );
        let ev1 = rx1.recv().await.unwrap();
        match ev1 {
            QrLoginEvent::QrRateLimited {
                retry_after_secs,
                message,
            } => {
                assert_eq!(retry_after_secs, 45);
                assert_eq!(message, "Quá nhiều yêu cầu");
            }
            other => panic!("expected QrRateLimited, got {other:?}"),
        }

        // Part 2: HTTP 408 retry exhaustion then socket timeout exhaustion
        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let base2 = format!("http://{addr2}");
        let server_base2 = base2.clone();
        let poll_hits = Arc::new(AtomicUsize::new(0));
        let poll_hits_srv = Arc::clone(&poll_hits);
        tokio::spawn(async move {
            for idx in 0..3 {
                let (mut sock, _) = listener2.accept().await.unwrap();
                let req = read_http_request(&mut sock).await;
                if idx == 0 {
                    let (enc, _) = decrypt_req_params(&req.query);
                    let inner = serde_json::json!({
                        "error_code": 0,
                        "data": {
                            "base64_qr": STANDARD.encode(b"QR_TIMEOUT"),
                            "chk_wait_scan": format!("{server_base2}/scan_timeout"),
                            "chk_wait_cfirm": format!("{server_base2}/cfirm_timeout"),
                            "qr_timeout": 30,
                            "qr_retry": 2
                        }
                    });
                    let outer = serde_json::json!({
                        "error_code": 0,
                        "data": enc.encode_resp_aes_base64(&inner.to_string()).unwrap()
                    });
                    write_http_response(&mut sock, "200 OK", &outer.to_string()).await;
                } else {
                    poll_hits_srv.fetch_add(1, Ordering::SeqCst);
                    if idx == 1 {
                        write_http_response(&mut sock, "408 Request Timeout", "{}").await;
                    } else {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                }
            }
        });

        let (_h2, mut rx2) = QrLoginSession::start_desktop_with_base(
            DesktopQrLoginConfig::default(),
            base2,
            Some(Duration::from_millis(80)),
        );
        let mut evs2 = Vec::new();
        while let Some(ev) = rx2.recv().await {
            evs2.push(ev);
        }
        assert_eq!(poll_hits.load(Ordering::SeqCst), 2);
        assert!(matches!(evs2.last(), Some(QrLoginEvent::QrExpired)));
    }

    #[tokio::test]
    async fn desktop_support_countries_captcha_password_outcomes_and_logout() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let key_b64 = STANDARD.encode(b"0123456789abcdef0123456789abcdef");

        let pass_step = Arc::new(AtomicUsize::new(0));
        let pass_step_srv = Arc::clone(&pass_step);
        let captured_requests = Arc::new(Mutex::new(Vec::<String>::new()));
        let captured_srv = Arc::clone(&captured_requests);
        let server_key = key_b64.clone();

        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let req = read_http_request(&mut sock).await;
                captured_srv
                    .lock()
                    .unwrap()
                    .push(format!("{} {}", req.method, req.path));
                match req.path.as_str() {
                    "/api/login/getSupportCountry" => {
                        assert_eq!(req.query.get("language").map(String::as_str), Some("VN"));
                        assert_eq!(req.query.get("type").map(String::as_str), Some("24"));
                        assert_eq!(
                            req.query.get("client_version").map(String::as_str),
                            Some("697")
                        );
                        assert_eq!(req.query.get("zpw_ver").map(String::as_str), Some("697"));
                        assert_eq!(req.query.get("zpw_type").map(String::as_str), Some("24"));
                        let body = serde_json::json!({
                            "error_code": 0,
                            "data": {
                                "often_countries": [
                                    { "country_code": 84, "iso_country_code": "VN", "country_name": "Vietnam" }
                                ],
                                "countries": [
                                    { "country_code": 1, "iso_country_code": "US", "country_name": "United States" }
                                ]
                            }
                        });
                        write_http_response(&mut sock, "200 OK", &body.to_string()).await;
                    }
                    "/api/login/getCaptcha" => {
                        let (enc, payload) = decrypt_req_params(&req.query);
                        assert!(payload["client_time"].as_i64().unwrap() > 0);
                        assert_eq!(payload["computer_name"], "TEST-PC");
                        let inner = serde_json::json!({
                            "error_code": 0,
                            "data": {
                                "token": "cap_tok_1",
                                "captcha_img": STANDARD.encode(b"FAKEJPEG"),
                                "expiration_time": 300
                            }
                        });
                        let outer = serde_json::json!({
                            "error_code": 0,
                            "data": enc.encode_resp_aes_base64(&inner.to_string()).unwrap()
                        });
                        write_http_response(&mut sock, "200 OK", &outer.to_string()).await;
                    }
                    "/api/login/loginByPasswv2" => {
                        assert_eq!(req.method, "POST");
                        assert!(req.query.is_empty());
                        let form_map: BTreeMap<String, String> =
                            url::form_urlencoded::parse(req.body.as_bytes())
                                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                                .collect();
                        assert_eq!(form_map.get("type").map(String::as_str), Some("24"));
                        assert_eq!(
                            form_map.get("client_version").map(String::as_str),
                            Some("697")
                        );
                        let (enc, payload) = decrypt_req_params(&form_map);
                        let salt = payload["salt"].as_str().unwrap();
                        let cipher = PasswordCipher::new_with_salt(
                            payload["phone_num"].as_str().unwrap(),
                            payload["imei"].as_str().unwrap(),
                            salt,
                        )
                        .unwrap();
                        assert_eq!(
                            payload["password"].as_str().unwrap(),
                            cipher.encrypt_password("Secret123!").unwrap()
                        );

                        let step = pass_step_srv.fetch_add(1, Ordering::SeqCst);
                        let inner = match step {
                            0 => {
                                assert_eq!(payload["make_answer"], 0);
                                assert_eq!(payload["logged_uids"], "998877,665544");
                                serde_json::json!({
                                    "error_code": 18036,
                                    "error_message_localize": "Xác minh bạn bè",
                                    "data": {
                                        "questionType": 2,
                                        "answerType": 1,
                                        "questionFormat": 3,
                                        "content": "Chọn 3 người bạn",
                                        "cptch_cert": "cc_18036",
                                        "choices": [
                                            { "value": "101", "title": "An", "thumb": "a.jpg" },
                                            { "uid": "102", "display_name": "Binh", "avatar": "b.jpg" }
                                        ]
                                    }
                                })
                            }
                            1 => {
                                assert_eq!(payload["make_answer"], 1);
                                assert_eq!(payload["question_type"], 2);
                                assert_eq!(payload["answer_type"], 1);
                                assert_eq!(payload["answers"], "101,102");
                                assert_eq!(payload["cptch_cert"], "cc_18036");
                                serde_json::json!({
                                    "error_code": 0,
                                    "data": {
                                        "zpw_sek": "sek_pass_ok",
                                        "quest_cert": "qc_1",
                                        "cptch_cert": "cc_1"
                                    }
                                })
                            }
                            2 => serde_json::json!({
                                "error_code": 18029,
                                "error_message_localize": "Sai mã xác nhận"
                            }),
                            3 => serde_json::json!({
                                "error_code": 18077,
                                "error_message_localize": "Vui lòng đăng nhập bằng QR"
                            }),
                            _ => serde_json::json!({
                                "error_code": 18017,
                                "error_message_localize": "Sai mật khẩu"
                            }),
                        };
                        let outer = serde_json::json!({
                            "error_code": 0,
                            "data": enc.encode_resp_aes_base64(&inner.to_string()).unwrap()
                        });
                        write_http_response(&mut sock, "200 OK", &outer.to_string()).await;
                    }
                    "/api/login/getLoginInfo" => {
                        let (enc, _) = decrypt_req_params(&req.query);
                        let inner = sample_login_info_json("778899", &server_key);
                        let outer = serde_json::json!({
                            "error_code": 0,
                            "data": enc.encode_resp_aes_base64(&inner.to_string()).unwrap()
                        });
                        write_http_response(&mut sock, "200 OK", &outer.to_string()).await;
                    }
                    "/api/login/getServerInfo" => {
                        write_http_response(
                            &mut sock,
                            "200 OK",
                            &sample_server_info_json().to_string(),
                        )
                        .await;
                    }
                    "/api/v2/login/logOut" => {
                        assert_eq!(req.method, "POST");
                        assert_eq!(req.query.get("zpw_ver").map(String::as_str), Some("697"));
                        assert_eq!(req.query.get("zpw_type").map(String::as_str), Some("24"));
                        let form_map: BTreeMap<String, String> =
                            url::form_urlencoded::parse(req.body.as_bytes())
                                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                                .collect();
                        let dec = crypto::decode_aes(&server_key, form_map.get("params").unwrap())
                            .unwrap();
                        let v: serde_json::Value = serde_json::from_str(&dec).unwrap();
                        assert_eq!(v["imei"], "imei-pass-1");
                        assert_eq!(v["computer_name"], "TEST-PC");
                        write_http_response(&mut sock, "200 OK", r#"{"error_code":0}"#).await;
                    }
                    "/api/login/logOut" => {
                        assert_eq!(req.method, "GET");
                        assert_eq!(
                            req.query.get("client_version").map(String::as_str),
                            Some("697")
                        );
                        assert_eq!(req.query.get("type").map(String::as_str), Some("24"));
                        assert_eq!(req.query.get("zpw_ver").map(String::as_str), Some("697"));
                        assert_eq!(req.query.get("zpw_type").map(String::as_str), Some("24"));
                        write_http_response(&mut sock, "200 OK", r#"{"error_code":0}"#).await;
                    }
                    other => panic!("unexpected path: {other}"),
                }
            }
        });

        let fallback = default_support_countries();
        assert!(!fallback.often_countries.is_empty());
        assert!(!fallback.countries.is_empty());

        let countries =
            fetch_support_countries_with_base(&base_url, "imei-pass-1", "TEST-PC", None)
                .await
                .unwrap();
        assert_eq!(countries.often_countries[0].country_code, "84");
        assert_eq!(countries.countries[0].iso_country_code, "US");

        let captcha = fetch_login_captcha_with_base(&base_url, "imei-pass-1", "TEST-PC", None)
            .await
            .unwrap();
        assert_eq!(captcha.token, "cap_tok_1");
        assert_eq!(captcha.image_bytes, b"FAKEJPEG");
        assert_eq!(captcha.expiration_time, 300);

        let base_req = DesktopPasswordLoginRequest {
            phone_num: "0912345678".into(),
            iso_country_code: "VN".into(),
            password: "Secret123!".into(),
            captcha_token: captcha.token.clone(),
            captcha_answer: "ABCD".into(),
            imei: "imei-pass-1".into(),
            computer_name: "TEST-PC".into(),
            language: "vi".into(),
            logged_uids: vec!["998877".into(), "665544".into()],
            quest_cert: Some("prev_q".into()),
            cptch_cert: None,
            security_answer: None,
            proxy_url: None,
        };

        let out1 = login_with_password_desktop_with_base(&base_url, base_req.clone())
            .await
            .unwrap();
        let challenge = match out1 {
            PasswordLoginOutcome::SecurityQuestionRequired { challenge } => challenge,
            other => panic!("expected SecurityQuestionRequired, got {other:?}"),
        };
        assert_eq!(challenge.question_type, 2);
        assert_eq!(challenge.answer_type, 1);
        assert_eq!(challenge.question_format, 3);
        assert_eq!(challenge.title, "Chọn 3 người bạn");
        assert_eq!(challenge.cptch_cert.as_deref(), Some("cc_18036"));
        assert_eq!(challenge.choices.len(), 2);
        assert_eq!(challenge.choices[0].id, "101");
        assert_eq!(challenge.choices[0].label, "An");
        assert_eq!(challenge.choices[0].avatar, "a.jpg");

        let mut step2_req = base_req.clone();
        step2_req.cptch_cert = challenge.cptch_cert.clone();
        step2_req.security_answer = Some(SecurityQuestionAnswer {
            question_type: 2,
            answer_type: 1,
            answers: vec!["101".into(), "102".into()],
        });
        let out2 = login_with_password_desktop_with_base(&base_url, step2_req)
            .await
            .unwrap();
        let client = match out2 {
            PasswordLoginOutcome::Success {
                client,
                quest_cert,
                cptch_cert,
            } => {
                assert_eq!(quest_cert.as_deref(), Some("qc_1"));
                assert_eq!(cptch_cert.as_deref(), Some("cc_1"));
                client
            }
            other => panic!("expected Success, got {other:?}"),
        };

        assert_eq!(client.uid(), "778899");
        assert_eq!(client.session().computer_name, "TEST-PC");
        assert_eq!(
            client.session().api_version,
            ApiVersionInfo::desktop_windows()
        );
        let saved = client.export_credentials();
        assert_eq!(saved.api_type, 24);
        assert_eq!(saved.api_version, 697);
        assert_eq!(saved.computer_name, "TEST-PC");
        assert_eq!(saved.cookies.len(), 3);

        // Logout desktop clears cookies and hits both endpoints
        logout_desktop_request_with_base(
            client.http(),
            &base_url,
            client.secret_key(),
            client.imei(),
            "TEST-PC",
            client.language(),
        )
        .await
        .unwrap();
        assert!(client.http().cookies().export_cookies().is_empty());

        let out3 = login_with_password_desktop_with_base(&base_url, base_req.clone())
            .await
            .unwrap();
        assert!(matches!(
            out3,
            PasswordLoginOutcome::CaptchaRequired {
                error_code: 18029,
                ..
            }
        ));

        let out4 = login_with_password_desktop_with_base(&base_url, base_req.clone())
            .await
            .unwrap();
        assert!(matches!(
            out4,
            PasswordLoginOutcome::RequireQrLogin {
                error_code: 18077,
                ..
            }
        ));

        let out5 = login_with_password_desktop_with_base(&base_url, base_req)
            .await
            .unwrap();
        assert!(matches!(
            out5,
            PasswordLoginOutcome::Failed {
                error_code: 18017,
                reload_captcha: true,
                ..
            }
        ));

        let seen = captured_requests.lock().unwrap();
        assert!(seen.contains(&"POST /api/v2/login/logOut".to_string()));
        assert!(seen.contains(&"GET /api/login/logOut".to_string()));
    }

    #[tokio::test]
    async fn login_with_credentials_full_restores_desktop_session_and_defaults_ua() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let key_b64 = STANDARD.encode(b"0123456789abcdef0123456789abcdef");
        let server_key = key_b64.clone();

        tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut sock).await;
                match req.path.as_str() {
                    "/api/login/getLoginInfo" => {
                        assert_eq!(req.query.get("type").map(String::as_str), Some("24"));
                        let (enc, payload) = decrypt_req_params(&req.query);
                        assert_eq!(payload["computer_name"], "RESTORED-PC");
                        let inner = sample_login_info_json("556677", &server_key);
                        let outer = serde_json::json!({
                            "error_code": 0,
                            "data": enc.encode_resp_aes_base64(&inner.to_string()).unwrap()
                        });
                        write_http_response(&mut sock, "200 OK", &outer.to_string()).await;
                    }
                    "/api/login/getServerInfo" => {
                        assert_eq!(
                            req.query.get("computer_name").map(String::as_str),
                            Some("RESTORED-PC")
                        );
                        write_http_response(
                            &mut sock,
                            "200 OK",
                            &sample_server_info_json().to_string(),
                        )
                        .await;
                    }
                    other => panic!("unexpected path: {other}"),
                }
            }
        });

        let jar = CookieJar::new();
        apply_desktop_zpw_sek_cookies(&jar, "sek_restore");
        let client = login_with_credentials_full_with_base(
            jar.export_cookies(),
            "imei-restore",
            "",
            Some("vi".into()),
            Some(version::DESKTOP_WIN_API_TYPE),
            Some(version::DESKTOP_WIN_API_VERSION),
            Some("RESTORED-PC".into()),
            None,
            &base_url,
        )
        .await
        .unwrap();

        assert_eq!(client.uid(), "556677");
        assert_eq!(client.session().user_agent, version::DESKTOP_USER_AGENT);
        assert_eq!(client.session().computer_name, "RESTORED-PC");
        assert_eq!(
            client.session().api_version,
            ApiVersionInfo::desktop_windows()
        );
        assert_eq!(
            client.session().zpw_chts_new,
            vec!["https://lp1.chat.zalo.me"]
        );
        assert_eq!(
            client.session().zpw_ctrs_new,
            vec!["https://ctrl1.chat.zalo.me"]
        );
    }

    #[tokio::test]
    #[ignore]
    async fn live_fetch_version_and_qr_generate() {
        let jar = CookieJar::new();
        let http = ZaloHttp::new(jar, None, ApiVersionInfo::default()).unwrap();

        let ver = version::fetch_api_version(&http).await;
        println!("Detected Zalo API version: {ver:?}");
        assert!(ver.api_type > 0);
        assert!(ver.api_version > 0);

        let (login_ver, png_bytes, code, token) = fetch_qr_generate(&http).await.unwrap();
        println!(
            "QR generated: login_ver={login_ver}, png_len={}, code={}, token={}",
            png_bytes.len(),
            code,
            token
        );
        assert!(!login_ver.is_empty());
        assert!(!code.is_empty());
        assert!(!token.is_empty());
        assert!(png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    }

    #[tokio::test]
    #[ignore]
    async fn live_desktop_reqqr_captcha_and_countries() {
        let imei = crypto::generate_zalo_uuid(version::DESKTOP_USER_AGENT);
        let comp = version::desktop_computer_name();

        let countries = fetch_support_countries(&imei, &comp, None).await.unwrap();
        println!(
            "Support countries: often={}, all={}",
            countries.often_countries.len(),
            countries.countries.len()
        );
        assert!(
            countries
                .often_countries
                .iter()
                .any(|c| c.iso_country_code == "VN" && c.country_code == "84")
        );

        let captcha = fetch_login_captcha(&imei, &comp, None).await.unwrap();
        println!(
            "Captcha fetched: token_len={}, img_len={}, exp={}",
            captcha.token.len(),
            captcha.image_bytes.len(),
            captcha.expiration_time
        );
        assert!(!captcha.token.is_empty());
        assert!(!captcha.image_bytes.is_empty());

        let (handle, mut rx) = QrLoginSession::start_desktop(DesktopQrLoginConfig {
            imei: Some(imei),
            computer_name: Some(comp),
            ..Default::default()
        });
        let first_ev = tokio::time::timeout(Duration::from_secs(20), rx.recv())
            .await
            .expect("reqqr timeout")
            .expect("reqqr channel closed");
        handle.cancel();
        match first_ev {
            QrLoginEvent::QrReadyDesktop {
                png_bytes,
                code,
                token,
                timeout_secs,
            } => {
                println!(
                    "Desktop QR ready: png_len={}, code={}, token={}, timeout={timeout_secs}",
                    png_bytes.len(),
                    code,
                    token
                );
                assert!(png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
                assert!(!code.is_empty());
                assert!(timeout_secs > 0);
            }
            QrLoginEvent::QrRateLimited {
                retry_after_secs,
                message,
            } => {
                println!("Desktop QR rate limited: retry_after={retry_after_secs}s, msg={message}");
                assert!(retry_after_secs >= 20);
            }
            other => panic!("unexpected first desktop QR event: {other:?}"),
        }
    }

    #[tokio::test]
    async fn check_client_update_handles_available_1001_and_1002_outcomes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen_queries: Arc<Mutex<Vec<BTreeMap<String, String>>>> =
            Arc::new(Mutex::new(Vec::new()));
        let seen_srv = Arc::clone(&seen_queries);

        let srv = tokio::spawn(async move {
            for idx in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut sock).await;
                assert_eq!(req.method, "GET");
                assert_eq!(req.path, "/api/login/chkUpdate");
                seen_srv.lock().unwrap().push(req.query);
                let body = match idx {
                    0 => serde_json::json!({
                        "error_code": 0,
                        "error_message": "Successful.",
                        "data": {
                            "update_type": 2,
                            "percentage": 100,
                            "update_url": "https://cdn.zalo.me/ZaloSetup-26.12.0.exe",
                            "checksum": "abc123",
                            "update": 1,
                            "update_version": "26.12.0",
                            "update_version_text": "{\"vi\":\"26.12.0\"}",
                            "description": "Bug fixes"
                        }
                    }),
                    1 => serde_json::json!({
                        "error_code": 1001,
                        "error_message": "No new version available",
                        "data": null
                    }),
                    _ => serde_json::json!({
                        "error_code": 1002,
                        "error_message": "OS not supported",
                        "data": null
                    }),
                }
                .to_string();
                write_http_response(&mut sock, "200 OK", &body).await;
            }
        });

        let http = ZaloHttp::new(
            CookieJar::new(),
            None,
            ApiVersionInfo::desktop_windows(),
        )
        .unwrap();
        let base = format!("http://{addr}");

        let avail = check_client_update_with_base(&http, &base, "imei-upd")
            .await
            .unwrap();
        assert_eq!(avail.error_code, 0);
        assert!(avail.has_update);
        assert_eq!(avail.update_version, "26.12.0");
        assert_eq!(
            avail.update_url,
            "https://cdn.zalo.me/ZaloSetup-26.12.0.exe"
        );

        let up_to_date = check_client_update_with_base(&http, &base, "imei-upd")
            .await
            .unwrap();
        assert_eq!(up_to_date.error_code, 1001);
        assert!(!up_to_date.has_update);

        let unsupported = check_client_update_with_base(&http, &base, "imei-upd")
            .await
            .unwrap();
        assert_eq!(unsupported.error_code, 1002);
        assert!(!unsupported.has_update);

        let queries = seen_queries.lock().unwrap();
        assert_eq!(queries.len(), 3);
        assert_eq!(queries[0].get("imei").map(String::as_str), Some("imei-upd"));
        assert_eq!(
            queries[0].get("type").map(String::as_str),
            Some("24")
        );
        assert_eq!(
            queries[0].get("client_version").map(String::as_str),
            Some("697")
        );

        srv.abort();
    }

    #[tokio::test]
    async fn enterprise_email_otp_reset_password_and_signup_flows() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let session_key_b64 = STANDARD.encode(b"0123456789abcdef0123456789abcdef");
        let otp_enk_b64 = STANDARD.encode(b"fedcba9876543210fedcba9876543210");
        let server_key = session_key_b64.clone();
        let server_otp_enk = otp_enk_b64.clone();
        let captured = Arc::new(Mutex::new(Vec::<(String, serde_json::Value)>::new()));
        let captured_srv = Arc::clone(&captured);

        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let req = read_http_request(&mut sock).await;
                match req.path.as_str() {
                    "/api/enterprise/loginEmailPassword" => {
                        assert_eq!(req.method, "POST");
                        let form_map: BTreeMap<String, String> =
                            url::form_urlencoded::parse(req.body.as_bytes())
                                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                                .collect();
                        let (enc, payload) = decrypt_req_params(&form_map);
                        captured_srv
                            .lock()
                            .unwrap()
                            .push((req.path.clone(), payload.clone()));
                        assert_eq!(payload["email"], "dev@acme.com");
                        assert_eq!(payload["password"], "CorpPass123!");
                        assert_eq!(payload["cptch_token"], "cap_tok");
                        assert_eq!(payload["cptch_answer"], "XYZ1");
                        assert_eq!(payload["logged_uids"], "111,222");
                        let mut sign_map = BTreeMap::new();
                        for k in ["zcid", "zcid_ext", "enc_ver", "params", "type", "client_version"] {
                            sign_map.insert(k.to_string(), form_map[k].clone());
                        }
                        assert_eq!(
                            form_map["signkey"],
                            crypto::get_sign_key("loginemailpassword", &sign_map)
                        );
                        let inner = serde_json::json!({
                            "error_code": 0,
                            "data": { "zpw_sek": "sek_ent_1" }
                        });
                        let outer = serde_json::json!({
                            "error_code": 0,
                            "data": enc.encode_resp_aes_base64(&inner.to_string()).unwrap()
                        });
                        write_http_response(&mut sock, "200 OK", &outer.to_string()).await;
                    }
                    "/api/register/verifyPhone" => {
                        let (enc, payload) = decrypt_req_params(&req.query);
                        captured_srv
                            .lock()
                            .unwrap()
                            .push((req.path.clone(), payload.clone()));
                        assert_eq!(payload["context"], 2);
                        assert_eq!(payload["iso_code"], "VN");
                        let inner = serde_json::json!({ "error_code": 0, "data": { "status": 0 } });
                        let outer = serde_json::json!({
                            "error_code": 0,
                            "data": enc.encode_resp_aes_base64(&inner.to_string()).unwrap()
                        });
                        write_http_response(&mut sock, "200 OK", &outer.to_string()).await;
                    }
                    "/api/register/getActiveCodeBySms" => {
                        let (enc, payload) = decrypt_req_params(&req.query);
                        captured_srv
                            .lock()
                            .unwrap()
                            .push((req.path.clone(), payload.clone()));
                        assert_eq!(payload["context"], 2);
                        assert_eq!(payload["cptch_cert"], "cert_sms");
                        let inner = serde_json::json!({ "error_code": 0, "data": { "status": 0 } });
                        let outer = serde_json::json!({
                            "error_code": 0,
                            "data": enc.encode_resp_aes_base64(&inner.to_string()).unwrap()
                        });
                        write_http_response(&mut sock, "200 OK", &outer.to_string()).await;
                    }
                    "/api/register/validateActiveCode" => {
                        let (enc, payload) = decrypt_req_params(&req.query);
                        captured_srv
                            .lock()
                            .unwrap()
                            .push((req.path.clone(), payload.clone()));
                        assert_eq!(payload["time_zone"], "+07:00");
                        assert_eq!(payload["otp_code"], "482910");
                        assert_eq!(payload["reset_passw"], 1);
                        let inner = serde_json::json!({
                            "error_code": 0,
                            "data": {
                                "enk": server_otp_enk,
                                "token": "otp_tok_999",
                                "require_seq": false
                            }
                        });
                        let outer = serde_json::json!({
                            "error_code": 0,
                            "data": enc.encode_resp_aes_base64(&inner.to_string()).unwrap()
                        });
                        write_http_response(&mut sock, "200 OK", &outer.to_string()).await;
                    }
                    "/api/login/loginByResetPwd" => {
                        let (enc, payload) = decrypt_req_params(&req.query);
                        captured_srv
                            .lock()
                            .unwrap()
                            .push((req.path.clone(), payload.clone()));
                        assert_eq!(payload["time_zone"], "+07:00");
                        assert_eq!(payload["resetpwd_token"], "otp_tok_999");
                        assert_eq!(
                            crypto::decode_aes(&server_otp_enk, payload["passwd"].as_str().unwrap())
                                .unwrap(),
                            "NewResetPw1!"
                        );
                        assert_eq!(
                            crypto::decode_aes(
                                &server_otp_enk,
                                payload["re_passwd"].as_str().unwrap()
                            )
                            .unwrap(),
                            "NewResetPw1!"
                        );
                        let inner = serde_json::json!({
                            "error_code": 0,
                            "data": { "zpw_sek": "sek_reset_1" }
                        });
                        let outer = serde_json::json!({
                            "error_code": 0,
                            "data": enc.encode_resp_aes_base64(&inner.to_string()).unwrap()
                        });
                        write_http_response(&mut sock, "200 OK", &outer.to_string()).await;
                    }
                    "/api/register/signUpWithPwd" => {
                        let (enc, payload) = decrypt_req_params(&req.query);
                        captured_srv
                            .lock()
                            .unwrap()
                            .push((req.path.clone(), payload.clone()));
                        assert_eq!(payload["time_zone"], "+07:00");
                        assert_eq!(payload["signup_token"], "signup_tok_777");
                        assert_eq!(
                            crypto::decode_aes(&server_otp_enk, payload["passwd"].as_str().unwrap())
                                .unwrap(),
                            "SignupPw2@"
                        );
                        let inner = serde_json::json!({
                            "error_code": 0,
                            "data": { "zpw_sek": "sek_signup_1" }
                        });
                        let outer = serde_json::json!({
                            "error_code": 0,
                            "data": enc.encode_resp_aes_base64(&inner.to_string()).unwrap()
                        });
                        write_http_response(&mut sock, "200 OK", &outer.to_string()).await;
                    }
                    "/api/login/getLoginInfo" => {
                        let (enc, _) = decrypt_req_params(&req.query);
                        let inner = sample_login_info_json("889900", &server_key);
                        let outer = serde_json::json!({
                            "error_code": 0,
                            "data": enc.encode_resp_aes_base64(&inner.to_string()).unwrap()
                        });
                        write_http_response(&mut sock, "200 OK", &outer.to_string()).await;
                    }
                    "/api/login/getServerInfo" => {
                        write_http_response(
                            &mut sock,
                            "200 OK",
                            &sample_server_info_json().to_string(),
                        )
                        .await;
                    }
                    other => panic!("unexpected path: {other}"),
                }
            }
        });

        let ent = login_enterprise_email_password_with_base(
            &base_url,
            &base_url,
            "dev@acme.com",
            "CorpPass123!",
            "cap_tok",
            "XYZ1",
            "imei-ent",
            "ENT-PC",
            "vi",
            &["111".into(), "222".into()],
            None,
        )
        .await
        .unwrap();
        assert_eq!(ent.session().unwrap().uid, "889900");
        assert_eq!(ent.into_client().unwrap().uid(), "889900");

        let vp = verify_phone_for_auth_with_base(
            &base_url,
            "0912345678",
            "vn",
            1,
            "cap_1",
            "ANS1",
            "imei-otp",
            "OTP-PC",
            "vi",
            None,
        )
        .await
        .unwrap();
        assert_eq!(vp.status, 0);

        let sms = request_sms_otp_code_with_base(
            &base_url,
            "0912345678",
            "vn",
            1,
            Some("cert_sms"),
            "cap_2",
            "ANS2",
            "imei-otp",
            "OTP-PC",
            "vi",
            None,
        )
        .await
        .unwrap();
        assert_eq!(sms.status, 0);

        let otp = validate_otp_active_code_with_base(
            &base_url,
            "0912345678",
            "vn",
            "482910",
            true,
            1,
            "imei-otp",
            "OTP-PC",
            "vi",
            None,
        )
        .await
        .unwrap();
        assert_eq!(otp.enk, otp_enk_b64);
        assert_eq!(otp.token, "otp_tok_999");
        assert!(!otp.require_seq);
        assert!(otp.question.is_none());

        let reset = login_by_reset_password_with_base(
            &base_url,
            &base_url,
            "0912345678",
            "vn",
            "NewResetPw1!",
            &otp.token,
            &otp.enk,
            "imei-otp",
            "OTP-PC",
            "vi",
            None,
        )
        .await
        .unwrap();
        assert_eq!(reset.session().unwrap().uid, "889900");

        let signup = sign_up_with_password_with_base(
            &base_url,
            &base_url,
            "0912345678",
            "vn",
            "SignupPw2@",
            "signup_tok_777",
            &otp.enk,
            "imei-otp",
            "OTP-PC",
            "vi",
            None,
        )
        .await
        .unwrap();
        assert_eq!(signup.session().unwrap().uid, "889900");

        assert_eq!(captured.lock().unwrap().len(), 6);
        srv.abort();
    }

    #[tokio::test]
    async fn fetch_wpa_endpoints_classify_transient_statuses_as_timeout_and_4xx_as_api() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let srv = tokio::spawn(async move {
            for status in [
                "408 Request Timeout",
                "429 Too Many Requests",
                "503 Service Unavailable",
                "401 Unauthorized",
                "408 Request Timeout",
                "429 Too Many Requests",
                "502 Bad Gateway",
                "403 Forbidden",
            ] {
                let (mut sock, _) = listener.accept().await.unwrap();
                let _ = read_http_request(&mut sock).await;
                write_http_response(&mut sock, status, "{}").await;
            }
        });

        let http = ZaloHttp::new(CookieJar::new(), None, ApiVersionInfo::default()).unwrap();

        for _ in 0..3 {
            let err = fetch_wpa_login_info_with_base(&http, &base_url, "imei-1", "vi", "Web")
                .await
                .unwrap_err();
            assert!(matches!(err, ZaloError::Timeout(_)), "expected Timeout, got {err:?}");
        }
        let err_401 = fetch_wpa_login_info_with_base(&http, &base_url, "imei-1", "vi", "Web")
            .await
            .unwrap_err();
        assert!(matches!(err_401, ZaloError::Api { code: Some(401), .. }));

        for _ in 0..3 {
            let err = fetch_wpa_server_info_with_base(&http, &base_url, "imei-1", "Web")
                .await
                .unwrap_err();
            assert!(matches!(err, ZaloError::Timeout(_)), "expected Timeout, got {err:?}");
        }
        let err_403 = fetch_wpa_server_info_with_base(&http, &base_url, "imei-1", "Web")
            .await
            .unwrap_err();
        assert!(matches!(err_403, ZaloError::Api { code: Some(403), .. }));

        let _ = srv.await;
    }

    #[tokio::test]
    async fn logout_request_clears_cookies_on_success_and_error_paths() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let sid_hit = Arc::new(AtomicUsize::new(0));
        let sid_hit_srv = Arc::clone(&sid_hit);
        let base_for_srv = base_url.clone();

        let srv = tokio::spawn(async move {
            // Case 1: /jr/logout-token returns 500
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut sock).await;
                assert_eq!(req.path, "/jr/logout-token");
                write_http_response(&mut sock, "500 Internal Server Error", "{}").await;
            }
            // Case 2: /jr/logout-token succeeds, /account/logout returns 502
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut sock).await;
                assert_eq!(req.path, "/jr/logout-token");
                write_http_response(
                    &mut sock,
                    "200 OK",
                    r#"{"error_code":0,"data":{"token":"tok_abc"}}"#,
                )
                .await;

                let (mut sock, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut sock).await;
                assert_eq!(req.path, "/account/logout");
                write_http_response(&mut sock, "502 Bad Gateway", "err").await;
            }
            // Case 3: full success including listSetSidUrls GET
            {
                let (mut sock, _) = listener.accept().await.unwrap();
                let _ = read_http_request(&mut sock).await;
                write_http_response(
                    &mut sock,
                    "200 OK",
                    r#"{"error_code":0,"data":{"token":"tok_ok"}}"#,
                )
                .await;

                let (mut sock, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut sock).await;
                assert_eq!(req.path, "/account/logout");
                let html = format!(r#"<script>listSetSidUrls: ["{base_for_srv}/setsid"]</script>"#);
                write_http_response(&mut sock, "200 OK", &html).await;

                let (mut sock, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut sock).await;
                assert_eq!(req.path, "/setsid");
                sid_hit_srv.fetch_add(1, Ordering::SeqCst);
                write_http_response(&mut sock, "200 OK", "ok").await;
            }
        });

        let jar = CookieJar::new();
        let http = ZaloHttp::new(jar, None, ApiVersionInfo::default()).unwrap();

        apply_desktop_zpw_sek_cookies(http.cookies(), "sek_1");
        assert!(!http.cookies().export_cookies().is_empty());
        assert!(logout_request_with_base(&http, &base_url).await.is_err());
        assert!(http.cookies().export_cookies().is_empty());

        apply_desktop_zpw_sek_cookies(http.cookies(), "sek_2");
        assert!(logout_request_with_base(&http, &base_url).await.is_err());
        assert!(http.cookies().export_cookies().is_empty());

        apply_desktop_zpw_sek_cookies(http.cookies(), "sek_3");
        logout_request_with_base(&http, &base_url).await.unwrap();
        assert!(http.cookies().export_cookies().is_empty());
        assert_eq!(sid_hit.load(Ordering::SeqCst), 1);

        let _ = srv.await;
    }

    #[tokio::test]
    async fn qr_login_session_start_with_proxy_rejects_invalid_proxy_url() {
        let (_handle, mut rx) = QrLoginSession::start_with_proxy(
            None,
            Some("vi".into()),
            Some("ftp://127.0.0.1:21"),
        );
        let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("proxy validation event timeout")
            .expect("event channel closed");
        match ev {
            QrLoginEvent::Error(msg) => {
                assert!(msg.contains("Unsupported proxy scheme"), "unexpected msg: {msg}");
            }
            other => panic!("expected QrLoginEvent::Error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn web_qr_waiting_loops_throttle_fast_error_code_8_responses() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let scan_url = Url::parse(&format!("http://{addr}/waiting-scan")).unwrap();
        let confirm_url = Url::parse(&format!("http://{addr}/waiting-confirm")).unwrap();

        let srv = tokio::spawn(async move {
            for idx in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut sock).await;
                assert_eq!(req.path, "/waiting-scan");
                let body = if idx < 2 {
                    r#"{"error_code":8,"error_message":"waiting"}"#
                } else {
                    r#"{"error_code":0,"data":{"avatar":"av.png","display_name":"Tester"}}"#
                };
                write_http_response(&mut sock, "200 OK", body).await;
            }
            for idx in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let req = read_http_request(&mut sock).await;
                assert_eq!(req.path, "/waiting-confirm");
                let body = if idx < 2 {
                    r#"{"error_code":8,"error_message":"waiting"}"#
                } else {
                    r#"{"error_code":0,"data":{}}"#
                };
                write_http_response(&mut sock, "200 OK", body).await;
            }
        });

        let http = ZaloHttp::new(CookieJar::new(), None, ApiVersionInfo::default()).unwrap();

        let scan_started = tokio::time::Instant::now();
        let scan_data = waiting_scan_loop_with_url(&http, scan_url, "1.0", "qr_code")
            .await
            .unwrap();
        assert!(
            scan_started.elapsed() >= Duration::from_millis(900),
            "expected >=900ms throttle across two fast error_code==8 polls, got {:?}",
            scan_started.elapsed()
        );
        assert_eq!(scan_data.display_name, "Tester");

        let confirm_started = tokio::time::Instant::now();
        waiting_confirm_loop_with_url(&http, confirm_url, "1.0", "qr_code")
            .await
            .unwrap();
        assert!(
            confirm_started.elapsed() >= Duration::from_millis(900),
            "expected >=900ms throttle across two fast error_code==8 polls, got {:?}",
            confirm_started.elapsed()
        );

        let _ = srv.await;
    }
}
