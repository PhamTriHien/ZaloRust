use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use chrono::Utc;
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use zalo_proto::client::ZaloClient;
use zalo_proto::models::{AvatarSize, ControlSyncEvent, ThreadType, User};
use zalo_proto::signal::{EcKeyPair, generate_random_key_pair};
use zalo_proto::sync2::{
    SYNC2_BATCH_MESSAGE, SYNC2_BATCH_METADATA_EMBEDDED, SYNC2_DELETE_REASON_ERROR,
    SYNC2_DELETE_REASON_SYNC_SUCCESS, SYNC2_DELETE_REASON_USER_CANCEL, SYNC2_DEVICE_MOBILE,
    SYNC2_MAX_DECOMPRESSED_BYTES, SYNC2_SYNC_FULL, Sync2Attach,
    Sync2Conversation, Sync2Message, Sync2Query, Sync2Quote, Sync2Session, Sync2TransferStatus,
    build_sync2_request_payload, decode_conversation_chunk, decode_message_chunk,
    decompress_zstd, decrypt_message_chunk, decrypt_metadata_chunk, generate_sync2_id,
    split_sync2_batch_frames, sync2_keypair_from_priv32_b64, sync2_keypair_to_priv32_b64,
    sync2_msg_type_to_str,
};
use zalo_proto::version::desktop_computer_name;
use zalo_proto::ws::WsHandle;
use zalo_store::{
    DbConversation, DbMessage, DbQuote, DbUser, ZaloDb, delivery_state, thread_type,
};

use crate::state::{AppEvent, MobileSyncPhase, MobileSyncProgress, ThreadKey, normalize_epoch_ms};

pub const SYNC2_IDENTITY_KV_KEY: &str = "sync2_identity_key_v1";
pub const SYNC2_LAST_SYNCED_KV_KEY: &str = "sync2_last_synced_at_ms";

