use std::borrow::Cow;
use std::collections::HashSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use flate2::Compression;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt as _;
use zalo_proto::api::zcloud::{
    ZCloudInfo, ZCloudItemRaw, ZCloudSettings, ZCloudUsage, ZFamilyProfile, ZFamilyUsageItem,
};
use zalo_proto::crypto::{generate_zalo_uuid, md5_hex};
use zalo_proto::error::ZaloError;
use zalo_proto::models::BackupMsgMetadata;
use zalo_proto::ws::WsHandle;
use zalo_proto::{
    PCloudRsaKeyPair, ZaloClient, desktop_computer_name, encrypt_media_block_ctr,
    encrypt_media_linear, wrap_pkcs1_to_pkcs8_der,
};
use zalo_store::{DbMessage, DbZCloudItem, PCloudKeyRecord, PCloudKeyVault, ZaloDb, thread_type};

const VERIFY_THROTTLE_MS: i64 = 1_800_000;
const FOURTEEN_DAYS_MS: i64 = 14 * 24 * 60 * 60 * 1000;
const MIGRATION_CHUNK_SIZE: usize = 1024 * 1024;
const BACKUP_CHUNK_SIZE: usize = 1024 * 1024;
const BULK_DOWNLOAD_BATCH_SIZE: usize = 100;
const DASHBOARD_ITEMS_LIMIT: usize = 500;
const MAX_SYNC_PAGES: usize = 50;
const MAX_SYNC_BATCHES: usize = 6;
const ZCLOUD_QUEUE_CURSOR_KEY: &str = "sync_queue";
const BACKUP_NOT_CREATED_CODE: i64 = 1001;

struct ZCloudInner {
    my_uid: RwLock<String>,
    db: ZaloDb,
    vault: PCloudKeyVault,
    client: RwLock<ZaloClient>,
    ws: RwLock<WsHandle>,
    rsa_key: RwLock<Option<PCloudRsaKeyPair>>,
    pending_key_session: RwLock<Option<String>>,
    last_verify_ms: AtomicI64,
    grace_cancel: Arc<AtomicBool>,
    bulk_running: AtomicBool,
    pc2mb_backup_running: AtomicBool,
    sync_lock: tokio::sync::Mutex<()>,
}

struct RunningGuard<'a>(&'a AtomicBool);

impl Drop for RunningGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Thread-safe coordinator for ZCloud, ZFamily, Personal Cloud RSA keys, and PC-to-Mobile backups.
#[derive(Clone)]
pub struct ZCloudService {
    inner: Arc<ZCloudInner>,
}

/// Unified ZCloud/ZFamily/Backup status snapshot rendered by the dashboard UI.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ZCloudDashboardSnapshot {
    pub has_rsa_key: bool,
    pub rsa_key_version: i32,
    pub usage: ZCloudUsage,
    pub info: ZCloudInfo,
    pub settings: ZCloudSettings,
    pub family_profile: Option<ZFamilyProfile>,
    pub family_usage: Vec<ZFamilyUsageItem>,
    pub backup_metadata: Option<BackupMsgMetadata>,
    pub local_usage_bytes: i64,
    pub local_item_count: usize,
    #[serde(default)]
    pub items: Vec<DbZCloudItem>,
}

impl ZCloudService {
    /// Creates a [`ZCloudService`] and restores any DPAPI-persisted Personal Cloud RSA keypair for `my_uid`.
    pub fn new(
        my_uid: String,
        db: ZaloDb,
        vault: PCloudKeyVault,
        client: ZaloClient,
        ws: WsHandle,
    ) -> Self {
        let clean_uid = resolve_uid(&my_uid, &client);
        let loaded_key = load_rsa_key_for_uid(&vault, &clean_uid);

        Self {
            inner: Arc::new(ZCloudInner {
                my_uid: RwLock::new(clean_uid),
                db,
                vault,
                client: RwLock::new(client),
                ws: RwLock::new(ws),
                rsa_key: RwLock::new(loaded_key),
                pending_key_session: RwLock::new(None),
                last_verify_ms: AtomicI64::new(0),
                grace_cancel: Arc::new(AtomicBool::new(false)),
                bulk_running: AtomicBool::new(false),
                pc2mb_backup_running: AtomicBool::new(false),
                sync_lock: tokio::sync::Mutex::new(()),
            }),
        }
    }

    /// Rebinds the underlying HTTP and WebSocket transports in place; resets session/key state only when `my_uid` changes.
    pub fn rebind_transport(&self, client: ZaloClient, ws: WsHandle, my_uid: &str) {
        let next_uid = resolve_uid(my_uid, &client);
        {
            let mut guard = self.inner.client.write().unwrap_or_else(|e| e.into_inner());
            *guard = client;
        }
        {
            let mut guard = self.inner.ws.write().unwrap_or_else(|e| e.into_inner());
            *guard = ws;
        }
        let uid_changed = {
            let mut guard = self.inner.my_uid.write().unwrap_or_else(|e| e.into_inner());
            let changed = *guard != next_uid;
            *guard = next_uid.clone();
            changed
        };
        if uid_changed {
            {
                let mut guard = self
                    .inner
                    .pending_key_session
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                *guard = None;
            }
            self.inner.last_verify_ms.store(0, Ordering::Release);
            let next_key = load_rsa_key_for_uid(&self.inner.vault, &next_uid);
            let mut guard = self.inner.rsa_key.write().unwrap_or_else(|e| e.into_inner());
            *guard = next_key;
        } else if !self.has_rsa_key() {
            let next_key = load_rsa_key_for_uid(&self.inner.vault, &next_uid);
            if next_key.is_some() {
                let mut guard = self.inner.rsa_key.write().unwrap_or_else(|e| e.into_inner());
                *guard = next_key;
            }
        }
    }

