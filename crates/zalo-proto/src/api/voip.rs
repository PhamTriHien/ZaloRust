use std::io::Write;
use std::time::Duration;

use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use flate2::{Compression, write::GzEncoder};
use reqwest::multipart::{Form, Part};

use crate::client::ZaloClient;
use crate::error::{Result, ZaloError};
use crate::models::ZpwServiceMap;

/// Base64-encoded AES-128-CBC transport key shared between `main.js` and `ZaloCall.exe` over the named pipe.
pub const CALL_V2_TRANSPORT_KEY_B64: &str = "yjAF9oqMWl6XfXYJn9mA7w==";

const ZERO_IV: [u8; 16] = [0u8; 16];
const DEFAULT_VOICECALL_BASE: &str = "https://voicecall-wpa.zaloapp.com";
const QOS_UPLOAD_CALL_LOG_URL: &str = "https://qos.talk.zing.vn/api/qos/uploadcalllog";
const LOGENDCALL_RETRY_DELAYS_SECS: [u64; 5] = [1, 1, 2, 3, 5];

/// Specification for a `ZaloCall.exe` `sendSignal` command mapped to a `/api/voicecall/*` endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoipEndpointSpec {
    /// Numeric IPC command ID sent by `ZaloCall.exe`.
    pub cmd: i32,
    /// Endpoint path appended to the `voice_call` service origin.
    pub path: &'static str,
    /// Whether this command targets a group call endpoint (`/api/voicecall/group/*`).
    pub is_group: bool,
    /// Whether the session `imei` must be injected into the encrypted `params` payload.
    pub inject_imei: bool,
    /// Whether `"codec": "[]"` should be defaulted when absent (`requestcall`).
    pub default_codec_empty_array: bool,
    /// Whether transient HTTP / Zalo `error_code == 112` failures should be retried (`logendcall`).
    pub retryable: bool,
}

const fn voip_spec(
    cmd: i32,
    path: &'static str,
    is_group: bool,
    inject_imei: bool,
    default_codec_empty_array: bool,
    retryable: bool,
) -> VoipEndpointSpec {
    VoipEndpointSpec {
        cmd,
        path,
        is_group,
        inject_imei,
        default_codec_empty_array,
        retryable,
    }
}

/// All 28 active `/api/voicecall/*` signaling endpoints indexed by `ZaloCall.exe` command ID.
pub const VOIP_ENDPOINT_SPECS: [VoipEndpointSpec; 28] = [
    voip_spec(401, "/api/voicecall/requestcall", false, true, true, false),
    voip_spec(416, "/api/voicecall/request", false, true, false, false),
    voip_spec(407, "/api/voicecall/ringring", false, true, false, false),
    voip_spec(402, "/api/voicecall/answer", false, false, false, false),
    voip_spec(408, "/api/voicecall/answerack", false, true, false, false),
    voip_spec(405, "/api/voicecall/cancel", false, true, false, false),
    voip_spec(409, "/api/voicecall/endcall", false, true, false, false),
    voip_spec(411, "/api/voicecall/holdreq", false, false, false, false),
    voip_spec(412, "/api/voicecall/holdresp", false, false, false, false),
    voip_spec(413, "/api/voicecall/unholdreq", false, false, false, false),
    voip_spec(414, "/api/voicecall/unholdresp", false, false, false, false),
    voip_spec(406, "/api/voicecall/logendcall", false, true, false, true),
    voip_spec(12006, "/api/voicecall/conf", false, false, false, false),
    voip_spec(12064, "/api/voicecall/requestsharescreen", false, false, false, false),
    voip_spec(12433, "/api/voicecall/group/requestcall", true, false, false, false),
    voip_spec(12434, "/api/voicecall/group/request", true, false, false, false),
    voip_spec(12435, "/api/voicecall/group/adduser", true, false, false, false),
    voip_spec(12436, "/api/voicecall/group/answer", true, false, false, false),
    voip_spec(12437, "/api/voicecall/group/cancel", true, false, false, false),
    voip_spec(12438, "/api/voicecall/group/endcall", true, false, false, false),
    voip_spec(12439, "/api/voicecall/group/ringring", true, false, false, false),
    voip_spec(12445, "/api/voicecall/group/state", true, false, false, false),
    voip_spec(12446, "/api/voicecall/group/finish", true, false, false, false),
    voip_spec(12447, "/api/voicecall/group/notify", true, false, false, false),
    voip_spec(12097, "/api/voicecall/group/ping", true, false, false, false),
    voip_spec(12098, "/api/voicecall/group/broadcast", true, false, false, false),
    voip_spec(12043, "/api/voicecall/group/join", true, false, false, false),
    voip_spec(12044, "/api/voicecall/group/sharescreen", true, false, false, false),
];

/// Resolves the [`VoipEndpointSpec`] for a `ZaloCall.exe` `sendSignal` command ID.
pub fn voip_endpoint_for_ipc_cmd(cmd: i32) -> Option<VoipEndpointSpec> {
    VOIP_ENDPOINT_SPECS.iter().copied().find(|s| s.cmd == cmd)
}