const SYNC2_CONVERSATION_BATCH_SIZE: u32 = 2000;
const SYNC2_MESSAGE_BATCH_SIZE: u32 = 2000;
const SYNC2_TOP_CONVERSATIONS_LIMIT: usize = 500;
const SYNC2_PER_THREAD_MSG_LIMIT: u64 = 200;
const SYNC2_SINGLE_THREAD_MSG_LIMIT: u64 = 500;
const SYNC2_SINGLE_THREAD_BACKFILL_THRESHOLD: usize = 150;
const SYNC2_CONVERSATIONS_TO_MAX_SAFE: u64 = 9_007_199_254_740_991;
const SYNC2_MAX_PENDING_BATCHES: usize = 512;
const SYNC2_USER_LOOKUP_CHUNK_SIZE: usize = 50;
const SYNC2_STAGE2_MAX_QUERIES_PER_SESSION: usize = 10;
const SYNC2_MAX_WS_FRAME_BYTES: usize = 1_536;
const SYNC2_HTTP_FALLBACK_MAX_PAYLOAD_BYTES: usize = 4_500;
const SYNC2_INITIAL_WAIT_TIMEOUT: Duration = Duration::from_secs(300);
const SYNC2_BATCH_IDLE_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncStage {
    Conversation,
    Message,
    SingleThread,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSync2Batch {
    pub url: Option<String>,
    pub inline_b64: Option<String>,
    pub batch_type: u8,
    pub is_last: bool,
    pub batch_total: Option<usize>,
    pub batch_index: Option<usize>,
}

struct ActiveSyncSession {
    sync_id: String,
    ek: EcKeyPair,
    ik: EcKeyPair,
    sync_type: u8,
    stage: SyncStage,
    target_thread: Option<ThreadKey>,
    session: Option<Sync2Session>,
    pending_message_batches: Vec<PendingSync2Batch>,
    started_at: Instant,
    last_activity_at: Instant,
    last_synced_at_ms: i64,
    stage_started_ms: i64,
    stage_batches_done: usize,
    stage_batches_total: usize,
    has_received_metadata: bool,
    stage_end_signaled: bool,
    global_to_noise: HashMap<String, String>,
    noise_to_global: HashMap<String, String>,
    group_conv_ids: HashSet<String>,
    group_global_to_local: HashMap<String, String>,
    group_local_to_global: HashMap<String, String>,
    seen_batch_indices: HashSet<usize>,
    completed_batch_indices: HashSet<usize>,
    stage2_pending_chunks: VecDeque<Vec<Sync2Query>>,
    stage2_chunks_done: usize,
    stage2_chunks_total: usize,
    next_ussidx: u32,
}

struct CoordinatorState {
    my_uid: String,
    send2me_id: String,
    generation: u64,
    active: Option<ActiveSyncSession>,
    progress: MobileSyncProgress,
}

struct MobileSyncInner {
    db: ZaloDb,
    client: RwLock<ZaloClient>,
    ws: RwLock<WsHandle>,
    event_tx: mpsc::UnboundedSender<AppEvent>,
    egui_ctx: RwLock<Option<egui::Context>>,
    sticker_meta: RwLock<Option<crate::recent_stickers::StickerMetaMap>>,
    state: Mutex<CoordinatorState>,
    batch_lock: AsyncMutex<()>,
}

/// Coordinates mobile-to-desktop conversation and message history synchronization.
#[derive(Clone)]
pub struct MobileSyncCoordinator {
    inner: Arc<MobileSyncInner>,
}

impl MobileSyncCoordinator {
    /// Creates a coordinator bound to the active account database, HTTP/WS transports, and UI event channel.
    pub fn new(
        db: ZaloDb,
        client: ZaloClient,
        ws: WsHandle,
        event_tx: mpsc::UnboundedSender<AppEvent>,
    ) -> Self {
        let my_uid = client.uid().trim().to_string();
        let send2me_id = client.login_info().send2me_id.trim().to_string();
        let last_synced_at_ms = load_last_synced_at_ms(&db);
        let progress = MobileSyncProgress {
            last_synced_at_ms,
            ..Default::default()
        };
        Self {
            inner: Arc::new(MobileSyncInner {
                db,
                client: RwLock::new(client),
                ws: RwLock::new(ws),
                event_tx,
                egui_ctx: RwLock::new(None),
                sticker_meta: RwLock::new(None),
                state: Mutex::new(CoordinatorState {
                    my_uid,
                    send2me_id,
                    generation: 0,
                    active: None,
                    progress,
                }),
                batch_lock: AsyncMutex::new(()),
            }),
        }
    }

    /// Attaches an `egui::Context` so background sync progress immediately requests UI repaints.
    pub fn set_egui_ctx(&self, ctx: egui::Context) {
        let mut guard = self.inner.egui_ctx.write().unwrap_or_else(|e| e.into_inner());
        *guard = Some(ctx);
    }

    /// Attaches the shared sticker sprite animation metadata map for recent-sticker sync.
    pub fn set_sticker_meta(&self, meta: crate::recent_stickers::StickerMetaMap) {
        let mut guard = self.inner.sticker_meta.write().unwrap_or_else(|e| e.into_inner());
        *guard = Some(meta);
    }

    fn recent_sticker_sync_ctx(&self) -> crate::recent_stickers::RecentStickerSyncCtx {
        let egui_ctx = self
            .inner
            .egui_ctx
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .cloned();
        let sticker_meta = self
            .inner
            .sticker_meta
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .cloned();
        crate::recent_stickers::RecentStickerSyncCtx {
            db: self.inner.db.clone(),
            client: self.client(),
            sticker_meta,
            event_tx: self.inner.event_tx.clone(),
            egui_ctx,
        }
    }

    /// Rebinds transports on WebSocket reconnect or account switch; clears active session only when `my_uid` changes.
    pub fn rebind_transport(&self, client: ZaloClient, ws: WsHandle, my_uid: &str) {
        let next_uid = {
            let trimmed = my_uid.trim();
            if trimmed.is_empty() {
                client.uid().trim().to_string()
            } else {
                trimmed.to_string()
            }
        };
        let next_send2me = client.login_info().send2me_id.trim().to_string();
        {
            let mut guard = self.inner.client.write().unwrap_or_else(|e| e.into_inner());
            *guard = client;
        }
        {
            let mut guard = self.inner.ws.write().unwrap_or_else(|e| e.into_inner());
            *guard = ws;
        }

        let changed_progress = {
            let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let st = &mut *guard;
            let uid_changed = !st.my_uid.is_empty() && st.my_uid != next_uid;
            st.my_uid = next_uid;
            st.send2me_id = next_send2me;
            if uid_changed {
                st.generation = st.generation.wrapping_add(1);
                st.active = None;
                st.progress = MobileSyncProgress {
                    last_synced_at_ms: load_last_synced_at_ms(&self.inner.db),
                    ..Default::default()
                };
                Some(st.progress.clone())
            } else {
                None
            }
        };
        if let Some(progress) = changed_progress {
            self.emit_progress(progress);
        }
    }

    /// Resets any active in-memory session state on logout.
    pub fn reset_for_logout(&self) {
        let progress = {
            let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let st = &mut *guard;
            st.generation = st.generation.wrapping_add(1);
            st.active = None;
            st.progress = MobileSyncProgress::default();
            st.progress.clone()
        };
        self.emit_progress(progress);
    }

    /// Returns a snapshot of the current synchronization progress.
    pub fn current_progress(&self) -> MobileSyncProgress {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .progress
            .clone()
    }

    /// Returns the persisted timestamp (epoch milliseconds) of the last completed full sync.
    pub fn last_synced_at_ms(&self) -> i64 {
        load_last_synced_at_ms(&self.inner.db)
    }

    /// Starts full two-stage mobile synchronization (conversations first, then recent messages for top 500 threads).
    pub async fn start_full_sync(&self) -> Result<()> {
        let client = self.client();
        let ws = self.ws();
        let _ = self.inner.db.cleanup_unresolved_sync2_conversations();
        let ik = load_or_create_identity_key(&self.inner.db)?;
        let ek = generate_random_key_pair();
        let sync_id = generate_sync2_id();
        let last_synced_at_ms = load_last_synced_at_ms(&self.inner.db);
        let now_ms = Utc::now().timestamp_millis();

        let (sync_gen, progress) = {
            let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let st = &mut *guard;
            if st.active.is_some() && st.progress.phase.is_running() {
                return Err(anyhow!("Quá trình đồng bộ tin nhắn từ điện thoại đang chạy."));
            }
            st.generation = st.generation.wrapping_add(1);
            let sync_gen = st.generation;
            let now = Instant::now();
            st.active = Some(ActiveSyncSession {
                sync_id: sync_id.clone(),
                ek: ek.clone(),
                ik: ik.clone(),
                sync_type: SYNC2_SYNC_FULL,
                stage: SyncStage::Conversation,
                target_thread: None,
                session: None,
                pending_message_batches: Vec::new(),
                started_at: now,
                last_activity_at: now,
                last_synced_at_ms,
                stage_started_ms: now_ms,
                stage_batches_done: 0,
                stage_batches_total: 0,
                has_received_metadata: false,
                stage_end_signaled: false,
                global_to_noise: HashMap::new(),
                noise_to_global: HashMap::new(),
                group_conv_ids: HashSet::new(),
                group_global_to_local: HashMap::new(),
                group_local_to_global: HashMap::new(),
                seen_batch_indices: HashSet::new(),
                completed_batch_indices: HashSet::new(),
                stage2_pending_chunks: VecDeque::new(),
                stage2_chunks_done: 0,
                stage2_chunks_total: 0,
                next_ussidx: 1,
            });
            st.progress = MobileSyncProgress {
                phase: MobileSyncPhase::WaitingMobileWakeup,
                sync_id: Some(sync_id.clone()),
                sync_type: i32::from(SYNC2_SYNC_FULL),
                target_thread: None,
                transfer_status: None,
                conversations_done: 0,
                conversations_total: 0,
                messages_downloaded: 0,
                messages_imported: 0,
                batches_done: 0,
                batches_total: 0,
                last_synced_at_ms,
                status_message: "Đang gửi yêu cầu đồng bộ cuộc trò chuyện tới điện thoại..."
                    .to_string(),
                error_message: None,
                can_wake_mobile: true,
            };
            (sync_gen, st.progress.clone())
        };
        self.emit_progress(progress);

        let queries = vec![Sync2Query {
            partition: String::new(),
            from: 0,
            to: SYNC2_CONVERSATIONS_TO_MAX_SAFE,
            limit: i32::MAX as u64,
        }];
        let payload = build_sync2_request_payload(
            &sync_id,
            SYNC2_SYNC_FULL,
            &ek.pub_key,
            &ik.pub_key,
            "",
            &desktop_computer_name(),
            "conversation",
            0,
            &queries,
            SYNC2_CONVERSATION_BATCH_SIZE,
            0,
        );

        tracing::info!(
            sync_id = %sync_id,
            frame_bytes = sync2_ws_frame_len(&payload),
            "Starting full mobile sync stage 1 (conversations)"
        );
        match send_sync_request_with_fallback(&ws, &client, &sync_id, &payload).await {
            Ok(resp) => {
                self.apply_request_ack_response(sync_gen, &sync_id, &resp);
                Ok(())
            }
            Err(err) => {
                tracing::warn!(sync_id = %sync_id, error = %err, "Full mobile sync stage 1 request failed");
                let user_err = sanitize_sync_error(&err);
                self.fail_session_if_current(sync_gen, &sync_id, None, user_err.clone());
                Err(anyhow!(user_err))
            }
        }
    }

    /// Starts on-demand mobile synchronization scoped to a single conversation thread.
    pub async fn start_conversation_sync(&self, thread: ThreadKey) -> Result<()> {
        let clean_tid = thread.thread_id.trim().to_string();
        if clean_tid.is_empty() {
            return Err(anyhow!("Cuộc trò chuyện không hợp lệ để đồng bộ."));
        }
        let target_thread = ThreadKey {
            thread_id: clean_tid.clone(),
            thread_type: thread.thread_type,
        };

        {
            let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.active.is_some() && st.progress.phase.is_running() {
                return Err(anyhow!("Quá trình đồng bộ tin nhắn từ điện thoại đang chạy."));
            }
        }

        let client = self.client();
        let ws = self.ws();
        let ik = load_or_create_identity_key(&self.inner.db)?;
        let ek = generate_random_key_pair();
        let sync_id = generate_sync2_id();
        let last_synced_at_ms = load_last_synced_at_ms(&self.inner.db);
        let now_ms = Utc::now().timestamp_millis();
        let (oldest_local_ts, local_count) = self
            .inner
            .db
            .get_oldest_message_ts_and_count(&clean_tid, target_thread.db_type())
            .unwrap_or((None, 0));
        let to_ts = if local_count >= SYNC2_SINGLE_THREAD_BACKFILL_THRESHOLD
            && let Some(old_ts) = oldest_local_ts
            && old_ts > 1
        {
            (old_ts - 1) as u64
        } else {
            now_ms.max(0) as u64
        };

        let is_group = target_thread.thread_type == ThreadType::Group;
        let mut initial_noise_to_global = HashMap::new();
        let mut initial_global_to_noise = HashMap::new();
        let mut initial_group_ids = HashSet::new();
        let mut initial_group_local_to_global = HashMap::new();
        let mut initial_group_global_to_local = HashMap::new();
        let partition = if is_group {
            let bare_gid = clean_tid.trim_start_matches('g').to_string();
            let map = resolve_group_global_ids(&client, std::slice::from_ref(&bare_gid)).await;
            let group_global_id = map.get(&bare_gid).cloned().unwrap_or_default();
            if group_global_id.trim().is_empty() {
                tracing::warn!(group_id = %bare_gid, "Cannot resolve group globalId for single-thread mobile sync");
                return Err(anyhow!(
                    "Không lấy được thông tin nhóm để đồng bộ từ điện thoại. Vui lòng thử lại."
                ));
            }
            let clean_global = group_global_id.trim().to_string();
            initial_group_ids.insert(bare_gid.clone());
            initial_group_local_to_global.insert(bare_gid.clone(), clean_global.clone());
            initial_group_global_to_local.insert(clean_global.clone(), bare_gid);
            format_sync2_partition(true, &clean_global)
        } else {
            let map = resolve_user_global_ids(&client, std::slice::from_ref(&clean_tid)).await;
            let user_global_id = map
                .get(&clean_tid)
                .cloned()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| clean_tid.clone());
            if let Some(gid) = map.get(&clean_tid) {
                initial_noise_to_global.insert(clean_tid.clone(), gid.clone());
                initial_global_to_noise.insert(gid.clone(), clean_tid.clone());
            }
            format_sync2_partition(false, &user_global_id)
        };

        let (sync_gen, progress) = {
            let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let st = &mut *guard;
            if st.active.is_some() && st.progress.phase.is_running() {
                return Err(anyhow!("Quá trình đồng bộ tin nhắn từ điện thoại đang chạy."));
            }
            st.generation = st.generation.wrapping_add(1);
            let sync_gen = st.generation;
            let now = Instant::now();
            st.active = Some(ActiveSyncSession {
                sync_id: sync_id.clone(),
                ek: ek.clone(),
                ik: ik.clone(),
                sync_type: SYNC2_SYNC_FULL,
                stage: SyncStage::SingleThread,
                target_thread: Some(target_thread.clone()),
                session: None,
                pending_message_batches: Vec::new(),
                started_at: now,
                last_activity_at: now,
                last_synced_at_ms,
                stage_started_ms: now_ms,
                stage_batches_done: 0,
                stage_batches_total: 0,
                has_received_metadata: false,
                stage_end_signaled: false,
                global_to_noise: initial_global_to_noise,
                noise_to_global: initial_noise_to_global,
                group_conv_ids: initial_group_ids,
                group_global_to_local: initial_group_global_to_local,
                group_local_to_global: initial_group_local_to_global,
                seen_batch_indices: HashSet::new(),
                completed_batch_indices: HashSet::new(),
                stage2_pending_chunks: VecDeque::new(),
                stage2_chunks_done: 0,
                stage2_chunks_total: 0,
                next_ussidx: 1,
            });
            st.progress = MobileSyncProgress {
                phase: MobileSyncPhase::SyncingThread,
                sync_id: Some(sync_id.clone()),
                sync_type: i32::from(SYNC2_SYNC_FULL),
                target_thread: Some(target_thread),
                transfer_status: None,
                conversations_done: 0,
                conversations_total: 1,
                messages_downloaded: 0,
                messages_imported: 0,
                batches_done: 0,
                batches_total: 0,
                last_synced_at_ms,
                status_message: "Đang gửi yêu cầu đồng bộ tin nhắn cuộc trò chuyện...".to_string(),
                error_message: None,
                can_wake_mobile: true,
            };
            (sync_gen, st.progress.clone())
        };
        self.emit_progress(progress);

        let queries = vec![Sync2Query {
            partition,
            from: 0,
            to: to_ts,
            limit: SYNC2_SINGLE_THREAD_MSG_LIMIT,
        }];
        let payload = build_sync2_request_payload(
            &sync_id,
            SYNC2_SYNC_FULL,
            &ek.pub_key,
            &ik.pub_key,
            "",
            &desktop_computer_name(),
            "message",
            0,
            &queries,
            SYNC2_MESSAGE_BATCH_SIZE,
            0,
        );

        tracing::info!(
            sync_id = %sync_id,
            thread_id = %clean_tid,
            is_group = is_group,
            from = 0u64,
            to = to_ts,
            limit = SYNC2_SINGLE_THREAD_MSG_LIMIT,
            frame_bytes = sync2_ws_frame_len(&payload),
            "Starting single-thread mobile sync"
        );
        match send_sync_request_with_fallback(&ws, &client, &sync_id, &payload).await {
            Ok(resp) => {
                self.apply_request_ack_response(sync_gen, &sync_id, &resp);
                Ok(())
            }
            Err(err) => {
                tracing::warn!(sync_id = %sync_id, thread_id = %clean_tid, error = %err, "Single-thread mobile sync request failed");
                let user_err = sanitize_sync_error(&err);
                self.fail_session_if_current(sync_gen, &sync_id, None, user_err.clone());
                Err(anyhow!(user_err))
            }
        }
    }

    /// Dispatches a `ControlSyncEvent` received from the WebSocket listener.
    pub async fn handle_control_sync_event(&self, event: &ControlSyncEvent) -> Result<()> {
        if let ControlSyncEvent::MobileSyncStatus {
            act_type,
            act,
            sync_id,
            status,
            payload,
        } = event
        {
            return self
                .handle_control_event(act_type, act, sync_id, *status, payload)
                .await;
        }
        Ok(())
    }

    /// Handles `transfer_after_login`, `transfer_status`, `upload_batch`, and `transfer_error` control payloads.
    pub async fn handle_control_event(
        &self,
        act_type: &str,
        act: &str,
        sync_id: &str,
        status: i32,
        payload: &serde_json::Value,
    ) -> Result<()> {
        let _ = act_type;
        let act_low = act.trim().to_ascii_lowercase();
        let resolved_sync_id = if !sync_id.trim().is_empty() {
            sync_id.trim().to_string()
        } else {
            pick_json_str(payload, &["syncId", "sync_id", "sessionId", "session_id", "id"])
                .unwrap_or_default()
        };

        if act_low == "upload_batch" || act_low == "batch" || act_low == "uploadbatch" {
            let batch_err = pick_json_i64(payload, &["err", "errorCode", "error_code"]).unwrap_or(0);
            let batch_index = pick_json_usize(payload, &["idx", "batchIndex", "batch_index"]);
            let explicit_is_last = pick_json_bool(
                payload,
                &["isLast", "is_last", "isEnd", "is_end", "isFinal", "is_final"],
            );
            let batch_total = pick_json_usize(
                payload,
                &[
                    "totalBatch",
                    "total_batch",
                    "totalBatches",
                    "total_batches",
                    "total",
                    "batchCount",
                    "batch_count",
                ],
            );
            if batch_err != 0 {
                let has_scopes = payload.get("scopes").is_some();
                let is_non_fatal_batch_error = self.is_non_fatal_stage2_batch_error(
                    &resolved_sync_id,
                    batch_err,
                    batch_index,
                    has_scopes,
                );
                if is_non_fatal_batch_error {
                    tracing::warn!(
                        sync_id = %resolved_sync_id,
                        err = batch_err,
                        idx = ?batch_index,
                        is_last = ?explicit_is_last,
                        "Ignoring non-fatal per-batch sync2 error"
                    );
                    return self
                        .record_empty_or_skipped_batch(
                            &resolved_sync_id,
                            batch_index,
                            explicit_is_last.unwrap_or(false),
                            batch_total,
                        )
                        .await;
                }
                tracing::warn!(
                    sync_id = %resolved_sync_id,
                    err = batch_err,
                    "Mobile sync upload_batch reported error"
                );
                return self
                    .handle_transfer_error(&resolved_sync_id, batch_err as i32, payload)
                    .await;
            }
            let batches = extract_upload_batches(payload);
            if batches.is_empty() {
                if batch_index.is_some() || explicit_is_last.is_some() {
                    tracing::info!(
                        sync_id = %resolved_sync_id,
                        idx = ?batch_index,
                        is_last = ?explicit_is_last,
                        "Received empty sync2 upload_batch without media URL"
                    );
                    return self
                        .record_empty_or_skipped_batch(
                            &resolved_sync_id,
                            batch_index,
                            explicit_is_last.unwrap_or(false),
                            batch_total,
                        )
                        .await;
                }
                tracing::warn!(
                    sync_id = %resolved_sync_id,
                    keys = ?payload.as_object().map(|m| m.keys().collect::<Vec<_>>()),
                    "Ignoring upload_batch without URL or inline data"
                );
                return Ok(());
            }
            tracing::info!(
                sync_id = %resolved_sync_id,
                count = batches.len(),
                batch_type = batches[0].batch_type,
                idx = ?batches[0].batch_index,
                is_last = batches[0].is_last,
                "Received mobile sync upload_batch"
            );
            return self.process_upload_batches(&resolved_sync_id, batches).await;
        }

        if act_low == "transfer_error" || act_low == "error" || act_low == "sync_error" {
            return self
                .handle_transfer_error(&resolved_sync_id, status, payload)
                .await;
        }

        if act_low == "transfer_after_login" || act_low == "after_login" {
            return self
                .handle_transfer_after_login(&resolved_sync_id, status, payload)
                .await;
        }

        if act_low == "transfer_status"
            || act_low == "status"
            || act_low == "sync_progress"
            || act_low == "progress"
            || act_low.is_empty()
        {
            return self
                .handle_transfer_status(&resolved_sync_id, status, payload)
                .await;
        }

        if act_low.contains("cancel") || act_low.contains("delete") || act_low.contains("stop") {
            return self
                .handle_transfer_status(
                    &resolved_sync_id,
                    Sync2TransferStatus::UserCancel as i32,
                    payload,
                )
                .await;
        }

        if act_low.contains("done") || act_low.contains("finish") || act_low.contains("complete") {
            let _guard = self.inner.batch_lock.lock().await;
            let matched = {
                let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                st.active
                    .as_ref()
                    .filter(|a| sync_id_matches(&a.sync_id, &resolved_sync_id))
                    .map(|a| (st.generation, a.sync_id.clone(), a.stage))
            };
            if let Some((sync_gen, sid, stage)) = matched {
                return self.finalize_active_stage(sync_gen, &sid, stage).await;
            }
            return Ok(());
        }

        tracing::debug!(act = %act, sync_id = %resolved_sync_id, "Ignoring unrecognized mobile sync control action");
        Ok(())
    }

    /// Sends a mobile wakeup signal for the active sync session.
    pub async fn wake_mobile(&self) -> Result<()> {
        let (sync_gen, sync_id) = {
            let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(active) = st.active.as_ref() else {
                return Err(anyhow!("Không có phiên đồng bộ nào đang chờ thiết bị."));
            };
            if !st.progress.phase.is_running() {
                return Err(anyhow!("Phiên đồng bộ hiện không ở trạng thái chờ."));
            }
            (st.generation, active.sync_id.clone())
        };

        let ws = self.ws();
        ws.request_mobile_wakeup(&sync_id, i32::from(SYNC2_DEVICE_MOBILE))
            .await
            .map_err(|e| anyhow!(sanitize_sync_error(&e.into())))?;

        let progress = {
            let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let st = &mut *guard;
            if st.generation == sync_gen
                && let Some(active) = st.active.as_mut()
                && active.sync_id == sync_id
            {
                active.last_activity_at = Instant::now();
                st.progress.status_message =
                    "Đã gửi tín hiệu đánh thức tới điện thoại. Vui lòng mở ứng dụng Zalo."
                        .to_string();
                Some(st.progress.clone())
            } else {
                None
            }
        };
        if let Some(p) = progress {
            self.emit_progress(p);
        }
        Ok(())
    }

    /// Cancels the active mobile sync session immediately and notifies the server/mobile device.
    pub async fn cancel(&self) -> Result<()> {
        let (cancelled_sync_id, progress) = {
            let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let st = &mut *guard;
            let prev = st.active.take();
            st.generation = st.generation.wrapping_add(1);
            st.progress.phase = MobileSyncPhase::Cancelled;
            st.progress.can_wake_mobile = false;
            st.progress.error_message = None;
            st.progress.status_message = "Đã hủy đồng bộ tin nhắn từ điện thoại.".to_string();
            (prev.map(|a| a.sync_id), st.progress.clone())
        };

        self.emit_progress(progress);

        if let Some(sync_id) = cancelled_sync_id
            && !sync_id.trim().is_empty()
        {
            let ws = self.ws();
            if let Err(err) = ws
                .ack_delete_sync_session(
                    &sync_id,
                    i32::from(SYNC2_DEVICE_MOBILE),
                    i32::from(SYNC2_DELETE_REASON_USER_CANCEL),
                )
                .await
            {
                tracing::debug!(sync_id = %sync_id, error = %err, "ack_delete_sync_session on cancel failed");
            }
        }

        let _ = self.inner.event_tx.send(AppEvent::Toast {
            text: "Đã hủy đồng bộ tin nhắn từ điện thoại.".to_string(),
            is_error: false,
        });
        Ok(())
    }

    /// Checks initial wait (300s) and batch idle (180s) watchdogs, failing expired sessions cleanly.
    pub async fn check_watchdog(&self) {
        self.check_watchdog_with_limits(SYNC2_INITIAL_WAIT_TIMEOUT, SYNC2_BATCH_IDLE_TIMEOUT)
            .await;
    }

    async fn check_watchdog_with_limits(&self, initial_limit: Duration, idle_limit: Duration) {
        let expired = {
            let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let st = &mut *guard;
            let Some(active) = st.active.as_ref() else {
                return;
            };
            if !st.progress.phase.is_running() {
                return;
            }
            let reason = if !active.has_received_metadata && active.stage_batches_done == 0 {
                (active.started_at.elapsed() >= initial_limit).then_some(
                    "Hết thời gian chờ phản hồi từ điện thoại. Vui lòng mở Zalo trên điện thoại và thử lại.",
                )
            } else {
                (active.last_activity_at.elapsed() >= idle_limit).then_some(
                    "Quá trình đồng bộ bị gián đoạn quá lâu. Vui lòng thử lại.",
                )
            };
            let Some(err_msg) = reason else {
                return;
            };
            let sid = active.sync_id.clone();
            st.generation = st.generation.wrapping_add(1);
            st.active = None;
            st.progress.phase = MobileSyncPhase::Failed;
            st.progress.can_wake_mobile = false;
            st.progress.status_message = err_msg.to_string();
            st.progress.error_message = Some(err_msg.to_string());
            Some((sid, st.progress.clone(), err_msg.to_string()))
        };

        if let Some((sync_id, progress, err_msg)) = expired {
            self.emit_progress(progress);
            let _ = self.inner.event_tx.send(AppEvent::Toast {
                text: err_msg,
                is_error: true,
            });
            if !sync_id.trim().is_empty() {
                let ws = self.ws();
                let _ = ws
                    .ack_delete_sync_session(
                        &sync_id,
                        i32::from(SYNC2_DEVICE_MOBILE),
                        i32::from(SYNC2_DELETE_REASON_ERROR),
                    )
                    .await;
            }
        }
    }

    fn client(&self) -> ZaloClient {
        self.inner
            .client
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn ws(&self) -> WsHandle {
        self.inner
            .ws
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn emit_progress(&self, progress: MobileSyncProgress) {
        let _ = self
            .inner
            .event_tx
            .send(AppEvent::MobileSyncProgressUpdated(progress));
        if let Some(ctx) = self
            .inner
            .egui_ctx
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .cloned()
        {
            ctx.request_repaint();
        }
    }

    fn emit_conversations_snapshot(&self) {
        if let Ok(convs) = self.inner.db.list_conversations() {
            let _ = self
                .inner
                .event_tx
                .send(AppEvent::ConversationsUpdated(convs));
        }
    }

    fn apply_request_ack_response(&self, sync_gen: u64, sync_id: &str, resp: &serde_json::Value) {
        let status_code = pick_json_i64(resp, &["transferStatus", "transfer_status", "status"]);
        let progress = {
            let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let st = &mut *guard;
            if st.generation != sync_gen {
                return;
            }
            let Some(active) = st.active.as_mut() else {
                return;
            };
            if active.sync_id != sync_id {
                return;
            }
            active.last_activity_at = Instant::now();
            if let Some(code) = status_code.filter(|&c| c > 0)
                && let Some(parsed) = Sync2TransferStatus::from_code(code)
            {
                st.progress.transfer_status = Some(code);
                match parsed {
                    Sync2TransferStatus::WaitingConfirm => {
                        st.progress.phase = MobileSyncPhase::WaitingMobileConfirm;
                        st.progress.can_wake_mobile = true;
                        st.progress.status_message = transfer_status_copy(parsed).to_string();
                    }
                    Sync2TransferStatus::Confirmed | Sync2TransferStatus::BypassConfirmed => {
                        if matches!(
                            st.progress.phase,
                            MobileSyncPhase::WaitingMobileWakeup
                                | MobileSyncPhase::WaitingMobileConfirm
                        ) {
                            st.progress.phase = MobileSyncPhase::DownloadingMetadata;
                        }
                        st.progress.can_wake_mobile = false;
                        st.progress.status_message = transfer_status_copy(parsed).to_string();
                    }
                    _ => {}
                }
            } else if st.progress.phase == MobileSyncPhase::WaitingMobileWakeup {
                st.progress.status_message =
                    "Đang chờ thiết bị di động phản hồi đồng bộ...".to_string();
            }
            st.progress.clone()
        };
        tracing::info!(sync_id = %sync_id, status = ?status_code, "Mobile sync request acknowledged");
        self.emit_progress(progress);
    }

    fn fail_session_if_current(
        &self,
        sync_gen: u64,
        sync_id: &str,
        transfer_status: Option<i64>,
        err_msg: String,
    ) {
        let progress = {
            let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let st = &mut *guard;
            if st.generation != sync_gen {
                return;
            }
            if st
                .active
                .as_ref()
                .is_some_and(|a| !sync_id.is_empty() && a.sync_id != sync_id)
            {
                return;
            }
            st.generation = st.generation.wrapping_add(1);
            st.active = None;
            st.progress.phase = MobileSyncPhase::Failed;
            if let Some(code) = transfer_status {
                st.progress.transfer_status = Some(code);
            }
            st.progress.can_wake_mobile =
                transfer_status == Some(Sync2TransferStatus::MasterDeviceBusy as i64);
            st.progress.status_message = err_msg.clone();
            st.progress.error_message = Some(err_msg.clone());
            st.progress.clone()
        };
        self.emit_progress(progress);
        let _ = self.inner.event_tx.send(AppEvent::Toast {
            text: err_msg,
            is_error: true,
        });
    }

    async fn handle_transfer_after_login(
        &self,
        sync_id: &str,
        status: i32,
        payload: &serde_json::Value,
    ) -> Result<()> {
        let status_code = pick_json_i64(payload, &["status", "transferStatus", "state"])
            .unwrap_or(i64::from(status));
        if let Some(parsed) = Sync2TransferStatus::from_code(status_code) {
            if matches!(
                parsed,
                Sync2TransferStatus::UserReject
                    | Sync2TransferStatus::UserCancel
                    | Sync2TransferStatus::MasterDeviceBusy
                    | Sync2TransferStatus::MasterDeviceLowStorage
                    | Sync2TransferStatus::MasterDeviceLogout
            ) {
                return self
                    .handle_transfer_status(sync_id, status_code as i32, payload)
                    .await;
            }
            let updated = {
                let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                let st = &mut *guard;
                if let Some(active) = st.active.as_mut()
                    && sync_id_matches(&active.sync_id, sync_id)
                {
                    active.last_activity_at = Instant::now();
                    st.progress.transfer_status = Some(status_code);
                    st.progress.status_message = transfer_status_copy(parsed).to_string();
                    if parsed == Sync2TransferStatus::WaitingConfirm {
                        st.progress.phase = MobileSyncPhase::WaitingMobileConfirm;
                        st.progress.can_wake_mobile = true;
                    }
                    Some(st.progress.clone())
                } else {
                    None
                }
            };
            if let Some(p) = updated {
                self.emit_progress(p);
            }
        }
        let batches = extract_upload_batches(payload);
        if !batches.is_empty() {
            return self.process_upload_batches(sync_id, batches).await;
        }
        Ok(())
    }

    fn is_non_fatal_stage2_batch_error(
        &self,
        sync_id: &str,
        err: i64,
        batch_index: Option<usize>,
        has_scopes: bool,
    ) -> bool {
        (err == 502 || err == 601)
            && (batch_index.is_some() || has_scopes)
            && {
                let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                st.active.as_ref().is_some_and(|active| {
                    sync_id_matches(&active.sync_id, sync_id)
                        && active.stage == SyncStage::Message
                })
            }
    }

    async fn handle_transfer_error(
        &self,
        sync_id: &str,
        status: i32,
        payload: &serde_json::Value,
    ) -> Result<()> {
        let raw_msg = pick_json_str(
            payload,
            &["message", "errorMessage", "error_message", "reason", "msg"],
        );
        let code = pick_json_i64(payload, &["errorCode", "error_code", "err", "status"])
            .unwrap_or(i64::from(status));
        let batch_index = pick_json_usize(payload, &["idx", "batchIndex", "batch_index"]);
        let has_scopes = payload.get("scopes").is_some();
        if self.is_non_fatal_stage2_batch_error(sync_id, code, batch_index, has_scopes) {
            let explicit_is_last = pick_json_bool(
                payload,
                &["isLast", "is_last", "isEnd", "is_end", "isFinal", "is_final"],
            );
            let batch_total = pick_json_usize(
                payload,
                &[
                    "totalBatch",
                    "total_batch",
                    "totalBatches",
                    "total_batches",
                    "total",
                    "batchCount",
                    "batch_count",
                ],
            );
            tracing::warn!(
                sync_id = %sync_id,
                code = code,
                idx = ?batch_index,
                has_scopes,
                is_last = ?explicit_is_last,
                "Ignoring non-fatal per-batch sync2 transfer_error"
            );
            return self
                .record_empty_or_skipped_batch(
                    sync_id,
                    batch_index,
                    explicit_is_last.unwrap_or(false),
                    batch_total,
                )
                .await;
        }
        tracing::warn!(
            sync_id = %sync_id,
            status = status,
            code = code,
            raw_msg = ?raw_msg,
            "Mobile sync transfer_error received"
        );
        let user_msg = match code {
            211 => "Phiên bản Zalo trên điện thoại chưa hỗ trợ đồng bộ. Vui lòng cập nhật ứng dụng Zalo.".to_string(),
            502 => "Không tìm thấy dữ liệu cuộc trò chuyện này trên điện thoại.".to_string(),
            101 | 102 | 201 | 202 => {
                "Không thể giải mã dữ liệu đồng bộ từ điện thoại. Vui lòng thử lại.".to_string()
            }
            701 | 702 => "Tải dữ liệu đồng bộ bị gián đoạn. Vui lòng thử lại.".to_string(),
            _ => match Sync2TransferStatus::from_code(code) {
                Some(
                    s @ (Sync2TransferStatus::UserReject
                    | Sync2TransferStatus::UserCancel
                    | Sync2TransferStatus::MasterDeviceBusy
                    | Sync2TransferStatus::MasterDeviceLowStorage
                    | Sync2TransferStatus::MasterDeviceLogout),
                ) => transfer_status_copy(s).to_string(),
                _ => sanitize_transfer_error_text(raw_msg.as_deref()),
            },
        };

        let matched = {
            let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let st = &mut *guard;
            let Some(active) = st.active.as_ref() else {
                return Ok(());
            };
            if !sync_id_matches(&active.sync_id, sync_id) {
                return Ok(());
            }
            let sid = active.sync_id.clone();
            st.generation = st.generation.wrapping_add(1);
            st.active = None;
            st.progress.phase = MobileSyncPhase::Failed;
            st.progress.can_wake_mobile = false;
            st.progress.status_message = user_msg.clone();
            st.progress.error_message = Some(user_msg.clone());
            Some((sid, st.progress.clone()))
        };

        if let Some((sid, progress)) = matched {
            self.emit_progress(progress);
            let _ = self.inner.event_tx.send(AppEvent::Toast {
                text: user_msg,
                is_error: true,
            });
            let ws = self.ws();
            let _ = ws
                .ack_delete_sync_session(
                    &sid,
                    i32::from(SYNC2_DEVICE_MOBILE),
                    i32::from(SYNC2_DELETE_REASON_ERROR),
                )
                .await;
        }
        Ok(())
    }

    async fn handle_transfer_status(
        &self,
        sync_id: &str,
        status: i32,
        payload: &serde_json::Value,
    ) -> Result<()> {
        let code = pick_json_i64(payload, &["status", "transferStatus", "state"])
            .unwrap_or(i64::from(status));
        let Some(parsed) = Sync2TransferStatus::from_code(code) else {
            return Ok(());
        };

        enum StatusAction {
            Emit(MobileSyncProgress),
            FinalizeStage(u64, String),
            TerminalAck {
                sync_id: String,
                reason: u8,
                progress: MobileSyncProgress,
                toast: Option<(String, bool)>,
            },
        }

        let action = {
            let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let st = &mut *guard;
            let Some(active) = st.active.as_mut() else {
                return Ok(());
            };
            if !sync_id_matches(&active.sync_id, sync_id) {
                return Ok(());
            }
            active.last_activity_at = Instant::now();
            st.progress.transfer_status = Some(code);

            match parsed {
                Sync2TransferStatus::Active => {
                    st.progress.can_wake_mobile = false;
                    if matches!(
                        st.progress.phase,
                        MobileSyncPhase::WaitingMobileWakeup
                            | MobileSyncPhase::WaitingMobileConfirm
                    ) {
                        st.progress.phase = match active.stage {
                            SyncStage::Conversation => MobileSyncPhase::DownloadingMetadata,
                            SyncStage::Message => MobileSyncPhase::DownloadingMessages,
                            SyncStage::SingleThread => MobileSyncPhase::SyncingThread,
                        };
                    }
                    st.progress.status_message = transfer_status_copy(parsed).to_string();
                    StatusAction::Emit(st.progress.clone())
                }
                Sync2TransferStatus::Idle => {
                    let ready_to_finalize = active.has_received_metadata
                        && active.pending_message_batches.is_empty()
                        && (active.stage_end_signaled
                            || (active.stage_batches_total > 0
                                && active.stage_batches_done >= active.stage_batches_total));
                    if ready_to_finalize {
                        StatusAction::FinalizeStage(st.generation, active.sync_id.clone())
                    } else {
                        st.progress.can_wake_mobile = true;
                        if matches!(
                            st.progress.phase,
                            MobileSyncPhase::WaitingMobileConfirm
                                | MobileSyncPhase::WaitingMobileWakeup
                        ) {
                            st.progress.phase = MobileSyncPhase::WaitingMobileWakeup;
                        }
                        st.progress.status_message = transfer_status_copy(parsed).to_string();
                        StatusAction::Emit(st.progress.clone())
                    }
                }
                Sync2TransferStatus::WaitingConfirm => {
                    st.progress.phase = MobileSyncPhase::WaitingMobileConfirm;
                    st.progress.can_wake_mobile = true;
                    st.progress.status_message = transfer_status_copy(parsed).to_string();
                    StatusAction::Emit(st.progress.clone())
                }
                Sync2TransferStatus::Confirmed | Sync2TransferStatus::BypassConfirmed => {
                    if matches!(
                        st.progress.phase,
                        MobileSyncPhase::WaitingMobileWakeup
                            | MobileSyncPhase::WaitingMobileConfirm
                    ) {
                        st.progress.phase = match active.stage {
                            SyncStage::Conversation => MobileSyncPhase::DownloadingMetadata,
                            SyncStage::Message => MobileSyncPhase::DownloadingMessages,
                            SyncStage::SingleThread => MobileSyncPhase::SyncingThread,
                        };
                    }
                    st.progress.can_wake_mobile = false;
                    st.progress.status_message = transfer_status_copy(parsed).to_string();
                    StatusAction::Emit(st.progress.clone())
                }
                Sync2TransferStatus::UserReject => {
                    let sid = active.sync_id.clone();
                    let msg = transfer_status_copy(parsed).to_string();
                    st.generation = st.generation.wrapping_add(1);
                    st.active = None;
                    st.progress.phase = MobileSyncPhase::Failed;
                    st.progress.can_wake_mobile = false;
                    st.progress.status_message = msg.clone();
                    st.progress.error_message = Some(msg.clone());
                    StatusAction::TerminalAck {
                        sync_id: sid,
                        reason: SYNC2_DELETE_REASON_USER_CANCEL,
                        progress: st.progress.clone(),
                        toast: Some((msg, true)),
                    }
                }
                Sync2TransferStatus::UserCancel => {
                    let sid = active.sync_id.clone();
                    let msg = transfer_status_copy(parsed).to_string();
                    st.generation = st.generation.wrapping_add(1);
                    st.active = None;
                    st.progress.phase = MobileSyncPhase::Cancelled;
                    st.progress.can_wake_mobile = false;
                    st.progress.status_message = msg.clone();
                    st.progress.error_message = None;
                    StatusAction::TerminalAck {
                        sync_id: sid,
                        reason: SYNC2_DELETE_REASON_USER_CANCEL,
                        progress: st.progress.clone(),
                        toast: Some((msg, false)),
                    }
                }
                Sync2TransferStatus::MasterDeviceBusy
                | Sync2TransferStatus::MasterDeviceLowStorage
                | Sync2TransferStatus::MasterDeviceLogout => {
                    let sid = active.sync_id.clone();
                    let msg = transfer_status_copy(parsed).to_string();
                    st.generation = st.generation.wrapping_add(1);
                    st.active = None;
                    st.progress.phase = MobileSyncPhase::Failed;
                    st.progress.can_wake_mobile = parsed == Sync2TransferStatus::MasterDeviceBusy;
                    st.progress.status_message = msg.clone();
                    st.progress.error_message = Some(msg.clone());
                    StatusAction::TerminalAck {
                        sync_id: sid,
                        reason: SYNC2_DELETE_REASON_ERROR,
                        progress: st.progress.clone(),
                        toast: Some((msg, true)),
                    }
                }
            }
        };

        match action {
            StatusAction::Emit(p) => self.emit_progress(p),
            StatusAction::FinalizeStage(sync_gen, sid) => {
                let _guard = self.inner.batch_lock.lock().await;
                let still_ready = {
                    let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.generation == sync_gen {
                        st.active.as_ref().and_then(|a| {
                            (a.sync_id == sid
                                && a.has_received_metadata
                                && a.pending_message_batches.is_empty()
                                && (a.stage_end_signaled
                                    || (a.stage_batches_total > 0
                                        && a.stage_batches_done >= a.stage_batches_total)))
                                .then_some(a.stage)
                        })
                    } else {
                        None
                    }
                };
                if let Some(current_stage) = still_ready {
                    self.finalize_active_stage(sync_gen, &sid, current_stage).await?;
                }
            }
            StatusAction::TerminalAck {
                sync_id,
                reason,
                progress,
                toast,
            } => {
                self.emit_progress(progress);
                if let Some((text, is_error)) = toast {
                    let _ = self.inner.event_tx.send(AppEvent::Toast { text, is_error });
                }
                if !sync_id.trim().is_empty() {
                    let ws = self.ws();
                    let _ = ws
                        .ack_delete_sync_session(
                            &sync_id,
                            i32::from(SYNC2_DEVICE_MOBILE),
                            i32::from(reason),
                        )
                        .await;
                }
            }
        }

        Ok(())
    }

    async fn process_upload_batches(
        &self,
        sync_id: &str,
        batches: Vec<PendingSync2Batch>,
    ) -> Result<()> {
        let _batch_guard = self.inner.batch_lock.lock().await;

        for batch in batches {
            enum BatchRoute {
                Ignore,
                Queued(MobileSyncProgress),
                QueueOverflow {
                    sync_id: String,
                    msg: String,
                    progress: MobileSyncProgress,
                },
                ProcessMetadata {
                    sync_gen: u64,
                    sync_id: String,
                    batch_index: Option<usize>,
                    ik: EcKeyPair,
                    ek: EcKeyPair,
                },
                ProcessData {
                    sync_gen: u64,
                    sync_id: String,
                    stage: SyncStage,
                    session: Sync2Session,
                },
            }

            let batch_is_last = batch.is_last;
            let route = {
                let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                let st = &mut *guard;
                let sync_gen = st.generation;
                if let Some(active) = st.active.as_mut() {
                    if !sync_id_matches(&active.sync_id, sync_id) {
                        BatchRoute::Ignore
                    } else if let Some(idx) = batch.batch_index
                        && !active.seen_batch_indices.insert(idx)
                    {
                        BatchRoute::Ignore
                    } else {
                        active.last_activity_at = Instant::now();
                        let track_chunk_progress =
                            active.stage == SyncStage::Message && active.stage2_chunks_total > 1;
                        if let Some(total) = batch.batch_total.filter(|&t| t > 0) {
                            active.stage_batches_total = active.stage_batches_total.max(total);
                            if !track_chunk_progress {
                                st.progress.batches_total = active.stage_batches_total;
                            }
                        }
                        if batch.is_last
                            && let Some(idx) = batch.batch_index
                        {
                            active.stage_batches_total = active.stage_batches_total.max(idx + 1);
                            if !track_chunk_progress {
                                st.progress.batches_total = active.stage_batches_total;
                            }
                        }
                        if batch.batch_type == SYNC2_BATCH_METADATA_EMBEDDED {
                            st.progress.phase = MobileSyncPhase::DownloadingMetadata;
                            st.progress.can_wake_mobile = false;
                            st.progress.status_message =
                                "Đang giải mã khóa phiên đồng bộ...".to_string();
                            BatchRoute::ProcessMetadata {
                                sync_gen,
                                sync_id: active.sync_id.clone(),
                                batch_index: batch.batch_index,
                                ik: active.ik.clone(),
                                ek: active.ek.clone(),
                            }
                        } else if let Some(session) = active.session.clone() {
                            BatchRoute::ProcessData {
                                sync_gen,
                                sync_id: active.sync_id.clone(),
                                stage: active.stage,
                                session,
                            }
                        } else if active.pending_message_batches.len() >= SYNC2_MAX_PENDING_BATCHES {
                            let msg = "Hàng đợi dữ liệu đồng bộ vượt quá giới hạn cho phép.".to_string();
                            st.generation = st.generation.wrapping_add(1);
                            let sid = active.sync_id.clone();
                            st.active = None;
                            st.progress.phase = MobileSyncPhase::Failed;
                            st.progress.can_wake_mobile = false;
                            st.progress.status_message = msg.clone();
                            st.progress.error_message = Some(msg.clone());
                            BatchRoute::QueueOverflow {
                                sync_id: sid,
                                msg,
                                progress: st.progress.clone(),
                            }
                        } else {
                            active.pending_message_batches.push(batch.clone());
                            if st.progress.phase == MobileSyncPhase::WaitingMobileWakeup
                                || st.progress.phase == MobileSyncPhase::WaitingMobileConfirm
                            {
                                st.progress.phase = MobileSyncPhase::DownloadingMetadata;
                            }
                            st.progress.status_message =
                                "Đang chờ thông tin phiên trước khi xử lý gói dữ liệu...".to_string();
                            BatchRoute::Queued(st.progress.clone())
                        }
                    }
                } else {
                    BatchRoute::Ignore
                }
            };

            match route {
                BatchRoute::Ignore => continue,
                BatchRoute::QueueOverflow {
                    sync_id: sid,
                    msg,
                    progress,
                } => {
                    self.emit_progress(progress);
                    let _ = self.inner.event_tx.send(AppEvent::Toast {
                        text: msg,
                        is_error: true,
                    });
                    let ws = self.ws();
                    let _ = ws
                        .ack_delete_sync_session(
                            &sid,
                            i32::from(SYNC2_DEVICE_MOBILE),
                            i32::from(SYNC2_DELETE_REASON_ERROR),
                        )
                        .await;
                    return Err(anyhow!("Mobile sync pending batch queue overflow"));
                }
                BatchRoute::Queued(p) => {
                    self.emit_progress(p);
                }
                BatchRoute::ProcessMetadata {
                    sync_gen,
                    sync_id: sid,
                    batch_index,
                    ik,
                    ek,
                } => {
                    let bytes = match self.fetch_batch_bytes(&batch).await {
                        Ok(b) => b,
                        Err(err) => {
                            tracing::warn!(sync_id = %sid, error = %err, "Failed to fetch sync2 metadata batch");
                            let msg = sanitize_sync_error(&err);
                            self.fail_session_if_current(sync_gen, &sid, None, msg.clone());
                            return Err(anyhow!(msg));
                        }
                    };
                    let frames = split_sync2_batch_frames(&bytes);
                    let Some((first_frame, data_frames)) = frames.split_first() else {
                        tracing::warn!(sync_id = %sid, "Downloaded empty sync2 metadata batch");
                        let msg = sanitize_sync_error(&anyhow!("Empty sync2 metadata payload"));
                        self.fail_session_if_current(sync_gen, &sid, None, msg.clone());
                        return Err(anyhow!(msg));
                    };

                    let frame_count = frames.len();
                    let meta = match decrypt_metadata_chunk(first_frame, &ik, &ek) {
                        Ok(m) => m,
                        Err(err) => {
                            tracing::warn!(
                                sync_id = %sid,
                                raw_len = bytes.len(),
                                frame_idx = 0usize,
                                frame_count,
                                error = %err,
                                "Failed to decrypt sync2 metadata chunk"
                            );
                            let msg = sanitize_sync_error(&err.into());
                            self.fail_session_if_current(sync_gen, &sid, None, msg.clone());
                            return Err(anyhow!(msg));
                        }
                    };
                    let meta_hints = parse_metadata_plaintext_hints(&meta.plaintext);
                    let last_session = meta.session;
                    let mut plaintexts: Vec<(usize, Vec<u8>)> = Vec::with_capacity(frame_count);
                    if !meta.plaintext.is_empty() {
                        plaintexts.push((0, meta.plaintext));
                    }
                    for (offset, frame) in data_frames.iter().enumerate() {
                        let frame_idx = offset + 1;
                        let pt = match decrypt_message_chunk(frame, &last_session) {
                            Ok(p) => p,
                            Err(err) => {
                                tracing::warn!(
                                    sync_id = %sid,
                                    raw_len = bytes.len(),
                                    frame_idx,
                                    frame_count,
                                    error = %err,
                                    "Failed to decrypt sync2 embedded data frame in metadata batch"
                                );
                                let msg = sanitize_sync_error(&err.into());
                                self.fail_session_if_current(sync_gen, &sid, None, msg.clone());
                                return Err(anyhow!(msg));
                            }
                        };
                        if !pt.is_empty() {
                            plaintexts.push((frame_idx, pt));
                        }
                    }

                    let (drained, next_stage, session_ref, progress) = {
                        let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                        let st = &mut *guard;
                        if st.generation != sync_gen {
                            return Ok(());
                        }
                        let Some(active) = st.active.as_mut() else {
                            return Ok(());
                        };
                        if active.sync_id != sid {
                            return Ok(());
                        }
                        active.last_activity_at = Instant::now();
                        active.has_received_metadata = true;
                        active.session = Some(last_session.clone());
                        let track_chunk_progress =
                            active.stage == SyncStage::Message && active.stage2_chunks_total > 1;
                        if let Some(idx) = batch_index {
                            active.completed_batch_indices.insert(idx);
                            active.stage_batches_done = active.completed_batch_indices.len();
                            if !track_chunk_progress {
                                st.progress.batches_done = active.stage_batches_done;
                            }
                        }
                        if let Some(total_batches) = meta_hints.total_batches
                            && total_batches > 0
                        {
                            active.stage_batches_total =
                                active.stage_batches_total.max(total_batches);
                            if !track_chunk_progress {
                                st.progress.batches_total = active.stage_batches_total;
                            }
                        }
                        if track_chunk_progress {
                            st.progress.batches_done = active.stage2_chunks_done;
                            st.progress.batches_total = active.stage2_chunks_total;
                        } else if active.stage_batches_total > 0 {
                            st.progress.batches_total =
                                active.stage_batches_total.max(active.stage_batches_done);
                        }
                        if batch_is_last {
                            active.stage_end_signaled = true;
                        }
                        if active.stage == SyncStage::Conversation {
                            if let Some(tc) = meta_hints.total_conversations {
                                st.progress.conversations_total =
                                    st.progress.conversations_total.max(tc);
                            }
                            st.progress.phase = MobileSyncPhase::ImportingConversations;
                            st.progress.status_message =
                                "Đang nhận danh sách cuộc trò chuyện...".to_string();
                        } else if active.stage == SyncStage::Message {
                            st.progress.phase = MobileSyncPhase::DownloadingMessages;
                            st.progress.status_message =
                                "Đang tải gói tin nhắn từ điện thoại...".to_string();
                        } else {
                            st.progress.phase = MobileSyncPhase::SyncingThread;
                            st.progress.status_message =
                                "Đang tải tin nhắn cuộc trò chuyện...".to_string();
                        }
                        st.progress.can_wake_mobile = false;
                        let drained = std::mem::take(&mut active.pending_message_batches);
                        (drained, active.stage, last_session, st.progress.clone())
                    };
                    self.emit_progress(progress);

                    let mut batch0_conversations = Vec::new();
                    let mut batch0_partitions = Vec::new();
                    for (frame_idx, pt) in plaintexts {
                        if serde_json::from_slice::<serde_json::Value>(&pt).is_ok() {
                            continue;
                        }
                        if frame_idx == 0 && !looks_like_zstd_frame(&pt) {
                            continue;
                        }
                        let decompressed = match decompress_zstd(&pt, SYNC2_MAX_DECOMPRESSED_BYTES) {
                            Ok(d) => d,
                            Err(err) => {
                                tracing::warn!(
                                    sync_id = %sid,
                                    raw_len = bytes.len(),
                                    frame_idx,
                                    frame_count,
                                    error = %err,
                                    "Failed to decompress sync2 metadata batch frame"
                                );
                                let msg = sanitize_sync_error(&err.into());
                                self.fail_session_if_current(sync_gen, &sid, None, msg.clone());
                                return Err(anyhow!(msg));
                            }
                        };
                        if decompressed.is_empty()
                            || serde_json::from_slice::<serde_json::Value>(&decompressed).is_ok()
                        {
                            continue;
                        }
                        match next_stage {
                            SyncStage::Conversation => {
                                let mut chunk = match decode_conversation_chunk(&decompressed) {
                                    Ok(c) => c,
                                    Err(err) => {
                                        tracing::warn!(
                                            sync_id = %sid,
                                            raw_len = bytes.len(),
                                            frame_idx,
                                            frame_count,
                                            error = %err,
                                            "Failed to decode sync2 conversation chunk in metadata batch"
                                        );
                                        let msg = sanitize_sync_error(&err.into());
                                        self.fail_session_if_current(
                                            sync_gen,
                                            &sid,
                                            None,
                                            msg.clone(),
                                        );
                                        return Err(anyhow!(msg));
                                    }
                                };
                                batch0_conversations.append(&mut chunk.conversations);
                            }
                            SyncStage::Message | SyncStage::SingleThread => {
                                let mut chunk = match decode_message_chunk(&decompressed) {
                                    Ok(c) => c,
                                    Err(err) => {
                                        tracing::warn!(
                                            sync_id = %sid,
                                            raw_len = bytes.len(),
                                            frame_idx,
                                            frame_count,
                                            error = %err,
                                            "Failed to decode sync2 message chunk in metadata batch"
                                        );
                                        let msg = sanitize_sync_error(&err.into());
                                        self.fail_session_if_current(
                                            sync_gen,
                                            &sid,
                                            None,
                                            msg.clone(),
                                        );
                                        return Err(anyhow!(msg));
                                    }
                                };
                                batch0_partitions.append(&mut chunk.partitions);
                            }
                        }
                    }
                    match next_stage {
                        SyncStage::Conversation if !batch0_conversations.is_empty() => {
                            self.import_conversation_chunk(
                                sync_gen,
                                &sid,
                                batch0_conversations,
                                None,
                                false,
                                false,
                            )
                            .await?;
                        }
                        SyncStage::Message | SyncStage::SingleThread
                            if !batch0_partitions.is_empty() =>
                        {
                            self.import_message_chunk(
                                sync_gen,
                                &sid,
                                batch0_partitions,
                                None,
                                false,
                                false,
                            )
                            .await?;
                        }
                        _ => {}
                    }

                    for queued_batch in drained {
                        self.process_single_data_batch(sync_gen, &sid, next_stage, &session_ref, &queued_batch)
                            .await?;
                    }
                }
                BatchRoute::ProcessData {
                    sync_gen,
                    sync_id: sid,
                    stage,
                    session,
                } => {
                    self.process_single_data_batch(sync_gen, &sid, stage, &session, &batch)
                        .await?;
                }
            }

            let ready_to_finalize = {
                let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                st.active.as_ref().and_then(|active| {
                    if !sync_id_matches(&active.sync_id, sync_id)
                        || !active.has_received_metadata
                        || !active.pending_message_batches.is_empty()
                    {
                        return None;
                    }
                    let ready = if active.stage_batches_total > 0 {
                        active.stage_batches_done >= active.stage_batches_total
                    } else {
                        active.stage_end_signaled
                    };
                    if ready {
                        Some((st.generation, active.sync_id.clone(), active.stage))
                    } else {
                        None
                    }
                })
            };

            if let Some((sync_gen, sid, stage)) = ready_to_finalize {
                self.finalize_active_stage(sync_gen, &sid, stage).await?;
                break;
            }
        }

        Ok(())
    }

    async fn fetch_batch_bytes(&self, batch: &PendingSync2Batch) -> Result<Vec<u8>> {
        if let Some(url) = batch.url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let client = self.client();
            return client
                .download_sync2_batch_bytes(url, SYNC2_MAX_DECOMPRESSED_BYTES)
                .await
                .map_err(Into::into);
        }
        if let Some(b64) = batch
            .inline_b64
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return decode_standard_base64(b64);
        }
        Err(anyhow!("Gói dữ liệu đồng bộ không có nguồn tải hợp lệ."))
    }

    async fn process_single_data_batch(
        &self,
        sync_gen: u64,
        sync_id: &str,
        stage: SyncStage,
        session: &Sync2Session,
        batch: &PendingSync2Batch,
    ) -> Result<()> {
        let raw_bytes = match self.fetch_batch_bytes(batch).await {
            Ok(b) => b,
            Err(err) => {
                tracing::warn!(sync_id = %sync_id, error = %err, "Failed to fetch sync2 data batch");
                let msg = sanitize_sync_error(&err);
                self.fail_session_if_current(sync_gen, sync_id, None, msg.clone());
                return Err(anyhow!(msg));
            }
        };

        if raw_bytes.is_empty() {
            tracing::info!(sync_id = %sync_id, "Received 0-byte sync2 data batch; treating as empty");
            return match stage {
                SyncStage::Conversation => {
                    self.import_conversation_chunk(
                        sync_gen,
                        sync_id,
                        Vec::new(),
                        batch.batch_index,
                        batch.is_last,
                        true,
                    )
                    .await
                }
                SyncStage::Message | SyncStage::SingleThread => {
                    self.import_message_chunk(
                        sync_gen,
                        sync_id,
                        Vec::new(),
                        batch.batch_index,
                        batch.is_last,
                        true,
                    )
                    .await
                }
            };
        }

        let frames = split_sync2_batch_frames(&raw_bytes);
        if frames.is_empty() {
            tracing::warn!(sync_id = %sync_id, "Downloaded empty sync2 data batch");
            let msg = sanitize_sync_error(&anyhow!("Empty sync2 data payload"));
            self.fail_session_if_current(sync_gen, sync_id, None, msg.clone());
            return Err(anyhow!(msg));
        }

        let mut all_conversations = Vec::new();
        let mut all_partitions = Vec::new();
        for (frame_idx, frame) in frames.iter().enumerate() {
            let compressed = match decrypt_message_chunk(frame, session) {
                Ok(c) => c,
                Err(err) => {
                    tracing::warn!(
                        sync_id = %sync_id,
                        raw_len = raw_bytes.len(),
                        frame_idx,
                        frame_count = frames.len(),
                        error = %err,
                        "Failed to decrypt sync2 data batch"
                    );
                    let msg = sanitize_sync_error(&err.into());
                    self.fail_session_if_current(sync_gen, sync_id, None, msg.clone());
                    return Err(anyhow!(msg));
                }
            };
            let decompressed = match decompress_zstd(&compressed, SYNC2_MAX_DECOMPRESSED_BYTES) {
                Ok(d) => d,
                Err(err) => {
                    tracing::warn!(
                        sync_id = %sync_id,
                        raw_len = raw_bytes.len(),
                        frame_idx,
                        frame_count = frames.len(),
                        error = %err,
                        "Failed to decompress sync2 data batch"
                    );
                    let msg = sanitize_sync_error(&err.into());
                    self.fail_session_if_current(sync_gen, sync_id, None, msg.clone());
                    return Err(anyhow!(msg));
                }
            };

            match stage {
                SyncStage::Conversation => {
                    let mut chunk = match decode_conversation_chunk(&decompressed) {
                        Ok(c) => c,
                        Err(err) => {
                            tracing::warn!(
                                sync_id = %sync_id,
                                raw_len = raw_bytes.len(),
                                frame_idx,
                                frame_count = frames.len(),
                                error = %err,
                                "Failed to decode sync2 conversation chunk"
                            );
                            let msg = sanitize_sync_error(&err.into());
                            self.fail_session_if_current(sync_gen, sync_id, None, msg.clone());
                            return Err(anyhow!(msg));
                        }
                    };
                    all_conversations.append(&mut chunk.conversations);
                }
                SyncStage::Message | SyncStage::SingleThread => {
                    let mut chunk = match decode_message_chunk(&decompressed) {
                        Ok(c) => c,
                        Err(err) => {
                            tracing::warn!(
                                sync_id = %sync_id,
                                raw_len = raw_bytes.len(),
                                frame_idx,
                                frame_count = frames.len(),
                                error = %err,
                                "Failed to decode sync2 message chunk"
                            );
                            let msg = sanitize_sync_error(&err.into());
                            self.fail_session_if_current(sync_gen, sync_id, None, msg.clone());
                            return Err(anyhow!(msg));
                        }
                    };
                    all_partitions.append(&mut chunk.partitions);
                }
            }
        }

        match stage {
            SyncStage::Conversation => {
                self.import_conversation_chunk(
                    sync_gen,
                    sync_id,
                    all_conversations,
                    batch.batch_index,
                    batch.is_last,
                    true,
                )
                .await?;
            }
            SyncStage::Message | SyncStage::SingleThread => {
                self.import_message_chunk(
                    sync_gen,
                    sync_id,
                    all_partitions,
                    batch.batch_index,
                    batch.is_last,
                    true,
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn import_conversation_chunk(
        &self,
        sync_gen: u64,
        sync_id: &str,
        conversations: Vec<Sync2Conversation>,
        batch_index: Option<usize>,
        is_last: bool,
        count_as_batch: bool,
    ) -> Result<()> {
        let (my_uid, send2me_id, existing_g2n, existing_group_g2l, existing_group_l2g) = {
            let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.generation != sync_gen {
                return Ok(());
            }
            let Some(active) = st.active.as_ref() else {
                return Ok(());
            };
            if active.sync_id != sync_id {
                return Ok(());
            }
            (
                st.my_uid.clone(),
                st.send2me_id.clone(),
                active.global_to_noise.clone(),
                active.group_global_to_local.clone(),
                active.group_local_to_global.clone(),
            )
        };

        let mut gids_to_decrypt = Vec::new();
        let mut seen_gids = HashSet::new();
        let mut new_group_ids = Vec::new();
        let mut need_group_hydration = false;
        for conv in &conversations {
            let trimmed = conv.conv_id.trim();
            if trimmed.is_empty() {
                continue;
            }
            if is_sync2_group_conv(conv) {
                let stripped = strip_sync2_group_prefix(trimmed);
                if !stripped.is_empty() {
                    new_group_ids.push(stripped.to_string());
                    if !existing_group_g2l.contains_key(stripped)
                        && self.inner.db.get_group(stripped).ok().flatten().is_none()
                    {
                        need_group_hydration = true;
                    }
                }
                continue;
            }
            let bare_user = trimmed.strip_prefix("oneone/").unwrap_or(trimmed).trim();
            if !bare_user.is_empty()
                && bare_user != "0"
                && bare_user != my_uid.as_str()
                && !existing_g2n.contains_key(bare_user)
                && seen_gids.insert(bare_user.to_string())
            {
                gids_to_decrypt.push(bare_user.to_string());
            }
        }

        let client = self.client();
        let mut decoded_map = HashMap::new();
        if !gids_to_decrypt.is_empty() {
            match client.decrypt_global_noise_ids(&gids_to_decrypt).await {
                Ok(map) => decoded_map = map,
                Err(err) => {
                    tracing::warn!(
                        count = gids_to_decrypt.len(),
                        error = %err,
                        "decrypt_global_noise_ids failed during conversation sync"
                    );
                }
            }
            if decoded_map.len() < gids_to_decrypt.len() {
                let unresolved: Vec<String> = gids_to_decrypt
                    .iter()
                    .filter(|g| !decoded_map.contains_key(*g))
                    .cloned()
                    .collect();
                if !unresolved.is_empty() {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    match client.decrypt_global_noise_ids(&unresolved).await {
                        Ok(retry_map) => {
                            for (gid, nuid) in retry_map {
                                if !nuid.trim().is_empty() {
                                    decoded_map.insert(gid, nuid);
                                }
                            }
                        }
                        Err(err) => {
                            tracing::warn!(
                                count = unresolved.len(),
                                error = %err,
                                "decrypt_global_noise_ids retry failed during conversation sync"
                            );
                        }
                    }
                }
            }
        }

        let mut merged_group_g2l = existing_group_g2l;
        let mut new_group_l2g = HashMap::new();
        if need_group_hydration {
            let mut seen_local_gids = HashSet::new();
            let mut local_gids = Vec::new();
            for c in self.inner.db.list_conversations().unwrap_or_default() {
                if c.thread_type == thread_type::GROUP {
                    let tid = strip_sync2_group_prefix(&c.thread_id);
                    if !tid.is_empty()
                        && tid.chars().all(|ch| ch.is_ascii_digit())
                        && !existing_group_l2g.contains_key(tid)
                        && seen_local_gids.insert(tid.to_string())
                    {
                        local_gids.push(tid.to_string());
                    }
                }
            }
            for g in self.inner.db.list_groups().unwrap_or_default() {
                let gid = strip_sync2_group_prefix(&g.group_id);
                if !gid.is_empty()
                    && gid.chars().all(|ch| ch.is_ascii_digit())
                    && !existing_group_l2g.contains_key(gid)
                    && seen_local_gids.insert(gid.to_string())
                {
                    local_gids.push(gid.to_string());
                }
            }
            if !local_gids.is_empty() {
                let resolved_groups = resolve_group_global_ids(&client, &local_gids).await;
                for (local_gid, global_gid) in resolved_groups {
                    let clean_local = local_gid.trim().trim_start_matches('g').to_string();
                    let clean_global = global_gid.trim().to_string();
                    if !clean_local.is_empty() && !clean_global.is_empty() {
                        merged_group_g2l.insert(clean_global.clone(), clean_local.clone());
                        new_group_l2g.insert(clean_local, clean_global);
                    }
                }
            }
        }

        let mut merged_g2n = existing_g2n;
        let mut new_n2g = HashMap::new();
        for (gid, nuid) in &decoded_map {
            let clean_nuid = nuid.trim();
            if !clean_nuid.is_empty() {
                merged_g2n.insert(gid.clone(), clean_nuid.to_string());
                new_n2g.insert(clean_nuid.to_string(), gid.clone());
                if !my_uid.is_empty()
                    && clean_nuid == my_uid
                    && !send2me_id.trim().is_empty()
                {
                    new_n2g.insert(send2me_id.trim().to_string(), gid.clone());
                }
            }
        }

        let mut missing_profile_uids = Vec::new();
        let mut missing_seen = HashSet::new();
        for conv in &conversations {
            if is_sync2_group_conv(conv) {
                continue;
            }
            let trimmed = conv.conv_id.trim();
            let bare_user = trimmed.strip_prefix("oneone/").unwrap_or(trimmed).trim();
            if bare_user.is_empty() {
                continue;
            }
            let (resolved_uid, _) = resolve_user_id(bare_user, &my_uid, &merged_g2n);
            if !resolved_uid.is_empty()
                && resolved_uid != my_uid
                && resolved_uid != send2me_id
                && missing_seen.insert(resolved_uid.clone())
                && self
                    .inner
                    .db
                    .get_user(&resolved_uid)
                    .ok()
                    .flatten()
                    .is_none()
            {
                missing_profile_uids.push(resolved_uid);
            }
        }
        if !missing_profile_uids.is_empty() {
            hydrate_missing_users(&client, &self.inner.db, &missing_profile_uids).await;
        }

        let now_ms = Utc::now().timestamp_millis();
        let mut inserted_count = 0usize;
        let batch_conv_count = conversations.len();
        for conv in &conversations {
            if let Some(db_conv) = sync2_conversation_to_db_with_groups(
                conv,
                &my_uid,
                &send2me_id,
                &merged_g2n,
                &merged_group_g2l,
                &self.inner.db,
                now_ms,
            ) && self
                .inner
                .db
                .upsert_conversation_if_missing(&db_conv)
                .unwrap_or(false)
            {
                inserted_count += 1;
            }
        }

        let progress = {
            let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let st = &mut *guard;
            if st.generation != sync_gen {
                return Ok(());
            }
            let Some(active) = st.active.as_mut() else {
                return Ok(());
            };
            if active.sync_id != sync_id {
                return Ok(());
            }
            active.last_activity_at = Instant::now();
            if count_as_batch {
                if let Some(idx) = batch_index {
                    active.completed_batch_indices.insert(idx);
                    active.stage_batches_done = active.completed_batch_indices.len();
                } else {
                    active.stage_batches_done += 1;
                }
            }
            if is_last {
                active.stage_end_signaled = true;
            }
            for (gid, nuid) in decoded_map {
                if !nuid.trim().is_empty() {
                    active.global_to_noise.insert(gid, nuid);
                }
            }
            for (nuid, gid) in new_n2g {
                active.noise_to_global.insert(nuid, gid);
            }
            for (local_gid, global_gid) in new_group_l2g {
                active.group_local_to_global.insert(local_gid.clone(), global_gid.clone());
                active.group_global_to_local.insert(global_gid, local_gid);
            }
            for gid in new_group_ids {
                if !gid.is_empty() {
                    if let Some(local) = active.group_global_to_local.get(&gid).cloned() {
                        active.group_conv_ids.insert(local);
                    } else {
                        active.group_conv_ids.insert(gid.clone());
                        if !gid.chars().all(|ch| ch.is_ascii_digit()) {
                            active
                                .group_local_to_global
                                .entry(gid.clone())
                                .or_insert_with(|| gid.clone());
                            active
                                .group_global_to_local
                                .entry(gid.clone())
                                .or_insert(gid);
                        }
                    }
                }
            }
            st.progress.phase = MobileSyncPhase::ImportingConversations;
            st.progress.conversations_done += batch_conv_count;
            st.progress.batches_done = active.stage_batches_done;
            if active.stage_batches_total > 0 || count_as_batch {
                st.progress.batches_total = active.stage_batches_total.max(active.stage_batches_done);
            }
            st.progress.status_message = format!(
                "Đã nhập {} cuộc trò chuyện...",
                st.progress.conversations_done
            );
            st.progress.clone()
        };

        if inserted_count > 0 {
            self.emit_conversations_snapshot();
            let _ = self.inner.event_tx.send(AppEvent::MobileSyncBatchImported {
                has_new_conversations: true,
                thread_key: None,
                new_messages_count: 0,
            });
        }
        self.emit_progress(progress);
        Ok(())
    }

    async fn import_message_chunk(
        &self,
        sync_gen: u64,
        sync_id: &str,
        partitions: Vec<zalo_proto::sync2::Sync2Partition>,
        batch_index: Option<usize>,
        is_last: bool,
        count_as_batch: bool,
    ) -> Result<()> {
        let (my_uid, send2me_id, target_thread, existing_g2n, known_groups, group_g2l) = {
            let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.generation != sync_gen {
                return Ok(());
            }
            let Some(active) = st.active.as_ref() else {
                return Ok(());
            };
            if active.sync_id != sync_id {
                return Ok(());
            }
            (
                st.my_uid.clone(),
                st.send2me_id.clone(),
                active.target_thread.clone(),
                active.global_to_noise.clone(),
                active.group_conv_ids.clone(),
                active.group_global_to_local.clone(),
            )
        };

        let mut gids_to_decrypt = Vec::new();
        let mut seen_gids = HashSet::new();
        let mut collect_gid = |raw: &str| {
            let trimmed = raw.trim();
            let t = trimmed.strip_prefix("oneone/").unwrap_or(trimmed).trim();
            if !t.is_empty()
                && t != "0"
                && t != my_uid.as_str()
                && !t.starts_with("group/")
                && !is_prefixed_group_conv_id(t)
                && !known_groups.contains(t)
                && !group_g2l.contains_key(t)
                && !existing_g2n.contains_key(t)
                && seen_gids.insert(t.to_string())
            {
                gids_to_decrypt.push(t.to_string());
            }
        };

        for part in &partitions {
            let p_id = part.id.trim();
            if let Some(rest) = p_id.strip_prefix("oneone/") {
                collect_gid(rest);
            } else if !p_id.is_empty()
                && !p_id.starts_with("group/")
                && !is_prefixed_group_conv_id(p_id)
                && !known_groups.contains(p_id)
                && !group_g2l.contains_key(p_id)
                && target_thread
                    .as_ref()
                    .is_none_or(|tt| tt.thread_type != ThreadType::Group)
            {
                collect_gid(p_id);
            }
            for msg in &part.messages {
                collect_gid(&msg.sender_id);
                if let Some(meta) = msg.meta.as_ref() {
                    if let Some(quote) = meta.quote.as_ref() {
                        collect_gid(&quote.owner_id);
                    }
                    for mention in &meta.mentions {
                        collect_gid(&mention.uid);
                    }
                }
            }
        }

        let client = self.client();
        let mut decoded_map = HashMap::new();
        if !gids_to_decrypt.is_empty() {
            match client.decrypt_global_noise_ids(&gids_to_decrypt).await {
                Ok(map) => decoded_map = map,
                Err(err) => {
                    tracing::debug!(error = %err, "decrypt_global_noise_ids failed during message sync");
                }
            }
        }

        let mut merged_g2n = existing_g2n;
        for (gid, nuid) in &decoded_map {
            if !nuid.trim().is_empty() {
                merged_g2n.insert(gid.clone(), nuid.trim().to_string());
            }
        }

        let mut downloaded_in_chunk = 0usize;
        let mut imported_in_chunk = 0usize;
        let mut thread_imports: Vec<(ThreadKey, usize)> = Vec::new();
        let mut thread_import_idx: HashMap<ThreadKey, usize> = HashMap::new();
        let now_ms = Utc::now().timestamp_millis();

        for part in &partitions {
            if part.messages.is_empty() {
                continue;
            }
            let (tid, ttype) = resolve_partition_thread(
                &part.id,
                target_thread.as_ref(),
                &my_uid,
                &send2me_id,
                &merged_g2n,
                &known_groups,
                &group_g2l,
                &self.inner.db,
            );
            if tid.is_empty() {
                continue;
            }

            let mut db_msgs = Vec::with_capacity(part.messages.len());
            for m in &part.messages {
                downloaded_in_chunk += 1;
                let db_m = sync2_message_to_db(
                    m,
                    &tid,
                    ttype,
                    &my_uid,
                    &merged_g2n,
                    &self.inner.db,
                );
                db_msgs.push(db_m);
            }

            if self
                .inner
                .db
                .get_conversation(&tid, ttype)
                .ok()
                .flatten()
                .is_none()
            {
                let fallback_conv = build_fallback_db_conversation(
                    &tid,
                    ttype,
                    &send2me_id,
                    &self.inner.db,
                    now_ms,
                );
                let _ = self.inner.db.upsert_conversation_if_missing(&fallback_conv);
            }

            self.inner.db.upsert_messages_batch(&db_msgs)?;
            crate::recent_stickers::sync_recent_stickers_from_messages(
                &self.recent_sticker_sync_ctx(),
                &db_msgs,
            );
            if let Some(newest) = db_msgs
                .iter()
                .filter(|m| {
                    !m.is_deleted && !matches!(m.msg_type.as_str(), "chat.e2ee" | "group.e2ee")
                })
                .max_by_key(|m| m.ts)
            {
                let sender_label = if newest.is_self {
                    "Bạn"
                } else {
                    newest.sender_name.as_str()
                };
                let _ = self.inner.db.update_conversation_preview_if_newer(
                    &newest.thread_id,
                    newest.thread_type,
                    &newest.msg_id,
                    &newest.content_text,
                    sender_label,
                    &newest.uid_from,
                    newest.ts,
                );
            }

            let count = db_msgs.len();
            imported_in_chunk += count;
            let tk = ThreadKey::from_db(tid, ttype);
            if let Some(&pos) = thread_import_idx.get(&tk) {
                thread_imports[pos].1 += count;
            } else {
                thread_import_idx.insert(tk.clone(), thread_imports.len());
                thread_imports.push((tk, count));
            }
        }

        let progress = {
            let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let st = &mut *guard;
            if st.generation != sync_gen {
                return Ok(());
            }
            let Some(active) = st.active.as_mut() else {
                return Ok(());
            };
            if active.sync_id != sync_id {
                return Ok(());
            }
            active.last_activity_at = Instant::now();
            if count_as_batch {
                if let Some(idx) = batch_index {
                    active.completed_batch_indices.insert(idx);
                    active.stage_batches_done = active.completed_batch_indices.len();
                } else {
                    active.stage_batches_done += 1;
                }
            }
            if is_last {
                active.stage_end_signaled = true;
            }
            for (gid, nuid) in decoded_map {
                if !nuid.trim().is_empty() {
                    active.global_to_noise.insert(gid, nuid);
                }
            }
            st.progress.phase = if active.stage == SyncStage::SingleThread {
                MobileSyncPhase::SyncingThread
            } else {
                MobileSyncPhase::ImportingMessages
            };
            st.progress.messages_downloaded += downloaded_in_chunk;
            st.progress.messages_imported += imported_in_chunk;
            if active.stage == SyncStage::Message && active.stage2_chunks_total > 1 {
                st.progress.batches_done = active.stage2_chunks_done;
                st.progress.batches_total = active.stage2_chunks_total;
            } else {
                st.progress.batches_done = active.stage_batches_done;
                if active.stage_batches_total > 0 || count_as_batch {
                    st.progress.batches_total =
                        active.stage_batches_total.max(active.stage_batches_done);
                }
            }
            st.progress.status_message = format!(
                "Đã đồng bộ {} tin nhắn từ điện thoại...",
                st.progress.messages_imported
            );
            st.progress.clone()
        };

        if !thread_imports.is_empty() {
            self.emit_conversations_snapshot();
            for (tk, count) in thread_imports {
                let _ = self.inner.event_tx.send(AppEvent::MobileSyncBatchImported {
                    has_new_conversations: false,
                    thread_key: Some(tk),
                    new_messages_count: count,
                });
            }
        }
        self.emit_progress(progress);
        Ok(())
    }

    async fn finalize_active_stage(
        &self,
        sync_gen: u64,
        sync_id: &str,
        stage: SyncStage,
    ) -> Result<()> {
        let ws = self.ws();
        if let Err(err) = ws
            .ack_delete_sync_session(
                sync_id,
                i32::from(SYNC2_DEVICE_MOBILE),
                i32::from(SYNC2_DELETE_REASON_SYNC_SUCCESS),
            )
            .await
        {
            tracing::debug!(sync_id = %sync_id, error = %err, "ack_delete_sync_session after stage complete failed");
        }

        if stage == SyncStage::Conversation {
            tracing::info!(sync_id = %sync_id, "Mobile sync stage 1 completed; starting stage 2");
            return self.start_stage2_messages(sync_gen, sync_id).await;
        }

        let has_next_chunk = {
            let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.generation == sync_gen
                && st.active.as_ref().is_some_and(|a| {
                    a.sync_id == sync_id
                        && a.stage == SyncStage::Message
                        && !a.stage2_pending_chunks.is_empty()
                })
        };
        if has_next_chunk {
            tracing::info!(sync_id = %sync_id, "Mobile sync stage 2 chunk completed; starting next chunk");
            return self.start_next_stage2_chunk(sync_gen, sync_id).await;
        }

        let (total_imported, progress) = {
            let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let st = &mut *guard;
            if st.generation != sync_gen {
                return Ok(());
            }
            let Some(active) = st.active.take() else {
                return Ok(());
            };
            if active.sync_id != sync_id {
                st.active = Some(active);
                return Ok(());
            }
            if active.sync_type == SYNC2_SYNC_FULL && active.stage != SyncStage::SingleThread {
                let ts = if active.stage_started_ms > 0 {
                    active.stage_started_ms
                } else {
                    Utc::now().timestamp_millis()
                };
                let _ = save_last_synced_at_ms(&self.inner.db, ts);
                st.progress.last_synced_at_ms = ts;
            }
            st.generation = st.generation.wrapping_add(1);
            st.progress.phase = MobileSyncPhase::Completed;
            st.progress.can_wake_mobile = false;
            st.progress.error_message = None;
            st.progress.status_message = if st.progress.messages_imported > 0 {
                format!(
                    "Đã hoàn tất đồng bộ {} tin nhắn từ điện thoại.",
                    st.progress.messages_imported
                )
            } else {
                "Đã đồng bộ tin nhắn từ điện thoại (không có tin nhắn mới).".to_string()
            };
            (st.progress.messages_imported, st.progress.clone())
        };

        tracing::info!(sync_id = %sync_id, stage = ?stage, total_imported, "Mobile sync completed");
        if total_imported > 0 {
            crate::recent_stickers::backfill_recent_stickers_from_db(
                &self.recent_sticker_sync_ctx(),
            );
        }
        self.emit_conversations_snapshot();
        self.emit_progress(progress);
        let toast_text = if total_imported > 0 {
            format!("Đã đồng bộ xong {total_imported} tin nhắn từ điện thoại.")
        } else {
            "Đã hoàn tất đồng bộ tin nhắn từ điện thoại.".to_string()
        };
        let _ = self.inner.event_tx.send(AppEvent::Toast {
            text: toast_text,
            is_error: false,
        });
        Ok(())
    }

    async fn record_empty_or_skipped_batch(
        &self,
        sync_id: &str,
        batch_index: Option<usize>,
        is_last: bool,
        batch_total: Option<usize>,
    ) -> Result<()> {
        let _batch_guard = self.inner.batch_lock.lock().await;
        let ready_to_finalize = {
            let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let st = &mut *guard;
            let sync_gen = st.generation;
            let Some(active) = st.active.as_mut() else {
                return Ok(());
            };
            if !sync_id_matches(&active.sync_id, sync_id) {
                return Ok(());
            }
            active.last_activity_at = Instant::now();
            if let Some(total) = batch_total.filter(|&t| t > 0) {
                active.stage_batches_total = active.stage_batches_total.max(total);
            }
            if let Some(idx) = batch_index {
                active.seen_batch_indices.insert(idx);
                active.completed_batch_indices.insert(idx);
                active.stage_batches_done = active.completed_batch_indices.len();
                if is_last {
                    active.stage_batches_total = active.stage_batches_total.max(idx + 1);
                }
            }
            if is_last {
                active.stage_end_signaled = true;
            }
            if !(active.stage == SyncStage::Message && active.stage2_chunks_total > 1) {
                st.progress.batches_done = active.stage_batches_done;
                if active.stage_batches_total > 0 {
                    st.progress.batches_total =
                        active.stage_batches_total.max(active.stage_batches_done);
                }
            }
            let can_finalize_without_metadata = active.stage == SyncStage::Message
                && active.stage_end_signaled
                && active.pending_message_batches.is_empty();
            if (!active.has_received_metadata && !can_finalize_without_metadata)
                || !active.pending_message_batches.is_empty()
            {
                None
            } else {
                let ready = if active.stage_batches_total > 0 {
                    active.stage_batches_done >= active.stage_batches_total
                } else {
                    active.stage_end_signaled
                };
                ready.then(|| (sync_gen, active.sync_id.clone(), active.stage))
            }
        };
        if let Some((sync_gen, sid, stage)) = ready_to_finalize {
            self.finalize_active_stage(sync_gen, &sid, stage).await?;
        }
        Ok(())
    }

    async fn start_next_stage2_chunk(&self, prev_gen: u64, prev_sync_id: &str) -> Result<()> {
        let stage2_sync_id = generate_sync2_id();
        let stage2_ek = generate_random_key_pair();

        let (sync_gen, ik, queries, ussidx, chunk_num, total_chunks, progress) = {
            let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let st = &mut *guard;
            if st.generation != prev_gen {
                return Ok(());
            }
            let Some(active) = st.active.as_mut() else {
                return Ok(());
            };
            if active.sync_id != prev_sync_id {
                return Ok(());
            }
            let Some(next_chunk) = active.stage2_pending_chunks.pop_front() else {
                return Ok(());
            };
            active.stage2_chunks_done += 1;
            let ussidx = active.next_ussidx;
            active.next_ussidx = active.next_ussidx.saturating_add(1);
            let now = Instant::now();
            st.generation = st.generation.wrapping_add(1);
            let next_gen = st.generation;
            active.sync_id = stage2_sync_id.clone();
            active.ek = stage2_ek.clone();
            active.session = None;
            active.pending_message_batches.clear();
            active.seen_batch_indices.clear();
            active.completed_batch_indices.clear();
            active.stage_batches_done = 0;
            active.stage_batches_total = 0;
            active.has_received_metadata = false;
            active.stage_end_signaled = false;
            active.started_at = now;
            active.last_activity_at = now;

            let chunk_num = active.stage2_chunks_done + 1;
            let total_chunks = active.stage2_chunks_total;
            st.progress.phase = MobileSyncPhase::DownloadingMessages;
            st.progress.sync_id = Some(stage2_sync_id.clone());
            st.progress.batches_done = active.stage2_chunks_done;
            st.progress.batches_total = total_chunks;
            st.progress.can_wake_mobile = true;
            st.progress.status_message = format!(
                "Đang tải lịch sử tin nhắn (đợt {chunk_num}/{total_chunks})..."
            );

            (
                next_gen,
                active.ik.clone(),
                next_chunk,
                ussidx,
                chunk_num,
                total_chunks,
                st.progress.clone(),
            )
        };
        self.emit_progress(progress);

        let payload = build_sync2_request_payload(
            &stage2_sync_id,
            SYNC2_SYNC_FULL,
            &stage2_ek.pub_key,
            &ik.pub_key,
            "",
            &desktop_computer_name(),
            "message",
            0,
            &queries,
            SYNC2_MESSAGE_BATCH_SIZE,
            ussidx,
        );

        tracing::info!(
            sync_id = %stage2_sync_id,
            query_count = queries.len(),
            ussidx,
            chunk = chunk_num,
            total_chunks,
            frame_bytes = sync2_ws_frame_len(&payload),
            "Starting full mobile sync stage 2 chunk"
        );
        let client = self.client();
        let ws = self.ws();
        match send_sync_request_with_fallback(&ws, &client, &stage2_sync_id, &payload).await {
            Ok(resp) => {
                self.apply_request_ack_response(sync_gen, &stage2_sync_id, &resp);
                Ok(())
            }
            Err(err) => {
                tracing::warn!(
                    sync_id = %stage2_sync_id,
                    chunk = chunk_num,
                    total_chunks,
                    error = %err,
                    "Full mobile sync stage 2 chunk request failed"
                );
                let msg = sanitize_sync_error(&err);
                self.fail_session_if_current(sync_gen, &stage2_sync_id, None, msg.clone());
                Err(anyhow!(msg))
            }
        }
    }

    async fn start_stage2_messages(&self, prev_gen: u64, prev_sync_id: &str) -> Result<()> {
        let _ = self.inner.db.cleanup_unresolved_sync2_conversations();
        let top_convs: Vec<DbConversation> = self
            .inner
            .db
            .list_conversations()
            .unwrap_or_default()
            .into_iter()
            .filter(|c| {
                let tid = c.thread_id.trim();
                if tid.is_empty() {
                    return false;
                }
                if c.thread_type != thread_type::GROUP {
                    return tid.chars().all(|ch| ch.is_ascii_digit());
                }
                true
            })
            .take(SYNC2_TOP_CONVERSATIONS_LIMIT)
            .collect();

        if top_convs.is_empty() {
            let progress = {
                let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
                let st = &mut *guard;
                if st.generation != prev_gen {
                    return Ok(());
                }
                let Some(active) = st.active.take() else {
                    return Ok(());
                };
                if active.sync_id != prev_sync_id {
                    st.active = Some(active);
                    return Ok(());
                }
                let ts = if active.stage_started_ms > 0 {
                    active.stage_started_ms
                } else {
                    Utc::now().timestamp_millis()
                };
                let _ = save_last_synced_at_ms(&self.inner.db, ts);
                st.generation = st.generation.wrapping_add(1);
                st.progress.last_synced_at_ms = ts;
                st.progress.phase = MobileSyncPhase::Completed;
                st.progress.can_wake_mobile = false;
                st.progress.status_message =
                    "Đã hoàn tất đồng bộ danh sách cuộc trò chuyện.".to_string();
                st.progress.clone()
            };
            self.emit_progress(progress);
            return Ok(());
        }

        let (existing_n2g, existing_g_l2g) = {
            let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.generation != prev_gen {
                return Ok(());
            }
            let Some(active) = st.active.as_ref() else {
                return Ok(());
            };
            if active.sync_id != prev_sync_id {
                return Ok(());
            }
            (
                active.noise_to_global.clone(),
                active.group_local_to_global.clone(),
            )
        };

        let missing_noise_uids: Vec<String> = top_convs
            .iter()
            .filter(|c| c.thread_type != thread_type::GROUP)
            .map(|c| c.thread_id.trim().to_string())
            .filter(|tid| !tid.is_empty() && !existing_n2g.contains_key(tid))
            .collect();
        let missing_group_ids: Vec<String> = top_convs
            .iter()
            .filter(|c| c.thread_type == thread_type::GROUP)
            .map(|c| strip_sync2_group_prefix(&c.thread_id).to_string())
            .filter(|bare| {
                !bare.is_empty()
                    && bare.chars().all(|ch| ch.is_ascii_digit())
                    && !existing_g_l2g.contains_key(bare)
            })
            .collect();

        let client = self.client();
        let ws = self.ws();
        let resolved_users = resolve_user_global_ids(&client, &missing_noise_uids).await;
        let resolved_groups = resolve_group_global_ids(&client, &missing_group_ids).await;

        let stage2_sync_id = generate_sync2_id();
        let stage2_ek = generate_random_key_pair();
        let now_ms = Utc::now().timestamp_millis();

        enum Stage2Prep {
            Done(MobileSyncProgress),
            Send {
                sync_gen: u64,
                ik: EcKeyPair,
                queries: Vec<Sync2Query>,
                total_chunks: usize,
                progress: MobileSyncProgress,
            },
        }

        let prep = {
            let mut guard = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let st = &mut *guard;
            if st.generation != prev_gen {
                return Ok(());
            }
            let Some(active) = st.active.as_mut() else {
                return Ok(());
            };
            if active.sync_id != prev_sync_id {
                return Ok(());
            }
            for (nuid, gid) in resolved_users {
                let clean_gid = gid.trim().to_string();
                if !clean_gid.is_empty() {
                    active.noise_to_global.insert(nuid.clone(), clean_gid.clone());
                    active.global_to_noise.insert(clean_gid, nuid);
                }
            }
            for (local_gid, global_gid) in resolved_groups {
                let clean_local = local_gid.trim().trim_start_matches('g').to_string();
                let clean_global = global_gid.trim().to_string();
                if !clean_local.is_empty() && !clean_global.is_empty() {
                    active
                        .group_local_to_global
                        .insert(clean_local.clone(), clean_global.clone());
                    active.group_global_to_local.insert(clean_global, clean_local);
                }
            }

            let from_ts = active.last_synced_at_ms.max(0) as u64;
            let to_ts = now_ms.max(0) as u64;
            let mut queries = Vec::with_capacity(top_convs.len());
            for conv in &top_convs {
                let tid = conv.thread_id.trim();
                if conv.thread_type == thread_type::GROUP {
                    let bare = strip_sync2_group_prefix(tid);
                    active.group_conv_ids.insert(bare.to_string());
                    let resolved_global = active
                        .group_local_to_global
                        .get(bare)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            (!bare.is_empty() && !bare.chars().all(|ch| ch.is_ascii_digit()))
                                .then(|| bare.to_string())
                        });
                    if let Some(g_global) = resolved_global {
                        active
                            .group_global_to_local
                            .entry(g_global.clone())
                            .or_insert_with(|| bare.to_string());
                        queries.push(Sync2Query {
                            partition: format_sync2_partition(true, &g_global),
                            from: from_ts,
                            to: to_ts,
                            limit: SYNC2_PER_THREAD_MSG_LIMIT,
                        });
                    } else {
                        tracing::warn!(
                            group_id = %bare,
                            "Skipping group without globalId in mobile sync stage 2"
                        );
                    }
                } else if let Some(gid) = active
                    .noise_to_global
                    .get(tid)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                {
                    queries.push(Sync2Query {
                        partition: format_sync2_partition(false, gid),
                        from: from_ts,
                        to: to_ts,
                        limit: SYNC2_PER_THREAD_MSG_LIMIT,
                    });
                } else {
                    tracing::debug!(
                        thread_id = %tid,
                        "Skipping user without globalId in mobile sync stage 2"
                    );
                }
            }

            if queries.is_empty() {
                let ts = if active.stage_started_ms > 0 {
                    active.stage_started_ms
                } else {
                    Utc::now().timestamp_millis()
                };
                let _ = save_last_synced_at_ms(&self.inner.db, ts);
                st.active = None;
                st.generation = st.generation.wrapping_add(1);
                st.progress.last_synced_at_ms = ts;
                st.progress.phase = MobileSyncPhase::Completed;
                st.progress.can_wake_mobile = false;
                st.progress.status_message =
                    "Đã hoàn tất đồng bộ danh sách cuộc trò chuyện.".to_string();
                Stage2Prep::Done(st.progress.clone())
            } else {
                let mut chunks: VecDeque<Vec<Sync2Query>> = chunk_stage2_queries(
                    queries,
                    &desktop_computer_name(),
                    SYNC2_STAGE2_MAX_QUERIES_PER_SESSION,
                    SYNC2_MAX_WS_FRAME_BYTES,
                )
                .into_iter()
                .collect();
                let chunk0 = chunks.pop_front().unwrap_or_default();
                let total_chunks = chunks.len() + 1;
                let now = Instant::now();

                st.generation = st.generation.wrapping_add(1);
                let next_gen = st.generation;
                active.sync_id = stage2_sync_id.clone();
                active.ek = stage2_ek.clone();
                active.stage = SyncStage::Message;
                active.session = None;
                active.pending_message_batches.clear();
                active.seen_batch_indices.clear();
                active.completed_batch_indices.clear();
                active.stage2_pending_chunks = chunks;
                active.stage2_chunks_done = 0;
                active.stage2_chunks_total = total_chunks;
                active.next_ussidx = 2;
                active.started_at = now;
                active.last_activity_at = now;
                active.stage_started_ms = now_ms;
                active.stage_batches_done = 0;
                active.stage_batches_total = 0;
                active.has_received_metadata = false;
                active.stage_end_signaled = false;

                st.progress.phase = MobileSyncPhase::DownloadingMessages;
                st.progress.sync_id = Some(stage2_sync_id.clone());
                st.progress.batches_done = 0;
                st.progress.batches_total = total_chunks;
                st.progress.can_wake_mobile = true;
                st.progress.status_message = if total_chunks > 1 {
                    format!("Đang tải lịch sử tin nhắn (đợt 1/{total_chunks})...")
                } else {
                    format!(
                        "Đang tải lịch sử tin nhắn cho {} cuộc trò chuyện...",
                        chunk0.len()
                    )
                };

                Stage2Prep::Send {
                    sync_gen: next_gen,
                    ik: active.ik.clone(),
                    queries: chunk0,
                    total_chunks,
                    progress: st.progress.clone(),
                }
            }
        };

        let (sync_gen, ik, queries, total_chunks, progress) = match prep {
            Stage2Prep::Done(completed_progress) => {
                self.emit_progress(completed_progress);
                return Ok(());
            }
            Stage2Prep::Send {
                sync_gen,
                ik,
                queries,
                total_chunks,
                progress,
            } => (sync_gen, ik, queries, total_chunks, progress),
        };
        self.emit_progress(progress);

        let payload = build_sync2_request_payload(
            &stage2_sync_id,
            SYNC2_SYNC_FULL,
            &stage2_ek.pub_key,
            &ik.pub_key,
            "",
            &desktop_computer_name(),
            "message",
            0,
            &queries,
            SYNC2_MESSAGE_BATCH_SIZE,
            1,
        );

        tracing::info!(
            sync_id = %stage2_sync_id,
            query_count = queries.len(),
            ussidx = 1u32,
            chunk = 1usize,
            total_chunks,
            frame_bytes = sync2_ws_frame_len(&payload),
            "Starting full mobile sync stage 2 (messages)"
        );
        match send_sync_request_with_fallback(&ws, &client, &stage2_sync_id, &payload).await {
            Ok(resp) => {
                self.apply_request_ack_response(sync_gen, &stage2_sync_id, &resp);
                Ok(())
            }
            Err(err) => {
                tracing::warn!(
                    sync_id = %stage2_sync_id,
                    error = %err,
                    "Full mobile sync stage 2 request failed"
                );
                let msg = sanitize_sync_error(&err);
                self.fail_session_if_current(sync_gen, &stage2_sync_id, None, msg.clone());
                Err(anyhow!(msg))
            }
        }
    }
}

/// Loads the persistent Sync2 X25519/XEdDSA identity key from `ZaloDb` or generates and saves one.
pub fn load_or_create_identity_key(db: &ZaloDb) -> Result<EcKeyPair> {
    if let Some(raw) = db.get_kv(SYNC2_IDENTITY_KV_KEY)? {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            match sync2_keypair_from_priv32_b64(trimmed) {
                Ok(kp) => return Ok(kp),
                Err(err) => {
                    tracing::warn!(error = %err, "Stored mobile sync identity key invalid; regenerating");
                }
            }
        }
    }
    let kp = generate_random_key_pair();
    let encoded = sync2_keypair_to_priv32_b64(&kp);
    db.set_kv(SYNC2_IDENTITY_KV_KEY, &encoded)?;
    Ok(kp)
}

/// Reads the persisted last-synced epoch millisecond timestamp from `ZaloDb`, defaulting to `0`.
pub fn load_last_synced_at_ms(db: &ZaloDb) -> i64 {
    db.get_kv(SYNC2_LAST_SYNCED_KV_KEY)
        .ok()
        .flatten()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(0)
}

/// Persists the completed full-sync timestamp into `ZaloDb`.
pub fn save_last_synced_at_ms(db: &ZaloDb, ts_ms: i64) -> Result<()> {
    db.set_kv(SYNC2_LAST_SYNCED_KV_KEY, &ts_ms.max(0).to_string())?;
    Ok(())
}

/// Maps a decoded [`Sync2Conversation`] into a [`DbConversation`] ready for `upsert_conversation_if_missing`.
pub fn sync2_conversation_to_db(
    conv: &Sync2Conversation,
    self_uid: &str,
    send2me_id: &str,
    global_to_noise: &HashMap<String, String>,
    db: &ZaloDb,
    now_ms: i64,
) -> Option<DbConversation> {
    let empty_groups = HashMap::new();
    sync2_conversation_to_db_with_groups(
        conv,
        self_uid,
        send2me_id,
        global_to_noise,
        &empty_groups,
        db,
        now_ms,
    )
}

fn sync2_conversation_to_db_with_groups(
    conv: &Sync2Conversation,
    self_uid: &str,
    send2me_id: &str,
    global_to_noise: &HashMap<String, String>,
    group_global_to_local: &HashMap<String, String>,
    db: &ZaloDb,
    now_ms: i64,
) -> Option<DbConversation> {
    let raw_id = conv.conv_id.trim();
    if raw_id.is_empty() {
        return None;
    }

    let is_group = is_sync2_group_conv(conv);
    let (thread_id, ttype) = if is_group {
        let stripped = strip_sync2_group_prefix(raw_id);
        let gid = group_global_to_local
            .get(stripped)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| stripped.to_string());
        if gid.is_empty() {
            return None;
        }
        (gid, thread_type::GROUP)
    } else {
        let bare = raw_id.strip_prefix("oneone/").unwrap_or(raw_id).trim();
        if bare.is_empty() {
            return None;
        }
        let (uid, _) = resolve_user_id(bare, self_uid, global_to_noise);
        if uid.is_empty()
            || (bare != "0"
                && bare != self_uid
                && !global_to_noise.contains_key(bare)
                && !bare.chars().all(|c| c.is_ascii_digit()))
        {
            return None;
        }
        let uid = normalize_cloud_thread_id(uid, self_uid, send2me_id);
        (uid, thread_type::USER)
    };

    let is_cloud =
        !send2me_id.trim().is_empty() && ttype == thread_type::USER && thread_id == send2me_id;

    let (title, avatar) = if is_cloud {
        let avt = db
            .get_user(self_uid)
            .ok()
            .flatten()
            .map(|u| u.avatar)
            .unwrap_or_default();
        ("Cloud của tôi".to_string(), avt)
    } else if ttype == thread_type::GROUP {
        db.get_group(&thread_id)
            .ok()
            .flatten()
            .map(|g| {
                let name = if g.name.trim().is_empty() {
                    format!("Nhóm {thread_id}")
                } else {
                    g.name
                };
                (name, g.avatar)
            })
            .unwrap_or_else(|| (format!("Nhóm {thread_id}"), String::new()))
    } else {
        db.get_user(&thread_id)
            .ok()
            .flatten()
            .map(|u| {
                let name = if !u.alias.trim().is_empty() {
                    u.alias
                } else if !u.display_name.trim().is_empty() {
                    u.display_name
                } else if !u.zalo_name.trim().is_empty() {
                    u.zalo_name
                } else {
                    thread_id.clone()
                };
                (name, u.avatar)
            })
            .unwrap_or_else(|| (thread_id.clone(), String::new()))
    };

    let existing = db.get_conversation(&thread_id, ttype).ok().flatten();
    let candidate_msg_id = if conv.last_global_id > 0 {
        conv.last_global_id.to_string()
    } else if conv.last_client_id > 0 {
        format!("cli_{}", conv.last_client_id)
    } else {
        String::new()
    };
    let candidate_ts = if !candidate_msg_id.is_empty() && conv.last_ts > 0 {
        normalize_epoch_ms(conv.last_ts as i64)
    } else {
        0
    };
    let existing_has_real_msg_id = existing
        .as_ref()
        .is_some_and(|ex| !ex.last_msg_id.is_empty() && !ex.last_msg_id.starts_with("cli_"));
    let last_msg_id = if existing_has_real_msg_id
        && (candidate_msg_id.is_empty() || candidate_msg_id.starts_with("cli_"))
    {
        existing
            .as_ref()
            .map(|ex| ex.last_msg_id.clone())
            .unwrap_or(candidate_msg_id)
    } else {
        candidate_msg_id
    };
    let last_msg_preview = existing
        .as_ref()
        .filter(|ex| !ex.last_msg_preview.is_empty())
        .map(|ex| ex.last_msg_preview.clone())
        .unwrap_or_default();
    let last_msg_ts = existing
        .as_ref()
        .map(|ex| ex.last_msg_ts.max(candidate_ts))
        .unwrap_or(candidate_ts);
    let last_msg_sender = existing
        .as_ref()
        .filter(|ex| !ex.last_msg_sender.is_empty())
        .map(|ex| ex.last_msg_sender.clone())
        .unwrap_or_else(|| {
            if conv.responded_by_me {
                "Bạn".to_string()
            } else {
                String::new()
            }
        });
    let last_msg_sender_uid = existing
        .as_ref()
        .filter(|ex| !ex.last_msg_sender_uid.is_empty())
        .map(|ex| ex.last_msg_sender_uid.clone())
        .unwrap_or_else(|| {
            if conv.responded_by_me {
                self_uid.to_string()
            } else {
                String::new()
            }
        });

    Some(DbConversation {
        thread_id,
        thread_type: ttype,
        title,
        avatar,
        last_msg_id,
        last_msg_preview,
        last_msg_sender,
        last_msg_ts,
        unread_count: 0,
        is_pinned: is_cloud,
        is_muted: false,
        is_cloud,
        labels_json: "[]".to_string(),
        updated_at: now_ms,
        is_hidden: false,
        is_archived: false,
        auto_delete_ttl: 0,
        unread_mentions: 0,
        last_msg_sender_uid,
    })
}