    /// Returns the currently bound account UID.
    pub fn my_uid(&self) -> String {
        self.inner
            .my_uid
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Returns `true` when an active Personal Cloud RSA keypair is loaded in memory.
    pub fn has_rsa_key(&self) -> bool {
        self.inner
            .rsa_key
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    /// Returns the version of the loaded Personal Cloud RSA keypair, if any.
    pub fn key_version(&self) -> Option<i32> {
        self.inner
            .rsa_key
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|pair| pair.version)
    }

    /// Returns the currently pending mobile key-transfer `session_id`, if any.
    pub fn pending_key_session(&self) -> Option<String> {
        self.inner
            .pending_key_session
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Signals any active [`ZCloudService::grace_period_bulk_download`] loop to stop after the current item.
    pub fn cancel_grace_download(&self) {
        self.inner.grace_cancel.store(true, Ordering::Release);
    }

    /// Lists local ZCloud items using filtered/paginated SQLite queries (`exclude_hidden_threads`, `offset`, `limit`).
    #[allow(clippy::too_many_arguments)]
    pub fn list_items(
        &self,
        thread_id: Option<&str>,
        thread_type: Option<i32>,
        msg_type_prefix: Option<&str>,
        sort_by_size: bool,
        desc: bool,
        exclude_hidden_threads: bool,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<DbZCloudItem>> {
        self.inner
            .db
            .list_zcloud_items_filtered(
                thread_id,
                thread_type,
                msg_type_prefix,
                sort_by_size,
                desc,
                exclude_hidden_threads,
                offset,
                limit,
            )
            .context("Failed to list filtered ZCloud items")
    }

    /// Refreshes cloud usage, subscription info, settings, ZFamily membership, backup metadata, and local DB stats.
    pub async fn refresh_dashboard(&self) -> Result<ZCloudDashboardSnapshot> {
        self.refresh_dashboard_with_options(true, 0, DASHBOARD_ITEMS_LIMIT)
            .await
    }

    /// Refreshes the ZCloud dashboard snapshot with explicit hidden-thread filtering and `offset`/`limit` pagination.
    pub async fn refresh_dashboard_with_options(
        &self,
        exclude_hidden_threads: bool,
        offset: usize,
        limit: usize,
    ) -> Result<ZCloudDashboardSnapshot> {
        let client = self.client();
        let ws = self.ws();
        let usage_fut = async {
            match client.get_zcloud_usage_v2().await {
                Ok(usage) => Ok(usage),
                Err(err) => {
                    tracing::debug!(error = %err, "get_zcloud_usage_v2 unavailable; falling back to get_mycloud_usage");
                    client.get_mycloud_usage().await
                }
            }
        };

        let info_fut = async {
            match client.get_cloud_info().await {
                Ok(info) => Ok(info),
                Err(err) if is_expected_free_tier_error(&err) => {
                    tracing::debug!(error = %err, "ZCloud info unavailable for current tier");
                    Ok(ZCloudInfo::default())
                }
                Err(err) => Err(err),
            }
        };

        let settings_fut = async {
            match client.get_cloud_settings().await {
                Ok(settings) => Ok(settings),
                Err(err) if is_expected_free_tier_error(&err) => {
                    tracing::debug!(error = %err, "ZCloud settings unavailable for current tier");
                    Ok(ZCloudSettings::default())
                }
                Err(err) => Err(err),
            }
        };

        let family_profile_fut = async {
            match client.get_family_profile().await {
                Ok(profile) => Some(profile),
                Err(err) => {
                    tracing::debug!(error = %err, "ZFamily profile unavailable");
                    None
                }
            }
        };

        let family_usage_fut = async {
            match client.get_family_usage().await {
                Ok(items) => items,
                Err(err) => {
                    tracing::debug!(error = %err, "ZFamily usage unavailable");
                    Vec::new()
                }
            }
        };

        let backup_meta_fut = async {
            match ws.backup_get_metadata().await {
                Ok(val) => parse_backup_metadata(&val),
                Err(err) => {
                    tracing::debug!(error = %err, "Backup metadata unavailable");
                    None
                }
            }
        };

        let (usage_res, info_res, settings_res, family_profile, family_usage, backup_metadata) = tokio::join!(
            usage_fut,
            info_fut,
            settings_fut,
            family_profile_fut,
            family_usage_fut,
            backup_meta_fut,
        );

        let usage = usage_res.context("Failed to fetch ZCloud/MyCloud usage")?;
        let info = info_res.context("Failed to fetch ZCloud info")?;
        let settings = settings_res.context("Failed to fetch ZCloud settings")?;
        let (local_usage_bytes, local_item_count) = self
            .inner
            .db
            .get_zcloud_local_usage_filtered(exclude_hidden_threads)
            .context("Failed to read local ZCloud usage stats")?;
        let items = self.list_items(
            None,
            None,
            None,
            false,
            true,
            exclude_hidden_threads,
            offset,
            limit,
        )?;

        let (has_rsa_key, rsa_key_version) = {
            let guard = self.inner.rsa_key.read().unwrap_or_else(|e| e.into_inner());
            match guard.as_ref() {
                Some(pair) => (true, pair.version),
                None => (false, 0),
            }
        };

        Ok(ZCloudDashboardSnapshot {
            has_rsa_key,
            rsa_key_version,
            usage,
            info,
            settings,
            family_profile,
            family_usage,
            backup_metadata,
            local_usage_bytes,
            local_item_count,
            items,
        })
    }

    /// Paginates `/cloudmedia/queue/pc/verify` (single batch up to `MAX_SYNC_PAGES`) and upserts returned ZCloud items.
    pub async fn sync_queue(&self, force_reset: bool) -> Result<usize> {
        self.sync_queue_batch_with_params(force_reset, 1, &[], 2, force_reset)
            .await
            .map(|(n, _)| n)
    }

    /// Paginates `/cloudmedia/queue/pc/verify` across multiple continuation batches until drained
    /// or `MAX_SYNC_BATCHES` is reached.
    pub async fn sync_queue_complete(&self, force_reset: bool) -> Result<usize> {
        let mut total_synced = 0usize;
        for batch_idx in 0..MAX_SYNC_BATCHES {
            let (batch_synced, hit_page_cap) = self
                .sync_queue_batch_with_params(batch_idx == 0 && force_reset, 1, &[], 2, false)
                .await?;
            total_synced += batch_synced;
            if !hit_page_cap {
                break;
            }
        }
        if force_reset {
            self.client()
                .submit_cloud_verify_action("cloud_queue")
                .await
                .context("Failed to acknowledge ZCloud queue reset")?;
        }
        Ok(total_synced)
    }

    async fn sync_queue_with_params(
        &self,
        force_reset: bool,
        load_type: i32,
        list_noise_ids: &[String],
        tracking_source: i32,
    ) -> Result<usize> {
        self.sync_queue_batch_with_params(
            force_reset,
            load_type,
            list_noise_ids,
            tracking_source,
            force_reset,
        )
        .await
        .map(|(n, _)| n)
    }

    async fn sync_queue_batch_with_params(
        &self,
        force_reset: bool,
        load_type: i32,
        list_noise_ids: &[String],
        tracking_source: i32,
        ack_reset: bool,
    ) -> Result<(usize, bool)> {
        let _sync_guard = self.inner.sync_lock.lock().await;
        let client = self.client();
        let my_uid = self.my_uid();
        let targeted_verify = !list_noise_ids.is_empty();

        if force_reset && let Err(err) = client.reset_zcloud_queue().await {
            tracing::warn!(
                error = %err,
                "Failed to reset remote ZCloud queue; continuing local reset and sync"
            );
        }

        let mut last_noise_id = if force_reset {
            String::new()
        } else {
            self.inner
                .db
                .get_zcloud_cursor(ZCLOUD_QUEUE_CURSOR_KEY)
                .context("Failed to read persisted ZCloud sync cursor")?
                .unwrap_or_default()
                .trim()
                .to_string()
        };

        let mut total_synced = 0usize;
        let mut reset_applied = false;
        let mut hit_page_cap = false;
        let mut request_ids = list_noise_ids;
        let mut seen_cursors = HashSet::new();
        if !last_noise_id.is_empty() {
            seen_cursors.insert(last_noise_id.clone());
        }

        for page_idx in 0..MAX_SYNC_PAGES {
            let page = client
                .verify_cloud_queue(&last_noise_id, load_type, request_ids, tracking_source)
                .await
                .context("Failed to verify ZCloud queue page")?;
            request_ids = &[];

            if force_reset && !reset_applied {
                self.inner
                    .db
                    .clear_zcloud_items()
                    .context("Failed to clear local ZCloud items")?;
                self.inner
                    .db
                    .set_zcloud_cursor(ZCLOUD_QUEUE_CURSOR_KEY, "")
                    .context("Failed to reset ZCloud sync cursor")?;
                reset_applied = true;
            }

            let mut upserts = Vec::new();
            let mut delete_noise_ids = Vec::new();
            let mut delete_threads = Vec::new();
            for raw in &page.items {
                if raw.action == 2 {
                    let clean_id = raw.noise_id.trim();
                    if !clean_id.is_empty() {
                        delete_noise_ids.push(clean_id.to_string());
                    }
                } else if raw.action == 3 {
                    let msg_info = normalize_json_value(&raw.msg_info);
                    let src_id = json_str(
                        msg_info.as_ref(),
                        &["srcId", "uidFrom", "fromUid", "src_id", "from_uid"],
                    );
                    let dest_id = json_str(
                        msg_info.as_ref(),
                        &["destId", "idTo", "toUid", "dest_id", "to_uid"],
                    );
                    let dest_type = json_i32(msg_info.as_ref(), &["destType", "dest_type"]);
                    let (tid, tt) = resolve_thread_identity(
                        &my_uid,
                        &src_id,
                        &dest_id,
                        dest_type,
                        msg_info.as_ref(),
                    );
                    if !tid.is_empty() {
                        let raw_ts = if raw.ts > 0 { raw.ts } else { raw.cli_ts };
                        let max_ts = if raw_ts > 0 {
                            normalize_ts_ms(raw_ts)
                        } else {
                            i64::MAX
                        };
                        delete_threads.push((tid, tt, max_ts));
                    }
                } else if let Some(db_item) = raw_item_to_db_item(&my_uid, raw) {
                    upserts.push(db_item);
                }
            }

            if !upserts.is_empty() {
                self.inner
                    .db
                    .upsert_zcloud_items(&upserts)
                    .context("Failed to upsert synced ZCloud items")?;
                total_synced += upserts.len();
            }
            if !delete_noise_ids.is_empty() {
                self.inner
                    .db
                    .delete_zcloud_items_by_noise_ids(&delete_noise_ids)
                    .context("Failed to delete removed ZCloud items during queue sync")?;
            }
            for (tid, tt, max_ts) in delete_threads {
                self.inner
                    .db
                    .delete_zcloud_items_for_thread_before(&tid, tt, max_ts)
                    .context("Failed to delete thread ZCloud items during queue sync")?;
            }

            let next_cursor = if !page.last_noise_id.trim().is_empty() {
                page.last_noise_id.trim().to_string()
            } else {
                page.items
                    .last()
                    .map(|item| item.noise_id.trim().to_string())
                    .unwrap_or_default()
            };

            let is_cycle = !next_cursor.is_empty() && !seen_cursors.insert(next_cursor.clone());

            if !targeted_verify && !next_cursor.is_empty() && !is_cycle {
                self.inner
                    .db
                    .set_zcloud_cursor(ZCLOUD_QUEUE_CURSOR_KEY, &next_cursor)
                    .context("Failed to persist ZCloud sync cursor")?;
            }

            if !page.has_more || page.items.is_empty() || next_cursor.is_empty() || is_cycle {
                if is_cycle && page.has_more && !page.items.is_empty() {
                    tracing::warn!(
                        cursor = %next_cursor,
                        page = page_idx + 1,
                        "ZCloud queue sync detected cursor cycle; stopping pagination"
                    );
                }
                break;
            }
            if page_idx + 1 == MAX_SYNC_PAGES {
                hit_page_cap = true;
                tracing::warn!(
                    max_pages = MAX_SYNC_PAGES,
                    cursor = %next_cursor,
                    "ZCloud queue sync reached MAX_SYNC_PAGES limit; stopping pagination"
                );
            }
            last_noise_id = next_cursor;
        }

        if ack_reset {
            client
                .submit_cloud_verify_action("cloud_queue")
                .await
                .context("Failed to acknowledge ZCloud queue reset")?;
        }

        Ok((total_synced, hit_page_cap))
    }

    /// Processes real-time `cmd = 620` ZCloud push events (add, delete, delete thread, reset cloud).
    pub async fn handle_ws_push(&self, raw: &serde_json::Value) -> Result<()> {
        let root = unwrap_push_root(raw);
        if let Some(items) = root
            .get("items")
            .or_else(|| root.get("listItems"))
            .or_else(|| root.get("mediaItems"))
            .or_else(|| root.get("list"))
            .and_then(|v| v.as_array())
        {
            for item in items {
                self.process_push_entry(item).await?;
            }
            return Ok(());
        }

        self.process_push_entry(root.as_ref()).await
    }

    async fn process_push_entry(&self, entry: &serde_json::Value) -> Result<()> {
        let my_uid = self.my_uid();
        match parse_push_action(entry) {
            Some(1) => {
                let raw_item: ZCloudItemRaw = serde_json::from_value(entry.clone())
                    .context("Failed to deserialize ZCloud push add item")?;
                if let Some(db_item) = raw_item_to_db_item(&my_uid, &raw_item) {
                    self.inner
                        .db
                        .upsert_zcloud_items(&[db_item])
                        .context("Failed to upsert pushed ZCloud item")?;
                }
            }
            Some(2) => {
                let noise_ids = extract_remove_noise_ids(entry);
                if !noise_ids.is_empty() {
                    self.inner
                        .db
                        .delete_zcloud_items_by_noise_ids(&noise_ids)
                        .context("Failed to delete ZCloud items by noise_id")?;
                }
                let zkeys = extract_remove_zkeys(entry);
                if !zkeys.is_empty() {
                    self.inner
                        .db
                        .delete_zcloud_items_by_zkeys(&zkeys)
                        .context("Failed to delete ZCloud items by zKey")?;
                }
            }
            Some(3) => {
                if let Some((thread_id, t_type, max_ts_ms)) =
                    extract_del_thread_target(&my_uid, entry)
                {
                    self.inner
                        .db
                        .delete_zcloud_items_for_thread_before(&thread_id, t_type, max_ts_ms)
                        .context("Failed to delete ZCloud items for thread")?;
                }
            }
            Some(5) => {
                self.inner.last_verify_ms.store(0, Ordering::Release);
                let _ = self.sync_queue(true).await?;
            }
            other => {
                tracing::debug!(action = ?other, "Ignoring unhandled ZCloud push action");
            }
        }
        Ok(())
    }

    /// Processes `cmd = 621` verification triggers (`mycloudMedia`), returning `true` if a queue sync ran.
    pub async fn handle_need_verify(&self, raw: &serde_json::Value) -> Result<bool> {
        let client = self.client();
        let my_uid = self.my_uid();
        let media = extract_mycloud_media(raw);
        let force_verify = json_bool(media.as_ref(), &["forceVerify", "force_verify"]);
        let force_reset = json_bool(media.as_ref(), &["forceReset", "force_reset"]);
        let audit_local = json_bool(
            media.as_ref(),
            &["auditLocalCloudQueue", "audit_local_cloud_queue"],
        );
        let correct_cloud_key = json_i32(
            media.as_ref(),
            &["correctCloudKey", "correct_cloud_key"],
        ) == Some(1)
            || json_bool(media.as_ref(), &["correctCloudKey", "correct_cloud_key"]);
        let remote_last_noise_id =
            json_str(media.as_ref(), &["lastNoiseId", "last_noise_id"]);
        let tracking_source = json_i32(media.as_ref(), &["tracking_source", "trackingSource"])
            .or_else(|| json_i32(raw, &["tracking_source", "trackingSource"]))
            .unwrap_or(2);
        let load_type = json_i32(media.as_ref(), &["loadType", "load_type"])
            .or_else(|| json_i32(raw, &["loadType", "load_type"]))
            .unwrap_or(1);

        let (inline_items, delete_noise_ids, verify_noise_ids) =
            extract_need_verify_media_items(&my_uid, media.as_ref(), raw);

        if correct_cloud_key {
            if !my_uid.is_empty()
                && self
                    .inner
                    .vault
                    .load_for_uid(&my_uid)
                    .context("Failed to inspect Personal Cloud key vault")?
                    .is_some()
            {
                self.inner
                    .vault
                    .clear()
                    .context("Failed to clear Personal Cloud key vault")?;
            }
            {
                let mut guard = self.inner.rsa_key.write().unwrap_or_else(|e| e.into_inner());
                *guard = None;
            }
            {
                let mut guard = self
                    .inner
                    .pending_key_session
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                *guard = None;
            }
            client
                .submit_cloud_verify_action("correct_cloud_key")
                .await
                .context("Failed to acknowledge correct_cloud_key")?;
        }

        let now_ms = Utc::now().timestamp_millis();
        let last_ms = self.inner.last_verify_ms.load(Ordering::Acquire);
        let forced = force_verify
            || force_reset
            || audit_local
            || !inline_items.is_empty()
            || !delete_noise_ids.is_empty()
            || !verify_noise_ids.is_empty();
        if !forced && last_ms > 0 && now_ms.saturating_sub(last_ms) < VERIFY_THROTTLE_MS {
            return Ok(false);
        }

        if !delete_noise_ids.is_empty() {
            self.inner
                .db
                .delete_zcloud_items_by_noise_ids(&delete_noise_ids)
                .context("Failed to delete removed need_verify mediaItems")?;
        }

        if !inline_items.is_empty() {
            self.inner
                .db
                .upsert_zcloud_items(&inline_items)
                .context("Failed to upsert need_verify mediaItems")?;
        }

        if (!inline_items.is_empty() || !delete_noise_ids.is_empty())
            && verify_noise_ids.is_empty()
            && !force_reset
            && !force_verify
            && !audit_local
        {
            let cursor_val = if !remote_last_noise_id.is_empty() {
                remote_last_noise_id
            } else {
                inline_items
                    .last()
                    .map(|item| item.noise_id.clone())
                    .unwrap_or_default()
            };
            if !cursor_val.is_empty() {
                self.inner
                    .db
                    .set_zcloud_cursor(ZCLOUD_QUEUE_CURSOR_KEY, &cursor_val)
                    .context("Failed to persist need_verify ZCloud cursor")?;
            }
            self.inner.last_verify_ms.store(now_ms, Ordering::Release);
            return Ok(true);
        }

        let local_cursor = self
            .inner
            .db
            .get_zcloud_cursor(ZCLOUD_QUEUE_CURSOR_KEY)
            .context("Failed to read local ZCloud cursor")?
            .unwrap_or_default();
        let local_last_noise_id = if !local_cursor.trim().is_empty() {
            local_cursor.trim().to_string()
        } else {
            self.inner
                .db
                .get_zcloud_last_noise_id()
                .context("Failed to read local ZCloud last noise_id")?
                .unwrap_or_default()
        };

        let noise_differs = !remote_last_noise_id.is_empty()
            && remote_last_noise_id != local_last_noise_id;

        if forced || noise_differs {
            let _ = self
                .sync_queue_with_params(force_reset, load_type, &verify_noise_ids, tracking_source)
                .await?;
            self.inner.last_verify_ms.store(now_ms, Ordering::Release);
            return Ok(true);
        }

        self.inner.last_verify_ms.store(now_ms, Ordering::Release);
        Ok(false)
    }

    /// Initiates a Personal Cloud RSA key transfer request to mobile and returns the `sessionId` UUID v4.
    pub async fn request_key_from_mobile(&self) -> Result<String> {
        let session_id = new_uuid_v4();
        let host = desktop_computer_name();
        let prev_session = {
            let mut guard = self
                .inner
                .pending_key_session
                .write()
                .unwrap_or_else(|e| e.into_inner());
            let prev = guard.clone();
            *guard = Some(session_id.clone());
            prev
        };

        if let Err(err) = self.client().request_cloud_key(&host, &session_id).await {
            let mut guard = self
                .inner
                .pending_key_session
                .write()
                .unwrap_or_else(|e| e.into_inner());
            if guard.as_deref() == Some(session_id.as_str()) {
                *guard = prev_session;
            }
            return Err(err).context("Failed to request Personal Cloud key from mobile");
        }
        Ok(session_id)
    }

    /// Finalizes a Personal Cloud RSA key transfer, normalizing PKCS#1 -> PKCS#8 and persisting to DPAPI vault.
    pub fn complete_pcloud_key_transfer(
        &self,
        key_version: i32,
        public_key_spki_b64: &str,
        decrypted_pkcs1_priv_b64: &str,
    ) -> Result<()> {
        self.complete_pcloud_key_transfer_inner(
            None,
            key_version,
            public_key_spki_b64,
            decrypted_pkcs1_priv_b64,
        )
    }

    /// Finalizes a Personal Cloud RSA key transfer only if `session_id` matches the active [`Self::request_key_from_mobile`] session.
    pub fn complete_pcloud_key_transfer_for_session(
        &self,
        session_id: &str,
        key_version: i32,
        public_key_spki_b64: &str,
        decrypted_pkcs1_priv_b64: &str,
    ) -> Result<()> {
        self.complete_pcloud_key_transfer_inner(
            Some(session_id),
            key_version,
            public_key_spki_b64,
            decrypted_pkcs1_priv_b64,
        )
    }

    fn complete_pcloud_key_transfer_inner(
        &self,
        expected_session_id: Option<&str>,
        key_version: i32,
        public_key_spki_b64: &str,
        decrypted_pkcs1_priv_b64: &str,
    ) -> Result<()> {
        if let Some(incoming_sid) = expected_session_id {
            let clean_incoming = incoming_sid.trim();
            if clean_incoming.is_empty() {
                bail!("Personal Cloud key transfer session_id must not be empty");
            }
            if let Some(expected) = self.pending_key_session()
                && expected != clean_incoming
            {
                bail!(
                    "Personal Cloud key transfer session mismatch: expected {expected}, got {clean_incoming}"
                );
            }
        }

        let my_uid = self.my_uid();
        if my_uid.trim().is_empty() {
            bail!("Cannot persist Personal Cloud key without an active account UID");
        }

        let spki_trimmed = public_key_spki_b64.trim();
        let priv_trimmed = decrypted_pkcs1_priv_b64.trim();
        if spki_trimmed.is_empty() || priv_trimmed.is_empty() {
            bail!("Public SPKI key and private RSA key must not be empty");
        }

        let pkcs8_b64 = match wrap_pkcs1_to_pkcs8_der(priv_trimmed) {
            Ok(pkcs8_der) => encode_base64(&pkcs8_der),
            Err(_) => priv_trimmed.to_string(),
        };

        let keypair = PCloudRsaKeyPair::from_spki_and_private_b64(
            spki_trimmed,
            &pkcs8_b64,
            key_version,
        )
        .context("Invalid Personal Cloud RSA keypair material")?;

        let record = PCloudKeyRecord {
            uid: my_uid,
            public_key_spki_b64: spki_trimmed.to_string(),
            private_key_pkcs8_b64: pkcs8_b64,
            key_version,
            created_at_ms: Utc::now().timestamp_millis(),
        };
        self.inner
            .vault
            .save(&record)
            .context("Failed to persist Personal Cloud key record to DPAPI vault")?;

        {
            let mut guard = self.inner.rsa_key.write().unwrap_or_else(|e| e.into_inner());
            *guard = Some(keypair);
        }
        {
            let mut guard = self
                .inner
                .pending_key_session
                .write()
                .unwrap_or_else(|e| e.into_inner());
            *guard = None;
        }
        Ok(())
    }

    /// Downloads a ZCloud/MyCloud item by `noise_id`, decrypts it if encrypted, verifies plaintext MD5, and writes atomically.
    pub async fn download_and_decrypt_item(
        &self,
        noise_id: &str,
        dest_path: &Path,
    ) -> Result<PathBuf> {
        let clean_noise_id = noise_id.trim();
        if clean_noise_id.is_empty() {
            bail!("noise_id must not be empty");
        }

        let item = self
            .inner
            .db
            .get_zcloud_item_by_noise_id(clean_noise_id)
            .context("Failed to query local ZCloud item")?
            .ok_or_else(|| anyhow!("ZCloud item not found locally: {clean_noise_id}"))?;

        let urls = self
            .client()
            .get_cloud_download_urls(&[clean_noise_id.to_string()])
            .await
            .context("Failed to resolve ZCloud download URL")?;
        let download_url = urls
            .get(clean_noise_id)
            .or_else(|| urls.values().next())
            .ok_or_else(|| anyhow!("Missing download URL for ZCloud item {clean_noise_id}"))?;

        self.download_decrypt_and_write_item(&item, download_url, dest_path)
            .await
    }

    /// Downloads and decrypts selected ZCloud items into `dest_dir` in batches of up to 100 download URLs, returning `(downloaded_count, failed_count, was_cancelled)`.
    pub async fn grace_period_bulk_download(
        &self,
        dest_dir: &Path,
        item_ids: Vec<String>,
        on_progress: impl Fn(usize, usize),
    ) -> Result<(usize, usize, bool)> {
        if self
            .inner
            .bulk_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            bail!("ZCloud bulk download is already in progress");
        }
        let _running_guard = RunningGuard(&self.inner.bulk_running);
        self.inner.grace_cancel.store(false, Ordering::Release);
        tokio::fs::create_dir_all(dest_dir)
            .await
            .with_context(|| format!("Failed to create destination directory {}", dest_dir.display()))?;

        let mut seen_ids = HashSet::with_capacity(item_ids.len());
        let mut clean_ids = Vec::with_capacity(item_ids.len());
        for raw_id in item_ids {
            let trimmed = raw_id.trim();
            if !trimmed.is_empty() && seen_ids.insert(trimmed.to_string()) {
                clean_ids.push(trimmed.to_string());
            }
        }

        let total = clean_ids.len();
        if total == 0 {
            return Ok((0, 0, false));
        }

        let client = self.client();
        let mut used_names = HashSet::with_capacity(total);
        let mut downloaded = 0usize;
        let mut failed = 0usize;
        let mut was_cancelled = false;

        for batch in clean_ids.chunks(BULK_DOWNLOAD_BATCH_SIZE) {
            if self.inner.grace_cancel.load(Ordering::Acquire) {
                was_cancelled = true;
                break;
            }

            let urls = client
                .get_cloud_download_urls(batch)
                .await
                .context("Failed to resolve batch ZCloud download URLs")?;

            for clean_id in batch {
                if self.inner.grace_cancel.load(Ordering::Acquire) {
                    was_cancelled = true;
                    break;
                }

                let item = match self.inner.db.get_zcloud_item_by_noise_id(clean_id) {
                    Ok(Some(item)) => item,
                    Ok(None) => {
                        tracing::warn!(
                            noise_id = %clean_id,
                            "Skipping missing local ZCloud item during bulk download"
                        );
                        failed += 1;
                        on_progress(downloaded + failed, total);
                        continue;
                    }
                    Err(err) => {
                        tracing::warn!(
                            noise_id = %clean_id,
                            error = %err,
                            "Skipping unreadable local ZCloud item during bulk download"
                        );
                        failed += 1;
                        on_progress(downloaded + failed, total);
                        continue;
                    }
                };

                let Some(download_url) = urls
                    .get(clean_id.as_str())
                    .or_else(|| (batch.len() == 1).then(|| urls.values().next()).flatten())
                else {
                    tracing::warn!(
                        noise_id = %clean_id,
                        "Missing download URL for ZCloud item during bulk download"
                    );
                    failed += 1;
                    on_progress(downloaded + failed, total);
                    continue;
                };

                let base_name = suggest_filename_for_item(&item);
                let unique_name = deduplicate_filename(&base_name, &mut used_names);
                let dest_path = dest_dir.join(unique_name);

                match self
                    .download_decrypt_and_write_item(&item, download_url, &dest_path)
                    .await
                {
                    Ok(_) => downloaded += 1,
                    Err(err) => {
                        tracing::warn!(
                            noise_id = %clean_id,
                            error = %err,
                            "Failed to download/decrypt ZCloud item during bulk download"
                        );
                        failed += 1;
                    }
                }
                on_progress(downloaded + failed, total);
            }

            if was_cancelled {
                break;
            }
        }

        Ok((downloaded, failed, was_cancelled))
    }

    async fn download_decrypt_and_write_item(
        &self,
        item: &DbZCloudItem,
        download_url: &str,
        dest_path: &Path,
    ) -> Result<PathBuf> {
        let downloaded_bytes = self
            .client()
            .download_zcloud_bytes(download_url)
            .await
            .context("Failed to download ZCloud media bytes")?;

        let encrypt_info = parse_json_str_or_value(&item.encrypt_info_json);
        let mut encrypt_key = json_str(
            encrypt_info.as_ref(),
            &["encryptKey", "encrypt_key", "encKey", "pcloudSession", "pcloudsession"],
        );
        if encrypt_key.is_empty()
            && let Some(url_session) = zalo_proto::extract_pcloudsession_from_url(download_url)
        {
            encrypt_key = url_session;
        }
        let algo_version = json_i32(encrypt_info.as_ref(), &["algoVersion", "algo_version"])
            .unwrap_or(0);

        let output_bytes: Cow<'_, [u8]> = if encrypt_key.is_empty() {
            Cow::Borrowed(&downloaded_bytes)
        } else {
            let keypair = self.cloned_rsa_key()?;
            tracing::debug!(
                noise_id = %item.noise_id,
                algo_version,
                "Decrypting Personal Cloud media"
            );
            let plain = keypair
                .decrypt_pcloud_media(&encrypt_key, &downloaded_bytes)
                .context("Failed to decrypt Personal Cloud media payload")?;
            Cow::Owned(plain)
        };

        let expected_md5 = resolve_expected_md5(item);
        if !expected_md5.is_empty() {
            let plain_md5 = md5_hex(output_bytes.as_ref());
            if plain_md5 != expected_md5 {
                bail!(
                    "MD5 checksum mismatch for ZCloud item {}: expected {expected_md5}, got {plain_md5}",
                    item.noise_id
                );
            }
        }

        write_bytes_atomic(dest_path, output_bytes.as_ref())
            .await
            .with_context(|| format!("Failed to write decrypted media to {}", dest_path.display()))?;

        Ok(dest_path.to_path_buf())
    }

    /// Migrates a chat message to ZCloud via fast-path recent migration (< 14 days, non-E2EE) or RSA-wrapped chunked encrypted upload.
    pub async fn migrate_message_to_zcloud(
        &self,
        msg: &DbMessage,
        media_bytes: Option<&[u8]>,
        media_ext_info: Option<&serde_json::Value>,
        use_block_ctr: bool,
    ) -> Result<Option<DbZCloudItem>> {
        let client = self.client();
        let my_uid = self.my_uid();
        let now_ms = Utc::now().timestamp_millis();
        let msg_ts_ms = normalize_ts_ms(msg.ts);
        let is_recent = msg_ts_ms > 0 && now_ms.saturating_sub(msg_ts_ms) < FOURTEEN_DAYS_MS;
        let is_e2ee = is_e2ee_message(msg);

        let src_id = if msg.uid_from.trim().is_empty() {
            my_uid.trim()
        } else {
            msg.uid_from.trim()
        };
        let (dest_id, dest_type) = if msg.thread_type == thread_type::GROUP {
            (msg.thread_id.trim().strip_prefix('g').unwrap_or(msg.thread_id.trim()), 6)
        } else if msg.is_self {
            (msg.thread_id.trim(), 3)
        } else {
            (my_uid.trim(), 3)
        };
        let z_key = format!("{}_{}_{}", msg.cli_msg_id.trim(), dest_id, src_id);
        let msg_info = serde_json::json!({
            "cliMsgId": msg.cli_msg_id,
            "glbMsgId": msg.msg_id,
            "msgId": msg.msg_id,
            "msgType": msg.msg_type,
            "srcId": src_id,
            "destId": dest_id,
            "destType": dest_type,
            "threadId": msg.thread_id,
            "ts": msg_ts_ms,
            "cliTs": msg_ts_ms,
            "zKey": z_key,
        });

        if is_recent && !is_e2ee {
            let payload = serde_json::json!({
                "msgInfo": msg_info,
                "cliMsgId": msg.cli_msg_id,
                "glbMsgId": msg.msg_id,
                "msgId": msg.msg_id,
                "msgType": msg.msg_type,
                "srcId": src_id,
                "destId": dest_id,
                "destType": dest_type,
                "threadId": msg.thread_id,
                "ts": msg_ts_ms,
                "cliTs": msg_ts_ms,
                "zKey": z_key,
            });
            let mut maybe_raw = client
                .migrate_recent_to_zcloud(&payload)
                .await
                .context("Recent ZCloud migration request failed")?;
            if let Some(ref mut raw) = maybe_raw {
                backfill_migrated_raw_item(raw, &msg_info, media_ext_info, None, msg_ts_ms);
            }
            return self.persist_optional_raw_item(&my_uid, maybe_raw);
        }

        let plain_bytes = media_bytes
            .filter(|b| !b.is_empty())
            .ok_or_else(|| {
                if is_e2ee {
                    anyhow!("Decrypted media bytes are required to migrate E2EE messages to ZCloud")
                } else {
                    anyhow!("Media bytes are required to migrate messages older than 14 days")
                }
            })?;
        let keypair = self.cloned_rsa_key()?;

        let (cipher_bytes, e2e_session_b64, algo_version) = if use_block_ctr {
            let (ct, sess) = encrypt_media_block_ctr(plain_bytes)
                .context("AES-256-CTR media encryption failed")?;
            (ct, sess, 2)
        } else {
            let (ct, sess) = encrypt_media_linear(plain_bytes)
                .context("AES-256-GCM linear media encryption failed")?;
            (ct, sess, 1)
        };

        let session_raw = decode_base64(&e2e_session_b64)
            .context("Failed to decode generated e2esession key blob")?;
        let wrapped_media_key_b64 = keypair
            .encrypt_oaep_sha256_b64(&session_raw)
            .context("Failed to wrap media e2esession with Personal Cloud RSA public key")?;

        let plain_md5 = md5_hex(plain_bytes);
        let cipher_md5 = md5_hex(&cipher_bytes);
        let ext_info_val = match media_ext_info {
            Some(val) => val.clone(),
            None => serde_json::json!({
                "size": plain_bytes.len(),
                "checksum": plain_md5,
                "msgType": msg.msg_type,
            }),
        };
        let encrypted_ext = keypair
            .encrypt_media_ext_info(&ext_info_val.to_string())
            .context("Failed to encrypt ZCloud mediaExtInfo")?;

        let msi_json = msg_info.to_string();
        let ex_eci = serde_json::json!({
            "encryptKey": encrypted_ext.enc_key,
            "keyVer": encrypted_ext.key_version,
            "algoVersion": 1,
        })
        .to_string();
        let final_eci_val = serde_json::json!({
            "encryptKey": wrapped_media_key_b64,
            "keyVer": keypair.version,
            "algoVersion": algo_version,
        });
        let final_eci = final_eci_val.to_string();
        let final_mdck_json = serde_json::json!({
            "checksum": plain_md5,
            "cipherChecksum": cipher_md5,
            "size": plain_bytes.len(),
        })
        .to_string();

        let upload_urls = client
            .get_cloud_upload_urls(1)
            .await
            .context("Failed to allocate ZCloud upload URL")?;
        let upload_url = upload_urls
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("ZCloud upload URL response was empty"))?;

        let filesize = u64::try_from(cipher_bytes.len())
            .context("Encrypted media size exceeds u64 range")?;
        let mut final_response = None;
        let mut offset = 0u64;

        for chunk in cipher_bytes.chunks(MIGRATION_CHUNK_SIZE) {
            let chunk_len = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
            let is_last = offset.saturating_add(chunk_len) >= filesize;
            let resp = client
                .upload_cloud_chunk(
                    &upload_url,
                    filesize,
                    offset,
                    chunk.to_vec(),
                    &msi_json,
                    &encrypted_ext.enc_info,
                    &ex_eci,
                    is_last.then_some(final_mdck_json.as_str()),
                    is_last.then_some(final_eci.as_str()),
                )
                .await
                .with_context(|| format!("Failed to upload ZCloud chunk at offset {offset}"))?;
            let file_is_done = resp
                .get("file_is_done")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
                || json_i64(&resp, &["error_code", "errorCode"]) == Some(-904);
            final_response = Some(resp);
            if file_is_done {
                break;
            }
            offset = offset.saturating_add(chunk_len);
        }

        let mut maybe_raw = final_response.as_ref().and_then(unwrap_cloud_item_response);
        if let Some(ref mut raw) = maybe_raw {
            backfill_migrated_raw_item(
                raw,
                &msg_info,
                Some(&ext_info_val),
                Some(&final_eci_val),
                msg_ts_ms,
            );
        }

        self.persist_optional_raw_item(&my_uid, maybe_raw)
    }

    /// Exports local messages/DB into a gzip-compressed backup, coordinates WS `634`/`631`/`630`, and streams chunks via `upload_backup_pc2mb_chunk`.
    pub async fn create_and_upload_pc2mb_backup(
        &self,
        mut on_progress: impl FnMut(usize, usize),
    ) -> Result<BackupMsgMetadata> {
        if self
            .inner
            .pc2mb_backup_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            bail!("PC-to-Mobile backup upload is already in progress");
        }
        let _running_guard = RunningGuard(&self.inner.pc2mb_backup_running);

        let client = self.client();
        let ws = self.ws();

        let max_allowed_size = match ws.backup_get_configs().await {
            Ok(cfg) => {
                if let Ok(data) = check_ws_backup_response("backup_get_configs", &cfg) {
                    json_i64(data.as_ref(), &["maxSize", "max_size", "limitSize", "limit_size"])
                } else {
                    None
                }
            }
            Err(err) => {
                tracing::debug!(error = %err, "PC-to-Mobile backup config unavailable; proceeding with default chunking");
                None
            }
        };

