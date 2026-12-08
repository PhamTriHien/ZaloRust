use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use tokio::sync::{mpsc, oneshot};

use crate::auth::{
    self, DesktopLoginOutcome, OtpValidationResult, QrLoginEvent, SavedCredentials, ZaloSession,
};
use crate::cookies::{CookieJar, StoredCookie};
use crate::crypto;
use crate::error::{Result, ZaloError};
use crate::http::ZaloHttp;
use crate::models::{
    KeepAliveResponse, LoginInfo, ServerInfo, SessionKickoutInfo, StatusResponse, UploadDoneData,
    ZpwServiceMap,
};
use crate::ws::{CompletedUploadsMap, UploadCallbacksMap, WsConfig, WsEvent, WsHandle};

const COMPLETED_UPLOAD_TTL: Duration = Duration::from_secs(120);

/// Authenticated Zalo client owning HTTP session state, cookies, service endpoints, and WS helpers.
#[derive(Clone)]
pub struct ZaloClient {
    pub(crate) session: Arc<ZaloSession>,
    pub(crate) http: ZaloHttp,
    pub(crate) upload_callbacks: UploadCallbacksMap,
    pub(crate) completed_uploads: CompletedUploadsMap,
    pub(crate) zcloud_keys: Arc<RwLock<Option<(String, String)>>>,
    pub(crate) zfamily_keys: Arc<RwLock<Option<(String, String)>>>,
}

impl std::fmt::Debug for ZaloClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ZaloClient")
            .field("uid", &self.session.uid)
            .field("api_version", &self.session.api_version)
            .finish()
    }
}

impl ZaloClient {
    /// Restores a [`ZaloClient`] from a completed [`ZaloSession`] (e.g. from QR login).
    pub fn from_session(session: ZaloSession) -> Result<Self> {
        Self::from_session_with_proxy(session, None)
    }

    /// Restores a [`ZaloClient`] from a completed [`ZaloSession`] configured with an optional HTTP/HTTPS/SOCKS proxy URL.
    pub fn from_session_with_proxy(
        session: ZaloSession,
        proxy_url: Option<&str>,
    ) -> Result<Self> {
        let jar = CookieJar::from_cookies(session.cookies.clone());
        let http = ZaloHttp::with_proxy(
            jar,
            Some(session.user_agent.clone()),
            session.api_version,
            proxy_url,
        )?;
        let initial_zcloud = session
            .login_info
            .zcloud_viewer_keys()
            .or_else(|| session.server_info.zcloud_viewer_keys());
        let initial_zfamily = session
            .login_info
            .zfamily_viewer_keys()
            .or_else(|| session.server_info.zfamily_viewer_keys());
        Ok(Self {
            session: Arc::new(session),
            http,
            upload_callbacks: Arc::new(Mutex::new(HashMap::new())),
            completed_uploads: Arc::new(Mutex::new(HashMap::new())),
            zcloud_keys: Arc::new(RwLock::new(initial_zcloud)),
            zfamily_keys: Arc::new(RwLock::new(initial_zfamily)),
        })
    }

    /// Authenticates using persisted cookies, `imei`, `user_agent`, and optional `language`.
    pub async fn login_with_credentials(
        cookies: Vec<StoredCookie>,
        imei: impl Into<String>,
        user_agent: impl Into<String>,
        language: Option<String>,
    ) -> Result<Self> {
        auth::login_with_credentials(cookies, imei, user_agent, language).await
    }

