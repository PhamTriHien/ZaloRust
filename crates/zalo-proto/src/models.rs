use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde::de::{self, DeserializeOwned};
use serde::{Deserialize, Deserializer, Serialize};

use crate::error::{Result, ZaloError};

/// Shared cancellation flag checked between upload chunks.
pub type UploadCancelFlag = Arc<AtomicBool>;

// ---------------------------------------------------------------------------
// Lenient Serde Helpers
// ---------------------------------------------------------------------------

/// Leniently deserializes any JSON scalar (`string`, `number`, `bool`, `null`) into `String`.
pub fn de_string_from_any<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let val = serde_json::Value::deserialize(deserializer)?;
    Ok(value_to_string(&val))
}

/// Leniently deserializes `null` as `None`, otherwise converts scalar/JSON into `Some(String)`.
pub fn de_opt_string_from_any<'de, D>(deserializer: D) -> std::result::Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match opt {
        None | Some(serde_json::Value::Null) => None,
        Some(v) => Some(value_to_string(&v)),
    })
}

fn scalar_to_non_empty_string(val: &serde_json::Value) -> Option<String> {
    match val {
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn pick_first_str(sources: &[Option<&serde_json::Value>], keys: &[&str]) -> String {
    for src in sources.iter().flatten() {
        for key in keys {
            if let Some(s) = src.get(*key).and_then(scalar_to_non_empty_string) {
                return s;
            }
        }
    }
    String::new()
}

fn value_to_string(val: &serde_json::Value) -> String {
    match val {
        serde_json::Value::Null => String::new(),
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::Bool(b) => b.to_string(),
        other => other.to_string(),
    }
}

/// Leniently deserializes an integer, float, numeric string, bool, or `null` into `i64`.
pub fn de_i64_from_any<'de, D>(deserializer: D) -> std::result::Result<i64, D::Error>
where
    D: Deserializer<'de>,
{
    let val = serde_json::Value::deserialize(deserializer)?;
    value_to_i64(&val).map_err(de::Error::custom)
}

/// Leniently deserializes an integer, float, numeric string, bool, or `null` into `i32`.
pub fn de_i32_from_any<'de, D>(deserializer: D) -> std::result::Result<i32, D::Error>
where
    D: Deserializer<'de>,
{
    let v = de_i64_from_any(deserializer)?;
    i32::try_from(v).map_err(de::Error::custom)
}

/// Leniently deserializes an integer/string/bool/`null` into `bool`.
pub fn de_bool_from_any<'de, D>(deserializer: D) -> std::result::Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    let val = serde_json::Value::deserialize(deserializer)?;
    Ok(match val {
        serde_json::Value::Bool(b) => b,
        serde_json::Value::Number(n) => n.as_i64().unwrap_or(0) != 0,
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
        }
        _ => false,
    })
}

/// Leniently deserializes an integer, float, numeric string, bool, or `null` into `u64`.
pub fn de_u64_from_any<'de, D>(deserializer: D) -> std::result::Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    let v = de_i64_from_any(deserializer)?;
    if v < 0 {
        return Err(de::Error::custom(format!("negative value for u64: {v}")));
    }
    Ok(v as u64)
}

/// Leniently deserializes an optional `i32` (`null` / `""` -> `None`).
pub fn de_opt_i32_from_any<'de, D>(deserializer: D) -> std::result::Result<Option<i32>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<serde_json::Value>::deserialize(deserializer)?;
    match opt {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(ref s)) if s.trim().is_empty() => Ok(None),
        Some(val) => {
            let v = value_to_i64(&val).map_err(de::Error::custom)?;
            i32::try_from(v).map(Some).map_err(de::Error::custom)
        }
    }
}

/// Leniently deserializes an optional `u32` (`null` / `""` -> `None`).
pub fn de_opt_u32_from_any<'de, D>(deserializer: D) -> std::result::Result<Option<u32>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<serde_json::Value>::deserialize(deserializer)?;
    match opt {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(ref s)) if s.trim().is_empty() => Ok(None),
        Some(val) => {
            let v = value_to_i64(&val).map_err(de::Error::custom)?;
            u32::try_from(v).map(Some).map_err(de::Error::custom)
        }
    }
}

/// Leniently deserializes an optional `u64` (`null` / `""` -> `None`).
pub fn de_opt_u64_from_any<'de, D>(deserializer: D) -> std::result::Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<serde_json::Value>::deserialize(deserializer)?;
    match opt {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(ref s)) if s.trim().is_empty() => Ok(None),
        Some(val) => {
            let v = value_to_i64(&val).map_err(de::Error::custom)?;
            u64::try_from(v).map(Some).map_err(de::Error::custom)
        }
    }
}

/// Deserializes a `HashMap<String, V>`, treating `null`, empty strings, or `[]` as empty.
pub fn de_map_default<'de, D, V>(
    deserializer: D,
) -> std::result::Result<HashMap<String, V>, D::Error>
where
    D: Deserializer<'de>,
    V: DeserializeOwned,
{
    let val = serde_json::Value::deserialize(deserializer)?;
    match val {
        serde_json::Value::Null => Ok(HashMap::new()),
        serde_json::Value::String(ref s) if s.trim().is_empty() => Ok(HashMap::new()),
        serde_json::Value::Array(ref arr) if arr.is_empty() => Ok(HashMap::new()),
        serde_json::Value::Object(map) => {
            let mut out = HashMap::with_capacity(map.len());
            for (k, v) in map {
                if v.is_null() {
                    continue;
                }
                if let Ok(parsed) = serde_json::from_value::<V>(v) {
                    out.insert(k, parsed);
                }
            }
            Ok(out)
        }
        other => serde_json::from_value(other).map_err(de::Error::custom),
    }
}

/// Deserializes `T`, returning `T::default()` when encountering `null` or `""`.
pub fn de_struct_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + DeserializeOwned,
{
    let val = serde_json::Value::deserialize(deserializer)?;
    match val {
        serde_json::Value::Null => Ok(T::default()),
        serde_json::Value::String(ref s) if s.trim().is_empty() => Ok(T::default()),
        other => serde_json::from_value(other).map_err(de::Error::custom),
    }
}

/// Deserializes `Vec<T>` leniently, treating `null`/`""` as empty and skipping malformed items.
pub fn de_vec_lenient<'de, D, T>(deserializer: D) -> std::result::Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let val = serde_json::Value::deserialize(deserializer)?;
    match val {
        serde_json::Value::Null => Ok(Vec::new()),
        serde_json::Value::String(ref s) if s.trim().is_empty() => Ok(Vec::new()),
        serde_json::Value::Array(arr) => Ok(arr
            .into_iter()
            .filter_map(|item| {
                if item.is_null() {
                    return None;
                }
                serde_json::from_value::<T>(item).ok()
            })
            .collect()),
        other => serde_json::from_value::<Vec<T>>(other).map_err(de::Error::custom),
    }
}

/// Deserializes `Vec<i64>` leniently from arrays of numbers or numeric strings.
pub fn de_vec_i64_lenient<'de, D>(deserializer: D) -> std::result::Result<Vec<i64>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = serde_json::Value::deserialize(deserializer)?;
    Ok(extract_i64_vec(&val))
}

fn extract_i64_vec(val: &serde_json::Value) -> Vec<i64> {
    match val {
        serde_json::Value::Array(arr) => arr
            .iter()
            .filter_map(|item| (!item.is_null()).then(|| value_to_i64(item).ok()).flatten())
            .collect(),
        _ => Vec::new(),
    }
}

/// Deserializes `Vec<T>`, treating explicit JSON `null` or `""` as an empty `Vec`.
pub fn de_vec_default<'de, D, T>(deserializer: D) -> std::result::Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let val = serde_json::Value::deserialize(deserializer)?;
    match val {
        serde_json::Value::Null => Ok(Vec::new()),
        serde_json::Value::String(ref s) if s.trim().is_empty() => Ok(Vec::new()),
        other => serde_json::from_value::<Vec<T>>(other).map_err(de::Error::custom),
    }
}

/// Deserializes `Vec<String>` where elements may be numbers or strings and `null`/`""` becomes empty.
pub fn de_string_vec_default<'de, D>(deserializer: D) -> std::result::Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = serde_json::Value::deserialize(deserializer)?;
    match val {
        serde_json::Value::Null => Ok(Vec::new()),
        serde_json::Value::String(ref s) if s.trim().is_empty() => Ok(Vec::new()),
        serde_json::Value::Array(arr) => Ok(arr.into_iter().map(|v| value_to_string(&v)).collect()),
        other => Err(de::Error::custom(format!(
            "expected string list or null, got {other}"
        ))),
    }
}

fn extract_todo_user_id(val: &serde_json::Value) -> Option<String> {
    match val {
        serde_json::Value::Null => None,
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Object(map) => ["userId", "user_id", "id", "uid"]
            .iter()
            .find_map(|key| {
                let v = map.get(*key)?;
                if v.is_null() {
                    return None;
                }
                let s = value_to_string(v);
                let trimmed = s.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            }),
        other => {
            let s = other.to_string();
            (!s.is_empty()).then_some(s)
        }
    }
}

/// Deserializes To-Do user lists (`assignees`/`watchers`), supporting strings, numbers, JSON strings, and user objects.
pub fn de_todo_users_vec<'de, D>(deserializer: D) -> std::result::Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let mut val = serde_json::Value::deserialize(deserializer)?;
    if let serde_json::Value::String(ref s) = val {
        let trimmed = s.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
            return Ok(Vec::new());
        }
        if trimmed.starts_with('[') {
            val = serde_json::from_str::<serde_json::Value>(trimmed).map_err(de::Error::custom)?;
        }
    }
    match val {
        serde_json::Value::Null => Ok(Vec::new()),
        serde_json::Value::Array(arr) => Ok(arr.iter().filter_map(extract_todo_user_id).collect()),
        other => Err(de::Error::custom(format!(
            "expected To-Do user list or null, got {other}"
        ))),
    }
}

/// Deserializes a To-Do user identifier from scalar or user object (`userId`/`id`/`uid`).
pub fn de_todo_user_from_any<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let val = serde_json::Value::deserialize(deserializer)?;
    Ok(extract_todo_user_id(&val).unwrap_or_default())
}

/// Leniently deserializes an account setting flag (`bool`, integer `0..=4`, bool/numeric string, or `null`) into `i32`.
pub fn de_setting_flag<'de, D>(deserializer: D) -> std::result::Result<i32, D::Error>
where
    D: Deserializer<'de>,
{
    let val = serde_json::Value::deserialize(deserializer)?;
    match val {
        serde_json::Value::Null => Ok(0),
        serde_json::Value::Bool(b) => Ok(i32::from(b)),
        serde_json::Value::Number(_) => {
            let v = value_to_i64(&val).map_err(de::Error::custom)?;
            i32::try_from(v).map_err(de::Error::custom)
        }
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
                Ok(0)
            } else if trimmed.eq_ignore_ascii_case("true") {
                Ok(1)
            } else if trimmed.eq_ignore_ascii_case("false") {
                Ok(0)
            } else if let Ok(i) = trimmed.parse::<i32>() {
                Ok(i)
            } else if let Ok(f) = trimmed.parse::<f64>() {
                Ok(f as i32)
            } else {
                Err(de::Error::custom(format!(
                    "cannot parse setting flag from string {s:?}"
                )))
            }
        }
        other => Err(de::Error::custom(format!(
            "expected setting flag bool/number/string, got {other}"
        ))),
    }
}

fn value_to_i64(val: &serde_json::Value) -> std::result::Result<i64, String> {
    match val {
        serde_json::Value::Null => Ok(0),
        serde_json::Value::Bool(b) => Ok(i64::from(*b)),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(i)
            } else if let Some(u) = n.as_u64() {
                i64::try_from(u).map_err(|_| format!("u64 overflow for i64: {u}"))
            } else if let Some(f) = n.as_f64() {
                Ok(f as i64)
            } else {
                Err(format!("unsupported JSON number: {n}"))
            }
        }
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(0)
            } else if let Ok(i) = trimmed.parse::<i64>() {
                Ok(i)
            } else if let Ok(f) = trimmed.parse::<f64>() {
                Ok(f as i64)
            } else {
                Err(format!("cannot parse i64 from string {s:?}"))
            }
        }
        other => Err(format!("expected i64-compatible value, got {other}")),
    }
}

fn de_retry_times<'de, D>(deserializer: D) -> std::result::Result<Vec<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = serde_json::Value::deserialize(deserializer)?;
    match val {
        serde_json::Value::Null => Ok(Vec::new()),
        serde_json::Value::Number(n) => Ok(vec![n.as_u64().unwrap_or(0)]),
        serde_json::Value::String(ref s) if s.trim().is_empty() => Ok(Vec::new()),
        serde_json::Value::String(s) => Ok(s
            .trim()
            .parse::<u64>()
            .map(|v| vec![v])
            .unwrap_or_default()),
        serde_json::Value::Array(arr) => Ok(arr
            .into_iter()
            .filter_map(|v| value_to_i64(&v).ok().and_then(|i| u64::try_from(i).ok()))
            .collect()),
        _ => Ok(Vec::new()),
    }
}

/// Leniently deserializes an integer, string, bool, or `null` into `u8`.
pub fn de_u8_from_any<'de, D>(deserializer: D) -> std::result::Result<u8, D::Error>
where
    D: Deserializer<'de>,
{
    let v = de_i64_from_any(deserializer)?;
    u8::try_from(v).map_err(de::Error::custom)
}

/// Leniently deserializes an integer, string, bool, or `null` into `u16`.
pub fn de_u16_from_any<'de, D>(deserializer: D) -> std::result::Result<u16, D::Error>
where
    D: Deserializer<'de>,
{
    let v = de_i64_from_any(deserializer)?;
    u16::try_from(v).map_err(de::Error::custom)
}

/// Leniently deserializes an integer, string, bool, or `null` into `u32`.
pub fn de_u32_from_any<'de, D>(deserializer: D) -> std::result::Result<u32, D::Error>
where
    D: Deserializer<'de>,
{
    let v = de_i64_from_any(deserializer)?;
    u32::try_from(v).map_err(de::Error::custom)
}

/// Leniently deserializes any JSON value into a string, encoding objects/arrays as JSON text.
pub fn de_json_string<'de, D>(deserializer: D) -> std::result::Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let val = serde_json::Value::deserialize(deserializer)?;
    Ok(value_to_string(&val))
}

fn de_quote_lenient<'de, D>(deserializer: D) -> std::result::Result<Option<QuoteInfo>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<serde_json::Value>::deserialize(deserializer)?;
    match val {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
                Ok(None)
            } else {
                serde_json::from_str::<Option<QuoteInfo>>(trimmed).map_err(de::Error::custom)
            }
        }
        Some(other) => serde_json::from_value::<QuoteInfo>(other)
            .map(Some)
            .map_err(de::Error::custom),
    }
}

fn de_mentions_lenient<'de, D>(
    deserializer: D,
) -> std::result::Result<Vec<MentionInfo>, D::Error>
where
    D: Deserializer<'de>,
{
    let val = Option::<serde_json::Value>::deserialize(deserializer)?;
    match val {
        None | Some(serde_json::Value::Null) => Ok(Vec::new()),
        Some(serde_json::Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
                Ok(Vec::new())
            } else {
                serde_json::from_str::<Vec<MentionInfo>>(trimmed).map_err(de::Error::custom)
            }
        }
        Some(serde_json::Value::Array(arr)) => {
            serde_json::from_value::<Vec<MentionInfo>>(serde_json::Value::Array(arr))
                .map_err(de::Error::custom)
        }
        Some(other) => Err(de::Error::custom(format!(
            "expected array or JSON string for mentions, got {other}"
        ))),
    }
}

fn de_conversation_labels<'de, D>(
    deserializer: D,
) -> std::result::Result<Vec<ConversationLabel>, D::Error>
where
    D: Deserializer<'de>,
{
    fn parse_label_value(val: serde_json::Value) -> std::result::Result<Vec<ConversationLabel>, String> {
        let parsed = match val {
            serde_json::Value::Null => return Ok(Vec::new()),
            serde_json::Value::String(s) => {
                let trimmed = s.trim();
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
                    return Ok(Vec::new());
                }
                serde_json::from_str::<serde_json::Value>(trimmed).map_err(|e| e.to_string())?
            }
            other => other,
        };

        let mut labels = match parsed {
            serde_json::Value::Null => Vec::new(),
            serde_json::Value::Array(arr) => serde_json::from_value::<Vec<ConversationLabel>>(
                serde_json::Value::Array(arr),
            )
            .map_err(|e| e.to_string())?,
            serde_json::Value::Object(map) => {
                let mut out = Vec::with_capacity(map.len());
                for (key, item) in map {
                    if item.is_null() {
                        continue;
                    }
                    let mut label: ConversationLabel =
                        serde_json::from_value(item).map_err(|e| e.to_string())?;
                    if label.id.is_empty() {
                        label.id = key;
                    }
                    out.push(label);
                }
                out
            }
            other => {
                return Err(format!(
                    "expected array, map, or JSON string for labelData, got {other}"
                ));
            }
        };
        labels.sort_by_key(|l| l.offset);
        Ok(labels)
    }

    let val = serde_json::Value::deserialize(deserializer)?;
    parse_label_value(val).map_err(de::Error::custom)
}

// ---------------------------------------------------------------------------
// Core Protocol Enums
// ---------------------------------------------------------------------------

/// Conversation thread kind: direct 1-1 user chat or group chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum ThreadType {
    User = 0,
    Group = 1,
}

impl ThreadType {
    /// Numeric wire representation (`0` = User, `1` = Group).
    pub fn as_i32(self) -> i32 {
        self as i32
    }

    /// Converts from numeric integer representation (`0` or `1`).
    pub fn from_i32(v: i32) -> Option<Self> {
        match v {
            0 => Some(Self::User),
            1 => Some(Self::Group),
            _ => None,
        }
    }
}

/// Destination type used in typing indicator requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum DestType {
    Group = 1,
    User = 3,
    Page = 5,
}

/// Standard Zalo avatar pixel size parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[repr(u16)]
pub enum AvatarSize {
    #[default]
    Small = 120,
    Medium = 180,
    Large = 240,
    ExtraLarge = 360,
}

impl AvatarSize {
    pub fn as_u16(self) -> u16 {
        self as u16
    }
}

/// Maps `msgType` strings to Zalo's numeric `qmsgType` codes.
pub fn get_client_message_type(msg_type: &str) -> i32 {
    match msg_type {
        "webchat" => 1,
        "chat.voice" => 31,
        "chat.photo" => 32,
        "chat.sticker" => 36,
        "chat.doodle" => 37,
        "chat.recommended" | "chat.link" => 38,
        "chat.location.new" => 43,
        "chat.video.msg" => 44,
        "share.file" => 46,
        "chat.gif" => 49,
        _ => 1,
    }
}

// ---------------------------------------------------------------------------
// LoginInfo & ServerInfo
// ---------------------------------------------------------------------------

/// Service endpoint URLs returned in `LoginInfo.zpw_service_map_v3`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ZpwServiceMap {
    #[serde(default, deserialize_with = "de_vec_default")]
    pub chat: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub group: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub group_poll: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub profile: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub friend: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub file: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub reaction: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub sticker: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub conversation: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub group_cloud_message: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub label: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub alias: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub media_store: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub media_store_send2me: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub boards: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub group_board: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub friend_board: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub other_contact: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub chat_e2e: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub group_e2e: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub workspace: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub catalog: Vec<String>,
    #[serde(rename = "downloadStickerUrl", default, deserialize_with = "de_vec_default")]
    pub download_sticker_url: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub sp_contact: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub zcloud_up_file: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub push_act: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub aext: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub zfamily: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub auto_reply: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub sync_action: Vec<String>,
    #[serde(rename = "friendLan", default, deserialize_with = "de_vec_default")]
    pub friend_lan: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub zimsg: Vec<String>,
    #[serde(rename = "fallback_LP", default, deserialize_with = "de_vec_default")]
    pub fallback_lp: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub up_file: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub zavi: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub voice_call: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub consent: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub zcloud: Vec<String>,
    #[serde(rename = "todoUrl", default, deserialize_with = "de_vec_default")]
    pub todo_url: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub recent_search: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub quick_message: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub ai_features: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub emoji_stt: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub banner: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub qr_code: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub maintenance: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub backuppcmobile: Vec<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl ZpwServiceMap {
    /// Returns the first URL from a service slice or an error if missing.
    pub fn pick<'a>(urls: &'a [String], name: &str) -> Result<&'a str> {
        urls.first()
            .map(String::as_str)
            .ok_or_else(|| ZaloError::api(None, format!("Missing {name} endpoint in zpw_service_map_v3")))
    }

    /// Resolves a domain entry by explicit slice first, falling back to `extra[name]`.
    pub fn pick_with_extra<'a>(&'a self, urls: &'a [String], name: &str) -> Result<&'a str> {
        if let Some(first) = urls.first() {
            return Ok(first.as_str());
        }
        if let Some(serde_json::Value::Array(arr)) = self.extra.get(name)
            && let Some(first) = arr.iter().find_map(|v| v.as_str())
        {
            return Ok(first);
        }
        Err(ZaloError::api(
            None,
            format!("Missing {name} endpoint in zpw_service_map_v3"),
        ))
    }
}

/// Login handshake payload decrypted from `/api/login/getLoginInfo`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct LoginInfo {
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub uid: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub zpw_enk: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub send2me_id: String,
    #[serde(default)]
    pub zpw_service_map_v3: ZpwServiceMap,
    #[serde(default, deserialize_with = "de_string_vec_default")]
    pub zpw_ws: Vec<String>,
    #[serde(default, deserialize_with = "de_string_vec_default")]
    pub zpw_chts_new: Vec<String>,
    #[serde(default, deserialize_with = "de_string_vec_default")]
    pub zpw_ctrs_new: Vec<String>,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub language: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub public_ip: String,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub haspcclient: i32,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl LoginInfo {
    /// Extracts initial ZCloud viewer credentials (`viewer_key`, `enk`) from `loginInfo.extra["zcloud"]` if present.
    pub fn zcloud_viewer_keys(&self) -> Option<(String, String)> {
        extract_viewer_keys(self.extra.get("zcloud"))
    }

    /// Extracts initial ZFamily viewer credentials (`viewer_key`, `enk`) from `loginInfo.extra["zfamily"]` if present.
    pub fn zfamily_viewer_keys(&self) -> Option<(String, String)> {
        extract_viewer_keys(self.extra.get("zfamily"))
    }
}

fn extract_viewer_keys(val: Option<&serde_json::Value>) -> Option<(String, String)> {
    let obj = val?.as_object()?;
    let viewer_key = obj
        .get("viewer_key")
        .or_else(|| obj.get("viewerKey"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let enk = obj
        .get("enk")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    Some((viewer_key, enk))
}

/// Retry schedule for a specific WebSocket close/error code.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SocketRetryPolicy {
    #[serde(default, deserialize_with = "de_opt_u32_from_any")]
    pub max: Option<u32>,
    #[serde(default, deserialize_with = "de_retry_times")]
    pub times: Vec<u64>,
    #[serde(default, deserialize_with = "de_opt_u64_from_any")]
    pub multiple: Option<u64>,
}

/// WebSocket configuration returned inside `ServerInfo`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SocketSettings {
    #[serde(default, deserialize_with = "de_vec_lenient")]
    pub rotate_error_codes: Vec<u16>,
    #[serde(default, deserialize_with = "de_map_default")]
    pub retries: HashMap<String, SocketRetryPolicy>,
    #[serde(default = "default_ping_interval", deserialize_with = "de_u64_from_any")]
    pub ping_interval: u64,
    #[serde(default, deserialize_with = "de_u64_from_any")]
    pub reset_endpoint: u64,
    #[serde(default, deserialize_with = "de_vec_lenient")]
    pub close_and_retry_codes: Vec<u16>,
    #[serde(default, deserialize_with = "de_u64_from_any")]
    pub max_msg_size: u64,
    #[serde(default, deserialize_with = "de_bool_from_any")]
    pub enable_ctrl_socket: bool,
    #[serde(default, deserialize_with = "de_bool_from_any")]
    pub reconnect_after_fallback: bool,
    #[serde(default, deserialize_with = "de_bool_from_any")]
    pub enable_chat_socket: bool,
    #[serde(default, deserialize_with = "de_bool_from_any")]
    pub submit_wss_log: bool,
    #[serde(default, deserialize_with = "de_bool_from_any")]
    pub disable_lp: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

fn default_ping_interval() -> u64 {
    60_000
}

impl Default for SocketSettings {
    fn default() -> Self {
        Self {
            rotate_error_codes: Vec::new(),
            retries: HashMap::new(),
            ping_interval: default_ping_interval(),
            reset_endpoint: 0,
            close_and_retry_codes: Vec::new(),
            max_msg_size: 0,
            enable_ctrl_socket: true,
            reconnect_after_fallback: true,
            enable_chat_socket: true,
            submit_wss_log: false,
            disable_lp: false,
            extra: BTreeMap::new(),
        }
    }
}

/// File upload limits returned inside `ServerInfo`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ShareFileSettings {
    #[serde(default, deserialize_with = "de_string_vec_default")]
    pub big_file_domain_list: Vec<String>,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub max_size_share_file_v2: i64,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub max_size_share_file_v3: i64,
    #[serde(
        rename = "file_upload_show_icon_1GB",
        default,
        deserialize_with = "de_bool_from_any"
    )]
    pub file_upload_show_icon_1_gb: bool,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub restricted_ext: String,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub next_file_time: i64,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub max_file: i64,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub max_size_photo: i64,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub max_size_share_file: i64,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub max_size_resize_photo: i64,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub max_size_gif: i64,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub max_size_original_photo: i64,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub chunk_size_file: i64,
    #[serde(default, deserialize_with = "de_string_vec_default")]
    pub restricted_ext_file: Vec<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Feature configuration blocks inside `ServerSettings`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ServerFeatures {
    #[serde(default)]
    pub sharefile: ShareFileSettings,
    #[serde(default)]
    pub socket: SocketSettings,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Keepalive timing parameters returned inside `ServerSettings`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct KeepAliveSettings {
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub alway_keepalive: i64,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub keepalive_duration: i64,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub time_deactive: i64,
}

/// Settings container inside `ServerInfo` (handles Zalo's `"setttings"` typo and `"settings"`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ServerSettings {
    #[serde(default)]
    pub features: ServerFeatures,
    #[serde(default)]
    pub keepalive: KeepAliveSettings,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Version metadata inside `ServerInfo`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ExtraVer {
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub phonebook: i64,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub conv_label: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub friend: String,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub ver_sticker_giphy_suggest: i64,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub ver_giphy_cate: i64,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub alias: String,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub ver_sticker_cate_list: i64,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub block_friend: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Response from `/api/login/getServerInfo`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ServerInfo {
    #[serde(alias = "setttings", default)]
    pub settings: ServerSettings,
    #[serde(default)]
    pub extra_ver: ExtraVer,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl ServerInfo {
    /// Returns whether Zalo's personal To-Do feature is enabled for this account.
    pub fn is_todo_feature_enabled(&self) -> bool {
        let Some(task_setting) = self
            .settings
            .features
            .extra
            .get("task_setting")
            .and_then(|v| v.as_object())
        else {
            return true;
        };
        let flag = task_setting
            .get("enable_feature")
            .or_else(|| task_setting.get("enable"));
        match flag {
            Some(serde_json::Value::Bool(b)) => *b,
            Some(serde_json::Value::Number(n)) => n.as_i64() == Some(1),
            Some(serde_json::Value::String(s)) => {
                let s = s.trim();
                s == "1" || s.eq_ignore_ascii_case("true")
            }
            _ => true,
        }
    }

    /// Extracts initial ZCloud viewer credentials (`viewer_key`, `enk`) from `serverInfo.extra["zcloud"]` if present.
    pub fn zcloud_viewer_keys(&self) -> Option<(String, String)> {
        extract_viewer_keys(self.extra.get("zcloud"))
    }

    /// Extracts initial ZFamily viewer credentials (`viewer_key`, `enk`) from `serverInfo.extra["zfamily"]` if present.
    pub fn zfamily_viewer_keys(&self) -> Option<(String, String)> {
        extract_viewer_keys(self.extra.get("zfamily"))
    }
}

// ---------------------------------------------------------------------------
// User & Friends
// ---------------------------------------------------------------------------

fn default_unknown_gender() -> i32 {
    -1
}

/// Full Zalo user profile returned by `fetch_account_info`, `get_all_friends`, and `get_user_info`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct User {
    #[serde(rename = "userId", alias = "uid", default, deserialize_with = "de_string_from_any")]
    pub user_id: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub username: String,
    #[serde(
        rename = "displayName",
        alias = "display_name",
        alias = "dName",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub display_name: String,
    #[serde(rename = "zaloName", alias = "zalo_name", default, deserialize_with = "de_string_from_any")]
    pub zalo_name: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub avatar: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub bgavatar: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub cover: String,
    #[serde(default = "default_unknown_gender", deserialize_with = "de_i32_from_any")]
    pub gender: i32,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub dob: i64,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub sdob: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub status: String,
    #[serde(
        rename = "phoneNumber",
        alias = "phone_number",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub phone_number: String,
    #[serde(rename = "isFr", alias = "is_fr", default, deserialize_with = "de_i32_from_any")]
    pub is_fr: i32,
    #[serde(rename = "isBlocked", alias = "is_blocked", default, deserialize_with = "de_i32_from_any")]
    pub is_blocked: i32,
    #[serde(
        rename = "lastActionTime",
        alias = "last_action_time",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub last_action_time: i64,
    #[serde(
        rename = "lastUpdateTime",
        alias = "last_update_time",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub last_update_time: i64,
    #[serde(rename = "isActive", default, deserialize_with = "de_i32_from_any")]
    pub is_active: i32,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub key: i64,
    #[serde(rename = "type", default, deserialize_with = "de_i32_from_any")]
    pub user_type: i32,
    #[serde(rename = "isActivePC", default, deserialize_with = "de_i32_from_any")]
    pub is_active_pc: i32,
    #[serde(rename = "isActiveWeb", default, deserialize_with = "de_i32_from_any")]
    pub is_active_web: i32,
    #[serde(rename = "isValid", default, deserialize_with = "de_i32_from_any")]
    pub is_valid: i32,
    #[serde(rename = "userKey", default, deserialize_with = "de_string_from_any")]
    pub user_key: String,
    #[serde(rename = "accountStatus", default, deserialize_with = "de_i32_from_any")]
    pub account_status: i32,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub user_mode: i32,
    #[serde(rename = "globalId", alias = "global_id", default, deserialize_with = "de_string_from_any")]
    pub global_id: String,
    #[serde(rename = "createdTs", alias = "created_ts", default, deserialize_with = "de_i64_from_any")]
    pub created_ts: i64,
    #[serde(rename = "bizPkg", default)]
    pub biz_pkg: Option<serde_json::Value>,
    #[serde(rename = "oaInfo", default)]
    pub oa_info: Option<serde_json::Value>,
    #[serde(default)]
    pub oa_status: Option<serde_json::Value>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Unchanged profile stub inside `UserInfoResponse`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UnchangedProfileInfo {
    #[serde(default)]
    pub oa_status: Option<serde_json::Value>,
    #[serde(rename = "isFr", default, deserialize_with = "de_i32_from_any")]
    pub is_fr: i32,
    #[serde(rename = "isBlocked", default, deserialize_with = "de_bool_from_any")]
    pub is_blocked: bool,
    #[serde(rename = "lastActionTime", default, deserialize_with = "de_i64_from_any")]
    pub last_action_time: i64,
}

/// Response from `/api/social/friend/getprofiles/v2`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UserInfoResponse {
    #[serde(default, deserialize_with = "de_map_default")]
    pub unchanged_profiles: HashMap<String, UnchangedProfileInfo>,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub phonebook_version: i64,
    #[serde(default, deserialize_with = "de_map_default")]
    pub changed_profiles: HashMap<String, User>,
}

impl UserInfoResponse {
    /// Finds a changed profile matching either `uid` directly or Zalo's `"{uid}_0"` key.
    pub fn find_profile(&self, uid: &str) -> Option<&User> {
        self.changed_profiles
            .get(uid)
            .or_else(|| self.changed_profiles.get(&format!("{uid}_0")))
    }
}

/// Business profile metadata from `bizPkg.biz` or `/api/social/friend/get-bizacc`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BizProfileInfo {
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub desc: String,
    #[serde(default)]
    pub cate: Option<i64>,
    #[serde(default, alias = "cateName", deserialize_with = "de_string_from_any")]
    pub cate_name: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub addr: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub website: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub email: String,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl BizProfileInfo {
    /// Returns `true` when all descriptive business fields are blank after trimming.
    pub fn is_empty(&self) -> bool {
        self.cate_name.trim().is_empty()
            && self.desc.trim().is_empty()
            && self.addr.trim().is_empty()
            && self.website.trim().is_empty()
            && self.email.trim().is_empty()
    }

    pub(crate) fn from_pkg_value(
        val: &serde_json::Value,
    ) -> std::result::Result<Option<Self>, serde_json::Error> {
        let target = val.get("biz").unwrap_or(val);
        if target.is_null() || target.as_array().is_some_and(Vec::is_empty) {
            return Ok(None);
        }
        let info: Self = serde_json::from_value(target.clone())?;
        Ok((!info.is_empty()).then_some(info))
    }
}

/// Extracts non-empty [`BizProfileInfo`] from a serialized `biz_pkg_json` string.
pub fn extract_biz_profile_from_pkg_json(raw: &str) -> Option<BizProfileInfo> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    BizProfileInfo::from_pkg_value(&val).ok().flatten()
}

/// Result returned by `find_user` (`/api/friend/profile/get`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FindUserResult {
    #[serde(alias = "userId", default, deserialize_with = "de_string_from_any")]
    pub uid: String,
    #[serde(alias = "zaloName", default, deserialize_with = "de_string_from_any")]
    pub zalo_name: String,
    #[serde(alias = "displayName", default, deserialize_with = "de_string_from_any")]
    pub display_name: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub username: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub avatar: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub cover: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub status: String,
    #[serde(default = "default_unknown_gender", deserialize_with = "de_i32_from_any")]
    pub gender: i32,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub dob: i64,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub sdob: String,
    #[serde(rename = "globalId", alias = "global_id", default, deserialize_with = "de_string_from_any")]
    pub global_id: String,
    #[serde(rename = "bizPkg", default)]
    pub biz_pkg: Option<serde_json::Value>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Online status item returned by `get_friend_onlines`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FriendOnlineItem {
    #[serde(rename = "userId", alias = "user_id", default, deserialize_with = "de_string_from_any")]
    pub user_id: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub status: String,
}

/// Response from `/api/social/friend/onlines`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FriendOnlinesResponse {
    #[serde(default, deserialize_with = "de_string_vec_default")]
    pub predefine: Vec<String>,
    #[serde(rename = "ownerStatus", default, deserialize_with = "de_string_from_any")]
    pub owner_status: String,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub onlines: Vec<FriendOnlineItem>,
}