        let db = self.inner.db.clone();
        let compressed_bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
            let exported_json = db
                .export_full_backup_json_redacting_e2ee_secrets()
                .context("Failed to export local database for PC-to-Mobile backup")?;
            let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
            encoder
                .write_all(exported_json.as_bytes())
                .context("Failed to compress PC-to-Mobile backup payload")?;
            encoder
                .finish()
                .context("Failed to finalize compressed PC-to-Mobile backup payload")
        })
        .await
        .context("PC-to-Mobile backup export/compression task panicked or was cancelled")??;
        let total_size = compressed_bytes.len();
        if total_size == 0 {
            bail!("Exported PC-to-Mobile backup payload is empty");
        }
        if let Some(limit) = max_allowed_size
            && limit > 0
            && i64::try_from(total_size).unwrap_or(i64::MAX) > limit
        {
            bail!(
                "Compressed backup size ({total_size} bytes) exceeds server limit ({limit} bytes)"
            );
        }

        let session_resp = ws
            .backup_create_session()
            .await
            .context("Failed to create PC-to-Mobile backup session")?;
        let session_data = check_ws_backup_response("backup_create_session", &session_resp)?;
        let mut bkid = json_str(
            session_data.as_ref(),
            &["bkid", "bkId", "bk_id", "backupId", "backup_id"],
        );
        if bkid.is_empty() {
            bail!("WS backup_create_session response did not include bkid");
        }

        let total_chunk = compressed_bytes.len().div_ceil(BACKUP_CHUNK_SIZE);
        let checksum = md5_hex(&compressed_bytes);
        let device_name = desktop_computer_name();
        let created_time = Utc::now().timestamp_millis();

        let init_payload = serde_json::json!({
            "bkid": bkid,
            "size": total_size,
            "totalChunk": total_chunk,
            "chunkSize": BACKUP_CHUNK_SIZE,
            "checksum": checksum,
            "pc_device_name": device_name,
            "pcDeviceName": device_name,
            "created_time": created_time,
        });
        let init_resp = ws
            .backup_init(init_payload)
            .await
            .context("Failed to initialize PC-to-Mobile backup upload")?;
        let init_data = check_ws_backup_response("backup_init", &init_resp)?;
        let init_bkid = json_str(
            init_data.as_ref(),
            &["bkid", "bkId", "bk_id", "backupId", "backup_id"],
        );
        if !init_bkid.is_empty() {
            bkid = init_bkid;
        }
        let init_expired_time = json_i64(
            init_data.as_ref(),
            &["expired_time", "expiredTime", "expireTime", "expire_time"],
        )
        .unwrap_or(0);

        let mut last_chunk_resp = None;
        for (chunk_id, chunk) in compressed_bytes.chunks(BACKUP_CHUNK_SIZE).enumerate() {
            let is_last = chunk_id + 1 == total_chunk;
            let resp = client
                .upload_backup_pc2mb_chunk(
                    &bkid,
                    chunk_id,
                    total_chunk,
                    total_size,
                    is_last,
                    chunk.to_vec(),
                )
                .await
                .with_context(|| {
                    format!("Failed to upload PC-to-Mobile backup chunk {chunk_id}/{total_chunk}")
                })?;
            last_chunk_resp = Some(resp);
            on_progress(chunk_id + 1, total_chunk);
        }

        if let Ok(meta_resp) = ws.backup_get_metadata().await
            && let Some(meta) = parse_backup_metadata(&meta_resp)
        {
            return Ok(meta);
        }

        if let Some(ref resp) = last_chunk_resp
            && let Some(meta) = parse_backup_metadata(resp)
        {
            return Ok(meta);
        }

        Ok(BackupMsgMetadata {
            bkid,
            size: i64::try_from(total_size).unwrap_or(i64::MAX),
            created_time,
            expired_time: init_expired_time,
            pc_device_name: device_name,
        })
    }

    /// Signals mobile over WebSocket (`cmd = 633`) to begin restoring the uploaded PC backup.
    pub async fn trigger_backup_restore(&self) -> Result<()> {
        let resp = self
            .ws()
            .backup_signal_restore()
            .await
            .context("Failed to send PC-to-Mobile backup restore signal")?;
        let _ = check_ws_backup_response("backup_signal_restore", &resp)?;
        Ok(())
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

    fn cloned_rsa_key(&self) -> Result<PCloudRsaKeyPair> {
        self.inner
            .rsa_key
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| anyhow!("Personal Cloud RSA keypair is not loaded; transfer key from mobile first"))
    }

    fn persist_optional_raw_item(
        &self,
        my_uid: &str,
        maybe_raw: Option<ZCloudItemRaw>,
    ) -> Result<Option<DbZCloudItem>> {
        let Some(raw_item) = maybe_raw else {
            return Ok(None);
        };
        let Some(db_item) = raw_item_to_db_item(my_uid, &raw_item) else {
            return Ok(None);
        };
        self.inner
            .db
            .upsert_zcloud_items(std::slice::from_ref(&db_item))
            .context("Failed to persist migrated ZCloud item")?;
        Ok(Some(db_item))
    }
}

fn resolve_uid(my_uid: &str, client: &ZaloClient) -> String {
    let trimmed = my_uid.trim();
    if trimmed.is_empty() {
        client.uid().trim().to_string()
    } else {
        trimmed.to_string()
    }
}

fn load_rsa_key_for_uid(vault: &PCloudKeyVault, uid: &str) -> Option<PCloudRsaKeyPair> {
    let clean_uid = uid.trim();
    if clean_uid.is_empty() {
        return None;
    }
    match vault.load_for_uid(clean_uid) {
        Ok(Some(record))
            if !record.public_key_spki_b64.trim().is_empty()
                && !record.private_key_pkcs8_b64.trim().is_empty() =>
        {
            match PCloudRsaKeyPair::from_spki_and_private_b64(
                &record.public_key_spki_b64,
                &record.private_key_pkcs8_b64,
                record.key_version,
            ) {
                Ok(pair) => Some(pair),
                Err(err) => {
                    tracing::warn!(error = %err, "Failed to parse persisted Personal Cloud RSA key");
                    None
                }
            }
        }
        Ok(_) => None,
        Err(err) => {
            tracing::warn!(error = %err, "Failed to load Personal Cloud key vault");
            None
        }
    }
}

/// Converts a protocol [`ZCloudItemRaw`] record into a SQLite-ready [`DbZCloudItem`].
pub fn raw_item_to_db_item(my_uid: &str, raw: &ZCloudItemRaw) -> Option<DbZCloudItem> {
    let noise_id = raw.noise_id.trim();
    if noise_id.is_empty() {
        return None;
    }

    let msg_info = normalize_json_value(&raw.msg_info);
    let media_info = normalize_json_value(&raw.media_info);
    let encrypt_info = normalize_json_value(&raw.encrypt_info);

    let cli_msg_id = json_str(
        msg_info.as_ref(),
        &["cliMsgId", "cli_msg_id", "cMsgId", "cMsgID"],
    );
    let glb_msg_id = json_str(
        msg_info.as_ref(),
        &["glbMsgId", "glb_msg_id", "msgId", "globalMsgId", "gMsgId", "gMsgID"],
    );
    let src_id = json_str(
        msg_info.as_ref(),
        &["srcId", "uidFrom", "fromUid", "src_id", "from_uid"],
    );
    let dest_id = json_str(
        msg_info.as_ref(),
        &["destId", "idTo", "toUid", "dest_id", "to_uid"],
    );
    let msg_type = {
        let from_msg = json_str(msg_info.as_ref(), &["msgType", "msg_type"]);
        if !from_msg.is_empty() {
            from_msg
        } else {
            json_str(media_info.as_ref(), &["msgType", "msg_type", "mediaType"])
        }
    };

    let dest_type = json_i32(msg_info.as_ref(), &["destType", "dest_type"]);
    let (resolved_thread_id, resolved_thread_type) =
        resolve_thread_identity(my_uid, &src_id, &dest_id, dest_type, msg_info.as_ref());

    let explicit_zkey = json_str(msg_info.as_ref(), &["zKey", "z_key"]);
    let z_key = if !explicit_zkey.is_empty() {
        explicit_zkey
    } else {
        format!("{cli_msg_id}_{dest_id}_{src_id}")
    };

    let media_size = json_i64(
        media_info.as_ref(),
        &["mediaSize", "fileSize", "totalSize", "size"],
    )
    .or_else(|| json_i64(msg_info.as_ref(), &["fileSize", "mediaSize", "size"]))
    .unwrap_or(0);

    let checksum = {
        let from_media = json_str(media_info.as_ref(), &["checksum", "md5", "fileMd5", "checkSum"]);
        if !from_media.is_empty() {
            from_media
        } else {
            json_str(encrypt_info.as_ref(), &["checksum", "md5"])
        }
    };

    let raw_ts = if raw.ts > 0 {
        raw.ts
    } else {
        json_i64(msg_info.as_ref(), &["ts", "cliTs"]).unwrap_or(raw.cli_ts)
    };
    let ts = normalize_ts_ms(raw_ts);
    let raw_cli_ts = if raw.cli_ts > 0 {
        raw.cli_ts
    } else {
        json_i64(msg_info.as_ref(), &["cliTs", "cli_ts"]).unwrap_or(ts)
    };
    let cli_ts = normalize_ts_ms(raw_cli_ts);

    Some(DbZCloudItem {
        noise_id: noise_id.to_string(),
        z_key,
        thread_id: resolved_thread_id,
        thread_type: resolved_thread_type,
        msg_type,
        action: raw.action,
        action_type: raw.action_type,
        cli_msg_id,
        glb_msg_id,
        src_id,
        dest_id,
        media_size,
        checksum,
        encrypt_info_json: compact_json_string(encrypt_info.as_ref()),
        media_info_json: compact_json_string(media_info.as_ref()),
        msg_info_json: compact_json_string(msg_info.as_ref()),
        ts,
        cli_ts,
    })
}

fn resolve_thread_identity(
    my_uid: &str,
    src_id: &str,
    dest_id: &str,
    dest_type: Option<i32>,
    msg_info: &serde_json::Value,
) -> (String, i32) {
    let explicit_tid = json_str(msg_info, &["threadId", "thread_id"]);
    let is_group = match dest_type {
        Some(6 | 1) => true,
        Some(3 | 5 | 0) => false,
        _ => dest_id.starts_with('g') || explicit_tid.starts_with('g'),
    };

    if is_group {
        let raw_gid = if !explicit_tid.is_empty() {
            explicit_tid
        } else {
            dest_id.to_string()
        };
        let clean_gid = raw_gid.strip_prefix('g').unwrap_or(&raw_gid).trim().to_string();
        return (clean_gid, thread_type::GROUP);
    }

    if !explicit_tid.is_empty() {
        return (explicit_tid, thread_type::USER);
    }

    let clean_my = my_uid.trim();
    let clean_src = src_id.trim();
    let clean_dest = dest_id.trim();
    let peer = if !clean_src.is_empty() && clean_src != clean_my && clean_src != "0" {
        clean_src
    } else if !clean_dest.is_empty() && clean_dest != "0" {
        clean_dest
    } else {
        clean_src
    };
    (peer.to_string(), thread_type::USER)
}

fn unwrap_push_root(raw: &serde_json::Value) -> Cow<'_, serde_json::Value> {
    let normalized = normalize_json_value(raw);
    if normalized.get("action").is_none()
        && normalized.get("items").is_none()
        && normalized.get("listItems").is_none()
        && normalized.get("mediaItems").is_none()
        && normalized.get("list").is_none()
        && let Some(inner) = normalized.get("data")
    {
        return Cow::Owned(normalize_json_value(inner).into_owned());
    }
    normalized
}

fn parse_push_action(entry: &serde_json::Value) -> Option<i32> {
    for key in ["action", "actionType", "action_type"] {
        if let Some(val) = entry.get(key) {
            match val {
                serde_json::Value::Number(n) => {
                    if let Some(code) = n.as_i64().and_then(|v| i32::try_from(v).ok()) {
                        return Some(code);
                    }
                }
                serde_json::Value::String(s) => {
                    let trimmed = s.trim();
                    if let Ok(code) = trimmed.parse::<i32>() {
                        return Some(code);
                    }
                    let low = trimmed.to_ascii_lowercase();
                    return match low.as_str() {
                        "add" | "upsert" => Some(1),
                        "delete" | "remove" | "del" => Some(2),
                        "del_thread" | "delete_thread" | "delthread" => Some(3),
                        "reset" | "reset_cloud" | "reset_queue" => Some(5),
                        _ => None,
                    };
                }
                _ => {}
            }
        }
    }
    None
}

fn push_unique_str(out: &mut Vec<String>, seen: &mut HashSet<String>, raw: &str) {
    let trimmed = raw.trim();
    if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
        out.push(trimmed.to_string());
    }
}

fn extract_remove_noise_ids(entry: &serde_json::Value) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for key in [
        "noiseIds",
        "noise_ids",
        "listNoiseIds",
        "list_noise_ids",
        "deleteNoiseIds",
        "delete_noise_ids",
    ] {
        if let Some(arr) = entry.get(key).and_then(|v| v.as_array()) {
            for item in arr {
                match item {
                    serde_json::Value::String(s) => push_unique_str(&mut out, &mut seen, s),
                    serde_json::Value::Number(n) => {
                        push_unique_str(&mut out, &mut seen, &n.to_string());
                    }
                    serde_json::Value::Object(_) => {
                        let id = json_str(item, &["noiseId", "noise_id", "id"]);
                        push_unique_str(&mut out, &mut seen, &id);
                    }
                    _ => {}
                }
            }
        }
    }

    for key in ["mediaItems", "media_items", "items", "listItems"] {
        if let Some(arr) = entry.get(key).and_then(|v| v.as_array()) {
            for item in arr {
                let norm = normalize_json_value(item);
                match norm.as_ref() {
                    serde_json::Value::String(s) => push_unique_str(&mut out, &mut seen, s),
                    serde_json::Value::Object(_) => {
                        let id = json_str(norm.as_ref(), &["noiseId", "noise_id", "id"]);
                        push_unique_str(&mut out, &mut seen, &id);
                    }
                    _ => {}
                }
            }
        }
    }

    let single = json_str(entry, &["noiseId", "noise_id"]);
    push_unique_str(&mut out, &mut seen, &single);
    out
}

fn extract_remove_zkeys(entry: &serde_json::Value) -> Vec<String> {
    let msg_info = entry
        .get("msgInfo")
        .or_else(|| entry.get("msg_info"))
        .map(normalize_json_value)
        .unwrap_or_else(|| Cow::Borrowed(&serde_json::Value::Null));
    let ext_info = msg_info
        .get("extInfo")
        .or_else(|| msg_info.get("ext_info"))
        .or_else(|| entry.get("extInfo"))
        .map(normalize_json_value)
        .unwrap_or_else(|| Cow::Borrowed(&serde_json::Value::Null));

    let mut zkeys = Vec::new();
    if let Some(org_msgs) = ext_info
        .get("orgMsgs")
        .or_else(|| ext_info.get("org_msgs"))
        .and_then(|v| v.as_array())
    {
        for org in org_msgs {
            let org_val = normalize_json_value(org);
            match org_val.as_ref() {
                serde_json::Value::String(s) => {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        zkeys.push(trimmed.to_string());
                    }
                }
                serde_json::Value::Object(_) => {
                    let explicit = json_str(org_val.as_ref(), &["zKey", "z_key"]);
                    if !explicit.is_empty() {
                        zkeys.push(explicit);
                        continue;
                    }
                    let cli = json_str(
                        org_val.as_ref(),
                        &["cliMsgId", "cli_msg_id", "cMsgId", "cMsgID"],
                    );
                    let to = json_str(
                        org_val.as_ref(),
                        &["toUid", "destId", "idTo", "to_uid", "dest_id"],
                    );
                    let from = json_str(
                        org_val.as_ref(),
                        &["fromUid", "srcId", "uidFrom", "from_uid", "src_id"],
                    );
                    if !cli.is_empty() || !to.is_empty() || !from.is_empty() {
                        zkeys.push(format!("{cli}_{to}_{from}"));
                    }
                }
                _ => {}
            }
        }
    }

    if zkeys.is_empty() {
        let explicit = json_str(msg_info.as_ref(), &["zKey", "z_key"]);
        if !explicit.is_empty() {
            zkeys.push(explicit);
        }
    }
    zkeys
}

fn extract_del_thread_target(my_uid: &str, entry: &serde_json::Value) -> Option<(String, i32, i64)> {
    let msg_info = entry
        .get("msgInfo")
        .or_else(|| entry.get("msg_info"))
        .map(normalize_json_value)
        .unwrap_or_else(|| Cow::Borrowed(entry));
    let ext_info = msg_info
        .get("extInfo")
        .or_else(|| msg_info.get("ext_info"))
        .map(normalize_json_value)
        .unwrap_or_else(|| Cow::Borrowed(&serde_json::Value::Null));

    let src_id = json_str(
        msg_info.as_ref(),
        &["srcId", "uidFrom", "fromUid", "src_id", "from_uid"],
    );
    let dest_id = json_str(
        msg_info.as_ref(),
        &["destId", "idTo", "toUid", "dest_id", "to_uid"],
    );
    let dest_type = json_i32(msg_info.as_ref(), &["destType", "dest_type"])
        .or_else(|| json_i32(ext_info.as_ref(), &["destType", "dest_type"]))
        .or_else(|| json_i32(entry, &["destType", "dest_type"]));

    let (thread_id, t_type) =
        resolve_thread_identity(my_uid, &src_id, &dest_id, dest_type, msg_info.as_ref());
    if thread_id.is_empty() {
        return None;
    }

    let max_ts_ms = json_i64(msg_info.as_ref(), &["ts", "maxTs", "beforeTs", "cliTs"])
        .or_else(|| json_i64(ext_info.as_ref(), &["ts", "maxTs", "beforeTs"]))
        .or_else(|| json_i64(entry, &["ts", "cliTs"]))
        .map(normalize_ts_ms)
        .unwrap_or(i64::MAX);

    Some((thread_id, t_type, max_ts_ms))
}

fn extract_mycloud_media(raw: &serde_json::Value) -> Cow<'_, serde_json::Value> {
    let normalized = normalize_json_value(raw);
    if let Some(found) = normalized
        .get("mycloudMedia")
        .or_else(|| normalized.get("myCloudMedia"))
        .or_else(|| normalized.get("mycloud_media"))
    {
        return Cow::Owned(normalize_json_value(found).into_owned());
    }
    if let Some(data) = normalized.get("data") {
        let inner = normalize_json_value(data);
        if let Some(found) = inner
            .get("mycloudMedia")
            .or_else(|| inner.get("myCloudMedia"))
            .or_else(|| inner.get("mycloud_media"))
        {
            return Cow::Owned(normalize_json_value(found).into_owned());
        }
        return Cow::Owned(inner.into_owned());
    }
    normalized
}

