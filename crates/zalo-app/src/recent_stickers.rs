use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};

use chrono::Utc;
use tokio::sync::mpsc;
use zalo_proto::client::ZaloClient;
use zalo_proto::models::StickerDetail;
use zalo_store::{DbMessage, DbStickerCache, ZaloDb};

use crate::state::{AppEvent, best_sticker_detail_url, sticker_animation_meta};
use crate::ui::avatar;

pub const MAX_RECENT_STICKERS: usize = 24;
const RECENT_BACKFILL_MSG_LIMIT: usize = 240;

pub type StickerMetaMap = Arc<Mutex<HashMap<String, (u32, u32)>>>;

static RECENT_STICKERS_LOCK: Mutex<()> = Mutex::new(());
static INFLIGHT_RECENT_DETAIL_IDS: LazyLock<Mutex<HashSet<i64>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

#[derive(Clone)]
pub struct RecentStickerSyncCtx {
    pub db: ZaloDb,
    pub client: ZaloClient,
    pub sticker_meta: Option<StickerMetaMap>,
    pub event_tx: mpsc::UnboundedSender<AppEvent>,
    pub egui_ctx: Option<egui::Context>,
}

#[derive(Debug, Clone)]
pub struct RecentStickerCandidate {
    pub sticker_id: i64,
    pub cate_id: i64,
    pub ts_ms: i64,
    pub fallback_detail: Option<StickerDetail>,
}

struct InflightGuard(Vec<i64>);

impl Drop for InflightGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = INFLIGHT_RECENT_DETAIL_IDS.lock() {
            for id in &self.0 {
                set.remove(id);
            }
        }
    }
}

pub fn register_sticker_animation_meta(sticker_meta: Option<&StickerMetaMap>, st: &StickerDetail) {
    let Some(map) = sticker_meta else {
        return;
    };
    if let Some(meta) = sticker_animation_meta(st)
        && !st.sticker_sprite_url.is_empty()
        && let Ok(mut guard) = map.lock()
    {
        guard.insert(st.sticker_sprite_url.clone(), meta);
    }
}

fn collect_evict_keys(st: &StickerDetail) -> Vec<String> {
    let mut keys = Vec::new();
    for url in [
        st.sticker_url.as_str(),
        st.sticker_webp_url.as_deref().unwrap_or(""),
        st.sticker_sprite_url.as_str(),
    ] {
        if !url.is_empty() {
            keys.push(avatar::image_key_for_url("stk", url));
        }
    }
    keys
}

fn db_sticker_to_proto(s: DbStickerCache) -> StickerDetail {
    StickerDetail {
        id: s.sticker_id,
        cate_id: s.cate_id,
        sticker_type: if s.sticker_type == 0 {
            1
        } else {
            s.sticker_type
        },
        text: String::new(),
        sticker_url: s.url,
        sticker_sprite_url: s.sprite_url,
        sticker_webp_url: if s.webp_url.is_empty() {
            None
        } else {
            Some(s.webp_url)
        },
        total_frames: s.total_frames,
        duration: s.duration,
        ..Default::default()
    }
}

fn proto_sticker_to_db(st: &StickerDetail, now: i64) -> DbStickerCache {
    DbStickerCache {
        sticker_id: st.id,
        cate_id: st.cate_id,
        url: st.sticker_url.clone(),
        sprite_url: st.sticker_sprite_url.clone(),
        webp_url: st.sticker_webp_url.clone().unwrap_or_default(),
        total_frames: st.total_frames,
        duration: st.duration,
        width: 0,
        height: 0,
        updated_at: now,
        sticker_type: st.sticker_type,
    }
}

fn parse_json_obj(raw: &str) -> Option<serde_json::Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    if val.is_object() { Some(val) } else { None }
}

fn json_val_i64(val: Option<&serde_json::Value>) -> Option<i64> {
    let v = val?;
    v.as_i64()
        .or_else(|| v.as_u64().and_then(|u| i64::try_from(u).ok()))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
}