/// Online visibility settings inside `LastOnlineResponse`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct LastOnlineSettings {
    #[serde(default, deserialize_with = "de_bool_from_any")]
    pub show_online_status: bool,
}

/// Response from `/api/social/profile/lastOnline`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct LastOnlineResponse {
    #[serde(default, deserialize_with = "de_struct_default")]
    pub settings: LastOnlineSettings,
    #[serde(rename = "lastOnline", default, deserialize_with = "de_i64_from_any")]
    pub last_online: i64,
}

/// Full-resolution avatar URLs returned by `/api/social/profile/avatar`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FullAvatarInfo {
    #[serde(default, alias = "fullAvatar", deserialize_with = "de_string_from_any")]
    pub full_avatar: String,
    #[serde(default, alias = "bkFullAvatar", deserialize_with = "de_string_from_any")]
    pub bk_full_avatar: String,
}

/// Extra profile photos and shared group IDs returned by `/api/social/profile/extra`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProfileExtraInfo {
    #[serde(default, deserialize_with = "de_string_vec_default")]
    pub photos: Vec<String>,
    #[serde(default, alias = "bkPhotos", deserialize_with = "de_string_vec_default")]
    pub bk_photos: Vec<String>,
    #[serde(default, alias = "groupIds", deserialize_with = "de_string_vec_default")]
    pub group_ids: Vec<String>,
}

/// Bidirectional friend request state returned by `/api/friend/reqstatus`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FriendRequestStatus {
    #[serde(default, alias = "isRequested", deserialize_with = "de_bool_from_any")]
    pub is_requested: bool,
    #[serde(default, alias = "isRequesting", deserialize_with = "de_bool_from_any")]
    pub is_requesting: bool,
}

/// Account trust/safety rank returned by `/api/social/profile/getrank`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProfileRankInfo {
    #[serde(default, alias = "rankType", deserialize_with = "de_string_from_any")]
    pub rank_type: String,
}

/// Metadata for a sent friend request.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FriendRequestInfo {
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub message: String,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub src: i32,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub time: i64,
}

/// Entry returned by `get_sent_friend_requests`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SentFriendRequestItem {
    #[serde(rename = "userId", alias = "user_id", default, deserialize_with = "de_string_from_any")]
    pub user_id: String,
    #[serde(rename = "zaloName", alias = "zalo_name", default, deserialize_with = "de_string_from_any")]
    pub zalo_name: String,
    #[serde(rename = "displayName", alias = "display_name", default, deserialize_with = "de_string_from_any")]
    pub display_name: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub avatar: String,
    #[serde(rename = "globalId", alias = "global_id", default, deserialize_with = "de_string_from_any")]
    pub global_id: String,
    #[serde(rename = "bizPkg", default)]
    pub biz_pkg: Option<serde_json::Value>,
    #[serde(rename = "fReqInfo", default, deserialize_with = "de_struct_default")]
    pub f_req_info: FriendRequestInfo,
}

// ---------------------------------------------------------------------------
// Groups
// ---------------------------------------------------------------------------

/// Group permission and feature settings.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GroupSetting {
    #[serde(rename = "blockName", default, deserialize_with = "de_i32_from_any")]
    pub block_name: i32,
    #[serde(rename = "signAdminMsg", default, deserialize_with = "de_i32_from_any")]
    pub sign_admin_msg: i32,
    #[serde(rename = "addMemberOnly", default, deserialize_with = "de_i32_from_any")]
    pub add_member_only: i32,
    #[serde(rename = "setTopicOnly", default, deserialize_with = "de_i32_from_any")]
    pub set_topic_only: i32,
    #[serde(rename = "enableMsgHistory", default, deserialize_with = "de_i32_from_any")]
    pub enable_msg_history: i32,
    #[serde(rename = "joinAppr", default, deserialize_with = "de_i32_from_any")]
    pub join_appr: i32,
    #[serde(rename = "lockCreatePost", default, deserialize_with = "de_i32_from_any")]
    pub lock_create_post: i32,
    #[serde(rename = "lockCreatePoll", default, deserialize_with = "de_i32_from_any")]
    pub lock_create_poll: i32,
    #[serde(rename = "lockSendMsg", default, deserialize_with = "de_i32_from_any")]
    pub lock_send_msg: i32,
    #[serde(rename = "lockViewMember", default, deserialize_with = "de_i32_from_any")]
    pub lock_view_member: i32,
    #[serde(rename = "bannFeature", default, deserialize_with = "de_i32_from_any")]
    pub bann_feature: i32,
    #[serde(rename = "dirtyMedia", default, deserialize_with = "de_i32_from_any")]
    pub dirty_media: i32,
    #[serde(rename = "banDuration", default, deserialize_with = "de_i32_from_any")]
    pub ban_duration: i32,
}

/// Group member summary embedded in `GroupInfo.current_mems`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GroupMember {
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub id: String,
    #[serde(rename = "dName", alias = "displayName", default, deserialize_with = "de_string_from_any")]
    pub d_name: String,
    #[serde(rename = "zaloName", default, deserialize_with = "de_string_from_any")]
    pub zalo_name: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub avatar: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub avatar_25: String,
    #[serde(rename = "accountStatus", default, deserialize_with = "de_i32_from_any")]
    pub account_status: i32,
    #[serde(rename = "type", default, deserialize_with = "de_i32_from_any")]
    pub member_type: i32,
}

/// Pending join-request summary inside `GroupInfo`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GroupInfoPendingApprove {
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub time: i64,
    #[serde(default, deserialize_with = "de_string_vec_default")]
    pub uids: Vec<String>,
}

/// Group metadata returned by `/api/group/getmg-v2`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GroupInfo {
    #[serde(rename = "groupId", alias = "group_id", default, deserialize_with = "de_string_from_any")]
    pub group_id: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub name: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub desc: String,
    #[serde(rename = "type", alias = "group_type", alias = "groupType", default, deserialize_with = "de_i32_from_any")]
    pub group_type: i32,
    #[serde(rename = "creatorId", alias = "creator_id", default, deserialize_with = "de_string_from_any")]
    pub creator_id: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub version: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub avt: String,
    #[serde(rename = "fullAvt", alias = "full_avt", default, deserialize_with = "de_string_from_any")]
    pub full_avt: String,
    #[serde(rename = "memberIds", alias = "member_ids", default, deserialize_with = "de_string_vec_default")]
    pub member_ids: Vec<String>,
    #[serde(rename = "adminIds", alias = "admin_ids", default, deserialize_with = "de_string_vec_default")]
    pub admin_ids: Vec<String>,
    #[serde(rename = "currentMems", alias = "current_mems", default, deserialize_with = "de_vec_lenient")]
    pub current_mems: Vec<GroupMember>,
    #[serde(rename = "hasMoreMember", default, deserialize_with = "de_i32_from_any")]
    pub has_more_member: i32,
    #[serde(rename = "subType", default, deserialize_with = "de_i32_from_any")]
    pub sub_type: i32,
    #[serde(rename = "totalMember", alias = "total_member", default, deserialize_with = "de_i32_from_any")]
    pub total_member: i32,
    #[serde(rename = "maxMember", alias = "max_member", default, deserialize_with = "de_i32_from_any")]
    pub max_member: i32,
    #[serde(default, deserialize_with = "de_struct_default")]
    pub setting: GroupSetting,
    #[serde(rename = "createdTime", alias = "created_time", default, deserialize_with = "de_i64_from_any")]
    pub created_time: i64,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub visibility: i32,
    #[serde(rename = "globalId", alias = "global_id", default, deserialize_with = "de_string_from_any")]
    pub global_id: String,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub e2ee: i32,
    #[serde(rename = "memVerList", default, deserialize_with = "de_string_vec_default")]
    pub mem_ver_list: Vec<String>,
    #[serde(rename = "pendingApprove", default)]
    pub pending_approve: Option<GroupInfoPendingApprove>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl GroupInfo {
    /// Returns all unique member IDs across `member_ids`, `current_mems`, and `mem_ver_list` (`"<uid>_<ver>"`).
    pub fn all_member_ids(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        let mut push = |raw: &str| {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                out.push(trimmed.to_string());
            }
        };
        for id in &self.member_ids {
            push(id);
        }
        for mem in &self.current_mems {
            push(&mem.id);
        }
        for entry in &self.mem_ver_list {
            let uid = entry.split('_').next().unwrap_or("");
            push(uid);
        }
        out
    }
}
/// Response from `/api/group/getlg/v4`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GetAllGroupsResponse {
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub version: String,
    #[serde(rename = "gridVerMap", default, deserialize_with = "de_map_default")]
    pub grid_ver_map: HashMap<String, serde_json::Value>,
}

/// Response from `/api/group/getmg-v2`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GroupInfoResponse {
    #[serde(rename = "removedsGroup", default, deserialize_with = "de_string_vec_default")]
    pub removeds_group: Vec<String>,
    #[serde(rename = "unchangedsGroup", default, deserialize_with = "de_string_vec_default")]
    pub unchangeds_group: Vec<String>,
    #[serde(rename = "gridInfoMap", default, deserialize_with = "de_map_default")]
    pub grid_info_map: HashMap<String, GroupInfo>,
}

/// Profile returned by `/api/social/group/members`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GroupMemberProfile {
    #[serde(rename = "displayName", default, deserialize_with = "de_string_from_any")]
    pub display_name: String,
    #[serde(rename = "zaloName", default, deserialize_with = "de_string_from_any")]
    pub zalo_name: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub avatar: String,
    #[serde(rename = "accountStatus", default, deserialize_with = "de_i32_from_any")]
    pub account_status: i32,
    #[serde(rename = "type", default, deserialize_with = "de_i32_from_any")]
    pub member_type: i32,
    #[serde(rename = "lastUpdateTime", default, deserialize_with = "de_i64_from_any")]
    pub last_update_time: i64,
    #[serde(rename = "globalId", default, deserialize_with = "de_string_from_any")]
    pub global_id: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub id: String,
}

/// Response from `/api/social/group/members`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GetGroupMembersInfoResponse {
    #[serde(default, deserialize_with = "de_map_default")]
    pub profiles: HashMap<String, GroupMemberProfile>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub unchangeds_profile: Vec<serde_json::Value>,
}

/// Input options for `create_group`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CreateGroupOptions {
    pub name: Option<String>,
    pub members: Vec<String>,
}

/// Response from `/api/group/create/v2`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CreateGroupResponse {
    #[serde(rename = "groupType", default, deserialize_with = "de_i32_from_any")]
    pub group_type: i32,
    #[serde(rename = "sucessMembers", default, deserialize_with = "de_string_vec_default")]
    pub sucess_members: Vec<String>,
    #[serde(rename = "groupId", default, deserialize_with = "de_string_from_any")]
    pub group_id: String,
    #[serde(rename = "errorMembers", default, deserialize_with = "de_string_vec_default")]
    pub error_members: Vec<String>,
    #[serde(default, deserialize_with = "de_map_default")]
    pub error_data: HashMap<String, serde_json::Value>,
}

/// Response from `/api/group/invite/v2`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AddUserToGroupResponse {
    #[serde(rename = "errorMembers", default, deserialize_with = "de_string_vec_default")]
    pub error_members: Vec<String>,
    #[serde(default, deserialize_with = "de_map_default")]
    pub error_data: HashMap<String, Vec<String>>,
}

/// Response from `/api/group/kickout`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct RemoveUserFromGroupResponse {
    #[serde(rename = "errorMembers", default, deserialize_with = "de_string_vec_default")]
    pub error_members: Vec<String>,
}

/// Response from `/api/group/leave`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct LeaveGroupResponse {
    #[serde(rename = "memberError", default, deserialize_with = "de_vec_default")]
    pub member_error: Vec<serde_json::Value>,
}

// ---------------------------------------------------------------------------
// Messages, Quotes, Mentions, Undo
// ---------------------------------------------------------------------------

/// Quoted (reply-to) message metadata embedded in incoming messages.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct QuoteInfo {
    #[serde(rename = "ownerId", alias = "owner_id", default, deserialize_with = "de_string_from_any")]
    pub owner_id: String,
    #[serde(rename = "cliMsgId", alias = "cli_msg_id", default, deserialize_with = "de_string_from_any")]
    pub cli_msg_id: String,
    #[serde(rename = "globalMsgId", alias = "global_msg_id", default, deserialize_with = "de_string_from_any")]
    pub global_msg_id: String,
    #[serde(rename = "cliMsgType", alias = "cli_msg_type", default, deserialize_with = "de_i32_from_any")]
    pub cli_msg_type: i32,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub ts: i64,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub msg: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub attach: String,
    #[serde(rename = "fromD", alias = "from_d", default, deserialize_with = "de_string_from_any")]
    pub from_d: String,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub ttl: i64,
}

/// Mention span inside a group message.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct MentionInfo {
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub uid: String,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub pos: i32,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub len: i32,
    #[serde(rename = "type", default, deserialize_with = "de_i32_from_any")]
    pub mention_type: i32,
}

/// Attachment payload inside a non-text Zalo message.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AttachmentContent {
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub title: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub description: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub href: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub thumb: String,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub childnumber: i32,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub action: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub params: String,
    #[serde(rename = "type", alias = "attachment_type", default, deserialize_with = "de_string_from_any")]
    pub attachment_type: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Extracted sticker identity from a `chat.sticker` message's `content` or `params`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StickerContent {
    pub sticker_id: i64,
    pub cat_id: i64,
    pub sticker_type: i32,
    pub url: Option<String>,
}

fn json_i64_field(map: &serde_json::Map<String, serde_json::Value>, keys: &[&str]) -> Option<i64> {
    for key in keys {
        if let Some(v) = map.get(*key)
            && let Ok(parsed) = value_to_i64(v)
            && parsed != 0
        {
            return Some(parsed);
        }
    }
    for key in keys {
        if let Some(v) = map.get(*key)
            && let Ok(parsed) = value_to_i64(v)
        {
            return Some(parsed);
        }
    }
    None
}

impl AttachmentContent {
    /// Parses `self.params` as JSON if it is a valid JSON string.
    pub fn parsed_params(&self) -> Option<serde_json::Value> {
        if self.params.trim().is_empty() {
            return None;
        }
        serde_json::from_str(&self.params).ok()
    }

    /// Extracts sticker metadata (`sticker_id`, `cat_id`, `sticker_type`) from fields and `params`.
    pub fn sticker_info(&self) -> Option<StickerContent> {
        let extra_map: serde_json::Map<String, serde_json::Value> = self
            .extra
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let params_val = self.parsed_params();
        let params_map = params_val.as_ref().and_then(|v| v.as_object());

        let sticker_id = json_i64_field(&extra_map, &["id", "stickerId", "sticker_id"])
            .or_else(|| params_map.and_then(|m| json_i64_field(m, &["id", "stickerId", "sticker_id"])));
        let cat_id = json_i64_field(&extra_map, &["catId", "cateId", "cat_id", "cate_id"])
            .or_else(|| {
                params_map.and_then(|m| json_i64_field(m, &["catId", "cateId", "cat_id", "cate_id"]))
            });

        if sticker_id.is_none() && cat_id.is_none() {
            return None;
        }

        let sticker_type = if !self.attachment_type.trim().is_empty() {
            self.attachment_type.trim().parse::<i32>().unwrap_or(0)
        } else {
            json_i64_field(&extra_map, &["type", "stickerType", "sticker_type"])
                .or_else(|| {
                    params_map
                        .and_then(|m| json_i64_field(m, &["type", "stickerType", "sticker_type"]))
                })
                .unwrap_or(0) as i32
        };

        let url = extra_map
            .get("stickerUrl")
            .or_else(|| extra_map.get("sticker_url"))
            .or_else(|| extra_map.get("stickerWebpUrl"))
            .map(value_to_string)
            .filter(|s| !s.is_empty())
            .or_else(|| (!self.href.is_empty()).then(|| self.href.clone()));

        Some(StickerContent {
            sticker_id: sticker_id.unwrap_or(0),
            cat_id: cat_id.unwrap_or(0),
            sticker_type,
            url,
        })
    }
}

/// Recall/undo payload embedded in message `content` when `deleteMsg` is present.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UndoContent {
    #[serde(rename = "globalMsgId", alias = "global_msg_id", default, deserialize_with = "de_string_from_any")]
    pub global_msg_id: String,
    #[serde(rename = "cliMsgId", alias = "cli_msg_id", default, deserialize_with = "de_string_from_any")]
    pub cli_msg_id: String,
    #[serde(rename = "deleteMsg", alias = "delete_msg", default, deserialize_with = "de_i32_from_any")]
    pub delete_msg: i32,
    #[serde(rename = "srcId", alias = "src_id", default, deserialize_with = "de_string_from_any")]
    pub src_id: String,
    #[serde(rename = "destId", alias = "dest_id", default, deserialize_with = "de_string_from_any")]
    pub dest_id: String,
}

/// Normalized message content variant that never fails deserialization on unknown `msgType`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum MessageContent {
    Text(String),
    Attachment(AttachmentContent),
    Undo(UndoContent),
    Other(serde_json::Value),
}

impl MessageContent {
    /// Returns plain text if this is `MessageContent::Text`.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Returns attachment details if this is `MessageContent::Attachment`.
    pub fn as_attachment(&self) -> Option<&AttachmentContent> {
        match self {
            Self::Attachment(a) => Some(a),
            _ => None,
        }
    }

    /// Extracts sticker metadata when this message carries a sticker payload.
    pub fn as_sticker(&self) -> Option<StickerContent> {
        match self {
            Self::Attachment(a) => a.sticker_info(),
            Self::Other(val) => {
                let att = serde_json::from_value::<AttachmentContent>(val.clone()).ok()?;
                att.sticker_info()
            }
            _ => None,
        }
    }

    /// Produces a short human-readable summary of the message content.
    pub fn preview_text(&self) -> String {
        match self {
            Self::Text(s) => s.clone(),
            Self::Attachment(a) => {
                if !a.title.is_empty() {
                    a.title.clone()
                } else if !a.description.is_empty() {
                    a.description.clone()
                } else if !a.href.is_empty() {
                    a.href.clone()
                } else {
                    "[Attachment]".to_string()
                }
            }
            Self::Undo(_) => "[Recalled message]".to_string(),
            Self::Other(v) => v.to_string(),
        }
    }

    /// Classifies raw JSON `content` according to `msg_type` without failing.
    pub fn from_raw_value(value: serde_json::Value, msg_type: &str) -> Self {
        match value {
            serde_json::Value::String(s) => Self::Text(s),
            serde_json::Value::Object(ref map) => {
                if map.contains_key("deleteMsg")
                    && let Ok(undo) = serde_json::from_value::<UndoContent>(value.clone())
                {
                    return Self::Undo(undo);
                }
                if (msg_type != "webchat"
                    || map.contains_key("href")
                    || map.contains_key("thumb")
                    || map.contains_key("params")
                    || map.contains_key("title"))
                    && let Ok(att) = serde_json::from_value::<AttachmentContent>(value.clone())
                {
                    return Self::Attachment(att);
                }
                Self::Other(value)
            }
            other => Self::Other(other),
        }
    }
}

/// Raw wire message shape before self/thread normalization.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct RawZaloMessage {
    #[serde(rename = "actionId", default, deserialize_with = "de_string_from_any")]
    pub action_id: String,
    #[serde(rename = "msgId", default, deserialize_with = "de_string_from_any")]
    pub msg_id: String,
    #[serde(rename = "cliMsgId", default, deserialize_with = "de_string_from_any")]
    pub cli_msg_id: String,
    #[serde(rename = "msgType", default, deserialize_with = "de_string_from_any")]
    pub msg_type: String,
    #[serde(rename = "uidFrom", default, deserialize_with = "de_string_from_any")]
    pub uid_from: String,
    #[serde(rename = "idTo", default, deserialize_with = "de_string_from_any")]
    pub id_to: String,
    #[serde(rename = "dName", default, deserialize_with = "de_string_from_any")]
    pub d_name: String,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub ts: i64,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub status: i32,
    #[serde(default)]
    pub content: serde_json::Value,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub notify: String,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub ttl: i64,
    #[serde(rename = "userId", default, deserialize_with = "de_string_from_any")]
    pub user_id: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub uin: String,
    #[serde(rename = "propertyExt", default)]
    pub property_ext: Option<serde_json::Value>,
    #[serde(rename = "paramsExt", default)]
    pub params_ext: Option<serde_json::Value>,
    #[serde(default, alias = "textProperties")]
    pub text_properties: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub cmd: i32,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub st: i32,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub at: i32,
    #[serde(rename = "realMsgId", default, deserialize_with = "de_string_from_any")]
    pub real_msg_id: String,
    #[serde(default, deserialize_with = "de_quote_lenient")]
    pub quote: Option<QuoteInfo>,
    #[serde(default, deserialize_with = "de_mentions_lenient")]
    pub mentions: Vec<MentionInfo>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl RawZaloMessage {
    /// Extracts sticker metadata if this raw message represents a `chat.sticker`.
    pub fn sticker_info(&self) -> Option<StickerContent> {
        if let Ok(att) = serde_json::from_value::<AttachmentContent>(self.content.clone())
            && let Some(st) = att.sticker_info()
        {
            return Some(st);
        }
        if let Some(serde_json::Value::String(s)) = self.content.as_str().map(|s| serde_json::Value::String(s.to_string()))
            && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&s)
            && let Ok(att) = serde_json::from_value::<AttachmentContent>(parsed)
        {
            return att.sticker_info();
        }
        None
    }
}

/// Normalized Zalo chat message for both 1-1 (`User`) and `Group` threads.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ZaloMessage {
    pub action_id: String,
    pub msg_id: String,
    pub cli_msg_id: String,
    pub msg_type: String,
    pub uid_from: String,
    pub id_to: String,
    pub thread_id: String,
    pub thread_type: ThreadType,
    pub d_name: String,
    pub ts: i64,
    pub status: i32,
    pub content: MessageContent,
    pub raw_content: serde_json::Value,
    #[serde(default)]
    pub notify: String,
    pub property_ext: Option<serde_json::Value>,
    #[serde(default)]
    pub params_ext: Option<serde_json::Value>,
    #[serde(default, alias = "textProperties")]
    pub text_properties: Option<serde_json::Value>,
    pub quote: Option<QuoteInfo>,
    pub mentions: Vec<MentionInfo>,
    pub is_self: bool,
    pub cmd: i32,
    pub st: i32,
    pub at: i32,
    pub ttl: i64,
    pub real_msg_id: String,
}

fn resolve_self_and_thread_id(
    self_uid: &str,
    uid_from: &str,
    id_to: &str,
    is_group: bool,
) -> (bool, String) {
    let is_self = uid_from == "0" || (!self_uid.is_empty() && uid_from == self_uid);
    let thread_id = if is_group {
        id_to.to_string()
    } else if uid_from == "0" && id_to == "0" {
        self_uid.to_string()
    } else if uid_from == "0" {
        id_to.to_string()
    } else if !self_uid.is_empty() && uid_from == self_uid {
        if id_to == "0" || id_to.is_empty() {
            self_uid.to_string()
        } else {
            id_to.to_string()
        }
    } else {
        uid_from.to_string()
    };
    (is_self, thread_id)
}

impl ZaloMessage {
    /// Normalizes a [`RawZaloMessage`] into a [`ZaloMessage`] using `self_uid` and `thread_type`.
    pub fn from_raw(self_uid: &str, mut raw: RawZaloMessage, thread_type: ThreadType) -> Self {
        let is_group = thread_type == ThreadType::Group;
        let (is_self, thread_id) =
            resolve_self_and_thread_id(self_uid, &raw.uid_from, &raw.id_to, is_group);

        if raw.uid_from == "0" {
            raw.uid_from = self_uid.to_string();
        }
        if raw.id_to == "0" {
            raw.id_to = self_uid.to_string();
        }

        let content = MessageContent::from_raw_value(raw.content.clone(), &raw.msg_type);
        Self {
            action_id: raw.action_id,
            msg_id: raw.msg_id,
            cli_msg_id: raw.cli_msg_id,
            msg_type: raw.msg_type,
            uid_from: raw.uid_from,
            id_to: raw.id_to,
            thread_id,
            thread_type,
            d_name: raw.d_name,
            ts: raw.ts,
            status: raw.status,
            content,
            raw_content: raw.content,
            notify: raw.notify,
            property_ext: raw.property_ext,
            params_ext: raw.params_ext,
            text_properties: raw.text_properties,
            quote: raw.quote,
            mentions: raw.mentions,
            is_self,
            cmd: raw.cmd,
            st: raw.st,
            at: raw.at,
            ttl: raw.ttl,
            real_msg_id: raw.real_msg_id,
        }
    }

    /// Extracts sticker metadata when this message is a sticker.
    pub fn sticker_info(&self) -> Option<StickerContent> {
        self.content.as_sticker()
    }

    /// Returns whether this message should increment conversation unread counts.
    pub fn should_count_unread(&self) -> bool {
        let msg_type = self.msg_type.trim().to_ascii_lowercase();
        if matches!(
            msg_type.as_str(),
            "group.poll" | "chat.poll" | "group.event" | "chat.group.event" | "chat.list.action"
        ) {
            return false;
        }
        let is_zero = |val: &serde_json::Value| -> bool {
            val.as_i64() == Some(0)
                || val.as_u64() == Some(0)
                || val.as_str() == Some("0")
                || val.as_bool() == Some(false)
        };
        match self.params_ext.as_ref() {
            Some(serde_json::Value::Object(map)) => {
                if let Some(val) = map.get("countUnread")
                    && is_zero(val)
                {
                    return false;
                }
            }
            Some(serde_json::Value::String(raw)) => {
                if let Ok(serde_json::Value::Object(map)) =
                    serde_json::from_str::<serde_json::Value>(raw)
                    && let Some(val) = map.get("countUnread")
                    && is_zero(val)
                {
                    return false;
                }
            }
            _ => {}
        }
        true
    }

    /// Returns whether this message should trigger a user notification.
    pub fn should_notify(&self) -> bool {
        self.should_count_unread() && self.notify.trim() != "0"
    }

    /// Converts this message into a [`SendMessageQuote`] suitable for replying.
    pub fn to_quote(&self) -> SendMessageQuote {
        SendMessageQuote {
            content: self.raw_content.clone(),
            msg_type: self.msg_type.clone(),
            property_ext: self.property_ext.clone(),
            uid_from: self.uid_from.clone(),
            msg_id: self.msg_id.clone(),
            cli_msg_id: self.cli_msg_id.clone(),
            ts: self.ts,
            ttl: self.ttl,
        }
    }
}

/// Incoming or recalled-message undo event received over WebSocket.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UndoEvent {
    pub action_id: String,
    pub msg_id: String,
    pub cli_msg_id: String,
    pub msg_type: String,
    pub uid_from: String,
    pub id_to: String,
    pub thread_id: String,
    pub is_self: bool,
    pub is_group: bool,
    pub d_name: String,
    pub ts: i64,
    pub status: i32,
    pub content: UndoContent,
    pub real_msg_id: String,
}

/// Target inside a `chat.delete` / `chat.delete.everyone` message payload.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct DeleteMsgTarget {
    #[serde(
        rename = "clientDelMsgId",
        alias = "cliMsgId",
        alias = "client_del_msg_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub client_del_msg_id: String,
    #[serde(
        rename = "globalDelMsgId",
        alias = "msgId",
        alias = "globalMsgId",
        alias = "global_del_msg_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub global_del_msg_id: String,
    #[serde(rename = "type", alias = "deleteType", default, deserialize_with = "de_i32_from_any")]
    pub delete_type: i32,
    #[serde(rename = "uidFrom", alias = "uid_from", default, deserialize_with = "de_string_from_any")]
    pub uid_from: String,
    #[serde(rename = "uidTo", alias = "uid_to", default, deserialize_with = "de_string_from_any")]
    pub uid_to: String,
}

/// First-class normalized delete-message event (`chat.delete` / `chat.delete.everyone`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DeleteMessageEvent {
    pub thread_id: String,
    pub thread_type: ThreadType,
    pub targets: Vec<DeleteMsgTarget>,
    pub ts: i64,
    pub is_self: bool,
}

/// Returns `true` when `raw` represents a `chat.delete` or `chat.delete.everyone` event.
pub fn is_delete_message(raw: &RawZaloMessage) -> bool {
    raw.msg_type == "chat.delete" || raw.msg_type == "chat.delete.everyone"
}

/// Returns `true` when `raw` represents a recall/undo message (never `true` for `chat.delete`).
pub fn is_undo_message(raw: &RawZaloMessage) -> bool {
    if is_delete_message(raw) {
        return false;
    }
    if raw.msg_type == "chat.undo" {
        return true;
    }
    match &raw.content {
        serde_json::Value::Object(m) => m.contains_key("deleteMsg"),
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            trimmed.starts_with('{')
                && serde_json::from_str::<serde_json::Value>(trimmed)
                    .ok()
                    .and_then(|v| v.as_object().map(|m| m.contains_key("deleteMsg")))
                    .unwrap_or(false)
        }
        _ => false,
    }
}

impl DeleteMessageEvent {
    /// Normalizes a `chat.delete` / `chat.delete.everyone` [`RawZaloMessage`] into [`DeleteMessageEvent`].
    pub fn from_raw(self_uid: &str, raw: &RawZaloMessage, thread_type: ThreadType) -> Result<Self> {
        let mut content_val = raw.content.clone();
        if let serde_json::Value::String(s) = content_val {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Err(ZaloError::api(None, "Empty chat.delete content string"));
            }
            content_val = serde_json::from_str(trimmed)?;
        }

        let targets: Vec<DeleteMsgTarget> = match content_val {
            serde_json::Value::Array(arr) => arr
                .into_iter()
                .filter_map(|item| serde_json::from_value::<DeleteMsgTarget>(item).ok())
                .collect(),
            serde_json::Value::Object(ref map) => {
                if let Some(dm) = map.get("deleteMsg") {
                    if let Some(arr) = dm.as_array() {
                        arr.iter()
                            .filter_map(|item| serde_json::from_value::<DeleteMsgTarget>(item.clone()).ok())
                            .collect()
                    } else if dm.is_object() {
                        vec![serde_json::from_value::<DeleteMsgTarget>(dm.clone())?]
                    } else {
                        vec![serde_json::from_value::<DeleteMsgTarget>(content_val.clone())?]
                    }
                } else {
                    vec![serde_json::from_value::<DeleteMsgTarget>(content_val.clone())?]
                }
            }
            other => {
                return Err(ZaloError::api(
                    None,
                    format!("Unsupported chat.delete content shape: {other}"),
                ));
            }
        };

        let is_group = thread_type == ThreadType::Group;
        let (is_self, mut thread_id) =
            resolve_self_and_thread_id(self_uid, &raw.uid_from, &raw.id_to, is_group);

        if (thread_id.is_empty() || thread_id == "0")
            && let Some(first) = targets.first()
        {
            thread_id = if is_group {
                first.uid_to.clone()
            } else if first.uid_to == self_uid || first.uid_to == "0" || first.uid_to.is_empty() {
                first.uid_from.clone()
            } else {
                first.uid_to.clone()
            };
        }
        if thread_id == "0" {
            thread_id = self_uid.to_string();
        }

        Ok(Self {
            thread_id,
            thread_type,
            targets,
            ts: raw.ts,
            is_self,
        })
    }
}

