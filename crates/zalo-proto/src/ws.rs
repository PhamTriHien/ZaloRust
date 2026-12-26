use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use chrono::Utc;
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use http::HeaderValue;
use percent_encoding::percent_decode_str;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio_websockets::{
    ClientBuilder, CloseCode, Config, Connector, Limits, MaybeTlsStream, Message, WebSocketStream,
};

pub use crate::api::e2ee::E2eeInitDeviceEntry;
use crate::crypto;
use crate::error::{Result, ZaloError};
use crate::http::{ZaloHttp, ensure_rustls_provider};
use crate::models::{
    ControlSyncEvent, DeleteMessageEvent, DeliveredEvent, FriendEvent, GroupEvent,
    InteractiveFileAction, RawZaloMessage, ReactionEvent, SeenEvent, SocketSettings, ThreadType,
    TypingEvent, UndoEvent, UploadDoneData, WsQueueCmd, ZaloMessage, is_delete_message,
    is_undo_message, split_raw_messages,
};

/// Shared registry mapping pending upload `fileId`s to WS `file_done` completion waiters.
pub type UploadCallbacksMap = Arc<Mutex<HashMap<String, oneshot::Sender<UploadDoneData>>>>;

/// Bounded-TTL cache of `file_done` events that arrived before HTTP upload returned `fileId`.
pub type CompletedUploadsMap = Arc<Mutex<HashMap<String, (Instant, UploadDoneData)>>>;

const COMPLETED_UPLOAD_TTL: Duration = Duration::from_secs(120);
const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const WS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const WS_STABLE_CONNECTION_DURATION: Duration = Duration::from_secs(15);
const MAX_TRANSIENT_WS_RETRIES: u32 = 4;
const MAX_SERVER_WS_RETRIES: u32 = 6;
const QUEUE_STATUS_CMDS: &[u16] = &[501, 510, 521, 511, 710, 711];

/// Standard Zalo WebSocket close codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseReason {
    ManualClosure,
    AbnormalClosure,
    DuplicateConnection,
    KickConnection,
    Other(u16),
}

impl From<u16> for CloseReason {
    fn from(code: u16) -> Self {
        match code {
            1000 => Self::ManualClosure,
            1006 => Self::AbnormalClosure,
            3000 => Self::DuplicateConnection,
            3003 => Self::KickConnection,
            other => Self::Other(other),
        }
    }
}

impl CloseReason {
    pub fn code(self) -> u16 {
        match self {
            Self::ManualClosure => 1000,
            Self::AbnormalClosure => 1006,
            Self::DuplicateConnection => 3000,
            Self::KickConnection => 3003,
            Self::Other(c) => c,
        }
    }
}

/// Parsed queue metadata entry from a WebSocket `queueStatus` payload map.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WsQueueStatusEntry {
    pub last_id: Option<String>,
    pub ids: Vec<String>,
    pub evict: bool,
}

/// Entry from a WebSocket `cmd=533` push identifying a missed message to fetch via `cmd=570`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsHasMessageId {
    pub action_id: String,
    pub msg_id: String,
}

/// Real-time events emitted by the Zalo WebSocket listener.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum WsEvent {
    Connected,
    Disconnected {
        code: u16,
        reason: String,
    },
    Closed {
        code: u16,
        reason: String,
    },
    Error(String),
    CipherKey(String),
    QueueCommands {
        q_cmds: Vec<WsQueueCmd>,
        ctrl_q_cmds: Vec<WsQueueCmd>,
        bk_cmds: HashMap<String, String>,
    },
    HasMessages {
        queue_id: serde_json::Value,
        cmd: u16,
        sub_cmd: u8,
        ids: Vec<WsHasMessageId>,
    },
    Message(ZaloMessage),
    OldMessagesPage {
        thread_type: ThreadType,
        cmd: u16,
        sub_cmd: u8,
        error_code: i64,
        messages: Vec<ZaloMessage>,
        undos: Vec<UndoEvent>,
        deletes: Vec<DeleteMessageEvent>,
        more: bool,
        last_action_id: Option<String>,
        queue_last_id: Option<String>,
        reset_last_action_id: Option<String>,
        queue_ids: Vec<String>,
        evict: bool,
        oa_thread_ids: Vec<String>,
        clear_unreads: Vec<(String, i32, String)>,
    },
    QueueStatusUpdated {
        cmd: u16,
        sub_cmd: u8,
        last_id: Option<String>,
        ids: Vec<String>,
        evict: bool,
    },
    Undo(UndoEvent),
    Delete(Vec<DeleteMessageEvent>),
    Reaction(ReactionEvent),
    OldReactions {
        sub_cmd: u8,
        reactions: Vec<ReactionEvent>,
        is_group: bool,
        more: bool,
        last_action_id: Option<String>,
    },
    ControlQueuePage {
        sub_cmd: u8,
        last_action_id: Option<String>,
        has_more: bool,
    },
    Typing(TypingEvent),
    PresenceUpdate {
        uid: String,
        last_online_ms: i64,
    },
    SeenMessages(Vec<SeenEvent>),
    DeliveredMessages(Vec<DeliveredEvent>),
    UploadAttachment(UploadDoneData),
    FriendEvent(FriendEvent),
    GroupEvent(GroupEvent),
    ControlSync(ControlSyncEvent),
    InteractiveFileActions(Vec<InteractiveFileAction>),
    E2eeMessages {
        cmd: u16,
        sub_cmd: u8,
        is_group: bool,
        items: Vec<serde_json::Value>,
        more: bool,
        last_action_id: Option<String>,
    },
    E2eeControlSessions {
        cmd: u16,
        sub_cmd: u8,
        items: Vec<crate::models::E2eeSessionControlItem>,
        more: bool,
        last_action_id: Option<String>,
    },
    E2eeDeliveryAcks {
        cmd: u16,
        sub_cmd: u8,
        is_group: bool,
        items: Vec<serde_json::Value>,
        more: bool,
        last_action_id: Option<String>,
    },
    ZCloudPush(serde_json::Value),
    ZCloudNeedVerify(serde_json::Value),
    ZCloudDoneMigrate(serde_json::Value),
    DuplicateConnection,
}

/// Configuration passed when opening a [`WsHandle`] listener.
#[derive(Debug, Clone)]
pub struct WsConfig {
    pub uid: String,
    pub urls: Vec<String>,
    pub socket_settings: SocketSettings,
    pub self_listen: bool,
    pub retry_on_close: bool,
}

const WS_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

type ReqWaiterKey = (u16, String);
type ReqWaitersMap = Arc<Mutex<HashMap<ReqWaiterKey, oneshot::Sender<Result<serde_json::Value>>>>>;

enum OutgoingCommand {
    SendFrame {
        version: u8,
        cmd: u16,
        sub_cmd: u8,
        data: serde_json::Value,
        require_req_id: bool,
    },
    Stop,
}

/// Active handle to a running Zalo WebSocket listener task.
#[derive(Clone)]
pub struct WsHandle {
    cmd_tx: mpsc::UnboundedSender<OutgoingCommand>,
    stop_tx: Arc<watch::Sender<bool>>,
    req_seq: Arc<AtomicU64>,
    req_waiters: ReqWaitersMap,
}

impl WsHandle {
    /// Starts the WebSocket connection loop and returns `(WsHandle, UnboundedReceiver<WsEvent>)`.
    pub fn connect(
        http: ZaloHttp,
        config: WsConfig,
        upload_callbacks: UploadCallbacksMap,
    ) -> Result<(Self, mpsc::UnboundedReceiver<WsEvent>)> {
        Self::connect_with_completed(
            http,
            config,
            upload_callbacks,
            Arc::new(Mutex::new(HashMap::new())),
        )
    }

    /// Starts the WebSocket connection loop using a shared early-`file_done` cache.
    pub fn connect_with_completed(
        http: ZaloHttp,
        config: WsConfig,
        upload_callbacks: UploadCallbacksMap,
        completed_uploads: CompletedUploadsMap,
    ) -> Result<(Self, mpsc::UnboundedReceiver<WsEvent>)> {
        if config.urls.is_empty() {
            return Err(ZaloError::WebSocket(
                "No WebSocket URLs present in loginInfo.zpw_ws".into(),
            ));
        }

        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (stop_tx, stop_rx) = watch::channel(false);
        let req_seq = Arc::new(AtomicU64::new(1));
        let req_waiters: ReqWaitersMap = Arc::new(Mutex::new(HashMap::new()));
        let handle = Self {
            cmd_tx,
            stop_tx: Arc::new(stop_tx),
            req_seq: Arc::clone(&req_seq),
            req_waiters: Arc::clone(&req_waiters),
        };

        tokio::spawn(run_ws_loop(
            http,
            config,
            upload_callbacks,
            completed_uploads,
            event_tx,
            cmd_rx,
            stop_rx,
            req_seq,
            req_waiters,
        ));

        Ok((handle, event_rx))
    }

    /// Gracefully stops the WebSocket connection and disables reconnection.
    pub fn stop(&self) {
        let _ = self.stop_tx.send(true);
        let _ = self.cmd_tx.send(OutgoingCommand::Stop);
    }

    /// Requests an offline queue page over WebSocket (`cmd = 510`/`511`/`610`/`611`, `sub_cmd = 0`/`1`),
    /// optionally passing up to 10 deduplicated non-empty `preIds` (omitted for `518`/`519`).
    pub fn request_offline_queue_with_pre_ids(
        &self,
        cmd: u16,
        sub_cmd: u8,
        first: bool,
        last_id: Option<&str>,
        pre_ids: &[String],
    ) -> Result<()> {
        let last_val = match last_id.map(str::trim).filter(|s| !s.is_empty() && *s != "0") {
            Some(id) => serde_json::Value::String(id.to_string()),
            None if matches!(cmd, 518 | 519) => serde_json::json!(1),
            None => serde_json::Value::String("1".to_string()),
        };
        let clean_pre_ids = if matches!(cmd, 518 | 519) {
            Vec::new()
        } else {
            let mut seen = HashSet::new();
            let mut out = Vec::with_capacity(pre_ids.len().min(10));
            for raw in pre_ids {
                let trimmed = raw.trim();
                if !trimmed.is_empty() && trimmed != "0" && seen.insert(trimmed) {
                    out.push(trimmed.to_string());
                    if out.len() >= 10 {
                        break;
                    }
                }
            }
            out
        };
        let data = serde_json::json!({
            "first": first,
            "lastId": last_val,
            "preIds": clean_pre_ids,
        });
        self.send_raw(1, cmd, sub_cmd, data, true)
    }

    /// Requests an offline queue page over WebSocket (`cmd = 510`/`511`/`610`/`611`, `sub_cmd = 0`/`1`).
    pub fn request_offline_queue(
        &self,
        cmd: u16,
        sub_cmd: u8,
        first: bool,
        last_id: Option<&str>,
    ) -> Result<()> {
        self.request_offline_queue_with_pre_ids(cmd, sub_cmd, first, last_id, &[])
    }

    /// Requests historical messages (`cmd 510` for User, `cmd 511` for Group) over the WebSocket.
    pub fn request_old_messages(
        &self,
        thread_type: ThreadType,
        last_msg_id: Option<&str>,
    ) -> Result<()> {
        let cmd = match thread_type {
            ThreadType::User => 510,
            ThreadType::Group => 511,
        };
        self.request_offline_queue(cmd, 1, true, last_msg_id)
    }

    /// Requests historical reactions (`cmd 610` for User, `cmd 611` for Group) over the WebSocket.
    pub fn request_old_reactions(
        &self,
        thread_type: ThreadType,
        last_action_id: Option<&str>,
    ) -> Result<()> {
        let cmd = match thread_type {
            ThreadType::User => 610,
            ThreadType::Group => 611,
        };
        self.request_offline_queue(cmd, 1, true, last_action_id)
    }

    /// Sends an active/foreground presence ping (`cmd = 4, subCmd = 1`).
    pub async fn send_ping_active(&self, status: u8) -> Result<()> {
        let data = serde_json::json!({
            "at": status,
            "reqId": "cmd_4",
        });
        self.send_raw(1, 4, 1, data, false)
    }

    /// Requests message delivery/seen status over WebSocket (`cmd = 575` User / `576` Group, `subCmd = 0`).
    ///
    /// For `ThreadType::Group`, `ids` are group member UIDs (`seen`/`deliver` message-ID watermarks
    /// per member come back in `statusInfos`). For `ThreadType::User`, `ids` may be empty.
    pub async fn request_status_msg(
        &self,
        thread_id: &str,
        thread_type: ThreadType,
        ids: &[String],
    ) -> Result<serde_json::Value> {
        let is_group = thread_type == ThreadType::Group;
        let clean_tid = if is_group {
            thread_id.trim().trim_start_matches('g')
        } else {
            thread_id.trim()
        };
        if clean_tid.is_empty() || (is_group && ids.is_empty()) {
            return Err(ZaloError::InvalidArgument(
                "thread_id (and group member ids for groups) cannot be empty for request_status_msg"
                    .into(),
            ));
        }
        let cmd = if is_group { 576 } else { 575 };
        let data = if is_group {
            serde_json::json!({ "data": [{ "tId": clean_tid, "ids": ids }] })
        } else {
            serde_json::json!({ "data": [{ "tId": clean_tid }] })
        };
        self.request_and_wait(1, cmd, 0, data).await
    }

    /// Requests last delivered/seen timestamps (`cmd = 577, subCmd = 0`).
    pub async fn request_last_deliver_seen(
        &self,
        oneone: &[String],
        group: &[String],
    ) -> Result<serde_json::Value> {
        let clean_group: Vec<&str> = group
            .iter()
            .map(|id| id.trim().trim_start_matches('g'))
            .filter(|id| !id.is_empty())
            .collect();
        let data = serde_json::json!({
            "oneone": oneone,
            "group": clean_group,
        });
        self.request_and_wait(1, 577, 0, data).await
    }

    /// Requests last seen reaction state (`cmd = 614, subCmd = 0`).
    pub async fn request_last_seen_react(
        &self,
        oneone: &[String],
        group: &[String],
    ) -> Result<serde_json::Value> {
        let clean_group: Vec<&str> = group
            .iter()
            .map(|id| id.trim().trim_start_matches('g'))
            .filter(|id| !id.is_empty())
            .collect();
        let data = serde_json::json!({
            "oneone": oneone,
            "group": clean_group,
        });
        self.request_and_wait(1, 614, 0, data).await
    }

    /// Pulls missed interactive file actions over WebSocket (`cmd = 537, subCmd = 0`).
    pub async fn pull_interactive_file_actions(
        &self,
        last_id: i64,
        max_item: u32,
    ) -> Result<(Vec<InteractiveFileAction>, bool)> {
        let data = serde_json::json!({
            "lastId": last_id,
            "maxItem": max_item,
        });
        let resp = self.request_and_wait(1, 537, 0, data).await?;
        Ok(parse_pull_interactive_file_actions_response(&resp))
    }

    /// Sends a mobile message sync request over WebSocket (`cmd = 590, subCmd = 0`).
    pub async fn send_mobile_sync_request(
        &self,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let data = serde_json::json!({
            "data": payload,
        });
        self.request_and_wait(1, 590, 0, data).await
    }

    /// Acknowledges/deletes a mobile sync session over WebSocket (`cmd = 591, subCmd = 0`).
    pub async fn ack_delete_sync_session(
        &self,
        sync_id: &str,
        to_device: i32,
        reason: i32,
    ) -> Result<serde_json::Value> {
        let clean_sync_id = sync_id.trim();
        if clean_sync_id.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "sync_id cannot be empty for ack_delete_sync_session".into(),
            ));
        }
        let data = serde_json::json!({
            "data": {
                "syncId": clean_sync_id,
                "toDevice": to_device,
                "reason": reason,
            },
        });
        self.request_and_wait(1, 591, 0, data).await
    }

    /// Requests mobile device wakeup for message sync (`cmd = 592, subCmd = 0`).
    pub async fn request_mobile_wakeup(
        &self,
        sync_id: &str,
        to_device: i32,
    ) -> Result<serde_json::Value> {
        let clean_sync_id = sync_id.trim();
        if clean_sync_id.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "sync_id cannot be empty for request_mobile_wakeup".into(),
            ));
        }
        let data = serde_json::json!({
            "syncId": clean_sync_id,
            "toDevice": to_device,
        });
        self.request_and_wait(1, 592, 0, data).await
    }

    /// Submits E2EE identity, signed prekey, and OPKs (`cmd = 540, subCmd = 0`).
    pub async fn e2ee_submit_bundle(
        &self,
        del_ss: i32,
        bundle: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let data = serde_json::json!({
            "data": {
                "delSS": del_ss,
                "key": bundle,
            },
        });
        self.request_and_wait(1, 540, 0, data).await
    }

    /// Queries prekey bundles for recipient UID(s)/device(s) (`cmd = 541, subCmd = 0`).
    pub async fn e2ee_get_bundle(
        &self,
        uids: Vec<serde_json::Value>,
        is_reinit: i32,
        msg_info_noti: i32,
        is_auto_upgrade: i32,
    ) -> Result<serde_json::Value> {
        let data = serde_json::json!({
            "data": {
                "uids": uids,
                "isReInit": is_reinit,
                "msgInfoNoti": msg_info_noti,
                "isAutoUpgrade": is_auto_upgrade,
            },
        });
        self.request_and_wait(1, 541, 0, data).await
    }

    /// Replenishes E2EE one-time prekeys (`cmd = 542, subCmd = 0`).
    pub async fn e2ee_submit_prekeys(
        &self,
        device_id: i32,
        reg_id: u32,
        op_keys: Vec<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let data = serde_json::json!({
            "data": {
                "deviceId": device_id,
                "id": reg_id,
                "opKeys": op_keys,
            },
        });
        self.request_and_wait(1, 542, 0, data).await
    }

    /// Sends 1-1 E2EE session initialization payloads (`cmd = 543, subCmd = 0`).
    pub async fn e2ee_init_session(
        &self,
        init_type: i32,
        uid_to: &str,
        entries: Vec<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let data = serde_json::json!({
            "data": {
                "type": init_type,
                "uidTo": uid_to.trim(),
                "data": entries,
            },
        });
        self.request_and_wait(1, 543, 0, data).await
    }

    /// Sends 1-1 E2EE session init acknowledgement (`cmd = 544, subCmd = 0`).
    pub async fn e2ee_ack_init_session(
        &self,
        ack_type: i32,
        uid_to: &str,
        entries: Vec<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let data = serde_json::json!({
            "data": {
                "type": ack_type,
                "uidTo": uid_to.trim(),
                "data": entries,
            },
        });
        self.request_and_wait(1, 544, 0, data).await
    }

    /// Acknowledges processed E2EE session control items (`cmd = 545, subCmd = 1`).
    pub async fn e2ee_done_process_session(
        &self,
        info: Vec<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let data = serde_json::json!({
            "data": {
                "queueName": "",
                "info": info,
            },
        });
        self.request_and_wait(1, 545, 1, data).await
    }

    /// Notifies peers that our E2EE key was rotated/deleted (`cmd = 547, subCmd = 0`).
    pub async fn e2ee_delete_key(
        &self,
        key_id: u32,
        uids: &[String],
        ts_ms: i64,
    ) -> Result<serde_json::Value> {
        let data = serde_json::json!({
            "data": {
                "keyId": key_id,
                "uids": uids,
                "ts": ts_ms,
            },
        });
        self.request_and_wait(1, 547, 0, data).await
    }

    /// Deletes processed E2EE offline ACK entries (`cmd = 557` 1-1 or `558` Group, `subCmd = 1`).
    pub async fn e2ee_delete_queue_ack(
        &self,
        is_group: bool,
        delivereds: Vec<serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let cmd = if is_group { 558 } else { 557 };
        let data = serde_json::json!({
            "data": {
                "delivereds": delivereds,
            },
        });
        self.request_and_wait(1, cmd, 1, data).await
    }

    /// Checks whether UIDs support 1-1 E2EE (`cmd = 560, subCmd = 0`).
    pub async fn e2ee_check_compatible(&self, uids: &[String]) -> Result<serde_json::Value> {
        let data = serde_json::json!({
            "data": {
                "uids": uids,
            },
        });
        self.request_and_wait(1, 560, 0, data).await
    }

    /// Lists E2EE-enabled 1-1 threads (`cmd = 563, subCmd = 0`).
    pub async fn e2ee_get_list_user_e2ee(
        &self,
        first: bool,
        last_id: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value> {
        let mut inner = serde_json::Map::new();
        inner.insert("reqIid".into(), serde_json::json!(1));
        inner.insert("first".into(), serde_json::json!(first));
        if let Some(lid) = last_id {
            inner.insert("lastId".into(), lid.clone());
        }
        let data = serde_json::json!({
            "data": inner,
        });
        self.request_and_wait(1, 563, 0, data).await
    }

    /// Queries the server's registered E2EE `keyId` for this platform (`cmd = 564, subCmd = 0`).
    pub async fn e2ee_get_key_id(&self, platform_type: i32) -> Result<serde_json::Value> {
        let data = serde_json::json!({
            "data": {
                "platformType": platform_type,
            },
        });
        self.request_and_wait(1, 564, 0, data).await
    }

    /// Disables 1-1 E2EE with `dest_id` (`cmd = 580, subCmd = 0`).
    pub async fn e2ee_disable(
        &self,
        dest_id: &str,
        sub_devices: &[i32],
        id: &str,
        reason: i32,
        device_uids: Vec<serde_json::Value>,
        forward: bool,
    ) -> Result<serde_json::Value> {
        let data = serde_json::json!({
            "data": {
                "destId": dest_id.trim(),
                "subDevices": sub_devices,
                "id": id,
                "reason": reason,
                "deviceUids": device_uids,
                "forward": forward,
            },
        });
        self.request_and_wait(1, 580, 0, data).await
    }

    /// Checks whether group members support Group E2EE (`cmd = 562, subCmd = 0`).
    pub async fn check_e2ee_group_compatible(
        &self,
        group_id: &str,
        uids: &[String],
        enable: bool,
    ) -> Result<serde_json::Value> {
        let clean_gid = clean_ws_group_id(group_id)?;
        let data = serde_json::json!({
            "data": {
                "uids": uids,
                "groupId": clean_gid,
                "enableEE": if enable { 1 } else { 0 },
            },
        });
        self.request_and_wait(1, 562, 0, data).await
    }

    /// Sends Group E2EE session initialization / sender-key distribution payloads (`cmd = 561, subCmd = 0`).
    pub async fn send_e2ee_group_init(
        &self,
        group_id: &str,
        to_uid: &str,
        init_type: i32,
        entries: &[E2eeInitDeviceEntry],
    ) -> Result<serde_json::Value> {
        let clean_gid = clean_ws_group_id(group_id)?;
        let clean_to_uid = to_uid.trim();
        if clean_to_uid.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing to_uid for send_e2ee_group_init".into(),
            ));
        }
        let data = serde_json::json!({
            "data": {
                "type": init_type,
                "uidTo": clean_to_uid,
                "data": entries,
                "tId": clean_gid,
            },
        });
        self.request_and_wait(1, 561, 0, data).await
    }

    /// Reports Group E2EE session init decryption failure (`cmd = 559, subCmd = 0`).
    pub async fn send_e2ee_group_init_failed_ack(
        &self,
        group_id: &str,
        to_uid: &str,
        to_device_id: &str,
        ts: i64,
        err: i32,
    ) -> Result<serde_json::Value> {
        let clean_gid = clean_ws_group_id(group_id)?;
        let clean_to_uid = to_uid.trim();
        if clean_to_uid.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing to_uid for send_e2ee_group_init_failed_ack".into(),
            ));
        }
        let data = serde_json::json!({
            "data": {
                "groupId": clean_gid,
                "uidTo": clean_to_uid,
                "toDeviceId": to_device_id.trim(),
                "ts": ts.to_string(),
                "err": err,
            },
        });
        self.request_and_wait(1, 559, 0, data).await
    }

    /// Acknowledges stale Group E2EE sessions (`cmd = 546, subCmd = 0`).
    pub async fn send_e2ee_group_sessions_stale_ack(
        &self,
        group_ids: &[String],
        ts: i64,
    ) -> Result<serde_json::Value> {
        let clean_gids: Vec<&str> = group_ids
            .iter()
            .filter_map(|id| clean_ws_group_id(id).ok())
            .collect();
        if clean_gids.is_empty() {
            return Err(ZaloError::InvalidArgument(
                "Missing group_ids for send_e2ee_group_sessions_stale_ack".into(),
            ));
        }
        let data = serde_json::json!({
            "data": {
                "groupIds": clean_gids,
                "ts": ts.to_string(),
            },
        });
        self.request_and_wait(1, 546, 0, data).await
    }

    /// Downgrades / disables Group E2EE for `group_id` (`cmd = 582, subCmd = 0`).
    pub async fn downgrade_e2ee_group(
        &self,
        group_id: &str,
        registration_id: i64,
        reason: Option<i32>,
    ) -> Result<serde_json::Value> {
        let clean_gid = clean_ws_group_id(group_id)?;
        let data = serde_json::json!({
            "data": {
                "destId": clean_gid,
                "id": registration_id,
                "reason": reason.unwrap_or(0),
            },
        });
        self.request_and_wait(1, 582, 0, data).await
    }

    /// Fetches PC-to-Mobile message backup retention config (`cmd = 634, subCmd = 0`).
    pub async fn backup_get_configs(&self) -> Result<serde_json::Value> {
        self.request_and_wait(1, 634, 0, serde_json::json!({})).await
    }

    /// Fetches PC-to-Mobile message backup metadata (`cmd = 632, subCmd = 0`).
    pub async fn backup_get_metadata(&self) -> Result<serde_json::Value> {
        self.request_and_wait(1, 632, 0, serde_json::json!({})).await
    }

    /// Creates a new PC-to-Mobile backup session (`cmd = 631, subCmd = 0`).
    pub async fn backup_create_session(&self) -> Result<serde_json::Value> {
        self.request_and_wait(1, 631, 0, serde_json::json!({})).await
    }

    /// Initializes a PC-to-Mobile backup upload (`cmd = 630, subCmd = 0`).
    pub async fn backup_init(&self, init_data: serde_json::Value) -> Result<serde_json::Value> {
        self.request_and_wait(1, 630, 0, serde_json::json!({ "data": init_data }))
            .await
    }

    /// Signals the mobile phone to start restoring from the uploaded PC backup (`cmd = 633, subCmd = 0`).
    pub async fn backup_signal_restore(&self) -> Result<serde_json::Value> {
        self.request_and_wait(1, 633, 0, serde_json::json!({})).await
    }

    async fn request_and_wait(
        &self,
        version: u8,
        cmd: u16,
        sub_cmd: u8,
        mut data: serde_json::Value,
    ) -> Result<serde_json::Value> {
        let seq = self.req_seq.fetch_add(1, Ordering::Relaxed);
        let req_id = format!("req_{seq}");
        if let Some(obj) = data.as_object_mut() {
            obj.insert("reqId".to_string(), serde_json::Value::String(req_id.clone()));
        }
        let key = (cmd, req_id);
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self.req_waiters.lock().unwrap_or_else(|e| e.into_inner());
            guard.insert(key.clone(), tx);
        }
        if let Err(err) = self.send_raw(version, cmd, sub_cmd, data, false) {
            let mut guard = self.req_waiters.lock().unwrap_or_else(|e| e.into_inner());
            guard.remove(&key);
            return Err(err);
        }
        match tokio::time::timeout(WS_REQUEST_TIMEOUT, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(ZaloError::WebSocket("WebSocket response channel closed".into())),
            Err(_) => {
                let mut guard = self.req_waiters.lock().unwrap_or_else(|e| e.into_inner());
                guard.remove(&key);
                Err(ZaloError::Timeout(format!(
                    "Timed out waiting for WS response cmd={cmd}"
                )))
            }
        }
    }

    /// Requests missed messages identified by `cmd=533` (`HAS_MSG`) over WebSocket (`cmd=570, subCmd=0`).
    pub fn send_get_msg(
        &self,
        queue_id: &serde_json::Value,
        ids: &[WsHasMessageId],
        last_id: Option<&str>,
    ) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let formatted_ids: Vec<serde_json::Value> = ids
            .iter()
            .filter_map(|entry| {
                let action_id = entry.action_id.trim();
                let msg_id = entry.msg_id.trim();
                if action_id.is_empty() && msg_id.is_empty() {
                    None
                } else {
                    Some(serde_json::json!({
                        "actionId": action_id,
                        "msgId": msg_id,
                    }))
                }
            })
            .collect();
        if formatted_ids.is_empty() {
            return Ok(());
        }
        let resolved_last_id = last_id
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "0")
            .unwrap_or("1");
        let data = serde_json::json!({
            "queueId": queue_id,
            "ids": formatted_ids,
            "lastId": resolved_last_id,
        });
        self.send_raw(1, 570, 0, data, true)
    }

    /// Acknowledges processed offline/missed messages back to the queue (`cmd=532, subCmd=0`).
    pub fn send_verify_msg(
        &self,
        queue_name: &str,
        action_ids: &[String],
        nretry: u32,
    ) -> Result<()> {
        if action_ids.is_empty() {
            return Ok(());
        }
        let formatted_ids: Vec<serde_json::Value> = action_ids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .map(|id| serde_json::json!({ "actionId": id }))
            .collect();
        if formatted_ids.is_empty() {
            return Ok(());
        }
        let data = serde_json::json!({
            "nretry": nretry,
            "queueName": queue_name.trim(),
            "ids": formatted_ids,
        });
        self.send_raw(1, 532, 0, data, true)
    }

    /// Sends a raw binary Zalo WebSocket frame `[version, cmd_lo, cmd_hi, sub_cmd, ...json]`.
    pub fn send_raw(
        &self,
        version: u8,
        cmd: u16,
        sub_cmd: u8,
        data: serde_json::Value,
        require_req_id: bool,
    ) -> Result<()> {
        let _ = &self.req_seq;
        self.cmd_tx
            .send(OutgoingCommand::SendFrame {
                version,
                cmd,
                sub_cmd,
                data,
                require_req_id,
            })
            .map_err(|_| ZaloError::WebSocket("WebSocket listener task is closed".into()))
    }
}

/// Encodes a Zalo WebSocket binary frame `[version, cmd_lo, cmd_hi, sub_cmd, ...json_utf8]`.
pub fn encode_ws_frame(
    version: u8,
    cmd: u16,
    sub_cmd: u8,
    data: &serde_json::Value,
) -> Result<Vec<u8>> {
    let json_bytes = serde_json::to_vec(data)?;
    let cmd_le = cmd.to_le_bytes();
    let mut buf = Vec::with_capacity(4 + json_bytes.len());
    buf.push(version);
    buf.push(cmd_le[0]);
    buf.push(cmd_le[1]);
    buf.push(sub_cmd);
    buf.extend_from_slice(&json_bytes);
    Ok(buf)
}

/// Decodes the 4-byte binary header `[version, cmd_lo, cmd_hi, sub_cmd]`.
pub fn decode_ws_header(bytes: &[u8]) -> Result<(u8, u16, u8)> {
    if bytes.len() < 4 {
        return Err(ZaloError::WebSocket(format!(
            "Invalid WS frame header length: {} (expected >= 4)",
            bytes.len()
        )));
    }
    let version = bytes[0];
    let cmd = u16::from_le_bytes([bytes[1], bytes[2]]);
    let sub_cmd = bytes[3];
    Ok((version, cmd, sub_cmd))
}