fn json_val_str(val: Option<&serde_json::Value>) -> Option<&str> {
    val.and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn is_truthy_effect_id(val: Option<&serde_json::Value>) -> bool {
    let Some(v) = val else {
        return false;
    };
    match v {
        serde_json::Value::Null => false,
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::Number(n) => n
            .as_i64()
            .is_some_and(|i| i != 0)
            || n.as_u64().is_some_and(|u| u != 0)
            || n.as_f64().is_some_and(|f| f != 0.0),
        serde_json::Value::String(s) => {
            let t = s.trim();
            !t.is_empty() && t != "0" && !t.eq_ignore_ascii_case("false") && !t.eq_ignore_ascii_case("null")
        }
        _ => false,
    }
}

fn is_non_trivial_ext_info(val: Option<&serde_json::Value>) -> bool {
    let Some(v) = val else {
        return false;
    };
    match v {
        serde_json::Value::Null => false,
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::Number(n) => n
            .as_i64()
            .is_some_and(|i| i != 0)
            || n.as_u64().is_some_and(|u| u != 0),
        serde_json::Value::String(s) => {
            let t = s.trim();
            !t.is_empty()
                && t != "{}"
                && t != "[]"
                && t != "0"
                && !t.eq_ignore_ascii_case("null")
                && !t.eq_ignore_ascii_case("false")
        }
        serde_json::Value::Array(arr) => !arr.is_empty(),
        serde_json::Value::Object(map) => !map.is_empty(),
    }
}

fn pick_from_sources<'a>(
    sources: &[Option<&'a serde_json::Value>],
    keys: &[&str],
) -> Option<&'a serde_json::Value> {
    for src in sources.iter().flatten() {
        for &key in keys {
            if let Some(v) = src.get(key)
                && !v.is_null()
            {
                return Some(v);
            }
        }
    }
    None
}

pub fn extract_self_sticker_candidate(msg: &DbMessage) -> Option<RecentStickerCandidate> {
    if !msg.is_self || msg.is_deleted || msg.is_recalled || msg.msg_type != "chat.sticker" {
        return None;
    }
    extract_self_sticker_candidate_raw(&msg.content_json, &msg.extra_json, msg.ts)
}

pub fn extract_self_sticker_candidate_raw(
    content_json: &str,
    extra_json: &str,
    ts_ms: i64,
) -> Option<RecentStickerCandidate> {
    let content_val = parse_json_obj(content_json);
    let params_val = content_val
        .as_ref()
        .and_then(|v| v.get("params"))
        .and_then(|p| match p {
            serde_json::Value::Object(_) => Some(p.clone()),
            serde_json::Value::String(s) => parse_json_obj(s),
            _ => None,
        });
    let extra_val = parse_json_obj(extra_json);
    let sources = [
        content_val.as_ref(),
        params_val.as_ref(),
        extra_val.as_ref(),
    ];

    let sticker_id = json_val_i64(pick_from_sources(
        &sources,
        &["id", "stickerId", "sticker_id"],
    ))
    .unwrap_or(0);
    if sticker_id <= 0 {
        return None;
    }

    if is_truthy_effect_id(pick_from_sources(&sources, &["effectId", "effect_id"])) {
        return None;
    }
    if is_non_trivial_ext_info(pick_from_sources(
        &sources,
        &["extInfo", "ext_info", "fssInfo", "fss_info"],
    )) {
        return None;
    }
    if let Some(status) = json_val_i64(pick_from_sources(&sources, &["status"]))
        && status != 0
    {
        return None;
    }

    let cate_id = json_val_i64(pick_from_sources(
        &sources,
        &["catId", "cateId", "cate_id", "cat_id"],
    ))
    .unwrap_or(0);
    let sticker_type = json_val_i64(pick_from_sources(&sources, &["type", "sticker_type"]))
        .and_then(|v| i32::try_from(v).ok())
        .filter(|&v| v > 0)
        .unwrap_or(1);
    let sticker_url = json_val_str(pick_from_sources(
        &sources,
        &["stickerUrl", "sticker_url", "href", "thumb"],
    ))
    .unwrap_or("")
    .to_string();
    let sticker_webp_url = json_val_str(pick_from_sources(
        &sources,
        &["stickerWebpUrl", "sticker_webp_url"],
    ))
    .map(str::to_string);
    let sticker_sprite_url = json_val_str(pick_from_sources(
        &sources,
        &["stickerSpriteUrl", "sticker_sprite_url"],
    ))
    .unwrap_or("")
    .to_string();

    let fallback_detail = (!sticker_url.is_empty()
        || sticker_webp_url.as_deref().is_some_and(|s| !s.is_empty())
        || !sticker_sprite_url.is_empty())
    .then(|| StickerDetail {
        id: sticker_id,
        cate_id,
        sticker_type,
        sticker_url,
        sticker_sprite_url,
        sticker_webp_url,
        ..Default::default()
    });

    Some(RecentStickerCandidate {
        sticker_id,
        cate_id,
        ts_ms,
        fallback_detail,
    })
}