/// Converts a decoded [`Sync2Message`] into a [`DbMessage`] compatible with UI rendering and `ZaloDb::upsert_messages_batch`.
pub fn sync2_message_to_db(
    msg: &Sync2Message,
    thread_id: &str,
    thread_type: i32,
    self_uid: &str,
    global_to_noise: &HashMap<String, String>,
    db: &ZaloDb,
) -> DbMessage {
    let msg_type = sync2_msg_type_to_str(msg.msg_type).to_string();
    let (uid_from, is_self) = resolve_user_id(&msg.sender_id, self_uid, global_to_noise);
    let sender_name = if is_self {
        "Bạn".to_string()
    } else {
        db.get_user(&uid_from)
            .ok()
            .flatten()
            .map(|u| {
                if !u.display_name.trim().is_empty() {
                    u.display_name
                } else if !u.zalo_name.trim().is_empty() {
                    u.zalo_name
                } else {
                    uid_from.clone()
                }
            })
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| uid_from.clone())
    };

    let msg_id = if msg.global_id > 0 {
        msg.global_id.to_string()
    } else {
        String::new()
    };
    let ts = normalize_epoch_ms(msg.timestamp as i64);
    let cli_msg_id = if msg.client_id > 0 {
        msg.client_id.to_string()
    } else if !msg_id.is_empty() {
        format!("msg_{msg_id}")
    } else {
        format!("sync2_{ts}_{uid_from}")
    };

    let content_json = parse_sync2_attach_content_json(&msg_type, msg);
    let parsed_content: serde_json::Value =
        serde_json::from_str(&content_json).unwrap_or(serde_json::Value::Null);
    let content_text = sync2_message_preview(&msg_type, msg, &parsed_content);

    let quote = msg
        .meta
        .as_ref()
        .and_then(|m| m.quote.as_ref())
        .map(|q| sync2_quote_to_db(q, self_uid, global_to_noise));

    let extra_json = build_sync2_extra_json(msg, self_uid, global_to_noise);
    let ttl = msg
        .meta
        .as_ref()
        .and_then(|m| m.ttl)
        .map(|v| v.min(i64::MAX as u64) as i64)
        .unwrap_or(0);

    let is_recalled = msg_type == "chat.undo";
    let is_deleted = matches!(msg_type.as_str(), "chat.delete" | "chat.delete.everyone");

    DbMessage {
        id: 0,
        msg_id,
        cli_msg_id,
        thread_id: thread_id.to_string(),
        thread_type,
        uid_from,
        sender_name,
        msg_type,
        content_text,
        content_json,
        quote,
        reactions: Vec::new(),
        ts,
        is_self,
        is_recalled,
        is_deleted,
        delivery_state: if is_self {
            delivery_state::SENT
        } else {
            delivery_state::DELIVERED
        },
        raw_cmd: 0,
        raw_st: msg.msg_status,
        raw_at: 0,
        extra_json,
        ttl,
        is_starred: false,
    }
}