#[allow(clippy::too_many_arguments)]
async fn run_ws_loop(
    http: ZaloHttp,
    config: WsConfig,
    upload_callbacks: UploadCallbacksMap,
    completed_uploads: CompletedUploadsMap,
    event_tx: mpsc::UnboundedSender<WsEvent>,
    mut cmd_rx: mpsc::UnboundedReceiver<OutgoingCommand>,
    mut stop_rx: watch::Receiver<bool>,
    req_seq: Arc<AtomicU64>,
    req_waiters: ReqWaitersMap,
) {
    ensure_rustls_provider();

    let mut retry_counts: HashMap<u16, u32> = HashMap::new();
    let mut rotate_idx: usize = 0;

    loop {
        if *stop_rx.borrow() {
            let _ = event_tx.send(WsEvent::Closed {
                code: 1000,
                reason: "Stopped by client".into(),
            });
            break;
        }

        let base_ws_url = &config.urls[rotate_idx.min(config.urls.len() - 1)];
        let ts_str = Utc::now().timestamp_millis().to_string();
        let ws_url = match http.make_url(base_ws_url, &[("t", &ts_str)], true) {
            Ok(u) => u,
            Err(e) => {
                let _ = event_tx.send(WsEvent::Error(format!("Invalid WS URL: {e}")));
                let _ = event_tx.send(WsEvent::Closed {
                    code: 1006,
                    reason: e.to_string(),
                });
                break;
            }
        };

        let uri = match http::Uri::from_str(ws_url.as_str()) {
            Ok(u) => u,
            Err(e) => {
                let _ = event_tx.send(WsEvent::Error(format!("Invalid WS URI: {e}")));
                let _ = event_tx.send(WsEvent::Closed {
                    code: 1006,
                    reason: e.to_string(),
                });
                break;
            }
        };

        let mut builder = build_ws_client_builder(&uri);
        if http.api_version().api_type != crate::version::DESKTOP_WIN_API_TYPE
            && let Ok(val) = HeaderValue::from_str("https://chat.zalo.me")
        {
            builder = builder
                .add_header(http::header::ORIGIN, val)
                .unwrap_or_else(|_| build_ws_client_builder(&uri));
        }
        builder = add_opt_header(builder, http::header::USER_AGENT, http.user_agent());
        builder = add_opt_header(
            builder,
            http::header::ACCEPT_LANGUAGE,
            "en-US,en;q=0.9",
        );
        builder = add_opt_header(builder, http::header::CACHE_CONTROL, "no-cache");
        builder = add_opt_header(builder, http::header::PRAGMA, "no-cache");

        let mut cookie_str = http.cookies().cookie_header_for_url(&ws_url);
        if cookie_str.is_empty() {
            let chat_url = url::Url::parse("https://chat.zalo.me").expect("valid URL");
            cookie_str = http.cookies().cookie_header_for_url(&chat_url);
        }
        if !cookie_str.is_empty() {
            builder = add_opt_header(builder, http::header::COOKIE, &cookie_str);
        }

        let proxy_url = http.proxy_url();
        let connect_res = tokio::select! {
            res = tokio::time::timeout(WS_CONNECT_TIMEOUT, connect_ws_target(&builder, &uri, proxy_url)) => {
                match res {
                    Ok(inner) => inner,
                    Err(_) => Err(format!(
                        "WebSocket connect timed out after {}s",
                        WS_CONNECT_TIMEOUT.as_secs()
                    )),
                }
            }
            _ = stop_rx.changed() => {
                let _ = event_tx.send(WsEvent::Closed {
                    code: 1000,
                    reason: "Stopped by client".into(),
                });
                break;
            }
        };

        let (mut ws_stream, _) = match connect_res {
            Ok(pair) => pair,
            Err(msg) => {
                let _ = event_tx.send(WsEvent::Error(msg.clone()));
                let _ = event_tx.send(WsEvent::Disconnected {
                    code: 1006,
                    reason: msg.clone(),
                });
                if let Some(delay) =
                    next_retry_delay(&config, 1006, &mut retry_counts, &mut rotate_idx)
                    && wait_retry_or_stop(delay, &mut stop_rx).await
                {
                    continue;
                }
                let _ = event_tx.send(WsEvent::Closed {
                    code: 1006,
                    reason: msg,
                });
                break;
            }
        };

        let mut cipher_key: Option<String> = None;
        let ping_ms = config.socket_settings.ping_interval.max(5_000);
        let mut ping_interval = tokio::time::interval(Duration::from_millis(ping_ms));
        ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Consume the immediate first tick; start pinging after cipher_key arrives.
        ping_interval.tick().await;
        let mut ping_active = false;
        let watchdog_timeout = Duration::from_millis(ping_ms) + Duration::from_secs(30);
        let mut last_activity = tokio::time::Instant::now();
        let connect_instant = tokio::time::Instant::now();
        let mut authenticated_at: Option<tokio::time::Instant> = None;

        let mut close_code: u16 = 1006;
        let mut close_reason = String::new();
        let mut duplicate_conn = false;

        loop {
            let watchdog_deadline = last_activity + watchdog_timeout;
            tokio::select! {
                _ = stop_rx.changed() => {
                    close_code = 1000;
                    close_reason = "Manual closure".into();
                    let _ = ws_stream
                        .send(Message::close(Some(CloseCode::NORMAL_CLOSURE), ""))
                        .await;
                    let _ = ws_stream.flush().await;
                    break;
                }
                _ = tokio::time::sleep_until(connect_instant + WS_HANDSHAKE_TIMEOUT), if !ping_active => {
                    let msg = format!(
                        "WebSocket handshake timeout ({}s without CipherKey)",
                        WS_HANDSHAKE_TIMEOUT.as_secs()
                    );
                    let _ = event_tx.send(WsEvent::Error(msg.clone()));
                    close_code = 1006;
                    close_reason = msg;
                    break;
                }
                cmd = cmd_rx.recv(), if ping_active => {
                    match cmd {
                        Some(OutgoingCommand::Stop) | None => {
                            close_code = 1000;
                            close_reason = "Manual closure".into();
                            let _ = ws_stream
                                .send(Message::close(Some(CloseCode::NORMAL_CLOSURE), ""))
                                .await;
                            let _ = ws_stream.flush().await;
                            break;
                        }
                        Some(OutgoingCommand::SendFrame {
                            version,
                            cmd,
                            sub_cmd,
                            mut data,
                            require_req_id,
                        }) => {
                            if require_req_id && let Some(obj) = data.as_object_mut() {
                                let seq = req_seq.fetch_add(1, Ordering::Relaxed);
                                obj.insert(
                                    "reqId".to_string(),
                                    serde_json::Value::String(format!("req_{seq}")),
                                );
                            }
                            match encode_ws_frame(version, cmd, sub_cmd, &data) {
                                Ok(bytes) => {
                                    tracing::debug!(v = version, cmd, sub_cmd, len = bytes.len(), "Sending WS binary frame");
                                    if let Err(e) = ws_stream.send(Message::binary(bytes)).await {
                                        let _ = event_tx.send(WsEvent::Error(format!("WS send error: {e}")));
                                        break;
                                    }
                                    let _ = ws_stream.flush().await;
                                }
                                Err(e) => {
                                    let _ = event_tx.send(WsEvent::Error(format!("WS encode error: {e}")));
                                }
                            }
                        }
                    }
                }
                _ = ping_interval.tick(), if ping_active => {
                    let ping_data = serde_json::json!({
                        "eventId": Utc::now().timestamp_millis(),
                    });
                    if let Ok(bytes) = encode_ws_frame(1, 2, 1, &ping_data) {
                        if let Err(e) = ws_stream.send(Message::binary(bytes)).await {
                            let _ = event_tx.send(WsEvent::Error(format!("WS ping error: {e}")));
                            break;
                        }
                        let _ = ws_stream.flush().await;
                    }
                }
                _ = tokio::time::sleep_until(watchdog_deadline), if ping_active => {
                    let msg = format!(
                        "WebSocket activity watchdog timeout ({}s without frame)",
                        watchdog_timeout.as_secs()
                    );
                    tracing::warn!("{msg}");
                    let _ = event_tx.send(WsEvent::Error(msg.clone()));
                    close_code = 1006;
                    close_reason = msg;
                    break;
                }
                frame = ws_stream.next() => {
                    match frame {
                        Some(Ok(msg)) => {
                            last_activity = tokio::time::Instant::now();
                            if msg.is_ping() {
                                continue;
                            }
                            if msg.is_pong() {
                                continue;
                            }
                            if msg.is_close() {
                                let payload = msg.into_payload();
                                if payload.len() >= 2 {
                                    close_code = u16::from_be_bytes([payload[0], payload[1]]);
                                    close_reason = String::from_utf8_lossy(&payload[2..]).to_string();
                                }
                                break;
                            }
                            if msg.is_binary() {
                                let bytes = msg.into_payload();
                                if let Ok((v, cmd, sub_cmd)) = decode_ws_header(&bytes) {
                                    tracing::debug!(v, cmd, sub_cmd, len = bytes.len(), "Received WS binary frame");
                                }
                                let was_ping_active = ping_active;
                                if let Err(err) = handle_binary_frame_with_waiters(
                                    &bytes,
                                    &config,
                                    &mut cipher_key,
                                    &mut ping_active,
                                    &upload_callbacks,
                                    &completed_uploads,
                                    &event_tx,
                                    &mut duplicate_conn,
                                    &mut retry_counts,
                                    Some(&req_waiters),
                                ) {
                                    let _ = event_tx.send(WsEvent::Error(err.to_string()));
                                }
                                if !was_ping_active && ping_active {
                                    authenticated_at = Some(tokio::time::Instant::now());
                                }
                                if duplicate_conn {
                                    close_code = 3000;
                                    close_reason = "Duplicate connection".into();
                                    let _ = ws_stream
                                        .send(Message::close(CloseCode::try_from(3000).ok(), ""))
                                        .await;
                                    let _ = ws_stream.flush().await;
                                    break;
                                }
                            }
                        }
                        Some(Err(err)) => {
                            let msg = format!("WebSocket stream error: {err}");
                            let _ = event_tx.send(WsEvent::Error(msg.clone()));
                            close_reason = msg;
                            break;
                        }
                        None => {
                            break;
                        }
                    }
                }
            }
        }

        if should_reset_retry_counts(authenticated_at, tokio::time::Instant::now()) {
            retry_counts.clear();
        }
        {
            let mut guard = req_waiters.lock().unwrap_or_else(|e| e.into_inner());
            for (_, tx) in guard.drain() {
                let _ = tx.send(Err(ZaloError::WebSocket("WebSocket disconnected".into())));
            }
            guard.shrink_to_fit();
        }
        while let Ok(cmd) = cmd_rx.try_recv() {
            if matches!(cmd, OutgoingCommand::Stop) {
                close_code = 1000;
                close_reason = "Manual closure".into();
            }
        }

        let _ = event_tx.send(WsEvent::Disconnected {
            code: close_code,
            reason: close_reason.clone(),
        });

        if *stop_rx.borrow() || duplicate_conn || close_code == 1000 {
            let _ = event_tx.send(WsEvent::Closed {
                code: close_code,
                reason: close_reason,
            });
            break;
        }

        if let Some(delay) =
            next_retry_delay(&config, close_code, &mut retry_counts, &mut rotate_idx)
            && wait_retry_or_stop(delay, &mut stop_rx).await
        {
            continue;
        }

        let _ = event_tx.send(WsEvent::Closed {
            code: close_code,
            reason: close_reason,
        });
        break;
    }
}

fn build_ws_client_builder(uri: &http::Uri) -> ClientBuilder<'static> {
    ClientBuilder::from_uri(uri.clone())
        .limits(Limits::default().max_payload_len(Some(16 * 1024 * 1024)))
        .config(Config::default().frame_size(256 * 1024))
}

fn add_opt_header<'a>(
    builder: ClientBuilder<'a>,
    name: http::header::HeaderName,
    value: &str,
) -> ClientBuilder<'a> {
    if let Ok(hdr_val) = HeaderValue::from_str(value)
        && !tokio_websockets::client::DISALLOWED_HEADERS.contains(&name)
    {
        return builder.add_header(name, hdr_val).expect("header validated");
    }
    builder
}

struct ParsedProxy {
    scheme: String,
    host: String,
    port: u16,
    credentials: Option<(String, String)>,
}

fn parse_proxy_url(proxy_url: &str) -> std::result::Result<ParsedProxy, String> {
    let parsed =
        url::Url::parse(proxy_url.trim()).map_err(|e| format!("Invalid proxy URL: {e}"))?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "http" => 80,
        "https" => 443,
        "socks5" | "socks5h" => 1080,
        _ => {
            return Err(format!(
                "Unsupported WebSocket proxy scheme '{}'",
                parsed.scheme()
            ));
        }
    };
    let raw_host = parsed
        .host_str()
        .ok_or_else(|| "Proxy URL missing host".to_string())?;
    let host = raw_host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    if host.is_empty() {
        return Err("Proxy URL missing host".to_string());
    }
    let port = parsed.port().unwrap_or(default_port);

    let has_user = !parsed.username().is_empty();
    let has_pass = parsed.password().is_some();
    let credentials = if has_user || has_pass {
        let user = percent_decode_str(parsed.username())
            .decode_utf8()
            .map_err(|e| format!("Invalid UTF-8 proxy username: {e}"))?
            .into_owned();
        let pass = match parsed.password() {
            Some(raw_pass) => percent_decode_str(raw_pass)
                .decode_utf8()
                .map_err(|e| format!("Invalid UTF-8 proxy password: {e}"))?
                .into_owned(),
            None => String::new(),
        };
        Some((user, pass))
    } else {
        None
    };

    Ok(ParsedProxy {
        scheme,
        host,
        port,
        credentials,
    })
}

#[derive(Debug)]
enum ProxyTransportStream {
    Plain(TcpStream),
    Tls(Box<MaybeTlsStream<TcpStream>>),
}

impl AsyncRead for ProxyTransportStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => Pin::new(&mut **s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for ProxyTransportStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => Pin::new(&mut **s).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(&mut **s).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(&mut **s).poll_shutdown(cx),
        }
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_write_vectored(cx, bufs),
            Self::Tls(s) => Pin::new(&mut **s).poll_write_vectored(cx, bufs),
        }
    }

    fn is_write_vectored(&self) -> bool {
        match self {
            Self::Plain(s) => s.is_write_vectored(),
            Self::Tls(s) => s.is_write_vectored(),
        }
    }
}

enum WsSocketStream {
    Direct(Box<WebSocketStream<MaybeTlsStream<TcpStream>>>),
    Proxied(Box<WebSocketStream<MaybeTlsStream<ProxyTransportStream>>>),
}

impl Stream for WsSocketStream {
    type Item = std::result::Result<Message, tokio_websockets::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.get_mut() {
            Self::Direct(s) => Pin::new(&mut **s).poll_next(cx),
            Self::Proxied(s) => Pin::new(&mut **s).poll_next(cx),
        }
    }
}

impl Sink<Message> for WsSocketStream {
    type Error = tokio_websockets::Error;

    fn poll_ready(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<std::result::Result<(), Self::Error>> {
        match self.get_mut() {
            Self::Direct(s) => Pin::new(&mut **s).poll_ready(cx),
            Self::Proxied(s) => Pin::new(&mut **s).poll_ready(cx),
        }
    }

    fn start_send(self: Pin<&mut Self>, item: Message) -> std::result::Result<(), Self::Error> {
        match self.get_mut() {
            Self::Direct(s) => Pin::new(&mut **s).start_send(item),
            Self::Proxied(s) => Pin::new(&mut **s).start_send(item),
        }
    }

    fn poll_flush(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<std::result::Result<(), Self::Error>> {
        match self.get_mut() {
            Self::Direct(s) => Pin::new(&mut **s).poll_flush(cx),
            Self::Proxied(s) => Pin::new(&mut **s).poll_flush(cx),
        }
    }

    fn poll_close(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<std::result::Result<(), Self::Error>> {
        match self.get_mut() {
            Self::Direct(s) => Pin::new(&mut **s).poll_close(cx),
            Self::Proxied(s) => Pin::new(&mut **s).poll_close(cx),
        }
    }
}

async fn open_proxy_tunnel(
    proxy_url: &str,
    target_host: &str,
    target_port: u16,
) -> std::result::Result<ProxyTransportStream, String> {
    let proxy = parse_proxy_url(proxy_url)?;
    let stream = TcpStream::connect((proxy.host.as_str(), proxy.port))
        .await
        .map_err(|e| {
            format!(
                "Failed to connect to proxy {}:{}: {e}",
                proxy.host, proxy.port
            )
        })?;
    let _ = stream.set_nodelay(true);

    match proxy.scheme.as_str() {
        "http" => {
            let mut plain = stream;
            http_connect_tunnel(
                &mut plain,
                target_host,
                target_port,
                proxy.credentials.as_ref(),
            )
            .await?;
            Ok(ProxyTransportStream::Plain(plain))
        }
        "https" => {
            let connector =
                Connector::new().map_err(|e| format!("Proxy TLS connector error: {e}"))?;
            let mut tls_stream = connector
                .wrap(&proxy.host, stream)
                .await
                .map_err(|e| format!("Proxy TLS handshake error: {e}"))?;
            http_connect_tunnel(
                &mut tls_stream,
                target_host,
                target_port,
                proxy.credentials.as_ref(),
            )
            .await?;
            Ok(ProxyTransportStream::Tls(Box::new(tls_stream)))
        }
        "socks5" | "socks5h" => {
            let mut plain = stream;
            socks5_tunnel(
                &mut plain,
                target_host,
                target_port,
                proxy.credentials.as_ref(),
            )
            .await?;
            Ok(ProxyTransportStream::Plain(plain))
        }
        other => Err(format!("Unsupported WebSocket proxy scheme '{other}'")),
    }
}

async fn http_connect_tunnel<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    target_host: &str,
    target_port: u16,
    credentials: Option<&(String, String)>,
) -> std::result::Result<(), String> {
    let authority = if target_host.contains(':') {
        format!("[{target_host}]:{target_port}")
    } else {
        format!("{target_host}:{target_port}")
    };

    let mut req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some((user, pass)) = credentials {
        let encoded = STANDARD.encode(format!("{user}:{pass}"));
        req.push_str(&format!("Proxy-Authorization: Basic {encoded}\r\n"));
    }
    req.push_str("\r\n");

    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| format!("Failed writing proxy CONNECT request: {e}"))?;
    stream
        .flush()
        .await
        .map_err(|e| format!("Failed flushing proxy CONNECT request: {e}"))?;

    // Read one byte at a time so no post-header TLS/WebSocket bytes are over-read.
    let mut hdr_buf = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    loop {
        if hdr_buf.len() >= 16 * 1024 {
            return Err("Proxy CONNECT response headers exceeded 16 KiB".into());
        }
        let n = stream
            .read(&mut byte)
            .await
            .map_err(|e| format!("Failed reading proxy CONNECT response: {e}"))?;
        if n == 0 {
            return Err("Proxy closed connection during CONNECT handshake".into());
        }
        hdr_buf.push(byte[0]);
        if hdr_buf.ends_with(b"\r\n\r\n") {
            break;
        }
    }

    let hdr_text = String::from_utf8_lossy(&hdr_buf);
    let status_line = hdr_text.split("\r\n").next().unwrap_or("");
    let mut parts = status_line.split_whitespace();
    let proto = parts.next().unwrap_or("");
    let status = parts.next().and_then(|s| s.parse::<u16>().ok());
    if !proto.starts_with("HTTP/") || status != Some(200) {
        return Err(format!("Proxy CONNECT failed with status: {status_line}"));
    }

    Ok(())
}

async fn socks5_tunnel(
    stream: &mut TcpStream,
    target_host: &str,
    target_port: u16,
    credentials: Option<&(String, String)>,
) -> std::result::Result<(), String> {
    if let Some((user, pass)) = credentials {
        if user.len() > 255 || pass.len() > 255 {
            return Err("SOCKS5 username/password exceeds 255 bytes".into());
        }
        stream
            .write_all(&[0x05, 0x02, 0x00, 0x02])
            .await
            .map_err(|e| format!("SOCKS5 greeting write failed: {e}"))?;
    } else {
        stream
            .write_all(&[0x05, 0x01, 0x00])
            .await
            .map_err(|e| format!("SOCKS5 greeting write failed: {e}"))?;
    }
    stream
        .flush()
        .await
        .map_err(|e| format!("SOCKS5 greeting flush failed: {e}"))?;

    let mut method_sel = [0u8; 2];
    stream
        .read_exact(&mut method_sel)
        .await
        .map_err(|e| format!("SOCKS5 method selection read failed: {e}"))?;
    if method_sel[0] != 0x05 {
        return Err(format!(
            "Unexpected SOCKS5 version 0x{:02X} in greeting reply",
            method_sel[0]
        ));
    }

    match method_sel[1] {
        0x00 => {}
        0x02 => {
            let (user, pass) = credentials.ok_or_else(|| {
                "SOCKS5 proxy requires authentication but no credentials were provided".to_string()
            })?;
            let mut auth_pkt = Vec::with_capacity(3 + user.len() + pass.len());
            auth_pkt.push(0x01);
            auth_pkt.push(user.len() as u8);
            auth_pkt.extend_from_slice(user.as_bytes());
            auth_pkt.push(pass.len() as u8);
            auth_pkt.extend_from_slice(pass.as_bytes());
            stream
                .write_all(&auth_pkt)
                .await
                .map_err(|e| format!("SOCKS5 auth write failed: {e}"))?;
            stream
                .flush()
                .await
                .map_err(|e| format!("SOCKS5 auth flush failed: {e}"))?;

            let mut auth_rep = [0u8; 2];
            stream
                .read_exact(&mut auth_rep)
                .await
                .map_err(|e| format!("SOCKS5 auth reply read failed: {e}"))?;
            if auth_rep[0] != 0x01 || auth_rep[1] != 0x00 {
                return Err(format!(
                    "SOCKS5 username/password authentication failed (status=0x{:02X})",
                    auth_rep[1]
                ));
            }
        }
        0xFF => return Err("SOCKS5 proxy rejected all offered authentication methods".into()),
        other => return Err(format!("Unsupported SOCKS5 auth method 0x{other:02X}")),
    }

    let mut req = Vec::with_capacity(7 + target_host.len());
    req.extend_from_slice(&[0x05, 0x01, 0x00]);
    match target_host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => {
            req.push(0x01);
            req.extend_from_slice(&v4.octets());
        }
        Ok(IpAddr::V6(v6)) => {
            req.push(0x04);
            req.extend_from_slice(&v6.octets());
        }
        Err(_) => {
            if target_host.is_empty() || target_host.len() > 255 {
                return Err(format!(
                    "Invalid target domain length {} for SOCKS5 CONNECT",
                    target_host.len()
                ));
            }
            req.push(0x03);
            req.push(target_host.len() as u8);
            req.extend_from_slice(target_host.as_bytes());
        }
    }
    req.extend_from_slice(&target_port.to_be_bytes());

    stream
        .write_all(&req)
        .await
        .map_err(|e| format!("SOCKS5 CONNECT write failed: {e}"))?;
    stream
        .flush()
        .await
        .map_err(|e| format!("SOCKS5 CONNECT flush failed: {e}"))?;

    let mut hdr = [0u8; 4];
    stream
        .read_exact(&mut hdr)
        .await
        .map_err(|e| format!("SOCKS5 CONNECT reply read failed: {e}"))?;
    if hdr[0] != 0x05 {
        return Err(format!(
            "Unexpected SOCKS5 version 0x{:02X} in CONNECT reply",
            hdr[0]
        ));
    }
    if hdr[1] != 0x00 {
        let reason = match hdr[1] {
            0x01 => "general SOCKS server failure",
            0x02 => "connection not allowed by ruleset",
            0x03 => "network unreachable",
            0x04 => "host unreachable",
            0x05 => "connection refused",
            0x06 => "TTL expired",
            0x07 => "command not supported",
            0x08 => "address type not supported",
            _ => "unknown SOCKS5 error",
        };
        return Err(format!(
            "SOCKS5 CONNECT rejected target {target_host}:{target_port}: {reason} (0x{:02X})",
            hdr[1]
        ));
    }

    match hdr[3] {
        0x01 => {
            let mut tail = [0u8; 6];
            stream
                .read_exact(&mut tail)
                .await
                .map_err(|e| format!("SOCKS5 IPv4 bind read failed: {e}"))?;
        }
        0x04 => {
            let mut tail = [0u8; 18];
            stream
                .read_exact(&mut tail)
                .await
                .map_err(|e| format!("SOCKS5 IPv6 bind read failed: {e}"))?;
        }
        0x03 => {
            let mut dlen = [0u8; 1];
            stream
                .read_exact(&mut dlen)
                .await
                .map_err(|e| format!("SOCKS5 domain bind length read failed: {e}"))?;
            let mut tail = vec![0u8; usize::from(dlen[0]) + 2];
            stream
                .read_exact(&mut tail)
                .await
                .map_err(|e| format!("SOCKS5 domain bind read failed: {e}"))?;
        }
        atyp => {
            return Err(format!("Unsupported SOCKS5 BND.ATYP 0x{atyp:02X}"));
        }
    }

    Ok(())
}

async fn connect_ws_target(
    builder: &ClientBuilder<'_>,
    uri: &http::Uri,
    proxy_url: Option<&str>,
) -> std::result::Result<(WsSocketStream, tokio_websockets::upgrade::Response), String> {
    let Some(proxy) = proxy_url.map(str::trim).filter(|s| !s.is_empty()) else {
        let (ws, resp) = builder
            .connect()
            .await
            .map_err(|e| format!("WebSocket connect error: {e}"))?;
        return Ok((WsSocketStream::Direct(Box::new(ws)), resp));
    };

    let raw_host = uri
        .host()
        .ok_or_else(|| "WebSocket URI missing target host".to_string())?;
    let host = raw_host.trim_start_matches('[').trim_end_matches(']');
    let scheme = uri.scheme_str().unwrap_or("wss");
    if !matches!(scheme, "ws" | "wss") {
        return Err(format!("Unsupported WebSocket scheme '{scheme}'"));
    }
    let port = uri.port_u16().unwrap_or(if scheme == "wss" { 443 } else { 80 });

    let transport = open_proxy_tunnel(proxy, host, port).await?;
    let stream = if scheme == "wss" {
        let connector =
            Connector::new().map_err(|e| format!("WebSocket TLS connector error: {e}"))?;
        connector
            .wrap(host, transport)
            .await
            .map_err(|e| format!("WebSocket TLS handshake error: {e}"))?
    } else {
        MaybeTlsStream::Plain(transport)
    };

    let (ws, resp) = builder
        .connect_on(stream)
        .await
        .map_err(|e| format!("WebSocket connect error: {e}"))?;
    Ok((WsSocketStream::Proxied(Box::new(ws)), resp))
}

fn should_reset_retry_counts(
    authenticated_at: Option<tokio::time::Instant>,
    now: tokio::time::Instant,
) -> bool {
    authenticated_at
        .is_some_and(|t| now.saturating_duration_since(t) >= WS_STABLE_CONNECTION_DURATION)
}

fn next_retry_delay(
    config: &WsConfig,
    code: u16,
    retry_counts: &mut HashMap<u16, u32>,
    rotate_idx: &mut usize,
) -> Option<Duration> {
    if !config.retry_on_close || matches!(code, 1000 | 3000 | 3003) {
        return None;
    }

    if !config.urls.is_empty()
        && (code == 1006 || config.socket_settings.rotate_error_codes.contains(&code))
    {
        *rotate_idx = (*rotate_idx + 1) % config.urls.len();
    }

    let is_transient = matches!(
        code,
        1001 | 1006 | 1011 | 1012 | 1013 | 3001 | 3002
    );
    let mut server_max = 0u32;
    let code_key = code.to_string();
    if config.socket_settings.close_and_retry_codes.contains(&code)
        && let Some(policy) = config.socket_settings.retries.get(&code_key)
    {
        let count = retry_counts.entry(code).or_insert(0);
        let max = policy.max.unwrap_or(0).min(MAX_SERVER_WS_RETRIES);
        server_max = max;
        if *count < max && !policy.times.is_empty() {
            let idx = (*count as usize).min(policy.times.len() - 1);
            *count += 1;
            return Some(Duration::from_millis(policy.times[idx]));
        }
        if !is_transient {
            return None;
        }
    }

    if is_transient {
        let count = retry_counts.entry(code).or_insert(0);
        if *count >= server_max.saturating_add(MAX_TRANSIENT_WS_RETRIES) {
            return None;
        }
        let shift = (*count).saturating_sub(server_max).min(4);
        let ms = 2_000u64.saturating_mul(1u64 << shift).min(30_000);
        *count = count.saturating_add(1);
        return Some(Duration::from_millis(ms));
    }

    None
}