/// Serializes `value` as compact JSON, encrypts with AES-128-CBC PKCS7 (zero IV),
/// encodes as lowercase hex, and appends the `$` frame delimiter.
pub fn encode_zcall_ipc_frame(value: &serde_json::Value) -> Result<Vec<u8>> {
    let key = decode_transport_key()?;
    let json_bytes = serde_json::to_vec(value)?;
    let ciphertext = cbc::Encryptor::<aes::Aes128>::new_from_slices(&key, &ZERO_IV)
        .map_err(|e| ZaloError::Crypto(format!("AES-128-CBC init error: {e}")))?
        .encrypt_padded_vec_mut::<Pkcs7>(&json_bytes);
    let hex_str = hex::encode(ciphertext);
    let mut framed = Vec::with_capacity(hex_str.len() + 1);
    framed.extend_from_slice(hex_str.as_bytes());
    framed.push(b'$');
    Ok(framed)
}

/// Decodes a hex-encoded AES-128-CBC PKCS7 (zero IV) `ZaloCall.exe` IPC frame into JSON.
pub fn decode_zcall_ipc_frame(hex_payload: &[u8]) -> Result<serde_json::Value> {
    let trimmed = hex_payload.trim_ascii();
    let without_delim = trimmed.strip_suffix(b"$").unwrap_or(trimmed).trim_ascii();
    if without_delim.is_empty() {
        return Err(ZaloError::Crypto("Empty ZaloCall IPC frame".into()));
    }
    let ciphertext = hex::decode(without_delim)
        .map_err(|e| ZaloError::Crypto(format!("Invalid ZaloCall IPC hex payload: {e}")))?;
    let key = decode_transport_key()?;
    let mut plaintext = cbc::Decryptor::<aes::Aes128>::new_from_slices(&key, &ZERO_IV)
        .map_err(|e| ZaloError::Crypto(format!("AES-128-CBC init error: {e}")))?
        .decrypt_padded_vec_mut::<Pkcs7>(&ciphertext)
        .map_err(|e| ZaloError::Crypto(format!("ZaloCall IPC AES-128-CBC decrypt error: {e}")))?;
    while plaintext.last() == Some(&0) {
        plaintext.pop();
    }
    let json_text = std::str::from_utf8(&plaintext)
        .map_err(|e| ZaloError::Crypto(format!("Invalid UTF-8 in ZaloCall IPC payload: {e}")))?;
    Ok(serde_json::from_str(json_text)?)
}

/// Extracts complete `$`-delimited frames from a streaming byte buffer,
/// leaving any incomplete trailing frame bytes in `buffer`.
pub fn split_zcall_ipc_stream(buffer: &mut Vec<u8>) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    let mut start = 0usize;
    for (idx, &byte) in buffer.iter().enumerate() {
        if byte == b'$' {
            if idx > start {
                frames.push(buffer[start..idx].to_vec());
            }
            start = idx + 1;
        }
    }
    if start > 0 {
        buffer.drain(..start);
    }
    frames
}

fn decode_transport_key() -> Result<[u8; 16]> {
    let raw = STANDARD
        .decode(CALL_V2_TRANSPORT_KEY_B64.trim())
        .map_err(|e| ZaloError::Crypto(format!("Invalid ZaloCall transport key base64: {e}")))?;
    raw.try_into().map_err(|v: Vec<u8>| {
        ZaloError::Crypto(format!(
            "Invalid ZaloCall transport key length: expected 16 bytes, got {}",
            v.len()
        ))
    })
}

fn is_missing_or_empty_str(val: Option<&serde_json::Value>) -> bool {
    match val {
        None | Some(serde_json::Value::Null) => true,
        Some(serde_json::Value::String(s)) => s.trim().is_empty(),
        _ => false,
    }
}

fn rename_json_field(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    from: &str,
    to: &str,
) {
    if let Some(val) = obj.remove(from)
        && (!obj.contains_key(to) || is_missing_or_empty_str(obj.get(to)))
    {
        obj.insert(to.to_string(), val);
    }
}

fn default_if_missing_or_null(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    key: &str,
    default: serde_json::Value,
) {
    if !obj.contains_key(key) || obj.get(key).is_some_and(serde_json::Value::is_null) {
        obj.insert(key.to_string(), default);
    }
}

fn has_truthy_extend_data(val: Option<&serde_json::Value>) -> bool {
    match val {
        None | Some(serde_json::Value::Null) => false,
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::Number(n)) => {
            if let Some(i) = n.as_i64() {
                i != 0
            } else if let Some(u) = n.as_u64() {
                u != 0
            } else {
                n.as_f64().is_some_and(|f| f != 0.0)
            }
        }
        Some(serde_json::Value::String(s)) => !s.trim().is_empty(),
        Some(serde_json::Value::Array(arr)) => !arr.is_empty(),
        Some(serde_json::Value::Object(map)) => !map.is_empty(),
    }
}

