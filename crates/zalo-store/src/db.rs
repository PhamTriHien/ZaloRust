//! Thread-safe SQLite WAL persistence for users, groups, conversations, messages, and metadata.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use aes_gcm::{Aes256Gcm, KeyInit, aead::Aead};
use base64::Engine as _;
use chrono::Utc;
use rand::RngCore;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params, params_from_iter};
use serde::{Deserialize, Serialize};
use zalo_proto::models::{GifItem, StickerDetail};

use crate::error::{Result, StoreError};
use crate::paths::ensure_parent_dir;
use crate::session::{pbkdf2_hmac_sha256, write_atomic};

const CURRENT_SCHEMA_VERSION: &str = "12";
const MAX_E2EE_SIGNED_PREKEYS: i64 = 20;
const MAX_CUSTOM_STICKER_ASSET_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SEARCH_SCAN: i64 = 50_000;
const KV_RECENT_SEARCHES: &str = "recent_searches";
const KV_RECENT_SEARCH_VERSION: &str = "recent_search_version";
const KV_BOARD_VERSIONS: &str = "board_versions";
const KV_GIF_RECENTS: &str = "gif_recents";
const KV_GIF_FAVORITES: &str = "gif_favorites";
const KV_RECENT_STICKERS: &str = "recent_stickers";
const KV_RECENT_STICKERS_TS: &str = "recent_stickers_ts";
const KV_FAVORITE_STICKERS: &str = "favorite_stickers";
const KV_CLOUD_CUSTOM_TAGS: &str = "cloud_custom_tags";
const KV_MEDIA_STORE_TAGS: &str = "media_store_tags_json";
const KV_TODO_COMMENTS_LOCAL: &str = "todo_comments_local";
const KV_SERVER_UNREAD_MARKS: &str = "server_unread_marks_json";
const KV_MUTE_UNTIL_MAP: &str = "mute_until_map_json";
const KV_PINNED_TOPICS_CACHE: &str = "pinned_topics_cache_json";
const MAX_RECENT_SEARCHES: usize = 12;
const KV_SAVED_PATH_PREFIX: &str = "saved_file_path:";
const KV_ZCLOUD_CURSOR_PREFIX: &str = "zcloud_cursor:";
const BACKUP_FORMAT_VERSION: u32 = 1;
const ZBAK_MAGIC: &[u8; 6] = b"ZBAK1\0";
const ZBAK_SALT_LEN: usize = 16;
const ZBAK_NONCE_LEN: usize = 12;
const ZBAK_TAG_LEN: usize = 16;
const ZBAK_PBKDF2_ITERATIONS: u32 = 100_000;
const ZBAK_MIN_LEN: usize = ZBAK_MAGIC.len() + ZBAK_SALT_LEN + ZBAK_NONCE_LEN + ZBAK_TAG_LEN;
const BACKUP_SAFE_KV_KEYS: &[&str] = &[
    "theme",
    "app_settings",
    "window_geometry",
    KV_RECENT_SEARCHES,
    KV_RECENT_SEARCH_VERSION,
    KV_RECENT_STICKERS,
    KV_RECENT_STICKERS_TS,
    "recent_emojis",
    "conversation_labels",
    "conversation_labels_version",
    "archived_chats_version",
    "cloud_unpinned",
    KV_BOARD_VERSIONS,
    KV_GIF_RECENTS,
    KV_GIF_FAVORITES,
    KV_FAVORITE_STICKERS,
    KV_CLOUD_CUSTOM_TAGS,
    KV_MEDIA_STORE_TAGS,
    KV_TODO_COMMENTS_LOCAL,
    KV_PINNED_TOPICS_CACHE,
    "custom_stickers_json",
];

/// Standard Zalo thread types persisted in `conversations` and `messages`.
pub mod thread_type {
    pub const USER: i32 = 0;
    pub const GROUP: i32 = 1;
}

/// Message delivery/read receipt states persisted in `messages.delivery_state`.
pub mod delivery_state {
    pub const FAILED: i32 = -1;
    pub const SENDING: i32 = 0;
    pub const SENT: i32 = 1;
    pub const DELIVERED: i32 = 2;
    pub const SEEN: i32 = 3;
}

const USER_COLUMNS: &str = "uid, display_name, zalo_name, avatar, phone, status, gender, dob, is_friend, last_action_time, updated_at, alias, is_blocked, cover, sdob, is_close_friend, account_type, oa_info_json, biz_pkg_json, is_active_pc, is_active_web, account_status, user_mode, username, bgavatar";
const GROUP_COLUMNS: &str = "group_id, name, avatar, description, creator_id, total_member, admin_ids_json, member_ids_json, members_json, version, updated_at, setting_json, pending_approve_json, invite_link, group_type, created_time";
const CONVERSATION_COLUMN_COUNT: usize = 19;
const CONVERSATION_COLUMNS: &str = "thread_id, thread_type, title, avatar, last_msg_id, last_msg_preview, last_msg_sender, last_msg_ts, unread_count, is_pinned, is_muted, is_cloud, labels_json, updated_at, is_hidden, is_archived, auto_delete_ttl, unread_mentions, last_msg_sender_uid";
const CONVERSATION_COLUMNS_C: &str = "c.thread_id, c.thread_type, c.title, c.avatar, c.last_msg_id, c.last_msg_preview, c.last_msg_sender, c.last_msg_ts, c.unread_count, c.is_pinned, c.is_muted, c.is_cloud, c.labels_json, c.updated_at, c.is_hidden, c.is_archived, c.auto_delete_ttl, c.unread_mentions, c.last_msg_sender_uid";
const MESSAGE_COLUMNS: &str = "id, msg_id, cli_msg_id, thread_id, thread_type, uid_from, sender_name, msg_type, content_text, content_json, quote_json, reactions_json, ts, is_self, is_recalled, is_deleted, delivery_state, raw_cmd, raw_st, raw_at, extra_json, ttl, is_starred";
const MESSAGE_COLUMNS_M: &str = "m.id, m.msg_id, m.cli_msg_id, m.thread_id, m.thread_type, m.uid_from, m.sender_name, m.msg_type, m.content_text, m.content_json, m.quote_json, m.reactions_json, m.ts, m.is_self, m.is_recalled, m.is_deleted, m.delivery_state, m.raw_cmd, m.raw_st, m.raw_at, m.extra_json, m.ttl, m.is_starred";
const STICKER_CACHE_COLUMNS: &str = "sticker_id, cate_id, url, sprite_url, webp_url, total_frames, duration, width, height, updated_at, sticker_type";
const MEDIA_STORE_COLUMNS: &str = "thread_id, thread_type, item_id, media_type, sub_type, url, thumb_url, title, file_size, duration, width, height, ts";
const QUICK_MESSAGE_COLUMNS: &str = "id, keyword, message, msg_type, updated_at, media_json";
const BOARD_ITEM_COLUMNS: &str = "id, thread_id, thread_type, board_type, creator_id, title, params_json, start_time, duration, repeat_mode, is_pinned, updated_at";
const BOARD_ITEM_COLUMNS_B: &str = "b.id, b.thread_id, b.thread_type, b.board_type, b.creator_id, b.title, b.params_json, b.start_time, b.duration, b.repeat_mode, b.is_pinned, b.updated_at";
const SCHEDULED_MESSAGE_COLUMNS: &str = "id, thread_id, thread_type, text, attachment_paths_json, send_at_ms, status, error_text, created_at_ms";
const ZCLOUD_ITEM_COLUMNS: &str = "noise_id, z_key, thread_id, thread_type, msg_type, action, action_type, cli_msg_id, glb_msg_id, src_id, dest_id, media_size, checksum, encrypt_info_json, media_info_json, msg_info_json, ts, cli_ts";

const UPSERT_USER_SQL: &str = "
    INSERT INTO users (
        uid, display_name, zalo_name, avatar, phone, status,
        gender, dob, is_friend, last_action_time, updated_at,
        alias, is_blocked, cover, sdob, is_close_friend,
        account_type, oa_info_json, biz_pkg_json,
        is_active_pc, is_active_web, account_status, user_mode,
        username, bgavatar
    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25)
    ON CONFLICT(uid) DO UPDATE SET
        display_name = excluded.display_name,
        zalo_name = excluded.zalo_name,
        avatar = excluded.avatar,
        phone = CASE
            WHEN excluded.phone != '' THEN excluded.phone
            ELSE users.phone
        END,
        status = CASE
            WHEN excluded.status != '' THEN excluded.status
            ELSE users.status
        END,
        gender = CASE
            WHEN excluded.gender > 0 OR (excluded.gender = 0 AND users.gender < 0) THEN excluded.gender
            ELSE users.gender
        END,
        dob = CASE
            WHEN excluded.dob != 0 THEN excluded.dob
            ELSE users.dob
        END,
        is_friend = excluded.is_friend,
        last_action_time = CASE
            WHEN excluded.last_action_time != 0 THEN excluded.last_action_time
            ELSE users.last_action_time
        END,
        updated_at = excluded.updated_at,
        alias = CASE
            WHEN excluded.alias != '' THEN excluded.alias
            ELSE users.alias
        END,
        is_blocked = MAX(users.is_blocked, excluded.is_blocked),
        cover = CASE
            WHEN excluded.cover != '' THEN excluded.cover
            ELSE users.cover
        END,
        sdob = CASE
            WHEN excluded.sdob != '' THEN excluded.sdob
            ELSE users.sdob
        END,
        is_close_friend = MAX(users.is_close_friend, excluded.is_close_friend),
        account_type = MAX(users.account_type, excluded.account_type),
        oa_info_json = CASE
            WHEN excluded.oa_info_json != '' THEN excluded.oa_info_json
            ELSE users.oa_info_json
        END,
        biz_pkg_json = CASE
            WHEN excluded.biz_pkg_json != '' THEN excluded.biz_pkg_json
            ELSE users.biz_pkg_json
        END,
        is_active_pc = excluded.is_active_pc,
        is_active_web = excluded.is_active_web,
        account_status = CASE
            WHEN excluded.account_status != 0 THEN excluded.account_status
            ELSE users.account_status
        END,
        user_mode = CASE
            WHEN excluded.user_mode != 0 THEN excluded.user_mode
            ELSE users.user_mode
        END,
        username = CASE
            WHEN excluded.username != '' THEN excluded.username
            ELSE users.username
        END,
        bgavatar = CASE
            WHEN excluded.bgavatar != '' THEN excluded.bgavatar
            ELSE users.bgavatar
        END
";

const UPSERT_USER_LOOKUP_PRESERVE_FRIENDSHIP_SQL: &str = "
    INSERT INTO users (
        uid, display_name, zalo_name, avatar, phone, status,
        gender, dob, is_friend, last_action_time, updated_at,
        alias, is_blocked, cover, sdob, is_close_friend,
        account_type, oa_info_json, biz_pkg_json,
        is_active_pc, is_active_web, account_status, user_mode,
        username, bgavatar
    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25)
    ON CONFLICT(uid) DO UPDATE SET
        display_name = CASE
            WHEN excluded.display_name != '' THEN excluded.display_name
            ELSE users.display_name
        END,
        zalo_name = CASE
            WHEN excluded.zalo_name != '' THEN excluded.zalo_name
            ELSE users.zalo_name
        END,
        avatar = CASE
            WHEN excluded.avatar != '' THEN excluded.avatar
            ELSE users.avatar
        END,
        phone = CASE
            WHEN excluded.phone != '' THEN excluded.phone
            ELSE users.phone
        END,
        status = CASE
            WHEN excluded.status != '' THEN excluded.status
            ELSE users.status
        END,
        gender = CASE
            WHEN excluded.gender > 0 OR (excluded.gender = 0 AND users.gender < 0) THEN excluded.gender
            ELSE users.gender
        END,
        dob = CASE
            WHEN excluded.dob != 0 THEN excluded.dob
            ELSE users.dob
        END,
        is_friend = MAX(users.is_friend, excluded.is_friend),
        last_action_time = MAX(users.last_action_time, excluded.last_action_time),
        updated_at = excluded.updated_at,
        alias = CASE
            WHEN excluded.alias != '' THEN excluded.alias
            ELSE users.alias
        END,
        is_blocked = MAX(users.is_blocked, excluded.is_blocked),
        cover = CASE
            WHEN excluded.cover != '' THEN excluded.cover
            ELSE users.cover
        END,
        sdob = CASE
            WHEN excluded.sdob != '' THEN excluded.sdob
            ELSE users.sdob
        END,
        is_close_friend = MAX(users.is_close_friend, excluded.is_close_friend),
        account_type = MAX(users.account_type, excluded.account_type),
        oa_info_json = CASE
            WHEN excluded.oa_info_json != '' THEN excluded.oa_info_json
            ELSE users.oa_info_json
        END,
        biz_pkg_json = CASE
            WHEN excluded.biz_pkg_json != '' THEN excluded.biz_pkg_json
            ELSE users.biz_pkg_json
        END,
        is_active_pc = MAX(users.is_active_pc, excluded.is_active_pc),
        is_active_web = MAX(users.is_active_web, excluded.is_active_web),
        account_status = CASE
            WHEN excluded.account_status != 0 THEN excluded.account_status
            ELSE users.account_status
        END,
        user_mode = CASE
            WHEN excluded.user_mode != 0 THEN excluded.user_mode
            ELSE users.user_mode
        END,
        username = CASE
            WHEN excluded.username != '' THEN excluded.username
            ELSE users.username
        END,
        bgavatar = CASE
            WHEN excluded.bgavatar != '' THEN excluded.bgavatar
            ELSE users.bgavatar
        END
";

const UPSERT_AUTHORITATIVE_USER_SQL: &str = "
    INSERT INTO users (
        uid, display_name, zalo_name, avatar, phone, status,
        gender, dob, is_friend, last_action_time, updated_at,
        alias, is_blocked, cover, sdob, is_close_friend,
        account_type, oa_info_json, biz_pkg_json,
        is_active_pc, is_active_web, account_status, user_mode,
        username, bgavatar
    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25)
    ON CONFLICT(uid) DO UPDATE SET
        display_name = excluded.display_name,
        zalo_name = excluded.zalo_name,
        avatar = excluded.avatar,
        phone = CASE
            WHEN excluded.phone != '' THEN excluded.phone
            ELSE users.phone
        END,
        status = excluded.status,
        gender = excluded.gender,
        dob = excluded.dob,
        is_friend = excluded.is_friend,
        last_action_time = CASE
            WHEN excluded.last_action_time != 0 THEN excluded.last_action_time
            ELSE users.last_action_time
        END,
        updated_at = excluded.updated_at,
        alias = users.alias,
        is_blocked = MAX(users.is_blocked, excluded.is_blocked),
        cover = excluded.cover,
        sdob = excluded.sdob,
        is_close_friend = MAX(users.is_close_friend, excluded.is_close_friend),
        account_type = excluded.account_type,
        oa_info_json = excluded.oa_info_json,
        biz_pkg_json = excluded.biz_pkg_json,
        is_active_pc = excluded.is_active_pc,
        is_active_web = excluded.is_active_web,
        account_status = excluded.account_status,
        user_mode = excluded.user_mode,
        username = CASE
            WHEN excluded.username != '' THEN excluded.username
            ELSE users.username
        END,
        bgavatar = CASE
            WHEN excluded.bgavatar != '' THEN excluded.bgavatar
            ELSE users.bgavatar
        END
";

const UPSERT_GROUP_SQL: &str = "
    INSERT INTO groups (
        group_id, name, avatar, description, creator_id, total_member,
        admin_ids_json, member_ids_json, members_json, version, updated_at,
        setting_json, pending_approve_json, invite_link, group_type, created_time
    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
    ON CONFLICT(group_id) DO UPDATE SET
        name = excluded.name,
        avatar = excluded.avatar,
        description = excluded.description,
        creator_id = excluded.creator_id,
        total_member = excluded.total_member,
        admin_ids_json = excluded.admin_ids_json,
        member_ids_json = excluded.member_ids_json,
        members_json = excluded.members_json,
        version = excluded.version,
        updated_at = excluded.updated_at,
        setting_json = CASE
            WHEN excluded.setting_json != '' THEN excluded.setting_json
            ELSE groups.setting_json
        END,
        pending_approve_json = CASE
            WHEN excluded.pending_approve_json != '' THEN excluded.pending_approve_json
            ELSE groups.pending_approve_json
        END,
        invite_link = CASE
            WHEN excluded.invite_link != '' THEN excluded.invite_link
            ELSE groups.invite_link
        END,
        group_type = CASE
            WHEN excluded.group_type != 0 THEN excluded.group_type
            ELSE groups.group_type
        END,
        created_time = CASE
            WHEN excluded.created_time != 0 THEN excluded.created_time
            ELSE groups.created_time
        END
";

const UPSERT_CONVERSATION_SQL: &str = "
    INSERT INTO conversations (
        thread_id, thread_type, title, avatar,
        last_msg_id, last_msg_preview, last_msg_sender, last_msg_ts,
        unread_count, is_pinned, is_muted, is_cloud, labels_json, updated_at,
        is_hidden, is_archived, auto_delete_ttl, unread_mentions, last_msg_sender_uid
    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
    ON CONFLICT(thread_id, thread_type) DO UPDATE SET
        title = excluded.title,
        avatar = excluded.avatar,
        last_msg_id = excluded.last_msg_id,
        last_msg_preview = excluded.last_msg_preview,
        last_msg_sender = excluded.last_msg_sender,
        last_msg_ts = excluded.last_msg_ts,
        unread_count = excluded.unread_count,
        is_pinned = excluded.is_pinned,
        is_muted = excluded.is_muted,
        is_cloud = excluded.is_cloud,
        labels_json = CASE
            WHEN ?20 != '' AND ?20 != '[]' THEN excluded.labels_json
            ELSE conversations.labels_json
        END,
        updated_at = excluded.updated_at,
        unread_mentions = CASE
            WHEN excluded.unread_mentions > 0 THEN excluded.unread_mentions
            ELSE conversations.unread_mentions
        END,
        last_msg_sender_uid = CASE
            WHEN excluded.last_msg_sender_uid != '' THEN excluded.last_msg_sender_uid
            ELSE conversations.last_msg_sender_uid
        END
";

const BACKUP_UPSERT_CONVERSATION_SQL: &str = "
    INSERT INTO conversations (
        thread_id, thread_type, title, avatar,
        last_msg_id, last_msg_preview, last_msg_sender, last_msg_ts,
        unread_count, is_pinned, is_muted, is_cloud, labels_json, updated_at,
        is_hidden, is_archived, auto_delete_ttl, unread_mentions, last_msg_sender_uid
    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
    ON CONFLICT(thread_id, thread_type) DO UPDATE SET
        title = excluded.title,
        avatar = excluded.avatar,
        last_msg_id = excluded.last_msg_id,
        last_msg_preview = excluded.last_msg_preview,
        last_msg_sender = excluded.last_msg_sender,
        last_msg_ts = excluded.last_msg_ts,
        unread_count = excluded.unread_count,
        is_pinned = excluded.is_pinned,
        is_muted = excluded.is_muted,
        is_cloud = excluded.is_cloud,
        labels_json = CASE
            WHEN ?20 != '' AND ?20 != '[]' THEN excluded.labels_json
            ELSE conversations.labels_json
        END,
        updated_at = excluded.updated_at,
        is_hidden = MAX(conversations.is_hidden, excluded.is_hidden),
        is_archived = MAX(conversations.is_archived, excluded.is_archived),
        auto_delete_ttl = CASE
            WHEN excluded.auto_delete_ttl > 0 THEN excluded.auto_delete_ttl
            ELSE conversations.auto_delete_ttl
        END,
        unread_mentions = CASE
            WHEN excluded.unread_mentions > 0 THEN excluded.unread_mentions
            ELSE conversations.unread_mentions
        END,
        last_msg_sender_uid = CASE
            WHEN excluded.last_msg_sender_uid != '' THEN excluded.last_msg_sender_uid
            ELSE conversations.last_msg_sender_uid
        END
";

const INSERT_CONVERSATION_IF_MISSING_SQL: &str = "
    INSERT OR IGNORE INTO conversations (
        thread_id, thread_type, title, avatar,
        last_msg_id, last_msg_preview, last_msg_sender, last_msg_ts,
        unread_count, is_pinned, is_muted, is_cloud, labels_json, updated_at,
        is_hidden, is_archived, auto_delete_ttl, unread_mentions, last_msg_sender_uid
    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
";

const UPSERT_CONVERSATION_METADATA_SQL: &str = "
    INSERT INTO conversations (
        thread_id, thread_type, title, avatar,
        last_msg_id, last_msg_preview, last_msg_sender, last_msg_ts,
        unread_count, is_pinned, is_muted, is_cloud, labels_json, updated_at,
        is_hidden, is_archived, auto_delete_ttl, unread_mentions, last_msg_sender_uid
    ) VALUES (?1, ?2, ?3, ?4, '', '', '', 0, 0, 0, 0, ?5, '[]', ?6, 0, 0, 0, 0, '')
    ON CONFLICT(thread_id, thread_type) DO UPDATE SET
        title = CASE WHEN excluded.title != '' THEN excluded.title ELSE conversations.title END,
        avatar = CASE WHEN excluded.avatar != '' THEN excluded.avatar ELSE conversations.avatar END,
        is_cloud = MAX(conversations.is_cloud, excluded.is_cloud),
        updated_at = excluded.updated_at
";

const UPSERT_QUICK_MESSAGE_SQL: &str = "
    INSERT INTO quick_messages (id, keyword, message, msg_type, updated_at, media_json)
    VALUES (?1, ?2, ?3, ?4, ?5, ?6)
    ON CONFLICT(id) DO UPDATE SET
        keyword = excluded.keyword,
        message = excluded.message,
        msg_type = excluded.msg_type,
        updated_at = excluded.updated_at,
        media_json = excluded.media_json
";

const UPSERT_BOARD_ITEM_SQL: &str = "
    INSERT INTO board_items_cache (
        id, thread_id, thread_type, board_type, creator_id,
        title, params_json, start_time, duration, repeat_mode,
        is_pinned, updated_at
    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
    ON CONFLICT(thread_id, thread_type, id) DO UPDATE SET
        board_type = excluded.board_type,
        creator_id = excluded.creator_id,
        title = excluded.title,
        params_json = excluded.params_json,
        start_time = excluded.start_time,
        duration = excluded.duration,
        repeat_mode = excluded.repeat_mode,
        is_pinned = excluded.is_pinned,
        updated_at = excluded.updated_at
";

const MESSAGE_EXISTING_META_LOOKUP_SQL: &str =
    "SELECT extra_json, reactions_json, msg_type FROM messages WHERE thread_id = ?1 AND thread_type = ?2 AND cli_msg_id = ?3 LIMIT 1";

const UPSERT_MESSAGE_SQL: &str = "
    INSERT INTO messages (
        msg_id, cli_msg_id, thread_id, thread_type, uid_from, sender_name,
        msg_type, content_text, content_json, quote_json, reactions_json,
        ts, is_self, is_recalled, is_deleted, delivery_state,
        raw_cmd, raw_st, raw_at, extra_json, ttl, is_starred, cloud_tag
    ) VALUES (
        ?1, ?2, ?3, ?4, ?5, ?6,
        ?7, ?8, ?9, ?10, ?11,
        ?12, ?13, ?14, ?15, ?16,
        ?17, ?18, ?19, ?20, ?21, ?22, ?23
    )
    ON CONFLICT(thread_id, thread_type, cli_msg_id) DO UPDATE SET
        msg_id = CASE WHEN excluded.msg_id != '' AND excluded.msg_id != '0' THEN excluded.msg_id ELSE messages.msg_id END,
        uid_from = CASE WHEN excluded.uid_from != '' THEN excluded.uid_from ELSE messages.uid_from END,
        sender_name = CASE WHEN excluded.sender_name != '' THEN excluded.sender_name ELSE messages.sender_name END,
        msg_type = CASE
            WHEN excluded.msg_type != '' AND excluded.msg_type NOT IN ('chat.e2ee', 'group.e2ee') THEN excluded.msg_type
            WHEN messages.msg_type = '' THEN excluded.msg_type
            ELSE messages.msg_type
        END,
        ts = CASE WHEN excluded.ts > 0 THEN excluded.ts ELSE messages.ts END,
        delivery_state = CASE
            WHEN excluded.delivery_state = -1 AND messages.delivery_state <= 0 THEN -1
            ELSE MAX(messages.delivery_state, excluded.delivery_state)
        END,
        content_text = CASE
            WHEN excluded.msg_type IN ('chat.e2ee', 'group.e2ee')
                 AND messages.msg_type != ''
                 AND messages.msg_type NOT IN ('chat.e2ee', 'group.e2ee')
            THEN messages.content_text
            ELSE excluded.content_text
        END,
        content_json = CASE
            WHEN excluded.msg_type IN ('chat.e2ee', 'group.e2ee')
                 AND messages.msg_type != ''
                 AND messages.msg_type NOT IN ('chat.e2ee', 'group.e2ee')
            THEN messages.content_json
            ELSE excluded.content_json
        END,
        quote_json = COALESCE(excluded.quote_json, messages.quote_json),
        reactions_json = CASE
            WHEN excluded.reactions_json != '[]' AND excluded.reactions_json != ''
            THEN excluded.reactions_json
            ELSE messages.reactions_json
        END,
        is_self = MAX(messages.is_self, excluded.is_self),
        is_recalled = MAX(messages.is_recalled, excluded.is_recalled),
        is_deleted = MAX(messages.is_deleted, excluded.is_deleted),
        raw_cmd = CASE
            WHEN excluded.raw_cmd = 122 AND COALESCE(messages.raw_cmd, 0) NOT IN (0, 122)
            THEN messages.raw_cmd
            ELSE excluded.raw_cmd
        END,
        raw_st = excluded.raw_st,
        raw_at = excluded.raw_at,
        extra_json = CASE
            WHEN excluded.extra_json != '' THEN excluded.extra_json
            ELSE messages.extra_json
        END,
        ttl = CASE
            WHEN excluded.ttl > 0 THEN excluded.ttl
            ELSE messages.ttl
        END,
        is_starred = MAX(messages.is_starred, excluded.is_starred),
        cloud_tag = CASE
            WHEN messages.cloud_tag != '' THEN messages.cloud_tag
            ELSE excluded.cloud_tag
        END
";

const UPSERT_E2EE_IDENTITY_SQL: &str = "
    INSERT INTO e2ee_identity (key_id, pub_key_b64, priv_key_b64, reg_id, ts, version)
    VALUES (?1, ?2, ?3, ?4, ?5, ?6)
    ON CONFLICT(key_id) DO UPDATE SET
        pub_key_b64 = excluded.pub_key_b64,
        priv_key_b64 = excluded.priv_key_b64,
        reg_id = excluded.reg_id,
        ts = excluded.ts,
        version = excluded.version
";

const UPSERT_E2EE_SIGNED_PREKEY_SQL: &str = "
    INSERT INTO e2ee_signed_prekey (
        key_id, pub_key_b64, priv_key_b64, signature_b64, reg_id, ts, version
    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
    ON CONFLICT(key_id) DO UPDATE SET
        pub_key_b64 = excluded.pub_key_b64,
        priv_key_b64 = excluded.priv_key_b64,
        signature_b64 = excluded.signature_b64,
        reg_id = excluded.reg_id,
        ts = excluded.ts,
        version = excluded.version
";

const PRUNE_E2EE_SIGNED_PREKEY_SQL: &str = "
    DELETE FROM e2ee_signed_prekey
    WHERE key_id NOT IN (
        SELECT key_id FROM e2ee_signed_prekey
        ORDER BY ts DESC, key_id DESC LIMIT ?1
    )
";

const UPSERT_E2EE_PREKEY_SQL: &str = "
    INSERT INTO e2ee_prekey (key_id, pub_key_b64, priv_key_b64, reg_id, ts, version)
    VALUES (?1, ?2, ?3, ?4, ?5, ?6)
    ON CONFLICT(key_id) DO UPDATE SET
        pub_key_b64 = excluded.pub_key_b64,
        priv_key_b64 = excluded.priv_key_b64,
        reg_id = excluded.reg_id,
        ts = excluded.ts,
        version = excluded.version
";

const UPSERT_E2EE_SESSION_SQL: &str = "
    INSERT INTO e2ee_session (identifier, record_json, ts)
    VALUES (?1, ?2, ?3)
    ON CONFLICT(identifier) DO UPDATE SET
        record_json = excluded.record_json,
        ts = excluded.ts
";

const UPSERT_E2EE_METADATA_SQL: &str = "
    INSERT INTO e2ee_metadata (
        uid, devices_json, status, rqd_reinit_all, waiting_ack, e2d_err, disable_ts
    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
    ON CONFLICT(uid) DO UPDATE SET
        devices_json = excluded.devices_json,
        status = excluded.status,
        rqd_reinit_all = excluded.rqd_reinit_all,
        waiting_ack = excluded.waiting_ack,
        e2d_err = excluded.e2d_err,
        disable_ts = excluded.disable_ts
";

const UPSERT_E2EE_DECIPHERED_SQL: &str = "
    INSERT INTO e2ee_deciphered (msg_key, content, ts)
    VALUES (?1, ?2, ?3)
    ON CONFLICT(msg_key) DO UPDATE SET
        content = excluded.content,
        ts = excluded.ts
";

const UPSERT_E2EE_GROUP_METADATA_SQL: &str = "
    INSERT INTO e2ee_group_metadata (group_id, status, sender_key_ready, updated_at)
    VALUES (?1, ?2, ?3, ?4)
    ON CONFLICT(group_id) DO UPDATE SET
        status = excluded.status,
        sender_key_ready = excluded.sender_key_ready,
        updated_at = excluded.updated_at
";

const UPSERT_E2EE_SENDER_KEY_SQL: &str = "
    INSERT INTO e2ee_sender_key (
        sender_key_name, group_id, sender_uid, record_json, updated_at
    ) VALUES (?1, ?2, ?3, ?4, ?5)
    ON CONFLICT(sender_key_name) DO UPDATE SET
        group_id = excluded.group_id,
        sender_uid = excluded.sender_uid,
        record_json = excluded.record_json,
        updated_at = excluded.updated_at
";

const UPSERT_ZCLOUD_ITEM_SQL: &str = "
    INSERT INTO zcloud_items (
        noise_id, z_key, thread_id, thread_type, msg_type, action, action_type,
        cli_msg_id, glb_msg_id, src_id, dest_id, media_size, checksum,
        encrypt_info_json, media_info_json, msg_info_json, ts, cli_ts
    ) VALUES (
        ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18
    )
    ON CONFLICT(noise_id) DO UPDATE SET
        z_key = excluded.z_key,
        thread_id = excluded.thread_id,
        thread_type = excluded.thread_type,
        msg_type = excluded.msg_type,
        action = excluded.action,
        action_type = excluded.action_type,
        cli_msg_id = excluded.cli_msg_id,
        glb_msg_id = excluded.glb_msg_id,
        src_id = excluded.src_id,
        dest_id = excluded.dest_id,
        media_size = excluded.media_size,
        checksum = excluded.checksum,
        encrypt_info_json = excluded.encrypt_info_json,
        media_info_json = excluded.media_info_json,
        msg_info_json = excluded.msg_info_json,
        ts = excluded.ts,
        cli_ts = excluded.cli_ts
";

/// Cached Zalo user/friend profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DbUser {
    pub uid: String,
    pub display_name: String,
    pub zalo_name: String,
    pub avatar: String,
    pub phone: String,
    pub status: String,
    pub gender: i32,
    pub dob: i64,
    pub is_friend: bool,
    pub last_action_time: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub alias: String,
    #[serde(default)]
    pub is_blocked: bool,
    #[serde(default)]
    pub cover: String,
    #[serde(default)]
    pub sdob: String,
    #[serde(default)]
    pub is_close_friend: bool,
    #[serde(default)]
    pub account_type: i32,
    #[serde(default)]
    pub oa_info_json: String,
    #[serde(default)]
    pub biz_pkg_json: String,
    #[serde(default)]
    pub is_active_pc: bool,
    #[serde(default)]
    pub is_active_web: bool,
    #[serde(default)]
    pub account_status: i32,
    #[serde(default)]
    pub user_mode: i32,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub bgavatar: String,
}

/// Group member profile serialized inside `groups.members_json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DbGroupMember {
    pub uid: String,
    pub display_name: String,
    #[serde(default)]
    pub avatar: String,
    #[serde(default)]
    pub is_admin: bool,
}

/// Cached Zalo group metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DbGroup {
    pub group_id: String,
    pub name: String,
    pub avatar: String,
    pub description: String,
    pub creator_id: String,
    pub total_member: i32,
    pub admin_ids: Vec<String>,
    pub member_ids: Vec<String>,
    pub members: Vec<DbGroupMember>,
    pub version: String,
    pub updated_at: i64,
    #[serde(default)]
    pub setting_json: String,
    #[serde(default)]
    pub pending_approve_json: String,
    #[serde(default)]
    pub invite_link: String,
    #[serde(default)]
    pub group_type: i32,
    #[serde(default)]
    pub created_time: i64,
}

fn default_labels_json() -> String {
    "[]".to_string()
}

/// Conversation summary row displayed in the left sidebar list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbConversation {
    pub thread_id: String,
    pub thread_type: i32,
    pub title: String,
    pub avatar: String,
    pub last_msg_id: String,
    pub last_msg_preview: String,
    pub last_msg_sender: String,
    pub last_msg_ts: i64,
    pub unread_count: i32,
    pub is_pinned: bool,
    pub is_muted: bool,
    pub is_cloud: bool,
    #[serde(default = "default_labels_json")]
    pub labels_json: String,
    pub updated_at: i64,
    #[serde(default)]
    pub is_hidden: bool,
    #[serde(default)]
    pub is_archived: bool,
    #[serde(default)]
    pub auto_delete_ttl: i64,
    #[serde(default)]
    pub unread_mentions: i64,
    #[serde(default)]
    pub last_msg_sender_uid: String,
}

impl Default for DbConversation {
    fn default() -> Self {
        Self {
            thread_id: String::new(),
            thread_type: thread_type::USER,
            title: String::new(),
            avatar: String::new(),
            last_msg_id: String::new(),
            last_msg_preview: String::new(),
            last_msg_sender: String::new(),
            last_msg_ts: 0,
            unread_count: 0,
            is_pinned: false,
            is_muted: false,
            is_cloud: false,
            labels_json: default_labels_json(),
            updated_at: 0,
            is_hidden: false,
            is_archived: false,
            auto_delete_ttl: 0,
            unread_mentions: 0,
            last_msg_sender_uid: String::new(),
        }
    }
}

const fn default_reaction_count() -> i32 {
    1
}

/// Individual user reaction entry stored inside `messages.reactions_json`.
///
/// Re-applying the same `(uid, icon)` updates `r_type`, `count`, and `ts` idempotently;
/// passing `count <= 0` or `r_type < 0` removes the matching reaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DbReaction {
    pub uid: String,
    pub icon: String,
    #[serde(default)]
    pub r_type: i32,
    #[serde(default = "default_reaction_count")]
    pub count: i32,
    #[serde(default)]
    pub ts: i64,
}

/// Quoted/replied message metadata stored in `messages.quote_json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DbQuote {
    pub msg_id: String,
    pub cli_msg_id: String,
    pub uid_from: String,
    pub sender_name: String,
    pub msg_type: String,
    pub content_text: String,
    #[serde(default)]
    pub ts: i64,
    #[serde(default)]
    pub attach_json: Option<String>,
}

/// Persisted chat message row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbMessage {
    pub id: i64,
    pub msg_id: String,
    pub cli_msg_id: String,
    pub thread_id: String,
    pub thread_type: i32,
    pub uid_from: String,
    pub sender_name: String,
    pub msg_type: String,
    pub content_text: String,
    pub content_json: String,
    pub quote: Option<DbQuote>,
    pub reactions: Vec<DbReaction>,
    pub ts: i64,
    pub is_self: bool,
    pub is_recalled: bool,
    pub is_deleted: bool,
    pub delivery_state: i32,
    pub raw_cmd: i32,
    pub raw_st: i32,
    pub raw_at: i64,
    #[serde(default)]
    pub extra_json: String,
    #[serde(default)]
    pub ttl: i64,
    #[serde(default)]
    pub is_starred: bool,
}

impl Default for DbMessage {
    fn default() -> Self {
        Self {
            id: 0,
            msg_id: String::new(),
            cli_msg_id: String::new(),
            thread_id: String::new(),
            thread_type: thread_type::USER,
            uid_from: String::new(),
            sender_name: String::new(),
            msg_type: "webchat".to_string(),
            content_text: String::new(),
            content_json: "{}".to_string(),
            quote: None,
            reactions: Vec::new(),
            ts: 0,
            is_self: false,
            is_recalled: false,
            is_deleted: false,
            delivery_state: delivery_state::SENT,
            raw_cmd: 0,
            raw_st: 0,
            raw_at: 0,
            extra_json: String::new(),
            ttl: 0,
            is_starred: false,
        }
    }
}

const fn default_sticker_type() -> i32 {
    1
}

/// Cached Zalo sticker metadata stored in `sticker_cache`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbStickerCache {
    pub sticker_id: i64,
    pub cate_id: i64,
    pub url: String,
    pub sprite_url: String,
    pub webp_url: String,
    pub total_frames: i32,
    pub duration: i32,
    pub width: i32,
    pub height: i32,
    pub updated_at: i64,
    #[serde(default = "default_sticker_type")]
    pub sticker_type: i32,
}

impl Default for DbStickerCache {
    fn default() -> Self {
        Self {
            sticker_id: 0,
            cate_id: 0,
            url: String::new(),
            sprite_url: String::new(),
            webp_url: String::new(),
            total_frames: 0,
            duration: 0,
            width: 0,
            height: 0,
            updated_at: 0,
            sticker_type: default_sticker_type(),
        }
    }
}

/// Cached thread media/file/link entry stored in `media_store_cache`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DbMediaStoreItem {
    pub thread_id: String,
    pub thread_type: i32,
    pub item_id: String,
    pub media_type: String,
    pub sub_type: i32,
    pub url: String,
    pub thumb_url: String,
    pub title: String,
    pub file_size: i64,
    pub duration: i64,
    pub width: i32,
    pub height: i32,
    pub ts: i64,
}

/// Cached quick reply shortcut entry stored in `quick_messages`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DbQuickMessage {
    pub id: i64,
    pub keyword: String,
    pub message: String,
    pub msg_type: i32,
    pub updated_at: i64,
    #[serde(default)]
    pub media_json: String,
}

fn default_board_params_json() -> String {
    "{}".to_string()
}

const fn default_board_duration() -> i64 {
    -1
}

/// Cached conversation board topic, note, or reminder stored in `board_items_cache`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbBoardItem {
    pub id: String,
    pub thread_id: String,
    pub thread_type: i32,
    pub board_type: i32,
    pub creator_id: String,
    pub title: String,
    #[serde(default = "default_board_params_json")]
    pub params_json: String,
    pub start_time: i64,
    #[serde(default = "default_board_duration")]
    pub duration: i64,
    pub repeat_mode: i32,
    pub is_pinned: bool,
    pub updated_at: i64,
}

impl Default for DbBoardItem {
    fn default() -> Self {
        Self {
            id: String::new(),
            thread_id: String::new(),
            thread_type: thread_type::USER,
            board_type: 0,
            creator_id: String::new(),
            title: String::new(),
            params_json: default_board_params_json(),
            start_time: 0,
            duration: default_board_duration(),
            repeat_mode: 0,
            is_pinned: false,
            updated_at: 0,
        }
    }
}

/// Locally cached comment on a personal To-Do item (`kv_meta["todo_comments_local"]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DbTodoComment {
    pub id: String,
    pub todo_id: String,
    pub author_uid: String,
    pub author_name: String,
    pub text: String,
    pub ts: i64,
}

/// Scheduled outgoing message queued in `scheduled_messages`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct DbScheduledMessage {
    pub id: i64,
    pub thread_id: String,
    pub thread_type: i32,
    pub text: String,
    #[serde(default)]
    pub attachment_paths: Vec<String>,
    pub send_at_ms: i64,
    pub status: String,
    #[serde(default)]
    pub error_text: String,
    pub created_at_ms: i64,
}

/// Persisted `E2EE` identity keypair record (`e2ee_identity`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbE2eeIdentity {
    pub key_id: String,
    pub pub_key_b64: String,
    pub priv_key_b64: String,
    pub reg_id: u32,
    pub ts: i64,
    pub version: i32,
}

/// Persisted `E2EE` signed prekey or one-time prekey record (`e2ee_signed_prekey` / `e2ee_prekey`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbE2eeKeyRecord {
    pub key_id: u32,
    pub pub_key_b64: String,
    pub priv_key_b64: String,
    pub signature_b64: String,
    pub reg_id: u32,
    pub ts: i64,
    pub version: i32,
}

/// Per-user `E2EE` capability and device metadata (`e2ee_metadata`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbE2eeMetadata {
    pub uid: String,
    pub devices_json: String,
    pub status: i32,
    pub rqd_reinit_all: bool,
    pub waiting_ack: bool,
    pub e2d_err: String,
    pub disable_ts: i64,
}

/// Per-group `E2EE` capability and Sender Key readiness state (`e2ee_group_metadata`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredE2eeGroupMetadata {
    pub group_id: String,
    pub status: i32,
    #[serde(default)]
    pub sender_key_ready: bool,
    #[serde(default)]
    pub updated_at: i64,
}

/// Persisted Signal `SenderKey` record for a group member (`e2ee_sender_key`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredE2eeSenderKey {
    pub sender_key_name: String,
    pub group_id: String,
    pub sender_uid: String,
    pub record_json: String,
    #[serde(default)]
    pub updated_at: i64,
}

/// Persisted `ZCloud` item metadata (`zcloud_items`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbZCloudItem {
    pub noise_id: String,
    pub z_key: String,
    pub thread_id: String,
    pub thread_type: i32,
    pub msg_type: String,
    pub action: i32,
    pub action_type: i32,
    pub cli_msg_id: String,
    pub glb_msg_id: String,
    pub src_id: String,
    pub dest_id: String,
    pub media_size: i64,
    pub checksum: String,
    pub encrypt_info_json: String,
    pub media_info_json: String,
    pub msg_info_json: String,
    pub ts: i64,
    pub cli_ts: i64,
}

/// Filter parameters for full-text and metadata message search.
#[derive(Debug, Clone, Copy, Default)]
pub struct MessageSearchFilter<'a> {
    pub query: &'a str,
    pub sender_uid: Option<&'a str>,
    pub from_ts: Option<i64>,
    pub to_ts: Option<i64>,
    pub media_category: Option<&'a str>,
    pub exclude_hidden: bool,
    pub limit: usize,
}

/// Summary counts returned after restoring an encrypted `.zbak` backup into [`ZaloDb`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BackupImportStats {
    pub imported_conversations: usize,
    pub imported_messages: usize,
}

/// Returns `true` when `bytes` begins with the `.zbak` encrypted backup header (`b"ZBAK1\0"`).
pub fn is_encrypted_backup_bytes(bytes: &[u8]) -> bool {
    bytes.starts_with(ZBAK_MAGIC)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupDraft {
    thread_id: String,
    thread_type: i32,
    text: String,
    updated_at: i64,
    #[serde(default)]
    meta_json: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupMessage {
    #[serde(flatten)]
    message: DbMessage,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    cloud_tag: String,
}

const fn default_backup_version() -> u32 {
    BACKUP_FORMAT_VERSION
}

#[derive(Debug, Serialize, Deserialize)]
struct ThreadMessagesExport {
    version: u32,
    exported_at: i64,
    thread_id: String,
    thread_type: i32,
    conversation: Option<DbConversation>,
    message_count: usize,
    messages: Vec<BackupMessage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupE2eeSession {
    identifier: String,
    record_json: String,
    #[serde(default)]
    ts: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BackupE2eeDeciphered {
    msg_key: String,
    content: String,
    #[serde(default)]
    ts: i64,
}

#[derive(Debug, Serialize, Deserialize)]
struct FullBackupPayload {
    #[serde(default = "default_backup_version")]
    version: u32,
    #[serde(default)]
    schema_version: String,
    #[serde(default)]
    exported_at: i64,
    #[serde(default)]
    pub owner_uid: String,
    #[serde(default)]
    users: Vec<DbUser>,
    #[serde(default)]
    groups: Vec<DbGroup>,
    #[serde(default)]
    conversations: Vec<DbConversation>,
    #[serde(default)]
    messages: Vec<BackupMessage>,
    #[serde(default)]
    drafts: Vec<BackupDraft>,
    #[serde(default)]
    board_items_cache: Vec<DbBoardItem>,
    #[serde(default)]
    quick_messages: Vec<DbQuickMessage>,
    #[serde(default)]
    scheduled_messages: Vec<DbScheduledMessage>,
    #[serde(default)]
    voice_transcripts: Vec<(String, String, i64)>,
    #[serde(default)]
    message_translations: Vec<(String, String, String, i64)>,
    #[serde(default)]
    e2ee_identity: Vec<DbE2eeIdentity>,
    #[serde(default)]
    e2ee_signed_prekey: Vec<DbE2eeKeyRecord>,
    #[serde(default)]
    e2ee_prekey: Vec<DbE2eeKeyRecord>,
    #[serde(default)]
    e2ee_session: Vec<BackupE2eeSession>,
    #[serde(default)]
    e2ee_metadata: Vec<DbE2eeMetadata>,
    #[serde(default)]
    e2ee_deciphered: Vec<BackupE2eeDeciphered>,
    #[serde(default)]
    e2ee_group_metadata: Vec<StoredE2eeGroupMetadata>,
    #[serde(default)]
    e2ee_sender_keys: Vec<StoredE2eeSenderKey>,
    #[serde(default)]
    zcloud_items: Vec<DbZCloudItem>,
    #[serde(default)]
    kv_meta: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    custom_sticker_assets: BTreeMap<String, String>,
}

/// Thread-safe SQLite WAL database handle (`Clone` shares the underlying connection).
#[derive(Clone, Debug)]
pub struct ZaloDb {
    conn: Arc<Mutex<Connection>>,
}

impl ZaloDb {
    /// Opens or creates a SQLite database at `path` in WAL mode and initializes the schema.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        ensure_parent_dir(path)?;
        let conn = Connection::open(path)?;
        Self::configure_and_init(conn)
    }

    /// Opens an isolated in-memory SQLite database for tests.
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::configure_and_init(conn)
    }

    fn configure_and_init(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;
            PRAGMA busy_timeout = 5000;
            PRAGMA cache_size = -2048;
            PRAGMA wal_autocheckpoint = 250;
            ",
        )?;
        init_schema(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Passively checkpoints the WAL and asks SQLite to release unused cached pages.
    pub fn trim_memory(&self) {
        if let Ok(conn) = self.lock() {
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE); PRAGMA shrink_memory;");
        }
    }

    /// Repairs legacy message previews and removes hidden synthetic group events idempotently.
    pub fn repair_legacy_previews_and_hidden_group_events(&self) -> Result<()> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        repair_legacy_previews_and_hidden_group_events_tx(&tx)?;
        tx.commit()?;
        Ok(())
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|err| StoreError::LockPoisoned(err.to_string()))
    }

    /// Inserts or updates a batch of users inside a single transaction.
    pub fn upsert_users(&self, users: &[DbUser]) -> Result<()> {
        if users.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        upsert_users_tx(&tx, users)?;
        tx.commit()?;
        Ok(())
    }

    /// Inserts or updates a user from a URI/phone lookup without clobbering existing
    /// friendship (`is_friend = MAX(...)`) or non-empty `phone` / `cover` / `sdob` / OA fields.
    pub fn upsert_user_lookup_preserve_friendship(&self, user: &DbUser) -> Result<()> {
        if user.uid.trim().is_empty() {
            return Ok(());
        }
        let conn = self.lock()?;
        let mut stmt = conn.prepare(UPSERT_USER_LOOKUP_PRESERVE_FRIENDSHIP_SQL)?;
        execute_user_upsert(&mut stmt, user)?;
        Ok(())
    }

    /// Inserts or updates a batch of users while preserving existing friendship (`is_friend = MAX(...)`)
    /// and non-empty/non-zero profile metadata inside a single transaction.
    pub fn upsert_users_preserve_friendship(&self, users: &[DbUser]) -> Result<()> {
        if users.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(UPSERT_USER_LOOKUP_PRESERVE_FRIENDSHIP_SQL)?;
            for user in users {
                if user.uid.trim().is_empty() {
                    continue;
                }
                execute_user_upsert(&mut stmt, user)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Authoritatively updates a user profile so cleared status, gender flips, and reset mode/status
    /// overwrite stale cached values while preserving local `alias`, `is_close_friend`, and `is_blocked`.
    pub fn upsert_authoritative_profile(&self, user: &DbUser) -> Result<()> {
        if user.uid.trim().is_empty() {
            return Ok(());
        }
        let conn = self.lock()?;
        let mut stmt = conn.prepare(UPSERT_AUTHORITATIVE_USER_SQL)?;
        execute_user_upsert(&mut stmt, user)?;
        Ok(())
    }

    /// Fetches a single user profile by `uid`.
    pub fn get_user(&self, uid: &str) -> Result<Option<DbUser>> {
        let conn = self.lock()?;
        let sql = format!("SELECT {USER_COLUMNS} FROM users WHERE uid = ?1");
        let user = conn
            .query_row(&sql, [uid], map_user_row)
            .optional()?;
        Ok(user)
    }

    /// Lists all friends (`is_friend = 1`), ordered case-insensitively by display name.
    pub fn list_friends(&self) -> Result<Vec<DbUser>> {
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {USER_COLUMNS} FROM users WHERE is_friend = 1 ORDER BY display_name COLLATE NOCASE ASC, uid ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], map_user_row)?;
        collect_rows(rows)
    }

    /// Lists all cached users (both friends and non-friends).
    pub fn list_all_users(&self) -> Result<Vec<DbUser>> {
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {USER_COLUMNS} FROM users ORDER BY is_friend DESC, display_name COLLATE NOCASE ASC, uid ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], map_user_row)?;
        collect_rows(rows)
    }

    /// Updates the `is_friend` flag and `updated_at` timestamp for a user.
    pub fn set_user_friend(&self, uid: &str, is_friend: bool) -> Result<bool> {
        let conn = self.lock()?;
        let changed = conn.execute(
            "UPDATE users SET is_friend = ?2, updated_at = ?3 WHERE uid = ?1",
            params![uid, i32::from(is_friend), now_millis()],
        )?;
        Ok(changed > 0)
    }

    /// Reconciles `is_friend` flags against `active_friend_ids`, returning how many removed friends were reset to `0`.
    pub fn sync_friend_flags(&self, active_friend_ids: &[String]) -> Result<usize> {
        let active: HashSet<&str> = active_friend_ids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .collect();
        let ts = now_millis();
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;

        let mut to_demote = Vec::new();
        let mut to_promote = Vec::new();
        {
            let mut stmt = tx.prepare("SELECT uid, is_friend FROM users")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let uid: String = row.get(0)?;
                let is_friend = row.get::<_, i32>(1)? != 0;
                let is_active = active.contains(uid.as_str());
                if is_friend && !is_active {
                    to_demote.push(uid);
                } else if !is_friend && is_active {
                    to_promote.push(uid);
                }
            }
        }

        let mut demoted = 0usize;
        if !to_demote.is_empty() {
            let mut stmt =
                tx.prepare("UPDATE users SET is_friend = 0, updated_at = ?2 WHERE uid = ?1")?;
            for uid in &to_demote {
                demoted += stmt.execute(params![uid, ts])?;
            }
        }
        if !to_promote.is_empty() {
            let mut stmt =
                tx.prepare("UPDATE users SET is_friend = 1, updated_at = ?2 WHERE uid = ?1")?;
            for uid in &to_promote {
                stmt.execute(params![uid, ts])?;
            }
        }

        tx.commit()?;
        Ok(demoted)
    }

    /// Updates the local alias for `uid`, inserting a placeholder user row if uncached.
    pub fn set_user_alias(&self, uid: &str, alias: &str) -> Result<bool> {
        let clean_uid = uid.trim();
        if clean_uid.is_empty() {
            return Ok(false);
        }
        let conn = self.lock()?;
        let changed = conn.execute(
            "INSERT INTO users (uid, display_name, zalo_name, avatar, updated_at, alias) \
             VALUES (?1, '', '', '', ?3, ?2) \
             ON CONFLICT(uid) DO UPDATE SET \
                 alias = excluded.alias, \
                 updated_at = excluded.updated_at",
            params![clean_uid, alias, now_millis()],
        )?;
        Ok(changed > 0)
    }

    /// Authoritatively replaces cached user aliases from `(user_id, alias)` pairs,
    /// inserting placeholder user rows for non-friends/uncached UIDs when `alias` is non-empty.
    pub fn bulk_sync_aliases(&self, aliases: &[(String, String)]) -> Result<()> {
        let ts = now_millis();
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        tx.execute("UPDATE users SET alias = '' WHERE alias != ''", [])?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO users (uid, display_name, zalo_name, avatar, alias, updated_at) \
                 VALUES (?1, '', '', '', ?2, ?3) \
                 ON CONFLICT(uid) DO UPDATE SET \
                     alias = excluded.alias, \
                     updated_at = excluded.updated_at",
            )?;
            for (user_id, alias) in aliases {
                let uid = user_id.trim();
                if uid.is_empty() || alias.is_empty() {
                    continue;
                }
                stmt.execute(params![uid, alias, ts])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Updates `is_blocked` for `user_id`, inserting a placeholder user row if uncached.
    pub fn set_user_blocked(&self, user_id: &str, blocked: bool) -> Result<bool> {
        let uid = user_id.trim();
        if uid.is_empty() {
            return Ok(false);
        }
        let conn = self.lock()?;
        let changed = conn.execute(
            "INSERT INTO users (uid, display_name, zalo_name, avatar, is_blocked, updated_at) \
             VALUES (?1, '', '', '', ?2, ?3) \
             ON CONFLICT(uid) DO UPDATE SET \
                 is_blocked = excluded.is_blocked, \
                 updated_at = excluded.updated_at",
            params![uid, i32::from(blocked), now_millis()],
        )?;
        Ok(changed > 0)
    }

    /// Authoritatively syncs `is_blocked` flags against `blocked_uids`, creating uncached user rows when needed.
    pub fn sync_blocked_users(&self, blocked_uids: &[String]) -> Result<()> {
        let active: HashSet<&str> = blocked_uids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .collect();
        let ts = now_millis();
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;

        let mut to_unblock = Vec::new();
        {
            let mut stmt = tx.prepare("SELECT uid FROM users WHERE is_blocked != 0")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let uid: String = row.get(0)?;
                if !active.contains(uid.as_str()) {
                    to_unblock.push(uid);
                }
            }
        }
        if !to_unblock.is_empty() {
            let mut stmt =
                tx.prepare("UPDATE users SET is_blocked = 0, updated_at = ?2 WHERE uid = ?1")?;
            for uid in &to_unblock {
                stmt.execute(params![uid, ts])?;
            }
        }

        if !active.is_empty() {
            let mut stmt = tx.prepare(
                "INSERT INTO users (uid, display_name, zalo_name, avatar, updated_at, is_blocked) \
                 VALUES (?1, '', '', '', ?2, 1) \
                 ON CONFLICT(uid) DO UPDATE SET \
                     is_blocked = 1, \
                     updated_at = excluded.updated_at",
            )?;
            for uid in active {
                stmt.execute(params![uid, ts])?;
            }
        }

        tx.commit()?;
        Ok(())
    }

    /// Lists all blocked users (`is_blocked = 1`).
    pub fn list_blocked_users(&self) -> Result<Vec<DbUser>> {
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {USER_COLUMNS} FROM users WHERE is_blocked = 1 ORDER BY display_name COLLATE NOCASE ASC, uid ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], map_user_row)?;
        collect_rows(rows)
    }

    /// Updates the `is_close_friend` flag and `updated_at` timestamp for `uid`.
    pub fn set_user_close_friend(&self, uid: &str, close: bool) -> Result<bool> {
        let trimmed = uid.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        let conn = self.lock()?;
        let changed = conn.execute(
            "UPDATE users SET is_close_friend = ?2, updated_at = ?3 WHERE uid = ?1",
            params![trimmed, i32::from(close), now_millis()],
        )?;
        Ok(changed > 0)
    }

    /// Authoritatively syncs `is_close_friend` flags against `close_uids`.
    pub fn bulk_sync_close_friends(&self, close_uids: &[String]) -> Result<()> {
        let active: HashSet<&str> = close_uids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .collect();
        let ts = now_millis();
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;

        let mut to_clear = Vec::new();
        let mut already_close = HashSet::new();
        {
            let mut stmt = tx.prepare("SELECT uid FROM users WHERE is_close_friend != 0")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let uid: String = row.get(0)?;
                if active.contains(uid.as_str()) {
                    already_close.insert(uid);
                } else {
                    to_clear.push(uid);
                }
            }
        }
        if !to_clear.is_empty() {
            let mut stmt = tx.prepare(
                "UPDATE users SET is_close_friend = 0, updated_at = ?2 WHERE uid = ?1",
            )?;
            for uid in &to_clear {
                stmt.execute(params![uid, ts])?;
            }
        }

        let to_mark: Vec<&str> = active
            .into_iter()
            .filter(|uid| !already_close.contains(*uid))
            .collect();
        if !to_mark.is_empty() {
            let mut stmt = tx.prepare(
                "INSERT INTO users (uid, display_name, zalo_name, avatar, updated_at, is_close_friend) \
                 VALUES (?1, '', '', '', ?2, 1) \
                 ON CONFLICT(uid) DO UPDATE SET \
                     is_close_friend = 1, \
                     updated_at = excluded.updated_at",
            )?;
            for uid in to_mark {
                stmt.execute(params![uid, ts])?;
            }
        }

        tx.commit()?;
        Ok(())
    }

    /// Lists all close friends (`is_close_friend = 1`), ordered case-insensitively by display name.
    pub fn list_close_friends(&self) -> Result<Vec<DbUser>> {
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {USER_COLUMNS} FROM users WHERE is_close_friend = 1 ORDER BY display_name COLLATE NOCASE ASC, uid ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], map_user_row)?;
        collect_rows(rows)
    }

    /// Searches users by display name, Zalo name, alias, phone, or UID using escaped `LIKE`.
    pub fn search_users(&self, query: &str) -> Result<Vec<DbUser>> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let pattern = escape_like_pattern(trimmed);
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {USER_COLUMNS} FROM users \
             WHERE display_name LIKE ?1 ESCAPE '\\' \
                OR zalo_name LIKE ?1 ESCAPE '\\' \
                OR alias LIKE ?1 ESCAPE '\\' \
                OR phone LIKE ?1 ESCAPE '\\' \
                OR uid LIKE ?1 ESCAPE '\\' \
             ORDER BY is_friend DESC, display_name COLLATE NOCASE ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([pattern], map_user_row)?;
        collect_rows(rows)
    }

    /// Inserts or updates a batch of groups inside a single transaction.
    pub fn upsert_groups(&self, groups: &[DbGroup]) -> Result<()> {
        if groups.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        upsert_groups_tx(&tx, groups)?;
        tx.commit()?;
        Ok(())
    }

    /// Updates `setting_json` for a cached group.
    pub fn update_group_settings_json(&self, group_id: &str, setting_json: &str) -> Result<bool> {
        let conn = self.lock()?;
        let changed = conn.execute(
            "UPDATE groups SET setting_json = ?2, updated_at = ?3 WHERE group_id = ?1",
            params![group_id, setting_json, now_millis()],
        )?;
        Ok(changed > 0)
    }

    /// Updates `invite_link` for a cached group.
    pub fn update_group_invite_link(&self, group_id: &str, link: &str) -> Result<bool> {
        let conn = self.lock()?;
        let changed = conn.execute(
            "UPDATE groups SET invite_link = ?2, updated_at = ?3 WHERE group_id = ?1",
            params![group_id, link, now_millis()],
        )?;
        Ok(changed > 0)
    }

    /// Fetches a single group by `group_id`.
    pub fn get_group(&self, group_id: &str) -> Result<Option<DbGroup>> {
        let conn = self.lock()?;
        let sql = format!("SELECT {GROUP_COLUMNS} FROM groups WHERE group_id = ?1");
        let group = conn
            .query_row(&sql, [group_id], map_group_row)
            .optional()?;
        Ok(group)
    }

    /// Lists all cached groups ordered case-insensitively by name.
    pub fn list_groups(&self) -> Result<Vec<DbGroup>> {
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {GROUP_COLUMNS} FROM groups ORDER BY name COLLATE NOCASE ASC, group_id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], map_group_row)?;
        collect_rows(rows)
    }

    /// Deletes a cached group record by `group_id`, returning `true` if a row was removed.
    pub fn delete_group(&self, group_id: &str) -> Result<bool> {
        let conn = self.lock()?;
        let changed = conn.execute("DELETE FROM groups WHERE group_id = ?1", [group_id])?;
        Ok(changed > 0)
    }

    /// Removes cached groups absent from a non-empty authoritative `active_group_ids` set.
    pub fn prune_groups_not_in(&self, active_group_ids: &HashSet<String>) -> Result<usize> {
        if active_group_ids.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let stale_ids: Vec<String> = {
            let mut stmt = tx.prepare("SELECT group_id FROM groups")?;
            let mut rows = stmt.query([])?;
            let mut stale = Vec::new();
            while let Some(row) = rows.next()? {
                let gid: String = row.get(0)?;
                if !active_group_ids.contains(&gid) {
                    stale.push(gid);
                }
            }
            stale
        };
        let mut deleted = 0usize;
        if !stale_ids.is_empty() {
            let mut stmt = tx.prepare("DELETE FROM groups WHERE group_id = ?1")?;
            for gid in &stale_ids {
                deleted += stmt.execute([gid])?;
            }
        }
        tx.commit()?;
        Ok(deleted)
    }

    /// Finds sorted, deduplicated `group_id`s of cached groups containing `uid` by exact JSON match.
    pub fn find_local_common_groups(&self, uid: &str) -> Result<Vec<String>> {
        let clean_uid = uid.trim();
        if clean_uid.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.lock()?;
        let mut stmt = conn.prepare("SELECT group_id, member_ids_json, members_json FROM groups")?;
        let mut rows = stmt.query([])?;
        let mut matched = BTreeSet::new();
        while let Some(row) = rows.next()? {
            let group_id: String = row.get(0)?;
            if group_id.trim().is_empty() {
                continue;
            }
            let member_ids_json: String = row.get(1)?;
            let members_json: String = row.get(2)?;

            let in_member_ids = serde_json::from_str::<Vec<String>>(&member_ids_json)
                .is_ok_and(|ids| ids.iter().any(|id| id.trim() == clean_uid));
            let in_members = !in_member_ids
                && serde_json::from_str::<Vec<serde_json::Value>>(&members_json).is_ok_and(
                    |members| {
                        members.iter().any(|entry| {
                            json_scalar_matches_uid(entry, clean_uid)
                                || entry.as_object().is_some_and(|obj| {
                                    ["id", "uid", "userId"]
                                        .iter()
                                        .filter_map(|k| obj.get(*k))
                                        .any(|v| json_scalar_matches_uid(v, clean_uid))
                                })
                        })
                    },
                );

            if in_member_ids || in_members {
                matched.insert(group_id);
            }
        }
        Ok(matched.into_iter().collect())
    }

    /// Inserts or updates a conversation summary row while preserving existing labels and local state flags.
    pub fn upsert_conversation(&self, conv: &DbConversation) -> Result<()> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(UPSERT_CONVERSATION_SQL)?;
        execute_conversation_upsert(&mut stmt, conv)?;
        Ok(())
    }

    /// Inserts a newly discovered conversation only when `(thread_id, thread_type)` does not yet exist,
    /// returning `true` if inserted and leaving existing rows untouched.
    pub fn upsert_conversation_if_missing(&self, conv: &DbConversation) -> Result<bool> {
        if conv.thread_id.trim().is_empty() {
            return Ok(false);
        }
        let conn = self.lock()?;
        let mut stmt = conn.prepare(INSERT_CONVERSATION_IF_MISSING_SQL)?;
        let changed = execute_conversation_stmt(&mut stmt, conv, false)?;
        Ok(changed > 0)
    }

    /// Inserts a conversation or updates only `title`, `avatar`, `is_cloud`, and `updated_at` on conflict,
    /// never overwriting existing `last_msg_*` previews, unread counts, or local flags.
    pub fn upsert_conversation_metadata(
        &self,
        thread_id: &str,
        thread_type: i32,
        title: &str,
        avatar: &str,
        is_cloud: bool,
        updated_at: i64,
    ) -> Result<()> {
        if thread_id.trim().is_empty() {
            return Ok(());
        }
        let conn = self.lock()?;
        conn.execute(
            UPSERT_CONVERSATION_METADATA_SQL,
            params![
                thread_id,
                thread_type,
                title,
                avatar,
                i32::from(is_cloud),
                updated_at,
            ],
        )?;
        Ok(())
    }

    /// Updates non-empty `title`, non-empty `avatar`, and `updated_at` on an existing conversation row,
    /// returning `true` when updated and never inserting a missing row or overwriting previews/unread/flags.
    pub fn update_conversation_metadata_if_exists(
        &self,
        thread_id: &str,
        thread_type: i32,
        title: &str,
        avatar: &str,
        updated_at: i64,
    ) -> Result<bool> {
        if thread_id.trim().is_empty() {
            return Ok(false);
        }
        let conn = self.lock()?;
        let changed = conn.execute(
            "UPDATE conversations \
             SET title = CASE WHEN ?3 != '' THEN ?3 ELSE title END, \
                 avatar = CASE WHEN ?4 != '' THEN ?4 ELSE avatar END, \
                 updated_at = ?5 \
             WHERE thread_id = ?1 AND thread_type = ?2",
            params![thread_id, thread_type, title, avatar, updated_at],
        )?;
        Ok(changed > 0)
    }

    /// Atomically updates non-empty `title`, non-empty `avatar`, and monotonic `updated_at`
    /// on an existing conversation row without touching preview, unread, or local state columns.
    pub fn update_conversation_title_avatar_if_exists(
        &self,
        thread_id: &str,
        thread_type: i32,
        title: &str,
        avatar_url: &str,
        updated_at: i64,
    ) -> Result<()> {
        if thread_id.trim().is_empty() {
            return Ok(());
        }
        let conn = self.lock()?;
        conn.execute(
            "UPDATE conversations \
             SET title = CASE WHEN ?3 != '' THEN ?3 ELSE title END, \
                 avatar = CASE WHEN ?4 != '' THEN ?4 ELSE avatar END, \
                 updated_at = MAX(updated_at, ?5) \
             WHERE thread_id = ?1 AND thread_type = ?2",
            params![thread_id, thread_type, title, avatar_url, updated_at],
        )?;
        Ok(())
    }

    /// Ensures a conversation row exists without clobbering existing title or local flags.
    pub fn ensure_conversation_exists(
        &self,
        thread_id: &str,
        thread_type: i32,
        title: &str,
        avatar: &str,
    ) -> Result<()> {
        if thread_id.trim().is_empty() {
            return Ok(());
        }
        let conn = self.lock()?;
        conn.execute(
            "INSERT OR IGNORE INTO conversations (
                thread_id, thread_type, title, avatar,
                last_msg_id, last_msg_preview, last_msg_sender, last_msg_ts,
                unread_count, is_pinned, is_muted, is_cloud, labels_json, updated_at,
                is_hidden, is_archived, auto_delete_ttl, unread_mentions
            ) VALUES (?1, ?2, ?3, ?4, '', '', '', 0, 0, 0, 0, 0, '[]', ?5, 0, 0, 0, 0)",
            params![thread_id, thread_type, title, avatar, now_millis()],
        )?;
        Ok(())
    }

    /// Ensures a missing 1-1 user conversation exists, falling back to `thread_id` if profile is uncached.
    pub fn ensure_missing_user_conversation(
        &self,
        thread_id: &str,
        thread_type: i32,
    ) -> Result<()> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        ensure_missing_user_conversation_tx(&tx, thread_id, thread_type, now_millis(), false)?;
        tx.commit()?;
        Ok(())
    }

    /// Fetches a single conversation by `(thread_id, thread_type)`.
    pub fn get_conversation(
        &self,
        thread_id: &str,
        thread_type: i32,
    ) -> Result<Option<DbConversation>> {
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {CONVERSATION_COLUMNS} FROM conversations WHERE thread_id = ?1 AND thread_type = ?2"
        );
        let conv = conn
            .query_row(&sql, params![thread_id, thread_type], map_conversation_row)
            .optional()?;
        Ok(conv)
    }

    /// Lists all conversations ordered by pinned status first, then most recent message timestamp, then title.
    pub fn list_conversations(&self) -> Result<Vec<DbConversation>> {
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {CONVERSATION_COLUMNS} FROM conversations \
             ORDER BY is_pinned DESC, last_msg_ts DESC, title COLLATE NOCASE ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], map_conversation_row)?;
        collect_rows(rows)
    }

    /// Resets `last_msg_ts` to `0` for conversations that have an empty `last_msg_id`.
    pub fn repair_empty_conversation_timestamps(&self) -> Result<usize> {
        let conn = self.lock()?;
        let changed = conn.execute(
            "UPDATE conversations SET last_msg_ts = 0 WHERE last_msg_id = '' AND last_msg_ts > 0",
            [],
        )?;
        Ok(changed)
    }

    /// Removes orphaned ghost conversations (unlinked groups or nameless non-cloud users with no messages and `last_msg_ts = 0`).
    pub fn cleanup_ghost_conversations(&self) -> Result<usize> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let deleted_groups = tx.execute(
            "DELETE FROM conversations \
             WHERE thread_type = 1 \
               AND NOT EXISTS (SELECT 1 FROM groups g WHERE g.group_id = conversations.thread_id) \
               AND last_msg_ts = 0 \
               AND NOT EXISTS ( \
                   SELECT 1 FROM messages m \
                   WHERE m.thread_id = conversations.thread_id AND m.thread_type = 1 \
               )",
            [],
        )?;
        let deleted_users = tx.execute(
            "DELETE FROM conversations \
             WHERE thread_type = 0 \
               AND is_cloud = 0 \
               AND last_msg_ts = 0 \
               AND NOT EXISTS ( \
                   SELECT 1 FROM messages m \
                   WHERE m.thread_id = conversations.thread_id AND m.thread_type = 0 \
               ) \
               AND NOT EXISTS ( \
                   SELECT 1 FROM users u \
                   WHERE u.uid = conversations.thread_id \
                     AND (u.display_name != '' OR u.alias != '') \
               )",
            [],
        )?;
        let deleted_unresolved = delete_unresolved_sync2_conversations(&tx)?;
        tx.commit()?;
        Ok(deleted_groups + deleted_users + deleted_unresolved)
    }

    /// Removes unresolved 32-character non-numeric sync2 user conversations with empty previews,
    /// no messages, and no corresponding user row.
    pub fn cleanup_unresolved_sync2_conversations(&self) -> Result<usize> {
        let conn = self.lock()?;
        Ok(delete_unresolved_sync2_conversations(&conn)?)
    }

    /// Removes a conversation row and marks its messages as locally deleted (`is_deleted = 1`).
    pub fn delete_conversation(&self, thread_id: &str, thread_type: i32) -> Result<bool> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let deleted_conv_count = tx.execute(
            "DELETE FROM conversations WHERE thread_id = ?1 AND thread_type = ?2",
            params![thread_id, thread_type],
        )?;
        tx.execute(
            "DELETE FROM messages_fts WHERE rowid IN ( \
                 SELECT id FROM messages WHERE thread_id = ?1 AND thread_type = ?2 \
             )",
            params![thread_id, thread_type],
        )?;
        tx.execute(
            "DELETE FROM cloud_cursors WHERE thread_id = ?1 AND thread_type = ?2",
            params![thread_id, thread_type],
        )?;
        tx.execute(
            "UPDATE messages SET is_deleted = 1 WHERE thread_id = ?1 AND thread_type = ?2",
            params![thread_id, thread_type],
        )?;
        tx.commit()?;
        Ok(deleted_conv_count > 0)
    }

    /// Sets the pinned flag for a conversation (recording `cloud_unpinned` when toggling `is_cloud`).
    pub fn set_pinned(&self, thread_id: &str, thread_type: i32, pinned: bool) -> Result<bool> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let is_cloud: Option<i32> = tx
            .query_row(
                "SELECT is_cloud FROM conversations WHERE thread_id = ?1 AND thread_type = ?2",
                params![thread_id, thread_type],
                |row| row.get(0),
            )
            .optional()?;
        let changed = tx.execute(
            "UPDATE conversations SET is_pinned = ?3, updated_at = ?4 WHERE thread_id = ?1 AND thread_type = ?2",
            params![thread_id, thread_type, i32::from(pinned), now_millis()],
        )?;
        if is_cloud == Some(1) {
            let val = if pinned { "0" } else { "1" };
            tx.execute(
                "INSERT INTO kv_meta (key, value) VALUES ('cloud_unpinned', ?1) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                [val],
            )?;
        }
        tx.commit()?;
        Ok(changed > 0)
    }

    /// Updates `labels_json` for a conversation.
    pub fn set_conversation_labels(
        &self,
        thread_id: &str,
        thread_type: i32,
        labels_json: &str,
    ) -> Result<()> {
        let value = if labels_json.trim().is_empty() {
            "[]"
        } else {
            labels_json
        };
        let conn = self.lock()?;
        conn.execute(
            "UPDATE conversations SET labels_json = ?3, updated_at = ?4 WHERE thread_id = ?1 AND thread_type = ?2",
            params![thread_id, thread_type, value, now_millis()],
        )?;
        Ok(())
    }

    /// Sets the muted flag for a conversation.
    pub fn set_muted(&self, thread_id: &str, thread_type: i32, muted: bool) -> Result<bool> {
        let conn = self.lock()?;
        let changed = conn.execute(
            "UPDATE conversations SET is_muted = ?3, updated_at = ?4 WHERE thread_id = ?1 AND thread_type = ?2",
            params![thread_id, thread_type, i32::from(muted), now_millis()],
        )?;
        Ok(changed > 0)
    }

    /// Sets the hidden flag for a conversation.
    pub fn set_conversation_hidden(
        &self,
        thread_id: &str,
        thread_type: i32,
        hidden: bool,
    ) -> Result<bool> {
        let conn = self.lock()?;
        let changed = conn.execute(
            "UPDATE conversations SET is_hidden = ?3, updated_at = ?4 WHERE thread_id = ?1 AND thread_type = ?2",
            params![thread_id, thread_type, i32::from(hidden), now_millis()],
        )?;
        Ok(changed > 0)
    }

    /// Sets the archived flag for a conversation.
    pub fn set_conversation_archived(
        &self,
        thread_id: &str,
        thread_type: i32,
        archived: bool,
    ) -> Result<bool> {
        let conn = self.lock()?;
        let changed = conn.execute(
            "UPDATE conversations SET is_archived = ?3, updated_at = ?4 WHERE thread_id = ?1 AND thread_type = ?2",
            params![thread_id, thread_type, i32::from(archived), now_millis()],
        )?;
        Ok(changed > 0)
    }

    /// Sets the auto-delete message TTL (`0` disables auto-delete) for a conversation.
    pub fn set_conversation_auto_delete(
        &self,
        thread_id: &str,
        thread_type: i32,
        ttl: i64,
    ) -> Result<bool> {
        let conn = self.lock()?;
        let changed = conn.execute(
            "UPDATE conversations SET auto_delete_ttl = ?3, updated_at = ?4 WHERE thread_id = ?1 AND thread_type = ?2",
            params![thread_id, thread_type, ttl.max(0), now_millis()],
        )?;
        Ok(changed > 0)
    }

    /// Sets the unread count for a conversation (clamped at 0, also clearing `unread_mentions` when 0).
    pub fn set_unread_count(&self, thread_id: &str, thread_type: i32, count: i32) -> Result<bool> {
        let clamped = count.max(0);
        let conn = self.lock()?;
        let changed = if clamped == 0 {
            conn.execute(
                "UPDATE conversations SET unread_count = 0, unread_mentions = 0, updated_at = ?3 WHERE thread_id = ?1 AND thread_type = ?2",
                params![thread_id, thread_type, now_millis()],
            )?
        } else {
            conn.execute(
                "UPDATE conversations SET unread_count = ?3, updated_at = ?4 WHERE thread_id = ?1 AND thread_type = ?2",
                params![thread_id, thread_type, clamped, now_millis()],
            )?
        };
        Ok(changed > 0)
    }

    /// Marks a conversation as unread (`MAX(unread_count, 1)`) or clears unread and mention counts.
    pub fn mark_conversation_unread_flag(
        &self,
        thread_id: &str,
        thread_type: i32,
        unread: bool,
    ) -> Result<bool> {
        let conn = self.lock()?;
        let changed = if unread {
            conn.execute(
                "UPDATE conversations SET unread_count = MAX(unread_count, 1), updated_at = ?3 WHERE thread_id = ?1 AND thread_type = ?2",
                params![thread_id, thread_type, now_millis()],
            )?
        } else {
            conn.execute(
                "UPDATE conversations SET unread_count = 0, unread_mentions = 0, updated_at = ?3 WHERE thread_id = ?1 AND thread_type = ?2",
                params![thread_id, thread_type, now_millis()],
            )?
        };
        Ok(changed > 0)
    }

    /// Clears `unread_count` and `unread_mentions` for a conversation.
    pub fn clear_unread(&self, thread_id: &str, thread_type: i32) -> Result<()> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE conversations SET unread_count = 0, unread_mentions = 0, updated_at = ?3 WHERE thread_id = ?1 AND thread_type = ?2",
            params![thread_id, thread_type, now_millis()],
        )?;
        Ok(())
    }

    /// Clears `unread_count` and `unread_mentions` across all unread conversations, returning cleared `(thread_id, thread_type)` pairs.
    pub fn mark_all_conversations_read(&self) -> Result<Vec<(String, i32)>> {
        self.mark_all_conversations_read_filtered(false)
    }

    /// Clears `unread_count` and `unread_mentions` across unread conversations,
    /// optionally skipping hidden conversations (`is_hidden != 0`), and returns cleared `(thread_id, thread_type)` pairs.
    pub fn mark_all_conversations_read_filtered(
        &self,
        exclude_hidden: bool,
    ) -> Result<Vec<(String, i32)>> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let hidden_clause = if exclude_hidden {
            " AND is_hidden = 0"
        } else {
            ""
        };
        let cleared: Vec<(String, i32)> = {
            let sql = format!(
                "SELECT thread_id, thread_type FROM conversations \
                 WHERE (unread_count > 0 OR unread_mentions > 0){hidden_clause} \
                 ORDER BY thread_id ASC, thread_type ASC"
            );
            let mut stmt = tx.prepare(&sql)?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            collect_rows(rows)?
        };
        if !cleared.is_empty() {
            let update_sql = format!(
                "UPDATE conversations SET unread_count = 0, unread_mentions = 0, updated_at = ?1 \
                 WHERE (unread_count > 0 OR unread_mentions > 0){hidden_clause}"
            );
            tx.execute(&update_sql, [now_millis()])?;
        }
        tx.commit()?;
        Ok(cleared)
    }

    /// Atomically increments a conversation's unread count by 1.
    pub fn increment_unread(&self, thread_id: &str, thread_type: i32) -> Result<bool> {
        let conn = self.lock()?;
        let changed = conn.execute(
            "UPDATE conversations SET unread_count = unread_count + 1, updated_at = ?3 WHERE thread_id = ?1 AND thread_type = ?2",
            params![thread_id, thread_type, now_millis()],
        )?;
        Ok(changed > 0)
    }

    /// Atomically increments a conversation's `unread_mentions` counter by 1.
    pub fn increment_unread_mentions(&self, thread_id: &str, thread_type: i32) -> Result<()> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE conversations SET unread_mentions = unread_mentions + 1, updated_at = ?3 WHERE thread_id = ?1 AND thread_type = ?2",
            params![thread_id, thread_type, now_millis()],
        )?;
        Ok(())
    }

    /// Resets `unread_mentions` to `0` for a conversation.
    pub fn clear_unread_mentions(&self, thread_id: &str, thread_type: i32) -> Result<()> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE conversations SET unread_mentions = 0, updated_at = ?3 WHERE thread_id = ?1 AND thread_type = ?2",
            params![thread_id, thread_type, now_millis()],
        )?;
        Ok(())
    }

    /// Updates a conversation's latest message preview metadata.
    #[allow(clippy::too_many_arguments)]
    pub fn update_conversation_preview(
        &self,
        thread_id: &str,
        thread_type: i32,
        last_msg_id: &str,
        last_msg_preview: &str,
        last_msg_sender: &str,
        last_msg_sender_uid: &str,
        last_msg_ts: i64,
    ) -> Result<()> {
        let conn = self.lock()?;
        conn.execute(
            "UPDATE conversations \
             SET last_msg_id = ?3, last_msg_preview = ?4, last_msg_sender = ?5, last_msg_sender_uid = ?6, last_msg_ts = ?7, updated_at = ?8 \
             WHERE thread_id = ?1 AND thread_type = ?2",
            params![
                thread_id,
                thread_type,
                last_msg_id,
                last_msg_preview,
                last_msg_sender,
                last_msg_sender_uid,
                last_msg_ts,
                now_millis()
            ],
        )?;
        Ok(())
    }

    /// Updates a conversation's latest message preview only when `last_msg_ts >= conversations.last_msg_ts`,
    /// creating a missing eligible conversation row first so out-of-order updates cannot rewind previews.
    #[allow(clippy::too_many_arguments)]
    pub fn update_conversation_preview_if_newer(
        &self,
        thread_id: &str,
        thread_type: i32,
        last_msg_id: &str,
        last_msg_preview: &str,
        last_msg_sender: &str,
        last_msg_sender_uid: &str,
        last_msg_ts: i64,
    ) -> Result<bool> {
        if thread_id.trim().is_empty() {
            return Ok(false);
        }
        let now = now_millis();
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        ensure_missing_conversation_tx(&tx, thread_id, thread_type, now, false)?;
        let changed = tx.execute(
            "UPDATE conversations \
             SET last_msg_id = ?3, last_msg_preview = ?4, last_msg_sender = ?5, last_msg_sender_uid = ?6, last_msg_ts = ?7, updated_at = ?8 \
             WHERE thread_id = ?1 AND thread_type = ?2 AND last_msg_ts <= ?7",
            params![
                thread_id,
                thread_type,
                last_msg_id,
                last_msg_preview,
                last_msg_sender,
                last_msg_sender_uid,
                last_msg_ts,
                now
            ],
        )?;
        tx.commit()?;
        Ok(changed > 0)
    }

    /// Updates a group conversation's latest preview from a group event when `event_ts` is at least
    /// as recent as the stored preview or supersedes a provisional local join/create marker within
    /// a small clock-skew window, creating a missing conversation row from `groups` when available.
    pub fn update_group_event_preview_if_newer(
        &self,
        thread_id: &str,
        last_msg_id: &str,
        last_msg_preview: &str,
        last_msg_sender_uid: &str,
        event_ts: i64,
    ) -> Result<bool> {
        if thread_id.trim().is_empty() || event_ts <= 0 {
            return Ok(false);
        }
        let now = now_millis();
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        ensure_missing_conversation_tx(&tx, thread_id, thread_type::GROUP, now, false)?;
        let changed = tx.execute(
            "UPDATE conversations \
             SET last_msg_id = ?3, last_msg_preview = ?4, last_msg_sender = '', last_msg_sender_uid = ?5, last_msg_ts = ?6, updated_at = ?7 \
             WHERE thread_id = ?1 AND thread_type = ?2 \
               AND (last_msg_ts <= ?6 OR ((last_msg_id LIKE 'local_join_%' OR last_msg_id LIKE 'local_create_%') AND ?6 >= last_msg_ts - 120000))",
            params![
                thread_id,
                thread_type::GROUP,
                last_msg_id,
                last_msg_preview,
                last_msg_sender_uid,
                event_ts,
                now
            ],
        )?;
        tx.commit()?;
        Ok(changed > 0)
    }

    /// Atomically syncs pinned states with `pinned_threads`, preserving `is_cloud` pin unless `cloud_unpinned` is `"1"`.
    pub fn bulk_sync_pins(&self, pinned_threads: &[(String, i32)]) -> Result<()> {
        let ts = now_millis();
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let cloud_unpinned = tx
            .query_row(
                "SELECT value FROM kv_meta WHERE key = 'cloud_unpinned'",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .is_some_and(|v| v == "1");
        if cloud_unpinned {
            tx.execute("UPDATE conversations SET is_pinned = 0", [])?;
        } else {
            tx.execute(
                "UPDATE conversations SET is_pinned = CASE WHEN is_cloud = 1 THEN 1 ELSE 0 END",
                [],
            )?;
        }
        {
            let mut stmt = tx.prepare(
                "UPDATE conversations SET is_pinned = 1, updated_at = ?3 WHERE thread_id = ?1 AND thread_type = ?2",
            )?;
            for (thread_id, ttype) in pinned_threads {
                if thread_id.trim().is_empty() {
                    continue;
                }
                ensure_missing_conversation_tx(&tx, thread_id, *ttype, ts, true)?;
                stmt.execute(params![thread_id, ttype, ts])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Atomically replaces all muted states with `muted_threads`, inserting eligible missing conversations.
    pub fn bulk_sync_mutes(&self, muted_threads: &[(String, i32)]) -> Result<()> {
        let ts = now_millis();
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        tx.execute("UPDATE conversations SET is_muted = 0", [])?;
        {
            let mut stmt = tx.prepare(
                "UPDATE conversations SET is_muted = 1, updated_at = ?3 WHERE thread_id = ?1 AND thread_type = ?2",
            )?;
            for (thread_id, ttype) in muted_threads {
                if thread_id.trim().is_empty() {
                    continue;
                }
                ensure_missing_conversation_tx(&tx, thread_id, *ttype, ts, false)?;
                stmt.execute(params![thread_id, ttype, ts])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Sets or removes a timed mute expiry timestamp (epoch ms) for `(thread_id, thread_type)` in `kv_meta`.
    pub fn set_mute_expiry(
        &self,
        thread_id: &str,
        thread_type: i32,
        expires_at_ms: Option<i64>,
    ) -> Result<()> {
        let trimmed = thread_id.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let key = format!("{thread_type}:{trimmed}");
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let mut map: BTreeMap<String, i64> =
            load_kv_json_tx(&tx, KV_MUTE_UNTIL_MAP)?.unwrap_or_default();
        match expires_at_ms {
            Some(ts) if ts > 0 => {
                map.insert(key, ts);
            }
            _ => {
                map.remove(&key);
            }
        }
        save_kv_map_or_delete_tx(&tx, KV_MUTE_UNTIL_MAP, &map)?;
        tx.commit()?;
        Ok(())
    }

    /// Unmutes any conversations whose stored mute expiry is `> 0 && <= now_ms`, returning expired `(thread_id, thread_type)` pairs.
    pub fn expire_due_mutes(&self, now_ms: i64) -> Result<Vec<(String, i32)>> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let Some(mut map) = load_kv_json_tx::<BTreeMap<String, i64>>(&tx, KV_MUTE_UNTIL_MAP)?
        else {
            return Ok(Vec::new());
        };

        let mut expired_keys = Vec::new();
        let mut expired_threads = Vec::new();
        for (key, &expires_at) in &map {
            if expires_at > 0 && expires_at <= now_ms {
                expired_keys.push(key.clone());
                if let Some((tt_str, tid)) = key.split_once(':')
                    && let Ok(ttype) = tt_str.parse::<i32>()
                    && !tid.is_empty()
                {
                    expired_threads.push((tid.to_string(), ttype));
                }
            }
        }
        if expired_keys.is_empty() {
            return Ok(Vec::new());
        }

        let ts = now_millis();
        if !expired_threads.is_empty() {
            let mut stmt = tx.prepare(
                "UPDATE conversations SET is_muted = 0, updated_at = ?3 WHERE thread_id = ?1 AND thread_type = ?2",
            )?;
            for (tid, ttype) in &expired_threads {
                stmt.execute(params![tid, ttype, ts])?;
            }
        }
        for key in expired_keys {
            map.remove(&key);
        }
        save_kv_map_or_delete_tx(&tx, KV_MUTE_UNTIL_MAP, &map)?;
        tx.commit()?;
        Ok(expired_threads)
    }

    /// Authoritatively syncs `auto_delete_ttl` for `active` threads and resets omitted threads to `0`.
    pub fn sync_auto_delete_ttls(&self, active: &[(String, i32, i64)]) -> Result<()> {
        let active_keys: HashSet<(&str, i32)> = active
            .iter()
            .map(|(tid, tt, _)| (tid.trim(), *tt))
            .filter(|(tid, _)| !tid.is_empty())
            .collect();
        let ts = now_millis();
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;

        let mut to_reset = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT thread_id, thread_type FROM conversations WHERE auto_delete_ttl != 0",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let tid: String = row.get(0)?;
                let tt: i32 = row.get(1)?;
                if !active_keys.contains(&(tid.as_str(), tt)) {
                    to_reset.push((tid, tt));
                }
            }
        }
        if !to_reset.is_empty() {
            let mut stmt = tx.prepare(
                "UPDATE conversations SET auto_delete_ttl = 0, updated_at = ?3 WHERE thread_id = ?1 AND thread_type = ?2",
            )?;
            for (tid, tt) in &to_reset {
                stmt.execute(params![tid, tt, ts])?;
            }
        }

        if !active.is_empty() {
            let mut stmt = tx.prepare(
                "UPDATE conversations SET auto_delete_ttl = ?3, updated_at = ?4 WHERE thread_id = ?1 AND thread_type = ?2",
            )?;
            for (thread_id, ttype, ttl) in active {
                if thread_id.trim().is_empty() {
                    continue;
                }
                ensure_missing_conversation_tx(&tx, thread_id, *ttype, ts, false)?;
                stmt.execute(params![thread_id, ttype, (*ttl).max(0), ts])?;
            }
        }

        tx.commit()?;
        Ok(())
    }

    /// Authoritatively syncs `is_archived` flags for `archived` threads and clears omitted threads to `0`.
    pub fn sync_archived_conversations(&self, archived: &[(String, i32)]) -> Result<()> {
        let active_keys: HashSet<(&str, i32)> = archived
            .iter()
            .map(|(tid, tt)| (tid.trim(), *tt))
            .filter(|(tid, _)| !tid.is_empty())
            .collect();
        let ts = now_millis();
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;

        let mut to_unarchive = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT thread_id, thread_type FROM conversations WHERE is_archived != 0",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let tid: String = row.get(0)?;
                let tt: i32 = row.get(1)?;
                if !active_keys.contains(&(tid.as_str(), tt)) {
                    to_unarchive.push((tid, tt));
                }
            }
        }
        if !to_unarchive.is_empty() {
            let mut stmt = tx.prepare(
                "UPDATE conversations SET is_archived = 0, updated_at = ?3 WHERE thread_id = ?1 AND thread_type = ?2",
            )?;
            for (tid, tt) in &to_unarchive {
                stmt.execute(params![tid, tt, ts])?;
            }
        }

        if !archived.is_empty() {
            let mut stmt = tx.prepare(
                "UPDATE conversations SET is_archived = 1, updated_at = ?3 WHERE thread_id = ?1 AND thread_type = ?2",
            )?;
            for (thread_id, ttype) in archived {
                if thread_id.trim().is_empty() {
                    continue;
                }
                ensure_missing_conversation_tx(&tx, thread_id, *ttype, ts, false)?;
                stmt.execute(params![thread_id, ttype, ts])?;
            }
        }

        tx.commit()?;
        Ok(())
    }

    /// Applies server unread marks (`unread_count = MAX(unread_count, 1)`) without clearing other threads or downgrading counts > 1.
    pub fn apply_unread_marks(&self, marks: &[(String, i32)]) -> Result<()> {
        if marks.is_empty() {
            return Ok(());
        }
        let ts = now_millis();
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "UPDATE conversations SET unread_count = MAX(unread_count, 1), updated_at = ?3 WHERE thread_id = ?1 AND thread_type = ?2",
            )?;
            for (thread_id, ttype) in marks {
                if thread_id.trim().is_empty() {
                    continue;
                }
                ensure_missing_conversation_tx(&tx, thread_id, *ttype, ts, false)?;
                stmt.execute(params![thread_id, ttype, ts])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Reconciles server unread marks (`getUnreadMark`) with local state inside one transaction:
    /// applies `MAX(unread_count, 1)` for `marks` except `exclude_active`, clears `unread_count = 0`
    /// only on threads that were in the previous server unread marks set (`unread_count == 1`),
    /// are no longer in `marks`, and are not in `manual_unread`, then updates `server_unread_marks_json`.
    pub fn reconcile_unread_marks(
        &self,
        marks: &[(String, i32)],
        exclude_active: Option<(&str, i32)>,
        manual_unread: &HashSet<(String, i32)>,
    ) -> Result<()> {
        let mut current_marks: Vec<(String, i32)> = Vec::with_capacity(marks.len());
        let mut current_set: HashSet<(String, i32)> = HashSet::with_capacity(marks.len());
        for (thread_id, ttype) in marks {
            let tid = thread_id.trim();
            if tid.is_empty() {
                continue;
            }
            let key = (tid.to_string(), *ttype);
            if current_set.insert(key.clone()) {
                current_marks.push(key);
            }
        }

        let ts = now_millis();
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;

        let prev_marks: Vec<(String, i32)> =
            load_kv_json_tx(&tx, KV_SERVER_UNREAD_MARKS)?.unwrap_or_default();

        if !current_marks.is_empty() {
            let mut stmt = tx.prepare(
                "UPDATE conversations SET unread_count = MAX(unread_count, 1), updated_at = ?3 \
                 WHERE thread_id = ?1 AND thread_type = ?2",
            )?;
            for (tid, ttype) in &current_marks {
                if exclude_active == Some((tid.as_str(), *ttype)) {
                    continue;
                }
                ensure_missing_conversation_tx(&tx, tid, *ttype, ts, false)?;
                stmt.execute(params![tid, ttype, ts])?;
            }
        }

        if !prev_marks.is_empty() {
            let mut clear_stmt = tx.prepare(
                "UPDATE conversations SET unread_count = 0, updated_at = ?3 \
                 WHERE thread_id = ?1 AND thread_type = ?2 AND unread_count = 1",
            )?;
            for (prev_tid, prev_ttype) in prev_marks {
                let key = (prev_tid, prev_ttype);
                if current_set.contains(&key) || manual_unread.contains(&key) {
                    continue;
                }
                clear_stmt.execute(params![key.0, key.1, ts])?;
            }
        }

        save_kv_json_tx(&tx, KV_SERVER_UNREAD_MARKS, &current_marks)?;
        tx.commit()?;
        Ok(())
    }

    /// Merges server unread marks into `conversations` without wiping existing live unread counts.
    pub fn bulk_sync_unreads(&self, unreads: &[(String, i32, i32)]) -> Result<()> {
        let ts = now_millis();
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "UPDATE conversations SET unread_count = MAX(unread_count, ?3), updated_at = ?4 WHERE thread_id = ?1 AND thread_type = ?2",
            )?;
            for (thread_id, ttype, count) in unreads {
                if thread_id.trim().is_empty() {
                    continue;
                }
                ensure_missing_conversation_tx(&tx, thread_id, *ttype, ts, false)?;
                stmt.execute(params![thread_id, ttype, (*count).max(1), ts])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Authoritatively replaces unread counts with `unreads`, resetting any omitted threads to `0`.
    pub fn sync_unreads_authoritative(&self, unreads: &[(String, i32, i32)]) -> Result<()> {
        let ts = now_millis();
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        tx.execute(
            "UPDATE conversations SET unread_count = 0, updated_at = ?1 WHERE unread_count != 0",
            [ts],
        )?;
        {
            let mut stmt = tx.prepare(
                "UPDATE conversations SET unread_count = ?3, updated_at = ?4 WHERE thread_id = ?1 AND thread_type = ?2",
            )?;
            for (thread_id, ttype, count) in unreads {
                if thread_id.trim().is_empty() {
                    continue;
                }
                ensure_missing_conversation_tx(&tx, thread_id, *ttype, ts, false)?;
                stmt.execute(params![thread_id, ttype, (*count).max(1), ts])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Resets `unread_count = 0` and `unread_mentions = 0` for threads whose local `last_msg_id` does not exceed the cleared cursor.
    pub fn clear_unread_if_last_msg(&self, entries: &[(String, i32, String)]) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let ts = now_millis();
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        {
            let mut select_stmt = tx.prepare(
                "SELECT last_msg_id, unread_count, unread_mentions FROM conversations WHERE thread_id = ?1 AND thread_type = ?2",
            )?;
            let mut update_stmt = tx.prepare(
                "UPDATE conversations SET unread_count = 0, unread_mentions = 0, updated_at = ?3 WHERE thread_id = ?1 AND thread_type = ?2",
            )?;
            for (thread_id, ttype, cleared_msg_id) in entries {
                let row: Option<(String, i32, i64)> = select_stmt
                    .query_row(params![thread_id, ttype], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .optional()?;
                let Some((local_last_id, unread_count, unread_mentions)) = row else {
                    continue;
                };
                if unread_count <= 0 && unread_mentions <= 0 {
                    continue;
                }
                if should_clear_unread(&local_last_id, cleared_msg_id) {
                    update_stmt.execute(params![thread_id, ttype, ts])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Returns the total positive unread message count summed across all conversations.
    pub fn count_total_unread(&self) -> Result<u32> {
        let conn = self.lock()?;
        let total: i64 = conn.query_row(
            "SELECT COALESCE(SUM(CASE WHEN unread_count > 0 THEN unread_count ELSE 0 END), 0) FROM conversations",
            [],
            |row| row.get(0),
        )?;
        Ok(u32::try_from(total.max(0)).unwrap_or(u32::MAX))
    }

    /// Inserts or updates a single message, deduplicating on `(thread_id, thread_type, cli_msg_id)`.
    pub fn upsert_message(&self, msg: &DbMessage) -> Result<()> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        {
            let mut lookup_stmt = tx.prepare(
                "SELECT cli_msg_id FROM messages WHERE thread_id = ?1 AND thread_type = ?2 AND msg_id = ?3 LIMIT 1",
            )?;
            let mut extra_lookup_stmt = tx.prepare(MESSAGE_EXISTING_META_LOOKUP_SQL)?;
            let mut upsert_stmt = tx.prepare(UPSERT_MESSAGE_SQL)?;
            execute_message_upsert(
                &tx,
                &mut lookup_stmt,
                &mut extra_lookup_stmt,
                &mut upsert_stmt,
                msg,
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Inserts or updates a batch of messages inside a single SQLite transaction.
    pub fn upsert_messages_batch(&self, msgs: &[DbMessage]) -> Result<()> {
        if msgs.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        {
            let mut lookup_stmt = tx.prepare(
                "SELECT cli_msg_id FROM messages WHERE thread_id = ?1 AND thread_type = ?2 AND msg_id = ?3 LIMIT 1",
            )?;
            let mut extra_lookup_stmt = tx.prepare(MESSAGE_EXISTING_META_LOOKUP_SQL)?;
            let mut upsert_stmt = tx.prepare(UPSERT_MESSAGE_SQL)?;
            for msg in msgs {
                execute_message_upsert(
                    &tx,
                    &mut lookup_stmt,
                    &mut extra_lookup_stmt,
                    &mut upsert_stmt,
                    msg,
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Fetches up to `limit` non-deleted messages for a thread (optionally strictly before `before_ts`),
    /// returned in chronological ascending order for UI rendering.
    pub fn get_messages(
        &self,
        thread_id: &str,
        thread_type: i32,
        limit: usize,
        before_ts: Option<i64>,
    ) -> Result<Vec<DbMessage>> {
        self.get_messages_before_cursor(thread_id, thread_type, before_ts, None, limit)
    }

    /// Fetches up to `limit` non-deleted messages strictly before `(before_ts, before_row_id)`
    /// in chronological ascending order for cursor-based pagination.
    pub fn get_messages_before_cursor(
        &self,
        thread_id: &str,
        thread_type: i32,
        before_ts: Option<i64>,
        before_row_id: Option<i64>,
        limit: usize,
    ) -> Result<Vec<DbMessage>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let conn = self.lock()?;

        let resolved_ts = match (before_ts, before_row_id) {
            (Some(ts), _) => Some(ts),
            (None, Some(row_id)) => {
                let ts: Option<i64> = conn
                    .query_row(
                        "SELECT ts FROM messages WHERE id = ?1 AND thread_id = ?2 AND thread_type = ?3",
                        params![row_id, thread_id, thread_type],
                        |row| row.get(0),
                    )
                    .optional()?;
                if ts.is_none() {
                    return Ok(Vec::new());
                }
                ts
            }
            (None, None) => None,
        };

        let mut messages = match (resolved_ts, before_row_id) {
            (Some(cursor_ts), Some(cursor_id)) => {
                let sql = format!(
                    "SELECT {MESSAGE_COLUMNS} FROM messages \
                     WHERE thread_id = ?1 AND thread_type = ?2 AND is_deleted = 0 \
                       AND (ts < ?3 OR (ts = ?3 AND id < ?4)) \
                     ORDER BY ts DESC, id DESC LIMIT ?5"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(
                    params![thread_id, thread_type, cursor_ts, cursor_id, limit_i64],
                    map_message_row,
                )?;
                collect_rows(rows)?
            }
            (Some(cursor_ts), None) => {
                let sql = format!(
                    "SELECT {MESSAGE_COLUMNS} FROM messages \
                     WHERE thread_id = ?1 AND thread_type = ?2 AND is_deleted = 0 AND ts < ?3 \
                     ORDER BY ts DESC, id DESC LIMIT ?4"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(
                    params![thread_id, thread_type, cursor_ts, limit_i64],
                    map_message_row,
                )?;
                collect_rows(rows)?
            }
            (None, _) => {
                let sql = format!(
                    "SELECT {MESSAGE_COLUMNS} FROM messages \
                     WHERE thread_id = ?1 AND thread_type = ?2 AND is_deleted = 0 \
                     ORDER BY ts DESC, id DESC LIMIT ?3"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows =
                    stmt.query_map(params![thread_id, thread_type, limit_i64], map_message_row)?;
                collect_rows(rows)?
            }
        };

        messages.reverse();
        Ok(messages)
    }

    /// Fetches up to `limit` non-deleted messages strictly after `(after_ts, after_id)`
    /// in chronological ascending order for forward cursor-based pagination.
    pub fn list_messages_after_cursor(
        &self,
        thread_id: &str,
        thread_type: i32,
        after_ts: i64,
        after_id: i64,
        limit: usize,
    ) -> Result<Vec<DbMessage>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages \
             WHERE thread_id = ?1 AND thread_type = ?2 AND is_deleted = 0 \
               AND (ts > ?3 OR (ts = ?3 AND id > ?4)) \
             ORDER BY ts ASC, id ASC LIMIT ?5"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(
            params![thread_id, thread_type, after_ts, after_id, limit_i64],
            map_message_row,
        )?;
        collect_rows(rows)
    }

    /// Loads `half_window` non-deleted messages before, the target message matching `target_msg_id`,
    /// and `half_window` messages after it in chronological ascending order.
    pub fn get_messages_around(
        &self,
        thread_id: &str,
        thread_type: i32,
        target_msg_id: &str,
        half_window: usize,
    ) -> Result<Vec<DbMessage>> {
        let trimmed = normalize_message_id(target_msg_id);
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.lock()?;
        let target_sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages \
             WHERE thread_id = ?1 AND thread_type = ?2 AND is_deleted = 0 \
               AND (msg_id = ?3 OR cli_msg_id = ?3) \
             ORDER BY ts DESC, id DESC LIMIT 1"
        );
        let Some(target) = conn
            .query_row(&target_sql, params![thread_id, thread_type, trimmed], map_message_row)
            .optional()?
        else {
            return Ok(Vec::new());
        };

        if half_window == 0 {
            return Ok(vec![target]);
        }
        let half_i64 = i64::try_from(half_window).unwrap_or(i64::MAX);

        let before_sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages \
             WHERE thread_id = ?1 AND thread_type = ?2 AND is_deleted = 0 \
               AND (ts < ?3 OR (ts = ?3 AND id < ?4)) \
             ORDER BY ts DESC, id DESC LIMIT ?5"
        );
        let mut before_stmt = conn.prepare(&before_sql)?;
        let before_rows = before_stmt.query_map(
            params![thread_id, thread_type, target.ts, target.id, half_i64],
            map_message_row,
        )?;
        let mut before = collect_rows(before_rows)?;
        before.reverse();

        let after_sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages \
             WHERE thread_id = ?1 AND thread_type = ?2 AND is_deleted = 0 \
               AND (ts > ?3 OR (ts = ?3 AND id > ?4)) \
             ORDER BY ts ASC, id ASC LIMIT ?5"
        );
        let mut after_stmt = conn.prepare(&after_sql)?;
        let after_rows = after_stmt.query_map(
            params![thread_id, thread_type, target.ts, target.id, half_i64],
            map_message_row,
        )?;
        let after = collect_rows(after_rows)?;

        let mut out = Vec::with_capacity(before.len() + 1 + after.len());
        out.extend(before);
        out.push(target);
        out.extend(after);
        Ok(out)
    }

    /// Fetches a single message matching either `msg_id` or `cli_msg_id` within a thread.
    pub fn get_message(
        &self,
        thread_id: &str,
        thread_type: i32,
        msg_id: &str,
        cli_msg_id: &str,
    ) -> Result<Option<DbMessage>> {
        let msg_id = normalize_message_id(msg_id);
        let cli_msg_id = normalize_message_id(cli_msg_id);
        if msg_id.is_empty() && cli_msg_id.is_empty() {
            return Ok(None);
        }
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages \
             WHERE thread_id = ?1 AND thread_type = ?2 \
               AND ((?3 != '' AND msg_id = ?3) OR (?4 != '' AND cli_msg_id = ?4)) \
             LIMIT 1"
        );
        let msg = conn
            .query_row(&sql, params![thread_id, thread_type, msg_id, cli_msg_id], map_message_row)
            .optional()?;
        Ok(msg)
    }

    /// Returns the oldest non-deleted, non-empty/non-zero server `msg_id` for a thread (`ORDER BY ts ASC, id ASC LIMIT 1`).
    pub fn get_oldest_message_id(
        &self,
        thread_id: &str,
        thread_type: i32,
    ) -> Result<Option<String>> {
        let conn = self.lock()?;
        let msg_id = conn
            .query_row(
                "SELECT msg_id FROM messages \
                 WHERE thread_id = ?1 AND thread_type = ?2 AND is_deleted = 0 AND msg_id != '' AND msg_id != '0' \
                 ORDER BY ts ASC, id ASC LIMIT 1",
                params![thread_id, thread_type],
                |row| row.get(0),
            )
            .optional()?;
        Ok(msg_id)
    }

    /// Returns the newest non-deleted, non-empty/non-zero server `msg_id` for a thread (`ORDER BY ts DESC, id DESC LIMIT 1`).
    pub fn get_newest_message_id(
        &self,
        thread_id: &str,
        thread_type: i32,
    ) -> Result<Option<String>> {
        let conn = self.lock()?;
        let msg_id = conn
            .query_row(
                "SELECT msg_id FROM messages \
                 WHERE thread_id = ?1 AND thread_type = ?2 AND is_deleted = 0 AND msg_id != '' AND msg_id != '0' \
                 ORDER BY ts DESC, id DESC LIMIT 1",
                params![thread_id, thread_type],
                |row| row.get(0),
            )
            .optional()?;
        Ok(msg_id)
    }

    /// Returns the newest non-deleted, non-empty/non-zero server `msg_id` for a thread,
    /// excluding singleton preload preview rows (`raw_cmd = 122`).
    pub fn get_newest_continuous_message_id(
        &self,
        thread_id: &str,
        thread_type: i32,
    ) -> Result<Option<String>> {
        let conn = self.lock()?;
        let msg_id = conn
            .query_row(
                "SELECT msg_id FROM messages \
                 WHERE thread_id = ?1 AND thread_type = ?2 AND is_deleted = 0 \
                   AND msg_id != '' AND msg_id != '0' AND COALESCE(raw_cmd, 0) != 122 \
                 ORDER BY ts DESC, id DESC LIMIT 1",
                params![thread_id, thread_type],
                |row| row.get(0),
            )
            .optional()?;
        Ok(msg_id)
    }

    /// Returns up to `limit` oldest non-deleted, non-empty/non-zero server `msg_id` values for a thread (`ORDER BY ts ASC, id ASC`).
    pub fn get_oldest_message_ids(
        &self,
        thread_id: &str,
        thread_type: i32,
        limit: usize,
    ) -> Result<Vec<String>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let conn = self.lock()?;
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = conn.prepare(
            "SELECT msg_id FROM messages \
             WHERE thread_id = ?1 AND thread_type = ?2 AND is_deleted = 0 \
               AND msg_id != '' AND msg_id != '0' \
             ORDER BY ts ASC, id ASC LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![thread_id, thread_type, limit_i64], |row| row.get(0))?;
        collect_rows(rows)
    }

    /// Returns the oldest positive message timestamp (`ts > 0`) and non-deleted message count for a thread.
    pub fn get_oldest_message_ts_and_count(
        &self,
        thread_id: &str,
        thread_type: i32,
    ) -> Result<(Option<i64>, usize)> {
        let conn = self.lock()?;
        let (oldest_ts, cnt): (Option<i64>, i64) = conn.query_row(
            "SELECT MIN(CASE WHEN ts > 0 THEN ts END), COUNT(*) \
             FROM messages \
             WHERE thread_id = ?1 AND thread_type = ?2 AND is_deleted = 0",
            params![thread_id, thread_type],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok((oldest_ts, usize::try_from(cnt.max(0)).unwrap_or(0)))
    }

    /// Returns the newest message timestamp (`MAX(ts)`) for a thread among non-deleted,
    /// non-preload (`raw_cmd != 122`) messages, or `None` when none match.
    pub fn get_latest_non_preview_message_ts(
        &self,
        thread_id: &str,
        thread_type: i32,
    ) -> Result<Option<i64>> {
        if thread_id.trim().is_empty() {
            return Ok(None);
        }
        let conn = self.lock()?;
        let max_ts: Option<i64> = conn.query_row(
            "SELECT MAX(ts) FROM messages \
             WHERE thread_id = ?1 AND thread_type = ?2 AND is_deleted = 0 AND raw_cmd != 122",
            params![thread_id, thread_type],
            |row| row.get(0),
        )?;
        Ok(max_ts)
    }

    /// Returns the oldest non-deleted, non-empty/non-zero ASCII-numeric server `msg_id` for a thread (`ORDER BY ts ASC, id ASC LIMIT 1`).
    pub fn get_oldest_numeric_message_id(
        &self,
        thread_id: &str,
        thread_type: i32,
    ) -> Result<Option<String>> {
        Ok(self
            .query_numeric_message_ids(thread_id, thread_type, false, true, 1)?
            .into_iter()
            .next())
    }

    /// Returns the newest non-deleted, non-empty/non-zero ASCII-numeric server `msg_id` for a thread (`ORDER BY ts DESC, id DESC LIMIT 1`).
    pub fn get_newest_numeric_message_id(
        &self,
        thread_id: &str,
        thread_type: i32,
    ) -> Result<Option<String>> {
        Ok(self
            .query_numeric_message_ids(thread_id, thread_type, false, false, 1)?
            .into_iter()
            .next())
    }

    /// Returns the newest non-deleted, non-empty/non-zero ASCII-numeric server `msg_id` for a thread,
    /// excluding singleton preload preview rows (`raw_cmd = 122`).
    pub fn get_newest_continuous_numeric_message_id(
        &self,
        thread_id: &str,
        thread_type: i32,
    ) -> Result<Option<String>> {
        Ok(self
            .query_numeric_message_ids(thread_id, thread_type, true, false, 1)?
            .into_iter()
            .next())
    }

    /// Returns up to `limit` oldest non-deleted, non-empty/non-zero ASCII-numeric server `msg_id` values for a thread (`ORDER BY ts ASC, id ASC`).
    pub fn get_oldest_numeric_message_ids(
        &self,
        thread_id: &str,
        thread_type: i32,
        limit: usize,
    ) -> Result<Vec<String>> {
        self.query_numeric_message_ids(thread_id, thread_type, false, true, limit)
    }

    fn query_numeric_message_ids(
        &self,
        thread_id: &str,
        thread_type: i32,
        exclude_preload: bool,
        ascending: bool,
        limit: usize,
    ) -> Result<Vec<String>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let conn = self.lock()?;
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let preload_filter = if exclude_preload {
            " AND COALESCE(raw_cmd, 0) != 122"
        } else {
            ""
        };
        let order = if ascending { "ASC" } else { "DESC" };
        let sql = format!(
            "SELECT msg_id FROM messages \
             WHERE thread_id = ?1 AND thread_type = ?2 AND is_deleted = 0 \
               AND msg_id != '' AND msg_id != '0' AND msg_id NOT GLOB '*[^0-9]*'{preload_filter} \
             ORDER BY ts {order}, id {order} LIMIT ?3"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![thread_id, thread_type, limit_i64], |row| row.get(0))?;
        collect_rows(rows)
    }

    /// Searches non-deleted, non-recalled messages inside a thread using diacritics-insensitive folding, newest first.
    pub fn search_messages_in_thread(
        &self,
        thread_id: &str,
        thread_type: i32,
        query: &str,
        limit: usize,
    ) -> Result<Vec<DbMessage>> {
        self.search_messages_in_thread_filtered(thread_id, thread_type, query, None, limit)
    }

    /// Searches non-deleted, non-recalled messages inside a thread with optional `uid_from == sender_uid` filter, newest first.
    /// Supports empty `query` when `sender_uid` is `Some(...)` to list all messages from a specific sender.
    pub fn search_messages_in_thread_filtered(
        &self,
        thread_id: &str,
        thread_type: i32,
        query: &str,
        sender_uid: Option<&str>,
        limit: usize,
    ) -> Result<Vec<DbMessage>> {
        self.search_messages_fts(
            Some((thread_id, thread_type)),
            &MessageSearchFilter {
                query,
                sender_uid,
                from_ts: None,
                to_ts: None,
                media_category: None,
                exclude_hidden: false,
                limit,
            },
        )
    }

    /// Searches non-deleted, non-recalled messages using FTS5 (`messages_fts`) with metadata filters,
    /// falling back to bounded SQL scan for single-character or punctuation-only queries.
    pub fn search_messages_fts(
        &self,
        thread: Option<(&str, i32)>,
        filter: &MessageSearchFilter<'_>,
    ) -> Result<Vec<DbMessage>> {
        if filter.limit == 0 {
            return Ok(Vec::new());
        }

        let folded_query = fold_vietnamese(filter.query.trim());
        let sender = filter.sender_uid.map(str::trim).filter(|s| !s.is_empty());
        let category = filter
            .media_category
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"));

        if folded_query.is_empty()
            && sender.is_none()
            && filter.from_ts.is_none()
            && filter.to_ts.is_none()
            && category.is_none()
        {
            return Ok(Vec::new());
        }

        let media_clause = match category {
            None => "",
            Some(cat) if cat.eq_ignore_ascii_case("text") => {
                "AND LOWER(m.msg_type) IN ('webchat', 'chat.text', 'chat.mention', 'chat.quote', '') "
            }
            Some(cat) if cat.eq_ignore_ascii_case("image") => {
                "AND (m.msg_type LIKE '%photo%' OR m.msg_type LIKE '%gif%') "
            }
            Some(cat) if cat.eq_ignore_ascii_case("video") => "AND m.msg_type LIKE '%video%' ",
            Some(cat) if cat.eq_ignore_ascii_case("file") => {
                "AND (m.msg_type LIKE '%file%' OR m.msg_type LIKE '%share.file%') "
            }
            Some(cat) if cat.eq_ignore_ascii_case("link") => {
                "AND LOWER(m.msg_type) NOT IN ('chat.voice', 'chat.sticker', 'chat.delete', 'chat.delete.everyone', 'chat.ecard', 'group.event', 'chat.photo', 'chat.video.msg', 'chat.gif', 'share.file') \
                 AND ( \
                     LOWER(m.msg_type) IN ('chat.webcontent', 'chat.webcontent.v2', 'chat.link') \
                     OR LOWER(m.msg_type) LIKE '%link%' \
                     OR ( \
                         LOWER(m.msg_type) = 'chat.recommended' \
                         AND instr(lower(m.content_json), 'recommened.user') = 0 \
                         AND instr(lower(m.content_json), 'recommender.user') = 0 \
                         AND instr(lower(m.content_json), 'recommened.userinfo') = 0 \
                         AND instr(lower(m.content_json), 'recommender.userinfo') = 0 \
                         AND instr(lower(m.content_json), 'recommened.group') = 0 \
                         AND instr(lower(m.content_json), 'recommender.group') = 0 \
                         AND instr(lower(m.content_json), 'recommened.sticker') = 0 \
                         AND ( \
                             instr(lower(m.content_json), 'http://') > 0 \
                             OR instr(lower(m.content_json), 'https://') > 0 \
                             OR instr(lower(m.content_text), 'http://') > 0 \
                             OR instr(lower(m.content_text), 'https://') > 0 \
                         ) \
                     ) \
                     OR ( \
                         LOWER(m.msg_type) != 'chat.recommended' \
                         AND ( \
                             instr(lower(m.content_json), 'http://') > 0 \
                             OR instr(lower(m.content_json), 'https://') > 0 \
                             OR instr(lower(m.content_text), 'http://') > 0 \
                             OR instr(lower(m.content_text), 'https://') > 0 \
                         ) \
                     ) \
                 ) "
            }
            Some(cat) if cat.eq_ignore_ascii_case("voice") => "AND m.msg_type LIKE '%voice%' ",
            Some(_) => return Ok(Vec::new()),
        };

        let mut conditions = String::from(
            "m.is_deleted = 0 AND m.is_recalled = 0 \
             AND m.msg_type NOT IN ('chat.delete', 'chat.delete.everyone') ",
        );
        let mut params_vec: Vec<rusqlite::types::Value> = Vec::new();

        let fts_query = if folded_query.is_empty() {
            None
        } else {
            build_fts5_query(&folded_query)
        };

        if let Some((thread_id, ttype)) = thread {
            let p1 = params_vec.len() + 1;
            let p2 = params_vec.len() + 2;
            conditions.push_str(&format!("AND m.thread_id = ?{p1} AND m.thread_type = ?{p2} "));
            params_vec.push(rusqlite::types::Value::Text(thread_id.to_string()));
            params_vec.push(rusqlite::types::Value::Integer(i64::from(ttype)));
        }

        if let Some(uid) = sender {
            let p = params_vec.len() + 1;
            conditions.push_str(&format!("AND m.uid_from = ?{p} "));
            params_vec.push(rusqlite::types::Value::Text(uid.to_string()));
        }

        if let Some(from_ts) = filter.from_ts {
            let p = params_vec.len() + 1;
            conditions.push_str(&format!("AND m.ts >= ?{p} "));
            params_vec.push(rusqlite::types::Value::Integer(from_ts));
        }

        if let Some(to_ts) = filter.to_ts {
            let p = params_vec.len() + 1;
            conditions.push_str(&format!("AND m.ts <= ?{p} "));
            params_vec.push(rusqlite::types::Value::Integer(to_ts));
        }

        conditions.push_str(media_clause);

        if filter.exclude_hidden {
            conditions.push_str(
                "AND NOT EXISTS ( \
                    SELECT 1 FROM conversations c \
                    WHERE c.thread_id = m.thread_id \
                      AND c.thread_type = m.thread_type \
                      AND c.is_hidden != 0 \
                ) ",
            );
        }

        let conn = self.lock()?;
        if folded_query.is_empty() {
            let limit_param = params_vec.len() + 1;
            params_vec.push(rusqlite::types::Value::Integer(
                i64::try_from(filter.limit).unwrap_or(i64::MAX),
            ));
            let sql = format!(
                "SELECT {MESSAGE_COLUMNS_M} FROM messages m \
                 WHERE {conditions}\
                 ORDER BY m.ts DESC, m.id DESC LIMIT ?{limit_param}"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(params_vec), map_message_row)?;
            return collect_rows(rows);
        }

        let mut fts_results = Vec::new();
        if let Some(ref fq) = fts_query {
            let mut fts_params = params_vec.clone();
            let fts_param = fts_params.len() + 1;
            fts_params.push(rusqlite::types::Value::Text(fq.clone()));
            let sql = format!(
                "SELECT {MESSAGE_COLUMNS_M}, m.cloud_tag \
                 FROM messages_fts f \
                 JOIN messages m ON m.id = f.rowid \
                 WHERE messages_fts MATCH ?{fts_param} AND {conditions}\
                 ORDER BY m.ts DESC, m.id DESC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(fts_params), map_backup_message_row)?;
            fts_results = collect_matching_search_messages(rows, &folded_query, filter.limit)?;
            if fts_results.len() >= filter.limit {
                return Ok(fts_results);
            }
        }

        let limit_param = params_vec.len() + 1;
        params_vec.push(rusqlite::types::Value::Integer(MAX_SEARCH_SCAN));
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS_M}, m.cloud_tag FROM messages m \
             WHERE {conditions}\
             ORDER BY m.ts DESC, m.id DESC LIMIT ?{limit_param}"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(params_vec), map_backup_message_row)?;
        let scan_results = collect_matching_search_messages(rows, &folded_query, filter.limit)?;
        if fts_results.is_empty() {
            return Ok(scan_results);
        }

        let mut seen_ids: HashSet<i64> = fts_results.iter().map(|m| m.id).collect();
        for msg in scan_results {
            if seen_ids.insert(msg.id) {
                fts_results.push(msg);
            }
        }
        fts_results.sort_by(|a, b| b.ts.cmp(&a.ts).then_with(|| b.id.cmp(&a.id)));
        fts_results.truncate(filter.limit);
        Ok(fts_results)
    }

    /// Queries non-deleted, non-recalled media, file, or link messages in a thread, newest first.
    pub fn get_thread_media_messages(
        &self,
        thread_id: &str,
        thread_type: i32,
        limit: usize,
    ) -> Result<Vec<DbMessage>> {
        self.get_thread_media_messages_filtered(thread_id, thread_type, None, limit, 0)
    }

    /// Queries non-deleted, non-recalled thread media/file/link messages with optional category filter and pagination.
    pub fn get_thread_media_messages_filtered(
        &self,
        thread_id: &str,
        thread_type: i32,
        media_filter: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<DbMessage>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let requested_kind = media_filter.map(str::trim).filter(|s| !s.is_empty());
        if let Some(kind) = requested_kind
            && !matches!(kind, "media" | "file" | "link")
        {
            return Ok(Vec::new());
        }

        let conn = self.lock()?;
        let type_clause = match requested_kind {
            Some("media") => "AND msg_type IN ('chat.photo', 'chat.video.msg', 'chat.gif')",
            Some("file") => "AND msg_type = 'share.file'",
            _ => {
                "AND msg_type NOT IN ('chat.voice', 'chat.sticker', 'chat.delete', 'chat.delete.everyone', 'chat.ecard', 'group.event') \
                 AND ( \
                     msg_type IN ('chat.photo', 'chat.video.msg', 'chat.gif', 'share.file', 'chat.webcontent', 'chat.webcontent.v2', 'chat.recommended', 'chat.link') \
                     OR instr(lower(content_json), 'http://') > 0 \
                     OR instr(lower(content_json), 'https://') > 0 \
                     OR instr(lower(content_json), '\"href\"') > 0 \
                     OR instr(lower(content_json), '\"url\"') > 0 \
                     OR instr(lower(content_json), '\\\"href\\\"') > 0 \
                     OR instr(lower(content_json), '\\\"url\\\"') > 0 \
                 )"
            }
        };
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages \
             WHERE thread_id = ?1 AND thread_type = ?2 \
               AND is_deleted = 0 AND is_recalled = 0 \
               {type_clause} \
             ORDER BY ts DESC, id DESC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![thread_id, thread_type], map_message_row)?;

        let mut out = Vec::with_capacity(limit.min(128));
        let mut skipped = 0usize;
        for row in rows {
            let msg = row?;
            let Some(kind) = classify_thread_media_msg(&msg) else {
                continue;
            };
            if let Some(filter_kind) = requested_kind
                && kind != filter_kind
            {
                continue;
            }
            if skipped < offset {
                skipped += 1;
                continue;
            }
            out.push(msg);
            if out.len() >= limit {
                break;
            }
        }
        Ok(out)
    }

    /// Lists non-deleted, non-recalled voice messages (`chat.voice`) in a thread ordered newest first.
    pub fn list_thread_voice_messages(
        &self,
        thread_id: &str,
        thread_type: i32,
        limit: usize,
    ) -> Result<Vec<DbMessage>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages \
             WHERE thread_id = ?1 AND thread_type = ?2 \
               AND msg_type = 'chat.voice' \
               AND is_deleted = 0 AND is_recalled = 0 \
             ORDER BY ts DESC, id DESC LIMIT ?3"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![thread_id, thread_type, limit_i64], map_message_row)?;
        collect_rows(rows)
    }

    /// Searches non-deleted, non-recalled messages across all conversations using diacritics-insensitive folding, newest first.
    pub fn search_all_messages(&self, query: &str, limit: usize) -> Result<Vec<DbMessage>> {
        self.search_all_messages_filtered(query, limit, false)
    }

    /// Searches non-deleted, non-recalled messages across conversations, optionally excluding hidden threads before `limit`.
    pub fn search_all_messages_filtered(
        &self,
        query: &str,
        limit: usize,
        exclude_hidden: bool,
    ) -> Result<Vec<DbMessage>> {
        self.search_messages_fts(
            None,
            &MessageSearchFilter {
                query,
                sender_uid: None,
                from_ts: None,
                to_ts: None,
                media_category: None,
                exclude_hidden,
                limit,
            },
        )
    }

    /// Replaces any existing reaction entries from `uid` on the target message(s) with `new_icon` (or removes if `None`).
    pub fn replace_user_reaction(
        &self,
        thread_id: &str,
        thread_type: i32,
        msg_id: &str,
        cli_msg_id: &str,
        uid: &str,
        new_icon: Option<&str>,
    ) -> Result<()> {
        let msg_id = normalize_message_id(msg_id);
        let cli_msg_id = normalize_message_id(cli_msg_id);
        if (msg_id.is_empty() && cli_msg_id.is_empty()) || uid.trim().is_empty() {
            return Ok(());
        }

        let mut conn = self.lock()?;
        let tx = conn.transaction()?;

        let rows: Vec<(i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, reactions_json FROM messages \
                 WHERE thread_id = ?1 AND thread_type = ?2 \
                   AND ((?3 != '' AND msg_id = ?3) OR (?4 != '' AND cli_msg_id = ?4))",
            )?;
            let mapped = stmt.query_map(
                params![thread_id, thread_type, msg_id, cli_msg_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            collect_rows(mapped)?
        };

        if rows.is_empty() {
            return Ok(());
        }

        let ts = now_millis();
        {
            let mut update_stmt =
                tx.prepare("UPDATE messages SET reactions_json = ?1 WHERE id = ?2")?;
            for (row_id, reactions_json) in rows {
                let mut entries: Vec<serde_json::Value> = if reactions_json.trim().is_empty() {
                    Vec::new()
                } else {
                    serde_json::from_str(&reactions_json)?
                };

                entries.retain(|entry| entry.get("uid").and_then(|v| v.as_str()) != Some(uid));
                if let Some(icon) = new_icon.filter(|s| !s.trim().is_empty()) {
                    entries.push(serde_json::json!({
                        "uid": uid,
                        "icon": icon,
                        "ts": ts,
                    }));
                }

                let updated_json = serde_json::to_string(&entries)?;
                update_stmt.execute(params![updated_json, row_id])?;
            }
        }

        tx.commit()?;
        Ok(())
    }

    /// Safely merges or removes a reaction inside `messages.reactions_json`.
    pub fn apply_reaction(
        &self,
        thread_id: &str,
        thread_type: i32,
        target_msg_id: &str,
        target_cli_msg_id: &str,
        reaction: DbReaction,
    ) -> Result<bool> {
        self.apply_reaction_with_mode(
            thread_id,
            thread_type,
            target_msg_id,
            target_cli_msg_id,
            reaction,
            false,
        )
    }

    /// Merges a historical reaction into `messages.reactions_json` while preserving stacked counts.
    pub fn apply_historical_reaction(
        &self,
        thread_id: &str,
        thread_type: i32,
        msg_id: &str,
        cli_msg_id: &str,
        reaction: DbReaction,
    ) -> Result<bool> {
        self.apply_reaction_with_mode(thread_id, thread_type, msg_id, cli_msg_id, reaction, true)
    }

    fn apply_reaction_with_mode(
        &self,
        thread_id: &str,
        thread_type: i32,
        target_msg_id: &str,
        target_cli_msg_id: &str,
        reaction: DbReaction,
        preserve_max_count: bool,
    ) -> Result<bool> {
        let target_msg_id = normalize_message_id(target_msg_id);
        let target_cli_msg_id = normalize_message_id(target_cli_msg_id);
        if target_msg_id.is_empty() && target_cli_msg_id.is_empty() {
            return Ok(false);
        }

        let mut conn = self.lock()?;
        let tx = conn.transaction()?;

        let found: Option<(i64, String)> = tx
            .query_row(
                "SELECT id, reactions_json FROM messages \
                 WHERE thread_id = ?1 AND thread_type = ?2 \
                   AND ((?3 != '' AND msg_id = ?3) OR (?4 != '' AND cli_msg_id = ?4)) \
                 LIMIT 1",
                params![thread_id, thread_type, target_msg_id, target_cli_msg_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;

        let Some((row_id, reactions_json)) = found else {
            return Ok(false);
        };

        let mut reactions: Vec<DbReaction> = if reactions_json.trim().is_empty() {
            Vec::new()
        } else {
            serde_json::from_str(&reactions_json)?
        };

        merge_reaction(&mut reactions, reaction, preserve_max_count);
        let updated_json = serde_json::to_string(&reactions)?;

        tx.execute(
            "UPDATE messages SET reactions_json = ?1 WHERE id = ?2",
            params![updated_json, row_id],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Atomically updates stacked reactions for `(uid, icon)` inside `messages.reactions_json`.
    ///
    /// When `delta < 0`, removes `uid`'s reaction for `icon` (or all reactions from `uid` if `icon` is empty).
    /// When `delta > 0`, increments the matching `(uid, icon)` (or `(uid, r_type)` when icon is omitted) entry's
    /// `count` by `delta`, or inserts a new `DbReaction` with `count = delta`. Returns the updated `reactions_json`.
    #[allow(clippy::too_many_arguments)]
    pub fn increment_user_reaction(
        &self,
        thread_id: &str,
        thread_type: i32,
        msg_id: &str,
        uid: &str,
        icon: &str,
        r_type: i32,
        delta: i32,
    ) -> Result<String> {
        let msg_id = normalize_message_id(msg_id);
        if thread_id.trim().is_empty() || msg_id.is_empty() || uid.trim().is_empty() {
            return Ok("[]".to_string());
        }

        let mut conn = self.lock()?;
        let tx = conn.transaction()?;

        let found: Option<(i64, String)> = tx
            .query_row(
                "SELECT id, reactions_json FROM messages \
                 WHERE thread_id = ?1 AND thread_type = ?2 \
                   AND (msg_id = ?3 OR cli_msg_id = ?3) \
                 ORDER BY ts DESC, id DESC LIMIT 1",
                params![thread_id, thread_type, msg_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;

        let Some((row_id, reactions_json)) = found else {
            return Ok("[]".to_string());
        };

        let mut reactions: Vec<DbReaction> = if reactions_json.trim().is_empty() {
            Vec::new()
        } else {
            serde_json::from_str(&reactions_json)?
        };

        if delta == 0 {
            return Ok(serde_json::to_string(&reactions)?);
        }

        if delta < 0 {
            if icon.trim().is_empty() {
                reactions.retain(|r| r.uid != uid);
            } else {
                reactions.retain(|r| !(r.uid == uid && r.icon == icon));
            }
        } else {
            let ts = now_millis();
            let pos = reactions
                .iter()
                .position(|r| r.uid == uid && !icon.is_empty() && r.icon == icon)
                .or_else(|| {
                    reactions.iter().position(|r| {
                        r.uid == uid
                            && r_type >= 0
                            && r.r_type == r_type
                            && (icon.is_empty() || r.icon.is_empty())
                    })
                });
            if let Some(idx) = pos {
                let entry = &mut reactions[idx];
                entry.count = entry.count.max(0).saturating_add(delta);
                if !icon.is_empty() {
                    entry.icon = icon.to_string();
                }
                if r_type >= 0 {
                    entry.r_type = r_type;
                }
                entry.ts = ts;
            } else {
                reactions.push(DbReaction {
                    uid: uid.to_string(),
                    icon: icon.to_string(),
                    r_type,
                    count: delta,
                    ts,
                });
            }
        }

        let updated_json = serde_json::to_string(&reactions)?;
        tx.execute(
            "UPDATE messages SET reactions_json = ?1 WHERE id = ?2",
            params![updated_json, row_id],
        )?;
        tx.commit()?;
        Ok(updated_json)
    }

    /// Merges `seen_uids` into `extra_json["seenUids"]` and `deliver_uids` into
    /// `extra_json["deliverUids"]` for a matched message row. Returns `Ok(true)` if the row
    /// exists in SQLite (even when no new UIDs were added), or `Ok(false)` if not found or no
    /// non-empty IDs/UIDs were provided.
    pub fn merge_message_receipt_uids(
        &self,
        thread_id: &str,
        thread_type: i32,
        msg_id: &str,
        cli_msg_id: &str,
        seen_uids: &[String],
        deliver_uids: &[String],
    ) -> Result<bool> {
        let msg_id = normalize_message_id(msg_id);
        let cli_msg_id = normalize_message_id(cli_msg_id);
        if msg_id.is_empty() && cli_msg_id.is_empty() {
            return Ok(false);
        }
        let incoming_seen: Vec<&str> = seen_uids
            .iter()
            .map(|u| u.trim())
            .filter(|u| !u.is_empty())
            .collect();
        let incoming_deliver: Vec<&str> = deliver_uids
            .iter()
            .map(|u| u.trim())
            .filter(|u| !u.is_empty())
            .collect();
        if incoming_seen.is_empty() && incoming_deliver.is_empty() {
            return Ok(false);
        }

        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let found: Option<(i64, String)> = tx
            .query_row(
                "SELECT id, extra_json FROM messages \
                 WHERE thread_id = ?1 AND thread_type = ?2 \
                   AND ((?3 != '' AND (msg_id = ?3 OR cli_msg_id = ?3)) OR (?4 != '' AND cli_msg_id = ?4)) \
                 ORDER BY ts DESC, id DESC LIMIT 1",
                params![thread_id, thread_type, msg_id, cli_msg_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;

        let Some((row_id, extra_json)) = found else {
            return Ok(false);
        };

        let mut map = match serde_json::from_str::<serde_json::Value>(&extra_json) {
            Ok(serde_json::Value::Object(m)) => m,
            _ => serde_json::Map::new(),
        };

        if !incoming_seen.is_empty() {
            let existing_seen = map.get("seenUids").cloned();
            merge_uid_json_key(
                &mut map,
                "seenUids",
                existing_seen.as_ref(),
                None,
                &incoming_seen,
            );
        }
        if !incoming_deliver.is_empty() {
            let existing_deliver = map.get("deliverUids").cloned();
            merge_uid_json_key(
                &mut map,
                "deliverUids",
                existing_deliver.as_ref(),
                None,
                &incoming_deliver,
            );
        }

        let updated = serde_json::Value::Object(map).to_string();
        if updated != extra_json {
            tx.execute(
                "UPDATE messages SET extra_json = ?1 WHERE id = ?2",
                params![updated, row_id],
            )?;
            tx.commit()?;
        }
        Ok(true)
    }

    /// Merges `seen_uids` into `extra_json["seenUids"]` without clobbering other `extra_json` keys.
    pub fn merge_message_seen_uids(
        &self,
        thread_id: &str,
        thread_type: i32,
        msg_id: &str,
        cli_msg_id: &str,
        seen_uids: &[String],
    ) -> Result<()> {
        self.merge_message_receipt_uids(
            thread_id,
            thread_type,
            msg_id,
            cli_msg_id,
            seen_uids,
            &[],
        )
        .map(|_| ())
    }

    /// Marks a message as recalled (`is_recalled = 1`) and refreshes conversation preview when needed.
    pub fn mark_recalled(
        &self,
        thread_id: &str,
        thread_type: i32,
        msg_id: &str,
        cli_msg_id: &str,
    ) -> Result<bool> {
        self.set_message_flag("is_recalled", thread_id, thread_type, msg_id, cli_msg_id)
    }

    /// Marks a message as locally deleted (`is_deleted = 1`) and refreshes conversation preview when needed.
    pub fn mark_deleted(
        &self,
        thread_id: &str,
        thread_type: i32,
        msg_id: &str,
        cli_msg_id: &str,
    ) -> Result<bool> {
        self.set_message_flag("is_deleted", thread_id, thread_type, msg_id, cli_msg_id)
    }

    /// Marks matching message(s) as locally deleted (`is_deleted = 1`) by `global_msg_id` or `cli_msg_id`
    /// and refreshes conversation preview when the latest message was affected.
    pub fn mark_deleted_by_ids(
        &self,
        thread_id: &str,
        thread_type: i32,
        global_msg_id: &str,
        cli_msg_id: &str,
    ) -> Result<bool> {
        self.set_message_flag("is_deleted", thread_id, thread_type, global_msg_id, cli_msg_id)
    }

    /// Sets `is_starred` on a message matching `msg_id` or `cli_msg_id` within a thread.
    pub fn set_message_starred(
        &self,
        thread_id: &str,
        thread_type: i32,
        msg_id: &str,
        cli_msg_id: &str,
        starred: bool,
    ) -> Result<bool> {
        let msg_id = normalize_message_id(msg_id);
        let cli_msg_id = normalize_message_id(cli_msg_id);
        if msg_id.is_empty() && cli_msg_id.is_empty() {
            return Ok(false);
        }
        let conn = self.lock()?;
        let changed = conn.execute(
            "UPDATE messages SET is_starred = ?5 \
             WHERE thread_id = ?1 AND thread_type = ?2 \
               AND ((?3 != '' AND msg_id = ?3) OR (?4 != '' AND cli_msg_id = ?4))",
            params![thread_id, thread_type, msg_id, cli_msg_id, i32::from(starred)],
        )?;
        Ok(changed > 0)
    }

    /// Lists starred non-deleted messages across all threads ordered newest first (`ts DESC`).
    pub fn list_starred_messages(&self, limit: usize) -> Result<Vec<DbMessage>> {
        self.list_starred_messages_filtered(false, limit)
    }

    /// Lists starred non-deleted messages across threads ordered newest first (`ts DESC`),
    /// optionally excluding hidden conversations (`is_hidden != 0`).
    pub fn list_starred_messages_filtered(
        &self,
        exclude_hidden: bool,
        limit: usize,
    ) -> Result<Vec<DbMessage>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let hidden_clause = if exclude_hidden {
            "AND NOT EXISTS ( \
                SELECT 1 FROM conversations c \
                WHERE c.thread_id = messages.thread_id \
                  AND c.thread_type = messages.thread_type \
                  AND c.is_hidden != 0 \
            ) "
        } else {
            ""
        };
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages \
             WHERE is_starred != 0 AND is_deleted = 0 {hidden_clause}\
             ORDER BY ts DESC, id DESC LIMIT ?1"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([limit_i64], map_message_row)?;
        collect_rows(rows)
    }

    /// Sets or clears `cloud_tag` on a message matching `msg_id` (or `cli_msg_id`) within `(thread_id, thread_type)`.
    pub fn set_message_cloud_tag(
        &self,
        thread_id: &str,
        thread_type: i32,
        msg_id: &str,
        tag: &str,
    ) -> Result<()> {
        let msg_id = normalize_message_id(msg_id);
        if thread_id.trim().is_empty() || msg_id.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        tx.execute(
            "UPDATE messages SET cloud_tag = ?4 \
             WHERE thread_id = ?1 AND thread_type = ?2 \
               AND (msg_id = ?3 OR cli_msg_id = ?3)",
            params![thread_id, thread_type, msg_id, tag.trim()],
        )?;
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS}, cloud_tag FROM messages \
             WHERE thread_id = ?1 AND thread_type = ?2 \
               AND (msg_id = ?3 OR cli_msg_id = ?3)"
        );
        let affected: Vec<BackupMessage> = {
            let mut stmt = tx.prepare(&sql)?;
            let rows = stmt.query_map(
                params![thread_id, thread_type, msg_id],
                map_backup_message_row,
            )?;
            collect_rows(rows)?
        };
        for item in affected {
            sync_message_fts_entry_tx(&tx, &item.message, &item.cloud_tag)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Lists distinct non-empty `cloud_tag` labels assigned to non-deleted messages.
    pub fn list_cloud_tags(&self) -> Result<Vec<String>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT DISTINCT cloud_tag FROM messages \
             WHERE cloud_tag != '' AND is_deleted = 0 \
             ORDER BY cloud_tag COLLATE NOCASE ASC",
        )?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        collect_rows(rows)
    }

    /// Maps each tagged non-deleted message's ID (`msg_id` when non-empty, otherwise `cli_msg_id`) to its `cloud_tag`.
    pub fn list_cloud_message_tags_map(&self) -> Result<HashMap<String, String>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT msg_id, cli_msg_id, cloud_tag FROM messages \
             WHERE cloud_tag != '' AND is_deleted = 0",
        )?;
        let mut rows = stmt.query([])?;
        let mut out = HashMap::new();
        while let Some(row) = rows.next()? {
            let msg_id: String = row.get(0)?;
            let cli_msg_id: String = row.get(1)?;
            let tag: String = row.get(2)?;
            let key = if !msg_id.is_empty() && msg_id != "0" {
                msg_id
            } else {
                cli_msg_id
            };
            if !key.is_empty() {
                out.insert(key, tag);
            }
        }
        Ok(out)
    }

    /// Sets or clears a Cloud custom tag on a media-store-only item (`media_store_tags_json` in `kv_meta`).
    pub fn set_media_store_cloud_tag(&self, item_id: &str, tag: Option<&str>) -> Result<()> {
        let id = item_id.trim();
        if id.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let mut tags: BTreeMap<String, String> =
            load_kv_json_tx(&tx, KV_MEDIA_STORE_TAGS)?.unwrap_or_default();
        match tag.map(str::trim).filter(|t| !t.is_empty()) {
            Some(clean_tag) => {
                tags.insert(id.to_string(), clean_tag.to_string());
            }
            None => {
                tags.remove(id);
            }
        }
        save_kv_map_or_delete_tx(&tx, KV_MEDIA_STORE_TAGS, &tags)?;
        tx.commit()?;
        Ok(())
    }

    /// Loads Cloud custom tag assignments for media-store-only items (`item_id -> tag`).
    pub fn load_media_store_cloud_tags(&self) -> Result<HashMap<String, String>> {
        Ok(self.load_kv_json(KV_MEDIA_STORE_TAGS)?.unwrap_or_default())
    }

    /// Deletes `tag` from `cloud_custom_tags` and strips it from any `messages` and
    /// `media_store_tags_json` entries referencing it, returning the remaining custom tags.
    pub fn delete_cloud_custom_tag(&self, tag: &str) -> Result<Vec<String>> {
        let target = tag.trim();
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;

        let existing_custom: Vec<String> =
            load_kv_json_tx(&tx, KV_CLOUD_CUSTOM_TAGS)?.unwrap_or_default();
        let remaining: Vec<String> = dedup_nonempty_strings(
            &existing_custom
                .into_iter()
                .filter(|t| target.is_empty() || t.trim() != target)
                .collect::<Vec<_>>(),
        );
        save_kv_json_tx(&tx, KV_CLOUD_CUSTOM_TAGS, &remaining)?;

        if !target.is_empty() {
            let affected_sql = format!(
                "SELECT {MESSAGE_COLUMNS}, cloud_tag FROM messages WHERE cloud_tag = ?1"
            );
            let affected: Vec<BackupMessage> = {
                let mut stmt = tx.prepare(&affected_sql)?;
                let rows = stmt.query_map([target], map_backup_message_row)?;
                collect_rows(rows)?
            };
            if !affected.is_empty() {
                tx.execute("UPDATE messages SET cloud_tag = '' WHERE cloud_tag = ?1", [target])?;
                for item in affected {
                    sync_message_fts_entry_tx(&tx, &item.message, "")?;
                }
            }

            if let Some(mut media_tags) =
                load_kv_json_tx::<BTreeMap<String, String>>(&tx, KV_MEDIA_STORE_TAGS)?
            {
                let before_len = media_tags.len();
                media_tags.retain(|_, v| v.trim() != target);
                if media_tags.len() != before_len {
                    save_kv_map_or_delete_tx(&tx, KV_MEDIA_STORE_TAGS, &media_tags)?;
                }
            }
        }

        tx.commit()?;
        Ok(remaining)
    }

    fn set_message_flag(
        &self,
        column: &str,
        thread_id: &str,
        thread_type: i32,
        msg_id: &str,
        cli_msg_id: &str,
    ) -> Result<bool> {
        let msg_id = normalize_message_id(msg_id);
        let cli_msg_id = normalize_message_id(cli_msg_id);
        if msg_id.is_empty() && cli_msg_id.is_empty() {
            return Ok(false);
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let changed =
            set_message_flag_tx(&tx, column, thread_id, thread_type, msg_id, cli_msg_id, true)?;
        tx.commit()?;
        Ok(changed)
    }

    /// Processes persisted `chat.delete` / `chat.delete.everyone` control rows, marks targets deleted,
    /// removes the raw control rows, refreshes affected conversation previews, and returns rows cleaned.
    pub fn cleanup_chat_delete_rows(&self) -> Result<usize> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let control_rows: Vec<(i64, String, i32, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, thread_id, thread_type, content_json FROM messages \
                 WHERE msg_type IN ('chat.delete', 'chat.delete.everyone') AND is_deleted = 0",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?;
            collect_rows(rows)?
        };

        if control_rows.is_empty() {
            return Ok(0);
        }

        let mut affected_threads: HashSet<(String, i32)> = HashSet::new();
        let mut cleaned = 0usize;
        {
            let mut del_stmt = tx.prepare("DELETE FROM messages WHERE id = ?1")?;
            for (row_id, thread_id, ttype, content_json) in control_rows {
                for (global_id, cli_id) in parse_chat_delete_targets(&content_json) {
                    set_message_flag_tx(
                        &tx,
                        "is_deleted",
                        &thread_id,
                        ttype,
                        &global_id,
                        &cli_id,
                        false,
                    )?;
                }
                cleaned += del_stmt.execute([row_id])?;
                affected_threads.insert((thread_id, ttype));
            }
        }

        for (thread_id, ttype) in affected_threads {
            refresh_conversation_last_preview_tx(&tx, &thread_id, ttype)?;
        }

        tx.commit()?;
        Ok(cleaned)
    }

    /// Marks disappearing messages whose millisecond `ts + ttl <= now_ms` as locally deleted (`is_deleted = 1`),
    /// removes corresponding `media_store_cache` entries, refreshes affected conversation previews
    /// inside the same transaction, and returns `(thread_id, thread_type, msg_id)`.
    pub fn purge_expired_ttl_messages(&self, now_ms: i64) -> Result<Vec<(String, i32, String)>> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;

        struct ExpiredTtlCandidate {
            row_id: i64,
            thread_id: String,
            ttype: i32,
            msg_id: String,
            cli_msg_id: String,
            content_json: String,
            ts: i64,
            ttl: i64,
        }

        let candidates: Vec<ExpiredTtlCandidate> = {
            let mut stmt = tx.prepare(
                "SELECT id, thread_id, thread_type, msg_id, cli_msg_id, content_json, ts, ttl \
                 FROM messages \
                 WHERE ttl > 0 AND is_deleted = 0 AND ts < ?1 \
                 ORDER BY ts ASC, id ASC",
            )?;
            let rows = stmt.query_map([now_ms], |row| {
                Ok(ExpiredTtlCandidate {
                    row_id: row.get(0)?,
                    thread_id: row.get(1)?,
                    ttype: row.get(2)?,
                    msg_id: row.get(3)?,
                    cli_msg_id: row.get(4)?,
                    content_json: row.get(5)?,
                    ts: row.get(6)?,
                    ttl: row.get(7)?,
                })
            })?;
            collect_rows(rows)?
        };

        let mut purged = Vec::new();
        let mut affected_threads: HashSet<(String, i32)> = HashSet::new();
        {
            let mut update_stmt = tx.prepare("UPDATE messages SET is_deleted = 1 WHERE id = ?1")?;
            let mut del_fts_stmt = tx.prepare("DELETE FROM messages_fts WHERE rowid = ?1")?;
            let mut del_media_by_id_stmt = tx.prepare(
                "DELETE FROM media_store_cache \
                 WHERE thread_id = ?1 AND thread_type = ?2 AND item_id = ?3",
            )?;
            let mut del_media_by_url_stmt = tx.prepare(
                "DELETE FROM media_store_cache \
                 WHERE thread_id = ?1 AND thread_type = ?2 AND url = ?3",
            )?;
            for c in candidates {
                if i128::from(c.ts) + i128::from(c.ttl) > i128::from(now_ms) {
                    continue;
                }
                update_stmt.execute([c.row_id])?;
                del_fts_stmt.execute([c.row_id])?;
                if !c.msg_id.is_empty() {
                    del_media_by_id_stmt.execute(params![c.thread_id, c.ttype, c.msg_id])?;
                }
                if !c.cli_msg_id.is_empty() && c.cli_msg_id != c.msg_id {
                    del_media_by_id_stmt.execute(params![c.thread_id, c.ttype, c.cli_msg_id])?;
                }
                for url in extract_content_urls(&c.content_json) {
                    del_media_by_url_stmt.execute(params![c.thread_id, c.ttype, url])?;
                }
                let effective_id = if !c.msg_id.is_empty() {
                    c.msg_id
                } else {
                    c.cli_msg_id
                };
                affected_threads.insert((c.thread_id.clone(), c.ttype));
                purged.push((c.thread_id, c.ttype, effective_id));
            }
        }

        if purged.is_empty() {
            return Ok(Vec::new());
        }

        for (thread_id, ttype) in affected_threads {
            refresh_conversation_last_preview_tx(&tx, &thread_id, ttype)?;
        }
        tx.commit()?;
        Ok(purged)
    }

    /// Marks any leftover `SENDING` (`0`) messages as `DELIVERY_FAILED` (`-1`).
    pub fn mark_orphaned_sending_messages_failed(&self) -> Result<usize> {
        let conn = self.lock()?;
        let changed = conn.execute(
            "UPDATE messages SET delivery_state = -1 WHERE delivery_state = 0",
            [],
        )?;
        Ok(changed)
    }

    /// Lists non-recalled, non-deleted messages in `DELIVERY_FAILED` (`-1`) state,
    /// ordered oldest first (`ts ASC, id ASC`).
    pub fn list_failed_messages(&self, limit: usize) -> Result<Vec<DbMessage>> {
        let clamped = i64::try_from(limit.clamp(1, 200)).unwrap_or(200);
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages \
             WHERE delivery_state = -1 AND is_recalled = 0 AND is_deleted = 0 \
             ORDER BY ts ASC, id ASC LIMIT ?1"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([clamped], map_message_row)?;
        collect_rows(rows)
    }

    /// Finds the newest non-deleted message across all threads whose `content_json` contains `url`
    /// (including JSON-escaped `\/` and nested `\\/` forms).
    pub fn find_message_by_url_global(&self, url: &str) -> Result<Option<DbMessage>> {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let pattern = escape_like_pattern(trimmed);
        let slash_escaped_pattern = escape_like_pattern(&trimmed.replace('/', r"\/"));
        let nested_slash_escaped_pattern = escape_like_pattern(&trimmed.replace('/', r"\\/"));
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages \
             WHERE is_deleted = 0 \
               AND (content_json LIKE ?1 ESCAPE '\\' \
                    OR content_json LIKE ?2 ESCAPE '\\' \
                    OR content_json LIKE ?3 ESCAPE '\\') \
             ORDER BY ts DESC, id DESC LIMIT 1"
        );
        let msg = conn
            .query_row(
                &sql,
                params![pattern, slash_escaped_pattern, nested_slash_escaped_pattern],
                map_message_row,
            )
            .optional()?;
        Ok(msg)
    }

    /// Advances `delivery_state` for self messages up to `msg_id` (`ts <= target_ts`), returning updated row count.
    pub fn mark_delivered_or_seen(
        &self,
        thread_id: &str,
        thread_type: i32,
        msg_id: &str,
        state: i32,
    ) -> Result<usize> {
        let msg_id = normalize_message_id(msg_id);
        if msg_id.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let target_ts: Option<i64> = tx
            .query_row(
                "SELECT ts FROM messages \
                 WHERE thread_id = ?1 AND thread_type = ?2 AND (msg_id = ?3 OR cli_msg_id = ?3) \
                 ORDER BY ts DESC, id DESC LIMIT 1",
                params![thread_id, thread_type, msg_id],
                |row| row.get(0),
            )
            .optional()?;

        let changed = match target_ts.filter(|&ts| ts > 0) {
            Some(ts) => tx.execute(
                "UPDATE messages SET delivery_state = ?4 \
                 WHERE thread_id = ?1 AND thread_type = ?2 \
                   AND is_self = 1 \
                   AND delivery_state < ?4 \
                   AND ts <= ?3",
                params![thread_id, thread_type, ts, state],
            )?,
            None => tx.execute(
                "UPDATE messages SET delivery_state = ?4 \
                 WHERE thread_id = ?1 AND thread_type = ?2 \
                   AND is_self = 1 \
                   AND delivery_state < ?4 \
                   AND (msg_id = ?3 OR cli_msg_id = ?3)",
                params![thread_id, thread_type, msg_id, state],
            )?,
        };
        tx.commit()?;
        Ok(changed)
    }

    /// Recomputes a conversation's latest preview fields from the newest non-deleted message.
    pub fn refresh_conversation_last_preview(
        &self,
        thread_id: &str,
        thread_type: i32,
    ) -> Result<()> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        refresh_conversation_last_preview_tx(&tx, thread_id, thread_type)?;
        tx.commit()?;
        Ok(())
    }

    /// Recomputes a conversation's preview from `messages` only when a newer non-deleted message
    /// exists (or a recent server `group.event` supersedes a provisional local join/create marker).
    /// Never resets an existing preview back to `0`.
    pub fn refresh_conversation_last_preview_if_newer(
        &self,
        thread_id: &str,
        thread_type: i32,
    ) -> Result<bool> {
        if thread_id.trim().is_empty() {
            return Ok(false);
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let current: Option<(String, i64)> = tx
            .query_row(
                "SELECT last_msg_id, last_msg_ts FROM conversations WHERE thread_id = ?1 AND thread_type = ?2",
                params![thread_id, thread_type],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((cur_msg_id, cur_ts)) = current else {
            return Ok(false);
        };
        let latest_sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages \
             WHERE thread_id = ?1 AND thread_type = ?2 AND is_deleted = 0 \
             ORDER BY ts DESC, id DESC LIMIT 1"
        );
        let latest = tx
            .query_row(&latest_sql, params![thread_id, thread_type], map_message_row)
            .optional()?;
        let Some(msg) = latest else {
            return Ok(false);
        };
        let is_provisional =
            cur_msg_id.starts_with("local_join_") || cur_msg_id.starts_with("local_create_");
        let supersedes_provisional = is_provisional
            && msg.msg_type == "group.event"
            && msg.ts >= cur_ts.saturating_sub(120_000);
        if msg.ts <= cur_ts && !supersedes_provisional {
            return Ok(false);
        }
        let last_msg_id = if !msg.msg_id.is_empty() && msg.msg_id != "0" {
            msg.msg_id.as_str()
        } else {
            msg.cli_msg_id.as_str()
        };
        let preview = summarize_message_preview(&msg);
        let sender = if msg.msg_type == "group.event" {
            String::new()
        } else if msg.is_self {
            "Bạn".to_string()
        } else {
            msg.sender_name.clone()
        };
        let changed = tx.execute(
            "UPDATE conversations \
             SET last_msg_id = ?3, last_msg_preview = ?4, last_msg_sender = ?5, last_msg_sender_uid = ?6, last_msg_ts = ?7, updated_at = ?8 \
             WHERE thread_id = ?1 AND thread_type = ?2",
            params![
                thread_id,
                thread_type,
                last_msg_id,
                preview,
                sender,
                msg.uid_from,
                msg.ts,
                now_millis()
            ],
        )?;
        tx.commit()?;
        Ok(changed > 0)
    }

    /// Recomputes `last_msg_*` preview fields for every conversation that has a non-deleted
    /// message newer than `conversations.last_msg_ts`, returning the number of repaired rows.
    pub fn reconcile_stale_conversation_previews(&self) -> Result<usize> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let stale: Vec<(String, i32)> = {
            let mut stmt = tx.prepare(
                "SELECT c.thread_id, c.thread_type \
                 FROM conversations c \
                 WHERE EXISTS ( \
                     SELECT 1 FROM messages m \
                     WHERE m.thread_id = c.thread_id \
                       AND m.thread_type = c.thread_type \
                       AND m.is_deleted = 0 \
                       AND m.ts > c.last_msg_ts \
                 )",
            )?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            collect_rows(rows)?
        };
        for (tid, ttype) in &stale {
            refresh_conversation_last_preview_tx(&tx, tid, *ttype)?;
        }
        tx.commit()?;
        Ok(stale.len())
    }

    /// Inserts or updates cached sticker metadata entries.
    pub fn upsert_sticker_cache(&self, items: &[DbStickerCache]) -> Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "
                INSERT INTO sticker_cache (
                    sticker_id, cate_id, url, sprite_url, webp_url,
                    total_frames, duration, width, height, updated_at, sticker_type
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                ON CONFLICT(sticker_id) DO UPDATE SET
                    cate_id = excluded.cate_id,
                    url = excluded.url,
                    sprite_url = excluded.sprite_url,
                    webp_url = excluded.webp_url,
                    total_frames = excluded.total_frames,
                    duration = excluded.duration,
                    width = excluded.width,
                    height = excluded.height,
                    updated_at = excluded.updated_at,
                    sticker_type = excluded.sticker_type
                ",
            )?;
            for item in items {
                stmt.execute(params![
                    item.sticker_id,
                    item.cate_id,
                    item.url,
                    item.sprite_url,
                    item.webp_url,
                    item.total_frames,
                    item.duration,
                    item.width,
                    item.height,
                    item.updated_at,
                    item.sticker_type,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Fetches cached sticker metadata for the requested `sticker_ids`.
    pub fn get_sticker_cache(&self, sticker_ids: &[i64]) -> Result<Vec<DbStickerCache>> {
        if sticker_ids.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.lock()?;
        let mut out = Vec::new();
        for chunk in sticker_ids.chunks(500) {
            let placeholders = (1..=chunk.len())
                .map(|idx| format!("?{idx}"))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "SELECT {STICKER_CACHE_COLUMNS} FROM sticker_cache WHERE sticker_id IN ({placeholders})"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params_from_iter(chunk.iter()), map_sticker_cache_row)?;
            for item in rows {
                out.push(item?);
            }
        }
        Ok(out)
    }

    /// Lists all cached sticker metadata entries ordered by `updated_at` descending.
    pub fn list_sticker_cache(&self) -> Result<Vec<DbStickerCache>> {
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {STICKER_CACHE_COLUMNS} FROM sticker_cache ORDER BY updated_at DESC, sticker_id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], map_sticker_cache_row)?;
        collect_rows(rows)
    }

    /// Inserts or updates media store metadata entries for threads.
    pub fn upsert_media_store_items(&self, items: &[DbMediaStoreItem]) -> Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "
                INSERT INTO media_store_cache (
                    thread_id, thread_type, item_id, media_type, sub_type,
                    url, thumb_url, title, file_size, duration, width, height, ts
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                ON CONFLICT(thread_id, thread_type, item_id) DO UPDATE SET
                    media_type = excluded.media_type,
                    sub_type = excluded.sub_type,
                    url = excluded.url,
                    thumb_url = excluded.thumb_url,
                    title = excluded.title,
                    file_size = excluded.file_size,
                    duration = excluded.duration,
                    width = excluded.width,
                    height = excluded.height,
                    ts = excluded.ts
                ",
            )?;
            for item in items {
                stmt.execute(params![
                    item.thread_id,
                    item.thread_type,
                    item.item_id,
                    item.media_type,
                    item.sub_type,
                    item.url,
                    item.thumb_url,
                    item.title,
                    item.file_size,
                    item.duration,
                    item.width,
                    item.height,
                    item.ts,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Removes all cached media store entries for a thread, returning deleted row count.
    pub fn clear_thread_media_store(&self, thread_id: &str, thread_type: i32) -> Result<usize> {
        let conn = self.lock()?;
        let removed = conn.execute(
            "DELETE FROM media_store_cache WHERE thread_id = ?1 AND thread_type = ?2",
            params![thread_id, thread_type],
        )?;
        Ok(removed)
    }

    /// Removes a single cached media store entry by `(thread_id, thread_type, item_id)`, returning deleted row count.
    pub fn delete_media_store_item(
        &self,
        thread_id: &str,
        thread_type: i32,
        item_id: &str,
    ) -> Result<usize> {
        let conn = self.lock()?;
        let removed = conn.execute(
            "DELETE FROM media_store_cache WHERE thread_id = ?1 AND thread_type = ?2 AND item_id = ?3",
            params![thread_id, thread_type, item_id],
        )?;
        Ok(removed)
    }

    /// Lists cached media store entries for a thread ordered newest first.
    pub fn list_media_store_items(
        &self,
        thread_id: &str,
        thread_type: i32,
    ) -> Result<Vec<DbMediaStoreItem>> {
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {MEDIA_STORE_COLUMNS} FROM media_store_cache \
             WHERE thread_id = ?1 AND thread_type = ?2 \
             ORDER BY ts DESC, item_id DESC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![thread_id, thread_type], map_media_store_row)?;
        collect_rows(rows)
    }

    /// Lists cached media store entries for a thread with optional `media_type` filter and pagination.
    pub fn list_media_store_items_filtered(
        &self,
        thread_id: &str,
        thread_type: i32,
        media_type: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<DbMediaStoreItem>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let offset_i64 = i64::try_from(offset).unwrap_or(i64::MAX);
        let conn = self.lock()?;

        match media_type.map(str::trim).filter(|s| !s.is_empty()) {
            Some(mt) => {
                let sql = format!(
                    "SELECT {MEDIA_STORE_COLUMNS} FROM media_store_cache \
                     WHERE thread_id = ?1 AND thread_type = ?2 AND media_type = ?3 \
                     ORDER BY ts DESC, item_id DESC LIMIT ?4 OFFSET ?5"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(
                    params![thread_id, thread_type, mt, limit_i64, offset_i64],
                    map_media_store_row,
                )?;
                collect_rows(rows)
            }
            None => {
                let sql = format!(
                    "SELECT {MEDIA_STORE_COLUMNS} FROM media_store_cache \
                     WHERE thread_id = ?1 AND thread_type = ?2 \
                     ORDER BY ts DESC, item_id DESC LIMIT ?3 OFFSET ?4"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(
                    params![thread_id, thread_type, limit_i64, offset_i64],
                    map_media_store_row,
                )?;
                collect_rows(rows)
            }
        }
    }

    /// Aggregates per-thread `(thread_id, thread_type, message_count, estimated_bytes)` from
    /// `messages` and `media_store_cache`, ordered descending by estimated bytes then message count.
    pub fn get_storage_breakdown_by_thread(&self) -> Result<Vec<(String, i32, i64, i64)>> {
        self.get_storage_breakdown_by_thread_with_cache_dir(None)
    }

    /// Aggregates per-thread `(thread_id, thread_type, message_count, estimated_bytes)` from
    /// `messages` and `media_store_cache`, ordered descending by estimated bytes then message count.
    ///
    /// When `cache_dir` is `Some(dir)`, media usage is measured from actual cached files on disk in
    /// `dir` keyed by `crate::media_cache::url_cache_key` without falling back to remote
    /// `fileSize` metadata.
    pub fn get_storage_breakdown_by_thread_with_cache_dir(
        &self,
        cache_dir: Option<&Path>,
    ) -> Result<Vec<(String, i32, i64, i64)>> {
        self.get_storage_breakdown_by_thread_filtered(cache_dir, false)
    }

    /// Aggregates per-thread `(thread_id, thread_type, message_count, estimated_bytes)` from
    /// `messages` and `media_store_cache`, ordered descending by estimated bytes then message count,
    /// optionally excluding hidden conversations (`conversations.is_hidden != 0`).
    pub fn get_storage_breakdown_by_thread_filtered(
        &self,
        cache_dir: Option<&Path>,
        exclude_hidden_threads: bool,
    ) -> Result<Vec<(String, i32, i64, i64)>> {
        let conn = self.lock()?;
        let mut stats: HashMap<(String, i32), (i64, i64)> = HashMap::new();
        let hidden_messages_clause = if exclude_hidden_threads {
            " AND NOT EXISTS ( \
                SELECT 1 FROM conversations c \
                WHERE c.thread_id = messages.thread_id \
                  AND c.thread_type = messages.thread_type \
                  AND c.is_hidden != 0 \
            )"
        } else {
            ""
        };
        let hidden_media_clause = if exclude_hidden_threads {
            " WHERE NOT EXISTS ( \
                SELECT 1 FROM conversations c \
                WHERE c.thread_id = media_store_cache.thread_id \
                  AND c.thread_type = media_store_cache.thread_type \
                  AND c.is_hidden != 0 \
            )"
        } else {
            ""
        };

        {
            let sql = format!(
                "SELECT thread_id, thread_type, COUNT(*), \
                        COALESCE(SUM(LENGTH(CAST(COALESCE(content_text, '') AS BLOB)) \
                                   + LENGTH(CAST(COALESCE(content_json, '') AS BLOB)) \
                                   + LENGTH(CAST(COALESCE(quote_json, '') AS BLOB))), 0) \
                 FROM messages \
                 WHERE is_deleted = 0{hidden_messages_clause} \
                 GROUP BY thread_id, thread_type"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i32>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })?;
            for row in rows {
                let (thread_id, thread_type, msg_count, text_bytes) = row?;
                let entry = stats.entry((thread_id, thread_type)).or_insert((0, 0));
                entry.0 = entry.0.saturating_add(msg_count);
                entry.1 = entry.1.saturating_add(text_bytes.max(0));
            }
        }

        if let Some(dir) = cache_dir {
            let mut thread_urls: HashMap<(String, i32), HashSet<String>> = HashMap::new();

            {
                let sql = format!(
                    "SELECT thread_id, thread_type, content_json \
                     FROM messages \
                     WHERE is_deleted = 0 AND content_json != ''{hidden_messages_clause}"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i32>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })?;
                for row in rows {
                    let (thread_id, thread_type, content_json) = row?;
                    let entry = thread_urls.entry((thread_id, thread_type)).or_default();
                    collect_media_urls_from_content_json(&content_json, entry);
                }
            }

            {
                let sql = format!(
                    "SELECT thread_id, thread_type, url, thumb_url FROM media_store_cache{hidden_media_clause}"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i32>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })?;
                for row in rows {
                    let (thread_id, thread_type, url, thumb_url) = row?;
                    stats.entry((thread_id.clone(), thread_type)).or_insert((0, 0));
                    let entry = thread_urls.entry((thread_id, thread_type)).or_default();
                    let trimmed_url = url.trim();
                    if is_http_url(trimmed_url) {
                        entry.insert(trimmed_url.to_string());
                    }
                    let trimmed_thumb = thumb_url.trim();
                    if is_http_url(trimmed_thumb) {
                        entry.insert(trimmed_thumb.to_string());
                    }
                }
            }

            drop(conn);

            for (key, urls) in thread_urls {
                let mut disk_bytes: i64 = 0;
                for u in &urls {
                    let size = std::fs::metadata(dir.join(crate::media_cache::url_cache_key(u)))
                        .map(|m| i64::try_from(m.len()).unwrap_or(0))
                        .unwrap_or(0);
                    disk_bytes = disk_bytes.saturating_add(size);
                }
                if disk_bytes > 0 {
                    let entry = stats.entry(key).or_insert((0, 0));
                    entry.1 = entry.1.saturating_add(disk_bytes);
                }
            }
        } else {
            let mut cached_item_ids: HashSet<(String, i32, String)> = HashSet::new();
            {
                let sql = format!(
                    "SELECT thread_id, thread_type, item_id, file_size FROM media_store_cache{hidden_media_clause}"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i32>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                })?;
                for row in rows {
                    let (thread_id, thread_type, item_id, file_size) = row?;
                    let entry = stats
                        .entry((thread_id.clone(), thread_type))
                        .or_insert((0, 0));
                    entry.1 = entry.1.saturating_add(file_size.max(0));
                    if !item_id.trim().is_empty() {
                        cached_item_ids.insert((thread_id, thread_type, item_id));
                    }
                }
            }

            {
                let sql = format!(
                    "SELECT thread_id, thread_type, msg_id, cli_msg_id, content_json \
                     FROM messages \
                     WHERE is_deleted = 0 \
                       AND msg_type IN ('chat.photo', 'chat.video.msg', 'chat.gif', 'share.file', 'chat.voice'){hidden_messages_clause}"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i32>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                })?;
                for row in rows {
                    let (thread_id, thread_type, msg_id, cli_msg_id, content_json) = row?;
                    let in_cache = (!msg_id.trim().is_empty()
                        && cached_item_ids.contains(&(thread_id.clone(), thread_type, msg_id)))
                        || (!cli_msg_id.trim().is_empty()
                            && cached_item_ids.contains(&(
                                thread_id.clone(),
                                thread_type,
                                cli_msg_id,
                            )));
                    if in_cache {
                        continue;
                    }
                    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&content_json) {
                        let params = parse_nested_params(&parsed);
                        let size = json_val_i64(&params, &["fileSize", "file_size", "size"])
                            .or_else(|| json_val_i64(&parsed, &["fileSize", "file_size", "size"]))
                            .unwrap_or(0)
                            .max(0);
                        if size > 0 {
                            let entry = stats.entry((thread_id, thread_type)).or_insert((0, 0));
                            entry.1 = entry.1.saturating_add(size);
                        }
                    }
                }
            }
        }

        let mut out: Vec<(String, i32, i64, i64)> = stats
            .into_iter()
            .map(|((thread_id, thread_type), (msg_count, bytes))| {
                (thread_id, thread_type, msg_count, bytes)
            })
            .collect();
        out.sort_by(|a, b| {
            b.3.cmp(&a.3)
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| a.0.cmp(&b.0))
                .then_with(|| a.1.cmp(&b.1))
        });
        Ok(out)
    }

    /// Searches cached media store entries across all threads using diacritics-insensitive folding
    /// on `title` and `url`, optionally filtered by `media_type` (`"media"`, `"file"`, `"link"`),
    /// ordered newest first (`ts DESC`).
    pub fn search_media_store_global(
        &self,
        query: &str,
        media_type: Option<&str>,
        limit: usize,
    ) -> Result<Vec<DbMediaStoreItem>> {
        self.search_media_store_global_filtered(query, media_type, false, limit)
    }

    /// Searches cached media store entries across threads, optionally excluding hidden conversations
    /// before `limit`.
    pub fn search_media_store_global_filtered(
        &self,
        query: &str,
        media_type: Option<&str>,
        exclude_hidden: bool,
        limit: usize,
    ) -> Result<Vec<DbMediaStoreItem>> {
        self.search_media_store_global_advanced(query, media_type, None, None, exclude_hidden, limit)
    }

    /// Searches cached media store entries across threads with optional `media_type`,
    /// millisecond `[from_ts, to_ts]` timestamp bounds, and hidden-thread exclusion.
    pub fn search_media_store_global_advanced(
        &self,
        query: &str,
        media_type: Option<&str>,
        from_ts: Option<i64>,
        to_ts: Option<i64>,
        exclude_hidden: bool,
        limit: usize,
    ) -> Result<Vec<DbMediaStoreItem>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let needle = fold_vietnamese(query.trim());
        let requested_type = media_type.map(str::trim).filter(|s| !s.is_empty());
        let sql_limit = if needle.is_empty() {
            i64::try_from(limit).unwrap_or(i64::MAX)
        } else {
            MAX_SEARCH_SCAN
        };

        let mut conditions = String::from("1 = 1 ");
        let mut params_vec: Vec<rusqlite::types::Value> = Vec::new();

        match requested_type {
            None => {}
            Some(mt) if mt.eq_ignore_ascii_case("media") => {
                conditions.push_str(
                    "AND LOWER(TRIM(media_type)) IN ('media', 'photo', 'image', 'video', 'gif', 'chat.photo', 'chat.video.msg', 'chat.gif') ",
                );
            }
            Some(mt) if mt.eq_ignore_ascii_case("file") => {
                conditions.push_str(
                    "AND LOWER(TRIM(media_type)) IN ('file', 'share.file', 'document') ",
                );
            }
            Some(mt) if mt.eq_ignore_ascii_case("link") => {
                conditions.push_str(
                    "AND LOWER(TRIM(media_type)) IN ('link', 'web', 'webcontent', 'chat.link', 'chat.webcontent', 'chat.webcontent.v2') ",
                );
            }
            Some(mt) => {
                let p = params_vec.len() + 1;
                conditions.push_str(&format!("AND LOWER(TRIM(media_type)) = ?{p} "));
                params_vec.push(rusqlite::types::Value::Text(mt.to_ascii_lowercase()));
            }
        }

        if let Some(ts) = from_ts {
            let p = params_vec.len() + 1;
            conditions.push_str(&format!("AND ts >= ?{p} "));
            params_vec.push(rusqlite::types::Value::Integer(ts));
        }

        if let Some(ts) = to_ts {
            let p = params_vec.len() + 1;
            conditions.push_str(&format!("AND ts <= ?{p} "));
            params_vec.push(rusqlite::types::Value::Integer(ts));
        }

        if exclude_hidden {
            conditions.push_str(
                "AND NOT EXISTS ( \
                    SELECT 1 FROM conversations c \
                    WHERE c.thread_id = media_store_cache.thread_id \
                      AND c.thread_type = media_store_cache.thread_type \
                      AND c.is_hidden != 0 \
                ) ",
            );
        }

        let limit_param = params_vec.len() + 1;
        params_vec.push(rusqlite::types::Value::Integer(sql_limit));

        let conn = self.lock()?;
        let sql = format!(
            "SELECT {MEDIA_STORE_COLUMNS} FROM media_store_cache \
             WHERE {conditions}\
             ORDER BY ts DESC, item_id DESC LIMIT ?{limit_param}"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(params_vec), map_media_store_row)?;

        if needle.is_empty() {
            return collect_rows(rows);
        }

        let mut out = Vec::with_capacity(limit.min(64));
        for row in rows {
            let item = row?;
            if fold_vietnamese(&item.title).contains(&needle)
                || fold_vietnamese(&item.url).contains(&needle)
            {
                out.push(item);
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// Searches unified documents/media/links/voice across both `media_store_cache` and persisted
    /// attachment `messages` (including 1:1 chats), deduplicated and sorted newest first (`ts DESC`).
    pub fn search_my_documents_unified(
        &self,
        query: &str,
        media_type: Option<&str>,
        exclude_hidden: bool,
        limit: usize,
    ) -> Result<Vec<DbMediaStoreItem>> {
        if limit == 0 {
            return Ok(Vec::new());
        }

        let needle = fold_vietnamese(query.trim());
        let requested_type = media_type.map(str::trim).filter(|s| !s.is_empty());

        let mut out =
            self.search_media_store_global_filtered(query, requested_type, exclude_hidden, limit)?;

        let msg_types_clause = match requested_type {
            None => Some(
                "msg_type IN ('chat.photo', 'chat.video.msg', 'share.file', 'chat.link', 'chat.voice', 'chat.gif')",
            ),
            Some(mt) if mt.eq_ignore_ascii_case("media") => {
                Some("msg_type IN ('chat.photo', 'chat.video.msg', 'chat.gif')")
            }
            Some(mt) if mt.eq_ignore_ascii_case("file") || mt.eq_ignore_ascii_case("share.file") => {
                Some("msg_type = 'share.file'")
            }
            Some(mt) if mt.eq_ignore_ascii_case("link") || mt.eq_ignore_ascii_case("chat.link") => {
                Some("msg_type = 'chat.link'")
            }
            Some(mt) if mt.eq_ignore_ascii_case("voice") || mt.eq_ignore_ascii_case("chat.voice") => {
                Some("msg_type = 'chat.voice'")
            }
            Some(mt) if mt.eq_ignore_ascii_case("photo") || mt.eq_ignore_ascii_case("image") || mt.eq_ignore_ascii_case("chat.photo") => {
                Some("msg_type = 'chat.photo'")
            }
            Some(mt) if mt.eq_ignore_ascii_case("video") || mt.eq_ignore_ascii_case("chat.video.msg") => {
                Some("msg_type = 'chat.video.msg'")
            }
            Some(mt) if mt.eq_ignore_ascii_case("gif") || mt.eq_ignore_ascii_case("chat.gif") => {
                Some("msg_type = 'chat.gif'")
            }
            Some(_) => None,
        };

        let mut seen_thread_ids: HashSet<(String, i32, String)> = HashSet::new();
        let mut seen_thread_urls: HashSet<(String, i32, String)> = HashSet::new();
        let mut seen_type_urls: HashSet<(String, String)> = HashSet::new();

        for item in &out {
            if !item.item_id.is_empty() {
                seen_thread_ids.insert((
                    item.thread_id.clone(),
                    item.thread_type,
                    item.item_id.clone(),
                ));
            }
            if !item.url.is_empty() {
                seen_thread_urls.insert((
                    item.thread_id.clone(),
                    item.thread_type,
                    item.url.clone(),
                ));
                seen_type_urls.insert((
                    canonical_media_category(&item.media_type).into_owned(),
                    item.url.clone(),
                ));
            }
        }

        if let Some(type_clause) = msg_types_clause {
            let hidden_clause = if exclude_hidden {
                "AND NOT EXISTS ( \
                    SELECT 1 FROM conversations c \
                    WHERE c.thread_id = messages.thread_id \
                      AND c.thread_type = messages.thread_type \
                      AND c.is_hidden != 0 \
                ) "
            } else {
                ""
            };
            let scan_limit = if needle.is_empty() {
                i64::try_from(limit.saturating_mul(2).max(64)).unwrap_or(i64::MAX)
            } else {
                MAX_SEARCH_SCAN
            };
            let conn = self.lock()?;
            let sql = format!(
                "SELECT {MESSAGE_COLUMNS} FROM messages \
                 WHERE is_deleted = 0 AND is_recalled = 0 \
                   AND {type_clause} {hidden_clause}\
                 ORDER BY ts DESC, id DESC LIMIT ?1"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([scan_limit], map_message_row)?;
            for row in rows {
                let msg = row?;
                let Some(item) = extract_message_media_item(&msg) else {
                    continue;
                };
                if !needle.is_empty()
                    && !fold_vietnamese(&item.title).contains(&needle)
                    && !fold_vietnamese(&item.url).contains(&needle)
                    && !fold_vietnamese(&msg.sender_name).contains(&needle)
                    && !fold_vietnamese(&msg.uid_from).contains(&needle)
                {
                    continue;
                }
                let cat = canonical_media_category(&item.media_type).into_owned();
                let dup_by_id = !item.item_id.is_empty()
                    && seen_thread_ids.contains(&(
                        item.thread_id.clone(),
                        item.thread_type,
                        item.item_id.clone(),
                    ));
                let dup_by_url = !item.url.is_empty()
                    && (seen_thread_urls.contains(&(
                        item.thread_id.clone(),
                        item.thread_type,
                        item.url.clone(),
                    )) || seen_type_urls.contains(&(cat.clone(), item.url.clone())));
                if dup_by_id || dup_by_url {
                    continue;
                }
                if !item.item_id.is_empty() {
                    seen_thread_ids.insert((
                        item.thread_id.clone(),
                        item.thread_type,
                        item.item_id.clone(),
                    ));
                }
                if !item.url.is_empty() {
                    seen_thread_urls.insert((
                        item.thread_id.clone(),
                        item.thread_type,
                        item.url.clone(),
                    ));
                    seen_type_urls.insert((cat, item.url.clone()));
                }
                out.push(item);
            }
        }

        out.sort_by(|a, b| b.ts.cmp(&a.ts).then_with(|| b.item_id.cmp(&a.item_id)));
        out.truncate(limit);
        Ok(out)
    }

    /// Atomically replaces all cached quick reply shortcuts.
    pub fn replace_quick_messages(&self, items: &[DbQuickMessage]) -> Result<()> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM quick_messages", [])?;
        {
            let mut stmt = tx.prepare(UPSERT_QUICK_MESSAGE_SQL)?;
            for item in items {
                execute_quick_message_upsert(&mut stmt, item)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Lists all cached quick reply shortcuts ordered by keyword.
    pub fn list_quick_messages(&self) -> Result<Vec<DbQuickMessage>> {
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {QUICK_MESSAGE_COLUMNS} FROM quick_messages ORDER BY keyword COLLATE NOCASE ASC, id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], map_quick_message_row)?;
        collect_rows(rows)
    }

    /// Inserts or updates a single quick reply shortcut.
    pub fn upsert_quick_message(&self, item: &DbQuickMessage) -> Result<()> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(UPSERT_QUICK_MESSAGE_SQL)?;
        execute_quick_message_upsert(&mut stmt, item)?;
        Ok(())
    }

    /// Deletes quick reply shortcuts matching `ids`, returning deleted row count.
    pub fn delete_quick_messages(&self, ids: &[i64]) -> Result<usize> {
        if ids.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let mut removed = 0usize;
        for chunk in ids.chunks(500) {
            let placeholders = (1..=chunk.len())
                .map(|idx| format!("?{idx}"))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!("DELETE FROM quick_messages WHERE id IN ({placeholders})");
            removed += tx.execute(&sql, params_from_iter(chunk.iter()))?;
        }
        tx.commit()?;
        Ok(removed)
    }

    /// Atomically replaces all cached board items for `(thread_id, thread_type)`.
    pub fn replace_board_items(
        &self,
        thread_id: &str,
        thread_type: i32,
        items: &[DbBoardItem],
    ) -> Result<()> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM board_items_cache WHERE thread_id = ?1 AND thread_type = ?2",
            params![thread_id, thread_type],
        )?;
        {
            let mut stmt = tx.prepare(UPSERT_BOARD_ITEM_SQL)?;
            for item in items {
                execute_board_item_upsert(&mut stmt, thread_id, thread_type, item)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Atomically replaces only unpinned reminder board items (`board_type = 1 AND is_pinned = 0`)
    /// for `(thread_id, thread_type)`, preserving topics and pinned items.
    pub fn replace_board_reminders_only(
        &self,
        thread_id: &str,
        thread_type: i32,
        reminders: &[DbBoardItem],
    ) -> Result<()> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM board_items_cache \
             WHERE thread_id = ?1 AND thread_type = ?2 AND board_type = 1 AND is_pinned = 0",
            params![thread_id, thread_type],
        )?;
        {
            let mut stmt = tx.prepare(UPSERT_BOARD_ITEM_SQL)?;
            for item in reminders {
                execute_board_item_upsert(&mut stmt, thread_id, thread_type, item)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Lists cached board items for `(thread_id, thread_type)`, pinned and newest first.
    pub fn list_board_items(
        &self,
        thread_id: &str,
        thread_type: i32,
    ) -> Result<Vec<DbBoardItem>> {
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {BOARD_ITEM_COLUMNS} FROM board_items_cache \
             WHERE thread_id = ?1 AND thread_type = ?2 \
             ORDER BY is_pinned DESC, updated_at DESC, start_time DESC, id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![thread_id, thread_type], map_board_item_row)?;
        collect_rows(rows)
    }

    /// Lists cached reminder board items (`board_type = 1`) whose `start_time` falls within
    /// `[min_start_ms, max_start_ms]`, joined with their unmuted conversation.
    pub fn list_due_reminders(
        &self,
        min_start_ms: i64,
        max_start_ms: i64,
    ) -> Result<Vec<(DbConversation, DbBoardItem)>> {
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {CONVERSATION_COLUMNS_C}, {BOARD_ITEM_COLUMNS_B} \
             FROM board_items_cache b \
             JOIN conversations c \
               ON b.thread_id = c.thread_id AND b.thread_type = c.thread_type \
             WHERE b.board_type = 1 \
               AND b.start_time >= ?1 \
               AND b.start_time <= ?2 \
               AND c.is_muted = 0 \
             ORDER BY b.start_time ASC, b.id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![min_start_ms, max_start_ms], |row| {
            let conv = map_conversation_row(row)?;
            let item = map_board_item_row_offset(row, CONVERSATION_COLUMN_COUNT)?;
            Ok((conv, item))
        })?;
        collect_rows(rows)
    }

    /// Deletes a cached board item by `(thread_id, thread_type, id)`, returning `true` if removed.
    pub fn delete_board_item(
        &self,
        thread_id: &str,
        thread_type: i32,
        id: &str,
    ) -> Result<bool> {
        let conn = self.lock()?;
        let changed = conn.execute(
            "DELETE FROM board_items_cache WHERE thread_id = ?1 AND thread_type = ?2 AND id = ?3",
            params![thread_id, thread_type, id],
        )?;
        Ok(changed > 0)
    }

    /// Inserts or updates a composer draft for `(thread_id, thread_type)`.
    pub fn upsert_draft(
        &self,
        thread_id: &str,
        thread_type: i32,
        text: &str,
        updated_at: i64,
    ) -> Result<()> {
        if thread_id.trim().is_empty() {
            return Ok(());
        }
        let conn = self.lock()?;
        upsert_draft_row(&conn, thread_id, thread_type, text, updated_at, "")
    }

    /// Inserts or updates a rich composer draft `(text, meta_json)` for `(thread_id, thread_type)`,
    /// deleting the draft row if both `text` and `meta_json` are empty.
    pub fn upsert_draft_with_meta(
        &self,
        thread_id: &str,
        thread_type: i32,
        text: &str,
        meta_json: &str,
    ) -> Result<()> {
        if thread_id.trim().is_empty() {
            return Ok(());
        }
        if text.trim().is_empty() && meta_json.trim().is_empty() {
            return self.delete_draft(thread_id, thread_type);
        }
        let conn = self.lock()?;
        upsert_draft_row(&conn, thread_id, thread_type, text, now_millis(), meta_json)
    }

    /// Deletes any persisted composer draft for `(thread_id, thread_type)`.
    pub fn delete_draft(&self, thread_id: &str, thread_type: i32) -> Result<()> {
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM drafts WHERE thread_id = ?1 AND thread_type = ?2",
            params![thread_id, thread_type],
        )?;
        Ok(())
    }

    /// Loads all persisted composer drafts as `(thread_id, thread_type, text)` tuples.
    pub fn load_all_drafts(&self) -> Result<Vec<(String, i32, String)>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT thread_id, thread_type, text FROM drafts ORDER BY updated_at DESC, thread_id ASC",
        )?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        collect_rows(rows)
    }

    /// Loads all persisted composer drafts including rich metadata as `(thread_id, thread_type, text, meta_json)` tuples.
    pub fn load_all_drafts_full(&self) -> Result<Vec<(String, i32, String, String)>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT thread_id, thread_type, text, meta_json FROM drafts ORDER BY updated_at DESC, thread_id ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
        collect_rows(rows)
    }

    /// Inserts or updates a cloud history pagination cursor for `(thread_id, thread_type)`.
    pub fn upsert_cloud_cursor(
        &self,
        thread_id: &str,
        thread_type: i32,
        last_msg_id: &str,
        has_more: bool,
    ) -> Result<()> {
        if thread_id.trim().is_empty() {
            return Ok(());
        }
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO cloud_cursors (thread_id, thread_type, last_msg_id, has_more) \
             VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT(thread_id, thread_type) DO UPDATE SET \
                 last_msg_id = excluded.last_msg_id, \
                 has_more = excluded.has_more",
            params![thread_id, thread_type, last_msg_id, i32::from(has_more)],
        )?;
        Ok(())
    }

    /// Removes the persisted cloud pagination cursor for a thread.
    pub fn delete_cloud_cursor(&self, thread_id: &str, thread_type: i32) -> Result<()> {
        if thread_id.trim().is_empty() {
            return Ok(());
        }
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM cloud_cursors WHERE thread_id = ?1 AND thread_type = ?2",
            params![thread_id, thread_type],
        )?;
        Ok(())
    }

    /// Loads all persisted cloud pagination cursors as `(thread_id, thread_type, last_msg_id, has_more)` tuples.
    pub fn load_all_cloud_cursors(&self) -> Result<Vec<(String, i32, String, bool)>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT thread_id, thread_type, last_msg_id, has_more \
             FROM cloud_cursors ORDER BY thread_id ASC, thread_type ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get::<_, i32>(3)? != 0,
            ))
        })?;
        collect_rows(rows)
    }

    /// Reads a value from `kv_meta`.
    pub fn get_kv(&self, key: &str) -> Result<Option<String>> {
        let conn = self.lock()?;
        let val = conn
            .query_row("SELECT value FROM kv_meta WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()?;
        Ok(val)
    }

    /// Writes or updates a key-value entry in `kv_meta`.
    pub fn set_kv(&self, key: &str, val: &str) -> Result<()> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO kv_meta (key, value) VALUES (?1, ?2) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, val],
        )?;
        Ok(())
    }

    /// Removes a key from `kv_meta`, returning `true` if it existed.
    pub fn delete_kv(&self, key: &str) -> Result<bool> {
        let conn = self.lock()?;
        let changed = conn.execute("DELETE FROM kv_meta WHERE key = ?1", [key])?;
        Ok(changed > 0)
    }

    /// Loads deduplicated recent global search queries from `kv_meta` (capped at 12).
    pub fn load_recent_searches(&self) -> Result<Vec<String>> {
        let Some(raw) = self.get_kv(KV_RECENT_SEARCHES)? else {
            return Ok(Vec::new());
        };
        if raw.trim().is_empty() {
            return Ok(Vec::new());
        }
        let parsed: Vec<String> = serde_json::from_str(&raw)?;
        Ok(normalize_recent_searches(&parsed))
    }

    /// Persists recent global search queries to `kv_meta`, deduplicated and capped at 12.
    pub fn save_recent_searches(&self, items: &[String]) -> Result<()> {
        let normalized = normalize_recent_searches(items);
        let json = serde_json::to_string(&normalized)?;
        self.set_kv(KV_RECENT_SEARCHES, &json)
    }

    /// Atomically prepends `query` to recent global searches in `kv_meta`, deduplicated and capped at 12.
    pub fn push_recent_search(&self, query: &str) -> Result<Vec<String>> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return self.load_recent_searches();
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let existing_raw: Option<String> = tx
            .query_row(
                "SELECT value FROM kv_meta WHERE key = ?1",
                [KV_RECENT_SEARCHES],
                |row| row.get(0),
            )
            .optional()?;
        let existing: Vec<String> = match existing_raw.as_deref().map(str::trim) {
            Some(s) if !s.is_empty() => serde_json::from_str(s)?,
            _ => Vec::new(),
        };
        let mut combined = Vec::with_capacity(existing.len() + 1);
        combined.push(trimmed.to_string());
        combined.extend(existing);
        let normalized = normalize_recent_searches(&combined);
        let json = serde_json::to_string(&normalized)?;
        tx.execute(
            "INSERT INTO kv_meta (key, value) VALUES (?1, ?2) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![KV_RECENT_SEARCHES, json],
        )?;
        tx.commit()?;
        Ok(normalized)
    }

    /// Records a custom saved local file path for `key` (such as URL or filename) in `kv_meta`.
    pub fn record_saved_file_path(&self, key: &str, local_path: &str) -> Result<()> {
        let Some(kv_key) = saved_file_kv_key(key) else {
            return Ok(());
        };
        let trimmed_path = local_path.trim();
        if trimmed_path.is_empty() {
            return Ok(());
        }
        self.set_kv(&kv_key, trimmed_path)
    }

    /// Looks up a previously recorded local file path for `key` in `kv_meta`.
    pub fn lookup_saved_file_path(&self, key: &str) -> Result<Option<String>> {
        let Some(kv_key) = saved_file_kv_key(key) else {
            return Ok(None);
        };
        Ok(self
            .get_kv(&kv_key)?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()))
    }

    /// Exports thread metadata and all non-deleted messages ordered chronologically as pretty-printed JSON.
    pub fn export_thread_messages_json(&self, thread_id: &str, thread_type: i32) -> Result<String> {
        let conn = self.lock()?;
        let conv_sql = format!(
            "SELECT {CONVERSATION_COLUMNS} FROM conversations WHERE thread_id = ?1 AND thread_type = ?2"
        );
        let conversation = conn
            .query_row(&conv_sql, params![thread_id, thread_type], map_conversation_row)
            .optional()?;

        let msg_sql = format!(
            "SELECT {MESSAGE_COLUMNS}, cloud_tag FROM messages \
             WHERE thread_id = ?1 AND thread_type = ?2 AND is_deleted = 0 \
             ORDER BY ts ASC, id ASC"
        );
        let mut stmt = conn.prepare(&msg_sql)?;
        let rows = stmt.query_map(params![thread_id, thread_type], map_backup_message_row)?;
        let messages = collect_rows(rows)?;

        let payload = ThreadMessagesExport {
            version: BACKUP_FORMAT_VERSION,
            exported_at: now_millis(),
            thread_id: thread_id.to_string(),
            thread_type,
            conversation,
            message_count: messages.len(),
            messages,
        };
        Ok(serde_json::to_string_pretty(&payload)?)
    }

    /// Exports local SQLite account tables and safe `kv_meta` preferences as unencrypted JSON,
    /// redacting E2EE private keys and session secrets.
    ///
    /// Strictly operates on the local SQLite database and never reads or touches `session.dat`.
    pub fn export_full_backup_json(&self) -> Result<String> {
        self.export_full_backup_json_with_stickers(None)
    }

    /// Exports local SQLite account tables and safe `kv_meta` preferences as JSON for cloud sync,
    /// redacting E2EE private keys (`e2ee_identity`, `e2ee_signed_prekey`, `e2ee_prekey`) and
    /// `e2ee_session` records.
    pub fn export_full_backup_json_redacting_e2ee_secrets(&self) -> Result<String> {
        self.export_full_backup_json_internal(None, false, "")
    }

    /// Exports local SQLite account tables, safe `kv_meta` preferences, scheduled messages,
    /// transcripts, translations, and optional custom sticker PNG assets under `stickers_dir` as
    /// unencrypted JSON (with E2EE private keys and session secrets omitted).
    pub fn export_full_backup_json_with_stickers(
        &self,
        stickers_dir: Option<&Path>,
    ) -> Result<String> {
        self.export_full_backup_json_internal(stickers_dir, false, "")
    }

    /// Exports local SQLite account tables and safe preferences as JSON with `owner_uid`
    /// recorded in the payload (with E2EE private keys and session secrets omitted).
    pub fn export_full_backup_json_with_owner(
        &self,
        stickers_dir: Option<&Path>,
        owner_uid: &str,
    ) -> Result<String> {
        self.export_full_backup_json_internal(stickers_dir, false, owner_uid)
    }

    fn export_full_backup_json_internal(
        &self,
        stickers_dir: Option<&Path>,
        include_e2ee_secrets: bool,
        owner_uid: &str,
    ) -> Result<String> {
        let conn = self.lock()?;

        let schema_version = conn
            .query_row(
                "SELECT value FROM kv_meta WHERE key = 'schema_version'",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .unwrap_or_else(|| CURRENT_SCHEMA_VERSION.to_string());

        let users = {
            let sql = format!("SELECT {USER_COLUMNS} FROM users ORDER BY uid ASC");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], map_user_row)?;
            collect_rows(rows)?
        };
        let groups = {
            let sql = format!("SELECT {GROUP_COLUMNS} FROM groups ORDER BY group_id ASC");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], map_group_row)?;
            collect_rows(rows)?
        };
        let conversations = {
            let sql = format!(
                "SELECT {CONVERSATION_COLUMNS} FROM conversations ORDER BY thread_id ASC, thread_type ASC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], map_conversation_row)?;
            collect_rows(rows)?
        };
        let messages = {
            let sql = format!("SELECT {MESSAGE_COLUMNS}, cloud_tag FROM messages ORDER BY id ASC");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], map_backup_message_row)?;
            collect_rows(rows)?
        };
        let drafts = {
            let mut stmt = conn.prepare(
                "SELECT thread_id, thread_type, text, updated_at, meta_json \
                 FROM drafts ORDER BY thread_id ASC, thread_type ASC",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(BackupDraft {
                    thread_id: row.get(0)?,
                    thread_type: row.get(1)?,
                    text: row.get(2)?,
                    updated_at: row.get(3)?,
                    meta_json: row.get(4)?,
                })
            })?;
            collect_rows(rows)?
        };
        let board_items_cache = {
            let sql = format!(
                "SELECT {BOARD_ITEM_COLUMNS} FROM board_items_cache \
                 ORDER BY thread_id ASC, thread_type ASC, id ASC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], map_board_item_row)?;
            collect_rows(rows)?
        };
        let quick_messages = {
            let sql = format!("SELECT {QUICK_MESSAGE_COLUMNS} FROM quick_messages ORDER BY id ASC");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], map_quick_message_row)?;
            collect_rows(rows)?
        };
        let scheduled_messages = {
            let sql = format!(
                "SELECT {SCHEDULED_MESSAGE_COLUMNS} FROM scheduled_messages ORDER BY id ASC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], map_scheduled_message_row)?;
            collect_rows(rows)?
        };
        let voice_transcripts = {
            let mut stmt = conn.prepare(
                "SELECT msg_key, text, updated_at FROM voice_transcripts ORDER BY msg_key ASC",
            )?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            collect_rows(rows)?
        };
        let message_translations = {
            let mut stmt = conn.prepare(
                "SELECT msg_key, target_lang, translated_text, updated_at \
                 FROM message_translations ORDER BY msg_key ASC, target_lang ASC",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?;
            collect_rows(rows)?
        };
        let (
            e2ee_identity,
            e2ee_signed_prekey,
            e2ee_prekey,
            e2ee_session,
            e2ee_sender_keys,
        ) = if include_e2ee_secrets {
            let e2ee_identity = {
                let mut stmt = conn.prepare(
                    "SELECT key_id, pub_key_b64, priv_key_b64, reg_id, ts, version \
                     FROM e2ee_identity ORDER BY key_id ASC",
                )?;
                let rows = stmt.query_map([], map_e2ee_identity_row)?;
                collect_rows(rows)?
            };
            let e2ee_signed_prekey = {
                let mut stmt = conn.prepare(
                    "SELECT key_id, pub_key_b64, priv_key_b64, signature_b64, reg_id, ts, version \
                     FROM e2ee_signed_prekey ORDER BY key_id ASC",
                )?;
                let rows = stmt.query_map([], map_e2ee_signed_prekey_row)?;
                collect_rows(rows)?
            };
            let e2ee_prekey = {
                let mut stmt = conn.prepare(
                    "SELECT key_id, pub_key_b64, priv_key_b64, reg_id, ts, version \
                     FROM e2ee_prekey ORDER BY key_id ASC",
                )?;
                let rows = stmt.query_map([], map_e2ee_prekey_row)?;
                collect_rows(rows)?
            };
            let e2ee_session = {
                let mut stmt = conn.prepare(
                    "SELECT identifier, record_json, ts FROM e2ee_session ORDER BY identifier ASC",
                )?;
                let rows = stmt.query_map([], |row| {
                    Ok(BackupE2eeSession {
                        identifier: row.get(0)?,
                        record_json: row.get(1)?,
                        ts: row.get(2)?,
                    })
                })?;
                collect_rows(rows)?
            };
            let e2ee_sender_keys = {
                let mut stmt = conn.prepare(
                    "SELECT sender_key_name, group_id, sender_uid, record_json, updated_at \
                     FROM e2ee_sender_key ORDER BY sender_key_name ASC",
                )?;
                let rows = stmt.query_map([], map_e2ee_sender_key_row)?;
                collect_rows(rows)?
            };
            (
                e2ee_identity,
                e2ee_signed_prekey,
                e2ee_prekey,
                e2ee_session,
                e2ee_sender_keys,
            )
        } else {
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new())
        };
        let e2ee_metadata = {
            let mut stmt = conn.prepare(
                "SELECT uid, devices_json, status, rqd_reinit_all, waiting_ack, e2d_err, disable_ts \
                 FROM e2ee_metadata ORDER BY uid ASC",
            )?;
            let rows = stmt.query_map([], map_e2ee_metadata_row)?;
            collect_rows(rows)?
        };
        let e2ee_deciphered = {
            let mut stmt = conn.prepare(
                "SELECT msg_key, content, ts FROM e2ee_deciphered ORDER BY msg_key ASC",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(BackupE2eeDeciphered {
                    msg_key: row.get(0)?,
                    content: row.get(1)?,
                    ts: row.get(2)?,
                })
            })?;
            collect_rows(rows)?
        };
        let e2ee_group_metadata = {
            let mut stmt = conn.prepare(
                "SELECT group_id, status, sender_key_ready, updated_at \
                 FROM e2ee_group_metadata ORDER BY group_id ASC",
            )?;
            let rows = stmt.query_map([], map_e2ee_group_metadata_row)?;
            collect_rows(rows)?
        };
        let zcloud_items = {
            let sql = format!(
                "SELECT {ZCLOUD_ITEM_COLUMNS} FROM zcloud_items ORDER BY ts ASC, noise_id ASC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], map_zcloud_item_row)?;
            collect_rows(rows)?
        };
        let kv_meta = {
            let mut stmt = conn.prepare("SELECT key, value FROM kv_meta ORDER BY key ASC")?;
            let mut rows = stmt.query([])?;
            let mut map = BTreeMap::new();
            while let Some(row) = rows.next()? {
                let key: String = row.get(0)?;
                let value: String = row.get(1)?;
                if is_backup_safe_kv_key(&key) {
                    map.insert(key, value);
                }
            }
            map
        };

        let custom_sticker_assets = match (stickers_dir, kv_meta.get("custom_stickers_json")) {
            (Some(dir), Some(raw_json)) => collect_custom_sticker_assets(dir, raw_json),
            _ => BTreeMap::new(),
        };

        let payload = FullBackupPayload {
            version: BACKUP_FORMAT_VERSION,
            schema_version,
            exported_at: now_millis(),
            owner_uid: owner_uid.trim().to_string(),
            users,
            groups,
            conversations,
            messages,
            drafts,
            board_items_cache,
            quick_messages,
            scheduled_messages,
            voice_transcripts,
            message_translations,
            e2ee_identity,
            e2ee_signed_prekey,
            e2ee_prekey,
            e2ee_session,
            e2ee_metadata,
            e2ee_deciphered,
            e2ee_group_metadata,
            e2ee_sender_keys,
            zcloud_items,
            kv_meta,
            custom_sticker_assets,
        };
        Ok(serde_json::to_string_pretty(&payload)?)
    }

    /// Non-destructively merges a backup JSON payload produced by [`Self::export_full_backup_json`]
    /// inside a single SQLite transaction, returning `(imported_conversations, imported_messages)`.
    pub fn import_backup_json(&self, raw_json: &str) -> Result<(usize, usize)> {
        self.import_backup_json_with_stickers(raw_json, None)
    }

    /// Non-destructively merges a backup JSON payload inside a single SQLite transaction,
    /// restoring any embedded custom sticker PNGs into `stickers_dir` and rewriting `file_path`
    /// entries inside `custom_stickers_json`.
    pub fn import_backup_json_with_stickers(
        &self,
        raw_json: &str,
        stickers_dir: Option<&Path>,
    ) -> Result<(usize, usize)> {
        self.import_backup_json_with_stickers_for_uid(raw_json, stickers_dir, None)
    }

    /// Non-destructively merges a backup JSON payload inside a single SQLite transaction after
    /// verifying that `payload.owner_uid` (when present) matches `expected_uid` (when provided).
    pub fn import_backup_json_with_stickers_for_uid(
        &self,
        raw_json: &str,
        stickers_dir: Option<&Path>,
        expected_uid: Option<&str>,
    ) -> Result<(usize, usize)> {
        let payload: FullBackupPayload = serde_json::from_str(raw_json)?;
        if payload.version == 0 || payload.version > BACKUP_FORMAT_VERSION {
            return Err(StoreError::InvalidInput(format!(
                "Unsupported backup version: {}",
                payload.version
            )));
        }
        let backup_owner = payload.owner_uid.trim();
        if let Some(expected) = expected_uid.map(str::trim).filter(|s| !s.is_empty())
            && !backup_owner.is_empty()
            && backup_owner != expected
        {
            return Err(StoreError::InvalidInput(format!(
                "Bản sao lưu thuộc tài khoản Zalo khác (backup: {backup_owner}, hiện tại: {expected})."
            )));
        }

        let (planned_sticker_paths, pending_sticker_writes) = match stickers_dir {
            Some(dir) if !payload.custom_sticker_assets.is_empty() => {
                prepare_custom_sticker_assets(dir, &payload.custom_sticker_assets)?
            }
            _ => (HashMap::new(), Vec::new()),
        };

        let mut conn = self.lock()?;
        let tx = conn.transaction()?;

        let valid_users: Vec<DbUser> = payload
            .users
            .into_iter()
            .filter(|u| !u.uid.trim().is_empty())
            .collect();
        upsert_users_tx(&tx, &valid_users)?;

        let valid_groups: Vec<DbGroup> = payload
            .groups
            .into_iter()
            .filter(|g| !g.group_id.trim().is_empty())
            .collect();
        upsert_groups_tx(&tx, &valid_groups)?;

        let mut imported_convs = 0usize;
        {
            let mut conv_stmt = tx.prepare(BACKUP_UPSERT_CONVERSATION_SQL)?;
            for conv in &payload.conversations {
                if conv.thread_id.trim().is_empty() {
                    continue;
                }
                imported_convs += execute_conversation_upsert(&mut conv_stmt, conv)?;
            }
        }

        let mut imported_msgs = 0usize;
        {
            let mut lookup_stmt = tx.prepare(
                "SELECT cli_msg_id FROM messages WHERE thread_id = ?1 AND thread_type = ?2 AND msg_id = ?3 LIMIT 1",
            )?;
            let mut extra_lookup_stmt = tx.prepare(MESSAGE_EXISTING_META_LOOKUP_SQL)?;
            let mut upsert_stmt = tx.prepare(UPSERT_MESSAGE_SQL)?;
            for item in &payload.messages {
                if item.message.thread_id.trim().is_empty() {
                    continue;
                }
                execute_message_upsert_with_tag(
                    &tx,
                    &mut lookup_stmt,
                    &mut extra_lookup_stmt,
                    &mut upsert_stmt,
                    &item.message,
                    item.cloud_tag.trim(),
                )?;
                imported_msgs += 1;
            }
        }

        {
            let mut draft_stmt = tx.prepare(
                "INSERT INTO drafts (thread_id, thread_type, text, updated_at, meta_json) \
                 VALUES (?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT(thread_id, thread_type) DO UPDATE SET \
                     text = CASE WHEN excluded.updated_at >= drafts.updated_at THEN excluded.text ELSE drafts.text END, \
                     meta_json = CASE WHEN excluded.updated_at >= drafts.updated_at THEN excluded.meta_json ELSE drafts.meta_json END, \
                     updated_at = MAX(drafts.updated_at, excluded.updated_at)",
            )?;
            for draft in &payload.drafts {
                if draft.thread_id.trim().is_empty()
                    || (draft.text.trim().is_empty() && draft.meta_json.trim().is_empty())
                {
                    continue;
                }
                draft_stmt.execute(params![
                    draft.thread_id,
                    draft.thread_type,
                    draft.text,
                    draft.updated_at,
                    draft.meta_json,
                ])?;
            }
        }

        {
            let mut board_stmt = tx.prepare(UPSERT_BOARD_ITEM_SQL)?;
            for item in &payload.board_items_cache {
                if item.thread_id.trim().is_empty() || item.id.trim().is_empty() {
                    continue;
                }
                execute_board_item_upsert(&mut board_stmt, &item.thread_id, item.thread_type, item)?;
            }
        }

        {
            let mut quick_stmt = tx.prepare(UPSERT_QUICK_MESSAGE_SQL)?;
            for item in &payload.quick_messages {
                execute_quick_message_upsert(&mut quick_stmt, item)?;
            }
        }

        {
            let mut sched_stmt = tx.prepare(
                "INSERT INTO scheduled_messages ( \
                     thread_id, thread_type, text, attachment_paths_json, \
                     send_at_ms, status, error_text, created_at_ms \
                 ) SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8 \
                 WHERE NOT EXISTS ( \
                     SELECT 1 FROM scheduled_messages \
                     WHERE thread_id = ?1 AND thread_type = ?2 AND text = ?3 \
                       AND attachment_paths_json = ?4 AND send_at_ms = ?5 AND created_at_ms = ?8 \
                 )",
            )?;
            for item in &payload.scheduled_messages {
                let thread_id = item.thread_id.trim();
                if thread_id.is_empty() {
                    continue;
                }
                let attachment_paths_json = serde_json::to_string(&item.attachment_paths)?;
                let status = if item.status.trim().is_empty() {
                    "pending"
                } else {
                    item.status.trim()
                };
                sched_stmt.execute(params![
                    thread_id,
                    item.thread_type,
                    item.text,
                    attachment_paths_json,
                    item.send_at_ms,
                    status,
                    item.error_text,
                    item.created_at_ms,
                ])?;
            }
        }

        {
            let mut transcript_stmt = tx.prepare(
                "INSERT INTO voice_transcripts (msg_key, text, updated_at) VALUES (?1, ?2, ?3) \
                 ON CONFLICT(msg_key) DO UPDATE SET \
                     text = CASE WHEN excluded.updated_at >= voice_transcripts.updated_at THEN excluded.text ELSE voice_transcripts.text END, \
                     updated_at = MAX(voice_transcripts.updated_at, excluded.updated_at)",
            )?;
            for (msg_key, text, updated_at) in &payload.voice_transcripts {
                let key = msg_key.trim();
                if key.is_empty() {
                    continue;
                }
                transcript_stmt.execute(params![key, text, updated_at])?;
            }
        }

        {
            let mut trans_stmt = tx.prepare(
                "INSERT INTO message_translations (msg_key, target_lang, translated_text, updated_at) \
                 VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT(msg_key, target_lang) DO UPDATE SET \
                     translated_text = CASE WHEN excluded.updated_at >= message_translations.updated_at THEN excluded.translated_text ELSE message_translations.translated_text END, \
                     updated_at = MAX(message_translations.updated_at, excluded.updated_at)",
            )?;
            for (msg_key, target_lang, translated_text, updated_at) in &payload.message_translations
            {
                let key = msg_key.trim();
                let lang = target_lang.trim();
                if key.is_empty() || lang.is_empty() {
                    continue;
                }
                trans_stmt.execute(params![key, lang, translated_text, updated_at])?;
            }
        }

        {
            let mut id_stmt = tx.prepare(UPSERT_E2EE_IDENTITY_SQL)?;
            for item in &payload.e2ee_identity {
                let key_id = item.key_id.trim();
                if key_id.is_empty() {
                    continue;
                }
                id_stmt.execute(params![
                    key_id,
                    item.pub_key_b64,
                    item.priv_key_b64,
                    i64::from(item.reg_id),
                    item.ts,
                    item.version,
                ])?;
            }
        }

        if !payload.e2ee_signed_prekey.is_empty() {
            {
                let mut spk_stmt = tx.prepare(UPSERT_E2EE_SIGNED_PREKEY_SQL)?;
                for item in &payload.e2ee_signed_prekey {
                    spk_stmt.execute(params![
                        i64::from(item.key_id),
                        item.pub_key_b64,
                        item.priv_key_b64,
                        item.signature_b64,
                        i64::from(item.reg_id),
                        item.ts,
                        item.version,
                    ])?;
                }
            }
            tx.execute(PRUNE_E2EE_SIGNED_PREKEY_SQL, [MAX_E2EE_SIGNED_PREKEYS])?;
        }

        {
            let mut pk_stmt = tx.prepare(UPSERT_E2EE_PREKEY_SQL)?;
            for item in &payload.e2ee_prekey {
                pk_stmt.execute(params![
                    i64::from(item.key_id),
                    item.pub_key_b64,
                    item.priv_key_b64,
                    i64::from(item.reg_id),
                    item.ts,
                    item.version,
                ])?;
            }
        }

        {
            let mut sess_stmt = tx.prepare(UPSERT_E2EE_SESSION_SQL)?;
            for item in &payload.e2ee_session {
                let identifier = item.identifier.trim();
                if identifier.is_empty() {
                    continue;
                }
                sess_stmt.execute(params![identifier, item.record_json, item.ts])?;
            }
        }

        {
            let mut meta_stmt = tx.prepare(UPSERT_E2EE_METADATA_SQL)?;
            for item in &payload.e2ee_metadata {
                let uid = item.uid.trim();
                if uid.is_empty() {
                    continue;
                }
                meta_stmt.execute(params![
                    uid,
                    item.devices_json,
                    item.status,
                    i32::from(item.rqd_reinit_all),
                    i32::from(item.waiting_ack),
                    item.e2d_err,
                    item.disable_ts,
                ])?;
            }
        }

        {
            let mut dec_stmt = tx.prepare(UPSERT_E2EE_DECIPHERED_SQL)?;
            for item in &payload.e2ee_deciphered {
                let key = item.msg_key.trim();
                if key.is_empty() {
                    continue;
                }
                dec_stmt.execute(params![key, item.content, item.ts])?;
            }
        }

        {
            let mut group_meta_stmt = tx.prepare(UPSERT_E2EE_GROUP_METADATA_SQL)?;
            for item in &payload.e2ee_group_metadata {
                let group_id = item.group_id.trim();
                if group_id.is_empty() {
                    continue;
                }
                group_meta_stmt.execute(params![
                    group_id,
                    item.status,
                    i32::from(item.sender_key_ready),
                    item.updated_at,
                ])?;
            }
        }

        {
            let mut sk_stmt = tx.prepare(UPSERT_E2EE_SENDER_KEY_SQL)?;
            for item in &payload.e2ee_sender_keys {
                let group_id = item.group_id.trim();
                let sender_uid = item.sender_uid.trim();
                if group_id.is_empty() || sender_uid.is_empty() {
                    continue;
                }
                let sender_key_name = if item.sender_key_name.trim().is_empty() {
                    format_sender_key_name(group_id, sender_uid)
                } else {
                    item.sender_key_name.trim().to_string()
                };
                sk_stmt.execute(params![
                    sender_key_name,
                    group_id,
                    sender_uid,
                    item.record_json,
                    item.updated_at,
                ])?;
            }
        }

        {
            let mut zcloud_stmt = tx.prepare(UPSERT_ZCLOUD_ITEM_SQL)?;
            for item in &payload.zcloud_items {
                execute_zcloud_item_upsert(&mut zcloud_stmt, item)?;
            }
        }

        {
            let mut kv_stmt = tx.prepare(
                "INSERT INTO kv_meta (key, value) VALUES (?1, ?2) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            )?;
            for (key, value) in &payload.kv_meta {
                if !is_backup_safe_kv_key(key) {
                    continue;
                }
                let final_value = if key == "custom_stickers_json"
                    && let Some(dir) = stickers_dir
                {
                    rewrite_custom_stickers_json(value, dir, &planned_sticker_paths)
                } else {
                    value.clone()
                };
                kv_stmt.execute(params![key, final_value])?;
            }
        }

        tx.commit()?;
        drop(conn);

        if let Some(dir) = stickers_dir
            && !pending_sticker_writes.is_empty()
        {
            std::fs::create_dir_all(dir)?;
            for (dest, bytes) in pending_sticker_writes {
                write_atomic(&dest, &bytes)?;
            }
        }
        Ok((imported_convs, imported_msgs))
    }

    /// Exports the full database backup via [`Self::export_full_backup_json`], encrypts it as a
    /// `.zbak` binary container (`ZBAK1\0` + 16-byte salt + 12-byte nonce + AES-256-GCM), and writes
    /// it atomically to `path`.
    pub fn export_encrypted_backup(&self, path: &Path, password: &str) -> Result<()> {
        self.export_encrypted_backup_with_stickers(path, password, None)
    }

    /// Exports the full database backup (optionally including custom sticker PNG assets from
    /// `stickers_dir`), encrypts it as a `.zbak` binary container, and writes it atomically to `path`.
    pub fn export_encrypted_backup_with_stickers(
        &self,
        path: &Path,
        password: &str,
        stickers_dir: Option<&Path>,
    ) -> Result<()> {
        self.export_encrypted_backup_with_owner(path, password, stickers_dir, "")
    }

    /// Exports and encrypts the full database backup as a `.zbak` container with `owner_uid` recorded.
    pub fn export_encrypted_backup_with_owner(
        &self,
        path: &Path,
        password: &str,
        stickers_dir: Option<&Path>,
        owner_uid: &str,
    ) -> Result<()> {
        if password.is_empty() {
            return Err(StoreError::InvalidInput(
                "Backup password must not be empty".to_string(),
            ));
        }

        let mut json_bytes = self
            .export_full_backup_json_internal(stickers_dir, true, owner_uid)?
            .into_bytes();
        let mut salt = [0u8; ZBAK_SALT_LEN];
        let mut nonce = [0u8; ZBAK_NONCE_LEN];
        rand::rngs::OsRng.fill_bytes(&mut salt);
        rand::rngs::OsRng.fill_bytes(&mut nonce);

        let mut key = [0u8; 32];
        pbkdf2_hmac_sha256(password.as_bytes(), &salt, ZBAK_PBKDF2_ITERATIONS, &mut key);
        let cipher_res = Aes256Gcm::new_from_slice(&key);
        key.fill(0);
        let cipher = cipher_res
            .map_err(|err| StoreError::Crypto(format!("AES-256-GCM key setup failed: {err}")))?;

        let ciphertext_res = cipher.encrypt((&nonce).into(), json_bytes.as_slice());
        json_bytes.fill(0);
        let ciphertext = ciphertext_res
            .map_err(|err| StoreError::Crypto(format!("Backup encryption failed: {err}")))?;

        let mut container = Vec::with_capacity(
            ZBAK_MAGIC.len() + ZBAK_SALT_LEN + ZBAK_NONCE_LEN + ciphertext.len(),
        );
        container.extend_from_slice(ZBAK_MAGIC);
        container.extend_from_slice(&salt);
        container.extend_from_slice(&nonce);
        container.extend_from_slice(&ciphertext);

        ensure_parent_dir(path)?;
        write_atomic(path, &container)
    }

    /// Reads, authenticates, and decrypts a `.zbak` backup file at `path` and restores its contents
    /// via [`Self::import_backup_json`].
    pub fn import_encrypted_backup(
        &self,
        path: &Path,
        password: &str,
    ) -> Result<BackupImportStats> {
        self.import_encrypted_backup_with_stickers(path, password, None)
    }

    /// Reads, authenticates, and decrypts a `.zbak` backup file at `path`, restoring database
    /// contents and any embedded custom sticker PNG assets into `stickers_dir`.
    pub fn import_encrypted_backup_with_stickers(
        &self,
        path: &Path,
        password: &str,
        stickers_dir: Option<&Path>,
    ) -> Result<BackupImportStats> {
        self.import_encrypted_backup_with_stickers_for_uid(path, password, stickers_dir, None)
    }

    /// Reads, authenticates, and decrypts a `.zbak` backup file at `path` and restores its contents
    /// after validating `payload.owner_uid` against `expected_uid` when both are non-empty.
    pub fn import_encrypted_backup_with_stickers_for_uid(
        &self,
        path: &Path,
        password: &str,
        stickers_dir: Option<&Path>,
        expected_uid: Option<&str>,
    ) -> Result<BackupImportStats> {
        if password.is_empty() {
            return Err(StoreError::InvalidInput(
                "Backup password must not be empty".to_string(),
            ));
        }

        let data = std::fs::read(path)?;
        if !is_encrypted_backup_bytes(&data) {
            return Err(StoreError::InvalidInput(
                "Invalid encrypted backup file header (expected .zbak format)".to_string(),
            ));
        }
        if data.len() < ZBAK_MIN_LEN {
            return Err(StoreError::InvalidInput(
                "Corrupted or truncated encrypted backup file".to_string(),
            ));
        }

        let salt_start = ZBAK_MAGIC.len();
        let nonce_start = salt_start + ZBAK_SALT_LEN;
        let ct_start = nonce_start + ZBAK_NONCE_LEN;
        let salt = &data[salt_start..nonce_start];
        let nonce: &[u8; ZBAK_NONCE_LEN] = data[nonce_start..ct_start]
            .try_into()
            .map_err(|_| StoreError::InvalidInput("Invalid encrypted backup nonce".to_string()))?;
        let ciphertext = &data[ct_start..];

        let mut key = [0u8; 32];
        pbkdf2_hmac_sha256(password.as_bytes(), salt, ZBAK_PBKDF2_ITERATIONS, &mut key);
        let cipher_res = Aes256Gcm::new_from_slice(&key);
        key.fill(0);
        let cipher = cipher_res
            .map_err(|err| StoreError::Crypto(format!("AES-256-GCM key setup failed: {err}")))?;

        let mut plaintext = cipher.decrypt(nonce.into(), ciphertext).map_err(|_| {
            StoreError::Crypto(
                "Incorrect backup password or corrupted encrypted backup file".to_string(),
            )
        })?;

        let import_res = match std::str::from_utf8(&plaintext) {
            Ok(raw_json) => {
                self.import_backup_json_with_stickers_for_uid(raw_json, stickers_dir, expected_uid)
            }
            Err(err) => Err(StoreError::InvalidInput(format!(
                "Decrypted backup payload is not valid UTF-8: {err}"
            ))),
        };
        plaintext.fill(0);

        let (imported_conversations, imported_messages) = import_res?;
        Ok(BackupImportStats {
            imported_conversations,
            imported_messages,
        })
    }

    /// Inserts a pending scheduled message and returns its generated row `id`.
    pub fn insert_scheduled_message(
        &self,
        thread_id: &str,
        thread_type: i32,
        text: &str,
        attachment_paths: &[String],
        send_at_ms: i64,
    ) -> Result<i64> {
        let trimmed_thread = thread_id.trim();
        if trimmed_thread.is_empty() {
            return Err(StoreError::InvalidInput(
                "Scheduled message requires a non-empty thread_id".to_string(),
            ));
        }
        let cleaned_paths: Vec<String> = attachment_paths
            .iter()
            .map(|p| p.trim())
            .filter(|p| !p.is_empty())
            .map(ToString::to_string)
            .collect();
        if text.trim().is_empty() && cleaned_paths.is_empty() {
            return Err(StoreError::InvalidInput(
                "Scheduled message requires text or at least one attachment".to_string(),
            ));
        }

        let attachment_paths_json = serde_json::to_string(&cleaned_paths)?;
        let created_at_ms = now_millis();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO scheduled_messages (
                thread_id, thread_type, text, attachment_paths_json,
                send_at_ms, status, error_text, created_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, 'pending', '', ?6)",
            params![
                trimmed_thread,
                thread_type,
                text,
                attachment_paths_json,
                send_at_ms,
                created_at_ms,
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Lists all scheduled messages ordered by `send_at_ms` ascending.
    pub fn list_scheduled_messages(&self) -> Result<Vec<DbScheduledMessage>> {
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {SCHEDULED_MESSAGE_COLUMNS} FROM scheduled_messages ORDER BY send_at_ms ASC, id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], map_scheduled_message_row)?;
        collect_rows(rows)
    }

    /// Lists pending scheduled messages whose `send_at_ms <= now_ms`, ordered oldest-due first.
    pub fn list_due_scheduled_messages(&self, now_ms: i64) -> Result<Vec<DbScheduledMessage>> {
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {SCHEDULED_MESSAGE_COLUMNS} FROM scheduled_messages \
             WHERE status = 'pending' AND send_at_ms <= ?1 \
             ORDER BY send_at_ms ASC, id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([now_ms], map_scheduled_message_row)?;
        collect_rows(rows)
    }

    /// Updates `status` and `error_text` for scheduled message `id`.
    pub fn mark_scheduled_message_status(
        &self,
        id: i64,
        status: &str,
        error_text: &str,
    ) -> Result<()> {
        let status = status.trim();
        if status.is_empty() {
            return Err(StoreError::InvalidInput(
                "Scheduled message status must not be empty".to_string(),
            ));
        }
        let conn = self.lock()?;
        conn.execute(
            "UPDATE scheduled_messages SET status = ?2, error_text = ?3 WHERE id = ?1",
            params![id, status, error_text],
        )?;
        Ok(())
    }

    /// Deletes scheduled message `id`, returning `true` if a row was removed.
    pub fn delete_scheduled_message(&self, id: i64) -> Result<bool> {
        let conn = self.lock()?;
        let changed = conn.execute("DELETE FROM scheduled_messages WHERE id = ?1", [id])?;
        Ok(changed > 0)
    }

    /// Reads and deserializes a JSON value from `kv_meta`, returning `Ok(None)` when absent or blank.
    pub fn load_kv_json<T: serde::de::DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let Some(raw) = self.get_kv(key)? else {
            return Ok(None);
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        Ok(Some(serde_json::from_str(trimmed)?))
    }

    /// Serializes `value` as JSON and writes it under `key` in `kv_meta`.
    pub fn save_kv_json<T: Serialize + ?Sized>(&self, key: &str, value: &T) -> Result<()> {
        let json = serde_json::to_string(value)?;
        self.set_kv(key, &json)
    }

    /// Loads per-thread board sync versions (`thread_key -> version`) from `kv_meta`.
    pub fn load_board_versions(&self) -> Result<HashMap<String, i64>> {
        Ok(self.load_kv_json(KV_BOARD_VERSIONS)?.unwrap_or_default())
    }

    /// Persists per-thread board sync versions (`thread_key -> version`) in `kv_meta`.
    pub fn save_board_versions(&self, versions: &HashMap<String, i64>) -> Result<()> {
        self.save_kv_json(KV_BOARD_VERSIONS, versions)
    }

    /// Persists the serialized pinned topics cache JSON in `kv_meta`.
    pub fn save_pinned_topics_json(&self, cache_json: &str) -> Result<()> {
        self.set_kv(KV_PINNED_TOPICS_CACHE, cache_json)
    }

    /// Loads the serialized pinned topics cache JSON from `kv_meta`, returning `None` if absent or blank.
    pub fn load_pinned_topics_json(&self) -> Result<Option<String>> {
        Ok(self
            .get_kv(KV_PINNED_TOPICS_CACHE)?
            .filter(|s| !s.trim().is_empty()))
    }

    /// Loads recently used GIF items from `kv_meta`.
    pub fn load_gif_recents(&self) -> Result<Vec<GifItem>> {
        Ok(self.load_kv_json(KV_GIF_RECENTS)?.unwrap_or_default())
    }

    /// Persists recently used GIF items in `kv_meta`.
    pub fn save_gif_recents(&self, items: &[GifItem]) -> Result<()> {
        self.save_kv_json(KV_GIF_RECENTS, items)
    }

    /// Loads favorited GIF items from `kv_meta`.
    pub fn load_gif_favorites(&self) -> Result<Vec<GifItem>> {
        Ok(self.load_kv_json(KV_GIF_FAVORITES)?.unwrap_or_default())
    }

    /// Persists favorited GIF items in `kv_meta`.
    pub fn save_gif_favorites(&self, items: &[GifItem]) -> Result<()> {
        self.save_kv_json(KV_GIF_FAVORITES, items)
    }

    /// Loads recent sticker items from `kv_meta`.
    pub fn load_recent_stickers(&self) -> Result<Vec<StickerDetail>> {
        Ok(self.load_kv_json(KV_RECENT_STICKERS)?.unwrap_or_default())
    }

    /// Persists recent sticker items in `kv_meta`.
    pub fn save_recent_stickers(&self, items: &[StickerDetail]) -> Result<()> {
        self.save_kv_json(KV_RECENT_STICKERS, items)
    }

    /// Loads recent sticker last-used timestamps (epoch ms) keyed by sticker ID from `kv_meta`.
    pub fn load_recent_sticker_timestamps(&self) -> Result<HashMap<i64, i64>> {
        Ok(self.load_kv_json(KV_RECENT_STICKERS_TS)?.unwrap_or_default())
    }

    /// Persists recent sticker last-used timestamps (epoch ms) keyed by sticker ID in `kv_meta`.
    pub fn save_recent_sticker_timestamps(&self, map: &HashMap<i64, i64>) -> Result<()> {
        self.save_kv_json(KV_RECENT_STICKERS_TS, map)
    }

    /// Returns `(content_json, extra_json, ts)` for the newest self-sent non-deleted/non-recalled stickers.
    pub fn list_recent_self_sticker_messages(
        &self,
        limit: usize,
    ) -> Result<Vec<(String, String, i64)>> {
        let clamped = limit.clamp(1, 500) as i64;
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT content_json, extra_json, ts
             FROM messages
             WHERE is_self = 1
               AND msg_type = 'chat.sticker'
               AND is_deleted = 0
               AND is_recalled = 0
             ORDER BY ts DESC, id DESC
             LIMIT ?1",
        )?;
        let rows = stmt
            .query_map([clamped], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Loads favorited sticker items from `kv_meta`.
    pub fn load_favorite_stickers(&self) -> Result<Vec<StickerDetail>> {
        Ok(self.load_kv_json(KV_FAVORITE_STICKERS)?.unwrap_or_default())
    }

    /// Persists favorited sticker items in `kv_meta`.
    pub fn save_favorite_stickers(&self, items: &[StickerDetail]) -> Result<()> {
        self.save_kv_json(KV_FAVORITE_STICKERS, items)
    }

    /// Loads user-defined Cloud custom tag names from `kv_meta`.
    pub fn load_cloud_custom_tags(&self) -> Result<Vec<String>> {
        let parsed: Vec<String> = self.load_kv_json(KV_CLOUD_CUSTOM_TAGS)?.unwrap_or_default();
        Ok(dedup_nonempty_strings(&parsed))
    }

    /// Persists deduplicated user-defined Cloud custom tag names in `kv_meta`.
    pub fn save_cloud_custom_tags(&self, tags: &[String]) -> Result<()> {
        let normalized = dedup_nonempty_strings(tags);
        self.save_kv_json(KV_CLOUD_CUSTOM_TAGS, &normalized)
    }

    /// Loads locally stored To-Do comments keyed by `todo_id` from `kv_meta`.
    pub fn load_todo_comments_local(&self) -> Result<HashMap<String, Vec<DbTodoComment>>> {
        Ok(self.load_kv_json(KV_TODO_COMMENTS_LOCAL)?.unwrap_or_default())
    }

    /// Persists locally stored To-Do comments keyed by `todo_id` in `kv_meta`.
    pub fn save_todo_comments_local(
        &self,
        comments: &HashMap<String, Vec<DbTodoComment>>,
    ) -> Result<()> {
        self.save_kv_json(KV_TODO_COMMENTS_LOCAL, comments)
    }

    /// Loads the synced `recent_search_version` counter from `kv_meta` (defaults to `0`).
    pub fn load_recent_search_version(&self) -> Result<i64> {
        let Some(raw) = self.get_kv(KV_RECENT_SEARCH_VERSION)? else {
            return Ok(0);
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(0);
        }
        serde_json::from_str::<i64>(trimmed).map_err(StoreError::from)
    }

    /// Persists `recent_search_version` in `kv_meta`.
    pub fn save_recent_search_version(&self, version: i64) -> Result<()> {
        self.save_kv_json(KV_RECENT_SEARCH_VERSION, &version)
    }

    /// Inserts or updates a cached voice-to-text transcript for `msg_key`.
    pub fn upsert_voice_transcript(&self, msg_key: &str, text: &str) -> Result<()> {
        let key = msg_key.trim();
        if key.is_empty() {
            return Ok(());
        }
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO voice_transcripts (msg_key, text, updated_at) VALUES (?1, ?2, ?3) \
             ON CONFLICT(msg_key) DO UPDATE SET text = excluded.text, updated_at = excluded.updated_at",
            params![key, text, now_millis()],
        )?;
        Ok(())
    }

    /// Loads all persisted voice-to-text transcripts keyed by `msg_key`.
    pub fn load_all_voice_transcripts(&self) -> Result<HashMap<String, String>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare("SELECT msg_key, text FROM voice_transcripts")?;
        let mut rows = stmt.query([])?;
        let mut out = HashMap::new();
        while let Some(row) = rows.next()? {
            out.insert(row.get(0)?, row.get(1)?);
        }
        Ok(out)
    }

    /// Deletes any cached voice-to-text transcript for `msg_key`.
    pub fn delete_voice_transcript(&self, msg_key: &str) -> Result<()> {
        let key = msg_key.trim();
        if key.is_empty() {
            return Ok(());
        }
        let conn = self.lock()?;
        conn.execute("DELETE FROM voice_transcripts WHERE msg_key = ?1", [key])?;
        Ok(())
    }

    /// Inserts or updates a cached message translation for `(msg_key, target_lang)`.
    pub fn upsert_message_translation(
        &self,
        msg_key: &str,
        target_lang: &str,
        translated_text: &str,
    ) -> Result<()> {
        let key = msg_key.trim();
        let lang = target_lang.trim();
        if key.is_empty() || lang.is_empty() {
            return Ok(());
        }
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO message_translations (msg_key, target_lang, translated_text, updated_at) \
             VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT(msg_key, target_lang) DO UPDATE SET \
                 translated_text = excluded.translated_text, \
                 updated_at = excluded.updated_at",
            params![key, lang, translated_text, now_millis()],
        )?;
        Ok(())
    }

    /// Loads all persisted message translations keyed by `(msg_key, target_lang)`.
    pub fn load_all_message_translations(&self) -> Result<HashMap<(String, String), String>> {
        let conn = self.lock()?;
        let mut stmt =
            conn.prepare("SELECT msg_key, target_lang, translated_text FROM message_translations")?;
        let mut rows = stmt.query([])?;
        let mut out = HashMap::new();
        while let Some(row) = rows.next()? {
            out.insert((row.get(0)?, row.get(1)?), row.get(2)?);
        }
        Ok(out)
    }

    /// Deletes all cached message translations for `msg_key`.
    pub fn delete_message_translation(&self, msg_key: &str) -> Result<()> {
        let key = msg_key.trim();
        if key.is_empty() {
            return Ok(());
        }
        let conn = self.lock()?;
        conn.execute("DELETE FROM message_translations WHERE msg_key = ?1", [key])?;
        Ok(())
    }

    /// Checkpoints the SQLite WAL and compacts the database file.
    pub fn vacuum_and_checkpoint(&self) -> Result<()> {
        let conn = self.lock()?;
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;")?;
        Ok(())
    }

    /// Inserts or updates an `E2EE` identity keypair in `e2ee_identity`.
    pub fn upsert_e2ee_identity(&self, item: &DbE2eeIdentity) -> Result<()> {
        let key_id = item.key_id.trim();
        if key_id.is_empty() {
            return Ok(());
        }
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO e2ee_identity (key_id, pub_key_b64, priv_key_b64, reg_id, ts, version) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT(key_id) DO UPDATE SET \
                 pub_key_b64 = excluded.pub_key_b64, \
                 priv_key_b64 = excluded.priv_key_b64, \
                 reg_id = excluded.reg_id, \
                 ts = excluded.ts, \
                 version = excluded.version",
            params![
                key_id,
                item.pub_key_b64,
                item.priv_key_b64,
                i64::from(item.reg_id),
                item.ts,
                item.version,
            ],
        )?;
        Ok(())
    }

    /// Fetches an `E2EE` identity keypair by `key_id` from `e2ee_identity`.
    pub fn get_e2ee_identity(&self, key_id: &str) -> Result<Option<DbE2eeIdentity>> {
        let trimmed = key_id.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let conn = self.lock()?;
        conn.query_row(
            "SELECT key_id, pub_key_b64, priv_key_b64, reg_id, ts, version \
             FROM e2ee_identity WHERE key_id = ?1",
            [trimmed],
            map_e2ee_identity_row,
        )
        .optional()
        .map_err(StoreError::from)
    }

    /// Inserts or updates a signed prekey in `e2ee_signed_prekey`, keeping at most the 20 most recent rows.
    pub fn upsert_e2ee_signed_prekey(&self, item: &DbE2eeKeyRecord) -> Result<()> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO e2ee_signed_prekey \
             (key_id, pub_key_b64, priv_key_b64, signature_b64, reg_id, ts, version) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
             ON CONFLICT(key_id) DO UPDATE SET \
                 pub_key_b64 = excluded.pub_key_b64, \
                 priv_key_b64 = excluded.priv_key_b64, \
                 signature_b64 = excluded.signature_b64, \
                 reg_id = excluded.reg_id, \
                 ts = excluded.ts, \
                 version = excluded.version",
            params![
                i64::from(item.key_id),
                item.pub_key_b64,
                item.priv_key_b64,
                item.signature_b64,
                i64::from(item.reg_id),
                item.ts,
                item.version,
            ],
        )?;
        tx.execute(
            "DELETE FROM e2ee_signed_prekey \
             WHERE key_id NOT IN ( \
                 SELECT key_id FROM e2ee_signed_prekey \
                 ORDER BY ts DESC, key_id DESC LIMIT ?1 \
             )",
            [MAX_E2EE_SIGNED_PREKEYS],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Fetches a signed prekey by `key_id` from `e2ee_signed_prekey`.
    pub fn get_e2ee_signed_prekey(&self, key_id: u32) -> Result<Option<DbE2eeKeyRecord>> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT key_id, pub_key_b64, priv_key_b64, signature_b64, reg_id, ts, version \
             FROM e2ee_signed_prekey WHERE key_id = ?1",
            [i64::from(key_id)],
            map_e2ee_signed_prekey_row,
        )
        .optional()
        .map_err(StoreError::from)
    }

    /// Inserts or updates a batch of one-time prekeys in `e2ee_prekey`.
    pub fn upsert_e2ee_prekeys_batch(&self, items: &[DbE2eeKeyRecord]) -> Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO e2ee_prekey (key_id, pub_key_b64, priv_key_b64, reg_id, ts, version) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                 ON CONFLICT(key_id) DO UPDATE SET \
                     pub_key_b64 = excluded.pub_key_b64, \
                     priv_key_b64 = excluded.priv_key_b64, \
                     reg_id = excluded.reg_id, \
                     ts = excluded.ts, \
                     version = excluded.version",
            )?;
            for item in items {
                stmt.execute(params![
                    i64::from(item.key_id),
                    item.pub_key_b64,
                    item.priv_key_b64,
                    i64::from(item.reg_id),
                    item.ts,
                    item.version,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Fetches a one-time prekey by `key_id` from `e2ee_prekey`.
    pub fn get_e2ee_prekey(&self, key_id: u32) -> Result<Option<DbE2eeKeyRecord>> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT key_id, pub_key_b64, priv_key_b64, reg_id, ts, version \
             FROM e2ee_prekey WHERE key_id = ?1",
            [i64::from(key_id)],
            map_e2ee_prekey_row,
        )
        .optional()
        .map_err(StoreError::from)
    }

    /// Deletes a consumed one-time prekey by `key_id` from `e2ee_prekey`.
    pub fn delete_e2ee_prekey(&self, key_id: u32) -> Result<()> {
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM e2ee_prekey WHERE key_id = ?1",
            [i64::from(key_id)],
        )?;
        Ok(())
    }

    /// Inserts or updates a serialized `E2EE` session record in `e2ee_session`.
    pub fn upsert_e2ee_session(&self, identifier: &str, record_json: &str, ts: i64) -> Result<()> {
        let trimmed = identifier.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO e2ee_session (identifier, record_json, ts) VALUES (?1, ?2, ?3) \
             ON CONFLICT(identifier) DO UPDATE SET \
                 record_json = excluded.record_json, \
                 ts = excluded.ts",
            params![trimmed, record_json, ts],
        )?;
        Ok(())
    }

    /// Fetches a serialized `E2EE` session record by `identifier` from `e2ee_session`.
    pub fn get_e2ee_session(&self, identifier: &str) -> Result<Option<String>> {
        let trimmed = identifier.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let conn = self.lock()?;
        conn.query_row(
            "SELECT record_json FROM e2ee_session WHERE identifier = ?1",
            [trimmed],
            |row| row.get(0),
        )
        .optional()
        .map_err(StoreError::from)
    }

    /// Deletes all `E2EE` sessions matching `"{uid}_%"`, returning the deleted row count.
    pub fn delete_e2ee_sessions_for_uid(&self, uid: &str) -> Result<usize> {
        let trimmed = uid.trim();
        if trimmed.is_empty() {
            return Ok(0);
        }
        let mut pattern = String::with_capacity(trimmed.len() + 4);
        push_escaped_like(&mut pattern, trimmed);
        pattern.push_str("\\_%");
        let conn = self.lock()?;
        let removed = conn.execute(
            "DELETE FROM e2ee_session WHERE identifier LIKE ?1 ESCAPE '\\'",
            [pattern],
        )?;
        Ok(removed)
    }

    /// Inserts or updates per-user `E2EE` metadata in `e2ee_metadata`.
    pub fn upsert_e2ee_metadata(&self, item: &DbE2eeMetadata) -> Result<()> {
        let uid = item.uid.trim();
        if uid.is_empty() {
            return Ok(());
        }
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO e2ee_metadata \
             (uid, devices_json, status, rqd_reinit_all, waiting_ack, e2d_err, disable_ts) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
             ON CONFLICT(uid) DO UPDATE SET \
                 devices_json = excluded.devices_json, \
                 status = excluded.status, \
                 rqd_reinit_all = excluded.rqd_reinit_all, \
                 waiting_ack = excluded.waiting_ack, \
                 e2d_err = excluded.e2d_err, \
                 disable_ts = excluded.disable_ts",
            params![
                uid,
                item.devices_json,
                item.status,
                i32::from(item.rqd_reinit_all),
                i32::from(item.waiting_ack),
                item.e2d_err,
                item.disable_ts,
            ],
        )?;
        Ok(())
    }

    /// Fetches per-user `E2EE` metadata by `uid` from `e2ee_metadata`.
    pub fn get_e2ee_metadata(&self, uid: &str) -> Result<Option<DbE2eeMetadata>> {
        let trimmed = uid.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let conn = self.lock()?;
        conn.query_row(
            "SELECT uid, devices_json, status, rqd_reinit_all, waiting_ack, e2d_err, disable_ts \
             FROM e2ee_metadata WHERE uid = ?1",
            [trimmed],
            map_e2ee_metadata_row,
        )
        .optional()
        .map_err(StoreError::from)
    }

    /// Lists all persisted `E2EE` metadata entries ordered by `uid`.
    pub fn list_e2ee_metadata(&self) -> Result<Vec<DbE2eeMetadata>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT uid, devices_json, status, rqd_reinit_all, waiting_ack, e2d_err, disable_ts \
             FROM e2ee_metadata ORDER BY uid ASC",
        )?;
        let rows = stmt.query_map([], map_e2ee_metadata_row)?;
        collect_rows(rows)
    }

    /// Inserts or updates a deciphered `E2EE` message payload cache entry in `e2ee_deciphered`.
    pub fn upsert_e2ee_deciphered(&self, msg_key: &str, content: &str, ts_ms: i64) -> Result<()> {
        let key = msg_key.trim();
        if key.is_empty() {
            return Ok(());
        }
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO e2ee_deciphered (msg_key, content, ts) VALUES (?1, ?2, ?3) \
             ON CONFLICT(msg_key) DO UPDATE SET \
                 content = excluded.content, \
                 ts = excluded.ts",
            params![key, content, ts_ms],
        )?;
        Ok(())
    }

    /// Fetches cached deciphered `E2EE` payload content by `msg_key`.
    pub fn get_e2ee_deciphered(&self, msg_key: &str) -> Result<Option<String>> {
        let key = msg_key.trim();
        if key.is_empty() {
            return Ok(None);
        }
        let conn = self.lock()?;
        conn.query_row(
            "SELECT content FROM e2ee_deciphered WHERE msg_key = ?1",
            [key],
            |row| row.get(0),
        )
        .optional()
        .map_err(StoreError::from)
    }

    /// Deletes cached deciphered `E2EE` entries older than `cutoff_ms`, returning deleted count.
    pub fn prune_e2ee_deciphered(&self, cutoff_ms: i64) -> Result<usize> {
        let conn = self.lock()?;
        let removed = conn.execute("DELETE FROM e2ee_deciphered WHERE ts < ?1", [cutoff_ms])?;
        Ok(removed)
    }

    /// Fetches per-group `E2EE` metadata by `group_id` from `e2ee_group_metadata`.
    pub fn get_e2ee_group_metadata(
        &self,
        group_id: &str,
    ) -> Result<Option<StoredE2eeGroupMetadata>> {
        let trimmed = group_id.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let conn = self.lock()?;
        conn.query_row(
            "SELECT group_id, status, sender_key_ready, updated_at \
             FROM e2ee_group_metadata WHERE group_id = ?1",
            [trimmed],
            map_e2ee_group_metadata_row,
        )
        .optional()
        .map_err(StoreError::from)
    }

    /// Inserts or updates per-group `E2EE` metadata in `e2ee_group_metadata`.
    pub fn upsert_e2ee_group_metadata(&self, meta: &StoredE2eeGroupMetadata) -> Result<()> {
        let group_id = meta.group_id.trim();
        if group_id.is_empty() {
            return Ok(());
        }
        let conn = self.lock()?;
        conn.execute(
            UPSERT_E2EE_GROUP_METADATA_SQL,
            params![
                group_id,
                meta.status,
                i32::from(meta.sender_key_ready),
                meta.updated_at,
            ],
        )?;
        Ok(())
    }

    /// Lists all persisted group `E2EE` metadata entries ordered by `group_id`.
    pub fn list_e2ee_group_metadata(&self) -> Result<Vec<StoredE2eeGroupMetadata>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT group_id, status, sender_key_ready, updated_at \
             FROM e2ee_group_metadata ORDER BY group_id ASC",
        )?;
        let rows = stmt.query_map([], map_e2ee_group_metadata_row)?;
        collect_rows(rows)
    }

    /// Deletes per-group `E2EE` metadata by `group_id` from `e2ee_group_metadata`.
    pub fn delete_e2ee_group_metadata(&self, group_id: &str) -> Result<()> {
        let trimmed = group_id.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM e2ee_group_metadata WHERE group_id = ?1",
            [trimmed],
        )?;
        Ok(())
    }

    /// Loads a serialized Signal `SenderKey` record for `(group_id, sender_uid)`.
    pub fn load_e2ee_sender_key(&self, group_id: &str, sender_uid: &str) -> Result<Option<String>> {
        let group_id = group_id.trim();
        let sender_uid = sender_uid.trim();
        if group_id.is_empty() || sender_uid.is_empty() {
            return Ok(None);
        }
        let sender_key_name = format_sender_key_name(group_id, sender_uid);
        let conn = self.lock()?;
        conn.query_row(
            "SELECT record_json FROM e2ee_sender_key WHERE sender_key_name = ?1",
            [sender_key_name],
            |row| row.get(0),
        )
        .optional()
        .map_err(StoreError::from)
    }

    /// Stores or updates a serialized Signal `SenderKey` record for `(group_id, sender_uid)`.
    pub fn store_e2ee_sender_key(
        &self,
        group_id: &str,
        sender_uid: &str,
        record_json: &str,
    ) -> Result<()> {
        let group_id = group_id.trim();
        let sender_uid = sender_uid.trim();
        if group_id.is_empty() || sender_uid.is_empty() {
            return Ok(());
        }
        let sender_key_name = format_sender_key_name(group_id, sender_uid);
        let updated_at = now_millis();
        let conn = self.lock()?;
        conn.execute(
            UPSERT_E2EE_SENDER_KEY_SQL,
            params![sender_key_name, group_id, sender_uid, record_json, updated_at],
        )?;
        Ok(())
    }

    /// Lists all persisted Signal `SenderKey` records belonging to `group_id`.
    pub fn list_e2ee_sender_keys_for_group(
        &self,
        group_id: &str,
    ) -> Result<Vec<StoredE2eeSenderKey>> {
        let group_id = group_id.trim();
        if group_id.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT sender_key_name, group_id, sender_uid, record_json, updated_at \
             FROM e2ee_sender_key WHERE group_id = ?1 \
             ORDER BY sender_uid ASC, sender_key_name ASC",
        )?;
        let rows = stmt.query_map([group_id], map_e2ee_sender_key_row)?;
        collect_rows(rows)
    }

    /// Deletes a single Signal `SenderKey` record for `(group_id, sender_uid)`.
    pub fn delete_e2ee_sender_key(&self, group_id: &str, sender_uid: &str) -> Result<()> {
        let group_id = group_id.trim();
        let sender_uid = sender_uid.trim();
        if group_id.is_empty() || sender_uid.is_empty() {
            return Ok(());
        }
        let sender_key_name = format_sender_key_name(group_id, sender_uid);
        let conn = self.lock()?;
        conn.execute(
            "DELETE FROM e2ee_sender_key WHERE sender_key_name = ?1",
            [sender_key_name],
        )?;
        Ok(())
    }

    /// Deletes all Signal `SenderKey` records for `group_id`, returning the deleted row count.
    pub fn delete_e2ee_sender_keys_for_group(&self, group_id: &str) -> Result<usize> {
        let group_id = group_id.trim();
        if group_id.is_empty() {
            return Ok(0);
        }
        let conn = self.lock()?;
        let removed = conn.execute(
            "DELETE FROM e2ee_sender_key WHERE group_id = ?1",
            [group_id],
        )?;
        Ok(removed)
    }

    /// Loads a serialized Signal `SenderKey` record for `(group_id, sender_uid, device_id)`,
    /// optionally falling back to the legacy `(group_id, sender_uid)` record.
    pub fn load_e2ee_sender_key_for_device(
        &self,
        group_id: &str,
        sender_uid: &str,
        device_id: i32,
        allow_legacy_fallback: bool,
    ) -> Result<Option<String>> {
        let group_id = group_id.trim();
        let sender_uid = sender_uid.trim();
        if group_id.is_empty() || sender_uid.is_empty() {
            return Ok(None);
        }
        let device_key = format_sender_key_name_for_device(group_id, sender_uid, device_id);
        let conn = self.lock()?;
        let device_record: Option<String> = conn
            .query_row(
                "SELECT record_json FROM e2ee_sender_key WHERE sender_key_name = ?1",
                [device_key],
                |row| row.get(0),
            )
            .optional()?;
        if device_record.is_some() || !allow_legacy_fallback {
            return Ok(device_record);
        }
        let legacy_key = format_sender_key_name(group_id, sender_uid);
        conn.query_row(
            "SELECT record_json FROM e2ee_sender_key WHERE sender_key_name = ?1",
            [legacy_key],
            |row| row.get(0),
        )
        .optional()
        .map_err(StoreError::from)
    }

    /// Stores or updates a serialized Signal `SenderKey` record for `(group_id, sender_uid, device_id)`.
    pub fn store_e2ee_sender_key_for_device(
        &self,
        group_id: &str,
        sender_uid: &str,
        device_id: i32,
        record_json: &str,
    ) -> Result<()> {
        let group_id = group_id.trim();
        let sender_uid = sender_uid.trim();
        if group_id.is_empty() || sender_uid.is_empty() {
            return Ok(());
        }
        let sender_key_name = format_sender_key_name_for_device(group_id, sender_uid, device_id);
        let updated_at = now_millis();
        let conn = self.lock()?;
        conn.execute(
            UPSERT_E2EE_SENDER_KEY_SQL,
            params![sender_key_name, group_id, sender_uid, record_json, updated_at],
        )?;
        Ok(())
    }

    /// Deletes all Signal `SenderKey` records (device-scoped and legacy) for `(group_id, sender_uid)`.
    pub fn delete_e2ee_sender_keys_for_member(
        &self,
        group_id: &str,
        sender_uid: &str,
    ) -> Result<usize> {
        let group_id = group_id.trim();
        let sender_uid = sender_uid.trim();
        if group_id.is_empty() || sender_uid.is_empty() {
            return Ok(0);
        }
        let conn = self.lock()?;
        let removed = conn.execute(
            "DELETE FROM e2ee_sender_key WHERE group_id = ?1 AND sender_uid = ?2",
            params![group_id, sender_uid],
        )?;
        Ok(removed)
    }

    /// Inserts or updates a batch of `ZCloud` items in `zcloud_items`.
    pub fn upsert_zcloud_items(&self, items: &[DbZCloudItem]) -> Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(UPSERT_ZCLOUD_ITEM_SQL)?;
            for item in items {
                execute_zcloud_item_upsert(&mut stmt, item)?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Fetches a single `ZCloud` item by `noise_id` from `zcloud_items`.
    pub fn get_zcloud_item_by_noise_id(&self, noise_id: &str) -> Result<Option<DbZCloudItem>> {
        let trimmed = noise_id.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        let conn = self.lock()?;
        let sql = format!("SELECT {ZCLOUD_ITEM_COLUMNS} FROM zcloud_items WHERE noise_id = ?1");
        conn.query_row(&sql, [trimmed], map_zcloud_item_row)
            .optional()
            .map_err(StoreError::from)
    }

    /// Deletes `ZCloud` items matching any key in `z_keys`, returning deleted row count.
    pub fn delete_zcloud_items_by_zkeys(&self, z_keys: &[String]) -> Result<usize> {
        self.delete_zcloud_items_by_column("z_key", z_keys)
    }

    /// Deletes `ZCloud` items matching any ID in `noise_ids`, returning deleted row count.
    pub fn delete_zcloud_items_by_noise_ids(&self, noise_ids: &[String]) -> Result<usize> {
        self.delete_zcloud_items_by_column("noise_id", noise_ids)
    }

    fn delete_zcloud_items_by_column(&self, column: &str, values: &[String]) -> Result<usize> {
        let keys: Vec<&str> = values
            .iter()
            .map(|k| k.trim())
            .filter(|k| !k.is_empty())
            .collect();
        if keys.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let mut removed = 0usize;
        for chunk in keys.chunks(500) {
            let placeholders = (1..=chunk.len())
                .map(|idx| format!("?{idx}"))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!("DELETE FROM zcloud_items WHERE {column} IN ({placeholders})");
            removed += tx.execute(&sql, params_from_iter(chunk.iter().copied()))?;
        }
        tx.commit()?;
        Ok(removed)
    }

    /// Reads a persisted `ZCloud` sync cursor value from `kv_meta` by `cursor_key`.
    pub fn get_zcloud_cursor(&self, cursor_key: &str) -> Result<Option<String>> {
        let Some(kv_key) = zcloud_cursor_kv_key(cursor_key) else {
            return Ok(None);
        };
        self.get_kv(&kv_key)
    }

    /// Persists a `ZCloud` sync cursor value in `kv_meta` under `cursor_key`.
    pub fn set_zcloud_cursor(&self, cursor_key: &str, value: &str) -> Result<()> {
        let Some(kv_key) = zcloud_cursor_kv_key(cursor_key) else {
            return Ok(());
        };
        self.set_kv(&kv_key, value)
    }

    /// Deletes `ZCloud` items in `(thread_id, thread_type)` with `ts <= max_ts_ms`, returning deleted count.
    pub fn delete_zcloud_items_for_thread_before(
        &self,
        thread_id: &str,
        thread_type: i32,
        max_ts_ms: i64,
    ) -> Result<usize> {
        let trimmed = thread_id.trim();
        if trimmed.is_empty() {
            return Ok(0);
        }
        let conn = self.lock()?;
        let removed = conn.execute(
            "DELETE FROM zcloud_items WHERE thread_id = ?1 AND thread_type = ?2 AND ts <= ?3",
            params![trimmed, thread_type, max_ts_ms],
        )?;
        Ok(removed)
    }

    /// Deletes all rows from `zcloud_items`, returning the deleted row count.
    pub fn clear_zcloud_items(&self) -> Result<usize> {
        let conn = self.lock()?;
        let removed = conn.execute("DELETE FROM zcloud_items", [])?;
        Ok(removed)
    }

    /// Lists `ZCloud` items filtered by optional `thread_id`, `thread_type`, and `msg_type_prefix`.
    pub fn list_zcloud_items(
        &self,
        thread_id: Option<&str>,
        thread_type: Option<i32>,
        msg_type_prefix: Option<&str>,
        sort_by_size: bool,
        desc: bool,
        limit: usize,
    ) -> Result<Vec<DbZCloudItem>> {
        self.list_zcloud_items_filtered(
            thread_id,
            thread_type,
            msg_type_prefix,
            sort_by_size,
            desc,
            false,
            0,
            limit,
        )
    }

    /// Lists `ZCloud` items with optional thread/type/prefix filters, hidden-thread exclusion, and `offset`/`limit` pagination.
    #[allow(clippy::too_many_arguments)]
    pub fn list_zcloud_items_filtered(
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
        if limit == 0 {
            return Ok(Vec::new());
        }

        let mut conditions = String::from("1 = 1 ");
        let mut params_vec: Vec<rusqlite::types::Value> = Vec::new();

        if let Some(tid) = thread_id.map(str::trim).filter(|s| !s.is_empty()) {
            let p = params_vec.len() + 1;
            conditions.push_str(&format!("AND thread_id = ?{p} "));
            params_vec.push(rusqlite::types::Value::Text(tid.to_string()));
        }

        if let Some(tt) = thread_type {
            let p = params_vec.len() + 1;
            conditions.push_str(&format!("AND thread_type = ?{p} "));
            params_vec.push(rusqlite::types::Value::Integer(i64::from(tt)));
        }

        if let Some(prefix) = msg_type_prefix.map(str::trim).filter(|s| !s.is_empty()) {
            let p = params_vec.len() + 1;
            conditions.push_str(&format!("AND msg_type LIKE ?{p} ESCAPE '\\' "));
            params_vec.push(rusqlite::types::Value::Text(escape_like_prefix(prefix)));
        }

        if exclude_hidden_threads {
            conditions.push_str(
                "AND NOT EXISTS ( \
                    SELECT 1 FROM conversations c \
                    WHERE c.thread_id = zcloud_items.thread_id \
                      AND c.thread_type = zcloud_items.thread_type \
                      AND c.is_hidden != 0 \
                ) ",
            );
        }

        let dir = if desc { "DESC" } else { "ASC" };
        let order_by = if sort_by_size {
            format!("media_size {dir}, ts DESC, noise_id ASC")
        } else {
            format!("ts {dir}, noise_id {dir}")
        };

        let limit_param = params_vec.len() + 1;
        params_vec.push(rusqlite::types::Value::Integer(
            i64::try_from(limit).unwrap_or(i64::MAX),
        ));
        let offset_param = params_vec.len() + 1;
        params_vec.push(rusqlite::types::Value::Integer(
            i64::try_from(offset).unwrap_or(i64::MAX),
        ));

        let conn = self.lock()?;
        let sql = format!(
            "SELECT {ZCLOUD_ITEM_COLUMNS} FROM zcloud_items \
             WHERE {conditions} \
             ORDER BY {order_by} LIMIT ?{limit_param} OFFSET ?{offset_param}"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(params_vec), map_zcloud_item_row)?;
        collect_rows(rows)
    }

    /// Returns the most recent `noise_id` in `zcloud_items` ordered by `ts DESC, rowid DESC`.
    pub fn get_zcloud_last_noise_id(&self) -> Result<Option<String>> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT noise_id FROM zcloud_items ORDER BY ts DESC, rowid DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(StoreError::from)
    }

    /// Returns total `ZCloud` media bytes and item count from `zcloud_items`.
    pub fn get_zcloud_local_usage(&self) -> Result<(i64, usize)> {
        self.get_zcloud_local_usage_filtered(false)
    }

    /// Returns total `ZCloud` media bytes and item count from `zcloud_items`, optionally excluding
    /// items whose `(thread_id, thread_type)` belongs to a hidden conversation (`conversations.is_hidden != 0`).
    pub fn get_zcloud_local_usage_filtered(&self, exclude_hidden_threads: bool) -> Result<(i64, usize)> {
        let conn = self.lock()?;
        let sql = if exclude_hidden_threads {
            "SELECT COALESCE(SUM(MAX(0, z.media_size)), 0), COUNT(1) \
             FROM zcloud_items z \
             WHERE NOT EXISTS ( \
                 SELECT 1 FROM conversations c \
                 WHERE c.thread_id = z.thread_id \
                   AND c.thread_type = z.thread_type \
                   AND c.is_hidden != 0 \
             )"
        } else {
            "SELECT COALESCE(SUM(MAX(0, media_size)), 0), COUNT(1) FROM zcloud_items"
        };
        let (total_bytes, count): (i64, i64) =
            conn.query_row(sql, [], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok((total_bytes, usize::try_from(count.max(0)).unwrap_or(usize::MAX)))
    }

    /// Clears all account data tables inside a transaction while preserving UI settings, Desktop continuity keys, and `schema_version`.
    pub fn clear_all_account_data(&self) -> Result<()> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        tx.execute_batch(
            "
            DELETE FROM messages;
            DELETE FROM conversations;
            DELETE FROM groups;
            DELETE FROM users;
            DELETE FROM media_store_cache;
            DELETE FROM sticker_cache;
            DELETE FROM quick_messages;
            DELETE FROM board_items_cache;
            DELETE FROM drafts;
            DELETE FROM cloud_cursors;
            DELETE FROM scheduled_messages;
            DELETE FROM voice_transcripts;
            DELETE FROM message_translations;
            DELETE FROM messages_fts;
            DELETE FROM e2ee_identity;
            DELETE FROM e2ee_signed_prekey;
            DELETE FROM e2ee_prekey;
            DELETE FROM e2ee_session;
            DELETE FROM e2ee_metadata;
            DELETE FROM e2ee_deciphered;
            DELETE FROM e2ee_group_metadata;
            DELETE FROM e2ee_sender_key;
            DELETE FROM zcloud_items;
            DELETE FROM kv_meta WHERE key NOT IN (
                'theme',
                'schema_version',
                'app_settings',
                'window_geometry',
                'desktop_imei',
                'recent_country_iso',
                'recent_country_code'
            );
            ",
        )?;
        tx.commit()?;
        Ok(())
    }
}

fn delete_unresolved_sync2_conversations(conn: &Connection) -> rusqlite::Result<usize> {
    conn.execute(
        "DELETE FROM conversations \
         WHERE thread_type = 0 \
           AND is_cloud = 0 \
           AND length(thread_id) = 32 \
           AND thread_id GLOB '*[^0-9]*' \
           AND last_msg_preview = '' \
           AND NOT EXISTS ( \
               SELECT 1 FROM messages m \
               WHERE m.thread_id = conversations.thread_id AND m.thread_type = 0 \
           ) \
           AND NOT EXISTS ( \
               SELECT 1 FROM users u \
               WHERE u.uid = conversations.thread_id \
           )",
        [],
    )
}

fn table_exists(conn: &Connection, table: &str) -> Result<bool> {
    let exists: Option<i32> = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1 LIMIT 1",
            [table],
            |row| row.get(0),
        )
        .optional()?;
    Ok(exists.is_some())
}

fn init_schema(conn: &Connection) -> Result<()> {
    let tx = conn.unchecked_transaction()?;

    let existing_version: Option<i64> = if table_exists(&tx, "kv_meta")? {
        tx.query_row(
            "SELECT value FROM kv_meta WHERE key = 'schema_version'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .and_then(|v| v.trim().parse::<i64>().ok())
    } else {
        None
    };

    tx.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS users (
            uid TEXT PRIMARY KEY,
            display_name TEXT NOT NULL,
            zalo_name TEXT NOT NULL,
            avatar TEXT NOT NULL,
            phone TEXT NOT NULL DEFAULT '',
            status TEXT NOT NULL DEFAULT '',
            gender INTEGER NOT NULL DEFAULT 0,
            dob INTEGER NOT NULL DEFAULT 0,
            is_friend INTEGER NOT NULL DEFAULT 0,
            last_action_time INTEGER NOT NULL DEFAULT 0,
            updated_at INTEGER NOT NULL,
            alias TEXT NOT NULL DEFAULT '',
            is_blocked INTEGER NOT NULL DEFAULT 0,
            cover TEXT NOT NULL DEFAULT '',
            sdob TEXT NOT NULL DEFAULT '',
            is_close_friend INTEGER NOT NULL DEFAULT 0,
            account_type INTEGER NOT NULL DEFAULT 0,
            oa_info_json TEXT NOT NULL DEFAULT '',
            biz_pkg_json TEXT NOT NULL DEFAULT '',
            is_active_pc INTEGER NOT NULL DEFAULT 0,
            is_active_web INTEGER NOT NULL DEFAULT 0,
            account_status INTEGER NOT NULL DEFAULT 0,
            user_mode INTEGER NOT NULL DEFAULT 0,
            username TEXT NOT NULL DEFAULT '',
            bgavatar TEXT NOT NULL DEFAULT ''
        );

        CREATE TABLE IF NOT EXISTS groups (
            group_id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            avatar TEXT NOT NULL,
            description TEXT NOT NULL DEFAULT '',
            creator_id TEXT NOT NULL DEFAULT '',
            total_member INTEGER NOT NULL DEFAULT 0,
            admin_ids_json TEXT NOT NULL DEFAULT '[]',
            member_ids_json TEXT NOT NULL DEFAULT '[]',
            members_json TEXT NOT NULL DEFAULT '[]',
            version TEXT NOT NULL DEFAULT '',
            updated_at INTEGER NOT NULL,
            setting_json TEXT NOT NULL DEFAULT '',
            pending_approve_json TEXT NOT NULL DEFAULT '',
            invite_link TEXT NOT NULL DEFAULT '',
            group_type INTEGER NOT NULL DEFAULT 0,
            created_time INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS conversations (
            thread_id TEXT NOT NULL,
            thread_type INTEGER NOT NULL,
            title TEXT NOT NULL,
            avatar TEXT NOT NULL,
            last_msg_id TEXT NOT NULL DEFAULT '',
            last_msg_preview TEXT NOT NULL DEFAULT '',
            last_msg_sender TEXT NOT NULL DEFAULT '',
            last_msg_ts INTEGER NOT NULL DEFAULT 0,
            unread_count INTEGER NOT NULL DEFAULT 0,
            is_pinned INTEGER NOT NULL DEFAULT 0,
            is_muted INTEGER NOT NULL DEFAULT 0,
            is_cloud INTEGER NOT NULL DEFAULT 0,
            labels_json TEXT NOT NULL DEFAULT '[]',
            updated_at INTEGER NOT NULL,
            is_hidden INTEGER NOT NULL DEFAULT 0,
            is_archived INTEGER NOT NULL DEFAULT 0,
            auto_delete_ttl INTEGER NOT NULL DEFAULT 0,
            unread_mentions INTEGER NOT NULL DEFAULT 0,
            last_msg_sender_uid TEXT NOT NULL DEFAULT '',
            PRIMARY KEY (thread_id, thread_type)
        );

        CREATE TABLE IF NOT EXISTS messages (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            msg_id TEXT NOT NULL,
            cli_msg_id TEXT NOT NULL,
            thread_id TEXT NOT NULL,
            thread_type INTEGER NOT NULL,
            uid_from TEXT NOT NULL,
            sender_name TEXT NOT NULL,
            msg_type TEXT NOT NULL,
            content_text TEXT NOT NULL,
            content_json TEXT NOT NULL,
            quote_json TEXT,
            reactions_json TEXT NOT NULL DEFAULT '[]',
            ts INTEGER NOT NULL,
            is_self INTEGER NOT NULL DEFAULT 0,
            is_recalled INTEGER NOT NULL DEFAULT 0,
            is_deleted INTEGER NOT NULL DEFAULT 0,
            delivery_state INTEGER NOT NULL DEFAULT 1,
            raw_cmd INTEGER NOT NULL DEFAULT 0,
            raw_st INTEGER NOT NULL DEFAULT 0,
            raw_at INTEGER NOT NULL DEFAULT 0,
            extra_json TEXT NOT NULL DEFAULT '',
            ttl INTEGER NOT NULL DEFAULT 0,
            is_starred INTEGER NOT NULL DEFAULT 0,
            cloud_tag TEXT NOT NULL DEFAULT '',
            UNIQUE(thread_id, thread_type, cli_msg_id)
        );

        CREATE TABLE IF NOT EXISTS kv_meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS sticker_cache (
            sticker_id INTEGER PRIMARY KEY,
            cate_id INTEGER NOT NULL,
            url TEXT NOT NULL,
            sprite_url TEXT NOT NULL,
            webp_url TEXT NOT NULL,
            total_frames INTEGER NOT NULL,
            duration INTEGER NOT NULL,
            width INTEGER NOT NULL,
            height INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            sticker_type INTEGER NOT NULL DEFAULT 1
        );

        CREATE TABLE IF NOT EXISTS media_store_cache (
            thread_id TEXT NOT NULL,
            thread_type INTEGER NOT NULL,
            item_id TEXT NOT NULL,
            media_type TEXT NOT NULL,
            sub_type INTEGER NOT NULL,
            url TEXT NOT NULL,
            thumb_url TEXT NOT NULL,
            title TEXT NOT NULL,
            file_size INTEGER NOT NULL,
            duration INTEGER NOT NULL,
            width INTEGER NOT NULL,
            height INTEGER NOT NULL,
            ts INTEGER NOT NULL,
            PRIMARY KEY(thread_id, thread_type, item_id)
        );

        CREATE TABLE IF NOT EXISTS quick_messages (
            id INTEGER PRIMARY KEY,
            keyword TEXT NOT NULL,
            message TEXT NOT NULL,
            msg_type INTEGER NOT NULL DEFAULT 0,
            updated_at INTEGER NOT NULL DEFAULT 0,
            media_json TEXT NOT NULL DEFAULT ''
        );

        CREATE TABLE IF NOT EXISTS board_items_cache (
            id TEXT NOT NULL,
            thread_id TEXT NOT NULL,
            thread_type INTEGER NOT NULL,
            board_type INTEGER NOT NULL DEFAULT 0,
            creator_id TEXT NOT NULL DEFAULT '',
            title TEXT NOT NULL DEFAULT '',
            params_json TEXT NOT NULL DEFAULT '{}',
            start_time INTEGER NOT NULL DEFAULT 0,
            duration INTEGER NOT NULL DEFAULT -1,
            repeat_mode INTEGER NOT NULL DEFAULT 0,
            is_pinned INTEGER NOT NULL DEFAULT 0,
            updated_at INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (thread_id, thread_type, id)
        );

        CREATE TABLE IF NOT EXISTS drafts (
            thread_id TEXT NOT NULL,
            thread_type INTEGER NOT NULL,
            text TEXT NOT NULL,
            updated_at INTEGER NOT NULL,
            meta_json TEXT NOT NULL DEFAULT '',
            PRIMARY KEY (thread_id, thread_type)
        );

        CREATE TABLE IF NOT EXISTS cloud_cursors (
            thread_id TEXT NOT NULL,
            thread_type INTEGER NOT NULL,
            last_msg_id TEXT NOT NULL,
            has_more INTEGER NOT NULL DEFAULT 1,
            PRIMARY KEY (thread_id, thread_type)
        );

        CREATE TABLE IF NOT EXISTS scheduled_messages (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            thread_id TEXT NOT NULL,
            thread_type INTEGER NOT NULL,
            text TEXT NOT NULL,
            attachment_paths_json TEXT NOT NULL DEFAULT '[]',
            send_at_ms INTEGER NOT NULL,
            status TEXT NOT NULL DEFAULT 'pending',
            error_text TEXT NOT NULL DEFAULT '',
            created_at_ms INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS voice_transcripts (
            msg_key TEXT PRIMARY KEY,
            text TEXT NOT NULL,
            updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS message_translations (
            msg_key TEXT NOT NULL,
            target_lang TEXT NOT NULL,
            translated_text TEXT NOT NULL,
            updated_at INTEGER NOT NULL,
            PRIMARY KEY(msg_key, target_lang)
        );

        CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
            msg_key UNINDEXED,
            thread_id UNINDEXED,
            thread_type UNINDEXED,
            folded_text,
            tokenize='unicode61'
        );

        CREATE TABLE IF NOT EXISTS e2ee_identity (
            key_id TEXT PRIMARY KEY,
            pub_key_b64 TEXT NOT NULL,
            priv_key_b64 TEXT NOT NULL,
            reg_id INTEGER NOT NULL DEFAULT 0,
            ts INTEGER NOT NULL DEFAULT 0,
            version INTEGER NOT NULL DEFAULT 2
        );

        CREATE TABLE IF NOT EXISTS e2ee_signed_prekey (
            key_id INTEGER PRIMARY KEY,
            pub_key_b64 TEXT NOT NULL,
            priv_key_b64 TEXT NOT NULL,
            signature_b64 TEXT NOT NULL DEFAULT '',
            reg_id INTEGER NOT NULL DEFAULT 0,
            ts INTEGER NOT NULL DEFAULT 0,
            version INTEGER NOT NULL DEFAULT 2
        );

        CREATE TABLE IF NOT EXISTS e2ee_prekey (
            key_id INTEGER PRIMARY KEY,
            pub_key_b64 TEXT NOT NULL,
            priv_key_b64 TEXT NOT NULL,
            reg_id INTEGER NOT NULL DEFAULT 0,
            ts INTEGER NOT NULL DEFAULT 0,
            version INTEGER NOT NULL DEFAULT 2
        );

        CREATE TABLE IF NOT EXISTS e2ee_session (
            identifier TEXT PRIMARY KEY,
            record_json TEXT NOT NULL,
            ts INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS e2ee_metadata (
            uid TEXT PRIMARY KEY,
            devices_json TEXT NOT NULL DEFAULT '[]',
            status INTEGER NOT NULL DEFAULT 0,
            rqd_reinit_all INTEGER NOT NULL DEFAULT 0,
            waiting_ack INTEGER NOT NULL DEFAULT 0,
            e2d_err TEXT NOT NULL DEFAULT '',
            disable_ts INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS e2ee_deciphered (
            msg_key TEXT PRIMARY KEY,
            content TEXT NOT NULL DEFAULT '',
            ts INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS e2ee_group_metadata (
            group_id TEXT PRIMARY KEY,
            status INTEGER NOT NULL,
            sender_key_ready INTEGER NOT NULL DEFAULT 0,
            updated_at INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS e2ee_sender_key (
            sender_key_name TEXT PRIMARY KEY,
            group_id TEXT NOT NULL,
            sender_uid TEXT NOT NULL,
            record_json TEXT NOT NULL,
            updated_at INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS zcloud_items (
            noise_id TEXT PRIMARY KEY,
            z_key TEXT NOT NULL,
            thread_id TEXT NOT NULL,
            thread_type INTEGER NOT NULL,
            msg_type TEXT NOT NULL DEFAULT '',
            action INTEGER NOT NULL DEFAULT 1,
            action_type INTEGER NOT NULL DEFAULT 1,
            cli_msg_id TEXT NOT NULL DEFAULT '',
            glb_msg_id TEXT NOT NULL DEFAULT '',
            src_id TEXT NOT NULL DEFAULT '',
            dest_id TEXT NOT NULL DEFAULT '',
            media_size INTEGER NOT NULL DEFAULT 0,
            checksum TEXT NOT NULL DEFAULT '',
            encrypt_info_json TEXT NOT NULL DEFAULT '',
            media_info_json TEXT NOT NULL DEFAULT '',
            msg_info_json TEXT NOT NULL DEFAULT '',
            ts INTEGER NOT NULL DEFAULT 0,
            cli_ts INTEGER NOT NULL DEFAULT 0
        );
        ",
    )?;

    ensure_column(&tx, "messages", "extra_json", "TEXT NOT NULL DEFAULT ''")?;
    ensure_column(&tx, "messages", "ttl", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column(&tx, "messages", "is_starred", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column(&tx, "conversations", "labels_json", "TEXT NOT NULL DEFAULT '[]'")?;

    ensure_column(&tx, "groups", "setting_json", "TEXT NOT NULL DEFAULT ''")?;
    ensure_column(&tx, "groups", "pending_approve_json", "TEXT NOT NULL DEFAULT ''")?;
    ensure_column(&tx, "groups", "invite_link", "TEXT NOT NULL DEFAULT ''")?;
    ensure_column(&tx, "groups", "group_type", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column(&tx, "groups", "created_time", "INTEGER NOT NULL DEFAULT 0")?;

    ensure_column(&tx, "conversations", "is_hidden", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column(&tx, "conversations", "is_archived", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column(&tx, "conversations", "auto_delete_ttl", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column(&tx, "conversations", "unread_mentions", "INTEGER NOT NULL DEFAULT 0")?;

    ensure_column(&tx, "users", "alias", "TEXT NOT NULL DEFAULT ''")?;
    ensure_column(&tx, "users", "is_blocked", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column(&tx, "users", "cover", "TEXT NOT NULL DEFAULT ''")?;
    ensure_column(&tx, "users", "sdob", "TEXT NOT NULL DEFAULT ''")?;
    ensure_column(&tx, "users", "is_close_friend", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column(&tx, "users", "account_type", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column(&tx, "users", "oa_info_json", "TEXT NOT NULL DEFAULT ''")?;
    ensure_column(&tx, "users", "biz_pkg_json", "TEXT NOT NULL DEFAULT ''")?;
    ensure_column(&tx, "users", "is_active_pc", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column(&tx, "users", "is_active_web", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column(&tx, "users", "account_status", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column(&tx, "users", "user_mode", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_column(&tx, "users", "username", "TEXT NOT NULL DEFAULT ''")?;
    ensure_column(&tx, "users", "bgavatar", "TEXT NOT NULL DEFAULT ''")?;

    ensure_column(&tx, "conversations", "last_msg_sender_uid", "TEXT NOT NULL DEFAULT ''")?;

    ensure_column(&tx, "sticker_cache", "sticker_type", "INTEGER NOT NULL DEFAULT 1")?;
    ensure_column(&tx, "quick_messages", "media_json", "TEXT NOT NULL DEFAULT ''")?;
    ensure_column(&tx, "drafts", "meta_json", "TEXT NOT NULL DEFAULT ''")?;
    ensure_column(&tx, "messages", "cloud_tag", "TEXT NOT NULL DEFAULT ''")?;

    tx.execute_batch(
        "
        CREATE INDEX IF NOT EXISTS idx_messages_thread_ts
            ON messages(thread_id, thread_type, ts DESC, id DESC);

        CREATE INDEX IF NOT EXISTS idx_messages_msg_id
            ON messages(msg_id);

        CREATE INDEX IF NOT EXISTS idx_media_store_thread_ts
            ON media_store_cache(thread_id, thread_type, ts DESC, item_id DESC);

        CREATE INDEX IF NOT EXISTS idx_conversations_sort
            ON conversations (is_hidden, is_pinned DESC, last_msg_ts DESC);

        CREATE INDEX IF NOT EXISTS idx_messages_thread_type
            ON messages (thread_id, thread_type, msg_type, is_deleted, is_recalled);

        CREATE INDEX IF NOT EXISTS idx_messages_self_stickers
            ON messages(ts DESC, id DESC)
            WHERE is_self = 1 AND msg_type = 'chat.sticker' AND is_deleted = 0 AND is_recalled = 0;

        CREATE INDEX IF NOT EXISTS idx_messages_msg_id_partial
            ON messages (thread_id, thread_type, msg_id) WHERE msg_id != '';

        CREATE INDEX IF NOT EXISTS idx_messages_starred
            ON messages(is_starred) WHERE is_starred != 0;

        CREATE INDEX IF NOT EXISTS idx_messages_cloud_tag
            ON messages(cloud_tag) WHERE cloud_tag != '';

        CREATE INDEX IF NOT EXISTS idx_sticker_cache_cate
            ON sticker_cache (cate_id);

        CREATE INDEX IF NOT EXISTS idx_media_store_filter
            ON media_store_cache (thread_id, thread_type, media_type, ts DESC);

        CREATE INDEX IF NOT EXISTS idx_media_store_ts
            ON media_store_cache (ts DESC, item_id DESC);

        CREATE INDEX IF NOT EXISTS idx_messages_ttl_active
            ON messages(ts) WHERE ttl > 0 AND is_deleted = 0;

        CREATE INDEX IF NOT EXISTS idx_scheduled_messages_due
            ON scheduled_messages(status, send_at_ms);

        CREATE INDEX IF NOT EXISTS idx_e2ee_prekey_reg
            ON e2ee_prekey(reg_id);

        CREATE INDEX IF NOT EXISTS idx_e2ee_deciphered_ts
            ON e2ee_deciphered(ts);

        CREATE INDEX IF NOT EXISTS idx_zcloud_zkey
            ON zcloud_items(z_key);

        CREATE INDEX IF NOT EXISTS idx_zcloud_conv_ts
            ON zcloud_items(thread_id, thread_type, ts DESC);

        CREATE INDEX IF NOT EXISTS idx_e2ee_sender_key_group
            ON e2ee_sender_key(group_id);

        CREATE INDEX IF NOT EXISTS idx_board_items_reminder_time
            ON board_items_cache(board_type, start_time);
        ",
    )?;

    let fts_empty_with_messages: bool = tx
        .query_row(
            "SELECT (SELECT COUNT(1) FROM messages_fts) = 0 AND EXISTS(SELECT 1 FROM messages)",
            [],
            |row| row.get(0),
        )
        .unwrap_or(false);

    if existing_version.is_none_or(|v| v < 8) || fts_empty_with_messages {
        backfill_messages_fts_tx(&tx)?;
    }

    if existing_version.is_some_and(|v| v < 11) {
        migrate_v10_to_v11(&tx)?;
    }

    if existing_version.is_none_or(|v| v < 12) {
        tx.execute(
            "INSERT INTO kv_meta (key, value) VALUES ('schema_version', ?1) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [CURRENT_SCHEMA_VERSION],
        )?;
    }
    repair_legacy_previews_and_hidden_group_events_tx(&tx)?;
    tx.commit()?;
    Ok(())
}

fn is_repairable_conv_preview(preview: &str) -> bool {
    let trimmed = preview.trim();
    trimmed.eq_ignore_ascii_case("sendbubblemessage")
        || matches!(trimmed, "[Attachment]" | "[Bình chọn]" | "[Danh thiếp]")
        || trimmed.starts_with("Nhóm ")
        || trimmed.starts_with("[{")
}

fn repair_legacy_previews_and_hidden_group_events_tx(tx: &Transaction<'_>) -> Result<()> {
    let dup_groups: Vec<(String, i32, String)> = {
        let mut stmt = tx.prepare(
            "SELECT thread_id, thread_type, msg_id \
             FROM messages \
             WHERE TRIM(msg_id) != '' AND TRIM(msg_id) != '0' \
             GROUP BY thread_id, thread_type, msg_id \
             HAVING COUNT(*) > 1",
        )?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        collect_rows(rows)?
    };

    if !dup_groups.is_empty() {
        let mut ids_stmt = tx.prepare(
            "SELECT id FROM messages \
             WHERE thread_id = ?1 AND thread_type = ?2 AND msg_id = ?3 \
             ORDER BY delivery_state DESC, id DESC",
        )?;
        let mut del_msg = tx.prepare("DELETE FROM messages WHERE id = ?1")?;
        let mut del_fts = tx.prepare("DELETE FROM messages_fts WHERE rowid = ?1")?;
        for (thread_id, thread_type, msg_id) in dup_groups {
            let ids: Vec<i64> = {
                let rows = ids_stmt
                    .query_map(params![thread_id, thread_type, msg_id], |row| row.get(0))?;
                collect_rows(rows)?
            };
            for dup_id in ids.into_iter().skip(1) {
                del_fts.execute([dup_id])?;
                del_msg.execute([dup_id])?;
            }
        }
    }

    let mut deleted_gev_by_thread: HashMap<(String, i32), HashSet<String>> = HashMap::new();
    let mut hidden_rows: Vec<(i64, String, i32, String)> = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT id, thread_id, thread_type, msg_id, content_json FROM messages \
             WHERE msg_type IN ('group.event', 'chat.group.event') AND msg_id LIKE 'gev\\_%' ESCAPE '\\'",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let row_id: i64 = row.get(0)?;
            let thread_id: String = row.get(1)?;
            let thread_type: i32 = row.get(2)?;
            let msg_id: String = row.get(3)?;
            let content_json: String = row.get(4)?;
            let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&content_json) else {
                continue;
            };
            let hide_group = json_val_is_truthy(parsed.get("hideGroupInfo"))
                || json_val_is_truthy(
                    parsed.get("extraData").and_then(|e| e.get("hideGroupInfo")),
                );
            let silent_leave = json_val_is_truthy(
                parsed
                    .get("extraData")
                    .and_then(|e| e.get("silentLeaveGroup")),
            );
            if hide_group || silent_leave {
                hidden_rows.push((row_id, thread_id, thread_type, msg_id));
            }
        }
    }

    if !hidden_rows.is_empty() {
        let mut del_msg = tx.prepare("DELETE FROM messages WHERE id = ?1")?;
        let mut del_fts = tx.prepare("DELETE FROM messages_fts WHERE rowid = ?1")?;
        for (row_id, thread_id, thread_type, msg_id) in hidden_rows {
            del_msg.execute([row_id])?;
            del_fts.execute([row_id])?;
            deleted_gev_by_thread
                .entry((thread_id, thread_type))
                .or_default()
                .insert(msg_id);
        }
    }

    let candidate_msgs: Vec<DbMessage> = {
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM messages \
             WHERE (msg_type = 'chat.recommended' AND LOWER(TRIM(content_text)) = 'sendbubblemessage') \
                OR (msg_type = 'chat.list.action' AND TRIM(content_text) LIKE '[{{%') \
                OR (msg_type IN ('chat.webcontent', 'chat.webcontent.v2') AND TRIM(content_text) = '[Attachment]') \
                OR (msg_type = 'chat.ecard' AND TRIM(content_text) = '[Danh thiếp]') \
                OR (msg_type IN ('group.poll', 'chat.poll') AND TRIM(content_text) = '[Bình chọn]') \
                OR (msg_type IN ('group.event', 'chat.group.event') AND TRIM(content_text) LIKE 'Nhóm %')"
        );
        let mut stmt = tx.prepare(&sql)?;
        let rows = stmt.query_map([], map_message_row)?;
        collect_rows(rows)?
    };

    if !candidate_msgs.is_empty() {
        let mut update_stmt = tx.prepare("UPDATE messages SET content_text = ?1 WHERE id = ?2")?;
        for msg in &candidate_msgs {
            let new_text = summarize_message_preview(msg);
            if !new_text.is_empty() && new_text != msg.content_text {
                update_stmt.execute(params![new_text, msg.id])?;
                sync_message_fts_by_key_tx(tx, &msg.thread_id, msg.thread_type, &msg.cli_msg_id)?;
            }
        }
    }

    let conv_candidates: Vec<(String, i32, String, String, i64)> = {
        let mut stmt = tx.prepare(
            "SELECT thread_id, thread_type, last_msg_id, last_msg_preview, last_msg_ts FROM conversations",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
        })?;
        collect_rows(rows)?
    };

    let latest_sql = format!(
        "SELECT {MESSAGE_COLUMNS} FROM messages \
         WHERE thread_id = ?1 AND thread_type = ?2 AND is_deleted = 0 \
         ORDER BY ts DESC, id DESC LIMIT 1"
    );
    let mut latest_stmt = tx.prepare(&latest_sql)?;
    let mut update_conv_stmt = tx.prepare(
        "UPDATE conversations \
         SET last_msg_id = ?3, last_msg_preview = ?4, last_msg_sender = ?5, last_msg_sender_uid = ?6, last_msg_ts = ?7, updated_at = ?8 \
         WHERE thread_id = ?1 AND thread_type = ?2",
    )?;
    let mut clear_conv_stmt = tx.prepare(
        "UPDATE conversations \
         SET last_msg_id = '', last_msg_preview = '', last_msg_sender = '', last_msg_sender_uid = '', last_msg_ts = 0, updated_at = ?3 \
         WHERE thread_id = ?1 AND thread_type = ?2",
    )?;
    let now = now_millis();

    for (thread_id, thread_type, old_last_id, old_last_preview, old_last_ts) in conv_candidates {
        let deleted_match = deleted_gev_by_thread
            .get(&(thread_id.clone(), thread_type))
            .is_some_and(|ids| !old_last_id.is_empty() && ids.contains(&old_last_id));
        let missing_last_ts = old_last_ts == 0;
        if !deleted_match && !missing_last_ts && !is_repairable_conv_preview(&old_last_preview) {
            continue;
        }
        let latest = latest_stmt
            .query_row(params![thread_id, thread_type], map_message_row)
            .optional()?;
        match latest {
            Some(msg) => {
                let new_last_id = if !msg.msg_id.is_empty() && msg.msg_id != "0" {
                    msg.msg_id.as_str()
                } else {
                    msg.cli_msg_id.as_str()
                };
                let new_preview = summarize_message_preview(&msg);
                if new_preview != old_last_preview
                    || new_last_id != old_last_id
                    || (old_last_ts == 0 && msg.ts != 0)
                {
                    let sender = if msg.is_self {
                        "Bạn".to_string()
                    } else {
                        msg.sender_name.clone()
                    };
                    update_conv_stmt.execute(params![
                        thread_id,
                        thread_type,
                        new_last_id,
                        new_preview,
                        sender,
                        msg.uid_from,
                        msg.ts,
                        now
                    ])?;
                }
            }
            None => {
                if !old_last_id.is_empty() || !old_last_preview.is_empty() {
                    clear_conv_stmt.execute(params![thread_id, thread_type, now])?;
                }
            }
        }
    }

    tx.execute(
        "DELETE FROM messages_fts WHERE rowid NOT IN (SELECT id FROM messages)",
        [],
    )?;
    let missing_fts_rows: Vec<BackupMessage> = {
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS}, cloud_tag FROM messages \
             WHERE id NOT IN (SELECT rowid FROM messages_fts) \
               AND is_deleted = 0 AND is_recalled = 0 \
               AND msg_type NOT IN ('chat.delete', 'chat.delete.everyone') \
             ORDER BY id ASC"
        );
        let mut stmt = tx.prepare(&sql)?;
        let rows = stmt.query_map([], map_backup_message_row)?;
        collect_rows(rows)?
    };
    for item in missing_fts_rows {
        sync_message_fts_entry_tx(tx, &item.message, &item.cloud_tag)?;
    }

    tx.execute(
        "DELETE FROM kv_meta WHERE key IN ( \
            'saved_file_path:[Hình ảnh]', \
            'saved_file_path:[Video]', \
            'saved_file_path:[Tệp]', \
            'saved_file_path:[Tệp đính kèm]', \
            'saved_file_path:[GIF]', \
            'saved_file_path:[Tin nhắn thoại]' \
        )",
        [],
    )?;

    Ok(())
}

fn migrate_v10_to_v11(tx: &Connection) -> Result<()> {
    tx.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS e2ee_group_metadata (
            group_id TEXT PRIMARY KEY,
            status INTEGER NOT NULL,
            sender_key_ready INTEGER NOT NULL DEFAULT 0,
            updated_at INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS e2ee_sender_key (
            sender_key_name TEXT PRIMARY KEY,
            group_id TEXT NOT NULL,
            sender_uid TEXT NOT NULL,
            record_json TEXT NOT NULL,
            updated_at INTEGER NOT NULL DEFAULT 0
        );

        CREATE INDEX IF NOT EXISTS idx_e2ee_sender_key_group
            ON e2ee_sender_key(group_id);
        ",
    )?;
    Ok(())
}

fn ensure_column(conn: &Connection, table: &str, column: &str, definition: &str) -> Result<()> {
    let pragma = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&pragma)?;
    let mut rows = stmt.query([])?;
    let mut exists = false;
    while let Some(row) = rows.next()? {
        let name: String = row.get(1)?;
        if name.eq_ignore_ascii_case(column) {
            exists = true;
            break;
        }
    }
    drop(rows);
    drop(stmt);
    if !exists {
        let alter = format!("ALTER TABLE {table} ADD COLUMN {column} {definition}");
        conn.execute(&alter, [])?;
    }
    Ok(())
}

fn best_user_name(display_name: &str, zalo_name: &str, alias: &str, uid: &str) -> String {
    if !display_name.trim().is_empty() {
        display_name.to_string()
    } else if !zalo_name.trim().is_empty() {
        zalo_name.to_string()
    } else if !alias.trim().is_empty() {
        alias.to_string()
    } else {
        uid.to_string()
    }
}

fn ensure_missing_user_conversation_tx(
    tx: &Transaction<'_>,
    thread_id: &str,
    ttype: i32,
    ts: i64,
    is_pinned: bool,
) -> Result<()> {
    if ttype != thread_type::USER || thread_id.trim().is_empty() {
        return Ok(());
    }
    let exists: bool = tx
        .query_row(
            "SELECT 1 FROM conversations WHERE thread_id = ?1 AND thread_type = ?2",
            params![thread_id, ttype],
            |_| Ok(true),
        )
        .optional()?
        .unwrap_or(false);
    if exists {
        return Ok(());
    }

    let user_row: Option<(String, String, String, String)> = tx
        .query_row(
            "SELECT display_name, zalo_name, alias, avatar FROM users WHERE uid = ?1",
            [thread_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;

    let has_named_user = user_row.as_ref().is_some_and(|(d, z, a, _)| {
        !d.trim().is_empty() || !z.trim().is_empty() || !a.trim().is_empty()
    });
    let has_messages: bool = tx
        .query_row(
            "SELECT 1 FROM messages WHERE thread_id = ?1 AND thread_type = ?2 LIMIT 1",
            params![thread_id, ttype],
            |_| Ok(true),
        )
        .optional()?
        .unwrap_or(false);

    if !has_named_user && !has_messages {
        return Ok(());
    }

    let (title, avatar) = match user_row {
        Some((display_name, zalo_name, alias, avatar)) if has_named_user => (
            best_user_name(&display_name, &zalo_name, &alias, thread_id),
            avatar,
        ),
        other => {
            let avatar = other.map(|(_, _, _, a)| a).unwrap_or_default();
            let sender_fallback: Option<String> = tx
                .query_row(
                    "SELECT sender_name FROM messages \
                     WHERE thread_id = ?1 AND thread_type = ?2 AND is_self = 0 AND sender_name != '' \
                     ORDER BY ts DESC, id DESC LIMIT 1",
                    params![thread_id, ttype],
                    |row| row.get(0),
                )
                .optional()?;
            let title = sender_fallback
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| thread_id.to_string());
            (title, avatar)
        }
    };

    tx.execute(
        "INSERT OR IGNORE INTO conversations (
            thread_id, thread_type, title, avatar,
            last_msg_id, last_msg_preview, last_msg_sender, last_msg_ts,
            unread_count, is_pinned, is_muted, is_cloud, labels_json, updated_at,
            is_hidden, is_archived, auto_delete_ttl, unread_mentions
        ) VALUES (?1, ?2, ?3, ?4, '', '', '', 0, 0, ?5, 0, 0, '[]', ?6, 0, 0, 0, 0)",
        params![thread_id, ttype, title, avatar, i32::from(is_pinned), ts],
    )?;
    Ok(())
}

fn ensure_missing_conversation_tx(
    tx: &Transaction<'_>,
    thread_id: &str,
    ttype: i32,
    ts: i64,
    is_pinned: bool,
) -> Result<()> {
    if thread_id.trim().is_empty() {
        return Ok(());
    }
    if ttype == thread_type::USER {
        return ensure_missing_user_conversation_tx(tx, thread_id, ttype, ts, is_pinned);
    }
    if ttype != thread_type::GROUP {
        return Ok(());
    }
    let exists: bool = tx
        .query_row(
            "SELECT 1 FROM conversations WHERE thread_id = ?1 AND thread_type = ?2",
            params![thread_id, ttype],
            |_| Ok(true),
        )
        .optional()?
        .unwrap_or(false);
    if exists {
        return Ok(());
    }

    let Some((name, avatar)) = tx
        .query_row(
            "SELECT name, avatar FROM groups WHERE group_id = ?1",
            [thread_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?
    else {
        return Ok(());
    };

    let title = if !name.trim().is_empty() {
        name
    } else {
        thread_id.to_string()
    };

    tx.execute(
        "INSERT OR IGNORE INTO conversations (
            thread_id, thread_type, title, avatar,
            last_msg_id, last_msg_preview, last_msg_sender, last_msg_ts,
            unread_count, is_pinned, is_muted, is_cloud, labels_json, updated_at,
            is_hidden, is_archived, auto_delete_ttl, unread_mentions
        ) VALUES (?1, ?2, ?3, ?4, '', '', '', 0, 0, ?5, 0, 0, '[]', ?6, 0, 0, 0, 0)",
        params![thread_id, ttype, title, avatar, i32::from(is_pinned), ts],
    )?;
    Ok(())
}

fn should_clear_unread(local_last_id: &str, cleared_msg_id: &str) -> bool {
    let local = local_last_id.trim();
    let cleared = cleared_msg_id.trim();
    if local.is_empty() || cleared.is_empty() || local == cleared {
        return true;
    }
    if let (Ok(local_num), Ok(cleared_num)) = (local.parse::<u128>(), cleared.parse::<u128>()) {
        return cleared_num >= local_num;
    }
    false
}

fn parse_chat_delete_targets(content_json: &str) -> Vec<(String, String)> {
    let Ok(mut val) = serde_json::from_str::<serde_json::Value>(content_json) else {
        return Vec::new();
    };
    if let serde_json::Value::String(inner) = val {
        let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&inner) else {
            return Vec::new();
        };
        val = parsed;
    }

    let extract = |obj: &serde_json::Map<String, serde_json::Value>| -> Option<(String, String)> {
        let global_id = json_id_string(obj.get("globalDelMsgId"))
            .or_else(|| json_id_string(obj.get("globalMsgId")))
            .unwrap_or_default();
        let cli_id = json_id_string(obj.get("clientDelMsgId"))
            .or_else(|| json_id_string(obj.get("cliMsgId")))
            .unwrap_or_default();
        if global_id.is_empty() && cli_id.is_empty() {
            None
        } else {
            Some((global_id, cli_id))
        }
    };

    match val {
        serde_json::Value::Array(arr) => arr
            .iter()
            .filter_map(|item| item.as_object().and_then(extract))
            .collect(),
        serde_json::Value::Object(ref obj) => extract(obj).into_iter().collect(),
        _ => Vec::new(),
    }
}

fn json_id_string(val: Option<&serde_json::Value>) -> Option<String> {
    match val? {
        serde_json::Value::String(s) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn set_message_flag_tx(
    tx: &Transaction<'_>,
    column: &str,
    thread_id: &str,
    thread_type: i32,
    msg_id: &str,
    cli_msg_id: &str,
    refresh_preview: bool,
) -> Result<bool> {
    let msg_id = normalize_message_id(msg_id);
    let cli_msg_id = normalize_message_id(cli_msg_id);
    if msg_id.is_empty() && cli_msg_id.is_empty() {
        return Ok(false);
    }

    let (should_refresh, affected_ids): (bool, Vec<(i64, String, String)>) = if refresh_preview {
        let mut stmt = tx.prepare(
            "SELECT id, msg_id, cli_msg_id FROM messages \
             WHERE thread_id = ?1 AND thread_type = ?2 \
               AND ((?3 != '' AND msg_id = ?3) OR (?4 != '' AND cli_msg_id = ?4))",
        )?;
        let rows = stmt.query_map(params![thread_id, thread_type, msg_id, cli_msg_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
        let affected = collect_rows(rows)?;
        if affected.is_empty() {
            return Ok(false);
        }

        let conv_last_id: String = tx
            .query_row(
                "SELECT last_msg_id FROM conversations WHERE thread_id = ?1 AND thread_type = ?2",
                params![thread_id, thread_type],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_default();

        let latest_id: Option<i64> = tx
            .query_row(
                "SELECT id FROM messages \
                 WHERE thread_id = ?1 AND thread_type = ?2 AND is_deleted = 0 \
                 ORDER BY ts DESC, id DESC LIMIT 1",
                params![thread_id, thread_type],
                |r| r.get(0),
            )
            .optional()?;

        let needs_refresh = affected.iter().any(|(id, mid, cid)| {
            latest_id == Some(*id)
                || (!conv_last_id.is_empty() && (conv_last_id == *mid || conv_last_id == *cid))
        });
        (needs_refresh, affected)
    } else {
        (false, Vec::new())
    };

    let sql = format!(
        "UPDATE messages SET {column} = 1 \
         WHERE thread_id = ?1 AND thread_type = ?2 \
           AND ((?3 != '' AND msg_id = ?3) OR (?4 != '' AND cli_msg_id = ?4))"
    );
    let changed = tx.execute(&sql, params![thread_id, thread_type, msg_id, cli_msg_id])?;
    if changed > 0 {
        tx.execute(
            "DELETE FROM messages_fts WHERE rowid IN ( \
                 SELECT id FROM messages \
                 WHERE thread_id = ?1 AND thread_type = ?2 \
                   AND ((?3 != '' AND msg_id = ?3) OR (?4 != '' AND cli_msg_id = ?4)) \
             )",
            params![thread_id, thread_type, msg_id, cli_msg_id],
        )?;
        if should_refresh && !affected_ids.is_empty() {
            refresh_conversation_last_preview_tx(tx, thread_id, thread_type)?;
        }
    }
    Ok(changed > 0)
}

fn refresh_conversation_last_preview_tx(
    tx: &Transaction<'_>,
    thread_id: &str,
    thread_type: i32,
) -> Result<()> {
    let latest_sql = format!(
        "SELECT {MESSAGE_COLUMNS} FROM messages \
         WHERE thread_id = ?1 AND thread_type = ?2 AND is_deleted = 0 \
         ORDER BY ts DESC, id DESC LIMIT 1"
    );
    let latest = tx
        .query_row(&latest_sql, params![thread_id, thread_type], map_message_row)
        .optional()?;

    let now = now_millis();
    match latest {
        Some(msg) => {
            let last_msg_id = if !msg.msg_id.is_empty() && msg.msg_id != "0" {
                msg.msg_id.as_str()
            } else {
                msg.cli_msg_id.as_str()
            };
            let preview = summarize_message_preview(&msg);
            let sender = if msg.msg_type == "group.event" {
                String::new()
            } else if msg.is_self {
                "Bạn".to_string()
            } else {
                msg.sender_name.clone()
            };
            tx.execute(
                "UPDATE conversations \
                 SET last_msg_id = ?3, last_msg_preview = ?4, last_msg_sender = ?5, last_msg_sender_uid = ?6, last_msg_ts = ?7, updated_at = ?8 \
                 WHERE thread_id = ?1 AND thread_type = ?2",
                params![thread_id, thread_type, last_msg_id, preview, sender, msg.uid_from, msg.ts, now],
            )?;
        }
        None => {
            tx.execute(
                "UPDATE conversations \
                 SET last_msg_id = '', last_msg_preview = '', last_msg_sender = '', last_msg_sender_uid = '', last_msg_ts = 0, updated_at = ?3 \
                 WHERE thread_id = ?1 AND thread_type = ?2",
                params![thread_id, thread_type, now],
            )?;
        }
    }
    Ok(())
}

fn classify_thread_media_msg(msg: &DbMessage) -> Option<&'static str> {
    match msg.msg_type.as_str() {
        "chat.voice" | "chat.sticker" | "chat.delete" | "chat.delete.everyone" | "chat.ecard"
        | "group.event" => None,
        "chat.photo" | "chat.video.msg" | "chat.gif" => Some("media"),
        "share.file" => Some("file"),
        "chat.recommended" => {
            let val = serde_json::from_str::<serde_json::Value>(&msg.content_json).ok()?;
            let action = val
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if matches!(
                action.as_str(),
                "recommened.user"
                    | "recommender.user"
                    | "recommened.userinfo"
                    | "recommender.userinfo"
                    | "recommened.group"
                    | "recommender.group"
                    | "recommened.sticker"
            ) {
                return None;
            }
            if json_contains_http_url(&val) {
                Some("link")
            } else {
                None
            }
        }
        "chat.webcontent" | "chat.webcontent.v2" | "chat.link" => Some("link"),
        _ => {
            let val = serde_json::from_str::<serde_json::Value>(&msg.content_json).ok()?;
            if json_contains_http_url(&val) {
                Some("link")
            } else {
                None
            }
        }
    }
}

fn json_contains_http_url(val: &serde_json::Value) -> bool {
    match val {
        serde_json::Value::String(s) => {
            let lower = s.trim().to_ascii_lowercase();
            lower.contains("http://") || lower.contains("https://")
        }
        serde_json::Value::Object(map) => {
            for key in ["href", "url"] {
                if let Some(serde_json::Value::String(s)) = map.get(key) {
                    let lower = s.trim().to_ascii_lowercase();
                    if lower.starts_with("http://") || lower.starts_with("https://") {
                        return true;
                    }
                }
            }
            if let Some(params_val) = map.get("params") {
                match params_val {
                    serde_json::Value::String(s) => {
                        if let Ok(inner) = serde_json::from_str::<serde_json::Value>(s)
                            && json_contains_http_url(&inner)
                        {
                            return true;
                        }
                    }
                    other => {
                        if json_contains_http_url(other) {
                            return true;
                        }
                    }
                }
            }
            false
        }
        _ => false,
    }
}

/// Folds Vietnamese diacritics and `đ`/`Đ` into lowercase ASCII letters while lowercasing all other text.
pub fn fold_vietnamese(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if ('\u{0300}'..='\u{036F}').contains(&ch) {
            continue;
        }
        if let Some(folded) = fold_vietnamese_char(ch) {
            out.push(folded);
        } else if ch.is_ascii() {
            out.push(ch.to_ascii_lowercase());
        } else {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
        }
    }
    out
}

const fn fold_vietnamese_char(ch: char) -> Option<char> {
    match ch {
        'à' | 'á' | 'ả' | 'ã' | 'ạ' | 'ă' | 'ằ' | 'ắ' | 'ẳ' | 'ẵ' | 'ặ' | 'â' | 'ầ' | 'ấ'
        | 'ẩ' | 'ẫ' | 'ậ' | 'À' | 'Á' | 'Ả' | 'Ã' | 'Ạ' | 'Ă' | 'Ằ' | 'Ắ' | 'Ẳ' | 'Ẵ' | 'Ặ'
        | 'Â' | 'Ầ' | 'Ấ' | 'Ẩ' | 'Ẫ' | 'Ậ' => Some('a'),
        'đ' | 'Đ' => Some('d'),
        'è' | 'é' | 'ẻ' | 'ẽ' | 'ẹ' | 'ê' | 'ề' | 'ế' | 'ể' | 'ễ' | 'ệ' | 'È' | 'É' | 'Ẻ'
        | 'Ẽ' | 'Ẹ' | 'Ê' | 'Ề' | 'Ế' | 'Ể' | 'Ễ' | 'Ệ' => Some('e'),
        'ì' | 'í' | 'ỉ' | 'ĩ' | 'ị' | 'Ì' | 'Í' | 'Ỉ' | 'Ĩ' | 'Ị' => Some('i'),
        'ò' | 'ó' | 'ỏ' | 'õ' | 'ọ' | 'ô' | 'ồ' | 'ố' | 'ổ' | 'ỗ' | 'ộ' | 'ơ' | 'ờ' | 'ớ'
        | 'ở' | 'ỡ' | 'ợ' | 'Ò' | 'Ó' | 'Ỏ' | 'Õ' | 'Ọ' | 'Ô' | 'Ồ' | 'Ố' | 'Ổ' | 'Ỗ' | 'Ộ'
        | 'Ơ' | 'Ờ' | 'Ớ' | 'Ở' | 'Ỡ' | 'Ợ' => Some('o'),
        'ù' | 'ú' | 'ủ' | 'ũ' | 'ụ' | 'ư' | 'ừ' | 'ứ' | 'ử' | 'ữ' | 'ự' | 'Ù' | 'Ú' | 'Ủ'
        | 'Ũ' | 'Ụ' | 'Ư' | 'Ừ' | 'Ứ' | 'Ử' | 'Ữ' | 'Ự' => Some('u'),
        'ỳ' | 'ý' | 'ỷ' | 'ỹ' | 'ỵ' | 'Ỳ' | 'Ý' | 'Ỷ' | 'Ỹ' | 'Ỵ' => Some('y'),
        _ => None,
    }
}

fn make_msg_key(thread_id: &str, thread_type: i32, msg_id: &str, cli_msg_id: &str) -> String {
    let key_part = if !cli_msg_id.trim().is_empty() {
        cli_msg_id.trim()
    } else {
        msg_id.trim()
    };
    format!("{thread_id}:{thread_type}:{key_part}")
}

/// Extracts and folds all searchable Vietnamese text from a [`DbMessage`] for FTS5 indexing.
pub fn extract_folded_search_text(msg: &DbMessage) -> String {
    extract_folded_search_text_with_tag(msg, "")
}

fn extract_folded_search_text_with_tag(msg: &DbMessage, cloud_tag: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    push_folded_nonempty(&mut parts, &msg.content_text);
    push_folded_nonempty(&mut parts, &msg.sender_name);
    push_folded_nonempty(&mut parts, cloud_tag);

    if let Some(ref q) = msg.quote {
        push_folded_nonempty(&mut parts, &q.sender_name);
        push_folded_nonempty(&mut parts, &q.content_text);
        if let Some(ref attach_raw) = q.attach_json
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(attach_raw)
        {
            collect_json_search_strings(&val, &mut parts);
        }
    }

    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&msg.content_json) {
        collect_json_search_strings(&val, &mut parts);
    }

    parts.join(" ")
}

fn push_folded_nonempty(parts: &mut Vec<String>, raw: &str) {
    let folded = fold_vietnamese(raw.trim());
    if !folded.is_empty() {
        parts.push(folded);
    }
}

fn collect_json_search_strings(val: &serde_json::Value, parts: &mut Vec<String>) {
    match val {
        serde_json::Value::String(s) => push_folded_nonempty(parts, s),
        serde_json::Value::Object(map) => {
            for key in [
                "title",
                "description",
                "href",
                "fileName",
                "filename",
                "name",
                "msg",
                "question",
            ] {
                if let Some(serde_json::Value::String(s)) = map.get(key) {
                    push_folded_nonempty(parts, s);
                }
            }
            if let Some(params_val) = map.get("params") {
                match params_val {
                    serde_json::Value::String(s) => {
                        if let Ok(inner) = serde_json::from_str::<serde_json::Value>(s) {
                            collect_json_search_strings(&inner, parts);
                        }
                    }
                    serde_json::Value::Object(_) => collect_json_search_strings(params_val, parts),
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

fn build_fts5_query(folded_query: &str) -> Option<String> {
    let tokens: Vec<String> = folded_query
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|tok| tok.chars().count() >= 2)
        .map(|tok| format!("\"{tok}\"*"))
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" AND "))
    }
}

fn quote_matches_query(quote: &DbQuote, folded_query: &str) -> bool {
    if fold_vietnamese(&quote.sender_name).contains(folded_query)
        || fold_vietnamese(&quote.content_text).contains(folded_query)
    {
        return true;
    }
    if let Some(ref attach_raw) = quote.attach_json
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(attach_raw)
        && value_matches_query_fields(&val, folded_query)
    {
        return true;
    }
    false
}

fn message_matches_search_query(msg: &DbMessage, cloud_tag: &str, folded_query: &str) -> bool {
    if message_matches_query(msg, folded_query)
        || fold_vietnamese(&msg.sender_name).contains(folded_query)
        || (!cloud_tag.is_empty() && fold_vietnamese(cloud_tag).contains(folded_query))
        || msg
            .quote
            .as_ref()
            .is_some_and(|q| quote_matches_query(q, folded_query))
    {
        return true;
    }

    let query_tokens: Vec<&str> = folded_query.split_whitespace().collect();
    if query_tokens.len() <= 1
        || folded_query
            .chars()
            .any(|ch| !ch.is_alphanumeric() && !ch.is_whitespace())
    {
        return false;
    }

    let searchable = extract_folded_search_text_with_tag(msg, cloud_tag);
    let words: Vec<&str> = searchable
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    query_tokens
        .iter()
        .all(|tok| words.iter().any(|w| w.starts_with(tok)))
}

fn collect_matching_search_messages(
    rows: rusqlite::MappedRows<'_, impl FnMut(&Row<'_>) -> rusqlite::Result<BackupMessage>>,
    folded_query: &str,
    limit: usize,
) -> Result<Vec<DbMessage>> {
    let mut out = Vec::with_capacity(limit.min(64));
    for item in rows {
        let row = item?;
        if message_matches_search_query(&row.message, &row.cloud_tag, folded_query) {
            out.push(row.message);
            if out.len() >= limit {
                break;
            }
        }
    }
    Ok(out)
}

fn sync_message_fts_entry_tx(
    tx: &Transaction<'_>,
    msg: &DbMessage,
    cloud_tag: &str,
) -> Result<()> {
    let msg_key = make_msg_key(&msg.thread_id, msg.thread_type, &msg.msg_id, &msg.cli_msg_id);
    tx.execute(
        "DELETE FROM messages_fts WHERE rowid = ?1",
        params![msg.id],
    )?;
    if msg.is_deleted
        || msg.is_recalled
        || msg.msg_type == "chat.delete"
        || msg.msg_type == "chat.delete.everyone"
    {
        return Ok(());
    }
    let folded = extract_folded_search_text_with_tag(msg, cloud_tag);
    if folded.is_empty() {
        return Ok(());
    }
    tx.execute(
        "INSERT INTO messages_fts (rowid, msg_key, thread_id, thread_type, folded_text) \
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![msg.id, msg_key, msg.thread_id, msg.thread_type, folded],
    )?;
    Ok(())
}

fn sync_message_fts_by_key_tx(
    tx: &Transaction<'_>,
    thread_id: &str,
    thread_type: i32,
    cli_msg_id: &str,
) -> Result<()> {
    let sql = format!(
        "SELECT {MESSAGE_COLUMNS}, cloud_tag FROM messages \
         WHERE thread_id = ?1 AND thread_type = ?2 AND cli_msg_id = ?3 LIMIT 1"
    );
    if let Some(row) = tx
        .query_row(&sql, params![thread_id, thread_type, cli_msg_id], map_backup_message_row)
        .optional()?
    {
        sync_message_fts_entry_tx(tx, &row.message, &row.cloud_tag)?;
    }
    Ok(())
}

fn backfill_messages_fts_tx(tx: &Transaction<'_>) -> Result<()> {
    tx.execute("DELETE FROM messages_fts", [])?;
    let sql = format!(
        "SELECT {MESSAGE_COLUMNS}, cloud_tag FROM messages \
         WHERE is_deleted = 0 AND is_recalled = 0 \
           AND msg_type NOT IN ('chat.delete', 'chat.delete.everyone') \
         ORDER BY id ASC"
    );
    let rows: Vec<BackupMessage> = {
        let mut stmt = tx.prepare(&sql)?;
        let mapped = stmt.query_map([], map_backup_message_row)?;
        collect_rows(mapped)?
    };
    let mut insert_stmt = tx.prepare(
        "INSERT INTO messages_fts (rowid, msg_key, thread_id, thread_type, folded_text) \
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for item in rows {
        let msg = &item.message;
        let folded = extract_folded_search_text_with_tag(msg, &item.cloud_tag);
        if folded.is_empty() {
            continue;
        }
        let msg_key = make_msg_key(&msg.thread_id, msg.thread_type, &msg.msg_id, &msg.cli_msg_id);
        insert_stmt.execute(params![
            msg.id,
            msg_key,
            msg.thread_id,
            msg.thread_type,
            folded
        ])?;
    }
    Ok(())
}

fn message_matches_query(msg: &DbMessage, folded_query: &str) -> bool {
    if fold_vietnamese(&msg.content_text).contains(folded_query) {
        return true;
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&msg.content_json) else {
        return false;
    };
    value_matches_query_fields(&val, folded_query)
}

fn value_matches_query_fields(val: &serde_json::Value, folded_query: &str) -> bool {
    match val {
        serde_json::Value::String(s) => fold_vietnamese(s).contains(folded_query),
        serde_json::Value::Object(map) => {
            for key in [
                "title",
                "description",
                "href",
                "fileName",
                "filename",
                "name",
                "msg",
                "question",
            ] {
                if let Some(serde_json::Value::String(s)) = map.get(key)
                    && fold_vietnamese(s).contains(folded_query)
                {
                    return true;
                }
            }
            if let Some(params_val) = map.get("params") {
                match params_val {
                    serde_json::Value::String(s) => {
                        if let Ok(inner) = serde_json::from_str::<serde_json::Value>(s)
                            && value_matches_query_fields(&inner, folded_query)
                        {
                            return true;
                        }
                    }
                    serde_json::Value::Object(_)
                        if value_matches_query_fields(params_val, folded_query) =>
                    {
                        return true;
                    }
                    _ => {}
                }
            }
            false
        }
        _ => false,
    }
}

fn json_val_first_str(val: &serde_json::Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(s) = val
            .get(*key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(s.to_string());
        }
    }
    None
}

fn parse_nested_params(val: &serde_json::Value) -> serde_json::Value {
    match val.get("params") {
        Some(serde_json::Value::String(s)) => {
            serde_json::from_str::<serde_json::Value>(s).unwrap_or(serde_json::Value::Null)
        }
        Some(other) => other.clone(),
        None => serde_json::Value::Null,
    }
}

fn json_val_i64(val: &serde_json::Value, keys: &[&str]) -> Option<i64> {
    for key in keys {
        match val.get(*key) {
            Some(serde_json::Value::Number(n)) => {
                if let Some(i) = n.as_i64() {
                    return Some(i);
                }
            }
            Some(serde_json::Value::String(s)) => {
                if let Ok(i) = s.trim().parse::<i64>() {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn extract_content_urls(content_json: &str) -> Vec<String> {
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(content_json) else {
        return Vec::new();
    };
    let params = parse_nested_params(&parsed);
    let mut urls = Vec::new();
    let mut seen = HashSet::new();
    for obj in [&parsed, &params] {
        for key in [
            "hd", "hdUrl", "href", "url", "link", "fileUrl", "voiceUrl", "audioUrl",
        ] {
            if let Some(s) = obj
                .get(key)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && seen.insert(s.to_string())
            {
                urls.push(s.to_string());
            }
        }
    }
    urls
}

fn is_http_url(s: &str) -> bool {
    s.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || s.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("https://"))
}

fn collect_media_urls_from_content_json(content_json: &str, out: &mut HashSet<String>) {
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(content_json) else {
        return;
    };
    let params = parse_nested_params(&parsed);
    for obj in [&parsed, &params] {
        for key in ["url", "href", "thumb", "normalUrl", "hdUrl", "origUrl"] {
            if let Some(s) = obj
                .get(key)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| is_http_url(s))
            {
                out.insert(s.to_string());
            }
        }
    }
}

fn canonical_media_category(media_type: &str) -> Cow<'_, str> {
    let lower = media_type.trim().to_ascii_lowercase();
    match lower.as_str() {
        "media" | "photo" | "image" | "chat.photo" => Cow::Borrowed("photo"),
        "video" | "chat.video.msg" => Cow::Borrowed("video"),
        "gif" | "chat.gif" => Cow::Borrowed("gif"),
        "file" | "share.file" | "document" => Cow::Borrowed("file"),
        "link" | "web" | "webcontent" | "chat.link" | "chat.webcontent" | "chat.webcontent.v2" => {
            Cow::Borrowed("link")
        }
        "voice" | "chat.voice" => Cow::Borrowed("voice"),
        _ => Cow::Owned(lower),
    }
}

fn extract_message_media_item(msg: &DbMessage) -> Option<DbMediaStoreItem> {
    let parsed = serde_json::from_str::<serde_json::Value>(&msg.content_json)
        .unwrap_or(serde_json::Value::Null);
    let params = parse_nested_params(&parsed);

    let url = match msg.msg_type.as_str() {
        "chat.photo" | "chat.video.msg" | "chat.gif" => {
            json_val_first_str(&params, &["hd", "hdUrl", "href", "url"])
                .or_else(|| json_val_first_str(&parsed, &["href", "url"]))
                .unwrap_or_default()
        }
        "chat.voice" => json_val_first_str(&params, &["voiceUrl", "audioUrl", "href", "url"])
            .or_else(|| json_val_first_str(&parsed, &["href", "url"]))
            .unwrap_or_default(),
        "share.file" => json_val_first_str(&parsed, &["href", "url"])
            .or_else(|| json_val_first_str(&params, &["href", "url", "fileUrl"]))
            .unwrap_or_default(),
        "chat.link" => json_val_first_str(&parsed, &["href", "url"])
            .or_else(|| json_val_first_str(&params, &["href", "url", "link"]))
            .unwrap_or_default(),
        _ => json_val_first_str(&parsed, &["href", "url"])
            .or_else(|| json_val_first_str(&params, &["hd", "hdUrl", "href", "url", "link"]))
            .unwrap_or_default(),
    };

    let thumb_url = json_val_first_str(&parsed, &["thumb", "thumbUrl"])
        .or_else(|| json_val_first_str(&params, &["thumb", "thumbUrl"]))
        .unwrap_or_default();

    let raw_title = json_val_first_str(&parsed, &["title"])
        .or_else(|| json_val_first_str(&params, &["fileName", "filename", "name", "title"]))
        .or_else(|| {
            let text = msg.content_text.trim();
            (!text.is_empty() && text != "[Attachment]").then(|| text.to_string())
        })
        .unwrap_or_default();

    if url.is_empty() && raw_title.is_empty() && thumb_url.is_empty() {
        return None;
    }

    let title = if !raw_title.is_empty() {
        raw_title
    } else if !url.is_empty() {
        url.clone()
    } else {
        thumb_url.clone()
    };

    let item_id = if !msg.msg_id.trim().is_empty() {
        msg.msg_id.clone()
    } else {
        msg.cli_msg_id.clone()
    };

    Some(DbMediaStoreItem {
        thread_id: msg.thread_id.clone(),
        thread_type: msg.thread_type,
        item_id,
        media_type: msg.msg_type.clone(),
        sub_type: 0,
        url,
        thumb_url,
        title,
        file_size: json_val_i64(&params, &["fileSize", "file_size", "size"])
            .or_else(|| json_val_i64(&parsed, &["fileSize", "file_size", "size"]))
            .unwrap_or(0),
        duration: json_val_i64(&params, &["duration", "durationMs"])
            .or_else(|| json_val_i64(&parsed, &["duration", "durationMs"]))
            .unwrap_or(0),
        width: json_val_i64(&params, &["width"])
            .or_else(|| json_val_i64(&parsed, &["width"]))
            .unwrap_or(0) as i32,
        height: json_val_i64(&params, &["height"])
            .or_else(|| json_val_i64(&parsed, &["height"]))
            .unwrap_or(0) as i32,
        ts: msg.ts,
    })
}

fn is_placeholder_preview_text(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.is_empty()
        || trimmed == "[Attachment]"
        || trimmed.eq_ignore_ascii_case("sendbubblemessage")
        || (trimmed.starts_with("[{") && trimmed.ends_with("}]"))
}

fn non_placeholder_preview_text(text: &str) -> Option<String> {
    let trimmed = text.trim();
    (!is_placeholder_preview_text(trimmed)).then(|| trimmed.to_string())
}

fn json_val_first_clean_str(val: &serde_json::Value, keys: &[&str]) -> Option<String> {
    json_val_first_str(val, keys).filter(|s| !is_placeholder_preview_text(s))
}

fn json_val_is_truthy(val: Option<&serde_json::Value>) -> bool {
    match val {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::Number(n)) => {
            n.as_i64().is_some_and(|v| v != 0) || n.as_u64().is_some_and(|v| v != 0)
        }
        Some(serde_json::Value::String(s)) => {
            let t = s.trim();
            t == "1" || t.eq_ignore_ascii_case("true")
        }
        _ => false,
    }
}

fn is_video_filename_like(s: &str) -> bool {
    let lower = s.trim().to_ascii_lowercase();
    [".mp4", ".mov", ".mkv", ".webm", ".avi"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

fn format_tagged_preview(tag: &str, value: Option<String>) -> String {
    match value {
        Some(v) if v.starts_with(tag) => v,
        Some(v) => format!("{tag} {v}"),
        None => tag.to_string(),
    }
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
    (!is_placeholder_preview_text(&cleaned)).then_some(cleaned)
}

fn extract_list_action_array_preview(items: &[serde_json::Value]) -> Option<String> {
    items
        .iter()
        .find(|item| {
            item.get("type")
                .and_then(|v| v.as_str())
                .is_some_and(|t| t.trim().starts_with("l.a.header"))
        })
        .and_then(|item| json_val_first_clean_str(item, &["title", "description"]))
        .or_else(|| {
            items
                .iter()
                .find_map(|item| json_val_first_clean_str(item, &["title", "description"]))
        })
}

fn extract_group_event_member_names(
    parsed: &serde_json::Value,
    params: &serde_json::Value,
) -> Option<String> {
    let arr = parsed
        .get("updateMembers")
        .or_else(|| params.get("updateMembers"))
        .and_then(|v| v.as_array())?;
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    for item in arr {
        let name = match item {
            serde_json::Value::String(s) => {
                let t = s.trim();
                (!is_placeholder_preview_text(t)).then(|| t.to_string())
            }
            serde_json::Value::Object(_) => {
                json_val_first_clean_str(item, &["dName", "displayName", "name", "zaloName"])
            }
            _ => None,
        };
        if let Some(n) = name
            && seen.insert(n.clone())
        {
            names.push(n);
        }
    }
    if names.is_empty() {
        None
    } else if names.len() <= 2 {
        Some(names.join(", "))
    } else {
        Some(format!(
            "{}, {} và {} người khác",
            names[0],
            names[1],
            names.len() - 2
        ))
    }
}

fn infer_group_event_act<'a>(
    msg_id: &str,
    parsed: &'a serde_json::Value,
) -> Option<&'a str> {
    if let Some(act) = parsed
        .get("act")
        .or_else(|| parsed.get("action"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(act);
    }
    if let Some(after_gev) = msg_id.strip_prefix("gev_") {
        for known in [
            "join_request",
            "join_accept",
            "join_reject",
            "remove_member",
            "block_member",
            "unblock_member",
            "update_setting",
            "update_avatar",
            "new_link",
            "disable_link",
            "add_admin",
            "remove_admin",
            "change_owner",
            "new_pin_topic",
            "update_pin_topic",
            "reorder_pin_topic",
            "unpin_topic",
            "remove_topic",
            "update_topic",
            "update_board",
            "remove_board",
            "remind_topic",
            "accept_remind",
            "reject_remind",
            "disperse",
            "destroy",
            "update",
            "leave",
            "join",
        ] {
            if after_gev == known || after_gev.starts_with(&format!("{known}_")) {
                return Some(known);
            }
        }
    }
    if json_val_is_truthy(
        parsed
            .get("extraData")
            .and_then(|e| e.get("silentLeaveGroup")),
    ) {
        return Some("leave");
    }
    parsed
        .get("subType")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn summarize_group_event_preview(
    msg: &DbMessage,
    text: &str,
    parsed: &serde_json::Value,
    params: &serde_json::Value,
) -> String {
    if let Some(existing) = non_placeholder_preview_text(text)
        && (!existing.starts_with("Nhóm ") || existing == "Nhóm đã bị giải tán")
    {
        return existing;
    }

    let actor_name = json_val_first_clean_str(parsed, &["actorName", "creatorName"])
        .or_else(|| json_val_first_clean_str(params, &["actorName", "creatorName"]));
    let member_names = extract_group_event_member_names(parsed, params);
    let act = infer_group_event_act(&msg.msg_id, parsed)
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    let is_target_member_act = matches!(
        act.as_str(),
        "remove_member"
            | "block_member"
            | "unblock_member"
            | "add_admin"
            | "remove_admin"
            | "change_owner"
            | "join_accept"
            | "join_reject"
    );

    if let Some(rest) = text.strip_prefix("Nhóm ")
        && text != "Nhóm đã bị giải tán"
    {
        let text_targets_member = is_target_member_act
            || rest.contains("mời thành viên")
            || rest.contains("chặn thành viên")
            || rest.contains("bỏ chặn thành viên")
            || rest.contains("phó nhóm")
            || rest.contains("trưởng nhóm")
            || rest.contains("duyệt thành viên")
            || rest.contains("từ chối yêu cầu");

        if text_targets_member {
            if let Some(actor) = actor_name {
                return format!("{actor} {rest}");
            }
            if let Some(members) = member_names {
                return match act.as_str() {
                    "remove_member" => format!("{members} đã bị mời ra khỏi nhóm"),
                    "block_member" => format!("{members} đã bị chặn khỏi nhóm"),
                    "unblock_member" => format!("{members} đã được bỏ chặn"),
                    "add_admin" => format!("{members} đã được bổ nhiệm làm phó nhóm"),
                    "remove_admin" => format!("{members} đã bị gỡ quyền phó nhóm"),
                    "change_owner" => format!("{members} đã trở thành trưởng nhóm"),
                    "join_accept" => format!("{members} đã được duyệt vào nhóm"),
                    "join_reject" => format!("{members} bị từ chối yêu cầu tham gia nhóm"),
                    _ => format!("{members} {rest}"),
                };
            }
        } else if let Some(subject) = actor_name.or(member_names) {
            if text == "Nhóm vừa có cập nhật mới" {
                return format!("{subject} đã có cập nhật trong nhóm");
            }
            return format!("{subject} {rest}");
        }
        return text.to_string();
    }

    if let Some(explicit) = json_val_first_clean_str(parsed, &["title", "description", "msg"]) {
        return explicit;
    }

    if act == "disperse" || act == "destroy" {
        return "Nhóm đã bị giải tán".to_string();
    }

    if is_target_member_act {
        if let Some(actor) = actor_name {
            let verb = match act.as_str() {
                "remove_member" => "đã mời thành viên ra khỏi nhóm",
                "block_member" => "đã chặn thành viên khỏi nhóm",
                "unblock_member" => "đã bỏ chặn thành viên",
                "add_admin" => "đã bổ nhiệm phó nhóm mới",
                "remove_admin" => "đã gỡ quyền phó nhóm",
                "change_owner" => "đã chuyển quyền trưởng nhóm",
                "join_accept" => "đã duyệt thành viên vào nhóm",
                "join_reject" => "đã từ chối yêu cầu tham gia nhóm",
                _ => "đã có cập nhật trong nhóm",
            };
            return format!("{actor} {verb}");
        }
        if let Some(members) = member_names {
            return match act.as_str() {
                "remove_member" => format!("{members} đã bị mời ra khỏi nhóm"),
                "block_member" => format!("{members} đã bị chặn khỏi nhóm"),
                "unblock_member" => format!("{members} đã được bỏ chặn"),
                "add_admin" => format!("{members} đã được bổ nhiệm làm phó nhóm"),
                "remove_admin" => format!("{members} đã bị gỡ quyền phó nhóm"),
                "change_owner" => format!("{members} đã trở thành trưởng nhóm"),
                "join_accept" => format!("{members} đã được duyệt vào nhóm"),
                "join_reject" => format!("{members} bị từ chối yêu cầu tham gia nhóm"),
                _ => format!("{members} đã có cập nhật trong nhóm"),
            };
        }
    }

    let base_verb = match act.as_str() {
        "join" => Some("vừa tham gia nhóm"),
        "join_request" => Some("vừa gửi yêu cầu tham gia nhóm"),
        "join_accept" => Some("đã duyệt thành viên vào nhóm"),
        "join_reject" => Some("đã từ chối yêu cầu tham gia nhóm"),
        "leave" => Some("đã rời khỏi nhóm"),
        "remove_member" => Some("đã mời thành viên ra khỏi nhóm"),
        "block_member" => Some("đã chặn thành viên khỏi nhóm"),
        "unblock_member" => Some("đã bỏ chặn thành viên"),
        "update_setting" => Some("đã cập nhật cài đặt nhóm"),
        "update_avatar" => Some("đã cập nhật ảnh đại diện nhóm"),
        "update" => Some("đã cập nhật thông tin nhóm"),
        "new_link" => Some("đã tạo liên kết mời tham gia nhóm mới"),
        "disable_link" => Some("đã tắt liên kết mời tham gia nhóm"),
        "add_admin" => Some("đã bổ nhiệm phó nhóm mới"),
        "remove_admin" => Some("đã gỡ quyền phó nhóm"),
        "change_owner" => Some("đã chuyển quyền trưởng nhóm"),
        "new_pin_topic" | "update_pin_topic" => Some("đã ghim một nội dung lên bảng tin nhóm"),
        "update_topic" => Some("đã cập nhật chủ đề nhóm"),
        "unpin_topic" | "remove_topic" => Some("đã gỡ một nội dung khỏi bảng tin nhóm"),
        "update_board" | "remove_board" => Some("đã cập nhật bảng tin nhóm"),
        "remind_topic" => Some("đã tạo nhắc hẹn nhóm"),
        "accept_remind" | "reject_remind" => Some("đã phản hồi nhắc hẹn nhóm"),
        "reorder_pin_topic" => Some("đã sắp xếp lại mục ghim"),
        _ => None,
    };

    if let Some(subject) = actor_name.or(member_names) {
        let verb = base_verb.unwrap_or("đã có cập nhật trong nhóm");
        return format!("{subject} {verb}");
    }
    if let Some(verb) = base_verb {
        return format!("Nhóm {verb}");
    }

    json_val_first_clean_str(params, &["groupName", "title"])
        .unwrap_or_else(|| "[Thông báo nhóm]".to_string())
}

fn summarize_recommended_call_preview(action: &str, params: &serde_json::Value) -> String {
    let is_video = json_val_is_truthy(params.get("isVideo"))
        || json_val_i64(params, &["calltype"]) == Some(1)
        || json_val_i64(params, &["callType", "type"]) == Some(2)
        || json_val_first_str(params, &["calltype", "callType", "type"])
            .is_some_and(|s| s.eq_ignore_ascii_case("video"))
        || action.contains("video");

    let duration_secs = if let Some(ms) = json_val_i64(params, &["durationMs"]).filter(|&v| v > 0) {
        ms / 1000
    } else if let Some(raw) =
        json_val_i64(params, &["duration", "callDuration"]).filter(|&v| v > 0)
    {
        if raw < 86_400 { raw } else { raw / 1000 }
    } else {
        0
    };

    let media = if is_video { "video" } else { "thoại" };
    let is_caller = json_val_i64(params, &["isCaller"]);
    let reason = json_val_i64(params, &["reason"]);

    if action == "missgroupcall" || action.ends_with(".missgroupcall") {
        return if is_video {
            "Cuộc gọi video nhóm nhỡ".to_string()
        } else {
            "Cuộc gọi nhóm nhỡ".to_string()
        };
    }
    if action == "groupcall" || action.ends_with(".groupcall") {
        return if duration_secs > 0 {
            let dur = format!("{:02}:{:02}", duration_secs / 60, duration_secs % 60);
            if is_video {
                format!("Cuộc gọi video nhóm ({dur})")
            } else {
                format!("Cuộc gọi nhóm ({dur})")
            }
        } else if is_video {
            "Cuộc gọi video nhóm".to_string()
        } else {
            "Cuộc gọi nhóm".to_string()
        };
    }
    if action.ends_with(".calling") {
        return format!("Cuộc gọi {media} đi");
    }
    if action.ends_with(".receivecall") {
        return format!("Cuộc gọi {media} đến");
    }
    if action.ends_with(".misscall") {
        return if is_caller == Some(1) {
            match reason {
                Some(1) => format!("Cuộc gọi {media} đi (bận)"),
                Some(3) => format!("Cuộc gọi {media} đi (từ chối)"),
                Some(4 | 5) => format!("Cuộc gọi {media} đi (đã hủy)"),
                _ => format!("Cuộc gọi {media} đi"),
            }
        } else {
            match reason {
                Some(1) => format!("Cuộc gọi {media} nhỡ (bận)"),
                Some(3) => format!("Cuộc gọi {media} (từ chối)"),
                _ => format!("Cuộc gọi {media} nhỡ"),
            }
        };
    }
    if action.ends_with(".calltime") || duration_secs > 0 {
        return if duration_secs > 0 {
            format!(
                "Cuộc gọi {media} ({:02}:{:02})",
                duration_secs / 60,
                duration_secs % 60
            )
        } else {
            format!("Cuộc gọi {media}")
        };
    }
    if is_video {
        "Cuộc gọi video".to_string()
    } else if is_caller == Some(1) {
        "Cuộc gọi thoại đi".to_string()
    } else if is_caller == Some(0) {
        "Cuộc gọi thoại đến".to_string()
    } else {
        "[Cuộc gọi]".to_string()
    }
}

fn summarize_message_preview(msg: &DbMessage) -> String {
    if msg.is_recalled {
        return "Tin nhắn đã được thu hồi".to_string();
    }
    let text = msg.content_text.trim();
    let mt = msg.msg_type.trim().to_ascii_lowercase();
    if let Some(fallback) = match mt.as_str() {
        "chat.gif" => Some("[GIF]"),
        "chat.sticker" => Some("[Sticker]"),
        "chat.voice" => Some("[Tin nhắn thoại]"),
        "chat.doodle" => Some("[Hình vẽ]"),
        _ => None,
    } {
        return non_placeholder_preview_text(text).unwrap_or_else(|| fallback.to_string());
    }

    let parsed = serde_json::from_str::<serde_json::Value>(&msg.content_json)
        .unwrap_or(serde_json::Value::Null);
    let params = parse_nested_params(&parsed);

    match mt.as_str() {
        "chat.photo" => non_placeholder_preview_text(text)
            .filter(|t| t != "[Hình ảnh]")
            .unwrap_or_else(|| {
                let cap = json_val_first_clean_str(&parsed, &["title"])
                    .or_else(|| json_val_first_clean_str(&params, &["title"]));
                format_tagged_preview("[Hình ảnh]", cap)
            }),
        "chat.video.msg" => non_placeholder_preview_text(text)
            .filter(|t| t != "[Video]")
            .unwrap_or_else(|| {
                let cap = json_val_first_clean_str(&parsed, &["title"])
                    .or_else(|| json_val_first_clean_str(&params, &["title"]))
                    .filter(|t| !is_video_filename_like(t));
                format_tagged_preview("[Video]", cap)
            }),
        "share.file" => non_placeholder_preview_text(text).unwrap_or_else(|| {
            json_val_first_clean_str(&parsed, &["title"])
                .or_else(|| {
                    json_val_first_clean_str(&params, &["fileName", "filename", "name", "title"])
                })
                .map(|title| format!("[Tệp] {title}"))
                .unwrap_or_else(|| "[Tệp đính kèm]".to_string())
        }),
        "group.event" | "chat.group.event" => {
            summarize_group_event_preview(msg, text, &parsed, &params)
        }
        "chat.ecard" => non_placeholder_preview_text(text)
            .filter(|t| t != "[Danh thiếp]" && t != "[Thiệp]")
            .unwrap_or_else(|| {
                if let Some(preview_txt) =
                    json_val_first_clean_str(&params, &["previewTxt"])
                        .or_else(|| json_val_first_clean_str(&parsed, &["previewTxt"]))
                {
                    return preview_txt;
                }
                let title_or_desc = json_val_first_clean_str(
                    &params,
                    &["dName", "displayName", "zaloName", "title", "description", "greeting"],
                )
                .or_else(|| json_val_first_clean_str(&parsed, &["title", "description"]));
                format_tagged_preview("[Thiệp]", title_or_desc)
            }),
        "chat.location.new" => non_placeholder_preview_text(text)
            .filter(|t| t != "[Vị trí]")
            .unwrap_or_else(|| {
                let loc = json_val_first_clean_str(&params, &["address", "locationName", "name"])
                    .or_else(|| {
                        json_val_first_clean_str(&parsed, &["title", "address", "description"])
                    })
                    .filter(|t| t != "[Vị trí]")
                    .or_else(|| {
                        json_val_is_truthy(params.get("isUserLocation"))
                            .then(|| "Vị trí hiện tại".to_string())
                    });
                format_tagged_preview("[Vị trí]", loc)
            }),
        "chat.poll" | "group.poll" => non_placeholder_preview_text(text)
            .filter(|t| t != "[Bình chọn]")
            .unwrap_or_else(|| {
                let q = json_val_first_clean_str(&params, &["question", "title"])
                    .or_else(|| json_val_first_clean_str(&parsed, &["question", "title"]));
                let actor = json_val_first_clean_str(&params, &["dName", "displayName"]);
                let msg_tpl = params
                    .get("msg")
                    .or_else(|| parsed.get("msg"))
                    .and_then(|m| match m {
                        serde_json::Value::String(s) => {
                            let t = s.trim();
                            (!t.is_empty()).then(|| t.to_string())
                        }
                        serde_json::Value::Object(map) => map
                            .get("vi")
                            .or_else(|| map.get("en"))
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToString::to_string),
                        _ => None,
                    });
                if let Some(tpl) = msg_tpl
                    && (q.is_some() || actor.is_some())
                {
                    let actor_str = actor.as_deref().unwrap_or("Ai đó");
                    let q_str = q.as_deref().unwrap_or("");
                    let rendered = tpl.replace("%1$s", actor_str).replace("%2$s", q_str);
                    let cleaned = rendered
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .trim_end_matches(':')
                        .trim()
                        .to_string();
                    if !cleaned.is_empty() {
                        return cleaned;
                    }
                }
                format_tagged_preview("[Bình chọn]", q)
            }),
        "chat.todo" => non_placeholder_preview_text(text)
            .filter(|t| t != "[Công việc]")
            .unwrap_or_else(|| {
                let title = json_val_first_clean_str(
                    &params,
                    &["title", "content", "description", "msg"],
                )
                .or_else(|| {
                    json_val_first_clean_str(&parsed, &["title", "content", "description", "msg"])
                });
                format_tagged_preview("[Công việc]", title)
            }),
        "chat.reminder" => non_placeholder_preview_text(text)
            .filter(|t| t != "[Nhắc hẹn]")
            .unwrap_or_else(|| {
                let title = json_val_first_clean_str(&params, &["title", "msg", "description"])
                    .or_else(|| {
                        json_val_first_clean_str(&parsed, &["title", "msg", "description"])
                    });
                format_tagged_preview("[Nhắc hẹn]", title)
            }),
        "chat.undo" => "Tin nhắn đã được thu hồi".to_string(),
        "chat.delete" | "chat.delete.everyone" => "[Tin nhắn đã bị xóa]".to_string(),
        "chat.e2ee" | "group.e2ee" => "[Tin nhắn mã hóa đầu cuối]".to_string(),
        "chat.list.action" => non_placeholder_preview_text(text).unwrap_or_else(|| {
            if let serde_json::Value::Array(items) = &parsed
                && let Some(found) = extract_list_action_array_preview(items)
            {
                return found;
            }
            if let Some(items) = params.get("actions").and_then(|v| v.as_array())
                && let Some(found) = extract_list_action_array_preview(items)
            {
                return found;
            }
            json_val_first_clean_str(&parsed, &["title", "description"])
                .or_else(|| json_val_first_clean_str(&params, &["title", "description"]))
                .unwrap_or_else(|| "[Cập nhật]".to_string())
        }),
        "chat.webcontent" | "chat.webcontent.v2" | "webcontent" => {
            non_placeholder_preview_text(text).unwrap_or_else(|| {
                let custom_msg = params.get("customMsg").and_then(|cm| {
                    cm.get("msg")
                        .and_then(|m| expand_highlights_msg(m, cm.get("highLightsV2")))
                });
                custom_msg
                    .or_else(|| {
                        json_val_first_clean_str(&parsed, &["title", "description", "href", "url"])
                    })
                    .or_else(|| {
                        json_val_first_clean_str(&params, &["title", "description", "href", "url"])
                    })
                    .unwrap_or_else(|| "[Tin nhắn Media]".to_string())
            })
        }
        "chat.link" => non_placeholder_preview_text(text).unwrap_or_else(|| {
            json_val_first_clean_str(&parsed, &["title", "description", "href", "url"])
                .or_else(|| {
                    json_val_first_clean_str(&params, &["title", "description", "href", "url"])
                })
                .unwrap_or_else(|| "[Liên kết]".to_string())
        }),
        "zinstant" | "chat.zinstant" => non_placeholder_preview_text(text).unwrap_or_else(|| {
            json_val_first_clean_str(&parsed, &["title"])
                .or_else(|| json_val_first_clean_str(&params, &["title"]))
                .unwrap_or_else(|| "[Thẻ tương tác]".to_string())
        }),
        "chat.miniapp" | "miniapp" => non_placeholder_preview_text(text).unwrap_or_else(|| {
            json_val_first_clean_str(&parsed, &["title", "appName", "name"])
                .or_else(|| json_val_first_clean_str(&params, &["title", "appName", "name"]))
                .unwrap_or_else(|| "[Mini App]".to_string())
        }),
        "chat.catalog" | "chat.product" => non_placeholder_preview_text(text).unwrap_or_else(|| {
            json_val_first_clean_str(&parsed, &["title", "name", "productName"])
                .or_else(|| json_val_first_clean_str(&params, &["title", "name", "productName"]))
                .unwrap_or_else(|| "[Sản phẩm]".to_string())
        }),
        "chat.bank" | "chat.transfer" => non_placeholder_preview_text(text).unwrap_or_else(|| {
            json_val_first_clean_str(&params, &["bankName", "holderName", "nameAccBank"])
                .or_else(|| {
                    json_val_first_clean_str(
                        &parsed,
                        &["bankName", "holderName", "nameAccBank", "title"],
                    )
                })
                .unwrap_or_else(|| "[Thẻ ngân hàng]".to_string())
        }),
        "chat.recommended" => {
            let action = parsed
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            match action.as_str() {
                "recommened.user"
                | "recommender.user"
                | "recommened.userinfo"
                | "recommender.userinfo" => {
                    let name =
                        json_val_first_clean_str(&params, &["dName", "displayName", "zaloName"])
                            .or_else(|| {
                                json_val_first_clean_str(&parsed, &["title", "description"])
                            })
                            .or_else(|| {
                                non_placeholder_preview_text(text).filter(|t| t != "[Danh thiếp]")
                            });
                    format_tagged_preview("[Danh thiếp]", name)
                }
                "recommened.group" | "recommender.group" => {
                    let name = json_val_first_clean_str(&params, &["name", "groupName"])
                        .or_else(|| json_val_first_clean_str(&parsed, &["title", "description"]))
                        .or_else(|| non_placeholder_preview_text(text));
                    format_tagged_preview("[Nhóm]", name)
                }
                "recommened.misscall"
                | "recommender.misscall"
                | "recommened.calltime"
                | "recommender.calltime"
                | "recommened.calling"
                | "recommender.calling"
                | "recommened.receivecall"
                | "recommender.receivecall"
                | "call"
                | "groupcall"
                | "missgroupcall" => summarize_recommended_call_preview(&action, &params),
                "recommened.miniapp" | "recommender.miniapp" => {
                    let label = json_val_first_clean_str(&params, &["title", "appName", "name"])
                        .or_else(|| {
                            json_val_first_clean_str(
                                &parsed,
                                &["title", "appName", "name", "description"],
                            )
                        })
                        .or_else(|| non_placeholder_preview_text(text));
                    format_tagged_preview("[Mini App]", label)
                }
                "recommened.product" | "recommender.product" => {
                    let label =
                        json_val_first_clean_str(&params, &["title", "name", "productName"])
                            .or_else(|| {
                                json_val_first_clean_str(
                                    &parsed,
                                    &["title", "name", "productName", "description"],
                                )
                            })
                            .or_else(|| non_placeholder_preview_text(text));
                    format_tagged_preview("[Sản phẩm]", label)
                }
                "recommened.sticker" | "recommender.sticker" => "[Sticker]".to_string(),
                _ => non_placeholder_preview_text(text).unwrap_or_else(|| {
                    let link =
                        json_val_first_clean_str(&parsed, &["title", "description", "href", "url"])
                            .or_else(|| {
                                json_val_first_clean_str(
                                    &params,
                                    &["title", "description", "href", "url"],
                                )
                            });
                    format_tagged_preview("[Liên kết]", link)
                }),
            }
        }
        "webchat" => non_placeholder_preview_text(text)
            .or_else(|| {
                let action = parsed
                    .get("action")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                if action == "msginfo.actionlist" {
                    params
                        .get("msg")
                        .and_then(|m| expand_highlights_msg(m, params.get("highLightsV2")))
                        .or_else(|| json_val_first_clean_str(&parsed, &["title", "description"]))
                } else {
                    None
                }
            })
            .or_else(|| match &parsed {
                serde_json::Value::String(s) => non_placeholder_preview_text(s),
                _ => None,
            })
            .unwrap_or_default(),
        _ if mt.starts_with("oa.") => non_placeholder_preview_text(text).unwrap_or_else(|| {
            json_val_first_clean_str(&parsed, &["title", "description"])
                .or_else(|| json_val_first_clean_str(&params, &["title", "description"]))
                .unwrap_or_else(|| "[Tin nhắn OA]".to_string())
        }),
        _ if mt.starts_with("call.")
            || mt.starts_with("voip.")
            || mt == "chat.call"
            || mt == "group.call" =>
        {
            let action = parsed
                .get("action")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if !action.is_empty()
                || params.get("calltype").is_some()
                || params.get("callType").is_some()
                || params.get("duration").is_some()
                || params.get("durationMs").is_some()
                || params.get("isVideo").is_some()
            {
                summarize_recommended_call_preview(&action, &params)
            } else {
                "[Cuộc gọi]".to_string()
            }
        }
        _ => non_placeholder_preview_text(text)
            .or_else(|| match parsed {
                serde_json::Value::String(s) => non_placeholder_preview_text(&s),
                _ => None,
            })
            .unwrap_or_default(),
    }
}

fn merge_uid_json_key(
    target_map: &mut serde_json::Map<String, serde_json::Value>,
    key: &str,
    existing_val: Option<&serde_json::Value>,
    incoming_val: Option<&serde_json::Value>,
    incoming_slice: &[&str],
) {
    let mut merged = Vec::<String>::new();
    let mut seen = HashSet::<String>::new();

    for src in [existing_val, incoming_val].into_iter().flatten() {
        if let serde_json::Value::Array(arr) = src {
            for item in arr {
                if let Some(uid) = item.as_str().map(str::trim).filter(|s| !s.is_empty())
                    && seen.insert(uid.to_string())
                {
                    merged.push(uid.to_string());
                }
            }
        }
    }
    for &raw in incoming_slice {
        let uid = raw.trim();
        if !uid.is_empty() && seen.insert(uid.to_string()) {
            merged.push(uid.to_string());
        }
    }

    if !merged.is_empty() {
        target_map.insert(
            key.to_string(),
            serde_json::Value::Array(merged.into_iter().map(serde_json::Value::String).collect()),
        );
    }
}

fn merge_extra_json_formatting(existing_extra: &str, incoming_extra: &str) -> String {
    let has_preserved = existing_extra.contains("seenUids")
        || existing_extra.contains("deliverUids")
        || existing_extra.contains("styles")
        || existing_extra.contains("textProperties")
        || existing_extra.contains("propertyExt")
        || existing_extra.contains("\"e2ee\"")
        || existing_extra.contains("mentions")
        || existing_extra.contains("retryPath")
        || existing_extra.contains("sendFailed");
    if !has_preserved {
        return incoming_extra.to_string();
    }
    let Ok(serde_json::Value::Object(existing_map)) =
        serde_json::from_str::<serde_json::Value>(existing_extra)
    else {
        return incoming_extra.to_string();
    };
    if incoming_extra.trim().is_empty() {
        return existing_extra.to_string();
    }
    let Ok(serde_json::Value::Object(mut incoming_map)) =
        serde_json::from_str::<serde_json::Value>(incoming_extra)
    else {
        return existing_extra.to_string();
    };

    let existing_seen = existing_map.get("seenUids");
    let incoming_seen = incoming_map.get("seenUids").cloned();
    merge_uid_json_key(
        &mut incoming_map,
        "seenUids",
        existing_seen,
        incoming_seen.as_ref(),
        &[],
    );

    let existing_deliver = existing_map.get("deliverUids");
    let incoming_deliver = incoming_map.get("deliverUids").cloned();
    merge_uid_json_key(
        &mut incoming_map,
        "deliverUids",
        existing_deliver,
        incoming_deliver.as_ref(),
        &[],
    );

    let incoming_lacks_styles = match incoming_map.get("styles") {
        None | Some(serde_json::Value::Null) => true,
        Some(serde_json::Value::Array(arr)) => arr.is_empty(),
        _ => false,
    };

    if incoming_lacks_styles {
        if let Some(styles) = existing_map.get("styles").filter(|v| !v.is_null()) {
            let has_non_empty = match styles {
                serde_json::Value::Array(arr) => !arr.is_empty(),
                _ => true,
            };
            if has_non_empty {
                incoming_map.insert("styles".to_string(), styles.clone());
            }
        }
        if !incoming_map.contains_key("textProperties")
            && let Some(tp) = existing_map.get("textProperties").filter(|v| !v.is_null())
        {
            incoming_map.insert("textProperties".to_string(), tp.clone());
        }
    }

    let incoming_lacks_mentions = match incoming_map.get("mentions") {
        None | Some(serde_json::Value::Null) => true,
        Some(serde_json::Value::Array(arr)) => arr.is_empty(),
        _ => false,
    };
    if incoming_lacks_mentions
        && let Some(mentions) = existing_map.get("mentions")
        && mentions.as_array().is_some_and(|arr| !arr.is_empty())
    {
        incoming_map.insert("mentions".to_string(), mentions.clone());
    }

    let incoming_lacks_retry_path = match incoming_map.get("retryPath") {
        None | Some(serde_json::Value::Null) => true,
        Some(serde_json::Value::String(s)) => s.trim().is_empty(),
        _ => false,
    };
    if incoming_lacks_retry_path
        && let Some(retry_path) = existing_map.get("retryPath")
        && retry_path
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
    {
        incoming_map.insert("retryPath".to_string(), retry_path.clone());
    }

    if !incoming_map.contains_key("sendFailed")
        && existing_map
            .get("sendFailed")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    {
        incoming_map.insert("sendFailed".to_string(), serde_json::Value::Bool(true));
    }

    if !incoming_map.contains_key("e2ee")
        && existing_map
            .get("e2ee")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    {
        incoming_map.insert("e2ee".to_string(), serde_json::Value::Bool(true));
    }

    let existing_prop_obj = existing_map.get("propertyExt").and_then(|v| match v {
        serde_json::Value::Object(m) => Some(m.clone()),
        serde_json::Value::String(s) => serde_json::from_str::<serde_json::Value>(s)
            .ok()
            .and_then(|parsed| parsed.as_object().cloned()),
        _ => None,
    });
    if let Some(ex_prop) = existing_prop_obj
        && let Some(ex_group_media) = ex_prop.get("groupMediaMsg").filter(|v| !v.is_null())
    {
        let mut inc_prop = incoming_map
            .get("propertyExt")
            .and_then(|v| match v {
                serde_json::Value::Object(m) => Some(m.clone()),
                serde_json::Value::String(s) => serde_json::from_str::<serde_json::Value>(s)
                    .ok()
                    .and_then(|parsed| parsed.as_object().cloned()),
                _ => None,
            })
            .unwrap_or_default();
        if !inc_prop.contains_key("groupMediaMsg") {
            inc_prop.insert("groupMediaMsg".to_string(), ex_group_media.clone());
            incoming_map.insert(
                "propertyExt".to_string(),
                serde_json::Value::Object(inc_prop),
            );
        }
    }

    serde_json::Value::Object(incoming_map).to_string()
}

fn merge_discarded_extra_json(keep_extra: &str, discard_extra: &str) -> String {
    let keep_trimmed = keep_extra.trim();
    let discard_trimmed = discard_extra.trim();
    if discard_trimmed.is_empty() {
        return keep_extra.to_string();
    }
    if keep_trimmed.is_empty() {
        return discard_extra.to_string();
    }
    let merged = merge_extra_json_formatting(discard_extra, keep_extra);
    let Ok(serde_json::Value::Object(discard_map)) =
        serde_json::from_str::<serde_json::Value>(discard_trimmed)
    else {
        return merged;
    };
    let Ok(serde_json::Value::Object(mut merged_map)) =
        serde_json::from_str::<serde_json::Value>(&merged)
    else {
        return merged;
    };
    for (k, v) in discard_map {
        if !merged_map.contains_key(&k) && !v.is_null() {
            merged_map.insert(k, v);
        }
    }
    serde_json::Value::Object(merged_map).to_string()
}

fn merge_reactions_json(existing_json: &str, incoming_json: &str) -> String {
    let existing_trimmed = existing_json.trim();
    let incoming_trimmed = incoming_json.trim();
    let existing_empty = existing_trimmed.is_empty() || existing_trimmed == "[]";
    let incoming_empty = incoming_trimmed.is_empty() || incoming_trimmed == "[]";
    if existing_empty && incoming_empty {
        return "[]".to_string();
    }
    if incoming_empty {
        return existing_trimmed.to_string();
    }
    if existing_empty {
        return incoming_trimmed.to_string();
    }

    if let (Ok(mut merged), Ok(incoming)) = (
        serde_json::from_str::<Vec<DbReaction>>(existing_trimmed),
        serde_json::from_str::<Vec<DbReaction>>(incoming_trimmed),
    ) {
        for inc in incoming {
            if inc.count <= 0 || inc.r_type < 0 {
                continue;
            }
            if let Some(existing) = merged.iter_mut().find(|r| {
                r.uid == inc.uid
                    && r.icon == inc.icon
                    && (!r.icon.is_empty() || (r.r_type == inc.r_type && r.ts == inc.ts))
            }) {
                if inc.r_type != 0 && (existing.r_type == 0 || inc.ts >= existing.ts) {
                    existing.r_type = inc.r_type;
                }
                existing.count = existing.count.max(inc.count);
                existing.ts = existing.ts.max(inc.ts);
            } else {
                merged.push(inc);
            }
        }
        if let Ok(json) = serde_json::to_string(&merged) {
            return json;
        }
    }

    if let (Ok(mut merged), Ok(incoming)) = (
        serde_json::from_str::<Vec<serde_json::Value>>(existing_trimmed),
        serde_json::from_str::<Vec<serde_json::Value>>(incoming_trimmed),
    ) {
        for inc in incoming {
            if !merged.contains(&inc) {
                merged.push(inc);
            }
        }
        if let Ok(json) = serde_json::to_string(&merged) {
            return json;
        }
    }

    incoming_trimmed.to_string()
}

fn json_scalar_matches_uid(val: &serde_json::Value, clean_uid: &str) -> bool {
    match val {
        serde_json::Value::String(s) => s.trim() == clean_uid,
        serde_json::Value::Number(n) => n.to_string() == clean_uid,
        _ => false,
    }
}

fn execute_user_upsert(stmt: &mut rusqlite::Statement<'_>, user: &DbUser) -> Result<()> {
    stmt.execute(params![
        user.uid,
        user.display_name,
        user.zalo_name,
        user.avatar,
        user.phone,
        user.status,
        user.gender,
        user.dob,
        i32::from(user.is_friend),
        user.last_action_time,
        user.updated_at,
        user.alias,
        i32::from(user.is_blocked),
        user.cover,
        user.sdob,
        i32::from(user.is_close_friend),
        user.account_type,
        user.oa_info_json,
        user.biz_pkg_json,
        i32::from(user.is_active_pc),
        i32::from(user.is_active_web),
        user.account_status,
        user.user_mode,
        user.username,
        user.bgavatar,
    ])?;
    Ok(())
}

fn upsert_users_tx(tx: &Transaction<'_>, users: &[DbUser]) -> Result<()> {
    if users.is_empty() {
        return Ok(());
    }
    let mut stmt = tx.prepare(UPSERT_USER_SQL)?;
    for user in users {
        execute_user_upsert(&mut stmt, user)?;
    }
    Ok(())
}

fn upsert_groups_tx(tx: &Transaction<'_>, groups: &[DbGroup]) -> Result<()> {
    if groups.is_empty() {
        return Ok(());
    }
    let mut stmt = tx.prepare(UPSERT_GROUP_SQL)?;
    for group in groups {
        let admin_ids_json = serde_json::to_string(&group.admin_ids)?;
        let member_ids_json = serde_json::to_string(&group.member_ids)?;
        let members_json = serde_json::to_string(&group.members)?;
        stmt.execute(params![
            group.group_id,
            group.name,
            group.avatar,
            group.description,
            group.creator_id,
            group.total_member,
            admin_ids_json,
            member_ids_json,
            members_json,
            group.version,
            group.updated_at,
            group.setting_json,
            group.pending_approve_json,
            group.invite_link,
            group.group_type,
            group.created_time,
        ])?;
    }
    Ok(())
}

fn execute_conversation_stmt(
    stmt: &mut rusqlite::Statement<'_>,
    conv: &DbConversation,
    include_labels_check_param: bool,
) -> Result<usize> {
    let trimmed_labels = conv.labels_json.trim();
    let labels_insert = if trimmed_labels.is_empty() {
        "[]"
    } else {
        trimmed_labels
    };
    let is_pinned = i32::from(conv.is_pinned);
    let is_muted = i32::from(conv.is_muted);
    let is_cloud = i32::from(conv.is_cloud);
    let is_hidden = i32::from(conv.is_hidden);
    let is_archived = i32::from(conv.is_archived);
    let auto_delete_ttl = conv.auto_delete_ttl.max(0);
    let unread_mentions = conv.unread_mentions.max(0);

    let mut param_values: Vec<&dyn rusqlite::ToSql> = vec![
        &conv.thread_id,
        &conv.thread_type,
        &conv.title,
        &conv.avatar,
        &conv.last_msg_id,
        &conv.last_msg_preview,
        &conv.last_msg_sender,
        &conv.last_msg_ts,
        &conv.unread_count,
        &is_pinned,
        &is_muted,
        &is_cloud,
        &labels_insert,
        &conv.updated_at,
        &is_hidden,
        &is_archived,
        &auto_delete_ttl,
        &unread_mentions,
        &conv.last_msg_sender_uid,
    ];
    if include_labels_check_param {
        param_values.push(&trimmed_labels);
    }
    let changed = stmt.execute(params_from_iter(param_values))?;
    Ok(changed)
}

fn execute_conversation_upsert(
    stmt: &mut rusqlite::Statement<'_>,
    conv: &DbConversation,
) -> Result<usize> {
    execute_conversation_stmt(stmt, conv, true)
}

fn execute_quick_message_upsert(
    stmt: &mut rusqlite::Statement<'_>,
    item: &DbQuickMessage,
) -> Result<()> {
    stmt.execute(params![
        item.id,
        item.keyword,
        item.message,
        item.msg_type,
        item.updated_at,
        item.media_json,
    ])?;
    Ok(())
}

fn execute_board_item_upsert(
    stmt: &mut rusqlite::Statement<'_>,
    thread_id: &str,
    thread_type: i32,
    item: &DbBoardItem,
) -> Result<()> {
    let params_json = if item.params_json.trim().is_empty() {
        "{}"
    } else {
        item.params_json.as_str()
    };
    stmt.execute(params![
        item.id,
        thread_id,
        thread_type,
        item.board_type,
        item.creator_id,
        item.title,
        params_json,
        item.start_time,
        item.duration,
        item.repeat_mode,
        i32::from(item.is_pinned),
        item.updated_at,
    ])?;
    Ok(())
}

fn upsert_draft_row(
    conn: &Connection,
    thread_id: &str,
    thread_type: i32,
    text: &str,
    updated_at: i64,
    meta_json: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO drafts (thread_id, thread_type, text, updated_at, meta_json) \
         VALUES (?1, ?2, ?3, ?4, ?5) \
         ON CONFLICT(thread_id, thread_type) DO UPDATE SET \
             text = excluded.text, \
             updated_at = excluded.updated_at, \
             meta_json = excluded.meta_json",
        params![thread_id, thread_type, text, updated_at, meta_json],
    )?;
    Ok(())
}

fn execute_zcloud_item_upsert(
    stmt: &mut rusqlite::Statement<'_>,
    item: &DbZCloudItem,
) -> Result<()> {
    let noise_id = item.noise_id.trim();
    if noise_id.is_empty() {
        return Ok(());
    }
    stmt.execute(params![
        noise_id,
        item.z_key,
        item.thread_id,
        item.thread_type,
        item.msg_type,
        item.action,
        item.action_type,
        item.cli_msg_id,
        item.glb_msg_id,
        item.src_id,
        item.dest_id,
        item.media_size,
        item.checksum,
        item.encrypt_info_json,
        item.media_info_json,
        item.msg_info_json,
        item.ts,
        item.cli_ts,
    ])?;
    Ok(())
}

fn is_backup_safe_kv_key(key: &str) -> bool {
    BACKUP_SAFE_KV_KEYS.contains(&key) || key.starts_with(KV_ZCLOUD_CURSOR_PREFIX)
}

fn load_kv_json_tx<T: serde::de::DeserializeOwned>(
    tx: &Transaction<'_>,
    key: &str,
) -> Result<Option<T>> {
    let raw: Option<String> = tx
        .query_row("SELECT value FROM kv_meta WHERE key = ?1", [key], |row| {
            row.get(0)
        })
        .optional()?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    Ok(Some(serde_json::from_str(trimmed)?))
}

fn save_kv_json_tx<T: Serialize + ?Sized>(
    tx: &Transaction<'_>,
    key: &str,
    value: &T,
) -> Result<()> {
    let json = serde_json::to_string(value)?;
    tx.execute(
        "INSERT INTO kv_meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, json],
    )?;
    Ok(())
}

fn save_kv_map_or_delete_tx<V: Serialize>(
    tx: &Transaction<'_>,
    key: &str,
    map: &BTreeMap<String, V>,
) -> Result<()> {
    if map.is_empty() {
        tx.execute("DELETE FROM kv_meta WHERE key = ?1", [key])?;
        Ok(())
    } else {
        save_kv_json_tx(tx, key, map)
    }
}

fn dedup_nonempty_strings(items: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(items.len());
    let mut seen = HashSet::with_capacity(items.len());
    for item in items {
        let trimmed = item.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn normalize_message_id(id: &str) -> &str {
    let trimmed = id.trim();
    if trimmed == "0" { "" } else { trimmed }
}

struct DiscardedMessageMeta {
    reactions_json: String,
    is_starred: i32,
    is_recalled: i32,
    is_deleted: i32,
    extra_json: String,
    cloud_tag: String,
    delivery_state: i32,
    is_self: i32,
}

fn is_e2ee_placeholder_msg_type(msg_type: &str) -> bool {
    matches!(msg_type, "chat.e2ee" | "group.e2ee")
}

fn has_decrypt_failed_true(extra_json: &str) -> bool {
    extra_json.contains("decryptFailed")
        && serde_json::from_str::<serde_json::Value>(extra_json)
            .ok()
            .and_then(|v| v.get("decryptFailed").and_then(serde_json::Value::as_bool))
            .unwrap_or(false)
}

fn extra_json_has_key(extra_json: &str, key: &str) -> bool {
    extra_json.contains(key)
        && serde_json::from_str::<serde_json::Value>(extra_json)
            .ok()
            .and_then(|v| v.as_object().map(|m| m.contains_key(key)))
            .unwrap_or(false)
}

fn strip_decrypt_failed(extra_json: &str) -> Option<String> {
    if !extra_json.contains("decryptFailed") {
        return None;
    }
    let Ok(serde_json::Value::Object(mut map)) =
        serde_json::from_str::<serde_json::Value>(extra_json)
    else {
        return None;
    };
    map.remove("decryptFailed")
        .map(|_| serde_json::Value::Object(map).to_string())
}

fn ensure_decrypt_failed_if_absent(extra_json: &str) -> Option<String> {
    let Ok(serde_json::Value::Object(mut map)) =
        serde_json::from_str::<serde_json::Value>(extra_json)
    else {
        return None;
    };
    if !map.contains_key("decryptFailed") {
        map.insert("decryptFailed".to_string(), serde_json::Value::Bool(true));
        Some(serde_json::Value::Object(map).to_string())
    } else {
        None
    }
}

fn execute_message_upsert(
    tx: &Transaction<'_>,
    lookup_stmt: &mut rusqlite::Statement<'_>,
    extra_lookup_stmt: &mut rusqlite::Statement<'_>,
    upsert_stmt: &mut rusqlite::Statement<'_>,
    msg: &DbMessage,
) -> Result<()> {
    execute_message_upsert_with_tag(tx, lookup_stmt, extra_lookup_stmt, upsert_stmt, msg, "")
}

fn execute_message_upsert_with_tag(
    tx: &Transaction<'_>,
    lookup_stmt: &mut rusqlite::Statement<'_>,
    extra_lookup_stmt: &mut rusqlite::Statement<'_>,
    upsert_stmt: &mut rusqlite::Statement<'_>,
    msg: &DbMessage,
    cloud_tag: &str,
) -> Result<()> {
    let normalized_cli = normalize_message_id(&msg.cli_msg_id);
    let normalized_msg_id = normalize_message_id(&msg.msg_id);

    let mut discarded_meta: Option<DiscardedMessageMeta> = None;
    let resolved_cli_msg_id: String;
    let effective_cli_msg_id: &str = if !normalized_msg_id.is_empty() {
        if let Some(existing_cli) = lookup_stmt
            .query_row(
                params![msg.thread_id, msg.thread_type, normalized_msg_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
        {
            let both_exist = !normalized_cli.is_empty()
                && existing_cli != normalized_cli
                && tx
                    .query_row(
                        "SELECT 1 FROM messages WHERE thread_id = ?1 AND thread_type = ?2 AND cli_msg_id = ?3 LIMIT 1",
                        params![msg.thread_id, msg.thread_type, normalized_cli],
                        |_| Ok(true),
                    )
                    .optional()?
                    .unwrap_or(false);
            if both_exist {
                resolved_cli_msg_id = existing_cli;
                let existing_is_synthetic = resolved_cli_msg_id.starts_with("msg_")
                    || resolved_cli_msg_id.starts_with("anon_");
                let incoming_is_synthetic =
                    normalized_cli.starts_with("msg_") || normalized_cli.starts_with("anon_");
                let (keep_cli, discard_cli) = if existing_is_synthetic && !incoming_is_synthetic {
                    (normalized_cli, resolved_cli_msg_id.as_str())
                } else {
                    (resolved_cli_msg_id.as_str(), normalized_cli)
                };
                discarded_meta = tx
                    .query_row(
                        "SELECT reactions_json, is_starred, is_recalled, is_deleted, extra_json, cloud_tag, delivery_state, is_self \
                         FROM messages WHERE thread_id = ?1 AND thread_type = ?2 AND cli_msg_id = ?3 LIMIT 1",
                        params![msg.thread_id, msg.thread_type, discard_cli],
                        |row| {
                            Ok(DiscardedMessageMeta {
                                reactions_json: row.get(0)?,
                                is_starred: row.get(1)?,
                                is_recalled: row.get(2)?,
                                is_deleted: row.get(3)?,
                                extra_json: row.get(4)?,
                                cloud_tag: row.get(5)?,
                                delivery_state: row.get(6)?,
                                is_self: row.get(7)?,
                            })
                        },
                    )
                    .optional()?;
                tx.execute(
                    "DELETE FROM messages_fts WHERE rowid IN ( \
                         SELECT id FROM messages WHERE thread_id = ?1 AND thread_type = ?2 AND cli_msg_id = ?3 \
                     )",
                    params![msg.thread_id, msg.thread_type, discard_cli],
                )?;
                tx.execute(
                    "DELETE FROM messages WHERE thread_id = ?1 AND thread_type = ?2 AND cli_msg_id = ?3",
                    params![msg.thread_id, msg.thread_type, discard_cli],
                )?;
                keep_cli
            } else {
                resolved_cli_msg_id = existing_cli;
                resolved_cli_msg_id.as_str()
            }
        } else if !normalized_cli.is_empty() {
            normalized_cli
        } else {
            resolved_cli_msg_id = format!("msg_{normalized_msg_id}");
            resolved_cli_msg_id.as_str()
        }
    } else if !normalized_cli.is_empty() {
        normalized_cli
    } else {
        resolved_cli_msg_id = format!("anon_{}_{}_{}", msg.ts, msg.raw_cmd, msg.uid_from);
        resolved_cli_msg_id.as_str()
    };

    let existing_row_meta: Option<(String, String, String)> = extra_lookup_stmt
        .query_row(
            params![msg.thread_id, msg.thread_type, effective_cli_msg_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let (existing_extra, existing_reactions, existing_msg_type) = match existing_row_meta {
        Some((e, r, t)) => (Some(e), Some(r), Some(t)),
        None => (None, None, None),
    };

    let combined_existing_extra: String = match (
        existing_extra.as_deref(),
        discarded_meta.as_ref().map(|d| d.extra_json.as_str()),
    ) {
        (Some(keep), Some(disc)) => merge_discarded_extra_json(keep, disc),
        (Some(keep), None) => keep.to_string(),
        (None, Some(disc)) => disc.to_string(),
        (None, None) => String::new(),
    };
    let discard_contributed_extra = discarded_meta
        .as_ref()
        .is_some_and(|d| !d.extra_json.trim().is_empty());

    let incoming_is_e2ee_placeholder = is_e2ee_placeholder_msg_type(&msg.msg_type);
    let existing_is_decrypted = existing_msg_type
        .as_deref()
        .is_some_and(|t| !t.is_empty() && !is_e2ee_placeholder_msg_type(t));
    let incoming_is_decrypted = !msg.msg_type.is_empty() && !incoming_is_e2ee_placeholder;
    let incoming_explicit_decrypt_failed = extra_json_has_key(&msg.extra_json, "decryptFailed");

    let mut effective_extra_json: Cow<'_, str> = if msg.extra_json.trim().is_empty() {
        if discard_contributed_extra {
            Cow::Owned(combined_existing_extra.clone())
        } else if incoming_is_decrypted && has_decrypt_failed_true(&combined_existing_extra) {
            strip_decrypt_failed(&combined_existing_extra).map_or(Cow::Borrowed(""), Cow::Owned)
        } else {
            Cow::Borrowed("")
        }
    } else if !combined_existing_extra.trim().is_empty() {
        Cow::Owned(merge_extra_json_formatting(
            &combined_existing_extra,
            &msg.extra_json,
        ))
    } else {
        Cow::Borrowed(msg.extra_json.as_str())
    };

    if incoming_is_e2ee_placeholder {
        if existing_is_decrypted {
            if let Some(cleaned) = strip_decrypt_failed(effective_extra_json.as_ref()) {
                effective_extra_json = Cow::Owned(cleaned);
            }
        } else if !incoming_explicit_decrypt_failed
            && has_decrypt_failed_true(&combined_existing_extra)
            && !effective_extra_json.trim().is_empty()
            && let Some(preserved) = ensure_decrypt_failed_if_absent(effective_extra_json.as_ref())
        {
            effective_extra_json = Cow::Owned(preserved);
        }
    } else if incoming_is_decrypted
        && !incoming_explicit_decrypt_failed
        && let Some(cleaned) = strip_decrypt_failed(effective_extra_json.as_ref())
    {
        effective_extra_json = Cow::Owned(cleaned);
    }

    let quote_json = msg.quote.as_ref().map(serde_json::to_string).transpose()?;
    let incoming_reactions_json = serde_json::to_string(&msg.reactions)?;
    let base_reactions = match (existing_reactions.as_deref(), discarded_meta.as_ref()) {
        (Some(keep), Some(disc)) => merge_reactions_json(keep, &disc.reactions_json),
        (Some(keep), None) => keep.to_string(),
        (None, Some(disc)) => disc.reactions_json.clone(),
        (None, None) => String::new(),
    };
    let reactions_json = merge_reactions_json(&base_reactions, &incoming_reactions_json);

    let effective_is_self =
        i32::from(msg.is_self).max(discarded_meta.as_ref().map_or(0, |d| d.is_self));
    let effective_is_recalled =
        i32::from(msg.is_recalled).max(discarded_meta.as_ref().map_or(0, |d| d.is_recalled));
    let effective_is_deleted =
        i32::from(msg.is_deleted).max(discarded_meta.as_ref().map_or(0, |d| d.is_deleted));
    let effective_is_starred =
        i32::from(msg.is_starred).max(discarded_meta.as_ref().map_or(0, |d| d.is_starred));
    let effective_delivery_state = match discarded_meta.as_ref() {
        Some(d) => {
            if msg.delivery_state == delivery_state::FAILED && d.delivery_state <= 0 {
                delivery_state::FAILED
            } else {
                msg.delivery_state.max(d.delivery_state)
            }
        }
        None => msg.delivery_state,
    };
    let effective_cloud_tag: &str = if !cloud_tag.trim().is_empty() {
        cloud_tag
    } else if let Some(d) = discarded_meta.as_ref()
        && !d.cloud_tag.trim().is_empty()
    {
        d.cloud_tag.as_str()
    } else {
        cloud_tag
    };

    upsert_stmt.execute(params![
        normalized_msg_id,
        effective_cli_msg_id,
        msg.thread_id,
        msg.thread_type,
        msg.uid_from,
        msg.sender_name,
        msg.msg_type,
        msg.content_text,
        msg.content_json,
        quote_json,
        reactions_json,
        msg.ts,
        effective_is_self,
        effective_is_recalled,
        effective_is_deleted,
        effective_delivery_state,
        msg.raw_cmd,
        msg.raw_st,
        msg.raw_at,
        effective_extra_json.as_ref(),
        msg.ttl.max(0),
        effective_is_starred,
        effective_cloud_tag,
    ])?;
    sync_message_fts_by_key_tx(tx, &msg.thread_id, msg.thread_type, effective_cli_msg_id)?;
    Ok(())
}

fn is_safe_sticker_filename(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && trimmed == name
        && !trimmed.contains(['/', '\\', '\0'])
        && trimmed != "."
        && trimmed != ".."
        && Path::new(trimmed).file_name().and_then(|n| n.to_str()) == Some(trimmed)
        && trimmed.to_ascii_lowercase().ends_with(".png")
}

fn collect_custom_sticker_assets(dir: &Path, raw_json: &str) -> BTreeMap<String, String> {
    let mut assets = BTreeMap::new();
    let Ok(canon_dir) = std::fs::canonicalize(dir) else {
        return assets;
    };
    let Ok(serde_json::Value::Array(items)) = serde_json::from_str::<serde_json::Value>(raw_json)
    else {
        return assets;
    };

    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let candidate_name = obj
            .get("file_path")
            .and_then(|v| v.as_str())
            .and_then(|p| Path::new(p).file_name().and_then(|n| n.to_str()))
            .map(ToString::to_string)
            .or_else(|| {
                obj.get("id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .map(|id| format!("{id}.png"))
            });
        let Some(filename) = candidate_name.filter(|n| is_safe_sticker_filename(n)) else {
            continue;
        };
        if assets.contains_key(&filename) {
            continue;
        }
        let path = dir.join(&filename);
        let Ok(canon_file) = std::fs::canonicalize(&path) else {
            continue;
        };
        if !canon_file.starts_with(&canon_dir) || !canon_file.is_file() {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&canon_file) else {
            continue;
        };
        if meta.len() > MAX_CUSTOM_STICKER_ASSET_BYTES {
            continue;
        }
        if let Ok(bytes) = std::fs::read(&canon_file) {
            assets.insert(
                filename,
                base64::engine::general_purpose::STANDARD.encode(bytes),
            );
        }
    }
    assets
}

type PreparedStickerAssets = (HashMap<String, PathBuf>, Vec<(PathBuf, Vec<u8>)>);

fn prepare_custom_sticker_assets(
    dir: &Path,
    assets: &BTreeMap<String, String>,
) -> Result<PreparedStickerAssets> {
    let mut planned_paths = HashMap::with_capacity(assets.len());
    let mut pending_writes = Vec::with_capacity(assets.len());
    for (filename, b64) in assets {
        if !is_safe_sticker_filename(filename) {
            return Err(StoreError::InvalidInput(format!(
                "Invalid custom sticker asset filename in backup: {filename}"
            )));
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64.trim())
            .map_err(|err| {
                StoreError::InvalidInput(format!(
                    "Invalid base64 encoding for custom sticker {filename}: {err}"
                ))
            })?;
        if bytes.len() as u64 > MAX_CUSTOM_STICKER_ASSET_BYTES {
            return Err(StoreError::InvalidInput(format!(
                "Custom sticker asset {filename} exceeds 2 MB limit"
            )));
        }
        let dest = dir.join(filename);
        planned_paths.insert(filename.clone(), dest.clone());
        pending_writes.push((dest, bytes));
    }
    Ok((planned_paths, pending_writes))
}

fn rewrite_custom_stickers_json(
    raw_json: &str,
    dir: &Path,
    restored: &HashMap<String, PathBuf>,
) -> String {
    let Ok(mut val) = serde_json::from_str::<serde_json::Value>(raw_json) else {
        return raw_json.to_string();
    };
    let Some(items) = val.as_array_mut() else {
        return raw_json.to_string();
    };

    for item in items {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        let from_file_path = obj
            .get("file_path")
            .and_then(|v| v.as_str())
            .and_then(|p| Path::new(p).file_name().and_then(|n| n.to_str()))
            .filter(|n| is_safe_sticker_filename(n))
            .map(ToString::to_string);
        let from_id = obj
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(|id| format!("{id}.png"))
            .filter(|n| is_safe_sticker_filename(n));

        let resolved_path = from_file_path
            .as_deref()
            .and_then(|fname| restored.get(fname).cloned())
            .or_else(|| {
                from_id
                    .as_deref()
                    .and_then(|fname| restored.get(fname).cloned())
            })
            .or_else(|| {
                from_file_path
                    .or(from_id)
                    .map(|fname| dir.join(fname))
                    .filter(|p| p.is_file())
            });

        if let Some(new_path) = resolved_path {
            obj.insert(
                "file_path".to_string(),
                serde_json::Value::String(new_path.to_string_lossy().into_owned()),
            );
        }
    }

    serde_json::to_string(&val).unwrap_or_else(|_| raw_json.to_string())
}

fn merge_reaction(
    reactions: &mut Vec<DbReaction>,
    incoming: DbReaction,
    preserve_max_count: bool,
) {
    if incoming.count <= 0 || incoming.r_type < 0 {
        if incoming.icon.is_empty() && incoming.r_type < 0 {
            reactions.retain(|r| r.uid != incoming.uid);
        } else {
            reactions.retain(|r| !(r.uid == incoming.uid && r.icon == incoming.icon));
        }
        return;
    }

    if let Some(existing) = reactions
        .iter_mut()
        .find(|r| r.uid == incoming.uid && r.icon == incoming.icon)
    {
        existing.r_type = incoming.r_type;
        existing.count = if preserve_max_count {
            existing.count.max(incoming.count)
        } else {
            incoming.count
        };
        existing.ts = if preserve_max_count {
            existing.ts.max(incoming.ts)
        } else {
            incoming.ts
        };
    } else {
        reactions.push(incoming);
    }
}

fn now_millis() -> i64 {
    Utc::now().timestamp_millis()
}

fn normalize_recent_searches(items: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(items.len().min(MAX_RECENT_SEARCHES));
    let mut seen = HashSet::new();
    for item in items {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
            if out.len() >= MAX_RECENT_SEARCHES {
                break;
            }
        }
    }
    out
}

fn prefixed_kv_key(prefix: &str, key: &str) -> Option<String> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(format!("{prefix}{trimmed}"))
    }
}

fn saved_file_kv_key(key: &str) -> Option<String> {
    prefixed_kv_key(KV_SAVED_PATH_PREFIX, key)
}

fn zcloud_cursor_kv_key(cursor_key: &str) -> Option<String> {
    prefixed_kv_key(KV_ZCLOUD_CURSOR_PREFIX, cursor_key)
}

fn push_escaped_like(out: &mut String, input: &str) {
    for ch in input.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
}

fn escape_like_pattern(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len() + 4);
    escaped.push('%');
    push_escaped_like(&mut escaped, input);
    escaped.push('%');
    escaped
}

fn escape_like_prefix(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len() + 4);
    push_escaped_like(&mut escaped, input);
    escaped.push('%');
    escaped
}

fn collect_rows<T>(rows: rusqlite::MappedRows<'_, impl FnMut(&Row<'_>) -> rusqlite::Result<T>>) -> Result<Vec<T>> {
    let mut out = Vec::new();
    for item in rows {
        out.push(item?);
    }
    Ok(out)
}

fn parse_json_col<T: serde::de::DeserializeOwned>(
    raw: &str,
    col_idx: usize,
) -> rusqlite::Result<T> {
    serde_json::from_str(raw).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(
            col_idx,
            rusqlite::types::Type::Text,
            Box::new(err),
        )
    })
}

fn map_user_row(row: &Row<'_>) -> rusqlite::Result<DbUser> {
    Ok(DbUser {
        uid: row.get(0)?,
        display_name: row.get(1)?,
        zalo_name: row.get(2)?,
        avatar: row.get(3)?,
        phone: row.get(4)?,
        status: row.get(5)?,
        gender: row.get(6)?,
        dob: row.get(7)?,
        is_friend: row.get::<_, i32>(8)? != 0,
        last_action_time: row.get(9)?,
        updated_at: row.get(10)?,
        alias: row.get(11)?,
        is_blocked: row.get::<_, i32>(12)? != 0,
        cover: row.get(13)?,
        sdob: row.get(14)?,
        is_close_friend: row.get::<_, i32>(15)? != 0,
        account_type: row.get(16)?,
        oa_info_json: row.get(17)?,
        biz_pkg_json: row.get(18)?,
        is_active_pc: row.get::<_, i32>(19)? != 0,
        is_active_web: row.get::<_, i32>(20)? != 0,
        account_status: row.get(21)?,
        user_mode: row.get(22)?,
        username: row.get(23)?,
        bgavatar: row.get(24)?,
    })
}

fn map_group_row(row: &Row<'_>) -> rusqlite::Result<DbGroup> {
    let admin_ids_raw: String = row.get(6)?;
    let member_ids_raw: String = row.get(7)?;
    let members_raw: String = row.get(8)?;

    Ok(DbGroup {
        group_id: row.get(0)?,
        name: row.get(1)?,
        avatar: row.get(2)?,
        description: row.get(3)?,
        creator_id: row.get(4)?,
        total_member: row.get(5)?,
        admin_ids: parse_json_col(&admin_ids_raw, 6)?,
        member_ids: parse_json_col(&member_ids_raw, 7)?,
        members: parse_json_col(&members_raw, 8)?,
        version: row.get(9)?,
        updated_at: row.get(10)?,
        setting_json: row.get(11)?,
        pending_approve_json: row.get(12)?,
        invite_link: row.get(13)?,
        group_type: row.get(14)?,
        created_time: row.get(15)?,
    })
}

fn map_conversation_row(row: &Row<'_>) -> rusqlite::Result<DbConversation> {
    Ok(DbConversation {
        thread_id: row.get(0)?,
        thread_type: row.get(1)?,
        title: row.get(2)?,
        avatar: row.get(3)?,
        last_msg_id: row.get(4)?,
        last_msg_preview: row.get(5)?,
        last_msg_sender: row.get(6)?,
        last_msg_ts: row.get(7)?,
        unread_count: row.get(8)?,
        is_pinned: row.get::<_, i32>(9)? != 0,
        is_muted: row.get::<_, i32>(10)? != 0,
        is_cloud: row.get::<_, i32>(11)? != 0,
        labels_json: row.get(12)?,
        updated_at: row.get(13)?,
        is_hidden: row.get::<_, i32>(14)? != 0,
        is_archived: row.get::<_, i32>(15)? != 0,
        auto_delete_ttl: row.get(16)?,
        unread_mentions: row.get(17)?,
        last_msg_sender_uid: row.get(18)?,
    })
}

fn map_message_row(row: &Row<'_>) -> rusqlite::Result<DbMessage> {
    let quote_raw: Option<String> = row.get(10)?;
    let reactions_raw: String = row.get(11)?;

    let quote = match quote_raw {
        Some(ref raw) if !raw.trim().is_empty() => Some(parse_json_col(raw, 10)?),
        _ => None,
    };
    let reactions = if reactions_raw.trim().is_empty() {
        Vec::new()
    } else {
        parse_json_col(&reactions_raw, 11)?
    };

    Ok(DbMessage {
        id: row.get(0)?,
        msg_id: row.get(1)?,
        cli_msg_id: row.get(2)?,
        thread_id: row.get(3)?,
        thread_type: row.get(4)?,
        uid_from: row.get(5)?,
        sender_name: row.get(6)?,
        msg_type: row.get(7)?,
        content_text: row.get(8)?,
        content_json: row.get(9)?,
        quote,
        reactions,
        ts: row.get(12)?,
        is_self: row.get::<_, i32>(13)? != 0,
        is_recalled: row.get::<_, i32>(14)? != 0,
        is_deleted: row.get::<_, i32>(15)? != 0,
        delivery_state: row.get(16)?,
        raw_cmd: row.get(17)?,
        raw_st: row.get(18)?,
        raw_at: row.get(19)?,
        extra_json: row.get(20)?,
        ttl: row.get(21)?,
        is_starred: row.get::<_, i32>(22)? != 0,
    })
}

fn map_backup_message_row(row: &Row<'_>) -> rusqlite::Result<BackupMessage> {
    let message = map_message_row(row)?;
    let cloud_tag: String = row.get(23)?;
    Ok(BackupMessage { message, cloud_tag })
}

fn map_sticker_cache_row(row: &Row<'_>) -> rusqlite::Result<DbStickerCache> {
    Ok(DbStickerCache {
        sticker_id: row.get(0)?,
        cate_id: row.get(1)?,
        url: row.get(2)?,
        sprite_url: row.get(3)?,
        webp_url: row.get(4)?,
        total_frames: row.get(5)?,
        duration: row.get(6)?,
        width: row.get(7)?,
        height: row.get(8)?,
        updated_at: row.get(9)?,
        sticker_type: row.get(10)?,
    })
}

fn map_media_store_row(row: &Row<'_>) -> rusqlite::Result<DbMediaStoreItem> {
    Ok(DbMediaStoreItem {
        thread_id: row.get(0)?,
        thread_type: row.get(1)?,
        item_id: row.get(2)?,
        media_type: row.get(3)?,
        sub_type: row.get(4)?,
        url: row.get(5)?,
        thumb_url: row.get(6)?,
        title: row.get(7)?,
        file_size: row.get(8)?,
        duration: row.get(9)?,
        width: row.get(10)?,
        height: row.get(11)?,
        ts: row.get(12)?,
    })
}

fn map_quick_message_row(row: &Row<'_>) -> rusqlite::Result<DbQuickMessage> {
    Ok(DbQuickMessage {
        id: row.get(0)?,
        keyword: row.get(1)?,
        message: row.get(2)?,
        msg_type: row.get(3)?,
        updated_at: row.get(4)?,
        media_json: row.get(5)?,
    })
}

fn map_board_item_row_offset(row: &Row<'_>, offset: usize) -> rusqlite::Result<DbBoardItem> {
    Ok(DbBoardItem {
        id: row.get(offset)?,
        thread_id: row.get(offset + 1)?,
        thread_type: row.get(offset + 2)?,
        board_type: row.get(offset + 3)?,
        creator_id: row.get(offset + 4)?,
        title: row.get(offset + 5)?,
        params_json: row.get(offset + 6)?,
        start_time: row.get(offset + 7)?,
        duration: row.get(offset + 8)?,
        repeat_mode: row.get(offset + 9)?,
        is_pinned: row.get::<_, i32>(offset + 10)? != 0,
        updated_at: row.get(offset + 11)?,
    })
}

fn map_board_item_row(row: &Row<'_>) -> rusqlite::Result<DbBoardItem> {
    map_board_item_row_offset(row, 0)
}

fn map_scheduled_message_row(row: &Row<'_>) -> rusqlite::Result<DbScheduledMessage> {
    let attachment_paths_raw: String = row.get(4)?;
    let attachment_paths = if attachment_paths_raw.trim().is_empty() {
        Vec::new()
    } else {
        parse_json_col(&attachment_paths_raw, 4)?
    };
    Ok(DbScheduledMessage {
        id: row.get(0)?,
        thread_id: row.get(1)?,
        thread_type: row.get(2)?,
        text: row.get(3)?,
        attachment_paths,
        send_at_ms: row.get(5)?,
        status: row.get(6)?,
        error_text: row.get(7)?,
        created_at_ms: row.get(8)?,
    })
}

fn map_e2ee_identity_row(row: &Row<'_>) -> rusqlite::Result<DbE2eeIdentity> {
    Ok(DbE2eeIdentity {
        key_id: row.get(0)?,
        pub_key_b64: row.get(1)?,
        priv_key_b64: row.get(2)?,
        reg_id: row.get(3)?,
        ts: row.get(4)?,
        version: row.get(5)?,
    })
}

fn map_e2ee_signed_prekey_row(row: &Row<'_>) -> rusqlite::Result<DbE2eeKeyRecord> {
    Ok(DbE2eeKeyRecord {
        key_id: row.get(0)?,
        pub_key_b64: row.get(1)?,
        priv_key_b64: row.get(2)?,
        signature_b64: row.get(3)?,
        reg_id: row.get(4)?,
        ts: row.get(5)?,
        version: row.get(6)?,
    })
}

fn map_e2ee_prekey_row(row: &Row<'_>) -> rusqlite::Result<DbE2eeKeyRecord> {
    Ok(DbE2eeKeyRecord {
        key_id: row.get(0)?,
        pub_key_b64: row.get(1)?,
        priv_key_b64: row.get(2)?,
        signature_b64: String::new(),
        reg_id: row.get(3)?,
        ts: row.get(4)?,
        version: row.get(5)?,
    })
}

fn map_e2ee_metadata_row(row: &Row<'_>) -> rusqlite::Result<DbE2eeMetadata> {
    Ok(DbE2eeMetadata {
        uid: row.get(0)?,
        devices_json: row.get(1)?,
        status: row.get(2)?,
        rqd_reinit_all: row.get::<_, i32>(3)? != 0,
        waiting_ack: row.get::<_, i32>(4)? != 0,
        e2d_err: row.get(5)?,
        disable_ts: row.get(6)?,
    })
}

fn format_sender_key_name(group_id: &str, sender_uid: &str) -> String {
    format!("{group_id}::{sender_uid}")
}

fn format_sender_key_name_for_device(group_id: &str, sender_uid: &str, device_id: i32) -> String {
    format!("{group_id}::{sender_uid}::{device_id}")
}

fn map_e2ee_group_metadata_row(row: &Row<'_>) -> rusqlite::Result<StoredE2eeGroupMetadata> {
    Ok(StoredE2eeGroupMetadata {
        group_id: row.get(0)?,
        status: row.get(1)?,
        sender_key_ready: row.get::<_, i32>(2)? != 0,
        updated_at: row.get(3)?,
    })
}

fn map_e2ee_sender_key_row(row: &Row<'_>) -> rusqlite::Result<StoredE2eeSenderKey> {
    Ok(StoredE2eeSenderKey {
        sender_key_name: row.get(0)?,
        group_id: row.get(1)?,
        sender_uid: row.get(2)?,
        record_json: row.get(3)?,
        updated_at: row.get(4)?,
    })
}

fn map_zcloud_item_row(row: &Row<'_>) -> rusqlite::Result<DbZCloudItem> {
    Ok(DbZCloudItem {
        noise_id: row.get(0)?,
        z_key: row.get(1)?,
        thread_id: row.get(2)?,
        thread_type: row.get(3)?,
        msg_type: row.get(4)?,
        action: row.get(5)?,
        action_type: row.get(6)?,
        cli_msg_id: row.get(7)?,
        glb_msg_id: row.get(8)?,
        src_id: row.get(9)?,
        dest_id: row.get(10)?,
        media_size: row.get(11)?,
        checksum: row.get(12)?,
        encrypt_info_json: row.get(13)?,
        media_info_json: row.get(14)?,
        msg_info_json: row.get(15)?,
        ts: row.get(16)?,
        cli_ts: row.get(17)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_user(uid: &str, name: &str, is_friend: bool) -> DbUser {
        DbUser {
            uid: uid.to_string(),
            display_name: name.to_string(),
            zalo_name: format!("{name}_zalo"),
            avatar: format!("https://example.com/{uid}.jpg"),
            phone: "0901234567".to_string(),
            status: "Online".to_string(),
            gender: 1,
            dob: 946_684_800,
            is_friend,
            last_action_time: 1_700_000_000_000,
            updated_at: 1_700_000_000_000,
            ..Default::default()
        }
    }

    fn sample_msg(cli_msg_id: &str, msg_id: &str, ts: i64, text: &str) -> DbMessage {
        DbMessage {
            id: 0,
            msg_id: msg_id.to_string(),
            cli_msg_id: cli_msg_id.to_string(),
            thread_id: "u1".to_string(),
            thread_type: thread_type::USER,
            uid_from: "u1".to_string(),
            sender_name: "Alice".to_string(),
            msg_type: "webchat".to_string(),
            content_text: text.to_string(),
            content_json: format!(r#"{{"msg":"{text}"}}"#),
            quote: None,
            reactions: Vec::new(),
            ts,
            is_self: false,
            is_recalled: false,
            is_deleted: false,
            delivery_state: delivery_state::SENT,
            raw_cmd: 501,
            raw_st: 0,
            raw_at: ts,
            extra_json: String::new(),
            ttl: 0,
            is_starred: false,
        }
    }

    #[test]
    fn user_and_group_upserts_queries_and_search() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        let users = vec![
            sample_user("u2", "Binh 100%_test", true),
            sample_user("u1", "An Nguyen", true),
            sample_user("u3", "Stranger", false),
        ];
        db.upsert_users(&users).expect("upsert users");

        let got = db.get_user("u1").expect("get user").expect("exists");
        assert_eq!(got.display_name, "An Nguyen");

        let friends = db.list_friends().expect("list friends");
        assert_eq!(friends.len(), 2);
        assert_eq!(friends[0].uid, "u1");
        assert_eq!(friends[1].uid, "u2");

        let wildcard_search = db.search_users("100%_").expect("escaped search");
        assert_eq!(wildcard_search.len(), 1);
        assert_eq!(wildcard_search[0].uid, "u2");

        let group = DbGroup {
            group_id: "g10".to_string(),
            name: "Rust Team".to_string(),
            avatar: "https://example.com/g10.jpg".to_string(),
            description: "Desktop client".to_string(),
            creator_id: "u1".to_string(),
            total_member: 2,
            admin_ids: vec!["u1".to_string()],
            member_ids: vec!["u1".to_string(), "u2".to_string()],
            members: vec![DbGroupMember {
                uid: "u1".to_string(),
                display_name: "An Nguyen".to_string(),
                avatar: String::new(),
                is_admin: true,
            }],
            version: "v42".to_string(),
            updated_at: 1_700_000_000_000,
            ..Default::default()
        };
        db.upsert_groups(std::slice::from_ref(&group))
            .expect("upsert groups");
        assert_eq!(db.get_group("g10").expect("get group"), Some(group));
        assert_eq!(db.list_groups().expect("list groups").len(), 1);
        assert!(db.delete_group("g10").expect("delete group"));
        assert!(db.get_group("g10").expect("get deleted group").is_none());
    }

    #[test]
    fn conversation_ordering_flags_and_bulk_sync() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        let conv_a = DbConversation {
            thread_id: "u1".to_string(),
            thread_type: thread_type::USER,
            title: "Alice".to_string(),
            last_msg_ts: 1000,
            ..Default::default()
        };
        let conv_b = DbConversation {
            thread_id: "g1".to_string(),
            thread_type: thread_type::GROUP,
            title: "Group".to_string(),
            last_msg_ts: 3000,
            ..Default::default()
        };
        let conv_c = DbConversation {
            thread_id: "u2".to_string(),
            thread_type: thread_type::USER,
            title: "Bob".to_string(),
            last_msg_ts: 2000,
            is_pinned: true,
            ..Default::default()
        };
        db.upsert_conversation(&conv_a).expect("upsert a");
        db.upsert_conversation(&conv_b).expect("upsert b");
        db.upsert_conversation(&conv_c).expect("upsert c");

        let list = db.list_conversations().expect("list convs");
        assert_eq!(
            list.iter().map(|c| c.thread_id.as_str()).collect::<Vec<_>>(),
            vec!["u2", "g1", "u1"]
        );

        assert!(db.set_pinned("u1", thread_type::USER, true).expect("pin u1"));
        assert!(db.set_muted("g1", thread_type::GROUP, true).expect("mute g1"));
        assert!(db.set_unread_count("g1", thread_type::GROUP, 2).expect("set unread"));
        assert!(db.increment_unread("g1", thread_type::GROUP).expect("inc unread"));
        db.update_conversation_preview(
            "u1",
            thread_type::USER,
            "m9",
            "Hello!",
            "Alice",
            "u1",
            5000,
        )
        .expect("update preview");

        let list_after = db.list_conversations().expect("list after");
        assert_eq!(list_after[0].thread_id, "u1");
        assert_eq!(list_after[0].last_msg_preview, "Hello!");
        assert_eq!(list_after[0].last_msg_sender, "Alice");
        assert_eq!(list_after[0].last_msg_sender_uid, "u1");
        assert_eq!(
            db.get_conversation("g1", thread_type::GROUP)
                .expect("get g1")
                .expect("g1 exists")
                .unread_count,
            3
        );

        db.bulk_sync_pins(&[("g1".to_string(), thread_type::GROUP)])
            .expect("bulk pins");
        db.bulk_sync_mutes(&[("u2".to_string(), thread_type::USER)])
            .expect("bulk mutes");
        db.bulk_sync_unreads(&[("u1".to_string(), thread_type::USER, 4)])
            .expect("bulk unreads");

        let g1 = db
            .get_conversation("g1", thread_type::GROUP)
            .expect("get g1")
            .expect("exists");
        let u1 = db
            .get_conversation("u1", thread_type::USER)
            .expect("get u1")
            .expect("exists");
        let u2 = db
            .get_conversation("u2", thread_type::USER)
            .expect("get u2")
            .expect("exists");

        assert!(g1.is_pinned && !g1.is_muted && g1.unread_count == 3);
        assert!(!u1.is_pinned && u1.unread_count == 4);
        assert!(!u2.is_pinned && u2.is_muted);
    }

    #[test]
    fn message_dedup_pagination_reactions_recall_delete_delivery_and_search() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let mut m1 = sample_msg("cli-1", "", 100, "First message");
        m1.delivery_state = delivery_state::SENDING;
        m1.quote = Some(DbQuote {
            msg_id: "m0".to_string(),
            cli_msg_id: "cli-0".to_string(),
            uid_from: "u2".to_string(),
            sender_name: "Bob".to_string(),
            msg_type: "webchat".to_string(),
            content_text: "Quoted".to_string(),
            ts: 90,
            attach_json: None,
        });
        db.upsert_message(&m1).expect("insert optimistic m1");

        let mut m1_ack = sample_msg("cli-1", "msg-100", 101, "First message updated");
        m1_ack.delivery_state = delivery_state::SENT;
        let mut m2 = sample_msg("cli-2", "msg-200", 200, "Second alpha");
        m2.is_self = true;
        let m3 = sample_msg("cli-3", "msg-300", 300, "Third beta");
        let m4 = sample_msg("cli-4", "msg-400", 400, "Fourth alpha 100%");
        db.upsert_messages_batch(&[m1_ack, m2, m3, m4])
            .expect("batch upsert");

        let page1 = db
            .get_messages("u1", thread_type::USER, 2, None)
            .expect("page 1");
        assert_eq!(
            page1.iter().map(|m| m.cli_msg_id.as_str()).collect::<Vec<_>>(),
            vec!["cli-3", "cli-4"]
        );

        let page2 = db
            .get_messages("u1", thread_type::USER, 5, Some(page1[0].ts))
            .expect("page 2");
        assert_eq!(
            page2.iter().map(|m| m.cli_msg_id.as_str()).collect::<Vec<_>>(),
            vec!["cli-1", "cli-2"]
        );
        assert_eq!(page2[0].msg_id, "msg-100");
        assert_eq!(page2[0].content_text, "First message updated");
        assert!(page2[0].quote.is_some());

        assert!(
            db.apply_reaction(
                "u1",
                thread_type::USER,
                "msg-200",
                "",
                DbReaction {
                    uid: "u1".to_string(),
                    icon: "/-heart".to_string(),
                    r_type: 5,
                    count: 1,
                    ts: 210,
                },
            )
            .expect("add reaction 1")
        );
        assert!(
            db.apply_reaction(
                "u1",
                thread_type::USER,
                "",
                "cli-2",
                DbReaction {
                    uid: "u1".to_string(),
                    icon: "/-heart".to_string(),
                    r_type: 5,
                    count: 2,
                    ts: 215,
                },
            )
            .expect("update reaction count")
        );
        assert!(
            db.apply_reaction(
                "u1",
                thread_type::USER,
                "msg-200",
                "",
                DbReaction {
                    uid: "u2".to_string(),
                    icon: "/-strong".to_string(),
                    r_type: 3,
                    count: 1,
                    ts: 220,
                },
            )
            .expect("add second user reaction")
        );
        assert!(
            db.apply_reaction(
                "u1",
                thread_type::USER,
                "msg-200",
                "",
                DbReaction {
                    uid: "u1".to_string(),
                    icon: "/-heart".to_string(),
                    r_type: 5,
                    count: 0,
                    ts: 225,
                },
            )
            .expect("remove reaction 1")
        );

        let msg2 = db
            .get_message("u1", thread_type::USER, "msg-200", "")
            .expect("get msg2")
            .expect("exists");
        assert_eq!(msg2.reactions.len(), 1);
        assert_eq!(msg2.reactions[0].uid, "u2");

        assert_eq!(
            db.mark_delivered_or_seen("u1", thread_type::USER, "msg-200", delivery_state::SEEN)
                .expect("mark seen"),
            1
        );
        assert_eq!(
            db.mark_delivered_or_seen(
                "u1",
                thread_type::USER,
                "msg-200",
                delivery_state::DELIVERED
            )
            .expect("older delivered state must not regress seen"),
            0
        );
        assert_eq!(
            db.get_message("u1", thread_type::USER, "msg-200", "")
                .expect("get msg2")
                .expect("exists")
                .delivery_state,
            delivery_state::SEEN
        );

        assert!(
            db.mark_recalled("u1", thread_type::USER, "msg-300", "")
                .expect("mark recalled")
        );
        assert!(
            db.mark_deleted("u1", thread_type::USER, "", "cli-1")
                .expect("mark deleted")
        );

        let deleted = db
            .get_message("u1", thread_type::USER, "", "cli-1")
            .expect("get deleted")
            .expect("row still in table");
        assert!(deleted.is_deleted);

        let visible = db
            .get_messages("u1", thread_type::USER, 10, None)
            .expect("visible messages");
        assert_eq!(visible.len(), 3);
        assert!(visible.iter().any(|m| m.cli_msg_id == "cli-3" && m.is_recalled));

        let hits = db
            .search_messages_in_thread("u1", thread_type::USER, "alpha", 10)
            .expect("search alpha");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].cli_msg_id, "cli-4");

        let exact_pct = db
            .search_messages_in_thread("u1", thread_type::USER, "100%", 10)
            .expect("search 100%");
        assert_eq!(exact_pct.len(), 1);
        assert_eq!(exact_pct[0].cli_msg_id, "cli-4");
    }

    #[test]
    fn kv_and_clear_all_account_data_preserves_theme() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        assert_eq!(
            db.get_kv("schema_version").expect("schema version").as_deref(),
            Some(CURRENT_SCHEMA_VERSION)
        );
        db.set_kv("theme", "dark").expect("set theme");
        db.set_kv("sync_cursor", "99999").expect("set cursor");
        db.set_kv("send2me_id", "8844221100").expect("set send2me_id");
        db.set_kv("pinned_board_ver", "42")
            .expect("set pinned_board_ver");

        let preserved_desktop_keys = [
            ("desktop_imei", "imei-desktop-001"),
            ("recent_country_iso", "VN"),
            ("recent_country_code", "+84"),
        ];
        for (key, value) in preserved_desktop_keys {
            db.set_kv(key, value).expect("set desktop continuity kv");
        }
        let cleared_session_keys = [
            ("quest_cert", "quest-cert-token"),
            ("cptch_cert", "cptch-cert-token"),
            ("recent_phone", "0901234567"),
        ];
        for (key, value) in cleared_session_keys {
            db.set_kv(key, value).expect("set session kv");
        }

        db.upsert_users(&[sample_user("u1", "User 1", true)])
            .expect("upsert user");
        db.upsert_conversation(&DbConversation {
            thread_id: "u1".to_string(),
            thread_type: thread_type::USER,
            title: "User 1".to_string(),
            ..Default::default()
        })
        .expect("upsert conv");
        db.upsert_message(&sample_msg("c1", "m1", 100, "hi"))
            .expect("upsert msg");

        db.clear_all_account_data().expect("clear account data");

        assert!(db.list_friends().expect("friends").is_empty());
        assert!(db.list_conversations().expect("convs").is_empty());
        assert!(
            db.get_messages("u1", thread_type::USER, 10, None)
                .expect("msgs")
                .is_empty()
        );
        assert_eq!(db.get_kv("sync_cursor").expect("cursor gone"), None);
        assert_eq!(db.get_kv("send2me_id").expect("send2me_id gone"), None);
        assert_eq!(
            db.get_kv("pinned_board_ver")
                .expect("pinned_board_ver gone"),
            None
        );
        assert_eq!(
            db.get_kv("theme").expect("theme kept").as_deref(),
            Some("dark")
        );
        assert_eq!(
            db.get_kv("schema_version").expect("schema kept").as_deref(),
            Some(CURRENT_SCHEMA_VERSION)
        );
        for (key, expected_value) in preserved_desktop_keys {
            assert_eq!(
                db.get_kv(key).expect("desktop continuity key kept").as_deref(),
                Some(expected_value)
            );
        }
        for (key, _) in cleared_session_keys {
            assert_eq!(db.get_kv(key).expect("session key cleared"), None);
        }

        assert!(db.delete_kv("theme").expect("delete theme"));
        assert_eq!(db.get_kv("theme").expect("theme deleted"), None);
    }

    #[test]
    fn open_disk_wal_persists_across_reopen() {
        let dir = std::env::temp_dir().join(format!(
            "zalorust_db_wal_test_{}",
            std::process::id()
        ));
        let db_file = dir.join("nested").join("zalo.db");
        {
            let db = ZaloDb::open(&db_file).expect("open disk db");
            db.set_kv("account", "uid-777").expect("set kv");
            let mode: String = db
                .lock()
                .expect("lock")
                .query_row("PRAGMA journal_mode", [], |r| r.get(0))
                .expect("pragma");
            assert_eq!(mode.to_ascii_lowercase(), "wal");
        }
        {
            let db = ZaloDb::open(&db_file).expect("reopen disk db");
            assert_eq!(db.get_kv("account").expect("get kv").as_deref(), Some("uid-777"));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn repair_empty_conversation_timestamps_and_title_tie_breaking() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let convs = [
            DbConversation {
                thread_id: "pin_b".to_string(),
                thread_type: thread_type::USER,
                title: "zebra pin".to_string(),
                last_msg_id: String::new(),
                last_msg_ts: 9000,
                is_pinned: true,
                ..Default::default()
            },
            DbConversation {
                thread_id: "pin_a".to_string(),
                thread_type: thread_type::USER,
                title: "Alpha Pin".to_string(),
                last_msg_id: String::new(),
                last_msg_ts: 8000,
                is_pinned: true,
                ..Default::default()
            },
            DbConversation {
                thread_id: "non_empty".to_string(),
                thread_type: thread_type::USER,
                title: "Zed With Msg".to_string(),
                last_msg_id: "msg-1".to_string(),
                last_msg_ts: 1200,
                ..Default::default()
            },
            DbConversation {
                thread_id: "empty_c".to_string(),
                thread_type: thread_type::USER,
                title: "charlie".to_string(),
                last_msg_id: String::new(),
                last_msg_ts: 5000,
                ..Default::default()
            },
            DbConversation {
                thread_id: "empty_a".to_string(),
                thread_type: thread_type::GROUP,
                title: "Alpha".to_string(),
                last_msg_id: String::new(),
                last_msg_ts: 3000,
                ..Default::default()
            },
            DbConversation {
                thread_id: "empty_b_zero".to_string(),
                thread_type: thread_type::USER,
                title: "bravo".to_string(),
                last_msg_id: String::new(),
                last_msg_ts: 0,
                ..Default::default()
            },
        ];
        for conv in &convs {
            db.upsert_conversation(conv).expect("upsert conv");
        }

        let repaired = db
            .repair_empty_conversation_timestamps()
            .expect("repair empty timestamps");
        assert_eq!(repaired, 4);

        let repaired_again = db
            .repair_empty_conversation_timestamps()
            .expect("repair empty timestamps idempotent");
        assert_eq!(repaired_again, 0);

        let non_empty = db
            .get_conversation("non_empty", thread_type::USER)
            .expect("get non_empty")
            .expect("exists");
        assert_eq!(non_empty.last_msg_ts, 1200);

        let empty_c = db
            .get_conversation("empty_c", thread_type::USER)
            .expect("get empty_c")
            .expect("exists");
        assert_eq!(empty_c.last_msg_ts, 0);

        let ordered = db.list_conversations().expect("list conversations");
        let ordered_ids: Vec<&str> = ordered.iter().map(|c| c.thread_id.as_str()).collect();
        assert_eq!(
            ordered_ids,
            vec![
                "pin_a",
                "pin_b",
                "non_empty",
                "empty_a",
                "empty_b_zero",
                "empty_c",
            ]
        );
    }

    #[test]
    fn delete_conversation_removes_row_and_marks_messages_deleted() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        db.upsert_conversation(&DbConversation {
            thread_id: "u1".to_string(),
            thread_type: thread_type::USER,
            title: "Alice".to_string(),
            last_msg_id: "m2".to_string(),
            last_msg_ts: 200,
            ..Default::default()
        })
        .expect("upsert target conv");
        db.upsert_conversation(&DbConversation {
            thread_id: "u1".to_string(),
            thread_type: thread_type::GROUP,
            title: "Same ID Group".to_string(),
            last_msg_id: "gm1".to_string(),
            last_msg_ts: 300,
            ..Default::default()
        })
        .expect("upsert other thread_type conv");

        let target_m1 = sample_msg("cli-1", "m1", 100, "Target 1");
        let target_m2 = sample_msg("cli-2", "m2", 200, "Target 2");
        let mut group_m1 = sample_msg("gcli-1", "gm1", 300, "Group msg");
        group_m1.thread_type = thread_type::GROUP;

        db.upsert_messages_batch(&[target_m1, target_m2, group_m1])
            .expect("upsert messages");

        assert!(
            db.delete_conversation("u1", thread_type::USER)
                .expect("delete target conversation")
        );
        assert!(
            !db.delete_conversation("u1", thread_type::USER)
                .expect("deleting missing conversation returns false")
        );

        assert!(
            db.get_conversation("u1", thread_type::USER)
                .expect("get deleted conv")
                .is_none()
        );
        assert!(
            db.get_messages("u1", thread_type::USER, 10, None)
                .expect("visible messages in deleted conv")
                .is_empty()
        );
        assert!(
            db.get_message("u1", thread_type::USER, "m1", "")
                .expect("get raw m1")
                .expect("m1 row exists")
                .is_deleted
        );
        assert!(
            db.get_message("u1", thread_type::USER, "m2", "")
                .expect("get raw m2")
                .expect("m2 row exists")
                .is_deleted
        );

        assert!(
            db.get_conversation("u1", thread_type::GROUP)
                .expect("get group conv")
                .is_some()
        );
        let group_msgs = db
            .get_messages("u1", thread_type::GROUP, 10, None)
            .expect("group messages preserved");
        assert_eq!(group_msgs.len(), 1);
        assert!(!group_msgs[0].is_deleted);
    }

    #[test]
    fn set_user_friend_toggles_status_and_updates_list_friends() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        let u1 = sample_user("u1", "An", false);
        let u2 = sample_user("u2", "Binh", true);
        db.upsert_users(&[u1, u2]).expect("upsert users");

        let initial: Vec<String> = db
            .list_friends()
            .expect("initial friends")
            .into_iter()
            .map(|u| u.uid)
            .collect();
        assert_eq!(initial, vec!["u2"]);

        assert!(db.set_user_friend("u1", true).expect("promote u1 to friend"));
        let u1_after = db.get_user("u1").expect("get u1").expect("u1 exists");
        assert!(u1_after.is_friend);
        assert!(u1_after.updated_at > 1_700_000_000_000);

        let both: Vec<String> = db
            .list_friends()
            .expect("friends after adding u1")
            .into_iter()
            .map(|u| u.uid)
            .collect();
        assert_eq!(both, vec!["u1", "u2"]);

        assert!(db.set_user_friend("u2", false).expect("unfriend u2"));
        let u2_after = db.get_user("u2").expect("get u2").expect("u2 exists");
        assert!(!u2_after.is_friend);

        let only_u1: Vec<String> = db
            .list_friends()
            .expect("friends after removing u2")
            .into_iter()
            .map(|u| u.uid)
            .collect();
        assert_eq!(only_u1, vec!["u1"]);

        assert!(!db.set_user_friend("missing", true).expect("missing uid"));
    }

    #[test]
    fn schema_v1_migrates_idempotently_to_v2_preserving_existing_data() {
        let dir = std::env::temp_dir().join(format!(
            "zalorust_v1_to_v2_migration_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db_file = dir.join("zalo.db");
        std::fs::create_dir_all(&dir).expect("create temp dir");

        {
            let conn = Connection::open(&db_file).expect("create v1 db");
            conn.execute_batch(
                "
                CREATE TABLE users (
                    uid TEXT PRIMARY KEY,
                    display_name TEXT NOT NULL,
                    zalo_name TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    phone TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL DEFAULT '',
                    gender INTEGER NOT NULL DEFAULT 0,
                    dob INTEGER NOT NULL DEFAULT 0,
                    is_friend INTEGER NOT NULL DEFAULT 0,
                    last_action_time INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL
                );
                CREATE TABLE groups (
                    group_id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    description TEXT NOT NULL DEFAULT '',
                    creator_id TEXT NOT NULL DEFAULT '',
                    total_member INTEGER NOT NULL DEFAULT 0,
                    admin_ids_json TEXT NOT NULL DEFAULT '[]',
                    member_ids_json TEXT NOT NULL DEFAULT '[]',
                    members_json TEXT NOT NULL DEFAULT '[]',
                    version TEXT NOT NULL DEFAULT '',
                    updated_at INTEGER NOT NULL
                );
                CREATE TABLE conversations (
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    title TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    last_msg_id TEXT NOT NULL DEFAULT '',
                    last_msg_preview TEXT NOT NULL DEFAULT '',
                    last_msg_sender TEXT NOT NULL DEFAULT '',
                    last_msg_ts INTEGER NOT NULL DEFAULT 0,
                    unread_count INTEGER NOT NULL DEFAULT 0,
                    is_pinned INTEGER NOT NULL DEFAULT 0,
                    is_muted INTEGER NOT NULL DEFAULT 0,
                    is_cloud INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL,
                    PRIMARY KEY (thread_id, thread_type)
                );
                CREATE TABLE messages (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    msg_id TEXT NOT NULL,
                    cli_msg_id TEXT NOT NULL,
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    uid_from TEXT NOT NULL,
                    sender_name TEXT NOT NULL,
                    msg_type TEXT NOT NULL,
                    content_text TEXT NOT NULL,
                    content_json TEXT NOT NULL,
                    quote_json TEXT,
                    reactions_json TEXT NOT NULL DEFAULT '[]',
                    ts INTEGER NOT NULL,
                    is_self INTEGER NOT NULL DEFAULT 0,
                    is_recalled INTEGER NOT NULL DEFAULT 0,
                    is_deleted INTEGER NOT NULL DEFAULT 0,
                    delivery_state INTEGER NOT NULL DEFAULT 1,
                    raw_cmd INTEGER NOT NULL DEFAULT 0,
                    raw_st INTEGER NOT NULL DEFAULT 0,
                    raw_at INTEGER NOT NULL DEFAULT 0,
                    UNIQUE(thread_id, thread_type, cli_msg_id)
                );
                CREATE TABLE kv_meta (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );
                INSERT INTO kv_meta (key, value) VALUES ('schema_version', '1'), ('theme', 'dark');
                INSERT INTO users (uid, display_name, zalo_name, avatar, is_friend, updated_at)
                    VALUES ('u1', 'Alice', 'alice_z', 'https://a.jpg', 1, 1000);
                INSERT INTO groups (group_id, name, avatar, updated_at)
                    VALUES ('g1', 'Core Group', 'https://g.jpg', 1000);
                INSERT INTO conversations (thread_id, thread_type, title, avatar, last_msg_id, last_msg_preview, last_msg_ts, updated_at)
                    VALUES ('u1', 0, 'Alice', 'https://a.jpg', 'm1', 'Old msg', 500, 1000);
                INSERT INTO messages (msg_id, cli_msg_id, thread_id, thread_type, uid_from, sender_name, msg_type, content_text, content_json, ts)
                    VALUES ('m1', 'c1', 'u1', 0, 'u1', 'Alice', 'webchat', 'Old msg', '{\"msg\":\"Old msg\"}', 500);
                ",
            )
            .expect("seed v1 schema and data");
        }

        {
            let db = ZaloDb::open(&db_file).expect("migrate v1 to v5");
            assert_eq!(db.get_kv("schema_version").expect("schema").as_deref(), Some(CURRENT_SCHEMA_VERSION));
            assert_eq!(db.get_kv("theme").expect("theme").as_deref(), Some("dark"));

            let user = db.get_user("u1").expect("user").expect("u1 preserved");
            assert_eq!(user.display_name, "Alice");
            assert_eq!(user.alias, "");
            assert!(!user.is_blocked);
            assert_eq!(user.cover, "");
            assert_eq!(user.sdob, "");
            assert_eq!(db.get_group("g1").expect("group").expect("g1 preserved").name, "Core Group");

            let conv = db
                .get_conversation("u1", thread_type::USER)
                .expect("conv")
                .expect("conv preserved");
            assert_eq!(conv.last_msg_preview, "Old msg");
            assert_eq!(conv.labels_json, "[]");
            assert!(!conv.is_hidden);
            assert!(!conv.is_archived);
            assert_eq!(conv.auto_delete_ttl, 0);
            assert_eq!(conv.unread_mentions, 0);

            let msgs = db.get_messages("u1", thread_type::USER, 10, None).expect("msgs");
            assert_eq!(msgs.len(), 1);
            assert_eq!(msgs[0].content_text, "Old msg");
            assert_eq!(msgs[0].extra_json, "");
            assert_eq!(msgs[0].ttl, 0);
            assert!(!msgs[0].is_starred);
        }

        {
            let db = ZaloDb::open(&db_file).expect("reopen migrated v5 db idempotently");
            assert_eq!(db.get_kv("schema_version").expect("schema").as_deref(), Some(CURRENT_SCHEMA_VERSION));
            assert_eq!(db.get_messages("u1", thread_type::USER, 10, None).expect("msgs").len(), 1);
        }

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn list_all_users_returns_friends_and_non_friends() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        db.upsert_users(&[
            sample_user("u3", "Stranger B", false),
            sample_user("u1", "Friend A", true),
            sample_user("u2", "Stranger A", false),
        ])
        .expect("upsert users");

        let friends = db.list_friends().expect("list friends");
        assert_eq!(friends.len(), 1);
        assert_eq!(friends[0].uid, "u1");

        let all = db.list_all_users().expect("list all users");
        let ids: Vec<&str> = all.iter().map(|u| u.uid.as_str()).collect();
        assert_eq!(ids, vec!["u1", "u2", "u3"]);
    }

    #[test]
    fn thread_media_messages_and_global_search_across_threads() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let mut photo = sample_msg("c1", "m1", 100, "[Hình ảnh]");
        photo.msg_type = "chat.photo".to_string();
        photo.content_json = r#"{"href":"https://cdn.example/1.jpg"}"#.to_string();

        let mut video = sample_msg("c2", "m2", 200, "[Video]");
        video.msg_type = "chat.video.msg".to_string();

        let mut file = sample_msg("c3", "m3", 300, "[Tệp] spec.pdf");
        file.msg_type = "share.file".to_string();
        file.content_json = r#"{"title":"Quarterly_Spec.pdf","href":"https://cdn.example/spec.pdf"}"#.to_string();

        let mut link = sample_msg("c4", "m4", 400, "Check this link");
        link.msg_type = "webchat".to_string();
        link.content_json = r#"{"url":"https://rust-lang.org"}"#.to_string();

        let mut sticker = sample_msg("c5", "m5", 450, "[Sticker]");
        sticker.msg_type = "chat.sticker".to_string();
        sticker.content_json = r#"{"id":42,"href":"https://cdn.example/sticker.png"}"#.to_string();

        let mut recalled_photo = sample_msg("c6", "m6", 500, "[Hình ảnh]");
        recalled_photo.msg_type = "chat.photo".to_string();
        recalled_photo.is_recalled = true;

        let mut deleted_file = sample_msg("c7", "m7", 600, "[Tệp] secret.pdf");
        deleted_file.msg_type = "share.file".to_string();
        deleted_file.is_deleted = true;

        let mut other_thread_msg = sample_msg("c8", "m8", 700, "Rust QUARTERLY report");
        other_thread_msg.thread_id = "g99".to_string();
        other_thread_msg.thread_type = thread_type::GROUP;

        db.upsert_messages_batch(&[
            photo,
            video,
            file,
            link,
            sticker,
            recalled_photo,
            deleted_file,
            other_thread_msg,
        ])
        .expect("insert messages");

        let media = db
            .get_thread_media_messages("u1", thread_type::USER, 10)
            .expect("thread media");
        let media_ids: Vec<&str> = media.iter().map(|m| m.msg_id.as_str()).collect();
        assert_eq!(media_ids, vec!["m4", "m3", "m2", "m1"]);

        let global_hits = db
            .search_all_messages("quarterly", 10)
            .expect("global search across text and json");
        let hit_ids: Vec<&str> = global_hits.iter().map(|m| m.msg_id.as_str()).collect();
        assert_eq!(hit_ids, vec!["m8", "m3"]);
    }

    #[test]
    fn bulk_sync_pins_and_mutes_preserve_cloud_and_insert_missing_friends() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let mut friend_no_conv = sample_user("u_pin", "", true);
        friend_no_conv.zalo_name = "Pinned Friend".to_string();
        let friend_mute = sample_user("u_mute", "Muted Friend", true);
        db.upsert_users(&[friend_no_conv, friend_mute])
            .expect("upsert users");

        db.upsert_conversation(&DbConversation {
            thread_id: "cloud_1".to_string(),
            thread_type: thread_type::USER,
            title: "Cloud của tôi".to_string(),
            is_cloud: true,
            is_pinned: true,
            ..Default::default()
        })
        .expect("upsert cloud");

        db.upsert_conversation(&DbConversation {
            thread_id: "u_old".to_string(),
            thread_type: thread_type::USER,
            title: "Old Pin".to_string(),
            is_pinned: true,
            ..Default::default()
        })
        .expect("upsert old conv");

        db.bulk_sync_pins(&[("u_pin".to_string(), thread_type::USER)])
            .expect("bulk sync pins");
        db.bulk_sync_mutes(&[("u_mute".to_string(), thread_type::USER)])
            .expect("bulk sync mutes");

        let cloud = db
            .get_conversation("cloud_1", thread_type::USER)
            .expect("get cloud")
            .expect("cloud exists");
        assert!(cloud.is_pinned);

        let pinned_friend = db
            .get_conversation("u_pin", thread_type::USER)
            .expect("get u_pin")
            .expect("missing friend inserted");
        assert!(pinned_friend.is_pinned);
        assert_eq!(pinned_friend.title, "Pinned Friend");
        assert_eq!(pinned_friend.last_msg_ts, 0);

        let old_conv = db
            .get_conversation("u_old", thread_type::USER)
            .expect("get u_old")
            .expect("exists");
        assert!(!old_conv.is_pinned);

        let muted_friend = db
            .get_conversation("u_mute", thread_type::USER)
            .expect("get u_mute")
            .expect("missing muted friend inserted");
        assert!(muted_friend.is_muted);
        assert_eq!(muted_friend.title, "Muted Friend");

        db.set_kv("cloud_unpinned", "1").expect("set cloud_unpinned");
        db.bulk_sync_pins(&[]).expect("bulk sync pins respects cloud_unpinned");
        assert!(
            !db.get_conversation("cloud_1", thread_type::USER)
                .expect("get cloud")
                .expect("exists")
                .is_pinned
        );
    }

    #[test]
    fn bulk_sync_unreads_preserves_live_counts_and_inserts_missing_friends() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        db.upsert_users(&[sample_user("u_missing", "Missing Unread Friend", true)])
            .expect("upsert friend");

        db.upsert_conversation(&DbConversation {
            thread_id: "u_live".to_string(),
            thread_type: thread_type::USER,
            title: "Live".to_string(),
            unread_count: 5,
            ..Default::default()
        })
        .expect("upsert u_live");

        db.upsert_conversation(&DbConversation {
            thread_id: "u_both".to_string(),
            thread_type: thread_type::USER,
            title: "Both".to_string(),
            unread_count: 3,
            ..Default::default()
        })
        .expect("upsert u_both");

        db.upsert_conversation(&DbConversation {
            thread_id: "u_zero".to_string(),
            thread_type: thread_type::USER,
            title: "Zero".to_string(),
            unread_count: 0,
            ..Default::default()
        })
        .expect("upsert u_zero");

        db.bulk_sync_unreads(&[
            ("u_both".to_string(), thread_type::USER, 1),
            ("u_zero".to_string(), thread_type::USER, 1),
            ("u_missing".to_string(), thread_type::USER, 1),
        ])
        .expect("bulk sync unreads");

        assert_eq!(
            db.get_conversation("u_live", thread_type::USER)
                .expect("u_live")
                .expect("exists")
                .unread_count,
            5
        );
        assert_eq!(
            db.get_conversation("u_both", thread_type::USER)
                .expect("u_both")
                .expect("exists")
                .unread_count,
            3
        );
        assert_eq!(
            db.get_conversation("u_zero", thread_type::USER)
                .expect("u_zero")
                .expect("exists")
                .unread_count,
            1
        );
        let inserted = db
            .get_conversation("u_missing", thread_type::USER)
            .expect("u_missing")
            .expect("missing friend inserted");
        assert_eq!(inserted.unread_count, 1);
        assert_eq!(inserted.title, "Missing Unread Friend");
    }

    #[test]
    fn mark_delivered_or_seen_updates_earlier_self_messages_and_cli_msg_id() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let mut self_1 = sample_msg("cli-100", "msg-100", 100, "S1");
        self_1.is_self = true;
        let peer = sample_msg("cli-150", "msg-150", 150, "Peer");
        let mut self_2 = sample_msg("cli-200", "msg-200", 200, "S2");
        self_2.is_self = true;
        let mut self_3 = sample_msg("cli-300", "msg-300", 300, "S3");
        self_3.is_self = true;

        db.upsert_messages_batch(&[self_1, peer, self_2, self_3])
            .expect("insert messages");

        let updated_delivered = db
            .mark_delivered_or_seen("u1", thread_type::USER, "msg-200", delivery_state::DELIVERED)
            .expect("mark delivered up to 200");
        assert_eq!(updated_delivered, 2);

        assert_eq!(
            db.get_message("u1", thread_type::USER, "msg-100", "").unwrap().unwrap().delivery_state,
            delivery_state::DELIVERED
        );
        assert_eq!(
            db.get_message("u1", thread_type::USER, "msg-150", "").unwrap().unwrap().delivery_state,
            delivery_state::SENT
        );
        assert_eq!(
            db.get_message("u1", thread_type::USER, "msg-300", "").unwrap().unwrap().delivery_state,
            delivery_state::SENT
        );

        let updated_seen = db
            .mark_delivered_or_seen("u1", thread_type::USER, "cli-300", delivery_state::SEEN)
            .expect("mark seen via cli_msg_id");
        assert_eq!(updated_seen, 3);
        assert_eq!(
            db.get_message("u1", thread_type::USER, "msg-300", "").unwrap().unwrap().delivery_state,
            delivery_state::SEEN
        );

        let updated_none = db
            .mark_delivered_or_seen("u1", thread_type::USER, "missing-id", delivery_state::SEEN)
            .expect("missing id returns 0");
        assert_eq!(updated_none, 0);
    }

    #[test]
    fn refresh_conversation_last_preview_handles_text_media_recall_delete_and_empty() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        db.upsert_conversation(&DbConversation {
            thread_id: "u1".to_string(),
            thread_type: thread_type::USER,
            title: "Alice".to_string(),
            ..Default::default()
        })
        .expect("upsert conv");

        let mut photo = sample_msg("cli-1", "msg-1", 100, "");
        photo.msg_type = "chat.photo".to_string();
        let mut self_text = sample_msg("cli-2", "msg-2", 200, "Latest text");
        self_text.is_self = true;
        self_text.sender_name = "Alice".to_string();

        db.upsert_messages_batch(&[photo, self_text])
            .expect("insert messages");

        db.refresh_conversation_last_preview("u1", thread_type::USER)
            .expect("refresh after text");
        let conv = db.get_conversation("u1", thread_type::USER).unwrap().unwrap();
        assert_eq!(conv.last_msg_id, "msg-2");
        assert_eq!(conv.last_msg_preview, "Latest text");
        assert_eq!(conv.last_msg_sender, "Bạn");
        assert_eq!(conv.last_msg_ts, 200);

        db.mark_recalled("u1", thread_type::USER, "msg-2", "").expect("recall msg-2");
        db.refresh_conversation_last_preview("u1", thread_type::USER)
            .expect("refresh after recall");
        let conv = db.get_conversation("u1", thread_type::USER).unwrap().unwrap();
        assert_eq!(conv.last_msg_preview, "Tin nhắn đã được thu hồi");

        db.mark_deleted("u1", thread_type::USER, "msg-2", "").expect("delete msg-2");
        db.refresh_conversation_last_preview("u1", thread_type::USER)
            .expect("refresh falls back to photo");
        let conv = db.get_conversation("u1", thread_type::USER).unwrap().unwrap();
        assert_eq!(conv.last_msg_id, "msg-1");
        assert_eq!(conv.last_msg_preview, "[Hình ảnh]");
        assert_eq!(conv.last_msg_sender, "Alice");
        assert_eq!(conv.last_msg_ts, 100);

        db.mark_deleted("u1", thread_type::USER, "msg-1", "").expect("delete msg-1");
        db.refresh_conversation_last_preview("u1", thread_type::USER)
            .expect("refresh when no messages remain");
        let conv = db.get_conversation("u1", thread_type::USER).unwrap().unwrap();
        assert_eq!(conv.last_msg_id, "");
        assert_eq!(conv.last_msg_preview, "");
        assert_eq!(conv.last_msg_sender, "");
        assert_eq!(conv.last_msg_ts, 0);
    }

    #[test]
    fn labels_sticker_cache_and_media_store_cache_round_trip() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        db.upsert_conversation(&DbConversation {
            thread_id: "u1".to_string(),
            thread_type: thread_type::USER,
            title: "Alice".to_string(),
            ..Default::default()
        })
        .expect("upsert conv");
        db.set_conversation_labels("u1", thread_type::USER, r#"["vip","work"]"#)
            .expect("set labels");
        assert_eq!(
            db.get_conversation("u1", thread_type::USER)
                .unwrap()
                .unwrap()
                .labels_json,
            r#"["vip","work"]"#
        );

        let stickers = vec![
            DbStickerCache {
                sticker_id: 101,
                cate_id: 12,
                url: "https://cdn.example/s101.png".to_string(),
                sprite_url: "https://cdn.example/s101_sprite.png".to_string(),
                webp_url: "https://cdn.example/s101.webp".to_string(),
                total_frames: 16,
                duration: 1200,
                width: 130,
                height: 130,
                updated_at: 5000,
                sticker_type: 2,
            },
            DbStickerCache {
                sticker_id: 102,
                cate_id: 12,
                url: "https://cdn.example/s102.png".to_string(),
                sprite_url: String::new(),
                webp_url: String::new(),
                total_frames: 1,
                duration: 0,
                width: 130,
                height: 130,
                updated_at: 5001,
                ..Default::default()
            },
        ];
        db.upsert_sticker_cache(&stickers).expect("upsert stickers");
        let fetched = db.get_sticker_cache(&[101, 102, 999]).expect("get stickers");
        assert_eq!(fetched.len(), 2);
        assert!(fetched.contains(&stickers[0]));
        assert!(fetched.contains(&stickers[1]));
        assert_eq!(fetched.iter().find(|s| s.sticker_id == 102).unwrap().sticker_type, 1);
        assert!(db.get_sticker_cache(&[]).expect("empty ids").is_empty());

        let media_items = vec![
            DbMediaStoreItem {
                thread_id: "u1".to_string(),
                thread_type: thread_type::USER,
                item_id: "item-1".to_string(),
                media_type: "photo".to_string(),
                sub_type: 1,
                url: "https://cdn.example/1.jpg".to_string(),
                thumb_url: "https://cdn.example/1_t.jpg".to_string(),
                title: "1.jpg".to_string(),
                file_size: 102_400,
                duration: 0,
                width: 1920,
                height: 1080,
                ts: 1000,
            },
            DbMediaStoreItem {
                thread_id: "u1".to_string(),
                thread_type: thread_type::USER,
                item_id: "item-2".to_string(),
                media_type: "video".to_string(),
                sub_type: 2,
                url: "https://cdn.example/2.mp4".to_string(),
                thumb_url: "https://cdn.example/2_t.jpg".to_string(),
                title: "clip.mp4".to_string(),
                file_size: 4_096_000,
                duration: 15_000,
                width: 1280,
                height: 720,
                ts: 2000,
            },
        ];
        db.upsert_media_store_items(&media_items)
            .expect("upsert media store");
        let listed = db
            .list_media_store_items("u1", thread_type::USER)
            .expect("list media store");
        assert_eq!(listed, vec![media_items[1].clone(), media_items[0].clone()]);

        let filtered_video = db
            .list_media_store_items_filtered("u1", thread_type::USER, Some("video"), 10, 0)
            .expect("filtered video");
        assert_eq!(filtered_video, vec![media_items[1].clone()]);

        let paged = db
            .list_media_store_items_filtered("u1", thread_type::USER, None, 1, 1)
            .expect("paged media store");
        assert_eq!(paged, vec![media_items[0].clone()]);

        assert_eq!(db.clear_thread_media_store("u1", thread_type::USER).expect("clear"), 2);
        assert!(db.list_media_store_items("u1", thread_type::USER).expect("empty").is_empty());
    }

    #[test]
    fn schema_v3_migration_preserves_higher_versions_and_creates_tables_and_indexes() {
        let dir = std::env::temp_dir().join(format!(
            "zalorust_v3_migration_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db_file = dir.join("zalo.db");
        std::fs::create_dir_all(&dir).expect("create temp dir");

        {
            let conn = Connection::open(&db_file).expect("seed v2 db");
            conn.execute_batch(
                "
                CREATE TABLE users (
                    uid TEXT PRIMARY KEY,
                    display_name TEXT NOT NULL,
                    zalo_name TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    phone TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL DEFAULT '',
                    gender INTEGER NOT NULL DEFAULT 0,
                    dob INTEGER NOT NULL DEFAULT 0,
                    is_friend INTEGER NOT NULL DEFAULT 0,
                    last_action_time INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL
                );
                CREATE TABLE groups (
                    group_id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    description TEXT NOT NULL DEFAULT '',
                    creator_id TEXT NOT NULL DEFAULT '',
                    total_member INTEGER NOT NULL DEFAULT 0,
                    admin_ids_json TEXT NOT NULL DEFAULT '[]',
                    member_ids_json TEXT NOT NULL DEFAULT '[]',
                    members_json TEXT NOT NULL DEFAULT '[]',
                    version TEXT NOT NULL DEFAULT '',
                    updated_at INTEGER NOT NULL
                );
                CREATE TABLE conversations (
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    title TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    last_msg_id TEXT NOT NULL DEFAULT '',
                    last_msg_preview TEXT NOT NULL DEFAULT '',
                    last_msg_sender TEXT NOT NULL DEFAULT '',
                    last_msg_ts INTEGER NOT NULL DEFAULT 0,
                    unread_count INTEGER NOT NULL DEFAULT 0,
                    is_pinned INTEGER NOT NULL DEFAULT 0,
                    is_muted INTEGER NOT NULL DEFAULT 0,
                    is_cloud INTEGER NOT NULL DEFAULT 0,
                    labels_json TEXT NOT NULL DEFAULT '[]',
                    updated_at INTEGER NOT NULL,
                    PRIMARY KEY (thread_id, thread_type)
                );
                CREATE TABLE messages (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    msg_id TEXT NOT NULL,
                    cli_msg_id TEXT NOT NULL,
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    uid_from TEXT NOT NULL,
                    sender_name TEXT NOT NULL,
                    msg_type TEXT NOT NULL,
                    content_text TEXT NOT NULL,
                    content_json TEXT NOT NULL,
                    quote_json TEXT,
                    reactions_json TEXT NOT NULL DEFAULT '[]',
                    ts INTEGER NOT NULL,
                    is_self INTEGER NOT NULL DEFAULT 0,
                    is_recalled INTEGER NOT NULL DEFAULT 0,
                    is_deleted INTEGER NOT NULL DEFAULT 0,
                    delivery_state INTEGER NOT NULL DEFAULT 1,
                    raw_cmd INTEGER NOT NULL DEFAULT 0,
                    raw_st INTEGER NOT NULL DEFAULT 0,
                    raw_at INTEGER NOT NULL DEFAULT 0,
                    extra_json TEXT NOT NULL DEFAULT '',
                    UNIQUE(thread_id, thread_type, cli_msg_id)
                );
                CREATE TABLE kv_meta (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );
                CREATE TABLE sticker_cache (
                    sticker_id INTEGER PRIMARY KEY,
                    cate_id INTEGER NOT NULL,
                    url TEXT NOT NULL,
                    sprite_url TEXT NOT NULL,
                    webp_url TEXT NOT NULL,
                    total_frames INTEGER NOT NULL,
                    duration INTEGER NOT NULL,
                    width INTEGER NOT NULL,
                    height INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL
                );
                CREATE TABLE media_store_cache (
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    item_id TEXT NOT NULL,
                    media_type TEXT NOT NULL,
                    sub_type INTEGER NOT NULL,
                    url TEXT NOT NULL,
                    thumb_url TEXT NOT NULL,
                    title TEXT NOT NULL,
                    file_size INTEGER NOT NULL,
                    duration INTEGER NOT NULL,
                    width INTEGER NOT NULL,
                    height INTEGER NOT NULL,
                    ts INTEGER NOT NULL,
                    PRIMARY KEY(thread_id, thread_type, item_id)
                );
                INSERT INTO kv_meta (key, value) VALUES ('schema_version', '2');
                ",
            )
            .expect("seed v2");
        }

        {
            let db = ZaloDb::open(&db_file).expect("migrate v2 to v5");
            assert_eq!(db.get_kv("schema_version").expect("ver").as_deref(), Some(CURRENT_SCHEMA_VERSION));

            let conn = db.lock().expect("lock");
            for idx in [
                "idx_conversations_sort",
                "idx_messages_thread_type",
                "idx_messages_self_stickers",
                "idx_messages_msg_id_partial",
                "idx_messages_starred",
                "idx_sticker_cache_cate",
                "idx_media_store_filter",
            ] {
                let exists: Option<String> = conn
                    .query_row(
                        "SELECT name FROM sqlite_master WHERE type = 'index' AND name = ?1",
                        [idx],
                        |r| r.get(0),
                    )
                    .optional()
                    .expect("query index");
                assert_eq!(exists.as_deref(), Some(idx), "missing index {idx}");
            }
            for tbl in ["quick_messages", "board_items_cache", "drafts", "cloud_cursors"] {
                let exists: Option<String> = conn
                    .query_row(
                        "SELECT name FROM sqlite_master WHERE type = 'table' AND name = ?1",
                        [tbl],
                        |r| r.get(0),
                    )
                    .optional()
                    .expect("query table");
                assert_eq!(exists.as_deref(), Some(tbl), "missing table {tbl}");
            }
            drop(conn);

            // Simulate future schema version > current: reopening must not downgrade it.
            db.set_kv("schema_version", "99").expect("bump version");
        }

        {
            let db = ZaloDb::open(&db_file).expect("reopen higher schema");
            assert_eq!(db.get_kv("schema_version").expect("ver").as_deref(), Some("99"));
        }

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn cleanup_chat_delete_rows_marks_targets_deleted_and_refreshes_preview() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        db.upsert_conversation(&DbConversation {
            thread_id: "u1".to_string(),
            thread_type: thread_type::USER,
            title: "Alice".to_string(),
            ..Default::default()
        })
        .expect("conv");

        let m1 = sample_msg("cli-1", "g-1", 100, "First kept");
        let m2 = sample_msg("cli-2", "g-2", 200, "Deleted by array");
        let m3 = sample_msg("cli-3", "g-3", 300, "Deleted by single obj");
        let mut del_arr = sample_msg("del-1", "dg-1", 310, "");
        del_arr.msg_type = "chat.delete".to_string();
        del_arr.content_json =
            r#"[{"clientDelMsgId":"cli-2","globalDelMsgId":"g-2"}]"#.to_string();
        let mut del_obj = sample_msg("del-2", "dg-2", 320, "");
        del_obj.msg_type = "chat.delete.everyone".to_string();
        del_obj.content_json =
            r#"{"clientDelMsgId":"","globalDelMsgId":"g-3"}"#.to_string();

        db.upsert_messages_batch(&[m1, m2, m3, del_arr, del_obj])
            .expect("insert messages");
        db.refresh_conversation_last_preview("u1", thread_type::USER)
            .expect("initial preview");

        let cleaned = db.cleanup_chat_delete_rows().expect("cleanup delete rows");
        assert_eq!(cleaned, 2);

        let visible = db
            .get_messages("u1", thread_type::USER, 20, None)
            .expect("visible");
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].msg_id, "g-1");
        assert!(
            db.get_message("u1", thread_type::USER, "g-2", "")
                .unwrap()
                .unwrap()
                .is_deleted
        );
        assert!(
            db.get_message("u1", thread_type::USER, "g-3", "")
                .unwrap()
                .unwrap()
                .is_deleted
        );
        assert!(
            db.get_message("u1", thread_type::USER, "dg-1", "")
                .unwrap()
                .is_none()
        );
        assert!(
            db.get_message("u1", thread_type::USER, "dg-2", "")
                .unwrap()
                .is_none()
        );

        let conv = db.get_conversation("u1", thread_type::USER).unwrap().unwrap();
        assert_eq!(conv.last_msg_id, "g-1");
        assert_eq!(conv.last_msg_preview, "First kept");
    }

    #[test]
    fn cursor_pagination_and_get_messages_around_handle_equal_timestamps() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        let msgs = vec![
            sample_msg("c1", "m1", 100, "one"),
            sample_msg("c2", "m2", 200, "two-a"),
            sample_msg("c3", "m3", 200, "two-b"),
            sample_msg("c4", "m4", 200, "two-c"),
            sample_msg("c5", "m5", 300, "three"),
        ];
        db.upsert_messages_batch(&msgs).expect("insert");

        let p1 = db
            .get_messages_before_cursor("u1", thread_type::USER, None, None, 2)
            .expect("page 1");
        let p1_ids: Vec<&str> = p1.iter().map(|m| m.msg_id.as_str()).collect();
        assert_eq!(p1_ids, vec!["m4", "m5"]);

        let p2 = db
            .get_messages_before_cursor("u1", thread_type::USER, Some(p1[0].ts), Some(p1[0].id), 2)
            .expect("page 2 with row_id tie-break");
        let p2_ids: Vec<&str> = p2.iter().map(|m| m.msg_id.as_str()).collect();
        assert_eq!(p2_ids, vec!["m2", "m3"]);

        let p3 = db
            .get_messages_before_cursor("u1", thread_type::USER, Some(p2[0].ts), Some(p2[0].id), 2)
            .expect("page 3");
        let p3_ids: Vec<&str> = p3.iter().map(|m| m.msg_id.as_str()).collect();
        assert_eq!(p3_ids, vec!["m1"]);

        let around = db
            .get_messages_around("u1", thread_type::USER, "c3", 1)
            .expect("around c3");
        let around_ids: Vec<&str> = around.iter().map(|m| m.msg_id.as_str()).collect();
        assert_eq!(around_ids, vec!["m2", "m3", "m4"]);

        let around_zero = db
            .get_messages_around("u1", thread_type::USER, "m3", 0)
            .expect("around zero window");
        assert_eq!(around_zero.len(), 1);
        assert_eq!(around_zero[0].msg_id, "m3");

        assert!(
            db.get_messages_around("u1", thread_type::USER, "missing", 2)
                .expect("missing target")
                .is_empty()
        );
    }

    #[test]
    fn upsert_conversation_preserves_labels_and_local_flags() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        db.upsert_conversation(&DbConversation {
            thread_id: "u1".to_string(),
            thread_type: thread_type::USER,
            title: "Alice".to_string(),
            labels_json: r#"["vip"]"#.to_string(),
            is_hidden: true,
            is_archived: true,
            auto_delete_ttl: 86_400,
            ..Default::default()
        })
        .expect("initial insert");

        // Routine metadata upsert with Default ("[]", false, 0) must NOT wipe saved labels or flags.
        db.upsert_conversation(&DbConversation {
            thread_id: "u1".to_string(),
            thread_type: thread_type::USER,
            title: "Alice Renamed".to_string(),
            last_msg_preview: "Updated".to_string(),
            ..Default::default()
        })
        .expect("routine metadata upsert");

        let conv = db.get_conversation("u1", thread_type::USER).unwrap().unwrap();
        assert_eq!(conv.title, "Alice Renamed");
        assert_eq!(conv.labels_json, r#"["vip"]"#);
        assert!(conv.is_hidden);
        assert!(conv.is_archived);
        assert_eq!(conv.auto_delete_ttl, 86_400);

        assert!(db.set_conversation_hidden("u1", thread_type::USER, false).unwrap());
        assert!(db.set_conversation_archived("u1", thread_type::USER, false).unwrap());
        assert!(db.set_conversation_auto_delete("u1", thread_type::USER, 3600).unwrap());
        db.set_conversation_labels("u1", thread_type::USER, "").unwrap();

        let conv2 = db.get_conversation("u1", thread_type::USER).unwrap().unwrap();
        assert!(!conv2.is_hidden);
        assert!(!conv2.is_archived);
        assert_eq!(conv2.auto_delete_ttl, 3600);
        assert_eq!(conv2.labels_json, "[]");
    }

    #[test]
    fn vietnamese_search_is_case_insensitive_and_ignores_json_keys() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let m1 = sample_msg("c1", "m1", 100, "Mua ĐIỆN THOẠI ở Hồ Chí Minh");
        let mut m2 = sample_msg("c2", "m2", 200, "[Hình ảnh]");
        m2.msg_type = "chat.photo".to_string();
        m2.content_json = r#"{"title":"Báo cáo ĐẶC BIỆT","description":"Đọc kỹ","href":"https://cdn.example/anh.jpg","thumb":"https://cdn.example/t.jpg"}"#.to_string();

        let mut m3 = sample_msg("c3", "m3", 300, "[Liên kết]");
        m3.msg_type = "chat.recommended".to_string();
        m3.content_json = r#"{"href":"https://example.com/a","thumb":"https://example.com/b"}"#.to_string();

        db.upsert_messages_batch(&[m1, m2, m3]).expect("insert");

        let vn_thread = db
            .search_messages_in_thread("u1", thread_type::USER, "điện thoại", 10)
            .expect("vn thread search");
        assert_eq!(vn_thread.len(), 1);
        assert_eq!(vn_thread[0].msg_id, "m1");

        let vn_upper = db
            .search_all_messages("HỒ CHÍ MINH", 10)
            .expect("vn upper search");
        assert_eq!(vn_upper.len(), 1);
        assert_eq!(vn_upper[0].msg_id, "m1");

        let vn_json_title = db
            .search_messages_in_thread("u1", thread_type::USER, "đặc biệt", 10)
            .expect("vn json title");
        assert_eq!(vn_json_title.len(), 1);
        assert_eq!(vn_json_title[0].msg_id, "m2");

        // Must never match raw JSON key names "href" or "thumb".
        assert!(
            db.search_all_messages("href", 10)
                .expect("ignore json key href")
                .is_empty()
        );
        assert!(
            db.search_all_messages("thumb", 10)
                .expect("ignore json key thumb")
                .is_empty()
        );
    }

    #[test]
    fn empty_cli_msg_id_no_collision_and_seen_uids_and_mark_deleted_by_ids() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        db.upsert_conversation(&DbConversation {
            thread_id: "u1".to_string(),
            thread_type: thread_type::USER,
            title: "Alice".to_string(),
            ..Default::default()
        })
        .expect("conv");

        let mut a = sample_msg("", "g-101", 100, "Msg A");
        a.sender_name = String::new();
        a.uid_from = String::new();
        let b = sample_msg("", "g-102", 200, "Msg B");
        db.upsert_messages_batch(&[a, b]).expect("batch empty cli");

        let all = db.get_messages("u1", thread_type::USER, 10, None).expect("get all");
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].cli_msg_id, "msg_g-101");
        assert_eq!(all[1].cli_msg_id, "msg_g-102");

        // Upserting again with empty cli_msg_id and non-empty sender_name/uid_from updates cleanly.
        let mut a_update = sample_msg("", "g-101", 100, "Msg A");
        a_update.sender_name = "Alice".to_string();
        a_update.uid_from = "u1".to_string();
        a_update.extra_json = r#"{"urgency":1}"#.to_string();
        db.upsert_message(&a_update).expect("update a");

        db.merge_message_seen_uids(
            "u1",
            thread_type::USER,
            "g-101",
            "",
            &["u2".to_string(), "u3".to_string()],
        )
        .expect("merge seen 1");
        db.merge_message_seen_uids(
            "u1",
            thread_type::USER,
            "",
            "msg_g-101",
            &["u3".to_string(), "u4".to_string()],
        )
        .expect("merge seen 2");

        let got_a = db.get_message("u1", thread_type::USER, "g-101", "").unwrap().unwrap();
        assert_eq!(got_a.sender_name, "Alice");
        assert_eq!(got_a.uid_from, "u1");
        let extra: serde_json::Value = serde_json::from_str(&got_a.extra_json).unwrap();
        assert_eq!(extra["urgency"], 1);
        assert_eq!(extra["seenUids"], serde_json::json!(["u2", "u3", "u4"]));

        // Refresh preview -> points to g-102, then mark_deleted_by_ids refreshes back to g-101 automatically.
        db.refresh_conversation_last_preview("u1", thread_type::USER).unwrap();
        assert!(
            db.mark_deleted_by_ids("u1", thread_type::USER, "g-102", "")
                .expect("mark deleted by global id")
        );
        let conv = db.get_conversation("u1", thread_type::USER).unwrap().unwrap();
        assert_eq!(conv.last_msg_id, "g-101");
        assert_eq!(conv.last_msg_preview, "Msg A");
    }

    #[test]
    fn sync_friend_flags_unreads_aliases_blocked_quick_messages_and_board_items() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        db.upsert_users(&[
            sample_user("u1", "An", true),
            sample_user("u2", "Binh", true),
            sample_user("u3", "Cuong", false),
        ])
        .expect("upsert users");

        let removed = db
            .sync_friend_flags(&["u1".to_string(), "u3".to_string()])
            .expect("sync friend flags");
        assert_eq!(removed, 1);
        assert!(db.get_user("u1").unwrap().unwrap().is_friend);
        assert!(!db.get_user("u2").unwrap().unwrap().is_friend);
        assert!(db.get_user("u3").unwrap().unwrap().is_friend);

        assert!(db.set_user_alias("u1", "Anh An").unwrap());
        db.bulk_sync_aliases(&[("u2".to_string(), "Ban Binh".to_string())])
            .unwrap();
        assert_eq!(db.get_user("u1").unwrap().unwrap().alias, "");
        assert_eq!(db.get_user("u2").unwrap().unwrap().alias, "Ban Binh");

        assert!(db.set_user_blocked("u2", true).unwrap());
        // Partial upsert_users must not clear existing alias or blocked flag.
        db.upsert_users(&[sample_user("u2", "Binh Updated", true)]).unwrap();
        let blocked = db.list_blocked_users().unwrap();
        assert_eq!(blocked.len(), 1);
        assert_eq!(blocked[0].uid, "u2");
        assert_eq!(blocked[0].alias, "Ban Binh");
        assert!(db.set_user_blocked("u2", false).unwrap());
        assert!(db.list_blocked_users().unwrap().is_empty());

        db.upsert_conversation(&DbConversation {
            thread_id: "u1".to_string(),
            thread_type: thread_type::USER,
            title: "An".to_string(),
            last_msg_id: "500".to_string(),
            unread_count: 3,
            ..Default::default()
        })
        .unwrap();
        db.upsert_conversation(&DbConversation {
            thread_id: "u2".to_string(),
            thread_type: thread_type::USER,
            title: "Binh".to_string(),
            last_msg_id: "600".to_string(),
            unread_count: 4,
            ..Default::default()
        })
        .unwrap();
        assert_eq!(db.count_total_unread().unwrap(), 7);

        db.clear_unread_if_last_msg(&[
            ("u1".to_string(), thread_type::USER, "500".to_string()),
            ("u2".to_string(), thread_type::USER, "550".to_string()),
        ])
        .unwrap();
        assert_eq!(db.get_conversation("u1", 0).unwrap().unwrap().unread_count, 0);
        assert_eq!(db.get_conversation("u2", 0).unwrap().unwrap().unread_count, 4);
        assert_eq!(db.count_total_unread().unwrap(), 4);

        // Quick messages
        let q1 = DbQuickMessage {
            id: 1,
            keyword: "hi".to_string(),
            message: "Xin chào!".to_string(),
            msg_type: 0,
            updated_at: 100,
            media_json: String::new(),
        };
        let q2 = DbQuickMessage {
            id: 2,
            keyword: "bye".to_string(),
            message: "Tạm biệt!".to_string(),
            msg_type: 0,
            updated_at: 200,
            media_json: r#"{"thumb":"https://example.com/q2.png"}"#.to_string(),
        };
        db.replace_quick_messages(std::slice::from_ref(&q1)).unwrap();
        db.upsert_quick_message(&q2).unwrap();
        let qs = db.list_quick_messages().unwrap();
        assert_eq!(qs, vec![q2, q1]);
        assert_eq!(db.delete_quick_messages(&[1]).unwrap(), 1);
        assert_eq!(db.list_quick_messages().unwrap().len(), 1);

        // Board items
        let b1 = DbBoardItem {
            id: "b1".to_string(),
            thread_id: "g1".to_string(),
            thread_type: thread_type::GROUP,
            board_type: 4,
            creator_id: "u1".to_string(),
            title: "Meeting".to_string(),
            params_json: r#"{"title":"Daily"}"#.to_string(),
            start_time: 5000,
            duration: 60,
            repeat_mode: 0,
            is_pinned: true,
            updated_at: 2000,
        };
        db.replace_board_items("g1", thread_type::GROUP, std::slice::from_ref(&b1))
            .unwrap();
        assert_eq!(db.list_board_items("g1", thread_type::GROUP).unwrap(), vec![b1]);
        assert!(db.delete_board_item("g1", thread_type::GROUP, "b1").unwrap());
        assert!(db.list_board_items("g1", thread_type::GROUP).unwrap().is_empty());

        // Group settings & invite link
        db.upsert_groups(&[DbGroup {
            group_id: "g1".to_string(),
            name: "Group 1".to_string(),
            avatar: String::new(),
            group_type: 1,
            created_time: 12345,
            ..Default::default()
        }])
        .unwrap();
        assert!(db.update_group_settings_json("g1", r#"{"lockSendMsg":1}"#).unwrap());
        assert!(db.update_group_invite_link("g1", "https://zalo.me/g/abc").unwrap());
        let g = db.get_group("g1").unwrap().unwrap();
        assert_eq!(g.setting_json, r#"{"lockSendMsg":1}"#);
        assert_eq!(g.invite_link, "https://zalo.me/g/abc");
        assert_eq!(g.group_type, 1);
        assert_eq!(g.created_time, 12345);
    }

    #[test]
    fn thread_media_filtering_and_preview_summarizer_handle_rich_types() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let mut voice = sample_msg("v1", "mv1", 100, "[Tin nhắn thoại]");
        voice.msg_type = "chat.voice".to_string();
        voice.content_json = r#"{"href":"https://cdn.example/v.aac"}"#.to_string();

        let mut ecard = sample_msg("e1", "me1", 200, "[Danh thiếp]");
        ecard.msg_type = "chat.ecard".to_string();
        ecard.content_json = r#"{"thumb":"https://cdn.example/a.jpg","params":"{\"dName\":\"Minh Anh\"}"}"#.to_string();

        let mut rec_user = sample_msg("r1", "mr1", 300, "");
        rec_user.msg_type = "chat.recommended".to_string();
        rec_user.content_json = r#"{"action":"recommender.user","title":"Lan","href":"https://zalo.me/u/1"}"#.to_string();

        let mut rec_link = sample_msg("r2", "mr2", 400, "");
        rec_link.msg_type = "chat.recommended".to_string();
        rec_link.content_json = r#"{"title":"Rust Book","href":"https://doc.rust-lang.org"}"#.to_string();

        let mut photo = sample_msg("p1", "mp1", 500, "[Hình ảnh]");
        photo.msg_type = "chat.photo".to_string();

        let mut file = sample_msg("f1", "mf1", 600, "[Tệp] a.pdf");
        file.msg_type = "share.file".to_string();

        db.upsert_messages_batch(&[voice, ecard.clone(), rec_user.clone(), rec_link, photo, file])
            .unwrap();

        let all_media = db.get_thread_media_messages("u1", thread_type::USER, 20).unwrap();
        let all_ids: Vec<&str> = all_media.iter().map(|m| m.msg_id.as_str()).collect();
        assert_eq!(all_ids, vec!["mf1", "mp1", "mr2"]);

        let links_only = db
            .get_thread_media_messages_filtered("u1", thread_type::USER, Some("link"), 10, 0)
            .unwrap();
        assert_eq!(links_only.len(), 1);
        assert_eq!(links_only[0].msg_id, "mr2");

        assert_eq!(summarize_message_preview(&ecard), "[Thiệp] Minh Anh");
        assert_eq!(summarize_message_preview(&rec_user), "[Danh thiếp] Lan");

        let doodle = DbMessage {
            msg_type: "chat.doodle".to_string(),
            ..Default::default()
        };
        assert_eq!(summarize_message_preview(&doodle), "[Hình vẽ]");

        let event = DbMessage {
            msg_type: "group.event".to_string(),
            content_json: r#"{"title":"Alice đã tham gia nhóm"}"#.to_string(),
            ..Default::default()
        };
        assert_eq!(summarize_message_preview(&event), "Alice đã tham gia nhóm");

        let loc = DbMessage {
            msg_type: "chat.location.new".to_string(),
            content_json: r#"{"params":"{\"locationName\":\"Quận 1\"}"}"#.to_string(),
            ..Default::default()
        };
        assert_eq!(summarize_message_preview(&loc), "[Vị trí] Quận 1");

        let poll = DbMessage {
            msg_type: "group.poll".to_string(),
            content_json: r#"{"params":"{\"question\":\"Ăn gì?\"}"}"#.to_string(),
            ..Default::default()
        };
        assert_eq!(summarize_message_preview(&poll), "[Bình chọn] Ăn gì?");
    }

    #[test]
    fn schema_v3_migrates_to_v4_idempotently_and_never_downgrades_higher_versions() {
        let dir = std::env::temp_dir().join(format!(
            "zalorust_v3_to_v4_migration_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db_file = dir.join("zalo.db");
        std::fs::create_dir_all(&dir).expect("create temp dir");

        {
            let conn = Connection::open(&db_file).expect("seed v3 db");
            conn.execute_batch(
                "
                CREATE TABLE users (
                    uid TEXT PRIMARY KEY,
                    display_name TEXT NOT NULL,
                    zalo_name TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    phone TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL DEFAULT '',
                    gender INTEGER NOT NULL DEFAULT 0,
                    dob INTEGER NOT NULL DEFAULT 0,
                    is_friend INTEGER NOT NULL DEFAULT 0,
                    last_action_time INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL,
                    alias TEXT NOT NULL DEFAULT '',
                    is_blocked INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE groups (
                    group_id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    description TEXT NOT NULL DEFAULT '',
                    creator_id TEXT NOT NULL DEFAULT '',
                    total_member INTEGER NOT NULL DEFAULT 0,
                    admin_ids_json TEXT NOT NULL DEFAULT '[]',
                    member_ids_json TEXT NOT NULL DEFAULT '[]',
                    members_json TEXT NOT NULL DEFAULT '[]',
                    version TEXT NOT NULL DEFAULT '',
                    updated_at INTEGER NOT NULL,
                    setting_json TEXT NOT NULL DEFAULT '',
                    pending_approve_json TEXT NOT NULL DEFAULT '',
                    invite_link TEXT NOT NULL DEFAULT '',
                    group_type INTEGER NOT NULL DEFAULT 0,
                    created_time INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE conversations (
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    title TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    last_msg_id TEXT NOT NULL DEFAULT '',
                    last_msg_preview TEXT NOT NULL DEFAULT '',
                    last_msg_sender TEXT NOT NULL DEFAULT '',
                    last_msg_ts INTEGER NOT NULL DEFAULT 0,
                    unread_count INTEGER NOT NULL DEFAULT 0,
                    is_pinned INTEGER NOT NULL DEFAULT 0,
                    is_muted INTEGER NOT NULL DEFAULT 0,
                    is_cloud INTEGER NOT NULL DEFAULT 0,
                    labels_json TEXT NOT NULL DEFAULT '[]',
                    updated_at INTEGER NOT NULL,
                    is_hidden INTEGER NOT NULL DEFAULT 0,
                    is_archived INTEGER NOT NULL DEFAULT 0,
                    auto_delete_ttl INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY (thread_id, thread_type)
                );
                CREATE TABLE messages (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    msg_id TEXT NOT NULL,
                    cli_msg_id TEXT NOT NULL,
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    uid_from TEXT NOT NULL,
                    sender_name TEXT NOT NULL,
                    msg_type TEXT NOT NULL,
                    content_text TEXT NOT NULL,
                    content_json TEXT NOT NULL,
                    quote_json TEXT,
                    reactions_json TEXT NOT NULL DEFAULT '[]',
                    ts INTEGER NOT NULL,
                    is_self INTEGER NOT NULL DEFAULT 0,
                    is_recalled INTEGER NOT NULL DEFAULT 0,
                    is_deleted INTEGER NOT NULL DEFAULT 0,
                    delivery_state INTEGER NOT NULL DEFAULT 1,
                    raw_cmd INTEGER NOT NULL DEFAULT 0,
                    raw_st INTEGER NOT NULL DEFAULT 0,
                    raw_at INTEGER NOT NULL DEFAULT 0,
                    extra_json TEXT NOT NULL DEFAULT '',
                    UNIQUE(thread_id, thread_type, cli_msg_id)
                );
                CREATE TABLE kv_meta (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );
                CREATE TABLE sticker_cache (
                    sticker_id INTEGER PRIMARY KEY,
                    cate_id INTEGER NOT NULL,
                    url TEXT NOT NULL,
                    sprite_url TEXT NOT NULL,
                    webp_url TEXT NOT NULL,
                    total_frames INTEGER NOT NULL,
                    duration INTEGER NOT NULL,
                    width INTEGER NOT NULL,
                    height INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL,
                    sticker_type INTEGER NOT NULL DEFAULT 1
                );
                CREATE TABLE media_store_cache (
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    item_id TEXT NOT NULL,
                    media_type TEXT NOT NULL,
                    sub_type INTEGER NOT NULL,
                    url TEXT NOT NULL,
                    thumb_url TEXT NOT NULL,
                    title TEXT NOT NULL,
                    file_size INTEGER NOT NULL,
                    duration INTEGER NOT NULL,
                    width INTEGER NOT NULL,
                    height INTEGER NOT NULL,
                    ts INTEGER NOT NULL,
                    PRIMARY KEY(thread_id, thread_type, item_id)
                );
                CREATE TABLE quick_messages (
                    id INTEGER PRIMARY KEY,
                    keyword TEXT NOT NULL,
                    message TEXT NOT NULL,
                    msg_type INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE board_items_cache (
                    id TEXT NOT NULL,
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    board_type INTEGER NOT NULL DEFAULT 0,
                    creator_id TEXT NOT NULL DEFAULT '',
                    title TEXT NOT NULL DEFAULT '',
                    params_json TEXT NOT NULL DEFAULT '{}',
                    start_time INTEGER NOT NULL DEFAULT 0,
                    duration INTEGER NOT NULL DEFAULT -1,
                    repeat_mode INTEGER NOT NULL DEFAULT 0,
                    is_pinned INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY (thread_id, thread_type, id)
                );
                INSERT INTO kv_meta (key, value) VALUES ('schema_version', '3');
                INSERT INTO conversations (thread_id, thread_type, title, avatar, updated_at)
                    VALUES ('u1', 0, 'Alice', '', 1000);
                INSERT INTO messages (msg_id, cli_msg_id, thread_id, thread_type, uid_from, sender_name, msg_type, content_text, content_json, ts)
                    VALUES ('m1', 'c1', 'u1', 0, 'u1', 'Alice', 'webchat', 'v3 row', '{\"msg\":\"v3 row\"}', 500);
                INSERT INTO quick_messages (id, keyword, message, msg_type, updated_at)
                    VALUES (7, 'greet', 'Xin chào', 0, 1000);
                ",
            )
            .expect("seed v3 db");
        }

        {
            let db = ZaloDb::open(&db_file).expect("migrate v3 to v5");
            assert_eq!(db.get_kv("schema_version").expect("ver").as_deref(), Some(CURRENT_SCHEMA_VERSION));

            let conv = db.get_conversation("u1", thread_type::USER).unwrap().unwrap();
            assert_eq!(conv.unread_mentions, 0);

            let msgs = db.get_messages("u1", thread_type::USER, 10, None).unwrap();
            assert_eq!(msgs.len(), 1);
            assert_eq!(msgs[0].ttl, 0);
            assert!(!msgs[0].is_starred);

            let qms = db.list_quick_messages().unwrap();
            assert_eq!(qms.len(), 1);
            assert_eq!(qms[0].media_json, "");

            db.upsert_draft("u1", thread_type::USER, "draft v4", 2000).unwrap();
            assert_eq!(db.load_all_drafts().unwrap().len(), 1);
        }

        {
            let db = ZaloDb::open(&db_file).expect("reopen migrated db idempotently");
            assert_eq!(db.get_kv("schema_version").expect("ver").as_deref(), Some(CURRENT_SCHEMA_VERSION));
            db.set_kv("schema_version", "99").expect("bump version");
        }

        {
            let db = ZaloDb::open(&db_file).expect("reopen v99 without downgrading");
            assert_eq!(db.get_kv("schema_version").expect("ver").as_deref(), Some("99"));
        }

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn fold_vietnamese_and_search_filtered_excludes_hidden_before_limit() {
        assert_eq!(fold_vietnamese("Nguyễn Văn Ánh"), "nguyen van anh");
        assert_eq!(fold_vietnamese("ĐẶNG THÙY TRÂM"), "dang thuy tram");
        assert_eq!(fold_vietnamese("Ước mơ ở Hồ Chí Minh"), "uoc mo o ho chi minh");
        assert_eq!(
            fold_vietnamese("Nguye\u{0302}\u{0303}n Đa\u{0323}i"),
            "nguyen dai"
        );

        let db = ZaloDb::open_in_memory().expect("open memory db");
        db.upsert_conversation(&DbConversation {
            thread_id: "visible_1".to_string(),
            thread_type: thread_type::USER,
            title: "Visible 1".to_string(),
            is_hidden: false,
            ..Default::default()
        })
        .unwrap();
        db.upsert_conversation(&DbConversation {
            thread_id: "hidden_1".to_string(),
            thread_type: thread_type::USER,
            title: "Hidden 1".to_string(),
            is_hidden: true,
            ..Default::default()
        })
        .unwrap();

        let mut v1 = sample_msg("v-1", "mv-1", 100, "Hồ sơ của Nguyễn Minh");
        v1.thread_id = "visible_1".to_string();

        let mut v2 = sample_msg("v-2", "mv-2", 200, "[Tệp]");
        v2.thread_id = "visible_1".to_string();
        v2.msg_type = "share.file".to_string();
        v2.content_json = r#"{"fileName":"Báo_cáo_Nguyễn_2026.pdf"}"#.to_string();

        let mut h1 = sample_msg("h-1", "mh-1", 300, "Tin ẩn Nguyễn 1");
        h1.thread_id = "hidden_1".to_string();
        let mut h2 = sample_msg("h-2", "mh-2", 400, "Tin ẩn Nguyễn 2");
        h2.thread_id = "hidden_1".to_string();

        db.upsert_messages_batch(&[v1, v2, h1, h2]).unwrap();

        let thread_hits = db
            .search_messages_in_thread("visible_1", thread_type::USER, "nguyen", 10)
            .unwrap();
        assert_eq!(thread_hits.len(), 2);

        let all_including_hidden = db.search_all_messages_filtered("nguyen", 2, false).unwrap();
        let hidden_ids: Vec<&str> = all_including_hidden.iter().map(|m| m.msg_id.as_str()).collect();
        assert_eq!(hidden_ids, vec!["mh-2", "mh-1"]);

        // With exclude_hidden=true, hidden messages must be excluded BEFORE applying limit=2.
        let visible_only = db.search_all_messages_filtered("nguyen", 2, true).unwrap();
        let visible_ids: Vec<&str> = visible_only.iter().map(|m| m.msg_id.as_str()).collect();
        assert_eq!(visible_ids, vec!["mv-2", "mv-1"]);
    }

    #[test]
    fn sync_ttls_blocked_archived_and_apply_unread_marks_integrity() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        db.upsert_users(&[
            sample_user("u1", "Alice", true),
            sample_user("u2", "Bob", true),
        ])
        .unwrap();
        assert!(db.set_user_blocked("u1", true).unwrap());

        // u1 removed from blocked, u2 kept/blocked, u3 uncached stranger inserted and blocked.
        db.sync_blocked_users(&["u2".to_string(), "u3".to_string()])
            .unwrap();
        assert!(!db.get_user("u1").unwrap().unwrap().is_blocked);
        assert!(db.get_user("u2").unwrap().unwrap().is_blocked);
        assert!(db.get_user("u3").unwrap().unwrap().is_blocked);

        db.upsert_conversation(&DbConversation {
            thread_id: "u1".to_string(),
            thread_type: thread_type::USER,
            title: "Alice".to_string(),
            unread_count: 5,
            is_archived: true,
            auto_delete_ttl: 86_400,
            unread_mentions: 2,
            ..Default::default()
        })
        .unwrap();
        db.upsert_conversation(&DbConversation {
            thread_id: "u2".to_string(),
            thread_type: thread_type::USER,
            title: "Bob".to_string(),
            unread_count: 3,
            ..Default::default()
        })
        .unwrap();
        db.ensure_conversation_exists("u1", thread_type::USER, "Clobber Attempt", "bad")
            .unwrap();
        db.ensure_conversation_exists("g_new", thread_type::GROUP, "New Group", "g.png")
            .unwrap();
        assert_eq!(db.get_conversation("u1", thread_type::USER).unwrap().unwrap().title, "Alice");
        assert_eq!(db.get_conversation("g_new", thread_type::GROUP).unwrap().unwrap().title, "New Group");

        // Uncached stranger without any messages must not invent a ghost conversation.
        db.ensure_missing_user_conversation("u_stranger", thread_type::USER)
            .unwrap();
        assert!(
            db.get_conversation("u_stranger", thread_type::USER)
                .unwrap()
                .is_none()
        );

        // Stranger with an existing message in `messages` is allowed to materialize a conversation.
        let mut stranger_msg = sample_msg("s-1", "ms-1", 123, "Xin chào");
        stranger_msg.thread_id = "u_stranger".to_string();
        stranger_msg.uid_from = "u_stranger".to_string();
        stranger_msg.sender_name = "Khách lạ".to_string();
        db.upsert_message(&stranger_msg).unwrap();
        db.ensure_missing_user_conversation("u_stranger", thread_type::USER)
            .unwrap();
        let stranger_conv = db
            .get_conversation("u_stranger", thread_type::USER)
            .unwrap()
            .expect("stranger conversation created once messages exist");
        assert_eq!(stranger_conv.title, "Khách lạ");
        assert_eq!(stranger_conv.avatar, "");

        // sync_auto_delete_ttls sets active and clears omitted.
        db.sync_auto_delete_ttls(&[("u2".to_string(), thread_type::USER, 3600)])
            .unwrap();
        assert_eq!(
            db.get_conversation("u1", thread_type::USER).unwrap().unwrap().auto_delete_ttl,
            0
        );
        assert_eq!(
            db.get_conversation("u2", thread_type::USER).unwrap().unwrap().auto_delete_ttl,
            3600
        );

        // sync_archived_conversations sets active and clears omitted.
        db.sync_archived_conversations(&[("g_new".to_string(), thread_type::GROUP)])
            .unwrap();
        assert!(!db.get_conversation("u1", thread_type::USER).unwrap().unwrap().is_archived);
        assert!(db.get_conversation("g_new", thread_type::GROUP).unwrap().unwrap().is_archived);

        // apply_unread_marks preserves unread_count > 1, sets 0 -> 1, and leaves u2 untouched.
        db.apply_unread_marks(&[
            ("u1".to_string(), thread_type::USER),
            ("g_new".to_string(), thread_type::GROUP),
        ])
        .unwrap();
        assert_eq!(db.get_conversation("u1", thread_type::USER).unwrap().unwrap().unread_count, 5);
        assert_eq!(db.get_conversation("u2", thread_type::USER).unwrap().unwrap().unread_count, 3);
        assert_eq!(db.get_conversation("g_new", thread_type::GROUP).unwrap().unwrap().unread_count, 1);

        // Mentions & unread flags.
        db.increment_unread_mentions("u1", thread_type::USER).unwrap();
        assert_eq!(db.get_conversation("u1", thread_type::USER).unwrap().unwrap().unread_mentions, 3);
        db.clear_unread_mentions("u1", thread_type::USER).unwrap();
        assert_eq!(db.get_conversation("u1", thread_type::USER).unwrap().unwrap().unread_mentions, 0);

        db.increment_unread_mentions("u1", thread_type::USER).unwrap();
        db.clear_unread("u1", thread_type::USER).unwrap();
        let u1_cleared = db.get_conversation("u1", thread_type::USER).unwrap().unwrap();
        assert_eq!(u1_cleared.unread_count, 0);
        assert_eq!(u1_cleared.unread_mentions, 0);

        assert!(db.mark_conversation_unread_flag("u2", thread_type::USER, true).unwrap());
        assert_eq!(db.get_conversation("u2", thread_type::USER).unwrap().unwrap().unread_count, 3);
        assert!(db.mark_conversation_unread_flag("u2", thread_type::USER, false).unwrap());
        assert_eq!(db.get_conversation("u2", thread_type::USER).unwrap().unwrap().unread_count, 0);
    }

    #[test]
    fn set_user_alias_uncached_drafts_crud_quick_message_media_and_sticker_list() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        // Alias on an uncached stranger UID persists and survives subsequent profile upsert.
        assert!(db.set_user_alias("stranger_99", "Khách VIP").unwrap());
        let created = db.get_user("stranger_99").unwrap().expect("stranger inserted");
        assert_eq!(created.alias, "Khách VIP");

        db.upsert_users(&[sample_user("stranger_99", "Tran Van C", false)])
            .unwrap();
        let merged = db.get_user("stranger_99").unwrap().unwrap();
        assert_eq!(merged.display_name, "Tran Van C");
        assert_eq!(merged.alias, "Khách VIP");

        // Drafts CRUD
        db.upsert_draft("u1", thread_type::USER, "Đang gõ...", 100).unwrap();
        db.upsert_draft("g1", thread_type::GROUP, "Nháp nhóm", 200).unwrap();
        db.upsert_draft("u1", thread_type::USER, "Đã sửa nháp", 300).unwrap();
        assert_eq!(
            db.load_all_drafts().unwrap(),
            vec![
                ("u1".to_string(), thread_type::USER, "Đã sửa nháp".to_string()),
                ("g1".to_string(), thread_type::GROUP, "Nháp nhóm".to_string()),
            ]
        );
        db.delete_draft("u1", thread_type::USER).unwrap();
        assert_eq!(
            db.load_all_drafts().unwrap(),
            vec![("g1".to_string(), thread_type::GROUP, "Nháp nhóm".to_string())]
        );

        // Quick message media_json & sticker cache list
        let q = DbQuickMessage {
            id: 10,
            keyword: "img".to_string(),
            message: "Ảnh sản phẩm".to_string(),
            msg_type: 1,
            updated_at: 500,
            media_json: r#"{"url":"https://cdn.example/p.jpg"}"#.to_string(),
        };
        db.upsert_quick_message(&q).unwrap();
        assert_eq!(db.list_quick_messages().unwrap(), vec![q]);

        let s = DbStickerCache {
            sticker_id: 77,
            cate_id: 5,
            url: "https://cdn.example/77.png".to_string(),
            updated_at: 999,
            ..Default::default()
        };
        db.upsert_sticker_cache(std::slice::from_ref(&s)).unwrap();
        assert_eq!(db.list_sticker_cache().unwrap(), vec![s]);
    }

    #[test]
    fn message_upsert_preserves_ttl_styles_and_replace_user_reaction_prevents_duplicates() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let mut local = sample_msg("cli-style-1", "", 100, "Formatted text");
        local.ttl = 3600;
        local.extra_json = r##"{"styles":[{"start":0,"len":9,"st":"b"}],"textProperties":{"color":"#112233"}}"##.to_string();
        db.upsert_message(&local).unwrap();

        // WS echo arrives with msg_id, ttl=0, and extra_json lacking styles/textProperties.
        let mut ws_echo = sample_msg("cli-style-1", "msg-style-1", 101, "Formatted text");
        ws_echo.ttl = 0;
        ws_echo.extra_json = r#"{"urgency":1,"styles":[]}"#.to_string();
        db.upsert_message(&ws_echo).unwrap();

        let stored = db
            .get_message("u1", thread_type::USER, "msg-style-1", "")
            .unwrap()
            .unwrap();
        assert_eq!(stored.ttl, 3600);
        let extra: serde_json::Value = serde_json::from_str(&stored.extra_json).unwrap();
        assert_eq!(extra["urgency"], 1);
        assert_eq!(extra["styles"][0]["st"], "b");
        assert_eq!(extra["textProperties"]["color"], "#112233");

        // Switch reaction from heart -> haha -> none for u1, keeping u2 intact without duplicates.
        db.replace_user_reaction("u1", thread_type::USER, "msg-style-1", "", "u1", Some("/-heart"))
            .unwrap();
        db.replace_user_reaction("u1", thread_type::USER, "msg-style-1", "", "u2", Some("/-strong"))
            .unwrap();
        db.replace_user_reaction("u1", thread_type::USER, "", "cli-style-1", "u1", Some("/-haha"))
            .unwrap();

        let after_switch = db
            .get_message("u1", thread_type::USER, "msg-style-1", "")
            .unwrap()
            .unwrap();
        assert_eq!(after_switch.reactions.len(), 2);
        let u1_reactions: Vec<&DbReaction> = after_switch
            .reactions
            .iter()
            .filter(|r| r.uid == "u1")
            .collect();
        assert_eq!(u1_reactions.len(), 1);
        assert_eq!(u1_reactions[0].icon, "/-haha");

        db.replace_user_reaction("u1", thread_type::USER, "msg-style-1", "", "u1", None)
            .unwrap();
        let after_remove = db
            .get_message("u1", thread_type::USER, "msg-style-1", "")
            .unwrap()
            .unwrap();
        assert_eq!(after_remove.reactions.len(), 1);
        assert_eq!(after_remove.reactions[0].uid, "u2");
    }

    #[test]
    fn schema_v4_migrates_to_v5_and_never_downgrades_higher_versions() {
        let dir = std::env::temp_dir().join(format!(
            "zalorust_v4_to_v5_migration_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db_file = dir.join("zalo.db");
        std::fs::create_dir_all(&dir).expect("create temp dir");

        {
            let conn = Connection::open(&db_file).expect("seed v4 db");
            conn.execute_batch(
                "
                CREATE TABLE users (
                    uid TEXT PRIMARY KEY,
                    display_name TEXT NOT NULL,
                    zalo_name TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    phone TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL DEFAULT '',
                    gender INTEGER NOT NULL DEFAULT 0,
                    dob INTEGER NOT NULL DEFAULT 0,
                    is_friend INTEGER NOT NULL DEFAULT 0,
                    last_action_time INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL,
                    alias TEXT NOT NULL DEFAULT '',
                    is_blocked INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE groups (
                    group_id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    description TEXT NOT NULL DEFAULT '',
                    creator_id TEXT NOT NULL DEFAULT '',
                    total_member INTEGER NOT NULL DEFAULT 0,
                    admin_ids_json TEXT NOT NULL DEFAULT '[]',
                    member_ids_json TEXT NOT NULL DEFAULT '[]',
                    members_json TEXT NOT NULL DEFAULT '[]',
                    version TEXT NOT NULL DEFAULT '',
                    updated_at INTEGER NOT NULL,
                    setting_json TEXT NOT NULL DEFAULT '',
                    pending_approve_json TEXT NOT NULL DEFAULT '',
                    invite_link TEXT NOT NULL DEFAULT '',
                    group_type INTEGER NOT NULL DEFAULT 0,
                    created_time INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE conversations (
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    title TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    last_msg_id TEXT NOT NULL DEFAULT '',
                    last_msg_preview TEXT NOT NULL DEFAULT '',
                    last_msg_sender TEXT NOT NULL DEFAULT '',
                    last_msg_ts INTEGER NOT NULL DEFAULT 0,
                    unread_count INTEGER NOT NULL DEFAULT 0,
                    is_pinned INTEGER NOT NULL DEFAULT 0,
                    is_muted INTEGER NOT NULL DEFAULT 0,
                    is_cloud INTEGER NOT NULL DEFAULT 0,
                    labels_json TEXT NOT NULL DEFAULT '[]',
                    updated_at INTEGER NOT NULL,
                    is_hidden INTEGER NOT NULL DEFAULT 0,
                    is_archived INTEGER NOT NULL DEFAULT 0,
                    auto_delete_ttl INTEGER NOT NULL DEFAULT 0,
                    unread_mentions INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY (thread_id, thread_type)
                );
                CREATE TABLE messages (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    msg_id TEXT NOT NULL,
                    cli_msg_id TEXT NOT NULL,
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    uid_from TEXT NOT NULL,
                    sender_name TEXT NOT NULL,
                    msg_type TEXT NOT NULL,
                    content_text TEXT NOT NULL,
                    content_json TEXT NOT NULL,
                    quote_json TEXT,
                    reactions_json TEXT NOT NULL DEFAULT '[]',
                    ts INTEGER NOT NULL,
                    is_self INTEGER NOT NULL DEFAULT 0,
                    is_recalled INTEGER NOT NULL DEFAULT 0,
                    is_deleted INTEGER NOT NULL DEFAULT 0,
                    delivery_state INTEGER NOT NULL DEFAULT 1,
                    raw_cmd INTEGER NOT NULL DEFAULT 0,
                    raw_st INTEGER NOT NULL DEFAULT 0,
                    raw_at INTEGER NOT NULL DEFAULT 0,
                    extra_json TEXT NOT NULL DEFAULT '',
                    ttl INTEGER NOT NULL DEFAULT 0,
                    UNIQUE(thread_id, thread_type, cli_msg_id)
                );
                CREATE TABLE kv_meta (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );
                CREATE TABLE sticker_cache (
                    sticker_id INTEGER PRIMARY KEY,
                    cate_id INTEGER NOT NULL,
                    url TEXT NOT NULL,
                    sprite_url TEXT NOT NULL,
                    webp_url TEXT NOT NULL,
                    total_frames INTEGER NOT NULL,
                    duration INTEGER NOT NULL,
                    width INTEGER NOT NULL,
                    height INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL,
                    sticker_type INTEGER NOT NULL DEFAULT 1
                );
                CREATE TABLE media_store_cache (
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    item_id TEXT NOT NULL,
                    media_type TEXT NOT NULL,
                    sub_type INTEGER NOT NULL,
                    url TEXT NOT NULL,
                    thumb_url TEXT NOT NULL,
                    title TEXT NOT NULL,
                    file_size INTEGER NOT NULL,
                    duration INTEGER NOT NULL,
                    width INTEGER NOT NULL,
                    height INTEGER NOT NULL,
                    ts INTEGER NOT NULL,
                    PRIMARY KEY(thread_id, thread_type, item_id)
                );
                CREATE TABLE quick_messages (
                    id INTEGER PRIMARY KEY,
                    keyword TEXT NOT NULL,
                    message TEXT NOT NULL,
                    msg_type INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL DEFAULT 0,
                    media_json TEXT NOT NULL DEFAULT ''
                );
                CREATE TABLE board_items_cache (
                    id TEXT NOT NULL,
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    board_type INTEGER NOT NULL DEFAULT 0,
                    creator_id TEXT NOT NULL DEFAULT '',
                    title TEXT NOT NULL DEFAULT '',
                    params_json TEXT NOT NULL DEFAULT '{}',
                    start_time INTEGER NOT NULL DEFAULT 0,
                    duration INTEGER NOT NULL DEFAULT -1,
                    repeat_mode INTEGER NOT NULL DEFAULT 0,
                    is_pinned INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY (thread_id, thread_type, id)
                );
                CREATE TABLE drafts (
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    text TEXT NOT NULL,
                    updated_at INTEGER NOT NULL,
                    PRIMARY KEY (thread_id, thread_type)
                );
                INSERT INTO kv_meta (key, value) VALUES ('schema_version', '4');
                INSERT INTO users (uid, display_name, zalo_name, avatar, is_friend, updated_at)
                    VALUES ('u1', 'Alice', 'alice_z', 'https://a.jpg', 1, 1000);
                INSERT INTO messages (msg_id, cli_msg_id, thread_id, thread_type, uid_from, sender_name, msg_type, content_text, content_json, ts)
                    VALUES ('m1', 'c1', 'u1', 0, 'u1', 'Alice', 'webchat', 'v4 row', '{\"msg\":\"v4 row\"}', 500);
                ",
            )
            .expect("seed v4 db");
        }

        {
            let db = ZaloDb::open(&db_file).expect("migrate v4 to v6");
            assert_eq!(
                db.get_kv("schema_version").expect("ver").as_deref(),
                Some(CURRENT_SCHEMA_VERSION)
            );

            let user = db.get_user("u1").unwrap().expect("u1 preserved");
            assert_eq!(user.cover, "");
            assert_eq!(user.sdob, "");

            let msgs = db.get_messages("u1", thread_type::USER, 10, None).unwrap();
            assert_eq!(msgs.len(), 1);
            assert!(!msgs[0].is_starred);

            let conn = db.lock().expect("lock");
            let idx_exists: Option<String> = conn
                .query_row(
                    "SELECT name FROM sqlite_master WHERE type = 'index' AND name = 'idx_messages_starred'",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .expect("query index");
            assert_eq!(idx_exists.as_deref(), Some("idx_messages_starred"));

            let tbl_exists: Option<String> = conn
                .query_row(
                    "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'cloud_cursors'",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .expect("query table");
            assert_eq!(tbl_exists.as_deref(), Some("cloud_cursors"));
            drop(conn);

            db.set_kv("schema_version", "99").expect("bump version > current");
        }

        {
            let db = ZaloDb::open(&db_file).expect("reopen v99 without downgrading");
            assert_eq!(db.get_kv("schema_version").expect("ver").as_deref(), Some("99"));
        }

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn cleanup_ghost_conversations_and_sync_ghost_prevention() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        db.upsert_groups(&[DbGroup {
            group_id: "g_valid".to_string(),
            name: "Active Group".to_string(),
            avatar: "https://cdn.example/g.png".to_string(),
            ..Default::default()
        }])
        .unwrap();

        db.upsert_users(&[
            sample_user("u_named", "Alice", true),
            DbUser {
                uid: "u_alias_only".to_string(),
                alias: "Khách VIP".to_string(),
                ..Default::default()
            },
            DbUser {
                uid: "u_zalo_only".to_string(),
                zalo_name: "Zalo Only".to_string(),
                ..Default::default()
            },
            DbUser {
                uid: "u_nameless".to_string(),
                ..Default::default()
            },
        ])
        .unwrap();

        let mut group_msg = sample_msg("gm-1", "mg-1", 100, "old group msg");
        group_msg.thread_id = "g_orphan_with_msg".to_string();
        group_msg.thread_type = thread_type::GROUP;
        let mut user_msg = sample_msg("um-1", "mu-1", 100, "stranger msg");
        user_msg.thread_id = "u_orphan_with_msg".to_string();
        user_msg.uid_from = "u_orphan_with_msg".to_string();
        db.upsert_messages_batch(&[group_msg, user_msg]).unwrap();

        let seed_convs = [
            // Should be deleted: orphan group, ts=0, no messages
            ("g_ghost", thread_type::GROUP, "g_ghost", 0, false),
            // Kept: orphan group, ts>0
            ("g_orphan_ts", thread_type::GROUP, "Left Group", 500, false),
            // Kept: orphan group, ts=0, has message
            ("g_orphan_with_msg", thread_type::GROUP, "Left With Msg", 0, false),
            // Kept: valid group in groups, ts=0, no messages
            ("g_valid", thread_type::GROUP, "Active Group", 0, false),
            // Should be deleted: orphan user, not in users, ts=0, no messages
            ("u_ghost_missing", thread_type::USER, "u_ghost_missing", 0, false),
            // Should be deleted: nameless user (display_name="" and alias=""), ts=0, no messages
            ("u_nameless", thread_type::USER, "u_nameless", 0, false),
            // Kept: user with display_name
            ("u_named", thread_type::USER, "Alice", 0, false),
            // Kept: user with alias
            ("u_alias_only", thread_type::USER, "VIP", 0, false),
            // Kept: user with message
            ("u_orphan_with_msg", thread_type::USER, "Stranger", 0, false),
            // Kept: cloud conversation
            ("cloud_self", thread_type::USER, "Cloud của tôi", 0, true),
        ];
        for (tid, tt, title, ts, is_cloud) in seed_convs {
            db.upsert_conversation(&DbConversation {
                thread_id: tid.to_string(),
                thread_type: tt,
                title: title.to_string(),
                last_msg_ts: ts,
                is_cloud,
                ..Default::default()
            })
            .unwrap();
        }

        let removed = db.cleanup_ghost_conversations().unwrap();
        assert_eq!(removed, 3);
        assert!(db.get_conversation("g_ghost", thread_type::GROUP).unwrap().is_none());
        assert!(db.get_conversation("u_ghost_missing", thread_type::USER).unwrap().is_none());
        assert!(db.get_conversation("u_nameless", thread_type::USER).unwrap().is_none());

        for (tid, tt) in [
            ("g_orphan_ts", thread_type::GROUP),
            ("g_orphan_with_msg", thread_type::GROUP),
            ("g_valid", thread_type::GROUP),
            ("u_named", thread_type::USER),
            ("u_alias_only", thread_type::USER),
            ("u_orphan_with_msg", thread_type::USER),
            ("cloud_self", thread_type::USER),
        ] {
            assert!(db.get_conversation(tid, tt).unwrap().is_some(), "expected {tid} kept");
        }

        // Now verify sync methods never invent ghost conversations for disbanded groups or nameless users,
        // while updating existing rows and inserting valid missing group/user/message threads.
        db.delete_conversation("g_valid", thread_type::GROUP).unwrap();
        db.delete_conversation("u_zalo_only", thread_type::USER).unwrap();

        let mut msg_only = sample_msg("mo-1", "mmo-1", 200, "hello");
        msg_only.thread_id = "u_msg_only".to_string();
        msg_only.uid_from = "u_msg_only".to_string();
        msg_only.sender_name = "Msg Sender".to_string();
        db.upsert_message(&msg_only).unwrap();

        db.bulk_sync_pins(&[
            ("g_disbanded".to_string(), thread_type::GROUP),
            ("u_nameless".to_string(), thread_type::USER),
            ("u_ghost_stranger".to_string(), thread_type::USER),
            ("g_valid".to_string(), thread_type::GROUP),
        ])
        .unwrap();
        db.bulk_sync_mutes(&[
            ("g_disbanded_mute".to_string(), thread_type::GROUP),
            ("u_nameless".to_string(), thread_type::USER),
            ("u_zalo_only".to_string(), thread_type::USER),
        ])
        .unwrap();
        db.sync_auto_delete_ttls(&[
            ("g_disbanded_ttl".to_string(), thread_type::GROUP, 3600),
            ("u_nameless".to_string(), thread_type::USER, 3600),
            ("cloud_self".to_string(), thread_type::USER, 7200),
        ])
        .unwrap();
        db.sync_archived_conversations(&[
            ("g_disbanded_arch".to_string(), thread_type::GROUP),
            ("u_nameless".to_string(), thread_type::USER),
            ("u_alias_only".to_string(), thread_type::USER),
        ])
        .unwrap();
        db.apply_unread_marks(&[
            ("g_disbanded_unread".to_string(), thread_type::GROUP),
            ("u_nameless".to_string(), thread_type::USER),
            ("u_msg_only".to_string(), thread_type::USER),
        ])
        .unwrap();

        for (tid, tt) in [
            ("g_disbanded", thread_type::GROUP),
            ("g_disbanded_mute", thread_type::GROUP),
            ("g_disbanded_ttl", thread_type::GROUP),
            ("g_disbanded_arch", thread_type::GROUP),
            ("g_disbanded_unread", thread_type::GROUP),
            ("u_nameless", thread_type::USER),
            ("u_ghost_stranger", thread_type::USER),
        ] {
            assert!(
                db.get_conversation(tid, tt).unwrap().is_none(),
                "sync must not invent ghost row {tid}"
            );
        }

        let valid_g = db.get_conversation("g_valid", thread_type::GROUP).unwrap().unwrap();
        assert!(valid_g.is_pinned);
        assert_eq!(valid_g.title, "Active Group");

        let zalo_only = db.get_conversation("u_zalo_only", thread_type::USER).unwrap().unwrap();
        assert!(zalo_only.is_muted);
        assert_eq!(zalo_only.title, "Zalo Only");

        let cloud = db.get_conversation("cloud_self", thread_type::USER).unwrap().unwrap();
        assert_eq!(cloud.auto_delete_ttl, 7200);

        assert!(db.get_conversation("u_alias_only", thread_type::USER).unwrap().unwrap().is_archived);

        let msg_only_conv = db.get_conversation("u_msg_only", thread_type::USER).unwrap().unwrap();
        assert_eq!(msg_only_conv.unread_count, 1);
        assert_eq!(msg_only_conv.title, "Msg Sender");

        // Explicit UI creation still works.
        db.ensure_conversation_exists("u_explicit", thread_type::USER, "Explicit Friend", "")
            .unwrap();
        assert_eq!(
            db.get_conversation("u_explicit", thread_type::USER)
                .unwrap()
                .unwrap()
                .title,
            "Explicit Friend"
        );
    }

    #[test]
    fn cleanup_unresolved_sync2_conversations_removes_only_empty_32char_global_ids() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let unresolved = "a1b2c3d4e5f60718293a4b5c6d7e8f90";
        let numeric_short = "1234567890";
        let numeric_32 = "12345678901234567890123456789012";
        let cloud_32 = "b1b2c3d4e5f60718293a4b5c6d7e8f90";
        let with_msg_32 = "c1b2c3d4e5f60718293a4b5c6d7e8f90";
        let with_user_32 = "d1b2c3d4e5f60718293a4b5c6d7e8f90";
        let with_preview_32 = "e1b2c3d4e5f60718293a4b5c6d7e8f90";

        db.upsert_users(&[sample_user(with_user_32, "Resolved User", false)])
            .unwrap();

        let mut msg = sample_msg("s2m-1", "ms2-1", 1_700_000_000_100, "hello");
        msg.thread_id = with_msg_32.to_string();
        msg.thread_type = thread_type::USER;
        msg.uid_from = with_msg_32.to_string();
        db.upsert_messages_batch(&[msg]).unwrap();

        let seed_convs = [
            (unresolved, false, ""),
            (numeric_short, false, ""),
            (numeric_32, false, ""),
            (cloud_32, true, ""),
            (with_msg_32, false, ""),
            (with_user_32, false, ""),
            (with_preview_32, false, "Last message"),
        ];
        for (tid, is_cloud, preview) in seed_convs {
            db.upsert_conversation(&DbConversation {
                thread_id: tid.to_string(),
                thread_type: thread_type::USER,
                title: tid.to_string(),
                last_msg_preview: preview.to_string(),
                last_msg_ts: 1_700_000_000_000,
                is_cloud,
                ..Default::default()
            })
            .unwrap();
        }

        let removed = db.cleanup_unresolved_sync2_conversations().unwrap();
        assert_eq!(removed, 1);
        assert!(
            db.get_conversation(unresolved, thread_type::USER)
                .unwrap()
                .is_none()
        );

        for tid in [
            numeric_short,
            numeric_32,
            cloud_32,
            with_msg_32,
            with_user_32,
            with_preview_32,
        ] {
            assert!(
                db.get_conversation(tid, thread_type::USER)
                    .unwrap()
                    .is_some(),
                "expected {tid} preserved"
            );
        }
    }

    #[test]
    fn starred_messages_and_upsert_preservation() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let m1 = sample_msg("c1", "m1", 100, "Old starred");
        let m2 = sample_msg("c2", "m2", 200, "Middle unstarred");
        let m3 = sample_msg("c3", "m3", 300, "Newest starred");
        let mut m4 = sample_msg("c4", "m4", 400, "Deleted starred");
        m4.is_deleted = true;
        m4.is_starred = true;

        db.upsert_messages_batch(&[m1, m2, m3, m4]).unwrap();

        assert!(!db.set_message_starred("u1", thread_type::USER, "", "", true).unwrap());
        assert!(!db.set_message_starred("u1", thread_type::USER, "missing", "", true).unwrap());

        assert!(db.set_message_starred("u1", thread_type::USER, "m1", "", true).unwrap());
        assert!(db.set_message_starred("u1", thread_type::USER, "", "c3", true).unwrap());
        assert!(db.set_message_starred("u1", thread_type::USER, "m2", "", true).unwrap());
        assert!(db.set_message_starred("u1", thread_type::USER, "m2", "", false).unwrap());

        let starred = db.list_starred_messages(10).unwrap();
        let starred_ids: Vec<&str> = starred.iter().map(|m| m.msg_id.as_str()).collect();
        assert_eq!(starred_ids, vec!["m3", "m1"]);

        let top_one = db.list_starred_messages(1).unwrap();
        assert_eq!(top_one.len(), 1);
        assert_eq!(top_one[0].msg_id, "m3");

        // WS echo arriving with is_starred=false must NOT wipe existing starred state.
        let mut ws_echo = sample_msg("c3", "m3", 301, "Newest starred edited");
        ws_echo.is_starred = false;
        db.upsert_message(&ws_echo).unwrap();
        let stored = db.get_message("u1", thread_type::USER, "m3", "").unwrap().unwrap();
        assert!(stored.is_starred);
        assert_eq!(stored.content_text, "Newest starred edited");
    }

    #[test]
    fn cloud_cursors_oldest_msg_id_mark_all_read_and_clear() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        db.upsert_cloud_cursor("u1", thread_type::USER, "m-50", true)
            .unwrap();
        db.upsert_cloud_cursor("g1", thread_type::GROUP, "gm-10", false)
            .unwrap();
        db.upsert_cloud_cursor("u1", thread_type::USER, "m-25", false)
            .unwrap();
        assert_eq!(
            db.load_all_cloud_cursors().unwrap(),
            vec![
                ("g1".to_string(), thread_type::GROUP, "gm-10".to_string(), false),
                ("u1".to_string(), thread_type::USER, "m-25".to_string(), false),
            ]
        );

        // get_oldest_message_id must not be capped by a 1,000-row window and must skip empty msg_id / deleted.
        assert_eq!(db.get_oldest_message_id("u1", thread_type::USER).unwrap(), None);
        let mut batch = Vec::with_capacity(1055);
        let mut deleted_oldest = sample_msg("c-del", "m-del", 1, "deleted oldest");
        deleted_oldest.is_deleted = true;
        batch.push(deleted_oldest);
        batch.push(sample_msg("c-local", "", 2, "pending without server id"));
        for idx in 1..=1050 {
            batch.push(sample_msg(
                &format!("c-{idx}"),
                &format!("m-{idx}"),
                10 + idx,
                "hist",
            ));
        }
        db.upsert_messages_batch(&batch).unwrap();
        assert_eq!(
            db.get_oldest_message_id("u1", thread_type::USER).unwrap().as_deref(),
            Some("m-1")
        );

        // mark_all_conversations_read
        db.upsert_conversation(&DbConversation {
            thread_id: "u1".to_string(),
            thread_type: thread_type::USER,
            title: "Alice".to_string(),
            unread_count: 3,
            unread_mentions: 1,
            ..Default::default()
        })
        .unwrap();
        db.upsert_conversation(&DbConversation {
            thread_id: "g1".to_string(),
            thread_type: thread_type::GROUP,
            title: "Mentions Only".to_string(),
            unread_count: 0,
            unread_mentions: 2,
            ..Default::default()
        })
        .unwrap();
        db.upsert_conversation(&DbConversation {
            thread_id: "u2".to_string(),
            thread_type: thread_type::USER,
            title: "Already Read".to_string(),
            unread_count: 0,
            unread_mentions: 0,
            ..Default::default()
        })
        .unwrap();

        let cleared = db.mark_all_conversations_read().unwrap();
        assert_eq!(
            cleared,
            vec![
                ("g1".to_string(), thread_type::GROUP),
                ("u1".to_string(), thread_type::USER),
            ]
        );
        assert_eq!(db.count_total_unread().unwrap(), 0);
        assert_eq!(
            db.get_conversation("g1", thread_type::GROUP).unwrap().unwrap().unread_mentions,
            0
        );
        assert!(db.mark_all_conversations_read().unwrap().is_empty());

        db.clear_all_account_data().unwrap();
        assert!(db.load_all_cloud_cursors().unwrap().is_empty());
    }

    #[test]
    fn search_messages_in_thread_filtered_with_sender_and_empty_query() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let mut m1 = sample_msg("c1", "m1", 100, "Báo cáo tuần");
        m1.thread_id = "g1".to_string();
        m1.thread_type = thread_type::GROUP;
        m1.uid_from = "u1".to_string();

        let mut m2 = sample_msg("c2", "m2", 200, "Báo cáo tháng");
        m2.thread_id = "g1".to_string();
        m2.thread_type = thread_type::GROUP;
        m2.uid_from = "u2".to_string();

        let mut m3 = sample_msg("c3", "m3", 300, "");
        m3.thread_id = "g1".to_string();
        m3.thread_type = thread_type::GROUP;
        m3.uid_from = "u2".to_string();
        m3.msg_type = "chat.photo".to_string();

        db.upsert_messages_batch(&[m1, m2, m3]).unwrap();

        let u1_bao_cao = db
            .search_messages_in_thread_filtered("g1", thread_type::GROUP, "bao cao", Some("u1"), 10)
            .unwrap();
        assert_eq!(u1_bao_cao.len(), 1);
        assert_eq!(u1_bao_cao[0].msg_id, "m1");

        // Empty query + Some(sender_uid) lists all messages from that sender, newest first.
        let all_from_u2 = db
            .search_messages_in_thread_filtered("g1", thread_type::GROUP, "", Some("u2"), 10)
            .unwrap();
        let u2_ids: Vec<&str> = all_from_u2.iter().map(|m| m.msg_id.as_str()).collect();
        assert_eq!(u2_ids, vec!["m3", "m2"]);

        // Empty query + None still returns empty.
        assert!(
            db.search_messages_in_thread_filtered("g1", thread_type::GROUP, "   ", None, 10)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn user_cover_sdob_persistence_and_delete_media_store_item() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let mut u = sample_user("u1", "Alice", true);
        u.cover = "https://cdn.example/cover.jpg".to_string();
        u.sdob = "1998-05-20".to_string();
        db.upsert_users(std::slice::from_ref(&u)).unwrap();

        let fetched = db.get_user("u1").unwrap().unwrap();
        assert_eq!(fetched.cover, "https://cdn.example/cover.jpg");
        assert_eq!(fetched.sdob, "1998-05-20");

        // Partial upsert without cover/sdob preserves existing values.
        db.upsert_users(&[sample_user("u1", "Alice Updated", true)]).unwrap();
        let after_partial = db.list_friends().unwrap();
        assert_eq!(after_partial[0].display_name, "Alice Updated");
        assert_eq!(after_partial[0].cover, "https://cdn.example/cover.jpg");
        assert_eq!(after_partial[0].sdob, "1998-05-20");

        // delete_media_store_item deletes only the matching item.
        db.upsert_media_store_items(&[
            DbMediaStoreItem {
                thread_id: "u1".to_string(),
                thread_type: thread_type::USER,
                item_id: "i1".to_string(),
                media_type: "photo".to_string(),
                ts: 100,
                ..Default::default()
            },
            DbMediaStoreItem {
                thread_id: "u1".to_string(),
                thread_type: thread_type::USER,
                item_id: "i2".to_string(),
                media_type: "photo".to_string(),
                ts: 200,
                ..Default::default()
            },
        ])
        .unwrap();

        assert_eq!(db.delete_media_store_item("u1", thread_type::USER, "i1").unwrap(), 1);
        assert_eq!(db.delete_media_store_item("u1", thread_type::USER, "i1").unwrap(), 0);
        let remaining = db.list_media_store_items("u1", thread_type::USER).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].item_id, "i2");
    }

    #[test]
    fn purge_expired_ttl_messages_marks_expired_refreshes_preview_and_preserves_unexpired() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        db.upsert_conversation(&DbConversation {
            thread_id: "u1".to_string(),
            thread_type: thread_type::USER,
            title: "Alice".to_string(),
            ..Default::default()
        })
        .unwrap();
        db.upsert_conversation(&DbConversation {
            thread_id: "g1".to_string(),
            thread_type: thread_type::GROUP,
            title: "Team".to_string(),
            ..Default::default()
        })
        .unwrap();

        let m1 = sample_msg("c1", "m1", 1_000_000, "Persistent");
        let mut m2 = sample_msg("c2", "m2", 2_000_000, "Disappearing 1h");
        m2.ttl = 3_600_000;
        let mut m3 = sample_msg("c3", "m3", 4_000_000, "Disappearing later");
        m3.ttl = 3_600_000;
        let mut m_del = sample_msg("c_del", "m_del", 1_000, "Already deleted");
        m_del.ttl = 500;
        m_del.is_deleted = true;

        let mut gm1 = sample_msg("gc1", "gm1", 2_000_000, "Group secret");
        gm1.thread_id = "g1".to_string();
        gm1.thread_type = thread_type::GROUP;
        gm1.ttl = 1_000_000;

        db.upsert_messages_batch(&[m1, m2, m3, m_del, gm1]).unwrap();
        db.refresh_conversation_last_preview("u1", thread_type::USER)
            .unwrap();
        db.refresh_conversation_last_preview("g1", thread_type::GROUP)
            .unwrap();

        let purged_first = db.purge_expired_ttl_messages(5_600_000).unwrap();
        assert_eq!(
            purged_first,
            vec![
                ("u1".to_string(), thread_type::USER, "m2".to_string()),
                ("g1".to_string(), thread_type::GROUP, "gm1".to_string()),
            ]
        );

        assert!(db.get_message("u1", thread_type::USER, "m2", "").unwrap().unwrap().is_deleted);
        assert!(!db.get_message("u1", thread_type::USER, "m1", "").unwrap().unwrap().is_deleted);
        assert!(!db.get_message("u1", thread_type::USER, "m3", "").unwrap().unwrap().is_deleted);
        assert!(db.get_message("g1", thread_type::GROUP, "gm1", "").unwrap().unwrap().is_deleted);

        let u1_conv = db.get_conversation("u1", thread_type::USER).unwrap().unwrap();
        assert_eq!(u1_conv.last_msg_id, "m3");
        assert_eq!(u1_conv.last_msg_preview, "Disappearing later");

        let g1_conv = db.get_conversation("g1", thread_type::GROUP).unwrap().unwrap();
        assert_eq!(g1_conv.last_msg_id, "");
        assert_eq!(g1_conv.last_msg_preview, "");
        assert_eq!(g1_conv.last_msg_ts, 0);

        let purged_second = db.purge_expired_ttl_messages(7_600_000).unwrap();
        assert_eq!(
            purged_second,
            vec![("u1".to_string(), thread_type::USER, "m3".to_string())]
        );
        let u1_conv_after = db.get_conversation("u1", thread_type::USER).unwrap().unwrap();
        assert_eq!(u1_conv_after.last_msg_id, "m1");
        assert_eq!(u1_conv_after.last_msg_preview, "Persistent");
        assert_eq!(u1_conv_after.last_msg_ts, 1_000_000);

        assert!(db.purge_expired_ttl_messages(8_000_000).unwrap().is_empty());
    }

    #[test]
    fn list_thread_voice_messages_filters_and_orders_newest_first() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let text_msg = sample_msg("ct", "mt", 400, "Not voice");
        let mut v1 = sample_msg("cv1", "mv1", 100, "[Tin nhắn thoại]");
        v1.msg_type = "chat.voice".to_string();
        let mut v2 = sample_msg("cv2", "mv2", 300, "[Tin nhắn thoại]");
        v2.msg_type = "chat.voice".to_string();
        let mut v3 = sample_msg("cv3", "mv3", 200, "[Tin nhắn thoại]");
        v3.msg_type = "chat.voice".to_string();
        let mut v_deleted = sample_msg("cv4", "mv4", 500, "[Tin nhắn thoại]");
        v_deleted.msg_type = "chat.voice".to_string();
        v_deleted.is_deleted = true;
        let mut v_recalled = sample_msg("cv5", "mv5", 600, "[Tin nhắn thoại]");
        v_recalled.msg_type = "chat.voice".to_string();
        v_recalled.is_recalled = true;
        let mut v_other = sample_msg("cv6", "mv6", 700, "[Tin nhắn thoại]");
        v_other.thread_id = "g1".to_string();
        v_other.thread_type = thread_type::GROUP;
        v_other.msg_type = "chat.voice".to_string();

        db.upsert_messages_batch(&[text_msg, v1, v2, v3, v_deleted, v_recalled, v_other])
            .unwrap();

        let top2 = db
            .list_thread_voice_messages("u1", thread_type::USER, 2)
            .unwrap();
        let ids2: Vec<&str> = top2.iter().map(|m| m.msg_id.as_str()).collect();
        assert_eq!(ids2, vec!["mv2", "mv3"]);

        let all = db
            .list_thread_voice_messages("u1", thread_type::USER, 10)
            .unwrap();
        let all_ids: Vec<&str> = all.iter().map(|m| m.msg_id.as_str()).collect();
        assert_eq!(all_ids, vec!["mv2", "mv3", "mv1"]);

        assert!(
            db.list_thread_voice_messages("u1", thread_type::USER, 0)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn search_media_store_global_folds_vietnamese_and_filters_media_type() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        db.upsert_media_store_items(&[
            DbMediaStoreItem {
                thread_id: "u1".to_string(),
                thread_type: thread_type::USER,
                item_id: "f1".to_string(),
                media_type: "file".to_string(),
                title: "Báo cáo tài chính.pdf".to_string(),
                url: "https://files.zalo.me/bao-cao.pdf".to_string(),
                ts: 500,
                ..Default::default()
            },
            DbMediaStoreItem {
                thread_id: "g1".to_string(),
                thread_type: thread_type::GROUP,
                item_id: "l1".to_string(),
                media_type: "link".to_string(),
                title: "Đề xuất dự án".to_string(),
                url: "https://docs.example.com/du-an-moi".to_string(),
                ts: 400,
                ..Default::default()
            },
            DbMediaStoreItem {
                thread_id: "u2".to_string(),
                thread_type: thread_type::USER,
                item_id: "m1".to_string(),
                media_type: "photo".to_string(),
                title: "Ảnh hội nghị Hà Nội.jpg".to_string(),
                url: "https://cdn.zalo.me/ha-noi.jpg".to_string(),
                ts: 300,
                ..Default::default()
            },
            DbMediaStoreItem {
                thread_id: "g1".to_string(),
                thread_type: thread_type::GROUP,
                item_id: "m2".to_string(),
                media_type: "video".to_string(),
                title: "Video tổng kết.mp4".to_string(),
                url: "https://cdn.zalo.me/tong-ket.mp4".to_string(),
                ts: 200,
                ..Default::default()
            },
            DbMediaStoreItem {
                thread_id: "u1".to_string(),
                thread_type: thread_type::USER,
                item_id: "f2".to_string(),
                media_type: "file".to_string(),
                title: "Tài liệu nội bộ.docx".to_string(),
                url: "https://files.zalo.me/tai-lieu-noi-bo.docx".to_string(),
                ts: 100,
                ..Default::default()
            },
        ])
        .unwrap();

        let report = db.search_media_store_global("bao cao", None, 10).unwrap();
        assert_eq!(report.len(), 1);
        assert_eq!(report[0].item_id, "f1");

        let url_hit = db
            .search_media_store_global("du-an-moi", Some("link"), 10)
            .unwrap();
        assert_eq!(url_hit.len(), 1);
        assert_eq!(url_hit[0].item_id, "l1");

        let media_noi = db
            .search_media_store_global("noi", Some("media"), 10)
            .unwrap();
        assert_eq!(media_noi.len(), 1);
        assert_eq!(media_noi[0].item_id, "m1");

        let all_files_limited = db
            .search_media_store_global("", Some("file"), 1)
            .unwrap();
        assert_eq!(all_files_limited.len(), 1);
        assert_eq!(all_files_limited[0].item_id, "f1");

        let all_unfiltered = db.search_media_store_global("   ", None, 10).unwrap();
        assert_eq!(all_unfiltered.len(), 5);
        assert_eq!(all_unfiltered[0].item_id, "f1");
        assert_eq!(all_unfiltered[4].item_id, "f2");
        assert!(db.search_media_store_global("bao", None, 0).unwrap().is_empty());
    }

    #[test]
    fn recent_searches_and_saved_file_paths_persist_in_kv_meta() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        assert!(db.load_recent_searches().unwrap().is_empty());

        for i in 1..=14 {
            db.push_recent_search(&format!("  query_{i}  ")).unwrap();
        }
        // Pushing an existing query moves it to the front without duplicating.
        let after_dedup = db.push_recent_search("query_5").unwrap();
        assert_eq!(after_dedup.len(), 12);
        assert_eq!(after_dedup[0], "query_5");
        assert_eq!(after_dedup[1], "query_14");
        assert!(!after_dedup.contains(&"query_1".to_string()));
        assert!(!after_dedup.contains(&"query_2".to_string()));
        assert_eq!(db.load_recent_searches().unwrap(), after_dedup);

        // Blank search is a no-op.
        assert_eq!(db.push_recent_search("   ").unwrap(), after_dedup);

        db.save_recent_searches(&[
            "".to_string(),
            " alpha ".to_string(),
            "beta".to_string(),
            "alpha".to_string(),
        ])
        .unwrap();
        assert_eq!(
            db.load_recent_searches().unwrap(),
            vec!["alpha".to_string(), "beta".to_string()]
        );

        db.record_saved_file_path(
            "https://cdn.example/f1.pdf",
            r"D:\CustomFolder\f1.pdf",
        )
        .unwrap();
        db.record_saved_file_path("report.docx", r"E:\Work\report.docx")
            .unwrap();
        db.record_saved_file_path("", r"C:\ignored").unwrap();
        db.record_saved_file_path("ignored_key", "   ").unwrap();

        assert_eq!(
            db.lookup_saved_file_path("https://cdn.example/f1.pdf")
                .unwrap()
                .as_deref(),
            Some(r"D:\CustomFolder\f1.pdf")
        );
        assert_eq!(
            db.lookup_saved_file_path("report.docx").unwrap().as_deref(),
            Some(r"E:\Work\report.docx")
        );
        assert_eq!(db.lookup_saved_file_path("missing").unwrap(), None);
        assert_eq!(db.lookup_saved_file_path("  ").unwrap(), None);

        db.set_kv("theme", "dark").unwrap();
        db.clear_all_account_data().unwrap();
        assert!(db.load_recent_searches().unwrap().is_empty());
        assert_eq!(
            db.lookup_saved_file_path("https://cdn.example/f1.pdf").unwrap(),
            None
        );
        assert_eq!(db.get_kv("theme").unwrap().as_deref(), Some("dark"));
    }

    #[test]
    fn schema_v5_migrates_to_v6_idempotently_and_never_downgrades_higher_versions() {
        let dir = std::env::temp_dir().join(format!(
            "zalorust_v5_to_v6_migration_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db_file = dir.join("zalo.db");
        std::fs::create_dir_all(&dir).expect("create temp dir");

        {
            let conn = Connection::open(&db_file).expect("seed v5 db");
            conn.execute_batch(
                "
                CREATE TABLE users (
                    uid TEXT PRIMARY KEY,
                    display_name TEXT NOT NULL,
                    zalo_name TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    phone TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL DEFAULT '',
                    gender INTEGER NOT NULL DEFAULT 0,
                    dob INTEGER NOT NULL DEFAULT 0,
                    is_friend INTEGER NOT NULL DEFAULT 0,
                    last_action_time INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL,
                    alias TEXT NOT NULL DEFAULT '',
                    is_blocked INTEGER NOT NULL DEFAULT 0,
                    cover TEXT NOT NULL DEFAULT '',
                    sdob TEXT NOT NULL DEFAULT ''
                );
                CREATE TABLE groups (
                    group_id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    description TEXT NOT NULL DEFAULT '',
                    creator_id TEXT NOT NULL DEFAULT '',
                    total_member INTEGER NOT NULL DEFAULT 0,
                    admin_ids_json TEXT NOT NULL DEFAULT '[]',
                    member_ids_json TEXT NOT NULL DEFAULT '[]',
                    members_json TEXT NOT NULL DEFAULT '[]',
                    version TEXT NOT NULL DEFAULT '',
                    updated_at INTEGER NOT NULL,
                    setting_json TEXT NOT NULL DEFAULT '',
                    pending_approve_json TEXT NOT NULL DEFAULT '',
                    invite_link TEXT NOT NULL DEFAULT '',
                    group_type INTEGER NOT NULL DEFAULT 0,
                    created_time INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE conversations (
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    title TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    last_msg_id TEXT NOT NULL DEFAULT '',
                    last_msg_preview TEXT NOT NULL DEFAULT '',
                    last_msg_sender TEXT NOT NULL DEFAULT '',
                    last_msg_ts INTEGER NOT NULL DEFAULT 0,
                    unread_count INTEGER NOT NULL DEFAULT 0,
                    is_pinned INTEGER NOT NULL DEFAULT 0,
                    is_muted INTEGER NOT NULL DEFAULT 0,
                    is_cloud INTEGER NOT NULL DEFAULT 0,
                    labels_json TEXT NOT NULL DEFAULT '[]',
                    updated_at INTEGER NOT NULL,
                    is_hidden INTEGER NOT NULL DEFAULT 0,
                    is_archived INTEGER NOT NULL DEFAULT 0,
                    auto_delete_ttl INTEGER NOT NULL DEFAULT 0,
                    unread_mentions INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY (thread_id, thread_type)
                );
                CREATE TABLE messages (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    msg_id TEXT NOT NULL,
                    cli_msg_id TEXT NOT NULL,
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    uid_from TEXT NOT NULL,
                    sender_name TEXT NOT NULL,
                    msg_type TEXT NOT NULL,
                    content_text TEXT NOT NULL,
                    content_json TEXT NOT NULL,
                    quote_json TEXT,
                    reactions_json TEXT NOT NULL DEFAULT '[]',
                    ts INTEGER NOT NULL,
                    is_self INTEGER NOT NULL DEFAULT 0,
                    is_recalled INTEGER NOT NULL DEFAULT 0,
                    is_deleted INTEGER NOT NULL DEFAULT 0,
                    delivery_state INTEGER NOT NULL DEFAULT 1,
                    raw_cmd INTEGER NOT NULL DEFAULT 0,
                    raw_st INTEGER NOT NULL DEFAULT 0,
                    raw_at INTEGER NOT NULL DEFAULT 0,
                    extra_json TEXT NOT NULL DEFAULT '',
                    ttl INTEGER NOT NULL DEFAULT 0,
                    is_starred INTEGER NOT NULL DEFAULT 0,
                    UNIQUE(thread_id, thread_type, cli_msg_id)
                );
                CREATE TABLE kv_meta (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );
                CREATE TABLE sticker_cache (
                    sticker_id INTEGER PRIMARY KEY,
                    cate_id INTEGER NOT NULL,
                    url TEXT NOT NULL,
                    sprite_url TEXT NOT NULL,
                    webp_url TEXT NOT NULL,
                    total_frames INTEGER NOT NULL,
                    duration INTEGER NOT NULL,
                    width INTEGER NOT NULL,
                    height INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL,
                    sticker_type INTEGER NOT NULL DEFAULT 1
                );
                CREATE TABLE media_store_cache (
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    item_id TEXT NOT NULL,
                    media_type TEXT NOT NULL,
                    sub_type INTEGER NOT NULL,
                    url TEXT NOT NULL,
                    thumb_url TEXT NOT NULL,
                    title TEXT NOT NULL,
                    file_size INTEGER NOT NULL,
                    duration INTEGER NOT NULL,
                    width INTEGER NOT NULL,
                    height INTEGER NOT NULL,
                    ts INTEGER NOT NULL,
                    PRIMARY KEY(thread_id, thread_type, item_id)
                );
                CREATE TABLE quick_messages (
                    id INTEGER PRIMARY KEY,
                    keyword TEXT NOT NULL,
                    message TEXT NOT NULL,
                    msg_type INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL DEFAULT 0,
                    media_json TEXT NOT NULL DEFAULT ''
                );
                CREATE TABLE board_items_cache (
                    id TEXT NOT NULL,
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    board_type INTEGER NOT NULL DEFAULT 0,
                    creator_id TEXT NOT NULL DEFAULT '',
                    title TEXT NOT NULL DEFAULT '',
                    params_json TEXT NOT NULL DEFAULT '{}',
                    start_time INTEGER NOT NULL DEFAULT 0,
                    duration INTEGER NOT NULL DEFAULT -1,
                    repeat_mode INTEGER NOT NULL DEFAULT 0,
                    is_pinned INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY (thread_id, thread_type, id)
                );
                CREATE TABLE drafts (
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    text TEXT NOT NULL,
                    updated_at INTEGER NOT NULL,
                    PRIMARY KEY (thread_id, thread_type)
                );
                CREATE TABLE cloud_cursors (
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    last_msg_id TEXT NOT NULL,
                    has_more INTEGER NOT NULL DEFAULT 1,
                    PRIMARY KEY (thread_id, thread_type)
                );
                INSERT INTO kv_meta (key, value) VALUES ('schema_version', '5');
                INSERT INTO drafts (thread_id, thread_type, text, updated_at)
                    VALUES ('u1', 0, 'legacy v5 draft', 1200);
                INSERT INTO messages (msg_id, cli_msg_id, thread_id, thread_type, uid_from, sender_name, msg_type, content_text, content_json, ts)
                    VALUES ('m1', 'c1', 'u1', 0, 'u1', 'Alice', 'webchat', 'v5 row', '{\"msg\":\"v5 row\"}', 500);
                ",
            )
            .expect("seed v5 db");
        }

        {
            let db = ZaloDb::open(&db_file).expect("migrate v5 to current");
            assert_eq!(
                db.get_kv("schema_version").expect("ver").as_deref(),
                Some(CURRENT_SCHEMA_VERSION)
            );
            assert_eq!(
                db.load_all_drafts_full().unwrap(),
                vec![(
                    "u1".to_string(),
                    thread_type::USER,
                    "legacy v5 draft".to_string(),
                    String::new(),
                )]
            );
            assert!(db.list_cloud_tags().unwrap().is_empty());

            let conn = db.lock().expect("lock");
            let idx_exists: Option<String> = conn
                .query_row(
                    "SELECT name FROM sqlite_master WHERE type = 'index' AND name = 'idx_messages_cloud_tag'",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .expect("query index");
            assert_eq!(idx_exists.as_deref(), Some("idx_messages_cloud_tag"));
            drop(conn);
        }

        {
            let db = ZaloDb::open(&db_file).expect("reopen migrated idempotently");
            assert_eq!(
                db.get_kv("schema_version").expect("ver").as_deref(),
                Some(CURRENT_SCHEMA_VERSION)
            );
            db.set_kv("schema_version", "99").expect("bump version > current");
        }

        {
            let db = ZaloDb::open(&db_file).expect("reopen v99 without downgrading");
            assert_eq!(db.get_kv("schema_version").expect("ver").as_deref(), Some("99"));
        }

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn rich_drafts_upsert_with_meta_loads_full_and_deletes_when_empty() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let meta_reply = r#"{"reply_to":"m-42","mentions":["u9"]}"#;
        db.upsert_draft_with_meta("u1", thread_type::USER, "Nháp kèm reply", meta_reply)
            .unwrap();
        db.upsert_draft_with_meta("g1", thread_type::GROUP, "", r#"{"reply_to":"gm-7"}"#)
            .unwrap();
        db.upsert_draft("u2", thread_type::USER, "Nháp cũ", 50).unwrap();

        assert_eq!(
            db.load_all_drafts().unwrap(),
            vec![
                ("g1".to_string(), thread_type::GROUP, String::new()),
                ("u1".to_string(), thread_type::USER, "Nháp kèm reply".to_string()),
                ("u2".to_string(), thread_type::USER, "Nháp cũ".to_string()),
            ]
        );
        let full = db.load_all_drafts_full().unwrap();
        assert_eq!(full.len(), 3);
        assert_eq!(full[0].0, "g1");
        assert_eq!(full[0].3, r#"{"reply_to":"gm-7"}"#);
        assert_eq!(full[1].0, "u1");
        assert_eq!(full[1].2, "Nháp kèm reply");
        assert_eq!(full[1].3, meta_reply);
        assert_eq!(full[2], ("u2".to_string(), thread_type::USER, "Nháp cũ".to_string(), String::new()));

        // Clearing both text and meta_json deletes the draft row.
        db.upsert_draft_with_meta("u1", thread_type::USER, "   ", "").unwrap();
        let after_clear = db.load_all_drafts_full().unwrap();
        assert_eq!(after_clear.len(), 2);
        assert!(after_clear.iter().all(|(tid, _, _, _)| tid != "u1"));
    }

    #[test]
    fn increment_user_reaction_stacks_multi_tap_and_removes_cleanly() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        db.upsert_message(&sample_msg("c1", "m1", 100, "React me"))
            .unwrap();

        // Missing message returns empty JSON array cleanly.
        assert_eq!(
            db.increment_user_reaction("u1", thread_type::USER, "missing", "me", "/-heart", 5, 1)
                .unwrap(),
            "[]"
        );

        // Seed legacy replace_user_reaction entry (where r_type defaults to 0 on deserialization).
        db.replace_user_reaction("u1", thread_type::USER, "m1", "", "me", Some("/-heart"))
            .unwrap();

        // Tapping another emoji with r_type = 0 (Haha) must NOT collide with Heart.
        db.increment_user_reaction("u1", thread_type::USER, "m1", "me", ":>", 0, 1)
            .unwrap();
        // Multi-tap stacking on Heart increments count from 1 -> 2 -> 5.
        db.increment_user_reaction("u1", thread_type::USER, "m1", "me", "/-heart", 5, 1)
            .unwrap();
        let json_after_stack = db
            .increment_user_reaction("u1", thread_type::USER, "m1", "me", "/-heart", 5, 3)
            .unwrap();

        let parsed: Vec<DbReaction> = serde_json::from_str(&json_after_stack).unwrap();
        assert_eq!(parsed.len(), 2);
        let heart = parsed.iter().find(|r| r.icon == "/-heart").unwrap();
        assert_eq!(heart.count, 5);
        assert_eq!(heart.r_type, 5);
        let haha = parsed.iter().find(|r| r.icon == ":>").unwrap();
        assert_eq!(haha.count, 1);

        // Another user reacts separately.
        db.increment_user_reaction("u1", thread_type::USER, "c1", "u2", "/-strong", 3, 2)
            .unwrap();

        // Delta == 0 leaves reactions unchanged.
        let unchanged = db
            .increment_user_reaction("u1", thread_type::USER, "m1", "me", "/-heart", 5, 0)
            .unwrap();
        assert_eq!(serde_json::from_str::<Vec<DbReaction>>(&unchanged).unwrap().len(), 3);

        // Negative delta removes only matching (uid, icon).
        let after_remove_heart = db
            .increment_user_reaction("u1", thread_type::USER, "m1", "me", "/-heart", 5, -1)
            .unwrap();
        let after_heart_vec: Vec<DbReaction> = serde_json::from_str(&after_remove_heart).unwrap();
        assert_eq!(after_heart_vec.len(), 2);
        assert!(after_heart_vec.iter().any(|r| r.uid == "me" && r.icon == ":>"));
        assert!(after_heart_vec.iter().any(|r| r.uid == "u2" && r.icon == "/-strong"));

        // Negative delta with empty icon removes all reactions for that uid only.
        let after_remove_all_me = db
            .increment_user_reaction("u1", thread_type::USER, "m1", "me", "", -1, -1)
            .unwrap();
        let remaining: Vec<DbReaction> = serde_json::from_str(&after_remove_all_me).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].uid, "u2");

        let stored = db.get_message("u1", thread_type::USER, "m1", "").unwrap().unwrap();
        assert_eq!(stored.reactions, remaining);
    }

    #[test]
    fn cloud_tags_set_list_map_and_preserve_across_upserts() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let mut m1 = sample_msg("cc1", "mc1", 100, "Hóa đơn tháng 10");
        m1.thread_id = "cloud_self".to_string();
        let mut m2 = sample_msg("cc2", "mc2", 200, "Tài liệu hợp đồng");
        m2.thread_id = "cloud_self".to_string();
        let mut m3 = sample_msg("cc3", "", 300, "Nháp cloud");
        m3.thread_id = "cloud_self".to_string();
        let mut m_del = sample_msg("cc4", "mc4", 400, "Đã xóa");
        m_del.thread_id = "cloud_self".to_string();
        m_del.is_deleted = true;

        db.upsert_messages_batch(&[m1.clone(), m2, m3, m_del]).unwrap();
        db.set_message_cloud_tag("cloud_self", thread_type::USER, "mc1", "  Tài chính  ")
            .unwrap();
        db.set_message_cloud_tag("cloud_self", thread_type::USER, "mc2", "Công việc")
            .unwrap();
        db.set_message_cloud_tag("cloud_self", thread_type::USER, "cc3", "Tài chính")
            .unwrap();
        db.set_message_cloud_tag("cloud_self", thread_type::USER, "mc4", "DeletedTag")
            .unwrap();

        assert_eq!(
            db.list_cloud_tags().unwrap(),
            vec!["Công việc".to_string(), "Tài chính".to_string()]
        );

        let tag_map = db.list_cloud_message_tags_map().unwrap();
        assert_eq!(tag_map.get("mc1").map(String::as_str), Some("Tài chính"));
        assert_eq!(tag_map.get("mc2").map(String::as_str), Some("Công việc"));
        assert_eq!(tag_map.get("cc3").map(String::as_str), Some("Tài chính"));
        assert!(!tag_map.contains_key("mc4"));

        // Re-upserting m1 from live sync must preserve its cloud_tag.
        m1.content_text = "Hóa đơn tháng 10 (đã cập nhật)".to_string();
        db.upsert_message(&m1).unwrap();
        assert_eq!(
            db.list_cloud_message_tags_map()
                .unwrap()
                .get("mc1")
                .map(String::as_str),
            Some("Tài chính")
        );

        // Clearing tag removes it from both list and map.
        db.set_message_cloud_tag("cloud_self", thread_type::USER, "mc2", "")
            .unwrap();
        assert_eq!(db.list_cloud_tags().unwrap(), vec!["Tài chính".to_string()]);
        assert!(!db.list_cloud_message_tags_map().unwrap().contains_key("mc2"));
    }

    #[test]
    fn export_thread_and_full_backup_import_round_trip() {
        let source = ZaloDb::open_in_memory().expect("open source db");

        source
            .upsert_users(&[sample_user("u1", "Nguyễn Văn A", true)])
            .unwrap();
        source
            .upsert_groups(&[DbGroup {
                group_id: "g1".to_string(),
                name: "Nhóm Dự Án".to_string(),
                member_ids: vec!["u1".to_string()],
                total_member: 1,
                updated_at: 500,
                ..Default::default()
            }])
            .unwrap();
        source
            .upsert_conversation(&DbConversation {
                thread_id: "u1".to_string(),
                thread_type: thread_type::USER,
                title: "Nguyễn Văn A".to_string(),
                last_msg_id: "m2".to_string(),
                last_msg_preview: "Tin thứ 2".to_string(),
                last_msg_ts: 200,
                is_pinned: true,
                labels_json: r#"["vip"]"#.to_string(),
                updated_at: 200,
                ..Default::default()
            })
            .unwrap();
        source
            .upsert_conversation(&DbConversation {
                thread_id: "g1".to_string(),
                thread_type: thread_type::GROUP,
                title: "Nhóm Dự Án".to_string(),
                last_msg_ts: 300,
                updated_at: 300,
                ..Default::default()
            })
            .unwrap();

        let mut m1 = sample_msg("c1", "m1", 100, "Tin đầu");
        m1.is_starred = true;
        let m2 = sample_msg("c2", "m2", 200, "Tin thứ 2");
        let mut gm1 = sample_msg("gc1", "gm1", 300, "Tin nhóm");
        gm1.thread_id = "g1".to_string();
        gm1.thread_type = thread_type::GROUP;
        let mut deleted_m = sample_msg("c_del", "m_del", 150, "Đã xóa");
        deleted_m.is_deleted = true;
        source
            .upsert_messages_batch(&[m2, m1, gm1, deleted_m])
            .unwrap();
        source
            .set_message_cloud_tag("u1", thread_type::USER, "m1", "Quan trọng")
            .unwrap();

        source
            .upsert_draft_with_meta("u1", thread_type::USER, "Nháp dở", r#"{"reply":"m1"}"#)
            .unwrap();
        source
            .replace_board_items(
                "g1",
                thread_type::GROUP,
                &[DbBoardItem {
                    id: "b1".to_string(),
                    thread_id: "g1".to_string(),
                    thread_type: thread_type::GROUP,
                    board_type: 1,
                    title: "Ghi chú".to_string(),
                    is_pinned: true,
                    updated_at: 400,
                    ..Default::default()
                }],
            )
            .unwrap();
        source
            .upsert_quick_message(&DbQuickMessage {
                id: 9,
                keyword: "chao".to_string(),
                message: "Xin chào!".to_string(),
                msg_type: 0,
                updated_at: 500,
                media_json: String::new(),
            })
            .unwrap();
        source.set_kv("theme", "dark").unwrap();
        source
            .save_cloud_custom_tags(&["Hóa đơn".to_string()])
            .unwrap();
        source.set_kv("hidden_pin_md5", "secret-pin-hash").unwrap();
        source
            .record_saved_file_path("https://cdn.example/f.pdf", r"C:\secret\f.pdf")
            .unwrap();

        // Thread export omits deleted messages and orders chronologically.
        let thread_json = source
            .export_thread_messages_json("u1", thread_type::USER)
            .unwrap();
        let thread_val: serde_json::Value = serde_json::from_str(&thread_json).unwrap();
        assert_eq!(thread_val["message_count"], 2);
        assert_eq!(thread_val["conversation"]["title"], "Nguyễn Văn A");
        assert_eq!(thread_val["messages"][0]["msg_id"], "m1");
        assert_eq!(thread_val["messages"][0]["cloud_tag"], "Quan trọng");
        assert_eq!(thread_val["messages"][1]["msg_id"], "m2");

        // Full backup excludes sensitive/local-only keys.
        let backup_json = source.export_full_backup_json().unwrap();
        assert!(!backup_json.contains("secret-pin-hash"));
        assert!(!backup_json.contains(r"C:\\secret\\f.pdf"));

        // Non-destructive import into target DB containing existing data.
        let target = ZaloDb::open_in_memory().expect("open target db");
        target
            .upsert_conversation(&DbConversation {
                thread_id: "existing".to_string(),
                thread_type: thread_type::USER,
                title: "Existing Chat".to_string(),
                updated_at: 50,
                ..Default::default()
            })
            .unwrap();

        let (imported_convs, imported_msgs) = target.import_backup_json(&backup_json).unwrap();
        assert_eq!(imported_convs, 2);
        assert_eq!(imported_msgs, 4);

        // Existing conversation preserved, backed-up data restored.
        assert!(target.get_conversation("existing", thread_type::USER).unwrap().is_some());
        assert_eq!(target.get_user("u1").unwrap().unwrap().display_name, "Nguyễn Văn A");
        assert_eq!(target.get_group("g1").unwrap().unwrap().name, "Nhóm Dự Án");
        let restored_u1_msgs = target.get_messages("u1", thread_type::USER, 10, None).unwrap();
        assert_eq!(restored_u1_msgs.len(), 2);
        assert!(restored_u1_msgs[0].is_starred);
        assert_eq!(
            target
                .list_cloud_message_tags_map()
                .unwrap()
                .get("m1")
                .map(String::as_str),
            Some("Quan trọng")
        );
        assert_eq!(
            target.load_all_drafts_full().unwrap(),
            vec![(
                "u1".to_string(),
                thread_type::USER,
                "Nháp dở".to_string(),
                r#"{"reply":"m1"}"#.to_string(),
            )]
        );
        assert_eq!(target.list_board_items("g1", thread_type::GROUP).unwrap().len(), 1);
        assert_eq!(target.list_quick_messages().unwrap().len(), 1);
        assert_eq!(target.get_kv("theme").unwrap().as_deref(), Some("dark"));
        assert_eq!(
            target.load_cloud_custom_tags().unwrap(),
            vec!["Hóa đơn".to_string()]
        );
        assert_eq!(target.get_kv("hidden_pin_md5").unwrap(), None);

        // Re-importing the same backup deduplicates messages cleanly without duplicating rows.
        let (re_convs, re_msgs) = target.import_backup_json(&backup_json).unwrap();
        assert_eq!((re_convs, re_msgs), (2, 4));
        assert_eq!(
            target.get_messages("u1", thread_type::USER, 10, None).unwrap().len(),
            2
        );

        assert!(target.import_backup_json("{invalid").is_err());
        assert!(target.import_backup_json(r#"{"version":99}"#).is_err());
    }

    #[test]
    fn kv_json_helpers_and_clear_all_account_data_behavior() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        assert!(db.load_board_versions().unwrap().is_empty());
        assert!(db.load_gif_recents().unwrap().is_empty());
        assert!(db.load_gif_favorites().unwrap().is_empty());
        assert!(db.load_favorite_stickers().unwrap().is_empty());
        assert!(db.load_cloud_custom_tags().unwrap().is_empty());
        assert!(db.load_todo_comments_local().unwrap().is_empty());
        assert_eq!(db.load_recent_search_version().unwrap(), 0);

        let board_vers = HashMap::from([
            ("g1:1".to_string(), 1700001_i64),
            ("u2:0".to_string(), 1700002_i64),
        ]);
        db.save_board_versions(&board_vers).unwrap();
        assert_eq!(db.load_board_versions().unwrap(), board_vers);

        let gif = GifItem {
            id: "gif-1".to_string(),
            url: "https://cdn.example/1.gif".to_string(),
            thumb: "https://cdn.example/1.png".to_string(),
            width: 240,
            height: 180,
            title: "Wave".to_string(),
            ..Default::default()
        };
        db.save_gif_recents(std::slice::from_ref(&gif)).unwrap();
        db.save_gif_favorites(std::slice::from_ref(&gif)).unwrap();
        assert_eq!(db.load_gif_recents().unwrap(), vec![gif.clone()]);
        assert_eq!(db.load_gif_favorites().unwrap(), vec![gif]);

        let sticker = StickerDetail {
            id: 42,
            cate_id: 7,
            sticker_type: 1,
            sticker_url: "https://cdn.example/42.png".to_string(),
            ..Default::default()
        };
        db.save_favorite_stickers(std::slice::from_ref(&sticker))
            .unwrap();
        assert_eq!(db.load_favorite_stickers().unwrap(), vec![sticker]);

        db.save_cloud_custom_tags(&[
            "  Công việc ".to_string(),
            String::new(),
            "Hóa đơn".to_string(),
            "Công việc".to_string(),
        ])
        .unwrap();
        assert_eq!(
            db.load_cloud_custom_tags().unwrap(),
            vec!["Công việc".to_string(), "Hóa đơn".to_string()]
        );

        let todo_comments = HashMap::from([(
            "todo-9".to_string(),
            vec![DbTodoComment {
                id: "c1".to_string(),
                todo_id: "todo-9".to_string(),
                author_uid: "u1".to_string(),
                author_name: "Alice".to_string(),
                text: "Đã xong phần 1".to_string(),
                ts: 9999,
            }],
        )]);
        db.save_todo_comments_local(&todo_comments).unwrap();
        assert_eq!(db.load_todo_comments_local().unwrap(), todo_comments);

        db.save_recent_search_version(12345).unwrap();
        assert_eq!(db.load_recent_search_version().unwrap(), 12345);

        // Safe UI settings survive clear_all_account_data while new metadata keys are wiped.
        db.set_kv("theme", "dark").unwrap();
        db.set_kv("app_settings", r#"{"compact":true}"#).unwrap();
        db.set_kv("window_geometry", r#"{"w":1200}"#).unwrap();
        db.clear_all_account_data().unwrap();

        assert!(db.load_board_versions().unwrap().is_empty());
        assert!(db.load_gif_recents().unwrap().is_empty());
        assert!(db.load_gif_favorites().unwrap().is_empty());
        assert!(db.load_favorite_stickers().unwrap().is_empty());
        assert!(db.load_cloud_custom_tags().unwrap().is_empty());
        assert!(db.load_todo_comments_local().unwrap().is_empty());
        assert_eq!(db.load_recent_search_version().unwrap(), 0);
        assert_eq!(db.get_kv("theme").unwrap().as_deref(), Some("dark"));
        assert_eq!(
            db.get_kv("app_settings").unwrap().as_deref(),
            Some(r#"{"compact":true}"#)
        );
        assert_eq!(
            db.get_kv("window_geometry").unwrap().as_deref(),
            Some(r#"{"w":1200}"#)
        );
        assert_eq!(
            db.get_kv("schema_version").unwrap().as_deref(),
            Some(CURRENT_SCHEMA_VERSION)
        );
    }

    #[test]
    fn schema_v6_migrates_to_v7_idempotently_and_never_downgrades_higher_versions() {
        let dir = std::env::temp_dir().join(format!(
            "zalorust_v6_to_v7_migration_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db_file = dir.join("zalo.db");
        std::fs::create_dir_all(&dir).expect("create temp dir");

        {
            let conn = Connection::open(&db_file).expect("seed v6 db");
            conn.execute_batch(
                "
                CREATE TABLE users (
                    uid TEXT PRIMARY KEY,
                    display_name TEXT NOT NULL,
                    zalo_name TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    phone TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL DEFAULT '',
                    gender INTEGER NOT NULL DEFAULT 0,
                    dob INTEGER NOT NULL DEFAULT 0,
                    is_friend INTEGER NOT NULL DEFAULT 0,
                    last_action_time INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL,
                    alias TEXT NOT NULL DEFAULT '',
                    is_blocked INTEGER NOT NULL DEFAULT 0,
                    cover TEXT NOT NULL DEFAULT '',
                    sdob TEXT NOT NULL DEFAULT ''
                );
                CREATE TABLE groups (
                    group_id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    description TEXT NOT NULL DEFAULT '',
                    creator_id TEXT NOT NULL DEFAULT '',
                    total_member INTEGER NOT NULL DEFAULT 0,
                    admin_ids_json TEXT NOT NULL DEFAULT '[]',
                    member_ids_json TEXT NOT NULL DEFAULT '[]',
                    members_json TEXT NOT NULL DEFAULT '[]',
                    version TEXT NOT NULL DEFAULT '',
                    updated_at INTEGER NOT NULL,
                    setting_json TEXT NOT NULL DEFAULT '',
                    pending_approve_json TEXT NOT NULL DEFAULT '',
                    invite_link TEXT NOT NULL DEFAULT '',
                    group_type INTEGER NOT NULL DEFAULT 0,
                    created_time INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE conversations (
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    title TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    last_msg_id TEXT NOT NULL DEFAULT '',
                    last_msg_preview TEXT NOT NULL DEFAULT '',
                    last_msg_sender TEXT NOT NULL DEFAULT '',
                    last_msg_ts INTEGER NOT NULL DEFAULT 0,
                    unread_count INTEGER NOT NULL DEFAULT 0,
                    is_pinned INTEGER NOT NULL DEFAULT 0,
                    is_muted INTEGER NOT NULL DEFAULT 0,
                    is_cloud INTEGER NOT NULL DEFAULT 0,
                    labels_json TEXT NOT NULL DEFAULT '[]',
                    updated_at INTEGER NOT NULL,
                    is_hidden INTEGER NOT NULL DEFAULT 0,
                    is_archived INTEGER NOT NULL DEFAULT 0,
                    auto_delete_ttl INTEGER NOT NULL DEFAULT 0,
                    unread_mentions INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY (thread_id, thread_type)
                );
                CREATE TABLE messages (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    msg_id TEXT NOT NULL,
                    cli_msg_id TEXT NOT NULL,
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    uid_from TEXT NOT NULL,
                    sender_name TEXT NOT NULL,
                    msg_type TEXT NOT NULL,
                    content_text TEXT NOT NULL,
                    content_json TEXT NOT NULL,
                    quote_json TEXT,
                    reactions_json TEXT NOT NULL DEFAULT '[]',
                    ts INTEGER NOT NULL,
                    is_self INTEGER NOT NULL DEFAULT 0,
                    is_recalled INTEGER NOT NULL DEFAULT 0,
                    is_deleted INTEGER NOT NULL DEFAULT 0,
                    delivery_state INTEGER NOT NULL DEFAULT 1,
                    raw_cmd INTEGER NOT NULL DEFAULT 0,
                    raw_st INTEGER NOT NULL DEFAULT 0,
                    raw_at INTEGER NOT NULL DEFAULT 0,
                    extra_json TEXT NOT NULL DEFAULT '',
                    ttl INTEGER NOT NULL DEFAULT 0,
                    is_starred INTEGER NOT NULL DEFAULT 0,
                    cloud_tag TEXT NOT NULL DEFAULT '',
                    UNIQUE(thread_id, thread_type, cli_msg_id)
                );
                CREATE TABLE kv_meta (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );
                CREATE TABLE sticker_cache (
                    sticker_id INTEGER PRIMARY KEY,
                    cate_id INTEGER NOT NULL,
                    url TEXT NOT NULL,
                    sprite_url TEXT NOT NULL,
                    webp_url TEXT NOT NULL,
                    total_frames INTEGER NOT NULL,
                    duration INTEGER NOT NULL,
                    width INTEGER NOT NULL,
                    height INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL,
                    sticker_type INTEGER NOT NULL DEFAULT 1
                );
                CREATE TABLE media_store_cache (
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    item_id TEXT NOT NULL,
                    media_type TEXT NOT NULL,
                    sub_type INTEGER NOT NULL,
                    url TEXT NOT NULL,
                    thumb_url TEXT NOT NULL,
                    title TEXT NOT NULL,
                    file_size INTEGER NOT NULL,
                    duration INTEGER NOT NULL,
                    width INTEGER NOT NULL,
                    height INTEGER NOT NULL,
                    ts INTEGER NOT NULL,
                    PRIMARY KEY(thread_id, thread_type, item_id)
                );
                CREATE TABLE quick_messages (
                    id INTEGER PRIMARY KEY,
                    keyword TEXT NOT NULL,
                    message TEXT NOT NULL,
                    msg_type INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL DEFAULT 0,
                    media_json TEXT NOT NULL DEFAULT ''
                );
                CREATE TABLE board_items_cache (
                    id TEXT NOT NULL,
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    board_type INTEGER NOT NULL DEFAULT 0,
                    creator_id TEXT NOT NULL DEFAULT '',
                    title TEXT NOT NULL DEFAULT '',
                    params_json TEXT NOT NULL DEFAULT '{}',
                    start_time INTEGER NOT NULL DEFAULT 0,
                    duration INTEGER NOT NULL DEFAULT -1,
                    repeat_mode INTEGER NOT NULL DEFAULT 0,
                    is_pinned INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY (thread_id, thread_type, id)
                );
                CREATE TABLE drafts (
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    text TEXT NOT NULL,
                    updated_at INTEGER NOT NULL,
                    meta_json TEXT NOT NULL DEFAULT '',
                    PRIMARY KEY (thread_id, thread_type)
                );
                CREATE TABLE cloud_cursors (
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    last_msg_id TEXT NOT NULL,
                    has_more INTEGER NOT NULL DEFAULT 1,
                    PRIMARY KEY (thread_id, thread_type)
                );
                INSERT INTO kv_meta (key, value) VALUES ('schema_version', '6');
                INSERT INTO users (uid, display_name, zalo_name, avatar, is_friend, updated_at)
                    VALUES ('u1', 'Alice', 'alice_z', 'https://a.jpg', 1, 1000);
                ",
            )
            .expect("seed v6 db");
        }

        {
            let db = ZaloDb::open(&db_file).expect("migrate v6 to latest");
            assert_eq!(
                db.get_kv("schema_version").expect("ver").as_deref(),
                Some(CURRENT_SCHEMA_VERSION)
            );
            let user = db.get_user("u1").unwrap().expect("u1 preserved");
            assert!(!user.is_close_friend);

            let conn = db.lock().expect("lock");
            let tbl_exists: Option<String> = conn
                .query_row(
                    "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'scheduled_messages'",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .expect("query scheduled_messages table");
            assert_eq!(tbl_exists.as_deref(), Some("scheduled_messages"));

            let idx_exists: Option<String> = conn
                .query_row(
                    "SELECT name FROM sqlite_master WHERE type = 'index' AND name = 'idx_scheduled_messages_due'",
                    [],
                    |r| r.get(0),
                )
                .optional()
                .expect("query idx_scheduled_messages_due");
            assert_eq!(idx_exists.as_deref(), Some("idx_scheduled_messages_due"));
            drop(conn);
        }

        {
            let db = ZaloDb::open(&db_file).expect("reopen latest idempotently");
            assert_eq!(
                db.get_kv("schema_version").expect("ver").as_deref(),
                Some(CURRENT_SCHEMA_VERSION)
            );
            db.set_kv("schema_version", "99").expect("bump version > current");
        }

        {
            let db = ZaloDb::open(&db_file).expect("reopen higher version without downgrading");
            assert_eq!(db.get_kv("schema_version").expect("ver").as_deref(), Some("99"));
        }

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn close_friends_crud_bulk_sync_and_upsert_preservation() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        db.upsert_users(&[
            sample_user("u1", "Alice", true),
            sample_user("u2", "Binh", true),
            sample_user("u3", "Cuong", true),
        ])
        .unwrap();

        assert!(!db.set_user_close_friend("", true).unwrap());
        assert!(!db.set_user_close_friend("missing", true).unwrap());
        assert!(db.set_user_close_friend("u1", true).unwrap());

        // Re-upserting u1 from contact sync must preserve is_close_friend = true.
        db.upsert_users(&[sample_user("u1", "Alice Updated", true)])
            .unwrap();
        let u1 = db.get_user("u1").unwrap().unwrap();
        assert_eq!(u1.display_name, "Alice Updated");
        assert!(u1.is_close_friend);

        let close = db.list_close_friends().unwrap();
        assert_eq!(close.len(), 1);
        assert_eq!(close[0].uid, "u1");

        // bulk_sync_close_friends clears u1, marks u2, and creates/marks uncached u4.
        db.bulk_sync_close_friends(&["u2".to_string(), "u4_uncached".to_string()])
            .unwrap();
        assert!(!db.get_user("u1").unwrap().unwrap().is_close_friend);
        assert!(db.get_user("u2").unwrap().unwrap().is_close_friend);
        assert!(!db.get_user("u3").unwrap().unwrap().is_close_friend);
        assert!(db.get_user("u4_uncached").unwrap().unwrap().is_close_friend);

        let synced = db.list_close_friends().unwrap();
        assert_eq!(synced.len(), 2);
        assert!(synced.iter().any(|u| u.uid == "u2"));
        assert!(synced.iter().any(|u| u.uid == "u4_uncached"));

        assert!(db.set_user_close_friend("u2", false).unwrap());
        let after_unset = db.list_close_friends().unwrap();
        assert_eq!(after_unset.len(), 1);
        assert_eq!(after_unset[0].uid, "u4_uncached");
    }

    #[test]
    fn scheduled_messages_lifecycle_and_clear_all_account_data() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        assert!(
            db.insert_scheduled_message("", thread_type::USER, "hello", &[], 1000)
                .is_err()
        );
        assert!(
            db.insert_scheduled_message("u1", thread_type::USER, "   ", &[], 1000)
                .is_err()
        );

        let id_late = db
            .insert_scheduled_message("g1", thread_type::GROUP, "Future notice", &[], 9_000)
            .unwrap();
        let id_due_1 = db
            .insert_scheduled_message(
                "u1",
                thread_type::USER,
                "Due first",
                &[r"C:\tmp\a.png".to_string()],
                1_000,
            )
            .unwrap();
        let id_due_2 = db
            .insert_scheduled_message("u2", thread_type::USER, "", &[r"C:\tmp\b.pdf".to_string()], 2_000)
            .unwrap();

        let all = db.list_scheduled_messages().unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].id, id_due_1);
        assert_eq!(all[0].attachment_paths, vec![r"C:\tmp\a.png".to_string()]);
        assert_eq!(all[0].status, "pending");
        assert_eq!(all[1].id, id_due_2);
        assert_eq!(all[2].id, id_late);

        let due = db.list_due_scheduled_messages(2_000).unwrap();
        assert_eq!(due.len(), 2);
        assert_eq!(due[0].id, id_due_1);
        assert_eq!(due[1].id, id_due_2);

        db.mark_scheduled_message_status(id_due_1, "sent", "")
            .unwrap();
        db.mark_scheduled_message_status(id_due_2, "failed", "network timeout")
            .unwrap();
        assert!(db.list_due_scheduled_messages(2_000).unwrap().is_empty());

        let updated = db.list_scheduled_messages().unwrap();
        let failed_row = updated.iter().find(|m| m.id == id_due_2).unwrap();
        assert_eq!(failed_row.status, "failed");
        assert_eq!(failed_row.error_text, "network timeout");

        assert!(db.delete_scheduled_message(id_due_1).unwrap());
        assert!(!db.delete_scheduled_message(id_due_1).unwrap());

        db.set_kv("custom_stickers_json", r#"[{"id":"s1"}]"#)
            .unwrap();
        db.clear_all_account_data().unwrap();

        assert!(db.list_scheduled_messages().unwrap().is_empty());
        assert_eq!(db.get_kv("custom_stickers_json").unwrap(), None);
    }

    #[test]
    fn encrypted_backup_zbak_roundtrip_and_wrong_password_rejection() {
        let dir = std::env::temp_dir().join(format!(
            "zalorust_zbak_backup_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let zbak_path = dir.join("backup.zbak");

        let source = ZaloDb::open_in_memory().expect("open source db");
        let mut close_friend = sample_user("u1", "Ban Than", true);
        close_friend.is_close_friend = true;
        source.upsert_users(&[close_friend]).unwrap();
        source
            .upsert_conversation(&DbConversation {
                thread_id: "u1".to_string(),
                thread_type: thread_type::USER,
                title: "Ban Than".to_string(),
                last_msg_preview: "Secret chat".to_string(),
                last_msg_ts: 1234,
                updated_at: 1234,
                ..Default::default()
            })
            .unwrap();
        source
            .upsert_message(&sample_msg("c1", "m1", 1234, "Mat khau bi mat"))
            .unwrap();
        source
            .set_kv("custom_stickers_json", r#"[{"path":"a.webp"}]"#)
            .unwrap();
        source.set_kv("hidden_pin_md5", "should-not-export").unwrap();

        assert!(source.export_encrypted_backup(&zbak_path, "").is_err());
        source
            .export_encrypted_backup(&zbak_path, "Strong-P@ss-2026!")
            .expect("export encrypted backup");

        let raw_bytes = std::fs::read(&zbak_path).expect("read zbak");
        assert!(is_encrypted_backup_bytes(&raw_bytes));
        assert!(!is_encrypted_backup_bytes(br#"{"version":1}"#));
        assert!(raw_bytes.starts_with(b"ZBAK1\0"));
        assert!(raw_bytes.len() > ZBAK_MIN_LEN);
        let raw_lossy = String::from_utf8_lossy(&raw_bytes);
        assert!(!raw_lossy.contains("Mat khau bi mat"));
        assert!(!raw_lossy.contains("Ban Than"));

        let target = ZaloDb::open_in_memory().expect("open target db");
        let wrong_err = target
            .import_encrypted_backup(&zbak_path, "Wrong-Password!")
            .expect_err("wrong password must fail");
        assert!(matches!(wrong_err, StoreError::Crypto(_)));
        assert!(target.list_conversations().unwrap().is_empty());

        let stats = target
            .import_encrypted_backup(&zbak_path, "Strong-P@ss-2026!")
            .expect("import encrypted backup");
        assert_eq!(
            stats,
            BackupImportStats {
                imported_conversations: 1,
                imported_messages: 1,
            }
        );

        let restored_user = target.get_user("u1").unwrap().expect("restored user");
        assert!(restored_user.is_close_friend);
        assert_eq!(
            target
                .get_message("u1", thread_type::USER, "m1", "c1")
                .unwrap()
                .unwrap()
                .content_text,
            "Mat khau bi mat"
        );
        assert_eq!(
            target.get_kv("custom_stickers_json").unwrap().as_deref(),
            Some(r#"[{"path":"a.webp"}]"#)
        );
        assert_eq!(target.get_kv("hidden_pin_md5").unwrap(), None);

        // Tampered ciphertext, bad header, and truncated files fail cleanly.
        let mut tampered = raw_bytes.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xFF;
        let tampered_path = dir.join("tampered.zbak");
        std::fs::write(&tampered_path, tampered).unwrap();
        assert!(matches!(
            target.import_encrypted_backup(&tampered_path, "Strong-P@ss-2026!"),
            Err(StoreError::Crypto(_))
        ));

        let plain_json_path = dir.join("plain.json");
        std::fs::write(&plain_json_path, br#"{"version":1}"#).unwrap();
        assert!(matches!(
            target.import_encrypted_backup(&plain_json_path, "Strong-P@ss-2026!"),
            Err(StoreError::InvalidInput(_))
        ));

        let truncated_path = dir.join("truncated.zbak");
        std::fs::write(&truncated_path, b"ZBAK1\0short").unwrap();
        assert!(matches!(
            target.import_encrypted_backup(&truncated_path, "Strong-P@ss-2026!"),
            Err(StoreError::InvalidInput(_))
        ));

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn schema_v7_migrates_to_v8_idempotently_and_backfills_fts() {
        let dir = std::env::temp_dir().join(format!(
            "zalorust_v7_to_v8_migration_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db_file = dir.join("zalo.db");
        std::fs::create_dir_all(&dir).expect("create temp dir");

        {
            let conn = Connection::open(&db_file).expect("seed v7 db");
            conn.execute_batch(
                "
                CREATE TABLE users (
                    uid TEXT PRIMARY KEY,
                    display_name TEXT NOT NULL,
                    zalo_name TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    phone TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL DEFAULT '',
                    gender INTEGER NOT NULL DEFAULT 0,
                    dob INTEGER NOT NULL DEFAULT 0,
                    is_friend INTEGER NOT NULL DEFAULT 0,
                    last_action_time INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL,
                    alias TEXT NOT NULL DEFAULT '',
                    is_blocked INTEGER NOT NULL DEFAULT 0,
                    cover TEXT NOT NULL DEFAULT '',
                    sdob TEXT NOT NULL DEFAULT '',
                    is_close_friend INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE groups (
                    group_id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    description TEXT NOT NULL DEFAULT '',
                    creator_id TEXT NOT NULL DEFAULT '',
                    total_member INTEGER NOT NULL DEFAULT 0,
                    admin_ids_json TEXT NOT NULL DEFAULT '[]',
                    member_ids_json TEXT NOT NULL DEFAULT '[]',
                    members_json TEXT NOT NULL DEFAULT '[]',
                    version TEXT NOT NULL DEFAULT '',
                    updated_at INTEGER NOT NULL,
                    setting_json TEXT NOT NULL DEFAULT '',
                    pending_approve_json TEXT NOT NULL DEFAULT '',
                    invite_link TEXT NOT NULL DEFAULT '',
                    group_type INTEGER NOT NULL DEFAULT 0,
                    created_time INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE conversations (
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    title TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    last_msg_id TEXT NOT NULL DEFAULT '',
                    last_msg_preview TEXT NOT NULL DEFAULT '',
                    last_msg_sender TEXT NOT NULL DEFAULT '',
                    last_msg_ts INTEGER NOT NULL DEFAULT 0,
                    unread_count INTEGER NOT NULL DEFAULT 0,
                    is_pinned INTEGER NOT NULL DEFAULT 0,
                    is_muted INTEGER NOT NULL DEFAULT 0,
                    is_cloud INTEGER NOT NULL DEFAULT 0,
                    labels_json TEXT NOT NULL DEFAULT '[]',
                    updated_at INTEGER NOT NULL,
                    is_hidden INTEGER NOT NULL DEFAULT 0,
                    is_archived INTEGER NOT NULL DEFAULT 0,
                    auto_delete_ttl INTEGER NOT NULL DEFAULT 0,
                    unread_mentions INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY (thread_id, thread_type)
                );
                CREATE TABLE messages (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    msg_id TEXT NOT NULL,
                    cli_msg_id TEXT NOT NULL,
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    uid_from TEXT NOT NULL,
                    sender_name TEXT NOT NULL,
                    msg_type TEXT NOT NULL,
                    content_text TEXT NOT NULL,
                    content_json TEXT NOT NULL,
                    quote_json TEXT,
                    reactions_json TEXT NOT NULL DEFAULT '[]',
                    ts INTEGER NOT NULL,
                    is_self INTEGER NOT NULL DEFAULT 0,
                    is_recalled INTEGER NOT NULL DEFAULT 0,
                    is_deleted INTEGER NOT NULL DEFAULT 0,
                    delivery_state INTEGER NOT NULL DEFAULT 1,
                    raw_cmd INTEGER NOT NULL DEFAULT 0,
                    raw_st INTEGER NOT NULL DEFAULT 0,
                    raw_at INTEGER NOT NULL DEFAULT 0,
                    extra_json TEXT NOT NULL DEFAULT '',
                    ttl INTEGER NOT NULL DEFAULT 0,
                    is_starred INTEGER NOT NULL DEFAULT 0,
                    cloud_tag TEXT NOT NULL DEFAULT '',
                    UNIQUE(thread_id, thread_type, cli_msg_id)
                );
                CREATE TABLE kv_meta (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );
                CREATE TABLE sticker_cache (
                    sticker_id INTEGER PRIMARY KEY,
                    cate_id INTEGER NOT NULL,
                    url TEXT NOT NULL,
                    sprite_url TEXT NOT NULL,
                    webp_url TEXT NOT NULL,
                    total_frames INTEGER NOT NULL,
                    duration INTEGER NOT NULL,
                    width INTEGER NOT NULL,
                    height INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL,
                    sticker_type INTEGER NOT NULL DEFAULT 1
                );
                CREATE TABLE media_store_cache (
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    item_id TEXT NOT NULL,
                    media_type TEXT NOT NULL,
                    sub_type INTEGER NOT NULL,
                    url TEXT NOT NULL,
                    thumb_url TEXT NOT NULL,
                    title TEXT NOT NULL,
                    file_size INTEGER NOT NULL,
                    duration INTEGER NOT NULL,
                    width INTEGER NOT NULL,
                    height INTEGER NOT NULL,
                    ts INTEGER NOT NULL,
                    PRIMARY KEY(thread_id, thread_type, item_id)
                );
                CREATE TABLE quick_messages (
                    id INTEGER PRIMARY KEY,
                    keyword TEXT NOT NULL,
                    message TEXT NOT NULL,
                    msg_type INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL DEFAULT 0,
                    media_json TEXT NOT NULL DEFAULT ''
                );
                CREATE TABLE board_items_cache (
                    id TEXT NOT NULL,
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    board_type INTEGER NOT NULL DEFAULT 0,
                    creator_id TEXT NOT NULL DEFAULT '',
                    title TEXT NOT NULL DEFAULT '',
                    params_json TEXT NOT NULL DEFAULT '{}',
                    start_time INTEGER NOT NULL DEFAULT 0,
                    duration INTEGER NOT NULL DEFAULT -1,
                    repeat_mode INTEGER NOT NULL DEFAULT 0,
                    is_pinned INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY (thread_id, thread_type, id)
                );
                CREATE TABLE drafts (
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    text TEXT NOT NULL,
                    updated_at INTEGER NOT NULL,
                    meta_json TEXT NOT NULL DEFAULT '',
                    PRIMARY KEY (thread_id, thread_type)
                );
                CREATE TABLE cloud_cursors (
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    last_msg_id TEXT NOT NULL,
                    has_more INTEGER NOT NULL DEFAULT 1,
                    PRIMARY KEY (thread_id, thread_type)
                );
                CREATE TABLE scheduled_messages (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    text TEXT NOT NULL,
                    attachment_paths_json TEXT NOT NULL DEFAULT '[]',
                    send_at_ms INTEGER NOT NULL,
                    status TEXT NOT NULL DEFAULT 'pending',
                    error_text TEXT NOT NULL DEFAULT '',
                    created_at_ms INTEGER NOT NULL
                );
                INSERT INTO kv_meta (key, value) VALUES ('schema_version', '7');
                INSERT INTO messages (
                    msg_id, cli_msg_id, thread_id, thread_type, uid_from, sender_name,
                    msg_type, content_text, content_json, ts, cloud_tag
                ) VALUES
                    ('m1', 'c1', 'u1', 0, 'u1', 'Nguyễn Ánh', 'webchat', 'Báo cáo tài chính quý 4', '{}', 1000, 'Quan trọng'),
                    ('m2', 'c2', 'u1', 0, 'u1', 'Nguyễn Ánh', 'webchat', 'Tin đã xóa', '{}', 2000, '');
                UPDATE messages SET is_deleted = 1 WHERE msg_id = 'm2';
                ",
            )
            .expect("seed v7 db");
        }

        {
            let db = ZaloDb::open(&db_file).expect("migrate v7 to latest");
            assert_eq!(
                db.get_kv("schema_version").unwrap().as_deref(),
                Some(CURRENT_SCHEMA_VERSION)
            );

            let conn = db.lock().unwrap();
            for tbl in ["voice_transcripts", "message_translations", "messages_fts"] {
                let exists: Option<String> = conn
                    .query_row(
                        "SELECT name FROM sqlite_master WHERE type = 'table' AND name = ?1",
                        [tbl],
                        |r| r.get(0),
                    )
                    .optional()
                    .unwrap();
                assert_eq!(exists.as_deref(), Some(tbl));
            }
            let fts_count: i64 = conn
                .query_row("SELECT COUNT(1) FROM messages_fts", [], |r| r.get(0))
                .unwrap();
            assert_eq!(fts_count, 1);
            drop(conn);

            let hits = db
                .search_messages_fts(
                    None,
                    &MessageSearchFilter {
                        query: "bao cao quan trong",
                        limit: 10,
                        ..Default::default()
                    },
                )
                .unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].msg_id, "m1");
        }

        // Re-opening idempotently preserves schema version and FTS index.
        {
            let db = ZaloDb::open(&db_file).expect("reopen latest idempotently");
            assert_eq!(
                db.get_kv("schema_version").unwrap().as_deref(),
                Some(CURRENT_SCHEMA_VERSION)
            );
            let hits = db.search_all_messages("tai chinh", 10).unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].msg_id, "m1");
        }

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn fts5_search_multiword_vietnamese_date_type_hidden_and_sync() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        db.upsert_conversation(&DbConversation {
            thread_id: "u1".to_string(),
            thread_type: thread_type::USER,
            title: "Visible Chat".to_string(),
            is_hidden: false,
            ..Default::default()
        })
        .unwrap();
        db.upsert_conversation(&DbConversation {
            thread_id: "u_hidden".to_string(),
            thread_type: thread_type::USER,
            title: "Hidden Chat".to_string(),
            is_hidden: true,
            ..Default::default()
        })
        .unwrap();

        let mut m1 = sample_msg("c1", "m1", 1_000, "Báo cáo tiến độ dự án 2026");
        m1.sender_name = "Trần Minh".to_string();

        let mut m2 = sample_msg("c2", "m2", 2_000, "[Tệp]");
        m2.msg_type = "share.file".to_string();
        m2.content_json = r#"{"fileName":"Báo_cáo_doanh_thu_2026.pdf"}"#.to_string();

        let mut m3 = sample_msg("c3", "m3", 3_000, "[Hình ảnh]");
        m3.msg_type = "chat.photo".to_string();
        m3.content_json = r#"{"title":"Ảnh báo cáo hội nghị"}"#.to_string();

        let mut m4 = sample_msg("c4", "m4", 4_000, "Tin nhắn có trích dẫn");
        m4.quote = Some(DbQuote {
            msg_id: "m0".to_string(),
            cli_msg_id: "c0".to_string(),
            uid_from: "u2".to_string(),
            sender_name: "Phạm Lan".to_string(),
            msg_type: "webchat".to_string(),
            content_text: "Tài liệu mật".to_string(),
            ts: 500,
            attach_json: None,
        });

        let mut m_hidden = sample_msg("ch1", "mh1", 5_000, "Báo cáo ẩn 2026");
        m_hidden.thread_id = "u_hidden".to_string();

        db.upsert_messages_batch(&[m1, m2, m3, m4, m_hidden])
            .unwrap();
        db.set_message_cloud_tag("u1", thread_type::USER, "m3", "Hồ sơ VIP")
            .unwrap();

        // Multi-word non-contiguous Vietnamese search.
        let multi = db
            .search_messages_fts(
                None,
                &MessageSearchFilter {
                    query: "bao cao 2026",
                    exclude_hidden: true,
                    limit: 10,
                    ..Default::default()
                },
            )
            .unwrap();
        let multi_ids: Vec<&str> = multi.iter().map(|m| m.msg_id.as_str()).collect();
        assert_eq!(multi_ids, vec!["m2", "m1"]);

        // Date range filter (from_ts ..= to_ts).
        let ranged = db
            .search_messages_fts(
                Some(("u1", thread_type::USER)),
                &MessageSearchFilter {
                    query: "bao cao",
                    from_ts: Some(1_500),
                    to_ts: Some(3_500),
                    limit: 10,
                    ..Default::default()
                },
            )
            .unwrap();
        let ranged_ids: Vec<&str> = ranged.iter().map(|m| m.msg_id.as_str()).collect();
        assert_eq!(ranged_ids, vec!["m3", "m2"]);

        // Media category filter.
        let files_only = db
            .search_messages_fts(
                None,
                &MessageSearchFilter {
                    query: "bao cao",
                    media_category: Some("file"),
                    limit: 10,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(files_only.len(), 1);
        assert_eq!(files_only[0].msg_id, "m2");

        let images_only = db
            .search_messages_fts(
                None,
                &MessageSearchFilter {
                    query: "ho so vip",
                    media_category: Some("image"),
                    limit: 10,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(images_only.len(), 1);
        assert_eq!(images_only[0].msg_id, "m3");

        // Quote text search.
        let quote_hits = db
            .search_messages_fts(
                None,
                &MessageSearchFilter {
                    query: "tai lieu mat",
                    limit: 10,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(quote_hits.len(), 1);
        assert_eq!(quote_hits[0].msg_id, "m4");

        // Recall removes from FTS index.
        assert!(db.mark_recalled("u1", thread_type::USER, "m1", "").unwrap());
        let after_recall = db
            .search_messages_fts(
                Some(("u1", thread_type::USER)),
                &MessageSearchFilter {
                    query: "tien do",
                    limit: 10,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(after_recall.is_empty());

        // Hidden thread filtering on media store global search.
        db.upsert_media_store_items(&[
            DbMediaStoreItem {
                thread_id: "u1".to_string(),
                thread_type: thread_type::USER,
                item_id: "vis_1".to_string(),
                media_type: "file".to_string(),
                title: "Báo cáo công khai.pdf".to_string(),
                ts: 100,
                ..Default::default()
            },
            DbMediaStoreItem {
                thread_id: "u_hidden".to_string(),
                thread_type: thread_type::USER,
                item_id: "hid_1".to_string(),
                media_type: "file".to_string(),
                title: "Báo cáo ẩn.pdf".to_string(),
                ts: 200,
                ..Default::default()
            },
        ])
        .unwrap();
        let all_media = db
            .search_media_store_global_filtered("bao cao", Some("file"), false, 10)
            .unwrap();
        assert_eq!(all_media.len(), 2);
        let visible_media = db
            .search_media_store_global_filtered("bao cao", Some("file"), true, 10)
            .unwrap();
        assert_eq!(visible_media.len(), 1);
        assert_eq!(visible_media[0].item_id, "vis_1");
    }

    #[test]
    fn zbak_backup_scheduled_messages_flags_transcripts_translations_and_stickers_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "zalorust_zbak_full_roundtrip_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let src_stickers = dir.join("src_stickers");
        let dst_stickers = dir.join("dst_stickers");
        std::fs::create_dir_all(&src_stickers).unwrap();
        let zbak_path = dir.join("full.zbak");

        let sticker_png = b"\x89PNG\r\n\x1a\nFAKEPNGDATA".to_vec();
        let src_sticker_path = src_stickers.join("cs_1001.png");
        std::fs::write(&src_sticker_path, &sticker_png).unwrap();

        let source = ZaloDb::open_in_memory().expect("open source db");
        source
            .upsert_conversation(&DbConversation {
                thread_id: "u_flag".to_string(),
                thread_type: thread_type::USER,
                title: "Hidden Archived Chat".to_string(),
                is_hidden: true,
                is_archived: true,
                auto_delete_ttl: 86_400_000,
                updated_at: 10_000,
                ..Default::default()
            })
            .unwrap();
        source
            .upsert_message(&sample_msg("c1", "m1", 10_000, "Tin nhắn khôi phục"))
            .unwrap();
        source
            .insert_scheduled_message(
                "u_flag",
                thread_type::USER,
                "Nhắc họp sáng mai",
                &[r"C:\docs\agenda.pdf".to_string()],
                99_000_000,
            )
            .unwrap();
        source
            .upsert_voice_transcript("u_flag:0:c1", "Xin chào buổi sáng")
            .unwrap();
        source
            .upsert_message_translation("u_flag:0:c1", "en", "Good morning")
            .unwrap();

        let custom_stickers_json = serde_json::json!([
            {
                "id": "cs_1001",
                "name": "Wave",
                "file_path": src_sticker_path.to_string_lossy(),
                "width": 128,
                "height": 128
            }
        ])
        .to_string();
        source
            .set_kv("custom_stickers_json", &custom_stickers_json)
            .unwrap();

        source
            .export_encrypted_backup_with_stickers(&zbak_path, "Pass-123!", Some(&src_stickers))
            .expect("export zbak with stickers");

        let target = ZaloDb::open_in_memory().expect("open target db");
        // Pre-seed conversation without flags to verify BACKUP_UPSERT_CONVERSATION_SQL merges them.
        target
            .upsert_conversation(&DbConversation {
                thread_id: "u_flag".to_string(),
                thread_type: thread_type::USER,
                title: "Old title".to_string(),
                is_hidden: false,
                is_archived: false,
                auto_delete_ttl: 0,
                updated_at: 5_000,
                ..Default::default()
            })
            .unwrap();

        let stats = target
            .import_encrypted_backup_with_stickers(&zbak_path, "Pass-123!", Some(&dst_stickers))
            .expect("import zbak with stickers");
        assert_eq!(stats.imported_conversations, 1);
        assert_eq!(stats.imported_messages, 1);

        let restored_conv = target
            .get_conversation("u_flag", thread_type::USER)
            .unwrap()
            .unwrap();
        assert!(restored_conv.is_hidden);
        assert!(restored_conv.is_archived);
        assert_eq!(restored_conv.auto_delete_ttl, 86_400_000);

        let scheduled = target.list_scheduled_messages().unwrap();
        assert_eq!(scheduled.len(), 1);
        assert_eq!(scheduled[0].text, "Nhắc họp sáng mai");
        assert_eq!(scheduled[0].attachment_paths, vec![r"C:\docs\agenda.pdf".to_string()]);

        let transcripts = target.load_all_voice_transcripts().unwrap();
        assert_eq!(
            transcripts.get("u_flag:0:c1").map(String::as_str),
            Some("Xin chào buổi sáng")
        );
        let translations = target.load_all_message_translations().unwrap();
        assert_eq!(
            translations
                .get(&("u_flag:0:c1".to_string(), "en".to_string()))
                .map(String::as_str),
            Some("Good morning")
        );

        let dst_sticker_path = dst_stickers.join("cs_1001.png");
        assert_eq!(std::fs::read(&dst_sticker_path).unwrap(), sticker_png);
        let restored_stickers: serde_json::Value = serde_json::from_str(
            &target.get_kv("custom_stickers_json").unwrap().unwrap(),
        )
        .unwrap();
        assert_eq!(
            restored_stickers[0]["file_path"].as_str(),
            Some(dst_sticker_path.to_string_lossy().as_ref())
        );

        // Restored messages are also searchable via FTS5 immediately.
        let hits = target.search_all_messages("khoi phuc", 10).unwrap();
        assert_eq!(hits.len(), 1);

        // Transcripts, translations, sticker_cache, and messages_fts are cleared by clear_all_account_data,
        // and vacuum_and_checkpoint completes cleanly.
        target
            .upsert_sticker_cache(&[DbStickerCache {
                sticker_id: 99,
                cate_id: 1,
                ..Default::default()
            }])
            .unwrap();
        target.clear_all_account_data().unwrap();
        assert!(target.load_all_voice_transcripts().unwrap().is_empty());
        assert!(target.load_all_message_translations().unwrap().is_empty());
        assert!(target.search_all_messages("khoi phuc", 10).unwrap().is_empty());
        assert!(target.get_sticker_cache(&[99]).unwrap().is_empty());
        target.vacuum_and_checkpoint().unwrap();

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn schema_v8_migrates_to_v9_adds_oa_and_sender_uid_columns() {
        let dir = std::env::temp_dir().join(format!(
            "zalorust_v8_to_v9_migration_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db_file = dir.join("zalo.db");
        std::fs::create_dir_all(&dir).expect("create temp dir");

        {
            let conn = Connection::open(&db_file).expect("seed v8 db");
            conn.execute_batch(
                "
                CREATE TABLE users (
                    uid TEXT PRIMARY KEY,
                    display_name TEXT NOT NULL,
                    zalo_name TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    phone TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL DEFAULT '',
                    gender INTEGER NOT NULL DEFAULT 0,
                    dob INTEGER NOT NULL DEFAULT 0,
                    is_friend INTEGER NOT NULL DEFAULT 0,
                    last_action_time INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL,
                    alias TEXT NOT NULL DEFAULT '',
                    is_blocked INTEGER NOT NULL DEFAULT 0,
                    cover TEXT NOT NULL DEFAULT '',
                    sdob TEXT NOT NULL DEFAULT '',
                    is_close_friend INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE groups (
                    group_id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    description TEXT NOT NULL DEFAULT '',
                    creator_id TEXT NOT NULL DEFAULT '',
                    total_member INTEGER NOT NULL DEFAULT 0,
                    admin_ids_json TEXT NOT NULL DEFAULT '[]',
                    member_ids_json TEXT NOT NULL DEFAULT '[]',
                    members_json TEXT NOT NULL DEFAULT '[]',
                    version TEXT NOT NULL DEFAULT '',
                    updated_at INTEGER NOT NULL,
                    setting_json TEXT NOT NULL DEFAULT '',
                    pending_approve_json TEXT NOT NULL DEFAULT '',
                    invite_link TEXT NOT NULL DEFAULT '',
                    group_type INTEGER NOT NULL DEFAULT 0,
                    created_time INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE conversations (
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    title TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    last_msg_id TEXT NOT NULL DEFAULT '',
                    last_msg_preview TEXT NOT NULL DEFAULT '',
                    last_msg_sender TEXT NOT NULL DEFAULT '',
                    last_msg_ts INTEGER NOT NULL DEFAULT 0,
                    unread_count INTEGER NOT NULL DEFAULT 0,
                    is_pinned INTEGER NOT NULL DEFAULT 0,
                    is_muted INTEGER NOT NULL DEFAULT 0,
                    is_cloud INTEGER NOT NULL DEFAULT 0,
                    labels_json TEXT NOT NULL DEFAULT '[]',
                    updated_at INTEGER NOT NULL,
                    is_hidden INTEGER NOT NULL DEFAULT 0,
                    is_archived INTEGER NOT NULL DEFAULT 0,
                    auto_delete_ttl INTEGER NOT NULL DEFAULT 0,
                    unread_mentions INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY (thread_id, thread_type)
                );
                CREATE TABLE messages (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    msg_id TEXT NOT NULL,
                    cli_msg_id TEXT NOT NULL,
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    uid_from TEXT NOT NULL,
                    sender_name TEXT NOT NULL,
                    msg_type TEXT NOT NULL,
                    content_text TEXT NOT NULL,
                    content_json TEXT NOT NULL,
                    quote_json TEXT,
                    reactions_json TEXT NOT NULL DEFAULT '[]',
                    ts INTEGER NOT NULL,
                    is_self INTEGER NOT NULL DEFAULT 0,
                    is_recalled INTEGER NOT NULL DEFAULT 0,
                    is_deleted INTEGER NOT NULL DEFAULT 0,
                    delivery_state INTEGER NOT NULL DEFAULT 1,
                    raw_cmd INTEGER NOT NULL DEFAULT 0,
                    raw_st INTEGER NOT NULL DEFAULT 0,
                    raw_at INTEGER NOT NULL DEFAULT 0,
                    extra_json TEXT NOT NULL DEFAULT '',
                    ttl INTEGER NOT NULL DEFAULT 0,
                    is_starred INTEGER NOT NULL DEFAULT 0,
                    cloud_tag TEXT NOT NULL DEFAULT '',
                    UNIQUE(thread_id, thread_type, cli_msg_id)
                );
                CREATE TABLE kv_meta (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );
                CREATE TABLE sticker_cache (
                    sticker_id INTEGER PRIMARY KEY,
                    cate_id INTEGER NOT NULL,
                    url TEXT NOT NULL,
                    sprite_url TEXT NOT NULL,
                    webp_url TEXT NOT NULL,
                    total_frames INTEGER NOT NULL,
                    duration INTEGER NOT NULL,
                    width INTEGER NOT NULL,
                    height INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL,
                    sticker_type INTEGER NOT NULL DEFAULT 1
                );
                CREATE TABLE media_store_cache (
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    item_id TEXT NOT NULL,
                    media_type TEXT NOT NULL,
                    sub_type INTEGER NOT NULL,
                    url TEXT NOT NULL,
                    thumb_url TEXT NOT NULL,
                    title TEXT NOT NULL,
                    file_size INTEGER NOT NULL,
                    duration INTEGER NOT NULL,
                    width INTEGER NOT NULL,
                    height INTEGER NOT NULL,
                    ts INTEGER NOT NULL,
                    PRIMARY KEY(thread_id, thread_type, item_id)
                );
                CREATE TABLE quick_messages (
                    id INTEGER PRIMARY KEY,
                    keyword TEXT NOT NULL,
                    message TEXT NOT NULL,
                    msg_type INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL DEFAULT 0,
                    media_json TEXT NOT NULL DEFAULT ''
                );
                CREATE TABLE board_items_cache (
                    id TEXT NOT NULL,
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    board_type INTEGER NOT NULL DEFAULT 0,
                    creator_id TEXT NOT NULL DEFAULT '',
                    title TEXT NOT NULL DEFAULT '',
                    params_json TEXT NOT NULL DEFAULT '{}',
                    start_time INTEGER NOT NULL DEFAULT 0,
                    duration INTEGER NOT NULL DEFAULT -1,
                    repeat_mode INTEGER NOT NULL DEFAULT 0,
                    is_pinned INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL DEFAULT 0,
                    PRIMARY KEY (thread_id, thread_type, id)
                );
                CREATE TABLE drafts (
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    text TEXT NOT NULL,
                    updated_at INTEGER NOT NULL,
                    meta_json TEXT NOT NULL DEFAULT '',
                    PRIMARY KEY (thread_id, thread_type)
                );
                CREATE TABLE cloud_cursors (
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    last_msg_id TEXT NOT NULL,
                    has_more INTEGER NOT NULL DEFAULT 1,
                    PRIMARY KEY (thread_id, thread_type)
                );
                CREATE TABLE scheduled_messages (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    thread_id TEXT NOT NULL,
                    thread_type INTEGER NOT NULL,
                    text TEXT NOT NULL,
                    attachment_paths_json TEXT NOT NULL DEFAULT '[]',
                    send_at_ms INTEGER NOT NULL,
                    status TEXT NOT NULL DEFAULT 'pending',
                    error_text TEXT NOT NULL DEFAULT '',
                    created_at_ms INTEGER NOT NULL
                );
                CREATE TABLE voice_transcripts (
                    msg_key TEXT PRIMARY KEY,
                    text TEXT NOT NULL,
                    updated_at INTEGER NOT NULL
                );
                CREATE TABLE message_translations (
                    msg_key TEXT NOT NULL,
                    target_lang TEXT NOT NULL,
                    translated_text TEXT NOT NULL,
                    updated_at INTEGER NOT NULL,
                    PRIMARY KEY(msg_key, target_lang)
                );
                CREATE VIRTUAL TABLE messages_fts USING fts5(
                    msg_key UNINDEXED,
                    thread_id UNINDEXED,
                    thread_type UNINDEXED,
                    folded_text,
                    tokenize='unicode61'
                );
                INSERT INTO kv_meta (key, value) VALUES ('schema_version', '8');
                INSERT INTO users (uid, display_name, zalo_name, avatar, is_friend, updated_at)
                    VALUES ('u1', 'Alice', 'alice_z', 'https://a.jpg', 1, 1000);
                INSERT INTO conversations (thread_id, thread_type, title, avatar, updated_at)
                    VALUES ('g1', 1, 'Team', 'https://g.jpg', 1000);
                ",
            )
            .expect("seed v8 db");
        }

        {
            let db = ZaloDb::open(&db_file).expect("migrate v8 to v9");
            assert_eq!(
                db.get_kv("schema_version").unwrap().as_deref(),
                Some(CURRENT_SCHEMA_VERSION)
            );

            let u1 = db.get_user("u1").unwrap().expect("u1 preserved");
            assert_eq!(u1.account_type, 0);
            assert_eq!(u1.oa_info_json, "");
            assert_eq!(u1.biz_pkg_json, "");

            let mut oa_user = sample_user("oa1", "Zalo OA", false);
            oa_user.account_type = 2;
            oa_user.oa_info_json = r#"{"verified":true}"#.to_string();
            oa_user.biz_pkg_json = r#"{"pkg":1}"#.to_string();
            db.upsert_users(&[oa_user]).unwrap();

            // Partial upsert must preserve non-empty OA/biz JSON and MAX(account_type).
            db.upsert_users(&[sample_user("oa1", "Zalo OA Renamed", false)])
                .unwrap();
            let got_oa = db.get_user("oa1").unwrap().unwrap();
            assert_eq!(got_oa.display_name, "Zalo OA Renamed");
            assert_eq!(got_oa.account_type, 2);
            assert_eq!(got_oa.oa_info_json, r#"{"verified":true}"#);
            assert_eq!(got_oa.biz_pkg_json, r#"{"pkg":1}"#);

            let conv = db.get_conversation("g1", thread_type::GROUP).unwrap().unwrap();
            assert_eq!(conv.last_msg_sender_uid, "");

            db.upsert_conversation(&DbConversation {
                thread_id: "g1".to_string(),
                thread_type: thread_type::GROUP,
                title: "Team".to_string(),
                last_msg_sender_uid: "u_sender_1".to_string(),
                updated_at: 2000,
                ..Default::default()
            })
            .unwrap();
            // Upsert with empty last_msg_sender_uid preserves existing non-empty value.
            db.upsert_conversation(&DbConversation {
                thread_id: "g1".to_string(),
                thread_type: thread_type::GROUP,
                title: "Team Updated".to_string(),
                updated_at: 3000,
                ..Default::default()
            })
            .unwrap();
            let conv2 = db.get_conversation("g1", thread_type::GROUP).unwrap().unwrap();
            assert_eq!(conv2.last_msg_sender_uid, "u_sender_1");

            // refresh_conversation_last_preview updates last_msg_sender_uid from newest message.
            let mut msg = sample_msg("gc1", "gm1", 5000, "Hello team");
            msg.thread_id = "g1".to_string();
            msg.thread_type = thread_type::GROUP;
            msg.uid_from = "u_sender_2".to_string();
            db.upsert_message(&msg).unwrap();
            db.refresh_conversation_last_preview("g1", thread_type::GROUP)
                .unwrap();
            let conv3 = db.get_conversation("g1", thread_type::GROUP).unwrap().unwrap();
            assert_eq!(conv3.last_msg_sender_uid, "u_sender_2");
        }

        {
            let db = ZaloDb::open(&db_file).expect("reopen v9 idempotently");
            assert_eq!(
                db.get_kv("schema_version").unwrap().as_deref(),
                Some(CURRENT_SCHEMA_VERSION)
            );
            db.set_kv("schema_version", "99").unwrap();
        }
        {
            let db = ZaloDb::open(&db_file).expect("reopen higher version without downgrading");
            assert_eq!(db.get_kv("schema_version").unwrap().as_deref(), Some("99"));
        }

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn upsert_user_lookup_preserve_friendship_keeps_friend_and_phone() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        let mut friend = sample_user("u1", "Alice", true);
        friend.phone = "0909123456".to_string();
        friend.cover = "https://cdn.example/c1.jpg".to_string();
        friend.sdob = "1999-01-01".to_string();
        friend.account_type = 1;
        db.upsert_users(&[friend]).unwrap();

        // Lookup payload from ResolveZaloUriTarget typically has is_friend=false and empty phone.
        let lookup = DbUser {
            uid: "u1".to_string(),
            display_name: "Alice Pro".to_string(),
            avatar: "https://cdn.example/new_avt.jpg".to_string(),
            phone: String::new(),
            is_friend: false,
            oa_info_json: r#"{"oa":"info"}"#.to_string(),
            biz_pkg_json: r#"{"tier":"pro"}"#.to_string(),
            updated_at: 2_000,
            ..Default::default()
        };
        db.upsert_user_lookup_preserve_friendship(&lookup).unwrap();

        let after = db.get_user("u1").unwrap().unwrap();
        assert!(after.is_friend);
        assert_eq!(after.display_name, "Alice Pro");
        assert_eq!(after.avatar, "https://cdn.example/new_avt.jpg");
        assert_eq!(after.phone, "0909123456");
        assert_eq!(after.cover, "https://cdn.example/c1.jpg");
        assert_eq!(after.sdob, "1999-01-01");
        assert_eq!(after.account_type, 1);
        assert_eq!(after.oa_info_json, r#"{"oa":"info"}"#);
        assert_eq!(after.biz_pkg_json, r#"{"tier":"pro"}"#);

        // New non-friend lookup inserts cleanly.
        let stranger = DbUser {
            uid: "u2".to_string(),
            display_name: "Stranger".to_string(),
            phone: "0988000111".to_string(),
            is_friend: false,
            updated_at: 3_000,
            ..Default::default()
        };
        db.upsert_user_lookup_preserve_friendship(&stranger).unwrap();
        let u2 = db.get_user("u2").unwrap().unwrap();
        assert!(!u2.is_friend);
        assert_eq!(u2.phone, "0988000111");
    }

    #[test]
    fn message_dedup_sending_recovery_and_delivery_failed_transitions() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        // 1. SENDING (0) -> DELIVERY_FAILED (-1) via upsert; SENT (1) does not regress to -1.
        let mut sending = sample_msg("cli-fail", "", 100, "Will fail");
        sending.delivery_state = delivery_state::SENDING;
        db.upsert_message(&sending).unwrap();

        let mut failed = sending.clone();
        failed.delivery_state = delivery_state::FAILED;
        db.upsert_message(&failed).unwrap();
        assert_eq!(
            db.get_message("u1", thread_type::USER, "", "cli-fail")
                .unwrap()
                .unwrap()
                .delivery_state,
            delivery_state::FAILED
        );

        let mut sent = sample_msg("cli-sent", "m-sent", 110, "Already sent");
        sent.delivery_state = delivery_state::SENT;
        db.upsert_message(&sent).unwrap();
        let mut regressed = sent.clone();
        regressed.delivery_state = delivery_state::FAILED;
        db.upsert_message(&regressed).unwrap();
        assert_eq!(
            db.get_message("u1", thread_type::USER, "m-sent", "")
                .unwrap()
                .unwrap()
                .delivery_state,
            delivery_state::SENT
        );

        // 2. mark_orphaned_sending_messages_failed marks remaining SENDING=0 rows as -1.
        let mut orphan1 = sample_msg("cli-o1", "", 120, "Orphan 1");
        orphan1.delivery_state = delivery_state::SENDING;
        let mut orphan2 = sample_msg("cli-o2", "", 130, "Orphan 2");
        orphan2.delivery_state = delivery_state::SENDING;
        db.upsert_messages_batch(&[orphan1, orphan2]).unwrap();
        assert_eq!(db.mark_orphaned_sending_messages_failed().unwrap(), 2);
        assert_eq!(db.mark_orphaned_sending_messages_failed().unwrap(), 0);
        assert_eq!(
            db.get_message("u1", thread_type::USER, "", "cli-o1")
                .unwrap()
                .unwrap()
                .delivery_state,
            delivery_state::FAILED
        );

        // 3. cli_msg_id == "0" normalizes to synthetic msg_{msg_id} without collisions.
        let m_zero_1 = sample_msg("0", "g-901", 200, "Zero cli 1");
        let m_zero_2 = sample_msg("0", "g-902", 210, "Zero cli 2");
        db.upsert_messages_batch(&[m_zero_1, m_zero_2]).unwrap();
        let got_z1 = db.get_message("u1", thread_type::USER, "g-901", "").unwrap().unwrap();
        let got_z2 = db.get_message("u1", thread_type::USER, "g-902", "").unwrap().unwrap();
        assert_eq!(got_z1.cli_msg_id, "msg_g-901");
        assert_eq!(got_z2.cli_msg_id, "msg_g-902");

        // 4. Non-synthetic cli_msg_id deduplicates by existing msg_id without duplicate rows or FTS keys.
        let m_orig = sample_msg("cli-orig", "g-950", 300, "Tin nhan goc");
        db.upsert_message(&m_orig).unwrap();
        let m_dup = sample_msg("cli-different", "g-950", 301, "Tin nhan cap nhat");
        db.upsert_message(&m_dup).unwrap();

        let all_msgs = db.get_messages("u1", thread_type::USER, 50, None).unwrap();
        let g950_rows: Vec<&DbMessage> = all_msgs.iter().filter(|m| m.msg_id == "g-950").collect();
        assert_eq!(g950_rows.len(), 1);
        assert_eq!(g950_rows[0].cli_msg_id, "cli-orig");
        assert_eq!(g950_rows[0].content_text, "Tin nhan cap nhat");

        let conn = db.lock().unwrap();
        let fts_key_count: i64 = conn
            .query_row(
                "SELECT COUNT(1) FROM messages_fts WHERE msg_key = 'u1:0:cli-orig'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(fts_key_count, 1);
    }

    #[test]
    fn unified_my_documents_advanced_media_ttl_purge_and_url_lookup() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        db.upsert_conversation(&DbConversation {
            thread_id: "u_vis".to_string(),
            thread_type: thread_type::USER,
            title: "Visible 1-1".to_string(),
            is_hidden: false,
            unread_count: 2,
            ..Default::default()
        })
        .unwrap();
        db.upsert_conversation(&DbConversation {
            thread_id: "u_hid".to_string(),
            thread_type: thread_type::USER,
            title: "Hidden 1-1".to_string(),
            is_hidden: true,
            unread_count: 3,
            unread_mentions: 1,
            ..Default::default()
        })
        .unwrap();

        // Cache entry + overlapping message entry + 1:1 message-only entries + hidden entry.
        db.upsert_media_store_items(&[
            DbMediaStoreItem {
                thread_id: "u_vis".to_string(),
                thread_type: thread_type::USER,
                item_id: "cache_file_1".to_string(),
                media_type: "file".to_string(),
                url: "https://cdn.zalo.me/file_shared.pdf".to_string(),
                title: "Shared_Report.pdf".to_string(),
                ts: 1_000,
                ..Default::default()
            },
            DbMediaStoreItem {
                thread_id: "u_hid".to_string(),
                thread_type: thread_type::USER,
                item_id: "cache_hid_1".to_string(),
                media_type: "file".to_string(),
                url: "https://cdn.zalo.me/hidden_secret.pdf".to_string(),
                title: "Secret_Report.pdf".to_string(),
                ts: 5_000,
                ..Default::default()
            },
        ])
        .unwrap();

        let mut msg_dup_file = sample_msg("cm1", "m_file_dup", 1_000, "[Tệp]");
        msg_dup_file.thread_id = "u_vis".to_string();
        msg_dup_file.msg_type = "share.file".to_string();
        msg_dup_file.content_json =
            r#"{"title":"Shared_Report.pdf","href":"https://cdn.zalo.me/file_shared.pdf"}"#
                .to_string();

        let mut msg_photo = sample_msg("cm2", "m_photo_1", 2_000, "[Hình ảnh]");
        msg_photo.thread_id = "u_vis".to_string();
        msg_photo.msg_type = "chat.photo".to_string();
        msg_photo.content_json =
            r#"{"title":"Anh du lich","params":"{\"hd\":\"https://cdn.zalo.me/photo_1_hd.jpg\",\"width\":1200,\"height\":800}"}"#
                .to_string();
        msg_photo.is_starred = true;

        let mut msg_voice = sample_msg("cm3", "m_voice_1", 3_000, "[Tin nhắn thoại]");
        msg_voice.thread_id = "u_vis".to_string();
        msg_voice.msg_type = "chat.voice".to_string();
        msg_voice.content_json =
            r#"{"params":"{\"voiceUrl\":\"https://cdn.zalo.me/voice_1.m4a\",\"duration\":4500}"}"#
                .to_string();

        let mut msg_hidden_photo = sample_msg("cm4", "m_hid_photo", 4_000, "[Hình ảnh]");
        msg_hidden_photo.thread_id = "u_hid".to_string();
        msg_hidden_photo.msg_type = "chat.photo".to_string();
        msg_hidden_photo.content_json =
            r#"{"href":"https://cdn.zalo.me/hidden_photo.jpg","title":"Hidden pic"}"#.to_string();
        msg_hidden_photo.is_starred = true;

        db.upsert_messages_batch(&[msg_dup_file, msg_photo, msg_voice, msg_hidden_photo])
            .unwrap();

        // search_media_store_global_advanced date filtering
        let ranged = db
            .search_media_store_global_advanced("", None, Some(500), Some(2_000), false, 10)
            .unwrap();
        assert_eq!(ranged.len(), 1);
        assert_eq!(ranged[0].item_id, "cache_file_1");

        // search_my_documents_unified with empty query, exclude_hidden = true, deduplicates file_shared.pdf
        let unified_visible = db
            .search_my_documents_unified("", None, true, 10)
            .unwrap();
        let vis_urls: Vec<&str> = unified_visible.iter().map(|i| i.url.as_str()).collect();
        assert_eq!(
            vis_urls,
            vec![
                "https://cdn.zalo.me/voice_1.m4a",
                "https://cdn.zalo.me/photo_1_hd.jpg",
                "https://cdn.zalo.me/file_shared.pdf",
            ]
        );
        assert_eq!(unified_visible[1].width, 1200);
        assert_eq!(unified_visible[2].item_id, "cache_file_1");

        // exclude_hidden = false includes hidden thread cache + messages.
        let unified_all = db
            .search_my_documents_unified("", None, false, 10)
            .unwrap();
        assert_eq!(unified_all.len(), 5);

        // Starred messages filtered
        assert_eq!(db.list_starred_messages(10).unwrap().len(), 2);
        let starred_visible = db.list_starred_messages_filtered(true, 10).unwrap();
        assert_eq!(starred_visible.len(), 1);
        assert_eq!(starred_visible[0].msg_id, "m_photo_1");

        // mark_all_conversations_read_filtered skips hidden
        let cleared_visible = db.mark_all_conversations_read_filtered(true).unwrap();
        assert_eq!(cleared_visible, vec![("u_vis".to_string(), thread_type::USER)]);
        assert_eq!(
            db.get_conversation("u_vis", thread_type::USER)
                .unwrap()
                .unwrap()
                .unread_count,
            0
        );
        let hid_conv = db.get_conversation("u_hid", thread_type::USER).unwrap().unwrap();
        assert_eq!(hid_conv.unread_count, 3);
        assert_eq!(hid_conv.unread_mentions, 1);

        // find_message_by_url_global (with underscores in URL)
        let found = db
            .find_message_by_url_global("https://cdn.zalo.me/photo_1_hd.jpg")
            .unwrap()
            .expect("url found");
        assert_eq!(found.msg_id, "m_photo_1");
        assert!(
            db.find_message_by_url_global("https://cdn.zalo.me/nonexistent.jpg")
                .unwrap()
                .is_none()
        );

        // TTL purge deletes corresponding media_store_cache entries by item_id and URL
        let mut ttl_msg = sample_msg("cm_ttl", "m_ttl_media", 6_000, "[Hình ảnh]");
        ttl_msg.thread_id = "u_vis".to_string();
        ttl_msg.msg_type = "chat.photo".to_string();
        ttl_msg.content_json = r#"{"href":"https://cdn.zalo.me/ttl_pic.jpg"}"#.to_string();
        ttl_msg.ttl = 1_000;
        db.upsert_message(&ttl_msg).unwrap();
        db.upsert_media_store_items(&[DbMediaStoreItem {
            thread_id: "u_vis".to_string(),
            thread_type: thread_type::USER,
            item_id: "media_store_random_id".to_string(),
            media_type: "photo".to_string(),
            url: "https://cdn.zalo.me/ttl_pic.jpg".to_string(),
            ts: 6_000,
            ..Default::default()
        }])
        .unwrap();

        let purged = db.purge_expired_ttl_messages(7_000).unwrap();
        assert_eq!(
            purged,
            vec![("u_vis".to_string(), thread_type::USER, "m_ttl_media".to_string())]
        );
        let remaining_vis_cache = db.list_media_store_items("u_vis", thread_type::USER).unwrap();
        assert!(remaining_vis_cache
            .iter()
            .all(|i| i.url != "https://cdn.zalo.me/ttl_pic.jpg"));
    }

    #[test]
    fn delete_voice_transcript_and_message_translation_remove_only_target_key() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        db.upsert_voice_transcript("u1:0:c1", "Xin chao").unwrap();
        db.upsert_voice_transcript("u1:0:c2", "Tam biet").unwrap();
        db.upsert_message_translation("u1:0:c1", "en", "Hello").unwrap();
        db.upsert_message_translation("u1:0:c1", "ja", "Konnichiwa")
            .unwrap();
        db.upsert_message_translation("u1:0:c2", "en", "Goodbye")
            .unwrap();

        db.delete_voice_transcript("u1:0:c1").unwrap();
        let transcripts = db.load_all_voice_transcripts().unwrap();
        assert!(!transcripts.contains_key("u1:0:c1"));
        assert_eq!(transcripts.get("u1:0:c2").map(String::as_str), Some("Tam biet"));

        db.delete_message_translation("u1:0:c1").unwrap();
        let translations = db.load_all_message_translations().unwrap();
        assert!(!translations.contains_key(&("u1:0:c1".to_string(), "en".to_string())));
        assert!(!translations.contains_key(&("u1:0:c1".to_string(), "ja".to_string())));
        assert_eq!(
            translations
                .get(&("u1:0:c2".to_string(), "en".to_string()))
                .map(String::as_str),
            Some("Goodbye")
        );
    }

    #[test]
    fn classify_thread_media_msg_handles_recommened_and_recommender_variants() {
        for action in [
            "recommened.user",
            "recommender.user",
            "recommened.group",
            "recommender.group",
            "recommened.sticker",
        ] {
            let mut msg = sample_msg("c1", "m1", 100, "");
            msg.msg_type = "chat.recommended".to_string();
            msg.content_json = format!(
                r#"{{"action":"{action}","title":"Card","href":"https://zalo.me/g/1"}}"#
            );
            assert_eq!(
                classify_thread_media_msg(&msg),
                None,
                "action {action} must not be classified as link"
            );
        }

        let mut rec_link = sample_msg("c2", "m2", 200, "");
        rec_link.msg_type = "chat.recommended".to_string();
        rec_link.content_json =
            r#"{"action":"recommened.link","href":"https://example.com/article"}"#.to_string();
        assert_eq!(classify_thread_media_msg(&rec_link), Some("link"));
    }

    #[test]
    fn summarize_message_preview_covers_new_wire_types_and_strips_placeholder() {
        let mut rec_user = sample_msg("r_u", "mr_u", 100, "sendbubblemessage");
        rec_user.msg_type = "chat.recommended".to_string();
        rec_user.content_json =
            r#"{"action":"recommened.user","params":"{\"dName\":\"Bảo Anh\"}"}"#.to_string();
        assert_eq!(summarize_message_preview(&rec_user), "[Danh thiếp] Bảo Anh");

        let mut rec_group = sample_msg("r_g", "mr_g", 101, "sendbubblemessage");
        rec_group.msg_type = "chat.recommended".to_string();
        rec_group.content_json =
            r#"{"action":"recommened.group","params":"{\"groupName\":\"Dev Rust\"}"}"#.to_string();
        assert_eq!(summarize_message_preview(&rec_group), "[Nhóm] Dev Rust");

        for (action, expected) in [
            ("call", "[Cuộc gọi]"),
            ("groupcall", "Cuộc gọi nhóm"),
            ("missgroupcall", "Cuộc gọi nhóm nhỡ"),
        ] {
            let mut rec_call = sample_msg("r_c", "mr_c", 102, "sendbubblemessage");
            rec_call.msg_type = "chat.recommended".to_string();
            rec_call.content_json = format!(r#"{{"action":"{action}"}}"#);
            assert_eq!(summarize_message_preview(&rec_call), expected);
        }

        let mut rec_miniapp = sample_msg("r_m", "mr_m", 103, "");
        rec_miniapp.msg_type = "chat.recommended".to_string();
        rec_miniapp.content_json =
            r#"{"action":"recommened.miniapp","params":"{\"title\":\"Đặt vé\"}"}"#.to_string();
        assert_eq!(summarize_message_preview(&rec_miniapp), "[Mini App] Đặt vé");

        let mut rec_prod = sample_msg("r_p", "mr_p", 104, "");
        rec_prod.msg_type = "chat.recommended".to_string();
        rec_prod.content_json =
            r#"{"action":"recommened.product","title":"Bàn phím cơ"}"#.to_string();
        assert_eq!(summarize_message_preview(&rec_prod), "[Sản phẩm] Bàn phím cơ");

        let mut rec_sticker = sample_msg("r_s", "mr_s", 105, "sendbubblemessage");
        rec_sticker.msg_type = "chat.recommended".to_string();
        rec_sticker.content_json = r#"{"action":"recommened.sticker"}"#.to_string();
        assert_eq!(summarize_message_preview(&rec_sticker), "[Sticker]");

        let mut rec_url = sample_msg("r_l", "mr_l", 106, "sendbubblemessage");
        rec_url.msg_type = "chat.recommended".to_string();
        rec_url.content_json = r#"{"href":"https://rust-lang.org"}"#.to_string();
        assert_eq!(
            summarize_message_preview(&rec_url),
            "[Liên kết] https://rust-lang.org"
        );

        let placeholder_plain = sample_msg("p_sb", "mp_sb", 107, "sendbubblemessage");
        assert_eq!(summarize_message_preview(&placeholder_plain), "");

        let mut bank = sample_msg("b1", "mb1", 108, "sendbubblemessage");
        bank.msg_type = "chat.bank".to_string();
        bank.content_json =
            r#"{"params":"{\"bankName\":\"Vietcombank\",\"holderName\":\"NGUYEN VAN A\"}"}"#
                .to_string();
        assert_eq!(summarize_message_preview(&bank), "Vietcombank");

        let mut bank_empty = sample_msg("b2", "mb2", 109, "");
        bank_empty.msg_type = "chat.transfer".to_string();
        bank_empty.content_json = "{}".to_string();
        assert_eq!(summarize_message_preview(&bank_empty), "[Thẻ ngân hàng]");

        let mut oa = sample_msg("oa1", "moa1", 110, "sendbubblemessage");
        oa.msg_type = "oa.promotion".to_string();
        oa.content_json = r#"{"title":"Ưu đãi cuối tuần"}"#.to_string();
        assert_eq!(summarize_message_preview(&oa), "Ưu đãi cuối tuần");

        let mut oa_empty = sample_msg("oa2", "moa2", 111, "");
        oa_empty.msg_type = "oa.article".to_string();
        oa_empty.content_json = "{}".to_string();
        assert_eq!(summarize_message_preview(&oa_empty), "[Tin nhắn OA]");

        for call_mt in ["call.video", "voip.audio", "chat.call", "group.call"] {
            let mut call_msg = sample_msg("c_call", "m_call", 112, "");
            call_msg.msg_type = call_mt.to_string();
            assert_eq!(summarize_message_preview(&call_msg), "[Cuộc gọi]");
        }

        let mut zinstant = sample_msg("z1", "mz1", 113, "sendbubblemessage");
        zinstant.msg_type = "zinstant".to_string();
        zinstant.content_json = r#"{"title":"Xác nhận đơn"}"#.to_string();
        assert_eq!(summarize_message_preview(&zinstant), "Xác nhận đơn");

        let mut zinstant_empty = sample_msg("z2", "mz2", 114, "");
        zinstant_empty.msg_type = "chat.zinstant".to_string();
        zinstant_empty.content_json = "{}".to_string();
        assert_eq!(summarize_message_preview(&zinstant_empty), "[Thẻ tương tác]");

        let mut chat_poll = sample_msg("cp1", "mcp1", 115, "");
        chat_poll.msg_type = "chat.poll".to_string();
        chat_poll.content_json = r#"{"question":"Họp lúc mấy giờ?"}"#.to_string();
        assert_eq!(
            summarize_message_preview(&chat_poll),
            "[Bình chọn] Họp lúc mấy giờ?"
        );

        let mut group_ev = sample_msg("ge1", "mge1", 116, "");
        group_ev.msg_type = "chat.group.event".to_string();
        group_ev.content_json = r#"{"description":"Đã đổi tên nhóm"}"#.to_string();
        assert_eq!(summarize_message_preview(&group_ev), "Đã đổi tên nhóm");

        let mut todo = sample_msg("td1", "mtd1", 117, "");
        todo.msg_type = "chat.todo".to_string();
        todo.content_json = r#"{"params":"{\"title\":\"Nộp báo cáo\"}"}"#.to_string();
        assert_eq!(summarize_message_preview(&todo), "[Công việc] Nộp báo cáo");

        let mut reminder = sample_msg("rm1", "mrm1", 118, "");
        reminder.msg_type = "chat.reminder".to_string();
        reminder.content_json = r#"{"title":"Họp sprint"}"#.to_string();
        assert_eq!(summarize_message_preview(&reminder), "[Nhắc hẹn] Họp sprint");

        let mut undo = sample_msg("u1", "mu1", 119, "");
        undo.msg_type = "chat.undo".to_string();
        assert_eq!(summarize_message_preview(&undo), "Tin nhắn đã được thu hồi");

        let mut del = sample_msg("d1", "md1", 120, "");
        del.msg_type = "chat.delete.everyone".to_string();
        assert_eq!(summarize_message_preview(&del), "[Tin nhắn đã bị xóa]");

        let mut e2ee = sample_msg("e21", "me21", 121, "");
        e2ee.msg_type = "chat.e2ee".to_string();
        assert_eq!(
            summarize_message_preview(&e2ee),
            "[Tin nhắn mã hóa đầu cuối]"
        );

        let mut list_act = sample_msg("la1", "mla1", 122, "");
        list_act.msg_type = "chat.list.action".to_string();
        list_act.content_json = "{}".to_string();
        assert_eq!(summarize_message_preview(&list_act), "[Cập nhật]");

        let mut web = sample_msg("w1", "mw1", 123, "");
        web.msg_type = "webcontent".to_string();
        web.content_json = r#"{"title":"Bài viết mới"}"#.to_string();
        assert_eq!(summarize_message_preview(&web), "Bài viết mới");

        let mut mini = sample_msg("ma1", "mma1", 124, "");
        mini.msg_type = "chat.miniapp".to_string();
        mini.content_json = "{}".to_string();
        assert_eq!(summarize_message_preview(&mini), "[Mini App]");

        let mut cat = sample_msg("ct1", "mct1", 125, "");
        cat.msg_type = "chat.catalog".to_string();
        cat.content_json = r#"{"name":"Áo thun"}"#.to_string();
        assert_eq!(summarize_message_preview(&cat), "Áo thun");
    }

    #[test]
    fn list_failed_messages_and_list_messages_after_cursor_paginate_correctly() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let mut f_old = sample_msg("cf1", "mf1", 100, "fail 1");
        f_old.delivery_state = delivery_state::FAILED;
        let mut f_same_ts_1 = sample_msg("cf2", "mf2", 200, "fail 2a");
        f_same_ts_1.delivery_state = delivery_state::FAILED;
        let mut f_same_ts_2 = sample_msg("cf3", "mf3", 200, "fail 2b");
        f_same_ts_2.delivery_state = delivery_state::FAILED;
        let mut f_recalled = sample_msg("cf4", "mf4", 50, "recalled fail");
        f_recalled.delivery_state = delivery_state::FAILED;
        f_recalled.is_recalled = true;
        let mut f_deleted = sample_msg("cf5", "mf5", 60, "deleted fail");
        f_deleted.delivery_state = delivery_state::FAILED;
        f_deleted.is_deleted = true;
        let mut sending = sample_msg("cs1", "ms1", 150, "sending");
        sending.delivery_state = delivery_state::SENDING;
        let ok_msg = sample_msg("co1", "mo1", 300, "sent ok");

        db.upsert_messages_batch(&[
            ok_msg,
            f_same_ts_1,
            f_recalled,
            sending,
            f_old,
            f_deleted,
            f_same_ts_2,
        ])
        .unwrap();

        let failed = db.list_failed_messages(10).unwrap();
        let failed_ids: Vec<&str> = failed.iter().map(|m| m.cli_msg_id.as_str()).collect();
        assert_eq!(failed_ids, vec!["cf1", "cf2", "cf3"]);

        let clamped_one = db.list_failed_messages(0).unwrap();
        assert_eq!(clamped_one.len(), 1);
        assert_eq!(clamped_one[0].cli_msg_id, "cf1");

        // Forward pagination after (ts = 200, id of cf2)
        let cf2_row = db
            .get_message("u1", thread_type::USER, "mf2", "cf2")
            .unwrap()
            .unwrap();
        let after = db
            .list_messages_after_cursor("u1", thread_type::USER, cf2_row.ts, cf2_row.id, 10)
            .unwrap();
        let after_ids: Vec<&str> = after.iter().map(|m| m.cli_msg_id.as_str()).collect();
        assert_eq!(after_ids, vec!["cf3", "co1"]);

        let cf1_row = db
            .get_message("u1", thread_type::USER, "mf1", "cf1")
            .unwrap()
            .unwrap();
        let after_limited = db
            .list_messages_after_cursor("u1", thread_type::USER, cf1_row.ts, cf1_row.id, 2)
            .unwrap();
        let after_limited_ids: Vec<&str> =
            after_limited.iter().map(|m| m.cli_msg_id.as_str()).collect();
        assert_eq!(after_limited_ids, vec!["cs1", "cf2"]);
    }

    #[test]
    fn replace_board_reminders_only_preserves_topics_and_pinned_items() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let topic = DbBoardItem {
            id: "topic_1".to_string(),
            thread_id: "g1".to_string(),
            thread_type: thread_type::GROUP,
            board_type: 2,
            title: "Quy định nhóm".to_string(),
            is_pinned: true,
            updated_at: 100,
            ..Default::default()
        };
        let pinned_note = DbBoardItem {
            id: "pinned_1".to_string(),
            thread_id: "g1".to_string(),
            thread_type: thread_type::GROUP,
            board_type: 1,
            title: "Ghim quan trọng".to_string(),
            is_pinned: true,
            updated_at: 150,
            ..Default::default()
        };
        let old_reminder = DbBoardItem {
            id: "rem_old".to_string(),
            thread_id: "g1".to_string(),
            thread_type: thread_type::GROUP,
            board_type: 1,
            title: "Nhắc hẹn cũ".to_string(),
            start_time: 5_000,
            is_pinned: false,
            updated_at: 200,
            ..Default::default()
        };
        let other_thread_rem = DbBoardItem {
            id: "rem_other".to_string(),
            thread_id: "g2".to_string(),
            thread_type: thread_type::GROUP,
            board_type: 1,
            title: "Nhắc nhóm khác".to_string(),
            is_pinned: false,
            updated_at: 200,
            ..Default::default()
        };

        db.replace_board_items(
            "g1",
            thread_type::GROUP,
            &[topic.clone(), pinned_note.clone(), old_reminder],
        )
        .unwrap();
        db.replace_board_items("g2", thread_type::GROUP, std::slice::from_ref(&other_thread_rem))
            .unwrap();

        let new_reminder = DbBoardItem {
            id: "rem_new".to_string(),
            thread_id: "g1".to_string(),
            thread_type: thread_type::GROUP,
            board_type: 1,
            title: "Nhắc hẹn mới".to_string(),
            start_time: 9_000,
            is_pinned: false,
            updated_at: 300,
            ..Default::default()
        };
        db.replace_board_reminders_only(
            "g1",
            thread_type::GROUP,
            std::slice::from_ref(&new_reminder),
        )
        .unwrap();

        let items = db.list_board_items("g1", thread_type::GROUP).unwrap();
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, vec!["pinned_1", "topic_1", "rem_new"]);
        assert_eq!(
            db.list_board_items("g2", thread_type::GROUP).unwrap(),
            vec![other_thread_rem]
        );
    }

    #[test]
    fn get_storage_breakdown_by_thread_aggregates_and_orders_descending() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let mut u1_m1 = sample_msg("s1", "ms1", 100, "hello");
        u1_m1.thread_id = "u1".to_string();
        let mut u1_m2 = sample_msg("s2", "ms2", 200, "file");
        u1_m2.thread_id = "u1".to_string();
        u1_m2.msg_type = "share.file".to_string();
        u1_m2.content_json = r#"{"title":"a.zip","params":"{\"fileSize\":1000}"}"#.to_string();

        let mut u2_m1 = sample_msg("s3", "ms3", 100, "photo");
        u2_m1.thread_id = "u2".to_string();
        u2_m1.msg_type = "chat.photo".to_string();
        u2_m1.content_json = r#"{"params":"{\"fileSize\":5000}"}"#.to_string();

        let mut u2_deleted = sample_msg("s4", "ms4", 150, "deleted");
        u2_deleted.thread_id = "u2".to_string();
        u2_deleted.is_deleted = true;

        db.upsert_messages_batch(&[u1_m1, u1_m2, u2_m1, u2_deleted])
            .unwrap();

        // u2 media_store_cache entry matches ms3 (deduplicated against message fileSize)
        db.upsert_media_store_items(&[
            DbMediaStoreItem {
                thread_id: "u2".to_string(),
                thread_type: thread_type::USER,
                item_id: "ms3".to_string(),
                media_type: "photo".to_string(),
                file_size: 5_000,
                ts: 100,
                ..Default::default()
            },
            DbMediaStoreItem {
                thread_id: "g_only".to_string(),
                thread_type: thread_type::GROUP,
                item_id: "gm1".to_string(),
                media_type: "file".to_string(),
                file_size: 12_000,
                ts: 300,
                ..Default::default()
            },
        ])
        .unwrap();

        let breakdown = db.get_storage_breakdown_by_thread().unwrap();
        assert_eq!(breakdown.len(), 3);
        assert_eq!(breakdown[0].0, "g_only");
        assert_eq!(breakdown[0].1, thread_type::GROUP);
        assert_eq!(breakdown[0].2, 0);
        assert_eq!(breakdown[0].3, 12_000);

        assert_eq!(breakdown[1].0, "u2");
        assert_eq!(breakdown[1].2, 1);
        assert!(breakdown[1].3 >= 5_000 && breakdown[1].3 < 6_000);

        assert_eq!(breakdown[2].0, "u1");
        assert_eq!(breakdown[2].2, 2);
        assert!(breakdown[2].3 >= 1_000 && breakdown[2].3 < 2_000);
    }

    #[test]
    fn get_storage_breakdown_with_cache_dir_drops_immediately_after_deleting_cached_files() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        let cache_dir = std::env::temp_dir().join(format!(
            "zalorust_storage_breakdown_cache_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&cache_dir);
        std::fs::create_dir_all(&cache_dir).expect("create cache temp dir");

        let photo_url = "https://cdn.example.com/media/photo1.jpg";
        let thumb_url = "https://cdn.example.com/media/thumb1.jpg";
        let mut m1 = sample_msg("s_cache_1", "m_cache_1", 100, "photo");
        m1.thread_id = "u1".to_string();
        m1.msg_type = "chat.photo".to_string();
        m1.content_json = format!(
            r#"{{"url":"{photo_url}","params":"{{\"thumb\":\"{thumb_url}\",\"fileSize\":999999}}"}}"#
        );

        db.upsert_messages_batch(&[m1]).unwrap();
        db.upsert_media_store_items(&[DbMediaStoreItem {
            thread_id: "u1".to_string(),
            thread_type: thread_type::USER,
            item_id: "m_cache_1".to_string(),
            media_type: "photo".to_string(),
            url: photo_url.to_string(),
            thumb_url: thumb_url.to_string(),
            file_size: 999_999,
            ts: 100,
            ..Default::default()
        }])
        .unwrap();

        let dummy_len: usize = 2048;
        let cached_file_path = cache_dir.join(crate::media_cache::url_cache_key(photo_url));
        std::fs::write(&cached_file_path, vec![0xABu8; dummy_len]).expect("write dummy cache file");

        let before = db
            .get_storage_breakdown_by_thread_with_cache_dir(Some(&cache_dir))
            .unwrap();
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].0, "u1");
        assert_eq!(before[0].1, thread_type::USER);
        assert_eq!(before[0].2, 1);

        let before_bytes = before[0].3;
        assert!(before_bytes >= i64::try_from(dummy_len).unwrap());
        assert!(before_bytes < 999_999);

        std::fs::remove_file(&cached_file_path).expect("delete dummy cache file");

        let after = db
            .get_storage_breakdown_by_thread_with_cache_dir(Some(&cache_dir))
            .unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].0, "u1");
        assert_eq!(after[0].2, 1);
        assert_eq!(before_bytes - after[0].3, i64::try_from(dummy_len).unwrap());

        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn schema_v9_migrates_to_v10_and_preserves_higher_versions() {
        let dir = std::env::temp_dir().join(format!(
            "zalorust_v9_to_v10_migration_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db_file = dir.join("zalo.db");
        std::fs::create_dir_all(&dir).expect("create temp dir");

        {
            let conn = Connection::open(&db_file).expect("seed v9 db");
            conn.execute_batch(
                "
                CREATE TABLE users (
                    uid TEXT PRIMARY KEY,
                    display_name TEXT NOT NULL,
                    zalo_name TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    phone TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL DEFAULT '',
                    gender INTEGER NOT NULL DEFAULT 0,
                    dob INTEGER NOT NULL DEFAULT 0,
                    is_friend INTEGER NOT NULL DEFAULT 0,
                    last_action_time INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL
                );
                CREATE TABLE kv_meta (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );
                INSERT INTO kv_meta (key, value) VALUES ('schema_version', '9');
                INSERT INTO users (uid, display_name, zalo_name, avatar, updated_at)
                    VALUES ('u9', 'User Nine', 'u9_z', 'https://u9.jpg', 900);
                ",
            )
            .expect("seed v9 schema");
        }

        {
            let db = ZaloDb::open(&db_file).expect("migrate v9 to v10");
            assert_eq!(
                db.get_kv("schema_version").unwrap().as_deref(),
                Some(CURRENT_SCHEMA_VERSION)
            );
            assert_eq!(CURRENT_SCHEMA_VERSION, "12");
            assert_eq!(db.get_user("u9").unwrap().unwrap().display_name, "User Nine");

            let conn = db.lock().unwrap();
            for table in [
                "e2ee_identity",
                "e2ee_signed_prekey",
                "e2ee_prekey",
                "e2ee_session",
                "e2ee_metadata",
                "e2ee_deciphered",
                "e2ee_group_metadata",
                "e2ee_sender_key",
                "zcloud_items",
            ] {
                assert!(table_exists(&conn, table).unwrap(), "missing table {table}");
            }
            for index in [
                "idx_e2ee_prekey_reg",
                "idx_e2ee_deciphered_ts",
                "idx_e2ee_sender_key_group",
                "idx_zcloud_zkey",
                "idx_zcloud_conv_ts",
            ] {
                let exists: Option<i32> = conn
                    .query_row(
                        "SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = ?1 LIMIT 1",
                        [index],
                        |row| row.get(0),
                    )
                    .optional()
                    .unwrap();
                assert!(exists.is_some(), "missing index {index}");
            }
            drop(conn);

            db.set_kv("schema_version", "99").unwrap();
        }

        {
            let db = ZaloDb::open(&db_file).expect("reopen higher schema version");
            assert_eq!(db.get_kv("schema_version").unwrap().as_deref(), Some("99"));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn schema_v10_migrates_to_v11_and_preserves_existing_rows() {
        let dir = std::env::temp_dir().join(format!(
            "zalorust_v10_to_v11_migration_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db_file = dir.join("zalo.db");
        std::fs::create_dir_all(&dir).expect("create temp dir");

        {
            let conn = Connection::open(&db_file).expect("seed v10 db");
            conn.execute_batch(
                "
                CREATE TABLE users (
                    uid TEXT PRIMARY KEY,
                    display_name TEXT NOT NULL,
                    zalo_name TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    phone TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL DEFAULT '',
                    gender INTEGER NOT NULL DEFAULT 0,
                    dob INTEGER NOT NULL DEFAULT 0,
                    is_friend INTEGER NOT NULL DEFAULT 0,
                    last_action_time INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL
                );
                CREATE TABLE e2ee_metadata (
                    uid TEXT PRIMARY KEY,
                    devices_json TEXT NOT NULL DEFAULT '[]',
                    status INTEGER NOT NULL DEFAULT 0,
                    rqd_reinit_all INTEGER NOT NULL DEFAULT 0,
                    waiting_ack INTEGER NOT NULL DEFAULT 0,
                    e2d_err TEXT NOT NULL DEFAULT '',
                    disable_ts INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE kv_meta (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );
                INSERT INTO kv_meta (key, value) VALUES ('schema_version', '10');
                INSERT INTO users (uid, display_name, zalo_name, avatar, updated_at)
                    VALUES ('u10', 'User Ten', 'u10_z', 'https://u10.jpg', 1000);
                INSERT INTO e2ee_metadata (uid, devices_json, status)
                    VALUES ('u10', '[1]', 1);
                ",
            )
            .expect("seed v10 schema");
        }

        {
            let db = ZaloDb::open(&db_file).expect("migrate v10 to v11");
            assert_eq!(
                db.get_kv("schema_version").unwrap().as_deref(),
                Some(CURRENT_SCHEMA_VERSION)
            );
            assert_eq!(db.get_user("u10").unwrap().unwrap().display_name, "User Ten");
            assert_eq!(db.get_e2ee_metadata("u10").unwrap().unwrap().status, 1);

            let conn = db.lock().unwrap();
            assert!(table_exists(&conn, "e2ee_group_metadata").unwrap());
            assert!(table_exists(&conn, "e2ee_sender_key").unwrap());
            let idx_exists: Option<i32> = conn
                .query_row(
                    "SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = 'idx_e2ee_sender_key_group' LIMIT 1",
                    [],
                    |row| row.get(0),
                )
                .optional()
                .unwrap();
            assert!(idx_exists.is_some());
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn e2ee_group_metadata_and_sender_key_crud() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let gm2 = StoredE2eeGroupMetadata {
            group_id: "g2".to_string(),
            status: 1,
            sender_key_ready: false,
            updated_at: 200,
        };
        let gm1 = StoredE2eeGroupMetadata {
            group_id: "g1".to_string(),
            status: 2,
            sender_key_ready: true,
            updated_at: 300,
        };
        db.upsert_e2ee_group_metadata(&gm2).unwrap();
        db.upsert_e2ee_group_metadata(&gm1).unwrap();
        assert_eq!(db.get_e2ee_group_metadata("g1").unwrap(), Some(gm1.clone()));
        assert_eq!(
            db.list_e2ee_group_metadata().unwrap(),
            vec![gm1.clone(), gm2.clone()]
        );

        let gm1_updated = StoredE2eeGroupMetadata {
            sender_key_ready: false,
            updated_at: 400,
            ..gm1
        };
        db.upsert_e2ee_group_metadata(&gm1_updated).unwrap();
        assert_eq!(db.get_e2ee_group_metadata("g1").unwrap(), Some(gm1_updated));
        db.delete_e2ee_group_metadata("g2").unwrap();
        assert_eq!(db.get_e2ee_group_metadata("g2").unwrap(), None);

        db.store_e2ee_sender_key("g1", "u_b", r#"{"key":"b1"}"#)
            .unwrap();
        db.store_e2ee_sender_key("g1", "u_a", r#"{"key":"a1"}"#)
            .unwrap();
        db.store_e2ee_sender_key("g2", "u_c", r#"{"key":"c1"}"#)
            .unwrap();
        assert_eq!(
            db.load_e2ee_sender_key("g1", "u_a").unwrap().as_deref(),
            Some(r#"{"key":"a1"}"#)
        );

        db.store_e2ee_sender_key("g1", "u_a", r#"{"key":"a2"}"#)
            .unwrap();
        assert_eq!(
            db.load_e2ee_sender_key("g1", "u_a").unwrap().as_deref(),
            Some(r#"{"key":"a2"}"#)
        );

        let g1_keys = db.list_e2ee_sender_keys_for_group("g1").unwrap();
        assert_eq!(g1_keys.len(), 2);
        assert_eq!(g1_keys[0].sender_uid, "u_a");
        assert_eq!(g1_keys[0].sender_key_name, "g1::u_a");
        assert_eq!(g1_keys[0].record_json, r#"{"key":"a2"}"#);
        assert_eq!(g1_keys[1].sender_uid, "u_b");

        db.delete_e2ee_sender_key("g1", "u_a").unwrap();
        assert_eq!(db.load_e2ee_sender_key("g1", "u_a").unwrap(), None);
        assert_eq!(db.delete_e2ee_sender_keys_for_group("g1").unwrap(), 1);
        assert!(db.list_e2ee_sender_keys_for_group("g1").unwrap().is_empty());
        assert_eq!(
            db.load_e2ee_sender_key("g2", "u_c").unwrap().as_deref(),
            Some(r#"{"key":"c1"}"#)
        );
    }

    #[test]
    fn e2ee_stores_crud_roundtrip() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        // Identity upsert / get / overwrite.
        let id1 = DbE2eeIdentity {
            key_id: "self".to_string(),
            pub_key_b64: "pub_1".to_string(),
            priv_key_b64: "priv_1".to_string(),
            reg_id: 1001,
            ts: 500,
            version: 2,
        };
        db.upsert_e2ee_identity(&id1).unwrap();
        assert_eq!(db.get_e2ee_identity("self").unwrap(), Some(id1));
        let id2 = DbE2eeIdentity {
            key_id: "self".to_string(),
            pub_key_b64: "pub_2".to_string(),
            priv_key_b64: "priv_2".to_string(),
            reg_id: 1002,
            ts: 600,
            version: 3,
        };
        db.upsert_e2ee_identity(&id2).unwrap();
        assert_eq!(db.get_e2ee_identity("self").unwrap(), Some(id2));
        assert_eq!(db.get_e2ee_identity("missing").unwrap(), None);

        // Signed prekey retention: keeps at most 20 most recent rows.
        for idx in 1u32..=25u32 {
            db.upsert_e2ee_signed_prekey(&DbE2eeKeyRecord {
                key_id: idx,
                pub_key_b64: format!("spk_pub_{idx}"),
                priv_key_b64: format!("spk_priv_{idx}"),
                signature_b64: format!("sig_{idx}"),
                reg_id: 1002,
                ts: i64::from(idx) * 100,
                version: 2,
            })
            .unwrap();
        }
        for old_idx in 1u32..=5u32 {
            assert_eq!(db.get_e2ee_signed_prekey(old_idx).unwrap(), None);
        }
        for recent_idx in 6u32..=25u32 {
            let spk = db
                .get_e2ee_signed_prekey(recent_idx)
                .unwrap()
                .expect("recent signed prekey retained");
            assert_eq!(spk.signature_b64, format!("sig_{recent_idx}"));
        }

        // One-time prekeys batch upsert / get / delete.
        let prekeys = vec![
            DbE2eeKeyRecord {
                key_id: 10,
                pub_key_b64: "pk_pub_10".to_string(),
                priv_key_b64: "pk_priv_10".to_string(),
                signature_b64: String::new(),
                reg_id: 1002,
                ts: 1000,
                version: 2,
            },
            DbE2eeKeyRecord {
                key_id: 11,
                pub_key_b64: "pk_pub_11".to_string(),
                priv_key_b64: "pk_priv_11".to_string(),
                signature_b64: String::new(),
                reg_id: 1002,
                ts: 1001,
                version: 2,
            },
        ];
        db.upsert_e2ee_prekeys_batch(&prekeys).unwrap();
        assert_eq!(db.get_e2ee_prekey(10).unwrap(), Some(prekeys[0].clone()));
        db.delete_e2ee_prekey(10).unwrap();
        assert_eq!(db.get_e2ee_prekey(10).unwrap(), None);
        assert_eq!(db.get_e2ee_prekey(11).unwrap(), Some(prekeys[1].clone()));

        // Session upsert / get / delete_e2ee_sessions_for_uid prefix matching.
        db.upsert_e2ee_session("u1_dev1", r#"{"s":1}"#, 100).unwrap();
        db.upsert_e2ee_session("u1_dev2", r#"{"s":2}"#, 200).unwrap();
        db.upsert_e2ee_session("u10_dev1", r#"{"s":10}"#, 300).unwrap();
        db.upsert_e2ee_session("u_a_dev1", r#"{"s":"a"}"#, 400).unwrap();
        db.upsert_e2ee_session("uxa_dev1", r#"{"s":"x"}"#, 500).unwrap();
        assert_eq!(db.get_e2ee_session("u1_dev1").unwrap().as_deref(), Some(r#"{"s":1}"#));

        assert_eq!(db.delete_e2ee_sessions_for_uid("u1").unwrap(), 2);
        assert_eq!(db.get_e2ee_session("u1_dev1").unwrap(), None);
        assert_eq!(db.get_e2ee_session("u1_dev2").unwrap(), None);
        assert_eq!(db.get_e2ee_session("u10_dev1").unwrap().as_deref(), Some(r#"{"s":10}"#));

        // Escaped underscore in uid must not match arbitrary single character.
        assert_eq!(db.delete_e2ee_sessions_for_uid("u_a").unwrap(), 1);
        assert_eq!(db.get_e2ee_session("u_a_dev1").unwrap(), None);
        assert_eq!(db.get_e2ee_session("uxa_dev1").unwrap().as_deref(), Some(r#"{"s":"x"}"#));

        // Metadata upsert / get / list.
        let m2 = DbE2eeMetadata {
            uid: "u2".to_string(),
            devices_json: r#"[{"id":"d2"}]"#.to_string(),
            status: 1,
            rqd_reinit_all: true,
            waiting_ack: false,
            e2d_err: String::new(),
            disable_ts: 0,
        };
        let m1 = DbE2eeMetadata {
            uid: "u1".to_string(),
            devices_json: r#"[{"id":"d1"}]"#.to_string(),
            status: 2,
            rqd_reinit_all: false,
            waiting_ack: true,
            e2d_err: "err".to_string(),
            disable_ts: 12345,
        };
        db.upsert_e2ee_metadata(&m2).unwrap();
        db.upsert_e2ee_metadata(&m1).unwrap();
        assert_eq!(db.get_e2ee_metadata("u1").unwrap(), Some(m1.clone()));
        assert_eq!(db.list_e2ee_metadata().unwrap(), vec![m1, m2]);

        // Deciphered upsert / get / prune.
        db.upsert_e2ee_deciphered("mk_old", "old text", 1_000).unwrap();
        db.upsert_e2ee_deciphered("mk_edge", "edge text", 2_000).unwrap();
        db.upsert_e2ee_deciphered("mk_new", "new text", 3_000).unwrap();
        assert_eq!(
            db.get_e2ee_deciphered("mk_old").unwrap().as_deref(),
            Some("old text")
        );
        assert_eq!(db.prune_e2ee_deciphered(2_000).unwrap(), 1);
        assert_eq!(db.get_e2ee_deciphered("mk_old").unwrap(), None);
        assert_eq!(
            db.get_e2ee_deciphered("mk_edge").unwrap().as_deref(),
            Some("edge text")
        );
        assert_eq!(
            db.get_e2ee_deciphered("mk_new").unwrap().as_deref(),
            Some("new text")
        );
    }

    #[test]
    fn zcloud_items_crud_filters_sorting_and_usage() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        assert_eq!(db.get_zcloud_last_noise_id().unwrap(), None);
        assert_eq!(db.get_zcloud_local_usage().unwrap(), (0, 0));

        let item1 = DbZCloudItem {
            noise_id: "n1".to_string(),
            z_key: "zk1".to_string(),
            thread_id: "t1".to_string(),
            thread_type: thread_type::USER,
            msg_type: "chat.photo".to_string(),
            action: 1,
            action_type: 1,
            cli_msg_id: "c1".to_string(),
            glb_msg_id: "g1".to_string(),
            src_id: "u1".to_string(),
            dest_id: "t1".to_string(),
            media_size: 500,
            checksum: "cs1".to_string(),
            encrypt_info_json: "{}".to_string(),
            media_info_json: "{}".to_string(),
            msg_info_json: "{}".to_string(),
            ts: 100,
            cli_ts: 100,
        };
        let item2 = DbZCloudItem {
            noise_id: "n2".to_string(),
            z_key: "zk2".to_string(),
            thread_id: "t1".to_string(),
            thread_type: thread_type::USER,
            msg_type: "share.file".to_string(),
            media_size: 2_000,
            ts: 200,
            cli_ts: 200,
            ..item1.clone()
        };
        let item3 = DbZCloudItem {
            noise_id: "n3".to_string(),
            z_key: "zk3".to_string(),
            thread_id: "t2".to_string(),
            thread_type: thread_type::GROUP,
            msg_type: "chat.video.msg".to_string(),
            media_size: 1_200,
            ts: 300,
            cli_ts: 300,
            ..item1.clone()
        };

        db.upsert_zcloud_items(&[item1.clone(), item2.clone(), item3.clone()])
            .unwrap();
        assert_eq!(db.get_zcloud_last_noise_id().unwrap().as_deref(), Some("n3"));
        assert_eq!(db.get_zcloud_local_usage().unwrap(), (3_700, 3));

        // Filter by thread + prefix + sort_by_size.
        let t1_all = db
            .list_zcloud_items(Some("t1"), Some(thread_type::USER), None, true, true, 10)
            .unwrap();
        assert_eq!(
            t1_all.iter().map(|i| i.noise_id.as_str()).collect::<Vec<_>>(),
            vec!["n2", "n1"]
        );

        let chat_only = db
            .list_zcloud_items(None, None, Some("chat."), false, false, 10)
            .unwrap();
        assert_eq!(
            chat_only.iter().map(|i| i.noise_id.as_str()).collect::<Vec<_>>(),
            vec!["n1", "n3"]
        );

        let limited = db
            .list_zcloud_items(None, None, None, false, true, 2)
            .unwrap();
        assert_eq!(
            limited.iter().map(|i| i.noise_id.as_str()).collect::<Vec<_>>(),
            vec!["n3", "n2"]
        );

        // Delete by zkeys.
        assert_eq!(
            db.delete_zcloud_items_by_zkeys(&["zk2".to_string(), "missing".to_string()])
                .unwrap(),
            1
        );
        assert_eq!(db.get_zcloud_local_usage().unwrap(), (1_700, 2));

        // Delete for thread before max_ts_ms.
        assert_eq!(
            db.delete_zcloud_items_for_thread_before("t1", thread_type::USER, 100)
                .unwrap(),
            1
        );
        assert_eq!(db.get_zcloud_local_usage().unwrap(), (1_200, 1));

        // Clear remaining items.
        assert_eq!(db.clear_zcloud_items().unwrap(), 1);
        assert_eq!(db.get_zcloud_local_usage().unwrap(), (0, 0));
        assert_eq!(db.get_zcloud_last_noise_id().unwrap(), None);
    }

    #[test]
    fn clear_all_account_data_wipes_e2ee_and_zcloud_tables() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        db.set_kv("theme", "dark").unwrap();

        db.upsert_e2ee_identity(&DbE2eeIdentity {
            key_id: "self".to_string(),
            pub_key_b64: "p".to_string(),
            priv_key_b64: "s".to_string(),
            reg_id: 7,
            ts: 100,
            version: 2,
        })
        .unwrap();
        db.upsert_e2ee_signed_prekey(&DbE2eeKeyRecord {
            key_id: 1,
            pub_key_b64: "p".to_string(),
            priv_key_b64: "s".to_string(),
            signature_b64: "sig".to_string(),
            reg_id: 7,
            ts: 100,
            version: 2,
        })
        .unwrap();
        db.upsert_e2ee_prekeys_batch(&[DbE2eeKeyRecord {
            key_id: 2,
            pub_key_b64: "p".to_string(),
            priv_key_b64: "s".to_string(),
            signature_b64: String::new(),
            reg_id: 7,
            ts: 100,
            version: 2,
        }])
        .unwrap();
        db.upsert_e2ee_session("u1_1", "{}", 100).unwrap();
        db.upsert_e2ee_metadata(&DbE2eeMetadata {
            uid: "u1".to_string(),
            ..Default::default()
        })
        .unwrap();
        db.upsert_e2ee_deciphered("mk1", "hello", 100).unwrap();
        db.upsert_e2ee_group_metadata(&StoredE2eeGroupMetadata {
            group_id: "g1".to_string(),
            status: 1,
            sender_key_ready: true,
            updated_at: 100,
        })
        .unwrap();
        db.store_e2ee_sender_key("g1", "u1", r#"{"sk":1}"#).unwrap();
        db.upsert_zcloud_items(&[DbZCloudItem {
            noise_id: "n1".to_string(),
            z_key: "z1".to_string(),
            thread_id: "t1".to_string(),
            thread_type: thread_type::USER,
            media_size: 42,
            ts: 100,
            ..Default::default()
        }])
        .unwrap();

        db.clear_all_account_data().unwrap();

        assert_eq!(db.get_kv("theme").unwrap().as_deref(), Some("dark"));
        assert_eq!(
            db.get_kv("schema_version").unwrap().as_deref(),
            Some(CURRENT_SCHEMA_VERSION)
        );
        assert_eq!(db.get_e2ee_identity("self").unwrap(), None);
        assert_eq!(db.get_e2ee_signed_prekey(1).unwrap(), None);
        assert_eq!(db.get_e2ee_prekey(2).unwrap(), None);
        assert_eq!(db.get_e2ee_session("u1_1").unwrap(), None);
        assert!(db.list_e2ee_metadata().unwrap().is_empty());
        assert_eq!(db.get_e2ee_deciphered("mk1").unwrap(), None);
        assert!(db.list_e2ee_group_metadata().unwrap().is_empty());
        assert!(db.list_e2ee_sender_keys_for_group("g1").unwrap().is_empty());
        assert_eq!(db.get_zcloud_local_usage().unwrap(), (0, 0));
    }

    #[test]
    fn zcloud_noise_id_crud_and_cursor_persistence() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let item1 = DbZCloudItem {
            noise_id: "noise_1".to_string(),
            z_key: "zk_1".to_string(),
            thread_id: "t1".to_string(),
            thread_type: thread_type::USER,
            msg_type: "chat.photo".to_string(),
            media_size: 1_024,
            ts: 100,
            cli_ts: 100,
            ..Default::default()
        };
        let item2 = DbZCloudItem {
            noise_id: "noise_2".to_string(),
            z_key: "zk_2".to_string(),
            ts: 200,
            cli_ts: 200,
            ..item1.clone()
        };
        let item3 = DbZCloudItem {
            noise_id: "noise_3".to_string(),
            z_key: "zk_3".to_string(),
            ts: 300,
            cli_ts: 300,
            ..item1.clone()
        };
        db.upsert_zcloud_items(&[item1.clone(), item2.clone(), item3.clone()])
            .unwrap();

        assert_eq!(db.get_zcloud_item_by_noise_id("noise_2").unwrap(), Some(item2));
        assert_eq!(db.get_zcloud_item_by_noise_id(" noise_1 ").unwrap(), Some(item1));
        assert_eq!(db.get_zcloud_item_by_noise_id("missing").unwrap(), None);
        assert_eq!(db.get_zcloud_item_by_noise_id("   ").unwrap(), None);

        assert_eq!(db.delete_zcloud_items_by_noise_ids(&[]).unwrap(), 0);
        assert_eq!(
            db.delete_zcloud_items_by_noise_ids(&["   ".to_string()]).unwrap(),
            0
        );
        assert_eq!(
            db.delete_zcloud_items_by_noise_ids(&[
                "noise_1".to_string(),
                "noise_3".to_string(),
                "missing".to_string(),
            ])
            .unwrap(),
            2
        );
        assert_eq!(db.get_zcloud_item_by_noise_id("noise_1").unwrap(), None);
        assert_eq!(db.get_zcloud_item_by_noise_id("noise_3").unwrap(), None);
        assert!(db.get_zcloud_item_by_noise_id("noise_2").unwrap().is_some());

        assert_eq!(db.get_zcloud_cursor("sync_queue").unwrap(), None);
        assert_eq!(db.get_zcloud_cursor("   ").unwrap(), None);
        db.set_zcloud_cursor("   ", "ignored").unwrap();
        assert_eq!(db.get_zcloud_cursor("   ").unwrap(), None);

        db.set_zcloud_cursor("sync_queue", "noise_2").unwrap();
        assert_eq!(
            db.get_zcloud_cursor("sync_queue").unwrap().as_deref(),
            Some("noise_2")
        );
        db.set_zcloud_cursor("sync_queue", "noise_99").unwrap();
        assert_eq!(
            db.get_zcloud_cursor("sync_queue").unwrap().as_deref(),
            Some("noise_99")
        );

        db.clear_all_account_data().unwrap();
        assert_eq!(db.get_zcloud_cursor("sync_queue").unwrap(), None);
    }

    #[test]
    fn zcloud_items_filtered_hidden_threads_and_pagination() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        db.upsert_conversation(&DbConversation {
            thread_id: "t_visible".to_string(),
            thread_type: thread_type::USER,
            title: "Visible".to_string(),
            is_hidden: false,
            updated_at: 100,
            ..Default::default()
        })
        .unwrap();
        db.upsert_conversation(&DbConversation {
            thread_id: "t_hidden".to_string(),
            thread_type: thread_type::USER,
            title: "Hidden".to_string(),
            is_hidden: true,
            updated_at: 100,
            ..Default::default()
        })
        .unwrap();

        let items = vec![
            DbZCloudItem {
                noise_id: "n1".to_string(),
                z_key: "z1".to_string(),
                thread_id: "t_visible".to_string(),
                thread_type: thread_type::USER,
                msg_type: "chat.photo".to_string(),
                media_size: 100,
                ts: 100,
                ..Default::default()
            },
            DbZCloudItem {
                noise_id: "n2".to_string(),
                z_key: "z2".to_string(),
                thread_id: "t_hidden".to_string(),
                thread_type: thread_type::USER,
                msg_type: "chat.photo".to_string(),
                media_size: 200,
                ts: 200,
                ..Default::default()
            },
            DbZCloudItem {
                noise_id: "n3".to_string(),
                z_key: "z3".to_string(),
                thread_id: "t_unmapped".to_string(),
                thread_type: thread_type::GROUP,
                msg_type: "chat.video".to_string(),
                media_size: 300,
                ts: 300,
                ..Default::default()
            },
            DbZCloudItem {
                noise_id: "n4".to_string(),
                z_key: "z4".to_string(),
                thread_id: "t_visible".to_string(),
                thread_type: thread_type::USER,
                msg_type: "share.file".to_string(),
                media_size: 400,
                ts: 400,
                ..Default::default()
            },
        ];
        db.upsert_zcloud_items(&items).unwrap();

        let all = db
            .list_zcloud_items_filtered(None, None, None, false, true, false, 0, 10)
            .unwrap();
        assert_eq!(
            all.iter().map(|i| i.noise_id.as_str()).collect::<Vec<_>>(),
            vec!["n4", "n3", "n2", "n1"]
        );

        let page1 = db
            .list_zcloud_items_filtered(None, None, None, false, true, false, 0, 2)
            .unwrap();
        let page2 = db
            .list_zcloud_items_filtered(None, None, None, false, true, false, 2, 2)
            .unwrap();
        let page3 = db
            .list_zcloud_items_filtered(None, None, None, false, true, false, 4, 2)
            .unwrap();
        let empty_limit = db
            .list_zcloud_items_filtered(None, None, None, false, true, false, 0, 0)
            .unwrap();
        assert_eq!(
            page1.iter().map(|i| i.noise_id.as_str()).collect::<Vec<_>>(),
            vec!["n4", "n3"]
        );
        assert_eq!(
            page2.iter().map(|i| i.noise_id.as_str()).collect::<Vec<_>>(),
            vec!["n2", "n1"]
        );
        assert!(page3.is_empty());
        assert!(empty_limit.is_empty());

        let visible_page1 = db
            .list_zcloud_items_filtered(None, None, None, false, true, true, 0, 2)
            .unwrap();
        let visible_page2 = db
            .list_zcloud_items_filtered(None, None, None, false, true, true, 2, 2)
            .unwrap();
        assert_eq!(
            visible_page1
                .iter()
                .map(|i| i.noise_id.as_str())
                .collect::<Vec<_>>(),
            vec!["n4", "n3"]
        );
        assert_eq!(
            visible_page2
                .iter()
                .map(|i| i.noise_id.as_str())
                .collect::<Vec<_>>(),
            vec!["n1"]
        );

        let default_list = db
            .list_zcloud_items(None, None, None, false, true, 10)
            .unwrap();
        assert_eq!(default_list.len(), 4);
    }

    #[test]
    fn zbak_roundtrip_preserves_all_v10_tables_and_backward_compat() {
        let dir = std::env::temp_dir().join(format!(
            "zalorust_zbak_v10_roundtrip_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let zbak_path = dir.join("v10_backup.zbak");

        let source = ZaloDb::open_in_memory().expect("open source db");
        let id_rec = DbE2eeIdentity {
            key_id: "self".to_string(),
            pub_key_b64: "id_pub".to_string(),
            priv_key_b64: "id_priv".to_string(),
            reg_id: 4242,
            ts: 1_000,
            version: 2,
        };
        let spk_rec = DbE2eeKeyRecord {
            key_id: 7,
            pub_key_b64: "spk_pub".to_string(),
            priv_key_b64: "spk_priv".to_string(),
            signature_b64: "spk_sig".to_string(),
            reg_id: 4242,
            ts: 1_100,
            version: 2,
        };
        let pk_rec = DbE2eeKeyRecord {
            key_id: 19,
            pub_key_b64: "pk_pub".to_string(),
            priv_key_b64: "pk_priv".to_string(),
            signature_b64: String::new(),
            reg_id: 4242,
            ts: 1_200,
            version: 2,
        };
        let meta_rec = DbE2eeMetadata {
            uid: "peer_1".to_string(),
            devices_json: r#"[{"deviceId":1}]"#.to_string(),
            status: 1,
            rqd_reinit_all: true,
            waiting_ack: false,
            e2d_err: "none".to_string(),
            disable_ts: 555,
        };
        let zcloud_rec = DbZCloudItem {
            noise_id: "zc_noise_1".to_string(),
            z_key: "zc_key_1".to_string(),
            thread_id: "peer_1".to_string(),
            thread_type: thread_type::USER,
            msg_type: "chat.photo".to_string(),
            action: 1,
            action_type: 1,
            cli_msg_id: "cli_1".to_string(),
            glb_msg_id: "glb_1".to_string(),
            src_id: "self_uid".to_string(),
            dest_id: "peer_1".to_string(),
            media_size: 8_192,
            checksum: "deadbeef".to_string(),
            encrypt_info_json: r#"{"v":1}"#.to_string(),
            media_info_json: r#"{"w":100}"#.to_string(),
            msg_info_json: r#"{"t":"hi"}"#.to_string(),
            ts: 2_000,
            cli_ts: 1_999,
        };

        source.upsert_e2ee_identity(&id_rec).unwrap();
        source.upsert_e2ee_signed_prekey(&spk_rec).unwrap();
        source
            .upsert_e2ee_prekeys_batch(std::slice::from_ref(&pk_rec))
            .unwrap();
        source
            .upsert_e2ee_session("peer_1_1", r#"{"chainKey":"abc"}"#, 1_300)
            .unwrap();
        source.upsert_e2ee_metadata(&meta_rec).unwrap();
        source
            .upsert_e2ee_deciphered("peer_1:0:cli_1", "hello secret", 1_400)
            .unwrap();
        source
            .upsert_zcloud_items(std::slice::from_ref(&zcloud_rec))
            .unwrap();
        source
            .set_zcloud_cursor("queue_sync", "zc_noise_1")
            .unwrap();

        source
            .export_encrypted_backup(&zbak_path, "V10-Backup-Pass!")
            .expect("export encrypted v10 backup");

        let target = ZaloDb::open_in_memory().expect("open target db");
        target
            .import_encrypted_backup(&zbak_path, "V10-Backup-Pass!")
            .expect("import encrypted v10 backup");

        assert_eq!(target.get_e2ee_identity("self").unwrap(), Some(id_rec));
        assert_eq!(target.get_e2ee_signed_prekey(7).unwrap(), Some(spk_rec));
        assert_eq!(target.get_e2ee_prekey(19).unwrap(), Some(pk_rec));
        assert_eq!(
            target.get_e2ee_session("peer_1_1").unwrap().as_deref(),
            Some(r#"{"chainKey":"abc"}"#)
        );
        assert_eq!(target.get_e2ee_metadata("peer_1").unwrap(), Some(meta_rec));
        assert_eq!(
            target
                .get_e2ee_deciphered("peer_1:0:cli_1")
                .unwrap()
                .as_deref(),
            Some("hello secret")
        );
        assert_eq!(
            target.get_zcloud_item_by_noise_id("zc_noise_1").unwrap(),
            Some(zcloud_rec)
        );
        assert_eq!(
            target.get_zcloud_cursor("queue_sync").unwrap().as_deref(),
            Some("zc_noise_1")
        );

        // Older backup payloads without v10 fields must still deserialize cleanly.
        assert_eq!(target.import_backup_json(r#"{"version":1}"#).unwrap(), (0, 0));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn upsert_message_upgrades_chat_e2ee_and_protects_decrypted_messages() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        // 1. Failed "chat.e2ee" placeholder recovers its real msg_type and content on conflict.
        let mut e2ee_placeholder = sample_msg("cli_e2ee_1", "msg_e2ee_1", 1_000, "[Tin nhắn mã hóa]");
        e2ee_placeholder.msg_type = "chat.e2ee".to_string();
        e2ee_placeholder.content_json = r#"{"e2ee":true}"#.to_string();
        db.upsert_message(&e2ee_placeholder).unwrap();

        let mut decrypted_photo = sample_msg("cli_e2ee_1", "msg_e2ee_1", 1_000, "[Hình ảnh]");
        decrypted_photo.msg_type = "chat.photo".to_string();
        decrypted_photo.content_json = r#"{"url":"https://cdn.example/photo.jpg"}"#.to_string();
        db.upsert_message(&decrypted_photo).unwrap();

        let stored_photo = db.get_messages("u1", thread_type::USER, 10, None).unwrap();
        assert_eq!(stored_photo.len(), 1);
        assert_eq!(stored_photo[0].msg_type, "chat.photo");
        assert_eq!(stored_photo[0].content_text, "[Hình ảnh]");
        assert_eq!(
            stored_photo[0].content_json,
            r#"{"url":"https://cdn.example/photo.jpg"}"#
        );

        // 2. Re-fetching an old encrypted "chat.e2ee" payload never overwrites an already-decrypted row.
        let mut decrypted_text = sample_msg("cli_e2ee_2", "msg_e2ee_2", 2_000, "Decrypted secret");
        decrypted_text.msg_type = "webchat".to_string();
        decrypted_text.content_json = r#"{"msg":"Decrypted secret"}"#.to_string();
        db.upsert_message(&decrypted_text).unwrap();

        let mut refetch_cipher = sample_msg("cli_e2ee_2", "msg_e2ee_2", 2_000, "[Tin nhắn mã hóa]");
        refetch_cipher.msg_type = "chat.e2ee".to_string();
        refetch_cipher.content_json = r#"{"cipher":"stale"}"#.to_string();
        db.upsert_message(&refetch_cipher).unwrap();

        // Also verify a decrypted chat.photo with non-empty content_text is protected against chat.e2ee.
        let mut refetch_photo_cipher =
            sample_msg("cli_e2ee_1", "msg_e2ee_1", 1_000, "[Tin nhắn mã hóa]");
        refetch_photo_cipher.msg_type = "chat.e2ee".to_string();
        refetch_photo_cipher.content_json = r#"{"cipher":"stale_photo"}"#.to_string();
        db.upsert_message(&refetch_photo_cipher).unwrap();

        let msgs = db.get_messages("u1", thread_type::USER, 10, None).unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].msg_type, "chat.photo");
        assert_eq!(msgs[0].content_text, "[Hình ảnh]");
        assert_eq!(
            msgs[0].content_json,
            r#"{"url":"https://cdn.example/photo.jpg"}"#
        );
        assert_eq!(msgs[1].msg_type, "webchat");
        assert_eq!(msgs[1].content_text, "Decrypted secret");
        assert_eq!(msgs[1].content_json, r#"{"msg":"Decrypted secret"}"#);
    }

    #[test]
    fn upsert_message_upgrades_group_e2ee_and_protects_decrypted_messages() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let mut placeholder = sample_msg("cli_grp_e2ee_1", "msg_grp_e2ee_1", 1_000, "[Tin nhắn mã hóa]");
        placeholder.thread_id = "g1".to_string();
        placeholder.thread_type = thread_type::GROUP;
        placeholder.msg_type = "group.e2ee".to_string();
        placeholder.content_json = r#"{"e2ee":true}"#.to_string();
        db.upsert_message(&placeholder).unwrap();

        let mut decrypted = sample_msg("cli_grp_e2ee_1", "msg_grp_e2ee_1", 1_000, "Group secret");
        decrypted.thread_id = "g1".to_string();
        decrypted.thread_type = thread_type::GROUP;
        decrypted.msg_type = "webchat".to_string();
        decrypted.content_json = r#"{"msg":"Group secret"}"#.to_string();
        db.upsert_message(&decrypted).unwrap();

        let mut refetch_cipher = sample_msg("cli_grp_e2ee_1", "msg_grp_e2ee_1", 1_000, "[Tin nhắn mã hóa]");
        refetch_cipher.thread_id = "g1".to_string();
        refetch_cipher.thread_type = thread_type::GROUP;
        refetch_cipher.msg_type = "group.e2ee".to_string();
        refetch_cipher.content_json = r#"{"cipher":"stale_group"}"#.to_string();
        db.upsert_message(&refetch_cipher).unwrap();

        let msgs = db.get_messages("g1", thread_type::GROUP, 10, None).unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].msg_type, "webchat");
        assert_eq!(msgs[0].content_text, "Group secret");
        assert_eq!(msgs[0].content_json, r#"{"msg":"Group secret"}"#);
    }

    #[test]
    fn get_storage_breakdown_by_thread_filtered_excludes_hidden_threads() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        let cache_dir = std::env::temp_dir().join(format!(
            "zalorust_storage_breakdown_hidden_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&cache_dir);
        std::fs::create_dir_all(&cache_dir).expect("create cache temp dir");

        db.upsert_conversation(&DbConversation {
            thread_id: "u_vis".to_string(),
            thread_type: thread_type::USER,
            title: "Visible".to_string(),
            is_hidden: false,
            updated_at: 100,
            ..Default::default()
        })
        .unwrap();
        db.upsert_conversation(&DbConversation {
            thread_id: "u_hid".to_string(),
            thread_type: thread_type::USER,
            title: "Hidden".to_string(),
            is_hidden: true,
            updated_at: 200,
            ..Default::default()
        })
        .unwrap();

        let vis_url = "https://cdn.example.com/vis.jpg";
        let hid_url = "https://cdn.example.com/hid.jpg";

        let mut m_vis = sample_msg("cv1", "mv1", 100, "visible");
        m_vis.thread_id = "u_vis".to_string();
        m_vis.msg_type = "chat.photo".to_string();
        m_vis.content_json = format!(r#"{{"url":"{vis_url}","params":"{{\"fileSize\":1000}}"}}"#);

        let mut m_hid = sample_msg("ch1", "mh1", 200, "hidden");
        m_hid.thread_id = "u_hid".to_string();
        m_hid.msg_type = "chat.photo".to_string();
        m_hid.content_json = format!(r#"{{"url":"{hid_url}","params":"{{\"fileSize\":9000}}"}}"#);

        db.upsert_messages_batch(&[m_vis, m_hid]).unwrap();
        db.upsert_media_store_items(&[
            DbMediaStoreItem {
                thread_id: "u_vis".to_string(),
                thread_type: thread_type::USER,
                item_id: "mv1".to_string(),
                media_type: "photo".to_string(),
                url: vis_url.to_string(),
                file_size: 1_000,
                ts: 100,
                ..Default::default()
            },
            DbMediaStoreItem {
                thread_id: "u_hid".to_string(),
                thread_type: thread_type::USER,
                item_id: "mh1".to_string(),
                media_type: "photo".to_string(),
                url: hid_url.to_string(),
                file_size: 9_000,
                ts: 200,
                ..Default::default()
            },
        ])
        .unwrap();

        std::fs::write(
            cache_dir.join(crate::media_cache::url_cache_key(vis_url)),
            vec![0x11u8; 512],
        )
        .unwrap();
        std::fs::write(
            cache_dir.join(crate::media_cache::url_cache_key(hid_url)),
            vec![0x22u8; 4096],
        )
        .unwrap();

        let all_no_cache = db
            .get_storage_breakdown_by_thread_filtered(None, false)
            .unwrap();
        assert_eq!(all_no_cache.len(), 2);

        let filtered_no_cache = db
            .get_storage_breakdown_by_thread_filtered(None, true)
            .unwrap();
        assert_eq!(filtered_no_cache.len(), 1);
        assert_eq!(filtered_no_cache[0].0, "u_vis");

        let all_with_cache = db
            .get_storage_breakdown_by_thread_filtered(Some(&cache_dir), false)
            .unwrap();
        assert_eq!(all_with_cache.len(), 2);

        let filtered_with_cache = db
            .get_storage_breakdown_by_thread_filtered(Some(&cache_dir), true)
            .unwrap();
        assert_eq!(filtered_with_cache.len(), 1);
        assert_eq!(filtered_with_cache[0].0, "u_vis");

        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[test]
    fn get_zcloud_local_usage_filtered_excludes_hidden_threads() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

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
                noise_id: "n_vis".to_string(),
                z_key: "zk_vis".to_string(),
                thread_id: "t_vis".to_string(),
                thread_type: thread_type::USER,
                media_size: 1_500,
                ts: 100,
                ..Default::default()
            },
            DbZCloudItem {
                noise_id: "n_hid".to_string(),
                z_key: "zk_hid".to_string(),
                thread_id: "t_hid".to_string(),
                thread_type: thread_type::GROUP,
                media_size: 8_500,
                ts: 200,
                ..Default::default()
            },
        ])
        .unwrap();

        assert_eq!(db.get_zcloud_local_usage().unwrap(), (10_000, 2));
        assert_eq!(db.get_zcloud_local_usage_filtered(false).unwrap(), (10_000, 2));
        assert_eq!(db.get_zcloud_local_usage_filtered(true).unwrap(), (1_500, 1));
    }

    #[test]
    fn export_full_backup_json_redacting_e2ee_secrets_strips_private_keys_while_zbak_preserves_them() {
        let dir = std::env::temp_dir().join(format!(
            "zalorust_backup_e2ee_redaction_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let zbak_path = dir.join("secrets.zbak");

        let source = ZaloDb::open_in_memory().expect("open source db");
        let id_rec = DbE2eeIdentity {
            key_id: "self".to_string(),
            pub_key_b64: "pub_id".to_string(),
            priv_key_b64: "priv_id_secret".to_string(),
            reg_id: 99,
            ts: 100,
            version: 2,
        };
        let spk_rec = DbE2eeKeyRecord {
            key_id: 3,
            pub_key_b64: "pub_spk".to_string(),
            priv_key_b64: "priv_spk_secret".to_string(),
            signature_b64: "sig_spk".to_string(),
            reg_id: 99,
            ts: 110,
            version: 2,
        };
        let pk_rec = DbE2eeKeyRecord {
            key_id: 4,
            pub_key_b64: "pub_pk".to_string(),
            priv_key_b64: "priv_pk_secret".to_string(),
            signature_b64: String::new(),
            reg_id: 99,
            ts: 120,
            version: 2,
        };
        let meta_rec = DbE2eeMetadata {
            uid: "peer_a".to_string(),
            devices_json: "[]".to_string(),
            status: 1,
            ..Default::default()
        };

        source.upsert_e2ee_identity(&id_rec).unwrap();
        source.upsert_e2ee_signed_prekey(&spk_rec).unwrap();
        source
            .upsert_e2ee_prekeys_batch(std::slice::from_ref(&pk_rec))
            .unwrap();
        source
            .upsert_e2ee_session("peer_a_1", r#"{"rootKey":"top_secret"}"#, 130)
            .unwrap();
        source.upsert_e2ee_metadata(&meta_rec).unwrap();
        source
            .upsert_e2ee_deciphered("peer_a:0:c1", "plaintext", 140)
            .unwrap();
        let group_meta_rec = StoredE2eeGroupMetadata {
            group_id: "grp_a".to_string(),
            status: 1,
            sender_key_ready: true,
            updated_at: 150,
        };
        source.upsert_e2ee_group_metadata(&group_meta_rec).unwrap();
        source
            .store_e2ee_sender_key("grp_a", "peer_a", r#"{"senderKey":"group_secret_key"}"#)
            .unwrap();

        for raw_json in [
            source.export_full_backup_json_redacting_e2ee_secrets().unwrap(),
            source.export_full_backup_json().unwrap(),
            source.export_full_backup_json_with_stickers(None).unwrap(),
        ] {
            let payload: FullBackupPayload = serde_json::from_str(&raw_json).unwrap();
            assert!(payload.e2ee_identity.is_empty());
            assert!(payload.e2ee_signed_prekey.is_empty());
            assert!(payload.e2ee_prekey.is_empty());
            assert!(payload.e2ee_session.is_empty());
            assert!(payload.e2ee_sender_keys.is_empty());
            assert_eq!(payload.e2ee_metadata.len(), 1);
            assert_eq!(payload.e2ee_deciphered.len(), 1);
            assert_eq!(payload.e2ee_group_metadata.len(), 1);
            assert!(!raw_json.contains("priv_id_secret"));
            assert!(!raw_json.contains("top_secret"));
            assert!(!raw_json.contains("group_secret_key"));
        }

        source
            .export_encrypted_backup(&zbak_path, "Zbak-Secret-Pass!")
            .unwrap();
        let target = ZaloDb::open_in_memory().expect("open target db");
        target
            .import_encrypted_backup(&zbak_path, "Zbak-Secret-Pass!")
            .unwrap();
        assert_eq!(target.get_e2ee_identity("self").unwrap(), Some(id_rec));
        assert_eq!(target.get_e2ee_signed_prekey(3).unwrap(), Some(spk_rec));
        assert_eq!(target.get_e2ee_prekey(4).unwrap(), Some(pk_rec));
        assert_eq!(
            target.get_e2ee_session("peer_a_1").unwrap().as_deref(),
            Some(r#"{"rootKey":"top_secret"}"#)
        );
        assert_eq!(
            target.get_e2ee_group_metadata("grp_a").unwrap(),
            Some(group_meta_rec)
        );
        assert_eq!(
            target
                .load_e2ee_sender_key("grp_a", "peer_a")
                .unwrap()
                .as_deref(),
            Some(r#"{"senderKey":"group_secret_key"}"#)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_import_backup_json_with_stickers_writes_zero_sticker_files() {
        let dir = std::env::temp_dir().join(format!(
            "zalorust_failed_sticker_import_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let src_stickers = dir.join("src_stickers");
        let dst_stickers = dir.join("dst_stickers");
        std::fs::create_dir_all(&src_stickers).expect("create src sticker dir");

        let sticker_png = b"\x89PNG\r\n\x1a\nFAKEPNGDATA".to_vec();
        let src_sticker_path = src_stickers.join("cs_fail_1.png");
        std::fs::write(&src_sticker_path, &sticker_png).unwrap();

        let source = ZaloDb::open_in_memory().expect("open source db");
        source
            .upsert_message(&sample_msg("c1", "m1", 1_000, "msg"))
            .unwrap();
        let custom_stickers_json = serde_json::json!([
            {
                "id": "cs_fail_1",
                "name": "Wave",
                "file_path": src_sticker_path.to_string_lossy(),
                "width": 128,
                "height": 128
            }
        ])
        .to_string();
        source
            .set_kv("custom_stickers_json", &custom_stickers_json)
            .unwrap();

        let backup_json = source
            .export_full_backup_json_with_stickers(Some(&src_stickers))
            .unwrap();

        let target = ZaloDb::open_in_memory().expect("open target db");
        {
            let conn = target.lock().unwrap();
            conn.execute_batch(
                "CREATE TRIGGER fail_messages_insert BEFORE INSERT ON messages \
                 BEGIN SELECT RAISE(ABORT, 'simulated db failure'); END;",
            )
            .unwrap();
        }

        let err = target
            .import_backup_json_with_stickers(&backup_json, Some(&dst_stickers))
            .expect_err("simulated DB error must fail import");
        assert!(err.to_string().contains("simulated db failure"));
        assert!(!dst_stickers.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn upsert_user_and_preserve_friendship_protect_friend_metadata() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let mut friend = sample_user("u1", "Alice", true);
        friend.phone = "0909111222".to_string();
        friend.status = "Online".to_string();
        friend.gender = 2;
        friend.dob = 19950101;
        friend.sdob = "01/01/1995".to_string();
        friend.cover = "https://cdn.example/cover.jpg".to_string();
        friend.alias = "Chi Alice".to_string();
        friend.oa_info_json = r#"{"oa":1}"#.to_string();
        friend.biz_pkg_json = r#"{"biz":1}"#.to_string();
        friend.last_action_time = 55_000;
        friend.is_blocked = true;
        friend.is_close_friend = true;
        db.upsert_users(&[friend]).unwrap();

        // Partial upsert_users with empty/zero profile fields preserves existing values.
        let partial = DbUser {
            uid: "u1".to_string(),
            display_name: "Alice New".to_string(),
            is_friend: true,
            updated_at: 2_000,
            ..Default::default()
        };
        db.upsert_users(&[partial]).unwrap();

        let after_upsert = db.get_user("u1").unwrap().unwrap();
        assert_eq!(after_upsert.display_name, "Alice New");
        assert_eq!(after_upsert.phone, "0909111222");
        assert_eq!(after_upsert.status, "Online");
        assert_eq!(after_upsert.gender, 2);
        assert_eq!(after_upsert.dob, 19950101);
        assert_eq!(after_upsert.sdob, "01/01/1995");
        assert_eq!(after_upsert.cover, "https://cdn.example/cover.jpg");
        assert_eq!(after_upsert.alias, "Chi Alice");
        assert_eq!(after_upsert.oa_info_json, r#"{"oa":1}"#);
        assert_eq!(after_upsert.biz_pkg_json, r#"{"biz":1}"#);
        assert_eq!(after_upsert.last_action_time, 55_000);
        assert!(after_upsert.is_blocked);
        assert!(after_upsert.is_close_friend);

        // Batch group-member sync using upsert_users_preserve_friendship never demotes friends.
        let group_member = DbUser {
            uid: "u1".to_string(),
            display_name: String::new(),
            avatar: String::new(),
            is_friend: false,
            updated_at: 99_000,
            ..Default::default()
        };
        let stranger_member = DbUser {
            uid: "u2".to_string(),
            display_name: "Group Stranger".to_string(),
            is_friend: false,
            updated_at: 99_000,
            ..Default::default()
        };
        db.upsert_users_preserve_friendship(&[group_member, stranger_member])
            .unwrap();

        let after_group_sync = db.get_user("u1").unwrap().unwrap();
        assert!(after_group_sync.is_friend);
        assert_eq!(after_group_sync.display_name, "Alice New");
        assert_eq!(after_group_sync.phone, "0909111222");
        assert!(after_group_sync.is_blocked);
        assert!(after_group_sync.is_close_friend);

        let u2 = db.get_user("u2").unwrap().unwrap();
        assert!(!u2.is_friend);
        assert_eq!(u2.display_name, "Group Stranger");
    }

    #[test]
    fn set_user_blocked_and_bulk_sync_aliases_upsert_strangers() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        assert!(!db.set_user_blocked("   ", true).unwrap());
        assert!(db.set_user_blocked("stranger_oa", true).unwrap());
        let blocked = db.get_user("stranger_oa").unwrap().expect("placeholder inserted");
        assert!(blocked.is_blocked);

        assert!(db.set_user_blocked("stranger_oa", false).unwrap());
        assert!(!db.get_user("stranger_oa").unwrap().unwrap().is_blocked);

        db.upsert_users(&[sample_user("friend_1", "Friend", true)])
            .unwrap();
        db.set_user_alias("friend_1", "Old Alias").unwrap();

        db.bulk_sync_aliases(&[
            ("stranger_2".to_string(), "Khach La".to_string()),
            ("".to_string(), "Ignored".to_string()),
        ])
        .unwrap();

        assert_eq!(db.get_user("friend_1").unwrap().unwrap().alias, "");
        let stranger2 = db.get_user("stranger_2").unwrap().expect("stranger_2 inserted");
        assert_eq!(stranger2.alias, "Khach La");
    }

    #[test]
    fn reconcile_unread_marks_preserves_incoming_and_clears_removed_server_marks() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        for (uid, name, unread) in [
            ("u_active", "Active", 0),
            ("u_mark", "Mark", 0),
            ("u_incoming", "Incoming", 4),
            ("u_manual", "Manual", 1),
        ] {
            db.upsert_conversation(&DbConversation {
                thread_id: uid.to_string(),
                thread_type: thread_type::USER,
                title: name.to_string(),
                unread_count: unread,
                ..Default::default()
            })
            .unwrap();
        }

        let manual = HashSet::from([("u_manual".to_string(), thread_type::USER)]);
        // First sync: u_active is skipped because it's currently open; u_mark and u_manual are marked.
        db.reconcile_unread_marks(
            &[
                ("u_active".to_string(), thread_type::USER),
                ("u_mark".to_string(), thread_type::USER),
                ("u_manual".to_string(), thread_type::USER),
            ],
            Some(("u_active", thread_type::USER)),
            &manual,
        )
        .unwrap();

        assert_eq!(
            db.get_conversation("u_active", thread_type::USER)
                .unwrap()
                .unwrap()
                .unread_count,
            0
        );
        assert_eq!(
            db.get_conversation("u_mark", thread_type::USER)
                .unwrap()
                .unwrap()
                .unread_count,
            1
        );
        assert_eq!(
            db.get_conversation("u_incoming", thread_type::USER)
                .unwrap()
                .unwrap()
                .unread_count,
            4
        );

        // Second sync: u_mark and u_manual disappear from server marks.
        // u_mark (unread_count == 1) is cleared; u_manual stays 1 because it's in manual_unread;
        // u_incoming stays 4 because it was not a synthetic server unread mark.
        db.reconcile_unread_marks(&[], None, &manual).unwrap();
        assert_eq!(
            db.get_conversation("u_mark", thread_type::USER)
                .unwrap()
                .unwrap()
                .unread_count,
            0
        );
        assert_eq!(
            db.get_conversation("u_manual", thread_type::USER)
                .unwrap()
                .unwrap()
                .unread_count,
            1
        );
        assert_eq!(
            db.get_conversation("u_incoming", thread_type::USER)
                .unwrap()
                .unwrap()
                .unread_count,
            4
        );
    }

    #[test]
    fn update_conversation_preview_if_newer_prevents_rewind_and_creates_missing_conv() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        db.upsert_users(&[sample_user("u1", "Alice", true)]).unwrap();

        assert!(
            db.update_conversation_preview_if_newer(
                "u1",
                thread_type::USER,
                "m20",
                "Self msg",
                "Bạn",
                "self_uid",
                2_000,
            )
            .unwrap()
        );
        let conv = db.get_conversation("u1", thread_type::USER).unwrap().unwrap();
        assert_eq!(conv.last_msg_id, "m20");
        assert_eq!(conv.last_msg_sender, "Bạn");
        assert_eq!(conv.last_msg_sender_uid, "self_uid");
        assert_eq!(conv.last_msg_ts, 2_000);

        // Older timestamp must NOT rewind preview, sender_uid, or last_msg_ts.
        assert!(
            !db.update_conversation_preview_if_newer(
                "u1",
                thread_type::USER,
                "m10",
                "Stale msg",
                "Alice",
                "u1",
                1_000,
            )
            .unwrap()
        );
        let after_stale = db.get_conversation("u1", thread_type::USER).unwrap().unwrap();
        assert_eq!(after_stale.last_msg_id, "m20");
        assert_eq!(after_stale.last_msg_preview, "Self msg");
        assert_eq!(after_stale.last_msg_sender, "Bạn");
        assert_eq!(after_stale.last_msg_sender_uid, "self_uid");
        assert_eq!(after_stale.last_msg_ts, 2_000);

        // Equal or newer timestamp updates cleanly and transitions last_msg_sender_uid.
        assert!(
            db.update_conversation_preview_if_newer(
                "u1",
                thread_type::USER,
                "m21",
                "Latest msg",
                "Alice",
                "u1",
                3_000,
            )
            .unwrap()
        );
        let after_newer = db.get_conversation("u1", thread_type::USER).unwrap().unwrap();
        assert_eq!(after_newer.last_msg_id, "m21");
        assert_eq!(after_newer.last_msg_preview, "Latest msg");
        assert_eq!(after_newer.last_msg_sender, "Alice");
        assert_eq!(after_newer.last_msg_sender_uid, "u1");
        assert_eq!(after_newer.last_msg_ts, 3_000);
    }

    #[test]
    fn timed_mute_expiry_pinned_topics_cache_and_prune_groups() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        db.upsert_conversation(&DbConversation {
            thread_id: "u1".to_string(),
            thread_type: thread_type::USER,
            title: "Alice".to_string(),
            is_muted: true,
            ..Default::default()
        })
        .unwrap();
        db.upsert_conversation(&DbConversation {
            thread_id: "g1".to_string(),
            thread_type: thread_type::GROUP,
            title: "Group 1".to_string(),
            is_muted: true,
            ..Default::default()
        })
        .unwrap();

        db.set_mute_expiry("u1", thread_type::USER, Some(1_000))
            .unwrap();
        db.set_mute_expiry("g1", thread_type::GROUP, Some(5_000))
            .unwrap();

        let expired = db.expire_due_mutes(2_000).unwrap();
        assert_eq!(expired, vec![("u1".to_string(), thread_type::USER)]);
        assert!(!db.get_conversation("u1", thread_type::USER).unwrap().unwrap().is_muted);
        assert!(db.get_conversation("g1", thread_type::GROUP).unwrap().unwrap().is_muted);

        db.set_mute_expiry("g1", thread_type::GROUP, None).unwrap();
        assert!(db.expire_due_mutes(10_000).unwrap().is_empty());

        assert_eq!(db.load_pinned_topics_json().unwrap(), None);
        db.save_pinned_topics_json(r#"{"1:g1":[{"id":"t1"}]}"#)
            .unwrap();
        assert_eq!(
            db.load_pinned_topics_json().unwrap().as_deref(),
            Some(r#"{"1:g1":[{"id":"t1"}]}"#)
        );

        db.upsert_groups(&[
            DbGroup {
                group_id: "g1".to_string(),
                name: "Active Group".to_string(),
                ..Default::default()
            },
            DbGroup {
                group_id: "g_left".to_string(),
                name: "Left Group".to_string(),
                ..Default::default()
            },
        ])
        .unwrap();
        // Empty set is ignored to protect against incomplete fetches.
        assert_eq!(db.prune_groups_not_in(&HashSet::new()).unwrap(), 0);
        let active = HashSet::from(["g1".to_string()]);
        assert_eq!(db.prune_groups_not_in(&active).unwrap(), 1);
        assert!(db.get_group("g1").unwrap().is_some());
        assert!(db.get_group("g_left").unwrap().is_none());
    }

    #[test]
    fn search_messages_fts_link_filter_parity() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let mut m_webcontent = sample_msg("c1", "m1", 100, "Xem bài viết");
        m_webcontent.msg_type = "chat.webcontent".to_string();

        let mut m_link = sample_msg("c2", "m2", 200, "Tài liệu");
        m_link.msg_type = "chat.link".to_string();

        let mut m_rec_link = sample_msg("c3", "m3", 300, "Trang chủ");
        m_rec_link.msg_type = "chat.recommended".to_string();
        m_rec_link.content_json =
            r#"{"action":"recommened.link","href":"https://example.com"}"#.to_string();

        let mut m_rec_contact = sample_msg("c4", "m4", 400, "Danh thiếp");
        m_rec_contact.msg_type = "chat.recommended".to_string();
        m_rec_contact.content_json =
            r#"{"action":"recommened.user","avatar":"https://cdn.example/a.jpg"}"#.to_string();

        let mut m_plain_url = sample_msg("c5", "m5", 500, "Vào https://zalo.me nhé");
        m_plain_url.msg_type = "webchat".to_string();

        let mut m_photo = sample_msg("c6", "m6", 600, "Ảnh");
        m_photo.msg_type = "chat.photo".to_string();
        m_photo.content_json = r#"{"href":"https://cdn.example/pic.jpg"}"#.to_string();

        db.upsert_messages_batch(&[
            m_webcontent,
            m_link,
            m_rec_link,
            m_rec_contact,
            m_plain_url,
            m_photo,
        ])
        .unwrap();

        let links = db
            .search_messages_fts(
                None,
                &MessageSearchFilter {
                    query: "",
                    media_category: Some("link"),
                    limit: 20,
                    ..Default::default()
                },
            )
            .unwrap();
        let ids: Vec<&str> = links.iter().map(|m| m.msg_id.as_str()).collect();
        assert_eq!(ids, vec!["m5", "m3", "m2", "m1"]);
    }

    #[test]
    fn backup_owner_uid_validation_and_cloud_store_tags_lifecycle() {
        let source = ZaloDb::open_in_memory().expect("open source db");
        source
            .upsert_conversation(&DbConversation {
                thread_id: "u1".to_string(),
                thread_type: thread_type::USER,
                title: "Alice".to_string(),
                ..Default::default()
            })
            .unwrap();
        source
            .upsert_message(&sample_msg("c1", "m1", 100, "Cloud note"))
            .unwrap();
        source
            .save_cloud_custom_tags(&["Hóa đơn".to_string(), "Cá nhân".to_string()])
            .unwrap();
        source
            .set_message_cloud_tag("u1", thread_type::USER, "m1", "Hóa đơn")
            .unwrap();
        source
            .set_media_store_cloud_tag("media_99", Some("Hóa đơn"))
            .unwrap();
        source
            .set_media_store_cloud_tag("media_keep", Some("Cá nhân"))
            .unwrap();

        assert_eq!(
            source.load_media_store_cloud_tags().unwrap().get("media_99").map(String::as_str),
            Some("Hóa đơn")
        );

        let remaining = source.delete_cloud_custom_tag("Hóa đơn").unwrap();
        assert_eq!(remaining, vec!["Cá nhân".to_string()]);
        assert_eq!(source.load_cloud_custom_tags().unwrap(), vec!["Cá nhân".to_string()]);
        assert!(source.list_cloud_message_tags_map().unwrap().is_empty());
        let media_tags = source.load_media_store_cloud_tags().unwrap();
        assert!(!media_tags.contains_key("media_99"));
        assert_eq!(media_tags.get("media_keep").map(String::as_str), Some("Cá nhân"));

        let backup_json = source
            .export_full_backup_json_with_owner(None, "uid_owner_1")
            .unwrap();

        let target = ZaloDb::open_in_memory().expect("open target db");
        let mismatch = target
            .import_backup_json_with_stickers_for_uid(&backup_json, None, Some("uid_other_2"))
            .expect_err("mismatched owner_uid must fail");
        assert!(matches!(mismatch, StoreError::InvalidInput(_)));
        assert!(target.list_conversations().unwrap().is_empty());

        let (convs, msgs) = target
            .import_backup_json_with_stickers_for_uid(&backup_json, None, Some("uid_owner_1"))
            .unwrap();
        assert_eq!((convs, msgs), (1, 1));
        assert_eq!(
            target.load_media_store_cloud_tags().unwrap().get("media_keep").map(String::as_str),
            Some("Cá nhân")
        );
    }

    #[test]
    fn summarize_message_preview_handles_calls_zinstant_list_action_and_rich_templates() {
        let mut missed_audio = sample_msg("mc1", "mmc1", 100, "sendBubbleMessage");
        missed_audio.msg_type = "chat.recommended".to_string();
        missed_audio.content_json =
            r#"{"action":"recommened.misscall","title":"sendBubbleMessage","description":"Cuộc gọi","params":"{\"reason\":2,\"isCaller\":0,\"calltype\":0}"}"#
                .to_string();
        assert_eq!(summarize_message_preview(&missed_audio), "Cuộc gọi thoại nhỡ");

        let mut missed_video = sample_msg("mc2", "mmc2", 101, "sendBubbleMessage");
        missed_video.msg_type = "chat.recommended".to_string();
        missed_video.content_json =
            r#"{"action":"recommened.misscall","params":"{\"reason\":2,\"isCaller\":0,\"calltype\":1}"}"#
                .to_string();
        assert_eq!(summarize_message_preview(&missed_video), "Cuộc gọi video nhỡ");

        let mut missed_caller_cancel = sample_msg("mc3", "mmc3", 102, "sendBubbleMessage");
        missed_caller_cancel.msg_type = "chat.recommended".to_string();
        missed_caller_cancel.content_json =
            r#"{"action":"recommened.misscall","params":"{\"reason\":4,\"isCaller\":1,\"calltype\":0}"}"#
                .to_string();
        assert_eq!(
            summarize_message_preview(&missed_caller_cancel),
            "Cuộc gọi thoại đi (đã hủy)"
        );

        let mut call_audio = sample_msg("ct1", "mct1", 103, "sendBubbleMessage");
        call_audio.msg_type = "chat.recommended".to_string();
        call_audio.content_json =
            r#"{"action":"recommened.calltime","description":"Cuộc gọi","params":"{\"duration\":20,\"isCaller\":0,\"calltype\":0}"}"#
                .to_string();
        assert_eq!(summarize_message_preview(&call_audio), "Cuộc gọi thoại (00:20)");

        let mut call_video = sample_msg("ct2", "mct2", 104, "sendBubbleMessage");
        call_video.msg_type = "chat.recommended".to_string();
        call_video.content_json =
            r#"{"action":"recommened.calltime","params":"{\"duration\":34,\"isCaller\":0,\"calltype\":1}"}"#
                .to_string();
        assert_eq!(summarize_message_preview(&call_video), "Cuộc gọi video (00:34)");

        let mut call_ms = sample_msg("ct3", "mct3", 105, "sendBubbleMessage");
        call_ms.msg_type = "chat.recommended".to_string();
        call_ms.content_json =
            r#"{"action":"recommender.calltime","params":"{\"duration\":125000,\"callType\":2}"}"#
                .to_string();
        assert_eq!(summarize_message_preview(&call_ms), "Cuộc gọi video (02:05)");

        let raw_list_json = r#"[{"title":"Nâng cấp ngay","type":"l.a.child.full"},{"title":"Bảo toàn ảnh với zCloud","description":"Chi tiết","type":"l.a.header.only"}]"#;
        let mut list_action = sample_msg("la_arr", "mla_arr", 106, raw_list_json);
        list_action.msg_type = "chat.list.action".to_string();
        list_action.content_json = raw_list_json.to_string();
        assert_eq!(
            summarize_message_preview(&list_action),
            "Bảo toàn ảnh với zCloud"
        );

        let mut webcontent = sample_msg("wc1", "mwc1", 107, "[Attachment]");
        webcontent.msg_type = "chat.webcontent".to_string();
        webcontent.content_json = serde_json::json!({
            "params": serde_json::json!({
                "customMsg": {
                    "msg": { "vi": "✨ Mừng ngày Văn hóa Việt Nam" },
                    "highLightsV2": []
                }
            }).to_string()
        })
        .to_string();
        assert_eq!(
            summarize_message_preview(&webcontent),
            "✨ Mừng ngày Văn hóa Việt Nam"
        );

        let mut webcontent_hl = sample_msg("wc2", "mwc2", 108, "[Attachment]");
        webcontent_hl.msg_type = "chat.webcontent.v2".to_string();
        webcontent_hl.content_json = serde_json::json!({
            "params": {
                "customMsg": {
                    "msg": { "vi": "$0 đã gửi quà cho {1}" },
                    "highLightsV2": [{ "dpn": "Lan" }, { "dpn": "Minh" }]
                }
            }
        })
        .to_string();
        assert_eq!(
            summarize_message_preview(&webcontent_hl),
            "Lan đã gửi quà cho Minh"
        );

        let mut webcontent_empty = sample_msg("wc3", "mwc3", 109, "[Attachment]");
        webcontent_empty.msg_type = "chat.webcontent".to_string();
        webcontent_empty.content_json = "{}".to_string();
        assert_eq!(
            summarize_message_preview(&webcontent_empty),
            "[Tin nhắn Media]"
        );

        let mut ecard_preview_txt = sample_msg("ec1", "mec1", 110, "[Danh thiếp]");
        ecard_preview_txt.msg_type = "chat.ecard".to_string();
        ecard_preview_txt.content_json = serde_json::json!({
            "description": "Lời chúc",
            "params": serde_json::json!({
                "previewTxt": "Hôm nay là sinh nhật của Minh!"
            }).to_string()
        })
        .to_string();
        assert_eq!(
            summarize_message_preview(&ecard_preview_txt),
            "Hôm nay là sinh nhật của Minh!"
        );

        let mut ecard_bare = sample_msg("ec2", "mec2", 111, "[Danh thiếp]");
        ecard_bare.msg_type = "chat.ecard".to_string();
        ecard_bare.content_json = "{}".to_string();
        assert_eq!(summarize_message_preview(&ecard_bare), "[Thiệp]");

        let mut loc_user = sample_msg("loc1", "mloc1", 112, "[Vị trí]");
        loc_user.msg_type = "chat.location.new".to_string();
        loc_user.content_json = serde_json::json!({
            "title": "[Vị trí]",
            "params": r#"{"isUserLocation": 1}"#
        })
        .to_string();
        assert_eq!(
            summarize_message_preview(&loc_user),
            "[Vị trí] Vị trí hiện tại"
        );

        let mut poll_msg = sample_msg("pl1", "mpl1", 113, "[Bình chọn]");
        poll_msg.msg_type = "group.poll".to_string();
        poll_msg.content_json = serde_json::json!({
            "params": serde_json::json!({
                "msg": { "vi": "%1$s tạo cuộc bình chọn mới: %2$s" },
                "dName": "Kiên",
                "question": "Học ngày 29/11"
            }).to_string()
        })
        .to_string();
        assert_eq!(
            summarize_message_preview(&poll_msg),
            "Kiên tạo cuộc bình chọn mới: Học ngày 29/11"
        );

        let mut poll_anon = sample_msg("pl2", "mpl2", 114, "[Bình chọn]");
        poll_anon.msg_type = "group.poll".to_string();
        poll_anon.content_json = serde_json::json!({
            "params": serde_json::json!({
                "msg": { "vi": "%1$s tham gia cuộc bình chọn: %2$s" },
                "question": "Đi đâu?"
            }).to_string()
        })
        .to_string();
        assert_eq!(
            summarize_message_preview(&poll_anon),
            "Ai đó tham gia cuộc bình chọn: Đi đâu?"
        );

        let mut photo_cap = sample_msg("ph1", "mph1", 115, "[Hình ảnh]");
        photo_cap.msg_type = "chat.photo".to_string();
        photo_cap.content_json = r#"{"title":"mn chỉ giúp với"}"#.to_string();
        assert_eq!(
            summarize_message_preview(&photo_cap),
            "[Hình ảnh] mn chỉ giúp với"
        );

        let mut video_file = sample_msg("vd1", "mvd1", 116, "[Video]");
        video_file.msg_type = "chat.video.msg".to_string();
        video_file.content_json = r#"{"title":"clip_test.MP4"}"#.to_string();
        assert_eq!(summarize_message_preview(&video_file), "[Video]");

        let mut video_cap = sample_msg("vd2", "mvd2", 117, "[Video]");
        video_cap.msg_type = "chat.video.msg".to_string();
        video_cap.content_json = r#"{"title":"Quay màn hình lỗi"}"#.to_string();
        assert_eq!(
            summarize_message_preview(&video_cap),
            "[Video] Quay màn hình lỗi"
        );

        let mut actionlist = sample_msg("al1", "mal1", 118, "");
        actionlist.msg_type = "webchat".to_string();
        actionlist.content_json = serde_json::json!({
            "action": "msginfo.actionlist",
            "params": serde_json::json!({
                "msg": { "vi": "%1$s đã bỏ ghim tin nhắn %2$s." },
                "highLightsV2": [
                    { "dpn": "Long Hồ" },
                    { "dpn": "Thông báo" }
                ]
            }).to_string()
        })
        .to_string();
        assert_eq!(
            summarize_message_preview(&actionlist),
            "Long Hồ đã bỏ ghim tin nhắn Thông báo."
        );

        let mut gev_join = sample_msg("gev_join_1", "gev_join_1", 119, "Nhóm vừa tham gia nhóm");
        gev_join.msg_type = "group.event".to_string();
        gev_join.content_json = r#"{"subType":1,"updateMembers":[{"dName":"Omg"}]}"#.to_string();
        assert_eq!(summarize_message_preview(&gev_join), "Omg vừa tham gia nhóm");

        let mut gev_remove = sample_msg("gev_remove_member_2", "gev_remove_member_2", 120, "");
        gev_remove.msg_type = "group.event".to_string();
        gev_remove.content_json = r#"{"subType":1,"updateMembers":[{"dName":"Huy"}]}"#.to_string();
        assert_eq!(
            summarize_message_preview(&gev_remove),
            "Huy đã bị mời ra khỏi nhóm"
        );

        let mut gev_disperse =
            sample_msg("gev_disperse_3", "gev_disperse_3", 121, "Nhóm đã bị giải tán");
        gev_disperse.msg_type = "group.event".to_string();
        gev_disperse.content_json = r#"{"updateMembers":[]}"#.to_string();
        assert_eq!(
            summarize_message_preview(&gev_disperse),
            "Nhóm đã bị giải tán"
        );
    }

    #[test]
    fn apply_historical_reaction_preserves_stacked_counts() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        let msg = sample_msg("cli-hr", "msg-hr", 100, "Hello");
        db.upsert_message(&msg).unwrap();

        assert!(
            db.apply_reaction(
                "u1",
                thread_type::USER,
                "msg-hr",
                "",
                DbReaction {
                    uid: "u2".to_string(),
                    icon: "/-heart".to_string(),
                    r_type: 5,
                    count: 3,
                    ts: 200,
                },
            )
            .unwrap()
        );

        // Historical replay with default count=1 must not shrink stacked count=3.
        assert!(
            db.apply_historical_reaction(
                "u1",
                thread_type::USER,
                "msg-hr",
                "",
                DbReaction {
                    uid: "u2".to_string(),
                    icon: "/-heart".to_string(),
                    r_type: 5,
                    count: 1,
                    ts: 150,
                },
            )
            .unwrap()
        );
        let after_low = db
            .get_message("u1", thread_type::USER, "msg-hr", "")
            .unwrap()
            .unwrap();
        assert_eq!(after_low.reactions.len(), 1);
        assert_eq!(after_low.reactions[0].count, 3);
        assert_eq!(after_low.reactions[0].ts, 200);

        // Higher historical count promotes upward.
        assert!(
            db.apply_historical_reaction(
                "u1",
                thread_type::USER,
                "msg-hr",
                "",
                DbReaction {
                    uid: "u2".to_string(),
                    icon: "/-heart".to_string(),
                    r_type: 5,
                    count: 5,
                    ts: 250,
                },
            )
            .unwrap()
        );
        let after_high = db
            .get_message("u1", thread_type::USER, "msg-hr", "")
            .unwrap()
            .unwrap();
        assert_eq!(after_high.reactions[0].count, 5);
        assert_eq!(after_high.reactions[0].ts, 250);

        // Regular live apply_reaction still overwrites count when server sends explicit count.
        assert!(
            db.apply_reaction(
                "u1",
                thread_type::USER,
                "msg-hr",
                "",
                DbReaction {
                    uid: "u2".to_string(),
                    icon: "/-heart".to_string(),
                    r_type: 5,
                    count: 1,
                    ts: 300,
                },
            )
            .unwrap()
        );
        let after_live = db
            .get_message("u1", thread_type::USER, "msg-hr", "")
            .unwrap()
            .unwrap();
        assert_eq!(after_live.reactions[0].count, 1);
    }

    #[test]
    fn repair_legacy_previews_and_hidden_group_events_is_idempotent_and_preserves_unread() {
        let dir = std::env::temp_dir().join(format!(
            "zalorust_repair_legacy_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db_file = dir.join("zalo.db");

        // Phase 1: seed schema via open, then inject legacy rows bypassing upsert summarizer.
        {
            let db = ZaloDb::open(&db_file).expect("init file db");
            let conn = db.lock().unwrap();
            let raw_list = r#"[{"title":"Ưu đãi zCloud","type":"l.a.header.only"}]"#;

            conn.execute_batch(
                "
                INSERT INTO conversations (thread_id, thread_type, title, avatar, last_msg_id, last_msg_preview, last_msg_sender, last_msg_ts, unread_count, updated_at)
                VALUES
                  ('u_call', 0, 'Call User', '', 'm_call', 'sendBubbleMessage', 'Call User', 200, 4, 200),
                  ('u_list', 0, 'OA List', '', 'm_list', '[{\"title\":\"Ưu đãi zCloud\",\"type\":\"l.a.header.only\"}]', 'OA', 210, 2, 210),
                  ('u_web', 0, 'OA Web', '', 'm_web', '[Attachment]', 'OA', 220, 1, 220),
                  ('u_ecard', 0, 'Friend', '', 'm_ecard', '[Danh thiếp]', 'Friend', 230, 3, 230),
                  ('g_poll', 1, 'Poll Group', '', 'm_poll', '[Bình chọn]', 'Kiên', 240, 5, 240),
                  ('g_gev', 1, 'Event Group', '', 'gev_leave_999', 'Nhóm đã rời khỏi nhóm', 'Hệ thống', 250, 7, 250);
                ",
            )
            .unwrap();

            conn.execute(
                "INSERT INTO messages (msg_id, cli_msg_id, thread_id, thread_type, uid_from, sender_name, msg_type, content_text, content_json, ts, is_self)
                 VALUES (?1, ?1, ?2, ?3, 'u2', 'User', ?4, ?5, ?6, ?7, 0)",
                params![
                    "m_call",
                    "u_call",
                    thread_type::USER,
                    "chat.recommended",
                    "sendBubbleMessage",
                    r#"{"action":"recommened.calltime","params":"{\"duration\":34,\"calltype\":1}"}"#,
                    200
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO messages (msg_id, cli_msg_id, thread_id, thread_type, uid_from, sender_name, msg_type, content_text, content_json, ts, is_self)
                 VALUES (?1, ?1, ?2, ?3, 'oa', 'OA', ?4, ?5, ?6, ?7, 0)",
                params![
                    "m_list",
                    "u_list",
                    thread_type::USER,
                    "chat.list.action",
                    raw_list,
                    raw_list,
                    210
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO messages (msg_id, cli_msg_id, thread_id, thread_type, uid_from, sender_name, msg_type, content_text, content_json, ts, is_self)
                 VALUES (?1, ?1, ?2, ?3, 'oa', 'OA', ?4, ?5, ?6, ?7, 0)",
                params![
                    "m_web",
                    "u_web",
                    thread_type::USER,
                    "chat.webcontent",
                    "[Attachment]",
                    r#"{"params":"{\"customMsg\":{\"msg\":{\"vi\":\"✨ Mừng ngày Văn hóa Việt Nam\"},\"highLightsV2\":[]}}"}"#,
                    220
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO messages (msg_id, cli_msg_id, thread_id, thread_type, uid_from, sender_name, msg_type, content_text, content_json, ts, is_self)
                 VALUES (?1, ?1, ?2, ?3, 'u3', 'Friend', ?4, ?5, ?6, ?7, 0)",
                params![
                    "m_ecard",
                    "u_ecard",
                    thread_type::USER,
                    "chat.ecard",
                    "[Danh thiếp]",
                    r#"{"params":"{\"previewTxt\":\"Chúc mừng sinh nhật Lan!\"}"}"#,
                    230
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO messages (msg_id, cli_msg_id, thread_id, thread_type, uid_from, sender_name, msg_type, content_text, content_json, ts, is_self)
                 VALUES (?1, ?1, ?2, ?3, 'u4', 'Kiên', ?4, ?5, ?6, ?7, 0)",
                params![
                    "m_poll",
                    "g_poll",
                    thread_type::GROUP,
                    "group.poll",
                    "[Bình chọn]",
                    r#"{"params":"{\"msg\":{\"vi\":\"%1$s tạo cuộc bình chọn mới: %2$s\"},\"dName\":\"Kiên\",\"question\":\"Học 13h\"}"}"#,
                    240
                ],
            )
            .unwrap();
            // Remaining valid message before the hidden gev_leave_999, plus a visible gev_join_888.
            conn.execute(
                "INSERT INTO messages (msg_id, cli_msg_id, thread_id, thread_type, uid_from, sender_name, msg_type, content_text, content_json, ts, is_self)
                 VALUES (?1, ?1, ?2, ?3, '0', 'Hệ thống', 'group.event', 'Nhóm vừa tham gia nhóm', ?4, 150, 0)",
                params![
                    "gev_join_888",
                    "g_gev",
                    thread_type::GROUP,
                    r#"{"hideGroupInfo":0,"updateMembers":[{"dName":"Omg"}]}"#
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO messages (msg_id, cli_msg_id, thread_id, thread_type, uid_from, sender_name, msg_type, content_text, content_json, ts, is_self)
                 VALUES (?1, ?1, ?2, ?3, '0', 'Hệ thống', 'group.event', 'Nhóm đã rời khỏi nhóm', ?4, 250, 0)",
                params![
                    "gev_leave_999",
                    "g_gev",
                    thread_type::GROUP,
                    r#"{"hideGroupInfo":1,"extraData":{"silentLeaveGroup":1},"updateMembers":[{"dName":"Ẩn"}]}"#
                ],
            )
            .unwrap();
        }

        // Phase 2: reopening runs startup repair inside transaction.
        let db = ZaloDb::open(&db_file).expect("reopen triggers repair");

        assert!(
            db.get_message("g_gev", thread_type::GROUP, "gev_leave_999", "")
                .unwrap()
                .is_none()
        );
        let visible_gev = db
            .get_message("g_gev", thread_type::GROUP, "gev_join_888", "")
            .unwrap()
            .expect("visible gev remains");
        assert_eq!(visible_gev.content_text, "Omg vừa tham gia nhóm");

        assert_eq!(
            db.get_message("u_call", thread_type::USER, "m_call", "")
                .unwrap()
                .unwrap()
                .content_text,
            "Cuộc gọi video (00:34)"
        );
        assert_eq!(
            db.get_message("u_list", thread_type::USER, "m_list", "")
                .unwrap()
                .unwrap()
                .content_text,
            "Ưu đãi zCloud"
        );
        assert_eq!(
            db.get_message("u_web", thread_type::USER, "m_web", "")
                .unwrap()
                .unwrap()
                .content_text,
            "✨ Mừng ngày Văn hóa Việt Nam"
        );
        assert_eq!(
            db.get_message("u_ecard", thread_type::USER, "m_ecard", "")
                .unwrap()
                .unwrap()
                .content_text,
            "Chúc mừng sinh nhật Lan!"
        );
        assert_eq!(
            db.get_message("g_poll", thread_type::GROUP, "m_poll", "")
                .unwrap()
                .unwrap()
                .content_text,
            "Kiên tạo cuộc bình chọn mới: Học 13h"
        );

        let check_conv = |tid: &str, ttype: i32, expected_id: &str, expected_preview: &str, unread: i32| {
            let c = db.get_conversation(tid, ttype).unwrap().unwrap();
            assert_eq!(c.last_msg_id, expected_id);
            assert_eq!(c.last_msg_preview, expected_preview);
            assert_eq!(c.unread_count, unread);
        };
        check_conv("u_call", thread_type::USER, "m_call", "Cuộc gọi video (00:34)", 4);
        check_conv("u_list", thread_type::USER, "m_list", "Ưu đãi zCloud", 2);
        check_conv(
            "u_web",
            thread_type::USER,
            "m_web",
            "✨ Mừng ngày Văn hóa Việt Nam",
            1,
        );
        check_conv(
            "u_ecard",
            thread_type::USER,
            "m_ecard",
            "Chúc mừng sinh nhật Lan!",
            3,
        );
        check_conv(
            "g_poll",
            thread_type::GROUP,
            "m_poll",
            "Kiên tạo cuộc bình chọn mới: Học 13h",
            5,
        );
        check_conv(
            "g_gev",
            thread_type::GROUP,
            "gev_join_888",
            "Omg vừa tham gia nhóm",
            7,
        );

        // Phase 3: running repair again is idempotent and leaves unread_count untouched.
        db.repair_legacy_previews_and_hidden_group_events().unwrap();
        check_conv(
            "g_gev",
            thread_type::GROUP,
            "gev_join_888",
            "Omg vừa tham gia nhóm",
            7,
        );

        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn e2ee_sender_key_device_scoped_crud_and_legacy_fallback() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        db.store_e2ee_sender_key("g1", "u1", r#"{"legacy":true}"#)
            .unwrap();
        assert_eq!(
            db.load_e2ee_sender_key_for_device("g1", "u1", 1, false)
                .unwrap(),
            None
        );
        assert_eq!(
            db.load_e2ee_sender_key_for_device("g1", "u1", 1, true)
                .unwrap()
                .as_deref(),
            Some(r#"{"legacy":true}"#)
        );

        db.store_e2ee_sender_key_for_device("g1", "u1", 1, r#"{"device":1}"#)
            .unwrap();
        db.store_e2ee_sender_key_for_device("g1", "u1", 2, r#"{"device":2}"#)
            .unwrap();
        assert_eq!(
            db.load_e2ee_sender_key_for_device("g1", "u1", 1, true)
                .unwrap()
                .as_deref(),
            Some(r#"{"device":1}"#)
        );
        assert_eq!(
            db.load_e2ee_sender_key_for_device("g1", "u1", 2, false)
                .unwrap()
                .as_deref(),
            Some(r#"{"device":2}"#)
        );
        assert_eq!(
            db.load_e2ee_sender_key_for_device("g1", "u1", 3, false)
                .unwrap(),
            None
        );
        assert_eq!(
            db.load_e2ee_sender_key("g1", "u1").unwrap().as_deref(),
            Some(r#"{"legacy":true}"#)
        );

        db.store_e2ee_sender_key_for_device("g1", "u2", 0, r#"{"other":0}"#)
            .unwrap();
        assert_eq!(db.delete_e2ee_sender_keys_for_member("g1", "u1").unwrap(), 3);
        assert_eq!(
            db.load_e2ee_sender_key_for_device("g1", "u1", 1, true)
                .unwrap(),
            None
        );
        assert_eq!(
            db.load_e2ee_sender_key_for_device("g1", "u2", 0, false)
                .unwrap()
                .as_deref(),
            Some(r#"{"other":0}"#)
        );
    }

    #[test]
    fn message_dedup_numeric_cli_msg_id_collision_on_same_msg_id() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let m_server = sample_msg("1795281217417", "661855", 1_000, "Server copy");
        db.upsert_message(&m_server).unwrap();

        let m_local = sample_msg("1795281217398", "", 999, "Local optimistic");
        db.upsert_message(&m_local).unwrap();

        let m_ack = sample_msg("1795281217398", "661855", 1_001, "Acked copy");
        db.upsert_message(&m_ack).unwrap();

        let rows = db.get_messages("u1", thread_type::USER, 20, None).unwrap();
        let matching: Vec<&DbMessage> = rows.iter().filter(|m| m.msg_id == "661855").collect();
        assert_eq!(matching.len(), 1);
        assert_eq!(rows.len(), 1);
        assert_eq!(matching[0].content_text, "Acked copy");

        let conn = db.lock().unwrap();
        let fts_count: i64 = conn
            .query_row("SELECT COUNT(1) FROM messages_fts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fts_count, 1);
    }

    #[test]
    fn startup_repair_dedups_messages_reconciles_fts_cleans_placeholders_and_backfills_zero_ts() {
        let dir = std::env::temp_dir().join(format!(
            "zalorust_startup_repair_reconcile_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db_file = dir.join("zalo.db");

        {
            let db = ZaloDb::open(&db_file).expect("init file db");
            let conn = db.lock().unwrap();

            conn.execute_batch(
                "
                INSERT INTO conversations (thread_id, thread_type, title, avatar, last_msg_id, last_msg_preview, last_msg_sender, last_msg_ts, unread_count, updated_at)
                VALUES ('u_zero', 0, 'Zero TS', '', '', '', '', 0, 9, 100);

                INSERT INTO messages (msg_id, cli_msg_id, thread_id, thread_type, uid_from, sender_name, msg_type, content_text, content_json, ts, is_self, delivery_state)
                VALUES
                  ('dup_1', '1795281217398', 'u_zero', 0, 'u_zero', 'Alice', 'webchat', 'Old duplicate', '{}', 500, 0, 0),
                  ('dup_1', '1795281217417', 'u_zero', 0, 'u_zero', 'Alice', 'webchat', 'Winning duplicate', '{}', 500, 0, 1),
                  ('m_latest', 'cli_latest', 'u_zero', 0, 'u_zero', 'Alice', 'webchat', 'Tin moi nhat', '{}', 900, 0, 1);

                INSERT INTO messages_fts (rowid, msg_key, thread_id, thread_type, folded_text)
                VALUES (999999, 'orphan:0:999', 'orphan', 0, 'orphan fts row');

                INSERT INTO kv_meta (key, value) VALUES
                  ('saved_file_path:[Hình ảnh]', 'C:\\tmp\\a.png'),
                  ('saved_file_path:[Video]', 'C:\\tmp\\b.mp4'),
                  ('saved_file_path:[Tệp]', 'C:\\tmp\\c.pdf'),
                  ('saved_file_path:[Tệp đính kèm]', 'C:\\tmp\\d.bin'),
                  ('saved_file_path:[GIF]', 'C:\\tmp\\e.gif'),
                  ('saved_file_path:[Tin nhắn thoại]', 'C:\\tmp\\f.aac'),
                  ('saved_file_path:real_file.pdf', 'C:\\tmp\\real_file.pdf');
                ",
            )
            .unwrap();
        }

        let db = ZaloDb::open(&db_file).expect("reopen triggers repair");

        let msgs = db.get_messages("u_zero", thread_type::USER, 20, None).unwrap();
        let dup_rows: Vec<&DbMessage> = msgs.iter().filter(|m| m.msg_id == "dup_1").collect();
        assert_eq!(dup_rows.len(), 1);
        assert_eq!(dup_rows[0].cli_msg_id, "1795281217417");
        assert_eq!(dup_rows[0].content_text, "Winning duplicate");

        let conv = db.get_conversation("u_zero", thread_type::USER).unwrap().unwrap();
        assert_eq!(conv.last_msg_id, "m_latest");
        assert_eq!(conv.last_msg_preview, "Tin moi nhat");
        assert_eq!(conv.last_msg_sender, "Alice");
        assert_eq!(conv.last_msg_sender_uid, "u_zero");
        assert_eq!(conv.last_msg_ts, 900);
        assert_eq!(conv.unread_count, 9);

        let fts_hits = db.search_all_messages("Tin moi nhat", 10).unwrap();
        assert_eq!(fts_hits.len(), 1);
        assert_eq!(fts_hits[0].msg_id, "m_latest");

        assert_eq!(db.lookup_saved_file_path("[Hình ảnh]").unwrap(), None);
        assert_eq!(db.lookup_saved_file_path("[Video]").unwrap(), None);
        assert_eq!(db.lookup_saved_file_path("[Tệp]").unwrap(), None);
        assert_eq!(db.lookup_saved_file_path("[Tệp đính kèm]").unwrap(), None);
        assert_eq!(db.lookup_saved_file_path("[GIF]").unwrap(), None);
        assert_eq!(db.lookup_saved_file_path("[Tin nhắn thoại]").unwrap(), None);
        assert_eq!(
            db.lookup_saved_file_path("real_file.pdf").unwrap().as_deref(),
            Some(r"C:\tmp\real_file.pdf")
        );

        let conn = db.lock().unwrap();
        let orphan_count: i64 = conn
            .query_row(
                "SELECT COUNT(1) FROM messages_fts WHERE rowid NOT IN (SELECT id FROM messages)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(orphan_count, 0);
        let total_fts: i64 = conn
            .query_row("SELECT COUNT(1) FROM messages_fts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(total_fts, 2);

        drop(conn);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fts5_search_falls_back_to_infix_substring_matches() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let mut file_msg = sample_msg("c_file", "m_file", 2_000, "[Tệp]");
        file_msg.msg_type = "share.file".to_string();
        file_msg.content_json = r#"{"fileName":"2026report.pdf"}"#.to_string();

        let prefix_msg = sample_msg("c_pref", "m_pref", 1_000, "report summary");
        let phone_msg = sample_msg("c_phone", "m_phone", 3_000, "Call 0901234567 today");

        db.upsert_messages_batch(&[prefix_msg, file_msg, phone_msg])
            .unwrap();

        let report_hits = db
            .search_messages_fts(
                None,
                &MessageSearchFilter {
                    query: "report",
                    limit: 10,
                    ..Default::default()
                },
            )
            .unwrap();
        let report_ids: Vec<&str> = report_hits.iter().map(|m| m.msg_id.as_str()).collect();
        assert_eq!(report_ids, vec!["m_file", "m_pref"]);

        let phone_hits = db
            .search_messages_fts(
                None,
                &MessageSearchFilter {
                    query: "1234",
                    limit: 10,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(phone_hits.len(), 1);
        assert_eq!(phone_hits[0].msg_id, "m_phone");
    }

    #[test]
    fn user_roundtrip_preserves_pc_web_account_status_and_user_mode() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let mut u = sample_user("u_status", "Status User", true);
        u.is_active_pc = true;
        u.is_active_web = true;
        u.account_status = 2;
        u.user_mode = 3;
        db.upsert_users(&[u]).unwrap();

        let got = db.get_user("u_status").unwrap().unwrap();
        assert!(got.is_active_pc);
        assert!(got.is_active_web);
        assert_eq!(got.account_status, 2);
        assert_eq!(got.user_mode, 3);

        // Lookup upsert preserves active PC/Web flags (MAX) and non-zero account_status/user_mode when incoming is 0.
        let lookup_zero = DbUser {
            uid: "u_status".to_string(),
            display_name: "Status User".to_string(),
            is_active_pc: false,
            is_active_web: true,
            account_status: 0,
            user_mode: 0,
            updated_at: 2_000,
            ..Default::default()
        };
        db.upsert_user_lookup_preserve_friendship(&lookup_zero)
            .unwrap();

        let after_lookup = db.get_user("u_status").unwrap().unwrap();
        assert!(after_lookup.is_active_pc);
        assert!(after_lookup.is_active_web);
        assert_eq!(after_lookup.account_status, 2);
        assert_eq!(after_lookup.user_mode, 3);

        // Non-zero incoming values update account_status and user_mode.
        let mut updated = sample_user("u_status", "Status User", true);
        updated.is_active_pc = true;
        updated.is_active_web = false;
        updated.account_status = 5;
        updated.user_mode = 7;
        updated.updated_at = 3_000;
        db.upsert_users(&[updated]).unwrap();

        let after_update = db.get_user("u_status").unwrap().unwrap();
        assert!(after_update.is_active_pc);
        assert!(!after_update.is_active_web);
        assert_eq!(after_update.account_status, 5);
        assert_eq!(after_update.user_mode, 7);
    }

    #[test]
    fn upsert_message_preserves_seen_and_deliver_uids_in_extra_json() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let mut initial = sample_msg("cli-rcpt-1", "msg-rcpt-1", 100, "Receipt test");
        initial.extra_json = r##"{"seenUids":["u1","u2"],"deliverUids":["u1"],"styles":[{"start":0,"len":7,"st":"b"}],"textProperties":{"color":"#123456"}}"##.to_string();
        db.upsert_message(&initial).unwrap();

        // Empty extra_json preserves existing extra_json completely.
        let mut empty_extra = sample_msg("cli-rcpt-1", "msg-rcpt-1", 101, "Receipt test");
        empty_extra.extra_json = String::new();
        db.upsert_message(&empty_extra).unwrap();

        let after_empty = db
            .get_message("u1", thread_type::USER, "msg-rcpt-1", "")
            .unwrap()
            .unwrap();
        let v_empty: serde_json::Value = serde_json::from_str(&after_empty.extra_json).unwrap();
        assert_eq!(v_empty["seenUids"], serde_json::json!(["u1", "u2"]));
        assert_eq!(v_empty["deliverUids"], serde_json::json!(["u1"]));

        // "null" extra_json never drops seenUids, deliverUids, styles, or textProperties.
        let mut null_extra = sample_msg("cli-rcpt-1", "msg-rcpt-1", 102, "Receipt test");
        null_extra.extra_json = "null".to_string();
        db.upsert_message(&null_extra).unwrap();

        let after_null = db
            .get_message("u1", thread_type::USER, "msg-rcpt-1", "")
            .unwrap()
            .unwrap();
        let v_null: serde_json::Value = serde_json::from_str(&after_null.extra_json).unwrap();
        assert_eq!(v_null["seenUids"], serde_json::json!(["u1", "u2"]));
        assert_eq!(v_null["deliverUids"], serde_json::json!(["u1"]));
        assert_eq!(v_null["styles"][0]["st"], "b");
        assert_eq!(v_null["textProperties"]["color"], "#123456");

        // Incoming JSON object without seenUids/deliverUids/styles preserves them.
        let mut partial_extra = sample_msg("cli-rcpt-1", "msg-rcpt-1", 103, "Receipt test");
        partial_extra.extra_json = r#"{"urgency":2}"#.to_string();
        db.upsert_message(&partial_extra).unwrap();

        let after_partial = db
            .get_message("u1", thread_type::USER, "msg-rcpt-1", "")
            .unwrap()
            .unwrap();
        let v_partial: serde_json::Value = serde_json::from_str(&after_partial.extra_json).unwrap();
        assert_eq!(v_partial["urgency"], 2);
        assert_eq!(v_partial["seenUids"], serde_json::json!(["u1", "u2"]));
        assert_eq!(v_partial["deliverUids"], serde_json::json!(["u1"]));
        assert_eq!(v_partial["styles"][0]["st"], "b");
        assert_eq!(v_partial["textProperties"]["color"], "#123456");

        // Incoming JSON object with styles + overlapping UIDs unions UIDs in order.
        let mut styled_extra = sample_msg("cli-rcpt-1", "msg-rcpt-1", 104, "Receipt test");
        styled_extra.extra_json = r#"{"seenUids":["u2"," u3 ",""],"deliverUids":["u4","u1"],"styles":[{"start":0,"len":4,"st":"i"}]}"#.to_string();
        db.upsert_message(&styled_extra).unwrap();

        let after_styled = db
            .get_message("u1", thread_type::USER, "msg-rcpt-1", "")
            .unwrap()
            .unwrap();
        let v_styled: serde_json::Value = serde_json::from_str(&after_styled.extra_json).unwrap();
        assert_eq!(v_styled["seenUids"], serde_json::json!(["u1", "u2", "u3"]));
        assert_eq!(v_styled["deliverUids"], serde_json::json!(["u1", "u4"]));
        assert_eq!(v_styled["styles"][0]["st"], "i");
    }

    #[test]
    fn merge_message_receipt_uids_matches_msg_and_cli_fallback_and_reports_missing() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        // Missing message returns Ok(false).
        assert!(
            !db.merge_message_receipt_uids(
                "u1",
                thread_type::USER,
                "missing-msg",
                "missing-cli",
                &["u2".to_string()],
                &["u3".to_string()],
            )
            .unwrap()
        );

        let mut m1 = sample_msg("cli-m1", "srv-m1", 100, "Msg 1");
        m1.extra_json = r#"{"urgency":1}"#.to_string();
        let m2 = sample_msg("cli-only-2", "", 200, "Msg 2");
        db.upsert_messages_batch(&[m1, m2]).unwrap();

        // Match by msg_id.
        assert!(
            db.merge_message_receipt_uids(
                "u1",
                thread_type::USER,
                "srv-m1",
                "",
                &["u2".to_string(), " u3 ".to_string()],
                &["u2".to_string()],
            )
            .unwrap()
        );

        // Match by cli_msg_id fallback when msg_id does not match.
        assert!(
            db.merge_message_receipt_uids(
                "u1",
                thread_type::USER,
                "unknown-srv",
                "cli-m1",
                &["u3".to_string(), "u4".to_string()],
                &["u5".to_string()],
            )
            .unwrap()
        );

        // Calling again with already-present UIDs still returns Ok(true).
        assert!(
            db.merge_message_receipt_uids(
                "u1",
                thread_type::USER,
                "srv-m1",
                "",
                &["u2".to_string()],
                &[],
            )
            .unwrap()
        );

        let got_m1 = db
            .get_message("u1", thread_type::USER, "srv-m1", "")
            .unwrap()
            .unwrap();
        let extra_m1: serde_json::Value = serde_json::from_str(&got_m1.extra_json).unwrap();
        assert_eq!(extra_m1["urgency"], 1);
        assert_eq!(extra_m1["seenUids"], serde_json::json!(["u2", "u3", "u4"]));
        assert_eq!(extra_m1["deliverUids"], serde_json::json!(["u2", "u5"]));

        // Match when msg_id argument equals stored cli_msg_id.
        assert!(
            db.merge_message_receipt_uids(
                "u1",
                thread_type::USER,
                "cli-only-2",
                "",
                &[],
                &["u9".to_string()],
            )
            .unwrap()
        );
        let got_m2 = db
            .get_message("u1", thread_type::USER, "", "cli-only-2")
            .unwrap()
            .unwrap();
        let extra_m2: serde_json::Value = serde_json::from_str(&got_m2.extra_json).unwrap();
        assert_eq!(extra_m2["deliverUids"], serde_json::json!(["u9"]));
    }

    #[test]
    fn list_due_reminders_filters_by_window_board_type_and_muted() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        {
            let conn = db.lock().unwrap();
            let cache_size: i64 = conn
                .query_row("PRAGMA cache_size", [], |row| row.get(0))
                .unwrap();
            assert_eq!(cache_size, -2048);
            let autocheckpoint: i64 = conn
                .query_row("PRAGMA wal_autocheckpoint", [], |row| row.get(0))
                .unwrap();
            assert_eq!(autocheckpoint, 250);
            let idx_exists: Option<i32> = conn
                .query_row(
                    "SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = 'idx_board_items_reminder_time' LIMIT 1",
                    [],
                    |row| row.get(0),
                )
                .optional()
                .unwrap();
            assert!(idx_exists.is_some());
        }

        let conv_user = DbConversation {
            thread_id: "u_due".to_string(),
            thread_type: thread_type::USER,
            title: "Alice".to_string(),
            avatar: "https://example.com/a.jpg".to_string(),
            last_msg_id: "m1".to_string(),
            last_msg_preview: "hi".to_string(),
            last_msg_sender: "Alice".to_string(),
            last_msg_ts: 9_000,
            unread_count: 2,
            is_pinned: true,
            is_muted: false,
            is_cloud: false,
            labels_json: r#"["work"]"#.to_string(),
            updated_at: 9_500,
            is_hidden: false,
            is_archived: false,
            auto_delete_ttl: 3_600,
            unread_mentions: 1,
            last_msg_sender_uid: "u_due".to_string(),
        };
        let conv_group = DbConversation {
            thread_id: "g_due".to_string(),
            thread_type: thread_type::GROUP,
            title: "Project Sync".to_string(),
            is_muted: false,
            updated_at: 8_500,
            ..Default::default()
        };
        let conv_muted = DbConversation {
            thread_id: "g_muted".to_string(),
            thread_type: thread_type::GROUP,
            title: "Muted Group".to_string(),
            is_muted: true,
            updated_at: 8_000,
            ..Default::default()
        };
        db.upsert_conversation(&conv_user).unwrap();
        db.upsert_conversation(&conv_group).unwrap();
        db.upsert_conversation(&conv_muted).unwrap();

        let rem_edge_low = DbBoardItem {
            id: "rem_low".to_string(),
            thread_id: conv_user.thread_id.clone(),
            thread_type: conv_user.thread_type,
            board_type: 1,
            creator_id: "u_due".to_string(),
            title: "Lower boundary".to_string(),
            params_json: r#"{"repeat":0}"#.to_string(),
            start_time: 10_000,
            duration: 600,
            repeat_mode: 0,
            is_pinned: true,
            updated_at: 9_900,
        };
        let rem_edge_high = DbBoardItem {
            id: "rem_high".to_string(),
            thread_id: conv_group.thread_id.clone(),
            thread_type: conv_group.thread_type,
            board_type: 1,
            creator_id: "u_owner".to_string(),
            title: "Upper boundary".to_string(),
            params_json: r#"{"repeat":1}"#.to_string(),
            start_time: 20_000,
            duration: -1,
            repeat_mode: 1,
            is_pinned: false,
            updated_at: 19_000,
        };
        let rem_before = DbBoardItem {
            id: "rem_before".to_string(),
            thread_id: conv_user.thread_id.clone(),
            thread_type: conv_user.thread_type,
            board_type: 1,
            title: "Too early".to_string(),
            start_time: 9_999,
            ..Default::default()
        };
        let rem_after = DbBoardItem {
            id: "rem_after".to_string(),
            thread_id: conv_user.thread_id.clone(),
            thread_type: conv_user.thread_type,
            board_type: 1,
            title: "Too late".to_string(),
            start_time: 20_001,
            ..Default::default()
        };
        let non_reminder_topic = DbBoardItem {
            id: "topic_in_window".to_string(),
            thread_id: conv_group.thread_id.clone(),
            thread_type: conv_group.thread_type,
            board_type: 4,
            title: "Note/Topic".to_string(),
            start_time: 15_000,
            ..Default::default()
        };
        let muted_reminder = DbBoardItem {
            id: "rem_muted".to_string(),
            thread_id: conv_muted.thread_id.clone(),
            thread_type: conv_muted.thread_type,
            board_type: 1,
            title: "Muted".to_string(),
            start_time: 15_000,
            ..Default::default()
        };
        let orphan_reminder = DbBoardItem {
            id: "rem_orphan".to_string(),
            thread_id: "missing_conv".to_string(),
            thread_type: thread_type::USER,
            board_type: 1,
            title: "Orphan".to_string(),
            start_time: 15_000,
            ..Default::default()
        };

        db.replace_board_items(
            &conv_user.thread_id,
            conv_user.thread_type,
            &[rem_edge_low.clone(), rem_before, rem_after],
        )
        .unwrap();
        db.replace_board_items(
            &conv_group.thread_id,
            conv_group.thread_type,
            &[rem_edge_high.clone(), non_reminder_topic],
        )
        .unwrap();
        db.replace_board_items(
            &conv_muted.thread_id,
            conv_muted.thread_type,
            &[muted_reminder],
        )
        .unwrap();
        db.replace_board_items("missing_conv", thread_type::USER, &[orphan_reminder])
            .unwrap();

        let due = db.list_due_reminders(10_000, 20_000).unwrap();
        assert_eq!(due, vec![(conv_user, rem_edge_low), (conv_group, rem_edge_high)]);
    }

    #[test]
    fn trim_memory_checkpoints_wal_and_shrinks_without_error() {
        let dir = std::env::temp_dir().join(format!(
            "zalorust_trim_memory_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db_file = dir.join("zalo.db");

        {
            let db = ZaloDb::open(&db_file).expect("open file db");
            db.upsert_users(&[sample_user("u1", "Alice", true)])
                .unwrap();
            db.trim_memory();
            let got = db.get_user("u1").unwrap().unwrap();
            assert_eq!(got.display_name, "Alice");
        }

        let mem_db = ZaloDb::open_in_memory().expect("open memory db");
        mem_db.trim_memory();

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn schema_v11_migrates_to_v12_and_preserves_existing_rows() {
        let dir = std::env::temp_dir().join(format!(
            "zalorust_v11_to_v12_migration_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db_file = dir.join("zalo.db");
        std::fs::create_dir_all(&dir).expect("create temp dir");

        {
            let conn = Connection::open(&db_file).expect("seed v11 db");
            conn.execute_batch(
                "
                CREATE TABLE users (
                    uid TEXT PRIMARY KEY,
                    display_name TEXT NOT NULL,
                    zalo_name TEXT NOT NULL,
                    avatar TEXT NOT NULL,
                    phone TEXT NOT NULL DEFAULT '',
                    status TEXT NOT NULL DEFAULT '',
                    gender INTEGER NOT NULL DEFAULT 0,
                    dob INTEGER NOT NULL DEFAULT 0,
                    is_friend INTEGER NOT NULL DEFAULT 0,
                    last_action_time INTEGER NOT NULL DEFAULT 0,
                    updated_at INTEGER NOT NULL,
                    alias TEXT NOT NULL DEFAULT '',
                    is_blocked INTEGER NOT NULL DEFAULT 0,
                    cover TEXT NOT NULL DEFAULT '',
                    sdob TEXT NOT NULL DEFAULT '',
                    is_close_friend INTEGER NOT NULL DEFAULT 0,
                    account_type INTEGER NOT NULL DEFAULT 0,
                    oa_info_json TEXT NOT NULL DEFAULT '',
                    biz_pkg_json TEXT NOT NULL DEFAULT '',
                    is_active_pc INTEGER NOT NULL DEFAULT 0,
                    is_active_web INTEGER NOT NULL DEFAULT 0,
                    account_status INTEGER NOT NULL DEFAULT 0,
                    user_mode INTEGER NOT NULL DEFAULT 0
                );
                CREATE TABLE kv_meta (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );
                INSERT INTO kv_meta (key, value) VALUES ('schema_version', '11');
                INSERT INTO users (uid, display_name, zalo_name, avatar, updated_at)
                    VALUES ('u11', 'User Eleven', 'u11_z', 'https://u11.jpg', 1100);
                ",
            )
            .expect("seed v11 schema");
        }

        {
            let db = ZaloDb::open(&db_file).expect("migrate v11 to v12");
            assert_eq!(
                db.get_kv("schema_version").unwrap().as_deref(),
                Some("12")
            );
            let existing = db.get_user("u11").unwrap().expect("u11 preserved");
            assert_eq!(existing.display_name, "User Eleven");
            assert_eq!(existing.username, "");
            assert_eq!(existing.bgavatar, "");

            let mut updated = existing.clone();
            updated.username = "user_eleven".to_string();
            updated.bgavatar = "https://cdn.example/bg11.jpg".to_string();
            updated.updated_at = 1200;
            db.upsert_users(&[updated]).unwrap();

            let partial = DbUser {
                uid: "u11".to_string(),
                display_name: "User Eleven Renamed".to_string(),
                updated_at: 1300,
                ..Default::default()
            };
            db.upsert_user_lookup_preserve_friendship(&partial).unwrap();

            let after = db.get_user("u11").unwrap().unwrap();
            assert_eq!(after.display_name, "User Eleven Renamed");
            assert_eq!(after.username, "user_eleven");
            assert_eq!(after.bgavatar, "https://cdn.example/bg11.jpg");

            db.set_kv("schema_version", "99").unwrap();
        }

        {
            let db = ZaloDb::open(&db_file).expect("reopen higher schema version");
            assert_eq!(db.get_kv("schema_version").unwrap().as_deref(), Some("99"));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn upsert_authoritative_profile_overwrites_cleared_fields_and_preserves_local_state() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        db.upsert_authoritative_profile(&DbUser::default()).unwrap();
        assert!(db.list_all_users().unwrap().is_empty());

        let initial = DbUser {
            uid: "u_auth".to_string(),
            display_name: "Old Name".to_string(),
            zalo_name: "old_zalo".to_string(),
            avatar: "https://cdn.example/old_avt.jpg".to_string(),
            phone: "0909123456".to_string(),
            status: "hi".to_string(),
            gender: 1,
            dob: 19950101,
            is_friend: true,
            last_action_time: 50_000,
            updated_at: 1_000,
            alias: "Local Bestie".to_string(),
            is_blocked: true,
            cover: "https://cdn.example/old_cover.jpg".to_string(),
            sdob: "01/01/1995".to_string(),
            is_close_friend: true,
            account_type: 2,
            oa_info_json: r#"{"oa":1}"#.to_string(),
            biz_pkg_json: r#"{"pkg":1}"#.to_string(),
            is_active_pc: true,
            is_active_web: true,
            account_status: 1,
            user_mode: 2,
            username: "alice_vn".to_string(),
            bgavatar: "https://cdn.example/old_bg.jpg".to_string(),
        };
        db.upsert_users(&[initial]).unwrap();

        let cleared = DbUser {
            uid: "u_auth".to_string(),
            display_name: "New Name".to_string(),
            zalo_name: "new_zalo".to_string(),
            avatar: String::new(),
            phone: String::new(),
            status: String::new(),
            gender: 0,
            dob: 0,
            is_friend: false,
            last_action_time: 0,
            updated_at: 2_000,
            alias: "ShouldNotOverwrite".to_string(),
            is_blocked: false,
            cover: String::new(),
            sdob: String::new(),
            is_close_friend: false,
            account_type: 0,
            oa_info_json: String::new(),
            biz_pkg_json: String::new(),
            is_active_pc: false,
            is_active_web: false,
            account_status: 0,
            user_mode: 0,
            username: String::new(),
            bgavatar: String::new(),
        };
        db.upsert_authoritative_profile(&cleared).unwrap();

        let got = db.get_user("u_auth").unwrap().unwrap();
        assert_eq!(got.display_name, "New Name");
        assert_eq!(got.zalo_name, "new_zalo");
        assert_eq!(got.avatar, "");
        assert_eq!(got.status, "");
        assert_eq!(got.gender, 0);
        assert_eq!(got.dob, 0);
        assert_eq!(got.sdob, "");
        assert_eq!(got.cover, "");
        assert_eq!(got.user_mode, 0);
        assert_eq!(got.account_status, 0);
        assert!(!got.is_active_pc);
        assert!(!got.is_active_web);
        assert_eq!(got.account_type, 0);
        assert_eq!(got.oa_info_json, "");
        assert_eq!(got.biz_pkg_json, "");
        assert!(!got.is_friend);
        assert_eq!(got.updated_at, 2_000);
        assert_eq!(got.phone, "0909123456");
        assert_eq!(got.username, "alice_vn");
        assert_eq!(got.bgavatar, "https://cdn.example/old_bg.jpg");
        assert_eq!(got.last_action_time, 50_000);
        assert_eq!(got.alias, "Local Bestie");
        assert!(got.is_close_friend);
        assert!(got.is_blocked);

        let updated = DbUser {
            uid: "u_auth".to_string(),
            display_name: "New Name".to_string(),
            zalo_name: "new_zalo".to_string(),
            avatar: "https://cdn.example/new_avt.jpg".to_string(),
            phone: "0988777666".to_string(),
            username: "alice_updated".to_string(),
            bgavatar: "https://cdn.example/new_bg.jpg".to_string(),
            last_action_time: 80_000,
            is_friend: true,
            updated_at: 3_000,
            ..Default::default()
        };
        db.upsert_authoritative_profile(&updated).unwrap();

        let got2 = db.get_user("u_auth").unwrap().unwrap();
        assert_eq!(got2.phone, "0988777666");
        assert_eq!(got2.username, "alice_updated");
        assert_eq!(got2.bgavatar, "https://cdn.example/new_bg.jpg");
        assert_eq!(got2.last_action_time, 80_000);
        assert!(got2.is_friend);
        assert_eq!(got2.alias, "Local Bestie");

        let backup_json = db.export_full_backup_json().unwrap();
        let restored_db = ZaloDb::open_in_memory().expect("open restore target");
        restored_db.import_backup_json(&backup_json).unwrap();
        let restored = restored_db.get_user("u_auth").unwrap().unwrap();
        assert_eq!(restored.username, "alice_updated");
        assert_eq!(restored.bgavatar, "https://cdn.example/new_bg.jpg");

        let legacy_backup = r#"{
            "version": 1,
            "users": [{
                "uid": "u_legacy",
                "display_name": "Legacy",
                "zalo_name": "legacy_z",
                "avatar": "",
                "phone": "",
                "status": "",
                "gender": 0,
                "dob": 0,
                "is_friend": false,
                "last_action_time": 0,
                "updated_at": 100
            }]
        }"#;
        restored_db.import_backup_json(legacy_backup).unwrap();
        let legacy_user = restored_db.get_user("u_legacy").unwrap().unwrap();
        assert_eq!(legacy_user.username, "");
        assert_eq!(legacy_user.bgavatar, "");
    }

    #[test]
    fn upsert_conversation_if_missing_inserts_new_and_preserves_existing() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let blank = DbConversation {
            thread_id: "   ".to_string(),
            ..Default::default()
        };
        assert!(!db.upsert_conversation_if_missing(&blank).unwrap());

        let initial = DbConversation {
            thread_id: "u_conv".to_string(),
            thread_type: thread_type::USER,
            title: "Alice".to_string(),
            avatar: "https://cdn.example/a.jpg".to_string(),
            last_msg_id: "m_100".to_string(),
            last_msg_preview: "Local preview".to_string(),
            last_msg_sender: "Alice".to_string(),
            last_msg_ts: 10_000,
            unread_count: 5,
            is_pinned: true,
            is_muted: true,
            is_cloud: false,
            labels_json: r#"["vip"]"#.to_string(),
            updated_at: 10_500,
            is_hidden: true,
            is_archived: true,
            auto_delete_ttl: 3_600,
            unread_mentions: 2,
            last_msg_sender_uid: "u_conv".to_string(),
        };
        assert!(db.upsert_conversation_if_missing(&initial).unwrap());
        db.upsert_draft("u_conv", thread_type::USER, "Unsent local draft", 10_600)
            .unwrap();

        let incoming_overwrite_attempt = DbConversation {
            thread_id: "u_conv".to_string(),
            thread_type: thread_type::USER,
            title: "Changed Title".to_string(),
            avatar: "https://cdn.example/other.jpg".to_string(),
            last_msg_id: "m_200".to_string(),
            last_msg_preview: "Synced preview".to_string(),
            last_msg_sender: "Other".to_string(),
            last_msg_ts: 20_000,
            unread_count: 0,
            is_pinned: false,
            is_muted: false,
            is_cloud: true,
            labels_json: "[]".to_string(),
            updated_at: 20_500,
            is_hidden: false,
            is_archived: false,
            auto_delete_ttl: 0,
            unread_mentions: 0,
            last_msg_sender_uid: "u_other".to_string(),
        };
        assert!(
            !db.upsert_conversation_if_missing(&incoming_overwrite_attempt)
                .unwrap()
        );

        let stored = db
            .get_conversation("u_conv", thread_type::USER)
            .unwrap()
            .unwrap();
        assert_eq!(stored, initial);
        assert_eq!(
            db.load_all_drafts().unwrap(),
            vec![(
                "u_conv".to_string(),
                thread_type::USER,
                "Unsent local draft".to_string()
            )]
        );

        let same_id_group = DbConversation {
            thread_id: "u_conv".to_string(),
            thread_type: thread_type::GROUP,
            title: "Group With Same Id".to_string(),
            updated_at: 30_000,
            ..Default::default()
        };
        assert!(db.upsert_conversation_if_missing(&same_id_group).unwrap());
        assert_eq!(
            db.get_conversation("u_conv", thread_type::GROUP)
                .unwrap()
                .unwrap()
                .title,
            "Group With Same Id"
        );
    }

    #[test]
    fn sync_message_fts_uses_rowid_index_and_replaces_updated_text() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        {
            let conn = db.lock().unwrap();
            let mut explain_stmt = conn
                .prepare("EXPLAIN QUERY PLAN DELETE FROM messages_fts WHERE rowid = ?1")
                .unwrap();
            let plan_details = collect_rows(
                explain_stmt
                    .query_map([1_i64], |row| row.get::<_, String>(3))
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(plan_details.len(), 1);
            let detail_upper = plan_details[0].to_ascii_uppercase();
            assert!(
                detail_upper.contains("VIRTUAL TABLE INDEX") && detail_upper.ends_with(":="),
                "expected FTS5 rowid equality index lookup, got: {}",
                plan_details[0]
            );

            let mut scan_stmt = conn
                .prepare(
                    "EXPLAIN QUERY PLAN DELETE FROM messages_fts WHERE rowid = ?1 OR msg_key = ?2",
                )
                .unwrap();
            let scan_details = collect_rows(
                scan_stmt
                    .query_map(params![1_i64, "u1:0:cli-fts-update"], |row| {
                        row.get::<_, String>(3)
                    })
                    .unwrap(),
            )
            .unwrap();
            assert!(
                scan_details.iter().all(|d| !d.ends_with(":=")),
                "expected OR msg_key query to degrade to unindexed scan: {scan_details:?}"
            );
        }

        let mut msg = sample_msg("cli-fts-update", "m-fts-update", 1_000, "Original alpha payload");
        msg.content_json = "{}".to_string();
        db.upsert_message(&msg).unwrap();

        msg.content_text = "Updated omega payload".to_string();
        db.upsert_message(&msg).unwrap();

        let expected_key = make_msg_key(
            &msg.thread_id,
            msg.thread_type,
            &msg.msg_id,
            &msg.cli_msg_id,
        );
        {
            let conn = db.lock().unwrap();
            let fts_count: i64 = conn
                .query_row(
                    "SELECT COUNT(1) FROM messages_fts WHERE msg_key = ?1",
                    [expected_key.as_str()],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(fts_count, 1);
        }

        let new_hits = db
            .search_messages_fts(
                None,
                &MessageSearchFilter {
                    query: "omega",
                    limit: 10,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(new_hits.len(), 1);
        assert_eq!(new_hits[0].msg_id, "m-fts-update");
        assert_eq!(new_hits[0].content_text, "Updated omega payload");

        let old_hits = db
            .search_messages_fts(
                None,
                &MessageSearchFilter {
                    query: "alpha",
                    limit: 10,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(old_hits.is_empty());
    }

    #[test]
    fn cloud_cursor_cleanup_and_boundary_msg_id_queries_ignore_empty_and_zero() {
        let db = ZaloDb::open_in_memory().unwrap();
        let make_msg = |cli_id: &str, msg_id: &str, ts: i64| DbMessage {
            thread_id: "g_cloud".into(),
            thread_type: thread_type::GROUP,
            cli_msg_id: cli_id.into(),
            msg_id: msg_id.into(),
            ts,
            content_text: format!("msg {cli_id}"),
            content_json: "{}".into(),
            ..Default::default()
        };

        db.upsert_conversation(&DbConversation {
            thread_id: "g_cloud".into(),
            thread_type: thread_type::GROUP,
            title: "Cloud Group".into(),
            ..Default::default()
        })
        .unwrap();

        db.upsert_message(&make_msg("c_empty", "", 500)).unwrap();
        db.upsert_message(&make_msg("c_zero", "0", 900)).unwrap();
        db.upsert_message(&make_msg("c_old", "1001", 1_000)).unwrap();
        db.upsert_message(&make_msg("c_new", "2002", 2_000)).unwrap();
        db.upsert_message(&make_msg("c_zero_new", "0", 3_000))
            .unwrap();

        assert_eq!(
            db.get_oldest_message_id("g_cloud", thread_type::GROUP)
                .unwrap()
                .as_deref(),
            Some("1001")
        );
        assert_eq!(
            db.get_newest_message_id("g_cloud", thread_type::GROUP)
                .unwrap()
                .as_deref(),
            Some("2002")
        );

        db.upsert_cloud_cursor("g_cloud", thread_type::GROUP, "1001", true)
            .unwrap();
        db.upsert_cloud_cursor("u_keep", thread_type::USER, "555", true)
            .unwrap();

        assert!(db
            .delete_conversation("g_cloud", thread_type::GROUP)
            .unwrap());
        let remaining = db.load_all_cloud_cursors().unwrap();
        assert_eq!(remaining, vec![("u_keep".into(), 0, "555".into(), true)]);

        db.delete_cloud_cursor("u_keep", thread_type::USER).unwrap();
        assert!(db.load_all_cloud_cursors().unwrap().is_empty());
    }

    #[test]
    fn newest_continuous_message_id_ignores_raw_cmd_122_and_zero() {
        let db = ZaloDb::open_in_memory().unwrap();
        let make_msg = |thread_id: &str, cli_id: &str, msg_id: &str, ts: i64, raw_cmd: i32| DbMessage {
            thread_id: thread_id.into(),
            thread_type: thread_type::USER,
            cli_msg_id: cli_id.into(),
            msg_id: msg_id.into(),
            ts,
            raw_cmd,
            content_text: format!("msg {cli_id}"),
            content_json: "{}".into(),
            ..Default::default()
        };

        db.upsert_message(&make_msg("u_cont", "c1", "100", 1_000, 0))
            .unwrap();
        db.upsert_message(&make_msg("u_cont", "c2", "200", 2_000, 501))
            .unwrap();
        db.upsert_message(&make_msg("u_cont", "c_zero", "0", 2_500, 0))
            .unwrap();
        db.upsert_message(&make_msg("u_cont", "c_empty", "", 2_600, 0))
            .unwrap();
        db.upsert_message(&make_msg("u_cont", "c_preload", "300", 3_000, 122))
            .unwrap();
        let mut deleted_newest = make_msg("u_cont", "c_del", "400", 4_000, 0);
        deleted_newest.is_deleted = true;
        db.upsert_message(&deleted_newest).unwrap();

        assert_eq!(
            db.get_newest_message_id("u_cont", thread_type::USER)
                .unwrap()
                .as_deref(),
            Some("300")
        );
        assert_eq!(
            db.get_newest_continuous_message_id("u_cont", thread_type::USER)
                .unwrap()
                .as_deref(),
            Some("200")
        );

        db.upsert_message(&make_msg("u_only_122", "c1", "0", 1_000, 0))
            .unwrap();
        db.upsert_message(&make_msg("u_only_122", "c2", "999", 2_000, 122))
            .unwrap();
        assert_eq!(
            db.get_newest_continuous_message_id("u_only_122", thread_type::USER)
                .unwrap(),
            None
        );
    }

    #[test]
    fn oldest_message_ids_returns_ascending_ids_skipping_deleted_empty_and_zero() {
        let db = ZaloDb::open_in_memory().unwrap();
        let make_msg = |cli_id: &str, msg_id: &str, ts: i64, is_deleted: bool| DbMessage {
            thread_id: "g_old".into(),
            thread_type: thread_type::GROUP,
            cli_msg_id: cli_id.into(),
            msg_id: msg_id.into(),
            ts,
            is_deleted,
            content_text: format!("msg {cli_id}"),
            content_json: "{}".into(),
            ..Default::default()
        };

        db.upsert_message(&make_msg("c3", "300", 3_000, false))
            .unwrap();
        db.upsert_message(&make_msg("c_del", "50", 200, true))
            .unwrap();
        db.upsert_message(&make_msg("c_empty", "", 400, false))
            .unwrap();
        db.upsert_message(&make_msg("c_zero", "0", 500, false))
            .unwrap();
        db.upsert_message(&make_msg("c1", "100", 1_000, false))
            .unwrap();
        db.upsert_message(&make_msg("c2a", "150a", 1_500, false))
            .unwrap();
        db.upsert_message(&make_msg("c2b", "150b", 1_500, false))
            .unwrap();
        db.upsert_message(&make_msg("c4", "400", 4_000, false))
            .unwrap();

        assert!(
            db.get_oldest_message_ids("g_old", thread_type::GROUP, 0)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            db.get_oldest_message_ids("g_old", thread_type::GROUP, 3)
                .unwrap(),
            vec!["100", "150a", "150b"]
        );
        assert_eq!(
            db.get_oldest_message_ids("g_old", thread_type::GROUP, 10)
                .unwrap(),
            vec!["100", "150a", "150b", "300", "400"]
        );
    }

    #[test]
    fn numeric_message_id_queries_skip_synthetic_zero_empty_deleted_and_preload() {
        let db = ZaloDb::open_in_memory().unwrap();
        let make_msg = |thread_id: &str,
                        thread_type: i32,
                        cli_id: &str,
                        msg_id: &str,
                        ts: i64,
                        raw_cmd: i32,
                        is_deleted: bool| DbMessage {
            thread_id: thread_id.into(),
            thread_type,
            cli_msg_id: cli_id.into(),
            msg_id: msg_id.into(),
            ts,
            raw_cmd,
            is_deleted,
            content_text: format!("msg {cli_id}"),
            content_json: "{}".into(),
            ..Default::default()
        };

        db.upsert_message(&make_msg("g_num", thread_type::GROUP, "c_del_old", "50", 100, 0, true))
            .unwrap();
        db.upsert_message(&make_msg("g_num", thread_type::GROUP, "c_empty", "", 200, 0, false))
            .unwrap();
        db.upsert_message(&make_msg("g_num", thread_type::GROUP, "c_zero", "0", 300, 0, false))
            .unwrap();
        db.upsert_message(&make_msg(
            "g_num",
            thread_type::GROUP,
            "c_join",
            "gev_join_1795600376797",
            400,
            0,
            false,
        ))
        .unwrap();
        db.upsert_message(&make_msg("g_num", thread_type::GROUP, "c_alpha", "150a", 500, 0, false))
            .unwrap();
        db.upsert_message(&make_msg("g_num", thread_type::GROUP, "c1", "100", 1_000, 0, false))
            .unwrap();
        db.upsert_message(&make_msg("g_num", thread_type::GROUP, "c2a", "150", 1_500, 0, false))
            .unwrap();
        db.upsert_message(&make_msg("g_num", thread_type::GROUP, "c2b", "151", 1_500, 0, false))
            .unwrap();
        db.upsert_message(&make_msg("g_num", thread_type::GROUP, "c3", "200", 2_000, 501, false))
            .unwrap();
        db.upsert_message(&make_msg("g_num", thread_type::GROUP, "c_122", "300", 3_000, 122, false))
            .unwrap();
        db.upsert_message(&make_msg(
            "g_num",
            thread_type::GROUP,
            "c_leave",
            "gev_leave_1795600376800",
            4_000,
            0,
            false,
        ))
        .unwrap();
        db.upsert_message(&make_msg("g_num", thread_type::GROUP, "c_del_new", "400", 5_000, 0, true))
            .unwrap();

        assert_eq!(
            db.get_oldest_numeric_message_id("g_num", thread_type::GROUP)
                .unwrap()
                .as_deref(),
            Some("100")
        );
        assert_eq!(
            db.get_newest_numeric_message_id("g_num", thread_type::GROUP)
                .unwrap()
                .as_deref(),
            Some("300")
        );
        assert_eq!(
            db.get_newest_continuous_numeric_message_id("g_num", thread_type::GROUP)
                .unwrap()
                .as_deref(),
            Some("200")
        );
        assert!(
            db.get_oldest_numeric_message_ids("g_num", thread_type::GROUP, 0)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            db.get_oldest_numeric_message_ids("g_num", thread_type::GROUP, 3)
                .unwrap(),
            vec!["100", "150", "151"]
        );
        assert_eq!(
            db.get_oldest_numeric_message_ids("g_num", thread_type::GROUP, 10)
                .unwrap(),
            vec!["100", "150", "151", "200", "300"]
        );

        db.upsert_message(&make_msg(
            "u_syn_only",
            thread_type::USER,
            "s1",
            "gev_join_1795600376797",
            1_000,
            0,
            false,
        ))
        .unwrap();
        db.upsert_message(&make_msg(
            "u_syn_only",
            thread_type::USER,
            "s2",
            "gev_leave_1795600376800",
            2_000,
            0,
            false,
        ))
        .unwrap();
        db.upsert_message(&make_msg(
            "u_syn_only",
            thread_type::USER,
            "s3",
            "150a",
            3_000,
            0,
            false,
        ))
        .unwrap();
        db.upsert_message(&make_msg("u_syn_only", thread_type::USER, "s4", "", 4_000, 0, false))
            .unwrap();
        db.upsert_message(&make_msg("u_syn_only", thread_type::USER, "s5", "0", 5_000, 0, false))
            .unwrap();
        db.upsert_message(&make_msg(
            "u_syn_only",
            thread_type::USER,
            "s6",
            "900",
            6_000,
            0,
            true,
        ))
        .unwrap();

        assert_eq!(
            db.get_oldest_numeric_message_id("u_syn_only", thread_type::USER)
                .unwrap(),
            None
        );
        assert_eq!(
            db.get_newest_numeric_message_id("u_syn_only", thread_type::USER)
                .unwrap(),
            None
        );
        assert_eq!(
            db.get_newest_continuous_numeric_message_id("u_syn_only", thread_type::USER)
                .unwrap(),
            None
        );
        assert!(
            db.get_oldest_numeric_message_ids("u_syn_only", thread_type::USER, 5)
                .unwrap()
                .is_empty()
        );

        db.upsert_message(&make_msg(
            "u_num_122_only",
            thread_type::USER,
            "p1",
            "gev_join_1795600376797",
            1_000,
            0,
            false,
        ))
        .unwrap();
        db.upsert_message(&make_msg(
            "u_num_122_only",
            thread_type::USER,
            "p2",
            "999",
            2_000,
            122,
            false,
        ))
        .unwrap();
        assert_eq!(
            db.get_newest_numeric_message_id("u_num_122_only", thread_type::USER)
                .unwrap()
                .as_deref(),
            Some("999")
        );
        assert_eq!(
            db.get_newest_continuous_numeric_message_id("u_num_122_only", thread_type::USER)
                .unwrap(),
            None
        );
    }

    #[test]
    fn get_oldest_message_ts_and_count_handles_empty_deleted_and_non_positive_ts() {
        let db = ZaloDb::open_in_memory().unwrap();
        let make_msg = |thread_id: &str,
                        thread_type: i32,
                        cli_id: &str,
                        msg_id: &str,
                        ts: i64,
                        is_deleted: bool| DbMessage {
            thread_id: thread_id.into(),
            thread_type,
            cli_msg_id: cli_id.into(),
            msg_id: msg_id.into(),
            ts,
            is_deleted,
            content_text: format!("msg {cli_id}"),
            content_json: "{}".into(),
            ..Default::default()
        };

        assert_eq!(
            db.get_oldest_message_ts_and_count("empty_thread", thread_type::USER)
                .unwrap(),
            (None, 0)
        );

        db.upsert_message(&make_msg("u_nonpos", thread_type::USER, "c_zero", "1", 0, false))
            .unwrap();
        db.upsert_message(&make_msg("u_nonpos", thread_type::USER, "c_neg", "2", -50, false))
            .unwrap();
        db.upsert_message(&make_msg("u_nonpos", thread_type::USER, "c_del", "3", 500, true))
            .unwrap();
        assert_eq!(
            db.get_oldest_message_ts_and_count("u_nonpos", thread_type::USER)
                .unwrap(),
            (None, 2)
        );

        db.upsert_message(&make_msg("g_meta", thread_type::GROUP, "g_del_old", "10", 50, true))
            .unwrap();
        db.upsert_message(&make_msg("g_meta", thread_type::GROUP, "g_zero", "11", 0, false))
            .unwrap();
        db.upsert_message(&make_msg("g_meta", thread_type::GROUP, "g_neg", "12", -10, false))
            .unwrap();
        db.upsert_message(&make_msg("g_meta", thread_type::GROUP, "g_first", "13", 1_000, false))
            .unwrap();
        db.upsert_message(&make_msg("g_meta", thread_type::GROUP, "g_second", "14", 2_500, false))
            .unwrap();
        db.upsert_message(&make_msg("g_meta", thread_type::GROUP, "g_del_new", "15", 3_000, true))
            .unwrap();
        db.upsert_message(&make_msg("g_meta", thread_type::USER, "u_other_type", "16", 10, false))
            .unwrap();

        assert_eq!(
            db.get_oldest_message_ts_and_count("g_meta", thread_type::GROUP)
                .unwrap(),
            (Some(1_000), 4)
        );
    }

    #[test]
    fn find_local_common_groups_matches_exact_uid_without_substring_false_positives() {
        let db = ZaloDb::open_in_memory().unwrap();

        assert!(db.find_local_common_groups("").unwrap().is_empty());
        assert!(db.find_local_common_groups("   ").unwrap().is_empty());

        db.upsert_groups(&[
            DbGroup {
                group_id: "g_z_exact_ids".into(),
                name: "Exact member_ids".into(),
                member_ids: vec!["123".into(), "456".into()],
                ..Default::default()
            },
            DbGroup {
                group_id: "g_a_fallback_uid".into(),
                name: "Fallback DbGroupMember uid".into(),
                members: vec![DbGroupMember {
                    uid: "123".into(),
                    display_name: "Alice".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            DbGroup {
                group_id: "g_substr_only".into(),
                name: "Substring trap".into(),
                member_ids: vec!["12345".into(), "9123".into()],
                members: vec![DbGroupMember {
                    uid: "12345".into(),
                    display_name: "Trap".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        ])
        .unwrap();

        {
            let conn = db.lock().unwrap();
            conn.execute(
                "INSERT INTO groups (group_id, name, avatar, member_ids_json, members_json, updated_at) \
                 VALUES (?1, ?2, '', '[]', ?3, 100)",
                params![
                    "g_m_raw_id",
                    "Raw id object",
                    r#"[{"id":"123"},{"userId":"999"}]"#
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO groups (group_id, name, avatar, member_ids_json, members_json, updated_at) \
                 VALUES (?1, ?2, '', '[]', ?3, 100)",
                params![
                    "g_n_raw_user_id",
                    "Raw userId and string",
                    r#"["999",{"userId":123}]"#
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO groups (group_id, name, avatar, member_ids_json, members_json, updated_at) \
                 VALUES (?1, ?2, '', '[]', ?3, 100)",
                params![
                    "g_s_str_elem",
                    "String element",
                    r#"[" 123 ","12345"]"#
                ],
            )
            .unwrap();
        }

        let got = db.find_local_common_groups(" 123 ").unwrap();
        assert_eq!(
            got,
            vec![
                "g_a_fallback_uid".to_string(),
                "g_m_raw_id".to_string(),
                "g_n_raw_user_id".to_string(),
                "g_s_str_elem".to_string(),
                "g_z_exact_ids".to_string(),
            ]
        );
    }

    #[test]
    fn upsert_users_gender_rule_preserves_on_negative_and_stub_zero_while_updating_unknown() {
        let db = ZaloDb::open_in_memory().unwrap();

        let mut female = sample_user("u_f", "Female", true);
        female.gender = 1;
        db.upsert_users(&[female]).unwrap();

        // Incoming missing-key gender (-1) preserves Female (1).
        let mut missing_gender = sample_user("u_f", "Female", true);
        missing_gender.gender = -1;
        missing_gender.updated_at = 2_000;
        db.upsert_users(&[missing_gender]).unwrap();
        assert_eq!(db.get_user("u_f").unwrap().unwrap().gender, 1);

        // Partial DbUser stub with default gender (0) preserves Female (1).
        let stub_zero = DbUser {
            uid: "u_f".into(),
            display_name: "Female Partial".into(),
            is_friend: true,
            updated_at: 3_000,
            ..Default::default()
        };
        db.upsert_users(&[stub_zero]).unwrap();
        assert_eq!(db.get_user("u_f").unwrap().unwrap().gender, 1);

        // Stored unknown (-1) updates cleanly to Male (0) and then Female (1).
        let mut unknown = sample_user("u_unk", "Unknown", true);
        unknown.gender = -1;
        db.upsert_users(&[unknown]).unwrap();
        assert_eq!(db.get_user("u_unk").unwrap().unwrap().gender, -1);

        let mut male = sample_user("u_unk", "Unknown", true);
        male.gender = 0;
        male.updated_at = 2_000;
        db.upsert_users(&[male]).unwrap();
        assert_eq!(db.get_user("u_unk").unwrap().unwrap().gender, 0);

        let mut male_to_female = sample_user("u_unk", "Unknown", true);
        male_to_female.gender = 1;
        male_to_female.updated_at = 3_000;
        db.upsert_users(&[male_to_female]).unwrap();
        assert_eq!(db.get_user("u_unk").unwrap().unwrap().gender, 1);
    }

    #[test]
    fn upsert_user_lookup_preserve_friendship_preserves_active_pc_and_web() {
        let db = ZaloDb::open_in_memory().unwrap();

        let mut active = sample_user("u_active", "Active", true);
        active.is_active_pc = true;
        active.is_active_web = true;
        db.upsert_users(&[active]).unwrap();

        let lookup_false = DbUser {
            uid: "u_active".into(),
            display_name: "Active Lookup".into(),
            is_active_pc: false,
            is_active_web: false,
            updated_at: 2_000,
            ..Default::default()
        };
        db.upsert_user_lookup_preserve_friendship(&lookup_false)
            .unwrap();

        let got = db.get_user("u_active").unwrap().unwrap();
        assert!(got.is_active_pc);
        assert!(got.is_active_web);
        assert!(got.is_friend);
    }

    #[test]
    fn set_user_alias_trims_whitespace_on_uid() {
        let db = ZaloDb::open_in_memory().unwrap();

        assert!(db.set_user_alias("  u_trim  ", "Anh B").unwrap());
        let inserted = db.get_user("u_trim").unwrap().expect("trimmed uid inserted");
        assert_eq!(inserted.uid, "u_trim");
        assert_eq!(inserted.alias, "Anh B");
        assert!(db.get_user("  u_trim  ").unwrap().is_none());

        assert!(db.set_user_alias("\tu_trim\n", "Anh B Updated").unwrap());
        let updated = db.get_user("u_trim").unwrap().unwrap();
        assert_eq!(updated.alias, "Anh B Updated");
    }

    #[test]
    fn msg_id_zero_does_not_collide_on_upsert_or_startup_repair() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let m1 = sample_msg("cli_zero_1", "0", 1_000, "First zero msg_id");
        let m2 = sample_msg("cli_zero_2", "0", 2_000, "Second zero msg_id");
        db.upsert_messages_batch(&[m1, m2]).unwrap();

        let stored = db.get_messages("u1", thread_type::USER, 20, None).unwrap();
        assert_eq!(stored.len(), 2);
        assert_eq!(stored[0].cli_msg_id, "cli_zero_1");
        assert_eq!(stored[0].msg_id, "");
        assert_eq!(stored[1].cli_msg_id, "cli_zero_2");
        assert_eq!(stored[1].msg_id, "");

        assert!(db
            .get_message("u1", thread_type::USER, "0", "")
            .unwrap()
            .is_none());
        let got_2 = db
            .get_message("u1", thread_type::USER, "0", "cli_zero_2")
            .unwrap()
            .expect("lookup by cli_msg_id ignores msg_id='0'");
        assert_eq!(got_2.cli_msg_id, "cli_zero_2");

        assert!(!db
            .mark_recalled("u1", thread_type::USER, "0", "")
            .unwrap());
        assert!(db
            .mark_deleted("u1", thread_type::USER, "0", "cli_zero_2")
            .unwrap());
        let remaining = db.get_messages("u1", thread_type::USER, 20, None).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].cli_msg_id, "cli_zero_1");

        let dir = std::env::temp_dir().join(format!(
            "zalorust_msg_id_zero_repair_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let db_file = dir.join("zalo.db");

        {
            let file_db = ZaloDb::open(&db_file).expect("init file db");
            let conn = file_db.lock().unwrap();
            conn.execute_batch(
                "
                INSERT INTO conversations (thread_id, thread_type, title, avatar, last_msg_id, last_msg_preview, last_msg_sender, last_msg_ts, unread_count, updated_at)
                VALUES ('u_legacy_zero', 0, 'Legacy Zero', '', '', '', '', 0, 0, 100);

                INSERT INTO messages (msg_id, cli_msg_id, thread_id, thread_type, uid_from, sender_name, msg_type, content_text, content_json, ts, is_self, delivery_state)
                VALUES
                  ('0', 'cli_legacy_1', 'u_legacy_zero', 0, 'u_legacy_zero', 'Alice', 'webchat', 'Legacy one', '{}', 100, 0, 1),
                  ('0', 'cli_legacy_2', 'u_legacy_zero', 0, 'u_legacy_zero', 'Alice', 'webchat', 'Legacy two', '{}', 200, 0, 1);
                ",
            )
            .unwrap();
        }

        let reopened = ZaloDb::open(&db_file).expect("reopen triggers repair");
        let legacy_msgs = reopened
            .get_messages("u_legacy_zero", thread_type::USER, 20, None)
            .unwrap();
        assert_eq!(legacy_msgs.len(), 2);
        assert_eq!(legacy_msgs[0].cli_msg_id, "cli_legacy_1");
        assert_eq!(legacy_msgs[1].cli_msg_id, "cli_legacy_2");

        assert!(reopened
            .get_message("u_legacy_zero", thread_type::USER, "0", "")
            .unwrap()
            .is_none());
        let only_two = reopened
            .get_message("u_legacy_zero", thread_type::USER, "0", "cli_legacy_2")
            .unwrap()
            .expect("legacy lookup by cli_msg_id");
        assert_eq!(only_two.cli_msg_id, "cli_legacy_2");

        assert!(reopened
            .mark_recalled("u_legacy_zero", thread_type::USER, "0", "cli_legacy_2")
            .unwrap());
        let first = reopened
            .get_message("u_legacy_zero", thread_type::USER, "", "cli_legacy_1")
            .unwrap()
            .unwrap();
        let second = reopened
            .get_message("u_legacy_zero", thread_type::USER, "", "cli_legacy_2")
            .unwrap()
            .unwrap();
        assert!(!first.is_recalled);
        assert!(second.is_recalled);

        let conv = reopened
            .get_conversation("u_legacy_zero", thread_type::USER)
            .unwrap()
            .unwrap();
        assert_eq!(conv.last_msg_id, "cli_legacy_2");

        drop(reopened);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn upsert_message_protects_continuous_raw_cmd_and_positive_ts_from_preload_122() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let mut msg_501 = sample_msg("cli_501", "msg_501", 5_000, "Continuous 501");
        msg_501.raw_cmd = 501;
        let mut msg_12500 = sample_msg("cli_12500", "msg_12500", 6_000, "Continuous 12500");
        msg_12500.raw_cmd = 12_500;
        db.upsert_messages_batch(&[msg_501, msg_12500]).unwrap();

        let mut preload_over_501 = sample_msg("cli_501", "0", 0, "Continuous 501");
        preload_over_501.raw_cmd = 122;
        db.upsert_message(&preload_over_501).unwrap();

        let mut preload_over_12500 = sample_msg("cli_12500", "msg_12500", 0, "Continuous 12500");
        preload_over_12500.raw_cmd = 122;
        db.upsert_message(&preload_over_12500).unwrap();

        let got_501 = db
            .get_message("u1", thread_type::USER, "", "cli_501")
            .unwrap()
            .unwrap();
        assert_eq!(got_501.raw_cmd, 501);
        assert_eq!(got_501.ts, 5_000);
        assert_eq!(got_501.msg_id, "msg_501");

        let got_12500 = db
            .get_message("u1", thread_type::USER, "", "cli_12500")
            .unwrap()
            .unwrap();
        assert_eq!(got_12500.raw_cmd, 12_500);
        assert_eq!(got_12500.ts, 6_000);

        let mut preload_first = sample_msg("cli_preload", "msg_preload", 0, "Preload");
        preload_first.raw_cmd = 122;
        db.upsert_message(&preload_first).unwrap();

        let mut continuous_upgrade = sample_msg("cli_preload", "msg_preload", 7_000, "Continuous");
        continuous_upgrade.raw_cmd = 501;
        db.upsert_message(&continuous_upgrade).unwrap();

        let upgraded = db
            .get_message("u1", thread_type::USER, "msg_preload", "")
            .unwrap()
            .unwrap();
        assert_eq!(upgraded.raw_cmd, 501);
        assert_eq!(upgraded.ts, 7_000);
    }

    #[test]
    fn upsert_message_protects_decrypted_e2ee_media_with_empty_content_text() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let mut decrypted_photo = sample_msg("cli_e2ee_media_1", "msg_e2ee_media_1", 1_000, "");
        decrypted_photo.msg_type = "chat.photo".to_string();
        decrypted_photo.content_json = r#"{"url":"https://cdn.example/e2ee.jpg"}"#.to_string();
        db.upsert_message(&decrypted_photo).unwrap();

        let mut placeholder_1v1 = sample_msg(
            "cli_e2ee_media_1",
            "msg_e2ee_media_1",
            1_000,
            "[Tin nhắn đã được mã hóa đầu cuối]",
        );
        placeholder_1v1.msg_type = "chat.e2ee".to_string();
        placeholder_1v1.content_json = r#"{"cipher":"stale_envelope"}"#.to_string();
        db.upsert_message(&placeholder_1v1).unwrap();

        let stored_photo = db
            .get_message("u1", thread_type::USER, "msg_e2ee_media_1", "")
            .unwrap()
            .unwrap();
        assert_eq!(stored_photo.msg_type, "chat.photo");
        assert_eq!(stored_photo.content_text, "");
        assert_eq!(
            stored_photo.content_json,
            r#"{"url":"https://cdn.example/e2ee.jpg"}"#
        );

        let mut decrypted_sticker = sample_msg("cli_e2ee_sticker", "msg_e2ee_sticker", 2_000, "");
        decrypted_sticker.thread_id = "g1".to_string();
        decrypted_sticker.thread_type = thread_type::GROUP;
        decrypted_sticker.msg_type = "chat.sticker".to_string();
        decrypted_sticker.content_json = r#"{"id":42,"catId":7}"#.to_string();
        db.upsert_message(&decrypted_sticker).unwrap();

        let mut placeholder_group = sample_msg(
            "cli_e2ee_sticker",
            "msg_e2ee_sticker",
            2_000,
            "[Tin nhắn đã được mã hóa đầu cuối]",
        );
        placeholder_group.thread_id = "g1".to_string();
        placeholder_group.thread_type = thread_type::GROUP;
        placeholder_group.msg_type = "group.e2ee".to_string();
        placeholder_group.content_json = r#"{"cipher":"stale_group_envelope"}"#.to_string();
        db.upsert_message(&placeholder_group).unwrap();

        let stored_sticker = db
            .get_message("g1", thread_type::GROUP, "msg_e2ee_sticker", "")
            .unwrap()
            .unwrap();
        assert_eq!(stored_sticker.msg_type, "chat.sticker");
        assert_eq!(stored_sticker.content_text, "");
        assert_eq!(stored_sticker.content_json, r#"{"id":42,"catId":7}"#);
    }

    #[test]
    fn find_message_by_url_global_matches_json_escaped_slashes_and_escapes_wildcards() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let mut escaped_hd_msg = sample_msg("cli_esc_1", "msg_esc_1", 1_000, "[Hình ảnh]");
        escaped_hd_msg.msg_type = "chat.photo".to_string();
        escaped_hd_msg.content_json =
            r#"{"hd":"https:\/\/f20-zpc.zdn.vn\/abc\/photo_1_hd.jpg","rawUrl":"https:\/\/f20-zpc.zdn.vn\/abc\/raw_1.jpg"}"#
                .to_string();

        let mut nested_params_msg = sample_msg("cli_esc_2", "msg_esc_2", 2_000, "[Hình ảnh]");
        nested_params_msg.msg_type = "chat.photo".to_string();
        nested_params_msg.content_json =
            r#"{"params":"{\"hd\":\"https:\\/\\/f20-zpc.zdn.vn\\/nested\\/img_100%_test.jpg\"}"}"#
                .to_string();

        let mut wildcard_decoy = sample_msg("cli_esc_3", "msg_esc_3", 3_000, "[Hình ảnh]");
        wildcard_decoy.msg_type = "chat.photo".to_string();
        wildcard_decoy.content_json =
            r#"{"hd":"https:\/\/f20-zpc.zdn.vn\/nested\/imgX100ABCXtest.jpg"}"#.to_string();

        db.upsert_messages_batch(&[escaped_hd_msg, nested_params_msg, wildcard_decoy])
            .unwrap();

        let found_hd = db
            .find_message_by_url_global("https://f20-zpc.zdn.vn/abc/photo_1_hd.jpg")
            .unwrap()
            .expect("escaped hd URL found");
        assert_eq!(found_hd.msg_id, "msg_esc_1");

        let found_raw = db
            .find_message_by_url_global("https://f20-zpc.zdn.vn/abc/raw_1.jpg")
            .unwrap()
            .expect("escaped rawUrl found");
        assert_eq!(found_raw.msg_id, "msg_esc_1");

        let found_nested = db
            .find_message_by_url_global("https://f20-zpc.zdn.vn/nested/img_100%_test.jpg")
            .unwrap()
            .expect("nested escaped params URL with % and _ found");
        assert_eq!(found_nested.msg_id, "msg_esc_2");

        assert!(
            db.find_message_by_url_global("https://f20-zpc.zdn.vn/nested/img_999%_test.jpg")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn upsert_conversation_metadata_preserves_previews_unread_and_flags() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        db.upsert_conversation_metadata("   ", thread_type::USER, "Ignored", "https://a.jpg", false, 100)
            .unwrap();
        assert!(db.list_conversations().unwrap().is_empty());

        db.upsert_conversation_metadata(
            "u_meta_new",
            thread_type::USER,
            "New Contact",
            "https://cdn.example/new.jpg",
            false,
            1_000,
        )
        .unwrap();
        let inserted = db
            .get_conversation("u_meta_new", thread_type::USER)
            .unwrap()
            .unwrap();
        assert_eq!(inserted.title, "New Contact");
        assert_eq!(inserted.avatar, "https://cdn.example/new.jpg");
        assert!(!inserted.is_cloud);
        assert_eq!(inserted.updated_at, 1_000);
        assert_eq!(inserted.last_msg_id, "");
        assert_eq!(inserted.last_msg_preview, "");
        assert_eq!(inserted.last_msg_ts, 0);
        assert_eq!(inserted.unread_count, 0);
        assert_eq!(inserted.labels_json, "[]");

        let seeded = DbConversation {
            thread_id: "u_meta_keep".to_string(),
            thread_type: thread_type::USER,
            title: "Original Name".to_string(),
            avatar: "https://cdn.example/orig.jpg".to_string(),
            last_msg_id: "msg_99".to_string(),
            last_msg_preview: "Existing preview".to_string(),
            last_msg_sender: "Alice".to_string(),
            last_msg_ts: 9_000,
            unread_count: 4,
            is_pinned: true,
            is_muted: true,
            is_cloud: true,
            labels_json: r#"["work"]"#.to_string(),
            updated_at: 9_500,
            is_hidden: true,
            is_archived: true,
            auto_delete_ttl: 7_200,
            unread_mentions: 3,
            last_msg_sender_uid: "u_sender".to_string(),
        };
        db.upsert_conversation(&seeded).unwrap();

        db.upsert_conversation_metadata(
            "u_meta_keep",
            thread_type::USER,
            "Updated Name",
            "",
            false,
            12_000,
        )
        .unwrap();
        let after_title_update = db
            .get_conversation("u_meta_keep", thread_type::USER)
            .unwrap()
            .unwrap();
        assert_eq!(after_title_update.title, "Updated Name");
        assert_eq!(after_title_update.avatar, "https://cdn.example/orig.jpg");
        assert!(after_title_update.is_cloud);
        assert_eq!(after_title_update.updated_at, 12_000);
        assert_eq!(after_title_update.last_msg_id, "msg_99");
        assert_eq!(after_title_update.last_msg_preview, "Existing preview");
        assert_eq!(after_title_update.last_msg_sender, "Alice");
        assert_eq!(after_title_update.last_msg_sender_uid, "u_sender");
        assert_eq!(after_title_update.last_msg_ts, 9_000);
        assert_eq!(after_title_update.unread_count, 4);
        assert_eq!(after_title_update.unread_mentions, 3);
        assert!(after_title_update.is_pinned);
        assert!(after_title_update.is_muted);
        assert_eq!(after_title_update.labels_json, r#"["work"]"#);
        assert!(after_title_update.is_hidden);
        assert!(after_title_update.is_archived);
        assert_eq!(after_title_update.auto_delete_ttl, 7_200);

        db.upsert_conversation_metadata(
            "u_meta_keep",
            thread_type::USER,
            "",
            "https://cdn.example/updated.jpg",
            false,
            13_000,
        )
        .unwrap();
        let after_avatar_update = db
            .get_conversation("u_meta_keep", thread_type::USER)
            .unwrap()
            .unwrap();
        assert_eq!(after_avatar_update.title, "Updated Name");
        assert_eq!(after_avatar_update.avatar, "https://cdn.example/updated.jpg");
        assert_eq!(after_avatar_update.updated_at, 13_000);

        db.upsert_conversation_metadata(
            "u_meta_new",
            thread_type::USER,
            "",
            "",
            true,
            2_000,
        )
        .unwrap();
        let upgraded_cloud = db
            .get_conversation("u_meta_new", thread_type::USER)
            .unwrap()
            .unwrap();
        assert_eq!(upgraded_cloud.title, "New Contact");
        assert_eq!(upgraded_cloud.avatar, "https://cdn.example/new.jpg");
        assert!(upgraded_cloud.is_cloud);
        assert_eq!(upgraded_cloud.updated_at, 2_000);
    }

    #[test]
    fn update_conversation_metadata_if_exists_only_updates_existing_rows() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        assert!(
            !db.update_conversation_metadata_if_exists(
                " ",
                thread_type::USER,
                "Blank",
                "https://cdn.example/blank.jpg",
                1_000,
            )
            .unwrap()
        );
        assert!(
            !db.update_conversation_metadata_if_exists(
                "missing_conv",
                thread_type::USER,
                "Missing",
                "https://cdn.example/missing.jpg",
                1_000,
            )
            .unwrap()
        );
        assert!(
            db.get_conversation("missing_conv", thread_type::USER)
                .unwrap()
                .is_none()
        );

        let seeded = DbConversation {
            thread_id: "g_meta".to_string(),
            thread_type: thread_type::GROUP,
            title: "Old Group".to_string(),
            avatar: "https://cdn.example/g_old.jpg".to_string(),
            last_msg_id: "m_10".to_string(),
            last_msg_preview: "Group preview".to_string(),
            last_msg_sender: "Bob".to_string(),
            last_msg_ts: 5_000,
            unread_count: 2,
            is_pinned: true,
            is_muted: true,
            is_cloud: false,
            labels_json: r#"["team"]"#.to_string(),
            updated_at: 5_100,
            is_hidden: false,
            is_archived: true,
            auto_delete_ttl: 600,
            unread_mentions: 1,
            last_msg_sender_uid: "u_bob".to_string(),
        };
        db.upsert_conversation(&seeded).unwrap();

        assert!(
            db.update_conversation_metadata_if_exists(
                "g_meta",
                thread_type::GROUP,
                "Renamed Group",
                "",
                6_000,
            )
            .unwrap()
        );
        let updated = db
            .get_conversation("g_meta", thread_type::GROUP)
            .unwrap()
            .unwrap();
        assert_eq!(updated.title, "Renamed Group");
        assert_eq!(updated.avatar, "https://cdn.example/g_old.jpg");
        assert_eq!(updated.updated_at, 6_000);
        assert_eq!(updated.last_msg_id, "m_10");
        assert_eq!(updated.last_msg_preview, "Group preview");
        assert_eq!(updated.last_msg_sender, "Bob");
        assert_eq!(updated.last_msg_sender_uid, "u_bob");
        assert_eq!(updated.last_msg_ts, 5_000);
        assert_eq!(updated.unread_count, 2);
        assert_eq!(updated.unread_mentions, 1);
        assert!(updated.is_pinned);
        assert!(updated.is_muted);
        assert_eq!(updated.labels_json, r#"["team"]"#);
        assert!(updated.is_archived);
        assert_eq!(updated.auto_delete_ttl, 600);
    }

    #[test]
    fn reconcile_stale_conversation_previews_repairs_only_stale_non_deleted_threads() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        db.upsert_conversation(&DbConversation {
            thread_id: "u_stale".to_string(),
            thread_type: thread_type::USER,
            title: "Stale User".to_string(),
            last_msg_id: "m_old".to_string(),
            last_msg_preview: "Old preview".to_string(),
            last_msg_sender: "Alice".to_string(),
            last_msg_ts: 1_000,
            ..Default::default()
        })
        .unwrap();
        db.upsert_conversation(&DbConversation {
            thread_id: "g_fresh".to_string(),
            thread_type: thread_type::GROUP,
            title: "Fresh Group".to_string(),
            last_msg_id: "m_cur".to_string(),
            last_msg_preview: "Current preview".to_string(),
            last_msg_sender: "Bob".to_string(),
            last_msg_ts: 2_000,
            ..Default::default()
        })
        .unwrap();
        db.upsert_conversation(&DbConversation {
            thread_id: "u_zero".to_string(),
            thread_type: thread_type::USER,
            title: "Metadata Only".to_string(),
            last_msg_ts: 0,
            ..Default::default()
        })
        .unwrap();

        let mut stale_older = sample_msg("cli_s1", "m_old", 1_000, "Old preview");
        stale_older.thread_id = "u_stale".to_string();
        let mut stale_newer = sample_msg("cli_s2", "m_new", 3_000, "Newest offline message");
        stale_newer.thread_id = "u_stale".to_string();
        stale_newer.is_self = true;
        stale_newer.uid_from = "u_me".to_string();
        let mut stale_deleted_newest = sample_msg("cli_s3", "m_del", 4_000, "Deleted newer");
        stale_deleted_newest.thread_id = "u_stale".to_string();
        stale_deleted_newest.is_deleted = true;

        let mut fresh_msg = sample_msg("cli_f1", "m_cur", 2_000, "Current preview");
        fresh_msg.thread_id = "g_fresh".to_string();
        fresh_msg.thread_type = thread_type::GROUP;
        fresh_msg.sender_name = "Bob".to_string();
        let mut fresh_deleted_newer = sample_msg("cli_f2", "m_fdel", 5_000, "Deleted in fresh");
        fresh_deleted_newer.thread_id = "g_fresh".to_string();
        fresh_deleted_newer.thread_type = thread_type::GROUP;
        fresh_deleted_newer.is_deleted = true;

        let mut zero_msg = sample_msg("cli_z1", "m_zero_1", 1_500, "Recovered message");
        zero_msg.thread_id = "u_zero".to_string();
        zero_msg.uid_from = "u_zero".to_string();
        zero_msg.sender_name = "Metadata Only".to_string();

        db.upsert_messages_batch(&[
            stale_older,
            stale_newer,
            stale_deleted_newest,
            fresh_msg,
            fresh_deleted_newer,
            zero_msg,
        ])
        .unwrap();

        let repaired = db.reconcile_stale_conversation_previews().unwrap();
        assert_eq!(repaired, 2);

        let stale_conv = db
            .get_conversation("u_stale", thread_type::USER)
            .unwrap()
            .unwrap();
        assert_eq!(stale_conv.last_msg_id, "m_new");
        assert_eq!(stale_conv.last_msg_preview, "Newest offline message");
        assert_eq!(stale_conv.last_msg_sender, "Bạn");
        assert_eq!(stale_conv.last_msg_sender_uid, "u_me");
        assert_eq!(stale_conv.last_msg_ts, 3_000);

        let fresh_conv = db
            .get_conversation("g_fresh", thread_type::GROUP)
            .unwrap()
            .unwrap();
        assert_eq!(fresh_conv.last_msg_id, "m_cur");
        assert_eq!(fresh_conv.last_msg_preview, "Current preview");
        assert_eq!(fresh_conv.last_msg_ts, 2_000);

        let zero_conv = db
            .get_conversation("u_zero", thread_type::USER)
            .unwrap()
            .unwrap();
        assert_eq!(zero_conv.last_msg_id, "m_zero_1");
        assert_eq!(zero_conv.last_msg_preview, "Recovered message");
        assert_eq!(zero_conv.last_msg_ts, 1_500);

        assert_eq!(db.reconcile_stale_conversation_previews().unwrap(), 0);
    }

    #[test]
    fn get_latest_non_preview_message_ts_ignores_122_and_deleted_rows() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        assert_eq!(
            db.get_latest_non_preview_message_ts("   ", thread_type::USER)
                .unwrap(),
            None
        );
        assert_eq!(
            db.get_latest_non_preview_message_ts("u_empty", thread_type::USER)
                .unwrap(),
            None
        );

        let mut msg_old = sample_msg("cli_1", "m_1", 1_000, "Old continuous");
        msg_old.raw_cmd = 0;
        let mut msg_real = sample_msg("cli_2", "m_2", 2_500, "Real continuous");
        msg_real.raw_cmd = 501;
        let mut msg_preload = sample_msg("cli_3", "m_3", 4_000, "Singleton preview");
        msg_preload.raw_cmd = 122;
        let mut msg_deleted = sample_msg("cli_4", "m_4", 5_000, "Deleted continuous");
        msg_deleted.raw_cmd = 501;
        msg_deleted.is_deleted = true;

        let mut group_preload_only = sample_msg("cli_g1", "mg_1", 9_000, "Group preload");
        group_preload_only.thread_id = "u1".to_string();
        group_preload_only.thread_type = thread_type::GROUP;
        group_preload_only.raw_cmd = 122;

        db.upsert_messages_batch(&[
            msg_old,
            msg_real,
            msg_preload,
            msg_deleted,
            group_preload_only,
        ])
        .unwrap();

        assert_eq!(
            db.get_latest_non_preview_message_ts("u1", thread_type::USER)
                .unwrap(),
            Some(2_500)
        );
        assert_eq!(
            db.get_latest_non_preview_message_ts("u1", thread_type::GROUP)
                .unwrap(),
            None
        );
    }

    #[test]
    fn recent_stickers_timestamps_self_sticker_query_and_zbak_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "zalorust_recent_stickers_zbak_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let zbak_path = dir.join("recent.zbak");

        let db = ZaloDb::open_in_memory().expect("open memory db");
        assert!(db.load_recent_stickers().unwrap().is_empty());
        assert!(db.load_recent_sticker_timestamps().unwrap().is_empty());

        let items = vec![
            StickerDetail {
                id: 501,
                cate_id: 10,
                sticker_type: 7,
                sticker_url: "https://cdn.example/501.png".to_string(),
                ..Default::default()
            },
            StickerDetail {
                id: 502,
                cate_id: 11,
                sticker_type: 3,
                sticker_url: "https://cdn.example/502.png".to_string(),
                ..Default::default()
            },
        ];
        let mut ts_map = HashMap::new();
        ts_map.insert(501_i64, 1_700_000_500_i64);
        ts_map.insert(502_i64, 1_700_000_200_i64);

        db.save_recent_stickers(&items).unwrap();
        db.save_recent_sticker_timestamps(&ts_map).unwrap();
        assert_eq!(db.load_recent_stickers().unwrap(), items);
        assert_eq!(db.load_recent_sticker_timestamps().unwrap(), ts_map);

        let mut self_old = sample_msg("s_old", "ms_old", 1_000, "");
        self_old.is_self = true;
        self_old.msg_type = "chat.sticker".to_string();
        self_old.content_json = r#"{"id":101,"catId":1,"type":7}"#.to_string();
        self_old.extra_json = r#"{"source":"old"}"#.to_string();

        let mut self_new = sample_msg("s_new", "ms_new", 3_000, "");
        self_new.is_self = true;
        self_new.msg_type = "chat.sticker".to_string();
        self_new.content_json = r#"{"id":202,"catId":2,"type":7}"#.to_string();
        self_new.extra_json = r#"{"source":"new"}"#.to_string();

        let mut peer_sticker = sample_msg("s_peer", "ms_peer", 4_000, "");
        peer_sticker.is_self = false;
        peer_sticker.msg_type = "chat.sticker".to_string();

        let mut self_deleted = sample_msg("s_del", "ms_del", 5_000, "");
        self_deleted.is_self = true;
        self_deleted.msg_type = "chat.sticker".to_string();
        self_deleted.is_deleted = true;

        let mut self_recalled = sample_msg("s_rec", "ms_rec", 6_000, "");
        self_recalled.is_self = true;
        self_recalled.msg_type = "chat.sticker".to_string();
        self_recalled.is_recalled = true;

        let mut self_text = sample_msg("s_txt", "ms_txt", 7_000, "hello");
        self_text.is_self = true;
        self_text.msg_type = "webchat".to_string();

        db.upsert_messages_batch(&[
            self_old,
            self_new,
            peer_sticker,
            self_deleted,
            self_recalled,
            self_text,
        ])
        .unwrap();

        let rows = db.list_recent_self_sticker_messages(10).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, r#"{"id":202,"catId":2,"type":7}"#);
        assert_eq!(rows[0].1, r#"{"source":"new"}"#);
        assert_eq!(rows[0].2, 3_000);
        assert_eq!(rows[1].0, r#"{"id":101,"catId":1,"type":7}"#);
        assert_eq!(rows[1].1, r#"{"source":"old"}"#);
        assert_eq!(rows[1].2, 1_000);

        let limited = db.list_recent_self_sticker_messages(0).unwrap();
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0].2, 3_000);

        db.export_encrypted_backup(&zbak_path, "Pass-123!")
            .expect("export zbak");
        let restored = ZaloDb::open_in_memory().expect("open restored db");
        restored
            .import_encrypted_backup(&zbak_path, "Pass-123!")
            .expect("import zbak");
        assert_eq!(restored.load_recent_stickers().unwrap(), items);
        assert_eq!(restored.load_recent_sticker_timestamps().unwrap(), ts_map);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_extra_json_preserves_group_media_property_ext_and_e2ee_on_ws_echo() {
        let existing = serde_json::json!({
            "e2ee": true,
            "propertyExt": {
                "groupMediaMsg": {
                    "groupLayoutId": "1735141877123",
                    "totalItemInGroup": 2
                }
            }
        })
        .to_string();
        let ws_echo = serde_json::json!({
            "paramsExt": { "countUnread": 1 }
        })
        .to_string();

        let merged_str = merge_extra_json_formatting(&existing, &ws_echo);
        let merged: serde_json::Value = serde_json::from_str(&merged_str).unwrap();
        assert_eq!(merged["e2ee"], serde_json::json!(true));
        assert_eq!(
            merged["propertyExt"]["groupMediaMsg"]["groupLayoutId"],
            serde_json::json!("1735141877123")
        );
        assert_eq!(merged["paramsExt"]["countUnread"], serde_json::json!(1));
    }

    #[test]
    fn update_conversation_preview_transitions_sender_uid_from_self_to_peer() {
        let db = ZaloDb::open_in_memory().expect("open memory db");
        db.upsert_conversation(&DbConversation {
            thread_id: "u1".to_string(),
            thread_type: thread_type::USER,
            title: "Alice".to_string(),
            last_msg_id: "m1".to_string(),
            last_msg_preview: "Mine".to_string(),
            last_msg_sender: "Bạn".to_string(),
            last_msg_sender_uid: "self_uid".to_string(),
            last_msg_ts: 1_000,
            ..Default::default()
        })
        .unwrap();

        db.update_conversation_preview(
            "u1",
            thread_type::USER,
            "m2",
            "Reply",
            "Alice",
            "u1",
            2_000,
        )
        .unwrap();
        let after_direct = db.get_conversation("u1", thread_type::USER).unwrap().unwrap();
        assert_eq!(after_direct.last_msg_id, "m2");
        assert_eq!(after_direct.last_msg_sender, "Alice");
        assert_eq!(after_direct.last_msg_sender_uid, "u1");
        assert_eq!(after_direct.last_msg_ts, 2_000);

        assert!(
            !db.update_conversation_preview_if_newer(
                "  ",
                thread_type::USER,
                "m3",
                "Blank",
                "Alice",
                "u1",
                3_000,
            )
            .unwrap()
        );
    }

    #[test]
    fn both_exist_dedup_preserves_discarded_metadata_reactions_and_cloud_tag() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let mut synthetic_row = sample_msg("msg_g777", "g777", 1_000, "Server copy");
        synthetic_row.reactions = vec![DbReaction {
            uid: "u1".to_string(),
            icon: "❤️".to_string(),
            r_type: 5,
            count: 2,
            ts: 1_010,
        }];
        synthetic_row.is_starred = true;
        synthetic_row.is_recalled = true;
        synthetic_row.is_self = true;
        synthetic_row.delivery_state = delivery_state::DELIVERED;
        synthetic_row.extra_json = serde_json::json!({
            "mentions": [{"uid": "u9", "pos": 0, "len": 4}],
            "retryPath": "C:\\tmp\\retry.png",
            "seenUids": ["u1"],
            "urgency": 2,
        })
        .to_string();
        db.upsert_message(&synthetic_row).unwrap();
        db.set_message_cloud_tag("u1", thread_type::USER, "msg_g777", "work")
            .unwrap();

        let mut local_row = sample_msg("cli_real_777", "", 995, "Optimistic copy");
        local_row.reactions = vec![DbReaction {
            uid: "u2".to_string(),
            icon: "👍".to_string(),
            r_type: 3,
            count: 1,
            ts: 1_020,
        }];
        local_row.delivery_state = delivery_state::SENDING;
        local_row.is_self = false;
        local_row.extra_json = serde_json::json!({
            "deliverUids": ["u2"],
        })
        .to_string();
        db.upsert_message(&local_row).unwrap();

        let mut ack = sample_msg("cli_real_777", "g777", 1_030, "Acked copy");
        ack.reactions = vec![DbReaction {
            uid: "u3".to_string(),
            icon: "😂".to_string(),
            r_type: 1,
            count: 1,
            ts: 1_030,
        }];
        ack.delivery_state = delivery_state::SENT;
        ack.is_self = false;
        ack.is_starred = false;
        ack.is_recalled = false;
        ack.extra_json = String::new();
        db.upsert_message(&ack).unwrap();

        let rows = db.get_messages("u1", thread_type::USER, 20, None).unwrap();
        assert_eq!(rows.len(), 1);
        let kept = &rows[0];
        assert_eq!(kept.cli_msg_id, "cli_real_777");
        assert_eq!(kept.msg_id, "g777");
        assert!(kept.is_starred);
        assert!(kept.is_recalled);
        assert!(kept.is_self);
        assert_eq!(kept.delivery_state, delivery_state::DELIVERED);
        assert_eq!(kept.reactions.len(), 3);
        assert!(kept.reactions.iter().any(|r| r.uid == "u1" && r.count == 2));
        assert!(kept.reactions.iter().any(|r| r.uid == "u2" && r.icon == "👍"));
        assert!(kept.reactions.iter().any(|r| r.uid == "u3" && r.icon == "😂"));

        let extra: serde_json::Value = serde_json::from_str(&kept.extra_json).unwrap();
        assert_eq!(extra["mentions"][0]["uid"], "u9");
        assert_eq!(extra["retryPath"], "C:\\tmp\\retry.png");
        assert_eq!(extra["seenUids"], serde_json::json!(["u1"]));
        assert_eq!(extra["deliverUids"], serde_json::json!(["u2"]));
        assert_eq!(extra["urgency"], 2);

        let tag_map = db.list_cloud_message_tags_map().unwrap();
        assert_eq!(tag_map.get("g777").map(String::as_str), Some("work"));
    }

    #[test]
    fn upsert_message_preserves_is_self_and_merges_reactions_json() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        let mut initial = sample_msg("cli_self_react", "msg_self_react", 2_000, "Hello");
        initial.is_self = true;
        initial.reactions = vec![DbReaction {
            uid: "u1".to_string(),
            icon: "❤️".to_string(),
            r_type: 5,
            count: 2,
            ts: 2_010,
        }];
        db.upsert_message(&initial).unwrap();

        let mut empty_reactions = sample_msg("cli_self_react", "msg_self_react", 2_000, "Hello");
        empty_reactions.is_self = false;
        empty_reactions.reactions = Vec::new();
        db.upsert_message(&empty_reactions).unwrap();

        let after_empty = db
            .get_message("u1", thread_type::USER, "msg_self_react", "")
            .unwrap()
            .unwrap();
        assert!(after_empty.is_self);
        assert_eq!(after_empty.reactions.len(), 1);
        assert_eq!(after_empty.reactions[0].uid, "u1");
        assert_eq!(after_empty.reactions[0].count, 2);

        let mut incoming_reactions = sample_msg("cli_self_react", "msg_self_react", 2_000, "Hello");
        incoming_reactions.is_self = false;
        incoming_reactions.reactions = vec![
            DbReaction {
                uid: "u1".to_string(),
                icon: "❤️".to_string(),
                r_type: 5,
                count: 1,
                ts: 2_005,
            },
            DbReaction {
                uid: "u2".to_string(),
                icon: "👍".to_string(),
                r_type: 3,
                count: 1,
                ts: 2_020,
            },
        ];
        db.upsert_message(&incoming_reactions).unwrap();

        let merged = db
            .get_message("u1", thread_type::USER, "msg_self_react", "")
            .unwrap()
            .unwrap();
        assert!(merged.is_self);
        assert_eq!(merged.reactions.len(), 2);
        let u1_react = merged.reactions.iter().find(|r| r.uid == "u1").unwrap();
        assert_eq!(u1_react.count, 2);
        assert_eq!(u1_react.ts, 2_010);
        let u2_react = merged.reactions.iter().find(|r| r.uid == "u2").unwrap();
        assert_eq!(u2_react.icon, "👍");
    }

    #[test]
    fn merge_extra_json_preserves_mentions_retry_send_failed_and_clears_decrypt_failed() {
        let existing = serde_json::json!({
            "e2ee": true,
            "decryptFailed": true,
            "mentions": [{"uid": "u1", "pos": 0, "len": 5}],
            "retryPath": "C:\\tmp\\failed.jpg",
            "sendFailed": true
        })
        .to_string();
        let decrypted = serde_json::json!({
            "e2ee": true,
            "mentions": []
        })
        .to_string();

        let merged_str = merge_extra_json_formatting(&existing, &decrypted);
        let merged: serde_json::Value = serde_json::from_str(&merged_str).unwrap();
        assert_eq!(merged["e2ee"], serde_json::json!(true));
        assert_eq!(merged["mentions"][0]["uid"], "u1");
        assert_eq!(merged["retryPath"], "C:\\tmp\\failed.jpg");
        assert_eq!(merged["sendFailed"], serde_json::json!(true));
        assert!(merged.get("decryptFailed").is_none());

        let db = ZaloDb::open_in_memory().expect("open memory db");
        let mut failed_placeholder = sample_msg("cli_dec_1", "msg_dec_1", 1_000, "[Encrypted]");
        failed_placeholder.msg_type = "chat.e2ee".to_string();
        failed_placeholder.extra_json = serde_json::json!({
            "e2ee": true,
            "decryptFailed": true
        })
        .to_string();
        db.upsert_message(&failed_placeholder).unwrap();

        let mut still_encrypted = sample_msg("cli_dec_1", "msg_dec_1", 1_000, "[Encrypted]");
        still_encrypted.msg_type = "chat.e2ee".to_string();
        still_encrypted.extra_json = serde_json::json!({
            "paramsExt": {"countUnread": 1}
        })
        .to_string();
        db.upsert_message(&still_encrypted).unwrap();
        let after_stub = db
            .get_message("u1", thread_type::USER, "msg_dec_1", "")
            .unwrap()
            .unwrap();
        let stub_extra: serde_json::Value = serde_json::from_str(&after_stub.extra_json).unwrap();
        assert_eq!(stub_extra["decryptFailed"], serde_json::json!(true));

        let mut real_decrypted = sample_msg("cli_dec_1", "msg_dec_1", 1_000, "Secret plaintext");
        real_decrypted.msg_type = "webchat".to_string();
        real_decrypted.extra_json = serde_json::json!({
            "e2ee": true
        })
        .to_string();
        db.upsert_message(&real_decrypted).unwrap();
        let after_decrypt = db
            .get_message("u1", thread_type::USER, "msg_dec_1", "")
            .unwrap()
            .unwrap();
        assert_eq!(after_decrypt.msg_type, "webchat");
        let dec_extra: serde_json::Value = serde_json::from_str(&after_decrypt.extra_json).unwrap();
        assert_eq!(dec_extra["e2ee"], serde_json::json!(true));
        assert!(dec_extra.get("decryptFailed").is_none());

        // A late failed placeholder must never re-inject decryptFailed onto an already-decrypted row.
        db.upsert_message(&failed_placeholder).unwrap();
        let after_late_placeholder = db
            .get_message("u1", thread_type::USER, "msg_dec_1", "")
            .unwrap()
            .unwrap();
        assert_eq!(after_late_placeholder.msg_type, "webchat");
        let late_extra: serde_json::Value =
            serde_json::from_str(&after_late_placeholder.extra_json).unwrap();
        assert!(late_extra.get("decryptFailed").is_none());
    }

    #[test]
    fn upsert_conversation_if_missing_and_update_title_avatar_preserve_local_flags() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        db.update_conversation_title_avatar_if_exists(
            "missing_u",
            thread_type::USER,
            "Ghost",
            "https://cdn.example/ghost.jpg",
            1_000,
        )
        .unwrap();
        assert!(
            db.get_conversation("missing_u", thread_type::USER)
                .unwrap()
                .is_none()
        );

        let initial = DbConversation {
            thread_id: "u_atomic".to_string(),
            thread_type: thread_type::USER,
            title: "Original Name".to_string(),
            avatar: "https://cdn.example/old.jpg".to_string(),
            last_msg_id: "m_5".to_string(),
            last_msg_preview: "Hi".to_string(),
            last_msg_sender: "Original Name".to_string(),
            last_msg_sender_uid: "u_atomic".to_string(),
            last_msg_ts: 4_000,
            unread_count: 7,
            unread_mentions: 3,
            is_pinned: true,
            is_muted: true,
            is_hidden: true,
            is_archived: true,
            updated_at: 5_000,
            ..Default::default()
        };
        assert!(db.upsert_conversation_if_missing(&initial).unwrap());
        assert!(!db.upsert_conversation_if_missing(&DbConversation {
            thread_id: "u_atomic".to_string(),
            thread_type: thread_type::USER,
            title: "Clobber".to_string(),
            is_pinned: false,
            is_muted: false,
            unread_count: 0,
            ..Default::default()
        })
        .unwrap());

        db.update_conversation_title_avatar_if_exists(
            "u_atomic",
            thread_type::USER,
            "Updated Name",
            "",
            2_000,
        )
        .unwrap();
        let after_title = db
            .get_conversation("u_atomic", thread_type::USER)
            .unwrap()
            .unwrap();
        assert_eq!(after_title.title, "Updated Name");
        assert_eq!(after_title.avatar, "https://cdn.example/old.jpg");
        assert_eq!(after_title.updated_at, 5_000);
        assert!(after_title.is_pinned);
        assert!(after_title.is_muted);
        assert!(after_title.is_hidden);
        assert!(after_title.is_archived);
        assert_eq!(after_title.unread_count, 7);
        assert_eq!(after_title.unread_mentions, 3);

        db.update_conversation_title_avatar_if_exists(
            "u_atomic",
            thread_type::USER,
            "",
            "https://cdn.example/new.jpg",
            9_000,
        )
        .unwrap();
        let after_avatar = db
            .get_conversation("u_atomic", thread_type::USER)
            .unwrap()
            .unwrap();
        assert_eq!(after_avatar.title, "Updated Name");
        assert_eq!(after_avatar.avatar, "https://cdn.example/new.jpg");
        assert_eq!(after_avatar.updated_at, 9_000);
        assert!(after_avatar.is_pinned);
        assert!(after_avatar.is_muted);
        assert!(after_avatar.is_hidden);
        assert!(after_avatar.is_archived);
        assert_eq!(after_avatar.unread_count, 7);
        assert_eq!(after_avatar.unread_mentions, 3);
    }

    #[test]
    fn backup_safe_kv_keys_includes_pinned_topics_cache_and_roundtrips_zbak() {
        assert!(BACKUP_SAFE_KV_KEYS.contains(&KV_PINNED_TOPICS_CACHE));
        assert!(is_backup_safe_kv_key(KV_PINNED_TOPICS_CACHE));

        let db = ZaloDb::open_in_memory().expect("open memory db");
        let payload = r#"{"g1:1":[{"id":"t1","title":"Release checklist"}]}"#;
        db.save_pinned_topics_json(payload).unwrap();

        let dir = std::env::temp_dir().join(format!(
            "zalorust_pinned_topics_zbak_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let zbak_path = dir.join("pinned_topics.zbak");

        db.export_encrypted_backup(&zbak_path, "Pinned-Pass-123!")
            .expect("export zbak");
        let restored = ZaloDb::open_in_memory().expect("open restored db");
        restored
            .import_encrypted_backup(&zbak_path, "Pinned-Pass-123!")
            .expect("import zbak");
        assert_eq!(
            restored.load_pinned_topics_json().unwrap().as_deref(),
            Some(payload)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn group_join_preview_updates_sort_to_top_and_handles_provisional_supersede() {
        let db = ZaloDb::open_in_memory().expect("open memory db");

        db.upsert_conversation(&DbConversation {
            thread_id: "u_old".to_string(),
            thread_type: thread_type::USER,
            title: "Older Chat".to_string(),
            last_msg_id: "m_old".to_string(),
            last_msg_preview: "Hi".to_string(),
            last_msg_ts: 1_750_000_000_000,
            ..Default::default()
        })
        .unwrap();
        db.upsert_conversation(&DbConversation {
            thread_id: "u_pinned".to_string(),
            thread_type: thread_type::USER,
            title: "Pinned Chat".to_string(),
            last_msg_id: "m_pin".to_string(),
            last_msg_preview: "Pin".to_string(),
            last_msg_ts: 1_740_000_000_000,
            is_pinned: true,
            ..Default::default()
        })
        .unwrap();

        let join_ts = 1_798_359_095_000_i64;
        db.upsert_conversation_metadata(
            "g_joined",
            thread_type::GROUP,
            "New Community",
            "",
            false,
            join_ts,
        )
        .unwrap();

        assert!(
            db.update_conversation_preview_if_newer(
                "g_joined",
                thread_type::GROUP,
                "local_join_1798359095000",
                "Bạn đã tham gia nhóm",
                "",
                "u_me",
                join_ts,
            )
            .unwrap()
        );

        let convs = db.list_conversations().unwrap();
        assert_eq!(convs[0].thread_id, "u_pinned");
        assert_eq!(convs[1].thread_id, "g_joined");
        assert_eq!(convs[2].thread_id, "u_old");

        // Pre-join historical cloud message must not downgrade the join timestamp.
        assert!(
            !db.update_conversation_preview_if_newer(
                "g_joined",
                thread_type::GROUP,
                "m_prejoin",
                "Old group message",
                "Admin",
                "u_admin",
                join_ts - 86_400_000,
            )
            .unwrap()
        );

        // Server join event with minor clock skew cleanly replaces provisional local_join_*.
        let server_event_ts = join_ts - 2_000;
        assert!(
            db.update_group_event_preview_if_newer(
                "g_joined",
                "gev_join_1798359093000",
                "Bạn vừa tham gia nhóm",
                "0",
                server_event_ts,
            )
            .unwrap()
        );
        let after_ev = db
            .get_conversation("g_joined", thread_type::GROUP)
            .unwrap()
            .unwrap();
        assert_eq!(after_ev.last_msg_id, "gev_join_1798359093000");
        assert_eq!(after_ev.last_msg_ts, server_event_ts);
        assert_eq!(after_ev.last_msg_sender, "");
        assert_eq!(after_ev.last_msg_preview, "Bạn vừa tham gia nhóm");

        // Startup empty-timestamp repair must preserve the joined group's non-empty preview.
        assert_eq!(db.repair_empty_conversation_timestamps().unwrap(), 0);

        // Empty-preview refresh_conversation_last_preview_if_newer picks up a stored group.event.
        db.upsert_conversation_metadata(
            "g_ws_only",
            thread_type::GROUP,
            "WS Added Group",
            "",
            false,
            join_ts,
        )
        .unwrap();
        let mut gev_msg = sample_msg(
            "gev_join_999",
            "gev_join_999",
            join_ts + 5_000,
            "Bạn vừa tham gia nhóm",
        );
        gev_msg.thread_id = "g_ws_only".to_string();
        gev_msg.thread_type = thread_type::GROUP;
        gev_msg.msg_type = "group.event".to_string();
        gev_msg.sender_name = "Hệ thống".to_string();
        db.upsert_message(&gev_msg).unwrap();

        assert!(
            db.refresh_conversation_last_preview_if_newer("g_ws_only", thread_type::GROUP)
                .unwrap()
        );
        let ws_conv = db
            .get_conversation("g_ws_only", thread_type::GROUP)
            .unwrap()
            .unwrap();
        assert_eq!(ws_conv.last_msg_id, "gev_join_999");
        assert_eq!(ws_conv.last_msg_ts, join_ts + 5_000);
        assert_eq!(ws_conv.last_msg_sender, "");
    }
}