fn should_upgrade_sticker_detail(current: &StickerDetail, incoming: &StickerDetail) -> bool {
    let cur_url = best_sticker_detail_url(current);
    let inc_url = best_sticker_detail_url(incoming);
    if inc_url.is_empty() {
        return false;
    }
    if cur_url.is_empty() {
        return true;
    }
    if incoming.total_frames > current.total_frames {
        return true;
    }
    if current.sticker_sprite_url.is_empty() && !incoming.sticker_sprite_url.is_empty() {
        return true;
    }
    if current.sticker_webp_url.as_deref().unwrap_or("").is_empty()
        && incoming.sticker_webp_url.as_deref().is_some_and(|s| !s.is_empty())
    {
        return true;
    }
    current.cate_id == 0 && incoming.cate_id != 0
}

fn sticker_sig(list: &[StickerDetail], ts_map: &HashMap<i64, i64>) -> Vec<(i64, String, i32, i64)> {
    list.iter()
        .map(|s| {
            (
                s.id,
                best_sticker_detail_url(s).to_string(),
                s.total_frames,
                ts_map.get(&s.id).copied().unwrap_or(0),
            )
        })
        .collect()
}

pub fn merge_recent_sticker_candidates(
    db: &ZaloDb,
    candidates: &[RecentStickerCandidate],
    removed_ids: Option<&HashSet<i64>>,
    sticker_meta: Option<&StickerMetaMap>,
) -> Option<(Vec<StickerDetail>, Vec<i64>)> {
    if candidates.is_empty() && removed_ids.is_none_or(HashSet::is_empty) {
        return None;
    }
    let _guard = RECENT_STICKERS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let existing = db.load_recent_stickers().unwrap_or_default();
    let ts_map = db.load_recent_sticker_timestamps().unwrap_or_default();
    let prev_sig = sticker_sig(&existing, &ts_map);

    let mut by_id: HashMap<i64, (StickerDetail, i64, usize)> = HashMap::new();
    for (idx, st) in existing.into_iter().enumerate() {
        if st.id <= 0 {
            continue;
        }
        if removed_ids.is_some_and(|r| r.contains(&st.id)) {
            continue;
        }
        let ts = ts_map
            .get(&st.id)
            .copied()
            .unwrap_or_else(|| 1_000_000_i64.saturating_sub(idx as i64));
        by_id
            .entry(st.id)
            .and_modify(|cur| {
                if ts > cur.1 {
                    cur.1 = ts;
                }
                if should_upgrade_sticker_detail(&cur.0, &st) {
                    cur.0 = st.clone();
                }
            })
            .or_insert((st, ts, idx));
    }

    let mut next_order = by_id.len();
    for cand in candidates {
        if cand.sticker_id <= 0 || removed_ids.is_some_and(|r| r.contains(&cand.sticker_id)) {
            continue;
        }
        match by_id.entry(cand.sticker_id) {
            std::collections::hash_map::Entry::Occupied(mut e) => {
                let entry = e.get_mut();
                if cand.ts_ms > entry.1 {
                    entry.1 = cand.ts_ms;
                }
                if entry.0.cate_id == 0 && cand.cate_id != 0 {
                    entry.0.cate_id = cand.cate_id;
                }
                if let Some(ref fb) = cand.fallback_detail
                    && should_upgrade_sticker_detail(&entry.0, fb)
                {
                    entry.0 = fb.clone();
                }
            }
            std::collections::hash_map::Entry::Vacant(e) => {
                let detail = cand.fallback_detail.clone().unwrap_or_else(|| StickerDetail {
                    id: cand.sticker_id,
                    cate_id: cand.cate_id,
                    sticker_type: 1,
                    ..Default::default()
                });
                e.insert((detail, cand.ts_ms, next_order));
                next_order += 1;
            }
        }
    }

    let all_ids: Vec<i64> = by_id.keys().copied().collect();
    if !all_ids.is_empty()
        && let Ok(cached) = db.get_sticker_cache(&all_ids)
    {
        for row in cached {
            if let Some(entry) = by_id.get_mut(&row.sticker_id) {
                let proto = db_sticker_to_proto(row);
                if should_upgrade_sticker_detail(&entry.0, &proto) {
                    entry.0 = proto;
                }
            }
        }
    }

    let mut ranked: Vec<(StickerDetail, i64, usize)> = by_id.into_values().collect();
    ranked.sort_by_key(|(_, ts, order)| (Reverse(*ts), *order));
    ranked.truncate(MAX_RECENT_STICKERS);

    let mut next_ts_map: HashMap<i64, i64> = HashMap::with_capacity(ranked.len());
    let mut merged: Vec<StickerDetail> = Vec::with_capacity(ranked.len());
    let mut missing_ids: Vec<i64> = Vec::new();
    for (st, ts, _) in ranked {
        if best_sticker_detail_url(&st).is_empty() {
            missing_ids.push(st.id);
        }
        next_ts_map.insert(st.id, ts);
        merged.push(st);
    }

    let next_sig = sticker_sig(&merged, &next_ts_map);
    let changed = next_sig != prev_sig;
    if changed {
        if let Err(err) = db.save_recent_stickers(&merged) {
            tracing::warn!(error = %err, "Failed to save recent_stickers");
        }
        if let Err(err) = db.save_recent_sticker_timestamps(&next_ts_map) {
            tracing::warn!(error = %err, "Failed to save recent_stickers_ts");
        }
        for st in &merged {
            register_sticker_animation_meta(sticker_meta, st);
        }
    }
    if changed || !missing_ids.is_empty() {
        Some((merged, missing_ids))
    } else {
        None
    }
}