fn extract_need_verify_media_items(
    my_uid: &str,
    media: &serde_json::Value,
    raw: &serde_json::Value,
) -> (Vec<DbZCloudItem>, Vec<String>, Vec<String>) {
    let mut inline_items = Vec::new();
    let mut delete_noise_ids = Vec::new();
    let mut seen_delete_ids = HashSet::new();
    let mut verify_noise_ids = Vec::new();
    let mut seen_ids = HashSet::new();

    let items_arr = ["mediaItems", "media_items", "items", "listItems"]
        .iter()
        .find_map(|k| media.get(*k).and_then(|v| v.as_array()))
        .or_else(|| {
            ["mediaItems", "media_items"]
                .iter()
                .find_map(|k| raw.get(*k).and_then(|v| v.as_array()))
        });

    if let Some(arr) = items_arr {
        for elem in arr {
            let norm = normalize_json_value(elem);
            match norm.as_ref() {
                serde_json::Value::String(s) => {
                    push_unique_str(&mut verify_noise_ids, &mut seen_ids, s);
                }
                serde_json::Value::Number(n) => {
                    push_unique_str(&mut verify_noise_ids, &mut seen_ids, &n.to_string());
                }
                serde_json::Value::Object(_) => {
                    if let Ok(raw_item) = serde_json::from_value::<ZCloudItemRaw>(norm.as_ref().clone()) {
                        let clean_id = raw_item.noise_id.trim();
                        if clean_id.is_empty() {
                            continue;
                        }
                        if raw_item.action == 2 {
                            push_unique_str(&mut delete_noise_ids, &mut seen_delete_ids, clean_id);
                            continue;
                        }
                        let is_id_only = raw_item.msg_info.is_null()
                            && raw_item.media_info.is_null()
                            && raw_item.encrypt_info.is_null()
                            && raw_item.ts == 0
                            && raw_item.cli_ts == 0;
                        if is_id_only {
                            push_unique_str(&mut verify_noise_ids, &mut seen_ids, clean_id);
                        } else if let Some(db_item) = raw_item_to_db_item(my_uid, &raw_item) {
                            inline_items.push(db_item);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let id_arr = ["listNoiseIds", "list_noise_ids", "noiseIds", "noise_ids"]
        .iter()
        .find_map(|k| media.get(*k).and_then(|v| v.as_array()))
        .or_else(|| {
            ["listNoiseIds", "list_noise_ids", "noiseIds", "noise_ids"]
                .iter()
                .find_map(|k| raw.get(*k).and_then(|v| v.as_array()))
        });
    if let Some(arr) = id_arr {
        for elem in arr {
            match elem {
                serde_json::Value::String(s) => {
                    push_unique_str(&mut verify_noise_ids, &mut seen_ids, s);
                }
                serde_json::Value::Number(n) => {
                    push_unique_str(&mut verify_noise_ids, &mut seen_ids, &n.to_string());
                }
                _ => {}
            }
        }
    }

    (inline_items, delete_noise_ids, verify_noise_ids)
}

fn unwrap_cloud_item_response(val: &serde_json::Value) -> Option<ZCloudItemRaw> {
    let root = normalize_json_value(val);
    let data_level = root
        .get("data")
        .filter(|v| !v.is_null())
        .map(normalize_json_value)
        .unwrap_or_else(|| Cow::Borrowed(root.as_ref()));

    let nested_item = data_level
        .get("cloud_item")
        .or_else(|| data_level.get("cloudItem"))
        .or_else(|| root.get("cloud_item"))
        .or_else(|| root.get("cloudItem"))
        .filter(|v| !v.is_null())
        .map(|v| normalize_json_value(v).into_owned());
    let item_val = match nested_item {
        Some(v) => Cow::Owned(v),
        None => data_level,
    };

    if item_val.is_null() {
        return None;
    }
    let item: ZCloudItemRaw = serde_json::from_value(item_val.into_owned()).ok()?;
    if item.noise_id.trim().is_empty() {
        return None;
    }
    Some(item)
}

fn backfill_migrated_raw_item(
    raw: &mut ZCloudItemRaw,
    msg_info: &serde_json::Value,
    media_info: Option<&serde_json::Value>,
    encrypt_info: Option<&serde_json::Value>,
    msg_ts_ms: i64,
) {
    if raw.msg_info.is_null() {
        raw.msg_info = msg_info.clone();
    }
    if raw.media_info.is_null()
        && let Some(mi) = media_info
    {
        raw.media_info = mi.clone();
    }
    if raw.encrypt_info.is_null()
        && let Some(ei) = encrypt_info
    {
        raw.encrypt_info = ei.clone();
    }
    if raw.ts == 0 {
        raw.ts = msg_ts_ms;
    }
    if raw.cli_ts == 0 {
        raw.cli_ts = msg_ts_ms;
    }
    if raw.action == 0 {
        raw.action = 1;
    }
}

fn check_ws_backup_response<'a>(
    cmd_label: &str,
    resp: &'a serde_json::Value,
) -> Result<Cow<'a, serde_json::Value>> {
    let normalized = normalize_json_value(resp);
    if let Some(code) = json_i64(
        normalized.as_ref(),
        &["error_code", "errorCode", "error", "err"],
    ) && code != 0
    {
        let msg = json_str(
            normalized.as_ref(),
            &["error_message", "errorMessage", "message", "msg"],
        );
        if msg.is_empty() {
            bail!("{cmd_label} failed with error_code={code}");
        }
        bail!("{cmd_label} failed with error_code={code}: {msg}");
    }
    if let Some(data) = normalized.get("data") {
        let inner = normalize_json_value(data);
        if let Some(code) = json_i64(inner.as_ref(), &["error_code", "errorCode", "error", "err"])
            && code != 0
        {
            let msg = json_str(
                inner.as_ref(),
                &["error_message", "errorMessage", "message", "msg"],
            );
            if msg.is_empty() {
                bail!("{cmd_label} failed with error_code={code}");
            }
            bail!("{cmd_label} failed with error_code={code}: {msg}");
        }
        return Ok(Cow::Owned(inner.into_owned()));
    }
    Ok(normalized)
}

fn is_expected_free_tier_error(err: &ZaloError) -> bool {
    matches!(err, ZaloError::Api { .. })
}

/// Parses PC-to-Mobile backup metadata from `WS cmd = 632` responses or `WS cmd = 602` (`backup_pc2mb`) sync payloads.
pub fn parse_backup_metadata(raw: &serde_json::Value) -> Option<BackupMsgMetadata> {
    let normalized = normalize_json_value(raw);
    let err_code = json_i64(
        normalized.as_ref(),
        &["error_code", "errorCode", "error", "err"],
    );
    if let Some(code) = err_code
        && code != 0
    {
        if code != BACKUP_NOT_CREATED_CODE {
            tracing::debug!(error_code = code, "Backup metadata returned non-zero status");
        }
        return None;
    }

    if let Some(actions) = normalized.get("actions").and_then(|v| v.as_array()) {
        for action in actions {
            let act_norm = normalize_json_value(action);
            let act_type = json_str(act_norm.as_ref(), &["act_type", "actType", "type"]);
            if !act_type.is_empty()
                && !act_type.eq_ignore_ascii_case("backup_pc2mb")
                && !act_type.eq_ignore_ascii_case("backup")
            {
                continue;
            }
            if let Some(meta) = parse_backup_metadata(act_norm.as_ref()) {
                return Some(meta);
            }
        }
        return None;
    }

    let act_type = json_str(normalized.as_ref(), &["act_type", "actType"]);
    if !act_type.is_empty()
        && !act_type.eq_ignore_ascii_case("backup_pc2mb")
        && !act_type.eq_ignore_ascii_case("backup")
    {
        return None;
    }

    let data_level = normalized
        .get("data")
        .filter(|v| !v.is_null())
        .map(normalize_json_value)
        .unwrap_or_else(|| Cow::Borrowed(normalized.as_ref()));

    if let Some(inner_code) = json_i64(
        data_level.as_ref(),
        &["error_code", "errorCode", "error", "err"],
    ) && inner_code != 0
    {
        if inner_code != BACKUP_NOT_CREATED_CODE {
            tracing::debug!(error_code = inner_code, "Backup metadata inner payload returned non-zero status");
        }
        return None;
    }

    let nested_target = ["metadata", "backupMetadata", "backup_metadata", "backupInfo", "backup_info"]
        .iter()
        .find_map(|key| data_level.get(*key).filter(|v| !v.is_null()))
        .map(|v| normalize_json_value(v).into_owned());
    let target = match nested_target {
        Some(v) => Cow::Owned(v),
        None => data_level,
    };

    let bkid = json_str(
        target.as_ref(),
        &["bkid", "bkId", "bk_id", "backupId", "backup_id"],
    );
    if bkid.is_empty() {
        return None;
    }

    Some(BackupMsgMetadata {
        bkid,
        size: json_i64(
            target.as_ref(),
            &["size", "fileSize", "file_size", "totalSize", "total_size"],
        )
        .unwrap_or(0),
        created_time: json_i64(
            target.as_ref(),
            &[
                "created_time",
                "createdTime",
                "createTime",
                "create_time",
                "createdAt",
                "created_at",
            ],
        )
        .unwrap_or(0),
        expired_time: json_i64(
            target.as_ref(),
            &[
                "expired_time",
                "expiredTime",
                "expireTime",
                "expire_time",
                "expiredAt",
                "expired_at",
            ],
        )
        .unwrap_or(0),
        pc_device_name: json_str(
            target.as_ref(),
            &[
                "pc_device_name",
                "pcDeviceName",
                "deviceName",
                "device_name",
                "pcName",
                "pc_name",
            ],
        ),
    })
}

fn resolve_expected_md5(item: &DbZCloudItem) -> String {
    let direct = item.checksum.trim().to_ascii_lowercase();
    if !direct.is_empty() {
        return direct;
    }
    let media_info = parse_json_str_or_value(&item.media_info_json);
    json_str(media_info.as_ref(), &["checksum", "md5", "fileMd5", "checkSum"])
        .to_ascii_lowercase()
}

fn suggest_filename_for_item(item: &DbZCloudItem) -> String {
    let media_info = parse_json_str_or_value(&item.media_info_json);
    let candidate = json_str(
        media_info.as_ref(),
        &["fileName", "filename", "title", "name"],
    );
    if !candidate.is_empty() {
        return sanitize_filename(&candidate);
    }

    let ext = match item.msg_type.as_str() {
        t if t.contains("photo") => "jpg",
        t if t.contains("video") => "mp4",
        t if t.contains("voice") => "aac",
        _ => "bin",
    };
    sanitize_filename(&format!("{}.{ext}", item.noise_id))
}

fn sanitize_filename(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|ch| match ch {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim_matches(|c| c == '.' || c == ' ');
    if trimmed.is_empty() {
        "zcloud_item.bin".to_string()
    } else {
        trimmed.to_string()
    }
}

fn deduplicate_filename(name: &str, used: &mut HashSet<String>) -> String {
    if used.insert(name.to_ascii_lowercase()) {
        return name.to_string();
    }
    let path = Path::new(name);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    let ext = path.extension().and_then(|s| s.to_str());
    let mut counter = 1usize;
    loop {
        let candidate = match ext {
            Some(e) if !e.is_empty() => format!("{stem}_{counter}.{e}"),
            _ => format!("{stem}_{counter}"),
        };
        if used.insert(candidate.to_ascii_lowercase()) {
            return candidate;
        }
        counter += 1;
    }
}

async fn write_bytes_atomic(dest_path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = dest_path.parent()
        && !parent.as_os_str().is_empty()
    {
        tokio::fs::create_dir_all(parent).await?;
    }

    let tmp_name = format!(
        "{}.zcloud.{}.tmp",
        dest_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("download"),
        new_uuid_v4()
    );
    let tmp_path = match dest_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
        _ => PathBuf::from(tmp_name),
    };

    let write_res: Result<()> = async {
        let mut file = tokio::fs::File::create(&tmp_path).await?;
        file.write_all(bytes).await?;
        file.sync_all().await?;
        Ok(())
    }
    .await;

    if let Err(err) = write_res {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(err);
    }

    if let Err(err) = tokio::fs::rename(&tmp_path, dest_path).await {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(err.into());
    }

    Ok(())
}

fn is_e2ee_message(msg: &DbMessage) -> bool {
    if matches!(msg.msg_type.as_str(), "chat.e2ee" | "group.e2ee")
        || zalo_proto::extract_e2esession_params(&msg.content_json).is_some()
        || msg.content_json.contains("e2esession=")
    {
        return true;
    }
    let extra = parse_json_str_or_value(&msg.extra_json);
    if json_bool(extra.as_ref(), &["e2ee", "isE2EE", "is_e2ee"]) {
        return true;
    }
    let content = parse_json_str_or_value(&msg.content_json);
    json_bool(content.as_ref(), &["e2ee", "isE2EE", "is_e2ee"])
}

fn normalize_ts_ms(ts: i64) -> i64 {
    if ts > 0 && ts < 10_000_000_000 {
        ts.saturating_mul(1000)
    } else {
        ts
    }
}

fn new_uuid_v4() -> String {
    let composite = generate_zalo_uuid("zcloud_service");
    composite
        .rsplit_once('-')
        .map_or(composite.as_str(), |(uuid_part, _)| uuid_part)
        .to_string()
}

fn normalize_json_value(val: &serde_json::Value) -> Cow<'_, serde_json::Value> {
    if let serde_json::Value::String(s) = val {
        let trimmed = s.trim();
        if !trimmed.is_empty()
            && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(trimmed)
        {
            return Cow::Owned(parsed);
        }
    }
    Cow::Borrowed(val)
}

fn parse_json_str_or_value(raw: &str) -> Cow<'_, serde_json::Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Cow::Owned(serde_json::Value::Null);
    }
    match serde_json::from_str::<serde_json::Value>(trimmed) {
        Ok(val) => Cow::Owned(val),
        Err(_) => Cow::Owned(serde_json::Value::Null),
    }
}

fn compact_json_string(val: &serde_json::Value) -> String {
    if val.is_null() {
        String::new()
    } else {
        val.to_string()
    }
}

fn json_str(obj: &serde_json::Value, keys: &[&str]) -> String {
    for key in keys {
        if let Some(val) = obj.get(*key) {
            match val {
                serde_json::Value::String(s) => {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        return trimmed.to_string();
                    }
                }
                serde_json::Value::Number(n) => return n.to_string(),
                _ => {}
            }
        }
    }
    String::new()
}

fn json_i64(obj: &serde_json::Value, keys: &[&str]) -> Option<i64> {
    for key in keys {
        if let Some(val) = obj.get(*key) {
            match val {
                serde_json::Value::Number(n) => {
                    if let Some(v) = n.as_i64() {
                        return Some(v);
                    }
                }
                serde_json::Value::String(s) => {
                    if let Ok(v) = s.trim().parse::<i64>() {
                        return Some(v);
                    }
                }
                _ => {}
            }
        }
    }
    None
}

fn json_i32(obj: &serde_json::Value, keys: &[&str]) -> Option<i32> {
    json_i64(obj, keys).and_then(|v| i32::try_from(v).ok())
}