fn build_voip_ipc_payload(
    spec: VoipEndpointSpec,
    data: &serde_json::Value,
    imei: &str,
) -> Result<serde_json::Value> {
    let mut payload = match data {
        serde_json::Value::Null => serde_json::Value::Object(serde_json::Map::new()),
        serde_json::Value::Object(_) => data.clone(),
        _ => {
            return Err(ZaloError::InvalidArgument(
                "VoIP IPC signal payload must be a JSON object".into(),
            ));
        }
    };

    if let Some(obj) = payload.as_object_mut() {
        match spec.cmd {
            401 => {
                rename_json_field(obj, "type", "typeRequest");
            }
            402 => {
                rename_json_field(obj, "session", "session_id");
                if is_missing_or_empty_str(obj.get("codec")) {
                    obj.insert("codec".to_string(), serde_json::json!(""));
                }
                if has_truthy_extend_data(obj.get("extendData")) {
                    default_if_missing_or_null(obj, "subCommand", serde_json::json!(3));
                }
            }
            405 => {
                rename_json_field(obj, "toId", "callerId");
                default_if_missing_or_null(obj, "status", serde_json::json!(0));
            }
            406 => {
                rename_json_field(obj, "callId", "call_id");
                rename_json_field(obj, "partnerId", "partner_id");
                rename_json_field(obj, "data", "logdata");
            }
            407 | 408 => {
                default_if_missing_or_null(obj, "status", serde_json::json!(0));
            }
            409 => {
                rename_json_field(obj, "toId", "uidTo");
                default_if_missing_or_null(obj, "status", serde_json::json!(3));
            }
            416 => {
                if has_truthy_extend_data(obj.get("extendData")) {
                    default_if_missing_or_null(obj, "subCommand", serde_json::json!(3));
                }
            }
            12043 | 12044 => {
                rename_json_field(obj, "audioState", "audiostate");
                rename_json_field(obj, "videoState", "videostate");
            }
            12097 | 12098 => {
                rename_json_field(obj, "callState", "callstate");
                rename_json_field(obj, "audioState", "audiostate");
                rename_json_field(obj, "videoState", "videostate");
            }
            _ => {}
        }

        if spec.inject_imei && is_missing_or_empty_str(obj.get("imei")) {
            obj.insert(
                "imei".to_string(),
                serde_json::Value::String(imei.to_string()),
            );
        }
        if spec.default_codec_empty_array && is_missing_or_empty_str(obj.get("codec")) {
            obj.insert(
                "codec".to_string(),
                serde_json::Value::String("[]".to_string()),
            );
        }
    }

    Ok(payload)
}

fn is_retryable_logendcall_error(err: &ZaloError) -> bool {
    matches!(
        err,
        ZaloError::Http(_) | ZaloError::Timeout(_) | ZaloError::Api { code: Some(112), .. }
    )
}

impl ZaloClient {
    fn voice_call_base(&self) -> &str {
        match ZpwServiceMap::pick(&self.service_map().voice_call, "voice_call") {
            Ok(url) if !url.trim().is_empty() => url.trim().trim_end_matches('/'),
            _ => DEFAULT_VOICECALL_BASE,
        }
    }

    /// Dispatches a `ZaloCall.exe` `sendSignal` IPC command to its `/api/voicecall/*` endpoint.
    pub async fn send_voip_ipc_signal(
        &self,
        ipc_cmd: i32,
        data: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        let spec = voip_endpoint_for_ipc_cmd(ipc_cmd).ok_or_else(|| {
            ZaloError::InvalidArgument(format!("Unsupported ZaloCall IPC command ID: {ipc_cmd}"))
        })?;
        let payload = build_voip_ipc_payload(spec, data, self.imei())?;
        let url_str = format!("{}{}", self.voice_call_base(), spec.path);

        if !spec.retryable {
            return self.get_encrypted_value(&url_str, &payload, &[]).await;
        }

        let mut attempt = 0usize;
        loop {
            match self.get_encrypted_value(&url_str, &payload, &[]).await {
                Ok(val) => return Ok(val),
                Err(err)
                    if attempt < LOGENDCALL_RETRY_DELAYS_SECS.len()
                        && is_retryable_logendcall_error(&err) =>
                {
                    let delay = Duration::from_secs(LOGENDCALL_RETRY_DELAYS_SECS[attempt]);
                    attempt += 1;
                    tokio::time::sleep(delay).await;
                }
                Err(err) => return Err(err),
            }
        }
    }

    /// Resolves friend/group znoise payloads via `GET {profile}/api/znoise`.
    pub async fn resolve_znoise(
        &self,
        fids: &[String],
        gids: &[String],
    ) -> Result<serde_json::Value> {
        let base = self
            .service_map()
            .pick_with_extra(&self.service_map().profile, "profile")?;
        let url_str = format!("{}/api/znoise", base.trim_end_matches('/'));
        let params = serde_json::json!({
            "fids": fids,
            "gids": gids,
        });
        self.get_encrypted_value(&url_str, &params, &[]).await
    }

    /// Gzips and uploads a call QoS log to `https://qos.talk.zing.vn/api/qos/uploadcalllog`.
    #[allow(clippy::too_many_arguments)]
    pub async fn upload_call_qos_log(
        &self,
        is_group: bool,
        call_id: &str,
        owner_id: &str,
        partner_id: &str,
        timestamp_ms: i64,
        duration_secs: i64,
        host_call: Option<&str>,
        join_time: Option<i64>,
        log_type: Option<&str>,
        raw_log_bytes: &[u8],
    ) -> Result<()> {
        self.upload_call_qos_log_to_url(
            QOS_UPLOAD_CALL_LOG_URL,
            is_group,
            call_id,
            owner_id,
            partner_id,
            timestamp_ms,
            duration_secs,
            host_call,
            join_time,
            log_type,
            raw_log_bytes,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn upload_call_qos_log_to_url(
        &self,
        endpoint_url: &str,
        _is_group: bool,
        call_id: &str,
        owner_id: &str,
        partner_id: &str,
        timestamp_ms: i64,
        duration_secs: i64,
        host_call: Option<&str>,
        join_time: Option<i64>,
        log_type: Option<&str>,
        raw_log_bytes: &[u8],
    ) -> Result<()> {
        let clean_call_id = call_id.trim();
        if clean_call_id.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing call_id for upload_call_qos_log".into(),
            ));
        }

        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(raw_log_bytes)?;
        let gz_bytes = encoder.finish()?;