async fn wait_retry_or_stop(delay: Duration, stop_rx: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(delay) => true,
        _ = stop_rx.changed() => false,
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn handle_binary_frame(
    bytes: &[u8],
    config: &WsConfig,
    cipher_key: &mut Option<String>,
    ping_active: &mut bool,
    upload_callbacks: &UploadCallbacksMap,
    event_tx: &mpsc::UnboundedSender<WsEvent>,
    duplicate_conn: &mut bool,
    retry_counts: &mut HashMap<u16, u32>,
) -> Result<()> {
    let completed = Arc::new(Mutex::new(HashMap::new()));
    handle_binary_frame_with_completed(
        bytes,
        config,
        cipher_key,
        ping_active,
        upload_callbacks,
        &completed,
        event_tx,
        duplicate_conn,
        retry_counts,
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn handle_binary_frame_with_completed(
    bytes: &[u8],
    config: &WsConfig,
    cipher_key: &mut Option<String>,
    ping_active: &mut bool,
    upload_callbacks: &UploadCallbacksMap,
    completed_uploads: &CompletedUploadsMap,
    event_tx: &mpsc::UnboundedSender<WsEvent>,
    duplicate_conn: &mut bool,
    retry_counts: &mut HashMap<u16, u32>,
) -> Result<()> {
    handle_binary_frame_with_waiters(
        bytes,
        config,
        cipher_key,
        ping_active,
        upload_callbacks,
        completed_uploads,
        event_tx,
        duplicate_conn,
        retry_counts,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn handle_binary_frame_with_waiters(
    bytes: &[u8],
    config: &WsConfig,
    cipher_key: &mut Option<String>,
    ping_active: &mut bool,
    upload_callbacks: &UploadCallbacksMap,
    completed_uploads: &CompletedUploadsMap,
    event_tx: &mpsc::UnboundedSender<WsEvent>,
    duplicate_conn: &mut bool,
    retry_counts: &mut HashMap<u16, u32>,
    req_waiters: Option<&ReqWaitersMap>,
) -> Result<()> {
    let (version, cmd, sub_cmd) = decode_ws_header(bytes)?;
    let body = &bytes[4..];
    if body.is_empty() {
        return Ok(());
    }

    handle_binary_frame_body(
        version,
        cmd,
        sub_cmd,
        body,
        config,
        cipher_key,
        ping_active,
        upload_callbacks,
        completed_uploads,
        event_tx,
        duplicate_conn,
        retry_counts,
        req_waiters,
    )
    .map_err(|err| {
        ZaloError::WebSocket(format!(
            "WS frame (v={version}, cmd={cmd}, sub={sub_cmd}) decode failed: {err}"
        ))
    })
}

#[allow(clippy::too_many_arguments)]
fn handle_binary_frame_body(
    version: u8,
    cmd: u16,
    sub_cmd: u8,
    body: &[u8],
    config: &WsConfig,
    cipher_key: &mut Option<String>,
    ping_active: &mut bool,
    upload_callbacks: &UploadCallbacksMap,
    completed_uploads: &CompletedUploadsMap,
    event_tx: &mpsc::UnboundedSender<WsEvent>,
    duplicate_conn: &mut bool,
    _retry_counts: &mut HashMap<u16, u32>,
    req_waiters: Option<&ReqWaitersMap>,
) -> Result<()> {
    let parsed: serde_json::Value = serde_json::from_slice(body)?;

    if version == 1
        && cmd == 1
        && sub_cmd == 1
        && let Some(key) = parsed.get("key").and_then(|k| k.as_str())
    {
        *cipher_key = Some(key.to_string());
        *ping_active = true;
        let _ = event_tx.send(WsEvent::Connected);
        let _ = event_tx.send(WsEvent::CipherKey(key.to_string()));
        if let Some(cmds) = extract_handshake_queue_cmds(&parsed, key) {
            let _ = event_tx.send(WsEvent::QueueCommands {
                q_cmds: cmds.q_cmds,
                ctrl_q_cmds: cmds.ctrl_q_cmds,
                bk_cmds: cmds.bk_cmds,
            });
        }
        return Ok(());
    }

    if version == 1 && cmd == 3000 && sub_cmd == 0 {
        *duplicate_conn = true;
        let _ = event_tx.send(WsEvent::DuplicateConnection);
        return Ok(());
    }

    let decode_full = |ck: Option<&str>| -> Result<serde_json::Value> {
        let enc_u64 = parsed
            .get("encrypt")
            .and_then(|v| v.as_u64())
            .ok_or_else(|| ZaloError::WebSocket("Missing numeric 'encrypt' in WS payload".into()))?;
        let encrypt = u8::try_from(enc_u64)
            .map_err(|_| ZaloError::WebSocket(format!("Invalid encrypt code: {enc_u64}")))?;
        let raw_data = parsed
            .get("data")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ZaloError::WebSocket("Missing string 'data' in WS payload".into()))?;
        crypto::decode_event_data(encrypt, raw_data, ck)
    };
    let decode_inner = |ck: Option<&str>| -> Result<serde_json::Value> {
        let full = decode_full(ck)?;
        Ok(full.get("data").cloned().unwrap_or(full))
    };

    if version == 1 && cmd == 501 {
        let data = decode_inner(cipher_key.as_deref())?;
        emit_msg_fields(
            &data,
            cmd,
            &[("msgs", ThreadType::User), ("pageMsgs", ThreadType::User)],
            config,
            event_tx,
        );
        emit_queue_status_updates(&data, QUEUE_STATUS_CMDS, event_tx);
        return Ok(());
    }

    if version == 1
        && matches!(cmd, 551 | 552 | 513 | 514 | 713 | 515 | 715 | 535)
        && (sub_cmd == 0 || sub_cmd == 1)
    {
        let data = decode_inner(cipher_key.as_deref())?;
        let more = json_bool_or_int(data.get("more").or_else(|| data.get("hasMore")));
        let last_action_id = pick_queue_cursor(
            &data,
            parse_queue_status_entry(&data, cmd, sub_cmd).and_then(|q| q.last_id),
            more,
        );
        let mut items = Vec::new();
        for field in ["msgs", "pageMsgs", "groupMsgs"] {
            if let Some(arr) = data.get(field).and_then(|v| v.as_array()) {
                items.extend(arr.iter().cloned());
            }
        }
        if items.is_empty() && data.is_array() {
            if let Some(arr) = data.as_array() {
                items.extend(arr.iter().cloned());
            }
        } else if items.is_empty()
            && (data.get("uidFrom").is_some()
                || data.get("grid").is_some()
                || data.get("groupId").is_some())
        {
            items.push(data);
        }
        if !items.is_empty()
            || more
            || (matches!(cmd, 513 | 514 | 713 | 515 | 715) && last_action_id.is_some())
        {
            let _ = event_tx.send(WsEvent::E2eeMessages {
                cmd,
                sub_cmd,
                is_group: matches!(cmd, 552 | 514),
                items,
                more,
                last_action_id,
            });
        }
        return Ok(());
    }

    if version == 1 && cmd == 521 {
        let data = decode_inner(cipher_key.as_deref())?;
        emit_msg_fields(
            &data,
            cmd,
            &[("groupMsgs", ThreadType::Group)],
            config,
            event_tx,
        );
        emit_queue_status_updates(&data, QUEUE_STATUS_CMDS, event_tx);
        return Ok(());
    }

    if matches!(cmd, 510 | 511 | 710 | 711) && (sub_cmd == 0 || sub_cmd == 1) {
        let full = decode_full(cipher_key.as_deref())?;
        let full_error = full.get("error_code").cloned();
        let error_code = full_error
            .as_ref()
            .and_then(json_val_i64)
            .unwrap_or(0);
        let data = full.get("data").cloned().unwrap_or(full);
        let thread_type = if matches!(cmd, 511 | 711) {
            ThreadType::Group
        } else {
            ThreadType::User
        };
        let msgs_len = data
            .get("msgs")
            .and_then(|v| v.as_array())
            .map_or(0, Vec::len);
        let page_items_len = data
            .get("pageMsgs")
            .and_then(|v| v.as_array())
            .map_or(0, Vec::len);
        let group_msgs_len = data
            .get("groupMsgs")
            .and_then(|v| v.as_array())
            .map_or(0, Vec::len);
        let reset_last_action_id = parse_reset_cursor_id(data.get("resetLastActionId"));
        let clear_unreads = parse_offline_clear_unreads(&data, cmd);
        let mut data_keys: Vec<String> = data
            .as_object()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        data_keys.sort();
        tracing::info!(
            cmd,
            sub_cmd,
            error_code = ?full_error,
            data_keys = ?data_keys,
            raw_msgs = msgs_len,
            raw_page_items = page_items_len,
            raw_group_msgs = group_msgs_len,
            clear_unreads = clear_unreads.len(),
            raw_last_action_id = ?data.get("lastActionId"),
            raw_last_id = ?data.get("lastId"),
            reset_last_action_id = ?reset_last_action_id,
            queue_status = ?data.get("queueStatus"),
            "WS offline queue raw metadata"
        );

        let mut messages = Vec::new();
        let mut undos = Vec::new();
        let mut deletes = Vec::new();
        let mut oa_thread_ids = Vec::new();
        let mut seen_oa = HashSet::new();
        for (field, msg_thread_type, is_oa) in [
            ("msgs", ThreadType::User, false),
            ("pageMsgs", ThreadType::User, true),
            ("groupMsgs", ThreadType::Group, false),
        ] {
            if let Some(items) = data.get(field).and_then(|v| v.as_array())
                && !items.is_empty()
            {
                let (part_msgs, part_undos, part_deletes) =
                    split_raw_messages(&config.uid, items, msg_thread_type, field);
                if is_oa {
                    for msg in &part_msgs {
                        let tid = msg.thread_id.trim();
                        if !tid.is_empty() && seen_oa.insert(tid.to_string()) {
                            oa_thread_ids.push(tid.to_string());
                        }
                    }
                }
                messages.extend(part_msgs);
                undos.extend(part_undos);
                deletes.extend(part_deletes);
            }
        }

        let more = json_bool_or_int(data.get("more").or_else(|| data.get("hasMore")));
        let qs = parse_queue_status_entry(&data, cmd, sub_cmd);
        let qs_last_id = qs.as_ref().and_then(|q| q.last_id.clone());
        let page_cursor = normalize_queue_cursor(json_opt_str(&data, "lastActionId"))
            .or_else(|| normalize_queue_cursor(json_opt_str(&data, "lastId")))
            .or_else(|| qs_last_id.clone());
        let queue_last_id = qs_last_id;
        let qs_entry = qs.unwrap_or_default();
        let _ = event_tx.send(WsEvent::OldMessagesPage {
            thread_type,
            cmd,
            sub_cmd,
            error_code,
            messages,
            undos,
            deletes,
            more,
            last_action_id: page_cursor,
            queue_last_id,
            reset_last_action_id,
            queue_ids: qs_entry.ids,
            evict: qs_entry.evict,
            oa_thread_ids,
            clear_unreads,
        });
        return Ok(());
    }

    if version == 1
        && (cmd == 601 || cmd == 603)
        && (sub_cmd == 0 || sub_cmd == 1)
    {
        let data = if cmd == 601 {
            decode_inner(cipher_key.as_deref())?
        } else if parsed.get("encrypt").is_some() && parsed.get("data").is_some() {
            match decode_inner(cipher_key.as_deref()) {
                Ok(d) => d,
                Err(err) => {
                    tracing::debug!(cmd, sub_cmd, error = %err, "Ignoring non-standard control frame");
                    return Ok(());
                }
            }
        } else {
            return Ok(());
        };
        if let Some(controls) = data.get("controls").and_then(|v| v.as_array()) {
            for ctrl in controls {
                let Some(content_cow) = extract_control_content(ctrl) else {
                    continue;
                };
                let content = content_cow.as_ref();
                let act_type = content
                    .get("act_type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let act = content.get("act").and_then(|v| v.as_str()).unwrap_or("");

                match act_type {
                    "file_done" | "video_done" | "voice_aac_success" | "photo_success" => {
                        if let Some(done) = extract_upload_done(act_type, content) {
                            resolve_upload_done(
                                done,
                                upload_callbacks,
                                completed_uploads,
                                event_tx,
                            );
                        }
                    }
                    "group" => {
                        if (act == "update_group_type" || act == "multi_member")
                            && let Some(sync_ev) = ControlSyncEvent::from_raw(act, content)
                        {
                            let _ = event_tx.send(WsEvent::ControlSync(sync_ev));
                            continue;
                        }
                        let ev_data = content
                            .get("data")
                            .cloned()
                            .unwrap_or(serde_json::Value::Null);
                        let ev = GroupEvent::from_raw(&config.uid, act, ev_data);
                        if ev.is_self && !config.self_listen {
                            continue;
                        }
                        let _ = event_tx.send(WsEvent::GroupEvent(ev));
                    }
                    "fr" => {
                        let ev_data = content
                            .get("data")
                            .cloned()
                            .unwrap_or(serde_json::Value::Null);
                        let ev = FriendEvent::from_raw(&config.uid, act, ev_data);
                        if ev.is_self && !config.self_listen {
                            continue;
                        }
                        let _ = event_tx.send(WsEvent::FriendEvent(ev));
                    }
                    "voip" => {
                        emit_voip_control(content, event_tx);
                    }
                    other => {
                        if let Some(sync_ev) = ControlSyncEvent::from_raw(other, content) {
                            let _ = event_tx.send(WsEvent::ControlSync(sync_ev));
                        } else {
                            tracing::debug!(act_type = %other, act = %act, "ignoring unhandled control sync act_type");
                        }
                    }
                }
            }
        }
        if cmd == 603 {
            let has_more = json_bool_or_int(data.get("more").or_else(|| data.get("hasMore")));
            let last_action_id = pick_queue_cursor(
                &data,
                parse_queue_status_entry(&data, cmd, sub_cmd).and_then(|q| q.last_id),
                has_more,
            );
            let _ = event_tx.send(WsEvent::ControlQueuePage {
                sub_cmd,
                last_action_id,
                has_more,
            });
        }
        return Ok(());
    }

    if cmd == 604 {
        let data = decode_inner(cipher_key.as_deref())?;
        dispatch_voip_frame(&data, event_tx);
        return Ok(());
    }

    if cmd == 504 || cmd == 524 {
        let data = decode_inner(cipher_key.as_deref())?;
        let thread_type = if cmd == 524 {
            ThreadType::Group
        } else {
            ThreadType::User
        };
        let thread_ids = extract_clear_unread_thread_ids(&data);
        if !thread_ids.is_empty() {
            let _ = event_tx.send(WsEvent::ControlSync(ControlSyncEvent::UnreadsCleared {
                thread_type,
                thread_ids,
            }));
        }
        emit_queue_status_updates(&data, QUEUE_STATUS_CMDS, event_tx);
        return Ok(());
    }

    if cmd == 613 {
        let data = decode_inner(cipher_key.as_deref())?;
        for ev in parse_reactions_cleared_events(&data) {
            let _ = event_tx.send(WsEvent::ControlSync(ev));
        }
        return Ok(());
    }

    if cmd == 612 {
        let data = decode_inner(cipher_key.as_deref())?;
        if let Some(reacts) = data.get("reacts").and_then(|v| v.as_array()) {
            for r in reacts {
                match ReactionEvent::from_raw_value(&config.uid, r.clone(), false) {
                    Ok(Some(ev)) => {
                        if !ev.is_self || config.self_listen {
                            let _ = event_tx.send(WsEvent::Reaction(ev));
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        tracing::warn!(cmd, error = %err, "Skipping malformed WS user reaction");
                    }
                }
            }
        }
        if let Some(react_groups) = data.get("reactGroups").and_then(|v| v.as_array()) {
            for r in react_groups {
                match ReactionEvent::from_raw_value(&config.uid, r.clone(), true) {
                    Ok(Some(ev)) => {
                        if !ev.is_self || config.self_listen {
                            let _ = event_tx.send(WsEvent::Reaction(ev));
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        tracing::warn!(cmd, error = %err, "Skipping malformed WS group reaction");
                    }
                }
            }
        }
        return Ok(());
    }

    if cmd == 610 || cmd == 611 {
        let data = decode_inner(cipher_key.as_deref())?;
        let is_group = cmd == 611;
        let field = if is_group { "reactGroups" } else { "reacts" };
        let mut reactions = Vec::new();
        if let Some(arr) = data.get(field).and_then(|v| v.as_array()) {
            for item in arr {
                match ReactionEvent::from_raw_value(&config.uid, item.clone(), is_group) {
                    Ok(Some(ev)) => reactions.push(ev),
                    Ok(None) => {}
                    Err(err) => {
                        tracing::warn!(cmd, error = %err, "Skipping malformed historical WS reaction");
                    }
                }
            }
        }
        let more = json_bool_or_int(data.get("more").or_else(|| data.get("hasMore")));
        let last_action_id = pick_queue_cursor(
            &data,
            parse_queue_status_entry(&data, cmd, sub_cmd).and_then(|q| q.last_id),
            more,
        );
        let _ = event_tx.send(WsEvent::OldReactions {
            sub_cmd,
            reactions,
            is_group,
            more,
            last_action_id,
        });
        return Ok(());
    }

    if cmd == 602 && sub_cmd == 0 {
        let data = decode_inner(cipher_key.as_deref())?;
        if let Some(actions) = data.get("actions").and_then(|v| v.as_array()) {
            for action in actions {
                dispatch_ctrl_action(action, event_tx);
            }
        }
        return Ok(());
    }

    if cmd == 502 && (sub_cmd == 0 || sub_cmd == 1) {
        let data = decode_inner(cipher_key.as_deref())?;
        if let Some(arr) = data.get("delivereds").and_then(|v| v.as_array())
            && !arr.is_empty()
        {
            let events = arr
                .iter()
                .map(|item| parse_delivered_event(&config.uid, item, ThreadType::User))
                .collect();
            let _ = event_tx.send(WsEvent::DeliveredMessages(events));
        }
        if let Some(arr) = data.get("seens").and_then(|v| v.as_array())
            && !arr.is_empty()
        {
            let events = arr
                .iter()
                .map(|item| parse_seen_event(&config.uid, item, ThreadType::User))
                .collect();
            let _ = event_tx.send(WsEvent::SeenMessages(events));
        }
        emit_queue_status_updates(&data, QUEUE_STATUS_CMDS, event_tx);
        return Ok(());
    }

    if cmd == 522 && (sub_cmd == 0 || sub_cmd == 1) {
        let data = decode_inner(cipher_key.as_deref())?;
        if let Some(arr) = data.get("delivereds").and_then(|v| v.as_array())
            && !arr.is_empty()
        {
            let mut events: Vec<DeliveredEvent> = arr
                .iter()
                .map(|item| parse_delivered_event(&config.uid, item, ThreadType::Group))
                .collect();
            if !config.self_listen {
                events.retain(|e| !e.is_self);
            }
            if !events.is_empty() {
                let _ = event_tx.send(WsEvent::DeliveredMessages(events));
            }
        }
        if let Some(arr) = data.get("groupSeens").and_then(|v| v.as_array())
            && !arr.is_empty()
        {
            let mut events: Vec<SeenEvent> = arr
                .iter()
                .map(|item| parse_seen_event(&config.uid, item, ThreadType::Group))
                .collect();
            if !config.self_listen {
                events.retain(|e| !e.is_self);
            }
            if !events.is_empty() {
                let _ = event_tx.send(WsEvent::SeenMessages(events));
            }
        }
        emit_queue_status_updates(&data, QUEUE_STATUS_CMDS, event_tx);
        return Ok(());
    }

    if cmd == 533 {
        let data = decode_ws_inner_or_plain(&parsed, &decode_full, cipher_key.as_deref())?;
        let queue_id = data.get("queueId").cloned().unwrap_or(serde_json::Value::Null);
        let q_cmd = queue_id
            .get("cmd")
            .and_then(json_val_i64)
            .and_then(|v| u16::try_from(v).ok())
            .unwrap_or(510);
        let q_sub = queue_id
            .get("subCmd")
            .or_else(|| queue_id.get("sub_cmd"))
            .and_then(json_val_i64)
            .and_then(|v| u8::try_from(v).ok())
            .unwrap_or(1);
        let ids = data
            .get("ids")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        let action_id =
                            pick_non_empty_str(&[Some(item)], &["actionId", "action_id"]);
                        let msg_id = pick_non_empty_str(&[Some(item)], &["msgId", "msg_id"]);
                        if action_id.is_empty() && msg_id.is_empty() {
                            None
                        } else {
                            Some(WsHasMessageId { action_id, msg_id })
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let _ = event_tx.send(WsEvent::HasMessages {
            queue_id,
            cmd: q_cmd,
            sub_cmd: q_sub,
            ids,
        });
        return Ok(());
    }

    if cmd == 570 || cmd == 534 {
        let data = decode_ws_inner_or_plain(&parsed, &decode_full, cipher_key.as_deref())?;
        emit_msg_fields(
            &data,
            cmd,
            &[
                ("msgs", ThreadType::User),
                ("pageMsgs", ThreadType::User),
                ("groupMsgs", ThreadType::Group),
            ],
            config,
            event_tx,
        );
        emit_missed_clear_unreads(&data, event_tx);
        emit_missed_receipts(&data, config, event_tx);
        emit_queue_status_updates(&data, QUEUE_STATUS_CMDS, event_tx);
        return Ok(());
    }

    if cmd == 532 {
        let full = if parsed.get("encrypt").is_some()
            && parsed.get("data").and_then(|v| v.as_str()).is_some()
        {
            decode_full(cipher_key.as_deref())?
        } else {
            parsed.clone()
        };
        let data = full.get("data").cloned().unwrap_or_else(|| full.clone());
        let error = data
            .get("error")
            .or_else(|| full.get("error"))
            .or_else(|| full.get("error_code"))
            .and_then(json_val_i64);
        if let Some(err_code) = error
            && err_code != 0
        {
            tracing::warn!(
                v = version,
                cmd,
                sub_cmd,
                error = err_code,
                "WS verify_msg returned non-zero error"
            );
        } else {
            tracing::debug!(v = version, cmd, sub_cmd, error = ?error, "WS verify_msg ack received");
        }
        return Ok(());
    }

    if cmd == 530 {
        let data = if parsed.get("encrypt").is_some()
            && parsed.get("data").and_then(|v| v.as_str()).is_some()
        {
            decode_inner(cipher_key.as_deref())?
        } else {
            parsed.get("data").cloned().unwrap_or_else(|| parsed.clone())
        };
        let actions = parse_interactive_file_actions(&data);
        let _ = event_tx.send(WsEvent::InteractiveFileActions(actions));
        return Ok(());
    }

    if matches!(cmd, 553 | 554 | 518 | 519) {
        let data = decode_inner(cipher_key.as_deref())?;
        let more = json_bool_or_int(data.get("more").or_else(|| data.get("hasMore")));
        let last_action_id = pick_queue_cursor(
            &data,
            parse_queue_status_entry(&data, cmd, sub_cmd).and_then(|q| q.last_id),
            more,
        );
        let items = data
            .get("delivereds")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        if !items.is_empty() || more || (matches!(cmd, 518 | 519) && last_action_id.is_some()) {
            let _ = event_tx.send(WsEvent::E2eeDeliveryAcks {
                cmd,
                sub_cmd,
                is_group: matches!(cmd, 554 | 519 | 558),
                items,
                more,
                last_action_id,
            });
        }
        return Ok(());
    }

    if matches!(cmd, 620 | 621 | 623) {
        let data = if parsed.get("encrypt").is_some()
            && parsed.get("data").and_then(|v| v.as_str()).is_some()
        {
            decode_inner(cipher_key.as_deref())?
        } else {
            let raw_inner = parsed.get("data").cloned().unwrap_or_else(|| parsed.clone());
            let inner = match raw_inner {
                serde_json::Value::String(ref s) => {
                    serde_json::from_str::<serde_json::Value>(s.trim()).unwrap_or(raw_inner)
                }
                other => other,
            };
            inner.get("data").cloned().unwrap_or(inner)
        };
        let ev = match cmd {
            620 => WsEvent::ZCloudPush(data),
            621 => WsEvent::ZCloudNeedVerify(data),
            623 => WsEvent::ZCloudDoneMigrate(data),
            _ => unreachable!(),
        };
        let _ = event_tx.send(ev);
        return Ok(());
    }

    let is_waiter_cmd = matches!(
        cmd,
        537 | 540..=547 | 557..=564 | 575 | 576 | 577 | 580 | 582 | 590 | 591 | 592 | 614 | 630..=634
    );
    let is_e2ee_ctrl_sub1 = (matches!(cmd, 543..=550 | 559 | 561 | 580..=582) && sub_cmd == 1)
        || matches!(cmd, 516 | 517);
    let is_e2ee_ctrl_push0 =
        matches!(cmd, 546 | 548 | 549 | 550 | 559 | 561 | 581 | 582) && sub_cmd == 0;

    if is_waiter_cmd || is_e2ee_ctrl_sub1 || is_e2ee_ctrl_push0 {
        let preserve_envelope = matches!(cmd, 630..=634);
        let (data, inner_req_id) = if parsed.get("encrypt").is_some()
            && parsed.get("data").and_then(|v| v.as_str()).is_some()
        {
            let enc_u64 = parsed
                .get("encrypt")
                .and_then(|v| v.as_u64())
                .ok_or_else(|| {
                    ZaloError::WebSocket("Missing numeric 'encrypt' in WS payload".into())
                })?;
            let encrypt = u8::try_from(enc_u64)
                .map_err(|_| ZaloError::WebSocket(format!("Invalid encrypt code: {enc_u64}")))?;
            let raw_data = parsed
                .get("data")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    ZaloError::WebSocket("Missing string 'data' in WS payload".into())
                })?;
            let full = crypto::decode_event_data(encrypt, raw_data, cipher_key.as_deref())?;
            let req_id_from_full = json_opt_str(&full, "reqId");
            if preserve_envelope || has_nonzero_envelope_error(&full) {
                let req_id_from_inner = full.get("data").and_then(|d| json_opt_str(d, "reqId"));
                (full, req_id_from_inner.or(req_id_from_full))
            } else {
                let payload = full.get("data").cloned().unwrap_or(full);
                let req_id_from_payload = json_opt_str(&payload, "reqId");
                (payload, req_id_from_payload.or(req_id_from_full))
            }
        } else if preserve_envelope || has_nonzero_envelope_error(&parsed) {
            let req_id_from_inner = parsed.get("data").and_then(|d| json_opt_str(d, "reqId"));
            (parsed.clone(), req_id_from_inner)
        } else {
            let payload = parsed.get("data").cloned().unwrap_or_else(|| parsed.clone());
            let req_id_from_payload = json_opt_str(&payload, "reqId");
            (payload, req_id_from_payload)
        };

        let resolved_req_id = inner_req_id.or_else(|| json_opt_str(&parsed, "reqId"));
        if let Some(ref rid) = resolved_req_id
            && !rid.trim().is_empty()
            && let Some(waiters_map) = req_waiters
        {
            let matched_sender = {
                let mut guard = waiters_map.lock().unwrap_or_else(|e| e.into_inner());
                guard.remove(&(cmd, rid.clone()))
            };
            if let Some(sender) = matched_sender {
                let _ = sender.send(Ok(data));
                return Ok(());
            }
        }

        if cmd == 558 {
            let more = json_bool_or_int(data.get("more").or_else(|| data.get("hasMore")));
            let last_action_id = pick_queue_cursor(
                &data,
                parse_queue_status_entry(&data, cmd, sub_cmd).and_then(|q| q.last_id),
                more,
            );
            let items = data
                .get("delivereds")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            if !items.is_empty() || more {
                let _ = event_tx.send(WsEvent::E2eeDeliveryAcks {
                    cmd,
                    sub_cmd,
                    is_group: true,
                    items,
                    more,
                    last_action_id,
                });
                return Ok(());
            }
        }

        if is_e2ee_ctrl_sub1 || is_e2ee_ctrl_push0 {
            let items = parse_e2ee_session_control_items(cmd, &data);
            if is_e2ee_ctrl_sub1 || !items.is_empty() {
                let more = json_bool_or_int(data.get("more").or_else(|| data.get("hasMore")));
                let last_action_id = pick_queue_cursor(
                    &data,
                    parse_queue_status_entry(&data, cmd, sub_cmd).and_then(|q| q.last_id),
                    more,
                );
                let _ = event_tx.send(WsEvent::E2eeControlSessions {
                    cmd,
                    sub_cmd,
                    items,
                    more,
                    last_action_id,
                });
                return Ok(());
            }
        }

        if is_waiter_cmd {
            if let Some(waiters_map) = req_waiters {
                let mut guard = waiters_map.lock().unwrap_or_else(|e| e.into_inner());
                let key = guard.keys().find(|(c, _)| *c == cmd).cloned();
                if let Some(sender) = key.and_then(|k| guard.remove(&k)) {
                    let _ = sender.send(Ok(data));
                }
            }
            return Ok(());
        }
    }

    tracing::debug!(v = version, cmd, sub_cmd, "Unhandled WS frame");
    Ok(())
}

fn decode_ws_inner_or_plain<F>(
    parsed: &serde_json::Value,
    decode_full: &F,
    cipher_key: Option<&str>,
) -> Result<serde_json::Value>
where
    F: Fn(Option<&str>) -> Result<serde_json::Value>,
{
    if parsed.get("encrypt").is_some()
        && parsed.get("data").and_then(|v| v.as_str()).is_some()
    {
        let full = decode_full(cipher_key)?;
        Ok(full.get("data").cloned().unwrap_or(full))
    } else {
        Ok(parsed.get("data").cloned().unwrap_or_else(|| parsed.clone()))
    }
}

fn emit_msg_fields(
    data: &serde_json::Value,
    cmd: u16,
    fields: &[(&str, ThreadType)],
    config: &WsConfig,
    event_tx: &mpsc::UnboundedSender<WsEvent>,
) {
    for &(field, thread_type) in fields {
        if let Some(msgs) = data.get(field).and_then(|v| v.as_array()) {
            for item in msgs {
                if let Err(err) = emit_msg_or_undo(
                    &config.uid,
                    config.self_listen,
                    item.clone(),
                    thread_type,
                    event_tx,
                ) {
                    tracing::warn!(cmd, field, error = %err, "Skipping malformed WS message item");
                }
            }
        }
    }
}

fn emit_missed_clear_unreads(
    data: &serde_json::Value,
    event_tx: &mpsc::UnboundedSender<WsEvent>,
) {
    let Some(clear_val) = data.get("clearUnreads") else {
        return;
    };
    let Some(arr) = clear_val.as_array() else {
        let has_group_msgs = data
            .get("groupMsgs")
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty());
        let has_user_msgs = data
            .get("msgs")
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty())
            || data
                .get("pageMsgs")
                .and_then(|v| v.as_array())
                .is_some_and(|a| !a.is_empty());
        let ids = extract_clear_unread_thread_ids(&serde_json::json!({ "clearUnreads": clear_val }));
        if !ids.is_empty() {
            let thread_type = if has_group_msgs && !has_user_msgs {
                ThreadType::Group
            } else {
                ThreadType::User
            };
            let _ = event_tx.send(WsEvent::ControlSync(ControlSyncEvent::UnreadsCleared {
                thread_type,
                thread_ids: ids,
            }));
        }
        return;
    };

    let has_group_msgs = data
        .get("groupMsgs")
        .and_then(|v| v.as_array())
        .is_some_and(|a| !a.is_empty());
    let has_user_msgs = data
        .get("msgs")
        .and_then(|v| v.as_array())
        .is_some_and(|a| !a.is_empty())
        || data
            .get("pageMsgs")
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty());
    let default_group = has_group_msgs && !has_user_msgs;

    let mut user_ids = Vec::new();
    let mut group_ids = Vec::new();
    let push_unique = |out: &mut Vec<String>, id: String| {
        if !out.iter().any(|existing| existing == &id) {
            out.push(id);
        }
    };

    for item in arr {
        if let Some(parsed) = parse_inline_json_or_object(Some(item), false)
            && let Some(obj) = parsed.as_object()
        {
            let id_to = pick_non_empty_str(
                &[Some(parsed.as_ref())],
                &[
                    "idTo", "id_to", "threadId", "thread_id", "grid", "groupId", "group_id", "uid",
                    "userId", "id",
                ],
            );
            let last_msg_id =
                pick_non_empty_str(&[Some(parsed.as_ref())], &["lastMsgId", "last_msg_id"]);
            if id_to.is_empty() || last_msg_id == "0" {
                continue;
            }
            let has_group_key = !pick_non_empty_str(
                &[Some(parsed.as_ref())],
                &["grid", "groupId", "group_id"],
            )
            .is_empty();
            let is_group = obj
                .get("isGroup")
                .or_else(|| obj.get("is_group"))
                .filter(|v| !v.is_null())
                .map(|v| json_bool_or_int(Some(v)))
                .unwrap_or(has_group_key || default_group);
            if is_group {
                push_unique(&mut group_ids, id_to);
            } else {
                push_unique(&mut user_ids, id_to);
            }
        } else {
            let id = match item {
                serde_json::Value::String(s) => s.trim().to_string(),
                serde_json::Value::Number(n) => n.to_string(),
                _ => String::new(),
            };
            if id.is_empty() {
                continue;
            }
            if default_group {
                push_unique(&mut group_ids, id);
            } else {
                push_unique(&mut user_ids, id);
            }
        }
    }

    if !user_ids.is_empty() {
        let _ = event_tx.send(WsEvent::ControlSync(ControlSyncEvent::UnreadsCleared {
            thread_type: ThreadType::User,
            thread_ids: user_ids,
        }));
    }
    if !group_ids.is_empty() {
        let _ = event_tx.send(WsEvent::ControlSync(ControlSyncEvent::UnreadsCleared {
            thread_type: ThreadType::Group,
            thread_ids: group_ids,
        }));
    }
}

fn emit_missed_receipts(
    data: &serde_json::Value,
    config: &WsConfig,
    event_tx: &mpsc::UnboundedSender<WsEvent>,
) {
    if let Some(arr) = data.get("delivereds").and_then(|v| v.as_array())
        && !arr.is_empty()
    {
        let mut events: Vec<DeliveredEvent> = arr
            .iter()
            .map(|item| {
                let is_group = !json_str(item, "groupId").trim().is_empty();
                let tt = if is_group {
                    ThreadType::Group
                } else {
                    ThreadType::User
                };
                parse_delivered_event(&config.uid, item, tt)
            })
            .collect();
        if !config.self_listen {
            events.retain(|e| e.thread_type != ThreadType::Group || !e.is_self);
        }
        if !events.is_empty() {
            let _ = event_tx.send(WsEvent::DeliveredMessages(events));
        }
    }

    let mut seen_events = Vec::new();
    if let Some(arr) = data.get("seens").and_then(|v| v.as_array()) {
        for item in arr {
            let is_group = !json_str(item, "groupId").trim().is_empty();
            let tt = if is_group {
                ThreadType::Group
            } else {
                ThreadType::User
            };
            let ev = parse_seen_event(&config.uid, item, tt);
            if tt != ThreadType::Group || config.self_listen || !ev.is_self {
                seen_events.push(ev);
            }
        }
    }
    if let Some(arr) = data.get("groupSeens").and_then(|v| v.as_array()) {
        for item in arr {
            let ev = parse_seen_event(&config.uid, item, ThreadType::Group);
            if config.self_listen || !ev.is_self {
                seen_events.push(ev);
            }
        }
    }
    if !seen_events.is_empty() {
        let _ = event_tx.send(WsEvent::SeenMessages(seen_events));
    }
}

fn clean_ws_group_id(group_id: &str) -> Result<&str> {
    let trimmed = group_id.trim();
    let grid = trimmed.strip_prefix('g').unwrap_or(trimmed).trim();
    if grid.is_empty() {
        return Err(ZaloError::InvalidArgument(
            "Missing group_id for E2EE WS command".into(),
        ));
    }
    Ok(grid)
}

fn json_val_i64(val: &serde_json::Value) -> Option<i64> {
    match val {
        serde_json::Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_u64().and_then(|u| i64::try_from(u).ok())),
        serde_json::Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn first_non_empty_json_str(sources: &[&serde_json::Value], keys: &[&str]) -> String {
    for src in sources {
        for key in keys {
            let val = json_str(src, key);
            if !val.trim().is_empty() {
                return val;
            }
        }
    }
    String::new()
}

fn first_group_id_from_array(sources: &[&serde_json::Value]) -> String {
    for src in sources {
        if let Some(arr) = src.get("groupIds").and_then(|v| v.as_array()) {
            for item in arr {
                match item {
                    serde_json::Value::String(s) if !s.trim().is_empty() => {
                        return s.trim().to_string();
                    }
                    serde_json::Value::Number(n) => return n.to_string(),
                    _ => {}
                }
            }
        }
    }
    String::new()
}

fn parse_e2ee_session_control_items(
    outer_cmd: u16,
    data: &serde_json::Value,
) -> Vec<crate::models::E2eeSessionControlItem> {
    let entries: Vec<&serde_json::Value> =
        if let Some(arr) = data.get("eesession").and_then(|v| v.as_array()) {
            arr.iter().collect()
        } else if [
            "sessionData",
            "uidFrom",
            "groupId",
            "grid",
            "tId",
            "destId",
            "groupIds",
        ]
        .iter()
        .any(|k| data.get(*k).is_some())
        {
            vec![data]
        } else {
            return Vec::new();
        };

    entries
        .into_iter()
        .map(|entry| {
            let item_cmd = entry
                .get("cmd")
                .and_then(|v| v.as_u64())
                .and_then(|n| u16::try_from(n).ok())
                .unwrap_or(outer_cmd);
            let msg_id = json_str(entry, "msgId");
            let session_raw = entry.get("sessionData").unwrap_or(entry);
            let session_obj: std::borrow::Cow<'_, serde_json::Value> = match session_raw {
                serde_json::Value::String(s) => serde_json::from_str::<serde_json::Value>(s.trim())
                    .map(std::borrow::Cow::Owned)
                    .unwrap_or_else(|_| std::borrow::Cow::Borrowed(session_raw)),
                other => std::borrow::Cow::Borrowed(other),
            };
            let s = session_obj.as_ref();
            let payload = match s.get("data") {
                Some(serde_json::Value::String(text)) => {
                    serde_json::from_str::<serde_json::Value>(text.trim())
                        .unwrap_or_else(|_| serde_json::Value::String(text.clone()))
                }
                Some(other) => other.clone(),
                None => s.clone(),
            };
            let sources = [s, entry];
            let uid_from = first_non_empty_json_str(&sources, &["uidFrom", "fromUid"]);
            let uid_to = first_non_empty_json_str(&sources, &["uidTo"]);
            let explicit_t_id = first_non_empty_json_str(&sources, &["tId"]);
            let resolved_group_id = {
                let direct = first_non_empty_json_str(&sources, &["groupId", "grid", "destId"]);
                if !direct.is_empty() {
                    direct
                } else if !explicit_t_id.is_empty() {
                    explicit_t_id.clone()
                } else {
                    first_group_id_from_array(&sources)
                }
            };
            let explicit_thread_id = first_non_empty_json_str(&sources, &["threadId"]);
            let thread_id = if !explicit_thread_id.is_empty() {
                explicit_thread_id
            } else {
                resolved_group_id.clone()
            };
            let t_id = if !explicit_t_id.is_empty() {
                explicit_t_id
            } else {
                resolved_group_id
            };
            let device_id = s
                .get("deviceId")
                .or_else(|| s.get("toDeviceId"))
                .or_else(|| entry.get("deviceId"))
                .or_else(|| entry.get("toDeviceId"))
                .and_then(json_val_i64)
                .unwrap_or(-1) as i32;
            let ts = s
                .get("ts")
                .or_else(|| entry.get("ts"))
                .and_then(json_val_i64)
                .unwrap_or(0);
            let req_server_ts = s
                .get("reqServerTs")
                .or_else(|| entry.get("reqServerTs"))
                .and_then(json_val_i64)
                .unwrap_or(0);
            let session_type = s
                .get("type")
                .or_else(|| entry.get("type"))
                .and_then(json_val_i64)
                .unwrap_or(-1) as i32;
            let delete_type = s
                .get("deleteType")
                .or_else(|| entry.get("deleteType"))
                .and_then(json_val_i64)
                .unwrap_or(-1) as i32;

            crate::models::E2eeSessionControlItem {
                cmd: item_cmd,
                msg_id,
                uid_from,
                uid_to,
                device_id,
                ts,
                req_server_ts,
                session_type,
                delete_type,
                thread_id,
                t_id,
                ignore: json_bool_or_int(s.get("ignore").or_else(|| entry.get("ignore"))),
                data: payload,
                raw: entry.clone(),
            }
        })
        .collect()
}

fn has_nonzero_envelope_error(val: &serde_json::Value) -> bool {
    ["error_code", "errorCode", "err"].iter().any(|key| {
        val.get(*key).is_some_and(|v| match v {
            serde_json::Value::Number(n) => n.as_i64().is_some_and(|c| c != 0),
            serde_json::Value::String(s) => s.trim().parse::<i64>().is_ok_and(|c| c != 0),
            _ => false,
        })
    })
}

#[derive(Debug, PartialEq, Eq)]
struct HandshakeQueueCmds {
    q_cmds: Vec<WsQueueCmd>,
    ctrl_q_cmds: Vec<WsQueueCmd>,
    bk_cmds: HashMap<String, String>,
}

fn extract_handshake_queue_cmds(
    parsed: &serde_json::Value,
    key: &str,
) -> Option<HandshakeQueueCmds> {
    let decoded_data = match parsed.get("data") {
        Some(serde_json::Value::String(raw_str)) => {
            let encrypt = parsed.get("encrypt").and_then(|v| v.as_u64()).unwrap_or(0) as u8;
            match crypto::decode_event_data(encrypt, raw_str, Some(key)) {
                Ok(v) => Some(v.get("data").cloned().unwrap_or(v)),
                Err(err) => {
                    tracing::warn!(error = %err, "Failed to decode WS handshake data");
                    None
                }
            }
        }
        Some(obj @ serde_json::Value::Object(_)) => {
            Some(obj.get("data").cloned().unwrap_or_else(|| obj.clone()))
        }
        _ => None,
    };

    let source = decoded_data
        .as_ref()
        .filter(|v| {
            v.get("qCmds").is_some()
                || v.get("ctrl_qCmds").is_some()
                || v.get("bk_cmds").is_some()
        })
        .or_else(|| {
            (parsed.get("qCmds").is_some()
                || parsed.get("ctrl_qCmds").is_some()
                || parsed.get("bk_cmds").is_some())
            .then_some(parsed)
        })?;

    let q_cmds = parse_queue_cmd_array(source.get("qCmds"));
    let ctrl_q_cmds = parse_queue_cmd_array(source.get("ctrl_qCmds"));
    let bk_cmds = parse_bk_cmds_map(source.get("bk_cmds"));
    if q_cmds.is_empty() && ctrl_q_cmds.is_empty() && bk_cmds.is_empty() {
        return None;
    }
    Some(HandshakeQueueCmds {
        q_cmds,
        ctrl_q_cmds,
        bk_cmds,
    })
}

fn parse_bk_cmds_map(val: Option<&serde_json::Value>) -> HashMap<String, String> {
    let Some(obj) = val.and_then(|v| v.as_object()) else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    for (k, v) in obj {
        let key = k.trim();
        let mapped = match v {
            serde_json::Value::String(s) => s.trim(),
            _ => continue,
        };
        if !key.is_empty() && !mapped.is_empty() {
            out.insert(key.to_string(), mapped.to_string());
        }
    }
    out
}

fn parse_queue_cmd_array(val: Option<&serde_json::Value>) -> Vec<WsQueueCmd> {
    let Some(arr) = val.and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        match serde_json::from_value::<WsQueueCmd>(item.clone()) {
            Ok(cmd) => out.push(cmd),
            Err(err) => {
                tracing::warn!(error = %err, "Skipping malformed WS queue command entry");
            }
        }
    }
    out
}

fn json_bool_or_int(val: Option<&serde_json::Value>) -> bool {
    match val {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        Some(serde_json::Value::String(s)) => {
            let trimmed = s.trim();
            trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
        }
        _ => false,
    }
}

fn json_opt_str(obj: &serde_json::Value, key: &str) -> Option<String> {
    match obj.get(key) {
        Some(serde_json::Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(serde_json::Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn parse_non_zero_id(val: Option<&serde_json::Value>) -> Option<String> {
    match val? {
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty() && trimmed != "0").then(|| trimmed.to_string())
        }
        serde_json::Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                (u != 0).then(|| u.to_string())
            } else if let Some(i) = n.as_i64() {
                (i != 0).then(|| i.to_string())
            } else {
                None
            }
        }
        _ => None,
    }
}

fn parse_reset_cursor_id(val: Option<&serde_json::Value>) -> Option<String> {
    match val? {
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        serde_json::Value::Number(n) => n.as_u64().map(|u| u.to_string()),
        _ => None,
    }
}

fn parse_queue_status_value(entry: &serde_json::Value) -> Option<WsQueueStatusEntry> {
    let obj = entry.as_object()?;
    let last_id = parse_non_zero_id(obj.get("lastId"));
    let ids = obj
        .get("ids")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| parse_non_zero_id(Some(item)))
                .collect()
        })
        .unwrap_or_default();
    let evict = json_bool_or_int(obj.get("evict"));
    Some(WsQueueStatusEntry {
        last_id,
        ids,
        evict,
    })
}

fn parse_queue_status_entry(
    data: &serde_json::Value,
    cmd: u16,
    sub_cmd: u8,
) -> Option<WsQueueStatusEntry> {
    let qs = data.get("queueStatus")?.as_object()?;
    let exact_key = format!("{cmd}_{sub_cmd}");
    if let Some(entry) = qs.get(&exact_key) {
        return parse_queue_status_value(entry);
    }
    let prefix = format!("{cmd}_");
    let mut matches = qs.iter().filter(|(k, _)| k.starts_with(&prefix));
    let (_, entry) = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    parse_queue_status_value(entry)
}