pub fn record_local_recent_sticker(
    db: &ZaloDb,
    sticker: &StickerDetail,
    ts_ms: i64,
    sticker_meta: Option<&StickerMetaMap>,
) -> Vec<StickerDetail> {
    if sticker.id <= 0 {
        return Vec::new();
    }
    let _guard = RECENT_STICKERS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut list = db.load_recent_stickers().unwrap_or_default();
    let mut ts_map = db.load_recent_sticker_timestamps().unwrap_or_default();

    let max_existing_ts = list
        .iter()
        .enumerate()
        .map(|(idx, s)| {
            ts_map
                .get(&s.id)
                .copied()
                .unwrap_or_else(|| 1_000_000_i64.saturating_sub(idx as i64))
        })
        .max()
        .unwrap_or(0);
    let effective_ts = ts_ms.max(max_existing_ts.saturating_add(1));

    let mut effective_sticker = sticker.clone();
    if let Ok(cached) = db.get_sticker_cache(&[sticker.id])
        && let Some(row) = cached.into_iter().next()
    {
        let cached_proto = db_sticker_to_proto(row);
        if should_upgrade_sticker_detail(&effective_sticker, &cached_proto) {
            effective_sticker = cached_proto;
        }
    }
    if !best_sticker_detail_url(&effective_sticker).is_empty() {
        let should_cache = db
            .get_sticker_cache(&[effective_sticker.id])
            .ok()
            .and_then(|v| v.into_iter().next())
            .is_none_or(|cur| {
                let cur_proto = db_sticker_to_proto(cur);
                should_upgrade_sticker_detail(&cur_proto, &effective_sticker)
            });
        if should_cache {
            let _ = db.upsert_sticker_cache(&[proto_sticker_to_db(&effective_sticker, ts_ms)]);
        }
    }

    list.retain(|s| s.id != effective_sticker.id);
    list.insert(0, effective_sticker.clone());
    list.truncate(MAX_RECENT_STICKERS);

    let keep_ids: HashSet<i64> = list.iter().map(|s| s.id).collect();
    ts_map.retain(|id, _| keep_ids.contains(id));
    ts_map.insert(effective_sticker.id, effective_ts);

    if let Err(err) = db.save_recent_stickers(&list) {
        tracing::warn!(error = %err, "Failed to save recent_stickers");
    }
    if let Err(err) = db.save_recent_sticker_timestamps(&ts_map) {
        tracing::warn!(error = %err, "Failed to save recent_stickers_ts");
    }
    register_sticker_animation_meta(sticker_meta, &effective_sticker);
    list
}