        let mut form = Form::new()
            .text("call_id", clean_call_id.to_string())
            .text("owner_id", owner_id.trim().to_string())
            .text("partner_id", partner_id.trim().to_string())
            .text("time_stamp", timestamp_ms.to_string())
            .text("duration", duration_secs.to_string());

        if let Some(host) = host_call.map(str::trim).filter(|s| !s.is_empty()) {
            form = form.text("host_call", host.to_string());
        }
        if let Some(jt) = join_time {
            form = form.text("join_time", jt.to_string());
        }
        if let Some(lt) = log_type.map(str::trim).filter(|s| !s.is_empty()) {
            form = form.text("log_type", lt.to_string());
        }

        let file_part = Part::bytes(gz_bytes)
            .file_name(format!("{clean_call_id}.gz"))
            .mime_str("application/gzip")
            .map_err(|e| ZaloError::InvalidArgument(e.to_string()))?;
        form = form.part("file", file_part);

        let url = self.http.make_url(endpoint_url, &[], false)?;
        let resp = self.http.post_multipart(url, form, None).await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(ZaloError::api(
                Some(i64::from(status.as_u16())),
                format!("QoS log upload failed with status {status}: {text}"),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use flate2::read::GzDecoder;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::auth::ZaloSession;
    use crate::crypto;
    use crate::models::{LoginInfo, ServerInfo, ZpwServiceMap};
    use crate::version::ApiVersionInfo;

    fn test_client(
        secret_key: String,
        voice_call: Vec<String>,
        profile: Vec<String>,
    ) -> ZaloClient {
        let service_map = ZpwServiceMap {
            voice_call,
            profile,
            ..ZpwServiceMap::default()
        };
        let session = ZaloSession {
            uid: "10001".into(),
            imei: "test-imei-001".into(),
            secret_key,
            language: "vi".into(),
            user_agent: "ZaloTest/1.0".into(),
            api_version: ApiVersionInfo::default(),
            computer_name: String::new(),
            cookies: Vec::new(),
            login_info: LoginInfo {
                zpw_service_map_v3: service_map,
                ..LoginInfo::default()
            },
            server_info: ServerInfo::default(),
            zpw_chts_new: Vec::new(),
            zpw_ctrs_new: Vec::new(),
        };
        ZaloClient::from_session(session).unwrap()
    }

    #[test]
    fn zcall_ipc_frame_roundtrip_hex_and_zero_padding() {
        let key = decode_transport_key().unwrap();
        assert_eq!(key.len(), 16);

        let value = serde_json::json!({
            "cmd": 401,
            "data": {
                "callerId": "10001",
                "toId": "20002",
                "msg": "Xin chào"
            }
        });
        let encoded = encode_zcall_ipc_frame(&value).unwrap();
        assert_eq!(encoded.last(), Some(&b'$'));
        let hex_only = &encoded[..encoded.len() - 1];
        assert!(hex_only
            .iter()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));

        // Decode with trailing '$' and without '$' plus whitespace.
        assert_eq!(decode_zcall_ipc_frame(&encoded).unwrap(), value);
        let mut with_ws = b"  ".to_vec();
        with_ws.extend_from_slice(hex_only);
        with_ws.extend_from_slice(b"$ \r\n");
        assert_eq!(decode_zcall_ipc_frame(&with_ws).unwrap(), value);
        assert_eq!(decode_zcall_ipc_frame(hex_only).unwrap(), value);

        // Verify trailing '\0' padding inside decrypted plaintext is stripped.
        let mut padded_pt = serde_json::to_vec(&value).unwrap();
        padded_pt.extend_from_slice(&[0u8; 5]);
        let ct = cbc::Encryptor::<aes::Aes128>::new_from_slices(&key, &ZERO_IV)
            .unwrap()
            .encrypt_padded_vec_mut::<Pkcs7>(&padded_pt);
        let mut nul_framed = hex::encode(ct).into_bytes();
        nul_framed.push(b'$');
        assert_eq!(decode_zcall_ipc_frame(&nul_framed).unwrap(), value);

        // Reject empty and malformed payloads.
        assert!(decode_zcall_ipc_frame(b"").is_err());
        assert!(decode_zcall_ipc_frame(b"   $").is_err());
        assert!(decode_zcall_ipc_frame(b"zzzz$").is_err());
    }

    #[test]
    fn split_zcall_ipc_stream_handles_chunked_and_partial_frames() {
        let f1 = encode_zcall_ipc_frame(&serde_json::json!({"cmd": 401})).unwrap();
        let f2 = encode_zcall_ipc_frame(&serde_json::json!({"cmd": 409})).unwrap();

        let mut stream = Vec::new();
        stream.extend_from_slice(&f1);
        stream.extend_from_slice(&f2);

        let mut rx_buf = Vec::new();
        let mut decoded = Vec::new();
        for chunk in stream.chunks(7) {
            rx_buf.extend_from_slice(chunk);
            for frame in split_zcall_ipc_stream(&mut rx_buf) {
                decoded.push(decode_zcall_ipc_frame(&frame).unwrap());
            }
        }

        assert!(rx_buf.is_empty());
        assert_eq!(
            decoded,
            vec![
                serde_json::json!({"cmd": 401}),
                serde_json::json!({"cmd": 409}),
            ]
        );

        let mut partial_buf = b"$$deadbeef$cafe".to_vec();
        let extracted = split_zcall_ipc_stream(&mut partial_buf);
        assert_eq!(extracted, vec![b"deadbeef".to_vec()]);
        assert_eq!(partial_buf, b"cafe");
    }

    #[test]
    fn all_28_voip_ipc_command_mappings_and_payload_injection() {
        let expected: [(i32, &str, bool, bool, bool, bool); 28] = [
            (401, "/api/voicecall/requestcall", false, true, true, false),
            (416, "/api/voicecall/request", false, true, false, false),
            (407, "/api/voicecall/ringring", false, true, false, false),
            (402, "/api/voicecall/answer", false, false, false, false),
            (408, "/api/voicecall/answerack", false, true, false, false),
            (405, "/api/voicecall/cancel", false, true, false, false),
            (409, "/api/voicecall/endcall", false, true, false, false),
            (411, "/api/voicecall/holdreq", false, false, false, false),
            (412, "/api/voicecall/holdresp", false, false, false, false),
            (413, "/api/voicecall/unholdreq", false, false, false, false),
            (414, "/api/voicecall/unholdresp", false, false, false, false),
            (406, "/api/voicecall/logendcall", false, true, false, true),
            (12006, "/api/voicecall/conf", false, false, false, false),
            (12064, "/api/voicecall/requestsharescreen", false, false, false, false),
            (12433, "/api/voicecall/group/requestcall", true, false, false, false),
            (12434, "/api/voicecall/group/request", true, false, false, false),
            (12435, "/api/voicecall/group/adduser", true, false, false, false),
            (12436, "/api/voicecall/group/answer", true, false, false, false),
            (12437, "/api/voicecall/group/cancel", true, false, false, false),
            (12438, "/api/voicecall/group/endcall", true, false, false, false),
            (12439, "/api/voicecall/group/ringring", true, false, false, false),
            (12445, "/api/voicecall/group/state", true, false, false, false),
            (12446, "/api/voicecall/group/finish", true, false, false, false),
            (12447, "/api/voicecall/group/notify", true, false, false, false),
            (12097, "/api/voicecall/group/ping", true, false, false, false),
            (12098, "/api/voicecall/group/broadcast", true, false, false, false),
            (12043, "/api/voicecall/group/join", true, false, false, false),
            (12044, "/api/voicecall/group/sharescreen", true, false, false, false),
        ];

        assert_eq!(VOIP_ENDPOINT_SPECS.len(), 28);
        for (cmd, path, is_group, inject_imei, default_codec, retryable) in expected {
            let spec = voip_endpoint_for_ipc_cmd(cmd).unwrap();
            assert_eq!(spec.cmd, cmd);
            assert_eq!(spec.path, path);
            assert_eq!(spec.is_group, is_group);
            assert_eq!(spec.inject_imei, inject_imei);
            assert_eq!(spec.default_codec_empty_array, default_codec);
            assert_eq!(spec.retryable, retryable);
        }
        assert!(voip_endpoint_for_ipc_cmd(99999).is_none());

        // 401 injects imei, defaults codec to "[]", and maps type -> typeRequest.
        let p401 = build_voip_ipc_payload(
            voip_endpoint_for_ipc_cmd(401).unwrap(),
            &serde_json::json!({"calleeId": "555", "callId": "c1", "type": 1}),
            "imei-abc",
        )
        .unwrap();
        assert_eq!(p401["imei"], "imei-abc");
        assert_eq!(p401["codec"], "[]");
        assert_eq!(p401["calleeId"], "555");
        assert_eq!(p401["typeRequest"], 1);
        assert!(p401.get("type").is_none());

        // 401 preserves explicit codec when provided.
        let p401_custom = build_voip_ipc_payload(
            voip_endpoint_for_ipc_cmd(401).unwrap(),
            &serde_json::json!({"calleeId": "555", "codec": "[\"opus\"]", "typeRequest": 2}),
            "imei-abc",
        )
        .unwrap();
        assert_eq!(p401_custom["codec"], "[\"opus\"]");
        assert_eq!(p401_custom["typeRequest"], 2);

        // 402 maps session -> session_id, defaults codec: "", does not inject imei,
        // and omits subCommand unless extendData is truthy/non-empty.
        let p402 = build_voip_ipc_payload(
            voip_endpoint_for_ipc_cmd(402).unwrap(),
            &serde_json::json!({"callerId": "111", "callId": "c1", "status": 1, "session": "sess-9"}),
            "imei-abc",
        )
        .unwrap();
        assert!(p402.get("imei").is_none());
        assert!(p402.get("session").is_none());
        assert_eq!(p402["session_id"], "sess-9");
        assert_eq!(p402["codec"], "");
        assert!(p402.get("subCommand").is_none());

        for falsy_ext in [
            serde_json::json!(null),
            serde_json::json!(false),
            serde_json::json!(""),
            serde_json::json!("   "),
            serde_json::json!(0),
            serde_json::json!(0.0),
            serde_json::json!({}),
            serde_json::json!([]),
        ] {
            let p402_falsy = build_voip_ipc_payload(
                voip_endpoint_for_ipc_cmd(402).unwrap(),
                &serde_json::json!({
                    "callerId": "111",
                    "callId": "c1",
                    "status": 1,
                    "session": "sess-9",
                    "extendData": falsy_ext,
                }),
                "imei-abc",
            )
            .unwrap();
            assert!(p402_falsy.get("subCommand").is_none());
        }

        let p402_ext = build_voip_ipc_payload(
            voip_endpoint_for_ipc_cmd(402).unwrap(),
            &serde_json::json!({
                "callerId": "111",
                "callId": "c1",
                "status": 1,
                "session": "sess-9",
                "extendData": "{\"k\":1}"
            }),
            "imei-abc",
        )
        .unwrap();
        assert_eq!(p402_ext["subCommand"], 3);

        let p402_explicit = build_voip_ipc_payload(
            voip_endpoint_for_ipc_cmd(402).unwrap(),
            &serde_json::json!({
                "callerId": "111",
                "callId": "c1",
                "extendData": true,
                "subCommand": 7
            }),
            "imei-abc",
        )
        .unwrap();
        assert_eq!(p402_explicit["subCommand"], 7);

        // 405 maps toId -> callerId, injects imei, and defaults status: 0.
        let p405 = build_voip_ipc_payload(
            voip_endpoint_for_ipc_cmd(405).unwrap(),
            &serde_json::json!({"toId": "222", "callId": "c1", "callType": 1}),
            "imei-abc",
        )
        .unwrap();
        assert_eq!(p405["imei"], "imei-abc");
        assert_eq!(p405["callerId"], "222");
        assert!(p405.get("toId").is_none());
        assert_eq!(p405["callId"], "c1");
        assert_eq!(p405["status"], 0);

        // 406 maps callId -> call_id, partnerId -> partner_id, data -> logdata, and injects imei.
        let p406 = build_voip_ipc_payload(
            voip_endpoint_for_ipc_cmd(406).unwrap(),
            &serde_json::json!({"callId": "c1", "partnerId": "222", "data": "{\"q\":1}", "duration": 15}),
            "imei-abc",
        )
        .unwrap();
        assert_eq!(p406["imei"], "imei-abc");
        assert_eq!(p406["call_id"], "c1");
        assert_eq!(p406["partner_id"], "222");
        assert_eq!(p406["logdata"], "{\"q\":1}");
        assert!(p406.get("callId").is_none());
        assert!(p406.get("partnerId").is_none());
        assert!(p406.get("data").is_none());

        // 407 and 408 inject imei and default status: 0.
        let p407 = build_voip_ipc_payload(
            voip_endpoint_for_ipc_cmd(407).unwrap(),
            &serde_json::json!({"callerId": "111", "callId": "c1"}),
            "imei-abc",
        )
        .unwrap();
        assert_eq!(p407["imei"], "imei-abc");
        assert_eq!(p407["status"], 0);

        let p408 = build_voip_ipc_payload(
            voip_endpoint_for_ipc_cmd(408).unwrap(),
            &serde_json::json!({"calleeId": "222", "callId": "c1"}),
            "imei-abc",
        )
        .unwrap();
        assert_eq!(p408["imei"], "imei-abc");
        assert_eq!(p408["status"], 0);

        // 409 maps toId -> uidTo, injects imei, and defaults status: 3.
        let p409 = build_voip_ipc_payload(
            voip_endpoint_for_ipc_cmd(409).unwrap(),
            &serde_json::json!({"toId": "222", "callId": "c1"}),
            "imei-abc",
        )
        .unwrap();
        assert_eq!(p409["imei"], "imei-abc");
        assert_eq!(p409["uidTo"], "222");
        assert!(p409.get("toId").is_none());
        assert_eq!(p409["status"], 3);

        // 416 injects imei and omits subCommand unless extendData is truthy/non-empty.
        let p416 = build_voip_ipc_payload(
            voip_endpoint_for_ipc_cmd(416).unwrap(),
            &serde_json::json!({"calleeId": "222", "callId": "c1", "session": "s1"}),
            "imei-abc",
        )
        .unwrap();
        assert_eq!(p416["imei"], "imei-abc");
        assert!(p416.get("subCommand").is_none());
        assert_eq!(p416["session"], "s1");

        let p416_falsy = build_voip_ipc_payload(
            voip_endpoint_for_ipc_cmd(416).unwrap(),
            &serde_json::json!({"calleeId": "222", "callId": "c1", "session": "s1", "extendData": ""}),
            "imei-abc",
        )
        .unwrap();
        assert!(p416_falsy.get("subCommand").is_none());

        let p416_ext = build_voip_ipc_payload(
            voip_endpoint_for_ipc_cmd(416).unwrap(),
            &serde_json::json!({"calleeId": "222", "callId": "c1", "session": "s1", "extendData": {"mode": 1}}),
            "imei-abc",
        )
        .unwrap();
        assert_eq!(p416_ext["imei"], "imei-abc");
        assert_eq!(p416_ext["subCommand"], 3);
        assert_eq!(p416_ext["session"], "s1");

        let p416_explicit = build_voip_ipc_payload(
            voip_endpoint_for_ipc_cmd(416).unwrap(),
            &serde_json::json!({"calleeId": "222", "callId": "c1", "extendData": 1, "subCommand": 9}),
            "imei-abc",
        )
        .unwrap();
        assert_eq!(p416_explicit["subCommand"], 9);

        // 12043 and 12044 map audioState/videoState -> audiostate/videostate, preserving all other fields.
        let p12043 = build_voip_ipc_payload(
            voip_endpoint_for_ipc_cmd(12043).unwrap(),
            &serde_json::json!({
                "userId": "10001",
                "callId": "gc1",
                "hostCall": "h1",
                "status": 1,
                "srcJoinCall": 2,
                "audioState": 1,
                "videoState": 0,
                "data": "d1"
            }),
            "imei-abc",
        )
        .unwrap();
        assert_eq!(p12043["audiostate"], 1);
        assert_eq!(p12043["videostate"], 0);
        assert_eq!(p12043["srcJoinCall"], 2);
        assert!(p12043.get("audioState").is_none());
        assert!(p12043.get("videoState").is_none());

        let p12044 = build_voip_ipc_payload(
            voip_endpoint_for_ipc_cmd(12044).unwrap(),
            &serde_json::json!({
                "userId": "10001",
                "callId": "gc1",
                "hostCall": "h1",
                "status": 1,
                "audioState": 1,
                "videoState": 1,
                "data": "d2"
            }),
            "imei-abc",
        )
        .unwrap();
        assert_eq!(p12044["audiostate"], 1);
        assert_eq!(p12044["videostate"], 1);
        assert_eq!(p12044["data"], "d2");
        assert!(p12044.get("audioState").is_none());
        assert!(p12044.get("videoState").is_none());

        // 12097 and 12098 map callState/audioState/videoState -> callstate/audiostate/videostate.
        for cmd in [12097, 12098] {
            let p = build_voip_ipc_payload(
                voip_endpoint_for_ipc_cmd(cmd).unwrap(),
                &serde_json::json!({
                    "callId": "gc1",
                    "hostCall": "h1",
                    "userId": "10001",
                    "callState": 2,
                    "audioState": 1,
                    "videoState": 0,
                    "params": "p1"
                }),
                "imei-abc",
            )
            .unwrap();
            assert_eq!(p["callstate"], 2);
            assert_eq!(p["audiostate"], 1);
            assert_eq!(p["videostate"], 0);
            assert_eq!(p["params"], "p1");
            assert!(p.get("callState").is_none());
            assert!(p.get("audioState").is_none());
            assert!(p.get("videoState").is_none());
        }

        // Retryability check for logendcall includes Timeout and code 112.
        assert!(is_retryable_logendcall_error(&ZaloError::Timeout("timed out".into())));
        assert!(is_retryable_logendcall_error(&ZaloError::api(Some(112), "retry")));
        assert!(!is_retryable_logendcall_error(&ZaloError::api(Some(500), "fatal")));

        // Non-object payload is rejected.
        assert!(
            build_voip_ipc_payload(
                voip_endpoint_for_ipc_cmd(402).unwrap(),
                &serde_json::json!(["bad"]),
                "imei-abc",
            )
            .is_err()
        );
    }

    fn extract_request_query_param(req_bytes: &[u8], param_name: &str) -> Option<String> {
        let req_text = String::from_utf8_lossy(req_bytes);
        let first_line = req_text.lines().next()?;
        let path_and_query = first_line.split_whitespace().nth(1)?;
        let query = path_and_query.split_once('?')?.1;
        for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
            if k == param_name {
                return Some(v.into_owned());
            }
        }
        None
    }