/// Formats a clean Vietnamese preview string for a [`Sync2Message`].
pub fn sync2_message_preview(
    msg_type: &str,
    msg: &Sync2Message,
    parsed_content: &serde_json::Value,
) -> String {
    let trimmed_content = msg.content.trim();
    let params = parsed_content
        .get("params")
        .and_then(|v| match v {
            serde_json::Value::String(s) => serde_json::from_str::<serde_json::Value>(s).ok(),
            other => Some(other.clone()),
        })
        .unwrap_or(serde_json::Value::Null);

    match msg_type {
        "webchat" => {
            if !trimmed_content.is_empty() {
                msg.content.clone()
            } else {
                pick_json_str(parsed_content, &["title", "description"])
                    .unwrap_or_default()
            }
        }
        "chat.undo" => "Tin nhắn đã được thu hồi".to_string(),
        "chat.delete" | "chat.delete.everyone" => "[Tin nhắn đã bị xóa]".to_string(),
        "chat.photo" => {
            let cap = pick_json_str(parsed_content, &["title"])
                .or_else(|| pick_json_str(&params, &["title"]))
                .filter(|t| t != "[Hình ảnh]" && !t.is_empty())
                .or_else(|| (!trimmed_content.is_empty()).then(|| trimmed_content.to_string()));
            match cap {
                Some(c) => format!("[Hình ảnh] {c}"),
                None => "[Hình ảnh]".to_string(),
            }
        }
        "chat.video.msg" | "chat.video.live.msg" => {
            let cap = pick_json_str(parsed_content, &["title"])
                .or_else(|| pick_json_str(&params, &["title"]))
                .filter(|t| t != "[Video]" && !t.is_empty())
                .or_else(|| (!trimmed_content.is_empty()).then(|| trimmed_content.to_string()));
            match cap {
                Some(c) => format!("[Video] {c}"),
                None => "[Video]".to_string(),
            }
        }
        "chat.voice" => "[Tin nhắn thoại]".to_string(),
        "chat.sticker" => "[Sticker]".to_string(),
        "chat.gif" => "[GIF]".to_string(),
        "chat.doodle" => "[Hình vẽ]".to_string(),
        "share.file" => {
            let title = pick_json_str(parsed_content, &["title"])
                .or_else(|| pick_json_str(&params, &["fileName", "filename", "name", "title"]))
                .or_else(|| (!trimmed_content.is_empty()).then(|| trimmed_content.to_string()));
            match title {
                Some(t) => format!("[Tệp] {t}"),
                None => "[Tệp đính kèm]".to_string(),
            }
        }
        "chat.location.new" => {
            let addr = pick_json_str(&params, &["address", "locationName", "name", "description"])
                .or_else(|| pick_json_str(parsed_content, &["title", "description"]))
                .filter(|s| s != "[Vị trí]");
            match addr {
                Some(a) => format!("[Vị trí] {a}"),
                None => "[Vị trí]".to_string(),
            }
        }
        "chat.poll" | "group.poll" => {
            let q = pick_json_str(&params, &["question", "title"])
                .or_else(|| pick_json_str(parsed_content, &["title", "question"]));
            match q {
                Some(q_str) => format!("[Bình chọn] {q_str}"),
                None => "[Bình chọn]".to_string(),
            }
        }
        "chat.ecard" => {
            let title = pick_json_str(&params, &["previewTxt", "title", "description", "greeting"])
                .or_else(|| pick_json_str(parsed_content, &["title", "description"]));
            match title {
                Some(t) => format!("[Thiệp] {t}"),
                None => "[Thiệp]".to_string(),
            }
        }
        "chat.recommended" => {
            let action = parsed_content
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if action.contains("user") {
                let name = pick_json_str(&params, &["dName", "displayName", "zaloName", "name"])
                    .or_else(|| pick_json_str(parsed_content, &["title", "description"]));
                match name {
                    Some(n) => format!("[Danh thiếp] {n}"),
                    None => "[Danh thiếp]".to_string(),
                }
            } else if action.contains("group") {
                let name = pick_json_str(&params, &["name", "groupName"])
                    .or_else(|| pick_json_str(parsed_content, &["title", "description"]));
                match name {
                    Some(n) => format!("[Nhóm] {n}"),
                    None => "[Nhóm]".to_string(),
                }
            } else if action.contains("call") {
                "[Cuộc gọi]".to_string()
            } else {
                let title = pick_json_str(parsed_content, &["title", "description", "href"])
                    .or_else(|| pick_json_str(&params, &["title", "description", "href"]));
                match title {
                    Some(t) => format!("[Liên kết] {t}"),
                    None => "[Liên kết]".to_string(),
                }
            }
        }
        "chat.webcontent" | "chat.webcontent.v2" => {
            pick_json_str(parsed_content, &["title", "description", "href"])
                .or_else(|| pick_json_str(&params, &["title", "description", "href"]))
                .or_else(|| (!trimmed_content.is_empty()).then(|| trimmed_content.to_string()))
                .unwrap_or_else(|| "[Tin nhắn Media]".to_string())
        }
        "chat.list.action" => {
            if let Some(arr) = parsed_content.as_array()
                && let Some(first) = arr.first()
                && let Some(t) = pick_json_str(first, &["title", "description"])
            {
                return t;
            }
            pick_json_str(parsed_content, &["title", "description"])
                .or_else(|| (!trimmed_content.is_empty()).then(|| trimmed_content.to_string()))
                .unwrap_or_else(|| "[Cập nhật]".to_string())
        }
        _ => {
            if !trimmed_content.is_empty() {
                msg.content.clone()
            } else {
                pick_json_str(parsed_content, &["title", "description"]).unwrap_or_default()
            }
        }
    }
}

fn sync2_ws_frame_len(payload: &serde_json::Value) -> usize {
    let envelope = serde_json::json!({
        "data": payload,
        "reqId": "req_9999999",
    });
    serde_json::to_vec(&envelope)
        .map(|b| 4 + b.len())
        .unwrap_or(usize::MAX)
}

fn chunk_stage2_queries(
    queries: Vec<Sync2Query>,
    device_name: &str,
    max_queries: usize,
    max_frame_bytes: usize,
) -> Vec<Vec<Sync2Query>> {
    let cap = max_queries.max(1);
    let dummy_sync_id = "0".repeat(32);
    let dummy_key = [0u8; 33];
    let mut chunks = Vec::new();
    let mut current: Vec<Sync2Query> = Vec::new();

    for query in queries {
        if !current.is_empty() {
            let mut candidate = current.clone();
            candidate.push(query.clone());
            let probe = build_sync2_request_payload(
                &dummy_sync_id,
                SYNC2_SYNC_FULL,
                &dummy_key,
                &dummy_key,
                "",
                device_name,
                "message",
                0,
                &candidate,
                SYNC2_MESSAGE_BATCH_SIZE,
                999,
            );
            if current.len() >= cap || sync2_ws_frame_len(&probe) > max_frame_bytes {
                chunks.push(current);
                current = Vec::new();
            }
        }
        current.push(query);
    }

    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

async fn send_sync_request_with_fallback(
    ws: &WsHandle,
    client: &ZaloClient,
    req_id: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let last_ws_err: anyhow::Error = match ws.send_mobile_sync_request(payload.clone()).await {
        Ok(resp) if !has_nonzero_api_error(&resp) => return Ok(resp),
        Ok(resp) => {
            if extract_api_error_code(&resp) == Some(211) {
                return Err(anyhow!(
                    "Phiên bản Zalo trên điện thoại chưa hỗ trợ đồng bộ. Vui lòng cập nhật ứng dụng Zalo."
                ));
            }
            tracing::warn!(req_id = %req_id, resp = %resp, "WS mobile sync request returned error; trying HTTP fallback");
            anyhow!("WS mobile sync request returned error: {resp}")
        }
        Err(ws_err) => {
            let is_stopped = ws_err
                .to_string()
                .contains("WebSocket listener task is closed");
            let mut err: anyhow::Error = ws_err.into();
            if !is_stopped {
                for (attempt, delay_ms) in [1500u64, 2500u64].into_iter().enumerate() {
                    tracing::warn!(
                        req_id = %req_id,
                        attempt = attempt + 2,
                        delay_ms,
                        error = %err,
                        "WS mobile sync request failed; retrying over WS"
                    );
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    match ws.send_mobile_sync_request(payload.clone()).await {
                        Ok(resp) if !has_nonzero_api_error(&resp) => return Ok(resp),
                        Ok(resp) => {
                            if extract_api_error_code(&resp) == Some(211) {
                                return Err(anyhow!(
                                    "Phiên bản Zalo trên điện thoại chưa hỗ trợ đồng bộ. Vui lòng cập nhật ứng dụng Zalo."
                                ));
                            }
                            tracing::warn!(req_id = %req_id, resp = %resp, "WS mobile sync retry returned error; trying HTTP fallback");
                            err = anyhow!("WS mobile sync request returned error: {resp}");
                            break;
                        }
                        Err(retry_err) => {
                            let retry_stopped = retry_err
                                .to_string()
                                .contains("WebSocket listener task is closed");
                            err = retry_err.into();
                            if retry_stopped {
                                break;
                            }
                        }
                    }
                }
            } else {
                tracing::warn!(
                    req_id = %req_id,
                    error = %err,
                    "WS mobile sync request failed; falling back to HTTP"
                );
            }
            err
        }
    };

    match send_sync_request_http_fallback(client, req_id, payload).await {
        Ok(resp) => Ok(resp),
        Err(http_err) => {
            let err_str = http_err.to_string();
            if err_str.contains("Some(404)") || err_str.contains("404 Not Found") {
                tracing::warn!(
                    req_id = %req_id,
                    http_error = %http_err,
                    ws_error = %last_ws_err,
                    "HTTP sync fallback returned 404; preserving underlying WS error"
                );
                return Err(last_ws_err);
            }
            Err(http_err)
        }
    }
}

async fn send_sync_request_http_fallback(
    client: &ZaloClient,
    req_id: &str,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let payload_len = serde_json::to_string(payload)?.len();
    if payload_len > SYNC2_HTTP_FALLBACK_MAX_PAYLOAD_BYTES {
        return Err(anyhow!(
            "Gói yêu cầu đồng bộ quá lớn để gửi qua HTTP dự phòng."
        ));
    }
    client
        .request_sync_v2_http(req_id, payload)
        .await
        .map_err(Into::into)
}

fn extract_api_error_code(val: &serde_json::Value) -> Option<i64> {
    val.get("error_code")
        .or_else(|| val.get("errorCode"))
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
        })
}

fn has_nonzero_api_error(val: &serde_json::Value) -> bool {
    extract_api_error_code(val).is_some_and(|code| code != 0)
}

async fn hydrate_missing_users(client: &ZaloClient, db: &ZaloDb, uids: &[String]) {
    for chunk in uids.chunks(SYNC2_USER_LOOKUP_CHUNK_SIZE) {
        let refs: Vec<&str> = chunk.iter().map(String::as_str).collect();
        let Ok(resp) = client.get_user_info(&refs, AvatarSize::Small).await else {
            continue;
        };
        let now = Utc::now().timestamp_millis();
        let mut users_to_upsert = Vec::with_capacity(refs.len());
        for uid in refs {
            if let Some(u) = resp.find_profile(uid) {
                users_to_upsert.push(proto_user_to_db_min(u, now));
            }
        }
        if !users_to_upsert.is_empty() {
            let _ = db.upsert_users_preserve_friendship(&users_to_upsert);
            for u in &users_to_upsert {
                let _ = db.update_conversation_metadata_if_exists(
                    &u.uid,
                    thread_type::USER,
                    &u.display_name,
                    &u.avatar,
                    now,
                );
            }
        }
    }
}

fn proto_user_to_db_min(u: &User, now: i64) -> DbUser {
    let display_name = if !u.display_name.trim().is_empty() {
        u.display_name.clone()
    } else if !u.zalo_name.trim().is_empty() {
        u.zalo_name.clone()
    } else {
        u.user_id.clone()
    };
    DbUser {
        uid: u.user_id.clone(),
        display_name,
        zalo_name: u.zalo_name.clone(),
        avatar: u.avatar.clone(),
        cover: u.cover.clone(),
        phone: u.phone_number.clone(),
        status: u.status.clone(),
        gender: u.gender,
        dob: u.dob,
        sdob: u.sdob.clone(),
        is_friend: u.is_fr != 0,
        is_blocked: u.is_blocked != 0,
        last_action_time: u.last_action_time,
        updated_at: now,
        account_type: u.user_type,
        is_active_pc: u.is_active_pc != 0,
        is_active_web: u.is_active_web != 0,
        account_status: u.account_status,
        user_mode: u.user_mode,
        username: u.username.clone(),
        bgavatar: u.bgavatar.clone(),
        oa_info_json: u
            .oa_info
            .as_ref()
            .and_then(|v| serde_json::to_string(v).ok())
            .unwrap_or_default(),
        biz_pkg_json: u
            .biz_pkg
            .as_ref()
            .and_then(|v| serde_json::to_string(v).ok())
            .unwrap_or_default(),
        ..Default::default()
    }
}

fn build_fallback_db_conversation(
    thread_id: &str,
    ttype: i32,
    send2me_id: &str,
    db: &ZaloDb,
    now_ms: i64,
) -> DbConversation {
    let is_cloud =
        !send2me_id.trim().is_empty() && ttype == thread_type::USER && thread_id == send2me_id;
    let (title, avatar) = if is_cloud {
        ("Cloud của tôi".to_string(), String::new())
    } else if ttype == thread_type::GROUP {
        db.get_group(thread_id)
            .ok()
            .flatten()
            .map(|g| (g.name, g.avatar))
            .unwrap_or_else(|| (format!("Nhóm {thread_id}"), String::new()))
    } else {
        db.get_user(thread_id)
            .ok()
            .flatten()
            .map(|u| (u.display_name, u.avatar))
            .unwrap_or_else(|| (thread_id.to_string(), String::new()))
    };
    DbConversation {
        thread_id: thread_id.to_string(),
        thread_type: ttype,
        title,
        avatar,
        is_cloud,
        is_pinned: is_cloud,
        labels_json: "[]".to_string(),
        updated_at: now_ms,
        ..Default::default()
    }
}

fn strip_sync2_group_prefix(raw: &str) -> &str {
    let t = raw.trim();
    let without_ns = t.strip_prefix("group/").map(str::trim).unwrap_or(t);
    if is_prefixed_group_conv_id(without_ns) {
        &without_ns[1..]
    } else {
        without_ns
    }
}

fn format_sync2_partition(is_group: bool, global_id: &str) -> String {
    let trimmed = global_id.trim();
    let bare = trimmed
        .strip_prefix("group/")
        .or_else(|| trimmed.strip_prefix("oneone/"))
        .unwrap_or(trimmed)
        .trim();
    if is_group {
        format!("group/{bare}")
    } else {
        format!("oneone/{bare}")
    }
}

async fn resolve_group_global_ids(
    client: &ZaloClient,
    group_ids: &[String],
) -> HashMap<String, String> {
    let mut seen = HashSet::new();
    let mut unique_ids = Vec::new();
    for raw in group_ids {
        let bare = strip_sync2_group_prefix(raw);
        if !bare.is_empty()
            && bare.chars().all(|ch| ch.is_ascii_digit())
            && seen.insert(bare.to_string())
        {
            unique_ids.push(bare.to_string());
        }
    }
    if unique_ids.is_empty() {
        return HashMap::new();
    }

    let mut out = HashMap::new();
    for chunk in unique_ids.chunks(SYNC2_USER_LOOKUP_CHUNK_SIZE) {
        let refs: Vec<&str> = chunk.iter().map(String::as_str).collect();
        match client.get_group_info(&refs).await {
            Ok(resp) => {
                for (key, info) in resp.grid_info_map {
                    let info_gid = info.group_id.trim();
                    let local_id = if !info_gid.is_empty() {
                        info_gid
                    } else {
                        key.trim().trim_start_matches('g')
                    };
                    let global_id = info.global_id.trim();
                    if !local_id.is_empty() && !global_id.is_empty() {
                        out.insert(local_id.to_string(), global_id.to_string());
                    }
                }
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    count = refs.len(),
                    "get_group_info failed during mobile sync"
                );
            }
        }
    }
    out
}