fn parse_all_queue_status_entries(
    data: &serde_json::Value,
    allowed_cmds: &[u16],
) -> Vec<(u16, u8, WsQueueStatusEntry)> {
    let Some(qs) = data.get("queueStatus").and_then(|v| v.as_object()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (key, val) in qs {
        let Some((cmd_str, sub_str)) = key.split_once('_') else {
            continue;
        };
        let Ok(cmd) = cmd_str.parse::<u16>() else {
            continue;
        };
        if !allowed_cmds.contains(&cmd) {
            continue;
        }
        let Ok(sub_cmd) = sub_str.parse::<u8>() else {
            continue;
        };
        let Some(entry) = parse_queue_status_value(val) else {
            continue;
        };
        if entry.last_id.is_none() && entry.ids.is_empty() && !entry.evict {
            continue;
        }
        out.push((cmd, sub_cmd, entry));
    }
    out
}

fn emit_queue_status_updates(
    data: &serde_json::Value,
    allowed_cmds: &[u16],
    event_tx: &mpsc::UnboundedSender<WsEvent>,
) {
    for (cmd, sub_cmd, entry) in parse_all_queue_status_entries(data, allowed_cmds) {
        let _ = event_tx.send(WsEvent::QueueStatusUpdated {
            cmd,
            sub_cmd,
            last_id: entry.last_id,
            ids: entry.ids,
            evict: entry.evict,
        });
    }
}

fn normalize_queue_cursor(cursor: Option<String>) -> Option<String> {
    cursor.and_then(|s| {
        let trimmed = s.trim();
        (!trimmed.is_empty() && trimmed != "0").then(|| trimmed.to_string())
    })
}

fn pick_newer_numeric_cursor(a: Option<String>, b: Option<String>) -> Option<String> {
    match (normalize_queue_cursor(a), normalize_queue_cursor(b)) {
        (None, None) => None,
        (Some(x), None) | (None, Some(x)) => Some(x),
        (Some(x), Some(y)) => {
            let take_y = match (x.parse::<u128>(), y.parse::<u128>()) {
                (Ok(nx), Ok(ny)) => ny > nx,
                _ => (y.len(), y.as_str()) > (x.len(), x.as_str()),
            };
            if take_y { Some(y) } else { Some(x) }
        }
    }
}

fn pick_queue_cursor(
    data: &serde_json::Value,
    qs_last_id: Option<String>,
    more: bool,
) -> Option<String> {
    if more {
        normalize_queue_cursor(json_opt_str(data, "lastActionId"))
            .or_else(|| normalize_queue_cursor(json_opt_str(data, "lastId")))
            .or_else(|| normalize_queue_cursor(qs_last_id))
    } else {
        [
            json_opt_str(data, "lastActionId"),
            json_opt_str(data, "lastId"),
            qs_last_id,
        ]
        .into_iter()
        .fold(None, pick_newer_numeric_cursor)
    }
}

fn parse_offline_clear_unreads(data: &serde_json::Value, cmd: u16) -> Vec<(String, i32, String)> {
    let Some(arr) = data.get("clearUnreads").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let parsed = parse_inline_json_or_object(Some(item), false)?;
            let obj = parsed.as_object()?;
            let id_to = pick_non_empty_str(&[Some(parsed.as_ref())], &["idTo", "id_to", "uid"]);
            let last_msg_id =
                pick_non_empty_str(&[Some(parsed.as_ref())], &["lastMsgId", "last_msg_id"]);
            if id_to.is_empty() || last_msg_id == "0" {
                return None;
            }
            let is_group = obj
                .get("isGroup")
                .or_else(|| obj.get("is_group"))
                .filter(|v| !v.is_null())
                .map(|v| i32::from(json_bool_or_int(Some(v))))
                .unwrap_or_else(|| i32::from(matches!(cmd, 511 | 711)));
            Some((id_to, is_group, last_msg_id))
        })
        .collect()
}

fn emit_msg_or_undo(
    self_uid: &str,
    self_listen: bool,
    item: serde_json::Value,
    thread_type: ThreadType,
    event_tx: &mpsc::UnboundedSender<WsEvent>,
) -> Result<()> {
    let raw: RawZaloMessage = serde_json::from_value(item)?;
    if is_delete_message(&raw) {
        let del = DeleteMessageEvent::from_raw(self_uid, &raw, thread_type)?;
        if del.is_self && !self_listen {
            return Ok(());
        }
        let _ = event_tx.send(WsEvent::Delete(vec![del]));
    } else if is_undo_message(&raw) {
        let undo = UndoEvent::from_raw(self_uid, raw, thread_type == ThreadType::Group)?;
        if undo.is_self && !self_listen {
            return Ok(());
        }
        let _ = event_tx.send(WsEvent::Undo(undo));
    } else {
        let msg = ZaloMessage::from_raw(self_uid, raw, thread_type);
        if msg.is_self && !self_listen {
            return Ok(());
        }
        let _ = event_tx.send(WsEvent::Message(msg));
    }
    Ok(())
}

fn parse_delivered_event(
    self_uid: &str,
    item: &serde_json::Value,
    thread_type: ThreadType,
) -> DeliveredEvent {
    let delivered_uids = json_str_vec(item, "deliveredUids");
    let seen_uids = json_str_vec(item, "seenUids");
    let (thread_id, is_self) = match thread_type {
        ThreadType::User => (
            delivered_uids.first().cloned().unwrap_or_default(),
            false,
        ),
        ThreadType::Group => (
            json_str(item, "groupId"),
            delivered_uids.iter().any(|u| u == self_uid),
        ),
    };
    DeliveredEvent {
        thread_type,
        thread_id,
        msg_id: json_str(item, "msgId"),
        real_msg_id: json_str(item, "realMsgId"),
        seen: item.get("seen").and_then(|v| v.as_i64()).unwrap_or(0) as i32,
        delivered_uids,
        seen_uids,
        m_s_ts: item.get("mSTs").and_then(|v| v.as_i64()).unwrap_or(0),
        is_self,
    }
}

fn parse_seen_event(
    self_uid: &str,
    item: &serde_json::Value,
    thread_type: ThreadType,
) -> SeenEvent {
    let seen_uids = json_str_vec(item, "seenUids");
    let (thread_id, is_self) = match thread_type {
        ThreadType::User => {
            let raw_id = json_str(item, "idTo");
            let uid_from = json_str(item, "uidFrom");
            let tid = if raw_id == "0" {
                if !uid_from.is_empty() && uid_from != "0" && uid_from != self_uid {
                    uid_from.clone()
                } else if let Some(peer) = seen_uids
                    .iter()
                    .find(|u| !u.is_empty() && *u != "0" && *u != self_uid)
                {
                    peer.clone()
                } else {
                    self_uid.to_string()
                }
            } else {
                raw_id
            };
            let is_self = if !seen_uids.is_empty() {
                !self_uid.is_empty() && seen_uids.iter().any(|u| u == self_uid)
            } else {
                !self_uid.is_empty() && uid_from == self_uid
            };
            (tid, is_self)
        }
        ThreadType::Group => (
            json_str(item, "groupId"),
            seen_uids.iter().any(|u| u == self_uid),
        ),
    };
    SeenEvent {
        thread_type,
        thread_id,
        msg_id: json_str(item, "msgId"),
        real_msg_id: json_str(item, "realMsgId"),
        seen_uids,
        is_self,
    }
}

fn json_str(v: &serde_json::Value, key: &str) -> String {
    match v.get(key) {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Number(n)) => n.to_string(),
        Some(serde_json::Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn json_str_vec(v: &serde_json::Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|el| match el {
                    serde_json::Value::String(s) => Some(s.clone()),
                    serde_json::Value::Number(n) => Some(n.to_string()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn extract_control_content<'a>(
    ctrl: &'a serde_json::Value,
) -> Option<std::borrow::Cow<'a, serde_json::Value>> {
    let raw = ctrl
        .get("content")
        .or_else(|| ctrl.get("act_type").map(|_| ctrl))?;
    match raw {
        serde_json::Value::String(s) => serde_json::from_str::<serde_json::Value>(s.trim())
            .ok()
            .map(std::borrow::Cow::Owned),
        other => Some(std::borrow::Cow::Borrowed(other)),
    }
}

fn parse_inline_json_or_object<'a>(
    val: Option<&'a serde_json::Value>,
    wrap_braces_fallback: bool,
) -> Option<std::borrow::Cow<'a, serde_json::Value>> {
    match val? {
        v @ serde_json::Value::Object(_) => Some(std::borrow::Cow::Borrowed(v)),
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return None;
            }
            if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(trimmed) {
                return Some(std::borrow::Cow::Owned(parsed));
            }
            if wrap_braces_fallback && !trimmed.starts_with('{') {
                let wrapped = format!("{{{trimmed}}}");
                if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&wrapped) {
                    return Some(std::borrow::Cow::Owned(parsed));
                }
            }
            None
        }
        _ => None,
    }
}

fn pick_non_empty_str(
    sources: &[Option<&serde_json::Value>],
    keys: &[&str],
) -> String {
    for src in sources.iter().flatten() {
        for key in keys {
            if let Some(val) = src.get(*key) {
                match val {
                    serde_json::Value::String(s) if !s.trim().is_empty() => {
                        return s.trim().to_string();
                    }
                    serde_json::Value::Number(n) => return n.to_string(),
                    _ => {}
                }
            }
        }
    }
    String::new()
}

fn json_i64(v: &serde_json::Value, key: &str) -> Option<i64> {
    v.get(key).and_then(|val| {
        val.as_i64()
            .or_else(|| val.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
    })
}

fn extract_upload_done(act_type: &str, content: &serde_json::Value) -> Option<UploadDoneData> {
    let file_id = match content.get("fileId") {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    let data_cow = parse_inline_json_or_object(content.get("data"), false);
    let sources = [data_cow.as_deref(), Some(content)];
    let file_url = match act_type {
        "file_done" | "video_done" => pick_non_empty_str(&sources, &["url"]),
        "voice_aac_success" => pick_non_empty_str(&sources, &["6", "aac", "5", "amr", "url"]),
        "photo_success" => pick_non_empty_str(
            &sources,
            &["org", "hd", "thumb", "url", "normalUrl", "oriUrl", "hdUrl", "thumbUrl"],
        ),
        _ => return None,
    };
    Some(UploadDoneData { file_url, file_id })
}

fn resolve_upload_done(
    done: UploadDoneData,
    upload_callbacks: &UploadCallbacksMap,
    completed_uploads: &CompletedUploadsMap,
    event_tx: &mpsc::UnboundedSender<WsEvent>,
) {
    let file_id = done.file_id.clone();
    let pending_sender = {
        let mut callbacks = upload_callbacks.lock().unwrap_or_else(|e| e.into_inner());
        let sender = callbacks.remove(&file_id);
        if sender.is_none() && !file_id.is_empty() {
            let mut completed = completed_uploads.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            completed.retain(|_, (ts, _)| now.saturating_duration_since(*ts) <= COMPLETED_UPLOAD_TTL);
            completed.insert(file_id, (now, done.clone()));
        }
        sender
    };
    if let Some(sender) = pending_sender {
        let _ = sender.send(done.clone());
    }
    let _ = event_tx.send(WsEvent::UploadAttachment(done));
}

fn dispatch_ctrl_action(action: &serde_json::Value, event_tx: &mpsc::UnboundedSender<WsEvent>) {
    let act_type = action.get("act_type").and_then(|v| v.as_str()).unwrap_or("");
    let act = action.get("act").and_then(|v| v.as_str()).unwrap_or("");

    match act_type {
        "typing" | "fsending" => {
            let is_file_sending = act_type == "fsending";
            let is_group = if is_file_sending {
                match act {
                    "sending" => false,
                    "gsending" => true,
                    _ => return,
                }
            } else {
                match act {
                    "typing" => false,
                    "gtyping" => true,
                    _ => return,
                }
            };
            let Some(parsed) = parse_inline_json_or_object(action.get("data"), true) else {
                tracing::warn!(act_type, "Skipping malformed WS typing/fsending payload");
                return;
            };
            let parsed = parsed.as_ref();
            let uid = json_str(parsed, "uid");
            let gid = json_opt_str(parsed, "gid");
            let ts = json_i64(parsed, "ts").unwrap_or(0);
            let is_pc = json_i64(parsed, "isPC").unwrap_or(0) as i32;
            let (thread_type, thread_id, out_gid) = if is_group {
                (ThreadType::Group, gid.clone().unwrap_or_default(), gid)
            } else {
                (ThreadType::User, uid.clone(), None)
            };
            let _ = event_tx.send(WsEvent::Typing(TypingEvent {
                thread_type,
                thread_id,
                uid,
                gid: out_gid,
                ts,
                is_pc,
                is_file_sending,
            }));
        }
        "profile" if act == "online_status" => {
            let parsed = parse_inline_json_or_object(action.get("data"), true);
            let sources = [parsed.as_deref(), Some(action)];
            let uid = pick_non_empty_str(&sources, &["uid", "userId"]);
            if uid.is_empty() {
                return;
            }
            let last_online_ms = sources
                .iter()
                .flatten()
                .find_map(|src| json_i64(src, "lastOnline").or_else(|| json_i64(src, "last_online")))
                .unwrap_or(0);
            let _ = event_tx.send(WsEvent::PresenceUpdate { uid, last_online_ms });
        }
        other => {
            if let Some(ev) = ControlSyncEvent::from_ctrl_action(other, act, action) {
                let _ = event_tx.send(WsEvent::ControlSync(ev));
            } else {
                tracing::debug!(act_type = %other, act = %act, "ignoring unhandled control sync act_type");
            }
        }
    }
}

fn parse_json_string_field(obj: &mut serde_json::Map<String, serde_json::Value>, key: &str) {
    if let Some(serde_json::Value::String(raw)) = obj.get(key) {
        let trimmed = raw.trim();
        if !trimmed.is_empty()
            && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(trimmed)
        {
            obj.insert(key.to_string(), parsed);
        }
    }
}

fn normalize_voip_raw_content(content: &serde_json::Value) -> serde_json::Value {
    let mut normalized = content.clone();
    if let Some(obj) = normalized.as_object_mut() {
        parse_json_string_field(obj, "data");
        parse_json_string_field(obj, "params");
        if let Some(data_obj) = obj.get_mut("data").and_then(|v| v.as_object_mut()) {
            parse_json_string_field(data_obj, "params");
        }
    }
    normalized
}

fn emit_voip_control(content: &serde_json::Value, event_tx: &mpsc::UnboundedSender<WsEvent>) {
    let normalized = normalize_voip_raw_content(content);
    if let Some(ev) = ControlSyncEvent::parse_voip_event(&normalized) {
        let _ = event_tx.send(WsEvent::ControlSync(ev));
    }
    if let Some(detail_ev) = ControlSyncEvent::parse_voip_call_event(&normalized) {
        let _ = event_tx.send(WsEvent::ControlSync(detail_ev));
    }
    let _ = event_tx.send(WsEvent::ControlSync(ControlSyncEvent::VoipRaw(
        normalized,
    )));
}

fn dispatch_voip_frame(data: &serde_json::Value, event_tx: &mpsc::UnboundedSender<WsEvent>) {
    let mut saw_array = false;
    for key in ["controls", "voips", "calls"] {
        if let Some(arr) = data.get(key).and_then(|v| v.as_array()) {
            saw_array = true;
            if arr.is_empty() {
                continue;
            }
            let allow_direct_item = matches!(key, "voips" | "calls");
            for item in arr {
                if let Some(content) = extract_control_content(item) {
                    emit_voip_control(content.as_ref(), event_tx);
                } else if allow_direct_item {
                    if item.is_object() {
                        emit_voip_control(item, event_tx);
                    } else if let Some(s) = item.as_str()
                        && let Ok(parsed_item) = serde_json::from_str::<serde_json::Value>(s.trim())
                        && parsed_item.is_object()
                    {
                        emit_voip_control(&parsed_item, event_tx);
                    }
                }
            }
            return;
        }
    }
    if !saw_array {
        emit_voip_control(data, event_tx);
    }
}

fn extract_clear_unread_thread_ids(data: &serde_json::Value) -> Vec<String> {
    const ID_KEYS: [&str; 9] = [
        "idTo",
        "threadId",
        "thread_id",
        "grid",
        "groupId",
        "group_id",
        "uid",
        "userId",
        "id",
    ];
    const CONTAINER_KEYS: [&str; 7] = [
        "clearUnreads",
        "unreads",
        "threadIds",
        "threads",
        "ids",
        "uids",
        "grids",
    ];

    fn push_unique(out: &mut Vec<String>, candidate: String) {
        let trimmed = candidate.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_string());
        }
    }

    fn collect_from_value(val: &serde_json::Value, out: &mut Vec<String>) {
        match val {
            serde_json::Value::String(s) => {
                let trimmed = s.trim();
                if (trimmed.starts_with('[') || trimmed.starts_with('{'))
                    && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(trimmed)
                {
                    collect_from_value(&parsed, out);
                    return;
                }
                push_unique(out, trimmed.to_string());
            }
            serde_json::Value::Number(n) => push_unique(out, n.to_string()),
            serde_json::Value::Array(arr) => {
                for item in arr {
                    collect_from_value(item, out);
                }
            }
            serde_json::Value::Object(map) => {
                let id = pick_non_empty_str(&[Some(val)], &ID_KEYS);
                if !id.is_empty() {
                    push_unique(out, id);
                } else {
                    for key in map.keys() {
                        push_unique(out, key.clone());
                    }
                }
            }
            _ => {}
        }
    }

    let mut out = Vec::new();
    let mut matched_container = false;
    for key in CONTAINER_KEYS {
        if let Some(val) = data.get(key) {
            matched_container = true;
            collect_from_value(val, &mut out);
        }
    }
    if !matched_container {
        match data {
            serde_json::Value::Array(_) => collect_from_value(data, &mut out),
            serde_json::Value::Object(_) => {
                let id = pick_non_empty_str(&[Some(data)], &ID_KEYS);
                if !id.is_empty() {
                    push_unique(&mut out, id);
                }
            }
            _ => {}
        }
    }
    out
}

fn parse_reactions_cleared_events(data: &serde_json::Value) -> Vec<ControlSyncEvent> {
    fn parse_item(item: &serde_json::Value, force_group: Option<bool>) -> Option<ControlSyncEvent> {
        if !item.is_object() {
            return None;
        }
        let group_id_hint = pick_non_empty_str(&[Some(item)], &["grid", "groupId", "group_id"]);
        let is_group = force_group.unwrap_or_else(|| {
            json_bool_or_int(item.get("isGroup").or_else(|| item.get("is_group")))
                || item.get("threadType").and_then(|v| v.as_i64()) == Some(1)
                || !group_id_hint.is_empty()
        });
        let thread_id = pick_non_empty_str(
            &[Some(item)],
            &[
                "idTo",
                "threadId",
                "thread_id",
                "grid",
                "groupId",
                "group_id",
                "uid",
                "userId",
            ],
        );
        let msg_id = pick_non_empty_str(&[Some(item)], &["lastMsgId", "msgId", "msg_id"]);
        if thread_id.is_empty() && msg_id.is_empty() {
            return None;
        }
        Some(ControlSyncEvent::ReactionsCleared {
            thread_type: if is_group {
                ThreadType::Group
            } else {
                ThreadType::User
            },
            thread_id,
            msg_id,
        })
    }

    let mut out = Vec::new();
    for (key, hint) in [
        ("clearUnreads", None),
        ("reacts", Some(false)),
        ("reactGroups", Some(true)),
        ("items", None),
    ] {
        if let Some(arr) = data.get(key).and_then(|v| v.as_array()) {
            for item in arr {
                if let Some(ev) = parse_item(item, hint) {
                    out.push(ev);
                }
            }
        }
    }
    if out.is_empty() {
        if let Some(arr) = data.as_array() {
            for item in arr {
                if let Some(ev) = parse_item(item, None) {
                    out.push(ev);
                }
            }
        } else if let Some(ev) = parse_item(data, None) {
            out.push(ev);
        }
    }
    out
}

fn parse_interactive_file_actions(val: &serde_json::Value) -> Vec<InteractiveFileAction> {
    fn unwrap_json_val(v: &serde_json::Value) -> serde_json::Value {
        match v {
            serde_json::Value::String(s) => {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    serde_json::Value::Null
                } else {
                    serde_json::from_str::<serde_json::Value>(trimmed)
                        .unwrap_or_else(|_| v.clone())
                }
            }
            other => other.clone(),
        }
    }

    let mut current = unwrap_json_val(val);
    if let Some(inner) = current.get("data").cloned() {
        let unwrapped = unwrap_json_val(&inner);
        if !unwrapped.is_null() {
            current = unwrapped;
        }
    }

    let arr_opt = current.as_array().or_else(|| {
        ["items", "actions", "files", "list", "data"]
            .iter()
            .find_map(|k| current.get(*k).and_then(|v| v.as_array()))
    });

    if let Some(arr) = arr_opt {
        return arr
            .iter()
            .filter(|v| v.is_object())
            .filter_map(|item| serde_json::from_value::<InteractiveFileAction>(item.clone()).ok())
            .collect();
    }

    if current.is_object()
        && let Ok(single) = serde_json::from_value::<InteractiveFileAction>(current)
        && (!single.id.is_empty()
            || !single.global_msg_id.is_empty()
            || !single.client_msg_id.is_empty()
            || !single.thread_id.is_empty())
    {
        return vec![single];
    }

    Vec::new()
}