/// Splits raw wire message objects item-by-item into normal messages, undos, and deletes.
///
/// Malformed items are logged and skipped instead of failing the batch.
pub fn split_raw_messages(
    self_uid: &str,
    items: &[serde_json::Value],
    thread_type: ThreadType,
    context: &str,
) -> (Vec<ZaloMessage>, Vec<UndoEvent>, Vec<DeleteMessageEvent>) {
    let mut messages = Vec::new();
    let mut undos = Vec::new();
    let mut deletes = Vec::new();
    let is_group = thread_type == ThreadType::Group;

    for item in items {
        if item.is_null() {
            continue;
        }
        let raw = match serde_json::from_value::<RawZaloMessage>(item.clone()) {
            Ok(r) => r,
            Err(err) => {
                tracing::warn!(context, error = %err, "Skipping malformed raw message item");
                continue;
            }
        };
        if is_delete_message(&raw) {
            match DeleteMessageEvent::from_raw(self_uid, &raw, thread_type) {
                Ok(del) => deletes.push(del),
                Err(err) => {
                    tracing::warn!(context, error = %err, "Skipping malformed chat.delete item");
                }
            }
        } else if is_undo_message(&raw) {
            match UndoEvent::from_raw(self_uid, raw, is_group) {
                Ok(undo) => undos.push(undo),
                Err(err) => {
                    tracing::warn!(context, error = %err, "Skipping malformed chat.undo item");
                }
            }
        } else {
            messages.push(ZaloMessage::from_raw(self_uid, raw, thread_type));
        }
    }

    (messages, undos, deletes)
}

impl UndoEvent {
    /// Normalizes a raw message object containing `content.deleteMsg` into [`UndoEvent`].
    pub fn from_raw(self_uid: &str, raw: RawZaloMessage, is_group: bool) -> Result<Self> {
        let content: UndoContent = match raw.content {
            serde_json::Value::String(s) => serde_json::from_str(s.trim())?,
            other => serde_json::from_value(other)?,
        };
        let (is_self, thread_id) =
            resolve_self_and_thread_id(self_uid, &raw.uid_from, &raw.id_to, is_group);
        let uid_from = if raw.uid_from == "0" {
            self_uid.to_string()
        } else {
            raw.uid_from
        };
        let id_to = if raw.id_to == "0" {
            self_uid.to_string()
        } else {
            raw.id_to
        };

        Ok(Self {
            action_id: raw.action_id,
            msg_id: raw.msg_id,
            cli_msg_id: raw.cli_msg_id,
            msg_type: raw.msg_type,
            uid_from,
            id_to,
            thread_id,
            is_self,
            is_group,
            d_name: raw.d_name,
            ts: raw.ts,
            status: raw.status,
            content,
            real_msg_id: raw.real_msg_id,
        })
    }
}

// ---------------------------------------------------------------------------
// Reactions
// ---------------------------------------------------------------------------

/// Standard and custom Zalo message reactions matching `Reaction.ts` & `addReaction.ts`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum ReactionKind {
    Heart,
    Like,
    Haha,
    Wow,
    Cry,
    Angry,
    Kiss,
    TearsOfJoy,
    Shit,
    Rose,
    BrokenHeart,
    Dislike,
    Love,
    Confused,
    Wink,
    Fade,
    Sun,
    Birthday,
    Bomb,
    Ok,
    Peace,
    Thanks,
    Punch,
    Share,
    Pray,
    No,
    Bad,
    LoveYou,
    Sad,
    VerySad,
    Cool,
    Nerd,
    BigSmile,
    Sunglasses,
    Neutral,
    SadFace,
    Bye,
    Sleepy,
    Wipe,
    Dig,
    Anguish,
    Handclap,
    AngryFace,
    FChair,
    LChair,
    RChair,
    Silent,
    Surprise,
    Embarrassed,
    Afraid,
    Sad2,
    BigLaugh,
    Rich,
    Beer,
    Snowman,
    Gift,
    Tree,
    None,
    Custom {
        icon: String,
        r_type: i32,
        source: i32,
    },
}

const REACTION_TABLE: &[(ReactionKindTag, &str, i32, i32)] = &[
    (ReactionKindTag::Haha, ":>", 0, 6),
    (ReactionKindTag::Sad, "--b", 1, 6),
    (ReactionKindTag::Cry, ":-((", 2, 6),
    (ReactionKindTag::Like, "/-strong", 3, 6),
    (ReactionKindTag::Dislike, "/-weak", 4, 6),
    (ReactionKindTag::Heart, "/-heart", 5, 6),
    (ReactionKindTag::TearsOfJoy, ":')", 7, 6),
    (ReactionKindTag::Kiss, ":-*", 8, 6),
    (ReactionKindTag::VerySad, ":((", 16, 6),
    (ReactionKindTag::Angry, ":-h", 20, 6),
    (ReactionKindTag::Cool, "x-)", 21, 6),
    (ReactionKindTag::Nerd, "8-)", 22, 6),
    (ReactionKindTag::BigSmile, ";-d", 23, 6),
    (ReactionKindTag::Sunglasses, "b-)", 26, 6),
    (ReactionKindTag::Love, ";xx", 29, 6),
    (ReactionKindTag::Neutral, ":--|", 30, 6),
    (ReactionKindTag::Wow, ":o", 32, 6),
    (ReactionKindTag::SadFace, "p-(", 35, 6),
    (ReactionKindTag::Bye, ":-bye", 36, 6),
    (ReactionKindTag::Sleepy, "|-)", 38, 6),
    (ReactionKindTag::Wipe, ":wipe", 39, 6),
    (ReactionKindTag::Dig, ":-dig", 42, 6),
    (ReactionKindTag::Anguish, "&-(", 44, 6),
    (ReactionKindTag::Wink, ";-)", 45, 6),
    (ReactionKindTag::Handclap, ":handclap", 46, 6),
    (ReactionKindTag::AngryFace, ">-|", 47, 6),
    (ReactionKindTag::FChair, ":-f", 48, 6),
    (ReactionKindTag::LChair, ":-l", 49, 6),
    (ReactionKindTag::RChair, ":-r", 50, 6),
    (ReactionKindTag::Confused, ";-/", 51, 6),
    (ReactionKindTag::Silent, ";-x", 52, 6),
    (ReactionKindTag::Surprise, ":-o", 53, 6),
    (ReactionKindTag::Embarrassed, ";-s", 54, 6),
    (ReactionKindTag::Afraid, ";-a", 60, 6),
    (ReactionKindTag::Sad2, ":-<", 61, 6),
    (ReactionKindTag::BigLaugh, ":))", 62, 6),
    (ReactionKindTag::Rich, "$-)", 63, 6),
    (ReactionKindTag::BrokenHeart, "/-break", 65, 6),
    (ReactionKindTag::Shit, "/-shit", 66, 6),
    (ReactionKindTag::Sun, "/-li", 67, 6),
    (ReactionKindTag::Ok, "/-ok", 68, 6),
    (ReactionKindTag::Peace, "/-v", 69, 6),
    (ReactionKindTag::Thanks, "/-thanks", 70, 6),
    (ReactionKindTag::Punch, "/-punch", 71, 6),
    (ReactionKindTag::Share, "/-share", 72, 6),
    (ReactionKindTag::Pray, "_()_", 73, 6),
    (ReactionKindTag::Tree, "🎄", 84, 6),
    (ReactionKindTag::Snowman, "⛄️", 86, 6),
    (ReactionKindTag::Gift, "🎁", 95, 6),
    (ReactionKindTag::Beer, "/-beer", 99, 6),
    (ReactionKindTag::Rose, "/-rose", 120, 6),
    (ReactionKindTag::Fade, "/-fade", 121, 6),
    (ReactionKindTag::Birthday, "/-bd", 126, 6),
    (ReactionKindTag::Bomb, "/-bome", 127, 6),
    (ReactionKindTag::No, "/-no", 131, 6),
    (ReactionKindTag::Bad, "/-bad", 132, 6),
    (ReactionKindTag::LoveYou, "/-loveu", 133, 6),
    (ReactionKindTag::None, "", -1, 6),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReactionKindTag {
    Heart,
    Like,
    Haha,
    Wow,
    Cry,
    Angry,
    Kiss,
    TearsOfJoy,
    Shit,
    Rose,
    BrokenHeart,
    Dislike,
    Love,
    Confused,
    Wink,
    Fade,
    Sun,
    Birthday,
    Bomb,
    Ok,
    Peace,
    Thanks,
    Punch,
    Share,
    Pray,
    No,
    Bad,
    LoveYou,
    Sad,
    VerySad,
    Cool,
    Nerd,
    BigSmile,
    Sunglasses,
    Neutral,
    SadFace,
    Bye,
    Sleepy,
    Wipe,
    Dig,
    Anguish,
    Handclap,
    AngryFace,
    FChair,
    LChair,
    RChair,
    Silent,
    Surprise,
    Embarrassed,
    Afraid,
    Sad2,
    BigLaugh,
    Rich,
    Beer,
    Snowman,
    Gift,
    Tree,
    None,
}

impl ReactionKindTag {
    fn into_kind(self) -> ReactionKind {
        match self {
            Self::Heart => ReactionKind::Heart,
            Self::Like => ReactionKind::Like,
            Self::Haha => ReactionKind::Haha,
            Self::Wow => ReactionKind::Wow,
            Self::Cry => ReactionKind::Cry,
            Self::Angry => ReactionKind::Angry,
            Self::Kiss => ReactionKind::Kiss,
            Self::TearsOfJoy => ReactionKind::TearsOfJoy,
            Self::Shit => ReactionKind::Shit,
            Self::Rose => ReactionKind::Rose,
            Self::BrokenHeart => ReactionKind::BrokenHeart,
            Self::Dislike => ReactionKind::Dislike,
            Self::Love => ReactionKind::Love,
            Self::Confused => ReactionKind::Confused,
            Self::Wink => ReactionKind::Wink,
            Self::Fade => ReactionKind::Fade,
            Self::Sun => ReactionKind::Sun,
            Self::Birthday => ReactionKind::Birthday,
            Self::Bomb => ReactionKind::Bomb,
            Self::Ok => ReactionKind::Ok,
            Self::Peace => ReactionKind::Peace,
            Self::Thanks => ReactionKind::Thanks,
            Self::Punch => ReactionKind::Punch,
            Self::Share => ReactionKind::Share,
            Self::Pray => ReactionKind::Pray,
            Self::No => ReactionKind::No,
            Self::Bad => ReactionKind::Bad,
            Self::LoveYou => ReactionKind::LoveYou,
            Self::Sad => ReactionKind::Sad,
            Self::VerySad => ReactionKind::VerySad,
            Self::Cool => ReactionKind::Cool,
            Self::Nerd => ReactionKind::Nerd,
            Self::BigSmile => ReactionKind::BigSmile,
            Self::Sunglasses => ReactionKind::Sunglasses,
            Self::Neutral => ReactionKind::Neutral,
            Self::SadFace => ReactionKind::SadFace,
            Self::Bye => ReactionKind::Bye,
            Self::Sleepy => ReactionKind::Sleepy,
            Self::Wipe => ReactionKind::Wipe,
            Self::Dig => ReactionKind::Dig,
            Self::Anguish => ReactionKind::Anguish,
            Self::Handclap => ReactionKind::Handclap,
            Self::AngryFace => ReactionKind::AngryFace,
            Self::FChair => ReactionKind::FChair,
            Self::LChair => ReactionKind::LChair,
            Self::RChair => ReactionKind::RChair,
            Self::Silent => ReactionKind::Silent,
            Self::Surprise => ReactionKind::Surprise,
            Self::Embarrassed => ReactionKind::Embarrassed,
            Self::Afraid => ReactionKind::Afraid,
            Self::Sad2 => ReactionKind::Sad2,
            Self::BigLaugh => ReactionKind::BigLaugh,
            Self::Rich => ReactionKind::Rich,
            Self::Beer => ReactionKind::Beer,
            Self::Snowman => ReactionKind::Snowman,
            Self::Gift => ReactionKind::Gift,
            Self::Tree => ReactionKind::Tree,
            Self::None => ReactionKind::None,
        }
    }
}

impl ReactionKind {
    fn tag(&self) -> Option<ReactionKindTag> {
        Some(match self {
            Self::Heart => ReactionKindTag::Heart,
            Self::Like => ReactionKindTag::Like,
            Self::Haha => ReactionKindTag::Haha,
            Self::Wow => ReactionKindTag::Wow,
            Self::Cry => ReactionKindTag::Cry,
            Self::Angry => ReactionKindTag::Angry,
            Self::Kiss => ReactionKindTag::Kiss,
            Self::TearsOfJoy => ReactionKindTag::TearsOfJoy,
            Self::Shit => ReactionKindTag::Shit,
            Self::Rose => ReactionKindTag::Rose,
            Self::BrokenHeart => ReactionKindTag::BrokenHeart,
            Self::Dislike => ReactionKindTag::Dislike,
            Self::Love => ReactionKindTag::Love,
            Self::Confused => ReactionKindTag::Confused,
            Self::Wink => ReactionKindTag::Wink,
            Self::Fade => ReactionKindTag::Fade,
            Self::Sun => ReactionKindTag::Sun,
            Self::Birthday => ReactionKindTag::Birthday,
            Self::Bomb => ReactionKindTag::Bomb,
            Self::Ok => ReactionKindTag::Ok,
            Self::Peace => ReactionKindTag::Peace,
            Self::Thanks => ReactionKindTag::Thanks,
            Self::Punch => ReactionKindTag::Punch,
            Self::Share => ReactionKindTag::Share,
            Self::Pray => ReactionKindTag::Pray,
            Self::No => ReactionKindTag::No,
            Self::Bad => ReactionKindTag::Bad,
            Self::LoveYou => ReactionKindTag::LoveYou,
            Self::Sad => ReactionKindTag::Sad,
            Self::VerySad => ReactionKindTag::VerySad,
            Self::Cool => ReactionKindTag::Cool,
            Self::Nerd => ReactionKindTag::Nerd,
            Self::BigSmile => ReactionKindTag::BigSmile,
            Self::Sunglasses => ReactionKindTag::Sunglasses,
            Self::Neutral => ReactionKindTag::Neutral,
            Self::SadFace => ReactionKindTag::SadFace,
            Self::Bye => ReactionKindTag::Bye,
            Self::Sleepy => ReactionKindTag::Sleepy,
            Self::Wipe => ReactionKindTag::Wipe,
            Self::Dig => ReactionKindTag::Dig,
            Self::Anguish => ReactionKindTag::Anguish,
            Self::Handclap => ReactionKindTag::Handclap,
            Self::AngryFace => ReactionKindTag::AngryFace,
            Self::FChair => ReactionKindTag::FChair,
            Self::LChair => ReactionKindTag::LChair,
            Self::RChair => ReactionKindTag::RChair,
            Self::Silent => ReactionKindTag::Silent,
            Self::Surprise => ReactionKindTag::Surprise,
            Self::Embarrassed => ReactionKindTag::Embarrassed,
            Self::Afraid => ReactionKindTag::Afraid,
            Self::Sad2 => ReactionKindTag::Sad2,
            Self::BigLaugh => ReactionKindTag::BigLaugh,
            Self::Rich => ReactionKindTag::Rich,
            Self::Beer => ReactionKindTag::Beer,
            Self::Snowman => ReactionKindTag::Snowman,
            Self::Gift => ReactionKindTag::Gift,
            Self::Tree => ReactionKindTag::Tree,
            Self::None => ReactionKindTag::None,
            Self::Custom { .. } => return None,
        })
    }

    /// Returns `(rIcon, rType, source)` matching Zalo's reaction wire specification.
    pub fn wire_spec(&self) -> (&str, i32, i32) {
        if let Self::Custom {
            icon,
            r_type,
            source,
        } = self
        {
            return (icon.as_str(), *r_type, *source);
        }
        let target = self.tag().expect("handled Custom above");
        REACTION_TABLE
            .iter()
            .find(|(tag, _, _, _)| *tag == target)
            .map(|(_, icon, r_type, source)| (*icon, *r_type, *source))
            .unwrap_or(("", -1, 6))
    }

    /// Parses a Zalo wire icon string or standard Unicode emoji into [`ReactionKind`].
    pub fn from_icon(icon: &str) -> Self {
        if let Some((tag, _, _, _)) = REACTION_TABLE
            .iter()
            .find(|(_, wire_icon, _, _)| *wire_icon == icon)
        {
            return tag.into_kind();
        }
        match icon {
            "❤️" | "❤" | "♥" => Self::Heart,
            "👍" => Self::Like,
            "👎" => Self::Dislike,
            "😂" | "😆" => Self::Haha,
            "😭" | "😢" => Self::Cry,
            "😮" => Self::Wow,
            "😠" | "😡" => Self::Angry,
            "😘" => Self::Kiss,
            "💩" => Self::Shit,
            "🌹" => Self::Rose,
            "💔" => Self::BrokenHeart,
            "👌" => Self::Ok,
            "✌️" | "✌" => Self::Peace,
            "🙏" => Self::Pray,
            "🍺" => Self::Beer,
            "🎂" | "🎉" => Self::Birthday,
            "💣" | "🔥" => Self::Bomb,
            "👏" => Self::Handclap,
            "😎" => Self::Sunglasses,
            "😉" => Self::Wink,
            "😴" => Self::Sleepy,
            "🤐" => Self::Silent,
            "😕" => Self::Confused,
            "⛄" | "⛄️" => Self::Snowman,
            "🎁" => Self::Gift,
            "🎄" => Self::Tree,
            _ => Self::Custom {
                icon: icon.to_string(),
                r_type: -1,
                source: 6,
            },
        }
    }
}

/// Returns every valid standard reaction `(ReactionKind, rIcon)` in [`REACTION_TABLE`].
pub fn all_supported_reactions() -> Vec<(ReactionKind, &'static str)> {
    REACTION_TABLE
        .iter()
        .filter(|(_, _, r_type, _)| *r_type >= 0)
        .map(|(tag, icon, _, _)| (tag.into_kind(), *icon))
        .collect()
}

/// Target message reference inside a [`ReactionContent`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ReactionMsgRef {
    #[serde(rename = "gMsgID", default, deserialize_with = "de_string_from_any")]
    pub g_msg_id: String,
    #[serde(rename = "cMsgID", default, deserialize_with = "de_string_from_any")]
    pub c_msg_id: String,
    #[serde(rename = "msgType", default, deserialize_with = "de_i32_from_any")]
    pub msg_type: i32,
}

/// Decoded reaction payload inside [`ReactionEvent`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ReactionContent {
    #[serde(rename = "rMsg", default, deserialize_with = "de_vec_default")]
    pub r_msg: Vec<ReactionMsgRef>,
    #[serde(rename = "rIcon", default, deserialize_with = "de_string_from_any")]
    pub r_icon: String,
    #[serde(rename = "rType", default, deserialize_with = "de_i32_from_any")]
    pub r_type: i32,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub source: i32,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct RawReaction {
    #[serde(rename = "actionId", default, deserialize_with = "de_string_from_any")]
    action_id: String,
    #[serde(rename = "msgId", default, deserialize_with = "de_string_from_any")]
    msg_id: String,
    #[serde(rename = "cliMsgId", default, deserialize_with = "de_string_from_any")]
    cli_msg_id: String,
    #[serde(rename = "msgType", default, deserialize_with = "de_string_from_any")]
    msg_type: String,
    #[serde(rename = "uidFrom", default, deserialize_with = "de_string_from_any")]
    uid_from: String,
    #[serde(rename = "idTo", default, deserialize_with = "de_string_from_any")]
    id_to: String,
    #[serde(rename = "dName", default, deserialize_with = "de_opt_string_from_any")]
    d_name: Option<String>,
    #[serde(default)]
    content: serde_json::Value,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    ts: i64,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    ttl: i64,
}

/// Real-time or historical message reaction event.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReactionEvent {
    pub action_id: String,
    pub msg_id: String,
    pub cli_msg_id: String,
    pub msg_type: String,
    pub uid_from: String,
    pub id_to: String,
    pub d_name: Option<String>,
    pub content: ReactionContent,
    pub kind: ReactionKind,
    pub ts: i64,
    pub ttl: i64,
    pub thread_id: String,
    pub is_self: bool,
    pub is_group: bool,
}

impl ReactionEvent {
    /// Parses a raw reaction JSON object, returning `Ok(None)` when `content` is `null` or empty.
    pub fn from_raw_value(
        self_uid: &str,
        value: serde_json::Value,
        is_group: bool,
    ) -> Result<Option<Self>> {
        if value.is_null() {
            return Ok(None);
        }
        let raw: RawReaction = serde_json::from_value(value)?;
        let content: ReactionContent = match raw.content {
            serde_json::Value::Null => return Ok(None),
            serde_json::Value::String(ref s) if s.trim().is_empty() || s.trim().eq_ignore_ascii_case("null") => {
                return Ok(None);
            }
            serde_json::Value::String(s) => serde_json::from_str(&s)?,
            other => serde_json::from_value(other)?,
        };
        let (is_self, thread_id) =
            resolve_self_and_thread_id(self_uid, &raw.uid_from, &raw.id_to, is_group);
        let uid_from = if raw.uid_from == "0" {
            self_uid.to_string()
        } else {
            raw.uid_from
        };
        let id_to = if raw.id_to == "0" {
            self_uid.to_string()
        } else {
            raw.id_to
        };
        let kind = ReactionKind::from_icon(&content.r_icon);

        Ok(Some(Self {
            action_id: raw.action_id,
            msg_id: raw.msg_id,
            cli_msg_id: raw.cli_msg_id,
            msg_type: raw.msg_type,
            uid_from,
            id_to,
            d_name: raw.d_name,
            content,
            kind,
            ts: raw.ts,
            ttl: raw.ttl,
            thread_id,
            is_self,
            is_group,
        }))
    }
}

// ---------------------------------------------------------------------------
// Typing / Seen / Delivered Events
// ---------------------------------------------------------------------------

/// Typing or file-sending indicator event received on WS `cmd = 602`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TypingEvent {
    pub thread_type: ThreadType,
    pub thread_id: String,
    pub uid: String,
    pub gid: Option<String>,
    pub ts: i64,
    pub is_pc: i32,
    pub is_file_sending: bool,
}

/// Read-receipt event received on WS `cmd = 502 / 522`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SeenEvent {
    pub thread_type: ThreadType,
    pub thread_id: String,
    pub msg_id: String,
    pub real_msg_id: String,
    pub seen_uids: Vec<String>,
    pub is_self: bool,
}

/// Delivery-receipt event received on WS `cmd = 502 / 522`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DeliveredEvent {
    pub thread_type: ThreadType,
    pub thread_id: String,
    pub msg_id: String,
    pub real_msg_id: String,
    pub seen: i32,
    pub delivered_uids: Vec<String>,
    pub seen_uids: Vec<String>,
    pub m_s_ts: i64,
    pub is_self: bool,
}

// ---------------------------------------------------------------------------
// Friend & Group Control Events
// ---------------------------------------------------------------------------

/// Friend control event kind (`cmd = 601, act_type = "fr"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FriendEventType {
    Add,
    Remove,
    Request,
    UndoRequest,
    RejectRequest,
    SeenFriendRequest,
    Block,
    Unblock,
    BlockCall,
    UnblockCall,
    PinUnpin,
    PinCreate,
    Unknown,
}

/// Maps wire `act` string to [`FriendEventType`].
pub fn get_friend_event_type(act: &str) -> FriendEventType {
    match act {
        "add" => FriendEventType::Add,
        "remove" => FriendEventType::Remove,
        "block" => FriendEventType::Block,
        "unblock" => FriendEventType::Unblock,
        "block_call" => FriendEventType::BlockCall,
        "unblock_call" => FriendEventType::UnblockCall,
        "req" | "req_v2" => FriendEventType::Request,
        "reject" => FriendEventType::RejectRequest,
        "undo_req" => FriendEventType::UndoRequest,
        "seen_fr_req" => FriendEventType::SeenFriendRequest,
        "pin_unpin" => FriendEventType::PinUnpin,
        "pin_create" => FriendEventType::PinCreate,
        _ => FriendEventType::Unknown,
    }
}

/// Normalized friend control event.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FriendEvent {
    pub event_type: FriendEventType,
    pub act: String,
    pub thread_id: String,
    pub is_self: bool,
    pub data: serde_json::Value,
}

impl FriendEvent {
    /// Normalizes a control item (`act_type == "fr"`) into [`FriendEvent`].
    pub fn from_raw(self_uid: &str, act: &str, mut data: serde_json::Value) -> Self {
        let event_type = get_friend_event_type(act);
        if let Some(s) = data.as_str()
            && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(s)
        {
            data = parsed;
        }
        if let Some(obj) = data.as_object_mut()
            && let Some(topic) = obj.get_mut("topic").and_then(|v| v.as_object_mut())
            && let Some(params_val) = topic.get("params").and_then(|p| p.as_str())
            && let Ok(parsed_params) = serde_json::from_str::<serde_json::Value>(params_val)
        {
            topic.insert("params".to_string(), parsed_params);
        }

        let (thread_id, is_self) = match event_type {
            FriendEventType::Add
            | FriendEventType::Remove
            | FriendEventType::Block
            | FriendEventType::Unblock
            | FriendEventType::BlockCall
            | FriendEventType::UnblockCall => {
                let tid = extract_friend_uid(self_uid, &data);
                let self_flag = !matches!(event_type, FriendEventType::Add | FriendEventType::Remove);
                (tid, self_flag)
            }
            FriendEventType::RejectRequest
            | FriendEventType::UndoRequest
            | FriendEventType::Request => {
                let tid = data.get("toUid").map(value_to_string).unwrap_or_default();
                let from = data.get("fromUid").map(value_to_string).unwrap_or_default();
                (tid, from == self_uid)
            }
            FriendEventType::SeenFriendRequest => (self_uid.to_string(), true),
            FriendEventType::PinCreate | FriendEventType::PinUnpin => {
                let tid = data
                    .get("conversationId")
                    .map(value_to_string)
                    .unwrap_or_default();
                let actor = data.get("actorId").map(value_to_string).unwrap_or_default();
                (tid, actor == self_uid)
            }
            FriendEventType::Unknown => (String::new(), false),
        };

        Self {
            event_type,
            act: act.to_string(),
            thread_id,
            is_self,
            data,
        }
    }
}

fn extract_friend_uid(self_uid: &str, data: &serde_json::Value) -> String {
    if let Some(obj) = data.as_object() {
        let direct = pick_first_str(&[Some(data)], &["uid", "userId", "user_id", "fid"]);
        if !direct.is_empty() {
            return direct;
        }
        let from = obj
            .get("fromUid")
            .and_then(scalar_to_non_empty_string)
            .unwrap_or_default();
        let to = obj
            .get("toUid")
            .and_then(scalar_to_non_empty_string)
            .unwrap_or_default();
        if !from.is_empty() && !to.is_empty() {
            if !self_uid.is_empty() && (from == self_uid || from == "0") {
                return to;
            }
            return from;
        }
        if !from.is_empty() {
            return from;
        }
        if !to.is_empty() {
            return to;
        }
        return String::new();
    }
    scalar_to_non_empty_string(data).unwrap_or_default()
}

/// Real-time control sync event emitted from WebSocket control frames.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControlSyncEvent {
    PollUpdated {
        group_id: String,
        poll_id: String,
    },
    MuteUpdated,
    PinnedConversUpdated,
    LabelsUpdated,
    ArchivedConversUpdated,
    HiddenChatUpdated,
    AutoDeleteUpdated,
    AliasUpdated,
    SelfProfileUpdated,
    QuickMessagesUpdated,
    PersonalBoardUpdated,
    AccountSettingsUpdated,
    MarkUnreadUpdated,
    UnreadsCleared {
        thread_type: ThreadType,
        thread_ids: Vec<String>,
    },
    ReactionsCleared {
        thread_type: ThreadType,
        thread_id: String,
        msg_id: String,
    },
    OneOneReminderUpdated {
        uid: String,
    },
    CloudMediaUpdated,
    StickerPacksSynced {
        version: i64,
        sticker_cates: Vec<i64>,
    },
    VoipEvent {
        uid: String,
        group_id: Option<String>,
        action: String,
        is_video: bool,
    },
    VoiceToTextFinished(VoiceToTextResult),
    VoipCall(VoipCallDetail),
    VoipRaw(serde_json::Value),
    PersonalCloud {
        act: String,
        data: serde_json::Value,
    },
    BackupPc2Mb {
        act: String,
        data: serde_json::Value,
    },
    EmojiStatusUpdated {
        act: String,
        status: EmojiStatusItem,
    },
    BlockSharingUpdated {
        thread_id: String,
        is_group: bool,
        is_enabled: bool,
        from_id: String,
        ts: i64,
    },
    MediaLinkRenewedPush {
        msg_id: String,
        cli_msg_id: String,
        url: String,
        thumb: String,
        raw_json: String,
    },
    CatalogSynced {
        act: String,
        catalog_id: String,
        product_id: String,
    },
    AutoReplySynced {
        act: String,
        item_id: String,
    },
    BankTransferSynced {
        act: String,
        account_id: String,
        bin: String,
    },
    OaBlockSynced {
        act: String,
        oa_id: String,
        is_blocked: bool,
    },
    UserDevicesSynced {
        act: String,
        device_id: String,
    },
    ContactTabReadSynced {
        ts: i64,
    },
    TranslateResultReceived {
        req_id: String,
        thread_id: String,
        msg_id: String,
        translated_text: String,
        src_lang: String,
        des_lang: String,
    },
    GroupTypeUpdated {
        group_id: String,
        group_type: i32,
    },
    GroupMultiMemberUpdated {
        group_id: String,
        member_ids: Vec<String>,
    },
    FriendListRefreshRequired,
    FriendSentRequestSynced {
        act: String,
        to_uid: String,
    },
    OneOnePinSynced {
        thread_id: String,
        msg_id: String,
        is_pinned: bool,
    },
    RecentSearchSynced {
        act: String,
        query: String,
    },
    ForceRefreshSettings {
        section: String,
    },
    ConvListBannerUpdated {
        banner_id: String,
        title: String,
        action_url: String,
    },
    ConvListBannerRemoved {
        banner_id: String,
    },
    MobileSyncStatus {
        act_type: String,
        act: String,
        sync_id: String,
        status: i32,
        payload: serde_json::Value,
    },
}

fn parse_control_data(content: &serde_json::Value) -> Option<serde_json::Value> {
    match content.get("data") {
        Some(serde_json::Value::String(s)) if !s.trim().is_empty() => {
            serde_json::from_str::<serde_json::Value>(s.trim()).ok()
        }
        Some(v @ serde_json::Value::Object(_)) => Some(v.clone()),
        _ => None,
    }
}

fn pick_first_i64(sources: &[Option<&serde_json::Value>], keys: &[&str]) -> Option<i64> {
    for src in sources.iter().flatten() {
        for key in keys {
            if let Some(v) = src.get(*key)
                && !v.is_null()
                && let Ok(n) = value_to_i64(v)
            {
                return Some(n);
            }
        }
    }
    None
}