    fn encrypted_ok_http_response(secret_key: &str, data: serde_json::Value) -> String {
        let inner = serde_json::json!({
            "error_code": 0,
            "error_message": "Successful",
            "data": data,
        });
        let enc = crypto::encode_aes(secret_key, &inner.to_string()).unwrap();
        let outer = serde_json::json!({
            "error_code": 0,
            "error_message": "Successful",
            "data": enc,
        })
        .to_string();
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            outer.len(),
            outer
        )
    }

    #[tokio::test]
    async fn send_voip_ipc_signal_and_logendcall_retry_112() {
        let secret_key = STANDARD.encode([9u8; 16]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let sk_srv = secret_key.clone();

        let server = tokio::spawn(async move {
            // Request 1: 401 requestcall
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            let req_head = String::from_utf8_lossy(&buf[..n]).to_string();
            assert!(req_head.starts_with("GET /api/voicecall/requestcall?"));
            let enc_params = extract_request_query_param(&buf[..n], "params").unwrap();
            let dec: serde_json::Value =
                serde_json::from_str(&crypto::decode_aes(&sk_srv, &enc_params).unwrap()).unwrap();
            assert_eq!(dec["imei"], "test-imei-001");
            assert_eq!(dec["codec"], "[]");
            let ok_resp = encrypted_ok_http_response(&sk_srv, serde_json::json!({"callId": "c1"}));
            let _ = sock.write_all(ok_resp.as_bytes()).await;

            // Request 2: 406 logendcall returns error_code 112
            let (mut sock, _) = listener.accept().await.unwrap();
            let n = sock.read(&mut buf).await.unwrap();
            let req_head = String::from_utf8_lossy(&buf[..n]).to_string();
            assert!(req_head.starts_with("GET /api/voicecall/logendcall?"));
            let err_112 = serde_json::json!({
                "error_code": 112,
                "error_message": "Retry later",
                "data": ""
            })
            .to_string();
            let resp_112 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                err_112.len(),
                err_112
            );
            let _ = sock.write_all(resp_112.as_bytes()).await;

            // Request 3: 406 logendcall retry succeeds
            let (mut sock, _) = listener.accept().await.unwrap();
            let n = sock.read(&mut buf).await.unwrap();
            let enc_params = extract_request_query_param(&buf[..n], "params").unwrap();
            let dec: serde_json::Value =
                serde_json::from_str(&crypto::decode_aes(&sk_srv, &enc_params).unwrap()).unwrap();
            assert_eq!(dec["imei"], "test-imei-001");
            let ok_resp = encrypted_ok_http_response(&sk_srv, serde_json::json!({"logged": true}));
            let _ = sock.write_all(ok_resp.as_bytes()).await;
        });

        let client = test_client(secret_key, vec![format!("http://{addr}")], Vec::new());

        let res_401 = client
            .send_voip_ipc_signal(401, &serde_json::json!({"toId": "20002"}))
            .await
            .unwrap();
        assert_eq!(res_401["callId"], "c1");

        let res_406 = client
            .send_voip_ipc_signal(406, &serde_json::json!({"callId": "c1", "duration": 15}))
            .await
            .unwrap();
        assert_eq!(res_406["logged"], true);

        assert_ne!(client.voice_call_base(), DEFAULT_VOICECALL_BASE);
        let fallback_client = test_client(STANDARD.encode([1u8; 16]), Vec::new(), Vec::new());
        assert_eq!(fallback_client.voice_call_base(), DEFAULT_VOICECALL_BASE);

        server.await.unwrap();
    }

    #[tokio::test]
    async fn resolve_znoise_and_upload_call_qos_log_work_end_to_end() {
        let secret_key = STANDARD.encode([11u8; 16]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let sk_srv = secret_key.clone();

        let server = tokio::spawn(async move {
            // Request 1: /api/znoise
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            let req_head = String::from_utf8_lossy(&buf[..n]).to_string();
            assert!(req_head.starts_with("GET /api/znoise?"));
            let enc_params = extract_request_query_param(&buf[..n], "params").unwrap();
            let dec: serde_json::Value =
                serde_json::from_str(&crypto::decode_aes(&sk_srv, &enc_params).unwrap()).unwrap();
            assert_eq!(dec["fids"], serde_json::json!(["101"]));
            assert_eq!(dec["gids"], serde_json::json!(["202"]));
            let ok_resp = encrypted_ok_http_response(&sk_srv, serde_json::json!({"znoise": []}));
            let _ = sock.write_all(ok_resp.as_bytes()).await;

            // Request 2: QoS multipart gzip upload
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut raw_req = Vec::new();
            let mut tmp = [0u8; 4096];
            loop {
                let read = sock.read(&mut tmp).await.unwrap();
                if read == 0 {
                    break;
                }
                raw_req.extend_from_slice(&tmp[..read]);
                if let Some(hdr_end) = raw_req.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&raw_req[..hdr_end]);
                    let content_len = headers.lines().find_map(|line| {
                        let (name, val) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| val.trim().parse::<usize>().ok())
                            .flatten()
                    });
                    let body = &raw_req[hdr_end + 4..];
                    let done = match content_len {
                        Some(len) => body.len() >= len,
                        None => body.windows(4).any(|w| w == b"--\r\n"),
                    };
                    if done {
                        break;
                    }
                }
            }
            let req_str = String::from_utf8_lossy(&raw_req);
            assert!(req_str.starts_with("POST /api/qos/uploadcalllog "));
            assert!(req_str.contains("name=\"call_id\"\r\n\r\ncall-qos-1"));
            assert!(req_str.contains("name=\"owner_id\"\r\n\r\n10001"));
            assert!(req_str.contains("name=\"partner_id\"\r\n\r\n20002"));
            assert!(req_str.contains("name=\"time_stamp\"\r\n\r\n1700000000000"));
            assert!(req_str.contains("name=\"duration\"\r\n\r\n42"));
            assert!(req_str.contains("name=\"host_call\"\r\n\r\nvoicecall-wpa.zaloapp.com"));
            assert!(req_str.contains("name=\"join_time\"\r\n\r\n1700000001000"));
            assert!(req_str.contains("name=\"log_type\"\r\n\r\nzcall"));
            assert!(!req_str.contains("name=\"isGroup\""));
            assert!(req_str.contains("filename=\"call-qos-1.gz\""));

            // Verify gzipped log body can be decompressed back to original bytes.
            let gz_marker = b"Content-Type: application/gzip\r\n\r\n";
            let gz_start = raw_req
                .windows(gz_marker.len())
                .position(|w| w == gz_marker)
                .unwrap()
                + gz_marker.len();
            let tail = &raw_req[gz_start..];
            let gz_end = tail.windows(4).position(|w| w == b"\r\n--").unwrap();
            let mut decoder = GzDecoder::new(&tail[..gz_end]);
            let mut inflated = String::new();
            decoder.read_to_string(&mut inflated).unwrap();
            assert_eq!(inflated, "qos-metric-line-1\nqos-metric-line-2\n");

            let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK";
            let _ = sock.write_all(resp.as_bytes()).await;
        });

        let client = test_client(secret_key, Vec::new(), vec![format!("http://{addr}")]);

        let znoise = client
            .resolve_znoise(&["101".to_string()], &["202".to_string()])
            .await
            .unwrap();
        assert_eq!(znoise["znoise"], serde_json::json!([]));

        client
            .upload_call_qos_log_to_url(
                &format!("http://{addr}/api/qos/uploadcalllog"),
                true,
                "call-qos-1",
                "10001",
                "20002",
                1_700_000_000_000,
                42,
                Some("voicecall-wpa.zaloapp.com"),
                Some(1_700_000_001_000),
                Some("zcall"),
                b"qos-metric-line-1\nqos-metric-line-2\n",
            )
            .await
            .unwrap();

        server.await.unwrap();
    }
}
