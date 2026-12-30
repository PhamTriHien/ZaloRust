use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{Local, TimeZone};
use egui::{Color32, ColorImage, TextureHandle};
use image::{
    AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader, metadata::Orientation,
};
use zalo_proto::api::zcloud::{
    ZCloudInfo, ZCloudSettings, ZCloudUsage, ZFamilyProfile, ZFamilyUsageItem,
};
use zalo_proto::auth::default_support_countries;
use zalo_proto::models::{
    AccountSettings, AutoReplyItem, AvatarHistoryItem, BackupMsgMetadata, BoardTopic,
    BoardTopicRef, CatalogItem, ClientUpdateInfo, CommunityQuotaInfo, ConversationLabel,
    CreatePollOptions, CreateTodoInput, FindUserResult, FriendOnlineItem, FriendRequestStatus,
    FullAvatarInfo, GifItem, GroupInvitationItem, GroupLinkDetail, GroupLinkInfo, GroupMember,
    GroupSetting, LinkedDevicesResponse, MuteDuration, OutgoingMention, OutgoingStyle, ParsedLink,
    PendingGroupMember, PinnedTopicItem, PollDetail, ProductItem, ProfileExtraInfo,
    RecommendedFriendItem, ReminderItem, SentFriendRequestItem, StickerBasic, StickerCategory,
    StickerDetail, ThreadType, TodoItem, TranslateSetting, UpdateTodoInput, User, VoipCallDetail,
    is_borderless_photo_sticker,
};
use zalo_proto::{SecurityQuestionChallenge, SupportCountry};
use zalo_store::{
    AccountProfileSummary, CacheCategory, CacheCategoryStats, DbConversation, DbGroup,
    DbMediaStoreItem, DbMessage, DbQuickMessage, DbQuote, DbReaction, DbScheduledMessage,
    DbTodoComment, DbUser, DbZCloudItem, thread_type,
};

pub const DELIVERY_FAILED: i32 = -1;
/// Time window (in milliseconds) within which a recent activity timestamp counts as online.
pub const ONLINE_STATUS_WINDOW_MS: i64 = 300_000;
pub const USER_MODE_AVAILABLE: i32 = 0;
pub const USER_MODE_AWAY: i32 = 1;
pub const USER_MODE_BUSY: i32 = 2;
pub const USER_MODE_INVISIBLE: i32 = 3;

/// Normalizes a Unix timestamp (seconds or milliseconds) into milliseconds.
pub fn normalize_epoch_ms(ts: i64) -> i64 {
    if ts > 0 && ts < 10_000_000_000 {
        ts.saturating_mul(1000)
    } else {
        ts
    }
}

use crate::audio::{AudioPlaybackSnapshot, NotificationTone};
use crate::platform::{SpellErrorSpan, WindowGeometry};
use crate::theme::{AccentPreset, ThemeMode, ZaloPalette};
use crate::ui::avatar::extract_initials;

pub const MAX_ANIMATION_FRAMES: usize = 60;
pub const MAX_ANIMATION_RGBA_BYTES: usize = 6 * 1024 * 1024;
const MIN_FRAME_DELAY_MS: u64 = 20;
pub const MAX_TEXTURE_CACHE_ENTRIES: usize = 256;
pub const MAX_TEXTURE_CACHE_BYTES: usize = 96 * 1024 * 1024;
pub const MAX_ANIMATED_IMAGE_CACHE_ENTRIES: usize = 48;
pub const MAX_ANIMATED_IMAGE_CACHE_BYTES: usize = 48 * 1024 * 1024;
const EMERGENCY_CACHE_MULTIPLIER: usize = 4;
const MAX_TEXTURE_CACHE_EMERGENCY_ENTRIES: usize =
    MAX_TEXTURE_CACHE_ENTRIES * EMERGENCY_CACHE_MULTIPLIER;
const MAX_TEXTURE_CACHE_EMERGENCY_BYTES: usize =
    MAX_TEXTURE_CACHE_BYTES * EMERGENCY_CACHE_MULTIPLIER;
const MAX_ANIMATED_IMAGE_CACHE_EMERGENCY_ENTRIES: usize =
    MAX_ANIMATED_IMAGE_CACHE_ENTRIES * EMERGENCY_CACHE_MULTIPLIER;
const MAX_ANIMATED_IMAGE_CACHE_EMERGENCY_BYTES: usize =
    MAX_ANIMATED_IMAGE_CACHE_BYTES * EMERGENCY_CACHE_MULTIPLIER;
pub const MAX_EMOJI_TEXTURE_ENTRIES: usize = 512;
const MAX_PARSED_ATTACHMENT_CACHE: usize = 4096;
const IMAGE_RETRY_COOLDOWN_MS: i64 = 30_000;

fn is_cache_frame_unpinned(frame: u64, ui_frame_seq: u64) -> bool {
    ui_frame_seq == 0 || frame == 0 || frame.saturating_add(1) < ui_frame_seq
}

fn select_frame_pinned_lru_victim<'a, I, F>(
    keys: I,
    ui_frame_seq: u64,
    allow_emergency_eviction: bool,
    mut score_fn: F,
) -> Option<String>
where
    I: Iterator<Item = &'a String>,
    F: FnMut(&str) -> (u64, u64),
{
    let mut best_unpinned: Option<(&'a String, (u64, u64))> = None;
    let mut best_overall: Option<(&'a String, (u64, u64))> = None;

    for k in keys {
        let score = score_fn(k.as_str());
        if is_cache_frame_unpinned(score.0, ui_frame_seq)
            && best_unpinned.is_none_or(|(_, best)| score < best)
        {
            best_unpinned = Some((k, score));
        }
        if allow_emergency_eviction && best_overall.is_none_or(|(_, best)| score < best) {
            best_overall = Some((k, score));
        }
    }

    best_unpinned
        .or(best_overall)
        .map(|(k, _)| k.clone())
}

fn texture_estimated_rgba_bytes(handle: &TextureHandle) -> usize {
    let [w, h] = handle.size();
    w.saturating_mul(h).saturating_mul(4)
}

fn animated_image_estimated_rgba_bytes(anim: &AnimatedImageFrames) -> usize {
    anim.frames
        .iter()
        .fold(0usize, |acc, (tex, _)| acc.saturating_add(texture_estimated_rgba_bytes(tex)))
}

pub fn draft_edited_bytes_sig(edited_bytes: Option<&[u8]>) -> u64 {
    let Some(bytes) = edited_bytes.filter(|b| !b.is_empty()) else {
        return 0;
    };
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

mod theme_mode_serde {
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::theme::ThemeMode;

    pub fn serialize<S>(mode: &ThemeMode, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let label = match mode {
            ThemeMode::Light => "light",
            ThemeMode::Dark => "dark",
            ThemeMode::GlassLight => "glass_light",
            ThemeMode::GlassDark => "glass_dark",
            ThemeMode::System => "system",
        };
        serializer.serialize_str(label)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<ThemeMode, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("dark") {
            Ok(ThemeMode::Dark)
        } else if trimmed.eq_ignore_ascii_case("glass_light") {
            Ok(ThemeMode::GlassLight)
        } else if trimmed.eq_ignore_ascii_case("glass_dark") {
            Ok(ThemeMode::GlassDark)
        } else if trimmed.eq_ignore_ascii_case("system") {
            Ok(ThemeMode::System)
        } else {
            Ok(ThemeMode::Light)
        }
    }
}

mod notification_tone_serde {
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::audio::NotificationTone;

    pub fn serialize<S>(tone: &NotificationTone, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let label = match tone {
            NotificationTone::DefaultChime => "default_chime",
            NotificationTone::SoftPop => "soft_pop",
            NotificationTone::BellDouble => "bell_double",
        };
        serializer.serialize_str(label)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<NotificationTone, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("soft_pop") {
            Ok(NotificationTone::SoftPop)
        } else if trimmed.eq_ignore_ascii_case("bell_double") {
            Ok(NotificationTone::BellDouble)
        } else {
            Ok(NotificationTone::DefaultChime)
        }
    }
}

mod accent_preset_serde {
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::theme::AccentPreset;

    pub fn serialize<S>(preset: &AccentPreset, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let label = match preset {
            AccentPreset::ZaloBlue => "zalo_blue",
            AccentPreset::Indigo => "indigo",
            AccentPreset::Teal => "teal",
            AccentPreset::Violet => "violet",
        };
        serializer.serialize_str(label)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<AccentPreset, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("indigo") {
            Ok(AccentPreset::Indigo)
        } else if trimmed.eq_ignore_ascii_case("teal") {
            Ok(AccentPreset::Teal)
        } else if trimmed.eq_ignore_ascii_case("violet") {
            Ok(AccentPreset::Violet)
        } else {
            Ok(AccentPreset::ZaloBlue)
        }
    }
}

fn default_notification_volume() -> f32 {
    0.7
}

fn default_dnd_start_hour() -> u8 {
    22
}

fn default_dnd_end_hour() -> u8 {
    7
}

fn default_true() -> bool {
    true
}

fn default_auto_download_max_mb() -> u32 {
    25
}

fn default_max_cache_mb() -> u32 {
    512
}

fn default_voice_playback_speed() -> f32 {
    1.0
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ThreadKey {
    pub thread_id: String,
    pub thread_type: ThreadType,
}

impl Default for ThreadKey {
    fn default() -> Self {
        Self {
            thread_id: String::new(),
            thread_type: ThreadType::User,
        }
    }
}

impl ThreadKey {
    pub fn user(id: impl Into<String>) -> Self {
        Self {
            thread_id: id.into(),
            thread_type: ThreadType::User,
        }
    }

    pub fn group(id: impl Into<String>) -> Self {
        Self {
            thread_id: id.into(),
            thread_type: ThreadType::Group,
        }
    }

    pub fn from_db(thread_id: impl Into<String>, ttype: i32) -> Self {
        Self {
            thread_id: thread_id.into(),
            thread_type: if ttype == thread_type::GROUP {
                ThreadType::Group
            } else {
                ThreadType::User
            },
        }
    }

    pub fn db_type(&self) -> i32 {
        self.thread_type.as_i32()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LoginMethod {
    #[default]
    Qr,
    PhonePassword,
    Enterprise,
    ResetPassword,
    Register,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QrSessionMode {
    #[default]
    Desktop,
    Web,
}

#[derive(Clone)]
pub struct PasswordLoginState {
    pub method: LoginMethod,
    pub qr_session_mode: QrSessionMode,
    pub country_iso: String,
    pub country_code: String,
    pub country_dropdown_open: bool,
    pub country_search: String,
    pub often_countries: Vec<SupportCountry>,
    pub all_countries: Vec<SupportCountry>,
    pub phone: String,
    pub password: String,
    pub show_password: bool,
    pub captcha_token: String,
    pub captcha_text: String,
    pub captcha_texture: Option<TextureHandle>,
    pub captcha_expires_at_ms: i64,
    pub captcha_loading: bool,
    pub submitting: bool,
    pub error_message: Option<String>,
    pub failure_count: u8,
    pub security_question: Option<SecurityQuestionChallenge>,
    pub selected_answers: Vec<String>,
    pub question_received_ms: i64,
    pub enterprise_email: String,
    pub auth_otp_code: String,
    pub auth_otp_sent: bool,
    pub auth_otp_token: String,
    pub auth_otp_enk: String,
    pub auth_new_password: String,
    pub auth_confirm_password: String,
    pub auth_otp_status: Option<String>,
}

impl Default for PasswordLoginState {
    fn default() -> Self {
        let countries = default_support_countries();
        Self {
            method: LoginMethod::Qr,
            qr_session_mode: QrSessionMode::Desktop,
            country_iso: "VN".to_string(),
            country_code: "84".to_string(),
            country_dropdown_open: false,
            country_search: String::new(),
            often_countries: countries.often_countries,
            all_countries: countries.countries,
            phone: String::new(),
            password: String::new(),
            show_password: false,
            captcha_token: String::new(),
            captcha_text: String::new(),
            captcha_texture: None,
            captcha_expires_at_ms: 0,
            captcha_loading: false,
            submitting: false,
            error_message: None,
            failure_count: 0,
            security_question: None,
            selected_answers: Vec::new(),
            question_received_ms: 0,
            enterprise_email: String::new(),
            auth_otp_code: String::new(),
            auth_otp_sent: false,
            auth_otp_token: String::new(),
            auth_otp_enk: String::new(),
            auth_new_password: String::new(),
            auth_confirm_password: String::new(),
            auth_otp_status: None,
        }
    }
}

impl PasswordLoginState {
    pub fn clear_sensitive(&mut self) {
        self.country_dropdown_open = false;
        self.country_search.clear();
        self.password.clear();
        self.show_password = false;
        self.captcha_token.clear();
        self.captcha_text.clear();
        self.captcha_texture = None;
        self.captcha_expires_at_ms = 0;
        self.captcha_loading = false;
        self.submitting = false;
        self.error_message = None;
        self.failure_count = 0;
        self.security_question = None;
        self.selected_answers.clear();
        self.question_received_ms = 0;
        self.enterprise_email.clear();
        self.auth_otp_code.clear();
        self.auth_otp_sent = false;
        self.auth_otp_token.clear();
        self.auth_otp_enk.clear();
        self.auth_new_password.clear();
        self.auth_confirm_password.clear();
        self.auth_otp_status = None;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthPhase {
    Initializing,
    QrGenerating,
    QrReady {
        code: String,
        generated_at_ms: i64,
        timeout_secs: u64,
    },
    QrScanned {
        display_name: String,
        avatar_url: String,
    },
    QrExpired,
    QrDeclined,
    QrRateLimited {
        retry_until_ms: i64,
        message: String,
    },
    ConnectingSession,
    RestoreNetworkError(String),
    Authenticated,
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WsConnectionStatus {
    Connecting,
    Connected,
    Disconnected,
    DuplicateConnection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavTab {
    Messages,
    Contacts,
    Cloud,
    Todo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConvFilter {
    #[default]
    Priority,
    Other,
    Unread,
    Groups,
    Strangers,
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum RightDrawerMediaTab {
    #[default]
    Images,
    Files,
    Links,
    Voice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContactsSubTab {
    Friends,
    Groups,
    Requests,
    GroupInvites,
    OfficialAccounts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    General,
    Notifications,
    Appearance,
    Storage,
    Shortcuts,
    Privacy,
    QuickMessages,
    Account,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ComposerTab {
    #[default]
    Emoji,
    Sticker,
    Gif,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CloudMediaFilter {
    #[default]
    All,
    Media,
    Files,
    Links,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TodoFilterTab {
    #[default]
    AssignedToMe,
    CreatedByMe,
    Following,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GroupMgmtTab {
    #[default]
    Settings,
    Members,
    Pending,
    Blocked,
    Danger,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum ExcelPasteMode {
    #[default]
    Ask,
    Image,
    Text,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub close_to_tray: bool,
    pub sound_enabled: bool,
    pub notifications_enabled: bool,
    pub enter_to_send: bool,
    pub font_scale: f32,
    #[serde(with = "theme_mode_serde")]
    pub theme: ThemeMode,
    pub convert_emoticons: bool,
    pub hide_notification_preview: bool,
    pub auto_start_windows: bool,
    pub custom_download_dir: Option<String>,
    pub start_minimized: bool,
    pub hidden_auto_lock_mins: u32,
    #[serde(with = "notification_tone_serde")]
    pub notification_tone: NotificationTone,
    #[serde(default = "default_notification_volume")]
    pub notification_volume: f32,
    pub dnd_enabled: bool,
    #[serde(default = "default_dnd_start_hour")]
    pub dnd_start_hour: u8,
    #[serde(default = "default_dnd_end_hour")]
    pub dnd_end_hour: u8,
    pub mic_device_id: Option<u32>,
    #[serde(default = "default_true")]
    pub voice_auto_play_next: bool,
    #[serde(default = "default_true")]
    pub send_photo_hd: bool,
    #[serde(default = "default_auto_download_max_mb")]
    pub auto_download_max_mb: u32,
    #[serde(default = "default_max_cache_mb")]
    pub max_cache_mb: u32,
    pub screenshot_hotkey_mods: u32,
    pub screenshot_hotkey_vk: u32,
    pub screenshot_hotkey_hide_window: bool,
    pub proxy_url: String,
    #[serde(with = "accent_preset_serde")]
    pub accent_preset: AccentPreset,
    pub chat_wallpaper_preset: u8,
    pub chat_wallpaper_path: Option<String>,
    #[serde(default)]
    pub app_lock_timeout_mins: u32,
    #[serde(default = "default_translate_target_lang")]
    pub translate_target_lang: String,
    #[serde(default = "default_true")]
    pub spellcheck_enabled: bool,
    #[serde(default)]
    pub always_on_top: bool,
    #[serde(default = "default_true")]
    pub send_typing_enabled: bool,
    #[serde(default = "default_true")]
    pub show_typing_indicator: bool,
    #[serde(default)]
    pub excel_paste_mode: ExcelPasteMode,
    #[serde(default)]
    pub use_system_proxy: bool,
    #[serde(default)]
    pub zalo_uri_registered: bool,
    #[serde(default = "default_true")]
    pub archived_chat_status: bool,
    #[serde(default = "default_true")]
    pub quick_message_status: bool,
    #[serde(default = "default_voice_playback_speed")]
    pub voice_playback_speed: f32,
    #[serde(default)]
    pub audio_output_device_id: Option<String>,
    #[serde(default = "default_ui_language")]
    pub ui_language: String,
    #[serde(default = "default_true")]
    pub sticker_suggestions_enabled: bool,
    #[serde(default = "default_true")]
    pub auto_play_animated_stickers: bool,
    #[serde(default = "default_true")]
    pub link_preview_enabled: bool,
    #[serde(default = "default_true")]
    pub double_click_react_enabled: bool,
    #[serde(default)]
    pub toggle_window_hotkey_mods: u32,
    #[serde(default)]
    pub toggle_window_hotkey_vk: u32,
    #[serde(default)]
    pub high_contrast_override: Option<bool>,
    #[serde(default = "default_true")]
    pub mic_noise_gate: bool,
    #[serde(default = "default_true")]
    pub mic_auto_gain: bool,
    #[serde(default = "default_true")]
    pub ai_translate_suggest_enabled: bool,
}

fn default_translate_target_lang() -> String {
    "vi".to_string()
}

fn default_ui_language() -> String {
    "vi".to_string()
}

impl AppSettings {
    pub fn is_in_dnd_window(&self, hour: u8) -> bool {
        if !self.dnd_enabled {
            return false;
        }
        let h = hour % 24;
        let start = self.dnd_start_hour % 24;
        let end = self.dnd_end_hour % 24;
        if start == end {
            true
        } else if start < end {
            h >= start && h < end
        } else {
            h >= start || h < end
        }
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            close_to_tray: true,
            sound_enabled: true,
            notifications_enabled: true,
            enter_to_send: true,
            font_scale: 1.0,
            theme: ThemeMode::Light,
            convert_emoticons: true,
            hide_notification_preview: false,
            auto_start_windows: false,
            custom_download_dir: None,
            start_minimized: false,
            hidden_auto_lock_mins: 15,
            notification_tone: NotificationTone::DefaultChime,
            notification_volume: 0.7,
            dnd_enabled: false,
            dnd_start_hour: 22,
            dnd_end_hour: 7,
            mic_device_id: None,
            voice_auto_play_next: true,
            send_photo_hd: true,
            auto_download_max_mb: 25,
            max_cache_mb: 512,
            screenshot_hotkey_mods: 0,
            screenshot_hotkey_vk: 0,
            screenshot_hotkey_hide_window: false,
            proxy_url: String::new(),
            accent_preset: AccentPreset::ZaloBlue,
            chat_wallpaper_preset: 0,
            chat_wallpaper_path: None,
            app_lock_timeout_mins: 0,
            translate_target_lang: default_translate_target_lang(),
            spellcheck_enabled: true,
            always_on_top: false,
            send_typing_enabled: true,
            show_typing_indicator: true,
            excel_paste_mode: ExcelPasteMode::Ask,
            use_system_proxy: false,
            zalo_uri_registered: false,
            archived_chat_status: true,
            quick_message_status: true,
            voice_playback_speed: default_voice_playback_speed(),
            audio_output_device_id: None,
            ui_language: default_ui_language(),
            sticker_suggestions_enabled: true,
            auto_play_animated_stickers: true,
            link_preview_enabled: true,
            double_click_react_enabled: true,
            toggle_window_hotkey_mods: 0,
            toggle_window_hotkey_vk: 0,
            high_contrast_override: None,
            mic_noise_gate: true,
            mic_auto_gain: true,
            ai_translate_suggest_enabled: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PendingAttachment {
    pub id: u64,
    pub filename: String,
    pub path: Option<PathBuf>,
    pub bytes: Option<Vec<u8>>,
    pub size_bytes: u64,
    pub is_image: bool,
    pub is_folder: bool,
    pub is_hd: bool,
    pub rotation_quarter_turns: u8,
    pub edited_bytes: Option<Vec<u8>>,
    pub edit_annotations: Vec<ScreenshotAnnotation>,
    pub edit_crop: Option<[f32; 4]>,
}

#[derive(Debug, Clone, Default)]
pub struct ThreadDraft {
    pub text: String,
    pub mentions: Vec<OutgoingMention>,
    pub attachments: Vec<PendingAttachment>,
    pub reply_to: Option<DbMessage>,
    pub urgency: i32,
    pub text_styles: Vec<OutgoingStyle>,
    pub parsed_link: Option<ParsedLink>,
    pub last_parsed_url: String,
}

impl ThreadDraft {
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.attachments.is_empty() && self.reply_to.is_none()
    }
}

#[derive(Debug, Clone)]
pub struct ActiveVoiceRecording {
    pub thread: ThreadKey,
    pub started_at_ms: i64,
    pub live_duration_ms: u64,
    pub live_peaks: Vec<f32>,
    pub is_paused: bool,
    pub is_max_duration_reached: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScreenshotTool {
    #[default]
    Select,
    Pen,
    Arrow,
    Rect,
    Ellipse,
    Text,
    Blur,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScreenshotAnnotation {
    pub tool: ScreenshotTool,
    pub points: Vec<(f32, f32)>,
    pub color: [u8; 4],
    pub stroke_width: f32,
    pub text: String,
}

#[derive(Clone)]
pub struct ScreenshotCropState {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<Vec<u8>>,
    pub tex: Option<TextureHandle>,
    pub target_thread: Option<ThreadKey>,
    pub active_tool: ScreenshotTool,
    pub stroke_color: [u8; 4],
    pub stroke_width: f32,
    pub text_input: String,
    pub annotations: Vec<ScreenshotAnnotation>,
    pub redo_stack: Vec<ScreenshotAnnotation>,
    pub qr_scan_mode: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LightboxQrScanState {
    Scanning,
    Found {
        payload: String,
        center_norm: Option<(f32, f32)>,
    },
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrResultState {
    pub raw_text: String,
    pub source_label: String,
    pub lookup_error: Option<String>,
    pub show_wifi_password: bool,
}

#[derive(Clone)]
pub struct VideoPlayerState {
    pub msg_id: String,
    pub url: String,
    pub local_path: Option<PathBuf>,
    pub title: String,
    pub texture: Option<TextureHandle>,
    pub duration_ms: i64,
    pub position_ms: i64,
    pub width: u32,
    pub height: u32,
    pub is_playing: bool,
    pub volume: f32,
    pub pre_mute_volume: f32,
    pub playback_speed: f32,
    pub fullscreen: bool,
    pub error: Option<String>,
    pub loading: bool,
    pub gallery_items: Vec<LightboxGalleryItem>,
}

impl VideoPlayerState {
    pub fn new_loading(msg_id: String, url: String, title: String) -> Self {
        Self {
            msg_id,
            url,
            local_path: None,
            title,
            texture: None,
            duration_ms: 0,
            position_ms: 0,
            width: 0,
            height: 0,
            is_playing: true,
            volume: 0.8,
            pre_mute_volume: 0.8,
            playback_speed: 1.0,
            fullscreen: false,
            error: None,
            loading: true,
            gallery_items: Vec::new(),
        }
    }

    pub fn with_gallery_items(mut self, items: Vec<LightboxGalleryItem>) -> Self {
        self.gallery_items = items;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallSignalingAction {
    Ring,
    Cancel,
    End,
}

#[derive(Debug, Clone)]
pub struct TypingIndicator {
    pub uid: String,
    pub display_name: String,
    pub expires_at_ms: i64,
    pub is_file_sending: bool,
}

#[derive(Debug, Clone)]
pub struct IncomingFriendRequest {
    pub uid: String,
    pub display_name: String,
    pub avatar: String,
    pub message: String,
    pub ts: i64,
}

#[derive(Debug, Clone)]
pub struct LoadedImage {
    pub key: String,
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

#[derive(Clone)]
pub struct AnimatedImageFrames {
    pub key: String,
    pub frames: Vec<(TextureHandle, u64)>,
    pub total_duration_ms: u64,
}

impl AnimatedImageFrames {
    pub fn frame_at(&self, elapsed_ms: u64) -> Option<(&TextureHandle, u64)> {
        let first = self.frames.first()?;
        if self.frames.len() == 1 || self.total_duration_ms == 0 {
            return Some((&first.0, first.1));
        }
        let mut remaining = elapsed_ms % self.total_duration_ms;
        for (handle, delay_ms) in &self.frames {
            let step = (*delay_ms).max(1);
            if remaining < step {
                let wait_ms = (step - remaining).max(1);
                return Some((handle, wait_ms));
            }
            remaining -= step;
        }
        self.frames
            .last()
            .map(|(handle, delay_ms)| (handle, (*delay_ms).max(1)))
    }
}

#[derive(Debug, Clone)]
pub enum ConfirmAction {
    DeleteConversation(ThreadKey),
    ClearHistory(ThreadKey),
    RemoveFriend(String),
    LeaveGroup {
        group_id: String,
        silent: bool,
    },
    KickMember {
        group_id: String,
        member_id: String,
        member_name: String,
    },
    Logout,
    BlockUser {
        uid: String,
        name: String,
    },
    DisperseGroup(String),
    DeleteBatch {
        thread: ThreadKey,
        msgs: Vec<DbMessage>,
        only_me: bool,
    },
    RecallBatch {
        thread: ThreadKey,
        msgs: Vec<DbMessage>,
    },
    TransferOwner {
        group_id: String,
        new_owner_id: String,
        new_owner_name: String,
    },
    DeleteBoardItem {
        thread: ThreadKey,
        topic_id: String,
        is_reminder: bool,
    },
    DeleteTodo {
        todo_id: String,
    },
    ResetHiddenPin,
}

#[derive(Debug, Clone)]
pub enum ModalKind {
    None,
    ProfileAndLogout,
    AddFriend {
        phone: String,
        searching: bool,
        result: Option<FindUserResult>,
        greeting: String,
        error: Option<String>,
    },
    CreateGroup {
        name: String,
        search: String,
        selected_uids: HashSet<String>,
        avatar_path: Option<PathBuf>,
        error: Option<String>,
    },
    AddGroupMembers {
        group_id: String,
        search: String,
        selected_uids: HashSet<String>,
    },
    RenameGroup {
        group_id: String,
        name: String,
    },
    ForwardMessage {
        msg: DbMessage,
        search: String,
        selected_targets: Vec<ThreadKey>,
        comment: String,
    },
    ForwardMessages {
        msgs: Vec<DbMessage>,
        search: String,
        selected_targets: Vec<ThreadKey>,
        comment: String,
    },
    ImageLightbox {
        title: String,
        url: String,
        image_key: String,
        thread: Option<ThreadKey>,
        msg_id: Option<String>,
        zoom: f32,
        rotation_quarter_turns: u8,
        fullscreen: bool,
        gallery_items: Vec<LightboxGalleryItem>,
    },
    Settings {
        tab: SettingsTab,
    },
    UserProfile(String),
    EditSelfProfile {
        name: String,
        gender: i32,
        dob_str: String,
        initial_dob_str: String,
        status: String,
        initial_status: String,
        avatar_path: Option<PathBuf>,
        saving: bool,
    },
    CreatePoll {
        group_id: String,
        question: String,
        options: Vec<String>,
        allow_multi: bool,
        allow_add_option: bool,
        anonymous: bool,
        expired_days: i32,
        is_hide_vote_preview: bool,
        pin_to_board: bool,
    },
    LabelManager {
        editing_id: Option<String>,
        name_input: String,
        emoji_input: String,
        color_idx: usize,
    },
    GroupManagement {
        group_id: String,
        tab: GroupMgmtTab,
        pending_loading: bool,
        blocked_loading: bool,
        pending: Vec<PendingGroupMember>,
        blocked: Vec<GroupMember>,
        confirm_owner_uid: Option<String>,
        setting_draft: Option<GroupSetting>,
    },
    JoinGroupByLink {
        link_input: String,
        loading: bool,
        preview: Option<GroupLinkInfo>,
        error: Option<String>,
    },
    CreateBoardItem {
        thread: ThreadKey,
        is_reminder: bool,
        title: String,
        hours_from_now: i32,
        repeat: i32,
        pin: bool,
        edit_topic_id: Option<String>,
        date_str: String,
        time_str: String,
    },
    EditTodo {
        todo: TodoItem,
        content: String,
        description: String,
        due_date_str: String,
        due_time_str: String,
        assignee_uids: Vec<String>,
    },
    CreateTodoFromMessage {
        thread: ThreadKey,
        msg_id: String,
        preview: String,
        content: String,
        assignee_uids: Vec<String>,
        due_date_str: String,
        due_time_str: String,
    },
    MediaGallery {
        thread: ThreadKey,
        filter: RightDrawerMediaTab,
    },
    HiddenPinSetup {
        target_thread: Option<ThreadKey>,
        pin_input: String,
        confirm_pin: String,
        is_reset: bool,
    },
    HiddenUnlockPrompt {
        pin_input: String,
        error: Option<String>,
    },
    AliasEdit {
        uid: String,
        current_name: String,
        alias_input: String,
        return_to_profile: bool,
    },
    ReactionDetails {
        title: String,
        thread: ThreadKey,
        msg_id: String,
        cli_msg_id: String,
        entries: Vec<ReactionDetailEntry>,
    },
    StarredMessages {
        search: String,
    },
    ScreenshotCrop,
    VideoPlayer,
    DocumentPreview {
        title: String,
        filename: String,
        content_text: String,
        truncated: bool,
        is_binary: bool,
        local_path: PathBuf,
    },
    PollVoters {
        group_id: String,
        poll_id: i64,
    },
    StickerStore,
    PendingImageEdit {
        thread: ThreadKey,
        attachment_id: u64,
    },
    AvatarHistory {
        post_social: bool,
    },
    ReportAbuse {
        target_uid: String,
        display_name: String,
    },
    TodoDetail {
        todo_id: String,
    },
    AutoReplyManager,
    LinkedDevices,
    BackupExport,
    QrScanner,
    QrResult(QrResultState),
    IncomingCall(VoipCallDetail),
    Confirm(ConfirmAction),
    CatalogManager,
    BroadcastComposer,
    ScheduledMessages,
    CalendarModal,
    WebcamCapture {
        target_thread: Option<ThreadKey>,
    },
    CustomStickerMaker {
        source_path: Option<PathBuf>,
        name: String,
        cutout_mode: crate::sticker_maker::StickerCutoutMode,
        bg_tolerance: u8,
        caption_text: String,
        caption_pos: crate::sticker_maker::StickerTextPosition,
        refinement_points: Vec<crate::sticker_maker::StickerRefinementPoint>,
        error: Option<String>,
    },
    AccountSwitcher,
    ChangePassword {
        cur_password: String,
        new_password: String,
        confirm_password: String,
        tfa_enabled: bool,
        has_password: Option<bool>,
        submitting: bool,
        error: Option<String>,
    },
    AppLockSetup {
        disabling: bool,
        passcode: String,
        confirm_passcode: String,
        current_passcode: String,
        timeout_mins: u32,
        error: Option<String>,
    },
    TextFileEditor,
    BankTransfer,
    MyDocuments,
    MessageInfo,
    OcrResult,
    ExcelPastePrompt,
    DownloadManager,
    MultiGroupMemberAction {
        target_uid: String,
        target_name: String,
        is_kick: bool,
        selected_gids: HashSet<String>,
        search: String,
    },
    ZCloudManager,
}

impl ModalKind {
    /// Creates a `CustomStickerMaker` modal with default real-sticker editor options.
    pub fn new_custom_sticker_maker(source_path: Option<PathBuf>, name: String) -> Self {
        let defaults = crate::sticker_maker::StickerBuildOptions::default();
        Self::CustomStickerMaker {
            source_path,
            name,
            cutout_mode: defaults.cutout_mode,
            bg_tolerance: defaults.bg_tolerance,
            caption_text: defaults.caption_text,
            caption_pos: defaults.caption_pos,
            refinement_points: defaults.refinement_points,
            error: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ZCloudTab {
    #[default]
    Overview,
    Media,
    Family,
    Backup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ZCloudMediaFilter {
    #[default]
    All,
    Photos,
    Videos,
    Files,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VoipCallPhase {
    #[default]
    Idle,
    OutgoingDialing,
    OutgoingRinging,
    Connecting,
    Reconnecting,
    Active,
}

#[derive(Debug, Clone, Default)]
pub struct VoipUiState {
    pub phase: VoipCallPhase,
    pub in_call: bool,
    pub call_id: Option<String>,
    pub peer_uid: Option<String>,
    pub group_id: Option<String>,
    pub peer_name: String,
    pub peer_avatar: String,
    pub is_video: bool,
    pub is_group: bool,
    pub status_text: String,
    pub connected_at_ms: Option<i64>,
    pub mic_muted: bool,
    pub speaker_muted: bool,
    pub camera_enabled: bool,
    pub remote_camera_enabled: bool,
    pub minimized: bool,
    pub local_mic_level: f32,
    pub remote_audio_level: f32,
    pub local_video_frame: Option<(u32, u32, Vec<u8>)>,
    pub remote_video_frame: Option<(u32, u32, Vec<u8>)>,
    pub remote_group_frames: HashMap<u32, (u32, u32, Vec<u8>)>,
    pub local_video_rev: u64,
    pub remote_video_rev: u64,
    pub video_frame_rev: u64,
}

#[derive(Debug, Clone, Default)]
pub struct E2eeUiState {
    pub initialized: bool,
    pub device_id: i32,
    pub registration_id: u32,
    pub enabled_thread_uids: HashSet<String>,
    pub waiting_ack_uids: HashSet<String>,
    pub enabled_group_ids: HashSet<String>,
    pub waiting_group_ids: HashSet<String>,
    pub last_error: Option<String>,
}

impl E2eeUiState {
    pub fn is_thread_enabled(&self, thread_id: &str, is_group: bool) -> bool {
        if is_group {
            self.enabled_group_ids.contains(thread_id)
        } else {
            self.enabled_thread_uids.contains(thread_id)
        }
    }

    pub fn is_thread_waiting(&self, thread_id: &str, is_group: bool) -> bool {
        if is_group {
            self.waiting_group_ids.contains(thread_id)
        } else {
            self.waiting_ack_uids.contains(thread_id)
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ZCloudUiState {
    pub active_tab: ZCloudTab,
    pub filter: ZCloudMediaFilter,
    pub sort_by_size: bool,
    pub loading: bool,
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
    pub items: Vec<DbZCloudItem>,
    pub offset: usize,
    pub has_more: bool,
    pub selected_noise_ids: HashSet<String>,
    pub bulk_progress: Option<(usize, usize)>,
    pub key_sync_status: Option<String>,
    pub backup_status: Option<String>,
    pub pc2mb_uploading: bool,
    pub pc2mb_progress: f32,
    pub pc2mb_status: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct AppLockState {
    pub enabled: bool,
    pub locked: bool,
    pub timeout_mins: u32,
    pub unlock_input: String,
    pub unlock_error: Option<String>,
    pub last_activity_ms: i64,
}

#[derive(Debug, Clone, Default)]
pub struct AccountSwitchState {
    pub accounts: Vec<AccountProfileSummary>,
    pub active_uid: Option<String>,
    pub switching: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MobileSyncPhase {
    #[default]
    Idle,
    WaitingMobileWakeup,
    WaitingMobileConfirm,
    DownloadingMetadata,
    ImportingConversations,
    DownloadingMessages,
    ImportingMessages,
    SyncingThread,
    Completed,
    Cancelled,
    Failed,
}

impl MobileSyncPhase {
    /// Returns `true` when mobile message synchronization is actively in progress.
    pub fn is_running(&self) -> bool {
        matches!(
            self,
            Self::WaitingMobileWakeup
                | Self::WaitingMobileConfirm
                | Self::DownloadingMetadata
                | Self::ImportingConversations
                | Self::DownloadingMessages
                | Self::ImportingMessages
                | Self::SyncingThread
        )
    }

    /// Returns a clean user-facing Vietnamese status label for this phase.
    pub fn default_status_label(&self) -> &'static str {
        match self {
            Self::Idle => "",
            Self::WaitingMobileWakeup => "Đang gửi yêu cầu đồng bộ tới điện thoại...",
            Self::WaitingMobileConfirm => "Vui lòng xác nhận đồng bộ trên điện thoại...",
            Self::DownloadingMetadata => "Đang tải thông tin phiên đồng bộ...",
            Self::ImportingConversations => "Đang nhập danh sách cuộc trò chuyện...",
            Self::DownloadingMessages => "Đang tải lịch sử tin nhắn từ điện thoại...",
            Self::ImportingMessages => "Đang lưu tin nhắn đã đồng bộ...",
            Self::SyncingThread => "Đang đồng bộ tin nhắn cuộc trò chuyện...",
            Self::Completed => "Đã hoàn tất đồng bộ tin nhắn từ điện thoại.",
            Self::Cancelled => "Đã hủy đồng bộ tin nhắn từ điện thoại.",
            Self::Failed => "Không thể đồng bộ tin nhắn từ điện thoại.",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MobileSyncProgress {
    pub phase: MobileSyncPhase,
    pub sync_id: Option<String>,
    pub sync_type: i32,
    pub target_thread: Option<ThreadKey>,
    pub transfer_status: Option<i64>,
    pub conversations_done: usize,
    pub conversations_total: usize,
    pub messages_downloaded: usize,
    pub messages_imported: usize,
    pub batches_done: usize,
    pub batches_total: usize,
    pub last_synced_at_ms: i64,
    pub status_message: String,
    pub error_message: Option<String>,
    pub can_wake_mobile: bool,
}

impl MobileSyncProgress {
    /// Returns `true` when synchronization is actively running.
    pub fn is_active(&self) -> bool {
        self.phase.is_running()
    }

    /// Returns the best user-facing Vietnamese status string when non-idle.
    pub fn display_text(&self) -> Option<&str> {
        if self.phase == MobileSyncPhase::Idle && self.status_message.trim().is_empty() {
            return None;
        }
        if self.phase == MobileSyncPhase::Failed
            && let Some(err) = self.error_message.as_deref()
            && !err.trim().is_empty()
        {
            return Some(err.trim());
        }
        let msg = self.status_message.trim();
        if !msg.is_empty() {
            return Some(msg);
        }
        let fallback = self.phase.default_status_label();
        (!fallback.is_empty()).then_some(fallback)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProfileExtraCache {
    pub photos: Vec<String>,
    pub bk_photos: Vec<String>,
    pub group_ids: Vec<String>,
    pub fetched_at_ms: i64,
}

impl ProfileExtraCache {
    /// Converts a fetched [`ProfileExtraInfo`] payload into a timestamped UI cache record.
    pub fn from_proto(info: ProfileExtraInfo, fetched_at_ms: i64) -> Self {
        Self {
            photos: info.photos,
            bk_photos: info.bk_photos,
            group_ids: info.group_ids,
            fetched_at_ms,
        }
    }
}

impl From<ProfileExtraInfo> for ProfileExtraCache {
    fn from(info: ProfileExtraInfo) -> Self {
        Self::from_proto(info, 0)
    }
}

#[derive(Debug, Clone)]
pub struct CustomStickerItem {
    pub id: String,
    pub name: String,
    pub file_path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub uploaded_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct DocumentPreviewMeta {
    pub kind_label: String,
    pub is_pdf: bool,
    pub pdf_page_count: u32,
    pub pdf_current_page: u32,
    pub pdf_zoom: f32,
    pub pdf_loading: bool,
    pub pdf_error: Option<String>,
}

impl Default for DocumentPreviewMeta {
    fn default() -> Self {
        Self {
            kind_label: String::new(),
            is_pdf: false,
            pdf_page_count: 0,
            pdf_current_page: 0,
            pdf_zoom: 1.0,
            pdf_loading: false,
            pdf_error: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct CatalogManagerState {
    pub catalogs: Vec<CatalogItem>,
    pub selected_catalog_id: Option<String>,
    pub products_by_catalog: HashMap<String, Vec<ProductItem>>,
    pub loading: bool,
    pub error: Option<String>,
    pub new_catalog_name: String,
    pub edit_product_id: Option<String>,
    pub form_name: String,
    pub form_price: String,
    pub form_desc: String,
    pub form_photo_paths: Vec<PathBuf>,
    pub form_existing_photos: Vec<String>,
    pub registered: Option<bool>,
}

#[derive(Debug, Clone, Default)]
pub struct BroadcastComposerState {
    pub selected_label_id: Option<String>,
    pub selected_threads: HashSet<ThreadKey>,
    pub search_query: String,
    pub text: String,
    pub sending: bool,
    pub sent_done: usize,
    pub sent_total: usize,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct ScheduledMessagesState {
    pub items: Vec<DbScheduledMessage>,
    pub loading: bool,
    pub target_thread: Option<ThreadKey>,
    pub draft_text: String,
    pub date_str: String,
    pub time_str: String,
    pub attachment_paths: Vec<PathBuf>,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CalendarViewState {
    pub year: i32,
    pub month: u32,
    pub selected_day: u32,
}

impl Default for CalendarViewState {
    fn default() -> Self {
        use chrono::Datelike as _;
        let now = Local::now();
        Self {
            year: now.year(),
            month: now.month(),
            selected_day: now.day(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct WebcamModalState {
    pub devices: Vec<(usize, String)>,
    pub selected_device_idx: usize,
    pub active: bool,
    pub recording: bool,
    pub elapsed_ms: u64,
    pub status_text: String,
    pub error: Option<String>,
}

#[derive(Clone)]
pub struct PendingImageEditorState {
    pub thread: ThreadKey,
    pub attachment_id: u64,
    pub src_width: u32,
    pub src_height: u32,
    pub src_rgba: Arc<Vec<u8>>,
    pub texture: Option<TextureHandle>,
    pub active_tool: ScreenshotTool,
    pub stroke_color: [u8; 4],
    pub stroke_width: f32,
    pub text_input: String,
    pub annotations: Vec<ScreenshotAnnotation>,
    pub redo_stack: Vec<ScreenshotAnnotation>,
    pub crop_rect: Option<[f32; 4]>,
    pub rotation_quarter_turns: u8,
    pub is_hd: bool,
    pub zoom: f32,
}

#[derive(Clone)]
pub struct DocumentPreviewState {
    pub rotation_quarter_turns: u8,
    pub page_jump_input: String,
    pub continuous_scroll: bool,
    pub rendered_scale: f32,
    pub text_search_query: String,
    pub pdf_page_textures: BTreeMap<usize, TextureHandle>,
    pub per_page_scale: BTreeMap<usize, f32>,
    pub opened_from_thread: Option<ThreadKey>,
}

impl Default for DocumentPreviewState {
    fn default() -> Self {
        Self {
            rotation_quarter_turns: 0,
            page_jump_input: String::new(),
            continuous_scroll: false,
            rendered_scale: 1.0,
            text_search_query: String::new(),
            pdf_page_textures: BTreeMap::new(),
            per_page_scale: BTreeMap::new(),
            opened_from_thread: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TransferItem {
    pub key: String,
    pub filename: String,
    pub dest_path: Option<PathBuf>,
    pub url: Option<String>,
    pub progress: f32,
    pub done_bytes: u64,
    pub total_bytes: Option<u64>,
    pub bytes_per_sec: u64,
    pub eta_secs: Option<u64>,
    pub paused: bool,
    pub is_upload: bool,
    pub finished: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextFileEditorState {
    pub filename: String,
    pub content: String,
    pub target_thread: Option<ThreadKey>,
    pub source_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BankTransferState {
    pub loading: bool,
    pub banks: Vec<zalo_proto::BankInfo>,
    pub cards: Vec<zalo_proto::BankCardItem>,
    pub selected_bin: String,
    pub bank_number: String,
    pub holder_name: String,
    pub editing_account_id: Option<i64>,
    pub target_thread: Option<ThreadKey>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MyDocumentsState {
    pub loading: bool,
    pub query: String,
    pub media_filter: Option<String>,
    pub items: Vec<zalo_store::DbMediaStoreItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageInfoState {
    pub thread: ThreadKey,
    pub msg_key: String,
    pub msg_id: String,
    pub ts: i64,
    pub sender_name: String,
    pub delivered_to: Vec<(String, String)>,
    pub seen_by: Vec<(String, String, i64)>,
    pub not_seen: Vec<(String, String)>,
    pub delivery_state: i32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OcrResultState {
    pub loading: bool,
    pub text: String,
    pub error: Option<String>,
    pub source_label: String,
    pub target_thread: Option<ThreadKey>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExcelPastePromptState {
    pub thread: ThreadKey,
    pub text: String,
    pub png_bytes: Vec<u8>,
    pub remember_choice: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveMessageEffect {
    pub id: i64,
    pub title: String,
    pub kind: i32,
    pub started_ms: i64,
    pub duration_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchDateFilter {
    #[default]
    All,
    Days7,
    Days30,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchTypeFilter {
    #[default]
    All,
    Text,
    Image,
    Video,
    File,
    Link,
    Voice,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoReplyEditorState {
    pub editing_id: Option<i64>,
    pub content: String,
    pub start_str: String,
    pub end_str: String,
    pub scope: i32,
    pub enable: bool,
    pub target_uids: HashSet<String>,
    pub uid_search: String,
    pub weekday_enabled: [bool; 7],
    pub weekly_mode: bool,
}

impl Default for AutoReplyEditorState {
    fn default() -> Self {
        Self {
            editing_id: None,
            content: String::new(),
            start_str: "08:00".to_string(),
            end_str: "22:00".to_string(),
            scope: 0,
            enable: true,
            target_uids: HashSet::new(),
            uid_search: String::new(),
            weekday_enabled: [true; 7],
            weekly_mode: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuickMsgPhotoEntry {
    pub url: String,
    pub thumb: String,
    pub raw_url: String,
    pub normal_url: String,
    pub hd_url: String,
    pub photo_id: String,
    pub width: u32,
    pub height: u32,
    pub local_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuickMessageEditorState {
    pub editing_id: Option<i64>,
    pub keyword: String,
    pub message: String,
    pub msg_type: i32,
    pub media_json: String,
    pub extra_photos: Vec<QuickMsgPhotoEntry>,
}

#[derive(Debug, Clone, Default)]
pub struct SpellCheckState {
    pub checked_thread: Option<ThreadKey>,
    pub checked_text: String,
    pub spans: Vec<SpellErrorSpan>,
}

#[derive(Debug, Clone, Default)]
pub struct StickerPickerState {
    pub open: bool,
    pub search_query: String,
    pub categories: Vec<StickerCategory>,
    pub selected_category: i64,
    pub category_stickers: Vec<StickerDetail>,
    pub pack_stickers_cache: HashMap<i64, Vec<StickerDetail>>,
    pub search_results: Vec<StickerDetail>,
    pub loading: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ConvListBannerState {
    pub banner_id: String,
    pub title: String,
    pub action_url: String,
    pub dismissed: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ThreadStorageEntry {
    pub thread: ThreadKey,
    pub title: String,
    pub message_count: i64,
    pub estimated_bytes: i64,
}

#[derive(Debug, Clone, Default)]
pub struct LightboxGalleryItem {
    pub url: String,
    pub title: String,
    pub msg_id: Option<String>,
    pub is_video: bool,
    pub sender_name: String,
    pub ts: i64,
    pub caption: String,
}

#[derive(Debug, Clone, Default)]
pub struct ParsedMessageAttachment {
    pub kind: AttachmentRenderKind,
    pub title: String,
    pub description: String,
    pub url: String,
    pub thumb_url: String,
    pub hd_url: String,
    pub file_size: u64,
    pub file_ext: String,
    pub sticker_id: i64,
    pub sticker_cate_id: i64,
    pub width: u32,
    pub height: u32,
    pub duration_ms: u64,
    pub contact_uid: String,
    pub contact_avatar: String,
    pub group_layout_id: i64,
    pub total_in_group: usize,
    pub poll_id: i64,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub address: String,
    pub item_id: String,
    pub event_time_ms: i64,
    pub task_status: Option<i32>,
    pub member_count: u64,
    pub is_deleted: bool,
    pub bank_name: String,
    pub bank_bin: String,
    pub bank_account_num: String,
    pub bank_account_name: String,
    pub bank_amount: String,
    pub catalog_id: String,
    pub product_id: String,
    pub product_price: String,
    pub ecard_greeting: String,
    pub ecard_sticker_url: String,
    pub assignees: Vec<String>,
    pub repeat: i32,
    pub creator_uid: String,
    pub poll_action: String,
    pub poll_actor_name: String,
    pub poll_is_anonymous: bool,
    pub poll_msg_vi: String,
    pub poll_msg_en: String,
    pub is_bank_transfer_card: bool,
    pub is_zinstant_card: bool,
    pub is_forwarded: bool,
    pub urgency: i32,
    pub sender_oa_verified: bool,
    pub sender_zalo_bot: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AttachmentRenderKind {
    #[default]
    Text,
    Image,
    Gif,
    Video,
    File,
    Sticker,
    Link,
    Voice,
    ContactCard,
    Ecard,
    GroupInviteCard,
    StickerPackCard,
    TodoCard,
    ReminderCard,
    Location,
    Poll,
    CallLog,
    GroupEvent,
    BankCard,
    CatalogProduct,
    MiniApp,
    OaZinstant,
    Deleted,
    SystemOrOther,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReactionDetailEntry {
    pub emoji: String,
    pub wire_icon: String,
    pub uid: String,
    pub display_name: String,
}

/// Resolved presence state for a user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserPresenceStatus {
    Online {
        on_pc: bool,
        on_web: bool,
        user_mode: i32,
    },
    LastActive(i64),
    Hidden,
    Unknown,
}

/// Semantic visual tone for a user status badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusBadgeTone {
    Accent,
    Success,
    Warning,
    Danger,
    Muted,
}

/// Localized badge metadata for a user row or header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserStatusBadge {
    pub label: String,
    pub tone: StatusBadgeTone,
}

#[derive(Debug, Clone)]
pub struct ToastNotice {
    pub text: String,
    pub is_error: bool,
    pub expires_at_ms: i64,
}

pub struct AppState {
    pub theme: ThemeMode,
    pub settings: AppSettings,
    pub auth_phase: AuthPhase,
    pub qr_texture: Option<TextureHandle>,
    pub password_login: PasswordLoginState,
    pub login_proxy_open: bool,
    pub login_proxy_input: String,
    pub self_uid: String,
    pub self_user: Option<User>,
    pub send2me_id: String,

    pub ws_status: WsConnectionStatus,
    pub nav_tab: NavTab,
    pub conv_filter: ConvFilter,
    pub conv_search: String,
    pub selected_label_filter: Option<String>,
    pub labels: Vec<ConversationLabel>,
    pub contacts_tab: ContactsSubTab,
    pub contacts_search: String,

    pub conversations: Vec<DbConversation>,
    pub conversations_rev: u64,
    pub selected_thread: Option<ThreadKey>,
    pub messages_by_thread: HashMap<String, Vec<DbMessage>>,
    pub thread_msg_revs: HashMap<String, u64>,
    pub background_messages_evicted: bool,
    pub thread_awaiting_reload: HashSet<ThreadKey>,
    pub thread_has_more: HashMap<String, bool>,
    pub thread_pending_unreads: HashMap<String, i32>,
    pub loading_history_thread: Option<String>,
    pub scroll_to_bottom_pending: bool,
    pub scroll_to_bottom_threads: HashSet<ThreadKey>,

    pub users: HashMap<String, DbUser>,
    pub groups: HashMap<String, DbGroup>,
    pub online_uids: HashSet<String>,
    pub friend_online_uids_from_poll: HashSet<String>,
    pub contacts_online_only: bool,
    pub last_online_by_uid: HashMap<String, (bool, i64)>,
    pub thread_member_receipts: HashMap<ThreadKey, HashMap<String, (i64, i64)>>,
    pub typing_by_thread: HashMap<String, HashMap<String, TypingIndicator>>,
    pub pinned_topics_by_thread: HashMap<String, Vec<PinnedTopicItem>>,
    pub media_store_by_thread: HashMap<String, Vec<DbMediaStoreItem>>,
    pub poll_details: HashMap<i64, PollDetail>,
    pub group_links: HashMap<String, GroupLinkDetail>,

    pub incoming_requests: Vec<IncomingFriendRequest>,
    pub sent_requests: Vec<SentFriendRequestItem>,

    pub drafts: HashMap<ThreadKey, ThreadDraft>,
    pub mention_selected_idx: usize,
    pub next_attachment_id: u64,
    pub last_typing_sent_ms: i64,
    pub emoji_picker_open: bool,

    pub in_chat_search_open: bool,
    pub in_chat_search_query: String,
    pub in_chat_search_results: Vec<DbMessage>,
    pub global_search_messages: Vec<DbMessage>,
    pub global_search_query: String,
    pub highlight_msg_id: Option<(String, i64)>,
    pub scroll_to_msg_id: Option<String>,

    pub right_drawer_open: bool,
    pub right_drawer_tab: RightDrawerMediaTab,
    pub drawer_members_expanded: bool,
    pub drawer_media_expanded: bool,
    pub reaction_popover_msg_id: Option<String>,
    pub sticker_picker: StickerPickerState,
    pub sticker_details_cache: HashMap<i64, StickerDetail>,
    pub requested_sticker_ids: HashSet<i64>,
    pub recent_stickers: Vec<StickerDetail>,
    pub recent_emojis: Vec<String>,
    pub audio_snapshot: AudioPlaybackSnapshot,
    pub cache_size_bytes: u64,
    pub modal: ModalKind,
    pub toast: Option<ToastNotice>,

    pub textures: HashMap<String, TextureHandle>,
    pub animated_images: HashMap<String, AnimatedImageFrames>,
    pub anim_start_ms: i64,
    pub texture_lru: VecDeque<String>,
    pub ui_frame_seq: u64,
    pub texture_access_tick: u64,
    pub texture_last_used: HashMap<String, (u64, u64)>,
    pub pending_image_requests: HashSet<String>,
    pub failed_image_timestamps: HashMap<String, i64>,
    pub expired_image_keys: HashSet<String>,

    pub cloud_media_filter: CloudMediaFilter,
    pub cloud_search: String,
    pub multi_select_mode: bool,
    pub selected_msg_ids: HashSet<String>,
    pub composer_tab: ComposerTab,
    pub show_format_bar: bool,
    pub empty_groups_expanded: bool,
    pub gif_trending: Vec<GifItem>,
    pub gif_search_results: Vec<GifItem>,
    pub gif_search_query: String,
    pub gif_loading: bool,
    pub suggested_stickers: Vec<StickerDetail>,
    pub suggested_gifs: Vec<GifItem>,
    pub last_suggest_keyword: String,
    pub friend_suggestions: Vec<RecommendedFriendItem>,
    pub quick_messages: Vec<DbQuickMessage>,
    pub board_items_by_thread: HashMap<String, Vec<BoardTopic>>,
    pub reminders_by_thread: HashMap<String, Vec<ReminderItem>>,
    pub todos: Vec<TodoItem>,
    pub todo_filter: TodoFilterTab,
    pub todos_loading: bool,
    pub common_groups_by_uid: HashMap<String, Vec<String>>,
    pub blocked_users: Vec<DbUser>,
    pub group_invitations: Vec<GroupInvitationItem>,
    pub hidden_pin_md5: Option<String>,
    pub hidden_unlocked_until_ms: i64,
    pub voice_waveforms: HashMap<String, Vec<f32>>,
    pub active_voice_recording: Option<ActiveVoiceRecording>,
    pub screenshot_crop: Option<ScreenshotCropState>,
    pub media_store_has_more: HashMap<(ThreadKey, RightDrawerMediaTab), bool>,
    pub poll_failed_ids: HashMap<i64, i64>,
    pub failed_send_ids: HashSet<String>,
    pub drop_target_thread: Option<ThreadKey>,
    pub thread_unread_anchor: HashMap<ThreadKey, (String, i64)>,
    pub thread_viewing_history: HashSet<ThreadKey>,
    pub failed_sticker_ids: HashMap<i64, i64>,
    pub animated_image_lru: HashMap<String, u64>,
    pub animated_image_last_frame: HashMap<String, u64>,
    pub animated_image_tick: u64,
    pub account_settings: AccountSettings,
    pub account_settings_loaded: bool,
    pub drawer_open_board_requested: bool,
    pub mini_player_collapsed: bool,
    pub active_voice_sender_label: String,
    pub pending_hide_after_pin: Option<ThreadKey>,
    pub contacts_label_filter: Option<String>,
    pub in_chat_search_loading: bool,
    pub in_chat_search_sender_filter: Option<String>,
    pub transfer_progress: HashMap<String, (f32, u64, u64)>,
    pub user_qr_codes: HashMap<String, String>,
    pub reminder_responses: HashMap<String, (Vec<String>, Vec<String>)>,
    pub starred_messages: Vec<DbMessage>,
    pub friend_requests_loading: bool,
    pub global_search_files: Vec<DbMediaStoreItem>,
    pub global_search_links: Vec<DbMediaStoreItem>,
    pub recent_searches: Vec<String>,
    pub global_search_phone_result: Option<(String, Option<FindUserResult>)>,
    pub media_sender_filter: Option<String>,
    pub media_search_query: String,
    pub user_online_status: HashMap<String, i64>,
    pub personal_sticker_cates: Vec<i64>,
    pub personal_sticker_version: i64,
    pub previous_messages_thread: Option<ThreadKey>,
    pub voice_items_by_thread: HashMap<String, Vec<DbMessage>>,
    pub scroll_to_selected_conv: bool,
    pub pending_scroll_selected_conv: Option<ThreadKey>,
    pub video_player: Option<VideoPlayerState>,
    pub popout_threads: Vec<ThreadKey>,
    pub board_versions: HashMap<String, i64>,
    pub block_sharing_threads: HashSet<ThreadKey>,
    pub close_friend_uids: HashSet<String>,
    pub translated_messages: HashMap<String, (String, bool)>,
    pub voice_transcripts: HashMap<String, (String, bool)>,
    pub scanned_url_safety: HashMap<String, bool>,
    pub media_renewing_ids: HashSet<String>,
    pub gif_recents: Vec<GifItem>,
    pub gif_favorites: Vec<GifItem>,
    pub gif_has_more: bool,
    pub gif_next_offset: u32,
    pub favorite_stickers: Vec<StickerDetail>,
    pub recommended_stickers_json: Option<serde_json::Value>,
    pub avatar_history: Vec<AvatarHistoryItem>,
    pub avatar_history_next_id: Option<String>,
    pub avatar_history_has_more: bool,
    pub linked_devices: Option<LinkedDevicesResponse>,
    pub auto_replies: Vec<AutoReplyItem>,
    pub blocked_users_has_more: bool,
    pub blocked_users_page: i32,
    pub blocked_group_members_has_more: HashMap<String, bool>,
    pub group_invitations_has_more: bool,
    pub cloud_custom_tags: Vec<String>,
    pub cloud_message_tags: HashMap<String, String>,
    pub media_store_tags: HashMap<String, String>,
    pub todo_has_more: bool,
    pub todo_scroll_id: String,
    pub todo_comments: HashMap<String, Vec<DbTodoComment>>,
    pub cache_category_stats: CacheCategoryStats,
    pub incoming_call: Option<VoipCallDetail>,
    pub audio_input_devices: Vec<(u32, String)>,
    pub parsed_attachment_cache: HashMap<(i64, String, usize), Arc<ParsedMessageAttachment>>,
    pub conv_label_ids_cache: HashMap<String, (String, Vec<String>)>,
    pub color_emoji_textures: HashMap<(String, u32), TextureHandle>,
    pub color_emoji_lru: VecDeque<(String, u32)>,
    pub failed_color_emoji_keys: HashSet<(String, u32)>,
    pub zalo_emoji_atlas: Option<TextureHandle>,
    pub zalo_emoji_atlas_requested: bool,
    pub cached_media_dirs: Option<(String, Option<PathBuf>, Option<PathBuf>)>,
    pub cached_media_file_paths: HashMap<String, Option<PathBuf>>,
    pub app_lock: AppLockState,
    pub account_switch: AccountSwitchState,
    pub custom_stickers: Vec<CustomStickerItem>,
    pub client_update_info: Option<ClientUpdateInfo>,
    pub update_banner_dismissed: bool,
    pub pdf_preview_texture: Option<TextureHandle>,
    pub webcam_preview_texture: Option<TextureHandle>,
    pub doc_preview_meta: DocumentPreviewMeta,
    pub doc_preview_gen: u64,
    pub catalog_mgr: CatalogManagerState,
    pub broadcast_composer: BroadcastComposerState,
    pub scheduled_msgs: ScheduledMessagesState,
    pub calendar_state: CalendarViewState,
    pub webcam_state: WebcamModalState,
    pub spell_check: SpellCheckState,
    pub translate_settings_by_thread: HashMap<String, TranslateSetting>,
    pub community_quota: Option<CommunityQuotaInfo>,
    pub account_has_password: Option<bool>,
    pub account_tfa_enabled: Option<bool>,
    pub sticker_store_search: String,
    pub transfer_items: BTreeMap<String, TransferItem>,
    pub text_file_editor: Option<TextFileEditorState>,
    pub bank_transfer: BankTransferState,
    pub my_documents: MyDocumentsState,
    pub message_info: Option<MessageInfoState>,
    pub ocr_state: OcrResultState,
    pub excel_paste_prompt: Option<ExcelPastePromptState>,
    pub active_message_effect: Option<ActiveMessageEffect>,
    pub pending_image_editor: Option<PendingImageEditorState>,
    pub doc_preview_state: DocumentPreviewState,
    pub auto_reply_editor: AutoReplyEditorState,
    pub quick_message_editor: QuickMessageEditorState,
    pub emoji_statuses: HashMap<String, zalo_proto::EmojiStatusItem>,
    pub emoji_status_configs: HashMap<String, zalo_proto::EmojiStatusConfigItem>,
    pub incoming_friend_requests: Vec<zalo_proto::RecommendedFriendItem>,
    pub friend_suggestion_greeting: String,
    pub windows_recent_files: Vec<crate::platform::RecentOsFile>,
    pub emoji_picker_reaction_target: Option<(ThreadKey, String)>,
    pub emoji_reaction_picker_open: bool,
    pub active_picker_viewport: Option<egui::ViewportId>,
    pub popout_always_on_top: HashSet<ThreadKey>,
    pub search_date_filter: SearchDateFilter,
    pub search_type_filter: SearchTypeFilter,
    pub audio_output_devices: Vec<(String, String)>,
    pub thread_scroll_offsets: HashMap<ThreadKey, f32>,
    pub thread_pinned_to_bottom: HashSet<ThreadKey>,
    pub thread_has_newer_window: HashSet<ThreadKey>,
    pub conv_list_banner: Option<ConvListBannerState>,
    pub selected_label_ids: Vec<String>,
    pub storage_breakdown: Vec<ThreadStorageEntry>,
    pub storage_breakdown_loading: bool,
    pub offline_queue_count: usize,
    pub giphy_categories: Vec<zalo_proto::models::GiphyCategoryItem>,
    pub sticker_suggest_keywords: Vec<String>,
    pub inline_link_previews: HashMap<String, zalo_proto::models::ParsedLinkResponse>,
    pub inline_link_preview_requested: HashSet<String>,
    pub pending_drag_out: Option<Vec<PathBuf>>,
    pub pending_composer_paste_thread: Option<ThreadKey>,
    pub thread_suppress_append_scroll: HashSet<ThreadKey>,
    pub important_messages: Vec<DbMessage>,
    pub important_messages_loading: bool,
    pub important_messages_has_more: bool,
    pub important_messages_last_id: Option<String>,
    pub community_quota_by_group: HashMap<String, serde_json::Value>,
    pub ai_compose_translation_suggestion: Option<(ThreadKey, String, String)>,
    pub mic_test_active: bool,
    pub mic_test_level: f32,
    pub mic_test_loopback: bool,
    pub qr_webcam_scanning: bool,
    pub qr_scan_busy: bool,
    pub lightbox_qr_cache: HashMap<String, LightboxQrScanState>,
    pub contact_tab_last_read_ts: i64,
    pub mobile_sync: MobileSyncProgress,
    pub profile_loading_uids: HashSet<String>,
    pub profile_extra_by_uid: HashMap<String, ProfileExtraCache>,
    pub full_avatar_by_uid: HashMap<String, FullAvatarInfo>,
    pub biz_profile_by_uid: HashMap<String, zalo_proto::BizProfileInfo>,
    pub profile_fetched_uids: HashSet<String>,
    pub profile_fetch_errors: HashMap<String, String>,
    pub common_groups_loaded_uids: HashSet<String>,
    pub common_groups_loading_uids: HashSet<String>,
    pub friend_req_status_by_uid: HashMap<String, FriendRequestStatus>,
    pub profile_rank_by_uid: HashMap<String, String>,
    pub avatar_history_loading: bool,
    pub avatar_history_error: Option<String>,
    pub avatar_history_busy: bool,
    pub avatar_history_upload_path: Option<PathBuf>,
    pub profile_action_busy_uids: HashSet<String>,
    pub profile_return_stack: Vec<ModalKind>,
    pub catalog_inspected_product_id: Option<(String, String)>,
    pub hotkey_recording_active: bool,
    pub composer_autocomplete_open: bool,
    pub popout_pinned_to_bottom: HashSet<ThreadKey>,
    pub popout_search_open: HashSet<ThreadKey>,
    pub composer_panel_height: f32,
    pub voip: VoipUiState,
    pub e2ee: E2eeUiState,
    pub zcloud: ZCloudUiState,
    pub active_api_type: u32,
}

impl AppState {
    pub fn new(theme: ThemeMode) -> Self {
        let settings = AppSettings {
            theme,
            ..Default::default()
        };
        Self::from_settings(settings)
    }

    pub fn from_settings(settings: AppSettings) -> Self {
        let login_proxy_input = settings.proxy_url.clone();
        Self {
            theme: settings.theme,
            settings,
            auth_phase: AuthPhase::Initializing,
            qr_texture: None,
            password_login: PasswordLoginState::default(),
            login_proxy_open: false,
            login_proxy_input,
            self_uid: String::new(),
            self_user: None,
            send2me_id: String::new(),
            ws_status: WsConnectionStatus::Connecting,
            nav_tab: NavTab::Messages,
            conv_filter: ConvFilter::Priority,
            conv_search: String::new(),
            selected_label_filter: None,
            labels: Vec::new(),
            contacts_tab: ContactsSubTab::Friends,
            contacts_search: String::new(),
            conversations: Vec::new(),
            conversations_rev: 0,
            selected_thread: None,
            messages_by_thread: HashMap::new(),
            thread_msg_revs: HashMap::new(),
            background_messages_evicted: false,
            thread_awaiting_reload: HashSet::new(),
            thread_has_more: HashMap::new(),
            thread_pending_unreads: HashMap::new(),
            loading_history_thread: None,
            scroll_to_bottom_pending: false,
            scroll_to_bottom_threads: HashSet::new(),
            users: HashMap::new(),
            groups: HashMap::new(),
            online_uids: HashSet::new(),
            friend_online_uids_from_poll: HashSet::new(),
            contacts_online_only: false,
            last_online_by_uid: HashMap::new(),
            thread_member_receipts: HashMap::new(),
            typing_by_thread: HashMap::new(),
            pinned_topics_by_thread: HashMap::new(),
            media_store_by_thread: HashMap::new(),
            poll_details: HashMap::new(),
            group_links: HashMap::new(),
            incoming_requests: Vec::new(),
            sent_requests: Vec::new(),
            drafts: HashMap::new(),
            mention_selected_idx: 0,
            next_attachment_id: 1,
            last_typing_sent_ms: 0,
            emoji_picker_open: false,
            in_chat_search_open: false,
            in_chat_search_query: String::new(),
            in_chat_search_results: Vec::new(),
            global_search_messages: Vec::new(),
            global_search_query: String::new(),
            highlight_msg_id: None,
            scroll_to_msg_id: None,
            right_drawer_open: false,
            right_drawer_tab: RightDrawerMediaTab::default(),
            drawer_members_expanded: true,
            drawer_media_expanded: true,
            reaction_popover_msg_id: None,
            sticker_picker: StickerPickerState::default(),
            sticker_details_cache: HashMap::new(),
            requested_sticker_ids: HashSet::new(),
            recent_stickers: Vec::new(),
            recent_emojis: Vec::new(),
            audio_snapshot: AudioPlaybackSnapshot::default(),
            cache_size_bytes: 0,
            modal: ModalKind::None,
            toast: None,
            textures: HashMap::new(),
            animated_images: HashMap::new(),
            anim_start_ms: chrono::Utc::now().timestamp_millis(),
            texture_lru: VecDeque::new(),
            ui_frame_seq: 0,
            texture_access_tick: 0,
            texture_last_used: HashMap::new(),
            pending_image_requests: HashSet::new(),
            failed_image_timestamps: HashMap::new(),
            expired_image_keys: HashSet::new(),
            cloud_media_filter: CloudMediaFilter::All,
            cloud_search: String::new(),
            multi_select_mode: false,
            selected_msg_ids: HashSet::new(),
            composer_tab: ComposerTab::Emoji,
            show_format_bar: false,
            empty_groups_expanded: false,
            gif_trending: Vec::new(),
            gif_search_results: Vec::new(),
            gif_search_query: String::new(),
            gif_loading: false,
            suggested_stickers: Vec::new(),
            suggested_gifs: Vec::new(),
            last_suggest_keyword: String::new(),
            friend_suggestions: Vec::new(),
            quick_messages: Vec::new(),
            board_items_by_thread: HashMap::new(),
            reminders_by_thread: HashMap::new(),
            todos: Vec::new(),
            todo_filter: TodoFilterTab::AssignedToMe,
            todos_loading: false,
            common_groups_by_uid: HashMap::new(),
            blocked_users: Vec::new(),
            group_invitations: Vec::new(),
            hidden_pin_md5: None,
            hidden_unlocked_until_ms: 0,
            voice_waveforms: HashMap::new(),
            active_voice_recording: None,
            screenshot_crop: None,
            media_store_has_more: HashMap::new(),
            poll_failed_ids: HashMap::new(),
            failed_send_ids: HashSet::new(),
            drop_target_thread: None,
            thread_unread_anchor: HashMap::new(),
            thread_viewing_history: HashSet::new(),
            failed_sticker_ids: HashMap::new(),
            animated_image_lru: HashMap::new(),
            animated_image_last_frame: HashMap::new(),
            animated_image_tick: 0,
            account_settings: AccountSettings::default(),
            account_settings_loaded: false,
            drawer_open_board_requested: false,
            mini_player_collapsed: false,
            active_voice_sender_label: String::new(),
            pending_hide_after_pin: None,
            contacts_label_filter: None,
            in_chat_search_loading: false,
            in_chat_search_sender_filter: None,
            transfer_progress: HashMap::new(),
            user_qr_codes: HashMap::new(),
            reminder_responses: HashMap::new(),
            starred_messages: Vec::new(),
            friend_requests_loading: false,
            global_search_files: Vec::new(),
            global_search_links: Vec::new(),
            recent_searches: Vec::new(),
            global_search_phone_result: None,
            media_sender_filter: None,
            media_search_query: String::new(),
            user_online_status: HashMap::new(),
            personal_sticker_cates: Vec::new(),
            personal_sticker_version: 0,
            previous_messages_thread: None,
            voice_items_by_thread: HashMap::new(),
            scroll_to_selected_conv: false,
            pending_scroll_selected_conv: None,
            video_player: None,
            popout_threads: Vec::new(),
            board_versions: HashMap::new(),
            block_sharing_threads: HashSet::new(),
            close_friend_uids: HashSet::new(),
            translated_messages: HashMap::new(),
            voice_transcripts: HashMap::new(),
            scanned_url_safety: HashMap::new(),
            media_renewing_ids: HashSet::new(),
            gif_recents: Vec::new(),
            gif_favorites: Vec::new(),
            gif_has_more: false,
            gif_next_offset: 0,
            favorite_stickers: Vec::new(),
            recommended_stickers_json: None,
            avatar_history: Vec::new(),
            avatar_history_next_id: None,
            avatar_history_has_more: false,
            linked_devices: None,
            auto_replies: Vec::new(),
            blocked_users_has_more: false,
            blocked_users_page: 1,
            blocked_group_members_has_more: HashMap::new(),
            group_invitations_has_more: false,
            cloud_custom_tags: Vec::new(),
            cloud_message_tags: HashMap::new(),
            media_store_tags: HashMap::new(),
            todo_has_more: false,
            todo_scroll_id: String::new(),
            todo_comments: HashMap::new(),
            cache_category_stats: CacheCategoryStats::default(),
            incoming_call: None,
            audio_input_devices: Vec::new(),
            parsed_attachment_cache: HashMap::new(),
            conv_label_ids_cache: HashMap::new(),
            color_emoji_textures: HashMap::new(),
            color_emoji_lru: VecDeque::new(),
            failed_color_emoji_keys: HashSet::new(),
            zalo_emoji_atlas: None,
            zalo_emoji_atlas_requested: false,
            cached_media_dirs: None,
            cached_media_file_paths: HashMap::new(),
            app_lock: AppLockState::default(),
            account_switch: AccountSwitchState::default(),
            custom_stickers: Vec::new(),
            client_update_info: None,
            update_banner_dismissed: false,
            pdf_preview_texture: None,
            webcam_preview_texture: None,
            doc_preview_meta: DocumentPreviewMeta::default(),
            doc_preview_gen: 0,
            catalog_mgr: CatalogManagerState::default(),
            broadcast_composer: BroadcastComposerState::default(),
            scheduled_msgs: ScheduledMessagesState::default(),
            calendar_state: CalendarViewState::default(),
            webcam_state: WebcamModalState::default(),
            spell_check: SpellCheckState::default(),
            translate_settings_by_thread: HashMap::new(),
            community_quota: None,
            account_has_password: None,
            account_tfa_enabled: None,
            sticker_store_search: String::new(),
            transfer_items: BTreeMap::new(),
            text_file_editor: None,
            bank_transfer: BankTransferState::default(),
            my_documents: MyDocumentsState::default(),
            message_info: None,
            ocr_state: OcrResultState::default(),
            excel_paste_prompt: None,
            active_message_effect: None,
            pending_image_editor: None,
            doc_preview_state: DocumentPreviewState::default(),
            auto_reply_editor: AutoReplyEditorState::default(),
            quick_message_editor: QuickMessageEditorState::default(),
            emoji_statuses: HashMap::new(),
            emoji_status_configs: HashMap::new(),
            incoming_friend_requests: Vec::new(),
            friend_suggestion_greeting: "Xin chào, kết bạn với mình nhé!".to_string(),
            windows_recent_files: Vec::new(),
            emoji_picker_reaction_target: None,
            emoji_reaction_picker_open: false,
            active_picker_viewport: None,
            popout_always_on_top: HashSet::new(),
            search_date_filter: SearchDateFilter::All,
            search_type_filter: SearchTypeFilter::All,
            audio_output_devices: Vec::new(),
            thread_scroll_offsets: HashMap::new(),
            thread_pinned_to_bottom: HashSet::new(),
            thread_has_newer_window: HashSet::new(),
            conv_list_banner: None,
            selected_label_ids: Vec::new(),
            storage_breakdown: Vec::new(),
            storage_breakdown_loading: false,
            offline_queue_count: 0,
            giphy_categories: Vec::new(),
            sticker_suggest_keywords: Vec::new(),
            inline_link_previews: HashMap::new(),
            inline_link_preview_requested: HashSet::new(),
            pending_drag_out: None,
            pending_composer_paste_thread: None,
            thread_suppress_append_scroll: HashSet::new(),
            important_messages: Vec::new(),
            important_messages_loading: false,
            important_messages_has_more: false,
            important_messages_last_id: None,
            community_quota_by_group: HashMap::new(),
            ai_compose_translation_suggestion: None,
            mic_test_active: false,
            mic_test_level: 0.0,
            mic_test_loopback: false,
            qr_webcam_scanning: false,
            qr_scan_busy: false,
            lightbox_qr_cache: HashMap::new(),
            contact_tab_last_read_ts: 0,
            mobile_sync: MobileSyncProgress::default(),
            profile_loading_uids: HashSet::new(),
            profile_extra_by_uid: HashMap::new(),
            full_avatar_by_uid: HashMap::new(),
            biz_profile_by_uid: HashMap::new(),
            profile_fetched_uids: HashSet::new(),
            profile_fetch_errors: HashMap::new(),
            common_groups_loaded_uids: HashSet::new(),
            common_groups_loading_uids: HashSet::new(),
            friend_req_status_by_uid: HashMap::new(),
            profile_rank_by_uid: HashMap::new(),
            avatar_history_loading: false,
            avatar_history_error: None,
            avatar_history_busy: false,
            avatar_history_upload_path: None,
            profile_action_busy_uids: HashSet::new(),
            profile_return_stack: Vec::new(),
            catalog_inspected_product_id: None,
            hotkey_recording_active: false,
            composer_autocomplete_open: false,
            popout_pinned_to_bottom: HashSet::new(),
            popout_search_open: HashSet::new(),
            composer_panel_height: 96.0,
            voip: VoipUiState::default(),
            e2ee: E2eeUiState::default(),
            zcloud: ZCloudUiState::default(),
            active_api_type: 0,
        }
    }

    pub fn is_web_session(&self) -> bool {
        self.active_api_type != 0 && self.active_api_type != zalo_proto::DESKTOP_WIN_API_TYPE
    }

    pub fn thread_map_key(thread_id: &str, thread_type: ThreadType) -> String {
        format!("{}:{}", thread_type.as_i32(), thread_id)
    }

    pub fn bump_conversations_rev(&mut self) {
        self.conversations_rev = self.conversations_rev.wrapping_add(1).max(1);
    }

    pub fn bump_thread_msg_rev(&mut self, thread_map_key: &str) {
        let entry = self
            .thread_msg_revs
            .entry(thread_map_key.to_string())
            .or_insert(0);
        *entry = entry.wrapping_add(1).max(1);
    }

    pub fn thread_msg_rev(&self, thread_map_key: &str) -> u64 {
        self.thread_msg_revs.get(thread_map_key).copied().unwrap_or(0)
    }

    pub fn total_unread(&self) -> i32 {
        self.conversations.iter().map(|c| c.unread_count.max(0)).sum()
    }

    pub fn unread_badge_count(&self) -> i32 {
        let now_ms = chrono::Utc::now().timestamp_millis();
        self.unread_badge_count_at(now_ms)
    }

    pub fn unread_badge_count_at(&self, now_ms: i64) -> i32 {
        let hidden_unlocked = self.is_hidden_unlocked(now_ms);
        self.conversations
            .iter()
            .filter(|c| {
                !c.is_muted
                    && (!self.settings.archived_chat_status || !c.is_archived)
                    && !(c.is_hidden && !hidden_unlocked)
            })
            .map(|c| c.unread_count.max(0))
            .sum()
    }

    pub fn current_messages(&self) -> &[DbMessage] {
        self.selected_thread
            .as_ref()
            .and_then(|k| {
                self.messages_by_thread
                    .get(&Self::thread_map_key(&k.thread_id, k.thread_type))
            })
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn current_conversation(&self) -> Option<&DbConversation> {
        let key = self.selected_thread.as_ref()?;
        self.conversations
            .iter()
            .find(|c| c.thread_id == key.thread_id && c.thread_type == key.db_type())
    }

    pub fn active_draft(&self) -> Option<&ThreadDraft> {
        let key = self.selected_thread.as_ref()?;
        self.drafts.get(key)
    }

    pub fn active_draft_mut(&mut self) -> Option<&mut ThreadDraft> {
        let key = self.selected_thread.clone()?;
        Some(self.drafts.entry(key).or_default())
    }

    pub fn draft_for(&self, key: &ThreadKey) -> Option<&ThreadDraft> {
        self.drafts.get(key)
    }

    pub fn has_draft(&self, key: &ThreadKey) -> bool {
        self.drafts.get(key).is_some_and(|d| !d.is_empty())
    }

    pub fn is_image_failed(&self, key: &str, now_ms: i64) -> bool {
        if self.expired_image_keys.contains(key) {
            return true;
        }
        self.failed_image_timestamps
            .get(key)
            .is_some_and(|&ts| now_ms.saturating_sub(ts) < IMAGE_RETRY_COOLDOWN_MS)
    }

    pub fn claim_image_request(&mut self, key: &str, now_ms: i64) -> bool {
        if self.textures.contains_key(key)
            || self.animated_images.contains_key(key)
            || self.pending_image_requests.contains(key)
            || self.is_image_failed(key, now_ms)
        {
            return false;
        }
        self.pending_image_requests.insert(key.to_string());
        true
    }

    pub fn advance_ui_frame(&mut self) {
        self.ui_frame_seq = self.ui_frame_seq.wrapping_add(1);
        if self.ui_frame_seq == 0 {
            self.ui_frame_seq = 1;
        }
    }

    pub fn touch_texture(&mut self, key: &str) {
        if !self.textures.contains_key(key) {
            return;
        }
        self.texture_access_tick = self.texture_access_tick.wrapping_add(1);
        let stamp = (self.ui_frame_seq, self.texture_access_tick);
        if let Some(entry) = self.texture_last_used.get_mut(key) {
            *entry = stamp;
        } else {
            self.texture_last_used.insert(key.to_string(), stamp);
        }
    }

    pub fn get_texture_touch(&mut self, key: &str) -> Option<TextureHandle> {
        let handle = self.textures.get(key)?.clone();
        self.touch_texture(key);
        Some(handle)
    }

    pub fn touch_animated_image(&mut self, key: &str) {
        if self.animated_images.contains_key(key) {
            self.animated_image_tick = self.animated_image_tick.wrapping_add(1);
            let tick = self.animated_image_tick;
            if let Some(entry) = self.animated_image_lru.get_mut(key) {
                *entry = tick;
            } else {
                self.animated_image_lru.insert(key.to_string(), tick);
            }
            if let Some(entry) = self.animated_image_last_frame.get_mut(key) {
                *entry = self.ui_frame_seq;
            } else {
                self.animated_image_last_frame
                    .insert(key.to_string(), self.ui_frame_seq);
            }
            self.touch_texture(key);
        }
    }

    pub fn remove_texture_entry(&mut self, key: &str) {
        self.textures.remove(key);
        self.texture_lru.retain(|k| k != key);
        self.texture_last_used.remove(key);
    }

    pub fn insert_texture(&mut self, key: String, handle: TextureHandle) {
        self.remove_texture_entry(&key);

        let new_bytes = texture_estimated_rgba_bytes(&handle);
        let mut total_bytes = self
            .textures
            .values()
            .fold(0usize, |acc, tex| acc.saturating_add(texture_estimated_rgba_bytes(tex)));

        while self.textures.len() >= MAX_TEXTURE_CACHE_ENTRIES
            || (!self.textures.is_empty()
                && total_bytes.saturating_add(new_bytes) > MAX_TEXTURE_CACHE_BYTES)
        {
            let allow_emergency = !self.textures.is_empty()
                && (self.textures.len() >= MAX_TEXTURE_CACHE_EMERGENCY_ENTRIES
                    || total_bytes.saturating_add(new_bytes) > MAX_TEXTURE_CACHE_EMERGENCY_BYTES);
            let Some(evict_key) = select_frame_pinned_lru_victim(
                self.textures.keys(),
                self.ui_frame_seq,
                allow_emergency,
                |k| self.texture_last_used.get(k).copied().unwrap_or((0, 0)),
            ) else {
                break;
            };
            let evicted_bytes = self
                .textures
                .get(&evict_key)
                .map_or(0, texture_estimated_rgba_bytes);
            self.remove_texture_entry(&evict_key);
            total_bytes = total_bytes.saturating_sub(evicted_bytes);
        }

        self.texture_access_tick = self.texture_access_tick.wrapping_add(1);
        self.texture_last_used
            .insert(key.clone(), (self.ui_frame_seq, self.texture_access_tick));
        self.texture_lru.push_back(key.clone());
        self.textures.insert(key, handle);
    }

    pub fn evict_textures_with_prefix(&mut self, prefix: &str) {
        self.textures.retain(|k, _| !k.starts_with(prefix));
        self.texture_lru.retain(|k| !k.starts_with(prefix));
        self.texture_last_used.retain(|k, _| !k.starts_with(prefix));
    }

    pub fn remove_animated_image_entry(&mut self, key: &str) {
        self.animated_images.remove(key);
        self.animated_image_lru.remove(key);
        self.animated_image_last_frame.remove(key);
    }

    /// Reconciles `custom_stickers` with fresh persistence state, evicting stale
    /// custom-sticker textures and clearing error cooldowns so valid assets reload.
    pub fn reconcile_custom_stickers(&mut self, items: Vec<CustomStickerItem>) {
        let valid_keys: HashSet<String> = items
            .iter()
            .map(|it| format!("custom_sticker:{}", it.id))
            .collect();
        let (stale_tex_keys, stale_anim_keys, stale_pending_keys) = {
            let prev_paths: HashMap<String, &PathBuf> = self
                .custom_stickers
                .iter()
                .map(|it| (format!("custom_sticker:{}", it.id), &it.file_path))
                .collect();
            let new_paths: HashMap<String, &PathBuf> = items
                .iter()
                .map(|it| (format!("custom_sticker:{}", it.id), &it.file_path))
                .collect();
            let is_stale = |key: &str| {
                key.starts_with("custom_sticker:")
                    && (!valid_keys.contains(key)
                        || prev_paths
                            .get(key)
                            .is_some_and(|prev| new_paths.get(key) != Some(prev)))
            };
            let tex: Vec<String> = self.textures.keys().filter(|k| is_stale(k)).cloned().collect();
            let anim: Vec<String> = self
                .animated_images
                .keys()
                .filter(|k| is_stale(k))
                .cloned()
                .collect();
            let pend: HashSet<String> = self
                .pending_image_requests
                .iter()
                .filter(|k| is_stale(k))
                .cloned()
                .collect();
            (tex, anim, pend)
        };

        for key in stale_tex_keys {
            self.remove_texture_entry(&key);
        }
        for key in stale_anim_keys {
            self.remove_animated_image_entry(&key);
        }
        if !stale_pending_keys.is_empty() {
            self.pending_image_requests
                .retain(|k| !stale_pending_keys.contains(k));
        }
        self.failed_image_timestamps
            .retain(|k, _| !k.starts_with("custom_sticker:"));
        self.expired_image_keys
            .retain(|k| !k.starts_with("custom_sticker:"));
        self.custom_stickers = items;
    }

    pub fn insert_animated_image(&mut self, key: String, anim: AnimatedImageFrames) {
        self.animated_images.remove(&key);
        self.animated_image_lru.remove(&key);
        self.animated_image_last_frame.remove(&key);

        let new_bytes = animated_image_estimated_rgba_bytes(&anim);
        let mut total_bytes = self
            .animated_images
            .values()
            .fold(0usize, |acc, item| acc.saturating_add(animated_image_estimated_rgba_bytes(item)));

        while self.animated_images.len() >= MAX_ANIMATED_IMAGE_CACHE_ENTRIES
            || (!self.animated_images.is_empty()
                && total_bytes.saturating_add(new_bytes) > MAX_ANIMATED_IMAGE_CACHE_BYTES)
        {
            let allow_emergency = !self.animated_images.is_empty()
                && (self.animated_images.len() >= MAX_ANIMATED_IMAGE_CACHE_EMERGENCY_ENTRIES
                    || total_bytes.saturating_add(new_bytes)
                        > MAX_ANIMATED_IMAGE_CACHE_EMERGENCY_BYTES);
            let Some(evict_key) = select_frame_pinned_lru_victim(
                self.animated_images.keys(),
                self.ui_frame_seq,
                allow_emergency,
                |k| {
                    let frame = self.animated_image_last_frame.get(k).copied().unwrap_or(0);
                    let tick = self.animated_image_lru.get(k).copied().unwrap_or(0);
                    (frame, tick)
                },
            ) else {
                break;
            };
            if let Some(evicted) = self.animated_images.remove(&evict_key) {
                total_bytes = total_bytes.saturating_sub(animated_image_estimated_rgba_bytes(&evicted));
            }
            self.animated_image_lru.remove(&evict_key);
            self.animated_image_last_frame.remove(&evict_key);
            self.remove_texture_entry(&evict_key);
        }

        self.animated_image_tick = self.animated_image_tick.wrapping_add(1);
        let tick = self.animated_image_tick;
        self.animated_image_lru.insert(key.clone(), tick);
        self.animated_image_last_frame
            .insert(key.clone(), self.ui_frame_seq);
        self.animated_images.insert(key, anim);
    }

    pub fn request_scroll_to_bottom(&mut self, thread: &ThreadKey) {
        self.scroll_to_bottom_threads.insert(thread.clone());
        if self.selected_thread.as_ref() == Some(thread) {
            self.scroll_to_bottom_pending = true;
        }
    }

    pub fn take_scroll_to_bottom(&mut self, thread: &ThreadKey) -> bool {
        let per_thread = self.scroll_to_bottom_threads.remove(thread);
        let legacy = if self.selected_thread.as_ref() == Some(thread) {
            std::mem::take(&mut self.scroll_to_bottom_pending)
        } else {
            false
        };
        per_thread || legacy
    }

    pub fn clear_transient_chat_state(&mut self) {
        self.multi_select_mode = false;
        self.selected_msg_ids.clear();
        self.reaction_popover_msg_id = None;
        self.sticker_picker.open = false;
        self.emoji_picker_open = false;
        self.suggested_stickers.clear();
        self.suggested_gifs.clear();
        self.last_suggest_keyword.clear();
        self.in_chat_search_open = false;
        self.in_chat_search_loading = false;
        self.in_chat_search_sender_filter = None;
        self.pending_scroll_selected_conv = None;
    }

    pub fn request_scroll_to_selected_conv(&mut self, thread: &ThreadKey) {
        let ready = self.conversations.iter().any(|c| {
            c.thread_id == thread.thread_id
                && c.thread_type == thread.db_type()
                && (c.is_pinned || c.last_msg_ts > 0)
        });
        if ready {
            self.scroll_to_selected_conv = true;
            self.pending_scroll_selected_conv = None;
        } else {
            self.scroll_to_selected_conv = false;
            self.pending_scroll_selected_conv = Some(thread.clone());
        }
    }

    pub fn resolve_pending_scroll_selected_conv(&mut self) {
        let Some(pending) = self.pending_scroll_selected_conv.clone() else {
            return;
        };
        if self.selected_thread.as_ref() != Some(&pending) {
            self.pending_scroll_selected_conv = None;
            return;
        }
        let ready = self.conversations.iter().any(|c| {
            c.thread_id == pending.thread_id
                && c.thread_type == pending.db_type()
                && (c.is_pinned || c.last_msg_ts > 0)
        });
        if ready {
            self.pending_scroll_selected_conv = None;
            self.scroll_to_selected_conv = true;
        }
    }

    pub fn reset_transient_modal_state(&mut self) {
        self.pending_image_editor = None;
        self.doc_preview_state = DocumentPreviewState::default();
        self.pdf_preview_texture = None;
        self.text_file_editor = None;
        self.message_info = None;
        self.excel_paste_prompt = None;
        self.auto_reply_editor = AutoReplyEditorState::default();
        self.bank_transfer.editing_account_id = None;
        self.emoji_picker_reaction_target = None;
        self.emoji_reaction_picker_open = false;
    }

    pub fn user_display_label(&self, uid: &str, fallback: &str) -> String {
        if uid == self.self_uid {
            if let Some(me) = &self.self_user
                && !me.display_name.is_empty()
            {
                return me.display_name.clone();
            }
            return "Bạn".to_string();
        }
        if let Some(u) = self.users.get(uid) {
            if !u.alias.trim().is_empty() {
                return u.alias.clone();
            }
            if !u.display_name.is_empty() {
                return u.display_name.clone();
            }
            if !u.zalo_name.is_empty() {
                return u.zalo_name.clone();
            }
        }
        if !fallback.is_empty() {
            return fallback.to_string();
        }
        uid.to_string()
    }

    pub fn resolve_display_name(&self, uid: &str, fallback: &str) -> String {
        self.user_display_label(uid, fallback)
    }

    pub fn resolve_sender_real_name(&self, uid: &str, fallback: &str) -> String {
        if uid == self.self_uid {
            if let Some(me) = &self.self_user
                && !me.display_name.is_empty()
            {
                return me.display_name.clone();
            }
            return "Bạn".to_string();
        }
        if let Some(u) = self.users.get(uid) {
            if !u.display_name.is_empty() {
                return u.display_name.clone();
            }
            if !u.zalo_name.is_empty() {
                return u.zalo_name.clone();
            }
        }
        if !fallback.is_empty() {
            return fallback.to_string();
        }
        uid.to_string()
    }

    pub fn resolve_sender_name(&self, uid: &str, fallback: &str) -> String {
        self.user_display_label(uid, fallback)
    }

    pub fn is_hidden_unlocked(&self, now_ms: i64) -> bool {
        self.hidden_pin_md5.is_none() || self.hidden_unlocked_until_ms > now_ms
    }

    pub fn is_poll_failed_cooldown(&self, poll_id: i64, now_ms: i64) -> bool {
        self.poll_failed_ids
            .get(&poll_id)
            .is_some_and(|&ts| now_ms.saturating_sub(ts) < IMAGE_RETRY_COOLDOWN_MS)
    }

    pub fn sync_failed_send_ids_for_thread(&mut self, msgs: &[DbMessage]) {
        for m in msgs {
            let key = db_msg_key(m);
            if m.delivery_state == DELIVERY_FAILED {
                self.failed_send_ids.insert(key);
            } else {
                self.failed_send_ids.remove(&key);
            }
        }
    }

    pub fn resolve_avatar_url(&self, uid: &str) -> Option<&str> {
        if uid == self.self_uid {
            return self
                .self_user
                .as_ref()
                .map(|u| u.avatar.as_str())
                .filter(|s| !s.is_empty());
        }
        self.users
            .get(uid)
            .map(|u| u.avatar.as_str())
            .filter(|s| !s.is_empty())
    }

    pub fn push_profile_return(&mut self, modal: ModalKind) {
        if self.profile_return_stack.len() >= 8 {
            self.profile_return_stack.remove(0);
        }
        self.profile_return_stack.push(modal);
    }

    pub fn pop_profile_return(&mut self) -> Option<ModalKind> {
        self.profile_return_stack.pop()
    }

    pub fn clear_profile_return(&mut self) {
        self.profile_return_stack.clear();
    }

    /// Resolves the live or last-known presence status for `uid` at `now_ms`.
    pub fn resolve_user_presence(&self, uid: &str, now_ms: i64) -> UserPresenceStatus {
        if uid.is_empty() {
            return UserPresenceStatus::Unknown;
        }
        let user = self.users.get(uid);
        let on_pc = user.is_some_and(|u| u.is_active_pc);
        let on_web = user.is_some_and(|u| u.is_active_web);
        let user_mode = user.map(|u| u.user_mode).unwrap_or(USER_MODE_AVAILABLE);

        let status_ts = self
            .user_online_status
            .get(uid)
            .copied()
            .map(normalize_epoch_ms)
            .filter(|&ts| ts > 0);
        let last_online_entry = self.last_online_by_uid.get(uid).copied();
        let last_online_ts = last_online_entry
            .and_then(|(show, ts)| show.then(|| normalize_epoch_ms(ts)).filter(|&t| t > 0));
        let action_ts = user
            .map(|u| normalize_epoch_ms(u.last_action_time))
            .filter(|&ts| ts > 0);

        let explicit_hidden = matches!(last_online_entry, Some((false, ts)) if ts <= 0)
            || user_mode == USER_MODE_INVISIBLE;
        if explicit_hidden {
            return UserPresenceStatus::Hidden;
        }

        let is_online = self.online_uids.contains(uid)
            || status_ts.is_some_and(|ts| now_ms.saturating_sub(ts) <= ONLINE_STATUS_WINDOW_MS)
            || last_online_ts
                .is_some_and(|ts| now_ms.saturating_sub(ts) <= ONLINE_STATUS_WINDOW_MS)
            || action_ts.is_some_and(|ts| now_ms.saturating_sub(ts) <= ONLINE_STATUS_WINDOW_MS);
        if is_online {
            return UserPresenceStatus::Online {
                on_pc,
                on_web,
                user_mode,
            };
        }

        let best_ts = [
            last_online_entry.map(|(_, ts)| normalize_epoch_ms(ts)),
            status_ts,
            action_ts,
        ]
        .into_iter()
        .flatten()
        .filter(|&ts| ts > 0)
        .max();

        match best_ts {
            Some(ts) => UserPresenceStatus::LastActive(ts),
            None => UserPresenceStatus::Unknown,
        }
    }

    /// Returns `true` when `uid` resolves to an active online presence at `now_ms`.
    pub fn is_user_online(&self, uid: &str, now_ms: i64) -> bool {
        matches!(
            self.resolve_user_presence(uid, now_ms),
            UserPresenceStatus::Online { .. }
        )
    }

    /// Returns `(is_oa, is_verified)` based on `DbUser.account_type` and `oa_info_json`.
    pub fn user_is_oa(&self, uid: &str) -> (bool, bool) {
        let Some(u) = self.users.get(uid) else {
            return (false, false);
        };
        let mut is_oa = zalo_proto::is_oa_account_type(u.account_type);
        let mut is_verified = zalo_proto::is_oa_verified_type(u.account_type);
        if !u.oa_info_json.trim().is_empty()
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&u.oa_info_json)
            && !val.is_null()
            && val.as_object().is_none_or(|o| !o.is_empty())
        {
            is_oa = true;
            let has_truthy = |key: &str| {
                val.get(key)
                    .is_some_and(|v| v.as_bool().unwrap_or(false) || v.as_i64().is_some_and(|n| n != 0))
            };
            if has_truthy("isVerified")
                || has_truthy("verified")
                || has_truthy("is_verified")
                || val
                    .get("accountType")
                    .or_else(|| val.get("account_type"))
                    .and_then(|v| v.as_i64())
                    .is_some_and(|t| zalo_proto::is_oa_verified_type(t as i32))
            {
                is_verified = true;
            }
        }
        (is_oa, is_verified)
    }

    /// Returns `true` when `uid` has an active business package in `biz_pkg_json`.
    pub fn user_is_business(&self, uid: &str) -> bool {
        let Some(u) = self.users.get(uid) else {
            return false;
        };
        let raw = u.biz_pkg_json.trim();
        if raw.is_empty() {
            return false;
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else {
            return false;
        };
        let Some(obj) = val.as_object() else {
            return false;
        };
        let pkg_id_positive = obj
            .get("pkgId")
            .or_else(|| obj.get("pkg_id"))
            .and_then(|v| v.as_i64())
            .is_some_and(|id| id > 0);
        let has_label = obj
            .get("label")
            .or_else(|| obj.get("pkgName"))
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty());
        let has_truthy = |key: &str| {
            obj.get(key)
                .is_some_and(|v| v.as_bool().unwrap_or(false) || v.as_i64().is_some_and(|n| n != 0))
        };
        pkg_id_positive || has_label || has_truthy("isBiz") || has_truthy("active")
    }

    /// Returns `true` when `uid` is currently blocked locally.
    pub fn user_is_blocked(&self, uid: &str) -> bool {
        if uid.is_empty() {
            return false;
        }
        self.users.get(uid).is_some_and(|u| u.is_blocked)
            || self.blocked_users.iter().any(|b| b.uid == uid)
    }

    /// Returns `true` when `uid` represents a non-friend, non-OA, non-bot, non-blocked external user.
    pub fn user_is_stranger(&self, uid: &str, is_cloud: bool) -> bool {
        if is_cloud || uid.is_empty() || uid == self.self_uid || uid == self.send2me_id {
            return false;
        }
        if self.user_is_oa(uid).0 || self.user_is_blocked(uid) {
            return false;
        }
        if let Some(u) = self.users.get(uid) {
            if u.account_type >= 8 {
                return false;
            }
            !u.is_friend
        } else {
            self.users.values().any(|u| u.is_friend)
        }
    }

    /// Collects localized account and relationship status badges for `uid`.
    pub fn collect_user_status_badges(
        &self,
        uid: &str,
        is_cloud: bool,
        include_friend_badge: bool,
        lang: &str,
    ) -> Vec<UserStatusBadge> {
        if is_cloud || uid.is_empty() {
            return Vec::new();
        }
        let mut badges = Vec::new();
        let user = self.users.get(uid);

        if self.user_is_blocked(uid) {
            badges.push(UserStatusBadge {
                label: crate::i18n::tr(lang, "Đã chặn").to_string(),
                tone: StatusBadgeTone::Danger,
            });
        }
        if user.is_some_and(|u| u.account_status != 0) {
            badges.push(UserStatusBadge {
                label: crate::i18n::tr(lang, "Tài khoản bị khóa").to_string(),
                tone: StatusBadgeTone::Danger,
            });
        }

        let (is_oa, is_verified) = self.user_is_oa(uid);
        if is_verified {
            badges.push(UserStatusBadge {
                label: crate::i18n::tr(lang, "Đã xác thực").to_string(),
                tone: StatusBadgeTone::Accent,
            });
        } else if is_oa {
            badges.push(UserStatusBadge {
                label: crate::i18n::tr(lang, "Official Account").to_string(),
                tone: StatusBadgeTone::Accent,
            });
        }

        if self.user_is_business(uid) {
            badges.push(UserStatusBadge {
                label: crate::i18n::tr(lang, "Doanh nghiệp").to_string(),
                tone: StatusBadgeTone::Accent,
            });
        }

        if self.close_friend_uids.contains(uid) || user.is_some_and(|u| u.is_close_friend) {
            badges.push(UserStatusBadge {
                label: crate::i18n::tr(lang, "Bạn thân").to_string(),
                tone: StatusBadgeTone::Warning,
            });
        } else if include_friend_badge && user.is_some_and(|u| u.is_friend) {
            badges.push(UserStatusBadge {
                label: crate::i18n::tr(lang, "Bạn bè").to_string(),
                tone: StatusBadgeTone::Success,
            });
        } else if self.user_is_stranger(uid, is_cloud) {
            badges.push(UserStatusBadge {
                label: crate::i18n::tr(lang, "Người lạ").to_string(),
                tone: StatusBadgeTone::Muted,
            });
        }

        badges
    }

    pub fn reaction_reactor_names(&self, msg: &DbMessage, display_emoji: &str) -> Vec<String> {
        let mut names = Vec::new();
        let mut seen = HashSet::new();
        for reaction in &msg.reactions {
            if reaction_display_emoji(&reaction.icon) != display_emoji {
                continue;
            }
            if seen.insert(reaction.uid.clone()) {
                let label = if reaction.uid == self.self_uid {
                    "Bạn".to_string()
                } else {
                    self.resolve_sender_name(&reaction.uid, &reaction.uid)
                };
                names.push(label);
            }
        }
        names
    }

    pub fn group_member_tiles(&self, group_id: &str) -> Vec<(Option<TextureHandle>, String)> {
        let Some(grp) = self.groups.get(group_id) else {
            return Vec::new();
        };

        let mut seen = HashSet::new();
        let mut ordered_uids = Vec::with_capacity(4);
        for member in &grp.members {
            if !member.uid.is_empty() && seen.insert(member.uid.as_str()) {
                ordered_uids.push(member.uid.clone());
                if ordered_uids.len() >= 4 {
                    break;
                }
            }
        }
        if ordered_uids.len() < 4 {
            for uid in &grp.member_ids {
                if !uid.is_empty() && seen.insert(uid.as_str()) {
                    ordered_uids.push(uid.clone());
                    if ordered_uids.len() >= 4 {
                        break;
                    }
                }
            }
        }

        let mut tiles = Vec::with_capacity(4);
        for uid in ordered_uids {
            let member = grp.members.iter().find(|m| m.uid == uid);
            let name = member
                .map(|m| m.display_name.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| self.resolve_sender_name(&uid, &uid));
            let avatar_url = member
                .map(|m| m.avatar.as_str())
                .filter(|s| !s.is_empty())
                .or_else(|| self.resolve_avatar_url(&uid))
                .unwrap_or("");
            let tex = if avatar_url.is_empty() {
                None
            } else {
                self.textures.get(&format!("avt:{avatar_url}")).cloned()
            };
            tiles.push((tex, extract_initials(&name)));
        }
        tiles
    }

    pub fn is_thread_share_blocked(&self, thread: &ThreadKey) -> bool {
        self.block_sharing_threads.contains(thread)
    }

    pub fn is_thread_hidden_locked(&self, thread: &ThreadKey, now_ms: i64) -> bool {
        !self.is_hidden_unlocked(now_ms)
            && self.conversations.iter().any(|c| {
                c.is_hidden
                    && c.thread_id == thread.thread_id
                    && c.thread_type == thread.db_type()
            })
    }

    pub fn resolve_sticker_detail(&self, sticker_id: i64) -> Option<&StickerDetail> {
        if sticker_id <= 0 {
            return None;
        }
        let has_url = |s: &&StickerDetail| !best_sticker_detail_url(s).is_empty();
        self.sticker_details_cache
            .get(&sticker_id)
            .filter(has_url)
            .or_else(|| {
                self.recent_stickers
                    .iter()
                    .find(|s| s.id == sticker_id && !best_sticker_detail_url(s).is_empty())
            })
            .or_else(|| {
                self.sticker_picker
                    .category_stickers
                    .iter()
                    .find(|s| s.id == sticker_id && !best_sticker_detail_url(s).is_empty())
            })
            .or_else(|| {
                self.sticker_picker
                    .search_results
                    .iter()
                    .find(|s| s.id == sticker_id && !best_sticker_detail_url(s).is_empty())
            })
            .or_else(|| self.sticker_details_cache.get(&sticker_id))
            .or_else(|| self.recent_stickers.iter().find(|s| s.id == sticker_id))
            .or_else(|| {
                self.sticker_picker
                    .category_stickers
                    .iter()
                    .find(|s| s.id == sticker_id)
            })
            .or_else(|| {
                self.sticker_picker
                    .search_results
                    .iter()
                    .find(|s| s.id == sticker_id)
            })
    }

    pub fn record_recent_sticker(&mut self, st: &StickerDetail) {
        if st.id <= 0 {
            return;
        }
        self.sticker_details_cache.insert(st.id, st.clone());
        self.recent_stickers.retain(|item| item.id != st.id);
        self.recent_stickers.insert(0, st.clone());
        self.recent_stickers.truncate(24);
    }

    pub fn record_recent_emoji(&mut self, emoji: &str) {
        let trimmed = emoji.trim();
        if trimmed.is_empty() {
            return;
        }
        self.recent_emojis.retain(|item| item != trimmed);
        self.recent_emojis.insert(0, trimmed.to_string());
        self.recent_emojis.truncate(24);
    }

    pub fn conversation_label_ids(conv: &DbConversation) -> Vec<String> {
        serde_json::from_str::<Vec<String>>(&conv.labels_json).unwrap_or_default()
    }

    pub fn cached_conv_label_ids(&mut self, conv: &DbConversation) -> &[String] {
        let ttype = ThreadKey::from_db(&conv.thread_id, conv.thread_type).thread_type;
        let key = Self::thread_map_key(&conv.thread_id, ttype);
        let needs_rebuild = match self.conv_label_ids_cache.get(&key) {
            Some((raw, _)) => raw != &conv.labels_json,
            None => true,
        };
        if needs_rebuild {
            let parsed = Self::conversation_label_ids(conv);
            self.conv_label_ids_cache
                .insert(key.clone(), (conv.labels_json.clone(), parsed));
        }
        &self
            .conv_label_ids_cache
            .get(&key)
            .expect("inserted conv label cache")
            .1
    }

    pub fn cached_parsed_attachment(&mut self, msg: &DbMessage) -> Arc<ParsedMessageAttachment> {
        let mut hasher = DefaultHasher::new();
        msg.msg_type.hash(&mut hasher);
        msg.content_text.hash(&mut hasher);
        msg.content_json.hash(&mut hasher);
        msg.extra_json.hash(&mut hasher);
        msg.is_recalled.hash(&mut hasher);
        msg.is_deleted.hash(&mut hasher);
        let key = (msg.id, db_msg_key(msg), hasher.finish() as usize);
        if let Some(cached) = self.parsed_attachment_cache.get(&key) {
            return Arc::clone(cached);
        }
        if self.parsed_attachment_cache.len() >= MAX_PARSED_ATTACHMENT_CACHE {
            self.parsed_attachment_cache.clear();
        }
        let parsed = Arc::new(parse_message_attachment(msg));
        self.parsed_attachment_cache
            .insert(key, Arc::clone(&parsed));
        parsed
    }

    pub fn invalidate_thread_attachment_cache(&mut self, _thread_id: &str) {
        self.parsed_attachment_cache.clear();
    }

    pub fn ensure_color_emoji_texture(
        &mut self,
        ctx: &egui::Context,
        emoji: &str,
        px: u32,
    ) -> Option<&TextureHandle> {
        let trimmed = emoji.trim();
        if trimmed.is_empty() {
            return None;
        }
        let clean_px = px.clamp(12, 96);
        let key = (trimmed.to_string(), clean_px);
        if self.failed_color_emoji_keys.contains(&key) {
            return None;
        }
        if !self.color_emoji_textures.contains_key(&key) {
            let Some((w, h, rgba)) =
                crate::platform::media_win::rasterize_color_emoji_rgba(trimmed, clean_px)
            else {
                if self.failed_color_emoji_keys.len() >= 512 {
                    self.failed_color_emoji_keys.clear();
                }
                self.failed_color_emoji_keys.insert(key);
                return None;
            };
            let img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
            let tex = ctx.load_texture(
                format!("emoji:{trimmed}:{clean_px}"),
                img,
                egui::TextureOptions::LINEAR,
            );
            while self.color_emoji_lru.len() >= MAX_EMOJI_TEXTURE_ENTRIES {
                if let Some(evicted) = self.color_emoji_lru.pop_front() {
                    self.color_emoji_textures.remove(&evicted);
                } else {
                    break;
                }
            }
            self.color_emoji_textures.insert(key.clone(), tex);
            self.color_emoji_lru.push_back(key.clone());
        } else {
            self.color_emoji_lru.retain(|item| item != &key);
            self.color_emoji_lru.push_back(key.clone());
        }
        self.color_emoji_textures.get(&key)
    }

    pub fn resolve_cached_media_path(&mut self, url: &str) -> Option<PathBuf> {
        let clean = url.trim();
        if clean.is_empty() {
            return None;
        }
        let clean_uid = self.self_uid.trim();
        if self
            .cached_media_dirs
            .as_ref()
            .is_none_or(|(cached_uid, _, _)| cached_uid != clean_uid)
        {
            self.cached_media_file_paths.clear();
            let account_dir = (!clean_uid.is_empty())
                .then(|| zalo_store::peek_account_media_cache_dir(clean_uid))
                .flatten();
            let shared_dir = zalo_store::peek_media_cache_dir();
            self.cached_media_dirs = Some((clean_uid.to_string(), account_dir, shared_dir));
        }
        if let Some(cached) = self.cached_media_file_paths.get(clean) {
            return cached.clone();
        }
        let cache_key = zalo_store::url_cache_key(clean);
        let resolved = self
            .cached_media_dirs
            .as_ref()
            .and_then(|(_, account_dir, shared_dir)| {
                account_dir
                    .as_ref()
                    .map(|d| d.join(&cache_key))
                    .filter(|p| p.is_file())
                    .or_else(|| {
                        shared_dir
                            .as_ref()
                            .map(|d| d.join(&cache_key))
                            .filter(|p| p.is_file())
                    })
            });
        if self.cached_media_file_paths.len() >= 1024 {
            self.cached_media_file_paths.clear();
        }
        self.cached_media_file_paths
            .insert(clean.to_string(), resolved.clone());
        resolved
    }

    pub fn invalidate_cached_media_path(&mut self, url_or_all: Option<&str>) {
        match url_or_all {
            Some(u) => {
                let c = u.trim();
                if !c.is_empty() {
                    self.cached_media_file_paths.remove(c);
                }
            }
            None => {
                self.cached_media_file_paths.clear();
            }
        }
    }

    pub fn invalidate_negative_cached_media_paths(&mut self) {
        self.cached_media_file_paths.retain(|_, v| v.is_some());
    }

    pub fn open_popout_thread(&mut self, thread: ThreadKey) {
        if !self.popout_threads.contains(&thread) {
            self.popout_threads.push(thread);
        }
    }

    pub fn close_popout_thread(&mut self, thread: &ThreadKey) {
        self.popout_threads.retain(|t| t != thread);
    }

    pub fn show_toast(&mut self, text: impl Into<String>, is_error: bool) {
        self.toast = Some(ToastNotice {
            text: text.into(),
            is_error,
            expires_at_ms: chrono::Utc::now().timestamp_millis() + 4_000,
        });
    }

    pub fn add_pending_file(&mut self, path: PathBuf) {
        let Some(thread) = self.selected_thread.clone() else {
            return;
        };
        self.add_pending_files_for_thread(&thread, vec![path]);
    }

    pub fn add_pending_files_for_thread(&mut self, thread: &ThreadKey, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let mut pending = Vec::with_capacity(paths.len());
        let mut skipped_missing = false;
        for path in paths {
            let is_dir = path.is_dir();
            let is_file = path.is_file();
            if !is_file && !is_dir {
                skipped_missing = true;
                continue;
            }
            let filename = path
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(if is_dir { "ThuMuc" } else { "file" })
                .to_string();
            let size_bytes = if is_dir {
                0
            } else {
                std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0)
            };
            let is_image = !is_dir && is_image_filename(&filename);
            let is_hd = self.settings.send_photo_hd;
            let id = self.next_attachment_id;
            self.next_attachment_id += 1;
            pending.push(PendingAttachment {
                id,
                filename,
                path: Some(path),
                bytes: None,
                size_bytes,
                is_image,
                is_folder: is_dir,
                is_hd,
                rotation_quarter_turns: 0,
                edited_bytes: None,
                edit_annotations: Vec::new(),
                edit_crop: None,
            });
        }
        if pending.is_empty() {
            if skipped_missing {
                self.show_toast("Không tìm thấy tệp hoặc thư mục hợp lệ.", true);
            }
            return;
        }
        self.drafts
            .entry(thread.clone())
            .or_default()
            .attachments
            .extend(pending);
    }

    pub fn add_pending_bytes(&mut self, filename: String, bytes: Vec<u8>) {
        let Some(thread) = self.selected_thread.clone() else {
            return;
        };
        self.add_pending_bytes_for_thread(&thread, filename, bytes);
    }

    pub fn add_pending_bytes_for_thread(
        &mut self,
        thread: &ThreadKey,
        filename: String,
        bytes: Vec<u8>,
    ) {
        let size_bytes = bytes.len() as u64;
        let is_image = is_image_filename(&filename);
        let is_hd = self.settings.send_photo_hd;
        let id = self.next_attachment_id;
        self.next_attachment_id += 1;
        let draft = self.drafts.entry(thread.clone()).or_default();
        draft.attachments.push(PendingAttachment {
            id,
            filename,
            path: None,
            bytes: Some(bytes),
            size_bytes,
            is_image,
            is_folder: false,
            is_hd,
            rotation_quarter_turns: 0,
            edited_bytes: None,
            edit_annotations: Vec::new(),
            edit_crop: None,
        });
    }

    pub fn prune_expired(&mut self, now_ms: i64) {
        if let Some(t) = &self.toast
            && now_ms >= t.expires_at_ms
        {
            self.toast = None;
        }
        if let Some((_, expires_at_ms)) = &self.highlight_msg_id
            && now_ms >= *expires_at_ms
        {
            self.highlight_msg_id = None;
        }
        for map in self.typing_by_thread.values_mut() {
            map.retain(|_, v| v.expires_at_ms > now_ms);
        }
        self.typing_by_thread.retain(|_, v| !v.is_empty());
        self.failed_image_timestamps
            .retain(|_, ts| now_ms.saturating_sub(*ts) < IMAGE_RETRY_COOLDOWN_MS * 2);
    }

    pub fn reset_for_logout(&mut self) {
        self.self_uid.clear();
        self.self_user = None;
        self.send2me_id.clear();
        self.conversations.clear();
        self.selected_thread = None;
        self.messages_by_thread.clear();
        self.background_messages_evicted = false;
        self.thread_awaiting_reload.clear();
        self.thread_has_more.clear();
        self.thread_pending_unreads.clear();
        self.loading_history_thread = None;
        self.scroll_to_bottom_pending = false;
        self.scroll_to_bottom_threads.clear();
        self.active_picker_viewport = None;
        self.labels.clear();
        self.selected_label_filter = None;
        self.users.clear();
        self.groups.clear();
        self.online_uids.clear();
        self.friend_online_uids_from_poll.clear();
        self.contacts_online_only = false;
        self.last_online_by_uid.clear();
        self.thread_member_receipts.clear();
        self.typing_by_thread.clear();
        self.pinned_topics_by_thread.clear();
        self.media_store_by_thread.clear();
        self.poll_details.clear();
        self.group_links.clear();
        self.incoming_requests.clear();
        self.sent_requests.clear();
        self.drafts.clear();
        self.mention_selected_idx = 0;
        self.next_attachment_id = 1;
        self.last_typing_sent_ms = 0;
        self.emoji_picker_open = false;
        self.in_chat_search_open = false;
        self.in_chat_search_query.clear();
        self.in_chat_search_results.clear();
        self.global_search_messages.clear();
        self.global_search_query.clear();
        self.highlight_msg_id = None;
        self.scroll_to_msg_id = None;
        self.right_drawer_open = false;
        self.right_drawer_tab = RightDrawerMediaTab::default();
        self.drawer_members_expanded = true;
        self.drawer_media_expanded = true;
        self.reaction_popover_msg_id = None;
        self.sticker_picker = StickerPickerState::default();
        self.sticker_details_cache.clear();
        self.requested_sticker_ids.clear();
        self.recent_stickers.clear();
        self.audio_snapshot = AudioPlaybackSnapshot::default();
        self.animated_images.clear();
        self.animated_images.shrink_to_fit();
        self.pending_image_requests.clear();
        self.pending_image_requests.shrink_to_fit();
        self.failed_image_timestamps.clear();
        self.failed_image_timestamps.shrink_to_fit();
        self.expired_image_keys.clear();
        self.expired_image_keys.shrink_to_fit();
        self.cloud_media_filter = CloudMediaFilter::All;
        self.cloud_search.clear();
        self.multi_select_mode = false;
        self.selected_msg_ids.clear();
        self.composer_tab = ComposerTab::Emoji;
        self.show_format_bar = false;
        self.empty_groups_expanded = false;
        self.gif_trending.clear();
        self.gif_search_results.clear();
        self.gif_search_query.clear();
        self.gif_loading = false;
        self.suggested_stickers.clear();
        self.suggested_gifs.clear();
        self.last_suggest_keyword.clear();
        self.friend_suggestions.clear();
        self.quick_messages.clear();
        self.board_items_by_thread.clear();
        self.reminders_by_thread.clear();
        self.todos.clear();
        self.todo_filter = TodoFilterTab::AssignedToMe;
        self.todos_loading = false;
        self.common_groups_by_uid.clear();
        self.blocked_users.clear();
        self.group_invitations.clear();
        self.hidden_pin_md5 = None;
        self.hidden_unlocked_until_ms = 0;
        self.voice_waveforms.clear();
        self.active_voice_recording = None;
        self.screenshot_crop = None;
        self.media_store_has_more.clear();
        self.poll_failed_ids.clear();
        self.failed_send_ids.clear();
        self.drop_target_thread = None;
        self.thread_unread_anchor.clear();
        self.thread_viewing_history.clear();
        self.failed_sticker_ids.clear();
        self.animated_image_lru.clear();
        self.animated_image_lru.shrink_to_fit();
        self.animated_image_last_frame.clear();
        self.animated_image_last_frame.shrink_to_fit();
        self.animated_image_tick = 0;
        self.account_settings = AccountSettings::default();
        self.account_settings_loaded = false;
        self.drawer_open_board_requested = false;
        self.mini_player_collapsed = false;
        self.active_voice_sender_label.clear();
        self.pending_hide_after_pin = None;
        self.contacts_label_filter = None;
        self.in_chat_search_loading = false;
        self.in_chat_search_sender_filter = None;
        self.transfer_progress.clear();
        self.user_qr_codes.clear();
        self.reminder_responses.clear();
        self.starred_messages.clear();
        self.friend_requests_loading = false;
        self.global_search_files.clear();
        self.global_search_links.clear();
        self.recent_searches.clear();
        self.global_search_phone_result = None;
        self.media_sender_filter = None;
        self.media_search_query.clear();
        self.user_online_status.clear();
        self.personal_sticker_cates.clear();
        self.personal_sticker_version = 0;
        self.previous_messages_thread = None;
        self.voice_items_by_thread.clear();
        self.scroll_to_selected_conv = false;
        self.pending_scroll_selected_conv = None;
        self.conv_filter = ConvFilter::Priority;
        self.recent_emojis.clear();
        self.video_player = None;
        self.popout_threads.clear();
        self.qr_texture = None;
        self.nav_tab = NavTab::Messages;
        self.contacts_tab = ContactsSubTab::Friends;
        self.password_login.method = LoginMethod::Qr;
        self.password_login.phone.clear();
        self.password_login.clear_sensitive();
        self.login_proxy_open = false;
        self.toast = None;
        self.account_switch.active_uid = None;
        self.board_versions.clear();
        self.block_sharing_threads.clear();
        self.close_friend_uids.clear();
        self.translated_messages.clear();
        self.voice_transcripts.clear();
        self.scanned_url_safety.clear();
        self.media_renewing_ids.clear();
        self.gif_recents.clear();
        self.gif_favorites.clear();
        self.gif_has_more = false;
        self.gif_next_offset = 0;
        self.favorite_stickers.clear();
        self.recommended_stickers_json = None;
        self.avatar_history.clear();
        self.avatar_history_next_id = None;
        self.avatar_history_has_more = false;
        self.linked_devices = None;
        self.auto_replies.clear();
        self.blocked_users_has_more = false;
        self.blocked_users_page = 1;
        self.blocked_group_members_has_more.clear();
        self.group_invitations_has_more = false;
        self.cloud_custom_tags.clear();
        self.cloud_message_tags.clear();
        self.media_store_tags.clear();
        self.todo_has_more = false;
        self.todo_scroll_id.clear();
        self.todo_comments.clear();
        self.incoming_call = None;
        self.parsed_attachment_cache.clear();
        self.conv_label_ids_cache.clear();
        self.pdf_preview_texture = None;
        self.webcam_preview_texture = None;
        self.doc_preview_meta = DocumentPreviewMeta::default();
        self.doc_preview_gen = 0;
        self.catalog_mgr = CatalogManagerState::default();
        self.broadcast_composer = BroadcastComposerState::default();
        self.scheduled_msgs = ScheduledMessagesState::default();
        self.webcam_state = WebcamModalState::default();
        self.spell_check = SpellCheckState::default();
        self.translate_settings_by_thread.clear();
        self.community_quota = None;
        self.account_has_password = None;
        self.account_tfa_enabled = None;
        self.sticker_store_search.clear();
        self.sticker_picker = StickerPickerState::default();
        self.textures.clear();
        self.textures.shrink_to_fit();
        self.texture_lru.clear();
        self.texture_lru.shrink_to_fit();
        self.texture_last_used.clear();
        self.texture_last_used.shrink_to_fit();
        self.ui_frame_seq = 0;
        self.texture_access_tick = 0;
        self.color_emoji_textures.clear();
        self.color_emoji_textures.shrink_to_fit();
        self.color_emoji_lru.clear();
        self.color_emoji_lru.shrink_to_fit();
        self.failed_color_emoji_keys.clear();
        self.failed_color_emoji_keys.shrink_to_fit();
        self.zalo_emoji_atlas = None;
        self.zalo_emoji_atlas_requested = false;
        self.cached_media_dirs = None;
        self.cached_media_file_paths.clear();
        self.cached_media_file_paths.shrink_to_fit();
        self.custom_stickers.clear();
        self.emoji_statuses.clear();
        self.emoji_status_configs.clear();
        self.bank_transfer = BankTransferState::default();
        self.transfer_items.clear();
        self.active_message_effect = None;
        self.ocr_state = OcrResultState::default();
        self.incoming_friend_requests.clear();
        self.windows_recent_files.clear();
        self.my_documents = MyDocumentsState::default();
        self.text_file_editor = None;
        self.message_info = None;
        self.excel_paste_prompt = None;
        self.pending_image_editor = None;
        self.doc_preview_state = DocumentPreviewState::default();
        self.auto_reply_editor = AutoReplyEditorState::default();
        self.quick_message_editor = QuickMessageEditorState::default();
        self.emoji_picker_reaction_target = None;
        self.emoji_reaction_picker_open = false;
        self.bank_transfer.editing_account_id = None;
        self.popout_always_on_top.clear();
        self.search_date_filter = SearchDateFilter::All;
        self.search_type_filter = SearchTypeFilter::All;
        self.conv_search.clear();
        self.contacts_search.clear();
        self.friend_suggestion_greeting = "Xin chào, kết bạn với mình nhé!".to_string();
        self.calendar_state = CalendarViewState::default();
        self.cache_size_bytes = 0;
        self.cache_category_stats = CacheCategoryStats::default();
        self.thread_scroll_offsets.clear();
        self.thread_pinned_to_bottom.clear();
        self.thread_has_newer_window.clear();
        self.storage_breakdown.clear();
        self.storage_breakdown_loading = false;
        self.selected_label_ids.clear();
        self.conv_list_banner = None;
        self.offline_queue_count = 0;
        self.giphy_categories.clear();
        self.sticker_suggest_keywords.clear();
        self.inline_link_previews.clear();
        self.inline_link_preview_requested.clear();
        self.pending_drag_out = None;
        self.pending_composer_paste_thread = None;
        self.thread_suppress_append_scroll.clear();
        self.important_messages.clear();
        self.important_messages_loading = false;
        self.important_messages_has_more = false;
        self.important_messages_last_id = None;
        self.community_quota_by_group.clear();
        self.ai_compose_translation_suggestion = None;
        self.mic_test_active = false;
        self.mic_test_level = 0.0;
        self.mic_test_loopback = false;
        self.qr_webcam_scanning = false;
        self.qr_scan_busy = false;
        self.lightbox_qr_cache.clear();
        self.contact_tab_last_read_ts = 0;
        self.mobile_sync = MobileSyncProgress::default();
        self.profile_loading_uids.clear();
        self.profile_extra_by_uid.clear();
        self.full_avatar_by_uid.clear();
        self.biz_profile_by_uid.clear();
        self.profile_fetched_uids.clear();
        self.profile_fetch_errors.clear();
        self.common_groups_loaded_uids.clear();
        self.common_groups_loading_uids.clear();
        self.friend_req_status_by_uid.clear();
        self.friend_req_status_by_uid.shrink_to_fit();
        self.profile_rank_by_uid.clear();
        self.profile_rank_by_uid.shrink_to_fit();
        self.avatar_history_loading = false;
        self.avatar_history_error = None;
        self.avatar_history_busy = false;
        self.avatar_history_upload_path = None;
        self.profile_action_busy_uids.clear();
        self.profile_return_stack.clear();
        self.catalog_inspected_product_id = None;
        self.hotkey_recording_active = false;
        self.composer_autocomplete_open = false;
        self.popout_pinned_to_bottom.clear();
        self.popout_search_open.clear();
        self.composer_panel_height = 96.0;
        self.voip = VoipUiState::default();
        self.e2ee = E2eeUiState::default();
        self.zcloud = ZCloudUiState::default();
        self.active_api_type = 0;
        self.app_lock = AppLockState::default();
        self.modal = ModalKind::None;
        self.ws_status = WsConnectionStatus::Disconnected;
    }

    pub fn clear_qr_webcam_state(&mut self) {
        self.qr_webcam_scanning = false;
        self.webcam_state.active = false;
        self.webcam_state.recording = false;
        self.webcam_preview_texture = None;
    }

    pub fn enter_background_low_ram_mode(&mut self, ctx: &egui::Context) {
        self.textures.clear();
        self.textures.shrink_to_fit();
        self.texture_lru.clear();
        self.texture_lru.shrink_to_fit();
        self.texture_last_used.clear();
        self.texture_last_used.shrink_to_fit();
        self.animated_images.clear();
        self.animated_images.shrink_to_fit();
        self.animated_image_lru.clear();
        self.animated_image_lru.shrink_to_fit();
        self.animated_image_last_frame.clear();
        self.animated_image_last_frame.shrink_to_fit();
        self.pending_image_requests.clear();
        self.pending_image_requests.shrink_to_fit();
        self.failed_image_timestamps.clear();
        self.failed_image_timestamps.shrink_to_fit();
        self.color_emoji_textures.clear();
        self.color_emoji_textures.shrink_to_fit();
        self.color_emoji_lru.clear();
        self.color_emoji_lru.shrink_to_fit();
        self.failed_color_emoji_keys.clear();
        self.failed_color_emoji_keys.shrink_to_fit();
        self.zalo_emoji_atlas = None;
        self.zalo_emoji_atlas_requested = false;
        self.cached_media_dirs = None;
        self.cached_media_file_paths.clear();
        self.cached_media_file_paths.shrink_to_fit();
        self.doc_preview_state.pdf_page_textures.clear();
        self.pdf_preview_texture = None;
        self.qr_texture = None;
        self.parsed_attachment_cache.clear();
        self.parsed_attachment_cache.shrink_to_fit();
        self.profile_extra_by_uid.clear();
        self.profile_extra_by_uid.shrink_to_fit();
        self.full_avatar_by_uid.clear();
        self.full_avatar_by_uid.shrink_to_fit();
        self.biz_profile_by_uid.clear();
        self.biz_profile_by_uid.shrink_to_fit();
        self.friend_req_status_by_uid.clear();
        self.friend_req_status_by_uid.shrink_to_fit();
        self.profile_rank_by_uid.clear();
        self.profile_rank_by_uid.shrink_to_fit();

        ctx.data_mut(|d| {
            d.remove_temp::<(String, Option<TextureHandle>)>(egui::Id::unique(
                "chat_wallpaper_file_cache",
            ));
            d.remove_temp::<(String, u64, Arc<Vec<DbMessage>>)>(egui::Id::unique(
                "thread_msg_snapshot_cache",
            ));
            d.remove_temp::<(String, u64, Arc<Vec<DbMessage>>)>(egui::Id::unique(
                "voice_items_cache",
            ));
            d.remove_temp::<(String, u64, Arc<crate::ui::right_drawer::SharedItemsTuple>)>(
                egui::Id::unique("shared_items_cache"),
            );
        });

        if self.popout_threads.is_empty()
            && !matches!(
                self.modal,
                ModalKind::VideoPlayer | ModalKind::ScreenshotCrop | ModalKind::PendingImageEdit { .. }
            )
        {
            self.messages_by_thread.clear();
            self.messages_by_thread.shrink_to_fit();
            self.background_messages_evicted = true;
            self.media_store_by_thread.clear();
            self.media_store_by_thread.shrink_to_fit();
            self.voice_items_by_thread.clear();
            self.voice_items_by_thread.shrink_to_fit();
            self.sticker_picker.pack_stickers_cache.clear();
            self.sticker_picker.pack_stickers_cache.shrink_to_fit();
            self.sticker_picker.category_stickers.clear();
            self.sticker_picker.category_stickers.shrink_to_fit();
            self.sticker_details_cache.clear();
            self.sticker_details_cache.shrink_to_fit();
            self.requested_sticker_ids.clear();
            self.requested_sticker_ids.shrink_to_fit();
            self.recommended_stickers_json = None;
            self.board_items_by_thread.clear();
            self.board_items_by_thread.shrink_to_fit();
            self.reminders_by_thread.clear();
            self.reminders_by_thread.shrink_to_fit();
            self.common_groups_by_uid.clear();
            self.common_groups_by_uid.shrink_to_fit();
            self.voice_waveforms.clear();
            self.voice_waveforms.shrink_to_fit();
            self.inline_link_previews.clear();
            self.inline_link_previews.shrink_to_fit();
            self.inline_link_preview_requested.clear();
            self.inline_link_preview_requested.shrink_to_fit();
            self.pinned_topics_by_thread.clear();
            self.pinned_topics_by_thread.shrink_to_fit();
            self.poll_details.clear();
            self.poll_details.shrink_to_fit();
            self.group_links.clear();
            self.group_links.shrink_to_fit();
            self.todo_comments.clear();
            self.todo_comments.shrink_to_fit();

            if self.nav_tab != NavTab::Cloud && !matches!(self.modal, ModalKind::ZCloudManager) {
                self.zcloud.items.clear();
                self.zcloud.items.shrink_to_fit();
                self.zcloud.offset = 0;
                self.zcloud.has_more = false;
            }
        }
    }
}

/// Commands sent from UI -> runtime coordinator.
#[derive(Debug, Clone)]
pub enum UiCommand {
    RestartQrLogin,
    SetQrSessionMode(QrSessionMode),
    SelectConversation(ThreadKey),
    LoadOlderMessages(ThreadKey),
    SendMessage {
        thread: ThreadKey,
        text: String,
        mentions: Vec<OutgoingMention>,
        reply_to: Box<Option<DbMessage>>,
        attachments: Vec<PendingAttachment>,
        urgency: i32,
        styles: Vec<OutgoingStyle>,
        parsed_link: Box<Option<ParsedLink>>,
    },
    RetryFailedMessage {
        thread: ThreadKey,
        msg: DbMessage,
    },
    JumpToMessage {
        thread: ThreadKey,
        msg_id: Option<String>,
        cli_msg_id: Option<i64>,
    },
    SendSticker {
        thread: ThreadKey,
        sticker: StickerDetail,
    },
    ResolveStickerDetail(i64),
    SendTyping(ThreadKey),
    AddReaction {
        thread: ThreadKey,
        msg: DbMessage,
        icon: String,
    },
    RecallMessage {
        thread: ThreadKey,
        msg: DbMessage,
    },
    DeleteMessageForMe {
        thread: ThreadKey,
        msg: DbMessage,
    },
    ForwardMessage {
        msg: DbMessage,
        targets: Vec<ThreadKey>,
        comment: String,
    },
    SetPinned {
        thread: ThreadKey,
        pinned: bool,
    },
    SetMuted {
        thread: ThreadKey,
        muted: bool,
        duration: MuteDuration,
    },
    MarkUnread {
        thread: ThreadKey,
        unread: bool,
    },
    DeleteConversation(ThreadKey),
    ClearChatHistory(ThreadKey),
    SetConversationLabels {
        thread: ThreadKey,
        label_ids: Vec<String>,
    },
    GlobalSearchMessages(String),
    FindUserByPhone(String),
    SendFriendRequest {
        user_id: String,
        message: String,
    },
    AcceptFriendRequest(String),
    RejectFriendRequest(String),
    UndoFriendRequest(String),
    RemoveFriend(String),
    BlockUser(String),
    SendContactCard {
        thread: ThreadKey,
        contact_uid: String,
    },
    CreateGroup {
        name: String,
        members: Vec<String>,
        avatar_path: Option<PathBuf>,
    },
    RenameGroup {
        group_id: String,
        name: String,
    },
    AddGroupMembers {
        group_id: String,
        members: Vec<String>,
    },
    RemoveGroupMember {
        group_id: String,
        member_id: String,
    },
    LeaveGroup {
        group_id: String,
        silent: bool,
    },
    FetchGroupLink(String),
    RenewGroupLink(String),
    AddGroupAdmin {
        group_id: String,
        member_id: String,
    },
    RemoveGroupAdmin {
        group_id: String,
        member_id: String,
    },
    PinMessage {
        thread: ThreadKey,
        msg: DbMessage,
    },
    UnpinTopic {
        thread: ThreadKey,
        topic_id: String,
        topic_type: i32,
    },
    FetchPollDetail(i64),
    VotePoll {
        group_id: String,
        poll_id: i64,
        option_ids: Vec<i64>,
    },
    CreatePoll {
        group_id: String,
        options: CreatePollOptions,
    },
    LockPoll(i64),
    LoadStickerCategories,
    LoadStickerCategory(i64),
    SearchStickers(String),
    PickImagesForComposer(ThreadKey),
    PickFilesForComposer(ThreadKey),
    PickAndSaveMedia {
        url: String,
        default_filename: String,
    },
    LoadImage {
        key: String,
        url: String,
    },
    LoadMediaImage {
        key: String,
        url: String,
        fallback_urls: Vec<String>,
        force_refresh: bool,
        msg_ts: i64,
        is_self_cloud: bool,
    },
    LoadLocalImage {
        key: String,
        path: PathBuf,
    },
    DownloadAndOpenFile {
        url: String,
        filename: String,
    },
    PlayVoiceMessage {
        msg_id: String,
        url: String,
        duration_secs: f32,
    },
    ToggleVoicePause,
    StopVoice,
    SetVoiceSpeed(f32),
    SeekVoiceFraction(f32),
    CopyImageToClipboard {
        url: String,
        fallback_urls: Vec<String>,
        msg_id: Option<String>,
        rotation_quarter_turns: u8,
    },
    CopyFileToClipboard {
        url: String,
        fallback_urls: Vec<String>,
        file_name: String,
        msg_id: Option<String>,
    },
    RefreshCacheSize,
    ClearMediaCache,
    UpdateSettings(AppSettings),
    SaveWindowGeometry(WindowGeometry),
    SetTheme(ThemeMode),
    ReconnectWs,
    Logout,
    UndoMessagesBatch {
        thread: ThreadKey,
        msgs: Vec<DbMessage>,
    },
    DeleteMessagesBatch {
        thread: ThreadKey,
        msgs: Vec<DbMessage>,
        only_me: bool,
    },
    ForwardMessagesBatch {
        msgs: Vec<DbMessage>,
        targets: Vec<ThreadKey>,
        comment: String,
    },
    ReloadLatestMessages(ThreadKey),
    CaptureScreenshot {
        target: Option<ThreadKey>,
        hide_window: bool,
    },
    ProcessCroppedScreenshot {
        rgba: Arc<Vec<u8>>,
        src_width: u32,
        src_height: u32,
        x0: u32,
        y0: u32,
        crop_w: u32,
        crop_h: u32,
        target: Option<ThreadKey>,
        send_now: bool,
        save_to_disk: bool,
        annotations: Vec<ScreenshotAnnotation>,
        is_hd: bool,
    },
    StartVoiceRecord(ThreadKey),
    CancelVoiceRecord,
    SendRecordedVoice,
    LoadGifTrending,
    SearchGifs(String),
    SendGifUrl {
        thread: ThreadKey,
        url: String,
        thumb_url: String,
        width: u32,
        height: u32,
        msg: String,
        urgency: i32,
    },
    FetchStickerSuggestions(String),
    ParseLinkPreview {
        thread: ThreadKey,
        url: String,
    },
    LoadVoiceWaveform {
        msg_id: String,
        url: String,
    },
    LoadThreadBoard(ThreadKey),
    CreateBoardNote {
        thread: ThreadKey,
        title: String,
        pin: bool,
    },
    UpdateBoardNote {
        thread: ThreadKey,
        topic_id: String,
        title: String,
        pin: bool,
    },
    CreateReminder {
        thread: ThreadKey,
        title: String,
        start_time_ms: i64,
        repeat: i32,
        pin: bool,
    },
    UpdateReminder {
        thread: ThreadKey,
        topic_id: String,
        title: String,
        start_time_ms: i64,
        repeat: i32,
        pin: bool,
    },
    RemoveBoardTopic {
        thread: ThreadKey,
        topic_id: String,
    },
    RespondReminder {
        group_id: String,
        event_id: String,
        response_type: i32,
    },
    FetchMediaStorePage {
        thread: ThreadKey,
        media_type: RightDrawerMediaTab,
        last_id: Option<String>,
    },
    LoadQuickMessages,
    SaveQuickMessage {
        id: Option<i64>,
        keyword: String,
        message: String,
        msg_type: i32,
        media_json: String,
    },
    DeleteQuickMessages(Vec<i64>),
    LoadTodos(TodoFilterTab),
    CreateTodo(CreateTodoInput),
    UpdateTodo(UpdateTodoInput),
    DingTodo(String),
    UpdateTodoStatus {
        todo_id: String,
        status: i32,
    },
    DeleteTodo(String),
    SetUserAlias {
        uid: String,
        alias: String,
    },
    LoadCommonGroups(String),
    LoadBlockedUsers,
    UnblockUser(String),
    RefreshSelfProfile,
    UpdateSelfUserMode(i32),
    UpdateSelfProfile {
        name: String,
        gender: i32,
        dob_ymd: Option<String>,
        status: Option<String>,
        avatar_path: Option<PathBuf>,
        update_core_info: bool,
    },
    PickSelfAvatar,
    UploadSelfAvatar(PathBuf),
    LoadAccountSettings,
    UpdateAccountSetting {
        key: String,
        value: i64,
    },
    SetAutoStart(bool),
    UpdateHiddenPinAndHide {
        pin: String,
        hide_thread: Option<ThreadKey>,
    },
    ResetHiddenPin,
    UnlockHiddenChats(String),
    SetConversationHidden {
        thread: ThreadKey,
        hidden: bool,
    },
    SetConversationArchived {
        thread: ThreadKey,
        archived: bool,
    },
    PersistDraft {
        thread: ThreadKey,
        text: String,
    },
    SetAutoDeleteTtl {
        thread: ThreadKey,
        ttl_ms: i64,
    },
    UpdateGroupSettings {
        group_id: String,
        setting: GroupSetting,
    },
    PickAndUploadGroupAvatar(String),
    LoadGroupPendingMembers(String),
    ReviewGroupPendingMembers {
        group_id: String,
        uids: Vec<String>,
        approve: bool,
    },
    LoadGroupBlockedMembers(String),
    BlockGroupMember {
        group_id: String,
        uid: String,
    },
    UnblockGroupMember {
        group_id: String,
        uid: String,
    },
    TransferGroupOwner {
        group_id: String,
        new_owner_id: String,
    },
    DisperseGroup(String),
    DisableGroupLink(String),
    LookupGroupByLink(String),
    JoinGroupByLink(String),
    LoadGroupInvitations,
    AcceptGroupInvitation(String),
    DeclineGroupInvitations {
        group_ids: Vec<String>,
        block: bool,
    },
    AddPollOptions {
        group_id: String,
        poll_id: i64,
        options: Vec<String>,
        vote_option_ids: Vec<i64>,
    },
    RecordRecentSticker(StickerDetail),
    RecordRecentEmoji(String),
    LoadFriendRequests,
    DismissFriendSuggestion {
        uid: String,
        src: i32,
        rec_type: i32,
    },
    FetchUserProfile(String),
    FetchUserQrCode(String),
    FetchUserQrCodeSilent(String),
    FetchProfileExtra(String),
    FetchFullAvatar(String),
    RefreshGroupInfo(String),
    UpdateGroupDescription {
        group_id: String,
        name: String,
        desc: String,
    },
    LoadReminderResponses {
        event_id: String,
    },
    ToggleMessageStar {
        thread: ThreadKey,
        msg: DbMessage,
        starred: bool,
    },
    LoadStarredMessages,
    MarkAllRead,
    DeleteCloudMediaItem {
        thread: ThreadKey,
        media_type: String,
        item_id: String,
    },
    TestNotificationSound,
    OpenDownloadsFolder,
    RevealDownloadedFile {
        filename: String,
    },
    PickGroupAvatarForCreate,
    LockHiddenChats,
    CancelTransfer {
        transfer_id: String,
    },
    WindowVisibilityChanged {
        visible: bool,
        focused: bool,
        pinned_to_bottom: bool,
    },
    EnterBackgroundLowRam,
    ReloadThreadFromDb {
        thread: ThreadKey,
        preserve_scroll: bool,
    },
    UpdateSelfStatus {
        status: String,
    },
    SaveRecentSearch {
        query: String,
    },
    ClearRecentSearches,
    PickCustomDownloadDir,
    ResetCustomDownloadDir,
    RequestVideoLocalThumb {
        msg_id: String,
        url: String,
    },
    SendQuickMessageWithMedia {
        thread: ThreadKey,
        text: String,
        media_json: String,
    },
    PinBoardTopic {
        thread: ThreadKey,
        topic_id: String,
        topic_type: i32,
    },
    SharePoll {
        poll_id: i64,
    },
    LoadPersonalizedStickers,
    TogglePersonalStickerPack {
        cate_id: i64,
        add: bool,
    },
    PauseVoiceRecording,
    ResumeVoiceRecording,
    ToggleVoicePreview,
    LoadThreadVoiceItems {
        thread: ThreadKey,
    },
    PersistDraftRich {
        thread: ThreadKey,
        text: String,
        styles: Vec<OutgoingStyle>,
        mentions: Vec<OutgoingMention>,
        urgency: i32,
    },
    OpenPopoutThread(ThreadKey),
    ClosePopoutThread(ThreadKey),
    UpdateProxy(String),
    UpdateScreenshotHotkey {
        mods: u32,
        vk: u32,
        hide_window: bool,
    },
    RefreshCacheStats,
    ClearCacheCategory(CacheCategory),
    RefreshAudioInputDevices,
    SendReactReceipt {
        thread: ThreadKey,
        msg_id: String,
        seen: bool,
    },
    ReorderPinnedTopics {
        thread: ThreadKey,
        items: Vec<BoardTopicRef>,
    },
    MultiUnpinTopics {
        thread: ThreadKey,
        items: Vec<BoardTopicRef>,
    },
    UploadQuickMessagePhotos {
        editing_id: Option<String>,
        keyword: String,
        message: String,
        msg_type: i32,
        existing_items_json: Vec<serde_json::Value>,
        new_local_paths: Vec<PathBuf>,
    },
    OpenVideoPlayer {
        msg_id: String,
        url: String,
        title: String,
    },
    VideoSeekMs(i64),
    VideoTogglePlay,
    VideoSetVolume(f32),
    CloseVideoPlayer,
    OpenDocumentPreview {
        url: String,
        filename: String,
        title: String,
    },
    OpenFileFromPath(PathBuf),
    LoadStickerStore,
    LoadStickerCategoryData(i64),
    ToggleFavoriteSticker(StickerDetail),
    LoadMoreGifTrending,
    SearchGifWithOffset {
        query: String,
        offset: u32,
    },
    RecordRecentGif(GifItem),
    ToggleFavoriteGif(GifItem),
    LoadTodoDetail(String),
    AckTodoDing(String),
    AddTodoComment {
        todo_id: String,
        text: String,
    },
    LoadMoreTodos,
    LoadBlockSharingConvers,
    SetBlockSharing {
        thread: ThreadKey,
        blocked: bool,
    },
    ScanUrlSafety(String),
    ReportAbuse {
        target_uid: String,
        reason: String,
        detail: String,
    },
    LoadAvatarHistory {
        next_photo_id: Option<String>,
    },
    ReuseAvatar {
        photo_id: String,
        post_social: bool,
    },
    DeleteAvatars(Vec<String>),
    LoadCloseFriends,
    SetCloseFriend {
        uid: String,
        is_close: bool,
    },
    LoadLinkedDevices,
    LoadAutoReplies,
    CreateAutoReply {
        content: String,
        start_time: i64,
        end_time: i64,
        recurrence: Vec<String>,
        scope: i32,
        uids: Vec<String>,
        enable: bool,
    },
    UpdateAutoReply {
        item: AutoReplyItem,
    },
    DeleteAutoReply(i64),
    SetOaBlocked {
        oa_id: String,
        blocked: bool,
    },
    TranslateMessage {
        thread: ThreadKey,
        msg_id: String,
        text: String,
        target_lang: String,
    },
    RequestVoiceToText {
        thread: ThreadKey,
        msg_id: String,
        url: String,
    },
    SendCallAction {
        action: CallSignalingAction,
        uid: String,
        group_id: Option<String>,
        call_id: Option<String>,
        is_video: bool,
    },
    ScanQrFromImagePath(PathBuf),
    ScanQrFromClipboard,
    ScanQrFromScreen,
    ScanQrFromRgba {
        rgba: Vec<u8>,
        width: u32,
        height: u32,
        source_label: String,
    },
    DetectLightboxQr {
        url: String,
        local_path: Option<PathBuf>,
        msg_id: Option<String>,
        thread: Option<ThreadKey>,
    },
    HandleScannedQrPayload {
        text: String,
        source_label: String,
    },
    SetCloudMessageTag {
        thread: ThreadKey,
        msg_id: String,
        tag: String,
    },
    DeleteCloudCustomTag(String),
    ExportThreadMessagesJson {
        thread: ThreadKey,
    },
    ExportFullBackupJson,
    LoadBlockedUsersPage {
        page: i32,
    },
    LoadBlockedGroupMembersPage {
        group_id: String,
        page: i32,
    },
    LoadMoreGroupInvitations {
        page: usize,
    },
    SyncRecentSearchesCloud,
    SwitchLoginMethod(LoginMethod),
    LoadSupportCountries,
    RefreshLoginCaptcha,
    SubmitPasswordLogin {
        phone: String,
        iso_country_code: String,
        password: String,
        captcha_token: String,
        captcha_answer: String,
    },
    SubmitSecurityQuestion {
        question_type: i32,
        answer_type: i32,
        answers: Vec<String>,
    },
    RetrySessionRestore,
    AbortRestoreToFreshLogin,
    VideoSetSpeed(f32),
    PickFolderForComposer(ThreadKey),
    SetAppLock {
        current_passcode: String,
        new_passcode: String,
        timeout_mins: u32,
    },
    DisableAppLock {
        current_passcode: String,
    },
    UnlockApp(String),
    UpdateAppLockTimeout(u32),
    SwitchAccount(String),
    AddNewAccount,
    RemoveSavedAccount(String),
    RefreshSavedAccounts,
    ExportEncryptedBackup {
        path: PathBuf,
        password: String,
    },
    ImportBackupAuto {
        path: PathBuf,
        password: Option<String>,
    },
    LoadCatalogs,
    RegisterCatalogFeature(bool),
    CreateCatalog(String),
    DeleteCatalog(String),
    LoadCatalogProducts(String),
    SaveProduct {
        catalog_id: String,
        product_id: Option<String>,
        name: String,
        price: String,
        description: String,
        existing_photos: Vec<String>,
        new_photo_paths: Vec<PathBuf>,
    },
    DeleteProducts {
        catalog_id: String,
        product_ids: Vec<String>,
    },
    SendProductToThread {
        thread: ThreadKey,
        product: ProductItem,
    },
    SendBroadcast {
        targets: Vec<ThreadKey>,
        text: String,
    },
    LoadScheduledMessages,
    ScheduleMessage {
        thread: ThreadKey,
        text: String,
        attachment_paths: Vec<PathBuf>,
        send_at_ms: i64,
    },
    DeleteScheduledMessage(i64),
    RetryScheduledMessage(i64),
    UpgradeGroupToCommunity(String),
    LoadCommunityQuota(Option<String>),
    LoadGroupMembersPage {
        group_id: String,
        page: i32,
    },
    LoadTranslateSetting(ThreadKey),
    UpdateTranslateSetting {
        thread: ThreadKey,
        auto_enabled: bool,
        src_lang: String,
        des_lang: String,
    },
    CheckHasPassword,
    UpdateAccountPassword {
        current_pw: String,
        new_pw: String,
    },
    UpdateTwoFactorAuth(bool),
    CheckClientUpdate,
    ListWebcamDevices,
    StartWebcamSession {
        device_index: usize,
    },
    StopWebcamSession,
    CaptureWebcamPhoto {
        thread: Option<ThreadKey>,
    },
    StartWebcamRecording,
    StopWebcamRecording {
        thread: Option<ThreadKey>,
    },
    EnsureStickerAiModel,
    PickAndCreateCustomSticker {
        src_path: PathBuf,
        name: String,
        options: crate::sticker_maker::StickerBuildOptions,
    },
    DeleteCustomSticker(String),
    SendCustomSticker {
        thread: ThreadKey,
        sticker_id: String,
    },
    CheckComposerSpelling {
        thread: ThreadKey,
        text: String,
    },
    ToastQuickReply {
        thread: ThreadKey,
        text: String,
    },
    LockApp,
    PauseTransfer(String),
    ResumeTransfer(String),
    RunImageOcrFromPath {
        path: PathBuf,
        label: String,
    },
    RunImageOcrFromRgba {
        rgba: Vec<u8>,
        width: u32,
        height: u32,
        label: String,
    },
    RenameCatalog {
        catalog_id: String,
        catalog_name: String,
        catalog_photo: String,
    },
    LoadBankListAndCards,
    SaveBankCard {
        account_id: Option<i64>,
        bin: String,
        bank_number: String,
        holder_name: String,
    },
    DeleteBankCard {
        account_id: i64,
        is_default: bool,
    },
    SendBankCard {
        thread: ThreadKey,
        card: zalo_proto::BankCardItem,
    },
    SendZInstantAction {
        thread: ThreadKey,
        query_src: String,
        query_data: String,
        tracking_data: String,
    },
    ForwardLocationMessage {
        target_threads: Vec<ThreadKey>,
        info: zalo_proto::ForwardLocationInfo,
        comment: Option<String>,
    },
    CompactDatabase,
    DetectSystemProxy,
    SetZaloUriProtocol(bool),
    LoadWindowsRecentFiles,
    PrintDocumentPreview {
        path: PathBuf,
    },
    SendTextFileDraft {
        thread: ThreadKey,
        filename: String,
        content: String,
    },
    MarkFriendRequestsRead(Vec<String>),
    LoadAllThreadRemindersForCalendar,
    LoadMyDocuments {
        query: String,
        media_type: Option<String>,
    },
    SearchMessagesAdvanced {
        query: String,
        thread: Option<ThreadKey>,
        sender_uid: Option<String>,
        date_filter: SearchDateFilter,
        type_filter: SearchTypeFilter,
        from_ts: Option<i64>,
        to_ts: Option<i64>,
    },
    LoadDocumentPreviewPageScaled {
        page_index: usize,
        zoom: f32,
    },
    ResolveZaloUriTarget {
        id: Option<String>,
        phone: Option<String>,
        username: Option<String>,
    },
    RunImageOcrFromUrl {
        url: String,
        msg_id: String,
        thread: ThreadKey,
        label: String,
    },
    OpenTextFileAttachmentInEditor {
        url: String,
        msg_id: String,
        thread: ThreadKey,
        filename: String,
    },
    RevealFileAtPath(PathBuf),
    HideMessageTranslation(String),
    HideVoiceTranscript(String),
    SetPopoutFocus(Option<ThreadKey>),
    StopVoicePlayback,
    SendPingActive(u8),
    LoadNewerMessages(ThreadKey),
    RetryAllFailedMessages,
    AddConversationLabelV2 {
        text: String,
        color: String,
        emoji: String,
        add: Vec<String>,
    },
    UpdateConversationLabelV2 {
        id: String,
        text: String,
        color: String,
        emoji: String,
        offset: i32,
        add: Vec<String>,
        remove: Vec<String>,
    },
    DeleteConversationLabelsV2(Vec<i64>),
    ReorderConversationLabelsV2(Vec<(i64, i32)>),
    GetProductInfo {
        catalog_id: String,
        product_id: String,
    },
    DeleteSingleProduct {
        catalog_id: String,
        product_id: String,
    },
    GetReminderDetail {
        thread: ThreadKey,
        topic_id: String,
    },
    CheckCommunityMemberQuota(String),
    ForwardMessageWithQuote {
        target_threads: Vec<ThreadKey>,
        msg: Box<DbMessage>,
        comment: Option<String>,
        urgent: bool,
    },
    LoadGiphyCategories,
    LoadGiphyCategoryGifs {
        cate_id: i64,
        offset: u32,
        limit: u32,
    },
    MarkContactTabRead,
    UpdateProfileLanguage(String),
    FetchLinkPreviewForText {
        url: String,
    },
    LoadStorageBreakdown,
    ClearThreadLocalCache(ThreadKey),
    RefreshAudioOutputDevices,
    SetAudioOutputDevice(Option<String>),
    UpdateTodoItem {
        todo_id: String,
        title: String,
        content: String,
        due_date: i64,
        assignees: Vec<String>,
        watchers: Vec<String>,
    },
    DeleteTodoItem(String),
    LoadImportantMessages {
        before_id: Option<String>,
    },
    RequestMessageStatus {
        thread: ThreadKey,
        msg_ids: Vec<String>,
    },
    StartQrWebcamScan {
        device_index: usize,
    },
    StopQrWebcamScan,
    PlaySpeakerTestTone,
    StartMicTest {
        loopback: bool,
    },
    StopMicTest,
    RequestComposeTranslateSuggest {
        thread: ThreadKey,
        text: String,
        target_lang: String,
    },
    BatchAutoTranslateMessages {
        thread: ThreadKey,
        msg_ids: Vec<String>,
        target_lang: String,
    },
    InviteUserMultiGroups {
        grids: Vec<String>,
        member_uid: String,
    },
    KickoutUserMultiGroups {
        grids: Vec<String>,
        member_uid: String,
    },
    LoginEnterprise {
        email: String,
        password: String,
        captcha_token: String,
        captcha_answer: String,
    },
    RequestAuthOtp {
        phone: String,
        iso_code: String,
        is_register: bool,
        captcha_token: Option<String>,
        captcha_answer: Option<String>,
    },
    VerifyAuthOtp {
        phone: String,
        iso_code: String,
        otp_code: String,
        is_register: bool,
    },
    CompletePasswordResetOrRegister {
        phone: String,
        iso_code: String,
        password: String,
        enk: String,
        token: String,
        is_register: bool,
    },
    RequestMobileMessageSync,
    RequestConversationMobileSync(ThreadKey),
    WakeMobileForSync,
    CancelMobileMessageSync,
    SyncMediaDownloadAction {
        thread: ThreadKey,
        msg: Box<DbMessage>,
    },
    LoadContactTabLastRead,
    StartVoiceCall {
        peer_uid: String,
        peer_name: String,
        peer_avatar: String,
    },
    StartVideoCall {
        peer_uid: String,
        peer_name: String,
        peer_avatar: String,
    },
    StartGroupVoiceCall {
        group_id: String,
        group_name: String,
        member_uids: Vec<String>,
    },
    StartGroupVideoCall {
        group_id: String,
        group_name: String,
        member_uids: Vec<String>,
    },
    AcceptIncomingCall {
        call_id: String,
        caller_uid: String,
        caller_name: String,
        is_video: bool,
        is_group: bool,
        group_id: Option<String>,
    },
    EndActiveCall,
    DismissIncomingCall,
    ToggleCallMicMute,
    ToggleCallSpeakerMute,
    ToggleCallCamera,
    ToggleCallMinimized,
    UpgradeThreadE2ee {
        peer_uid: String,
    },
    DisableThreadE2ee {
        peer_uid: String,
    },
    UpgradeGroupE2ee {
        group_id: String,
    },
    DisableGroupE2ee {
        group_id: String,
    },
    ReregisterE2eeKeys,
    OpenZCloudManager,
    RefreshZCloudDashboard,
    SyncZCloudQueue {
        force_reset: bool,
    },
    RequestZCloudKeyFromMobile,
    DownloadZCloudItem {
        noise_id: String,
        suggested_name: String,
    },
    BulkDownloadZCloudItems {
        noise_ids: Vec<String>,
    },
    CancelZCloudBulkDownload,
    MigrateMessageToZCloud {
        thread: ThreadKey,
        msg: Box<DbMessage>,
    },
    TriggerZCloudBackupRestore,
    ZCloudLoadMore {
        offset: usize,
        filter: ZCloudMediaFilter,
        sort_by_size: bool,
    },
    RefreshZCloudItems {
        filter: ZCloudMediaFilter,
        sort_by_size: bool,
    },
    StartZCloudPc2MbBackup,
    FetchLastOnline(String),
}

/// Events sent from runtime coordinator -> UI.
#[derive(Debug, Clone)]
pub enum AppEvent {
    AuthPhaseChanged(AuthPhase),
    QrImageReady {
        png_bytes: Vec<u8>,
        code: String,
        timeout_secs: u64,
    },
    SettingsLoaded(AppSettings),
    SessionApiTypeChanged(u32),
    SessionHydrated {
        self_uid: String,
        self_user: Option<User>,
        send2me_id: String,
        conversations: Vec<DbConversation>,
        users: Vec<DbUser>,
        groups: Vec<DbGroup>,
    },
    SyncUpdated {
        self_user: Option<User>,
        conversations: Vec<DbConversation>,
        users: Vec<DbUser>,
        groups: Vec<DbGroup>,
        sent_requests: Vec<SentFriendRequestItem>,
    },
    FriendOnlinesUpdated(Vec<FriendOnlineItem>),
    LastOnlineUpdated {
        uid: String,
        show_online_status: bool,
        last_online_ms: i64,
    },
    ThreadMemberReceiptsUpdated {
        thread: ThreadKey,
        receipts: Vec<(String, i64, i64)>,
    },
    WsStatusChanged(WsConnectionStatus),
    ThreadMessagesLoaded {
        thread: ThreadKey,
        messages: Vec<DbMessage>,
        has_more: bool,
        scroll_to_bottom: bool,
        unread_anchor: Option<(String, i64)>,
    },
    OlderThreadMessagesLoaded {
        thread: ThreadKey,
        messages: Vec<DbMessage>,
        has_more: bool,
    },
    InvalidateCachedThreads(Vec<ThreadKey>),
    ConversationsUpdated(Vec<DbConversation>),
    GroupsUpdated(Vec<DbGroup>),
    UsersUpdated(Vec<DbUser>),
    LabelsLoaded(Vec<ConversationLabel>),
    PinnedTopicsLoaded {
        thread: ThreadKey,
        topics: Vec<PinnedTopicItem>,
    },
    MediaStoreLoaded {
        thread: ThreadKey,
        items: Vec<DbMediaStoreItem>,
        has_more: bool,
    },
    PollDetailLoaded(PollDetail),
    GroupLinkLoaded {
        group_id: String,
        detail: GroupLinkDetail,
    },
    TypingReceived {
        thread: ThreadKey,
        uid: String,
        display_name: String,
        ts: i64,
        is_file_sending: bool,
    },
    IncomingFriendRequest(IncomingFriendRequest),
    IncomingRequestsLoaded(Vec<IncomingFriendRequest>),
    SentRequestsUpdated(Vec<SentFriendRequestItem>),
    SearchInThreadResults {
        thread: ThreadKey,
        results: Vec<DbMessage>,
    },
    GlobalSearchResults {
        query: String,
        results: Vec<DbMessage>,
        files: Vec<DbMediaStoreItem>,
        links: Vec<DbMediaStoreItem>,
    },
    FindUserCompleted {
        result: Option<FindUserResult>,
        error: Option<String>,
    },
    StickerCategoriesLoaded(Vec<StickerCategory>),
    StickersLoaded {
        is_search: bool,
        stickers: Vec<StickerDetail>,
        fallback_basics: Vec<StickerBasic>,
    },
    StickerDetailResolved(StickerDetail),
    AudioPlaybackUpdated(AudioPlaybackSnapshot),
    CacheSizeUpdated(u64),
    ComposerFilesPicked {
        thread: ThreadKey,
        paths: Vec<PathBuf>,
    },
    ImageDecoded(LoadedImage),
    AnimatedImageDecoded {
        key: String,
        width: usize,
        height: usize,
        frames: Vec<(Vec<u8>, u64)>,
    },
    ImageFailed {
        key: String,
        expired: bool,
    },
    Toast {
        text: String,
        is_error: bool,
    },
    LoggedOut,
    SessionExpired(String),
    GroupCreatedAndSelected {
        group: DbGroup,
        thread: ThreadKey,
    },
    GroupDispersedOrLeft(String),
    ConversationDeleted(ThreadKey),
    StickerDetailFailed(i64),
    RecentStickersLoaded(Vec<StickerDetail>),
    RecentEmojisLoaded(Vec<String>),
    FriendSuggestionsUpdated(Vec<RecommendedFriendItem>),
    GifTrendingLoaded(Vec<GifItem>),
    GifSearchResults {
        query: String,
        items: Vec<GifItem>,
    },
    StickerSuggestionsLoaded {
        keyword: String,
        stickers: Vec<StickerDetail>,
        gifs: Vec<GifItem>,
    },
    ParsedLinkReady {
        thread: ThreadKey,
        url: String,
        link: Option<ParsedLink>,
    },
    VoiceWaveformReady {
        url: String,
        peaks: Vec<f32>,
    },
    VoiceRecorderStarted(ThreadKey),
    VoiceRecorderTick {
        duration_ms: u64,
        peaks: Vec<f32>,
        is_paused: bool,
        is_max_duration_reached: bool,
    },
    VoiceRecorderStopped,
    ScreenshotCaptured {
        width: u32,
        height: u32,
        rgba: Arc<Vec<u8>>,
        target_thread: Option<ThreadKey>,
        qr_scan_mode: bool,
    },
    ScreenshotProcessedAttach {
        thread: ThreadKey,
        filename: String,
        png_bytes: Vec<u8>,
    },
    BoardLoaded {
        thread: ThreadKey,
        topics: Vec<BoardTopic>,
        reminders: Vec<ReminderItem>,
    },
    QuickMessagesLoaded(Vec<DbQuickMessage>),
    TodosLoaded {
        items: Vec<TodoItem>,
        error: Option<String>,
    },
    CommonGroupsLoaded {
        uid: String,
        group_ids: Vec<String>,
    },
    BlockedUsersLoaded(Vec<DbUser>),
    GroupInvitationsLoaded(Vec<GroupInvitationItem>),
    HiddenPinStateLoaded {
        pin_md5: Option<String>,
        unlocked_until_ms: Option<i64>,
    },
    HiddenUnlockResult {
        success: bool,
        unlocked_until_ms: i64,
        error: Option<String>,
    },
    PollDetailFailed(i64),
    GroupPendingMembersLoaded {
        group_id: String,
        members: Vec<PendingGroupMember>,
    },
    GroupPendingLoadFailed(String),
    GroupBlockedMembersLoaded {
        group_id: String,
        members: Vec<GroupMember>,
    },
    GroupBlockedLoadFailed(String),
    GroupPendingReviewFailed(String),
    GroupUnblockFailed(String),
    GroupLinkPreviewResult {
        link: String,
        preview: Option<GroupLinkInfo>,
        error: Option<String>,
    },
    SelfAvatarPicked(PathBuf),
    SelfProfileUpdated(DbUser),
    SelfProfilePartialSaved {
        user: DbUser,
        committed_dob: Option<String>,
        committed_status: Option<String>,
    },
    SelfProfileSaveFinished(DbUser),
    SelfProfileUpdateFailed(String),
    UserProfileFetchFinished(String),
    ProfileFetchFailed {
        uid: String,
        error: String,
    },
    ProfileActionFinished(String),
    ProfileExtraLoaded {
        uid: String,
        extra: ProfileExtraCache,
    },
    BizProfileLoaded {
        uid: String,
        info: zalo_proto::BizProfileInfo,
    },
    FullAvatarLoaded {
        uid: String,
        info: FullAvatarInfo,
    },
    FriendRequestStatusLoaded {
        uid: String,
        status: FriendRequestStatus,
    },
    ProfileRankLoaded {
        uid: String,
        rank_type: String,
    },
    AccountSettingsLoaded(AccountSettings),
    AccountSettingUpdateFailed {
        key: String,
        old_value: i64,
    },
    IncomingMessageArrived {
        thread: ThreadKey,
        messages: Vec<DbMessage>,
        is_self: bool,
        from_uid: String,
    },
    EvictTextureKeys(Vec<String>),
    OpenConversationThread(ThreadKey),
    JumpMessagesWindowLoaded {
        thread: ThreadKey,
        messages: Vec<DbMessage>,
        highlight_msg_id: String,
        is_historical: bool,
        has_more: bool,
    },
    TransferProgress {
        key: String,
        progress: f32,
        done_bytes: u64,
        total_bytes: u64,
    },
    TransferFinished(String),
    UserQrCodeLoaded {
        uid: String,
        qr_url: String,
    },
    ReminderResponsesLoaded {
        event_id: String,
        accept_uids: Vec<String>,
        reject_uids: Vec<String>,
    },
    StarredMessagesLoaded(Vec<DbMessage>),
    CreateGroupAvatarPicked(PathBuf),
    FriendRequestsRefreshFinished,
    ComposerFilesPickCanceled(ThreadKey),
    ExpiredMessagesPurged {
        removed: Vec<(String, i32, String)>,
    },
    RecentSearchesLoaded(Vec<String>),
    GlobalSearchPhoneResult {
        query: String,
        result: Option<FindUserResult>,
    },
    ThreadVoiceItemsLoaded {
        thread: ThreadKey,
        items: Vec<DbMessage>,
    },
    PersonalizedStickerPacksLoaded {
        version: i64,
        sticker_cates: Vec<i64>,
    },
    UserOnlineStatusUpdated {
        uid: String,
        last_online_ms: i64,
    },
    SelfStatusUpdated {
        status: String,
    },
    HiddenChatsLocked,
    VideoPlayerLoaded {
        msg_id: String,
        url: String,
        local_path: PathBuf,
        title: String,
        duration_ms: i64,
        width: u32,
        height: u32,
    },
    VideoFrameReady {
        msg_id: String,
        pts_ms: i64,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        is_playing: bool,
    },
    VideoPlaybackError {
        msg_id: String,
        error: String,
    },
    DocumentPreviewLoaded {
        title: String,
        filename: String,
        content_text: String,
        truncated: bool,
        is_binary: bool,
        local_path: PathBuf,
    },
    BoardVersionsLoaded(HashMap<String, i64>),
    BoardVersionUpdated {
        thread: ThreadKey,
        board_version: i64,
    },
    BlockSharingThreadsLoaded(HashSet<ThreadKey>),
    BlockSharingUpdated {
        thread: ThreadKey,
        blocked: bool,
    },
    CloseFriendsLoaded(HashSet<String>),
    CloseFriendUpdated {
        uid: String,
        is_close: bool,
    },
    MessageTranslated {
        msg_id: String,
        translated_text: String,
    },
    MessageTranslateFailed {
        msg_id: String,
    },
    VoiceTranscriptUpdated {
        key: String,
        text: String,
        loading: bool,
    },
    VoiceToTextFailed {
        msg_id: String,
    },
    UrlSafetyScanned {
        url: String,
        is_safe: bool,
    },
    MediaLinkRenewed {
        msg_id: String,
        old_url: String,
        new_url: String,
    },
    MediaRenewFailed {
        msg_id: String,
        url: String,
    },
    GifRecentsLoaded(Vec<GifItem>),
    GifFavoritesLoaded(Vec<GifItem>),
    GifTrendingAppended {
        items: Vec<GifItem>,
        has_more: bool,
        next_offset: u32,
    },
    GifSearchAppended {
        query: String,
        items: Vec<GifItem>,
        has_more: bool,
        next_offset: u32,
    },
    FavoriteStickersLoaded(Vec<StickerDetail>),
    RecommendedStickersLoaded(serde_json::Value),
    StickerCategoryDataLoaded {
        cate_id: i64,
        stickers: Vec<StickerDetail>,
    },
    AvatarHistoryLoaded {
        photos: Vec<AvatarHistoryItem>,
        next_photo_id: Option<String>,
        has_more: bool,
        append: bool,
    },
    AvatarHistoryFailed(String),
    AvatarHistoryDeleted(Vec<String>),
    AvatarHistoryActionFinished,
    LinkedDevicesLoaded(LinkedDevicesResponse),
    AutoRepliesLoaded(Vec<AutoReplyItem>),
    BlockedUsersPageLoaded {
        users: Vec<DbUser>,
        page: i32,
        has_more: bool,
    },
    BlockedGroupMembersPageLoaded {
        group_id: String,
        members: Vec<GroupMember>,
        has_more: bool,
        append: bool,
    },
    GroupInvitationsAppended {
        items: Vec<GroupInvitationItem>,
        has_more: bool,
    },
    CloudTagsLoaded {
        custom_tags: Vec<String>,
        message_tags: HashMap<String, String>,
    },
    MediaStoreTagsLoaded(HashMap<String, String>),
    CloudMessageTagUpdated {
        msg_id: String,
        tag: String,
    },
    TodosAppended {
        items: Vec<TodoItem>,
        has_more: bool,
        scroll_id: String,
    },
    TodoDetailLoaded(TodoItem),
    TodoCommentsLoaded {
        todo_id: String,
        comments: Vec<DbTodoComment>,
    },
    CacheCategoryStatsLoaded(CacheCategoryStats),
    IncomingVoipCall(VoipCallDetail),
    VoipCallUpdated(VoipCallDetail),
    AudioInputDevicesLoaded(Vec<(u32, String)>),
    DraftsRichLoaded(
        HashMap<ThreadKey, (String, Vec<OutgoingStyle>, Vec<OutgoingMention>, i32)>,
    ),
    QrDecodedResult {
        text: String,
        group_preview: Option<GroupLinkInfo>,
        lookup_error: Option<String>,
        source_label: String,
    },
    LightboxQrDetected {
        url: String,
        result: Option<crate::qr::QrDecodedImage>,
    },
    QrWebcamStopped,
    QrScanFinished,
    PopoutThreadRequested(ThreadKey),
    BackupImported {
        restored_messages: usize,
        restored_conversations: usize,
    },
    SupportCountriesLoaded {
        often: Vec<SupportCountry>,
        all: Vec<SupportCountry>,
    },
    LoginCaptchaReady {
        token: String,
        image_bytes: Vec<u8>,
        expires_at_ms: i64,
    },
    LoginCaptchaError(String),
    PasswordLoginSecurityQuestion(SecurityQuestionChallenge),
    PasswordLoginFailed {
        error_code: i64,
        message: String,
        reload_captcha: bool,
        require_qr: bool,
    },
    RecentLoginInfoLoaded {
        phone: Option<String>,
        country_iso: String,
        country_code: String,
    },
    VideoVolumeUpdated(f32),
    VideoSpeedUpdated(f32),
    DocumentPreviewMetaLoaded(DocumentPreviewMeta),
    PdfPageRendered {
        path: PathBuf,
        page_index: u32,
        page_count: u32,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    PdfRenderError {
        doc_gen: u64,
        error: String,
    },
    AppLockStateLoaded {
        enabled: bool,
        locked: bool,
        timeout_mins: u32,
    },
    AppLockUnlockResult {
        ok: bool,
        error: Option<String>,
    },
    SavedAccountsLoaded {
        active_uid: Option<String>,
        accounts: Vec<AccountProfileSummary>,
    },
    AccountSwitchStarted,
    SwitchAccountFinished {
        ok: bool,
    },
    CatalogsLoaded {
        catalogs: Vec<CatalogItem>,
        registered: Option<bool>,
    },
    CatalogProductsLoaded {
        catalog_id: String,
        products: Vec<ProductItem>,
    },
    CatalogOperationResult {
        ok: bool,
        message: String,
    },
    BroadcastProgress {
        done: usize,
        total: usize,
        finished: bool,
        error: Option<String>,
    },
    ScheduledMessagesLoaded(Vec<DbScheduledMessage>),
    CommunityQuotaLoaded(CommunityQuotaInfo),
    TranslateSettingLoaded(TranslateSetting),
    RollbackTranslateSetting {
        thread: ThreadKey,
        prev: TranslateSetting,
    },
    AccountSecurityLoaded {
        has_password: Option<bool>,
        tfa_enabled: Option<bool>,
    },
    PasswordChangeResult {
        ok: bool,
        message: String,
    },
    ClientUpdateChecked {
        info: ClientUpdateInfo,
        manual: bool,
    },
    WebcamDevicesLoaded(Vec<(usize, String)>),
    WebcamFrameReady {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        recording: bool,
        elapsed_ms: u64,
    },
    WebcamCaptureError(String),
    WebcamCapturedAttachment {
        thread: Option<ThreadKey>,
        path: PathBuf,
        filename: String,
    },
    CustomStickersLoaded(Vec<CustomStickerItem>),
    SpellCheckResult {
        thread: ThreadKey,
        text: String,
        spans: Vec<SpellErrorSpan>,
    },
    OcrFinished {
        label: String,
        text: String,
        error: Option<String>,
    },
    BankListLoaded(Vec<zalo_proto::BankInfo>),
    BankCardsLoaded(Vec<zalo_proto::BankCardItem>),
    EmojiStatusLoaded {
        configs: Vec<zalo_proto::EmojiStatusConfigItem>,
        statuses: Vec<zalo_proto::EmojiStatusItem>,
    },
    EmojiStatusUpdated {
        act: String,
        status: zalo_proto::EmojiStatusItem,
    },
    TransferItemUpdated(TransferItem),
    MyDocumentsLoaded(Vec<zalo_store::DbMediaStoreItem>),
    WindowsRecentFilesLoaded(Vec<crate::platform::RecentOsFile>),
    MessageEffectTriggered(ActiveMessageEffect),
    IncomingFriendRequestsLoaded(Vec<zalo_proto::RecommendedFriendItem>),
    SystemProxyDetected(Option<String>),
    DatabaseCompacted {
        new_size_bytes: u64,
    },
    VoiceTranscriptsHydrated(Vec<(String, String)>),
    MessageTranslationsHydrated(Vec<(String, String, String)>),
    DocumentPreviewPageScaledReady {
        doc_gen: u64,
        page_index: usize,
        zoom: f32,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    ZaloUriTargetResolved(Option<ThreadKey>),
    WsCriticalError(Option<String>),
    BankTransferLoadFailed(String),
    TextFileAttachmentLoaded {
        filename: String,
        content: String,
        thread: ThreadKey,
    },
    ZaloUriRegisteredSynced(bool),
    QuickMessageSaved,
    ThreadNewerMessagesAppended {
        thread: ThreadKey,
        messages: Vec<DbMessage>,
        has_more_newer: bool,
    },
    VoipCallEnded {
        call_id: String,
    },
    VoipCallAnswered {
        call_id: String,
    },
    OfflineQueueUpdated(usize),
    StorageBreakdownLoaded(Vec<ThreadStorageEntry>),
    AudioOutputDevicesLoaded(Vec<(String, String)>),
    InlineLinkPreviewLoaded {
        url: String,
        parsed: Option<zalo_proto::models::ParsedLinkResponse>,
    },
    ConvListBannerUpdated(Option<ConvListBannerState>),
    GiphyCategoriesLoaded(Vec<zalo_proto::models::GiphyCategoryItem>),
    StickerSuggestKeywordsLoaded(Vec<String>),
    ProductDetailLoaded {
        catalog_id: String,
        product: serde_json::Value,
    },
    ReminderDetailLoadedSingle(serde_json::Value),
    CommunityMemberQuotaLoaded {
        group_id: String,
        info: serde_json::Value,
    },
    ImportantMessagesLoaded {
        messages: Vec<DbMessage>,
        has_more: bool,
        append: bool,
        last_id: Option<String>,
    },
    ComposeTranslationSuggested {
        thread: ThreadKey,
        original: String,
        translated: String,
    },
    MicTestLevelUpdated(f32),
    MicTestStateChanged(bool),
    TodoItemUpdated(TodoItem),
    ContactTabLastReadLoaded(i64),
    AuthOtpSent {
        is_register: bool,
        message: String,
    },
    AuthOtpValidated {
        enk: String,
        token: String,
        require_seq: bool,
        question: Option<SecurityQuestionChallenge>,
    },
    AuthOtpFinished,
    MobileSyncProgressUpdated(MobileSyncProgress),
    MobileSyncBatchImported {
        has_new_conversations: bool,
        thread_key: Option<ThreadKey>,
        new_messages_count: usize,
    },
    MessageStatusRefreshed {
        thread: ThreadKey,
    },
    VoipCallStateChanged {
        phase: VoipCallPhase,
        call_id: Option<String>,
        peer_uid: Option<String>,
        group_id: Option<String>,
        peer_name: String,
        peer_avatar: String,
        is_video: bool,
        is_group: bool,
        status_text: String,
        connected_at_ms: Option<i64>,
        mic_muted: bool,
        speaker_muted: bool,
        camera_enabled: bool,
        remote_camera_enabled: bool,
    },
    VoipVideoFrame {
        is_local: bool,
        ssrc: u32,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    VoipRemoteVideoRemoved {
        ssrc: u32,
    },
    VoipAudioLevels {
        local_level: f32,
        remote_level: f32,
    },
    E2eeStatusUpdated {
        initialized: bool,
        device_id: i32,
        registration_id: u32,
        enabled_uids: Vec<String>,
        waiting_uids: Vec<String>,
        enabled_groups: Vec<String>,
        waiting_groups: Vec<String>,
    },
    E2eeThreadUpdated {
        peer_uid: String,
        is_group: bool,
        enabled: bool,
        waiting_ack: bool,
        reason: Option<String>,
    },
    E2eeError(Option<String>),
    ZCloudDashboardLoaded {
        snapshot: Box<crate::zcloud_service::ZCloudDashboardSnapshot>,
        items: Vec<DbZCloudItem>,
        has_more: bool,
    },
    ZCloudItemsUpdated {
        items: Vec<DbZCloudItem>,
        local_usage_bytes: i64,
        local_item_count: usize,
        has_more: bool,
    },
    ZCloudKeySyncUpdated {
        has_rsa_key: bool,
        key_version: i32,
        status: Option<String>,
    },
    ZCloudBulkProgress {
        done: usize,
        total: usize,
        finished: bool,
    },
    ZCloudBulkFinished,
    ZCloudError(String),
    ZCloudBackupStatusUpdated(Option<String>),
    ZCloudMoreItemsLoaded {
        items: Vec<DbZCloudItem>,
        offset: usize,
        has_more: bool,
    },
    ZCloudPc2MbProgress {
        uploaded_bytes: usize,
        total_bytes: usize,
    },
    ZCloudPc2MbFinished {
        metadata: Option<BackupMsgMetadata>,
        error: Option<String>,
    },
}

pub fn crop_rgba_bytes(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    x0: u32,
    y0: u32,
    crop_w: u32,
    crop_h: u32,
) -> Option<Vec<u8>> {
    if src_w == 0 || src_h == 0 || crop_w == 0 || crop_h == 0 {
        return None;
    }
    if x0 >= src_w || y0 >= src_h {
        return None;
    }
    let cw = crop_w.min(src_w - x0) as usize;
    let ch = crop_h.min(src_h - y0) as usize;
    if cw == 0 || ch == 0 {
        return None;
    }
    let expected_src = (src_w as usize).checked_mul(src_h as usize)?.checked_mul(4)?;
    if src.len() < expected_src {
        return None;
    }
    let stride = (src_w as usize).checked_mul(4)?;
    let row_bytes = cw.checked_mul(4)?;
    let out_len = ch.checked_mul(row_bytes)?;
    let mut out = Vec::with_capacity(out_len);
    for dy in 0..ch {
        let src_row_start = (y0 as usize + dy)
            .checked_mul(stride)?
            .checked_add((x0 as usize).checked_mul(4)?)?;
        let src_row_end = src_row_start.checked_add(row_bytes)?;
        out.extend_from_slice(&src[src_row_start..src_row_end]);
    }
    Some(out)
}

pub fn bake_annotations_onto_rgba(
    rgba: &mut [u8],
    w: u32,
    h: u32,
    crop_x0: u32,
    crop_y0: u32,
    annotations: &[ScreenshotAnnotation],
) {
    if w == 0 || h == 0 || rgba.len() < (w as usize).saturating_mul(h as usize).saturating_mul(4) {
        return;
    }
    let ox = crop_x0 as f32;
    let oy = crop_y0 as f32;

    for ann in annotations {
        if ann.points.is_empty() {
            continue;
        }
        let radius = (ann.stroke_width * 0.5).max(1.0);
        match ann.tool {
            ScreenshotTool::Select => {}
            ScreenshotTool::Pen => {
                if ann.points.len() == 1 {
                    let (x, y) = (ann.points[0].0 - ox, ann.points[0].1 - oy);
                    draw_disc_rgba(rgba, w, h, x, y, radius, ann.color);
                } else {
                    for seg in ann.points.windows(2) {
                        draw_thick_line_rgba(
                            rgba,
                            w,
                            h,
                            (seg[0].0 - ox, seg[0].1 - oy),
                            (seg[1].0 - ox, seg[1].1 - oy),
                            radius,
                            ann.color,
                        );
                    }
                }
            }
            ScreenshotTool::Arrow => {
                let p0 = (ann.points[0].0 - ox, ann.points[0].1 - oy);
                let p1 = (
                    ann.points[ann.points.len() - 1].0 - ox,
                    ann.points[ann.points.len() - 1].1 - oy,
                );
                draw_thick_line_rgba(rgba, w, h, p0, p1, radius, ann.color);
                let dx = p1.0 - p0.0;
                let dy = p1.1 - p0.1;
                let len = (dx * dx + dy * dy).sqrt();
                if len > 2.0 {
                    let head_len = (ann.stroke_width * 4.0).clamp(10.0, len * 0.45);
                    let angle = dy.atan2(dx);
                    for delta in [std::f32::consts::PI - 0.52, -std::f32::consts::PI + 0.52] {
                        let wing = (
                            p1.0 + head_len * (angle + delta).cos(),
                            p1.1 + head_len * (angle + delta).sin(),
                        );
                        draw_thick_line_rgba(rgba, w, h, p1, wing, radius, ann.color);
                    }
                }
            }
            ScreenshotTool::Rect => {
                let p0 = (ann.points[0].0 - ox, ann.points[0].1 - oy);
                let p1 = (
                    ann.points[ann.points.len() - 1].0 - ox,
                    ann.points[ann.points.len() - 1].1 - oy,
                );
                let (x0, x1) = (p0.0.min(p1.0), p0.0.max(p1.0));
                let (y0, y1) = (p0.1.min(p1.1), p0.1.max(p1.1));
                draw_thick_line_rgba(rgba, w, h, (x0, y0), (x1, y0), radius, ann.color);
                draw_thick_line_rgba(rgba, w, h, (x1, y0), (x1, y1), radius, ann.color);
                draw_thick_line_rgba(rgba, w, h, (x1, y1), (x0, y1), radius, ann.color);
                draw_thick_line_rgba(rgba, w, h, (x0, y1), (x0, y0), radius, ann.color);
            }
            ScreenshotTool::Ellipse => {
                let p0 = (ann.points[0].0 - ox, ann.points[0].1 - oy);
                let p1 = (
                    ann.points[ann.points.len() - 1].0 - ox,
                    ann.points[ann.points.len() - 1].1 - oy,
                );
                let cx = (p0.0 + p1.0) * 0.5;
                let cy = (p0.1 + p1.1) * 0.5;
                let rx = ((p1.0 - p0.0).abs() * 0.5).max(1.0);
                let ry = ((p1.1 - p0.1).abs() * 0.5).max(1.0);
                let steps = ((rx + ry) * 1.5).round().clamp(48.0, 720.0) as usize;
                let mut prev = (cx + rx, cy);
                for i in 1..=steps {
                    let theta = (i as f32 / steps as f32) * std::f32::consts::TAU;
                    let cur = (cx + rx * theta.cos(), cy + ry * theta.sin());
                    draw_thick_line_rgba(rgba, w, h, prev, cur, radius, ann.color);
                    prev = cur;
                }
            }
            ScreenshotTool::Blur => {
                let p0 = (ann.points[0].0 - ox, ann.points[0].1 - oy);
                let p1 = (
                    ann.points[ann.points.len() - 1].0 - ox,
                    ann.points[ann.points.len() - 1].1 - oy,
                );
                let bx0 = (p0.0.min(p1.0).floor().max(0.0) as u32).min(w);
                let by0 = (p0.1.min(p1.1).floor().max(0.0) as u32).min(h);
                let bx1 = (p0.0.max(p1.0).ceil().max(0.0) as u32).min(w);
                let by1 = (p0.1.max(p1.1).ceil().max(0.0) as u32).min(h);
                if bx1 > bx0 && by1 > by0 {
                    apply_mosaic_box_blur_rgba(rgba, (w, h), [bx0, by0, bx1, by1], 10);
                }
            }
            ScreenshotTool::Text => {
                let p0 = (ann.points[0].0 - ox, ann.points[0].1 - oy);
                let tx = p0.0.round() as i32;
                let ty = p0.1.round() as i32;
                #[cfg(windows)]
                let rendered = {
                    let target_max_w = ((w as i32) - tx.max(0)).max(64) as u32;
                    if let Some((tw, th, text_rgba)) = crate::platform::media_win::rasterize_text_rgba(
                        &ann.text,
                        (ann.stroke_width * 4.5).clamp(14.0, 96.0),
                        [ann.color[0], ann.color[1], ann.color[2], ann.color[3]],
                        target_max_w,
                    ) && text_rgba.len()
                        >= (tw as usize).saturating_mul(th as usize).saturating_mul(4)
                    {
                        for sy in 0..th {
                            for sx in 0..tw {
                                let sidx = ((sy as usize) * (tw as usize) + (sx as usize)) * 4;
                                let px = [
                                    text_rgba[sidx],
                                    text_rgba[sidx + 1],
                                    text_rgba[sidx + 2],
                                    text_rgba[sidx + 3],
                                ];
                                if px[3] > 0 {
                                    blend_pixel_rgba(
                                        rgba,
                                        w,
                                        h,
                                        tx + sx as i32,
                                        ty + sy as i32,
                                        px,
                                    );
                                }
                            }
                        }
                        true
                    } else {
                        false
                    }
                };
                #[cfg(not(windows))]
                let rendered = false;
                if !rendered {
                    let scale = ((ann.stroke_width * 0.75).round() as u32).clamp(2, 6);
                    draw_bitmap_text_rgba(rgba, (w, h), (tx, ty), &ann.text, scale, ann.color);
                }
            }
        }
    }
}

fn blend_pixel_rgba(rgba: &mut [u8], w: u32, h: u32, x: i32, y: i32, color: [u8; 4]) {
    if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 || color[3] == 0 {
        return;
    }
    let idx = ((y as usize) * (w as usize) + (x as usize)) * 4;
    let alpha = color[3] as f32 / 255.0;
    let inv = 1.0 - alpha;
    rgba[idx] = (color[0] as f32 * alpha + rgba[idx] as f32 * inv).round().clamp(0.0, 255.0) as u8;
    rgba[idx + 1] = (color[1] as f32 * alpha + rgba[idx + 1] as f32 * inv).round().clamp(0.0, 255.0) as u8;
    rgba[idx + 2] = (color[2] as f32 * alpha + rgba[idx + 2] as f32 * inv).round().clamp(0.0, 255.0) as u8;
    rgba[idx + 3] = rgba[idx + 3].max(color[3]);
}

fn draw_disc_rgba(rgba: &mut [u8], w: u32, h: u32, cx: f32, cy: f32, radius: f32, color: [u8; 4]) {
    let r_ceil = radius.ceil() as i32;
    let r_sq = radius * radius;
    let x_min = (cx.floor() as i32 - r_ceil).max(0);
    let x_max = (cx.ceil() as i32 + r_ceil).min(w as i32 - 1);
    let y_min = (cy.floor() as i32 - r_ceil).max(0);
    let y_max = (cy.ceil() as i32 + r_ceil).min(h as i32 - 1);
    for py in y_min..=y_max {
        let dy = py as f32 - cy;
        for px in x_min..=x_max {
            let dx = px as f32 - cx;
            if dx * dx + dy * dy <= r_sq + 0.25 {
                blend_pixel_rgba(rgba, w, h, px, py, color);
            }
        }
    }
}

fn draw_thick_line_rgba(
    rgba: &mut [u8],
    w: u32,
    h: u32,
    p0: (f32, f32),
    p1: (f32, f32),
    radius: f32,
    color: [u8; 4],
) {
    let dx = p1.0 - p0.0;
    let dy = p1.1 - p0.1;
    let dist = (dx * dx + dy * dy).sqrt();
    let step = (radius * 0.45).max(0.5);
    let steps = (dist / step).ceil().max(1.0) as usize;
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        draw_disc_rgba(rgba, w, h, p0.0 + dx * t, p0.1 + dy * t, radius, color);
    }
}

fn apply_mosaic_box_blur_rgba(
    rgba: &mut [u8],
    dims: (u32, u32),
    bounds: [u32; 4],
    cell: u32,
) {
    let (w, h) = dims;
    let [bx0, by0, bx1, by1] = bounds;
    let step = cell.max(2);
    let snapshot = rgba.to_vec();
    let mut y = by0;
    while y < by1 {
        let y_end = (y + step).min(by1).min(h);
        let mut x = bx0;
        while x < bx1 {
            let x_end = (x + step).min(bx1).min(w);
            let mut sum = [0u64; 4];
            let mut count = 0u64;
            for sy in y..y_end {
                for sx in x..x_end {
                    let idx = ((sy as usize) * (w as usize) + (sx as usize)) * 4;
                    sum[0] += u64::from(snapshot[idx]);
                    sum[1] += u64::from(snapshot[idx + 1]);
                    sum[2] += u64::from(snapshot[idx + 2]);
                    sum[3] += u64::from(snapshot[idx + 3]);
                    count += 1;
                }
            }
            if let Some(nz) = std::num::NonZeroU64::new(count) {
                let denom = nz.get();
                let avg = [
                    (sum[0] / denom) as u8,
                    (sum[1] / denom) as u8,
                    (sum[2] / denom) as u8,
                    (sum[3] / denom) as u8,
                ];
                for sy in y..y_end {
                    for sx in x..x_end {
                        let idx = ((sy as usize) * (w as usize) + (sx as usize)) * 4;
                        rgba[idx..idx + 4].copy_from_slice(&avg);
                    }
                }
            }
            x += step;
        }
        y += step;
    }
}

fn normalize_bitmap_char(ch: char) -> char {
    match ch {
        'à' | 'á' | 'ạ' | 'ả' | 'ã' | 'â' | 'ầ' | 'ấ' | 'ậ' | 'ẩ' | 'ẫ' | 'ă' | 'ằ' | 'ắ' | 'ặ' | 'ẳ' | 'ẵ' => 'a',
        'À' | 'Á' | 'Ạ' | 'Ả' | 'Ã' | 'Â' | 'Ầ' | 'Ấ' | 'Ậ' | 'Ẩ' | 'Ẫ' | 'Ă' | 'Ằ' | 'Ắ' | 'Ặ' | 'Ẳ' | 'Ẵ' => 'A',
        'è' | 'é' | 'ẹ' | 'ẻ' | 'ẽ' | 'ê' | 'ề' | 'ế' | 'ệ' | 'ể' | 'ễ' => 'e',
        'È' | 'É' | 'Ẹ' | 'Ẻ' | 'Ẽ' | 'Ê' | 'Ề' | 'Ế' | 'Ệ' | 'Ể' | 'Ễ' => 'E',
        'ì' | 'í' | 'ị' | 'ỉ' | 'ĩ' => 'i',
        'Ì' | 'Í' | 'Ị' | 'Ỉ' | 'Ĩ' => 'I',
        'ò' | 'ó' | 'ọ' | 'ỏ' | 'õ' | 'ô' | 'ồ' | 'ố' | 'ộ' | 'ổ' | 'ỗ' | 'ơ' | 'ờ' | 'ớ' | 'ợ' | 'ở' | 'ỡ' => 'o',
        'Ò' | 'Ó' | 'Ọ' | 'Ỏ' | 'Õ' | 'Ô' | 'Ồ' | 'Ố' | 'Ộ' | 'Ổ' | 'Ỗ' | 'Ơ' | 'Ờ' | 'Ớ' | 'Ợ' | 'Ở' | 'Ỡ' => 'O',
        'ù' | 'ú' | 'ụ' | 'ủ' | 'ũ' | 'ư' | 'ừ' | 'ứ' | 'ự' | 'ử' | 'ữ' => 'u',
        'Ù' | 'Ú' | 'Ụ' | 'Ủ' | 'Ũ' | 'Ư' | 'Ừ' | 'Ứ' | 'Ự' | 'Ử' | 'Ữ' => 'U',
        'ỳ' | 'ý' | 'ỵ' | 'ỷ' | 'ỹ' => 'y',
        'Ỳ' | 'Ý' | 'Ỵ' | 'Ỷ' | 'Ỹ' => 'Y',
        'đ' => 'd',
        'Đ' => 'D',
        other => other.to_ascii_uppercase(),
    }
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match normalize_bitmap_char(ch) {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '?' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x08],
        ':' => [0x00, 0x04, 0x00, 0x00, 0x04, 0x00, 0x00],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        ' ' => [0x00; 7],
        _ => [0x1F, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1F],
    }
}

fn draw_bitmap_text_rgba(
    rgba: &mut [u8],
    dims: (u32, u32),
    origin: (i32, i32),
    text: &str,
    scale: u32,
    color: [u8; 4],
) {
    let (w, h) = dims;
    let (start_x, start_y) = origin;
    let s = scale.max(1) as i32;
    let mut cx = start_x;
    let mut cy = start_y;
    for ch in text.chars() {
        if ch == '\n' {
            cx = start_x;
            cy += 9 * s;
            continue;
        }
        let rows = glyph_5x7(ch);
        for (ry, row_bits) in rows.iter().enumerate() {
            for rx in 0..5 {
                if (row_bits & (1 << (4 - rx))) != 0 {
                    for dy in 0..s {
                        for dx in 0..s {
                            blend_pixel_rgba(
                                rgba,
                                w,
                                h,
                                cx + rx * s + dx,
                                cy + (ry as i32) * s + dy,
                                color,
                            );
                        }
                    }
                }
            }
        }
        cx += 6 * s;
    }
}

pub fn decode_rgba_image(bytes: &[u8], max_dim: u32) -> Option<(usize, usize, Vec<u8>)> {
    let mut img = if let Some(mut decoder) = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()
        .and_then(|r| r.into_decoder().ok())
    {
        let orient = decoder.orientation().unwrap_or(Orientation::NoTransforms);
        let mut decoded = DynamicImage::from_decoder(decoder).ok()?;
        decoded.apply_orientation(orient);
        decoded
    } else {
        image::load_from_memory(bytes).ok()?
    };
    if img.width() > max_dim || img.height() > max_dim {
        img = img.resize(max_dim, max_dim, image::imageops::FilterType::CatmullRom);
    }
    let rgba = img.to_rgba8();
    let w = rgba.width() as usize;
    let h = rgba.height() as usize;
    Some((w, h, rgba.into_raw()))
}

pub type AnimatedFrameRgba = (Vec<u8>, u64);

pub fn decode_animated_image(
    bytes: &[u8],
    max_dim: u32,
) -> Option<(usize, usize, Vec<AnimatedFrameRgba>)> {
    let format = image::guess_format(bytes).ok();
    let raw_frames: Vec<image::Frame> = match format {
        Some(ImageFormat::Gif) => {
            let dec = image::codecs::gif::GifDecoder::new(Cursor::new(bytes)).ok()?;
            dec.into_frames()
                .take(MAX_ANIMATION_FRAMES)
                .filter_map(Result::ok)
                .collect()
        }
        Some(ImageFormat::WebP) => {
            let dec = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes)).ok()?;
            if dec.has_animation() {
                dec.into_frames()
                    .take(MAX_ANIMATION_FRAMES)
                    .filter_map(Result::ok)
                    .collect()
            } else {
                Vec::new()
            }
        }
        _ => Vec::new(),
    };

    if raw_frames.is_empty() {
        return decode_rgba_image(bytes, max_dim).map(|(w, h, rgba)| (w, h, vec![(rgba, 100)]));
    }

    let mut target_dims: Option<(usize, usize)> = None;
    let mut frames_out = Vec::with_capacity(raw_frames.len());
    let mut total_rgba_bytes = 0usize;
    for frame in raw_frames {
        let (numer, denom) = frame.delay().numer_denom_ms();
        let delay_ms = u64::from(numer)
            .checked_div(u64::from(denom.max(1)))
            .unwrap_or(100)
            .max(MIN_FRAME_DELAY_MS);
        let dyn_img = DynamicImage::ImageRgba8(frame.into_buffer());
        let resized = if dyn_img.width() > max_dim || dyn_img.height() > max_dim {
            dyn_img.resize(max_dim, max_dim, image::imageops::FilterType::CatmullRom)
        } else {
            dyn_img
        };
        let rgba_buf = match target_dims {
            None => {
                let buf = resized.to_rgba8();
                target_dims = Some((buf.width() as usize, buf.height() as usize));
                buf
            }
            Some((tw, th)) => {
                if resized.width() as usize == tw && resized.height() as usize == th {
                    resized.to_rgba8()
                } else {
                    resized
                        .resize_exact(
                            tw as u32,
                            th as u32,
                            image::imageops::FilterType::Triangle,
                        )
                        .to_rgba8()
                }
            }
        };
        let raw = rgba_buf.into_raw();
        if !frames_out.is_empty()
            && total_rgba_bytes.saturating_add(raw.len()) > MAX_ANIMATION_RGBA_BYTES
        {
            break;
        }
        total_rgba_bytes = total_rgba_bytes.saturating_add(raw.len());
        frames_out.push((raw, delay_ms));
    }

    let (w, h) = target_dims?;
    Some((w, h, frames_out))
}

pub fn color_image_from_rgba(w: usize, h: usize, rgba: &[u8]) -> ColorImage {
    ColorImage::from_rgba_unmultiplied([w, h], rgba)
}

pub fn is_image_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".png")
        || lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".webp")
        || lower.ends_with(".gif")
        || lower.ends_with(".bmp")
}

fn strip_http_scheme(url: &str) -> &str {
    url.strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url)
}

fn split_avatar_cdn_size_prefix(s: &str) -> Option<(&str, &str)> {
    let rest = s.strip_prefix('s')?;
    let (digits, tail) = rest.split_once('-')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((digits, tail))
}

fn normalize_avatar_url(url: &str) -> (&str, Option<&str>) {
    let without_scheme = strip_http_scheme(url);
    let without_query = without_scheme.split(['?', '#']).next().unwrap_or("");
    let (host, path) = match without_query.split_once('/') {
        Some((h, p)) => (h, Some(p)),
        None => (without_query, None),
    };
    let norm_host = split_avatar_cdn_size_prefix(host)
        .map(|(_, tail)| tail)
        .unwrap_or(host);
    (norm_host, path)
}

/// Extracts the CDN size prefix (`s<digits>-...`) from an avatar host label.
pub fn avatar_cdn_size(url: &str) -> Option<u32> {
    let trimmed = url.trim();
    let without_scheme = strip_http_scheme(trimmed);
    let host = without_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let first_label = host.split('.').next().unwrap_or("");
    let (digits, _) = split_avatar_cdn_size_prefix(first_label)?;
    digits.parse::<u32>().ok()
}

/// Returns `true` when two avatar URLs reference the same underlying photo across CDN size prefixes or query parameters.
pub fn avatar_urls_same_photo(a: &str, b: &str) -> bool {
    let a = a.trim();
    let b = b.trim();
    if a.is_empty() || b.is_empty() {
        return false;
    }
    normalize_avatar_url(a) == normalize_avatar_url(b)
}

/// Returns `existing` when both URLs point to the same photo and `existing` has a strictly larger CDN size; otherwise returns `incoming`.
pub fn prefer_higher_res_avatar(existing: &str, incoming: &str) -> String {
    let existing = existing.trim();
    let incoming = incoming.trim();
    if incoming.is_empty() {
        return existing.to_string();
    }
    if avatar_urls_same_photo(existing, incoming)
        && avatar_cdn_size(existing).unwrap_or(0) > avatar_cdn_size(incoming).unwrap_or(0)
    {
        existing.to_string()
    } else {
        incoming.to_string()
    }
}

fn split_http_url_parts(url: &str) -> Option<(&str, &str, &str, &str)> {
    let trimmed = url.trim();
    let scheme_len = if trimmed
        .get(..8)
        .is_some_and(|s| s.eq_ignore_ascii_case("https://"))
    {
        8
    } else if trimmed
        .get(..7)
        .is_some_and(|s| s.eq_ignore_ascii_case("http://"))
    {
        7
    } else {
        return None;
    };
    let (base, suffix) = match trimmed.find(['?', '#']) {
        Some(idx) => (&trimmed[..idx], &trimmed[idx..]),
        None => (trimmed, ""),
    };
    if base.len() <= scheme_len {
        return None;
    }
    let after_scheme = &base[scheme_len..];
    let (authority, path) = match after_scheme.find('/') {
        Some(idx) => (&after_scheme[..idx], &after_scheme[idx..]),
        None => (after_scheme, ""),
    };
    if authority.is_empty() {
        return None;
    }
    let host = authority
        .rsplit('@')
        .next()
        .unwrap_or(authority)
        .split(':')
        .next()
        .unwrap_or(authority);
    let prefix = &base[..scheme_len + authority.len()];
    Some((prefix, host, path, suffix))
}

fn is_zpc_zdn_host(host: &str) -> bool {
    const SUFFIX: &[u8] = b"zpc.zdn.vn";
    let bytes = host.as_bytes();
    if bytes.len() == SUFFIX.len() {
        return bytes.eq_ignore_ascii_case(SUFFIX);
    }
    bytes.len() > SUFFIX.len()
        && bytes[bytes.len() - SUFFIX.len()..].eq_ignore_ascii_case(SUFFIX)
        && matches!(bytes[bytes.len() - SUFFIX.len() - 1], b'.' | b'-')
}

/// Normalizes a Zalo `.jxl` photo URL (`/jxl/...` or `*.jxl`) to `.jpg` while preserving any query or fragment.
pub fn normalize_jxl_photo_url_to_jpg(url: &str) -> Option<String> {
    let trimmed = url.trim();
    let (prefix, _host, path, suffix) = split_http_url_parts(trimmed)?;
    let has_jxl_dir = path.contains("/jxl/");
    let path_bytes = path.as_bytes();
    let ends_with_jxl = path_bytes.len() >= 4
        && path_bytes[path_bytes.len() - 4..].eq_ignore_ascii_case(b".jxl");
    if !has_jxl_dir && !ends_with_jxl {
        return None;
    }
    let mut new_path = if has_jxl_dir {
        path.replace("/jxl/", "/jpg/")
    } else {
        path.to_string()
    };
    let new_bytes = new_path.as_bytes();
    if new_bytes.len() >= 4 && new_bytes[new_bytes.len() - 4..].eq_ignore_ascii_case(b".jxl") {
        let cut = new_bytes.len() - 4;
        new_path.replace_range(cut.., ".jpg");
    }
    let normalized = format!("{prefix}{new_path}{suffix}");
    (normalized != trimmed).then_some(normalized)
}

/// Strips the `/jpg/` segment from `*-zpc.zdn.vn/jpg/<id>/<hash>.jpg` URLs when present.
pub fn strip_zpc_jpg_segment(url: &str) -> Option<String> {
    let trimmed = url.trim();
    let (prefix, host, path, suffix) = split_http_url_parts(trimmed)?;
    if !is_zpc_zdn_host(host) || !path.contains("/jpg/") {
        return None;
    }
    let stripped_path = path.replacen("/jpg/", "/", 1);
    let candidate = format!("{prefix}{stripped_path}{suffix}");
    (candidate != trimmed).then_some(candidate)
}

fn zpc_jpg_to_jxl_variant(url: &str) -> Option<String> {
    let trimmed = url.trim();
    let (prefix, host, path, suffix) = split_http_url_parts(trimmed)?;
    if !is_zpc_zdn_host(host) || !path.contains("/jpg/") {
        return None;
    }
    let mut new_path = path.replacen("/jpg/", "/jxl/", 1);
    let new_bytes = new_path.as_bytes();
    if new_bytes.len() >= 4 && new_bytes[new_bytes.len() - 4..].eq_ignore_ascii_case(b".jpg") {
        let cut = new_bytes.len() - 4;
        new_path.replace_range(cut.., ".jxl");
    }
    let candidate = format!("{prefix}{new_path}{suffix}");
    (candidate != trimmed).then_some(candidate)
}

/// Returns an ordered, deduplicated list of candidate CDN URLs to try when fetching a photo.
pub fn expand_photo_url_variants(url: &str) -> Vec<String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let push_unique = |list: &mut Vec<String>, candidate: String| {
        let c = candidate.trim();
        if !c.is_empty() && !list.iter().any(|existing| existing == c) {
            list.push(c.to_string());
        }
    };

    if let Some(jpg_url) = normalize_jxl_photo_url_to_jpg(trimmed) {
        let is_zpc = split_http_url_parts(trimmed)
            .is_some_and(|(_, host, _, _)| is_zpc_zdn_host(host));
        let stripped = is_zpc
            .then(|| strip_zpc_jpg_segment(&jpg_url))
            .flatten();
        push_unique(&mut out, jpg_url);
        if let Some(stripped_url) = stripped {
            push_unique(&mut out, stripped_url);
        }
        push_unique(&mut out, trimmed.to_string());
    } else if let Some(stripped_url) = strip_zpc_jpg_segment(trimmed) {
        push_unique(&mut out, trimmed.to_string());
        push_unique(&mut out, stripped_url);
        if let Some(jxl_url) = zpc_jpg_to_jxl_variant(trimmed) {
            push_unique(&mut out, jxl_url);
        }
    } else {
        push_unique(&mut out, trimmed.to_string());
    }

    out
}

/// Collects unique non-empty fallback photo URLs across attachment fields, normalized from `.jxl` when applicable and excluding `primary`.
pub fn collect_photo_fallback_urls(att: &ParsedMessageAttachment, primary: &str) -> Vec<String> {
    let primary_trimmed = primary.trim();
    let mut out = Vec::new();
    let mut push_candidate = |candidate: &str| {
        let trimmed = candidate.trim();
        if !trimmed.is_empty()
            && trimmed != primary_trimmed
            && !out.iter().any(|existing: &String| existing == trimmed)
        {
            out.push(trimmed.to_string());
        }
    };
    for raw in [
        att.thumb_url.as_str(),
        att.url.as_str(),
        att.hd_url.as_str(),
    ] {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(normalized) = normalize_jxl_photo_url_to_jpg(trimmed) {
            push_candidate(&normalized);
        }
        push_candidate(trimmed);
    }
    out
}

fn normalize_photo_url_in_place(url: &mut String) {
    if let Some(normalized) = normalize_jxl_photo_url_to_jpg(url) {
        *url = normalized;
    }
}

pub fn format_file_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

pub fn format_short_time(ts_ms: i64) -> String {
    if ts_ms <= 0 {
        return String::new();
    }
    let Some(dt) = Local.timestamp_millis_opt(ts_ms).single() else {
        return String::new();
    };
    let now = Local::now();
    if dt.date_naive() == now.date_naive() {
        dt.format("%H:%M").to_string()
    } else if (now.date_naive() - dt.date_naive()).num_days() < 7 {
        dt.format("%d/%m").to_string()
    } else {
        dt.format("%d/%m/%y").to_string()
    }
}

pub fn format_clock_time(ts_ms: i64) -> String {
    if ts_ms <= 0 {
        return String::new();
    }
    Local
        .timestamp_millis_opt(ts_ms)
        .single()
        .map(|dt| dt.format("%H:%M").to_string())
        .unwrap_or_default()
}

pub fn format_date_divider(ts_ms: i64) -> String {
    let Some(dt) = Local.timestamp_millis_opt(ts_ms).single() else {
        return String::new();
    };
    let now = Local::now();
    let days = (now.date_naive() - dt.date_naive()).num_days();
    if days == 0 {
        "Hôm nay".to_string()
    } else if days == 1 {
        "Hôm qua".to_string()
    } else {
        dt.format("%d/%m/%Y").to_string()
    }
}

fn format_last_online_i18n_at(last_online_ms: i64, now_ms: i64, lang: &str) -> String {
    if last_online_ms <= 0 {
        return String::new();
    }
    let ts_ms = normalize_epoch_ms(last_online_ms);
    let diff_secs = ((now_ms - ts_ms) / 1000).max(0);
    if diff_secs < 60 {
        crate::i18n::tr(lang, "Truy cập vừa xong").to_string()
    } else if diff_secs < 3600 {
        format!(
            "{} {} {}",
            crate::i18n::tr(lang, "Truy cập"),
            diff_secs / 60,
            crate::i18n::tr(lang, "phút trước")
        )
    } else if diff_secs < 86_400 {
        format!(
            "{} {} {}",
            crate::i18n::tr(lang, "Truy cập"),
            diff_secs / 3600,
            crate::i18n::tr(lang, "giờ trước")
        )
    } else {
        format!(
            "{} {} {}",
            crate::i18n::tr(lang, "Truy cập"),
            diff_secs / 86_400,
            crate::i18n::tr(lang, "ngày trước")
        )
    }
}

/// Formats a relative last-active label in `lang` (`"vi"` or `"en"`).
pub fn format_last_online_i18n(last_online_ms: i64, lang: &str) -> String {
    format_last_online_i18n_at(last_online_ms, chrono::Utc::now().timestamp_millis(), lang)
}

pub fn format_last_online(last_online_ms: i64) -> String {
    format_last_online_i18n(last_online_ms, "vi")
}

/// Formats a resolved [`UserPresenceStatus`] into `(label, is_online_color)`.
pub fn format_user_presence_label(
    presence: &UserPresenceStatus,
    lang: &str,
) -> Option<(String, bool)> {
    match presence {
        UserPresenceStatus::Online {
            on_pc,
            on_web,
            user_mode,
        } => {
            let label = match *user_mode {
                USER_MODE_BUSY => crate::i18n::tr(lang, "Đang bận"),
                USER_MODE_AWAY => crate::i18n::tr(lang, "Tạm vắng"),
                _ if *on_pc => crate::i18n::tr(lang, "Đang hoạt động trên PC"),
                _ if *on_web => crate::i18n::tr(lang, "Đang hoạt động trên Web"),
                _ => crate::i18n::tr(lang, "Đang hoạt động"),
            };
            Some((label.to_string(), true))
        }
        UserPresenceStatus::LastActive(ts) => {
            let txt = format_last_online_i18n(*ts, lang);
            (!txt.is_empty()).then_some((txt, false))
        }
        UserPresenceStatus::Hidden => Some((
            crate::i18n::tr(lang, "Trạng thái truy cập ẩn").to_string(),
            false,
        )),
        UserPresenceStatus::Unknown => None,
    }
}

pub fn presence_status_color(presence: &UserPresenceStatus, pal: &ZaloPalette) -> Color32 {
    match presence {
        UserPresenceStatus::Online { user_mode, .. } => match *user_mode {
            USER_MODE_AWAY => pal.pin_amber,
            USER_MODE_BUSY => pal.danger_red,
            _ => pal.online_text,
        },
        _ => pal.text_muted,
    }
}

pub fn presence_dot_color(presence: &UserPresenceStatus, pal: &ZaloPalette) -> Option<Color32> {
    match presence {
        UserPresenceStatus::Online { user_mode, .. } => match *user_mode {
            USER_MODE_INVISIBLE => None,
            USER_MODE_AWAY => Some(pal.pin_amber),
            USER_MODE_BUSY => Some(pal.danger_red),
            _ => Some(pal.online_green),
        },
        _ => None,
    }
}

pub fn same_local_day(ts_a: i64, ts_b: i64) -> bool {
    let a = Local.timestamp_millis_opt(ts_a).single();
    let b = Local.timestamp_millis_opt(ts_b).single();
    match (a, b) {
        (Some(da), Some(db)) => da.date_naive() == db.date_naive(),
        _ => false,
    }
}

fn json_val_str(val: Option<&serde_json::Value>) -> Option<&str> {
    val.and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty())
}

fn json_val_i64(val: Option<&serde_json::Value>) -> Option<i64> {
    let v = val?;
    v.as_i64()
        .or_else(|| v.as_u64().and_then(|u| i64::try_from(u).ok()))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
}

fn json_val_u64(val: Option<&serde_json::Value>) -> Option<u64> {
    let v = val?;
    v.as_u64()
        .or_else(|| v.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
}

fn first_pos_u32_in(val: Option<&serde_json::Value>, keys: &[&str]) -> Option<u32> {
    keys.iter().find_map(|&k| {
        val.and_then(|v| v.get(k))
            .and_then(|x| json_val_u64(Some(x)))
            .filter(|&n| n > 0)
            .and_then(|n| u32::try_from(n).ok())
    })
}

fn json_val_f64(val: Option<&serde_json::Value>) -> Option<f64> {
    let v = val?;
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
}

fn json_val_id_string(val: Option<&serde_json::Value>) -> Option<String> {
    let v = val?;
    match v {
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn is_bubble_placeholder(s: &str) -> bool {
    let t = s.trim();
    t.is_empty()
        || t.eq_ignore_ascii_case("sendbubblemessage")
        || t.eq_ignore_ascii_case("[attachment]")
        || (t.starts_with("[{") && t.ends_with("}]"))
}

fn clean_bubble_text(s: String) -> String {
    if is_bubble_placeholder(&s) {
        String::new()
    } else {
        s
    }
}

fn clean_call_log_text(s: String) -> String {
    let cleaned = clean_bubble_text(s);
    if cleaned.trim().to_lowercase() == "cuộc gọi" {
        String::new()
    } else {
        cleaned
    }
}

fn is_video_filename_like(s: &str) -> bool {
    let lower = s.trim().to_ascii_lowercase();
    [".mp4", ".mov", ".mkv", ".webm", ".avi"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

fn parse_params_value(obj: Option<&serde_json::Map<String, serde_json::Value>>) -> serde_json::Value {
    obj.and_then(|m| m.get("params"))
        .and_then(|v| match v {
            serde_json::Value::String(s) => serde_json::from_str(s).ok(),
            other => Some(other.clone()),
        })
        .unwrap_or(serde_json::Value::Null)
}

fn expand_highlights_msg(
    msg_val: &serde_json::Value,
    highlights: Option<&serde_json::Value>,
) -> Option<String> {
    let raw = match msg_val {
        serde_json::Value::String(s) => s.trim().to_string(),
        serde_json::Value::Object(map) => map
            .get("vi")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                map.get("en")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| {
                map.values()
                    .find_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
            })
            .unwrap_or("")
            .to_string(),
        _ => String::new(),
    };
    if raw.is_empty() {
        return None;
    }
    let mut expanded = raw;
    if let Some(arr) = highlights.and_then(|v| v.as_array()) {
        for (idx, item) in arr.iter().enumerate().rev() {
            let replacement = match item {
                serde_json::Value::String(s) => s.trim(),
                _ => item
                    .get("dpn")
                    .or_else(|| item.get("text"))
                    .or_else(|| item.get("name"))
                    .or_else(|| item.get("title"))
                    .or_else(|| item.get("value"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or(""),
            };
            if !replacement.is_empty() {
                expanded = expanded
                    .replace(&format!("${idx}"), replacement)
                    .replace(&format!("{{{idx}}}"), replacement)
                    .replace(&format!("%{}$s", idx + 1), replacement);
            }
        }
    }
    let cleaned = expanded.split_whitespace().collect::<Vec<_>>().join(" ");
    (!is_bubble_placeholder(&cleaned)).then_some(cleaned)
}

fn select_list_action_item(arr: &[serde_json::Value]) -> Option<&serde_json::Value> {
    arr.iter()
        .find(|item| {
            item.get("type")
                .or_else(|| item.get("action"))
                .and_then(|v| v.as_str())
                .is_some_and(|t| {
                    let lower = t.trim().to_ascii_lowercase();
                    lower == "l.a.header" || lower.starts_with("l.a.header.")
                })
        })
        .or_else(|| {
            arr.iter().find(|item| {
                json_val_str(
                    item.get("title")
                        .or_else(|| item.get("description"))
                        .or_else(|| item.get("desc"))
                        .or_else(|| item.get("thumb"))
                        .or_else(|| item.get("thumbUrl"))
                        .or_else(|| item.get("href"))
                        .or_else(|| item.get("url")),
                )
                .is_some()
            })
        })
}

fn normalize_ts_ms(raw: i64) -> i64 {
    if raw <= 0 {
        0
    } else if raw < 10_000_000_000 {
        raw.saturating_mul(1000)
    } else {
        raw
    }
}

fn format_event_datetime(ts_ms: i64) -> String {
    if ts_ms <= 0 {
        return String::new();
    }
    Local
        .timestamp_millis_opt(ts_ms)
        .single()
        .map(|dt| dt.format("%d/%m/%Y %H:%M").to_string())
        .unwrap_or_default()
}

fn parse_call_duration_text(raw: &str) -> Option<u64> {
    let parts: Vec<&str> = raw.trim().split(':').collect();
    match parts.as_slice() {
        [m, s] => {
            let mins = m.parse::<u64>().ok()?;
            let secs = s.parse::<u64>().ok()?;
            Some((mins.saturating_mul(60).saturating_add(secs)).saturating_mul(1000))
        }
        [h, m, s] => {
            let hrs = h.parse::<u64>().ok()?;
            let mins = m.parse::<u64>().ok()?;
            let secs = s.parse::<u64>().ok()?;
            Some(
                hrs.saturating_mul(3600)
                    .saturating_add(mins.saturating_mul(60))
                    .saturating_add(secs)
                    .saturating_mul(1000),
            )
        }
        _ => None,
    }
}

fn json_pick_str<'a>(
    params: &'a serde_json::Value,
    obj: Option<&'a serde_json::Map<String, serde_json::Value>>,
    keys: &[&str],
) -> Option<&'a str> {
    for k in keys {
        if let Some(s) =
            json_val_str(params.get(*k)).or_else(|| obj.and_then(|m| json_val_str(m.get(*k))))
        {
            return Some(s);
        }
    }
    None
}

fn json_pick_display_string(
    params: &serde_json::Value,
    obj: Option<&serde_json::Map<String, serde_json::Value>>,
    keys: &[&str],
) -> Option<String> {
    for k in keys {
        if let Some(s) = json_val_id_string(params.get(*k))
            .or_else(|| obj.and_then(|m| json_val_id_string(m.get(*k))))
        {
            return Some(s);
        }
    }
    None
}

fn parse_bank_card_fields(
    obj: Option<&serde_json::Map<String, serde_json::Value>>,
    params_val: &serde_json::Value,
    att: &mut ParsedMessageAttachment,
) {
    att.bank_amount = json_pick_display_string(params_val, obj, &["amount"]).unwrap_or_default();
    att.bank_name = json_pick_str(params_val, obj, &["bankName", "bank_name", "shortName"])
        .unwrap_or("")
        .to_string();
    att.bank_account_name = json_pick_str(
        params_val,
        obj,
        &["nameAccBank", "holderName", "holder_name", "accountName"],
    )
    .unwrap_or("")
    .to_string();
    att.bank_account_num = json_pick_str(
        params_val,
        obj,
        &["numAccBank", "bankNumber", "bank_number", "accountNumber"],
    )
    .unwrap_or("")
    .to_string();
    att.bank_bin = json_pick_str(params_val, obj, &["binBank", "bin"])
        .unwrap_or("")
        .to_string();
    if let Some(qr) = json_pick_str(params_val, obj, &["qrCodeUrl", "qrUrl"]) {
        if att.url.is_empty() {
            att.url = qr.to_string();
        }
        if att.thumb_url.is_empty() {
            att.thumb_url = qr.to_string();
        }
    }
    if let Some(memo) = json_pick_str(params_val, obj, &["memo", "note", "description", "desc"]) {
        att.description = clean_bubble_text(memo.to_string());
    }
    if att.title.trim().is_empty() {
        att.title = if !att.bank_name.is_empty() {
            att.bank_name.clone()
        } else {
            "Thông tin chuyển khoản".to_string()
        };
    }
}

fn parse_catalog_product_fields(
    obj: Option<&serde_json::Map<String, serde_json::Value>>,
    params_val: &serde_json::Value,
    att: &mut ParsedMessageAttachment,
) {
    att.catalog_id =
        json_pick_display_string(params_val, obj, &["catalogId", "catalog_id"]).unwrap_or_default();
    att.product_id =
        json_pick_display_string(params_val, obj, &["productId", "product_id", "id"])
            .unwrap_or_default();
    att.product_price =
        json_pick_display_string(params_val, obj, &["priceStr", "formatPrice", "price"])
            .unwrap_or_default();
    if let Some(name) = json_pick_str(params_val, obj, &["productName", "name", "title"]) {
        att.title = clean_bubble_text(name.to_string());
    }
    if att.description.trim().is_empty()
        && let Some(desc) = json_pick_str(params_val, obj, &["description", "desc"])
    {
        att.description = clean_bubble_text(desc.to_string());
    }
    if att.url.is_empty()
        && let Some(link) = json_pick_str(params_val, obj, &["href", "url", "link"])
    {
        att.url = link.to_string();
    }
    if att.thumb_url.is_empty() {
        if let Some(t) = json_pick_str(params_val, obj, &["thumb", "thumbUrl", "photo", "image"]) {
            att.thumb_url = t.to_string();
        } else if let Some(first_photo) = params_val
            .get("photos")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            att.thumb_url = first_photo.to_string();
        }
    }
    if att.item_id.is_empty() {
        att.item_id = if !att.product_id.is_empty() {
            att.product_id.clone()
        } else {
            att.catalog_id.clone()
        };
    }
}

fn parse_miniapp_fields(
    obj: Option<&serde_json::Map<String, serde_json::Value>>,
    params_val: &serde_json::Value,
    att: &mut ParsedMessageAttachment,
) {
    if let Some(name) = json_pick_str(params_val, obj, &["appName", "title", "name"]) {
        att.title = clean_bubble_text(name.to_string());
    }
    if att.description.trim().is_empty()
        && let Some(desc) = json_pick_str(params_val, obj, &["description", "desc"])
    {
        att.description = clean_bubble_text(desc.to_string());
    }
    if att.url.is_empty()
        && let Some(link) = json_pick_str(params_val, obj, &["href", "url", "link"])
    {
        att.url = link.to_string();
    }
    if att.thumb_url.is_empty()
        && let Some(t) = json_pick_str(
            params_val,
            obj,
            &["thumb", "thumbUrl", "icon", "iconUrl", "banner", "image"],
        )
    {
        att.thumb_url = t.to_string();
    }
    if att.item_id.is_empty() {
        att.item_id =
            json_pick_display_string(params_val, obj, &["appId", "miniAppId", "id"])
                .unwrap_or_default();
    }
}

fn parse_zinstant_fields(
    obj: Option<&serde_json::Map<String, serde_json::Value>>,
    params_val: &serde_json::Value,
    att: &mut ParsedMessageAttachment,
) {
    if att.title.trim().is_empty()
        && let Some(t) = json_pick_str(params_val, obj, &["title", "mediaTitle", "header"])
    {
        att.title = clean_bubble_text(t.to_string());
    }
    if att.description.trim().is_empty()
        && let Some(d) = json_pick_str(params_val, obj, &["description", "desc", "body"])
    {
        att.description = clean_bubble_text(d.to_string());
    }
    if att.url.is_empty()
        && let Some(u) = json_pick_str(params_val, obj, &["href", "url", "link"])
    {
        att.url = u.to_string();
    }
    if att.thumb_url.is_empty()
        && let Some(t) = json_pick_str(params_val, obj, &["thumb", "thumbUrl", "banner", "image"])
    {
        att.thumb_url = t.to_string();
    }
    if att.item_id.is_empty() {
        att.item_id =
            json_pick_display_string(params_val, obj, &["zinstantId", "actionId", "id"])
                .unwrap_or_default();
    }
}

fn parse_oa_fields(
    obj: Option<&serde_json::Map<String, serde_json::Value>>,
    params_val: &serde_json::Value,
    att: &mut ParsedMessageAttachment,
) {
    if att.title.trim().is_empty()
        && let Some(t) = json_pick_str(params_val, obj, &["title", "header", "oaName", "name"])
    {
        att.title = clean_bubble_text(t.to_string());
    }
    if att.description.trim().is_empty()
        && let Some(d) = json_pick_str(
            params_val,
            obj,
            &["description", "desc", "content", "body", "subTitle"],
        )
    {
        att.description = clean_bubble_text(d.to_string());
    }
    if att.url.is_empty()
        && let Some(u) = json_pick_str(params_val, obj, &["href", "url", "link"])
    {
        att.url = u.to_string();
    }
    if att.thumb_url.is_empty()
        && let Some(t) = json_pick_str(
            params_val,
            obj,
            &["thumb", "thumbUrl", "banner", "image", "avatar"],
        )
    {
        att.thumb_url = t.to_string();
    }
    if att.contact_uid.is_empty() {
        att.contact_uid =
            json_pick_display_string(params_val, obj, &["oaid", "oaId"]).unwrap_or_default();
    }
    if att.item_id.is_empty() {
        att.item_id =
            json_pick_display_string(params_val, obj, &["templateId", "orderId", "id"])
                .unwrap_or_default();
    }
}

fn parse_recommended_call_log(
    action_lower: &str,
    params_val: &serde_json::Value,
    att: &mut ParsedMessageAttachment,
) {
    let call_type_val = params_val.get("callType").or_else(|| params_val.get("type"));
    let is_video = params_val
        .get("isVideo")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
        || json_val_i64(params_val.get("calltype")) == Some(1)
        || matches!(json_val_i64(call_type_val), Some(1 | 2))
        || json_val_str(call_type_val).is_some_and(|s| s.eq_ignore_ascii_case("video"))
        || action_lower.contains("video");

    let is_caller: Option<bool> = params_val.get("isCaller").and_then(|v| match v {
        serde_json::Value::Bool(b) => Some(*b),
        serde_json::Value::Number(n) => n
            .as_i64()
            .map(|x| x != 0)
            .or_else(|| n.as_u64().map(|x| x != 0)),
        serde_json::Value::String(s) => match s.trim() {
            "1" => Some(true),
            "0" => Some(false),
            t if t.eq_ignore_ascii_case("true") => Some(true),
            t if t.eq_ignore_ascii_case("false") => Some(false),
            _ => None,
        },
        _ => None,
    });
    let reason = json_val_i64(params_val.get("reason"));

    if let Some(ms) = json_val_u64(params_val.get("durationMs")) {
        att.duration_ms = ms;
    } else if let Some(raw_dur) = json_val_u64(
        params_val
            .get("duration")
            .or_else(|| params_val.get("callDuration")),
    ) {
        att.duration_ms = if raw_dur == 0 {
            0
        } else if raw_dur < 86_400 {
            raw_dur.saturating_mul(1000)
        } else {
            raw_dur
        };
    } else if let Some(dur_text) = json_val_str(
        params_val
            .get("duration")
            .or_else(|| params_val.get("callDuration")),
    ) && let Some(ms) = parse_call_duration_text(dur_text)
    {
        att.duration_ms = ms;
    }

    let is_misscall = action_lower.ends_with(".misscall") || action_lower == "misscall";
    let (kind_label, reason_subtitle) =
        if action_lower.ends_with(".missgroupcall") || action_lower == "missgroupcall" {
            (
                if is_video {
                    "Cuộc gọi video nhóm nhỡ"
                } else {
                    "Cuộc gọi nhóm nhỡ"
                },
                Some("Không có phản hồi"),
            )
        } else if is_misscall {
            if is_caller == Some(true) && matches!(reason, Some(4 | 5)) {
                (
                    if is_video {
                        "Cuộc gọi video đi"
                    } else {
                        "Cuộc gọi thoại đi"
                    },
                    Some("Bạn đã hủy"),
                )
            } else if is_caller == Some(true) && reason == Some(1) {
                (
                    if is_video {
                        "Cuộc gọi video đi"
                    } else {
                        "Cuộc gọi thoại đi"
                    },
                    Some("Người nhận bận"),
                )
            } else if is_caller == Some(true) && reason == Some(3) {
                (
                    if is_video {
                        "Cuộc gọi video đi"
                    } else {
                        "Cuộc gọi thoại đi"
                    },
                    Some("Người nhận từ chối"),
                )
            } else if is_caller == Some(false) && reason == Some(3) {
                (
                    if is_video {
                        "Cuộc gọi video đến"
                    } else {
                        "Cuộc gọi thoại đến"
                    },
                    Some("Bạn đã từ chối"),
                )
            } else {
                let sub = if is_caller == Some(false) && reason == Some(2) {
                    "Bạn bị nhỡ"
                } else {
                    "Không có phản hồi"
                };
                (
                    if is_video {
                        "Cuộc gọi video nhỡ"
                    } else {
                        "Cuộc gọi thoại nhỡ"
                    },
                    Some(sub),
                )
            }
        } else if action_lower.ends_with(".groupcall") || action_lower == "groupcall" {
            (
                if is_video {
                    "Cuộc gọi video nhóm"
                } else {
                    "Cuộc gọi nhóm"
                },
                None,
            )
        } else if action_lower.ends_with(".calling") {
            (
                if is_video {
                    "Cuộc gọi video đi"
                } else {
                    "Cuộc gọi thoại đi"
                },
                None,
            )
        } else if action_lower.ends_with(".receivecall") {
            (
                if is_video {
                    "Cuộc gọi video đến"
                } else {
                    "Cuộc gọi thoại đến"
                },
                None,
            )
        } else if att.duration_ms > 0 {
            (
                if is_video {
                    "Cuộc gọi video"
                } else {
                    "Cuộc gọi thoại"
                },
                None,
            )
        } else {
            let sub = match reason {
                Some(1) => Some("Người nhận bận"),
                Some(2) if is_caller == Some(false) => Some("Bạn bị nhỡ"),
                Some(3) => Some(if is_caller == Some(false) {
                    "Bạn đã từ chối"
                } else {
                    "Người nhận từ chối"
                }),
                Some(4 | 5) => Some(if is_caller == Some(true) {
                    "Bạn đã hủy"
                } else {
                    "Cuộc gọi nhỡ"
                }),
                _ => None,
            };
            (
                if is_video {
                    "Cuộc gọi video đã kết thúc"
                } else {
                    "Cuộc gọi đã kết thúc"
                },
                sub,
            )
        };

    att.title = clean_call_log_text(std::mem::take(&mut att.title));
    if att.title.trim().is_empty() {
        att.title = kind_label.to_string();
    }

    att.description = clean_call_log_text(std::mem::take(&mut att.description));
    if att.description.trim().is_empty() {
        if att.duration_ms > 0 {
            let total_secs = att.duration_ms / 1000;
            att.description = format!("Thời lượng {:02}:{:02}", total_secs / 60, total_secs % 60);
        } else if let Some(sub) = reason_subtitle {
            att.description = sub.to_string();
        }
    }
}

fn parse_recommended_attachment(
    action: &str,
    obj: Option<&serde_json::Map<String, serde_json::Value>>,
    params_val: &serde_json::Value,
    att: &mut ParsedMessageAttachment,
) -> AttachmentRenderKind {
    let action_lower = action.trim().to_ascii_lowercase();
    let suffix = action_lower
        .strip_prefix("recommened.")
        .or_else(|| action_lower.strip_prefix("recommender."));

    match suffix {
        Some(
            "misscall" | "calling" | "calltime" | "receivecall" | "call" | "groupcall"
            | "missgroupcall",
        ) => {
            parse_recommended_call_log(&action_lower, params_val, att);
            AttachmentRenderKind::CallLog
        }
        Some("miniapp") => {
            parse_miniapp_fields(obj, params_val, att);
            AttachmentRenderKind::MiniApp
        }
        Some("product") => {
            parse_catalog_product_fields(obj, params_val, att);
            AttachmentRenderKind::CatalogProduct
        }
        Some("user" | "vip" | "oa" | "userinfo") => {
            if let Some(dname) = json_val_str(params_val.get("dName"))
                .or_else(|| json_val_str(params_val.get("displayName")))
                .or_else(|| json_val_str(params_val.get("name")))
                .or_else(|| json_val_str(params_val.get("oaName")))
            {
                att.title = dname.to_string();
            } else {
                att.title = clean_bubble_text(std::mem::take(&mut att.title));
            }
            att.description = clean_bubble_text(std::mem::take(&mut att.description));
            if att.contact_uid.is_empty()
                && let Some(uid) = json_val_id_string(
                    params_val
                        .get("oaid")
                        .or_else(|| params_val.get("oaId")),
                )
            {
                att.contact_uid = uid;
            }
            if att.contact_avatar.is_empty()
                && let Some(avt) = json_val_str(params_val.get("avatar_120"))
            {
                att.contact_avatar = avt.to_string();
            }
            AttachmentRenderKind::ContactCard
        }
        Some("group") => {
            if let Some(gname) = json_val_str(params_val.get("groupName"))
                .or_else(|| json_val_str(params_val.get("dName")))
                .or_else(|| json_val_str(params_val.get("name")))
                .or_else(|| json_val_str(params_val.get("title")))
            {
                att.title = gname.to_string();
            } else {
                att.title = clean_bubble_text(std::mem::take(&mut att.title));
            }
            if att.url.is_empty()
                && let Some(link) = json_val_str(
                    params_val
                        .get("link")
                        .or_else(|| params_val.get("href"))
                        .or_else(|| params_val.get("url"))
                        .or_else(|| params_val.get("qrCodeUrl")),
                )
            {
                att.url = link.to_string();
            }
            if att.thumb_url.is_empty()
                && let Some(avt) = json_val_str(
                    params_val
                        .get("avt")
                        .or_else(|| params_val.get("avatar"))
                        .or_else(|| params_val.get("thumb")),
                )
            {
                att.thumb_url = avt.to_string();
            }
            if let Some(count) = json_val_u64(
                params_val
                    .get("totalMember")
                    .or_else(|| params_val.get("memberCount"))
                    .or_else(|| params_val.get("numMember"))
                    .or_else(|| params_val.get("total")),
            ) {
                att.member_count = count;
            }
            att.description = clean_bubble_text(std::mem::take(&mut att.description));
            if att.description.is_empty() && att.member_count > 0 {
                att.description = format!("{} thành viên", att.member_count);
            }
            AttachmentRenderKind::GroupInviteCard
        }
        Some("stickerset") => {
            if let Some(pack_name) = json_val_str(
                params_val
                    .get("name")
                    .or_else(|| params_val.get("title")),
            ) {
                att.title = pack_name.to_string();
            } else {
                att.title = clean_bubble_text(std::mem::take(&mut att.title));
            }
            att.description = clean_bubble_text(std::mem::take(&mut att.description));
            if att.sticker_cate_id == 0
                && let Some(cid) = json_val_i64(
                    params_val
                        .get("cateId")
                        .or_else(|| params_val.get("catId"))
                        .or_else(|| params_val.get("packId"))
                        .or_else(|| params_val.get("id"))
                        .or_else(|| obj.and_then(|m| m.get("id"))),
                )
            {
                att.sticker_cate_id = cid;
            }
            if att.item_id.is_empty() {
                att.item_id = json_val_id_string(
                    params_val
                        .get("cateId")
                        .or_else(|| params_val.get("packId"))
                        .or_else(|| params_val.get("id")),
                )
                .unwrap_or_default();
            }
            if att.thumb_url.is_empty()
                && let Some(icon) = json_val_str(
                    params_val
                        .get("iconUrl")
                        .or_else(|| params_val.get("thumb")),
                )
            {
                att.thumb_url = icon.to_string();
            }
            if att.url.is_empty()
                && let Some(link) = json_val_str(
                    params_val
                        .get("href")
                        .or_else(|| params_val.get("url")),
                )
            {
                att.url = link.to_string();
            }
            AttachmentRenderKind::StickerPackCard
        }
        Some("link") => {
            if att.url.is_empty()
                && let Some(link) = json_val_str(
                    params_val
                        .get("href")
                        .or_else(|| params_val.get("url"))
                        .or_else(|| params_val.get("link")),
                )
            {
                att.url = link.to_string();
            }
            att.title = clean_bubble_text(std::mem::take(&mut att.title));
            if (att.title.trim().is_empty() || att.title.trim() == att.url.trim())
                && let Some(media_title) = json_val_str(
                    params_val
                        .get("mediaTitle")
                        .or_else(|| params_val.get("title")),
                )
            {
                att.title = media_title.to_string();
            }
            att.description = clean_bubble_text(std::mem::take(&mut att.description));
            if att.description.trim().is_empty()
                && let Some(desc) = json_val_str(
                    params_val
                        .get("desc")
                        .or_else(|| params_val.get("description")),
                )
            {
                att.description = desc.to_string();
            }
            AttachmentRenderKind::Link
        }
        _ => {
            att.title = clean_bubble_text(std::mem::take(&mut att.title));
            att.description = clean_bubble_text(std::mem::take(&mut att.description));
            if !att.url.is_empty() {
                if (att.title.trim().is_empty() || att.title.trim() == att.url.trim())
                    && let Some(media_title) = json_val_str(params_val.get("mediaTitle"))
                {
                    att.title = media_title.to_string();
                }
                AttachmentRenderKind::Link
            } else {
                AttachmentRenderKind::SystemOrOther
            }
        }
    }
}

fn json_has_forward_flag(val: &serde_json::Value) -> bool {
    if val
        .get("isForward")
        .or_else(|| val.get("forwarded"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return true;
    }
    if val.get("fw").is_some_and(|v| !v.is_null())
        || val.get("fwLvl").is_some_and(|v| !v.is_null())
    {
        return true;
    }
    if let Some(r) = val.get("reference") {
        let parsed = match r {
            serde_json::Value::String(s) => serde_json::from_str::<serde_json::Value>(s).ok(),
            other if !other.is_null() => Some(other.clone()),
            _ => None,
        };
        if let Some(rv) = parsed
            && (rv.get("type").and_then(|v| v.as_i64()) == Some(3)
                || rv.get("fwLvl").is_some_and(|v| !v.is_null())
                || rv
                    .get("id")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.is_empty()))
        {
            return true;
        }
    }
    false
}

fn extra_json_has_forward_flag(extra_val: &serde_json::Value) -> bool {
    if json_has_forward_flag(extra_val) {
        return true;
    }
    for key in ["propertyExt", "paramsExt", "decorLog"] {
        if let Some(sub) = extra_val.get(key) {
            if json_has_forward_flag(sub) {
                return true;
            }
            if let Some(meta) = sub.get("metaData")
                && json_has_forward_flag(meta)
            {
                return true;
            }
        }
    }
    false
}

fn account_badges_from_value(val: &serde_json::Value) -> (bool, bool) {
    let mut oa_verified = false;
    let mut is_bot = false;
    let oa = val
        .get("oaInfo")
        .or_else(|| val.get("propertyExt").and_then(|p| p.get("oaInfo")));
    if let Some(o) = oa {
        if o.get("isVerified").and_then(|v| v.as_bool()).unwrap_or(false)
            || o.get("verified").and_then(|v| v.as_bool()).unwrap_or(false)
        {
            oa_verified = true;
        }
        if let Some(t) = o
            .get("accountType")
            .or_else(|| o.get("account_type"))
            .and_then(|v| v.as_i64())
        {
            if zalo_proto::models::is_oa_verified_type(t as i32) {
                oa_verified = true;
            }
            if zalo_proto::models::is_zalo_bot_type(t as i32) {
                is_bot = true;
            }
        }
    }
    if let Some(t) = val
        .get("accountType")
        .or_else(|| val.get("account_type"))
        .or_else(|| val.get("propertyExt").and_then(|p| p.get("accountType")))
        .and_then(|v| v.as_i64())
    {
        if zalo_proto::models::is_oa_verified_type(t as i32) {
            oa_verified = true;
        }
        if zalo_proto::models::is_zalo_bot_type(t as i32) {
            is_bot = true;
        }
    }
    (oa_verified, is_bot)
}

fn has_non_empty_json_display(val: &serde_json::Value, keys: &[&str]) -> bool {
    keys.iter().any(|k| {
        val.get(*k).is_some_and(|x| {
            x.as_str()
                .map(str::trim)
                .is_some_and(|s| !s.is_empty() && !is_bubble_placeholder(s))
                || x.as_i64().is_some()
        })
    })
}

fn has_bank_transfer_card_data(
    msg_type: &str,
    obj: Option<&serde_json::Map<String, serde_json::Value>>,
    params_val: &serde_json::Value,
) -> bool {
    let Some(obj_map) = obj else {
        return false;
    };
    let has_in = |keys: &[&str]| -> bool {
        keys.iter().any(|k| {
            params_val
                .get(*k)
                .or_else(|| obj_map.get(*k))
                .is_some_and(|v| {
                    v.as_str().map(str::trim).is_some_and(|s| !s.is_empty())
                        || v.as_i64().is_some()
                })
        })
    };
    let has_account = has_in(&["numAccBank", "bankNumber", "bank_number", "accountNumber"]);
    let has_bin = has_in(&["binBank", "bin"]);
    has_account || (has_bin && msg_type.contains("transfer"))
}

fn zinstant_item_has_action(item: &serde_json::Value, check_child_prefix: bool) -> bool {
    let has_label = has_non_empty_json_display(item, &["title", "text", "label", "name"]);
    if !has_label {
        return false;
    }
    let has_href = has_non_empty_json_display(item, &["href", "url", "link"]);
    let has_qd = has_non_empty_json_display(item, &["queryData", "query_data", "data"]);
    let has_phone = has_non_empty_json_display(item, &["phone", "tel", "phoneNumber"]);
    let action_type = item
        .get("action")
        .or_else(|| item.get("type"))
        .or_else(|| item.get("actionType"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if check_child_prefix {
        has_href || has_qd || has_phone || action_type.starts_with("l.a.child.")
    } else {
        has_href
            || has_qd
            || has_phone
            || !action_type.is_empty()
            || (action_type == "oa.open.phone"
                && has_non_empty_json_display(item, &["payload", "value"]))
    }
}

fn zinstant_kv_non_empty(src: &serde_json::Value) -> bool {
    ["rows", "fields", "detail", "table"].iter().any(|key| {
        src.get(*key).and_then(|v| v.as_array()).is_some_and(|arr| {
            arr.iter().any(|item| {
                has_non_empty_json_display(item, &["key", "label", "title", "name"])
                    || has_non_empty_json_display(item, &["value", "val", "text", "content"])
            })
        })
    })
}

fn has_zinstant_card_data(
    msg_type: &str,
    val: &serde_json::Value,
    obj: Option<&serde_json::Map<String, serde_json::Value>>,
    params_val: &serde_json::Value,
) -> bool {
    if msg_type == "chat.ecard" {
        return false;
    }
    let is_zinstant_type = matches!(
        msg_type,
        "chat.list.action" | "chat.webcontent" | "chat.webcontent.v2" | "webcontent" | "zinstant"
            | "chat.zinstant"
    ) || msg_type.starts_with("oa.");

    if let Some(arr) = val.as_array() {
        if msg_type != "chat.list.action" && !is_zinstant_type {
            return false;
        }
        let item_type_lower = |item: &serde_json::Value| -> String {
            item.get("type")
                .or_else(|| item.get("action"))
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default()
        };
        let header_idx = arr
            .iter()
            .position(|item| {
                let t = item_type_lower(item);
                t == "l.a.header" || t.starts_with("l.a.header.")
            })
            .or_else(|| {
                arr.iter().position(|item| {
                    let t = item_type_lower(item);
                    !t.starts_with("l.a.child.")
                        && has_non_empty_json_display(
                            item,
                            &["title", "description", "desc", "thumb", "thumbUrl", "href", "url"],
                        )
                })
            });
        let has_header_content = header_idx.is_some_and(|idx| {
            let h_item = &arr[idx];
            let h_params = h_item
                .get("params")
                .and_then(|v| match v {
                    serde_json::Value::String(s) => serde_json::from_str::<serde_json::Value>(s).ok(),
                    other => Some(other.clone()),
                })
                .unwrap_or(serde_json::Value::Null);
            let keys = [
                "title",
                "mediaTitle",
                "header",
                "description",
                "desc",
                "body",
                "subtitle",
                "thumb",
                "thumbUrl",
                "banner",
                "image",
                "href",
                "url",
                "link",
            ];
            has_non_empty_json_display(&h_params, &keys) || has_non_empty_json_display(h_item, &keys)
        });
        let has_actions = arr.iter().enumerate().any(|(idx, item)| {
            if Some(idx) == header_idx {
                return false;
            }
            let item_params = item
                .get("params")
                .and_then(|v| match v {
                    serde_json::Value::String(s) => serde_json::from_str::<serde_json::Value>(s).ok(),
                    other => Some(other.clone()),
                })
                .unwrap_or(serde_json::Value::Null);
            zinstant_item_has_action(&item_params, true) || zinstant_item_has_action(item, true)
        });
        return has_header_content || has_actions;
    }

    let Some(obj_map) = obj else {
        return false;
    };
    let has_action_fields = params_val.get("buttons").is_some()
        || params_val.get("actions").is_some()
        || params_val.get("actionList").is_some()
        || params_val.get("queryData").is_some()
        || params_val.get("rows").is_some()
        || params_val.get("fields").is_some()
        || params_val.get("elements").is_some()
        || params_val.get("cards").is_some()
        || params_val.get("customMsg").is_some()
        || obj_map.get("buttons").is_some()
        || obj_map.get("actions").is_some();
    if !is_zinstant_type && !has_action_fields {
        return false;
    }

    let custom_msg_non_empty = params_val
        .pointer("/customMsg/msg")
        .or_else(|| val.pointer("/customMsg/msg"))
        .and_then(|m| {
            let hl = params_val
                .pointer("/customMsg/highLightsV2")
                .or_else(|| val.pointer("/customMsg/highLightsV2"))
                .or_else(|| params_val.get("highLightsV2"));
            expand_highlights_msg(m, hl)
        })
        .is_some();
    let has_basic = custom_msg_non_empty
        || has_non_empty_json_display(
            params_val,
            &[
                "title",
                "mediaTitle",
                "header",
                "description",
                "desc",
                "body",
                "thumb",
                "thumbUrl",
                "banner",
                "image",
                "href",
                "url",
                "link",
            ],
        )
        || has_non_empty_json_display(
            val,
            &["title", "description", "desc", "thumb", "thumbUrl", "href", "url"],
        )
        || ["pcItem", "item"].iter().any(|k| {
            params_val.get(*k).is_some_and(|p| {
                has_non_empty_json_display(
                    p,
                    &[
                        "title",
                        "mediaTitle",
                        "name",
                        "description",
                        "desc",
                        "subtitle",
                        "thumb",
                        "thumbUrl",
                        "image",
                        "banner",
                        "data_url",
                    ],
                )
            })
        })
        || params_val
            .pointer("/pcItem/data_url")
            .or_else(|| params_val.pointer("/item/data_url"))
            .or_else(|| val.pointer("/pcItem/data_url"))
            .or_else(|| val.pointer("/item/data_url"))
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty());

    let has_actions = ["buttons", "actions", "actionList"].iter().any(|key| {
        params_val
            .get(*key)
            .or_else(|| val.get(*key))
            .and_then(|v| v.as_array())
            .is_some_and(|arr| arr.iter().any(|it| zinstant_item_has_action(it, false)))
    }) || params_val
        .get("queryData")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.trim().is_empty())
        || params_val
            .get("items")
            .and_then(|v| v.as_array())
            .is_some_and(|arr| arr.iter().any(|it| zinstant_item_has_action(it, false)));

    let has_kv = zinstant_kv_non_empty(params_val) || zinstant_kv_non_empty(val);
    let has_carousel = ["elements", "cards", "items"].iter().any(|key| {
        params_val
            .get(*key)
            .or_else(|| obj_map.get(*key))
            .and_then(|v| v.as_array())
            .is_some_and(|arr| {
                arr.iter().any(|entry| {
                    has_non_empty_json_display(
                        entry,
                        &[
                            "title",
                            "mediaTitle",
                            "name",
                            "header",
                            "description",
                            "desc",
                            "subtitle",
                            "body",
                            "thumb",
                            "thumbUrl",
                            "banner",
                            "image",
                        ],
                    ) || zinstant_kv_non_empty(entry)
                        || ["buttons", "actions", "actionList"].iter().any(|ak| {
                            entry
                                .get(*ak)
                                .and_then(|v| v.as_array())
                                .is_some_and(|a| a.iter().any(|it| zinstant_item_has_action(it, false)))
                        })
                })
            })
    });

    has_basic || has_actions || has_kv || has_carousel
}

fn populate_extra_metadata_from_val(extra_val: &serde_json::Value, att: &mut ParsedMessageAttachment) {
    if !extra_val.is_null() {
        att.urgency = json_val_i64(extra_val.get("urgency")).unwrap_or(0) as i32;
        if extra_json_has_forward_flag(extra_val) {
            att.is_forwarded = true;
        }
        let (oa, bot) = account_badges_from_value(extra_val);
        att.sender_oa_verified |= oa;
        att.sender_zalo_bot |= bot;
    }
}

fn populate_early_extra_metadata(msg: &DbMessage, att: &mut ParsedMessageAttachment) {
    if msg.extra_json.trim().is_empty() {
        return;
    }
    if let Ok(extra_val) = serde_json::from_str::<serde_json::Value>(&msg.extra_json) {
        populate_extra_metadata_from_val(&extra_val, att);
    }
}

pub fn parse_message_attachment(msg: &DbMessage) -> ParsedMessageAttachment {
    if msg.msg_type == "chat.undo" {
        let mut att = ParsedMessageAttachment {
            kind: AttachmentRenderKind::Text,
            title: "Tin nhắn đã được thu hồi".to_string(),
            ..Default::default()
        };
        populate_early_extra_metadata(msg, &mut att);
        return att;
    }

    if matches!(msg.msg_type.as_str(), "chat.delete" | "chat.delete.everyone") || msg.is_deleted {
        let mut att = ParsedMessageAttachment {
            kind: AttachmentRenderKind::Deleted,
            title: "Tin nhắn đã bị xóa".to_string(),
            is_deleted: true,
            ..Default::default()
        };
        populate_early_extra_metadata(msg, &mut att);
        return att;
    }

    if matches!(msg.msg_type.as_str(), "chat.e2ee" | "group.e2ee") {
        let mut att = ParsedMessageAttachment {
            kind: AttachmentRenderKind::SystemOrOther,
            title: "Tin nhắn được mã hóa đầu cuối".to_string(),
            ..Default::default()
        };
        populate_early_extra_metadata(msg, &mut att);
        return att;
    }

    let val: serde_json::Value = if msg.content_json.trim().is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_str(&msg.content_json).unwrap_or(serde_json::Value::Null)
    };

    if let Some(s) = val.as_str() {
        let mut att = ParsedMessageAttachment {
            kind: AttachmentRenderKind::Text,
            title: s.to_string(),
            ..Default::default()
        };
        populate_early_extra_metadata(msg, &mut att);
        return att;
    }

    let extra_val: serde_json::Value = if msg.extra_json.trim().is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_str(&msg.extra_json).unwrap_or(serde_json::Value::Null)
    };
    let obj = val.as_object();
    let params_val = parse_params_value(obj);
    let title = obj
        .and_then(|m| json_val_str(m.get("title")))
        .filter(|s| !is_bubble_placeholder(s))
        .or_else(|| json_pick_str(&params_val, obj, &["fileName"]))
        .or_else(|| {
            is_bubble_placeholder(&msg.content_text)
                .then(|| json_val_str(params_val.get("title")))
                .flatten()
                .filter(|s| !is_bubble_placeholder(s))
        })
        .unwrap_or(&msg.content_text)
        .to_string();
    let description = obj
        .and_then(|m| json_val_str(m.get("description").or_else(|| m.get("desc"))))
        .unwrap_or("")
        .to_string();
    let is_photo_msg_type = msg.msg_type == "chat.photo"
        || msg.msg_type == "chat.doodle"
        || msg.msg_type.contains("photo");
    let mut href = obj
        .and_then(|m| json_val_str(m.get("href")))
        .or_else(|| {
            json_pick_str(
                &params_val,
                obj,
                &[
                    "normalUrl",
                    "rawUrl",
                    "oriUrl",
                    "fileUrl",
                    "videoUrl",
                    "voiceUrl",
                    "m4aUrl",
                    "hdUrl",
                ],
            )
        })
        .unwrap_or("")
        .to_string();
    let mut thumb = obj
        .and_then(|m| json_val_str(m.get("thumb")).or_else(|| json_val_str(m.get("thumbUrl"))))
        .or_else(|| json_val_str(params_val.get("thumb")))
        .or_else(|| json_val_str(params_val.get("thumbUrl")))
        .unwrap_or("")
        .to_string();

    let mut hd_url = json_pick_str(&params_val, obj, &["hd", "hdUrl", "oriUrl", "rawUrl"])
        .unwrap_or(&href)
        .to_string();

    if is_photo_msg_type {
        normalize_photo_url_in_place(&mut href);
        normalize_photo_url_in_place(&mut thumb);
        normalize_photo_url_in_place(&mut hd_url);
    }

    let file_size = [
        params_val.get("fileSize"),
        params_val.get("size"),
        params_val.get("totalSize"),
        obj.and_then(|m| m.get("fileSize")),
        obj.and_then(|m| m.get("size")),
        obj.and_then(|m| m.get("totalSize")),
    ]
    .into_iter()
    .flatten()
    .find_map(|v| json_val_u64(Some(v)))
    .unwrap_or(0);
    let file_ext = json_pick_str(&params_val, obj, &["fileExt", "extension"])
        .unwrap_or("")
        .to_string();
    let sticker_id = json_val_i64(
        obj.and_then(|m| {
            m.get("id")
                .or_else(|| m.get("stickerId"))
                .or_else(|| m.get("sticker_id"))
        })
        .or_else(|| {
            params_val
                .get("stickerId")
                .or_else(|| params_val.get("sticker_id"))
                .or_else(|| params_val.get("id"))
        }),
    )
    .unwrap_or(0);
    let sticker_cate_id = json_val_i64(
        obj.and_then(|m| {
            m.get("catId")
                .or_else(|| m.get("cateId"))
                .or_else(|| m.get("cate_id"))
                .or_else(|| m.get("cat_id"))
        })
        .or_else(|| {
            params_val
                .get("cateId")
                .or_else(|| params_val.get("catId"))
                .or_else(|| params_val.get("cate_id"))
                .or_else(|| params_val.get("cat_id"))
        }),
    )
    .unwrap_or(0);
    let mut width = first_pos_u32_in(
        Some(&params_val),
        &[
            "width",
            "oriWidth",
            "video_width",
            "videoWidth",
            "video_original_width",
            "thumb_width",
            "thumbWidth",
        ],
    )
    .or_else(|| {
        first_pos_u32_in(
            Some(&val),
            &["width", "oriWidth", "video_width", "videoWidth"],
        )
    })
    .unwrap_or(0);
    let mut height = first_pos_u32_in(
        Some(&params_val),
        &[
            "height",
            "oriHeight",
            "video_height",
            "videoHeight",
            "video_original_height",
            "thumb_height",
            "thumbHeight",
        ],
    )
    .or_else(|| {
        first_pos_u32_in(
            Some(&val),
            &["height", "oriHeight", "video_height", "videoHeight"],
        )
    })
    .unwrap_or(0);

    let raw_rot = json_val_i64(
        params_val
            .get("video_rotation")
            .or_else(|| params_val.get("videoRotation"))
            .or_else(|| {
                obj.and_then(|m| m.get("video_rotation").or_else(|| m.get("videoRotation")))
            }),
    )
    .unwrap_or(0);
    let rot = ((raw_rot % 360) + 360) % 360;
    if matches!(
        msg.msg_type.as_str(),
        "chat.video.msg" | "chat.video.live.msg"
    ) && matches!(rot, 90 | 270)
        && width > 0
        && height > 0
    {
        std::mem::swap(&mut width, &mut height);
    }

    let duration_ms = json_val_u64(params_val.get("duration"))
        .or_else(|| json_val_u64(params_val.get("durationMs")))
        .or_else(|| json_val_u64(obj.and_then(|m| m.get("duration"))))
        .unwrap_or(0);

    let parsed_prop_ext = extra_val.get("propertyExt").and_then(|v| match v {
        serde_json::Value::String(raw) => serde_json::from_str::<serde_json::Value>(raw).ok(),
        _ => None,
    });
    let prop_ext = parsed_prop_ext
        .as_ref()
        .or_else(|| extra_val.get("propertyExt"))
        .unwrap_or(&extra_val);
    let group_media_ext = prop_ext
        .get("groupMediaMsg")
        .or_else(|| extra_val.get("groupMediaMsg"));

    let raw_group_layout_id = json_val_i64(params_val.get("group_layout_id"))
        .or_else(|| json_val_i64(params_val.get("groupLayoutId")))
        .or_else(|| json_val_i64(obj.and_then(|m| m.get("group_layout_id"))))
        .or_else(|| json_val_i64(obj.and_then(|m| m.get("groupLayoutId"))))
        .or_else(|| json_val_i64(group_media_ext.and_then(|g| g.get("group_layout_id"))))
        .or_else(|| json_val_i64(group_media_ext.and_then(|g| g.get("groupLayoutId"))))
        .or_else(|| json_val_i64(prop_ext.get("group_layout_id")))
        .or_else(|| json_val_i64(prop_ext.get("groupLayoutId")))
        .unwrap_or(0);

    let total_in_group = json_val_u64(params_val.get("total_item_in_group"))
        .or_else(|| json_val_u64(params_val.get("totalItemInGroup")))
        .or_else(|| json_val_u64(params_val.get("totalImageInGroup")))
        .or_else(|| json_val_u64(obj.and_then(|m| m.get("total_item_in_group"))))
        .or_else(|| json_val_u64(obj.and_then(|m| m.get("totalItemInGroup"))))
        .or_else(|| json_val_u64(group_media_ext.and_then(|g| g.get("total_item_in_group"))))
        .or_else(|| json_val_u64(group_media_ext.and_then(|g| g.get("totalItemInGroup"))))
        .or_else(|| json_val_u64(prop_ext.get("total_item_in_group")))
        .or_else(|| json_val_u64(prop_ext.get("totalItemInGroup")))
        .unwrap_or(0) as usize;

    let group_layout_id = if total_in_group == 1 {
        0
    } else {
        raw_group_layout_id
    };

    let contact_uid = json_val_id_string(params_val.get("uid"))
        .or_else(|| json_val_id_string(params_val.get("contactId")))
        .or_else(|| json_val_id_string(params_val.get("userId")))
        .or_else(|| json_val_id_string(params_val.get("gid")))
        .or_else(|| json_val_id_string(obj.and_then(|m| m.get("uid"))))
        .or_else(|| json_val_id_string(obj.and_then(|m| m.get("contactId"))))
        .or_else(|| json_val_id_string(obj.and_then(|m| m.get("userId"))))
        .or_else(|| json_val_id_string(obj.and_then(|m| m.get("gid"))))
        .unwrap_or_default();
    let contact_avatar = json_val_str(params_val.get("avatar"))
        .or_else(|| json_val_str(params_val.get("avt")))
        .or((!thumb.is_empty()).then_some(thumb.as_str()))
        .unwrap_or("")
        .to_string();

    let poll_id = json_val_i64(params_val.get("poll_id"))
        .or_else(|| json_val_i64(params_val.get("pollId")))
        .or_else(|| json_val_i64(obj.and_then(|m| m.get("poll_id"))))
        .or_else(|| json_val_i64(obj.and_then(|m| m.get("id"))))
        .unwrap_or(0);

    let lat = json_val_f64(params_val.get("lat"))
        .or_else(|| json_val_f64(params_val.get("latitude")))
        .or_else(|| json_val_f64(obj.and_then(|m| m.get("lat"))));
    let lon = json_val_f64(params_val.get("lon"))
        .or_else(|| json_val_f64(params_val.get("lng")))
        .or_else(|| json_val_f64(params_val.get("longitude")))
        .or_else(|| json_val_f64(obj.and_then(|m| m.get("lon"))))
        .or_else(|| json_val_f64(obj.and_then(|m| m.get("lng"))));
    let fallback_addr = if !title.is_empty() && title.trim() != "[Vị trí]" {
        title.as_str()
    } else if !description.is_empty() && description.trim() != "[Vị trí]" {
        description.as_str()
    } else {
        ""
    };
    let address = json_val_str(params_val.get("address"))
        .or_else(|| json_val_str(params_val.get("locationName")))
        .or_else(|| json_val_str(obj.and_then(|m| m.get("address"))))
        .filter(|s| s.trim() != "[Vị trí]")
        .unwrap_or(fallback_addr)
        .to_string();

    let action = obj
        .and_then(|m| json_val_str(m.get("action")))
        .unwrap_or("");
    let mut att = ParsedMessageAttachment {
        kind: AttachmentRenderKind::SystemOrOther,
        title: clean_bubble_text(title),
        description: clean_bubble_text(description),
        url: href,
        thumb_url: thumb,
        hd_url,
        file_size,
        file_ext,
        sticker_id,
        sticker_cate_id,
        width,
        height,
        duration_ms,
        contact_uid,
        contact_avatar,
        group_layout_id,
        total_in_group,
        poll_id,
        lat,
        lon,
        address,
        ..Default::default()
    };

    att.kind = match msg.msg_type.as_str() {
        "webchat" => {
            if action.trim().eq_ignore_ascii_case("msginfo.actionlist") {
                if let Some(msg_text) = params_val
                    .get("msg")
                    .and_then(|m| expand_highlights_msg(m, params_val.get("highLightsV2")))
                {
                    att.title = msg_text;
                }
                AttachmentRenderKind::SystemOrOther
            } else {
                AttachmentRenderKind::Text
            }
        }
        "chat.text" | "chat.mention" | "chat.quote" => AttachmentRenderKind::Text,
        "chat.photo" => {
            let prop_ext_val = extra_val.get("propertyExt").or(Some(&extra_val));
            if is_borderless_photo_sticker(prop_ext_val, Some(&params_val)) {
                let parsed_webp;
                let webp_obj = match params_val.get("webp") {
                    Some(serde_json::Value::String(s)) => {
                        parsed_webp = serde_json::from_str::<serde_json::Value>(s).ok();
                        parsed_webp.as_ref()
                    }
                    other => other,
                };
                if let Some(webp_url) = webp_obj
                    .and_then(|w| w.get("url"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    att.url = webp_url.to_string();
                }
                AttachmentRenderKind::Sticker
            } else {
                AttachmentRenderKind::Image
            }
        }
        "chat.doodle" => {
            if att.url.is_empty() {
                if let Some(u) = json_val_str(params_val.get("url").or_else(|| params_val.get("hd"))) {
                    att.url = u.to_string();
                } else if !att.thumb_url.is_empty() {
                    att.url = att.thumb_url.clone();
                }
            }
            if att.hd_url.is_empty() && !att.url.is_empty() {
                att.hd_url = att.url.clone();
            }
            AttachmentRenderKind::Image
        }
        "chat.gif" => AttachmentRenderKind::Gif,
        "chat.video.msg" | "chat.video.live.msg" => AttachmentRenderKind::Video,
        "share.file" => AttachmentRenderKind::File,
        "chat.sticker" => AttachmentRenderKind::Sticker,
        "chat.recommended" => {
            parse_recommended_attachment(action, obj, &params_val, &mut att)
        }
        "chat.link" => {
            if att.url.is_empty()
                && let Some(link) = json_val_str(
                    params_val
                        .get("href")
                        .or_else(|| params_val.get("url"))
                        .or_else(|| params_val.get("link")),
                )
            {
                att.url = link.to_string();
            }
            if !att.url.is_empty() {
                if (att.title.trim().is_empty() || att.title.trim() == att.url.trim())
                    && let Some(media_title) = json_val_str(
                        params_val
                            .get("mediaTitle")
                            .or_else(|| params_val.get("title")),
                    )
                {
                    att.title = media_title.to_string();
                }
                if att.description.trim().is_empty()
                    && let Some(desc) = json_val_str(
                        params_val
                            .get("description")
                            .or_else(|| params_val.get("desc")),
                    )
                {
                    att.description = clean_bubble_text(desc.to_string());
                }
                AttachmentRenderKind::Link
            } else {
                AttachmentRenderKind::SystemOrOther
            }
        }
        "chat.webcontent" | "chat.webcontent.v2" | "webcontent" => {
            if let Some(custom_title) = params_val.pointer("/customMsg/msg").and_then(|m| {
                expand_highlights_msg(m, params_val.pointer("/customMsg/highLightsV2"))
            }) {
                att.title = custom_title;
            }
            if att.url.is_empty()
                && let Some(link) = json_val_str(
                    params_val
                        .pointer("/pcItem/data_url")
                        .or_else(|| params_val.pointer("/item/data_url"))
                        .or_else(|| params_val.get("href"))
                        .or_else(|| params_val.get("url"))
                        .or_else(|| params_val.get("link")),
                )
            {
                att.url = link.to_string();
            }
            if att.hd_url.is_empty() && !att.url.is_empty() {
                att.hd_url = att.url.clone();
            }
            if (att.title.trim().is_empty() || att.title.trim() == att.url.trim())
                && let Some(media_title) = json_val_str(
                    params_val
                        .get("mediaTitle")
                        .or_else(|| params_val.get("title")),
                )
            {
                att.title = clean_bubble_text(media_title.to_string());
            }
            if att.description.trim().is_empty()
                && let Some(desc) = json_val_str(
                    params_val
                        .get("description")
                        .or_else(|| params_val.get("desc")),
                )
            {
                att.description = clean_bubble_text(desc.to_string());
            }
            let has_rich_webcontent = params_val.get("customMsg").is_some()
                || params_val.get("item").is_some()
                || params_val.get("pcItem").is_some();
            if !has_rich_webcontent && !att.url.is_empty() {
                AttachmentRenderKind::Link
            } else if !att.title.trim().is_empty()
                || !att.url.trim().is_empty()
                || !att.description.trim().is_empty()
                || has_rich_webcontent
            {
                parse_zinstant_fields(obj, &params_val, &mut att);
                AttachmentRenderKind::OaZinstant
            } else {
                AttachmentRenderKind::SystemOrOther
            }
        }
        "chat.voice" => AttachmentRenderKind::Voice,
        "chat.ecard" => {
            if att.title.trim() == "[Danh thiếp]" {
                att.title.clear();
            }
            if let Some(bg) = json_val_str(
                params_val
                    .get("bgImage")
                    .or_else(|| params_val.get("image"))
                    .or_else(|| params_val.get("bgUrl")),
            ) {
                if att.thumb_url.is_empty() {
                    att.thumb_url = bg.to_string();
                }
                if att.url.is_empty() {
                    att.url = bg.to_string();
                    if att.hd_url.is_empty() {
                        att.hd_url = bg.to_string();
                    }
                }
            }
            if let Some(ecard_title) = json_val_str(params_val.get("title"))
                .or_else(|| json_val_str(params_val.get("dName")))
                .or_else(|| json_val_str(params_val.get("displayName")))
                .or_else(|| json_val_str(params_val.get("name")))
                .filter(|s| !is_bubble_placeholder(s) && s.trim() != "[Danh thiếp]")
            {
                att.title = ecard_title.to_string();
            }
            att.ecard_greeting = json_pick_str(&params_val, obj, &["greeting"])
                .unwrap_or("")
                .to_string();
            att.ecard_sticker_url =
                json_pick_display_string(&params_val, obj, &["stickerUrl", "sticker"])
                    .unwrap_or_default();
            let phone_val = json_val_str(
                params_val
                    .get("phone")
                    .or_else(|| params_val.get("phoneNumber"))
                    .or_else(|| obj.and_then(|m| m.get("phone"))),
            );
            if att.description.is_empty()
                && let Some(desc) = json_val_str(
                    params_val
                        .get("previewTxt")
                        .or_else(|| params_val.get("description"))
                        .or_else(|| params_val.get("desc"))
                        .or_else(|| params_val.get("msg")),
                )
                .or(phone_val)
                .or((!att.ecard_greeting.is_empty()).then_some(att.ecard_greeting.as_str()))
            {
                att.description = desc.to_string();
            }
            let has_ecard_bg = json_val_str(
                params_val
                    .get("bgImage")
                    .or_else(|| params_val.get("image"))
                    .or_else(|| params_val.get("bgUrl")),
            )
            .is_some();
            let has_ecard_marker = has_ecard_bg
                || !att.ecard_greeting.is_empty()
                || !att.ecard_sticker_url.is_empty()
                || [
                    "previewTxt",
                    "templateId",
                    "template_id",
                    "ecardId",
                    "ecard_id",
                    "cardId",
                    "cardType",
                ]
                .iter()
                .any(|k| {
                    params_val.get(*k).is_some_and(|v| {
                        !v.is_null() && v.as_str().map(|s| !s.trim().is_empty()).unwrap_or(true)
                    })
                });
            if !has_ecard_marker && (!att.contact_uid.is_empty() || phone_val.is_some()) {
                AttachmentRenderKind::ContactCard
            } else {
                AttachmentRenderKind::Ecard
            }
        }
        "chat.todo" => {
            if let Some(task_title) = json_val_str(params_val.get("content"))
                .or_else(|| json_val_str(params_val.get("title")))
                .or_else(|| obj.and_then(|m| json_val_str(m.get("content"))))
            {
                att.title = task_title.to_string();
            }
            att.item_id = json_val_id_string(
                params_val
                    .get("id")
                    .or_else(|| params_val.get("todoId"))
                    .or_else(|| params_val.get("taskId"))
                    .or_else(|| obj.and_then(|m| m.get("id"))),
            )
            .unwrap_or_default();
            att.event_time_ms = json_val_i64(
                params_val
                    .get("dueDate")
                    .or_else(|| params_val.get("due_date"))
                    .or_else(|| params_val.get("endTime")),
            )
            .map(normalize_ts_ms)
            .unwrap_or(0);
            att.task_status = json_val_i64(
                params_val
                    .get("status")
                    .or_else(|| params_val.get("state")),
            )
            .map(|v| v as i32);
            let mut assignees = Vec::new();
            for single_key in ["assignTo", "assignee"] {
                if let Some(uid) = json_val_id_string(params_val.get(single_key))
                    && !assignees.contains(&uid)
                {
                    assignees.push(uid);
                }
            }
            if let Some(arr) = params_val.get("assignees").and_then(|v| v.as_array()) {
                for entry in arr {
                    if let Some(uid) = json_val_id_string(Some(entry))
                        && !assignees.contains(&uid)
                    {
                        assignees.push(uid);
                    }
                }
            }
            if att.contact_uid.is_empty()
                && let Some(first_uid) = assignees.first()
            {
                att.contact_uid = first_uid.clone();
            }
            att.assignees = assignees;
            if att.description.is_empty() {
                let mut parts = Vec::new();
                if let Some(status) = att.task_status {
                    parts.push(if status == 1 || status == 2 {
                        "Đã hoàn thành".to_string()
                    } else {
                        "Đang thực hiện".to_string()
                    });
                }
                if att.event_time_ms > 0 {
                    let due = format_event_datetime(att.event_time_ms);
                    if !due.is_empty() {
                        parts.push(format!("Hạn {due}"));
                    }
                }
                att.description = parts.join(" • ");
            }
            AttachmentRenderKind::TodoCard
        }
        "chat.reminder" => {
            if let Some(rem_title) = json_val_str(params_val.get("title"))
                .or_else(|| json_val_str(params_val.get("content")))
                .or_else(|| obj.and_then(|m| json_val_str(m.get("title"))))
            {
                att.title = rem_title.to_string();
            }
            att.item_id = json_val_id_string(
                params_val
                    .get("eventId")
                    .or_else(|| params_val.get("id"))
                    .or_else(|| params_val.get("topicId"))
                    .or_else(|| obj.and_then(|m| m.get("id"))),
            )
            .unwrap_or_default();
            att.event_time_ms = json_val_i64(
                params_val
                    .get("startTime")
                    .or_else(|| params_val.get("time"))
                    .or_else(|| params_val.get("start_time")),
            )
            .map(normalize_ts_ms)
            .unwrap_or(0);
            att.repeat = json_val_i64(
                params_val
                    .get("repeat")
                    .or_else(|| params_val.get("repeatType"))
                    .or_else(|| obj.and_then(|m| m.get("repeat").or_else(|| m.get("repeatType")))),
            )
            .unwrap_or(0) as i32;
            att.creator_uid = json_pick_display_string(
                &params_val,
                obj,
                &["creatorUid", "creatorId", "creator_id"],
            )
            .unwrap_or_default();
            if att.description.is_empty() && att.event_time_ms > 0 {
                let dt_str = format_event_datetime(att.event_time_ms);
                if !dt_str.is_empty() {
                    att.description = format!("Lúc {dt_str}");
                }
            }
            AttachmentRenderKind::ReminderCard
        }
        "chat.undo" => {
            att.title = "Tin nhắn đã được thu hồi".to_string();
            AttachmentRenderKind::Text
        }
        "chat.delete" | "chat.delete.everyone" => {
            att.title = "Tin nhắn đã bị xóa".to_string();
            att.is_deleted = true;
            AttachmentRenderKind::Deleted
        }
        "chat.location.new" => AttachmentRenderKind::Location,
        "group.poll" | "chat.poll" => {
            if let Some(q) = json_val_str(
                params_val
                    .get("question")
                    .or_else(|| params_val.get("title")),
            ) {
                att.title = q.to_string();
            }
            att.poll_action = action.trim().to_ascii_lowercase();
            att.poll_actor_name = json_val_str(params_val.get("dName"))
                .unwrap_or(&msg.sender_name)
                .to_string();
            att.poll_is_anonymous = match params_val.get("isAnonymous") {
                Some(serde_json::Value::Bool(b)) => *b,
                Some(serde_json::Value::Number(n)) => n
                    .as_i64()
                    .map(|v| v != 0)
                    .or_else(|| n.as_u64().map(|v| v != 0))
                    .or_else(|| n.as_f64().map(|v| v != 0.0))
                    .unwrap_or(false),
                _ => false,
            };
            att.poll_msg_vi = params_val
                .get("msg")
                .and_then(|m| m.get("vi"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            att.poll_msg_en = params_val
                .get("msg")
                .and_then(|m| m.get("en"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            AttachmentRenderKind::Poll
        }
        "group.event" | "chat.group.event" => AttachmentRenderKind::GroupEvent,
        "bank" | "chat.bank" | "chat.transfer" => {
            parse_bank_card_fields(obj, &params_val, &mut att);
            AttachmentRenderKind::BankCard
        }
        "catalog" | "chat.catalog" | "chat.product" => {
            parse_catalog_product_fields(obj, &params_val, &mut att);
            AttachmentRenderKind::CatalogProduct
        }
        "miniapp" | "chat.miniapp" => {
            parse_miniapp_fields(obj, &params_val, &mut att);
            AttachmentRenderKind::MiniApp
        }
        "zinstant" | "chat.zinstant" | "chat.list.action" => {
            if msg.msg_type == "chat.list.action"
                && let Some(arr) = val.as_array()
            {
                if is_bubble_placeholder(&att.title) {
                    att.title.clear();
                }
                if let Some(item) = select_list_action_item(arr) {
                    let item_obj = item.as_object();
                    let item_params = parse_params_value(item_obj);
                    if let Some(t) =
                        json_pick_str(&item_params, item_obj, &["title", "mediaTitle", "header"])
                            .filter(|s| !is_bubble_placeholder(s))
                    {
                        att.title = t.to_string();
                    }
                    if att.description.trim().is_empty()
                        && let Some(d) =
                            json_pick_str(&item_params, item_obj, &["description", "desc", "body"])
                                .filter(|s| !is_bubble_placeholder(s))
                    {
                        att.description = d.to_string();
                    }
                    if att.thumb_url.is_empty()
                        && let Some(t) = json_pick_str(
                            &item_params,
                            item_obj,
                            &["thumb", "thumbUrl", "banner", "image"],
                        )
                    {
                        att.thumb_url = t.to_string();
                    }
                    if att.url.is_empty()
                        && let Some(u) =
                            json_pick_str(&item_params, item_obj, &["href", "url", "link"])
                    {
                        att.url = u.to_string();
                    }
                    if let Some(hd) = json_pick_str(
                        &item_params,
                        item_obj,
                        &["hd", "hdUrl", "oriUrl", "rawUrl"],
                    ) {
                        att.hd_url = hd.to_string();
                    } else if att.hd_url.is_empty() && !att.url.is_empty() {
                        att.hd_url = att.url.clone();
                    }
                }
            } else {
                parse_zinstant_fields(obj, &params_val, &mut att);
            }
            AttachmentRenderKind::OaZinstant
        }
        mt if mt.starts_with("oa.") => {
            parse_oa_fields(obj, &params_val, &mut att);
            AttachmentRenderKind::OaZinstant
        }
        mt if mt.starts_with("call.")
            || mt.starts_with("voip.")
            || matches!(mt, "chat.call" | "group.call") =>
        {
            let effective_action = if !action.trim().is_empty() {
                action.trim().to_ascii_lowercase()
            } else {
                mt.to_ascii_lowercase()
            };
            if att.title.trim().is_empty() {
                parse_recommended_call_log(&effective_action, &params_val, &mut att);
            }
            AttachmentRenderKind::CallLog
        }
        _ => {
            if !att.url.is_empty() && (is_image_filename(&att.url) || !att.thumb_url.is_empty()) {
                if msg.msg_type.contains("photo") {
                    AttachmentRenderKind::Image
                } else {
                    AttachmentRenderKind::SystemOrOther
                }
            } else {
                AttachmentRenderKind::SystemOrOther
            }
        }
    };

    if att.kind == AttachmentRenderKind::Image {
        normalize_photo_url_in_place(&mut att.url);
        normalize_photo_url_in_place(&mut att.thumb_url);
        normalize_photo_url_in_place(&mut att.hd_url);
    }

    att.is_bank_transfer_card = has_bank_transfer_card_data(&msg.msg_type, obj, &params_val);
    att.is_zinstant_card = has_zinstant_card_data(&msg.msg_type, &val, obj, &params_val);
    att.is_forwarded = json_has_forward_flag(&val) || json_has_forward_flag(&params_val);
    if !val.is_null() {
        let (oa, bot) = account_badges_from_value(&val);
        att.sender_oa_verified |= oa;
        att.sender_zalo_bot |= bot;
    }
    populate_extra_metadata_from_val(&extra_val, &mut att);

    att
}

pub fn format_poll_event_text(msg: &DbMessage, att: &ParsedMessageAttachment, lang: &str) -> String {
    let template = if crate::i18n::is_en(lang) {
        if !att.poll_msg_en.trim().is_empty() {
            att.poll_msg_en.trim()
        } else {
            att.poll_msg_vi.trim()
        }
    } else if !att.poll_msg_vi.trim().is_empty() {
        att.poll_msg_vi.trim()
    } else {
        att.poll_msg_en.trim()
    };

    let actor = if msg.is_self {
        crate::i18n::tr(lang, "Bạn")
    } else if att.poll_is_anonymous
        && (!template.contains("%1$s") || att.poll_actor_name.trim().is_empty())
    {
        crate::i18n::tr(lang, "Một thành viên")
    } else if !att.poll_actor_name.trim().is_empty() {
        att.poll_actor_name.trim()
    } else if !msg.sender_name.trim().is_empty() {
        msg.sender_name.trim()
    } else {
        crate::i18n::tr(lang, "Một thành viên")
    };

    let question = att.title.trim();
    let question_short = if question.chars().count() > 50 {
        format!(
            "{}...",
            question.chars().take(50).collect::<String>().trim_end()
        )
    } else {
        question.to_string()
    };

    if !template.is_empty() {
        let rendered = template
            .replace("%1$s", actor)
            .replace("%2$s", &question_short);
        return rendered.split_whitespace().collect::<Vec<_>>().join(" ");
    }

    let action_label = match att.poll_action.as_str() {
        "create" => Some(crate::i18n::tr(lang, "tạo cuộc bình chọn mới")),
        "vote" => Some(crate::i18n::tr(lang, "tham gia cuộc bình chọn")),
        "update" => Some(crate::i18n::tr(lang, "đổi lựa chọn trong cuộc bình chọn")),
        "close" => Some(crate::i18n::tr(lang, "đã khóa cuộc bình chọn")),
        "share" => Some(crate::i18n::tr(lang, "đã chia sẻ cuộc bình chọn")),
        _ => None,
    };

    if let Some(label) = action_label {
        if question_short.is_empty() {
            format!("{actor} {label}")
        } else {
            format!("{actor} {label}: {question_short}")
        }
    } else if !question_short.is_empty() {
        format!("{actor}: {question_short}")
    } else {
        crate::i18n::tr(lang, "Bình chọn nhóm").to_string()
    }
}

pub fn reaction_display_emoji(wire_icon: &str) -> &str {
    match wire_icon {
        "/-heart" => "❤️",
        "/-strong" => "👍",
        ":>" => "😂",
        ":o" => "😮",
        ":-(" | ":((" | "--b" | ":-<" => "😢",
        ":-h" | ">-|" => "😡",
        ":-*" => "😘",
        ":')" => "🥹",
        "/-shit" => "💩",
        "/-rose" => "🌹",
        "/-break" => "💔",
        "/-weak" => "👎",
        ";xx" | "/-loveu" => "😍",
        "/-ok" => "👌",
        "/-v" => "✌️",
        "/-thanks" => "🙏",
        "/-beer" => "🍻",
        "/-bd" => "🎂",
        ":handclap" => "👏",
        _ => wire_icon,
    }
}

fn is_quote_type_placeholder(msg_type: &str, text: &str) -> bool {
    let t = text.trim();
    if is_bubble_placeholder(t) {
        return true;
    }
    match msg_type {
        "chat.photo" => t == "[Hình ảnh]",
        "chat.video.msg" => t == "[Video]",
        "share.file" => t == "[Tệp đính kèm]",
        "group.poll" | "chat.poll" => t == "[Bình chọn]",
        "chat.ecard" => t == "[Danh thiếp]" || t == "[Thiệp]",
        "chat.location.new" => t == "[Vị trí]",
        "chat.recommended" | "chat.link" | "chat.webcontent" | "chat.webcontent.v2"
        | "webcontent" => t == "[Liên kết]" || t == "[Cuộc gọi]" || t.eq_ignore_ascii_case("cuộc gọi"),
        mt if mt.starts_with("call.")
            || mt.starts_with("voip.")
            || matches!(mt, "chat.call" | "group.call") =>
        {
            t == "[Cuộc gọi]" || t.eq_ignore_ascii_case("cuộc gọi")
        }
        _ => false,
    }
}

fn format_quote_tagged(tag: &str, value: Option<&str>) -> String {
    match value.map(str::trim).filter(|s| !is_bubble_placeholder(s)) {
        Some(v) if v.starts_with(tag) => v.to_string(),
        Some(v) => format!("{tag} {v}"),
        None => tag.to_string(),
    }
}

fn format_quote_call_summary(action_lower: &str, params_val: &serde_json::Value) -> String {
    let mut att = ParsedMessageAttachment::default();
    parse_recommended_call_log(action_lower, params_val, &mut att);
    if att.duration_ms > 0 {
        let total_secs = att.duration_ms / 1000;
        format!(
            "{} ({:02}:{:02})",
            att.title,
            total_secs / 60,
            total_secs % 60
        )
    } else if !att.description.trim().is_empty() {
        format!("{} ({})", att.title, att.description.trim())
    } else {
        att.title
    }
}

pub fn quote_summary_line(q: &DbQuote) -> String {
    if q.msg_type == "chat.undo" {
        return "Tin nhắn đã được thu hồi".to_string();
    }
    if matches!(q.msg_type.as_str(), "chat.delete" | "chat.delete.everyone") {
        return "[Tin nhắn đã bị xóa]".to_string();
    }

    let trimmed = q.content_text.trim();
    if !is_quote_type_placeholder(&q.msg_type, trimmed) {
        return q.content_text.clone();
    }

    let attach_val = q
        .attach_json
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        .unwrap_or(serde_json::Value::Null);
    let obj = attach_val.as_object();
    let params_val = parse_params_value(obj);
    let action_lower = obj
        .and_then(|m| json_val_str(m.get("action")))
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    match q.msg_type.as_str() {
        "webchat" => {
            if action_lower == "msginfo.actionlist"
                && let Some(msg_text) = params_val
                    .get("msg")
                    .and_then(|m| expand_highlights_msg(m, params_val.get("highLightsV2")))
            {
                return msg_text;
            }
            "[Tin nhắn]".to_string()
        }
        "chat.text" | "chat.mention" | "chat.quote" => "[Tin nhắn]".to_string(),
        "chat.photo" => {
            let cap = obj
                .and_then(|m| json_val_str(m.get("title")))
                .or_else(|| json_val_str(params_val.get("title")))
                .filter(|s| !is_bubble_placeholder(s) && s.trim() != "[Hình ảnh]");
            format_quote_tagged("[Hình ảnh]", cap)
        }
        "chat.sticker" => "[Sticker]".to_string(),
        "share.file" => {
            let file_name = obj
                .and_then(|m| json_val_str(m.get("title")))
                .filter(|s| !is_bubble_placeholder(s))
                .or_else(|| {
                    json_pick_str(&params_val, obj, &["fileName", "filename", "name", "title"])
                        .filter(|s| !is_bubble_placeholder(s))
                });
            match file_name {
                Some(name) if name.starts_with("[Tệp]") => name.to_string(),
                Some(name) => format!("[Tệp] {name}"),
                None => "[Tệp đính kèm]".to_string(),
            }
        }
        "chat.video.msg" => {
            let cap = obj
                .and_then(|m| json_val_str(m.get("title")))
                .or_else(|| json_val_str(params_val.get("title")))
                .filter(|s| {
                    !is_bubble_placeholder(s)
                        && s.trim() != "[Video]"
                        && !is_video_filename_like(s)
                });
            format_quote_tagged("[Video]", cap)
        }
        "chat.voice" => "[Tin nhắn thoại]".to_string(),
        "chat.gif" => "[GIF]".to_string(),
        "chat.recommended" => {
            let suffix = action_lower
                .strip_prefix("recommened.")
                .or_else(|| action_lower.strip_prefix("recommender."));
            match suffix {
                Some(
                    "misscall" | "calling" | "calltime" | "receivecall" | "call" | "groupcall"
                    | "missgroupcall",
                ) => format_quote_call_summary(&action_lower, &params_val),
                Some("user" | "vip" | "oa" | "userinfo") => {
                    let name = json_pick_str(
                        &params_val,
                        obj,
                        &["dName", "displayName", "zaloName", "name", "oaName", "title"],
                    )
                    .filter(|s| !is_bubble_placeholder(s) && s.trim() != "[Danh thiếp]");
                    format_quote_tagged("[Danh thiếp]", name)
                }
                Some("group") => {
                    let name = json_pick_str(
                        &params_val,
                        obj,
                        &["groupName", "name", "dName", "title"],
                    )
                    .filter(|s| !is_bubble_placeholder(s));
                    format_quote_tagged("[Nhóm]", name)
                }
                _ => {
                    let link = json_pick_str(
                        &params_val,
                        obj,
                        &["mediaTitle", "title", "description", "desc", "href", "url", "link"],
                    )
                    .filter(|s| !is_bubble_placeholder(s));
                    format_quote_tagged("[Liên kết]", link)
                }
            }
        }
        "chat.link" => {
            let link = json_pick_str(
                &params_val,
                obj,
                &["mediaTitle", "title", "description", "desc", "href", "url", "link"],
            )
            .filter(|s| !is_bubble_placeholder(s));
            format_quote_tagged("[Liên kết]", link)
        }
        "chat.webcontent" | "chat.webcontent.v2" | "webcontent" => {
            if let Some(custom_title) = params_val
                .pointer("/customMsg/msg")
                .or_else(|| attach_val.pointer("/customMsg/msg"))
                .and_then(|m| {
                    let hl = params_val
                        .pointer("/customMsg/highLightsV2")
                        .or_else(|| attach_val.pointer("/customMsg/highLightsV2"));
                    expand_highlights_msg(m, hl)
                })
            {
                return custom_title;
            }
            if let Some(label) = json_pick_str(
                &params_val,
                obj,
                &["mediaTitle", "title", "description", "desc", "href", "url"],
            )
            .filter(|s| !is_bubble_placeholder(s))
            {
                return label.to_string();
            }
            "[Liên kết]".to_string()
        }
        "group.poll" | "chat.poll" => {
            let question = json_pick_str(&params_val, obj, &["question", "title"])
                .filter(|s| !is_bubble_placeholder(s) && s.trim() != "[Bình chọn]");
            format_quote_tagged("[Bình chọn]", question)
        }
        "chat.ecard" => {
            if let Some(preview_txt) = json_pick_str(&params_val, obj, &["previewTxt"])
                .filter(|s| !is_bubble_placeholder(s))
            {
                return preview_txt.to_string();
            }
            let label = json_pick_str(
                &params_val,
                obj,
                &[
                    "dName",
                    "displayName",
                    "zaloName",
                    "title",
                    "description",
                    "greeting",
                ],
            )
            .filter(|s| {
                !is_bubble_placeholder(s) && s.trim() != "[Danh thiếp]" && s.trim() != "[Thiệp]"
            });
            format_quote_tagged("[Thiệp]", label)
        }
        "chat.doodle" => "[Hình vẽ]".to_string(),
        "chat.todo" => "[Công việc]".to_string(),
        "chat.reminder" => "[Nhắc hẹn]".to_string(),
        "chat.location.new" => {
            let is_user_loc = match params_val.get("isUserLocation") {
                Some(serde_json::Value::Bool(b)) => *b,
                Some(serde_json::Value::Number(n)) => n.as_i64().is_some_and(|v| v != 0),
                Some(serde_json::Value::String(s)) => {
                    s.trim() == "1" || s.trim().eq_ignore_ascii_case("true")
                }
                _ => false,
            };
            let addr = json_pick_str(&params_val, obj, &["address", "locationName", "name"])
                .or_else(|| {
                    obj.and_then(|m| json_val_str(m.get("title").or_else(|| m.get("description"))))
                })
                .filter(|s| !is_bubble_placeholder(s) && s.trim() != "[Vị trí]");
            if let Some(a) = addr {
                format_quote_tagged("[Vị trí]", Some(a))
            } else if is_user_loc {
                "[Vị trí] Vị trí hiện tại".to_string()
            } else {
                "[Vị trí]".to_string()
            }
        }
        "group.event" | "chat.group.event" => "[Thông báo nhóm]".to_string(),
        "chat.e2ee" | "group.e2ee" => "[Tin nhắn được mã hóa đầu cuối]".to_string(),
        "bank" | "chat.bank" | "chat.transfer" => "[Chuyển khoản ngân hàng]".to_string(),
        "miniapp" | "chat.miniapp" => "[Mini App]".to_string(),
        "catalog" | "chat.catalog" | "chat.product" => "[Sản phẩm]".to_string(),
        "chat.list.action" => {
            if let Some(arr) = attach_val
                .as_array()
                .or_else(|| params_val.get("actions").and_then(|v| v.as_array()))
                && let Some(item) = select_list_action_item(arr)
            {
                let item_obj = item.as_object();
                let item_params = parse_params_value(item_obj);
                if let Some(title) =
                    json_pick_str(&item_params, item_obj, &["title", "description", "header"])
                        .filter(|s| !is_bubble_placeholder(s))
                {
                    return title.to_string();
                }
            }
            if let Some(title) = json_pick_str(&params_val, obj, &["title", "description"])
                .filter(|s| !is_bubble_placeholder(s))
            {
                return title.to_string();
            }
            "[Thẻ tương tác]".to_string()
        }
        "zinstant" | "chat.zinstant" => "[Thẻ tương tác]".to_string(),
        mt if mt.starts_with("oa.") => "[Tin nhắn Official Account]".to_string(),
        mt if mt.starts_with("call.")
            || mt.starts_with("voip.")
            || matches!(mt, "chat.call" | "group.call") =>
        {
            if !action_lower.is_empty()
                || params_val.get("calltype").is_some()
                || params_val.get("callType").is_some()
                || params_val.get("duration").is_some()
                || params_val.get("durationMs").is_some()
                || params_val.get("isVideo").is_some()
            {
                let eff = if !action_lower.is_empty() {
                    action_lower.as_str()
                } else {
                    mt
                };
                format_quote_call_summary(eff, &params_val)
            } else {
                "[Cuộc gọi]".to_string()
            }
        }
        _ => "[Tin nhắn]".to_string(),
    }
}

pub fn db_msg_key(msg: &DbMessage) -> String {
    if !msg.cli_msg_id.is_empty() {
        msg.cli_msg_id.clone()
    } else {
        msg.msg_id.clone()
    }
}

pub fn message_urgency(msg: &DbMessage) -> i32 {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&msg.extra_json) else {
        return 0;
    };
    json_val_i64(val.get("urgency")).unwrap_or(0) as i32
}

fn message_extra_uid_list(msg: &DbMessage, field: &str) -> Vec<String> {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&msg.extra_json) else {
        return Vec::new();
    };
    let Some(arr) = val.get(field).and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|v| match v {
            serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
            serde_json::Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .collect()
}

pub fn message_seen_uids(msg: &DbMessage) -> Vec<String> {
    message_extra_uid_list(msg, "seenUids")
}

/// Extracts delivered recipient UIDs from `msg.extra_json["deliverUids"]`.
pub fn message_deliver_uids(msg: &DbMessage) -> Vec<String> {
    message_extra_uid_list(msg, "deliverUids")
}

/// Parses a positive numeric Zalo message ID from `raw`.
pub fn parse_numeric_msg_id(raw: &str) -> Option<i64> {
    raw.trim().parse::<i64>().ok().filter(|&n| n > 0)
}

pub fn format_board_topic_summary(topic: &PinnedTopicItem) -> String {
    let parsed: serde_json::Value = serde_json::from_str(&topic.params).unwrap_or(serde_json::Value::Null);
    if let Some(obj) = parsed.as_object() {
        let title = json_val_str(obj.get("title"))
            .or_else(|| json_val_str(obj.get("question")))
            .or_else(|| json_val_str(obj.get("message")))
            .or_else(|| json_val_str(obj.get("content")))
            .or_else(|| json_val_str(obj.get("href")))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(t) = title {
            return t.to_string();
        }
        if let Some(msg_type) = json_val_str(obj.get("msgType")) {
            return match msg_type {
                "chat.photo" => "[Hình ảnh]".to_string(),
                "share.file" => "[Tệp đính kèm]".to_string(),
                "chat.video.msg" => "[Video]".to_string(),
                "chat.voice" => "[Tin nhắn thoại]".to_string(),
                "chat.sticker" => "[Sticker]".to_string(),
                _ => "Tin nhắn đã ghim".to_string(),
            };
        }
    }
    let raw = topic.params.trim();
    if !raw.is_empty() && !raw.starts_with('{') {
        return raw.to_string();
    }
    match topic.topic_type {
        0 => "Ghi chú nhóm".to_string(),
        1 => "Liên kết đã ghim".to_string(),
        2 => "Tin nhắn đã ghim".to_string(),
        3 => "Bình chọn".to_string(),
        4 => "Nhắc hẹn".to_string(),
        _ => "Mục đã ghim".to_string(),
    }
}

pub fn pinned_topic_jump_ids(topic: &PinnedTopicItem) -> (Option<String>, Option<i64>) {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&topic.params) else {
        return (None, None);
    };
    let msg_id = json_val_id_string(
        val.get("msgId")
            .or_else(|| val.get("globalMsgId"))
            .or_else(|| val.get("msg_id")),
    )
    .filter(|s| s != "0");
    let cli_msg_id = json_val_i64(val.get("cliMsgId").or_else(|| val.get("cli_msg_id")));
    (msg_id, cli_msg_id)
}

pub fn best_sticker_detail_url(st: &StickerDetail) -> &str {
    if st.total_frames > 1 && !st.sticker_sprite_url.is_empty() {
        return st.sticker_sprite_url.as_str();
    }
    if let Some(webp) = st.sticker_webp_url.as_deref()
        && !webp.is_empty()
    {
        return webp;
    }
    if !st.sticker_url.is_empty() {
        return st.sticker_url.as_str();
    }
    st.sticker_sprite_url.as_str()
}

pub fn sticker_animation_meta(st: &StickerDetail) -> Option<(u32, u32)> {
    if st.total_frames > 1 && !st.sticker_sprite_url.is_empty() {
        let frames = u32::try_from(st.total_frames).ok()?;
        let duration = u32::try_from(st.duration.max(80)).ok()?;
        Some((frames, duration))
    } else {
        None
    }
}

pub fn aggregate_reactions(reactions: &[DbReaction]) -> Vec<(String, usize)> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for r in reactions {
        let emoji = reaction_display_emoji(&r.icon).to_string();
        let amount = usize::try_from(r.count.max(1)).unwrap_or(1);
        if let Some(entry) = counts.iter_mut().find(|(e, _)| *e == emoji) {
            entry.1 = entry.1.saturating_add(amount);
        } else {
            counts.push((emoji, amount));
        }
    }
    counts
}

pub fn extract_first_url(text: &str) -> Option<String> {
    for token in text.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| "()[]<>\"',.;!?".contains(c));
        if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
            return Some(trimmed.to_string());
        }
    }
    None
}

pub fn account_setting_value(s: &AccountSettings, key: &str) -> Option<i64> {
    let v = match key {
        "show_online_status" => i64::from(s.show_online_status),
        "view_birthday" => i64::from(s.view_birthday),
        "display_seen_status" => i64::from(s.display_seen_status),
        "receive_message" => i64::from(s.receive_message),
        "accept_stranger_call" => i64::from(s.accept_stranger_call),
        "add_friend_via_phone" => i64::from(s.add_friend_via_phone),
        "add_friend_via_qr" => i64::from(s.add_friend_via_qr),
        "add_friend_via_group" => i64::from(s.add_friend_via_group),
        "add_friend_via_contact" => i64::from(s.add_friend_via_contact),
        "display_on_recommend_friend" => i64::from(s.display_on_recommend_friend),
        "archived_chat_status" => i64::from(s.archived_chat_status),
        "quick_message_status" => i64::from(s.quick_message_status),
        _ => return s.extra.get(key).and_then(|val| val.as_i64()),
    };
    Some(v)
}

pub fn apply_account_setting_value(s: &mut AccountSettings, key: &str, value: i64) {
    let val = value as i32;
    match key {
        "show_online_status" => s.show_online_status = val,
        "view_birthday" => s.view_birthday = val,
        "display_seen_status" => s.display_seen_status = val,
        "receive_message" => s.receive_message = val,
        "accept_stranger_call" => s.accept_stranger_call = val,
        "add_friend_via_phone" => s.add_friend_via_phone = val,
        "add_friend_via_qr" => s.add_friend_via_qr = val,
        "add_friend_via_group" => s.add_friend_via_group = val,
        "add_friend_via_contact" => s.add_friend_via_contact = val,
        "display_on_recommend_friend" => s.display_on_recommend_friend = val,
        "archived_chat_status" => s.archived_chat_status = val,
        "quick_message_status" => s.quick_message_status = val,
        other => {
            s.extra.insert(other.to_string(), serde_json::json!(value));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_roundtrip_and_defaults() {
        let defaults = AppSettings::default();
        assert!(defaults.close_to_tray);
        assert!(defaults.sound_enabled);
        assert!(defaults.notifications_enabled);
        assert!(defaults.enter_to_send);
        assert_eq!(defaults.theme, ThemeMode::Light);

        let dark = AppSettings {
            theme: ThemeMode::Dark,
            font_scale: 1.15,
            close_to_tray: false,
            ..Default::default()
        };
        let raw = serde_json::to_string(&dark).expect("serialize settings");
        assert!(raw.contains("\"dark\""));
        let decoded: AppSettings = serde_json::from_str(&raw).expect("deserialize settings");
        assert_eq!(decoded, dark);

        let partial: AppSettings = serde_json::from_str("{}").expect("partial defaults");
        assert_eq!(partial, defaults);
    }

    #[test]
    fn glass_theme_modes_serde_roundtrip() {
        for (mode, expected_json) in [
            (ThemeMode::GlassLight, "\"glass_light\""),
            (ThemeMode::GlassDark, "\"glass_dark\""),
        ] {
            let settings = AppSettings {
                theme: mode,
                ..Default::default()
            };
            let raw = serde_json::to_string(&settings).expect("serialize glass theme");
            assert!(raw.contains(expected_json));
            let decoded: AppSettings = serde_json::from_str(&raw).expect("deserialize glass theme");
            assert_eq!(decoded.theme, mode);
        }

        let upper_json = r#"{"theme":"GLASS_DARK"}"#;
        let decoded_upper: AppSettings =
            serde_json::from_str(upper_json).expect("deserialize uppercase glass theme");
        assert_eq!(decoded_upper.theme, ThemeMode::GlassDark);
    }

    #[test]
    fn unread_badge_count_excludes_muted_conversations() {
        let mut state = AppState::new(ThemeMode::Light);
        state.conversations = vec![
            DbConversation {
                thread_id: "1".into(),
                unread_count: 3,
                is_muted: false,
                ..Default::default()
            },
            DbConversation {
                thread_id: "2".into(),
                unread_count: 9,
                is_muted: true,
                ..Default::default()
            },
            DbConversation {
                thread_id: "3".into(),
                unread_count: 2,
                is_muted: false,
                ..Default::default()
            },
        ];
        assert_eq!(state.total_unread(), 14);
        assert_eq!(state.unread_badge_count(), 5);
    }

    #[test]
    fn unread_badge_count_excludes_locked_hidden_conversations() {
        let mut state = AppState::new(ThemeMode::Light);
        state.hidden_pin_md5 = Some("d41d8cd98f00b204e9800998ecf8427e".into());
        state.hidden_unlocked_until_ms = 1_000;
        state.conversations = vec![
            DbConversation {
                thread_id: "1".into(),
                unread_count: 4,
                is_muted: false,
                is_hidden: false,
                ..Default::default()
            },
            DbConversation {
                thread_id: "2".into(),
                unread_count: 7,
                is_muted: false,
                is_hidden: true,
                ..Default::default()
            },
            DbConversation {
                thread_id: "3".into(),
                unread_count: 5,
                is_muted: true,
                is_hidden: false,
                ..Default::default()
            },
        ];
        assert_eq!(state.unread_badge_count_at(2_000), 4);
        assert_eq!(state.unread_badge_count_at(500), 11);
        assert_eq!(state.unread_badge_count(), 4);
    }

    #[test]
    fn unread_badge_count_excludes_archived_conversations() {
        let mut state = AppState::new(ThemeMode::Light);
        state.conversations = vec![
            DbConversation {
                thread_id: "1".into(),
                unread_count: 3,
                is_muted: false,
                is_archived: false,
                ..Default::default()
            },
            DbConversation {
                thread_id: "2".into(),
                unread_count: 8,
                is_muted: false,
                is_archived: true,
                ..Default::default()
            },
            DbConversation {
                thread_id: "3".into(),
                unread_count: 4,
                is_muted: true,
                is_archived: false,
                ..Default::default()
            },
        ];
        assert_eq!(state.total_unread(), 15);
        assert_eq!(state.unread_badge_count_at(1_000), 3);
        assert_eq!(state.unread_badge_count(), 3);
        state.settings.archived_chat_status = false;
        assert_eq!(state.unread_badge_count_at(1_000), 11);
    }

    #[test]
    fn crop_rgba_bytes_slices_region_and_rejects_invalid_bounds() {
        let mut src = Vec::with_capacity(4 * 4 * 4);
        for y in 0u8..4 {
            for x in 0u8..4 {
                src.extend_from_slice(&[x, y, x + y, 255]);
            }
        }
        let cropped = crop_rgba_bytes(&src, 4, 4, 1, 2, 2, 2).expect("valid crop");
        assert_eq!(
            cropped,
            vec![
                1, 2, 3, 255, 2, 2, 4, 255, // row 2: cols 1..3
                1, 3, 4, 255, 2, 3, 5, 255, // row 3: cols 1..3
            ]
        );
        assert!(crop_rgba_bytes(&src, 4, 4, 4, 0, 1, 1).is_none());
        assert!(crop_rgba_bytes(&src, 4, 4, 0, 0, 0, 1).is_none());
        assert_eq!(reaction_display_emoji(":handclap"), "👏");
    }

    #[test]
    fn parse_message_attachment_handles_rich_types() {
        let voice = DbMessage {
            msg_type: "chat.voice".into(),
            content_json: serde_json::json!({
                "href": "https://cdn/voice.aac",
                "params": r#"{"duration": 14500}"#
            })
            .to_string(),
            ..Default::default()
        };
        let pv = parse_message_attachment(&voice);
        assert_eq!(pv.kind, AttachmentRenderKind::Voice);
        assert_eq!(pv.duration_ms, 14_500);

        let album_photo = DbMessage {
            msg_type: "chat.photo".into(),
            content_json: serde_json::json!({
                "href": "https://cdn/img.jpg",
                "params": r#"{"groupLayoutId": 778899, "totalItemInGroup": 4}"#
            })
            .to_string(),
            extra_json: serde_json::json!({
                "propertyExt": { "groupMediaMsg": { "groupLayoutId": 778899 } }
            })
            .to_string(),
            ..Default::default()
        };
        let pa = parse_message_attachment(&album_photo);
        assert_eq!(pa.kind, AttachmentRenderKind::Image);
        assert_eq!(pa.group_layout_id, 778899);
        assert_eq!(pa.total_in_group, 4);

        let ecard = DbMessage {
            msg_type: "chat.ecard".into(),
            content_json: serde_json::json!({
                "thumb": "https://cdn/avt.jpg",
                "params": r#"{"uid":"123456","dName":"Minh Anh","bgImage":"https://cdn/ecard_bg.jpg","description":"Chúc mừng sinh nhật"}"#
            })
            .to_string(),
            ..Default::default()
        };
        let pe = parse_message_attachment(&ecard);
        assert_eq!(pe.kind, AttachmentRenderKind::Ecard);
        assert_eq!(pe.contact_uid, "123456");
        assert_eq!(pe.contact_avatar, "https://cdn/avt.jpg");
        assert_eq!(pe.thumb_url, "https://cdn/avt.jpg");
        assert_eq!(pe.url, "https://cdn/ecard_bg.jpg");
        assert_eq!(pe.title, "Minh Anh");
        assert_eq!(pe.description, "Chúc mừng sinh nhật");

        let loc = DbMessage {
            msg_type: "chat.location.new".into(),
            content_json: serde_json::json!({
                "params": r#"{"lat": 10.762622, "lon": 106.660172, "locationName": "Quận 1, TP.HCM"}"#
            })
            .to_string(),
            ..Default::default()
        };
        let pl = parse_message_attachment(&loc);
        assert_eq!(pl.kind, AttachmentRenderKind::Location);
        assert_eq!(pl.lat, Some(10.762622));
        assert_eq!(pl.lon, Some(106.660172));
        assert_eq!(pl.address, "Quận 1, TP.HCM");

        let poll = DbMessage {
            msg_type: "group.poll".into(),
            content_json: serde_json::json!({
                "id": 99123,
                "title": "Ăn trưa ở đâu?"
            })
            .to_string(),
            ..Default::default()
        };
        let pp = parse_message_attachment(&poll);
        assert_eq!(pp.kind, AttachmentRenderKind::Poll);
        assert_eq!(pp.poll_id, 99123);
        assert_eq!(pp.title, "Ăn trưa ở đâu?");

        let call = DbMessage {
            msg_type: "call.log".into(),
            content_text: "Cuộc gọi thoại 02:15".into(),
            ..Default::default()
        };
        assert_eq!(parse_message_attachment(&call).kind, AttachmentRenderKind::CallLog);
    }

    #[test]
    fn quote_summary_covers_media_and_rich_types() {
        for (msg_type, expected) in [
            ("chat.voice", "[Tin nhắn thoại]"),
            ("chat.gif", "[GIF]"),
            ("group.poll", "[Bình chọn]"),
            ("chat.ecard", "[Thiệp]"),
            ("chat.location.new", "[Vị trí]"),
        ] {
            let q = DbQuote {
                msg_type: msg_type.into(),
                ..Default::default()
            };
            assert_eq!(quote_summary_line(&q), expected);
        }
    }

    #[test]
    fn decode_animated_gif_preserves_frames_and_bounds() {
        let mut gif_bytes = Vec::new();
        {
            let mut encoder =
                image::codecs::gif::GifEncoder::new(&mut gif_bytes);
            let f1 = image::Frame::from_parts(
                image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255])),
                0,
                0,
                image::Delay::from_numer_denom_ms(10, 1),
            );
            let f2 = image::Frame::from_parts(
                image::RgbaImage::from_pixel(4, 4, image::Rgba([0, 255, 0, 255])),
                0,
                0,
                image::Delay::from_numer_denom_ms(60, 1),
            );
            encoder.encode_frames([f1, f2]).expect("encode gif");
        }
        let (w, h, frames) = decode_animated_image(&gif_bytes, 64).expect("decode gif");
        assert_eq!((w, h), (4, 4));
        assert_eq!(frames.len(), 2);
        assert!(frames[0].1 >= MIN_FRAME_DELAY_MS);
        assert!(frames[1].1 >= 50);
    }

    #[test]
    fn settings_new_fields_have_sane_defaults() {
        let s = AppSettings::default();
        assert!(s.convert_emoticons);
        assert!(!s.hide_notification_preview);
        assert!(!s.auto_start_windows);
    }

    #[test]
    fn parse_message_attachment_handles_sticker_recommender_and_group_event() {
        let sticker = DbMessage {
            msg_type: "chat.sticker".into(),
            content_json: serde_json::json!({
                "params": r#"{"stickerId":"456","catId":12}"#
            })
            .to_string(),
            ..Default::default()
        };
        let ps = parse_message_attachment(&sticker);
        assert_eq!(ps.kind, AttachmentRenderKind::Sticker);
        assert_eq!(ps.sticker_id, 456);
        assert_eq!(ps.sticker_cate_id, 12);

        let rec = DbMessage {
            msg_type: "chat.recommended".into(),
            content_json: serde_json::json!({
                "action": "recommender.user",
                "thumb": "https://cdn/rec.jpg",
                "params": r#"{"uid":"777","dName":"Hoàng Nam"}"#
            })
            .to_string(),
            ..Default::default()
        };
        let pr = parse_message_attachment(&rec);
        assert_eq!(pr.kind, AttachmentRenderKind::ContactCard);
        assert_eq!(pr.contact_uid, "777");
        assert_eq!(pr.title, "Hoàng Nam");

        let evt = DbMessage {
            msg_type: "group.event".into(),
            content_text: "Lan đã tham gia nhóm".into(),
            ..Default::default()
        };
        assert_eq!(parse_message_attachment(&evt).kind, AttachmentRenderKind::GroupEvent);
    }

    #[test]
    fn helpers_extract_urgency_seen_alias_and_board_summary() {
        let msg = DbMessage {
            extra_json: serde_json::json!({
                "urgency": 2,
                "seenUids": ["101", 202]
            })
            .to_string(),
            ..Default::default()
        };
        assert_eq!(message_urgency(&msg), 2);
        assert_eq!(message_seen_uids(&msg), vec!["101".to_string(), "202".to_string()]);

        let mut state = AppState::new(ThemeMode::Light);
        state.users.insert(
            "u1".into(),
            DbUser {
                uid: "u1".into(),
                display_name: "Nguyễn Văn A".into(),
                alias: "Anh A".into(),
                ..Default::default()
            },
        );
        assert_eq!(state.user_display_label("u1", "fallback"), "Anh A");
        assert_eq!(state.resolve_sender_real_name("u1", "fallback"), "Nguyễn Văn A");

        let topic = PinnedTopicItem {
            id: "t1".into(),
            topic_type: 2,
            params: serde_json::json!({
                "title": "Họp 14h chiều nay",
                "msgId": "9001",
                "cliMsgId": 77
            })
            .to_string(),
            ..Default::default()
        };
        assert_eq!(format_board_topic_summary(&topic), "Họp 14h chiều nay");
        assert_eq!(pinned_topic_jump_ids(&topic), (Some("9001".into()), Some(77)));
    }

    #[test]
    fn parse_message_attachment_handles_recommened_doodle_todo_reminder_and_webp_priority() {
        let misscall = DbMessage {
            msg_type: "chat.recommended".into(),
            content_json: serde_json::json!({
                "action": "recommened.misscall",
                "title": "sendBubbleMessage",
                "description": "sendBubbleMessage",
                "params": r#"{"isVideo": true}"#
            })
            .to_string(),
            ..Default::default()
        };
        let pm = parse_message_attachment(&misscall);
        assert_eq!(pm.kind, AttachmentRenderKind::CallLog);
        assert_eq!(pm.title, "Cuộc gọi video nhỡ");
        assert!(!pm.description.contains("sendBubbleMessage"));

        let calltime = DbMessage {
            msg_type: "chat.recommended".into(),
            content_json: serde_json::json!({
                "action": "recommened.calltime",
                "title": "sendBubbleMessage",
                "params": r#"{"duration": 125, "callType": 1}"#
            })
            .to_string(),
            ..Default::default()
        };
        let pc = parse_message_attachment(&calltime);
        assert_eq!(pc.kind, AttachmentRenderKind::CallLog);
        assert_eq!(pc.title, "Cuộc gọi video");
        assert_eq!(pc.duration_ms, 125_000);
        assert_eq!(pc.description, "Thời lượng 02:05");

        let rec_user = DbMessage {
            msg_type: "chat.recommended".into(),
            content_json: serde_json::json!({
                "action": "recommened.user",
                "thumb": "https://cdn/rec_u.jpg",
                "params": r#"{"uid":"888","dName":"Thảo Vy"}"#
            })
            .to_string(),
            ..Default::default()
        };
        let pu = parse_message_attachment(&rec_user);
        assert_eq!(pu.kind, AttachmentRenderKind::ContactCard);
        assert_eq!(pu.contact_uid, "888");
        assert_eq!(pu.title, "Thảo Vy");
        assert_eq!(pu.contact_avatar, "https://cdn/rec_u.jpg");

        let rec_group = DbMessage {
            msg_type: "chat.recommended".into(),
            content_json: serde_json::json!({
                "action": "recommened.group",
                "href": "https://zalo.me/g/abc123",
                "thumb": "https://cdn/grp.jpg",
                "params": r#"{"groupName":"Team Rust","totalMember":18}"#
            })
            .to_string(),
            ..Default::default()
        };
        let pg = parse_message_attachment(&rec_group);
        assert_eq!(pg.kind, AttachmentRenderKind::GroupInviteCard);
        assert_eq!(pg.title, "Team Rust");
        assert_eq!(pg.url, "https://zalo.me/g/abc123");
        assert_eq!(pg.member_count, 18);
        assert_eq!(pg.description, "18 thành viên");

        let rec_link = DbMessage {
            msg_type: "chat.recommended".into(),
            content_json: serde_json::json!({
                "action": "recommened.link",
                "href": "https://example.com/news",
                "title": "https://example.com/news",
                "params": r#"{"mediaTitle":"Tin tức công nghệ"}"#
            })
            .to_string(),
            ..Default::default()
        };
        let pl = parse_message_attachment(&rec_link);
        assert_eq!(pl.kind, AttachmentRenderKind::Link);
        assert_eq!(pl.title, "Tin tức công nghệ");

        let doodle = DbMessage {
            msg_type: "chat.doodle".into(),
            content_json: serde_json::json!({
                "href": "https://cdn/doodle.png",
                "thumb": "https://cdn/doodle_thumb.png"
            })
            .to_string(),
            ..Default::default()
        };
        let pd = parse_message_attachment(&doodle);
        assert_eq!(pd.kind, AttachmentRenderKind::Image);
        assert_eq!(pd.url, "https://cdn/doodle.png");

        let todo = DbMessage {
            msg_type: "chat.todo".into(),
            content_json: serde_json::json!({
                "params": r#"{"id":"td_99","content":"Hoàn thiện báo cáo","dueDate":1760000000,"assignTo":"u42","status":0}"#
            })
            .to_string(),
            ..Default::default()
        };
        let pt = parse_message_attachment(&todo);
        assert_eq!(pt.kind, AttachmentRenderKind::TodoCard);
        assert_eq!(pt.title, "Hoàn thiện báo cáo");
        assert_eq!(pt.item_id, "td_99");
        assert_eq!(pt.contact_uid, "u42");
        assert_eq!(pt.event_time_ms, 1_760_000_000_000);
        assert_eq!(pt.task_status, Some(0));

        let reminder = DbMessage {
            msg_type: "chat.reminder".into(),
            content_json: serde_json::json!({
                "params": r#"{"eventId":"ev_55","title":"Họp giao ban","startTime":1760003600000}"#
            })
            .to_string(),
            ..Default::default()
        };
        let prem = parse_message_attachment(&reminder);
        assert_eq!(prem.kind, AttachmentRenderKind::ReminderCard);
        assert_eq!(prem.title, "Họp giao ban");
        assert_eq!(prem.item_id, "ev_55");
        assert_eq!(prem.event_time_ms, 1_760_003_600_000);

        let sticker_static = StickerDetail {
            id: 1,
            cate_id: 2,
            sticker_url: "https://cdn/st.png".into(),
            sticker_webp_url: Some("https://cdn/st.webp".into()),
            sticker_sprite_url: "https://cdn/sprite.png".into(),
            total_frames: 1,
            ..Default::default()
        };
        assert_eq!(best_sticker_detail_url(&sticker_static), "https://cdn/st.webp");

        let sticker_anim = StickerDetail {
            total_frames: 8,
            ..sticker_static
        };
        assert_eq!(best_sticker_detail_url(&sticker_anim), "https://cdn/sprite.png");
    }

    #[test]
    fn wave2_settings_theme_and_attachment_parsing_work() {
        let sys_settings = AppSettings {
            theme: ThemeMode::System,
            custom_download_dir: Some(r"D:\Downloads\Zalo".into()),
            start_minimized: true,
            hidden_auto_lock_mins: 30,
            ..Default::default()
        };
        assert_eq!(AppSettings::default().hidden_auto_lock_mins, 15);
        let raw = serde_json::to_string(&sys_settings).expect("serialize system settings");
        assert!(raw.contains("\"system\""));
        let decoded: AppSettings = serde_json::from_str(&raw).expect("deserialize system settings");
        assert_eq!(decoded, sys_settings);

        let contact_ecard = DbMessage {
            msg_type: "chat.ecard".into(),
            content_json: serde_json::json!({
                "params": r#"{"uid":"7788","dName":"Tran B","phone":"0909123456","avatar":"https://cdn/a.jpg"}"#
            })
            .to_string(),
            ..Default::default()
        };
        let p_contact = parse_message_attachment(&contact_ecard);
        assert_eq!(p_contact.kind, AttachmentRenderKind::ContactCard);
        assert_eq!(p_contact.contact_uid, "7788");
        assert_eq!(p_contact.title, "Tran B");
        assert_eq!(p_contact.description, "0909123456");

        let chat_poll = DbMessage {
            msg_type: "chat.poll".into(),
            content_json: serde_json::json!({
                "params": r#"{"poll_id": 555, "question": "Họp mấy giờ?"}"#
            })
            .to_string(),
            ..Default::default()
        };
        let p_poll = parse_message_attachment(&chat_poll);
        assert_eq!(p_poll.kind, AttachmentRenderKind::Poll);
        assert_eq!(p_poll.poll_id, 555);
        assert_eq!(p_poll.title, "Họp mấy giờ?");

        let chat_call = DbMessage {
            msg_type: "chat.call".into(),
            content_json: serde_json::json!({
                "action": "recommened.misscall",
                "params": r#"{"isVideo": true}"#
            })
            .to_string(),
            ..Default::default()
        };
        let p_call = parse_message_attachment(&chat_call);
        assert_eq!(p_call.kind, AttachmentRenderKind::CallLog);
        assert_eq!(p_call.title, "Cuộc gọi video nhỡ");

        let chat_undo = DbMessage {
            msg_type: "chat.undo".into(),
            content_json: "{}".into(),
            ..Default::default()
        };
        let p_undo = parse_message_attachment(&chat_undo);
        assert_eq!(p_undo.kind, AttachmentRenderKind::Text);
        assert_eq!(p_undo.title, "Tin nhắn đã được thu hồi");

        let link_desc = DbMessage {
            msg_type: "chat.link".into(),
            content_json: serde_json::json!({
                "href": "https://example.org",
                "title": "Ví dụ",
                "desc": "Mô tả qua khóa desc"
            })
            .to_string(),
            ..Default::default()
        };
        let p_link = parse_message_attachment(&link_desc);
        assert_eq!(p_link.kind, AttachmentRenderKind::Link);
        assert_eq!(p_link.description, "Mô tả qua khóa desc");

        assert_eq!(
            quote_summary_line(&DbQuote {
                msg_type: "chat.poll".into(),
                ..Default::default()
            }),
            "[Bình chọn]"
        );
        assert_eq!(
            quote_summary_line(&DbQuote {
                msg_type: "chat.call".into(),
                ..Default::default()
            }),
            "[Cuộc gọi]"
        );
        assert_eq!(
            quote_summary_line(&DbQuote {
                msg_type: "chat.undo".into(),
                ..Default::default()
            }),
            "Tin nhắn đã được thu hồi"
        );

        let mut st = AppState::new(ThemeMode::Light);
        let th = ThreadKey::user("u1");
        let missing = std::env::temp_dir().join(format!(
            "zalorust_missing_attachment_{}",
            std::process::id()
        ));
        st.add_pending_files_for_thread(&th, vec![missing]);
        assert!(st.draft_for(&th).is_none());

        let dir = std::env::temp_dir();
        st.add_pending_files_for_thread(&th, vec![dir]);
        let draft = st.draft_for(&th).expect("folder attachment added");
        assert_eq!(draft.attachments.len(), 1);
        assert!(draft.attachments[0].is_folder);
        assert!(!draft.attachments[0].is_image);
    }

    #[test]
    fn wave2_settings_dnd_reactions_and_bake_annotations() {
        let defaults = AppSettings::default();
        assert_eq!(defaults.notification_volume, 0.7);
        assert_eq!(defaults.dnd_start_hour, 22);
        assert_eq!(defaults.dnd_end_hour, 7);
        assert!(defaults.voice_auto_play_next);
        assert!(defaults.send_photo_hd);
        assert_eq!(defaults.auto_download_max_mb, 25);
        assert_eq!(defaults.max_cache_mb, 512);
        assert_eq!(defaults.accent_preset, AccentPreset::ZaloBlue);

        let dnd_overnight = AppSettings {
            dnd_enabled: true,
            dnd_start_hour: 22,
            dnd_end_hour: 7,
            ..Default::default()
        };
        assert!(dnd_overnight.is_in_dnd_window(23));
        assert!(dnd_overnight.is_in_dnd_window(0));
        assert!(dnd_overnight.is_in_dnd_window(6));
        assert!(!dnd_overnight.is_in_dnd_window(7));
        assert!(!dnd_overnight.is_in_dnd_window(15));

        let aggregated = aggregate_reactions(&[
            DbReaction {
                uid: "u1".into(),
                icon: "/-heart".into(),
                r_type: 5,
                count: 4,
                ts: 100,
            },
            DbReaction {
                uid: "u2".into(),
                icon: "/-heart".into(),
                r_type: 5,
                count: 2,
                ts: 101,
            },
            DbReaction {
                uid: "u3".into(),
                icon: "/-strong".into(),
                r_type: 3,
                count: 0,
                ts: 102,
            },
        ]);
        assert_eq!(aggregated, vec![("❤️".into(), 6), ("👍".into(), 1)]);

        let mut st = AppState::new(ThemeMode::Light);
        let msg = DbMessage {
            id: 42,
            msg_id: "m-42".into(),
            msg_type: "webchat".into(),
            content_text: "hello".into(),
            content_json: serde_json::json!({ "title": "hello" }).to_string(),
            ..Default::default()
        };
        let first = st.cached_parsed_attachment(&msg);
        let second = st.cached_parsed_attachment(&msg);
        assert!(Arc::ptr_eq(&first, &second));

        let conv = DbConversation {
            thread_id: "u9".into(),
            thread_type: 0,
            labels_json: r#"["vip","work"]"#.into(),
            ..Default::default()
        };
        assert_eq!(st.cached_conv_label_ids(&conv), &["vip", "work"]);

        let mut rgba = vec![255u8; 40 * 40 * 4];
        bake_annotations_onto_rgba(
            &mut rgba,
            40,
            40,
            0,
            0,
            &[
                ScreenshotAnnotation {
                    tool: ScreenshotTool::Rect,
                    points: vec![(4.0, 4.0), (20.0, 20.0)],
                    color: [220, 40, 40, 255],
                    stroke_width: 2.0,
                    text: String::new(),
                },
                ScreenshotAnnotation {
                    tool: ScreenshotTool::Text,
                    points: vec![(22.0, 10.0)],
                    color: [10, 20, 200, 255],
                    stroke_width: 2.0,
                    text: "OK".into(),
                },
            ],
        );
        let rect_idx = (4 * 40 + 10) * 4;
        assert_ne!(rgba[rect_idx..rect_idx + 3], [255, 255, 255]);

        st.nav_tab = NavTab::Contacts;
        st.password_login.method = LoginMethod::PhonePassword;
        st.password_login.phone = "0912345678".into();
        st.password_login.password = "Secret123!".into();
        st.password_login.captcha_text = "ABCD".into();
        st.password_login.captcha_token = "tok".into();
        st.password_login.failure_count = 2;
        st.password_login.selected_answers = vec!["101".into()];
        st.login_proxy_open = true;
        st.reset_for_logout();
        assert_eq!(st.nav_tab, NavTab::Messages);
        assert_eq!(st.password_login.method, LoginMethod::Qr);
        assert!(st.password_login.password.is_empty());
        assert!(st.password_login.captcha_text.is_empty());
        assert!(st.password_login.captcha_token.is_empty());
        assert_eq!(st.password_login.failure_count, 0);
        assert!(st.password_login.selected_answers.is_empty());
        assert!(!st.login_proxy_open);
        assert!(!st.password_login.often_countries.is_empty());

        let vp = VideoPlayerState::new_loading("m1".into(), "https://ex/v.mp4".into(), "v".into());
        assert_eq!(vp.playback_speed, 1.0);
        assert!(vp.loading);

        let dir = std::env::temp_dir().join(format!("zalorust_state_dir_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let thread = ThreadKey::user("u100");
        st.add_pending_files_for_thread(&thread, vec![dir.clone()]);
        let atts = &st.drafts.get(&thread).unwrap().attachments;
        assert_eq!(atts.len(), 1);
        assert!(atts[0].is_folder);
        let _ = std::fs::remove_dir_all(&dir);

        let legacy_settings: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy_settings.app_lock_timeout_mins, 0);
        assert_eq!(legacy_settings.translate_target_lang, "vi");
        assert!(legacy_settings.spellcheck_enabled);
        assert!(!legacy_settings.always_on_top);
        assert!(legacy_settings.send_typing_enabled);
        assert!(legacy_settings.show_typing_indicator);
        assert_eq!(legacy_settings.excel_paste_mode, ExcelPasteMode::Ask);
        assert!(!legacy_settings.use_system_proxy);
        assert!(!legacy_settings.zalo_uri_registered);
        assert!(legacy_settings.archived_chat_status);
        assert!(legacy_settings.quick_message_status);
        assert_eq!(legacy_settings.voice_playback_speed, 1.0);
    }

    #[test]
    fn wave3a_vietnamese_text_baking_renders_crisp_colored_pixels() {
        let w = 280u32;
        let h = 80u32;
        let mut rgba = vec![255u8; (w as usize) * (h as usize) * 4];
        let text_color = [210, 35, 45, 255];
        bake_annotations_onto_rgba(
            &mut rgba,
            w,
            h,
            10,
            5,
            &[ScreenshotAnnotation {
                tool: ScreenshotTool::Text,
                points: vec![(20.0, 15.0)],
                color: text_color,
                stroke_width: 20.0,
                text: "Tiếng Việt có dấu Ắ Ệ ỳ".into(),
            }],
        );
        let colored_pixels = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[0] < 245 && px[1] < 245 && px[2] < 245 && px[3] > 0)
            .count();
        assert!(
            colored_pixels > 20,
            "expected non-empty colored Vietnamese text pixels, found {colored_pixels}"
        );

        let mut small_rgba = vec![255u8; (w as usize) * (h as usize) * 4];
        bake_annotations_onto_rgba(
            &mut small_rgba,
            w,
            h,
            0,
            0,
            &[ScreenshotAnnotation {
                tool: ScreenshotTool::Text,
                points: vec![(10.0, 10.0)],
                color: text_color,
                stroke_width: 2.5,
                text: "Chào".into(),
            }],
        );
        let mut medium_rgba = vec![255u8; (w as usize) * (h as usize) * 4];
        bake_annotations_onto_rgba(
            &mut medium_rgba,
            w,
            h,
            0,
            0,
            &[ScreenshotAnnotation {
                tool: ScreenshotTool::Text,
                points: vec![(10.0, 10.0)],
                color: text_color,
                stroke_width: 7.5,
                text: "Chào".into(),
            }],
        );
        let count_colored = |buf: &[u8]| {
            buf.as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[0] < 245 && px[1] < 245 && px[2] < 245 && px[3] > 0)
                .count()
        };
        let small_count = count_colored(&small_rgba);
        let medium_count = count_colored(&medium_rgba);
        assert!(small_count > 10 && medium_count > small_count);
    }

    #[test]
    fn wave3a_reset_for_logout_clears_caches_and_new_state() {
        let mut st = AppState::new(ThemeMode::Light);
        st.custom_stickers.push(CustomStickerItem {
            id: "s1".into(),
            name: "test".into(),
            file_path: PathBuf::from("test.png"),
            width: 64,
            height: 64,
            uploaded_url: None,
        });
        st.emoji_statuses.insert(
            "u1".into(),
            zalo_proto::EmojiStatusItem {
                owner_id: "u1".into(),
                ..Default::default()
            },
        );
        st.emoji_status_configs.insert(
            "e1".into(),
            zalo_proto::EmojiStatusConfigItem {
                id: "e1".into(),
                ..Default::default()
            },
        );
        st.bank_transfer.banks.push(zalo_proto::BankInfo {
            bin: "970415".into(),
            ..Default::default()
        });
        st.bank_transfer.cards.push(zalo_proto::BankCardItem {
            account_id: 1,
            ..Default::default()
        });
        st.transfer_items.insert(
            "up:1".into(),
            TransferItem {
                key: "up:1".into(),
                filename: "a.pdf".into(),
                ..Default::default()
            },
        );
        st.active_message_effect = Some(ActiveMessageEffect {
            id: 9,
            title: "effect".into(),
            kind: 1,
            started_ms: 100,
            duration_ms: 1000,
        });
        st.ocr_state.text = "ocr".into();
        st.ocr_state.target_thread = Some(ThreadKey::user("u1"));
        st.doc_preview_state.per_page_scale.insert(0, 1.5);
        st.doc_preview_state.opened_from_thread = Some(ThreadKey::group("g1"));
        st.active_picker_viewport = Some(egui::ViewportId::from_hash_of("picker"));
        let th_scroll = ThreadKey::user("u_scroll");
        st.selected_thread = Some(th_scroll.clone());
        st.request_scroll_to_bottom(&th_scroll);
        assert!(st.scroll_to_bottom_pending);
        assert!(st.take_scroll_to_bottom(&th_scroll));
        assert!(!st.take_scroll_to_bottom(&th_scroll));
        assert!(!st.scroll_to_bottom_pending);
        st.request_scroll_to_bottom(&th_scroll);
        st.emoji_reaction_picker_open = true;
        st.emoji_picker_reaction_target = Some((th_scroll.clone(), "m1".into()));
        st.bank_transfer.editing_account_id = Some(42);
        st.reset_transient_modal_state();
        assert!(!st.emoji_reaction_picker_open);
        assert!(st.emoji_picker_reaction_target.is_none());
        assert!(st.bank_transfer.editing_account_id.is_none());
        assert!(st.doc_preview_state.per_page_scale.is_empty());
        assert!(st.doc_preview_state.opened_from_thread.is_none());
        st.doc_preview_state.per_page_scale.insert(1, 2.0);
        st.doc_preview_state.opened_from_thread = Some(ThreadKey::user("u2"));
        st.emoji_reaction_picker_open = true;
        st.incoming_friend_requests
            .push(zalo_proto::RecommendedFriendItem {
                user_id: "u2".into(),
                ..Default::default()
            });
        st.windows_recent_files.push(crate::platform::RecentOsFile {
            name: "doc.pdf".into(),
            path: PathBuf::from("doc.pdf"),
            size_bytes: 10,
            modified_ms: 1,
        });
        st.my_documents.items.push(zalo_store::DbMediaStoreItem {
            item_id: "m1".into(),
            ..Default::default()
        });
        st.app_lock.locked = true;
        st.app_lock.unlock_input = "1234".into();
        st.app_lock.unlock_error = Some("err".into());
        st.app_lock.last_activity_ms = 555;
        st.advance_ui_frame();
        st.texture_access_tick = 17;
        st.texture_last_used.insert("k".into(), (1, 17));
        st.animated_image_last_frame.insert("ak".into(), 1);

        st.reset_for_logout();

        assert!(st.textures.is_empty());
        assert!(st.texture_lru.is_empty());
        assert!(st.texture_last_used.is_empty());
        assert!(st.animated_image_last_frame.is_empty());
        assert_eq!(st.ui_frame_seq, 0);
        assert_eq!(st.texture_access_tick, 0);
        assert!(st.custom_stickers.is_empty());
        assert!(st.emoji_statuses.is_empty());
        assert!(st.emoji_status_configs.is_empty());
        assert!(st.bank_transfer.banks.is_empty());
        assert!(st.bank_transfer.cards.is_empty());
        assert!(st.transfer_items.is_empty());
        assert!(st.active_message_effect.is_none());
        assert!(st.ocr_state.text.is_empty());
        assert!(st.ocr_state.target_thread.is_none());
        assert!(st.doc_preview_state.per_page_scale.is_empty());
        assert!(st.doc_preview_state.opened_from_thread.is_none());
        assert!(st.active_picker_viewport.is_none());
        assert!(st.scroll_to_bottom_threads.is_empty());
        assert!(!st.scroll_to_bottom_pending);
        assert!(!st.emoji_reaction_picker_open);
        assert!(st.incoming_friend_requests.is_empty());
        assert!(st.windows_recent_files.is_empty());
        assert!(st.my_documents.items.is_empty());
        assert!(!st.app_lock.locked);
        assert!(st.app_lock.unlock_input.is_empty());
        assert!(st.app_lock.unlock_error.is_none());
        assert_eq!(st.app_lock.last_activity_ms, 0);
    }

    #[test]
    fn wave3a_parse_message_attachment_handles_group_event_and_e2ee() {
        let chat_group_evt = DbMessage {
            msg_type: "chat.group.event".into(),
            content_text: "Minh đã đổi tên nhóm".into(),
            ..Default::default()
        };
        let parsed_evt = parse_message_attachment(&chat_group_evt);
        assert_eq!(parsed_evt.kind, AttachmentRenderKind::GroupEvent);

        let chat_e2ee = DbMessage {
            msg_type: "chat.e2ee".into(),
            content_text: r#"{"cipher":"deadbeef1234","iv":"abcd"}"#.into(),
            content_json: serde_json::json!({
                "title": "raw_cipher_payload",
                "params": r#"{"cipher":"deadbeef1234"}"#
            })
            .to_string(),
            ..Default::default()
        };
        let parsed_e2ee = parse_message_attachment(&chat_e2ee);
        assert_eq!(parsed_e2ee.kind, AttachmentRenderKind::SystemOrOther);
        assert_eq!(parsed_e2ee.title, "Tin nhắn được mã hóa đầu cuối");
        assert!(!parsed_e2ee.title.contains("deadbeef"));

        let group_e2ee = DbMessage {
            msg_type: "group.e2ee".into(),
            content_json: serde_json::json!("raw_ciphertext_string").to_string(),
            ..Default::default()
        };
        let parsed_group_e2ee = parse_message_attachment(&group_e2ee);
        assert_eq!(parsed_group_e2ee.kind, AttachmentRenderKind::SystemOrOther);
        assert_eq!(parsed_group_e2ee.title, "Tin nhắn được mã hóa đầu cuối");
    }

    #[test]
    fn wave3a_app_settings_backward_compatible_deserialization() {
        let legacy_json = serde_json::json!({
            "close_to_tray": false,
            "font_scale": 1.25,
            "theme": "dark",
            "voice_playback_speed": 1.5
        })
        .to_string();
        let decoded: AppSettings =
            serde_json::from_str(&legacy_json).expect("deserialize legacy AppSettings JSON");
        assert!(!decoded.close_to_tray);
        assert_eq!(decoded.font_scale, 1.25);
        assert_eq!(decoded.theme, ThemeMode::Dark);
        assert_eq!(decoded.voice_playback_speed, 1.5);
        assert_eq!(decoded.audio_output_device_id, None);
        assert_eq!(decoded.ui_language, "vi");
        assert!(decoded.sticker_suggestions_enabled);
        assert!(decoded.auto_play_animated_stickers);
        assert!(decoded.link_preview_enabled);
        assert!(decoded.double_click_react_enabled);
        assert_eq!(decoded.toggle_window_hotkey_mods, 0);
        assert_eq!(decoded.toggle_window_hotkey_vk, 0);
        assert_eq!(decoded.high_contrast_override, None);
        assert!(decoded.mic_noise_gate);
        assert!(decoded.mic_auto_gain);
        assert!(decoded.ai_translate_suggest_enabled);

        let custom = AppSettings {
            audio_output_device_id: Some("dev-spk-1".into()),
            ui_language: "en".into(),
            sticker_suggestions_enabled: false,
            auto_play_animated_stickers: false,
            link_preview_enabled: false,
            double_click_react_enabled: false,
            toggle_window_hotkey_mods: 6,
            toggle_window_hotkey_vk: 0x5A,
            high_contrast_override: Some(true),
            mic_noise_gate: false,
            mic_auto_gain: false,
            ai_translate_suggest_enabled: false,
            ..Default::default()
        };
        let encoded = serde_json::to_string(&custom).expect("serialize custom AppSettings");
        let roundtrip: AppSettings =
            serde_json::from_str(&encoded).expect("roundtrip custom AppSettings");
        assert_eq!(roundtrip, custom);
    }

    #[test]
    fn wave3a_parse_message_attachment_handles_oa_bank_call_miniapp_catalog_and_fallbacks() {
        let oa_msg = DbMessage {
            msg_type: "oa.transaction".into(),
            content_json: serde_json::json!({
                "href": "https://oa.zalo.me/order/99",
                "params": r#"{"oaid":"oa_123","title":"Xác nhận đơn hàng","description":"Đơn #99 đã giao","templateId":"tpl_7","thumbUrl":"https://cdn/oa.png"}"#
            })
            .to_string(),
            ..Default::default()
        };
        let p_oa = parse_message_attachment(&oa_msg);
        assert_eq!(p_oa.kind, AttachmentRenderKind::OaZinstant);
        assert_eq!(p_oa.title, "Xác nhận đơn hàng");
        assert_eq!(p_oa.description, "Đơn #99 đã giao");
        assert_eq!(p_oa.contact_uid, "oa_123");
        assert_eq!(p_oa.item_id, "tpl_7");
        assert_eq!(p_oa.url, "https://oa.zalo.me/order/99");
        assert_eq!(p_oa.thumb_url, "https://cdn/oa.png");

        let bank_msg = DbMessage {
            msg_type: "chat.bank".into(),
            content_json: serde_json::json!({
                "params": r#"{"bankName":"Vietcombank","binBank":"970436","numAccBank":"0123456789","nameAccBank":"NGUYEN VAN A","amount":250000,"memo":"Tien an trua","qrCodeUrl":"https://cdn/qr.png"}"#
            })
            .to_string(),
            ..Default::default()
        };
        let p_bank = parse_message_attachment(&bank_msg);
        assert_eq!(p_bank.kind, AttachmentRenderKind::BankCard);
        assert_eq!(p_bank.bank_name, "Vietcombank");
        assert_eq!(p_bank.bank_bin, "970436");
        assert_eq!(p_bank.bank_account_num, "0123456789");
        assert_eq!(p_bank.bank_account_name, "NGUYEN VAN A");
        assert_eq!(p_bank.bank_amount, "250000");
        assert_eq!(p_bank.description, "Tien an trua");
        assert_eq!(p_bank.url, "https://cdn/qr.png");

        let call_video = DbMessage {
            msg_type: "call.video".into(),
            content_json: serde_json::json!({
                "params": r#"{"duration":90}"#
            })
            .to_string(),
            ..Default::default()
        };
        let p_call = parse_message_attachment(&call_video);
        assert_eq!(p_call.kind, AttachmentRenderKind::CallLog);
        assert_eq!(p_call.title, "Cuộc gọi video");
        assert_eq!(p_call.duration_ms, 90_000);
        assert_eq!(p_call.description, "Thời lượng 01:30");

        let miniapp_msg = DbMessage {
            msg_type: "miniapp".into(),
            content_json: serde_json::json!({
                "href": "https://mini.zalo.me/app/42",
                "params": r#"{"appId":"app_42","appName":"Đặt xe","description":"Đặt xe nhanh","icon":"https://cdn/mini.png"}"#
            })
            .to_string(),
            ..Default::default()
        };
        let p_mini = parse_message_attachment(&miniapp_msg);
        assert_eq!(p_mini.kind, AttachmentRenderKind::MiniApp);
        assert_eq!(p_mini.title, "Đặt xe");
        assert_eq!(p_mini.description, "Đặt xe nhanh");
        assert_eq!(p_mini.item_id, "app_42");
        assert_eq!(p_mini.thumb_url, "https://cdn/mini.png");

        let catalog_msg = DbMessage {
            msg_type: "chat.catalog".into(),
            content_json: serde_json::json!({
                "params": r#"{"catalogId":"cat_1","productId":"prod_2","productName":"Áo thun","price":"199.000đ","photos":["https://cdn/p1.jpg"]}"#
            })
            .to_string(),
            ..Default::default()
        };
        let p_cat = parse_message_attachment(&catalog_msg);
        assert_eq!(p_cat.kind, AttachmentRenderKind::CatalogProduct);
        assert_eq!(p_cat.catalog_id, "cat_1");
        assert_eq!(p_cat.product_id, "prod_2");
        assert_eq!(p_cat.product_price, "199.000đ");
        assert_eq!(p_cat.title, "Áo thun");
        assert_eq!(p_cat.thumb_url, "https://cdn/p1.jpg");

        let deleted_msg = DbMessage {
            msg_type: "chat.delete.everyone".into(),
            ..Default::default()
        };
        let p_del = parse_message_attachment(&deleted_msg);
        assert_eq!(p_del.kind, AttachmentRenderKind::Deleted);
        assert!(p_del.is_deleted);

        let ecard_msg = DbMessage {
            msg_type: "chat.ecard".into(),
            content_json: serde_json::json!({
                "params": r#"{"title":"Thiệp chúc mừng","greeting":"Chúc sức khỏe","stickerUrl":"https://cdn/st.png"}"#
            })
            .to_string(),
            ..Default::default()
        };
        let p_ecard = parse_message_attachment(&ecard_msg);
        assert_eq!(p_ecard.kind, AttachmentRenderKind::Ecard);
        assert_eq!(p_ecard.ecard_greeting, "Chúc sức khỏe");
        assert_eq!(p_ecard.ecard_sticker_url, "https://cdn/st.png");

        let todo_msg = DbMessage {
            msg_type: "chat.todo".into(),
            content_json: serde_json::json!({
                "params": r#"{"id":"td1","content":"Review","assignees":["u1","u2"]}"#
            })
            .to_string(),
            ..Default::default()
        };
        let p_todo = parse_message_attachment(&todo_msg);
        assert_eq!(p_todo.kind, AttachmentRenderKind::TodoCard);
        assert_eq!(p_todo.assignees, vec!["u1".to_string(), "u2".to_string()]);
        assert_eq!(p_todo.contact_uid, "u1");

        let rem_msg = DbMessage {
            msg_type: "chat.reminder".into(),
            content_json: serde_json::json!({
                "params": r#"{"eventId":"ev1","title":"Họp tuần","startTime":1760000000,"repeat":2,"creatorUid":"u9"}"#
            })
            .to_string(),
            ..Default::default()
        };
        let p_rem = parse_message_attachment(&rem_msg);
        assert_eq!(p_rem.kind, AttachmentRenderKind::ReminderCard);
        assert_eq!(p_rem.repeat, 2);
        assert_eq!(p_rem.creator_uid, "u9");

        let video_dims = DbMessage {
            msg_type: "chat.video.msg".into(),
            content_json: serde_json::json!({
                "params": r#"{"totalSize":4096,"video_width":1920,"video_height":1080}"#
            })
            .to_string(),
            ..Default::default()
        };
        let p_vid = parse_message_attachment(&video_dims);
        assert_eq!(p_vid.kind, AttachmentRenderKind::Video);
        assert_eq!(p_vid.file_size, 4096);
        assert_eq!((p_vid.width, p_vid.height), (1920, 1080));

        for (msg_type, expected) in [
            ("chat.bank", "[Chuyển khoản ngân hàng]"),
            ("miniapp", "[Mini App]"),
            ("chat.catalog", "[Sản phẩm]"),
            ("chat.zinstant", "[Thẻ tương tác]"),
            ("oa.promotion", "[Tin nhắn Official Account]"),
            ("call.video", "[Cuộc gọi]"),
            ("chat.delete", "[Tin nhắn đã bị xóa]"),
        ] {
            let q = DbQuote {
                msg_type: msg_type.into(),
                ..Default::default()
            };
            assert_eq!(quote_summary_line(&q), expected);
        }
    }

    #[test]
    fn wave3a_reset_for_logout_clears_wave3_fields() {
        let mut st = AppState::new(ThemeMode::Light);
        let th = ThreadKey::user("u1");
        st.conv_search = "abc".into();
        st.contacts_search = "xyz".into();
        st.friend_suggestion_greeting = "custom".into();
        st.cache_size_bytes = 999;
        st.thread_scroll_offsets.insert(th.clone(), 42.0);
        st.thread_pinned_to_bottom.insert(th.clone());
        st.thread_has_newer_window.insert(th.clone());
        st.storage_breakdown.push(ThreadStorageEntry {
            thread: th.clone(),
            title: "U1".into(),
            message_count: 10,
            estimated_bytes: 2048,
        });
        st.storage_breakdown_loading = true;
        st.selected_label_ids.push("lbl1".into());
        st.conv_list_banner = Some(ConvListBannerState {
            banner_id: "b1".into(),
            title: "Notice".into(),
            action_url: "https://zalo.me".into(),
            dismissed: false,
        });
        st.offline_queue_count = 3;
        st.giphy_categories.push(zalo_proto::models::GiphyCategoryItem::default());
        st.sticker_suggest_keywords.push("haha".into());
        st.inline_link_previews.insert(
            "https://example.com".into(),
            zalo_proto::models::ParsedLinkResponse::default(),
        );
        st.inline_link_preview_requested.insert("https://example.com".into());
        st.pending_drag_out = Some(vec![PathBuf::from("file.txt")]);
        st.pending_composer_paste_thread = Some(th.clone());
        st.thread_suppress_append_scroll.insert(th.clone());
        st.important_messages.push(DbMessage::default());
        st.important_messages_loading = true;
        st.important_messages_has_more = true;
        st.important_messages_last_id = Some("imp1".into());
        st.community_quota_by_group
            .insert("g1".into(), serde_json::json!({"quota": 10}));
        st.ai_compose_translation_suggestion =
            Some((th.clone(), "hello".into(), "xin chào".into()));
        st.mic_test_active = true;
        st.mic_test_level = 0.75;
        st.mic_test_loopback = true;
        st.qr_webcam_scanning = true;
        st.contact_tab_last_read_ts = 1_700_000_000;
        st.mobile_sync = MobileSyncProgress {
            phase: MobileSyncPhase::DownloadingMessages,
            sync_id: Some("sync_123".into()),
            status_message: "Đang tải tin nhắn...".into(),
            can_wake_mobile: true,
            ..Default::default()
        };
        st.profile_loading_uids.insert("u2".into());
        st.profile_extra_by_uid.insert(
            "u2".into(),
            ProfileExtraCache {
                photos: vec!["https://cdn/p.jpg".into()],
                bk_photos: Vec::new(),
                group_ids: vec!["g1".into()],
                fetched_at_ms: 1000,
            },
        );
        st.full_avatar_by_uid.insert(
            "u2".into(),
            FullAvatarInfo {
                full_avatar: "https://cdn/full.jpg".into(),
                bk_full_avatar: String::new(),
            },
        );
        st.biz_profile_by_uid.insert(
            "u2".into(),
            zalo_proto::BizProfileInfo {
                desc: "Shop".into(),
                ..Default::default()
            },
        );
        st.profile_fetched_uids.insert("u2".into());
        st.profile_fetch_errors.insert("u3".into(), "err".into());
        st.common_groups_loaded_uids.insert("u2".into());
        st.common_groups_loading_uids.insert("u2".into());
        st.friend_req_status_by_uid
            .insert("u2".into(), FriendRequestStatus::default());
        st.profile_rank_by_uid.insert("u2".into(), "gold".into());
        st.avatar_history_loading = true;
        st.avatar_history_error = Some("err".into());
        st.avatar_history_busy = true;
        st.avatar_history_upload_path = Some(PathBuf::from("avatar.png"));
        st.profile_action_busy_uids.insert("u2".into());
        st.push_profile_return(ModalKind::UserProfile("me".into()));
        st.catalog_inspected_product_id = Some(("cat1".into(), "prod1".into()));
        st.password_login.auth_otp_code = "123456".into();
        st.password_login.auth_otp_sent = true;
        st.password_login.auth_otp_token = "otp_tok".into();
        st.password_login.auth_otp_enk = "otp_enk".into();
        st.password_login.auth_new_password = "NewPass1!".into();
        st.password_login.auth_confirm_password = "NewPass1!".into();
        st.password_login.auth_otp_status = Some("sent".into());

        st.reset_for_logout();

        assert!(st.conv_search.is_empty());
        assert!(st.contacts_search.is_empty());
        assert_eq!(st.friend_suggestion_greeting, "Xin chào, kết bạn với mình nhé!");
        assert_eq!(st.cache_size_bytes, 0);
        assert!(st.thread_scroll_offsets.is_empty());
        assert!(st.thread_pinned_to_bottom.is_empty());
        assert!(st.thread_has_newer_window.is_empty());
        assert!(st.storage_breakdown.is_empty());
        assert!(!st.storage_breakdown_loading);
        assert!(st.selected_label_ids.is_empty());
        assert!(st.conv_list_banner.is_none());
        assert_eq!(st.offline_queue_count, 0);
        assert!(st.giphy_categories.is_empty());
        assert!(st.sticker_suggest_keywords.is_empty());
        assert!(st.inline_link_previews.is_empty());
        assert!(st.inline_link_preview_requested.is_empty());
        assert!(st.pending_drag_out.is_none());
        assert!(st.pending_composer_paste_thread.is_none());
        assert!(st.thread_suppress_append_scroll.is_empty());
        assert!(st.important_messages.is_empty());
        assert!(!st.important_messages_loading);
        assert!(!st.important_messages_has_more);
        assert!(st.important_messages_last_id.is_none());
        assert!(st.community_quota_by_group.is_empty());
        assert!(st.ai_compose_translation_suggestion.is_none());
        assert!(!st.mic_test_active);
        assert_eq!(st.mic_test_level, 0.0);
        assert!(!st.mic_test_loopback);
        assert!(!st.qr_webcam_scanning);
        assert_eq!(st.contact_tab_last_read_ts, 0);
        assert_eq!(st.mobile_sync.phase, MobileSyncPhase::Idle);
        assert!(st.mobile_sync.sync_id.is_none());
        assert!(!st.mobile_sync.is_active());
        assert!(st.profile_loading_uids.is_empty());
        assert!(st.profile_extra_by_uid.is_empty());
        assert!(st.full_avatar_by_uid.is_empty());
        assert!(st.biz_profile_by_uid.is_empty());
        assert!(st.profile_fetched_uids.is_empty());
        assert!(st.profile_fetch_errors.is_empty());
        assert!(st.common_groups_loaded_uids.is_empty());
        assert!(st.common_groups_loading_uids.is_empty());
        assert!(st.friend_req_status_by_uid.is_empty());
        assert!(st.profile_rank_by_uid.is_empty());
        assert!(!st.avatar_history_loading);
        assert!(st.avatar_history_error.is_none());
        assert!(!st.avatar_history_busy);
        assert!(st.avatar_history_upload_path.is_none());
        assert!(st.profile_action_busy_uids.is_empty());
        assert!(st.profile_return_stack.is_empty());
        assert!(st.catalog_inspected_product_id.is_none());
        assert!(st.password_login.auth_otp_code.is_empty());
        assert!(!st.password_login.auth_otp_sent);
        assert!(st.password_login.auth_otp_token.is_empty());
        assert!(st.password_login.auth_otp_enk.is_empty());
        assert!(st.password_login.auth_new_password.is_empty());
        assert!(st.password_login.auth_confirm_password.is_empty());
        assert!(st.password_login.auth_otp_status.is_none());
    }

    #[test]
    fn wave4a_reset_for_logout_clears_voip_e2ee_zcloud_and_sensitive_fields() {
        let mut st = AppState::new(ThemeMode::Light);
        let th = ThreadKey::user("u404");

        st.contacts_tab = ContactsSubTab::Requests;
        st.last_typing_sent_ms = 99_999;
        st.next_attachment_id = 42;
        st.show_toast("old notice", true);
        st.password_login.phone = "0901234567".into();
        st.password_login.enterprise_email = "user@corp.example".into();
        st.account_switch.active_uid = Some("u_prev".into());
        st.account_switch.switching = true;

        st.hidden_pin_md5 = Some("deadbeef".into());
        st.hidden_unlocked_until_ms = 9_999_999;
        st.popout_threads.push(th.clone());
        st.popout_always_on_top.insert(th.clone());
        st.drafts.entry(th.clone()).or_default().text = "secret draft".into();
        st.transfer_progress.insert("dl1".into(), (0.5, 50, 100));
        st.transfer_items.insert(
            "dl1".into(),
            TransferItem {
                key: "dl1".into(),
                filename: "secret.zip".into(),
                ..Default::default()
            },
        );
        st.incoming_call = Some(VoipCallDetail {
            call_id: Some("call_1".into()),
            caller_id: Some("u2".into()),
            ..Default::default()
        });
        st.modal = ModalKind::IncomingCall(VoipCallDetail {
            call_id: Some("call_1".into()),
            ..Default::default()
        });
        st.app_lock = AppLockState {
            enabled: true,
            locked: true,
            timeout_mins: 5,
            unlock_input: "9999".into(),
            unlock_error: Some("wrong".into()),
            last_activity_ms: 12345,
        };

        st.voip = VoipUiState {
            phase: VoipCallPhase::Active,
            in_call: true,
            call_id: Some("c1".into()),
            peer_uid: Some("u2".into()),
            group_id: Some("g1".into()),
            peer_name: "Minh".into(),
            peer_avatar: "https://ava.jpg".into(),
            is_video: true,
            is_group: true,
            status_text: "Connected".into(),
            connected_at_ms: Some(12345),
            mic_muted: true,
            speaker_muted: true,
            camera_enabled: true,
            remote_camera_enabled: true,
            minimized: true,
            local_mic_level: 0.4,
            remote_audio_level: 0.6,
            local_video_frame: Some((2, 2, vec![1; 16])),
            remote_video_frame: Some((2, 2, vec![2; 16])),
            remote_group_frames: HashMap::new(),
            local_video_rev: 0,
            remote_video_rev: 0,
            video_frame_rev: 9,
        };
        st.e2ee = E2eeUiState {
            initialized: true,
            device_id: 7,
            registration_id: 42,
            enabled_thread_uids: HashSet::from(["u2".into()]),
            waiting_ack_uids: HashSet::from(["u3".into()]),
            enabled_group_ids: HashSet::from(["g1".into()]),
            waiting_group_ids: HashSet::from(["g2".into()]),
            last_error: Some("err".into()),
        };
        st.zcloud = ZCloudUiState {
            active_tab: ZCloudTab::Backup,
            filter: ZCloudMediaFilter::Videos,
            sort_by_size: true,
            loading: true,
            has_rsa_key: true,
            rsa_key_version: 3,
            local_usage_bytes: 1024,
            local_item_count: 5,
            items: vec![DbZCloudItem::default()],
            offset: 50,
            has_more: true,
            selected_noise_ids: HashSet::from(["n1".into()]),
            bulk_progress: Some((1, 5)),
            key_sync_status: Some("synced".into()),
            backup_status: Some("restoring".into()),
            pc2mb_uploading: true,
            pc2mb_progress: 0.4,
            pc2mb_status: Some("uploading".into()),
            error: Some("fail".into()),
            ..Default::default()
        };
        st.media_store_tags.insert("m1".into(), "tag1".into());
        st.doc_preview_gen = 3;

        st.reset_for_logout();

        assert_eq!(st.contacts_tab, ContactsSubTab::Friends);
        assert_eq!(st.last_typing_sent_ms, 0);
        assert_eq!(st.next_attachment_id, 1);
        assert!(st.toast.is_none());
        assert!(st.password_login.phone.is_empty());
        assert!(st.password_login.enterprise_email.is_empty());
        assert!(st.account_switch.active_uid.is_none());
        assert!(st.account_switch.switching);

        assert!(st.hidden_pin_md5.is_none());
        assert_eq!(st.hidden_unlocked_until_ms, 0);
        assert!(st.popout_threads.is_empty());
        assert!(st.popout_always_on_top.is_empty());
        assert!(st.drafts.is_empty());
        assert!(st.transfer_progress.is_empty());
        assert!(st.transfer_items.is_empty());
        assert!(st.incoming_call.is_none());
        assert!(matches!(st.modal, ModalKind::None));

        assert!(!st.app_lock.enabled);
        assert!(!st.app_lock.locked);
        assert_eq!(st.app_lock.timeout_mins, 0);
        assert!(st.app_lock.unlock_input.is_empty());
        assert!(st.app_lock.unlock_error.is_none());
        assert_eq!(st.app_lock.last_activity_ms, 0);

        assert_eq!(st.voip.phase, VoipCallPhase::Idle);
        assert!(!st.voip.in_call);
        assert!(st.voip.call_id.is_none());
        assert!(st.voip.peer_uid.is_none());
        assert!(st.voip.group_id.is_none());
        assert!(st.voip.peer_name.is_empty());
        assert!(st.voip.peer_avatar.is_empty());
        assert!(!st.voip.is_video);
        assert!(!st.voip.is_group);
        assert!(st.voip.status_text.is_empty());
        assert!(st.voip.connected_at_ms.is_none());
        assert!(!st.voip.mic_muted);
        assert!(!st.voip.speaker_muted);
        assert!(!st.voip.camera_enabled);
        assert!(!st.voip.remote_camera_enabled);
        assert!(!st.voip.minimized);
        assert_eq!(st.voip.local_mic_level, 0.0);
        assert_eq!(st.voip.remote_audio_level, 0.0);
        assert!(st.voip.local_video_frame.is_none());
        assert!(st.voip.remote_video_frame.is_none());
        assert_eq!(st.voip.video_frame_rev, 0);

        assert!(!st.e2ee.initialized);
        assert_eq!(st.e2ee.device_id, 0);
        assert_eq!(st.e2ee.registration_id, 0);
        assert!(st.e2ee.enabled_thread_uids.is_empty());
        assert!(st.e2ee.waiting_ack_uids.is_empty());
        assert!(st.e2ee.enabled_group_ids.is_empty());
        assert!(st.e2ee.waiting_group_ids.is_empty());
        assert!(st.e2ee.last_error.is_none());

        assert_eq!(st.zcloud.active_tab, ZCloudTab::Overview);
        assert_eq!(st.zcloud.filter, ZCloudMediaFilter::All);
        assert!(!st.zcloud.sort_by_size);
        assert!(!st.zcloud.loading);
        assert!(!st.zcloud.has_rsa_key);
        assert_eq!(st.zcloud.rsa_key_version, 0);
        assert_eq!(st.zcloud.local_usage_bytes, 0);
        assert_eq!(st.zcloud.local_item_count, 0);
        assert!(st.zcloud.items.is_empty());
        assert_eq!(st.zcloud.offset, 0);
        assert!(!st.zcloud.has_more);
        assert!(st.zcloud.selected_noise_ids.is_empty());
        assert!(st.zcloud.bulk_progress.is_none());
        assert!(st.zcloud.key_sync_status.is_none());
        assert!(st.zcloud.backup_status.is_none());
        assert!(!st.zcloud.pc2mb_uploading);
        assert_eq!(st.zcloud.pc2mb_progress, 0.0);
        assert!(st.zcloud.pc2mb_status.is_none());
        assert!(st.zcloud.error.is_none());
        assert!(st.media_store_tags.is_empty());
        assert_eq!(st.doc_preview_gen, 0);
    }

    #[test]
    fn wave4a_parse_message_attachment_handles_e2ee_and_wire_alias_keys() {
        let photo = DbMessage {
            msg_type: "chat.photo".into(),
            content_json: serde_json::json!({
                "normalUrl": "https://cdn/photo_normal.jpg",
                "hdUrl": "https://cdn/photo_hd.jpg",
                "thumbUrl": "https://cdn/photo_thumb.jpg"
            })
            .to_string(),
            ..Default::default()
        };
        let pp = parse_message_attachment(&photo);
        assert_eq!(pp.kind, AttachmentRenderKind::Image);
        assert_eq!(pp.url, "https://cdn/photo_normal.jpg");
        assert_eq!(pp.hd_url, "https://cdn/photo_hd.jpg");
        assert_eq!(pp.thumb_url, "https://cdn/photo_thumb.jpg");

        let photo_raw_ori = DbMessage {
            msg_type: "chat.photo".into(),
            content_json: serde_json::json!({
                "rawUrl": "https://cdn/raw.jpg",
                "oriUrl": "https://cdn/ori.jpg"
            })
            .to_string(),
            ..Default::default()
        };
        let pro = parse_message_attachment(&photo_raw_ori);
        assert_eq!(pro.url, "https://cdn/raw.jpg");
        assert_eq!(pro.hd_url, "https://cdn/ori.jpg");

        let file = DbMessage {
            msg_type: "share.file".into(),
            content_json: serde_json::json!({
                "fileUrl": "https://cdn/spec.pdf",
                "fileName": "spec.pdf",
                "extension": "pdf",
                "totalSize": 8192
            })
            .to_string(),
            ..Default::default()
        };
        let pf = parse_message_attachment(&file);
        assert_eq!(pf.kind, AttachmentRenderKind::File);
        assert_eq!(pf.url, "https://cdn/spec.pdf");
        assert_eq!(pf.title, "spec.pdf");
        assert_eq!(pf.file_ext, "pdf");
        assert_eq!(pf.file_size, 8192);

        let video = DbMessage {
            msg_type: "chat.video.msg".into(),
            content_json: serde_json::json!({
                "params": {
                    "videoUrl": "https://cdn/clip.mp4",
                    "thumbUrl": "https://cdn/clip_thumb.jpg",
                    "totalSize": "1048576"
                }
            })
            .to_string(),
            ..Default::default()
        };
        let pv = parse_message_attachment(&video);
        assert_eq!(pv.kind, AttachmentRenderKind::Video);
        assert_eq!(pv.url, "https://cdn/clip.mp4");
        assert_eq!(pv.thumb_url, "https://cdn/clip_thumb.jpg");
        assert_eq!(pv.file_size, 1_048_576);

        let voice = DbMessage {
            msg_type: "chat.voice".into(),
            content_json: serde_json::json!({
                "m4aUrl": "https://cdn/audio.m4a",
                "params": r#"{"voiceUrl":"https://cdn/audio.aac","duration":3200}"#
            })
            .to_string(),
            ..Default::default()
        };
        let pvo = parse_message_attachment(&voice);
        assert_eq!(pvo.kind, AttachmentRenderKind::Voice);
        assert_eq!(pvo.url, "https://cdn/audio.aac");
        assert_eq!(pvo.duration_ms, 3200);

        let contact = DbMessage {
            msg_type: "chat.ecard".into(),
            content_json: serde_json::json!({
                "contactId": 998877,
                "thumbUrl": "https://cdn/avatar_top.jpg",
                "params": r#"{"dName":"Bao Tran"}"#
            })
            .to_string(),
            ..Default::default()
        };
        let pc = parse_message_attachment(&contact);
        assert_eq!(pc.kind, AttachmentRenderKind::ContactCard);
        assert_eq!(pc.contact_uid, "998877");
        assert_eq!(pc.thumb_url, "https://cdn/avatar_top.jpg");
        assert_eq!(pc.contact_avatar, "https://cdn/avatar_top.jpg");
        assert_eq!(pc.title, "Bao Tran");
    }

    #[test]
    fn e2ee_ui_state_thread_helpers_separate_peers_and_groups() {
        let state = E2eeUiState {
            enabled_thread_uids: HashSet::from(["u1".into()]),
            waiting_ack_uids: HashSet::from(["u2".into()]),
            enabled_group_ids: HashSet::from(["g1".into()]),
            waiting_group_ids: HashSet::from(["g2".into()]),
            ..Default::default()
        };

        assert!(state.is_thread_enabled("u1", false));
        assert!(!state.is_thread_enabled("u1", true));
        assert!(state.is_thread_enabled("g1", true));
        assert!(!state.is_thread_enabled("g1", false));

        assert!(state.is_thread_waiting("u2", false));
        assert!(!state.is_thread_waiting("u2", true));
        assert!(state.is_thread_waiting("g2", true));
        assert!(!state.is_thread_waiting("g2", false));
    }

    #[test]
    fn group_poll_attachment_parses_and_formats_zalo_desktop_payloads() {
        let create_msg = DbMessage {
            msg_type: "group.poll".into(),
            sender_name: "Fallback Sender".into(),
            content_json: serde_json::json!({
                "action": "CREATE",
                "params": serde_json::json!({
                    "poll_id": 88421,
                    "question": "Cuối tuần đi ăn ở đâu?",
                    "dName": "Minh",
                    "isAnonymous": false,
                    "msg": {
                        "vi": "%1$s tạo cuộc bình chọn mới: %2$s",
                        "en": "%1$s created a new poll: %2$s"
                    }
                }).to_string()
            })
            .to_string(),
            ..Default::default()
        };
        let create_att = parse_message_attachment(&create_msg);
        assert_eq!(create_att.kind, AttachmentRenderKind::Poll);
        assert_eq!(create_att.poll_id, 88421);
        assert_eq!(create_att.poll_action, "create");
        assert_eq!(create_att.poll_actor_name, "Minh");
        assert!(!create_att.poll_is_anonymous);
        assert_eq!(create_att.title, "Cuối tuần đi ăn ở đâu?");
        assert_eq!(
            create_att.poll_msg_vi,
            "%1$s tạo cuộc bình chọn mới: %2$s"
        );
        assert_eq!(create_att.poll_msg_en, "%1$s created a new poll: %2$s");
        assert_eq!(
            format_poll_event_text(&create_msg, &create_att, "vi"),
            "Minh tạo cuộc bình chọn mới: Cuối tuần đi ăn ở đâu?"
        );
        assert_eq!(
            format_poll_event_text(&create_msg, &create_att, "en"),
            "Minh created a new poll: Cuối tuần đi ăn ở đâu?"
        );

        let vote_self_msg = DbMessage {
            msg_type: "group.poll".into(),
            is_self: true,
            sender_name: "Minh".into(),
            content_json: serde_json::json!({
                "action": "vote",
                "params": {
                    "pollId": 88421,
                    "question": "Ăn trưa",
                    "dName": "Minh",
                    "isAnonymous": 0,
                    "msg": {
                        "vi": "%1$s tham gia cuộc bình chọn: %2$s",
                        "en": "%1$s voted in poll: %2$s"
                    }
                }
            })
            .to_string(),
            ..Default::default()
        };
        let vote_att = parse_message_attachment(&vote_self_msg);
        assert_eq!(vote_att.poll_action, "vote");
        assert!(!vote_att.poll_is_anonymous);
        assert_eq!(
            format_poll_event_text(&vote_self_msg, &vote_att, "vi"),
            "Bạn tham gia cuộc bình chọn: Ăn trưa"
        );
        assert_eq!(
            format_poll_event_text(&vote_self_msg, &vote_att, "en"),
            "You voted in poll: Ăn trưa"
        );

        let update_anon_msg = DbMessage {
            msg_type: "group.poll".into(),
            sender_name: "Secret".into(),
            content_json: serde_json::json!({
                "action": "update",
                "params": {
                    "poll_id": 88422,
                    "title": "Bình chọn ẩn danh",
                    "isAnonymous": 1,
                    "msg": {
                        "vi": "  %1$s   đổi lựa chọn trong cuộc bình chọn: %2$s  ",
                        "en": "%1$s changed vote in poll: %2$s"
                    }
                }
            })
            .to_string(),
            ..Default::default()
        };
        let update_att = parse_message_attachment(&update_anon_msg);
        assert_eq!(update_att.poll_action, "update");
        assert!(update_att.poll_is_anonymous);
        assert_eq!(update_att.poll_actor_name, "Secret");
        assert_eq!(
            format_poll_event_text(&update_anon_msg, &update_att, "vi"),
            "Secret đổi lựa chọn trong cuộc bình chọn: Bình chọn ẩn danh"
        );

        let anon_no_dname_msg = DbMessage {
            msg_type: "chat.poll".into(),
            content_json: serde_json::json!({
                "action": "update",
                "params": {
                    "poll_id": 88423,
                    "question": "Chọn ngày họp",
                    "isAnonymous": true,
                    "msg": {
                        "vi": "%1$s đổi lựa chọn: %2$s"
                    }
                }
            })
            .to_string(),
            ..Default::default()
        };
        let anon_no_dname_att = parse_message_attachment(&anon_no_dname_msg);
        assert!(anon_no_dname_att.poll_is_anonymous);
        assert_eq!(
            format_poll_event_text(&anon_no_dname_msg, &anon_no_dname_att, "vi"),
            "Một thành viên đổi lựa chọn: Chọn ngày họp"
        );

        let long_question = "Đây là câu hỏi bình chọn rất dài vượt quá năm mươi ký tự tiếng Việt";
        let close_fallback_msg = DbMessage {
            msg_type: "group.poll".into(),
            sender_name: "Lan".into(),
            content_json: serde_json::json!({
                "action": "close",
                "params": {
                    "poll_id": 88424,
                    "question": long_question,
                    "dName": "Lan",
                    "isAnonymous": false
                }
            })
            .to_string(),
            ..Default::default()
        };
        let close_att = parse_message_attachment(&close_fallback_msg);
        assert_eq!(close_att.poll_action, "close");
        let expected_short: String = long_question.chars().take(50).collect();
        assert_eq!(
            format_poll_event_text(&close_fallback_msg, &close_att, "vi"),
            format!("Lan đã khóa cuộc bình chọn: {}...", expected_short.trim_end())
        );

        let anon_fallback_msg = DbMessage {
            msg_type: "group.poll".into(),
            sender_name: "Hidden".into(),
            content_json: serde_json::json!({
                "action": "close",
                "params": {
                    "poll_id": 88425,
                    "question": "Bình chọn",
                    "dName": "Hidden",
                    "isAnonymous": true
                }
            })
            .to_string(),
            ..Default::default()
        };
        let anon_fallback_att = parse_message_attachment(&anon_fallback_msg);
        assert_eq!(
            format_poll_event_text(&anon_fallback_msg, &anon_fallback_att, "vi"),
            "Một thành viên đã khóa cuộc bình chọn: Bình chọn"
        );
    }

    #[test]
    fn recommended_call_log_parses_video_caller_reasons_and_strips_generic_text() {
        let calltime_video = DbMessage {
            msg_type: "chat.recommended".into(),
            content_text: "sendBubbleMessage".into(),
            content_json: serde_json::json!({
                "action": "recommened.calltime",
                "title": "Cuộc gọi",
                "description": "Cuộc gọi",
                "params": r#"{"calltype":1,"duration":45,"isCaller":0}"#
            })
            .to_string(),
            ..Default::default()
        };
        let p_ct = parse_message_attachment(&calltime_video);
        assert_eq!(p_ct.kind, AttachmentRenderKind::CallLog);
        assert_eq!(p_ct.title, "Cuộc gọi video");
        assert_eq!(p_ct.duration_ms, 45_000);
        assert_eq!(p_ct.description, "Thời lượng 00:45");

        let caller_cancel = DbMessage {
            msg_type: "chat.recommended".into(),
            content_text: "[Attachment]".into(),
            content_json: serde_json::json!({
                "action": "recommened.misscall",
                "description": "Cuộc gọi",
                "params": r#"{"calltype":1,"isCaller":1,"reason":4}"#
            })
            .to_string(),
            ..Default::default()
        };
        let p_cancel = parse_message_attachment(&caller_cancel);
        assert_eq!(p_cancel.kind, AttachmentRenderKind::CallLog);
        assert_eq!(p_cancel.title, "Cuộc gọi video đi");
        assert_eq!(p_cancel.description, "Bạn đã hủy");

        let callee_missed = DbMessage {
            msg_type: "chat.recommended".into(),
            content_text: "Cuộc gọi".into(),
            content_json: serde_json::json!({
                "action": "recommender.misscall",
                "params": r#"{"calltype":0,"isCaller":0,"reason":2}"#
            })
            .to_string(),
            ..Default::default()
        };
        let p_missed = parse_message_attachment(&callee_missed);
        assert_eq!(p_missed.kind, AttachmentRenderKind::CallLog);
        assert_eq!(p_missed.title, "Cuộc gọi thoại nhỡ");
        assert_eq!(p_missed.description, "Bạn bị nhỡ");

        let caller_busy = DbMessage {
            msg_type: "chat.recommended".into(),
            content_json: serde_json::json!({
                "action": "recommened.misscall",
                "params": r#"{"isCaller":"1","reason":1}"#
            })
            .to_string(),
            ..Default::default()
        };
        let p_busy = parse_message_attachment(&caller_busy);
        assert_eq!(p_busy.title, "Cuộc gọi thoại đi");
        assert_eq!(p_busy.description, "Người nhận bận");

        let callee_reject = DbMessage {
            msg_type: "chat.recommended".into(),
            content_json: serde_json::json!({
                "action": "recommened.misscall",
                "params": r#"{"isCaller":false,"reason":3}"#
            })
            .to_string(),
            ..Default::default()
        };
        let p_rej = parse_message_attachment(&callee_reject);
        assert_eq!(p_rej.title, "Cuộc gọi thoại đến");
        assert_eq!(p_rej.description, "Bạn đã từ chối");
    }

    #[test]
    fn parse_message_attachment_handles_list_action_webcontent_ecard_location_and_actionlist() {
        let raw_list_json = serde_json::json!([
            {
                "title": "Nâng cấp ngay",
                "type": "l.a.child.full",
                "href": "https://zcloud.vn/upgrade"
            },
            {
                "title": "Bảo toàn ảnh với zCloud",
                "description": "Lưu trữ an toàn",
                "thumb": "https://cdn/zcloud.png",
                "href": "https://zcloud.vn",
                "type": "l.a.header.only"
            }
        ])
        .to_string();
        let list_action_msg = DbMessage {
            msg_type: "chat.list.action".into(),
            content_text: raw_list_json.clone(),
            content_json: raw_list_json,
            ..Default::default()
        };
        let p_la = parse_message_attachment(&list_action_msg);
        assert_eq!(p_la.kind, AttachmentRenderKind::OaZinstant);
        assert_eq!(p_la.title, "Bảo toàn ảnh với zCloud");
        assert_eq!(p_la.description, "Lưu trữ an toàn");
        assert_eq!(p_la.thumb_url, "https://cdn/zcloud.png");
        assert_eq!(p_la.url, "https://zcloud.vn");
        assert_eq!(p_la.hd_url, "https://zcloud.vn");

        let webcontent_msg = DbMessage {
            msg_type: "chat.webcontent".into(),
            content_text: "[Attachment]".into(),
            content_json: serde_json::json!({
                "params": serde_json::json!({
                    "customMsg": {
                        "msg": { "vi": "✨ Mừng ngày Văn hóa Việt Nam" },
                        "highLightsV2": []
                    },
                    "pcItem": { "data_url": "https://zalo.me/culture" }
                })
                .to_string()
            })
            .to_string(),
            ..Default::default()
        };
        let p_wc = parse_message_attachment(&webcontent_msg);
        assert_eq!(p_wc.kind, AttachmentRenderKind::OaZinstant);
        assert_eq!(p_wc.title, "✨ Mừng ngày Văn hóa Việt Nam");
        assert_eq!(p_wc.url, "https://zalo.me/culture");

        let webcontent_v2 = DbMessage {
            msg_type: "chat.webcontent.v2".into(),
            content_text: "[Attachment]".into(),
            content_json: serde_json::json!({
                "params": {
                    "customMsg": {
                        "msg": { "vi": "$0 đã gửi quà cho {1}" },
                        "highLightsV2": [{ "dpn": "Lan" }, { "dpn": "Minh" }]
                    },
                    "item": { "data_url": "https://zalo.me/gift" }
                }
            })
            .to_string(),
            ..Default::default()
        };
        let p_wc2 = parse_message_attachment(&webcontent_v2);
        assert_eq!(p_wc2.kind, AttachmentRenderKind::OaZinstant);
        assert_eq!(p_wc2.title, "Lan đã gửi quà cho Minh");
        assert_eq!(p_wc2.url, "https://zalo.me/gift");

        let ecard_msg = DbMessage {
            msg_type: "chat.ecard".into(),
            content_text: "[Danh thiếp]".into(),
            content_json: serde_json::json!({
                "href": "https://cdn/ecard_banner.jpg",
                "thumb": "https://cdn/avatar_thumb.jpg",
                "params": serde_json::json!({
                    "previewTxt": "Hôm nay là sinh nhật của Minh!"
                })
                .to_string()
            })
            .to_string(),
            ..Default::default()
        };
        let p_ec = parse_message_attachment(&ecard_msg);
        assert_eq!(p_ec.kind, AttachmentRenderKind::Ecard);
        assert!(p_ec.title.is_empty());
        assert_eq!(p_ec.description, "Hôm nay là sinh nhật của Minh!");
        assert_eq!(p_ec.url, "https://cdn/ecard_banner.jpg");
        assert_eq!(p_ec.hd_url, "https://cdn/ecard_banner.jpg");
        assert_eq!(p_ec.thumb_url, "https://cdn/avatar_thumb.jpg");

        let loc_msg = DbMessage {
            msg_type: "chat.location.new".into(),
            content_text: "[Vị trí]".into(),
            content_json: serde_json::json!({
                "title": "[Vị trí]",
                "description": "1133 QL55, Sơn Mỹ, Lâm Đồng, Việt Nam",
                "params": r#"{"lat":10.67,"lon":107.61}"#
            })
            .to_string(),
            ..Default::default()
        };
        let p_loc = parse_message_attachment(&loc_msg);
        assert_eq!(p_loc.kind, AttachmentRenderKind::Location);
        assert_eq!(p_loc.address, "1133 QL55, Sơn Mỹ, Lâm Đồng, Việt Nam");

        let actionlist_msg = DbMessage {
            msg_type: "webchat".into(),
            content_text: String::new(),
            content_json: serde_json::json!({
                "action": "msginfo.actionlist",
                "params": serde_json::json!({
                    "msg": { "vi": "%1$s đã bỏ ghim tin nhắn %2$s." },
                    "highLightsV2": [
                        { "dpn": "Long Hồ" },
                        { "dpn": "Thông báo" }
                    ]
                })
                .to_string()
            })
            .to_string(),
            ..Default::default()
        };
        let p_al = parse_message_attachment(&actionlist_msg);
        assert_eq!(p_al.kind, AttachmentRenderKind::SystemOrOther);
        assert_eq!(p_al.title, "Long Hồ đã bỏ ghim tin nhắn Thông báo.");
    }

    #[test]
    fn quote_summary_line_filters_placeholders_and_extracts_attach_json() {
        let q_file = DbQuote {
            msg_type: "share.file".into(),
            content_text: "sendBubbleMessage".into(),
            attach_json: Some(
                serde_json::json!({ "params": r#"{"fileName":"Bao_cao_Q4.pdf"}"# }).to_string(),
            ),
            ..Default::default()
        };
        assert_eq!(quote_summary_line(&q_file), "[Tệp] Bao_cao_Q4.pdf");

        let q_photo = DbQuote {
            msg_type: "chat.photo".into(),
            content_text: "[Attachment]".into(),
            attach_json: Some(r#"{"title":"Ảnh đi Đà Lạt"}"#.into()),
            ..Default::default()
        };
        assert_eq!(quote_summary_line(&q_photo), "[Hình ảnh] Ảnh đi Đà Lạt");

        let q_video_file = DbQuote {
            msg_type: "chat.video.msg".into(),
            content_text: "[Video]".into(),
            attach_json: Some(r#"{"title":"clip_test.MP4"}"#.into()),
            ..Default::default()
        };
        assert_eq!(quote_summary_line(&q_video_file), "[Video]");

        let q_video_cap = DbQuote {
            msg_type: "chat.video.msg".into(),
            content_text: "[Video]".into(),
            attach_json: Some(r#"{"title":"Quay màn hình lỗi"}"#.into()),
            ..Default::default()
        };
        assert_eq!(quote_summary_line(&q_video_cap), "[Video] Quay màn hình lỗi");

        let q_poll = DbQuote {
            msg_type: "group.poll".into(),
            content_text: "[Bình chọn]".into(),
            attach_json: Some(r#"{"params":"{\"question\":\"Cuối tuần đi đâu?\"}"}"#.into()),
            ..Default::default()
        };
        assert_eq!(quote_summary_line(&q_poll), "[Bình chọn] Cuối tuần đi đâu?");

        let q_ecard = DbQuote {
            msg_type: "chat.ecard".into(),
            content_text: "[Danh thiếp]".into(),
            attach_json: Some(
                r#"{"params":"{\"previewTxt\":\"Chúc mừng sinh nhật!\"}"}"#.into(),
            ),
            ..Default::default()
        };
        assert_eq!(quote_summary_line(&q_ecard), "Chúc mừng sinh nhật!");

        let q_ecard_bare = DbQuote {
            msg_type: "chat.ecard".into(),
            ..Default::default()
        };
        assert_eq!(quote_summary_line(&q_ecard_bare), "[Thiệp]");

        let raw_list = r#"[{"title":"Nút","type":"l.a.child.full"},{"title":"Thông báo zCloud","type":"l.a.header.only"}]"#;
        let q_list = DbQuote {
            msg_type: "chat.list.action".into(),
            content_text: raw_list.into(),
            attach_json: Some(raw_list.into()),
            ..Default::default()
        };
        assert_eq!(quote_summary_line(&q_list), "Thông báo zCloud");

        let q_web = DbQuote {
            msg_type: "chat.webcontent".into(),
            content_text: "[Attachment]".into(),
            attach_json: Some(
                serde_json::json!({
                    "params": {
                        "customMsg": {
                            "msg": { "vi": "✨ Mừng ngày Văn hóa Việt Nam" },
                            "highLightsV2": []
                        }
                    }
                })
                .to_string(),
            ),
            ..Default::default()
        };
        assert_eq!(quote_summary_line(&q_web), "✨ Mừng ngày Văn hóa Việt Nam");

        let q_call = DbQuote {
            msg_type: "chat.recommended".into(),
            content_text: "sendBubbleMessage".into(),
            attach_json: Some(
                r#"{"action":"recommened.misscall","params":"{\"calltype\":1,\"isCaller\":1,\"reason\":4}"}"#
                    .into(),
            ),
            ..Default::default()
        };
        assert_eq!(quote_summary_line(&q_call), "Cuộc gọi video đi (Bạn đã hủy)");

        let q_loc = DbQuote {
            msg_type: "chat.location.new".into(),
            content_text: "[Vị trí]".into(),
            attach_json: Some(
                r#"{"params":"{\"address\":\"1133 QL55, Sơn Mỹ, Lâm Đồng\"}"}"#.into(),
            ),
            ..Default::default()
        };
        assert_eq!(
            quote_summary_line(&q_loc),
            "[Vị trí] 1133 QL55, Sơn Mỹ, Lâm Đồng"
        );

        let q_undo = DbQuote {
            msg_type: "chat.undo".into(),
            ..Default::default()
        };
        assert_eq!(quote_summary_line(&q_undo), "Tin nhắn đã được thu hồi");
    }

    #[test]
    fn resolve_user_presence_handles_online_pc_web_window_fallback_and_hidden() {
        let mut state = AppState::new(ThemeMode::Light);
        let now_ms: i64 = 1_700_000_000_000;

        assert_eq!(
            state.resolve_user_presence("", now_ms),
            UserPresenceStatus::Unknown
        );
        assert_eq!(
            state.resolve_user_presence("missing", now_ms),
            UserPresenceStatus::Unknown
        );

        state.users.insert(
            "u_pc".into(),
            DbUser {
                uid: "u_pc".into(),
                is_active_pc: true,
                ..Default::default()
            },
        );
        state.online_uids.insert("u_pc".into());
        assert_eq!(
            state.resolve_user_presence("u_pc", now_ms),
            UserPresenceStatus::Online {
                on_pc: true,
                on_web: false,
                user_mode: USER_MODE_AVAILABLE,
            }
        );
        assert!(state.is_user_online("u_pc", now_ms));

        state.users.insert(
            "u_web".into(),
            DbUser {
                uid: "u_web".into(),
                is_active_web: true,
                ..Default::default()
            },
        );
        // Seconds timestamp exactly at the 5-minute window boundary -> Online.
        let boundary_secs = (now_ms - ONLINE_STATUS_WINDOW_MS) / 1000;
        state
            .user_online_status
            .insert("u_web".into(), boundary_secs);
        assert_eq!(
            state.resolve_user_presence("u_web", now_ms),
            UserPresenceStatus::Online {
                on_pc: false,
                on_web: true,
                user_mode: USER_MODE_AVAILABLE,
            }
        );

        // 1ms past the 5-minute window -> LastActive picking freshest normalized timestamp.
        state
            .user_online_status
            .insert("u_web".into(), now_ms - ONLINE_STATUS_WINDOW_MS - 1);
        state
            .last_online_by_uid
            .insert("u_web".into(), (true, (now_ms - 600_000) / 1000));
        state.users.get_mut("u_web").unwrap().last_action_time = now_ms - 900_000;
        assert_eq!(
            state.resolve_user_presence("u_web", now_ms),
            UserPresenceStatus::LastActive(now_ms - ONLINE_STATUS_WINDOW_MS - 1)
        );
        assert!(!state.is_user_online("u_web", now_ms));

        // Freshest from last_action_time when newer than user_online_status / last_online_by_uid.
        state.user_online_status.insert("u_web".into(), now_ms - 700_000);
        state.users.get_mut("u_web").unwrap().last_action_time = now_ms - 400_000;
        assert_eq!(
            state.resolve_user_presence("u_web", now_ms),
            UserPresenceStatus::LastActive(now_ms - 400_000)
        );

        // Hidden status when show_online_status is false and ts <= 0.
        state.users.insert(
            "u_hidden".into(),
            DbUser {
                uid: "u_hidden".into(),
                last_action_time: now_ms - 86_400_000,
                ..Default::default()
            },
        );
        state.last_online_by_uid.insert("u_hidden".into(), (false, 0));
        assert_eq!(
            state.resolve_user_presence("u_hidden", now_ms),
            UserPresenceStatus::Hidden
        );

        // last_action_time inside ONLINE_STATUS_WINDOW_MS resolves Online even when online_uids is empty.
        state.users.insert(
            "u_recent_action".into(),
            DbUser {
                uid: "u_recent_action".into(),
                is_active_pc: true,
                last_action_time: now_ms - ONLINE_STATUS_WINDOW_MS + 1_000,
                ..Default::default()
            },
        );
        assert_eq!(
            state.resolve_user_presence("u_recent_action", now_ms),
            UserPresenceStatus::Online {
                on_pc: true,
                on_web: false,
                user_mode: USER_MODE_AVAILABLE,
            }
        );

        // user_mode Busy / Away when online, and Invisible forces Hidden even if in online_uids.
        state.users.insert(
            "u_busy".into(),
            DbUser {
                uid: "u_busy".into(),
                is_active_pc: true,
                user_mode: USER_MODE_BUSY,
                ..Default::default()
            },
        );
        state.online_uids.insert("u_busy".into());
        assert_eq!(
            state.resolve_user_presence("u_busy", now_ms),
            UserPresenceStatus::Online {
                on_pc: true,
                on_web: false,
                user_mode: USER_MODE_BUSY,
            }
        );

        state.users.insert(
            "u_away".into(),
            DbUser {
                uid: "u_away".into(),
                is_active_web: true,
                user_mode: USER_MODE_AWAY,
                ..Default::default()
            },
        );
        state.online_uids.insert("u_away".into());
        assert_eq!(
            state.resolve_user_presence("u_away", now_ms),
            UserPresenceStatus::Online {
                on_pc: false,
                on_web: true,
                user_mode: USER_MODE_AWAY,
            }
        );

        state.users.insert(
            "u_invisible".into(),
            DbUser {
                uid: "u_invisible".into(),
                is_active_pc: true,
                last_action_time: now_ms - 1_000,
                user_mode: USER_MODE_INVISIBLE,
                ..Default::default()
            },
        );
        state.online_uids.insert("u_invisible".into());
        assert_eq!(
            state.resolve_user_presence("u_invisible", now_ms),
            UserPresenceStatus::Hidden
        );
    }

    #[test]
    fn collect_user_status_badges_covers_all_account_and_relationship_states() {
        let mut state = AppState::new(ThemeMode::Light);
        state.self_uid = "me".into();

        assert!(state.collect_user_status_badges("u1", true, true, "vi").is_empty());
        assert!(state.collect_user_status_badges("", false, true, "vi").is_empty());

        state.users.insert(
            "u_blocked_locked_oa".into(),
            DbUser {
                uid: "u_blocked_locked_oa".into(),
                is_blocked: true,
                account_status: 2,
                account_type: 5,
                biz_pkg_json: r#"{"pkgId":101,"label":"Pro"}"#.into(),
                is_close_friend: true,
                is_friend: true,
                ..Default::default()
            },
        );
        let badges = state.collect_user_status_badges("u_blocked_locked_oa", false, true, "vi");
        assert_eq!(
            badges,
            vec![
                UserStatusBadge {
                    label: "Đã chặn".into(),
                    tone: StatusBadgeTone::Danger,
                },
                UserStatusBadge {
                    label: "Tài khoản bị khóa".into(),
                    tone: StatusBadgeTone::Danger,
                },
                UserStatusBadge {
                    label: "Đã xác thực".into(),
                    tone: StatusBadgeTone::Accent,
                },
                UserStatusBadge {
                    label: "Doanh nghiệp".into(),
                    tone: StatusBadgeTone::Accent,
                },
                UserStatusBadge {
                    label: "Bạn thân".into(),
                    tone: StatusBadgeTone::Warning,
                },
            ]
        );

        state.users.insert(
            "u_oa_unverified".into(),
            DbUser {
                uid: "u_oa_unverified".into(),
                account_type: 1,
                oa_info_json: r#"{"cateName":"Service"}"#.into(),
                ..Default::default()
            },
        );
        let oa_badges = state.collect_user_status_badges("u_oa_unverified", false, true, "en");
        assert_eq!(
            oa_badges,
            vec![UserStatusBadge {
                label: "Official Account".into(),
                tone: StatusBadgeTone::Accent,
            }]
        );

        state.users.insert(
            "u_friend".into(),
            DbUser {
                uid: "u_friend".into(),
                is_friend: true,
                ..Default::default()
            },
        );
        assert_eq!(
            state.collect_user_status_badges("u_friend", false, true, "en"),
            vec![UserStatusBadge {
                label: "Friends".into(),
                tone: StatusBadgeTone::Success,
            }]
        );
        assert!(
            state
                .collect_user_status_badges("u_friend", false, false, "en")
                .is_empty()
        );

        state.users.insert(
            "u_stranger".into(),
            DbUser {
                uid: "u_stranger".into(),
                is_friend: false,
                ..Default::default()
            },
        );
        assert_eq!(
            state.collect_user_status_badges("u_stranger", false, true, "en"),
            vec![UserStatusBadge {
                label: "Strangers".into(),
                tone: StatusBadgeTone::Muted,
            }]
        );
    }

    #[test]
    fn format_last_online_i18n_and_presence_label_work_for_vi_and_en() {
        let now_ms: i64 = 1_700_000_000_000;
        assert_eq!(format_last_online_i18n_at(0, now_ms, "vi"), "");
        assert_eq!(
            format_last_online_i18n_at(now_ms - 25_000, now_ms, "vi"),
            "Truy cập vừa xong"
        );
        assert_eq!(
            format_last_online_i18n_at(now_ms - 25_000, now_ms, "en"),
            "Active just now"
        );
        assert_eq!(
            format_last_online_i18n_at((now_ms - 5 * 60_000) / 1000, now_ms, "vi"),
            "Truy cập 5 phút trước"
        );
        assert_eq!(
            format_last_online_i18n_at(now_ms - 5 * 60_000, now_ms, "en"),
            "Active 5 min ago"
        );
        assert_eq!(
            format_last_online_i18n_at(now_ms - 3 * 3_600_000, now_ms, "en"),
            "Active 3 hr ago"
        );
        assert_eq!(
            format_last_online_i18n_at(now_ms - 2 * 86_400_000, now_ms, "en"),
            "Active 2 days ago"
        );

        assert_eq!(
            format_user_presence_label(
                &UserPresenceStatus::Online {
                    on_pc: true,
                    on_web: false,
                    user_mode: USER_MODE_AVAILABLE,
                },
                "en"
            ),
            Some(("Active on PC".into(), true))
        );
        assert_eq!(
            format_user_presence_label(
                &UserPresenceStatus::Online {
                    on_pc: false,
                    on_web: true,
                    user_mode: USER_MODE_AVAILABLE,
                },
                "vi"
            ),
            Some(("Đang hoạt động trên Web".into(), true))
        );
        assert_eq!(
            format_user_presence_label(
                &UserPresenceStatus::Online {
                    on_pc: false,
                    on_web: false,
                    user_mode: USER_MODE_AVAILABLE,
                },
                "en"
            ),
            Some(("Online".into(), true))
        );
        assert_eq!(
            format_user_presence_label(
                &UserPresenceStatus::Online {
                    on_pc: true,
                    on_web: false,
                    user_mode: USER_MODE_BUSY,
                },
                "vi"
            ),
            Some(("Đang bận".into(), true))
        );
        assert_eq!(
            format_user_presence_label(
                &UserPresenceStatus::Online {
                    on_pc: true,
                    on_web: false,
                    user_mode: USER_MODE_BUSY,
                },
                "en"
            ),
            Some(("Busy".into(), true))
        );
        assert_eq!(
            format_user_presence_label(
                &UserPresenceStatus::Online {
                    on_pc: false,
                    on_web: true,
                    user_mode: USER_MODE_AWAY,
                },
                "vi"
            ),
            Some(("Tạm vắng".into(), true))
        );
        assert_eq!(
            format_user_presence_label(
                &UserPresenceStatus::Online {
                    on_pc: false,
                    on_web: true,
                    user_mode: USER_MODE_AWAY,
                },
                "en"
            ),
            Some(("Away".into(), true))
        );
        assert_eq!(
            format_user_presence_label(&UserPresenceStatus::Hidden, "en"),
            Some(("Online status hidden".into(), false))
        );
        assert_eq!(
            format_user_presence_label(&UserPresenceStatus::Unknown, "vi"),
            None
        );
    }

    #[test]
    fn message_deliver_uids_extracts_strings_and_numbers() {
        let msg = DbMessage {
            extra_json: serde_json::json!({
                "deliverUids": [" 111 ", 222, "", "  "]
            })
            .to_string(),
            ..Default::default()
        };
        assert_eq!(
            message_deliver_uids(&msg),
            vec!["111".to_string(), "222".to_string()]
        );

        let empty_msg = DbMessage::default();
        assert!(message_deliver_uids(&empty_msg).is_empty());
    }

    #[test]
    fn parse_numeric_msg_id_accepts_positive_integers_only() {
        assert_eq!(parse_numeric_msg_id("123456"), Some(123456));
        assert_eq!(parse_numeric_msg_id("  9876543210 \n"), Some(9_876_543_210));
        assert_eq!(parse_numeric_msg_id("0"), None);
        assert_eq!(parse_numeric_msg_id("-42"), None);
        assert_eq!(parse_numeric_msg_id("local_1"), None);
        assert_eq!(parse_numeric_msg_id(""), None);
    }

    fn make_test_texture(
        ctx: &egui::Context,
        name: &str,
        w: usize,
        h: usize,
    ) -> TextureHandle {
        let rgba = vec![0u8; w * h * 4];
        let img = color_image_from_rgba(w, h, &rgba);
        ctx.load_texture(name, img, egui::TextureOptions::LINEAR)
    }

    #[test]
    fn texture_cache_enforces_entry_and_byte_caps_with_lru() {
        assert_eq!(MAX_TEXTURE_CACHE_ENTRIES, 256);
        assert_eq!(MAX_TEXTURE_CACHE_BYTES, 96 * 1024 * 1024);
        assert_eq!(MAX_ANIMATED_IMAGE_CACHE_ENTRIES, 48);
        assert_eq!(MAX_ANIMATED_IMAGE_CACHE_BYTES, 48 * 1024 * 1024);
        assert_eq!(MAX_ANIMATION_FRAMES, 60);
        assert_eq!(MAX_ANIMATION_RGBA_BYTES, 6 * 1024 * 1024);
        assert_eq!(MAX_EMOJI_TEXTURE_ENTRIES, 512);

        let ctx = egui::Context::default();
        let mut st = AppState::new(ThemeMode::Light);

        // 6 x 2048x2048 RGBA = 6 x 16 MiB = 96 MiB (fits within byte cap)
        for i in 0..6 {
            let key = format!("t{i}");
            st.insert_texture(key.clone(), make_test_texture(&ctx, &key, 2048, 2048));
        }
        assert_eq!(st.textures.len(), 6);

        // Re-inserting t0 moves it to MRU so t1 becomes LRU and is evicted on t6 insert.
        st.insert_texture("t0".into(), make_test_texture(&ctx, "t0", 2048, 2048));
        st.insert_texture("t6".into(), make_test_texture(&ctx, "t6", 2048, 2048));
        assert_eq!(st.textures.len(), 6);
        assert!(!st.textures.contains_key("t1"));
        assert!(st.textures.contains_key("t0"));
        assert!(st.textures.contains_key("t2"));
        assert!(st.textures.contains_key("t6"));

        // Touching t2 moves it to MRU so t3 becomes LRU and is evicted on t7 insert.
        assert!(st.get_texture_touch("t2").is_some());
        st.insert_texture("t7".into(), make_test_texture(&ctx, "t7", 2048, 2048));
        assert_eq!(st.textures.len(), 6);
        assert!(!st.textures.contains_key("t3"));
        assert!(st.textures.contains_key("t2"));
        assert!(st.textures.contains_key("t7"));

        // Single texture larger than byte cap evicts existing entries and keeps only itself.
        let mut out = ctx.run_ui(
            egui::RawInput {
                max_texture_side: Some(8192),
                ..Default::default()
            },
            |_| {},
        );
        out.textures_delta.clear();
        st.insert_texture("huge".into(), make_test_texture(&ctx, "huge", 5120, 5120));
        assert_eq!(st.textures.len(), 1);
        assert!(st.textures.contains_key("huge"));

        // Entry cap enforcement.
        st.textures.clear();
        st.texture_lru.clear();
        st.texture_last_used.clear();
        for i in 0..=MAX_TEXTURE_CACHE_ENTRIES {
            let key = format!("small_{i}");
            st.insert_texture(key.clone(), make_test_texture(&ctx, &key, 4, 4));
        }
        assert_eq!(st.textures.len(), MAX_TEXTURE_CACHE_ENTRIES);
        assert!(!st.textures.contains_key("small_0"));
        assert!(!st.texture_last_used.contains_key("small_0"));
        assert!(st.textures.contains_key(&format!("small_{MAX_TEXTURE_CACHE_ENTRIES}")));

        // Prefix eviction removes matching entries from map, LRU queue, and last-used map.
        st.evict_textures_with_prefix("small_1");
        assert!(!st.textures.contains_key("small_1"));
        assert!(!st.textures.contains_key("small_10"));
        assert!(st.texture_lru.iter().all(|k| !k.starts_with("small_1")));
        assert!(st.texture_last_used.keys().all(|k| !k.starts_with("small_1")));
        assert!(st.textures.contains_key("small_2"));
    }

    #[test]
    fn texture_cache_pins_active_frame_entries_and_evicts_after_scroll_away() {
        let ctx = egui::Context::default();
        let mut st = AppState::new(ThemeMode::Light);

        // Frame F = 1: insert 96 MiB of active-frame textures and touch p0 so p1 is oldest.
        st.advance_ui_frame();
        assert_eq!(st.ui_frame_seq, 1);
        for i in 0..6 {
            let key = format!("p{i}");
            st.insert_texture(key.clone(), make_test_texture(&ctx, &key, 2048, 2048));
        }
        assert!(st.get_texture_touch("p0").is_some());

        // Adding another 16 MiB (total 112 MiB >= 96 MiB, within 4x ceiling) on frame F must not evict active entries.
        st.insert_texture("p6".into(), make_test_texture(&ctx, "p6", 2048, 2048));
        assert_eq!(st.textures.len(), 7);
        for i in 0..=6 {
            assert!(st.textures.contains_key(&format!("p{i}")));
        }

        // Frame F+1 = 2: frame F entries remain pinned when p7 arrives (total 128 MiB).
        st.advance_ui_frame();
        assert_eq!(st.ui_frame_seq, 2);
        st.insert_texture("p7".into(), make_test_texture(&ctx, "p7", 2048, 2048));
        assert_eq!(st.textures.len(), 8);
        for i in 0..=7 {
            assert!(st.textures.contains_key(&format!("p{i}")));
        }

        // Frame F+2 = 3: frame F entries become unpinned; inserting p8 evicts oldest unpinned LRU entries down to 96 MiB.
        st.advance_ui_frame();
        assert_eq!(st.ui_frame_seq, 3);
        st.insert_texture("p8".into(), make_test_texture(&ctx, "p8", 2048, 2048));
        assert_eq!(st.textures.len(), 6);
        assert!(!st.textures.contains_key("p1"));
        assert!(!st.textures.contains_key("p2"));
        assert!(!st.textures.contains_key("p3"));
        assert!(!st.texture_last_used.contains_key("p1"));
        assert!(st.textures.contains_key("p0"));
        assert!(st.textures.contains_key("p4"));
        assert!(st.textures.contains_key("p7"));
        assert!(st.textures.contains_key("p8"));

        st.remove_texture_entry("p0");
        assert!(!st.textures.contains_key("p0"));
        assert!(!st.texture_last_used.contains_key("p0"));
        assert!(st.texture_lru.iter().all(|k| k != "p0"));
    }

    #[test]
    fn texture_cache_emergency_ceiling_and_animated_frame_pinning() {
        let ctx = egui::Context::default();
        let mut st = AppState::new(ThemeMode::Light);

        // Active-frame pinned textures bypass soft entry cap (256) up to 4x emergency ceiling (1024).
        st.advance_ui_frame();
        let emergency_entries = 4 * MAX_TEXTURE_CACHE_ENTRIES;
        for i in 0..emergency_entries {
            let key = format!("pin_{i}");
            st.insert_texture(key.clone(), make_test_texture(&ctx, &key, 4, 4));
        }
        assert_eq!(st.textures.len(), emergency_entries);

        st.insert_texture("pin_over".into(), make_test_texture(&ctx, "pin_over", 4, 4));
        assert_eq!(st.textures.len(), emergency_entries);
        assert!(!st.textures.contains_key("pin_0"));
        assert!(st.textures.contains_key("pin_over"));

        // Animated image frame pinning and scroll-away eviction.
        let make_anim = |key: &str, frames: usize, side: usize| AnimatedImageFrames {
            key: key.to_string(),
            frames: (0..frames)
                .map(|i| (make_test_texture(&ctx, &format!("{key}_{i}"), side, side), 40))
                .collect(),
            total_duration_ms: (frames as u64) * 40,
        };

        st.textures.clear();
        st.texture_lru.clear();
        st.texture_last_used.clear();
        st.advance_ui_frame();
        let f_start = st.ui_frame_seq;

        for name in ["af0", "af1", "af2"] {
            st.insert_texture(name.into(), make_test_texture(&ctx, name, 8, 8));
            st.insert_animated_image(name.into(), make_anim(name, 6, 1024));
        }
        assert_eq!(st.animated_images.len(), 3);

        st.advance_ui_frame();
        assert_eq!(st.ui_frame_seq, f_start + 1);
        st.insert_texture("af3".into(), make_test_texture(&ctx, "af3", 8, 8));
        st.insert_animated_image("af3".into(), make_anim("af3", 6, 1024));
        assert_eq!(st.animated_images.len(), 4);

        st.advance_ui_frame();
        assert_eq!(st.ui_frame_seq, f_start + 2);
        st.insert_animated_image("af4".into(), make_anim("af4", 6, 1024));
        assert_eq!(st.animated_images.len(), 2);
        assert!(!st.animated_images.contains_key("af0"));
        assert!(!st.animated_images.contains_key("af1"));
        assert!(!st.animated_images.contains_key("af2"));
        assert!(!st.textures.contains_key("af0"));
        assert!(!st.animated_image_last_frame.contains_key("af0"));
        assert!(st.animated_images.contains_key("af3"));
        assert!(st.animated_images.contains_key("af4"));
    }

    #[test]
    fn animated_image_cache_enforces_entry_and_byte_caps() {
        let ctx = egui::Context::default();
        let mut st = AppState::new(ThemeMode::Light);

        let make_anim = |key: &str, frames: usize, side: usize| AnimatedImageFrames {
            key: key.to_string(),
            frames: (0..frames)
                .map(|i| (make_test_texture(&ctx, &format!("{key}_{i}"), side, side), 40))
                .collect(),
            total_duration_ms: (frames as u64) * 40,
        };

        // Each 1024x1024 frame is 4 MiB; 6 frames = 24 MiB per animation.
        st.insert_texture("a1".into(), make_test_texture(&ctx, "a1", 8, 8));
        st.insert_animated_image("a1".into(), make_anim("a1", 6, 1024));
        st.insert_animated_image("a2".into(), make_anim("a2", 6, 1024));
        assert_eq!(st.animated_images.len(), 2);

        // Inserting a3 (24 MiB) exceeds 48 MiB and evicts LRU a1 (and its texture entry).
        st.insert_animated_image("a3".into(), make_anim("a3", 6, 1024));
        assert_eq!(st.animated_images.len(), 2);
        assert!(!st.animated_images.contains_key("a1"));
        assert!(!st.animated_image_last_frame.contains_key("a1"));
        assert!(!st.textures.contains_key("a1"));
        assert!(st.animated_images.contains_key("a2"));
        assert!(st.animated_images.contains_key("a3"));

        // Touching a2 makes a3 the LRU so inserting a4 evicts a3 instead of a2.
        st.insert_texture("a2".into(), make_test_texture(&ctx, "a2", 8, 8));
        st.touch_animated_image("a2");
        st.insert_animated_image("a4".into(), make_anim("a4", 6, 1024));
        assert_eq!(st.animated_images.len(), 2);
        assert!(st.animated_images.contains_key("a2"));
        assert!(!st.animated_images.contains_key("a3"));
        assert!(st.animated_images.contains_key("a4"));

        // Entry count cap enforcement.
        st.animated_images.clear();
        st.animated_image_lru.clear();
        st.animated_image_last_frame.clear();
        for i in 0..=MAX_ANIMATED_IMAGE_CACHE_ENTRIES {
            let key = format!("anim_{i}");
            st.insert_animated_image(key.clone(), make_anim(&key, 1, 4));
        }
        assert_eq!(st.animated_images.len(), MAX_ANIMATED_IMAGE_CACHE_ENTRIES);
        assert!(!st.animated_images.contains_key("anim_0"));
        assert!(!st.animated_image_last_frame.contains_key("anim_0"));
    }

    #[test]
    fn enter_background_low_ram_mode_clears_caches_and_respects_active_views() {
        let ctx = egui::Context::default();
        let mut st = AppState::new(ThemeMode::Light);
        let th = ThreadKey::user("u1");
        let tmap_key = AppState::thread_map_key(&th.thread_id, th.thread_type);

        // Essential persistent state that must stay intact.
        st.self_uid = "me".into();
        st.self_user = Some(User {
            user_id: "me".into(),
            display_name: "Me".into(),
            ..Default::default()
        });
        st.settings.font_scale = 1.15;
        st.app_lock.enabled = true;
        st.selected_thread = Some(th.clone());
        st.conversations.push(DbConversation {
            thread_id: "u1".into(),
            unread_count: 3,
            ..Default::default()
        });
        st.users.insert(
            "u1".into(),
            DbUser {
                uid: "u1".into(),
                display_name: "User 1".into(),
                ..Default::default()
            },
        );
        st.groups.insert(
            "g1".into(),
            DbGroup {
                group_id: "g1".into(),
                name: "Group 1".into(),
                ..Default::default()
            },
        );
        st.drafts.entry(th.clone()).or_default().text = "unsent draft".into();
        st.thread_pending_unreads.insert(tmap_key.clone(), 2);

        // GPU/decoded and reloadable caches.
        let tex = make_test_texture(&ctx, "k1", 8, 8);
        st.insert_texture("k1".into(), tex.clone());
        st.insert_animated_image(
            "ak1".into(),
            AnimatedImageFrames {
                key: "ak1".into(),
                frames: vec![(tex.clone(), 40)],
                total_duration_ms: 40,
            },
        );
        st.pending_image_requests.insert("loading1".into());
        st.failed_image_timestamps.insert("fail1".into(), 123);
        st.color_emoji_textures.insert(("😀".into(), 24), tex.clone());
        st.color_emoji_lru.push_back(("😀".into(), 24));
        st.failed_color_emoji_keys.insert(("\u{200D}".into(), 24));
        st.cached_media_dirs = Some(("me".into(), None, None));
        st.cached_media_file_paths
            .insert("https://cdn/miss.jpg".into(), None);
        st.doc_preview_state.pdf_page_textures.insert(0, tex.clone());
        st.pdf_preview_texture = Some(tex.clone());
        st.qr_texture = Some(tex.clone());
        st.parsed_attachment_cache
            .insert((1, "m1".into(), 1), Arc::new(ParsedMessageAttachment::default()));
        st.mobile_sync = MobileSyncProgress {
            phase: MobileSyncPhase::WaitingMobileConfirm,
            sync_id: Some("sync_keep".into()),
            can_wake_mobile: true,
            ..Default::default()
        };
        st.profile_loading_uids.insert("u_keep".into());
        st.profile_extra_by_uid.insert(
            "u_drop".into(),
            ProfileExtraCache {
                photos: vec!["https://cdn/a.jpg".into()],
                bk_photos: Vec::new(),
                group_ids: vec!["g1".into()],
                fetched_at_ms: 42,
            },
        );
        st.full_avatar_by_uid.insert(
            "u_drop".into(),
            FullAvatarInfo {
                full_avatar: "https://cdn/full.jpg".into(),
                bk_full_avatar: String::new(),
            },
        );
        st.biz_profile_by_uid.insert(
            "u_drop".into(),
            zalo_proto::BizProfileInfo {
                desc: "Biz".into(),
                ..Default::default()
            },
        );
        st.friend_req_status_by_uid
            .insert("u_drop".into(), FriendRequestStatus::default());
        st.profile_rank_by_uid
            .insert("u_drop".into(), "gold".into());

        st.messages_by_thread
            .insert(tmap_key.clone(), vec![DbMessage::default()]);
        st.media_store_by_thread
            .insert(tmap_key.clone(), vec![DbMediaStoreItem::default()]);
        st.voice_items_by_thread
            .insert(tmap_key.clone(), vec![DbMessage::default()]);
        st.sticker_picker
            .pack_stickers_cache
            .insert(1, vec![StickerDetail::default()]);
        st.sticker_picker
            .category_stickers
            .push(StickerDetail::default());
        st.sticker_details_cache
            .insert(1, StickerDetail::default());
        st.recommended_stickers_json = Some(serde_json::json!([]));
        st.board_items_by_thread
            .insert(tmap_key.clone(), vec![BoardTopic::default()]);
        st.reminders_by_thread
            .insert(tmap_key.clone(), vec![ReminderItem::default()]);
        st.common_groups_by_uid
            .insert("u1".into(), vec!["g1".into()]);
        st.voice_waveforms.insert("v1".into(), vec![0.5]);
        st.inline_link_previews.insert(
            "https://example.com".into(),
            zalo_proto::models::ParsedLinkResponse::default(),
        );
        st.pinned_topics_by_thread
            .insert(tmap_key.clone(), vec![PinnedTopicItem::default()]);
        st.poll_details.insert(1, PollDetail::default());
        st.group_links.insert("g1".into(), GroupLinkDetail::default());
        st.todo_comments
            .insert("td1".into(), vec![DbTodoComment::default()]);
        st.zcloud.items.push(DbZCloudItem::default());

        ctx.data_mut(|d| {
            d.insert_temp(
                egui::Id::unique("chat_wallpaper_file_cache"),
                ("wall.png".to_string(), Some(tex.clone())),
            );
            d.insert_temp(
                egui::Id::unique("thread_msg_snapshot_cache"),
                (tmap_key.clone(), 42u64, Arc::new(vec![DbMessage::default()])),
            );
            d.insert_temp(
                egui::Id::unique("voice_items_cache"),
                (tmap_key.clone(), 43u64, Arc::new(vec![DbMessage::default()])),
            );
            d.insert_temp(
                egui::Id::unique("shared_items_cache"),
                (
                    tmap_key.clone(),
                    44u64,
                    Arc::new((Vec::new(), Vec::new(), Vec::new())
                        as crate::ui::right_drawer::SharedItemsTuple),
                ),
            );
        });

        st.enter_background_low_ram_mode(&ctx);

        assert!(st.textures.is_empty());
        assert!(st.texture_lru.is_empty());
        assert!(st.texture_last_used.is_empty());
        assert!(st.animated_images.is_empty());
        assert!(st.animated_image_lru.is_empty());
        assert!(st.animated_image_last_frame.is_empty());
        assert!(st.pending_image_requests.is_empty());
        assert!(st.failed_image_timestamps.is_empty());
        assert!(st.color_emoji_textures.is_empty());
        assert!(st.color_emoji_lru.is_empty());
        assert!(st.failed_color_emoji_keys.is_empty());
        assert!(st.cached_media_dirs.is_none());
        assert!(st.cached_media_file_paths.is_empty());
        assert!(st.doc_preview_state.pdf_page_textures.is_empty());
        assert!(st.pdf_preview_texture.is_none());
        assert!(st.qr_texture.is_none());
        assert!(st.parsed_attachment_cache.is_empty());
        assert!(st.profile_extra_by_uid.is_empty());
        assert!(st.full_avatar_by_uid.is_empty());
        assert!(st.biz_profile_by_uid.is_empty());
        assert!(st.friend_req_status_by_uid.is_empty());
        assert!(st.profile_rank_by_uid.is_empty());
        assert_eq!(st.mobile_sync.phase, MobileSyncPhase::WaitingMobileConfirm);
        assert_eq!(st.mobile_sync.sync_id.as_deref(), Some("sync_keep"));
        assert!(st.profile_loading_uids.contains("u_keep"));

        ctx.data(|d| {
            assert!(d
                .get_temp::<(String, Option<TextureHandle>)>(egui::Id::unique(
                    "chat_wallpaper_file_cache"
                ))
                .is_none());
            assert!(d
                .get_temp::<(String, u64, Arc<Vec<DbMessage>>)>(egui::Id::unique(
                    "thread_msg_snapshot_cache"
                ))
                .is_none());
            assert!(d
                .get_temp::<(String, u64, Arc<Vec<DbMessage>>)>(egui::Id::unique(
                    "voice_items_cache"
                ))
                .is_none());
            assert!(d
                .get_temp::<(String, u64, Arc<crate::ui::right_drawer::SharedItemsTuple>)>(
                    egui::Id::unique("shared_items_cache")
                )
                .is_none());
        });

        assert!(st.messages_by_thread.is_empty());
        assert!(st.background_messages_evicted);
        assert!(st.media_store_by_thread.is_empty());
        assert!(st.voice_items_by_thread.is_empty());
        assert!(st.sticker_picker.pack_stickers_cache.is_empty());
        assert!(st.sticker_picker.category_stickers.is_empty());
        assert!(st.sticker_details_cache.is_empty());
        assert!(st.recommended_stickers_json.is_none());
        assert!(st.board_items_by_thread.is_empty());
        assert!(st.reminders_by_thread.is_empty());
        assert!(st.common_groups_by_uid.is_empty());
        assert!(st.voice_waveforms.is_empty());
        assert!(st.inline_link_previews.is_empty());
        assert!(st.pinned_topics_by_thread.is_empty());
        assert!(st.poll_details.is_empty());
        assert!(st.group_links.is_empty());
        assert!(st.todo_comments.is_empty());
        assert!(st.zcloud.items.is_empty());

        // Essential state preserved.
        assert_eq!(st.self_uid, "me");
        assert!(st.self_user.is_some());
        assert_eq!(st.settings.font_scale, 1.15);
        assert!(st.app_lock.enabled);
        assert_eq!(st.selected_thread.as_ref(), Some(&th));
        assert_eq!(st.conversations.len(), 1);
        assert_eq!(st.total_unread(), 3);
        assert_eq!(st.thread_pending_unreads.get(&tmap_key), Some(&2));
        assert_eq!(st.users.len(), 1);
        assert_eq!(st.groups.len(), 1);
        assert_eq!(st.drafts.get(&th).map(|d| d.text.as_str()), Some("unsent draft"));

        // ZCloud open preserves zcloud.items while clearing other caches.
        st.nav_tab = NavTab::Cloud;
        st.zcloud.items.push(DbZCloudItem::default());
        st.messages_by_thread
            .insert(tmap_key.clone(), vec![DbMessage::default()]);
        st.enter_background_low_ram_mode(&ctx);
        assert_eq!(st.zcloud.items.len(), 1);
        assert!(st.messages_by_thread.is_empty());

        // Popout open preserves reloadable thread caches while clearing GPU caches.
        st.nav_tab = NavTab::Messages;
        st.background_messages_evicted = false;
        st.popout_threads.push(th.clone());
        st.insert_texture("k2".into(), tex.clone());
        st.messages_by_thread
            .insert(tmap_key.clone(), vec![DbMessage::default()]);
        st.enter_background_low_ram_mode(&ctx);
        assert!(st.textures.is_empty());
        assert_eq!(st.messages_by_thread.len(), 1);
        assert!(!st.background_messages_evicted);

        // reset_for_logout also clears color emoji and media path caches.
        st.background_messages_evicted = true;
        st.color_emoji_textures.insert(("🎉".into(), 32), tex);
        st.color_emoji_lru.push_back(("🎉".into(), 32));
        st.failed_color_emoji_keys.insert(("\u{200D}".into(), 32));
        st.cached_media_dirs = Some(("me".into(), None, None));
        st.cached_media_file_paths
            .insert("https://cdn/cached.jpg".into(), None);
        st.advance_ui_frame();
        st.texture_last_used.insert("k3".into(), (st.ui_frame_seq, 1));
        st.animated_image_last_frame.insert("ak3".into(), st.ui_frame_seq);
        st.reset_for_logout();
        assert!(!st.background_messages_evicted);
        assert!(st.color_emoji_textures.is_empty());
        assert!(st.color_emoji_lru.is_empty());
        assert!(st.failed_color_emoji_keys.is_empty());
        assert!(st.cached_media_dirs.is_none());
        assert!(st.cached_media_file_paths.is_empty());
        assert!(st.texture_last_used.is_empty());
        assert!(st.animated_image_last_frame.is_empty());
        assert_eq!(st.ui_frame_seq, 0);
        assert_eq!(st.texture_access_tick, 0);
    }

    #[test]
    fn mobile_sync_progress_and_profile_extra_cache_helpers_work() {
        assert!(!MobileSyncPhase::Idle.is_running());
        assert!(!MobileSyncPhase::Completed.is_running());
        assert!(!MobileSyncPhase::Cancelled.is_running());
        assert!(!MobileSyncPhase::Failed.is_running());
        assert!(MobileSyncPhase::WaitingMobileWakeup.is_running());
        assert!(MobileSyncPhase::WaitingMobileConfirm.is_running());
        assert!(MobileSyncPhase::DownloadingMetadata.is_running());
        assert!(MobileSyncPhase::ImportingConversations.is_running());
        assert!(MobileSyncPhase::DownloadingMessages.is_running());
        assert!(MobileSyncPhase::ImportingMessages.is_running());
        assert!(MobileSyncPhase::SyncingThread.is_running());

        let idle = MobileSyncProgress::default();
        assert!(idle.display_text().is_none());
        assert!(!idle.is_active());

        let running = MobileSyncProgress {
            phase: MobileSyncPhase::DownloadingMessages,
            ..Default::default()
        };
        assert!(running.is_active());
        assert_eq!(
            running.display_text(),
            Some("Đang tải lịch sử tin nhắn từ điện thoại...")
        );

        let failed = MobileSyncProgress {
            phase: MobileSyncPhase::Failed,
            error_message: Some("Kết nối bị gián đoạn.".into()),
            ..Default::default()
        };
        assert!(!failed.is_active());
        assert_eq!(failed.display_text(), Some("Kết nối bị gián đoạn."));

        let extra = ProfileExtraCache::from_proto(
            ProfileExtraInfo {
                photos: vec!["https://cdn/1.jpg".into()],
                bk_photos: vec!["https://bk/1.jpg".into()],
                group_ids: vec!["g10".into()],
            },
            1_700_000_000_000,
        );
        assert_eq!(extra.photos, vec!["https://cdn/1.jpg"]);
        assert_eq!(extra.bk_photos, vec!["https://bk/1.jpg"]);
        assert_eq!(extra.group_ids, vec!["g10"]);
        assert_eq!(extra.fetched_at_ms, 1_700_000_000_000);
    }

    #[test]
    fn animated_image_frame_at_returns_remaining_ms_until_next_boundary() {
        let ctx = egui::Context::default();
        let f0 = make_test_texture(&ctx, "anim_f0", 4, 4);
        let f1 = make_test_texture(&ctx, "anim_f1", 4, 4);
        let f2 = make_test_texture(&ctx, "anim_f2", 4, 4);

        let anim = AnimatedImageFrames {
            key: "anim_timing".into(),
            frames: vec![(f0.clone(), 40), (f1.clone(), 80), (f2.clone(), 30)],
            total_duration_ms: 150,
        };

        let cases = [
            (0u64, f0.id(), 40u64),
            (15, f0.id(), 25),
            (39, f0.id(), 1),
            (40, f1.id(), 80),
            (65, f1.id(), 55),
            (119, f1.id(), 1),
            (120, f2.id(), 30),
            (149, f2.id(), 1),
            (150, f0.id(), 40),
            (195, f1.id(), 75),
            (299, f2.id(), 1),
        ];
        for (elapsed_ms, expected_id, expected_wait) in cases {
            let (tex, wait_ms) = anim.frame_at(elapsed_ms).expect("frame_at result");
            assert_eq!(tex.id(), expected_id, "elapsed_ms={elapsed_ms}");
            assert_eq!(wait_ms, expected_wait, "elapsed_ms={elapsed_ms}");
        }

        let zero_delay = AnimatedImageFrames {
            key: "anim_zero_delay".into(),
            frames: vec![(f0.clone(), 0), (f1.clone(), 10)],
            total_duration_ms: 20,
        };
        let (tex, wait_ms) = zero_delay.frame_at(0).expect("zero delay first frame");
        assert_eq!(tex.id(), f0.id());
        assert_eq!(wait_ms, 1);
        let (tex, wait_ms) = zero_delay.frame_at(15).expect("fallback last frame");
        assert_eq!(tex.id(), f1.id());
        assert_eq!(wait_ms, 10);
    }

    #[test]
    fn color_emoji_negative_cache_skips_repeat_failures_and_enforces_cap() {
        let ctx = egui::Context::default();
        let mut st = AppState::new(ThemeMode::Light);

        assert!(st.ensure_color_emoji_texture(&ctx, "   ", 24).is_none());
        assert!(st.failed_color_emoji_keys.is_empty());

        assert!(st.ensure_color_emoji_texture(&ctx, "\u{200D}", 24).is_none());
        assert!(st.failed_color_emoji_keys.contains(&("\u{200D}".into(), 24)));
        assert_eq!(st.failed_color_emoji_keys.len(), 1);

        assert!(st.ensure_color_emoji_texture(&ctx, "\u{200D}", 24).is_none());
        assert_eq!(st.failed_color_emoji_keys.len(), 1);

        st.failed_color_emoji_keys.insert(("😀".into(), 24));
        assert!(st.ensure_color_emoji_texture(&ctx, "😀", 24).is_none());
        assert!(!st.color_emoji_textures.contains_key(&("😀".into(), 24)));

        for i in 0..512 {
            if st.failed_color_emoji_keys.len() >= 512 {
                break;
            }
            st.failed_color_emoji_keys.insert((format!("bad_{i}"), 24));
        }
        assert_eq!(st.failed_color_emoji_keys.len(), 512);

        assert!(st.ensure_color_emoji_texture(&ctx, "\u{200D}", 32).is_none());
        assert_eq!(st.failed_color_emoji_keys.len(), 1);
        assert!(st.failed_color_emoji_keys.contains(&("\u{200D}".into(), 32)));
    }

    #[test]
    fn cached_media_path_lookup_caches_hits_misses_invalidates_and_resets_on_uid_change() {
        let mut st = AppState::new(ThemeMode::Light);
        let peek_uid = format!("peek_uid_{}", std::process::id());
        st.self_uid = peek_uid.clone();

        assert!(st.resolve_cached_media_path("   ").is_none());
        assert!(st.cached_media_dirs.is_none());
        assert!(st.cached_media_file_paths.is_empty());

        let missing_real_url = "https://example.com/missing_real_test.png";
        assert!(st.resolve_cached_media_path(missing_real_url).is_none());
        assert_eq!(
            st.cached_media_dirs,
            Some((
                peek_uid.clone(),
                zalo_store::peek_account_media_cache_dir(&peek_uid),
                zalo_store::peek_media_cache_dir(),
            ))
        );
        assert_eq!(st.cached_media_file_paths.get(missing_real_url), Some(&None));

        let temp_root = std::env::temp_dir().join(format!(
            "zalo_state_media_cache_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_root);
        let acct_dir = temp_root.join("acct");
        let shared_dir = temp_root.join("shared");
        std::fs::create_dir_all(&acct_dir).expect("create temp acct_dir");
        std::fs::create_dir_all(&shared_dir).expect("create temp shared_dir");

        let acct_url = "https://example.com/acct.png";
        let shared_url = "https://example.com/shared.png";
        let miss_url = "https://example.com/miss.png";
        let acct_file = acct_dir.join(zalo_store::url_cache_key(acct_url));
        let shadow_shared_file = shared_dir.join(zalo_store::url_cache_key(acct_url));
        let shared_file = shared_dir.join(zalo_store::url_cache_key(shared_url));
        let miss_file = acct_dir.join(zalo_store::url_cache_key(miss_url));

        std::fs::write(&acct_file, b"acct").expect("write acct_file");
        std::fs::write(&shadow_shared_file, b"shared_shadow").expect("write shadow_shared_file");
        std::fs::write(&shared_file, b"shared").expect("write shared_file");

        st.self_uid = "u_cache_test".into();
        st.cached_media_dirs = Some((
            "u_cache_test".into(),
            Some(acct_dir.clone()),
            Some(shared_dir.clone()),
        ));

        assert_eq!(
            st.resolve_cached_media_path(" https://example.com/acct.png "),
            Some(acct_file.clone())
        );
        assert_eq!(
            st.resolve_cached_media_path(shared_url),
            Some(shared_file.clone())
        );
        assert_eq!(st.resolve_cached_media_path(miss_url), None);
        assert_eq!(st.cached_media_file_paths.get(miss_url), Some(&None));

        std::fs::write(&miss_file, b"late_download").expect("write miss_file");
        assert_eq!(st.resolve_cached_media_path(miss_url), None);

        st.invalidate_negative_cached_media_paths();
        assert!(!st.cached_media_file_paths.contains_key(miss_url));
        assert!(st.cached_media_file_paths.contains_key(acct_url));
        assert!(st.cached_media_file_paths.contains_key(shared_url));
        assert_eq!(
            st.resolve_cached_media_path(miss_url),
            Some(miss_file.clone())
        );

        st.invalidate_cached_media_path(Some("   "));
        assert!(st.cached_media_file_paths.contains_key(acct_url));
        st.invalidate_cached_media_path(Some(" https://example.com/acct.png "));
        assert!(!st.cached_media_file_paths.contains_key(acct_url));
        assert!(st.cached_media_file_paths.contains_key(shared_url));

        st.invalidate_cached_media_path(None);
        assert!(st.cached_media_file_paths.is_empty());

        for i in 0..1024 {
            st.cached_media_file_paths
                .insert(format!("https://example.com/bulk_{i}.png"), None);
        }
        assert_eq!(
            st.resolve_cached_media_path(acct_url),
            Some(acct_file.clone())
        );
        assert_eq!(st.cached_media_file_paths.len(), 1);

        st.self_uid = format!("u_other_{}", std::process::id());
        assert!(st.resolve_cached_media_path(shared_url).is_none());
        assert_eq!(st.cached_media_file_paths.len(), 1);
        assert_eq!(
            st.cached_media_dirs.as_ref().map(|(uid, _, _)| uid.as_str()),
            Some(st.self_uid.as_str())
        );

        let _ = std::fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn parse_message_attachment_detects_borderless_native_photo_sticker() {
        let native_sticker = DbMessage {
            msg_type: "chat.photo".into(),
            content_json: serde_json::json!({
                "title": "",
                "description": "",
                "href": "https://cdn/native_fallback.png",
                "thumb": "https://cdn/native_thumb.png",
                "params": serde_json::json!({
                    "hd": "https://cdn/native_fallback.png",
                    "width": 320,
                    "height": 320,
                    "webp": {
                        "width": 320,
                        "height": 320,
                        "url": "https://cdn/native_sticker.webp"
                    }
                })
                .to_string()
            })
            .to_string(),
            extra_json: serde_json::json!({
                "propertyExt": {
                    "type": 3,
                    "subType": 0,
                    "color": -1,
                    "size": -1
                }
            })
            .to_string(),
            ..Default::default()
        };

        let parsed = parse_message_attachment(&native_sticker);
        assert_eq!(parsed.kind, AttachmentRenderKind::Sticker);
        assert_eq!(parsed.url, "https://cdn/native_sticker.webp");
        assert_eq!(parsed.thumb_url, "https://cdn/native_thumb.png");
    }

    #[test]
    fn parse_message_attachment_keeps_regular_photo_as_image() {
        let regular_photo = DbMessage {
            msg_type: "chat.photo".into(),
            content_json: serde_json::json!({
                "title": "",
                "description": "",
                "href": "https://cdn/photo.jpg",
                "thumb": "https://cdn/photo_thumb.jpg",
                "params": serde_json::json!({
                    "hd": "https://cdn/photo_hd.jpg",
                    "width": 1280,
                    "height": 720
                })
                .to_string()
            })
            .to_string(),
            ..Default::default()
        };

        let parsed = parse_message_attachment(&regular_photo);
        assert_eq!(parsed.kind, AttachmentRenderKind::Image);
        assert_eq!(parsed.url, "https://cdn/photo.jpg");
    }

    #[test]
    fn claim_image_request_dedups_cools_down_and_recovers_after_low_ram() {
        let ctx = egui::Context::default();
        let mut st = AppState::new(ThemeMode::Light);
        let key = "custom_sticker:cs_1";

        assert!(st.claim_image_request(key, 1_000));
        assert!(!st.claim_image_request(key, 1_100));

        st.pending_image_requests.remove(key);
        st.failed_image_timestamps.insert(key.to_string(), 1_200);
        assert!(!st.claim_image_request(key, 1_200 + IMAGE_RETRY_COOLDOWN_MS - 1));
        assert!(st.claim_image_request(key, 1_200 + IMAGE_RETRY_COOLDOWN_MS));

        st.pending_image_requests.remove(key);
        st.insert_texture(key.to_string(), make_test_texture(&ctx, key, 16, 16));
        assert!(!st.claim_image_request(key, 100_000));

        st.enter_background_low_ram_mode(&ctx);
        assert!(st.claim_image_request(key, 100_100));
    }

    #[test]
    fn reconcile_custom_stickers_evicts_stale_keys_and_clears_cooldowns() {
        let ctx = egui::Context::default();
        let mut st = AppState::new(ThemeMode::Light);

        st.insert_texture(
            "custom_sticker:keep".into(),
            make_test_texture(&ctx, "keep", 16, 16),
        );
        st.insert_texture(
            "custom_sticker:removed".into(),
            make_test_texture(&ctx, "removed", 16, 16),
        );
        st.insert_texture(
            "stk:unrelated".into(),
            make_test_texture(&ctx, "unrelated", 16, 16),
        );
        st.insert_animated_image(
            "custom_sticker:removed_anim".into(),
            AnimatedImageFrames {
                key: "custom_sticker:removed_anim".into(),
                frames: vec![(make_test_texture(&ctx, "anim", 8, 8), 50)],
                total_duration_ms: 50,
            },
        );
        st.pending_image_requests
            .insert("custom_sticker:removed".into());
        st.pending_image_requests
            .insert("custom_sticker:keep".into());
        st.pending_image_requests.insert("stk:unrelated".into());
        st.failed_image_timestamps
            .insert("custom_sticker:keep".into(), 5_000);
        st.failed_image_timestamps
            .insert("custom_sticker:removed".into(), 5_000);
        st.failed_image_timestamps
            .insert("stk:unrelated".into(), 5_000);

        let items = vec![CustomStickerItem {
            id: "keep".into(),
            name: "Keep".into(),
            file_path: PathBuf::from("keep.webp"),
            width: 64,
            height: 64,
            uploaded_url: None,
        }];
        st.reconcile_custom_stickers(items);

        assert!(st.textures.contains_key("custom_sticker:keep"));
        assert!(!st.textures.contains_key("custom_sticker:removed"));
        assert!(!st
            .animated_images
            .contains_key("custom_sticker:removed_anim"));
        assert!(st.textures.contains_key("stk:unrelated"));
        assert!(st.pending_image_requests.contains("custom_sticker:keep"));
        assert!(!st.pending_image_requests.contains("custom_sticker:removed"));
        assert!(st.pending_image_requests.contains("stk:unrelated"));
        assert!(!st
            .failed_image_timestamps
            .contains_key("custom_sticker:keep"));
        assert!(!st
            .failed_image_timestamps
            .contains_key("custom_sticker:removed"));
        assert!(st.failed_image_timestamps.contains_key("stk:unrelated"));
        assert_eq!(st.custom_stickers.len(), 1);
    }

    #[test]
    fn parse_message_attachment_handles_zero_width_video_rotation_and_live_video() {
        let fallback_video = DbMessage {
            msg_type: "chat.video.msg".into(),
            content_json: serde_json::json!({
                "href": "https://cdn/video_zero.mp4",
                "params": serde_json::json!({
                    "width": 0,
                    "height": 0,
                    "video_width": 1080,
                    "video_height": 1920
                })
                .to_string()
            })
            .to_string(),
            ..Default::default()
        };
        let parsed_fallback = parse_message_attachment(&fallback_video);
        assert_eq!(parsed_fallback.kind, AttachmentRenderKind::Video);
        assert_eq!((parsed_fallback.width, parsed_fallback.height), (1080, 1920));

        let rotated_video = DbMessage {
            msg_type: "chat.video.msg".into(),
            content_json: serde_json::json!({
                "href": "https://cdn/video_rot.mp4",
                "params": serde_json::json!({
                    "width": 1280,
                    "height": 720,
                    "video_rotation": 90
                })
                .to_string()
            })
            .to_string(),
            ..Default::default()
        };
        let parsed_rotated = parse_message_attachment(&rotated_video);
        assert_eq!(parsed_rotated.kind, AttachmentRenderKind::Video);
        assert_eq!((parsed_rotated.width, parsed_rotated.height), (720, 1280));

        let live_video = DbMessage {
            msg_type: "chat.video.live.msg".into(),
            content_json: serde_json::json!({
                "href": "https://cdn/live_video.mp4",
                "params": serde_json::json!({
                    "videoWidth": 1920,
                    "videoHeight": 1080,
                    "videoRotation": -90
                })
                .to_string()
            })
            .to_string(),
            ..Default::default()
        };
        let parsed_live = parse_message_attachment(&live_video);
        assert_eq!(parsed_live.kind, AttachmentRenderKind::Video);
        assert_eq!((parsed_live.width, parsed_live.height), (1080, 1920));
    }

    #[test]
    fn decode_rgba_image_applies_exif_orientation_6() {
        use image::ImageEncoder;

        let raw_rgb = image::RgbImage::from_fn(4, 2, |x, _y| {
            if x < 2 {
                image::Rgb([255, 0, 0])
            } else {
                image::Rgb([0, 0, 255])
            }
        });
        let mut base_jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut base_jpeg, 95)
            .write_image(raw_rgb.as_raw(), 4, 2, image::ExtendedColorType::Rgb8)
            .expect("encode 4x2 JPEG");
        assert!(base_jpeg.starts_with(&[0xFF, 0xD8]));

        let mut app1 = Vec::new();
        app1.extend_from_slice(&[0xFF, 0xE1]);
        app1.extend_from_slice(&34u16.to_be_bytes());
        app1.extend_from_slice(b"Exif\0\0");
        app1.extend_from_slice(&[0x4D, 0x4D, 0x00, 0x2A]);
        app1.extend_from_slice(&8u32.to_be_bytes());
        app1.extend_from_slice(&1u16.to_be_bytes());
        app1.extend_from_slice(&0x0112u16.to_be_bytes());
        app1.extend_from_slice(&3u16.to_be_bytes());
        app1.extend_from_slice(&1u32.to_be_bytes());
        app1.extend_from_slice(&6u16.to_be_bytes());
        app1.extend_from_slice(&0u16.to_be_bytes());
        app1.extend_from_slice(&0u32.to_be_bytes());

        let mut jpeg_with_exif = Vec::with_capacity(base_jpeg.len() + app1.len());
        jpeg_with_exif.extend_from_slice(&base_jpeg[..2]);
        jpeg_with_exif.extend_from_slice(&app1);
        jpeg_with_exif.extend_from_slice(&base_jpeg[2..]);

        let (w, h, rgba) =
            decode_rgba_image(&jpeg_with_exif, 256).expect("decode EXIF orientation 6 JPEG");
        assert_eq!((w, h), (2, 4));
        assert_eq!(rgba.len(), 2 * 4 * 4);
        assert!(rgba[0] > 200 && rgba[2] < 60);
        let last_row_off = 3 * 2 * 4;
        assert!(rgba[last_row_off + 2] > 200 && rgba[last_row_off] < 60);
    }

    #[test]
    fn avatar_cdn_size_extracts_valid_host_prefixes() {
        assert_eq!(
            avatar_cdn_size("https://s120-ava-talk.zadn.vn/1/2/abc.jpg"),
            Some(120)
        );
        assert_eq!(
            avatar_cdn_size("  http://s240-ava-talk.zadn.vn/1/2/abc.jpg?key=1  "),
            Some(240)
        );
        assert_eq!(avatar_cdn_size("https://ava-talk.zadn.vn/1/2/abc.jpg"), None);
        assert_eq!(avatar_cdn_size("https://example.com/s120-avatar.jpg"), None);
        assert_eq!(avatar_cdn_size("https://s-ava-talk.zadn.vn/abc.jpg"), None);
        assert_eq!(avatar_cdn_size(""), None);
    }

    #[test]
    fn avatar_urls_same_photo_matches_across_sizes_and_queries() {
        assert!(avatar_urls_same_photo(
            "https://s120-ava-talk.zadn.vn/a/b/c.jpg?key=first",
            "http://s240-ava-talk.zadn.vn/a/b/c.jpg?key=second#frag",
        ));
        assert!(!avatar_urls_same_photo(
            "https://s120-ava-talk.zadn.vn/a/b/c.jpg",
            "https://s240-ava-talk.zadn.vn/a/b/other.jpg",
        ));
        assert!(!avatar_urls_same_photo(
            "https://s120-ava-talk.zadn.vn/a/b/c.jpg",
            "https://s240-ava-talk.zadn.vn/x/b/c.jpg",
        ));
        assert!(!avatar_urls_same_photo("", "https://s120-ava-talk.zadn.vn/a/b/c.jpg"));
        assert!(!avatar_urls_same_photo("   ", ""));
    }

    #[test]
    fn prefer_higher_res_avatar_keeps_larger_same_photo_and_updates_otherwise() {
        let s240 = "https://s240-ava-talk.zadn.vn/a/b/c.jpg?key=old";
        let s120 = "https://s120-ava-talk.zadn.vn/a/b/c.jpg?key=new";
        assert_eq!(prefer_higher_res_avatar(s240, s120), s240);

        assert_eq!(prefer_higher_res_avatar(s120, s240), s240);

        let s240_new = "https://s240-ava-talk.zadn.vn/a/b/c.jpg?key=newer";
        assert_eq!(prefer_higher_res_avatar(s240, s240_new), s240_new);

        let different = "https://s120-ava-talk.zadn.vn/a/b/other.jpg";
        assert_eq!(prefer_higher_res_avatar(s240, different), different);

        assert_eq!(prefer_higher_res_avatar(&format!("  {s240}  "), "  "), s240);
    }

    #[test]
    fn state_revisions_and_precomputed_attachment_metadata_work() {
        let mut st = AppState::new(ThemeMode::Light);
        assert_eq!(st.conversations_rev, 0);
        st.bump_conversations_rev();
        assert_eq!(st.conversations_rev, 1);

        assert_eq!(st.thread_msg_rev("0:u1"), 0);
        st.bump_thread_msg_rev("0:u1");
        st.bump_thread_msg_rev("0:u1");
        assert_eq!(st.thread_msg_rev("0:u1"), 2);

        let fwd_msg = DbMessage {
            msg_type: "chat.text".into(),
            content_text: "hello".into(),
            content_json: serde_json::json!({
                "title": "hello",
                "params": r#"{"fwLvl": 1}"#
            })
            .to_string(),
            extra_json: serde_json::json!({
                "urgency": 2,
                "oaInfo": { "isVerified": true }
            })
            .to_string(),
            ..Default::default()
        };
        let parsed = parse_message_attachment(&fwd_msg);
        assert!(parsed.is_forwarded);
        assert_eq!(parsed.urgency, 2);
        assert!(parsed.sender_oa_verified);
        assert!(!parsed.sender_zalo_bot);
        assert!(!parsed.is_bank_transfer_card);
        assert!(!parsed.is_zinstant_card);
    }

    #[test]
    fn normalize_jxl_photo_url_to_jpg_handles_jxl_paths_queries_and_non_jxl() {
        assert_eq!(
            normalize_jxl_photo_url_to_jpg("https://photo-stal-1.zdn.vn/gr/jxl/2026/abc.jxl")
                .as_deref(),
            Some("https://photo-stal-1.zdn.vn/gr/jpg/2026/abc.jpg")
        );
        assert_eq!(
            normalize_jxl_photo_url_to_jpg(
                "  https://photo-stal-1.zdn.vn/gr/jxl/2026/abc.JXL?w=800#frag  "
            )
            .as_deref(),
            Some("https://photo-stal-1.zdn.vn/gr/jpg/2026/abc.jpg?w=800#frag")
        );
        assert_eq!(
            normalize_jxl_photo_url_to_jpg("http://cdn.example.com/imgs/photo.jxl?sig=1")
                .as_deref(),
            Some("http://cdn.example.com/imgs/photo.jpg?sig=1")
        );
        assert_eq!(
            normalize_jxl_photo_url_to_jpg("https://cdn.example.com/jxl/photo.png").as_deref(),
            Some("https://cdn.example.com/jpg/photo.png")
        );
        assert_eq!(
            normalize_jxl_photo_url_to_jpg("https://photo-stal-1.zdn.vn/gr/jpg/2026/abc.jpg"),
            None
        );
        assert_eq!(
            normalize_jxl_photo_url_to_jpg("https://cdn.example.com/photo.jpg?hint=.jxl"),
            None
        );
        assert_eq!(
            normalize_jxl_photo_url_to_jpg("/local/jxl/photo.jxl"),
            None
        );
        assert_eq!(normalize_jxl_photo_url_to_jpg(""), None);
    }

    #[test]
    fn expand_photo_url_variants_covers_photo_stal_and_zpc_patterns() {
        assert_eq!(
            expand_photo_url_variants("https://photo-stal-1.zdn.vn/gr/jxl/2026/abc.jxl"),
            vec![
                "https://photo-stal-1.zdn.vn/gr/jpg/2026/abc.jpg".to_string(),
                "https://photo-stal-1.zdn.vn/gr/jxl/2026/abc.jxl".to_string(),
            ]
        );
        assert_eq!(
            expand_photo_url_variants("https://f20-zpc.zdn.vn/jxl/123/abc.jxl?a=1"),
            vec![
                "https://f20-zpc.zdn.vn/jpg/123/abc.jpg?a=1".to_string(),
                "https://f20-zpc.zdn.vn/123/abc.jpg?a=1".to_string(),
                "https://f20-zpc.zdn.vn/jxl/123/abc.jxl?a=1".to_string(),
            ]
        );
        assert_eq!(
            expand_photo_url_variants("https://f20-zpc.zdn.vn/jpg/123/abc.jpg?a=1"),
            vec![
                "https://f20-zpc.zdn.vn/jpg/123/abc.jpg?a=1".to_string(),
                "https://f20-zpc.zdn.vn/123/abc.jpg?a=1".to_string(),
                "https://f20-zpc.zdn.vn/jxl/123/abc.jxl?a=1".to_string(),
            ]
        );
        assert_eq!(
            expand_photo_url_variants("https://cdn.example.com/plain.png"),
            vec!["https://cdn.example.com/plain.png".to_string()]
        );
        assert!(expand_photo_url_variants("   ").is_empty());
        assert_eq!(
            strip_zpc_jpg_segment("https://photo-stal-1.zdn.vn/gr/jpg/123/abc.jpg"),
            None
        );
    }

    #[test]
    fn collect_photo_fallback_urls_deduplicates_and_omits_primary() {
        let att = ParsedMessageAttachment {
            thumb_url: "https://photo-stal-1.zdn.vn/gr/jxl/1/t.jxl".into(),
            url: "https://photo-stal-1.zdn.vn/gr/jpg/1/t.jpg".into(),
            hd_url: "https://photo-stal-1.zdn.vn/gr/jpg/1/hd.jpg".into(),
            ..Default::default()
        };
        assert_eq!(
            collect_photo_fallback_urls(&att, " https://photo-stal-1.zdn.vn/gr/jpg/1/t.jpg "),
            vec![
                "https://photo-stal-1.zdn.vn/gr/jxl/1/t.jxl".to_string(),
                "https://photo-stal-1.zdn.vn/gr/jpg/1/hd.jpg".to_string(),
            ]
        );

        let dup_att = ParsedMessageAttachment {
            thumb_url: "https://cdn/a.jpg".into(),
            url: "https://cdn/a.jpg".into(),
            hd_url: "".into(),
            ..Default::default()
        };
        assert!(collect_photo_fallback_urls(&dup_att, "https://cdn/a.jpg").is_empty());
    }

    #[test]
    fn parse_message_attachment_normalizes_jxl_only_for_photos() {
        let photo_msg = DbMessage {
            msg_type: "chat.photo".into(),
            content_json: serde_json::json!({
                "href": "https://photo-stal-1.zdn.vn/gr/jxl/1/img.jxl?k=1",
                "thumb": "https://photo-stal-1.zdn.vn/gr/jxl/1/th.jxl",
                "params": serde_json::json!({
                    "hd": "https://photo-stal-1.zdn.vn/gr/jxl/1/hd.jxl"
                })
                .to_string()
            })
            .to_string(),
            ..Default::default()
        };
        let parsed_photo = parse_message_attachment(&photo_msg);
        assert_eq!(parsed_photo.kind, AttachmentRenderKind::Image);
        assert_eq!(
            parsed_photo.url,
            "https://photo-stal-1.zdn.vn/gr/jpg/1/img.jpg?k=1"
        );
        assert_eq!(
            parsed_photo.thumb_url,
            "https://photo-stal-1.zdn.vn/gr/jpg/1/th.jpg"
        );
        assert_eq!(
            parsed_photo.hd_url,
            "https://photo-stal-1.zdn.vn/gr/jpg/1/hd.jpg"
        );

        let file_msg = DbMessage {
            msg_type: "share.file".into(),
            content_json: serde_json::json!({
                "href": "https://f20-zpc.zdn.vn/jxl/123/raw_file.jxl",
                "title": "raw_file.jxl",
                "params": serde_json::json!({
                    "fileName": "raw_file.jxl",
                    "fileExt": "jxl"
                })
                .to_string()
            })
            .to_string(),
            ..Default::default()
        };
        let parsed_file = parse_message_attachment(&file_msg);
        assert_eq!(parsed_file.kind, AttachmentRenderKind::File);
        assert_eq!(
            parsed_file.url,
            "https://f20-zpc.zdn.vn/jxl/123/raw_file.jxl"
        );
    }

    #[test]
    fn expired_image_keys_and_zalo_emoji_atlas_lifecycle() {
        let ctx = egui::Context::default();
        let mut st = AppState::new(ThemeMode::Light);
        let key = "msg_img:dead_404";

        assert!(!st.is_image_failed(key, 1_000));
        st.expired_image_keys.insert(key.to_string());
        assert!(st.is_image_failed(key, 1_000));
        assert!(st.is_image_failed(key, i64::MAX / 2));
        assert!(!st.claim_image_request(key, i64::MAX / 2));

        st.zalo_emoji_atlas = Some(make_test_texture(&ctx, "emoji_atlas", 16, 16));
        st.zalo_emoji_atlas_requested = true;
        st.enter_background_low_ram_mode(&ctx);
        assert!(st.zalo_emoji_atlas.is_none());
        assert!(!st.zalo_emoji_atlas_requested);
        assert!(st.is_image_failed(key, 9_999_999));

        st.zalo_emoji_atlas = Some(make_test_texture(&ctx, "emoji_atlas_2", 16, 16));
        st.zalo_emoji_atlas_requested = true;
        st.reset_for_logout();
        assert!(st.expired_image_keys.is_empty());
        assert!(!st.is_image_failed(key, 1_000));
        assert!(st.zalo_emoji_atlas.is_none());
        assert!(!st.zalo_emoji_atlas_requested);
    }

    #[test]
    fn parse_message_attachment_reads_snake_case_album_and_stringified_property_ext() {
        let server_photo = DbMessage {
            msg_id: "1".into(),
            cli_msg_id: "1".into(),
            msg_type: "chat.photo".into(),
            content_json: serde_json::json!({
                "href": "https://example.com/1.jpg",
                "thumb": "https://example.com/1_t.jpg",
                "params": serde_json::json!({
                    "is_group_layout": 1,
                    "group_layout_id": "1735141877123",
                    "id_in_group": 0,
                    "total_item_in_group": 2
                })
                .to_string()
            })
            .to_string(),
            ..Default::default()
        };
        let parsed = parse_message_attachment(&server_photo);
        assert_eq!(parsed.group_layout_id, 1_735_141_877_123);
        assert_eq!(parsed.total_in_group, 2);

        let string_ext_photo = DbMessage {
            msg_id: "2".into(),
            cli_msg_id: "2".into(),
            msg_type: "chat.photo".into(),
            content_json: serde_json::json!({
                "href": "https://example.com/2.jpg",
                "params": "{}"
            })
            .to_string(),
            extra_json: serde_json::json!({
                "propertyExt": r#"{"groupMediaMsg":{"groupLayoutId":"1735141877123","totalItemInGroup":2}}"#
            })
            .to_string(),
            ..Default::default()
        };
        let parsed_ext = parse_message_attachment(&string_ext_photo);
        assert_eq!(parsed_ext.group_layout_id, 1_735_141_877_123);
        assert_eq!(parsed_ext.total_in_group, 2);

        let singleton = DbMessage {
            msg_id: "3".into(),
            cli_msg_id: "3".into(),
            msg_type: "chat.photo".into(),
            content_json: serde_json::json!({
                "href": "https://example.com/3.jpg",
                "params": serde_json::json!({
                    "group_layout_id": "1735141877123",
                    "total_item_in_group": 1
                })
                .to_string()
            })
            .to_string(),
            ..Default::default()
        };
        assert_eq!(parse_message_attachment(&singleton).group_layout_id, 0);
    }

    #[test]
    fn stranger_classification_excludes_self_cloud_oa_bot_and_blocked() {
        let mut st = AppState::new(ThemeMode::Light);
        st.self_uid = "self_1".into();
        st.send2me_id = "cloud_1".into();
        st.users.insert(
            "friend_1".into(),
            DbUser {
                uid: "friend_1".into(),
                is_friend: true,
                ..Default::default()
            },
        );
        st.users.insert(
            "stranger_1".into(),
            DbUser {
                uid: "stranger_1".into(),
                is_friend: false,
                ..Default::default()
            },
        );
        st.users.insert(
            "blocked_1".into(),
            DbUser {
                uid: "blocked_1".into(),
                is_friend: false,
                is_blocked: true,
                ..Default::default()
            },
        );
        st.users.insert(
            "bot_1".into(),
            DbUser {
                uid: "bot_1".into(),
                is_friend: false,
                account_type: 8,
                ..Default::default()
            },
        );
        st.users.insert(
            "oa_1".into(),
            DbUser {
                uid: "oa_1".into(),
                is_friend: false,
                account_type: 5,
                ..Default::default()
            },
        );

        assert!(st.user_is_stranger("stranger_1", false));
        assert!(!st.user_is_stranger("friend_1", false));
        assert!(!st.user_is_stranger("self_1", false));
        assert!(!st.user_is_stranger("cloud_1", false));
        assert!(!st.user_is_stranger("stranger_1", true));
        assert!(!st.user_is_stranger("blocked_1", false));
        assert!(!st.user_is_stranger("bot_1", false));
        assert!(!st.user_is_stranger("oa_1", false));

        let blocked_badges = st.collect_user_status_badges("blocked_1", false, false, "vi");
        assert_eq!(blocked_badges.len(), 1);
        assert_eq!(blocked_badges[0].label, "Đã chặn");
    }

    #[test]
    fn request_scroll_to_selected_conv_defers_unsynced_zero_ts_until_timestamp_arrives() {
        let mut st = AppState::new(ThemeMode::Light);
        let grp = ThreadKey::group("g_new");
        let other = ThreadKey::user("u_other");

        st.conversations = vec![
            DbConversation {
                thread_id: "u_other".into(),
                thread_type: thread_type::USER,
                title: "Other".into(),
                last_msg_ts: 1_798_000_000_000,
                ..Default::default()
            },
            DbConversation {
                thread_id: "g_new".into(),
                thread_type: thread_type::GROUP,
                title: "New Group".into(),
                last_msg_ts: 0,
                ..Default::default()
            },
        ];

        st.selected_thread = Some(grp.clone());
        st.request_scroll_to_selected_conv(&grp);
        assert!(!st.scroll_to_selected_conv);
        assert_eq!(st.pending_scroll_selected_conv.as_ref(), Some(&grp));

        // ConversationsUpdated with real timestamp resolves the deferred scroll.
        st.conversations[1].last_msg_ts = 1_798_359_095_000;
        st.resolve_pending_scroll_selected_conv();
        assert!(st.scroll_to_selected_conv);
        assert!(st.pending_scroll_selected_conv.is_none());

        // Switching threads cancels any pending deferred scroll.
        st.conversations[1].last_msg_ts = 0;
        st.scroll_to_selected_conv = false;
        st.request_scroll_to_selected_conv(&grp);
        assert_eq!(st.pending_scroll_selected_conv.as_ref(), Some(&grp));
        st.selected_thread = Some(other.clone());
        st.clear_transient_chat_state();
        assert!(st.pending_scroll_selected_conv.is_none());

        // Selecting a dated conversation requests immediate scroll.
        st.request_scroll_to_selected_conv(&other);
        assert!(st.scroll_to_selected_conv);
        assert!(st.pending_scroll_selected_conv.is_none());
    }
}