fn pick_first_bool(sources: &[Option<&serde_json::Value>], keys: &[&str]) -> Option<bool> {
    for src in sources.iter().flatten() {
        for key in keys {
            if let Some(v) = src.get(*key) {
                match v {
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
    }
    None
}

fn extract_str_vec(val: &serde_json::Value) -> Vec<String> {
    match val {
        serde_json::Value::Array(arr) => arr
            .iter()
            .filter_map(|item| {
                scalar_to_non_empty_string(item).or_else(|| {
                    item.as_object().and_then(|obj| {
                        ["uid", "userId", "user_id", "id"]
                            .iter()
                            .find_map(|k| obj.get(*k).and_then(scalar_to_non_empty_string))
                    })
                })
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn is_truthy_extend_video(val: &serde_json::Value) -> bool {
    match val {
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::Number(n) => n.as_i64().unwrap_or(0) != 0,
        serde_json::Value::String(s) => {
            let t = s.trim();
            t == "1" || t.eq_ignore_ascii_case("true")
        }
        serde_json::Value::Array(arr) => !arr.is_empty(),
        serde_json::Value::Object(map) => match map.get("codec") {
            Some(serde_json::Value::Array(arr)) => !arr.is_empty(),
            Some(serde_json::Value::String(s)) => !s.trim().is_empty(),
            Some(_) => false,
            None => !map.is_empty(),
        },
        _ => false,
    }
}

fn extract_voip_is_video(sources: &[Option<&serde_json::Value>], action: &str) -> bool {
    for src in sources.iter().flatten() {
        if let Some(ext) = parse_lenient_json_value(src.get("extendData")).filter(|v| v.is_object())
        {
            let ext_ref = Some(ext.as_ref());
            let ext_flag = pick_first_bool(
                &[ext_ref],
                &["isVideo", "is_video", "videoCall", "video_call"],
            );
            if ext_flag == Some(true) {
                return true;
            }
            if let Some(ct) = ext
                .get("callType")
                .or_else(|| ext.get("call_type"))
                .filter(|v| {
                    !v.is_null()
                        && !matches!(v, serde_json::Value::String(s) if s.trim().is_empty())
                })
            {
                match json_as_i64(ct) {
                    Some(1) => return true,
                    Some(0) => return false,
                    _ => {}
                }
                if let Some(s) = ct.as_str()
                    && s.trim().to_ascii_lowercase().contains("video")
                {
                    return true;
                }
            } else if ext_flag == Some(false) {
                return false;
            } else if ext.get("video").is_some_and(is_truthy_extend_video) {
                return true;
            }
        }
    }

    if let Some(is_video) =
        pick_first_bool(sources, &["isVideo", "is_video", "videoCall", "video_call"])
    {
        return is_video;
    }

    for src in sources.iter().flatten() {
        if let Some(ct) = src
            .get("callType")
            .or_else(|| src.get("call_type"))
            .or_else(|| src.get("mediaType"))
            .or_else(|| src.get("typeRequest"))
        {
            match ct {
                serde_json::Value::String(s) => {
                    let low = s.trim().to_ascii_lowercase();
                    if low.contains("video") || matches!(low.as_str(), "2" | "3" | "6") {
                        return true;
                    }
                }
                serde_json::Value::Number(n) if matches!(n.as_i64(), Some(2 | 3 | 6)) => {
                    return true;
                }
                _ => {}
            }
        }
    }

    action.to_ascii_lowercase().contains("video")
}

impl ControlSyncEvent {
    /// Parses a `cmd = 601 / 603` control item (`act_type` + `content`) into [`ControlSyncEvent`].
    pub fn from_raw(act_type: &str, content: &serde_json::Value) -> Option<Self> {
        match act_type {
            "poll" => {
                let data_owned = parse_control_data(content);
                let sources = [data_owned.as_ref(), Some(content)];
                let group_id = pick_first_str(&sources, &["grid", "groupId", "group_id"]);
                let poll_id = pick_first_str(&sources, &["pollId", "poll_id", "id"]);
                Some(Self::PollUpdated { group_id, poll_id })
            }
            "mute" => Some(Self::MuteUpdated),
            "pinned_convers" => Some(Self::PinnedConversUpdated),
            "label_convers" => Some(Self::LabelsUpdated),
            "archived_chat" => Some(Self::ArchivedConversUpdated),
            "hidden_chat" => Some(Self::HiddenChatUpdated),
            "conv_settings" => {
                let act = content
                    .get("act")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .unwrap_or("");
                if act == "update_block_sharing" {
                    let data_owned = parse_control_data(content);
                    let sources = [data_owned.as_ref(), Some(content)];
                    let grid = pick_first_str(&sources, &["grid", "groupId", "group_id"]);
                    let is_group = !grid.is_empty()
                        || pick_first_bool(&sources, &["isGroup", "is_group"]).unwrap_or(false)
                        || pick_first_i64(&sources, &["type"]) == Some(1);
                    let thread_id = if !grid.is_empty() {
                        grid
                    } else {
                        pick_first_str(&sources, &["threadId", "thread_id", "uid", "idTo", "id"])
                    };
                    let is_enabled = pick_first_bool(
                        &sources,
                        &["isEnabled", "is_enabled", "blockSharing", "enable", "status"],
                    )
                    .unwrap_or(false);
                    let from_id =
                        pick_first_str(&sources, &["fromId", "fromUid", "uidFrom", "actorId"]);
                    let ts = pick_first_i64(&sources, &["ts", "updateTime", "time"]).unwrap_or(0);
                    Some(Self::BlockSharingUpdated {
                        thread_id,
                        is_group,
                        is_enabled,
                        from_id,
                        ts,
                    })
                } else {
                    Some(Self::AutoDeleteUpdated)
                }
            }
            "alias" => Some(Self::AliasUpdated),
            "profile" => Some(Self::SelfProfileUpdated),
            "quick_message" => Some(Self::QuickMessagesUpdated),
            "personal_board" => Some(Self::PersonalBoardUpdated),
            "my_settings" => Some(Self::AccountSettingsUpdated),
            "mark_unread" => Some(Self::MarkUnreadUpdated),
            "oneone" => {
                let data_owned = parse_control_data(content);
                let sources = [data_owned.as_ref(), Some(content)];
                let uid = pick_first_str(
                    &sources,
                    &[
                        "uid",
                        "toUid",
                        "user_id",
                        "userId",
                        "creatorUid",
                        "editorUid",
                        "fid",
                        "id",
                    ],
                );
                Some(Self::OneOneReminderUpdated { uid })
            }
            "media_send2me" => Some(Self::CloudMediaUpdated),
            "sticker" => {
                let act = content.get("act").and_then(|v| v.as_str()).unwrap_or("");
                if act != "sync" {
                    return None;
                }
                let data_owned = parse_control_data(content);
                let sources = [data_owned.as_ref(), Some(content)];
                let version = pick_first_i64(&sources, &["version", "ver"]).unwrap_or(0);
                let sticker_cates = sources
                    .iter()
                    .flatten()
                    .find_map(|src| {
                        src.get("sticker_cates")
                            .or_else(|| src.get("stickerCates"))
                            .map(extract_i64_vec)
                    })
                    .unwrap_or_default();
                Some(Self::StickerPacksSynced {
                    version,
                    sticker_cates,
                })
            }
            "voice2text" => Self::parse_voice_to_text_event(content),
            "voip" => Self::parse_voip_event(content),
            "emoji_status" => {
                let act = content
                    .get("act")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let data_owned = parse_control_data(content);
                let status = data_owned
                    .as_ref()
                    .and_then(|v| serde_json::from_value::<EmojiStatusItem>(v.clone()).ok())
                    .or_else(|| serde_json::from_value::<EmojiStatusItem>(content.clone()).ok())
                    .unwrap_or_default();
                Some(Self::EmojiStatusUpdated { act, status })
            }
            "renew_link" | "media_renew_link" => {
                let data_owned = parse_control_data(content);
                let sources = [data_owned.as_ref(), Some(content)];
                let msg_id = pick_first_str(&sources, &["msgId", "globalMsgId", "gmi", "id"]);
                let cli_msg_id = pick_first_str(&sources, &["cliMsgId", "cmi"]);
                let url = pick_first_str(&sources, &["url", "normalUrl", "hdUrl", "href"]);
                let thumb = pick_first_str(&sources, &["thumb", "thumbUrl"]);
                let raw_json = data_owned
                    .as_ref()
                    .unwrap_or(content)
                    .to_string();
                Some(Self::MediaLinkRenewedPush {
                    msg_id,
                    cli_msg_id,
                    url,
                    thumb,
                    raw_json,
                })
            }
            "catalog" | "prod_catalog" | "product_catalog" => {
                let act = content
                    .get("act")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let data_owned = parse_control_data(content);
                let sources = [data_owned.as_ref(), Some(content)];
                let catalog_id = pick_first_str(&sources, &["catalog_id", "catalogId"]);
                let product_id = pick_first_str(&sources, &["product_id", "productId", "id"]);
                Some(Self::CatalogSynced {
                    act,
                    catalog_id,
                    product_id,
                })
            }
            "auto_reply" | "autoreply" => {
                let act = content
                    .get("act")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let data_owned = parse_control_data(content);
                let sources = [data_owned.as_ref(), Some(content)];
                let item_id = pick_first_str(&sources, &["id", "itemId", "autoReplyId"]);
                Some(Self::AutoReplySynced { act, item_id })
            }
            "transfer" | "bank_transfer" => {
                let act = content
                    .get("act")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let data_owned = parse_control_data(content);
                let sources = [data_owned.as_ref(), Some(content)];
                let account_id = pick_first_str(&sources, &["account_id", "accountId", "id"]);
                let bin = pick_first_str(&sources, &["bin", "bankCode"]);
                Some(Self::BankTransferSynced {
                    act,
                    account_id,
                    bin,
                })
            }
            "oa" => {
                let act = content
                    .get("act")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let data_owned = parse_control_data(content);
                let sources = [data_owned.as_ref(), Some(content)];
                let oa_id = pick_first_str(&sources, &["oaId", "oa_id", "uid", "id"]);
                let is_blocked = pick_first_bool(&sources, &["isBlocked", "blocked", "block"])
                    .unwrap_or_else(|| act.eq_ignore_ascii_case("block"));
                Some(Self::OaBlockSynced {
                    act,
                    oa_id,
                    is_blocked,
                })
            }
            "user_device" | "user_devices" | "device" | "linked_device" => {
                let act = content
                    .get("act")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let data_owned = parse_control_data(content);
                let sources = [data_owned.as_ref(), Some(content)];
                let device_id = pick_first_str(&sources, &["deviceId", "device_id", "id"]);
                Some(Self::UserDevicesSynced { act, device_id })
            }
            "read_contact_tab" | "contact_tab" => {
                let data_owned = parse_control_data(content);
                let sources = [data_owned.as_ref(), Some(content)];
                let ts = pick_first_i64(&sources, &["ts", "lastRead", "time"]).unwrap_or(0);
                Some(Self::ContactTabReadSynced { ts })
            }
            "translate" | "ai_translate" | "aifeatures" => {
                let data_owned = parse_control_data(content);
                let sources = [data_owned.as_ref(), Some(content)];
                let req_id = pick_first_str(&sources, &["reqId", "req_id"]);
                let thread_id = pick_first_str(&sources, &["threadId", "thread_id", "uid", "grid"]);
                let msg_id = pick_first_str(&sources, &["msgId", "msg_id", "gmi"]);
                let translated_text =
                    pick_first_str(&sources, &["text", "translatedText", "translated"]);
                let src_lang = pick_first_str(&sources, &["srcLang", "src_lang"]);
                let des_lang = pick_first_str(&sources, &["desLang", "des_lang"]);
                Some(Self::TranslateResultReceived {
                    req_id,
                    thread_id,
                    msg_id,
                    translated_text,
                    src_lang,
                    des_lang,
                })
            }
            "group_type" | "update_group_type" => {
                let data_owned = parse_control_data(content);
                let sources = [data_owned.as_ref(), Some(content)];
                let group_id = pick_first_str(&sources, &["grid", "groupId", "group_id", "id"]);
                let group_type =
                    pick_first_i64(&sources, &["groupType", "group_type", "type"]).unwrap_or(0)
                        as i32;
                Some(Self::GroupTypeUpdated {
                    group_id,
                    group_type,
                })
            }
            "group_multi_member" | "multi_member" => {
                let data_owned = parse_control_data(content);
                let sources = [data_owned.as_ref(), Some(content)];
                let group_id = pick_first_str(&sources, &["grid", "groupId", "group_id", "id"]);
                let member_ids = sources
                    .iter()
                    .flatten()
                    .find_map(|src| {
                        src.get("memberIds")
                            .or_else(|| src.get("members"))
                            .or_else(|| src.get("updateMembers"))
                            .map(extract_str_vec)
                    })
                    .unwrap_or_default();
                Some(Self::GroupMultiMemberUpdated {
                    group_id,
                    member_ids,
                })
            }
            "refresh_friend" | "fr_refresh" | "friend_list" | "refresh_fr" => {
                Some(Self::FriendListRefreshRequired)
            }
            "fr_sent" | "sent_fr_req" | "friend_sent_req" => {
                let act = content
                    .get("act")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let data_owned = parse_control_data(content);
                let sources = [data_owned.as_ref(), Some(content)];
                let to_uid = pick_first_str(&sources, &["toUid", "uid", "fid", "id"]);
                Some(Self::FriendSentRequestSynced { act, to_uid })
            }
            "oneone_pin" | "pin_oneone" => {
                let act = content
                    .get("act")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let data_owned = parse_control_data(content);
                let sources = [data_owned.as_ref(), Some(content)];
                let thread_id = pick_first_str(
                    &sources,
                    &["threadId", "conversationId", "uid", "toUid", "fid"],
                );
                let msg_id = pick_first_str(&sources, &["msgId", "gmi", "topicId", "id"]);
                let is_pinned = pick_first_bool(&sources, &["isPinned", "pinned", "pin"])
                    .unwrap_or_else(|| !act.eq_ignore_ascii_case("unpin"));
                Some(Self::OneOnePinSynced {
                    thread_id,
                    msg_id,
                    is_pinned,
                })
            }
            "transfer_sync2" | "syncmsgmb" | "transfer_msg" => {
                let act = content
                    .get("act")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let data_owned = parse_control_data(content);
                let sources = [data_owned.as_ref(), Some(content)];
                let sync_id = pick_first_str(
                    &sources,
                    &["syncId", "sync_id", "sessionId", "session_id", "id"],
                );
                let status =
                    pick_first_i64(&sources, &["status", "state", "err", "error_code"])
                        .unwrap_or(0) as i32;
                let payload = data_owned.unwrap_or_else(|| content.clone());
                Some(Self::MobileSyncStatus {
                    act_type: act_type.to_string(),
                    act,
                    sync_id,
                    status,
                    payload,
                })
            }
            "personal_cloud" => {
                let act = content
                    .get("act")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let data = parse_control_data(content).unwrap_or_else(|| {
                    content
                        .get("data")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null)
                });
                Some(Self::PersonalCloud { act, data })
            }
            "backup_pc2mb" => {
                let act = content
                    .get("act")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let data = parse_control_data(content).unwrap_or_else(|| {
                    content
                        .get("data")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null)
                });
                Some(Self::BackupPc2Mb { act, data })
            }
            _ => None,
        }
    }

    /// Parses a `cmd = 602` control action (`act_type` + `act` + `action` JSON) into [`ControlSyncEvent`].
    pub fn from_ctrl_action(act_type: &str, act: &str, action: &serde_json::Value) -> Option<Self> {
        let data_owned = parse_control_data(action);
        let sources = [data_owned.as_ref(), Some(action)];
        match act_type {
            "recent_search" => {
                let query = pick_first_str(&sources, &["query", "keyword", "text", "id"]);
                Some(Self::RecentSearchSynced {
                    act: act.trim().to_string(),
                    query,
                })
            }
            "force_refresh" | "refresh_settings" => {
                let section = pick_first_str(&sources, &["section", "key", "type", "act"])
                    .trim()
                    .to_string();
                let resolved = if section.is_empty() {
                    act.trim().to_string()
                } else {
                    section
                };
                Some(Self::ForceRefreshSettings { section: resolved })
            }
            "banner" | "conv_list_banner" => {
                let banner_id = pick_first_str(&sources, &["bannerId", "banner_id", "id"]);
                if matches!(act.trim(), "remove" | "delete" | "hide") {
                    Some(Self::ConvListBannerRemoved { banner_id })
                } else {
                    let title = pick_first_str(&sources, &["title", "text", "content"]);
                    let action_url = pick_first_str(&sources, &["actionUrl", "url", "link"]);
                    Some(Self::ConvListBannerUpdated {
                        banner_id,
                        title,
                        action_url,
                    })
                }
            }
            "transfer_sync2" | "syncmsgmb" | "transfer_msg" => {
                Self::from_raw(act_type, action).map(|mut ev| {
                    if let Self::MobileSyncStatus {
                        act: inner_act, ..
                    } = &mut ev
                        && inner_act.is_empty()
                    {
                        let fallback = act.trim();
                        if !fallback.is_empty() {
                            *inner_act = fallback.to_string();
                        }
                    }
                    ev
                })
            }
            "personal_cloud" => {
                let resolved_act = if !act.trim().is_empty() {
                    act.trim().to_string()
                } else {
                    action
                        .get("act")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string()
                };
                let data = data_owned.unwrap_or_else(|| {
                    action
                        .get("data")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null)
                });
                Some(Self::PersonalCloud {
                    act: resolved_act,
                    data,
                })
            }
            "backup_pc2mb" => {
                let resolved_act = if !act.trim().is_empty() {
                    act.trim().to_string()
                } else {
                    action
                        .get("act")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string()
                };
                let data = data_owned.unwrap_or_else(|| {
                    action
                        .get("data")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null)
                });
                Some(Self::BackupPc2Mb {
                    act: resolved_act,
                    data,
                })
            }
            _ => None,
        }
    }

    /// Parses a `voice2text` `convert_finish` push control item from `cmd = 601/603`.
    pub fn parse_voice_to_text_event(content: &serde_json::Value) -> Option<Self> {
        let act = content.get("act").and_then(|v| v.as_str()).map(str::trim);
        if act != Some("convert_finish") {
            return None;
        }
        parse_voice_to_text_finish(content).map(Self::VoiceToTextFinished)
    }

    /// Parses full VoIP signaling metadata from either `cmd = 601/603` (`act_type = "voip"`) or `cmd = 604`.
    pub fn parse_voip_call_event(content: &serde_json::Value) -> Option<Self> {
        let detail = parse_voip_call_detail(content)?;
        if detail.uid.is_empty()
            && detail.group_id.is_none()
            && detail.action.is_empty()
            && detail.call_id.is_none()
        {
            return None;
        }
        Some(Self::VoipCall(detail))
    }

    /// Parses a VoIP control payload from either `cmd = 601/603` (`act_type = "voip"`) or `cmd = 604`.
    pub fn parse_voip_event(content: &serde_json::Value) -> Option<Self> {
        let detail = parse_voip_call_detail(content)?;
        if detail.uid.is_empty() && detail.group_id.is_none() && detail.action.is_empty() {
            return None;
        }
        Some(Self::VoipEvent {
            uid: detail.uid,
            group_id: detail.group_id,
            action: detail.action,
            is_video: detail.is_video,
        })
    }
}

/// Detailed VoIP signaling metadata parsed from `act_type = "voip"` or `cmd = 604` control frames.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct VoipCallDetail {
    pub uid: String,
    pub group_id: Option<String>,
    pub action: String,
    pub is_video: bool,
    pub call_id: Option<String>,
    pub caller_id: Option<String>,
    pub callee_id: Option<String>,
    pub codec: Option<String>,
    pub session_id: Option<String>,
    pub rtp_address: Option<String>,
    pub rtcp_address: Option<String>,
    pub call_type: Option<i32>,
    pub ts: Option<i64>,
}

fn pick_opt_str(sources: &[Option<&serde_json::Value>], keys: &[&str]) -> Option<String> {
    let val = pick_first_str(sources, keys);
    (!val.is_empty()).then_some(val)
}

fn pick_non_zero_opt_str(sources: &[Option<&serde_json::Value>], keys: &[&str]) -> Option<String> {
    for src in sources.iter().flatten() {
        for key in keys {
            if let Some(s) = src.get(*key).and_then(scalar_to_non_empty_string)
                && s != "0"
            {
                return Some(s);
            }
        }
    }
    None
}

/// Parses detailed VoIP signaling metadata from a `voip` or `cmd = 604` payload.
pub fn parse_voip_call_detail(content: &serde_json::Value) -> Option<VoipCallDetail> {
    let data_owned = parse_control_data(content);
    let params_owned = parse_lenient_json_value(data_owned.as_ref().and_then(|d| d.get("params")))
        .or_else(|| parse_lenient_json_value(content.get("params")))
        .filter(|v| v.is_object());
    let sources = [data_owned.as_ref(), Some(content), params_owned.as_deref()];
    let params_sources = [params_owned.as_deref(), data_owned.as_ref(), Some(content)];

    let action = content
        .get("act")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let direct = pick_first_str(
                &[data_owned.as_ref(), Some(content)],
                &["act", "action", "type"],
            );
            if !direct.is_empty() {
                direct
            } else {
                pick_first_str(&[params_owned.as_deref()], &["act", "action"])
            }
        });
    let uid = pick_first_str(
        &sources,
        &["uidN", "uid", "fromUid", "callerId", "callerUid", "userId"],
    );
    let group_id = pick_opt_str(&sources, &["gid", "groupId", "group_id", "grid"]);
    let call_id = pick_non_zero_opt_str(&params_sources, &["callId", "call_id"])
        .or_else(|| pick_non_zero_opt_str(&[params_owned.as_deref()], &["id"]));
    if uid.is_empty() && group_id.is_none() && action.is_empty() && call_id.is_none() {
        return None;
    }

    let is_video = extract_voip_is_video(&params_sources, &action);
    let caller_id = pick_opt_str(&sources, &["callerId", "callerUid", "uidN", "fromUid", "uid"]);
    let callee_id = pick_opt_str(&sources, &["calleeId", "toId", "uidTo", "calleeUid"]);
    let codec = pick_opt_str(&params_sources, &["codec"]);
    let session_id = pick_opt_str(
        &params_sources,
        &["sessId", "session_id", "session", "sessionId"],
    );
    let rtp_address = pick_opt_str(
        &params_sources,
        &["rtpAddress", "rtp_address", "rtpIP", "rtpIp", "rtpaddr", "rtp"],
    );
    let rtcp_address = pick_opt_str(
        &params_sources,
        &[
            "rtcpAddress",
            "rtcp_address",
            "rtcpIP",
            "rtcpIp",
            "rtcpaddr",
            "rtcp",
        ],
    );
    let call_type = pick_first_i64(
        &params_sources,
        &["callType", "call_type", "mediaType", "typeRequest"],
    )
    .and_then(|n| i32::try_from(n).ok());
    let ts = pick_first_i64(&sources, &["ts", "time"]);

    Some(VoipCallDetail {
        uid,
        group_id,
        action,
        is_video,
        call_id,
        caller_id,
        callee_id,
        codec,
        session_id,
        rtp_address,
        rtcp_address,
        call_type,
        ts,
    })
}

/// Control session item parsed from E2EE `cmd = 516/517/543..550/559/561/580..582` frames.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct E2eeSessionControlItem {
    pub cmd: u16,
    pub msg_id: String,
    pub uid_from: String,
    pub uid_to: String,
    pub device_id: i32,
    pub ts: i64,
    pub req_server_ts: i64,
    pub session_type: i32,
    pub delete_type: i32,
    pub thread_id: String,
    pub t_id: String,
    pub ignore: bool,
    pub data: serde_json::Value,
    pub raw: serde_json::Value,
}

impl Default for E2eeSessionControlItem {
    fn default() -> Self {
        Self {
            cmd: 0,
            msg_id: String::new(),
            uid_from: String::new(),
            uid_to: String::new(),
            device_id: -1,
            ts: 0,
            req_server_ts: 0,
            session_type: -1,
            delete_type: -1,
            thread_id: String::new(),
            t_id: String::new(),
            ignore: false,
            data: serde_json::Value::Null,
            raw: serde_json::Value::Null,
        }
    }
}

/// Server metadata for PC-to-Mobile text backup (`WS cmd = 632`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackupMsgMetadata {
    pub bkid: String,
    pub size: i64,
    pub created_time: i64,
    pub expired_time: i64,
    pub pc_device_name: String,
}

/// Voice-to-text conversion result delivered by `act_type = "voice2text"`, `act = "convert_finish"`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct VoiceToTextResult {
    #[serde(rename = "req_id", alias = "requestId", default, deserialize_with = "de_string_from_any")]
    pub req_id: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub text: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub url: String,
    #[serde(alias = "errorCode", default, deserialize_with = "de_i32_from_any")]
    pub err: i32,
    #[serde(rename = "has_more", alias = "isTruncated", default, deserialize_with = "de_bool_from_any")]
    pub has_more: bool,
}

/// Parses a `voice2text` `convert_finish` push control item (`{ act: "convert_finish", data }` or raw payload).
pub fn parse_voice_to_text_finish(content: &serde_json::Value) -> Option<VoiceToTextResult> {
    if let Some(act) = content.get("act").and_then(|v| v.as_str())
        && !act.trim().is_empty()
        && act.trim() != "convert_finish"
    {
        return None;
    }
    let data_owned = parse_control_data(content);
    let target = data_owned.as_ref().unwrap_or(content);
    let result: VoiceToTextResult = serde_json::from_value(target.clone()).ok()?;
    if result.req_id.trim().is_empty() {
        return None;
    }
    Some(result)
}

/// Group control event kind (`cmd = 601, act_type = "group"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GroupEventType {
    JoinRequest,
    JoinAccept,
    JoinReject,
    Join,
    Leave,
    RemoveMember,
    BlockMember,
    UnblockMember,
    UpdateSetting,
    Update,
    NewLink,
    DisableLink,
    AddAdmin,
    RemoveAdmin,
    ChangeOwner,
    Disperse,
    NewPinTopic,
    UpdatePinTopic,
    ReorderPinTopic,
    UpdateBoard,
    RemoveBoard,
    UpdateTopic,
    UnpinTopic,
    RemoveTopic,
    AcceptRemind,
    RejectRemind,
    RemindTopic,
    UpdateAvatar,
    Unknown,
}

/// Maps wire `act` string to [`GroupEventType`].
pub fn get_group_event_type(act: &str) -> GroupEventType {
    match act {
        "join_request" => GroupEventType::JoinRequest,
        "join_accept" => GroupEventType::JoinAccept,
        "join_reject" => GroupEventType::JoinReject,
        "join" => GroupEventType::Join,
        "leave" => GroupEventType::Leave,
        "remove_member" => GroupEventType::RemoveMember,
        "block_member" => GroupEventType::BlockMember,
        "unblock_member" => GroupEventType::UnblockMember,
        "update_setting" => GroupEventType::UpdateSetting,
        "update_avatar" => GroupEventType::UpdateAvatar,
        "update" => GroupEventType::Update,
        "new_link" => GroupEventType::NewLink,
        "disable_link" => GroupEventType::DisableLink,
        "add_admin" => GroupEventType::AddAdmin,
        "remove_admin" => GroupEventType::RemoveAdmin,
        "change_owner" => GroupEventType::ChangeOwner,
        "disperse" | "destroy" => GroupEventType::Disperse,
        "new_pin_topic" => GroupEventType::NewPinTopic,
        "update_pin_topic" => GroupEventType::UpdatePinTopic,
        "update_topic" => GroupEventType::UpdateTopic,
        "update_board" => GroupEventType::UpdateBoard,
        "remove_board" => GroupEventType::RemoveBoard,
        "reorder_pin_topic" => GroupEventType::ReorderPinTopic,
        "unpin_topic" => GroupEventType::UnpinTopic,
        "remove_topic" => GroupEventType::RemoveTopic,
        "accept_remind" => GroupEventType::AcceptRemind,
        "reject_remind" => GroupEventType::RejectRemind,
        "remind_topic" => GroupEventType::RemindTopic,
        _ => GroupEventType::Unknown,
    }
}

/// Normalized group control event.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GroupEvent {
    pub event_type: GroupEventType,
    pub act: String,
    pub thread_id: String,
    pub is_self: bool,
    pub data: serde_json::Value,
}

impl GroupEvent {
    /// Normalizes a control item (`act_type == "group"`) into [`GroupEvent`].
    pub fn from_raw(self_uid: &str, act: &str, mut data: serde_json::Value) -> Self {
        let event_type = get_group_event_type(act);
        if let Some(s) = data.as_str()
            && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(s)
        {
            data = parsed;
        }
        let thread_id = data
            .get("group_id")
            .or_else(|| data.get("groupId"))
            .or_else(|| data.get("grid"))
            .map(value_to_string)
            .unwrap_or_default();

        let source_matches = |d: &serde_json::Value| {
            d.get("sourceId")
                .or_else(|| d.get("source_id"))
                .map(value_to_string)
                .is_some_and(|id| !self_uid.is_empty() && id == self_uid)
        };

        let is_self = match event_type {
            GroupEventType::JoinRequest => false,
            GroupEventType::NewPinTopic
            | GroupEventType::UnpinTopic
            | GroupEventType::UpdatePinTopic
            | GroupEventType::ReorderPinTopic => data
                .get("actorId")
                .or_else(|| data.get("sourceId"))
                .or_else(|| data.get("source_id"))
                .map(value_to_string)
                .is_some_and(|id| !self_uid.is_empty() && id == self_uid),
            GroupEventType::RemindTopic => data
                .get("creatorId")
                .or_else(|| data.get("sourceId"))
                .or_else(|| data.get("source_id"))
                .map(value_to_string)
                .is_some_and(|id| !self_uid.is_empty() && id == self_uid),
            _ => source_matches(&data),
        };

        Self {
            event_type,
            act: act.to_string(),
            thread_id,
            is_self,
            data,
        }
    }

    /// Returns `true` if `uid` appears in `updateMembers` as a string, number, or member object (`id` / `uid` / `userId`).
    pub fn involves_member_uid(&self, uid: &str) -> bool {
        let target = uid.trim();
        if target.is_empty() {
            return false;
        }
        let Some(members) = self
            .data
            .get("updateMembers")
            .or_else(|| self.data.get("update_members"))
            .and_then(|v| v.as_array())
        else {
            return false;
        };
        members.iter().any(|entry| match entry {
            serde_json::Value::String(s) => s.trim() == target,
            serde_json::Value::Number(n) => n.to_string() == target,
            serde_json::Value::Object(map) => ["id", "uid", "userId", "user_id"].iter().any(|k| {
                match map.get(*k) {
                    Some(serde_json::Value::String(s)) => s.trim() == target,
                    Some(serde_json::Value::Number(n)) => n.to_string() == target,
                    _ => false,
                }
            }),
            _ => false,
        })
    }
}

// ---------------------------------------------------------------------------
// Stickers, Links, Uploads, Messaging API Payloads & Responses
// ---------------------------------------------------------------------------

/// Compact sticker entry returned by suggest/search endpoints.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct StickerBasic {
    #[serde(alias = "id", alias = "stickerId", default, deserialize_with = "de_i64_from_any")]
    pub sticker_id: i64,
    #[serde(
        rename = "cateId",
        alias = "cate_id",
        alias = "catId",
        alias = "cat_id",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub cate_id: i64,
    #[serde(rename = "type", alias = "sticker_type", default, deserialize_with = "de_i32_from_any")]
    pub sticker_type: i32,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub text: String,
    #[serde(rename = "stickerUrl", alias = "sticker_url", default, deserialize_with = "de_opt_string_from_any")]
    pub sticker_url: Option<String>,
    #[serde(
        rename = "stickerSpriteUrl",
        alias = "sticker_sprite_url",
        default,
        deserialize_with = "de_opt_string_from_any"
    )]
    pub sticker_sprite_url: Option<String>,
    #[serde(
        rename = "stickerWebpUrl",
        alias = "sticker_webp_url",
        default,
        deserialize_with = "de_opt_string_from_any"
    )]
    pub sticker_webp_url: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Detailed sticker metadata returned by `get_stickers_detail` and `get_sticker_category_detail`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct StickerDetail {
    #[serde(alias = "sticker_id", alias = "stickerId", default, deserialize_with = "de_i64_from_any")]
    pub id: i64,
    #[serde(
        rename = "cateId",
        alias = "cate_id",
        alias = "catId",
        alias = "cat_id",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub cate_id: i64,
    #[serde(rename = "type", alias = "sticker_type", default, deserialize_with = "de_i32_from_any")]
    pub sticker_type: i32,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub text: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub uri: String,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub fkey: i64,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub status: i32,
    #[serde(rename = "stickerUrl", alias = "sticker_url", default, deserialize_with = "de_string_from_any")]
    pub sticker_url: String,
    #[serde(
        rename = "stickerSpriteUrl",
        alias = "sticker_sprite_url",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub sticker_sprite_url: String,
    #[serde(
        rename = "stickerWebpUrl",
        alias = "sticker_webp_url",
        default,
        deserialize_with = "de_opt_string_from_any"
    )]
    pub sticker_webp_url: Option<String>,
    #[serde(rename = "totalFrames", alias = "total_frames", default, deserialize_with = "de_i32_from_any")]
    pub total_frames: i32,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub duration: i32,
    #[serde(rename = "effectId", alias = "effect_id", default, deserialize_with = "de_i64_from_any")]
    pub effect_id: i64,
    #[serde(default, deserialize_with = "de_opt_string_from_any")]
    pub checksum: Option<String>,
    #[serde(default, deserialize_with = "de_opt_i32_from_any")]
    pub ext: Option<i32>,
    #[serde(default, deserialize_with = "de_opt_i32_from_any")]
    pub source: Option<i32>,
    #[serde(default, deserialize_with = "de_opt_string_from_any")]
    pub fss: Option<String>,
    #[serde(rename = "fssInfo", alias = "fss_info", default, deserialize_with = "de_opt_string_from_any")]
    pub fss_info: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Payload required to send a sticker.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SendStickerPayload {
    pub id: i64,
    pub cate_id: i64,
    pub sticker_type: i32,
}

/// Media block inside [`ParsedLink`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ParsedLinkMedia {
    #[serde(rename = "type", default, deserialize_with = "de_i32_from_any")]
    pub media_type: i32,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub count: i32,
    #[serde(rename = "mediaTitle", default, deserialize_with = "de_string_from_any")]
    pub media_title: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub artist: String,
    #[serde(rename = "streamUrl", default, deserialize_with = "de_string_from_any")]
    pub stream_url: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub stream_icon: String,
}

/// Parsed OpenGraph / link-preview metadata returned by `/api/message/parselink`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ParsedLink {
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub thumb: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub title: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub desc: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub src: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub href: String,
    #[serde(default, deserialize_with = "de_struct_default")]
    pub media: ParsedLinkMedia,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub stream_icon: String,
}

/// Wrapper returned by `parse_link`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ParsedLinkResponse {
    #[serde(default, deserialize_with = "de_struct_default")]
    pub data: ParsedLink,
    #[serde(default, deserialize_with = "de_map_default")]
    pub error_maps: HashMap<String, i32>,
}

/// Options for `send_link`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SendLinkOptions {
    pub msg: Option<String>,
    pub link: String,
    pub ttl: Option<u64>,
    #[serde(default, rename = "clientId")]
    pub client_id: Option<i64>,
    #[serde(default)]
    pub urgency: Option<Urgency>,
    #[serde(skip)]
    pub parsed: Option<ParsedLink>,
}

/// Response from `send_link`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SendLinkResponse {
    #[serde(rename = "msgId", default, deserialize_with = "de_string_from_any")]
    pub msg_id: String,
}

/// Upload completion notification received over WebSocket (`cmd = 601, act_type = "file_done"`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UploadDoneData {
    pub file_url: String,
    pub file_id: String,
}

/// Uploaded image result from `upload_attachment`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UploadedImage {
    pub normal_url: String,
    pub hd_url: String,
    pub thumb_url: String,
    pub photo_id: String,
    pub client_file_id: i64,
    pub chunk_id: i32,
    pub width: u32,
    pub height: u32,
    pub total_size: u64,
    pub hd_size: u64,
}

/// Uploaded video or general file result from `upload_attachment`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UploadedFile {
    pub is_video: bool,
    pub file_url: String,
    pub file_id: String,
    pub client_file_id: i64,
    pub chunk_id: i32,
    pub checksum: String,
    pub total_size: u64,
    pub file_name: String,
}

/// Result item returned by `upload_attachment`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum UploadAttachmentResult {
    Image(UploadedImage),
    Video(UploadedFile),
    Others(UploadedFile),
}

