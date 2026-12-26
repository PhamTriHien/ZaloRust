use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use chrono::Utc;
use egui::{
    Align2, Color32, CornerRadius, CursorIcon, Frame, Key, Label, Margin, ScrollArea, Sense,
    Stroke, TextEdit, TextureOptions, Vec2,
    text::{CCursor, CCursorRange},
};
use zalo_proto::models::{
    FullAvatarInfo, MuteDuration, OutgoingMention, OutgoingStyle, TextStyle, ThreadType,
};
use zalo_store::{DbMessage, DbUser, ZaloDb, thread_type};

use crate::platform::{self, ToastAction, TrayEvent, WindowGeometry};
use crate::runtime::RuntimeHandle;
use crate::state::{
    ActiveVoiceRecording, AnimatedFrameRgba, AnimatedImageFrames, AppEvent, AppSettings, AppState,
    AttachmentRenderKind, AuthPhase, CallSignalingAction, ContactsSubTab, ConvFilter,
    DocumentPreviewState, ExcelPasteMode, ExcelPastePromptState, LoginMethod, ModalKind, NavTab,
    QuickMessageEditorState, RightDrawerMediaTab, ScreenshotAnnotation, ScreenshotCropState,
    ScreenshotTool, SettingsTab, SpellCheckState, TextFileEditorState, ThreadKey, UiCommand,
    VideoPlayerState, VoipCallPhase, VoipUiState, WsConnectionStatus, ZCloudMediaFilter,
    apply_account_setting_value, color_image_from_rgba, decode_rgba_image,
    parse_message_attachment,
};
use crate::theme::{self, AccentPreset, ThemeMode};
use crate::ui;

const APP_SETTINGS_KV_KEY: &str = "app_settings";
const RESPONSIVE_DRAWER_THRESHOLD_WIDTH: f32 = 1160.0;
const USER_IDLE_NOTIFICATION_MS: i64 = 180_000;

fn clone_non_empty<T: Clone>(src: &[T]) -> Vec<T> {
    if src.is_empty() {
        Vec::new()
    } else {
        src.to_vec()
    }
}

type DraftSnapshot = (String, Vec<OutgoingStyle>, Vec<OutgoingMention>, i32);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackgroundTrimStage {
    Active,
    FlushTextures,
    WaitGpuAndTrim,
    Sleeping,
}

fn should_poll_gpu_and_trim_in_logic(
    has_popout_threads: bool,
    hidden_to_tray: bool,
    minimized_now: bool,
    stage: BackgroundTrimStage,
) -> bool {
    !has_popout_threads
        && (hidden_to_tray || minimized_now)
        && matches!(
            stage,
            BackgroundTrimStage::FlushTextures | BackgroundTrimStage::WaitGpuAndTrim
        )
}

fn poll_window_visibility_change(
    last_visible: &mut bool,
    last_active: &mut bool,
    win_visible: bool,
    focused: bool,
    pinned_to_bottom: bool,
) -> Option<UiCommand> {
    let win_active = win_visible && focused;
    if win_visible == *last_visible && win_active == *last_active {
        return None;
    }
    *last_visible = win_visible;
    *last_active = win_active;
    Some(UiCommand::WindowVisibilityChanged {
        visible: win_visible,
        focused: win_active,
        pinned_to_bottom,
    })
}

fn is_valid_msg_match_id(id: &str) -> bool {
    !id.is_empty() && id != "0"
}

fn messages_match_id(a: &DbMessage, b: &DbMessage) -> bool {
    (is_valid_msg_match_id(&a.msg_id) && a.msg_id == b.msg_id)
        || (is_valid_msg_match_id(&a.cli_msg_id) && a.cli_msg_id == b.cli_msg_id)
}

fn is_ui_hidden_only(hidden_to_tray: bool, state: &AppState) -> bool {
    (hidden_to_tray || state.background_messages_evicted) && state.popout_threads.is_empty()
}

#[allow(clippy::too_many_arguments)]
fn apply_thread_messages_loaded(
    state: &mut AppState,
    dirty_threads_while_hidden: &mut bool,
    hidden_to_tray: bool,
    thread: ThreadKey,
    messages: Vec<DbMessage>,
    has_more: bool,
    scroll_to_bottom: bool,
    unread_anchor: Option<(String, i64)>,
) {
    let key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
    let is_background_live_refresh =
        !scroll_to_bottom && unread_anchor.is_none() && !messages.is_empty();
    let ui_hidden_only = is_ui_hidden_only(hidden_to_tray, state);
    if ui_hidden_only {
        *dirty_threads_while_hidden = true;
        state.sync_failed_send_ids_for_thread(&messages);
        state.invalidate_thread_attachment_cache(&thread.thread_id);
    } else if state.thread_viewing_history.contains(&thread) && is_background_live_refresh {
        state.sync_failed_send_ids_for_thread(&messages);
        state.invalidate_thread_attachment_cache(&thread.thread_id);
        let mut mark_newer_window = false;
        let mut updated_existing = false;
        if let Some(existing_list) = state.messages_by_thread.get_mut(&key) {
            for existing in existing_list.iter_mut() {
                if let Some(fresh) = messages.iter().find(|m| messages_match_id(m, existing)) {
                    *existing = fresh.clone();
                    updated_existing = true;
                }
            }
            if let Some(last) = existing_list.last() {
                mark_newer_window = messages.iter().any(|m| {
                    !existing_list
                        .iter()
                        .any(|existing| messages_match_id(m, existing))
                        && (m.ts, m.id) > (last.ts, last.id)
                });
            }
        } else {
            state.messages_by_thread.insert(key.clone(), messages);
            state.thread_has_more.insert(key.clone(), has_more);
            updated_existing = true;
        }
        state.thread_awaiting_reload.remove(&thread);
        if updated_existing {
            state.bump_thread_msg_rev(&key);
        }
        if mark_newer_window {
            state.thread_has_newer_window.insert(thread.clone());
        }
    } else {
        let messages_empty = messages.is_empty();
        state.sync_failed_send_ids_for_thread(&messages);
        state.invalidate_thread_attachment_cache(&thread.thread_id);
        state.messages_by_thread.insert(key.clone(), messages);
        state.thread_awaiting_reload.remove(&thread);
        state.bump_thread_msg_rev(&key);
        state.thread_has_more.insert(key.clone(), has_more);
        state.thread_has_newer_window.remove(&thread);
        state.thread_viewing_history.remove(&thread);
        if scroll_to_bottom
            || unread_anchor.is_some()
            || (messages_empty && state.loading_history_thread.as_deref() == Some(key.as_str()))
        {
            state.loading_history_thread = None;
        }
        let has_unread_anchor = unread_anchor.is_some();
        if let Some(anchor) = unread_anchor {
            state.thread_unread_anchor.insert(thread.clone(), anchor);
        } else {
            state.thread_unread_anchor.remove(&thread);
        }
        if scroll_to_bottom && !has_unread_anchor {
            state.request_scroll_to_bottom(&thread);
        }
    }
    if matches!(state.modal, ModalKind::MessageInfo)
        && state.message_info.as_ref().is_some_and(|i| i.thread == thread)
    {
        crate::ui::chat_view::refresh_open_message_info(state, &thread);
    }
}

fn apply_older_thread_messages_loaded(
    state: &mut AppState,
    dirty_threads_while_hidden: &mut bool,
    hidden_to_tray: bool,
    thread: ThreadKey,
    messages: Vec<DbMessage>,
    has_more: bool,
) {
    let key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
    state.sync_failed_send_ids_for_thread(&messages);
    state.invalidate_thread_attachment_cache(&thread.thread_id);
    if is_ui_hidden_only(hidden_to_tray, state) {
        *dirty_threads_while_hidden = true;
        if state.loading_history_thread.as_deref() == Some(key.as_str()) {
            state.loading_history_thread = None;
        }
        return;
    }
    state.messages_by_thread.insert(key.clone(), messages);
    state.thread_awaiting_reload.remove(&thread);
    state.bump_thread_msg_rev(&key);
    state.thread_has_more.insert(key.clone(), has_more);
    if state.loading_history_thread.as_deref() == Some(key.as_str()) {
        state.loading_history_thread = None;
    }
    if matches!(state.modal, ModalKind::MessageInfo)
        && state.message_info.as_ref().is_some_and(|i| i.thread == thread)
    {
        crate::ui::chat_view::refresh_open_message_info(state, &thread);
    }
}

fn apply_invalidate_cached_threads(state: &mut AppState, threads: Vec<ThreadKey>) {
    for tk in threads {
        if state.selected_thread.as_ref() != Some(&tk) && !state.popout_threads.contains(&tk) {
            let key = AppState::thread_map_key(&tk.thread_id, tk.thread_type);
            if state.messages_by_thread.remove(&key).is_some() {
                state.bump_thread_msg_rev(&key);
            }
            state.thread_has_more.remove(&key);
            state.invalidate_thread_attachment_cache(&tk.thread_id);
        }
    }
}

fn apply_incoming_message_arrived(
    state: &mut AppState,
    dirty_threads_while_hidden: &mut bool,
    hidden_to_tray: bool,
    thread: ThreadKey,
    messages: Vec<DbMessage>,
    is_self: bool,
    from_uid: &str,
) {
    let key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
    if !from_uid.is_empty()
        && let Some(tmap) = state.typing_by_thread.get_mut(&key)
    {
        tmap.remove(from_uid);
        if tmap.is_empty() {
            state.typing_by_thread.remove(&key);
        }
    }
    state.sync_failed_send_ids_for_thread(&messages);
    state.invalidate_thread_attachment_cache(&thread.thread_id);
    let ui_hidden_only = is_ui_hidden_only(hidden_to_tray, state);
    if ui_hidden_only {
        *dirty_threads_while_hidden = true;
    }
    let viewing_history = state.thread_viewing_history.contains(&thread);
    let is_open = state.selected_thread.as_ref() == Some(&thread);
    if viewing_history {
        let mut new_non_self = 0i32;
        let mut has_new_unmatched = false;
        if !ui_hidden_only
            && let Some(list) = state.messages_by_thread.get_mut(&key)
        {
            let mut updated_existing = false;
            for msg in messages {
                if let Some(pos) = list
                    .iter()
                    .position(|existing| messages_match_id(existing, &msg))
                {
                    list[pos] = msg;
                    updated_existing = true;
                } else {
                    has_new_unmatched = true;
                    if !msg.is_self && msg.uid_from != "0" {
                        new_non_self += 1;
                    }
                }
            }
            if updated_existing {
                state.bump_thread_msg_rev(&key);
            }
        } else {
            for msg in &messages {
                has_new_unmatched = true;
                if !msg.is_self && msg.uid_from != "0" {
                    new_non_self += 1;
                }
            }
        }
        if has_new_unmatched {
            state.thread_has_newer_window.insert(thread);
        }
        if !is_self && new_non_self > 0 {
            *state.thread_pending_unreads.entry(key).or_insert(0) += new_non_self;
        }
    } else if !ui_hidden_only && (is_open || state.messages_by_thread.contains_key(&key)) {
        let had_messages = !messages.is_empty();
        let list = state.messages_by_thread.entry(key.clone()).or_default();
        let mut new_non_self = 0i32;
        for msg in messages {
            if let Some(pos) = list
                .iter()
                .position(|existing| messages_match_id(existing, &msg))
            {
                list[pos] = msg;
            } else {
                if !msg.is_self && msg.uid_from != "0" {
                    new_non_self += 1;
                }
                list.push(msg);
            }
        }
        list.sort_by(|a, b| a.ts.cmp(&b.ts).then_with(|| a.id.cmp(&b.id)));
        if had_messages {
            state.bump_thread_msg_rev(&key);
        }
        let is_popout_open = state.popout_threads.contains(&thread);
        let main_pinned = is_open && state.thread_pinned_to_bottom.contains(&thread);
        let popout_pinned = is_popout_open && state.popout_pinned_to_bottom.contains(&thread);
        if is_open || is_popout_open {
            if main_pinned || popout_pinned {
                state.request_scroll_to_bottom(&thread);
            } else if !is_self && new_non_self > 0 {
                *state.thread_pending_unreads.entry(key).or_insert(0) += new_non_self;
            }
        } else if !is_self && new_non_self > 0 {
            *state.thread_pending_unreads.entry(key).or_insert(0) += new_non_self;
        }
    } else if !is_self {
        let new_non_self = messages
            .iter()
            .filter(|m| !m.is_self && m.uid_from != "0")
            .count();
        if let Ok(cnt) = i32::try_from(new_non_self)
            && cnt > 0
        {
            *state.thread_pending_unreads.entry(key).or_insert(0) += cnt;
        }
    }
}

fn apply_users_updated(state: &mut AppState, users: Vec<DbUser>) {
    for u in users {
        if let Some(prev) = state.users.get(&u.uid).cloned() {
            if prev.avatar != u.avatar {
                ZaloApp::evict_profile_media_urls(
                    state,
                    &["avt", "scan_avt"],
                    &[&prev.avatar, &u.avatar],
                );
                if !crate::state::avatar_urls_same_photo(&prev.avatar, &u.avatar) {
                    ZaloApp::evict_profile_media_urls(
                        state,
                        &["profile_avt", "msg_hd"],
                        &[&prev.avatar, &u.avatar],
                    );
                    if let Some(old_full) = state.full_avatar_by_uid.remove(&u.uid) {
                        ZaloApp::evict_profile_media_urls(
                            state,
                            &["profile_avt", "msg_hd"],
                            &[&old_full.full_avatar, &old_full.bk_full_avatar],
                        );
                    }
                }
            }
            if prev.cover != u.cover {
                ZaloApp::evict_profile_media_urls(
                    state,
                    &["cov", "msg_hd"],
                    &[&prev.cover, &u.cover],
                );
            }
        }
        if u.biz_pkg_json.trim().is_empty() {
            state.biz_profile_by_uid.remove(&u.uid);
        } else if let Some(biz) = zalo_proto::extract_biz_profile_from_pkg_json(&u.biz_pkg_json) {
            state.biz_profile_by_uid.insert(u.uid.clone(), biz);
        }
        if u.is_friend || u.is_blocked {
            state.friend_req_status_by_uid.remove(&u.uid);
        }
        state.users.insert(u.uid.clone(), u);
    }
}

fn apply_full_avatar_loaded(state: &mut AppState, uid: String, info: FullAvatarInfo) -> bool {
    let prev_avt = state
        .users
        .get(&uid)
        .map(|u| u.avatar.trim().to_string())
        .or_else(|| {
            (uid == state.self_uid)
                .then(|| state.self_user.as_ref().map(|m| m.avatar.trim().to_string()))
                .flatten()
        })
        .unwrap_or_default();
    let best_full = if !info.full_avatar.trim().is_empty() {
        info.full_avatar.trim().to_string()
    } else {
        info.bk_full_avatar.trim().to_string()
    };
    state.full_avatar_by_uid.insert(uid, info);
    if !best_full.is_empty()
        && let ModalKind::ImageLightbox { url, image_key, .. } = &mut state.modal
        && !prev_avt.is_empty()
        && url.trim() != best_full
        && (url.trim() == prev_avt
            || image_key == &format!("avt:{prev_avt}")
            || image_key == &format!("profile_avt:{prev_avt}"))
    {
        *url = best_full;
        return true;
    }
    false
}

fn is_thread_locked_hidden_in_state(state: &AppState, thread: &ThreadKey, now_ms: i64) -> bool {
    !state.is_hidden_unlocked(now_ms)
        && state.conversations.iter().any(|c| {
            c.is_hidden
                && c.thread_id == thread.thread_id
                && c.thread_type == thread.db_type()
        })
}

fn active_thread_to_reload_after_restore(
    state: &AppState,
    dirty_threads_while_hidden: &mut bool,
    now_ms: i64,
) -> Option<ThreadKey> {
    if state.auth_phase != AuthPhase::Authenticated || state.app_lock.locked {
        return None;
    }
    let tk = state.selected_thread.as_ref()?;
    if is_thread_locked_hidden_in_state(state, tk, now_ms) {
        return None;
    }
    let was_dirty = std::mem::take(dirty_threads_while_hidden);
    let key = AppState::thread_map_key(&tk.thread_id, tk.thread_type);
    (was_dirty || !state.messages_by_thread.contains_key(&key)).then(|| tk.clone())
}

pub struct ZaloApp {
    state: AppState,
    runtime: RuntimeHandle,
    event_rx: tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
    hidden_to_tray: bool,
    dirty_threads_while_hidden: bool,
    background_trim_stage: BackgroundTrimStage,
    minimized_since_ms: Option<i64>,
    allow_exit: bool,
    last_title_unread: i32,
    last_taskbar_unread: i32,
    last_jump_list_sig: Option<Vec<(String, i32, String)>>,
    last_jump_list_inputs: Option<(u64, usize, usize, String)>,
    last_tray_status: Option<(u32, bool, bool)>,
    last_saved_geometry: Option<WindowGeometry>,
    last_geometry_check_ms: i64,
    applied_theme: ThemeMode,
    applied_font_scale: f32,
    applied_accent: AccentPreset,
    applied_high_contrast: Option<bool>,
    applied_always_on_top: bool,
    applied_capture_protected: bool,
    applied_backdrop_sig: Option<(bool, bool)>,
    applied_taskbar_progress: Option<(u64, bool)>,
    applied_popout_always_on_top: HashSet<ThreadKey>,
    applied_popout_capture_protected: HashSet<ThreadKey>,
    applied_popout_backdrop_threads: HashSet<ThreadKey>,
    tracked_popout_threads: HashSet<ThreadKey>,
    focused_popout_thread: Option<ThreadKey>,
    prev_focused_popout: Option<ThreadKey>,
    main_draft_thread: Option<ThreadKey>,
    main_draft_seen: Option<DraftSnapshot>,
    main_draft_pending: Option<(ThreadKey, i64)>,
    popout_draft_seen: HashMap<ThreadKey, DraftSnapshot>,
    popout_draft_pending: HashMap<ThreadKey, i64>,
    last_persisted_drafts: HashMap<ThreadKey, DraftSnapshot>,
    last_viewport_width: f32,
    last_window_visible: bool,
    last_window_active: bool,
    last_raw_focused: bool,
    last_user_activity_ms: i64,
    main_window_active: bool,
    last_ping_active_foreground: Option<bool>,
    ping_active_first_sent: bool,
    startup_minimize_pending: bool,
    pending_toast_actions: Vec<ToastAction>,
    app_lock_state_loaded: bool,
    spell_check_pending: Option<(ThreadKey, String, i64)>,
    last_spell_seen: Option<(ThreadKey, String)>,
    incoming_call_received_ms: Option<i64>,
    incoming_call_muted: bool,
    doc_preview_runtime_gen: Option<u64>,
    window_icon: Option<std::sync::Arc<egui::IconData>>,
}

fn load_window_icon() -> Option<std::sync::Arc<egui::IconData>> {
    let img = image::load_from_memory(include_bytes!("../assets/zalo_rust.ico")).ok()?;
    let rgba = img.into_rgba8();
    let (width, height) = rgba.dimensions();
    Some(std::sync::Arc::new(egui::IconData {
        rgba: rgba.into_raw(),
        width,
        height,
    }))
}

fn insert_decoded_animated_frames(
    ctx: &egui::Context,
    state: &mut AppState,
    key: String,
    width: usize,
    height: usize,
    frames: Vec<AnimatedFrameRgba>,
) {
    let mut tex_frames = Vec::with_capacity(frames.len());
    let mut total_duration_ms = 0u64;
    let mut first_handle: Option<egui::TextureHandle> = None;
    for (idx, (rgba, delay_ms)) in frames.into_iter().enumerate() {
        let delay = delay_ms.max(20);
        let color_img = color_image_from_rgba(width, height, &rgba);
        let handle = ctx.load_texture(format!("{key}#f{idx}"), color_img, TextureOptions::LINEAR);
        if idx == 0 {
            first_handle = Some(handle.clone());
        }
        total_duration_ms = total_duration_ms.saturating_add(delay);
        tex_frames.push((handle, delay));
    }
    if let Some(first) = first_handle {
        state.insert_texture(key.clone(), first);
    }
    state.insert_animated_image(
        key.clone(),
        AnimatedImageFrames {
            key,
            frames: tex_frames,
            total_duration_ms: total_duration_ms.max(20),
        },
    );
}

impl ZaloApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> anyhow::Result<Self> {
        platform::load_vietnamese_fonts(&cc.egui_ctx)?;

        let db_path = zalo_store::AccountStore::default_store()
            .and_then(|s| s.resolve_active_db_path())
            .or_else(|_| zalo_store::paths::db_path())?;
        let db = ZaloDb::open(db_path)?;
        if let Ok(removed) = db.cleanup_unresolved_sync2_conversations()
            && removed > 0
        {
            tracing::info!(
                removed,
                "Cleaned unresolved sync2 global-id conversations from DB"
            );
        }
        let initial_geometry = db
            .get_kv(crate::platform::WINDOW_GEOMETRY_KV_KEY)
            .ok()
            .flatten()
            .as_deref()
            .and_then(WindowGeometry::parse_json);

        let mut saved_settings = db
            .get_kv(APP_SETTINGS_KV_KEY)
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<AppSettings>(&raw).ok())
            .unwrap_or_else(|| {
                let theme = match db.get_kv("theme").ok().flatten().as_deref() {
                    Some("dark") => ThemeMode::Dark,
                    Some("glass_light") => ThemeMode::GlassLight,
                    Some("glass_dark") => ThemeMode::GlassDark,
                    Some("system") => ThemeMode::System,
                    _ => ThemeMode::Light,
                };
                AppSettings {
                    theme,
                    ..Default::default()
                }
            });
        saved_settings.auto_start_windows = platform::media_win::is_auto_start_enabled();
        saved_settings.zalo_uri_registered = platform::is_zalo_uri_protocol_registered();

        apply_theme_visuals(&cc.egui_ctx, &saved_settings);
        let applied_theme = saved_settings.theme;
        let applied_font_scale = saved_settings.font_scale;
        let applied_accent = saved_settings.accent_preset;
        let applied_high_contrast = saved_settings.high_contrast_override;
        let applied_always_on_top = saved_settings.always_on_top;
        if applied_always_on_top {
            cc.egui_ctx
                .send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                    egui::WindowLevel::AlwaysOnTop,
                ));
        }
        let start_minimized = saved_settings.start_minimized;
        let initial_hidden_to_tray = start_minimized && saved_settings.close_to_tray;
        if start_minimized && !saved_settings.close_to_tray {
            cc.egui_ctx
                .send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }

        let (runtime, event_rx) = RuntimeHandle::spawn(cc.egui_ctx.clone(), db)?;
        Ok(Self {
            state: AppState::from_settings(saved_settings),
            runtime,
            event_rx,
            hidden_to_tray: initial_hidden_to_tray,
            dirty_threads_while_hidden: false,
            background_trim_stage: if initial_hidden_to_tray {
                BackgroundTrimStage::FlushTextures
            } else {
                BackgroundTrimStage::Active
            },
            minimized_since_ms: None,
            allow_exit: false,
            last_title_unread: 0,
            last_taskbar_unread: 0,
            last_jump_list_sig: None,
            last_jump_list_inputs: None,
            last_tray_status: None,
            last_saved_geometry: initial_geometry,
            last_geometry_check_ms: 0,
            applied_theme,
            applied_font_scale,
            applied_accent,
            applied_high_contrast,
            applied_always_on_top,
            applied_capture_protected: false,
            applied_backdrop_sig: None,
            applied_taskbar_progress: None,
            applied_popout_always_on_top: HashSet::new(),
            applied_popout_capture_protected: HashSet::new(),
            applied_popout_backdrop_threads: HashSet::new(),
            tracked_popout_threads: HashSet::new(),
            focused_popout_thread: None,
            prev_focused_popout: None,
            main_draft_thread: None,
            main_draft_seen: None,
            main_draft_pending: None,
            popout_draft_seen: HashMap::new(),
            popout_draft_pending: HashMap::new(),
            last_persisted_drafts: HashMap::new(),
            last_viewport_width: 1240.0,
            last_window_visible: !start_minimized,
            last_window_active: !start_minimized,
            last_raw_focused: false,
            last_user_activity_ms: Utc::now().timestamp_millis(),
            main_window_active: false,
            last_ping_active_foreground: None,
            ping_active_first_sent: false,
            startup_minimize_pending: start_minimized,
            pending_toast_actions: Vec::new(),
            app_lock_state_loaded: false,
            spell_check_pending: None,
            last_spell_seen: None,
            incoming_call_received_ms: None,
            incoming_call_muted: false,
            doc_preview_runtime_gen: None,
            window_icon: load_window_icon(),
        })
    }

    fn apply_theme_if_changed(&mut self, ctx: &egui::Context) {
        let target_theme = self.state.settings.theme;
        let target_scale = self.state.settings.font_scale;
        let target_accent = self.state.settings.accent_preset;
        let target_hc = self.state.settings.high_contrast_override;
        if self.applied_theme != target_theme
            || (self.applied_font_scale - target_scale).abs() > 0.001
            || self.applied_accent != target_accent
            || self.applied_high_contrast != target_hc
        {
            apply_theme_visuals(ctx, &self.state.settings);
            self.applied_theme = target_theme;
            self.applied_font_scale = target_scale;
            self.applied_accent = target_accent;
            self.applied_high_contrast = target_hc;
        }
    }

    fn is_glass_active(&self) -> bool {
        theme::is_glass_theme(self.state.theme)
            && !self
                .state
                .settings
                .high_contrast_override
                .unwrap_or_else(theme::cached_os_high_contrast)
    }

    fn sync_window_glass_backdrop(&mut self) {
        let dark_mode = theme::resolve_dark_mode(self.state.theme);
        let glass_active = self.is_glass_active();
        let sig = (dark_mode, glass_active);
        if self.applied_backdrop_sig != Some(sig)
            && platform::apply_window_glass_backdrop(dark_mode, glass_active) > 0
        {
            self.applied_backdrop_sig = Some(sig);
        }
    }

    fn sync_ping_active(&mut self, is_foreground: bool) {
        if self.state.auth_phase != AuthPhase::Authenticated {
            return;
        }
        if self.last_ping_active_foreground == Some(is_foreground) {
            return;
        }
        self.last_ping_active_foreground = Some(is_foreground);
        let status = if is_foreground {
            if !self.ping_active_first_sent {
                self.ping_active_first_sent = true;
                2
            } else {
                1
            }
        } else {
            3
        };
        self.runtime.send(UiCommand::SendPingActive(status));
    }

    fn ensure_zalo_emoji_atlas_requested(&mut self) {
        let sheet_key = crate::ui::zalo_emoji_data::ZALO_EMOJI_SHEET_KEY;
        if self.state.zalo_emoji_atlas.is_none()
            && !self.state.zalo_emoji_atlas_requested
            && !self.state.pending_image_requests.contains(sheet_key)
            && !self
                .state
                .is_image_failed(sheet_key, Utc::now().timestamp_millis())
        {
            self.state.zalo_emoji_atlas_requested = true;
            self.state
                .pending_image_requests
                .insert(sheet_key.to_string());
            self.runtime.send(UiCommand::LoadImage {
                key: sheet_key.to_string(),
                url: crate::ui::zalo_emoji_data::ZALO_EMOJI_SHEET_URL.to_string(),
            });
        }
    }

    fn save_current_geometry(&mut self, ctx: &egui::Context) {
        let (inner_rect, outer_rect, minimized, maximized) = ctx.input(|i| {
            (
                i.viewport().inner_rect,
                i.viewport().outer_rect,
                i.viewport().minimized.unwrap_or(false),
                i.viewport().maximized.unwrap_or(false),
            )
        });
        if minimized || self.hidden_to_tray {
            return;
        }
        let geom = if maximized {
            let base = self.last_saved_geometry.unwrap_or_default();
            WindowGeometry {
                width: base.width,
                height: base.height,
                x: base.x,
                y: base.y,
                maximized: true,
            }
            .sanitized_for_monitors()
        } else {
            let Some(inner) = inner_rect else {
                return;
            };
            WindowGeometry {
                width: inner.width(),
                height: inner.height(),
                x: outer_rect.map(|r| r.min.x),
                y: outer_rect.map(|r| r.min.y),
                maximized: false,
            }
            .sanitized_for_monitors()
        };
        if self.last_saved_geometry.as_ref() != Some(&geom) {
            self.last_saved_geometry = Some(geom);
            self.runtime.send(UiCommand::SaveWindowGeometry(geom));
        }
    }

    fn evict_texture_key(state: &mut AppState, key: &str) {
        if key.is_empty() {
            return;
        }
        state.remove_texture_entry(key);
        state.animated_images.remove(key);
        state.animated_image_lru.remove(key);
        state.animated_image_last_frame.remove(key);
        state.pending_image_requests.remove(key);
        state.failed_image_timestamps.remove(key);
    }

    fn evict_profile_media_urls(state: &mut AppState, prefixes: &[&str], urls: &[&str]) {
        for &url in urls {
            let clean = url.trim();
            if clean.is_empty() {
                continue;
            }
            for &prefix in prefixes {
                Self::evict_texture_key(state, &format!("{prefix}:{clean}"));
            }
        }
    }

    fn apply_self_profile_updated(&mut self, db_user: DbUser) {
        let prev_avatar = self
            .state
            .self_user
            .as_ref()
            .map(|m| m.avatar.clone())
            .or_else(|| self.state.users.get(&db_user.uid).map(|u| u.avatar.clone()))
            .unwrap_or_default();
        let prev_cover = self
            .state
            .self_user
            .as_ref()
            .map(|m| m.cover.clone())
            .or_else(|| self.state.users.get(&db_user.uid).map(|u| u.cover.clone()))
            .unwrap_or_default();

        let mut next_me = self.state.self_user.take().unwrap_or_default();
        next_me.user_id = db_user.uid.clone();
        next_me.username = db_user.username.clone();
        next_me.display_name = db_user.display_name.clone();
        next_me.zalo_name = db_user.zalo_name.clone();
        next_me.avatar = db_user.avatar.clone();
        next_me.bgavatar = db_user.bgavatar.clone();
        next_me.cover = db_user.cover.clone();
        next_me.status = db_user.status.clone();
        next_me.gender = db_user.gender;
        next_me.dob = db_user.dob;
        next_me.sdob = db_user.sdob.clone();
        next_me.phone_number = db_user.phone.clone();
        next_me.user_mode = db_user.user_mode;
        next_me.account_status = db_user.account_status;
        next_me.is_active_pc = i32::from(db_user.is_active_pc);
        next_me.is_active_web = i32::from(db_user.is_active_web);
        next_me.oa_info = (!db_user.oa_info_json.trim().is_empty())
            .then(|| serde_json::from_str(&db_user.oa_info_json).ok())
            .flatten();
        next_me.biz_pkg = (!db_user.biz_pkg_json.trim().is_empty())
            .then(|| serde_json::from_str(&db_user.biz_pkg_json).ok())
            .flatten();
        next_me.user_type = db_user.account_type;
        self.state.self_user = Some(next_me);

        if prev_avatar != db_user.avatar {
            Self::evict_profile_media_urls(
                &mut self.state,
                &["avt", "scan_avt", "msg_hd"],
                &[&prev_avatar, &db_user.avatar],
            );
            self.state.full_avatar_by_uid.remove(&db_user.uid);
        }
        if prev_cover != db_user.cover {
            Self::evict_profile_media_urls(
                &mut self.state,
                &["cov", "msg_hd"],
                &[&prev_cover, &db_user.cover],
            );
        }
        if db_user.biz_pkg_json.trim().is_empty() {
            self.state.biz_profile_by_uid.remove(&db_user.uid);
        } else if let Some(biz) = zalo_proto::extract_biz_profile_from_pkg_json(&db_user.biz_pkg_json) {
            self.state
                .biz_profile_by_uid
                .insert(db_user.uid.clone(), biz);
        }
        if !matches!(self.state.modal, ModalKind::EditSelfProfile { .. }) {
            for m in &mut self.state.profile_return_stack {
                if let ModalKind::EditSelfProfile { avatar_path, .. } = m {
                    *avatar_path = None;
                }
            }
        }
        self.state.profile_fetched_uids.insert(db_user.uid.clone());
        self.state.profile_fetch_errors.remove(&db_user.uid);

        if !db_user.avatar.is_empty() {
            let mut conv_updated = false;
            for conv in &mut self.state.conversations {
                if (conv.is_cloud
                    || (!self.state.send2me_id.is_empty()
                        && conv.thread_id == self.state.send2me_id
                        && conv.thread_type == thread_type::USER))
                    && conv.avatar != db_user.avatar
                {
                    conv.avatar = db_user.avatar.clone();
                    conv_updated = true;
                }
            }
            if conv_updated {
                self.state.bump_conversations_rev();
            }
        }
        self.state.users.insert(db_user.uid.clone(), db_user);
    }

    fn sync_popout_focus(&mut self) {
        if self.focused_popout_thread != self.prev_focused_popout {
            self.prev_focused_popout = self.focused_popout_thread.clone();
            self.runtime
                .send(UiCommand::SetPopoutFocus(self.focused_popout_thread.clone()));
        }
    }

    fn close_popout_thread_clean(&mut self, ctx: &egui::Context, thread: &ThreadKey) {
        self.close_popout_thread_clean_impl(ctx, thread, true);
    }

    fn close_popout_thread_clean_impl(
        &mut self,
        ctx: &egui::Context,
        thread: &ThreadKey,
        flush_draft: bool,
    ) {
        if flush_draft {
            self.flush_popout_draft_now(thread);
        } else {
            self.popout_draft_seen.remove(thread);
            self.popout_draft_pending.remove(thread);
        }
        self.applied_popout_always_on_top.remove(thread);
        self.applied_popout_capture_protected.remove(thread);
        self.applied_popout_backdrop_threads.remove(thread);
        self.state.popout_search_open.remove(thread);
        self.state.popout_pinned_to_bottom.remove(thread);
        if self.focused_popout_thread.as_ref() == Some(thread) {
            self.focused_popout_thread = None;
        }
        self.state.close_popout_thread(thread);
        self.tracked_popout_threads.remove(thread);
        let map_key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
        let viewport_id = egui::ViewportId::from_hash_of(("popout_thread", &map_key));
        if self.state.active_picker_viewport == Some(viewport_id) {
            self.state.active_picker_viewport = None;
            self.state.emoji_picker_open = false;
            self.state.sticker_picker.open = false;
            self.state.emoji_reaction_picker_open = false;
            self.state.emoji_picker_reaction_target = None;
        }
        ctx.send_viewport_cmd_to(viewport_id, egui::ViewportCommand::Close);
        self.runtime.send(UiCommand::ClosePopoutThread(thread.clone()));
    }

    fn close_all_popout_threads(&mut self, ctx: &egui::Context) {
        self.close_all_popout_threads_impl(ctx, true);
    }

    fn close_all_popout_threads_impl(&mut self, ctx: &egui::Context, flush_drafts: bool) {
        let mut threads = self.state.popout_threads.clone();
        for t in &self.tracked_popout_threads {
            if !threads.contains(t) {
                threads.push(t.clone());
            }
        }
        let had_threads = !threads.is_empty();
        for thread in &threads {
            self.close_popout_thread_clean_impl(ctx, thread, flush_drafts);
        }
        self.applied_popout_always_on_top.clear();
        self.applied_popout_capture_protected.clear();
        self.applied_popout_backdrop_threads.clear();
        self.popout_draft_seen.clear();
        self.popout_draft_pending.clear();
        let had_focus = self.focused_popout_thread.take().is_some()
            || self.prev_focused_popout.take().is_some();
        if had_focus || had_threads {
            self.runtime.send(UiCommand::SetPopoutFocus(None));
        }
    }

    fn is_thread_locked_hidden(&self, thread: &ThreadKey, now_ms: i64) -> bool {
        is_thread_locked_hidden_in_state(&self.state, thread, now_ms)
    }

    fn close_content_modals_on_hidden_lock(&mut self, ctx: &egui::Context) {
        if matches!(
            self.state.modal,
            ModalKind::VideoPlayer
                | ModalKind::DocumentPreview { .. }
                | ModalKind::ImageLightbox { .. }
                | ModalKind::MediaGallery { .. }
                | ModalKind::CreateBoardItem { .. }
                | ModalKind::WebcamCapture { .. }
                | ModalKind::QrScanner
                | ModalKind::ScreenshotCrop
                | ModalKind::OcrResult
                | ModalKind::TextFileEditor
                | ModalKind::PendingImageEdit { .. }
                | ModalKind::MessageInfo
        ) {
            self.close_active_modal(ctx);
        } else if self.state.video_player.is_some() {
            self.runtime.send(UiCommand::CloseVideoPlayer);
            self.state.video_player = None;
        }
    }

    fn cleanup_on_app_lock(&mut self, ctx: &egui::Context) {
        if !matches!(self.state.modal, ModalKind::None) {
            self.close_active_modal(ctx);
        }
        if self.state.video_player.is_some() {
            self.runtime.send(UiCommand::CloseVideoPlayer);
            self.state.video_player = None;
        }
        if self.state.mic_test_active {
            self.state.mic_test_active = false;
            self.state.mic_test_level = 0.0;
            self.runtime.send(UiCommand::StopMicTest);
        }
        if self.state.qr_webcam_scanning {
            self.state.qr_webcam_scanning = false;
            self.runtime.send(UiCommand::StopQrWebcamScan);
        }
        if self.state.webcam_state.active || self.state.webcam_state.recording {
            self.state.webcam_state.active = false;
            self.state.webcam_state.recording = false;
            self.state.webcam_preview_texture = None;
            self.runtime.send(UiCommand::StopWebcamSession);
        }
        self.runtime.send(UiCommand::StopVoicePlayback);
        self.flush_main_draft_now();
        self.close_all_popout_threads(ctx);
        self.state.hidden_unlocked_until_ms = 0;
        self.enforce_hidden_lock_state(ctx, Utc::now().timestamp_millis());
    }

    fn enforce_hidden_lock_state(&mut self, ctx: &egui::Context, now_ms: i64) {
        if self.state.is_hidden_unlocked(now_ms) {
            return;
        }
        if self.state.conv_filter == ConvFilter::Hidden {
            self.state.conv_filter = ConvFilter::Priority;
        }
        let hidden_raw_keys: Vec<(String, i32)> = self
            .state
            .conversations
            .iter()
            .filter(|c| c.is_hidden)
            .map(|c| (c.thread_id.clone(), c.thread_type))
            .collect();
        if let Some(sel) = &self.state.selected_thread
            && hidden_raw_keys
                .iter()
                .any(|(tid, tt)| tid == &sel.thread_id && *tt == sel.db_type())
        {
            self.state.selected_thread = None;
            self.state.clear_transient_chat_state();
            self.state.in_chat_search_query.clear();
            self.state.in_chat_search_results.clear();
        }
        if let Some(prev) = &self.state.previous_messages_thread
            && hidden_raw_keys
                .iter()
                .any(|(tid, tt)| tid == &prev.thread_id && *tt == prev.db_type())
        {
            self.state.previous_messages_thread = None;
        }
        if let Some(drop_t) = &self.state.drop_target_thread
            && hidden_raw_keys
                .iter()
                .any(|(tid, tt)| tid == &drop_t.thread_id && *tt == drop_t.db_type())
        {
            self.state.drop_target_thread = None;
        }
        let hidden_popouts: Vec<ThreadKey> = self
            .state
            .popout_threads
            .iter()
            .filter(|t| {
                hidden_raw_keys
                    .iter()
                    .any(|(tid, tt)| tid == &t.thread_id && *tt == t.db_type())
            })
            .cloned()
            .collect();
        for thread in hidden_popouts {
            self.close_popout_thread_clean(ctx, &thread);
        }
        if !hidden_raw_keys.is_empty() {
            let mut hidden_map_keys = HashSet::with_capacity(hidden_raw_keys.len());
            let mut hidden_thread_keys = Vec::with_capacity(hidden_raw_keys.len());
            for (tid, tt) in &hidden_raw_keys {
                let tk = ThreadKey::from_db(tid, *tt);
                hidden_map_keys.insert(AppState::thread_map_key(&tk.thread_id, tk.thread_type));
                hidden_thread_keys.push(tk);
            }
            if let Some(vp) = &self.state.video_player {
                let vp_from_hidden = hidden_map_keys.iter().any(|mk| {
                    self.state.messages_by_thread.get(mk).is_some_and(|msgs| {
                        msgs.iter().any(|m| {
                            (!vp.msg_id.is_empty()
                                && (m.msg_id == vp.msg_id || m.cli_msg_id == vp.msg_id))
                                || (!vp.url.is_empty()
                                    && (m.content_json.contains(&vp.url)
                                        || m.content_text.contains(&vp.url)))
                        })
                    }) || self.state.media_store_by_thread.get(mk).is_some_and(|items| {
                        items.iter().any(|it| {
                            (!vp.msg_id.is_empty() && it.item_id == vp.msg_id)
                                || (!vp.url.is_empty() && it.url == vp.url)
                        })
                    })
                });
                if vp_from_hidden {
                    if matches!(self.state.modal, ModalKind::VideoPlayer) {
                        self.close_active_modal(ctx);
                    } else {
                        self.runtime.send(UiCommand::CloseVideoPlayer);
                        self.state.video_player = None;
                    }
                }
            }
            let modal_from_hidden = match &self.state.modal {
                ModalKind::DocumentPreview { .. } => self
                    .state
                    .doc_preview_state
                    .opened_from_thread
                    .as_ref()
                    .is_some_and(|t| hidden_thread_keys.contains(t)),
                ModalKind::ImageLightbox { thread, .. } => thread
                    .as_ref()
                    .is_some_and(|t| hidden_thread_keys.contains(t)),
                ModalKind::MediaGallery { thread, .. }
                | ModalKind::CreateBoardItem { thread, .. }
                | ModalKind::CreateTodoFromMessage { thread, .. }
                | ModalKind::ReactionDetails { thread, .. }
                | ModalKind::PendingImageEdit { thread, .. } => hidden_thread_keys.contains(thread),
                ModalKind::CreatePoll { group_id, .. }
                | ModalKind::GroupManagement { group_id, .. }
                | ModalKind::AddGroupMembers { group_id, .. }
                | ModalKind::RenameGroup { group_id, .. }
                | ModalKind::PollVoters { group_id, .. } => hidden_thread_keys
                    .iter()
                    .any(|t| t.thread_id == *group_id && t.db_type() == thread_type::GROUP),
                ModalKind::WebcamCapture { target_thread } => target_thread
                    .as_ref()
                    .is_some_and(|t| hidden_thread_keys.contains(t)),
                _ => false,
            };
            if modal_from_hidden {
                self.close_active_modal(ctx);
            }
            for mk in &hidden_map_keys {
                if self.state.messages_by_thread.remove(mk).is_some() {
                    self.state.bump_thread_msg_rev(mk);
                }
                self.state.media_store_by_thread.remove(mk);
                self.state.voice_items_by_thread.remove(mk);
                self.state.thread_has_more.remove(mk);
                self.state.thread_pending_unreads.remove(mk);
                self.state.pinned_topics_by_thread.remove(mk);
                self.state.board_items_by_thread.remove(mk);
                self.state.reminders_by_thread.remove(mk);
            }
            for tk in &hidden_thread_keys {
                self.state.thread_unread_anchor.remove(tk);
                self.state.thread_viewing_history.remove(tk);
                self.state.thread_has_newer_window.remove(tk);
                self.state.thread_scroll_offsets.remove(tk);
            }
            self.state.global_search_messages.retain(|m| {
                !hidden_raw_keys
                    .iter()
                    .any(|(tid, tt)| tid == &m.thread_id && *tt == m.thread_type)
            });
            self.state.global_search_files.retain(|it| {
                !hidden_raw_keys
                    .iter()
                    .any(|(tid, tt)| tid == &it.thread_id && *tt == it.thread_type)
            });
            self.state.global_search_links.retain(|it| {
                !hidden_raw_keys
                    .iter()
                    .any(|(tid, tt)| tid == &it.thread_id && *tt == it.thread_type)
            });
            let mut removed_zcloud_noise_ids = HashSet::new();
            self.state.zcloud.items.retain(|it| {
                let is_hidden = hidden_raw_keys
                    .iter()
                    .any(|(tid, tt)| tid == &it.thread_id && *tt == it.thread_type);
                if is_hidden && !it.noise_id.is_empty() {
                    removed_zcloud_noise_ids.insert(it.noise_id.clone());
                }
                !is_hidden
            });
            if !removed_zcloud_noise_ids.is_empty() {
                self.state
                    .zcloud
                    .selected_noise_ids
                    .retain(|id| !removed_zcloud_noise_ids.contains(id));
            }
            self.state.starred_messages.retain(|m| {
                !hidden_raw_keys
                    .iter()
                    .any(|(tid, tt)| tid == &m.thread_id && *tt == m.thread_type)
            });
            self.state.important_messages.retain(|m| {
                !hidden_raw_keys
                    .iter()
                    .any(|(tid, tt)| tid == &m.thread_id && *tt == m.thread_type)
            });
        }
        self.sync_popout_focus();
    }

    fn reset_session_for_relogin(&mut self, ctx: &egui::Context) {
        self.close_active_modal(ctx);
        self.close_all_popout_threads_impl(ctx, false);
        self.main_draft_thread = None;
        self.main_draft_seen = None;
        self.main_draft_pending = None;
        self.last_persisted_drafts.clear();
        self.main_window_active = false;
        self.last_raw_focused = false;
        self.last_user_activity_ms = Utc::now().timestamp_millis();
        self.dirty_threads_while_hidden = false;
        self.last_ping_active_foreground = None;
        self.ping_active_first_sent = false;
        self.state.reset_for_logout();
        self.state.bump_conversations_rev();
        self.state.app_lock.locked = false;
        self.state.app_lock.unlock_input.clear();
        self.state.app_lock.unlock_error = None;
        self.pending_toast_actions.clear();
        self.spell_check_pending = None;
        self.last_spell_seen = None;
        self.incoming_call_received_ms = None;
        self.incoming_call_muted = false;
        self.doc_preview_runtime_gen = None;
        self.state.qr_texture = None;
        self.state.password_login.captcha_texture = None;
    }

    fn close_active_modal(&mut self, ctx: &egui::Context) {
        if matches!(self.state.modal, ModalKind::None) {
            return;
        }
        match &self.state.modal {
            ModalKind::ScreenshotCrop => {
                self.state.screenshot_crop = None;
            }
            ModalKind::VideoPlayer => {
                if self.state.video_player.is_some() {
                    self.runtime.send(UiCommand::CloseVideoPlayer);
                    self.state.video_player = None;
                }
            }
            ModalKind::WebcamCapture { .. } => {
                if self.state.webcam_state.active
                    || self.state.webcam_state.recording
                    || self.state.webcam_preview_texture.is_some()
                {
                    self.runtime.send(UiCommand::StopWebcamSession);
                    self.state.webcam_state.active = false;
                    self.state.webcam_state.recording = false;
                    self.state.webcam_preview_texture = None;
                }
            }
            ModalKind::DocumentPreview { .. } => {
                self.state.doc_preview_meta = Default::default();
                self.doc_preview_runtime_gen = None;
            }
            ModalKind::ImageLightbox { .. } => {
                self.state.evict_textures_with_prefix("msg_hd:");
            }
            ModalKind::OcrResult => {
                self.state.ocr_state.loading = false;
            }
            ModalKind::QrScanner => {
                if self.state.qr_webcam_scanning {
                    self.state.qr_webcam_scanning = false;
                    self.runtime.send(UiCommand::StopQrWebcamScan);
                }
            }
            ModalKind::Settings { .. } => {
                if self.state.mic_test_active {
                    self.state.mic_test_active = false;
                    self.state.mic_test_level = 0.0;
                    self.runtime.send(UiCommand::StopMicTest);
                }
            }
            ModalKind::PendingImageEdit { attachment_id, .. } => {
                let att_id = *attachment_id;
                ctx.data_mut(|d| {
                    d.remove::<Option<ScreenshotAnnotation>>(egui::Id::unique((
                        "pending_img_edit_ann",
                        att_id,
                    )));
                });
            }
            _ => {}
        }
        ctx.data_mut(|d| {
            d.remove::<egui::Rect>(egui::Id::unique("screenshot_crop_uv_rect"));
            d.remove::<Option<egui::Pos2>>(egui::Id::unique("screenshot_crop_drag_anchor"));
            d.remove::<(usize, i32)>(egui::Id::unique("doc_preview_last_scaled_req"));
            d.remove::<HashSet<(usize, i32)>>(egui::Id::unique("doc_preview_requested_pages"));
            d.remove::<bool>(egui::Id::unique("video_player_modal_open"));
            d.remove::<bool>(egui::Id::unique("webcam_session_requested"));
            d.remove::<String>(egui::Id::unique("bank_transfer_bank_search"));
            d.remove::<String>(egui::Id::unique("my_docs_ui_filter"));
        });
        self.state.modal = ModalKind::None;
        self.state.reset_transient_modal_state();
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.event_rx.try_recv() {
            match ev {
                AppEvent::AuthPhaseChanged(phase) => {
                    if let AuthPhase::QrScanned { avatar_url, .. } = &phase
                        && !avatar_url.is_empty()
                    {
                        let key = format!("scan_avt:{avatar_url}");
                        let _ = ui::avatar::ensure_image_texture(
                            &mut self.state,
                            &self.runtime,
                            &key,
                            avatar_url,
                        );
                    }
                    let became_authenticated = phase == AuthPhase::Authenticated;
                    if became_authenticated {
                        self.state.password_login.clear_sensitive();
                        self.state.login_proxy_open = false;
                        self.state.qr_texture = None;
                        self.state.password_login.captcha_texture = None;
                    }
                    self.state.auth_phase = phase;
                    if became_authenticated
                        && !self.state.app_lock.locked
                        && !(self.hidden_to_tray && self.state.popout_threads.is_empty())
                    {
                        self.ensure_zalo_emoji_atlas_requested();
                    }
                }
                AppEvent::QrImageReady {
                    png_bytes,
                    code,
                    timeout_secs,
                } => {
                    if let Some((w, h, rgba)) = decode_rgba_image(&png_bytes, 600) {
                        let color_img = color_image_from_rgba(w, h, &rgba);
                        let handle =
                            ctx.load_texture("zalo_qr_code", color_img, TextureOptions::NEAREST);
                        self.state.qr_texture = Some(handle);
                    }
                    self.state.auth_phase = AuthPhase::QrReady {
                        code,
                        generated_at_ms: Utc::now().timestamp_millis(),
                        timeout_secs,
                    };
                }
                AppEvent::SettingsLoaded(mut settings) => {
                    settings.zalo_uri_registered = platform::is_zalo_uri_protocol_registered();
                    self.state.theme = settings.theme;
                    if !self.state.login_proxy_open {
                        self.state.login_proxy_input = settings.proxy_url.clone();
                    }
                    self.state.settings = settings;
                    self.apply_theme_if_changed(ctx);
                    self.sync_window_glass_backdrop();
                }
                AppEvent::SessionApiTypeChanged(api_type) => {
                    self.state.active_api_type = api_type;
                }
                AppEvent::SessionHydrated {
                    self_uid,
                    self_user,
                    send2me_id,
                    conversations,
                    users,
                    groups,
                } => {
                    self.state.self_uid = self_uid;
                    self.state.self_user = self_user;
                    self.state.send2me_id = send2me_id;
                    self.state.conversations = conversations;
                    self.state.bump_conversations_rev();
                    for u in users {
                        self.state.users.insert(u.uid.clone(), u);
                    }
                    for g in groups {
                        self.state.groups.insert(g.group_id.clone(), g);
                    }
                    let now_ms = Utc::now().timestamp_millis();
                    if !self.state.is_hidden_unlocked(now_ms) {
                        self.enforce_hidden_lock_state(ctx, now_ms);
                    }
                }
                AppEvent::SyncUpdated {
                    self_user,
                    conversations,
                    users,
                    groups,
                    sent_requests,
                } => {
                    if self_user.is_some() {
                        self.state.self_user = self_user;
                    }
                    self.state.conversations = conversations;
                    self.state.bump_conversations_rev();
                    for u in users {
                        self.state.users.insert(u.uid.clone(), u);
                    }
                    for g in groups {
                        self.state.groups.insert(g.group_id.clone(), g);
                    }
                    self.state.sent_requests = sent_requests;
                    let now_ms = Utc::now().timestamp_millis();
                    if !self.state.is_hidden_unlocked(now_ms) {
                        self.enforce_hidden_lock_state(ctx, now_ms);
                    }
                }
                AppEvent::FriendOnlinesUpdated(items) => {
                    let now_ms = Utc::now().timestamp_millis();
                    let polled: HashSet<String> = items
                        .into_iter()
                        .filter(|i| {
                            !i.status.eq_ignore_ascii_case("offline") && !i.user_id.is_empty()
                        })
                        .map(|i| i.user_id)
                        .collect();
                    let prev_poll = &self.state.friend_online_uids_from_poll;
                    let user_online_status = &self.state.user_online_status;
                    self.state.online_uids.retain(|uid| {
                        polled.contains(uid)
                            || (!prev_poll.contains(uid)
                                && user_online_status
                                    .get(uid)
                                    .copied()
                                    .map(crate::state::normalize_epoch_ms)
                                    .is_some_and(|ts| {
                                        ts > 0
                                            && now_ms.saturating_sub(ts)
                                                <= crate::state::ONLINE_STATUS_WINDOW_MS
                                    }))
                    });
                    self.state.online_uids.extend(polled.iter().cloned());
                    for uid in &polled {
                        self.state.user_online_status.insert(uid.clone(), now_ms);
                    }
                    self.state.friend_online_uids_from_poll = polled;
                }
                AppEvent::LastOnlineUpdated {
                    uid,
                    show_online_status,
                    last_online_ms,
                } => {
                    let ts_ms = crate::state::normalize_epoch_ms(last_online_ms);
                    let now_ms = Utc::now().timestamp_millis();
                    self.state
                        .last_online_by_uid
                        .insert(uid.clone(), (show_online_status, ts_ms));
                    if ts_ms > 0 {
                        self.state.user_online_status.insert(uid.clone(), ts_ms);
                        if show_online_status
                            && now_ms.saturating_sub(ts_ms)
                                <= crate::state::ONLINE_STATUS_WINDOW_MS
                        {
                            self.state.online_uids.insert(uid);
                        } else if !self.state.friend_online_uids_from_poll.contains(&uid) {
                            self.state.online_uids.remove(&uid);
                        }
                    } else if !show_online_status
                        && !self.state.friend_online_uids_from_poll.contains(&uid)
                    {
                        self.state.online_uids.remove(&uid);
                    }
                }
                AppEvent::ThreadMemberReceiptsUpdated { thread, receipts } => {
                    let map = self
                        .state
                        .thread_member_receipts
                        .entry(thread.clone())
                        .or_default();
                    for (uid, seen_mid, deliver_mid) in receipts {
                        if uid.trim().is_empty() {
                            continue;
                        }
                        let entry = map.entry(uid).or_insert((0, 0));
                        entry.0 = entry.0.max(seen_mid);
                        entry.1 = entry.1.max(deliver_mid);
                    }
                    if matches!(self.state.modal, ModalKind::MessageInfo)
                        && self.state.message_info.as_ref().is_some_and(|i| i.thread == thread)
                    {
                        crate::ui::chat_view::refresh_open_message_info(&mut self.state, &thread);
                    }
                    ctx.request_repaint();
                }
                AppEvent::WsStatusChanged(status) => {
                    self.state.ws_status = status;
                }
                AppEvent::ThreadMessagesLoaded {
                    thread,
                    messages,
                    has_more,
                    scroll_to_bottom,
                    unread_anchor,
                } => {
                    apply_thread_messages_loaded(
                        &mut self.state,
                        &mut self.dirty_threads_while_hidden,
                        self.hidden_to_tray,
                        thread,
                        messages,
                        has_more,
                        scroll_to_bottom,
                        unread_anchor,
                    );
                }
                AppEvent::OlderThreadMessagesLoaded {
                    thread,
                    messages,
                    has_more,
                } => {
                    apply_older_thread_messages_loaded(
                        &mut self.state,
                        &mut self.dirty_threads_while_hidden,
                        self.hidden_to_tray,
                        thread,
                        messages,
                        has_more,
                    );
                }
                AppEvent::InvalidateCachedThreads(threads) => {
                    apply_invalidate_cached_threads(&mut self.state, threads);
                }
                AppEvent::ConversationsUpdated(convs) => {
                    self.state.conversations = convs;
                    self.state.bump_conversations_rev();
                    let now_ms = Utc::now().timestamp_millis();
                    if !self.state.is_hidden_unlocked(now_ms) {
                        self.enforce_hidden_lock_state(ctx, now_ms);
                    }
                }
                AppEvent::GroupsUpdated(groups) => {
                    self.state.groups.clear();
                    for g in groups {
                        self.state.groups.insert(g.group_id.clone(), g);
                    }
                }
                AppEvent::UsersUpdated(users) => {
                    apply_users_updated(&mut self.state, users);
                }
                AppEvent::LabelsLoaded(labels) => {
                    if let Some(sel_lid) = &self.state.selected_label_filter
                        && !labels.iter().any(|l| &l.id == sel_lid)
                    {
                        self.state.selected_label_filter = None;
                    }
                    self.state
                        .selected_label_ids
                        .retain(|lid| labels.iter().any(|l| &l.id == lid));
                    if let Some(contact_lid) = &self.state.contacts_label_filter
                        && !labels.iter().any(|l| &l.id == contact_lid)
                    {
                        self.state.contacts_label_filter = None;
                    }
                    self.state.labels = labels;
                }
                AppEvent::PinnedTopicsLoaded { thread, topics } => {
                    let key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
                    self.state.pinned_topics_by_thread.insert(key, topics);
                }
                AppEvent::MediaStoreLoaded {
                    thread,
                    items,
                    has_more,
                } => {
                    let key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
                    self.state.media_store_by_thread.insert(key, items);
                    let modal_tab = match &self.state.modal {
                        ModalKind::MediaGallery {
                            thread: mt,
                            filter,
                        } if mt == &thread => Some(*filter),
                        _ => None,
                    };
                    for tab in [
                        RightDrawerMediaTab::Images,
                        RightDrawerMediaTab::Files,
                        RightDrawerMediaTab::Links,
                        RightDrawerMediaTab::Voice,
                    ] {
                        if !has_more || tab == self.state.right_drawer_tab || modal_tab == Some(tab)
                        {
                            self.state
                                .media_store_has_more
                                .insert((thread.clone(), tab), has_more);
                        }
                    }
                }
                AppEvent::PollDetailLoaded(detail) => {
                    self.state.poll_details.insert(detail.poll_id, detail);
                }
                AppEvent::GroupLinkLoaded { group_id, detail } => {
                    if let Some(grp) = self.state.groups.get_mut(&group_id) {
                        grp.invite_link = if detail.enabled && !detail.link.is_empty() {
                            detail.link.clone()
                        } else {
                            String::new()
                        };
                    }
                    self.state.group_links.insert(group_id, detail);
                }
                AppEvent::TypingReceived {
                    thread,
                    uid,
                    display_name,
                    ts: _,
                    is_file_sending,
                } => {
                    let key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
                    let expires = Utc::now().timestamp_millis() + 6_000;
                    self.state
                        .typing_by_thread
                        .entry(key)
                        .or_default()
                        .insert(
                            uid.clone(),
                            crate::state::TypingIndicator {
                                uid,
                                display_name,
                                expires_at_ms: expires,
                                is_file_sending,
                            },
                        );
                }
                AppEvent::IncomingFriendRequest(req) => {
                    if let Some(existing) = self
                        .state
                        .incoming_requests
                        .iter_mut()
                        .find(|r| r.uid == req.uid)
                    {
                        *existing = req;
                    } else {
                        self.state.incoming_requests.insert(0, req);
                    }
                }
                AppEvent::IncomingRequestsLoaded(reqs) => {
                    self.state.incoming_requests = reqs;
                }
                AppEvent::SentRequestsUpdated(reqs) => {
                    self.state.sent_requests = reqs;
                }
                AppEvent::SearchInThreadResults { thread, results } => {
                    if self.state.selected_thread.as_ref() == Some(&thread)
                        || self.state.popout_threads.contains(&thread)
                    {
                        self.state.in_chat_search_results = results;
                        self.state.in_chat_search_loading = false;
                    }
                }
                AppEvent::GlobalSearchResults {
                    query,
                    results,
                    files,
                    links,
                } => {
                    self.state.global_search_query = query;
                    self.state.global_search_messages = results;
                    self.state.global_search_files = files;
                    self.state.global_search_links = links;
                }
                AppEvent::FindUserCompleted { result, error } => {
                    if let ModalKind::AddFriend {
                        searching,
                        result: modal_res,
                        error: modal_err,
                        ..
                    } = &mut self.state.modal
                    {
                        *searching = false;
                        *modal_res = result;
                        *modal_err = error;
                    }
                }
                AppEvent::StickerCategoriesLoaded(cats) => {
                    self.state.sticker_picker.categories = cats;
                    if self.state.sticker_picker.selected_category == 0
                        && let Some(first) = self.state.sticker_picker.categories.first()
                    {
                        self.state.sticker_picker.selected_category = first.id;
                    }
                }
                AppEvent::StickersLoaded {
                    is_search,
                    stickers,
                    fallback_basics,
                } => {
                    self.state.sticker_picker.loading = false;
                    let items: Vec<zalo_proto::models::StickerDetail> = if !stickers.is_empty() {
                        stickers
                    } else {
                        fallback_basics
                            .into_iter()
                            .filter_map(|b| {
                                let url = b.sticker_url.or(b.sticker_webp_url)?;
                                Some(zalo_proto::models::StickerDetail {
                                    id: b.sticker_id,
                                    cate_id: b.cate_id,
                                    sticker_type: b.sticker_type,
                                    text: b.text,
                                    sticker_url: url,
                                    ..Default::default()
                                })
                            })
                            .collect()
                    };
                    for st in &items {
                        if st.id > 0 {
                            let preserve_existing_anim = self
                                .state
                                .sticker_details_cache
                                .get(&st.id)
                                .is_some_and(|cur| cur.total_frames > 1 && st.total_frames <= 1);
                            if !preserve_existing_anim {
                                self.state.sticker_details_cache.insert(st.id, st.clone());
                            }
                        }
                    }
                    if is_search {
                        self.state.sticker_picker.search_results = items;
                    } else {
                        self.state.sticker_picker.category_stickers = items;
                    }
                }
                AppEvent::StickerDetailResolved(st) => {
                    if st.id > 0 {
                        self.state.requested_sticker_ids.remove(&st.id);
                        self.state.failed_sticker_ids.remove(&st.id);
                        if let Some(entry) = self
                            .state
                            .recent_stickers
                            .iter_mut()
                            .find(|item| item.id == st.id)
                        {
                            let keep_anim = entry.total_frames > 1 && st.total_frames <= 1;
                            if !keep_anim && !crate::state::best_sticker_detail_url(&st).is_empty() {
                                *entry = st.clone();
                            }
                        }
                        self.state.sticker_details_cache.insert(st.id, st);
                    }
                }
                AppEvent::AudioPlaybackUpdated(snap) => {
                    let prev_completed = self.state.audio_snapshot.last_completed_msg_id.clone();
                    let next_completed = snap.last_completed_msg_id.clone();
                    let finished_thread = snap.thread_key.clone();
                    self.state.audio_snapshot = snap;
                    if self.state.settings.voice_auto_play_next
                        && let Some(completed_id) = next_completed
                        && prev_completed.as_deref() != Some(completed_id.as_str())
                        && let Some((tid, ttype_u8)) = finished_thread
                    {
                        let thread = ThreadKey::from_db(&tid, i32::from(ttype_u8));
                        let map_key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
                        let mut next_voice: Option<(String, String, f32)> = None;
                        if let Some(msgs) = self.state.messages_by_thread.get(&map_key) {
                            let voices: Vec<&DbMessage> = msgs
                                .iter()
                                .filter(|m| {
                                    m.msg_type == "chat.voice" && !m.is_recalled && !m.is_deleted
                                })
                                .collect();
                            if let Some(pos) = voices.iter().position(|m| {
                                m.msg_id == completed_id || m.cli_msg_id == completed_id
                            }) && let Some(next_msg) = voices.get(pos + 1)
                            {
                                let parsed = parse_message_attachment(next_msg);
                                if parsed.kind == AttachmentRenderKind::Voice
                                    && !parsed.url.is_empty()
                                {
                                    let nid = if !next_msg.msg_id.is_empty() {
                                        next_msg.msg_id.clone()
                                    } else {
                                        next_msg.cli_msg_id.clone()
                                    };
                                    next_voice = Some((
                                        nid,
                                        parsed.url,
                                        (parsed.duration_ms as f32) / 1000.0,
                                    ));
                                }
                            }
                        }
                        if next_voice.is_none()
                            && let Some(voices) = self.state.voice_items_by_thread.get(&map_key)
                            && let Some(pos) = voices.iter().position(|m| {
                                m.msg_id == completed_id || m.cli_msg_id == completed_id
                            })
                            && let Some(next_idx) = pos.checked_sub(1)
                            && let Some(next_msg) = voices.get(next_idx)
                        {
                            let parsed = parse_message_attachment(next_msg);
                            if !parsed.url.is_empty() {
                                let nid = if !next_msg.msg_id.is_empty() {
                                    next_msg.msg_id.clone()
                                } else {
                                    next_msg.cli_msg_id.clone()
                                };
                                next_voice = Some((
                                    nid,
                                    parsed.url,
                                    (parsed.duration_ms as f32) / 1000.0,
                                ));
                            }
                        }
                        if let Some((msg_id, url, duration_secs)) = next_voice {
                            self.runtime.send(UiCommand::PlayVoiceMessage {
                                msg_id,
                                url,
                                duration_secs,
                            });
                        }
                    }
                }
                AppEvent::CacheSizeUpdated(bytes) => {
                    self.state.cache_size_bytes = bytes;
                    self.state.invalidate_cached_media_path(None);
                }
                AppEvent::ComposerFilesPicked { thread, paths } => {
                    ctx.data_mut(|d| {
                        d.insert_temp(
                            egui::Id::unique((
                                "cloud_auto_send_canceled",
                                thread.thread_id.as_str(),
                            )),
                            false,
                        );
                    });
                    let before_count = self
                        .state
                        .drafts
                        .get(&thread)
                        .map_or(0, |d| d.attachments.len());
                    self.state.add_pending_files_for_thread(&thread, paths);
                    let after_count = self
                        .state
                        .drafts
                        .get(&thread)
                        .map_or(0, |d| d.attachments.len());
                    if after_count > before_count {
                        self.focus_main_composer_if_active(ctx, &thread);
                    }
                }
                AppEvent::ImageDecoded(img) => {
                    self.state.pending_image_requests.remove(&img.key);
                    self.state.failed_image_timestamps.remove(&img.key);
                    self.state.expired_image_keys.remove(&img.key);
                    if !self.state.cached_media_file_paths.is_empty() {
                        self.state.invalidate_negative_cached_media_paths();
                    }
                    if !(self.hidden_to_tray && self.state.popout_threads.is_empty()) {
                        let color_img = color_image_from_rgba(img.width, img.height, &img.rgba);
                        let handle = ctx.load_texture(&img.key, color_img, TextureOptions::LINEAR);
                        if img.key == crate::ui::zalo_emoji_data::ZALO_EMOJI_SHEET_KEY {
                            self.state.zalo_emoji_atlas = Some(handle);
                        } else {
                            self.state.insert_texture(img.key, handle);
                        }
                    } else if img.key == crate::ui::zalo_emoji_data::ZALO_EMOJI_SHEET_KEY {
                        self.state.zalo_emoji_atlas_requested = false;
                    }
                }
                AppEvent::AnimatedImageDecoded {
                    key,
                    width,
                    height,
                    frames,
                } => {
                    self.state.pending_image_requests.remove(&key);
                    self.state.failed_image_timestamps.remove(&key);
                    self.state.expired_image_keys.remove(&key);
                    if !self.state.cached_media_file_paths.is_empty() {
                        self.state.invalidate_negative_cached_media_paths();
                    }
                    if !(self.hidden_to_tray && self.state.popout_threads.is_empty()) {
                        insert_decoded_animated_frames(
                            ctx,
                            &mut self.state,
                            key,
                            width,
                            height,
                            frames,
                        );
                    }
                }
                AppEvent::ImageFailed { key, expired } => {
                    self.state.pending_image_requests.remove(&key);
                    if key == crate::ui::zalo_emoji_data::ZALO_EMOJI_SHEET_KEY {
                        self.state.zalo_emoji_atlas_requested = false;
                        self.state
                            .failed_image_timestamps
                            .insert(key, Utc::now().timestamp_millis());
                    } else if expired {
                        self.state.failed_image_timestamps.remove(&key);
                        self.state.expired_image_keys.insert(key);
                    } else {
                        self.state
                            .failed_image_timestamps
                            .insert(key, Utc::now().timestamp_millis());
                    }
                }
                AppEvent::Toast { text, is_error } => {
                    self.state.show_toast(text, is_error);
                }
                AppEvent::LoggedOut => {
                    self.reset_session_for_relogin(ctx);
                    self.state.auth_phase = AuthPhase::QrGenerating;
                }
                AppEvent::SessionExpired(msg) => {
                    self.reset_session_for_relogin(ctx);
                    let lang = self.state.settings.ui_language.clone();
                    let display_msg = if msg.trim().is_empty() {
                        crate::i18n::tr(
                            &lang,
                            "Phiên đăng nhập đã hết hạn. Vui lòng đăng nhập lại.",
                        )
                        .to_string()
                    } else {
                        crate::i18n::tr(&lang, msg.trim()).to_string()
                    };
                    self.state.auth_phase = AuthPhase::Error(display_msg.clone());
                    self.state.show_toast(display_msg, true);
                }
                AppEvent::GroupCreatedAndSelected { group, thread } => {
                    self.state.groups.insert(group.group_id.clone(), group);
                    self.state.selected_thread = Some(thread.clone());
                    self.state.nav_tab = NavTab::Messages;
                    self.state.modal = ModalKind::None;
                    self.runtime.send(UiCommand::SelectConversation(thread));
                }
                AppEvent::GroupDispersedOrLeft(group_id) => {
                    self.state.groups.remove(&group_id);
                    let pop_thread = ThreadKey::group(group_id.clone());
                    let map_key =
                        AppState::thread_map_key(&pop_thread.thread_id, pop_thread.thread_type);
                    if self.state.popout_threads.contains(&pop_thread)
                        || self.tracked_popout_threads.contains(&pop_thread)
                    {
                        self.close_popout_thread_clean_impl(ctx, &pop_thread, false);
                        self.sync_popout_focus();
                    }
                    if self
                        .state
                        .selected_thread
                        .as_ref()
                        .is_some_and(|t| t.thread_id == group_id && t.db_type() == 1)
                    {
                        self.state.selected_thread = None;
                        self.state.clear_transient_chat_state();
                    }
                    if self.state.previous_messages_thread.as_ref() == Some(&pop_thread) {
                        self.state.previous_messages_thread = None;
                    }
                    self.state.messages_by_thread.remove(&map_key);
                    self.state.thread_has_more.remove(&map_key);
                    self.state.thread_msg_revs.remove(&map_key);
                    self.state.thread_viewing_history.remove(&pop_thread);
                    self.state.thread_has_newer_window.remove(&pop_thread);
                    self.state.thread_pending_unreads.remove(&map_key);
                    self.state.thread_unread_anchor.remove(&pop_thread);
                    self.state.pinned_topics_by_thread.remove(&map_key);
                    self.state.media_store_by_thread.remove(&map_key);
                    self.state.drafts.remove(&pop_thread);
                    self.last_persisted_drafts.remove(&pop_thread);
                    if let ModalKind::GroupManagement { group_id: mgid, .. } = &self.state.modal
                        && mgid == &group_id
                    {
                        self.close_active_modal(ctx);
                    }
                }
                AppEvent::ConversationDeleted(key) => {
                    let map_key = AppState::thread_map_key(&key.thread_id, key.thread_type);
                    if self.state.popout_threads.contains(&key)
                        || self.tracked_popout_threads.contains(&key)
                    {
                        self.close_popout_thread_clean_impl(ctx, &key, false);
                        self.sync_popout_focus();
                    }
                    if self.state.selected_thread.as_ref() == Some(&key) {
                        self.state.selected_thread = None;
                        self.state.clear_transient_chat_state();
                        self.state.in_chat_search_query.clear();
                        self.state.in_chat_search_results.clear();
                    }
                    if self.state.previous_messages_thread.as_ref() == Some(&key) {
                        self.state.previous_messages_thread = None;
                    }
                    if self.state.drop_target_thread.as_ref() == Some(&key) {
                        self.state.drop_target_thread = None;
                    }
                    if self.main_draft_thread.as_ref() == Some(&key) {
                        self.main_draft_thread = None;
                        self.main_draft_seen = None;
                        self.main_draft_pending = None;
                    }
                    self.state.messages_by_thread.remove(&map_key);
                    self.state.thread_has_more.remove(&map_key);
                    self.state.thread_msg_revs.remove(&map_key);
                    self.state.thread_viewing_history.remove(&key);
                    self.state.thread_has_newer_window.remove(&key);
                    self.state.thread_pending_unreads.remove(&map_key);
                    self.state.thread_unread_anchor.remove(&key);
                    self.state.pinned_topics_by_thread.remove(&map_key);
                    self.state.media_store_by_thread.remove(&map_key);
                    self.state.drafts.remove(&key);
                    self.last_persisted_drafts.remove(&key);
                    let close_modal = match &self.state.modal {
                        ModalKind::MediaGallery { thread, .. }
                        | ModalKind::CreateBoardItem { thread, .. } => thread == &key,
                        ModalKind::ImageLightbox { thread, .. } => thread.as_ref() == Some(&key),
                        ModalKind::GroupManagement { group_id, .. } => {
                            key.thread_type == ThreadType::Group && group_id == &key.thread_id
                        }
                        _ => false,
                    };
                    if close_modal {
                        self.close_active_modal(ctx);
                    }
                }
                AppEvent::StickerDetailFailed(sticker_id) => {
                    self.state.requested_sticker_ids.remove(&sticker_id);
                    self.state
                        .failed_sticker_ids
                        .insert(sticker_id, Utc::now().timestamp_millis() + 30_000);
                }
                AppEvent::RecentStickersLoaded(list) => {
                    for st in &list {
                        if st.id > 0 && !crate::state::best_sticker_detail_url(st).is_empty() {
                            let preserve_existing_anim = self
                                .state
                                .sticker_details_cache
                                .get(&st.id)
                                .is_some_and(|cur| {
                                    !crate::state::best_sticker_detail_url(cur).is_empty()
                                        && cur.total_frames > 1
                                        && st.total_frames <= 1
                                });
                            if !preserve_existing_anim {
                                self.state.sticker_details_cache.insert(st.id, st.clone());
                            }
                        }
                    }
                    self.state.recent_stickers = list;
                }
                AppEvent::RecentEmojisLoaded(list) => {
                    self.state.recent_emojis = list;
                }
                AppEvent::FriendSuggestionsUpdated(list) => {
                    self.state.friend_suggestions = list;
                }
                AppEvent::GifTrendingLoaded(items) => {
                    self.state.gif_loading = false;
                    self.state.gif_has_more = items.len() >= 30;
                    self.state.gif_next_offset = items.len() as u32;
                    self.state.gif_trending = items;
                }
                AppEvent::GifSearchResults { query, items } => {
                    if self.state.gif_search_query.trim() == query.trim() {
                        self.state.gif_loading = false;
                        self.state.gif_has_more = items.len() >= 30;
                        self.state.gif_next_offset = items.len() as u32;
                        self.state.gif_search_results = items;
                    }
                }
                AppEvent::StickerSuggestionsLoaded {
                    keyword,
                    stickers,
                    gifs,
                } => {
                    if self.state.last_suggest_keyword.trim() == keyword.trim()
                        || keyword.is_empty()
                    {
                        for st in &stickers {
                            if st.id > 0 {
                                self.state.sticker_details_cache.insert(st.id, st.clone());
                            }
                        }
                        self.state.suggested_stickers = stickers;
                        self.state.suggested_gifs = gifs;
                    }
                }
                AppEvent::ParsedLinkReady { thread, url, link } => {
                    if let Some(draft) = self.state.drafts.get_mut(&thread)
                        && draft.last_parsed_url == url
                    {
                        draft.parsed_link = link;
                    }
                }
                AppEvent::VoiceWaveformReady { url, peaks } => {
                    self.state.voice_waveforms.insert(url, peaks);
                    if !self.state.cached_media_file_paths.is_empty() {
                        self.state.invalidate_negative_cached_media_paths();
                    }
                }
                AppEvent::VoiceRecorderStarted(thread) => {
                    self.state.active_voice_recording = Some(ActiveVoiceRecording {
                        thread,
                        started_at_ms: Utc::now().timestamp_millis(),
                        live_duration_ms: 0,
                        live_peaks: Vec::new(),
                        is_paused: false,
                        is_max_duration_reached: false,
                    });
                }
                AppEvent::VoiceRecorderTick {
                    duration_ms,
                    peaks,
                    is_paused,
                    is_max_duration_reached,
                } => {
                    if let Some(rec) = &mut self.state.active_voice_recording {
                        rec.live_duration_ms = duration_ms;
                        rec.live_peaks = peaks;
                        rec.is_paused = is_paused;
                        rec.is_max_duration_reached = is_max_duration_reached;
                    }
                }
                AppEvent::VoiceRecorderStopped => {
                    self.state.active_voice_recording = None;
                }
                AppEvent::ScreenshotCaptured {
                    width,
                    height,
                    rgba,
                    target_thread,
                } => {
                    let color_img = color_image_from_rgba(width as usize, height as usize, &rgba);
                    let tex = ctx.load_texture(
                        "zalo_screenshot_crop",
                        color_img,
                        TextureOptions::LINEAR,
                    );
                    self.state.screenshot_crop = Some(ScreenshotCropState {
                        width,
                        height,
                        rgba,
                        tex: Some(tex),
                        target_thread,
                        active_tool: ScreenshotTool::default(),
                        stroke_color: [220, 45, 45, 255],
                        stroke_width: 3.0,
                        text_input: String::new(),
                        annotations: Vec::new(),
                        redo_stack: Vec::new(),
                    });
                    self.state.modal = ModalKind::ScreenshotCrop;
                }
                AppEvent::ScreenshotProcessedAttach {
                    thread,
                    filename,
                    png_bytes,
                } => {
                    self.state
                        .add_pending_bytes_for_thread(&thread, filename, png_bytes);
                    self.focus_main_composer_if_active(ctx, &thread);
                }
                AppEvent::BoardLoaded {
                    thread,
                    topics,
                    reminders,
                } => {
                    let key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
                    self.state.board_items_by_thread.insert(key.clone(), topics);
                    self.state.reminders_by_thread.insert(key, reminders);
                }
                AppEvent::QuickMessagesLoaded(list) => {
                    self.state.quick_messages = list;
                }
                AppEvent::TodosLoaded { items, error } => {
                    self.state.todos_loading = false;
                    self.state.todos = items;
                    if let Some(err) = error {
                        self.state.show_toast(err, true);
                    }
                }
                AppEvent::CommonGroupsLoaded { uid, group_ids } => {
                    self.state.common_groups_loading_uids.remove(&uid);
                    self.state.common_groups_loaded_uids.insert(uid.clone());
                    self.state.common_groups_by_uid.insert(uid, group_ids);
                }
                AppEvent::BlockedUsersLoaded(list) => {
                    for b in &list {
                        self.state.friend_req_status_by_uid.remove(&b.uid);
                    }
                    self.state.blocked_users = list;
                }
                AppEvent::GroupInvitationsLoaded(list) => {
                    self.state.group_invitations_has_more = list.len() >= 50;
                    self.state.group_invitations = list;
                }
                AppEvent::HiddenPinStateLoaded {
                    pin_md5,
                    unlocked_until_ms,
                } => {
                    let had_pin = self.state.hidden_pin_md5.is_some();
                    let pin_cleared = pin_md5.is_none();
                    self.state.hidden_pin_md5 = pin_md5;
                    if let Some(until) = unlocked_until_ms {
                        self.state.hidden_unlocked_until_ms = until;
                    } else if pin_cleared {
                        self.state.hidden_unlocked_until_ms = 0;
                    }
                    let now_ms = Utc::now().timestamp_millis();
                    if (pin_cleared && had_pin) || !self.state.is_hidden_unlocked(now_ms) {
                        self.enforce_hidden_lock_state(ctx, now_ms);
                    }
                }
                AppEvent::HiddenUnlockResult {
                    success,
                    unlocked_until_ms,
                    error,
                } => {
                    if success {
                        self.state.hidden_unlocked_until_ms = unlocked_until_ms;
                        self.state.conv_filter = ConvFilter::Hidden;
                        if matches!(self.state.modal, ModalKind::HiddenUnlockPrompt { .. }) {
                            self.state.modal = ModalKind::None;
                        }
                    } else if let ModalKind::HiddenUnlockPrompt {
                        error: modal_err, ..
                    } = &mut self.state.modal
                    {
                        *modal_err = error;
                    }
                }
                AppEvent::PollDetailFailed(poll_id) => {
                    self.state
                        .poll_failed_ids
                        .insert(poll_id, Utc::now().timestamp_millis());
                }
                AppEvent::GroupPendingMembersLoaded { group_id, members } => {
                    if let ModalKind::GroupManagement {
                        group_id: mgid,
                        pending_loading,
                        pending,
                        ..
                    } = &mut self.state.modal
                        && mgid == &group_id
                    {
                        *pending_loading = false;
                        *pending = members;
                    }
                }
                AppEvent::GroupPendingLoadFailed(group_id)
                | AppEvent::GroupPendingReviewFailed(group_id) => {
                    if let ModalKind::GroupManagement {
                        group_id: mgid,
                        pending_loading,
                        ..
                    } = &mut self.state.modal
                        && mgid == &group_id
                    {
                        *pending_loading = false;
                    }
                }
                AppEvent::GroupBlockedMembersLoaded { group_id, members } => {
                    if let ModalKind::GroupManagement {
                        group_id: mgid,
                        blocked_loading,
                        blocked,
                        ..
                    } = &mut self.state.modal
                        && mgid == &group_id
                    {
                        *blocked_loading = false;
                        *blocked = members;
                    }
                }
                AppEvent::GroupBlockedLoadFailed(group_id)
                | AppEvent::GroupUnblockFailed(group_id) => {
                    if let ModalKind::GroupManagement {
                        group_id: mgid,
                        blocked_loading,
                        ..
                    } = &mut self.state.modal
                        && mgid == &group_id
                    {
                        *blocked_loading = false;
                    }
                }
                AppEvent::GroupLinkPreviewResult {
                    link,
                    preview,
                    error,
                } => {
                    if let ModalKind::JoinGroupByLink {
                        link_input,
                        loading,
                        preview: modal_preview,
                        error: modal_err,
                    } = &mut self.state.modal
                        && (link_input.trim() == link.trim()
                            || platform::normalize_group_invite_link(link_input).is_some_and(
                                |norm_input| {
                                    platform::normalize_group_invite_link(&link).as_deref()
                                        == Some(norm_input.as_str())
                                },
                            )
                            || *loading)
                    {
                        if !link.trim().is_empty() {
                            *link_input = link;
                        }
                        *loading = false;
                        *modal_preview = preview;
                        *modal_err = error;
                    }
                }
                AppEvent::SelfAvatarPicked(path) => {
                    match &mut self.state.modal {
                        ModalKind::EditSelfProfile { avatar_path, .. } => {
                            *avatar_path = Some(path);
                        }
                        ModalKind::AvatarHistory { .. } => {
                            self.state.avatar_history_upload_path = Some(path);
                        }
                        _ => {}
                    }
                }
                AppEvent::SelfProfileUpdated(db_user) => {
                    self.apply_self_profile_updated(db_user);
                }
                AppEvent::SelfProfilePartialSaved {
                    user,
                    committed_dob,
                    committed_status,
                } => {
                    self.apply_self_profile_updated(user);
                    if let ModalKind::EditSelfProfile {
                        initial_dob_str,
                        initial_status,
                        ..
                    } = &mut self.state.modal
                    {
                        if let Some(dob) = committed_dob {
                            *initial_dob_str = dob;
                        }
                        if let Some(st) = committed_status {
                            *initial_status = st;
                        }
                    }
                }
                AppEvent::SelfProfileSaveFinished(db_user) => {
                    self.apply_self_profile_updated(db_user);
                    if matches!(self.state.modal, ModalKind::EditSelfProfile { .. }) {
                        self.state.modal = self
                            .state
                            .pop_profile_return()
                            .unwrap_or(ModalKind::None);
                    }
                }
                AppEvent::SelfProfileUpdateFailed(err) => {
                    if let ModalKind::EditSelfProfile { saving, .. } = &mut self.state.modal {
                        *saving = false;
                    }
                    if !err.trim().is_empty() {
                        self.state.show_toast(err, true);
                    }
                }
                AppEvent::UserProfileFetchFinished(uid) => {
                    self.state.profile_loading_uids.remove(&uid);
                    if !self.state.profile_fetch_errors.contains_key(&uid) {
                        self.state.profile_fetched_uids.insert(uid);
                    }
                }
                AppEvent::ProfileFetchFailed { uid, error } => {
                    self.state.profile_loading_uids.remove(&uid);
                    self.state.profile_fetch_errors.insert(uid, error);
                }
                AppEvent::ProfileActionFinished(uid) => {
                    self.state.profile_action_busy_uids.remove(&uid);
                }
                AppEvent::ProfileExtraLoaded { uid, extra } => {
                    self.state.profile_extra_by_uid.insert(uid, extra);
                }
                AppEvent::BizProfileLoaded { uid, info } => {
                    self.state.biz_profile_by_uid.insert(uid, info);
                }
                AppEvent::FullAvatarLoaded { uid, info } => {
                    if apply_full_avatar_loaded(&mut self.state, uid, info) {
                        ctx.request_repaint();
                    }
                }
                AppEvent::FriendRequestStatusLoaded { uid, status } => {
                    self.state.friend_req_status_by_uid.insert(uid, status);
                }
                AppEvent::ProfileRankLoaded { uid, rank_type } => {
                    self.state.profile_rank_by_uid.insert(uid, rank_type);
                }
                AppEvent::AccountSettingsLoaded(settings) => {
                    self.state.settings.archived_chat_status = settings.archived_chat_status != 0;
                    self.state.settings.quick_message_status = settings.quick_message_status != 0;
                    self.state.account_settings = settings;
                    self.state.account_settings_loaded = true;
                }
                AppEvent::AccountSettingUpdateFailed { key, old_value } => {
                    apply_account_setting_value(&mut self.state.account_settings, &key, old_value);
                    self.state.settings.archived_chat_status =
                        self.state.account_settings.archived_chat_status != 0;
                    self.state.settings.quick_message_status =
                        self.state.account_settings.quick_message_status != 0;
                    if key == "show_online_status" {
                        let reverted_mode = if old_value == 0 {
                            crate::state::USER_MODE_INVISIBLE
                        } else {
                            crate::state::USER_MODE_AVAILABLE
                        };
                        if let Some(me) = &mut self.state.self_user {
                            me.user_mode = reverted_mode;
                        }
                        let self_uid = self.state.self_uid.clone();
                        if let Some(u) = self.state.users.get_mut(&self_uid) {
                            u.user_mode = reverted_mode;
                        }
                    }
                }
                AppEvent::IncomingMessageArrived {
                    thread,
                    messages,
                    is_self,
                    from_uid,
                } => {
                    apply_incoming_message_arrived(
                        &mut self.state,
                        &mut self.dirty_threads_while_hidden,
                        self.hidden_to_tray,
                        thread,
                        messages,
                        is_self,
                        &from_uid,
                    );
                }
                AppEvent::EvictTextureKeys(keys) => {
                    for key in keys {
                        Self::evict_texture_key(&mut self.state, &key);
                        self.state.failed_image_timestamps.remove(&key);
                        if !self.state.cached_media_file_paths.is_empty() {
                            let raw_url = key
                                .strip_prefix("avt:")
                                .or_else(|| key.strip_prefix("profile_avt:"))
                                .or_else(|| key.strip_prefix("scan_avt:"))
                                .or_else(|| key.strip_prefix("cov:"))
                                .or_else(|| key.strip_prefix("msg_hd:"))
                                .unwrap_or(&key);
                            self.state.invalidate_cached_media_path(Some(raw_url));
                        }
                    }
                }
                AppEvent::OpenConversationThread(thread) => {
                    let now_ms = Utc::now().timestamp_millis();
                    if self.is_thread_locked_hidden(&thread, now_ms) {
                        self.enforce_hidden_lock_state(ctx, now_ms);
                    } else {
                        self.state.nav_tab = NavTab::Messages;
                        self.state.clear_transient_chat_state();
                        self.state.selected_thread = Some(thread.clone());
                        self.state.scroll_to_selected_conv = true;
                        if matches!(self.state.modal, ModalKind::JoinGroupByLink { .. }) {
                            self.state.modal = ModalKind::None;
                        }
                        self.runtime.send(UiCommand::SelectConversation(thread));
                    }
                }
                AppEvent::JumpMessagesWindowLoaded {
                    thread,
                    messages,
                    highlight_msg_id,
                    is_historical,
                    has_more,
                } => {
                    self.state.sync_failed_send_ids_for_thread(&messages);
                    self.state.invalidate_thread_attachment_cache(&thread.thread_id);
                    let key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
                    self.state.messages_by_thread.insert(key.clone(), messages);
                    self.state.bump_thread_msg_rev(&key);
                    self.state.thread_has_more.insert(key, has_more);
                    if is_historical {
                        self.state.thread_viewing_history.insert(thread.clone());
                        self.state.thread_has_newer_window.insert(thread);
                    } else {
                        self.state.thread_viewing_history.remove(&thread);
                        self.state.thread_has_newer_window.remove(&thread);
                    }
                    self.state.loading_history_thread = None;
                    self.state.highlight_msg_id =
                        Some((highlight_msg_id.clone(), Utc::now().timestamp_millis() + 4_000));
                    self.state.scroll_to_msg_id = Some(highlight_msg_id);
                }
                AppEvent::TransferProgress {
                    key,
                    progress,
                    done_bytes,
                    total_bytes,
                } => {
                    self.state
                        .transfer_progress
                        .insert(key, (progress, done_bytes, total_bytes));
                }
                AppEvent::TransferFinished(key) => {
                    self.state.transfer_progress.remove(&key);
                    if !self.state.cached_media_file_paths.is_empty() {
                        self.state.invalidate_negative_cached_media_paths();
                    }
                }
                AppEvent::UserQrCodeLoaded { uid, qr_url } => {
                    self.state.user_qr_codes.insert(uid, qr_url);
                }
                AppEvent::ReminderResponsesLoaded {
                    event_id,
                    accept_uids,
                    reject_uids,
                } => {
                    self.state
                        .reminder_responses
                        .insert(event_id, (accept_uids, reject_uids));
                }
                AppEvent::StarredMessagesLoaded(items) => {
                    self.state.starred_messages = items;
                }
                AppEvent::CreateGroupAvatarPicked(path) => {
                    if let ModalKind::CreateGroup { avatar_path, .. } = &mut self.state.modal {
                        *avatar_path = Some(path);
                    }
                }
                AppEvent::FriendRequestsRefreshFinished => {
                    self.state.friend_requests_loading = false;
                }
                AppEvent::ComposerFilesPickCanceled(thread) => {
                    ctx.data_mut(|d| {
                        d.insert_temp(egui::Id::unique("cloud_auto_send_armed"), false);
                        d.insert_temp(
                            egui::Id::unique(("cloud_auto_send_picked", thread.thread_id.as_str())),
                            false,
                        );
                        d.insert_temp(
                            egui::Id::unique((
                                "cloud_auto_send_canceled",
                                thread.thread_id.as_str(),
                            )),
                            true,
                        );
                    });
                }
                AppEvent::ExpiredMessagesPurged { removed } => {
                    for (thread_id, thread_type, effective_id) in removed {
                        let key = AppState::thread_map_key(
                            &thread_id,
                            ThreadKey::from_db(&thread_id, thread_type).thread_type,
                        );
                        if let Some(msgs) = self.state.messages_by_thread.get_mut(&key) {
                            let before_len = msgs.len();
                            msgs.retain(|m| {
                                m.msg_id != effective_id && m.cli_msg_id != effective_id
                            });
                            if msgs.len() != before_len {
                                self.state.bump_thread_msg_rev(&key);
                            }
                        }
                        if let Some(voices) = self.state.voice_items_by_thread.get_mut(&key) {
                            voices.retain(|m| {
                                m.msg_id != effective_id && m.cli_msg_id != effective_id
                            });
                        }
                        if let Some(media) = self.state.media_store_by_thread.get_mut(&key) {
                            media.retain(|item| item.item_id != effective_id);
                        }
                        self.state.failed_send_ids.remove(&effective_id);
                    }
                }
                AppEvent::RecentSearchesLoaded(items) => {
                    self.state.recent_searches = items;
                }
                AppEvent::GlobalSearchPhoneResult { query, result } => {
                    self.state.global_search_phone_result = Some((query, result));
                }
                AppEvent::ThreadVoiceItemsLoaded { thread, items } => {
                    let key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
                    self.state.voice_items_by_thread.insert(key, items);
                }
                AppEvent::PersonalizedStickerPacksLoaded {
                    version,
                    sticker_cates,
                } => {
                    self.state.personal_sticker_version = version;
                    self.state.personal_sticker_cates = sticker_cates;
                }
                AppEvent::UserOnlineStatusUpdated {
                    uid,
                    last_online_ms,
                } => {
                    let ts_ms = crate::state::normalize_epoch_ms(last_online_ms);
                    let now_ms = Utc::now().timestamp_millis();
                    let is_online = ts_ms > 0
                        && now_ms.saturating_sub(ts_ms) <= crate::state::ONLINE_STATUS_WINDOW_MS;
                    if is_online {
                        self.state.online_uids.insert(uid.clone());
                    } else {
                        self.state.online_uids.remove(&uid);
                    }
                    self.state.user_online_status.insert(uid.clone(), ts_ms);
                    if ts_ms > 0 {
                        self.state
                            .last_online_by_uid
                            .entry(uid)
                            .and_modify(|e| {
                                e.0 = true;
                                e.1 = ts_ms;
                            })
                            .or_insert((true, ts_ms));
                    }
                }
                AppEvent::SelfStatusUpdated { status } => {
                    if let Some(me) = &mut self.state.self_user {
                        me.status = status.clone();
                    }
                    if let Some(u) = self.state.users.get_mut(&self.state.self_uid) {
                        u.status = status;
                    }
                }
                AppEvent::HiddenChatsLocked => {
                    self.state.hidden_unlocked_until_ms = 0;
                    self.close_content_modals_on_hidden_lock(ctx);
                    self.enforce_hidden_lock_state(ctx, Utc::now().timestamp_millis());
                }
                AppEvent::VideoPlayerLoaded {
                    msg_id,
                    url,
                    local_path,
                    title,
                    duration_ms,
                    width,
                    height,
                } => {
                    if !self.state.cached_media_file_paths.is_empty() {
                        self.state.invalidate_negative_cached_media_paths();
                    }
                    let now_ms = Utc::now().timestamp_millis();
                    let hidden_locked = self.state.selected_thread.as_ref().is_some_and(|t| {
                        self.is_thread_locked_hidden(t, now_ms)
                    });
                    if self.state.app_lock.locked || hidden_locked {
                        self.runtime.send(UiCommand::CloseVideoPlayer);
                        continue;
                    }
                    let prev_gallery = self
                        .state
                        .video_player
                        .as_ref()
                        .map(|v| v.gallery_items.clone())
                        .unwrap_or_default();
                    let prev_fullscreen = self
                        .state
                        .video_player
                        .as_ref()
                        .is_some_and(|v| v.fullscreen);
                    let vol = self.state.settings.notification_volume.clamp(0.1, 1.0);
                    self.state.video_player = Some(VideoPlayerState {
                        msg_id,
                        url,
                        local_path: Some(local_path),
                        title,
                        texture: None,
                        duration_ms,
                        position_ms: 0,
                        width,
                        height,
                        is_playing: true,
                        volume: vol,
                        pre_mute_volume: vol,
                        playback_speed: 1.0,
                        fullscreen: prev_fullscreen,
                        error: None,
                        loading: false,
                        gallery_items: prev_gallery,
                    });
                    self.state.modal = ModalKind::VideoPlayer;
                }
                AppEvent::VideoFrameReady {
                    msg_id,
                    pts_ms,
                    width,
                    height,
                    rgba,
                    is_playing,
                } => {
                    if let Some(vp) = &mut self.state.video_player
                        && vp.msg_id == msg_id
                    {
                        vp.position_ms = pts_ms;
                        vp.is_playing = is_playing;
                        let expected_len = (width as usize)
                            .saturating_mul(height as usize)
                            .saturating_mul(4);
                        if width > 0
                            && height > 0
                            && expected_len > 0
                            && rgba.len() == expected_len
                        {
                            vp.width = width;
                            vp.height = height;
                            let img = color_image_from_rgba(
                                width as usize,
                                height as usize,
                                &rgba,
                            );
                            if let Some(tex) = &mut vp.texture {
                                tex.set(img, TextureOptions::LINEAR);
                            } else {
                                vp.texture = Some(ctx.load_texture(
                                    format!("video_player:{msg_id}"),
                                    img,
                                    TextureOptions::LINEAR,
                                ));
                            }
                        }
                    }
                }
                AppEvent::VideoPlaybackError { msg_id, error } => {
                    if let Some(vp) = &mut self.state.video_player
                        && vp.msg_id == msg_id
                    {
                        vp.error = Some(error);
                        vp.is_playing = false;
                        vp.loading = false;
                    } else {
                        self.state.show_toast(error, true);
                    }
                }
                AppEvent::DocumentPreviewLoaded {
                    title,
                    filename,
                    content_text,
                    truncated,
                    is_binary,
                    local_path,
                } => {
                    if !self.state.cached_media_file_paths.is_empty() {
                        self.state.invalidate_negative_cached_media_paths();
                    }
                    let now_ms = Utc::now().timestamp_millis();
                    let opened_hidden = self
                        .state
                        .doc_preview_state
                        .opened_from_thread
                        .as_ref()
                        .is_some_and(|t| self.is_thread_locked_hidden(t, now_ms));
                    if self.state.app_lock.locked || opened_hidden {
                        self.state.doc_preview_state = DocumentPreviewState::default();
                        self.state.doc_preview_meta = Default::default();
                        self.state.pdf_preview_texture = None;
                        self.doc_preview_runtime_gen = None;
                        continue;
                    }
                    self.state.doc_preview_gen = self.state.doc_preview_gen.wrapping_add(1);
                    self.doc_preview_runtime_gen = None;
                    self.state.doc_preview_state = DocumentPreviewState::default();
                    self.state.pdf_preview_texture = None;
                    self.state.modal = ModalKind::DocumentPreview {
                        title,
                        filename,
                        content_text,
                        truncated,
                        is_binary,
                        local_path,
                    };
                }
                AppEvent::BoardVersionsLoaded(map) => {
                    self.state.board_versions = map;
                }
                AppEvent::BoardVersionUpdated {
                    thread,
                    board_version,
                } => {
                    let key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
                    self.state.board_versions.insert(key, board_version);
                }
                AppEvent::BlockSharingThreadsLoaded(set) => {
                    self.state.block_sharing_threads = set;
                }
                AppEvent::BlockSharingUpdated { thread, blocked } => {
                    if blocked {
                        self.state.block_sharing_threads.insert(thread);
                    } else {
                        self.state.block_sharing_threads.remove(&thread);
                    }
                }
                AppEvent::CloseFriendsLoaded(set) => {
                    for user in self.state.users.values_mut() {
                        user.is_close_friend = set.contains(&user.uid);
                    }
                    self.state.close_friend_uids = set;
                }
                AppEvent::CloseFriendUpdated { uid, is_close } => {
                    if let Some(user) = self.state.users.get_mut(&uid) {
                        user.is_close_friend = is_close;
                    }
                    if is_close {
                        self.state.close_friend_uids.insert(uid);
                    } else {
                        self.state.close_friend_uids.remove(&uid);
                    }
                }
                AppEvent::MessageTranslated {
                    msg_id,
                    translated_text,
                } => {
                    self.state
                        .translated_messages
                        .insert(msg_id, (translated_text, false));
                }
                AppEvent::MessageTranslateFailed { msg_id } => {
                    self.state.translated_messages.remove(&msg_id);
                }
                AppEvent::VoiceTranscriptUpdated { key, text, loading } => {
                    if !loading && text.trim().is_empty() {
                        self.state.voice_transcripts.remove(&key);
                    } else {
                        self.state.voice_transcripts.insert(key, (text, loading));
                    }
                }
                AppEvent::VoiceToTextFailed { msg_id } => {
                    self.state.voice_transcripts.remove(&msg_id);
                }
                AppEvent::UrlSafetyScanned { url, is_safe } => {
                    self.state.scanned_url_safety.insert(url, is_safe);
                }
                AppEvent::MediaLinkRenewed {
                    msg_id,
                    old_url,
                    new_url,
                } => {
                    self.state.media_renewing_ids.remove(&msg_id);
                    if !old_url.is_empty() && !new_url.is_empty() {
                        for prefix in ["msg_img", "msg_hd", "vid_th", "q_img"] {
                            let old_k = crate::ui::avatar::image_key_for_url(prefix, &old_url);
                            let new_k = crate::ui::avatar::image_key_for_url(prefix, &new_url);
                            self.state.failed_image_timestamps.remove(&old_k);
                            self.state.failed_image_timestamps.remove(&new_k);
                            self.state.expired_image_keys.remove(&old_k);
                            self.state.expired_image_keys.remove(&new_k);
                            if old_k != new_k
                                && let Some(tex) = self.state.textures.get(&old_k).cloned()
                            {
                                self.state.insert_texture(new_k, tex);
                            }
                        }
                        let mut modified_keys = Vec::new();
                        for (key, msgs) in &mut self.state.messages_by_thread {
                            let mut thread_modified = false;
                            for msg in msgs.iter_mut() {
                                let id_match = !msg_id.is_empty()
                                    && (msg.msg_id == msg_id || msg.cli_msg_id == msg_id);
                                let url_match = msg.content_json.contains(&old_url)
                                    || msg.content_text.contains(&old_url);
                                if id_match || url_match {
                                    msg.content_json =
                                        msg.content_json.replace(&old_url, &new_url);
                                    msg.content_text =
                                        msg.content_text.replace(&old_url, &new_url);
                                    thread_modified = true;
                                }
                            }
                            if thread_modified {
                                modified_keys.push(key.clone());
                            }
                        }
                        for key in modified_keys {
                            self.state.bump_thread_msg_rev(&key);
                        }
                    }
                    self.state.invalidate_thread_attachment_cache("");
                }
                AppEvent::MediaRenewFailed { msg_id, url: _ } => {
                    self.state.media_renewing_ids.remove(&msg_id);
                }
                AppEvent::GifRecentsLoaded(items) => {
                    self.state.gif_recents = items;
                }
                AppEvent::GifFavoritesLoaded(items) => {
                    self.state.gif_favorites = items;
                }
                AppEvent::GifTrendingAppended {
                    items,
                    has_more,
                    next_offset,
                } => {
                    self.state.gif_loading = false;
                    self.state.gif_has_more = has_more;
                    self.state.gif_next_offset = next_offset;
                    for item in items {
                        if !self
                            .state
                            .gif_trending
                            .iter()
                            .any(|e| e.id == item.id && e.url == item.url)
                        {
                            self.state.gif_trending.push(item);
                        }
                    }
                }
                AppEvent::GifSearchAppended {
                    query,
                    items,
                    has_more,
                    next_offset,
                } => {
                    if self.state.gif_search_query.trim() == query.trim() {
                        self.state.gif_loading = false;
                        self.state.gif_has_more = has_more;
                        self.state.gif_next_offset = next_offset;
                        for item in items {
                            if !self
                                .state
                                .gif_search_results
                                .iter()
                                .any(|e| e.id == item.id && e.url == item.url)
                            {
                                self.state.gif_search_results.push(item);
                            }
                        }
                    }
                }
                AppEvent::FavoriteStickersLoaded(items) => {
                    self.state.favorite_stickers = items;
                }
                AppEvent::RecommendedStickersLoaded(val) => {
                    self.state.recommended_stickers_json = Some(val);
                }
                AppEvent::StickerCategoryDataLoaded { cate_id, stickers } => {
                    self.state.sticker_picker.loading = false;
                    for st in &stickers {
                        self.state.failed_sticker_ids.remove(&st.id);
                        self.state.sticker_details_cache.insert(st.id, st.clone());
                    }
                    self.state
                        .sticker_picker
                        .pack_stickers_cache
                        .insert(cate_id, stickers.clone());
                    if self.state.sticker_picker.selected_category == cate_id {
                        self.state.sticker_picker.category_stickers = stickers;
                    }
                }
                AppEvent::AvatarHistoryLoaded {
                    photos,
                    next_photo_id,
                    has_more,
                    append,
                } => {
                    self.state.avatar_history_loading = false;
                    self.state.avatar_history_error = None;
                    self.state.avatar_history_busy = false;
                    self.state.avatar_history_next_id = next_photo_id;
                    self.state.avatar_history_has_more = has_more;
                    if append {
                        for p in photos {
                            if !self
                                .state
                                .avatar_history
                                .iter()
                                .any(|e| e.photo_id == p.photo_id)
                            {
                                self.state.avatar_history.push(p);
                            }
                        }
                    } else {
                        self.state.avatar_history = photos;
                    }
                }
                AppEvent::AvatarHistoryFailed(err) => {
                    self.state.avatar_history_loading = false;
                    self.state.avatar_history_busy = false;
                    if !err.trim().is_empty() {
                        self.state.avatar_history_error = Some(err.clone());
                        self.state.show_toast(err, true);
                    }
                }
                AppEvent::AvatarHistoryDeleted(photo_ids) => {
                    self.state.avatar_history_busy = false;
                    let deleted: HashSet<String> = photo_ids.into_iter().collect();
                    self.state
                        .avatar_history
                        .retain(|item| !deleted.contains(&item.photo_id));
                }
                AppEvent::AvatarHistoryActionFinished => {
                    self.state.avatar_history_busy = false;
                    self.state.avatar_history_upload_path = None;
                }
                AppEvent::LinkedDevicesLoaded(resp) => {
                    self.state.linked_devices = Some(resp);
                }
                AppEvent::AutoRepliesLoaded(items) => {
                    self.state.auto_replies = items;
                }
                AppEvent::BlockedUsersPageLoaded {
                    users,
                    page,
                    has_more,
                } => {
                    self.state.blocked_users_page = page;
                    self.state.blocked_users_has_more = has_more;
                    if page <= 1 {
                        self.state.blocked_users = users;
                    } else {
                        for u in users {
                            if !self.state.blocked_users.iter().any(|e| e.uid == u.uid) {
                                self.state.blocked_users.push(u);
                            }
                        }
                    }
                }
                AppEvent::BlockedGroupMembersPageLoaded {
                    group_id,
                    members,
                    has_more,
                    append,
                } => {
                    self.state
                        .blocked_group_members_has_more
                        .insert(group_id.clone(), has_more);
                    if let ModalKind::GroupManagement {
                        group_id: gid,
                        blocked_loading,
                        blocked,
                        ..
                    } = &mut self.state.modal
                        && *gid == group_id
                    {
                        *blocked_loading = false;
                        if append {
                            for m in members {
                                if !blocked.iter().any(|e| e.id == m.id) {
                                    blocked.push(m);
                                }
                            }
                        } else {
                            *blocked = members;
                        }
                    }
                }
                AppEvent::GroupInvitationsAppended { items, has_more } => {
                    self.state.group_invitations_has_more = has_more;
                    for item in items {
                        if let Some(pos) = self
                            .state
                            .group_invitations
                            .iter()
                            .position(|e| e.group_id == item.group_id)
                        {
                            self.state.group_invitations[pos] = item;
                        } else {
                            self.state.group_invitations.push(item);
                        }
                    }
                }
                AppEvent::CloudTagsLoaded {
                    custom_tags,
                    message_tags,
                } => {
                    self.state.cloud_custom_tags = custom_tags;
                    self.state.cloud_message_tags = message_tags;
                }
                AppEvent::MediaStoreTagsLoaded(tags) => {
                    self.state.media_store_tags = tags;
                }
                AppEvent::CloudMessageTagUpdated { msg_id, tag } => {
                    if tag.trim().is_empty() {
                        self.state.cloud_message_tags.remove(&msg_id);
                    } else {
                        self.state.cloud_message_tags.insert(msg_id, tag);
                    }
                }
                AppEvent::TodosAppended {
                    items,
                    has_more,
                    scroll_id,
                } => {
                    self.state.todos_loading = false;
                    self.state.todo_has_more = has_more;
                    self.state.todo_scroll_id = scroll_id;
                    for item in items {
                        if !self.state.todos.iter().any(|e| e.id == item.id) {
                            self.state.todos.push(item);
                        }
                    }
                }
                AppEvent::TodoDetailLoaded(todo) => {
                    if let Some(pos) = self.state.todos.iter().position(|t| t.id == todo.id) {
                        self.state.todos[pos] = todo;
                    } else {
                        self.state.todos.push(todo);
                    }
                }
                AppEvent::TodoCommentsLoaded { todo_id, comments } => {
                    self.state.todo_comments.insert(todo_id, comments);
                }
                AppEvent::CacheCategoryStatsLoaded(stats) => {
                    self.state.cache_size_bytes = stats.images_video_bytes
                        + stats.stickers_bytes
                        + stats.voice_bytes
                        + stats.other_bytes;
                    self.state.cache_category_stats = stats;
                    self.state.invalidate_cached_media_path(None);
                }
                AppEvent::IncomingVoipCall(call) => {
                    if !self.state.voip.in_call {
                        let now_ms = Utc::now().timestamp_millis();
                        let call_thread = if let Some(gid) =
                            call.group_id.as_deref().map(str::trim).filter(|s| !s.is_empty())
                        {
                            Some(ThreadKey::group(gid.to_string()))
                        } else {
                            let peer = call
                                .caller_id
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .unwrap_or(call.uid.trim());
                            (!peer.is_empty()).then(|| ThreadKey::user(peer.to_string()))
                        };
                        let hidden_locked = call_thread
                            .as_ref()
                            .is_some_and(|tk| self.state.is_thread_hidden_locked(tk, now_ms));
                        self.incoming_call_received_ms = Some(now_ms);
                        self.incoming_call_muted = false;
                        self.state.incoming_call = Some(call.clone());
                        if !self.state.app_lock.locked && !hidden_locked {
                            if !matches!(
                                self.state.modal,
                                ModalKind::None | ModalKind::IncomingCall(_)
                            ) {
                                self.close_active_modal(ctx);
                            }
                            self.state.modal = ModalKind::IncomingCall(call);
                        }
                    }
                }
                AppEvent::VoipCallUpdated(call) => {
                    let action_lower = call.action.trim().to_ascii_lowercase();
                    let is_dismiss_incoming = matches!(
                        action_lower.as_str(),
                        "end"
                            | "ended"
                            | "cancel"
                            | "reject"
                            | "timeout"
                            | "hangup"
                            | "missed"
                            | "finish"
                            | "finished"
                            | "busy"
                            | "decline"
                            | "answer"
                            | "accept"
                            | "connect"
                            | "join"
                    ) || action_lower.contains("cancel")
                        || action_lower.contains("reject")
                        || action_lower.contains("timeout")
                        || action_lower.contains("hangup")
                        || action_lower.contains("missed")
                        || action_lower.contains("finish")
                        || action_lower.contains("busy")
                        || action_lower.contains("decline")
                        || action_lower.contains("answer")
                        || action_lower.contains("accept")
                        || action_lower.contains("connect")
                        || action_lower.contains("join")
                        || action_lower
                            .split(|c: char| !c.is_ascii_alphanumeric())
                            .any(|tok| matches!(tok, "end" | "ended"));
                    let is_ringback = action_lower.contains("ringback")
                        || action_lower.contains("ring_ring")
                        || action_lower.contains("ringring");
                    let my_uid = self.state.self_uid.as_str();
                    let is_self_outgoing = !my_uid.is_empty()
                        && (call
                            .caller_id
                            .as_deref()
                            .is_some_and(|c| !c.trim().is_empty() && c.trim() == my_uid)
                            || (call.caller_id.is_none()
                                && call.uid.trim() == my_uid
                                && call
                                    .callee_id
                                    .as_deref()
                                    .is_some_and(|c| !c.trim().is_empty() && c.trim() != my_uid)));
                    if is_dismiss_incoming {
                        let matches_incoming = self.state.incoming_call.as_ref().is_some_and(|cur| {
                            match (call.call_id.as_deref(), cur.call_id.as_deref()) {
                                (Some(a), Some(b)) => a == b,
                                (None, None) => true,
                                _ => false,
                            }
                        });
                        if matches_incoming {
                            self.state.incoming_call = None;
                            self.incoming_call_received_ms = None;
                            self.incoming_call_muted = false;
                        }
                        let matches_modal = match &self.state.modal {
                            ModalKind::IncomingCall(cur) => {
                                match (call.call_id.as_deref(), cur.call_id.as_deref()) {
                                    (Some(a), Some(b)) => a == b,
                                    (None, None) => true,
                                    _ => false,
                                }
                            }
                            _ => false,
                        };
                        if matches_modal {
                            self.close_active_modal(ctx);
                        }
                    } else if !self.state.voip.in_call && !is_ringback && !is_self_outgoing {
                        let is_new_call = self.state.incoming_call.as_ref().is_none_or(|cur| {
                            call.call_id.is_some() && cur.call_id != call.call_id
                        });
                        if is_new_call {
                            self.incoming_call_received_ms = Some(Utc::now().timestamp_millis());
                            self.incoming_call_muted = false;
                        }
                        self.state.incoming_call = Some(call.clone());
                        if !self.state.app_lock.locked
                            && let ModalKind::IncomingCall(cur) = &mut self.state.modal
                        {
                            *cur = call;
                        }
                    }
                }
                AppEvent::AudioInputDevicesLoaded(devices) => {
                    self.state.audio_input_devices = devices;
                }
                AppEvent::DraftsRichLoaded(map) => {
                    for (thread, (text, styles, mentions, urgency)) in map {
                        let snap = (text.clone(), styles.clone(), mentions.clone(), urgency);
                        let is_pending = self.popout_draft_pending.contains_key(&thread)
                            || self
                                .main_draft_pending
                                .as_ref()
                                .is_some_and(|(t, _)| t == &thread);
                        if is_pending {
                            continue;
                        }
                        let draft = self.state.drafts.entry(thread.clone()).or_default();
                        draft.text = text;
                        draft.text_styles = styles;
                        draft.mentions = mentions;
                        draft.urgency = urgency;
                        self.last_persisted_drafts
                            .insert(thread.clone(), snap.clone());
                        if self.popout_draft_seen.contains_key(&thread) {
                            self.popout_draft_seen.insert(thread.clone(), snap.clone());
                        }
                        if self.main_draft_thread.as_ref() == Some(&thread) {
                            self.main_draft_seen = Some(snap);
                        }
                    }
                }
                AppEvent::QrDecodedResult {
                    text,
                    group_preview,
                } => {
                    if let Some(preview) = group_preview {
                        self.state.modal = ModalKind::JoinGroupByLink {
                            link_input: text,
                            loading: false,
                            preview: Some(preview),
                            error: None,
                        };
                    } else if let Some(group_link) = platform::normalize_group_invite_link(&text) {
                        ui::open_group_invite_link_in_app(&mut self.state, &self.runtime, group_link);
                        ctx.request_repaint();
                    } else if let Some((id, phone, username)) = parse_zalo_qr_uri_target(&text) {
                        self.runtime.send(UiCommand::ResolveZaloUriTarget {
                            id,
                            phone,
                            username,
                        });
                    } else if text.starts_with("http://") || text.starts_with("https://") {
                        let lang = self.state.settings.ui_language.clone();
                        self.state.show_toast(
                            format!("{}: {text}", crate::i18n::tr(&lang, "Đã quét mã QR")),
                            false,
                        );
                        ctx.open_url(egui::OpenUrl::new_tab(text));
                    } else {
                        let lang = self.state.settings.ui_language.clone();
                        let copied_msg = format!(
                            "{}: {text}",
                            crate::i18n::tr(&lang, "Đã sao chép nội dung QR")
                        );
                        let failed_msg =
                            crate::i18n::tr(&lang, "Không thể sao chép nội dung mã QR.");
                        ui::right_drawer::copy_text_to_clipboard(
                            &mut self.state,
                            &text,
                            &copied_msg,
                            failed_msg,
                        );
                    }
                }
                AppEvent::PopoutThreadRequested(thread) => {
                    let now_ms = Utc::now().timestamp_millis();
                    if !self.state.app_lock.locked && !self.is_thread_locked_hidden(&thread, now_ms)
                    {
                        self.tracked_popout_threads.insert(thread.clone());
                        self.state.open_popout_thread(thread);
                    } else if !self.state.is_hidden_unlocked(now_ms) {
                        self.enforce_hidden_lock_state(ctx, now_ms);
                    }
                }
                AppEvent::BackupImported {
                    restored_messages,
                    restored_conversations,
                } => {
                    let lang = self.state.settings.ui_language.clone();
                    self.state.show_toast(
                        crate::i18n::tr(
                            &lang,
                            "Đã khôi phục {messages} tin nhắn trong {conversations} hội thoại.",
                        )
                        .replace("{messages}", &restored_messages.to_string())
                        .replace("{conversations}", &restored_conversations.to_string()),
                        false,
                    );
                }
                AppEvent::SupportCountriesLoaded { often, all } => {
                    self.state.password_login.often_countries = often;
                    self.state.password_login.all_countries = all;
                }
                AppEvent::LoginCaptchaReady {
                    token,
                    image_bytes,
                    expires_at_ms,
                } => {
                    self.state.password_login.captcha_loading = false;
                    self.state.password_login.captcha_token = token;
                    self.state.password_login.captcha_expires_at_ms = expires_at_ms;
                    self.state.password_login.captcha_text.clear();
                    if let Some((w, h, rgba)) = decode_rgba_image(&image_bytes, 400) {
                        let color_img = color_image_from_rgba(w, h, &rgba);
                        let handle =
                            ctx.load_texture("login_captcha", color_img, TextureOptions::LINEAR);
                        self.state.password_login.captcha_texture = Some(handle);
                    } else {
                        self.state.password_login.captcha_texture = None;
                        self.state.password_login.error_message = Some(
                            crate::i18n::tr(
                                &self.state.settings.ui_language,
                                "Không giải mã được ảnh mã xác nhận.",
                            )
                            .to_string(),
                        );
                    }
                }
                AppEvent::LoginCaptchaError(msg) => {
                    self.state.password_login.captcha_loading = false;
                    self.state.password_login.error_message = Some(msg);
                }
                AppEvent::PasswordLoginSecurityQuestion(challenge) => {
                    self.state.password_login.submitting = false;
                    self.state.password_login.error_message = None;
                    self.state.password_login.security_question = Some(challenge);
                    self.state.password_login.selected_answers.clear();
                    self.state.password_login.question_received_ms = Utc::now().timestamp_millis();
                }
                AppEvent::PasswordLoginFailed {
                    error_code: _,
                    message,
                    reload_captcha,
                    require_qr,
                } => {
                    self.state.password_login.submitting = false;
                    self.state.password_login.security_question = None;
                    self.state.password_login.selected_answers.clear();
                    self.state.password_login.error_message = Some(message.clone());
                    self.state.password_login.failure_count =
                        self.state.password_login.failure_count.saturating_add(1);
                    if reload_captcha {
                        self.state.password_login.captcha_loading = true;
                        self.state.password_login.captcha_text.clear();
                    }
                    if require_qr || self.state.password_login.failure_count >= 3 {
                        self.state.password_login.failure_count = 0;
                        self.state.password_login.method = LoginMethod::Qr;
                        self.state.password_login.error_message = None;
                        let toast_msg = if message.trim().is_empty() {
                            crate::i18n::tr(
                                &self.state.settings.ui_language,
                                "Vui lòng quét mã QR để đăng nhập.",
                            )
                            .to_string()
                        } else {
                            message
                        };
                        self.state.show_toast(toast_msg, true);
                        self.runtime.send(UiCommand::SwitchLoginMethod(LoginMethod::Qr));
                    }
                }
                AppEvent::RecentLoginInfoLoaded {
                    phone,
                    country_iso,
                    country_code,
                } => {
                    if self.state.password_login.phone.trim().is_empty()
                        && let Some(p) = phone
                        && !p.trim().is_empty()
                    {
                        self.state.password_login.phone = p;
                    }
                    if !country_iso.trim().is_empty() {
                        self.state.password_login.country_iso = country_iso;
                    }
                    if !country_code.trim().is_empty() {
                        self.state.password_login.country_code = country_code;
                    }
                }
                AppEvent::VideoVolumeUpdated(vol) => {
                    if let Some(vp) = &mut self.state.video_player {
                        vp.volume = vol;
                        if vol > 0.01 {
                            vp.pre_mute_volume = vol;
                        }
                    }
                }
                AppEvent::VideoSpeedUpdated(speed) => {
                    if let Some(vp) = &mut self.state.video_player {
                        vp.playback_speed = speed;
                    }
                }
                AppEvent::DocumentPreviewMetaLoaded(meta) => {
                    self.state.doc_preview_meta = meta;
                }
                AppEvent::PdfPageRendered {
                    path: _,
                    page_index,
                    page_count,
                    width,
                    height,
                    rgba,
                } => {
                    if !matches!(self.state.modal, ModalKind::DocumentPreview { .. }) {
                        continue;
                    }
                    let expected = (width as usize)
                        .saturating_mul(height as usize)
                        .saturating_mul(4);
                    if width > 0 && height > 0 && rgba.len() == expected {
                        let img = color_image_from_rgba(width as usize, height as usize, &rgba);
                        let handle =
                            ctx.load_texture("doc_pdf_page", img, TextureOptions::LINEAR);
                        self.state
                            .doc_preview_state
                            .pdf_page_textures
                            .insert(page_index as usize, handle.clone());
                        self.state.pdf_preview_texture = Some(handle);
                    }
                    self.state.doc_preview_meta.pdf_current_page = page_index;
                    self.state.doc_preview_meta.pdf_page_count = page_count;
                    self.state.doc_preview_meta.pdf_loading = false;
                    self.state.doc_preview_meta.pdf_error = None;
                }
                AppEvent::PdfRenderError { doc_gen, error } => {
                    if !matches!(self.state.modal, ModalKind::DocumentPreview { .. })
                        || doc_gen < self.state.doc_preview_gen
                        || self
                            .doc_preview_runtime_gen
                            .is_some_and(|cur| cur != doc_gen)
                    {
                        continue;
                    }
                    self.doc_preview_runtime_gen = Some(doc_gen);
                    self.state.doc_preview_meta.pdf_loading = false;
                    self.state.doc_preview_meta.pdf_error = Some(error);
                }
                AppEvent::AppLockStateLoaded {
                    enabled,
                    locked,
                    timeout_mins,
                } => {
                    self.app_lock_state_loaded = true;
                    self.state.app_lock.enabled = enabled;
                    self.state.app_lock.locked = locked;
                    self.state.app_lock.timeout_mins = timeout_mins;
                    self.state.settings.app_lock_timeout_mins = timeout_mins;
                    self.state.app_lock.unlock_input.clear();
                    self.state.app_lock.unlock_error = None;
                    self.state.app_lock.last_activity_ms = Utc::now().timestamp_millis();
                    if locked {
                        self.cleanup_on_app_lock(ctx);
                    }
                    ctx.data_mut(|d| d.remove_temp::<bool>(egui::Id::unique("app_lock_autofocused")));
                }
                AppEvent::AppLockUnlockResult { ok, error } => {
                    if ok {
                        self.state.app_lock.locked = false;
                        self.state.app_lock.unlock_input.clear();
                        self.state.app_lock.unlock_error = None;
                        self.state.app_lock.last_activity_ms = Utc::now().timestamp_millis();
                        self.reload_active_thread_if_evicted();
                    } else {
                        self.state.app_lock.unlock_error = error.or_else(|| {
                            Some(
                                crate::i18n::tr(
                                    &self.state.settings.ui_language,
                                    "Mật khẩu khóa không đúng.",
                                )
                                .to_string(),
                            )
                        });
                    }
                    ctx.data_mut(|d| d.remove_temp::<bool>(egui::Id::unique("app_lock_autofocused")));
                }
                AppEvent::SavedAccountsLoaded {
                    active_uid,
                    accounts,
                } => {
                    self.state.account_switch.active_uid = active_uid;
                    self.state.account_switch.accounts = accounts;
                }
                AppEvent::AccountSwitchStarted => {
                    self.close_all_popout_threads_impl(ctx, false);
                    self.main_draft_thread = None;
                    self.main_draft_seen = None;
                    self.main_draft_pending = None;
                    self.last_persisted_drafts.clear();
                    self.main_window_active = false;
                    self.last_raw_focused = false;
                    self.last_user_activity_ms = Utc::now().timestamp_millis();
                    self.dirty_threads_while_hidden = false;
                    self.last_ping_active_foreground = None;
                    self.ping_active_first_sent = false;
                    self.state.account_switch.switching = true;
                    self.state.reset_for_logout();
                    self.state.bump_conversations_rev();
                    self.pending_toast_actions.clear();
                    self.spell_check_pending = None;
                    self.last_spell_seen = None;
                    self.incoming_call_received_ms = None;
                    self.incoming_call_muted = false;
                    self.doc_preview_runtime_gen = None;
                }
                AppEvent::SwitchAccountFinished { ok: _ } => {
                    self.state.account_switch.switching = false;
                }
                AppEvent::CatalogsLoaded {
                    catalogs,
                    registered,
                } => {
                    self.state.catalog_mgr.catalogs = catalogs;
                    self.state.catalog_mgr.registered = registered;
                    self.state.catalog_mgr.loading = false;
                    self.state.catalog_mgr.error = None;
                    let selected_valid = self
                        .state
                        .catalog_mgr
                        .selected_catalog_id
                        .as_deref()
                        .is_some_and(|sid| {
                            self.state
                                .catalog_mgr
                                .catalogs
                                .iter()
                                .any(|c| c.catalog_id == sid)
                        });
                    if !selected_valid {
                        self.state.catalog_mgr.selected_catalog_id = self
                            .state
                            .catalog_mgr
                            .catalogs
                            .first()
                            .map(|c| c.catalog_id.clone());
                    }
                    if let Some(cid) = self.state.catalog_mgr.selected_catalog_id.clone()
                        && !self
                            .state
                            .catalog_mgr
                            .products_by_catalog
                            .contains_key(&cid)
                    {
                        self.state.catalog_mgr.loading = true;
                        self.runtime.send(UiCommand::LoadCatalogProducts(cid));
                    }
                }
                AppEvent::CatalogProductsLoaded {
                    catalog_id,
                    products,
                } => {
                    self.state
                        .catalog_mgr
                        .products_by_catalog
                        .insert(catalog_id, products);
                    self.state.catalog_mgr.loading = false;
                }
                AppEvent::CatalogOperationResult { ok, message } => {
                    self.state.catalog_mgr.loading = false;
                    if ok {
                        self.state.catalog_mgr.error = None;
                        if !message.trim().is_empty() {
                            self.state.show_toast(message, false);
                        }
                    } else {
                        let msg = if message.trim().is_empty() {
                            crate::i18n::tr(
                                &self.state.settings.ui_language,
                                "Thao tác danh mục thất bại.",
                            )
                            .to_string()
                        } else {
                            message
                        };
                        self.state.catalog_mgr.error = Some(msg.clone());
                        self.state.show_toast(msg, true);
                    }
                }
                AppEvent::BroadcastProgress {
                    done,
                    total,
                    finished,
                    error,
                } => {
                    self.state.broadcast_composer.sent_done = done;
                    self.state.broadcast_composer.sent_total = total;
                    self.state.broadcast_composer.sending = !finished;
                    if let Some(err) = error
                        && !err.trim().is_empty()
                    {
                        self.state.broadcast_composer.errors.push(err);
                    }
                    if finished {
                        let err_count = self.state.broadcast_composer.errors.len();
                        let lang = self.state.settings.ui_language.clone();
                        if err_count == 0 {
                            self.state.show_toast(
                                crate::i18n::tr(&lang, "Đã gửi tin nhắn hàng loạt ({done}/{total}).")
                                    .replace("{done}", &done.to_string())
                                    .replace("{total}", &total.to_string()),
                                false,
                            );
                        } else {
                            self.state.show_toast(
                                crate::i18n::tr(
                                    &lang,
                                    "Đã gửi {done}/{total} cuộc trò chuyện ({errors} lỗi).",
                                )
                                .replace("{done}", &done.to_string())
                                .replace("{total}", &total.to_string())
                                .replace("{errors}", &err_count.to_string()),
                                true,
                            );
                        }
                    }
                }
                AppEvent::ScheduledMessagesLoaded(items) => {
                    self.state.scheduled_msgs.items = items;
                    self.state.scheduled_msgs.loading = false;
                }
                AppEvent::CommunityQuotaLoaded(q) => {
                    self.state.community_quota = Some(q);
                }
                AppEvent::TranslateSettingLoaded(setting) => {
                    let key = AppState::thread_map_key(
                        &setting.thread_id,
                        ThreadKey::from_db(&setting.thread_id, setting.thread_type).thread_type,
                    );
                    self.state.translate_settings_by_thread.insert(key, setting);
                }
                AppEvent::RollbackTranslateSetting { thread, prev } => {
                    let key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
                    self.state.translate_settings_by_thread.insert(key, prev);
                }
                AppEvent::AccountSecurityLoaded {
                    has_password,
                    tfa_enabled,
                } => {
                    self.state.account_has_password = has_password;
                    self.state.account_tfa_enabled = tfa_enabled;
                    if let ModalKind::ChangePassword {
                        has_password: modal_has_pw,
                        tfa_enabled: modal_tfa,
                        ..
                    } = &mut self.state.modal
                    {
                        *modal_has_pw = has_password;
                        if let Some(tfa) = tfa_enabled {
                            *modal_tfa = tfa;
                        }
                    }
                }
                AppEvent::PasswordChangeResult { ok, message } => {
                    let mut modal_handled = false;
                    let lang = self.state.settings.ui_language.clone();
                    if let ModalKind::ChangePassword {
                        submitting,
                        error,
                        ..
                    } = &mut self.state.modal
                    {
                        modal_handled = true;
                        *submitting = false;
                        if ok {
                            self.state.modal = ModalKind::None;
                        } else {
                            let err = if message.trim().is_empty() {
                                crate::i18n::tr(&lang, "Không thể cập nhật mật khẩu.").to_string()
                            } else {
                                message.clone()
                            };
                            *error = Some(err);
                        }
                    }
                    if ok {
                        let msg = if message.trim().is_empty() {
                            crate::i18n::tr(&lang, "Đã cập nhật mật khẩu thành công.").to_string()
                        } else {
                            message
                        };
                        self.state.show_toast(msg, false);
                    } else if !modal_handled && !message.trim().is_empty() {
                        self.state.show_toast(message, true);
                    }
                }
                AppEvent::ClientUpdateChecked { info, manual } => {
                    let lang = self.state.settings.ui_language.clone();
                    if info.has_update {
                        self.state.update_banner_dismissed = false;
                    }
                    if manual {
                        let msg = if info.has_update {
                            let ver = if !info.update_version_text.trim().is_empty() {
                                info.update_version_text.trim()
                            } else {
                                info.update_version.trim()
                            };
                            if ver.is_empty() {
                                crate::i18n::tr(&lang, "Đã có phiên bản mới.").to_string()
                            } else {
                                format!(
                                    "{} ({ver}).",
                                    crate::i18n::tr(&lang, "Đã có phiên bản mới")
                                )
                            }
                        } else {
                            format!(
                                "{} (v{}).",
                                crate::i18n::tr(&lang, "Bạn đang sử dụng phiên bản mới nhất"),
                                env!("CARGO_PKG_VERSION")
                            )
                        };
                        self.state.show_toast(msg, false);
                    }
                    self.state.client_update_info = Some(info);
                }
                AppEvent::WebcamDevicesLoaded(devices) => {
                    let prev_idx = self.state.webcam_state.selected_device_idx;
                    let prev_name = self
                        .state
                        .webcam_state
                        .devices
                        .iter()
                        .find(|(idx, _)| *idx == prev_idx)
                        .map(|(_, name)| name.clone());
                    let next_idx = prev_name
                        .as_deref()
                        .and_then(|name| {
                            devices
                                .iter()
                                .find(|(idx, n)| *idx == prev_idx && n == name)
                                .or_else(|| devices.iter().find(|(_, n)| n == name))
                                .map(|(idx, _)| *idx)
                        })
                        .or_else(|| {
                            devices
                                .iter()
                                .find(|(idx, _)| *idx == prev_idx)
                                .map(|(idx, _)| *idx)
                        })
                        .or_else(|| devices.first().map(|(idx, _)| *idx))
                        .unwrap_or(0);
                    self.state.webcam_state.devices = devices;
                    self.state.webcam_state.selected_device_idx = next_idx;
                }
                AppEvent::WebcamFrameReady {
                    width,
                    height,
                    rgba,
                    recording,
                    elapsed_ms,
                } => {
                    let expected = (width as usize)
                        .saturating_mul(height as usize)
                        .saturating_mul(4);
                    if width > 0 && height > 0 && rgba.len() == expected {
                        let img = color_image_from_rgba(width as usize, height as usize, &rgba);
                        if let Some(tex) = &mut self.state.webcam_preview_texture {
                            tex.set(img, TextureOptions::LINEAR);
                        } else {
                            self.state.webcam_preview_texture = Some(ctx.load_texture(
                                "webcam_live_frame",
                                img,
                                TextureOptions::LINEAR,
                            ));
                        }
                    }
                    self.state.webcam_state.active = true;
                    self.state.webcam_state.recording = recording;
                    self.state.webcam_state.elapsed_ms = elapsed_ms;
                }
                AppEvent::WebcamCaptureError(err) => {
                    self.state.webcam_state.active = false;
                    self.state.webcam_state.recording = false;
                    self.state.webcam_state.error = Some(err);
                }
                AppEvent::WebcamCapturedAttachment {
                    thread,
                    path,
                    filename: _,
                } => {
                    if let Some(t) = thread {
                        self.state.add_pending_files_for_thread(&t, vec![path]);
                    } else {
                        self.state.add_pending_file(path);
                    }
                    if matches!(self.state.modal, ModalKind::WebcamCapture { .. }) {
                        self.state.modal = ModalKind::None;
                    }
                    self.state.webcam_state.active = false;
                    self.state.webcam_state.recording = false;
                    self.state.webcam_preview_texture = None;
                    self.runtime.send(UiCommand::StopWebcamSession);
                }
                AppEvent::CustomStickersLoaded(items) => {
                    self.state.reconcile_custom_stickers(items);
                }
                AppEvent::SpellCheckResult {
                    thread,
                    text,
                    spans,
                } => {
                    let matches_current_draft = self
                        .state
                        .drafts
                        .get(&thread)
                        .is_some_and(|d| d.text == text);
                    let current_already_valid = self
                        .state
                        .spell_check
                        .checked_thread
                        .as_ref()
                        .and_then(|t| self.state.drafts.get(t))
                        .is_some_and(|d| d.text == self.state.spell_check.checked_text);
                    if matches_current_draft || !current_already_valid {
                        self.state.spell_check = SpellCheckState {
                            checked_thread: Some(thread),
                            checked_text: text,
                            spans,
                        };
                    }
                }
                AppEvent::OcrFinished { label, text, error } => {
                    let was_loading = self.state.ocr_state.loading;
                    self.state.ocr_state.loading = false;
                    self.state.ocr_state.source_label = label;
                    self.state.ocr_state.text = text;
                    self.state.ocr_state.error = error;
                    if (was_loading && matches!(self.state.modal, ModalKind::None))
                        || matches!(self.state.modal, ModalKind::OcrResult)
                    {
                        self.state.modal = ModalKind::OcrResult;
                    }
                }
                AppEvent::BankListLoaded(banks) => {
                    self.state.bank_transfer.banks = banks;
                    self.state.bank_transfer.loading = false;
                }
                AppEvent::BankCardsLoaded(cards) => {
                    self.state.bank_transfer.cards = cards;
                    self.state.bank_transfer.loading = false;
                }
                AppEvent::EmojiStatusLoaded { configs, statuses } => {
                    self.state.emoji_status_configs.clear();
                    for cfg in configs {
                        if !cfg.id.is_empty() {
                            self.state.emoji_status_configs.insert(cfg.id.clone(), cfg);
                        }
                    }
                    self.state.emoji_statuses.clear();
                    for st in statuses {
                        if !st.owner_id.is_empty() {
                            self.state.emoji_statuses.insert(st.owner_id.clone(), st);
                        }
                    }
                }
                AppEvent::EmojiStatusUpdated { act, status } => {
                    if act.eq_ignore_ascii_case("delete") {
                        self.state.emoji_statuses.remove(&status.owner_id);
                    } else if !status.owner_id.is_empty() {
                        self.state
                            .emoji_statuses
                            .insert(status.owner_id.clone(), status);
                    }
                }
                AppEvent::TransferItemUpdated(item) => {
                    let key = item.key.clone();
                    if item.finished || item.error.is_some() {
                        self.state.transfer_progress.remove(&key);
                        if item.finished
                            && item.error.is_none()
                            && !self.state.cached_media_file_paths.is_empty()
                        {
                            self.state.invalidate_negative_cached_media_paths();
                        }
                    } else {
                        self.state.transfer_progress.insert(
                            key.clone(),
                            (
                                item.progress,
                                item.done_bytes,
                                item.total_bytes.unwrap_or(0),
                            ),
                        );
                    }
                    self.state.transfer_items.insert(key, item);
                }
                AppEvent::MyDocumentsLoaded(items) => {
                    self.state.my_documents.loading = false;
                    self.state.my_documents.items = items;
                }
                AppEvent::WindowsRecentFilesLoaded(files) => {
                    self.state.windows_recent_files = files;
                }
                AppEvent::MessageEffectTriggered(eff) => {
                    self.state.active_message_effect = Some(eff);
                }
                AppEvent::IncomingFriendRequestsLoaded(items) => {
                    self.state.incoming_friend_requests = items;
                }
                AppEvent::SystemProxyDetected(proxy_opt) => {
                    let next_proxy = proxy_opt.unwrap_or_default();
                    self.state.settings.proxy_url = next_proxy.clone();
                    if !self.state.login_proxy_open {
                        self.state.login_proxy_input = next_proxy.clone();
                    }
                    let lang = self.state.settings.ui_language.clone();
                    if next_proxy.is_empty() {
                        self.state.show_toast(
                            crate::i18n::tr(
                                &lang,
                                "Không phát hiện proxy hệ thống; đã chuyển về kết nối trực tiếp.",
                            ),
                            false,
                        );
                    } else {
                        self.state.show_toast(
                            format!(
                                "{}: {next_proxy}",
                                crate::i18n::tr(&lang, "Đã phát hiện proxy hệ thống")
                            ),
                            false,
                        );
                    }
                }
                AppEvent::DatabaseCompacted { new_size_bytes } => {
                    let size_mb = (new_size_bytes as f64) / (1024.0 * 1024.0);
                    let lang = self.state.settings.ui_language.clone();
                    self.state.show_toast(
                        format!(
                            "{} ({size_mb:.2} MB).",
                            crate::i18n::tr(&lang, "Đã tối ưu hóa cơ sở dữ liệu")
                        ),
                        false,
                    );
                }
                AppEvent::VoiceTranscriptsHydrated(entries) => {
                    for (key, text) in entries {
                        match self.state.voice_transcripts.entry(key) {
                            std::collections::hash_map::Entry::Occupied(mut e) => {
                                if !e.get().1 {
                                    *e.get_mut() = (text, false);
                                }
                            }
                            std::collections::hash_map::Entry::Vacant(e) => {
                                e.insert((text, false));
                            }
                        }
                    }
                }
                AppEvent::MessageTranslationsHydrated(entries) => {
                    let preferred_lang = self.state.settings.translate_target_lang.clone();
                    for (msg_id, target_lang, translated_text) in entries {
                        if target_lang == preferred_lang
                            || !self.state.translated_messages.contains_key(&msg_id)
                        {
                            self.state
                                .translated_messages
                                .insert(msg_id, (translated_text, false));
                        }
                    }
                }
                AppEvent::DocumentPreviewPageScaledReady {
                    doc_gen,
                    page_index,
                    zoom,
                    width,
                    height,
                    rgba,
                } => {
                    if !matches!(self.state.modal, ModalKind::DocumentPreview { .. })
                        || doc_gen < self.state.doc_preview_gen
                        || self
                            .doc_preview_runtime_gen
                            .is_some_and(|cur| cur != doc_gen)
                    {
                        continue;
                    }
                    self.doc_preview_runtime_gen = Some(doc_gen);
                    let expected = (width as usize)
                        .saturating_mul(height as usize)
                        .saturating_mul(4);
                    if width > 0 && height > 0 && rgba.len() == expected {
                        let img = color_image_from_rgba(width as usize, height as usize, &rgba);
                        let handle = ctx.load_texture(
                            format!("doc_pdf_page_{page_index}_{zoom:.2}"),
                            img,
                            TextureOptions::LINEAR,
                        );
                        if self.state.doc_preview_meta.pdf_current_page as usize == page_index {
                            self.state.pdf_preview_texture = Some(handle.clone());
                        }
                        self.state
                            .doc_preview_state
                            .pdf_page_textures
                            .insert(page_index, handle);
                        self.state
                            .doc_preview_state
                            .per_page_scale
                            .insert(page_index, zoom);
                        self.state.doc_preview_state.rendered_scale = zoom;
                    }
                    self.state.doc_preview_meta.pdf_loading = false;
                    self.state.doc_preview_meta.pdf_error = None;
                }
                AppEvent::ZaloUriTargetResolved(thread_opt) => {
                    if let Some(thread) = thread_opt {
                        let now_ms = Utc::now().timestamp_millis();
                        if self.is_thread_locked_hidden(&thread, now_ms) {
                            self.enforce_hidden_lock_state(ctx, now_ms);
                            let lang = self.state.settings.ui_language.clone();
                            self.state.show_toast(
                                crate::i18n::tr(
                                    &lang,
                                    "Cuộc trò chuyện này đang được ẩn. Vui lòng mở khóa tin ẩn để xem.",
                                ),
                                true,
                            );
                        } else {
                            self.state.modal = ModalKind::None;
                            self.state.clear_transient_chat_state();
                            self.state.nav_tab = NavTab::Messages;
                            self.state.selected_thread = Some(thread.clone());
                            self.state.scroll_to_selected_conv = true;
                            self.runtime.send(UiCommand::SelectConversation(thread));
                        }
                    } else {
                        let lang = self.state.settings.ui_language.clone();
                        self.state.show_toast(
                            crate::i18n::tr(
                                &lang,
                                "Không tìm thấy cuộc trò chuyện từ liên kết Zalo.",
                            ),
                            true,
                        );
                    }
                }
                AppEvent::WsCriticalError(msg_opt) => {
                    if let Some(msg) = msg_opt
                        && !msg.trim().is_empty()
                    {
                        self.state.ws_status = WsConnectionStatus::Disconnected;
                        self.state.show_toast(msg, true);
                    }
                }
                AppEvent::BankTransferLoadFailed(err) => {
                    self.state.bank_transfer.loading = false;
                    self.state.bank_transfer.error = Some(err);
                }
                AppEvent::TextFileAttachmentLoaded {
                    filename,
                    content,
                    thread,
                } => {
                    self.state.text_file_editor = Some(TextFileEditorState {
                        filename,
                        content,
                        target_thread: Some(thread),
                        source_path: None,
                    });
                    self.state.modal = ModalKind::TextFileEditor;
                    if self.focused_popout_thread.is_some()
                        || self.prev_focused_popout.is_some()
                        || self.hidden_to_tray
                        || ctx.input(|i| i.viewport().minimized.unwrap_or(false))
                    {
                        self.restore_and_focus_main_window(ctx);
                    }
                }
                AppEvent::ZaloUriRegisteredSynced(registered) => {
                    self.state.settings.zalo_uri_registered = registered;
                }
                AppEvent::QuickMessageSaved => {
                    self.state.quick_message_editor = QuickMessageEditorState::default();
                    let lang = self.state.settings.ui_language.clone();
                    self.state
                        .show_toast(crate::i18n::tr(&lang, "Đã lưu tin nhắn nhanh."), false);
                }
                AppEvent::ThreadNewerMessagesAppended {
                    thread,
                    messages,
                    has_more_newer,
                } => {
                    self.state.sync_failed_send_ids_for_thread(&messages);
                    self.state.invalidate_thread_attachment_cache(&thread.thread_id);
                    let key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
                    let had_messages = !messages.is_empty();
                    let list = self.state.messages_by_thread.entry(key.clone()).or_default();
                    for msg in messages {
                        if let Some(pos) = list
                            .iter()
                            .position(|existing| messages_match_id(existing, &msg))
                        {
                            list[pos] = msg;
                        } else {
                            list.push(msg);
                        }
                    }
                    list.sort_by(|a, b| a.ts.cmp(&b.ts).then_with(|| a.id.cmp(&b.id)));
                    if had_messages {
                        self.state.bump_thread_msg_rev(&key);
                    }
                    self.state
                        .thread_suppress_append_scroll
                        .insert(thread.clone());
                    if has_more_newer {
                        self.state.thread_has_newer_window.insert(thread);
                    } else {
                        self.state.thread_has_newer_window.remove(&thread);
                        self.state.thread_viewing_history.remove(&thread);
                    }
                    self.state.loading_history_thread = None;
                }
                AppEvent::VoipCallEnded { call_id } => {
                    let matches_incoming = self.state.incoming_call.as_ref().is_some_and(|cur| {
                        if call_id.is_empty() {
                            cur.call_id.is_none()
                        } else {
                            cur.call_id.as_deref() == Some(call_id.as_str())
                        }
                    });
                    if matches_incoming {
                        self.state.incoming_call = None;
                        self.incoming_call_received_ms = None;
                        self.incoming_call_muted = false;
                    }
                    let matches_modal = match &self.state.modal {
                        ModalKind::IncomingCall(cur) => {
                            if call_id.is_empty() {
                                cur.call_id.is_none()
                            } else {
                                cur.call_id.as_deref() == Some(call_id.as_str())
                            }
                        }
                        _ => false,
                    };
                    if matches_modal {
                        self.close_active_modal(ctx);
                    }
                    let matches_voip = if call_id.is_empty() {
                        !self.state.voip.in_call || self.state.voip.call_id.is_none()
                    } else {
                        self.state.voip.call_id.as_deref() == Some(call_id.as_str())
                    };
                    if matches_voip {
                        self.state.voip = VoipUiState::default();
                        ui::call_view::clear_call_textures(ctx);
                    }
                }
                AppEvent::VoipCallAnswered { call_id } => {
                    let matches_incoming = self.state.incoming_call.as_ref().is_some_and(|cur| {
                        if call_id.is_empty() {
                            cur.call_id.is_none()
                        } else {
                            cur.call_id.as_deref() == Some(call_id.as_str())
                        }
                    });
                    if matches_incoming {
                        self.state.incoming_call = None;
                        self.incoming_call_received_ms = None;
                        self.incoming_call_muted = false;
                    }
                    let matches_modal = match &self.state.modal {
                        ModalKind::IncomingCall(cur) => {
                            if call_id.is_empty() {
                                cur.call_id.is_none()
                            } else {
                                cur.call_id.as_deref() == Some(call_id.as_str())
                            }
                        }
                        _ => false,
                    };
                    if matches_modal {
                        self.close_active_modal(ctx);
                    }
                }
                AppEvent::OfflineQueueUpdated(count) => {
                    self.state.offline_queue_count = count;
                }
                AppEvent::StorageBreakdownLoaded(entries) => {
                    self.state.storage_breakdown = entries;
                    self.state.storage_breakdown_loading = false;
                }
                AppEvent::AudioOutputDevicesLoaded(devices) => {
                    self.state.audio_output_devices = devices;
                }
                AppEvent::InlineLinkPreviewLoaded { url, parsed } => {
                    self.state.inline_link_preview_requested.remove(&url);
                    if let Some(p) = parsed {
                        self.state.inline_link_previews.insert(url, p);
                    }
                }
                AppEvent::ConvListBannerUpdated(banner) => {
                    self.state.conv_list_banner = banner.map(|mut b| {
                        if self
                            .state
                            .conv_list_banner
                            .as_ref()
                            .is_some_and(|cur| cur.banner_id == b.banner_id && cur.dismissed)
                        {
                            b.dismissed = true;
                        }
                        b
                    });
                }
                AppEvent::GiphyCategoriesLoaded(cats) => {
                    self.state.giphy_categories = cats;
                }
                AppEvent::StickerSuggestKeywordsLoaded(keywords) => {
                    self.state.sticker_suggest_keywords = keywords;
                }
                AppEvent::ProductDetailLoaded {
                    catalog_id,
                    product,
                } => {
                    self.state.catalog_mgr.loading = false;
                    if let Ok(mut item) =
                        serde_json::from_value::<zalo_proto::models::ProductItem>(product)
                    {
                        if item.catalog_id.is_empty() {
                            item.catalog_id = catalog_id.clone();
                        }
                        let list = self
                            .state
                            .catalog_mgr
                            .products_by_catalog
                            .entry(catalog_id)
                            .or_default();
                        if !item.product_id.is_empty()
                            && let Some(pos) =
                                list.iter().position(|p| p.product_id == item.product_id)
                        {
                            list[pos] = item;
                        } else {
                            list.push(item);
                        }
                    }
                }
                AppEvent::ReminderDetailLoadedSingle(val) => {
                    let is_group_flag = val
                        .get("isGroup")
                        .or_else(|| val.get("is_group"))
                        .and_then(|v| {
                            v.as_bool()
                                .or_else(|| v.as_i64().map(|n| n != 0))
                                .or_else(|| {
                                    v.as_str().and_then(|s| {
                                        match s.trim().to_ascii_lowercase().as_str() {
                                            "1" | "true" => Some(true),
                                            "0" | "false" => Some(false),
                                            _ => None,
                                        }
                                    })
                                })
                        });
                    let thread_type_hint = val
                        .get("threadType")
                        .or_else(|| val.get("thread_type"))
                        .and_then(|v| {
                            v.as_i64()
                                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
                        });
                    let group_id = json_non_empty_id(&val, &["groupId", "group_id", "gid"]);
                    let user_id = json_non_empty_id(
                        &val,
                        &["userId", "user_id", "toId", "to_id", "peerId", "peer_id"],
                    );
                    let generic_thread_id = json_non_empty_id(&val, &["threadId", "thread_id"]);
                    let target_thread = match is_group_flag {
                        Some(true) => group_id
                            .or(generic_thread_id)
                            .or(user_id)
                            .map(ThreadKey::group),
                        Some(false) => user_id
                            .or(generic_thread_id)
                            .or(group_id)
                            .map(ThreadKey::user),
                        None => {
                            if let Some(gid) = group_id {
                                Some(ThreadKey::group(gid))
                            } else if let Some(uid) = user_id {
                                Some(ThreadKey::user(uid))
                            } else if let Some(tid) = generic_thread_id {
                                let is_group = match thread_type_hint {
                                    Some(1) => true,
                                    Some(0) => false,
                                    _ => self.state.groups.contains_key(&tid),
                                };
                                Some(if is_group {
                                    ThreadKey::group(tid)
                                } else {
                                    ThreadKey::user(tid)
                                })
                            } else {
                                None
                            }
                        }
                    };
                    if let Ok(item) =
                        serde_json::from_value::<zalo_proto::models::ReminderItem>(val)
                        && !item.id.is_empty()
                    {
                        let mut updated = false;
                        for list in self.state.reminders_by_thread.values_mut() {
                            if let Some(pos) = list.iter().position(|r| r.id == item.id) {
                                list[pos] = item.clone();
                                updated = true;
                            }
                        }
                        if !updated && let Some(thread) = target_thread {
                            let key =
                                AppState::thread_map_key(&thread.thread_id, thread.thread_type);
                            self.state
                                .reminders_by_thread
                                .entry(key)
                                .or_default()
                                .push(item);
                        }
                    }
                }
                AppEvent::CommunityMemberQuotaLoaded { group_id, info } => {
                    self.state
                        .community_quota_by_group
                        .insert(group_id, info.clone());
                    if let Ok(quota) =
                        serde_json::from_value::<zalo_proto::models::CommunityQuotaInfo>(info)
                    {
                        self.state.community_quota = Some(quota);
                    }
                }
                AppEvent::ImportantMessagesLoaded {
                    messages,
                    has_more,
                    append,
                    last_id,
                } => {
                    self.state.important_messages_loading = false;
                    self.state.important_messages_has_more = has_more;
                    self.state.important_messages_last_id = last_id;
                    if append {
                        for msg in messages {
                            if let Some(pos) =
                                self.state.important_messages.iter().position(|existing| {
                                    (!msg.msg_id.is_empty() && existing.msg_id == msg.msg_id)
                                        || (!msg.cli_msg_id.is_empty()
                                            && existing.cli_msg_id == msg.cli_msg_id)
                                })
                            {
                                self.state.important_messages[pos] = msg;
                            } else {
                                self.state.important_messages.push(msg);
                            }
                        }
                    } else {
                        self.state.important_messages = messages;
                    }
                }
                AppEvent::ComposeTranslationSuggested {
                    thread,
                    original,
                    translated,
                } => {
                    self.state.ai_compose_translation_suggestion =
                        Some((thread, original, translated));
                }
                AppEvent::MicTestLevelUpdated(lvl) => {
                    self.state.mic_test_level = lvl;
                }
                AppEvent::MicTestStateChanged(active) => {
                    self.state.mic_test_active = active;
                    if !active {
                        self.state.mic_test_level = 0.0;
                    }
                }
                AppEvent::TodoItemUpdated(todo) => {
                    if let Some(pos) = self.state.todos.iter().position(|t| t.id == todo.id) {
                        self.state.todos[pos] = todo;
                    } else {
                        self.state.todos.push(todo);
                    }
                }
                AppEvent::ContactTabLastReadLoaded(ts) => {
                    self.state.contact_tab_last_read_ts = ts;
                }
                AppEvent::AuthOtpSent {
                    is_register: _,
                    message,
                } => {
                    self.state.password_login.auth_otp_sent = true;
                    self.state.password_login.auth_otp_status = Some(message);
                    self.state.password_login.submitting = false;
                }
                AppEvent::AuthOtpValidated {
                    enk,
                    token,
                    require_seq,
                    question,
                } => {
                    self.state.password_login.auth_otp_enk = enk;
                    self.state.password_login.auth_otp_token = token;
                    self.state.password_login.security_question =
                        if require_seq { question } else { None };
                    self.state.password_login.submitting = false;
                }
                AppEvent::AuthOtpFinished => {
                    self.state.password_login.submitting = false;
                }
                AppEvent::MobileSyncProgressUpdated(progress) => {
                    self.state.mobile_sync = progress;
                }
                AppEvent::MobileSyncBatchImported {
                    has_new_conversations,
                    thread_key,
                    new_messages_count,
                } => {
                    if has_new_conversations {
                        self.state.conv_label_ids_cache.clear();
                        ctx.request_repaint();
                    }
                    if let Some(tk) = thread_key
                        && new_messages_count > 0
                    {
                        self.state.invalidate_thread_attachment_cache(&tk.thread_id);
                        let is_visible_thread = self.state.selected_thread.as_ref() == Some(&tk)
                            || self.state.popout_threads.contains(&tk);
                        if is_visible_thread {
                            self.runtime.send(UiCommand::ReloadLatestMessages(tk));
                        } else {
                            let map_key =
                                AppState::thread_map_key(&tk.thread_id, tk.thread_type);
                            if self.state.messages_by_thread.remove(&map_key).is_some() {
                                self.state.bump_thread_msg_rev(&map_key);
                            }
                            self.state.thread_has_more.remove(&map_key);
                        }
                        ctx.request_repaint();
                    }
                }
                AppEvent::MessageStatusRefreshed { thread } => {
                    if matches!(self.state.modal, ModalKind::MessageInfo)
                        && self.state.message_info.as_ref().is_some_and(|i| i.thread == thread)
                    {
                        crate::ui::chat_view::refresh_open_message_info(&mut self.state, &thread);
                    }
                    ctx.request_repaint();
                }
                AppEvent::VoipCallStateChanged {
                    phase,
                    call_id,
                    peer_uid,
                    group_id,
                    peer_name,
                    peer_avatar,
                    is_video,
                    is_group,
                    status_text,
                    connected_at_ms,
                    mic_muted,
                    speaker_muted,
                    camera_enabled,
                    remote_camera_enabled,
                } => {
                    let in_call = phase != VoipCallPhase::Idle;
                    self.state.voip.phase = phase;
                    self.state.voip.in_call = in_call;
                    self.state.voip.call_id = call_id;
                    self.state.voip.peer_uid = peer_uid;
                    self.state.voip.group_id = group_id;
                    self.state.voip.peer_name = peer_name;
                    self.state.voip.peer_avatar = peer_avatar;
                    self.state.voip.is_video = is_video;
                    self.state.voip.is_group = is_group;
                    self.state.voip.status_text = status_text;
                    self.state.voip.connected_at_ms = connected_at_ms;
                    self.state.voip.mic_muted = mic_muted;
                    self.state.voip.speaker_muted = speaker_muted;
                    self.state.voip.camera_enabled = camera_enabled;
                    self.state.voip.remote_camera_enabled = remote_camera_enabled;
                    if in_call {
                        if !camera_enabled {
                            self.state.voip.local_video_frame = None;
                            self.state.voip.local_video_rev =
                                self.state.voip.local_video_rev.wrapping_add(1);
                            self.state.voip.video_frame_rev =
                                self.state.voip.video_frame_rev.wrapping_add(1);
                        }
                        if !remote_camera_enabled {
                            self.state.voip.remote_video_frame = None;
                            self.state.voip.remote_group_frames.clear();
                            self.state.voip.remote_video_rev =
                                self.state.voip.remote_video_rev.wrapping_add(1);
                            self.state.voip.video_frame_rev =
                                self.state.voip.video_frame_rev.wrapping_add(1);
                        }
                        self.state.incoming_call = None;
                        self.incoming_call_received_ms = None;
                        self.incoming_call_muted = false;
                        if matches!(self.state.modal, ModalKind::IncomingCall(_)) {
                            self.close_active_modal(ctx);
                        }
                    } else {
                        self.state.voip.minimized = false;
                        self.state.voip.local_mic_level = 0.0;
                        self.state.voip.remote_audio_level = 0.0;
                        self.state.voip.local_video_frame = None;
                        self.state.voip.remote_video_frame = None;
                        self.state.voip.remote_group_frames.clear();
                        self.state.voip.local_video_rev =
                            self.state.voip.local_video_rev.wrapping_add(1);
                        self.state.voip.remote_video_rev =
                            self.state.voip.remote_video_rev.wrapping_add(1);
                        self.state.voip.video_frame_rev =
                            self.state.voip.video_frame_rev.wrapping_add(1);
                        ui::call_view::clear_call_textures(ctx);
                    }
                    ctx.request_repaint();
                }
                AppEvent::VoipVideoFrame {
                    is_local,
                    ssrc,
                    width,
                    height,
                    rgba,
                } => {
                    if self.state.voip.in_call {
                        if is_local {
                            if self.state.voip.camera_enabled {
                                self.state.voip.local_video_frame = Some((width, height, rgba));
                                self.state.voip.local_video_rev =
                                    self.state.voip.local_video_rev.wrapping_add(1);
                                self.state.voip.video_frame_rev =
                                    self.state.voip.video_frame_rev.wrapping_add(1);
                                ctx.request_repaint();
                            }
                        } else if self.state.voip.remote_camera_enabled {
                            if self.state.voip.is_group && ssrc != 0 {
                                self.state
                                    .voip
                                    .remote_group_frames
                                    .insert(ssrc, (width, height, rgba.clone()));
                            }
                            self.state.voip.remote_video_frame = Some((width, height, rgba));
                            self.state.voip.remote_video_rev =
                                self.state.voip.remote_video_rev.wrapping_add(1);
                            self.state.voip.video_frame_rev =
                                self.state.voip.video_frame_rev.wrapping_add(1);
                            ctx.request_repaint();
                        }
                    }
                }
                AppEvent::VoipRemoteVideoRemoved { ssrc } => {
                    self.state.voip.remote_group_frames.remove(&ssrc);
                    if self.state.voip.remote_group_frames.is_empty()
                        && !self.state.voip.remote_camera_enabled
                    {
                        self.state.voip.remote_video_frame = None;
                    }
                    self.state.voip.remote_video_rev =
                        self.state.voip.remote_video_rev.wrapping_add(1);
                    self.state.voip.video_frame_rev =
                        self.state.voip.video_frame_rev.wrapping_add(1);
                    ctx.request_repaint();
                }
                AppEvent::VoipAudioLevels {
                    local_level,
                    remote_level,
                } => {
                    if self.state.voip.in_call {
                        self.state.voip.local_mic_level = local_level;
                        self.state.voip.remote_audio_level = remote_level;
                    }
                }
                AppEvent::E2eeStatusUpdated {
                    initialized,
                    device_id,
                    registration_id,
                    enabled_uids,
                    waiting_uids,
                    enabled_groups,
                    waiting_groups,
                } => {
                    self.state.e2ee.initialized = initialized;
                    self.state.e2ee.device_id = device_id;
                    self.state.e2ee.registration_id = registration_id;
                    self.state.e2ee.enabled_thread_uids = enabled_uids.into_iter().collect();
                    self.state.e2ee.waiting_ack_uids = waiting_uids.into_iter().collect();
                    self.state.e2ee.enabled_group_ids = enabled_groups.into_iter().collect();
                    self.state.e2ee.waiting_group_ids = waiting_groups.into_iter().collect();
                    ctx.request_repaint();
                }
                AppEvent::E2eeThreadUpdated {
                    peer_uid,
                    is_group,
                    enabled,
                    waiting_ack,
                    reason,
                } => {
                    let (enabled_set, waiting_set) = if is_group {
                        (
                            &mut self.state.e2ee.enabled_group_ids,
                            &mut self.state.e2ee.waiting_group_ids,
                        )
                    } else {
                        (
                            &mut self.state.e2ee.enabled_thread_uids,
                            &mut self.state.e2ee.waiting_ack_uids,
                        )
                    };
                    if enabled {
                        enabled_set.insert(peer_uid.clone());
                    } else {
                        enabled_set.remove(&peer_uid);
                    }
                    if waiting_ack {
                        waiting_set.insert(peer_uid);
                    } else {
                        waiting_set.remove(&peer_uid);
                    }
                    if is_group {
                        let lang = self.state.settings.ui_language.clone();
                        match reason.as_deref() {
                            Some("init_session_group") => {
                                self.state.e2ee.last_error = None;
                                self.state.show_toast(
                                    crate::i18n::tr(
                                        &lang,
                                        "Nhóm này đã được bật mã hóa đầu cuối.",
                                    ),
                                    false,
                                );
                            }
                            Some("downgrade_e2ee_group") => {
                                self.state.show_toast(
                                    crate::i18n::tr(
                                        &lang,
                                        "Mã hóa đầu cuối cho nhóm này đã được tắt.",
                                    ),
                                    false,
                                );
                            }
                            Some("group_sessions_stale") => {
                                self.state.e2ee.last_error = Some(
                                    crate::i18n::tr(
                                        &lang,
                                        "Khóa mã hóa nhóm cần được đồng bộ lại.",
                                    )
                                    .to_string(),
                                );
                            }
                            Some(other)
                                if !other.trim().is_empty()
                                    && !matches!(other, "upgrade_group" | "disable_group") =>
                            {
                                self.state.e2ee.last_error = Some(other.to_string());
                            }
                            _ => {}
                        }
                    } else if let Some(err_reason) = reason.as_deref()
                        && matches!(
                            err_reason,
                            "init_session_rejected"
                                | "init_session_decrypt_failed"
                                | "ack_init_failed"
                                | "session_done_error"
                        )
                    {
                        self.state.e2ee.last_error = Some(err_reason.to_string());
                    }
                    ctx.request_repaint();
                }
                AppEvent::E2eeError(err) => {
                    self.state.e2ee.last_error = err;
                    ctx.request_repaint();
                }
                AppEvent::ZCloudDashboardLoaded {
                    snapshot,
                    items,
                    has_more,
                } => {
                    self.state.zcloud.loading = false;
                    self.state.zcloud.error = None;
                    self.state.zcloud.has_rsa_key = snapshot.has_rsa_key;
                    self.state.zcloud.rsa_key_version = snapshot.rsa_key_version;
                    self.state.zcloud.usage = snapshot.usage;
                    self.state.zcloud.info = snapshot.info;
                    self.state.zcloud.settings = snapshot.settings;
                    self.state.zcloud.family_profile = snapshot.family_profile;
                    self.state.zcloud.family_usage = snapshot.family_usage;
                    self.state.zcloud.backup_metadata = snapshot.backup_metadata;
                    self.state.zcloud.local_usage_bytes = snapshot.local_usage_bytes;
                    self.state.zcloud.local_item_count = snapshot.local_item_count;
                    if self.state.zcloud.filter == ZCloudMediaFilter::All
                        && !self.state.zcloud.sort_by_size
                    {
                        self.state.zcloud.offset = items.len();
                        self.state.zcloud.has_more = has_more;
                        let valid_ids: HashSet<&str> = items
                            .iter()
                            .map(|i| i.noise_id.as_str())
                            .filter(|id| !id.is_empty())
                            .collect();
                        self.state
                            .zcloud
                            .selected_noise_ids
                            .retain(|id| valid_ids.contains(id.as_str()));
                        self.state.zcloud.items = items;
                    }
                    ctx.request_repaint();
                }
                AppEvent::ZCloudItemsUpdated {
                    items,
                    local_usage_bytes,
                    local_item_count,
                    has_more,
                } => {
                    self.state.zcloud.loading = false;
                    self.state.zcloud.offset = items.len();
                    self.state.zcloud.has_more = has_more;
                    let valid_ids: HashSet<&str> = items
                        .iter()
                        .map(|i| i.noise_id.as_str())
                        .filter(|id| !id.is_empty())
                        .collect();
                    self.state
                        .zcloud
                        .selected_noise_ids
                        .retain(|id| valid_ids.contains(id.as_str()));
                    self.state.zcloud.items = items;
                    self.state.zcloud.local_usage_bytes = local_usage_bytes;
                    self.state.zcloud.local_item_count = local_item_count;
                    ctx.request_repaint();
                }
                AppEvent::ZCloudKeySyncUpdated {
                    has_rsa_key,
                    key_version,
                    status,
                } => {
                    self.state.zcloud.has_rsa_key = has_rsa_key;
                    self.state.zcloud.rsa_key_version = key_version;
                    self.state.zcloud.key_sync_status = status;
                    ctx.request_repaint();
                }
                AppEvent::ZCloudBulkProgress {
                    done,
                    total,
                    finished,
                } => {
                    self.state.zcloud.bulk_progress = if finished {
                        None
                    } else {
                        Some((done, total))
                    };
                    ctx.request_repaint();
                }
                AppEvent::ZCloudBulkFinished => {
                    self.state.zcloud.bulk_progress = None;
                    ctx.request_repaint();
                }
                AppEvent::ZCloudError(err) => {
                    self.state.zcloud.loading = false;
                    self.state.zcloud.error = Some(err);
                    ctx.request_repaint();
                }
                AppEvent::ZCloudBackupStatusUpdated(status) => {
                    self.state.zcloud.backup_status = status;
                    ctx.request_repaint();
                }
                AppEvent::ZCloudMoreItemsLoaded {
                    items,
                    offset,
                    has_more,
                } => {
                    self.state.zcloud.loading = false;
                    self.state.zcloud.offset = offset;
                    self.state.zcloud.has_more = has_more;
                    for item in items {
                        let existing_pos = self.state.zcloud.items.iter().position(|existing| {
                            if !item.noise_id.is_empty() || !existing.noise_id.is_empty() {
                                !item.noise_id.is_empty() && existing.noise_id == item.noise_id
                            } else {
                                !item.cli_msg_id.is_empty()
                                    && existing.thread_id == item.thread_id
                                    && existing.thread_type == item.thread_type
                                    && existing.cli_msg_id == item.cli_msg_id
                            }
                        });
                        if let Some(pos) = existing_pos {
                            self.state.zcloud.items[pos] = item;
                        } else {
                            self.state.zcloud.items.push(item);
                        }
                    }
                    ctx.request_repaint();
                }
                AppEvent::ZCloudPc2MbProgress {
                    uploaded_bytes,
                    total_bytes,
                } => {
                    self.state.zcloud.pc2mb_uploading = true;
                    let frac = if total_bytes > 0 {
                        (uploaded_bytes as f32 / total_bytes as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    self.state.zcloud.pc2mb_progress = frac;
                    let lang = &self.state.settings.ui_language;
                    self.state.zcloud.pc2mb_status = Some(if total_bytes > 0 {
                        format!(
                            "{} {}%",
                            crate::i18n::tr(lang, "Đang tải lên bản sao lưu..."),
                            (frac * 100.0).round() as u32
                        )
                    } else {
                        crate::i18n::tr(lang, "Đang tải lên bản sao lưu...").to_string()
                    });
                    ctx.request_repaint();
                }
                AppEvent::ZCloudPc2MbFinished { metadata, error } => {
                    self.state.zcloud.pc2mb_uploading = false;
                    if let Some(meta) = metadata {
                        self.state.zcloud.backup_metadata = Some(meta);
                    }
                    if let Some(err) = error {
                        self.state.zcloud.pc2mb_progress = 0.0;
                        self.state.zcloud.pc2mb_status = Some(err.clone());
                        self.state.zcloud.error = Some(err.clone());
                        self.state.show_toast(err, true);
                    } else {
                        self.state.zcloud.pc2mb_progress = 1.0;
                        let msg = crate::i18n::tr(
                            &self.state.settings.ui_language,
                            "Đã tải lên bản sao lưu zCloud thành công.",
                        )
                        .to_string();
                        self.state.zcloud.pc2mb_status = Some(msg.clone());
                        self.state.zcloud.error = None;
                        self.state.show_toast(msg, false);
                    }
                    ctx.request_repaint();
                }
            }
        }
    }

    fn handle_authenticated_shortcuts(&mut self, ui: &egui::Ui) {
        let ctx = ui.ctx();
        if matches!(self.state.modal, ModalKind::None) {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::K)) {
                self.state.nav_tab = NavTab::Messages;
                self.state.modal = ModalKind::None;
                self.state.right_drawer_open = false;
                ctx.memory_mut(|m| m.request_focus(egui::Id::unique("zalo_global_search")));
            }

            if ctx.input_mut(|i| {
                i.consume_key(egui::Modifiers::COMMAND | egui::Modifiers::ALT, egui::Key::S)
            }) {
                self.runtime.send(UiCommand::CaptureScreenshot {
                    target: self.state.selected_thread.clone(),
                    hide_window: self.state.settings.screenshot_hotkey_hide_window,
                });
            }

            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Space)) {
                let target_thread = self.state.selected_thread.clone().or_else(|| {
                    if self.state.nav_tab == NavTab::Cloud {
                        let cloud_id = if !self.state.send2me_id.is_empty() {
                            &self.state.send2me_id
                        } else {
                            &self.state.self_uid
                        };
                        (!cloud_id.is_empty()).then(|| ThreadKey::user(cloud_id.clone()))
                    } else {
                        None
                    }
                });
                self.state.text_file_editor = Some(TextFileEditorState {
                    filename: "van_ban.txt".to_string(),
                    content: String::new(),
                    target_thread,
                    source_path: None,
                });
                self.state.modal = ModalKind::TextFileEditor;
            }

            if self.state.selected_thread.is_some()
                && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::F))
            {
                let search_id = self.state.selected_thread.as_ref().map(|t| {
                    let tkey = AppState::thread_map_key(&t.thread_id, t.thread_type);
                    egui::Id::unique(("in_chat_search_input", tkey))
                });
                let already_focused =
                    search_id.is_some_and(|id| ctx.memory(|m| m.has_focus(id)));
                if !self.state.in_chat_search_open {
                    self.state.in_chat_search_open = true;
                    if let Some(id) = search_id {
                        ctx.memory_mut(|m| m.request_focus(id));
                    }
                } else if already_focused {
                    self.state.in_chat_search_open = false;
                    self.state.in_chat_search_query.clear();
                    self.state.in_chat_search_results.clear();
                    self.state.in_chat_search_loading = false;
                    self.state.in_chat_search_sender_filter = None;
                } else if let Some(id) = search_id {
                    ctx.memory_mut(|m| m.request_focus(id));
                }
            }

            if let Some(sel) = &self.state.selected_thread {
                let editor_id = egui::Id::unique((
                    "composer_text_edit",
                    &sel.thread_id,
                    sel.db_type(),
                ));
                let composer_focused =
                    ctx.memory(|m| m.has_focus(editor_id)) || ctx.egui_wants_keyboard_input();
                if !composer_focused
                    && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::I))
                {
                    self.state.right_drawer_open = !self.state.right_drawer_open;
                }
            }

            if let Some(thread) = self.state.selected_thread.clone()
                && ctx.input_mut(|i| {
                    i.consume_key(
                        egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                        egui::Key::P,
                    )
                })
            {
                let currently_pinned = self
                    .state
                    .current_conversation()
                    .is_some_and(|c| c.is_pinned);
                self.runtime.send(UiCommand::SetPinned {
                    thread,
                    pinned: !currently_pinned,
                });
            }

            if let Some(thread) = self.state.selected_thread.clone()
                && ctx.input_mut(|i| {
                    i.consume_key(
                        egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                        egui::Key::M,
                    )
                })
            {
                let currently_muted = self
                    .state
                    .current_conversation()
                    .is_some_and(|c| c.is_muted);
                self.runtime.send(UiCommand::SetMuted {
                    thread,
                    muted: !currently_muted,
                    duration: MuteDuration::Forever,
                });
            }

            if ctx.input_mut(|i| {
                i.consume_key(
                    egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                    egui::Key::N,
                )
            }) {
                self.state.modal = ModalKind::CreateGroup {
                    name: String::new(),
                    search: String::new(),
                    selected_uids: HashSet::new(),
                    avatar_path: None,
                    error: None,
                };
            }

            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Slash)) {
                self.state.modal = ModalKind::Settings {
                    tab: SettingsTab::Shortcuts,
                };
            }

            if self.state.in_chat_search_open
                && !self.state.in_chat_search_results.is_empty()
                && let Some(thread) = self.state.selected_thread.clone()
            {
                let step_prev = ctx
                    .input_mut(|i| i.consume_key(egui::Modifiers::SHIFT, egui::Key::F3));
                let step_next = !step_prev
                    && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F3));
                if step_prev || step_next {
                    let tkey = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
                    let match_idx_id = egui::Id::unique(("in_chat_search_idx", tkey.as_str()));
                    let auto_jumped_id =
                        egui::Id::unique(("in_chat_search_auto_jumped", tkey.as_str()));
                    let count = self.state.in_chat_search_results.len();
                    let cur_idx = ctx
                        .data(|d| d.get_temp::<usize>(match_idx_id).unwrap_or(0))
                        .min(count - 1);
                    let next_idx = if step_prev {
                        (cur_idx + count - 1) % count
                    } else {
                        (cur_idx + 1) % count
                    };
                    if let Some(hit) = self.state.in_chat_search_results.get(next_idx).cloned() {
                        let target_id = if !hit.msg_id.is_empty() {
                            hit.msg_id.clone()
                        } else {
                            hit.cli_msg_id.clone()
                        };
                        if !target_id.is_empty() {
                            let in_current = self
                                .state
                                .current_messages()
                                .iter()
                                .any(|m| m.msg_id == target_id || m.cli_msg_id == target_id);
                            if in_current {
                                let now_ms = Utc::now().timestamp_millis();
                                self.state.scroll_to_msg_id = Some(target_id.clone());
                                self.state.highlight_msg_id = Some((target_id, now_ms + 3_500));
                            } else {
                                self.runtime.send(UiCommand::JumpToMessage {
                                    thread,
                                    msg_id: (!hit.msg_id.is_empty()).then_some(hit.msg_id),
                                    cli_msg_id: hit.cli_msg_id.trim().parse::<i64>().ok(),
                                });
                            }
                        }
                    }
                    let q_trimmed = self.state.in_chat_search_query.trim();
                    let date_filter = ctx
                        .data(|d| {
                            d.get_temp::<crate::state::SearchDateFilter>(egui::Id::unique((
                                "in_chat_search_date_filter",
                                tkey.as_str(),
                            )))
                            .unwrap_or_default()
                        });
                    let type_filter = ctx
                        .data(|d| {
                            d.get_temp::<crate::state::SearchTypeFilter>(egui::Id::unique((
                                "in_chat_search_type_filter",
                                tkey.as_str(),
                            )))
                            .unwrap_or_default()
                        });
                    let current_key = format!(
                        "{}\0{}\0{:?}\0{:?}",
                        q_trimmed,
                        self.state.in_chat_search_sender_filter.as_deref().unwrap_or(""),
                        date_filter,
                        type_filter,
                    );
                    ctx.data_mut(|d| {
                        d.insert_temp(match_idx_id, next_idx);
                        d.insert_temp(auto_jumped_id, Some(current_key));
                    });
                }
            }

            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Comma)) {
                self.state.modal = ModalKind::Settings {
                    tab: SettingsTab::General,
                };
            }

            self.apply_font_zoom_shortcut(ctx);

            if ctx.input_mut(|i| {
                i.consume_key(
                    egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                    egui::Key::U,
                )
            }) {
                let now_ms = Utc::now().timestamp_millis();
                let hidden_unlocked = self.state.is_hidden_unlocked(now_ms);
                let mut unread_list: Vec<&zalo_store::DbConversation> = self
                    .state
                    .conversations
                    .iter()
                    .filter(|c| {
                        !c.is_archived
                            && !c.is_muted
                            && c.unread_count > 0
                            && !(c.is_hidden && !hidden_unlocked)
                    })
                    .collect();
                unread_list.sort_by(|a, b| {
                    b.is_pinned
                        .cmp(&a.is_pinned)
                        .then_with(|| b.last_msg_ts.cmp(&a.last_msg_ts))
                        .then_with(|| a.thread_id.cmp(&b.thread_id))
                });
                if !unread_list.is_empty() {
                    let cur_idx = self.state.selected_thread.as_ref().and_then(|sel| {
                        unread_list
                            .iter()
                            .position(|c| c.thread_id == sel.thread_id && c.thread_type == sel.db_type())
                    });
                    let next_idx = match cur_idx {
                        Some(idx) => (idx + 1) % unread_list.len(),
                        None => 0,
                    };
                    let conv = unread_list[next_idx];
                    let next_key = ThreadKey::from_db(&conv.thread_id, conv.thread_type);
                    self.state.clear_transient_chat_state();
                    self.state.in_chat_search_query.clear();
                    self.state.in_chat_search_results.clear();
                    self.state.in_chat_search_loading = false;
                    self.state.in_chat_search_sender_filter = None;
                    self.state.selected_thread = Some(next_key.clone());
                    self.state.nav_tab = NavTab::Messages;
                    self.state.scroll_to_selected_conv = true;
                    self.runtime.send(UiCommand::SelectConversation(next_key));
                }
            }

            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Num1)) {
                self.state.nav_tab = NavTab::Messages;
                let now_ms = Utc::now().timestamp_millis();
                if let Some(prev) = self.state.previous_messages_thread.take() {
                    if self.is_thread_locked_hidden(&prev, now_ms) {
                        self.enforce_hidden_lock_state(ctx, now_ms);
                    } else {
                        let is_currently_cloud = self.state.selected_thread.as_ref().is_some_and(|t| {
                            !self.state.send2me_id.is_empty()
                                && t.thread_id == self.state.send2me_id
                                && t.db_type() == 0
                                || (self.state.send2me_id.is_empty()
                                    && !self.state.self_uid.is_empty()
                                    && t.thread_id == self.state.self_uid
                                    && t.db_type() == 0)
                        });
                        if is_currently_cloud || self.state.selected_thread.is_none() {
                            self.state.clear_transient_chat_state();
                            self.state.selected_thread = Some(prev.clone());
                            self.state.scroll_to_selected_conv = true;
                            self.runtime.send(UiCommand::SelectConversation(prev));
                        }
                    }
                }
                if !self.state.is_hidden_unlocked(now_ms) {
                    self.enforce_hidden_lock_state(ctx, now_ms);
                }
            } else if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Num2)) {
                self.state.nav_tab = NavTab::Contacts;
            } else if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Num3)) {
                self.state.nav_tab = NavTab::Todo;
                self.state.todos_loading = true;
                self.runtime
                    .send(UiCommand::LoadTodos(self.state.todo_filter));
            } else if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Num4)) {
                if self.state.nav_tab == NavTab::Messages
                    && let Some(cur) = self.state.selected_thread.as_ref()
                {
                    let is_cloud = (!self.state.send2me_id.is_empty()
                        && cur.thread_id == self.state.send2me_id
                        && cur.db_type() == 0)
                        || (self.state.send2me_id.is_empty()
                            && !self.state.self_uid.is_empty()
                            && cur.thread_id == self.state.self_uid
                            && cur.db_type() == 0);
                    if !is_cloud {
                        self.state.previous_messages_thread = Some(cur.clone());
                    }
                }
                self.state.nav_tab = NavTab::Cloud;
                self.state.clear_transient_chat_state();
                let cloud_id = if !self.state.send2me_id.is_empty() {
                    self.state.send2me_id.clone()
                } else {
                    self.state.self_uid.clone()
                };
                if !cloud_id.is_empty() {
                    let key = ThreadKey::user(cloud_id);
                    self.state.selected_thread = Some(key.clone());
                    self.runtime.send(UiCommand::SelectConversation(key));
                }
            }

            if self.state.nav_tab == NavTab::Messages && !self.state.conversations.is_empty() {
                let alt_up = ctx.input_mut(|i| i.consume_key(egui::Modifiers::ALT, egui::Key::ArrowUp));
                let alt_down = !alt_up
                    && ctx.input_mut(|i| i.consume_key(egui::Modifiers::ALT, egui::Key::ArrowDown));
                if alt_up || alt_down {
                    let now_ms = Utc::now().timestamp_millis();
                    let hidden_unlocked = self.state.is_hidden_unlocked(now_ms);
                    let active_label_ids: Vec<String> = if !self.state.selected_label_ids.is_empty()
                    {
                        self.state.selected_label_ids.clone()
                    } else if let Some(lid) = self.state.selected_label_filter.clone() {
                        vec![lid]
                    } else {
                        Vec::new()
                    };
                    let collapse_empty_groups = !self.state.empty_groups_expanded
                        && matches!(self.state.conv_filter, ConvFilter::Priority | ConvFilter::Groups);
                    let mut sorted: Vec<&zalo_store::DbConversation> = self
                        .state
                        .conversations
                        .iter()
                        .filter(|c| {
                            if !conv_matches_filter(
                                &self.state,
                                c,
                                self.state.conv_filter,
                                hidden_unlocked,
                            ) {
                                return false;
                            }
                            if !active_label_ids.is_empty() {
                                let assigned = AppState::conversation_label_ids(c);
                                if !assigned.iter().any(|id| active_label_ids.contains(id)) {
                                    return false;
                                }
                            }
                            if collapse_empty_groups {
                                let is_selected = self.state.selected_thread.as_ref().is_some_and(|s| {
                                    s.thread_id == c.thread_id && s.db_type() == c.thread_type
                                });
                                let is_empty_group = !is_selected
                                    && c.thread_type == thread_type::GROUP
                                    && !c.is_pinned
                                    && c.unread_count <= 0
                                    && c.last_msg_ts == 0
                                    && AppState::conversation_label_ids(c).is_empty();
                                if is_empty_group {
                                    return false;
                                }
                            }
                            true
                        })
                        .collect();
                    sorted.sort_by(|a, b| {
                        b.is_pinned
                            .cmp(&a.is_pinned)
                            .then_with(|| b.last_msg_ts.cmp(&a.last_msg_ts))
                            .then_with(|| a.thread_id.cmp(&b.thread_id))
                    });
                    let cur_idx = self.state.selected_thread.as_ref().and_then(|sel| {
                        sorted
                            .iter()
                            .position(|c| c.thread_id == sel.thread_id && c.thread_type == sel.db_type())
                    });
                    let next_idx = match (alt_up, cur_idx) {
                        (true, Some(i)) => i.saturating_sub(1),
                        (true, None) => sorted.len().saturating_sub(1),
                        (false, Some(i)) => (i + 1).min(sorted.len().saturating_sub(1)),
                        (false, None) => 0,
                    };
                    if let Some(conv) = sorted.get(next_idx) {
                        let next_key = ThreadKey::from_db(&conv.thread_id, conv.thread_type);
                        if self.state.selected_thread.as_ref() != Some(&next_key) {
                            self.state.clear_transient_chat_state();
                            self.state.in_chat_search_query.clear();
                            self.state.in_chat_search_results.clear();
                            self.state.in_chat_search_loading = false;
                            self.state.in_chat_search_sender_filter = None;
                            self.state.selected_thread = Some(next_key.clone());
                            self.state.nav_tab = NavTab::Messages;
                            self.state.scroll_to_selected_conv = true;
                            self.runtime.send(UiCommand::SelectConversation(next_key));
                        }
                    }
                }
            }
        }

        if matches!(self.state.nav_tab, NavTab::Messages | NavTab::Cloud)
            && matches!(self.state.modal, ModalKind::None)
        {
            let paste_target = if self.state.nav_tab == NavTab::Cloud {
                let cloud_id = if !self.state.send2me_id.is_empty() {
                    &self.state.send2me_id
                } else {
                    &self.state.self_uid
                };
                (!cloud_id.is_empty()).then(|| ThreadKey::user(cloud_id.clone()))
            } else {
                self.state.selected_thread.clone()
            };
            if let Some(target) = paste_target {
                let active_search_focused = {
                    let global_id = egui::Id::unique("zalo_global_search");
                    let tkey = AppState::thread_map_key(&target.thread_id, target.thread_type);
                    let in_chat_id = egui::Id::unique(("in_chat_search_input", tkey));
                    ctx.memory(|m| m.has_focus(global_id) || m.has_focus(in_chat_id))
                };
                self.handle_clipboard_paste_for_thread(ctx, &target, active_search_focused);
            }
        }

        let active_tkey = self
            .state
            .selected_thread
            .as_ref()
            .map(|t| AppState::thread_map_key(&t.thread_id, t.thread_type));
        let contact_picker_open = active_tkey.as_deref().is_some_and(|k| {
            ctx.data(|d| {
                d.get_temp::<bool>(egui::Id::unique(("contact_picker_open", k)))
                    .unwrap_or(false)
            })
        });
        let has_reply = self
            .state
            .active_draft()
            .is_some_and(|d| d.reply_to.is_some());
        let has_transient_open = self.state.reaction_popover_msg_id.is_some()
            || contact_picker_open
            || self.state.emoji_picker_open
            || self.state.emoji_reaction_picker_open
            || self.state.emoji_picker_reaction_target.is_some()
            || self.state.sticker_picker.open
            || self.state.in_chat_search_open
            || self.state.multi_select_mode
            || self.state.active_voice_recording.is_some()
            || has_reply
            || self.state.right_drawer_open
            || !self.state.conv_search.is_empty();

        let has_secondary_confirm = ctx.data(|d| {
            d.get_temp::<Option<(String, String, String)>>(egui::Id::unique(
                "pending_block_group_member_confirm",
            ))
            .flatten()
            .is_some()
        });
        let global_search_focused_empty = self.state.conv_search.is_empty()
            && ctx.memory(|m| m.has_focus(egui::Id::unique("zalo_global_search")));
        let can_consume_escape = !self.state.hotkey_recording_active
            && !self.state.composer_autocomplete_open
            && !has_secondary_confirm
            && (!matches!(self.state.modal, ModalKind::None)
                || (has_transient_open && !global_search_focused_empty));

        if can_consume_escape
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            if !matches!(self.state.modal, ModalKind::None) {
                self.close_active_modal(ctx);
            } else if has_transient_open {
                if self.state.reaction_popover_msg_id.is_some() {
                    self.state.reaction_popover_msg_id = None;
                } else if contact_picker_open
                    && let Some(k) = active_tkey.as_deref()
                {
                    ctx.data_mut(|d| {
                        d.insert_temp(egui::Id::unique(("contact_picker_open", k)), false);
                    });
                } else if self.state.emoji_picker_open
                    || self.state.emoji_reaction_picker_open
                    || self.state.emoji_picker_reaction_target.is_some()
                {
                    self.state.emoji_picker_open = false;
                    self.state.emoji_reaction_picker_open = false;
                    self.state.emoji_picker_reaction_target = None;
                } else if self.state.sticker_picker.open {
                    self.state.sticker_picker.open = false;
                } else if self.state.in_chat_search_open {
                    self.state.in_chat_search_open = false;
                    self.state.in_chat_search_query.clear();
                    self.state.in_chat_search_results.clear();
                    self.state.in_chat_search_loading = false;
                    self.state.in_chat_search_sender_filter = None;
                } else if self.state.multi_select_mode {
                    self.state.multi_select_mode = false;
                    self.state.selected_msg_ids.clear();
                } else if self.state.active_voice_recording.is_some() {
                    self.state.active_voice_recording = None;
                    self.runtime.send(UiCommand::CancelVoiceRecord);
                } else if let Some(draft) = self.state.active_draft_mut()
                    && draft.reply_to.is_some()
                {
                    draft.reply_to = None;
                } else if self.state.right_drawer_open {
                    self.state.right_drawer_open = false;
                } else if !self.state.conv_search.is_empty() {
                    self.state.conv_search.clear();
                    self.state.global_search_query.clear();
                    self.state.global_search_messages.clear();
                    self.state.global_search_files.clear();
                    self.state.global_search_links.clear();
                    self.state.global_search_phone_result = None;
                }
            }
        }

        let allow_copy_shortcut = ctx.egui_wants_keyboard_input()
            || (!matches!(
                self.state.modal,
                ModalKind::ImageLightbox { .. } | ModalKind::ScreenshotCrop
            ) && (!self.state.multi_select_mode || self.state.selected_msg_ids.is_empty()));
        synthesize_standard_clipboard_events(ctx, allow_copy_shortcut);
    }

    fn hide_main_window_to_tray(&mut self, ctx: &egui::Context) {
        self.hidden_to_tray = true;
        self.minimized_since_ms = None;
        self.state.enter_background_low_ram_mode(ctx);
        self.runtime.send(UiCommand::EnterBackgroundLowRam);
        self.background_trim_stage = BackgroundTrimStage::FlushTextures;
        platform::set_main_window_visible(false);
        ctx.request_repaint();
    }

    fn reload_active_thread_if_evicted(&mut self) {
        if let Some(tk) = active_thread_to_reload_after_restore(
            &self.state,
            &mut self.dirty_threads_while_hidden,
            Utc::now().timestamp_millis(),
        ) {
            let preserve_scroll = !self.state.thread_pinned_to_bottom.contains(&tk)
                || self.state.thread_viewing_history.contains(&tk);
            self.state.thread_awaiting_reload.insert(tk.clone());
            self.runtime.send(UiCommand::ReloadThreadFromDb {
                thread: tk,
                preserve_scroll,
            });
        }
    }

    fn restore_and_focus_main_window(&mut self, ctx: &egui::Context) {
        self.restore_and_focus_main_window_with_reload(ctx, true);
    }

    fn restore_and_focus_main_window_with_reload(
        &mut self,
        ctx: &egui::Context,
        reload_current: bool,
    ) {
        let was_bg = self.hidden_to_tray
            || self.minimized_since_ms.is_some()
            || self.state.background_messages_evicted;
        self.startup_minimize_pending = false;
        self.hidden_to_tray = false;
        self.minimized_since_ms = None;
        self.background_trim_stage = BackgroundTrimStage::Active;
        self.state.background_messages_evicted = false;
        if was_bg {
            self.last_taskbar_unread = -1;
            self.applied_taskbar_progress = None;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        platform::set_main_window_visible(true);
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        if reload_current {
            self.reload_active_thread_if_evicted();
        }
        ctx.request_repaint();
    }

    fn lock_app(&mut self, ctx: &egui::Context) {
        self.cleanup_on_app_lock(ctx);
        self.state.app_lock.locked = true;
        self.state.app_lock.unlock_input.clear();
        self.state.app_lock.unlock_error = None;
        ctx.data_mut(|d| d.remove_temp::<bool>(egui::Id::unique("app_lock_autofocused")));
        self.runtime.send(UiCommand::LockApp);
    }

    fn process_toast_actions(&mut self, ctx: &egui::Context, now_ms: i64) {
        let newly_polled_start = self.pending_toast_actions.len();
        let polled = platform::poll_toast_actions();
        for action in polled {
            if self.pending_toast_actions.len() >= 32 {
                self.pending_toast_actions.remove(0);
            }
            self.pending_toast_actions.push(action);
        }
        if self.pending_toast_actions.is_empty() {
            return;
        }

        let actions = std::mem::take(&mut self.pending_toast_actions);
        for (idx, action) in actions.into_iter().enumerate() {
            let is_newly_polled = idx >= newly_polled_start;
            match action {
                ToastAction::LockApp => {
                    if !self.app_lock_state_loaded
                        && matches!(
                            self.state.auth_phase,
                            AuthPhase::Initializing | AuthPhase::ConnectingSession
                        )
                    {
                        self.pending_toast_actions.push(action);
                    } else if self.state.auth_phase == AuthPhase::Authenticated
                        && self.state.app_lock.enabled
                        && !self.state.app_lock.locked
                    {
                        self.lock_app(ctx);
                    }
                }
                ToastAction::FocusThread {
                    ref thread_id,
                    thread_type,
                } => {
                    if matches!(
                        self.state.auth_phase,
                        AuthPhase::Initializing | AuthPhase::ConnectingSession
                    ) {
                        self.pending_toast_actions.push(action);
                        continue;
                    }
                    if self.state.auth_phase != AuthPhase::Authenticated {
                        continue;
                    }
                    if self.state.app_lock.locked {
                        if is_newly_polled {
                            self.restore_and_focus_main_window_with_reload(ctx, false);
                        }
                        self.pending_toast_actions.push(action);
                        continue;
                    }
                    let thread_id = thread_id.clone();
                    self.restore_and_focus_main_window_with_reload(ctx, false);
                    if let Some(tt) = ThreadType::from_i32(thread_type) {
                        let is_locked_hidden = self.state.conversations.iter().any(|c| {
                            c.thread_id == thread_id
                                && c.thread_type == tt.as_i32()
                                && c.is_hidden
                                && !self.state.is_hidden_unlocked(now_ms)
                        });
                        if !is_locked_hidden {
                            let is_cloud = !self.state.send2me_id.is_empty()
                                && thread_id == self.state.send2me_id
                                && tt == ThreadType::User;
                            let key = ThreadKey {
                                thread_id,
                                thread_type: tt,
                            };
                            self.state.modal = ModalKind::None;
                            self.state.clear_transient_chat_state();
                            self.state.selected_thread = Some(key.clone());
                            self.state.nav_tab = if is_cloud {
                                NavTab::Cloud
                            } else {
                                NavTab::Messages
                            };
                            self.state.scroll_to_selected_conv = true;
                            let map_key = AppState::thread_map_key(&key.thread_id, key.thread_type);
                            if !self.state.messages_by_thread.contains_key(&map_key) {
                                self.state.thread_awaiting_reload.insert(key.clone());
                            }
                            self.runtime.send(UiCommand::SelectConversation(key));
                        } else {
                            self.reload_active_thread_if_evicted();
                        }
                    } else {
                        self.reload_active_thread_if_evicted();
                    }
                }
                ToastAction::MarkRead {
                    ref thread_id,
                    thread_type,
                } => {
                    if matches!(
                        self.state.auth_phase,
                        AuthPhase::Initializing | AuthPhase::ConnectingSession
                    ) {
                        self.pending_toast_actions.push(action);
                    } else if self.state.auth_phase == AuthPhase::Authenticated
                        && !self.state.app_lock.locked
                        && let Some(tt) = ThreadType::from_i32(thread_type)
                    {
                        let thread = ThreadKey {
                            thread_id: thread_id.clone(),
                            thread_type: tt,
                        };
                        if !self.is_thread_locked_hidden(&thread, now_ms) {
                            self.runtime.send(UiCommand::MarkUnread {
                                thread,
                                unread: false,
                            });
                        }
                    }
                }
                ToastAction::QuickReply {
                    ref thread_id,
                    thread_type,
                    ref text,
                } => {
                    if self.state.app_lock.locked {
                        self.state.app_lock.unlock_error = Some(
                            crate::i18n::tr(
                                &self.state.settings.ui_language,
                                "Ứng dụng đang khóa. Vui lòng mở khóa trước khi trả lời nhanh.",
                            )
                            .to_string(),
                        );
                        continue;
                    }
                    if matches!(
                        self.state.auth_phase,
                        AuthPhase::Initializing | AuthPhase::ConnectingSession
                    ) {
                        self.pending_toast_actions.push(action);
                        continue;
                    }
                    if self.state.auth_phase != AuthPhase::Authenticated {
                        continue;
                    }
                    if let Some(tt) = ThreadType::from_i32(thread_type)
                        && !text.trim().is_empty()
                    {
                        let thread = ThreadKey {
                            thread_id: thread_id.clone(),
                            thread_type: tt,
                        };
                        if self.is_thread_locked_hidden(&thread, now_ms) {
                            self.enforce_hidden_lock_state(ctx, now_ms);
                            let lang = self.state.settings.ui_language.clone();
                            self.state.show_toast(
                                crate::i18n::tr(
                                    &lang,
                                    "Cuộc trò chuyện này đang được ẩn. Vui lòng mở khóa tin ẩn trước khi trả lời nhanh.",
                                ),
                                true,
                            );
                            continue;
                        }
                        self.runtime.send(UiCommand::ToastQuickReply {
                            thread,
                            text: text.clone(),
                        });
                    }
                }
                ToastAction::OpenCloud => {
                    if matches!(
                        self.state.auth_phase,
                        AuthPhase::Initializing | AuthPhase::ConnectingSession
                    ) {
                        self.pending_toast_actions.push(action);
                        continue;
                    }
                    if self.state.auth_phase != AuthPhase::Authenticated {
                        continue;
                    }
                    if self.state.app_lock.locked {
                        if is_newly_polled {
                            self.restore_and_focus_main_window_with_reload(ctx, false);
                        }
                        self.pending_toast_actions.push(action);
                        continue;
                    }
                    self.restore_and_focus_main_window_with_reload(ctx, false);
                    self.state.modal = ModalKind::None;
                    self.state.clear_transient_chat_state();
                    self.state.nav_tab = NavTab::Cloud;
                    let cloud_id = if !self.state.send2me_id.is_empty() {
                        self.state.send2me_id.clone()
                    } else {
                        self.state.self_uid.clone()
                    };
                    if !cloud_id.is_empty() {
                        let key = ThreadKey::user(cloud_id);
                        self.state.selected_thread = Some(key.clone());
                        self.runtime.send(UiCommand::SelectConversation(key));
                    }
                }
                ToastAction::OpenFriendRequests => {
                    if matches!(
                        self.state.auth_phase,
                        AuthPhase::Initializing | AuthPhase::ConnectingSession
                    ) {
                        self.pending_toast_actions.push(action);
                        continue;
                    }
                    if self.state.auth_phase != AuthPhase::Authenticated {
                        continue;
                    }
                    if self.state.app_lock.locked {
                        if is_newly_polled {
                            self.restore_and_focus_main_window_with_reload(ctx, false);
                        }
                        self.pending_toast_actions.push(action);
                        continue;
                    }
                    self.restore_and_focus_main_window_with_reload(ctx, false);
                    self.state.modal = ModalKind::None;
                    self.state.clear_transient_chat_state();
                    self.state.nav_tab = NavTab::Contacts;
                    self.state.contacts_tab = ContactsSubTab::Requests;
                    if !self.state.friend_requests_loading {
                        self.state.friend_requests_loading = true;
                        self.runtime.send(UiCommand::LoadFriendRequests);
                    }
                }
                ToastAction::OpenZaloUri {
                    ref id,
                    ref phone,
                    ref username,
                } => {
                    if matches!(
                        self.state.auth_phase,
                        AuthPhase::Initializing | AuthPhase::ConnectingSession
                    ) {
                        self.pending_toast_actions.push(action);
                        continue;
                    }
                    if self.state.auth_phase != AuthPhase::Authenticated {
                        continue;
                    }
                    if self.state.app_lock.locked {
                        if is_newly_polled {
                            self.restore_and_focus_main_window_with_reload(ctx, false);
                        }
                        self.pending_toast_actions.push(action);
                        continue;
                    }
                    self.restore_and_focus_main_window_with_reload(ctx, false);
                    self.runtime.send(UiCommand::ResolveZaloUriTarget {
                        id: id.clone(),
                        phone: phone.clone(),
                        username: username.clone(),
                    });
                }
                ToastAction::OpenGroupInviteLink { ref link } => {
                    if matches!(
                        self.state.auth_phase,
                        AuthPhase::Initializing | AuthPhase::ConnectingSession
                    ) {
                        self.pending_toast_actions.push(action);
                        continue;
                    }
                    if self.state.auth_phase != AuthPhase::Authenticated {
                        continue;
                    }
                    if self.state.app_lock.locked {
                        if is_newly_polled {
                            self.restore_and_focus_main_window_with_reload(ctx, false);
                        }
                        self.pending_toast_actions.push(action);
                        continue;
                    }
                    self.restore_and_focus_main_window_with_reload(ctx, false);
                    self.close_active_modal(ctx);
                    self.state.modal = ModalKind::JoinGroupByLink {
                        link_input: link.clone(),
                        loading: true,
                        preview: None,
                        error: None,
                    };
                    self.runtime
                        .send(UiCommand::LookupGroupByLink(link.clone()));
                }
            }
        }
    }

    fn update_debounced_spell_check(&mut self, ctx: &egui::Context, now_ms: i64) {
        if self.state.auth_phase != AuthPhase::Authenticated
            || self.state.app_lock.locked
            || !self.state.settings.spellcheck_enabled
        {
            self.spell_check_pending = None;
            self.last_spell_seen = None;
            if self.state.spell_check.checked_thread.is_some()
                || !self.state.spell_check.spans.is_empty()
            {
                self.state.spell_check = SpellCheckState::default();
            }
            return;
        }

        let active_thread_ref = self
            .focused_popout_thread
            .as_ref()
            .filter(|t| self.state.popout_threads.contains(t))
            .or(self.state.selected_thread.as_ref());

        if let Some(thread) = active_thread_ref {
            let cur_text = self
                .state
                .drafts
                .get(thread)
                .map_or("", |d| d.text.as_str());
            let changed = match &self.last_spell_seen {
                Some((prev_t, prev_s)) => prev_t != thread || prev_s != cur_text,
                None => true,
            };
            if changed {
                let thread = thread.clone();
                let cur_text = cur_text.to_owned();
                self.last_spell_seen = Some((thread.clone(), cur_text.clone()));
                if cur_text.trim().is_empty() {
                    self.spell_check_pending = None;
                    self.state.spell_check = SpellCheckState::default();
                } else if self.state.spell_check.checked_thread.as_ref() != Some(&thread)
                    || self.state.spell_check.checked_text != cur_text
                {
                    self.spell_check_pending = Some((thread, cur_text, now_ms + 450));
                } else {
                    self.spell_check_pending = None;
                }
            }
        } else {
            self.last_spell_seen = None;
            self.spell_check_pending = None;
        }

        if let Some((_, _, due_ms)) = &self.spell_check_pending {
            let due_ms = *due_ms;
            if now_ms >= due_ms
                && let Some((thread, text, _)) = self.spell_check_pending.take()
            {
                self.runtime
                    .send(UiCommand::CheckComposerSpelling { thread, text });
            } else if now_ms < due_ms {
                let wait_ms = (due_ms - now_ms).clamp(50, 450) as u64;
                ctx.request_repaint_after(Duration::from_millis(wait_ms));
            }
        }
    }

    fn focus_main_composer_if_active(&self, ctx: &egui::Context, thread: &ThreadKey) {
        if self.state.nav_tab == NavTab::Messages
            && matches!(self.state.modal, ModalKind::None)
            && self.state.selected_thread.as_ref() == Some(thread)
        {
            focus_composer_for_thread(ctx, thread);
        }
    }

    fn execute_clipboard_paste_for_thread(
        &mut self,
        ctx: &egui::Context,
        target: &ThreadKey,
        composer_focused: bool,
        pasted_egui_image: Option<&egui::ColorImage>,
    ) -> bool {
        let editor_id = composer_editor_id(target);

        if let Some(excel) = platform::read_clipboard_excel_payload() {
            match self.state.settings.excel_paste_mode {
                ExcelPasteMode::Image => {
                    self.state.add_pending_bytes_for_thread(
                        target,
                        "bang_du_lieu.png".to_string(),
                        excel.png_bytes,
                    );
                    focus_composer_for_thread(ctx, target);
                }
                ExcelPasteMode::Text => {
                    insert_rich_text_into_draft(
                        ctx,
                        &mut self.state,
                        target,
                        editor_id,
                        composer_focused,
                        &excel.text,
                        Vec::new(),
                    );
                }
                ExcelPasteMode::Ask => {
                    self.state.excel_paste_prompt = Some(ExcelPastePromptState {
                        thread: target.clone(),
                        text: excel.text,
                        png_bytes: excel.png_bytes,
                        remember_choice: false,
                    });
                    self.state.modal = ModalKind::ExcelPastePrompt;
                }
            }
            return true;
        }

        let paths = platform::read_clipboard_paths_with_dirs();
        if !paths.is_empty() {
            self.state.add_pending_files_for_thread(target, paths);
            focus_composer_for_thread(ctx, target);
            return true;
        }

        if let Some((filename, png_bytes)) = platform::read_clipboard_image_png() {
            self.state
                .add_pending_bytes_for_thread(target, filename, png_bytes);
            focus_composer_for_thread(ctx, target);
            return true;
        }

        if let Some(color_img) = pasted_egui_image
            && let Some(png_bytes) = encode_color_image_to_png(color_img)
        {
            let filename = format!("clipboard_{}.png", Utc::now().timestamp_millis());
            self.state
                .add_pending_bytes_for_thread(target, filename, png_bytes);
            focus_composer_for_thread(ctx, target);
            return true;
        }

        if let Some((rich_text, rich_styles)) = platform::read_clipboard_rich_text()
            && !rich_styles.is_empty()
            && !rich_text.is_empty()
        {
            insert_rich_text_into_draft(
                ctx,
                &mut self.state,
                target,
                editor_id,
                composer_focused,
                &rich_text,
                rich_styles,
            );
            return true;
        }

        if !composer_focused
            && !ctx.text_edit_focused()
            && let Some(plain_text) = read_clipboard_normalized_plain_text()
        {
            insert_rich_text_into_draft(
                ctx,
                &mut self.state,
                target,
                editor_id,
                false,
                &plain_text,
                Vec::new(),
            );
            return true;
        }

        false
    }

    fn handle_clipboard_paste_for_thread(
        &mut self,
        ctx: &egui::Context,
        target: &ThreadKey,
        block_paste: bool,
    ) {
        let editor_id = composer_editor_id(target);
        if self.state.pending_composer_paste_thread.as_ref() == Some(target) {
            self.state.pending_composer_paste_thread = None;
            if !self.execute_clipboard_paste_for_thread(ctx, target, true, None) {
                if let Some(txt) = read_clipboard_normalized_plain_text() {
                    insert_rich_text_into_draft(
                        ctx,
                        &mut self.state,
                        target,
                        editor_id,
                        true,
                        &txt,
                        Vec::new(),
                    );
                } else {
                    ctx.memory_mut(|m| m.request_focus(editor_id));
                }
            }
            return;
        }

        if block_paste {
            return;
        }
        let composer_focused = ctx.memory(|m| m.has_focus(editor_id));
        if !composer_focused && ctx.text_edit_focused() {
            return;
        }

        let (rich_paste_triggered, plain_paste_triggered, pasted_egui_image) = ctx.input(|i| {
            let ctrl_v =
                has_exact_key_press(&i.events, Key::V, |m| m.command && !m.shift && !m.alt);
            let ctrl_shift_v =
                has_exact_key_press(&i.events, Key::V, |m| m.command && m.shift && !m.alt);
            let shift_insert =
                has_exact_key_press(&i.events, Key::Insert, |m| m.shift && !m.command && !m.alt);
            let pasted_egui_image = i.events.iter().find_map(|e| {
                if let egui::Event::PasteImage(img) = e {
                    Some(std::sync::Arc::clone(img))
                } else {
                    None
                }
            });
            let paste_image = pasted_egui_image.is_some();
            (
                ctrl_v || shift_insert || paste_image,
                ctrl_shift_v,
                pasted_egui_image,
            )
        });

        if plain_paste_triggered
            && !composer_focused
            && !ctx.text_edit_focused()
            && let Some(plain_text) = read_clipboard_normalized_plain_text()
        {
            insert_rich_text_into_draft(
                ctx,
                &mut self.state,
                target,
                editor_id,
                false,
                &plain_text,
                Vec::new(),
            );
            consume_paste_input(ctx);
            return;
        }

        if !rich_paste_triggered {
            return;
        }

        if self.execute_clipboard_paste_for_thread(
            ctx,
            target,
            composer_focused,
            pasted_egui_image.as_deref(),
        ) {
            consume_paste_input(ctx);
        }
    }

    fn apply_font_zoom_shortcut(&mut self, ctx: &egui::Context) {
        let zoom_delta = ctx.input_mut(|i| {
            if i.consume_key(egui::Modifiers::COMMAND, egui::Key::Equals)
                || i.consume_key(egui::Modifiers::COMMAND, egui::Key::Plus)
                || i.consume_key(
                    egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                    egui::Key::Equals,
                )
            {
                Some(Some(0.05f32))
            } else if i.consume_key(egui::Modifiers::COMMAND, egui::Key::Minus) {
                Some(Some(-0.05f32))
            } else if i.consume_key(egui::Modifiers::COMMAND, egui::Key::Num0) {
                Some(None)
            } else {
                None
            }
        });
        if let Some(delta_opt) = zoom_delta {
            let next_scale = match delta_opt {
                Some(delta) => (self.state.settings.font_scale + delta)
                    .clamp(theme::FONT_SCALE_MIN, theme::FONT_SCALE_MAX),
                None => 1.0,
            };
            if (next_scale - self.state.settings.font_scale).abs() > 0.001 {
                self.state.settings.font_scale = next_scale;
                self.runtime
                    .send(UiCommand::UpdateSettings(self.state.settings.clone()));
            }
        }
    }

    fn can_send_message_to_thread(&self, target: &ThreadKey) -> bool {
        if target.thread_type != ThreadType::Group {
            return true;
        }
        let Some(group) = self.state.groups.get(&target.thread_id) else {
            return true;
        };
        let is_admin = !self.state.self_uid.is_empty()
            && (group.creator_id == self.state.self_uid
                || group.admin_ids.contains(&self.state.self_uid));
        if is_admin {
            return true;
        }
        let setting: zalo_proto::models::GroupSetting = if group.setting_json.trim().is_empty() {
            Default::default()
        } else {
            serde_json::from_str(&group.setting_json).unwrap_or_default()
        };
        setting.lock_send_msg == 0
    }

    fn handle_dropped_files_for_thread(
        &mut self,
        target: &ThreadKey,
        dropped: Vec<egui::DroppedFileHandle>,
    ) -> bool {
        if !self.can_send_message_to_thread(target) {
            let lang = self.state.settings.ui_language.clone();
            self.state.show_toast(
                crate::i18n::tr(&lang, "Chỉ trưởng/phó nhóm được gửi tin nhắn"),
                true,
            );
            return false;
        }
        let before_count = self
            .state
            .drafts
            .get(target)
            .map_or(0, |d| d.attachments.len());
        let mut paths = Vec::new();
        for file in dropped {
            let path = file.path().to_path_buf();
            if path.exists() {
                paths.push(path);
            } else if let Ok(bytes) = file.bytes() {
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("attachment")
                    .to_string();
                self.state.add_pending_bytes_for_thread(target, name, bytes);
            }
        }
        if !paths.is_empty() {
            self.state.add_pending_files_for_thread(target, paths);
        }
        self.state
            .drafts
            .get(target)
            .map_or(0, |d| d.attachments.len())
            > before_count
    }

    fn draft_snapshot(&self, thread: &ThreadKey) -> DraftSnapshot {
        self.state
            .drafts
            .get(thread)
            .map(|d| {
                (
                    d.text.clone(),
                    d.text_styles.clone(),
                    d.mentions.clone(),
                    d.urgency,
                )
            })
            .unwrap_or_default()
    }

    fn draft_matches_snapshot(&self, thread: &ThreadKey, snap: &DraftSnapshot) -> bool {
        match self.state.drafts.get(thread) {
            Some(d) => {
                d.text == snap.0
                    && d.text_styles == snap.1
                    && d.mentions == snap.2
                    && d.urgency == snap.3
            }
            None => snap.0.is_empty() && snap.1.is_empty() && snap.2.is_empty() && snap.3 == 0,
        }
    }

    fn track_main_draft_persist(&mut self, ctx: &egui::Context, now_ms: i64) {
        let cur_thread = if self.state.auth_phase == AuthPhase::Authenticated
            && !self.state.app_lock.locked
            && matches!(self.state.nav_tab, NavTab::Messages | NavTab::Cloud)
        {
            self.state.selected_thread.clone()
        } else {
            None
        };

        if self.main_draft_thread != cur_thread {
            self.flush_main_draft_now();
            self.main_draft_thread = cur_thread.clone();
            self.main_draft_seen = cur_thread.as_ref().map(|t| self.draft_snapshot(t));
        }

        let main_changed = match (&self.main_draft_thread, &self.main_draft_seen) {
            (Some(thread), Some(prev)) => Some(!self.draft_matches_snapshot(thread, prev)),
            (Some(_), None) => None,
            (None, _) => Some(false),
        };
        match main_changed {
            None => {
                if let Some(thread) = &self.main_draft_thread {
                    self.main_draft_seen = Some(self.draft_snapshot(thread));
                }
            }
            Some(true) => {
                if let Some(thread) = self.main_draft_thread.clone() {
                    let cur_snapshot = self.draft_snapshot(&thread);
                    self.main_draft_seen = Some(cur_snapshot.clone());
                    if self.popout_draft_seen.contains_key(&thread) {
                        self.popout_draft_seen.insert(thread.clone(), cur_snapshot);
                        self.popout_draft_pending.remove(&thread);
                    }
                    self.main_draft_pending = Some((thread, now_ms + 380));
                    ctx.request_repaint_after(Duration::from_millis(400));
                }
            }
            Some(false) => {}
        }

        if let Some((_, due_ms)) = &self.main_draft_pending {
            let due_ms = *due_ms;
            if now_ms >= due_ms
                && let Some((pending_thread, _)) = self.main_draft_pending.take()
            {
                self.send_draft_persist(&pending_thread);
            } else if now_ms < due_ms {
                let wait_ms = (due_ms - now_ms).clamp(30, 420) as u64;
                ctx.request_repaint_after(Duration::from_millis(wait_ms));
            }
        }
    }

    fn track_popout_draft_persist(&mut self, ctx: &egui::Context, thread: &ThreadKey, now_ms: i64) {
        match self.popout_draft_seen.get(thread) {
            None => {
                let cur_snapshot = self.draft_snapshot(thread);
                self.popout_draft_seen.insert(thread.clone(), cur_snapshot);
            }
            Some(prev) if !self.draft_matches_snapshot(thread, prev) => {
                let cur_snapshot = self.draft_snapshot(thread);
                self.popout_draft_seen
                    .insert(thread.clone(), cur_snapshot.clone());
                if self.main_draft_thread.as_ref() == Some(thread) {
                    self.main_draft_seen = Some(cur_snapshot);
                    self.main_draft_pending = None;
                }
                self.popout_draft_pending
                    .insert(thread.clone(), now_ms + 380);
                ctx.request_repaint_after(Duration::from_millis(400));
            }
            Some(_) => {}
        }
        if let Some(&due_ms) = self.popout_draft_pending.get(thread) {
            if now_ms >= due_ms {
                self.popout_draft_pending.remove(thread);
                self.send_draft_persist(thread);
            } else {
                let wait_ms = (due_ms - now_ms).clamp(30, 420) as u64;
                ctx.request_repaint_after(Duration::from_millis(wait_ms));
            }
        }
    }

    fn flush_main_draft_now(&mut self) {
        if let Some((thread, _)) = self.main_draft_pending.take() {
            self.send_draft_persist(&thread);
        }
    }

    fn flush_popout_draft_now(&mut self, thread: &ThreadKey) {
        let had_pending = self.popout_draft_pending.remove(thread).is_some();
        self.popout_draft_seen.remove(thread);
        if had_pending {
            self.send_draft_persist(thread);
        }
    }

    fn flush_all_pending_drafts(&mut self) {
        self.flush_main_draft_now();
        let popout_keys: Vec<ThreadKey> = self.popout_draft_pending.keys().cloned().collect();
        for thread in popout_keys {
            self.popout_draft_pending.remove(&thread);
            self.send_draft_persist(&thread);
        }
    }

    fn send_draft_persist(&mut self, thread: &ThreadKey) {
        let snap = self.draft_snapshot(thread);
        if self.last_persisted_drafts.get(thread) == Some(&snap) {
            return;
        }
        let is_empty = snap.0.trim().is_empty()
            && snap.1.is_empty()
            && snap.2.is_empty()
            && snap.3 == 0;
        if is_empty {
            self.last_persisted_drafts.remove(thread);
            self.runtime.send(UiCommand::PersistDraft {
                thread: thread.clone(),
                text: String::new(),
            });
        } else {
            self.last_persisted_drafts
                .insert(thread.clone(), snap.clone());
            self.runtime.send(UiCommand::PersistDraftRich {
                thread: thread.clone(),
                text: snap.0,
                styles: snap.1,
                mentions: snap.2,
                urgency: snap.3,
            });
        }
    }

    fn draw_app_lock_screen(&mut self, ui: &mut egui::Ui, scene_alpha: f32) {
        let lang = self.state.settings.ui_language.clone();
        let pal = theme::resolve_palette(
            self.state.theme,
            self.state.settings.accent_preset,
            self.state.settings.high_contrast_override,
        );
        let dark_mode = theme::resolve_dark_mode(self.state.theme);
        let input_id = egui::Id::unique("app_lock_unlock_input");
        let focus_flag_id = egui::Id::unique("app_lock_autofocused");

        synthesize_standard_clipboard_events(ui.ctx(), true);

        egui::CentralPanel::default()
            .frame(Frame::new().fill(pal.chat_bg))
            .show(ui, |ui| {
                ui.multiply_opacity(scene_alpha);
                let avail = ui.available_size();
                let card_w = 380.0_f32.min((avail.x - 32.0).max(260.0));
                let inner_w = (card_w - 56.0).max(200.0);
                let top_pad = ((avail.y - 340.0) * 0.42).max(16.0);

                ScrollArea::vertical()
                    .id_salt("app_lock_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.add_space(top_pad);

                            Frame::new()
                                .fill(pal.card_bg)
                                .corner_radius(CornerRadius::same(16))
                                .inner_margin(Margin::symmetric(28, 28))
                                .stroke(Stroke::new(1.0, pal.border))
                                .shadow(theme::modal_shadow(dark_mode))
                                .show(ui, |ui| {
                                    ui.set_width(inner_w);
                                    ui.vertical_centered(|ui| {
                                        let (icon_rect, _) = ui.allocate_exact_size(
                                            Vec2::splat(56.0),
                                            Sense::hover(),
                                        );
                                        ui.painter().circle_filled(
                                            icon_rect.center(),
                                            28.0,
                                            pal.selected_bg,
                                        );
                                        ui::icons::paint_icon(
                                            ui.painter(),
                                            icon_rect.center(),
                                            26.0,
                                            ui::icons::IconKind::Lock,
                                            pal.accent_blue,
                                        );

                                        ui.add_space(14.0);
                                        ui.label(theme::bold(
                                            crate::i18n::tr(&lang, "Zalo đang được khóa"),
                                            19.0,
                                            pal.text_primary,
                                        ));
                                        ui.add_space(4.0);
                                        ui.add(
                                            Label::new(theme::regular(
                                                crate::i18n::tr(
                                                    &lang,
                                                    "Nhập mật khẩu để mở khóa ứng dụng",
                                                ),
                                                13.0,
                                                pal.text_secondary,
                                            ))
                                            .selectable(false)
                                            .wrap(),
                                        );

                                        ui.add_space(18.0);
                                        let input_resp = ui.add_sized(
                                            Vec2::new(inner_w, 38.0),
                                            TextEdit::singleline(
                                                &mut self.state.app_lock.unlock_input,
                                            )
                                            .id(input_id)
                                            .password(true)
                                            .hint_text(crate::i18n::tr(&lang, "Mật khẩu khóa"))
                                            .margin(Margin::symmetric(12, 9)),
                                        );
                                        if input_resp.changed() {
                                            self.state.app_lock.unlock_error = None;
                                        }
                                        if !ui.ctx().data(|d| {
                                            d.get_temp::<bool>(focus_flag_id).unwrap_or(false)
                                        }) {
                                            ui.ctx()
                                                .data_mut(|d| d.insert_temp(focus_flag_id, true));
                                            input_resp.request_focus();
                                        }

                                        let enter_pressed = (input_resp.lost_focus()
                                            || input_resp.has_focus())
                                            && ui.input(|i| i.key_pressed(Key::Enter));

                                        if let Some(err) = self.state.app_lock.unlock_error.as_deref()
                                        {
                                            ui.add_space(8.0);
                                            ui.add(
                                                Label::new(theme::regular(
                                                    err,
                                                    12.5,
                                                    pal.danger_red,
                                                ))
                                                .selectable(false)
                                                .wrap(),
                                            );
                                        }

                                        ui.add_space(16.0);
                                        let unlock_btn = egui::Button::new(theme::semibold(
                                            crate::i18n::tr(&lang, "Mở khóa"),
                                            13.5,
                                            Color32::WHITE,
                                        ))
                                        .fill(pal.primary_btn_bg)
                                        .stroke(Stroke::NONE)
                                        .corner_radius(CornerRadius::same(8))
                                        .min_size(Vec2::new(inner_w, 38.0));
                                        let unlock_clicked = ui
                                            .add(unlock_btn)
                                            .on_hover_cursor(CursorIcon::PointingHand)
                                            .clicked();

                                        if unlock_clicked || enter_pressed {
                                            if self.state.app_lock.unlock_input.is_empty() {
                                                self.state.app_lock.unlock_error = Some(
                                                    crate::i18n::tr(
                                                        &lang,
                                                        "Vui lòng nhập mật khẩu khóa.",
                                                    )
                                                    .to_string(),
                                                );
                                                input_resp.request_focus();
                                            } else {
                                                let passcode =
                                                    self.state.app_lock.unlock_input.clone();
                                                self.runtime.send(UiCommand::UnlockApp(passcode));
                                            }
                                        }

                                        ui.add_space(10.0);
                                        let logout_confirm_id =
                                            egui::Id::unique("app_lock_logout_confirm");
                                        let confirming_logout = ui.ctx().data(|d| {
                                            d.get_temp::<bool>(logout_confirm_id).unwrap_or(false)
                                        });
                                        if confirming_logout {
                                            ui.label(theme::regular(
                                                crate::i18n::tr(
                                                    &lang,
                                                    "Bạn có chắc muốn đăng xuất?",
                                                ),
                                                12.5,
                                                pal.text_secondary,
                                            ));
                                            ui.add_space(6.0);
                                            ui.horizontal(|ui| {
                                                let total_w = 188.0;
                                                let pad = ((ui.available_width() - total_w) * 0.5)
                                                    .max(0.0);
                                                ui.add_space(pad);
                                                let cancel_btn = egui::Button::new(theme::regular(
                                                    crate::i18n::tr(&lang, "Hủy"),
                                                    12.5,
                                                    pal.text_primary,
                                                ))
                                                .fill(pal.input_bg)
                                                .min_size(Vec2::new(86.0, 30.0));
                                                if ui
                                                    .add(cancel_btn)
                                                    .on_hover_cursor(CursorIcon::PointingHand)
                                                    .clicked()
                                                {
                                                    ui.ctx().data_mut(|d| {
                                                        d.remove_temp::<bool>(logout_confirm_id);
                                                    });
                                                }
                                                ui.add_space(8.0);
                                                let confirm_btn =
                                                    egui::Button::new(theme::semibold(
                                                        crate::i18n::tr(&lang, "Xác nhận"),
                                                        12.5,
                                                        Color32::WHITE,
                                                    ))
                                                    .fill(pal.danger_btn_bg)
                                                    .min_size(Vec2::new(94.0, 30.0));
                                                if ui
                                                    .add(confirm_btn)
                                                    .on_hover_cursor(CursorIcon::PointingHand)
                                                    .clicked()
                                                {
                                                    ui.ctx().data_mut(|d| {
                                                        d.remove_temp::<bool>(logout_confirm_id);
                                                        d.remove_temp::<bool>(focus_flag_id);
                                                    });
                                                    self.state.app_lock.unlock_input.clear();
                                                    self.state.app_lock.unlock_error = None;
                                                    self.runtime.send(UiCommand::Logout);
                                                }
                                            });
                                        } else {
                                            let logout_btn = egui::Button::new(theme::regular(
                                                crate::i18n::tr(&lang, "Đăng xuất"),
                                                13.0,
                                                pal.text_secondary,
                                            ))
                                            .fill(Color32::TRANSPARENT)
                                            .stroke(Stroke::NONE)
                                            .min_size(Vec2::new(120.0, 32.0));
                                            if ui
                                                .add(logout_btn)
                                                .on_hover_cursor(CursorIcon::PointingHand)
                                                .clicked()
                                            {
                                                ui.ctx().data_mut(|d| {
                                                    d.insert_temp(logout_confirm_id, true);
                                                });
                                            }
                                        }
                                    });
                                });
                            ui.add_space(16.0);
                        });
                    });
            });
    }

    fn draw_app_update_banner(&mut self, ui: &mut egui::Ui) {
        if self.state.update_banner_dismissed {
            return;
        }
        let Some(upd) = self
            .state
            .client_update_info
            .as_ref()
            .filter(|u| u.has_update)
            .cloned()
        else {
            return;
        };

        let pal = theme::resolve_palette(
            self.state.theme,
            self.state.settings.accent_preset,
            self.state.settings.high_contrast_override,
        );
        let lang = self.state.settings.ui_language.clone();
        let ver = if !upd.update_version_text.trim().is_empty() {
            upd.update_version_text.trim().to_string()
        } else if !upd.update_version.trim().is_empty() {
            format!("v{}", upd.update_version.trim())
        } else {
            String::new()
        };
        let release_url = upd
            .extra
            .get("release_url")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let download_url = if !upd.update_url.trim().is_empty() {
            upd.update_url.trim().to_string()
        } else if !release_url.is_empty() {
            release_url.clone()
        } else {
            zalo_proto::GITHUB_RELEASES_FALLBACK_URL.to_string()
        };
        let show_details_btn = !release_url.is_empty() && release_url != download_url;
        let current_ver = format!("v{}", env!("CARGO_PKG_VERSION"));

        egui::Panel::top("app_update_banner")
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(pal.pin_banner_bg)
                    .inner_margin(Margin::symmetric(12, 6))
                    .stroke(Stroke::new(1.0, pal.border)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;

                    Frame::new()
                        .fill(pal.primary_btn_bg)
                        .corner_radius(CornerRadius::same(99))
                        .inner_margin(Margin::symmetric(8, 2))
                        .show(ui, |ui| {
                            ui.label(theme::semibold(
                                crate::i18n::tr(&lang, "Mới"),
                                11.0,
                                Color32::WHITE,
                            ));
                        });

                    let headline = if ver.is_empty() {
                        crate::i18n::tr(&lang, "Có phiên bản mới").to_string()
                    } else {
                        format!(
                            "{} {ver}",
                            crate::i18n::tr(&lang, "Có phiên bản mới")
                        )
                    };
                    ui.label(theme::semibold(&headline, 12.5, pal.text_primary));
                    ui.label(theme::regular(
                        format!("· {} {current_ver}", crate::i18n::tr(&lang, "Đang dùng")),
                        11.5,
                        pal.text_secondary,
                    ));

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let close_resp = ui::icons::icon_button(
                            ui,
                            Vec2::splat(24.0),
                            13.0,
                            ui::icons::IconKind::Close,
                            pal.text_secondary,
                            Color32::TRANSPARENT,
                            pal.hover_bg,
                            pal.hover_bg,
                            false,
                            6.0,
                            crate::i18n::tr(&lang, "Đóng thông báo cập nhật"),
                        );
                        if close_resp.clicked() {
                            self.state.update_banner_dismissed = true;
                        }

                        if ui
                            .add(
                                egui::Button::new(theme::semibold(
                                    crate::i18n::tr(&lang, "Cập nhật"),
                                    12.0,
                                    Color32::WHITE,
                                ))
                                .fill(pal.primary_btn_bg)
                                .corner_radius(CornerRadius::same(6))
                                .min_size(Vec2::new(78.0, 24.0)),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(download_url));
                        }

                        if show_details_btn
                            && ui
                                .add(
                                    egui::Button::new(theme::regular(
                                        crate::i18n::tr(&lang, "Chi tiết"),
                                        12.0,
                                        pal.accent_blue,
                                    ))
                                    .fill(Color32::TRANSPARENT)
                                    .stroke(Stroke::new(1.0, pal.border))
                                    .corner_radius(CornerRadius::same(6))
                                    .min_size(Vec2::new(62.0, 24.0)),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                        {
                            ui.ctx().open_url(egui::OpenUrl::new_tab(release_url));
                        }
                    });
                });
            });
    }

    fn process_pending_drag_out(&mut self) {
        static DRAG_OUT_ACTIVE: AtomicBool = AtomicBool::new(false);
        if DRAG_OUT_ACTIVE.load(Ordering::Acquire) {
            return;
        }
        let Some(paths) = self.state.pending_drag_out.take() else {
            return;
        };
        if paths.is_empty() {
            return;
        }
        if DRAG_OUT_ACTIVE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            self.state.pending_drag_out = Some(paths);
            return;
        }
        struct DragOutGuard;
        impl Drop for DragOutGuard {
            fn drop(&mut self) {
                DRAG_OUT_ACTIVE.store(false, Ordering::Release);
            }
        }
        let _guard = DragOutGuard;
        let outcome = platform::start_file_drag_out(&paths);
        if matches!(outcome, platform::DragOutOutcome::Failed(_)) {
            let lang = self.state.settings.ui_language.clone();
            self.state.show_toast(
                crate::i18n::tr(&lang, "Không thể bắt đầu kéo thả tệp ra ngoài."),
                true,
            );
        }
    }
}

fn json_non_empty_id(val: &serde_json::Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(v) = val.get(*key) {
            if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                return Some(s.to_string());
            }
            if let Some(n) = v.as_i64().filter(|&n| n > 0) {
                return Some(n.to_string());
            }
            if let Some(n) = v.as_u64().filter(|&n| n > 0) {
                return Some(n.to_string());
            }
        }
    }
    None
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &s[prefix.len()..])
}

fn non_empty_uri_part(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn parse_zalo_qr_uri_target(
    raw: &str,
) -> Option<(Option<String>, Option<String>, Option<String>)> {
    let trimmed = raw.trim().trim_matches('"');
    enum UriKind {
        Scheme,
        ZaloMe,
        ZaloApp,
    }
    let (after_host, kind) = if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "zalo://")
    {
        (rest, UriKind::Scheme)
    } else {
        let without_scheme = strip_prefix_ignore_ascii_case(trimmed, "https://")
            .or_else(|| strip_prefix_ignore_ascii_case(trimmed, "http://"))
            .unwrap_or(trimmed);
        let host_end = without_scheme
            .find(['/', '?', '#'])
            .unwrap_or(without_scheme.len());
        let host = &without_scheme[..host_end];
        if host.eq_ignore_ascii_case("zalo.me") || host.eq_ignore_ascii_case("www.zalo.me") {
            (&without_scheme[host_end..], UriKind::ZaloMe)
        } else if host.eq_ignore_ascii_case("zaloapp.com")
            || host.eq_ignore_ascii_case("www.zaloapp.com")
        {
            (&without_scheme[host_end..], UriKind::ZaloApp)
        } else {
            return None;
        }
    };

    let without_frag = after_host.split('#').next().unwrap_or(after_host);
    let (path_raw, query_raw) = without_frag.split_once('?').unwrap_or((without_frag, ""));

    let mut id: Option<String> = None;
    let mut phone: Option<String> = None;
    let mut username: Option<String> = None;

    for pair in query_raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k_raw, v_raw) = pair.split_once('=').unwrap_or((pair, ""));
        match k_raw.trim().to_ascii_lowercase().as_str() {
            "id" | "uid" | "user_id" | "code" | "invite" if id.is_none() => {
                id = non_empty_uri_part(v_raw);
            }
            "phone" | "tel" if phone.is_none() => {
                phone = non_empty_uri_part(v_raw);
            }
            "username" | "user" | "alias" if username.is_none() => {
                username = non_empty_uri_part(v_raw);
            }
            _ => {}
        }
    }

    let segments: Vec<&str> = path_raw
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();

    if segments.len() >= 2 {
        let head = segments[0].to_ascii_lowercase();
        match (kind, head.as_str()) {
            (UriKind::ZaloApp | UriKind::ZaloMe | UriKind::Scheme, "phone")
                if phone.is_none() =>
            {
                phone = non_empty_uri_part(segments[1]);
            }
            (UriKind::ZaloMe | UriKind::Scheme, "alias") if username.is_none() => {
                username = non_empty_uri_part(segments[1]);
            }
            (
                UriKind::ZaloMe,
                "conversation" | "chat" | "user" | "u" | "profile",
            ) if id.is_none() => {
                id = non_empty_uri_part(segments[1]);
            }
            (
                UriKind::Scheme,
                "conversation" | "chat" | "user" | "group" | "u" | "g" | "profile",
            ) if id.is_none() => {
                id = non_empty_uri_part(segments[1]);
            }
            _ => {}
        }
    } else if segments.len() == 1 {
        let head = segments[0].to_ascii_lowercase();
        match kind {
            UriKind::ZaloMe => {
                if !matches!(
                    head.as_str(),
                    "pc" | "download"
                        | "about"
                        | "help"
                        | "privacy"
                        | "terms"
                        | "g"
                        | "group"
                        | "open"
                        | "qr"
                        | "profile"
                        | "phone"
                        | "alias"
                ) && let Some(slug) = non_empty_uri_part(segments[0])
                {
                    let looks_like_phone = slug.starts_with('+')
                        || (slug.len() >= 8 && slug.bytes().all(|b| b.is_ascii_digit()));
                    if looks_like_phone && phone.is_none() {
                        phone = Some(slug);
                    } else if username.is_none() {
                        username = Some(slug);
                    }
                }
            }
            UriKind::Scheme => {
                if !matches!(head.as_str(), "open" | "qr" | "cloud" | "friend-requests")
                    && let Some(slug) = non_empty_uri_part(segments[0])
                {
                    let looks_like_phone = slug.starts_with('+')
                        || (slug.len() >= 8 && slug.bytes().all(|b| b.is_ascii_digit()));
                    if looks_like_phone && phone.is_none() {
                        phone = Some(slug);
                    } else if id.is_none() {
                        id = Some(slug);
                    }
                }
            }
            UriKind::ZaloApp => {}
        }
    }

    (id.is_some() || phone.is_some() || username.is_some()).then_some((id, phone, username))
}

fn apply_theme_visuals(ctx: &egui::Context, settings: &AppSettings) {
    theme::apply_theme_full(
        ctx,
        settings.theme,
        settings.font_scale,
        settings.accent_preset,
        settings.high_contrast_override,
    );
}

fn conv_matches_filter(
    state: &AppState,
    conv: &zalo_store::DbConversation,
    filter: ConvFilter,
    hidden_unlocked: bool,
) -> bool {
    let archived_ok = !state.settings.archived_chat_status || !conv.is_archived;
    match filter {
        ConvFilter::Priority => archived_ok && !conv.is_hidden,
        ConvFilter::Other => {
            state.settings.archived_chat_status && conv.is_archived && !conv.is_hidden
        }
        ConvFilter::Unread => {
            conv.unread_count > 0 && archived_ok && !(conv.is_hidden && !hidden_unlocked)
        }
        ConvFilter::Groups => {
            archived_ok && conv.thread_type == thread_type::GROUP && !conv.is_hidden
        }
        ConvFilter::Strangers => {
            archived_ok
                && conv.thread_type == thread_type::USER
                && !conv.is_cloud
                && conv.thread_id != state.send2me_id
                && conv.thread_id != state.self_uid
                && !conv.is_hidden
                && !state.user_is_oa(&conv.thread_id).0
                && !state.user_is_blocked(&conv.thread_id)
                && state
                    .users
                    .get(&conv.thread_id)
                    .is_none_or(|u| !u.is_friend && u.account_type < 8)
        }
        ConvFilter::Hidden => conv.is_hidden && hidden_unlocked,
    }
}

fn is_thread_capture_protected(state: &AppState, thread: &ThreadKey) -> bool {
    state.is_thread_share_blocked(thread)
}

fn aggregate_transfer_progress(state: &AppState) -> (u64, u64, bool, bool) {
    let mut done: u64 = 0;
    let mut total: u64 = 0;
    let mut any_active = false;
    let mut any_paused = false;
    for item in state.transfer_items.values() {
        if item.finished || item.error.is_some() {
            continue;
        }
        any_active = true;
        if item.paused {
            any_paused = true;
        }
        if let Some(tot) = item.total_bytes.filter(|&b| b > 0) {
            done = done.saturating_add(item.done_bytes.min(tot));
            total = total.saturating_add(tot);
        }
    }
    (done, total, any_active, any_paused)
}

fn composer_editor_id(thread: &ThreadKey) -> egui::Id {
    egui::Id::unique(("composer_text_edit", &thread.thread_id, thread.db_type()))
}

fn focus_composer_for_thread(ctx: &egui::Context, thread: &ThreadKey) {
    ctx.memory_mut(|m| m.request_focus(composer_editor_id(thread)));
    ctx.request_repaint();
}

fn has_exact_key_press(
    events: &[egui::Event],
    target_key: Key,
    match_mods: impl Fn(egui::Modifiers) -> bool,
) -> bool {
    events.iter().any(|event| {
        matches!(
            event,
            egui::Event::Key {
                key,
                modifiers,
                pressed: true,
                ..
            } if *key == target_key && match_mods(*modifiers)
        )
    })
}

fn encode_color_image_to_png(img: &egui::ColorImage) -> Option<Vec<u8>> {
    let w = u32::try_from(img.size[0]).ok()?;
    let h = u32::try_from(img.size[1]).ok()?;
    if w == 0 || h == 0 {
        return None;
    }
    let expected_pixels = img.size[0].checked_mul(img.size[1])?;
    if img.pixels.len() != expected_pixels {
        return None;
    }
    let mut rgba = Vec::with_capacity(expected_pixels.checked_mul(4)?);
    for px in &img.pixels {
        rgba.extend_from_slice(&px.to_srgba_unmultiplied());
    }
    let rgba_img = image::RgbaImage::from_raw(w, h, rgba)?;
    let mut png_bytes = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut png_bytes);
    rgba_img
        .write_to(&mut cursor, image::ImageFormat::Png)
        .ok()?;
    Some(png_bytes)
}

fn consume_exact_key(
    i: &mut egui::InputState,
    target_key: Key,
    match_mods: impl Fn(egui::Modifiers) -> bool,
) -> bool {
    let mut consumed = false;
    i.events.retain(|event| {
        let is_match = matches!(
            event,
            egui::Event::Key {
                key,
                modifiers,
                pressed: true,
                ..
            } if *key == target_key && match_mods(*modifiers)
        );
        consumed |= is_match;
        !is_match
    });
    consumed
}

fn read_clipboard_normalized_plain_text() -> Option<String> {
    platform::read_clipboard_plain_text()
        .filter(|t| !t.is_empty())
        .or_else(|| platform::read_clipboard_text().filter(|t| !t.is_empty()))
}

fn consume_paste_input(ctx: &egui::Context) {
    ctx.input_mut(|i| {
        consume_exact_key(i, Key::V, |m| m.command && !m.alt);
        consume_exact_key(i, Key::Insert, |m| m.shift && !m.command && !m.alt);
        i.events
            .retain(|e| !matches!(e, egui::Event::Paste(_) | egui::Event::PasteImage(_)));
        i.raw
            .events
            .retain(|e| !matches!(e, egui::Event::Paste(_) | egui::Event::PasteImage(_)));
    });
}

fn synthesize_standard_clipboard_events(ctx: &egui::Context, allow_copy_shortcut: bool) {
    let (paste_pressed, cut_pressed, copy_pressed) = ctx.input_mut(|i| {
        let paste = consume_exact_key(i, Key::V, |m| m.command && !m.alt)
            | consume_exact_key(i, Key::Insert, |m| m.shift && !m.command && !m.alt);
        let cut = consume_exact_key(i, Key::X, |m| m.command && !m.shift && !m.alt)
            | consume_exact_key(i, Key::Delete, |m| m.shift && !m.command && !m.alt);
        let copy = if allow_copy_shortcut {
            consume_exact_key(i, Key::C, |m| m.command && !m.shift && !m.alt)
                | consume_exact_key(i, Key::Insert, |m| m.command && !m.shift && !m.alt)
        } else {
            false
        };
        (paste, cut, copy)
    });

    let paste_text = if paste_pressed {
        read_clipboard_normalized_plain_text()
    } else {
        None
    };

    if paste_text.is_some() || cut_pressed || copy_pressed {
        ctx.input_mut(|i| {
            if copy_pressed {
                i.events.push(egui::Event::Copy);
            }
            if cut_pressed {
                i.events.push(egui::Event::Cut);
            }
            if let Some(text) = paste_text {
                i.events.push(egui::Event::Paste(text));
            }
        });
    }
}

fn char_idx_to_byte(text: &str, char_idx: usize) -> usize {
    text.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(text.len())
}

fn text_style_rank(style: TextStyle) -> u8 {
    match style {
        TextStyle::Bold => 0,
        TextStyle::Italic => 1,
        TextStyle::Underline => 2,
        TextStyle::StrikeThrough => 3,
        TextStyle::Red => 4,
        TextStyle::Orange => 5,
        TextStyle::Yellow => 6,
        TextStyle::Green => 7,
        TextStyle::Small => 8,
        TextStyle::Big => 9,
        TextStyle::UnorderedList => 10,
        TextStyle::OrderedList => 11,
        TextStyle::Indent { spaces } => 12u8.saturating_add(spaces.min(200) as u8),
    }
}

fn merge_outgoing_styles(styles: &mut Vec<OutgoingStyle>, max_u16: usize) {
    styles.retain_mut(|s| {
        if s.len == 0 || s.start >= max_u16 {
            return false;
        }
        let end = s.start.saturating_add(s.len).min(max_u16);
        if end <= s.start {
            return false;
        }
        s.len = end - s.start;
        true
    });
    styles.sort_by_key(|s| (text_style_rank(s.style), s.start, s.len));

    let mut merged: Vec<OutgoingStyle> = Vec::with_capacity(styles.len());
    for item in styles.drain(..) {
        if let Some(last) = merged.last_mut()
            && last.style == item.style
            && last.start.saturating_add(last.len) >= item.start
        {
            let new_end = last
                .start
                .saturating_add(last.len)
                .max(item.start.saturating_add(item.len));
            last.len = new_end - last.start;
            continue;
        }
        merged.push(item);
    }
    merged.sort_by_key(|s| (s.start, text_style_rank(s.style)));
    *styles = merged;
}

fn insert_rich_text_into_draft(
    ctx: &egui::Context,
    state: &mut AppState,
    target: &ThreadKey,
    editor_id: egui::Id,
    composer_focused: bool,
    rich_text: &str,
    rich_styles: Vec<OutgoingStyle>,
) {
    let mut te_state = TextEdit::load_state(ctx, editor_id).unwrap_or_default();
    let draft = state.drafts.entry(target.clone()).or_default();

    let total_chars = draft.text.chars().count();
    let (start_char, end_char) = if composer_focused {
        te_state
            .cursor
            .char_range()
            .map(|r| {
                let a = r.primary.index.0.min(total_chars);
                let b = r.secondary.index.0.min(total_chars);
                (a.min(b), a.max(b))
            })
            .unwrap_or((total_chars, total_chars))
    } else {
        (total_chars, total_chars)
    };

    let start_byte = char_idx_to_byte(&draft.text, start_char);
    let end_byte = char_idx_to_byte(&draft.text, end_char);

    let insert_u16 = draft.text[..start_byte].encode_utf16().count();
    let old_end_u16 = draft.text[..end_byte].encode_utf16().count();
    let inserted_u16 = rich_text.encode_utf16().count();
    let deleted_u16 = old_end_u16.saturating_sub(insert_u16);
    let delta_u16 = inserted_u16 as isize - deleted_u16 as isize;

    draft.text.replace_range(start_byte..end_byte, rich_text);

    draft.mentions.retain_mut(|m| {
        let m_end = m.pos.saturating_add(m.len);
        if m_end <= insert_u16 {
            true
        } else if m.pos >= old_end_u16 {
            m.pos = (m.pos as isize + delta_u16).max(0) as usize;
            true
        } else {
            false
        }
    });

    draft.text_styles.retain_mut(|s| {
        let s_end = s.start.saturating_add(s.len);
        if s_end <= insert_u16 {
            true
        } else if s.start >= old_end_u16 {
            s.start = (s.start as isize + delta_u16).max(0) as usize;
            true
        } else if s.start < insert_u16 {
            if s_end > old_end_u16 {
                let new_len = s.len as isize + delta_u16;
                if new_len <= 0 {
                    false
                } else {
                    s.len = new_len as usize;
                    true
                }
            } else {
                s.len = insert_u16.saturating_sub(s.start);
                s.len > 0
            }
        } else if s_end <= old_end_u16 {
            false
        } else {
            s.start = insert_u16.saturating_add(inserted_u16);
            s.len = s_end.saturating_sub(old_end_u16);
            s.len > 0
        }
    });

    for mut rs in rich_styles {
        if rs.len == 0 || rs.start >= inserted_u16 {
            continue;
        }
        rs.len = rs.len.min(inserted_u16 - rs.start);
        rs.start = insert_u16.saturating_add(rs.start);
        draft.text_styles.push(rs);
    }
    let total_u16 = draft.text.encode_utf16().count();
    merge_outgoing_styles(&mut draft.text_styles, total_u16);

    let new_cursor_byte = start_byte + rich_text.len();
    let new_cursor_chars = draft.text[..new_cursor_byte].chars().count();
    te_state
        .cursor
        .set_char_range(Some(CCursorRange::one(CCursor::new(new_cursor_chars))));
    TextEdit::store_state(ctx, editor_id, te_state);
    ctx.memory_mut(|m| m.request_focus(editor_id));
}

fn compute_jump_list_sig(state: &AppState) -> Vec<(String, i32, String)> {
    if state.app_lock.locked || state.auth_phase != AuthPhase::Authenticated {
        return Vec::new();
    }
    let lang = state.settings.ui_language.as_str();
    let mut visible: Vec<&zalo_store::DbConversation> = state
        .conversations
        .iter()
        .filter(|c| !c.is_hidden && !c.is_archived)
        .collect();
    visible.sort_by(|a, b| {
        b.is_pinned
            .cmp(&a.is_pinned)
            .then_with(|| b.last_msg_ts.cmp(&a.last_msg_ts))
            .then_with(|| a.thread_id.cmp(&b.thread_id))
    });
    visible
        .into_iter()
        .take(5)
        .map(|conv| {
            let title = if conv.is_cloud {
                crate::i18n::tr(lang, "Cloud của tôi").to_string()
            } else if conv.thread_type == 0 {
                state.user_display_label(&conv.thread_id, &conv.title)
            } else {
                let thread = ThreadKey::from_db(&conv.thread_id, conv.thread_type);
                popout_thread_title(state, &thread)
            };
            (conv.thread_id.clone(), conv.thread_type, title)
        })
        .collect()
}

fn popout_thread_title(state: &AppState, thread: &ThreadKey) -> String {
    let lang = state.settings.ui_language.as_str();
    if let Some(conv) = state
        .conversations
        .iter()
        .find(|c| c.thread_id == thread.thread_id && c.thread_type == thread.thread_type.as_i32())
    {
        if conv.is_cloud {
            return crate::i18n::tr(lang, "Cloud của tôi").to_string();
        }
        if !conv.title.trim().is_empty() {
            return conv.title.clone();
        }
    }
    match thread.thread_type {
        ThreadType::User => state
            .users
            .get(&thread.thread_id)
            .map(|u| {
                if !u.alias.trim().is_empty() {
                    u.alias.clone()
                } else {
                    u.display_name.clone()
                }
            })
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| crate::i18n::tr(lang, "Cuộc trò chuyện").to_string()),
        ThreadType::Group => state
            .groups
            .get(&thread.thread_id)
            .map(|g| g.name.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| crate::i18n::tr(lang, "Nhóm").to_string()),
    }
}

fn draw_toast_overlay(ctx: &egui::Context, state: &AppState, overlay_id: egui::Id) {
    let cache_id = overlay_id.with("last_toast");
    if let Some(toast) = &state.toast {
        let needs_cache_update = ctx.data(|d| {
            d.get_temp::<(String, bool)>(cache_id)
                .is_none_or(|(txt, err)| txt != toast.text || err != toast.is_error)
        });
        if needs_cache_update {
            ctx.data_mut(|d| {
                d.insert_temp(cache_id, (toast.text.clone(), toast.is_error));
            });
        }
    }
    let vis_t = ui::motion::bool_t(
        ctx,
        overlay_id.with("vis"),
        state.toast.is_some(),
        ui::motion::DUR_POPOVER,
        ui::motion::ease_out_cubic,
    );
    if vis_t <= 0.005 && state.toast.is_none() {
        if ctx.data(|d| d.get_temp::<(String, bool)>(cache_id).is_some()) {
            ctx.data_mut(|d| d.remove_temp::<(String, bool)>(cache_id));
        }
        return;
    }
    let cached_toast;
    let (toast_text, is_error): (&str, bool) = if let Some(toast) = &state.toast {
        (toast.text.as_str(), toast.is_error)
    } else {
        let Some(cached) = ctx.data(|d| d.get_temp::<(String, bool)>(cache_id)) else {
            return;
        };
        cached_toast = cached;
        (cached_toast.0.as_str(), cached_toast.1)
    };
    let pal = theme::resolve_palette(
        state.theme,
        state.settings.accent_preset,
        state.settings.high_contrast_override,
    );
    let bg = if is_error {
        pal.danger_btn_bg
    } else {
        pal.toast_bg
    };
    let max_w = (ctx.content_rect().width() - 64.0).clamp(180.0, 420.0);
    let area_resp = egui::Area::new(overlay_id)
        .order(egui::Order::Tooltip)
        .interactable(false)
        .fade_in(false)
        .anchor(Align2::CENTER_BOTTOM, egui::vec2(0.0, -24.0))
        .show(ctx, |ui| {
            ui.multiply_opacity(vis_t);
            Frame::new()
                .fill(bg)
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(16, 10))
                .stroke(Stroke::new(1.0, Color32::from_black_alpha(40)))
                .show(ui, |ui| {
                    ui.set_max_width(max_w);
                    ui.add(
                        egui::Label::new(egui::RichText::new(toast_text).color(Color32::WHITE))
                            .wrap(),
                    );
                });
        });
    ui::motion::apply_layer_enter_transform(
        ctx,
        area_resp.response.layer_id,
        area_resp.response.rect,
        vis_t,
        12.0,
        0.95,
    );
}

fn draw_drop_hover_overlay(
    ctx: &egui::Context,
    overlay_id: egui::Id,
    lang: &str,
    mode: ThemeMode,
    accent: AccentPreset,
    high_contrast_override: Option<bool>,
    hovered_files: &[egui::HoveredFile],
) {
    let enter_t = ui::motion::enter_t(ctx, overlay_id, 1, ui::motion::DUR_POPOVER);
    let pal = theme::resolve_palette(mode, accent, high_contrast_override);
    let rect = ctx.content_rect();
    let count = hovered_files.len().max(1);
    let first_name = hovered_files
        .first()
        .and_then(|f| {
            f.path
                .as_ref()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
        })
        .unwrap_or_else(|| crate::i18n::tr(lang, "tệp"));
    let label_text = if count == 1 {
        crate::i18n::tr(lang, "Thả \"{name}\" vào đây để gửi").replace("{name}", first_name)
    } else {
        crate::i18n::tr(lang, "Thả {count} tệp vào đây để gửi").replace("{count}", &count.to_string())
    };

    egui::Area::new(overlay_id.with("scrim"))
        .fixed_pos(rect.min)
        .order(egui::Order::Foreground)
        .interactable(false)
        .fade_in(false)
        .show(ctx, |ui| {
            ui.set_min_size(rect.size());
            ui.set_max_size(rect.size());
            ui.multiply_opacity(enter_t);
            ui.painter().rect_filled(
                rect,
                CornerRadius::same(0),
                Color32::from_rgba_unmultiplied(0, 20, 50, 110),
            );
        });

    let card_w = 360.0_f32.min((rect.width() - 48.0).max(200.0));
    let card_resp = egui::Area::new(overlay_id)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .order(egui::Order::Foreground)
        .interactable(false)
        .fade_in(false)
        .show(ctx, |ui| {
            ui.multiply_opacity(enter_t);
            let (card_rect, _) =
                ui.allocate_exact_size(egui::vec2(card_w, 140.0), Sense::hover());
            let painter = ui.painter();
            let card_bg = Color32::from_rgba_unmultiplied(
                pal.card_bg.r(),
                pal.card_bg.g(),
                pal.card_bg.b(),
                245,
            );
            painter.rect(
                card_rect,
                CornerRadius::same(16),
                card_bg,
                Stroke::new(2.0, pal.accent_blue),
                egui::StrokeKind::Inside,
            );
            ui::icons::paint_icon(
                painter,
                egui::pos2(card_rect.center().x, card_rect.center().y - 20.0),
                32.0,
                ui::icons::IconKind::Paperclip,
                pal.accent_blue,
            );
            painter.text(
                egui::pos2(card_rect.center().x, card_rect.center().y + 20.0),
                Align2::CENTER_CENTER,
                label_text,
                egui::FontId::proportional(15.0),
                pal.text_primary,
            );
        });
    ctx.move_to_top(card_resp.response.layer_id);
    ui::motion::apply_layer_enter_transform(
        ctx,
        card_resp.response.layer_id,
        card_resp.response.rect,
        enter_t,
        10.0,
        0.96,
    );
}

impl eframe::App for ZaloApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        if self.is_glass_active() {
            [0.0, 0.0, 0.0, 0.0]
        } else {
            let pal = theme::resolve_palette(
                self.state.theme,
                self.state.settings.accent_preset,
                self.state.settings.high_contrast_override,
            );
            let [r, g, b, _] = pal.chat_bg.to_normalized_gamma_f32();
            [r, g, b, 1.0]
        }
    }

    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let modal_was_none = matches!(self.state.modal, ModalKind::None);
        let had_incoming_call = self.state.incoming_call.is_some();
        self.drain_events(ctx);
        if (modal_was_none && !matches!(self.state.modal, ModalKind::None)
            || (!had_incoming_call && self.state.incoming_call.is_some()))
            && !self.state.app_lock.locked
            && (self.focused_popout_thread.is_some()
                || self.prev_focused_popout.is_some()
                || self.hidden_to_tray
                || ctx.input(|i| i.viewport().minimized.unwrap_or(false)))
        {
            self.restore_and_focus_main_window(ctx);
        }
        let minimized_now = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        if should_poll_gpu_and_trim_in_logic(
            !self.state.popout_threads.is_empty(),
            self.hidden_to_tray,
            minimized_now,
            self.background_trim_stage,
        ) {
            if let Some(rs) = frame.wgpu_render_state() {
                let _ = rs.device.poll(eframe::wgpu::PollType::wait_indefinitely());
            }
            platform::trim_process_memory();
            self.background_trim_stage = BackgroundTrimStage::Sleeping;
        }
        let now_ms = Utc::now().timestamp_millis();
        self.state.prune_expired(now_ms);
        if self.state.hidden_unlocked_until_ms > 0 && now_ms >= self.state.hidden_unlocked_until_ms
        {
            self.state.hidden_unlocked_until_ms = 0;
            self.close_content_modals_on_hidden_lock(ctx);
        }
        if !self.state.is_hidden_unlocked(now_ms) {
            self.enforce_hidden_lock_state(ctx, now_ms);
        }
        if self.state.incoming_call.is_some() {
            let recv_ms = *self.incoming_call_received_ms.get_or_insert(now_ms);
            if now_ms.saturating_sub(recv_ms) >= 60_000 {
                self.state.incoming_call = None;
                self.incoming_call_received_ms = None;
                self.incoming_call_muted = false;
                if matches!(self.state.modal, ModalKind::IncomingCall(_)) {
                    self.close_active_modal(ctx);
                }
                self.runtime.send(UiCommand::DismissIncomingCall);
            }
        } else {
            self.incoming_call_received_ms = None;
            self.incoming_call_muted = false;
        }

        if self.startup_minimize_pending {
            self.startup_minimize_pending = false;
            if self.state.settings.close_to_tray {
                self.hide_main_window_to_tray(ctx);
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
        }

        self.process_toast_actions(ctx, now_ms);

        let has_activity = ctx.input(|i| {
            i.pointer.any_pressed()
                || i.pointer.any_released()
                || i.pointer.delta().length_sq() > 0.0
                || i.events.iter().any(|e| {
                    matches!(
                        e,
                        egui::Event::PointerMoved(_)
                            | egui::Event::PointerButton { .. }
                            | egui::Event::MouseWheel { .. }
                            | egui::Event::Key { .. }
                            | egui::Event::Text(_)
                            | egui::Event::Paste(_)
                            | egui::Event::Touch { .. }
                    )
                })
        });
        if has_activity {
            self.last_user_activity_ms = now_ms;
        }

        let os_session_locked = platform::take_os_session_locked_event();
        if self.state.auth_phase == AuthPhase::Authenticated
            && self.state.app_lock.enabled
            && !self.state.app_lock.locked
        {
            let timed_out = self.state.app_lock.timeout_mins > 0
                && self.state.app_lock.last_activity_ms > 0
                && now_ms.saturating_sub(self.state.app_lock.last_activity_ms)
                    >= i64::from(self.state.app_lock.timeout_mins).saturating_mul(60_000);
            if os_session_locked
                || timed_out
                || ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::L))
            {
                self.lock_app(ctx);
            } else if has_activity || self.state.app_lock.last_activity_ms <= 0 {
                self.state.app_lock.last_activity_ms = now_ms;
            }
        } else if !self.state.app_lock.enabled
            && self.state.auth_phase == AuthPhase::Authenticated
            && !self.state.app_lock.locked
            && matches!(self.state.modal, ModalKind::None)
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::L))
        {
            self.state.modal = ModalKind::AppLockSetup {
                disabling: false,
                passcode: String::new(),
                confirm_passcode: String::new(),
                current_passcode: String::new(),
                timeout_mins: self.state.settings.app_lock_timeout_mins,
                error: None,
            };
        }

        if self.state.app_lock.locked
            && (!self.state.popout_threads.is_empty()
                || !self.tracked_popout_threads.is_empty()
                || self.focused_popout_thread.is_some()
                || self.prev_focused_popout.is_some())
        {
            self.close_all_popout_threads(ctx);
        }
        if self.state.voip.in_call && matches!(self.state.modal, ModalKind::IncomingCall(_))
        {
            self.state.incoming_call = None;
            self.incoming_call_received_ms = None;
            self.incoming_call_muted = false;
            self.close_active_modal(ctx);
        }

        if platform::poll_screenshot_hotkey()
            && self.state.auth_phase == AuthPhase::Authenticated
            && !self.state.app_lock.locked
        {
            self.runtime.send(UiCommand::CaptureScreenshot {
                target: self
                    .focused_popout_thread
                    .clone()
                    .or_else(|| self.state.selected_thread.clone()),
                hide_window: self.state.settings.screenshot_hotkey_hide_window,
            });
        }

        if platform::take_toggle_window_hotkey_pressed() {
            self.startup_minimize_pending = false;
            let minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
            if self.hidden_to_tray || minimized || !platform::is_main_window_foreground() {
                self.restore_and_focus_main_window(ctx);
            } else if self.state.settings.close_to_tray {
                self.save_current_geometry(ctx);
                self.hide_main_window_to_tray(ctx);
            } else {
                self.save_current_geometry(ctx);
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
        }

        while let Some(ev) = platform::poll_tray_event() {
            match ev {
                TrayEvent::ShowWindow => {
                    self.restore_and_focus_main_window(ctx);
                }
                TrayEvent::ToggleWindow => {
                    self.startup_minimize_pending = false;
                    let minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
                    if self.hidden_to_tray || minimized || !platform::is_main_window_foreground() {
                        self.restore_and_focus_main_window(ctx);
                    } else {
                        self.save_current_geometry(ctx);
                        self.hide_main_window_to_tray(ctx);
                    }
                }
                TrayEvent::FocusThread(tid, ttype_u8) => {
                    self.restore_and_focus_main_window_with_reload(ctx, false);
                    if matches!(
                        self.state.auth_phase,
                        AuthPhase::Initializing | AuthPhase::ConnectingSession
                    ) || (self.state.auth_phase == AuthPhase::Authenticated
                        && self.state.app_lock.locked)
                    {
                        if self.pending_toast_actions.len() >= 32 {
                            self.pending_toast_actions.remove(0);
                        }
                        self.pending_toast_actions.push(ToastAction::FocusThread {
                            thread_id: tid,
                            thread_type: i32::from(ttype_u8),
                        });
                    } else if self.state.auth_phase == AuthPhase::Authenticated {
                        let ttype = i32::from(ttype_u8);
                        let is_locked_hidden = self.state.conversations.iter().any(|c| {
                            c.thread_id == tid
                                && c.thread_type == ttype
                                && c.is_hidden
                                && !self.state.is_hidden_unlocked(now_ms)
                        });
                        if is_locked_hidden {
                            self.reload_active_thread_if_evicted();
                        } else {
                            let key = ThreadKey::from_db(&tid, ttype);
                            let is_cloud = !self.state.send2me_id.is_empty()
                                && tid == self.state.send2me_id
                                && ttype_u8 == 0;
                            self.state.modal = ModalKind::None;
                            self.state.clear_transient_chat_state();
                            self.state.selected_thread = Some(key.clone());
                            self.state.nav_tab = if is_cloud {
                                NavTab::Cloud
                            } else {
                                NavTab::Messages
                            };
                            self.state.scroll_to_selected_conv = true;
                            let map_key = AppState::thread_map_key(&key.thread_id, key.thread_type);
                            if !self.state.messages_by_thread.contains_key(&map_key) {
                                self.state.thread_awaiting_reload.insert(key.clone());
                            }
                            self.runtime.send(UiCommand::SelectConversation(key));
                        }
                    }
                }
                TrayEvent::ToggleMuteSound => {
                    let mut updated = self.state.settings.clone();
                    updated.sound_enabled = !updated.sound_enabled;
                    self.state.settings = updated.clone();
                    self.runtime.send(UiCommand::UpdateSettings(updated));
                }
                TrayEvent::ToggleAutoStart => {
                    let target = !self.state.settings.auto_start_windows;
                    self.runtime.send(UiCommand::SetAutoStart(target));
                }
                TrayEvent::ExitApp => {
                    self.allow_exit = true;
                    self.save_current_geometry(ctx);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }

        let close_requested = ctx.input(|i| i.viewport().close_requested());
        if close_requested
            && self.state.settings.close_to_tray
            && self.state.auth_phase == AuthPhase::Authenticated
            && !self.allow_exit
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.save_current_geometry(ctx);
            self.hide_main_window_to_tray(ctx);
        } else if close_requested {
            self.save_current_geometry(ctx);
        }

        let (raw_focused, minimized) = ctx.input(|i| {
            (
                i.viewport().focused.unwrap_or(i.focused),
                i.viewport().minimized.unwrap_or(false),
            )
        });
        if !self.hidden_to_tray && minimized && self.state.popout_threads.is_empty() {
            let since = *self.minimized_since_ms.get_or_insert(now_ms);
            if now_ms.saturating_sub(since) >= 15_000
                && self.background_trim_stage == BackgroundTrimStage::Active
            {
                self.state.enter_background_low_ram_mode(ctx);
                self.runtime.send(UiCommand::EnterBackgroundLowRam);
                self.background_trim_stage = BackgroundTrimStage::FlushTextures;
                ctx.request_repaint();
            }
        } else if !self.hidden_to_tray && !minimized {
            if self.minimized_since_ms.is_some()
                || self.background_trim_stage != BackgroundTrimStage::Active
                || self.state.background_messages_evicted
            {
                self.minimized_since_ms = None;
                self.background_trim_stage = BackgroundTrimStage::Active;
                self.state.background_messages_evicted = false;
                self.last_taskbar_unread = -1;
                self.applied_taskbar_progress = None;
                self.reload_active_thread_if_evicted();
                ctx.request_repaint();
            }
        } else if !self.hidden_to_tray {
            self.minimized_since_ms = None;
        }

        let win_visible = !self.hidden_to_tray && !minimized;
        let raw_visible_focused = win_visible && raw_focused;
        if raw_visible_focused && !self.last_raw_focused {
            self.last_user_activity_ms = now_ms;
        }
        self.last_raw_focused = raw_visible_focused;

        let user_is_idle =
            now_ms.saturating_sub(self.last_user_activity_ms) >= USER_IDLE_NOTIFICATION_MS;
        let effective_focused = raw_focused && !user_is_idle;
        let pinned_to_bottom = self.state.selected_thread.as_ref().is_none_or(|t| {
            self.state.thread_pinned_to_bottom.contains(t)
                && !self.state.thread_viewing_history.contains(t)
        });
        let win_active = win_visible && effective_focused;
        if win_active && !self.main_window_active {
            platform::stop_taskbar_flash();
        }
        if let Some(cmd) = poll_window_visibility_change(
            &mut self.last_window_visible,
            &mut self.last_window_active,
            win_visible,
            effective_focused,
            pinned_to_bottom,
        ) {
            self.runtime.send(cmd);
        }

        self.main_window_active = win_active;
        if self.state.auth_phase == AuthPhase::Authenticated {
            if win_active && self.focused_popout_thread.is_some() {
                self.focused_popout_thread = None;
                self.sync_popout_focus();
            }
            if self.state.app_lock.locked
                || ((self.hidden_to_tray || minimized) && self.state.popout_threads.is_empty())
            {
                self.sync_ping_active(false);
            }
        }

        self.apply_theme_if_changed(ctx);
        self.sync_window_glass_backdrop();

        if self.state.settings.always_on_top != self.applied_always_on_top {
            self.applied_always_on_top = self.state.settings.always_on_top;
            let level = if self.applied_always_on_top {
                egui::WindowLevel::AlwaysOnTop
            } else {
                egui::WindowLevel::Normal
            };
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(level));
        }

        let capture_protected = self.state.auth_phase == AuthPhase::Authenticated
            && !self.state.app_lock.locked
            && self
                .state
                .selected_thread
                .as_ref()
                .is_some_and(|t| is_thread_capture_protected(&self.state, t));
        if capture_protected != self.applied_capture_protected {
            self.applied_capture_protected = capture_protected;
            platform::set_window_capture_protection(capture_protected);
        }

        let (done_bytes, total_bytes, any_active, any_paused) =
            aggregate_transfer_progress(&self.state);
        let (taskbar_sig, taskbar_frac) = if any_active {
            let frac = if total_bytes > 0 {
                (done_bytes as f32 / total_bytes as f32).clamp(0.0, 1.0)
            } else {
                let mut sum = 0.0f32;
                let mut cnt = 0usize;
                for item in self.state.transfer_items.values() {
                    if !item.finished && item.error.is_none() {
                        sum += item.progress.clamp(0.0, 1.0);
                        cnt += 1;
                    }
                }
                if cnt > 0 {
                    (sum / cnt as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                }
            };
            let quantized = (frac * 1000.0).round() as u64;
            (Some((quantized, any_paused)), Some(frac))
        } else {
            (None, None)
        };
        if taskbar_sig != self.applied_taskbar_progress {
            self.applied_taskbar_progress = taskbar_sig;
            platform::set_taskbar_download_progress(taskbar_frac, any_paused);
        }

        let unread = if self.state.auth_phase == AuthPhase::Authenticated
            && !self.state.app_lock.locked
        {
            self.state.unread_badge_count()
        } else {
            0
        };
        if unread != self.last_title_unread {
            self.last_title_unread = unread;
            let title = if unread > 0 {
                format!("Zalo ({unread})")
            } else {
                "Zalo".to_string()
            };
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        }

        if unread != self.last_taskbar_unread {
            self.last_taskbar_unread = unread;
            platform::set_taskbar_unread_badge(unread);
            if unread <= 0 {
                platform::stop_taskbar_flash();
            }
        }

        let tray_status = (
            u32::try_from(unread.max(0)).unwrap_or(0),
            !self.state.settings.sound_enabled,
            self.state.settings.auto_start_windows,
        );
        if self.last_tray_status != Some(tray_status) {
            self.last_tray_status = Some(tray_status);
            platform::update_tray_status(tray_status.0, tray_status.1, tray_status.2);
        }

        if self.state.app_lock.locked || self.state.auth_phase != AuthPhase::Authenticated {
            self.last_jump_list_inputs = None;
            if self.last_jump_list_sig.as_ref().is_none_or(|s| !s.is_empty()) {
                let empty = Vec::new();
                platform::update_windows_jump_list(&empty);
                self.last_jump_list_sig = Some(empty);
            }
        } else {
            let inputs_changed = match &self.last_jump_list_inputs {
                Some((rev, u_len, g_len, lang)) => {
                    *rev != self.state.conversations_rev
                        || *u_len != self.state.users.len()
                        || *g_len != self.state.groups.len()
                        || lang != &self.state.settings.ui_language
                }
                None => true,
            };
            if inputs_changed {
                self.last_jump_list_inputs = Some((
                    self.state.conversations_rev,
                    self.state.users.len(),
                    self.state.groups.len(),
                    self.state.settings.ui_language.clone(),
                ));
                let jump_list_sig = compute_jump_list_sig(&self.state);
                if self.last_jump_list_sig.as_ref() != Some(&jump_list_sig) {
                    platform::update_windows_jump_list(&jump_list_sig);
                    self.last_jump_list_sig = Some(jump_list_sig);
                }
            }
        }

        if !(self.hidden_to_tray && self.state.popout_threads.is_empty()) {
            self.update_debounced_spell_check(ctx, now_ms);

            if now_ms - self.last_geometry_check_ms >= 1_500 {
                self.last_geometry_check_ms = now_ms;
                self.save_current_geometry(ctx);
            }
        }

        if self.state.active_voice_recording.is_some() {
            ctx.request_repaint_after(Duration::from_millis(60));
        } else if self.hidden_to_tray && self.state.popout_threads.is_empty() {
            if matches!(
                self.background_trim_stage,
                BackgroundTrimStage::FlushTextures | BackgroundTrimStage::WaitGpuAndTrim
            ) {
                ctx.request_repaint();
            } else {
                let mut bg_wake: Option<Duration> = None;
                if self.state.auth_phase == AuthPhase::Authenticated {
                    if self.state.app_lock.enabled
                        && !self.state.app_lock.locked
                        && self.state.app_lock.timeout_mins > 0
                        && self.state.app_lock.last_activity_ms > 0
                    {
                        let deadline = self.state.app_lock.last_activity_ms.saturating_add(
                            i64::from(self.state.app_lock.timeout_mins).saturating_mul(60_000),
                        );
                        let lock_wake =
                            Duration::from_millis(deadline.saturating_sub(now_ms).max(50) as u64);
                        bg_wake = Some(bg_wake.map_or(lock_wake, |cur| cur.min(lock_wake)));
                    }
                    if self.state.hidden_pin_md5.is_some()
                        && self.state.hidden_unlocked_until_ms > now_ms
                    {
                        let hidden_wake = Duration::from_millis(
                            (self.state.hidden_unlocked_until_ms - now_ms).max(50) as u64,
                        );
                        bg_wake = Some(bg_wake.map_or(hidden_wake, |cur| cur.min(hidden_wake)));
                    }
                }
                if self.state.incoming_call.is_some() {
                    let call_wake = Duration::from_millis(500);
                    bg_wake = Some(bg_wake.map_or(call_wake, |cur| cur.min(call_wake)));
                }
                if let Some(dur) = bg_wake {
                    ctx.request_repaint_after(dur);
                }
            }
        } else {
            let auth_needs_tick = self.state.auth_phase != AuthPhase::Authenticated
                && ((self.state.password_login.method == LoginMethod::Qr
                    && matches!(
                        self.state.auth_phase,
                        AuthPhase::QrReady { .. } | AuthPhase::QrRateLimited { .. }
                    ))
                    || self.state.password_login.security_question.is_some()
                    || (self.state.password_login.method == LoginMethod::PhonePassword
                        && self.state.password_login.captcha_expires_at_ms > 0));
            let needs_periodic_tick = self.state.audio_snapshot.is_playing
                || self.state.video_player.as_ref().is_some_and(|v| v.is_playing)
                || self.state.webcam_state.recording
                || self.state.doc_preview_meta.pdf_loading
                || !self.state.transfer_progress.is_empty()
                || any_active
                || self.state.active_message_effect.is_some()
                || auth_needs_tick
                || !self.state.typing_by_thread.is_empty()
                || self.state.highlight_msg_id.is_some()
                || self.state.incoming_call.is_some()
                || self.state.voip.in_call;
            if needs_periodic_tick {
                ctx.request_repaint_after(Duration::from_millis(200));
            } else {
                let mut wake_after: Option<Duration> = None;
                if let Some(toast) = &self.state.toast {
                    let rem_ms = toast.expires_at_ms.saturating_sub(now_ms).max(16) as u64;
                    let toast_wake = Duration::from_millis(rem_ms);
                    wake_after = Some(wake_after.map_or(toast_wake, |cur| cur.min(toast_wake)));
                }
                if self.state.auth_phase == AuthPhase::Authenticated {
                    if self.state.app_lock.enabled
                        && !self.state.app_lock.locked
                        && self.state.app_lock.timeout_mins > 0
                    {
                        wake_after = Some(Duration::from_secs(2));
                    }
                    if self.state.hidden_pin_md5.is_some()
                        && self.state.hidden_unlocked_until_ms > now_ms
                    {
                        let rem_ms = (self.state.hidden_unlocked_until_ms - now_ms).max(50) as u64;
                        let hidden_wake = Duration::from_millis(rem_ms.min(2_000));
                        wake_after = Some(match wake_after {
                            Some(cur) => cur.min(hidden_wake),
                            None => hidden_wake,
                        });
                    }
                }
                if win_visible && effective_focused {
                    let idle_rem_ms = USER_IDLE_NOTIFICATION_MS
                        .saturating_sub(now_ms.saturating_sub(self.last_user_activity_ms))
                        .max(50) as u64;
                    let idle_wake = Duration::from_millis(idle_rem_ms);
                    wake_after = Some(wake_after.map_or(idle_wake, |cur| cur.min(idle_wake)));
                }
                if !self.hidden_to_tray && minimized && self.state.popout_threads.is_empty() {
                    if matches!(
                        self.background_trim_stage,
                        BackgroundTrimStage::FlushTextures | BackgroundTrimStage::WaitGpuAndTrim
                    ) {
                        ctx.request_repaint();
                    } else if self.background_trim_stage == BackgroundTrimStage::Active
                        && let Some(since) = self.minimized_since_ms
                    {
                        let rem_ms =
                            15_000i64.saturating_sub(now_ms.saturating_sub(since)).max(50) as u64;
                        let trim_wake = Duration::from_millis(rem_ms);
                        wake_after = Some(match wake_after {
                            Some(cur) => cur.min(trim_wake),
                            None => trim_wake,
                        });
                    }
                }
                if let Some(dur) = wake_after {
                    ctx.request_repaint_after(dur);
                }
            }
        }
        self.process_pending_drag_out();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if (self.hidden_to_tray || self.background_trim_stage != BackgroundTrimStage::Active)
            && self.state.popout_threads.is_empty()
        {
            if self.background_trim_stage == BackgroundTrimStage::FlushTextures {
                self.background_trim_stage = BackgroundTrimStage::WaitGpuAndTrim;
                ui.ctx().request_repaint();
            }
            return;
        }
        self.state.advance_ui_frame();
        let top_scene_key: u64 = if self.state.app_lock.locked {
            0
        } else if self.state.auth_phase != AuthPhase::Authenticated {
            1
        } else {
            2
        };
        let top_scene_t = ui::motion::enter_t(
            ui.ctx(),
            egui::Id::unique("zalo_top_scene"),
            top_scene_key,
            ui::motion::DUR_SCENE,
        );
        let top_scene_alpha = 0.35 + 0.65 * top_scene_t;
        if top_scene_key != 2 {
            ui::motion::reset_enter(ui.ctx(), egui::Id::unique("zalo_nav_tab_scene"));
        }

        if self.state.app_lock.locked {
            if !self.state.popout_threads.is_empty()
                || !self.tracked_popout_threads.is_empty()
                || self.focused_popout_thread.is_some()
                || self.prev_focused_popout.is_some()
            {
                self.close_all_popout_threads(ui.ctx());
            }
            self.draw_app_lock_screen(ui, top_scene_alpha);
            return;
        }

        self.draw_app_update_banner(ui);

        if self.state.auth_phase != AuthPhase::Authenticated {
            synthesize_standard_clipboard_events(ui.ctx(), true);
            let prev_opacity = ui.opacity();
            ui.multiply_opacity(top_scene_alpha);
            ui::login_view::draw(ui, &mut self.state, &self.runtime);
            ui.set_opacity(prev_opacity);
        } else {
            self.ensure_zalo_emoji_atlas_requested();
            self.handle_authenticated_shortcuts(ui);

            let (dropped, hovered_files) = ui.ctx().input(|i| {
                (
                    clone_non_empty(&i.raw.dropped_files),
                    clone_non_empty(&i.raw.hovered_files),
                )
            });
            if hovered_files.is_empty() && dropped.is_empty() {
                self.state.drop_target_thread = None;
            }
            if !dropped.is_empty() {
                let target_thread = self
                    .state
                    .drop_target_thread
                    .take()
                    .or_else(|| self.state.selected_thread.clone());
                if let Some(target) = target_thread {
                    if self.state.selected_thread.as_ref() != Some(&target) {
                        self.state.selected_thread = Some(target.clone());
                        self.state.nav_tab = NavTab::Messages;
                        self.runtime
                            .send(UiCommand::SelectConversation(target.clone()));
                    }
                    if self.handle_dropped_files_for_thread(&target, dropped) {
                        self.focus_main_composer_if_active(ui.ctx(), &target);
                    }
                }
            }

            let viewport_w = ui.ctx().content_rect().width();
            if viewport_w < RESPONSIVE_DRAWER_THRESHOLD_WIDTH
                && self.last_viewport_width >= RESPONSIVE_DRAWER_THRESHOLD_WIDTH
            {
                self.state.right_drawer_open = false;
            }
            self.last_viewport_width = viewport_w;

            let prev_opacity = ui.opacity();
            ui.multiply_opacity(top_scene_alpha);
            ui::nav_rail::draw(ui, &mut self.state, &self.runtime);

            let tab_t = ui::motion::enter_t(
                ui.ctx(),
                egui::Id::unique("zalo_nav_tab_scene"),
                self.state.nav_tab as u64,
                ui::motion::DUR_SCENE,
            );
            let central_alpha = 0.35 + 0.65 * top_scene_t.min(tab_t);

            let accent = self.state.settings.accent_preset;
            let high_contrast = self.state.settings.high_contrast_override;
            let glass_active = self.is_glass_active();
            match self.state.nav_tab {
                NavTab::Messages => {
                    let want_drawer =
                        self.state.right_drawer_open && self.state.selected_thread.is_some();
                    let drawer_t = ui::motion::bool_t(
                        ui.ctx(),
                        egui::Id::unique("right_drawer_slide"),
                        want_drawer,
                        ui::motion::DUR_DRAWER,
                        ui::motion::ease_drawer,
                    );
                    let narrow_with_drawer = viewport_w < RESPONSIVE_DRAWER_THRESHOLD_WIDTH
                        && drawer_t > 0.5
                        && self.state.selected_thread.is_some();
                    if !narrow_with_drawer {
                        ui::conversation_list::draw(ui, &mut self.state, &self.runtime);
                    }
                    if drawer_t > 0.005 && self.state.selected_thread.is_some() {
                        ui::right_drawer::draw_animated(
                            ui,
                            &mut self.state,
                            &self.runtime,
                            drawer_t,
                        );
                    }
                    let pal = theme::resolve_palette(self.state.theme, accent, high_contrast);
                    let outer_fill = if glass_active && self.state.selected_thread.is_some() {
                        Color32::TRANSPARENT
                    } else {
                        pal.chat_bg
                    };
                    ui.set_opacity(prev_opacity);
                    egui::CentralPanel::default()
                        .frame(Frame::new().fill(outer_fill))
                        .show(ui, |ui| {
                            ui.multiply_opacity(central_alpha);
                            ui::chat_view::draw(ui, &mut self.state, &self.runtime);
                        });
                }
                NavTab::Contacts => {
                    let pal = theme::resolve_palette(self.state.theme, accent, high_contrast);
                    let outer_fill = if glass_active {
                        Color32::TRANSPARENT
                    } else {
                        pal.chat_bg
                    };
                    ui.set_opacity(prev_opacity);
                    egui::CentralPanel::default()
                        .frame(Frame::new().fill(outer_fill))
                        .show(ui, |ui| {
                            ui.multiply_opacity(central_alpha);
                            ui::contacts_view::draw(ui, &mut self.state, &self.runtime);
                        });
                }
                NavTab::Cloud => {
                    let pal = theme::resolve_palette(self.state.theme, accent, high_contrast);
                    let outer_fill = if glass_active {
                        Color32::TRANSPARENT
                    } else {
                        pal.chat_bg
                    };
                    ui.set_opacity(prev_opacity);
                    egui::CentralPanel::default()
                        .frame(Frame::new().fill(outer_fill))
                        .show(ui, |ui| {
                            ui.multiply_opacity(central_alpha);
                            ui::contacts_view::draw_cloud_workspace(
                                ui,
                                &mut self.state,
                                &self.runtime,
                            );
                        });
                }
                NavTab::Todo => {
                    let pal = theme::resolve_palette(self.state.theme, accent, high_contrast);
                    let outer_fill = if glass_active {
                        Color32::TRANSPARENT
                    } else {
                        pal.chat_bg
                    };
                    ui.set_opacity(prev_opacity);
                    egui::CentralPanel::default()
                        .frame(Frame::new().fill(outer_fill))
                        .show(ui, |ui| {
                            ui.multiply_opacity(central_alpha);
                            ui::contacts_view::draw_todo_workspace(
                                ui,
                                &mut self.state,
                                &self.runtime,
                            );
                        });
                }
            }
            ui.set_opacity(prev_opacity);

            let drop_overlay_id = egui::Id::unique("zalo_drop_overlay");
            if !hovered_files.is_empty()
                && self.state.drop_target_thread.is_none()
                && self.state.selected_thread.is_some()
            {
                draw_drop_hover_overlay(
                    ui.ctx(),
                    drop_overlay_id,
                    &self.state.settings.ui_language,
                    self.state.theme,
                    self.state.settings.accent_preset,
                    self.state.settings.high_contrast_override,
                    &hovered_files,
                );
            } else {
                ui::motion::reset_enter(ui.ctx(), drop_overlay_id);
            }

            let prev_modal_is_none = matches!(self.state.modal, ModalKind::None);
            let mut any_popout_focused = false;
            let mut any_popout_active = false;
            let mut pop_lock_requested = false;
            self.focused_popout_thread = None;
            let now_ms = Utc::now().timestamp_millis();
            self.track_main_draft_persist(ui.ctx(), now_ms);
            let mut close_threads: Vec<ThreadKey> = Vec::new();
            let popout_threads = clone_non_empty(&self.state.popout_threads);
            for thread in &popout_threads {
                if self.tracked_popout_threads.insert(thread.clone()) {
                    self.runtime.send(UiCommand::OpenPopoutThread(thread.clone()));
                }
            }
            let closed_externally: Vec<ThreadKey> = self
                .tracked_popout_threads
                .iter()
                .filter(|t| !popout_threads.contains(t))
                .cloned()
                .collect();
            for thread in closed_externally {
                self.close_popout_thread_clean(ui.ctx(), &thread);
            }
            for thread in popout_threads {
                let map_key = AppState::thread_map_key(&thread.thread_id, thread.thread_type);
                let viewport_id = egui::ViewportId::from_hash_of(("popout_thread", &map_key));
                let pop_title = format!("{} - Zalo", popout_thread_title(&self.state, &thread));
                let is_popout_top = self.state.popout_always_on_top.contains(&thread);
                let is_popout_protected =
                    !self.state.app_lock.locked && is_thread_capture_protected(&self.state, &thread);
                let mut builder = egui::ViewportBuilder::default()
                    .with_title(pop_title.clone())
                    .with_inner_size([520.0, 680.0])
                    .with_min_inner_size([380.0, 420.0])
                    .with_transparent(true);
                if let Some(icon) = &self.window_icon {
                    builder = builder.with_icon(std::sync::Arc::clone(icon));
                }
                if is_popout_top {
                    builder = builder.with_window_level(egui::WindowLevel::AlwaysOnTop);
                }
                ui.ctx().show_viewport_immediate(
                    viewport_id,
                    builder,
                    |pop_ui, _class| {
                        let pop_ctx = pop_ui.ctx().clone();
                        if pop_ctx.input(|i| i.viewport().close_requested()) {
                            close_threads.push(thread.clone());
                            return;
                        }
                        let pop_focused = pop_ctx
                            .input(|i| i.focused && i.viewport().focused.unwrap_or(i.focused));
                        if pop_focused {
                            any_popout_focused = true;
                            self.focused_popout_thread = Some(thread.clone());
                        } else if self.focused_popout_thread.as_ref() == Some(&thread) {
                            self.focused_popout_thread = None;
                        }
                        let pop_active = pop_ctx.input(|i| {
                            i.pointer.any_pressed()
                                || i.pointer.any_released()
                                || i.pointer.delta().length_sq() > 0.0
                                || i.events.iter().any(|e| {
                                    matches!(
                                        e,
                                        egui::Event::PointerMoved(_)
                                            | egui::Event::PointerButton { .. }
                                            | egui::Event::MouseWheel { .. }
                                            | egui::Event::Key { .. }
                                            | egui::Event::Text(_)
                                            | egui::Event::Paste(_)
                                            | egui::Event::Touch { .. }
                                    )
                                })
                        });
                        if pop_active {
                            any_popout_active = true;
                        }
                        if self.state.auth_phase == AuthPhase::Authenticated
                            && !self.state.app_lock.locked
                        {
                            if pop_ctx
                                .input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::L))
                            {
                                if self.state.app_lock.enabled {
                                    pop_lock_requested = true;
                                } else if matches!(self.state.modal, ModalKind::None) {
                                    self.state.modal = ModalKind::AppLockSetup {
                                        disabling: false,
                                        passcode: String::new(),
                                        confirm_passcode: String::new(),
                                        current_passcode: String::new(),
                                        timeout_mins: self.state.settings.app_lock_timeout_mins,
                                        error: None,
                                    };
                                    self.restore_and_focus_main_window(ui.ctx());
                                }
                            }
                            if pop_ctx
                                .input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::F))
                            {
                                let search_id =
                                    egui::Id::unique(("in_chat_search_input", &map_key));
                                let already_focused = pop_ctx.memory(|m| m.has_focus(search_id));
                                if !self.state.popout_search_open.contains(&thread) {
                                    self.state.popout_search_open.insert(thread.clone());
                                    pop_ctx.memory_mut(|m| m.request_focus(search_id));
                                } else if already_focused {
                                    self.state.popout_search_open.remove(&thread);
                                    self.state.in_chat_search_query.clear();
                                    self.state.in_chat_search_results.clear();
                                    self.state.in_chat_search_loading = false;
                                    self.state.in_chat_search_sender_filter = None;
                                } else {
                                    pop_ctx.memory_mut(|m| m.request_focus(search_id));
                                }
                            }
                            self.apply_font_zoom_shortcut(&pop_ctx);
                            if pop_ctx
                                .input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::Space))
                            {
                                self.state.text_file_editor = Some(TextFileEditorState {
                                    filename: "van_ban.txt".to_string(),
                                    content: String::new(),
                                    target_thread: Some(thread.clone()),
                                    source_path: None,
                                });
                                self.state.modal = ModalKind::TextFileEditor;
                                self.restore_and_focus_main_window(ui.ctx());
                            }
                            if !self.state.composer_autocomplete_open {
                                let pop_contact_picker_open = pop_ctx.data(|d| {
                                    d.get_temp::<bool>(egui::Id::unique((
                                        "contact_picker_open",
                                        &map_key,
                                    )))
                                    .unwrap_or(false)
                                });
                                let pop_picker_here = (self.state.sticker_picker.open
                                    || self.state.emoji_picker_open)
                                    && self
                                        .state
                                        .active_picker_viewport
                                        .is_none_or(|vp| vp == pop_ctx.viewport_id());
                                let pop_reaction_picker_here = (self
                                    .state
                                    .emoji_reaction_picker_open
                                    || self.state.emoji_picker_reaction_target.is_some())
                                    && self.state.active_picker_viewport
                                        == Some(pop_ctx.viewport_id());
                                let pop_search_here = self.state.popout_search_open.contains(&thread);
                                let pop_recording_here = self
                                    .state
                                    .active_voice_recording
                                    .as_ref()
                                    .is_some_and(|r| r.thread == thread);
                                let pop_has_reply = self
                                    .state
                                    .drafts
                                    .get(&thread)
                                    .is_some_and(|d| d.reply_to.is_some());
                                let pop_has_transient = self.state.reaction_popover_msg_id.is_some()
                                    || pop_contact_picker_open
                                    || pop_picker_here
                                    || pop_reaction_picker_here
                                    || pop_search_here
                                    || pop_recording_here
                                    || pop_has_reply;
                                if pop_has_transient
                                    && pop_ctx.input_mut(|i| {
                                        i.consume_key(egui::Modifiers::NONE, Key::Escape)
                                    })
                                {
                                    if self.state.reaction_popover_msg_id.is_some() {
                                        self.state.reaction_popover_msg_id = None;
                                    } else if pop_contact_picker_open {
                                        pop_ctx.data_mut(|d| {
                                            d.insert_temp(
                                                egui::Id::unique(("contact_picker_open", &map_key)),
                                                false,
                                            );
                                        });
                                    } else if pop_picker_here || pop_reaction_picker_here {
                                        self.state.emoji_picker_open = false;
                                        self.state.emoji_reaction_picker_open = false;
                                        self.state.emoji_picker_reaction_target = None;
                                        self.state.sticker_picker.open = false;
                                        if self.state.active_picker_viewport
                                            == Some(pop_ctx.viewport_id())
                                        {
                                            self.state.active_picker_viewport = None;
                                        }
                                    } else if self.state.popout_search_open.remove(&thread) {
                                        self.state.in_chat_search_query.clear();
                                        self.state.in_chat_search_results.clear();
                                        self.state.in_chat_search_loading = false;
                                        self.state.in_chat_search_sender_filter = None;
                                    } else if pop_recording_here {
                                        self.state.active_voice_recording = None;
                                        self.runtime.send(UiCommand::CancelVoiceRecord);
                                    } else if let Some(draft) = self.state.drafts.get_mut(&thread)
                                        && draft.reply_to.is_some()
                                    {
                                        draft.reply_to = None;
                                    }
                                }
                            }
                        }
                        let was_popout_top = self.applied_popout_always_on_top.contains(&thread);
                        if is_popout_top != was_popout_top {
                            if is_popout_top {
                                self.applied_popout_always_on_top.insert(thread.clone());
                            } else {
                                self.applied_popout_always_on_top.remove(&thread);
                            }
                            pop_ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                                if is_popout_top {
                                    egui::WindowLevel::AlwaysOnTop
                                } else {
                                    egui::WindowLevel::Normal
                                },
                            ));
                        }
                        let was_popout_protected =
                            self.applied_popout_capture_protected.contains(&thread);
                        if is_popout_protected != was_popout_protected
                            && let Some(pop_hwnd) =
                                platform::find_window_hwnd_by_title_for_current_pid(&pop_title)
                        {
                            platform::set_hwnd_capture_protection(pop_hwnd, is_popout_protected);
                            if is_popout_protected {
                                self.applied_popout_capture_protected.insert(thread.clone());
                            } else {
                                self.applied_popout_capture_protected.remove(&thread);
                            }
                        }

                        let (pop_dropped, pop_hovered) = pop_ctx.input(|i| {
                            (
                                clone_non_empty(&i.raw.dropped_files),
                                clone_non_empty(&i.raw.hovered_files),
                            )
                        });
                        if !pop_dropped.is_empty()
                            && self.handle_dropped_files_for_thread(&thread, pop_dropped)
                        {
                            focus_composer_for_thread(&pop_ctx, &thread);
                        }
                        self.handle_clipboard_paste_for_thread(&pop_ctx, &thread, false);
                        let pop_allow_copy = pop_ctx.egui_wants_keyboard_input()
                            || !self.state.multi_select_mode
                            || self.state.selected_msg_ids.is_empty();
                        synthesize_standard_clipboard_events(&pop_ctx, pop_allow_copy);

                        let pal = theme::resolve_palette(
                            self.state.theme,
                            self.state.settings.accent_preset,
                            self.state.settings.high_contrast_override,
                        );
                        let pop_fill = if glass_active {
                            Color32::TRANSPARENT
                        } else {
                            pal.chat_bg
                        };
                        egui::CentralPanel::default()
                            .frame(Frame::new().fill(pop_fill))
                            .show(pop_ui, |inner_ui| {
                                ui::chat_view::draw_popout_thread(
                                    inner_ui,
                                    &mut self.state,
                                    &self.runtime,
                                    &thread,
                                );
                            });

                        let pop_drop_overlay_id =
                            egui::Id::unique(("zalo_drop_overlay_popout", &map_key));
                        if !pop_hovered.is_empty() {
                            draw_drop_hover_overlay(
                                &pop_ctx,
                                pop_drop_overlay_id,
                                &self.state.settings.ui_language,
                                self.state.theme,
                                self.state.settings.accent_preset,
                                self.state.settings.high_contrast_override,
                                &pop_hovered,
                            );
                        } else {
                            ui::motion::reset_enter(&pop_ctx, pop_drop_overlay_id);
                        }
                        if pop_focused {
                            draw_toast_overlay(
                                &pop_ctx,
                                &self.state,
                                egui::Id::unique(("zalo_toast_overlay_popout", &map_key)),
                            );
                        }
                        self.track_popout_draft_persist(&pop_ctx, &thread, now_ms);
                    },
                );
                if !close_threads.contains(&thread)
                    && !self.applied_popout_backdrop_threads.contains(&thread)
                {
                    let visible_count = platform::apply_window_glass_backdrop(
                        theme::resolve_dark_mode(self.state.theme),
                        glass_active,
                    );
                    let expected_visible = self.applied_popout_backdrop_threads.len()
                        + if self.hidden_to_tray { 1 } else { 2 };
                    if visible_count >= expected_visible {
                        self.applied_popout_backdrop_threads.insert(thread.clone());
                    }
                }
            }
            if pop_lock_requested {
                self.lock_app(ui.ctx());
            }
            if any_popout_active && self.state.app_lock.enabled && !self.state.app_lock.locked {
                self.state.app_lock.last_activity_ms = now_ms;
            }
            if prev_modal_is_none
                && !matches!(self.state.modal, ModalKind::None)
                && (any_popout_focused
                    || self.hidden_to_tray
                    || ui.ctx().input(|i| i.viewport().minimized.unwrap_or(false)))
            {
                self.restore_and_focus_main_window(ui.ctx());
            }
            for thread in &close_threads {
                self.close_popout_thread_clean(ui.ctx(), thread);
            }
            self.sync_popout_focus();
            let any_window_foreground =
                !self.state.app_lock.locked && (self.main_window_active || any_popout_focused);
            self.sync_ping_active(any_window_foreground);
        }

        let allow_modals = !matches!(self.state.modal, ModalKind::IncomingCall(_))
            || (!self.state.app_lock.locked && !self.state.voip.in_call);
        if allow_modals {
            ui::modals::draw(ui, &mut self.state, &self.runtime);
        }
        if matches!(self.state.modal, ModalKind::None)
            && !self.state.app_lock.locked
            && !self.state.voip.in_call
            && self.state.auth_phase == AuthPhase::Authenticated
            && let Some(call) = self.state.incoming_call.clone()
        {
            self.state.modal = ModalKind::IncomingCall(call);
        }
        self.draw_incoming_call_banner(ui.ctx());
        if self.state.voip.in_call {
            let pal = theme::resolve_palette(
                self.state.theme,
                self.state.settings.accent_preset,
                self.state.settings.high_contrast_override,
            );
            ui::call_view::draw_active_call_overlay(ui.ctx(), &mut self.state, &self.runtime, &pal);
        } else {
            ui::call_view::clear_call_textures(ui.ctx());
        }

        draw_toast_overlay(ui.ctx(), &self.state, egui::Id::unique("zalo_toast_overlay"));
        if self.state.pending_drag_out.is_some() {
            ui.ctx().request_repaint();
        }
    }

    fn on_exit(&mut self) {
        self.flush_all_pending_drafts();
        self.runtime.shutdown();
        crate::platform::cleanup_tray_icon();
    }
}

impl ZaloApp {
    fn draw_incoming_call_banner(&mut self, ctx: &egui::Context) {
        let banner_id = egui::Id::unique("zalo_incoming_call_banner");
        if self.state.auth_phase != AuthPhase::Authenticated
            || self.state.app_lock.locked
            || self.state.voip.in_call
            || matches!(
                self.state.modal,
                ModalKind::None | ModalKind::IncomingCall(_)
            )
        {
            ui::motion::reset_enter(ctx, banner_id);
            return;
        }
        let Some(detail) = self.state.incoming_call.clone() else {
            ui::motion::reset_enter(ctx, banner_id);
            return;
        };

        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hash::hash(&(detail.call_id.as_deref(), detail.uid.as_str()), &mut hasher);
        let call_key = std::hash::Hasher::finish(&hasher);
        let enter_t = ui::motion::enter_t(ctx, banner_id, call_key, ui::motion::DUR_POPOVER);

        let lang = self.state.settings.ui_language.clone();
        let pal = theme::resolve_palette(
            self.state.theme,
            self.state.settings.accent_preset,
            self.state.settings.high_contrast_override,
        );
        let target_uid = detail
            .caller_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(detail.uid.as_str())
            .to_string();
        let display_name =
            if let Some(gid) = detail.group_id.as_deref().filter(|s| !s.is_empty()) {
                self.state
                    .groups
                    .get(gid)
                    .map(|g| g.name.clone())
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or_else(|| self.state.user_display_label(&target_uid, &target_uid))
            } else {
                self.state.user_display_label(&target_uid, &target_uid)
            };
        let subtitle = if detail.is_video {
            crate::i18n::tr(&lang, "Cuộc gọi video đến")
        } else {
            crate::i18n::tr(&lang, "Cuộc gọi thoại đến")
        };
        let dark_mode = theme::resolve_dark_mode(self.state.theme);
        let max_w = (ctx.content_rect().width() - 32.0).clamp(280.0, 520.0);

        let area_resp = egui::Area::new(banner_id)
            .order(egui::Order::Tooltip)
            .interactable(true)
            .fade_in(false)
            .anchor(Align2::CENTER_TOP, egui::vec2(0.0, 12.0))
            .show(ctx, |ui| {
                ui.multiply_opacity(enter_t);
                Frame::new()
                    .fill(pal.card_bg)
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::symmetric(14, 10))
                    .stroke(Stroke::new(1.0, pal.accent_blue))
                    .shadow(theme::popover_shadow(dark_mode))
                    .show(ui, |ui| {
                        ui.set_max_width(max_w);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(8.0, 6.0);
                            ui.vertical(|ui| {
                                ui.label(theme::semibold(&display_name, 13.5, pal.text_primary));
                                ui.label(theme::regular(subtitle, 11.5, pal.text_secondary));
                            });
                            ui.add_space(6.0);

                            let can_answer = !self.state.voip.in_call;
                            let answer_btn = ui.add_enabled(
                                can_answer,
                                egui::Button::new(theme::semibold(
                                    crate::i18n::tr(&lang, "Trả lời"),
                                    12.5,
                                    if can_answer {
                                        Color32::WHITE
                                    } else {
                                        pal.text_muted
                                    },
                                ))
                                .fill(if can_answer {
                                    pal.online_text
                                } else {
                                    pal.hover_bg
                                })
                                .corner_radius(CornerRadius::same(8)),
                            );
                            let answer_btn = if can_answer {
                                answer_btn.on_hover_cursor(CursorIcon::PointingHand)
                            } else {
                                answer_btn.on_disabled_hover_text(crate::i18n::tr(
                                    &lang,
                                    "Đang trong cuộc gọi",
                                ))
                            };
                            if answer_btn.clicked() {
                                self.runtime.send(UiCommand::AcceptIncomingCall {
                                    call_id: detail.call_id.clone().unwrap_or_default(),
                                    caller_uid: target_uid.clone(),
                                    caller_name: display_name.clone(),
                                    is_video: detail.is_video,
                                    is_group: detail
                                        .group_id
                                        .as_deref()
                                        .is_some_and(|g| !g.is_empty()),
                                    group_id: detail.group_id.clone(),
                                });
                                self.state.incoming_call = None;
                                self.incoming_call_received_ms = None;
                                self.incoming_call_muted = false;
                            }

                            if ui
                                .add(
                                    egui::Button::new(theme::semibold(
                                        crate::i18n::tr(&lang, "Từ chối"),
                                        12.5,
                                        Color32::WHITE,
                                    ))
                                    .fill(pal.danger_btn_bg)
                                    .corner_radius(CornerRadius::same(8)),
                                )
                                .on_hover_cursor(CursorIcon::PointingHand)
                                .clicked()
                            {
                                self.runtime.send(UiCommand::SendCallAction {
                                    action: CallSignalingAction::Cancel,
                                    uid: target_uid.clone(),
                                    group_id: detail.group_id.clone(),
                                    call_id: detail.call_id.clone(),
                                    is_video: detail.is_video,
                                });
                                self.runtime.send(UiCommand::DismissIncomingCall);
                                self.state.incoming_call = None;
                                self.incoming_call_received_ms = None;
                                self.incoming_call_muted = false;
                            }

                            let mute_lbl = if self.incoming_call_muted {
                                crate::i18n::tr(&lang, "Đã tắt chuông")
                            } else {
                                crate::i18n::tr(&lang, "Tắt chuông")
                            };
                            if ui
                                .add_enabled(
                                    !self.incoming_call_muted,
                                    egui::Button::new(theme::regular(
                                        mute_lbl,
                                        12.0,
                                        if self.incoming_call_muted {
                                            pal.text_muted
                                        } else {
                                            pal.text_primary
                                        },
                                    ))
                                    .fill(pal.input_bg)
                                    .corner_radius(CornerRadius::same(8)),
                                )
                                .on_hover_cursor(if self.incoming_call_muted {
                                    CursorIcon::Default
                                } else {
                                    CursorIcon::PointingHand
                                })
                                .clicked()
                            {
                                self.incoming_call_muted = true;
                                self.runtime.send(UiCommand::DismissIncomingCall);
                            }
                        });
                    });
            });
        ui::motion::apply_layer_enter_transform(
            ctx,
            area_resp.response.layer_id,
            area_resp.response.rect,
            enter_t,
            -10.0,
            0.97,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn windows_font_covers_vietnamese_ui() {
        let ctx = egui::Context::default();
        platform::load_vietnamese_fonts(&ctx).expect("Windows Segoe UI font must load");
        let font = egui::FontId::proportional(14.0);
        let sample = "Đăng nhập Zalo Quét mã QR Tin nhắn Danh bạ Đã thu hồi tệp đính kèm ắằẳẵặ ấầẩẫậ ếềểễệ ốồổỗộ ớờởỡợ ứừửữự ỳýỷỹỵ đĐ ✕ … • — 0123456789";
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.ctx().fonts_mut(|fonts| {
                for ch in sample.chars().filter(|c| !c.is_whitespace()) {
                    assert!(
                        fonts.has_glyph(&font, ch),
                        "Missing UI glyph for character '{ch}' (U+{:04X})",
                        u32::from(ch)
                    );
                }
            });
        });
        out.textures_delta.clear();
    }

    #[test]
    fn visibility_change_emits_when_unfocused_window_hides_and_gpu_trim_transitions_cleanly() {
        let mut last_visible = true;
        let mut last_active = true;

        assert!(matches!(
            poll_window_visibility_change(&mut last_visible, &mut last_active, true, false, true),
            Some(UiCommand::WindowVisibilityChanged {
                visible: true,
                focused: false,
                pinned_to_bottom: true,
            })
        ));
        assert!(
            poll_window_visibility_change(&mut last_visible, &mut last_active, true, false, true)
                .is_none()
        );
        assert!(matches!(
            poll_window_visibility_change(&mut last_visible, &mut last_active, false, false, false),
            Some(UiCommand::WindowVisibilityChanged {
                visible: false,
                focused: false,
                pinned_to_bottom: false,
            })
        ));
        assert!(!last_visible);
        assert!(!last_active);

        assert!(should_poll_gpu_and_trim_in_logic(
            false,
            true,
            false,
            BackgroundTrimStage::FlushTextures
        ));
        assert!(should_poll_gpu_and_trim_in_logic(
            false,
            true,
            false,
            BackgroundTrimStage::WaitGpuAndTrim
        ));
        assert!(!should_poll_gpu_and_trim_in_logic(
            false,
            true,
            false,
            BackgroundTrimStage::Sleeping
        ));
        assert!(should_poll_gpu_and_trim_in_logic(
            false,
            false,
            true,
            BackgroundTrimStage::FlushTextures
        ));
        assert!(should_poll_gpu_and_trim_in_logic(
            false,
            false,
            true,
            BackgroundTrimStage::WaitGpuAndTrim
        ));
        assert!(!should_poll_gpu_and_trim_in_logic(
            false,
            false,
            true,
            BackgroundTrimStage::Sleeping
        ));
        assert!(!should_poll_gpu_and_trim_in_logic(
            true,
            true,
            false,
            BackgroundTrimStage::WaitGpuAndTrim
        ));
    }

    #[test]
    fn has_exact_key_press_matches_exact_modifiers_and_pressed_only() {
        let key_event = |modifiers, pressed| egui::Event::Key {
            key: Key::V,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers,
        };
        let match_cmd_v = |m: egui::Modifiers| m.command && !m.shift && !m.alt;

        assert!(has_exact_key_press(
            &[key_event(egui::Modifiers::COMMAND, true)],
            Key::V,
            match_cmd_v,
        ));
        assert!(!has_exact_key_press(
            &[key_event(
                egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
                true,
            )],
            Key::V,
            match_cmd_v,
        ));
        assert!(!has_exact_key_press(
            &[key_event(
                egui::Modifiers::COMMAND | egui::Modifiers::ALT,
                true,
            )],
            Key::V,
            match_cmd_v,
        ));
        assert!(!has_exact_key_press(
            &[key_event(egui::Modifiers::COMMAND, false)],
            Key::V,
            match_cmd_v,
        ));
    }

    #[test]
    fn encode_color_image_to_png_roundtrips_opaque_and_semitransparent_pixels() {
        let p00 = Color32::from_rgba_unmultiplied(12, 34, 56, 255);
        let p10 = Color32::from_rgba_premultiplied(60, 40, 20, 85);
        let p01 = Color32::from_rgba_unmultiplied(240, 15, 90, 255);
        let p11 = Color32::TRANSPARENT;
        let color_img = egui::ColorImage::new([2, 2], vec![p00, p10, p01, p11]);

        let png_bytes = encode_color_image_to_png(&color_img).expect("png bytes");
        let decoded = image::load_from_memory(&png_bytes)
            .expect("decode png")
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 2));
        assert_eq!(decoded.get_pixel(0, 0).0, [12, 34, 56, 255]);
        assert_eq!(decoded.get_pixel(1, 0).0, [180, 120, 60, 85]);
        assert_eq!(decoded.get_pixel(0, 1).0, [240, 15, 90, 255]);
        assert_eq!(decoded.get_pixel(1, 1).0, [0, 0, 0, 0]);

        let empty_w = egui::ColorImage::new([0, 2], Vec::new());
        assert!(encode_color_image_to_png(&empty_w).is_none());

        let mismatched = egui::ColorImage {
            size: [2, 2],
            source_size: egui::Vec2::new(2.0, 2.0),
            pixels: vec![Color32::WHITE; 3],
        };
        assert!(encode_color_image_to_png(&mismatched).is_none());
    }

    fn test_db_msg(
        id: i64,
        msg_id: &str,
        cli_msg_id: &str,
        ts: i64,
        text: &str,
    ) -> DbMessage {
        DbMessage {
            id,
            msg_id: msg_id.to_string(),
            cli_msg_id: cli_msg_id.to_string(),
            thread_id: "u1".to_string(),
            thread_type: 0,
            uid_from: "u1".to_string(),
            content_text: text.to_string(),
            ts,
            ..Default::default()
        }
    }

    #[test]
    fn thread_messages_loaded_background_refresh_resists_history_races_and_guards_zero_ids() {
        let mut state = AppState::new(ThemeMode::Light);
        let mut dirty = false;
        let th = ThreadKey::user("u1");
        let other = ThreadKey::user("u2");
        let tkey = AppState::thread_map_key(&th.thread_id, th.thread_type);

        let initial = vec![
            test_db_msg(1, "0", "0", 100, "zero-local-1"),
            test_db_msg(2, "102", "c102", 200, "orig-2"),
        ];
        state.messages_by_thread.insert(tkey.clone(), initial);
        state.thread_viewing_history.insert(th.clone());
        state.loading_history_thread = Some(tkey.clone());

        // Background live refresh while viewing history:
        // - "0" must NOT match "0"
        // - non-"0" matches and updates in place
        // - older absent message must NOT set thread_has_newer_window
        // - loading_history_thread must NOT be wiped
        apply_thread_messages_loaded(
            &mut state,
            &mut dirty,
            false,
            th.clone(),
            vec![
                test_db_msg(0, "0", "0", 50, "unrelated-zero"),
                test_db_msg(2, "102", "0", 200, "updated-2"),
            ],
            true,
            false,
            None,
        );
        assert!(!dirty);
        assert_eq!(state.loading_history_thread.as_deref(), Some(tkey.as_str()));
        assert!(state.thread_viewing_history.contains(&th));
        assert!(!state.thread_has_newer_window.contains(&th));
        let msgs = state.messages_by_thread.get(&tkey).unwrap();
        assert_eq!(msgs[0].content_text, "zero-local-1");
        assert_eq!(msgs[1].content_text, "updated-2");

        // Background refresh containing an absent message newer by (ts, id) sets thread_has_newer_window.
        apply_thread_messages_loaded(
            &mut state,
            &mut dirty,
            false,
            th.clone(),
            vec![test_db_msg(3, "103", "c103", 200, "newer-same-ts")],
            true,
            false,
            None,
        );
        assert!(state.thread_has_newer_window.contains(&th));
        assert_eq!(state.loading_history_thread.as_deref(), Some(tkey.as_str()));

        // Background refresh on a non-history thread must NOT wipe active loading_history_thread.
        apply_thread_messages_loaded(
            &mut state,
            &mut dirty,
            false,
            other.clone(),
            vec![test_db_msg(10, "201", "c201", 300, "other-bg")],
            false,
            false,
            None,
        );
        assert_eq!(state.loading_history_thread.as_deref(), Some(tkey.as_str()));

        // Intentional reload / thread switch (scroll_to_bottom or unread_anchor) supersedes older load.
        apply_thread_messages_loaded(
            &mut state,
            &mut dirty,
            false,
            other,
            vec![test_db_msg(11, "202", "c202", 400, "switched")],
            false,
            true,
            None,
        );
        assert!(state.loading_history_thread.is_none());
    }

    #[test]
    fn older_thread_messages_loaded_preserves_history_flags_and_handles_hidden_and_modal() {
        let mut state = AppState::new(ThemeMode::Light);
        let mut dirty = false;
        let th = ThreadKey::user("u1");
        let other = ThreadKey::user("u2");
        let tkey = AppState::thread_map_key(&th.thread_id, th.thread_type);
        let other_key = AppState::thread_map_key(&other.thread_id, other.thread_type);

        state.thread_viewing_history.insert(th.clone());
        state.thread_has_newer_window.insert(th.clone());
        state.loading_history_thread = Some(other_key.clone());
        state.modal = ModalKind::MessageInfo;
        state.message_info = Some(crate::state::MessageInfoState {
            thread: th.clone(),
            msg_key: "c100".to_string(),
            msg_id: "100".to_string(),
            ts: 100,
            sender_name: "u1".to_string(),
            delivered_to: Vec::new(),
            seen_by: Vec::new(),
            not_seen: Vec::new(),
            delivery_state: 0,
        });

        let mut old_msg = test_db_msg(1, "100", "c100", 100, "older-msg");
        old_msg.delivery_state = 2;

        // Stale older load for `th` must not clear `other`'s loading spinner, and preserves flags + refreshes modal.
        apply_older_thread_messages_loaded(
            &mut state,
            &mut dirty,
            false,
            th.clone(),
            vec![old_msg],
            true,
        );
        assert!(!dirty);
        assert_eq!(state.loading_history_thread.as_deref(), Some(other_key.as_str()));
        assert!(state.thread_viewing_history.contains(&th));
        assert!(state.thread_has_newer_window.contains(&th));
        assert_eq!(state.thread_has_more.get(&tkey), Some(&true));
        assert_eq!(state.messages_by_thread.get(&tkey).map(Vec::len), Some(1));
        assert_eq!(state.message_info.as_ref().unwrap().delivery_state, 2);

        // When hidden to tray without popouts, OlderThreadMessagesLoaded sets dirty and clears matching spinner.
        state.loading_history_thread = Some(tkey.clone());
        apply_older_thread_messages_loaded(
            &mut state,
            &mut dirty,
            true,
            th.clone(),
            vec![test_db_msg(2, "99", "c99", 90, "even-older")],
            false,
        );
        assert!(dirty);
        assert!(state.loading_history_thread.is_none());
        assert_eq!(state.messages_by_thread.get(&tkey).unwrap()[0].msg_id, "100");
    }

    #[test]
    fn invalidate_cached_threads_skips_selected_and_popout_threads() {
        let mut state = AppState::new(ThemeMode::Light);
        let selected = ThreadKey::user("u_sel");
        let popout = ThreadKey::group("g_pop");
        let evicted = ThreadKey::user("u_old");

        for tk in [&selected, &popout, &evicted] {
            let k = AppState::thread_map_key(&tk.thread_id, tk.thread_type);
            state
                .messages_by_thread
                .insert(k.clone(), vec![test_db_msg(1, "1", "c1", 10, "hi")]);
            state.thread_has_more.insert(k, true);
        }
        state.selected_thread = Some(selected.clone());
        state.popout_threads.push(popout.clone());

        apply_invalidate_cached_threads(
            &mut state,
            vec![selected.clone(), popout.clone(), evicted.clone()],
        );

        let sel_k = AppState::thread_map_key(&selected.thread_id, selected.thread_type);
        let pop_k = AppState::thread_map_key(&popout.thread_id, popout.thread_type);
        let ev_k = AppState::thread_map_key(&evicted.thread_id, evicted.thread_type);
        assert!(state.messages_by_thread.contains_key(&sel_k));
        assert!(state.thread_has_more.contains_key(&sel_k));
        assert!(state.messages_by_thread.contains_key(&pop_k));
        assert!(state.thread_has_more.contains_key(&pop_k));
        assert!(!state.messages_by_thread.contains_key(&ev_k));
        assert!(!state.thread_has_more.contains_key(&ev_k));
    }

    #[test]
    fn dirty_threads_while_hidden_and_incoming_zero_id_guards_work_across_restore() {
        let mut state = AppState::new(ThemeMode::Light);
        let mut dirty = false;
        let th = ThreadKey::user("u1");
        let tkey = AppState::thread_map_key(&th.thread_id, th.thread_type);

        state.auth_phase = AuthPhase::Authenticated;
        state.selected_thread = Some(th.clone());
        state.messages_by_thread.insert(
            tkey.clone(),
            vec![
                test_db_msg(1, "0", "0", 100, "zero-a"),
                test_db_msg(2, "0", "c2", 110, "pending-c2"),
            ],
        );

        // Visible: incoming "0"/"0" does not overwrite existing "0"/"0", whereas non-"0" cli_msg_id updates.
        apply_incoming_message_arrived(
            &mut state,
            &mut dirty,
            false,
            th.clone(),
            vec![
                test_db_msg(3, "0", "0", 120, "zero-b"),
                test_db_msg(2, "500", "c2", 110, "acked-c2"),
            ],
            false,
            "u1",
        );
        assert!(!dirty);
        let list = state.messages_by_thread.get(&tkey).unwrap();
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].content_text, "zero-a");
        assert_eq!(list[1].content_text, "acked-c2");
        assert_eq!(list[1].msg_id, "500");
        assert_eq!(list[2].content_text, "zero-b");

        // Hidden to tray (no popouts): IncomingMessageArrived and ThreadMessagesLoaded mark dirty.
        apply_incoming_message_arrived(
            &mut state,
            &mut dirty,
            true,
            th.clone(),
            vec![test_db_msg(4, "501", "c501", 130, "missed-while-hidden")],
            false,
            "u1",
        );
        assert!(dirty);

        dirty = false;
        state.loading_history_thread = Some(tkey.clone());
        apply_thread_messages_loaded(
            &mut state,
            &mut dirty,
            true,
            th.clone(),
            vec![test_db_msg(5, "502", "c502", 140, "bg-while-hidden")],
            false,
            false,
            None,
        );
        assert!(dirty);
        assert_eq!(state.loading_history_thread.as_deref(), Some(tkey.as_str()));

        // Locked on restore preserves dirty until unlock.
        state.app_lock.locked = true;
        assert_eq!(active_thread_to_reload_after_restore(&state, &mut dirty, 1_000), None);
        assert!(dirty);

        // Unlocked restore reloads even though messages_by_thread was not evicted, and clears dirty.
        state.app_lock.locked = false;
        assert_eq!(
            active_thread_to_reload_after_restore(&state, &mut dirty, 1_000),
            Some(th)
        );
        assert!(!dirty);
        assert_eq!(active_thread_to_reload_after_restore(&state, &mut dirty, 1_000), None);
    }

    #[test]
    fn incoming_message_while_minimized_evicted_sets_dirty_without_one_msg_slice() {
        let mut state = AppState::new(ThemeMode::Light);
        let mut dirty = false;
        let th = ThreadKey::user("u1");
        let tkey = AppState::thread_map_key(&th.thread_id, th.thread_type);

        state.selected_thread = Some(th.clone());
        state.background_messages_evicted = true;

        apply_incoming_message_arrived(
            &mut state,
            &mut dirty,
            false,
            th,
            vec![test_db_msg(10, "600", "c600", 500, "while-minimized-evicted")],
            false,
            "u1",
        );

        assert!(dirty);
        assert!(!state.messages_by_thread.contains_key(&tkey));
        assert_eq!(state.thread_pending_unreads.get(&tkey), Some(&1));
    }

    #[test]
    fn thread_messages_loaded_populates_evicted_history_thread_instead_of_dropping() {
        let mut state = AppState::new(ThemeMode::Light);
        let mut dirty = false;
        let th = ThreadKey::user("u1");
        let tkey = AppState::thread_map_key(&th.thread_id, th.thread_type);

        state.thread_viewing_history.insert(th.clone());

        apply_thread_messages_loaded(
            &mut state,
            &mut dirty,
            false,
            th.clone(),
            vec![
                test_db_msg(1, "101", "c101", 100, "msg-1"),
                test_db_msg(2, "102", "c102", 200, "msg-2"),
            ],
            true,
            false,
            None,
        );

        assert!(!dirty);
        let loaded = state.messages_by_thread.get(&tkey).expect("restored snapshot");
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].msg_id, "101");
        assert_eq!(loaded[1].msg_id, "102");
        assert_eq!(state.thread_has_more.get(&tkey), Some(&true));
        assert!(state.thread_viewing_history.contains(&th));
    }

    #[test]
    fn active_thread_to_reload_preserves_dirty_when_none_or_locked_hidden() {
        let mut state = AppState::new(ThemeMode::Light);
        let mut dirty = true;
        let hidden_th = ThreadKey::user("u_hidden");
        state.auth_phase = AuthPhase::Authenticated;
        state.hidden_pin_md5 = Some("hash".to_string());
        state.conversations.push(zalo_store::DbConversation {
            thread_id: hidden_th.thread_id.clone(),
            thread_type: hidden_th.db_type(),
            is_hidden: true,
            ..Default::default()
        });

        state.selected_thread = None;
        assert_eq!(
            active_thread_to_reload_after_restore(&state, &mut dirty, 1_000),
            None
        );
        assert!(dirty);

        state.selected_thread = Some(hidden_th.clone());
        assert_eq!(
            active_thread_to_reload_after_restore(&state, &mut dirty, 1_000),
            None
        );
        assert!(dirty);

        state.hidden_unlocked_until_ms = 2_000;
        assert_eq!(
            active_thread_to_reload_after_restore(&state, &mut dirty, 1_000),
            Some(hidden_th)
        );
        assert!(!dirty);
    }

    #[test]
    fn reload_after_eviction_tracks_awaiting_reload_and_preserves_scroll_state() {
        let ctx = egui::Context::default();
        let mut state = AppState::new(ThemeMode::Light);
        let mut dirty = false;
        let th = ThreadKey::user("u1");
        let tkey = AppState::thread_map_key(&th.thread_id, th.thread_type);

        state.auth_phase = AuthPhase::Authenticated;
        state.selected_thread = Some(th.clone());
        state
            .messages_by_thread
            .insert(tkey.clone(), vec![test_db_msg(1, "101", "c101", 100, "msg-1")]);
        state.thread_scroll_offsets.insert(th.clone(), 240.0);
        state.thread_pinned_to_bottom.insert(th.clone());

        state.enter_background_low_ram_mode(&ctx);
        assert!(state.messages_by_thread.is_empty());
        assert_eq!(state.thread_scroll_offsets.get(&th), Some(&240.0));
        assert!(state.thread_pinned_to_bottom.contains(&th));

        let to_reload = active_thread_to_reload_after_restore(&state, &mut dirty, 1_000);
        assert_eq!(to_reload, Some(th.clone()));
        if let Some(tk) = to_reload {
            state.thread_awaiting_reload.insert(tk);
        }
        assert!(state.thread_awaiting_reload.contains(&th));

        apply_thread_messages_loaded(
            &mut state,
            &mut dirty,
            true,
            th.clone(),
            vec![test_db_msg(1, "101", "c101", 100, "msg-1")],
            false,
            false,
            None,
        );
        assert!(state.thread_awaiting_reload.contains(&th));
        assert!(!state.messages_by_thread.contains_key(&tkey));

        state.background_messages_evicted = false;
        apply_thread_messages_loaded(
            &mut state,
            &mut dirty,
            false,
            th.clone(),
            vec![
                test_db_msg(1, "101", "c101", 100, "msg-1"),
                test_db_msg(2, "102", "c102", 200, "msg-2"),
            ],
            false,
            false,
            None,
        );
        assert!(!state.thread_awaiting_reload.contains(&th));
        assert_eq!(state.messages_by_thread.get(&tkey).map(Vec::len), Some(2));
        assert_eq!(state.thread_scroll_offsets.get(&th), Some(&240.0));
        assert!(state.thread_pinned_to_bottom.contains(&th));

        state.thread_awaiting_reload.insert(th.clone());
        state.reset_for_logout();
        assert!(state.thread_awaiting_reload.is_empty());
    }

    #[test]
    fn users_updated_same_photo_size_change_preserves_full_avatar_and_different_photo_evicts_it() {
        let ctx = egui::Context::default();
        let mut state = AppState::new(ThemeMode::Light);
        let tex = ctx.load_texture(
            "avatar_evict_test",
            egui::ColorImage::new([2, 2], vec![Color32::WHITE; 4]),
            TextureOptions::LINEAR,
        );

        let s120 = "https://s120-ava-talk.zadn.vn/a/b/c.jpg";
        let s240 = "https://s240-ava-talk.zadn.vn/a/b/c.jpg";
        let full_url = "https://ava-talk.zadn.vn/a/b/full.jpg";
        let bk_full_url = "https://ava-talk.zadn.vn/a/b/bk_full.jpg";
        let new_photo = "https://s240-ava-talk.zadn.vn/a/b/new_photo.jpg";
        let cov1 = "https://cov-talk.zadn.vn/a/b/cov1.jpg";
        let cov2 = "https://cov-talk.zadn.vn/a/b/cov2.jpg";

        state.users.insert(
            "u1".to_string(),
            DbUser {
                uid: "u1".to_string(),
                avatar: s120.to_string(),
                cover: cov1.to_string(),
                ..Default::default()
            },
        );
        state.full_avatar_by_uid.insert(
            "u1".to_string(),
            FullAvatarInfo {
                full_avatar: full_url.to_string(),
                bk_full_avatar: bk_full_url.to_string(),
            },
        );
        for key in [
            format!("avt:{s120}"),
            format!("scan_avt:{s120}"),
            format!("profile_avt:{s120}"),
            format!("msg_hd:{s120}"),
            format!("profile_avt:{full_url}"),
            format!("msg_hd:{full_url}"),
            format!("profile_avt:{bk_full_url}"),
            format!("msg_hd:{bk_full_url}"),
            format!("cov:{cov1}"),
            format!("msg_hd:{cov1}"),
        ] {
            state.insert_texture(key, tex.clone());
        }

        apply_users_updated(
            &mut state,
            vec![DbUser {
                uid: "u1".to_string(),
                avatar: s240.to_string(),
                cover: cov1.to_string(),
                ..Default::default()
            }],
        );

        assert!(state.full_avatar_by_uid.contains_key("u1"));
        assert!(!state.textures.contains_key(&format!("avt:{s120}")));
        assert!(!state.textures.contains_key(&format!("scan_avt:{s120}")));
        assert!(state.textures.contains_key(&format!("profile_avt:{s120}")));
        assert!(state.textures.contains_key(&format!("msg_hd:{s120}")));
        assert!(state.textures.contains_key(&format!("profile_avt:{full_url}")));
        assert!(state.textures.contains_key(&format!("msg_hd:{full_url}")));
        assert!(state.textures.contains_key(&format!("profile_avt:{bk_full_url}")));
        assert!(state.textures.contains_key(&format!("msg_hd:{bk_full_url}")));
        assert!(state.textures.contains_key(&format!("cov:{cov1}")));

        for key in [
            format!("avt:{s240}"),
            format!("scan_avt:{s240}"),
            format!("profile_avt:{s240}"),
            format!("msg_hd:{s240}"),
        ] {
            state.insert_texture(key, tex.clone());
        }

        apply_users_updated(
            &mut state,
            vec![DbUser {
                uid: "u1".to_string(),
                avatar: new_photo.to_string(),
                cover: cov2.to_string(),
                ..Default::default()
            }],
        );

        assert!(!state.full_avatar_by_uid.contains_key("u1"));
        assert!(!state.textures.contains_key(&format!("avt:{s240}")));
        assert!(!state.textures.contains_key(&format!("scan_avt:{s240}")));
        assert!(!state.textures.contains_key(&format!("profile_avt:{s240}")));
        assert!(!state.textures.contains_key(&format!("msg_hd:{s240}")));
        assert!(!state.textures.contains_key(&format!("profile_avt:{full_url}")));
        assert!(!state.textures.contains_key(&format!("msg_hd:{full_url}")));
        assert!(!state.textures.contains_key(&format!("profile_avt:{bk_full_url}")));
        assert!(!state.textures.contains_key(&format!("msg_hd:{bk_full_url}")));
        assert!(!state.textures.contains_key(&format!("cov:{cov1}")));
        assert!(!state.textures.contains_key(&format!("msg_hd:{cov1}")));
    }

    #[test]
    fn full_avatar_loaded_upgrades_open_image_lightbox_url() {
        let mut state = AppState::new(ThemeMode::Light);
        let u1_s120 = "https://s120-ava-talk.zadn.vn/a/b/c.jpg";
        let u1_full = "https://ava-talk.zadn.vn/a/b/full_c.jpg";
        state.users.insert(
            "u1".to_string(),
            DbUser {
                uid: "u1".to_string(),
                avatar: u1_s120.to_string(),
                ..Default::default()
            },
        );
        state.modal = ModalKind::ImageLightbox {
            title: "User 1".to_string(),
            url: u1_s120.to_string(),
            image_key: format!("avt:{u1_s120}"),
            thread: None,
            msg_id: None,
            zoom: 1.0,
            rotation_quarter_turns: 0,
            fullscreen: false,
            gallery_items: Vec::new(),
        };

        assert!(apply_full_avatar_loaded(
            &mut state,
            "u1".to_string(),
            FullAvatarInfo {
                full_avatar: u1_full.to_string(),
                bk_full_avatar: String::new(),
            },
        ));
        assert_eq!(
            state
                .full_avatar_by_uid
                .get("u1")
                .map(|i| i.full_avatar.as_str()),
            Some(u1_full)
        );
        assert!(matches!(
            &state.modal,
            ModalKind::ImageLightbox { url, .. } if url == u1_full
        ));

        let u2_s120 = "https://s120-ava-talk.zadn.vn/u2/x.jpg";
        let u2_s240 = "https://s240-ava-talk.zadn.vn/u2/x.jpg";
        let u2_bk = "https://ava-talk.zadn.vn/u2/bk_x.jpg";
        state.users.insert(
            "u2".to_string(),
            DbUser {
                uid: "u2".to_string(),
                avatar: u2_s120.to_string(),
                ..Default::default()
            },
        );
        state.modal = ModalKind::ImageLightbox {
            title: "User 2".to_string(),
            url: u2_s240.to_string(),
            image_key: format!("profile_avt:{u2_s120}"),
            thread: None,
            msg_id: None,
            zoom: 1.0,
            rotation_quarter_turns: 0,
            fullscreen: false,
            gallery_items: Vec::new(),
        };
        assert!(apply_full_avatar_loaded(
            &mut state,
            "u2".to_string(),
            FullAvatarInfo {
                full_avatar: String::new(),
                bk_full_avatar: u2_bk.to_string(),
            },
        ));
        assert!(matches!(
            &state.modal,
            ModalKind::ImageLightbox { url, .. } if url == u2_bk
        ));

        assert!(!apply_full_avatar_loaded(
            &mut state,
            "u1".to_string(),
            FullAvatarInfo {
                full_avatar: "https://ava-talk.zadn.vn/a/b/other.jpg".to_string(),
                bk_full_avatar: String::new(),
            },
        ));
        assert!(matches!(
            &state.modal,
            ModalKind::ImageLightbox { url, .. } if url == u2_bk
        ));

        let me_s240 = "https://s240-ava-talk.zadn.vn/me/p.jpg";
        let me_full = "https://ava-talk.zadn.vn/me/full_p.jpg";
        state.self_uid = "me".to_string();
        state.self_user = Some(zalo_proto::models::User {
            user_id: "me".to_string(),
            avatar: me_s240.to_string(),
            ..Default::default()
        });
        state.modal = ModalKind::ImageLightbox {
            title: "Me".to_string(),
            url: me_s240.to_string(),
            image_key: format!("msg_hd:{me_s240}"),
            thread: None,
            msg_id: None,
            zoom: 1.0,
            rotation_quarter_turns: 0,
            fullscreen: false,
            gallery_items: Vec::new(),
        };
        assert!(apply_full_avatar_loaded(
            &mut state,
            "me".to_string(),
            FullAvatarInfo {
                full_avatar: me_full.to_string(),
                bk_full_avatar: String::new(),
            },
        ));
        assert!(matches!(
            &state.modal,
            ModalKind::ImageLightbox { url, .. } if url == me_full
        ));
    }

    #[test]
    fn thread_message_helpers_bump_thread_msg_rev_on_mutations() {
        let mut state = AppState::new(ThemeMode::Light);
        let mut dirty = false;
        let th = ThreadKey::user("u1");
        let tkey = AppState::thread_map_key(&th.thread_id, th.thread_type);
        assert_eq!(state.thread_msg_rev(&tkey), 0);

        apply_thread_messages_loaded(
            &mut state,
            &mut dirty,
            false,
            th.clone(),
            vec![test_db_msg(1, "10", "c10", 100, "one")],
            true,
            true,
            None,
        );
        let r1 = state.thread_msg_rev(&tkey);
        assert!(r1 > 0);

        apply_older_thread_messages_loaded(
            &mut state,
            &mut dirty,
            false,
            th.clone(),
            vec![
                test_db_msg(0, "9", "c9", 90, "zero"),
                test_db_msg(1, "10", "c10", 100, "one"),
            ],
            false,
        );
        let r2 = state.thread_msg_rev(&tkey);
        assert!(r2 > r1);

        apply_incoming_message_arrived(
            &mut state,
            &mut dirty,
            false,
            th.clone(),
            vec![test_db_msg(2, "11", "c11", 110, "two")],
            false,
            "u1",
        );
        let r3 = state.thread_msg_rev(&tkey);
        assert!(r3 > r2);

        apply_invalidate_cached_threads(&mut state, vec![th]);
        assert!(state.thread_msg_rev(&tkey) > r3);
    }
}