async fn resolve_user_global_ids(
    client: &ZaloClient,
    uids: &[String],
) -> HashMap<String, String> {
    let mut seen = HashSet::new();
    let mut unique_uids = Vec::new();
    for raw in uids {
        let clean = raw.trim();
        if !clean.is_empty()
            && clean.chars().all(|c| c.is_ascii_digit())
            && seen.insert(clean.to_string())
        {
            unique_uids.push(clean.to_string());
        }
    }
    if unique_uids.is_empty() {
        return HashMap::new();
    }

    let mut out = HashMap::new();
    match client.encrypt_global_noise_ids(&unique_uids).await {
        Ok(map) => {
            for (uid, gid) in map {
                let clean_uid = uid.trim();
                let clean_gid = gid.trim();
                if !clean_uid.is_empty() && !clean_gid.is_empty() {
                    out.insert(clean_uid.to_string(), clean_gid.to_string());
                }
            }
        }
        Err(err) => {
            tracing::warn!(
                error = %err,
                count = unique_uids.len(),
                "encrypt_global_noise_ids failed during mobile sync"
            );
        }
    }

    let missing: Vec<String> = unique_uids
        .into_iter()
        .filter(|uid| !out.contains_key(uid))
        .collect();
    if !missing.is_empty() {
        for chunk in missing.chunks(SYNC2_USER_LOOKUP_CHUNK_SIZE) {
            let refs: Vec<&str> = chunk.iter().map(String::as_str).collect();
            match client.get_user_info(&refs, AvatarSize::Small).await {
                Ok(resp) => {
                    for uid in refs {
                        if let Some(u) = resp.find_profile(uid) {
                            let gid = u.global_id.trim();
                            if !gid.is_empty() {
                                out.insert(uid.to_string(), gid.to_string());
                            }
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        count = refs.len(),
                        "get_user_info fallback failed during mobile sync"
                    );
                }
            }
        }
    }
    out
}

fn normalize_cloud_thread_id(thread_id: String, self_uid: &str, send2me_id: &str) -> String {
    let clean_send2me = send2me_id.trim();
    let clean_self = self_uid.trim();
    if !clean_send2me.is_empty() && !clean_self.is_empty() && thread_id == clean_self {
        clean_send2me.to_string()
    } else {
        thread_id
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_partition_thread(
    raw_partition_id: &str,
    target_thread: Option<&ThreadKey>,
    self_uid: &str,
    send2me_id: &str,
    global_to_noise: &HashMap<String, String>,
    known_groups: &HashSet<String>,
    group_global_to_local: &HashMap<String, String>,
    db: &ZaloDb,
) -> (String, i32) {
    let trimmed = raw_partition_id.trim();
    let (tid, ttype) = if trimmed.is_empty() {
        match target_thread {
            Some(tt) => (tt.thread_id.clone(), tt.db_type()),
            None => (String::new(), thread_type::USER),
        }
    } else if let Some(rest) = trimmed.strip_prefix("group/") {
        let rest_trimmed = rest.trim();
        let bare_rest = strip_sync2_group_prefix(rest_trimmed);
        if let Some(local) = group_global_to_local
            .get(rest_trimmed)
            .or_else(|| group_global_to_local.get(bare_rest))
        {
            (local.clone(), thread_type::GROUP)
        } else if let Some(tt) = target_thread.filter(|t| t.thread_type == ThreadType::Group) {
            (
                strip_sync2_group_prefix(&tt.thread_id).to_string(),
                thread_type::GROUP,
            )
        } else {
            (bare_rest.to_string(), thread_type::GROUP)
        }
    } else if let Some(rest) = trimmed.strip_prefix("oneone/") {
        let rest = rest.trim();
        if let Some(tt) = target_thread.filter(|t| t.thread_type == ThreadType::User)
            && (rest == tt.thread_id
                || global_to_noise
                    .get(rest)
                    .is_some_and(|m| m == &tt.thread_id))
        {
            (tt.thread_id.clone(), thread_type::USER)
        } else {
            let (uid, _) = resolve_user_id(rest, self_uid, global_to_noise);
            (uid, thread_type::USER)
        }
    } else if let Some(local) = group_global_to_local.get(trimmed) {
        (local.clone(), thread_type::GROUP)
    } else if is_prefixed_group_conv_id(trimmed) {
        let gid = trimmed.trim_start_matches('g').trim().to_string();
        (gid, thread_type::GROUP)
    } else if known_groups.contains(trimmed) {
        (trimmed.to_string(), thread_type::GROUP)
    } else if let Some(tt) = target_thread
        && tt.thread_type == ThreadType::Group
        && strip_sync2_group_prefix(trimmed) == strip_sync2_group_prefix(&tt.thread_id)
    {
        (
            strip_sync2_group_prefix(&tt.thread_id).to_string(),
            thread_type::GROUP,
        )
    } else if let Some(tt) = target_thread
        && tt.thread_type == ThreadType::User
        && (trimmed == tt.thread_id
            || global_to_noise
                .get(trimmed)
                .is_some_and(|mapped| mapped == &tt.thread_id))
    {
        (tt.thread_id.clone(), thread_type::USER)
    } else if db.get_group(trimmed).ok().flatten().is_some() {
        (trimmed.to_string(), thread_type::GROUP)
    } else {
        let (uid, _) = resolve_user_id(trimmed, self_uid, global_to_noise);
        (uid, thread_type::USER)
    };

    if ttype == thread_type::USER {
        (normalize_cloud_thread_id(tid, self_uid, send2me_id), ttype)
    } else {
        (tid, ttype)
    }
}

fn is_prefixed_group_conv_id(id: &str) -> bool {
    let t = id.trim();
    t.len() > 1 && t.starts_with('g') && t[1..].bytes().all(|b| b.is_ascii_digit())
}

fn is_sync2_group_conv(conv: &Sync2Conversation) -> bool {
    let id = conv.conv_id.trim();
    conv.conv_type == 2 || id.starts_with("group/") || is_prefixed_group_conv_id(id)
}

fn resolve_user_id(
    raw: &str,
    self_uid: &str,
    global_to_noise: &HashMap<String, String>,
) -> (String, bool) {
    let trimmed = raw.trim();
    let bare = trimmed.strip_prefix("oneone/").unwrap_or(trimmed).trim();
    if bare.is_empty() || bare == "0" {
        let resolved = if !self_uid.trim().is_empty() {
            self_uid.trim().to_string()
        } else {
            "0".to_string()
        };
        return (resolved, true);
    }
    let resolved = global_to_noise
        .get(bare)
        .or_else(|| global_to_noise.get(trimmed))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| bare.to_string());
    let is_self = !self_uid.trim().is_empty() && resolved == self_uid.trim();
    (resolved, is_self)
}

fn sync2_attach_to_json(attach: &Sync2Attach, fallback_caption: Option<&str>) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    let title = attach
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            fallback_caption
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    if let Some(t) = title {
        map.insert("title".into(), serde_json::Value::String(t.to_string()));
    }
    if let Some(d) = attach.description.as_deref().filter(|s| !s.is_empty()) {
        map.insert(
            "description".into(),
            serde_json::Value::String(d.to_string()),
        );
    }
    if let Some(h) = attach.href.as_deref().filter(|s| !s.is_empty()) {
        map.insert("href".into(), serde_json::Value::String(h.to_string()));
    }
    if let Some(th) = attach.thumb.as_deref().filter(|s| !s.is_empty()) {
        map.insert("thumb".into(), serde_json::Value::String(th.to_string()));
    }
    if let Some(act) = attach.action.as_deref().filter(|s| !s.is_empty()) {
        map.insert("action".into(), serde_json::Value::String(act.to_string()));
    }
    if let Some(p) = attach.params.as_deref().filter(|s| !s.is_empty()) {
        map.insert("params".into(), serde_json::Value::String(p.to_string()));
    }
    if let Some(at) = attach.attach_type.as_deref().filter(|s| !s.is_empty()) {
        map.insert("type".into(), serde_json::Value::String(at.to_string()));
    }
    if let Some(ext) = attach.ext_info.as_deref().filter(|s| !s.is_empty()) {
        map.insert("extInfo".into(), serde_json::Value::String(ext.to_string()));
    }
    if let Some(cat_id) = attach.cat_id {
        map.insert("catId".into(), serde_json::json!(cat_id));
    }
    if let Some(id) = attach.id {
        map.insert("id".into(), serde_json::json!(id));
    }
    if let Some(child_num) = attach.child_number {
        map.insert("childnumber".into(), serde_json::json!(child_num));
    }
    if let Some(rem) = attach.remains.as_deref().filter(|s| !s.is_empty()) {
        map.insert("remains".into(), serde_json::Value::String(rem.to_string()));
    }
    if let Some(zd) = attach.zinstant_data.as_deref().filter(|s| !s.is_empty()) {
        map.insert(
            "zinstantData".into(),
            serde_json::Value::String(zd.to_string()),
        );
    }
    if let Some(zm) = attach.zinstant_msg.as_deref().filter(|s| !s.is_empty()) {
        map.insert(
            "zinstantMsg".into(),
            serde_json::Value::String(zm.to_string()),
        );
    }
    serde_json::Value::Object(map)
}

fn parse_sync2_attach_content_json(msg_type: &str, msg: &Sync2Message) -> String {
    let attachs = msg
        .meta
        .as_ref()
        .map(|m| m.attachs.as_slice())
        .unwrap_or(&[]);

    if msg_type == "webchat" && attachs.is_empty() {
        return serde_json::Value::String(msg.content.clone()).to_string();
    }

    if msg_type == "chat.list.action" && !attachs.is_empty() {
        let arr: Vec<serde_json::Value> = attachs
            .iter()
            .map(|a| sync2_attach_to_json(a, None))
            .collect();
        return serde_json::Value::Array(arr).to_string();
    }

    if let Some(first) = attachs.first() {
        let fallback_caption = (!msg.content.trim().is_empty()).then_some(msg.content.as_str());
        return sync2_attach_to_json(first, fallback_caption).to_string();
    }

    let trimmed = msg.content.trim();
    if (trimmed.starts_with('{') || trimmed.starts_with('['))
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed)
        && (val.is_object() || val.is_array())
    {
        return val.to_string();
    }

    if !msg.content.is_empty() {
        serde_json::Value::String(msg.content.clone()).to_string()
    } else {
        "{}".to_string()
    }
}

fn sync2_quote_to_db(
    q: &Sync2Quote,
    self_uid: &str,
    global_to_noise: &HashMap<String, String>,
) -> DbQuote {
    let (owner_uid, _) = resolve_user_id(&q.owner_id, self_uid, global_to_noise);
    let msg_type = match q.cli_msg_type {
        31 => "chat.voice",
        32 => "chat.photo",
        36 => "chat.sticker",
        37 => "chat.doodle",
        38 | 40 => "chat.link",
        43 => "chat.location.new",
        44 => "chat.video.msg",
        45 => "chat.undo",
        46 => "share.file",
        49 => "chat.gif",
        52 => "zinstant",
        61 => "chat.zinstant",
        _ => "webchat",
    }
    .to_string();

    DbQuote {
        msg_id: if q.global_msg_id > 0 {
            q.global_msg_id.to_string()
        } else {
            String::new()
        },
        cli_msg_id: if q.cli_msg_id > 0 {
            q.cli_msg_id.to_string()
        } else {
            String::new()
        },
        uid_from: owner_uid,
        sender_name: q.from_d.clone(),
        msg_type,
        content_text: q.msg.clone(),
        ts: normalize_epoch_ms(q.ts),
        attach_json: (!q.attach.trim().is_empty()).then(|| q.attach.clone()),
    }
}

fn build_sync2_extra_json(
    msg: &Sync2Message,
    self_uid: &str,
    global_to_noise: &HashMap<String, String>,
) -> String {
    let Some(meta) = msg.meta.as_ref() else {
        return String::new();
    };
    if meta.mentions.is_empty() && meta.property.is_none() && meta.reference.is_none() {
        return String::new();
    }

    let mut map = serde_json::Map::new();
    if !meta.mentions.is_empty() {
        let mentions_json: Vec<serde_json::Value> = meta
            .mentions
            .iter()
            .map(|m| {
                let (uid, _) = resolve_user_id(&m.uid, self_uid, global_to_noise);
                serde_json::json!({
                    "uid": uid,
                    "pos": m.pos,
                    "len": m.len,
                    "type": m.mention_type,
                })
            })
            .collect();
        map.insert("mentions".into(), serde_json::Value::Array(mentions_json));
    }

    if let Some(prop) = meta.property.as_ref() {
        if let Some(ext_raw) = prop.ext.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let ext_val = serde_json::from_str::<serde_json::Value>(ext_raw)
                .unwrap_or_else(|_| serde_json::Value::String(ext_raw.to_string()));
            if let Some(urgency) = ext_val
                .get("urgency")
                .or_else(|| ext_val.get("metaData").and_then(|m| m.get("urgency")))
            {
                map.insert("urgency".into(), urgency.clone());
            }
            map.insert("propertyExt".into(), ext_val);
        }
        let mut tp = serde_json::Map::new();
        if let Some(size) = prop.size {
            tp.insert("size".into(), serde_json::json!(size));
        }
        if let Some(color) = prop.color {
            tp.insert("color".into(), serde_json::json!(color));
        }
        if let Some(pt) = prop.prop_type {
            tp.insert("type".into(), serde_json::json!(pt));
        }
        if let Some(st) = prop.sub_type {
            tp.insert("subType".into(), serde_json::json!(st));
        }
        if !tp.is_empty() {
            map.insert("textProperties".into(), serde_json::Value::Object(tp));
        }
    }

    if let Some(reference) = meta.reference.as_ref() {
        map.insert(
            "reference".into(),
            serde_json::json!({
                "type": reference.ref_type,
                "data": reference.data,
            }),
        );
    }

    if map.is_empty() {
        String::new()
    } else {
        serde_json::Value::Object(map).to_string()
    }
}

struct MetadataHints {
    total_batches: Option<usize>,
    total_conversations: Option<usize>,
}

fn parse_metadata_plaintext_hints(plaintext: &[u8]) -> MetadataHints {
    let mut hints = MetadataHints {
        total_batches: None,
        total_conversations: None,
    };
    if plaintext.is_empty() {
        return hints;
    }

    let decompressed_owned;
    let payload_bytes = if looks_like_zstd_frame(plaintext) {
        match decompress_zstd(plaintext, SYNC2_MAX_DECOMPRESSED_BYTES) {
            Ok(d) => {
                decompressed_owned = d;
                decompressed_owned.as_slice()
            }
            Err(_) => plaintext,
        }
    } else {
        plaintext
    };

    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(payload_bytes) {
        hints.total_batches = pick_json_usize(
            &val,
            &[
                "totalBatch",
                "total_batch",
                "totalBatches",
                "total_batches",
                "batchCount",
                "batch_count",
            ],
        );
        hints.total_conversations = pick_json_usize(
            &val,
            &[
                "totalConv",
                "total_conv",
                "totalConversations",
                "total_conversations",
                "conversationsTotal",
            ],
        );
    }
    hints
}

fn looks_like_zstd_frame(bytes: &[u8]) -> bool {
    if bytes.len() < 4 {
        return false;
    }
    let magic = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    magic == 0xFD2F_B528 || (0x184D_2A50..=0x184D_2A5F).contains(&magic)
}

fn extract_upload_batches(payload: &serde_json::Value) -> Vec<PendingSync2Batch> {
    if let Some(arr) = payload.get("batches").and_then(|v| v.as_array()) {
        return arr.iter().filter_map(parse_single_upload_batch).collect();
    }
    parse_single_upload_batch(payload).into_iter().collect()
}

fn parse_single_upload_batch(val: &serde_json::Value) -> Option<PendingSync2Batch> {
    let url = pick_json_str(
        val,
        &[
            "msgUrl",
            "msg_url",
            "url",
            "batchUrl",
            "batch_url",
            "dataUrl",
            "data_url",
            "href",
            "link",
        ],
    );
    let inline_b64 = pick_json_str(
        val,
        &["chunk", "payload", "rawData", "raw_data", "bytes", "meta", "metadata"],
    )
    .or_else(|| {
        val.get("data")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with('{') && !s.starts_with("http"))
            .map(ToString::to_string)
    });

    if url.is_none() && inline_b64.is_none() {
        return None;
    }

    let batch_type_i64 = pick_json_i64(val, &["batchType", "batch_type", "batch"])
        .unwrap_or(i64::from(SYNC2_BATCH_MESSAGE));
    let batch_type = if batch_type_i64 == i64::from(SYNC2_BATCH_METADATA_EMBEDDED) {
        SYNC2_BATCH_METADATA_EMBEDDED
    } else {
        SYNC2_BATCH_MESSAGE
    };

    let explicit_last = pick_json_bool(
        val,
        &[
            "isLast",
            "is_last",
            "isEnd",
            "is_end",
            "isFinal",
            "is_final",
            "finished",
            "done",
            "end",
        ],
    );
    let has_more = pick_json_bool(val, &["hasMore", "has_more", "more"]);
    let is_last = explicit_last.unwrap_or_else(|| has_more == Some(false));

    let batch_total = pick_json_usize(
        val,
        &[
            "totalBatch",
            "total_batch",
            "totalBatches",
            "total_batches",
            "total",
            "batchCount",
            "batch_count",
        ],
    );
    let batch_index = pick_json_usize(
        val,
        &["idx", "batchIndex", "batch_index", "index", "seq", "batchNo"],
    );

    Some(PendingSync2Batch {
        url,
        inline_b64,
        batch_type,
        is_last,
        batch_total,
        batch_index,
    })
}

fn sync_id_matches(active_sync_id: &str, incoming_sync_id: &str) -> bool {
    let incoming = incoming_sync_id.trim();
    incoming.is_empty() || active_sync_id == incoming
}

fn pick_json_str(val: &serde_json::Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(entry) = val.get(*key) {
            match entry {
                serde_json::Value::String(s) => {
                    let t = s.trim();
                    if !t.is_empty() {
                        return Some(t.to_string());
                    }
                }
                serde_json::Value::Number(n) => return Some(n.to_string()),
                _ => {}
            }
        }
    }
    None
}

fn pick_json_i64(val: &serde_json::Value, keys: &[&str]) -> Option<i64> {
    for key in keys {
        if let Some(entry) = val.get(*key) {
            if let Some(n) = entry.as_i64() {
                return Some(n);
            }
            if let Some(s) = entry.as_str()
                && let Ok(n) = s.trim().parse::<i64>()
            {
                return Some(n);
            }
        }
    }
    None
}

fn pick_json_usize(val: &serde_json::Value, keys: &[&str]) -> Option<usize> {
    pick_json_i64(val, keys).and_then(|n| usize::try_from(n).ok())
}

fn pick_json_bool(val: &serde_json::Value, keys: &[&str]) -> Option<bool> {
    for key in keys {
        if let Some(entry) = val.get(*key) {
            match entry {
                serde_json::Value::Bool(b) => return Some(*b),
                serde_json::Value::Number(n) => return Some(n.as_i64().unwrap_or(0) != 0),
                serde_json::Value::String(s) => {
                    let t = s.trim();
                    if t == "1" || t.eq_ignore_ascii_case("true") {
                        return Some(true);
                    }
                    if t == "0" || t.eq_ignore_ascii_case("false") {
                        return Some(false);
                    }
                }
                _ => {}
            }
        }
    }
    None
}

fn transfer_status_copy(status: Sync2TransferStatus) -> &'static str {
    match status {
        Sync2TransferStatus::Active => "Đang nhận dữ liệu đồng bộ từ điện thoại...",
        Sync2TransferStatus::Idle => {
            "Điện thoại đang ở trạng thái chờ. Bạn có thể đánh thức điện thoại để tiếp tục."
        }
        Sync2TransferStatus::WaitingConfirm => {
            "Vui lòng mở Zalo trên điện thoại và xác nhận yêu cầu đồng bộ."
        }
        Sync2TransferStatus::Confirmed | Sync2TransferStatus::BypassConfirmed => {
            "Điện thoại đã xác nhận, đang chuẩn bị dữ liệu đồng bộ..."
        }
        Sync2TransferStatus::UserReject => "Bạn đã từ chối yêu cầu đồng bộ trên điện thoại.",
        Sync2TransferStatus::UserCancel => "Đã hủy đồng bộ tin nhắn từ điện thoại.",
        Sync2TransferStatus::MasterDeviceBusy => {
            "Điện thoại đang bận xử lý tác vụ khác. Vui lòng thử lại sau."
        }
        Sync2TransferStatus::MasterDeviceLowStorage => {
            "Điện thoại không đủ dung lượng trống để chuẩn bị dữ liệu đồng bộ."
        }
        Sync2TransferStatus::MasterDeviceLogout => {
            "Tài khoản Zalo trên điện thoại đã đăng xuất."
        }
    }
}

fn sanitize_sync_error(err: &anyhow::Error) -> String {
    let raw = err.to_string();
    if raw.starts_with("Phiên bản Zalo trên điện thoại chưa hỗ trợ đồng bộ")
        || raw.starts_with("Gói yêu cầu đồng bộ quá lớn để gửi qua HTTP dự phòng")
    {
        return raw;
    }
    let lower = raw.to_ascii_lowercase();
    if lower.contains("timed out") || lower.contains("timeout") {
        return "Hết thời gian kết nối khi đồng bộ tin nhắn từ điện thoại. Vui lòng thử lại."
            .to_string();
    }
    if lower.contains("disconnected") || lower.contains("closed") || lower.contains("connect") {
        return "Mất kết nối trong lúc đồng bộ tin nhắn từ điện thoại. Vui lòng thử lại."
            .to_string();
    }
    if lower.contains("authentication failed") || lower.contains("signature") {
        return "Không thể xác thực gói dữ liệu đồng bộ từ điện thoại. Vui lòng thử đồng bộ lại."
            .to_string();
    }
    "Không thể đồng bộ tin nhắn từ điện thoại. Vui lòng thử lại.".to_string()
}

fn sanitize_transfer_error_text(raw: Option<&str>) -> String {
    let Some(msg) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "Quá trình đồng bộ tin nhắn từ điện thoại gặp sự cố. Vui lòng thử lại."
            .to_string();
    };
    let lower = msg.to_ascii_lowercase();
    if lower.contains("sync2")
        || lower.contains("x3dh")
        || lower.contains("chacha")
        || lower.contains("zstd")
        || lower.contains("sqlite")
        || lower.contains("cmd=")
    {
        return "Quá trình đồng bộ tin nhắn từ điện thoại gặp sự cố. Vui lòng thử lại."
            .to_string();
    }
    msg.to_string()
}