/// Input source for uploading an attachment or GIF.
#[derive(Debug, Clone)]
pub enum AttachmentInput {
    Path {
        path: std::path::PathBuf,
        width: Option<u32>,
        height: Option<u32>,
    },
    Bytes {
        data: Vec<u8>,
        filename: String,
        width: Option<u32>,
        height: Option<u32>,
    },
}

/// Rich text style marker supported by Zalo messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextStyle {
    Bold,
    Italic,
    Underline,
    StrikeThrough,
    Red,
    Orange,
    Yellow,
    Green,
    Small,
    Big,
    UnorderedList,
    OrderedList,
    Indent { spaces: u32 },
}

impl TextStyle {
    pub fn wire_code(self) -> String {
        match self {
            Self::Bold => "b".to_string(),
            Self::Italic => "i".to_string(),
            Self::Underline => "u".to_string(),
            Self::StrikeThrough => "s".to_string(),
            Self::Red => "c_db342e".to_string(),
            Self::Orange => "c_f27806".to_string(),
            Self::Yellow => "c_f7b503".to_string(),
            Self::Green => "c_15a85f".to_string(),
            Self::Small => "f_13".to_string(),
            Self::Big => "f_18".to_string(),
            Self::UnorderedList => "lst_1".to_string(),
            Self::OrderedList => "lst_2".to_string(),
            Self::Indent { spaces } => format!("ind_{}0", if spaces == 0 { 1 } else { spaces }),
        }
    }
}

/// Formatted span inside [`OutgoingMessage`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OutgoingStyle {
    pub start: usize,
    pub len: usize,
    pub style: TextStyle,
}

/// Urgency level of an outgoing message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum Urgency {
    Default = 0,
    Important = 1,
    Urgent = 2,
}

/// Mention span inside [`OutgoingMessage`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OutgoingMention {
    pub pos: usize,
    pub uid: String,
    pub len: usize,
}

/// Quoted message metadata for replying to an existing message.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SendMessageQuote {
    pub content: serde_json::Value,
    pub msg_type: String,
    pub property_ext: Option<serde_json::Value>,
    pub uid_from: String,
    pub msg_id: String,
    pub cli_msg_id: String,
    pub ts: i64,
    pub ttl: i64,
}

/// Alias for [`SendMessageQuote`] used by attachment/media quote helpers.
pub type QuoteInput = SendMessageQuote;

/// High-level outgoing message builder input for `send_message`.
#[derive(Debug, Clone, Default)]
pub struct OutgoingMessage {
    pub msg: String,
    pub styles: Vec<OutgoingStyle>,
    pub urgency: Option<Urgency>,
    pub quote: Option<SendMessageQuote>,
    pub mentions: Vec<OutgoingMention>,
    pub attachments: Vec<AttachmentInput>,
    pub ttl: Option<u64>,
    pub client_id: Option<i64>,
}

impl OutgoingMessage {
    pub fn text(msg: impl Into<String>) -> Self {
        Self {
            msg: msg.into(),
            ..Default::default()
        }
    }
}

/// Metadata returned for each uploaded attachment sent via `send_attachments_bundle`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UploadedAttachmentResult {
    pub client_id: i64,
    pub msg_id: String,
    pub href: String,
    pub thumb: String,
    pub hd_url: String,
    pub file_size: i64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub file_name: String,
    pub is_image: bool,
    pub group_layout_id: Option<i64>,
    pub total_item_in_group: Option<usize>,
}

/// Single message send confirmation returned by Zalo.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SendMessageResult {
    #[serde(rename = "msgId", default, deserialize_with = "de_i64_from_any")]
    pub msg_id: i64,
}

/// Combined result returned by `send_message`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SendMessageResponse {
    pub message: Option<SendMessageResult>,
    pub attachment: Vec<UploadedAttachmentResult>,
}

/// Bubble layout type indicating a borderless photo-sticker message.
pub const MSG_BUBBLE_LAYOUT_TYPE_NO_BORDER: i32 = 3;

/// Options for sending a borderless photo-sticker by CDN URL (`/api/{message|group}/photo_url`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PhotoStickerSendOptions {
    pub ori_url: String,
    pub hd_url: String,
    pub thumb_url: String,
    pub webp_url: Option<String>,
    pub width: u32,
    pub height: u32,
    pub thumb_width: Option<u32>,
    pub thumb_height: Option<u32>,
    pub content_id: Option<String>,
    pub p_sticker_type: Option<i32>,
    pub src_str: Option<String>,
    pub src_type: Option<i32>,
    pub ttl: u64,
    pub client_id: Option<i64>,
    pub quote: Option<QuoteInput>,
    pub urgency: Option<Urgency>,
}

/// Builds the `properties` JSON object for a borderless photo-sticker payload.
pub fn build_no_border_sticker_properties(
    src_str: Option<&str>,
    src_type: Option<i32>,
) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    map.insert("subType".into(), serde_json::json!(0));
    map.insert("color".into(), serde_json::json!(-1));
    map.insert("size".into(), serde_json::json!(-1));
    map.insert(
        "type".into(),
        serde_json::json!(MSG_BUBBLE_LAYOUT_TYPE_NO_BORDER),
    );
    if src_str.is_some() || src_type.is_some() {
        let ext = serde_json::json!({
            "sSrcStr": src_str.unwrap_or(""),
            "sSrcType": src_type.unwrap_or(0),
        });
        map.insert("ext".into(), serde_json::Value::String(ext.to_string()));
    }
    serde_json::Value::Object(map)
}

fn parse_lenient_json_value(
    val: Option<&serde_json::Value>,
) -> Option<std::borrow::Cow<'_, serde_json::Value>> {
    match val? {
        serde_json::Value::Null => None,
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                serde_json::from_str::<serde_json::Value>(trimmed)
                    .ok()
                    .map(std::borrow::Cow::Owned)
            }
        }
        other => Some(std::borrow::Cow::Borrowed(other)),
    }
}

fn json_as_i64(val: &serde_json::Value) -> Option<i64> {
    val.as_i64()
        .or_else(|| val.as_u64().and_then(|u| i64::try_from(u).ok()))
        .or_else(|| val.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
}

fn is_non_empty_json_str(val: &serde_json::Value) -> bool {
    val.as_str().is_some_and(|s| !s.trim().is_empty())
}

/// Returns `true` when `property_ext` or `params` identifies a borderless photo-sticker message.
pub fn is_borderless_photo_sticker(
    property_ext: Option<&serde_json::Value>,
    params: Option<&serde_json::Value>,
) -> bool {
    let target_layout = i64::from(MSG_BUBBLE_LAYOUT_TYPE_NO_BORDER);
    if let Some(prop) = parse_lenient_json_value(property_ext)
        && (prop.get("type").and_then(json_as_i64) == Some(target_layout)
            || prop.get("msgBubbleLayoutType").and_then(json_as_i64) == Some(target_layout))
    {
        return true;
    }

    if let Some(p) = parse_lenient_json_value(params) {
        if p.get("pStickerType")
            .and_then(json_as_i64)
            .is_some_and(|v| v > 0)
        {
            return true;
        }
        let has_content_id = p.get("contentId").is_some_and(is_non_empty_json_str);
        let has_webp_url = parse_lenient_json_value(p.get("webp"))
            .is_some_and(|w| w.get("url").is_some_and(is_non_empty_json_str));
        if has_content_id && has_webp_url {
            return true;
        }
    }

    false
}

/// Generic `{ status: i32 }` response.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct StatusResponse {
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub status: i32,
}

/// Target specifying which message to react to.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReactionTarget {
    pub msg_id: String,
    pub cli_msg_id: String,
    pub thread_id: String,
    pub thread_type: ThreadType,
}

/// Response from `add_reaction`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AddReactionResponse {
    pub msg_ids: Vec<i64>,
}

/// Target specifying which message to delete.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DeleteMessageTarget {
    pub cli_msg_id: String,
    pub msg_id: String,
    pub uid_from: String,
    pub thread_id: String,
    pub thread_type: ThreadType,
}

/// Forward-reference metadata when forwarding a message.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ForwardReference {
    pub id: String,
    pub ts: i64,
    #[serde(rename = "logSrcType")]
    pub log_src_type: i32,
    #[serde(rename = "fwLvl")]
    pub fw_lvl: i32,
}

/// Forward message type wire codes from Zalo Web (`MSGTYPE_FORWARD_*`).
pub mod forward_msg_type {
    pub const FILE: u32 = 1;
    pub const PHOTO: u32 = 2;
    pub const VOICE: u32 = 3;
    pub const GIF: u32 = 4;
    pub const VIDEO: u32 = 5;
    pub const CONTACT: u32 = 6;
    pub const LOCATION: u32 = 7;
    pub const TEXT: u32 = 8;
    pub const STICKER: u32 = 9;
    pub const LINK: u32 = 10;
    pub const GROUP_PHOTO: u32 = 11;
}

/// Legacy text-forward payload kept for convenient text forwarding conversion.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ForwardMessagePayload {
    pub message: String,
    pub ttl: Option<u64>,
    pub reference: Option<ForwardReference>,
}

/// Structured input for `forward_message` supporting all Zalo forward types.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ForwardMessageInput {
    pub msg_type: u32,
    pub msg_info: serde_json::Value,
    pub ttl: Option<u64>,
    pub reference: Option<ForwardReference>,
    pub client_id: Option<i64>,
    #[serde(default)]
    pub urgency: Option<Urgency>,
}

impl ForwardMessageInput {
    /// Builds a text forward payload (`msgType = 8`).
    pub fn text(
        message: impl Into<String>,
        ttl: Option<u64>,
        reference: Option<ForwardReference>,
        client_id: Option<i64>,
    ) -> Self {
        Self {
            msg_type: forward_msg_type::TEXT,
            msg_info: serde_json::json!({ "message": message.into() }),
            ttl,
            reference,
            client_id,
            urgency: None,
        }
    }

    /// Builds a structured forward payload for photo, file, sticker, video, link, or custom `msgType`.
    pub fn custom(
        msg_type: u32,
        msg_info: serde_json::Value,
        ttl: Option<u64>,
        reference: Option<ForwardReference>,
        client_id: Option<i64>,
    ) -> Self {
        Self {
            msg_type,
            msg_info,
            ttl,
            reference,
            client_id,
            urgency: None,
        }
    }

    /// Attaches an optional urgency flag (`Important` / `Urgent`) to this forward request.
    pub fn with_urgency(mut self, urgency: Option<Urgency>) -> Self {
        self.urgency = urgency;
        self
    }
}

impl From<&ForwardMessagePayload> for ForwardMessageInput {
    fn from(value: &ForwardMessagePayload) -> Self {
        Self::text(
            value.message.clone(),
            value.ttl,
            value.reference.clone(),
            None,
        )
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ForwardMessageSuccess {
    #[serde(rename = "clientId", default, deserialize_with = "de_string_from_any")]
    pub client_id: String,
    #[serde(rename = "msgId", default, deserialize_with = "de_string_from_any")]
    pub msg_id: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ForwardMessageFail {
    #[serde(rename = "clientId", default, deserialize_with = "de_string_from_any")]
    pub client_id: String,
    #[serde(alias = "error", default, deserialize_with = "de_string_from_any")]
    pub error_code: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ForwardMessageResponse {
    #[serde(default, deserialize_with = "de_vec_default")]
    pub success: Vec<ForwardMessageSuccess>,
    #[serde(alias = "failed", default, deserialize_with = "de_vec_default")]
    pub fail: Vec<ForwardMessageFail>,
}

/// Message descriptor used by `send_seen_event` and `send_delivered_event`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReceiptMessageParam {
    pub msg_id: String,
    pub cli_msg_id: String,
    pub uid_from: String,
    pub id_to: String,
    pub msg_type: String,
    pub st: i32,
    pub at: i32,
    pub cmd: i32,
    pub ts: i64,
}

impl From<&ZaloMessage> for ReceiptMessageParam {
    fn from(m: &ZaloMessage) -> Self {
        Self {
            msg_id: m.msg_id.clone(),
            cli_msg_id: m.cli_msg_id.clone(),
            uid_from: m.uid_from.clone(),
            id_to: m.id_to.clone(),
            msg_type: m.msg_type.clone(),
            st: m.st,
            at: m.at,
            cmd: m.cmd,
            ts: m.ts,
        }
    }
}

pub const CLOUD_MSG_SRC_OVERFLOW: i32 = 1;
pub const CLOUD_MSG_SRC_RETRY: i32 = 2;
pub const CLOUD_MSG_SRC_LOADMORE: i32 = 3;
pub const CLOUD_MSG_SRC_RETRY_API: i32 = 4;
pub const CLOUD_MSG_SRC_BACKGROUND: i32 = 5;
pub const CLOUD_MSG_SRC_AUTO_FETCH_MINI_CLOUD: i32 = 6;
pub const CLOUD_MSG_SRC_UNKNOWN: i32 = -1;

/// Options for `get_cloud_message`.
#[derive(Debug, Clone)]
pub struct GetCloudMessageOptions {
    pub is_old: bool,
    pub local_msg_ids: Vec<String>,
    pub is_oa: bool,
    pub src: i32,
}

impl Default for GetCloudMessageOptions {
    fn default() -> Self {
        Self {
            is_old: false,
            local_msg_ids: Vec::new(),
            is_oa: false,
            src: CLOUD_MSG_SRC_UNKNOWN,
        }
    }
}

/// Paginated response from `get_cloud_message`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GetCloudMessageResponse {
    pub error: i32,
    pub messages: Vec<ZaloMessage>,
    pub undos: Vec<UndoEvent>,
    #[serde(default)]
    pub deletes: Vec<DeleteMessageEvent>,
    pub last_msg_id: String,
    pub min_msg_id: String,
    pub max_msg_id: String,
    pub msg_jump_id: String,
    pub has_more: i32,
    pub is_old: i32,
    pub is_filtered: i32,
    pub is_filtered_by_phase: i32,
    pub is_filtered_by_time_join: i32,
    pub root_msg_id: Option<String>,
    pub is_root_del: i32,
    pub ts_join_group: Option<i64>,
}

/// Alias matching callers referring to `GetCloudMessageResult`.
pub type GetCloudMessageResult = GetCloudMessageResponse;

impl GetCloudMessageResponse {
    /// Returns the best valid pagination cursor ID (`last_msg_id` -> `min_msg_id` -> oldest message `msg_id`),
    /// ignoring empty strings and `"0"`.
    pub fn effective_cursor_id(&self) -> String {
        let valid = |raw: &str| {
            let trimmed = raw.trim();
            (!trimmed.is_empty() && trimmed != "0").then(|| trimmed.to_string())
        };
        if let Some(id) = valid(&self.last_msg_id) {
            return id;
        }
        if let Some(id) = valid(&self.min_msg_id) {
            return id;
        }
        let mut best: Option<String> = None;
        for msg in &self.messages {
            let Some(cand) = valid(&msg.msg_id) else {
                continue;
            };
            let replace = match &best {
                None => true,
                Some(cur) => match (cand.parse::<u128>(), cur.parse::<u128>()) {
                    (Ok(a), Ok(b)) => a < b,
                    _ => cand < *cur,
                },
            };
            if replace {
                best = Some(cand);
            }
        }
        best.unwrap_or_default()
    }
}

/// Response from `get_group_chat_history`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GroupHistoryResponse {
    pub last_action_id: String,
    pub last_action_id_other: String,
    pub more: i32,
    pub messages: Vec<ZaloMessage>,
    pub undos: Vec<UndoEvent>,
    pub deletes: Vec<DeleteMessageEvent>,
}

/// Backward-compatible alias for [`GroupHistoryResponse`].
pub type GetGroupChatHistoryResponse = GroupHistoryResponse;

// ---------------------------------------------------------------------------
// Conversations (Pin / Mute / Unread)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GetPinConversationsResponse {
    #[serde(default, deserialize_with = "de_string_vec_default")]
    pub conversations: Vec<String>,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub version: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct MuteEntry {
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub id: String,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub duration: i64,
    #[serde(rename = "startTime", default, deserialize_with = "de_i64_from_any")]
    pub start_time: i64,
    #[serde(rename = "systemTime", default, deserialize_with = "de_i64_from_any")]
    pub system_time: i64,
    #[serde(rename = "currentTime", default, deserialize_with = "de_i64_from_any")]
    pub current_time: i64,
    #[serde(rename = "muteMode", default, deserialize_with = "de_i32_from_any")]
    pub mute_mode: i32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GetMuteResponse {
    #[serde(rename = "chatEntries", default, deserialize_with = "de_vec_default")]
    pub chat_entries: Vec<MuteEntry>,
    #[serde(rename = "groupChatEntries", default, deserialize_with = "de_vec_default")]
    pub group_chat_entries: Vec<MuteEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MuteDuration {
    OneHour,
    FourHours,
    Until8Am,
    Forever,
    Seconds(i64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum MuteAction {
    Mute = 1,
    Unmute = 3,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SetMuteParams {
    pub duration: MuteDuration,
    pub action: MuteAction,
}

impl Default for SetMuteParams {
    fn default() -> Self {
        Self {
            duration: MuteDuration::Forever,
            action: MuteAction::Mute,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UnreadMark {
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub id: i64,
    #[serde(rename = "cliMsgId", default, deserialize_with = "de_i64_from_any")]
    pub cli_msg_id: i64,
    #[serde(rename = "fromUid", default, deserialize_with = "de_i64_from_any")]
    pub from_uid: i64,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub ts: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UnreadMarkData {
    #[serde(rename = "convsGroup", default, deserialize_with = "de_vec_default")]
    pub convs_group: Vec<UnreadMark>,
    #[serde(rename = "convsUser", default, deserialize_with = "de_vec_default")]
    pub convs_user: Vec<UnreadMark>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GetUnreadMarkResponse {
    pub data: UnreadMarkData,
    pub status: i32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UnreadMarkUpdateData {
    #[serde(rename = "updateId", default, deserialize_with = "de_i64_from_any")]
    pub update_id: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UnreadMarkUpdateResponse {
    pub data: UnreadMarkUpdateData,
    pub status: i32,
}

/// Keepalive response returned by `/keepalive`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct KeepAliveResponse {
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub config_vesion: i64,
}

/// Unread reset cursor entry returned by `/api/preloadconvers/get-last-msgs`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClearUnreadEntry {
    #[serde(rename = "idTo", alias = "id_to", default, deserialize_with = "de_string_from_any")]
    pub id_to: String,
    #[serde(rename = "lastMsgId", alias = "last_msg_id", default, deserialize_with = "de_string_from_any")]
    pub last_msg_id: String,
    #[serde(rename = "isGroup", alias = "is_group", default, deserialize_with = "de_bool_from_any")]
    pub is_group: bool,
}

/// Preloaded latest conversation preview messages from `/api/preloadconvers/get-last-msgs`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PreloadLastMessagesResponse {
    #[serde(default, deserialize_with = "de_vec_default")]
    pub user_msgs: Vec<ZaloMessage>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub group_msgs: Vec<ZaloMessage>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub page_msgs: Vec<ZaloMessage>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub undos: Vec<UndoEvent>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub deletes: Vec<DeleteMessageEvent>,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub clear_unreads: Vec<ClearUnreadEntry>,
}

/// Sticker category metadata returned by `/api/message/sticker/category/list/v2`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct StickerCategory {
    #[serde(alias = "cate_id", alias = "cateId", default, deserialize_with = "de_i64_from_any")]
    pub id: i64,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub name: String,
    #[serde(
        rename = "iconUrl",
        alias = "icon_url",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub icon_url: String,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub status: i32,
    #[serde(
        rename = "type",
        alias = "cate_type",
        alias = "cateType",
        default,
        deserialize_with = "de_i32_from_any"
    )]
    pub cate_type: i32,
}

/// Recommended friend entry returned by `/api/friend/recommendsv2/list`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct RecommendedFriendItem {
    #[serde(rename = "userId", alias = "user_id", default, deserialize_with = "de_string_from_any")]
    pub user_id: String,
    #[serde(
        rename = "displayName",
        alias = "display_name",
        alias = "dName",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub display_name: String,
    #[serde(rename = "zaloName", alias = "zalo_name", default, deserialize_with = "de_string_from_any")]
    pub zalo_name: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub avatar: String,
    #[serde(rename = "recommType", alias = "recomm_type", default, deserialize_with = "de_i32_from_any")]
    pub recomm_type: i32,
    #[serde(
        rename = "recommTime",
        alias = "recomm_time",
        alias = "friendRequestFetchTime",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub recomm_time: i64,
    #[serde(rename = "recommSrc", alias = "recomm_src", default, deserialize_with = "de_i32_from_any")]
    pub recomm_src: i32,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub message: String,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub time: i64,
    #[serde(
        rename = "isSeen",
        alias = "seen",
        alias = "is_seen",
        default,
        deserialize_with = "de_bool_from_any"
    )]
    pub is_seen: bool,
}

/// Offline queue command descriptor advertised in WS `cmd=1, sub_cmd=1` handshake.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WsQueueCmd {
    #[serde(default, deserialize_with = "de_u16_from_any")]
    pub cmd: u16,
    #[serde(
        rename = "subCmd",
        alias = "sub_cmd",
        default,
        deserialize_with = "de_u8_from_any"
    )]
    pub sub_cmd: u8,
}

/// Media item returned by `/api/mediastore/preview` and `/api/media/oneone/preview`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct MediaStoreItem {
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub id: String,
    #[serde(
        rename = "type",
        alias = "media_type",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub media_type: String,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub sub_type: i32,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub owner_id: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub group_id: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub global_msg_id: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub client_msg_id: String,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub created_time: i64,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub title: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub file_name: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub src_url: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub thumb_url: String,
    #[serde(
        rename = "previewThumb",
        alias = "preview_thumb",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub preview_thumb: String,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub file_size: i64,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub checksum: String,
    #[serde(
        rename = "fileExt",
        alias = "file_ext",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub file_ext: String,
    #[serde(default, deserialize_with = "de_u32_from_any")]
    pub width: u32,
    #[serde(default, deserialize_with = "de_u32_from_any")]
    pub height: u32,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub duration: i64,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub fdata: String,
    #[serde(
        rename = "tWidth",
        alias = "t_width",
        default,
        deserialize_with = "de_u32_from_any"
    )]
    pub t_width: u32,
    #[serde(
        rename = "tHeight",
        alias = "t_height",
        default,
        deserialize_with = "de_u32_from_any"
    )]
    pub t_height: u32,
    #[serde(
        rename = "fType",
        alias = "f_type",
        default,
        deserialize_with = "de_i32_from_any"
    )]
    pub f_type: i32,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Response from `/api/mediastore/preview` and `/api/media/oneone/preview`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct MediaStorePreviewResponse {
    #[serde(default, deserialize_with = "de_vec_default")]
    pub items: Vec<MediaStoreItem>,
    #[serde(
        rename = "hasMore",
        alias = "has_more",
        default,
        deserialize_with = "de_bool_from_any"
    )]
    pub has_more: bool,
}

/// Alias matching callers referring to [`MediaStorePreviewResponse`] for `/mediastore/list`.
pub type MediaStoreListResponse = MediaStorePreviewResponse;

/// Pinned topic / reminder item returned by `/api/board/pin/list` or `/api/board/oneone/list`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PinnedTopicItem {
    #[serde(
        alias = "reminderId",
        alias = "topicId",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub id: String,
    #[serde(
        rename = "type",
        alias = "topicType",
        default,
        deserialize_with = "de_i32_from_any"
    )]
    pub topic_type: i32,
    #[serde(
        rename = "creatorId",
        alias = "creator_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub creator_id: String,
    #[serde(
        rename = "createTime",
        alias = "create_time",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub create_time: i64,
    #[serde(
        rename = "editorId",
        alias = "editor_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub editor_id: String,
    #[serde(
        rename = "editTime",
        alias = "edit_time",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub edit_time: i64,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub color: i64,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub emoji: String,
    #[serde(
        rename = "startTime",
        alias = "start_time",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub start_time: i64,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub duration: i64,
    #[serde(default, deserialize_with = "de_json_string")]
    pub params: String,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub repeat: i32,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Options for pinning or creating a board topic via `pin_board_topic`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PinBoardTopicOptions {
    /// Board topic kind (`0` = text, `1` = link, `2` = message, `3` = poll, `4` = reminder).
    pub topic_type: i32,
    /// Existing group topic ID when calling `/api/board/pinv2`; `None` creates via `/api/board/topic/createv2`.
    pub topic_id: Option<String>,
    /// Topic payload (`params` object or string, serialized into JSON).
    pub params: serde_json::Value,
    pub emoji: Option<String>,
    pub color: Option<i64>,
    pub start_time: Option<i64>,
    pub duration: Option<i64>,
    pub repeat: Option<i32>,
}

/// Conversation label returned by `/api/convlabel/get`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ConversationLabel {
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub id: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub text: String,
    #[serde(
        rename = "textKey",
        alias = "text_key",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub text_key: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub color: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub emoji: String,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub offset: i32,
    #[serde(default, deserialize_with = "de_string_vec_default")]
    pub conversations: Vec<String>,
}

/// Response from `/api/convlabel/get` and `/api/convlabel/update`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ConversationLabelsResponse {
    #[serde(
        rename = "labelData",
        alias = "label_data",
        default,
        deserialize_with = "de_conversation_labels"
    )]
    pub label_data: Vec<ConversationLabel>,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub version: i64,
    #[serde(
        rename = "lastUpdateTime",
        alias = "last_update_time",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub last_update_time: i64,
}

/// Single option inside a group poll (`/api/poll/*`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PollOption {
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub option_id: i64,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub content: String,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub votes: i64,
    #[serde(default, deserialize_with = "de_bool_from_any")]
    pub voted: bool,
    #[serde(default, deserialize_with = "de_string_vec_default")]
    pub voters: Vec<String>,
}

/// Detailed poll state returned by `/api/poll/detail`, `/api/poll/create`, and `/api/poll/vote`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PollDetail {
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub poll_id: i64,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub group_id: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub question: String,
    #[serde(default, deserialize_with = "de_vec_default")]
    pub options: Vec<PollOption>,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub creator: String,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub created_time: i64,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub expired_time: i64,
    #[serde(default, deserialize_with = "de_bool_from_any")]
    pub allow_multi_choices: bool,
    #[serde(default, deserialize_with = "de_bool_from_any")]
    pub allow_add_new_option: bool,
    #[serde(default, deserialize_with = "de_bool_from_any")]
    pub is_anonymous: bool,
    #[serde(default, deserialize_with = "de_bool_from_any")]
    pub is_hide_vote_preview: bool,
    #[serde(default, alias = "closed", deserialize_with = "de_bool_from_any")]
    pub is_closed: bool,
    #[serde(default, deserialize_with = "de_bool_from_any")]
    pub joined: bool,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub poll_type: i32,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub num_vote: i64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Options for creating a group poll via `/api/poll/create`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CreatePollOptions {
    pub question: String,
    pub options: Vec<String>,
    pub allow_multi_choices: bool,
    pub allow_add_new_option: bool,
    pub is_anonymous: bool,
    pub is_hide_vote_preview: bool,
    pub expired_time: i64,
    pub pin_to_board: bool,
}

/// Group invite link metadata returned by `/api/group/link/detail` and `/api/group/link/new`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GroupLinkDetail {
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub link: String,
    #[serde(default, deserialize_with = "de_bool_from_any")]
    pub enabled: bool,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub expiration_date: i64,
}

/// Target identifying an outgoing message in batch recall (`undo_messages_batch`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UndoTarget {
    #[serde(rename = "cliMsgId", alias = "cli_msg_id")]
    pub cli_msg_id: String,
    #[serde(rename = "cliMsgIdUndo", alias = "cli_msg_id_undo")]
    pub cli_msg_id_undo: String,
    #[serde(rename = "globalMsgId", alias = "global_msg_id", alias = "msgId")]
    pub global_msg_id: String,
}

/// Voice upload and delivery result returned by `upload_and_send_voice`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UploadedVoiceResult {
    pub msg_id: String,
    pub client_id: i64,
    pub voice_url: String,
}

/// Video upload and delivery result returned by `upload_and_send_video`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UploadedVideoResult {
    pub msg_id: String,
    pub client_id: i64,
    pub video_url: String,
    pub thumb_url: String,
    pub file_size: u64,
    pub width: u32,
    pub height: u32,
    pub duration_ms: i64,
    pub title: String,
}

/// GIF metadata returned by `/api/message/giphy/trending`, `search`, and sticker suggest.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GifItem {
    #[serde(
        alias = "gifId",
        alias = "gif_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub id: String,
    #[serde(
        rename = "gifUrl",
        alias = "gif_url",
        alias = "url",
        alias = "normal",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub url: String,
    #[serde(
        rename = "thumbUrl",
        alias = "thumb_url",
        alias = "thumb",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub thumb: String,
    #[serde(default, deserialize_with = "de_u32_from_any")]
    pub width: u32,
    #[serde(default, deserialize_with = "de_u32_from_any")]
    pub height: u32,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub title: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Full suggestion payload returned by `/api/message/sticker/suggest/stickers`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct StickerSuggestResponse {
    #[serde(default, deserialize_with = "de_vec_lenient")]
    pub sugg_sticker: Vec<StickerBasic>,
    #[serde(default, deserialize_with = "de_vec_lenient")]
    pub sugg_gif: Vec<GifItem>,
    #[serde(default, deserialize_with = "de_vec_lenient")]
    pub sugg_guggy: Vec<serde_json::Value>,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub expired_time: i64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// User's personalized sticker category list returned by `/api/message/sticker/personalized/list` and `/update`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PersonalizedStickerPacks {
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub version: i64,
    #[serde(default, deserialize_with = "de_vec_i64_lenient")]
    pub sticker_cates: Vec<i64>,
    #[serde(default, alias = "removeSticker", alias = "remove_sticker")]
    pub remove_sticker: Vec<serde_json::Value>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl PersonalizedStickerPacks {
    /// Extracts positive removed/blacklisted sticker IDs from `removeSticker`.
    pub fn removed_sticker_ids(&self) -> HashSet<i64> {
        let mut out = HashSet::new();
        for entry in &self.remove_sticker {
            let val = if let Some(obj) = entry.as_object() {
                obj.get("sticker_id")
                    .or_else(|| obj.get("stickerId"))
                    .or_else(|| obj.get("id"))
            } else {
                Some(entry)
            };
            if let Some(id) = val.and_then(|v| {
                v.as_i64()
                    .or_else(|| v.as_u64().and_then(|u| i64::try_from(u).ok()))
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
            }) && id > 0
            {
                out.insert(id);
            }
        }
        out
    }
}

/// Group or conversation notice/board topic item from `/api/board/list`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BoardTopic {
    #[serde(
        alias = "topicId",
        alias = "reminderId",
        alias = "topic_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub id: String,
    #[serde(
        rename = "type",
        alias = "topicType",
        default,
        deserialize_with = "de_i32_from_any"
    )]
    pub topic_type: i32,
    #[serde(
        rename = "creatorId",
        alias = "creator_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub creator_id: String,
    #[serde(
        rename = "createTime",
        alias = "create_time",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub create_time: i64,
    #[serde(
        rename = "editorId",
        alias = "editor_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub editor_id: String,
    #[serde(
        rename = "editTime",
        alias = "edit_time",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub edit_time: i64,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub color: i64,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub emoji: String,
    #[serde(
        rename = "startTime",
        alias = "start_time",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub start_time: i64,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub duration: i64,
    #[serde(default, deserialize_with = "de_json_string")]
    pub params: String,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub repeat: i32,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Calendar/event reminder item from `/api/board/listReminder` or `/api/board/oneone/list`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ReminderItem {
    #[serde(
        alias = "reminderId",
        alias = "topicId",
        alias = "eventId",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub id: String,
    #[serde(
        rename = "type",
        alias = "topicType",
        default,
        deserialize_with = "de_i32_from_any"
    )]
    pub topic_type: i32,
    #[serde(
        rename = "creatorId",
        alias = "creator_id",
        alias = "uid",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub creator_id: String,
    #[serde(
        rename = "createTime",
        alias = "create_time",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub create_time: i64,
    #[serde(
        rename = "editorId",
        alias = "editor_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub editor_id: String,
    #[serde(
        rename = "editTime",
        alias = "edit_time",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub edit_time: i64,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub color: i64,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub emoji: String,
    #[serde(
        rename = "startTime",
        alias = "start_time",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub start_time: i64,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub duration: i64,
    #[serde(default, deserialize_with = "de_json_string")]
    pub params: String,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub repeat: i32,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Accept/reject member lists returned by `/api/board/topic/listResponseEvent`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReminderResponses {
    pub accept_members: Vec<String>,
    pub reject_members: Vec<String>,
}

/// Quick-message shortcut entry returned by `/api/quickmessage/list`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct QuickMessageItem {
    #[serde(
        alias = "itemId",
        alias = "item_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub id: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub keyword: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub message: String,
    #[serde(default)]
    pub media: Option<serde_json::Value>,
    #[serde(rename = "type", alias = "item_type", default, deserialize_with = "de_i32_from_any")]
    pub item_type: i32,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Hidden conversation descriptor returned by `/api/hiddenconvers/get-all`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct HiddenChatItem {
    #[serde(
        alias = "threadId",
        alias = "uid",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub thread_id: String,
    #[serde(alias = "isGroup", default, deserialize_with = "de_bool_from_any")]
    pub is_group: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Alias for [`HiddenChatItem`] representing a hidden conversation entry.
pub type HiddenThread = HiddenChatItem;

/// Response from `/api/hiddenconvers/get-all` including server PIN digest and hidden threads.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct HiddenConversationsResponse {
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub pin: String,
    #[serde(
        alias = "items",
        alias = "data",
        default,
        deserialize_with = "de_vec_lenient"
    )]
    pub threads: Vec<HiddenThread>,
}

