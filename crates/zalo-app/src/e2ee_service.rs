use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, RwLock};

use anyhow::{Result, anyhow};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use zalo_proto::api::e2ee::{E2eeDeliveredItem, E2eeInitDeviceEntry, E2eeSendOutcome};
use zalo_proto::api::messaging::UploadProgressCallback;
use zalo_proto::client::ZaloClient;
use zalo_proto::models::{
    AttachmentInput, DeleteMessageTarget, E2eeSessionControlItem, MentionInfo, ParsedLink,
    QuoteInfo, SendLinkOptions, SendMessageQuote, SendStickerPayload, UndoTarget,
    UploadAttachmentResult, UploadCancelFlag, UploadedFile, UploadedImage,
};
use zalo_proto::ws::WsHandle;
use zalo_proto::{
    DESKTOP_WIN_API_TYPE, DEVICE_MOBILE, DEVICE_PC, DEVICE_WEB, E2EE_MEDIA_ALGO_LINEAR, EcKeyPair,
    PreKeyBundleInput, SIGNAL_VERSION_BYTE, SenderKeyDistributionMessage, SenderKeyRecord,
    SessionRecord, ThreadType, WIRE_TYPE_PREKEY, WIRE_TYPE_SENDER_KEY,
    WIRE_TYPE_SENDER_KEY_DISTRIBUTION, WIRE_TYPE_WHISPER, ZaloError, attach_e2esession_to_url,
    decode_wire_b64, decrypt_group_message_b64, decrypt_message_b64, derive_identity_key_pair,
    encode_wire_b64, encrypt_group_message_b64, encrypt_media_linear as proto_encrypt_media_linear,
    encrypt_message_b64, extract_e2esession_params, generate_random_key_pair,
    generate_registration_id, hkdf_sha256, init_initiator_session,
    process_sender_key_distribution, xeddsa_sign, xeddsa_verify,
};
use zalo_store::{
    DbE2eeIdentity, DbE2eeKeyRecord, DbE2eeMetadata, DbMessage, DbQuote, StoredE2eeGroupMetadata,
    ZaloDb, delivery_state, thread_type,
};

const MAX_RESEND_CACHE: usize = 256;
const MAX_RESEND_ATTEMPTS: u8 = 2;
const MAX_GROUP_RESEND_ATTEMPTS: u8 = 1;
const RESEND_TTL_MS: i64 = 15 * 60 * 1_000;
const DECIPHERED_RETENTION_MS: i64 = 14 * 86_400_000;
const OPK_BATCH_SIZE: u32 = 20;
const ACK_DELETE_CHUNK_SIZE: usize = 5;
const MAX_LIST_PAGES: usize = 50;
const E2EE_UPLOAD_TYPE_LINEAR: &str = "1";
const SAFE_E2EE_PLACEHOLDER_TEXT: &str = "[Tin nhắn được mã hóa đầu cuối]";
const SAFE_UNDO_PLACEHOLDER_TEXT: &str = "[Tin nhắn đã được thu hồi]";
const GROUP_E2EE_MIN_MEMBERS: usize = 1;
const GROUP_E2EE_MAX_MEMBERS: usize = 10;
const GROUP_INIT_CREATE: i32 = 0;
const GROUP_INIT_REINIT: i32 = 1;
const GROUP_INIT_RESPONSE: i32 = 2;

const ALL_DEVICE_IDS: [i32; 3] = [DEVICE_MOBILE, DEVICE_WEB, DEVICE_PC];

const E2EE_TEXT_FIELDS: &[&str] = &[
    "title",
    "description",
    "desc",
    "msg",
    "message",
    "content",
    "fileName",
    "address",
    "locationName",
    "mediaTitle",
    "artist",
];

const E2EE_URL_FIELDS: &[&str] = &[
    "href",
    "thumb",
    "thumbUrl",
    "hd",
    "hdUrl",
    "normalUrl",
    "oriUrl",
    "rawUrl",
    "fileUrl",
    "url",
    "voiceUrl",
    "m4aUrl",
    "videoUrl",
    "streamUrl",
];

/// Snapshot of local 1-1 E2EE registration state returned after startup initialization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct E2eeStatusSnapshot {
    pub initialized: bool,
    pub device_id: i32,
    pub registration_id: u32,
    pub enabled_thread_count: usize,
}

/// Thread-level E2EE state update emitted after processing WebSocket control frames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct E2eeThreadStateUpdate {
    pub peer_uid: String,
    pub is_group: bool,
    pub status: i32,
    pub waiting_ack: bool,
    pub reason: String,
}

/// Per-device remote session state stored in `e2ee_metadata.devices_json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct E2eeDeviceInfo {
    pub device_id: i32,
    #[serde(default)]
    pub session_key: u32,
    #[serde(default)]
    pub inactive: bool,
    #[serde(default)]
    pub updated_at: i64,
}

/// Last known E2EE startup sync state retained in memory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct E2eeSyncState {
    pub initialized: bool,
    pub registration_id: u32,
    pub last_sync_ts: i64,
    pub enabled_thread_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct E2eePhotoGroupLayout {
    pub group_layout_id: String,
    pub id_in_group: usize,
    pub total_item_in_group: usize,
}

#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
enum CachedSendKind {
    Text {
        text: String,
        ttl: u64,
    },
    Reply {
        text: String,
        quote: SendMessageQuote,
        ttl: u64,
    },
    Sticker {
        sticker: SendStickerPayload,
        ttl: u64,
    },
    Photo {
        uploaded: UploadedImage,
        desc: String,
        e2esession_b64: Option<String>,
        ttl: u64,
        properties: Option<serde_json::Value>,
        group_layout: Option<E2eePhotoGroupLayout>,
    },
    File {
        uploaded: UploadedFile,
        e2esession_b64: Option<String>,
        ttl: u64,
    },
    Link {
        options: SendLinkOptions,
        parsed: ParsedLink,
        ttl: u64,
    },
    Gif {
        uploaded: UploadedFile,
        thumb_url: String,
        msg: String,
        width: u32,
        height: u32,
        e2esession_b64: Option<String>,
        ttl: u64,
    },
    Video {
        video_url: String,
        thumb_url: String,
        title: String,
        width: u32,
        height: u32,
        duration_ms: i64,
        file_size: u64,
        e2esession_b64: Option<String>,
        thumb_e2esession_b64: Option<String>,
        ttl: u64,
    },
    Voice {
        voice_url: String,
        title: String,
        duration_ms: i64,
        file_size: u64,
        e2esession_b64: Option<String>,
        ttl: u64,
    },
    Contact {
        contact_uid: String,
        contact_name: String,
        avatar_url: String,
        ttl: u64,
    },
    Forward {
        msg_type: Option<String>,
        content: serde_json::Value,
        ttl: u64,
    },
}

#[derive(Debug, Clone)]
struct CachedSentMessage {
    peer_uid: String,
    client_id: i64,
    created_at_ms: i64,
    resend_attempts: u8,
    kind: CachedSendKind,
}

#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
enum CachedGroupSendKind {
    Text {
        text: String,
        ttl: u64,
    },
    Quote {
        text: String,
        quote: SendMessageQuote,
        ttl: u64,
    },
    Mention {
        text: String,
        mentions: Vec<MentionInfo>,
        ttl: u64,
    },
    Sticker {
        sticker: SendStickerPayload,
        ttl: u64,
    },
    Link {
        options: SendLinkOptions,
        parsed: ParsedLink,
        ttl: u64,
    },
    Photo {
        uploaded: UploadedImage,
        desc: String,
        e2esession_b64: Option<String>,
        ttl: u64,
        properties: Option<serde_json::Value>,
        group_layout: Option<E2eePhotoGroupLayout>,
    },
    File {
        uploaded: UploadedFile,
        e2esession_b64: Option<String>,
        ttl: u64,
    },
    Gif {
        uploaded: UploadedFile,
        thumb_url: String,
        msg: String,
        width: u32,
        height: u32,
        e2esession_b64: Option<String>,
        ttl: u64,
    },
    Contact {
        contact_uid: String,
        contact_name: String,
        avatar_url: String,
        ttl: u64,
    },
    Forward {
        msg_type: Option<String>,
        content: serde_json::Value,
        ttl: u64,
    },
}

#[derive(Debug, Clone)]
struct CachedGroupSentMessage {
    group_id: String,
    client_id: i64,
    created_at_ms: i64,
    resend_attempts: u8,
    kind: CachedGroupSendKind,
}

#[derive(Debug, Default)]
struct E2eeMemoryCache {
    last_sync_state: Option<E2eeSyncState>,
    sent_messages: HashMap<i64, CachedSentMessage>,
    sent_order: VecDeque<i64>,
    sent_group_messages: HashMap<(String, i64), CachedGroupSentMessage>,
    sent_group_order: VecDeque<(String, i64)>,
    next_opk_offset: u32,
    offline_cursors: HashMap<(u16, u8), String>,
    ack_delete_page_counts: HashMap<(u16, u8), u8>,
}

impl E2eeMemoryCache {
    fn clear_for_account_switch(&mut self) {
        self.last_sync_state = None;
        self.reset_after_restore();
        self.shrink_to_fit();
    }

    fn reset_after_restore(&mut self) {
        self.sent_messages.clear();
        self.sent_order.clear();
        self.sent_group_messages.clear();
        self.sent_group_order.clear();
        self.next_opk_offset = 0;
        self.offline_cursors.clear();
        self.ack_delete_page_counts.clear();
    }

    fn shrink_to_fit(&mut self) {
        self.sent_messages.shrink_to_fit();
        self.sent_order.shrink_to_fit();
        self.sent_group_messages.shrink_to_fit();
        self.sent_group_order.shrink_to_fit();
        self.offline_cursors.shrink_to_fit();
        self.ack_delete_page_counts.shrink_to_fit();
    }

    fn insert_sent(&mut self, entry: CachedSentMessage, now_ms: i64) {
        self.prune_expired(now_ms);
        let client_id = entry.client_id;
        if self.sent_messages.contains_key(&client_id) {
            self.sent_order.retain(|&id| id != client_id);
        }
        while self.sent_order.len() >= MAX_RESEND_CACHE {
            if let Some(oldest) = self.sent_order.pop_front() {
                self.sent_messages.remove(&oldest);
            }
        }
        self.sent_order.push_back(client_id);
        self.sent_messages.insert(client_id, entry);
    }

    fn insert_group_sent(&mut self, entry: CachedGroupSentMessage, now_ms: i64) {
        self.prune_expired(now_ms);
        let key = (entry.group_id.clone(), entry.client_id);
        if self.sent_group_messages.contains_key(&key) {
            self.sent_group_order.retain(|k| k != &key);
        }
        while self.sent_group_order.len() >= MAX_RESEND_CACHE {
            if let Some(oldest) = self.sent_group_order.pop_front() {
                self.sent_group_messages.remove(&oldest);
            }
        }
        self.sent_group_order.push_back(key.clone());
        self.sent_group_messages.insert(key, entry);
    }

    fn prune_expired(&mut self, now_ms: i64) {
        while let Some(&front_id) = self.sent_order.front() {
            let expired = self
                .sent_messages
                .get(&front_id)
                .is_none_or(|m| now_ms - m.created_at_ms > RESEND_TTL_MS);
            if expired {
                self.sent_order.pop_front();
                self.sent_messages.remove(&front_id);
            } else {
                break;
            }
        }
        while let Some(front_key) = self.sent_group_order.front().cloned() {
            let expired = self
                .sent_group_messages
                .get(&front_key)
                .is_none_or(|m| now_ms - m.created_at_ms > RESEND_TTL_MS);
            if expired {
                self.sent_group_order.pop_front();
                self.sent_group_messages.remove(&front_key);
            } else {
                break;
            }
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct CachedDecipheredPayload {
    msg_type: String,
    content_text: String,
    content_json: String,
    quote: Option<DbQuote>,
    extra_json: String,
    #[serde(default)]
    target_msg_id: String,
    #[serde(default)]
    target_cli_msg_id: String,
}

struct E2eeTransport {
    my_uid: String,
    device_id: i32,
    client: ZaloClient,
    ws: WsHandle,
}

struct E2eeInner {
    transport: Arc<RwLock<E2eeTransport>>,
    db: ZaloDb,
    cache: Mutex<E2eeMemoryCache>,
    ratchet_locks: std::sync::Mutex<HashMap<String, std::sync::Weak<std::sync::Mutex<()>>>>,
}

/// Manages Signal Protocol 1-1 (`chat_e2e`) keys, sessions, control frames, and encryption.
#[derive(Clone)]
pub struct E2eeService {
    inner: Arc<E2eeInner>,
}

impl E2eeService {
    /// Creates a new [`E2eeService`] bound to the active account's `ZaloDb`, `ZaloClient`, and `WsHandle`.
    pub fn new(db: ZaloDb, client: ZaloClient, ws: WsHandle) -> Self {
        let my_uid = client.uid().trim().to_string();
        let device_id = resolve_device_id(&client);
        Self {
            inner: Arc::new(E2eeInner {
                transport: Arc::new(RwLock::new(E2eeTransport {
                    my_uid,
                    device_id,
                    client,
                    ws,
                })),
                db,
                cache: Mutex::new(E2eeMemoryCache::default()),
                ratchet_locks: std::sync::Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Rebinds the underlying `ZaloClient`, `WsHandle`, and active `my_uid`
    /// (e.g. on WebSocket reconnect, proxy update, or account switch) without recreating [`E2eeService`].
    pub fn rebind_transport(&self, client: ZaloClient, ws: WsHandle, my_uid: &str) {
        let next_uid = if my_uid.trim().is_empty() {
            client.uid().trim().to_string()
        } else {
            my_uid.trim().to_string()
        };
        let next_device_id = resolve_device_id(&client);
        let account_switched = {
            let mut guard = self
                .inner
                .transport
                .write()
                .unwrap_or_else(|e| e.into_inner());
            let switched = guard.my_uid != next_uid;
            guard.my_uid = next_uid;
            guard.device_id = next_device_id;
            guard.client = client;
            guard.ws = ws;
            switched
        };
        if account_switched {
            let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.clear_for_account_switch();
        }
        let mut locks = self
            .inner
            .ratchet_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if account_switched {
            locks.clear();
        } else {
            locks.retain(|_, weak| weak.strong_count() > 0);
        }
        locks.shrink_to_fit();
    }

    /// Prunes expired resend caches and dead ratchet locks, shrinking heap allocations.
    pub fn trim_memory(&self) {
        let now_ms = Utc::now().timestamp_millis();
        {
            let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.prune_expired(now_ms);
            cache.shrink_to_fit();
        }
        let mut locks = self
            .inner
            .ratchet_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        locks.retain(|_, weak| weak.strong_count() > 0);
        locks.shrink_to_fit();
    }

    /// Returns the authenticated user's UID.
    pub fn my_uid(&self) -> String {
        self.inner
            .transport
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .my_uid
            .clone()
    }

    /// Returns the Signal device ID (`2` for Windows Desktop, `1` for Web).
    pub fn device_id(&self) -> i32 {
        self.inner
            .transport
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .device_id
    }

    /// Returns the local identity table key `"{my_uid}.{device_id}"`.
    pub fn identity_key_id(&self) -> String {
        let (my_uid, device_id) = self.uid_and_device();
        format!("{my_uid}.{device_id}")
    }

    /// Formats the Signal session record key `"{uid}_{dev}.{dev}"`.
    pub fn session_identifier(uid: &str, dev: i32) -> String {
        format!("{}_{dev}.{dev}", uid.trim())
    }

    fn client(&self) -> ZaloClient {
        self.inner
            .transport
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .client
            .clone()
    }

    fn ws(&self) -> WsHandle {
        self.inner
            .transport
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .ws
            .clone()
    }

    fn acquire_ratchet_lock(&self, addr: &str) -> Arc<std::sync::Mutex<()>> {
        let mut locks = self
            .inner
            .ratchet_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = locks.get(addr).and_then(std::sync::Weak::upgrade) {
            return existing;
        }
        let lock = Arc::new(std::sync::Mutex::new(()));
        locks.insert(addr.to_string(), Arc::downgrade(&lock));
        if locks.len() > 64 {
            locks.retain(|_, weak| weak.strong_count() > 0);
        }
        lock
    }

    fn uid_and_device(&self) -> (String, i32) {
        let guard = self
            .inner
            .transport
            .read()
            .unwrap_or_else(|e| e.into_inner());
        (guard.my_uid.clone(), guard.device_id)
    }

    /// Returns a snapshot of the last sync state recorded in memory, if initialized.
    pub fn last_sync_state(&self) -> Option<E2eeSyncState> {
        self.inner
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_sync_state
            .clone()
    }

    /// Returns `true` when 1-1 E2EE is currently enabled (`status == 1`) for `peer_uid`.
    pub fn is_thread_enabled(&self, peer_uid: &str) -> bool {
        let trimmed = peer_uid.trim();
        if trimmed.is_empty() {
            return false;
        }
        self.inner
            .db
            .get_e2ee_metadata(trimmed)
            .ok()
            .flatten()
            .is_some_and(|meta| meta.status == 1)
    }

    /// Evicts cached in-memory and persisted Group E2EE metadata and Sender Key state for `group_id`.
    pub fn clear_group_state(&self, group_id: &str) {
        let clean_gid = clean_group_id_str(group_id);
        if clean_gid.is_empty() {
            return;
        }
        {
            let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.sent_group_messages.retain(|(gid, _), _| gid != &clean_gid);
            cache.sent_group_order.retain(|(gid, _)| gid != &clean_gid);
        }
        {
            let prefix = format!("sk::{clean_gid}::");
            let mut locks = self
                .inner
                .ratchet_locks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            locks.retain(|key, weak| !key.starts_with(&prefix) && weak.strong_count() > 0);
        }
        let _ = self.inner.db.delete_e2ee_sender_keys_for_group(&clean_gid);
        let _ = self.inner.db.delete_e2ee_group_metadata(&clean_gid);
    }

    /// Returns `true` when Group E2EE is currently enabled (`status == 1`) for `group_id`.
    pub fn is_group_e2ee_enabled(&self, group_id: &str) -> bool {
        let clean = clean_group_id_str(group_id);
        if clean.is_empty() {
            return false;
        }
        self.inner
            .db
            .get_e2ee_group_metadata(&clean)
            .ok()
            .flatten()
            .is_some_and(|meta| meta.status == 1)
    }

    /// Returns all group IDs currently marked as E2EE-enabled (`status == 1`).
    pub fn enabled_group_ids(&self) -> Vec<String> {
        self.inner
            .db
            .list_e2ee_group_metadata()
            .unwrap_or_default()
            .into_iter()
            .filter(|m| m.status == 1)
            .map(|m| m.group_id)
            .collect()
    }

    /// Returns all E2EE-enabled group IDs waiting for Sender Key readiness (`status == 1 && !sender_key_ready`).
    pub fn waiting_group_ids(&self) -> Vec<String> {
        self.inner
            .db
            .list_e2ee_group_metadata()
            .unwrap_or_default()
            .into_iter()
            .filter(|m| m.status == 1 && !m.sender_key_ready)
            .map(|m| m.group_id)
            .collect()
    }

    /// Encrypts outgoing media bytes with AES-256-GCM (`e2esession` algorithm 1).
    pub fn encrypt_media_linear(plain: &[u8]) -> Result<(Vec<u8>, String)> {
        proto_encrypt_media_linear(plain).map_err(Into::into)
    }

    /// Preserves `?e2esession=` and `&version=` query parameters from `old_url` when renewing an
    /// expired (`403`/`410`) CDN URL without percent-encoding or destroying raw Base64.
    pub fn preserve_e2esession_on_renew(old_url: &str, renewed_url: &str) -> String {
        if extract_e2esession_params(renewed_url).is_some() {
            return renewed_url.to_string();
        }
        if let Some((session_b64, algo_ver)) = extract_e2esession_params(old_url) {
            return attach_e2esession_to_url(renewed_url, &session_b64, algo_ver);
        }
        renewed_url.to_string()
    }

    /// Renews an expiring (`403`/`410`) 1-1 E2EE media URL while preserving its `?e2esession=` parameters.
    pub async fn renew_e2ee_media_url(
        &self,
        peer_uid: &str,
        msg_type: &str,
        content_json: &str,
        old_url: &str,
        client_id: Option<i64>,
    ) -> Result<String> {
        self.renew_e2ee_media_url_for_thread(
            peer_uid,
            false,
            msg_type,
            content_json,
            old_url,
            client_id,
        )
        .await
    }

    /// Renews an expiring (`403`/`410`) 1-1 or group E2EE media URL while preserving `?e2esession=`.
    pub async fn renew_e2ee_media_url_for_thread(
        &self,
        thread_id: &str,
        is_group: bool,
        msg_type: &str,
        content_json: &str,
        old_url: &str,
        client_id: Option<i64>,
    ) -> Result<String> {
        let cid = client_id.unwrap_or_else(|| Utc::now().timestamp_millis());
        let client = self.client();
        let clean_target = if is_group {
            clean_group_id_str(thread_id)
        } else {
            thread_id.trim().to_string()
        };
        let ttype = if is_group {
            ThreadType::Group
        } else {
            ThreadType::User
        };
        let val = client
            .renew_media_link(
                &clean_target,
                ttype,
                false,
                msg_type.trim(),
                content_json,
                cid,
            )
            .await?;
        let raw_renewed = extract_renewed_url_from_value(&val)
            .ok_or_else(|| anyhow!("Missing renewed media URL in server response"))?;
        Ok(Self::preserve_e2esession_on_renew(old_url, &raw_renewed))
    }

    /// Returns `[msg_queue_cmd, extra_msg_queue_cmd, ctrl_queue_cmd]` for the active platform:
    /// `[513, 713, 516]` for Windows Desktop (`DEVICE_PC`) or `[515, 715, 517]` for Web.
    pub fn offline_queue_commands(&self) -> [u16; 3] {
        if self.device_id() == DEVICE_PC {
            [513, 713, 516]
        } else {
            [515, 715, 517]
        }
    }

    /// Returns `true` when `cmd` belongs to Zalo's E2EE offline queue command set.
    pub fn is_e2ee_offline_cmd(cmd: u16) -> bool {
        matches!(cmd, 513 | 514 | 515 | 516 | 517 | 518 | 519 | 713 | 715)
    }

    fn load_offline_queue_cursor(&self, cmd: u16, sub_cmd: u8) -> Option<String> {
        if matches!(cmd, 518 | 519) {
            None
        } else {
            self.inner
                .db
                .get_kv(&format!("ws_q_{cmd}_{sub_cmd}"))
                .ok()
                .flatten()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && s != "0")
        }
    }

    /// Requests the initial page for platform-specific and group E2EE offline queues advertised by the server.
    pub fn sync_advertised_offline_queues(&self, server_queues: &[(u16, u8)]) -> Result<usize> {
        {
            let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.offline_cursors.clear();
            cache.ack_delete_page_counts.clear();
        }
        let [msg_cmd, extra_msg_cmd, ctrl_cmd] = self.offline_queue_commands();
        let mut selected: Vec<(u16, u8)> = Vec::new();
        for &(cmd, sub_cmd) in server_queues {
            if (cmd == msg_cmd
                || cmd == extra_msg_cmd
                || cmd == ctrl_cmd
                || cmd == 518
                || cmd == 514
                || cmd == 519)
                && !selected.contains(&(cmd, sub_cmd))
            {
                selected.push((cmd, sub_cmd));
            }
        }
        selected.sort_by_key(|&(cmd, _)| {
            let prio = match cmd {
                516 | 517 => 0u8,
                513 | 713 | 515 | 715 => 1,
                514 => 2,
                518 | 519 => 3,
                _ => 4,
            };
            (prio, cmd)
        });
        let ws = self.ws();
        let mut sent = 0usize;
        let mut last_err: Option<ZaloError> = None;
        for &(cmd, sub_cmd) in &selected {
            let cursor = self.load_offline_queue_cursor(cmd, sub_cmd);
            match ws.request_offline_queue(cmd, sub_cmd, true, cursor.as_deref()) {
                Ok(()) => {
                    sent += 1;
                    tracing::info!(
                        cmd,
                        sub_cmd,
                        has_cursor = cursor.is_some(),
                        cursor = ?cursor,
                        "Sending initial E2EE WS offline queue request"
                    );
                }
                Err(err) => {
                    tracing::warn!(
                        cmd,
                        sub_cmd,
                        error = %err,
                        "E2EE initial offline queue request failed"
                    );
                    last_err = Some(err);
                }
            }
        }
        if sent == 0
            && let Some(err) = last_err
        {
            return Err(err.into());
        }
        Ok(sent)
    }

    /// Requests the initial page for all platform-specific E2EE offline queues (`513/713/516` or
    /// `515/715/517`), group E2EE queue `514`, and delivery ACK queues `518`/`519`.
    pub fn sync_offline_queues(&self) -> Result<()> {
        {
            let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.offline_cursors.clear();
            cache.ack_delete_page_counts.clear();
        }
        let [msg_cmd, extra_msg_cmd, ctrl_cmd] = self.offline_queue_commands();
        let ws = self.ws();
        for cmd in [ctrl_cmd, msg_cmd, extra_msg_cmd, 514, 518, 519] {
            let cursor = self.load_offline_queue_cursor(cmd, 0);
            ws.request_offline_queue(cmd, 0, true, cursor.as_deref())?;
        }
        Ok(())
    }

    /// Persists the monotonic offline queue cursor `ws_q_{cmd}_{sub_cmd}` when `last_action_id`
    /// is valid and newer than the stored value.
    pub fn commit_offline_queue_cursor(&self, cmd: u16, sub_cmd: u8, last_action_id: Option<&str>) {
        let Some(cursor) = normalize_offline_cursor(last_action_id) else {
            return;
        };
        if !matches!(cmd, 518 | 519) {
            let kv_key = format!("ws_q_{cmd}_{sub_cmd}");
            let existing = self.inner.db.get_kv(&kv_key).ok().flatten();
            if is_newer_offline_cursor(cursor, existing.as_deref()) {
                let _ = self.inner.db.set_kv(&kv_key, cursor);
            }
        }
    }

    /// Requests the next offline queue page using `last_action_id` when `more == true`,
    /// persisting `ws_q_{cmd}_{sub_cmd}` immediately only when `persist_cursor_now == true`.
    /// Returns `Ok(true)` if a follow-up page was requested, or `Ok(false)` when pagination is complete
    /// (`more == false`, missing cursor, or repeated cursor).
    pub fn request_next_offline_page_with_persist(
        &self,
        cmd: u16,
        sub_cmd: u8,
        more: bool,
        last_action_id: Option<&str>,
        persist_cursor_now: bool,
    ) -> Result<bool> {
        let cursor_key = (cmd, sub_cmd);
        if matches!(cmd, 518 | 519) {
            if !more {
                let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
                cache.ack_delete_page_counts.remove(&cursor_key);
                cache.offline_cursors.remove(&cursor_key);
                return Ok(false);
            }
            {
                let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
                let count = cache.ack_delete_page_counts.entry(cursor_key).or_insert(0);
                if *count >= 50 {
                    cache.ack_delete_page_counts.remove(&cursor_key);
                    tracing::warn!(
                        cmd,
                        sub_cmd,
                        max_pages = 50,
                        "E2EE ACK-delete offline queue hit max follow-up pages; stopping pagination"
                    );
                    return Ok(false);
                }
                *count += 1;
            }
            self.ws()
                .request_offline_queue(cmd, sub_cmd, false, Some("1"))?;
            return Ok(true);
        }
        let trimmed_cursor = normalize_offline_cursor(last_action_id);
        if persist_cursor_now {
            self.commit_offline_queue_cursor(cmd, sub_cmd, trimmed_cursor);
        }
        if !more {
            let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.offline_cursors.remove(&cursor_key);
            return Ok(false);
        }
        let Some(cursor) = trimmed_cursor else {
            let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.offline_cursors.remove(&cursor_key);
            return Ok(false);
        };
        {
            let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
            if cache
                .offline_cursors
                .get(&cursor_key)
                .is_some_and(|prev| prev == cursor)
            {
                cache.offline_cursors.remove(&cursor_key);
                return Ok(false);
            }
            cache.offline_cursors.insert(cursor_key, cursor.to_string());
        }
        self.ws()
            .request_offline_queue(cmd, sub_cmd, false, Some(cursor))?;
        Ok(true)
    }

    /// Requests the next offline queue page using `last_action_id` when `more == true`.
    /// Returns `Ok(true)` if a follow-up page was requested, or `Ok(false)` when pagination is complete
    /// (`more == false`, missing cursor, or repeated cursor).
    pub fn request_next_offline_page(
        &self,
        cmd: u16,
        sub_cmd: u8,
        more: bool,
        last_action_id: Option<&str>,
    ) -> Result<bool> {
        self.request_next_offline_page_with_persist(cmd, sub_cmd, more, last_action_id, true)
    }

    /// Clears in-memory resend caches, OPK offset, and offline pagination cursors after a backup restore.
    pub async fn reset_memory_cache_after_restore(&self) {
        let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.reset_after_restore();
    }

    /// Re-registers fresh Signal identity/prekey bundles (`cmd = 540`) without touching cached
    /// `?e2esession=` media URLs or `e2ee_deciphered` plaintext entries.
    pub async fn reregister_fresh_keys(&self) -> Result<E2eeStatusSnapshot> {
        let (my_uid, device_id) = self.uid_and_device();
        let ik = derive_identity_key_pair(&my_uid, device_id);
        let identity_key_id = format!("{my_uid}.{device_id}");
        let reg_id = self.register_fresh_bundle(&ik, &identity_key_id).await?;

        let now_ms = Utc::now().timestamp_millis();
        let enabled_peers: Vec<String> = self
            .inner
            .db
            .list_e2ee_metadata()
            .unwrap_or_default()
            .into_iter()
            .filter(|m| m.status == 1 && !m.uid.trim().is_empty() && m.uid != my_uid)
            .map(|m| m.uid)
            .collect();

        if !enabled_peers.is_empty() {
            let _ = self
                .ws()
                .e2ee_delete_key(reg_id, &enabled_peers, now_ms)
                .await;
        }

        if let Ok(group_metas) = self.inner.db.list_e2ee_group_metadata() {
            for mut meta in group_metas {
                if meta.status == 1 || meta.sender_key_ready {
                    let _ = self
                        .inner
                        .db
                        .delete_e2ee_sender_keys_for_group(&meta.group_id);
                    if meta.sender_key_ready {
                        meta.sender_key_ready = false;
                        meta.updated_at = now_ms;
                        let _ = self.inner.db.upsert_e2ee_group_metadata(&meta);
                    }
                }
            }
        }

        let enabled_thread_count = enabled_peers.len();
        {
            let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.last_sync_state = Some(E2eeSyncState {
                initialized: true,
                registration_id: reg_id,
                last_sync_ts: now_ms,
                enabled_thread_count,
            });
        }

        Ok(E2eeStatusSnapshot {
            initialized: true,
            device_id,
            registration_id: reg_id,
            enabled_thread_count,
        })
    }

    /// Runs the startup auto-registration, bundle sync, offline queue pull, and cache prune flow.
    pub async fn initialize_on_startup(&self) -> Result<E2eeStatusSnapshot> {
        let (my_uid, device_id) = self.uid_and_device();
        let ik = derive_identity_key_pair(&my_uid, device_id);
        let identity_key_id = format!("{my_uid}.{device_id}");

        let local_identity = self.inner.db.get_e2ee_identity(&identity_key_id)?;
        let key_resp = self.ws().e2ee_get_key_id(device_id).await?;
        let server_key_id = extract_server_key_id(&key_resp);

        let reuse_existing = if let (Some(local_id), Some(server_kid)) =
            (local_identity.as_ref(), server_key_id)
        {
            server_kid > 0
                && server_kid == local_id.reg_id
                && self
                    .inner
                    .db
                    .get_e2ee_signed_prekey(local_id.reg_id + 1)?
                    .is_some()
        } else {
            false
        };

        let reg_id = if reuse_existing {
            local_identity
                .as_ref()
                .map(|id| id.reg_id)
                .unwrap_or_default()
        } else {
            self.register_fresh_bundle(&ik, &identity_key_id).await?
        };

        let other_devs: Vec<(&str, i32)> = self
            .other_own_devices()
            .into_iter()
            .map(|dev| (my_uid.as_str(), dev))
            .collect();
        if !other_devs.is_empty()
            && let Err(err) = self.ensure_sessions_for_targets(&other_devs, 0, 0).await
        {
            tracing::debug!(error = %err, "Own subdevice E2EE bundle initialization skipped");
        }

        let wait_uids = self.sync_e2ee_thread_list().await;
        if let Err(err) = self.sync_e2ee_group_list().await {
            tracing::debug!(error = %err, "Group E2EE list sync skipped on startup");
        }
        if !wait_uids.is_empty() {
            let bg = self.clone();
            tokio::spawn(async move {
                let targets: Vec<(&str, i32)> = wait_uids
                    .iter()
                    .flat_map(|uid| ALL_DEVICE_IDS.into_iter().map(move |dev| (uid.as_str(), dev)))
                    .collect();
                if let Err(err) = bg.ensure_sessions_with_options(&targets, 1, 0, 0, true).await {
                    tracing::debug!(error = %err, "Background waitUids E2EE reinit skipped");
                }
            });
        }

        let now_ms = Utc::now().timestamp_millis();
        let _ = self
            .inner
            .db
            .prune_e2ee_deciphered(now_ms - DECIPHERED_RETENTION_MS);

        let enabled_thread_count = self
            .inner
            .db
            .list_e2ee_metadata()
            .unwrap_or_default()
            .into_iter()
            .filter(|m| m.status == 1 && m.uid != my_uid)
            .count();

        {
            let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.last_sync_state = Some(E2eeSyncState {
                initialized: true,
                registration_id: reg_id,
                last_sync_ts: now_ms,
                enabled_thread_count,
            });
        }

        Ok(E2eeStatusSnapshot {
            initialized: true,
            device_id,
            registration_id: reg_id,
            enabled_thread_count,
        })
    }

    async fn register_fresh_bundle(&self, ik: &EcKeyPair, identity_key_id: &str) -> Result<u32> {
        let device_id = self.device_id();
        let mut reg_id = generate_registration_id();
        if reg_id == 0 {
            reg_id = 1;
        }
        let now_ms = Utc::now().timestamp_millis();
        let ik_pub_b64 = encode_wire_b64(&ik.pub_key);
        let ik_priv_b64 = encode_wire_b64(&ik.priv_key);

        let identity_record = DbE2eeIdentity {
            key_id: identity_key_id.to_string(),
            pub_key_b64: ik_pub_b64.clone(),
            priv_key_b64: ik_priv_b64,
            reg_id,
            ts: now_ms,
            version: 1,
        };

        let spk_id = reg_id + 1;
        let spk = generate_random_key_pair();
        let rand64 = random_bytes_64();
        let sig = xeddsa_sign(&ik.priv_key, &spk.pub_key, &rand64);
        let spk_pub_b64 = encode_wire_b64(&spk.pub_key);
        let sig_b64 = encode_wire_b64(&sig);

        let spk_record = DbE2eeKeyRecord {
            key_id: spk_id,
            pub_key_b64: spk_pub_b64.clone(),
            priv_key_b64: encode_wire_b64(&spk.priv_key),
            signature_b64: sig_b64.clone(),
            reg_id,
            ts: now_ms,
            version: 1,
        };

        let (opk_records, opk_json) =
            self.generate_opk_batch(reg_id, reg_id + 3, OPK_BATCH_SIZE, now_ms);

        let bundle_json = serde_json::json!({
            "deviceId": device_id,
            "preKey": {
                "iKey": {
                    "id": reg_id,
                    "key": ik_pub_b64,
                },
                "signature": sig_b64,
                "spKey": {
                    "id": spk_id,
                    "key": spk_pub_b64,
                },
            },
            "opKeys": opk_json,
        });

        let resp = self.ws().e2ee_submit_bundle(1, bundle_json).await?;
        if !response_has_zero_err(&resp) {
            let code = extract_response_err_code(&resp).unwrap_or(-1);
            return Err(anyhow!(
                "E2EE register_fresh_bundle rejected by server with error_code={code}"
            ));
        }

        self.inner.db.upsert_e2ee_identity(&identity_record)?;
        self.inner.db.upsert_e2ee_signed_prekey(&spk_record)?;
        self.inner.db.upsert_e2ee_prekeys_batch(&opk_records)?;

        Ok(reg_id)
    }

    async fn sync_e2ee_thread_list(&self) -> Vec<String> {
        let mut first = true;
        let mut last_id: Option<serde_json::Value> = None;
        let mut wait_uids = Vec::new();
        let mut seen_wait = HashSet::new();
        let mut all_active_uids = HashSet::new();
        let mut completed_full_sync = false;

        for _ in 0..MAX_LIST_PAGES {
            let resp = match self
                .ws()
                .e2ee_get_list_user_e2ee(first, last_id.as_ref())
                .await
            {
                Ok(v) => v,
                Err(err) => {
                    tracing::debug!(error = %err, "e2ee_get_list_user_e2ee returned no page");
                    break;
                }
            };
            if !response_has_zero_err(&resp) {
                tracing::debug!(
                    err = ?extract_response_err_code(&resp),
                    "e2ee_get_list_user_e2ee returned non-zero error; aborting list sync"
                );
                break;
            }

            let root = resp.get("data").unwrap_or(&resp);
            let mut active_uids = Vec::new();
            for field in ["threads", "uids"] {
                if let Some(arr) = root.get(field).and_then(|v| v.as_array()) {
                    for entry in arr {
                        if let Some(uid) = extract_uid_entry(entry) {
                            active_uids.push(uid);
                        }
                    }
                }
            }

            for uid in active_uids {
                all_active_uids.insert(uid.clone());
                let mut meta = self
                    .inner
                    .db
                    .get_e2ee_metadata(&uid)
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| DbE2eeMetadata {
                        uid: uid.clone(),
                        devices_json: "[]".to_string(),
                        ..Default::default()
                    });
                meta.status = 1;
                meta.waiting_ack = false;
                meta.disable_ts = 0;
                if meta.devices_json.trim().is_empty() {
                    meta.devices_json = "[]".to_string();
                }
                let _ = self.inner.db.upsert_e2ee_metadata(&meta);
            }

            if let Some(arr) = root.get("waitUids").and_then(|v| v.as_array()) {
                for entry in arr {
                    if let Some(uid) = extract_uid_entry(entry)
                        && seen_wait.insert(uid.clone())
                    {
                        wait_uids.push(uid);
                    }
                }
            }

            let has_more = json_bool_or_int(root.get("hasMore").or_else(|| root.get("more")));
            let next_last = root
                .get("lastId")
                .filter(|v| !v.is_null())
                .filter(|v| match v {
                    serde_json::Value::String(s) => !s.trim().is_empty() && s.trim() != "0",
                    serde_json::Value::Number(n) => n.as_i64().unwrap_or(0) != 0,
                    _ => false,
                })
                .cloned();

            if !has_more || next_last.is_none() || next_last == last_id {
                completed_full_sync = true;
                break;
            }
            last_id = next_last;
            first = false;
        }

        if completed_full_sync {
            let my_uid = self.my_uid();
            if let Ok(all_meta) = self.inner.db.list_e2ee_metadata() {
                for mut meta in all_meta {
                    if meta.uid != my_uid
                        && meta.status == 1
                        && !all_active_uids.contains(&meta.uid)
                    {
                        meta.status = 0;
                        meta.waiting_ack = false;
                        let _ = self.inner.db.upsert_e2ee_metadata(&meta);
                    }
                }
            }
        }

        wait_uids
    }

    /// Synchronizes the list of E2EE-enabled groups from `/api/group/getlg/e2ee` into `e2ee_group_metadata`.
    pub async fn sync_e2ee_group_list(&self) -> Result<Vec<String>> {
        let raw_gids = self.client().get_e2ee_group_ids().await?;
        let my_uid = self.my_uid();
        let now_ms = Utc::now().timestamp_millis();
        let mut active_gids = Vec::with_capacity(raw_gids.len());
        let mut seen = HashSet::new();

        for raw in raw_gids {
            let gid = clean_group_id_str(&raw);
            if gid.is_empty() || !seen.insert(gid.clone()) {
                continue;
            }
            let existing = self.inner.db.get_e2ee_group_metadata(&gid)?;
            let sender_key_ready = self.has_own_sender_key(&gid, &my_uid)
                || existing.as_ref().is_some_and(|m| m.sender_key_ready);
            self.inner
                .db
                .upsert_e2ee_group_metadata(&StoredE2eeGroupMetadata {
                    group_id: gid.clone(),
                    status: 1,
                    sender_key_ready,
                    updated_at: now_ms,
                })?;
            active_gids.push(gid);
        }

        if let Ok(all_meta) = self.inner.db.list_e2ee_group_metadata() {
            for mut meta in all_meta {
                if !seen.contains(&meta.group_id) && (meta.status == 1 || meta.sender_key_ready) {
                    meta.status = 0;
                    meta.sender_key_ready = false;
                    meta.updated_at = now_ms;
                    let _ = self.inner.db.upsert_e2ee_group_metadata(&meta);
                    let _ = self
                        .inner
                        .db
                        .delete_e2ee_sender_keys_for_group(&meta.group_id);
                }
            }
        }

        Ok(active_gids)
    }

    /// Ensures open Signal sessions exist for every `(uid, device_id)` pair missing one locally.
    pub async fn ensure_sessions_for_targets(
        &self,
        targets: &[(&str, i32)],
        msg_info_noti: i32,
        is_auto_upgrade: i32,
    ) -> Result<usize> {
        self.ensure_sessions_with_options(targets, 0, msg_info_noti, is_auto_upgrade, false)
            .await
    }

    async fn ensure_sessions_with_options(
        &self,
        targets: &[(&str, i32)],
        is_reinit: i32,
        msg_info_noti: i32,
        is_auto_upgrade: i32,
        force_fetch: bool,
    ) -> Result<usize> {
        let mut missing_queries = Vec::new();
        let mut seen = HashSet::new();

        for &(uid, dev) in targets {
            let clean_uid = uid.trim();
            if clean_uid.is_empty() {
                continue;
            }
            if dev == -1 {
                if seen.insert((clean_uid.to_string(), -1)) {
                    missing_queries.push(serde_json::json!({
                        "uid": clean_uid,
                        "deviceId": -1,
                    }));
                }
                continue;
            }
            if !force_fetch {
                let addr = Self::session_identifier(clean_uid, dev);
                if let Some(raw_rec) = self.inner.db.get_e2ee_session(&addr)?
                    && let Ok(rec) = SessionRecord::from_json_str(&raw_rec)
                    && rec.has_open_session()
                {
                    continue;
                }
            }
            if seen.insert((clean_uid.to_string(), dev)) {
                missing_queries.push(serde_json::json!({
                    "uid": clean_uid,
                    "deviceId": dev,
                }));
            }
        }

        if missing_queries.is_empty() {
            return Ok(0);
        }

        let resp = self
            .ws()
            .e2ee_get_bundle(missing_queries, is_reinit, msg_info_noti, is_auto_upgrade)
            .await?;

        self.apply_bundle_response(&resp)
    }

    fn apply_bundle_response(&self, resp: &serde_json::Value) -> Result<usize> {
        let root = resp.get("data").unwrap_or(resp);
        let (our_ik, our_reg_id) = self.load_our_identity();
        let now_ms = Utc::now().timestamp_millis();
        let mut created = 0usize;

        if let Some(keys_val) = root.get("keys") {
            match keys_val {
                serde_json::Value::Array(user_entries) => {
                    for user_entry in user_entries {
                        let uid = json_str(user_entry, "uid")
                            .or_else(|| json_str(user_entry, "userId"))
                            .unwrap_or_default();
                        if uid.is_empty() {
                            continue;
                        }
                        if let Some(dev_keys) = user_entry.get("keys").and_then(|v| v.as_array()) {
                            for dev_entry in dev_keys {
                                if self.install_device_bundle(
                                    &uid,
                                    dev_entry,
                                    &our_ik,
                                    our_reg_id,
                                    now_ms,
                                ) {
                                    created += 1;
                                }
                            }
                        } else if user_entry.get("preKey").is_some()
                            && self.install_device_bundle(
                                &uid,
                                user_entry,
                                &our_ik,
                                our_reg_id,
                                now_ms,
                            )
                        {
                            created += 1;
                        }
                    }
                }
                serde_json::Value::Object(map) => {
                    for (uid, val) in map {
                        let arr = val
                            .as_array()
                            .or_else(|| val.get("keys").and_then(|v| v.as_array()));
                        if let Some(dev_keys) = arr {
                            for dev_entry in dev_keys {
                                if self.install_device_bundle(
                                    uid,
                                    dev_entry,
                                    &our_ik,
                                    our_reg_id,
                                    now_ms,
                                ) {
                                    created += 1;
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        if let Some(err_data) = root.get("errData") {
            self.apply_bundle_err_data(err_data, now_ms);
        }

        Ok(created)
    }

    fn install_device_bundle(
        &self,
        peer_uid: &str,
        dev_entry: &serde_json::Value,
        our_ik: &EcKeyPair,
        our_reg_id: u32,
        now_ms: i64,
    ) -> bool {
        let Some(dev_id) = json_i64(dev_entry.get("deviceId")).map(|v| v as i32) else {
            return false;
        };
        let Some(prekey) = dev_entry.get("preKey") else {
            return false;
        };

        let ik_obj = prekey.get("iKey").unwrap_or(&serde_json::Value::Null);
        let spk_obj = prekey.get("spKey").unwrap_or(&serde_json::Value::Null);

        let reg_id = json_u32(ik_obj.get("id"))
            .or_else(|| json_u32(dev_entry.get("registrationId")))
            .or_else(|| json_u32(dev_entry.get("id")))
            .unwrap_or(0);
        let Some(ik_b64) = json_str(ik_obj, "key") else {
            return false;
        };
        let Some(sig_b64) = json_str(prekey, "signature") else {
            return false;
        };
        let Some(spk_id) = json_u32(spk_obj.get("id")) else {
            return false;
        };
        let Some(spk_b64) = json_str(spk_obj, "key") else {
            return false;
        };

        let Ok(ik_bytes) = decode_wire_b64(&ik_b64) else {
            return false;
        };
        let Ok(spk_bytes) = decode_wire_b64(&spk_b64) else {
            return false;
        };
        let Ok(sig_bytes) = decode_wire_b64(&sig_b64) else {
            return false;
        };
        if sig_bytes.len() != 64 {
            tracing::debug!(peer_uid, dev_id, "Skipping E2EE bundle with invalid signature length");
            return false;
        }
        let mut sig64 = [0u8; 64];
        sig64.copy_from_slice(&sig_bytes);
        if !xeddsa_verify(&ik_bytes, &spk_bytes, &sig64) {
            tracing::debug!(peer_uid, dev_id, "Skipping E2EE bundle failing XEdDSA verification");
            return false;
        }

        let opk_entry = dev_entry
            .get("opKeys")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
            .or_else(|| dev_entry.get("opKey"));

        let (pre_key_id, pre_key) = if let Some(opk) = opk_entry {
            let opk_id = json_u32(opk.get("id"));
            let opk_bytes = json_str(opk, "key").and_then(|k| decode_wire_b64(&k).ok());
            match (opk_id, opk_bytes) {
                (Some(id), Some(bytes)) => (Some(id), Some(bytes)),
                _ => (None, None),
            }
        } else {
            (None, None)
        };

        let bundle = PreKeyBundleInput {
            registration_id: reg_id,
            identity_key: ik_bytes,
            signed_pre_key_id: spk_id,
            signed_pre_key: spk_bytes,
            signed_pre_key_sig: sig_bytes,
            pre_key_id,
            pre_key,
        };

        let record = match init_initiator_session(our_ik, our_reg_id, &bundle) {
            Ok(rec) => rec,
            Err(err) => {
                tracing::debug!(peer_uid, dev_id, error = %err, "Failed to build initiator session");
                return false;
            }
        };
        let Ok(record_json) = record.to_json_string() else {
            return false;
        };

        let addr = Self::session_identifier(peer_uid, dev_id);
        {
            let lock = self.acquire_ratchet_lock(&addr);
            let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            if self
                .inner
                .db
                .upsert_e2ee_session(&addr, &record_json, now_ms)
                .is_err()
            {
                return false;
            }
        }

        self.update_metadata_device(peer_uid, dev_id, reg_id, false, now_ms);
        true
    }

    fn apply_bundle_err_data(&self, err_data: &serde_json::Value, now_ms: i64) {
        match err_data {
            serde_json::Value::Array(items) => {
                for item in items {
                    let Some(uid) = json_str(item, "uid").or_else(|| json_str(item, "userId"))
                    else {
                        continue;
                    };
                    if let Some(dev_id) = json_i64(item.get("deviceId")).map(|v| v as i32) {
                        self.mark_device_inactive(&uid, dev_id, now_ms);
                    } else if let Some(devs) = item.get("devices").and_then(|v| v.as_array()) {
                        for d in devs {
                            if let Some(dev_id) = json_i64(Some(d)).map(|v| v as i32) {
                                self.mark_device_inactive(&uid, dev_id, now_ms);
                            }
                        }
                    }
                }
            }
            serde_json::Value::Object(map) => {
                for (uid, val) in map {
                    if let Some(dev_id) = json_i64(val.get("deviceId")).map(|v| v as i32) {
                        self.mark_device_inactive(uid, dev_id, now_ms);
                    } else if let Some(devs) = val.as_array() {
                        for d in devs {
                            if let Some(dev_id) = json_i64(Some(d)).map(|v| v as i32) {
                                self.mark_device_inactive(uid, dev_id, now_ms);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Manually upgrades a 1-1 conversation with `peer_uid` to E2EE (`cmd = 541` + `543`).
    pub async fn upgrade_thread(&self, peer_uid: &str) -> Result<()> {
        let peer = peer_uid.trim();
        if peer.is_empty() {
            return Err(anyhow!("peer_uid cannot be empty for upgrade_thread"));
        }

        let _ = self
            .ensure_sessions_with_options(&[(peer, -1)], 0, 1, 0, true)
            .await?;

        let sub_devices = self.other_own_devices();
        let payload = serde_json::json!({ "subDevice": sub_devices }).to_string();
        let (our_ik, our_reg_id) = self.load_our_identity();
        let now_ms = Utc::now().timestamp_millis();

        let target_devs = self.active_devices_for_uid(peer);
        let mut entries = Vec::new();
        for dev_id in target_devs {
            let addr = Self::session_identifier(peer, dev_id);
            let encrypted = {
                let lock = self.acquire_ratchet_lock(&addr);
                let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                let Some(raw_rec) = self.inner.db.get_e2ee_session(&addr)? else {
                    continue;
                };
                let mut rec = SessionRecord::from_json_str(&raw_rec)?;
                if !rec.has_open_session() {
                    continue;
                }
                let (wire_type, cipher_b64, remote_reg_id) =
                    encrypt_message_b64(&mut rec, payload.as_bytes(), &our_ik, our_reg_id)?;
                self.inner
                    .db
                    .upsert_e2ee_session(&addr, &rec.to_json_string()?, now_ms)?;
                (wire_type, cipher_b64, remote_reg_id)
            };
            entries.push(serde_json::json!({
                "deviceId": dev_id,
                "registrationId": encrypted.2,
                "sessionKey": our_reg_id,
                "e2eeType": encrypted.0,
                "data": encrypted.1,
            }));
        }

        if entries.is_empty() {
            return Err(anyhow!("No active E2EE device sessions available for {peer}"));
        }

        let resp = self.ws().e2ee_init_session(1, peer, entries).await?;
        if !response_has_zero_err(&resp) {
            let code = extract_response_err_code(&resp).unwrap_or(-1);
            return Err(anyhow!(
                "E2EE upgrade_thread rejected by server with error_code={code}"
            ));
        }

        let mut meta = self
            .inner
            .db
            .get_e2ee_metadata(peer)?
            .unwrap_or_else(|| DbE2eeMetadata {
                uid: peer.to_string(),
                devices_json: "[]".to_string(),
                ..Default::default()
            });
        meta.status = 0;
        meta.waiting_ack = true;
        meta.e2d_err.clear();
        meta.disable_ts = 0;
        self.inner.db.upsert_e2ee_metadata(&meta)?;
        Ok(())
    }

    /// Disables 1-1 E2EE with `peer_uid` (`cmd = 580`) and marks local metadata disabled.
    pub async fn disable_thread(&self, peer_uid: &str) -> Result<()> {
        let peer = peer_uid.trim();
        if peer.is_empty() {
            return Err(anyhow!("peer_uid cannot be empty for disable_thread"));
        }

        let my_uid = self.my_uid();
        let now_ms = Utc::now().timestamp_millis();
        let other_devs = self.other_own_devices();
        let req_id = format!("{my_uid}_{now_ms}");
        let device_uids: Vec<serde_json::Value> = self
            .active_devices_for_uid(peer)
            .into_iter()
            .map(|dev| serde_json::json!(dev))
            .collect();

        let resp = self
            .ws()
            .e2ee_disable(peer, &other_devs, &req_id, 1, device_uids, true)
            .await?;
        if !response_has_zero_err(&resp) {
            let code = extract_response_err_code(&resp).unwrap_or(-1);
            return Err(anyhow!(
                "E2EE disable_thread rejected by server with error_code={code}"
            ));
        }

        let _ = self.inner.db.delete_e2ee_sessions_for_uid(peer);
        self.set_thread_disabled(peer, now_ms, "")?;
        Ok(())
    }

    /// Upgrades a group to Group E2EE (`562` compatibility check, Sender Key creation, `561` distribution).
    pub async fn upgrade_group(
        &self,
        group_id: &str,
        member_uids: &[String],
    ) -> Result<E2eeThreadStateUpdate> {
        let clean_gid = clean_group_id_str(group_id);
        if clean_gid.is_empty() {
            return Err(anyhow!("group_id cannot be empty for upgrade_group"));
        }

        let my_uid = self.my_uid();
        let mut unique_members = Vec::new();
        let mut seen = HashSet::new();
        for uid in member_uids {
            let trimmed = uid.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                unique_members.push(trimmed.to_string());
            }
        }
        if !(GROUP_E2EE_MIN_MEMBERS..=GROUP_E2EE_MAX_MEMBERS).contains(&unique_members.len()) {
            return Err(anyhow!(
                "Group E2EE requires between {GROUP_E2EE_MIN_MEMBERS} and {GROUP_E2EE_MAX_MEMBERS} members (got {})",
                unique_members.len()
            ));
        }

        let peer_uids: Vec<String> = unique_members
            .iter()
            .filter(|uid| uid.as_str() != my_uid)
            .cloned()
            .collect();

        let compat_resp = self
            .ws()
            .check_e2ee_group_compatible(&clean_gid, &unique_members, true)
            .await?;
        if !response_has_zero_err(&compat_resp) {
            let code = extract_response_err_code(&compat_resp).unwrap_or(-1);
            return Err(anyhow!(
                "E2EE group compatibility check rejected with error_code={code}"
            ));
        }

        let compat_root = compat_resp.get("data").unwrap_or(&compat_resp);
        if let Some(incompat) = compat_root.get("incompatible").and_then(|v| v.as_array())
            && !incompat.is_empty()
        {
            let bad_uids: Vec<String> = incompat.iter().filter_map(extract_uid_entry).collect();
            return Err(anyhow!(
                "Group members incompatible with Group E2EE: {}",
                if bad_uids.is_empty() {
                    format!("{} incompatible entries", incompat.len())
                } else {
                    bad_uids.join(", ")
                }
            ));
        }

        let mut compat_devices = parse_compatible_group_devices(compat_root, &peer_uids, &my_uid);
        let own_other = self.other_own_devices();
        if !my_uid.is_empty() && !own_other.is_empty() {
            compat_devices.push((my_uid.clone(), own_other));
        }
        let (_, dist) = self.load_or_create_own_sender_key(&clean_gid, false)?;

        if !compat_devices.is_empty() {
            self.distribute_sender_key_to_members(
                &clean_gid,
                &compat_devices,
                GROUP_INIT_CREATE,
                &dist,
            )
            .await?;
        }

        let now_ms = Utc::now().timestamp_millis();
        self.inner
            .db
            .upsert_e2ee_group_metadata(&StoredE2eeGroupMetadata {
                group_id: clean_gid.clone(),
                status: 1,
                sender_key_ready: true,
                updated_at: now_ms,
            })?;

        Ok(E2eeThreadStateUpdate {
            peer_uid: clean_gid,
            is_group: true,
            status: 1,
            waiting_ack: false,
            reason: "upgrade_group".to_string(),
        })
    }

    /// Downgrades / disables Group E2EE (`cmd = 582`) and clears local Sender Keys for `group_id`.
    pub async fn disable_group(
        &self,
        group_id: &str,
        reason: Option<i32>,
    ) -> Result<E2eeThreadStateUpdate> {
        let clean_gid = clean_group_id_str(group_id);
        if clean_gid.is_empty() {
            return Err(anyhow!("group_id cannot be empty for disable_group"));
        }

        let (_, our_reg_id) = self.load_our_identity();
        let resp = self
            .ws()
            .downgrade_e2ee_group(&clean_gid, i64::from(our_reg_id), reason)
            .await?;
        if !response_has_zero_err(&resp) {
            let code = extract_response_err_code(&resp).unwrap_or(-1);
            return Err(anyhow!(
                "E2EE disable_group rejected by server with error_code={code}"
            ));
        }

        let now_ms = Utc::now().timestamp_millis();
        self.clear_group_e2ee_local_state(&clean_gid, now_ms)?;

        Ok(E2eeThreadStateUpdate {
            peer_uid: clean_gid,
            is_group: true,
            status: 0,
            waiting_ack: false,
            reason: "disable_group".to_string(),
        })
    }

    /// Creates or rotates our Sender Key and distributes it via `cmd = 561` to `member_uids` and own subdevices.
    pub async fn redistribute_group_sender_key(
        &self,
        group_id: &str,
        member_uids: &[String],
        rotate: bool,
    ) -> Result<()> {
        let clean_gid = clean_group_id_str(group_id);
        if clean_gid.is_empty() {
            return Err(anyhow!(
                "group_id cannot be empty for redistribute_group_sender_key"
            ));
        }

        let my_uid = self.my_uid();
        let (_, dist) = self.load_or_create_own_sender_key(&clean_gid, rotate)?;

        let mut targets = Vec::new();
        let mut seen = HashSet::new();
        for uid in member_uids {
            let trimmed = uid.trim();
            if !trimmed.is_empty()
                && trimmed != "0"
                && trimmed != my_uid
                && seen.insert(trimmed.to_string())
            {
                targets.push((trimmed.to_string(), self.active_devices_for_uid(trimmed)));
            }
        }
        let own_other = self.other_own_devices();
        if !my_uid.is_empty() && !own_other.is_empty() {
            targets.push((my_uid.clone(), own_other));
        }

        if !targets.is_empty() {
            let init_type = if rotate {
                GROUP_INIT_REINIT
            } else {
                GROUP_INIT_RESPONSE
            };
            self.distribute_sender_key_to_members(&clean_gid, &targets, init_type, &dist)
                .await?;
        }

        let now_ms = Utc::now().timestamp_millis();
        self.inner
            .db
            .upsert_e2ee_group_metadata(&StoredE2eeGroupMetadata {
                group_id: clean_gid,
                status: 1,
                sender_key_ready: true,
                updated_at: now_ms,
            })?;
        Ok(())
    }

    /// Deletes departed members' stored Sender Keys and rotates/redistributes our Sender Key
    /// to `remaining_member_uids` (excluding `departed_uids`) and own subdevices.
    pub async fn rotate_group_sender_key_after_removal(
        &self,
        group_id: &str,
        departed_uids: &[String],
        remaining_member_uids: &[String],
    ) -> Result<()> {
        let clean_gid = clean_group_id_str(group_id);
        if clean_gid.is_empty() {
            return Err(anyhow!(
                "group_id cannot be empty for rotate_group_sender_key_after_removal"
            ));
        }

        let mut departed_set = HashSet::new();
        for uid in departed_uids {
            let trimmed = uid.trim();
            if !trimmed.is_empty() && departed_set.insert(trimmed.to_string()) {
                let _ = self
                    .inner
                    .db
                    .delete_e2ee_sender_keys_for_member(&clean_gid, trimmed)?;
            }
        }

        let filtered_remaining: Vec<String> = remaining_member_uids
            .iter()
            .map(|u| u.trim())
            .filter(|u| !u.is_empty() && *u != "0" && !departed_set.contains(*u))
            .map(str::to_string)
            .collect();

        self.redistribute_group_sender_key(&clean_gid, &filtered_remaining, true)
            .await
    }

    /// Processes incoming WebSocket E2EE control items (`543`, `544`, `545`, `547`, `548`, `549`,
    /// `550`, `580`, `581`) and acknowledges processed items via `cmd = 545, subCmd = 1`.
    pub async fn handle_control_sessions(
        &self,
        items: &[E2eeSessionControlItem],
    ) -> Result<Vec<E2eeThreadStateUpdate>> {
        let mut updates = Vec::new();
        let mut ack_infos = Vec::new();
        let now_ms = Utc::now().timestamp_millis();
        let my_uid = self.my_uid();

        for item in items {
            if item.ignore {
                if let Some(info) = build_done_process_session_info(item) {
                    ack_infos.push(info);
                }
                continue;
            }

            match self.process_control_item(item, &my_uid, now_ms).await {
                Ok(update_opt) => {
                    if let Some(update) = update_opt {
                        updates.push(update);
                    }
                    if let Some(info) = build_done_process_session_info(item) {
                        ack_infos.push(info);
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        cmd = item.cmd,
                        msg_id = %item.msg_id,
                        error = %err,
                        "Failed to process E2EE control session item; continuing batch"
                    );
                }
            }
        }

        if !ack_infos.is_empty() {
            let ws = self.ws();
            for chunk in ack_infos.chunks(ACK_DELETE_CHUNK_SIZE) {
                if let Err(err) = ws.e2ee_done_process_session(chunk.to_vec()).await {
                    tracing::debug!(error = %err, "e2ee_done_process_session failed");
                }
            }
        }

        Ok(updates)
    }

    async fn process_control_item(
        &self,
        item: &E2eeSessionControlItem,
        my_uid: &str,
        now_ms: i64,
    ) -> Result<Option<E2eeThreadStateUpdate>> {
        let peer_uid = resolve_control_peer_uid(my_uid, item);
        match item.cmd {
            543 => self.process_init_session(item, &peer_uid, now_ms).await,
            544 => self.process_ack_init_session(item, &peer_uid, now_ms),
            545 => self.process_done_session_control(item, &peer_uid),
            546 => self.process_ack_group_sessions_stale(item, now_ms).await,
            547 => self.process_delete_key_control(item, &peer_uid, now_ms).await,
            548 => self.process_notify_delete_key(item, &peer_uid, now_ms).await,
            549 => {
                self.process_request_prekeys(item, now_ms).await?;
                Ok(None)
            }
            550 => self.process_control_550(item, &peer_uid, now_ms).await,
            559 => self.process_ack_init_group_failed(item, now_ms).await,
            561 => self.process_init_session_group(item, now_ms).await,
            580 => self.process_disable_e2ee(item, &peer_uid, now_ms),
            581 if !peer_uid.is_empty() => {
                let _ = self
                    .ensure_sessions_for_targets(
                        &ALL_DEVICE_IDS
                            .into_iter()
                            .map(|d| (peer_uid.as_str(), d))
                            .collect::<Vec<_>>(),
                        0,
                        1,
                    )
                    .await;
                self.set_thread_enabled(&peer_uid, false)?;
                Ok(Some(E2eeThreadStateUpdate {
                    peer_uid,
                    is_group: false,
                    status: 1,
                    waiting_ack: false,
                    reason: "enable_e2ee".to_string(),
                }))
            }
            582 => self.process_downgrade_e2ee_group(item, now_ms),
            _ => Ok(None),
        }
    }

    async fn process_init_session(
        &self,
        item: &E2eeSessionControlItem,
        peer_uid: &str,
        now_ms: i64,
    ) -> Result<Option<E2eeThreadStateUpdate>> {
        if peer_uid.is_empty() {
            return Ok(None);
        }
        let (my_uid, our_device_id) = self.uid_and_device();
        let sender_uid = resolve_control_sender_uid(&my_uid, peer_uid, &item.uid_from);
        let sender_dev = if item.device_id >= 0 {
            item.device_id
        } else {
            DEVICE_MOBILE
        };
        let addr = Self::session_identifier(sender_uid, sender_dev);

        if item.session_type == 0 {
            let mut meta = self
                .inner
                .db
                .get_e2ee_metadata(peer_uid)?
                .unwrap_or_else(|| DbE2eeMetadata {
                    uid: peer_uid.to_string(),
                    devices_json: "[]".to_string(),
                    ..Default::default()
                });
            meta.waiting_ack = false;
            meta.e2d_err = "init_session_rejected".to_string();
            self.inner.db.upsert_e2ee_metadata(&meta)?;
            return Ok(Some(E2eeThreadStateUpdate {
                peer_uid: peer_uid.to_string(),
                is_group: false,
                status: meta.status,
                waiting_ack: false,
                reason: "init_session_rejected".to_string(),
            }));
        }

        let cipher_opt = extract_control_cipher(&item.data, our_device_id);
        let decrypted = cipher_opt
            .as_deref()
            .map(|c| self.decrypt_signal_payload_for_addr(&addr, c));

        match decrypted {
            Some(Ok(outcome)) => {
                if sender_uid != my_uid && peer_uid != my_uid {
                    self.update_metadata_device(
                        peer_uid,
                        sender_dev,
                        outcome.remote_registration_id,
                        false,
                        now_ms,
                    );
                    for sub_dev in extract_sub_devices(&outcome.plaintext) {
                        if sub_dev != sender_dev {
                            self.update_metadata_device(peer_uid, sub_dev, 0, false, now_ms);
                        }
                    }
                    self.set_thread_enabled(peer_uid, false)?;
                } else if peer_uid != my_uid {
                    self.set_thread_enabled(peer_uid, false)?;
                }

                let (our_ik, our_reg_id) = self.load_our_identity();
                let payload =
                    serde_json::json!({ "subDevice": self.other_own_devices() }).to_string();
                let ack_entries = {
                    let lock = self.acquire_ratchet_lock(&addr);
                    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(raw_rec) = self.inner.db.get_e2ee_session(&addr)?
                        && let Ok(mut rec) = SessionRecord::from_json_str(&raw_rec)
                        && rec.has_open_session()
                        && let Ok((wt, ack_b64, remote_reg)) =
                            encrypt_message_b64(&mut rec, payload.as_bytes(), &our_ik, our_reg_id)
                    {
                        let _ = self
                            .inner
                            .db
                            .upsert_e2ee_session(&addr, &rec.to_json_string()?, now_ms);
                        vec![serde_json::json!({
                            "deviceId": sender_dev,
                            "registrationId": remote_reg,
                            "sessionKey": our_reg_id,
                            "e2eeType": wt,
                            "data": ack_b64,
                        })]
                    } else {
                        Vec::new()
                    }
                };

                if !ack_entries.is_empty() {
                    let _ = self
                        .ws()
                        .e2ee_ack_init_session(1, sender_uid, ack_entries)
                        .await;
                }

                Ok(Some(E2eeThreadStateUpdate {
                    peer_uid: peer_uid.to_string(),
                    is_group: false,
                    status: 1,
                    waiting_ack: false,
                    reason: "init_session".to_string(),
                }))
            }
            Some(Err(err)) => {
                tracing::debug!(peer_uid, sender_dev, error = %err, "Failed to decrypt 543 init session");
                let mut meta = self
                    .inner
                    .db
                    .get_e2ee_metadata(peer_uid)?
                    .unwrap_or_else(|| DbE2eeMetadata {
                        uid: peer_uid.to_string(),
                        devices_json: "[]".to_string(),
                        ..Default::default()
                    });
                meta.waiting_ack = false;
                meta.e2d_err = "init_session_decrypt_failed".to_string();
                self.inner.db.upsert_e2ee_metadata(&meta)?;
                let _ = self
                    .ws()
                    .e2ee_ack_init_session(
                        0,
                        sender_uid,
                        vec![serde_json::json!({ "deviceId": sender_dev })],
                    )
                    .await;
                Ok(Some(E2eeThreadStateUpdate {
                    peer_uid: peer_uid.to_string(),
                    is_group: false,
                    status: meta.status,
                    waiting_ack: false,
                    reason: "init_session_decrypt_failed".to_string(),
                }))
            }
            None => {
                if peer_uid != my_uid {
                    self.set_thread_enabled(peer_uid, false)?;
                }
                let _ = self
                    .ws()
                    .e2ee_ack_init_session(1, sender_uid, Vec::new())
                    .await;
                Ok(Some(E2eeThreadStateUpdate {
                    peer_uid: peer_uid.to_string(),
                    is_group: false,
                    status: 1,
                    waiting_ack: false,
                    reason: "init_session".to_string(),
                }))
            }
        }
    }

    fn process_ack_init_session(
        &self,
        item: &E2eeSessionControlItem,
        peer_uid: &str,
        now_ms: i64,
    ) -> Result<Option<E2eeThreadStateUpdate>> {
        if peer_uid.is_empty() {
            return Ok(None);
        }
        if item.session_type == 0 {
            let mut meta = self
                .inner
                .db
                .get_e2ee_metadata(peer_uid)?
                .unwrap_or_else(|| DbE2eeMetadata {
                    uid: peer_uid.to_string(),
                    devices_json: "[]".to_string(),
                    ..Default::default()
                });
            meta.waiting_ack = false;
            meta.e2d_err = "ack_init_failed".to_string();
            self.inner.db.upsert_e2ee_metadata(&meta)?;
            return Ok(Some(E2eeThreadStateUpdate {
                peer_uid: peer_uid.to_string(),
                is_group: false,
                status: meta.status,
                waiting_ack: false,
                reason: "ack_init_failed".to_string(),
            }));
        }

        let (my_uid, our_device_id) = self.uid_and_device();
        let sender_uid = resolve_control_sender_uid(&my_uid, peer_uid, &item.uid_from);
        let sender_dev = if item.device_id >= 0 {
            item.device_id
        } else {
            DEVICE_MOBILE
        };
        let addr = Self::session_identifier(sender_uid, sender_dev);

        if let Some(cipher) = extract_control_cipher(&item.data, our_device_id)
            && let Ok(outcome) = self.decrypt_signal_payload_for_addr(&addr, &cipher)
            && sender_uid != my_uid
            && peer_uid != my_uid
        {
            self.update_metadata_device(
                peer_uid,
                sender_dev,
                outcome.remote_registration_id,
                false,
                now_ms,
            );
            for sub_dev in extract_sub_devices(&outcome.plaintext) {
                if sub_dev != sender_dev {
                    self.update_metadata_device(peer_uid, sub_dev, 0, false, now_ms);
                }
            }
        }

        self.set_thread_enabled(peer_uid, false)?;
        Ok(Some(E2eeThreadStateUpdate {
            peer_uid: peer_uid.to_string(),
            is_group: false,
            status: 1,
            waiting_ack: false,
            reason: "ack_init_session".to_string(),
        }))
    }

    fn process_done_session_control(
        &self,
        item: &E2eeSessionControlItem,
        peer_uid: &str,
    ) -> Result<Option<E2eeThreadStateUpdate>> {
        if peer_uid.is_empty() {
            return Ok(None);
        }
        let err_val = json_i64(item.data.get("err").or_else(|| item.raw.get("err"))).unwrap_or(0);
        let mut meta = self
            .inner
            .db
            .get_e2ee_metadata(peer_uid)?
            .unwrap_or_else(|| DbE2eeMetadata {
                uid: peer_uid.to_string(),
                devices_json: "[]".to_string(),
                ..Default::default()
            });

        if item.session_type == 0 || err_val != 0 {
            meta.waiting_ack = false;
            meta.e2d_err = format!("session_done_err_{err_val}");
            self.inner.db.upsert_e2ee_metadata(&meta)?;
            return Ok(Some(E2eeThreadStateUpdate {
                peer_uid: peer_uid.to_string(),
                is_group: false,
                status: meta.status,
                waiting_ack: false,
                reason: "session_done_error".to_string(),
            }));
        }

        meta.waiting_ack = false;
        meta.e2d_err.clear();
        if meta.status == 0 && (item.session_type == 1 || item.session_type == -1) {
            meta.status = 1;
            meta.disable_ts = 0;
        }
        self.inner.db.upsert_e2ee_metadata(&meta)?;

        Ok(Some(E2eeThreadStateUpdate {
            peer_uid: peer_uid.to_string(),
            is_group: false,
            status: meta.status,
            waiting_ack: false,
            reason: "session_done".to_string(),
        }))
    }

    async fn process_delete_key_control(
        &self,
        item: &E2eeSessionControlItem,
        peer_uid: &str,
        now_ms: i64,
    ) -> Result<Option<E2eeThreadStateUpdate>> {
        if peer_uid.is_empty() {
            return Ok(None);
        }
        let del_type = extract_delete_type(item);
        if del_type == 1 {
            let _ = self.inner.db.delete_e2ee_sessions_for_uid(peer_uid);
            self.set_thread_disabled(peer_uid, now_ms, "peer_delete_key")?;
            return Ok(Some(E2eeThreadStateUpdate {
                peer_uid: peer_uid.to_string(),
                is_group: false,
                status: -1,
                waiting_ack: false,
                reason: "peer_delete_key".to_string(),
            }));
        }

        if item.device_id >= 0 {
            self.mark_device_inactive(peer_uid, item.device_id, now_ms);
        }
        let _ = self.inner.db.delete_e2ee_sessions_for_uid(peer_uid);
        let targets = build_reinit_targets_for_uid(peer_uid, item.device_id);
        let _ = self
            .ensure_sessions_with_options(&targets, 1, 0, 0, true)
            .await;

        let status = self
            .inner
            .db
            .get_e2ee_metadata(peer_uid)?
            .map_or(1, |m| if m.status == 0 { 1 } else { m.status });
        Ok(Some(E2eeThreadStateUpdate {
            peer_uid: peer_uid.to_string(),
            is_group: false,
            status,
            waiting_ack: false,
            reason: "peer_key_rotated".to_string(),
        }))
    }

    async fn process_notify_delete_key(
        &self,
        item: &E2eeSessionControlItem,
        peer_uid: &str,
        now_ms: i64,
    ) -> Result<Option<E2eeThreadStateUpdate>> {
        if peer_uid.is_empty() {
            return Ok(None);
        }
        let del_type = extract_delete_type(item);
        if del_type == 1 {
            let _ = self.inner.db.delete_e2ee_sessions_for_uid(peer_uid);
            self.set_thread_disabled(peer_uid, now_ms, "notify_delete_key")?;
            return Ok(Some(E2eeThreadStateUpdate {
                peer_uid: peer_uid.to_string(),
                is_group: false,
                status: -1,
                waiting_ack: false,
                reason: "notify_delete_key".to_string(),
            }));
        }

        if matches!(del_type, -1 | 0 | 2 | 3) {
            if item.device_id >= 0 {
                self.mark_device_inactive(peer_uid, item.device_id, now_ms);
            }
            let _ = self.inner.db.delete_e2ee_sessions_for_uid(peer_uid);
            let targets = build_reinit_targets_for_uid(peer_uid, item.device_id);
            let _ = self
                .ensure_sessions_with_options(&targets, 1, 0, 0, true)
                .await;

            let status = self
                .inner
                .db
                .get_e2ee_metadata(peer_uid)?
                .map_or(0, |m| m.status);
            return Ok(Some(E2eeThreadStateUpdate {
                peer_uid: peer_uid.to_string(),
                is_group: false,
                status,
                waiting_ack: false,
                reason: "device_key_rotated".to_string(),
            }));
        }

        Ok(None)
    }

    async fn process_request_prekeys(
        &self,
        item: &E2eeSessionControlItem,
        now_ms: i64,
    ) -> Result<()> {
        let device_id = self.device_id();
        let (ik, reg_id) = self.load_our_identity();
        let effective_reg_id = if reg_id == 0 { 1 } else { reg_id };
        if item.session_type == 2 {
            let identity_key_id = self.identity_key_id();
            let _ = self.register_fresh_bundle(&ik, &identity_key_id).await?;
            return Ok(());
        }

        let start_id = {
            let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.next_opk_offset = cache.next_opk_offset.saturating_add(OPK_BATCH_SIZE);
            let time_jitter = ((now_ms as u64 / 1000) % 10_000) as u32 * OPK_BATCH_SIZE;
            effective_reg_id
                .saturating_add(23)
                .saturating_add(cache.next_opk_offset)
                .saturating_add(time_jitter)
        };
        let (records, opk_json) =
            self.generate_opk_batch(effective_reg_id, start_id, OPK_BATCH_SIZE, now_ms);
        self.inner.db.upsert_e2ee_prekeys_batch(&records)?;
        let _ = self
            .ws()
            .e2ee_submit_prekeys(device_id, effective_reg_id, opk_json)
            .await?;
        Ok(())
    }

    async fn process_control_550(
        &self,
        item: &E2eeSessionControlItem,
        peer_uid: &str,
        now_ms: i64,
    ) -> Result<Option<E2eeThreadStateUpdate>> {
        if peer_uid.is_empty() {
            if item.session_type == 2 {
                let (ik, _) = self.load_our_identity();
                let identity_key_id = self.identity_key_id();
                let _ = self.register_fresh_bundle(&ik, &identity_key_id).await?;
            }
            return Ok(None);
        }

        let (my_uid, our_device_id) = self.uid_and_device();
        let sender_uid = resolve_control_sender_uid(&my_uid, peer_uid, &item.uid_from);
        let sender_dev = if item.device_id >= 0 {
            item.device_id
        } else {
            DEVICE_MOBILE
        };
        let addr = Self::session_identifier(sender_uid, sender_dev);
        if let Some(cipher) = extract_control_cipher(&item.data, our_device_id)
            && looks_like_signal_wire(&cipher)
            && let Ok(outcome) = self.decrypt_signal_payload_for_addr(&addr, &cipher)
            && sender_uid != my_uid
            && peer_uid != my_uid
        {
            self.update_metadata_device(
                peer_uid,
                sender_dev,
                outcome.remote_registration_id,
                false,
                now_ms,
            );
        }

        let del_type = extract_delete_type(item);
        let status_opt = json_i64(item.data.get("status").or_else(|| item.raw.get("status")));
        let rqd_reinit = json_bool_or_int(
            item.data
                .get("rqdReinitAll")
                .or_else(|| item.raw.get("rqdReinitAll"))
                .or_else(|| item.data.get("reinit")),
        );

        if del_type == 1 || status_opt == Some(-1) {
            let _ = self.inner.db.delete_e2ee_sessions_for_uid(peer_uid);
            self.set_thread_disabled(peer_uid, now_ms, "e2ee_session_disabled")?;
            return Ok(Some(E2eeThreadStateUpdate {
                peer_uid: peer_uid.to_string(),
                is_group: false,
                status: -1,
                waiting_ack: false,
                reason: "e2ee_session_disabled".to_string(),
            }));
        }

        if rqd_reinit || matches!(del_type, 0 | 2 | 3) || item.session_type == 1 {
            if item.device_id >= 0 {
                let _ = self
                    .ensure_sessions_with_options(&[(peer_uid, item.device_id)], 1, 0, 0, true)
                    .await;
            } else {
                let targets: Vec<(&str, i32)> =
                    ALL_DEVICE_IDS.into_iter().map(|d| (peer_uid, d)).collect();
                let _ = self
                    .ensure_sessions_with_options(&targets, 1, 0, 0, true)
                    .await;
            }
            let mut meta = self
                .inner
                .db
                .get_e2ee_metadata(peer_uid)?
                .unwrap_or_else(|| DbE2eeMetadata {
                    uid: peer_uid.to_string(),
                    devices_json: "[]".to_string(),
                    ..Default::default()
                });
            meta.status = 1;
            meta.rqd_reinit_all = rqd_reinit;
            meta.waiting_ack = false;
            meta.e2d_err.clear();
            meta.disable_ts = 0;
            self.inner.db.upsert_e2ee_metadata(&meta)?;
            return Ok(Some(E2eeThreadStateUpdate {
                peer_uid: peer_uid.to_string(),
                is_group: false,
                status: 1,
                waiting_ack: false,
                reason: "e2ee_session_reinit".to_string(),
            }));
        }

        let mut meta = self
            .inner
            .db
            .get_e2ee_metadata(peer_uid)?
            .unwrap_or_else(|| DbE2eeMetadata {
                uid: peer_uid.to_string(),
                devices_json: "[]".to_string(),
                status: 1,
                ..Default::default()
            });
        if let Some(st) = status_opt {
            meta.status = st as i32;
            if meta.status == 1 {
                meta.disable_ts = 0;
                meta.e2d_err.clear();
            }
        }
        self.inner.db.upsert_e2ee_metadata(&meta)?;
        Ok(Some(E2eeThreadStateUpdate {
            peer_uid: peer_uid.to_string(),
            is_group: false,
            status: meta.status,
            waiting_ack: meta.waiting_ack,
            reason: "e2ee_control_550".to_string(),
        }))
    }

    fn process_disable_e2ee(
        &self,
        item: &E2eeSessionControlItem,
        peer_uid: &str,
        now_ms: i64,
    ) -> Result<Option<E2eeThreadStateUpdate>> {
        let resolved_peer = if !peer_uid.is_empty() {
            peer_uid.to_string()
        } else {
            json_str(&item.data, "destId")
                .or_else(|| json_str(&item.data, "uid"))
                .or_else(|| json_str(&item.raw, "destId"))
                .unwrap_or_default()
        };
        if resolved_peer.is_empty() {
            return Ok(None);
        }
        let disable_ts = if item.ts > 0 { item.ts } else { now_ms };
        let err_reason = json_str(&item.data, "err")
            .or_else(|| json_str(&item.data, "reason"))
            .unwrap_or_default();
        self.set_thread_disabled(&resolved_peer, disable_ts, &err_reason)?;
        Ok(Some(E2eeThreadStateUpdate {
            peer_uid: resolved_peer,
            is_group: false,
            status: -1,
            waiting_ack: false,
            reason: "disable_e2ee".to_string(),
        }))
    }

    async fn process_init_session_group(
        &self,
        item: &E2eeSessionControlItem,
        now_ms: i64,
    ) -> Result<Option<E2eeThreadStateUpdate>> {
        let group_id = resolve_control_group_id(item);
        if group_id.is_empty() {
            return Ok(None);
        }

        let (my_uid, our_device_id) = self.uid_and_device();
        let sender_uid = resolve_control_sender_uid(&my_uid, "", &item.uid_from);
        if sender_uid.is_empty() {
            return Ok(None);
        }
        let sender_dev = if item.device_id >= 0 {
            item.device_id
        } else {
            DEVICE_MOBILE
        };
        let addr = Self::session_identifier(sender_uid, sender_dev);

        let Some(cipher) = extract_control_cipher(&item.data, our_device_id) else {
            return Err(anyhow!("Missing encrypted SenderKeyDistributionMessage for 561"));
        };

        let event_ts = if item.ts > 0 { item.ts } else { now_ms };
        let outcome = match self.decrypt_signal_payload_for_addr(&addr, &cipher) {
            Ok(out) => out,
            Err(err) => {
                let _ = self
                    .ws()
                    .send_e2ee_group_init_failed_ack(
                        &group_id,
                        sender_uid,
                        &sender_dev.to_string(),
                        event_ts,
                        -1,
                    )
                    .await;
                return Err(err);
            }
        };

        let dist_bytes = if outcome.plaintext.first() == Some(&WIRE_TYPE_SENDER_KEY_DISTRIBUTION)
            && outcome.plaintext.get(1) == Some(&SIGNAL_VERSION_BYTE)
        {
            &outcome.plaintext[1..]
        } else {
            &outcome.plaintext
        };
        let dist = match SenderKeyDistributionMessage::decode(dist_bytes) {
            Ok(d) => d,
            Err(err) => {
                let _ = self
                    .ws()
                    .send_e2ee_group_init_failed_ack(
                        &group_id,
                        sender_uid,
                        &sender_dev.to_string(),
                        event_ts,
                        -1,
                    )
                    .await;
                return Err(err.into());
            }
        };

        {
            let lock_key = sender_key_lock_key(&group_id, sender_uid, sender_dev);
            let lock = self.acquire_ratchet_lock(&lock_key);
            let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            let allow_legacy = !(sender_uid == my_uid && sender_dev == our_device_id);
            let mut rec = match self
                .inner
                .db
                .load_e2ee_sender_key_for_device(&group_id, sender_uid, sender_dev, allow_legacy)?
            {
                Some(raw) => SenderKeyRecord::from_json_str(&raw).unwrap_or_default(),
                None => SenderKeyRecord::new(),
            };
            process_sender_key_distribution(&mut rec, &dist);
            self.inner.db.store_e2ee_sender_key_for_device(
                &group_id,
                sender_uid,
                sender_dev,
                &rec.to_json_string()?,
            )?;
        }

        if (sender_uid != my_uid || sender_dev != our_device_id)
            && matches!(item.session_type, GROUP_INIT_CREATE | GROUP_INIT_REINIT)
        {
            let (_, own_dist) = self.load_or_create_own_sender_key(&group_id, false)?;
            let target = vec![(sender_uid.to_string(), vec![sender_dev])];
            if let Err(err) = self
                .distribute_sender_key_to_members(&group_id, &target, GROUP_INIT_RESPONSE, &own_dist)
                .await
            {
                tracing::debug!(
                    group_id = %group_id,
                    sender_uid,
                    error = %err,
                    "Auto-response 561 SenderKey distribution skipped"
                );
            }
        }

        let ready = self.has_own_sender_key(&group_id, &my_uid);
        self.inner
            .db
            .upsert_e2ee_group_metadata(&StoredE2eeGroupMetadata {
                group_id: group_id.clone(),
                status: 1,
                sender_key_ready: ready,
                updated_at: now_ms,
            })?;

        Ok(Some(E2eeThreadStateUpdate {
            peer_uid: group_id,
            is_group: true,
            status: 1,
            waiting_ack: false,
            reason: "init_session_group".to_string(),
        }))
    }

    fn process_downgrade_e2ee_group(
        &self,
        item: &E2eeSessionControlItem,
        now_ms: i64,
    ) -> Result<Option<E2eeThreadStateUpdate>> {
        let group_id = resolve_control_group_id(item);
        if group_id.is_empty() {
            return Ok(None);
        }
        self.clear_group_e2ee_local_state(&group_id, now_ms)?;
        Ok(Some(E2eeThreadStateUpdate {
            peer_uid: group_id,
            is_group: true,
            status: 0,
            waiting_ack: false,
            reason: "downgrade_e2ee_group".to_string(),
        }))
    }

    async fn process_ack_group_sessions_stale(
        &self,
        item: &E2eeSessionControlItem,
        now_ms: i64,
    ) -> Result<Option<E2eeThreadStateUpdate>> {
        let group_ids = resolve_control_group_ids(item);
        if group_ids.is_empty() {
            return Ok(None);
        }
        let ts = if item.ts > 0 {
            item.ts
        } else if item.req_server_ts > 0 {
            item.req_server_ts
        } else {
            now_ms
        };
        let my_uid = self.my_uid();
        let sender_uid = item.uid_from.trim();
        let sender_dev = if item.device_id >= 0 {
            item.device_id
        } else {
            DEVICE_MOBILE
        };

        for gid in &group_ids {
            self.inner
                .db
                .upsert_e2ee_group_metadata(&StoredE2eeGroupMetadata {
                    group_id: gid.clone(),
                    status: 1,
                    sender_key_ready: false,
                    updated_at: now_ms,
                })?;

            if !sender_uid.is_empty() && sender_uid != "0" && sender_uid != my_uid {
                let (_, own_dist) = self.load_or_create_own_sender_key(gid, false)?;
                let target = vec![(sender_uid.to_string(), vec![sender_dev])];
                if let Err(err) = self
                    .distribute_sender_key_to_members(gid, &target, GROUP_INIT_RESPONSE, &own_dist)
                    .await
                {
                    tracing::debug!(
                        group_id = %gid,
                        sender_uid,
                        error = %err,
                        "Stale 546 SenderKey response skipped"
                    );
                }
            }
        }

        if let Err(err) = self
            .ws()
            .send_e2ee_group_sessions_stale_ack(&group_ids, ts)
            .await
        {
            tracing::debug!(error = %err, "send_e2ee_group_sessions_stale_ack failed");
        }

        Ok(Some(E2eeThreadStateUpdate {
            peer_uid: group_ids[0].clone(),
            is_group: true,
            status: 1,
            waiting_ack: true,
            reason: "group_sessions_stale".to_string(),
        }))
    }

    async fn process_ack_init_group_failed(
        &self,
        item: &E2eeSessionControlItem,
        now_ms: i64,
    ) -> Result<Option<E2eeThreadStateUpdate>> {
        let group_id = resolve_control_group_id(item);
        let (my_uid, our_device_id) = self.uid_and_device();
        let sender_uid = item.uid_from.trim();
        let err_code = json_i64(item.data.get("err").or_else(|| item.raw.get("err"))).unwrap_or(0);
        let sender_dev = if item.device_id >= 0 {
            item.device_id
        } else {
            DEVICE_MOBILE
        };
        if group_id.is_empty()
            || sender_uid.is_empty()
            || sender_uid == "0"
            || (sender_uid == my_uid && sender_dev == our_device_id)
            || err_code == 0
        {
            return Ok(None);
        }

        let mut session_targets = vec![(sender_uid, sender_dev)];
        let own_other = self.other_own_devices();
        if sender_uid != my_uid {
            for &dev in &own_other {
                session_targets.push((my_uid.as_str(), dev));
            }
        }
        let _ = self
            .ensure_sessions_with_options(&session_targets, 1, 0, 0, true)
            .await;
        if self.has_own_sender_key(&group_id, &my_uid) {
            let (_, own_dist) = self.load_or_create_own_sender_key(&group_id, false)?;
            let mut target = vec![(sender_uid.to_string(), vec![sender_dev])];
            if sender_uid != my_uid && !own_other.is_empty() {
                target.push((my_uid.clone(), own_other));
            }
            let _ = self
                .distribute_sender_key_to_members(
                    &group_id,
                    &target,
                    GROUP_INIT_REINIT,
                    &own_dist,
                )
                .await;
            let _ = self
                .inner
                .db
                .upsert_e2ee_group_metadata(&StoredE2eeGroupMetadata {
                    group_id: group_id.clone(),
                    status: 1,
                    sender_key_ready: true,
                    updated_at: now_ms,
                });
        }
        Ok(None)
    }

    /// Decrypts incoming 1-1 or group E2EE WebSocket/offline messages into normalized [`DbMessage`] rows,
    /// caches plaintext in `e2ee_deciphered`, persists safe placeholders on failure without
    /// leaking plaintext, and dispatches delivery ACKs (`err: -1` / `errC: -1` on failure).
    pub async fn decrypt_incoming_items(
        &self,
        cmd: u16,
        items: &[serde_json::Value],
    ) -> Vec<DbMessage> {
        if matches!(cmd, 552 | 514) {
            return self
                .decrypt_incoming_group_items(cmd, items, cmd == 514)
                .await;
        }
        let mut out = Vec::with_capacity(items.len());
        let mut ok_acks = Vec::new();
        let mut failed_acks = Vec::new();
        let now_ms = Utc::now().timestamp_millis();
        let (my_uid, our_device_id) = self.uid_and_device();

        for item in items {
            let raw_uid_from = json_str(item, "uidFrom").unwrap_or_default();
            let raw_id_to = json_str(item, "idTo").unwrap_or_default();
            let msg_id = json_str(item, "msgId").unwrap_or_default();
            let cli_msg_id = json_str(item, "cliMsgId")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| msg_id.clone());
            let real_msg_id = json_str(item, "realMsgId")
                .or_else(|| json_str(item, "rGmi"))
                .or_else(|| json_str(item, "realGlobalMsgId"))
                .filter(|s| !s.trim().is_empty())
                .or_else(|| (!msg_id.is_empty()).then(|| msg_id.clone()));
            let msg_type = json_str(item, "msgType").unwrap_or_else(|| "webchat".to_string());
            let d_name = json_str(item, "dName").unwrap_or_default();
            let ts = crate::state::normalize_epoch_ms(json_i64(item.get("ts")).unwrap_or(now_ms));
            let ttl = json_i64(item.get("ttl")).unwrap_or(0);
            let st = json_i64(item.get("st")).unwrap_or(0) as i32;
            let at = json_i64(item.get("at")).unwrap_or(0) as i32;

            let params_ext = parse_json_field(item.get("paramsExt"));
            let platform_type = json_i64(
                params_ext
                    .as_ref()
                    .and_then(|p| p.get("platformType"))
                    .or_else(|| item.get("platformType"))
                    .or_else(|| item.get("deviceId")),
            )
            .unwrap_or(-1) as i32;

            let is_self = raw_uid_from == "0" || (!my_uid.is_empty() && raw_uid_from == my_uid);
            if is_self && platform_type == our_device_id {
                continue;
            }
            let sender_uid = if raw_uid_from == "0" || raw_uid_from.is_empty() {
                my_uid.clone()
            } else {
                raw_uid_from.clone()
            };
            let dest_uid = if raw_id_to == "0" || raw_id_to.is_empty() {
                my_uid.clone()
            } else {
                raw_id_to.clone()
            };
            let thread_id = if is_self {
                dest_uid.clone()
            } else {
                sender_uid.clone()
            };

            let sender_dev = if platform_type >= 0 {
                platform_type
            } else {
                DEVICE_MOBILE
            };
            let from_device_id = json_str(item, "fDI")
                .or_else(|| json_str(item, "fromDeviceId"))
                .filter(|s| !s.trim().is_empty())
                .or_else(|| Some(sender_dev.to_string()));
            let cache_key = format!("{cli_msg_id}_{sender_uid}_{sender_dev}");
            let sender_name = self.resolve_sender_name(is_self, &sender_uid, &d_name);

            if let Ok(Some(cached_raw)) = self.inner.db.get_e2ee_deciphered(&cache_key)
                && let Ok(cached) = serde_json::from_str::<CachedDecipheredPayload>(&cached_raw)
            {
                let is_recalled = cached.msg_type == "chat.undo";
                let (out_msg_id, out_cli_id) = if is_recalled {
                    let t_gmi = if cached.target_msg_id.is_empty() && cached.target_cli_msg_id.is_empty() {
                        msg_id.clone()
                    } else {
                        cached.target_msg_id.clone()
                    };
                    let t_cmi = if cached.target_msg_id.is_empty() && cached.target_cli_msg_id.is_empty() {
                        cli_msg_id.clone()
                    } else {
                        cached.target_cli_msg_id.clone()
                    };
                    let _ = self.inner.db.mark_recalled(
                        &thread_id,
                        thread_type::USER,
                        &t_gmi,
                        &t_cmi,
                    );
                    (t_gmi, t_cmi)
                } else {
                    (msg_id.clone(), cli_msg_id.clone())
                };
                let dbm = DbMessage {
                    id: 0,
                    msg_id: out_msg_id,
                    cli_msg_id: out_cli_id,
                    thread_id,
                    thread_type: thread_type::USER,
                    uid_from: sender_uid.clone(),
                    sender_name,
                    msg_type: cached.msg_type.clone(),
                    content_text: cached.content_text,
                    content_json: cached.content_json,
                    quote: cached.quote,
                    reactions: Vec::new(),
                    ts,
                    is_self,
                    is_recalled,
                    is_deleted: false,
                    delivery_state: if is_self {
                        delivery_state::SENT
                    } else {
                        delivery_state::DELIVERED
                    },
                    raw_cmd: i32::from(cmd),
                    raw_st: st,
                    raw_at: i64::from(at),
                    extra_json: cached.extra_json,
                    ttl,
                    is_starred: false,
                };
                out.push(dbm);
                if !is_self {
                    ok_acks.push(E2eeDeliveredItem {
                        cli_msg_id,
                        global_msg_id: msg_id,
                        sender_id: sender_uid,
                        dest_id: dest_uid,
                        msg_type: Some(msg_type),
                        st,
                        at,
                        cmd: i32::from(cmd),
                        ts,
                        from_device_id,
                        real_global_msg_id: real_msg_id,
                        err: Some(0),
                        err_c: Some(0),
                        retry: None,
                    });
                }
                continue;
            }

            let addr = Self::session_identifier(&sender_uid, sender_dev);
            match self.decrypt_item_fields(&addr, &msg_type, item, params_ext.as_ref()) {
                Ok((mut content_text, mut content_json, mut quote, extra_json)) => {
                    let is_recalled = msg_type == "chat.undo";
                    let (out_msg_id, out_cli_id) = if is_recalled {
                        let parsed_content = serde_json::from_str::<serde_json::Value>(&content_json)
                            .unwrap_or(serde_json::Value::Null);
                        let (t_gmi, t_cmi) = extract_undo_target_ids(&parsed_content, &msg_id, &cli_msg_id);
                        let _ = self.inner.db.mark_recalled(
                            &thread_id,
                            thread_type::USER,
                            &t_gmi,
                            &t_cmi,
                        );
                        content_text = SAFE_UNDO_PLACEHOLDER_TEXT.to_string();
                        content_json = serde_json::json!({
                            "deleteMsg": 1,
                            "globalMsgId": t_gmi,
                            "cliMsgId": t_cmi,
                        })
                        .to_string();
                        quote = None;
                        (t_gmi, t_cmi)
                    } else {
                        (msg_id.clone(), cli_msg_id.clone())
                    };

                    let cached_payload = CachedDecipheredPayload {
                        msg_type: msg_type.clone(),
                        content_text: content_text.clone(),
                        content_json: content_json.clone(),
                        quote: quote.clone(),
                        extra_json: extra_json.clone(),
                        target_msg_id: if is_recalled {
                            out_msg_id.clone()
                        } else {
                            String::new()
                        },
                        target_cli_msg_id: if is_recalled {
                            out_cli_id.clone()
                        } else {
                            String::new()
                        },
                    };
                    if let Ok(serialized) = serde_json::to_string(&cached_payload) {
                        let _ = self
                            .inner
                            .db
                            .upsert_e2ee_deciphered(&cache_key, &serialized, now_ms);
                    }

                    out.push(DbMessage {
                        id: 0,
                        msg_id: out_msg_id,
                        cli_msg_id: out_cli_id,
                        thread_id,
                        thread_type: thread_type::USER,
                        uid_from: sender_uid.clone(),
                        sender_name,
                        msg_type: msg_type.clone(),
                        content_text,
                        content_json,
                        quote,
                        reactions: Vec::new(),
                        ts,
                        is_self,
                        is_recalled,
                        is_deleted: false,
                        delivery_state: if is_self {
                            delivery_state::SENT
                        } else {
                            delivery_state::DELIVERED
                        },
                        raw_cmd: i32::from(cmd),
                        raw_st: st,
                        raw_at: i64::from(at),
                        extra_json,
                        ttl,
                        is_starred: false,
                    });

                    if !is_self {
                        ok_acks.push(E2eeDeliveredItem {
                            cli_msg_id,
                            global_msg_id: msg_id,
                            sender_id: sender_uid,
                            dest_id: dest_uid,
                            msg_type: Some(msg_type),
                            st,
                            at,
                            cmd: i32::from(cmd),
                            ts,
                            from_device_id,
                            real_global_msg_id: real_msg_id,
                            err: Some(0),
                            err_c: Some(0),
                            retry: None,
                        });
                    }
                }
                Err(err) => {
                    tracing::debug!(
                        cli_msg_id = %cli_msg_id,
                        sender_uid = %sender_uid,
                        sender_dev,
                        error = %err,
                        "E2EE incoming message decryption failed; returning safe placeholder and requesting resend"
                    );
                    let placeholder = DbMessage {
                        id: 0,
                        msg_id: msg_id.clone(),
                        cli_msg_id: cli_msg_id.clone(),
                        thread_id,
                        thread_type: thread_type::USER,
                        uid_from: sender_uid.clone(),
                        sender_name,
                        msg_type: "chat.e2ee".to_string(),
                        content_text: SAFE_E2EE_PLACEHOLDER_TEXT.to_string(),
                        content_json: "{}".to_string(),
                        quote: None,
                        reactions: Vec::new(),
                        ts,
                        is_self,
                        is_recalled: false,
                        is_deleted: false,
                        delivery_state: if is_self {
                            delivery_state::SENT
                        } else {
                            delivery_state::DELIVERED
                        },
                        raw_cmd: i32::from(cmd),
                        raw_st: st,
                        raw_at: i64::from(at),
                        extra_json: serde_json::json!({
                            "e2ee": true,
                            "decryptFailed": true,
                        })
                        .to_string(),
                        ttl,
                        is_starred: false,
                    };
                    out.push(placeholder);

                    if !is_self {
                        failed_acks.push(E2eeDeliveredItem {
                            cli_msg_id,
                            global_msg_id: msg_id,
                            sender_id: sender_uid,
                            dest_id: dest_uid,
                            msg_type: Some(msg_type),
                            st,
                            at,
                            cmd: i32::from(cmd),
                            ts,
                            from_device_id: Some(our_device_id.to_string()),
                            real_global_msg_id: real_msg_id,
                            err: Some(-1),
                            err_c: Some(-1),
                            retry: json_i64(item.get("retry")).or(Some(1)),
                        });
                    }
                }
            }
        }

        let client = self.client();
        if !ok_acks.is_empty()
            && let Err(err) = client.send_e2ee_delivered(false, &ok_acks).await
        {
            tracing::debug!(error = %err, "send_e2ee_delivered failed");
        }
        if !failed_acks.is_empty()
            && let Err(err) = client.send_e2ee_delivered(false, &failed_acks).await
        {
            tracing::debug!(error = %err, "send_failed_e2ee_delivered failed");
        }

        out
    }

    /// Decrypts incoming Group E2EE (`cmd = 552` / `514`) messages using persisted Sender Keys.
    pub async fn decrypt_incoming_group_items(
        &self,
        cmd: u16,
        items: &[serde_json::Value],
        _is_offline: bool,
    ) -> Vec<DbMessage> {
        let mut out = Vec::with_capacity(items.len());
        let mut ok_acks = Vec::new();
        let mut failed_acks = Vec::new();
        let now_ms = Utc::now().timestamp_millis();
        let (my_uid, our_device_id) = self.uid_and_device();

        for item in items {
            let group_id = extract_incoming_group_id(item);
            if group_id.is_empty() {
                continue;
            }
            let raw_uid_from = json_str(item, "uidFrom").unwrap_or_default();
            let msg_id = json_str(item, "msgId").unwrap_or_default();
            let cli_msg_id = json_str(item, "cliMsgId")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| msg_id.clone());
            let real_msg_id = json_str(item, "realMsgId")
                .or_else(|| json_str(item, "rGmi"))
                .or_else(|| json_str(item, "realGlobalMsgId"))
                .filter(|s| !s.trim().is_empty())
                .or_else(|| (!msg_id.is_empty()).then(|| msg_id.clone()));
            let msg_type = json_str(item, "msgType").unwrap_or_else(|| "webchat".to_string());
            let d_name = json_str(item, "dName").unwrap_or_default();
            let ts = crate::state::normalize_epoch_ms(json_i64(item.get("ts")).unwrap_or(now_ms));
            let ttl = json_i64(item.get("ttl")).unwrap_or(0);
            let st = json_i64(item.get("st")).unwrap_or(0) as i32;
            let at = json_i64(item.get("at")).unwrap_or(0) as i32;

            let params_ext = parse_json_field(item.get("paramsExt"));
            let platform_type = json_i64(
                params_ext
                    .as_ref()
                    .and_then(|p| p.get("platformType"))
                    .or_else(|| item.get("platformType"))
                    .or_else(|| item.get("deviceId")),
            )
            .unwrap_or(-1) as i32;

            let is_self = raw_uid_from == "0" || (!my_uid.is_empty() && raw_uid_from == my_uid);
            if is_self && platform_type == our_device_id {
                continue;
            }
            let sender_uid = if raw_uid_from == "0" || raw_uid_from.is_empty() {
                my_uid.clone()
            } else {
                raw_uid_from.clone()
            };
            let sender_dev = if platform_type >= 0 {
                platform_type
            } else {
                DEVICE_MOBILE
            };
            let from_device_id = json_str(item, "fDI")
                .or_else(|| json_str(item, "fromDeviceId"))
                .filter(|s| !s.trim().is_empty())
                .or_else(|| Some(sender_dev.to_string()));
            let cache_key = format!("g_{group_id}_{cli_msg_id}_{sender_uid}_{sender_dev}");
            let sender_name = self.resolve_sender_name(is_self, &sender_uid, &d_name);

            if let Ok(Some(cached_raw)) = self.inner.db.get_e2ee_deciphered(&cache_key)
                && let Ok(cached) = serde_json::from_str::<CachedDecipheredPayload>(&cached_raw)
            {
                let is_recalled = cached.msg_type == "chat.undo";
                let (out_msg_id, out_cli_id) = if is_recalled {
                    let t_gmi =
                        if cached.target_msg_id.is_empty() && cached.target_cli_msg_id.is_empty() {
                            msg_id.clone()
                        } else {
                            cached.target_msg_id.clone()
                        };
                    let t_cmi =
                        if cached.target_msg_id.is_empty() && cached.target_cli_msg_id.is_empty() {
                            cli_msg_id.clone()
                        } else {
                            cached.target_cli_msg_id.clone()
                        };
                    let _ = self.inner.db.mark_recalled(
                        &group_id,
                        thread_type::GROUP,
                        &t_gmi,
                        &t_cmi,
                    );
                    (t_gmi, t_cmi)
                } else {
                    (msg_id.clone(), cli_msg_id.clone())
                };
                out.push(DbMessage {
                    id: 0,
                    msg_id: out_msg_id,
                    cli_msg_id: out_cli_id,
                    thread_id: group_id.clone(),
                    thread_type: thread_type::GROUP,
                    uid_from: sender_uid.clone(),
                    sender_name,
                    msg_type: cached.msg_type.clone(),
                    content_text: cached.content_text,
                    content_json: cached.content_json,
                    quote: cached.quote,
                    reactions: Vec::new(),
                    ts,
                    is_self,
                    is_recalled,
                    is_deleted: false,
                    delivery_state: if is_self {
                        delivery_state::SENT
                    } else {
                        delivery_state::DELIVERED
                    },
                    raw_cmd: i32::from(cmd),
                    raw_st: st,
                    raw_at: i64::from(at),
                    extra_json: cached.extra_json,
                    ttl,
                    is_starred: false,
                });
                if !is_self {
                    ok_acks.push(build_group_ack_json(
                        &cli_msg_id,
                        &msg_id,
                        &sender_uid,
                        &group_id,
                        &msg_type,
                        st,
                        at,
                        cmd,
                        ts,
                        from_device_id.as_deref(),
                        real_msg_id.as_deref(),
                        0,
                        None,
                    ));
                }
                continue;
            }

            let target = DecryptTarget::Group {
                group_id: &group_id,
                sender_uid: &sender_uid,
                sender_dev,
            };
            match self.decrypt_item_fields_for_target(&target, &msg_type, item, params_ext.as_ref())
            {
                Ok((mut content_text, mut content_json, mut quote, extra_json)) => {
                    let is_recalled = msg_type == "chat.undo";
                    let (out_msg_id, out_cli_id) = if is_recalled {
                        let parsed_content = serde_json::from_str::<serde_json::Value>(&content_json)
                            .unwrap_or(serde_json::Value::Null);
                        let (t_gmi, t_cmi) =
                            extract_undo_target_ids(&parsed_content, &msg_id, &cli_msg_id);
                        let _ = self.inner.db.mark_recalled(
                            &group_id,
                            thread_type::GROUP,
                            &t_gmi,
                            &t_cmi,
                        );
                        content_text = SAFE_UNDO_PLACEHOLDER_TEXT.to_string();
                        content_json = serde_json::json!({
                            "deleteMsg": 1,
                            "globalMsgId": t_gmi,
                            "cliMsgId": t_cmi,
                        })
                        .to_string();
                        quote = None;
                        (t_gmi, t_cmi)
                    } else {
                        (msg_id.clone(), cli_msg_id.clone())
                    };

                    let cached_payload = CachedDecipheredPayload {
                        msg_type: msg_type.clone(),
                        content_text: content_text.clone(),
                        content_json: content_json.clone(),
                        quote: quote.clone(),
                        extra_json: extra_json.clone(),
                        target_msg_id: if is_recalled {
                            out_msg_id.clone()
                        } else {
                            String::new()
                        },
                        target_cli_msg_id: if is_recalled {
                            out_cli_id.clone()
                        } else {
                            String::new()
                        },
                    };
                    if let Ok(serialized) = serde_json::to_string(&cached_payload) {
                        let _ = self
                            .inner
                            .db
                            .upsert_e2ee_deciphered(&cache_key, &serialized, now_ms);
                    }

                    out.push(DbMessage {
                        id: 0,
                        msg_id: out_msg_id,
                        cli_msg_id: out_cli_id,
                        thread_id: group_id.clone(),
                        thread_type: thread_type::GROUP,
                        uid_from: sender_uid.clone(),
                        sender_name,
                        msg_type: msg_type.clone(),
                        content_text,
                        content_json,
                        quote,
                        reactions: Vec::new(),
                        ts,
                        is_self,
                        is_recalled,
                        is_deleted: false,
                        delivery_state: if is_self {
                            delivery_state::SENT
                        } else {
                            delivery_state::DELIVERED
                        },
                        raw_cmd: i32::from(cmd),
                        raw_st: st,
                        raw_at: i64::from(at),
                        extra_json,
                        ttl,
                        is_starred: false,
                    });

                    if !is_self {
                        ok_acks.push(build_group_ack_json(
                            &cli_msg_id,
                            &msg_id,
                            &sender_uid,
                            &group_id,
                            &msg_type,
                            st,
                            at,
                            cmd,
                            ts,
                            from_device_id.as_deref(),
                            real_msg_id.as_deref(),
                            0,
                            None,
                        ));
                    }
                }
                Err(err) => {
                    tracing::debug!(
                        cli_msg_id = %cli_msg_id,
                        group_id = %group_id,
                        sender_uid = %sender_uid,
                        error = %err,
                        "Group E2EE incoming message decryption failed; returning safe placeholder"
                    );
                    let placeholder = DbMessage {
                        id: 0,
                        msg_id: msg_id.clone(),
                        cli_msg_id: cli_msg_id.clone(),
                        thread_id: group_id.clone(),
                        thread_type: thread_type::GROUP,
                        uid_from: sender_uid.clone(),
                        sender_name,
                        msg_type: "chat.e2ee".to_string(),
                        content_text: SAFE_E2EE_PLACEHOLDER_TEXT.to_string(),
                        content_json: "{}".to_string(),
                        quote: None,
                        reactions: Vec::new(),
                        ts,
                        is_self,
                        is_recalled: false,
                        is_deleted: false,
                        delivery_state: if is_self {
                            delivery_state::SENT
                        } else {
                            delivery_state::DELIVERED
                        },
                        raw_cmd: i32::from(cmd),
                        raw_st: st,
                        raw_at: i64::from(at),
                        extra_json: serde_json::json!({
                            "e2ee": true,
                            "decryptFailed": true,
                        })
                        .to_string(),
                        ttl,
                        is_starred: false,
                    };
                    out.push(placeholder);

                    if !is_self {
                        let our_dev_str = our_device_id.to_string();
                        failed_acks.push(build_group_ack_json(
                            &cli_msg_id,
                            &msg_id,
                            &sender_uid,
                            &group_id,
                            &msg_type,
                            st,
                            at,
                            cmd,
                            ts,
                            Some(&our_dev_str),
                            real_msg_id.as_deref(),
                            -1,
                            json_i64(item.get("retry")).or(Some(1)),
                        ));
                    }
                }
            }
        }

        let client = self.client();
        if !ok_acks.is_empty()
            && let Err(err) = client.send_e2ee_group_delivered(&ok_acks).await
        {
            tracing::debug!(error = %err, "send_e2ee_group_delivered failed");
        }
        if !failed_acks.is_empty()
            && let Err(err) = client.send_e2ee_group_delivered(&failed_acks).await
        {
            tracing::debug!(error = %err, "send_failed_e2ee_group_delivered failed");
        }

        out
    }

    fn decrypt_item_fields(
        &self,
        addr: &str,
        msg_type: &str,
        item: &serde_json::Value,
        params_ext: Option<&serde_json::Value>,
    ) -> Result<(String, String, Option<DbQuote>, String)> {
        let target = DecryptTarget::Pairwise { addr };
        self.decrypt_item_fields_for_target(&target, msg_type, item, params_ext)
    }

    fn decrypt_item_fields_for_target(
        &self,
        target: &DecryptTarget<'_>,
        msg_type: &str,
        item: &serde_json::Value,
        params_ext: Option<&serde_json::Value>,
    ) -> Result<(String, String, Option<DbQuote>, String)> {
        let mut memo = HashMap::new();
        let raw_content = item.get("content").cloned().unwrap_or(serde_json::Value::Null);
        let decrypted_content =
            self.decrypt_content_value_for_target(target, msg_type, raw_content, &mut memo)?;
        let content_json = decrypted_content.to_string();
        let content_text = build_decrypted_preview(msg_type, &decrypted_content);
        let quote = self.decrypt_quote_field_for_target(target, item.get("quote"), &mut memo)?;
        let extra_json = build_e2ee_extra_json(item, params_ext);
        Ok((content_text, content_json, quote, extra_json))
    }

    fn decrypt_content_value_for_target(
        &self,
        target: &DecryptTarget<'_>,
        msg_type: &str,
        value: serde_json::Value,
        memo: &mut HashMap<String, String>,
    ) -> Result<serde_json::Value> {
        if msg_type == "chat.e2ee" {
            return Err(anyhow!("Incoming chat.e2ee requires safe placeholder"));
        }
        let is_group = target.is_group();
        match value {
            serde_json::Value::String(s) => {
                if looks_like_wire_for_mode(&s, is_group) {
                    let pt = self.decrypt_utf8_memo_for_target(target, &s, memo)?;
                    if msg_type != "webchat"
                        && msg_type != "chat.text"
                        && msg_type != "chat.mention"
                        && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&pt)
                        && parsed.is_object()
                    {
                        return self.decrypt_content_object_inner(target, parsed, memo, true);
                    }
                    return Ok(serde_json::Value::String(pt));
                }
                if msg_type != "webchat"
                    && msg_type != "chat.text"
                    && msg_type != "chat.mention"
                    && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&s)
                    && parsed.is_object()
                {
                    return self.decrypt_content_object_inner(target, parsed, memo, true);
                }
                Err(anyhow!(
                    "E2EE {msg_type} payload is not valid Signal wire or structured object"
                ))
            }
            serde_json::Value::Object(_) => {
                self.decrypt_content_object_inner(target, value, memo, true)
            }
            other => Ok(other),
        }
    }

    #[cfg(test)]
    fn decrypt_content_object(
        &self,
        addr: &str,
        value: serde_json::Value,
        memo: &mut HashMap<String, String>,
    ) -> Result<serde_json::Value> {
        let target = DecryptTarget::Pairwise { addr };
        self.decrypt_content_object_inner(&target, value, memo, true)
    }

    fn decrypt_content_object_inner(
        &self,
        target: &DecryptTarget<'_>,
        mut value: serde_json::Value,
        memo: &mut HashMap<String, String>,
        normalize: bool,
    ) -> Result<serde_json::Value> {
        let Some(map) = value.as_object_mut() else {
            return Ok(value);
        };
        let is_group = target.is_group();

        for &field in E2EE_TEXT_FIELDS {
            if let Some(serde_json::Value::String(s)) = map.get(field) {
                let mut text = if looks_like_wire_for_mode(s, is_group) {
                    self.decrypt_utf8_memo_for_target(target, s, memo)?
                } else {
                    s.clone()
                };
                if field == "fileName" {
                    text = decode_percent_utf8(&text);
                }
                map.insert(field.to_string(), serde_json::Value::String(text));
            }
        }

        for &url_field in E2EE_URL_FIELDS {
            if let Some(serde_json::Value::String(raw_url)) = map.get(url_field) {
                let decrypted_full = if looks_like_wire_for_mode(raw_url, is_group) {
                    self.decrypt_utf8_memo_for_target(target, raw_url, memo)?
                } else {
                    raw_url.clone()
                };
                let with_session = self
                    .decrypt_url_e2esession_for_target(target, &decrypted_full, memo)?
                    .unwrap_or(decrypted_full);
                let normalized = decode_url_display_segments(&with_session);
                map.insert(url_field.to_string(), serde_json::Value::String(normalized));
            }
        }

        if let Some(serde_json::Value::String(title_s)) = map.get("title")
            && (map.contains_key("fileUrl") || map.contains_key("fileName") || map.contains_key("extension"))
        {
            let decoded_title = decode_percent_utf8(title_s);
            map.insert("title".to_string(), serde_json::Value::String(decoded_title));
        }

        if let Some(params_val) = map.get("params").cloned() {
            let decrypted_params = self.decrypt_params_field_for_target(target, params_val, memo)?;
            map.insert("params".to_string(), decrypted_params);
        }

        if let Some(media_val) = map.get("media").cloned() {
            let decrypted_media = self.decrypt_params_field_for_target(target, media_val, memo)?;
            map.insert("media".to_string(), decrypted_media);
        }

        if normalize {
            normalize_decrypted_content_map(map);
        }

        Ok(value)
    }

    fn decrypt_params_field_for_target(
        &self,
        target: &DecryptTarget<'_>,
        params_val: serde_json::Value,
        memo: &mut HashMap<String, String>,
    ) -> Result<serde_json::Value> {
        let is_group = target.is_group();
        match params_val {
            serde_json::Value::String(raw) => {
                let candidate = if looks_like_wire_for_mode(&raw, is_group) {
                    self.decrypt_utf8_memo_for_target(target, &raw, memo)?
                } else {
                    raw
                };
                if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&candidate)
                    && parsed.is_object()
                {
                    let dec_obj = self.decrypt_content_object_inner(target, parsed, memo, false)?;
                    return Ok(serde_json::Value::String(dec_obj.to_string()));
                }
                Ok(serde_json::Value::String(candidate))
            }
            serde_json::Value::Object(_) => {
                let dec_obj = self.decrypt_content_object_inner(target, params_val, memo, false)?;
                Ok(serde_json::Value::String(dec_obj.to_string()))
            }
            other => Ok(other),
        }
    }

    fn decrypt_url_e2esession_for_target(
        &self,
        target: &DecryptTarget<'_>,
        url_str: &str,
        memo: &mut HashMap<String, String>,
    ) -> Result<Option<String>> {
        let Some((session_val, version)) = extract_e2esession_params(url_str) else {
            return Ok(None);
        };
        let is_group = target.is_group();
        let wire_candidate = if looks_like_wire_for_mode(&session_val, is_group) {
            session_val
        } else {
            let decoded = decode_percent_utf8(&session_val);
            if looks_like_wire_for_mode(&decoded, is_group) {
                decoded
            } else {
                return Ok(None);
            }
        };
        let plain_session = self.decrypt_utf8_memo_for_target(target, &wire_candidate, memo)?;
        Ok(Some(attach_e2esession_to_url(
            url_str,
            &plain_session,
            version,
        )))
    }

    fn decrypt_quote_field_for_target(
        &self,
        target: &DecryptTarget<'_>,
        quote_val: Option<&serde_json::Value>,
        memo: &mut HashMap<String, String>,
    ) -> Result<Option<DbQuote>> {
        let Some(raw_q) = quote_val.filter(|v| !v.is_null()) else {
            return Ok(None);
        };
        let parsed_val = match raw_q {
            serde_json::Value::String(s) => serde_json::from_str::<serde_json::Value>(s)
                .unwrap_or_else(|_| raw_q.clone()),
            other => other.clone(),
        };
        let Ok(mut qi) = serde_json::from_value::<QuoteInfo>(parsed_val) else {
            return Ok(None);
        };
        let is_group = target.is_group();
        if looks_like_wire_for_mode(&qi.msg, is_group) {
            qi.msg = self.decrypt_utf8_memo_for_target(target, &qi.msg, memo)?;
        }
        if !qi.attach.trim().is_empty() {
            if looks_like_wire_for_mode(&qi.attach, is_group) {
                let pt = self.decrypt_utf8_memo_for_target(target, &qi.attach, memo)?;
                if let Ok(attach_val) = serde_json::from_str::<serde_json::Value>(&pt)
                    && attach_val.is_object()
                {
                    let dec = self.decrypt_content_object_inner(target, attach_val, memo, true)?;
                    qi.attach = dec.to_string();
                } else {
                    qi.attach = pt;
                }
            } else if let Ok(attach_val) = serde_json::from_str::<serde_json::Value>(&qi.attach)
                && attach_val.is_object()
            {
                let dec = self.decrypt_content_object_inner(target, attach_val, memo, true)?;
                qi.attach = dec.to_string();
            }
        }
        Ok(Some(DbQuote {
            msg_id: qi.global_msg_id,
            cli_msg_id: qi.cli_msg_id,
            uid_from: qi.owner_id,
            sender_name: qi.from_d,
            msg_type: map_cli_msg_type(qi.cli_msg_type).to_string(),
            content_text: qi.msg,
            ts: qi.ts,
            attach_json: (!qi.attach.is_empty()).then_some(qi.attach),
        }))
    }

    /// Encrypts plaintext media bytes with AES-256-GCM and uploads them via
    /// [`ZaloClient::upload_attachment_e2ee_with_progress_cancel`] using `ee_type` (default `"1"`),
    /// returning `(UploadAttachmentResult, e2esession_b64)`.
    #[allow(clippy::too_many_arguments)]
    pub async fn upload_e2ee_media(
        &self,
        peer_uid: &str,
        plain_bytes: &[u8],
        filename: &str,
        width: Option<u32>,
        height: Option<u32>,
        ee_type: Option<&str>,
        progress: Option<UploadProgressCallback>,
        cancel: Option<UploadCancelFlag>,
    ) -> Result<(UploadAttachmentResult, String)> {
        let peer = peer_uid.trim();
        if peer.is_empty() || plain_bytes.is_empty() || filename.trim().is_empty() {
            return Err(anyhow!(
                "peer_uid, plain_bytes, and filename cannot be empty for upload_e2ee_media"
            ));
        }
        let (enc_bytes, session_b64) = Self::encrypt_media_linear(plain_bytes)?;
        let resolved_ee_type = ee_type
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(E2EE_UPLOAD_TYPE_LINEAR);
        let input = AttachmentInput::Bytes {
            data: enc_bytes,
            filename: filename.trim().to_string(),
            width,
            height,
        };
        let client = self.client();
        let mut results = client
            .upload_attachment_e2ee_with_progress_cancel(
                &[input],
                peer,
                ThreadType::User,
                Some(resolved_ee_type),
                progress,
                cancel,
            )
            .await?;
        let uploaded = results
            .pop()
            .ok_or_else(|| anyhow!("E2EE media upload returned no attachment result"))?;
        Ok((uploaded, session_b64))
    }

    /// Sends an E2EE 1-1 text message (`/api/e2ee/pc/message/sms`).
    pub async fn send_text(
        &self,
        peer_uid: &str,
        text: &str,
        ttl: u64,
        client_id: Option<i64>,
    ) -> Result<E2eeSendOutcome> {
        let peer = peer_uid.trim();
        if peer.is_empty() || text.is_empty() {
            return Err(anyhow!("peer_uid and text cannot be empty for E2EE send_text"));
        }
        let kind = CachedSendKind::Text {
            text: text.to_string(),
            ttl,
        };
        self.dispatch_send_with_retry(peer, client_id, kind).await
    }

    /// Sends an E2EE 1-1 quoted reply (`/api/e2ee/pc/message/quote`).
    pub async fn send_reply(
        &self,
        peer_uid: &str,
        text: &str,
        quote: &SendMessageQuote,
        ttl: u64,
        client_id: Option<i64>,
    ) -> Result<E2eeSendOutcome> {
        let peer = peer_uid.trim();
        if peer.is_empty() || text.is_empty() {
            return Err(anyhow!("peer_uid and text cannot be empty for E2EE send_reply"));
        }
        let kind = CachedSendKind::Reply {
            text: text.to_string(),
            quote: quote.clone(),
            ttl,
        };
        self.dispatch_send_with_retry(peer, client_id, kind).await
    }

    /// Sends an E2EE 1-1 sticker (`/api/e2ee/pc/message/sticker`).
    pub async fn send_sticker(
        &self,
        peer_uid: &str,
        sticker: &SendStickerPayload,
        ttl: u64,
        client_id: Option<i64>,
    ) -> Result<E2eeSendOutcome> {
        let peer = peer_uid.trim();
        if peer.is_empty() {
            return Err(anyhow!("peer_uid cannot be empty for E2EE send_sticker"));
        }
        let kind = CachedSendKind::Sticker {
            sticker: sticker.clone(),
            ttl,
        };
        self.dispatch_send_with_retry(peer, client_id, kind).await
    }

    /// Sends an E2EE 1-1 uploaded photo (`/api/e2ee/pc/message/photo`).
    #[allow(clippy::too_many_arguments)]
    pub async fn send_uploaded_photo(
        &self,
        peer_uid: &str,
        uploaded: &UploadedImage,
        desc: &str,
        e2esession_b64: Option<&str>,
        ttl: u64,
        client_id: Option<i64>,
    ) -> Result<E2eeSendOutcome> {
        self.send_uploaded_photo_inner(
            peer_uid,
            uploaded,
            desc,
            e2esession_b64,
            ttl,
            client_id,
            None,
            None,
        )
        .await
    }

    /// Sends an E2EE 1-1 uploaded photo with optional `properties` metadata (`/api/e2ee/pc/message/photo`).
    #[allow(clippy::too_many_arguments)]
    pub async fn send_uploaded_photo_with_properties(
        &self,
        peer_uid: &str,
        uploaded: &UploadedImage,
        desc: &str,
        e2esession_b64: Option<&str>,
        ttl: u64,
        client_id: Option<i64>,
        properties: Option<serde_json::Value>,
    ) -> Result<E2eeSendOutcome> {
        self.send_uploaded_photo_inner(
            peer_uid,
            uploaded,
            desc,
            e2esession_b64,
            ttl,
            client_id,
            properties,
            None,
        )
        .await
    }

    /// Sends an E2EE 1-1 uploaded photo with optional `properties` and multi-photo album layout (`/api/e2ee/pc/message/photo`).
    #[allow(clippy::too_many_arguments)]
    pub async fn send_uploaded_photo_with_options(
        &self,
        peer_uid: &str,
        uploaded: &UploadedImage,
        desc: &str,
        e2esession_b64: Option<&str>,
        ttl: u64,
        client_id: Option<i64>,
        properties: Option<serde_json::Value>,
        group_layout: Option<E2eePhotoGroupLayout>,
    ) -> Result<E2eeSendOutcome> {
        self.send_uploaded_photo_inner(
            peer_uid,
            uploaded,
            desc,
            e2esession_b64,
            ttl,
            client_id,
            properties,
            group_layout,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_uploaded_photo_inner(
        &self,
        peer_uid: &str,
        uploaded: &UploadedImage,
        desc: &str,
        e2esession_b64: Option<&str>,
        ttl: u64,
        client_id: Option<i64>,
        properties: Option<serde_json::Value>,
        group_layout: Option<E2eePhotoGroupLayout>,
    ) -> Result<E2eeSendOutcome> {
        let peer = peer_uid.trim();
        if peer.is_empty() {
            return Err(anyhow!(
                "peer_uid cannot be empty for E2EE send_uploaded_photo"
            ));
        }
        let kind = CachedSendKind::Photo {
            uploaded: uploaded.clone(),
            desc: desc.to_string(),
            e2esession_b64: e2esession_b64.map(str::to_string),
            ttl,
            properties,
            group_layout,
        };
        self.dispatch_send_with_retry(peer, client_id, kind).await
    }

    /// Sends an E2EE 1-1 uploaded file (`/api/e2ee/pc/message/file`).
    pub async fn send_uploaded_file(
        &self,
        peer_uid: &str,
        uploaded: &UploadedFile,
        e2esession_b64: Option<&str>,
        ttl: u64,
        client_id: Option<i64>,
    ) -> Result<E2eeSendOutcome> {
        let peer = peer_uid.trim();
        if peer.is_empty() {
            return Err(anyhow!(
                "peer_uid cannot be empty for E2EE send_uploaded_file"
            ));
        }
        let kind = CachedSendKind::File {
            uploaded: uploaded.clone(),
            e2esession_b64: e2esession_b64.map(str::to_string),
            ttl,
        };
        self.dispatch_send_with_retry(peer, client_id, kind).await
    }

    /// Sends an E2EE 1-1 link preview message (`/api/e2ee/pc/message/link`).
    pub async fn send_link(
        &self,
        peer_uid: &str,
        options: &SendLinkOptions,
        parsed: &ParsedLink,
        client_id: Option<i64>,
    ) -> Result<E2eeSendOutcome> {
        let peer = peer_uid.trim();
        if peer.is_empty() || (options.link.trim().is_empty() && parsed.href.trim().is_empty()) {
            return Err(anyhow!("peer_uid and link cannot be empty for E2EE send_link"));
        }
        let ttl = options.ttl.unwrap_or(0);
        let kind = CachedSendKind::Link {
            options: options.clone(),
            parsed: parsed.clone(),
            ttl,
        };
        self.dispatch_send_with_retry(peer, client_id.or(options.client_id), kind)
            .await
    }

    /// Sends an E2EE 1-1 uploaded GIF (`/api/e2ee/pc/message/gif`).
    #[allow(clippy::too_many_arguments)]
    pub async fn send_uploaded_gif(
        &self,
        peer_uid: &str,
        uploaded: &UploadedFile,
        thumb_url: &str,
        msg: &str,
        width: u32,
        height: u32,
        e2esession_b64: Option<&str>,
        ttl: u64,
        client_id: Option<i64>,
    ) -> Result<E2eeSendOutcome> {
        let peer = peer_uid.trim();
        if peer.is_empty() || uploaded.file_url.trim().is_empty() {
            return Err(anyhow!(
                "peer_uid and file_url cannot be empty for E2EE send_uploaded_gif"
            ));
        }
        let kind = CachedSendKind::Gif {
            uploaded: uploaded.clone(),
            thumb_url: thumb_url.to_string(),
            msg: msg.to_string(),
            width,
            height,
            e2esession_b64: e2esession_b64.map(str::to_string),
            ttl,
        };
        self.dispatch_send_with_retry(peer, client_id, kind).await
    }

    /// Sends an E2EE 1-1 uploaded video (`/api/e2ee/pc/message/forward` with `msgType = "chat.video.msg"`).
    #[allow(clippy::too_many_arguments)]
    pub async fn send_uploaded_video(
        &self,
        peer_uid: &str,
        video_url: &str,
        thumb_url: &str,
        title: &str,
        width: u32,
        height: u32,
        duration_ms: i64,
        file_size: u64,
        e2esession_b64: Option<&str>,
        thumb_e2esession_b64: Option<&str>,
        ttl: u64,
        client_id: Option<i64>,
    ) -> Result<E2eeSendOutcome> {
        let peer = peer_uid.trim();
        if peer.is_empty() || video_url.trim().is_empty() {
            return Err(anyhow!(
                "peer_uid and video_url cannot be empty for E2EE send_uploaded_video"
            ));
        }
        let kind = CachedSendKind::Video {
            video_url: video_url.to_string(),
            thumb_url: thumb_url.to_string(),
            title: title.to_string(),
            width,
            height,
            duration_ms,
            file_size,
            e2esession_b64: e2esession_b64.map(str::to_string),
            thumb_e2esession_b64: thumb_e2esession_b64.map(str::to_string),
            ttl,
        };
        self.dispatch_send_with_retry(peer, client_id, kind).await
    }

    /// Sends an E2EE 1-1 uploaded voice message (`/api/e2ee/pc/message/forward` with `msgType = "chat.voice"`).
    #[allow(clippy::too_many_arguments)]
    pub async fn send_uploaded_voice(
        &self,
        peer_uid: &str,
        voice_url: &str,
        title: &str,
        duration_ms: i64,
        file_size: u64,
        e2esession_b64: Option<&str>,
        ttl: u64,
        client_id: Option<i64>,
    ) -> Result<E2eeSendOutcome> {
        let peer = peer_uid.trim();
        if peer.is_empty() || voice_url.trim().is_empty() {
            return Err(anyhow!(
                "peer_uid and voice_url cannot be empty for E2EE send_uploaded_voice"
            ));
        }
        let kind = CachedSendKind::Voice {
            voice_url: voice_url.to_string(),
            title: title.to_string(),
            duration_ms,
            file_size,
            e2esession_b64: e2esession_b64.map(str::to_string),
            ttl,
        };
        self.dispatch_send_with_retry(peer, client_id, kind).await
    }

    /// Sends an E2EE 1-1 contact card (`/api/e2ee/pc/message/contact`).
    pub async fn send_contact(
        &self,
        peer_uid: &str,
        contact_uid: &str,
        contact_name: &str,
        avatar_url: &str,
        ttl: u64,
        client_id: Option<i64>,
    ) -> Result<E2eeSendOutcome> {
        let peer = peer_uid.trim();
        if peer.is_empty() || contact_uid.trim().is_empty() {
            return Err(anyhow!(
                "peer_uid and contact_uid cannot be empty for E2EE send_contact"
            ));
        }
        let kind = CachedSendKind::Contact {
            contact_uid: contact_uid.trim().to_string(),
            contact_name: contact_name.to_string(),
            avatar_url: avatar_url.to_string(),
            ttl,
        };
        self.dispatch_send_with_retry(peer, client_id, kind).await
    }

    /// Forwards an E2EE 1-1 message (`/api/e2ee/pc/message/forward`), forwarding `msg_type` to
    /// [`ZaloClient::send_e2ee_forward`] and encrypting all sensitive fields per target device.
    pub async fn send_forward(
        &self,
        peer_uid: &str,
        msg_type: Option<&str>,
        content: &serde_json::Value,
        ttl: u64,
        client_id: Option<i64>,
    ) -> Result<E2eeSendOutcome> {
        let peer = peer_uid.trim();
        if peer.is_empty() {
            return Err(anyhow!("peer_uid cannot be empty for E2EE send_forward"));
        }
        let kind = CachedSendKind::Forward {
            msg_type: msg_type
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            content: content.clone(),
            ttl,
        };
        self.dispatch_send_with_retry(peer, client_id, kind).await
    }

    async fn dispatch_send_with_retry(
        &self,
        peer: &str,
        client_id: Option<i64>,
        kind: CachedSendKind,
    ) -> Result<E2eeSendOutcome> {
        let cid = client_id.unwrap_or_else(|| Utc::now().timestamp_millis());
        let targets = self.collect_fanout_targets(peer).await?;
        let list_params = self.build_list_params_for_kind(&targets, &kind)?;
        self.record_sent_message(peer, cid, kind.clone());

        let first_res = self.execute_send_endpoint(peer, cid, &kind, list_params).await;
        let resp = match first_res {
            Ok(v) => v,
            Err(err) if is_e2ee_403_or_410(&err) => {
                let _ = self.inner.db.delete_e2ee_sessions_for_uid(peer);
                let mut reinit_refs: Vec<(&str, i32)> =
                    ALL_DEVICE_IDS.into_iter().map(|d| (peer, d)).collect();
                let my_uid = self.my_uid();
                let own_other = self.other_own_devices();
                for &dev in &own_other {
                    reinit_refs.push((my_uid.as_str(), dev));
                }
                let _ = self
                    .ensure_sessions_with_options(&reinit_refs, 1, 0, 0, true)
                    .await;
                let refreshed_targets = self.collect_fanout_targets(peer).await?;
                let retry_params = self.build_list_params_for_kind(&refreshed_targets, &kind)?;
                self.execute_send_endpoint(peer, cid, &kind, retry_params)
                    .await?
            }
            Err(err) => return Err(err),
        };

        if !response_has_zero_err(&resp) {
            let code = extract_response_err_code(&resp).unwrap_or(-1);
            return Err(anyhow!("E2EE send rejected with err={code}"));
        }
        Ok(parse_send_outcome(resp, cid))
    }

    async fn execute_send_endpoint(
        &self,
        peer: &str,
        cid: i64,
        kind: &CachedSendKind,
        list_params: Vec<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let client = self.client();
        match kind {
            CachedSendKind::Text { .. } => client.send_e2ee_sms(peer, cid, list_params).await,
            CachedSendKind::Reply { .. } => client.send_e2ee_quote(peer, cid, list_params).await,
            CachedSendKind::Sticker { .. } => client.send_e2ee_sticker(peer, cid, list_params).await,
            CachedSendKind::Photo { .. } => client.send_e2ee_photo(peer, cid, list_params).await,
            CachedSendKind::File { .. } => client.send_e2ee_file(peer, cid, list_params).await,
            CachedSendKind::Link { .. } => client.send_e2ee_link(peer, cid, list_params).await,
            CachedSendKind::Gif { .. } => client.send_e2ee_gif(peer, cid, list_params).await,
            CachedSendKind::Video { .. } => {
                client
                    .send_e2ee_forward(peer, cid, list_params, Some("chat.video.msg"))
                    .await
            }
            CachedSendKind::Voice { .. } => {
                client
                    .send_e2ee_forward(peer, cid, list_params, Some("chat.voice"))
                    .await
            }
            CachedSendKind::Contact { .. } => client.send_e2ee_contact(peer, cid, list_params).await,
            CachedSendKind::Forward { msg_type, .. } => {
                client
                    .send_e2ee_forward(peer, cid, list_params, msg_type.as_deref())
                    .await
            }
        }
        .map_err(Into::into)
    }

    fn build_list_params_for_kind(
        &self,
        targets: &[(String, i32)],
        kind: &CachedSendKind,
    ) -> Result<Vec<serde_json::Value>> {
        match kind {
            CachedSendKind::Text { text, ttl } => self.build_text_list_params(targets, text, *ttl),
            CachedSendKind::Reply { text, quote, ttl } => {
                self.build_reply_list_params(targets, text, quote, *ttl)
            }
            CachedSendKind::Sticker { sticker, ttl } => {
                self.build_sticker_list_params(targets, sticker, *ttl)
            }
            CachedSendKind::Photo {
                uploaded,
                desc,
                e2esession_b64,
                ttl,
                properties,
                group_layout,
            } => self.build_photo_list_params_with_layout(
                targets,
                uploaded,
                desc,
                e2esession_b64.as_deref(),
                *ttl,
                properties.as_ref(),
                group_layout.as_ref(),
            ),
            CachedSendKind::File {
                uploaded,
                e2esession_b64,
                ttl,
            } => self.build_file_list_params(targets, uploaded, e2esession_b64.as_deref(), *ttl),
            CachedSendKind::Link {
                options,
                parsed,
                ttl,
            } => self.build_link_list_params(targets, options, parsed, *ttl),
            CachedSendKind::Gif {
                uploaded,
                thumb_url,
                msg,
                width,
                height,
                e2esession_b64,
                ttl,
            } => self.build_gif_list_params(
                targets,
                uploaded,
                thumb_url,
                msg,
                *width,
                *height,
                e2esession_b64.as_deref(),
                *ttl,
            ),
            CachedSendKind::Video {
                video_url,
                thumb_url,
                title,
                width,
                height,
                duration_ms,
                file_size,
                e2esession_b64,
                thumb_e2esession_b64,
                ttl,
            } => self.build_video_list_params(
                targets,
                video_url,
                thumb_url,
                title,
                *width,
                *height,
                *duration_ms,
                *file_size,
                e2esession_b64.as_deref(),
                thumb_e2esession_b64.as_deref(),
                *ttl,
            ),
            CachedSendKind::Voice {
                voice_url,
                title,
                duration_ms,
                file_size,
                e2esession_b64,
                ttl,
            } => self.build_voice_list_params(
                targets,
                voice_url,
                title,
                *duration_ms,
                *file_size,
                e2esession_b64.as_deref(),
                *ttl,
            ),
            CachedSendKind::Contact {
                contact_uid,
                contact_name,
                avatar_url,
                ttl,
            } => self.build_contact_list_params(
                targets,
                contact_uid,
                contact_name,
                avatar_url,
                *ttl,
            ),
            CachedSendKind::Forward { content, ttl, .. } => {
                self.build_forward_list_params(targets, content, *ttl)
            }
        }
    }

    /// Sends E2EE delivery ACKs (`/api/e2ee/pc/t/message/delivered`), populating `fDI`, `rGmi`,
    /// `err`, `errC`, and `seen` (`1` when `seen == true`).
    pub async fn send_delivered_acks(
        &self,
        seen: bool,
        items: &[E2eeDeliveredItem],
    ) -> Result<serde_json::Value> {
        let our_device_id = self.device_id();
        let normalized: Vec<E2eeDeliveredItem> = items
            .iter()
            .map(|item| normalize_outgoing_ack_item(item, our_device_id, false))
            .collect();
        let resp = self
            .client()
            .send_e2ee_delivered(seen, &normalized)
            .await?;
        if !response_has_zero_err(&resp) {
            let code = extract_response_err_code(&resp).unwrap_or(-1);
            return Err(anyhow!("E2EE delivered ACK rejected with err={code}"));
        }
        Ok(resp)
    }

    /// Sends E2EE seen ACKs (`seen: 1` via `/api/e2ee/pc/t/message/delivered` and `/api/e2ee/pc/t/message/seen`)
    /// with `fDI`, `rGmi`, and `errC`.
    pub async fn send_seen_acks(
        &self,
        sender_id: &str,
        items: &[E2eeDeliveredItem],
    ) -> Result<serde_json::Value> {
        let our_device_id = self.device_id();
        let normalized: Vec<E2eeDeliveredItem> = items
            .iter()
            .map(|item| normalize_outgoing_ack_item(item, our_device_id, true))
            .collect();
        let client = self.client();
        let delivered_resp = client.send_e2ee_delivered(true, &normalized).await?;
        if !response_has_zero_err(&delivered_resp) {
            let code = extract_response_err_code(&delivered_resp).unwrap_or(-1);
            return Err(anyhow!("E2EE seen-delivered ACK rejected with err={code}"));
        }
        let seen_resp = client.send_e2ee_seen(sender_id, &normalized).await?;
        if !response_has_zero_err(&seen_resp) {
            let code = extract_response_err_code(&seen_resp).unwrap_or(-1);
            return Err(anyhow!("E2EE seen ACK rejected with err={code}"));
        }
        Ok(seen_resp)
    }

    /// Recalls a sent 1-1 E2EE message (`/api/e2ee/pc/message/undo`), failing if response `err != 0`.
    pub async fn undo_message(
        &self,
        peer_uid: &str,
        msg_id: &str,
        cli_msg_id: &str,
    ) -> Result<serde_json::Value> {
        let resp = self
            .client()
            .undo_e2ee_message(peer_uid, msg_id, cli_msg_id)
            .await?;
        if !response_has_zero_err(&resp) {
            let code = extract_response_err_code(&resp).unwrap_or(-1);
            return Err(anyhow!("E2EE undo rejected with err={code}"));
        }
        Ok(resp)
    }

    /// Recalls multiple sent 1-1 E2EE messages (`/api/e2ee/pc/message/multi_undo`), failing if response `err != 0`.
    pub async fn multi_undo_messages(
        &self,
        peer_uid: &str,
        targets: &[UndoTarget],
    ) -> Result<serde_json::Value> {
        let resp = self
            .client()
            .multi_undo_e2ee_messages(peer_uid, targets)
            .await?;
        if !response_has_zero_err(&resp) {
            let code = extract_response_err_code(&resp).unwrap_or(-1);
            return Err(anyhow!("E2EE multi-undo rejected with err={code}"));
        }
        Ok(resp)
    }

    /// Deletes 1-1 E2EE messages (`/api/e2ee/pc/message/delete`).
    pub async fn delete_messages(
        &self,
        peer_uid: &str,
        targets: &[DeleteMessageTarget],
        only_me: bool,
    ) -> Result<serde_json::Value> {
        let resp = self
            .client()
            .delete_e2ee_messages(peer_uid, targets, only_me)
            .await?;
        if !response_has_zero_err(&resp) {
            let code = extract_response_err_code(&resp).unwrap_or(-1);
            return Err(anyhow!("E2EE delete rejected with err={code}"));
        }
        Ok(resp)
    }

    /// Sends an E2EE group text message (`/api/e2ee/pc/group/sms`).
    pub async fn send_group_text(
        &self,
        group_id: &str,
        text: &str,
        ttl: u64,
        client_id: Option<i64>,
    ) -> Result<E2eeSendOutcome> {
        let clean_gid = clean_group_id_str(group_id);
        if clean_gid.is_empty() || text.is_empty() {
            return Err(anyhow!(
                "group_id and text cannot be empty for send_group_text"
            ));
        }
        let kind = CachedGroupSendKind::Text {
            text: text.to_string(),
            ttl,
        };
        self.dispatch_group_send(&clean_gid, client_id, kind, "text")
            .await
    }

    /// Sends an E2EE group quoted reply (`/api/e2ee/pc/group/quote`).
    pub async fn send_group_quote(
        &self,
        group_id: &str,
        text: &str,
        quote: &SendMessageQuote,
        ttl: u64,
        client_id: Option<i64>,
    ) -> Result<E2eeSendOutcome> {
        let clean_gid = clean_group_id_str(group_id);
        if clean_gid.is_empty() || text.is_empty() {
            return Err(anyhow!(
                "group_id and text cannot be empty for send_group_quote"
            ));
        }
        let kind = CachedGroupSendKind::Quote {
            text: text.to_string(),
            quote: quote.clone(),
            ttl,
        };
        self.dispatch_group_send(&clean_gid, client_id, kind, "quote")
            .await
    }

    /// Sends an E2EE group mention message (`/api/e2ee/pc/group/mention`).
    pub async fn send_group_mention(
        &self,
        group_id: &str,
        text: &str,
        mentions: &[MentionInfo],
        ttl: u64,
        client_id: Option<i64>,
    ) -> Result<E2eeSendOutcome> {
        let clean_gid = clean_group_id_str(group_id);
        if clean_gid.is_empty() || text.is_empty() {
            return Err(anyhow!(
                "group_id and text cannot be empty for send_group_mention"
            ));
        }
        let kind = CachedGroupSendKind::Mention {
            text: text.to_string(),
            mentions: mentions.to_vec(),
            ttl,
        };
        self.dispatch_group_send(&clean_gid, client_id, kind, "mention")
            .await
    }

    /// Sends an E2EE group sticker (`/api/e2ee/pc/group/sticker`).
    pub async fn send_group_sticker(
        &self,
        group_id: &str,
        sticker: &SendStickerPayload,
        ttl: u64,
        client_id: Option<i64>,
    ) -> Result<E2eeSendOutcome> {
        let clean_gid = clean_group_id_str(group_id);
        if clean_gid.is_empty() {
            return Err(anyhow!("group_id cannot be empty for send_group_sticker"));
        }
        let kind = CachedGroupSendKind::Sticker {
            sticker: sticker.clone(),
            ttl,
        };
        self.dispatch_group_send(&clean_gid, client_id, kind, "sticker")
            .await
    }

    /// Sends an E2EE group link preview message (`/api/e2ee/pc/group/link`).
    pub async fn send_group_link(
        &self,
        group_id: &str,
        options: &SendLinkOptions,
        parsed: &ParsedLink,
        client_id: Option<i64>,
    ) -> Result<E2eeSendOutcome> {
        let clean_gid = clean_group_id_str(group_id);
        if clean_gid.is_empty()
            || (options.link.trim().is_empty() && parsed.href.trim().is_empty())
        {
            return Err(anyhow!(
                "group_id and link cannot be empty for send_group_link"
            ));
        }
        let ttl = options.ttl.unwrap_or(0);
        let kind = CachedGroupSendKind::Link {
            options: options.clone(),
            parsed: parsed.clone(),
            ttl,
        };
        self.dispatch_group_send(&clean_gid, client_id.or(options.client_id), kind, "link")
            .await
    }

    /// Sends an E2EE group uploaded photo (`/api/e2ee/pc/group/photo`).
    #[allow(clippy::too_many_arguments)]
    pub async fn send_group_photo(
        &self,
        group_id: &str,
        uploaded: &UploadedImage,
        desc: &str,
        e2esession_b64: Option<&str>,
        ttl: u64,
        client_id: Option<i64>,
    ) -> Result<E2eeSendOutcome> {
        self.send_group_photo_inner(
            group_id,
            uploaded,
            desc,
            e2esession_b64,
            ttl,
            client_id,
            None,
            None,
        )
        .await
    }

    /// Sends an E2EE group uploaded photo with optional `properties` metadata (`/api/e2ee/pc/group/photo`).
    #[allow(clippy::too_many_arguments)]
    pub async fn send_group_photo_with_properties(
        &self,
        group_id: &str,
        uploaded: &UploadedImage,
        desc: &str,
        e2esession_b64: Option<&str>,
        ttl: u64,
        client_id: Option<i64>,
        properties: Option<serde_json::Value>,
    ) -> Result<E2eeSendOutcome> {
        self.send_group_photo_inner(
            group_id,
            uploaded,
            desc,
            e2esession_b64,
            ttl,
            client_id,
            properties,
            None,
        )
        .await
    }

    /// Sends an E2EE group uploaded photo with optional `properties` and multi-photo album layout (`/api/e2ee/pc/group/photo`).
    #[allow(clippy::too_many_arguments)]
    pub async fn send_group_photo_with_options(
        &self,
        group_id: &str,
        uploaded: &UploadedImage,
        desc: &str,
        e2esession_b64: Option<&str>,
        ttl: u64,
        client_id: Option<i64>,
        properties: Option<serde_json::Value>,
        group_layout: Option<E2eePhotoGroupLayout>,
    ) -> Result<E2eeSendOutcome> {
        self.send_group_photo_inner(
            group_id,
            uploaded,
            desc,
            e2esession_b64,
            ttl,
            client_id,
            properties,
            group_layout,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_group_photo_inner(
        &self,
        group_id: &str,
        uploaded: &UploadedImage,
        desc: &str,
        e2esession_b64: Option<&str>,
        ttl: u64,
        client_id: Option<i64>,
        properties: Option<serde_json::Value>,
        group_layout: Option<E2eePhotoGroupLayout>,
    ) -> Result<E2eeSendOutcome> {
        let clean_gid = clean_group_id_str(group_id);
        if clean_gid.is_empty() {
            return Err(anyhow!("group_id cannot be empty for send_group_photo"));
        }
        let kind = CachedGroupSendKind::Photo {
            uploaded: uploaded.clone(),
            desc: desc.to_string(),
            e2esession_b64: e2esession_b64.map(str::to_string),
            ttl,
            properties,
            group_layout,
        };
        self.dispatch_group_send(&clean_gid, client_id, kind, "photo")
            .await
    }

    /// Sends an E2EE group uploaded file (`/api/e2ee/pc/group/file`).
    pub async fn send_group_file(
        &self,
        group_id: &str,
        uploaded: &UploadedFile,
        e2esession_b64: Option<&str>,
        ttl: u64,
        client_id: Option<i64>,
    ) -> Result<E2eeSendOutcome> {
        let clean_gid = clean_group_id_str(group_id);
        if clean_gid.is_empty() {
            return Err(anyhow!("group_id cannot be empty for send_group_file"));
        }
        let kind = CachedGroupSendKind::File {
            uploaded: uploaded.clone(),
            e2esession_b64: e2esession_b64.map(str::to_string),
            ttl,
        };
        self.dispatch_group_send(&clean_gid, client_id, kind, "file")
            .await
    }

    /// Sends an E2EE group uploaded GIF (`/api/e2ee/pc/group/gif`).
    #[allow(clippy::too_many_arguments)]
    pub async fn send_group_gif(
        &self,
        group_id: &str,
        uploaded: &UploadedFile,
        thumb_url: &str,
        msg: &str,
        width: u32,
        height: u32,
        e2esession_b64: Option<&str>,
        ttl: u64,
        client_id: Option<i64>,
    ) -> Result<E2eeSendOutcome> {
        let clean_gid = clean_group_id_str(group_id);
        if clean_gid.is_empty() || uploaded.file_url.trim().is_empty() {
            return Err(anyhow!(
                "group_id and file_url cannot be empty for send_group_gif"
            ));
        }
        let kind = CachedGroupSendKind::Gif {
            uploaded: uploaded.clone(),
            thumb_url: thumb_url.to_string(),
            msg: msg.to_string(),
            width,
            height,
            e2esession_b64: e2esession_b64.map(str::to_string),
            ttl,
        };
        self.dispatch_group_send(&clean_gid, client_id, kind, "gif")
            .await
    }

    /// Sends an E2EE group contact card (`/api/e2ee/pc/group/contact`).
    pub async fn send_group_contact(
        &self,
        group_id: &str,
        contact_uid: &str,
        contact_name: &str,
        avatar_url: &str,
        ttl: u64,
        client_id: Option<i64>,
    ) -> Result<E2eeSendOutcome> {
        let clean_gid = clean_group_id_str(group_id);
        if clean_gid.is_empty() || contact_uid.trim().is_empty() {
            return Err(anyhow!(
                "group_id and contact_uid cannot be empty for send_group_contact"
            ));
        }
        let kind = CachedGroupSendKind::Contact {
            contact_uid: contact_uid.trim().to_string(),
            contact_name: contact_name.to_string(),
            avatar_url: avatar_url.to_string(),
            ttl,
        };
        self.dispatch_group_send(&clean_gid, client_id, kind, "contact")
            .await
    }

    /// Forwards an E2EE group message (`/api/e2ee/pc/group/forward`).
    pub async fn send_group_forward(
        &self,
        group_id: &str,
        msg_type: Option<&str>,
        content: &serde_json::Value,
        ttl: u64,
        client_id: Option<i64>,
    ) -> Result<E2eeSendOutcome> {
        let clean_gid = clean_group_id_str(group_id);
        if clean_gid.is_empty() {
            return Err(anyhow!("group_id cannot be empty for send_group_forward"));
        }
        let kind = CachedGroupSendKind::Forward {
            msg_type: msg_type
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            content: content.clone(),
            ttl,
        };
        self.dispatch_group_send(&clean_gid, client_id, kind, "forward")
            .await
    }

    async fn dispatch_group_send(
        &self,
        clean_gid: &str,
        client_id: Option<i64>,
        kind: CachedGroupSendKind,
        err_label: &str,
    ) -> Result<E2eeSendOutcome> {
        self.ensure_own_sender_key_for_send(clean_gid).await?;
        let cid = client_id.unwrap_or_else(|| Utc::now().timestamp_millis());
        let payload = self.build_group_payload_for_kind(clean_gid, &kind)?;
        self.record_group_sent_message(clean_gid, cid, kind.clone());
        let resp = self
            .execute_group_send_endpoint(clean_gid, cid, &kind, payload)
            .await?;
        if !response_has_zero_err(&resp) {
            let code = extract_response_err_code(&resp).unwrap_or(-1);
            return Err(anyhow!("E2EE group {err_label} send rejected with err={code}"));
        }
        Ok(parse_send_outcome(resp, cid))
    }

    fn build_group_payload_for_kind(
        &self,
        clean_gid: &str,
        kind: &CachedGroupSendKind,
    ) -> Result<serde_json::Value> {
        match kind {
            CachedGroupSendKind::Text { text, ttl } => {
                let enc_msg = self.encrypt_for_group(clean_gid, text.as_bytes())?;
                Ok(serde_json::json!({
                    "message": enc_msg,
                    "ttl": ttl,
                }))
            }
            CachedGroupSendKind::Quote { text, quote, ttl } => {
                let enc_msg = self.encrypt_for_group(clean_gid, text.as_bytes())?;
                let qmsg_plain = match &quote.content {
                    serde_json::Value::String(s) => s.clone(),
                    _ => String::new(),
                };
                let qmsg_cipher = if qmsg_plain.is_empty() {
                    String::new()
                } else {
                    self.encrypt_for_group(clean_gid, qmsg_plain.as_bytes())?
                };
                let mut payload = serde_json::json!({
                    "message": enc_msg,
                    "ttl": ttl,
                    "qmsgOwner": quote.uid_from,
                    "qmsgId": quote.msg_id,
                    "qmsgCliId": quote.cli_msg_id,
                    "qmsgType": map_msg_type_to_cli(&quote.msg_type),
                    "qmsgTs": quote.ts,
                    "qmsg": qmsg_cipher,
                    "qmsgTTL": quote.ttl,
                });
                if let Some(attach_val) = build_quote_attach_value(quote) {
                    let enc_attach = self.encrypt_json_fields_for_group(clean_gid, attach_val)?;
                    if let Some(obj) = payload.as_object_mut() {
                        obj.insert(
                            "qmsgAttach".to_string(),
                            serde_json::Value::String(enc_attach.to_string()),
                        );
                    }
                }
                Ok(payload)
            }
            CachedGroupSendKind::Mention {
                text,
                mentions,
                ttl,
            } => {
                let enc_msg = self.encrypt_for_group(clean_gid, text.as_bytes())?;
                let mention_info = serde_json::to_string(mentions)?;
                Ok(serde_json::json!({
                    "message": enc_msg,
                    "mentionInfo": mention_info,
                    "ttl": ttl,
                }))
            }
            CachedGroupSendKind::Sticker { sticker, ttl } => {
                let inner = serde_json::json!({
                    "id": sticker.id,
                    "catId": sticker.cate_id,
                    "type": sticker.sticker_type,
                })
                .to_string();
                let cipher_b64 = self.encrypt_for_group(clean_gid, inner.as_bytes())?;
                Ok(serde_json::json!({
                    "content": cipher_b64,
                    "stickerId": sticker.id,
                    "cateId": sticker.cate_id,
                    "type": sticker.sticker_type,
                    "ttl": ttl,
                }))
            }
            CachedGroupSendKind::Link {
                options,
                parsed,
                ttl,
            } => {
                let msg_text = match options.msg.as_deref().map(str::trim) {
                    Some(m) if !m.is_empty() => {
                        if m.contains(&options.link) {
                            m.to_string()
                        } else {
                            format!("{m} {}", options.link)
                        }
                    }
                    _ => options.link.clone(),
                };
                let href = if parsed.href.is_empty() {
                    options.link.clone()
                } else {
                    parsed.href.clone()
                };
                let title = if parsed.title.is_empty() {
                    href.clone()
                } else {
                    parsed.title.clone()
                };
                let link_type = if parsed.media.media_type > 0 {
                    parsed.media.media_type
                } else {
                    2
                };
                let media_val = serde_json::to_value(&parsed.media).unwrap_or_default();

                let enc_msg = self.encrypt_for_group(clean_gid, msg_text.as_bytes())?;
                let enc_href = self.encrypt_for_group(clean_gid, href.as_bytes())?;
                let enc_title = self.encrypt_for_group(clean_gid, title.as_bytes())?;
                let enc_desc = if parsed.desc.is_empty() {
                    String::new()
                } else {
                    self.encrypt_for_group(clean_gid, parsed.desc.as_bytes())?
                };
                let enc_thumb = if parsed.thumb.is_empty() {
                    String::new()
                } else {
                    self.encrypt_for_group(clean_gid, parsed.thumb.as_bytes())?
                };
                let enc_media = self.encrypt_json_fields_for_group(clean_gid, media_val)?;

                Ok(serde_json::json!({
                    "msg": enc_msg,
                    "href": enc_href,
                    "src": parsed.src,
                    "title": enc_title,
                    "desc": enc_desc,
                    "thumb": enc_thumb,
                    "type": link_type,
                    "media": enc_media.to_string(),
                    "ttl": ttl,
                }))
            }
            CachedGroupSendKind::Photo {
                uploaded,
                desc,
                e2esession_b64,
                ttl,
                properties,
                group_layout,
            } => {
                let normal_url = self.encrypt_url_session_for_group(
                    clean_gid,
                    &uploaded.normal_url,
                    e2esession_b64.as_deref(),
                )?;
                let hd_url = self.encrypt_url_session_for_group(
                    clean_gid,
                    &uploaded.hd_url,
                    e2esession_b64.as_deref(),
                )?;
                let thumb_url = self.encrypt_url_session_for_group(
                    clean_gid,
                    &uploaded.thumb_url,
                    e2esession_b64.as_deref(),
                )?;
                let enc_desc = if desc.is_empty() {
                    String::new()
                } else {
                    self.encrypt_for_group(clean_gid, desc.as_bytes())?
                };
                let enc_prm = if let Some(gl) = group_layout
                    .as_ref()
                    .filter(|g| g.total_item_in_group > 1 && !g.group_layout_id.is_empty())
                {
                    let prm_json = build_e2ee_photo_prm_json(uploaded, gl);
                    Some(self.encrypt_for_group(clean_gid, prm_json.as_bytes())?)
                } else {
                    None
                };
                let payload = build_photo_payload_object(
                    uploaded,
                    normal_url,
                    hd_url,
                    thumb_url,
                    enc_desc,
                    *ttl,
                    properties.as_ref(),
                    group_layout.as_ref(),
                    enc_prm,
                )?;
                Ok(serde_json::Value::Object(payload))
            }
            CachedGroupSendKind::File {
                uploaded,
                e2esession_b64,
                ttl,
            } => {
                let ext = uploaded
                    .file_name
                    .rsplit('.')
                    .next()
                    .filter(|_| uploaded.file_name.contains('.'))
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let enc_name =
                    self.encrypt_for_group(clean_gid, uploaded.file_name.as_bytes())?;
                let file_url = self.encrypt_url_session_for_group(
                    clean_gid,
                    &uploaded.file_url,
                    e2esession_b64.as_deref(),
                )?;
                Ok(serde_json::json!({
                    "fileId": uploaded.file_id,
                    "checksum": uploaded.checksum,
                    "checksumSha": "",
                    "extension": ext,
                    "totalSize": uploaded.total_size,
                    "fileName": enc_name,
                    "fileUrl": file_url,
                    "fType": 1,
                    "fileCount": 0,
                    "fdata": "{}",
                    "zsource": -1,
                    "ttl": ttl,
                }))
            }
            CachedGroupSendKind::Gif {
                uploaded,
                thumb_url,
                msg,
                width,
                height,
                e2esession_b64,
                ttl,
            } => {
                let enc_name =
                    self.encrypt_for_group(clean_gid, uploaded.file_name.as_bytes())?;
                let gif_href = self.encrypt_url_session_for_group(
                    clean_gid,
                    &uploaded.file_url,
                    e2esession_b64.as_deref(),
                )?;
                let raw_thumb = if thumb_url.trim().is_empty() {
                    uploaded.file_url.as_str()
                } else {
                    thumb_url.as_str()
                };
                let enc_thumb = self.encrypt_url_session_for_group(
                    clean_gid,
                    raw_thumb,
                    e2esession_b64.as_deref(),
                )?;
                let enc_msg = if msg.is_empty() {
                    String::new()
                } else {
                    self.encrypt_for_group(clean_gid, msg.as_bytes())?
                };
                Ok(serde_json::json!({
                    "fileId": uploaded.file_id,
                    "fileName": enc_name,
                    "msg": enc_msg,
                    "href": gif_href,
                    "thumb": enc_thumb,
                    "width": width,
                    "height": height,
                    "totalSize": uploaded.total_size,
                    "checksum": uploaded.checksum,
                    "type": 1,
                    "ttl": ttl,
                }))
            }
            CachedGroupSendKind::Contact {
                contact_uid,
                contact_name,
                avatar_url,
                ttl,
            } => {
                let display_name = if contact_name.trim().is_empty() {
                    contact_uid.as_str()
                } else {
                    contact_name.trim()
                };
                let enc_title = self.encrypt_for_group(clean_gid, display_name.as_bytes())?;
                let enc_thumb = if avatar_url.trim().is_empty() {
                    String::new()
                } else {
                    self.encrypt_for_group(clean_gid, avatar_url.trim().as_bytes())?
                };
                Ok(serde_json::json!({
                    "contactId": contact_uid,
                    "title": enc_title,
                    "thumb": enc_thumb,
                    "action": "recommened.userinfo",
                    "qrCodeUrl": "",
                    "oaShortLink": "",
                    "ttl": ttl,
                }))
            }
            CachedGroupSendKind::Forward { content, ttl, .. } => match content {
                serde_json::Value::String(text) => {
                    let cipher_b64 = self.encrypt_for_group(clean_gid, text.as_bytes())?;
                    Ok(serde_json::json!({
                        "content": cipher_b64,
                        "ttl": ttl,
                    }))
                }
                serde_json::Value::Object(_) => {
                    let enc_val =
                        self.encrypt_json_fields_for_group(clean_gid, content.clone())?;
                    let mut map = enc_val.as_object().cloned().unwrap_or_default();
                    map.insert("ttl".to_string(), serde_json::json!(ttl));
                    Ok(serde_json::Value::Object(map))
                }
                other => {
                    let serialized = other.to_string();
                    let cipher_b64 = self.encrypt_for_group(clean_gid, serialized.as_bytes())?;
                    Ok(serde_json::json!({
                        "content": cipher_b64,
                        "ttl": ttl,
                    }))
                }
            },
        }
    }

    async fn execute_group_send_endpoint(
        &self,
        clean_gid: &str,
        cid: i64,
        kind: &CachedGroupSendKind,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let client = self.client();
        match kind {
            CachedGroupSendKind::Text { .. } => {
                client
                    .send_e2ee_group_text(clean_gid, cid, payload, None)
                    .await
            }
            CachedGroupSendKind::Quote { .. } => {
                client
                    .send_e2ee_group_quote(clean_gid, cid, payload, None)
                    .await
            }
            CachedGroupSendKind::Mention { .. } => {
                client
                    .send_e2ee_group_mention(clean_gid, cid, payload, None)
                    .await
            }
            CachedGroupSendKind::Sticker { .. } => {
                client
                    .send_e2ee_group_sticker(clean_gid, cid, payload, None)
                    .await
            }
            CachedGroupSendKind::Link { .. } => {
                client
                    .send_e2ee_group_link(clean_gid, cid, payload, None)
                    .await
            }
            CachedGroupSendKind::Photo { .. } => {
                client
                    .send_e2ee_group_photo(clean_gid, cid, payload, None)
                    .await
            }
            CachedGroupSendKind::File { .. } => {
                client
                    .send_e2ee_group_file(clean_gid, cid, payload, None)
                    .await
            }
            CachedGroupSendKind::Gif { .. } => {
                client
                    .send_e2ee_group_gif(clean_gid, cid, payload, None)
                    .await
            }
            CachedGroupSendKind::Contact { .. } => {
                client
                    .send_e2ee_group_contact(clean_gid, cid, payload, None)
                    .await
            }
            CachedGroupSendKind::Forward { msg_type, .. } => {
                client
                    .send_e2ee_group_forward(clean_gid, cid, payload, None, msg_type.as_deref())
                    .await
            }
        }
        .map_err(Into::into)
    }

    /// Recalls a sent E2EE group message (`/api/e2ee/pc/group/undoMsg`).
    pub async fn undo_group_message(
        &self,
        group_id: &str,
        msg_id: &str,
        cli_msg_id: &str,
    ) -> Result<serde_json::Value> {
        let clean_gid = clean_group_id_str(group_id);
        let resp = self
            .client()
            .undo_e2ee_group_message(&clean_gid, msg_id, cli_msg_id)
            .await?;
        if !response_has_zero_err(&resp) {
            let code = extract_response_err_code(&resp).unwrap_or(-1);
            return Err(anyhow!("E2EE group undo rejected with err={code}"));
        }
        Ok(resp)
    }

    /// Recalls multiple sent E2EE group messages (`/api/e2ee/pc/group/multiUndoMsg`).
    pub async fn multi_undo_group_messages(
        &self,
        group_id: &str,
        targets: &[UndoTarget],
    ) -> Result<serde_json::Value> {
        let clean_gid = clean_group_id_str(group_id);
        let resp = self
            .client()
            .multi_undo_e2ee_group_messages(&clean_gid, targets)
            .await?;
        if !response_has_zero_err(&resp) {
            let code = extract_response_err_code(&resp).unwrap_or(-1);
            return Err(anyhow!("E2EE group multi-undo rejected with err={code}"));
        }
        Ok(resp)
    }

    /// Deletes E2EE group messages (`/api/e2ee/pc/group/deleteMsg`).
    pub async fn delete_group_message(
        &self,
        group_id: &str,
        targets: &[DeleteMessageTarget],
        only_me: bool,
    ) -> Result<serde_json::Value> {
        let clean_gid = clean_group_id_str(group_id);
        let resp = self
            .client()
            .delete_e2ee_group_message(&clean_gid, targets, only_me)
            .await?;
        if !response_has_zero_err(&resp) {
            let code = extract_response_err_code(&resp).unwrap_or(-1);
            return Err(anyhow!("E2EE group delete rejected with err={code}"));
        }
        Ok(resp)
    }

    /// Deletes an E2EE group conversation (`/api/e2ee/pc/group/deleteConv`).
    pub async fn delete_group_conversation(
        &self,
        group_id: &str,
        last_cli_msg_id: &str,
        last_global_msg_id: &str,
        owner_id: &str,
    ) -> Result<serde_json::Value> {
        let clean_gid = clean_group_id_str(group_id);
        let resp = self
            .client()
            .delete_e2ee_group_conversation(
                &clean_gid,
                last_cli_msg_id,
                last_global_msg_id,
                owner_id,
            )
            .await?;
        if !response_has_zero_err(&resp) {
            let code = extract_response_err_code(&resp).unwrap_or(-1);
            return Err(anyhow!(
                "E2EE group delete conversation rejected with err={code}"
            ));
        }
        Ok(resp)
    }

    /// Sends E2EE group delivery receipts (`/api/e2ee/pc/t/group/delivered`).
    pub async fn send_group_delivered_acks(
        &self,
        items: &[serde_json::Value],
    ) -> Result<serde_json::Value> {
        let resp = self.client().send_e2ee_group_delivered(items).await?;
        if !response_has_zero_err(&resp) {
            let code = extract_response_err_code(&resp).unwrap_or(-1);
            return Err(anyhow!(
                "E2EE group delivered ACK rejected with err={code}"
            ));
        }
        Ok(resp)
    }

    /// Sends E2EE group seen receipts (`/api/e2ee/pc/t/group/seen`).
    pub async fn send_group_seen_acks(
        &self,
        items: &[serde_json::Value],
    ) -> Result<serde_json::Value> {
        let resp = self.client().send_e2ee_group_seen(items).await?;
        if !response_has_zero_err(&resp) {
            let code = extract_response_err_code(&resp).unwrap_or(-1);
            return Err(anyhow!("E2EE group seen ACK rejected with err={code}"));
        }
        Ok(resp)
    }

    /// Processes `WsEvent::E2eeDeliveryAcks`, advancing DB delivery/seen state strictly on `err == 0`,
    /// resending failed targets (`err != 0` or `errC != 0`) using `fDI` / `failedAddress`,
    /// redistributing Group Sender Keys on group decrypt failures (`554` / `519` / `558`), and
    /// pruning `518`/`519` ACKs in chunks of 5.
    pub async fn handle_delivery_acks(
        &self,
        cmd: u16,
        is_group: bool,
        items: &[serde_json::Value],
    ) -> Result<usize> {
        if items.is_empty() {
            return Ok(0);
        }
        if is_group || matches!(cmd, 554 | 519 | 558) {
            return self.handle_group_delivery_acks(cmd, items).await;
        }

        let mut resent = 0usize;
        let mut queue_518_entries = Vec::new();
        let now_ms = Utc::now().timestamp_millis();
        let my_uid = self.my_uid();

        for item in items {
            if cmd == 518 {
                queue_518_entries.push(item.clone());
            }

            let parsed_ack = serde_json::from_value::<E2eeDeliveredItem>(item.clone()).ok();
            let err_opt = parsed_ack
                .as_ref()
                .and_then(|a| a.err)
                .or_else(|| json_i64(item.get("err")).map(|v| v as i32));
            let err_c_opt = parsed_ack
                .as_ref()
                .and_then(|a| a.err_c)
                .or_else(|| json_i64(item.get("errC").or_else(|| item.get("err_c"))).map(|v| v as i32));

            let has_err =
                err_opt.is_some_and(|e| e != 0) || err_c_opt.is_some_and(|e| e != 0);

            if !has_err {
                let is_seen = json_bool_or_int(item.get("seen"));
                let target_state = if is_seen {
                    delivery_state::SEEN
                } else {
                    delivery_state::DELIVERED
                };
                if let Some(ref ack) = parsed_ack {
                    let peer_uid = resolve_ack_peer_uid(&my_uid, ack);
                    let target_id = resolve_ack_target_msg_id(ack);
                    if !peer_uid.is_empty() && !target_id.is_empty() {
                        let _ = self.inner.db.mark_delivered_or_seen(
                            &peer_uid,
                            thread_type::USER,
                            target_id,
                            target_state,
                        );
                    }
                } else {
                    let gmi = json_str(item, "rGmi")
                        .or_else(|| json_str(item, "gmi"))
                        .or_else(|| json_str(item, "cmi"))
                        .unwrap_or_default();
                    let di = json_str(item, "di")
                        .or_else(|| json_str(item, "si"))
                        .unwrap_or_default();
                    if !di.is_empty() && di != "0" && di != my_uid && !gmi.is_empty() {
                        let _ = self.inner.db.mark_delivered_or_seen(
                            &di,
                            thread_type::USER,
                            &gmi,
                            target_state,
                        );
                    }
                }
                continue;
            }

            let Some(cid) = parsed_ack
                .as_ref()
                .and_then(|a| a.cli_msg_id.trim().parse::<i64>().ok())
                .or_else(|| {
                    json_i64(
                        item.get("cmi")
                            .or_else(|| item.get("cliMsgId"))
                            .or_else(|| item.get("clientId")),
                    )
                })
            else {
                continue;
            };

            let cached = {
                let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
                cache.prune_expired(now_ms);
                let Some(entry) = cache.sent_messages.get_mut(&cid) else {
                    continue;
                };
                if entry.resend_attempts >= MAX_RESEND_ATTEMPTS {
                    continue;
                }
                entry.resend_attempts += 1;
                entry.clone()
            };

            let mut failed_targets = parse_failed_addresses(item.get("failedAddress"));
            if failed_targets.is_empty() {
                let dest = parsed_ack
                    .as_ref()
                    .map(|a| resolve_ack_peer_uid(&my_uid, a))
                    .filter(|s| !s.is_empty())
                    .or_else(|| json_str(item, "di").or_else(|| json_str(item, "destId")))
                    .filter(|s| !s.is_empty() && s != "0")
                    .unwrap_or_else(|| cached.peer_uid.clone());
                let fdi_dev = parsed_ack
                    .as_ref()
                    .and_then(|a| a.from_device_id.as_deref())
                    .and_then(|s| s.trim().parse::<i32>().ok())
                    .or_else(|| {
                        json_i64(
                            item.get("fDI")
                                .or_else(|| item.get("from_device_id"))
                                .or_else(|| item.get("deviceId")),
                        )
                        .map(|d| d as i32)
                    });
                if let Some(dev) = fdi_dev {
                    failed_targets.push((dest, dev));
                }
            }
            if failed_targets.is_empty() {
                failed_targets = ALL_DEVICE_IDS
                    .into_iter()
                    .map(|dev| (cached.peer_uid.clone(), dev))
                    .collect();
            }

            let target_refs: Vec<(&str, i32)> = failed_targets
                .iter()
                .map(|(u, d)| (u.as_str(), *d))
                .collect();
            let _ = self
                .ensure_sessions_with_options(&target_refs, 1, 0, 0, true)
                .await;

            let active_targets: Vec<(String, i32)> = failed_targets
                .into_iter()
                .filter(|(u, d)| {
                    let addr = Self::session_identifier(u, *d);
                    self.inner
                        .db
                        .get_e2ee_session(&addr)
                        .ok()
                        .flatten()
                        .and_then(|s| SessionRecord::from_json_str(&s).ok())
                        .is_some_and(|rec| rec.has_open_session())
                })
                .collect();
            if active_targets.is_empty() {
                continue;
            }

            let lp = match self.build_list_params_for_kind(&active_targets, &cached.kind) {
                Ok(lp) => lp,
                Err(err) => {
                    tracing::debug!(
                        cid,
                        error = %err,
                        "Failed to build resend listParams for delivery NACK; continuing batch"
                    );
                    continue;
                }
            };
            let resend_res = self
                .execute_send_endpoint(&cached.peer_uid, cached.client_id, &cached.kind, lp)
                .await;
            if let Ok(resp) = resend_res
                && response_has_zero_err(&resp)
            {
                resent += 1;
            }
        }

        let ws = self.ws();
        for chunk in queue_518_entries.chunks(ACK_DELETE_CHUNK_SIZE) {
            let _ = ws
                .e2ee_delete_queue_ack(false, chunk.to_vec())
                .await;
        }

        Ok(resent)
    }

    async fn handle_group_delivery_acks(
        &self,
        cmd: u16,
        items: &[serde_json::Value],
    ) -> Result<usize> {
        let mut redistributed = 0usize;
        let mut queue_558_entries = Vec::new();
        let now_ms = Utc::now().timestamp_millis();
        let (my_uid, our_device_id) = self.uid_and_device();

        for item in items {
            if cmd == 519 {
                queue_558_entries.push(item.clone());
            }
            let err_opt = json_i64(item.get("err")).map(|v| v as i32);
            let err_c_opt =
                json_i64(item.get("errC").or_else(|| item.get("err_c"))).map(|v| v as i32);
            let has_err = err_opt.is_some_and(|e| e != 0) || err_c_opt.is_some_and(|e| e != 0);

            let group_id = json_str(item, "groupId")
                .or_else(|| json_str(item, "grid"))
                .or_else(|| json_str(item, "di"))
                .map(|s| clean_group_id_str(&s))
                .unwrap_or_default();

            if !has_err {
                let is_seen = json_bool_or_int(item.get("seen"));
                let target_state = if is_seen {
                    delivery_state::SEEN
                } else {
                    delivery_state::DELIVERED
                };
                let target_id =
                    first_non_empty_json_id(item, &["rGmi", "gmi", "msgId", "cmi"]);
                let cli_id =
                    first_non_empty_json_id(item, &["cmi", "cliMsgId", "clientId"]);
                let lookup_id = if !target_id.is_empty() {
                    target_id.as_str()
                } else {
                    cli_id.as_str()
                };
                if !group_id.is_empty() && !lookup_id.is_empty() {
                    let _ = self.inner.db.mark_delivered_or_seen(
                        &group_id,
                        thread_type::GROUP,
                        lookup_id,
                        target_state,
                    );
                    if is_seen {
                        let reader_uids = extract_group_ack_reader_uids(item, &my_uid, true);
                        if !reader_uids.is_empty() {
                            let _ = self.inner.db.merge_message_seen_uids(
                                &group_id,
                                thread_type::GROUP,
                                &target_id,
                                &cli_id,
                                &reader_uids,
                            );
                        }
                    }
                }
                continue;
            }

            if cmd == 554 && !group_id.is_empty() {
                queue_558_entries.push(item.clone());
            }

            if group_id.is_empty() || !self.has_own_sender_key(&group_id, &my_uid) {
                continue;
            }

            let mut target_uids = Vec::new();
            if let Some(arr) = item.get("deliveredUids").and_then(|v| v.as_array()) {
                for entry in arr {
                    if let Some(u) = extract_uid_entry(entry)
                        && u != "0"
                    {
                        target_uids.push(u);
                    }
                }
            }
            if target_uids.is_empty()
                && let Some(u) = json_str(item, "si")
                    .or_else(|| json_str(item, "uid"))
                    .filter(|s| !s.is_empty() && s != "0")
            {
                target_uids.push(u);
            }

            let dev = json_i64(
                item.get("deviceId")
                    .or_else(|| item.get("fDI"))
                    .or_else(|| item.get("from_device_id")),
            )
            .map(|d| d as i32);

            let mut targets: Vec<(String, Vec<i32>)> = Vec::new();
            let mut seen_uids = HashSet::new();
            for uid in target_uids {
                if !seen_uids.insert(uid.clone()) {
                    continue;
                }
                let devs = if uid == my_uid {
                    match dev {
                        Some(d) if d >= 0 && d != our_device_id => vec![d],
                        Some(_) => Vec::new(),
                        None => self.other_own_devices(),
                    }
                } else {
                    match dev {
                        Some(d) if d >= 0 => vec![d],
                        _ => self.active_devices_for_uid(&uid),
                    }
                };
                if !devs.is_empty() {
                    targets.push((uid, devs));
                }
            }
            if !seen_uids.contains(&my_uid) && !my_uid.is_empty() {
                let own_other = self.other_own_devices();
                if !own_other.is_empty() {
                    targets.push((my_uid.clone(), own_other));
                }
            }

            let mut item_recovered = false;
            if !targets.is_empty() {
                let (_, own_dist) = self.load_or_create_own_sender_key(&group_id, false)?;
                if let Ok(sent) = self
                    .distribute_sender_key_to_members(
                        &group_id,
                        &targets,
                        GROUP_INIT_REINIT,
                        &own_dist,
                    )
                    .await
                    && sent > 0
                {
                    item_recovered = true;
                }
            }

            if let Some(cid) = json_i64(
                item.get("cmi")
                    .or_else(|| item.get("cliMsgId"))
                    .or_else(|| item.get("clientId")),
            ) {
                let cached_opt = {
                    let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
                    cache.prune_expired(now_ms);
                    let key = (group_id.clone(), cid);
                    match cache.sent_group_messages.get_mut(&key) {
                        Some(entry) if entry.resend_attempts < MAX_GROUP_RESEND_ATTEMPTS => {
                            entry.resend_attempts += 1;
                            Some(entry.clone())
                        }
                        _ => None,
                    }
                };
                if let Some(cached) = cached_opt {
                    match self.build_group_payload_for_kind(&cached.group_id, &cached.kind) {
                        Ok(payload) => {
                            if let Ok(resp) = self
                                .execute_group_send_endpoint(
                                    &cached.group_id,
                                    cached.client_id,
                                    &cached.kind,
                                    payload,
                                )
                                .await
                                && response_has_zero_err(&resp)
                            {
                                item_recovered = true;
                            }
                        }
                        Err(err) => {
                            tracing::debug!(
                                group_id = %cached.group_id,
                                cid,
                                error = %err,
                                "Failed to build resend payload for group delivery NACK; continuing batch"
                            );
                        }
                    }
                }
            }

            if item_recovered {
                redistributed += 1;
            }
        }

        let ws = self.ws();
        for chunk in queue_558_entries.chunks(ACK_DELETE_CHUNK_SIZE) {
            let _ = ws.e2ee_delete_queue_ack(true, chunk.to_vec()).await;
        }

        Ok(redistributed)
    }

    /// Decrypts `encrypted_private_key` (sent via `personal_cloud` `pcloud_info`) across own devices `[0, 1, 2]`,
    /// returning the Base64 PKCS#1 RSA private key string.
    pub fn decrypt_personal_cloud_private_key(&self, encrypted_b64: &str) -> Result<String> {
        let trimmed = encrypted_b64.trim();
        if trimmed.is_empty() {
            return Err(anyhow!("encrypted_private_key cannot be empty"));
        }

        let my_uid = self.my_uid();
        let mut last_err: Option<anyhow::Error> = None;
        for dev in ALL_DEVICE_IDS {
            let addr = Self::session_identifier(&my_uid, dev);
            match self.decrypt_signal_payload_for_addr(&addr, trimmed) {
                Ok(outcome) => {
                    if let Ok(utf8) = String::from_utf8(outcome.plaintext.clone()) {
                        let cleaned = utf8.trim().trim_matches('"').trim().to_string();
                        if !cleaned.is_empty() && decode_wire_b64(&cleaned).is_ok() {
                            return Ok(cleaned);
                        }
                    }
                    if outcome.plaintext.starts_with(&[0x30]) {
                        return Ok(encode_wire_b64(&outcome.plaintext));
                    }
                    return String::from_utf8(outcome.plaintext)
                        .map(|s| s.trim().to_string())
                        .map_err(|e| {
                            anyhow!("Decrypted personal cloud key is not valid UTF-8/DER: {e}")
                        });
                }
                Err(err) => last_err = Some(err),
            }
        }

        Err(last_err.unwrap_or_else(|| {
            anyhow!("Unable to decrypt personal cloud private key across self devices")
        }))
    }

    async fn collect_fanout_targets(&self, peer_uid: &str) -> Result<Vec<(String, i32)>> {
        let my_uid = self.my_uid();
        let mut requested = Vec::new();
        for dev in ALL_DEVICE_IDS {
            requested.push((peer_uid, dev));
        }
        let own_other = self.other_own_devices();
        for &dev in &own_other {
            requested.push((my_uid.as_str(), dev));
        }
        let _ = self.ensure_sessions_for_targets(&requested, 0, 0).await;

        let mut peer_targets = Vec::new();
        for dev in self.active_devices_for_uid(peer_uid) {
            let addr = Self::session_identifier(peer_uid, dev);
            if self.has_open_session(&addr) {
                peer_targets.push((peer_uid.to_string(), dev));
            }
        }
        if peer_targets.is_empty() {
            for dev in ALL_DEVICE_IDS {
                let addr = Self::session_identifier(peer_uid, dev);
                if self.has_open_session(&addr) {
                    peer_targets.push((peer_uid.to_string(), dev));
                }
            }
        }
        if peer_targets.is_empty() {
            return Err(anyhow!(
                "No open E2EE Signal session for recipient {peer_uid}"
            ));
        }

        for dev in own_other {
            let addr = Self::session_identifier(&my_uid, dev);
            if self.has_open_session(&addr) {
                peer_targets.push((my_uid.clone(), dev));
            }
        }

        Ok(peer_targets)
    }

    fn build_text_list_params(
        &self,
        targets: &[(String, i32)],
        text: &str,
        ttl: u64,
    ) -> Result<Vec<serde_json::Value>> {
        let (our_ik, our_reg_id) = self.load_our_identity();
        let now_ms = Utc::now().timestamp_millis();
        let mut list_params = Vec::with_capacity(targets.len());

        for (uid, dev) in targets {
            let (wt, cipher_b64, remote_reg) =
                self.encrypt_for_target(uid, *dev, text.as_bytes(), &our_ik, our_reg_id, now_ms)?;
            list_params.push(serde_json::json!({
                "uid": uid,
                "deviceId": dev,
                "e2eeType": wt,
                "registrationId": remote_reg,
                "content": cipher_b64,
                "ttl": ttl,
            }));
        }
        Ok(list_params)
    }

    fn build_reply_list_params(
        &self,
        targets: &[(String, i32)],
        text: &str,
        quote: &SendMessageQuote,
        ttl: u64,
    ) -> Result<Vec<serde_json::Value>> {
        let (our_ik, our_reg_id) = self.load_our_identity();
        let now_ms = Utc::now().timestamp_millis();
        let mut list_params = Vec::with_capacity(targets.len());
        let qmsg_plain = match &quote.content {
            serde_json::Value::String(s) => s.clone(),
            _ => String::new(),
        };
        let qmsg_attach_plain = build_quote_attach_value(quote);

        for (uid, dev) in targets {
            let (wt, cipher_b64, remote_reg) =
                self.encrypt_for_target(uid, *dev, text.as_bytes(), &our_ik, our_reg_id, now_ms)?;
            let qmsg_cipher = if qmsg_plain.is_empty() {
                String::new()
            } else {
                let (_, qc, _) = self.encrypt_for_target(
                    uid,
                    *dev,
                    qmsg_plain.as_bytes(),
                    &our_ik,
                    our_reg_id,
                    now_ms,
                )?;
                qc
            };

            let mut entry = serde_json::json!({
                "uid": uid,
                "deviceId": dev,
                "e2eeType": wt,
                "registrationId": remote_reg,
                "content": cipher_b64,
                "ttl": ttl,
                "qmsgOwner": quote.uid_from,
                "qmsgId": quote.msg_id,
                "qmsgCliId": quote.cli_msg_id,
                "qmsgType": map_msg_type_to_cli(&quote.msg_type),
                "qmsgTs": quote.ts,
                "qmsg": qmsg_cipher,
                "qmsgTTL": quote.ttl,
            });
            if let Some(ref attach_val) = qmsg_attach_plain {
                let (enc_attach_val, _, _) = self.encrypt_json_fields_for_target(
                    attach_val.clone(),
                    uid,
                    *dev,
                    &our_ik,
                    our_reg_id,
                    now_ms,
                )?;
                if let Some(obj) = entry.as_object_mut() {
                    obj.insert(
                        "qmsgAttach".to_string(),
                        serde_json::Value::String(enc_attach_val.to_string()),
                    );
                }
            }
            list_params.push(entry);
        }
        Ok(list_params)
    }

    fn build_sticker_list_params(
        &self,
        targets: &[(String, i32)],
        sticker: &SendStickerPayload,
        ttl: u64,
    ) -> Result<Vec<serde_json::Value>> {
        let (our_ik, our_reg_id) = self.load_our_identity();
        let now_ms = Utc::now().timestamp_millis();
        let payload = serde_json::json!({
            "id": sticker.id,
            "catId": sticker.cate_id,
            "type": sticker.sticker_type,
        })
        .to_string();
        let mut list_params = Vec::with_capacity(targets.len());

        for (uid, dev) in targets {
            let (wt, cipher_b64, remote_reg) = self.encrypt_for_target(
                uid,
                *dev,
                payload.as_bytes(),
                &our_ik,
                our_reg_id,
                now_ms,
            )?;
            list_params.push(serde_json::json!({
                "uid": uid,
                "deviceId": dev,
                "e2eeType": wt,
                "registrationId": remote_reg,
                "content": cipher_b64,
                "stickerId": sticker.id,
                "cateId": sticker.cate_id,
                "type": sticker.sticker_type,
                "ttl": ttl,
            }));
        }
        Ok(list_params)
    }

    #[cfg(test)]
    fn build_photo_list_params(
        &self,
        targets: &[(String, i32)],
        uploaded: &UploadedImage,
        desc: &str,
        e2esession_b64: Option<&str>,
        ttl: u64,
        properties: Option<&serde_json::Value>,
    ) -> Result<Vec<serde_json::Value>> {
        self.build_photo_list_params_with_layout(
            targets,
            uploaded,
            desc,
            e2esession_b64,
            ttl,
            properties,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build_photo_list_params_with_layout(
        &self,
        targets: &[(String, i32)],
        uploaded: &UploadedImage,
        desc: &str,
        e2esession_b64: Option<&str>,
        ttl: u64,
        properties: Option<&serde_json::Value>,
        group_layout: Option<&E2eePhotoGroupLayout>,
    ) -> Result<Vec<serde_json::Value>> {
        let (our_ik, our_reg_id) = self.load_our_identity();
        let now_ms = Utc::now().timestamp_millis();
        let mut list_params = Vec::with_capacity(targets.len());
        let active_gl = group_layout
            .filter(|g| g.total_item_in_group > 1 && !g.group_layout_id.is_empty());
        let prm_plain = active_gl.map(|gl| build_e2ee_photo_prm_json(uploaded, gl));

        for (uid, dev) in targets {
            let (normal_url, wt, remote_reg) = self.encrypt_url_session_for_target(
                &uploaded.normal_url,
                e2esession_b64,
                uid,
                *dev,
                &our_ik,
                our_reg_id,
                now_ms,
            )?;
            let (hd_url, hd_wt, hd_reg) = self.encrypt_url_session_for_target(
                &uploaded.hd_url,
                e2esession_b64,
                uid,
                *dev,
                &our_ik,
                our_reg_id,
                now_ms,
            )?;
            let (thumb_url, thumb_wt, thumb_reg) = self.encrypt_url_session_for_target(
                &uploaded.thumb_url,
                e2esession_b64,
                uid,
                *dev,
                &our_ik,
                our_reg_id,
                now_ms,
            )?;

            let mut final_wt = wt.max(hd_wt).max(thumb_wt);
            let mut final_reg = if remote_reg > 0 {
                remote_reg
            } else if hd_reg > 0 {
                hd_reg
            } else {
                thumb_reg
            };

            let enc_desc = if !desc.is_empty() {
                let (d_wt, d_b64, d_reg) =
                    self.encrypt_for_target(uid, *dev, desc.as_bytes(), &our_ik, our_reg_id, now_ms)?;
                final_wt = d_wt;
                final_reg = d_reg;
                d_b64
            } else {
                String::new()
            };

            let enc_prm = if let Some(ref plain) = prm_plain {
                let (p_wt, p_b64, p_reg) = self.encrypt_for_target(
                    uid,
                    *dev,
                    plain.as_bytes(),
                    &our_ik,
                    our_reg_id,
                    now_ms,
                )?;
                final_wt = final_wt.max(p_wt);
                if p_reg > 0 {
                    final_reg = p_reg;
                }
                Some(p_b64)
            } else {
                None
            };

            let mut item = build_photo_payload_object(
                uploaded,
                normal_url,
                hd_url,
                thumb_url,
                enc_desc,
                ttl,
                properties,
                active_gl,
                enc_prm,
            )?;
            item.insert("uid".to_string(), serde_json::json!(uid));
            item.insert("deviceId".to_string(), serde_json::json!(dev));
            item.insert("e2eeType".to_string(), serde_json::json!(final_wt));
            item.insert("registrationId".to_string(), serde_json::json!(final_reg));
            list_params.push(serde_json::Value::Object(item));
        }
        Ok(list_params)
    }

    fn build_file_list_params(
        &self,
        targets: &[(String, i32)],
        uploaded: &UploadedFile,
        e2esession_b64: Option<&str>,
        ttl: u64,
    ) -> Result<Vec<serde_json::Value>> {
        let (our_ik, our_reg_id) = self.load_our_identity();
        let now_ms = Utc::now().timestamp_millis();
        let ext = uploaded
            .file_name
            .rsplit('.')
            .next()
            .filter(|_| uploaded.file_name.contains('.'))
            .unwrap_or("")
            .to_ascii_lowercase();
        let mut list_params = Vec::with_capacity(targets.len());

        for (uid, dev) in targets {
            let (wt, enc_name, remote_reg) = self.encrypt_for_target(
                uid,
                *dev,
                uploaded.file_name.as_bytes(),
                &our_ik,
                our_reg_id,
                now_ms,
            )?;
            let (file_url, _, _) = self.encrypt_url_session_for_target(
                &uploaded.file_url,
                e2esession_b64,
                uid,
                *dev,
                &our_ik,
                our_reg_id,
                now_ms,
            )?;

            list_params.push(serde_json::json!({
                "uid": uid,
                "deviceId": dev,
                "e2eeType": wt,
                "registrationId": remote_reg,
                "fileId": uploaded.file_id,
                "checksum": uploaded.checksum,
                "checksumSha": "",
                "extension": ext,
                "totalSize": uploaded.total_size,
                "fileName": enc_name,
                "fileUrl": file_url,
                "fType": 1,
                "fileCount": 0,
                "fdata": "{}",
                "zsource": -1,
                "ttl": ttl,
            }));
        }
        Ok(list_params)
    }

    fn build_link_list_params(
        &self,
        targets: &[(String, i32)],
        options: &SendLinkOptions,
        parsed: &ParsedLink,
        ttl: u64,
    ) -> Result<Vec<serde_json::Value>> {
        let (our_ik, our_reg_id) = self.load_our_identity();
        let now_ms = Utc::now().timestamp_millis();

        let msg_text = match options.msg.as_deref().map(str::trim) {
            Some(m) if !m.is_empty() => {
                if m.contains(&options.link) {
                    m.to_string()
                } else {
                    format!("{m} {}", options.link)
                }
            }
            _ => options.link.clone(),
        };
        let href = if parsed.href.is_empty() {
            options.link.clone()
        } else {
            parsed.href.clone()
        };
        let title = if parsed.title.is_empty() {
            href.clone()
        } else {
            parsed.title.clone()
        };
        let link_type = if parsed.media.media_type > 0 {
            parsed.media.media_type
        } else {
            2
        };
        let media_val = serde_json::to_value(&parsed.media).unwrap_or_default();

        let mut list_params = Vec::with_capacity(targets.len());
        for (uid, dev) in targets {
            let (wt, enc_msg, remote_reg) = self.encrypt_for_target(
                uid,
                *dev,
                msg_text.as_bytes(),
                &our_ik,
                our_reg_id,
                now_ms,
            )?;
            let (_, enc_href, _) =
                self.encrypt_for_target(uid, *dev, href.as_bytes(), &our_ik, our_reg_id, now_ms)?;
            let (_, enc_title, _) = self.encrypt_for_target(
                uid,
                *dev,
                title.as_bytes(),
                &our_ik,
                our_reg_id,
                now_ms,
            )?;
            let enc_desc = if parsed.desc.is_empty() {
                String::new()
            } else {
                let (_, d, _) = self.encrypt_for_target(
                    uid,
                    *dev,
                    parsed.desc.as_bytes(),
                    &our_ik,
                    our_reg_id,
                    now_ms,
                )?;
                d
            };
            let enc_thumb = if parsed.thumb.is_empty() {
                String::new()
            } else {
                let (_, t, _) = self.encrypt_for_target(
                    uid,
                    *dev,
                    parsed.thumb.as_bytes(),
                    &our_ik,
                    our_reg_id,
                    now_ms,
                )?;
                t
            };
            let (enc_media, _, _) = self.encrypt_json_fields_for_target(
                media_val.clone(),
                uid,
                *dev,
                &our_ik,
                our_reg_id,
                now_ms,
            )?;

            list_params.push(serde_json::json!({
                "uid": uid,
                "deviceId": dev,
                "e2eeType": wt,
                "registrationId": remote_reg,
                "msg": enc_msg,
                "href": enc_href,
                "src": parsed.src,
                "title": enc_title,
                "desc": enc_desc,
                "thumb": enc_thumb,
                "type": link_type,
                "media": enc_media.to_string(),
                "ttl": ttl,
            }));
        }
        Ok(list_params)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_gif_list_params(
        &self,
        targets: &[(String, i32)],
        uploaded: &UploadedFile,
        thumb_url: &str,
        msg: &str,
        width: u32,
        height: u32,
        e2esession_b64: Option<&str>,
        ttl: u64,
    ) -> Result<Vec<serde_json::Value>> {
        let (our_ik, our_reg_id) = self.load_our_identity();
        let now_ms = Utc::now().timestamp_millis();
        let mut list_params = Vec::with_capacity(targets.len());

        for (uid, dev) in targets {
            let (wt, enc_name, remote_reg) = self.encrypt_for_target(
                uid,
                *dev,
                uploaded.file_name.as_bytes(),
                &our_ik,
                our_reg_id,
                now_ms,
            )?;
            let (gif_href, _, _) = self.encrypt_url_session_for_target(
                &uploaded.file_url,
                e2esession_b64,
                uid,
                *dev,
                &our_ik,
                our_reg_id,
                now_ms,
            )?;
            let raw_thumb = if thumb_url.trim().is_empty() {
                uploaded.file_url.as_str()
            } else {
                thumb_url
            };
            let (enc_thumb, _, _) = self.encrypt_url_session_for_target(
                raw_thumb,
                e2esession_b64,
                uid,
                *dev,
                &our_ik,
                our_reg_id,
                now_ms,
            )?;
            let enc_msg = if msg.is_empty() {
                String::new()
            } else {
                let (_, m, _) = self.encrypt_for_target(
                    uid,
                    *dev,
                    msg.as_bytes(),
                    &our_ik,
                    our_reg_id,
                    now_ms,
                )?;
                m
            };

            list_params.push(serde_json::json!({
                "uid": uid,
                "deviceId": dev,
                "e2eeType": wt,
                "registrationId": remote_reg,
                "fileId": uploaded.file_id,
                "fileName": enc_name,
                "msg": enc_msg,
                "href": gif_href,
                "thumb": enc_thumb,
                "width": width,
                "height": height,
                "totalSize": uploaded.total_size,
                "checksum": uploaded.checksum,
                "type": 1,
                "ttl": ttl,
            }));
        }
        Ok(list_params)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_video_list_params(
        &self,
        targets: &[(String, i32)],
        video_url: &str,
        thumb_url: &str,
        title: &str,
        width: u32,
        height: u32,
        duration_ms: i64,
        file_size: u64,
        e2esession_b64: Option<&str>,
        thumb_e2esession_b64: Option<&str>,
        ttl: u64,
    ) -> Result<Vec<serde_json::Value>> {
        let (our_ik, our_reg_id) = self.load_our_identity();
        let now_ms = Utc::now().timestamp_millis();
        let mut list_params = Vec::with_capacity(targets.len());

        for (uid, dev) in targets {
            let (enc_video_url, mut wt, mut remote_reg) = self.encrypt_url_session_for_target(
                video_url,
                e2esession_b64,
                uid,
                *dev,
                &our_ik,
                our_reg_id,
                now_ms,
            )?;
            let (enc_thumb_url, t_wt, t_reg) = if thumb_url.trim().is_empty() {
                (String::new(), WIRE_TYPE_WHISPER, 0)
            } else {
                self.encrypt_url_session_for_target(
                    thumb_url,
                    thumb_e2esession_b64,
                    uid,
                    *dev,
                    &our_ik,
                    our_reg_id,
                    now_ms,
                )?
            };
            wt = wt.max(t_wt);
            if remote_reg == 0 {
                remote_reg = t_reg;
            }
            let effective_title = if title.trim().is_empty() {
                "video.mp4"
            } else {
                title
            };
            let (t_wt2, enc_title, t_reg2) = self.encrypt_for_target(
                uid,
                *dev,
                effective_title.as_bytes(),
                &our_ik,
                our_reg_id,
                now_ms,
            )?;
            wt = wt.max(t_wt2);
            if remote_reg == 0 {
                remote_reg = t_reg2;
            }

            let params_str = serde_json::json!({
                "duration": duration_ms,
                "width": width,
                "height": height,
                "fileSize": file_size,
            })
            .to_string();

            list_params.push(serde_json::json!({
                "uid": uid,
                "deviceId": dev,
                "e2eeType": wt,
                "registrationId": remote_reg,
                "title": enc_title,
                "videoUrl": enc_video_url,
                "thumbUrl": enc_thumb_url,
                "duration": duration_ms,
                "width": width,
                "height": height,
                "fileSize": file_size,
                "params": params_str,
                "ttl": ttl,
            }));
        }
        Ok(list_params)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_voice_list_params(
        &self,
        targets: &[(String, i32)],
        voice_url: &str,
        title: &str,
        duration_ms: i64,
        file_size: u64,
        e2esession_b64: Option<&str>,
        ttl: u64,
    ) -> Result<Vec<serde_json::Value>> {
        let (our_ik, our_reg_id) = self.load_our_identity();
        let now_ms = Utc::now().timestamp_millis();
        let mut list_params = Vec::with_capacity(targets.len());

        for (uid, dev) in targets {
            let (enc_voice_url, mut wt, mut remote_reg) = self.encrypt_url_session_for_target(
                voice_url,
                e2esession_b64,
                uid,
                *dev,
                &our_ik,
                our_reg_id,
                now_ms,
            )?;
            let effective_title = if title.trim().is_empty() {
                "voice.m4a"
            } else {
                title
            };
            let (t_wt, enc_title, t_reg) = self.encrypt_for_target(
                uid,
                *dev,
                effective_title.as_bytes(),
                &our_ik,
                our_reg_id,
                now_ms,
            )?;
            wt = wt.max(t_wt);
            if remote_reg == 0 {
                remote_reg = t_reg;
            }

            let params_str = serde_json::json!({
                "duration": duration_ms,
                "fileSize": file_size,
            })
            .to_string();

            list_params.push(serde_json::json!({
                "uid": uid,
                "deviceId": dev,
                "e2eeType": wt,
                "registrationId": remote_reg,
                "title": enc_title,
                "voiceUrl": enc_voice_url,
                "duration": duration_ms,
                "fileSize": file_size,
                "params": params_str,
                "ttl": ttl,
            }));
        }
        Ok(list_params)
    }

    fn build_contact_list_params(
        &self,
        targets: &[(String, i32)],
        contact_uid: &str,
        contact_name: &str,
        avatar_url: &str,
        ttl: u64,
    ) -> Result<Vec<serde_json::Value>> {
        let (our_ik, our_reg_id) = self.load_our_identity();
        let now_ms = Utc::now().timestamp_millis();
        let display_name = if contact_name.trim().is_empty() {
            contact_uid
        } else {
            contact_name.trim()
        };
        let mut list_params = Vec::with_capacity(targets.len());

        for (uid, dev) in targets {
            let (wt, enc_title, remote_reg) = self.encrypt_for_target(
                uid,
                *dev,
                display_name.as_bytes(),
                &our_ik,
                our_reg_id,
                now_ms,
            )?;
            let enc_thumb = if avatar_url.trim().is_empty() {
                String::new()
            } else {
                let (_, t, _) = self.encrypt_for_target(
                    uid,
                    *dev,
                    avatar_url.trim().as_bytes(),
                    &our_ik,
                    our_reg_id,
                    now_ms,
                )?;
                t
            };
            list_params.push(serde_json::json!({
                "uid": uid,
                "deviceId": dev,
                "e2eeType": wt,
                "registrationId": remote_reg,
                "contactId": contact_uid,
                "title": enc_title,
                "thumb": enc_thumb,
                "action": "recommened.userinfo",
                "qrCodeUrl": "",
                "oaShortLink": "",
                "ttl": ttl,
            }));
        }
        Ok(list_params)
    }

    fn build_forward_list_params(
        &self,
        targets: &[(String, i32)],
        content: &serde_json::Value,
        ttl: u64,
    ) -> Result<Vec<serde_json::Value>> {
        let (our_ik, our_reg_id) = self.load_our_identity();
        let now_ms = Utc::now().timestamp_millis();
        let mut list_params = Vec::with_capacity(targets.len());

        for (uid, dev) in targets {
            match content {
                serde_json::Value::String(text) => {
                    let (wt, cipher_b64, remote_reg) = self.encrypt_for_target(
                        uid,
                        *dev,
                        text.as_bytes(),
                        &our_ik,
                        our_reg_id,
                        now_ms,
                    )?;
                    list_params.push(serde_json::json!({
                        "uid": uid,
                        "deviceId": dev,
                        "e2eeType": wt,
                        "registrationId": remote_reg,
                        "content": cipher_b64,
                        "ttl": ttl,
                    }));
                }
                serde_json::Value::Object(_) => {
                    let (enc_val, wt, remote_reg) = self.encrypt_json_fields_for_target(
                        content.clone(),
                        uid,
                        *dev,
                        &our_ik,
                        our_reg_id,
                        now_ms,
                    )?;
                    let mut map = enc_val.as_object().cloned().unwrap_or_default();
                    map.insert("uid".to_string(), serde_json::json!(uid));
                    map.insert("deviceId".to_string(), serde_json::json!(dev));
                    map.insert("e2eeType".to_string(), serde_json::json!(wt));
                    map.insert("registrationId".to_string(), serde_json::json!(remote_reg));
                    map.insert("ttl".to_string(), serde_json::json!(ttl));
                    list_params.push(serde_json::Value::Object(map));
                }
                other => {
                    let serialized = other.to_string();
                    let (wt, cipher_b64, remote_reg) = self.encrypt_for_target(
                        uid,
                        *dev,
                        serialized.as_bytes(),
                        &our_ik,
                        our_reg_id,
                        now_ms,
                    )?;
                    list_params.push(serde_json::json!({
                        "uid": uid,
                        "deviceId": dev,
                        "e2eeType": wt,
                        "registrationId": remote_reg,
                        "content": cipher_b64,
                        "ttl": ttl,
                    }));
                }
            }
        }
        Ok(list_params)
    }

    #[allow(clippy::too_many_arguments)]
    fn encrypt_url_session_for_target(
        &self,
        url_str: &str,
        explicit_sess_b64: Option<&str>,
        uid: &str,
        dev: i32,
        our_ik: &EcKeyPair,
        our_reg_id: u32,
        now_ms: i64,
    ) -> Result<(String, u8, u32)> {
        let target = EncryptTarget::Pairwise {
            uid,
            dev,
            our_ik,
            our_reg_id,
            now_ms,
        };
        self.encrypt_url_session_with_target(&target, url_str, explicit_sess_b64)
    }

    fn encrypt_url_session_for_group(
        &self,
        group_id: &str,
        url_str: &str,
        explicit_sess_b64: Option<&str>,
    ) -> Result<String> {
        let target = EncryptTarget::Group { group_id };
        let (rewritten, _, _) =
            self.encrypt_url_session_with_target(&target, url_str, explicit_sess_b64)?;
        Ok(rewritten)
    }

    fn encrypt_url_session_with_target(
        &self,
        target: &EncryptTarget<'_>,
        url_str: &str,
        explicit_sess_b64: Option<&str>,
    ) -> Result<(String, u8, u32)> {
        if url_str.trim().is_empty() {
            return Ok((String::new(), WIRE_TYPE_WHISPER, 0));
        }

        if let Some(sess_b64) = explicit_sess_b64.map(str::trim).filter(|s| !s.is_empty()) {
            let algo_ver = extract_e2esession_params(url_str)
                .map(|(_, v)| v)
                .unwrap_or(E2EE_MEDIA_ALGO_LINEAR);
            let (wt, enc_sess, remote_reg) =
                self.encrypt_bytes_with_target(target, sess_b64.as_bytes())?;
            return Ok((
                attach_e2esession_to_url(url_str, &enc_sess, algo_ver),
                wt,
                remote_reg,
            ));
        }

        if let Some((sess_val, algo_ver)) = extract_e2esession_params(url_str)
            && !looks_like_wire_for_mode(&sess_val, target.is_group())
        {
            let (wt, enc_sess, remote_reg) =
                self.encrypt_bytes_with_target(target, sess_val.as_bytes())?;
            return Ok((
                attach_e2esession_to_url(url_str, &enc_sess, algo_ver),
                wt,
                remote_reg,
            ));
        }

        Ok((url_str.to_string(), WIRE_TYPE_WHISPER, 0))
    }

    fn encrypt_json_fields_for_target(
        &self,
        val: serde_json::Value,
        uid: &str,
        dev: i32,
        our_ik: &EcKeyPair,
        our_reg_id: u32,
        now_ms: i64,
    ) -> Result<(serde_json::Value, u8, u32)> {
        let target = EncryptTarget::Pairwise {
            uid,
            dev,
            our_ik,
            our_reg_id,
            now_ms,
        };
        self.encrypt_json_fields_with_target(&target, val)
    }

    fn encrypt_json_fields_for_group(
        &self,
        group_id: &str,
        val: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let target = EncryptTarget::Group { group_id };
        let (out, _, _) = self.encrypt_json_fields_with_target(&target, val)?;
        Ok(out)
    }

    fn encrypt_json_fields_with_target(
        &self,
        target: &EncryptTarget<'_>,
        mut val: serde_json::Value,
    ) -> Result<(serde_json::Value, u8, u32)> {
        let mut final_wt = if target.is_group() {
            WIRE_TYPE_SENDER_KEY
        } else {
            WIRE_TYPE_WHISPER
        };
        let mut final_reg = 0u32;

        let Some(map) = val.as_object_mut() else {
            return Ok((val, final_wt, final_reg));
        };
        let is_group = target.is_group();

        for &field in E2EE_TEXT_FIELDS {
            if let Some(serde_json::Value::String(s)) = map.get(field)
                && !s.is_empty()
                && !looks_like_wire_for_mode(s, is_group)
            {
                let (wt, enc, reg) = self.encrypt_bytes_with_target(target, s.as_bytes())?;
                final_wt = wt;
                final_reg = reg;
                map.insert(field.to_string(), serde_json::Value::String(enc));
            }
        }

        for &url_field in E2EE_URL_FIELDS {
            if let Some(serde_json::Value::String(url_s)) = map.get(url_field)
                && !url_s.is_empty()
            {
                if extract_e2esession_params(url_s).is_some() {
                    let (rewritten, wt, reg) =
                        self.encrypt_url_session_with_target(target, url_s, None)?;
                    if reg > 0 || is_group {
                        final_wt = wt;
                        final_reg = reg;
                    }
                    map.insert(url_field.to_string(), serde_json::Value::String(rewritten));
                } else if !looks_like_wire_for_mode(url_s, is_group) {
                    let (wt, enc, reg) =
                        self.encrypt_bytes_with_target(target, url_s.as_bytes())?;
                    final_wt = wt;
                    final_reg = reg;
                    map.insert(url_field.to_string(), serde_json::Value::String(enc));
                }
            }
        }

        for nested_key in ["params", "media"] {
            if let Some(nested_val) = map.get(nested_key).cloned() {
                match nested_val {
                    serde_json::Value::String(s) => {
                        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&s)
                            && parsed.is_object()
                        {
                            let (enc_nested, wt, reg) =
                                self.encrypt_json_fields_with_target(target, parsed)?;
                            if reg > 0 || is_group {
                                final_wt = wt;
                                final_reg = reg;
                            }
                            map.insert(
                                nested_key.to_string(),
                                serde_json::Value::String(enc_nested.to_string()),
                            );
                        }
                    }
                    serde_json::Value::Object(_) => {
                        let (enc_nested, wt, reg) =
                            self.encrypt_json_fields_with_target(target, nested_val)?;
                        if reg > 0 || is_group {
                            final_wt = wt;
                            final_reg = reg;
                        }
                        map.insert(
                            nested_key.to_string(),
                            serde_json::Value::String(enc_nested.to_string()),
                        );
                    }
                    _ => {}
                }
            }
        }

        Ok((val, final_wt, final_reg))
    }

    fn encrypt_bytes_with_target(
        &self,
        target: &EncryptTarget<'_>,
        plaintext: &[u8],
    ) -> Result<(u8, String, u32)> {
        match target {
            EncryptTarget::Pairwise {
                uid,
                dev,
                our_ik,
                our_reg_id,
                now_ms,
            } => self.encrypt_for_target(uid, *dev, plaintext, our_ik, *our_reg_id, *now_ms),
            EncryptTarget::Group { group_id } => {
                let cipher_b64 = self.encrypt_for_group(group_id, plaintext)?;
                Ok((WIRE_TYPE_SENDER_KEY, cipher_b64, 0))
            }
        }
    }

    fn encrypt_for_target(
        &self,
        uid: &str,
        dev: i32,
        plaintext: &[u8],
        our_ik: &EcKeyPair,
        our_reg_id: u32,
        now_ms: i64,
    ) -> Result<(u8, String, u32)> {
        let addr = Self::session_identifier(uid, dev);
        let lock = self.acquire_ratchet_lock(&addr);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let raw_rec = self
            .inner
            .db
            .get_e2ee_session(&addr)?
            .ok_or_else(|| anyhow!("Missing E2EE session for {addr}"))?;
        let mut rec = SessionRecord::from_json_str(&raw_rec)?;
        let (wt, cipher_b64, remote_reg) =
            encrypt_message_b64(&mut rec, plaintext, our_ik, our_reg_id)?;
        self.inner
            .db
            .upsert_e2ee_session(&addr, &rec.to_json_string()?, now_ms)?;
        Ok((wt, cipher_b64, remote_reg))
    }

    fn encrypt_for_group(&self, group_id: &str, plaintext: &[u8]) -> Result<String> {
        let clean_gid = clean_group_id_str(group_id);
        let (my_uid, our_dev) = self.uid_and_device();
        let lock_key = sender_key_lock_key(&clean_gid, &my_uid, our_dev);
        let lock = self.acquire_ratchet_lock(&lock_key);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let raw_rec = self
            .inner
            .db
            .load_e2ee_sender_key_for_device(&clean_gid, &my_uid, our_dev, false)?
            .ok_or_else(|| anyhow!("Missing local SenderKeyRecord for group {clean_gid}"))?;
        let mut rec = SenderKeyRecord::from_json_str(&raw_rec)?;
        let cipher_b64 = encrypt_group_message_b64(&mut rec, plaintext)?;
        self.inner.db.store_e2ee_sender_key_for_device(
            &clean_gid,
            &my_uid,
            our_dev,
            &rec.to_json_string()?,
        )?;
        Ok(cipher_b64)
    }

    fn decrypt_for_group(
        &self,
        group_id: &str,
        sender_uid: &str,
        sender_dev: i32,
        wire_b64: &str,
    ) -> Result<Vec<u8>> {
        let clean_gid = clean_group_id_str(group_id);
        let clean_sender = sender_uid.trim();
        let lock_key = sender_key_lock_key(&clean_gid, clean_sender, sender_dev);
        let lock = self.acquire_ratchet_lock(&lock_key);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let raw_rec = self
            .inner
            .db
            .load_e2ee_sender_key_for_device(&clean_gid, clean_sender, sender_dev, true)?
            .ok_or_else(|| {
                anyhow!(
                    "Missing SenderKeyRecord for group {clean_gid}, sender {clean_sender}:{sender_dev}"
                )
            })?;
        let mut rec = SenderKeyRecord::from_json_str(&raw_rec)?;
        let plaintext = decrypt_group_message_b64(&mut rec, wire_b64)?;
        self.inner.db.store_e2ee_sender_key_for_device(
            &clean_gid,
            clean_sender,
            sender_dev,
            &rec.to_json_string()?,
        )?;
        Ok(plaintext)
    }

    fn decrypt_utf8_memo_for_target(
        &self,
        target: &DecryptTarget<'_>,
        wire_b64: &str,
        memo: &mut HashMap<String, String>,
    ) -> Result<String> {
        if let Some(cached) = memo.get(wire_b64) {
            return Ok(cached.clone());
        }
        let plain_bytes = match target {
            DecryptTarget::Pairwise { addr } => {
                self.decrypt_signal_payload_for_addr(addr, wire_b64)?
                    .plaintext
            }
            DecryptTarget::Group {
                group_id,
                sender_uid,
                sender_dev,
            } => self.decrypt_for_group(group_id, sender_uid, *sender_dev, wire_b64)?,
        };
        let utf8 = String::from_utf8(plain_bytes)
            .map_err(|e| anyhow!("Decrypted Signal payload is not valid UTF-8: {e}"))?;
        memo.insert(wire_b64.to_string(), utf8.clone());
        Ok(utf8)
    }

    fn has_own_sender_key(&self, group_id: &str, my_uid: &str) -> bool {
        let our_dev = self.device_id();
        self.inner
            .db
            .load_e2ee_sender_key_for_device(group_id, my_uid, our_dev, false)
            .ok()
            .flatten()
            .and_then(|raw| SenderKeyRecord::from_json_str(&raw).ok())
            .is_some_and(|rec| {
                rec.states
                    .first()
                    .is_some_and(|state| state.signing_key_priv.is_some())
            })
    }

    fn load_or_create_own_sender_key(
        &self,
        group_id: &str,
        rotate: bool,
    ) -> Result<(SenderKeyRecord, SenderKeyDistributionMessage)> {
        let clean_gid = clean_group_id_str(group_id);
        let (my_uid, our_dev) = self.uid_and_device();
        let lock_key = sender_key_lock_key(&clean_gid, &my_uid, our_dev);
        let lock = self.acquire_ratchet_lock(&lock_key);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut rec = match self
            .inner
            .db
            .load_e2ee_sender_key_for_device(&clean_gid, &my_uid, our_dev, false)?
        {
            Some(raw) => SenderKeyRecord::from_json_str(&raw).unwrap_or_default(),
            None => SenderKeyRecord::new(),
        };
        let dist = create_or_reset_sender_key_state(&mut rec, rotate)?;
        self.inner.db.store_e2ee_sender_key_for_device(
            &clean_gid,
            &my_uid,
            our_dev,
            &rec.to_json_string()?,
        )?;
        Ok((rec, dist))
    }

    async fn ensure_own_sender_key_for_send(&self, group_id: &str) -> Result<()> {
        let clean_gid = clean_group_id_str(group_id);
        let my_uid = self.my_uid();
        if self.has_own_sender_key(&clean_gid, &my_uid) {
            return Ok(());
        }
        let (_, dist) = self.load_or_create_own_sender_key(&clean_gid, false)?;
        let mut seen_uids = HashSet::new();
        let mut peer_uids = Vec::new();
        if let Some(group) = self.inner.db.get_group(&clean_gid)? {
            for uid in group.member_ids {
                let trimmed = uid.trim();
                if !trimmed.is_empty()
                    && trimmed != "0"
                    && trimmed != my_uid
                    && seen_uids.insert(trimmed.to_string())
                {
                    peer_uids.push(trimmed.to_string());
                }
            }
        }
        for row in self
            .inner
            .db
            .list_e2ee_sender_keys_for_group(&clean_gid)
            .unwrap_or_default()
        {
            let trimmed = row.sender_uid.trim();
            if !trimmed.is_empty()
                && trimmed != "0"
                && trimmed != my_uid
                && seen_uids.insert(trimmed.to_string())
            {
                peer_uids.push(trimmed.to_string());
            }
        }
        let mut known_peers: Vec<(String, Vec<i32>)> = peer_uids
            .into_iter()
            .map(|uid| {
                let devs = self.active_devices_for_uid(&uid);
                (uid, devs)
            })
            .collect();
        let own_other = self.other_own_devices();
        if !my_uid.is_empty() && !own_other.is_empty() {
            known_peers.push((my_uid.clone(), own_other));
        }
        if !known_peers.is_empty() {
            let _ = self
                .distribute_sender_key_to_members(
                    &clean_gid,
                    &known_peers,
                    GROUP_INIT_REINIT,
                    &dist,
                )
                .await;
        }
        let now_ms = Utc::now().timestamp_millis();
        self.inner
            .db
            .upsert_e2ee_group_metadata(&StoredE2eeGroupMetadata {
                group_id: clean_gid,
                status: 1,
                sender_key_ready: true,
                updated_at: now_ms,
            })?;
        Ok(())
    }

    async fn distribute_sender_key_to_members(
        &self,
        group_id: &str,
        targets: &[(String, Vec<i32>)],
        init_type: i32,
        dist: &SenderKeyDistributionMessage,
    ) -> Result<usize> {
        let clean_gid = clean_group_id_str(group_id);
        let (my_uid, our_dev) = self.uid_and_device();
        let my_uid_ref = my_uid.as_str();
        let missing_pairs: Vec<(&str, i32)> = targets
            .iter()
            .flat_map(|(uid, devs)| {
                devs.iter()
                    .filter(move |&&dev| !(uid == my_uid_ref && dev == our_dev))
                    .map(move |&dev| (uid.as_str(), dev))
            })
            .collect();
        if !missing_pairs.is_empty() {
            let _ = self
                .ensure_sessions_for_targets(&missing_pairs, 0, 0)
                .await;
        }

        let (our_ik, our_reg_id) = self.load_our_identity();
        let now_ms = Utc::now().timestamp_millis();
        let ws = self.ws();
        let mut sent_peers = 0usize;

        for (uid, devs) in targets {
            let mut entries = Vec::new();
            for &dev in devs {
                if uid == &my_uid && dev == our_dev {
                    continue;
                }
                let addr = Self::session_identifier(uid, dev);
                if !self.has_open_session(&addr) {
                    continue;
                }
                let (wt, cipher_b64, remote_reg) = self.encrypt_for_target(
                    uid,
                    dev,
                    &dist.serialized,
                    &our_ik,
                    our_reg_id,
                    now_ms,
                )?;
                entries.push(E2eeInitDeviceEntry {
                    device_id: dev,
                    registration_id: Some(remote_reg),
                    session_key: Some(our_reg_id),
                    e2ee_type: Some(i32::from(wt)),
                    data: Some(cipher_b64),
                });
            }
            if entries.is_empty() {
                continue;
            }
            let resp = ws
                .send_e2ee_group_init(&clean_gid, uid, init_type, &entries)
                .await?;
            if !response_has_zero_err(&resp) {
                let code = extract_response_err_code(&resp).unwrap_or(-1);
                return Err(anyhow!(
                    "E2EE group init (cmd 561) rejected for {uid} with error_code={code}"
                ));
            }
            sent_peers += 1;
        }

        Ok(sent_peers)
    }

    fn clear_group_e2ee_local_state(&self, group_id: &str, now_ms: i64) -> Result<()> {
        let clean_gid = clean_group_id_str(group_id);
        {
            let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.sent_group_messages.retain(|(gid, _), _| gid != &clean_gid);
            cache.sent_group_order.retain(|(gid, _)| gid != &clean_gid);
        }
        {
            let prefix = format!("sk::{clean_gid}::");
            let mut locks = self
                .inner
                .ratchet_locks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            locks.retain(|key, weak| !key.starts_with(&prefix) && weak.strong_count() > 0);
        }
        let _ = self.inner.db.delete_e2ee_sender_keys_for_group(&clean_gid)?;
        self.inner
            .db
            .upsert_e2ee_group_metadata(&StoredE2eeGroupMetadata {
                group_id: clean_gid,
                status: 0,
                sender_key_ready: false,
                updated_at: now_ms,
            })?;
        Ok(())
    }

    fn decrypt_signal_payload_for_addr(
        &self,
        addr: &str,
        wire_b64: &str,
    ) -> Result<zalo_proto::DecryptOutcome> {
        let lock = self.acquire_ratchet_lock(addr);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let (our_ik, _) = self.load_our_identity();
        let mut record = match self.inner.db.get_e2ee_session(addr)? {
            Some(raw) => SessionRecord::from_json_str(&raw).unwrap_or_default(),
            None => SessionRecord::new(),
        };

        let db = &self.inner.db;
        let outcome = decrypt_message_b64(
            &mut record,
            wire_b64,
            &our_ik,
            |spk_id| lookup_key_pair_from_db(db.get_e2ee_signed_prekey(spk_id).ok().flatten()),
            |opk_id| lookup_key_pair_from_db(db.get_e2ee_prekey(opk_id).ok().flatten()),
        )?;

        let now_ms = Utc::now().timestamp_millis();
        self.inner
            .db
            .upsert_e2ee_session(addr, &record.to_json_string()?, now_ms)?;
        if let Some(consumed_opk) = outcome.consumed_pre_key_id {
            let _ = self.inner.db.delete_e2ee_prekey(consumed_opk);
        }
        Ok(outcome)
    }

    fn record_sent_message(&self, peer_uid: &str, client_id: i64, kind: CachedSendKind) {
        let now_ms = Utc::now().timestamp_millis();
        let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.insert_sent(
            CachedSentMessage {
                peer_uid: peer_uid.to_string(),
                client_id,
                created_at_ms: now_ms,
                resend_attempts: 0,
                kind,
            },
            now_ms,
        );
    }

    fn record_group_sent_message(
        &self,
        group_id: &str,
        client_id: i64,
        kind: CachedGroupSendKind,
    ) {
        let now_ms = Utc::now().timestamp_millis();
        let mut cache = self.inner.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.insert_group_sent(
            CachedGroupSentMessage {
                group_id: clean_group_id_str(group_id),
                client_id,
                created_at_ms: now_ms,
                resend_attempts: 0,
                kind,
            },
            now_ms,
        );
    }

    fn load_our_identity(&self) -> (EcKeyPair, u32) {
        let (my_uid, device_id) = self.uid_and_device();
        let id_key = format!("{my_uid}.{device_id}");
        if let Ok(Some(stored)) = self.inner.db.get_e2ee_identity(&id_key)
            && let (Ok(pub_vec), Ok(priv_vec)) = (
                decode_wire_b64(&stored.pub_key_b64),
                decode_wire_b64(&stored.priv_key_b64),
            )
            && pub_vec.len() == 33
            && priv_vec.len() == 32
        {
            let mut pub_key = [0u8; 33];
            let mut priv_key = [0u8; 32];
            pub_key.copy_from_slice(&pub_vec);
            priv_key.copy_from_slice(&priv_vec);
            return (EcKeyPair { pub_key, priv_key }, stored.reg_id);
        }
        (derive_identity_key_pair(&my_uid, device_id), 0)
    }

    fn generate_opk_batch(
        &self,
        reg_id: u32,
        start_id: u32,
        count: u32,
        now_ms: i64,
    ) -> (Vec<DbE2eeKeyRecord>, Vec<serde_json::Value>) {
        let mut records = Vec::with_capacity(count as usize);
        let mut json_list = Vec::with_capacity(count as usize);
        for offset in 0..count {
            let key_id = start_id.saturating_add(offset);
            let kp = generate_random_key_pair();
            let pub_b64 = encode_wire_b64(&kp.pub_key);
            let priv_b64 = encode_wire_b64(&kp.priv_key);
            records.push(DbE2eeKeyRecord {
                key_id,
                pub_key_b64: pub_b64.clone(),
                priv_key_b64: priv_b64,
                signature_b64: String::new(),
                reg_id,
                ts: now_ms,
                version: 1,
            });
            json_list.push(serde_json::json!({
                "id": key_id,
                "key": pub_b64,
            }));
        }
        (records, json_list)
    }

    fn other_own_devices(&self) -> Vec<i32> {
        let device_id = self.device_id();
        ALL_DEVICE_IDS
            .into_iter()
            .filter(|&d| d != device_id)
            .collect()
    }

    fn has_open_session(&self, addr: &str) -> bool {
        self.inner
            .db
            .get_e2ee_session(addr)
            .ok()
            .flatten()
            .and_then(|raw| SessionRecord::from_json_str(&raw).ok())
            .is_some_and(|rec| rec.has_open_session())
    }

    fn active_devices_for_uid(&self, uid: &str) -> Vec<i32> {
        let Some(meta) = self.inner.db.get_e2ee_metadata(uid).ok().flatten() else {
            return ALL_DEVICE_IDS.to_vec();
        };
        let devs: Vec<E2eeDeviceInfo> = serde_json::from_str(&meta.devices_json).unwrap_or_default();
        let active: Vec<i32> = devs
            .into_iter()
            .filter(|d| !d.inactive)
            .map(|d| d.device_id)
            .collect();
        if active.is_empty() {
            ALL_DEVICE_IDS.to_vec()
        } else {
            active
        }
    }

    fn update_metadata_device(
        &self,
        uid: &str,
        device_id: i32,
        session_key: u32,
        inactive: bool,
        now_ms: i64,
    ) {
        let mut meta = self
            .inner
            .db
            .get_e2ee_metadata(uid)
            .ok()
            .flatten()
            .unwrap_or_else(|| DbE2eeMetadata {
                uid: uid.to_string(),
                devices_json: "[]".to_string(),
                ..Default::default()
            });
        let mut devices: Vec<E2eeDeviceInfo> =
            serde_json::from_str(&meta.devices_json).unwrap_or_default();
        if let Some(existing) = devices.iter_mut().find(|d| d.device_id == device_id) {
            if session_key > 0 {
                existing.session_key = session_key;
            }
            existing.inactive = inactive;
            existing.updated_at = now_ms;
        } else {
            devices.push(E2eeDeviceInfo {
                device_id,
                session_key,
                inactive,
                updated_at: now_ms,
            });
        }
        if let Ok(serialized) = serde_json::to_string(&devices) {
            meta.devices_json = serialized;
        }
        let _ = self.inner.db.upsert_e2ee_metadata(&meta);
    }

    fn mark_device_inactive(&self, uid: &str, device_id: i32, now_ms: i64) {
        let session_key = self
            .inner
            .db
            .get_e2ee_metadata(uid)
            .ok()
            .flatten()
            .and_then(|m| serde_json::from_str::<Vec<E2eeDeviceInfo>>(&m.devices_json).ok())
            .and_then(|list| {
                list.into_iter()
                    .find(|d| d.device_id == device_id)
                    .map(|d| d.session_key)
            })
            .unwrap_or(0);
        self.update_metadata_device(uid, device_id, session_key, true, now_ms);
    }

    fn set_thread_enabled(&self, peer_uid: &str, waiting_ack: bool) -> Result<()> {
        let mut meta = self
            .inner
            .db
            .get_e2ee_metadata(peer_uid)?
            .unwrap_or_else(|| DbE2eeMetadata {
                uid: peer_uid.to_string(),
                devices_json: "[]".to_string(),
                ..Default::default()
            });
        meta.status = 1;
        meta.waiting_ack = waiting_ack;
        meta.e2d_err.clear();
        meta.disable_ts = 0;
        self.inner.db.upsert_e2ee_metadata(&meta).map_err(Into::into)
    }

    fn set_thread_disabled(&self, peer_uid: &str, disable_ts: i64, err: &str) -> Result<()> {
        let mut meta = self
            .inner
            .db
            .get_e2ee_metadata(peer_uid)?
            .unwrap_or_else(|| DbE2eeMetadata {
                uid: peer_uid.to_string(),
                devices_json: "[]".to_string(),
                ..Default::default()
            });
        meta.status = -1;
        meta.waiting_ack = false;
        meta.disable_ts = disable_ts;
        meta.e2d_err = err.to_string();
        self.inner.db.upsert_e2ee_metadata(&meta).map_err(Into::into)
    }

    fn resolve_sender_name(&self, is_self: bool, sender_uid: &str, d_name: &str) -> String {
        if is_self {
            return "Bạn".to_string();
        }
        if !d_name.trim().is_empty() {
            return d_name.trim().to_string();
        }
        self.inner
            .db
            .get_user(sender_uid)
            .ok()
            .flatten()
            .map(|u| u.display_name)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| sender_uid.to_string())
    }
}

fn resolve_device_id(client: &ZaloClient) -> i32 {
    if client.session().api_version.api_type == DESKTOP_WIN_API_TYPE {
        DEVICE_PC
    } else {
        DEVICE_WEB
    }
}

fn normalize_offline_cursor(last_action_id: Option<&str>) -> Option<&str> {
    last_action_id
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "0")
}

fn is_newer_offline_cursor(candidate: &str, existing: Option<&str>) -> bool {
    let Some(prev) = normalize_offline_cursor(existing) else {
        return true;
    };
    match (candidate.parse::<u128>(), prev.parse::<u128>()) {
        (Ok(new_num), Ok(old_num)) => new_num > old_num,
        _ => (candidate.len(), candidate) > (prev.len(), prev),
    }
}

fn is_e2ee_403_or_410(err: &anyhow::Error) -> bool {
    err.downcast_ref::<ZaloError>()
        .and_then(ZaloError::api_code)
        .is_some_and(|code| matches!(code, 403 | 410))
}

fn extract_response_err_code(val: &serde_json::Value) -> Option<i64> {
    let root = val.get("data").filter(|v| v.is_object()).unwrap_or(val);
    json_i64(root.get("err"))
        .or_else(|| json_i64(root.get("errC")))
        .or_else(|| json_i64(root.get("error_code")))
        .or_else(|| json_i64(val.get("err")))
        .or_else(|| json_i64(val.get("error_code")))
}

fn response_has_zero_err(val: &serde_json::Value) -> bool {
    let root = val.get("data").filter(|v| v.is_object()).unwrap_or(val);
    let err_ok = json_i64(root.get("err")).is_none_or(|e| e == 0);
    let err_c_ok = json_i64(root.get("errC")).is_none_or(|e| e == 0);
    let err_code_ok = json_i64(root.get("error_code")).is_none_or(|e| e == 0);
    let outer_err_ok = json_i64(val.get("err")).is_none_or(|e| e == 0);
    let outer_code_ok = json_i64(val.get("error_code")).is_none_or(|e| e == 0);
    err_ok && err_c_ok && err_code_ok && outer_err_ok && outer_code_ok
}

fn normalize_outgoing_ack_item(
    item: &E2eeDeliveredItem,
    our_device_id: i32,
    is_seen: bool,
) -> E2eeDeliveredItem {
    let mut out = item.clone();
    if out
        .from_device_id
        .as_deref()
        .is_none_or(|s| s.trim().is_empty())
    {
        out.from_device_id = Some(our_device_id.to_string());
    }
    if out
        .real_global_msg_id
        .as_deref()
        .is_none_or(|s| s.trim().is_empty())
        && !out.global_msg_id.trim().is_empty()
    {
        out.real_global_msg_id = Some(out.global_msg_id.clone());
    }
    if out.err.is_none() {
        out.err = Some(0);
    }
    if out.err_c.is_none() {
        out.err_c = out.err;
    }
    if is_seen {
        out.st = 1;
    }
    out
}

fn resolve_ack_peer_uid(my_uid: &str, ack: &E2eeDeliveredItem) -> String {
    let di = ack.dest_id.trim();
    if !di.is_empty() && di != "0" && di != my_uid {
        return di.to_string();
    }
    let si = ack.sender_id.trim();
    if !si.is_empty() && si != "0" && si != my_uid {
        return si.to_string();
    }
    String::new()
}

fn resolve_ack_target_msg_id(ack: &E2eeDeliveredItem) -> &str {
    if let Some(rgmi) = ack
        .real_global_msg_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return rgmi;
    }
    let gmi = ack.global_msg_id.trim();
    if !gmi.is_empty() {
        return gmi;
    }
    ack.cli_msg_id.trim()
}

fn extract_undo_target_ids(
    decrypted_content: &serde_json::Value,
    fallback_msg_id: &str,
    fallback_cli_msg_id: &str,
) -> (String, String) {
    let target_gmi = json_str(decrypted_content, "globalMsgId")
        .or_else(|| json_str(decrypted_content, "global_msg_id"))
        .or_else(|| json_str(decrypted_content, "msgId"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s != "0")
        .unwrap_or_default();
    let target_cmi = json_str(decrypted_content, "cliMsgId")
        .or_else(|| json_str(decrypted_content, "cli_msg_id"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s != "0")
        .unwrap_or_default();

    if target_gmi.is_empty() && target_cmi.is_empty() {
        (fallback_msg_id.to_string(), fallback_cli_msg_id.to_string())
    } else {
        (target_gmi, target_cmi)
    }
}

fn decode_percent_utf8(input: &str) -> String {
    if !input.contains('%') {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Decodes `%`-encoded path/filename segments in `url_str` without touching query parameters
/// (preserving raw Base64 `?e2esession=` and `#fragment` verbatim).
fn decode_url_display_segments(url_str: &str) -> String {
    let (before_frag, frag) = match url_str.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (url_str, None),
    };
    let (base, query) = match before_frag.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (before_frag, None),
    };

    let decoded_base = if let Some(scheme_idx) = base.find("://") {
        let after_scheme = scheme_idx + 3;
        if let Some(slash_rel) = base[after_scheme..].find('/') {
            let path_start = after_scheme + slash_rel;
            let prefix = &base[..path_start];
            let path = &base[path_start..];
            let decoded_segments: Vec<String> =
                path.split('/').map(decode_percent_utf8).collect();
            format!("{prefix}{}", decoded_segments.join("/"))
        } else {
            base.to_string()
        }
    } else {
        decode_percent_utf8(base)
    };

    let mut out = decoded_base;
    if let Some(q) = query {
        out.push('?');
        out.push_str(q);
    }
    if let Some(f) = frag {
        out.push('#');
        out.push_str(f);
    }
    out
}

fn build_e2ee_photo_prm_json(
    uploaded: &UploadedImage,
    gl: &E2eePhotoGroupLayout,
) -> String {
    let best_hd = if !uploaded.hd_url.is_empty() {
        uploaded.hd_url.as_str()
    } else {
        uploaded.normal_url.as_str()
    };
    serde_json::json!({
        "width": uploaded.width,
        "height": uploaded.height,
        "hdUrl": uploaded.hd_url,
        "rawUrl": uploaded.normal_url,
        "hd": best_hd,
        "is_group_layout": 1,
        "group_layout_id": gl.group_layout_id,
        "id_in_group": gl.id_in_group,
        "total_item_in_group": gl.total_item_in_group,
    })
    .to_string()
}

#[allow(clippy::too_many_arguments)]
fn build_photo_payload_object(
    uploaded: &UploadedImage,
    normal_url: String,
    hd_url: String,
    thumb_url: String,
    enc_desc: String,
    ttl: u64,
    properties: Option<&serde_json::Value>,
    group_layout: Option<&E2eePhotoGroupLayout>,
    enc_prm_e2ee: Option<String>,
) -> Result<serde_json::Map<String, serde_json::Value>> {
    let mut map = serde_json::Map::new();
    map.insert("photoId".to_string(), serde_json::json!(uploaded.photo_id));
    map.insert("width".to_string(), serde_json::json!(uploaded.width));
    map.insert("height".to_string(), serde_json::json!(uploaded.height));
    map.insert("normalUrl".to_string(), serde_json::Value::String(normal_url));
    map.insert("hdUrl".to_string(), serde_json::Value::String(hd_url));
    map.insert("thumbUrl".to_string(), serde_json::Value::String(thumb_url));
    map.insert(
        "hdSize".to_string(),
        serde_json::Value::String(uploaded.total_size.to_string()),
    );
    map.insert("desc".to_string(), serde_json::Value::String(enc_desc));
    map.insert("zsource".to_string(), serde_json::json!(-1));
    map.insert("ttl".to_string(), serde_json::json!(ttl));
    if let Some(gl) = group_layout.filter(|g| g.total_item_in_group > 1 && !g.group_layout_id.is_empty())
    {
        map.insert(
            "groupLayoutId".to_string(),
            serde_json::Value::String(gl.group_layout_id.clone()),
        );
        map.insert("isGroupLayout".to_string(), serde_json::json!(1));
        map.insert("idInGroup".to_string(), serde_json::json!(gl.id_in_group));
        map.insert(
            "totalItemInGroup".to_string(),
            serde_json::json!(gl.total_item_in_group),
        );
        map.insert(
            "extMsgProp".to_string(),
            serde_json::Value::String(format!(
                "{{\"groupMediaMsg\":{{\"groupLayoutId\":\"{}\"}}}}",
                gl.group_layout_id
            )),
        );
    }
    if let Some(prm) = enc_prm_e2ee {
        map.insert("prmE2EE".to_string(), serde_json::Value::String(prm));
    }
    if let Some(props) = properties.filter(|v| !v.is_null()) {
        let props_str = serde_json::to_string(props)?;
        map.insert("properties".to_string(), serde_json::Value::String(props_str));
    } else {
        map.insert(
            "jcp".to_string(),
            serde_json::Value::String("{\"convertible\":\"jxl\"}".to_string()),
        );
    }
    Ok(map)
}

fn build_quote_attach_value(quote: &SendMessageQuote) -> Option<serde_json::Value> {
    if quote.content.is_string() {
        return quote.property_ext.clone();
    }
    if quote.msg_type == "chat.todo" {
        return Some(serde_json::json!({
            "properties": {
                "color": 0,
                "size": 0,
                "type": 0,
                "subType": 0,
                "ext": "{\"shouldParseLinkOrContact\":0}",
            }
        }));
    }
    if let Some(obj) = quote.content.as_object() {
        let mut out = obj.clone();
        if let Some(thumb) = obj.get("thumb").cloned() {
            out.insert("thumbUrl".into(), thumb);
        }
        if let Some(href) = obj.get("href").cloned() {
            out.insert("oriUrl".into(), href.clone());
            out.insert("normalUrl".into(), href);
        }
        return Some(serde_json::Value::Object(out));
    }
    quote.property_ext.clone()
}

fn extract_renewed_url_from_value(val: &serde_json::Value) -> Option<String> {
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            return Some(trimmed.to_string());
        }
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(trimmed) {
            return extract_renewed_url_from_value(&parsed);
        }
    }
    let obj = val.as_object()?;
    for key in ["hdUrl", "hd", "href", "normalUrl", "oriUrl", "url", "fileUrl", "thumb"] {
        if let Some(s) = obj
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
        {
            return Some(s.to_string());
        }
    }
    for nested in ["data", "msgInfo", "file", "item"] {
        if let Some(inner) = obj.get(nested)
            && let Some(found) = extract_renewed_url_from_value(inner)
        {
            return Some(found);
        }
    }
    None
}

fn extract_sub_devices(plaintext: &[u8]) -> Vec<i32> {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(plaintext) else {
        return Vec::new();
    };
    val.get("subDevice")
        .or_else(|| val.get("subDevices"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|el| json_i64(Some(el)).map(|d| d as i32))
                .collect()
        })
        .unwrap_or_default()
}

fn extract_delete_type(item: &E2eeSessionControlItem) -> i32 {
    if item.delete_type >= 0 {
        return item.delete_type;
    }
    json_i64(
        item.data
            .get("deleteType")
            .or_else(|| item.raw.get("deleteType")),
    )
    .map_or(-1, |v| v as i32)
}

fn lookup_key_pair_from_db(rec: Option<DbE2eeKeyRecord>) -> Option<EcKeyPair> {
    let rec = rec?;
    let pub_vec = decode_wire_b64(&rec.pub_key_b64).ok()?;
    let priv_vec = decode_wire_b64(&rec.priv_key_b64).ok()?;
    if pub_vec.len() != 33 || priv_vec.len() != 32 {
        return None;
    }
    let mut pub_key = [0u8; 33];
    let mut priv_key = [0u8; 32];
    pub_key.copy_from_slice(&pub_vec);
    priv_key.copy_from_slice(&priv_vec);
    Some(EcKeyPair { pub_key, priv_key })
}

fn random_bytes_64() -> [u8; 64] {
    let a = generate_random_key_pair();
    let b = generate_random_key_pair();
    let mut out = [0u8; 64];
    out[..32].copy_from_slice(&a.priv_key);
    out[32..].copy_from_slice(&b.priv_key);
    out
}

enum EncryptTarget<'a> {
    Pairwise {
        uid: &'a str,
        dev: i32,
        our_ik: &'a EcKeyPair,
        our_reg_id: u32,
        now_ms: i64,
    },
    Group {
        group_id: &'a str,
    },
}

impl EncryptTarget<'_> {
    fn is_group(&self) -> bool {
        matches!(self, Self::Group { .. })
    }
}

enum DecryptTarget<'a> {
    Pairwise {
        addr: &'a str,
    },
    Group {
        group_id: &'a str,
        sender_uid: &'a str,
        sender_dev: i32,
    },
}

impl DecryptTarget<'_> {
    fn is_group(&self) -> bool {
        matches!(self, Self::Group { .. })
    }
}

fn clean_group_id_str(group_id: &str) -> String {
    let trimmed = group_id.trim();
    trimmed.strip_prefix('g').unwrap_or(trimmed).trim().to_string()
}

fn sender_key_lock_key(group_id: &str, sender_uid: &str, sender_dev: i32) -> String {
    format!(
        "sk::{}::{}::{}",
        clean_group_id_str(group_id),
        sender_uid.trim(),
        sender_dev
    )
}

fn create_or_reset_sender_key_state(
    record: &mut SenderKeyRecord,
    rotate: bool,
) -> Result<SenderKeyDistributionMessage> {
    if !rotate
        && let Some(state) = record.states.first()
        && state.signing_key_priv.is_some()
    {
        return Ok(SenderKeyDistributionMessage::encode(
            state.key_id,
            state.iteration,
            state.chain_key,
            state.signing_key_pub,
        ));
    }
    let signing_kp = generate_random_key_pair();
    let chain_seed_kp = generate_random_key_pair();
    let id_seed_kp = generate_random_key_pair();
    let (chain_key, id_bytes, _) =
        hkdf_sha256(&chain_seed_kp.priv_key, &id_seed_kp.priv_key, b"ZaloSenderKeyInit")?;
    let key_id = u32::from(u16::from_le_bytes([id_bytes[0], id_bytes[1]]));
    let mut pub32 = [0u8; 32];
    pub32.copy_from_slice(&signing_kp.pub_key[1..33]);
    record.set_sender_key_state(key_id, 0, chain_key, pub32, Some(signing_kp.priv_key));
    Ok(SenderKeyDistributionMessage::encode(
        key_id,
        0,
        chain_key,
        pub32,
    ))
}

fn parse_compatible_group_devices(
    compat_root: &serde_json::Value,
    peer_uids: &[String],
    my_uid: &str,
) -> Vec<(String, Vec<i32>)> {
    let mut per_uid: HashMap<String, Vec<i32>> = HashMap::new();
    if let Some(arr) = compat_root.get("compatible").and_then(|v| v.as_array()) {
        for entry in arr {
            let Some(uid) = extract_uid_entry(entry) else {
                continue;
            };
            if uid == my_uid {
                continue;
            }
            let devs = per_uid.entry(uid).or_default();
            if let Some(dev) = json_i64(entry.get("deviceId")).map(|d| d as i32) {
                if dev >= 0 && !devs.contains(&dev) {
                    devs.push(dev);
                }
            } else if let Some(dev_arr) = entry.get("deviceIds").and_then(|v| v.as_array()) {
                for d_val in dev_arr {
                    if let Some(dev) = json_i64(Some(d_val)).map(|d| d as i32)
                        && dev >= 0
                        && !devs.contains(&dev)
                    {
                        devs.push(dev);
                    }
                }
            }
        }
    }
    if per_uid.is_empty() {
        return peer_uids
            .iter()
            .filter(|u| u.as_str() != my_uid)
            .map(|u| (u.clone(), ALL_DEVICE_IDS.to_vec()))
            .collect();
    }
    per_uid
        .into_iter()
        .map(|(uid, devs)| {
            let resolved = if devs.is_empty() {
                ALL_DEVICE_IDS.to_vec()
            } else {
                devs
            };
            (uid, resolved)
        })
        .collect()
}

fn resolve_control_group_id(item: &E2eeSessionControlItem) -> String {
    for candidate in [
        item.t_id.as_str(),
        item.thread_id.as_str(),
        json_str(&item.data, "tId").as_deref().unwrap_or(""),
        json_str(&item.data, "groupId").as_deref().unwrap_or(""),
        json_str(&item.data, "grid").as_deref().unwrap_or(""),
        json_str(&item.data, "destId").as_deref().unwrap_or(""),
        json_str(&item.raw, "tId").as_deref().unwrap_or(""),
        json_str(&item.raw, "groupId").as_deref().unwrap_or(""),
        json_str(&item.raw, "destId").as_deref().unwrap_or(""),
    ] {
        let clean = clean_group_id_str(candidate);
        if !clean.is_empty() {
            return clean;
        }
    }
    String::new()
}

fn resolve_control_group_ids(item: &E2eeSessionControlItem) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for src in [&item.data, &item.raw] {
        if let Some(arr) = src.get("groupIds").and_then(|v| v.as_array()) {
            for entry in arr {
                let raw = match entry {
                    serde_json::Value::String(s) => s.clone(),
                    serde_json::Value::Number(n) => n.to_string(),
                    _ => String::new(),
                };
                let clean = clean_group_id_str(&raw);
                if !clean.is_empty() && seen.insert(clean.clone()) {
                    out.push(clean);
                }
            }
        }
    }
    if out.is_empty() {
        let single = resolve_control_group_id(item);
        if !single.is_empty() {
            out.push(single);
        }
    }
    out
}

fn extract_incoming_group_id(item: &serde_json::Value) -> String {
    for key in ["grid", "groupId", "idTo", "tId", "toUid", "threadId"] {
        if let Some(raw) = json_str(item, key) {
            let clean = clean_group_id_str(&raw);
            if !clean.is_empty() && clean != "0" {
                return clean;
            }
        }
    }
    String::new()
}

#[allow(clippy::too_many_arguments)]
fn build_group_ack_json(
    cli_msg_id: &str,
    msg_id: &str,
    sender_id: &str,
    group_id: &str,
    msg_type: &str,
    st: i32,
    at: i32,
    cmd: u16,
    ts: i64,
    from_device_id: Option<&str>,
    real_global_msg_id: Option<&str>,
    err: i32,
    retry: Option<i64>,
) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert("cmi".to_string(), serde_json::json!(cli_msg_id));
    map.insert("gmi".to_string(), serde_json::json!(msg_id));
    map.insert("si".to_string(), serde_json::json!(sender_id));
    map.insert("di".to_string(), serde_json::json!(group_id));
    map.insert("groupId".to_string(), serde_json::json!(group_id));
    map.insert("mt".to_string(), serde_json::json!(msg_type));
    map.insert("st".to_string(), serde_json::json!(st));
    map.insert("at".to_string(), serde_json::json!(at));
    map.insert("cmd".to_string(), serde_json::json!(cmd));
    map.insert("ts".to_string(), serde_json::json!(ts));
    if let Some(fdi) = from_device_id {
        map.insert("fDI".to_string(), serde_json::json!(fdi));
    }
    if let Some(rgmi) = real_global_msg_id {
        map.insert("rGmi".to_string(), serde_json::json!(rgmi));
    }
    map.insert("err".to_string(), serde_json::json!(err));
    map.insert("errC".to_string(), serde_json::json!(err));
    if let Some(r) = retry {
        map.insert("retry".to_string(), serde_json::json!(r));
    }
    serde_json::Value::Object(map)
}

fn looks_like_signal_wire(candidate: &str) -> bool {
    looks_like_wire_for_mode(candidate, false)
}

fn looks_like_wire_for_mode(candidate: &str, is_group: bool) -> bool {
    let trimmed = candidate.trim();
    if trimmed.len() < 8 {
        return false;
    }
    let Ok(bytes) = decode_wire_b64(trimmed) else {
        return false;
    };
    if bytes.len() < 2 || bytes[1] != SIGNAL_VERSION_BYTE {
        return false;
    }
    if is_group {
        bytes[0] == WIRE_TYPE_SENDER_KEY
    } else {
        matches!(bytes[0], WIRE_TYPE_WHISPER | WIRE_TYPE_PREKEY)
    }
}

fn extract_server_key_id(resp: &serde_json::Value) -> Option<u32> {
    json_u32(resp.get("keyId")).or_else(|| json_u32(resp.get("data").and_then(|d| d.get("keyId"))))
}

fn extract_uid_entry(val: &serde_json::Value) -> Option<String> {
    match val {
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Object(_) => json_str(val, "uid")
            .or_else(|| json_str(val, "userId"))
            .or_else(|| json_str(val, "threadId"))
            .or_else(|| json_str(val, "id")),
        _ => None,
    }
}

fn first_non_empty_json_id(obj: &serde_json::Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| {
            json_str(obj, key)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && s != "0")
        })
        .unwrap_or_default()
}

fn extract_group_ack_reader_uids(
    item: &serde_json::Value,
    my_uid: &str,
    include_seen_uids: bool,
) -> Vec<String> {
    let mut uids = Vec::new();
    let mut seen = HashSet::new();
    let my_uid = my_uid.trim();

    let mut push_uid = |raw: &str| {
        let uid = raw.trim();
        if !uid.is_empty() && uid != "0" && uid != my_uid && seen.insert(uid.to_string()) {
            uids.push(uid.to_string());
        }
    };

    let array_keys: &[&str] = if include_seen_uids {
        &["seenUids", "deliveredUids"]
    } else {
        &["deliveredUids"]
    };
    for key in array_keys {
        if let Some(arr) = item.get(*key).and_then(|v| v.as_array()) {
            for entry in arr {
                if let Some(uid) = extract_uid_entry(entry) {
                    push_uid(&uid);
                }
            }
        }
    }

    for key in ["si", "uid", "fromUid", "uidFrom"] {
        if let Some(uid) = json_str(item, key) {
            push_uid(&uid);
        }
    }

    uids
}

fn build_done_process_session_info(item: &E2eeSessionControlItem) -> Option<serde_json::Value> {
    let gid = item.msg_id.trim();
    if gid.is_empty() {
        return None;
    }
    Some(serde_json::json!({
        "gid": gid,
        "cmd": item.cmd,
        "subCmd": 0,
        "sid": item.uid_from.trim(),
        "deviceId": item.device_id.max(0),
    }))
}

fn resolve_control_peer_uid(my_uid: &str, item: &E2eeSessionControlItem) -> String {
    let from = item.uid_from.trim();
    let to = item.uid_to.trim();
    if !from.is_empty() && from != "0" && from != my_uid {
        return from.to_string();
    }
    if !to.is_empty() && to != "0" && to != my_uid {
        return to.to_string();
    }
    if !item.thread_id.trim().is_empty() {
        return item.thread_id.trim().to_string();
    }
    item.t_id.trim().to_string()
}

fn resolve_control_sender_uid<'a>(
    my_uid: &'a str,
    peer_uid: &'a str,
    uid_from: &'a str,
) -> &'a str {
    let trimmed = uid_from.trim();
    if trimmed == "0" {
        if my_uid.is_empty() {
            peer_uid
        } else {
            my_uid
        }
    } else if trimmed.is_empty() {
        peer_uid
    } else {
        trimmed
    }
}

fn build_reinit_targets_for_uid(uid: &str, primary_device_id: i32) -> Vec<(&str, i32)> {
    let mut targets = Vec::with_capacity(ALL_DEVICE_IDS.len() + 1);
    if primary_device_id >= 0 {
        targets.push((uid, primary_device_id));
    }
    for dev in ALL_DEVICE_IDS {
        if dev != primary_device_id {
            targets.push((uid, dev));
        }
    }
    targets
}

fn json_non_empty_str<'a>(map: &'a serde_json::Map<String, serde_json::Value>, key: &str) -> Option<&'a str> {
    map.get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn json_non_empty_id(val: Option<&serde_json::Value>) -> Option<serde_json::Value> {
    let v = val?;
    match v {
        serde_json::Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(serde_json::Value::String(t.to_string()))
            }
        }
        serde_json::Value::Number(_) => Some(v.clone()),
        _ => None,
    }
}

fn normalize_decrypted_content_map(map: &mut serde_json::Map<String, serde_json::Value>) {
    if json_non_empty_str(map, "href").is_none() {
        let fallback_href = [
            "normalUrl",
            "rawUrl",
            "oriUrl",
            "fileUrl",
            "videoUrl",
            "voiceUrl",
            "m4aUrl",
        ]
        .iter()
        .find_map(|k| json_non_empty_str(map, k))
        .map(str::to_string);
        if let Some(href) = fallback_href {
            map.insert("href".to_string(), serde_json::Value::String(href));
        }
    }

    if json_non_empty_str(map, "thumb").is_none()
        && let Some(thumb) = json_non_empty_str(map, "thumbUrl").map(str::to_string)
    {
        map.insert("thumb".to_string(), serde_json::Value::String(thumb));
    }

    if json_non_empty_str(map, "title").is_none()
        && let Some(file_name) = json_non_empty_str(map, "fileName").map(str::to_string)
    {
        map.insert("title".to_string(), serde_json::Value::String(file_name));
    }

    let mut params_map = match map.get("params") {
        Some(serde_json::Value::String(s)) => serde_json::from_str::<serde_json::Value>(s)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default(),
        Some(serde_json::Value::Object(obj)) => obj.clone(),
        _ => serde_json::Map::new(),
    };
    let mut params_changed = false;

    if json_non_empty_str(&params_map, "hd").is_none()
        && let Some(hd_url) = json_non_empty_str(map, "hdUrl").map(str::to_string)
    {
        params_map.insert("hd".to_string(), serde_json::Value::String(hd_url));
        params_changed = true;
    }

    if json_non_empty_str(&params_map, "fileExt").is_none()
        && let Some(ext) = json_non_empty_str(map, "extension").map(str::to_string)
    {
        params_map.insert("fileExt".to_string(), serde_json::Value::String(ext));
        params_changed = true;
    }

    let has_file_size = params_map
        .get("fileSize")
        .is_some_and(|v| json_i64(Some(v)).is_some_and(|n| n > 0));
    if !has_file_size
        && let Some(total_size) = map.get("totalSize").filter(|v| !v.is_null())
        && json_i64(Some(total_size)).is_some_and(|n| n > 0)
    {
        params_map.insert("fileSize".to_string(), total_size.clone());
        params_changed = true;
    }

    let top_contact_id = json_non_empty_id(map.get("contactId"));
    let top_uid = json_non_empty_id(map.get("uid"));
    if top_contact_id.is_some() || top_uid.is_some() {
        if json_non_empty_id(params_map.get("uid")).is_none()
            && let Some(uid_val) = top_uid.as_ref().or(top_contact_id.as_ref())
        {
            params_map.insert("uid".to_string(), uid_val.clone());
            params_changed = true;
        }
        if json_non_empty_id(params_map.get("contactId")).is_none()
            && let Some(cid_val) = top_contact_id.as_ref().or(top_uid.as_ref())
        {
            params_map.insert("contactId".to_string(), cid_val.clone());
            params_changed = true;
        }
    }

    if params_changed {
        map.insert(
            "params".to_string(),
            serde_json::Value::String(serde_json::Value::Object(params_map).to_string()),
        );
    }
}

fn extract_control_cipher(data: &serde_json::Value, our_device_id: i32) -> Option<String> {
    match data {
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        serde_json::Value::Object(_) => data
            .get("data")
            .and_then(|nested| extract_control_cipher(nested, our_device_id))
            .or_else(|| json_str(data, "content"))
            .or_else(|| json_str(data, "msg")),
        serde_json::Value::Array(arr) => arr
            .iter()
            .find(|entry| {
                json_i64(entry.get("deviceId")).is_some_and(|d| d as i32 == our_device_id)
            })
            .and_then(|entry| extract_control_cipher(entry, our_device_id)),
        _ => None,
    }
}

fn parse_failed_addresses(val: Option<&serde_json::Value>) -> Vec<(String, i32)> {
    let Some(v) = val else {
        return Vec::new();
    };
    let mut out = Vec::new();
    match v {
        serde_json::Value::String(s) => {
            if let Some(pair) = parse_address_token(s) {
                out.push(pair);
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                out.extend(parse_failed_addresses(Some(item)));
            }
        }
        serde_json::Value::Object(_) => {
            if let Some(uid) = json_str(v, "uid").or_else(|| json_str(v, "userId"))
                && let Some(dev) = json_i64(v.get("deviceId")).map(|d| d as i32)
            {
                out.push((uid, dev));
            } else if let Some(addr) = json_str(v, "address")
                && let Some(pair) = parse_address_token(&addr)
            {
                out.push(pair);
            }
        }
        _ => {}
    }
    out
}

fn parse_address_token(token: &str) -> Option<(String, i32)> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (head, dev_str) = trimmed.rsplit_once('.')?;
    let dev = dev_str.parse::<i32>().ok()?;
    let suffix = format!("_{dev}");
    let uid = head.strip_suffix(&suffix).unwrap_or(head).trim();
    if uid.is_empty() {
        None
    } else {
        Some((uid.to_string(), dev))
    }
}

fn parse_send_outcome(val: serde_json::Value, fallback_client_id: i64) -> E2eeSendOutcome {
    let mut outcome: E2eeSendOutcome = serde_json::from_value(val).unwrap_or_default();
    if outcome.client_id.trim().is_empty() {
        outcome.client_id = fallback_client_id.to_string();
    }
    outcome
}

fn build_e2ee_extra_json(
    item: &serde_json::Value,
    params_ext: Option<&serde_json::Value>,
) -> String {
    let mut map = serde_json::Map::new();
    map.insert("e2ee".to_string(), serde_json::Value::Bool(true));
    if let Some(mentions) = item.get("mentions").filter(|v| !v.is_null()) {
        map.insert("mentions".to_string(), mentions.clone());
    }
    if let Some(prop_ext) = item.get("propertyExt").filter(|v| !v.is_null()) {
        map.insert("propertyExt".to_string(), prop_ext.clone());
    }
    if let Some(tp) = parse_json_field(item.get("textProperties")) {
        map.insert("textProperties".to_string(), tp);
    }
    if let Some(pext) = params_ext {
        map.insert("paramsExt".to_string(), pext.clone());
    }
    serde_json::Value::Object(map).to_string()
}

fn clean_preview_str(s: String) -> Option<String> {
    let trimmed = s.trim();
    if trimmed.is_empty()
        || trimmed == "[Attachment]"
        || trimmed.eq_ignore_ascii_case("sendbubblemessage")
    {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn build_decrypted_preview(msg_type: &str, content: &serde_json::Value) -> String {
    if let Some(s) = content.as_str() {
        return clean_preview_str(s.to_string()).unwrap_or_default();
    }
    match msg_type {
        "webchat" | "chat.text" | "chat.mention" | "chat.quote" => json_str(content, "msg")
            .or_else(|| json_str(content, "message"))
            .or_else(|| json_str(content, "title"))
            .or_else(|| json_str(content, "content"))
            .and_then(clean_preview_str)
            .unwrap_or_default(),
        "chat.photo" => json_str(content, "title")
            .or_else(|| json_str(content, "description"))
            .or_else(|| json_str(content, "desc"))
            .and_then(clean_preview_str)
            .unwrap_or_else(|| "[Hình ảnh]".to_string()),
        "chat.video.msg" => "[Video]".to_string(),
        "share.file" => json_str(content, "title")
            .or_else(|| json_str(content, "fileName"))
            .and_then(clean_preview_str)
            .map(|name| format!("[Tệp] {}", decode_percent_utf8(&name)))
            .unwrap_or_else(|| "[Tệp đính kèm]".to_string()),
        "chat.voice" => "[Tin nhắn thoại]".to_string(),
        "chat.sticker" => "[Sticker]".to_string(),
        "chat.gif" => "[GIF]".to_string(),
        "chat.doodle" => "[Hình vẽ]".to_string(),
        "chat.location.new" => json_str(content, "title")
            .and_then(clean_preview_str)
            .unwrap_or_else(|| "[Vị trí]".to_string()),
        "chat.undo" => SAFE_UNDO_PLACEHOLDER_TEXT.to_string(),
        "chat.recommended" => {
            let action = json_str(content, "action")
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            let suffix = action
                .strip_prefix("recommened.")
                .or_else(|| action.strip_prefix("recommender."))
                .unwrap_or(action.as_str());
            let params = parse_json_field(content.get("params"));
            let title = json_str(content, "title").and_then(clean_preview_str);
            match suffix {
                "userinfo" | "user" | "vip" | "oa" => title
                    .or_else(|| {
                        params.as_ref().and_then(|p| {
                            json_str(p, "dName")
                                .or_else(|| json_str(p, "displayName"))
                                .or_else(|| json_str(p, "name"))
                                .and_then(clean_preview_str)
                        })
                    })
                    .unwrap_or_else(|| "[Danh thiếp]".to_string()),
                "misscall" | "missgroupcall" | "calling" | "calltime" | "receivecall" | "call"
                | "groupcall" => {
                    let is_video = params.as_ref().is_some_and(|p| {
                        json_bool_or_int(p.get("isVideo"))
                            || json_i64(p.get("callType").or_else(|| p.get("type"))) == Some(2)
                            || json_str(p, "callType")
                                .or_else(|| json_str(p, "type"))
                                .is_some_and(|s| s.eq_ignore_ascii_case("video"))
                    }) || action.contains("video");
                    let fallback = match suffix {
                        "missgroupcall" => {
                            if is_video {
                                "Cuộc gọi video nhóm nhỡ"
                            } else {
                                "Cuộc gọi nhóm nhỡ"
                            }
                        }
                        "misscall" => {
                            if is_video {
                                "Cuộc gọi video nhỡ"
                            } else {
                                "Cuộc gọi nhỡ"
                            }
                        }
                        "groupcall" => {
                            if is_video {
                                "Cuộc gọi video nhóm"
                            } else {
                                "Cuộc gọi nhóm"
                            }
                        }
                        "calling" => {
                            if is_video {
                                "Cuộc gọi video đi"
                            } else {
                                "Cuộc gọi thoại đi"
                            }
                        }
                        "receivecall" => {
                            if is_video {
                                "Cuộc gọi video đến"
                            } else {
                                "Cuộc gọi thoại đến"
                            }
                        }
                        _ => {
                            if is_video {
                                "Cuộc gọi video"
                            } else {
                                "Cuộc gọi thoại"
                            }
                        }
                    };
                    title.unwrap_or_else(|| fallback.to_string())
                }
                "group" => title
                    .or_else(|| {
                        params.as_ref().and_then(|p| {
                            json_str(p, "groupName")
                                .or_else(|| json_str(p, "name"))
                                .and_then(clean_preview_str)
                        })
                    })
                    .unwrap_or_else(|| "[Nhóm]".to_string()),
                "stickerset" | "sticker" => "[Sticker]".to_string(),
                _ => title.unwrap_or_else(|| "[Liên kết]".to_string()),
            }
        }
        "chat.ecard" => parse_json_field(content.get("params"))
            .and_then(|p| json_str(&p, "previewTxt"))
            .and_then(clean_preview_str)
            .or_else(|| json_str(content, "title").and_then(clean_preview_str))
            .unwrap_or_else(|| "[Thiệp]".to_string()),
        _ => json_str(content, "title")
            .or_else(|| json_str(content, "description"))
            .or_else(|| json_str(content, "msg"))
            .and_then(clean_preview_str)
            .unwrap_or_default(),
    }
}

fn map_cli_msg_type(cli_msg_type: i32) -> &'static str {
    match cli_msg_type {
        31 => "chat.voice",
        32 => "chat.photo",
        36 => "chat.sticker",
        37 => "chat.doodle",
        38 => "chat.link",
        43 => "chat.location.new",
        44 => "chat.video.msg",
        46 => "share.file",
        49 => "chat.gif",
        _ => "webchat",
    }
}

fn map_msg_type_to_cli(msg_type: &str) -> i32 {
    match msg_type {
        "chat.voice" => 31,
        "chat.photo" => 32,
        "chat.sticker" => 36,
        "chat.doodle" => 37,
        "chat.link" | "chat.recommended" => 38,
        "chat.location.new" => 43,
        "chat.video.msg" => 44,
        "share.file" => 46,
        "chat.gif" => 49,
        _ => 1,
    }
}

fn parse_json_field(val: Option<&serde_json::Value>) -> Option<serde_json::Value> {
    match val? {
        serde_json::Value::String(s) => serde_json::from_str::<serde_json::Value>(s.trim()).ok(),
        other if !other.is_null() => Some(other.clone()),
        _ => None,
    }
}

fn json_str(obj: &serde_json::Value, key: &str) -> Option<String> {
    let val = obj.get(key)?;
    match val {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn json_i64(val: Option<&serde_json::Value>) -> Option<i64> {
    match val? {
        serde_json::Value::Number(n) => n.as_i64(),
        serde_json::Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn json_u32(val: Option<&serde_json::Value>) -> Option<u32> {
    let v = json_i64(val)?;
    u32::try_from(v).ok()
}

fn json_bool_or_int(val: Option<&serde_json::Value>) -> bool {
    match val {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        Some(serde_json::Value::String(s)) => {
            let t = s.trim();
            t == "1" || t.eq_ignore_ascii_case("true")
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;
    use zalo_proto::auth::ZaloSession;
    use zalo_proto::crypto::{decode_aes, encode_aes};
    use zalo_proto::decrypt_media_by_url;
    use zalo_proto::models::{LoginInfo, ParsedLinkMedia, ServerInfo, SocketSettings};
    use zalo_proto::version::{ApiVersionInfo, DEFAULT_API_TYPE};
    use zalo_proto::ws::WsConfig;

    fn test_client_for_uid(uid: &str, chat_e2e_base: &str, api_type: u32) -> ZaloClient {
        let secret_key = encode_wire_b64(&[7u8; 16]);
        let mut server_info = ServerInfo::default();
        server_info.settings.features.sharefile.chunk_size_file = 524_288;
        let session = ZaloSession {
            uid: uid.to_string(),
            imei: format!("imei-{uid}"),
            secret_key,
            user_agent: "ZaloTest/1.0".to_string(),
            language: "vi".to_string(),
            api_version: ApiVersionInfo {
                api_type,
                api_version: 697,
            },
            computer_name: "TEST-PC".to_string(),
            cookies: Vec::new(),
            login_info: LoginInfo {
                zpw_service_map_v3: zalo_proto::models::ZpwServiceMap {
                    chat_e2e: vec![chat_e2e_base.to_string()],
                    file: vec![chat_e2e_base.to_string()],
                    ..Default::default()
                },
                ..Default::default()
            },
            server_info,
            zpw_chts_new: Vec::new(),
            zpw_ctrs_new: Vec::new(),
        };
        ZaloClient::from_session(session).unwrap()
    }

    fn test_ws_handle_with_url(client: &ZaloClient, ws_url: &str) -> WsHandle {
        let callbacks = Arc::new(Mutex::new(HashMap::new()));
        let (handle, _rx) = WsHandle::connect(
            client.http().clone(),
            WsConfig {
                uid: client.uid().to_string(),
                urls: vec![ws_url.to_string()],
                socket_settings: SocketSettings::default(),
                self_listen: false,
                retry_on_close: false,
            },
            callbacks,
        )
        .unwrap();
        handle
    }

    fn test_ws_handle(client: &ZaloClient) -> WsHandle {
        test_ws_handle_with_url(client, "ws://127.0.0.1:1")
    }

    fn sha1_ws_accept(ws_key: &str) -> String {
        let mut msg = format!("{ws_key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").into_bytes();
        let bit_len = (msg.len() as u64) * 8;
        msg.push(0x80);
        while (msg.len() % 64) != 56 {
            msg.push(0);
        }
        msg.extend_from_slice(&bit_len.to_be_bytes());
        let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
        for chunk in msg.as_chunks::<64>().0 {
            let mut w = [0u32; 80];
            for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
                w[i] = u32::from_be_bytes(*word);
            }
            for i in 16..80 {
                w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
            }
            let [mut a, mut b, mut c, mut d, mut e] = h;
            for (i, &wi) in w.iter().enumerate() {
                let (f, k) = match i {
                    0..=19 => ((b & c) | ((!b) & d), 0x5A827999),
                    20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                    40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                    _ => (b ^ c ^ d, 0xCA62C1D6),
                };
                let temp = a
                    .rotate_left(5)
                    .wrapping_add(f)
                    .wrapping_add(e)
                    .wrapping_add(k)
                    .wrapping_add(wi);
                e = d;
                d = c;
                c = b.rotate_left(30);
                b = a;
                a = temp;
            }
            h[0] = h[0].wrapping_add(a);
            h[1] = h[1].wrapping_add(b);
            h[2] = h[2].wrapping_add(c);
            h[3] = h[3].wrapping_add(d);
            h[4] = h[4].wrapping_add(e);
        }
        let mut out = [0u8; 20];
        for (i, word) in h.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        encode_wire_b64(&out)
    }

    async fn read_mock_ws_frame(sock: &mut tokio::net::TcpStream) -> Option<(u8, Vec<u8>)> {
        let mut hdr = [0u8; 2];
        if sock.read_exact(&mut hdr).await.is_err() {
            return None;
        }
        let opcode = hdr[0] & 0x0f;
        let masked = (hdr[1] & 0x80) != 0;
        let mut len = u64::from(hdr[1] & 0x7f);
        if len == 126 {
            let mut ext = [0u8; 2];
            sock.read_exact(&mut ext).await.ok()?;
            len = u64::from(u16::from_be_bytes(ext));
        } else if len == 127 {
            let mut ext = [0u8; 8];
            sock.read_exact(&mut ext).await.ok()?;
            len = u64::from_be_bytes(ext);
        }
        let mask_key = if masked {
            let mut m = [0u8; 4];
            sock.read_exact(&mut m).await.ok()?;
            Some(m)
        } else {
            None
        };
        let mut payload = vec![0u8; usize::try_from(len).ok()?];
        sock.read_exact(&mut payload).await.ok()?;
        if let Some(m) = mask_key {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= m[i % 4];
            }
        }
        Some((opcode, payload))
    }

    async fn write_mock_ws_binary(sock: &mut tokio::net::TcpStream, payload: &[u8]) {
        let mut frame = Vec::with_capacity(payload.len() + 10);
        frame.push(0x82);
        if payload.len() < 126 {
            frame.push(payload.len() as u8);
        } else if payload.len() <= u16::MAX as usize {
            frame.push(126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        } else {
            frame.push(127);
            frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
        frame.extend_from_slice(payload);
        let _ = sock.write_all(&frame).await;
        let _ = sock.flush().await;
    }

    fn register_local_identity_and_prekeys(
        db: &ZaloDb,
        uid: &str,
        device_id: i32,
        reg_id: u32,
    ) -> (EcKeyPair, EcKeyPair, EcKeyPair) {
        let ik = derive_identity_key_pair(uid, device_id);
        let spk = generate_random_key_pair();
        let rand64 = random_bytes_64();
        let sig = xeddsa_sign(&ik.priv_key, &spk.pub_key, &rand64);
        let opk = generate_random_key_pair();
        let now_ms = 1_700_000_000_000i64;

        db.upsert_e2ee_identity(&DbE2eeIdentity {
            key_id: format!("{uid}.{device_id}"),
            pub_key_b64: encode_wire_b64(&ik.pub_key),
            priv_key_b64: encode_wire_b64(&ik.priv_key),
            reg_id,
            ts: now_ms,
            version: 1,
        })
        .unwrap();
        db.upsert_e2ee_signed_prekey(&DbE2eeKeyRecord {
            key_id: reg_id + 1,
            pub_key_b64: encode_wire_b64(&spk.pub_key),
            priv_key_b64: encode_wire_b64(&spk.priv_key),
            signature_b64: encode_wire_b64(&sig),
            reg_id,
            ts: now_ms,
            version: 1,
        })
        .unwrap();
        db.upsert_e2ee_prekeys_batch(&[DbE2eeKeyRecord {
            key_id: reg_id + 3,
            pub_key_b64: encode_wire_b64(&opk.pub_key),
            priv_key_b64: encode_wire_b64(&opk.priv_key),
            signature_b64: String::new(),
            reg_id,
            ts: now_ms,
            version: 1,
        }])
        .unwrap();

        (ik, spk, opk)
    }

    fn setup_alice_and_bob(
        base_url: &str,
    ) -> (
        ZaloDb,
        ZaloDb,
        E2eeService,
        E2eeService,
        WsHandle,
        WsHandle,
    ) {
        let alice_db = ZaloDb::open_in_memory().unwrap();
        let bob_db = ZaloDb::open_in_memory().unwrap();

        let alice_client = test_client_for_uid("111111", base_url, DESKTOP_WIN_API_TYPE);
        let bob_client = test_client_for_uid("222222", base_url, DESKTOP_WIN_API_TYPE);
        let alice_ws = test_ws_handle(&alice_client);
        let bob_ws = test_ws_handle(&bob_client);

        let alice_svc = E2eeService::new(alice_db.clone(), alice_client, alice_ws.clone());
        let bob_svc = E2eeService::new(bob_db.clone(), bob_client, bob_ws.clone());

        let alice_reg = 3100u32;
        let (alice_ik, _, _) =
            register_local_identity_and_prekeys(&alice_db, "111111", DEVICE_PC, alice_reg);

        let bob_reg = 5100u32;
        let (bob_ik, bob_spk, bob_opk) =
            register_local_identity_and_prekeys(&bob_db, "222222", DEVICE_PC, bob_reg);
        let bob_sig = decode_wire_b64(
            &bob_db
                .get_e2ee_signed_prekey(bob_reg + 1)
                .unwrap()
                .unwrap()
                .signature_b64,
        )
        .unwrap();

        let bob_bundle = PreKeyBundleInput {
            registration_id: bob_reg,
            identity_key: bob_ik.pub_key.to_vec(),
            signed_pre_key_id: bob_reg + 1,
            signed_pre_key: bob_spk.pub_key.to_vec(),
            signed_pre_key_sig: bob_sig,
            pre_key_id: Some(bob_reg + 3),
            pre_key: Some(bob_opk.pub_key.to_vec()),
        };
        let alice_to_bob = init_initiator_session(&alice_ik, alice_reg, &bob_bundle).unwrap();
        alice_db
            .upsert_e2ee_session(
                &E2eeService::session_identifier("222222", DEVICE_PC),
                &alice_to_bob.to_json_string().unwrap(),
                1000,
            )
            .unwrap();

        (alice_db, bob_db, alice_svc, bob_svc, alice_ws, bob_ws)
    }

    fn make_encrypted_ok_http_response(sk: &str, data_json: serde_json::Value) -> String {
        let inner = serde_json::json!({
            "error_code": 0,
            "error_message": "Successful",
            "data": data_json
        });
        let enc = encode_aes(sk, &inner.to_string()).unwrap();
        let outer = serde_json::json!({
            "error_code": 0,
            "error_message": "Successful",
            "data": enc
        })
        .to_string();
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            outer.len(),
            outer
        )
    }

    fn extract_form_param(raw: &str, target_key: &str) -> Option<String> {
        raw.split('&').find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            if k == target_key {
                Some(decode_percent_utf8(&v.replace('+', " ")))
            } else {
                None
            }
        })
    }

    #[tokio::test]
    async fn decrypt_personal_cloud_private_key_across_self_devices() {
        let db = ZaloDb::open_in_memory().unwrap();
        let client = test_client_for_uid("111111", "http://127.0.0.1:1", DESKTOP_WIN_API_TYPE);
        let ws = test_ws_handle(&client);
        let svc = E2eeService::new(db.clone(), client, ws.clone());
        assert_eq!(svc.device_id(), DEVICE_PC);

        let pc_reg_id = 4200u32;
        let (pc_ik, pc_spk, pc_opk) =
            register_local_identity_and_prekeys(&db, "111111", DEVICE_PC, pc_reg_id);
        let pc_sig = decode_wire_b64(
            &db.get_e2ee_signed_prekey(pc_reg_id + 1)
                .unwrap()
                .unwrap()
                .signature_b64,
        )
        .unwrap();

        let mobile_ik = derive_identity_key_pair("111111", DEVICE_MOBILE);
        let bundle = PreKeyBundleInput {
            registration_id: pc_reg_id,
            identity_key: pc_ik.pub_key.to_vec(),
            signed_pre_key_id: pc_reg_id + 1,
            signed_pre_key: pc_spk.pub_key.to_vec(),
            signed_pre_key_sig: pc_sig,
            pre_key_id: Some(pc_reg_id + 3),
            pre_key: Some(pc_opk.pub_key.to_vec()),
        };
        let mut mobile_sess = init_initiator_session(&mobile_ik, 1001, &bundle).unwrap();

        let expected_pkcs1_b64 = encode_wire_b64(b"mock-der-pkcs1-private-key-bytes");
        let (_, encrypted_key_b64, _) = encrypt_message_b64(
            &mut mobile_sess,
            expected_pkcs1_b64.as_bytes(),
            &mobile_ik,
            1001,
        )
        .unwrap();

        let decrypted = svc
            .decrypt_personal_cloud_private_key(&encrypted_key_b64)
            .unwrap();
        assert_eq!(decrypted, expected_pkcs1_b64);
        assert_eq!(db.get_e2ee_prekey(pc_reg_id + 3).unwrap(), None);

        ws.stop();
    }

    #[tokio::test]
    async fn outgoing_and_incoming_message_field_roundtrip_and_cache() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let srv = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await.unwrap();
                let body = r#"{"error_code":0,"error_message":"Successful","data":""}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let (_alice_db, _bob_db, alice_svc, bob_svc, alice_ws, bob_ws) =
            setup_alice_and_bob(&base_url);

        let text_lp = alice_svc
            .build_text_list_params(&[("222222".to_string(), DEVICE_PC)], "Xin chào Signal!", 0)
            .unwrap();
        let text_cipher = text_lp[0]["content"].as_str().unwrap().to_string();

        let photo_plain = b"fake-jpeg-payload-for-roundtrip-check";
        let (photo_cipher_bytes, media_sess_b64) =
            E2eeService::encrypt_media_linear(photo_plain).unwrap();
        let uploaded_img = UploadedImage {
            normal_url: "https://cdn.zalo.me/img/normal.jpg".to_string(),
            hd_url: "https://cdn.zalo.me/img/hd.jpg".to_string(),
            thumb_url: "https://cdn.zalo.me/img/thumb.jpg".to_string(),
            photo_id: "ph_1".to_string(),
            client_file_id: 1002,
            chunk_id: 1,
            width: 800,
            height: 600,
            total_size: photo_cipher_bytes.len() as u64,
            hd_size: photo_cipher_bytes.len() as u64,
        };
        let photo_lp = alice_svc
            .build_photo_list_params(
                &[("222222".to_string(), DEVICE_PC)],
                &uploaded_img,
                "Ảnh E2EE",
                Some(&media_sess_b64),
                0,
                None,
            )
            .unwrap();

        let incoming_items = vec![
            serde_json::json!({
                "msgId": "90001",
                "cliMsgId": "1001",
                "msgType": "webchat",
                "uidFrom": "111111",
                "idTo": "222222",
                "dName": "Alice",
                "ts": 1700000001000i64,
                "content": text_cipher,
                "paramsExt": { "platformType": DEVICE_PC },
            }),
            serde_json::json!({
                "msgId": "90002",
                "cliMsgId": "1002",
                "msgType": "chat.photo",
                "uidFrom": "111111",
                "idTo": "222222",
                "dName": "Alice",
                "ts": 1700000002000i64,
                "content": {
                    "title": photo_lp[0]["desc"].clone(),
                    "href": photo_lp[0]["normalUrl"].clone(),
                    "thumb": photo_lp[0]["thumbUrl"].clone(),
                    "params": serde_json::json!({
                        "hd": photo_lp[0]["hdUrl"].clone(),
                        "width": 800,
                        "height": 600
                    }).to_string()
                },
                "paramsExt": { "platformType": DEVICE_PC },
            }),
        ];

        let decrypted = bob_svc.decrypt_incoming_items(551, &incoming_items).await;
        assert_eq!(decrypted.len(), 2);

        assert_eq!(decrypted[0].msg_type, "webchat");
        assert_eq!(decrypted[0].content_text, "Xin chào Signal!");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&decrypted[0].content_json).unwrap(),
            serde_json::json!("Xin chào Signal!")
        );
        let extra0: serde_json::Value = serde_json::from_str(&decrypted[0].extra_json).unwrap();
        assert_eq!(extra0["e2ee"], true);

        assert_eq!(decrypted[1].msg_type, "chat.photo");
        assert_eq!(decrypted[1].content_text, "Ảnh E2EE");
        let photo_json: serde_json::Value =
            serde_json::from_str(&decrypted[1].content_json).unwrap();
        let restored_href = photo_json["href"].as_str().unwrap();
        assert_eq!(
            decrypt_media_by_url(restored_href, &photo_cipher_bytes).unwrap(),
            photo_plain
        );

        let replayed = bob_svc.decrypt_incoming_items(515, &incoming_items).await;
        assert_eq!(replayed.len(), 2);
        assert_eq!(replayed[0].content_text, "Xin chào Signal!");
        assert_eq!(replayed[1].content_text, "Ảnh E2EE");

        srv.await.unwrap();
        alice_ws.stop();
        bob_ws.stop();
    }

    #[tokio::test]
    async fn e2ee_metadata_enabled_and_device_session_key_checks() {
        let db = ZaloDb::open_in_memory().unwrap();
        let client = test_client_for_uid("111111", "http://127.0.0.1:1", DESKTOP_WIN_API_TYPE);
        let ws = test_ws_handle(&client);
        let svc = E2eeService::new(db.clone(), client, ws.clone());

        assert!(!svc.is_thread_enabled("222222"));

        svc.update_metadata_device("222222", DEVICE_PC, 8484, false, 1000);
        svc.set_thread_enabled("222222", false).unwrap();
        assert!(svc.is_thread_enabled("222222"));

        svc.mark_device_inactive("222222", DEVICE_PC, 2000);
        let meta = db.get_e2ee_metadata("222222").unwrap().unwrap();
        let devs: Vec<E2eeDeviceInfo> = serde_json::from_str(&meta.devices_json).unwrap();
        assert_eq!(devs.len(), 1);
        assert_eq!(devs[0].session_key, 8484);
        assert!(devs[0].inactive);

        svc.set_thread_disabled("222222", 3000, "").unwrap();
        assert!(!svc.is_thread_enabled("222222"));

        ws.stop();
    }

    #[tokio::test]
    async fn rebind_transport_and_offline_queue_pagination() {
        let db = ZaloDb::open_in_memory().unwrap();
        let pc_client = test_client_for_uid("111111", "http://127.0.0.1:1", DESKTOP_WIN_API_TYPE);
        let ws = test_ws_handle(&pc_client);
        let svc = E2eeService::new(db, pc_client, ws.clone());

        assert_eq!(svc.my_uid(), "111111");
        assert_eq!(svc.device_id(), DEVICE_PC);
        assert_eq!(svc.identity_key_id(), "111111.2");
        assert_eq!(svc.offline_queue_commands(), [513, 713, 516]);

        svc.record_sent_message(
            "222222",
            42,
            CachedSendKind::Text {
                text: "cached".to_string(),
                ttl: 0,
            },
        );
        {
            let mut cache = svc.inner.cache.lock().unwrap();
            cache.last_sync_state = Some(E2eeSyncState {
                initialized: true,
                registration_id: 777,
                last_sync_ts: 1_700_000_000_000,
                enabled_thread_count: 3,
            });
            cache.next_opk_offset = 40;
            cache.offline_cursors.insert((515, 0), "cur-515".to_string());
        }

        // Same UID rebind (e.g. WS reconnect / proxy update) must preserve all in-memory caches.
        let pc_client_2 = test_client_for_uid("111111", "http://127.0.0.1:2", DESKTOP_WIN_API_TYPE);
        let ws_2 = test_ws_handle(&pc_client_2);
        svc.rebind_transport(pc_client_2, ws_2.clone(), "111111");
        assert_eq!(svc.my_uid(), "111111");
        assert_eq!(svc.last_sync_state().unwrap().registration_id, 777);
        {
            let cache = svc.inner.cache.lock().unwrap();
            assert!(cache.sent_messages.contains_key(&42));
            assert_eq!(cache.next_opk_offset, 40);
            assert_eq!(
                cache.offline_cursors.get(&(515, 0)).map(String::as_str),
                Some("cur-515")
            );
        }

        // Switching to a different UID must clear caches and update transport.
        let web_client = test_client_for_uid("999999", "http://127.0.0.1:1", DEFAULT_API_TYPE);
        let ws_web = test_ws_handle(&web_client);
        svc.rebind_transport(web_client, ws_web.clone(), "999999");

        assert_eq!(svc.my_uid(), "999999");
        assert_eq!(svc.device_id(), DEVICE_WEB);
        assert_eq!(svc.identity_key_id(), "999999.1");
        assert_eq!(svc.offline_queue_commands(), [515, 715, 517]);
        assert!(svc.last_sync_state().is_none());
        {
            let cache = svc.inner.cache.lock().unwrap();
            assert!(cache.sent_messages.is_empty());
            assert_eq!(cache.next_opk_offset, 0);
            assert!(cache.offline_cursors.is_empty());
        }

        svc.sync_offline_queues().unwrap();
        assert!(
            svc.request_next_offline_page(515, 1, true, Some("act-1"))
                .unwrap()
        );
        // Repeated cursor must terminate pagination cleanly
        assert!(
            !svc.request_next_offline_page(515, 1, true, Some("act-1"))
                .unwrap()
        );
        assert!(
            svc.request_next_offline_page(515, 1, true, Some("act-2"))
                .unwrap()
        );
        assert!(
            !svc.request_next_offline_page(515, 1, false, Some("act-3"))
                .unwrap()
        );

        ws.stop();
        ws_2.stop();
        ws_web.stop();
    }

    #[tokio::test]
    async fn list_params_per_field_encryption_and_forward_msg_type() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let tmp_client = test_client_for_uid("111111", &base_url, DESKTOP_WIN_API_TYPE);
        let sk = tmp_client.secret_key().to_string();

        let srv = tokio::spawn(async move {
            for idx in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 16384];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let first_line = req.lines().next().unwrap_or("");
                if idx == 0 {
                    assert!(first_line.starts_with("POST /api/e2ee/pc/message/forward"));
                    let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
                    let params_val = extract_form_param(body, "params").unwrap();
                    let decoded = decode_aes(&sk, &params_val).unwrap();
                    let parsed: serde_json::Value = serde_json::from_str(&decoded).unwrap();
                    assert_eq!(parsed["msgType"], "chat.video.msg");
                    let lp: Vec<serde_json::Value> =
                        serde_json::from_str(parsed["listParams"].as_str().unwrap()).unwrap();
                    assert!(looks_like_signal_wire(lp[0]["title"].as_str().unwrap()));
                    let v_url = lp[0]["videoUrl"].as_str().unwrap();
                    assert!(extract_e2esession_params(v_url).is_some());
                    let resp = make_encrypted_ok_http_response(
                        &sk,
                        serde_json::json!({ "msgId": "88001", "err": 0 }),
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                } else if idx == 1 {
                    assert!(first_line.starts_with("POST /api/e2ee/pc/message/link"));
                    let resp = make_encrypted_ok_http_response(
                        &sk,
                        serde_json::json!({ "msgId": "88002", "err": 0 }),
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                } else {
                    assert!(first_line.starts_with("POST /api/message/photo_original/upload"));
                    let query = first_line
                        .split_whitespace()
                        .nth(1)
                        .and_then(|p| p.split_once('?').map(|(_, q)| q))
                        .unwrap_or("");
                    let params_val = extract_form_param(query, "params").unwrap();
                    let decoded = decode_aes(&sk, &params_val).unwrap();
                    let parsed: serde_json::Value = serde_json::from_str(&decoded).unwrap();
                    assert_eq!(parsed["isE2EE"], 1);
                    assert_eq!(parsed["eeType"], "1");
                    let resp = make_encrypted_ok_http_response(
                        &sk,
                        serde_json::json!({
                            "finished": 1,
                            "clientFileId": 55,
                            "chunkId": 1,
                            "photoId": "ph_e2ee_99",
                            "normalUrl": "https://cdn.zalo.me/e2ee/n.jpg",
                            "hdUrl": "https://cdn.zalo.me/e2ee/hd.jpg",
                            "thumbUrl": "https://cdn.zalo.me/e2ee/t.jpg"
                        }),
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                }
            }
        });

        let (_alice_db, _bob_db, alice_svc, _bob_svc, alice_ws, bob_ws) =
            setup_alice_and_bob(&base_url);

        let reply_quote = SendMessageQuote {
            content: serde_json::json!({
                "title": "SecretDoc.pdf",
                "href": "https://cdn.zalo.me/f.pdf?e2esession=plainKey123==&version=1",
                "thumb": "https://cdn.zalo.me/t.jpg?e2esession=plainKey123==&version=1"
            }),
            msg_type: "share.file".to_string(),
            property_ext: None,
            uid_from: "222222".to_string(),
            msg_id: "7001".to_string(),
            cli_msg_id: "6001".to_string(),
            ts: 1_700_000_000_000,
            ttl: 0,
        };
        let reply_lp = alice_svc
            .build_reply_list_params(
                &[("222222".to_string(), DEVICE_PC)],
                "Reply text",
                &reply_quote,
                0,
            )
            .unwrap();
        let qmsg_attach: serde_json::Value =
            serde_json::from_str(reply_lp[0]["qmsgAttach"].as_str().unwrap()).unwrap();
        assert!(looks_like_signal_wire(qmsg_attach["title"].as_str().unwrap()));
        let qa_sess = extract_e2esession_params(qmsg_attach["href"].as_str().unwrap())
            .unwrap()
            .0;
        assert!(looks_like_signal_wire(&qa_sess));

        let voice_lp = alice_svc
            .build_voice_list_params(
                &[("222222".to_string(), DEVICE_PC)],
                "https://cdn.zalo.me/v.m4a",
                "voice.m4a",
                4500,
                2048,
                Some("mediaSessVoiceB64=="),
                0,
            )
            .unwrap();
        assert!(looks_like_signal_wire(voice_lp[0]["title"].as_str().unwrap()));
        assert!(looks_like_signal_wire(
            &extract_e2esession_params(voice_lp[0]["voiceUrl"].as_str().unwrap())
                .unwrap()
                .0
        ));

        let gif_lp = alice_svc
            .build_gif_list_params(
                &[("222222".to_string(), DEVICE_PC)],
                &UploadedFile {
                    is_video: false,
                    file_url: "https://cdn.zalo.me/anim.gif".to_string(),
                    file_id: "gif1".to_string(),
                    client_file_id: 1,
                    chunk_id: 1,
                    checksum: "abcd".to_string(),
                    total_size: 512,
                    file_name: "funny.gif".to_string(),
                },
                "https://cdn.zalo.me/anim_thumb.png",
                "haha",
                120,
                120,
                Some("gifSessB64=="),
                0,
            )
            .unwrap();
        assert!(looks_like_signal_wire(gif_lp[0]["fileName"].as_str().unwrap()));
        assert!(looks_like_signal_wire(gif_lp[0]["msg"].as_str().unwrap()));

        let video_out = alice_svc
            .send_uploaded_video(
                "222222",
                "https://cdn.zalo.me/vid.mp4",
                "https://cdn.zalo.me/vid.jpg",
                "clip.mp4",
                1280,
                720,
                3000,
                4096,
                Some("vidSessB64=="),
                None,
                0,
                Some(9001),
            )
            .await
            .unwrap();
        assert_eq!(video_out.msg_id, "88001");

        let link_out = alice_svc
            .send_link(
                "222222",
                &SendLinkOptions {
                    msg: Some("Check this".to_string()),
                    link: "https://example.com/article".to_string(),
                    ..Default::default()
                },
                &ParsedLink {
                    href: "https://example.com/article".to_string(),
                    title: "Example Article".to_string(),
                    desc: "Description".to_string(),
                    src: "example.com".to_string(),
                    thumb: "https://example.com/thumb.png".to_string(),
                    media: ParsedLinkMedia::default(),
                    stream_icon: String::new(),
                },
                Some(9002),
            )
            .await
            .unwrap();
        assert_eq!(link_out.msg_id, "88002");

        let (uploaded_e2ee, sess_b64) = alice_svc
            .upload_e2ee_media(
                "222222",
                b"plaintext-image-bytes",
                "secret.png",
                Some(64),
                Some(64),
                None,
                None,
                None,
            )
            .await
            .unwrap();
        assert!(!sess_b64.is_empty());
        assert!(matches!(
            uploaded_e2ee,
            UploadAttachmentResult::Image(img) if img.photo_id == "ph_e2ee_99"
        ));

        srv.await.unwrap();
        alice_ws.stop();
        bob_ws.stop();
    }

    #[tokio::test]
    async fn renew_403_410_preserves_e2esession_and_retry_succeeds() {
        let raw_b64 = "AbC+123/xyz==";
        let old_url = format!("https://cdn.zalo.me/media/photo.jpg?e2esession={raw_b64}&version=2");
        let renewed = E2eeService::preserve_e2esession_on_renew(
            &old_url,
            "https://cdn-new.zalo.me/media/photo.jpg?token=fresh",
        );
        assert_eq!(
            extract_e2esession_params(&renewed),
            Some((raw_b64.to_string(), 2))
        );
        assert!(renewed.contains("token=fresh"));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let tmp_client = test_client_for_uid("111111", &base_url, DESKTOP_WIN_API_TYPE);
        let sk = tmp_client.secret_key().to_string();
        let sk_http = sk.clone();

        let srv = tokio::spawn(async move {
            // 1. First photo send returns HTTP 403
            let (mut s1, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 8192];
            let _ = s1.read(&mut buf).await.unwrap();
            let body403 = r#"{"error_code":403,"error_message":"Forbidden"}"#;
            let resp403 = format!(
                "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body403.len(),
                body403
            );
            s1.write_all(resp403.as_bytes()).await.unwrap();

            // 2. Retry photo send after scoped peer re-init succeeds and still preserves ?e2esession=
            let (mut s2, _) = listener.accept().await.unwrap();
            let n2 = s2.read(&mut buf).await.unwrap();
            let req2 = String::from_utf8_lossy(&buf[..n2]).to_string();
            let body2 = req2.split("\r\n\r\n").nth(1).unwrap_or("");
            let params_val = extract_form_param(body2, "params").unwrap();
            let decoded = decode_aes(&sk_http, &params_val).unwrap();
            let parsed: serde_json::Value = serde_json::from_str(&decoded).unwrap();
            let lp: Vec<serde_json::Value> =
                serde_json::from_str(parsed["listParams"].as_str().unwrap()).unwrap();
            assert!(extract_e2esession_params(lp[0]["normalUrl"].as_str().unwrap()).is_some());

            let resp2 = make_encrypted_ok_http_response(
                &sk_http,
                serde_json::json!({ "msgId": "88403", "err": 0 }),
            );
            s2.write_all(resp2.as_bytes()).await.unwrap();
        });

        let (alice_db, bob_db, _old_alice_svc, _bob_svc, old_alice_ws, bob_ws) =
            setup_alice_and_bob(&base_url);
        old_alice_ws.stop();

        // Seed an unrelated peer session ("333333") that MUST remain untouched on 403 for "222222".
        let unrelated_addr = E2eeService::session_identifier("333333", DEVICE_PC);
        let existing_bob_sess = alice_db
            .get_e2ee_session(&E2eeService::session_identifier("222222", DEVICE_PC))
            .unwrap()
            .unwrap();
        alice_db
            .upsert_e2ee_session(&unrelated_addr, &existing_bob_sess, 1234)
            .unwrap();

        // Build Bob's fresh prekey bundle JSON for mock 541 response.
        let bob_id = bob_db.get_e2ee_identity("222222.2").unwrap().unwrap();
        let bob_spk = bob_db.get_e2ee_signed_prekey(bob_id.reg_id + 1).unwrap().unwrap();
        let bob_opk = bob_db.get_e2ee_prekey(bob_id.reg_id + 3).unwrap().unwrap();
        let bob_bundle_entry = serde_json::json!({
            "uid": "222222",
            "keys": [{
                "deviceId": DEVICE_PC,
                "preKey": {
                    "iKey": { "id": bob_id.reg_id, "key": bob_id.pub_key_b64 },
                    "signature": bob_spk.signature_b64,
                    "spKey": { "id": bob_spk.key_id, "key": bob_spk.pub_key_b64 },
                },
                "opKeys": [{ "id": bob_opk.key_id, "key": bob_opk.pub_key_b64 }]
            }]
        });

        let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let ws_url = format!("ws://{ws_addr}");
        let sk_ws = sk.clone();
        let ws_srv = tokio::spawn(async move {
            let (mut sock, _) = ws_listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let mut tmp = [0u8; 2048];
            loop {
                let n = sock.read(&mut tmp).await.unwrap();
                if n == 0 {
                    return;
                }
                raw.extend_from_slice(&tmp[..n]);
                if raw.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let req_text = String::from_utf8_lossy(&raw);
            let ws_key = req_text
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.trim().eq_ignore_ascii_case("sec-websocket-key").then(|| v.trim())
                })
                .unwrap();
            let accept = sha1_ws_accept(ws_key);
            let upgrade = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            sock.write_all(upgrade.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();

            let handshake = zalo_proto::ws::encode_ws_frame(
                1,
                1,
                1,
                &serde_json::json!({ "key": sk_ws }),
            )
            .unwrap();
            write_mock_ws_binary(&mut sock, &handshake).await;

            while let Some((opcode, payload)) = read_mock_ws_frame(&mut sock).await {
                if opcode == 0x8 {
                    break;
                }
                if payload.len() < 4 {
                    continue;
                }
                let cmd = u16::from_le_bytes([payload[1], payload[2]]);
                // 403/410 recovery must NEVER call global cmd 540 reregister_fresh_keys
                assert_ne!(cmd, 540, "403 recovery must not invoke global cmd 540");
                let req_json: serde_json::Value =
                    serde_json::from_slice(&payload[4..]).unwrap_or_default();
                let req_id = req_json["reqId"].as_str().unwrap_or("").to_string();
                let resp_inner = match cmd {
                    541 => serde_json::json!({
                        "reqId": req_id,
                        "error_code": 0,
                        "data": { "keys": [bob_bundle_entry.clone()] }
                    }),
                    _ => serde_json::json!({
                        "reqId": req_id,
                        "error_code": 0,
                        "data": {}
                    }),
                };
                let frame = zalo_proto::ws::encode_ws_frame(
                    1,
                    cmd,
                    0,
                    &serde_json::json!({
                        "encrypt": 0,
                        "data": resp_inner.to_string()
                    }),
                )
                .unwrap();
                write_mock_ws_binary(&mut sock, &frame).await;
            }
        });

        let alice_ws = test_ws_handle_with_url(&tmp_client, &ws_url);
        let alice_svc = E2eeService::new(alice_db.clone(), tmp_client, alice_ws.clone());
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let (_, media_sess_b64) = E2eeService::encrypt_media_linear(b"secret-photo").unwrap();
        let img = UploadedImage {
            normal_url: "https://cdn.zalo.me/img/n.jpg".to_string(),
            hd_url: "https://cdn.zalo.me/img/hd.jpg".to_string(),
            thumb_url: "https://cdn.zalo.me/img/t.jpg".to_string(),
            photo_id: "ph_403".to_string(),
            client_file_id: 77,
            chunk_id: 1,
            width: 100,
            height: 100,
            total_size: 12,
            hd_size: 12,
        };
        let outcome = alice_svc
            .send_uploaded_photo("222222", &img, "", Some(&media_sess_b64), 0, Some(7701))
            .await
            .unwrap();
        assert_eq!(outcome.msg_id, "88403");
        assert_eq!(
            alice_db.get_e2ee_session(&unrelated_addr).unwrap().as_deref(),
            Some(existing_bob_sess.as_str())
        );

        srv.await.unwrap();
        alice_ws.stop();
        bob_ws.stop();
        let _ = ws_srv.await;
    }

    #[tokio::test]
    async fn control_handlers_543_to_580_update_db_and_emit_events() {
        let (_alice_db, bob_db, alice_svc, bob_svc, alice_ws, bob_ws) =
            setup_alice_and_bob("http://127.0.0.1:1");

        // Build a 543 init session payload encrypted from Alice to Bob
        let (alice_ik, alice_reg) = alice_svc.load_our_identity();
        let bob_addr_on_alice = E2eeService::session_identifier("222222", DEVICE_PC);
        let mut alice_rec = SessionRecord::from_json_str(
            &alice_svc.inner.db.get_e2ee_session(&bob_addr_on_alice).unwrap().unwrap(),
        )
        .unwrap();
        let (_, init_cipher, _) = encrypt_message_b64(
            &mut alice_rec,
            serde_json::json!({ "subDevice": [DEVICE_MOBILE] }).to_string().as_bytes(),
            &alice_ik,
            alice_reg,
        )
        .unwrap();

        // 543 -> enables thread, registers subDevice, returns init_session
        let item_543 = E2eeSessionControlItem {
            cmd: 543,
            uid_from: "111111".to_string(),
            uid_to: "222222".to_string(),
            device_id: DEVICE_PC,
            session_type: 1,
            data: serde_json::json!({ "data": init_cipher }),
            ..Default::default()
        };
        let u543 = bob_svc.handle_control_sessions(&[item_543]).await.unwrap();
        assert_eq!(u543.len(), 1);
        assert_eq!(u543[0].reason, "init_session");
        assert_eq!(u543[0].status, 1);
        assert!(bob_svc.is_thread_enabled("111111"));

        // 544 -> ack_init_session (success and failure)
        bob_svc.set_thread_enabled("111111", true).unwrap();
        let item_544 = E2eeSessionControlItem {
            cmd: 544,
            uid_from: "111111".to_string(),
            uid_to: "222222".to_string(),
            device_id: DEVICE_PC,
            session_type: 1,
            ..Default::default()
        };
        let u544 = bob_svc.handle_control_sessions(&[item_544]).await.unwrap();
        assert_eq!(u544[0].reason, "ack_init_session");
        assert!(!u544[0].waiting_ack);

        // 545 -> session_done clears waiting_ack
        bob_svc.set_thread_enabled("111111", true).unwrap();
        let item_545 = E2eeSessionControlItem {
            cmd: 545,
            uid_from: "111111".to_string(),
            uid_to: "222222".to_string(),
            device_id: DEVICE_PC,
            session_type: 1,
            data: serde_json::json!({ "err": 0 }),
            ..Default::default()
        };
        let u545 = bob_svc.handle_control_sessions(&[item_545]).await.unwrap();
        assert_eq!(u545[0].reason, "session_done");
        assert!(!bob_db.get_e2ee_metadata("111111").unwrap().unwrap().waiting_ack);

        // 547 -> peer key rotation
        let item_547 = E2eeSessionControlItem {
            cmd: 547,
            uid_from: "111111".to_string(),
            uid_to: "222222".to_string(),
            device_id: DEVICE_PC,
            delete_type: 0,
            ..Default::default()
        };
        let u547 = bob_svc.handle_control_sessions(&[item_547]).await.unwrap();
        assert_eq!(u547[0].reason, "peer_key_rotated");

        // 548 -> notify delete key disable
        let item_548 = E2eeSessionControlItem {
            cmd: 548,
            uid_from: "111111".to_string(),
            uid_to: "222222".to_string(),
            device_id: DEVICE_PC,
            delete_type: 1,
            ..Default::default()
        };
        let u548 = bob_svc.handle_control_sessions(&[item_548]).await.unwrap();
        assert_eq!(u548[0].status, -1);
        assert_eq!(u548[0].reason, "notify_delete_key");
        assert!(!bob_svc.is_thread_enabled("111111"));

        // 550 -> reinit enabled
        let item_550 = E2eeSessionControlItem {
            cmd: 550,
            uid_from: "111111".to_string(),
            uid_to: "222222".to_string(),
            device_id: DEVICE_PC,
            session_type: 1,
            data: serde_json::json!({ "rqdReinitAll": true }),
            ..Default::default()
        };
        let u550 = bob_svc.handle_control_sessions(&[item_550]).await.unwrap();
        assert_eq!(u550[0].status, 1);
        assert_eq!(u550[0].reason, "e2ee_session_reinit");
        assert!(bob_svc.is_thread_enabled("111111"));

        // 580 -> disable_e2ee
        let item_580 = E2eeSessionControlItem {
            cmd: 580,
            uid_from: "111111".to_string(),
            uid_to: "222222".to_string(),
            ts: 1_700_000_010_000,
            ..Default::default()
        };
        let u580 = bob_svc.handle_control_sessions(&[item_580]).await.unwrap();
        assert_eq!(u580[0].status, -1);
        assert_eq!(u580[0].reason, "disable_e2ee");
        assert!(!bob_svc.is_thread_enabled("111111"));

        alice_ws.stop();
        bob_ws.stop();
    }

    #[tokio::test]
    async fn delivered_seen_err_gating_undo_resolution_percent_decode_and_safe_placeholder() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let tmp_client = test_client_for_uid("222222", &base_url, DESKTOP_WIN_API_TYPE);
        let sk = tmp_client.secret_key().to_string();

        let srv = tokio::spawn(async move {
            // Expect 4 requests:
            // 1. Bob decrypt_incoming_items(551) -> ok_acks + failed_acks (2 requests)
            // 2. Bob send_seen_acks -> delivered(seen=1) + seen
            for req_idx in 0..4 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
                let params_val = extract_form_param(body, "params").unwrap();
                let decoded = decode_aes(&sk, &params_val).unwrap();
                let parsed: serde_json::Value = serde_json::from_str(&decoded).unwrap();
                let msg_infos: serde_json::Value =
                    serde_json::from_str(parsed["msgInfos"].as_str().unwrap()).unwrap();

                if req_idx == 0 {
                    // ok_acks from decrypt_incoming_items
                    assert_eq!(msg_infos["seen"], 0);
                    assert_eq!(msg_infos["data"][0]["fDI"], "2");
                    assert_eq!(msg_infos["data"][0]["rGmi"], "rg-90001");
                    assert_eq!(msg_infos["data"][0]["err"], 0);
                    assert_eq!(msg_infos["data"][0]["errC"], 0);
                } else if req_idx == 1 {
                    // failed_acks from decrypt_incoming_items
                    assert_eq!(msg_infos["seen"], 0);
                    assert_eq!(msg_infos["data"][0]["err"], -1);
                    assert_eq!(msg_infos["data"][0]["errC"], -1);
                    assert_eq!(msg_infos["data"][0]["fDI"], "2");
                } else if req_idx == 2 {
                    // send_seen_acks -> delivered(seen=1)
                    assert_eq!(msg_infos["seen"], 1);
                    assert_eq!(msg_infos["data"][0]["fDI"], "2");
                    assert_eq!(msg_infos["data"][0]["errC"], 0);
                } else {
                    // send_seen_acks -> seen returns err = -1 so DB must NOT mark SEEN
                    let resp = make_encrypted_ok_http_response(&sk, serde_json::json!({ "err": -1 }));
                    sock.write_all(resp.as_bytes()).await.unwrap();
                    continue;
                }

                let resp = make_encrypted_ok_http_response(&sk, serde_json::json!({ "err": 0 }));
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let (alice_db, bob_db, alice_svc, bob_svc, alice_ws, bob_ws) =
            setup_alice_and_bob(&base_url);

        // 1. Test percent-encoded filename & URL decoding preserving raw Base64 ?e2esession=
        let file_sess = "AbC+123/xyz==";
        let uploaded_file = UploadedFile {
            is_video: false,
            file_url: "https://cdn.zalo.me/files/B%C3%A1o%20c%C3%A1o+v1.pdf".to_string(),
            file_id: "f_10".to_string(),
            client_file_id: 2001,
            chunk_id: 1,
            checksum: "deadbeef".to_string(),
            total_size: 1024,
            file_name: "B%C3%A1o%20c%C3%A1o+v1.pdf".to_string(),
        };
        let file_lp = alice_svc
            .build_file_list_params(
                &[("222222".to_string(), DEVICE_PC)],
                &uploaded_file,
                Some(file_sess),
                0,
            )
            .unwrap();

        // 2. Test chat.undo target resolution (envelope IDs != target IDs)
        let (alice_ik, alice_reg) = alice_svc.load_our_identity();
        let addr_bob = E2eeService::session_identifier("222222", DEVICE_PC);
        let mut alice_rec = SessionRecord::from_json_str(
            &alice_db.get_e2ee_session(&addr_bob).unwrap().unwrap(),
        )
        .unwrap();
        let undo_payload = serde_json::json!({
            "globalMsgId": "90001",
            "cliMsgId": "2001",
            "deleteMsg": 1,
            "srcId": "111111",
            "destId": "222222"
        })
        .to_string();
        let (_, undo_cipher, _) =
            encrypt_message_b64(&mut alice_rec, undo_payload.as_bytes(), &alice_ik, alice_reg)
                .unwrap();

        // Seed target message in Bob's DB so mark_recalled can match it
        bob_db
            .upsert_message(&DbMessage {
                msg_id: "90001".to_string(),
                cli_msg_id: "2001".to_string(),
                thread_id: "111111".to_string(),
                thread_type: thread_type::USER,
                uid_from: "111111".to_string(),
                sender_name: "Alice".to_string(),
                msg_type: "share.file".to_string(),
                content_text: "old secret".to_string(),
                content_json: "{}".to_string(),
                ts: 1_700_000_000_000,
                ..Default::default()
            })
            .unwrap();

        let incoming = vec![
            serde_json::json!({
                "msgId": "90001",
                "realMsgId": "rg-90001",
                "cliMsgId": "2001",
                "msgType": "share.file",
                "uidFrom": "111111",
                "idTo": "222222",
                "dName": "Alice",
                "ts": 1_700_000_001_000i64,
                "content": {
                    "fileName": file_lp[0]["fileName"].clone(),
                    "fileUrl": file_lp[0]["fileUrl"].clone(),
                    "title": file_lp[0]["fileName"].clone(),
                },
                "paramsExt": { "platformType": DEVICE_PC },
            }),
            serde_json::json!({
                "msgId": "undo-env-999",
                "cliMsgId": "undo-cli-999",
                "msgType": "chat.undo",
                "uidFrom": "111111",
                "idTo": "222222",
                "dName": "Alice",
                "ts": 1_700_000_002_000i64,
                "content": undo_cipher,
                "paramsExt": { "platformType": DEVICE_PC },
            }),
            // Corrupt Signal wire -> must persist safe chat.e2ee placeholder without leaking wire/plaintext
            serde_json::json!({
                "msgId": "90003",
                "cliMsgId": "2003",
                "msgType": "webchat",
                "uidFrom": "111111",
                "idTo": "222222",
                "dName": "Alice",
                "ts": 1_700_000_003_000i64,
                "content": "NOT_VALID_SIGNAL_CIPHER_PLAINTEXT_LEAK_CHECK",
                "paramsExt": { "platformType": DEVICE_PC },
            }),
        ];

        let out = bob_svc.decrypt_incoming_items(551, &incoming).await;
        assert_eq!(out.len(), 3);

        // File message decoded cleanly and raw Base64 ?e2esession= intact
        let file_json: serde_json::Value = serde_json::from_str(&out[0].content_json).unwrap();
        assert_eq!(file_json["fileName"], "Báo cáo+v1.pdf");
        let restored_file_url = file_json["fileUrl"].as_str().unwrap();
        assert!(restored_file_url.starts_with("https://cdn.zalo.me/files/Báo cáo+v1.pdf?"));
        assert_eq!(
            extract_e2esession_params(restored_file_url),
            Some((file_sess.to_string(), 1))
        );

        // Undo matched exact target (90001 / 2001), not envelope (undo-env-999)
        assert!(out[1].is_recalled);
        assert_eq!(out[1].msg_id, "90001");
        assert_eq!(out[1].cli_msg_id, "2001");
        let db_msgs = bob_db
            .get_messages("111111", thread_type::USER, 20, None)
            .unwrap();
        let recalled_row = db_msgs.iter().find(|m| m.cli_msg_id == "2001").unwrap();
        assert!(recalled_row.is_recalled);

        // Failed item returned as safe chat.e2ee placeholder without leaking input string or premature DB write
        assert_eq!(out[2].msg_type, "chat.e2ee");
        assert_eq!(out[2].content_text, SAFE_E2EE_PLACEHOLDER_TEXT);
        assert!(!out[2].content_json.contains("PLAINTEXT_LEAK_CHECK"));
        let placeholder_extra: serde_json::Value = serde_json::from_str(&out[2].extra_json).unwrap();
        assert_eq!(placeholder_extra["decryptFailed"], true);
        assert!(db_msgs.iter().all(|m| m.cli_msg_id != "2003"));

        // 3. Test send_seen_acks err != 0 gating on DB state
        alice_db
            .upsert_message(&DbMessage {
                msg_id: "50001".to_string(),
                cli_msg_id: "c50001".to_string(),
                thread_id: "222222".to_string(),
                thread_type: thread_type::USER,
                uid_from: "111111".to_string(),
                sender_name: "Bạn".to_string(),
                msg_type: "webchat".to_string(),
                content_text: "hi".to_string(),
                content_json: "\"hi\"".to_string(),
                ts: 1_700_000_005_000,
                is_self: true,
                delivery_state: delivery_state::SENT,
                ..Default::default()
            })
            .unwrap();

        let seen_res = bob_svc
            .send_seen_acks(
                "111111",
                &[E2eeDeliveredItem {
                    cli_msg_id: "2001".to_string(),
                    global_msg_id: "90001".to_string(),
                    sender_id: "111111".to_string(),
                    dest_id: "222222".to_string(),
                    ..Default::default()
                }],
            )
            .await;
        assert!(seen_res.is_err());

        // 4. Test handle_delivery_acks err != 0 / errC != 0 does NOT mark DELIVERED, while err == 0 DOES
        alice_svc
            .handle_delivery_acks(
                553,
                false,
                &[serde_json::json!({
                    "cmi": "c50001",
                    "gmi": "50001",
                    "si": "111111",
                    "di": "222222",
                    "fDI": "2",
                    "rGmi": "50001",
                    "err": 0,
                    "errC": -1,
                    "seen": 1
                })],
            )
            .await
            .unwrap();
        let after_err = alice_db
            .get_messages("222222", thread_type::USER, 10, None)
            .unwrap();
        assert_eq!(after_err[0].delivery_state, delivery_state::SENT);

        alice_svc
            .handle_delivery_acks(
                553,
                false,
                &[serde_json::json!({
                    "cmi": "c50001",
                    "gmi": "50001",
                    "si": "111111",
                    "di": "222222",
                    "fDI": "2",
                    "rGmi": "50001",
                    "err": 0,
                    "errC": 0,
                    "seen": 1
                })],
            )
            .await
            .unwrap();
        let after_ok = alice_db
            .get_messages("222222", thread_type::USER, 10, None)
            .unwrap();
        assert_eq!(after_ok[0].delivery_state, delivery_state::SEEN);

        srv.await.unwrap();
        alice_ws.stop();
        bob_ws.stop();
    }

    async fn spawn_mock_ws_server(
        sk_ws: String,
        handler: impl Fn(u16, serde_json::Value) -> serde_json::Value + Send + Sync + 'static,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let ws_url = format!("ws://{ws_addr}");
        let handler = Arc::new(handler);
        let task = tokio::spawn(async move {
            let Ok((mut sock, _)) = ws_listener.accept().await else {
                return;
            };
            let mut raw = Vec::new();
            let mut tmp = [0u8; 2048];
            loop {
                let Ok(n) = sock.read(&mut tmp).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                raw.extend_from_slice(&tmp[..n]);
                if raw.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let req_text = String::from_utf8_lossy(&raw);
            let ws_key = req_text
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.trim().eq_ignore_ascii_case("sec-websocket-key").then(|| v.trim())
                })
                .unwrap();
            let accept = sha1_ws_accept(ws_key);
            let upgrade = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            sock.write_all(upgrade.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();

            let handshake = zalo_proto::ws::encode_ws_frame(
                1,
                1,
                1,
                &serde_json::json!({ "key": sk_ws }),
            )
            .unwrap();
            write_mock_ws_binary(&mut sock, &handshake).await;

            while let Some((opcode, payload)) = read_mock_ws_frame(&mut sock).await {
                if opcode == 0x8 {
                    break;
                }
                if payload.len() < 4 {
                    continue;
                }
                let cmd = u16::from_le_bytes([payload[1], payload[2]]);
                let req_json: serde_json::Value =
                    serde_json::from_slice(&payload[4..]).unwrap_or_default();
                let req_id = req_json["reqId"].as_str().unwrap_or("").to_string();
                let mut resp_inner = handler(cmd, req_json);
                if let Some(obj) = resp_inner.as_object_mut()
                    && !obj.contains_key("reqId")
                {
                    obj.insert("reqId".to_string(), serde_json::Value::String(req_id));
                }
                let frame = zalo_proto::ws::encode_ws_frame(
                    1,
                    cmd,
                    0,
                    &serde_json::json!({
                        "encrypt": 0,
                        "data": resp_inner.to_string()
                    }),
                )
                .unwrap();
                write_mock_ws_binary(&mut sock, &frame).await;
            }
        });
        (ws_url, task)
    }

    #[tokio::test]
    async fn concurrent_ratchet_locking_prevents_chain_corruption() {
        let (_alice_db, _bob_db, alice_svc, bob_svc, alice_ws, bob_ws) =
            setup_alice_and_bob("http://127.0.0.1:1");
        let (alice_ik, alice_reg) = alice_svc.load_our_identity();
        let addr_on_bob = E2eeService::session_identifier("111111", DEVICE_PC);

        let mut handles = Vec::new();
        for idx in 0..16usize {
            let svc = alice_svc.clone();
            let ik = alice_ik.clone();
            handles.push(tokio::task::spawn_blocking(move || {
                let msg = format!("msg-{idx}");
                let (_, cipher, _) =
                    svc.encrypt_for_target("222222", DEVICE_PC, msg.as_bytes(), &ik, alice_reg, 1000)
                        .unwrap();
                (msg, cipher)
            }));
        }

        let mut pairs = Vec::with_capacity(16);
        for h in handles {
            pairs.push(h.await.unwrap());
        }

        // Prime Bob's session with the first PreKeyWhisperMessage, then decrypt the rest concurrently out-of-order.
        let first = pairs.remove(0);
        let first_dec = bob_svc
            .decrypt_signal_payload_for_addr(&addr_on_bob, &first.1)
            .unwrap();
        assert_eq!(String::from_utf8(first_dec.plaintext).unwrap(), first.0);

        let mut dec_handles = Vec::new();
        for (expected, cipher) in pairs.into_iter().rev() {
            let svc = bob_svc.clone();
            let addr = addr_on_bob.clone();
            dec_handles.push(tokio::task::spawn_blocking(move || {
                let out = svc.decrypt_signal_payload_for_addr(&addr, &cipher).unwrap();
                assert_eq!(String::from_utf8(out.plaintext).unwrap(), expected);
            }));
        }
        for h in dec_handles {
            h.await.unwrap();
        }

        alice_ws.stop();
        bob_ws.stop();
    }

    #[tokio::test]
    async fn decrypt_content_object_normalizes_media_and_contact_fields_for_ui() {
        let (_alice_db, _bob_db, alice_svc, bob_svc, alice_ws, bob_ws) =
            setup_alice_and_bob("http://127.0.0.1:1");
        let (alice_ik, alice_reg) = alice_svc.load_our_identity();
        let addr = E2eeService::session_identifier("111111", DEVICE_PC);

        let enc = |s: &str| {
            alice_svc
                .encrypt_for_target("222222", DEVICE_PC, s.as_bytes(), &alice_ik, alice_reg, 1000)
                .unwrap()
                .1
        };

        let items = vec![
            // 1. Photo with normalUrl, hdUrl, thumbUrl (no href/thumb/params)
            serde_json::json!({
                "msgId": "m-photo",
                "cliMsgId": "c-photo",
                "msgType": "chat.photo",
                "uidFrom": "111111",
                "idTo": "222222",
                "ts": 1_700_000_001_000i64,
                "content": {
                    "normalUrl": enc("https://cdn.zalo.me/p/norm.jpg"),
                    "hdUrl": enc("https://cdn.zalo.me/p/hd.jpg"),
                    "thumbUrl": enc("https://cdn.zalo.me/p/thumb.jpg"),
                    "width": 1024,
                    "height": 768
                },
                "paramsExt": { "platformType": DEVICE_PC },
            }),
            // 2. File with fileName, fileUrl, extension, totalSize
            serde_json::json!({
                "msgId": "m-file",
                "cliMsgId": "c-file",
                "msgType": "share.file",
                "uidFrom": "111111",
                "idTo": "222222",
                "ts": 1_700_000_002_000i64,
                "content": {
                    "fileName": enc("Tai%20lieu.pdf"),
                    "fileUrl": enc("https://cdn.zalo.me/f/Tai%20lieu.pdf"),
                    "extension": "pdf",
                    "totalSize": 4096
                },
                "paramsExt": { "platformType": DEVICE_PC },
            }),
            // 3. Video with videoUrl, thumbUrl, title
            serde_json::json!({
                "msgId": "m-video",
                "cliMsgId": "c-video",
                "msgType": "chat.video.msg",
                "uidFrom": "111111",
                "idTo": "222222",
                "ts": 1_700_000_003_000i64,
                "content": {
                    "title": enc("clip.mp4"),
                    "videoUrl": enc("https://cdn.zalo.me/v/clip.mp4"),
                    "thumbUrl": enc("https://cdn.zalo.me/v/clip.jpg"),
                    "duration": 5000
                },
                "paramsExt": { "platformType": DEVICE_PC },
            }),
            // 4. Voice with voiceUrl, title
            serde_json::json!({
                "msgId": "m-voice",
                "cliMsgId": "c-voice",
                "msgType": "chat.voice",
                "uidFrom": "111111",
                "idTo": "222222",
                "ts": 1_700_000_004_000i64,
                "content": {
                    "title": enc("voice.m4a"),
                    "voiceUrl": enc("https://cdn.zalo.me/a/voice.m4a"),
                    "duration": 2500
                },
                "paramsExt": { "platformType": DEVICE_PC },
            }),
            // 5. Contact card with top-level contactId
            serde_json::json!({
                "msgId": "m-contact",
                "cliMsgId": "c-contact",
                "msgType": "chat.recommended",
                "uidFrom": "111111",
                "idTo": "222222",
                "ts": 1_700_000_005_000i64,
                "content": {
                    "action": "recommened.userinfo",
                    "contactId": "888888",
                    "title": enc("Tran Van B"),
                    "thumb": enc("https://cdn.zalo.me/avt/b.jpg")
                },
                "paramsExt": { "platformType": DEVICE_PC },
            }),
        ];

        // Ensure direct decrypt_content_object works cleanly as well
        let mut memo = HashMap::new();
        let direct_obj = bob_svc
            .decrypt_content_object(
                &addr,
                serde_json::json!({
                    "fileName": enc("Report.docx"),
                    "fileUrl": "https://cdn.zalo.me/f/Report.docx",
                    "extension": "docx",
                    "totalSize": 2048
                }),
                &mut memo,
            )
            .unwrap();
        assert_eq!(direct_obj["title"], "Report.docx");
        assert_eq!(direct_obj["href"], "https://cdn.zalo.me/f/Report.docx");

        let msgs = bob_svc.decrypt_incoming_items(551, &items).await;
        assert_eq!(msgs.len(), 5);

        let att_photo = crate::state::parse_message_attachment(&msgs[0]);
        assert_eq!(att_photo.kind, crate::state::AttachmentRenderKind::Image);
        assert_eq!(att_photo.url, "https://cdn.zalo.me/p/norm.jpg");
        assert_eq!(att_photo.thumb_url, "https://cdn.zalo.me/p/thumb.jpg");
        assert_eq!(att_photo.hd_url, "https://cdn.zalo.me/p/hd.jpg");

        let att_file = crate::state::parse_message_attachment(&msgs[1]);
        assert_eq!(att_file.kind, crate::state::AttachmentRenderKind::File);
        assert_eq!(att_file.title, "Tai lieu.pdf");
        assert_eq!(att_file.url, "https://cdn.zalo.me/f/Tai lieu.pdf");
        assert_eq!(att_file.file_ext, "pdf");
        assert_eq!(att_file.file_size, 4096);

        let att_video = crate::state::parse_message_attachment(&msgs[2]);
        assert_eq!(att_video.kind, crate::state::AttachmentRenderKind::Video);
        assert_eq!(att_video.url, "https://cdn.zalo.me/v/clip.mp4");
        assert_eq!(att_video.thumb_url, "https://cdn.zalo.me/v/clip.jpg");

        let att_voice = crate::state::parse_message_attachment(&msgs[3]);
        assert_eq!(att_voice.kind, crate::state::AttachmentRenderKind::Voice);
        assert_eq!(att_voice.url, "https://cdn.zalo.me/a/voice.m4a");

        let att_contact = crate::state::parse_message_attachment(&msgs[4]);
        assert_eq!(
            att_contact.kind,
            crate::state::AttachmentRenderKind::ContactCard
        );
        assert_eq!(att_contact.contact_uid, "888888");
        assert_eq!(att_contact.title, "Tran Van B");
        assert_eq!(att_contact.contact_avatar, "https://cdn.zalo.me/avt/b.jpg");

        alice_ws.stop();
        bob_ws.stop();
    }

    #[tokio::test]
    async fn register_fresh_bundle_rolls_back_when_ws_returns_error_code() {
        let db = ZaloDb::open_in_memory().unwrap();
        let client = test_client_for_uid("111111", "http://127.0.0.1:1", DESKTOP_WIN_API_TYPE);
        let sk = client.secret_key().to_string();

        let (ws_url, ws_srv) = spawn_mock_ws_server(sk, |cmd, _req| {
            if cmd == 540 {
                serde_json::json!({ "error_code": 500, "data": { "err": -1 } })
            } else {
                serde_json::json!({ "error_code": 0, "data": {} })
            }
        })
        .await;

        let ws = test_ws_handle_with_url(&client, &ws_url);
        let svc = E2eeService::new(db.clone(), client, ws.clone());
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let ik = derive_identity_key_pair("111111", DEVICE_PC);
        let res = svc.register_fresh_bundle(&ik, "111111.2").await;
        assert!(res.is_err());
        assert!(db.get_e2ee_identity("111111.2").unwrap().is_none());

        ws.stop();
        let _ = ws_srv.await;
    }

    #[tokio::test]
    async fn uid_from_zero_controls_non_fallback_cipher_and_batch_resilience() {
        let db = ZaloDb::open_in_memory().unwrap();
        let client = test_client_for_uid("111111", "http://127.0.0.1:1", DESKTOP_WIN_API_TYPE);
        let sk = client.secret_key().to_string();

        let acked_msg_ids = Arc::new(Mutex::new(Vec::<String>::new()));
        let acked_ref = Arc::clone(&acked_msg_ids);
        let (ws_url, ws_srv) = spawn_mock_ws_server(sk, move |cmd, req| {
            if cmd == 545
                && let Some(arr) = req["data"]["info"].as_array()
            {
                let mut guard = acked_ref.lock().unwrap();
                for entry in arr {
                    if let Some(mid) = entry["gid"].as_str() {
                        guard.push(mid.to_string());
                    }
                }
            }
            serde_json::json!({ "error_code": 0, "data": { "err": 0 } })
        })
        .await;

        let ws = test_ws_handle_with_url(&client, &ws_url);
        let svc = E2eeService::new(db.clone(), client, ws.clone());
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        // 1. extract_control_cipher must NOT fall back to arr.first() when our_device_id is missing
        let arr_data = serde_json::json!([
            { "deviceId": DEVICE_MOBILE, "data": "cipher-for-mobile" },
            { "deviceId": DEVICE_WEB, "data": "cipher-for-web" }
        ]);
        assert_eq!(extract_control_cipher(&arr_data, DEVICE_PC), None);
        assert_eq!(
            extract_control_cipher(&arr_data, DEVICE_WEB).as_deref(),
            Some("cipher-for-web")
        );

        // 2. Self-device session (111111_0.0) for uid_from == "0" controls (543, 544, 550)
        let pc_reg = 4200u32;
        let (pc_ik, pc_spk, pc_opk) =
            register_local_identity_and_prekeys(&db, "111111", DEVICE_PC, pc_reg);
        let pc_sig = decode_wire_b64(
            &db.get_e2ee_signed_prekey(pc_reg + 1)
                .unwrap()
                .unwrap()
                .signature_b64,
        )
        .unwrap();
        let mobile_ik = derive_identity_key_pair("111111", DEVICE_MOBILE);
        let mut mobile_sess = init_initiator_session(
            &mobile_ik,
            1001,
            &PreKeyBundleInput {
                registration_id: pc_reg,
                identity_key: pc_ik.pub_key.to_vec(),
                signed_pre_key_id: pc_reg + 1,
                signed_pre_key: pc_spk.pub_key.to_vec(),
                signed_pre_key_sig: pc_sig,
                pre_key_id: Some(pc_reg + 3),
                pre_key: Some(pc_opk.pub_key.to_vec()),
            },
        )
        .unwrap();
        let c543 = encrypt_message_b64(&mut mobile_sess, b"{}", &mobile_ik, 1001)
            .unwrap()
            .1;
        let c544 = encrypt_message_b64(&mut mobile_sess, b"{}", &mobile_ik, 1001)
            .unwrap()
            .1;
        let c550 = encrypt_message_b64(&mut mobile_sess, b"{}", &mobile_ik, 1001)
            .unwrap()
            .1;

        // Seed disabled peer "333333" to verify 548 preserves status == -1 and 550 applies status_opt
        svc.set_thread_disabled("333333", 1000, "").unwrap();
        db.upsert_e2ee_session("333333_2.2", "{\"old\":true}", 1000)
            .unwrap();

        let batch = vec![
            // Ignored item must still be pushed into ack_infos (to drain queue) without mutating 333333
            E2eeSessionControlItem {
                cmd: 580,
                msg_id: "ignored-msg".to_string(),
                uid_from: "333333".to_string(),
                ignore: true,
                ..Default::default()
            },
            // uid_from == "0" 543/544/550 must decrypt via 111111_0.0, not 222222_0.0
            E2eeSessionControlItem {
                cmd: 543,
                msg_id: "ctrl-543".to_string(),
                uid_from: "0".to_string(),
                uid_to: "222222".to_string(),
                device_id: DEVICE_MOBILE,
                session_type: 1,
                data: serde_json::json!([{ "deviceId": DEVICE_PC, "data": c543 }]),
                ..Default::default()
            },
            E2eeSessionControlItem {
                cmd: 544,
                msg_id: "ctrl-544".to_string(),
                uid_from: "0".to_string(),
                uid_to: "222222".to_string(),
                device_id: DEVICE_MOBILE,
                session_type: 1,
                data: serde_json::json!([{ "deviceId": DEVICE_PC, "data": c544 }]),
                ..Default::default()
            },
            // 548 with delete_type: 0 on disabled thread must preserve status == -1 and delete session
            E2eeSessionControlItem {
                cmd: 548,
                msg_id: "ctrl-548".to_string(),
                uid_from: "333333".to_string(),
                uid_to: "111111".to_string(),
                device_id: DEVICE_PC,
                delete_type: 0,
                ..Default::default()
            },
            // 550 with uid_from == "0" and status: 0 on existing metadata applies status_opt = 0
            E2eeSessionControlItem {
                cmd: 550,
                msg_id: "ctrl-550".to_string(),
                uid_from: "0".to_string(),
                uid_to: "444444".to_string(),
                device_id: DEVICE_MOBILE,
                session_type: 0,
                data: serde_json::json!({ "data": c550, "status": 0 }),
                ..Default::default()
            },
        ];

        // Pre-create metadata for 444444 with status == 1 so 550 tests updating existing row
        svc.set_thread_enabled("444444", false).unwrap();

        let updates = svc.handle_control_sessions(&batch).await.unwrap();
        assert!(db.get_e2ee_session("111111_0.0").unwrap().is_some());
        assert!(db.get_e2ee_session("222222_0.0").unwrap().is_none());
        assert!(db.get_e2ee_session("333333_2.2").unwrap().is_none());
        let u548 = updates.iter().find(|u| u.peer_uid == "333333").unwrap();
        assert_eq!(u548.status, -1);
        let u550 = updates.iter().find(|u| u.peer_uid == "444444").unwrap();
        assert_eq!(u550.status, 0);
        assert_eq!(db.get_e2ee_metadata("444444").unwrap().unwrap().status, 0);

        // 545 ack_infos must include ignored-msg (to drain server queue) and processed items
        let acked = acked_msg_ids.lock().unwrap().clone();
        assert!(acked.contains(&"ignored-msg".to_string()));
        assert!(acked.contains(&"ctrl-543".to_string()));
        assert!(acked.contains(&"ctrl-550".to_string()));

        ws.stop();
        let _ = ws_srv.await;
    }

    #[tokio::test]
    async fn upgrade_thread_waiting_ack_transition_disable_and_sync_reconcile() {
        let (alice_db, bob_db, _alice_svc, _bob_svc, old_alice_ws, bob_ws) =
            setup_alice_and_bob("http://127.0.0.1:1");
        old_alice_ws.stop();

        let client = test_client_for_uid("111111", "http://127.0.0.1:1", DESKTOP_WIN_API_TYPE);
        let sk = client.secret_key().to_string();
        let bob_id = bob_db.get_e2ee_identity("222222.2").unwrap().unwrap();
        let bob_spk = bob_db.get_e2ee_signed_prekey(bob_id.reg_id + 1).unwrap().unwrap();
        let bob_opk = bob_db.get_e2ee_prekey(bob_id.reg_id + 3).unwrap().unwrap();
        let bob_bundle_entry = serde_json::json!({
            "uid": "222222",
            "keys": [{
                "deviceId": DEVICE_PC,
                "preKey": {
                    "iKey": { "id": bob_id.reg_id, "key": bob_id.pub_key_b64 },
                    "signature": bob_spk.signature_b64,
                    "spKey": { "id": bob_spk.key_id, "key": bob_spk.pub_key_b64 },
                },
                "opKeys": [{ "id": bob_opk.key_id, "key": bob_opk.pub_key_b64 }]
            }]
        });

        let fail_list_sync = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let fail_flag = Arc::clone(&fail_list_sync);
        let (ws_url, ws_srv) = spawn_mock_ws_server(sk, move |cmd, _req| match cmd {
            541 => serde_json::json!({
                "error_code": 0,
                "data": { "keys": [bob_bundle_entry.clone()] }
            }),
            563 => {
                if fail_flag.load(std::sync::atomic::Ordering::Relaxed) {
                    serde_json::json!({ "error_code": 500, "data": {} })
                } else {
                    serde_json::json!({
                        "error_code": 0,
                        "data": { "uids": ["222222"], "hasMore": false }
                    })
                }
            }
            _ => serde_json::json!({ "error_code": 0, "data": { "err": 0 } }),
        })
        .await;

        let ws = test_ws_handle_with_url(&client, &ws_url);
        let svc = E2eeService::new(alice_db.clone(), client, ws.clone());
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        // 1. upgrade_thread starts with status = 0, waiting_ack = true
        svc.upgrade_thread("222222").await.unwrap();
        let meta_wait = alice_db.get_e2ee_metadata("222222").unwrap().unwrap();
        assert_eq!(meta_wait.status, 0);
        assert!(meta_wait.waiting_ack);
        assert!(!svc.is_thread_enabled("222222"));

        // 2. 545 confirms session -> transitions status = 1, waiting_ack = false
        let u545 = svc
            .handle_control_sessions(&[E2eeSessionControlItem {
                cmd: 545,
                uid_from: "222222".to_string(),
                uid_to: "111111".to_string(),
                session_type: 1,
                data: serde_json::json!({ "err": 0 }),
                ..Default::default()
            }])
            .await
            .unwrap();
        assert_eq!(u545[0].status, 1);
        assert!(!u545[0].waiting_ack);
        assert!(svc.is_thread_enabled("222222"));

        // 3. sync_e2ee_thread_list must NOT reconcile stale rows when list fetch fails
        svc.set_thread_enabled("999001", false).unwrap();
        let _ = svc.sync_e2ee_thread_list().await;
        assert!(svc.is_thread_enabled("999001"));

        // Once full active-list page sync completes, absent status==1 rows are reconciled to 0
        fail_list_sync.store(false, std::sync::atomic::Ordering::Relaxed);
        let _ = svc.sync_e2ee_thread_list().await;
        assert!(!svc.is_thread_enabled("999001"));
        assert_eq!(alice_db.get_e2ee_metadata("999001").unwrap().unwrap().status, 0);
        assert!(svc.is_thread_enabled("222222"));

        // 4. disable_thread deletes peer sessions from e2ee_session
        assert!(alice_db.get_e2ee_session("222222_2.2").unwrap().is_some());
        svc.disable_thread("222222").await.unwrap();
        assert!(alice_db.get_e2ee_session("222222_2.2").unwrap().is_none());
        assert!(!svc.is_thread_enabled("222222"));

        ws.stop();
        bob_ws.stop();
        let _ = ws_srv.await;
    }

    #[tokio::test]
    async fn send_builders_no_empty_url_phantom_ratchet_or_duplicate_cipher_and_multi_undo() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let tmp_client = test_client_for_uid("111111", &base_url, DESKTOP_WIN_API_TYPE);
        let sk = tmp_client.secret_key().to_string();
        let sk_srv = sk.clone();

        let srv = tokio::spawn(async move {
            for idx in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let first_line = req.lines().next().unwrap_or("");
                assert!(first_line.starts_with("POST /api/e2ee/pc/message/multi_undo"));
                let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
                let params_val = extract_form_param(body, "params").unwrap();
                let decoded = decode_aes(&sk_srv, &params_val).unwrap();
                let parsed: serde_json::Value = serde_json::from_str(&decoded).unwrap();
                assert_eq!(parsed["toid"], "222222");
                assert_eq!(parsed["msgs"].as_array().unwrap().len(), 2);
                let resp = if idx == 0 {
                    make_encrypted_ok_http_response(&sk_srv, serde_json::json!({ "err": 0 }))
                } else {
                    make_encrypted_ok_http_response(&sk_srv, serde_json::json!({ "err": -1 }))
                };
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let (alice_db, _bob_db, alice_svc, bob_svc, alice_ws, bob_ws) =
            setup_alice_and_bob(&base_url);
        let (alice_ik, alice_reg) = alice_svc.load_our_identity();

        // 1. Empty URL in encrypt_url_session_for_target must not advance ratchet counter
        let before_raw = alice_db
            .get_e2ee_session(&E2eeService::session_identifier("222222", DEVICE_PC))
            .unwrap()
            .unwrap();
        let (empty_url, _, reg0) = alice_svc
            .encrypt_url_session_for_target(
                "   ",
                Some("mediaKey=="),
                "222222",
                DEVICE_PC,
                &alice_ik,
                alice_reg,
                1000,
            )
            .unwrap();
        assert_eq!(empty_url, "");
        assert_eq!(reg0, 0);
        assert_eq!(
            alice_db
                .get_e2ee_session(&E2eeService::session_identifier("222222", DEVICE_PC))
                .unwrap()
                .unwrap(),
            before_raw
        );

        // 2. encrypt_json_fields_for_target with no encryptable fields must not advance ratchet
        let (_, _, reg_none) = alice_svc
            .encrypt_json_fields_for_target(
                serde_json::json!({ "count": 42 }),
                "222222",
                DEVICE_PC,
                &alice_ik,
                alice_reg,
                1000,
            )
            .unwrap();
        assert_eq!(reg_none, 0);
        assert_eq!(
            alice_db
                .get_e2ee_session(&E2eeService::session_identifier("222222", DEVICE_PC))
                .unwrap()
                .unwrap(),
            before_raw
        );

        // 3. build_video_list_params must NOT fall back thumb_e2esession_b64 to e2esession_b64
        let video_lp = alice_svc
            .build_video_list_params(
                &[("222222".to_string(), DEVICE_PC)],
                "https://cdn.zalo.me/v.mp4",
                "https://cdn.zalo.me/t.jpg",
                "clip.mp4",
                640,
                480,
                1000,
                1024,
                Some("vidKeyB64=="),
                None,
                0,
            )
            .unwrap();
        assert!(extract_e2esession_params(video_lp[0]["thumbUrl"].as_str().unwrap()).is_none());
        assert!(video_lp[0].get("href").is_none());
        assert!(video_lp[0].get("thumb").is_none());

        // 4. Reply / forward / voice / photo must not duplicate identical ciphertext across alias keys
        let reply_lp = alice_svc
            .build_reply_list_params(
                &[("222222".to_string(), DEVICE_PC)],
                "hi",
                &SendMessageQuote {
                    content: serde_json::json!("orig"),
                    msg_type: "webchat".to_string(),
                    property_ext: None,
                    uid_from: "222222".to_string(),
                    msg_id: "m1".to_string(),
                    cli_msg_id: "c1".to_string(),
                    ts: 1000,
                    ttl: 0,
                },
                0,
            )
            .unwrap();
        assert!(reply_lp[0].get("msg").is_none());

        // 5. Self-echo & is_self ACK suppression + failed fDI == our_device_id
        let incoming_self = vec![
            // Exact self-echo (uidFrom == my_uid, platformType == our_device_id) -> skipped
            serde_json::json!({
                "msgId": "echo-1",
                "cliMsgId": "echo-c1",
                "msgType": "webchat",
                "uidFrom": "222222",
                "idTo": "111111",
                "content": "BAD_CIPHER_WOULD_FAIL",
                "paramsExt": { "platformType": DEVICE_PC }
            }),
            // From own mobile device (uidFrom == "0", platformType == 0) -> placeholder, NO acks sent
            serde_json::json!({
                "msgId": "mob-1",
                "cliMsgId": "mob-c1",
                "msgType": "webchat",
                "uidFrom": "0",
                "idTo": "111111",
                "content": "NOT_SIGNAL",
                "paramsExt": { "platformType": DEVICE_MOBILE }
            }),
        ];
        // Note: no HTTP calls are accepted on listener here, so if bob_svc tried to send ACKs it would hit :1 or fail;
        // verify returned items exclude echo-1 and include mob-1 as is_self placeholder.
        let dec_self = bob_svc.decrypt_incoming_items(551, &incoming_self).await;
        assert_eq!(dec_self.len(), 1);
        assert_eq!(dec_self[0].msg_id, "mob-1");
        assert!(dec_self[0].is_self);

        // 6. multi_undo_messages success and error gating
        let undo_targets = vec![
            UndoTarget {
                cli_msg_id: "c1".to_string(),
                cli_msg_id_undo: "cu1".to_string(),
                global_msg_id: "g1".to_string(),
            },
            UndoTarget {
                cli_msg_id: "c2".to_string(),
                cli_msg_id_undo: "cu2".to_string(),
                global_msg_id: "g2".to_string(),
            },
        ];
        let ok_res = alice_svc
            .multi_undo_messages("222222", &undo_targets)
            .await
            .unwrap();
        assert_eq!(ok_res["err"], 0);
        let err_res = alice_svc
            .multi_undo_messages("222222", &undo_targets)
            .await;
        assert!(err_res.is_err());

        srv.await.unwrap();
        alice_ws.stop();
        bob_ws.stop();
    }

    #[tokio::test]
    async fn send_seen_acks_keeps_self_delivery_state_and_failed_decrypt_uses_our_fdi() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let tmp_client = test_client_for_uid("222222", &base_url, DESKTOP_WIN_API_TYPE);
        let sk = tmp_client.secret_key().to_string();

        let srv = tokio::spawn(async move {
            // 1. failed_acks from decrypt_incoming_items (sender was DEVICE_MOBILE=0, our_device_id=2)
            // 2. send_seen_acks -> delivered(seen=1)
            // 3. send_seen_acks -> seen
            for idx in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
                let params_val = extract_form_param(body, "params").unwrap();
                let decoded = decode_aes(&sk, &params_val).unwrap();
                let parsed: serde_json::Value = serde_json::from_str(&decoded).unwrap();
                let msg_infos: serde_json::Value =
                    serde_json::from_str(parsed["msgInfos"].as_str().unwrap()).unwrap();
                if idx == 0 {
                    assert_eq!(msg_infos["data"][0]["err"], -1);
                    assert_eq!(msg_infos["data"][0]["fDI"], "2");
                }
                let resp = make_encrypted_ok_http_response(&sk, serde_json::json!({ "err": 0 }));
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let (_alice_db, bob_db, _alice_svc, bob_svc, alice_ws, bob_ws) =
            setup_alice_and_bob(&base_url);

        // Seed OUR outgoing message (is_self = true, delivery_state = SENT) in Bob's DB for thread 111111
        bob_db
            .upsert_message(&DbMessage {
                msg_id: "70001".to_string(),
                cli_msg_id: "c70001".to_string(),
                thread_id: "111111".to_string(),
                thread_type: thread_type::USER,
                uid_from: "222222".to_string(),
                sender_name: "Bạn".to_string(),
                msg_type: "webchat".to_string(),
                content_text: "our outgoing".to_string(),
                content_json: "\"our outgoing\"".to_string(),
                ts: 1_700_000_000_000,
                is_self: true,
                delivery_state: delivery_state::SENT,
                ..Default::default()
            })
            .unwrap();

        // Peer's incoming message from Mobile (platformType = 0) fails decryption on our PC (device_id = 2)
        let failed_items = vec![serde_json::json!({
            "msgId": "80001",
            "cliMsgId": "c80001",
            "msgType": "webchat",
            "uidFrom": "111111",
            "idTo": "222222",
            "ts": 1_700_000_005_000i64,
            "content": "CORRUPT_CIPHER",
            "paramsExt": { "platformType": DEVICE_MOBILE }
        })];
        let _ = bob_svc.decrypt_incoming_items(551, &failed_items).await;

        // Acking peer's incoming message as seen must NOT mark our outgoing message 70001 as SEEN
        bob_svc
            .send_seen_acks(
                "111111",
                &[E2eeDeliveredItem {
                    cli_msg_id: "c80001".to_string(),
                    global_msg_id: "80001".to_string(),
                    sender_id: "111111".to_string(),
                    dest_id: "222222".to_string(),
                    ..Default::default()
                }],
            )
            .await
            .unwrap();

        let msgs = bob_db
            .get_messages("111111", thread_type::USER, 20, None)
            .unwrap();
        let our_msg = msgs.iter().find(|m| m.msg_id == "70001").unwrap();
        assert_eq!(our_msg.delivery_state, delivery_state::SENT);

        srv.await.unwrap();
        alice_ws.stop();
        bob_ws.stop();
    }

    #[tokio::test]
    async fn collect_fanout_targets_rejects_peer_with_no_sessions_even_with_own_subdevice() {
        let db = ZaloDb::open_in_memory().unwrap();
        let client = test_client_for_uid("111111", "http://127.0.0.1:1", DESKTOP_WIN_API_TYPE);
        let ws = test_ws_handle(&client);
        let svc = E2eeService::new(db.clone(), client, ws.clone());

        let pc_reg = 3100u32;
        let _ = register_local_identity_and_prekeys(&db, "111111", DEVICE_PC, pc_reg);
        let (mobile_ik, mobile_spk, mobile_opk) = (
            derive_identity_key_pair("111111", DEVICE_MOBILE),
            generate_random_key_pair(),
            generate_random_key_pair(),
        );
        let mobile_sig =
            xeddsa_sign(&mobile_ik.priv_key, &mobile_spk.pub_key, &random_bytes_64()).to_vec();
        let (our_ik, our_reg) = svc.load_our_identity();
        let own_mobile_sess = init_initiator_session(
            &our_ik,
            our_reg,
            &PreKeyBundleInput {
                registration_id: 2100,
                identity_key: mobile_ik.pub_key.to_vec(),
                signed_pre_key_id: 2101,
                signed_pre_key: mobile_spk.pub_key.to_vec(),
                signed_pre_key_sig: mobile_sig,
                pre_key_id: Some(2103),
                pre_key: Some(mobile_opk.pub_key.to_vec()),
            },
        )
        .unwrap();
        db.upsert_e2ee_session(
            &E2eeService::session_identifier("111111", DEVICE_MOBILE),
            &own_mobile_sess.to_json_string().unwrap(),
            1000,
        )
        .unwrap();

        let err = svc.collect_fanout_targets("222222").await.unwrap_err();
        assert!(err.to_string().contains("222222"));

        let send_err = svc.send_text("222222", "hello", 0, None).await.unwrap_err();
        assert!(send_err.to_string().contains("222222"));

        ws.stop();
    }

    #[tokio::test]
    async fn upgrade_thread_and_disable_thread_preserve_local_state_on_ws_error() {
        let (alice_db, bob_db, _alice_svc, _bob_svc, old_alice_ws, bob_ws) =
            setup_alice_and_bob("http://127.0.0.1:1");
        old_alice_ws.stop();

        let client = test_client_for_uid("111111", "http://127.0.0.1:1", DESKTOP_WIN_API_TYPE);
        let sk = client.secret_key().to_string();
        let (ws_url, ws_srv) = spawn_mock_ws_server(sk, |cmd, _req| match cmd {
            543 => serde_json::json!({ "error_code": 500, "data": { "err": -1 } }),
            580 => serde_json::json!({ "error_code": 500, "data": { "err": -2 } }),
            _ => serde_json::json!({ "error_code": 0, "data": { "err": 0 } }),
        })
        .await;

        let ws = test_ws_handle_with_url(&client, &ws_url);
        let svc = E2eeService::new(alice_db.clone(), client, ws.clone());
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        assert!(svc.upgrade_thread("222222").await.is_err());
        assert!(alice_db.get_e2ee_metadata("222222").unwrap().is_none());

        svc.set_thread_enabled("222222", false).unwrap();
        assert!(alice_db.get_e2ee_session("222222_2.2").unwrap().is_some());
        assert!(svc.disable_thread("222222").await.is_err());
        assert!(alice_db.get_e2ee_session("222222_2.2").unwrap().is_some());
        assert!(svc.is_thread_enabled("222222"));

        drop(bob_db);
        ws.stop();
        bob_ws.stop();
        let _ = ws_srv.await;
    }

    #[tokio::test]
    async fn handle_control_sessions_does_not_ack_failed_control_items() {
        let db = ZaloDb::open_in_memory().unwrap();
        let client = test_client_for_uid("111111", "http://127.0.0.1:1", DESKTOP_WIN_API_TYPE);
        let sk = client.secret_key().to_string();
        let _ = register_local_identity_and_prekeys(&db, "111111", DEVICE_PC, 3100);

        let acked_msg_ids = Arc::new(Mutex::new(Vec::<String>::new()));
        let acked_ref = Arc::clone(&acked_msg_ids);
        let (ws_url, ws_srv) = spawn_mock_ws_server(sk, move |cmd, req| match cmd {
            540 => serde_json::json!({ "error_code": 500, "data": { "err": -1 } }),
            545 => {
                if let Some(arr) = req["data"]["info"].as_array() {
                    let mut guard = acked_ref.lock().unwrap();
                    for entry in arr {
                        if let Some(mid) = entry["gid"].as_str() {
                            guard.push(mid.to_string());
                        }
                    }
                }
                serde_json::json!({ "error_code": 0, "data": { "err": 0 } })
            }
            _ => serde_json::json!({ "error_code": 0, "data": { "err": 0 } }),
        })
        .await;

        let ws = test_ws_handle_with_url(&client, &ws_url);
        let svc = E2eeService::new(db.clone(), client, ws.clone());
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let batch = vec![
            E2eeSessionControlItem {
                cmd: 549,
                msg_id: "fail-549".to_string(),
                uid_from: "0".to_string(),
                uid_to: "111111".to_string(),
                session_type: 2,
                ..Default::default()
            },
            E2eeSessionControlItem {
                cmd: 580,
                msg_id: "ok-580".to_string(),
                uid_from: "222222".to_string(),
                uid_to: "111111".to_string(),
                ts: 1_700_000_000_000,
                ..Default::default()
            },
        ];

        let updates = svc.handle_control_sessions(&batch).await.unwrap();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].peer_uid, "222222");
        assert_eq!(updates[0].status, -1);

        let acked = acked_msg_ids.lock().unwrap().clone();
        assert!(!acked.contains(&"fail-549".to_string()));
        assert!(acked.contains(&"ok-580".to_string()));

        ws.stop();
        let _ = ws_srv.await;
    }

    #[tokio::test]
    async fn sync_advertised_offline_queues_filters_platform_preserves_sub_cmd_and_orders() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let sent_cmds: Arc<Mutex<Vec<(u16, u8)>>> = Arc::new(Mutex::new(Vec::new()));
        let sent_srv = Arc::clone(&sent_cmds);

        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req_buf = [0u8; 4096];
            let n = sock.read(&mut req_buf).await.unwrap();
            let req = String::from_utf8_lossy(&req_buf[..n]).to_string();
            let ws_key = req
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("sec-websocket-key")
                        .then(|| v.trim().to_string())
                })
                .unwrap();
            let accept = sha1_ws_accept(&ws_key);
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();

            let key_frame =
                zalo_proto::ws::encode_ws_frame(1, 1, 1, &serde_json::json!({ "key": "k" }))
                    .unwrap();
            write_mock_ws_binary(&mut sock, &key_frame).await;

            loop {
                let Some((opcode, payload)) = read_mock_ws_frame(&mut sock).await else {
                    break;
                };
                if opcode == 0x8 {
                    break;
                }
                if opcode == 0x2 && payload.len() >= 4 {
                    let cmd = u16::from_le_bytes([payload[1], payload[2]]);
                    let sub_cmd = payload[3];
                    if cmd != 2 {
                        sent_srv.lock().unwrap().push((cmd, sub_cmd));
                    }
                    if sent_srv.lock().unwrap().len() >= 4 {
                        break;
                    }
                }
            }
        });

        let db = ZaloDb::open_in_memory().unwrap();
        let web_client = test_client_for_uid("999999", "http://127.0.0.1:1", DEFAULT_API_TYPE);
        let ws = test_ws_handle_with_url(&web_client, &format!("ws://{addr}/ws"));
        let svc = E2eeService::new(db, web_client, ws.clone());

        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let count = svc
            .sync_advertised_offline_queues(&[
                (518, 0),
                (513, 1),
                (517, 1),
                (516, 1),
                (715, 0),
                (515, 1),
                (517, 1),
            ])
            .unwrap();
        assert_eq!(count, 4);

        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), srv).await;
        ws.stop();

        let recorded = sent_cmds.lock().unwrap().clone();
        assert_eq!(recorded, vec![(517, 1), (515, 1), (715, 0), (518, 0)]);
    }

    fn test_group_client_for_uid(uid: &str, base_url: &str, api_type: u32) -> ZaloClient {
        let secret_key = encode_wire_b64(&[7u8; 16]);
        let mut server_info = ServerInfo::default();
        server_info.settings.features.sharefile.chunk_size_file = 524_288;
        let session = ZaloSession {
            uid: uid.to_string(),
            imei: format!("imei-{uid}"),
            secret_key,
            user_agent: "ZaloTest/1.0".to_string(),
            language: "vi".to_string(),
            api_version: ApiVersionInfo {
                api_type,
                api_version: 697,
            },
            computer_name: "TEST-PC".to_string(),
            cookies: Vec::new(),
            login_info: LoginInfo {
                zpw_service_map_v3: zalo_proto::models::ZpwServiceMap {
                    chat_e2e: vec![base_url.to_string()],
                    group: vec![base_url.to_string()],
                    group_e2e: vec![base_url.to_string()],
                    file: vec![base_url.to_string()],
                    ..Default::default()
                },
                ..Default::default()
            },
            server_info,
            zpw_chts_new: Vec::new(),
            zpw_ctrs_new: Vec::new(),
        };
        ZaloClient::from_session(session).unwrap()
    }

    #[tokio::test]
    async fn group_e2ee_setup_561_multi_message_out_of_order_rotation_and_downgrade_582() {
        let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_addr = http_listener.local_addr().unwrap();
        let base_url = format!("http://{http_addr}");

        let alice_db = ZaloDb::open_in_memory().unwrap();
        let bob_db = ZaloDb::open_in_memory().unwrap();
        let alice_client = test_group_client_for_uid("111111", &base_url, DESKTOP_WIN_API_TYPE);
        let bob_client = test_group_client_for_uid("222222", &base_url, DESKTOP_WIN_API_TYPE);
        let sk = alice_client.secret_key().to_string();

        let captured_561: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_561_srv = Arc::clone(&captured_561);
        let captured_582: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_582_srv = Arc::clone(&captured_582);

        let (alice_ws_url, alice_ws_srv) = spawn_mock_ws_server("ws_sk".to_string(), move |cmd, req| {
            let inner = req.get("data").cloned().unwrap_or(serde_json::Value::Null);
            match cmd {
                562 => serde_json::json!({
                    "error_code": 0,
                    "data": {
                        "err": 0,
                        "compatible": [{ "uid": "222222", "deviceId": DEVICE_PC }],
                        "incompatible": []
                    }
                }),
                561 => {
                    captured_561_srv.lock().unwrap().push(inner);
                    serde_json::json!({ "error_code": 0, "data": { "err": 0 } })
                }
                582 => {
                    captured_582_srv.lock().unwrap().push(inner);
                    serde_json::json!({ "error_code": 0, "data": { "err": 0 } })
                }
                _ => serde_json::json!({ "error_code": 0, "data": { "err": 0 } }),
            }
        })
        .await;

        let (bob_ws_url, bob_ws_srv) = spawn_mock_ws_server("ws_sk_bob".to_string(), |_, _| {
            serde_json::json!({ "error_code": 0, "data": { "err": 0 } })
        })
        .await;

        let alice_ws = test_ws_handle_with_url(&alice_client, &alice_ws_url);
        let bob_ws = test_ws_handle_with_url(&bob_client, &bob_ws_url);
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;

        let alice_reg = 3100u32;
        let (alice_ik, alice_spk, alice_opk) =
            register_local_identity_and_prekeys(&alice_db, "111111", DEVICE_PC, alice_reg);
        let alice_sig = decode_wire_b64(
            &alice_db
                .get_e2ee_signed_prekey(alice_reg + 1)
                .unwrap()
                .unwrap()
                .signature_b64,
        )
        .unwrap();

        let bob_reg = 5100u32;
        let (bob_ik, bob_spk, bob_opk) =
            register_local_identity_and_prekeys(&bob_db, "222222", DEVICE_PC, bob_reg);
        let bob_sig = decode_wire_b64(
            &bob_db
                .get_e2ee_signed_prekey(bob_reg + 1)
                .unwrap()
                .unwrap()
                .signature_b64,
        )
        .unwrap();

        let alice_to_bob = init_initiator_session(
            &alice_ik,
            alice_reg,
            &PreKeyBundleInput {
                registration_id: bob_reg,
                identity_key: bob_ik.pub_key.to_vec(),
                signed_pre_key_id: bob_reg + 1,
                signed_pre_key: bob_spk.pub_key.to_vec(),
                signed_pre_key_sig: bob_sig,
                pre_key_id: Some(bob_reg + 3),
                pre_key: Some(bob_opk.pub_key.to_vec()),
            },
        )
        .unwrap();
        alice_db
            .upsert_e2ee_session(
                &E2eeService::session_identifier("222222", DEVICE_PC),
                &alice_to_bob.to_json_string().unwrap(),
                1000,
            )
            .unwrap();

        let bob_to_alice = init_initiator_session(
            &bob_ik,
            bob_reg,
            &PreKeyBundleInput {
                registration_id: alice_reg,
                identity_key: alice_ik.pub_key.to_vec(),
                signed_pre_key_id: alice_reg + 1,
                signed_pre_key: alice_spk.pub_key.to_vec(),
                signed_pre_key_sig: alice_sig,
                pre_key_id: Some(alice_reg + 3),
                pre_key: Some(alice_opk.pub_key.to_vec()),
            },
        )
        .unwrap();
        bob_db
            .upsert_e2ee_session(
                &E2eeService::session_identifier("111111", DEVICE_PC),
                &bob_to_alice.to_json_string().unwrap(),
                1000,
            )
            .unwrap();

        let alice_svc = E2eeService::new(alice_db.clone(), alice_client, alice_ws.clone());
        let bob_svc = E2eeService::new(bob_db.clone(), bob_client, bob_ws.clone());

        let sent_group_payloads: Arc<Mutex<Vec<(String, serde_json::Value)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let sent_payloads_srv = Arc::clone(&sent_group_payloads);
        let delivered_calls: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let delivered_srv = Arc::clone(&delivered_calls);
        let sk_http = sk.clone();

        let http_task = tokio::spawn(async move {
            for seq in 1..=6usize {
                let Ok((mut sock, _)) = http_listener.accept().await else {
                    break;
                };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut expected_total = None;
                loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let hdrs = String::from_utf8_lossy(&buf[..pos]);
                        let clen = hdrs
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.trim().eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        expected_total = Some(pos + 4 + clen);
                    }
                    if let Some(total) = expected_total
                        && buf.len() >= total
                    {
                        break;
                    }
                }
                let raw = String::from_utf8_lossy(&buf).to_string();
                let first_line = raw.lines().next().unwrap_or("");
                let path = first_line.split_whitespace().nth(1).unwrap_or("");
                let req_body = raw.split("\r\n\r\n").nth(1).unwrap_or("");

                if let Some(enc_params) = extract_form_param(req_body, "params") {
                    let dec = decode_aes(&sk_http, &enc_params).unwrap();
                    let parsed: serde_json::Value = serde_json::from_str(&dec).unwrap();
                    if path.contains("/api/e2ee/pc/t/group/delivered") {
                        delivered_srv.lock().unwrap().push(parsed);
                    } else {
                        sent_payloads_srv
                            .lock()
                            .unwrap()
                            .push((path.to_string(), parsed));
                    }
                }

                let body = serde_json::json!({
                    "msgId": format!("gmsg-{seq}"),
                    "clientId": format!("{}", 8000 + seq),
                    "err": 0
                });
                let resp = make_encrypted_ok_http_response(&sk_http, body);
                sock.write_all(resp.as_bytes()).await.unwrap();
                sock.flush().await.unwrap();
            }
        });

        // Member bounds check: 0 and 11 members must fail
        assert!(alice_svc.upgrade_group("g9001", &[]).await.is_err());
        let eleven: Vec<String> = (1..=11).map(|i| format!("u{i}")).collect();
        assert!(alice_svc.upgrade_group("g9001", &eleven).await.is_err());

        // 1. Alice upgrades group 9001
        let upgrade_upd = alice_svc
            .upgrade_group("g9001", &["111111".to_string(), "222222".to_string()])
            .await
            .unwrap();
        assert!(upgrade_upd.is_group);
        assert_eq!(upgrade_upd.peer_uid, "9001");
        assert_eq!(upgrade_upd.status, 1);
        assert!(alice_svc.is_group_e2ee_enabled("9001"));
        assert_eq!(alice_svc.enabled_group_ids(), vec!["9001".to_string()]);
        assert!(alice_svc.waiting_group_ids().is_empty());

        let init_561_req = captured_561.lock().unwrap()[0].clone();
        let init_cipher = init_561_req["data"][0]["data"].as_str().unwrap().to_string();

        // 2. Bob receives 561 INIT_SESSION_GROUP and initializes SenderKey for Alice
        let ctrl_561 = E2eeSessionControlItem {
            cmd: 561,
            msg_id: "ctrl-561-1".to_string(),
            uid_from: "111111".to_string(),
            uid_to: "222222".to_string(),
            device_id: DEVICE_PC,
            session_type: GROUP_INIT_CREATE,
            t_id: "9001".to_string(),
            thread_id: "9001".to_string(),
            ts: 1_700_000_001_000,
            data: serde_json::json!({ "data": [{ "deviceId": DEVICE_PC, "data": init_cipher }] }),
            ..Default::default()
        };
        let u561 = bob_svc.handle_control_sessions(&[ctrl_561]).await.unwrap();
        assert_eq!(u561.len(), 1);
        assert!(u561[0].is_group);
        assert_eq!(u561[0].peer_uid, "9001");
        assert_eq!(u561[0].reason, "init_session_group");
        assert!(bob_svc.is_group_e2ee_enabled("9001"));
        assert!(
            bob_db
                .load_e2ee_sender_key_for_device("9001", "111111", DEVICE_PC, false)
                .unwrap()
                .is_some()
        );

        // 3. Alice sends 3 group messages (2 text + 1 photo with linear encrypted media)
        let photo_plain = b"group-photo-bytes-123";
        let (photo_cipher, photo_sess_b64) =
            E2eeService::encrypt_media_linear(photo_plain).unwrap();
        let o1 = alice_svc
            .send_group_text("9001", "group msg 1", 0, Some(8001))
            .await
            .unwrap();
        let o2 = alice_svc
            .send_group_text("9001", "group msg 2", 0, Some(8002))
            .await
            .unwrap();
        let o3 = alice_svc
            .send_group_photo(
                "9001",
                &UploadedImage {
                    normal_url: "https://cdn.example/g_norm.jpg".to_string(),
                    hd_url: "https://cdn.example/g_hd.jpg".to_string(),
                    thumb_url: "https://cdn.example/g_thumb.jpg".to_string(),
                    width: 800,
                    height: 600,
                    total_size: photo_cipher.len() as u64,
                    hd_size: photo_cipher.len() as u64,
                    client_file_id: 8003,
                    chunk_id: 1,
                    photo_id: "gp1".to_string(),
                },
                "group photo caption",
                Some(&photo_sess_b64),
                0,
                Some(8003),
            )
            .await
            .unwrap();
        assert_eq!(o1.msg_id, "gmsg-1");
        assert_eq!(o2.msg_id, "gmsg-2");
        assert_eq!(o3.msg_id, "gmsg-3");

        let payloads = sent_group_payloads.lock().unwrap().clone();
        assert_eq!(payloads.len(), 3);
        let item1 = serde_json::json!({
            "grid": "9001",
            "uidFrom": "111111",
            "msgId": "gmsg-1",
            "cliMsgId": "8001",
            "msgType": "webchat",
            "content": payloads[0].1["message"],
            "ts": 1_700_000_002_000i64,
            "paramsExt": { "platformType": DEVICE_PC },
        });
        let item2 = serde_json::json!({
            "grid": "9001",
            "uidFrom": "111111",
            "msgId": "gmsg-2",
            "cliMsgId": "8002",
            "msgType": "webchat",
            "content": payloads[1].1["message"],
            "ts": 1_700_000_003_000i64,
            "paramsExt": { "platformType": DEVICE_PC },
        });
        let item3 = serde_json::json!({
            "grid": "9001",
            "uidFrom": "111111",
            "msgId": "gmsg-3",
            "cliMsgId": "8003",
            "msgType": "chat.photo",
            "content": {
                "normalUrl": payloads[2].1["normalUrl"],
                "hdUrl": payloads[2].1["hdUrl"],
                "thumbUrl": payloads[2].1["thumbUrl"],
                "desc": payloads[2].1["desc"],
            },
            "ts": 1_700_000_004_000i64,
            "paramsExt": { "platformType": DEVICE_PC },
        });

        // 4. Bob decrypts OUT-OF-ORDER: [item3 (photo), item1, item2]
        let dec_ooo = bob_svc
            .decrypt_incoming_group_items(552, &[item3, item1, item2.clone()], false)
            .await;
        assert_eq!(dec_ooo.len(), 3);
        assert_eq!(dec_ooo[0].thread_type, thread_type::GROUP);
        assert_eq!(dec_ooo[0].thread_id, "9001");
        let photo_json: serde_json::Value =
            serde_json::from_str(&dec_ooo[0].content_json).unwrap();
        assert_eq!(photo_json["desc"], "group photo caption");
        let dec_photo =
            decrypt_media_by_url(photo_json["hdUrl"].as_str().unwrap(), &photo_cipher).unwrap();
        assert_eq!(dec_photo, photo_plain);
        assert_eq!(dec_ooo[1].content_text, "group msg 1");
        assert_eq!(dec_ooo[2].content_text, "group msg 2");

        // Replaying item2 via offline cmd 514 hits e2ee_deciphered cache cleanly
        let replayed = bob_svc.decrypt_incoming_items(514, &[item2]).await;
        assert_eq!(replayed.len(), 1);
        assert_eq!(replayed[0].content_text, "group msg 2");

        // 5. Key rotation: Alice rotates SenderKey -> Bob processes 561 REINIT -> decrypts new msg
        let pre_rot_key = SenderKeyRecord::from_json_str(
            &alice_db
                .load_e2ee_sender_key_for_device("9001", "111111", DEVICE_PC, false)
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        alice_svc
            .redistribute_group_sender_key("9001", &["222222".to_string()], true)
            .await
            .unwrap();
        let post_rot_key = SenderKeyRecord::from_json_str(
            &alice_db
                .load_e2ee_sender_key_for_device("9001", "111111", DEVICE_PC, false)
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_ne!(
            pre_rot_key.states[0].signing_key_pub,
            post_rot_key.states[0].signing_key_pub
        );

        let reinit_cipher = captured_561
            .lock()
            .unwrap()
            .last()
            .unwrap()["data"][0]["data"]
            .as_str()
            .unwrap()
            .to_string();
        let ctrl_reinit = E2eeSessionControlItem {
            cmd: 561,
            msg_id: "ctrl-561-rot".to_string(),
            uid_from: "111111".to_string(),
            uid_to: "222222".to_string(),
            device_id: DEVICE_PC,
            session_type: GROUP_INIT_REINIT,
            t_id: "9001".to_string(),
            thread_id: "9001".to_string(),
            data: serde_json::json!({ "data": [{ "deviceId": DEVICE_PC, "data": reinit_cipher }] }),
            ..Default::default()
        };
        bob_svc.handle_control_sessions(&[ctrl_reinit]).await.unwrap();

        alice_svc
            .send_group_text("9001", "after rotation", 0, Some(8004))
            .await
            .unwrap();
        let rot_payload = sent_group_payloads.lock().unwrap().last().unwrap().1.clone();
        let item_rot = serde_json::json!({
            "grid": "9001",
            "uidFrom": "111111",
            "msgId": "gmsg-4",
            "cliMsgId": "8004",
            "msgType": "webchat",
            "content": rot_payload["message"],
            "ts": 1_700_000_005_000i64,
            "paramsExt": { "platformType": DEVICE_PC },
        });
        let dec_rot = bob_svc
            .decrypt_incoming_group_items(552, &[item_rot], false)
            .await;
        assert_eq!(dec_rot.len(), 1);
        assert_eq!(dec_rot[0].content_text, "after rotation");
        assert!(!delivered_calls.lock().unwrap().is_empty());

        // 6. Downgrade 582 on Bob & disable_group on Alice
        let ctrl_582 = E2eeSessionControlItem {
            cmd: 582,
            msg_id: "ctrl-582".to_string(),
            uid_from: "111111".to_string(),
            thread_id: "9001".to_string(),
            t_id: "9001".to_string(),
            ts: 1_700_000_006_000,
            ..Default::default()
        };
        let u582 = bob_svc.handle_control_sessions(&[ctrl_582]).await.unwrap();
        assert_eq!(u582.len(), 1);
        assert!(u582[0].is_group);
        assert_eq!(u582[0].status, 0);
        assert_eq!(u582[0].reason, "downgrade_e2ee_group");
        assert!(!bob_svc.is_group_e2ee_enabled("9001"));
        assert!(bob_db.list_e2ee_sender_keys_for_group("9001").unwrap().is_empty());

        let dis_upd = alice_svc.disable_group("9001", Some(1)).await.unwrap();
        assert!(dis_upd.is_group);
        assert_eq!(dis_upd.status, 0);
        assert!(!alice_svc.is_group_e2ee_enabled("9001"));
        assert_eq!(captured_582.lock().unwrap().len(), 1);

        alice_ws.stop();
        bob_ws.stop();
        let _ = alice_ws_srv.await;
        let _ = bob_ws_srv.await;
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), http_task).await;
    }

    #[tokio::test]
    async fn group_e2ee_sync_list_offline_queues_514_519_and_stale_546_ack_554() {
        let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_addr = http_listener.local_addr().unwrap();
        let base_url = format!("http://{http_addr}");

        let db = ZaloDb::open_in_memory().unwrap();
        let client = test_group_client_for_uid("111111", &base_url, DESKTOP_WIN_API_TYPE);

        let http_srv = tokio::spawn(async move {
            let Ok((mut sock, _)) = http_listener.accept().await else {
                return;
            };
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).await;
            let body = serde_json::json!({
                "error_code": 0,
                "data": ["9001", "9002"]
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
        });

        let ws_calls: Arc<Mutex<Vec<(u16, u8, serde_json::Value)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let ws_calls_srv = Arc::clone(&ws_calls);

        let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let ws_srv = tokio::spawn(async move {
            let (mut sock, _) = ws_listener.accept().await.unwrap();
            let mut req_buf = [0u8; 4096];
            let n = sock.read(&mut req_buf).await.unwrap();
            let req = String::from_utf8_lossy(&req_buf[..n]).to_string();
            let ws_key = req
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("sec-websocket-key")
                        .then(|| v.trim().to_string())
                })
                .unwrap();
            let accept = sha1_ws_accept(&ws_key);
            let upgrade = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            sock.write_all(upgrade.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();

            let key_frame =
                zalo_proto::ws::encode_ws_frame(1, 1, 1, &serde_json::json!({ "key": "k" }))
                    .unwrap();
            write_mock_ws_binary(&mut sock, &key_frame).await;

            while let Some((opcode, payload)) = read_mock_ws_frame(&mut sock).await {
                if opcode == 0x8 {
                    break;
                }
                if opcode == 0x2 && payload.len() >= 4 {
                    let cmd = u16::from_le_bytes([payload[1], payload[2]]);
                    let sub_cmd = payload[3];
                    let req_json: serde_json::Value =
                        serde_json::from_slice(&payload[4..]).unwrap_or_default();
                    if cmd != 2 {
                        ws_calls_srv.lock().unwrap().push((cmd, sub_cmd, req_json.clone()));
                        if let Some(req_id) = req_json["reqId"].as_str() {
                            let reply = zalo_proto::ws::encode_ws_frame(
                                1,
                                cmd,
                                0,
                                &serde_json::json!({
                                    "encrypt": 0,
                                    "data": serde_json::json!({
                                        "reqId": req_id,
                                        "error_code": 0,
                                        "data": { "err": 0 }
                                    }).to_string()
                                }),
                            )
                            .unwrap();
                            write_mock_ws_binary(&mut sock, &reply).await;
                        }
                    }
                }
            }
        });

        let ws = test_ws_handle_with_url(&client, &format!("ws://{ws_addr}/ws"));
        let svc = E2eeService::new(db.clone(), client, ws.clone());
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;

        // Pre-populate stale group 9999 to verify reconciliation clears it
        db.upsert_e2ee_group_metadata(&StoredE2eeGroupMetadata {
            group_id: "9999".to_string(),
            status: 1,
            sender_key_ready: true,
            updated_at: 1000,
        })
        .unwrap();

        let synced = svc.sync_e2ee_group_list().await.unwrap();
        assert_eq!(synced, vec!["9001".to_string(), "9002".to_string()]);
        assert!(!svc.is_group_e2ee_enabled("9999"));
        assert_eq!(svc.enabled_group_ids(), vec!["9001".to_string(), "9002".to_string()]);
        assert_eq!(svc.waiting_group_ids(), vec!["9001".to_string(), "9002".to_string()]);

        // Advertised offline queues include 514 and 519 when present
        let count = svc
            .sync_advertised_offline_queues(&[(519, 0), (514, 1), (513, 1)])
            .unwrap();
        assert_eq!(count, 3);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        // 546 ACK_GROUP_SESSIONS_STALE clears sender_key_ready and emits 546 ack
        let ctrl_546 = E2eeSessionControlItem {
            cmd: 546,
            msg_id: "ctrl-546".to_string(),
            ts: 1_700_000_010_000,
            data: serde_json::json!({ "groupIds": ["9001"] }),
            ..Default::default()
        };
        let u546 = svc.handle_control_sessions(&[ctrl_546]).await.unwrap();
        assert_eq!(u546.len(), 1);
        assert!(u546[0].is_group);
        assert_eq!(u546[0].reason, "group_sessions_stale");
        assert!(svc.waiting_group_ids().contains(&"9001".to_string()));

        // Group delivery ACKs (554 / 519) update DB state and send 558 delete queue ack for 519
        db.upsert_message(&DbMessage {
            id: 0,
            msg_id: "gm-1".to_string(),
            cli_msg_id: "cm-1".to_string(),
            thread_id: "9001".to_string(),
            thread_type: thread_type::GROUP,
            uid_from: "111111".to_string(),
            sender_name: "Bạn".to_string(),
            msg_type: "webchat".to_string(),
            content_text: "hi".to_string(),
            content_json: "\"hi\"".to_string(),
            quote: None,
            reactions: Vec::new(),
            ts: 1000,
            is_self: true,
            is_recalled: false,
            is_deleted: false,
            delivery_state: delivery_state::SENT,
            raw_cmd: 0,
            raw_st: 0,
            raw_at: 0,
            extra_json: "{}".to_string(),
            ttl: 0,
            is_starred: false,
        })
        .unwrap();
        svc.handle_delivery_acks(
            519,
            true,
            &[serde_json::json!({
                "groupId": "9001",
                "gmi": "gm-1",
                "cmi": "cm-1",
                "seen": 1,
                "err": 0
            })],
        )
        .await
        .unwrap();
        let stored_msg = db
            .get_message("9001", thread_type::GROUP, "gm-1", "cm-1")
            .unwrap()
            .unwrap();
        assert_eq!(stored_msg.delivery_state, delivery_state::SEEN);

        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let recorded = ws_calls.lock().unwrap().clone();
        assert!(recorded.iter().any(|(c, s, _)| *c == 514 && *s == 1));
        assert!(recorded.iter().any(|(c, s, _)| *c == 519 && *s == 0));
        assert!(recorded.iter().any(|(c, _, _)| *c == 546));
        assert!(recorded.iter().any(|(c, _, _)| *c == 558));

        ws.stop();
        let _ = ws_srv.await;
        let _ = http_srv.await;
    }

    #[test]
    fn build_decrypted_preview_handles_ecard_call_logs_and_filters_placeholders() {
        assert_eq!(
            build_decrypted_preview(
                "chat.ecard",
                &serde_json::json!({
                    "title": "sendBubbleMessage",
                    "params": r#"{"previewTxt":"Chúc mừng sinh nhật"}"#
                })
            ),
            "Chúc mừng sinh nhật"
        );
        assert_eq!(
            build_decrypted_preview("chat.ecard", &serde_json::json!({ "title": "" })),
            "[Thiệp]"
        );

        assert_eq!(
            build_decrypted_preview(
                "chat.recommended",
                &serde_json::json!({
                    "action": "recommened.misscall",
                    "title": "sendBubbleMessage",
                    "params": r#"{"isVideo":true}"#
                })
            ),
            "Cuộc gọi video nhỡ"
        );
        assert_eq!(
            build_decrypted_preview(
                "chat.recommended",
                &serde_json::json!({
                    "action": "recommened.calltime",
                    "title": "sendBubbleMessage"
                })
            ),
            "Cuộc gọi thoại"
        );
        assert_eq!(
            build_decrypted_preview(
                "chat.recommended",
                &serde_json::json!({
                    "action": "recommened.calling",
                    "title": "[Attachment]"
                })
            ),
            "Cuộc gọi thoại đi"
        );
        assert_eq!(
            build_decrypted_preview(
                "chat.recommended",
                &serde_json::json!({
                    "action": "recommened.receivecall",
                    "title": "sendBubbleMessage"
                })
            ),
            "Cuộc gọi thoại đến"
        );
        assert_eq!(
            build_decrypted_preview(
                "chat.recommended",
                &serde_json::json!({
                    "action": "recommened.link",
                    "title": "sendBubbleMessage"
                })
            ),
            "[Liên kết]"
        );
    }

    fn seed_open_session(
        src_db: &ZaloDb,
        src_ik: &EcKeyPair,
        src_reg: u32,
        target_db: &ZaloDb,
        target_uid: &str,
        target_dev: i32,
        target_reg: u32,
    ) {
        let (target_ik, target_spk, target_opk) =
            register_local_identity_and_prekeys(target_db, target_uid, target_dev, target_reg);
        let target_sig = decode_wire_b64(
            &target_db
                .get_e2ee_signed_prekey(target_reg + 1)
                .unwrap()
                .unwrap()
                .signature_b64,
        )
        .unwrap();
        let sess = init_initiator_session(
            src_ik,
            src_reg,
            &PreKeyBundleInput {
                registration_id: target_reg,
                identity_key: target_ik.pub_key.to_vec(),
                signed_pre_key_id: target_reg + 1,
                signed_pre_key: target_spk.pub_key.to_vec(),
                signed_pre_key_sig: target_sig,
                pre_key_id: Some(target_reg + 3),
                pre_key: Some(target_opk.pub_key.to_vec()),
            },
        )
        .unwrap();
        src_db
            .upsert_e2ee_session(
                &E2eeService::session_identifier(target_uid, target_dev),
                &sess.to_json_string().unwrap(),
                1000,
            )
            .unwrap();
    }

    #[tokio::test]
    async fn multi_device_own_sender_key_isolation_and_peer_legacy_fallback() {
        let db = ZaloDb::open_in_memory().unwrap();
        let client = test_group_client_for_uid("111111", "http://127.0.0.1:1", DESKTOP_WIN_API_TYPE);
        let ws = test_ws_handle(&client);
        let svc = E2eeService::new(db.clone(), client, ws.clone());

        let mut mobile_own_rec = SenderKeyRecord::new();
        let mobile_own_dist = create_or_reset_sender_key_state(&mut mobile_own_rec, true).unwrap();
        db.store_e2ee_sender_key("9001", "111111", &mobile_own_rec.to_json_string().unwrap())
            .unwrap();

        assert!(!svc.has_own_sender_key("9001", "111111"));

        let (pc_own_rec, _) = svc.load_or_create_own_sender_key("9001", false).unwrap();
        assert!(svc.has_own_sender_key("9001", "111111"));
        assert_ne!(
            pc_own_rec.states[0].signing_key_pub,
            mobile_own_rec.states[0].signing_key_pub
        );
        assert!(
            db.load_e2ee_sender_key_for_device("9001", "111111", DEVICE_PC, false)
                .unwrap()
                .is_some()
        );

        let mut peer_sender_rec = SenderKeyRecord::new();
        let peer_dist = create_or_reset_sender_key_state(&mut peer_sender_rec, true).unwrap();
        let mut legacy_recv_rec = SenderKeyRecord::new();
        process_sender_key_distribution(&mut legacy_recv_rec, &peer_dist);
        db.store_e2ee_sender_key("9001", "222222", &legacy_recv_rec.to_json_string().unwrap())
            .unwrap();

        let peer_cipher = encrypt_group_message_b64(&mut peer_sender_rec, b"from legacy mobile").unwrap();
        let plain = svc
            .decrypt_for_group("9001", "222222", DEVICE_MOBILE, &peer_cipher)
            .unwrap();
        assert_eq!(plain, b"from legacy mobile");
        assert!(
            db.load_e2ee_sender_key_for_device("9001", "222222", DEVICE_MOBILE, false)
                .unwrap()
                .is_some()
        );

        let own_mobile_cipher =
            encrypt_group_message_b64(&mut mobile_own_rec, b"from own mobile").unwrap();
        let mut own_mobile_recv_rec = SenderKeyRecord::new();
        process_sender_key_distribution(&mut own_mobile_recv_rec, &mobile_own_dist);
        db.store_e2ee_sender_key_for_device(
            "9001",
            "111111",
            DEVICE_MOBILE,
            &own_mobile_recv_rec.to_json_string().unwrap(),
        )
        .unwrap();
        let own_mobile_plain = svc
            .decrypt_for_group("9001", "111111", DEVICE_MOBILE, &own_mobile_cipher)
            .unwrap();
        assert_eq!(own_mobile_plain, b"from own mobile");

        ws.stop();
    }

    #[tokio::test]
    async fn group_sender_key_own_subdevice_fanout_across_distribution_paths() {
        let db = ZaloDb::open_in_memory().unwrap();
        let bob_db = ZaloDb::open_in_memory().unwrap();
        let own_mobile_db = ZaloDb::open_in_memory().unwrap();

        let client = test_group_client_for_uid("111111", "http://127.0.0.1:1", DESKTOP_WIN_API_TYPE);
        let sk = client.secret_key().to_string();
        let captured_561: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_srv = Arc::clone(&captured_561);

        let (ws_url, ws_srv) = spawn_mock_ws_server(sk, move |cmd, req| {
            if cmd == 561 {
                captured_srv
                    .lock()
                    .unwrap()
                    .push(req.get("data").cloned().unwrap_or(serde_json::Value::Null));
            }
            serde_json::json!({ "error_code": 0, "data": { "err": 0 } })
        })
        .await;

        let ws = test_ws_handle_with_url(&client, &ws_url);
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let svc = E2eeService::new(db.clone(), client, ws.clone());

        let alice_reg = 3100u32;
        let (alice_ik, _, _) =
            register_local_identity_and_prekeys(&db, "111111", DEVICE_PC, alice_reg);
        seed_open_session(&db, &alice_ik, alice_reg, &bob_db, "222222", DEVICE_PC, 5100);
        seed_open_session(
            &db,
            &alice_ik,
            alice_reg,
            &own_mobile_db,
            "111111",
            DEVICE_MOBILE,
            6100,
        );

        // 1. redistribute_group_sender_key fans out to Bob + own Mobile
        svc.redistribute_group_sender_key("9001", &["222222".to_string()], true)
            .await
            .unwrap();
        {
            let sent = captured_561.lock().unwrap();
            let to_uids: Vec<&str> = sent.iter().filter_map(|v| v["uidTo"].as_str()).collect();
            assert!(to_uids.contains(&"222222"));
            assert!(to_uids.contains(&"111111"));
        }

        // 2. ensure_own_sender_key_for_send fans out to own Mobile + group members
        captured_561.lock().unwrap().clear();
        db.delete_e2ee_sender_keys_for_group("9001").unwrap();
        db.upsert_groups(&[zalo_store::DbGroup {
            group_id: "9001".to_string(),
            member_ids: vec!["111111".to_string(), "222222".to_string()],
            ..Default::default()
        }])
        .unwrap();
        svc.ensure_own_sender_key_for_send("9001").await.unwrap();
        {
            let sent = captured_561.lock().unwrap();
            let to_uids: Vec<&str> = sent.iter().filter_map(|v| v["uidTo"].as_str()).collect();
            assert!(to_uids.contains(&"222222"));
            assert!(to_uids.contains(&"111111"));
        }

        // 3. handle_delivery_acks NACK from own subdevice (111111) does not skip my_uid
        captured_561.lock().unwrap().clear();
        svc.handle_delivery_acks(
            554,
            true,
            &[serde_json::json!({
                "groupId": "9001",
                "si": "111111",
                "deviceId": DEVICE_MOBILE,
                "err": -1
            })],
        )
        .await
        .unwrap();
        {
            let sent = captured_561.lock().unwrap();
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0]["uidTo"].as_str(), Some("111111"));
            assert_eq!(sent[0]["data"][0]["deviceId"].as_i64(), Some(i64::from(DEVICE_MOBILE)));
        }

        // 4. process_ack_init_group_failed from own subdevice (111111) redistributes to own Mobile
        captured_561.lock().unwrap().clear();
        svc.process_ack_init_group_failed(
            &E2eeSessionControlItem {
                cmd: 561,
                uid_from: "111111".to_string(),
                device_id: DEVICE_MOBILE,
                t_id: "9001".to_string(),
                data: serde_json::json!({ "err": -1 }),
                ..Default::default()
            },
            1_700_000_020_000,
        )
        .await
        .unwrap();
        {
            let sent = captured_561.lock().unwrap();
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0]["uidTo"].as_str(), Some("111111"));
            assert_eq!(sent[0]["data"][0]["deviceId"].as_i64(), Some(i64::from(DEVICE_MOBILE)));
        }

        ws.stop();
        let _ = ws_srv.await;
    }

    #[tokio::test]
    async fn first_send_discovers_group_members_from_db_group() {
        let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_addr = http_listener.local_addr().unwrap();
        let base_url = format!("http://{http_addr}");

        let db = ZaloDb::open_in_memory().unwrap();
        let bob_db = ZaloDb::open_in_memory().unwrap();
        let carol_db = ZaloDb::open_in_memory().unwrap();

        let client = test_group_client_for_uid("111111", &base_url, DESKTOP_WIN_API_TYPE);
        let sk = client.secret_key().to_string();
        let captured_561: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_srv = Arc::clone(&captured_561);

        let (ws_url, ws_srv) = spawn_mock_ws_server(sk.clone(), move |cmd, req| {
            if cmd == 561
                && let Some(uid) = req.get("data").and_then(|d| d["uidTo"].as_str())
            {
                captured_srv.lock().unwrap().push(uid.to_string());
            }
            serde_json::json!({ "error_code": 0, "data": { "err": 0 } })
        })
        .await;

        let http_task = tokio::spawn(async move {
            let Ok((mut sock, _)) = http_listener.accept().await else {
                return;
            };
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).await;
            let resp = make_encrypted_ok_http_response(
                &sk,
                serde_json::json!({ "msgId": "gm-first-1", "clientId": "9001", "err": 0 }),
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
        });

        let ws = test_ws_handle_with_url(&client, &ws_url);
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let svc = E2eeService::new(db.clone(), client, ws.clone());

        let alice_reg = 3100u32;
        let (alice_ik, _, _) =
            register_local_identity_and_prekeys(&db, "111111", DEVICE_PC, alice_reg);
        seed_open_session(&db, &alice_ik, alice_reg, &bob_db, "222222", DEVICE_PC, 5100);
        seed_open_session(&db, &alice_ik, alice_reg, &carol_db, "333333", DEVICE_PC, 6100);

        // Carol (333333) has no SenderKey row yet; only DbGroup knows she is a member.
        db.upsert_groups(&[zalo_store::DbGroup {
            group_id: "9001".to_string(),
            member_ids: vec![
                "111111".to_string(),
                "222222".to_string(),
                "333333".to_string(),
            ],
            ..Default::default()
        }])
        .unwrap();

        svc.send_group_text("9001", "hello everyone", 0, Some(9001))
            .await
            .unwrap();

        let sent_uids = captured_561.lock().unwrap().clone();
        assert!(sent_uids.contains(&"222222".to_string()));
        assert!(sent_uids.contains(&"333333".to_string()));

        ws.stop();
        let _ = ws_srv.await;
        let _ = http_task.await;
    }

    #[tokio::test]
    async fn group_nack_redistributes_sender_key_and_resends_once() {
        let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_addr = http_listener.local_addr().unwrap();
        let base_url = format!("http://{http_addr}");

        let db = ZaloDb::open_in_memory().unwrap();
        let bob_db = ZaloDb::open_in_memory().unwrap();

        let client = test_group_client_for_uid("111111", &base_url, DESKTOP_WIN_API_TYPE);
        let sk = client.secret_key().to_string();
        let captured_561: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_srv = Arc::clone(&captured_561);

        let (ws_url, ws_srv) = spawn_mock_ws_server(sk.clone(), move |cmd, req| {
            if cmd == 561 {
                captured_srv
                    .lock()
                    .unwrap()
                    .push(req.get("data").cloned().unwrap_or(serde_json::Value::Null));
            }
            serde_json::json!({ "error_code": 0, "data": { "err": 0 } })
        })
        .await;

        let sent_sms: Arc<Mutex<Vec<(String, serde_json::Value)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let sent_sms_srv = Arc::clone(&sent_sms);
        let sk_http = sk.clone();
        let http_task = tokio::spawn(async move {
            for seq in 1..=2usize {
                let Ok((mut sock, _)) = http_listener.accept().await else {
                    break;
                };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut expected_total = None;
                loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let hdrs = String::from_utf8_lossy(&buf[..pos]);
                        let clen = hdrs
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.trim()
                                    .eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        expected_total = Some(pos + 4 + clen);
                    }
                    if let Some(total) = expected_total
                        && buf.len() >= total
                    {
                        break;
                    }
                }
                let raw = String::from_utf8_lossy(&buf).to_string();
                let path = raw
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_string();
                let req_body = raw.split("\r\n\r\n").nth(1).unwrap_or("");
                if let Some(enc_params) = extract_form_param(req_body, "params") {
                    let dec = decode_aes(&sk_http, &enc_params).unwrap();
                    let parsed: serde_json::Value = serde_json::from_str(&dec).unwrap();
                    sent_sms_srv.lock().unwrap().push((path, parsed));
                }
                let resp = make_encrypted_ok_http_response(
                    &sk_http,
                    serde_json::json!({ "msgId": format!("gm-{seq}"), "clientId": "9100", "err": 0 }),
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
                sock.flush().await.unwrap();
            }
        });

        let ws = test_ws_handle_with_url(&client, &ws_url);
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let svc = E2eeService::new(db.clone(), client, ws.clone());

        let alice_reg = 3100u32;
        let (alice_ik, _, _) =
            register_local_identity_and_prekeys(&db, "111111", DEVICE_PC, alice_reg);
        seed_open_session(&db, &alice_ik, alice_reg, &bob_db, "222222", DEVICE_PC, 5100);
        db.upsert_groups(&[zalo_store::DbGroup {
            group_id: "9001".to_string(),
            member_ids: vec!["111111".to_string(), "222222".to_string()],
            ..Default::default()
        }])
        .unwrap();

        svc.send_group_text("9001", "retry me", 0, Some(9100))
            .await
            .unwrap();
        assert_eq!(sent_sms.lock().unwrap().len(), 1);

        captured_561.lock().unwrap().clear();
        let nack_item = serde_json::json!({
            "groupId": "9001",
            "cmi": "9100",
            "si": "222222",
            "deviceId": DEVICE_PC,
            "err": -1
        });
        let first_recovery = svc
            .handle_delivery_acks(554, true, std::slice::from_ref(&nack_item))
            .await
            .unwrap();
        assert_eq!(first_recovery, 1);
        assert_eq!(captured_561.lock().unwrap().len(), 1);
        assert_eq!(sent_sms.lock().unwrap().len(), 2);

        // Second NACK for the same (group_id, cli_msg_id) must NOT resend again (max 1 retry)
        let second_recovery = svc
            .handle_delivery_acks(554, true, &[nack_item])
            .await
            .unwrap();
        assert_eq!(second_recovery, 1);
        assert_eq!(sent_sms.lock().unwrap().len(), 2);

        ws.stop();
        let _ = ws_srv.await;
        let _ = http_task.await;
    }

    #[tokio::test]
    async fn rotate_group_sender_key_after_removal_and_reregister_clears_sender_keys() {
        let db = ZaloDb::open_in_memory().unwrap();
        let bob_db = ZaloDb::open_in_memory().unwrap();
        let carol_db = ZaloDb::open_in_memory().unwrap();

        let client = test_group_client_for_uid("111111", "http://127.0.0.1:1", DESKTOP_WIN_API_TYPE);
        let sk = client.secret_key().to_string();
        let captured_561: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_srv = Arc::clone(&captured_561);

        let (ws_url, ws_srv) = spawn_mock_ws_server(sk, move |cmd, req| {
            if cmd == 561
                && let Some(uid) = req.get("data").and_then(|d| d["uidTo"].as_str())
            {
                captured_srv.lock().unwrap().push(uid.to_string());
            }
            serde_json::json!({ "error_code": 0, "data": { "err": 0 } })
        })
        .await;

        let ws = test_ws_handle_with_url(&client, &ws_url);
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let svc = E2eeService::new(db.clone(), client, ws.clone());

        let alice_reg = 3100u32;
        let (alice_ik, _, _) =
            register_local_identity_and_prekeys(&db, "111111", DEVICE_PC, alice_reg);
        seed_open_session(&db, &alice_ik, alice_reg, &bob_db, "222222", DEVICE_PC, 5100);
        seed_open_session(&db, &alice_ik, alice_reg, &carol_db, "333333", DEVICE_PC, 6100);

        let (before_rec, _) = svc.load_or_create_own_sender_key("9001", false).unwrap();
        db.store_e2ee_sender_key_for_device("9001", "333333", DEVICE_PC, r#"{"dummy":1}"#)
            .unwrap();
        db.store_e2ee_sender_key_for_device("9001", "222222", DEVICE_PC, r#"{"dummy":2}"#)
            .unwrap();

        svc.rotate_group_sender_key_after_removal(
            "9001",
            &["333333".to_string()],
            &[
                "111111".to_string(),
                "222222".to_string(),
                "333333".to_string(),
            ],
        )
        .await
        .unwrap();

        assert_eq!(
            db.load_e2ee_sender_key_for_device("9001", "333333", DEVICE_PC, true)
                .unwrap(),
            None
        );
        assert!(
            db.load_e2ee_sender_key_for_device("9001", "222222", DEVICE_PC, false)
                .unwrap()
                .is_some()
        );
        let (after_rec, _) = svc.load_or_create_own_sender_key("9001", false).unwrap();
        assert_ne!(
            before_rec.states[0].signing_key_pub,
            after_rec.states[0].signing_key_pub
        );
        let sent_uids = captured_561.lock().unwrap().clone();
        assert_eq!(sent_uids, vec!["222222".to_string()]);

        // reset_memory_cache_after_restore clears 1-1, group resend, OPK offset, and offline cursors
        svc.record_sent_message(
            "222222",
            42,
            CachedSendKind::Text {
                text: "cached".to_string(),
                ttl: 0,
            },
        );
        svc.record_group_sent_message(
            "9001",
            43,
            CachedGroupSendKind::Text {
                text: "group cached".to_string(),
                ttl: 0,
            },
        );
        {
            let mut cache = svc.inner.cache.lock().unwrap();
            cache.next_opk_offset = 20;
            cache.offline_cursors.insert((514, 0), "cur".to_string());
        }
        svc.reset_memory_cache_after_restore().await;
        {
            let cache = svc.inner.cache.lock().unwrap();
            assert!(cache.sent_messages.is_empty());
            assert!(cache.sent_group_messages.is_empty());
            assert_eq!(cache.next_opk_offset, 0);
            assert!(cache.offline_cursors.is_empty());
        }

        // reregister_fresh_keys clears stored e2ee_sender_key rows and resets sender_key_ready
        svc.reregister_fresh_keys().await.unwrap();
        assert!(db.list_e2ee_sender_keys_for_group("9001").unwrap().is_empty());
        let gmeta = db.get_e2ee_group_metadata("9001").unwrap().unwrap();
        assert_eq!(gmeta.status, 1);
        assert!(!gmeta.sender_key_ready);

        ws.stop();
        let _ = ws_srv.await;
    }

    #[tokio::test]
    async fn group_delivery_acks_records_seen_uids_in_db() {
        let db = ZaloDb::open_in_memory().unwrap();
        let client = test_group_client_for_uid("111111", "http://127.0.0.1:1", DESKTOP_WIN_API_TYPE);
        let ws = test_ws_handle(&client);
        let svc = E2eeService::new(db.clone(), client, ws.clone());

        db.upsert_message(&DbMessage {
            msg_id: "gm-seen-1".to_string(),
            cli_msg_id: "cm-seen-1".to_string(),
            thread_id: "9001".to_string(),
            thread_type: thread_type::GROUP,
            uid_from: "111111".to_string(),
            sender_name: "Bạn".to_string(),
            msg_type: "webchat".to_string(),
            content_text: "hello group".to_string(),
            content_json: "\"hello group\"".to_string(),
            ts: 1000,
            is_self: true,
            delivery_state: delivery_state::SENT,
            extra_json: r#"{"existing":true}"#.to_string(),
            ..Default::default()
        })
        .unwrap();

        db.upsert_message(&DbMessage {
            msg_id: "gm-seen-2".to_string(),
            cli_msg_id: "cm-seen-2".to_string(),
            thread_id: "9001".to_string(),
            thread_type: thread_type::GROUP,
            uid_from: "111111".to_string(),
            sender_name: "Bạn".to_string(),
            msg_type: "webchat".to_string(),
            content_text: "second msg".to_string(),
            content_json: "\"second msg\"".to_string(),
            ts: 2000,
            is_self: true,
            delivery_state: delivery_state::SENT,
            extra_json: "{}".to_string(),
            ..Default::default()
        })
        .unwrap();

        // Non-seen delivered ack must advance to DELIVERED without recording seenUids.
        svc.handle_group_delivery_acks(
            554,
            &[serde_json::json!({
                "groupId": "g9001",
                "rGmi": "gm-seen-1",
                "seen": 0,
                "seenUids": ["222222"],
                "deliveredUids": ["333333"],
                "err": 0
            })],
        )
        .await
        .unwrap();
        let after_delivered = db
            .get_message("9001", thread_type::GROUP, "gm-seen-1", "cm-seen-1")
            .unwrap()
            .unwrap();
        assert_eq!(after_delivered.delivery_state, delivery_state::DELIVERED);
        let delivered_extra: serde_json::Value =
            serde_json::from_str(&after_delivered.extra_json).unwrap();
        assert_eq!(delivered_extra["existing"], true);
        assert!(delivered_extra.get("seenUids").is_none());

        // Seen ack with empty rGmi falls back to gmi, filters my_uid/"0", trims, and merges seenUids.
        svc.handle_group_delivery_acks(
            554,
            &[serde_json::json!({
                "groupId": "9001",
                "rGmi": "",
                "gmi": "gm-seen-1",
                "seen": 1,
                "si": " 222222 ",
                "seenUids": ["111111", "0", "333333", " "],
                "err": 0,
                "errC": 0
            })],
        )
        .await
        .unwrap();
        let after_seen = db
            .get_message("9001", thread_type::GROUP, "gm-seen-1", "cm-seen-1")
            .unwrap()
            .unwrap();
        assert_eq!(after_seen.delivery_state, delivery_state::SEEN);
        let seen_extra: serde_json::Value = serde_json::from_str(&after_seen.extra_json).unwrap();
        assert_eq!(seen_extra["existing"], true);
        assert_eq!(seen_extra["seenUids"], serde_json::json!(["333333", "222222"]));

        // Subsequent seen ack on cmd 558 using cmi fallback merges new reader without duplicates.
        svc.handle_delivery_acks(
            558,
            false,
            &[serde_json::json!({
                "grid": "9001",
                "cmi": "cm-seen-1",
                "seen": 1,
                "uidFrom": "444444",
                "seenUids": ["222222"],
                "err": 0
            })],
        )
        .await
        .unwrap();
        let after_second_seen = db
            .get_message("9001", thread_type::GROUP, "gm-seen-1", "cm-seen-1")
            .unwrap()
            .unwrap();
        let second_extra: serde_json::Value =
            serde_json::from_str(&after_second_seen.extra_json).unwrap();
        assert_eq!(
            second_extra["seenUids"],
            serde_json::json!(["333333", "222222", "444444"])
        );

        // msgId fallback with scalar si only also advances to SEEN and records seenUids.
        svc.handle_group_delivery_acks(
            554,
            &[serde_json::json!({
                "di": "9001",
                "msgId": "gm-seen-2",
                "seen": true,
                "si": "555555",
                "err": 0
            })],
        )
        .await
        .unwrap();
        let msg2 = db
            .get_message("9001", thread_type::GROUP, "gm-seen-2", "cm-seen-2")
            .unwrap()
            .unwrap();
        assert_eq!(msg2.delivery_state, delivery_state::SEEN);
        let msg2_extra: serde_json::Value = serde_json::from_str(&msg2.extra_json).unwrap();
        assert_eq!(msg2_extra["seenUids"], serde_json::json!(["555555"]));

        ws.stop();
    }

    #[tokio::test]
    async fn control_session_545_official_schema_and_offline_cursor_persistence() {
        let db = ZaloDb::open_in_memory().unwrap();
        let web_client = test_client_for_uid("111111", "http://127.0.0.1:1", DEFAULT_API_TYPE);
        let sk = web_client.secret_key().to_string();

        let captured_545 = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
        let captured_ref = Arc::clone(&captured_545);
        let (ws_url, ws_srv) = spawn_mock_ws_server(sk, move |cmd, req| {
            if cmd == 545
                && let Some(arr) = req["data"]["info"].as_array()
            {
                captured_ref.lock().unwrap().extend(arr.iter().cloned());
            }
            serde_json::json!({ "error_code": 0, "data": { "err": 0 } })
        })
        .await;

        let ws = test_ws_handle_with_url(&web_client, &ws_url);
        let svc = E2eeService::new(db.clone(), web_client.clone(), ws.clone());
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let batch = vec![
            E2eeSessionControlItem {
                cmd: 580,
                msg_id: "gid-ignore-1".to_string(),
                uid_from: "222222".to_string(),
                device_id: -1,
                ignore: true,
                ..Default::default()
            },
            E2eeSessionControlItem {
                cmd: 543,
                msg_id: "gid-fail-543".to_string(),
                uid_from: "3953613380057007210".to_string(),
                uid_to: "111111".to_string(),
                device_id: 0,
                session_type: 1,
                data: serde_json::json!([{ "deviceId": 1, "data": "not-valid-base64!" }]),
                ..Default::default()
            },
        ];
        let updates = svc.handle_control_sessions(&batch).await.unwrap();
        assert!(updates.iter().any(|u| u.reason == "init_session_decrypt_failed"));

        let acks = captured_545.lock().unwrap().clone();
        assert_eq!(acks.len(), 2);
        assert_eq!(
            acks[0],
            serde_json::json!({
                "gid": "gid-ignore-1",
                "cmd": 580,
                "subCmd": 0,
                "sid": "222222",
                "deviceId": 0,
            })
        );
        assert_eq!(
            acks[1],
            serde_json::json!({
                "gid": "gid-fail-543",
                "cmd": 543,
                "subCmd": 0,
                "sid": "3953613380057007210",
                "deviceId": 0,
            })
        );

        ws.stop();
        let _ = ws_srv.await;

        // Verify E2EE offline cursor loading (ws_q_515_0, ws_q_517_0) vs cursorless 518.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured_q = Arc::new(Mutex::new(Vec::<(u16, u8, serde_json::Value)>::new()));
        let captured_q_srv = Arc::clone(&captured_q);

        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req_buf = [0u8; 4096];
            let n = sock.read(&mut req_buf).await.unwrap();
            let req = String::from_utf8_lossy(&req_buf[..n]).to_string();
            let ws_key = req
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("sec-websocket-key")
                        .then(|| v.trim().to_string())
                })
                .unwrap();
            let accept = sha1_ws_accept(&ws_key);
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();

            let key_frame =
                zalo_proto::ws::encode_ws_frame(1, 1, 1, &serde_json::json!({ "key": "k" }))
                    .unwrap();
            write_mock_ws_binary(&mut sock, &key_frame).await;

            loop {
                let Some((opcode, payload)) = read_mock_ws_frame(&mut sock).await else {
                    break;
                };
                if opcode == 0x8 {
                    break;
                }
                if opcode == 0x2 && payload.len() >= 4 {
                    let cmd = u16::from_le_bytes([payload[1], payload[2]]);
                    let sub_cmd = payload[3];
                    if cmd != 2 {
                        let body: serde_json::Value =
                            serde_json::from_slice(&payload[4..]).unwrap_or_default();
                        captured_q_srv.lock().unwrap().push((cmd, sub_cmd, body));
                    }
                    if captured_q_srv.lock().unwrap().len() >= 4 {
                        break;
                    }
                }
            }
        });

        db.set_kv("ws_q_515_0", "cur-515-a").unwrap();
        let ws2 = test_ws_handle_with_url(&web_client, &format!("ws://{addr}/ws"));
        let svc2 = E2eeService::new(db.clone(), web_client, ws2.clone());
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;

        let more = svc2
            .request_next_offline_page(517, 0, true, Some("cur-517-b"))
            .unwrap();
        assert!(more);
        assert_eq!(db.get_kv("ws_q_517_0").unwrap().as_deref(), Some("cur-517-b"));
        let more_518 = svc2
            .request_next_offline_page(518, 0, false, Some("cur-518-ignore"))
            .unwrap();
        assert!(!more_518);
        assert!(db.get_kv("ws_q_518_0").unwrap().is_none());

        let count = svc2
            .sync_advertised_offline_queues(&[(515, 0), (517, 0), (518, 0)])
            .unwrap();
        assert_eq!(count, 3);

        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), srv).await;
        ws2.stop();

        let frames = captured_q.lock().unwrap().clone();
        assert_eq!(frames.len(), 4);
        assert_eq!(frames[1].0, 517);
        assert_eq!(frames[1].1, 0);
        assert_eq!(frames[1].2["first"], true);
        assert_eq!(frames[1].2["lastId"], "cur-517-b");
        assert_eq!(frames[2].0, 515);
        assert_eq!(frames[2].1, 0);
        assert_eq!(frames[2].2["first"], true);
        assert_eq!(frames[2].2["lastId"], "cur-515-a");
        assert_eq!(frames[3].0, 518);
        assert_eq!(frames[3].1, 0);
        assert_eq!(frames[3].2["first"], true);
        assert_eq!(frames[3].2["lastId"], 1);
    }

    #[tokio::test]
    async fn trim_memory_prunes_expired_caches_and_dead_ratchet_locks() {
        let db = ZaloDb::open_in_memory().unwrap();
        let client = test_client_for_uid("111111", "http://127.0.0.1:1", DESKTOP_WIN_API_TYPE);
        let ws = test_ws_handle(&client);
        let svc = E2eeService::new(db, client, ws.clone());

        let now_ms = Utc::now().timestamp_millis();
        {
            let mut cache = svc.inner.cache.lock().unwrap();
            cache.sent_messages.reserve(512);
            cache.sent_order.reserve(512);
            cache.sent_group_messages.reserve(512);
            cache.sent_group_order.reserve(512);
            cache.offline_cursors.reserve(128);

            cache.sent_order.push_back(1);
            cache.sent_messages.insert(
                1,
                CachedSentMessage {
                    peer_uid: "222222".to_string(),
                    client_id: 1,
                    created_at_ms: now_ms - RESEND_TTL_MS - 10_000,
                    resend_attempts: 0,
                    kind: CachedSendKind::Text {
                        text: "expired".to_string(),
                        ttl: 0,
                    },
                },
            );
            cache.sent_order.push_back(2);
            cache.sent_messages.insert(
                2,
                CachedSentMessage {
                    peer_uid: "222222".to_string(),
                    client_id: 2,
                    created_at_ms: now_ms,
                    resend_attempts: 0,
                    kind: CachedSendKind::Text {
                        text: "fresh".to_string(),
                        ttl: 0,
                    },
                },
            );

            let expired_key = ("9001".to_string(), 10);
            cache.sent_group_order.push_back(expired_key.clone());
            cache.sent_group_messages.insert(
                expired_key,
                CachedGroupSentMessage {
                    group_id: "9001".to_string(),
                    client_id: 10,
                    created_at_ms: now_ms - RESEND_TTL_MS - 10_000,
                    resend_attempts: 0,
                    kind: CachedGroupSendKind::Text {
                        text: "expired group".to_string(),
                        ttl: 0,
                    },
                },
            );
            let fresh_key = ("9001".to_string(), 11);
            cache.sent_group_order.push_back(fresh_key.clone());
            cache.sent_group_messages.insert(
                fresh_key,
                CachedGroupSentMessage {
                    group_id: "9001".to_string(),
                    client_id: 11,
                    created_at_ms: now_ms,
                    resend_attempts: 0,
                    kind: CachedGroupSendKind::Text {
                        text: "fresh group".to_string(),
                        ttl: 0,
                    },
                },
            );
        }

        let live_lock_a = svc.acquire_ratchet_lock("peer_live.2");
        let live_lock_b = svc.acquire_ratchet_lock("peer_live.2");
        assert!(Arc::ptr_eq(&live_lock_a, &live_lock_b));
        drop(live_lock_b);

        // Exceed 64 entries with ephemeral locks to exercise inline weak pruning.
        for i in 0..80 {
            let tmp = svc.acquire_ratchet_lock(&format!("peer_tmp_{i}.2"));
            drop(tmp);
        }
        {
            let locks = svc.inner.ratchet_locks.lock().unwrap();
            assert!(locks.len() <= 64);
            assert!(locks.contains_key("peer_live.2"));
        }

        let dead_lock = svc.acquire_ratchet_lock("peer_dead.2");
        drop(dead_lock);

        let before_cap = svc.inner.cache.lock().unwrap().sent_messages.capacity();
        svc.trim_memory();

        {
            let cache = svc.inner.cache.lock().unwrap();
            assert!(!cache.sent_messages.contains_key(&1));
            assert!(cache.sent_messages.contains_key(&2));
            assert_eq!(cache.sent_order.len(), 1);
            assert!(!cache.sent_group_messages.contains_key(&("9001".to_string(), 10)));
            assert!(cache.sent_group_messages.contains_key(&("9001".to_string(), 11)));
            assert_eq!(cache.sent_group_order.len(), 1);
            assert!(cache.sent_messages.capacity() < before_cap);
            assert_eq!(cache.offline_cursors.capacity(), 0);
        }
        {
            let locks = svc.inner.ratchet_locks.lock().unwrap();
            assert_eq!(locks.len(), 1);
            assert!(locks.contains_key("peer_live.2"));
            assert!(!locks.contains_key("peer_dead.2"));
        }

        drop(live_lock_a);
        svc.trim_memory();
        {
            let locks = svc.inner.ratchet_locks.lock().unwrap();
            assert!(locks.is_empty());
            assert_eq!(locks.capacity(), 0);
        }

        ws.stop();
    }

    #[tokio::test]
    async fn photo_payload_properties_serializes_and_omits_jcp_for_pairwise_and_group() {
        let (_alice_db, _bob_db, alice_svc, _bob_svc, alice_ws, bob_ws) =
            setup_alice_and_bob("http://127.0.0.1:1");
        alice_svc.load_or_create_own_sender_key("9001", false).unwrap();

        let (cipher_bytes, media_sess_b64) =
            E2eeService::encrypt_media_linear(b"sticker-webp-bytes").unwrap();
        let uploaded = UploadedImage {
            normal_url: "https://cdn.zalo.me/img/sticker_n.webp".to_string(),
            hd_url: "https://cdn.zalo.me/img/sticker_hd.webp".to_string(),
            thumb_url: "https://cdn.zalo.me/img/sticker_t.webp".to_string(),
            photo_id: "ph_sticker_1".to_string(),
            client_file_id: 9001,
            chunk_id: 1,
            width: 512,
            height: 512,
            total_size: cipher_bytes.len() as u64,
            hd_size: cipher_bytes.len() as u64,
        };
        let targets = [("222222".to_string(), DEVICE_PC)];
        let props =
            zalo_proto::models::build_no_border_sticker_properties(Some("@STICKER"), Some(0));

        let lp_none = alice_svc
            .build_photo_list_params(&targets, &uploaded, "", Some(&media_sess_b64), 0, None)
            .unwrap();
        assert_eq!(lp_none.len(), 1);
        assert!(lp_none[0].get("properties").is_none());
        assert_eq!(lp_none[0]["jcp"], "{\"convertible\":\"jxl\"}");

        let lp_null = alice_svc
            .build_photo_list_params(
                &targets,
                &uploaded,
                "",
                Some(&media_sess_b64),
                0,
                Some(&serde_json::Value::Null),
            )
            .unwrap();
        assert!(lp_null[0].get("properties").is_none());
        assert_eq!(lp_null[0]["jcp"], "{\"convertible\":\"jxl\"}");

        let lp_props = alice_svc
            .build_photo_list_params(
                &targets,
                &uploaded,
                "",
                Some(&media_sess_b64),
                0,
                Some(&props),
            )
            .unwrap();
        assert!(lp_props[0].get("jcp").is_none());
        let parsed_pw_props: serde_json::Value =
            serde_json::from_str(lp_props[0]["properties"].as_str().unwrap()).unwrap();
        assert_eq!(parsed_pw_props, props);

        let kind_pw_props = CachedSendKind::Photo {
            uploaded: uploaded.clone(),
            desc: String::new(),
            e2esession_b64: Some(media_sess_b64.clone()),
            ttl: 0,
            properties: Some(props.clone()),
            group_layout: None,
        };
        let lp_kind_props = alice_svc
            .build_list_params_for_kind(&targets, &kind_pw_props)
            .unwrap();
        assert!(lp_kind_props[0].get("jcp").is_none());
        let parsed_kind_props: serde_json::Value =
            serde_json::from_str(lp_kind_props[0]["properties"].as_str().unwrap()).unwrap();
        assert_eq!(parsed_kind_props, props);

        let grp_none = alice_svc
            .build_group_payload_for_kind(
                "9001",
                &CachedGroupSendKind::Photo {
                    uploaded: uploaded.clone(),
                    desc: String::new(),
                    e2esession_b64: Some(media_sess_b64.clone()),
                    ttl: 0,
                    properties: None,
                    group_layout: None,
                },
            )
            .unwrap();
        assert!(grp_none.get("properties").is_none());
        assert_eq!(grp_none["jcp"], "{\"convertible\":\"jxl\"}");

        let grp_null = alice_svc
            .build_group_payload_for_kind(
                "9001",
                &CachedGroupSendKind::Photo {
                    uploaded: uploaded.clone(),
                    desc: String::new(),
                    e2esession_b64: Some(media_sess_b64.clone()),
                    ttl: 0,
                    properties: Some(serde_json::Value::Null),
                    group_layout: None,
                },
            )
            .unwrap();
        assert!(grp_null.get("properties").is_none());
        assert_eq!(grp_null["jcp"], "{\"convertible\":\"jxl\"}");

        let grp_props = alice_svc
            .build_group_payload_for_kind(
                "9001",
                &CachedGroupSendKind::Photo {
                    uploaded: uploaded.clone(),
                    desc: String::new(),
                    e2esession_b64: Some(media_sess_b64.clone()),
                    ttl: 0,
                    properties: Some(props.clone()),
                    group_layout: None,
                },
            )
            .unwrap();
        assert!(grp_props.get("jcp").is_none());
        let parsed_grp_props: serde_json::Value =
            serde_json::from_str(grp_props["properties"].as_str().unwrap()).unwrap();
        assert_eq!(parsed_grp_props, props);

        let gl = E2eePhotoGroupLayout {
            group_layout_id: "1735141877555".to_string(),
            id_in_group: 1,
            total_item_in_group: 2,
        };
        let lp_album = alice_svc
            .build_photo_list_params_with_layout(
                &targets,
                &uploaded,
                "",
                Some(&media_sess_b64),
                0,
                None,
                Some(&gl),
            )
            .unwrap();
        assert_eq!(lp_album[0]["groupLayoutId"], "1735141877555");
        assert_eq!(lp_album[0]["isGroupLayout"], 1);
        assert_eq!(lp_album[0]["idInGroup"], 1);
        assert_eq!(lp_album[0]["totalItemInGroup"], 2);
        assert_eq!(
            lp_album[0]["extMsgProp"],
            r#"{"groupMediaMsg":{"groupLayoutId":"1735141877555"}}"#
        );
        let enc_prm = lp_album[0]["prmE2EE"].as_str().expect("1-1 prmE2EE");
        assert!(!enc_prm.is_empty());

        let grp_album = alice_svc
            .build_group_payload_for_kind(
                "9001",
                &CachedGroupSendKind::Photo {
                    uploaded: uploaded.clone(),
                    desc: String::new(),
                    e2esession_b64: Some(media_sess_b64),
                    ttl: 0,
                    properties: None,
                    group_layout: Some(gl),
                },
            )
            .unwrap();
        assert_eq!(grp_album["groupLayoutId"], "1735141877555");
        assert_eq!(grp_album["isGroupLayout"], 1);
        assert_eq!(grp_album["idInGroup"], 1);
        assert_eq!(grp_album["totalItemInGroup"], 2);
        assert_eq!(
            grp_album["extMsgProp"],
            r#"{"groupMediaMsg":{"groupLayoutId":"1735141877555"}}"#
        );
        let grp_enc_prm = grp_album["prmE2EE"].as_str().expect("group prmE2EE");
        assert!(!grp_enc_prm.is_empty());

        assert!(
            alice_svc
                .send_uploaded_photo_with_properties(
                    "   ",
                    &uploaded,
                    "",
                    None,
                    0,
                    None,
                    Some(props.clone()),
                )
                .await
                .is_err()
        );
        assert!(
            alice_svc
                .send_group_photo_with_properties("   ", &uploaded, "", None, 0, None, Some(props))
                .await
                .is_err()
        );

        alice_ws.stop();
        bob_ws.stop();
    }

    #[tokio::test]
    async fn request_next_offline_page_is_monotonic_and_sync_advertised_sends_first_true_with_cursor()
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = Arc::new(Mutex::new(Vec::<(u16, u8, serde_json::Value)>::new()));
        let captured_srv = Arc::clone(&captured);

        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req_buf = [0u8; 4096];
            let n = sock.read(&mut req_buf).await.unwrap();
            let req = String::from_utf8_lossy(&req_buf[..n]).to_string();
            let ws_key = req
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("sec-websocket-key")
                        .then(|| v.trim().to_string())
                })
                .unwrap();
            let accept = sha1_ws_accept(&ws_key);
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();

            let key_frame =
                zalo_proto::ws::encode_ws_frame(1, 1, 1, &serde_json::json!({ "key": "k" }))
                    .unwrap();
            write_mock_ws_binary(&mut sock, &key_frame).await;

            loop {
                let Some((opcode, payload)) = read_mock_ws_frame(&mut sock).await else {
                    break;
                };
                if opcode == 0x8 {
                    break;
                }
                if opcode == 0x2 && payload.len() >= 4 {
                    let cmd = u16::from_le_bytes([payload[1], payload[2]]);
                    let sub_cmd = payload[3];
                    if cmd != 2 {
                        let body: serde_json::Value =
                            serde_json::from_slice(&payload[4..]).unwrap_or_default();
                        captured_srv.lock().unwrap().push((cmd, sub_cmd, body));
                    }
                    if captured_srv.lock().unwrap().len() >= 5 {
                        break;
                    }
                }
            }
        });

        let db = ZaloDb::open_in_memory().unwrap();
        db.set_kv("ws_q_515_0", "100").unwrap();
        db.set_kv("ws_q_715_0", "0").unwrap();
        db.set_kv("ws_q_517_0", "0").unwrap();
        db.set_kv("ws_q_513_0", "cur-9").unwrap();

        let client = test_client_for_uid("999999", "http://127.0.0.1:1", DEFAULT_API_TYPE);
        let ws = test_ws_handle_with_url(&client, &format!("ws://{addr}/ws"));
        let svc = E2eeService::new(db.clone(), client, ws.clone());
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;

        assert!(!svc.request_next_offline_page(515, 0, true, Some("0")).unwrap());
        assert_eq!(db.get_kv("ws_q_515_0").unwrap().as_deref(), Some("100"));

        assert!(!svc.request_next_offline_page(515, 0, false, Some(" 0 ")).unwrap());
        assert_eq!(db.get_kv("ws_q_515_0").unwrap().as_deref(), Some("100"));

        assert!(svc.request_next_offline_page(515, 0, true, Some("99")).unwrap());
        assert_eq!(db.get_kv("ws_q_515_0").unwrap().as_deref(), Some("100"));

        assert!(svc.request_next_offline_page(515, 0, true, Some("100")).unwrap());
        assert_eq!(db.get_kv("ws_q_515_0").unwrap().as_deref(), Some("100"));

        assert!(svc.request_next_offline_page(515, 0, true, Some("101")).unwrap());
        assert_eq!(db.get_kv("ws_q_515_0").unwrap().as_deref(), Some("101"));

        assert!(!svc.request_next_offline_page(515, 0, false, Some("100")).unwrap());
        assert_eq!(db.get_kv("ws_q_515_0").unwrap().as_deref(), Some("101"));

        assert!(!svc.request_next_offline_page(515, 0, false, Some("200")).unwrap());
        assert_eq!(db.get_kv("ws_q_515_0").unwrap().as_deref(), Some("200"));

        assert!(!svc.request_next_offline_page(513, 0, false, Some("cur-8")).unwrap());
        assert_eq!(db.get_kv("ws_q_513_0").unwrap().as_deref(), Some("cur-9"));
        assert!(!svc.request_next_offline_page(513, 0, false, Some("cur-10")).unwrap());
        assert_eq!(db.get_kv("ws_q_513_0").unwrap().as_deref(), Some("cur-10"));

        assert!(!svc.request_next_offline_page(517, 0, false, Some("55")).unwrap());
        assert_eq!(db.get_kv("ws_q_517_0").unwrap().as_deref(), Some("55"));

        let sent = svc
            .sync_advertised_offline_queues(&[(515, 0), (715, 0)])
            .unwrap();
        assert_eq!(sent, 2);

        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), srv).await;
        ws.stop();

        let frames = captured.lock().unwrap().clone();
        assert_eq!(frames.len(), 5);
        assert_eq!(frames[3].0, 515);
        assert_eq!(frames[3].1, 0);
        assert_eq!(frames[3].2["first"], true);
        assert_eq!(frames[3].2["lastId"], "200");
        assert_eq!(frames[4].0, 715);
        assert_eq!(frames[4].1, 0);
        assert_eq!(frames[4].2["first"], true);
        assert_eq!(frames[4].2["lastId"], "1");
    }

    #[tokio::test]
    async fn sync_advertised_control_priority_and_deferred_cursor_commit_sub_cmd_isolation() {
        async fn spawn_capture_server(
            expected_frames: usize,
        ) -> (
            std::net::SocketAddr,
            Arc<Mutex<Vec<(u16, u8, serde_json::Value)>>>,
            tokio::task::JoinHandle<()>,
        ) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let captured = Arc::new(Mutex::new(Vec::<(u16, u8, serde_json::Value)>::new()));
            let captured_srv = Arc::clone(&captured);
            let srv = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut req_buf = [0u8; 4096];
                let n = sock.read(&mut req_buf).await.unwrap();
                let req = String::from_utf8_lossy(&req_buf[..n]).to_string();
                let ws_key = req
                    .lines()
                    .find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("sec-websocket-key")
                            .then(|| v.trim().to_string())
                    })
                    .unwrap();
                let accept = sha1_ws_accept(&ws_key);
                let resp = format!(
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
                sock.flush().await.unwrap();

                let key_frame =
                    zalo_proto::ws::encode_ws_frame(1, 1, 1, &serde_json::json!({ "key": "k" }))
                        .unwrap();
                write_mock_ws_binary(&mut sock, &key_frame).await;

                loop {
                    let Some((opcode, payload)) = read_mock_ws_frame(&mut sock).await else {
                        break;
                    };
                    if opcode == 0x8 {
                        break;
                    }
                    if opcode == 0x2 && payload.len() >= 4 {
                        let cmd = u16::from_le_bytes([payload[1], payload[2]]);
                        let sub_cmd = payload[3];
                        if cmd != 2 {
                            let body: serde_json::Value =
                                serde_json::from_slice(&payload[4..]).unwrap_or_default();
                            captured_srv.lock().unwrap().push((cmd, sub_cmd, body));
                        }
                        if captured_srv.lock().unwrap().len() >= expected_frames {
                            break;
                        }
                    }
                }
            });
            (addr, captured, srv)
        }

        let (web_addr, web_captured, web_srv) = spawn_capture_server(7).await;
        let db = ZaloDb::open_in_memory().unwrap();
        db.set_kv("ws_q_515_0", "100").unwrap();
        db.set_kv("ws_q_515_1", "500").unwrap();

        let web_client = test_client_for_uid("999999", "http://127.0.0.1:1", DEFAULT_API_TYPE);
        let web_ws = test_ws_handle_with_url(&web_client, &format!("ws://{web_addr}/ws"));
        let web_svc = E2eeService::new(db.clone(), web_client, web_ws.clone());
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;

        let web_sent = web_svc
            .sync_advertised_offline_queues(&[(515, 0), (715, 0), (517, 0), (518, 0)])
            .unwrap();
        assert_eq!(web_sent, 4);

        assert!(
            web_svc
                .request_next_offline_page_with_persist(515, 0, true, Some("110"), false)
                .unwrap()
        );
        assert_eq!(db.get_kv("ws_q_515_0").unwrap().as_deref(), Some("100"));

        assert!(
            web_svc
                .request_next_offline_page_with_persist(515, 1, true, Some("110"), false)
                .unwrap()
        );
        assert_eq!(db.get_kv("ws_q_515_1").unwrap().as_deref(), Some("500"));
        {
            let cache = web_svc.inner.cache.lock().unwrap();
            assert_eq!(
                cache.offline_cursors.get(&(515, 0)).map(String::as_str),
                Some("110")
            );
            assert_eq!(
                cache.offline_cursors.get(&(515, 1)).map(String::as_str),
                Some("110")
            );
        }

        assert!(
            !web_svc
                .request_next_offline_page_with_persist(515, 0, true, Some("110"), false)
                .unwrap()
        );
        {
            let cache = web_svc.inner.cache.lock().unwrap();
            assert!(!cache.offline_cursors.contains_key(&(515, 0)));
            assert_eq!(
                cache.offline_cursors.get(&(515, 1)).map(String::as_str),
                Some("110")
            );
        }

        assert!(
            web_svc
                .request_next_offline_page_with_persist(515, 1, true, Some("510"), false)
                .unwrap()
        );
        assert_eq!(db.get_kv("ws_q_515_1").unwrap().as_deref(), Some("500"));

        assert!(
            !web_svc
                .request_next_offline_page_with_persist(515, 0, false, Some("120"), false)
                .unwrap()
        );
        assert_eq!(db.get_kv("ws_q_515_0").unwrap().as_deref(), Some("100"));

        web_svc.commit_offline_queue_cursor(515, 0, Some(" 0 "));
        web_svc.commit_offline_queue_cursor(515, 0, Some("99"));
        assert_eq!(db.get_kv("ws_q_515_0").unwrap().as_deref(), Some("100"));

        web_svc.commit_offline_queue_cursor(515, 0, Some(" 120 "));
        assert_eq!(db.get_kv("ws_q_515_0").unwrap().as_deref(), Some("120"));
        assert_eq!(db.get_kv("ws_q_515_1").unwrap().as_deref(), Some("500"));

        web_svc.commit_offline_queue_cursor(515, 1, Some("510"));
        assert_eq!(db.get_kv("ws_q_515_1").unwrap().as_deref(), Some("510"));
        assert_eq!(db.get_kv("ws_q_515_0").unwrap().as_deref(), Some("120"));

        web_svc.commit_offline_queue_cursor(518, 0, Some("999"));
        web_svc.commit_offline_queue_cursor(519, 0, Some("999"));
        assert!(db.get_kv("ws_q_518_0").unwrap().is_none());
        assert!(db.get_kv("ws_q_519_0").unwrap().is_none());

        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), web_srv).await;
        web_ws.stop();

        let web_frames = web_captured.lock().unwrap().clone();
        assert_eq!(web_frames.len(), 7);
        let web_sync_order: Vec<(u16, u8)> =
            web_frames[..4].iter().map(|(c, s, _)| (*c, *s)).collect();
        assert_eq!(web_sync_order, vec![(517, 0), (515, 0), (715, 0), (518, 0)]);
        assert_eq!((web_frames[4].0, web_frames[4].1), (515, 0));
        assert_eq!(web_frames[4].2["first"], false);
        assert_eq!(web_frames[4].2["lastId"], "110");
        assert_eq!((web_frames[5].0, web_frames[5].1), (515, 1));
        assert_eq!(web_frames[5].2["first"], false);
        assert_eq!(web_frames[5].2["lastId"], "110");
        assert_eq!((web_frames[6].0, web_frames[6].1), (515, 1));
        assert_eq!(web_frames[6].2["first"], false);
        assert_eq!(web_frames[6].2["lastId"], "510");

        let (pc_addr, pc_captured, pc_srv) = spawn_capture_server(5).await;
        let pc_db = ZaloDb::open_in_memory().unwrap();
        let pc_client = test_client_for_uid("111111", "http://127.0.0.1:1", DESKTOP_WIN_API_TYPE);
        let pc_ws = test_ws_handle_with_url(&pc_client, &format!("ws://{pc_addr}/ws"));
        let pc_svc = E2eeService::new(pc_db, pc_client, pc_ws.clone());
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;

        let pc_sent = pc_svc
            .sync_advertised_offline_queues(&[(513, 0), (713, 0), (516, 0), (514, 0), (519, 0)])
            .unwrap();
        assert_eq!(pc_sent, 5);

        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), pc_srv).await;
        pc_ws.stop();

        let pc_frames = pc_captured.lock().unwrap().clone();
        let pc_sync_order: Vec<(u16, u8)> = pc_frames.iter().map(|(c, s, _)| (*c, *s)).collect();
        assert_eq!(
            pc_sync_order,
            vec![(516, 0), (513, 0), (713, 0), (514, 0), (519, 0)]
        );
    }

    #[tokio::test]
    async fn ack_delete_offline_queues_518_519_paginate_up_to_50_pages_and_reset() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = Arc::new(Mutex::new(Vec::<(u16, u8, serde_json::Value)>::new()));
        let captured_srv = Arc::clone(&captured);

        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req_buf = [0u8; 4096];
            let n = sock.read(&mut req_buf).await.unwrap();
            let req = String::from_utf8_lossy(&req_buf[..n]).to_string();
            let ws_key = req
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("sec-websocket-key")
                        .then(|| v.trim().to_string())
                })
                .unwrap();
            let accept = sha1_ws_accept(&ws_key);
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();

            let key_frame =
                zalo_proto::ws::encode_ws_frame(1, 1, 1, &serde_json::json!({ "key": "k" }))
                    .unwrap();
            write_mock_ws_binary(&mut sock, &key_frame).await;

            loop {
                let Some((opcode, payload)) = read_mock_ws_frame(&mut sock).await else {
                    break;
                };
                if opcode == 0x8 {
                    break;
                }
                if opcode == 0x2 && payload.len() >= 4 {
                    let cmd = u16::from_le_bytes([payload[1], payload[2]]);
                    let sub_cmd = payload[3];
                    if cmd != 2 {
                        let body: serde_json::Value =
                            serde_json::from_slice(&payload[4..]).unwrap_or_default();
                        captured_srv.lock().unwrap().push((cmd, sub_cmd, body));
                    }
                    if captured_srv.lock().unwrap().len() >= 61 {
                        break;
                    }
                }
            }
        });

        let db = ZaloDb::open_in_memory().unwrap();
        db.set_kv("ws_q_513_0", "111").unwrap();
        db.set_kv("ws_q_514_0", "222").unwrap();
        db.set_kv("ws_q_518_0", "999").unwrap();
        db.set_kv("ws_q_519_0", "888").unwrap();
        let client = test_client_for_uid("111111", "http://127.0.0.1:1", DESKTOP_WIN_API_TYPE);
        let ws = test_ws_handle_with_url(&client, &format!("ws://{addr}/ws"));
        let svc = E2eeService::new(db.clone(), client, ws.clone());
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;

        svc.sync_offline_queues().unwrap();

        for page in 1..=50 {
            let arg = if page % 2 == 0 { None } else { Some("same-cursor") };
            assert!(
                svc.request_next_offline_page(518, 0, true, arg).unwrap(),
                "518 page {page} should paginate"
            );
        }
        assert!(
            !svc.request_next_offline_page(518, 0, true, Some("same-cursor"))
                .unwrap(),
            "518 page 51 must stop"
        );
        assert!(
            !svc.inner
                .cache
                .lock()
                .unwrap()
                .ack_delete_page_counts
                .contains_key(&(518, 0))
        );

        assert!(svc.request_next_offline_page(519, 0, true, None).unwrap());
        assert!(svc.request_next_offline_page(519, 0, true, Some("1")).unwrap());
        assert_eq!(
            svc.inner
                .cache
                .lock()
                .unwrap()
                .ack_delete_page_counts
                .get(&(519, 0))
                .copied(),
            Some(2)
        );
        assert!(!svc.request_next_offline_page(519, 0, false, Some("1")).unwrap());
        assert!(
            !svc.inner
                .cache
                .lock()
                .unwrap()
                .ack_delete_page_counts
                .contains_key(&(519, 0))
        );

        for _ in 0..3 {
            assert!(svc.request_next_offline_page(519, 0, true, None).unwrap());
        }
        assert_eq!(
            svc.inner
                .cache
                .lock()
                .unwrap()
                .ack_delete_page_counts
                .get(&(519, 0))
                .copied(),
            Some(3)
        );

        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), srv).await;
        ws.stop();

        let frames = captured.lock().unwrap().clone();
        assert_eq!(frames.len(), 61);
        let init_cmds: Vec<(u16, u8)> = frames[..6].iter().map(|(c, s, _)| (*c, *s)).collect();
        assert_eq!(
            init_cmds,
            vec![(516, 0), (513, 0), (713, 0), (514, 0), (518, 0), (519, 0)]
        );
        assert_eq!(frames[1].2["lastId"], "111");
        assert_eq!(frames[3].2["lastId"], "222");
        assert_eq!(frames[4].2["lastId"], 1);
        assert_eq!(frames[5].2["lastId"], 1);

        for frame in &frames[6..56] {
            assert_eq!((frame.0, frame.1), (518, 0));
            assert_eq!(frame.2["first"], false);
            assert_eq!(frame.2["lastId"], "1");
        }
        for frame in &frames[56..61] {
            assert_eq!((frame.0, frame.1), (519, 0));
            assert_eq!(frame.2["first"], false);
            assert_eq!(frame.2["lastId"], "1");
        }
    }

    #[tokio::test]
    async fn clear_group_state_evicts_memory_caches_and_db_records_for_target_group() {
        let db = ZaloDb::open_in_memory().unwrap();
        let client = test_client_for_uid("111111", "http://127.0.0.1:1", DESKTOP_WIN_API_TYPE);
        let ws = test_ws_handle(&client);
        let svc = E2eeService::new(db.clone(), client, ws.clone());
        let now_ms = Utc::now().timestamp_millis();

        db.upsert_e2ee_group_metadata(&StoredE2eeGroupMetadata {
            group_id: "9001".to_string(),
            status: 1,
            sender_key_ready: true,
            updated_at: now_ms,
        })
        .unwrap();
        db.upsert_e2ee_group_metadata(&StoredE2eeGroupMetadata {
            group_id: "9002".to_string(),
            status: 1,
            sender_key_ready: true,
            updated_at: now_ms,
        })
        .unwrap();
        db.store_e2ee_sender_key("9001", "111111", "{}").unwrap();
        db.store_e2ee_sender_key("9002", "111111", "{}").unwrap();

        {
            let mut cache = svc.inner.cache.lock().unwrap();
            for (gid, cid) in [("9001", 10i64), ("9002", 20i64)] {
                let key = (gid.to_string(), cid);
                cache.sent_group_order.push_back(key.clone());
                cache.sent_group_messages.insert(
                    key,
                    CachedGroupSentMessage {
                        group_id: gid.to_string(),
                        client_id: cid,
                        created_at_ms: now_ms,
                        resend_attempts: 0,
                        kind: CachedGroupSendKind::Text {
                            text: "hello".to_string(),
                            ttl: 0,
                        },
                    },
                );
            }
        }
        let _lock_9001 = svc.acquire_ratchet_lock(&sender_key_lock_key("9001", "111111", DEVICE_PC));
        let _lock_9002 = svc.acquire_ratchet_lock(&sender_key_lock_key("9002", "111111", DEVICE_PC));

        svc.clear_group_state("g9001");

        assert!(db.get_e2ee_group_metadata("9001").unwrap().is_none());
        assert!(db.list_e2ee_sender_keys_for_group("9001").unwrap().is_empty());
        assert!(db.get_e2ee_group_metadata("9002").unwrap().is_some());
        assert_eq!(db.list_e2ee_sender_keys_for_group("9002").unwrap().len(), 1);
        {
            let cache = svc.inner.cache.lock().unwrap();
            assert!(!cache.sent_group_messages.contains_key(&("9001".to_string(), 10)));
            assert!(cache.sent_group_messages.contains_key(&("9002".to_string(), 20)));
            assert_eq!(cache.sent_group_order.len(), 1);
        }
        {
            let locks = svc.inner.ratchet_locks.lock().unwrap();
            assert!(!locks.contains_key(&sender_key_lock_key("9001", "111111", DEVICE_PC)));
            assert!(locks.contains_key(&sender_key_lock_key("9002", "111111", DEVICE_PC)));
        }
        ws.stop();
    }
}