fn parse_pull_interactive_file_actions_response(
    resp: &serde_json::Value,
) -> (Vec<InteractiveFileAction>, bool) {
    let mut has_more = json_bool_or_int(
        resp.get("hasMore")
            .or_else(|| resp.get("has_more"))
            .or_else(|| resp.get("more")),
    );
    if !has_more && let Some(inner) = resp.get("data") {
        let parsed_inner = match inner {
            serde_json::Value::String(s) => {
                serde_json::from_str::<serde_json::Value>(s.trim()).ok()
            }
            serde_json::Value::Object(_) => Some(inner.clone()),
            _ => None,
        };
        if let Some(obj) = parsed_inner {
            has_more = json_bool_or_int(
                obj.get("hasMore")
                    .or_else(|| obj.get("has_more"))
                    .or_else(|| obj.get("more")),
            );
        }
    }
    let actions = parse_interactive_file_actions(resp);
    (actions, has_more)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    fn make_frame(version: u8, cmd: u16, sub_cmd: u8, payload: &serde_json::Value) -> Vec<u8> {
        encode_ws_frame(version, cmd, sub_cmd, payload).unwrap()
    }

    #[test]
    fn binary_header_encode_decode_roundtrip() {
        for (ver, cmd, sub) in [(1u8, 1u16, 1u8), (1, 2, 1), (1, 501, 0), (1, 521, 0), (1, 3000, 0)]
        {
            let data = serde_json::json!({ "eventId": 12345 });
            let frame = encode_ws_frame(ver, cmd, sub, &data).unwrap();
            let (dv, dcmd, dsub) = decode_ws_header(&frame).unwrap();
            assert_eq!((dv, dcmd, dsub), (ver, cmd, sub));
            let decoded: serde_json::Value = serde_json::from_slice(&frame[4..]).unwrap();
            assert_eq!(decoded, data);
        }
        assert!(decode_ws_header(&[1, 2, 3]).is_err());
    }

    #[test]
    fn dispatches_cipher_key_messages_typing_file_done_and_duplicate() {
        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec!["wss://ws1-msg.chat.zalo.me".into()],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let callbacks: UploadCallbacksMap = Arc::new(Mutex::new(HashMap::new()));
        let (done_tx, mut done_rx) = oneshot::channel();
        callbacks.lock().unwrap().insert("file_99".into(), done_tx);

        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let mut cipher_key = None;
        let mut ping_active = false;
        let mut dup = false;
        let mut retries: HashMap<u16, u32> = HashMap::new();
        retries.insert(1006, 2);

        // 1/1 cipher key activates ping without prematurely clearing backoff
        let frame_key = make_frame(1, 1, 1, &serde_json::json!({ "key": "ABEiM0RVZneImaq7zN3u/w==" }));
        handle_binary_frame(&frame_key, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &ev_tx, &mut dup, &mut retries).unwrap();
        assert!(ping_active);
        assert_eq!(retries.get(&1006), Some(&2));
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::Connected));
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::CipherKey(_)));

        // 501/0 unencrypted user message + self message filtered out
        let inner_501 = serde_json::json!({
            "data": {
                "msgs": [
                    {
                        "msgId": "10",
                        "cliMsgId": "10",
                        "msgType": "webchat",
                        "uidFrom": "20002",
                        "idTo": "0",
                        "ts": "1700000001",
                        "content": "Hello Rust"
                    },
                    {
                        "msgId": "11",
                        "cliMsgId": "11",
                        "msgType": "webchat",
                        "uidFrom": "0",
                        "idTo": "20002",
                        "ts": "1700000002",
                        "content": "Echo self"
                    }
                ]
            }
        });
        let frame_501 = make_frame(1, 501, 0, &serde_json::json!({
            "encrypt": 0,
            "data": inner_501.to_string(),
        }));
        handle_binary_frame(&frame_501, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &ev_tx, &mut dup, &mut retries).unwrap();
        match ev_rx.try_recv().unwrap() {
            WsEvent::Message(m) => {
                assert_eq!(m.content.as_text(), Some("Hello Rust"));
                assert_eq!(m.thread_id, "20002");
            }
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(ev_rx.try_recv().is_err(), "self message should be filtered");

        // 601/0 file_done callback trigger
        let inner_601 = serde_json::json!({
            "data": {
                "controls": [
                    {
                        "content": {
                            "act_type": "file_done",
                            "fileId": "file_99",
                            "data": { "url": "https://dl.zalo.me/file_99.pdf" }
                        }
                    }
                ]
            }
        });
        let frame_601 = make_frame(1, 601, 0, &serde_json::json!({
            "encrypt": 0,
            "data": inner_601.to_string(),
        }));
        handle_binary_frame(&frame_601, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &ev_tx, &mut dup, &mut retries).unwrap();
        let uploaded = done_rx.try_recv().unwrap();
        assert_eq!(uploaded.file_id, "file_99");
        assert_eq!(uploaded.file_url, "https://dl.zalo.me/file_99.pdf");
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::UploadAttachment(_)));

        // 602/0 typing without outer braces
        let inner_602 = serde_json::json!({
            "data": {
                "actions": [
                    {
                        "act_type": "typing",
                        "act": "typing",
                        "data": "\"uid\":\"20002\",\"ts\":\"1700000010\",\"isPC\":1"
                    }
                ]
            }
        });
        let frame_602 = make_frame(1, 602, 0, &serde_json::json!({
            "encrypt": 0,
            "data": inner_602.to_string(),
        }));
        handle_binary_frame(&frame_602, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &ev_tx, &mut dup, &mut retries).unwrap();
        match ev_rx.try_recv().unwrap() {
            WsEvent::Typing(t) => {
                assert_eq!(t.thread_type, ThreadType::User);
                assert_eq!(t.uid, "20002");
                assert_eq!(t.is_pc, 1);
                assert!(!t.is_file_sending);
            }
            other => panic!("unexpected event: {other:?}"),
        }

        // 3000/0 duplicate connection
        let frame_3000 = make_frame(1, 3000, 0, &serde_json::json!({}));
        handle_binary_frame(&frame_3000, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &ev_tx, &mut dup, &mut retries).unwrap();
        assert!(dup);
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::DuplicateConnection));
    }

    #[test]
    fn dispatches_group_undo_reaction_receipts_and_encrypted_gcm_frame() {
        use aes_gcm::{
            AesGcm, KeyInit,
            aead::{Aead, Payload, consts::U16},
        };
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write;

        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec!["wss://ws1-msg.chat.zalo.me".into()],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let callbacks: UploadCallbacksMap = Arc::new(Mutex::new(HashMap::new()));
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let key_b64 = "ABEiM0RVZneImaq7zN3u/w==";
        let key_bytes = STANDARD.decode(key_b64).unwrap();
        let mut cipher_key = Some(key_b64.to_string());
        let mut ping_active = true;
        let mut dup = false;
        let mut retries = HashMap::new();

        // Encrypt a 521/0 group message + undo frame using encrypt = 2 (AES-GCM 16-byte nonce + zlib)
        let inner_521 = serde_json::json!({
            "data": {
                "groupMsgs": [
                    {
                        "msgId": "200",
                        "cliMsgId": "201",
                        "msgType": "webchat",
                        "uidFrom": "30003",
                        "idTo": "90009",
                        "ts": "1700000100",
                        "content": "Encrypted group msg"
                    },
                    {
                        "msgId": "202",
                        "cliMsgId": "203",
                        "msgType": "chat.undo",
                        "uidFrom": "30003",
                        "idTo": "90009",
                        "ts": "1700000101",
                        "content": {
                            "globalMsgId": 200,
                            "cliMsgId": 201,
                            "deleteMsg": 1,
                            "srcId": 30003,
                            "destId": 90009
                        }
                    }
                ]
            }
        });
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(inner_521.to_string().as_bytes()).unwrap();
        let compressed = encoder.finish().unwrap();

        let iv = [7u8; 16];
        let aad = [9u8; 16];
        let cipher = AesGcm::<aes::Aes128, U16>::new_from_slice(&key_bytes).unwrap();
        let ct = cipher
            .encrypt(
                (&iv).into(),
                Payload {
                    msg: &compressed,
                    aad: &aad,
                },
            )
            .unwrap();
        let mut full = Vec::with_capacity(32 + ct.len());
        full.extend_from_slice(&iv);
        full.extend_from_slice(&aad);
        full.extend_from_slice(&ct);
        let b64 = STANDARD.encode(full);
        let frame_521 = make_frame(1, 521, 0, &serde_json::json!({ "encrypt": 2, "data": b64 }));
        handle_binary_frame(&frame_521, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &ev_tx, &mut dup, &mut retries).unwrap();

        match ev_rx.try_recv().unwrap() {
            WsEvent::Message(m) => {
                assert_eq!(m.thread_type, ThreadType::Group);
                assert_eq!(m.thread_id, "90009");
                assert_eq!(m.content.as_text(), Some("Encrypted group msg"));
            }
            other => panic!("unexpected event: {other:?}"),
        }
        match ev_rx.try_recv().unwrap() {
            WsEvent::Undo(u) => {
                assert!(u.is_group);
                assert_eq!(u.content.global_msg_id, "200");
            }
            other => panic!("unexpected event: {other:?}"),
        }

        // 612/0 reaction + 522/0 delivered & seen
        let inner_612 = serde_json::json!({
            "data": {
                "reacts": [{
                    "actionId": "1",
                    "msgId": "50",
                    "cliMsgId": "51",
                    "msgType": "chat.reaction",
                    "uidFrom": "20002",
                    "idTo": "0",
                    "content": "{\"rMsg\":[{\"gMsgID\":10,\"cMsgID\":10,\"msgType\":1}],\"rIcon\":\":>\",\"rType\":0,\"source\":6}",
                    "ts": "1700000102",
                    "ttl": 0
                }],
                "reactGroups": []
            }
        });
        let frame_612 = make_frame(1, 612, 0, &serde_json::json!({ "encrypt": 0, "data": inner_612.to_string() }));
        handle_binary_frame(&frame_612, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &ev_tx, &mut dup, &mut retries).unwrap();
        match ev_rx.try_recv().unwrap() {
            WsEvent::Reaction(r) => assert_eq!(r.kind, crate::models::ReactionKind::Haha),
            other => panic!("unexpected event: {other:?}"),
        }

        let inner_522 = serde_json::json!({
            "data": {
                "delivereds": [{ "msgId": "200", "seen": 0, "deliveredUids": ["30003"], "seenUids": [], "realMsgId": "200", "mSTs": 1, "groupId": "90009" }],
                "groupSeens": [{ "msgId": "200", "groupId": "90009", "seenUids": ["30003"] }]
            }
        });
        let frame_522 = make_frame(1, 522, 0, &serde_json::json!({ "encrypt": 0, "data": inner_522.to_string() }));
        handle_binary_frame(&frame_522, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &ev_tx, &mut dup, &mut retries).unwrap();
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::DeliveredMessages(_)));
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::SeenMessages(_)));
    }

    #[test]
    fn old_messages_skips_malformed_items_and_decode_errors_include_frame_context() {
        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec!["wss://ws1-msg.chat.zalo.me".into()],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let callbacks: UploadCallbacksMap = Arc::new(Mutex::new(HashMap::new()));
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let mut cipher_key = None;
        let mut ping_active = false;
        let mut dup = false;
        let mut retries = HashMap::new();

        let inner_510 = serde_json::json!({
            "data": {
                "more": true,
                "lastActionId": 987654,
                "msgs": [
                    { "msgId": "bad", "ts": "not-a-number" },
                    {
                        "msgId": "300",
                        "cliMsgId": "301",
                        "msgType": "webchat",
                        "uidFrom": "20002",
                        "idTo": "0",
                        "ts": "1700000200",
                        "content": "Recovered user history"
                    }
                ]
            }
        });
        let frame_510 = make_frame(
            1,
            510,
            1,
            &serde_json::json!({ "encrypt": 0, "data": inner_510.to_string() }),
        );
        handle_binary_frame(
            &frame_510,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        match ev_rx.try_recv().unwrap() {
            WsEvent::OldMessagesPage {
                thread_type,
                cmd,
                sub_cmd,
                error_code,
                messages,
                undos,
                deletes,
                more,
                last_action_id,
                queue_last_id,
                reset_last_action_id,
                queue_ids,
                evict,
                oa_thread_ids,
                clear_unreads,
            } => {
                assert_eq!(thread_type, ThreadType::User);
                assert_eq!((cmd, sub_cmd), (510, 1));
                assert_eq!(error_code, 0);
                assert!(more);
                assert_eq!(last_action_id.as_deref(), Some("987654"));
                assert_eq!(queue_last_id, None);
                assert_eq!(reset_last_action_id, None);
                assert_eq!(messages.len(), 1);
                assert_eq!(messages[0].msg_id, "300");
                assert!(undos.is_empty());
                assert!(deletes.is_empty());
                assert!(queue_ids.is_empty());
                assert!(!evict);
                assert!(oa_thread_ids.is_empty());
                assert!(clear_unreads.is_empty());
            }
            other => panic!("unexpected event: {other:?}"),
        }

        let inner_511 = serde_json::json!({
            "data": {
                "more": 1,
                "lastActionId": "8888",
                "groupMsgs": [
                    null,
                    {
                        "msgId": "400",
                        "cliMsgId": "401",
                        "msgType": "webchat",
                        "uidFrom": "30003",
                        "idTo": "90009",
                        "ts": 1700000300,
                        "content": "Recovered group history"
                    }
                ]
            }
        });
        let frame_511 = make_frame(
            1,
            511,
            1,
            &serde_json::json!({ "encrypt": 0, "data": inner_511.to_string() }),
        );
        handle_binary_frame(
            &frame_511,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        match ev_rx.try_recv().unwrap() {
            WsEvent::OldMessagesPage {
                thread_type,
                cmd,
                sub_cmd,
                error_code,
                messages,
                undos,
                deletes,
                more,
                last_action_id,
                queue_last_id,
                reset_last_action_id,
                queue_ids,
                evict,
                oa_thread_ids,
                clear_unreads,
            } => {
                assert_eq!(thread_type, ThreadType::Group);
                assert_eq!((cmd, sub_cmd), (511, 1));
                assert_eq!(error_code, 0);
                assert!(more);
                assert_eq!(last_action_id.as_deref(), Some("8888"));
                assert_eq!(queue_last_id, None);
                assert_eq!(reset_last_action_id, None);
                assert_eq!(messages.len(), 1);
                assert_eq!(messages[0].msg_id, "400");
                assert!(undos.is_empty());
                assert!(deletes.is_empty());
                assert!(queue_ids.is_empty());
                assert!(!evict);
                assert!(oa_thread_ids.is_empty());
                assert!(clear_unreads.is_empty());
            }
            other => panic!("unexpected event: {other:?}"),
        }

        let bad_frame = make_frame(
            1,
            501,
            0,
            &serde_json::json!({ "encrypt": 2, "data": "not-encrypted" }),
        );
        let err = handle_binary_frame(
            &bad_frame,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("WS frame (v=1, cmd=501, sub=0) decode failed:")
        );
    }

    #[test]
    fn handshake_parses_queue_cmds_and_malformed_loops_continue() {
        use aes_gcm::{
            AesGcm, KeyInit,
            aead::{Aead, Payload, consts::U16},
        };
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write;

        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec!["wss://ws1-msg.chat.zalo.me".into()],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let callbacks: UploadCallbacksMap = Arc::new(Mutex::new(HashMap::new()));
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let key_b64 = "ABEiM0RVZneImaq7zN3u/w==";
        let key_bytes = STANDARD.decode(key_b64).unwrap();
        let mut cipher_key = None;
        let mut ping_active = false;
        let mut dup = false;
        let mut retries: HashMap<u16, u32> = HashMap::new();
        retries.insert(3003, 4);

        let handshake_inner = serde_json::json!({
            "data": {
                "qCmds": [{ "cmd": 510, "subCmd": 0 }, { "cmd": "511", "subCmd": "1" }],
                "ctrl_qCmds": [{ "cmd": 610, "subCmd": 0 }]
            }
        });
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(handshake_inner.to_string().as_bytes()).unwrap();
        let compressed = encoder.finish().unwrap();
        let iv = [3u8; 16];
        let aad = [5u8; 16];
        let cipher = AesGcm::<aes::Aes128, U16>::new_from_slice(&key_bytes).unwrap();
        let ct = cipher
            .encrypt((&iv).into(), Payload { msg: &compressed, aad: &aad })
            .unwrap();
        let mut full = Vec::with_capacity(32 + ct.len());
        full.extend_from_slice(&iv);
        full.extend_from_slice(&aad);
        full.extend_from_slice(&ct);
        let frame_1_1 = make_frame(
            1,
            1,
            1,
            &serde_json::json!({ "key": key_b64, "encrypt": 2, "data": STANDARD.encode(full) }),
        );
        handle_binary_frame(
            &frame_1_1,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        assert_eq!(retries.get(&3003), Some(&4));
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::Connected));
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::CipherKey(_)));
        match ev_rx.try_recv().unwrap() {
            WsEvent::QueueCommands {
                q_cmds,
                ctrl_q_cmds,
                bk_cmds,
            } => {
                assert_eq!(q_cmds.len(), 2);
                assert_eq!(q_cmds[0], WsQueueCmd { cmd: 510, sub_cmd: 0 });
                assert_eq!(q_cmds[1], WsQueueCmd { cmd: 511, sub_cmd: 1 });
                assert_eq!(ctrl_q_cmds, vec![WsQueueCmd { cmd: 610, sub_cmd: 0 }]);
                assert!(bk_cmds.is_empty());
            }
            other => panic!("unexpected event: {other:?}"),
        }

        // 510 sub_cmd=0 with chat.undo split and more=0
        let frame_510_sub0 = make_frame(
            1,
            510,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "more": 0,
                        "lastActionId": "777",
                        "msgs": [
                            {
                                "msgId": "801",
                                "cliMsgId": "802",
                                "msgType": "chat.undo",
                                "uidFrom": "20002",
                                "idTo": "0",
                                "ts": 1700000400,
                                "content": { "globalMsgId": 800, "cliMsgId": 800, "deleteMsg": 1, "srcId": 20002, "destId": 10001 }
                            },
                            {
                                "msgId": "803",
                                "cliMsgId": "804",
                                "msgType": "webchat",
                                "uidFrom": "20002",
                                "idTo": "0",
                                "ts": 1700000401,
                                "content": "After undo"
                            }
                        ]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame(
            &frame_510_sub0,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        match ev_rx.try_recv().unwrap() {
            WsEvent::OldMessagesPage {
                thread_type,
                cmd,
                sub_cmd,
                error_code,
                messages,
                undos,
                deletes,
                more,
                last_action_id,
                queue_last_id,
                reset_last_action_id,
                queue_ids,
                evict,
                oa_thread_ids,
                clear_unreads,
            } => {
                assert_eq!(thread_type, ThreadType::User);
                assert_eq!((cmd, sub_cmd), (510, 0));
                assert_eq!(error_code, 0);
                assert!(!more);
                assert_eq!(last_action_id.as_deref(), Some("777"));
                assert_eq!(queue_last_id, None);
                assert_eq!(reset_last_action_id, None);
                assert_eq!(undos.len(), 1);
                assert_eq!(undos[0].content.global_msg_id, "800");
                assert!(deletes.is_empty());
                assert_eq!(messages.len(), 1);
                assert_eq!(messages[0].msg_id, "803");
                assert!(queue_ids.is_empty());
                assert!(!evict);
                assert!(oa_thread_ids.is_empty());
                assert!(clear_unreads.is_empty());
            }
            other => panic!("unexpected event: {other:?}"),
        }

        // Malformed item before valid item on 501, 612, 602 must warn and continue
        let frame_501 = make_frame(
            1,
            501,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "msgs": [
                            { "msgId": "bad", "ts": "invalid" },
                            { "msgId": "901", "cliMsgId": "902", "msgType": "webchat", "uidFrom": "20002", "idTo": "0", "ts": 1700000500, "content": "Still delivered" }
                        ]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame(&frame_501, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &ev_tx, &mut dup, &mut retries).unwrap();
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::Message(m) if m.msg_id == "901"));

        let frame_612 = make_frame(
            1,
            612,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "reacts": [
                            null,
                            { "actionId": "1", "msgId": "50", "cliMsgId": "51", "msgType": "chat.reaction", "uidFrom": "20002", "idTo": "0", "content": "{\"rMsg\":[{\"gMsgID\":10,\"cMsgID\":10,\"msgType\":1}],\"rIcon\":\"/-heart\",\"rType\":5,\"source\":6}", "ts": 1700000501, "ttl": 0 }
                        ]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame(&frame_612, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &ev_tx, &mut dup, &mut retries).unwrap();
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::Reaction(r) if r.kind == crate::models::ReactionKind::Heart));

        let frame_602 = make_frame(
            1,
            602,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "actions": [
                            { "act_type": "typing", "act": "typing", "data": "{not valid json" },
                            { "act_type": "typing", "act": "gtyping", "data": "\"uid\":\"20002\",\"gid\":\"90001\",\"ts\":1700000502,\"isPC\":1" }
                        ]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame(&frame_602, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &ev_tx, &mut dup, &mut retries).unwrap();
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::Typing(t) if t.thread_id == "90001"));
    }

    #[test]
    fn handles_delete_join_reject_seen_zero_old_reactions_early_file_done_and_backoff() {
        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec![
                "wss://ws1-msg.chat.zalo.me".into(),
                "wss://ws2-msg.chat.zalo.me".into(),
            ],
            socket_settings: SocketSettings {
                rotate_error_codes: vec![5011],
                ..SocketSettings::default()
            },
            self_listen: false,
            retry_on_close: true,
        };
        let callbacks: UploadCallbacksMap = Arc::new(Mutex::new(HashMap::new()));
        let completed: CompletedUploadsMap = Arc::new(Mutex::new(HashMap::new()));
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let mut cipher_key = None;
        let mut ping_active = false;
        let mut dup = false;
        let mut retries = HashMap::new();

        // 1. Live chat.delete on 501/0 emits WsEvent::Delete (NOT Undo)
        let frame_del = make_frame(
            1,
            501,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "msgs": [{
                            "msgId": "901",
                            "cliMsgId": "902",
                            "msgType": "chat.delete",
                            "uidFrom": "20002",
                            "idTo": "0",
                            "ts": 1700000700,
                            "content": [{ "clientDelMsgId": "11", "globalDelMsgId": "22", "type": 2, "uidFrom": "20002", "uidTo": "10001" }]
                        }]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame_with_completed(
            &frame_del,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        match ev_rx.try_recv().unwrap() {
            WsEvent::Delete(dels) => {
                assert_eq!(dels.len(), 1);
                assert_eq!(dels[0].thread_id, "20002");
                assert_eq!(dels[0].targets[0].global_del_msg_id, "22");
            }
            other => panic!("expected WsEvent::Delete, got {other:?}"),
        }

        // 2. 601/0 join_reject is NOT skipped and is_self ignores updateMembers
        let frame_601 = make_frame(
            1,
            601,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "controls": [
                            {
                                "content": {
                                    "act_type": "group",
                                    "act": "join_reject",
                                    "data": {
                                        "grid": "90009",
                                        "sourceId": "20002",
                                        "updateMembers": [{"id": "10001"}]
                                    }
                                }
                            },
                            {
                                "content": {
                                    "act_type": "file_done",
                                    "fileId": "early_1",
                                    "data": { "url": "https://cdn.zalo.me/early.m4a" }
                                }
                            }
                        ]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame_with_completed(
            &frame_601,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        match ev_rx.try_recv().unwrap() {
            WsEvent::GroupEvent(ge) => {
                assert_eq!(ge.event_type, crate::models::GroupEventType::JoinReject);
                assert_eq!(ge.thread_id, "90009");
                assert!(!ge.is_self);
            }
            other => panic!("expected GroupEvent JoinReject, got {other:?}"),
        }
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::UploadAttachment(d) if d.file_id == "early_1"));
        assert!(completed.lock().unwrap().contains_key("early_1"));

        // 3. 610/1 old reactions with more & lastActionId + null-content skip
        let frame_610 = make_frame(
            1,
            610,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "more": 1,
                        "lastActionId": "55555",
                        "reacts": [
                            { "actionId": "1", "msgId": "2", "cliMsgId": "3", "msgType": "chat.reaction", "uidFrom": "20002", "idTo": "0", "content": null },
                            { "actionId": "4", "msgId": "5", "cliMsgId": "6", "msgType": "chat.reaction", "uidFrom": "20002", "idTo": "0", "content": "{\"rMsg\":[{\"gMsgID\":1,\"cMsgID\":1,\"msgType\":1}],\"rIcon\":\":>\",\"rType\":0,\"source\":6}", "ts": 100, "ttl": 0 }
                        ]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame_with_completed(
            &frame_610,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        match ev_rx.try_recv().unwrap() {
            WsEvent::OldReactions {
                sub_cmd,
                reactions,
                is_group,
                more,
                last_action_id,
            } => {
                assert_eq!(sub_cmd, 1);
                assert!(!is_group);
                assert!(more);
                assert_eq!(last_action_id.as_deref(), Some("55555"));
                assert_eq!(reactions.len(), 1);
            }
            other => panic!("expected OldReactions, got {other:?}"),
        }

        // 4. parse_seen_event normalizes "0" -> self_uid
        let seen = parse_seen_event(
            "10001",
            &serde_json::json!({"idTo": "0", "msgId": "10", "realMsgId": "10", "seenUids": []}),
            ThreadType::User,
        );
        assert_eq!(seen.thread_id, "10001");

        // 5. Capped 1006 backoff (MAX_TRANSIENT_WS_RETRIES = 4) + URL wrap-around
        let mut rot = 0usize;
        let expected: [u64; 4] = [2_000, 4_000, 8_000, 16_000];
        for (i, exp_ms) in expected.iter().enumerate() {
            let d = next_retry_delay(&cfg, 1006, &mut retries, &mut rot).unwrap();
            assert_eq!(d.as_millis(), u128::from(*exp_ms));
            assert_eq!(rot, (i + 1) % 2);
        }
        assert_eq!(next_retry_delay(&cfg, 1006, &mut retries, &mut rot), None);
    }

    #[test]
    fn user_self_seen_friend_req_and_control_sync_601_sub1() {
        let seen_uid_from_self = parse_seen_event(
            "10001",
            &serde_json::json!({
                "idTo": "20002",
                "uidFrom": "10001",
                "msgId": "10",
                "realMsgId": "10",
                "seenUids": []
            }),
            ThreadType::User,
        );
        assert_eq!(seen_uid_from_self.thread_id, "20002");
        assert!(seen_uid_from_self.is_self);

        let seen_zero_from = parse_seen_event(
            "10001",
            &serde_json::json!({
                "idTo": "20002",
                "uidFrom": "0",
                "msgId": "11",
                "realMsgId": "11",
                "seenUids": []
            }),
            ThreadType::User,
        );
        assert_eq!(seen_zero_from.thread_id, "20002");
        assert!(!seen_zero_from.is_self);

        let seen_via_list = parse_seen_event(
            "10001",
            &serde_json::json!({
                "idTo": "20002",
                "msgId": "12",
                "realMsgId": "12",
                "seenUids": ["10001"]
            }),
            ThreadType::User,
        );
        assert!(seen_via_list.is_self);

        let seen_peer = parse_seen_event(
            "10001",
            &serde_json::json!({
                "idTo": "0",
                "uidFrom": "20002",
                "msgId": "13",
                "realMsgId": "13",
                "seenUids": ["20002"]
            }),
            ThreadType::User,
        );
        assert_eq!(seen_peer.thread_id, "20002");
        assert!(!seen_peer.is_self);

        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec!["wss://ws1-msg.chat.zalo.me".into()],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let callbacks: UploadCallbacksMap = Arc::new(Mutex::new(HashMap::new()));
        let completed: CompletedUploadsMap = Arc::new(Mutex::new(HashMap::new()));
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let mut cipher_key = None;
        let mut ping_active = false;
        let mut dup = false;
        let mut retries = HashMap::new();

        let frame_601_sub1 = make_frame(
            1,
            601,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "controls": [
                            {
                                "content": {
                                    "act_type": "fr",
                                    "act": "req",
                                    "data": { "fromUid": "20002", "toUid": "10001" }
                                }
                            },
                            {
                                "content": {
                                    "act_type": "poll",
                                    "act": "update",
                                    "data": { "grid": "90001", "pollId": 55 }
                                }
                            },
                            { "content": { "act_type": "mute" } },
                            { "content": { "act_type": "pinned_convers" } },
                            { "content": { "act_type": "label_convers" } },
                            { "content": { "act_type": "archived_chat" } },
                            { "content": { "act_type": "hidden_chat" } },
                            { "content": { "act_type": "conv_settings" } },
                            { "content": { "act_type": "alias" } },
                            { "content": { "act_type": "profile" } },
                            { "content": { "act_type": "quick_message" } },
                            { "content": { "act_type": "personal_board" } },
                            { "content": { "act_type": "my_settings" } },
                            { "content": { "act_type": "mark_unread" } }
                        ]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame_with_completed(
            &frame_601_sub1,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();

        match ev_rx.try_recv().unwrap() {
            WsEvent::FriendEvent(fe) => {
                assert_eq!(fe.event_type, crate::models::FriendEventType::Request);
                assert_eq!(fe.act, "req");
                assert!(!fe.is_self);
            }
            other => panic!("expected FriendEvent Request, got {other:?}"),
        }

        let expected_syncs = vec![
            ControlSyncEvent::PollUpdated {
                group_id: "90001".into(),
                poll_id: "55".into(),
            },
            ControlSyncEvent::MuteUpdated,
            ControlSyncEvent::PinnedConversUpdated,
            ControlSyncEvent::LabelsUpdated,
            ControlSyncEvent::ArchivedConversUpdated,
            ControlSyncEvent::HiddenChatUpdated,
            ControlSyncEvent::AutoDeleteUpdated,
            ControlSyncEvent::AliasUpdated,
            ControlSyncEvent::SelfProfileUpdated,
            ControlSyncEvent::QuickMessagesUpdated,
            ControlSyncEvent::PersonalBoardUpdated,
            ControlSyncEvent::AccountSettingsUpdated,
            ControlSyncEvent::MarkUnreadUpdated,
        ];
        for exp in expected_syncs {
            match ev_rx.try_recv().unwrap() {
                WsEvent::ControlSync(actual) => assert_eq!(actual, exp),
                other => panic!("expected ControlSync({exp:?}), got {other:?}"),
            }
        }
        assert!(ev_rx.try_recv().is_err());

        // Safe handling for 603/0 controls and unhandled 531/0 frames
        let frame_603 = make_frame(
            1,
            603,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": { "controls": [{ "content": { "act_type": "mark_unread" } }] }
                }).to_string()
            }),
        );
        handle_binary_frame_with_completed(
            &frame_603,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::MarkUnreadUpdated)
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlQueuePage {
                sub_cmd: 0,
                last_action_id: None,
                has_more: false,
            }
        ));

        let frame_531 = make_frame(1, 531, 0, &serde_json::json!({ "encrypt": 0, "data": "{}" }));
        handle_binary_frame_with_completed(
            &frame_531,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        assert!(ev_rx.try_recv().is_err());
    }

    #[test]
    fn handles_async_uploads_504_524_602_603_604_611_613_and_transient_backoff() {
        let mut settings = SocketSettings::default();
        settings.close_and_retry_codes.push(3003);
        settings.retries.insert(
            "3003".into(),
            crate::models::SocketRetryPolicy {
                max: Some(2),
                times: vec![500, 1_000],
                multiple: None,
            },
        );
        settings.close_and_retry_codes.push(4001);
        settings.retries.insert(
            "4001".into(),
            crate::models::SocketRetryPolicy {
                max: Some(1),
                times: vec![250],
                multiple: None,
            },
        );
        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec!["wss://ws1-msg.chat.zalo.me".into()],
            socket_settings: settings,
            self_listen: false,
            retry_on_close: true,
        };
        let mut cipher_key: Option<String> = None;
        let mut ping_active = false;
        let callbacks: UploadCallbacksMap = Arc::new(Mutex::new(HashMap::new()));
        let completed: CompletedUploadsMap = Arc::new(Mutex::new(HashMap::new()));
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let mut dup = false;
        let mut retries = HashMap::new();

        // 1. video_done, voice_aac_success, and photo_success resolve callbacks and emit events
        let (tx_vid, mut rx_vid) = oneshot::channel();
        let (tx_voice, mut rx_voice) = oneshot::channel();
        let (tx_photo, mut rx_photo) = oneshot::channel();
        {
            let mut guard = callbacks.lock().unwrap();
            guard.insert("vid_1".into(), tx_vid);
            guard.insert("voc_2".into(), tx_voice);
            guard.insert("pic_3".into(), tx_photo);
        }
        let frame_uploads = make_frame(
            1,
            601,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "controls": [
                            { "content": { "act_type": "video_done", "fileId": "vid_1", "data": { "url": "https://cdn/v.mp4" } } },
                            { "content": { "act_type": "voice_aac_success", "fileId": 2, "data": { "5": "https://cdn/v.amr", "6": "https://cdn/v.m4a" } } },
                            { "content": { "act_type": "voice_aac_success", "fileId": "voc_2", "data": { "5": "https://cdn/voc2.amr" } } },
                            { "content": { "act_type": "photo_success", "act": "photo", "fileId": "pic_3", "data": { "thumb": "https://cdn/t.jpg", "org": "https://cdn/org.jpg" } } }
                        ]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame_with_completed(
            &frame_uploads,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        assert_eq!(rx_vid.try_recv().unwrap().file_url, "https://cdn/v.mp4");
        assert_eq!(rx_voice.try_recv().unwrap().file_url, "https://cdn/voc2.amr");
        assert_eq!(rx_photo.try_recv().unwrap().file_url, "https://cdn/org.jpg");
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::UploadAttachment(d) if d.file_id == "vid_1"));
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::UploadAttachment(d) if d.file_id == "2" && d.file_url == "https://cdn/v.m4a"));
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::UploadAttachment(d) if d.file_id == "voc_2"));
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::UploadAttachment(d) if d.file_id == "pic_3"));

        // 2. cmd 603 pagination with sub_cmd=1, oneone, media_send2me, sticker sync, voip, more=1 & lastId
        let frame_603_page = make_frame(
            1,
            603,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "more": 1,
                        "lastId": "998877",
                        "controls": [
                            { "content": { "act_type": "oneone", "data": { "uid": "20002" } } },
                            { "content": { "act_type": "media_send2me" } },
                            { "content": { "act_type": "sticker", "act": "sync", "data": { "version": 4, "stickerCates": [11, 22] } } },
                            { "content": { "act_type": "voip", "act": "request", "data": { "uidN": "30003", "isVideo": true } } }
                        ]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame_with_completed(
            &frame_603_page,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::OneOneReminderUpdated { uid }) if uid == "20002"
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::CloudMediaUpdated)
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::StickerPacksSynced { version: 4, sticker_cates })
                if sticker_cates == vec![11, 22]
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoipEvent {
                uid,
                group_id: None,
                action,
                is_video: true,
            }) if uid == "30003" && action == "request"
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoipCall(d))
                if d.uid == "30003" && d.group_id.is_none() && d.action == "request" && d.is_video
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoipRaw(v))
                if v.get("act_type").and_then(|x| x.as_str()) == Some("voip")
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlQueuePage {
                sub_cmd: 1,
                last_action_id: Some(last_id),
                has_more: true,
            } if last_id == "998877"
        ));

        // 3. cmd 604 VoIP frame + enriched VoipCall metadata + voice2text convert_finish
        let frame_604 = make_frame(
            1,
            604,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "controls": [{
                            "content": {
                                "act_type": "voip",
                                "act": "group_request",
                                "data": {
                                    "uidN": "40004",
                                    "grid": "90009",
                                    "callId": "call-604",
                                    "codec": "opus",
                                    "rtpAddress": "192.168.1.5:7000",
                                    "callType": "video"
                                }
                            }
                        }]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame_with_completed(
            &frame_604,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoipEvent {
                uid,
                group_id: Some(gid),
                action,
                is_video: true,
            }) if uid == "40004" && gid == "90009" && action == "group_request"
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoipCall(d))
                if d.uid == "40004"
                    && d.group_id.as_deref() == Some("90009")
                    && d.action == "group_request"
                    && d.call_id.as_deref() == Some("call-604")
                    && d.codec.as_deref() == Some("opus")
                    && d.rtp_address.as_deref() == Some("192.168.1.5:7000")
                    && d.is_video
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoipRaw(v))
                if v.get("act").and_then(|x| x.as_str()) == Some("group_request")
                    && v.get("data").and_then(|d| d.get("callId")).and_then(|x| x.as_str()) == Some("call-604")
        ));

        let frame_601_v2t = make_frame(
            1,
            601,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "controls": [{
                            "content": {
                                "act_type": "voice2text",
                                "act": "convert_finish",
                                "data": {
                                    "req_id": "req-55",
                                    "text": "Nội dung ghi âm",
                                    "url": "https://cdn.zalo.me/audio.aac",
                                    "err": 0,
                                    "has_more": false
                                }
                            }
                        }]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame_with_completed(
            &frame_601_v2t,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoiceToTextFinished(res))
                if res.req_id == "req-55" && res.text == "Nội dung ghi âm" && res.err == 0
        ));

        // 4. cmd 504 & 524 CLEAR_UNREADS
        let frame_504 = make_frame(
            1,
            504,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "clearUnreads": [{ "idTo": "20002" }, "20003", { "idTo": "20002" }]
                    }
                }).to_string()
            }),
        );
        let frame_524 = make_frame(
            1,
            524,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "grids": [90001, "90002"]
                    }
                }).to_string()
            }),
        );
        for f in [&frame_504, &frame_524] {
            handle_binary_frame_with_completed(
                f,
                &cfg,
                &mut cipher_key,
                &mut ping_active,
                &callbacks,
                &completed,
                &ev_tx,
                &mut dup,
                &mut retries,
            )
            .unwrap();
        }
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::UnreadsCleared {
                thread_type: ThreadType::User,
                thread_ids,
            }) if thread_ids == vec!["20002", "20003"]
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::UnreadsCleared {
                thread_type: ThreadType::Group,
                thread_ids,
            }) if thread_ids == vec!["90001", "90002"]
        ));

        // 5. cmd 613 CTRL_PUSH_CLEAR_REACT & cmd 611 sub_cmd preservation
        let frame_613 = make_frame(
            1,
            613,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "clearUnreads": [
                            { "idTo": "20002", "lastMsgId": "701", "isGroup": 0, "type": 1 },
                            { "idTo": "90001", "lastMsgId": "702", "isGroup": 1, "type": 1 }
                        ]
                    }
                }).to_string()
            }),
        );
        let frame_611 = make_frame(
            1,
            611,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": { "more": false, "lastActionId": "801", "reactGroups": [] }
                }).to_string()
            }),
        );
        for f in [&frame_613, &frame_611] {
            handle_binary_frame_with_completed(
                f,
                &cfg,
                &mut cipher_key,
                &mut ping_active,
                &callbacks,
                &completed,
                &ev_tx,
                &mut dup,
                &mut retries,
            )
            .unwrap();
        }
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::ReactionsCleared {
                thread_type: ThreadType::User,
                thread_id,
                msg_id,
            }) if thread_id == "20002" && msg_id == "701"
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::ReactionsCleared {
                thread_type: ThreadType::Group,
                thread_id,
                msg_id,
            }) if thread_id == "90001" && msg_id == "702"
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::OldReactions {
                sub_cmd: 1,
                is_group: true,
                more: false,
                ..
            }
        ));

        // 6. cmd 602 profile online_status & fsending
        let frame_602_ext = make_frame(
            1,
            602,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "actions": [
                            { "act_type": "profile", "act": "online_status", "data": "{\"uid\":\"20002\",\"lastOnline\":1700001234567}" },
                            { "act_type": "fsending", "act": "sending", "data": "{\"uid\":\"20002\",\"ts\":1700001235,\"isPC\":1}" },
                            { "act_type": "fsending", "act": "gsending", "data": { "uid": "20003", "gid": "90001", "ts": 1700001236, "isPC": 0 } }
                        ]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame_with_completed(
            &frame_602_ext,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::PresenceUpdate { uid, last_online_ms: 1_700_001_234_567 } if uid == "20002"
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::Typing(t) if t.thread_type == ThreadType::User && t.is_file_sending
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::Typing(t) if t.thread_type == ThreadType::Group && t.thread_id == "90001" && t.is_file_sending
        ));

        // 7. next_retry_delay transient codes + immediate stop on 3003 + transient cap + 3000/1000/non-retrying
        let mut rot = 0usize;
        for code in [1001u16, 1011, 1012, 1013, 3001, 3002] {
            let mut local_retries = HashMap::new();
            assert_eq!(
                next_retry_delay(&cfg, code, &mut local_retries, &mut rot),
                Some(Duration::from_millis(2_000))
            );
            assert_eq!(
                next_retry_delay(&cfg, code, &mut local_retries, &mut rot),
                Some(Duration::from_millis(4_000))
            );
            assert_eq!(
                next_retry_delay(&cfg, code, &mut local_retries, &mut rot),
                Some(Duration::from_millis(8_000))
            );
            assert_eq!(
                next_retry_delay(&cfg, code, &mut local_retries, &mut rot),
                Some(Duration::from_millis(16_000))
            );
            assert_eq!(
                next_retry_delay(&cfg, code, &mut local_retries, &mut rot),
                None
            );
        }
        let mut cap_retries = HashMap::new();
        assert_eq!(next_retry_delay(&cfg, 3003, &mut cap_retries, &mut rot), None);
        assert_eq!(next_retry_delay(&cfg, 4001, &mut cap_retries, &mut rot), Some(Duration::from_millis(250)));
        assert_eq!(next_retry_delay(&cfg, 4001, &mut cap_retries, &mut rot), None);
        assert_eq!(next_retry_delay(&cfg, 3000, &mut cap_retries, &mut rot), None);
        assert_eq!(next_retry_delay(&cfg, 1000, &mut cap_retries, &mut rot), None);
        let no_retry_cfg = WsConfig {
            retry_on_close: false,
            ..cfg
        };
        assert_eq!(next_retry_delay(&no_retry_cfg, 1001, &mut cap_retries, &mut rot), None);
    }

    fn sha1_digest(data: &[u8]) -> [u8; 20] {
        let mut msg = data.to_vec();
        let bit_len = (data.len() as u64).wrapping_mul(8);
        msg.push(0x80);
        while (msg.len() % 64) != 56 {
            msg.push(0);
        }
        msg.extend_from_slice(&bit_len.to_be_bytes());

        let mut h: [u32; 5] = [
            0x6745_2301,
            0xEFCD_AB89,
            0x98BA_DCFE,
            0x1032_5476,
            0xC3D2_E1F0,
        ];

        for chunk in msg.as_chunks::<64>().0 {
            let mut w = [0u32; 80];
            for (i, &[b0, b1, b2, b3]) in chunk.as_chunks::<4>().0.iter().enumerate() {
                w[i] = u32::from_be_bytes([b0, b1, b2, b3]);
            }
            for i in 16..80 {
                w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
            }

            let [mut a, mut b, mut c, mut d, mut e] = h;
            for (i, &word) in w.iter().enumerate() {
                let (f, k) = match i {
                    0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999),
                    20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                    40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                    _ => (b ^ c ^ d, 0xCA62_C1D6),
                };
                let temp = a
                    .rotate_left(5)
                    .wrapping_add(f)
                    .wrapping_add(e)
                    .wrapping_add(k)
                    .wrapping_add(word);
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
        for (i, val) in h.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&val.to_be_bytes());
        }
        out
    }

    fn ws_accept_key(client_key: &str) -> String {
        let mut combined = String::with_capacity(client_key.len() + 36);
        combined.push_str(client_key.trim());
        combined.push_str("258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
        STANDARD.encode(sha1_digest(combined.as_bytes()))
    }

    async fn accept_ws_handshake(stream: &mut TcpStream) -> String {
        let mut buf = Vec::with_capacity(1024);
        let mut b = [0u8; 1];
        loop {
            let n = stream.read(&mut b).await.unwrap();
            assert!(n > 0, "unexpected EOF reading WS handshake");
            buf.push(b[0]);
            if buf.ends_with(b"\r\n\r\n") {
                break;
            }
        }
        let req = String::from_utf8_lossy(&buf).to_string();
        let sec_key = req
            .lines()
            .find_map(|line| {
                let (name, val) = line.split_once(':')?;
                if name.trim().eq_ignore_ascii_case("sec-websocket-key") {
                    Some(val.trim().to_string())
                } else {
                    None
                }
            })
            .expect("missing Sec-WebSocket-Key");
        let accept = ws_accept_key(&sec_key);
        let resp = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        stream.write_all(resp.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
        req
    }

    async fn write_ws_binary_frame(stream: &mut TcpStream, payload: &[u8]) {
        let mut frame = Vec::with_capacity(4 + payload.len());
        frame.push(0x82);
        if payload.len() < 126 {
            frame.push(payload.len() as u8);
        } else {
            frame.push(126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        frame.extend_from_slice(payload);
        stream.write_all(&frame).await.unwrap();
        stream.flush().await.unwrap();
    }

    async fn read_ws_client_frame(stream: &mut TcpStream) -> (u8, Vec<u8>) {
        let mut head = [0u8; 2];
        stream.read_exact(&mut head).await.unwrap();
        let opcode = head[0] & 0x0F;
        let masked = (head[1] & 0x80) != 0;
        let len_code = head[1] & 0x7F;
        let len = match len_code {
            126 => {
                let mut ext = [0u8; 2];
                stream.read_exact(&mut ext).await.unwrap();
                usize::from(u16::from_be_bytes(ext))
            }
            127 => {
                let mut ext = [0u8; 8];
                stream.read_exact(&mut ext).await.unwrap();
                usize::try_from(u64::from_be_bytes(ext)).unwrap()
            }
            n => usize::from(n),
        };
        let mut mask = [0u8; 4];
        if masked {
            stream.read_exact(&mut mask).await.unwrap();
        }
        let mut payload = vec![0u8; len];
        if len > 0 {
            stream.read_exact(&mut payload).await.unwrap();
        }
        if masked {
            for (i, byte) in payload.iter_mut().enumerate() {
                *byte ^= mask[i % 4];
            }
        }
        (opcode, payload)
    }

    async fn spawn_mock_ws_server() -> (
        std::net::SocketAddr,
        oneshot::Receiver<Vec<u8>>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (frame_tx, frame_rx) = oneshot::channel();
        let task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let _req = accept_ws_handshake(&mut sock).await;
            let key_frame =
                encode_ws_frame(1, 1, 1, &serde_json::json!({ "key": "proxy-cipher-key" }))
                    .unwrap();
            write_ws_binary_frame(&mut sock, &key_frame).await;

            let (opcode, payload) = read_ws_client_frame(&mut sock).await;
            assert_eq!(opcode, 0x02);
            let _ = frame_tx.send(payload);
            let _ = sock.shutdown().await;
        });
        (addr, frame_rx, task)
    }

    #[tokio::test]
    async fn ws_connect_tunnels_over_http_connect_proxy_with_basic_auth() {
        assert_eq!(
            ws_accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );

        let (ws_addr, client_frame_rx, ws_task) = spawn_mock_ws_server().await;
        let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy_listener.local_addr().unwrap();
        let expected_auth = format!("Basic {}", STANDARD.encode("proxyuser:proxypass"));

        let (connect_tx, connect_rx) = oneshot::channel::<String>();
        let proxy_task = tokio::spawn(async move {
            let (mut client, _) = proxy_listener.accept().await.unwrap();
            let mut hdr_buf = Vec::new();
            let mut b = [0u8; 1];
            loop {
                let n = client.read(&mut b).await.unwrap();
                assert!(n > 0);
                hdr_buf.push(b[0]);
                if hdr_buf.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            let req = String::from_utf8_lossy(&hdr_buf).to_string();
            let _ = connect_tx.send(req);
            client
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .unwrap();
            client.flush().await.unwrap();

            let mut upstream = TcpStream::connect(ws_addr).await.unwrap();
            let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
        });

        let http = crate::http::ZaloHttp::with_proxy(
            crate::cookies::CookieJar::new(),
            None,
            crate::version::ApiVersionInfo::default(),
            Some(&format!("http://proxyuser:proxypass@{proxy_addr}")),
        )
        .unwrap();
        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec![format!("ws://{ws_addr}/ws")],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let (handle, mut event_rx) =
            WsHandle::connect(http, cfg, Arc::new(Mutex::new(HashMap::new()))).unwrap();

        let connect_req = tokio::time::timeout(Duration::from_secs(5), connect_rx)
            .await
            .unwrap()
            .unwrap();
        assert!(
            connect_req.starts_with(&format!("CONNECT {ws_addr} HTTP/1.1\r\n")),
            "unexpected CONNECT line: {connect_req}"
        );
        assert!(connect_req.contains(&format!("Proxy-Authorization: {expected_auth}\r\n")));

        let mut connected = false;
        let mut got_cipher = false;
        while !(connected && got_cipher) {
            let ev = tokio::time::timeout(Duration::from_secs(5), event_rx.recv())
                .await
                .unwrap()
                .unwrap();
            match ev {
                WsEvent::Connected => connected = true,
                WsEvent::CipherKey(k) => {
                    assert_eq!(k, "proxy-cipher-key");
                    got_cipher = true;
                }
                other => panic!("unexpected WS event before cipher key: {other:?}"),
            }
        }

        handle
            .send_raw(1, 510, 1, serde_json::json!({ "via": "http-proxy" }), false)
            .unwrap();

        let raw_client_frame = tokio::time::timeout(Duration::from_secs(5), client_frame_rx)
            .await
            .unwrap()
            .unwrap();
        let (v, cmd, sub) = decode_ws_header(&raw_client_frame).unwrap();
        assert_eq!((v, cmd, sub), (1, 510, 1));
        let sent_json: serde_json::Value = serde_json::from_slice(&raw_client_frame[4..]).unwrap();
        assert_eq!(sent_json["via"], "http-proxy");

        handle.stop();
        let _ = tokio::time::timeout(Duration::from_secs(5), ws_task).await;
        let _ = tokio::time::timeout(Duration::from_secs(5), proxy_task).await;
    }

    #[tokio::test]
    async fn ws_connect_tunnels_over_socks5_proxy_with_auth() {
        let (ws_addr, client_frame_rx, ws_task) = spawn_mock_ws_server().await;
        let socks_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let socks_addr = socks_listener.local_addr().unwrap();

        let (atyp_tx, atyp_rx) = oneshot::channel::<(u8, String, u16)>();
        let socks_task = tokio::spawn(async move {
            let (mut client, _) = socks_listener.accept().await.unwrap();

            let mut g_hdr = [0u8; 2];
            client.read_exact(&mut g_hdr).await.unwrap();
            assert_eq!(g_hdr[0], 0x05);
            let mut methods = vec![0u8; usize::from(g_hdr[1])];
            client.read_exact(&mut methods).await.unwrap();
            assert!(methods.contains(&0x00) && methods.contains(&0x02));
            client.write_all(&[0x05, 0x02]).await.unwrap();
            client.flush().await.unwrap();

            let mut auth_ver_ulen = [0u8; 2];
            client.read_exact(&mut auth_ver_ulen).await.unwrap();
            assert_eq!(auth_ver_ulen[0], 0x01);
            let mut ubuf = vec![0u8; usize::from(auth_ver_ulen[1])];
            client.read_exact(&mut ubuf).await.unwrap();
            let mut plen = [0u8; 1];
            client.read_exact(&mut plen).await.unwrap();
            let mut pbuf = vec![0u8; usize::from(plen[0])];
            client.read_exact(&mut pbuf).await.unwrap();
            assert_eq!(ubuf, b"socksuser");
            assert_eq!(pbuf, b"sockspass");
            client.write_all(&[0x01, 0x00]).await.unwrap();
            client.flush().await.unwrap();

            let mut req_hdr = [0u8; 4];
            client.read_exact(&mut req_hdr).await.unwrap();
            assert_eq!(&req_hdr[..3], &[0x05, 0x01, 0x00]);
            let target_host = match req_hdr[3] {
                0x01 => {
                    let mut ip = [0u8; 4];
                    client.read_exact(&mut ip).await.unwrap();
                    std::net::Ipv4Addr::from(ip).to_string()
                }
                other => panic!("unexpected ATYP {other}"),
            };
            let mut port_buf = [0u8; 2];
            client.read_exact(&mut port_buf).await.unwrap();
            let target_port = u16::from_be_bytes(port_buf);
            let _ = atyp_tx.send((req_hdr[3], target_host, target_port));

            let mut upstream = TcpStream::connect(ws_addr).await.unwrap();
            let reply = [
                0x05,
                0x00,
                0x00,
                0x01,
                127,
                0,
                0,
                1,
                (ws_addr.port() >> 8) as u8,
                (ws_addr.port() & 0xFF) as u8,
            ];
            client.write_all(&reply).await.unwrap();
            client.flush().await.unwrap();
            let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
        });

        let http = crate::http::ZaloHttp::with_proxy(
            crate::cookies::CookieJar::new(),
            None,
            crate::version::ApiVersionInfo::default(),
            Some(&format!("socks5://socksuser:sockspass@{socks_addr}")),
        )
        .unwrap();
        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec![format!("ws://{ws_addr}/ws")],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let (handle, mut event_rx) =
            WsHandle::connect(http, cfg, Arc::new(Mutex::new(HashMap::new()))).unwrap();

        let (atyp, target_host, target_port) = tokio::time::timeout(Duration::from_secs(5), atyp_rx)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(atyp, 0x01);
        assert_eq!(target_host, "127.0.0.1");
        assert_eq!(target_port, ws_addr.port());

        let mut connected = false;
        let mut got_cipher = false;
        while !(connected && got_cipher) {
            let ev = tokio::time::timeout(Duration::from_secs(5), event_rx.recv())
                .await
                .unwrap()
                .unwrap();
            match ev {
                WsEvent::Connected => connected = true,
                WsEvent::CipherKey(k) => {
                    assert_eq!(k, "proxy-cipher-key");
                    got_cipher = true;
                }
                other => panic!("unexpected WS event before cipher key: {other:?}"),
            }
        }

        handle
            .send_raw(1, 511, 0, serde_json::json!({ "via": "socks5-proxy" }), false)
            .unwrap();

        let raw_client_frame = tokio::time::timeout(Duration::from_secs(5), client_frame_rx)
            .await
            .unwrap()
            .unwrap();
        let (v, cmd, sub) = decode_ws_header(&raw_client_frame).unwrap();
        assert_eq!((v, cmd, sub), (1, 511, 0));
        let sent_json: serde_json::Value = serde_json::from_slice(&raw_client_frame[4..]).unwrap();
        assert_eq!(sent_json["via"], "socks5-proxy");

        handle.stop();
        let _ = tokio::time::timeout(Duration::from_secs(5), ws_task).await;
        let _ = tokio::time::timeout(Duration::from_secs(5), socks_task).await;
    }

    #[tokio::test]
    async fn proxy_tunnel_covers_socks5_domain_ipv6_atyp_and_failures() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();

        let server_task = tokio::spawn(async move {
            // Case 1: domain ATYP (0x03) with domain BND.ADDR reply and no auth
            let (mut s1, _) = listener.accept().await.unwrap();
            let mut g1 = [0u8; 3];
            s1.read_exact(&mut g1).await.unwrap();
            assert_eq!(g1, [0x05, 0x01, 0x00]);
            s1.write_all(&[0x05, 0x00]).await.unwrap();
            let mut r1 = [0u8; 4];
            s1.read_exact(&mut r1).await.unwrap();
            assert_eq!(r1[3], 0x03);
            let mut dlen = [0u8; 1];
            s1.read_exact(&mut dlen).await.unwrap();
            let mut host_port = vec![0u8; usize::from(dlen[0]) + 2];
            s1.read_exact(&mut host_port).await.unwrap();
            assert_eq!(&host_port[..usize::from(dlen[0])], b"ws1.chat.zalo.me");
            assert_eq!(&host_port[usize::from(dlen[0])..], &443u16.to_be_bytes());
            let mut ok1 = vec![0x05, 0x00, 0x00, 0x03, 9];
            ok1.extend_from_slice(b"proxy.bnd");
            ok1.extend_from_slice(&1080u16.to_be_bytes());
            s1.write_all(&ok1).await.unwrap();

            // Case 2: IPv6 ATYP (0x04) with IPv6 BND.ADDR reply
            let (mut s2, _) = listener.accept().await.unwrap();
            let mut g2 = [0u8; 3];
            s2.read_exact(&mut g2).await.unwrap();
            s2.write_all(&[0x05, 0x00]).await.unwrap();
            let mut r2 = [0u8; 4];
            s2.read_exact(&mut r2).await.unwrap();
            assert_eq!(r2[3], 0x04);
            let mut ip6_port = [0u8; 18];
            s2.read_exact(&mut ip6_port).await.unwrap();
            assert_eq!(&ip6_port[..16], &std::net::Ipv6Addr::LOCALHOST.octets());
            let mut ok2 = vec![0x05, 0x00, 0x00, 0x04];
            ok2.extend_from_slice(&[0u8; 16]);
            ok2.extend_from_slice(&443u16.to_be_bytes());
            s2.write_all(&ok2).await.unwrap();

            // Case 3: SOCKS5 CONNECT rejected (0x05 connection refused)
            let (mut s3, _) = listener.accept().await.unwrap();
            let mut g3 = [0u8; 3];
            s3.read_exact(&mut g3).await.unwrap();
            s3.write_all(&[0x05, 0x00]).await.unwrap();
            let mut r3 = [0u8; 10];
            s3.read_exact(&mut r3).await.unwrap();
            s3.write_all(&[0x05, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await
                .unwrap();

            // Case 4: HTTP CONNECT 407 failure
            let (mut s4, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 512];
            let _ = s4.read(&mut buf).await.unwrap();
            s4.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n")
                .await
                .unwrap();
        });

        let socks_url = format!("socks5h://{proxy_addr}");
        let t1 = open_proxy_tunnel(&socks_url, "ws1.chat.zalo.me", 443)
            .await
            .unwrap();
        assert!(matches!(t1, ProxyTransportStream::Plain(_)));
        let t2 = open_proxy_tunnel(&socks_url, "::1", 443).await.unwrap();
        assert!(matches!(t2, ProxyTransportStream::Plain(_)));
        let err3 = open_proxy_tunnel(&socks_url, "127.0.0.1", 9999)
            .await
            .unwrap_err();
        assert!(err3.contains("connection refused"));

        let err4 = open_proxy_tunnel(&format!("http://{proxy_addr}"), "ws.zalo.me", 443)
            .await
            .unwrap_err();
        assert!(err4.contains("407"));

        let _ = tokio::time::timeout(Duration::from_secs(5), server_task).await;
    }

    #[tokio::test]
    async fn https_proxy_tunnel_performs_tls_handshake_and_generic_connect_tunnel() {
        ensure_rustls_provider();

        // 1. Generic http_connect_tunnel over non-TcpStream (DuplexStream)
        let (mut client_dup, mut proxy_dup) = tokio::io::duplex(4096);
        let tunnel_srv = tokio::spawn(async move {
            let mut req_buf = Vec::new();
            let mut byte = [0u8; 1];
            while !req_buf.ends_with(b"\r\n\r\n") {
                let n = proxy_dup.read(&mut byte).await.unwrap();
                assert!(n > 0);
                req_buf.push(byte[0]);
            }
            let req_text = String::from_utf8_lossy(&req_buf);
            assert!(req_text.starts_with("CONNECT ws.zalo.me:443 HTTP/1.1\r\n"));
            let expected_auth = STANDARD.encode("alice:secret");
            assert!(req_text.contains(&format!("Proxy-Authorization: Basic {expected_auth}\r\n")));
            proxy_dup
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .unwrap();
            proxy_dup.write_all(b"TUNNELED").await.unwrap();
            proxy_dup.flush().await.unwrap();
        });
        http_connect_tunnel(
            &mut client_dup,
            "ws.zalo.me",
            443,
            Some(&("alice".into(), "secret".into())),
        )
        .await
        .unwrap();
        let mut tail = [0u8; 8];
        client_dup.read_exact(&mut tail).await.unwrap();
        assert_eq!(&tail, b"TUNNELED");
        let _ = tunnel_srv.await;

        // 2. open_proxy_tunnel("https://...") initiates TLS ClientHello before HTTP CONNECT
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let tls_probe_srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut hello = [0u8; 3];
            sock.read_exact(&mut hello).await.unwrap();
            assert_eq!(hello[0], 0x16); // TLS Handshake record
            assert_eq!(hello[1], 0x03); // TLS major version 3.x
        });
        let https_err = open_proxy_tunnel(&format!("https://{proxy_addr}"), "ws.zalo.me", 443)
            .await
            .unwrap_err();
        assert!(https_err.contains("Proxy TLS handshake error"));
        let _ = tokio::time::timeout(Duration::from_secs(5), tls_probe_srv).await;

        // 3. WS act_type = "emoji_status" dispatches ControlSyncEvent::EmojiStatusUpdated
        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec!["wss://ws1.chat.zalo.me".into()],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let mut cipher_key = None;
        let mut ping_active = false;
        let callbacks = Arc::new(Mutex::new(HashMap::new()));
        let completed = Arc::new(Mutex::new(HashMap::new()));
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let mut dup = false;
        let mut retries = HashMap::new();
        let frame_es = make_frame(
            1,
            601,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "controls": [{
                            "content": {
                                "act_type": "emoji_status",
                                "act": "set",
                                "data": {
                                    "emojiStatusId": 777,
                                    "ownerId": "20002",
                                    "emojiId": "coffee",
                                    "caption": "Focus",
                                    "createdTime": 1700000999,
                                    "duration": 7200
                                }
                            }
                        }]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame_with_completed(
            &frame_es,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::EmojiStatusUpdated { act, status })
                if act == "set"
                    && status.emoji_status_id == 777
                    && status.owner_id == "20002"
                    && status.emoji_id == "coffee"
                    && status.caption == "Focus"
        ));
    }

    #[tokio::test]
    async fn ping_active_frame_encoding_and_cmd_602_sync_and_waiters() {
        let ping_frame = encode_ws_frame(
            1,
            4,
            1,
            &serde_json::json!({
                "at": 1u8,
                "reqId": "cmd_4",
            }),
        )
        .unwrap();
        assert_eq!(decode_ws_header(&ping_frame).unwrap(), (1, 4, 1));
        let ping_json: serde_json::Value = serde_json::from_slice(&ping_frame[4..]).unwrap();
        assert_eq!(ping_json, serde_json::json!({ "at": 1, "reqId": "cmd_4" }));

        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
        let (stop_tx, _stop_rx) = watch::channel(false);
        let handle = WsHandle {
            cmd_tx,
            stop_tx: Arc::new(stop_tx),
            req_seq: Arc::new(AtomicU64::new(0)),
            req_waiters: Arc::new(Mutex::new(HashMap::new())),
        };
        handle.send_ping_active(0).await.unwrap();
        match cmd_rx.try_recv().unwrap() {
            OutgoingCommand::SendFrame {
                version,
                cmd,
                sub_cmd,
                data,
                require_req_id,
            } => {
                assert_eq!((version, cmd, sub_cmd, require_req_id), (1, 4, 1, false));
                assert_eq!(data, serde_json::json!({ "at": 0, "reqId": "cmd_4" }));
                let encoded = encode_ws_frame(version, cmd, sub_cmd, &data).unwrap();
                assert_eq!(decode_ws_header(&encoded).unwrap(), (1, 4, 1));
            }
            OutgoingCommand::Stop => panic!("expected SendFrame"),
        }

        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec!["wss://ws1.chat.zalo.me".into()],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let mut cipher_key = None;
        let mut ping_active = false;
        let callbacks = Arc::new(Mutex::new(HashMap::new()));
        let completed = Arc::new(Mutex::new(HashMap::new()));
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let mut dup = false;
        let mut retries = HashMap::new();

        let frame_602 = make_frame(
            1,
            602,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "actions": [
                            { "act_type": "recent_search", "act": "add", "data": { "query": "hello" } },
                            { "act_type": "force_refresh", "act": "settings", "data": { "section": "privacy" } },
                            { "act_type": "banner", "act": "update", "data": { "bannerId": "bn1", "title": "Notice", "actionUrl": "https://zalo.me" } },
                            { "act_type": "banner", "act": "remove", "data": { "bannerId": "bn1" } }
                        ]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &frame_602,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
            Some(&handle.req_waiters),
        )
        .unwrap();

        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::RecentSearchSynced { ref act, ref query })
                if act == "add" && query == "hello"
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::ForceRefreshSettings { ref section })
                if section == "privacy"
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::ConvListBannerUpdated {
                ref banner_id,
                ref title,
                ref action_url,
            }) if banner_id == "bn1" && title == "Notice" && action_url == "https://zalo.me"
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::ConvListBannerRemoved { ref banner_id })
                if banner_id == "bn1"
        ));

        let (tx, rx) = oneshot::channel();
        handle
            .req_waiters
            .lock()
            .unwrap()
            .insert((577, "req_77".into()), tx);
        let frame_577 = make_frame(
            1,
            577,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "reqId": "req_77",
                    "data": { "oneone": [], "group": ["90001"] }
                }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &frame_577,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
            Some(&handle.req_waiters),
        )
        .unwrap();
        let resolved = rx.await.unwrap().unwrap();
        assert_eq!(resolved["group"], serde_json::json!(["90001"]));
    }

    #[tokio::test]
    async fn interactive_file_actions_530_537_and_mobile_sync_590_591_592_frames() {
        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec!["wss://ws1.chat.zalo.me".into()],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let mut cipher_key = None;
        let mut ping_active = false;
        let callbacks = Arc::new(Mutex::new(HashMap::new()));
        let completed = Arc::new(Mutex::new(HashMap::new()));
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let mut dup = false;
        let mut retries = HashMap::new();

        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
        let (stop_tx, _stop_rx) = watch::channel(false);
        let handle = WsHandle {
            cmd_tx,
            stop_tx: Arc::new(stop_tx),
            req_seq: Arc::new(AtomicU64::new(1)),
            req_waiters: Arc::new(Mutex::new(HashMap::new())),
        };

        let inner_530 = serde_json::json!([{
            "id": "act-1",
            "fromUid": "20002",
            "destType": 3,
            "threadId": "20002",
            "clientMsgId": "c-11",
            "globalMsgId": "g-22",
            "platform": 1,
            "deviceId": "dev-x"
        }])
        .to_string();
        let frame_530 = make_frame(
            1,
            530,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "error_code": 0,
                    "data": { "data": inner_530 }
                }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &frame_530,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
            Some(&handle.req_waiters),
        )
        .unwrap();
        match ev_rx.try_recv().unwrap() {
            WsEvent::InteractiveFileActions(actions) => {
                assert_eq!(actions.len(), 1);
                assert_eq!(actions[0].id, "act-1");
                assert_eq!(actions[0].from_uid, "20002");
                assert_eq!(actions[0].dest_type, 3);
                assert_eq!(actions[0].thread_id, "20002");
                assert_eq!(actions[0].client_msg_id, "c-11");
                assert_eq!(actions[0].global_msg_id, "g-22");
                assert_eq!(actions[0].platform, 1);
                assert_eq!(actions[0].device_id, "dev-x");
            }
            other => panic!("expected InteractiveFileActions, got {other:?}"),
        }

        // Verify cmd = 537 pull_interactive_file_actions
        let pull_handle = handle.clone();
        let pull_task = tokio::spawn(async move {
            pull_handle.pull_interactive_file_actions(42, 20).await.unwrap()
        });
        let (pull_cmd, pull_data) = match tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
            .await
            .unwrap()
            .unwrap()
        {
            OutgoingCommand::SendFrame { cmd, sub_cmd, data, .. } => {
                assert_eq!(sub_cmd, 0);
                (cmd, data)
            }
            OutgoingCommand::Stop => panic!("expected SendFrame"),
        };
        assert_eq!(pull_cmd, 537);
        assert_eq!(pull_data["lastId"], 42);
        assert_eq!(pull_data["maxItem"], 20);
        let pull_req_id = pull_data["reqId"].as_str().unwrap().to_string();

        let frame_537 = make_frame(
            1,
            537,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "reqId": pull_req_id,
                    "data": {
                        "hasMore": true,
                        "items": [{
                            "id": "act-2",
                            "fromUid": "30003",
                            "destType": 1,
                            "threadId": "90001",
                            "clientMsgId": "c-33",
                            "globalMsgId": "g-44",
                            "platform": 2,
                            "deviceId": "dev-y"
                        }]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &frame_537,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
            Some(&handle.req_waiters),
        )
        .unwrap();
        let (pulled, has_more) = pull_task.await.unwrap();
        assert!(has_more);
        assert_eq!(pulled.len(), 1);
        assert_eq!(pulled[0].id, "act-2");

        // Verify cmd = 590 send_mobile_sync_request
        let h590 = handle.clone();
        let t590 = tokio::spawn(async move {
            h590.send_mobile_sync_request(serde_json::json!({ "syncId": "s1" }))
                .await
                .unwrap()
        });
        let d590 = match tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
            .await
            .unwrap()
            .unwrap()
        {
            OutgoingCommand::SendFrame { cmd, sub_cmd, data, .. } => {
                assert_eq!((cmd, sub_cmd), (590, 0));
                data
            }
            OutgoingCommand::Stop => panic!("expected SendFrame"),
        };
        assert_eq!(d590["data"], serde_json::json!({ "syncId": "s1" }));
        let frame_590 = make_frame(
            1,
            590,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "reqId": d590["reqId"],
                    "data": { "accepted": true }
                }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &frame_590,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
            Some(&handle.req_waiters),
        )
        .unwrap();
        assert_eq!(t590.await.unwrap()["accepted"], true);

        // Verify cmd = 591 ack_delete_sync_session
        let h591 = handle.clone();
        let t591 = tokio::spawn(async move {
            h591.ack_delete_sync_session("s1", 2, 1).await.unwrap()
        });
        let d591 = match tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
            .await
            .unwrap()
            .unwrap()
        {
            OutgoingCommand::SendFrame { cmd, sub_cmd, data, .. } => {
                assert_eq!((cmd, sub_cmd), (591, 0));
                data
            }
            OutgoingCommand::Stop => panic!("expected SendFrame"),
        };
        assert_eq!(
            d591["data"],
            serde_json::json!({ "syncId": "s1", "toDevice": 2, "reason": 1 })
        );
        let frame_591 = make_frame(
            1,
            591,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "reqId": d591["reqId"],
                    "data": { "deleted": true }
                }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &frame_591,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
            Some(&handle.req_waiters),
        )
        .unwrap();
        assert_eq!(t591.await.unwrap()["deleted"], true);

        // Verify cmd = 592 request_mobile_wakeup uses flat { reqId, syncId, toDevice }
        let h592 = handle.clone();
        let t592 = tokio::spawn(async move {
            h592.request_mobile_wakeup("sync-wake-9", 3).await.unwrap()
        });
        let d592 = match tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
            .await
            .unwrap()
            .unwrap()
        {
            OutgoingCommand::SendFrame { cmd, sub_cmd, data, .. } => {
                assert_eq!((cmd, sub_cmd), (592, 0));
                data
            }
            OutgoingCommand::Stop => panic!("expected SendFrame"),
        };
        assert!(d592.get("data").is_none());
        assert_eq!(d592["syncId"], "sync-wake-9");
        assert_eq!(d592["toDevice"], 3);
        let frame_592 = make_frame(
            1,
            592,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "reqId": d592["reqId"],
                    "data": { "woke": true }
                }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &frame_592,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
            Some(&handle.req_waiters),
        )
        .unwrap();
        assert_eq!(t592.await.unwrap()["woke"], true);

        // Verify cmd 551 routes to E2eeMessages (NOT plain User Message) & cmd 620/621/623/632 work
        let f551 = make_frame(
            1,
            551,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({ "data": { "msgs": [{ "cliMsgId": "c1", "uidFrom": "200" }] } }).to_string()
            }),
        );
        handle_binary_frame(
            &f551, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &ev_tx, &mut dup, &mut retries,
        )
        .unwrap();
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::E2eeMessages { cmd: 551, items, .. } if items.len() == 1
        ));

        let f620 = make_frame(
            1,
            620,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({ "data": { "noiseId": "n_1", "action": 1 } }).to_string()
            }),
        );
        handle_binary_frame(
            &f620, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &ev_tx, &mut dup, &mut retries,
        )
        .unwrap();
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ZCloudPush(v) if v["noiseId"] == "n_1"
        ));
    }

    #[tokio::test]
    async fn wave_1c_voip_604_raw_e2ee_713_715_pagination_backup_630_634_and_zcloud_unencrypted() {
        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec!["wss://ws1.chat.zalo.me".into()],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let mut cipher_key = None;
        let mut ping_active = false;
        let callbacks = Arc::new(Mutex::new(HashMap::new()));
        let completed = Arc::new(Mutex::new(HashMap::new()));
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let mut dup = false;
        let mut retries = HashMap::new();
        let waiters: ReqWaitersMap = Arc::new(Mutex::new(HashMap::new()));

        // 1. cmd 604 with stringified content["data"] parses into object in VoipRaw.
        let inner_voip_data = serde_json::json!({
            "uidN": "50005",
            "callId": "call-raw-604",
            "callType": 3
        })
        .to_string();
        let f604 = make_frame(
            1,
            604,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "controls": [{
                            "content": {
                                "act_type": "voip",
                                "act": "request",
                                "data": inner_voip_data
                            }
                        }]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &f604, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &completed, &ev_tx,
            &mut dup, &mut retries, Some(&waiters),
        )
        .unwrap();
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoipEvent { is_video: true, .. })
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoipCall(d))
                if d.call_id.as_deref() == Some("call-raw-604") && d.is_video
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoipRaw(v))
                if v["data"].is_object() && v["data"]["callId"] == "call-raw-604"
        ));

        // 2. 513/515 & 713/715 route to E2eeMessages with more & last_action_id.
        for cmd in [513u16, 515, 713, 715] {
            let f = make_frame(
                1,
                cmd,
                1,
                &serde_json::json!({
                    "encrypt": 0,
                    "data": serde_json::json!({
                        "data": {
                            "more": 1,
                            "lastActionId": format!("act-{cmd}"),
                            "msgs": [{ "cliMsgId": format!("m-{cmd}"), "uidFrom": "200" }]
                        }
                    }).to_string()
                }),
            );
            handle_binary_frame_with_waiters(
                &f, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &completed, &ev_tx,
                &mut dup, &mut retries, Some(&waiters),
            )
            .unwrap();
            assert!(matches!(
                ev_rx.try_recv().unwrap(),
                WsEvent::E2eeMessages {
                    cmd: c,
                    sub_cmd: 1,
                    is_group: false,
                    ref items,
                    more: true,
                    last_action_id: Some(ref lid),
                } if c == cmd && items.len() == 1 && lid == &format!("act-{cmd}")
            ));
        }

        // E2eeControlSessions and E2eeDeliveryAcks preserve more & last_action_id.
        let f517 = make_frame(
            1,
            517,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "more": true,
                        "lastActionId": "sess-cursor-9",
                        "eesession": []
                    }
                }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &f517, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &completed, &ev_tx,
            &mut dup, &mut retries, Some(&waiters),
        )
        .unwrap();
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::E2eeControlSessions {
                cmd: 517,
                more: true,
                last_action_id: Some(ref lid),
                ..
            } if lid == "sess-cursor-9"
        ));

        let f518 = make_frame(
            1,
            518,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "more": true,
                        "lastId": "ack-cursor-4",
                        "delivereds": [{ "msgId": "123" }]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &f518, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &completed, &ev_tx,
            &mut dup, &mut retries, Some(&waiters),
        )
        .unwrap();
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::E2eeDeliveryAcks {
                cmd: 518,
                sub_cmd: 1,
                is_group: false,
                ref items,
                more: true,
                last_action_id: Some(ref lid),
            } if items.len() == 1 && lid == "ack-cursor-4"
        ));

        // 3. cmd 630..=634 preserve error_code on the waiter response.
        for cmd in 630u16..=634 {
            let req_id = format!("req_{cmd}");
            let (tx, rx) = oneshot::channel();
            waiters.lock().unwrap().insert((cmd, req_id.clone()), tx);
            let f = make_frame(
                1,
                cmd,
                0,
                &serde_json::json!({
                    "encrypt": 0,
                    "data": serde_json::json!({
                        "reqId": req_id,
                        "error_code": 112,
                        "error_message": "backup error",
                        "data": { "bkid": "bk-1" }
                    }).to_string()
                }),
            );
            handle_binary_frame_with_waiters(
                &f, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &completed, &ev_tx,
                &mut dup, &mut retries, Some(&waiters),
            )
            .unwrap();
            let resp = rx.await.unwrap().unwrap();
            assert_eq!(resp["error_code"], 112);
            assert_eq!(resp["data"]["bkid"], "bk-1");
        }

        // 4. Unencrypted JSON object fallback on 620 / 621 / 623.
        let f620_obj = make_frame(
            1,
            620,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": { "noiseId": "n_unenc", "action": 1 }
            }),
        );
        let f621_obj = make_frame(
            1,
            621,
            0,
            &serde_json::json!({
                "mycloudMedia": { "forceVerify": true, "lastNoiseId": "n_2" }
            }),
        );
        let f623_obj = make_frame(
            1,
            623,
            0,
            &serde_json::json!({
                "data": { "data": { "done": true } }
            }),
        );
        for f in [&f620_obj, &f621_obj, &f623_obj] {
            handle_binary_frame_with_waiters(
                f, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &completed, &ev_tx,
                &mut dup, &mut retries, Some(&waiters),
            )
            .unwrap();
        }
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ZCloudPush(v) if v["noiseId"] == "n_unenc"
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ZCloudNeedVerify(v) if v["mycloudMedia"]["forceVerify"] == true
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ZCloudDoneMigrate(v) if v["done"] == true
        ));
    }

    #[tokio::test]
    async fn wave_1c_e2ee_waiter_req_id_push_548_550_and_direct_voip_arrays() {
        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec!["wss://ws1.chat.zalo.me".into()],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let mut cipher_key = None;
        let mut ping_active = false;
        let callbacks = Arc::new(Mutex::new(HashMap::new()));
        let completed = Arc::new(Mutex::new(HashMap::new()));
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let mut dup = false;
        let mut retries = HashMap::new();

        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
        let (stop_tx, _stop_rx) = watch::channel(false);
        let handle = WsHandle {
            cmd_tx,
            stop_tx: Arc::new(stop_tx),
            req_seq: Arc::new(AtomicU64::new(1)),
            req_waiters: Arc::new(Mutex::new(HashMap::new())),
        };

        // 1. Outgoing reqId on cmd 543, sub_cmd 1 resolves req_waiters without getting hijacked by E2eeControlSessions.
        let h543 = handle.clone();
        let t543 = tokio::spawn(async move {
            h543.e2ee_init_session(1, "20002", vec![serde_json::json!({ "deviceId": 1 })])
                .await
                .unwrap()
        });
        let sent_543 = match tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
            .await
            .unwrap()
            .unwrap()
        {
            OutgoingCommand::SendFrame { cmd, sub_cmd, data, .. } => {
                assert_eq!((cmd, sub_cmd), (543, 0));
                data
            }
            OutgoingCommand::Stop => panic!("expected SendFrame"),
        };
        let req_id_543 = sent_543["reqId"].as_str().unwrap().to_string();

        // While waiter 543 is pending, an unsolicited sub_cmd = 1 frame without reqId routes to E2eeControlSessions
        // without stealing the pending reqId waiter.
        let unsolicited_543 = make_frame(
            1,
            543,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "eesession": [{ "msgId": "unsolicited-543", "uidFrom": "30003" }]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &unsolicited_543,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
            Some(&handle.req_waiters),
        )
        .unwrap();
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::E2eeControlSessions { cmd: 543, sub_cmd: 1, ref items, .. }
                if items.len() == 1 && items[0].msg_id == "unsolicited-543"
        ));

        // Now deliver the sub_cmd = 1 response carrying the matching reqId.
        let reply_543 = make_frame(
            1,
            543,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "reqId": req_id_543,
                    "data": { "accepted": true, "sessionId": "ss-543" }
                }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &reply_543,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
            Some(&handle.req_waiters),
        )
        .unwrap();
        let resp_543 = tokio::time::timeout(Duration::from_secs(2), t543)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resp_543["accepted"], true);
        assert_eq!(resp_543["sessionId"], "ss-543");
        assert!(ev_rx.try_recv().is_err(), "matched reqId response must not emit E2eeControlSessions");

        // Also verify 544/545/547/580 sub_cmd = 1 responses with matching reqId resolve req_waiters cleanly.
        for cmd in [544u16, 545, 547, 580] {
            let rid = format!("req_sub1_{cmd}");
            let (tx, rx) = oneshot::channel();
            handle.req_waiters.lock().unwrap().insert((cmd, rid.clone()), tx);
            let frame = make_frame(
                1,
                cmd,
                1,
                &serde_json::json!({
                    "encrypt": 0,
                    "data": serde_json::json!({
                        "reqId": rid,
                        "data": { "okCmd": cmd }
                    }).to_string()
                }),
            );
            handle_binary_frame_with_waiters(
                &frame,
                &cfg,
                &mut cipher_key,
                &mut ping_active,
                &callbacks,
                &completed,
                &ev_tx,
                &mut dup,
                &mut retries,
                Some(&handle.req_waiters),
            )
            .unwrap();
            let resp = rx.await.unwrap().unwrap();
            assert_eq!(resp["okCmd"], cmd);
            assert!(ev_rx.try_recv().is_err());
        }

        // 2. Unsolicited server push on cmd 548 / 550 (and 549 / 581) with sub_cmd == 0 emits E2eeControlSessions.
        let push_548 = make_frame(
            1,
            548,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "eesession": [{
                            "msgId": "push-548",
                            "sessionData": { "uidFrom": "20002", "uidTo": "10001", "type": 1 }
                        }]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &push_548,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
            Some(&handle.req_waiters),
        )
        .unwrap();
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::E2eeControlSessions { cmd: 548, sub_cmd: 0, ref items, .. }
                if items.len() == 1 && items[0].msg_id == "push-548" && items[0].uid_from == "20002"
        ));

        let push_550 = make_frame(
            1,
            550,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "uidFrom": "40004",
                        "uidTo": "10001",
                        "type": 2
                    }
                }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &push_550,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
            Some(&handle.req_waiters),
        )
        .unwrap();
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::E2eeControlSessions { cmd: 550, sub_cmd: 0, ref items, .. }
                if items.len() == 1 && items[0].uid_from == "40004" && items[0].session_type == 2
        ));

        let empty_548 = make_frame(
            1,
            548,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({ "data": { "error_code": 0 } }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &empty_548,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
            Some(&handle.req_waiters),
        )
        .unwrap();
        assert!(ev_rx.try_recv().is_err(), "empty sub_cmd=0 548 payload should not emit E2eeControlSessions");

        // 3. dispatch_voip_frame emits VoipCall/VoipRaw for direct unwrapped objects in "voips"/"calls" arrays.
        dispatch_voip_frame(
            &serde_json::json!({
                "voips": [
                    {
                        "uidN": "50005",
                        "callId": "call-direct-voips",
                        "act": "request",
                        "callType": 3,
                        "data": serde_json::json!({ "rtpAddress": "10.1.1.1" }).to_string()
                    },
                    {
                        "content": {
                            "act_type": "voip",
                            "act": "accept",
                            "callId": "call-wrapped-voips",
                            "uid": "50006"
                        }
                    }
                ]
            }),
            &ev_tx,
        );
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoipEvent { ref uid, ref action, is_video: true, .. })
                if uid == "50005" && action == "request"
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoipCall(d))
                if d.call_id.as_deref() == Some("call-direct-voips")
                    && d.rtp_address.as_deref() == Some("10.1.1.1")
                    && d.is_video
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoipRaw(v))
                if v["callId"] == "call-direct-voips" && v["data"].is_object() && v["data"]["rtpAddress"] == "10.1.1.1"
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoipEvent { ref uid, ref action, .. })
                if uid == "50006" && action == "accept"
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoipCall(d))
                if d.call_id.as_deref() == Some("call-wrapped-voips")
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoipRaw(v))
                if v["callId"] == "call-wrapped-voips"
        ));

        dispatch_voip_frame(
            &serde_json::json!({
                "calls": [{
                    "callId": "call-direct-calls",
                    "callerId": "60006",
                    "data": serde_json::json!({ "codec": "opus" }).to_string()
                }]
            }),
            &ev_tx,
        );
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoipEvent { ref uid, .. })
                if uid == "60006"
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoipCall(d))
                if d.call_id.as_deref() == Some("call-direct-calls")
                    && d.codec.as_deref() == Some("opus")
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoipRaw(v))
                if v["callId"] == "call-direct-calls" && v["data"].is_object() && v["data"]["codec"] == "opus"
        ));
    }

    #[test]
    fn official_zalo_incoming_1v1_voip_frame_normalizes_params_and_detects_video_vs_audio() {
        let top_params = normalize_voip_raw_content(&serde_json::json!({
            "act": "request",
            "params": serde_json::json!({
                "id": "556677",
                "sessId": "sess-top"
            }).to_string()
        }));
        assert!(top_params["params"].is_object());
        assert_eq!(top_params["params"]["id"], "556677");

        let obj_data_str_params = normalize_voip_raw_content(&serde_json::json!({
            "act": "request",
            "data": {
                "uidN": "72057594037927999",
                "params": serde_json::json!({ "sessId": "sess-obj" }).to_string()
            }
        }));
        assert!(obj_data_str_params["data"]["params"].is_object());
        assert_eq!(obj_data_str_params["data"]["params"]["sessId"], "sess-obj");

        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec!["wss://ws1.chat.zalo.me".into()],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let mut cipher_key = None;
        let mut ping_active = false;
        let callbacks = Arc::new(Mutex::new(HashMap::new()));
        let completed = Arc::new(Mutex::new(HashMap::new()));
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let mut dup = false;
        let mut retries = HashMap::new();

        let make_official_voip_frame = |call_type: i32, call_id_num: i64, sess_id: &str| {
            let params_str = serde_json::json!({
                "id": call_id_num,
                "sessId": sess_id,
                "rtpIP": "103.11.22.33:16000",
                "rtcpIP": "103.11.22.33:16001",
                "servers": [
                    { "rtp": "103.11.22.33:16000", "rtcp": "103.11.22.33:16001" }
                ],
                "zrtc_config": {
                    "srtpRTCP": 1
                },
                "extendData": serde_json::json!({
                    "callType": call_type,
                    "video": { "codec": ["h264"] }
                }).to_string()
            })
            .to_string();
            let inner_data_str = serde_json::json!({
                "uidFrom": "20002",
                "uidTo": "10001",
                "uidN": "72057594037927937",
                "params": params_str
            })
            .to_string();
            make_frame(
                1,
                601,
                0,
                &serde_json::json!({
                    "encrypt": 0,
                    "data": serde_json::json!({
                        "data": {
                            "controls": [{
                                "content": {
                                    "act_type": "voip",
                                    "act": "request",
                                    "data": inner_data_str
                                }
                            }]
                        }
                    }).to_string()
                }),
            )
        };

        let video_frame = make_official_voip_frame(1, 91234567, "zrtc-sess-vid");
        handle_binary_frame_with_completed(
            &video_frame,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoipEvent {
                uid,
                group_id: None,
                action,
                is_video: true,
            }) if uid == "72057594037927937" && action == "request"
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoipCall(d))
                if d.uid == "72057594037927937"
                    && d.caller_id.as_deref() == Some("72057594037927937")
                    && d.callee_id.as_deref() == Some("10001")
                    && d.call_id.as_deref() == Some("91234567")
                    && d.session_id.as_deref() == Some("zrtc-sess-vid")
                    && d.rtp_address.as_deref() == Some("103.11.22.33:16000")
                    && d.rtcp_address.as_deref() == Some("103.11.22.33:16001")
                    && d.is_video
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoipRaw(v))
                if v["data"].is_object()
                    && v["data"]["params"].is_object()
                    && v["data"]["params"]["servers"][0]["rtp"] == "103.11.22.33:16000"
                    && v["data"]["params"]["servers"][0]["rtcp"] == "103.11.22.33:16001"
                    && v["data"]["params"]["zrtc_config"]["srtpRTCP"] == 1
        ));

        let audio_frame = make_official_voip_frame(0, 91234568, "zrtc-sess-aud");
        handle_binary_frame_with_completed(
            &audio_frame,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoipEvent {
                uid,
                is_video: false,
                ..
            }) if uid == "72057594037927937"
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoipCall(d))
                if d.call_id.as_deref() == Some("91234568")
                    && d.session_id.as_deref() == Some("zrtc-sess-aud")
                    && !d.is_video
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::VoipRaw(v))
                if v["data"]["params"].is_object()
        ));
    }

    #[tokio::test]
    async fn e2ee_waiter_preserves_nonzero_error_envelope() {
        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec!["wss://ws1.chat.zalo.me".into()],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let mut cipher_key = None;
        let mut ping_active = false;
        let callbacks = Arc::new(Mutex::new(HashMap::new()));
        let completed = Arc::new(Mutex::new(HashMap::new()));
        let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
        let mut dup = false;
        let mut retries = HashMap::new();

        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
        let (stop_tx, _stop_rx) = watch::channel(false);
        let handle = WsHandle {
            cmd_tx,
            stop_tx: Arc::new(stop_tx),
            req_seq: Arc::new(AtomicU64::new(1)),
            req_waiters: Arc::new(Mutex::new(HashMap::new())),
        };

        let h_err = handle.clone();
        let t_err = tokio::spawn(async move {
            h_err.e2ee_get_list_user_e2ee(true, None).await.unwrap()
        });
        let req_id_err = match tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
            .await
            .unwrap()
            .unwrap()
        {
            OutgoingCommand::SendFrame { cmd, sub_cmd, data, .. } => {
                assert_eq!((cmd, sub_cmd), (563, 0));
                data["reqId"].as_str().unwrap().to_string()
            }
            OutgoingCommand::Stop => panic!("expected SendFrame"),
        };
        let err_frame = make_frame(
            1,
            563,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "reqId": req_id_err,
                    "error_code": 500,
                    "data": {}
                }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &err_frame,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
            Some(&handle.req_waiters),
        )
        .unwrap();
        let resp_err = tokio::time::timeout(Duration::from_secs(2), t_err)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resp_err["error_code"], 500);

        let h_ok = handle.clone();
        let t_ok = tokio::spawn(async move {
            h_ok.e2ee_get_list_user_e2ee(true, None).await.unwrap()
        });
        let req_id_ok = match tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
            .await
            .unwrap()
            .unwrap()
        {
            OutgoingCommand::SendFrame { cmd, sub_cmd, data, .. } => {
                assert_eq!((cmd, sub_cmd), (563, 0));
                data["reqId"].as_str().unwrap().to_string()
            }
            OutgoingCommand::Stop => panic!("expected SendFrame"),
        };
        let ok_frame = make_frame(
            1,
            563,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "reqId": req_id_ok,
                    "error_code": 0,
                    "data": { "uids": ["222"] }
                }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &ok_frame,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
            Some(&handle.req_waiters),
        )
        .unwrap();
        let resp_ok = tokio::time::timeout(Duration::from_secs(2), t_ok)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resp_ok["uids"], serde_json::json!(["222"]));
    }

    #[tokio::test]
    async fn connected_emitted_only_after_cipher_key_and_headers_respect_api_type() {
        // Case A: Web API type emits Origin and uses ws_url cookies; Connected waits for CipherKey.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (req_tx, req_rx) = oneshot::channel::<String>();
        let (send_key_tx, send_key_rx) = oneshot::channel::<()>();

        let server_task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let req = accept_ws_handshake(&mut sock).await;
            let _ = req_tx.send(req);
            let _ = send_key_rx.await;
            let key_frame =
                encode_ws_frame(1, 1, 1, &serde_json::json!({ "key": "cipher-web-1" })).unwrap();
            write_ws_binary_frame(&mut sock, &key_frame).await;
            let _ = tokio::time::sleep(Duration::from_millis(200)).await;
        });

        let jar_web = crate::cookies::CookieJar::new();
        jar_web.upsert_cookie(crate::cookies::StoredCookie {
            name: "ws_tok".into(),
            value: "abc".into(),
            domain: "127.0.0.1".into(),
            path: "/".into(),
            expires_epoch: None,
            secure: false,
            http_only: false,
            host_only: true,
        });
        let http_web =
            ZaloHttp::new(jar_web, None, crate::version::ApiVersionInfo::default()).unwrap();
        let cfg_web = WsConfig {
            uid: "10001".into(),
            urls: vec![format!("ws://{addr}/ws")],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let (handle_web, mut ev_rx_web) =
            WsHandle::connect(http_web, cfg_web, Arc::new(Mutex::new(HashMap::new()))).unwrap();

        let req_web = tokio::time::timeout(Duration::from_secs(5), req_rx)
            .await
            .unwrap()
            .unwrap();
        let req_web_lower = req_web.to_ascii_lowercase();
        assert!(
            req_web_lower.contains("\r\norigin: https://chat.zalo.me\r\n"),
            "expected Origin header for web api_type, got:\n{req_web}"
        );
        assert!(
            req_web_lower.contains("\r\ncookie: ws_tok=abc\r\n"),
            "expected ws_url cookie header, got:\n{req_web}"
        );

        assert!(
            tokio::time::timeout(Duration::from_millis(80), ev_rx_web.recv())
                .await
                .is_err(),
            "WsEvent::Connected must not be emitted before CipherKey arrives"
        );

        let _ = send_key_tx.send(());
        let ev1 = tokio::time::timeout(Duration::from_secs(5), ev_rx_web.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(ev1, WsEvent::Connected));
        let ev2 = tokio::time::timeout(Duration::from_secs(5), ev_rx_web.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(ev2, WsEvent::CipherKey(ref k) if k == "cipher-web-1"));

        handle_web.stop();
        let _ = tokio::time::timeout(Duration::from_secs(5), server_task).await;

        // Case B: Desktop Windows API type omits Origin and falls back to chat.zalo.me cookies.
        let listener_dt = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_dt = listener_dt.local_addr().unwrap();
        let (req_dt_tx, req_dt_rx) = oneshot::channel::<String>();

        let server_dt = tokio::spawn(async move {
            let (mut sock, _) = listener_dt.accept().await.unwrap();
            let req = accept_ws_handshake(&mut sock).await;
            let _ = req_dt_tx.send(req);
            let key_frame =
                encode_ws_frame(1, 1, 1, &serde_json::json!({ "key": "cipher-dt-1" })).unwrap();
            write_ws_binary_frame(&mut sock, &key_frame).await;
            let _ = tokio::time::sleep(Duration::from_millis(200)).await;
        });

        let jar_dt = crate::cookies::CookieJar::new();
        jar_dt.upsert_cookie(crate::cookies::StoredCookie {
            name: "zpw_sek".into(),
            value: "fallback".into(),
            domain: "chat.zalo.me".into(),
            path: "/".into(),
            expires_epoch: None,
            secure: true,
            http_only: true,
            host_only: true,
        });
        let http_dt = ZaloHttp::new(
            jar_dt,
            None,
            crate::version::ApiVersionInfo::desktop_windows(),
        )
        .unwrap();
        let cfg_dt = WsConfig {
            uid: "10001".into(),
            urls: vec![format!("ws://{addr_dt}/ws")],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let (handle_dt, mut ev_rx_dt) =
            WsHandle::connect(http_dt, cfg_dt, Arc::new(Mutex::new(HashMap::new()))).unwrap();

        let req_dt = tokio::time::timeout(Duration::from_secs(5), req_dt_rx)
            .await
            .unwrap()
            .unwrap();
        let req_dt_lower = req_dt.to_ascii_lowercase();
        assert!(
            !req_dt_lower.contains("\r\norigin:"),
            "Desktop Windows api_type must omit Origin header, got:\n{req_dt}"
        );
        assert!(
            req_dt_lower.contains("\r\ncookie: zpw_sek=fallback\r\n"),
            "expected fallback chat.zalo.me cookie header, got:\n{req_dt}"
        );
        let ev_dt = tokio::time::timeout(Duration::from_secs(5), ev_rx_dt.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(ev_dt, WsEvent::Connected));

        handle_dt.stop();
        let _ = tokio::time::timeout(Duration::from_secs(5), server_dt).await;
    }

    #[test]
    fn next_retry_delay_stops_on_3003_and_caps_1006() {
        let mut settings = SocketSettings::default();
        settings.close_and_retry_codes.push(3003);
        settings.retries.insert(
            "3003".into(),
            crate::models::SocketRetryPolicy {
                max: Some(3),
                times: vec![100, 200, 300],
                multiple: None,
            },
        );
        settings.close_and_retry_codes.push(1006);
        settings.retries.insert(
            "1006".into(),
            crate::models::SocketRetryPolicy {
                max: Some(1),
                times: vec![500],
                multiple: None,
            },
        );

        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec![
                "wss://ws1-msg.chat.zalo.me".into(),
                "wss://ws2-msg.chat.zalo.me".into(),
            ],
            socket_settings: settings,
            self_listen: false,
            retry_on_close: true,
        };
        let mut retries = HashMap::new();
        let mut rot = 0usize;

        assert_eq!(next_retry_delay(&cfg, 3003, &mut retries, &mut rot), None);
        assert_eq!(rot, 0);

        let expected = [500u64, 2_000, 4_000, 8_000, 16_000];
        for exp in expected {
            assert_eq!(
                next_retry_delay(&cfg, 1006, &mut retries, &mut rot),
                Some(Duration::from_millis(exp))
            );
        }
        assert_eq!(next_retry_delay(&cfg, 1006, &mut retries, &mut rot), None);
    }

    #[test]
    fn parse_seen_event_resolves_peer_for_one_on_one() {
        let peer_from_uid = parse_seen_event(
            "10001",
            &serde_json::json!({
                "idTo": "0",
                "uidFrom": "20002",
                "msgId": "101",
                "realMsgId": "101",
                "seenUids": []
            }),
            ThreadType::User,
        );
        assert_eq!(peer_from_uid.thread_id, "20002");
        assert!(!peer_from_uid.is_self);

        let peer_from_seen_uids = parse_seen_event(
            "10001",
            &serde_json::json!({
                "idTo": "0",
                "uidFrom": "0",
                "msgId": "102",
                "realMsgId": "102",
                "seenUids": ["10001", "20002"]
            }),
            ThreadType::User,
        );
        assert_eq!(peer_from_seen_uids.thread_id, "20002");
        assert!(peer_from_seen_uids.is_self);

        let self_fallback = parse_seen_event(
            "10001",
            &serde_json::json!({
                "idTo": "0",
                "uidFrom": "10001",
                "msgId": "103",
                "realMsgId": "103",
                "seenUids": ["10001"]
            }),
            ThreadType::User,
        );
        assert_eq!(self_fallback.thread_id, "10001");
        assert!(self_fallback.is_self);
    }

    #[tokio::test]
    async fn disconnect_fails_fast_req_waiters_and_drains_stop_cmd() {
        // Part 1: Pending req_waiters fail immediately on disconnect without waiting WS_REQUEST_TIMEOUT.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = accept_ws_handshake(&mut sock).await;
            let key_frame =
                encode_ws_frame(1, 1, 1, &serde_json::json!({ "key": "cipher-fast-fail" }))
                    .unwrap();
            write_ws_binary_frame(&mut sock, &key_frame).await;
            let _ = read_ws_client_frame(&mut sock).await;
            let _ = sock.shutdown().await;
            drop(sock);
        });

        let http = ZaloHttp::new(
            crate::cookies::CookieJar::new(),
            None,
            crate::version::ApiVersionInfo::default(),
        )
        .unwrap();
        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec![format!("ws://{addr}/ws")],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let (handle, mut ev_rx) =
            WsHandle::connect(http, cfg, Arc::new(Mutex::new(HashMap::new()))).unwrap();

        loop {
            let ev = tokio::time::timeout(Duration::from_secs(5), ev_rx.recv())
                .await
                .unwrap()
                .unwrap();
            if matches!(ev, WsEvent::CipherKey(_)) {
                break;
            }
        }

        let rpc_err = tokio::time::timeout(
            Duration::from_secs(3),
            handle.e2ee_get_list_user_e2ee(true, None),
        )
        .await
        .expect("request_and_wait must fail fast on disconnect")
        .unwrap_err();
        assert!(
            rpc_err.to_string().contains("WebSocket disconnected"),
            "unexpected error: {rpc_err}"
        );
        handle.stop();
        let _ = tokio::time::timeout(Duration::from_secs(5), server_task).await;

        // Part 2: OutgoingCommand::Stop queued before CipherKey is drained on disconnect and stops retry.
        let listener_stop = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_stop = listener_stop.local_addr().unwrap();
        let (ready_tx, ready_rx) = oneshot::channel::<()>();
        let (drop_tx, drop_rx) = oneshot::channel::<()>();
        let server_stop = tokio::spawn(async move {
            let (mut sock, _) = listener_stop.accept().await.unwrap();
            let _ = accept_ws_handshake(&mut sock).await;
            let _ = ready_tx.send(());
            let _ = drop_rx.await;
            let _ = sock.shutdown().await;
            drop(sock);
        });

        let http_stop = ZaloHttp::new(
            crate::cookies::CookieJar::new(),
            None,
            crate::version::ApiVersionInfo::default(),
        )
        .unwrap();
        let cfg_stop = WsConfig {
            uid: "10001".into(),
            urls: vec![format!("ws://{addr_stop}/ws")],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: true,
        };
        let (ev_tx, mut ev_rx_stop) = mpsc::unbounded_channel();
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (_stop_tx, stop_rx) = watch::channel(false);
        let loop_task = tokio::spawn(run_ws_loop(
            http_stop,
            cfg_stop,
            Arc::new(Mutex::new(HashMap::new())),
            Arc::new(Mutex::new(HashMap::new())),
            ev_tx,
            cmd_rx,
            stop_rx,
            Arc::new(AtomicU64::new(0)),
            Arc::new(Mutex::new(HashMap::new())),
        ));

        tokio::time::timeout(Duration::from_secs(5), ready_rx)
            .await
            .unwrap()
            .unwrap();
        cmd_tx.send(OutgoingCommand::Stop).unwrap();
        let _ = drop_tx.send(());

        tokio::time::timeout(Duration::from_secs(5), loop_task)
            .await
            .unwrap()
            .unwrap();
        let mut saw_closed_1000 = false;
        while let Ok(ev) = ev_rx_stop.try_recv() {
            if let WsEvent::Closed { code, .. } = ev
                && code == 1000
            {
                saw_closed_1000 = true;
            }
        }
        assert!(
            saw_closed_1000,
            "expected WsEvent::Closed {{ code: 1000 }} from drained OutgoingCommand::Stop"
        );
        let _ = tokio::time::timeout(Duration::from_secs(5), server_stop).await;
    }

    #[test]
    fn should_reset_retry_counts_and_caps_huge_server_max() {
        let now = tokio::time::Instant::now();
        assert!(!should_reset_retry_counts(None, now));
        assert!(!should_reset_retry_counts(
            now.checked_sub(Duration::from_secs(5)),
            now
        ));
        assert!(should_reset_retry_counts(
            now.checked_sub(WS_STABLE_CONNECTION_DURATION),
            now
        ));
        assert!(should_reset_retry_counts(
            now.checked_sub(Duration::from_secs(60)),
            now
        ));

        let mut settings = SocketSettings::default();
        settings.close_and_retry_codes.push(1006);
        settings.retries.insert(
            "1006".into(),
            crate::models::SocketRetryPolicy {
                max: Some(100),
                times: vec![2_000],
                multiple: None,
            },
        );
        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec!["wss://ws1-msg.chat.zalo.me".into()],
            socket_settings: settings,
            self_listen: false,
            retry_on_close: true,
        };
        let mut retries = HashMap::new();
        let mut rot = 0usize;
        let expected_attempts = MAX_SERVER_WS_RETRIES + MAX_TRANSIENT_WS_RETRIES;
        for _ in 0..expected_attempts {
            assert!(next_retry_delay(&cfg, 1006, &mut retries, &mut rot).is_some());
        }
        assert_eq!(next_retry_delay(&cfg, 1006, &mut retries, &mut rot), None);
    }

    #[tokio::test]
    async fn group_e2ee_ws_commands_and_routing() {
        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec!["wss://ws1.chat.zalo.me".into()],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let mut cipher_key = None;
        let mut ping_active = false;
        let callbacks = Arc::new(Mutex::new(HashMap::new()));
        let completed = Arc::new(Mutex::new(HashMap::new()));
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let mut dup = false;
        let mut retries = HashMap::new();

        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
        let (stop_tx, _stop_rx) = watch::channel(false);
        let handle = WsHandle {
            cmd_tx,
            stop_tx: Arc::new(stop_tx),
            req_seq: Arc::new(AtomicU64::new(1)),
            req_waiters: Arc::new(Mutex::new(HashMap::new())),
        };

        // 1. Outgoing 562, 561, 559, 546, 582 payloads & sub_cmd == 0 waiter resolution.
        let h562 = handle.clone();
        let t562 = tokio::spawn(async move {
            h562.check_e2ee_group_compatible("g9001", &["20002".into(), "30003".into()], true)
                .await
                .unwrap()
        });
        let (cmd_562, sub_562, data_562) = match tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
            .await
            .unwrap()
            .unwrap()
        {
            OutgoingCommand::SendFrame { cmd, sub_cmd, data, .. } => (cmd, sub_cmd, data),
            OutgoingCommand::Stop => panic!("expected SendFrame"),
        };
        assert_eq!((cmd_562, sub_562), (562, 0));
        assert_eq!(data_562["data"]["groupId"], "9001");
        assert_eq!(data_562["data"]["enableEE"], 1);
        assert_eq!(data_562["data"]["uids"], serde_json::json!(["20002", "30003"]));
        let req_id_562 = data_562["reqId"].as_str().unwrap().to_string();
        let reply_562 = make_frame(
            1,
            562,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "reqId": req_id_562,
                    "data": { "compatible": true }
                }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &reply_562, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &completed, &ev_tx,
            &mut dup, &mut retries, Some(&handle.req_waiters),
        )
        .unwrap();
        assert_eq!(t562.await.unwrap()["compatible"], true);
        assert!(ev_rx.try_recv().is_err());

        let h561 = handle.clone();
        let t561 = tokio::spawn(async move {
            h561.send_e2ee_group_init(
                "g9001",
                "20002",
                1,
                &[E2eeInitDeviceEntry {
                    device_id: 2,
                    registration_id: Some(77),
                    session_key: Some(88),
                    e2ee_type: Some(3),
                    data: Some("b64-sk".into()),
                }],
            )
            .await
            .unwrap()
        });
        let (cmd_561, sub_561, data_561) = match tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
            .await
            .unwrap()
            .unwrap()
        {
            OutgoingCommand::SendFrame { cmd, sub_cmd, data, .. } => (cmd, sub_cmd, data),
            OutgoingCommand::Stop => panic!("expected SendFrame"),
        };
        assert_eq!((cmd_561, sub_561), (561, 0));
        assert_eq!(data_561["data"]["type"], 1);
        assert_eq!(data_561["data"]["uidTo"], "20002");
        assert_eq!(data_561["data"]["tId"], "9001");
        assert_eq!(data_561["data"]["data"][0]["deviceId"], 2);
        let req_id_561 = data_561["reqId"].as_str().unwrap().to_string();
        let reply_561 = make_frame(
            1,
            561,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "reqId": req_id_561,
                    "data": { "ok": true }
                }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &reply_561, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &completed, &ev_tx,
            &mut dup, &mut retries, Some(&handle.req_waiters),
        )
        .unwrap();
        assert_eq!(t561.await.unwrap()["ok"], true);

        let h559 = handle.clone();
        let t559 = tokio::spawn(async move {
            h559.send_e2ee_group_init_failed_ack("g9001", "20002", "dev-2", 1_700_000_001, -4)
                .await
                .unwrap()
        });
        let (cmd_559, sub_559, data_559) = match tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
            .await
            .unwrap()
            .unwrap()
        {
            OutgoingCommand::SendFrame { cmd, sub_cmd, data, .. } => (cmd, sub_cmd, data),
            OutgoingCommand::Stop => panic!("expected SendFrame"),
        };
        assert_eq!((cmd_559, sub_559), (559, 0));
        assert_eq!(data_559["data"]["groupId"], "9001");
        assert_eq!(data_559["data"]["uidTo"], "20002");
        assert_eq!(data_559["data"]["toDeviceId"], "dev-2");
        assert_eq!(data_559["data"]["ts"], "1700000001");
        assert_eq!(data_559["data"]["err"], -4);
        let req_id_559 = data_559["reqId"].as_str().unwrap().to_string();
        let reply_559 = make_frame(
            1,
            559,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({ "reqId": req_id_559, "data": { "acked": 559 } }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &reply_559, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &completed, &ev_tx,
            &mut dup, &mut retries, Some(&handle.req_waiters),
        )
        .unwrap();
        assert_eq!(t559.await.unwrap()["acked"], 559);

        let h546 = handle.clone();
        let t546 = tokio::spawn(async move {
            h546.send_e2ee_group_sessions_stale_ack(&["g9001".into(), "9002".into()], 1_700_000_002)
                .await
                .unwrap()
        });
        let (cmd_546, sub_546, data_546) = match tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
            .await
            .unwrap()
            .unwrap()
        {
            OutgoingCommand::SendFrame { cmd, sub_cmd, data, .. } => (cmd, sub_cmd, data),
            OutgoingCommand::Stop => panic!("expected SendFrame"),
        };
        assert_eq!((cmd_546, sub_546), (546, 0));
        assert_eq!(data_546["data"]["groupIds"], serde_json::json!(["9001", "9002"]));
        assert_eq!(data_546["data"]["ts"], "1700000002");
        let req_id_546 = data_546["reqId"].as_str().unwrap().to_string();
        let reply_546 = make_frame(
            1,
            546,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({ "reqId": req_id_546, "data": { "acked": 546 } }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &reply_546, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &completed, &ev_tx,
            &mut dup, &mut retries, Some(&handle.req_waiters),
        )
        .unwrap();
        assert_eq!(t546.await.unwrap()["acked"], 546);

        let h582 = handle.clone();
        let t582 = tokio::spawn(async move {
            h582.downgrade_e2ee_group("g9001", 4242, None).await.unwrap()
        });
        let (cmd_582, sub_582, data_582) = match tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
            .await
            .unwrap()
            .unwrap()
        {
            OutgoingCommand::SendFrame { cmd, sub_cmd, data, .. } => (cmd, sub_cmd, data),
            OutgoingCommand::Stop => panic!("expected SendFrame"),
        };
        assert_eq!((cmd_582, sub_582), (582, 0));
        assert_eq!(data_582["data"]["destId"], "9001");
        assert_eq!(data_582["data"]["id"], 4242);
        assert_eq!(data_582["data"]["reason"], 0);
        let req_id_582 = data_582["reqId"].as_str().unwrap().to_string();
        let reply_582 = make_frame(
            1,
            582,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({ "reqId": req_id_582, "data": { "downgraded": true } }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &reply_582, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &completed, &ev_tx,
            &mut dup, &mut retries, Some(&handle.req_waiters),
        )
        .unwrap();
        assert_eq!(t582.await.unwrap()["downgraded"], true);

        // 2. Incoming Group E2EE message frames 552 and 514 route to E2eeMessages with is_group: true.
        for (cmd, sub) in [(552u16, 0u8), (514u16, 1u8)] {
            let f = make_frame(
                1,
                cmd,
                sub,
                &serde_json::json!({
                    "encrypt": 0,
                    "data": serde_json::json!({
                        "data": {
                            "more": 1,
                            "lastActionId": format!("grp-act-{cmd}"),
                            "groupMsgs": [{ "cliMsgId": format!("gm-{cmd}"), "uidFrom": "20002", "idTo": "9001" }]
                        }
                    }).to_string()
                }),
            );
            handle_binary_frame_with_waiters(
                &f, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &completed, &ev_tx,
                &mut dup, &mut retries, Some(&handle.req_waiters),
            )
            .unwrap();
            assert!(matches!(
                ev_rx.try_recv().unwrap(),
                WsEvent::E2eeMessages {
                    cmd: c,
                    sub_cmd: s,
                    is_group: true,
                    ref items,
                    more: true,
                    last_action_id: Some(ref lid),
                } if c == cmd && s == sub && items.len() == 1 && lid == &format!("grp-act-{cmd}")
            ));
        }

        // 3. Incoming Group E2EE delivery ACKs 554, 519, and 558 route to E2eeDeliveryAcks with is_group: true.
        for cmd in [554u16, 519, 558] {
            let f = make_frame(
                1,
                cmd,
                0,
                &serde_json::json!({
                    "encrypt": 0,
                    "data": serde_json::json!({
                        "data": {
                            "more": true,
                            "lastActionId": format!("ack-{cmd}"),
                            "delivereds": [{ "msgId": format!("m-{cmd}") }]
                        }
                    }).to_string()
                }),
            );
            handle_binary_frame_with_waiters(
                &f, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &completed, &ev_tx,
                &mut dup, &mut retries, Some(&handle.req_waiters),
            )
            .unwrap();
            assert!(matches!(
                ev_rx.try_recv().unwrap(),
                WsEvent::E2eeDeliveryAcks {
                    cmd: c,
                    sub_cmd: 0,
                    is_group: true,
                    ref items,
                    more: true,
                    last_action_id: Some(ref lid),
                } if c == cmd && items.len() == 1 && lid == &format!("ack-{cmd}")
            ));
        }

        // 4. Outgoing cmd 558 waiter (e2ee_delete_queue_ack) resolves waiter instead of emitting E2eeDeliveryAcks.
        let h558 = handle.clone();
        let t558 = tokio::spawn(async move {
            h558.e2ee_delete_queue_ack(true, vec![serde_json::json!({ "msgId": "m-558" })])
                .await
                .unwrap()
        });
        let (cmd_558, sub_558, data_558) = match tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
            .await
            .unwrap()
            .unwrap()
        {
            OutgoingCommand::SendFrame { cmd, sub_cmd, data, .. } => (cmd, sub_cmd, data),
            OutgoingCommand::Stop => panic!("expected SendFrame"),
        };
        assert_eq!((cmd_558, sub_558), (558, 1));
        let req_id_558 = data_558["reqId"].as_str().unwrap().to_string();
        let reply_558 = make_frame(
            1,
            558,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({ "reqId": req_id_558, "data": { "deleted": 1 } }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &reply_558, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &completed, &ev_tx,
            &mut dup, &mut retries, Some(&handle.req_waiters),
        )
        .unwrap();
        assert_eq!(t558.await.unwrap()["deleted"], 1);
        assert!(ev_rx.try_recv().is_err());

        // 5. Unsolicited push sub_cmd=0 on 546, 559, 561, 582 without uidFrom preserves group IDs and emits E2eeControlSessions.
        let push_546 = make_frame(
            1,
            546,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": { "groupIds": ["9001", "9002"], "ts": "1700000100" }
                }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &push_546, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &completed, &ev_tx,
            &mut dup, &mut retries, Some(&handle.req_waiters),
        )
        .unwrap();
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::E2eeControlSessions { cmd: 546, sub_cmd: 0, ref items, .. }
                if items.len() == 1
                    && items[0].t_id == "9001"
                    && items[0].thread_id == "9001"
                    && items[0].ts == 1_700_000_100
                    && items[0].data["groupIds"] == serde_json::json!(["9001", "9002"])
        ));

        let push_559 = make_frame(
            1,
            559,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": { "groupId": "9003", "uidTo": "20002", "toDeviceId": "2", "ts": 1700000200, "err": -2 }
                }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &push_559, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &completed, &ev_tx,
            &mut dup, &mut retries, Some(&handle.req_waiters),
        )
        .unwrap();
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::E2eeControlSessions { cmd: 559, sub_cmd: 0, ref items, .. }
                if items.len() == 1
                    && items[0].t_id == "9003"
                    && items[0].uid_to == "20002"
                    && items[0].device_id == 2
                    && items[0].ts == 1_700_000_200
        ));

        let push_561 = make_frame(
            1,
            561,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "tId": "9004",
                        "uidTo": "10001",
                        "type": 1,
                        "data": [{ "deviceId": 1, "data": "cipher" }]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &push_561, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &completed, &ev_tx,
            &mut dup, &mut retries, Some(&handle.req_waiters),
        )
        .unwrap();
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::E2eeControlSessions { cmd: 561, sub_cmd: 0, ref items, .. }
                if items.len() == 1
                    && items[0].t_id == "9004"
                    && items[0].thread_id == "9004"
                    && items[0].session_type == 1
                    && items[0].data[0]["data"] == "cipher"
        ));

        let push_582 = make_frame(
            1,
            582,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": { "destId": "9005", "id": 999, "reason": 1 }
                }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &push_582, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &completed, &ev_tx,
            &mut dup, &mut retries, Some(&handle.req_waiters),
        )
        .unwrap();
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::E2eeControlSessions { cmd: 582, sub_cmd: 0, ref items, .. }
                if items.len() == 1
                    && items[0].t_id == "9005"
                    && items[0].thread_id == "9005"
                    && items[0].data["id"] == 999
        ));
    }

    #[test]
    fn group_control_sync_update_group_type_emits_single_control_sync_event() {
        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec!["wss://ws1-msg.chat.zalo.me".into()],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let callbacks: UploadCallbacksMap = Arc::new(Mutex::new(HashMap::new()));
        let completed: CompletedUploadsMap = Arc::new(Mutex::new(HashMap::new()));
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let mut cipher_key = None;
        let mut ping_active = false;
        let mut dup = false;
        let mut retries = HashMap::new();

        let frame = make_frame(
            1,
            601,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "controls": [
                            {
                                "content": {
                                    "act_type": "group",
                                    "act": "update_group_type",
                                    "data": { "grid": "90001", "groupType": 2 }
                                }
                            }
                        ]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame_with_completed(
            &frame,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &completed,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();

        match ev_rx.try_recv().unwrap() {
            WsEvent::ControlSync(ControlSyncEvent::GroupTypeUpdated { group_id, group_type }) => {
                assert_eq!(group_id, "90001");
                assert_eq!(group_type, 2);
            }
            other => panic!("expected ControlSync::GroupTypeUpdated, got {other:?}"),
        }
        assert!(
            ev_rx.try_recv().is_err(),
            "update_group_type must not emit duplicate GroupEvent"
        );
    }

    #[tokio::test]
    async fn e2ee_done_process_session_557_and_offline_queue_wire_contract() {
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
        let (_stop_tx, stop_rx) = watch::channel(false);
        drop(stop_rx);
        let handle = WsHandle {
            cmd_tx,
            stop_tx: Arc::new(_stop_tx),
            req_seq: Arc::new(AtomicU64::new(1)),
            req_waiters: Arc::new(Mutex::new(HashMap::new())),
        };
        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec!["wss://ws1-msg.chat.zalo.me".into()],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let callbacks: UploadCallbacksMap = Arc::new(Mutex::new(HashMap::new()));
        let completed: CompletedUploadsMap = Arc::new(Mutex::new(HashMap::new()));
        let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
        let mut cipher_key = None;
        let mut ping_active = true;
        let mut dup = false;
        let mut retries = HashMap::new();

        // 1. cmd=545 sends sub_cmd=1 with data.queueName="" and data.info.
        let h545 = handle.clone();
        let t545 = tokio::spawn(async move {
            h545.e2ee_done_process_session(vec![serde_json::json!({
                "gid": "msg-543",
                "cmd": 543,
                "subCmd": 0,
                "sid": "30003",
                "deviceId": 0
            })])
            .await
            .unwrap()
        });
        let (cmd_545, sub_545, data_545) =
            match tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
                .await
                .unwrap()
                .unwrap()
            {
                OutgoingCommand::SendFrame { cmd, sub_cmd, data, .. } => (cmd, sub_cmd, data),
                OutgoingCommand::Stop => panic!("expected SendFrame"),
            };
        assert_eq!((cmd_545, sub_545), (545, 1));
        assert_eq!(data_545["data"]["queueName"], "");
        assert_eq!(data_545["data"]["info"][0]["gid"], "msg-543");
        assert_eq!(data_545["data"]["info"][0]["sid"], "30003");
        let req_id_545 = data_545["reqId"].as_str().unwrap().to_string();
        let reply_545 = make_frame(
            1,
            545,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({ "reqId": req_id_545, "data": { "ok": true } }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &reply_545, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &completed, &ev_tx,
            &mut dup, &mut retries, Some(&handle.req_waiters),
        )
        .unwrap();
        assert_eq!(t545.await.unwrap()["ok"], true);

        // 2. cmd=557 (1-1 e2ee_delete_queue_ack) sends sub_cmd=1.
        let h557 = handle.clone();
        let t557 = tokio::spawn(async move {
            h557.e2ee_delete_queue_ack(false, vec![serde_json::json!({ "msgId": "m-557" })])
                .await
                .unwrap()
        });
        let (cmd_557, sub_557, data_557) =
            match tokio::time::timeout(Duration::from_secs(2), cmd_rx.recv())
                .await
                .unwrap()
                .unwrap()
            {
                OutgoingCommand::SendFrame { cmd, sub_cmd, data, .. } => (cmd, sub_cmd, data),
                OutgoingCommand::Stop => panic!("expected SendFrame"),
            };
        assert_eq!((cmd_557, sub_557), (557, 1));
        let req_id_557 = data_557["reqId"].as_str().unwrap().to_string();
        let reply_557 = make_frame(
            1,
            557,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({ "reqId": req_id_557, "data": { "deleted": 1 } }).to_string()
            }),
        );
        handle_binary_frame_with_waiters(
            &reply_557, &cfg, &mut cipher_key, &mut ping_active, &callbacks, &completed, &ev_tx,
            &mut dup, &mut retries, Some(&handle.req_waiters),
        )
        .unwrap();
        assert_eq!(t557.await.unwrap()["deleted"], 1);

        // 3. request_offline_queue uses string "1" for 510/515/517 and numeric 1 for 518/519.
        for (cmd, sub, expected) in [
            (510u16, 1u8, serde_json::json!("1")),
            (515u16, 0u8, serde_json::json!("1")),
            (517u16, 0u8, serde_json::json!("1")),
            (518u16, 0u8, serde_json::json!(1)),
            (519u16, 0u8, serde_json::json!(1)),
        ] {
            handle.request_offline_queue(cmd, sub, true, None).unwrap();
            let (got_cmd, got_sub, got_data) = match cmd_rx.try_recv().unwrap() {
                OutgoingCommand::SendFrame { cmd, sub_cmd, data, .. } => (cmd, sub_cmd, data),
                OutgoingCommand::Stop => panic!("expected SendFrame"),
            };
            assert_eq!((got_cmd, got_sub), (cmd, sub));
            assert_eq!(got_data["first"], true);
            assert_eq!(got_data["lastId"], expected);
        }
    }

    #[test]
    fn queue_status_extraction_handles_exact_prefix_and_numeric_ids() {
        let data = serde_json::json!({
            "queueStatus": {
                "510_1": {
                    "lastId": 987654321u64,
                    "ids": [1001, " 1002 ", "0", 0, "", "  "],
                    "evict": 1
                },
                "511_0": {
                    "lastId": " 555 ",
                    "ids": ["2001", 2002],
                    "evict": "true"
                },
                "610_0": {
                    "lastId": "111"
                },
                "610_1": {
                    "lastId": "222"
                },
                "501_0": {
                    "lastId": "0",
                    "ids": ["0", ""],
                    "evict": 0
                }
            }
        });

        assert_eq!(
            parse_queue_status_entry(&data, 510, 1),
            Some(WsQueueStatusEntry {
                last_id: Some("987654321".into()),
                ids: vec!["1001".into(), "1002".into()],
                evict: true,
            })
        );
        assert_eq!(
            parse_queue_status_entry(&data, 511, 1),
            Some(WsQueueStatusEntry {
                last_id: Some("555".into()),
                ids: vec!["2001".into(), "2002".into()],
                evict: true,
            })
        );
        // Multiple 610_* keys without exact match must not guess ambiguously
        assert_eq!(parse_queue_status_entry(&data, 610, 2), None);
        assert_eq!(
            parse_queue_status_entry(&data, 610, 1),
            Some(WsQueueStatusEntry {
                last_id: Some("222".into()),
                ids: Vec::new(),
                evict: false,
            })
        );

        let all = parse_all_queue_status_entries(&data, &[501, 510, 511]);
        assert_eq!(all.len(), 2);
        assert!(all.iter().any(|(c, s, e)| *c == 510 && *s == 1 && e.evict));
        assert!(all.iter().any(|(c, s, e)| *c == 511 && *s == 0 && e.last_id.as_deref() == Some("555")));

        assert_eq!(
            pick_newer_numeric_cursor(Some("99".into()), Some("100".into())),
            Some("100".into())
        );
        assert_eq!(
            pick_newer_numeric_cursor(Some(" 0 ".into()), Some("15".into())),
            Some("15".into())
        );
        assert_eq!(
            pick_newer_numeric_cursor(Some("0".into()), Some("".into())),
            None
        );
        assert_eq!(
            pick_newer_numeric_cursor(Some("act-9".into()), Some("act-10".into())),
            Some("act-10".into())
        );
    }

    #[test]
    fn old_messages_510_merges_page_msgs_queue_status_and_501_emits_queue_status() {
        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec!["wss://ws1-msg.chat.zalo.me".into()],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let callbacks: UploadCallbacksMap = Arc::new(Mutex::new(HashMap::new()));
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let mut cipher_key = None;
        let mut ping_active = false;
        let mut dup = false;
        let mut retries = HashMap::new();

        let frame_510 = make_frame(
            1,
            510,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "hasMore": 1,
                        "lastActionId": "0",
                        "lastId": "900",
                        "resetLastActionId": 12345,
                        "queueStatus": {
                            "510_1": {
                                "lastId": 1200,
                                "ids": ["q1", 2, "0"],
                                "evict": 1
                            }
                        },
                        "msgs": [
                            {
                                "msgId": "301",
                                "cliMsgId": "301",
                                "msgType": "webchat",
                                "uidFrom": "20002",
                                "idTo": "0",
                                "ts": 1700000100,
                                "content": "Direct offline msg"
                            }
                        ],
                        "pageMsgs": [
                            {
                                "msgId": "302",
                                "cliMsgId": "302",
                                "msgType": "webchat",
                                "uidFrom": "88001",
                                "idTo": "0",
                                "ts": 1700000101,
                                "content": "OA msg 1"
                            },
                            {
                                "msgId": "303",
                                "cliMsgId": "303",
                                "msgType": "webchat",
                                "uidFrom": "88001",
                                "idTo": "0",
                                "ts": 1700000102,
                                "content": "OA msg 2"
                            },
                            {
                                "msgId": "304",
                                "cliMsgId": "304",
                                "msgType": "webchat",
                                "uidFrom": "88002",
                                "idTo": "0",
                                "ts": 1700000103,
                                "content": "OA msg 3"
                            }
                        ]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame(
            &frame_510,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        match ev_rx.try_recv().unwrap() {
            WsEvent::OldMessagesPage {
                thread_type,
                cmd,
                sub_cmd,
                error_code,
                messages,
                more,
                last_action_id,
                queue_last_id,
                reset_last_action_id,
                queue_ids,
                evict,
                oa_thread_ids,
                clear_unreads,
                ..
            } => {
                assert_eq!(thread_type, ThreadType::User);
                assert_eq!((cmd, sub_cmd), (510, 1));
                assert_eq!(error_code, 0);
                assert!(more);
                assert_eq!(last_action_id.as_deref(), Some("900"));
                assert_eq!(queue_last_id.as_deref(), Some("1200"));
                assert_eq!(reset_last_action_id.as_deref(), Some("12345"));
                assert_eq!(queue_ids, vec!["q1", "2"]);
                assert!(evict);
                assert_eq!(oa_thread_ids, vec!["88001", "88002"]);
                assert_eq!(messages.len(), 4);
                assert!(clear_unreads.is_empty());
            }
            other => panic!("unexpected event: {other:?}"),
        }

        let frame_501 = make_frame(
            1,
            501,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "pageMsgs": [
                            {
                                "msgId": "401",
                                "cliMsgId": "401",
                                "msgType": "webchat",
                                "uidFrom": "88003",
                                "idTo": "0",
                                "ts": 1700000200,
                                "content": "Realtime OA push"
                            }
                        ],
                        "queueStatus": {
                            "510_1": { "lastId": 1205, "ids": ["401"], "evict": 1 },
                            "610_1": { "lastId": 777 }
                        }
                    }
                }).to_string()
            }),
        );
        handle_binary_frame(
            &frame_501,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::Message(m) if m.msg_id == "401"));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::QueueStatusUpdated {
                cmd: 510,
                sub_cmd: 1,
                last_id: Some(ref lid),
                ref ids,
                evict: true,
            } if lid == "1205" && ids == &vec!["401".to_string()]
        ));
        assert!(ev_rx.try_recv().is_err());
    }

    #[test]
    fn request_offline_queue_with_pre_ids_caps_unique_and_encodes_first_and_last_id() {
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
        let (stop_tx, _stop_rx) = watch::channel(false);
        let handle = WsHandle {
            cmd_tx,
            stop_tx: Arc::new(stop_tx),
            req_seq: Arc::new(AtomicU64::new(1)),
            req_waiters: Arc::new(Mutex::new(HashMap::new())),
        };

        let pre_ids: Vec<String> = vec![
            "".into(),
            " 0 ".into(),
            "id1".into(),
            " id1 ".into(),
            "id2".into(),
            "id3".into(),
            "id4".into(),
            "id5".into(),
            "id6".into(),
            "id7".into(),
            "id8".into(),
            "id9".into(),
            "id10".into(),
            "id11".into(),
        ];
        handle
            .request_offline_queue_with_pre_ids(510, 1, true, Some(" 998877 "), &pre_ids)
            .unwrap();
        let data_510 = match cmd_rx.try_recv().unwrap() {
            OutgoingCommand::SendFrame { cmd, sub_cmd, data, .. } => {
                assert_eq!((cmd, sub_cmd), (510, 1));
                data
            }
            OutgoingCommand::Stop => panic!("expected SendFrame"),
        };
        assert_eq!(data_510["first"], true);
        assert_eq!(data_510["lastId"], "998877");
        assert_eq!(
            data_510["preIds"],
            serde_json::json!(["id1", "id2", "id3", "id4", "id5", "id6", "id7", "id8", "id9", "id10"])
        );

        handle
            .request_offline_queue_with_pre_ids(518, 0, true, Some("0"), &pre_ids)
            .unwrap();
        let data_518 = match cmd_rx.try_recv().unwrap() {
            OutgoingCommand::SendFrame { cmd, sub_cmd, data, .. } => {
                assert_eq!((cmd, sub_cmd), (518, 0));
                data
            }
            OutgoingCommand::Stop => panic!("expected SendFrame"),
        };
        assert_eq!(data_518["lastId"], serde_json::json!(1));
        assert_eq!(data_518["preIds"], serde_json::json!([]));

        handle.request_old_messages(ThreadType::User, Some("555")).unwrap();
        let data_old = match cmd_rx.try_recv().unwrap() {
            OutgoingCommand::SendFrame { cmd, sub_cmd, data, .. } => {
                assert_eq!((cmd, sub_cmd), (510, 1));
                data
            }
            OutgoingCommand::Stop => panic!("expected SendFrame"),
        };
        assert_eq!(data_old["first"], true);
        assert_eq!(data_old["lastId"], "555");

        handle.request_old_reactions(ThreadType::Group, Some("666")).unwrap();
        let data_react = match cmd_rx.try_recv().unwrap() {
            OutgoingCommand::SendFrame { cmd, sub_cmd, data, .. } => {
                assert_eq!((cmd, sub_cmd), (611, 1));
                data
            }
            OutgoingCommand::Stop => panic!("expected SendFrame"),
        };
        assert_eq!(data_react["first"], true);
        assert_eq!(data_react["lastId"], "666");
    }

    #[test]
    fn extract_handshake_queue_cmds_empty_returns_none_and_e2ee_trailing_empty_page_emits() {
        let empty_handshake = serde_json::json!({
            "encrypt": 0,
            "data": serde_json::json!({
                "data": {
                    "qCmds": [],
                    "ctrl_qCmds": []
                }
            }).to_string()
        });
        assert_eq!(extract_handshake_queue_cmds(&empty_handshake, "unused"), None);

        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec!["wss://ws1-msg.chat.zalo.me".into()],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let callbacks: UploadCallbacksMap = Arc::new(Mutex::new(HashMap::new()));
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let mut cipher_key = None;
        let mut ping_active = false;
        let mut dup = false;
        let mut retries = HashMap::new();

        let trailing_515 = make_frame(
            1,
            515,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "more": false,
                        "lastActionId": "445566",
                        "msgs": []
                    }
                }).to_string()
            }),
        );
        handle_binary_frame(
            &trailing_515,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::E2eeMessages {
                cmd: 515,
                sub_cmd: 1,
                is_group: false,
                ref items,
                more: false,
                last_action_id: Some(ref lid),
            } if items.is_empty() && lid == "445566"
        ));

        let zero_cursor_515 = make_frame(
            1,
            515,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "more": false,
                        "lastActionId": "0",
                        "msgs": []
                    }
                }).to_string()
            }),
        );
        handle_binary_frame(
            &zero_cursor_515,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        assert!(ev_rx.try_recv().is_err());

        let trailing_518 = make_frame(
            1,
            518,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "more": false,
                        "lastId": "778899",
                        "delivereds": []
                    }
                }).to_string()
            }),
        );
        handle_binary_frame(
            &trailing_518,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::E2eeDeliveryAcks {
                cmd: 518,
                sub_cmd: 1,
                is_group: false,
                ref items,
                more: false,
                last_action_id: Some(ref lid),
            } if items.is_empty() && lid == "778899"
        ));
    }

    #[test]
    fn old_messages_510_separates_page_cursor_error_code_and_clear_unreads() {
        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec!["wss://ws1-msg.chat.zalo.me".into()],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let callbacks: UploadCallbacksMap = Arc::new(Mutex::new(HashMap::new()));
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let mut cipher_key = None;
        let mut ping_active = false;
        let mut dup = false;
        let mut retries = HashMap::new();

        let frame_cursors = make_frame(
            1,
            510,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "error_code": 0,
                    "data": {
                        "more": true,
                        "lastActionId": "8570000000100",
                        "queueStatus": {
                            "510_1": {
                                "lastId": "8570000000900",
                                "ids": []
                            }
                        },
                        "msgs": []
                    }
                }).to_string()
            }),
        );
        handle_binary_frame(
            &frame_cursors,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        match ev_rx.try_recv().unwrap() {
            WsEvent::OldMessagesPage {
                error_code,
                more,
                last_action_id,
                queue_last_id,
                ..
            } => {
                assert_eq!(error_code, 0);
                assert!(more);
                assert_eq!(last_action_id.as_deref(), Some("8570000000100"));
                assert_eq!(queue_last_id.as_deref(), Some("8570000000900"));
            }
            other => panic!("unexpected event: {other:?}"),
        }

        let frame_error_int = make_frame(
            1,
            510,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "error_code": 1024,
                    "data": {
                        "more": false,
                        "msgs": []
                    }
                }).to_string()
            }),
        );
        handle_binary_frame(
            &frame_error_int,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::OldMessagesPage { error_code: 1024, .. }
        ));

        let frame_error_str = make_frame(
            1,
            510,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "error_code": " -77 ",
                    "data": {
                        "more": false,
                        "msgs": []
                    }
                }).to_string()
            }),
        );
        handle_binary_frame(
            &frame_error_str,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::OldMessagesPage { error_code: -77, .. }
        ));

        let frame_clear_510 = make_frame(
            1,
            510,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "more": false,
                        "msgs": [],
                        "clearUnreads": [
                            { "idTo": "20002", "lastMsgId": "501", "isGroup": 0 },
                            { "uid": 20003, "lastMsgId": 502, "isGroup": true },
                            { "idTo": "20004", "lastMsgId": "503" },
                            { "idTo": "", "lastMsgId": "504", "isGroup": 0 },
                            { "idTo": "20005", "lastMsgId": "0", "isGroup": 0 },
                            { "idTo": "20006", "lastMsgId": 0 },
                            null
                        ]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame(
            &frame_clear_510,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        match ev_rx.try_recv().unwrap() {
            WsEvent::OldMessagesPage {
                cmd,
                clear_unreads,
                ..
            } => {
                assert_eq!(cmd, 510);
                assert_eq!(
                    clear_unreads,
                    vec![
                        ("20002".to_string(), 0, "501".to_string()),
                        ("20003".to_string(), 1, "502".to_string()),
                        ("20004".to_string(), 0, "503".to_string()),
                    ]
                );
            }
            other => panic!("unexpected event: {other:?}"),
        }

        let frame_clear_511 = make_frame(
            1,
            511,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "more": false,
                        "groupMsgs": [],
                        "clearUnreads": [
                            { "idTo": "90001", "lastMsgId": "601" },
                            { "uid": "90002", "lastMsgId": "602", "isGroup": 0 }
                        ]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame(
            &frame_clear_511,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        match ev_rx.try_recv().unwrap() {
            WsEvent::OldMessagesPage {
                cmd,
                clear_unreads,
                ..
            } => {
                assert_eq!(cmd, 511);
                assert_eq!(
                    clear_unreads,
                    vec![
                        ("90001".to_string(), 1, "601".to_string()),
                        ("90002".to_string(), 0, "602".to_string()),
                    ]
                );
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn handshake_parses_bk_cmds_and_skips_empty_entries() {
        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec!["wss://ws1-msg.chat.zalo.me".into()],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let callbacks: UploadCallbacksMap = Arc::new(Mutex::new(HashMap::new()));
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let mut cipher_key = None;
        let mut ping_active = false;
        let mut dup = false;
        let mut retries = HashMap::new();

        let frame = make_frame(
            1,
            1,
            1,
            &serde_json::json!({
                "key": "ABEiM0RVZneImaq7zN3u/w==",
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "qCmds": [{ "cmd": 510, "subCmd": 1 }],
                        "ctrl_qCmds": [],
                        "bk_cmds": {
                            " 510_1 ": " 710_1 ",
                            "511_1": "711_1",
                            "": "710_0",
                            "512_0": "   ",
                            "513_0": 713
                        }
                    }
                }).to_string()
            }),
        );
        handle_binary_frame(
            &frame,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::Connected));
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::CipherKey(_)));
        match ev_rx.try_recv().unwrap() {
            WsEvent::QueueCommands {
                q_cmds,
                ctrl_q_cmds,
                bk_cmds,
            } => {
                assert_eq!(q_cmds, vec![WsQueueCmd { cmd: 510, sub_cmd: 1 }]);
                assert!(ctrl_q_cmds.is_empty());
                assert_eq!(bk_cmds.len(), 2);
                assert_eq!(bk_cmds.get("510_1").map(String::as_str), Some("710_1"));
                assert_eq!(bk_cmds.get("511_1").map(String::as_str), Some("711_1"));
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn send_get_msg_and_send_verify_msg_encode_wire_frames() {
        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
        let (stop_tx, _stop_rx) = watch::channel(false);
        let handle = WsHandle {
            cmd_tx,
            stop_tx: Arc::new(stop_tx),
            req_seq: Arc::new(AtomicU64::new(1)),
            req_waiters: Arc::new(Mutex::new(HashMap::new())),
        };

        let queue_id = serde_json::json!({ "cmd": 510, "subCmd": 1 });
        handle.send_get_msg(&queue_id, &[], Some("100")).unwrap();
        assert!(cmd_rx.try_recv().is_err());

        let ids = vec![WsHasMessageId {
            action_id: " 111 ".into(),
            msg_id: " 222 ".into(),
        }];
        handle.send_get_msg(&queue_id, &ids, Some("0")).unwrap();
        match cmd_rx.try_recv().unwrap() {
            OutgoingCommand::SendFrame {
                version,
                cmd,
                sub_cmd,
                data,
                require_req_id,
            } => {
                assert_eq!((version, cmd, sub_cmd), (1, 570, 0));
                assert!(require_req_id);
                assert_eq!(data["queueId"], queue_id);
                assert_eq!(data["lastId"], "1");
                assert_eq!(
                    data["ids"],
                    serde_json::json!([{ "actionId": "111", "msgId": "222" }])
                );
            }
            OutgoingCommand::Stop => panic!("expected SendFrame"),
        }

        handle.send_get_msg(&queue_id, &ids, Some(" 999 ")).unwrap();
        match cmd_rx.try_recv().unwrap() {
            OutgoingCommand::SendFrame { data, .. } => {
                assert_eq!(data["lastId"], "999");
            }
            OutgoingCommand::Stop => panic!("expected SendFrame"),
        }

        handle.send_verify_msg("510_1", &[], 0).unwrap();
        assert!(cmd_rx.try_recv().is_err());

        handle
            .send_verify_msg(" 510_1 ", &[" a1 ".into(), "".into(), "a2".into()], 2)
            .unwrap();
        match cmd_rx.try_recv().unwrap() {
            OutgoingCommand::SendFrame {
                version,
                cmd,
                sub_cmd,
                data,
                require_req_id,
            } => {
                assert_eq!((version, cmd, sub_cmd), (1, 532, 0));
                assert!(require_req_id);
                assert_eq!(data["nretry"], 2);
                assert_eq!(data["queueName"], "510_1");
                assert_eq!(
                    data["ids"],
                    serde_json::json!([{ "actionId": "a1" }, { "actionId": "a2" }])
                );
            }
            OutgoingCommand::Stop => panic!("expected SendFrame"),
        }
    }

    #[test]
    fn realtime_sub1_receipts_and_unreads_emit_queue_status_710_711() {
        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec!["wss://ws1-msg.chat.zalo.me".into()],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let callbacks: UploadCallbacksMap = Arc::new(Mutex::new(HashMap::new()));
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let mut cipher_key = None;
        let mut ping_active = false;
        let mut dup = false;
        let mut retries = HashMap::new();

        let frames = [
            make_frame(
                1,
                501,
                1,
                &serde_json::json!({
                    "encrypt": 0,
                    "data": serde_json::json!({
                        "data": {
                            "msgs": [{
                                "msgId": "11",
                                "cliMsgId": "11",
                                "msgType": "webchat",
                                "uidFrom": "20002",
                                "idTo": "0",
                                "ts": 1700000001,
                                "content": "sub1 dm"
                            }],
                            "queueStatus": { "710_1": { "lastId": "7101" } }
                        }
                    }).to_string()
                }),
            ),
            make_frame(
                1,
                521,
                1,
                &serde_json::json!({
                    "encrypt": 0,
                    "data": serde_json::json!({
                        "data": {
                            "groupMsgs": [{
                                "msgId": "12",
                                "cliMsgId": "12",
                                "msgType": "webchat",
                                "uidFrom": "30003",
                                "idTo": "90001",
                                "ts": 1700000002,
                                "content": "sub1 grp"
                            }],
                            "queueStatus": { "711_1": { "lastId": "7111" } }
                        }
                    }).to_string()
                }),
            ),
            make_frame(
                1,
                502,
                1,
                &serde_json::json!({
                    "encrypt": 0,
                    "data": serde_json::json!({
                        "data": {
                            "delivereds": [{ "msgId": "11", "deliveredUids": ["20002"] }],
                            "queueStatus": { "510_1": { "lastId": "5102" } }
                        }
                    }).to_string()
                }),
            ),
            make_frame(
                1,
                522,
                1,
                &serde_json::json!({
                    "encrypt": 0,
                    "data": serde_json::json!({
                        "data": {
                            "groupSeens": [{ "msgId": "12", "groupId": "90001", "seenUids": ["30003"] }],
                            "queueStatus": { "511_1": { "lastId": "5112" } }
                        }
                    }).to_string()
                }),
            ),
            make_frame(
                1,
                504,
                0,
                &serde_json::json!({
                    "encrypt": 0,
                    "data": serde_json::json!({
                        "data": {
                            "clearUnreads": ["20002"],
                            "queueStatus": { "501_0": { "lastId": "5041" } }
                        }
                    }).to_string()
                }),
            ),
            make_frame(
                1,
                524,
                0,
                &serde_json::json!({
                    "encrypt": 0,
                    "data": serde_json::json!({
                        "data": {
                            "grids": ["90001"],
                            "queueStatus": { "521_0": { "lastId": "5241" } }
                        }
                    }).to_string()
                }),
            ),
        ];

        for frame in &frames {
            handle_binary_frame(
                frame,
                &cfg,
                &mut cipher_key,
                &mut ping_active,
                &callbacks,
                &ev_tx,
                &mut dup,
                &mut retries,
            )
            .unwrap();
        }

        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::Message(m) if m.msg_id == "11"));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::QueueStatusUpdated { cmd: 710, sub_cmd: 1, last_id: Some(ref id), .. } if id == "7101"
        ));
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::Message(m) if m.msg_id == "12"));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::QueueStatusUpdated { cmd: 711, sub_cmd: 1, last_id: Some(ref id), .. } if id == "7111"
        ));
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::DeliveredMessages(_)));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::QueueStatusUpdated { cmd: 510, sub_cmd: 1, last_id: Some(ref id), .. } if id == "5102"
        ));
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::SeenMessages(_)));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::QueueStatusUpdated { cmd: 511, sub_cmd: 1, last_id: Some(ref id), .. } if id == "5112"
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::UnreadsCleared { thread_type: ThreadType::User, .. })
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::QueueStatusUpdated { cmd: 501, sub_cmd: 0, last_id: Some(ref id), .. } if id == "5041"
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::UnreadsCleared { thread_type: ThreadType::Group, .. })
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::QueueStatusUpdated { cmd: 521, sub_cmd: 0, last_id: Some(ref id), .. } if id == "5241"
        ));
        assert!(ev_rx.try_recv().is_err());
    }

    #[test]
    fn backup_offline_710_711_mixed_arrays_zero_reset_and_533_570_534_532() {
        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec!["wss://ws1-msg.chat.zalo.me".into()],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let callbacks: UploadCallbacksMap = Arc::new(Mutex::new(HashMap::new()));
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let mut cipher_key = None;
        let mut ping_active = false;
        let mut dup = false;
        let mut retries = HashMap::new();

        let frame_711 = make_frame(
            1,
            711,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "more": true,
                        "lastActionId": "444",
                        "resetLastActionId": "0",
                        "msgs": [{
                            "msgId": "21",
                            "cliMsgId": "21",
                            "msgType": "webchat",
                            "uidFrom": "20002",
                            "idTo": "0",
                            "ts": 1700000010,
                            "content": "Mixed dm"
                        }],
                        "pageMsgs": [{
                            "msgId": "22",
                            "cliMsgId": "22",
                            "msgType": "webchat",
                            "uidFrom": "88001",
                            "idTo": "0",
                            "ts": 1700000011,
                            "content": "Mixed oa"
                        }],
                        "groupMsgs": [{
                            "msgId": "23",
                            "cliMsgId": "23",
                            "msgType": "webchat",
                            "uidFrom": "30003",
                            "idTo": "90001",
                            "ts": 1700000012,
                            "content": "Mixed grp"
                        }],
                        "clearUnreads": [{ "idTo": "90001", "lastMsgId": "23" }]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame(
            &frame_711,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        match ev_rx.try_recv().unwrap() {
            WsEvent::OldMessagesPage {
                thread_type,
                cmd,
                sub_cmd,
                messages,
                last_action_id,
                queue_last_id,
                reset_last_action_id,
                oa_thread_ids,
                clear_unreads,
                ..
            } => {
                assert_eq!(thread_type, ThreadType::Group);
                assert_eq!((cmd, sub_cmd), (711, 1));
                assert_eq!(messages.len(), 3);
                assert_eq!(messages[0].thread_type, ThreadType::User);
                assert_eq!(messages[1].thread_type, ThreadType::User);
                assert_eq!(messages[2].thread_type, ThreadType::Group);
                assert_eq!(oa_thread_ids, vec!["88001"]);
                assert_eq!(last_action_id.as_deref(), Some("444"));
                assert_eq!(queue_last_id, None);
                assert_eq!(reset_last_action_id.as_deref(), Some("0"));
                assert_eq!(clear_unreads, vec![("90001".to_string(), 1, "23".to_string())]);
            }
            other => panic!("unexpected event: {other:?}"),
        }

        let frame_533 = make_frame(
            1,
            533,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "queueId": { "cmd": 511, "subCmd": 0 },
                        "ids": [
                            { "actionId": 801, "msgId": "901" },
                            { "actionId": "", "msgId": "" },
                            { "actionId": "802", "msgId": 902 }
                        ]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame(
            &frame_533,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        match ev_rx.try_recv().unwrap() {
            WsEvent::HasMessages {
                queue_id,
                cmd,
                sub_cmd,
                ids,
            } => {
                assert_eq!(queue_id, serde_json::json!({ "cmd": 511, "subCmd": 0 }));
                assert_eq!((cmd, sub_cmd), (511, 0));
                assert_eq!(
                    ids,
                    vec![
                        WsHasMessageId { action_id: "801".into(), msg_id: "901".into() },
                        WsHasMessageId { action_id: "802".into(), msg_id: "902".into() },
                    ]
                );
            }
            other => panic!("unexpected event: {other:?}"),
        }

        let frame_570 = make_frame(
            1,
            570,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "msgs": [{
                            "msgId": "901",
                            "cliMsgId": "901",
                            "msgType": "webchat",
                            "uidFrom": "20002",
                            "idTo": "0",
                            "ts": 1700000020,
                            "content": "Missed user msg"
                        }],
                        "groupMsgs": [{
                            "msgId": "902",
                            "cliMsgId": "902",
                            "msgType": "webchat",
                            "uidFrom": "30003",
                            "idTo": "90001",
                            "ts": 1700000021,
                            "content": "Missed grp msg"
                        }],
                        "clearUnreads": [
                            { "idTo": "20002", "lastMsgId": "901", "isGroup": 0 },
                            { "idTo": "90001", "lastMsgId": "902", "isGroup": 1 },
                            { "idTo": "20009", "lastMsgId": "0", "isGroup": 0 }
                        ],
                        "delivereds": [{ "msgId": "901", "deliveredUids": ["20002"] }],
                        "seens": [{ "msgId": "902", "groupId": "90001", "seenUids": ["30003"] }],
                        "queueStatus": { "710_1": { "lastId": "8801" } }
                    }
                }).to_string()
            }),
        );
        handle_binary_frame(
            &frame_570,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::Message(m) if m.msg_id == "901"));
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::Message(m) if m.msg_id == "902"));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::UnreadsCleared {
                thread_type: ThreadType::User,
                thread_ids,
            }) if thread_ids == vec!["20002"]
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::ControlSync(ControlSyncEvent::UnreadsCleared {
                thread_type: ThreadType::Group,
                thread_ids,
            }) if thread_ids == vec!["90001"]
        ));
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::DeliveredMessages(_)));
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::SeenMessages(_)));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::QueueStatusUpdated { cmd: 710, sub_cmd: 1, last_id: Some(ref id), .. } if id == "8801"
        ));

        let frame_534 = make_frame(
            1,
            534,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "pageMsgs": [{
                            "msgId": "903",
                            "cliMsgId": "903",
                            "msgType": "webchat",
                            "uidFrom": "88001",
                            "idTo": "0",
                            "ts": 1700000022,
                            "content": "Pushed missed OA"
                        }]
                    }
                }).to_string()
            }),
        );
        handle_binary_frame(
            &frame_534,
            &cfg,
            &mut cipher_key,
            &mut ping_active,
            &callbacks,
            &ev_tx,
            &mut dup,
            &mut retries,
        )
        .unwrap();
        assert!(matches!(ev_rx.try_recv().unwrap(), WsEvent::Message(m) if m.msg_id == "903"));

        for err_val in [0i64, 1, -1] {
            let frame_532 = make_frame(
                1,
                532,
                0,
                &serde_json::json!({
                    "encrypt": 0,
                    "data": serde_json::json!({ "error": err_val }).to_string()
                }),
            );
            handle_binary_frame(
                &frame_532,
                &cfg,
                &mut cipher_key,
                &mut ping_active,
                &callbacks,
                &ev_tx,
                &mut dup,
                &mut retries,
            )
            .unwrap();
        }
        assert!(ev_rx.try_recv().is_err());
    }

    #[test]
    fn e2ee_handlers_extract_queue_status_cursors() {
        let cfg = WsConfig {
            uid: "10001".into(),
            urls: vec!["wss://ws1-msg.chat.zalo.me".into()],
            socket_settings: SocketSettings::default(),
            self_listen: false,
            retry_on_close: false,
        };
        let callbacks: UploadCallbacksMap = Arc::new(Mutex::new(HashMap::new()));
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
        let mut cipher_key = None;
        let mut ping_active = false;
        let mut dup = false;
        let mut retries = HashMap::new();

        let frame_515 = make_frame(
            1,
            515,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "more": false,
                        "lastActionId": "100",
                        "queueStatus": { "515_1": { "lastId": "550" } },
                        "msgs": []
                    }
                }).to_string()
            }),
        );
        let frame_558 = make_frame(
            1,
            558,
            0,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "more": true,
                        "queueStatus": { "558_0": { "lastId": "660" } },
                        "delivereds": []
                    }
                }).to_string()
            }),
        );
        let frame_516 = make_frame(
            1,
            516,
            1,
            &serde_json::json!({
                "encrypt": 0,
                "data": serde_json::json!({
                    "data": {
                        "more": false,
                        "queueStatus": { "516_1": { "lastId": "770" } },
                        "eesession": []
                    }
                }).to_string()
            }),
        );

        for frame in [&frame_515, &frame_558, &frame_516] {
            handle_binary_frame(
                frame,
                &cfg,
                &mut cipher_key,
                &mut ping_active,
                &callbacks,
                &ev_tx,
                &mut dup,
                &mut retries,
            )
            .unwrap();
        }

        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::E2eeMessages { cmd: 515, last_action_id: Some(ref id), .. } if id == "550"
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::E2eeDeliveryAcks { cmd: 558, last_action_id: Some(ref id), .. } if id == "660"
        ));
        assert!(matches!(
            ev_rx.try_recv().unwrap(),
            WsEvent::E2eeControlSessions { cmd: 516, last_action_id: Some(ref id), .. } if id == "770"
        ));
        assert!(ev_rx.try_recv().is_err());
    }

    #[test]
    fn pick_queue_cursor_prefers_page_cursor_when_more_is_true() {
        let data = serde_json::json!({
            "more": true,
            "lastActionId": "100",
            "queueStatus": { "515_1": { "lastId": "550" } }
        });
        assert_eq!(
            pick_queue_cursor(&data, Some("550".into()), true),
            Some("100".into())
        );
        assert_eq!(
            pick_queue_cursor(&data, Some("550".into()), false),
            Some("550".into())
        );

        let fallback_last_id = serde_json::json!({
            "more": true,
            "lastActionId": "0",
            "lastId": "220"
        });
        assert_eq!(
            pick_queue_cursor(&fallback_last_id, Some("550".into()), true),
            Some("220".into())
        );

        let fallback_qs = serde_json::json!({ "more": true });
        assert_eq!(
            pick_queue_cursor(&fallback_qs, Some("550".into()), true),
            Some("550".into())
        );
    }
}