/// Auto-delete (disappearing messages) conversation configuration entry.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AutoDeleteConv {
    #[serde(
        rename = "destId",
        alias = "threadId",
        alias = "thread_id",
        alias = "dest_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub dest_id: String,
    #[serde(
        rename = "isGroup",
        alias = "is_group",
        default,
        deserialize_with = "de_bool_from_any"
    )]
    pub is_group: bool,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub ttl: i64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Archived chat item (`type`: `1` = group, `0` = user).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ArchivedChatItem {
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub id: String,
    #[serde(rename = "type", default, deserialize_with = "de_i32_from_any")]
    pub conv_type: i32,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Response from `/api/archivedchat/list` and `/api/archivedchat/update`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ArchivedChatListResponse {
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub version: i64,
    #[serde(default, deserialize_with = "de_vec_lenient")]
    pub items: Vec<ArchivedChatItem>,
    #[serde(
        rename = "needSync",
        alias = "need_sync",
        default,
        deserialize_with = "de_bool_from_any"
    )]
    pub need_sync: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Personal To-Do task item from `/api/board/personal/*`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TodoItem {
    #[serde(
        alias = "taskId",
        alias = "task_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub id: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub content: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub description: String,
    #[serde(default, deserialize_with = "de_todo_users_vec")]
    pub assignees: Vec<String>,
    #[serde(default, deserialize_with = "de_todo_users_vec")]
    pub watchers: Vec<String>,
    #[serde(default, deserialize_with = "de_todo_user_from_any")]
    pub creator: String,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub status: i32,
    #[serde(
        rename = "dueDate",
        alias = "due_date",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub due_date: i64,
    #[serde(
        rename = "dateDefaultType",
        alias = "date_default_type",
        default,
        deserialize_with = "de_i32_from_any"
    )]
    pub date_default_type: i32,
    #[serde(rename = "extra", default, deserialize_with = "de_json_string")]
    pub extra_json: String,
    #[serde(default)]
    pub schedule: Option<serde_json::Value>,
    #[serde(
        rename = "updateTime",
        alias = "update_time",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub update_time: i64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Input parameters for updating a personal To-Do task via `update_todo`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct UpdateTodoInput {
    pub id: String,
    pub content: String,
    pub description: String,
    pub assignees: Vec<String>,
    pub watchers: Vec<String>,
    pub creator: String,
    pub status: i32,
    pub due_date: i64,
    pub date_default_type: i32,
    pub extra: Option<serde_json::Value>,
    pub schedule: Option<serde_json::Value>,
    pub update_time: Option<i64>,
}

/// Input parameters for creating a personal To-Do task via `create_todo`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CreateTodoInput {
    pub content: String,
    pub description: String,
    pub assignees: Vec<String>,
    pub watchers: Vec<String>,
    pub due_date: Option<i64>,
    pub date_default_type: Option<i32>,
    pub status: Option<i32>,
    pub extra: Option<serde_json::Value>,
    pub schedule: Option<serde_json::Value>,
}

/// Incremental synchronization response from `/api/board/personal/todo/verify`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TodoVerifyResponse {
    #[serde(
        rename = "scrollId",
        alias = "scroll_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub scroll_id: String,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub timestamp: i64,
    #[serde(default, deserialize_with = "de_vec_lenient")]
    pub updated: Vec<TodoItem>,
    #[serde(default, deserialize_with = "de_vec_lenient")]
    pub deleted: Vec<serde_json::Value>,
}

/// Contact alias entry returned by `/api/alias/list/v2`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AliasItem {
    #[serde(
        rename = "userId",
        alias = "user_id",
        alias = "friendId",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub user_id: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub alias: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Paginated response from `/api/alias/list/v2`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AliasListResponse {
    #[serde(default, deserialize_with = "de_vec_lenient")]
    pub items: Vec<AliasItem>,
    #[serde(
        rename = "updateTime",
        alias = "update_time",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub update_time: i64,
    #[serde(
        rename = "hasMore",
        alias = "has_more",
        default,
        deserialize_with = "de_bool_from_any"
    )]
    pub has_more: bool,
}

/// Common-groups mapping entry returned by `/api/friend/group/related`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommonGroupsEntry {
    pub user_id: String,
    pub group_ids: Vec<String>,
}

/// Response from `/api/friend/blocklistv2`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BlockedUsersResponse {
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub version: i64,
    #[serde(default, deserialize_with = "de_vec_lenient")]
    pub profiles: Vec<User>,
    #[serde(default, deserialize_with = "de_bool_from_any")]
    pub has_more: bool,
}

/// Profile update input for `/api/social/profile/update`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateProfileInput {
    pub name: String,
    pub gender: i32,
    #[serde(default)]
    pub dob_ymd: Option<String>,
}

/// User privacy & account settings returned by `/api/setting/me`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AccountSettings {
    #[serde(default, deserialize_with = "de_setting_flag")]
    pub show_online_status: i32,
    #[serde(default, deserialize_with = "de_setting_flag")]
    pub view_birthday: i32,
    #[serde(default, deserialize_with = "de_setting_flag")]
    pub display_seen_status: i32,
    #[serde(default, deserialize_with = "de_setting_flag")]
    pub receive_message: i32,
    #[serde(default, deserialize_with = "de_setting_flag")]
    pub accept_stranger_call: i32,
    #[serde(default, deserialize_with = "de_setting_flag")]
    pub add_friend_via_phone: i32,
    #[serde(default, deserialize_with = "de_setting_flag")]
    pub add_friend_via_qr: i32,
    #[serde(default, deserialize_with = "de_setting_flag")]
    pub add_friend_via_group: i32,
    #[serde(default, deserialize_with = "de_setting_flag")]
    pub add_friend_via_contact: i32,
    #[serde(default, deserialize_with = "de_setting_flag")]
    pub display_on_recommend_friend: i32,
    #[serde(default, deserialize_with = "de_setting_flag")]
    pub archived_chat_status: i32,
    #[serde(default, deserialize_with = "de_setting_flag")]
    pub quick_message_status: i32,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Pending group member waiting for approval (`/api/group/pending-mems/list`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PendingGroupMember {
    #[serde(
        alias = "uid",
        alias = "userId",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub id: String,
    #[serde(
        rename = "displayName",
        alias = "dName",
        alias = "display_name",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub display_name: String,
    #[serde(
        rename = "zaloName",
        alias = "zalo_name",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub zalo_name: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub avatar: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Paginated blocked group members response (`/api/group/blockedmems/list`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct BlockedGroupMembersResponse {
    #[serde(default, deserialize_with = "de_vec_lenient")]
    pub blocked_members: Vec<GroupMember>,
    #[serde(default, deserialize_with = "de_bool_from_any")]
    pub has_more: bool,
}

/// Preview metadata returned by `/api/group/link/ginfo`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GroupLinkInfo {
    #[serde(
        rename = "groupId",
        alias = "group_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub group_id: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub name: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub desc: String,
    #[serde(rename = "type", default, deserialize_with = "de_i32_from_any")]
    pub group_type: i32,
    #[serde(
        rename = "creatorId",
        alias = "creator_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub creator_id: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub avt: String,
    #[serde(
        rename = "totalMember",
        alias = "total_member",
        default,
        deserialize_with = "de_i32_from_any"
    )]
    pub total_member: i32,
    #[serde(rename = "adminIds", default, deserialize_with = "de_string_vec_default")]
    pub admin_ids: Vec<String>,
    #[serde(default, deserialize_with = "de_vec_lenient")]
    pub admins: Vec<GroupMember>,
    #[serde(
        rename = "currentMems",
        alias = "current_mems",
        default,
        deserialize_with = "de_vec_lenient"
    )]
    pub current_mems: Vec<GroupMember>,
    #[serde(rename = "hasMoreMember", default, deserialize_with = "de_bool_from_any")]
    pub has_more_member: bool,
    #[serde(default, deserialize_with = "de_struct_default")]
    pub setting: GroupSetting,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// User summary embedded in `inviterInfo` / `grCreatorInfo` of a group invitation.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GroupInvitationUser {
    #[serde(
        rename = "userId",
        alias = "uid",
        alias = "id",
        alias = "user_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub user_id: String,
    #[serde(
        rename = "dName",
        alias = "displayName",
        alias = "display_name",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub d_name: String,
    #[serde(
        rename = "zaloName",
        alias = "zalo_name",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub zalo_name: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub avatar: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Group invitation item returned by `/api/group/inv-box/list`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GroupInvitationItem {
    #[serde(
        rename = "groupId",
        alias = "grid",
        alias = "grId",
        alias = "group_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub group_id: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub name: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub avt: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub desc: String,
    #[serde(
        rename = "totalMember",
        alias = "total_member",
        default,
        deserialize_with = "de_i32_from_any"
    )]
    pub total_member: i32,
    #[serde(rename = "type", alias = "invType", alias = "inv_type", default, deserialize_with = "de_i32_from_any")]
    pub inv_type: i32,
    #[serde(rename = "expiredTs", alias = "expired_ts", default, deserialize_with = "de_i64_from_any")]
    pub expired_ts: i64,
    #[serde(rename = "inviterInfo", alias = "inviter_info", default)]
    pub inviter_info: Option<GroupInvitationUser>,
    #[serde(rename = "grCreatorInfo", alias = "gr_creator_info", default)]
    pub gr_creator_info: Option<GroupInvitationUser>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Response from `/api/group/inv-box/list`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GroupInvitationsResponse {
    #[serde(
        alias = "invs",
        alias = "invitations",
        alias = "groupInvs",
        default,
        deserialize_with = "de_vec_lenient"
    )]
    pub invitations: Vec<GroupInvitationItem>,
    #[serde(rename = "hasMore", alias = "has_more", default, deserialize_with = "de_bool_from_any")]
    pub has_more: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Batch cloud sync response returned by `/api/cm/mget`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CloudBatchMessagesResponse {
    pub groups: HashMap<String, Vec<ZaloMessage>>,
    pub undos: HashMap<String, Vec<UndoEvent>>,
}

/// Recent search conversation entry from `/api/recentsearch/list` or `/api/recentsearch/update`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecentSearchItem {
    #[serde(
        alias = "userId",
        alias = "user_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub id: String,
    #[serde(rename = "type", default, deserialize_with = "de_i32_from_any")]
    pub item_type: i32,
    #[serde(
        rename = "last_update_time",
        alias = "lastUpdateTime",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub last_update_time: i64,
}

/// Recent search keyword entry from `/api/recentsearch/list` or `/api/recentsearch/update`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecentKeywordItem {
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub key: String,
    #[serde(
        rename = "last_update_time",
        alias = "lastUpdateTime",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub last_update_time: i64,
}

/// Synchronized recent searches & keywords returned by `/api/recentsearch/list` or `/api/recentsearch/update`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecentSearchListResponse {
    #[serde(default, deserialize_with = "de_vec_lenient")]
    pub list_recent: Vec<RecentSearchItem>,
    #[serde(default, deserialize_with = "de_vec_lenient")]
    pub list_keyword: Vec<RecentKeywordItem>,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub version: i64,
}

fn default_reaction_msg_type() -> i32 {
    1
}

/// Single reaction action within a batched `add_reactions_batch` request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReactionBatchEntry {
    pub msg_id: String,
    pub cli_msg_id: String,
    pub reaction: ReactionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<i64>,
    #[serde(default = "default_reaction_msg_type")]
    pub msg_type: i32,
}

impl ReactionBatchEntry {
    /// Creates a new reaction batch item with default `msg_type = 1` and automatic `client_id`.
    pub fn new(
        msg_id: impl Into<String>,
        cli_msg_id: impl Into<String>,
        reaction: ReactionKind,
    ) -> Self {
        Self {
            msg_id: msg_id.into(),
            cli_msg_id: cli_msg_id.into(),
            reaction,
            client_id: None,
            msg_type: 1,
        }
    }
}

/// Batched multi-reaction request payload targeting a single conversation thread.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ReactBatchInput {
    pub thread_id: String,
    pub thread_type: ThreadType,
    pub items: Vec<ReactionBatchEntry>,
}

/// Topic reference used by board reorder and multi-unpin APIs.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BoardTopicRef {
    #[serde(
        rename = "topicId",
        alias = "topic_id",
        alias = "id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub topic_id: String,
    #[serde(
        rename = "topicType",
        alias = "topic_type",
        alias = "type",
        default,
        deserialize_with = "de_i32_from_any"
    )]
    pub topic_type: i32,
}

/// Version-aware response from `get_pinned_topics_with_version`, reorder, and multi-unpin endpoints.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PinnedTopicsResponse {
    #[serde(default, deserialize_with = "de_vec_lenient")]
    pub items: Vec<PinnedTopicItem>,
    #[serde(
        rename = "boardVersion",
        alias = "board_version",
        alias = "version",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub board_version: i64,
    #[serde(
        rename = "pinLimit",
        alias = "pin_limit",
        default,
        deserialize_with = "de_i32_from_any"
    )]
    pub pin_limit: i32,
    #[serde(default)]
    pub up_to_date: bool,
}

/// Persistent photo upload result from `/api/product/upload/photo` for quick messages.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuickMessageUploadedPhoto {
    #[serde(
        rename = "photoId",
        alias = "photo_id",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub photo_id: i64,
    #[serde(
        rename = "normalUrl",
        alias = "normal_url",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub normal_url: String,
    #[serde(
        rename = "thumbUrl",
        alias = "thumb_url",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub thumb_url: String,
    #[serde(
        rename = "hdUrl",
        alias = "hd_url",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub hd_url: String,
}

/// Conversation privacy item returned by `/api/conv/blocksharing/getConvers`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BlockSharingConvItem {
    #[serde(
        rename = "destId",
        alias = "threadId",
        alias = "thread_id",
        alias = "convId",
        alias = "id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub thread_id: String,
    #[serde(
        rename = "isGroup",
        alias = "is_group",
        default,
        deserialize_with = "de_bool_from_any"
    )]
    pub is_group: bool,
    #[serde(
        rename = "isActor",
        alias = "enabledBySelf",
        alias = "enabled_by_self",
        default,
        deserialize_with = "de_bool_from_any"
    )]
    pub enabled_by_self: bool,
    #[serde(
        rename = "createdAt",
        alias = "created_at",
        alias = "serverEnabledAt",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub created_at: i64,
}

/// Avatar history photo entry from `/api/social/avatar-list`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AvatarHistoryItem {
    #[serde(
        rename = "photoId",
        alias = "photo_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub photo_id: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub thumbnail: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub url: String,
    #[serde(
        rename = "bkUrl",
        alias = "bk_url",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub bk_url: String,
}

/// Paginated avatar history list returned by `/api/social/avatar-list`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AvatarListResponse {
    #[serde(
        rename = "albumId",
        alias = "album_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub album_id: String,
    #[serde(
        rename = "hasMore",
        alias = "has_more",
        default,
        deserialize_with = "de_bool_from_any"
    )]
    pub has_more: bool,
    #[serde(
        rename = "nextPhotoId",
        alias = "next_photo_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub next_photo_id: String,
    #[serde(default, deserialize_with = "de_vec_lenient")]
    pub photos: Vec<AvatarHistoryItem>,
}

/// Companion device entry returned inside `/api/devices/linked`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct LinkedDeviceItem {
    #[serde(alias = "companionId", default, deserialize_with = "de_string_from_any")]
    pub id: String,
    #[serde(
        rename = "linkId",
        alias = "link_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub link_id: String,
    #[serde(
        rename = "encIdentity",
        alias = "publicIdentityKey",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub enc_identity: String,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub platform: i32,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub status: i32,
    #[serde(
        rename = "expireTs",
        alias = "expiration",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub expire_ts: i64,
    #[serde(
        rename = "encAccSign",
        alias = "accountSignature",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub enc_acc_sign: String,
    #[serde(
        rename = "encDeviceSign",
        alias = "deviceSignature",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub enc_device_sign: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Trusted/linked companion device registry returned by `/api/devices/linked`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct LinkedDevicesResponse {
    #[serde(
        rename = "masterId",
        alias = "master_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub master_id: String,
    #[serde(
        rename = "encIdentity",
        alias = "primaryPublicIdentityKey",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub enc_identity: String,
    #[serde(
        rename = "lastUpdateTs",
        alias = "timestamp",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub last_update_ts: i64,
    #[serde(
        rename = "encSignature",
        alias = "signature",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub enc_signature: String,
    #[serde(default, deserialize_with = "de_vec_lenient")]
    pub companions: Vec<LinkedDeviceItem>,
}

/// Auto-reply rule entry from `/api/autoreply/{list,create,update}`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct AutoReplyItem {
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub id: i64,
    #[serde(default, deserialize_with = "de_bool_from_any")]
    pub enable: bool,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub content: String,
    #[serde(
        rename = "startTime",
        alias = "start_time",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub start_time: i64,
    #[serde(
        rename = "endTime",
        alias = "end_time",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub end_time: i64,
    #[serde(default, deserialize_with = "de_string_vec_default")]
    pub recurrence: Vec<String>,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub scope: i32,
    #[serde(default, deserialize_with = "de_string_vec_default")]
    pub uids: Vec<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Product catalog container returned by `/api/prodcatalog/catalog/*`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CatalogItem {
    #[serde(alias = "id", default, deserialize_with = "de_string_from_any")]
    pub catalog_id: String,
    #[serde(alias = "name", default, deserialize_with = "de_string_from_any")]
    pub catalog_name: String,
    #[serde(alias = "photo", default, deserialize_with = "de_string_from_any")]
    pub catalog_photo: String,
    #[serde(alias = "version", default, deserialize_with = "de_i64_from_any")]
    pub version_catalog: i64,
    #[serde(
        rename = "isDefault",
        alias = "is_default",
        default,
        deserialize_with = "de_bool_from_any"
    )]
    pub is_default: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Paginated response returned by `/api/prodcatalog/catalog/list`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CatalogListResponse {
    #[serde(
        alias = "version",
        alias = "version_ls_catalog",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub version_list_catalog: i64,
    #[serde(
        alias = "hasMore",
        default,
        deserialize_with = "de_bool_from_any"
    )]
    pub has_more: bool,
    #[serde(default, deserialize_with = "de_vec_lenient")]
    pub items: Vec<CatalogItem>,
}

/// Product entry returned by `/api/prodcatalog/product/*`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ProductItem {
    #[serde(alias = "id", default, deserialize_with = "de_string_from_any")]
    pub product_id: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub catalog_id: String,
    #[serde(alias = "name", default, deserialize_with = "de_string_from_any")]
    pub product_name: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub price: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub description: String,
    #[serde(default, deserialize_with = "de_string_vec_default")]
    pub product_photos: Vec<String>,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub currency_unit: String,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub create_time: i64,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub owner_id: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Paginated response returned by `/api/prodcatalog/product/list`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ProductListResponse {
    #[serde(alias = "version", default, deserialize_with = "de_i64_from_any")]
    pub version_catalog: i64,
    #[serde(
        alias = "hasMore",
        default,
        deserialize_with = "de_bool_from_any"
    )]
    pub has_more: bool,
    #[serde(default, deserialize_with = "de_vec_lenient")]
    pub items: Vec<ProductItem>,
}

/// Input parameters for creating a catalog product (`/api/prodcatalog/product/create`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CreateProductInput {
    pub catalog_id: String,
    pub product_name: String,
    pub price: String,
    pub description: String,
    pub product_photos: Vec<String>,
    pub currency_unit: String,
    pub create_time: i64,
}

/// Input parameters for updating an existing catalog product (`/api/prodcatalog/product/update`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateProductInput {
    pub product_id: String,
    pub catalog_id: String,
    pub product_name: String,
    pub price: String,
    pub description: String,
    pub product_photos: Vec<String>,
    pub currency_unit: String,
    pub create_time: i64,
}

/// Community quota / eligibility info returned by `/api/group/quota/community` and `/api/group/quota/members-comm`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CommunityQuotaInfo {
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub quota: i32,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub remaining: i32,
    #[serde(
        alias = "currentCount",
        alias = "used_count",
        default,
        deserialize_with = "de_i32_from_any"
    )]
    pub used: i32,
    #[serde(
        rename = "maxMember",
        alias = "max_member",
        default,
        deserialize_with = "de_i32_from_any"
    )]
    pub max_member: i32,
    #[serde(
        alias = "isAllow",
        alias = "allow",
        alias = "eligible",
        default,
        deserialize_with = "de_bool_from_any"
    )]
    pub allowed: bool,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Supported language `(code, label)` pairs for Zalo AI Features translation.
pub const SUPPORTED_TRANSLATE_LANGS: &[(&str, &str)] = &[
    ("vi", "Tiếng Việt"),
    ("en", "English"),
    ("zh-hans", "中文 (简体)"),
    ("zh-hant", "中文 (繁體)"),
    ("ko", "한국어"),
];

/// Per-conversation AI translation settings (`/api/aifeatures/translate/v1/setting`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TranslateSetting {
    #[serde(
        alias = "threadId",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub thread_id: String,
    #[serde(
        alias = "type",
        default,
        deserialize_with = "de_i32_from_any"
    )]
    pub thread_type: i32,
    #[serde(
        alias = "auto",
        default,
        deserialize_with = "de_bool_from_any"
    )]
    pub auto_enabled: bool,
    #[serde(
        alias = "srcLang",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub src_lang: String,
    #[serde(
        alias = "desLang",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub des_lang: String,
}

/// Client binary update metadata returned by `/api/login/chkUpdate`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ClientUpdateInfo {
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub error_code: i64,
    #[serde(default, deserialize_with = "de_bool_from_any")]
    pub has_update: bool,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub update_type: i32,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub percentage: i32,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub update_url: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub checksum: String,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub update: i32,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub update_version: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub update_version_text: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub description: String,
    #[serde(default)]
    pub extra: serde_json::Value,
}

/// Sync media action item for `/api/sync_action/media`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyncMediaActionItem {
    #[serde(rename = "fromUid", alias = "from_uid")]
    pub from_uid: String,
    #[serde(rename = "destId", alias = "dest_id")]
    pub dest_id: String,
    #[serde(rename = "isGroup", alias = "is_group")]
    pub is_group: bool,
    pub cmi: i64,
}

/// Per-message delivery/read status item returned by `getStatusMsg`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct MessageDeliveryStatus {
    #[serde(
        alias = "msgId",
        alias = "gmi",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub id: String,
    #[serde(default)]
    pub seen: serde_json::Value,
    #[serde(alias = "delivered", default)]
    pub deliver: serde_json::Value,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl MessageDeliveryStatus {
    /// Extracts user IDs that have seen this message when `seen` is an array.
    pub fn seen_uids(&self) -> Vec<String> {
        extract_str_vec(&self.seen)
    }

    /// Extracts user IDs that received this message when `deliver` is an array.
    pub fn deliver_uids(&self) -> Vec<String> {
        extract_str_vec(&self.deliver)
    }

    /// Returns `true` if `seen` is non-empty or truthy.
    pub fn is_seen(&self) -> bool {
        value_is_truthy_or_nonempty(&self.seen)
    }

    /// Returns `true` if `deliver` is non-empty or truthy.
    pub fn is_delivered(&self) -> bool {
        value_is_truthy_or_nonempty(&self.deliver)
    }

    /// Parses a scalar `seen` message-ID watermark (`statusInfos` format), returning `0` otherwise.
    pub fn seen_msg_id(&self) -> i64 {
        scalar_to_positive_msg_id(&self.seen)
    }

    /// Parses a scalar `deliver` message-ID watermark (`statusInfos` format), returning `0` otherwise.
    pub fn deliver_msg_id(&self) -> i64 {
        scalar_to_positive_msg_id(&self.deliver)
    }
}

fn scalar_to_positive_msg_id(val: &serde_json::Value) -> i64 {
    match val {
        serde_json::Value::Number(n) => n.as_i64().filter(|&v| v > 0).unwrap_or(0),
        serde_json::Value::String(s) => {
            let trimmed = s.trim();
            if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
                trimmed.parse::<i64>().ok().filter(|&v| v > 0).unwrap_or(0)
            } else {
                0
            }
        }
        _ => 0,
    }
}

fn value_is_truthy_or_nonempty(val: &serde_json::Value) -> bool {
    match val {
        serde_json::Value::Null => false,
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::Number(n) => n.as_i64().unwrap_or(0) > 0,
        serde_json::Value::String(s) => !s.trim().is_empty() && s.trim() != "0",
        serde_json::Value::Array(arr) => !arr.is_empty(),
        serde_json::Value::Object(obj) => !obj.is_empty(),
    }
}

/// Page of important/starred messages returned by `/api/message/fetchImportant`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ImportantMessagesPage {
    pub more: bool,
    pub msgs: Vec<ZaloMessage>,
    pub group_msgs: Vec<ZaloMessage>,
    pub undos: Vec<UndoEvent>,
    pub deletes: Vec<DeleteMessageEvent>,
}

/// Message payload item for `/api/aifeatures/translate/v1/auto`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TranslateAutoMsgInput {
    #[serde(rename = "msgId", alias = "msg_id")]
    pub msg_id: String,
    #[serde(rename = "cliMsgId", alias = "cli_msg_id")]
    pub cli_msg_id: String,
    #[serde(rename = "uidFrom", alias = "uid_from")]
    pub uid_from: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
}

/// Message payload for `/api/aifeatures/translate/v1/suggest`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TranslateSuggestMsgInput {
    #[serde(rename = "msgId", alias = "msg_id")]
    pub msg_id: String,
    #[serde(rename = "cliMsgId", alias = "cli_msg_id")]
    pub cli_msg_id: String,
    #[serde(rename = "uidFrom", alias = "uid_from")]
    pub uid_from: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
}

/// Response from `/api/message/sticker/suggest/keywords`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct StickerSuggestKeywordsResponse {
    #[serde(default, deserialize_with = "de_string_vec_default")]
    pub keywords: Vec<String>,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub version: i64,
    #[serde(
        alias = "expiredTime",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub expired_time: i64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// GIPHY category metadata returned by `/api/message/giphy/cates`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct GiphyCategoryItem {
    #[serde(
        alias = "cateId",
        alias = "cate_id",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub id: i64,
    #[serde(
        alias = "cateName",
        alias = "cate_name",
        alias = "title",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub name: String,
    #[serde(
        alias = "thumbUrl",
        alias = "thumb_url",
        alias = "icon",
        alias = "iconUrl",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub thumb: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Session kickout details returned by `/api/session/kickout-info`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SessionKickoutInfo {
    #[serde(
        alias = "clientName",
        alias = "deviceName",
        alias = "client_name",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub client_name: String,
    #[serde(
        alias = "osName",
        alias = "os",
        alias = "platform",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub os: String,
    #[serde(
        alias = "browser",
        alias = "appName",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub browser: String,
    #[serde(
        alias = "ipAddress",
        alias = "ip_address",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub ip: String,
    #[serde(
        alias = "location",
        alias = "city",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub location: String,
    #[serde(
        alias = "kickoutTime",
        alias = "time",
        alias = "ts",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub ts: i64,
    #[serde(
        alias = "reason",
        alias = "msg",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub reason: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Result of `/api/flp/sn` fallback long-polling admission check (`0 = AllowFallback`, `721 = LimitFallback`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FallbackLpResponse {
    #[serde(default, deserialize_with = "de_bool_from_any")]
    pub allowed: bool,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub error_code: i64,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub error_message: String,
    #[serde(default)]
    pub data: serde_json::Value,
}

/// Returns `true` when `account_type` represents an Official Account (`account_type >= 1`).
pub fn is_oa_account_type(account_type: i32) -> bool {
    account_type >= 1
}

/// Returns `true` when `account_type` indicates a verified Official Account.
pub fn is_oa_verified_type(account_type: i32) -> bool {
    if account_type < 0 {
        return false;
    }
    let bin = format!("{account_type:b}");
    bin.len() >= 3 && bin.as_bytes()[2] == b'1'
}

/// Returns `true` when `account_type` indicates a Zalo Bot account.
pub fn is_zalo_bot_type(account_type: i32) -> bool {
    if account_type < 0 {
        return false;
    }
    let bin = format!("{account_type:b}");
    bin.len() >= 4 && bin.as_bytes()[0] == b'1'
}

/// Bank configuration entry returned by `/api/transfer/conf`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BankInfo {
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub bin: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub logo: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub name: String,
    #[serde(
        rename = "name_eng",
        alias = "nameEng",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub name_eng: String,
    #[serde(
        rename = "short_name",
        alias = "shortName",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub short_name: String,
    #[serde(
        rename = "search_key_word",
        alias = "searchKeyWord",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub search_key_word: String,
}

/// Saved bank card item returned by `/api/transfer/list` and `/api/transfer/create`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BankCardItem {
    #[serde(
        rename = "account_id",
        alias = "id",
        alias = "accountId",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub account_id: i64,
    #[serde(
        rename = "bank_logo",
        alias = "bankLogo",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub bank_logo: String,
    #[serde(
        rename = "bank_name",
        alias = "bankName",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub bank_name: String,
    #[serde(
        rename = "bank_number",
        alias = "bankNumber",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub bank_number: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub bin: String,
    #[serde(
        rename = "created_at",
        alias = "createdAt",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub created_at: i64,
    #[serde(
        rename = "holder_name",
        alias = "holderName",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub holder_name: String,
    #[serde(
        rename = "is_default",
        alias = "default",
        alias = "isDefault",
        default,
        deserialize_with = "de_bool_from_any"
    )]
    pub is_default: bool,
    #[serde(
        rename = "is_public",
        alias = "public",
        alias = "isPublic",
        default,
        deserialize_with = "de_bool_from_any"
    )]
    pub is_public: bool,
    #[serde(
        rename = "updated_at",
        alias = "updatedAt",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub updated_at: i64,
}

/// Paginated response returned by `/api/transfer/list`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BankCardListResponse {
    #[serde(default, alias = "bankCards", deserialize_with = "de_vec_lenient")]
    pub bankcards: Vec<BankCardItem>,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub total: i64,
    #[serde(
        rename = "has_more",
        alias = "hasMore",
        default,
        deserialize_with = "de_bool_from_any"
    )]
    pub has_more: bool,
}

/// Input parameters for creating a bank card (`/api/transfer/create`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CreateBankCardInput {
    pub bin: String,
    pub bank_number: String,
    pub holder_name: String,
    #[serde(default)]
    pub language: String,
}

/// Input parameters for updating an existing bank card (`/api/transfer/update`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateBankCardInput {
    pub account_id: i64,
    pub bin: String,
    pub bank_number: String,
    pub holder_name: String,
    #[serde(default)]
    pub language: String,
}

/// Input parameters for sending a bank transfer / QR card message (`/api/transfer/card`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SendBankCardInput {
    pub bin_bank: String,
    pub num_acc_bank: String,
    pub name_acc_bank: String,
    pub cli_msg_id: i64,
    pub ts_msg: i64,
    pub dest_uid: String,
    pub dest_type: i32,
}

/// Emoji status resource configuration entry (`/api/v1/emoji-status/resource-config`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct EmojiStatusConfigItem {
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub id: String,
    #[serde(
        rename = "caption_vi",
        alias = "captionVi",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub caption_vi: String,
    #[serde(
        rename = "caption_en",
        alias = "captionEn",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub caption_en: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub thumb: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub full: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub lottie: String,
}

/// Friend or self emoji status item from `/api/v1/emoji-status/friends` or WS `emoji_status`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct EmojiStatusItem {
    #[serde(
        rename = "emojiStatusId",
        alias = "emoji_status_id",
        alias = "id",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub emoji_status_id: i64,
    #[serde(
        rename = "ownerId",
        alias = "owner_id",
        alias = "uid",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub owner_id: String,
    #[serde(
        rename = "emojiId",
        alias = "emoji_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub emoji_id: String,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub caption: String,
    #[serde(
        rename = "createdTime",
        alias = "created_time",
        alias = "createdAt",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub created_time: i64,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub duration: i64,
    #[serde(rename = "extraData", alias = "extra_data", default)]
    pub extra_data: serde_json::Value,
}

/// Paginated response returned by `/api/v1/emoji-status/friends`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct EmojiStatusFriendsResponse {
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub version: i64,
    #[serde(
        rename = "maxEmojiStatusId",
        alias = "max_emoji_status_id",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub max_emoji_status_id: i64,
    #[serde(
        rename = "lastUid",
        alias = "last_uid",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub last_uid: String,
    #[serde(
        rename = "loadMore",
        alias = "load_more",
        alias = "hasMore",
        alias = "has_more",
        default,
        deserialize_with = "de_bool_from_any"
    )]
    pub load_more: bool,
    #[serde(
        rename = "emojiStatuses",
        alias = "emoji_statuses",
        alias = "statuses",
        default,
        deserialize_with = "de_vec_lenient"
    )]
    pub emoji_statuses: Vec<EmojiStatusItem>,
}