pub fn apply_resolved_sticker_details(
    db: &ZaloDb,
    details: &[StickerDetail],
    sticker_meta: Option<&StickerMetaMap>,
) -> Option<Vec<StickerDetail>> {
    if details.is_empty() {
        return None;
    }
    let _guard = RECENT_STICKERS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut list = db.load_recent_stickers().unwrap_or_default();
    if list.is_empty() {
        return None;
    }
    let mut updated = false;
    for st in details {
        if st.id <= 0 {
            continue;
        }
        if let Some(entry) = list.iter_mut().find(|item| item.id == st.id)
            && should_upgrade_sticker_detail(entry, st)
        {
            *entry = st.clone();
            register_sticker_animation_meta(sticker_meta, entry);
            updated = true;
        }
    }
    if updated {
        if let Err(err) = db.save_recent_stickers(&list) {
            tracing::warn!(error = %err, "Failed to save updated recent_stickers");
        }
        Some(list)
    } else {
        None
    }
}

pub fn prune_removed_recent_stickers(
    db: &ZaloDb,
    removed_ids: &HashSet<i64>,
) -> Option<Vec<StickerDetail>> {
    if removed_ids.is_empty() {
        return None;
    }
    let _guard = RECENT_STICKERS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut list = db.load_recent_stickers().unwrap_or_default();
    let prev_len = list.len();
    list.retain(|s| !removed_ids.contains(&s.id));
    if list.len() == prev_len {
        return None;
    }
    let mut ts_map = db.load_recent_sticker_timestamps().unwrap_or_default();
    let keep_ids: HashSet<i64> = list.iter().map(|s| s.id).collect();
    ts_map.retain(|id, _| keep_ids.contains(id));
    if let Err(err) = db.save_recent_stickers(&list) {
        tracing::warn!(error = %err, "Failed to save pruned recent_stickers");
    }
    if let Err(err) = db.save_recent_sticker_timestamps(&ts_map) {
        tracing::warn!(error = %err, "Failed to save pruned recent_stickers_ts");
    }
    Some(list)
}

fn emit_recent_and_resolve(
    ctx: &RecentStickerSyncCtx,
    result: Option<(Vec<StickerDetail>, Vec<i64>)>,
) {
    let Some((list, missing_ids)) = result else {
        return;
    };
    let _ = ctx.event_tx.send(AppEvent::RecentStickersLoaded(list));
    if let Some(ref egui_ctx) = ctx.egui_ctx {
        egui_ctx.request_repaint();
    }
    if !missing_ids.is_empty() {
        spawn_resolve_missing_recent_details(ctx.clone(), missing_ids);
    }
}

pub fn sync_recent_stickers_from_messages(ctx: &RecentStickerSyncCtx, msgs: &[DbMessage]) {
    let cands: Vec<RecentStickerCandidate> = msgs
        .iter()
        .filter_map(extract_self_sticker_candidate)
        .collect();
    if cands.is_empty() {
        return;
    }
    let result = merge_recent_sticker_candidates(&ctx.db, &cands, None, ctx.sticker_meta.as_ref());
    emit_recent_and_resolve(ctx, result);
}

pub fn backfill_recent_stickers_from_db(ctx: &RecentStickerSyncCtx) {
    let rows = match ctx
        .db
        .list_recent_self_sticker_messages(RECENT_BACKFILL_MSG_LIMIT)
    {
        Ok(r) => r,
        Err(err) => {
            tracing::warn!(error = %err, "list_recent_self_sticker_messages failed");
            return;
        }
    };
    let cands: Vec<RecentStickerCandidate> = rows
        .into_iter()
        .filter_map(|(content_json, extra_json, ts)| {
            extract_self_sticker_candidate_raw(&content_json, &extra_json, ts)
        })
        .collect();
    if cands.is_empty() {
        return;
    }
    let result = merge_recent_sticker_candidates(&ctx.db, &cands, None, ctx.sticker_meta.as_ref());
    emit_recent_and_resolve(ctx, result);
}