    /// Authenticates using persisted cookies, explicit API version metadata, computer name, and proxy.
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
    ) -> Result<Self> {
        auth::login_with_credentials_full(
            cookies,
            imei,
            user_agent,
            language,
            api_type,
            api_version,
            computer_name,
            proxy_url,
        )
        .await
    }

    /// Runs an interactive QR login session until login succeeds, expires, or is declined.
    pub async fn login_qr<F>(
        user_agent: Option<String>,
        language: Option<String>,
        on_event: F,
    ) -> Result<Self>
    where
        F: FnMut(QrLoginEvent),
    {
        auth::login_qr(user_agent, language, on_event).await
    }

    /// Authenticates an enterprise Zalo account via email and password (`/api/enterprise/loginEmailPassword`).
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
        auth::login_enterprise_email_password(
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

    /// Verifies a phone number before registration or password reset (`/api/register/verifyPhone`).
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
        auth::verify_phone_for_auth(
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

    /// Requests an SMS OTP activation code (`/api/register/getActiveCodeBySms`).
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
        auth::request_sms_otp_code(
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

    /// Validates an SMS OTP activation code (`/api/register/validateActiveCode`).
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
        auth::validate_otp_active_code(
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

    /// Resets an account password and signs in (`/api/login/loginByResetPwd`).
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
        auth::login_by_reset_password(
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

    /// Registers a new account with password and signs in (`/api/register/signUpWithPwd`).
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
        auth::sign_up_with_password(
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

    /// Logged-in user's Zalo ID.
    pub fn uid(&self) -> &str {
        &self.session.uid
    }

    /// Client device IMEI / UUID identifier.
    pub fn imei(&self) -> &str {
        &self.session.imei
    }

    /// Base64 session AES secret key (`zpw_enk`).
    pub fn secret_key(&self) -> &str {
        &self.session.secret_key
    }

    /// Active language code (e.g. `"vi"`).
    pub fn language(&self) -> &str {
        &self.session.language
    }

    /// Immutable reference to the underlying [`ZaloSession`].
    pub fn session(&self) -> &ZaloSession {
        &self.session
    }

    /// Underlying HTTP client wrapper with live [`CookieJar`].
    pub fn http(&self) -> &ZaloHttp {
        &self.http
    }

    /// Returns the configured proxy URL, if any.
    pub fn proxy_url(&self) -> Option<&str> {
        self.http.proxy_url()
    }

    /// Service endpoint map (`zpw_service_map_v3`).
    pub fn service_map(&self) -> &ZpwServiceMap {
        &self.session.login_info.zpw_service_map_v3
    }

    /// Full [`LoginInfo`] obtained during handshake.
    pub fn login_info(&self) -> &LoginInfo {
        &self.session.login_info
    }

    /// Full [`ServerInfo`] obtained during handshake.
    pub fn server_info(&self) -> &ServerInfo {
        &self.session.server_info
    }

    pub(crate) fn cached_zcloud_keys(&self) -> Option<(String, String)> {
        self.zcloud_keys
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn store_zcloud_keys(&self, viewer_key: String, enk: String) {
        let mut guard = self.zcloud_keys.write().unwrap_or_else(|e| e.into_inner());
        *guard = Some((viewer_key, enk));
    }

    pub(crate) fn cached_zfamily_keys(&self) -> Option<(String, String)> {
        self.zfamily_keys
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn store_zfamily_keys(&self, viewer_key: String, enk: String) {
        let mut guard = self.zfamily_keys.write().unwrap_or_else(|e| e.into_inner());
        *guard = Some((viewer_key, enk));
    }

    /// Exports current credentials and up-to-date cookies for persistence.
    pub fn export_credentials(&self) -> SavedCredentials {
        SavedCredentials {
            uid: self.session.uid.clone(),
            imei: self.session.imei.clone(),
            cookies: self.http.cookies().export_cookies(),
            user_agent: self.session.user_agent.clone(),
            language: self.session.language.clone(),
            api_type: self.session.api_version.api_type,
            api_version: self.session.api_version.api_version,
            computer_name: self.session.computer_name.clone(),
        }
    }

    /// Opens the real-time WebSocket listener using `login_info.zpw_ws` and `server_info` retry rules.
    pub fn connect_ws(
        &self,
        self_listen: bool,
        retry_on_close: bool,
    ) -> Result<(WsHandle, mpsc::UnboundedReceiver<WsEvent>)> {
        let cfg = WsConfig {
            uid: self.session.uid.clone(),
            urls: self.session.login_info.zpw_ws.clone(),
            socket_settings: self.session.server_info.settings.features.socket.clone(),
            self_listen,
            retry_on_close,
        };
        WsHandle::connect_with_completed(
            self.http.clone(),
            cfg,
            Arc::clone(&self.upload_callbacks),
            Arc::clone(&self.completed_uploads),
        )
    }

    /// Sends `/keepalive` on the `chat` service endpoint.
    pub async fn keep_alive(&self) -> Result<KeepAliveResponse> {
        let chat_base = ZpwServiceMap::pick(&self.service_map().chat, "chat")?;
        auth::keep_alive_request(&self.http, chat_base, self.imei(), self.secret_key()).await
    }

    /// Logs out on `id.zalo.me` and clears stored session cookies and active upload waiters.
    pub async fn logout(&self) -> Result<()> {
        {
            let mut callbacks = self
                .upload_callbacks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            callbacks.clear();
            let mut completed = self
                .completed_uploads
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            completed.clear();
        }
        if self.session.api_version.api_type == crate::version::DESKTOP_WIN_API_TYPE {
            let comp_name = if self.session.computer_name.trim().is_empty() {
                crate::version::desktop_computer_name()
            } else {
                self.session.computer_name.clone()
            };
            auth::logout_desktop_request(
                &self.http,
                self.secret_key(),
                self.imei(),
                &comp_name,
                self.language(),
            )
            .await
        } else {
            auth::logout_request(&self.http).await
        }
    }

    pub(crate) fn register_upload_waiter(
        &self,
        file_id: String,
    ) -> oneshot::Receiver<UploadDoneData> {
        let (tx, rx) = oneshot::channel();
        let mut callbacks = self
            .upload_callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut completed = self
            .completed_uploads
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        completed.retain(|_, (ts, _)| now.saturating_duration_since(*ts) <= COMPLETED_UPLOAD_TTL);
        if let Some((_, done)) = completed.remove(&file_id) {
            let _ = tx.send(done);
        } else {
            callbacks.insert(file_id, tx);
        }
        rx
    }

    pub(crate) fn remove_upload_waiter(&self, file_id: &str) {
        self.upload_callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(file_id);
        self.completed_uploads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(file_id);
    }

    /// Resolves a pending upload waiter or caches an early completion notification
    /// (e.g., from HTTP long-poll fallback control events).
    pub fn complete_upload(&self, done: UploadDoneData) {
        let pending_sender = {
            let mut callbacks = self
                .upload_callbacks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let sender = callbacks.remove(&done.file_id);
            if sender.is_none() && !done.file_id.is_empty() {
                let mut completed = self
                    .completed_uploads
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let now = Instant::now();
                completed
                    .retain(|_, (ts, _)| now.saturating_duration_since(*ts) <= COMPLETED_UPLOAD_TTL);
                completed.insert(done.file_id.clone(), (now, done.clone()));
            }
            sender
        };
        if let Some(sender) = pending_sender {
            let _ = sender.send(done);
        }
    }

    pub(crate) async fn get_plain_value(&self, base_url: &str) -> Result<serde_json::Value> {
        let url = self.http.make_url(base_url, &[], true)?;
        let resp = self.http.get(url, None).await?;
        self.http
            .resolve_zalo_value(resp, Some(self.secret_key()))
            .await
    }

    pub(crate) async fn get_encrypted_value(
        &self,
        base_url: &str,
        params: &serde_json::Value,
        extra_query: &[(&str, &str)],
    ) -> Result<serde_json::Value> {
        let encrypted = crypto::encode_aes(self.secret_key(), &params.to_string())?;
        let mut query = Vec::with_capacity(1 + extra_query.len());
        query.push(("params", encrypted.as_str()));
        query.extend_from_slice(extra_query);
        let url = self.http.make_url(base_url, &query, true)?;
        let resp = self.http.get(url, None).await?;
        self.http
            .resolve_zalo_value(resp, Some(self.secret_key()))
            .await
    }

    pub(crate) async fn get_encrypted_json<T: DeserializeOwned>(
        &self,
        base_url: &str,
        params: &serde_json::Value,
        extra_query: &[(&str, &str)],
    ) -> Result<T> {
        let value = self
            .get_encrypted_value(base_url, params, extra_query)
            .await?;
        Ok(serde_json::from_value(value)?)
    }

    pub(crate) async fn post_encrypted_value(
        &self,
        base_url: &str,
        params: &serde_json::Value,
        extra_query: &[(&str, &str)],
    ) -> Result<serde_json::Value> {
        let encrypted = crypto::encode_aes(self.secret_key(), &params.to_string())?;
        let url = self.http.make_url(base_url, extra_query, true)?;
        let resp = self
            .http
            .post_form(url, &[("params", encrypted.as_str())], None)
            .await?;
        self.http
            .resolve_zalo_value(resp, Some(self.secret_key()))
            .await
    }

    pub(crate) async fn post_encrypted_value_with_failover(
        &self,
        hosts: &[String],
        fallback_domain: &str,
        path: &str,
        params: &serde_json::Value,
        extra_query: &[(&str, &str)],
    ) -> Result<serde_json::Value> {
        let encrypted = crypto::encode_aes(self.secret_key(), &params.to_string())?;
        let suffix = if path.starts_with('/') {
            path.to_string()
        } else {
            format!("/{path}")
        };

        let mut candidate_hosts: Vec<&str> = hosts
            .iter()
            .map(String::as_str)
            .filter(|h| !h.trim().is_empty())
            .collect();
        if candidate_hosts.is_empty()
            && let Some(serde_json::Value::Array(arr)) =
                self.service_map().extra.get(fallback_domain)
        {
            candidate_hosts.extend(
                arr.iter()
                    .filter_map(|v| v.as_str())
                    .filter(|h| !h.trim().is_empty()),
            );
        }
        if candidate_hosts.is_empty() {
            return Err(ZaloError::api(
                None,
                format!("Missing {fallback_domain} endpoint in zpw_service_map_v3"),
            ));
        }

        let mut last_err: Option<ZaloError> = None;
        for host in candidate_hosts {
            let base_url = format!("{}{suffix}", host.trim_end_matches('/'));
            let url = self.http.make_url(&base_url, extra_query, true)?;
            match self
                .http
                .post_form(url, &[("params", encrypted.as_str())], None)
                .await
            {
                Ok(resp) => {
                    let status = resp.status();
                    if status.is_server_error() {
                        let text = resp.text().await.unwrap_or_default();
                        last_err = Some(ZaloError::api(
                            Some(i64::from(status.as_u16())),
                            format!("HTTP request failed with status {status}: {text}"),
                        ));
                        continue;
                    }
                    return self
                        .http
                        .resolve_zalo_value(resp, Some(self.secret_key()))
                        .await;
                }
                Err(err @ ZaloError::Http(_)) => {
                    last_err = Some(err);
                    continue;
                }
                Err(err) => return Err(err),
            }
        }

        Err(last_err.unwrap_or_else(|| {
            ZaloError::api(
                None,
                format!("Missing {fallback_domain} endpoint in zpw_service_map_v3"),
            )
        }))
    }

    pub(crate) async fn post_encrypted_json<T: DeserializeOwned>(
        &self,
        base_url: &str,
        params: &serde_json::Value,
        extra_query: &[(&str, &str)],
    ) -> Result<T> {
        let value = self
            .post_encrypted_value(base_url, params, extra_query)
            .await?;
        Ok(serde_json::from_value(value)?)
    }

    pub(crate) async fn post_encrypted_query_value(
        &self,
        base_url: &str,
        params: &serde_json::Value,
        extra_query: &[(&str, &str)],
    ) -> Result<serde_json::Value> {
        let encrypted = crypto::encode_aes(self.secret_key(), &params.to_string())?;
        let mut query = Vec::with_capacity(1 + extra_query.len());
        query.push(("params", encrypted.as_str()));
        query.extend_from_slice(extra_query);
        let url = self.http.make_url(base_url, &query, true)?;
        let resp = self.http.post_empty(url, None).await?;
        self.http
            .resolve_zalo_value(resp, Some(self.secret_key()))
            .await
    }

    /// Queries details about why another session kicked out this client (`POST /api/session/kickout-info`).
    pub async fn get_session_kickout_info(
        &self,
        viewer_key: &str,
        enk: &str,
    ) -> Result<SessionKickoutInfo> {
        auth::get_session_kickout_info_with_http(
            &self.http,
            self.service_map().aext.first().map(String::as_str),
            viewer_key,
            enk,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::ZaloSession;
    use crate::models::{LoginInfo, ServerInfo};
    use crate::version::ApiVersionInfo;

    #[test]
    fn register_upload_waiter_consumes_early_completed_upload() {
        let session = ZaloSession {
            uid: "10001".into(),
            imei: "imei".into(),
            secret_key: "key".into(),
            language: "vi".into(),
            user_agent: "ua".into(),
            api_version: ApiVersionInfo::default(),
            computer_name: String::new(),
            cookies: Vec::new(),
            login_info: LoginInfo::default(),
            server_info: ServerInfo::default(),
            zpw_chts_new: Vec::new(),
            zpw_ctrs_new: Vec::new(),
        };
        let client = ZaloClient::from_session(session).unwrap();
        let done = UploadDoneData {
            file_id: "fid_early".into(),
            file_url: "https://cdn.zalo.me/fid_early.mp4".into(),
        };
        client
            .completed_uploads
            .lock()
            .unwrap()
            .insert("fid_early".into(), (Instant::now(), done.clone()));

        let mut rx = client.register_upload_waiter("fid_early".into());
        assert_eq!(rx.try_recv().unwrap(), done);
        assert!(client.upload_callbacks.lock().unwrap().is_empty());
        assert!(client.completed_uploads.lock().unwrap().is_empty());
    }

    #[test]
    fn complete_upload_resolves_waiter_and_caches_early_completion() {
        let session = ZaloSession {
            uid: "10001".into(),
            imei: "imei".into(),
            secret_key: "key".into(),
            language: "vi".into(),
            user_agent: "ua".into(),
            api_version: ApiVersionInfo::default(),
            computer_name: String::new(),
            cookies: Vec::new(),
            login_info: LoginInfo::default(),
            server_info: ServerInfo::default(),
            zpw_chts_new: Vec::new(),
            zpw_ctrs_new: Vec::new(),
        };
        let client = ZaloClient::from_session(session).unwrap();

        let mut pending_rx = client.register_upload_waiter("fid_pending".into());
        let done_pending = UploadDoneData {
            file_id: "fid_pending".into(),
            file_url: "https://cdn.zalo.me/fid_pending.webp".into(),
        };
        client.complete_upload(done_pending.clone());
        assert_eq!(pending_rx.try_recv().unwrap(), done_pending);
        assert!(client.upload_callbacks.lock().unwrap().is_empty());
        assert!(client.completed_uploads.lock().unwrap().is_empty());

        let done_early = UploadDoneData {
            file_id: "fid_lp_early".into(),
            file_url: "https://cdn.zalo.me/fid_lp_early.webp".into(),
        };
        client.complete_upload(done_early.clone());
        let mut late_rx = client.register_upload_waiter("fid_lp_early".into());
        assert_eq!(late_rx.try_recv().unwrap(), done_early);
        assert!(client.completed_uploads.lock().unwrap().is_empty());
    }

    #[test]
    fn from_session_with_proxy_builds_http_socks_and_rejects_invalid() {
        let make_session = || ZaloSession {
            uid: "10001".into(),
            imei: "imei".into(),
            secret_key: "key".into(),
            language: "vi".into(),
            user_agent: "ua".into(),
            api_version: ApiVersionInfo::default(),
            computer_name: String::new(),
            cookies: Vec::new(),
            login_info: LoginInfo::default(),
            server_info: ServerInfo::default(),
            zpw_chts_new: Vec::new(),
            zpw_ctrs_new: Vec::new(),
        };

        let http_client =
            ZaloClient::from_session_with_proxy(make_session(), Some("http://127.0.0.1:8080"))
                .unwrap();
        assert_eq!(http_client.proxy_url(), Some("http://127.0.0.1:8080"));

        let socks_client =
            ZaloClient::from_session_with_proxy(make_session(), Some("socks5h://127.0.0.1:1080"))
                .unwrap();
        assert_eq!(socks_client.proxy_url(), Some("socks5h://127.0.0.1:1080"));

        let direct_client = ZaloClient::from_session(make_session()).unwrap();
        assert_eq!(direct_client.proxy_url(), None);

        assert!(ZaloClient::from_session_with_proxy(make_session(), Some("://invalid")).is_err());
    }

    #[tokio::test]
    async fn post_encrypted_value_with_failover_rotates_on_5xx_and_transport_error() {
        use base64::Engine as _;
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        use tokio::net::TcpListener;

        let secret_key = base64::engine::general_purpose::STANDARD.encode([7u8; 16]);
        let dead_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dead_addr = dead_listener.local_addr().unwrap();
        drop(dead_listener);

        let err_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let err_addr = err_listener.local_addr().unwrap();
        let srv_502 = tokio::spawn(async move {
            let (mut sock, _) = err_listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await;
            let body = "bad gateway";
            let resp = format!(
                "HTTP/1.1 502 Bad Gateway\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        });

        let ok_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ok_addr = ok_listener.local_addr().unwrap();
        let sk_srv = secret_key.clone();
        let srv_200 = tokio::spawn(async move {
            let (mut sock, _) = ok_listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await;
            let inner = serde_json::json!({
                "error_code": 0,
                "error_message": "Successful",
                "data": { "ok": true }
            });
            let enc = crypto::encode_aes(&sk_srv, &inner.to_string()).unwrap();
            let outer = serde_json::json!({
                "error_code": 0,
                "error_message": "Successful",
                "data": enc
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                outer.len(),
                outer
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        });

        let session = ZaloSession {
            uid: "10001".into(),
            imei: "imei".into(),
            secret_key,
            language: "vi".into(),
            user_agent: "ua".into(),
            api_version: ApiVersionInfo::default(),
            computer_name: String::new(),
            cookies: Vec::new(),
            login_info: LoginInfo::default(),
            server_info: ServerInfo::default(),
            zpw_chts_new: Vec::new(),
            zpw_ctrs_new: Vec::new(),
        };
        let client = ZaloClient::from_session(session).unwrap();
        let hosts = vec![
            format!("http://{dead_addr}"),
            format!("http://{err_addr}"),
            format!("http://{ok_addr}"),
        ];
        let val = client
            .post_encrypted_value_with_failover(
                &hosts,
                "chat",
                "/api/message/seenv2",
                &serde_json::json!({"test": 1}),
                &[],
            )
            .await
            .unwrap();
        assert_eq!(val["ok"], true);
        let _ = srv_502.await;
        let _ = srv_200.await;
    }
}