fn json_bool(obj: &serde_json::Value, keys: &[&str]) -> bool {
    for key in keys {
        if let Some(val) = obj.get(*key) {
            match val {
                serde_json::Value::Bool(b) => return *b,
                serde_json::Value::Number(n) => return n.as_i64().unwrap_or(0) != 0,
                serde_json::Value::String(s) => {
                    let trimmed = s.trim();
                    if trimmed.eq_ignore_ascii_case("true") || trimmed == "1" {
                        return true;
                    }
                    if trimmed.eq_ignore_ascii_case("false") || trimmed == "0" {
                        return false;
                    }
                }
                _ => {}
            }
        }
    }
    false
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 { u32::from(chunk[1]) } else { 0 };
        let b2 = if chunk.len() > 2 { u32::from(chunk[2]) } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn decode_base64(input: &str) -> Result<Vec<u8>> {
    let bytes: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if !bytes.len().is_multiple_of(4) {
        bail!("Invalid base64 length");
    }

    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for chunk in bytes.as_chunks::<4>().0 {
        let v0 = b64_val(chunk[0])?;
        let v1 = b64_val(chunk[1])?;
        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';
        let v2 = if pad2 { 0 } else { b64_val(chunk[2])? };
        let v3 = if pad3 { 0 } else { b64_val(chunk[3])? };

        let triple = (u32::from(v0) << 18)
            | (u32::from(v1) << 12)
            | (u32::from(v2) << 6)
            | u32::from(v3);

        out.push(((triple >> 16) & 0xff) as u8);
        if !pad2 {
            out.push(((triple >> 8) & 0xff) as u8);
        }
        if !pad3 {
            out.push((triple & 0xff) as u8);
        }
    }
    Ok(out)
}

fn b64_val(ch: u8) -> Result<u8> {
    match ch {
        b'A'..=b'Z' => Ok(ch - b'A'),
        b'a'..=b'z' => Ok(ch - b'a' + 26),
        b'0'..=b'9' => Ok(ch - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => bail!("Invalid base64 character: {ch}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use zalo_proto::{ApiVersionInfo, LoginInfo, ServerInfo, ZaloSession};

    const TEST_RSA_SPKI_B64: &str = "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAz14P8biXKZHHxrwjOiY3sf6HaIrxm8B60q2Fc00IdvglAw4sEhWGixJZ/lbEE9bUU/3/PcTy/mKBgyL2kt723/h4+i0ZbHuVO8m/tZ0x3C40YMa+SANa3F2AC7csi4q0DQdYsBfocACrEpLuH+/R1oJ5n98pRY5wAK1Okn76WteZtcX0Qn8TaYsqb12cKFv59h3iyx8DLoL/j5aAIJHINiYEOjn6u67EQaEQ7Fw8pTx5aEk1ENmIv40MIP5ZZxo9C0+HbpzUlJuYEmtwI6m5gixNtINCPcb3muvuDaARt++W7p1q2VUU2kJOtefeJURfbVZCYzFsfkH75FADPN7jXQIDAQAB";
    const TEST_RSA_PKCS1_B64: &str = "MIIEpAIBAAKCAQEAz14P8biXKZHHxrwjOiY3sf6HaIrxm8B60q2Fc00IdvglAw4sEhWGixJZ/lbEE9bUU/3/PcTy/mKBgyL2kt723/h4+i0ZbHuVO8m/tZ0x3C40YMa+SANa3F2AC7csi4q0DQdYsBfocACrEpLuH+/R1oJ5n98pRY5wAK1Okn76WteZtcX0Qn8TaYsqb12cKFv59h3iyx8DLoL/j5aAIJHINiYEOjn6u67EQaEQ7Fw8pTx5aEk1ENmIv40MIP5ZZxo9C0+HbpzUlJuYEmtwI6m5gixNtINCPcb3muvuDaARt++W7p1q2VUU2kJOtefeJURfbVZCYzFsfkH75FADPN7jXQIDAQABAoIBAAU9L2JwQzNr6TPya2Jr9kLDNzkTL5T7iS7a7vDxjIny7X51BHSFgjNvyIHGP+hvaEhh9amiGPCH3RVK1Bd0ViDk9mt9qbOFsMjEqVkFim2xZiXex45qtUg1fYduPowc+j0NBzbVt8vinG/Y8faxGKhWfgult/V3qok916sYVatnVOh6zWbIUAC1KpidJuOopIspb+ptr2sY85CKrYLzMuMJXNtAnoPys2cW+gctJfeucL7QEQjSopCce8iuttld6Y+uEFMw2ylJUy43NeLeREnppdoKbE+3R2IEGqF8ATtqfQj094c6MKXFQt1IpOOfdrrs8EY7PukPL2hnCptexJECgYEA6RGTi9bzxA748sVZZl7BrYwHE6Ioq3FCh8haq+MC+nE9DMzCiQg7jWxInqOGytFjaxHbk2Af0xR9INgEy0Jp7OOIj2agRbt3KhGmZaZt59fjum8Btsv4MuWY7BbagmoCiCmwzEoCmQXDhdnwvHWRNKwDB1sUm6O8vkvgXt/6AM0CgYEA48UiscVNa7jb1+pf0VGKfyhXz9Z/2xPky8+zLo2dXNOs9GUVJXdtSODONFak84kHkS2Z1fdvPgmF56BBBSTXcPUpL5M52J12xB2y+WRu7tIRQqaFjIFe99bqd36d3j8WdnvyYYj87MfeqYsQHQuZ6Rm8zNgGYAQ2ZKkGsnwlLNECgYEAt2/i/fQPZecW3xSeeWjo7OvCAhzl/5Gj+HSjkJeal3yavUFHd0zoejWYrmssQuMsaW/jrwm/4oVEup3qoAPElPK8X4k5acjTUGQV3/lulUQg83I9Gh9NWNnGU0LldjFzjrGpehBiHQghTG8s/1dVEuyzcY2pGZp0ih30GRgVj50CgYACz8cq3J2lC8Yi9zCxm8kS4sOavDId2TQE1A6JL5RWtgI3jhvht4Sw1p2VBdDJdNKUFzUD8Cb+ZA20G0VSM+845L3aaX3YT7FMoHU6IORBrHQsF3QklOBAPPXt/bEjMjIrykHmtFMy9RCplR7gzOjceMXc3XnOq56kRXXgtCmdUQKBgQCyT2XX3OSR2XiimqVYyFPIbZ3cFawfzk/7eYHKp8Y9+T/NbVd4JIgeDiZLimB36oM5w1GpYatIbFpe2Kad4+gxb8uMJWVWkE4/lVSUWTK80VWCwX5Pq9si9S5sC8JirQ7D+igag1f4xK0cEzeSl1LTSFodtaB3f5T25wAuoPmOZg==";

    fn make_test_client_and_ws() -> (ZaloClient, WsHandle) {
        let login_info = LoginInfo {
            zpw_ws: vec!["ws://127.0.0.1:1".to_string()],
            ..Default::default()
        };
        let session = ZaloSession {
            uid: "10001".to_string(),
            imei: "test-imei".to_string(),
            secret_key: encode_base64(&[0x42u8; 16]),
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
        let client = ZaloClient::from_session(session).expect("test ZaloClient");
        let (ws, _rx) = client.connect_ws(false, false).expect("test WsHandle");
        (client, ws)
    }

    fn temp_vault_path(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("zalo_zcloud_test_{label}_{}.dat", new_uuid_v4()))
    }

    #[test]
    fn raw_item_to_db_item_resolves_group_user_and_zkey() {
        let group_raw = ZCloudItemRaw {
            noise_id: "noise-g-1".to_string(),
            action: 1,
            action_type: 2,
            ts: 1_700_000_100_000,
            cli_ts: 1_700_000_099_000,
            msg_info: serde_json::json!({
                "cliMsgId": "777",
                "glbMsgId": "888",
                "srcId": "20002",
                "destId": "g90001",
                "destType": 6,
                "msgType": "chat.photo"
            }),
            media_info: serde_json::json!({
                "mediaSize": 20480,
                "checksum": "abc123md5"
            }),
            encrypt_info: serde_json::json!({
                "encryptKey": "wrapped-key",
                "algoVersion": 1
            }),
        };

        let group_db = raw_item_to_db_item("10001", &group_raw).expect("group DbZCloudItem");
        assert_eq!(group_db.noise_id, "noise-g-1");
        assert_eq!(group_db.thread_id, "90001");
        assert_eq!(group_db.thread_type, thread_type::GROUP);
        assert_eq!(group_db.z_key, "777_g90001_20002");
        assert_eq!(group_db.media_size, 20480);
        assert_eq!(group_db.checksum, "abc123md5");
        assert_eq!(group_db.msg_type, "chat.photo");

        let user_raw = ZCloudItemRaw {
            noise_id: "noise-u-1".to_string(),
            action: 1,
            action_type: 1,
            ts: 1_700_000_200_000,
            cli_ts: 1_700_000_199_000,
            msg_info: serde_json::Value::String(
                serde_json::json!({
                    "cliMsgId": "901",
                    "glbMsgId": "902",
                    "srcId": "10001",
                    "destId": "30003",
                    "destType": 3,
                    "msgType": "share.file"
                })
                .to_string(),
            ),
            media_info: serde_json::json!({ "fileSize": 1024 }),
            encrypt_info: serde_json::Value::Null,
        };

        let user_db = raw_item_to_db_item("10001", &user_raw).expect("user DbZCloudItem");
        assert_eq!(user_db.thread_id, "30003");
        assert_eq!(user_db.thread_type, thread_type::USER);
        assert_eq!(user_db.z_key, "901_30003_10001");
        assert_eq!(user_db.media_size, 1024);

        let empty_noise = ZCloudItemRaw::default();
        assert!(raw_item_to_db_item("10001", &empty_noise).is_none());

        // Seconds timestamps must normalize to milliseconds in both raw_item_to_db_item and extract_del_thread_target.
        let sec_raw = ZCloudItemRaw {
            noise_id: "noise-sec-1".to_string(),
            action: 1,
            ts: 1_700_000_123,
            cli_ts: 1_700_000_120,
            msg_info: serde_json::json!({
                "cliMsgId": "111",
                "srcId": "20002",
                "destId": "10001",
                "destType": 3
            }),
            ..Default::default()
        };
        let sec_db = raw_item_to_db_item("10001", &sec_raw).expect("seconds normalized");
        assert_eq!(sec_db.ts, 1_700_000_123_000);
        assert_eq!(sec_db.cli_ts, 1_700_000_120_000);

        let del_target = extract_del_thread_target(
            "10001",
            &serde_json::json!({
                "msgInfo": {
                    "srcId": "10001",
                    "destId": "20002",
                    "destType": 3,
                    "ts": 1_700_000_200
                }
            }),
        )
        .expect("del thread target");
        assert_eq!(del_target, ("20002".to_string(), thread_type::USER, 1_700_000_200_000));
    }

    #[tokio::test]
    async fn complete_pcloud_key_transfer_enforces_uid_isolation_and_rebind() {
        let vault_path = temp_vault_path("e2e");
        let vault = PCloudKeyVault::new(&vault_path);
        let db = ZaloDb::open_in_memory().expect("open in-memory db");
        let (client, ws) = make_test_client_and_ws();

        let service = ZCloudService::new(
            "10001".to_string(),
            db.clone(),
            vault.clone(),
            client.clone(),
            ws.clone(),
        );
        assert!(!service.has_rsa_key());
        assert_eq!(service.key_version(), None);

        service
            .complete_pcloud_key_transfer(7, TEST_RSA_SPKI_B64, TEST_RSA_PKCS1_B64)
            .expect("complete pcloud key transfer");
        assert!(service.has_rsa_key());
        assert_eq!(service.key_version(), Some(7));

        let stored = vault
            .load_for_uid("10001")
            .expect("load_for_uid dpapi vault")
            .expect("stored key record for 10001");
        assert_eq!(stored.uid, "10001");
        assert_eq!(stored.key_version, 7);
        assert_eq!(stored.public_key_spki_b64, TEST_RSA_SPKI_B64);
        assert_ne!(stored.private_key_pkcs8_b64, TEST_RSA_PKCS1_B64);
        assert_eq!(
            vault
                .load_for_uid("20002")
                .expect("cross-account lookup"),
            None
        );

        let (client_other, ws_other) = make_test_client_and_ws();
        let other_account = ZCloudService::new(
            "20002".to_string(),
            db.clone(),
            vault.clone(),
            client_other.clone(),
            ws_other.clone(),
        );
        assert!(!other_account.has_rsa_key());
        assert_eq!(other_account.key_version(), None);

        let (client2, ws2) = make_test_client_and_ws();
        let reloaded = ZCloudService::new(
            "10001".to_string(),
            db,
            vault.clone(),
            client2.clone(),
            ws2.clone(),
        );
        assert!(reloaded.has_rsa_key());
        assert_eq!(reloaded.key_version(), Some(7));

        // Same-UID rebind updates transports in place without clearing session/throttle/cancel state.
        {
            let mut guard = reloaded
                .inner
                .pending_key_session
                .write()
                .unwrap_or_else(|e| e.into_inner());
            *guard = Some("keep-session-10001".to_string());
        }
        reloaded.inner.last_verify_ms.store(987_654, Ordering::Release);
        reloaded.inner.grace_cancel.store(true, Ordering::Release);
        let (client_same, ws_same) = make_test_client_and_ws();
        reloaded.rebind_transport(client_same, ws_same.clone(), "10001");
        assert_eq!(reloaded.my_uid(), "10001");
        assert_eq!(
            reloaded.pending_key_session().as_deref(),
            Some("keep-session-10001")
        );
        assert_eq!(reloaded.inner.last_verify_ms.load(Ordering::Acquire), 987_654);
        assert!(reloaded.inner.grace_cancel.load(Ordering::Acquire));
        assert!(reloaded.has_rsa_key());

        // Switching UID clears pending session/verify throttle and reloads key for target UID.
        reloaded.rebind_transport(client_other, ws_other.clone(), "20002");
        assert_eq!(reloaded.my_uid(), "20002");
        assert_eq!(reloaded.pending_key_session(), None);
        assert_eq!(reloaded.inner.last_verify_ms.load(Ordering::Acquire), 0);
        assert!(!reloaded.has_rsa_key());

        reloaded.rebind_transport(client2, ws2.clone(), "10001");
        assert_eq!(reloaded.my_uid(), "10001");
        assert!(reloaded.has_rsa_key());
        assert_eq!(reloaded.key_version(), Some(7));

        let keypair = reloaded.cloned_rsa_key().expect("reloaded RSA keypair");
        let plaintext = b"ZCloud end-to-end DPAPI + RSA-OAEP + AES-256-GCM test payload";
        let (cipher_bytes, e2e_session_b64) =
            encrypt_media_linear(plaintext).expect("encrypt_media_linear");
        let session_raw = decode_base64(&e2e_session_b64).expect("decode e2esession");
        let wrapped_key_b64 = keypair
            .encrypt_oaep_sha256_b64(&session_raw)
            .expect("RSA-OAEP wrap");

        let decrypted = keypair
            .decrypt_pcloud_media(&wrapped_key_b64, &cipher_bytes)
            .expect("decrypt_pcloud_media");
        assert_eq!(decrypted, plaintext);

        ws.stop();
        ws_other.stop();
        ws_same.stop();
        ws2.stop();
        let _ = vault.clear();
    }

    #[tokio::test]
    async fn handle_ws_push_actions_1_2_3_update_sqlite_correctly() {
        let vault_path = temp_vault_path("ws_push");
        let vault = PCloudKeyVault::new(&vault_path);
        let db = ZaloDb::open_in_memory().expect("open in-memory db");
        let (client, ws) = make_test_client_and_ws();
        let service = ZCloudService::new("10001".to_string(), db.clone(), vault.clone(), client, ws.clone());

        let push_add_1 = serde_json::json!({
            "noiseId": "n_100",
            "action": 1,
            "actionType": 1,
            "ts": 1_000,
            "cliTs": 1_000,
            "msgInfo": {
                "cliMsgId": "500",
                "glbMsgId": "600",
                "srcId": "20002",
                "destId": "10001",
                "destType": 3,
                "msgType": "chat.photo"
            },
            "mediaInfo": {
                "mediaSize": 4096,
                "checksum": "deadbeef"
            }
        });
        service.handle_ws_push(&push_add_1).await.expect("action 1 add");

        let items = db
            .list_zcloud_items_filtered(Some("20002"), Some(thread_type::USER), None, false, true, false, 0, 10)
            .expect("list items after action 1");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].noise_id, "n_100");
        assert_eq!(items[0].z_key, "500_10001_20002");

        let push_remove = serde_json::json!({
            "noiseId": "n_100",
            "action": 2,
            "msgInfo": {
                "extInfo": {
                    "orgMsgs": [
                        { "cliMsgId": "500", "toUid": "10001", "fromUid": "20002" }
                    ]
                }
            }
        });
        service.handle_ws_push(&push_remove).await.expect("action 2 remove");
        assert!(
            db.list_zcloud_items_filtered(None, None, None, false, true, false, 0, 10)
                .expect("list after remove")
                .is_empty()
        );

        let push_old = serde_json::json!({
            "noiseId": "n_201",
            "action": 1,
            "ts": 1_500,
            "msgInfo": {
                "cliMsgId": "701",
                "srcId": "20002",
                "destId": "10001",
                "destType": 3,
                "msgType": "chat.photo"
            }
        });
        let push_new = serde_json::json!({
            "noiseId": "n_202",
            "action": 1,
            "ts": 3_500,
            "msgInfo": {
                "cliMsgId": "702",
                "srcId": "20002",
                "destId": "10001",
                "destType": 3,
                "msgType": "chat.photo"
            }
        });
        service.handle_ws_push(&push_old).await.expect("add old item");
        service.handle_ws_push(&push_new).await.expect("add new item");

        // Delete by noiseIds list + string action "delete"
        db.set_zcloud_cursor(ZCLOUD_QUEUE_CURSOR_KEY, "cursor_keep")
            .expect("set cursor");
        service
            .handle_ws_push(&serde_json::json!({
                "action": "delete",
                "noiseIds": ["n_201"]
            }))
            .await
            .expect("delete by noiseIds");
        assert!(db.get_zcloud_item_by_noise_id("n_201").unwrap().is_none());
        assert!(db.get_zcloud_item_by_noise_id("n_202").unwrap().is_some());
        assert_eq!(
            db.get_zcloud_cursor(ZCLOUD_QUEUE_CURSOR_KEY)
                .unwrap()
                .as_deref(),
            Some("cursor_keep")
        );

        // Re-add n_201 and verify action 3 del_thread
        service.handle_ws_push(&push_old).await.expect("re-add old item");
        let push_del_thread = serde_json::json!({
            "action": 3,
            "ts": 2_000,
            "msgInfo": {
                "srcId": "10001",
                "destId": "20002",
                "destType": 3,
                "ts": 2_000
            }
        });
        service
            .handle_ws_push(&push_del_thread)
            .await
            .expect("action 3 del_thread");

        let remaining = db
            .list_zcloud_items_filtered(Some("20002"), Some(thread_type::USER), None, false, true, false, 0, 10)
            .expect("list after del_thread");
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].noise_id, "n_202");

        ws.stop();
        let _ = vault.clear();
    }

    async fn read_http_request(
        sock: &mut tokio::net::TcpStream,
    ) -> (String, HashMap<String, String>, Vec<u8>) {
        use tokio::io::AsyncReadExt;

        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let header_end = loop {
            let n = sock.read(&mut tmp).await.unwrap();
            assert!(n > 0);
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };

        let head_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let mut lines = head_str.lines();
        let request_line = lines.next().unwrap_or("").to_string();
        let mut headers = HashMap::new();
        let mut content_length = 0usize;
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim().to_string();
                if key == "content-length" {
                    content_length = val.parse::<usize>().unwrap_or(0);
                }
                headers.insert(key, val);
            }
        }
        while buf.len() < header_end + content_length {
            let n = sock.read(&mut tmp).await.unwrap();
            assert!(n > 0);
            buf.extend_from_slice(&tmp[..n]);
        }
        let body = buf[header_end..header_end + content_length].to_vec();
        (request_line, headers, body)
    }

    fn http_json_response(status: u16, reason: &str, json_body: &str) -> String {
        format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            json_body.len(),
            json_body
        )
    }

    fn http_bytes_response(status: u16, reason: &str, bytes: &[u8]) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            bytes.len()
        )
        .into_bytes();
        out.extend_from_slice(bytes);
        out
    }

    fn make_loopback_client_and_ws(
        uid: &str,
        http_base_url: &str,
        ws_url: &str,
        secret_key: String,
    ) -> (ZaloClient, WsHandle) {
        let mut login_info = LoginInfo {
            zpw_ws: vec![ws_url.to_string()],
            ..Default::default()
        };
        login_info.zpw_service_map_v3.zcloud = vec![http_base_url.to_string()];
        login_info.zpw_service_map_v3.zfamily = vec![http_base_url.to_string()];
        login_info.zpw_service_map_v3.backuppcmobile = vec![http_base_url.to_string()];
        login_info
            .zpw_service_map_v3
            .extra
            .insert("auth".into(), serde_json::json!([http_base_url]));

        let session = ZaloSession {
            uid: uid.to_string(),
            imei: "imei-test".to_string(),
            secret_key,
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
        let client = ZaloClient::from_session(session).expect("loopback ZaloClient");
        let (ws, _rx) = client.connect_ws(false, false).expect("loopback WsHandle");
        (client, ws)
    }

    fn extract_encrypted_params_from_req(req_line: &str, body: &[u8]) -> serde_json::Value {
        let path_q = req_line.split_whitespace().nth(1).unwrap_or("/");
        if let Some((_, q)) = path_q.split_once('?') {
            for pair in q.split('&') {
                if let Some((k, v)) = pair.split_once('=')
                    && k == "params"
                {
                    let decoded = percent_decode_simple(v);
                    return serde_json::Value::String(decoded);
                }
            }
        }
        let body_str = String::from_utf8_lossy(body);
        for pair in body_str.split('&') {
            if let Some((k, v)) = pair.split_once('=')
                && k == "params"
            {
                let decoded = percent_decode_simple(v);
                return serde_json::Value::String(decoded);
            }
        }
        serde_json::Value::Null
    }

    fn percent_decode_simple(s: &str) -> String {
        let bytes = s.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'+' => {
                    out.push(b' ');
                    i += 1;
                }
                b'%' if i + 2 < bytes.len() => {
                    if let (Ok(hi), Ok(lo)) = (
                        u8::from_str_radix(&String::from_utf8_lossy(&[bytes[i + 1]]), 16),
                        u8::from_str_radix(&String::from_utf8_lossy(&[bytes[i + 2]]), 16),
                    ) {
                        out.push((hi << 4) | lo);
                        i += 3;
                        continue;
                    }
                    out.push(bytes[i]);
                    i += 1;
                }
                b => {
                    out.push(b);
                    i += 1;
                }
            }
        }
        String::from_utf8_lossy(&out).to_string()
    }

    fn sha1_digest(data: &[u8]) -> [u8; 20] {
        let mut msg = data.to_vec();
        let bit_len = (data.len() as u64).wrapping_mul(8);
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
                    0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                    20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                    40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                    _ => (b ^ c ^ d, 0xCA62C1D6u32),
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
        out
    }

    async fn read_ws_client_frame(sock: &mut tokio::net::TcpStream) -> Option<(u8, Vec<u8>)> {
        use tokio::io::AsyncReadExt;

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

    async fn write_ws_server_binary(sock: &mut tokio::net::TcpStream, payload: &[u8]) {
        use tokio::io::AsyncWriteExt;

        let mut frame = Vec::with_capacity(payload.len() + 10);
        frame.push(0x82); // FIN + binary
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
        sock.write_all(&frame).await.unwrap();
        sock.flush().await.unwrap();
    }

    #[tokio::test]
    async fn pending_key_session_validates_transfer_and_rejects_mismatches() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let secret_key = encode_base64(&[0x31u8; 16]);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let sk_srv = secret_key.clone();
        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, _, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("GET /personalcloud_key/req_cloud_key?"));
            let inner = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": { "sent": true }
            });
            let body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": zalo_proto::crypto::encode_aes(&sk_srv, &inner.to_string()).unwrap()
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &body).as_bytes())
                .await
                .unwrap();
        });

        let vault_path = temp_vault_path("pending_session");
        let vault = PCloudKeyVault::new(&vault_path);
        let db = ZaloDb::open_in_memory().unwrap();
        let (client, ws) = make_loopback_client_and_ws("10001", &base_url, "ws://127.0.0.1:1", secret_key);
        let service = ZCloudService::new("10001".to_string(), db, vault.clone(), client, ws.clone());

        assert_eq!(service.pending_key_session(), None);
        // Empty session_id is still rejected, while None pending session accepts an E2EE-authenticated proactive push.
        assert!(
            service
                .complete_pcloud_key_transfer_for_session("", 1, TEST_RSA_SPKI_B64, TEST_RSA_PKCS1_B64)
                .is_err()
        );
        service
            .complete_pcloud_key_transfer_for_session("proactive-push-sid", 4, TEST_RSA_SPKI_B64, TEST_RSA_PKCS1_B64)
            .expect("proactive mobile pcloud_info push succeeds when pending_key_session is None");
        assert!(service.has_rsa_key());
        assert_eq!(service.key_version(), Some(4));
        assert_eq!(vault.load_for_uid("10001").unwrap().unwrap().uid, "10001");

        let session_id = service.request_key_from_mobile().await.unwrap();
        assert_eq!(service.pending_key_session().as_deref(), Some(session_id.as_str()));

        assert!(
            service
                .complete_pcloud_key_transfer_for_session("", 1, TEST_RSA_SPKI_B64, TEST_RSA_PKCS1_B64)
                .is_err()
        );
        assert!(
            service
                .complete_pcloud_key_transfer_for_session("wrong-session-id", 1, TEST_RSA_SPKI_B64, TEST_RSA_PKCS1_B64)
                .is_err()
        );
        assert_eq!(service.key_version(), Some(4));
        assert_eq!(service.pending_key_session().as_deref(), Some(session_id.as_str()));

        service
            .complete_pcloud_key_transfer_for_session(&session_id, 9, TEST_RSA_SPKI_B64, TEST_RSA_PKCS1_B64)
            .expect("matching session_id succeeds");
        assert!(service.has_rsa_key());
        assert_eq!(service.key_version(), Some(9));
        assert_eq!(service.pending_key_session(), None);

        // Post-restart / subsequent push after pending_key_session cleared is also accepted cleanly.
        service
            .complete_pcloud_key_transfer_for_session("post-restart-sid", 10, TEST_RSA_SPKI_B64, TEST_RSA_PKCS1_B64)
            .expect("post-restart push succeeds cleanly when pending_key_session is None");
        assert_eq!(service.key_version(), Some(10));

        srv.await.unwrap();
        ws.stop();
        let _ = vault.clear();
    }

    #[tokio::test]
    async fn grace_period_bulk_download_batches_100_and_verifies_plaintext_md5() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let secret_key = encode_base64(&[0x19u8; 16]);
        let enk = encode_base64(&[0x29u8; 32]);
        let vault_path = temp_vault_path("bulk_100");
        let vault = PCloudKeyVault::new(&vault_path);
        let db = ZaloDb::open_in_memory().unwrap();

        let kp = PCloudRsaKeyPair::from_spki_and_private_b64(TEST_RSA_SPKI_B64, TEST_RSA_PKCS1_B64, 3)
            .unwrap();
        let plain_0 = b"Encrypted GCM plaintext payload for item 0";
        let (cipher_0, sess_0_b64) = encrypt_media_linear(plain_0).unwrap();
        let wrapped_0 = kp
            .encrypt_oaep_sha256_b64(&decode_base64(&sess_0_b64).unwrap())
            .unwrap();

        let mut plain_1 = vec![0xABu8; 5000];
        for (i, b) in plain_1.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        let (cipher_1, sess_1_b64) = encrypt_media_block_ctr(&plain_1).unwrap();
        let wrapped_1 = kp
            .encrypt_oaep_sha256_b64(&decode_base64(&sess_1_b64).unwrap())
            .unwrap();

        let mut db_items = Vec::with_capacity(206);
        let mut payload_map: HashMap<String, Vec<u8>> = HashMap::new();
        for idx in 0..205usize {
            let nid = format!("bulk_n_{idx:03}");
            let (body_bytes, enc_json, plain_checksum) = if idx == 0 {
                (
                    cipher_0.clone(),
                    serde_json::json!({ "encryptKey": wrapped_0, "algoVersion": 1 }).to_string(),
                    md5_hex(plain_0),
                )
            } else if idx == 1 {
                (
                    cipher_1.clone(),
                    serde_json::json!({ "encryptKey": wrapped_1, "algoVersion": 2 }).to_string(),
                    md5_hex(&plain_1),
                )
            } else {
                let raw = format!("plain-item-{idx}").into_bytes();
                let sum = md5_hex(&raw);
                (raw, String::new(), sum)
            };
            payload_map.insert(nid.clone(), body_bytes);
            db_items.push(DbZCloudItem {
                noise_id: nid.clone(),
                z_key: format!("zk_{idx}"),
                thread_id: "20002".to_string(),
                thread_type: thread_type::USER,
                msg_type: "share.file".to_string(),
                media_size: 64,
                checksum: plain_checksum,
                encrypt_info_json: enc_json,
                media_info_json: serde_json::json!({ "fileName": format!("file_{idx:03}.bin") })
                    .to_string(),
                ts: 1_700_000_000_000 + idx as i64,
                ..Default::default()
            });
        }
        // Item with ciphertext MD5 instead of plaintext MD5 must be rejected after decryption.
        db_items.push(DbZCloudItem {
            noise_id: "bad_cipher_md5".to_string(),
            z_key: "zk_bad".to_string(),
            thread_id: "20002".to_string(),
            thread_type: thread_type::USER,
            msg_type: "share.file".to_string(),
            checksum: md5_hex(&cipher_0),
            encrypt_info_json: serde_json::json!({ "encryptKey": wrapped_0, "algoVersion": 1 })
                .to_string(),
            ts: 1_700_000_999_999,
            ..Default::default()
        });
        db.upsert_zcloud_items(&db_items).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let sk_srv = secret_key.clone();
        let enk_srv = enk.clone();
        let base_srv = base_url.clone();
        let cipher_0_srv = cipher_0.clone();
        let srv = tokio::spawn(async move {
            let mut batch_sizes = Vec::new();
            // 1. Viewer key
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, _, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("GET /api/getCloudViewerKey?"));
            let inner = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": { "viewerKey": "vk-bulk", "enk": enk_srv }
            });
            let body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": zalo_proto::crypto::encode_aes(&sk_srv, &inner.to_string()).unwrap()
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &body).as_bytes())
                .await
                .unwrap();

            // Serve 3 batches (100, 100, 5) + 205 file GETs + 1 bad_cipher_md5 URL + 1 bad_cipher_md5 GET
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let (req_line, _, body) = read_http_request(&mut sock).await;
                let path_q = req_line.split_whitespace().nth(1).unwrap_or("/");
                if path_q.starts_with("/cloudmedia/downloadurls/pc/v1") {
                    let enc_val = extract_encrypted_params_from_req(&req_line, &body);
                    let dec_str = zalo_proto::decrypt_zcloud_envelope(
                        &enk_srv,
                        enc_val.as_str().unwrap(),
                    )
                    .unwrap();
                    let dec_json: serde_json::Value = serde_json::from_str(&dec_str).unwrap();
                    let ids = dec_json["list_noise_ids"].as_array().unwrap();
                    batch_sizes.push(ids.len());
                    let mut urls_map = serde_json::Map::new();
                    for id_val in ids {
                        let id = id_val.as_str().unwrap();
                        urls_map.insert(
                            id.to_string(),
                            serde_json::Value::String(format!("{base_srv}/media/{id}")),
                        );
                    }
                    let enc_resp = zalo_proto::encrypt_zcloud_envelope(
                        &enk_srv,
                        &serde_json::json!({ "download_urls": urls_map }).to_string(),
                    )
                    .unwrap();
                    let resp_body = serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": enc_resp
                    })
                    .to_string();
                    sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                        .await
                        .unwrap();
                } else if let Some(rest) = path_q.strip_prefix("/media/") {
                    let nid = rest.split('?').next().unwrap_or(rest);
                    let bytes = payload_map
                        .get(nid)
                        .cloned()
                        .unwrap_or_else(|| cipher_0_srv.clone());
                    sock.write_all(&http_bytes_response(200, "OK", &bytes))
                        .await
                        .unwrap();
                    if nid == "bad_cipher_md5" {
                        break;
                    }
                } else {
                    break;
                }
            }
            batch_sizes
        });

        let (client, ws) = make_loopback_client_and_ws("10001", &base_url, "ws://127.0.0.1:1", secret_key);
        let service = ZCloudService::new("10001".to_string(), db, vault.clone(), client, ws.clone());
        service
            .complete_pcloud_key_transfer(3, TEST_RSA_SPKI_B64, TEST_RSA_PKCS1_B64)
            .unwrap();

        let dest_dir = std::env::temp_dir().join(format!("zalo_bulk_out_{}", new_uuid_v4()));
        let ids: Vec<String> = (0..205usize).map(|i| format!("bulk_n_{i:03}")).collect();
        let progress_calls = std::sync::atomic::AtomicUsize::new(0);
        let (done_count, failed_count, was_cancelled) = service
            .grace_period_bulk_download(&dest_dir, ids, |done, total| {
                assert_eq!(total, 205);
                progress_calls.store(done, Ordering::Release);
            })
            .await
            .expect("grace_period_bulk_download");
        assert_eq!((done_count, failed_count, was_cancelled), (205, 0, false));
        assert_eq!(progress_calls.load(Ordering::Acquire), 205);
        assert_eq!(
            std::fs::read(dest_dir.join("file_000.bin")).unwrap(),
            plain_0
        );
        assert_eq!(
            std::fs::read(dest_dir.join("file_001.bin")).unwrap(),
            plain_1
        );

        let bad_dest = dest_dir.join("bad_cipher_md5.bin");
        let md5_err = service
            .download_and_decrypt_item("bad_cipher_md5", &bad_dest)
            .await
            .unwrap_err();
        assert!(md5_err.to_string().contains("MD5 checksum mismatch"));
        assert!(!bad_dest.exists());

        let batch_sizes = srv.await.unwrap();
        assert_eq!(batch_sizes, vec![100, 100, 5, 1]);

        let _ = std::fs::remove_dir_all(&dest_dir);
        ws.stop();
        let _ = vault.clear();
    }

    #[tokio::test]
    async fn sync_queue_persists_cursor_handles_reset_and_need_verify_media_items() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let secret_key = encode_base64(&[0x51u8; 16]);
        let enk = encode_base64(&[0x61u8; 32]);
        let vault_path = temp_vault_path("cursor_sync");
        let vault = PCloudKeyVault::new(&vault_path);
        let db = ZaloDb::open_in_memory().unwrap();
        db.set_kv("unrelated_pref", "keep_me").unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let sk_srv = secret_key.clone();
        let enk_srv = enk.clone();
        let srv = tokio::spawn(async move {
            let mut recorded_verify_calls = Vec::new();
            let mut acked = Vec::new();
            let mut reset_called = false;

            // 1. Viewer key
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, _, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("GET /api/getCloudViewerKey?"));
            let inner = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": { "viewerKey": "vk-sync", "enk": enk_srv }
            });
            let body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": zalo_proto::crypto::encode_aes(&sk_srv, &inner.to_string()).unwrap()
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &body).as_bytes())
                .await
                .unwrap();

            // Expect 7 requests:
            // (a) sync_queue(false) page 1 -> lastNoiseId="cur_1", hasMore=true
            // (b) sync_queue(false) page 2 -> lastNoiseId="cur_2", hasMore=false
            // (c) second sync_queue(false) -> resumes from "cur_2"
            // (d) handle_ws_push(reset) -> GET /cloudmedia/queue/pc/reset
            // (e) handle_ws_push(reset) -> verify from ""
            // (f) handle_ws_push(reset) -> ack "cloud_queue"
            // (g) handle_need_verify with mediaItems + tracking_source=7
            for step in 0..7 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (req_line, _, body) = read_http_request(&mut sock).await;
                let decode_req_params = || {
                    let enc_val = extract_encrypted_params_from_req(&req_line, &body);
                    let dec_str = zalo_proto::decrypt_zcloud_envelope(
                        &enk_srv,
                        enc_val.as_str().unwrap(),
                    )
                    .unwrap();
                    serde_json::from_str::<serde_json::Value>(&dec_str).unwrap()
                };

                if req_line.contains("/cloudmedia/queue/pc/reset") {
                    reset_called = true;
                    let enc_resp =
                        zalo_proto::encrypt_zcloud_envelope(&enk_srv, "{}").unwrap();
                    let resp_body = serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": enc_resp
                    })
                    .to_string();
                    sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                        .await
                        .unwrap();
                } else if req_line.contains("/cloudmedia/queue/pc/verify") {
                    let dec_json = decode_req_params();
                    recorded_verify_calls.push(dec_json);
                    let payload = match step {
                        0 => serde_json::json!({
                            "mediaItems": [{
                                "noiseId": "n_p1",
                                "ts": 100,
                                "msgInfo": { "cliMsgId": "1", "srcId": "20002", "destId": "10001", "destType": 3 }
                            }],
                            "lastNoiseId": "cur_1",
                            "hasMore": true
                        }),
                        1 => serde_json::json!({
                            "mediaItems": [{
                                "noiseId": "n_p2",
                                "ts": 200,
                                "msgInfo": { "cliMsgId": "2", "srcId": "20002", "destId": "10001", "destType": 3 }
                            }],
                            "lastNoiseId": "cur_2",
                            "hasMore": false
                        }),
                        2 => serde_json::json!({
                            "mediaItems": [],
                            "lastNoiseId": "cur_2",
                            "hasMore": false
                        }),
                        4 => serde_json::json!({
                            "mediaItems": [{
                                "noiseId": "n_reset_1",
                                "ts": 300,
                                "msgInfo": { "cliMsgId": "3", "srcId": "20002", "destId": "10001", "destType": 3 }
                            }],
                            "lastNoiseId": "cur_reset",
                            "hasMore": false
                        }),
                        _ => serde_json::json!({
                            "mediaItems": [{
                                "noiseId": "n_nv_verified",
                                "ts": 400,
                                "msgInfo": { "cliMsgId": "4", "srcId": "20002", "destId": "10001", "destType": 3 }
                            }],
                            "lastNoiseId": "cur_nv",
                            "hasMore": false
                        }),
                    };
                    let enc_resp =
                        zalo_proto::encrypt_zcloud_envelope(&enk_srv, &payload.to_string()).unwrap();
                    let resp_body = serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": enc_resp
                    })
                    .to_string();
                    sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                        .await
                        .unwrap();
                } else if req_line.contains("/cloudmedia/onboarding/pc/ack/v2") {
                    let dec_json = decode_req_params();
                    acked.push(dec_json);
                    let enc_resp =
                        zalo_proto::encrypt_zcloud_envelope(&enk_srv, "{}").unwrap();
                    let resp_body = serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": enc_resp
                    })
                    .to_string();
                    sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                        .await
                        .unwrap();
                } else {
                    panic!("Unexpected request: {req_line}");
                }
            }
            (recorded_verify_calls, acked, reset_called)
        });

        let (client, ws) = make_loopback_client_and_ws("10001", &base_url, "ws://127.0.0.1:1", secret_key);
        let service = ZCloudService::new("10001".to_string(), db.clone(), vault.clone(), client, ws.clone());
        service
            .complete_pcloud_key_transfer(1, TEST_RSA_SPKI_B64, TEST_RSA_PKCS1_B64)
            .unwrap();

        let synced = service.sync_queue(false).await.unwrap();
        assert_eq!(synced, 2);
        assert_eq!(
            db.get_zcloud_cursor(ZCLOUD_QUEUE_CURSOR_KEY).unwrap().as_deref(),
            Some("cur_2")
        );

        let resumed = service.sync_queue(false).await.unwrap();
        assert_eq!(resumed, 0);

        // Reset push wipes old zcloud_items and resets cursor, but keeps RSA key and unrelated kv_meta.
        service
            .handle_ws_push(&serde_json::json!({ "action": "reset" }))
            .await
            .unwrap();
        assert!(service.has_rsa_key());
        assert_eq!(db.get_kv("unrelated_pref").unwrap().as_deref(), Some("keep_me"));
        assert!(db.get_zcloud_item_by_noise_id("n_p1").unwrap().is_none());
        assert!(db.get_zcloud_item_by_noise_id("n_reset_1").unwrap().is_some());
        assert_eq!(
            db.get_zcloud_cursor(ZCLOUD_QUEUE_CURSOR_KEY).unwrap().as_deref(),
            Some("cur_reset")
        );

        // need_verify with inline add, action==2 delete, and ID-only stub + tracking_source=7.
        // Targeted verify must NOT overwrite global sync_queue cursor ("cur_reset").
        let did_sync = service
            .handle_need_verify(&serde_json::json!({
                "mycloudMedia": {
                    "tracking_source": 7,
                    "mediaItems": [
                        {
                            "noiseId": "n_nv_inline",
                            "action": 1,
                            "ts": 350,
                            "msgInfo": { "cliMsgId": "35", "srcId": "20002", "destId": "10001", "destType": 3 }
                        },
                        {
                            "noiseId": "n_reset_1",
                            "action": 2,
                            "ts": 360,
                            "msgInfo": { "cliMsgId": "3", "srcId": "20002", "destId": "10001", "destType": 3 }
                        },
                        { "noiseId": "n_nv_stub" }
                    ]
                }
            }))
            .await
            .unwrap();
        assert!(did_sync);
        assert!(db.get_zcloud_item_by_noise_id("n_reset_1").unwrap().is_none());
        assert!(db.get_zcloud_item_by_noise_id("n_nv_inline").unwrap().is_some());
        assert!(db.get_zcloud_item_by_noise_id("n_nv_verified").unwrap().is_some());
        assert_eq!(
            db.get_zcloud_cursor(ZCLOUD_QUEUE_CURSOR_KEY).unwrap().as_deref(),
            Some("cur_reset")
        );

        let (verify_calls, acked, reset_called) = srv.await.unwrap();
        assert!(reset_called);
        assert_eq!(verify_calls[0]["lastNoiseId"], "");
        assert_eq!(verify_calls[1]["lastNoiseId"], "cur_1");
        assert_eq!(verify_calls[2]["lastNoiseId"], "cur_2");
        assert_eq!(verify_calls[3]["lastNoiseId"], "");
        assert_eq!(verify_calls[4]["tracking_source"], 7);
        assert_eq!(verify_calls[4]["listNoiseIds"], serde_json::json!(["n_nv_stub"]));
        assert_eq!(acked[0]["type"], "cloud_queue");

        ws.stop();
        let _ = vault.clear();
    }

    #[tokio::test]
    async fn hidden_thread_filtering_and_offset_pagination_work_in_service_and_dashboard() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;
        use zalo_store::DbConversation;

        let secret_key = encode_base64(&[0x71u8; 16]);
        let enk = encode_base64(&[0x81u8; 32]);
        let vault_path = temp_vault_path("hidden_filter");
        let vault = PCloudKeyVault::new(&vault_path);
        let db = ZaloDb::open_in_memory().unwrap();

        db.upsert_conversation(&DbConversation {
            thread_id: "t_vis".to_string(),
            thread_type: thread_type::USER,
            title: "Visible".to_string(),
            is_hidden: false,
            updated_at: 100,
            ..Default::default()
        })
        .unwrap();
        db.upsert_conversation(&DbConversation {
            thread_id: "t_hid".to_string(),
            thread_type: thread_type::USER,
            title: "Hidden".to_string(),
            is_hidden: true,
            updated_at: 100,
            ..Default::default()
        })
        .unwrap();

        db.upsert_zcloud_items(&[
            DbZCloudItem {
                noise_id: "vis_1".to_string(),
                z_key: "z1".to_string(),
                thread_id: "t_vis".to_string(),
                thread_type: thread_type::USER,
                ts: 100,
                ..Default::default()
            },
            DbZCloudItem {
                noise_id: "hid_1".to_string(),
                z_key: "z2".to_string(),
                thread_id: "t_hid".to_string(),
                thread_type: thread_type::USER,
                ts: 200,
                ..Default::default()
            },
            DbZCloudItem {
                noise_id: "vis_2".to_string(),
                z_key: "z3".to_string(),
                thread_id: "t_vis".to_string(),
                thread_type: thread_type::USER,
                ts: 300,
                ..Default::default()
            },
            DbZCloudItem {
                noise_id: "vis_3".to_string(),
                z_key: "z4".to_string(),
                thread_id: "t_vis".to_string(),
                thread_type: thread_type::USER,
                ts: 400,
                ..Default::default()
            },
        ])
        .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let sk_srv = secret_key.clone();
        let enk_srv = enk.clone();

        let srv = tokio::spawn(async move {
            loop {
                let Ok(Ok((mut sock, _))) = tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    listener.accept(),
                )
                .await
                else {
                    break;
                };
                let (req_line, _, _) = read_http_request(&mut sock).await;
                if req_line.contains("/api/getCloudViewerKey") {
                    let inner = serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": { "viewerKey": "vk-dash", "enk": enk_srv }
                    });
                    let body = serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": zalo_proto::crypto::encode_aes(&sk_srv, &inner.to_string()).unwrap()
                    })
                    .to_string();
                    sock.write_all(http_json_response(200, "OK", &body).as_bytes())
                        .await
                        .unwrap();
                } else if req_line.contains("/api/getFamilyViewerKey") {
                    sock.write_all(http_json_response(404, "Not Found", "{}").as_bytes())
                        .await
                        .unwrap();
                } else {
                    let enc_resp = zalo_proto::encrypt_zcloud_envelope(&enk_srv, "{}").unwrap();
                    let body = serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": enc_resp
                    })
                    .to_string();
                    sock.write_all(http_json_response(200, "OK", &body).as_bytes())
                        .await
                        .unwrap();
                }
            }
        });

        let (client, ws) = make_loopback_client_and_ws("10001", &base_url, "ws://127.0.0.1:1", secret_key);
        ws.stop();
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        client.fetch_cloud_viewer_keys().await.unwrap();
        let service = ZCloudService::new("10001".to_string(), db, vault.clone(), client, ws.clone());

        let page1 = service
            .list_items(None, None, None, false, true, true, 0, 2)
            .unwrap();
        let page2 = service
            .list_items(None, None, None, false, true, true, 2, 2)
            .unwrap();
        let all_incl_hidden = service
            .list_items(None, None, None, false, true, false, 0, 10)
            .unwrap();

        assert_eq!(
            page1.iter().map(|i| i.noise_id.as_str()).collect::<Vec<_>>(),
            vec!["vis_3", "vis_2"]
        );
        assert_eq!(
            page2.iter().map(|i| i.noise_id.as_str()).collect::<Vec<_>>(),
            vec!["vis_1"]
        );
        assert_eq!(all_incl_hidden.len(), 4);

        let snap = service.refresh_dashboard().await.unwrap();
        assert_eq!(
            snap.items.iter().map(|i| i.noise_id.as_str()).collect::<Vec<_>>(),
            vec!["vis_3", "vis_2", "vis_1"]
        );

        srv.abort();
        let _ = vault.clear();
    }

    #[test]
    fn parse_backup_metadata_handles_cmd_632_and_cmd_602() {
        let cmd_632 = serde_json::json!({
            "error_code": 0,
            "data": {
                "bkid": "bk-632",
                "size": "4096",
                "created_time": 1_700_000_000,
                "expired_time": 1_700_600_000,
                "pc_device_name": "DESKTOP-ZALO"
            }
        });
        let meta = parse_backup_metadata(&cmd_632).expect("cmd 632 metadata");
        assert_eq!(meta.bkid, "bk-632");
        assert_eq!(meta.size, 4096);
        assert_eq!(meta.created_time, 1_700_000_000);
        assert_eq!(meta.expired_time, 1_700_600_000);
        assert_eq!(meta.pc_device_name, "DESKTOP-ZALO");

        assert!(parse_backup_metadata(&serde_json::json!({ "error_code": 1001 })).is_none());
        assert!(parse_backup_metadata(&serde_json::json!({ "error_code": 500 })).is_none());

        let cmd_602 = serde_json::json!({
            "actions": [
                {
                    "act_type": "recent_search",
                    "data": { "bkid": "should-ignore" }
                },
                {
                    "act_type": "backup_pc2mb",
                    "act": "done",
                    "data": serde_json::json!({
                        "backupInfo": {
                            "backupId": "bk-602",
                            "totalSize": 8192,
                            "createdTime": 1_710_000_000,
                            "expireTime": 1_710_900_000,
                            "deviceName": "WORKSTATION"
                        }
                    }).to_string()
                }
            ]
        });
        let meta_602 = parse_backup_metadata(&cmd_602).expect("cmd 602 metadata");
        assert_eq!(meta_602.bkid, "bk-602");
        assert_eq!(meta_602.size, 8192);
        assert_eq!(meta_602.created_time, 1_710_000_000);
        assert_eq!(meta_602.expired_time, 1_710_900_000);
        assert_eq!(meta_602.pc_device_name, "WORKSTATION");

        let unrelated_602 = serde_json::json!({
            "actions": [{ "act_type": "recent_search", "data": { "bkid": "nope" } }]
        });
        assert!(parse_backup_metadata(&unrelated_602).is_none());
    }

    #[tokio::test]
    async fn migrate_message_and_pc2mb_backup_work_end_to_end() {
        use flate2::read::GzDecoder;
        use std::io::Read as _;
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let secret_key = encode_base64(&[0x91u8; 16]);
        let enk = encode_base64(&[0xA1u8; 32]);
        let vault_path = temp_vault_path("migrate_backup");
        let vault = PCloudKeyVault::new(&vault_path);
        let db = ZaloDb::open_in_memory().unwrap();
        db.upsert_message(&DbMessage {
            msg_id: "gmsg_1".to_string(),
            cli_msg_id: "cmsg_1".to_string(),
            thread_id: "20002".to_string(),
            thread_type: thread_type::USER,
            uid_from: "10001".to_string(),
            msg_type: "chat.photo".to_string(),
            content_text: "hello backup".to_string(),
            ts: Utc::now().timestamp_millis(),
            is_self: true,
            ..Default::default()
        })
        .unwrap();
        db.upsert_e2ee_identity(&zalo_store::DbE2eeIdentity {
            key_id: "self".to_string(),
            pub_key_b64: "pub_id_public".to_string(),
            priv_key_b64: "E2EE_PRIV_IDENTITY_SECRET".to_string(),
            reg_id: 42,
            ts: 100,
            version: 2,
        })
        .unwrap();
        db.upsert_e2ee_signed_prekey(&zalo_store::DbE2eeKeyRecord {
            key_id: 1,
            pub_key_b64: "pub_spk".to_string(),
            priv_key_b64: "E2EE_PRIV_SPK_SECRET".to_string(),
            signature_b64: "sig_spk".to_string(),
            reg_id: 42,
            ts: 110,
            version: 2,
        })
        .unwrap();
        db.upsert_e2ee_prekeys_batch(&[zalo_store::DbE2eeKeyRecord {
            key_id: 2,
            pub_key_b64: "pub_pk".to_string(),
            priv_key_b64: "E2EE_PRIV_PREKEY_SECRET".to_string(),
            signature_b64: String::new(),
            reg_id: 42,
            ts: 120,
            version: 2,
        }])
        .unwrap();
        db.upsert_e2ee_session("20002_1", r#"{"rootKey":"E2EE_SESSION_ROOT_SECRET"}"#, 130)
            .unwrap();

        let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_addr = http_listener.local_addr().unwrap();
        let http_base = format!("http://{http_addr}");

        let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let ws_url = format!("ws://{ws_addr}");

        let sk_ws = secret_key.clone();
        let ws_srv = tokio::spawn(async move {
            let (mut sock, _) = ws_listener.accept().await.unwrap();
            let (req_line, headers, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("GET "));
            let ws_key = headers.get("sec-websocket-key").unwrap();
            let accept_src = format!("{ws_key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
            let accept = encode_base64(&sha1_digest(accept_src.as_bytes()));
            let upgrade_resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            sock.write_all(upgrade_resp.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();

            // Send cipher_key handshake (cmd=1, sub_cmd=1) to activate ping_active.
            let handshake = zalo_proto::ws::encode_ws_frame(
                1,
                1,
                1,
                &serde_json::json!({ "key": sk_ws }),
            )
            .unwrap();
            write_ws_server_binary(&mut sock, &handshake).await;

            // Handle 634 -> 631 -> 630 -> 632
            while let Some((opcode, payload)) = read_ws_client_frame(&mut sock).await {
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
                let resp_inner = match cmd {
                    634 => serde_json::json!({
                        "reqId": req_id,
                        "error_code": 0,
                        "data": { "maxSize": 10_485_760 }
                    }),
                    631 => serde_json::json!({
                        "reqId": req_id,
                        "error_code": 0,
                        "data": { "bkid": "bk-live-1" }
                    }),
                    630 => serde_json::json!({
                        "reqId": req_id,
                        "error_code": 0,
                        "data": { "bkid": "bk-live-1", "expired_time": 1_800_000_000 }
                    }),
                    632 => serde_json::json!({
                        "reqId": req_id,
                        "error_code": 0,
                        "data": {
                            "bkid": "bk-live-1",
                            "size": 128,
                            "created_time": 1_750_000_000,
                            "expired_time": 1_800_000_000,
                            "pc_device_name": "TEST-PC"
                        }
                    }),
                    _ => continue,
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
                write_ws_server_binary(&mut sock, &frame).await;
                if cmd == 632 {
                    break;
                }
            }
        });

        let sk_http = secret_key.clone();
        let enk_http = enk.clone();
        let http_base_srv = http_base.clone();
        let http_srv = tokio::spawn(async move {
            let mut uploaded_backup_chunks = Vec::new();

            // 1. Viewer key
            let (mut sock, _) = http_listener.accept().await.unwrap();
            let (req_line, _, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("GET /api/getCloudViewerKey?"));
            let inner = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": { "viewerKey": "vk-mig", "enk": enk_http }
            });
            let body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": zalo_proto::crypto::encode_aes(&sk_http, &inner.to_string()).unwrap()
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &body).as_bytes())
                .await
                .unwrap();

            // 2. Recent migration
            let (mut sock, _) = http_listener.accept().await.unwrap();
            let (req_line, _, body) = read_http_request(&mut sock).await;
            assert!(req_line.contains("/zalocloud/migration/v1/migraterecent"));
            let enc_val = extract_encrypted_params_from_req(&req_line, &body);
            let dec = zalo_proto::decrypt_zcloud_envelope(&enk_http, enc_val.as_str().unwrap()).unwrap();
            let migrated_recent_payload: serde_json::Value = serde_json::from_str(&dec).unwrap();
            let recent_resp = zalo_proto::encrypt_zcloud_envelope(
                &enk_http,
                &serde_json::json!({
                    "cloud_item": {
                        "noiseId": "n_mig_recent",
                        "ts": 1_750_000_001
                    }
                })
                .to_string(),
            )
            .unwrap();
            let resp_body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": recent_resp
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            // 3. Get upload url
            let (mut sock, _) = http_listener.accept().await.unwrap();
            let (req_line, _, _) = read_http_request(&mut sock).await;
            assert!(req_line.contains("/zalocloud/migration/v1/getuploadurl"));
            let urls_resp = zalo_proto::encrypt_zcloud_envelope(
                &enk_http,
                &serde_json::json!({ "listUrls": [format!("{http_base_srv}/cloud_up")] }).to_string(),
            )
            .unwrap();
            let resp_body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": urls_resp
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            // 4. Chunked migration upload -> -904 with wrapped cloud_item
            let (mut sock, _) = http_listener.accept().await.unwrap();
            let (req_line, hdrs, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("POST /cloud_up?"));
            assert!(hdrs.contains_key("x-zl-msi"));
            let done_resp = zalo_proto::encrypt_zcloud_envelope(
                &enk_http,
                &serde_json::json!({
                    "cloud_item": {
                        "noiseId": "n_mig_chunk",
                        "ts": 1_600_000_000
                    }
                })
                .to_string(),
            )
            .unwrap();
            let resp_body = serde_json::json!({
                "error_code": -904,
                "error_message": "FileIsDone",
                "data": done_resp
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            // 5. PC2MB backup upload chunk
            let (mut sock, _) = http_listener.accept().await.unwrap();
            let (req_line, _, body) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("POST /api/backuppc2mb/upload?"));
            uploaded_backup_chunks.push(body);
            let inner = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": { "uploaded": true }
            });
            let resp_body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": zalo_proto::crypto::encode_aes(&sk_http, &inner.to_string()).unwrap()
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            (migrated_recent_payload, uploaded_backup_chunks)
        });

        let (client, ws) = make_loopback_client_and_ws("10001", &http_base, &ws_url, secret_key);
        let service = ZCloudService::new("10001".to_string(), db.clone(), vault.clone(), client, ws.clone());
        service
            .complete_pcloud_key_transfer(2, TEST_RSA_SPKI_B64, TEST_RSA_PKCS1_B64)
            .unwrap();

        let recent_msg = DbMessage {
            msg_id: "g_recent".to_string(),
            cli_msg_id: "c_recent".to_string(),
            thread_id: "20002".to_string(),
            thread_type: thread_type::USER,
            uid_from: "10001".to_string(),
            msg_type: "chat.photo".to_string(),
            ts: Utc::now().timestamp_millis() - 1000,
            is_self: true,
            ..Default::default()
        };
        let recent_db = service
            .migrate_message_to_zcloud(&recent_msg, None, None, false)
            .await
            .unwrap()
            .expect("recent migrated item");
        assert_eq!(recent_db.noise_id, "n_mig_recent");
        assert!(db.get_zcloud_item_by_noise_id("n_mig_recent").unwrap().is_some());

        let old_msg = DbMessage {
            msg_id: "g_old".to_string(),
            cli_msg_id: "c_old".to_string(),
            thread_id: "20002".to_string(),
            thread_type: thread_type::USER,
            uid_from: "10001".to_string(),
            msg_type: "chat.photo".to_string(),
            ts: 1_600_000_000_000,
            is_self: true,
            ..Default::default()
        };
        let chunk_db = service
            .migrate_message_to_zcloud(&old_msg, Some(b"old-media-bytes"), None, false)
            .await
            .unwrap()
            .expect("chunk migrated item");
        assert_eq!(chunk_db.noise_id, "n_mig_chunk");
        assert!(db.get_zcloud_item_by_noise_id("n_mig_chunk").unwrap().is_some());

        let mut progress = Vec::new();
        let backup_meta = service
            .create_and_upload_pc2mb_backup(|done, total| progress.push((done, total)))
            .await
            .expect("create_and_upload_pc2mb_backup");
        assert_eq!(backup_meta.bkid, "bk-live-1");
        assert_eq!(progress, vec![(1, 1)]);

        let (recent_payload, chunks) = http_srv.await.unwrap();
        assert_eq!(recent_payload["msgInfo"]["cliMsgId"], "c_recent");
        assert_eq!(recent_payload["msgInfo"]["zKey"], "c_recent_20002_10001");
        assert_eq!(chunks.len(), 1);
        let chunk_str = String::from_utf8_lossy(&chunks[0]);
        assert!(chunk_str.contains(r#"name="param""#));
        assert!(chunk_str.contains(r#"name="file_data""#));

        // Verify multipart file_data contains a valid gzip stream of the exported JSON DB.
        let marker = b"\r\n\r\n\x1f\x8b";
        let gz_start = chunks[0]
            .windows(marker.len())
            .position(|w| w == marker)
            .expect("gzip header inside file_data part")
            + 4;
        let first_crlf = chunks[0]
            .windows(2)
            .position(|w| w == b"\r\n")
            .expect("multipart boundary line");
        let closing_delim = [&b"\r\n"[..], &chunks[0][..first_crlf]].concat();
        let boundary_pos = chunks[0][gz_start..]
            .windows(closing_delim.len())
            .position(|w| w == closing_delim.as_slice())
            .map(|p| gz_start + p)
            .unwrap_or(chunks[0].len());
        let mut decoder = GzDecoder::new(&chunks[0][gz_start..boundary_pos]);
        let mut decompressed = String::new();
        decoder.read_to_string(&mut decompressed).unwrap();
        assert!(decompressed.contains("hello backup"));
        assert!(!decompressed.contains("E2EE_PRIV_IDENTITY_SECRET"));
        assert!(!decompressed.contains("E2EE_PRIV_SPK_SECRET"));
        assert!(!decompressed.contains("E2EE_PRIV_PREKEY_SECRET"));
        assert!(!decompressed.contains("E2EE_SESSION_ROOT_SECRET"));
        let backup_json: serde_json::Value = serde_json::from_str(&decompressed).unwrap();
        assert!(backup_json["e2ee_identity"].as_array().unwrap().is_empty());
        assert!(backup_json["e2ee_signed_prekey"].as_array().unwrap().is_empty());
        assert!(backup_json["e2ee_prekey"].as_array().unwrap().is_empty());
        assert!(backup_json["e2ee_session"].as_array().unwrap().is_empty());

        ws_srv.await.unwrap();
        ws.stop();
        let _ = vault.clear();
    }

    #[tokio::test]
    async fn download_and_decrypt_item_falls_back_to_pcloudsession_query_param() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let secret_key = encode_base64(&[0x44u8; 16]);
        let enk = encode_base64(&[0x45u8; 32]);
        let vault_path = temp_vault_path("url_pcloudsession");
        let vault = PCloudKeyVault::new(&vault_path);
        let db = ZaloDb::open_in_memory().unwrap();

        let kp = PCloudRsaKeyPair::from_spki_and_private_b64(TEST_RSA_SPKI_B64, TEST_RSA_PKCS1_B64, 5)
            .unwrap();
        let plaintext = b"Decrypted via ?pcloudsession= fallback";
        let (cipher_bytes, sess_b64) = encrypt_media_linear(plaintext).unwrap();
        let wrapped_key = kp
            .encrypt_oaep_sha256_b64(&decode_base64(&sess_b64).unwrap())
            .unwrap();
        let encoded_session: String = wrapped_key
            .bytes()
            .flat_map(|b| match b {
                b'+' => b"%2B".to_vec(),
                b'/' => b"%2F".to_vec(),
                b'=' => b"%3D".to_vec(),
                other => vec![other],
            })
            .map(|b| b as char)
            .collect();

        db.upsert_zcloud_items(&[DbZCloudItem {
            noise_id: "url_sess_1".to_string(),
            z_key: "zk_url_sess".to_string(),
            thread_id: "20002".to_string(),
            thread_type: thread_type::USER,
            msg_type: "share.file".to_string(),
            checksum: md5_hex(plaintext),
            encrypt_info_json: String::new(),
            ts: 1_700_000_000_000,
            ..Default::default()
        }])
        .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let sk_srv = secret_key.clone();
        let enk_srv = enk.clone();
        let base_srv = base_url.clone();
        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut sock).await;
            let inner = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": { "viewerKey": "vk-url", "enk": enk_srv }
            });
            let body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": zalo_proto::crypto::encode_aes(&sk_srv, &inner.to_string()).unwrap()
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &body).as_bytes())
                .await
                .unwrap();

            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut sock).await;
            let dl_url = format!("{base_srv}/dl/url_sess_1?pcloudsession={encoded_session}&sig=ok");
            let enc_resp = zalo_proto::encrypt_zcloud_envelope(
                &enk_srv,
                &serde_json::json!({ "download_urls": { "url_sess_1": dl_url } }).to_string(),
            )
            .unwrap();
            let body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": enc_resp
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &body).as_bytes())
                .await
                .unwrap();

            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut sock).await;
            sock.write_all(&http_bytes_response(200, "OK", &cipher_bytes))
                .await
                .unwrap();
        });

        let (client, ws) = make_loopback_client_and_ws("10001", &base_url, "ws://127.0.0.1:1", secret_key);
        let service = ZCloudService::new("10001".to_string(), db, vault.clone(), client, ws.clone());
        service
            .complete_pcloud_key_transfer(5, TEST_RSA_SPKI_B64, TEST_RSA_PKCS1_B64)
            .unwrap();

        let dest = std::env::temp_dir().join(format!("zalo_url_sess_{}.bin", new_uuid_v4()));
        service
            .download_and_decrypt_item("url_sess_1", &dest)
            .await
            .expect("download_and_decrypt_item with ?pcloudsession=");
        assert_eq!(std::fs::read(&dest).unwrap(), plaintext);

        let _ = std::fs::remove_file(&dest);
        srv.await.unwrap();
        ws.stop();
        let _ = vault.clear();
    }

    #[tokio::test]
    async fn sync_queue_stops_on_cursor_cycle_and_max_pages() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let secret_key = encode_base64(&[0x55u8; 16]);
        let enk = encode_base64(&[0x56u8; 32]);
        let vault_path = temp_vault_path("cycle_guard");
        let vault = PCloudKeyVault::new(&vault_path);
        let db = ZaloDb::open_in_memory().unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let sk_srv = secret_key.clone();
        let enk_srv = enk.clone();
        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut sock).await;
            let inner = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": { "viewerKey": "vk-cyc", "enk": enk_srv }
            });
            let body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": zalo_proto::crypto::encode_aes(&sk_srv, &inner.to_string()).unwrap()
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &body).as_bytes())
                .await
                .unwrap();

            // Run 1: oscillating cursors A -> B -> A must stop after 3 pages.
            let cycle_cursors = ["cur_A", "cur_B", "cur_A"];
            for (idx, cur) in cycle_cursors.iter().enumerate() {
                let (mut sock, _) = listener.accept().await.unwrap();
                let _ = read_http_request(&mut sock).await;
                let payload = serde_json::json!({
                    "mediaItems": [{
                        "noiseId": format!("cyc_item_{idx}"),
                        "ts": 1000 + idx as i64,
                        "msgInfo": { "cliMsgId": format!("{idx}"), "srcId": "20002", "destId": "10001", "destType": 3 }
                    }],
                    "lastNoiseId": cur,
                    "hasMore": true
                });
                let enc_resp = zalo_proto::encrypt_zcloud_envelope(&enk_srv, &payload.to_string()).unwrap();
                let resp_body = serde_json::json!({ "error_code": 0, "error_message": "", "data": enc_resp }).to_string();
                sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                    .await
                    .unwrap();
            }

            // Run 2: force_reset resets cursor, then > MAX_SYNC_PAGES pages must stop at MAX_SYNC_PAGES.
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, _, _) = read_http_request(&mut sock).await;
            assert!(req_line.contains("/cloudmedia/queue/pc/reset"));
            let enc_resp = zalo_proto::encrypt_zcloud_envelope(&enk_srv, "{}").unwrap();
            let resp_body = serde_json::json!({ "error_code": 0, "error_message": "", "data": enc_resp }).to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            let mut max_page_requests = 0usize;
            for page_idx in 0..MAX_SYNC_PAGES {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (req_line, _, _) = read_http_request(&mut sock).await;
                assert!(req_line.contains("/cloudmedia/queue/pc/verify"));
                max_page_requests += 1;
                let payload = serde_json::json!({
                    "mediaItems": [{
                        "noiseId": format!("max_item_{page_idx}"),
                        "ts": 2000 + page_idx as i64,
                        "msgInfo": { "cliMsgId": format!("m_{page_idx}"), "srcId": "20002", "destId": "10001", "destType": 3 }
                    }],
                    "lastNoiseId": format!("page_cur_{page_idx}"),
                    "hasMore": true
                });
                let enc_resp = zalo_proto::encrypt_zcloud_envelope(&enk_srv, &payload.to_string()).unwrap();
                let resp_body = serde_json::json!({ "error_code": 0, "error_message": "", "data": enc_resp }).to_string();
                sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                    .await
                    .unwrap();
            }

            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, _, _) = read_http_request(&mut sock).await;
            assert!(req_line.contains("/cloudmedia/onboarding/pc/ack/v2"));
            let enc_resp = zalo_proto::encrypt_zcloud_envelope(&enk_srv, "{}").unwrap();
            let resp_body = serde_json::json!({ "error_code": 0, "error_message": "", "data": enc_resp }).to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            max_page_requests
        });

        let (client, ws) = make_loopback_client_and_ws("10001", &base_url, "ws://127.0.0.1:1", secret_key);
        let service = ZCloudService::new("10001".to_string(), db.clone(), vault.clone(), client, ws.clone());

        let synced_cycle = service.sync_queue(false).await.unwrap();
        assert_eq!(synced_cycle, 3);
        assert_eq!(
            db.get_zcloud_cursor(ZCLOUD_QUEUE_CURSOR_KEY).unwrap().as_deref(),
            Some("cur_B")
        );

        let synced_max = service.sync_queue(true).await.unwrap();
        assert_eq!(synced_max, MAX_SYNC_PAGES);
        assert_eq!(srv.await.unwrap(), MAX_SYNC_PAGES);

        ws.stop();
        let _ = vault.clear();
    }

    #[tokio::test]
    async fn migrate_message_to_zcloud_breaks_early_on_904_file_is_done() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let secret_key = encode_base64(&[0x66u8; 16]);
        let enk = encode_base64(&[0x67u8; 32]);
        let vault_path = temp_vault_path("mig_904_break");
        let vault = PCloudKeyVault::new(&vault_path);
        let db = ZaloDb::open_in_memory().unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let sk_srv = secret_key.clone();
        let enk_srv = enk.clone();
        let base_srv = base_url.clone();
        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut sock).await;
            let inner = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": { "viewerKey": "vk-904", "enk": enk_srv }
            });
            let body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": zalo_proto::crypto::encode_aes(&sk_srv, &inner.to_string()).unwrap()
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &body).as_bytes())
                .await
                .unwrap();

            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut sock).await;
            let urls_resp = zalo_proto::encrypt_zcloud_envelope(
                &enk_srv,
                &serde_json::json!({ "listUrls": [format!("{base_srv}/chunk_up")] }).to_string(),
            )
            .unwrap();
            let body = serde_json::json!({ "error_code": 0, "error_message": "", "data": urls_resp }).to_string();
            sock.write_all(http_json_response(200, "OK", &body).as_bytes())
                .await
                .unwrap();

            // Multi-chunk media (> 1 MiB) should only upload chunk 0 before breaking on -904.
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, _, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("POST /chunk_up?"));
            let done_resp = zalo_proto::encrypt_zcloud_envelope(
                &enk_srv,
                &serde_json::json!({
                    "cloud_item": {
                        "noiseId": "n_904_early",
                        "ts": 1_600_000_000
                    }
                })
                .to_string(),
            )
            .unwrap();
            let resp_body = serde_json::json!({
                "error_code": -904,
                "error_message": "FileIsDone",
                "data": done_resp
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();
            1usize
        });

        let (client, ws) = make_loopback_client_and_ws("10001", &base_url, "ws://127.0.0.1:1", secret_key);
        let service = ZCloudService::new("10001".to_string(), db, vault.clone(), client, ws.clone());
        service
            .complete_pcloud_key_transfer(2, TEST_RSA_SPKI_B64, TEST_RSA_PKCS1_B64)
            .unwrap();

        let big_media = vec![0xCDu8; MIGRATION_CHUNK_SIZE + 65_536];
        let old_msg = DbMessage {
            msg_id: "g_big".to_string(),
            cli_msg_id: "c_big".to_string(),
            thread_id: "20002".to_string(),
            thread_type: thread_type::USER,
            uid_from: "10001".to_string(),
            msg_type: "share.file".to_string(),
            ts: 1_600_000_000_000,
            is_self: true,
            ..Default::default()
        };
        let migrated = service
            .migrate_message_to_zcloud(&old_msg, Some(&big_media), None, false)
            .await
            .unwrap()
            .expect("early -904 returns item");
        assert_eq!(migrated.noise_id, "n_904_early");
        assert_eq!(migrated.ts, 1_600_000_000_000);
        assert_eq!(srv.await.unwrap(), 1);

        ws.stop();
        let _ = vault.clear();
    }

    #[tokio::test]
    async fn grace_period_bulk_download_resilient_to_partial_failures_cancel_and_concurrency() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let secret_key = encode_base64(&[0x77u8; 16]);
        let enk = encode_base64(&[0x78u8; 32]);
        let vault_path = temp_vault_path("bulk_resilience");
        let vault = PCloudKeyVault::new(&vault_path);
        let db = ZaloDb::open_in_memory().unwrap();

        let good_1 = b"good payload 1";
        let good_2 = b"good payload 2";
        db.upsert_zcloud_items(&[
            DbZCloudItem {
                noise_id: "good_1".to_string(),
                z_key: "zk_g1".to_string(),
                thread_id: "20002".to_string(),
                thread_type: thread_type::USER,
                checksum: md5_hex(good_1),
                media_info_json: serde_json::json!({ "fileName": "good_1.bin" }).to_string(),
                ts: 1_700_000_000_001,
                ..Default::default()
            },
            DbZCloudItem {
                noise_id: "bad_http".to_string(),
                z_key: "zk_bh".to_string(),
                thread_id: "20002".to_string(),
                thread_type: thread_type::USER,
                checksum: md5_hex(b"unreachable"),
                media_info_json: serde_json::json!({ "fileName": "bad_http.bin" }).to_string(),
                ts: 1_700_000_000_002,
                ..Default::default()
            },
            DbZCloudItem {
                noise_id: "bad_md5".to_string(),
                z_key: "zk_bm".to_string(),
                thread_id: "20002".to_string(),
                thread_type: thread_type::USER,
                checksum: "00000000000000000000000000000000".to_string(),
                media_info_json: serde_json::json!({ "fileName": "bad_md5.bin" }).to_string(),
                ts: 1_700_000_000_003,
                ..Default::default()
            },
            DbZCloudItem {
                noise_id: "missing_url".to_string(),
                z_key: "zk_mu".to_string(),
                thread_id: "20002".to_string(),
                thread_type: thread_type::USER,
                checksum: md5_hex(b"no url"),
                media_info_json: serde_json::json!({ "fileName": "missing_url.bin" }).to_string(),
                ts: 1_700_000_000_004,
                ..Default::default()
            },
            DbZCloudItem {
                noise_id: "good_2".to_string(),
                z_key: "zk_g2".to_string(),
                thread_id: "20002".to_string(),
                thread_type: thread_type::USER,
                checksum: md5_hex(good_2),
                media_info_json: serde_json::json!({ "fileName": "good_2.bin" }).to_string(),
                ts: 1_700_000_000_005,
                ..Default::default()
            },
        ])
        .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let sk_srv = secret_key.clone();
        let enk_srv = enk.clone();
        let base_srv = base_url.clone();
        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut sock).await;
            let inner = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": { "viewerKey": "vk-res", "enk": enk_srv }
            });
            let body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": zalo_proto::crypto::encode_aes(&sk_srv, &inner.to_string()).unwrap()
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &body).as_bytes())
                .await
                .unwrap();

            // Run 1: partial failures batch
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut sock).await;
            let urls_map = serde_json::json!({
                "good_1": format!("{base_srv}/m/good_1"),
                "bad_http": format!("{base_srv}/m/bad_http"),
                "bad_md5": format!("{base_srv}/m/bad_md5"),
                "good_2": format!("{base_srv}/m/good_2")
            });
            let enc_resp = zalo_proto::encrypt_zcloud_envelope(
                &enk_srv,
                &serde_json::json!({ "download_urls": urls_map }).to_string(),
            )
            .unwrap();
            let resp_body = serde_json::json!({ "error_code": 0, "error_message": "", "data": enc_resp }).to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            for _ in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (req_line, _, _) = read_http_request(&mut sock).await;
                if req_line.contains("/m/good_1") {
                    sock.write_all(&http_bytes_response(200, "OK", good_1)).await.unwrap();
                } else if req_line.contains("/m/bad_http") {
                    sock.write_all(&http_bytes_response(404, "Not Found", b"gone")).await.unwrap();
                } else if req_line.contains("/m/bad_md5") {
                    sock.write_all(&http_bytes_response(200, "OK", b"corrupt")).await.unwrap();
                } else if req_line.contains("/m/good_2") {
                    sock.write_all(&http_bytes_response(200, "OK", good_2)).await.unwrap();
                }
            }
            // Fourth HTTP GET for good_2
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, _, _) = read_http_request(&mut sock).await;
            assert!(req_line.contains("/m/good_2"));
            sock.write_all(&http_bytes_response(200, "OK", good_2)).await.unwrap();

            // Run 2: cancellation + concurrency guard
            let (mut sock, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut sock).await;
            let urls_map = serde_json::json!({
                "good_1": format!("{base_srv}/m/good_1"),
                "good_2": format!("{base_srv}/m/good_2")
            });
            let enc_resp = zalo_proto::encrypt_zcloud_envelope(
                &enk_srv,
                &serde_json::json!({ "download_urls": urls_map }).to_string(),
            )
            .unwrap();
            let resp_body = serde_json::json!({ "error_code": 0, "error_message": "", "data": enc_resp }).to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, _, _) = read_http_request(&mut sock).await;
            assert!(req_line.contains("/m/good_1"));
            sock.write_all(&http_bytes_response(200, "OK", good_1)).await.unwrap();
        });

        let (client, ws) = make_loopback_client_and_ws("10001", &base_url, "ws://127.0.0.1:1", secret_key);
        let service = ZCloudService::new("10001".to_string(), db, vault.clone(), client, ws.clone());

        let dest_dir = std::env::temp_dir().join(format!("zalo_bulk_res_{}", new_uuid_v4()));
        let ids = vec![
            "good_1".to_string(),
            "missing_in_db".to_string(),
            "bad_http".to_string(),
            "bad_md5".to_string(),
            "missing_url".to_string(),
            "good_2".to_string(),
        ];
        let (done, failed, cancelled) = service
            .grace_period_bulk_download(&dest_dir, ids, |_, _| {})
            .await
            .expect("partial failures do not abort bulk download");
        assert_eq!((done, failed, cancelled), (2, 4, false));
        assert_eq!(std::fs::read(dest_dir.join("good_1.bin")).unwrap(), good_1);
        assert_eq!(std::fs::read(dest_dir.join("good_2.bin")).unwrap(), good_2);

        // Concurrent call must fail explicitly while another bulk download is active, and RAII guard resets it.
        let dest_dir_2 = std::env::temp_dir().join(format!("zalo_bulk_res2_{}", new_uuid_v4()));
        let svc_c = service.clone();
        let dir_c = dest_dir_2.clone();
        let active_fut = service.grace_period_bulk_download(
            &dest_dir_2,
            vec!["good_1".to_string(), "good_2".to_string()],
            move |done, _| {
                if done == 1 {
                    svc_c.cancel_grace_download();
                }
            },
        );
        let (res_active, res_concurrent) = tokio::join!(active_fut, async {
            tokio::task::yield_now().await;
            service
                .grace_period_bulk_download(&dir_c, vec!["good_1".to_string()], |_, _| {})
                .await
        });
        assert_eq!(res_active.unwrap(), (1, 0, true));
        assert!(
            res_concurrent
                .unwrap_err()
                .to_string()
                .contains("already in progress")
        );
        assert!(!service.inner.bulk_running.load(Ordering::Acquire));

        let _ = std::fs::remove_dir_all(&dest_dir);
        let _ = std::fs::remove_dir_all(&dest_dir_2);
        srv.await.unwrap();
        ws.stop();
        let _ = vault.clear();
    }

    #[tokio::test]
    async fn refresh_dashboard_with_options_excludes_hidden_threads_from_local_usage_totals() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;
        use zalo_store::DbConversation;

        let secret_key = encode_base64(&[0x72u8; 16]);
        let enk = encode_base64(&[0x82u8; 32]);
        let vault_path = temp_vault_path("dash_hidden_usage");
        let vault = PCloudKeyVault::new(&vault_path);
        let db = ZaloDb::open_in_memory().unwrap();

        db.upsert_conversation(&DbConversation {
            thread_id: "t_vis".to_string(),
            thread_type: thread_type::USER,
            title: "Visible".to_string(),
            is_hidden: false,
            updated_at: 100,
            ..Default::default()
        })
        .unwrap();
        db.upsert_conversation(&DbConversation {
            thread_id: "t_hid".to_string(),
            thread_type: thread_type::GROUP,
            title: "Hidden Group".to_string(),
            is_hidden: true,
            updated_at: 200,
            ..Default::default()
        })
        .unwrap();

        db.upsert_zcloud_items(&[
            DbZCloudItem {
                noise_id: "vis_photo".to_string(),
                z_key: "z_vp".to_string(),
                thread_id: "t_vis".to_string(),
                thread_type: thread_type::USER,
                msg_type: "chat.photo".to_string(),
                media_size: 1_200,
                ts: 100,
                ..Default::default()
            },
            DbZCloudItem {
                noise_id: "vis_video".to_string(),
                z_key: "z_vv".to_string(),
                thread_id: "t_vis".to_string(),
                thread_type: thread_type::USER,
                msg_type: "chat.video.msg".to_string(),
                media_size: 2_800,
                ts: 200,
                ..Default::default()
            },
            DbZCloudItem {
                noise_id: "hid_photo".to_string(),
                z_key: "z_hp".to_string(),
                thread_id: "t_hid".to_string(),
                thread_type: thread_type::GROUP,
                msg_type: "chat.photo".to_string(),
                media_size: 9_500,
                ts: 300,
                ..Default::default()
            },
        ])
        .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let sk_srv = secret_key.clone();
        let enk_srv = enk.clone();

        let srv = tokio::spawn(async move {
            loop {
                let Ok(Ok((mut sock, _))) = tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    listener.accept(),
                )
                .await
                else {
                    break;
                };
                let (req_line, _, _) = read_http_request(&mut sock).await;
                if req_line.contains("/api/getCloudViewerKey") {
                    let inner = serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": { "viewerKey": "vk-usage", "enk": enk_srv }
                    });
                    let body = serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": zalo_proto::crypto::encode_aes(&sk_srv, &inner.to_string()).unwrap()
                    })
                    .to_string();
                    sock.write_all(http_json_response(200, "OK", &body).as_bytes())
                        .await
                        .unwrap();
                } else if req_line.contains("/api/getFamilyViewerKey") {
                    sock.write_all(http_json_response(404, "Not Found", "{}").as_bytes())
                        .await
                        .unwrap();
                } else {
                    let enc_resp = zalo_proto::encrypt_zcloud_envelope(&enk_srv, "{}").unwrap();
                    let body = serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": enc_resp
                    })
                    .to_string();
                    sock.write_all(http_json_response(200, "OK", &body).as_bytes())
                        .await
                        .unwrap();
                }
            }
        });

        let (client, ws) = make_loopback_client_and_ws("10001", &base_url, "ws://127.0.0.1:1", secret_key);
        ws.stop();
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        client.fetch_cloud_viewer_keys().await.unwrap();
        let service = ZCloudService::new("10001".to_string(), db, vault.clone(), client, ws);

        let snap_filtered = service.refresh_dashboard_with_options(true, 0, 50).await.unwrap();
        assert_eq!(snap_filtered.local_item_count, 2);
        assert_eq!(snap_filtered.local_usage_bytes, 4_000);
        assert_eq!(
            snap_filtered.items.iter().map(|i| i.noise_id.as_str()).collect::<Vec<_>>(),
            vec!["vis_video", "vis_photo"]
        );

        let snap_unfiltered = service.refresh_dashboard_with_options(false, 0, 50).await.unwrap();
        assert_eq!(snap_unfiltered.local_item_count, 3);
        assert_eq!(snap_unfiltered.local_usage_bytes, 13_500);
        assert_eq!(snap_unfiltered.items.len(), 3);

        srv.abort();
        let _ = vault.clear();
    }

    #[tokio::test]
    async fn migrate_message_to_zcloud_recent_e2ee_uses_rsa_wrapped_chunk_upload() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let secret_key = encode_base64(&[0x93u8; 16]);
        let enk = encode_base64(&[0xA3u8; 32]);
        let vault_path = temp_vault_path("mig_e2ee_recent");
        let vault = PCloudKeyVault::new(&vault_path);
        let db = ZaloDb::open_in_memory().unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let sk_srv = secret_key.clone();
        let enk_srv = enk.clone();
        let base_srv = base_url.clone();
        let srv = tokio::spawn(async move {
            let mut request_lines = Vec::new();

            // 1. Viewer key
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, _, _) = read_http_request(&mut sock).await;
            request_lines.push(req_line);
            let inner = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": { "viewerKey": "vk-e2ee", "enk": enk_srv }
            });
            let body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": zalo_proto::crypto::encode_aes(&sk_srv, &inner.to_string()).unwrap()
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &body).as_bytes())
                .await
                .unwrap();

            // 2. Get upload url for recent E2EE item (must NOT call /migraterecent or /cloudmedia/migrate)
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, _, _) = read_http_request(&mut sock).await;
            assert!(req_line.contains("/zalocloud/migration/v1/getuploadurl"));
            assert!(!req_line.contains("migraterecent"));
            assert!(!req_line.contains("/cloudmedia/migrate"));
            request_lines.push(req_line);
            let urls_resp = zalo_proto::encrypt_zcloud_envelope(
                &enk_srv,
                &serde_json::json!({ "listUrls": [format!("{base_srv}/cloud_up")] }).to_string(),
            )
            .unwrap();
            let body = serde_json::json!({ "error_code": 0, "error_message": "", "data": urls_resp }).to_string();
            sock.write_all(http_json_response(200, "OK", &body).as_bytes())
                .await
                .unwrap();

            // 3. RSA-wrapped chunk upload commit
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, uploaded_hdrs, body) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("POST /cloud_up?"));
            request_lines.push(req_line);

            let first_crlf = body
                .windows(2)
                .position(|w| w == b"\r\n")
                .expect("multipart boundary");
            let boundary = &body[..first_crlf];
            let part_start = body
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .expect("multipart header end")
                + 4;
            let closing_delim = [&b"\r\n"[..], boundary].concat();
            let part_end = body[part_start..]
                .windows(closing_delim.len())
                .position(|w| w == closing_delim.as_slice())
                .map(|p| part_start + p)
                .expect("multipart closing boundary");
            let uploaded_cipher = body[part_start..part_end].to_vec();

            let done_resp = zalo_proto::encrypt_zcloud_envelope(
                &enk_srv,
                &serde_json::json!({
                    "cloud_item": {
                        "noiseId": "n_e2ee_rsa",
                        "ts": 1_750_000_010
                    }
                })
                .to_string(),
            )
            .unwrap();
            let resp_body = serde_json::json!({
                "error_code": -904,
                "error_message": "FileIsDone",
                "data": done_resp
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            // 4. Non-E2EE < 14 days item with cached bytes still uses /migraterecent
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, _, _) = read_http_request(&mut sock).await;
            assert!(req_line.contains("/zalocloud/migration/v1/migraterecent"));
            request_lines.push(req_line);
            let recent_resp = zalo_proto::encrypt_zcloud_envelope(
                &enk_srv,
                &serde_json::json!({
                    "cloud_item": {
                        "noiseId": "n_plain_recent",
                        "ts": 1_750_000_020
                    }
                })
                .to_string(),
            )
            .unwrap();
            let resp_body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": recent_resp
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                .await
                .unwrap();

            (request_lines, uploaded_hdrs, uploaded_cipher)
        });

        let (client, ws) = make_loopback_client_and_ws("10001", &base_url, "ws://127.0.0.1:1", secret_key);
        let service = ZCloudService::new("10001".to_string(), db.clone(), vault.clone(), client, ws.clone());
        service
            .complete_pcloud_key_transfer(2, TEST_RSA_SPKI_B64, TEST_RSA_PKCS1_B64)
            .unwrap();

        let recent_ts = Utc::now().timestamp_millis() - 1_000;
        let e2ee_msg = DbMessage {
            msg_id: "g_e2ee_recent".to_string(),
            cli_msg_id: "c_e2ee_recent".to_string(),
            thread_id: "20002".to_string(),
            thread_type: thread_type::USER,
            uid_from: "20002".to_string(),
            msg_type: "chat.photo".to_string(),
            content_json: serde_json::json!({
                "href": "https://cdn.zalo.me/e2ee/pic.jpg?e2esession=abc123==&version=1"
            })
            .to_string(),
            extra_json: serde_json::json!({ "e2ee": true }).to_string(),
            ts: recent_ts,
            is_self: false,
            ..Default::default()
        };

        let missing_err = service
            .migrate_message_to_zcloud(&e2ee_msg, None, None, false)
            .await
            .unwrap_err();
        assert!(missing_err.to_string().contains("Decrypted media bytes"));

        let plaintext = b"Decrypted E2EE photo plaintext for PCloud RSA re-wrapping";
        let migrated_e2ee = service
            .migrate_message_to_zcloud(&e2ee_msg, Some(plaintext), None, false)
            .await
            .unwrap()
            .expect("E2EE RSA-wrapped migrated item");
        assert_eq!(migrated_e2ee.noise_id, "n_e2ee_rsa");
        assert!(db.get_zcloud_item_by_noise_id("n_e2ee_rsa").unwrap().is_some());

        let non_e2ee_recent = DbMessage {
            msg_id: "g_plain_recent".to_string(),
            cli_msg_id: "c_plain_recent".to_string(),
            thread_id: "20002".to_string(),
            thread_type: thread_type::USER,
            uid_from: "10001".to_string(),
            msg_type: "chat.photo".to_string(),
            content_json: serde_json::json!({ "href": "https://cdn.zalo.me/plain.jpg" }).to_string(),
            ts: recent_ts,
            is_self: true,
            ..Default::default()
        };
        let migrated_plain = service
            .migrate_message_to_zcloud(&non_e2ee_recent, Some(b"plain-cached-bytes"), None, false)
            .await
            .unwrap()
            .expect("non-E2EE recent migrated item");
        assert_eq!(migrated_plain.noise_id, "n_plain_recent");

        let (request_lines, uploaded_hdrs, uploaded_cipher) = srv.await.unwrap();
        assert!(request_lines[1].contains("/zalocloud/migration/v1/getuploadurl"));
        assert!(request_lines[2].starts_with("POST /cloud_up?"));
        assert!(request_lines[3].contains("/zalocloud/migration/v1/migraterecent"));

        let final_eci: serde_json::Value =
            serde_json::from_str(uploaded_hdrs.get("x-zl-eci").expect("x-zl-eci header")).unwrap();
        assert_eq!(final_eci["keyVer"], 2);
        assert_eq!(final_eci["algoVersion"], 1);
        let wrapped_key = final_eci["encryptKey"].as_str().expect("RSA-wrapped encryptKey");
        let kp = service.cloned_rsa_key().unwrap();
        let decrypted = kp
            .decrypt_pcloud_media(wrapped_key, &uploaded_cipher)
            .expect("decrypt RSA-wrapped uploaded chunk");
        assert_eq!(decrypted, plaintext);

        let final_mdck: serde_json::Value =
            serde_json::from_str(uploaded_hdrs.get("x-zl-mdck").expect("x-zl-mdck header")).unwrap();
        assert_eq!(final_mdck["checksum"], md5_hex(plaintext));
        assert_eq!(final_mdck["size"], plaintext.len());

        ws.stop();
        let _ = vault.clear();
    }

    #[tokio::test]
    async fn create_and_upload_pc2mb_backup_guards_concurrent_runs_and_resets_flag() {
        let secret_key = encode_base64(&[0x95u8; 16]);
        let vault_path = temp_vault_path("pc2mb_guard");
        let vault = PCloudKeyVault::new(&vault_path);
        let db = ZaloDb::open_in_memory().unwrap();
        let (client, ws) =
            make_loopback_client_and_ws("10001", "http://127.0.0.1:1", "ws://127.0.0.1:1", secret_key);
        let service = ZCloudService::new("10001".to_string(), db, vault.clone(), client, ws.clone());

        service
            .inner
            .pc2mb_backup_running
            .store(true, Ordering::Release);
        let concurrent_err = service
            .create_and_upload_pc2mb_backup(|_, _| {})
            .await
            .unwrap_err();
        assert!(concurrent_err.to_string().contains("already in progress"));
        assert!(service.inner.pc2mb_backup_running.load(Ordering::Acquire));

        service
            .inner
            .pc2mb_backup_running
            .store(false, Ordering::Release);
        let failed_res = service.create_and_upload_pc2mb_backup(|_, _| {}).await;
        assert!(failed_res.is_err());
        assert!(!service.inner.pc2mb_backup_running.load(Ordering::Acquire));

        ws.stop();
        let _ = vault.clear();
    }

    #[tokio::test]
    async fn sync_queue_complete_drains_past_max_pages_handles_action3_and_preserves_cursor_on_reset_failure() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let secret_key = encode_base64(&[0x61u8; 16]);
        let enk = encode_base64(&[0x62u8; 32]);
        let vault_path = temp_vault_path("sync_complete_action3");
        let vault = PCloudKeyVault::new(&vault_path);
        let db = ZaloDb::open_in_memory().unwrap();
        db.set_zcloud_cursor(ZCLOUD_QUEUE_CURSOR_KEY, "existing_cur").unwrap();
        db.upsert_zcloud_items(&[
            DbZCloudItem {
                noise_id: "old_keep".into(),
                z_key: "zk_keep".into(),
                thread_id: "20002".into(),
                thread_type: thread_type::USER,
                msg_type: "chat.photo".into(),
                ts: 1_000,
                cli_ts: 1_000,
                ..Default::default()
            },
            DbZCloudItem {
                noise_id: "old_del_thread".into(),
                z_key: "zk_del".into(),
                thread_id: "30003".into(),
                thread_type: thread_type::USER,
                msg_type: "chat.photo".into(),
                ts: 1_500,
                cli_ts: 1_500,
                ..Default::default()
            },
        ])
        .unwrap();

        let (closed_client, closed_ws) =
            make_loopback_client_and_ws("10001", "http://127.0.0.1:1", "ws://127.0.0.1:1", secret_key.clone());
        let fail_svc = ZCloudService::new("10001".into(), db.clone(), vault.clone(), closed_client, closed_ws.clone());
        assert!(fail_svc.sync_queue(true).await.is_err());
        assert_eq!(
            db.get_zcloud_cursor(ZCLOUD_QUEUE_CURSOR_KEY).unwrap().as_deref(),
            Some("existing_cur")
        );
        assert_eq!(db.list_zcloud_items(None, None, None, false, true, 10).unwrap().len(), 2);
        closed_ws.stop();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let sk_srv = secret_key.clone();
        let enk_srv = enk.clone();
        let total_pages = MAX_SYNC_PAGES + 2;
        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, _, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("GET /api/getCloudViewerKey?"));
            let inner = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": { "viewerKey": "vk-sync", "enk": enk_srv }
            });
            let body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": zalo_proto::crypto::encode_aes(&sk_srv, &inner.to_string()).unwrap()
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &body).as_bytes())
                .await
                .unwrap();

            for idx in 0..total_pages {
                let (mut sock, _) = listener.accept().await.unwrap();
                let (req_line, _, _) = read_http_request(&mut sock).await;
                assert!(req_line.contains("/cloudmedia/queue/pc/verify"));
                let is_last = idx + 1 == total_pages;
                let items = if is_last {
                    serde_json::json!([
                        {
                            "noiseId": format!("item_{idx}"),
                            "action": 1,
                            "ts": 3_000 + idx as i64,
                            "msgInfo": { "cliMsgId": format!("cli_{idx}"), "srcId": "20002", "destId": "10001", "destType": 3 }
                        },
                        {
                            "noiseId": "del_thread_evt",
                            "action": 3,
                            "ts": 2_000,
                            "msgInfo": { "srcId": "30003", "destId": "10001", "destType": 3 }
                        }
                    ])
                } else {
                    serde_json::json!([{
                        "noiseId": format!("item_{idx}"),
                        "action": 1,
                        "ts": 3_000 + idx as i64,
                        "msgInfo": { "cliMsgId": format!("cli_{idx}"), "srcId": "20002", "destId": "10001", "destType": 3 }
                    }])
                };
                let payload = serde_json::json!({
                    "mediaItems": items,
                    "lastNoiseId": format!("cur_{idx}"),
                    "hasMore": !is_last
                });
                let enc_resp = zalo_proto::encrypt_zcloud_envelope(&enk_srv, &payload.to_string()).unwrap();
                let resp_body = serde_json::json!({ "error_code": 0, "error_message": "", "data": enc_resp }).to_string();
                sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                    .await
                    .unwrap();
            }
        });

        let (client, ws) = make_loopback_client_and_ws("10001", &base_url, "ws://127.0.0.1:1", secret_key);
        let service = ZCloudService::new("10001".into(), db.clone(), vault.clone(), client, ws.clone());

        let synced = service.sync_queue_complete(false).await.unwrap();
        assert_eq!(synced, total_pages);
        let stored = db.list_zcloud_items(None, None, None, false, true, 200).unwrap();
        assert!(stored.iter().any(|i| i.noise_id == format!("item_{}", total_pages - 1)));
        assert!(!stored.iter().any(|i| i.noise_id == "old_del_thread"));
        assert_eq!(
            db.get_zcloud_cursor(ZCLOUD_QUEUE_CURSOR_KEY).unwrap().as_deref(),
            Some(format!("cur_{}", total_pages - 1).as_str())
        );

        srv.await.unwrap();
        ws.stop();
        let _ = vault.clear();
    }

    #[tokio::test]
    async fn sync_queue_complete_force_reset_acks_once_after_final_batch() {
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let secret_key = encode_base64(&[0x63u8; 16]);
        let enk = encode_base64(&[0x64u8; 32]);
        let vault_path = temp_vault_path("sync_complete_reset_ack");
        let vault = PCloudKeyVault::new(&vault_path);
        let db = ZaloDb::open_in_memory().unwrap();
        db.set_zcloud_cursor(ZCLOUD_QUEUE_CURSOR_KEY, "stale_cur").unwrap();
        db.upsert_zcloud_items(&[DbZCloudItem {
            noise_id: "stale_before_reset".into(),
            z_key: "zk_stale".into(),
            thread_id: "20002".into(),
            thread_type: thread_type::USER,
            msg_type: "chat.photo".into(),
            ts: 1_000,
            cli_ts: 1_000,
            ..Default::default()
        }])
        .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");
        let sk_srv = secret_key.clone();
        let enk_srv = enk.clone();
        let total_pages = MAX_SYNC_PAGES + 2;
        let (done_tx, mut done_rx) = tokio::sync::oneshot::channel::<()>();

        let srv = tokio::spawn(async move {
            let mut events = Vec::new();
            let mut verify_last_ids = Vec::new();
            let mut acked = Vec::new();
            let mut page_idx = 0usize;

            let (mut sock, _) = listener.accept().await.unwrap();
            let (req_line, _, _) = read_http_request(&mut sock).await;
            assert!(req_line.starts_with("GET /api/getCloudViewerKey?"));
            let inner = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": { "viewerKey": "vk-reset", "enk": enk_srv }
            });
            let body = serde_json::json!({
                "error_code": 0,
                "error_message": "",
                "data": zalo_proto::crypto::encode_aes(&sk_srv, &inner.to_string()).unwrap()
            })
            .to_string();
            sock.write_all(http_json_response(200, "OK", &body).as_bytes())
                .await
                .unwrap();

            loop {
                let mut sock = tokio::select! {
                    _ = &mut done_rx => break,
                    accepted = listener.accept() => accepted.unwrap().0,
                };
                let (req_line, _, body) = read_http_request(&mut sock).await;
                let decode_req_params = || {
                    let enc_val = extract_encrypted_params_from_req(&req_line, &body);
                    let dec_str = zalo_proto::decrypt_zcloud_envelope(
                        &enk_srv,
                        enc_val.as_str().unwrap(),
                    )
                    .unwrap();
                    serde_json::from_str::<serde_json::Value>(&dec_str).unwrap()
                };

                if req_line.contains("/cloudmedia/queue/pc/reset") {
                    events.push("reset".to_string());
                    let enc_resp = zalo_proto::encrypt_zcloud_envelope(&enk_srv, "{}").unwrap();
                    let resp_body = serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": enc_resp
                    })
                    .to_string();
                    sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                        .await
                        .unwrap();
                } else if req_line.contains("/cloudmedia/queue/pc/verify") {
                    let dec_json = decode_req_params();
                    verify_last_ids.push(
                        dec_json["lastNoiseId"]
                            .as_str()
                            .unwrap_or_default()
                            .to_string(),
                    );
                    events.push("verify".to_string());
                    let has_more = page_idx + 1 < total_pages;
                    let payload = serde_json::json!({
                        "mediaItems": [{
                            "noiseId": format!("reset_item_{page_idx}"),
                            "action": 1,
                            "ts": 5_000 + page_idx as i64,
                            "msgInfo": {
                                "cliMsgId": format!("reset_cli_{page_idx}"),
                                "srcId": "20002",
                                "destId": "10001",
                                "destType": 3
                            }
                        }],
                        "lastNoiseId": format!("cur_{page_idx}"),
                        "hasMore": has_more
                    });
                    page_idx += 1;
                    let enc_resp =
                        zalo_proto::encrypt_zcloud_envelope(&enk_srv, &payload.to_string()).unwrap();
                    let resp_body = serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": enc_resp
                    })
                    .to_string();
                    sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                        .await
                        .unwrap();
                } else if req_line.contains("/cloudmedia/onboarding/pc/ack/v2") {
                    let dec_json = decode_req_params();
                    acked.push(dec_json);
                    events.push("ack".to_string());
                    let enc_resp = zalo_proto::encrypt_zcloud_envelope(&enk_srv, "{}").unwrap();
                    let resp_body = serde_json::json!({
                        "error_code": 0,
                        "error_message": "",
                        "data": enc_resp
                    })
                    .to_string();
                    sock.write_all(http_json_response(200, "OK", &resp_body).as_bytes())
                        .await
                        .unwrap();
                } else {
                    panic!("Unexpected request: {req_line}");
                }
            }

            (events, verify_last_ids, acked)
        });

        let (client, ws) = make_loopback_client_and_ws("10001", &base_url, "ws://127.0.0.1:1", secret_key);
        let service = ZCloudService::new("10001".into(), db.clone(), vault.clone(), client, ws.clone());

        let synced = service.sync_queue_complete(true).await.unwrap();
        let _ = done_tx.send(());
        let (events, verify_last_ids, acked) = srv.await.unwrap();

        assert_eq!(synced, total_pages);
        assert!(db.get_zcloud_item_by_noise_id("stale_before_reset").unwrap().is_none());
        assert!(
            db.get_zcloud_item_by_noise_id(&format!("reset_item_{}", total_pages - 1))
                .unwrap()
                .is_some()
        );
        assert_eq!(
            db.get_zcloud_cursor(ZCLOUD_QUEUE_CURSOR_KEY).unwrap().as_deref(),
            Some(format!("cur_{}", total_pages - 1).as_str())
        );

        assert_eq!(verify_last_ids.len(), total_pages);
        assert_eq!(verify_last_ids[0], "");
        assert_eq!(
            verify_last_ids[MAX_SYNC_PAGES],
            format!("cur_{}", MAX_SYNC_PAGES - 1)
        );
        assert_eq!(acked.len(), 1);
        assert_eq!(acked[0]["type"], "cloud_queue");

        let mut expected_events = Vec::with_capacity(total_pages + 2);
        expected_events.push("reset".to_string());
        expected_events.extend(std::iter::repeat_n("verify".to_string(), total_pages));
        expected_events.push("ack".to_string());
        assert_eq!(events, expected_events);

        ws.stop();
        let _ = vault.clear();
    }
}