fn spawn_resolve_missing_recent_details(ctx: RecentStickerSyncCtx, missing_ids: Vec<i64>) {
    let to_fetch: Vec<i64> = {
        let mut inflight = INFLIGHT_RECENT_DETAIL_IDS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut batch = Vec::new();
        for id in missing_ids {
            if id > 0 && inflight.insert(id) {
                batch.push(id);
            }
        }
        batch
    };
    if to_fetch.is_empty() {
        return;
    }

    tokio::spawn(async move {
        let _guard = InflightGuard(to_fetch.clone());
        match ctx.client.get_stickers_detail(&to_fetch).await {
            Ok(details) => {
                let now = Utc::now().timestamp_millis();
                let cache_items: Vec<DbStickerCache> = details
                    .iter()
                    .map(|st| proto_sticker_to_db(st, now))
                    .collect();
                if let Err(err) = ctx.db.upsert_sticker_cache(&cache_items) {
                    tracing::warn!(error = %err, "recent sticker_cache upsert failed");
                }
                let mut resolved_ids = HashSet::new();
                for st in &details {
                    resolved_ids.insert(st.id);
                    register_sticker_animation_meta(ctx.sticker_meta.as_ref(), st);
                    let evict = collect_evict_keys(st);
                    if !evict.is_empty() {
                        let _ = ctx.event_tx.send(AppEvent::EvictTextureKeys(evict));
                    }
                    let _ = ctx
                        .event_tx
                        .send(AppEvent::StickerDetailResolved(st.clone()));
                }
                if let Some(updated) = apply_resolved_sticker_details(
                    &ctx.db,
                    &details,
                    ctx.sticker_meta.as_ref(),
                ) {
                    let _ = ctx.event_tx.send(AppEvent::RecentStickersLoaded(updated));
                }
                for id in &to_fetch {
                    if !resolved_ids.contains(id) {
                        let _ = ctx.event_tx.send(AppEvent::StickerDetailFailed(*id));
                    }
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "recent get_stickers_detail failed");
                for id in &to_fetch {
                    let _ = ctx.event_tx.send(AppEvent::StickerDetailFailed(*id));
                }
            }
        }
        if let Some(ref egui_ctx) = ctx.egui_ctx {
            egui_ctx.request_repaint();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use zalo_store::thread_type;

    fn sample_msg(content_json: &str, extra_json: &str, ts: i64, is_self: bool) -> DbMessage {
        DbMessage {
            id: 0,
            msg_id: format!("m_{ts}"),
            cli_msg_id: format!("c_{ts}"),
            thread_id: "u1".to_string(),
            thread_type: thread_type::USER,
            uid_from: "0".to_string(),
            sender_name: "Bạn".to_string(),
            msg_type: "chat.sticker".to_string(),
            content_text: "[Sticker]".to_string(),
            content_json: content_json.to_string(),
            quote: None,
            reactions: Vec::new(),
            ts,
            is_self,
            is_recalled: false,
            is_deleted: false,
            delivery_state: 1,
            raw_cmd: 0,
            raw_st: 0,
            raw_at: 0,
            extra_json: extra_json.to_string(),
            ttl: 0,
            is_starred: false,
        }
    }

    fn temp_db(tag: &str) -> ZaloDb {
        let dir = std::env::temp_dir().join(format!(
            "zalo_rust_recent_stk_{tag}_{}_{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        ZaloDb::open(dir.join("test.db")).unwrap()
    }

    #[test]
    fn extract_candidate_handles_ws_sync2_params_and_exclusions() {
        let ws = sample_msg(r#"{"id":101,"catId":12,"type":7}"#, "", 1000, true);
        let c_ws = extract_self_sticker_candidate(&ws).expect("ws sticker");
        assert_eq!((c_ws.sticker_id, c_ws.cate_id, c_ws.ts_ms), (101, 12, 1000));
        assert!(c_ws.fallback_detail.is_none());

        let sync2 = sample_msg(
            r#"{"id":202,"catId":20,"extInfo":"{}","href":"https://cdn/202.png"}"#,
            "",
            2000,
            true,
        );
        let c_sync2 = extract_self_sticker_candidate(&sync2).expect("sync2 trivial extInfo");
        assert_eq!(c_sync2.sticker_id, 202);
        assert_eq!(
            c_sync2.fallback_detail.unwrap().sticker_url,
            "https://cdn/202.png"
        );

        let nested = sample_msg(
            r#"{"params":"{\"stickerId\":\"303\",\"cateId\":\"30\"}"}"#,
            "",
            3000,
            true,
        );
        assert_eq!(extract_self_sticker_candidate(&nested).unwrap().sticker_id, 303);

        // Exclusions.
        assert!(extract_self_sticker_candidate(&sample_msg(r#"{"id":1,"catId":1}"#, "", 1, false)).is_none());
        let mut del = ws.clone();
        del.is_deleted = true;
        assert!(extract_self_sticker_candidate(&del).is_none());
        let mut rec = ws.clone();
        rec.is_recalled = true;
        assert!(extract_self_sticker_candidate(&rec).is_none());
        assert!(extract_self_sticker_candidate(&sample_msg(r#"{"id":1,"catId":1,"effectId":5}"#, "", 1, true)).is_none());
        assert!(extract_self_sticker_candidate(&sample_msg(r#"{"id":1,"catId":1,"extInfo":"{\"a\":1}"}"#, "", 1, true)).is_none());
        assert!(extract_self_sticker_candidate(&sample_msg(r#"{"id":1,"catId":1,"status":1}"#, "", 1, true)).is_none());
    }

    #[test]
    fn merge_respects_timestamps_cache_hydration_resolve_prune_and_backfill() {
        let db = temp_db("merge");
        db.upsert_sticker_cache(&[DbStickerCache {
            sticker_id: 20,
            cate_id: 2,
            url: "https://cdn/20.png".to_string(),
            sprite_url: "https://cdn/20_sprite.png".to_string(),
            webp_url: String::new(),
            total_frames: 6,
            duration: 120,
            width: 0,
            height: 0,
            updated_at: 1000,
            sticker_type: 7,
        }])
        .unwrap();

        let pc_stk = StickerDetail {
            id: 10,
            cate_id: 1,
            sticker_url: "https://cdn/10.png".to_string(),
            ..Default::default()
        };
        let after_pc = record_local_recent_sticker(&db, &pc_stk, 1000, None);
        assert_eq!(after_pc.iter().map(|s| s.id).collect::<Vec<_>>(), vec![10]);

        // Newer phone sticker (ts=2000) rises above PC (ts=1000); older cloud sticker (ts=500) goes behind.
        let cands = vec![
            RecentStickerCandidate {
                sticker_id: 20,
                cate_id: 2,
                ts_ms: 2000,
                fallback_detail: None,
            },
            RecentStickerCandidate {
                sticker_id: 30,
                cate_id: 3,
                ts_ms: 500,
                fallback_detail: None,
            },
        ];
        let (merged, missing) =
            merge_recent_sticker_candidates(&db, &cands, None, None).expect("merged");
        assert_eq!(merged.iter().map(|s| s.id).collect::<Vec<_>>(), vec![20, 10, 30]);
        assert_eq!(merged[0].total_frames, 6);
        assert_eq!(missing, vec![30]);

        // apply_resolved_sticker_details hydrates #30 in-place without reordering.
        let resolved_30 = StickerDetail {
            id: 30,
            cate_id: 3,
            sticker_url: "https://cdn/30.png".to_string(),
            ..Default::default()
        };
        let updated = apply_resolved_sticker_details(&db, &[resolved_30], None).expect("updated");
        assert_eq!(updated.iter().map(|s| s.id).collect::<Vec<_>>(), vec![20, 10, 30]);
        assert_eq!(updated[2].sticker_url, "https://cdn/30.png");

        // prune_removed_recent_stickers deletes blacklisted ID from list and timestamps.
        let removed = HashSet::from([10i64]);
        let pruned = prune_removed_recent_stickers(&db, &removed).expect("pruned");
        assert_eq!(pruned.iter().map(|s| s.id).collect::<Vec<_>>(), vec![20, 30]);
        assert!(!db.load_recent_sticker_timestamps().unwrap().contains_key(&10));

        // Backfill from SQLite messages picks up self-sent sticker #40.
        let db2 = temp_db("backfill");
        db2.upsert_messages_batch(&[
            sample_msg(r#"{"id":40,"catId":4,"href":"https://cdn/40.png"}"#, "", 4000, true),
            sample_msg(r#"{"id":50,"catId":5,"href":"https://cdn/50.png"}"#, "", 5000, false),
        ])
        .unwrap();
        let rows = db2.list_recent_self_sticker_messages(10).unwrap();
        assert_eq!(rows.len(), 1);
        let c = extract_self_sticker_candidate_raw(&rows[0].0, &rows[0].1, rows[0].2).unwrap();
        assert_eq!(c.sticker_id, 40);
    }
}