fn decode_standard_base64(input: &str) -> Result<Vec<u8>> {
    let cleaned: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if cleaned.is_empty() {
        return Err(anyhow!("Empty base64 payload"));
    }
    let mut out = Vec::with_capacity((cleaned.len() / 4) * 3 + 3);
    let mut buf = [0u8; 4];
    let mut idx = 0usize;
    let mut pad = 0usize;

    for &b in &cleaned {
        if b == b'=' {
            buf[idx] = 0;
            idx += 1;
            pad += 1;
        } else {
            if pad > 0 {
                return Err(anyhow!("Invalid padding in base64 payload"));
            }
            let val = match b {
                b'A'..=b'Z' => b - b'A',
                b'a'..=b'z' => b - b'a' + 26,
                b'0'..=b'9' => b - b'0' + 52,
                b'+' | b'-' => 62,
                b'/' | b'_' => 63,
                _ => return Err(anyhow!("Invalid character in base64 payload")),
            };
            buf[idx] = val;
            idx += 1;
        }
        if idx == 4 {
            out.push((buf[0] << 2) | (buf[1] >> 4));
            if pad < 2 {
                out.push((buf[1] << 4) | (buf[2] >> 2));
            }
            if pad < 1 {
                out.push((buf[2] << 6) | buf[3]);
            }
            idx = 0;
            pad = 0;
        }
    }

    if idx != 0 {
        return Err(anyhow!("Unaligned base64 payload length"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use zalo_proto::sync2::{
        Sync2Mention, Sync2MetaData, Sync2Property, Sync2Reference, hkdf_sha256_32,
    };
    use zalo_proto::{ApiVersionInfo, LoginInfo, ServerInfo, ZaloSession};

    const BOB_IK_PUB_HEX: &str =
        "05cd1f52a15a5dc3049749133f306db96de5b67477cb87a8bea358b17dff19847f";
    const BOB_IK_PRIV_HEX: &str =
        "6021974ee607c5cd6827d272f8ebd6b18321fb2838434ffbe854a060f4708050";
    const BOB_EK_PUB_HEX: &str =
        "0530a37980910ce8ddd6886d2767b1c1dd7d0239864729faa586859e97616e0174";
    const BOB_EK_PRIV_HEX: &str =
        "082e1f853a03b49ab8edb0ade2708d99351a2293eda6b07260b65a44cb5c6752";
    const META_CT_HEX: &str = "0a20153bcebb816ea39f6854ac2b6c497061aee3c70106ddda6cf6238c273949a02e127d2e1a8f33ef0e06877076df3968f415afc70e16dcc976758704834ac67dbef59401976476c7fe449782e9ab2b949080559a154dd6d7444217609abf6a6ab47e7141597b965c320147b15a1d8e587401e43f1611db9c8058939bae7ae7a81136754b4e6a7afd219b98c8f43434c609528937052291a0bc1d4d74db2fa7fc1a40738b4b03e4f3e89d29ff3a6d2f47a339d2e992f11af6b0d802e9f3c151f0a50deab0c7c24efd4a433c3851d548479afc09c48c23f257175c827d8f53f77c848022210578ecfe2960e986eb4a44aa63ac789f40cda9f8ebb3b74301879f9ec81f50bd782a3ce773ca3cc12a7f0793dacff776bdcfef1ddc413802917dcc77309b6717bc51a9d58bb578ce8ba880135566c12c80ec765886ca2e2641a0e83c647e7c300138c893a2a68b9fb1d669";

    fn decode_hex(s: &str) -> Vec<u8> {
        let bytes = s.as_bytes();
        assert_eq!(bytes.len() % 2, 0);
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
            .collect()
    }

    fn hex_arr32(s: &str) -> [u8; 32] {
        decode_hex(s).try_into().unwrap()
    }

    fn hex_arr33(s: &str) -> [u8; 33] {
        decode_hex(s).try_into().unwrap()
    }

    fn encode_b64_bytes(bytes: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
        for chunk in bytes.chunks(3) {
            let b0 = chunk[0] as u32;
            let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
            let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
            let triple = (b0 << 16) | (b1 << 8) | b2;
            out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
            out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
            out.push(if chunk.len() > 1 {
                TABLE[((triple >> 6) & 0x3F) as usize] as char
            } else {
                '='
            });
            out.push(if chunk.len() > 2 {
                TABLE[(triple & 0x3F) as usize] as char
            } else {
                '='
            });
        }
        out
    }

    fn write_varint(buf: &mut Vec<u8>, mut val: u64) {
        loop {
            let b = (val & 0x7F) as u8;
            val >>= 7;
            if val == 0 {
                buf.push(b);
                break;
            }
            buf.push(b | 0x80);
        }
    }

    fn write_proto_varint(buf: &mut Vec<u8>, field_num: u32, val: u64) {
        write_varint(buf, u64::from(field_num << 3));
        write_varint(buf, val);
    }

    fn write_proto_bytes(buf: &mut Vec<u8>, field_num: u32, bytes: &[u8]) {
        write_varint(buf, u64::from((field_num << 3) | 2));
        write_varint(buf, bytes.len() as u64);
        buf.extend_from_slice(bytes);
    }

    fn wrap_zstd_raw_frame(payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::new();
        frame.extend_from_slice(&0xFD2F_B528u32.to_le_bytes());
        frame.push(0xA0);
        frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        if payload.is_empty() {
            let hdr: u32 = 1;
            frame.extend_from_slice(&hdr.to_le_bytes()[..3]);
            return frame;
        }
        let mut offset = 0usize;
        while offset < payload.len() {
            let end = (offset + 65536).min(payload.len());
            let chunk = &payload[offset..end];
            let last = u32::from(end == payload.len());
            let hdr = ((chunk.len() as u32) << 3) | last;
            frame.extend_from_slice(&hdr.to_le_bytes()[..3]);
            frame.extend_from_slice(chunk);
            offset = end;
        }
        frame
    }

    #[inline]
    fn chacha_qr(x: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
        x[a] = x[a].wrapping_add(x[b]);
        x[d] ^= x[a];
        x[d] = x[d].rotate_left(16);
        x[c] = x[c].wrapping_add(x[d]);
        x[b] ^= x[c];
        x[b] = x[b].rotate_left(12);
        x[a] = x[a].wrapping_add(x[b]);
        x[d] ^= x[a];
        x[d] = x[d].rotate_left(8);
        x[c] = x[c].wrapping_add(x[d]);
        x[b] ^= x[c];
        x[b] = x[b].rotate_left(7);
    }

    fn chacha20_block(key: &[u8; 32], counter: u32, nonce: &[u8; 12]) -> [u8; 64] {
        let mut init = [0u32; 16];
        init[0] = 0x6170_7865;
        init[1] = 0x3320_646e;
        init[2] = 0x7962_2d32;
        init[3] = 0x6b20_6574;
        for (i, &ch) in key.as_chunks::<4>().0.iter().enumerate() {
            init[4 + i] = u32::from_le_bytes(ch);
        }
        init[12] = counter;
        for (i, &ch) in nonce.as_chunks::<4>().0.iter().enumerate() {
            init[13 + i] = u32::from_le_bytes(ch);
        }
        let mut w = init;
        for _ in 0..10 {
            chacha_qr(&mut w, 0, 4, 8, 12);
            chacha_qr(&mut w, 1, 5, 9, 13);
            chacha_qr(&mut w, 2, 6, 10, 14);
            chacha_qr(&mut w, 3, 7, 11, 15);
            chacha_qr(&mut w, 0, 5, 10, 15);
            chacha_qr(&mut w, 1, 6, 11, 12);
            chacha_qr(&mut w, 2, 7, 8, 13);
            chacha_qr(&mut w, 3, 4, 9, 14);
        }
        let mut out = [0u8; 64];
        for (i, word) in w.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.wrapping_add(init[i]).to_le_bytes());
        }
        out
    }

    fn poly1305_mac(key32: &[u8; 32], msg: &[u8]) -> [u8; 16] {
        let r0 = u32::from_le_bytes(key32[0..4].try_into().unwrap()) & 0x03ff_ffff;
        let r1 = (u32::from_le_bytes(key32[3..7].try_into().unwrap()) >> 2) & 0x03ff_ff03;
        let r2 = (u32::from_le_bytes(key32[6..10].try_into().unwrap()) >> 4) & 0x03ff_c0ff;
        let r3 = (u32::from_le_bytes(key32[9..13].try_into().unwrap()) >> 6) & 0x03f0_3fff;
        let r4 = (u32::from_le_bytes(key32[12..16].try_into().unwrap()) >> 8) & 0x000f_ffff;

        let s1 = u64::from(r1) * 5;
        let s2 = u64::from(r2) * 5;
        let s3 = u64::from(r3) * 5;
        let s4 = u64::from(r4) * 5;

        let (mut h0, mut h1, mut h2, mut h3, mut h4) = (0u64, 0u64, 0u64, 0u64, 0u64);
        for chunk in msg.chunks(16) {
            let mut block = [0u8; 17];
            block[..chunk.len()].copy_from_slice(chunk);
            block[chunk.len()] = 1;
            let hibit = u64::from(block[16]) << 24;

            h0 += u64::from(u32::from_le_bytes(block[0..4].try_into().unwrap()) & 0x03ff_ffff);
            h1 +=
                u64::from((u32::from_le_bytes(block[3..7].try_into().unwrap()) >> 2) & 0x03ff_ffff);
            h2 += u64::from(
                (u32::from_le_bytes(block[6..10].try_into().unwrap()) >> 4) & 0x03ff_ffff,
            );
            h3 += u64::from(
                (u32::from_le_bytes(block[9..13].try_into().unwrap()) >> 6) & 0x03ff_ffff,
            );
            h4 += u64::from(u32::from_le_bytes(block[12..16].try_into().unwrap()) >> 8) | hibit;

            let r0 = u64::from(r0);
            let r1 = u64::from(r1);
            let r2 = u64::from(r2);
            let r3 = u64::from(r3);
            let r4 = u64::from(r4);

            let d0 = u128::from(h0) * u128::from(r0)
                + u128::from(h1) * u128::from(s4)
                + u128::from(h2) * u128::from(s3)
                + u128::from(h3) * u128::from(s2)
                + u128::from(h4) * u128::from(s1);
            let d1 = u128::from(h0) * u128::from(r1)
                + u128::from(h1) * u128::from(r0)
                + u128::from(h2) * u128::from(s4)
                + u128::from(h3) * u128::from(s3)
                + u128::from(h4) * u128::from(s2);
            let d2 = u128::from(h0) * u128::from(r2)
                + u128::from(h1) * u128::from(r1)
                + u128::from(h2) * u128::from(r0)
                + u128::from(h3) * u128::from(s4)
                + u128::from(h4) * u128::from(s3);
            let d3 = u128::from(h0) * u128::from(r3)
                + u128::from(h1) * u128::from(r2)
                + u128::from(h2) * u128::from(r1)
                + u128::from(h3) * u128::from(r0)
                + u128::from(h4) * u128::from(s4);
            let d4 = u128::from(h0) * u128::from(r4)
                + u128::from(h1) * u128::from(r3)
                + u128::from(h2) * u128::from(r2)
                + u128::from(h3) * u128::from(r1)
                + u128::from(h4) * u128::from(r0);

            let mut c = (d0 >> 26) as u64;
            h0 = (d0 as u64) & 0x03ff_ffff;
            let d1 = d1 + u128::from(c);
            c = (d1 >> 26) as u64;
            h1 = (d1 as u64) & 0x03ff_ffff;
            let d2 = d2 + u128::from(c);
            c = (d2 >> 26) as u64;
            h2 = (d2 as u64) & 0x03ff_ffff;
            let d3 = d3 + u128::from(c);
            c = (d3 >> 26) as u64;
            h3 = (d3 as u64) & 0x03ff_ffff;
            let d4 = d4 + u128::from(c);
            c = (d4 >> 26) as u64;
            h4 = (d4 as u64) & 0x03ff_ffff;
            h0 += c * 5;
            c = h0 >> 26;
            h0 &= 0x03ff_ffff;
            h1 += c;
        }

        let mut c = h1 >> 26;
        h1 &= 0x03ff_ffff;
        h2 += c;
        c = h2 >> 26;
        h2 &= 0x03ff_ffff;
        h3 += c;
        c = h3 >> 26;
        h3 &= 0x03ff_ffff;
        h4 += c;
        c = h4 >> 26;
        h4 &= 0x03ff_ffff;
        h0 += c * 5;
        c = h0 >> 26;
        h0 &= 0x03ff_ffff;
        h1 += c;

        let mut g0 = h0 + 5;
        c = g0 >> 26;
        g0 &= 0x03ff_ffff;
        let mut g1 = h1 + c;
        c = g1 >> 26;
        g1 &= 0x03ff_ffff;
        let mut g2 = h2 + c;
        c = g2 >> 26;
        g2 &= 0x03ff_ffff;
        let mut g3 = h3 + c;
        c = g3 >> 26;
        g3 &= 0x03ff_ffff;
        let g4 = (h4 + c).wrapping_sub(1 << 26);

        let mask = (g4 >> 63).wrapping_sub(1);
        let h0 = (h0 & !mask) | (g0 & mask);
        let h1 = (h1 & !mask) | (g1 & mask);
        let h2 = (h2 & !mask) | (g2 & mask);
        let h3 = (h3 & !mask) | (g3 & mask);
        let h4 = (h4 & !mask) | (g4 & mask);

        let f0 = ((h0) | (h1 << 26)) as u32 as u64;
        let f1 = (((h1 >> 6) | (h2 << 20)) as u32) as u64;
        let f2 = (((h2 >> 12) | (h3 << 14)) as u32) as u64;
        let f3 = (((h3 >> 18) | (h4 << 8)) as u32) as u64;

        let k0 = u64::from(u32::from_le_bytes(key32[16..20].try_into().unwrap()));
        let k1 = u64::from(u32::from_le_bytes(key32[20..24].try_into().unwrap()));
        let k2 = u64::from(u32::from_le_bytes(key32[24..28].try_into().unwrap()));
        let k3 = u64::from(u32::from_le_bytes(key32[28..32].try_into().unwrap()));

        let f0 = f0 + k0;
        let f1 = f1 + k1 + (f0 >> 32);
        let f2 = f2 + k2 + (f1 >> 32);
        let f3 = f3 + k3 + (f2 >> 32);

        let mut tag = [0u8; 16];
        tag[0..4].copy_from_slice(&(f0 as u32).to_le_bytes());
        tag[4..8].copy_from_slice(&(f1 as u32).to_le_bytes());
        tag[8..12].copy_from_slice(&(f2 as u32).to_le_bytes());
        tag[12..16].copy_from_slice(&(f3 as u32).to_le_bytes());
        tag
    }

    fn encrypt_sync2_data_chunk(session: &Sync2Session, plaintext_zstd: &[u8]) -> Vec<u8> {
        let salt = [0x37u8; 32];
        let nonce = [0x48u8; 12];
        let msg_key = hkdf_sha256_32(&session.session_key, &salt, b"ZaloSyncMsgSecure");
        let otk_block = chacha20_block(&msg_key, 0, &nonce);
        let otk: [u8; 32] = otk_block[..32].try_into().unwrap();

        let mut ct = Vec::with_capacity(plaintext_zstd.len());
        for (counter, chunk) in (1u32..).zip(plaintext_zstd.chunks(64)) {
            let ks = chacha20_block(&msg_key, counter, &nonce);
            for (i, &b) in chunk.iter().enumerate() {
                ct.push(b ^ ks[i]);
            }
        }

        let mut aad = Vec::with_capacity(32 + 8 + 1 + 32);
        aad.extend_from_slice(&session.session_id);
        aad.extend_from_slice(&session.session_aad.to_le_bytes());
        aad.push(0x01);
        aad.extend_from_slice(&salt);

        let mut mac_input = Vec::new();
        mac_input.extend_from_slice(&aad);
        while !mac_input.len().is_multiple_of(16) {
            mac_input.push(0);
        }
        mac_input.extend_from_slice(&ct);
        while !mac_input.len().is_multiple_of(16) {
            mac_input.push(0);
        }
        mac_input.extend_from_slice(&(aad.len() as u64).to_le_bytes());
        mac_input.extend_from_slice(&(ct.len() as u64).to_le_bytes());

        let tag = poly1305_mac(&otk, &mac_input);
        let mut out = Vec::with_capacity(32 + 12 + ct.len() + 16);
        out.extend_from_slice(&salt);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        out.extend_from_slice(&tag);
        out
    }

    fn make_test_client_and_stopped_ws(base_url: Option<String>) -> (ZaloClient, WsHandle) {
        let mut login_info = LoginInfo {
            zpw_ws: vec!["ws://127.0.0.1:1".to_string()],
            send2me_id: "cloud_self".to_string(),
            ..Default::default()
        };
        if let Some(u) = base_url {
            login_info.zpw_service_map_v3.file = vec![u.clone()];
            login_info.zpw_service_map_v3.profile = vec![u.clone()];
            login_info.zpw_service_map_v3.group = vec![u];
        }
        let session = ZaloSession {
            uid: "10001".to_string(),
            imei: "test-imei-sync2".to_string(),
            secret_key: encode_b64_bytes(b"0123456789abcdef"),
            language: "vi".to_string(),
            user_agent: "ZaloTest".to_string(),
            api_version: ApiVersionInfo::default(),
            computer_name: "TEST-PC".to_string(),
            cookies: Vec::new(),
            login_info,
            server_info: ServerInfo::default(),
            zpw_chts_new: Vec::new(),
            zpw_ctrs_new: Vec::new(),
        };
        let client = ZaloClient::from_session(session).unwrap();
        let (ws, _rx) = client.connect_ws(false, false).unwrap();
        ws.stop();
        (client, ws)
    }

    #[test]
    fn sync2_message_conversion_maps_types_attachments_quotes_and_mentions() {
        let db = ZaloDb::open_in_memory().unwrap();
        db.upsert_users(&[
            DbUser {
                uid: "20002".into(),
                display_name: "Minh Anh".into(),
                ..Default::default()
            },
            DbUser {
                uid: "30003".into(),
                display_name: "Lan".into(),
                ..Default::default()
            },
        ])
        .unwrap();

        let mut g2n = HashMap::new();
        g2n.insert("gid_20002".to_string(), "20002".to_string());
        g2n.insert("gid_30003".to_string(), "30003".to_string());

        let text_msg = Sync2Message {
            sender_id: "0".into(),
            client_id: 1001,
            msg_status: 5,
            msg_type: 0,
            timestamp: 1_700_000_123,
            global_id: 900_001,
            content: "Chào @Lan nhé!".into(),
            meta: Some(Sync2MetaData {
                attachs: Vec::new(),
                mentions: vec![Sync2Mention {
                    uid: "gid_30003".into(),
                    pos: 5,
                    len: 4,
                    mention_type: 0,
                }],
                reference: Some(Sync2Reference {
                    ref_type: 2,
                    data: "ref_xyz".into(),
                }),
                quote: Some(Sync2Quote {
                    attach: String::new(),
                    owner_id: "gid_20002".into(),
                    ts: 1_700_000_100,
                    from_d: "Minh Anh".into(),
                    cli_msg_id: 999,
                    global_msg_id: 899_999,
                    msg: "Hôm nay họp mấy giờ?".into(),
                    cli_msg_type: 0,
                    ttl: Some(60_000),
                    partial_quote: None,
                }),
                property: Some(Sync2Property {
                    size: Some(14),
                    color: Some(0x112233),
                    prop_type: Some(1),
                    sub_type: Some(0),
                    ext: Some(r#"{"urgency":1}"#.into()),
                }),
                ttl: Some(30_000),
            }),
        };

        let db_text = sync2_message_to_db(&text_msg, "20002", thread_type::USER, "10001", &g2n, &db);
        assert!(db_text.is_self);
        assert_eq!(db_text.uid_from, "10001");
        assert_eq!(db_text.sender_name, "Bạn");
        assert_eq!(db_text.msg_type, "webchat");
        assert_eq!(db_text.content_text, "Chào @Lan nhé!");
        assert_eq!(db_text.ts, 1_700_000_123_000);
        assert_eq!(db_text.msg_id, "900001");
        assert_eq!(db_text.cli_msg_id, "1001");
        assert_eq!(db_text.ttl, 30_000);
        assert_eq!(db_text.delivery_state, delivery_state::SENT);
        let q = db_text.quote.as_ref().unwrap();
        assert_eq!(q.uid_from, "20002");
        assert_eq!(q.sender_name, "Minh Anh");
        assert_eq!(q.content_text, "Hôm nay họp mấy giờ?");
        assert_eq!(q.ts, 1_700_000_100_000);
        let extra: serde_json::Value = serde_json::from_str(&db_text.extra_json).unwrap();
        assert_eq!(extra["mentions"][0]["uid"], "30003");
        assert_eq!(extra["urgency"], 1);
        assert_eq!(extra["reference"]["data"], "ref_xyz");

        let photo_msg = Sync2Message {
            sender_id: "gid_20002".into(),
            client_id: 1002,
            msg_status: 1,
            msg_type: 3,
            timestamp: 1_700_000_200_000,
            global_id: 900_002,
            content: "Ảnh chụp màn hình".into(),
            meta: Some(Sync2MetaData {
                attachs: vec![Sync2Attach {
                    href: Some("https://cdn.example/photo.jpg".into()),
                    thumb: Some("https://cdn.example/thumb.jpg".into()),
                    params: Some(r#"{"width":1280,"height":720}"#.into()),
                    ..Default::default()
                }],
                ..Default::default()
            }),
        };
        let db_photo =
            sync2_message_to_db(&photo_msg, "20002", thread_type::USER, "10001", &g2n, &db);
        assert!(!db_photo.is_self);
        assert_eq!(db_photo.uid_from, "20002");
        assert_eq!(db_photo.sender_name, "Minh Anh");
        assert_eq!(db_photo.msg_type, "chat.photo");
        assert_eq!(db_photo.content_text, "[Hình ảnh] Ảnh chụp màn hình");
        assert_eq!(db_photo.delivery_state, delivery_state::DELIVERED);
        let parsed_photo = crate::state::parse_message_attachment(&db_photo);
        assert_eq!(parsed_photo.kind, crate::state::AttachmentRenderKind::Image);
        assert_eq!(parsed_photo.url, "https://cdn.example/photo.jpg");
        assert_eq!(parsed_photo.width, 1280);

        let file_msg = Sync2Message {
            sender_id: "gid_20002".into(),
            client_id: 1003,
            msg_status: 1,
            msg_type: 22,
            timestamp: 1_700_000_250_000,
            global_id: 900_003,
            content: String::new(),
            meta: Some(Sync2MetaData {
                attachs: vec![Sync2Attach {
                    title: Some("bao-cao.pdf".into()),
                    href: Some("https://cdn.example/bao-cao.pdf".into()),
                    params: Some(r#"{"fileSize":4096,"fileExt":"pdf"}"#.into()),
                    ..Default::default()
                }],
                ..Default::default()
            }),
        };
        let db_file = sync2_message_to_db(&file_msg, "20002", thread_type::USER, "10001", &g2n, &db);
        assert_eq!(db_file.msg_type, "share.file");
        assert_eq!(db_file.content_text, "[Tệp] bao-cao.pdf");
        let parsed_file = crate::state::parse_message_attachment(&db_file);
        assert_eq!(parsed_file.kind, crate::state::AttachmentRenderKind::File);
        assert_eq!(parsed_file.file_size, 4096);

        let undo_msg = Sync2Message {
            sender_id: "gid_20002".into(),
            client_id: 1004,
            msg_status: 1,
            msg_type: 36,
            timestamp: 1_700_000_260_000,
            global_id: 900_004,
            content: String::new(),
            meta: None,
        };
        let db_undo = sync2_message_to_db(&undo_msg, "20002", thread_type::USER, "10001", &g2n, &db);
        assert!(db_undo.is_recalled);
        assert_eq!(db_undo.msg_type, "chat.undo");
        assert_eq!(db_undo.content_text, "Tin nhắn đã được thu hồi");

        let del_msg = Sync2Message {
            sender_id: "gid_20002".into(),
            client_id: 1005,
            msg_status: 1,
            msg_type: 33,
            timestamp: 1_700_000_270_000,
            global_id: 900_005,
            content: String::new(),
            meta: None,
        };
        let db_del = sync2_message_to_db(&del_msg, "20002", thread_type::USER, "10001", &g2n, &db);
        assert!(db_del.is_deleted);
        assert_eq!(db_del.msg_type, "chat.delete");
        assert_eq!(db_del.content_text, "[Tin nhắn đã bị xóa]");
    }

    #[tokio::test]
    async fn out_of_order_upload_batch_queues_until_metadata_arrives_and_drains_end_to_end() {
        let bob_ik = EcKeyPair {
            pub_key: hex_arr33(BOB_IK_PUB_HEX),
            priv_key: hex_arr32(BOB_IK_PRIV_HEX),
        };
        let bob_ek = EcKeyPair {
            pub_key: hex_arr33(BOB_EK_PUB_HEX),
            priv_key: hex_arr32(BOB_EK_PRIV_HEX),
        };
        let meta_ct = decode_hex(META_CT_HEX);
        let decrypted_meta = decrypt_metadata_chunk(&meta_ct, &bob_ik, &bob_ek).unwrap();

        let mut msg_pb = Vec::new();
        write_proto_bytes(&mut msg_pb, 1, b"20002");
        write_proto_varint(&mut msg_pb, 2, 55_001);
        write_proto_varint(&mut msg_pb, 3, 5);
        write_proto_varint(&mut msg_pb, 4, 0);
        write_proto_varint(&mut msg_pb, 5, 1_700_000_333_000);
        write_proto_bytes(&mut msg_pb, 6, b"888777666");
        write_proto_bytes(&mut msg_pb, 7, b"Tin nh\xe1\xba\xafn \xc4\x91\xe1\xbb\x93ng b\xe1\xbb\x99 th\xe1\xbb\xb1c t\xe1\xba\xbf");

        let mut part_pb = Vec::new();
        write_proto_bytes(&mut part_pb, 1, b"20002");
        write_proto_bytes(&mut part_pb, 2, &msg_pb);

        let mut chunk_pb = Vec::new();
        write_proto_varint(&mut chunk_pb, 1, 1);
        write_proto_bytes(&mut chunk_pb, 2, &part_pb);

        let zstd_bytes = wrap_zstd_raw_frame(&chunk_pb);
        let encrypted_msg_chunk = encrypt_sync2_data_chunk(&decrypted_meta.session, &zstd_bytes);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let meta_body = Arc::new(meta_ct);
        let msg_body = Arc::new(encrypted_msg_chunk);
        let srv = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let body: &[u8] = if path.starts_with("/meta") {
                    meta_body.as_slice()
                } else {
                    msg_body.as_slice()
                };
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                sock.write_all(hdr.as_bytes()).await.unwrap();
                sock.write_all(body).await.unwrap();
                sock.flush().await.unwrap();
            }
        });

        let db = ZaloDb::open_in_memory().unwrap();
        db.set_kv(SYNC2_IDENTITY_KV_KEY, &sync2_keypair_to_priv32_b64(&bob_ik))
            .unwrap();
        db.upsert_users(&[DbUser {
            uid: "20002".into(),
            display_name: "An".into(),
            ..Default::default()
        }])
        .unwrap();

        let (client, ws) = make_test_client_and_stopped_ws(None);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let coord = MobileSyncCoordinator::new(db.clone(), client, ws, tx);

        let sync_id = "sync_ooo_test".to_string();
        {
            let mut st = coord.inner.state.lock().unwrap();
            st.generation = 1;
            let now = Instant::now();
            st.active = Some(ActiveSyncSession {
                sync_id: sync_id.clone(),
                ek: bob_ek,
                ik: bob_ik,
                sync_type: SYNC2_SYNC_FULL,
                stage: SyncStage::Message,
                target_thread: None,
                session: None,
                pending_message_batches: Vec::new(),
                started_at: now,
                last_activity_at: now,
                last_synced_at_ms: 0,
                stage_started_ms: 1_700_000_400_000,
                stage_batches_done: 0,
                stage_batches_total: 0,
                has_received_metadata: false,
                stage_end_signaled: false,
                global_to_noise: HashMap::new(),
                noise_to_global: HashMap::new(),
                group_conv_ids: HashSet::new(),
                group_global_to_local: HashMap::new(),
                group_local_to_global: HashMap::new(),
                seen_batch_indices: HashSet::new(),
                completed_batch_indices: HashSet::new(),
                stage2_pending_chunks: VecDeque::new(),
                stage2_chunks_done: 0,
                stage2_chunks_total: 0,
                next_ussidx: 1,
            });
            st.progress.phase = MobileSyncPhase::DownloadingMessages;
            st.progress.sync_id = Some(sync_id.clone());
        }

        // Send batchType=1 BEFORE batchType=2 arrives -> must queue without decrypting yet.
        coord
            .handle_control_event(
                "transfer_sync2",
                "upload_batch",
                &sync_id,
                0,
                &serde_json::json!({
                    "syncId": sync_id,
                    "batchType": 1,
                    "url": format!("http://{addr}/msg_batch"),
                    "isLast": true,
                }),
            )
            .await
            .unwrap();

        {
            let st = coord.inner.state.lock().unwrap();
            let active = st.active.as_ref().unwrap();
            assert!(active.session.is_none());
            assert_eq!(active.pending_message_batches.len(), 1);
        }
        assert!(
            db.get_messages("20002", thread_type::USER, 50, None)
                .unwrap()
                .is_empty()
        );

        // Now deliver batchType=2 metadata chunk -> must decrypt metadata, drain queue, and import message!
        coord
            .handle_control_event(
                "transfer_sync2",
                "upload_batch",
                &sync_id,
                0,
                &serde_json::json!({
                    "syncId": sync_id,
                    "batchType": 2,
                    "url": format!("http://{addr}/meta"),
                }),
            )
            .await
            .unwrap();

        let _ = srv.await;

        let msgs = db
            .get_messages("20002", thread_type::USER, 50, None)
            .unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].msg_id, "888777666");
        assert_eq!(msgs[0].cli_msg_id, "55001");
        assert_eq!(msgs[0].content_text, "Tin nhắn đồng bộ thực tế");
        assert_eq!(msgs[0].sender_name, "An");

        let progress = coord.current_progress();
        assert_eq!(progress.phase, MobileSyncPhase::Completed);
        assert_eq!(progress.messages_imported, 1);
        assert_eq!(load_last_synced_at_ms(&db), 1_700_000_400_000);

        let mut saw_batch_imported = false;
        let mut saw_completed_progress = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                AppEvent::MobileSyncBatchImported {
                    thread_key,
                    new_messages_count,
                    ..
                } if thread_key == Some(ThreadKey::user("20002")) && new_messages_count == 1 => {
                    saw_batch_imported = true;
                }
                AppEvent::MobileSyncProgressUpdated(p) if p.phase == MobileSyncPhase::Completed => {
                    saw_completed_progress = true;
                }
                _ => {}
            }
        }
        assert!(saw_batch_imported);
        assert!(saw_completed_progress);
    }

    #[tokio::test]
    async fn transfer_status_handles_all_codes_1_through_10_plus_errors_and_cancel() {
        let db = ZaloDb::open_in_memory().unwrap();
        let (client, ws) = make_test_client_and_stopped_ws(None);
        let (tx, _rx) = mpsc::unbounded_channel();
        let coord = MobileSyncCoordinator::new(db, client, ws, tx);

        let seed_session = |coord: &MobileSyncCoordinator, sid: &str, has_meta: bool| {
            let mut st = coord.inner.state.lock().unwrap();
            st.generation += 1;
            let now = Instant::now();
            st.active = Some(ActiveSyncSession {
                sync_id: sid.to_string(),
                ek: generate_random_key_pair(),
                ik: generate_random_key_pair(),
                sync_type: SYNC2_SYNC_FULL,
                stage: SyncStage::Message,
                target_thread: None,
                session: None,
                pending_message_batches: Vec::new(),
                started_at: now,
                last_activity_at: now,
                last_synced_at_ms: 0,
                stage_started_ms: 1_700_000_500_000,
                stage_batches_done: usize::from(has_meta),
                stage_batches_total: 0,
                has_received_metadata: has_meta,
                stage_end_signaled: false,
                global_to_noise: HashMap::new(),
                noise_to_global: HashMap::new(),
                group_conv_ids: HashSet::new(),
                group_global_to_local: HashMap::new(),
                group_local_to_global: HashMap::new(),
                seen_batch_indices: HashSet::new(),
                completed_batch_indices: HashSet::new(),
                stage2_pending_chunks: VecDeque::new(),
                stage2_chunks_done: 0,
                stage2_chunks_total: 0,
                next_ussidx: 1,
            });
            st.progress = MobileSyncProgress {
                phase: MobileSyncPhase::WaitingMobileWakeup,
                sync_id: Some(sid.to_string()),
                can_wake_mobile: true,
                ..Default::default()
            };
        };

        seed_session(&coord, "s_non_terminal", false);

        // 3: WaitingConfirm
        coord
            .handle_control_event(
                "transfer_sync2",
                "transfer_status",
                "s_non_terminal",
                3,
                &serde_json::json!({ "syncId": "s_non_terminal", "status": 3 }),
            )
            .await
            .unwrap();
        let p3 = coord.current_progress();
        assert_eq!(p3.phase, MobileSyncPhase::WaitingMobileConfirm);
        assert_eq!(p3.transfer_status, Some(3));
        assert!(p3.can_wake_mobile);

        // 2: Idle before metadata arrives -> WaitingMobileWakeup
        coord
            .handle_control_event(
                "transfer_sync2",
                "transfer_status",
                "s_non_terminal",
                2,
                &serde_json::json!({ "syncId": "s_non_terminal", "status": 2 }),
            )
            .await
            .unwrap();
        let p2_wait = coord.current_progress();
        assert_eq!(p2_wait.phase, MobileSyncPhase::WaitingMobileWakeup);
        assert_eq!(p2_wait.transfer_status, Some(2));
        assert!(p2_wait.can_wake_mobile);

        // 4: Confirmed
        coord
            .handle_control_event(
                "transfer_sync2",
                "transfer_status",
                "s_non_terminal",
                4,
                &serde_json::json!({ "syncId": "s_non_terminal", "status": 4 }),
            )
            .await
            .unwrap();
        let p4 = coord.current_progress();
        assert_eq!(p4.phase, MobileSyncPhase::DownloadingMessages);
        assert_eq!(p4.transfer_status, Some(4));
        assert!(!p4.can_wake_mobile);

        // 5: BypassConfirmed
        seed_session(&coord, "s_bypass", false);
        coord
            .handle_control_event(
                "transfer_sync2",
                "transfer_status",
                "s_bypass",
                5,
                &serde_json::json!({ "syncId": "s_bypass", "status": 5 }),
            )
            .await
            .unwrap();
        let p5 = coord.current_progress();
        assert_eq!(p5.phase, MobileSyncPhase::DownloadingMessages);
        assert_eq!(p5.transfer_status, Some(5));

        // 1: Active
        coord
            .handle_control_event(
                "transfer_sync2",
                "transfer_status",
                "s_bypass",
                1,
                &serde_json::json!({ "syncId": "s_bypass", "status": 1 }),
            )
            .await
            .unwrap();
        let p1 = coord.current_progress();
        assert_eq!(p1.phase, MobileSyncPhase::DownloadingMessages);
        assert_eq!(p1.transfer_status, Some(1));
        assert!(!p1.can_wake_mobile);

        // 2: Idle after metadata before end signaled -> stays running
        seed_session(&coord, "s_idle_wait", true);
        coord
            .handle_control_event(
                "transfer_sync2",
                "transfer_status",
                "s_idle_wait",
                2,
                &serde_json::json!({ "syncId": "s_idle_wait", "status": 2 }),
            )
            .await
            .unwrap();
        let p2_still_running = coord.current_progress();
        assert!(p2_still_running.phase.is_running());
        assert!(p2_still_running.can_wake_mobile);

        // 2: Idle after metadata and stage_end_signaled -> completes stage
        seed_session(&coord, "s_idle_done", true);
        if let Some(active) = coord.inner.state.lock().unwrap().active.as_mut() {
            active.stage_end_signaled = true;
        }
        coord
            .handle_control_event(
                "transfer_sync2",
                "transfer_status",
                "s_idle_done",
                2,
                &serde_json::json!({ "syncId": "s_idle_done", "status": 2 }),
            )
            .await
            .unwrap();
        assert_eq!(coord.current_progress().phase, MobileSyncPhase::Completed);

        // 6..=10 terminal codes
        let terminal_cases = [
            (6, MobileSyncPhase::Failed, false),
            (7, MobileSyncPhase::Cancelled, false),
            (8, MobileSyncPhase::Failed, true),
            (9, MobileSyncPhase::Failed, false),
            (10, MobileSyncPhase::Failed, false),
        ];
        for (code, expected_phase, expected_wake) in terminal_cases {
            let sid = format!("s_term_{code}");
            seed_session(&coord, &sid, false);
            coord
                .handle_control_event(
                    "transfer_sync2",
                    "transfer_status",
                    &sid,
                    code,
                    &serde_json::json!({ "syncId": sid, "status": code }),
                )
                .await
                .unwrap();
            let p = coord.current_progress();
            assert_eq!(p.phase, expected_phase, "code {code}");
            assert_eq!(p.transfer_status, Some(i64::from(code)));
            assert_eq!(p.can_wake_mobile, expected_wake);
            assert!(coord.inner.state.lock().unwrap().active.is_none());
        }

        // transfer_error sanitizes internal jargon
        seed_session(&coord, "s_err", false);
        coord
            .handle_control_event(
                "transfer_sync2",
                "transfer_error",
                "s_err",
                0,
                &serde_json::json!({ "syncId": "s_err", "message": "Sync2 X3DH failed" }),
            )
            .await
            .unwrap();
        let perr = coord.current_progress();
        assert_eq!(perr.phase, MobileSyncPhase::Failed);
        assert!(!perr.error_message.as_deref().unwrap().contains("Sync2"));
        assert!(!perr.error_message.as_deref().unwrap().contains("X3DH"));

        // cancel() resets active session immediately
        seed_session(&coord, "s_cancel", false);
        coord.cancel().await.unwrap();
        assert_eq!(coord.current_progress().phase, MobileSyncPhase::Cancelled);
        assert!(coord.inner.state.lock().unwrap().active.is_none());

        // watchdog expires when elapsed exceeds limit
        seed_session(&coord, "s_wd", false);
        coord
            .check_watchdog_with_limits(Duration::ZERO, Duration::ZERO)
            .await;
        assert_eq!(coord.current_progress().phase, MobileSyncPhase::Failed);
        assert!(coord.inner.state.lock().unwrap().active.is_none());
    }

    async fn spawn_mock_sync2_http_server(
        expected_requests: usize,
        encrypt_response: serde_json::Value,
    ) -> (
        std::net::SocketAddr,
        Arc<StdMutex<Vec<(String, serde_json::Value)>>>,
        tokio::task::JoinHandle<()>,
    ) {
        let key_b64 = encode_b64_bytes(b"0123456789abcdef");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let captured_requests: Arc<StdMutex<Vec<(String, serde_json::Value)>>> =
            Arc::new(StdMutex::new(Vec::new()));
        let cap_srv = Arc::clone(&captured_requests);

        let srv = tokio::spawn(async move {
            for _ in 0..expected_requests {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut raw_buf = Vec::with_capacity(4096);
                let mut chunk = [0u8; 4096];
                let mut expected_total: Option<usize> = None;
                loop {
                    let n = sock.read(&mut chunk).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    raw_buf.extend_from_slice(&chunk[..n]);
                    if expected_total.is_none()
                        && let Some(hdr_end) = raw_buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        let hdr_text = String::from_utf8_lossy(&raw_buf[..hdr_end]);
                        let content_len = hdr_text
                            .lines()
                            .find_map(|line| {
                                let (name, val) = line.split_once(':')?;
                                name.trim()
                                    .eq_ignore_ascii_case("Content-Length")
                                    .then(|| val.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        expected_total = Some(hdr_end + 4 + content_len);
                    }
                    if let Some(total) = expected_total
                        && raw_buf.len() >= total
                    {
                        break;
                    }
                }

                let raw = String::from_utf8_lossy(&raw_buf);
                let (hdr_part, body_part) = raw.split_once("\r\n\r\n").unwrap_or((raw.as_ref(), ""));
                let pq = hdr_part
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (path, query) = pq.split_once('?').unwrap_or((pq, ""));
                let mut params_map = HashMap::new();
                for src in [query, body_part] {
                    for pair in src.split('&') {
                        if let Some((k, v)) = pair.split_once('=') {
                            params_map.insert(k.to_string(), percent_decode_str_test(v));
                        }
                    }
                }
                let decoded_params = params_map
                    .get("params")
                    .and_then(|enc| zalo_proto::crypto::decode_aes(&key_b64, enc).ok())
                    .and_then(|pt| serde_json::from_str::<serde_json::Value>(&pt).ok())
                    .unwrap_or_else(|| serde_json::json!(params_map));

                cap_srv
                    .lock()
                    .unwrap()
                    .push((path.to_string(), decoded_params));

                let data_json = match path {
                    "/api/transfer-sync-v2/request-sync" => serde_json::json!({ "status": 0 }),
                    "/api/gid/decrypt" => serde_json::json!({ "gid_20002": "20002" }),
                    "/api/social/friend/getprofiles/v2" => serde_json::json!({
                        "phonebook_version": 1,
                        "unchanged_profiles": {},
                        "changed_profiles": {
                            "20002": {
                                "userId": "20002",
                                "displayName": "Nguyễn Văn An"
                            }
                        }
                    }),
                    "/api/gid/encrypt" => encrypt_response.clone(),
                    "/api/group/getmg-v2" => serde_json::json!({
                        "removedsGroup": [],
                        "unchangedsGroup": [],
                        "gridInfoMap": {
                            "3012111592576354425": {
                                "groupId": "3012111592576354425",
                                "name": "Nhóm test",
                                "globalId": "group_gid_3012"
                            }
                        }
                    }),
                    other => panic!("unexpected path: {other}"),
                };
                let inner = serde_json::json!({
                    "error_code": 0,
                    "error_message": "",
                    "data": data_json,
                });
                let outer = serde_json::json!({
                    "error_code": 0,
                    "error_message": "",
                    "data": zalo_proto::crypto::encode_aes(&key_b64, &inner.to_string()).unwrap(),
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    outer.len(),
                    outer
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
                sock.flush().await.unwrap();
            }
        });

        (addr, captured_requests, srv)
    }

    #[tokio::test]
    async fn full_sync_http_fallback_translates_ids_and_completes_two_stages() {
        // 1: Stage 1 request-sync, 2: decrypt_global_noise_ids, 3: get_user_info, 4: encrypt_global_noise_ids, 5: Stage 2 request-sync
        let (addr, captured_requests, srv) =
            spawn_mock_sync2_http_server(5, serde_json::json!({ "40004": "gid_40004" })).await;

        let db = ZaloDb::open_in_memory().unwrap();
        db.upsert_users(&[DbUser {
            uid: "40004".into(),
            display_name: "Cường".into(),
            ..Default::default()
        }])
        .unwrap();
        db.upsert_conversation_if_missing(&DbConversation {
            thread_id: "40004".into(),
            thread_type: thread_type::USER,
            title: "Cường".into(),
            last_msg_ts: 1_700_000_050_000,
            updated_at: 1_700_000_050_000,
            ..Default::default()
        })
        .unwrap();

        let (client, ws) = make_test_client_and_stopped_ws(Some(format!("http://{addr}")));
        let (tx, _rx) = mpsc::unbounded_channel();
        let coord = MobileSyncCoordinator::new(db.clone(), client, ws, tx);

        coord.start_full_sync().await.unwrap();
        let stage1_sid = coord.current_progress().sync_id.unwrap();

        let bob_ik = EcKeyPair {
            pub_key: hex_arr33(BOB_IK_PUB_HEX),
            priv_key: hex_arr32(BOB_IK_PRIV_HEX),
        };
        let bob_ek = EcKeyPair {
            pub_key: hex_arr33(BOB_EK_PUB_HEX),
            priv_key: hex_arr32(BOB_EK_PRIV_HEX),
        };
        let meta_ct = decode_hex(META_CT_HEX);
        let session = decrypt_metadata_chunk(&meta_ct, &bob_ik, &bob_ek)
            .unwrap()
            .session;

        // Inject deterministic session into Stage 1 to test conversation import + Stage 2 transition.
        {
            let mut st = coord.inner.state.lock().unwrap();
            let active = st.active.as_mut().unwrap();
            active.session = Some(session.clone());
            active.has_received_metadata = true;
        }

        let mut conv_pb = Vec::new();
        write_proto_bytes(&mut conv_pb, 1, b"gid_20002");
        write_proto_varint(&mut conv_pb, 2, 1);
        write_proto_varint(&mut conv_pb, 3, 0);
        write_proto_varint(&mut conv_pb, 4, 1_700_000_111_000);
        write_proto_bytes(&mut conv_pb, 5, b"12345");
        let mut conv_chunk_pb = Vec::new();
        write_proto_varint(&mut conv_chunk_pb, 1, 1);
        write_proto_bytes(&mut conv_chunk_pb, 2, &conv_pb);
        let conv_enc = encrypt_sync2_data_chunk(&session, &wrap_zstd_raw_frame(&conv_chunk_pb));

        coord
            .handle_control_event(
                "transfer_sync2",
                "upload_batch",
                &stage1_sid,
                0,
                &serde_json::json!({
                    "syncId": stage1_sid,
                    "batchType": 1,
                    "data": encode_b64_bytes(&conv_enc),
                    "isLast": true,
                }),
            )
            .await
            .unwrap();

        let conv = db
            .get_conversation("20002", thread_type::USER)
            .unwrap()
            .expect("conversation must be imported with decrypted noise UID");
        assert_eq!(conv.last_msg_id, "12345");
        let hydrated = db
            .get_user("20002")
            .unwrap()
            .expect("missing user profile must be hydrated");
        assert_eq!(hydrated.display_name, "Nguyễn Văn An");

        let p_stage2 = coord.current_progress();
        assert_eq!(p_stage2.phase, MobileSyncPhase::DownloadingMessages);
        let stage2_sid = p_stage2.sync_id.unwrap();
        assert_ne!(stage2_sid, stage1_sid);

        let _ = srv.await;
        let reqs = captured_requests.lock().unwrap();
        assert_eq!(reqs.len(), 5);
        assert_eq!(reqs[0].0, "/api/transfer-sync-v2/request-sync");
        assert_eq!(reqs[1].0, "/api/gid/decrypt");
        assert_eq!(reqs[2].0, "/api/social/friend/getprofiles/v2");
        assert_eq!(reqs[3].0, "/api/gid/encrypt");
        assert_eq!(reqs[4].0, "/api/transfer-sync-v2/request-sync");
        let stage1_payload: serde_json::Value =
            serde_json::from_str(reqs[0].1["data"].as_str().unwrap()).unwrap();
        assert_eq!(stage1_payload["tempKey"], "");
        assert_eq!(stage1_payload["req"]["priority"], 0);
        assert_eq!(stage1_payload["ussidx"], 0);

        let stage2_data_str = reqs[4].1["data"].as_str().unwrap();
        assert!(stage2_data_str.contains("oneone/gid_20002"));
        assert!(stage2_data_str.contains("oneone/gid_40004"));
        let stage2_payload: serde_json::Value = serde_json::from_str(stage2_data_str).unwrap();
        assert_eq!(stage2_payload["syncType"], 0);
        assert_eq!(stage2_payload["tempKey"], "");
        assert_eq!(stage2_payload["ussidx"], 1);
        assert_eq!(stage2_payload["req"]["priority"], 0);
        assert_eq!(stage2_payload["req"]["batchSize"], 2000);
        assert_eq!(stage2_payload["req"]["queries"][0]["limit"], 200);
    }

    #[tokio::test]
    async fn start_conversation_sync_uses_full_sync_type_and_backfills_before_oldest_when_at_threshold() {
        let (addr, captured_requests, srv) =
            spawn_mock_sync2_http_server(4, serde_json::json!({ "20002": "gid_20002" })).await;

        let seed_messages = |db: &ZaloDb, prefix: &str, count: usize| {
            let msgs: Vec<DbMessage> = (0..count)
                .map(|i| DbMessage {
                    thread_id: "20002".into(),
                    thread_type: thread_type::USER,
                    cli_msg_id: format!("{prefix}_{i}"),
                    msg_id: format!("{}", 10_000 + i),
                    ts: 1_700_000_100_000 + (i as i64) * 1_000,
                    content_text: format!("msg {i}"),
                    content_json: "{}".into(),
                    ..Default::default()
                })
                .collect();
            db.upsert_messages_batch(&msgs).unwrap();
        };

        // Case 1: < 150 local messages -> query `to` uses current timestamp.
        let db1 = ZaloDb::open_in_memory().unwrap();
        seed_messages(&db1, "c1", 149);
        let (client1, ws1) = make_test_client_and_stopped_ws(Some(format!("http://{addr}")));
        let (tx1, _rx1) = mpsc::unbounded_channel();
        let coord1 = MobileSyncCoordinator::new(db1, client1, ws1, tx1);
        let pre_call_now_ms = Utc::now().timestamp_millis().max(0) as u64;
        coord1
            .start_conversation_sync(ThreadKey::user("20002"))
            .await
            .unwrap();
        let p1 = coord1.current_progress();
        assert_eq!(p1.phase, MobileSyncPhase::SyncingThread);
        assert_eq!(p1.sync_type, i32::from(SYNC2_SYNC_FULL));

        // Case 2: >= 150 local messages -> query `to` backfills up to `oldest_ts - 1`.
        let db2 = ZaloDb::open_in_memory().unwrap();
        seed_messages(&db2, "c2", 150);
        let (client2, ws2) = make_test_client_and_stopped_ws(Some(format!("http://{addr}")));
        let (tx2, _rx2) = mpsc::unbounded_channel();
        let coord2 = MobileSyncCoordinator::new(db2, client2, ws2, tx2);
        coord2
            .start_conversation_sync(ThreadKey::user("20002"))
            .await
            .unwrap();
        let p2 = coord2.current_progress();
        assert_eq!(p2.phase, MobileSyncPhase::SyncingThread);
        assert_eq!(p2.sync_type, i32::from(SYNC2_SYNC_FULL));

        srv.await.unwrap();
        let reqs = captured_requests.lock().unwrap();
        assert_eq!(reqs.len(), 4);
        assert_eq!(reqs[0].0, "/api/gid/encrypt");
        assert_eq!(reqs[1].0, "/api/transfer-sync-v2/request-sync");
        assert_eq!(reqs[2].0, "/api/gid/encrypt");
        assert_eq!(reqs[3].0, "/api/transfer-sync-v2/request-sync");

        let payload1: serde_json::Value =
            serde_json::from_str(reqs[1].1["data"].as_str().unwrap()).unwrap();
        assert_eq!(payload1["syncType"], 0);
        assert_eq!(payload1["tempKey"], "");
        assert_eq!(payload1["ussidx"], 0);
        assert_eq!(payload1["req"]["type"], "message");
        assert_eq!(payload1["req"]["priority"], 0);
        assert_eq!(payload1["req"]["batchSize"], 2000);
        assert_eq!(payload1["req"]["queries"][0]["partition"], "oneone/gid_20002");
        assert_eq!(payload1["req"]["queries"][0]["from"], 0);
        assert_eq!(payload1["req"]["queries"][0]["limit"], 500);
        let to1 = payload1["req"]["queries"][0]["to"].as_u64().unwrap();
        assert!(to1 >= pre_call_now_ms);

        let payload2: serde_json::Value =
            serde_json::from_str(reqs[3].1["data"].as_str().unwrap()).unwrap();
        assert_eq!(payload2["syncType"], 0);
        assert_eq!(payload2["tempKey"], "");
        assert_eq!(payload2["ussidx"], 0);
        assert_eq!(payload2["req"]["type"], "message");
        assert_eq!(payload2["req"]["priority"], 0);
        assert_eq!(payload2["req"]["batchSize"], 2000);
        assert_eq!(payload2["req"]["queries"][0]["partition"], "oneone/gid_20002");
        assert_eq!(payload2["req"]["queries"][0]["from"], 0);
        assert_eq!(payload2["req"]["queries"][0]["limit"], 500);
        assert_eq!(payload2["req"]["queries"][0]["to"], 1_700_000_099_999u64);
    }

    #[tokio::test]
    async fn start_conversation_sync_group_resolves_global_id_and_uses_group_partition() {
        let (addr, captured_requests, srv) =
            spawn_mock_sync2_http_server(2, serde_json::json!({})).await;

        let db = ZaloDb::open_in_memory().unwrap();
        let (client, ws) = make_test_client_and_stopped_ws(Some(format!("http://{addr}")));
        let (tx, _rx) = mpsc::unbounded_channel();
        let coord = MobileSyncCoordinator::new(db.clone(), client, ws, tx);

        coord
            .start_conversation_sync(ThreadKey::group("3012111592576354425"))
            .await
            .unwrap();

        let progress = coord.current_progress();
        assert_eq!(progress.phase, MobileSyncPhase::SyncingThread);
        assert_eq!(
            progress.target_thread,
            Some(ThreadKey::group("3012111592576354425"))
        );
        {
            let st = coord.inner.state.lock().unwrap();
            let active = st.active.as_ref().unwrap();
            assert_eq!(
                active
                    .group_local_to_global
                    .get("3012111592576354425")
                    .map(String::as_str),
                Some("group_gid_3012")
            );
            assert_eq!(
                active
                    .group_global_to_local
                    .get("group_gid_3012")
                    .map(String::as_str),
                Some("3012111592576354425")
            );
        }

        srv.await.unwrap();
        {
            let reqs = captured_requests.lock().unwrap();
            assert_eq!(reqs.len(), 2);
            assert_eq!(reqs[0].0, "/api/group/getmg-v2");
            assert_eq!(reqs[1].0, "/api/transfer-sync-v2/request-sync");

            let payload: serde_json::Value =
                serde_json::from_str(reqs[1].1["data"].as_str().unwrap()).unwrap();
            assert_eq!(payload["syncType"], 0);
            assert_eq!(payload["tempKey"], "");
            assert_eq!(payload["ussidx"], 0);
            assert_eq!(payload["req"]["type"], "message");
            assert_eq!(payload["req"]["priority"], 0);
            assert_eq!(
                payload["req"]["queries"][0]["partition"],
                "group/group_gid_3012"
            );
            assert_eq!(payload["req"]["queries"][0]["limit"], 500);
        }

        let (no_srv_client, no_srv_ws) = make_test_client_and_stopped_ws(None);
        let (tx2, _rx2) = mpsc::unbounded_channel();
        let coord2 = MobileSyncCoordinator::new(db, no_srv_client, no_srv_ws, tx2);
        let err = coord2
            .start_conversation_sync(ThreadKey::group("999999999"))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Không lấy được thông tin nhóm"));
    }

    #[tokio::test]
    async fn upload_batch_parses_official_msg_url_idx_and_handles_nonzero_err() {
        let parsed = parse_single_upload_batch(&serde_json::json!({
            "msgUrl": "https://cdn.zalo.me/sync2/batch0.bin",
            "url": "https://ignored.example/fallback",
            "idx": 2,
            "batchIndex": 99,
            "batchType": 1,
            "isLast": true
        }))
        .unwrap();
        assert_eq!(
            parsed.url.as_deref(),
            Some("https://cdn.zalo.me/sync2/batch0.bin")
        );
        assert_eq!(parsed.batch_index, Some(2));
        assert_eq!(parsed.batch_type, SYNC2_BATCH_MESSAGE);
        assert!(parsed.is_last);

        let parsed_snake = parse_single_upload_batch(&serde_json::json!({
            "msg_url": "https://cdn.zalo.me/sync2/batch1.bin",
            "idx": 0
        }))
        .unwrap();
        assert_eq!(
            parsed_snake.url.as_deref(),
            Some("https://cdn.zalo.me/sync2/batch1.bin")
        );
        assert_eq!(parsed_snake.batch_index, Some(0));

        let db = ZaloDb::open_in_memory().unwrap();
        let (client, ws) = make_test_client_and_stopped_ws(None);
        let (tx, _rx) = mpsc::unbounded_channel();
        let coord = MobileSyncCoordinator::new(db.clone(), client, ws, tx);

        let bob_ik = EcKeyPair {
            pub_key: hex_arr33(BOB_IK_PUB_HEX),
            priv_key: hex_arr32(BOB_IK_PRIV_HEX),
        };
        let bob_ek = EcKeyPair {
            pub_key: hex_arr33(BOB_EK_PUB_HEX),
            priv_key: hex_arr32(BOB_EK_PRIV_HEX),
        };
        let session = decrypt_metadata_chunk(&decode_hex(META_CT_HEX), &bob_ik, &bob_ek)
            .unwrap()
            .session;

        let make_msg_b64 = |gid: &[u8], cid: u64, body: &[u8]| -> String {
            let mut msg_pb = Vec::new();
            write_proto_bytes(&mut msg_pb, 1, b"20002");
            write_proto_varint(&mut msg_pb, 2, cid);
            write_proto_varint(&mut msg_pb, 3, 5);
            write_proto_varint(&mut msg_pb, 4, 0);
            write_proto_varint(&mut msg_pb, 5, 1_700_000_333_000 + cid);
            write_proto_bytes(&mut msg_pb, 6, gid);
            write_proto_bytes(&mut msg_pb, 7, body);

            let mut part_pb = Vec::new();
            write_proto_bytes(&mut part_pb, 1, b"20002");
            write_proto_bytes(&mut part_pb, 2, &msg_pb);

            let mut chunk_pb = Vec::new();
            write_proto_varint(&mut chunk_pb, 1, 1);
            write_proto_bytes(&mut chunk_pb, 2, &part_pb);

            encode_b64_bytes(&encrypt_sync2_data_chunk(
                &session,
                &wrap_zstd_raw_frame(&chunk_pb),
            ))
        };

        {
            let mut st = coord.inner.state.lock().unwrap();
            st.generation = 1;
            let now = Instant::now();
            st.active = Some(ActiveSyncSession {
                sync_id: "s_ooo_idx".to_string(),
                ek: bob_ek.clone(),
                ik: bob_ik.clone(),
                sync_type: SYNC2_SYNC_FULL,
                stage: SyncStage::Message,
                target_thread: None,
                session: Some(session.clone()),
                pending_message_batches: Vec::new(),
                started_at: now,
                last_activity_at: now,
                last_synced_at_ms: 0,
                stage_started_ms: 1_700_000_600_000,
                stage_batches_done: 0,
                stage_batches_total: 0,
                has_received_metadata: true,
                stage_end_signaled: false,
                global_to_noise: HashMap::new(),
                noise_to_global: HashMap::new(),
                group_conv_ids: HashSet::new(),
                group_global_to_local: HashMap::new(),
                group_local_to_global: HashMap::new(),
                seen_batch_indices: HashSet::new(),
                completed_batch_indices: HashSet::new(),
                stage2_pending_chunks: VecDeque::new(),
                stage2_chunks_done: 0,
                stage2_chunks_total: 0,
                next_ussidx: 1,
            });
            st.progress.phase = MobileSyncPhase::DownloadingMessages;
            st.progress.sync_id = Some("s_ooo_idx".to_string());
        }

        let b1 = make_msg_b64(b"70001", 61, b"batch 1");
        let b0 = make_msg_b64(b"70000", 60, b"batch 0");

        coord
            .handle_control_event(
                "transfer_sync2",
                "upload_batch",
                "s_ooo_idx",
                0,
                &serde_json::json!({
                    "syncId": "s_ooo_idx",
                    "batchType": 1,
                    "idx": 1,
                    "isLast": true,
                    "data": b1,
                }),
            )
            .await
            .unwrap();
        assert_eq!(coord.current_progress().phase, MobileSyncPhase::ImportingMessages);
        assert_eq!(coord.current_progress().batches_total, 2);
        assert_eq!(coord.current_progress().batches_done, 1);

        coord
            .handle_control_event(
                "transfer_sync2",
                "upload_batch",
                "s_ooo_idx",
                0,
                &serde_json::json!({
                    "syncId": "s_ooo_idx",
                    "batchType": 1,
                    "idx": 1,
                    "isLast": true,
                    "data": b1,
                }),
            )
            .await
            .unwrap();
        assert_eq!(coord.current_progress().batches_done, 1);
        assert_eq!(coord.current_progress().messages_imported, 1);

        coord
            .handle_control_event(
                "transfer_sync2",
                "upload_batch",
                "s_ooo_idx",
                0,
                &serde_json::json!({
                    "syncId": "s_ooo_idx",
                    "batchType": 1,
                    "idx": 0,
                    "isLast": false,
                    "data": b0,
                }),
            )
            .await
            .unwrap();
        assert_eq!(coord.current_progress().phase, MobileSyncPhase::Completed);
        assert_eq!(coord.current_progress().messages_imported, 2);

        let err_cases = [
            (502, "Không tìm thấy dữ liệu cuộc trò chuyện này trên điện thoại."),
            (
                211,
                "Phiên bản Zalo trên điện thoại chưa hỗ trợ đồng bộ. Vui lòng cập nhật ứng dụng Zalo.",
            ),
            (
                101,
                "Không thể giải mã dữ liệu đồng bộ từ điện thoại. Vui lòng thử lại.",
            ),
            (
                701,
                "Tải dữ liệu đồng bộ bị gián đoạn. Vui lòng thử lại.",
            ),
        ];
        for (err_code, expected_msg) in err_cases {
            let sid = format!("s_err_{err_code}");
            {
                let mut st = coord.inner.state.lock().unwrap();
                st.generation += 1;
                let now = Instant::now();
                st.active = Some(ActiveSyncSession {
                    sync_id: sid.clone(),
                    ek: bob_ek.clone(),
                    ik: bob_ik.clone(),
                    sync_type: SYNC2_SYNC_FULL,
                    stage: SyncStage::Message,
                    target_thread: None,
                    session: None,
                    pending_message_batches: Vec::new(),
                    started_at: now,
                    last_activity_at: now,
                    last_synced_at_ms: 0,
                    stage_started_ms: 1_700_000_600_000,
                    stage_batches_done: 0,
                    stage_batches_total: 0,
                    has_received_metadata: false,
                    stage_end_signaled: false,
                    global_to_noise: HashMap::new(),
                    noise_to_global: HashMap::new(),
                    group_conv_ids: HashSet::new(),
                    group_global_to_local: HashMap::new(),
                    group_local_to_global: HashMap::new(),
                    seen_batch_indices: HashSet::new(),
                    completed_batch_indices: HashSet::new(),
                    stage2_pending_chunks: VecDeque::new(),
                    stage2_chunks_done: 0,
                    stage2_chunks_total: 0,
                    next_ussidx: 1,
                });
                st.progress.phase = MobileSyncPhase::DownloadingMessages;
                st.progress.sync_id = Some(sid.clone());
            }
            coord
                .handle_control_event(
                    "transfer_sync2",
                    "upload_batch",
                    &sid,
                    0,
                    &serde_json::json!({
                        "syncId": sid,
                        "err": err_code,
                    }),
                )
                .await
                .unwrap();
            let p = coord.current_progress();
            assert_eq!(p.phase, MobileSyncPhase::Failed);
            assert_eq!(p.error_message.as_deref(), Some(expected_msg));
            assert!(coord.inner.state.lock().unwrap().active.is_none());
        }
    }

    fn wrap_le32_frames(frames: &[&[u8]]) -> Vec<u8> {
        let total_len: usize = frames.iter().map(|f| 4 + f.len()).sum();
        let mut out = Vec::with_capacity(total_len);
        for frame in frames {
            out.extend_from_slice(&u32::to_le_bytes(frame.len() as u32));
            out.extend_from_slice(frame);
        }
        out
    }

    #[tokio::test]
    async fn official_le32_framed_metadata_idx0_and_multiframe_msg_idx1_completes_end_to_end() {
        let bob_ik = EcKeyPair {
            pub_key: hex_arr33(BOB_IK_PUB_HEX),
            priv_key: hex_arr32(BOB_IK_PRIV_HEX),
        };
        let bob_ek = EcKeyPair {
            pub_key: hex_arr33(BOB_EK_PUB_HEX),
            priv_key: hex_arr32(BOB_EK_PRIV_HEX),
        };
        let meta_ct = decode_hex(META_CT_HEX);
        let decrypted_meta = decrypt_metadata_chunk(&meta_ct, &bob_ik, &bob_ek).unwrap();

        let make_msg_frame = |gid: &[u8], cid: u64, ts: u64, body: &[u8]| -> Vec<u8> {
            let mut msg_pb = Vec::new();
            write_proto_bytes(&mut msg_pb, 1, b"20002");
            write_proto_varint(&mut msg_pb, 2, cid);
            write_proto_varint(&mut msg_pb, 3, 5);
            write_proto_varint(&mut msg_pb, 4, 0);
            write_proto_varint(&mut msg_pb, 5, ts);
            write_proto_bytes(&mut msg_pb, 6, gid);
            write_proto_bytes(&mut msg_pb, 7, body);

            let mut part_pb = Vec::new();
            write_proto_bytes(&mut part_pb, 1, b"20002");
            write_proto_bytes(&mut part_pb, 2, &msg_pb);

            let mut chunk_pb = Vec::new();
            write_proto_varint(&mut chunk_pb, 1, 1);
            write_proto_bytes(&mut chunk_pb, 2, &part_pb);

            encrypt_sync2_data_chunk(&decrypted_meta.session, &wrap_zstd_raw_frame(&chunk_pb))
        };

        let enc_msg_1 = make_msg_frame(b"999001", 701, 1_700_000_701_000, b"msg 1");
        let enc_msg_2 = make_msg_frame(b"999002", 702, 1_700_000_702_000, b"msg 2");

        let meta_body = Arc::new(wrap_le32_frames(&[&meta_ct]));
        let msg_body = Arc::new(wrap_le32_frames(&[&enc_msg_1, &enc_msg_2]));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut raw = Vec::with_capacity(1024);
                let mut buf = [0u8; 1024];
                loop {
                    let n = sock.read(&mut buf).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if raw.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let req = String::from_utf8_lossy(&raw);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let body: &[u8] = if path.starts_with("/meta") {
                    meta_body.as_slice()
                } else {
                    msg_body.as_slice()
                };
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                sock.write_all(hdr.as_bytes()).await.unwrap();
                sock.write_all(body).await.unwrap();
                sock.flush().await.unwrap();
            }
        });

        let db = ZaloDb::open_in_memory().unwrap();
        db.set_kv(SYNC2_IDENTITY_KV_KEY, &sync2_keypair_to_priv32_b64(&bob_ik))
            .unwrap();
        db.upsert_users(&[DbUser {
            uid: "20002".into(),
            display_name: "An".into(),
            ..Default::default()
        }])
        .unwrap();

        let (client, ws) = make_test_client_and_stopped_ws(None);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let coord = MobileSyncCoordinator::new(db.clone(), client, ws, tx);

        let sync_id = "sync_le32_official".to_string();
        {
            let mut st = coord.inner.state.lock().unwrap();
            st.generation = 1;
            let now = Instant::now();
            st.active = Some(ActiveSyncSession {
                sync_id: sync_id.clone(),
                ek: bob_ek,
                ik: bob_ik,
                sync_type: SYNC2_SYNC_FULL,
                stage: SyncStage::Message,
                target_thread: None,
                session: None,
                pending_message_batches: Vec::new(),
                started_at: now,
                last_activity_at: now,
                last_synced_at_ms: 0,
                stage_started_ms: 1_700_000_700_000,
                stage_batches_done: 0,
                stage_batches_total: 0,
                has_received_metadata: false,
                stage_end_signaled: false,
                global_to_noise: HashMap::new(),
                noise_to_global: HashMap::new(),
                group_conv_ids: HashSet::new(),
                group_global_to_local: HashMap::new(),
                group_local_to_global: HashMap::new(),
                seen_batch_indices: HashSet::new(),
                completed_batch_indices: HashSet::new(),
                stage2_pending_chunks: VecDeque::new(),
                stage2_chunks_done: 0,
                stage2_chunks_total: 0,
                next_ussidx: 1,
            });
            st.progress.phase = MobileSyncPhase::DownloadingMessages;
            st.progress.sync_id = Some(sync_id.clone());
        }

        coord
            .handle_control_event(
                "transfer_sync2",
                "upload_batch",
                &sync_id,
                0,
                &serde_json::json!({
                    "syncId": sync_id,
                    "batchType": 2,
                    "idx": 0,
                    "isLast": false,
                    "msgUrl": format!("http://{addr}/meta"),
                }),
            )
            .await
            .unwrap();

        coord
            .handle_control_event(
                "transfer_sync2",
                "upload_batch",
                &sync_id,
                0,
                &serde_json::json!({
                    "syncId": sync_id,
                    "batchType": 1,
                    "idx": 1,
                    "isLast": true,
                    "msgUrl": format!("http://{addr}/msg_batch"),
                }),
            )
            .await
            .unwrap();

        srv.await.unwrap();

        let msgs = db
            .get_messages("20002", thread_type::USER, 50, None)
            .unwrap();
        assert_eq!(msgs.len(), 2);
        assert!(
            msgs.iter()
                .any(|m| m.msg_id == "999001" && m.content_text == "msg 1")
        );
        assert!(
            msgs.iter()
                .any(|m| m.msg_id == "999002" && m.content_text == "msg 2")
        );

        let progress = coord.current_progress();
        assert_eq!(progress.phase, MobileSyncPhase::Completed);
        assert_eq!(progress.messages_imported, 2);
        assert_eq!(progress.batches_done, 2);
        assert_eq!(progress.batches_total, 2);

        let mut saw_batch_imported = false;
        while let Ok(ev) = rx.try_recv() {
            if let AppEvent::MobileSyncBatchImported {
                thread_key: Some(tk),
                new_messages_count: 2,
                ..
            } = ev
                && tk == ThreadKey::user("20002")
            {
                saw_batch_imported = true;
            }
        }
        assert!(saw_batch_imported);
    }

    #[test]
    fn resolve_partition_thread_decodes_group_and_oneone_prefixes() {
        let db = ZaloDb::open_in_memory().unwrap();
        let mut g2n = HashMap::new();
        g2n.insert("gid_20002".to_string(), "20002".to_string());
        g2n.insert("gid_target".to_string(), "60006".to_string());

        let mut group_g2l = HashMap::new();
        group_g2l.insert("group_gid_3012".to_string(), "3012111592576354425".to_string());

        let mut known_groups = HashSet::new();
        known_groups.insert("555555".to_string());

        assert_eq!(
            resolve_partition_thread(
                "group/group_gid_3012",
                None,
                "10001",
                "",
                &g2n,
                &known_groups,
                &group_g2l,
                &db,
            ),
            ("3012111592576354425".to_string(), thread_type::GROUP)
        );
        assert_eq!(
            resolve_partition_thread(
                "group/g99887766",
                None,
                "10001",
                "",
                &g2n,
                &known_groups,
                &group_g2l,
                &db,
            ),
            ("99887766".to_string(), thread_type::GROUP)
        );
        let group_target = ThreadKey::group("777888");
        assert_eq!(
            resolve_partition_thread(
                "group/group_unknown",
                Some(&group_target),
                "10001",
                "",
                &g2n,
                &known_groups,
                &group_g2l,
                &db,
            ),
            ("777888".to_string(), thread_type::GROUP)
        );
        assert_eq!(
            resolve_partition_thread(
                "group_gid_3012",
                None,
                "10001",
                "",
                &g2n,
                &known_groups,
                &group_g2l,
                &db,
            ),
            ("3012111592576354425".to_string(), thread_type::GROUP)
        );
        assert_eq!(
            resolve_partition_thread(
                "oneone/gid_20002",
                None,
                "10001",
                "cloud_self",
                &g2n,
                &known_groups,
                &group_g2l,
                &db,
            ),
            ("20002".to_string(), thread_type::USER)
        );
        assert_eq!(
            resolve_partition_thread(
                "oneone/0",
                None,
                "10001",
                "",
                &g2n,
                &known_groups,
                &group_g2l,
                &db,
            ),
            ("10001".to_string(), thread_type::USER)
        );
        assert_eq!(
            resolve_partition_thread(
                "oneone/0",
                None,
                "10001",
                "cloud_self",
                &g2n,
                &known_groups,
                &group_g2l,
                &db,
            ),
            ("cloud_self".to_string(), thread_type::USER)
        );
        assert_eq!(
            resolve_partition_thread(
                "10001",
                None,
                "10001",
                "cloud_self",
                &g2n,
                &known_groups,
                &group_g2l,
                &db,
            ),
            ("cloud_self".to_string(), thread_type::USER)
        );
        let user_target = ThreadKey::user("60006");
        assert_eq!(
            resolve_partition_thread(
                "oneone/gid_target",
                Some(&user_target),
                "10001",
                "cloud_self",
                &g2n,
                &known_groups,
                &group_g2l,
                &db,
            ),
            ("60006".to_string(), thread_type::USER)
        );
        assert_eq!(
            resolve_partition_thread(
                "g123456",
                None,
                "10001",
                "",
                &g2n,
                &known_groups,
                &group_g2l,
                &db,
            ),
            ("123456".to_string(), thread_type::GROUP)
        );
        assert_eq!(
            resolve_partition_thread(
                "555555",
                None,
                "10001",
                "",
                &g2n,
                &known_groups,
                &group_g2l,
                &db,
            ),
            ("555555".to_string(), thread_type::GROUP)
        );

        let group_conv = Sync2Conversation {
            conv_id: "group/group_gid_3012".into(),
            conv_type: 1,
            ..Default::default()
        };
        assert!(is_sync2_group_conv(&group_conv));
        let db_group = sync2_conversation_to_db_with_groups(
            &group_conv,
            "10001",
            "cloud_self",
            &g2n,
            &group_g2l,
            &db,
            1_700_000_000_000,
        )
        .unwrap();
        assert_eq!(db_group.thread_id, "3012111592576354425");
        assert_eq!(db_group.thread_type, thread_type::GROUP);

        let user_conv = Sync2Conversation {
            conv_id: "oneone/gid_20002".into(),
            conv_type: 1,
            ..Default::default()
        };
        assert!(!is_sync2_group_conv(&user_conv));
        let db_user = sync2_conversation_to_db_with_groups(
            &user_conv,
            "10001",
            "cloud_self",
            &g2n,
            &group_g2l,
            &db,
            1_700_000_000_000,
        )
        .unwrap();
        assert_eq!(db_user.thread_id, "20002");
        assert_eq!(db_user.thread_type, thread_type::USER);

        let self_conv = Sync2Conversation {
            conv_id: "0".into(),
            conv_type: 1,
            ..Default::default()
        };
        let db_cloud = sync2_conversation_to_db_with_groups(
            &self_conv,
            "10001",
            "cloud_self",
            &g2n,
            &group_g2l,
            &db,
            1_700_000_000_000,
        )
        .unwrap();
        assert_eq!(db_cloud.thread_id, "cloud_self");
        assert!(db_cloud.is_cloud);

        db.upsert_conversation_if_missing(&DbConversation {
            thread_id: "20002".into(),
            thread_type: thread_type::USER,
            title: "An".into(),
            last_msg_id: "900001".into(),
            last_msg_preview: "Tin nhắn cũ".into(),
            last_msg_sender: "An".into(),
            last_msg_sender_uid: "20002".into(),
            last_msg_ts: 1_700_000_100_000,
            ..Default::default()
        })
        .unwrap();
        let cli_only_conv = Sync2Conversation {
            conv_id: "oneone/gid_20002".into(),
            conv_type: 1,
            last_global_id: 0,
            last_client_id: 555,
            last_ts: 1_700_000_200_000,
            ..Default::default()
        };
        let preserved = sync2_conversation_to_db_with_groups(
            &cli_only_conv,
            "10001",
            "cloud_self",
            &g2n,
            &group_g2l,
            &db,
            1_700_000_200_000,
        )
        .unwrap();
        assert_eq!(preserved.last_msg_id, "900001");
        assert_eq!(preserved.last_msg_preview, "Tin nhắn cũ");
    }

    #[tokio::test]
    async fn stage2_chunks_large_conversation_list_within_ws_frame_budget_and_increments_ussidx() {
        let (addr, captured_requests, srv) =
            spawn_mock_sync2_http_server(3, serde_json::json!({})).await;
        let db = ZaloDb::open_in_memory().unwrap();
        let mut n2g = HashMap::new();
        let mut g2n = HashMap::new();
        for i in 0..25usize {
            let uid = format!("{}", 10_001 + i);
            let gid = format!("gid_{uid}");
            db.upsert_conversation_if_missing(&DbConversation {
                thread_id: uid.clone(),
                thread_type: thread_type::USER,
                title: format!("User {uid}"),
                last_msg_ts: 1_700_000_000_000 - (i as i64) * 1_000,
                updated_at: 1_700_000_000_000 - (i as i64) * 1_000,
                ..Default::default()
            })
            .unwrap();
            n2g.insert(uid.clone(), gid.clone());
            g2n.insert(gid, uid);
        }

        let (client, ws) = make_test_client_and_stopped_ws(Some(format!("http://{addr}")));
        let (tx, _rx) = mpsc::unbounded_channel();
        let coord = MobileSyncCoordinator::new(db.clone(), client, ws, tx);

        let stage1_sid = "s_stage1_chunk".to_string();
        {
            let mut st = coord.inner.state.lock().unwrap();
            st.generation = 1;
            let now = Instant::now();
            st.active = Some(ActiveSyncSession {
                sync_id: stage1_sid.clone(),
                ek: generate_random_key_pair(),
                ik: generate_random_key_pair(),
                sync_type: SYNC2_SYNC_FULL,
                stage: SyncStage::Conversation,
                target_thread: None,
                session: None,
                pending_message_batches: Vec::new(),
                started_at: now,
                last_activity_at: now,
                last_synced_at_ms: 0,
                stage_started_ms: 1_700_000_800_000,
                stage_batches_done: 0,
                stage_batches_total: 0,
                has_received_metadata: true,
                stage_end_signaled: true,
                global_to_noise: g2n,
                noise_to_global: n2g,
                group_conv_ids: HashSet::new(),
                group_global_to_local: HashMap::new(),
                group_local_to_global: HashMap::new(),
                seen_batch_indices: HashSet::new(),
                completed_batch_indices: HashSet::new(),
                stage2_pending_chunks: VecDeque::new(),
                stage2_chunks_done: 0,
                stage2_chunks_total: 0,
                next_ussidx: 1,
            });
            st.progress.phase = MobileSyncPhase::ImportingConversations;
            st.progress.sync_id = Some(stage1_sid.clone());
        }

        coord
            .finalize_active_stage(1, &stage1_sid, SyncStage::Conversation)
            .await
            .unwrap();
        let (gen0, sid0, started0, stage2_started_ms) = {
            let st = coord.inner.state.lock().unwrap();
            let active = st.active.as_ref().unwrap();
            assert_eq!(st.progress.phase, MobileSyncPhase::DownloadingMessages);
            assert_eq!(st.progress.batches_done, 0);
            assert_eq!(st.progress.batches_total, 3);
            let pending_lens: Vec<usize> = active
                .stage2_pending_chunks
                .iter()
                .map(Vec::len)
                .collect();
            assert_eq!(pending_lens, vec![10, 5]);
            assert_eq!(active.stage2_chunks_done, 0);
            assert_eq!(active.stage2_chunks_total, 3);
            assert_eq!(active.next_ussidx, 2);
            assert_eq!(load_last_synced_at_ms(&db), 0);
            (
                st.generation,
                active.sync_id.clone(),
                active.started_at,
                active.stage_started_ms,
            )
        };

        tokio::time::sleep(Duration::from_millis(20)).await;
        coord
            .finalize_active_stage(gen0, &sid0, SyncStage::Message)
            .await
            .unwrap();
        let (gen1, sid1, started1) = {
            let st = coord.inner.state.lock().unwrap();
            let active = st.active.as_ref().unwrap();
            assert_eq!(st.progress.batches_done, 1);
            assert_eq!(st.progress.batches_total, 3);
            let pending_lens: Vec<usize> = active
                .stage2_pending_chunks
                .iter()
                .map(Vec::len)
                .collect();
            assert_eq!(pending_lens, vec![5]);
            assert_eq!(active.stage2_chunks_done, 1);
            assert_eq!(active.next_ussidx, 3);
            assert!(active.started_at > started0);
            assert_eq!(load_last_synced_at_ms(&db), 0);
            (st.generation, active.sync_id.clone(), active.started_at)
        };

        tokio::time::sleep(Duration::from_millis(20)).await;
        coord
            .finalize_active_stage(gen1, &sid1, SyncStage::Message)
            .await
            .unwrap();
        let (gen2, sid2) = {
            let st = coord.inner.state.lock().unwrap();
            let active = st.active.as_ref().unwrap();
            assert_eq!(st.progress.batches_done, 2);
            assert_eq!(st.progress.batches_total, 3);
            assert!(active.stage2_pending_chunks.is_empty());
            assert_eq!(active.stage2_chunks_done, 2);
            assert_eq!(active.next_ussidx, 4);
            assert!(active.started_at > started1);
            assert_eq!(load_last_synced_at_ms(&db), 0);
            (st.generation, active.sync_id.clone())
        };

        coord
            .finalize_active_stage(gen2, &sid2, SyncStage::Message)
            .await
            .unwrap();
        assert_eq!(coord.current_progress().phase, MobileSyncPhase::Completed);
        assert!(coord.inner.state.lock().unwrap().active.is_none());
        assert!(stage2_started_ms > 1_700_000_800_000);
        assert_eq!(load_last_synced_at_ms(&db), stage2_started_ms);

        let _ = srv.await;
        let reqs = captured_requests.lock().unwrap();
        assert_eq!(reqs.len(), 3);
        let expected = [(1u64, 10usize), (2, 10), (3, 5)];
        for ((path, body), (exp_ussidx, exp_len)) in reqs.iter().zip(expected) {
            assert_eq!(path, "/api/transfer-sync-v2/request-sync");
            let payload: serde_json::Value =
                serde_json::from_str(body["data"].as_str().unwrap()).unwrap();
            assert_eq!(payload["ussidx"], exp_ussidx);
            assert_eq!(payload["req"]["queries"].as_array().unwrap().len(), exp_len);
            assert!(sync2_ws_frame_len(&payload) <= SYNC2_MAX_WS_FRAME_BYTES);
        }
    }

    #[test]
    fn chunk_stage2_queries_enforces_ws_frame_byte_cap_with_long_global_ids_and_device_name() {
        let queries: Vec<Sync2Query> = (0..15)
            .map(|i| Sync2Query {
                partition: format!("oneone/4CG4BTG4R5D3S1M5B50DTU1J2DM723{i:02}"),
                from: 0,
                to: 1_797_969_089_139,
                limit: SYNC2_PER_THREAD_MSG_LIMIT,
            })
            .collect();
        let device_name = "D".repeat(64);
        let chunks = chunk_stage2_queries(
            queries,
            &device_name,
            SYNC2_STAGE2_MAX_QUERIES_PER_SESSION,
            SYNC2_MAX_WS_FRAME_BYTES,
        );
        assert!(chunks.len() >= 2);
        let total: usize = chunks.iter().map(Vec::len).sum();
        assert_eq!(total, 15);
        for chunk in chunks {
            assert!(chunk.len() <= SYNC2_STAGE2_MAX_QUERIES_PER_SESSION);
            let payload = build_sync2_request_payload(
                &"0".repeat(32),
                SYNC2_SYNC_FULL,
                &[0u8; 33],
                &[0u8; 33],
                "",
                &device_name,
                "message",
                0,
                &chunk,
                SYNC2_MESSAGE_BATCH_SIZE,
                999,
            );
            assert!(sync2_ws_frame_len(&payload) <= SYNC2_MAX_WS_FRAME_BYTES);
        }
    }

    #[tokio::test]
    async fn empty_zero_byte_data_batch_completes_cleanly_without_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut raw = Vec::with_capacity(512);
            let mut buf = [0u8; 512];
            loop {
                let n = sock.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if raw.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let hdr = "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            sock.write_all(hdr.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
        });

        let bob_ik = EcKeyPair {
            pub_key: hex_arr33(BOB_IK_PUB_HEX),
            priv_key: hex_arr32(BOB_IK_PRIV_HEX),
        };
        let bob_ek = EcKeyPair {
            pub_key: hex_arr33(BOB_EK_PUB_HEX),
            priv_key: hex_arr32(BOB_EK_PRIV_HEX),
        };
        let session = decrypt_metadata_chunk(&decode_hex(META_CT_HEX), &bob_ik, &bob_ek)
            .unwrap()
            .session;

        let db = ZaloDb::open_in_memory().unwrap();
        let (client, ws) = make_test_client_and_stopped_ws(None);
        let (tx, _rx) = mpsc::unbounded_channel();
        let coord = MobileSyncCoordinator::new(db, client, ws, tx);

        let sync_id = "s_zero_byte".to_string();
        {
            let mut st = coord.inner.state.lock().unwrap();
            st.generation = 1;
            let now = Instant::now();
            st.active = Some(ActiveSyncSession {
                sync_id: sync_id.clone(),
                ek: bob_ek,
                ik: bob_ik,
                sync_type: SYNC2_SYNC_FULL,
                stage: SyncStage::Message,
                target_thread: None,
                session: Some(session.clone()),
                pending_message_batches: Vec::new(),
                started_at: now,
                last_activity_at: now,
                last_synced_at_ms: 0,
                stage_started_ms: 1_700_000_900_000,
                stage_batches_done: 0,
                stage_batches_total: 1,
                has_received_metadata: true,
                stage_end_signaled: false,
                global_to_noise: HashMap::new(),
                noise_to_global: HashMap::new(),
                group_conv_ids: HashSet::new(),
                group_global_to_local: HashMap::new(),
                group_local_to_global: HashMap::new(),
                seen_batch_indices: HashSet::new(),
                completed_batch_indices: HashSet::new(),
                stage2_pending_chunks: VecDeque::new(),
                stage2_chunks_done: 0,
                stage2_chunks_total: 0,
                next_ussidx: 1,
            });
            st.progress.phase = MobileSyncPhase::DownloadingMessages;
            st.progress.sync_id = Some(sync_id.clone());
        }

        let batch = PendingSync2Batch {
            url: Some(format!("http://{addr}/empty")),
            inline_b64: None,
            batch_type: SYNC2_BATCH_MESSAGE,
            is_last: true,
            batch_total: Some(1),
            batch_index: Some(0),
        };
        coord
            .process_single_data_batch(1, &sync_id, SyncStage::Message, &session, &batch)
            .await
            .unwrap();
        let _ = srv.await;

        let st = coord.inner.state.lock().unwrap();
        let active = st.active.as_ref().unwrap();
        assert!(active.completed_batch_indices.contains(&0));
        assert_eq!(active.stage_batches_done, 1);
        assert!(active.stage_end_signaled);
        assert_ne!(st.progress.phase, MobileSyncPhase::Failed);
    }

    #[test]
    fn unresolved_32char_global_id_is_skipped_by_conversation_import() {
        let db = ZaloDb::open_in_memory().unwrap();
        let mut g2n = HashMap::new();
        let group_g2l = HashMap::new();

        let bare_gid = Sync2Conversation {
            conv_id: "4CG4BTG4R5D3S1M5B50DTU1J2DM723O0".into(),
            conv_type: 1,
            ..Default::default()
        };
        assert!(
            sync2_conversation_to_db_with_groups(
                &bare_gid,
                "10001",
                "cloud_self",
                &g2n,
                &group_g2l,
                &db,
                1_700_000_000_000,
            )
            .is_none()
        );

        let prefixed_gid = Sync2Conversation {
            conv_id: "oneone/4CG4BTG4R5D3S1M5B50DTU1J2DM723O0".into(),
            conv_type: 1,
            ..Default::default()
        };
        assert!(
            sync2_conversation_to_db_with_groups(
                &prefixed_gid,
                "10001",
                "cloud_self",
                &g2n,
                &group_g2l,
                &db,
                1_700_000_000_000,
            )
            .is_none()
        );

        g2n.insert("4CG4BTG4R5D3S1M5B50DTU1J2DM723O0".into(), "20002".into());
        let resolved = sync2_conversation_to_db_with_groups(
            &prefixed_gid,
            "10001",
            "cloud_self",
            &g2n,
            &group_g2l,
            &db,
            1_700_000_000_000,
        )
        .unwrap();
        assert_eq!(resolved.thread_id, "20002");

        let numeric = Sync2Conversation {
            conv_id: "987654321".into(),
            conv_type: 1,
            ..Default::default()
        };
        let numeric_db = sync2_conversation_to_db_with_groups(
            &numeric,
            "10001",
            "cloud_self",
            &g2n,
            &group_g2l,
            &db,
            1_700_000_000_000,
        )
        .unwrap();
        assert_eq!(numeric_db.thread_id, "987654321");
    }

    fn percent_decode_str_test(s: &str) -> String {
        let mut bytes = Vec::with_capacity(s.len());
        let raw = s.as_bytes();
        let mut i = 0;
        while i < raw.len() {
            if raw[i] == b'%' && i + 2 < raw.len() {
                if let Ok(hex_str) = std::str::from_utf8(&raw[i + 1..i + 3])
                    && let Ok(val) = u8::from_str_radix(hex_str, 16)
                {
                    bytes.push(val);
                    i += 3;
                    continue;
                }
            } else if raw[i] == b'+' {
                bytes.push(b' ');
                i += 1;
                continue;
            }
            bytes.push(raw[i]);
            i += 1;
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[tokio::test]
    async fn batch0_multiframe_decrypts_metadata_frame0_and_message_frames_1_and_2() {
        let bob_ik = EcKeyPair {
            pub_key: hex_arr33(BOB_IK_PUB_HEX),
            priv_key: hex_arr32(BOB_IK_PRIV_HEX),
        };
        let bob_ek = EcKeyPair {
            pub_key: hex_arr33(BOB_EK_PUB_HEX),
            priv_key: hex_arr32(BOB_EK_PRIV_HEX),
        };
        let meta_ct = decode_hex(META_CT_HEX);
        let decrypted_meta = decrypt_metadata_chunk(&meta_ct, &bob_ik, &bob_ek).unwrap();

        let make_msg_frame = |gid: &[u8], cid: u64, ts: u64, msg_type_num: u64, body: &[u8]| -> Vec<u8> {
            let mut msg_pb = Vec::new();
            write_proto_bytes(&mut msg_pb, 1, b"20002");
            write_proto_varint(&mut msg_pb, 2, cid);
            write_proto_varint(&mut msg_pb, 3, 5);
            write_proto_varint(&mut msg_pb, 4, msg_type_num);
            write_proto_varint(&mut msg_pb, 5, ts);
            write_proto_bytes(&mut msg_pb, 6, gid);
            write_proto_bytes(&mut msg_pb, 7, body);

            let mut part_pb = Vec::new();
            write_proto_bytes(&mut part_pb, 1, b"20002");
            write_proto_bytes(&mut part_pb, 2, &msg_pb);

            let mut chunk_pb = Vec::new();
            write_proto_varint(&mut chunk_pb, 1, 1);
            write_proto_bytes(&mut chunk_pb, 2, &part_pb);

            encrypt_sync2_data_chunk(&decrypted_meta.session, &wrap_zstd_raw_frame(&chunk_pb))
        };

        let enc_frame_1 = make_msg_frame(b"880001", 801, 1_700_000_801_000, 0, b"Batch 0 frame 1");
        let enc_frame_2 = make_msg_frame(b"880002", 802, 1_700_000_802_000, 0, b"Batch 0 frame 2");
        let enc_deleted_newer =
            make_msg_frame(b"880003", 803, 1_700_000_803_000, 33, b"deleted newer");
        let batch0_payload =
            wrap_le32_frames(&[&meta_ct, &enc_frame_1, &enc_frame_2, &enc_deleted_newer]);

        let db = ZaloDb::open_in_memory().unwrap();
        db.upsert_users(&[DbUser {
            uid: "20002".into(),
            display_name: "An".into(),
            ..Default::default()
        }])
        .unwrap();
        let (client, ws) = make_test_client_and_stopped_ws(None);
        let (tx, _rx) = mpsc::unbounded_channel();
        let coord = MobileSyncCoordinator::new(db.clone(), client, ws, tx);

        let sync_id = "sync_batch0_multiframe".to_string();
        {
            let mut st = coord.inner.state.lock().unwrap();
            st.generation = 1;
            let now = Instant::now();
            st.active = Some(ActiveSyncSession {
                sync_id: sync_id.clone(),
                ek: bob_ek.clone(),
                ik: bob_ik.clone(),
                sync_type: SYNC2_SYNC_FULL,
                stage: SyncStage::Message,
                target_thread: None,
                session: None,
                pending_message_batches: Vec::new(),
                started_at: now,
                last_activity_at: now,
                last_synced_at_ms: 0,
                stage_started_ms: 1_700_000_800_000,
                stage_batches_done: 0,
                stage_batches_total: 0,
                has_received_metadata: false,
                stage_end_signaled: false,
                global_to_noise: HashMap::new(),
                noise_to_global: HashMap::new(),
                group_conv_ids: HashSet::new(),
                group_global_to_local: HashMap::new(),
                group_local_to_global: HashMap::new(),
                seen_batch_indices: HashSet::new(),
                completed_batch_indices: HashSet::new(),
                stage2_pending_chunks: VecDeque::new(),
                stage2_chunks_done: 0,
                stage2_chunks_total: 0,
                next_ussidx: 1,
            });
            st.progress.phase = MobileSyncPhase::DownloadingMessages;
            st.progress.sync_id = Some(sync_id.clone());
        }

        coord
            .handle_control_event(
                "transfer_sync2",
                "upload_batch",
                &sync_id,
                0,
                &serde_json::json!({
                    "syncId": sync_id,
                    "batchType": 2,
                    "idx": 0,
                    "isLast": true,
                    "chunk": encode_b64_bytes(&batch0_payload),
                }),
            )
            .await
            .unwrap();

        let msgs = db
            .get_messages("20002", thread_type::USER, 50, None)
            .unwrap();
        assert!(msgs.iter().any(|m| m.msg_id == "880001" && m.content_text == "Batch 0 frame 1"));
        assert!(msgs.iter().any(|m| m.msg_id == "880002" && m.content_text == "Batch 0 frame 2"));
        let conv = db
            .get_conversation("20002", thread_type::USER)
            .unwrap()
            .unwrap();
        assert_eq!(conv.last_msg_id, "880002");
        assert_eq!(conv.last_msg_preview, "Batch 0 frame 2");
        assert_eq!(conv.last_msg_sender, "An");
        assert_eq!(conv.last_msg_sender_uid, "20002");
        assert_eq!(coord.current_progress().phase, MobileSyncPhase::Completed);

        // Corrupted embedded frame in Batch 0 must fail instead of being silently swallowed.
        let corrupt_cases = [
            encrypt_sync2_data_chunk(&decrypted_meta.session, b"NOT_VALID_ZSTD_OR_JSON"),
            encrypt_sync2_data_chunk(
                &decrypted_meta.session,
                &wrap_zstd_raw_frame(&[0xFF, 0xFF, 0xFF, 0xFF]),
            ),
        ];
        for (i, bad_frame) in corrupt_cases.into_iter().enumerate() {
            let bad_sid = format!("sync_batch0_corrupt_{i}");
            {
                let mut st = coord.inner.state.lock().unwrap();
                st.generation += 1;
                let now = Instant::now();
                st.active = Some(ActiveSyncSession {
                    sync_id: bad_sid.clone(),
                    ek: bob_ek.clone(),
                    ik: bob_ik.clone(),
                    sync_type: SYNC2_SYNC_FULL,
                    stage: SyncStage::Message,
                    target_thread: None,
                    session: None,
                    pending_message_batches: Vec::new(),
                    started_at: now,
                    last_activity_at: now,
                    last_synced_at_ms: 0,
                    stage_started_ms: 1_700_000_810_000,
                    stage_batches_done: 0,
                    stage_batches_total: 0,
                    has_received_metadata: false,
                    stage_end_signaled: false,
                    global_to_noise: HashMap::new(),
                    noise_to_global: HashMap::new(),
                    group_conv_ids: HashSet::new(),
                    group_global_to_local: HashMap::new(),
                    group_local_to_global: HashMap::new(),
                    seen_batch_indices: HashSet::new(),
                    completed_batch_indices: HashSet::new(),
                    stage2_pending_chunks: VecDeque::new(),
                    stage2_chunks_done: 0,
                    stage2_chunks_total: 0,
                    next_ussidx: 1,
                });
                st.progress.phase = MobileSyncPhase::DownloadingMessages;
                st.progress.sync_id = Some(bad_sid.clone());
            }
            let bad_payload = wrap_le32_frames(&[&meta_ct, &bad_frame]);
            let res = coord
                .handle_control_event(
                    "transfer_sync2",
                    "upload_batch",
                    &bad_sid,
                    0,
                    &serde_json::json!({
                        "syncId": bad_sid,
                        "batchType": 2,
                        "idx": 0,
                        "isLast": true,
                        "chunk": encode_b64_bytes(&bad_payload),
                    }),
                )
                .await;
            assert!(res.is_err());
            assert_eq!(coord.current_progress().phase, MobileSyncPhase::Failed);
        }
    }

    #[tokio::test]
    async fn stage2_non_fatal_502_601_on_idx0_and_transfer_error_finalizes_without_metadata() {
        let db = ZaloDb::open_in_memory().unwrap();
        let (client, ws) = make_test_client_and_stopped_ws(None);
        let (tx, _rx) = mpsc::unbounded_channel();
        let coord = MobileSyncCoordinator::new(db, client, ws, tx);

        let seed_stage2 = |sid: &str| {
            let mut st = coord.inner.state.lock().unwrap();
            st.generation += 1;
            let now = Instant::now();
            st.active = Some(ActiveSyncSession {
                sync_id: sid.to_string(),
                ek: generate_random_key_pair(),
                ik: generate_random_key_pair(),
                sync_type: SYNC2_SYNC_FULL,
                stage: SyncStage::Message,
                target_thread: None,
                session: None,
                pending_message_batches: Vec::new(),
                started_at: now,
                last_activity_at: now,
                last_synced_at_ms: 0,
                stage_started_ms: 1_700_000_900_000,
                stage_batches_done: 0,
                stage_batches_total: 0,
                has_received_metadata: false,
                stage_end_signaled: false,
                global_to_noise: HashMap::new(),
                noise_to_global: HashMap::new(),
                group_conv_ids: HashSet::new(),
                group_global_to_local: HashMap::new(),
                group_local_to_global: HashMap::new(),
                seen_batch_indices: HashSet::new(),
                completed_batch_indices: HashSet::new(),
                stage2_pending_chunks: VecDeque::new(),
                stage2_chunks_done: 0,
                stage2_chunks_total: 0,
                next_ussidx: 1,
            });
            st.progress.phase = MobileSyncPhase::DownloadingMessages;
            st.progress.sync_id = Some(sid.to_string());
            st.progress.error_message = None;
        };

        seed_stage2("s2_err502_idx0_last");
        coord
            .handle_control_event(
                "transfer_sync2",
                "upload_batch",
                "s2_err502_idx0_last",
                0,
                &serde_json::json!({
                    "syncId": "s2_err502_idx0_last",
                    "err": 502,
                    "idx": 0,
                    "isLast": true,
                }),
            )
            .await
            .unwrap();
        assert_eq!(coord.current_progress().phase, MobileSyncPhase::Completed);
        assert!(coord.inner.state.lock().unwrap().active.is_none());

        seed_stage2("s2_err601_idx0_then_transfer_error");
        coord
            .handle_control_event(
                "transfer_sync2",
                "upload_batch",
                "s2_err601_idx0_then_transfer_error",
                0,
                &serde_json::json!({
                    "syncId": "s2_err601_idx0_then_transfer_error",
                    "err": 601,
                    "idx": 0,
                    "isLast": false,
                }),
            )
            .await
            .unwrap();
        assert_eq!(
            coord.current_progress().phase,
            MobileSyncPhase::DownloadingMessages
        );
        coord
            .handle_control_event(
                "transfer_sync2",
                "transfer_error",
                "s2_err601_idx0_then_transfer_error",
                502,
                &serde_json::json!({
                    "syncId": "s2_err601_idx0_then_transfer_error",
                    "err": 502,
                    "idx": 1,
                    "isLast": true,
                }),
            )
            .await
            .unwrap();
        assert_eq!(coord.current_progress().phase, MobileSyncPhase::Completed);
        assert!(coord.inner.state.lock().unwrap().active.is_none());

        seed_stage2("s2_transfer_error_scopes_last");
        coord
            .handle_control_event(
                "transfer_sync2",
                "transfer_error",
                "s2_transfer_error_scopes_last",
                601,
                &serde_json::json!({
                    "syncId": "s2_transfer_error_scopes_last",
                    "err": 601,
                    "scopes": ["oneone/gid_missing"],
                    "isLast": true,
                }),
            )
            .await
            .unwrap();
        assert_eq!(coord.current_progress().phase, MobileSyncPhase::Completed);
        assert!(coord.inner.state.lock().unwrap().active.is_none());
    }

    #[tokio::test]
    async fn stage1_unseen_mobile_group_is_queried_directly_in_stage2() {
        let (addr, captured_requests, srv) =
            spawn_mock_sync2_http_server(1, serde_json::json!({})).await;
        let db = ZaloDb::open_in_memory().unwrap();
        let (client, ws) = make_test_client_and_stopped_ws(Some(format!("http://{addr}")));
        let (tx, _rx) = mpsc::unbounded_channel();
        let coord = MobileSyncCoordinator::new(db.clone(), client, ws, tx);

        let stage1_sid = "s_stage1_unseen_group".to_string();
        {
            let mut st = coord.inner.state.lock().unwrap();
            st.generation = 1;
            let now = Instant::now();
            st.active = Some(ActiveSyncSession {
                sync_id: stage1_sid.clone(),
                ek: generate_random_key_pair(),
                ik: generate_random_key_pair(),
                sync_type: SYNC2_SYNC_FULL,
                stage: SyncStage::Conversation,
                target_thread: None,
                session: None,
                pending_message_batches: Vec::new(),
                started_at: now,
                last_activity_at: now,
                last_synced_at_ms: 0,
                stage_started_ms: 1_700_000_950_000,
                stage_batches_done: 0,
                stage_batches_total: 0,
                has_received_metadata: true,
                stage_end_signaled: false,
                global_to_noise: HashMap::new(),
                noise_to_global: HashMap::new(),
                group_conv_ids: HashSet::new(),
                group_global_to_local: HashMap::new(),
                group_local_to_global: HashMap::new(),
                seen_batch_indices: HashSet::new(),
                completed_batch_indices: HashSet::new(),
                stage2_pending_chunks: VecDeque::new(),
                stage2_chunks_done: 0,
                stage2_chunks_total: 0,
                next_ussidx: 1,
            });
            st.progress.phase = MobileSyncPhase::ImportingConversations;
            st.progress.sync_id = Some(stage1_sid.clone());
        }

        coord
            .import_conversation_chunk(
                1,
                &stage1_sid,
                vec![Sync2Conversation {
                    conv_id: "group_gid_unseen_99".into(),
                    conv_type: 2,
                    last_ts: 1_700_000_950_000,
                    last_global_id: 777,
                    ..Default::default()
                }],
                Some(0),
                true,
                true,
            )
            .await
            .unwrap();

        coord
            .finalize_active_stage(1, &stage1_sid, SyncStage::Conversation)
            .await
            .unwrap();

        let _ = srv.await;
        let reqs = captured_requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].0, "/api/transfer-sync-v2/request-sync");
        let data_str = reqs[0].1["data"].as_str().unwrap();
        assert!(data_str.contains("group/group_gid_unseen_99"));
    }
}