/// Message effect metadata returned by `/api/message/effects`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct MessageEffectInfo {
    #[serde(
        alias = "effectId",
        alias = "effect_id",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub id: i64,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub name: String,
    #[serde(
        rename = "type",
        alias = "effect_type",
        alias = "effectType",
        default,
        deserialize_with = "de_i32_from_any"
    )]
    pub effect_type: i32,
    #[serde(
        rename = "url",
        alias = "lottieUrl",
        alias = "lottie_url",
        alias = "uri",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub url: String,
    #[serde(
        rename = "thumb",
        alias = "thumbUrl",
        alias = "thumb_url",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub thumb: String,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub version: i64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Seasonal message effect resource returned by `/api/message/effect/get`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct SeasonalEffectInfo {
    #[serde(
        alias = "effectId",
        alias = "effect_id",
        default,
        deserialize_with = "de_i64_from_any"
    )]
    pub id: i64,
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub name: String,
    #[serde(
        rename = "url",
        alias = "lottieUrl",
        alias = "lottie_url",
        alias = "uri",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub url: String,
    #[serde(
        rename = "thumb",
        alias = "thumbUrl",
        alias = "thumb_url",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub thumb: String,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub size: i32,
    #[serde(default, deserialize_with = "de_i64_from_any")]
    pub version: i64,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Location payload used by `forward_location_message` (`msgType = 7`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ForwardLocationInfo {
    pub desc: String,
    pub lat: f64,
    pub lon: f64,
    pub place_id: String,
    pub title: String,
    pub thumb: String,
    pub href: String,
}

/// Per-group status entry returned by `/api/group/invite/multi` and `/api/group/kickout/multi`.
#[derive(Debug, Clone, Deserialize, Serialize, Default, PartialEq, Eq)]
pub struct MultiGroupActionStatus {
    #[serde(default, alias = "errorCode", deserialize_with = "de_i64_from_any")]
    pub error_code: i64,
    #[serde(default, alias = "errorMessage", deserialize_with = "de_string_from_any")]
    pub error_message: String,
}

/// Interactive file / attachment action synced over WebSocket (`cmd = 530` / `537`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InteractiveFileAction {
    #[serde(default, deserialize_with = "de_string_from_any")]
    pub id: String,
    #[serde(
        rename = "fromUid",
        alias = "from_uid",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub from_uid: String,
    #[serde(
        rename = "destType",
        alias = "dest_type",
        default,
        deserialize_with = "de_i32_from_any"
    )]
    pub dest_type: i32,
    #[serde(
        rename = "threadId",
        alias = "thread_id",
        alias = "toId",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub thread_id: String,
    #[serde(
        rename = "clientMsgId",
        alias = "cliMsgId",
        alias = "client_msg_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub client_msg_id: String,
    #[serde(
        rename = "globalMsgId",
        alias = "msgId",
        alias = "global_msg_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub global_msg_id: String,
    #[serde(default, deserialize_with = "de_i32_from_any")]
    pub platform: i32,
    #[serde(
        rename = "deviceId",
        alias = "device_id",
        default,
        deserialize_with = "de_string_from_any"
    )]
    pub device_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lenient_deserialization_login_and_server_info() {
        let login_json = r#"{
            "uid": 9876543210,
            "zpw_enk": "ABEiM0RVZneImaq7zN3u/w==",
            "send2me_id": 9876543210,
            "haspcclient": "1",
            "language": "vi",
            "zpw_ws": ["wss://ws1-msg.chat.zalo.me"],
            "zpw_service_map_v3": {
                "chat": ["https://wpa.chat.zalo.me"],
                "group": ["https://group-wpa.chat.zalo.me"],
                "sticker": ["https://sticker-wpa.chat.zalo.me"],
                "future_service": ["https://future.chat.zalo.me"]
            }
        }"#;
        let login: LoginInfo = serde_json::from_str(login_json).unwrap();
        assert_eq!(login.uid, "9876543210");
        assert_eq!(login.haspcclient, 1);
        assert_eq!(login.zpw_service_map_v3.chat, vec!["https://wpa.chat.zalo.me"]);
        assert!(login.zpw_service_map_v3.extra.contains_key("future_service"));

        let server_json = r#"{
            "setttings": {
                "features": {
                    "sharefile": {
                        "chunk_size_file": 5242880,
                        "max_file": "10",
                        "file_upload_show_icon_1GB": true,
                        "restricted_ext_file": ["exe", "bat"]
                    },
                    "socket": {
                        "ping_interval": 60000,
                        "close_and_retry_codes": [5008, 3003],
                        "rotate_error_codes": [5011],
                        "retries": {
                            "5008": { "max": 3, "times": [1000, 2000] },
                            "3003": { "max": 2, "times": 1500 }
                        }
                    }
                }
            },
            "extra_ver": { "phonebook": "42" }
        }"#;
        let srv: ServerInfo = serde_json::from_str(server_json).unwrap();
        assert_eq!(srv.settings.features.sharefile.chunk_size_file, 5_242_880);
        assert_eq!(srv.settings.features.sharefile.max_file, 10);
        assert!(srv.settings.features.sharefile.file_upload_show_icon_1_gb);
        assert_eq!(srv.extra_ver.phonebook, 42);
        assert_eq!(srv.settings.features.socket.retries["3003"].times, vec![1500]);
        assert_eq!(
            srv.settings.features.socket.retries["5008"].times,
            vec![1000, 2000]
        );
    }

    #[test]
    fn normalizes_user_group_undo_and_unknown_messages() {
        let user_raw: RawZaloMessage = serde_json::from_str(
            r#"{
                "actionId": 111,
                "msgId": 999888777666,
                "cliMsgId": "1700000001",
                "msgType": "webchat",
                "uidFrom": "0",
                "idTo": "222333",
                "dName": "Me",
                "ts": "1700000001234",
                "content": "Xin chào",
                "quote": {
                    "ownerId": 222333,
                    "cliMsgId": 123,
                    "globalMsgId": 456,
                    "cliMsgType": 1,
                    "ts": "1700000000000",
                    "msg": "Hi"
                }
            }"#,
        )
        .unwrap();
        let msg = ZaloMessage::from_raw("10001", user_raw, ThreadType::User);
        assert!(msg.is_self);
        assert_eq!(msg.uid_from, "10001");
        assert_eq!(msg.thread_id, "222333");
        assert_eq!(msg.ts, 1_700_000_001_234);
        assert_eq!(msg.content.as_text(), Some("Xin chào"));
        assert_eq!(msg.quote.as_ref().unwrap().owner_id, "222333");

        let unknown_raw: RawZaloMessage = serde_json::from_str(
            r#"{
                "msgId": "555",
                "cliMsgId": "554",
                "msgType": "chat.future.unknown",
                "uidFrom": "888",
                "idTo": "999000",
                "ts": 1700000009999,
                "content": { "customPayload": 42 }
            }"#,
        )
        .unwrap();
        let gmsg = ZaloMessage::from_raw("10001", unknown_raw, ThreadType::Group);
        assert!(!gmsg.is_self);
        assert_eq!(gmsg.thread_id, "999000");
        assert!(matches!(
            gmsg.content,
            MessageContent::Attachment(_) | MessageContent::Other(_)
        ));
    }

    #[test]
    fn reaction_kind_wire_mapping_and_event_parsing() {
        assert_eq!(ReactionKind::Heart.wire_spec(), ("/-heart", 5, 6));
        assert_eq!(ReactionKind::Like.wire_spec(), ("/-strong", 3, 6));
        assert_eq!(ReactionKind::Haha.wire_spec(), (":>", 0, 6));
        assert_eq!(ReactionKind::Wow.wire_spec(), (":o", 32, 6));
        assert_eq!(ReactionKind::Cry.wire_spec(), (":-((", 2, 6));
        assert_eq!(ReactionKind::Angry.wire_spec(), (":-h", 20, 6));
        assert_eq!(ReactionKind::from_icon(":-(("), ReactionKind::Cry);

        let raw_react = serde_json::json!({
            "actionId": "1",
            "msgId": "10",
            "cliMsgId": "11",
            "msgType": "chat.reaction",
            "uidFrom": "555",
            "idTo": "0",
            "content": "{\"rMsg\":[{\"gMsgID\":99,\"cMsgID\":88,\"msgType\":1}],\"rIcon\":\"/-heart\",\"rType\":5,\"source\":6}",
            "ts": "1700000000",
            "ttl": 0
        });
        let ev = ReactionEvent::from_raw_value("10001", raw_react, false)
            .unwrap()
            .unwrap();
        assert_eq!(ev.kind, ReactionKind::Heart);
        assert_eq!(ev.id_to, "10001");
        assert_eq!(ev.thread_id, "555");
        assert!(!ev.is_self);

        let null_react = serde_json::json!({
            "msgId": "10",
            "msgType": "chat.reaction",
            "uidFrom": "555",
            "idTo": "0",
            "content": null
        });
        assert!(
            ReactionEvent::from_raw_value("10001", null_react, false)
                .unwrap()
                .is_none()
        );
        let empty_react = serde_json::json!({
            "msgId": "11",
            "msgType": "chat.reaction",
            "uidFrom": "555",
            "idTo": "0",
            "content": ""
        });
        assert!(
            ReactionEvent::from_raw_value("10001", empty_react, false)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn group_info_handles_null_arrays_and_mixed_types() {
        let json = r#"{
            "groupId": 123456789,
            "name": "Rust Team",
            "type": "1",
            "creatorId": 10001,
            "memberIds": [10001, "10002"],
            "adminIds": null,
            "currentMems": [{"id": 10001, "dName": "Alice"}],
            "totalMember": "2",
            "maxMember": 1000,
            "createdTime": "1700000000",
            "e2ee": 0
        }"#;
        let grp: GroupInfo = serde_json::from_str(json).unwrap();
        assert_eq!(grp.group_id, "123456789");
        assert_eq!(grp.creator_id, "10001");
        assert_eq!(grp.member_ids, vec!["10001", "10002"]);
        assert!(grp.admin_ids.is_empty());
        assert_eq!(grp.current_mems[0].d_name, "Alice");
    }

    #[test]
    fn normalizes_send_to_self_and_deserializes_new_models() {
        let self_raw: RawZaloMessage = serde_json::from_str(
            r#"{
                "msgId": "7001",
                "cliMsgId": "7002",
                "msgType": "webchat",
                "uidFrom": "0",
                "idTo": "0",
                "ts": 1700000012345,
                "content": "My note"
            }"#,
        )
        .unwrap();
        let self_msg = ZaloMessage::from_raw("10001", self_raw, ThreadType::User);
        assert!(self_msg.is_self);
        assert_eq!(self_msg.uid_from, "10001");
        assert_eq!(self_msg.id_to, "10001");
        assert_eq!(self_msg.thread_id, "10001");

        let explicit_self_raw: RawZaloMessage = serde_json::from_str(
            r#"{
                "msgId": "7003",
                "cliMsgId": "7004",
                "msgType": "webchat",
                "uidFrom": "10001",
                "idTo": "222333",
                "ts": 1700000012346,
                "content": "Outgoing msg"
            }"#,
        )
        .unwrap();
        let explicit_self = ZaloMessage::from_raw("10001", explicit_self_raw, ThreadType::User);
        assert!(explicit_self.is_self);
        assert_eq!(explicit_self.thread_id, "222333");

        let cate: StickerCategory = serde_json::from_str(
            r#"{"cate_id": "105", "name": "Cute", "iconUrl": "https://cdn/icon.png", "status": "1", "type": 2}"#,
        )
        .unwrap();
        assert_eq!(cate.id, 105);
        assert_eq!(cate.name, "Cute");
        assert_eq!(cate.icon_url, "https://cdn/icon.png");
        assert_eq!(cate.status, 1);
        assert_eq!(cate.cate_type, 2);

        let rec: RecommendedFriendItem = serde_json::from_str(
            r#"{"userId": 999, "displayName": "Bob", "zaloName": "bobz", "avatar": "a.jpg", "recommType": "2", "recommSrc": 4, "message": "Hi", "time": "1700000000"}"#,
        )
        .unwrap();
        assert_eq!(rec.user_id, "999");
        assert_eq!(rec.recomm_type, 2);
        assert_eq!(rec.recomm_src, 4);
        assert_eq!(rec.time, 1_700_000_000);
    }

    #[test]
    fn lenient_quote_and_mentions_on_raw_message() {
        let with_empty_strings: RawZaloMessage = serde_json::from_str(
            r#"{
                "msgId": "1",
                "cliMsgId": "2",
                "msgType": "webchat",
                "uidFrom": "20002",
                "idTo": "0",
                "ts": 1700000000,
                "content": "hi",
                "quote": "",
                "mentions": ""
            }"#,
        )
        .unwrap();
        assert!(with_empty_strings.quote.is_none());
        assert!(with_empty_strings.mentions.is_empty());

        let with_stringified: RawZaloMessage = serde_json::from_str(
            r#"{
                "msgId": "3",
                "cliMsgId": "4",
                "msgType": "webchat",
                "uidFrom": "20002",
                "idTo": "90009",
                "ts": 1700000001,
                "content": "@Bob hello",
                "quote": "{\"ownerId\":20002,\"cliMsgId\":99,\"globalMsgId\":100,\"cliMsgType\":1,\"ts\":1700000000,\"msg\":\"orig\",\"attach\":\"\"}",
                "mentions": "[{\"uid\":20003,\"pos\":0,\"len\":4,\"type\":0}]"
            }"#,
        )
        .unwrap();
        let quote = with_stringified.quote.expect("stringified quote should parse");
        assert_eq!(quote.owner_id, "20002");
        assert_eq!(quote.global_msg_id, "100");
        assert_eq!(with_stringified.mentions.len(), 1);
        assert_eq!(with_stringified.mentions[0].uid, "20003");
        assert_eq!(with_stringified.mentions[0].len, 4);
    }

    #[test]
    fn group_info_all_member_ids_combines_and_deduplicates() {
        let grp: GroupInfo = serde_json::from_str(
            r#"{
                "groupId": "90001",
                "memberIds": ["100", "200", ""],
                "currentMems": [{"id": "200", "dName": "B"}, {"id": "300", "dName": "C"}],
                "memVerList": ["300_5", "400_12", "_9", "100_2"]
            }"#,
        )
        .unwrap();
        assert_eq!(grp.all_member_ids(), vec!["100", "200", "300", "400"]);
    }

    #[test]
    fn undo_and_reaction_self_uid_resolves_thread_id_properly() {
        let raw_undo: RawZaloMessage = serde_json::from_str(
            r#"{
                "msgId": "800",
                "cliMsgId": "801",
                "msgType": "chat.undo",
                "uidFrom": "10001",
                "idTo": "20002",
                "ts": 1700000050,
                "content": { "globalMsgId": 799, "cliMsgId": 798, "deleteMsg": 1, "srcId": 10001, "destId": 20002 }
            }"#,
        )
        .unwrap();
        let undo = UndoEvent::from_raw("10001", raw_undo, false).unwrap();
        assert!(undo.is_self);
        assert_eq!(undo.thread_id, "20002");

        let raw_react = serde_json::json!({
            "msgId": "900",
            "cliMsgId": "901",
            "msgType": "chat.reaction",
            "uidFrom": "10001",
            "idTo": "20002",
            "content": "{\"rMsg\":[{\"gMsgID\":10,\"cMsgID\":10,\"msgType\":1}],\"rIcon\":\"/-heart\",\"rType\":5,\"source\":6}",
            "ts": 1700000060,
            "ttl": 0
        });
        let react = ReactionEvent::from_raw_value("10001", raw_react, false)
            .unwrap()
            .unwrap();
        assert!(react.is_self);
        assert_eq!(react.thread_id, "20002");
    }

    #[test]
    fn user_info_find_profile_and_new_protocol_models() {
        let uir: UserInfoResponse = serde_json::from_str(
            r#"{
                "changed_profiles": {
                    "555_0": { "userId": "555", "displayName": "Peer" }
                }
            }"#,
        )
        .unwrap();
        assert_eq!(uir.find_profile("555").unwrap().display_name, "Peer");
        assert!(uir.find_profile("999").is_none());

        let qcmd: WsQueueCmd = serde_json::from_str(r#"{"cmd": "510", "subCmd": 1}"#).unwrap();
        assert_eq!(qcmd, WsQueueCmd { cmd: 510, sub_cmd: 1 });

        let labels_map: ConversationLabelsResponse = serde_json::from_str(
            r##"{
                "version": "7",
                "lastUpdateTime": 1700000999,
                "labelData": "{\"2\":{\"text\":\"Work\",\"color\":\"#ff0\",\"offset\":2,\"conversations\":[\"111\"]},\"1\":{\"textKey\":\"STR_LBL\",\"color\":\"#0f0\",\"offset\":1,\"conversations\":[\"g222\"]}}"
            }"##,
        )
        .unwrap();
        assert_eq!(labels_map.version, 7);
        assert_eq!(labels_map.label_data.len(), 2);
        assert_eq!(labels_map.label_data[0].id, "1");
        assert_eq!(labels_map.label_data[1].id, "2");
        assert_eq!(labels_map.label_data[1].conversations, vec!["111"]);

        let poll: PollDetail = serde_json::from_str(
            r#"{
                "poll_id": "42",
                "group_id": "90001",
                "question": "Lunch?",
                "options": [
                    { "option_id": 1, "content": "Pho", "votes": "2", "voted": true, "voters": [10001, "10002"] }
                ],
                "allow_multi_choices": 1,
                "allow_add_new_option": 0,
                "is_anonymous": false,
                "is_hide_vote_preview": 1,
                "is_closed": 0
            }"#,
        )
        .unwrap();
        assert_eq!(poll.poll_id, 42);
        assert!(poll.allow_multi_choices);
        assert!(poll.is_hide_vote_preview);
        assert_eq!(poll.options[0].voters, vec!["10001", "10002"]);

        let link: GroupLinkDetail = serde_json::from_str(
            r#"{"link": "https://zalo.me/g/abc", "enabled": 1, "expiration_date": "1800000000000"}"#,
        )
        .unwrap();
        assert!(link.enabled);
        assert_eq!(link.link, "https://zalo.me/g/abc");
        assert_eq!(link.expiration_date, 1_800_000_000_000);
    }

    #[test]
    fn delete_vs_undo_distinction_and_stringified_undo() {
        let delete_raw: RawZaloMessage = serde_json::from_str(
            r#"{
                "msgId": "900",
                "cliMsgId": "901",
                "msgType": "chat.delete",
                "uidFrom": "20002",
                "idTo": "0",
                "ts": 1700000500,
                "content": [
                    {
                        "clientDelMsgId": 501,
                        "globalDelMsgId": "502",
                        "type": 2,
                        "uidFrom": "20002",
                        "uidTo": 10001
                    }
                ]
            }"#,
        )
        .unwrap();
        assert!(is_delete_message(&delete_raw));
        assert!(!is_undo_message(&delete_raw));
        let del_ev = DeleteMessageEvent::from_raw("10001", &delete_raw, ThreadType::User).unwrap();
        assert_eq!(del_ev.thread_id, "20002");
        assert_eq!(del_ev.targets.len(), 1);
        assert_eq!(del_ev.targets[0].client_del_msg_id, "501");
        assert_eq!(del_ev.targets[0].global_del_msg_id, "502");

        let delete_with_undo_marker: RawZaloMessage = serde_json::from_str(
            r#"{
                "msgId": "905",
                "cliMsgId": "906",
                "msgType": "chat.delete.everyone",
                "uidFrom": "0",
                "idTo": "999",
                "ts": 1700000505,
                "content": "{\"deleteMsg\":1,\"clientDelMsgId\":\"601\",\"globalDelMsgId\":\"602\"}"
            }"#,
        )
        .unwrap();
        assert!(is_delete_message(&delete_with_undo_marker));
        assert!(!is_undo_message(&delete_with_undo_marker));
        let del_ev2 =
            DeleteMessageEvent::from_raw("10001", &delete_with_undo_marker, ThreadType::Group)
                .unwrap();
        assert!(del_ev2.is_self);
        assert_eq!(del_ev2.thread_id, "999");
        assert_eq!(del_ev2.targets[0].global_del_msg_id, "602");

        let str_undo_raw: RawZaloMessage = serde_json::from_str(
            r#"{
                "msgId": "910",
                "cliMsgId": "911",
                "msgType": "chat.undo",
                "uidFrom": "20002",
                "idTo": "0",
                "ts": 1700000510,
                "content": "{\"globalMsgId\":700,\"cliMsgId\":701,\"deleteMsg\":1,\"srcId\":20002,\"destId\":10001}"
            }"#,
        )
        .unwrap();
        assert!(!is_delete_message(&str_undo_raw));
        assert!(is_undo_message(&str_undo_raw));
        let undo_ev = UndoEvent::from_raw("10001", str_undo_raw, false).unwrap();
        assert_eq!(undo_ev.content.global_msg_id, "700");
        assert_eq!(undo_ev.content.cli_msg_id, "701");
    }

    #[test]
    fn group_event_is_self_uses_source_only_and_new_types() {
        let kicked_me = GroupEvent::from_raw(
            "10001",
            "remove_member",
            serde_json::json!({
                "grid": "90001",
                "sourceId": "20002",
                "updateMembers": [{"id": "10001", "dName": "Me"}]
            }),
        );
        assert_eq!(kicked_me.thread_id, "90001");
        assert!(!kicked_me.is_self);

        let disperse = GroupEvent::from_raw(
            "10001",
            "destroy",
            serde_json::json!({ "groupId": 90002, "sourceId": "10001" }),
        );
        assert_eq!(disperse.event_type, GroupEventType::Disperse);
        assert_eq!(disperse.thread_id, "90002");
        assert!(disperse.is_self);

        assert_eq!(get_group_event_type("change_owner"), GroupEventType::ChangeOwner);
        assert_eq!(get_group_event_type("disable_link"), GroupEventType::DisableLink);
        assert_eq!(get_group_event_type("unblock_member"), GroupEventType::UnblockMember);
    }

    #[test]
    fn sticker_extraction_and_lenient_structs() {
        let raw_st: RawZaloMessage = serde_json::from_str(
            r#"{
                "msgId": "1",
                "cliMsgId": "2",
                "msgType": "chat.sticker",
                "uidFrom": "20002",
                "idTo": "0",
                "ts": 1700000000,
                "content": {
                    "id": 23456,
                    "catId": 789,
                    "type": 3,
                    "stickerUrl": "https://cdn/st.webp",
                    "params": "{\"stickerId\":23456,\"cateId\":789}"
                }
            }"#,
        )
        .unwrap();
        let st = raw_st.sticker_info().unwrap();
        assert_eq!(st.sticker_id, 23456);
        assert_eq!(st.cat_id, 789);
        assert_eq!(st.sticker_type, 3);
        let msg = ZaloMessage::from_raw("10001", raw_st, ThreadType::User);
        assert_eq!(msg.sticker_info().unwrap().sticker_id, 23456);

        let null_grp: GroupInfo = serde_json::from_str(
            r#"{"groupId": "1", "setting": null, "currentMems": [{"id": "1"}, {"id": null, "accountStatus": "bad"}]}"#,
        )
        .unwrap();
        assert_eq!(null_grp.setting, GroupSetting::default());
        assert_eq!(null_grp.current_mems.len(), 1);
    }

    #[test]
    fn wire_models_deserialization_fixes() {
        let raw_styled: RawZaloMessage = serde_json::from_str(
            r#"{
                "msgId": "101",
                "cliMsgId": "102",
                "msgType": "webchat",
                "uidFrom": "20002",
                "idTo": "0",
                "ts": 1700000100,
                "content": "Bold text",
                "textProperties": "{\"styles\":[{\"start\":0,\"len\":4,\"st\":\"b\"}],\"ver\":0}",
                "paramsExt": {"countUnread": 1}
            }"#,
        )
        .unwrap();
        let msg = ZaloMessage::from_raw("10001", raw_styled, ThreadType::User);
        assert!(msg.text_properties.is_some());
        assert_eq!(msg.params_ext.as_ref().unwrap()["countUnread"], 1);

        let todo_obj_assignees: TodoItem = serde_json::from_value(serde_json::json!({
            "id": "todo-1",
            "content": "Review wire format",
            "assignees": [
                { "userId": "10001", "dName": "Alice" },
                { "id": 10002 },
                { "uid": "10003" },
                "10004"
            ],
            "watchers": "[{\"uid\":\"10005\"}, 10006]",
            "creator": { "userId": 10001, "dName": "Alice" }
        }))
        .unwrap();
        assert_eq!(
            todo_obj_assignees.assignees,
            vec!["10001", "10002", "10003", "10004"]
        );
        assert_eq!(todo_obj_assignees.watchers, vec!["10005", "10006"]);
        assert_eq!(todo_obj_assignees.creator, "10001");

        let settings: AccountSettings = serde_json::from_value(serde_json::json!({
            "show_online_status": true,
            "view_birthday": 2,
            "display_seen_status": false,
            "receive_message": "3",
            "accept_stranger_call": "true",
            "add_friend_via_phone": "0",
            "add_friend_via_qr": 1,
            "add_friend_via_group": "false",
            "add_friend_via_contact": 4,
            "display_on_recommend_friend": "1",
            "archived_chat_status": 1,
            "quick_message_status": null
        }))
        .unwrap();
        assert_eq!(settings.show_online_status, 1);
        assert_eq!(settings.view_birthday, 2);
        assert_eq!(settings.display_seen_status, 0);
        assert_eq!(settings.receive_message, 3);
        assert_eq!(settings.accept_stranger_call, 1);
        assert_eq!(settings.add_friend_via_phone, 0);
        assert_eq!(settings.add_friend_via_qr, 1);
        assert_eq!(settings.add_friend_via_group, 0);
        assert_eq!(settings.add_friend_via_contact, 4);
        assert_eq!(settings.display_on_recommend_friend, 1);
        assert_eq!(settings.archived_chat_status, 1);
        assert_eq!(settings.quick_message_status, 0);
    }

    #[test]
    fn friend_event_object_uid_and_control_sync_parsing() {
        let ev_uid = FriendEvent::from_raw(
            "10001",
            "add",
            serde_json::json!({ "uid": "20002", "source": 1 }),
        );
        assert_eq!(ev_uid.event_type, FriendEventType::Add);
        assert_eq!(ev_uid.thread_id, "20002");
        assert!(!ev_uid.is_self);

        let ev_user_id = FriendEvent::from_raw(
            "10001",
            "block",
            serde_json::json!({ "userId": 30003 }),
        );
        assert_eq!(ev_user_id.event_type, FriendEventType::Block);
        assert_eq!(ev_user_id.thread_id, "30003");
        assert!(ev_user_id.is_self);

        let ev_from_to = FriendEvent::from_raw(
            "10001",
            "unblock",
            serde_json::json!({ "fromUid": "10001", "toUid": "40004" }),
        );
        assert_eq!(ev_from_to.thread_id, "40004");

        let ev_fid = FriendEvent::from_raw(
            "10001",
            "remove",
            serde_json::json!({ "fid": "50005" }),
        );
        assert_eq!(ev_fid.thread_id, "50005");
        assert!(!ev_fid.is_self);

        let ev_empty_obj = FriendEvent::from_raw("10001", "block_call", serde_json::json!({}));
        assert_eq!(ev_empty_obj.thread_id, "");

        let ev_req = FriendEvent::from_raw(
            "10001",
            "req",
            serde_json::json!({ "fromUid": "60006", "toUid": "10001" }),
        );
        assert_eq!(ev_req.event_type, FriendEventType::Request);
        assert_eq!(ev_req.thread_id, "10001");
        assert!(!ev_req.is_self);

        assert_eq!(
            ControlSyncEvent::from_raw(
                "poll",
                &serde_json::json!({ "data": { "grid": "90001", "pollId": 77 } }),
            ),
            Some(ControlSyncEvent::PollUpdated {
                group_id: "90001".into(),
                poll_id: "77".into(),
            })
        );
        assert_eq!(
            ControlSyncEvent::from_raw(
                "poll",
                &serde_json::json!({ "data": "{\"groupId\":90002,\"id\":\"88\"}" }),
            ),
            Some(ControlSyncEvent::PollUpdated {
                group_id: "90002".into(),
                poll_id: "88".into(),
            })
        );
        assert_eq!(
            ControlSyncEvent::from_raw("mute", &serde_json::json!({})),
            Some(ControlSyncEvent::MuteUpdated)
        );
        assert_eq!(
            ControlSyncEvent::from_raw("pinned_convers", &serde_json::json!({})),
            Some(ControlSyncEvent::PinnedConversUpdated)
        );
        assert_eq!(
            ControlSyncEvent::from_raw("label_convers", &serde_json::json!({})),
            Some(ControlSyncEvent::LabelsUpdated)
        );
        assert_eq!(
            ControlSyncEvent::from_raw("archived_chat", &serde_json::json!({})),
            Some(ControlSyncEvent::ArchivedConversUpdated)
        );
        assert_eq!(
            ControlSyncEvent::from_raw("hidden_chat", &serde_json::json!({})),
            Some(ControlSyncEvent::HiddenChatUpdated)
        );
        assert_eq!(
            ControlSyncEvent::from_raw("conv_settings", &serde_json::json!({})),
            Some(ControlSyncEvent::AutoDeleteUpdated)
        );
        assert_eq!(
            ControlSyncEvent::from_raw("alias", &serde_json::json!({})),
            Some(ControlSyncEvent::AliasUpdated)
        );
        assert_eq!(
            ControlSyncEvent::from_raw("profile", &serde_json::json!({})),
            Some(ControlSyncEvent::SelfProfileUpdated)
        );
        assert_eq!(
            ControlSyncEvent::from_raw("quick_message", &serde_json::json!({})),
            Some(ControlSyncEvent::QuickMessagesUpdated)
        );
        assert_eq!(
            ControlSyncEvent::from_raw("personal_board", &serde_json::json!({})),
            Some(ControlSyncEvent::PersonalBoardUpdated)
        );
        assert_eq!(
            ControlSyncEvent::from_raw("my_settings", &serde_json::json!({})),
            Some(ControlSyncEvent::AccountSettingsUpdated)
        );
        assert_eq!(
            ControlSyncEvent::from_raw("mark_unread", &serde_json::json!({})),
            Some(ControlSyncEvent::MarkUnreadUpdated)
        );
        assert_eq!(
            ControlSyncEvent::from_raw(
                "oneone",
                &serde_json::json!({ "data": { "uid": 20002 } })
            ),
            Some(ControlSyncEvent::OneOneReminderUpdated {
                uid: "20002".into()
            })
        );
        assert_eq!(
            ControlSyncEvent::from_raw("media_send2me", &serde_json::json!({})),
            Some(ControlSyncEvent::CloudMediaUpdated)
        );
        assert_eq!(
            ControlSyncEvent::from_raw(
                "sticker",
                &serde_json::json!({
                    "act": "sync",
                    "data": { "version": 7, "sticker_cates": [101, "102"] }
                })
            ),
            Some(ControlSyncEvent::StickerPacksSynced {
                version: 7,
                sticker_cates: vec![101, 102],
            })
        );
        assert_eq!(
            ControlSyncEvent::from_raw("sticker", &serde_json::json!({ "act": "other" })),
            None
        );
        assert_eq!(
            ControlSyncEvent::from_raw(
                "voip",
                &serde_json::json!({
                    "act": "request",
                    "data": { "uidN": "30003", "isVideo": 1 }
                })
            ),
            Some(ControlSyncEvent::VoipEvent {
                uid: "30003".into(),
                group_id: None,
                action: "request".into(),
                is_video: true,
            })
        );
        assert_eq!(
            ControlSyncEvent::from_raw("unknown_sync", &serde_json::json!({})),
            None
        );
        assert_eq!(
            ControlSyncEvent::from_raw(
                "voice2text",
                &serde_json::json!({
                    "act": "convert_finish",
                    "data": {
                        "req_id": "v2t-99",
                        "text": "Xin chào mọi người",
                        "url": "https://cdn.zalo.me/v.aac",
                        "err": 0,
                        "has_more": false
                    }
                })
            ),
            Some(ControlSyncEvent::VoiceToTextFinished(VoiceToTextResult {
                req_id: "v2t-99".into(),
                text: "Xin chào mọi người".into(),
                url: "https://cdn.zalo.me/v.aac".into(),
                err: 0,
                has_more: false,
            }))
        );
        assert_eq!(
            ControlSyncEvent::from_raw(
                "voice2text",
                &serde_json::json!({
                    "act": "convert_progress",
                    "data": { "req_id": "v2t-99", "text": "" }
                })
            ),
            None
        );
        assert!(matches!(
            ControlSyncEvent::parse_voip_call_event(&serde_json::json!({
                "act": "request",
                "data": {
                    "uidN": "30003",
                    "callId": "call-77",
                    "callerId": "30003",
                    "calleeId": "10001",
                    "codec": "opus",
                    "rtpAddress": "10.0.0.1:5000",
                    "isVideo": 1
                }
            })),
            Some(ControlSyncEvent::VoipCall(d))
                if d.uid == "30003"
                && d.call_id.as_deref() == Some("call-77")
                && d.codec.as_deref() == Some("opus")
                && d.rtp_address.as_deref() == Some("10.0.0.1:5000")
                && d.is_video
        ));

        let packs: PersonalizedStickerPacks = serde_json::from_value(serde_json::json!({
            "version": "12",
            "sticker_cates": [10, "20", null]
        }))
        .unwrap();
        assert_eq!(packs.version, 12);
        assert_eq!(packs.sticker_cates, vec![10, 20]);

        let verify: TodoVerifyResponse = serde_json::from_value(serde_json::json!({
            "scrollId": "next-2",
            "timestamp": "1730000000000",
            "updated": [{ "id": "t-1", "content": "Review" }],
            "deleted": ["t-2", { "id": "t-3" }, null]
        }))
        .unwrap();
        assert_eq!(verify.scroll_id, "next-2");
        assert_eq!(verify.timestamp, 1730000000000);
        assert_eq!(verify.updated.len(), 1);
        assert_eq!(verify.updated[0].id, "t-1");
        assert_eq!(verify.deleted.len(), 2);

        let default_info = ServerInfo::default();
        assert!(default_info.is_todo_feature_enabled());

        let mut disabled_info = ServerInfo::default();
        disabled_info.settings.features.extra.insert(
            "task_setting".into(),
            serde_json::json!({ "enable_feature": 0 }),
        );
        assert!(!disabled_info.is_todo_feature_enabled());

        let mut enabled_info = ServerInfo::default();
        enabled_info.settings.features.extra.insert(
            "task_setting".into(),
            serde_json::json!({ "enable_feature": 1 }),
        );
        assert!(enabled_info.is_todo_feature_enabled());
    }

    #[test]
    fn parses_voip_call_detail_and_voice_to_text_finish() {
        let voip = parse_voip_call_detail(&serde_json::json!({
            "act": "request",
            "data": {
                "uidN": "30003",
                "callerId": "30003",
                "calleeId": "10001",
                "callId": "call-999",
                "codec": "opus",
                "session": "sess-1",
                "rtpAddress": "1.2.3.4:5000",
                "rtcpAddress": "1.2.3.4:5001",
                "callType": 2,
                "ts": "1730000001234"
            }
        }))
        .unwrap();
        assert_eq!(voip.uid, "30003");
        assert_eq!(voip.action, "request");
        assert!(voip.is_video);
        assert_eq!(voip.call_id.as_deref(), Some("call-999"));
        assert_eq!(voip.caller_id.as_deref(), Some("30003"));
        assert_eq!(voip.callee_id.as_deref(), Some("10001"));
        assert_eq!(voip.codec.as_deref(), Some("opus"));
        assert_eq!(voip.session_id.as_deref(), Some("sess-1"));
        assert_eq!(voip.rtp_address.as_deref(), Some("1.2.3.4:5000"));
        assert_eq!(voip.rtcp_address.as_deref(), Some("1.2.3.4:5001"));
        assert_eq!(voip.call_type, Some(2));
        assert_eq!(voip.ts, Some(1730000001234));

        assert_eq!(parse_voip_call_detail(&serde_json::json!({})), None);

        let official_params = serde_json::json!({
            "id": 99887766,
            "sessId": "zrtc-sess-1",
            "rtpIP": "103.10.20.30:15000",
            "rtcpIP": "103.10.20.30:15001",
            "servers": [{ "rtp": "103.10.20.30:15000", "rtcp": "103.10.20.30:15001" }],
            "zrtc_config": { "srtpRTCP": 1 },
            "extendData": serde_json::json!({
                "callType": 1,
                "video": { "codec": ["h264"] }
            }).to_string()
        })
        .to_string();
        let official_video = parse_voip_call_detail(&serde_json::json!({
            "act_type": "voip",
            "act": "request",
            "id": "ctrl-top-id",
            "data": serde_json::json!({
                "uid": "20002",
                "uidFrom": "20002",
                "uidTo": "10001",
                "uidN": "72057594037927937",
                "callId": 0,
                "params": official_params
            }).to_string()
        }))
        .unwrap();
        assert_eq!(official_video.uid, "72057594037927937");
        assert_eq!(
            official_video.caller_id.as_deref(),
            Some("72057594037927937")
        );
        assert_eq!(official_video.callee_id.as_deref(), Some("10001"));
        assert_eq!(official_video.call_id.as_deref(), Some("99887766"));
        assert_eq!(official_video.session_id.as_deref(), Some("zrtc-sess-1"));
        assert_eq!(
            official_video.rtp_address.as_deref(),
            Some("103.10.20.30:15000")
        );
        assert_eq!(
            official_video.rtcp_address.as_deref(),
            Some("103.10.20.30:15001")
        );
        assert!(official_video.is_video);

        let official_audio_params = serde_json::json!({
            "id": 99887767,
            "sessId": "zrtc-sess-2",
            "rtpIP": "103.10.20.30:15002",
            "rtcpIP": "103.10.20.30:15003",
            "servers": [{ "rtp": "103.10.20.30:15002", "rtcp": "103.10.20.30:15003" }],
            "zrtc_config": { "srtpRTCP": 1 },
            "extendData": {
                "callType": 0,
                "video": { "codec": ["h264"] }
            }
        })
        .to_string();
        let official_audio = parse_voip_call_detail(&serde_json::json!({
            "act_type": "voip",
            "act": "request",
            "data": serde_json::json!({
                "uidFrom": "20002",
                "uidTo": "10001",
                "uidN": "72057594037927937",
                "params": official_audio_params
            }).to_string()
        }))
        .unwrap();
        assert_eq!(official_audio.uid, "72057594037927937");
        assert_eq!(official_audio.call_id.as_deref(), Some("99887767"));
        assert_eq!(official_audio.session_id.as_deref(), Some("zrtc-sess-2"));
        assert!(!official_audio.is_video);

        let no_params_ctrl = parse_voip_call_detail(&serde_json::json!({
            "act": "request",
            "id": "ctrl-only-id",
            "data": { "uidN": "30003" }
        }))
        .unwrap();
        assert_eq!(no_params_ctrl.call_id, None);

        let v2t = parse_voice_to_text_finish(&serde_json::json!({
            "act": "convert_finish",
            "data": {
                "req_id": "v2t-req-1",
                "err": 0,
                "text": "Xin chao",
                "url": "https://cdn.zalo.me/audio.aac",
                "has_more": 1
            }
        }))
        .unwrap();
        assert_eq!(v2t.req_id, "v2t-req-1");
        assert_eq!(v2t.err, 0);
        assert_eq!(v2t.text, "Xin chao");
        assert_eq!(v2t.url, "https://cdn.zalo.me/audio.aac");
        assert!(v2t.has_more);

        assert_eq!(
            parse_voice_to_text_finish(&serde_json::json!({
                "act": "other_act",
                "data": { "req_id": "x", "err": 0 }
            })),
            None
        );
        assert_eq!(
            parse_voice_to_text_finish(&serde_json::json!({
                "act": "convert_finish",
                "data": { "req_id": "", "err": 0 }
            })),
            None
        );
    }

    #[test]
    fn parses_new_wave1_models_leniently() {
        let map: ZpwServiceMap = serde_json::from_value(serde_json::json!({
            "ai_features": ["https://ai.chat.zalo.me"]
        }))
        .unwrap();
        assert_eq!(map.ai_features, vec!["https://ai.chat.zalo.me"]);

        let recent: RecentSearchListResponse = serde_json::from_value(serde_json::json!({
            "list_recent": [{ "id": 20002, "type": "0", "last_update_time": "1730000001" }],
            "list_keyword": [{ "key": "rust", "last_update_time": 1730000002 }],
            "version": "12"
        }))
        .unwrap();
        assert_eq!(recent.version, 12);
        assert_eq!(recent.list_recent[0].id, "20002");
        assert_eq!(recent.list_keyword[0].key, "rust");

        let bs: BlockSharingConvItem = serde_json::from_value(serde_json::json!({
            "destId": 20002,
            "isGroup": 0,
            "isActor": 1,
            "createdAt": "1730000005"
        }))
        .unwrap();
        assert_eq!(bs.thread_id, "20002");
        assert!(!bs.is_group);
        assert!(bs.enabled_by_self);

        let avatars: AvatarListResponse = serde_json::from_value(serde_json::json!({
            "albumId": 0,
            "hasMore": 1,
            "nextPhotoId": "p-2",
            "photos": [{ "photoId": 11, "thumbnail": "t", "url": "u", "bkUrl": "b" }]
        }))
        .unwrap();
        assert!(avatars.has_more);
        assert_eq!(avatars.photos[0].photo_id, "11");

        let devices: LinkedDevicesResponse = serde_json::from_value(serde_json::json!({
            "masterId": 100,
            "encIdentity": "pk",
            "lastUpdateTs": "99",
            "encSignature": "sig",
            "companions": [{ "id": "c1", "linkId": 7, "platform": "1", "status": 1, "expireTs": 500 }]
        }))
        .unwrap();
        assert_eq!(devices.master_id, "100");
        assert_eq!(devices.companions[0].id, "c1");

        let ar: AutoReplyItem = serde_json::from_value(serde_json::json!({
            "id": "42",
            "enable": 1,
            "content": "Away",
            "startTime": 1000,
            "endTime": 2000,
            "recurrence": ["RRULE:FREQ=DAILY;"],
            "scope": 2,
            "uids": [20002, "30003"]
        }))
        .unwrap();
        assert_eq!(ar.id, 42);
        assert!(ar.enable);
        assert_eq!(ar.uids, vec!["20002", "30003"]);

        let cat_list: CatalogListResponse = serde_json::from_value(serde_json::json!({
            "version": 7,
            "has_more": 1,
            "items": [{
                "id": 42,
                "name": "Winter Collection",
                "catalog_photo": "https://cdn/cat.jpg",
                "version": 3,
                "isDefault": 1
            }]
        }))
        .unwrap();
        assert_eq!(cat_list.version_list_catalog, 7);
        assert!(cat_list.has_more);
        assert_eq!(cat_list.items[0].catalog_id, "42");
        assert_eq!(cat_list.items[0].catalog_name, "Winter Collection");
        assert_eq!(cat_list.items[0].version_catalog, 3);
        assert!(cat_list.items[0].is_default);

        let prod: ProductItem = serde_json::from_value(serde_json::json!({
            "product_id": 9001,
            "catalog_id": 42,
            "name": "Jacket",
            "price": 350000,
            "description": "Warm",
            "product_photos": ["https://cdn/1.jpg"],
            "currency_unit": "₫",
            "create_time": "1730000009"
        }))
        .unwrap();
        assert_eq!(prod.product_id, "9001");
        assert_eq!(prod.product_name, "Jacket");
        assert_eq!(prod.price, "350000");
        assert_eq!(prod.create_time, 1_730_000_009);

        let quota: CommunityQuotaInfo = serde_json::from_value(serde_json::json!({
            "quota": "5",
            "remaining": 3,
            "currentCount": 2,
            "maxMember": "1000",
            "isAllow": 1
        }))
        .unwrap();
        assert_eq!(quota.quota, 5);
        assert_eq!(quota.remaining, 3);
        assert_eq!(quota.used, 2);
        assert_eq!(quota.max_member, 1000);
        assert!(quota.allowed);

        assert_eq!(SUPPORTED_TRANSLATE_LANGS.len(), 5);
        let tr_setting: TranslateSetting = serde_json::from_value(serde_json::json!({
            "threadId": 20002,
            "type": 0,
            "auto": 1,
            "srcLang": "en",
            "desLang": "vi"
        }))
        .unwrap();
        assert_eq!(tr_setting.thread_id, "20002");
        assert!(tr_setting.auto_enabled);
        assert_eq!(tr_setting.src_lang, "en");
        assert_eq!(tr_setting.des_lang, "vi");
    }

    #[test]
    fn oa_bot_account_helpers_and_new_models() {
        assert!(!is_oa_account_type(0));
        assert!(!is_oa_account_type(-1));
        assert!(is_oa_account_type(1));
        assert!(is_oa_account_type(4));

        assert!(!is_oa_verified_type(-1));
        assert!(!is_oa_verified_type(2)); // 10 (len 2)
        assert!(!is_oa_verified_type(4)); // 100 (byte[2] == '0')
        assert!(is_oa_verified_type(5)); // 101 (byte[2] == '1')
        assert!(is_oa_verified_type(7)); // 111

        assert!(!is_zalo_bot_type(-1));
        assert!(!is_zalo_bot_type(7)); // 111 (len 3)
        assert!(is_zalo_bot_type(8)); // 1000 (len 4, byte[0] == '1')
        assert!(is_zalo_bot_type(12)); // 1100

        let map: ZpwServiceMap = serde_json::from_value(serde_json::json!({
            "emoji_stt": ["https://emojistt.chat.zalo.me"]
        }))
        .unwrap();
        assert_eq!(map.emoji_stt, vec!["https://emojistt.chat.zalo.me"]);

        let login: LoginInfo = serde_json::from_value(serde_json::json!({
            "uid": "10001",
            "zpw_enk": "sek",
            "zpw_chts_new": ["https://lp1.chat.zalo.me"],
            "zpw_ctrs_new": ["https://ctrl1.chat.zalo.me"]
        }))
        .unwrap();
        assert_eq!(login.zpw_chts_new, vec!["https://lp1.chat.zalo.me"]);
        assert_eq!(login.zpw_ctrs_new, vec!["https://ctrl1.chat.zalo.me"]);

        let ev = ControlSyncEvent::from_raw(
            "emoji_status",
            &serde_json::json!({
                "act": "update",
                "data": {
                    "emojiStatusId": 9001,
                    "ownerId": 20002,
                    "emojiId": "happy_01",
                    "caption": "Working",
                    "createdTime": 1700000100,
                    "duration": 86400,
                    "extraData": { "bg": "blue" }
                }
            }),
        )
        .unwrap();
        assert!(matches!(
            ev,
            ControlSyncEvent::EmojiStatusUpdated { act, status }
                if act == "update"
                && status.emoji_status_id == 9001
                && status.owner_id == "20002"
                && status.emoji_id == "happy_01"
                && status.caption == "Working"
                && status.duration == 86400
        ));

        let rec: RecommendedFriendItem = serde_json::from_value(serde_json::json!({
            "userId": "30003",
            "recommType": 2,
            "recommTime": "1730000500"
        }))
        .unwrap();
        assert_eq!(rec.recomm_type, 2);
        assert_eq!(rec.recomm_time, 1_730_000_500);
        assert!(!rec.is_seen);

        let rec_seen_int: RecommendedFriendItem = serde_json::from_value(serde_json::json!({
            "userId": "30004",
            "isSeen": 1
        }))
        .unwrap();
        assert!(rec_seen_int.is_seen);

        let rec_seen_alias: RecommendedFriendItem = serde_json::from_value(serde_json::json!({
            "userId": "30005",
            "seen": true
        }))
        .unwrap();
        assert!(rec_seen_alias.is_seen);
    }

    #[test]
    fn reaction_catalog_unicode_mapping_and_all_supported_reactions() {
        assert_eq!(ReactionKind::Snowman.wire_spec(), ("⛄️", 86, 6));
        assert_eq!(ReactionKind::Gift.wire_spec(), ("🎁", 95, 6));
        assert_eq!(ReactionKind::Tree.wire_spec(), ("🎄", 84, 6));

        let cases = [
            ("❤️", ReactionKind::Heart),
            ("❤", ReactionKind::Heart),
            ("♥", ReactionKind::Heart),
            ("👍", ReactionKind::Like),
            ("👎", ReactionKind::Dislike),
            ("😂", ReactionKind::Haha),
            ("😆", ReactionKind::Haha),
            ("😭", ReactionKind::Cry),
            ("😢", ReactionKind::Cry),
            ("😮", ReactionKind::Wow),
            ("😠", ReactionKind::Angry),
            ("😡", ReactionKind::Angry),
            ("😘", ReactionKind::Kiss),
            ("💩", ReactionKind::Shit),
            ("🌹", ReactionKind::Rose),
            ("💔", ReactionKind::BrokenHeart),
            ("👌", ReactionKind::Ok),
            ("✌️", ReactionKind::Peace),
            ("✌", ReactionKind::Peace),
            ("🙏", ReactionKind::Pray),
            ("🍺", ReactionKind::Beer),
            ("🎂", ReactionKind::Birthday),
            ("🎉", ReactionKind::Birthday),
            ("💣", ReactionKind::Bomb),
            ("🔥", ReactionKind::Bomb),
            ("👏", ReactionKind::Handclap),
            ("😎", ReactionKind::Sunglasses),
            ("😉", ReactionKind::Wink),
            ("😴", ReactionKind::Sleepy),
            ("🤐", ReactionKind::Silent),
            ("😕", ReactionKind::Confused),
            ("⛄", ReactionKind::Snowman),
            ("⛄️", ReactionKind::Snowman),
            ("🎁", ReactionKind::Gift),
            ("🎄", ReactionKind::Tree),
        ];
        for (icon, expected) in cases {
            assert_eq!(ReactionKind::from_icon(icon), expected, "icon={icon}");
        }

        let all = all_supported_reactions();
        assert!(all.iter().all(|(kind, _)| *kind != ReactionKind::None));
        assert!(all.contains(&(ReactionKind::Snowman, "⛄️")));
        assert!(all.contains(&(ReactionKind::Gift, "🎁")));
        assert!(all.contains(&(ReactionKind::Tree, "🎄")));
        assert_eq!(all.len(), 57);
    }

    #[test]
    fn group_event_involves_member_uid_checks_all_member_shapes() {
        let ev = GroupEvent::from_raw(
            "10001",
            "remove_member",
            serde_json::json!({
                "grid": "90001",
                "updateMembers": [
                    "10001",
                    20002,
                    { "id": "30003" },
                    { "uid": 40004 },
                    { "userId": "50005" }
                ]
            }),
        );
        assert!(ev.involves_member_uid("10001"));
        assert!(ev.involves_member_uid(" 20002 "));
        assert!(ev.involves_member_uid("30003"));
        assert!(ev.involves_member_uid("40004"));
        assert!(ev.involves_member_uid("50005"));
        assert!(!ev.involves_member_uid("99999"));
        assert!(!ev.involves_member_uid("  "));
    }

    #[test]
    fn control_sync_event_conv_settings_split_and_new_cmd_601_602_events() {
        assert_eq!(
            ControlSyncEvent::from_raw("conv_settings", &serde_json::json!({ "act": "update_ttl" })),
            Some(ControlSyncEvent::AutoDeleteUpdated)
        );
        assert_eq!(
            ControlSyncEvent::from_raw(
                "conv_settings",
                &serde_json::json!({
                    "act": "update_block_sharing",
                    "data": {
                        "grid": "90001",
                        "isEnabled": true,
                        "fromId": "10001",
                        "ts": 1700000123
                    }
                })
            ),
            Some(ControlSyncEvent::BlockSharingUpdated {
                thread_id: "90001".into(),
                is_group: true,
                is_enabled: true,
                from_id: "10001".into(),
                ts: 1700000123,
            })
        );
        assert_eq!(
            ControlSyncEvent::from_raw(
                "renew_link",
                &serde_json::json!({
                    "data": {
                        "msgId": "8801",
                        "cliMsgId": "170001",
                        "url": "https://cdn.zalo.me/renewed.jpg",
                        "thumb": "https://cdn.zalo.me/thumb.jpg"
                    }
                })
            ),
            Some(ControlSyncEvent::MediaLinkRenewedPush {
                msg_id: "8801".into(),
                cli_msg_id: "170001".into(),
                url: "https://cdn.zalo.me/renewed.jpg".into(),
                thumb: "https://cdn.zalo.me/thumb.jpg".into(),
                raw_json: serde_json::json!({
                    "msgId": "8801",
                    "cliMsgId": "170001",
                    "url": "https://cdn.zalo.me/renewed.jpg",
                    "thumb": "https://cdn.zalo.me/thumb.jpg"
                })
                .to_string(),
            })
        );
        assert_eq!(
            ControlSyncEvent::from_raw(
                "oa",
                &serde_json::json!({ "act": "block", "data": { "oaId": "555" } })
            ),
            Some(ControlSyncEvent::OaBlockSynced {
                act: "block".into(),
                oa_id: "555".into(),
                is_blocked: true,
            })
        );
        assert_eq!(
            ControlSyncEvent::from_raw(
                "transfer",
                &serde_json::json!({ "act": "create", "data": { "accountId": 42, "bin": "970436" } })
            ),
            Some(ControlSyncEvent::BankTransferSynced {
                act: "create".into(),
                account_id: "42".into(),
                bin: "970436".into(),
            })
        );
        assert_eq!(
            ControlSyncEvent::from_ctrl_action(
                "recent_search",
                "add",
                &serde_json::json!({ "data": { "query": "rust" } })
            ),
            Some(ControlSyncEvent::RecentSearchSynced {
                act: "add".into(),
                query: "rust".into(),
            })
        );
        assert_eq!(
            ControlSyncEvent::from_ctrl_action(
                "banner",
                "update",
                &serde_json::json!({
                    "data": { "bannerId": "b1", "title": "Promo", "actionUrl": "https://zalo.me" }
                })
            ),
            Some(ControlSyncEvent::ConvListBannerUpdated {
                banner_id: "b1".into(),
                title: "Promo".into(),
                action_url: "https://zalo.me".into(),
            })
        );
        assert_eq!(
            ControlSyncEvent::from_ctrl_action(
                "banner",
                "remove",
                &serde_json::json!({ "data": { "bannerId": "b1" } })
            ),
            Some(ControlSyncEvent::ConvListBannerRemoved {
                banner_id: "b1".into(),
            })
        );
    }

    #[test]
    fn control_sync_event_parses_mobile_sync_status() {
        let ev_sync2 = ControlSyncEvent::from_raw(
            "transfer_sync2",
            &serde_json::json!({
                "act": "sync_progress",
                "data": "{\"syncId\":\"sync-101\",\"status\":2,\"progress\":75}"
            }),
        )
        .unwrap();
        assert_eq!(
            ev_sync2,
            ControlSyncEvent::MobileSyncStatus {
                act_type: "transfer_sync2".into(),
                act: "sync_progress".into(),
                sync_id: "sync-101".into(),
                status: 2,
                payload: serde_json::json!({
                    "syncId": "sync-101",
                    "status": 2,
                    "progress": 75
                }),
            }
        );

        let ev_mb = ControlSyncEvent::from_raw(
            "syncmsgmb",
            &serde_json::json!({
                "act": "done",
                "data": { "sync_id": "sync-202", "state": "1" }
            }),
        )
        .unwrap();
        assert_eq!(
            ev_mb,
            ControlSyncEvent::MobileSyncStatus {
                act_type: "syncmsgmb".into(),
                act: "done".into(),
                sync_id: "sync-202".into(),
                status: 1,
                payload: serde_json::json!({ "sync_id": "sync-202", "state": "1" }),
            }
        );

        let ev_tmsg = ControlSyncEvent::from_raw(
            "transfer_msg",
            &serde_json::json!({
                "act": "ack",
                "sessionId": "sess-303",
                "err": 0
            }),
        )
        .unwrap();
        assert_eq!(
            ev_tmsg,
            ControlSyncEvent::MobileSyncStatus {
                act_type: "transfer_msg".into(),
                act: "ack".into(),
                sync_id: "sess-303".into(),
                status: 0,
                payload: serde_json::json!({
                    "act": "ack",
                    "sessionId": "sess-303",
                    "err": 0
                }),
            }
        );
    }

    #[test]
    fn from_ctrl_action_handles_personal_cloud_and_backup_and_voip_video_types() {
        assert_eq!(
            ControlSyncEvent::from_ctrl_action(
                "personal_cloud",
                "sync",
                &serde_json::json!({ "data": "{\"keyVer\":4}" }),
            ),
            Some(ControlSyncEvent::PersonalCloud {
                act: "sync".into(),
                data: serde_json::json!({ "keyVer": 4 }),
            })
        );
        assert_eq!(
            ControlSyncEvent::from_ctrl_action(
                "backup_pc2mb",
                "done",
                &serde_json::json!({ "data": { "bkid": "bk-7" } }),
            ),
            Some(ControlSyncEvent::BackupPc2Mb {
                act: "done".into(),
                data: serde_json::json!({ "bkid": "bk-7" }),
            })
        );

        for ct in [serde_json::json!(2), serde_json::json!(3), serde_json::json!(6), serde_json::json!("3"), serde_json::json!("6")] {
            let v = serde_json::json!({ "callType": ct });
            assert!(extract_voip_is_video(&[Some(&v)], "request"));
        }
        for ct in [serde_json::json!(1), serde_json::json!(5), serde_json::json!("1")] {
            let v = serde_json::json!({ "callType": ct });
            assert!(!extract_voip_is_video(&[Some(&v)], "request"));
        }

        let ext_video = serde_json::json!({ "extendData": "{\"callType\":1}" });
        assert!(extract_voip_is_video(&[Some(&ext_video)], "request"));

        let ext_audio_with_video_caps = serde_json::json!({
            "extendData": { "callType": 0, "video": { "codec": ["h264"] } }
        });
        assert!(!extract_voip_is_video(&[Some(&ext_audio_with_video_caps)], "request"));

        let ext_override = serde_json::json!({
            "extendData": { "callType": 0, "isVideo": true }
        });
        assert!(extract_voip_is_video(&[Some(&ext_override)], "request"));

        let ext_video_codec_nonempty = serde_json::json!({
            "extendData": { "video": { "codec": ["vp8"] } }
        });
        assert!(extract_voip_is_video(&[Some(&ext_video_codec_nonempty)], "request"));

        let ext_video_codec_empty = serde_json::json!({
            "extendData": { "video": { "codec": [] } }
        });
        assert!(!extract_voip_is_video(&[Some(&ext_video_codec_empty)], "request"));
    }

    #[test]
    fn from_ctrl_action_preserves_outer_act_for_mobile_sync_types() {
        let ev_missing_act = ControlSyncEvent::from_ctrl_action(
            "transfer_sync2",
            "status",
            &serde_json::json!({ "data": "{\"syncId\":\"sync-404\",\"status\":4}" }),
        )
        .unwrap();
        assert_eq!(
            ev_missing_act,
            ControlSyncEvent::MobileSyncStatus {
                act_type: "transfer_sync2".into(),
                act: "status".into(),
                sync_id: "sync-404".into(),
                status: 4,
                payload: serde_json::json!({ "syncId": "sync-404", "status": 4 }),
            }
        );

        let ev_empty_act = ControlSyncEvent::from_ctrl_action(
            "syncmsgmb",
            "  sync_done  ",
            &serde_json::json!({ "act": "   ", "data": { "sync_id": "sync-405", "state": 1 } }),
        )
        .unwrap();
        assert_eq!(
            ev_empty_act,
            ControlSyncEvent::MobileSyncStatus {
                act_type: "syncmsgmb".into(),
                act: "sync_done".into(),
                sync_id: "sync-405".into(),
                status: 1,
                payload: serde_json::json!({ "sync_id": "sync-405", "state": 1 }),
            }
        );

        let ev_inner_act = ControlSyncEvent::from_ctrl_action(
            "transfer_msg",
            "outer_act",
            &serde_json::json!({ "act": "inner_act", "sessionId": "sess-406", "err": 0 }),
        )
        .unwrap();
        assert_eq!(
            ev_inner_act,
            ControlSyncEvent::MobileSyncStatus {
                act_type: "transfer_msg".into(),
                act: "inner_act".into(),
                sync_id: "sess-406".into(),
                status: 0,
                payload: serde_json::json!({
                    "act": "inner_act",
                    "sessionId": "sess-406",
                    "err": 0
                }),
            }
        );
    }

    #[test]
    fn poll_detail_aliases_and_zalo_message_unread_notify_rules() {
        let poll: PollDetail = serde_json::from_str(
            r#"{
                "poll_id": 77,
                "group_id": "90001",
                "question": "Coffee?",
                "closed": true,
                "joined": 1
            }"#,
        )
        .unwrap();
        assert!(poll.is_closed);
        assert!(poll.joined);

        let make_msg = |msg_type: &str, params_ext: Option<serde_json::Value>, notify: &str| {
            let raw: RawZaloMessage = serde_json::from_value(serde_json::json!({
                "msgId": "100",
                "cliMsgId": "101",
                "msgType": msg_type,
                "uidFrom": "20002",
                "idTo": "90001",
                "ts": 1700000000,
                "content": "hello",
                "notify": notify,
                "paramsExt": params_ext,
            }))
            .unwrap();
            ZaloMessage::from_raw("10001", raw, ThreadType::Group)
        };

        let normal = make_msg("webchat", None, "1");
        assert!(normal.should_count_unread());
        assert!(normal.should_notify());

        let muted_notify = make_msg("webchat", None, "0");
        assert!(muted_notify.should_count_unread());
        assert!(!muted_notify.should_notify());

        let poll_msg = make_msg("group.poll", None, "1");
        assert!(!poll_msg.should_count_unread());
        assert!(!poll_msg.should_notify());

        let params_obj_zero = make_msg(
            "webchat",
            Some(serde_json::json!({ "countUnread": 0 })),
            "1",
        );
        assert!(!params_obj_zero.should_count_unread());
        assert!(!params_obj_zero.should_notify());

        let params_str_zero = make_msg(
            "webchat",
            Some(serde_json::Value::String(r#"{"countUnread":0}"#.into())),
            "1",
        );
        assert!(!params_str_zero.should_count_unread());
        assert!(!params_str_zero.should_notify());

        let params_str_one = make_msg(
            "webchat",
            Some(serde_json::Value::String(r#"{"countUnread":1}"#.into())),
            "1",
        );
        assert!(params_str_one.should_count_unread());
        assert!(params_str_one.should_notify());
    }

    #[test]
    fn no_border_sticker_properties_and_detection() {
        let bare = build_no_border_sticker_properties(None, None);
        assert_eq!(bare["subType"], 0);
        assert_eq!(bare["color"], -1);
        assert_eq!(bare["size"], -1);
        assert_eq!(bare["type"], MSG_BUBBLE_LAYOUT_TYPE_NO_BORDER);
        assert!(bare.get("ext").is_none());

        let with_ext = build_no_border_sticker_properties(Some("@STICKER"), Some(0));
        assert_eq!(with_ext["type"], 3);
        let ext_val: serde_json::Value =
            serde_json::from_str(with_ext["ext"].as_str().unwrap()).unwrap();
        assert_eq!(ext_val["sSrcStr"], "@STICKER");
        assert_eq!(ext_val["sSrcType"], 0);

        let obj_prop = serde_json::json!({ "type": 3, "subType": 0 });
        assert!(is_borderless_photo_sticker(Some(&obj_prop), None));

        let layout_prop = serde_json::json!({ "msgBubbleLayoutType": "3" });
        assert!(is_borderless_photo_sticker(Some(&layout_prop), None));

        let str_prop = serde_json::Value::String(r#"{"type":3,"color":-1}"#.into());
        assert!(is_borderless_photo_sticker(Some(&str_prop), None));

        let pst_params = serde_json::json!({ "pStickerType": 1 });
        assert!(is_borderless_photo_sticker(None, Some(&pst_params)));

        let webp_params = serde_json::json!({
            "contentId": "stk_42",
            "webp": { "width": 256, "height": 256, "url": "https://cdn/s.webp" }
        });
        assert!(is_borderless_photo_sticker(None, Some(&webp_params)));

        let regular_prop = serde_json::json!({ "type": 0 });
        let regular_params = serde_json::json!({ "hdSize": 10240, "pStickerType": 0 });
        assert!(!is_borderless_photo_sticker(
            Some(&regular_prop),
            Some(&regular_params)
        ));
    }

    #[test]
    fn biz_profile_extraction_and_unknown_gender_default() {
        let missing_gender: User = serde_json::from_value(serde_json::json!({
            "userId": "10001",
            "displayName": "Minh"
        }))
        .unwrap();
        assert_eq!(missing_gender.gender, -1);

        let male: User = serde_json::from_value(serde_json::json!({
            "userId": "10002",
            "gender": 0
        }))
        .unwrap();
        assert_eq!(male.gender, 0);

        let empty_biz = BizProfileInfo::default();
        assert!(empty_biz.is_empty());

        let cate_only = BizProfileInfo {
            cate: Some(3),
            desc: "   ".into(),
            ..Default::default()
        };
        assert!(cate_only.is_empty());

        assert!(extract_biz_profile_from_pkg_json("").is_none());
        assert!(extract_biz_profile_from_pkg_json(r#"{"pkgId":1,"biz":null}"#).is_none());
        assert!(extract_biz_profile_from_pkg_json(r#"{"pkgId":1,"biz":{"cate":5}}"#).is_none());

        let nested = extract_biz_profile_from_pkg_json(
            r#"{"pkgId":1,"biz":{"desc":"Tiệm Cà Phê","cate":5,"cateName":"F&B","addr":"123 Lê Lợi","website":"https://example.com","email":"hi@example.com","hours":"08:00-22:00"}}"#,
        )
        .expect("nested biz profile");
        assert!(!nested.is_empty());
        assert_eq!(nested.desc, "Tiệm Cà Phê");
        assert_eq!(nested.cate, Some(5));
        assert_eq!(nested.cate_name, "F&B");
        assert_eq!(nested.addr, "123 Lê Lợi");
        assert_eq!(nested.website, "https://example.com");
        assert_eq!(nested.email, "hi@example.com");
        assert_eq!(nested.extra["hours"], serde_json::json!("08:00-22:00"));

        let root = extract_biz_profile_from_pkg_json(r#"{"website":"https://zalo.me"}"#)
            .expect("root biz profile");
        assert_eq!(root.website, "https://zalo.me");
    }

    #[test]
    fn personalized_sticker_packs_extracts_removed_ids() {
        let packs: PersonalizedStickerPacks = serde_json::from_value(serde_json::json!({
            "version": 12,
            "sticker_cates": [10, 20],
            "removeSticker": [
                { "sticker_id": 101 },
                { "stickerId": "202" },
                303,
                { "id": "404" },
                0,
                -5,
                "not_a_number",
                null
            ]
        }))
        .unwrap();
        let removed = packs.removed_sticker_ids();
        assert_eq!(removed.len(), 4);
        assert!(removed.contains(&101));
        assert!(removed.contains(&202));
        assert!(removed.contains(&303));
        assert!(removed.contains(&404));
        assert!(!removed.contains(&0));
        assert!(!removed.contains(&-5));
    }
}
