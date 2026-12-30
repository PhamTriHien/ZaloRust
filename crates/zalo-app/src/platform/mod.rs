use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use chrono::{Datelike, Local, Timelike, Utc};
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::{Compression, Crc};
use serde::{Deserialize, Serialize};
use zalo_proto::models::{OutgoingStyle, TextStyle};

pub const WINDOW_GEOMETRY_KV_KEY: &str = "window_geometry";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    ShowWindow,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayEvent {
    ShowWindow,
    ToggleWindow,
    /// `0` = User, `1` = Group.
    FocusThread(String, u8),
    ToggleMuteSound,
    ToggleAutoStart,
    ExitApp,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindowGeometry {
    #[serde(alias = "w")]
    pub width: f32,
    #[serde(alias = "h")]
    pub height: f32,
    #[serde(default)]
    pub x: Option<f32>,
    #[serde(default)]
    pub y: Option<f32>,
    #[serde(default)]
    pub maximized: bool,
}

impl Default for WindowGeometry {
    fn default() -> Self {
        Self {
            width: 1240.0,
            height: 800.0,
            x: None,
            y: None,
            maximized: false,
        }
    }
}

impl WindowGeometry {
    pub fn sanitized(self) -> Self {
        let width = if self.width.is_finite() && self.width > 0.0 {
            self.width.clamp(820.0, 3840.0)
        } else {
            1240.0
        };
        let height = if self.height.is_finite() && self.height > 0.0 {
            self.height.clamp(560.0, 2160.0)
        } else {
            800.0
        };
        let (x, y) = match (self.x, self.y) {
            (Some(px), Some(py))
                if px.is_finite()
                    && py.is_finite()
                    && (-3840.0..=7680.0).contains(&px)
                    && (-2160.0..=4320.0).contains(&py) =>
            {
                (Some(px), Some(py))
            }
            _ => (None, None),
        };
        Self {
            width,
            height,
            x,
            y,
            maximized: self.maximized,
        }
    }

    #[cfg(any(windows, test))]
    pub(crate) fn clamp_to_work_area(
        self,
        work_left: f32,
        work_top: f32,
        work_right: f32,
        work_bottom: f32,
    ) -> Self {
        let work_w = (work_right - work_left).max(1.0);
        let work_h = (work_bottom - work_top).max(1.0);
        let width = self.width.min(work_w).max(820.0_f32.min(work_w));
        let height = self.height.min(work_h).max(560.0_f32.min(work_h));
        let (x, y) = match (self.x, self.y) {
            (Some(px), Some(py)) => {
                let max_x = (work_right - width).max(work_left);
                let max_y = (work_bottom - height).max(work_top);
                (
                    Some(px.clamp(work_left, max_x)),
                    Some(py.clamp(work_top, max_y)),
                )
            }
            _ => (None, None),
        };
        Self {
            width,
            height,
            x,
            y,
            maximized: self.maximized,
        }
    }

    pub fn sanitized_for_monitors(self) -> Self {
        let sanitized = self.sanitized();
        #[cfg(windows)]
        {
            windows::clamp_window_geometry_to_monitors(sanitized)
        }
        #[cfg(not(windows))]
        {
            sanitized
        }
    }

    pub fn parse_json(raw: &str) -> Option<Self> {
        if let Ok(geom) = serde_json::from_str::<Self>(raw) {
            return Some(geom.sanitized());
        }
        if let Ok(arr) = serde_json::from_str::<Vec<f32>>(raw)
            && arr.len() >= 2
        {
            return Some(
                Self {
                    width: arr[0],
                    height: arr[1],
                    x: arr.get(2).copied(),
                    y: arr.get(3).copied(),
                    maximized: false,
                }
                .sanitized(),
            );
        }
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToastAction {
    FocusThread { thread_id: String, thread_type: i32 },
    QuickReply { thread_id: String, thread_type: i32, text: String },
    MarkRead { thread_id: String, thread_type: i32 },
    OpenCloud,
    LockApp,
    OpenFriendRequests,
    OpenZaloUri {
        id: Option<String>,
        phone: Option<String>,
        username: Option<String>,
    },
    OpenGroupInviteLink { link: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpellErrorSpan {
    pub start_char: usize,
    pub len_chars: usize,
    pub word: String,
    pub suggestions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentOsFile {
    pub name: String,
    pub path: PathBuf,
    pub size_bytes: u64,
    pub modified_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardExcelPayload {
    pub text: String,
    pub png_bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DragOutOutcome {
    Dropped,
    Cancelled,
    Failed(String),
}

static TOAST_ACTIONS: OnceLock<Mutex<VecDeque<ToastAction>>> = OnceLock::new();
static ZIP_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

const MAX_ZIP_FILES: usize = 500;
const MAX_ZIP_RAW_BYTES: u64 = 100 * 1024 * 1024;
const MAX_OFFICE_ZIP_BYTES: u64 = 128 * 1024 * 1024;
const MAX_OFFICE_ENTRY_BYTES: usize = 16 * 1024 * 1024;
const MAX_OFFICE_PREVIEW_BYTES: usize = 64 * 1024;

fn toast_action_queue() -> &'static Mutex<VecDeque<ToastAction>> {
    TOAST_ACTIONS.get_or_init(|| Mutex::new(VecDeque::new()))
}

pub fn enqueue_toast_action(action: ToastAction) {
    if let Ok(mut queue) = toast_action_queue().lock() {
        if queue.len() >= 64 {
            queue.pop_front();
        }
        queue.push_back(action);
    }
}

pub fn poll_toast_actions() -> Vec<ToastAction> {
    let Ok(mut queue) = toast_action_queue().lock() else {
        return Vec::new();
    };
    queue.drain(..).collect()
}

pub fn parse_toast_activation_args(args: &str, reply_text: Option<&str>) -> Option<ToastAction> {
    let trimmed = args.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("cloud") {
        return Some(ToastAction::OpenCloud);
    }
    if trimmed.eq_ignore_ascii_case("lock") {
        return Some(ToastAction::LockApp);
    }
    if trimmed.eq_ignore_ascii_case("open_friend_requests")
        || trimmed.eq_ignore_ascii_case("action=open_friend_requests")
    {
        return Some(ToastAction::OpenFriendRequests);
    }
    if let Some(rest) = trimmed.strip_prefix("reply=") {
        let (thread_type, thread_id) = parse_thread_spec(rest)?;
        let reply = reply_text.map(str::trim).filter(|s| !s.is_empty());
        return Some(match reply {
            Some(text) => ToastAction::QuickReply {
                thread_id,
                thread_type,
                text: text.to_string(),
            },
            None => ToastAction::FocusThread {
                thread_id,
                thread_type,
            },
        });
    }
    if let Some(rest) = trimmed.strip_prefix("mark_read=") {
        let (thread_type, thread_id) = parse_thread_spec(rest)?;
        return Some(ToastAction::MarkRead {
            thread_id,
            thread_type,
        });
    }
    if let Some(rest) = trimmed.strip_prefix("thread=") {
        let (thread_type, thread_id) = parse_thread_spec(rest)?;
        return Some(ToastAction::FocusThread {
            thread_id,
            thread_type,
        });
    }
    None
}

pub fn parse_launch_action_args<I, S>(args: I) -> Vec<ToastAction>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut actions = Vec::new();
    for raw in args {
        let arg = raw.as_ref().trim();
        if arg == "--action=cloud" {
            actions.push(ToastAction::OpenCloud);
        } else if arg == "--action=lock" {
            actions.push(ToastAction::LockApp);
        } else if arg == "--action=open_friend_requests" {
            actions.push(ToastAction::OpenFriendRequests);
        } else if let Some(rest) = arg.strip_prefix("--open-thread=")
            && let Some((thread_type, thread_id)) = parse_thread_spec(rest)
        {
            actions.push(ToastAction::FocusThread {
                thread_id,
                thread_type,
            });
        } else if let Some(action) = parse_zalo_uri_action(arg) {
            actions.push(action);
        }
    }
    actions
}

fn percent_decode_uri_component(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                char::from(bytes[i + 1]).to_digit(16),
                char::from(bytes[i + 2]).to_digit(16),
            )
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn non_empty_decoded_param(raw: &str) -> Option<String> {
    let decoded = percent_decode_uri_component(raw);
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn canonical_zalo_host(host: &str) -> Option<&'static str> {
    if host.eq_ignore_ascii_case("zaloapp.com")
        || host.eq_ignore_ascii_case("www.zaloapp.com")
        || host.eq_ignore_ascii_case("chat.zaloapp.com")
    {
        Some("zaloapp.com")
    } else if host.eq_ignore_ascii_case("zalo.me")
        || host.eq_ignore_ascii_case("www.zalo.me")
        || host.eq_ignore_ascii_case("chat.zalo.me")
        || host.eq_ignore_ascii_case("qr.zalo.me")
    {
        Some("zalo.me")
    } else {
        None
    }
}

fn clean_group_invite_code(raw: &str) -> Option<String> {
    let code = non_empty_decoded_param(raw)?;
    if code.contains('/') || code.contains('\\') || code.chars().any(char::is_whitespace) {
        return None;
    }
    Some(code)
}

pub fn normalize_group_invite_link(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('"').trim();
    if trimmed.is_empty() {
        return None;
    }

    let (default_host, path_with_query, allow_domain_prefix) =
        if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "zalo://") {
            ("zalo.me", rest, true)
        } else if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "https://")
            .or_else(|| strip_prefix_ignore_ascii_case(trimmed, "http://"))
        {
            let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            let canonical = canonical_zalo_host(&rest[..host_end])?;
            (canonical, &rest[host_end..], false)
        } else {
            let host_end = trimmed.find(['/', '?', '#']).unwrap_or(trimmed.len());
            let canonical = canonical_zalo_host(&trimmed[..host_end])?;
            (canonical, &trimmed[host_end..], false)
        };

    let without_frag = path_with_query.split('#').next().unwrap_or(path_with_query);
    let path_raw = without_frag.split('?').next().unwrap_or(without_frag);
    let segments: Vec<&str> = path_raw
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();

    let (canonical_host, rem_segments) = if allow_domain_prefix
        && let Some(first) = segments.first()
        && let Some(host_from_seg) = canonical_zalo_host(first)
    {
        (host_from_seg, &segments[1..])
    } else {
        (default_host, segments.as_slice())
    };

    let (canonical_host, code) = if rem_segments.len() == 2 && rem_segments[0].eq_ignore_ascii_case("g") {
        (canonical_host, clean_group_invite_code(rem_segments[1])?)
    } else if rem_segments.len() == 3
        && rem_segments[0].eq_ignore_ascii_case("qr")
        && rem_segments[1].eq_ignore_ascii_case("g")
    {
        ("zalo.me", clean_group_invite_code(rem_segments[2])?)
    } else if rem_segments.len() == 1
        && let Some(raw_code) = strip_prefix_ignore_ascii_case(rem_segments[0], "g=")
    {
        (canonical_host, clean_group_invite_code(raw_code)?)
    } else {
        return None;
    };

    Some(format!("https://{canonical_host}/g/{code}"))
}

fn parse_zalo_uri_action(raw: &str) -> Option<ToastAction> {
    if let Some(link) = normalize_group_invite_link(raw) {
        return Some(ToastAction::OpenGroupInviteLink { link });
    }

    let trimmed = raw.trim().trim_matches('"').trim();
    let (after_scheme, is_web_zalo_me) =
        if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "zalo://") {
            (rest, false)
        } else {
            let rest = strip_prefix_ignore_ascii_case(trimmed, "https://")
                .or_else(|| strip_prefix_ignore_ascii_case(trimmed, "http://"))?;
            let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
            canonical_zalo_host(&rest[..host_end])?;
            (&rest[host_end..], true)
        };

    let without_frag = after_scheme.split('#').next().unwrap_or(after_scheme);
    let (path_raw, query_raw) = without_frag
        .split_once('?')
        .unwrap_or((without_frag, ""));

    let mut id: Option<String> = None;
    let mut phone: Option<String> = None;
    let mut username: Option<String> = None;

    for pair in query_raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k_raw, v_raw) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode_uri_component(k_raw).trim().to_ascii_lowercase();
        match key.as_str() {
            "id" | "code" | "invite" => {
                if id.is_none() {
                    id = non_empty_decoded_param(v_raw);
                }
            }
            "phone" | "tel" => {
                if phone.is_none() {
                    phone = non_empty_decoded_param(v_raw);
                }
            }
            "username" | "user" if username.is_none() => {
                username = non_empty_decoded_param(v_raw);
            }
            _ => {}
        }
    }

    let segments: Vec<&str> = path_raw
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    let (is_domain_prefixed, rem_segments) = if !is_web_zalo_me
        && let Some(first) = segments.first()
        && canonical_zalo_host(first).is_some()
    {
        (true, &segments[1..])
    } else {
        (false, segments.as_slice())
    };

    if rem_segments.len() >= 2 {
        let head = rem_segments[0].to_ascii_lowercase();
        match head.as_str() {
            "phone" if phone.is_none() => {
                phone = non_empty_decoded_param(rem_segments[1]);
            }
            "alias" | "username" if username.is_none() => {
                username = non_empty_decoded_param(rem_segments[1]);
            }
            "conversation" | "chat" | "user" | "group" | "u" | "g" if id.is_none() => {
                id = non_empty_decoded_param(rem_segments[1]);
            }
            _ => {}
        }
    } else if rem_segments.len() == 1 {
        let seg = rem_segments[0];
        if let Some(val) = strip_prefix_ignore_ascii_case(seg, "phone=") {
            if phone.is_none() {
                phone = non_empty_decoded_param(val);
            }
        } else if let Some(val) = strip_prefix_ignore_ascii_case(seg, "alias=")
            .or_else(|| strip_prefix_ignore_ascii_case(seg, "username="))
        {
            if username.is_none() {
                username = non_empty_decoded_param(val);
            }
        } else {
            let head = seg.to_ascii_lowercase();
            if is_web_zalo_me || is_domain_prefixed {
                if !matches!(
                    head.as_str(),
                    "pc" | "download" | "about" | "help" | "privacy" | "terms" | "g" | "group"
                        | "open" | "qr" | "profile" | "creategroup" | "phone" | "alias"
                        | "username"
                ) && let Some(slug) = non_empty_decoded_param(seg)
                {
                    let all_digits = slug.bytes().all(|b| b.is_ascii_digit());
                    if all_digits && slug.len() >= 16 {
                        if id.is_none() {
                            id = Some(slug);
                        }
                    } else if slug.starts_with('+') || (all_digits && (8..=15).contains(&slug.len()))
                    {
                        if phone.is_none() {
                            phone = Some(slug);
                        }
                    } else if username.is_none() {
                        username = Some(slug);
                    }
                }
            } else if !matches!(
                head.as_str(),
                "conversation" | "chat" | "user" | "group" | "g" | "u" | "open" | "qr" | "profile"
                    | "pc" | "download" | "about" | "help" | "privacy" | "terms" | "creategroup"
                    | "phone" | "alias" | "username"
            ) && id.is_none()
                && phone.is_none()
                && username.is_none()
            {
                id = non_empty_decoded_param(seg);
            }
        }
    }

    if id.is_some() || phone.is_some() || username.is_some() {
        Some(ToastAction::OpenZaloUri {
            id,
            phone,
            username,
        })
    } else {
        None
    }
}

pub fn is_main_zalo_window_title(title: &str) -> bool {
    let trimmed = title.trim();
    if trimmed == "Zalo" {
        return true;
    }
    if let Some(rest) = trimmed.strip_prefix("Zalo (")
        && let Some(inner) = rest.strip_suffix(')')
    {
        return !inner.is_empty() && inner.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

fn decode_windows_1252_byte(b: u8) -> char {
    match b {
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x83 => '\u{0192}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{02C6}',
        0x89 => '\u{2030}',
        0x8A => '\u{0160}',
        0x8B => '\u{2039}',
        0x8C => '\u{0152}',
        0x8E => '\u{017D}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x98 => '\u{02DC}',
        0x99 => '\u{2122}',
        0x9A => '\u{0161}',
        0x9B => '\u{203A}',
        0x9C => '\u{0153}',
        0x9E => '\u{017E}',
        0x9F => '\u{0178}',
        _ => char::from(b),
    }
}

pub fn decode_rtf_plain_text(rtf: &str) -> String {
    #[derive(Clone, Copy)]
    struct RtfGroupState {
        skip: bool,
        uc_skip: usize,
        at_group_start: bool,
    }

    let is_ignorable_destination = |word: &str| {
        matches!(
            word,
            "fonttbl"
                | "colortbl"
                | "stylesheet"
                | "info"
                | "pict"
                | "object"
                | "header"
                | "footer"
                | "headerl"
                | "headerr"
                | "headerf"
                | "footerl"
                | "footerr"
                | "footerf"
                | "footnote"
                | "fldinst"
                | "listtable"
                | "listoverridetable"
                | "rsidtbl"
                | "mmathPr"
                | "themedata"
                | "colorschememapping"
                | "latentstyles"
                | "datastore"
                | "bkmkstart"
                | "bkmkend"
                | "xe"
                | "tc"
                | "rxe"
                | "title"
                | "subject"
                | "author"
                | "company"
                | "operator"
                | "creatim"
                | "revtim"
                | "printim"
                | "buptim"
                | "generator"
        )
    };

    let bytes = rtf.as_bytes();
    let mut i = 0usize;
    let mut stack = vec![RtfGroupState {
        skip: false,
        uc_skip: 1,
        at_group_start: true,
    }];
    let mut skip_fallback = 0usize;
    let mut pending_high_surrogate: Option<u16> = None;
    let mut out = String::new();

    let flush_surrogate = |pending: &mut Option<u16>, out: &mut String| {
        if let Some(hi) = pending.take() {
            out.push('\u{FFFD}');
            let _ = hi;
        }
    };

    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'{' => {
                flush_surrogate(&mut pending_high_surrogate, &mut out);
                let cur = *stack.last().unwrap_or(&RtfGroupState {
                    skip: false,
                    uc_skip: 1,
                    at_group_start: false,
                });
                stack.push(RtfGroupState {
                    skip: cur.skip,
                    uc_skip: cur.uc_skip,
                    at_group_start: true,
                });
                i += 1;
            }
            b'}' => {
                flush_surrogate(&mut pending_high_surrogate, &mut out);
                if stack.len() > 1 {
                    stack.pop();
                }
                skip_fallback = 0;
                i += 1;
            }
            b'\\' => {
                i += 1;
                if i >= bytes.len() {
                    break;
                }
                let esc = bytes[i];
                match esc {
                    b'\\' | b'{' | b'}' => {
                        if let Some(cur) = stack.last_mut() {
                            cur.at_group_start = false;
                            if !cur.skip {
                                if skip_fallback > 0 {
                                    skip_fallback -= 1;
                                } else {
                                    flush_surrogate(&mut pending_high_surrogate, &mut out);
                                    out.push(char::from(esc));
                                }
                            }
                        }
                        i += 1;
                    }
                    b'*' => {
                        if let Some(cur) = stack.last_mut()
                            && cur.at_group_start
                        {
                            cur.skip = true;
                        }
                        i += 1;
                    }
                    b'~' => {
                        if let Some(cur) = stack.last_mut() {
                            cur.at_group_start = false;
                            if !cur.skip {
                                if skip_fallback > 0 {
                                    skip_fallback -= 1;
                                } else {
                                    flush_surrogate(&mut pending_high_surrogate, &mut out);
                                    out.push(' ');
                                }
                            }
                        }
                        i += 1;
                    }
                    b'_' => {
                        if let Some(cur) = stack.last_mut() {
                            cur.at_group_start = false;
                            if !cur.skip {
                                if skip_fallback > 0 {
                                    skip_fallback -= 1;
                                } else {
                                    flush_surrogate(&mut pending_high_surrogate, &mut out);
                                    out.push('-');
                                }
                            }
                        }
                        i += 1;
                    }
                    b'-' => {
                        i += 1;
                    }
                    b'\r' | b'\n' => {
                        if let Some(cur) = stack.last_mut() {
                            cur.at_group_start = false;
                            if !cur.skip {
                                flush_surrogate(&mut pending_high_surrogate, &mut out);
                                out.push('\n');
                            }
                        }
                        i += 1;
                    }
                    b'\'' => {
                        i += 1;
                        if i + 1 < bytes.len()
                            && let (Some(hi), Some(lo)) = (
                                char::from(bytes[i]).to_digit(16),
                                char::from(bytes[i + 1]).to_digit(16),
                            )
                        {
                            let byte_val = ((hi << 4) | lo) as u8;
                            if let Some(cur) = stack.last_mut() {
                                cur.at_group_start = false;
                                if !cur.skip {
                                    if skip_fallback > 0 {
                                        skip_fallback -= 1;
                                    } else {
                                        flush_surrogate(&mut pending_high_surrogate, &mut out);
                                        out.push(decode_windows_1252_byte(byte_val));
                                    }
                                }
                            }
                            i += 2;
                        }
                    }
                    c if c.is_ascii_alphabetic() => {
                        let word_start = i;
                        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                            i += 1;
                        }
                        let word = std::str::from_utf8(&bytes[word_start..i]).unwrap_or("");
                        let mut param: Option<i32> = None;
                        if i < bytes.len() && (bytes[i] == b'-' || bytes[i].is_ascii_digit()) {
                            let param_start = i;
                            if bytes[i] == b'-' {
                                i += 1;
                            }
                            while i < bytes.len() && bytes[i].is_ascii_digit() {
                                i += 1;
                            }
                            if let Ok(s) = std::str::from_utf8(&bytes[param_start..i]) {
                                param = s.parse::<i32>().ok();
                            }
                        }
                        if i < bytes.len() && bytes[i] == b' ' {
                            i += 1;
                        }

                        if let Some(cur) = stack.last_mut() {
                            if is_ignorable_destination(word) {
                                cur.skip = true;
                            }
                            cur.at_group_start = false;
                            if cur.skip {
                                continue;
                            }
                            match word {
                                "uc" => {
                                    if let Some(n) = param
                                        && n >= 0
                                    {
                                        cur.uc_skip = n as usize;
                                    }
                                }
                                "u" => {
                                    if let Some(n) = param {
                                        let code = if n < 0 {
                                            (n + 65536) as u32
                                        } else {
                                            n as u32
                                        };
                                        if let Ok(u16_code) = u16::try_from(code) {
                                            if (0xD800..=0xDBFF).contains(&u16_code) {
                                                flush_surrogate(&mut pending_high_surrogate, &mut out);
                                                pending_high_surrogate = Some(u16_code);
                                            } else if (0xDC00..=0xDFFF).contains(&u16_code) {
                                                if let Some(hi) = pending_high_surrogate.take() {
                                                    let combined = 0x10000
                                                        + ((u32::from(hi - 0xD800) << 10)
                                                            | u32::from(u16_code - 0xDC00));
                                                    if let Some(ch) = char::from_u32(combined) {
                                                        out.push(ch);
                                                    }
                                                }
                                            } else {
                                                flush_surrogate(&mut pending_high_surrogate, &mut out);
                                                if let Some(ch) = char::from_u32(u32::from(u16_code)) {
                                                    out.push(ch);
                                                }
                                            }
                                        } else if let Some(ch) = char::from_u32(code) {
                                            flush_surrogate(&mut pending_high_surrogate, &mut out);
                                            out.push(ch);
                                        }
                                        skip_fallback = cur.uc_skip;
                                    }
                                }
                                "par" | "line" | "row" => {
                                    flush_surrogate(&mut pending_high_surrogate, &mut out);
                                    out.push('\n');
                                    skip_fallback = 0;
                                }
                                "tab" | "cell" => {
                                    flush_surrogate(&mut pending_high_surrogate, &mut out);
                                    out.push('\t');
                                    skip_fallback = 0;
                                }
                                "emdash" => {
                                    flush_surrogate(&mut pending_high_surrogate, &mut out);
                                    out.push('—');
                                }
                                "endash" => {
                                    flush_surrogate(&mut pending_high_surrogate, &mut out);
                                    out.push('–');
                                }
                                "bullet" => {
                                    flush_surrogate(&mut pending_high_surrogate, &mut out);
                                    out.push('•');
                                }
                                "lquote" => {
                                    flush_surrogate(&mut pending_high_surrogate, &mut out);
                                    out.push('‘');
                                }
                                "rquote" => {
                                    flush_surrogate(&mut pending_high_surrogate, &mut out);
                                    out.push('’');
                                }
                                "ldblquote" => {
                                    flush_surrogate(&mut pending_high_surrogate, &mut out);
                                    out.push('“');
                                }
                                "rdblquote" => {
                                    flush_surrogate(&mut pending_high_surrogate, &mut out);
                                    out.push('”');
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {
                        if let Some(cur) = stack.last_mut() {
                            cur.at_group_start = false;
                        }
                        i += 1;
                    }
                }
            }
            b'\r' | b'\n' => {
                i += 1;
            }
            _ => {
                let text_len = rtf[i..]
                    .find(['\\', '{', '}', '\r', '\n'])
                    .unwrap_or(rtf.len() - i);
                let chunk = &rtf[i..i + text_len];
                if let Some(cur) = stack.last_mut() {
                    cur.at_group_start = false;
                    if !cur.skip {
                        for ch in chunk.chars() {
                            if skip_fallback > 0 {
                                skip_fallback -= 1;
                            } else {
                                flush_surrogate(&mut pending_high_surrogate, &mut out);
                                out.push(ch);
                            }
                        }
                    }
                }
                i += text_len;
            }
        }
    }

    flush_surrogate(&mut pending_high_surrogate, &mut out);
    out.trim_end_matches(['\r', '\n']).to_string()
}

fn parse_thread_spec(spec: &str) -> Option<(i32, String)> {
    let (kind_raw, id_raw) = spec.trim().split_once(':')?;
    let thread_type = kind_raw.trim().parse::<i32>().ok()?;
    let thread_id = id_raw.trim();
    if thread_id.is_empty() {
        return None;
    }
    Some((thread_type, thread_id.to_string()))
}

pub fn render_taskbar_badge_bgra(unread_count: i32) -> (Vec<u8>, u32, u32) {
    const SIZE: usize = 32;
    const SUB: usize = 4;
    let mut bgra = vec![0u8; SIZE * SIZE * 4];
    if unread_count <= 0 {
        return (bgra, SIZE as u32, SIZE as u32);
    }

    let center = (SIZE as f32) * 0.5;
    let outer_r = 15.0_f32;
    let inner_r = 13.5_f32;
    let sub_samples = (SUB * SUB) as f32;

    for y in 0..SIZE {
        for x in 0..SIZE {
            let mut sum_b = 0.0_f32;
            let mut sum_g = 0.0_f32;
            let mut sum_r = 0.0_f32;
            let mut sum_a = 0.0_f32;

            for sy in 0..SUB {
                for sx in 0..SUB {
                    let px = x as f32 + (sx as f32 + 0.5) / SUB as f32;
                    let py = y as f32 + (sy as f32 + 0.5) / SUB as f32;
                    let dx = px - center;
                    let dy = py - center;
                    let dist = (dx * dx + dy * dy).sqrt();
                    if dist <= inner_r {
                        sum_b += 42.0;
                        sum_g += 36.0;
                        sum_r += 229.0;
                        sum_a += 1.0;
                    } else if dist <= outer_r {
                        sum_b += 255.0;
                        sum_g += 255.0;
                        sum_r += 255.0;
                        sum_a += 1.0;
                    }
                }
            }

            let out_a = sum_a / sub_samples;
            if out_a <= 0.0 {
                continue;
            }
            let idx = (y * SIZE + x) * 4;
            bgra[idx] = (sum_b / sum_a).round().clamp(0.0, 255.0) as u8;
            bgra[idx + 1] = (sum_g / sum_a).round().clamp(0.0, 255.0) as u8;
            bgra[idx + 2] = (sum_r / sum_a).round().clamp(0.0, 255.0) as u8;
            bgra[idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }

    let label = if unread_count > 99 {
        "99+".to_string()
    } else {
        unread_count.to_string()
    };

    if label.len() <= 2 {
        let scale = 2usize;
        let glyph_w = 5 * scale;
        let glyph_h = 7 * scale;
        let gap = if label.len() > 1 { 2 } else { 0 };
        let total_w = label.len() * glyph_w + (label.len().saturating_sub(1)) * gap;
        let start_x = (SIZE - total_w) / 2;
        let start_y = (SIZE - glyph_h) / 2;

        for (ci, ch) in label.chars().enumerate() {
            let rows = badge_glyph_5x7(ch);
            let gx = start_x + ci * (glyph_w + gap);
            for (ry, row_bits) in rows.iter().enumerate() {
                for rx in 0..5usize {
                    if (row_bits >> (4 - rx)) & 1 == 0 {
                        continue;
                    }
                    for dy in 0..scale {
                        for dx in 0..scale {
                            set_badge_white_pixel(&mut bgra, SIZE, gx + rx * scale + dx, start_y + ry * scale + dy);
                        }
                    }
                }
            }
        }
    } else {
        let glyph_w = 6usize;
        let glyph_h = 10usize;
        let gap = 1usize;
        let total_w = 3 * glyph_w + 2 * gap;
        let start_x = (SIZE - total_w) / 2;
        let start_y = (SIZE - glyph_h) / 2;

        for (ci, ch) in label.chars().enumerate() {
            let rows = badge_glyph_6x10(ch);
            let gx = start_x + ci * (glyph_w + gap);
            for (ry, row_bits) in rows.iter().enumerate() {
                for rx in 0..glyph_w {
                    if (row_bits >> (glyph_w - 1 - rx)) & 1 != 0 {
                        set_badge_white_pixel(&mut bgra, SIZE, gx + rx, start_y + ry);
                    }
                }
            }
        }
    }

    (bgra, SIZE as u32, SIZE as u32)
}

fn set_badge_white_pixel(bgra: &mut [u8], size: usize, x: usize, y: usize) {
    if x < size && y < size {
        let idx = (y * size + x) * 4;
        bgra[idx] = 255;
        bgra[idx + 1] = 255;
        bgra[idx + 2] = 255;
        bgra[idx + 3] = 255;
    }
}

fn badge_glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        '+' => [0b00000, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0b00000],
        _ => [0; 7],
    }
}

fn badge_glyph_6x10(ch: char) -> [u8; 10] {
    match ch {
        '9' => [
            0b011110, 0b110011, 0b110011, 0b110011, 0b011111, 0b000011, 0b000011, 0b000110,
            0b111100, 0b000000,
        ],
        '+' => [
            0b000000, 0b000000, 0b001100, 0b001100, 0b111111, 0b111111, 0b001100, 0b001100,
            0b000000, 0b000000,
        ],
        _ => [0; 10],
    }
}

pub fn zip_folder_to_temp_file(dir: &Path) -> anyhow::Result<(PathBuf, usize, u64)> {
    let dir_meta = std::fs::symlink_metadata(dir)
        .map_err(|e| anyhow::anyhow!("Không truy cập được thư mục {}: {e}", dir.display()))?;
    if !dir.is_dir() || is_reparse_or_symlink(&dir_meta) {
        anyhow::bail!("Đường dẫn không phải thư mục hợp lệ: {}", dir.display());
    }

    let mut entries: Vec<(String, PathBuf, u16, u16)> = Vec::new();
    let mut total_raw_bytes: u64 = 0;
    collect_zip_files_recursive(dir, dir, &mut entries, &mut total_raw_bytes)?;
    if entries.is_empty() {
        anyhow::bail!("Thư mục trống, không có tệp hợp lệ để nén");
    }

    let folder_name = sanitize_zip_stem(
        dir.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("folder"),
    );
    let seq = ZIP_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let ts = format!("{}_{}", Utc::now().timestamp_millis(), seq);
    let zip_path = std::env::temp_dir().join(format!("{folder_name}_{ts}.zip"));

    let write_res = (|| -> anyhow::Result<(usize, u64)> {
        let file = std::fs::File::create(&zip_path)?;
        let mut writer = std::io::BufWriter::new(file);
        let mut central_records: Vec<ZipCdRecord> = Vec::with_capacity(entries.len());
        let mut offset: u32 = 0;

        for (rel_name, abs_path, dos_time, dos_date) in &entries {
            let raw = std::fs::read(abs_path)?;
            let raw_u32 = u32::try_from(raw.len())
                .map_err(|_| anyhow::anyhow!("Tệp quá lớn cho định dạng ZIP chuẩn"))?;

            let mut crc = Crc::new();
            crc.update(&raw);
            let crc32 = crc.sum();

            let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(&raw)?;
            let compressed = encoder.finish()?;
            let comp_u32 = u32::try_from(compressed.len())
                .map_err(|_| anyhow::anyhow!("Dữ liệu nén vượt quá giới hạn ZIP"))?;

            let name_bytes = rel_name.as_bytes();
            let name_len = u16::try_from(name_bytes.len())
                .map_err(|_| anyhow::anyhow!("Tên tệp trong ZIP quá dài"))?;

            let local_offset = offset;
            let mut lh = [0u8; 30];
            lh[0..4].copy_from_slice(&0x0403_4B50u32.to_le_bytes());
            lh[4..6].copy_from_slice(&20u16.to_le_bytes());
            lh[6..8].copy_from_slice(&0x0800u16.to_le_bytes());
            lh[8..10].copy_from_slice(&8u16.to_le_bytes());
            lh[10..12].copy_from_slice(&dos_time.to_le_bytes());
            lh[12..14].copy_from_slice(&dos_date.to_le_bytes());
            lh[14..18].copy_from_slice(&crc32.to_le_bytes());
            lh[18..22].copy_from_slice(&comp_u32.to_le_bytes());
            lh[22..26].copy_from_slice(&raw_u32.to_le_bytes());
            lh[26..28].copy_from_slice(&name_len.to_le_bytes());
            lh[28..30].copy_from_slice(&0u16.to_le_bytes());

            writer.write_all(&lh)?;
            writer.write_all(name_bytes)?;
            writer.write_all(&compressed)?;

            let entry_total = u32::try_from(30 + name_bytes.len() + compressed.len())
                .map_err(|_| anyhow::anyhow!("Kích thước tệp ZIP vượt quá giới hạn 4 GB"))?;
            offset = offset
                .checked_add(entry_total)
                .ok_or_else(|| anyhow::anyhow!("Kích thước tệp ZIP vượt quá giới hạn 4 GB"))?;

            central_records.push(ZipCdRecord {
                name_bytes: name_bytes.to_vec(),
                dos_time: *dos_time,
                dos_date: *dos_date,
                crc32,
                compressed_size: comp_u32,
                uncompressed_size: raw_u32,
                local_offset,
            });
        }

        let cd_offset = offset;
        let mut cd_size: u32 = 0;
        for rec in &central_records {
            let name_len = u16::try_from(rec.name_bytes.len())?;
            let mut ch = [0u8; 46];
            ch[0..4].copy_from_slice(&0x0201_4B50u32.to_le_bytes());
            ch[4..6].copy_from_slice(&20u16.to_le_bytes());
            ch[6..8].copy_from_slice(&20u16.to_le_bytes());
            ch[8..10].copy_from_slice(&0x0800u16.to_le_bytes());
            ch[10..12].copy_from_slice(&8u16.to_le_bytes());
            ch[12..14].copy_from_slice(&rec.dos_time.to_le_bytes());
            ch[14..16].copy_from_slice(&rec.dos_date.to_le_bytes());
            ch[16..20].copy_from_slice(&rec.crc32.to_le_bytes());
            ch[20..24].copy_from_slice(&rec.compressed_size.to_le_bytes());
            ch[24..28].copy_from_slice(&rec.uncompressed_size.to_le_bytes());
            ch[28..30].copy_from_slice(&name_len.to_le_bytes());
            ch[30..32].copy_from_slice(&0u16.to_le_bytes());
            ch[32..34].copy_from_slice(&0u16.to_le_bytes());
            ch[34..36].copy_from_slice(&0u16.to_le_bytes());
            ch[36..38].copy_from_slice(&0u16.to_le_bytes());
            ch[38..42].copy_from_slice(&0x20u32.to_le_bytes());
            ch[42..46].copy_from_slice(&rec.local_offset.to_le_bytes());

            writer.write_all(&ch)?;
            writer.write_all(&rec.name_bytes)?;

            let rec_len = u32::try_from(46 + rec.name_bytes.len())?;
            cd_size = cd_size
                .checked_add(rec_len)
                .ok_or_else(|| anyhow::anyhow!("Central Directory vượt giới hạn"))?;
        }

        let count_u16 = u16::try_from(central_records.len())?;
        let mut eocd = [0u8; 22];
        eocd[0..4].copy_from_slice(&0x0605_4B50u32.to_le_bytes());
        eocd[4..6].copy_from_slice(&0u16.to_le_bytes());
        eocd[6..8].copy_from_slice(&0u16.to_le_bytes());
        eocd[8..10].copy_from_slice(&count_u16.to_le_bytes());
        eocd[10..12].copy_from_slice(&count_u16.to_le_bytes());
        eocd[12..16].copy_from_slice(&cd_size.to_le_bytes());
        eocd[16..20].copy_from_slice(&cd_offset.to_le_bytes());
        eocd[20..22].copy_from_slice(&0u16.to_le_bytes());
        writer.write_all(&eocd)?;
        writer.flush()?;

        let zip_size = u64::from(cd_offset) + u64::from(cd_size) + 22;
        Ok((central_records.len(), zip_size))
    })();

    match write_res {
        Ok((count, zip_size)) => Ok((zip_path, count, zip_size)),
        Err(err) => {
            let _ = std::fs::remove_file(&zip_path);
            Err(err)
        }
    }
}

struct ZipCdRecord {
    name_bytes: Vec<u8>,
    dos_time: u16,
    dos_date: u16,
    crc32: u32,
    compressed_size: u32,
    uncompressed_size: u32,
    local_offset: u32,
}

fn is_reparse_or_symlink(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        if meta.file_type().is_symlink() {
            return true;
        }
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn sanitize_zip_stem(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || ch.is_control() {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    let trimmed = out.trim_matches([' ', '.']);
    if trimmed.is_empty() {
        "folder".to_string()
    } else {
        trimmed.to_string()
    }
}

fn system_time_to_dos(meta: &std::fs::Metadata) -> (u16, u16) {
    let Ok(mtime) = meta.modified() else {
        return (0, 0x0021);
    };
    let dt: chrono::DateTime<Local> = mtime.into();
    let year = dt.year().clamp(1980, 2107) as u16;
    let month = dt.month().clamp(1, 12) as u16;
    let day = dt.day().clamp(1, 31) as u16;
    let hour = dt.hour().min(23) as u16;
    let minute = dt.minute().min(59) as u16;
    let second = (dt.second().min(59) / 2) as u16;
    let dos_time = (hour << 11) | (minute << 5) | second;
    let dos_date = ((year - 1980) << 9) | (month << 5) | day;
    (dos_time, dos_date)
}

fn collect_zip_files_recursive(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(String, PathBuf, u16, u16)>,
    total_raw_bytes: &mut u64,
) -> anyhow::Result<()> {
    let mut children: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|res| res.ok().map(|e| e.path()))
        .collect();
    children.sort();

    for path in children {
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if is_reparse_or_symlink(&meta) {
            continue;
        }
        if meta.is_dir() {
            collect_zip_files_recursive(root, &path, out, total_raw_bytes)?;
            continue;
        }
        if !meta.is_file() {
            continue;
        }
        if out.len() >= MAX_ZIP_FILES {
            anyhow::bail!("Thư mục vượt quá giới hạn tối đa {MAX_ZIP_FILES} tệp");
        }
        let next_total = total_raw_bytes.saturating_add(meta.len());
        if next_total > MAX_ZIP_RAW_BYTES {
            anyhow::bail!("Tổng dung lượng thư mục vượt quá giới hạn 100 MB");
        }
        let rel = path.strip_prefix(root)?;
        let mut parts = Vec::new();
        for comp in rel.components() {
            if let std::path::Component::Normal(seg) = comp {
                parts.push(seg.to_string_lossy().into_owned());
            }
        }
        if parts.is_empty() {
            continue;
        }
        *total_raw_bytes = next_total;
        let (dos_time, dos_date) = system_time_to_dos(&meta);
        out.push((parts.join("/"), path, dos_time, dos_date));
    }
    Ok(())
}

struct ZipCdEntry {
    name: String,
    method: u16,
    compressed_size: usize,
    local_header_offset: usize,
}

fn parse_zip_central_directory(data: &[u8]) -> anyhow::Result<Vec<ZipCdEntry>> {
    if data.len() < 22 {
        anyhow::bail!("Tệp ZIP không hợp lệ");
    }
    let min_eocd = data.len().saturating_sub(22 + 65_535);
    let mut eocd_pos = None;
    let mut idx = data.len() - 22;
    loop {
        if data[idx..idx + 4] == [0x50, 0x4B, 0x05, 0x06] {
            let comment_len = u16::from_le_bytes([data[idx + 20], data[idx + 21]]) as usize;
            if idx + 22 + comment_len == data.len() {
                eocd_pos = Some(idx);
                break;
            }
        }
        if idx == min_eocd {
            break;
        }
        idx -= 1;
    }

    let eocd = eocd_pos.ok_or_else(|| anyhow::anyhow!("Không tìm thấy EOCD trong tệp ZIP"))?;
    let total_entries = u16::from_le_bytes([data[eocd + 10], data[eocd + 11]]) as usize;
    let cd_size = u32::from_le_bytes([
        data[eocd + 12],
        data[eocd + 13],
        data[eocd + 14],
        data[eocd + 15],
    ]) as usize;
    let cd_offset = u32::from_le_bytes([
        data[eocd + 16],
        data[eocd + 17],
        data[eocd + 18],
        data[eocd + 19],
    ]) as usize;

    let cd_end = cd_offset
        .checked_add(cd_size)
        .ok_or_else(|| anyhow::anyhow!("Central Directory vượt giới hạn"))?;
    if cd_end > eocd {
        anyhow::bail!("Central Directory không hợp lệ");
    }

    let mut cursor = cd_offset;
    let mut entries = Vec::with_capacity(total_entries.min(4096));
    for _ in 0..total_entries {
        if cursor + 46 > cd_end || data[cursor..cursor + 4] != [0x50, 0x4B, 0x01, 0x02] {
            anyhow::bail!("Header Central Directory không hợp lệ");
        }
        let method = u16::from_le_bytes([data[cursor + 10], data[cursor + 11]]);
        let compressed_size = u32::from_le_bytes([
            data[cursor + 20],
            data[cursor + 21],
            data[cursor + 22],
            data[cursor + 23],
        ]) as usize;
        let name_len = u16::from_le_bytes([data[cursor + 28], data[cursor + 29]]) as usize;
        let extra_len = u16::from_le_bytes([data[cursor + 30], data[cursor + 31]]) as usize;
        let comment_len = u16::from_le_bytes([data[cursor + 32], data[cursor + 33]]) as usize;
        let local_header_offset = u32::from_le_bytes([
            data[cursor + 42],
            data[cursor + 43],
            data[cursor + 44],
            data[cursor + 45],
        ]) as usize;

        let name_start = cursor + 46;
        let name_end = name_start + name_len;
        let next_cursor = name_end + extra_len + comment_len;
        if next_cursor > cd_end {
            anyhow::bail!("Mục Central Directory bị cắt cụt");
        }
        let name = String::from_utf8_lossy(&data[name_start..name_end]).replace('\\', "/");
        entries.push(ZipCdEntry {
            name,
            method,
            compressed_size,
            local_header_offset,
        });
        cursor = next_cursor;
    }

    Ok(entries)
}

fn read_zip_entry_bytes(data: &[u8], entry: &ZipCdEntry) -> anyhow::Result<Vec<u8>> {
    let lh = entry.local_header_offset;
    if lh + 30 > data.len() || data[lh..lh + 4] != [0x50, 0x4B, 0x03, 0x04] {
        anyhow::bail!("Local file header ZIP không hợp lệ cho {}", entry.name);
    }
    let name_len = u16::from_le_bytes([data[lh + 26], data[lh + 27]]) as usize;
    let extra_len = u16::from_le_bytes([data[lh + 28], data[lh + 29]]) as usize;
    let payload_start = lh
        .checked_add(30 + name_len + extra_len)
        .ok_or_else(|| anyhow::anyhow!("Offset dữ liệu ZIP không hợp lệ"))?;
    let payload_end = payload_start
        .checked_add(entry.compressed_size)
        .ok_or_else(|| anyhow::anyhow!("Kích thước mục ZIP không hợp lệ"))?;
    if payload_end > data.len() {
        anyhow::bail!("Dữ liệu mục ZIP bị cắt cụt cho {}", entry.name);
    }

    let slice = &data[payload_start..payload_end];
    match entry.method {
        0 => {
            if slice.len() > MAX_OFFICE_ENTRY_BYTES {
                anyhow::bail!("Mục XML vượt quá giới hạn dung lượng");
            }
            Ok(slice.to_vec())
        }
        8 => {
            let mut out = Vec::new();
            let decoder = DeflateDecoder::new(slice);
            decoder
                .take((MAX_OFFICE_ENTRY_BYTES + 1) as u64)
                .read_to_end(&mut out)?;
            if out.len() > MAX_OFFICE_ENTRY_BYTES {
                anyhow::bail!("Mục XML giải nén vượt quá giới hạn dung lượng");
            }
            Ok(out)
        }
        other => anyhow::bail!("Phương thức nén ZIP không hỗ trợ: {other}"),
    }
}

pub fn extract_office_document_preview(path: &Path) -> anyhow::Result<(String, String)> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        anyhow::bail!("Không tìm thấy tệp tài liệu: {}", path.display());
    }
    if meta.len() > MAX_OFFICE_ZIP_BYTES {
        anyhow::bail!("Tệp tài liệu vượt quá giới hạn 128 MB");
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let label = match ext.as_str() {
        "docx" => "Tài liệu Word (.docx)",
        "xlsx" => "Bảng tính Excel (.xlsx)",
        "pptx" => "Bản trình chiếu (.pptx)",
        _ => anyhow::bail!("Định dạng tài liệu Office không được hỗ trợ: .{ext}"),
    };

    let bytes = std::fs::read(path)?;
    let entries = parse_zip_central_directory(&bytes)?;

    let text = match ext.as_str() {
        "docx" => extract_docx_text(&bytes, &entries)?,
        "xlsx" => extract_xlsx_text(&bytes, &entries)?,
        "pptx" => extract_pptx_text(&bytes, &entries)?,
        _ => unreachable!(),
    };

    Ok((label.to_string(), cap_preview_utf8(text, MAX_OFFICE_PREVIEW_BYTES)))
}

fn cap_preview_utf8(mut text: String, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text;
    }
    let suffix = "\n… (đã cắt bớt)";
    let target = max_bytes.saturating_sub(suffix.len());
    let mut end = target.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    let trimmed_end = text.trim_end().len();
    text.truncate(trimmed_end);
    text.push_str(suffix);
    text
}

fn find_zip_entry<'a>(entries: &'a [ZipCdEntry], target_lower: &str) -> Option<&'a ZipCdEntry> {
    entries
        .iter()
        .find(|e| e.name.to_ascii_lowercase() == target_lower)
}

fn decode_xml_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after_amp = &rest[amp + 1..];
        if let Some(semi) = after_amp.find(';') {
            let entity = &after_amp[..semi];
            let decoded = match entity {
                "lt" => Some('<'),
                "gt" => Some('>'),
                "amp" => Some('&'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                "ndash" => Some('–'),
                "mdash" => Some('—'),
                "hellip" => Some('…'),
                _ => {
                    if let Some(hex) = entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
                        u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                    } else if let Some(dec) = entity.strip_prefix('#') {
                        dec.parse::<u32>().ok().and_then(char::from_u32)
                    } else {
                        None
                    }
                }
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after_amp[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

#[derive(Clone, Copy)]
enum XmlToken<'a> {
    Text(&'a str),
    Cdata(&'a str),
    Start { name: &'a str, raw_attrs: &'a str, self_closing: bool },
    End { name: &'a str },
}

fn tokenize_xml<'a>(xml: &'a str) -> Vec<XmlToken<'a>> {
    let mut tokens = Vec::new();
    let mut rest = xml;
    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            if !rest.is_empty() {
                tokens.push(XmlToken::Text(rest));
            }
            break;
        };
        if lt > 0 {
            tokens.push(XmlToken::Text(&rest[..lt]));
        }
        let after_lt = &rest[lt + 1..];
        if let Some(comment) = after_lt.strip_prefix("!--") {
            if let Some(end) = comment.find("-->") {
                rest = &comment[end + 3..];
            } else {
                break;
            }
            continue;
        }
        if let Some(cdata) = after_lt.strip_prefix("![CDATA[") {
            if let Some(end) = cdata.find("]]>") {
                tokens.push(XmlToken::Cdata(&cdata[..end]));
                rest = &cdata[end + 3..];
            } else {
                break;
            }
            continue;
        }
        let Some(gt) = after_lt.find('>') else {
            break;
        };
        let inner = after_lt[..gt].trim();
        rest = &after_lt[gt + 1..];

        if inner.starts_with('?') || inner.starts_with('!') {
            continue;
        }
        if let Some(end_name) = inner.strip_prefix('/') {
            let name = end_name.split_whitespace().next().unwrap_or("");
            if !name.is_empty() {
                tokens.push(XmlToken::End { name });
            }
            continue;
        }
        let (clean_inner, self_closing) = match inner.strip_suffix('/') {
            Some(s) => (s.trim_end(), true),
            None => (inner, false),
        };
        let split_idx = clean_inner
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(clean_inner.len());
        let name = &clean_inner[..split_idx];
        let raw_attrs = clean_inner[split_idx..].trim();
        if !name.is_empty() {
            tokens.push(XmlToken::Start {
                name,
                raw_attrs,
                self_closing,
            });
        }
    }
    tokens
}

fn xml_attr_value<'a>(raw_attrs: &'a str, target_name: &str) -> Option<&'a str> {
    let mut s = raw_attrs.trim_start();
    while !s.is_empty() {
        let eq = s.find('=')?;
        let key = s[..eq].trim();
        let after_eq = s[eq + 1..].trim_start();
        let quote = after_eq.chars().next()?;
        if quote != '"' && quote != '\'' {
            let next_space = after_eq
                .find(|c: char| c.is_ascii_whitespace())
                .unwrap_or(after_eq.len());
            let val = &after_eq[..next_space];
            if key == target_name {
                return Some(val);
            }
            s = after_eq[next_space..].trim_start();
            continue;
        }
        let val_start = quote.len_utf8();
        let rest_after_quote = &after_eq[val_start..];
        let val_end = rest_after_quote.find(quote)?;
        let val = &rest_after_quote[..val_end];
        if key == target_name {
            return Some(val);
        }
        s = rest_after_quote[val_end + quote.len_utf8()..].trim_start();
    }
    None
}

fn xml_local_name(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, local)| local)
}

fn extract_docx_text(bytes: &[u8], entries: &[ZipCdEntry]) -> anyhow::Result<String> {
    let doc_entry = find_zip_entry(entries, "word/document.xml")
        .ok_or_else(|| anyhow::anyhow!("Thiếu word/document.xml trong tệp .docx"))?;
    let xml_bytes = read_zip_entry_bytes(bytes, doc_entry)?;
    let xml = String::from_utf8_lossy(&xml_bytes);

    let mut out = String::new();
    let mut in_text = false;
    for tok in tokenize_xml(&xml) {
        match tok {
            XmlToken::Start { name, self_closing, .. } => {
                let local = xml_local_name(name);
                match local {
                    "t" if !self_closing => in_text = true,
                    "tab" => out.push('\t'),
                    "br" | "cr" => out.push('\n'),
                    _ => {}
                }
            }
            XmlToken::End { name } => {
                let local = xml_local_name(name);
                match local {
                    "t" => in_text = false,
                    "p" => {
                        if !out.is_empty() && !out.ends_with('\n') {
                            out.push('\n');
                        }
                    }
                    "tc"
                        if !out.is_empty() && !out.ends_with('\t') && !out.ends_with('\n') =>
                    {
                        out.push('\t');
                    }
                    _ => {}
                }
            }
            XmlToken::Text(t) if in_text => out.push_str(&decode_xml_entities(t)),
            XmlToken::Cdata(t) if in_text => out.push_str(t),
            _ => {}
        }
    }
    Ok(out.trim_end().to_string())
}

fn parse_xlsx_col_index(cell_ref: &str) -> Option<usize> {
    let mut col: usize = 0;
    let mut any = false;
    for b in cell_ref.bytes() {
        if b.is_ascii_alphabetic() {
            any = true;
            let upper = b.to_ascii_uppercase();
            col = col.checked_mul(26)?.checked_add(usize::from(upper - b'A') + 1)?;
        } else {
            break;
        }
    }
    any.then(|| col.saturating_sub(1))
}

fn parse_xlsx_shared_strings(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_si = false;
    let mut in_t = false;
    let mut in_rph = false;
    let mut current = String::new();

    for tok in tokenize_xml(xml) {
        match tok {
            XmlToken::Start { name, self_closing, .. } => match xml_local_name(name) {
                "si" if !self_closing => {
                    in_si = true;
                    current.clear();
                }
                "si" => out.push(String::new()),
                "rPh" if !self_closing => in_rph = true,
                "t" if in_si && !in_rph && !self_closing => in_t = true,
                _ => {}
            },
            XmlToken::End { name } => match xml_local_name(name) {
                "si" => {
                    if in_si {
                        out.push(std::mem::take(&mut current));
                        in_si = false;
                        in_t = false;
                        in_rph = false;
                    }
                }
                "rPh" => in_rph = false,
                "t" => in_t = false,
                _ => {}
            },
            XmlToken::Text(t) if in_si && in_t && !in_rph => {
                current.push_str(&decode_xml_entities(t));
            }
            XmlToken::Cdata(t) if in_si && in_t && !in_rph => current.push_str(t),
            _ => {}
        }
    }
    out
}

fn parse_xlsx_sheet_names(bytes: &[u8], entries: &[ZipCdEntry]) -> Vec<String> {
    let Some(wb) = find_zip_entry(entries, "xl/workbook.xml") else {
        return Vec::new();
    };
    let Ok(wb_bytes) = read_zip_entry_bytes(bytes, wb) else {
        return Vec::new();
    };
    let xml = String::from_utf8_lossy(&wb_bytes);
    let mut names = Vec::new();
    for tok in tokenize_xml(&xml) {
        if let XmlToken::Start { name, raw_attrs, .. } = tok
            && xml_local_name(name) == "sheet"
            && let Some(sheet_name) = xml_attr_value(raw_attrs, "name")
        {
            names.push(decode_xml_entities(sheet_name));
        }
    }
    names
}

fn extract_xlsx_text(bytes: &[u8], entries: &[ZipCdEntry]) -> anyhow::Result<String> {
    let shared_strings = match find_zip_entry(entries, "xl/sharedstrings.xml") {
        Some(entry) => {
            let xml_bytes = read_zip_entry_bytes(bytes, entry)?;
            parse_xlsx_shared_strings(&String::from_utf8_lossy(&xml_bytes))
        }
        None => Vec::new(),
    };

    let mut sheets: Vec<(u32, &ZipCdEntry)> = entries
        .iter()
        .filter_map(|e| {
            let lower = e.name.to_ascii_lowercase();
            let num_str = lower
                .strip_prefix("xl/worksheets/sheet")?
                .strip_suffix(".xml")?;
            let num = num_str.parse::<u32>().ok()?;
            Some((num, e))
        })
        .collect();
    sheets.sort_by_key(|(num, _)| *num);

    if sheets.is_empty() {
        anyhow::bail!("Không tìm thấy trang tính trong tệp .xlsx");
    }

    let wb_names = parse_xlsx_sheet_names(bytes, entries);
    let mut output_sections = Vec::new();

    for (idx, (sheet_num, entry)) in sheets.iter().enumerate() {
        let xml_bytes = read_zip_entry_bytes(bytes, entry)?;
        let xml = String::from_utf8_lossy(&xml_bytes);

        let mut rows: Vec<String> = Vec::new();
        let mut row_cells: Vec<String> = Vec::new();
        let mut in_row = false;
        let mut in_cell = false;
        let mut cell_type = String::new();
        let mut cell_col: Option<usize> = None;
        let mut in_v = false;
        let mut in_is = false;
        let mut in_t = false;
        let mut val_buf = String::new();

        for tok in tokenize_xml(&xml) {
            match tok {
                XmlToken::Start {
                    name,
                    raw_attrs,
                    self_closing,
                } => match xml_local_name(name) {
                    "row" if !self_closing => {
                        in_row = true;
                        row_cells.clear();
                    }
                    "c" if in_row && !self_closing => {
                        in_cell = true;
                        cell_type = xml_attr_value(raw_attrs, "t")
                            .unwrap_or("")
                            .to_string();
                        cell_col = xml_attr_value(raw_attrs, "r").and_then(parse_xlsx_col_index);
                        val_buf.clear();
                        in_v = false;
                        in_is = false;
                        in_t = false;
                    }
                    "v" if in_cell && !self_closing => in_v = true,
                    "is" if in_cell && !self_closing => in_is = true,
                    "t" if in_cell && in_is && !self_closing => in_t = true,
                    _ => {}
                },
                XmlToken::End { name } => match xml_local_name(name) {
                    "v" => in_v = false,
                    "t" => in_t = false,
                    "is" => in_is = false,
                    "c" if in_cell => {
                        let resolved = match cell_type.as_str() {
                            "s" => val_buf
                                .trim()
                                .parse::<usize>()
                                .ok()
                                .and_then(|i| shared_strings.get(i))
                                .cloned()
                                .unwrap_or_default(),
                            "b" => match val_buf.trim() {
                                "1" => "TRUE".to_string(),
                                "0" => "FALSE".to_string(),
                                _ => val_buf.clone(),
                            },
                            _ => val_buf.clone(),
                        };
                        if let Some(target_col) = cell_col {
                            let gap = target_col.saturating_sub(row_cells.len()).min(32);
                            for _ in 0..gap {
                                row_cells.push(String::new());
                            }
                            if target_col < row_cells.len() {
                                row_cells[target_col] = resolved;
                            } else {
                                row_cells.push(resolved);
                            }
                        } else {
                            row_cells.push(resolved);
                        }
                        in_cell = false;
                        in_v = false;
                        in_is = false;
                        in_t = false;
                    }
                    "row" if in_row => {
                        while row_cells.last().is_some_and(|c| c.is_empty()) {
                            row_cells.pop();
                        }
                        if !row_cells.is_empty() {
                            rows.push(row_cells.join("\t"));
                        }
                        in_row = false;
                    }
                    _ => {}
                },
                XmlToken::Text(t) if in_cell && (in_v || (in_is && in_t)) => {
                    val_buf.push_str(&decode_xml_entities(t));
                }
                XmlToken::Cdata(t) if in_cell && (in_v || (in_is && in_t)) => {
                    val_buf.push_str(t);
                }
                _ => {}
            }
        }

        let sheet_title = wb_names
            .get(idx)
            .filter(|n| !n.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| format!("Sheet {sheet_num}"));

        if !rows.is_empty() {
            output_sections.push(format!("[{sheet_title}]\n{}", rows.join("\n")));
        }
    }

    Ok(output_sections.join("\n\n"))
}

fn extract_pptx_text(bytes: &[u8], entries: &[ZipCdEntry]) -> anyhow::Result<String> {
    let mut slides: Vec<(u32, &ZipCdEntry)> = entries
        .iter()
        .filter_map(|e| {
            let lower = e.name.to_ascii_lowercase();
            let num_str = lower
                .strip_prefix("ppt/slides/slide")?
                .strip_suffix(".xml")?;
            let num = num_str.parse::<u32>().ok()?;
            Some((num, e))
        })
        .collect();
    slides.sort_by_key(|(num, _)| *num);

    if slides.is_empty() {
        anyhow::bail!("Không tìm thấy trang trình chiếu trong tệp .pptx");
    }

    let mut sections = Vec::with_capacity(slides.len());
    for (slide_num, entry) in slides {
        let xml_bytes = read_zip_entry_bytes(bytes, entry)?;
        let xml = String::from_utf8_lossy(&xml_bytes);
        let mut slide_text = String::new();
        let mut in_text = false;

        for tok in tokenize_xml(&xml) {
            match tok {
                XmlToken::Start { name, self_closing, .. } => {
                    match xml_local_name(name) {
                        "t" if !self_closing => in_text = true,
                        "br" => slide_text.push('\n'),
                        _ => {}
                    }
                }
                XmlToken::End { name } => match xml_local_name(name) {
                    "t" => in_text = false,
                    "p" => {
                        if !slide_text.is_empty() && !slide_text.ends_with('\n') {
                            slide_text.push('\n');
                        }
                    }
                    "tc"
                        if !slide_text.is_empty()
                            && !slide_text.ends_with('\t')
                            && !slide_text.ends_with('\n') =>
                    {
                        slide_text.push('\t');
                    }
                    _ => {}
                },
                XmlToken::Text(t) if in_text => slide_text.push_str(&decode_xml_entities(t)),
                XmlToken::Cdata(t) if in_text => slide_text.push_str(t),
                _ => {}
            }
        }

        let trimmed = slide_text.trim();
        if trimmed.is_empty() {
            sections.push(format!("[Trang {slide_num}]"));
        } else {
            sections.push(format!("[Trang {slide_num}]\n{trimmed}"));
        }
    }

    Ok(sections.join("\n\n"))
}

pub fn parse_cf_html_to_rich_text(raw: &str) -> Option<(String, Vec<OutgoingStyle>)> {
    if raw.trim().is_empty() {
        return None;
    }
    let fragment = extract_cf_html_fragment(raw);

    #[derive(Clone, Copy, Default)]
    struct StyleMask([bool; 4]); // [bold, italic, underline, strike]

    struct OpenTag {
        name: String,
        mask: StyleMask,
    }

    let mut active_counts = [0usize; 4];
    let mut active_starts = [0usize; 4];
    let mut stack: Vec<OpenTag> = Vec::new();
    let mut out = String::new();
    let mut utf16_len: usize = 0;
    let mut spans: Vec<OutgoingStyle> = Vec::new();
    let mut skip_depth: usize = 0;

    let style_kinds = [
        TextStyle::Bold,
        TextStyle::Italic,
        TextStyle::Underline,
        TextStyle::StrikeThrough,
    ];

    let apply_mask = |mask: StyleMask,
                      counts: &mut [usize; 4],
                      starts: &mut [usize; 4],
                      cur_u16: usize| {
        for i in 0..4 {
            if mask.0[i] {
                if counts[i] == 0 {
                    starts[i] = cur_u16;
                }
                counts[i] += 1;
            }
        }
    };

    let release_mask = |mask: StyleMask,
                        counts: &mut [usize; 4],
                        starts: &[usize; 4],
                        cur_u16: usize,
                        spans: &mut Vec<OutgoingStyle>| {
        for i in 0..4 {
            if mask.0[i] && counts[i] > 0 {
                counts[i] -= 1;
                if counts[i] == 0 && cur_u16 > starts[i] {
                    spans.push(OutgoingStyle {
                        start: starts[i],
                        len: cur_u16 - starts[i],
                        style: style_kinds[i],
                    });
                }
            }
        }
    };

    let push_newline = |out: &mut String, utf16_len: &mut usize| {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
            *utf16_len += 1;
        }
    };

    let mut rest = fragment;
    while !rest.is_empty() {
        if let Some(lt) = rest.find('<') {
            if lt > 0 {
                if skip_depth == 0 {
                    append_html_text(&rest[..lt], &mut out, &mut utf16_len);
                }
                rest = &rest[lt..];
                continue;
            }

            if let Some(comment) = rest.strip_prefix("<!--") {
                if let Some(end) = comment.find("-->") {
                    rest = &comment[end + 3..];
                } else {
                    break;
                }
                continue;
            }

            let Some(gt) = rest.find('>') else {
                break;
            };
            let tag_inner = rest[1..gt].trim();
            rest = &rest[gt + 1..];

            if tag_inner.starts_with('!') || tag_inner.starts_with('?') {
                continue;
            }

            if let Some(end_raw) = tag_inner.strip_prefix('/') {
                let tag_name = end_raw
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if matches!(tag_name.as_str(), "style" | "script" | "head" | "title") {
                    skip_depth = skip_depth.saturating_sub(1);
                    continue;
                }
                if skip_depth == 0 && matches!(tag_name.as_str(), "p" | "div" | "li" | "tr" | "blockquote" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
                    push_newline(&mut out, &mut utf16_len);
                }
                if let Some(pos) = stack.iter().rposition(|t| t.name == tag_name) {
                    while stack.len() > pos {
                        if let Some(popped) = stack.pop() {
                            release_mask(
                                popped.mask,
                                &mut active_counts,
                                &active_starts,
                                utf16_len,
                                &mut spans,
                            );
                        }
                    }
                }
                continue;
            }

            let (clean_tag, self_closing) = match tag_inner.strip_suffix('/') {
                Some(s) => (s.trim_end(), true),
                None => (tag_inner, false),
            };
            let split_idx = clean_tag
                .find(|c: char| c.is_ascii_whitespace())
                .unwrap_or(clean_tag.len());
            let tag_name = clean_tag[..split_idx].to_ascii_lowercase();
            let raw_attrs = clean_tag[split_idx..].trim();

            if matches!(tag_name.as_str(), "style" | "script" | "head" | "title") {
                if !self_closing {
                    skip_depth += 1;
                }
                continue;
            }
            if tag_name == "br" {
                if skip_depth == 0 {
                    out.push('\n');
                    utf16_len += 1;
                }
                continue;
            }
            if self_closing || matches!(tag_name.as_str(), "hr" | "img" | "meta" | "link" | "input") {
                continue;
            }

            let mut mask = StyleMask::default();
            match tag_name.as_str() {
                "b" | "strong" => mask.0[0] = true,
                "i" | "em" => mask.0[1] = true,
                "u" | "ins" => mask.0[2] = true,
                "s" | "strike" | "del" => mask.0[3] = true,
                _ => {}
            }
            if let Some(css) = xml_attr_value(raw_attrs, "style") {
                parse_inline_css_style(css, &mut mask.0);
            }
            apply_mask(mask, &mut active_counts, &mut active_starts, utf16_len);
            stack.push(OpenTag {
                name: tag_name,
                mask,
            });
        } else {
            if skip_depth == 0 {
                append_html_text(rest, &mut out, &mut utf16_len);
            }
            break;
        }
    }

    while let Some(popped) = stack.pop() {
        release_mask(
            popped.mask,
            &mut active_counts,
            &active_starts,
            utf16_len,
            &mut spans,
        );
    }

    let trimmed_end = out.trim_end_matches(['\n', '\r']).len();
    out.truncate(trimmed_end);
    let final_u16_len = out.encode_utf16().count();

    if out.trim().is_empty() && spans.is_empty() {
        return None;
    }

    let normalized_spans = normalize_outgoing_styles(spans, final_u16_len);
    Some((out, normalized_spans))
}

fn extract_cf_html_fragment(raw: &str) -> &str {
    let header_end = raw.find('<').unwrap_or(raw.len());
    let header = &raw[..header_end];
    let mut start_frag: Option<usize> = None;
    let mut end_frag: Option<usize> = None;
    let mut start_html: Option<usize> = None;
    let mut end_html: Option<usize> = None;

    for line in header.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if key.eq_ignore_ascii_case("StartFragment") {
                start_frag = val.parse::<usize>().ok();
            } else if key.eq_ignore_ascii_case("EndFragment") {
                end_frag = val.parse::<usize>().ok();
            } else if key.eq_ignore_ascii_case("StartHTML") {
                start_html = val.parse::<usize>().ok();
            } else if key.eq_ignore_ascii_case("EndHTML") {
                end_html = val.parse::<usize>().ok();
            }
        }
    }

    if let (Some(s), Some(e)) = (start_frag, end_frag)
        && s <= e
        && e <= raw.len()
        && raw.is_char_boundary(s)
        && raw.is_char_boundary(e)
    {
        return &raw[s..e];
    }

    if let Some(sf) = raw.find("<!--StartFragment-->") {
        let after = sf + "<!--StartFragment-->".len();
        if let Some(ef_rel) = raw[after..].find("<!--EndFragment-->") {
            return &raw[after..after + ef_rel];
        }
    }

    if let (Some(s), Some(e)) = (start_html, end_html)
        && s <= e
        && e <= raw.len()
        && raw.is_char_boundary(s)
        && raw.is_char_boundary(e)
    {
        return &raw[s..e];
    }

    raw
}

pub fn build_cf_html_clipboard_payload(html_fragment: &str) -> Vec<u8> {
    const DUMMY_HEADER: &str = "Version:0.9\r\nStartHTML:0000000000\r\nEndHTML:0000000000\r\nStartFragment:0000000000\r\nEndFragment:0000000000\r\n";
    const HTML_HEAD: &str = "<html><body><!--StartFragment-->";
    const HTML_TAIL: &str = "<!--EndFragment--></body></html>";

    let start_html = DUMMY_HEADER.len();
    let start_fragment = start_html + HTML_HEAD.len();
    let end_fragment = start_fragment + html_fragment.len();
    let end_html = end_fragment + HTML_TAIL.len();

    format!(
        "Version:0.9\r\nStartHTML:{start_html:010}\r\nEndHTML:{end_html:010}\r\nStartFragment:{start_fragment:010}\r\nEndFragment:{end_fragment:010}\r\n{HTML_HEAD}{html_fragment}{HTML_TAIL}"
    )
    .into_bytes()
}

pub fn build_rtf_from_plain_text(plain_text: &str) -> Vec<u8> {
    let mut out = String::with_capacity(plain_text.len() + 64);
    out.push_str(r"{\rtf1\ansi\ansicpg1252\deff0\uc1\pard ");
    let mut chars = plain_text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str(r"\par ");
            }
            '\n' => out.push_str(r"\par "),
            '\t' => out.push_str(r"\tab "),
            '\\' => out.push_str(r"\\"),
            '{' => out.push_str(r"\{"),
            '}' => out.push_str(r"\}"),
            ' '..='~' => out.push(ch),
            _ => {
                let mut utf16 = [0u16; 2];
                for unit in ch.encode_utf16(&mut utf16) {
                    let signed = *unit as i16;
                    out.push_str(&format!(r"\u{signed}?"));
                }
            }
        }
    }
    out.push('}');
    out.into_bytes()
}

fn append_html_text(chunk: &str, out: &mut String, utf16_len: &mut usize) {
    let decoded = decode_xml_entities(chunk);
    let mut prev_space = out.is_empty() || out.ends_with([' ', '\n', '\t']);
    for ch in decoded.chars() {
        if matches!(ch, ' ' | '\t' | '\r' | '\n') {
            if !prev_space {
                out.push(' ');
                *utf16_len += 1;
                prev_space = true;
            }
        } else {
            out.push(ch);
            *utf16_len += ch.len_utf16();
            prev_space = false;
        }
    }
}

fn parse_inline_css_style(css: &str, flags: &mut [bool; 4]) {
    for decl in css.split(';') {
        let Some((prop, val)) = decl.split_once(':') else {
            continue;
        };
        let prop_l = prop.trim().to_ascii_lowercase();
        let val_l = val.trim().to_ascii_lowercase();
        match prop_l.as_str() {
            "font-weight" => {
                if val_l.contains("bold")
                    || val_l
                        .split_whitespace()
                        .next()
                        .and_then(|v| v.parse::<u16>().ok())
                        .is_some_and(|w| w >= 600)
                {
                    flags[0] = true;
                }
            }
            "font-style" => {
                if val_l.contains("italic") || val_l.contains("oblique") {
                    flags[1] = true;
                }
            }
            "text-decoration" | "text-decoration-line" => {
                if val_l.contains("underline") {
                    flags[2] = true;
                }
                if val_l.contains("line-through") {
                    flags[3] = true;
                }
            }
            _ => {}
        }
    }
}

fn style_sort_rank(style: TextStyle) -> u8 {
    match style {
        TextStyle::Bold => 0,
        TextStyle::Italic => 1,
        TextStyle::Underline => 2,
        TextStyle::StrikeThrough => 3,
        _ => 4,
    }
}

fn normalize_outgoing_styles(raw: Vec<OutgoingStyle>, max_u16: usize) -> Vec<OutgoingStyle> {
    let mut clamped: Vec<OutgoingStyle> = raw
        .into_iter()
        .filter_map(|s| {
            if s.start >= max_u16 || s.len == 0 {
                return None;
            }
            let end = s.start.saturating_add(s.len).min(max_u16);
            (end > s.start).then_some(OutgoingStyle {
                start: s.start,
                len: end - s.start,
                style: s.style,
            })
        })
        .collect();

    clamped.sort_by_key(|s| (style_sort_rank(s.style), s.start, s.len));

    let mut merged: Vec<OutgoingStyle> = Vec::with_capacity(clamped.len());
    for item in clamped {
        if let Some(last) = merged.last_mut()
            && last.style == item.style
            && last.start + last.len >= item.start
        {
            let new_end = (last.start + last.len).max(item.start + item.len);
            last.len = new_end - last.start;
            continue;
        }
        merged.push(item);
    }

    merged.sort_by_key(|s| (s.start, style_sort_rank(s.style)));
    merged
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn normalize_proxy_url(raw: &str, default_scheme: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let host = rest.trim();
        if host.is_empty() {
            return None;
        }
        let scheme_lower = scheme.to_ascii_lowercase();
        let normalized_scheme = match scheme_lower.as_str() {
            "socks" | "socks5" => "socks5",
            "socks5h" => "socks5h",
            "http" => "http",
            "https" => "https",
            _ => return None,
        };
        return Some(format!("{normalized_scheme}://{host}"));
    }
    Some(format!("{default_scheme}://{trimmed}"))
}

pub fn parse_winhttp_proxy_list(raw: &str, is_https_target: bool) -> Option<String> {
    let mut http_proxy: Option<String> = None;
    let mut https_proxy: Option<String> = None;
    let mut socks_proxy: Option<String> = None;
    let mut generic_proxy: Option<String> = None;

    for entry in raw.split(';') {
        let trimmed = entry.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("direct") {
            continue;
        }
        if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "socks ") {
            if socks_proxy.is_none() {
                socks_proxy = normalize_proxy_url(rest, "socks5");
            }
            continue;
        }
        if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "socks5 ") {
            if socks_proxy.is_none() {
                socks_proxy = normalize_proxy_url(rest, "socks5");
            }
            continue;
        }
        let tokens: Vec<&str> = if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "proxy ") {
            vec![rest.trim()]
        } else {
            trimmed.split_whitespace().collect()
        };

        for token in tokens {
            if token.is_empty() || token.eq_ignore_ascii_case("direct") {
                continue;
            }
            if let Some((proto_raw, addr_raw)) = token.split_once('=') {
                let proto = proto_raw.trim().to_ascii_lowercase();
                let addr = addr_raw.trim();
                match proto.as_str() {
                    "http" if http_proxy.is_none() => {
                        http_proxy = normalize_proxy_url(addr, "http");
                    }
                    "https" if https_proxy.is_none() => {
                        https_proxy = normalize_proxy_url(addr, "http");
                    }
                    "socks" | "socks5" if socks_proxy.is_none() => {
                        socks_proxy = normalize_proxy_url(addr, "socks5");
                    }
                    "socks5h" if socks_proxy.is_none() => {
                        socks_proxy = normalize_proxy_url(addr, "socks5h");
                    }
                    _ => {}
                }
            } else if strip_prefix_ignore_ascii_case(token, "socks://").is_some()
                || strip_prefix_ignore_ascii_case(token, "socks5://").is_some()
                || strip_prefix_ignore_ascii_case(token, "socks5h://").is_some()
            {
                if socks_proxy.is_none() {
                    socks_proxy = normalize_proxy_url(token, "socks5");
                }
            } else if strip_prefix_ignore_ascii_case(token, "https://").is_some() {
                if https_proxy.is_none() {
                    https_proxy = normalize_proxy_url(token, "https");
                }
                if generic_proxy.is_none() {
                    generic_proxy = normalize_proxy_url(token, "https");
                }
            } else if generic_proxy.is_none() {
                generic_proxy = normalize_proxy_url(token, "http");
            }
        }
    }

    if is_https_target {
        https_proxy.or(generic_proxy).or(socks_proxy)
    } else {
        http_proxy.or(generic_proxy).or(socks_proxy)
    }
}

pub fn looks_like_tabular_clipboard_text(plain: &str, cf_html: Option<&str>) -> bool {
    let has_tab_cells = !plain.trim().is_empty()
        && plain.lines().any(|line| line.split('\t').count() >= 2);
    if has_tab_cells {
        return true;
    }
    cf_html.is_some_and(|html| {
        let lower = html.to_ascii_lowercase();
        lower.contains("<table") || lower.contains("<td")
    })
}

pub fn rotate_log_if_oversized(log_path: &Path, max_bytes: u64) {
    let Ok(meta) = std::fs::metadata(log_path) else {
        return;
    };
    if !meta.is_file() || meta.len() <= max_bytes {
        return;
    }
    let Some(file_name) = log_path.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    let rotated_name = if file_name.ends_with(".log") {
        format!("{file_name}.1")
    } else {
        format!("{file_name}.log.1")
    };
    let rotated_path = log_path.with_file_name(rotated_name);
    let _ = std::fs::remove_file(&rotated_path);
    let _ = std::fs::rename(log_path, &rotated_path);
}

pub fn prepare_named_temp_file_for_shell(
    src_path: &Path,
    display_filename: &str,
) -> anyhow::Result<PathBuf> {
    if !src_path.is_file() {
        anyhow::bail!("Không tìm thấy tệp nguồn {}", src_path.display());
    }
    let trimmed = display_filename.trim();
    let src_name = src_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("tep");
    let chosen_raw = if !trimmed.is_empty() {
        trimmed
    } else {
        src_name
    };
    let mut sanitized: String = chosen_raw
        .chars()
        .map(|ch| match ch {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\0'..='\x1f' => '_',
            _ => ch,
        })
        .collect();
    sanitized = sanitized.trim_matches(|c: char| c == '.' || c.is_whitespace()).to_string();
    if sanitized.is_empty() {
        sanitized = "tep".to_string();
    }
    if Path::new(&sanitized).extension().is_none()
        && let Some(ext) = src_path.extension().and_then(|e| e.to_str()).filter(|e| !e.is_empty())
    {
        sanitized.push('.');
        sanitized.push_str(ext);
    }

    // Simple FNV-1a 64-bit hash over canonical source path string to avoid name collisions.
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in src_path.to_string_lossy().as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let dir = std::env::temp_dir().join("ZaloRustOpen");
    std::fs::create_dir_all(&dir)?;
    let out_path = dir.join(format!("{hash:016x}_{sanitized}"));
    let src_meta = std::fs::metadata(src_path)?;
    let need_copy = match std::fs::metadata(&out_path) {
        Ok(dst_meta) => dst_meta.len() != src_meta.len(),
        Err(_) => true,
    };
    if need_copy {
        std::fs::copy(src_path, &out_path)?;
    }
    Ok(out_path)
}

/// Rotates a packed RGBA8 image clockwise by `0`, `90`, `180`, or `270` degrees.
pub fn rotate_rgba(width: u32, height: u32, rgba: Vec<u8>, rotation_deg: u16) -> (u32, u32, Vec<u8>) {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || rgba.len() < w.saturating_mul(h).saturating_mul(4) {
        return (width, height, rgba);
    }
    match rotation_deg {
        90 => {
            let mut out = vec![0u8; w * h * 4];
            for y in 0..h {
                let dx = h - 1 - y;
                for x in 0..w {
                    let src = (y * w + x) * 4;
                    let dst = (x * h + dx) * 4;
                    out[dst..dst + 4].copy_from_slice(&rgba[src..src + 4]);
                }
            }
            (height, width, out)
        }
        180 => {
            let mut out = vec![0u8; w * h * 4];
            for y in 0..h {
                let dy = h - 1 - y;
                for x in 0..w {
                    let src = (y * w + x) * 4;
                    let dst = (dy * w + (w - 1 - x)) * 4;
                    out[dst..dst + 4].copy_from_slice(&rgba[src..src + 4]);
                }
            }
            (width, height, out)
        }
        270 => {
            let mut out = vec![0u8; w * h * 4];
            for y in 0..h {
                for x in 0..w {
                    let src = (y * w + x) * 4;
                    let dst = ((w - 1 - x) * h + y) * 4;
                    out[dst..dst + 4].copy_from_slice(&rgba[src..src + 4]);
                }
            }
            (height, width, out)
        }
        _ => (width, height, rgba),
    }
}

/// Computes aspect-preserving even dimensions that fit within `max_w x max_h`.
pub fn fit_voip_encode_dimensions(src_w: u32, src_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let limit_w = (max_w & !1).max(2);
    let limit_h = (max_h & !1).max(2);
    if src_w < 2 || src_h < 2 {
        return (
            (src_w.clamp(2, limit_w) & !1).max(2),
            (src_h.clamp(2, limit_h) & !1).max(2),
        );
    }
    if src_w <= limit_w && src_h <= limit_h {
        return ((src_w & !1).max(2), (src_h & !1).max(2));
    }

    let scale = (f64::from(limit_w) / f64::from(src_w))
        .min(f64::from(limit_h) / f64::from(src_h));
    let snap = |raw: f64, limit: u32| -> u32 {
        let nearest_even = (((raw / 2.0).round() as u32).saturating_mul(2)).clamp(2, limit);
        let rounded_16 = ((raw / 16.0).round() as u32).saturating_mul(16);
        if rounded_16 >= 128
            && rounded_16 <= limit
            && (f64::from(rounded_16) - raw).abs() <= 8.0
        {
            rounded_16
        } else {
            nearest_even
        }
    };
    (
        snap(f64::from(src_w) * scale, limit_w),
        snap(f64::from(src_h) * scale, limit_h),
    )
}

struct BilinearTap {
    i0: usize,
    i1: usize,
    w0: u32,
    w1: u32,
}

fn build_bilinear_taps(src_len: usize, dst_len: usize) -> Vec<BilinearTap> {
    let max_idx = src_len - 1;
    let ratio = src_len as f64 / dst_len as f64;
    (0..dst_len)
        .map(|d| {
            let pos = (((d as f64) + 0.5) * ratio - 0.5).clamp(0.0, max_idx as f64);
            let pos_fp = (pos * 256.0).round() as usize;
            let i0 = (pos_fp >> 8).min(max_idx);
            let i1 = (i0 + 1).min(max_idx);
            let w1 = (pos_fp & 255) as u32;
            BilinearTap {
                i0,
                i1,
                w0: 256 - w1,
                w1,
            }
        })
        .collect()
}

/// Resizes a tightly packed NV12 frame using fixed-point bilinear interpolation.
pub fn scale_nv12_bilinear(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Result<Vec<u8>, String> {
    if src_w < 2
        || src_h < 2
        || dst_w < 2
        || dst_h < 2
        || !src_w.is_multiple_of(2)
        || !src_h.is_multiple_of(2)
        || !dst_w.is_multiple_of(2)
        || !dst_h.is_multiple_of(2)
    {
        return Err(format!(
            "Kích thước co giãn NV12 phải là số chẵn >= 2 (nhận {src_w}x{src_h} -> {dst_w}x{dst_h})"
        ));
    }

    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let src_y_len = sw
        .checked_mul(sh)
        .ok_or_else(|| "Kích thước nguồn NV12 bị tràn".to_string())?;
    let src_len = src_y_len
        .checked_mul(3)
        .map(|n| n / 2)
        .ok_or_else(|| "Kích thước bộ đệm nguồn NV12 bị tràn".to_string())?;
    if src.len() < src_len {
        return Err(format!(
            "Bộ đệm nguồn NV12 quá ngắn ({} < {src_len})",
            src.len()
        ));
    }
    if sw == dw && sh == dh {
        return Ok(src[..src_len].to_vec());
    }

    let dst_y_len = dw
        .checked_mul(dh)
        .ok_or_else(|| "Kích thước đích NV12 bị tràn".to_string())?;
    let dst_len = dst_y_len
        .checked_mul(3)
        .map(|n| n / 2)
        .ok_or_else(|| "Kích thước bộ đệm đích NV12 bị tràn".to_string())?;
    let mut dst = vec![0u8; dst_len];

    let y_x_taps = build_bilinear_taps(sw, dw);
    let y_y_taps = build_bilinear_taps(sh, dh);
    for (dy, yt) in y_y_taps.iter().enumerate() {
        let row0 = &src[yt.i0 * sw..(yt.i0 + 1) * sw];
        let row1 = &src[yt.i1 * sw..(yt.i1 + 1) * sw];
        let out_row = &mut dst[dy * dw..(dy + 1) * dw];
        for (dst_px, xt) in out_row.iter_mut().zip(y_x_taps.iter()) {
            let top = u32::from(row0[xt.i0]) * xt.w0 + u32::from(row0[xt.i1]) * xt.w1;
            let bot = u32::from(row1[xt.i0]) * xt.w0 + u32::from(row1[xt.i1]) * xt.w1;
            *dst_px = ((top * yt.w0 + bot * yt.w1 + 32_768) >> 16) as u8;
        }
    }

    let src_uv_w = sw / 2;
    let src_uv_h = sh / 2;
    let dst_uv_w = dw / 2;
    let dst_uv_h = dh / 2;
    let src_uv = &src[src_y_len..src_len];
    let dst_uv = &mut dst[dst_y_len..dst_len];
    let uv_x_taps = build_bilinear_taps(src_uv_w, dst_uv_w);
    let uv_y_taps = build_bilinear_taps(src_uv_h, dst_uv_h);
    for (dy, yt) in uv_y_taps.iter().enumerate() {
        let row0 = &src_uv[yt.i0 * sw..(yt.i0 + 1) * sw];
        let row1 = &src_uv[yt.i1 * sw..(yt.i1 + 1) * sw];
        let out_row = &mut dst_uv[dy * dw..(dy + 1) * dw];
        for (dx, xt) in uv_x_taps.iter().enumerate() {
            let s0 = xt.i0 * 2;
            let s1 = xt.i1 * 2;
            let top_u = u32::from(row0[s0]) * xt.w0 + u32::from(row0[s1]) * xt.w1;
            let bot_u = u32::from(row1[s0]) * xt.w0 + u32::from(row1[s1]) * xt.w1;
            let top_v = u32::from(row0[s0 + 1]) * xt.w0 + u32::from(row0[s1 + 1]) * xt.w1;
            let bot_v = u32::from(row1[s0 + 1]) * xt.w0 + u32::from(row1[s1 + 1]) * xt.w1;
            out_row[dx * 2] = ((top_u * yt.w0 + bot_u * yt.w1 + 32_768) >> 16) as u8;
            out_row[dx * 2 + 1] = ((top_v * yt.w0 + bot_v * yt.w1 + 32_768) >> 16) as u8;
        }
    }

    Ok(dst)
}

#[cfg(windows)]
pub mod media_win;
#[cfg(windows)]
mod notify_popup_win;
#[cfg(windows)]
pub mod ort_win;
#[cfg(windows)]
pub mod windows;

#[cfg(windows)]
pub use windows::{
    SingleInstanceGuard, TrayController, acquire_single_instance, apply_window_glass_backdrop,
    check_spelling_windows, cleanup_tray_icon, clear_all_toast_notifications,
    clear_toast_notifications_for_group, detect_windows_system_proxy,
    ensure_start_menu_aumid_shortcut, find_window_hwnd_by_title_for_current_pid,
    flash_taskbar_window, init_toast_com_activator, init_tray_icon, is_main_window_foreground,
    is_os_animations_enabled, is_system_dark_mode, is_windows_high_contrast,
    is_zalo_uri_protocol_registered,
    list_windows_recent_files, load_vietnamese_fonts, notify_friend_request_toast,
    notify_incoming_message, notify_incoming_message_for_thread,
    notify_incoming_message_for_thread_with_media, notify_incoming_message_for_thread_with_options,
    poll_screenshot_hotkey, poll_toggle_window_hotkey, poll_tray_event,
    read_clipboard_excel_payload, read_clipboard_file_paths, read_clipboard_image_png,
    read_clipboard_paths_with_dirs, read_clipboard_plain_text, read_clipboard_rich_text,
    read_clipboard_text, reveal_in_explorer, set_hwnd_capture_protection,
    set_main_window_visible, set_taskbar_download_progress, set_taskbar_unread_badge,
    set_ui_language, set_window_capture_protection, set_zalo_uri_protocol_registered,
    show_winrt_toast, show_winrt_toast_for_thread, shutdown_toast_com_activator,
    start_file_drag_out, stop_taskbar_flash, take_os_session_locked_event, take_power_resumed,
    take_toggle_window_hotkey_pressed, thread_toast_group, trim_process_memory,
    update_global_screenshot_hotkey,
    update_global_toggle_window_hotkey, update_tray_status, update_windows_jump_list,
    write_clipboard_file_paths, write_clipboard_image_rgba, write_clipboard_rich_html,
};

#[cfg(not(windows))]
pub mod media_win {
    use std::path::Path;

    pub use super::{fit_voip_encode_dimensions, scale_nv12_bilinear};

    pub fn is_auto_start_enabled() -> bool {
        false
    }

    pub fn set_auto_start_enabled(_enabled: bool) -> Result<(), String> {
        Err("Khởi động cùng hệ thống chỉ hỗ trợ trên Windows.".to_string())
    }

    #[derive(Debug, Clone)]
    pub struct CapturedScreen {
        pub width: u32,
        pub height: u32,
        pub origin_x: i32,
        pub origin_y: i32,
        pub rgba: Vec<u8>,
    }

    pub fn capture_virtual_screen_rgba() -> Result<CapturedScreen, String> {
        Err("Chụp màn hình chỉ hỗ trợ trên Windows.".to_string())
    }

    pub fn crop_rgba(_screen: &CapturedScreen, _x: u32, _y: u32, _w: u32, _h: u32) -> Option<Vec<u8>> {
        None
    }

    pub fn encode_rgba_to_png(_rgba: &[u8], _w: u32, _h: u32) -> Result<Vec<u8>, String> {
        Err("Mã hóa ảnh chụp chỉ hỗ trợ trên Windows.".to_string())
    }

    #[derive(Debug, Clone)]
    pub struct RecordedVoice {
        pub bytes: Vec<u8>,
        pub duration_ms: u64,
        pub peaks: Vec<f32>,
        pub filename: String,
    }

    pub struct VoiceRecorder;

    impl VoiceRecorder {
        pub fn start() -> Result<Self, String> {
            Self::start_with_device(None)
        }

        pub fn start_with_device(_device_id: Option<u32>) -> Result<Self, String> {
            Err("Ghi âm chỉ hỗ trợ trên Windows.".to_string())
        }

        pub fn pause(&self) -> Result<(), String> {
            Err("Ghi âm chỉ hỗ trợ trên Windows.".to_string())
        }

        pub fn resume(&self) -> Result<(), String> {
            Err("Ghi âm chỉ hỗ trợ trên Windows.".to_string())
        }

        pub fn is_paused(&self) -> bool {
            false
        }

        pub fn is_max_duration_reached(&self) -> bool {
            false
        }

        pub fn preview_wav_bytes(&self) -> Result<Vec<u8>, String> {
            Err("Ghi âm chỉ hỗ trợ trên Windows.".to_string())
        }

        pub fn duration_ms(&self) -> u64 {
            0
        }

        pub fn recent_peaks(&self) -> Vec<f32> {
            Vec::new()
        }

        pub fn stop(self) -> Result<RecordedVoice, String> {
            Err("Ghi âm chỉ hỗ trợ trên Windows.".to_string())
        }

        pub fn cancel(self) {}
    }

    #[derive(Debug, Clone)]
    pub struct VideoProbe {
        pub duration_ms: i64,
        pub width: u32,
        pub height: u32,
        pub thumb_jpeg: Vec<u8>,
    }

    pub fn extract_video_metadata_and_thumb(_path: &Path) -> Result<VideoProbe, String> {
        Err("Trích xuất khung hình video chỉ hỗ trợ trên Windows.".to_string())
    }

    pub fn extract_video_first_frame_jpeg(_path: &Path) -> Option<Vec<u8>> {
        None
    }

    pub fn decode_audio_via_media_foundation(
        _bytes: &[u8],
        _ext_hint: &str,
    ) -> anyhow::Result<(Vec<f32>, u32, u16)> {
        Err(anyhow::anyhow!("Media Foundation is only available on Windows"))
    }

    pub fn rasterize_color_emoji_rgba(_emoji: &str, _px_size: u32) -> Option<(u32, u32, Vec<u8>)> {
        None
    }

    #[derive(Debug, Clone)]
    pub struct DecodedVideoFrame {
        pub pts_ms: i64,
        pub width: u32,
        pub height: u32,
        pub rgba: Vec<u8>,
    }

    pub struct VideoPlayerDecoder;

    impl VideoPlayerDecoder {
        pub fn open(_path: &Path) -> Result<Self, String> {
            Err("Phát video chỉ hỗ trợ trên Windows.".to_string())
        }

        pub fn duration_ms(&self) -> i64 {
            0
        }

        pub fn width(&self) -> u32 {
            0
        }

        pub fn height(&self) -> u32 {
            0
        }

        pub fn seek_ms(&mut self, _pos_ms: i64) -> Result<(), String> {
            Err("Phát video chỉ hỗ trợ trên Windows.".to_string())
        }

        pub fn read_next_frame(&mut self) -> Result<Option<DecodedVideoFrame>, String> {
            Err("Phát video chỉ hỗ trợ trên Windows.".to_string())
        }
    }

    pub fn extract_video_audio_wav(_path: &Path) -> Option<Vec<u8>> {
        None
    }

    pub fn list_audio_input_devices() -> Vec<(u32, String)> {
        Vec::new()
    }

    pub fn decode_qr_from_rgba(width: u32, height: u32, rgba: &[u8]) -> Option<String> {
        crate::qr::decode_qr_from_rgba(width, height, rgba)
    }

    pub fn decode_qr_from_image_bytes(bytes: &[u8]) -> Option<String> {
        crate::qr::decode_qr_from_image_bytes(bytes)
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct VideoCaptureDeviceInfo {
        pub index: usize,
        pub name: String,
        pub symbolic_link: String,
    }

    pub fn list_video_capture_devices() -> Vec<VideoCaptureDeviceInfo> {
        Vec::new()
    }

    pub struct WebcamCaptureSession;

    impl WebcamCaptureSession {
        pub fn start(_device_index: usize) -> anyhow::Result<Self> {
            Err(anyhow::anyhow!("Webcam chỉ hỗ trợ trên Windows."))
        }

        pub fn start_for_qr(_device_index: usize) -> anyhow::Result<Self> {
            Err(anyhow::anyhow!("Webcam chỉ hỗ trợ trên Windows."))
        }

        pub fn start_for_voip(
            _device_name: Option<&str>,
            _target_w: u32,
            _target_h: u32,
            _nv12_tx: std::sync::mpsc::SyncSender<(u32, u32, Vec<u8>)>,
        ) -> anyhow::Result<Self> {
            Err(anyhow::anyhow!("Webcam VoIP chỉ hỗ trợ trên Windows."))
        }

        pub fn latest_frame(&self) -> Option<(u32, u32, Vec<u8>)> {
            None
        }

        pub fn latest_frame_if_newer(&self, _last_seq: &mut u64) -> Option<(u32, u32, Vec<u8>)> {
            None
        }

        pub fn take_stream_error(&self) -> Option<String> {
            None
        }

        pub fn is_disconnected(&self) -> bool {
            false
        }

        pub fn take_recording_cap_reached(&self) -> bool {
            false
        }

        pub fn start_recording(&self, _mic_device_id: Option<u32>) -> anyhow::Result<()> {
            Err(anyhow::anyhow!("Quay video webcam chỉ hỗ trợ trên Windows."))
        }

        pub fn is_recording(&self) -> bool {
            false
        }

        pub fn recording_elapsed_ms(&self) -> u64 {
            0
        }

        pub fn stop_recording_mp4(&self) -> anyhow::Result<std::path::PathBuf> {
            Err(anyhow::anyhow!("Quay video webcam chỉ hỗ trợ trên Windows."))
        }

        pub fn capture_photo_png(&self) -> anyhow::Result<std::path::PathBuf> {
            Err(anyhow::anyhow!("Chụp ảnh webcam chỉ hỗ trợ trên Windows."))
        }

        pub fn stop(&self) {}
    }

    pub struct VoipPcmCapture;

    impl VoipPcmCapture {
        pub fn start(
            _device_index: Option<u32>,
            _sample_rate: u32,
            _channels: u16,
            _pcm_tx: std::sync::mpsc::SyncSender<Vec<i16>>,
        ) -> anyhow::Result<Self> {
            Err(anyhow::anyhow!(
                "Thu âm VoIP WinMM hiện chỉ hỗ trợ trên Windows."
            ))
        }

        pub fn stop(&self) {}
    }

    pub struct VoipH264Encoder;

    impl VoipH264Encoder {
        pub fn new(
            _width: u32,
            _height: u32,
            _fps: u32,
            _bitrate: u32,
        ) -> anyhow::Result<Self> {
            Err(anyhow::anyhow!(
                "Bộ mã hóa H.264 Media Foundation hiện chỉ hỗ trợ trên Windows."
            ))
        }

        pub fn set_bitrate(&mut self, _bitrate: u32) {}

        pub fn flush(&mut self) {}

        pub fn encode_nv12(
            &mut self,
            _nv12: &[u8],
            _width: u32,
            _height: u32,
            _timestamp_100ns: i64,
            _force_keyframe: bool,
        ) -> anyhow::Result<Vec<Vec<u8>>> {
            Err(anyhow::anyhow!(
                "Bộ mã hóa H.264 Media Foundation hiện chỉ hỗ trợ trên Windows."
            ))
        }
    }

    pub struct VoipH264Decoder;

    impl VoipH264Decoder {
        pub fn new() -> anyhow::Result<Self> {
            Err(anyhow::anyhow!(
                "Bộ giải mã H.264 Media Foundation hiện chỉ hỗ trợ trên Windows."
            ))
        }

        pub fn flush(&mut self) {}

        pub fn decode_annex_b(
            &mut self,
            _annex_b: &[u8],
        ) -> anyhow::Result<Option<(u32, u32, Vec<u8>)>> {
            self.decode_annex_b_with_pts(_annex_b, None)
        }

        pub fn decode_annex_b_with_pts(
            &mut self,
            _annex_b: &[u8],
            _pts_100ns: Option<i64>,
        ) -> anyhow::Result<Option<(u32, u32, Vec<u8>)>> {
            Err(anyhow::anyhow!(
                "Bộ giải mã H.264 Media Foundation hiện chỉ hỗ trợ trên Windows."
            ))
        }
    }
    pub use super::rotate_rgba;
}

#[cfg(not(windows))]
pub mod ort_win {
    use std::ffi::CStr;
    use std::path::Path;

    #[derive(Debug, Clone, Copy)]
    pub struct SegmentationModelSpec {
        pub input_name: &'static CStr,
        pub output_name: &'static CStr,
        pub width: u32,
        pub height: u32,
    }

    pub fn is_onnxruntime_available() -> bool {
        false
    }

    pub fn run_segmentation_matte(
        _model_path: &Path,
        _spec: &SegmentationModelSpec,
        _input_nchw_f32: &[f32],
    ) -> anyhow::Result<Vec<f32>> {
        Err(anyhow::anyhow!(
            "ONNX Runtime chỉ hỗ trợ trên Windows."
        ))
    }

    pub fn release_cached_session() {}
}

#[cfg(not(windows))]
pub struct SingleInstanceGuard;

#[cfg(not(windows))]
#[derive(Default)]
pub struct TrayController;

#[cfg(not(windows))]
impl TrayController {
    pub fn new() -> Self {
        Self
    }

    pub fn poll_event(&self) -> Option<TrayEvent> {
        None
    }

    pub fn poll_screenshot_hotkey(&self) -> bool {
        false
    }

    pub fn poll_toggle_window_hotkey(&self) -> bool {
        false
    }

    pub fn update_status(&self, _unread_count: u32, _sound_muted: bool, _auto_start_enabled: bool) {}

    pub fn show_notification(&self, _title: &str, _body: &str, _thread: Option<(&str, u8)>) {}

    pub fn update_screenshot_hotkey(&self, _modifiers: u32, _vk: u32) -> bool {
        false
    }

    pub fn update_toggle_window_hotkey(&self, _modifiers: u32, _vk: u32) -> bool {
        false
    }

    pub fn cleanup(&self) {}
}

#[cfg(not(windows))]
pub fn acquire_single_instance() -> Option<SingleInstanceGuard> {
    Some(SingleInstanceGuard)
}

#[cfg(not(windows))]
pub fn load_vietnamese_fonts(ctx: &egui::Context) -> anyhow::Result<()> {
    let mut fonts = egui::FontDefinitions::default();
    let proportional = fonts
        .families
        .get(&egui::FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    fonts.families.insert(
        egui::FontFamily::Name(crate::theme::FONT_SEMIBOLD.into()),
        proportional.clone(),
    );
    fonts.families.insert(
        egui::FontFamily::Name(crate::theme::FONT_BOLD.into()),
        proportional,
    );
    ctx.set_fonts(fonts);
    Ok(())
}

#[cfg(not(windows))]
pub fn init_tray_icon() {}

#[cfg(not(windows))]
pub fn init_toast_com_activator() {}

#[cfg(not(windows))]
pub fn shutdown_toast_com_activator() {}

#[cfg(not(windows))]
pub fn cleanup_tray_icon() {}

#[cfg(not(windows))]
pub fn poll_tray_event() -> Option<TrayEvent> {
    None
}

#[cfg(not(windows))]
pub fn poll_screenshot_hotkey() -> bool {
    false
}

#[cfg(not(windows))]
pub fn poll_toggle_window_hotkey() -> bool {
    false
}

#[cfg(not(windows))]
pub fn take_power_resumed() -> bool {
    false
}

#[cfg(not(windows))]
pub fn take_os_session_locked_event() -> bool {
    false
}

#[cfg(not(windows))]
pub fn set_ui_language(_lang: &str) {}

#[cfg(not(windows))]
pub fn take_toggle_window_hotkey_pressed() -> bool {
    false
}

#[cfg(not(windows))]
pub fn is_system_dark_mode() -> bool {
    false
}

#[cfg(not(windows))]
pub fn is_windows_high_contrast() -> bool {
    false
}

#[cfg(not(windows))]
pub fn is_os_animations_enabled() -> bool {
    true
}

#[cfg(not(windows))]
pub fn update_tray_status(_unread_count: u32, _sound_muted: bool, _auto_start_enabled: bool) {}

#[cfg(not(windows))]
pub fn set_main_window_visible(_visible: bool) {}

#[cfg(not(windows))]
pub fn is_main_window_foreground() -> bool {
    true
}

#[cfg(not(windows))]
pub fn notify_incoming_message(_title: &str, _body: &str) {}

#[cfg(not(windows))]
pub fn notify_incoming_message_for_thread(_title: &str, _body: &str, _thread: Option<(&str, u8)>) {}

#[cfg(not(windows))]
pub fn notify_incoming_message_for_thread_with_media(
    title: &str,
    body: &str,
    thread: Option<(&str, u8)>,
    avatar_path: Option<&Path>,
    hero_image_path: Option<&Path>,
) {
    notify_incoming_message_for_thread_with_options(
        title,
        body,
        thread,
        avatar_path,
        hero_image_path,
        true,
    );
}

#[cfg(not(windows))]
pub fn notify_incoming_message_for_thread_with_options(
    _title: &str,
    _body: &str,
    _thread: Option<(&str, u8)>,
    _avatar_path: Option<&Path>,
    _hero_image_path: Option<&Path>,
    _allow_quick_reply: bool,
) {
}

#[cfg(not(windows))]
pub fn notify_friend_request_toast(_title: &str, _body: &str, _avatar_path: Option<&Path>) -> bool {
    false
}

#[cfg(not(windows))]
pub fn clear_toast_notifications_for_group(_group: &str) {}

#[cfg(not(windows))]
pub fn clear_all_toast_notifications() {}

#[cfg(not(windows))]
pub fn thread_toast_group(thread_type: i32, thread_id: &str) -> String {
    format!("t{thread_type}_{}", thread_id.trim())
}

#[cfg(not(windows))]
pub fn show_winrt_toast(
    _title: &str,
    _body: &str,
    _avatar_path: Option<&Path>,
    _image_path: Option<&Path>,
) -> bool {
    false
}

#[cfg(not(windows))]
pub fn show_winrt_toast_for_thread(
    _title: &str,
    _body: &str,
    _avatar_path: Option<&Path>,
    _image_path: Option<&Path>,
    _thread_id: Option<&str>,
    _thread_type: i32,
    _allow_quick_reply: bool,
) -> bool {
    false
}

#[cfg(not(windows))]
pub fn set_taskbar_unread_badge(_unread_count: i32) {}

#[cfg(not(windows))]
pub fn flash_taskbar_window() {}

#[cfg(not(windows))]
pub fn stop_taskbar_flash() {}

#[cfg(not(windows))]
pub fn ensure_start_menu_aumid_shortcut() {}

#[cfg(not(windows))]
pub fn set_taskbar_download_progress(_progress: Option<f32>, _paused: bool) {}

#[cfg(not(windows))]
pub fn set_window_capture_protection(_protected: bool) {}

#[cfg(not(windows))]
pub fn set_hwnd_capture_protection(_hwnd: isize, _protected: bool) {}

#[cfg(not(windows))]
pub fn find_window_hwnd_by_title_for_current_pid(_title: &str) -> Option<isize> {
    None
}

#[cfg(not(windows))]
pub fn is_zalo_uri_protocol_registered() -> bool {
    false
}

#[cfg(not(windows))]
pub fn set_zalo_uri_protocol_registered(_enabled: bool) -> anyhow::Result<()> {
    anyhow::bail!("Đăng ký giao thức zalo:// chỉ hỗ trợ trên Windows.")
}

#[cfg(not(windows))]
pub fn detect_windows_system_proxy(_target_url: &str) -> Option<String> {
    None
}

#[cfg(not(windows))]
pub fn list_windows_recent_files(_limit: usize) -> Vec<RecentOsFile> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn read_clipboard_excel_payload() -> Option<ClipboardExcelPayload> {
    None
}

#[cfg(not(windows))]
pub fn update_windows_jump_list(_recent: &[(String, i32, String)]) {}

#[cfg(not(windows))]
pub fn update_global_screenshot_hotkey(_modifiers: u32, _vk: u32) -> bool {
    false
}

#[cfg(not(windows))]
pub fn update_global_toggle_window_hotkey(_modifiers: u32, _vk: u32) -> bool {
    false
}

#[cfg(not(windows))]
pub fn start_file_drag_out(_paths: &[PathBuf]) -> DragOutOutcome {
    DragOutOutcome::Failed("Kéo thả tệp ra ngoài chỉ hỗ trợ trên Windows.".to_string())
}

#[cfg(not(windows))]
pub fn write_clipboard_rich_html(_plain_text: &str, _html_fragment: &str) -> bool {
    false
}

#[cfg(not(windows))]
pub fn read_clipboard_plain_text() -> Option<String> {
    let mut cb = arboard::Clipboard::new().ok()?;
    let text = cb.get_text().ok()?;
    let normalized = if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text
    };
    (!normalized.is_empty()).then_some(normalized)
}

#[cfg(not(windows))]
pub fn write_clipboard_file_paths(_paths: &[PathBuf]) -> anyhow::Result<()> {
    Err(anyhow::anyhow!(
        "Sao chép đường dẫn tệp qua clipboard hiện chỉ hỗ trợ trên Windows."
    ))
}

#[cfg(not(windows))]
pub fn write_clipboard_image_rgba(
    width: usize,
    height: usize,
    rgba: &[u8],
    _png_bytes: Option<&[u8]>,
) -> anyhow::Result<()> {
    let mut cb = arboard::Clipboard::new().map_err(|e| anyhow::anyhow!("{e}"))?;
    cb.set_image(arboard::ImageData {
        width,
        height,
        bytes: std::borrow::Cow::Borrowed(rgba),
    })
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(())
}

#[cfg(not(windows))]
pub fn apply_window_glass_backdrop(_dark_mode: bool, _glass_enabled: bool) -> usize {
    0
}

#[cfg(not(windows))]
pub fn read_clipboard_image_png() -> Option<(String, Vec<u8>)> {
    let mut cb = arboard::Clipboard::new().ok()?;
    let img = cb.get_image().ok()?;
    let rgba = image::RgbaImage::from_raw(
        img.width as u32,
        img.height as u32,
        img.bytes.into_owned(),
    )?;
    let mut out = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut out);
    image::ImageEncoder::write_image(
        encoder,
        rgba.as_raw(),
        rgba.width(),
        rgba.height(),
        image::ColorType::Rgba8.into(),
    )
    .ok()?;
    Some(("clipboard.png".to_string(), out))
}

#[cfg(not(windows))]
pub fn read_clipboard_text() -> Option<String> {
    read_clipboard_plain_text()
}

#[cfg(not(windows))]
pub fn read_clipboard_file_paths() -> Vec<PathBuf> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn read_clipboard_paths_with_dirs() -> Vec<PathBuf> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn read_clipboard_rich_text() -> Option<(String, Vec<OutgoingStyle>)> {
    None
}

#[cfg(not(windows))]
pub fn check_spelling_windows(_text: &str) -> Vec<SpellErrorSpan> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn reveal_in_explorer(path: &Path) {
    let target = if path.is_file() {
        path.parent().unwrap_or(path)
    } else {
        path
    };
    let _ = open::that_detached(target);
}

#[cfg(not(windows))]
pub fn trim_process_memory() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_geometry_parses_and_sanitizes_corrupt_values() {
        let parsed = WindowGeometry::parse_json(r#"{"width":1400,"height":900,"x":120,"y":80}"#)
            .expect("valid json");
        assert_eq!(parsed.width, 1400.0);
        assert_eq!(parsed.height, 900.0);
        assert_eq!(parsed.x, Some(120.0));
        assert_eq!(parsed.y, Some(80.0));

        let aliased = WindowGeometry::parse_json(r#"{"w":400,"h":200,"x":-32000,"y":-32000}"#)
            .expect("aliased json");
        assert_eq!(aliased.width, 820.0);
        assert_eq!(aliased.height, 560.0);
        assert_eq!(aliased.x, None);
        assert_eq!(aliased.y, None);

        let arr = WindowGeometry::parse_json("[1000, 700, 50, 60]").expect("array json");
        assert_eq!(arr.width, 1000.0);
        assert_eq!(arr.height, 700.0);
        assert_eq!(arr.x, Some(50.0));

        assert!(WindowGeometry::parse_json("{not valid json").is_none());
    }

    #[test]
    fn window_geometry_clamps_unplugged_monitor_and_oversized_bounds() {
        let unplugged_right = WindowGeometry {
            width: 1240.0,
            height: 800.0,
            x: Some(2560.0),
            y: Some(150.0),
            maximized: false,
        }
        .clamp_to_work_area(0.0, 0.0, 1920.0, 1032.0);
        assert_eq!(unplugged_right.width, 1240.0);
        assert_eq!(unplugged_right.height, 800.0);
        assert_eq!(unplugged_right.x, Some(680.0));
        assert_eq!(unplugged_right.y, Some(150.0));

        let unplugged_left = WindowGeometry {
            width: 1240.0,
            height: 800.0,
            x: Some(-1920.0),
            y: Some(-200.0),
            maximized: false,
        }
        .clamp_to_work_area(0.0, 40.0, 1920.0, 1080.0);
        assert_eq!(unplugged_left.x, Some(0.0));
        assert_eq!(unplugged_left.y, Some(40.0));

        let high_dpi_work = WindowGeometry {
            width: 1400.0,
            height: 900.0,
            x: Some(300.0),
            y: Some(200.0),
            maximized: false,
        }
        .clamp_to_work_area(0.0, 0.0, 1280.0, 680.0);
        assert_eq!(high_dpi_work.width, 1280.0);
        assert_eq!(high_dpi_work.height, 680.0);
        assert_eq!(high_dpi_work.x, Some(0.0));
        assert_eq!(high_dpi_work.y, Some(0.0));

        let centered = WindowGeometry {
            width: 1400.0,
            height: 900.0,
            x: None,
            y: None,
            maximized: false,
        }
        .clamp_to_work_area(0.0, 0.0, 1280.0, 680.0);
        assert_eq!(centered.width, 1280.0);
        assert_eq!(centered.height, 680.0);
        assert_eq!(centered.x, None);
        assert_eq!(centered.y, None);
    }

    #[test]
    fn window_geometry_preserves_maximized_and_backward_compat_json() {
        let legacy = WindowGeometry::parse_json(r#"{"width":1100,"height":720,"x":40,"y":60}"#)
            .expect("legacy json without maximized");
        assert!(!legacy.maximized);

        let max_json =
            WindowGeometry::parse_json(r#"{"width":400,"height":200,"x":-32000,"y":50,"maximized":true}"#)
                .expect("json with maximized");
        assert_eq!(max_json.width, 820.0);
        assert_eq!(max_json.height, 560.0);
        assert_eq!(max_json.x, None);
        assert_eq!(max_json.y, None);
        assert!(max_json.maximized);

        let clamped = max_json.clamp_to_work_area(0.0, 0.0, 1280.0, 720.0);
        assert!(clamped.maximized);
        assert!(max_json.sanitized_for_monitors().maximized);
        assert!(!WindowGeometry::default().maximized);
    }

    fn build_test_zip_bytes(entries: &[(&str, &[u8], bool)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();

        for (name, raw, use_data_descriptor) in entries {
            let mut crc = Crc::new();
            crc.update(raw);
            let crc32 = crc.sum();

            let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
            enc.write_all(raw).expect("deflate write");
            let comp = enc.finish().expect("deflate finish");

            let local_offset = out.len() as u32;
            let name_bytes = name.as_bytes();
            let flags: u16 = if *use_data_descriptor { 0x0808 } else { 0x0800 };
            let lh_crc = if *use_data_descriptor { 0 } else { crc32 };
            let lh_comp = if *use_data_descriptor { 0 } else { comp.len() as u32 };
            let lh_raw = if *use_data_descriptor { 0 } else { raw.len() as u32 };

            out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&flags.to_le_bytes());
            out.extend_from_slice(&8u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0x0021u16.to_le_bytes());
            out.extend_from_slice(&lh_crc.to_le_bytes());
            out.extend_from_slice(&lh_comp.to_le_bytes());
            out.extend_from_slice(&lh_raw.to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(&comp);
            if *use_data_descriptor {
                out.extend_from_slice(&0x0807_4B50u32.to_le_bytes());
                out.extend_from_slice(&crc32.to_le_bytes());
                out.extend_from_slice(&(comp.len() as u32).to_le_bytes());
                out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            }

            cd.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&flags.to_le_bytes());
            cd.extend_from_slice(&8u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0x0021u16.to_le_bytes());
            cd.extend_from_slice(&crc32.to_le_bytes());
            cd.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&local_offset.to_le_bytes());
            cd.extend_from_slice(name_bytes);
        }

        let cd_offset = out.len() as u32;
        let cd_size = cd.len() as u32;
        out.extend_from_slice(&cd);
        out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn zip_folder_to_temp_file_builds_valid_utf8_archive_and_respects_limits() {
        let base = std::env::temp_dir().join(format!(
            "zalorust_zip_test_{}_{}",
            std::process::id(),
            ZIP_TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let sub = base.join("thư mục con");
        std::fs::create_dir_all(&sub).expect("create test dirs");
        std::fs::write(base.join("chào.txt"), "Xin chào Zalo".as_bytes()).expect("write root file");
        std::fs::write(sub.join("data.json"), br#"{"ok":true}"#).expect("write nested file");

        let (zip_path, count, zip_size) =
            zip_folder_to_temp_file(&base).expect("zip folder succeeds");
        assert_eq!(count, 2);
        assert!(zip_size > 22);
        assert!(zip_path.is_file());

        let zip_bytes = std::fs::read(&zip_path).expect("read generated zip");
        assert_eq!(zip_bytes.len() as u64, zip_size);
        let entries = parse_zip_central_directory(&zip_bytes).expect("parse central directory");
        assert_eq!(entries.len(), 2);

        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"chào.txt"));
        assert!(names.contains(&"thư mục con/data.json"));

        for e in &entries {
            let decoded = read_zip_entry_bytes(&zip_bytes, e).expect("read zip entry");
            if e.name == "chào.txt" {
                assert_eq!(decoded, "Xin chào Zalo".as_bytes());
            } else {
                assert_eq!(decoded, br#"{"ok":true}"#);
            }
        }

        let _ = std::fs::remove_file(&zip_path);
        let _ = std::fs::remove_dir_all(&base);

        let empty_dir = std::env::temp_dir().join(format!(
            "zalorust_zip_empty_{}_{}",
            std::process::id(),
            ZIP_TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&empty_dir).expect("create empty dir");
        assert!(zip_folder_to_temp_file(&empty_dir).is_err());
        let _ = std::fs::remove_dir_all(&empty_dir);
    }

    #[test]
    fn extract_office_document_preview_parses_docx_xlsx_pptx() {
        let base = std::env::temp_dir().join(format!(
            "zalorust_office_test_{}_{}",
            std::process::id(),
            ZIP_TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&base).expect("create office test dir");

        let docx_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
            <w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
                <w:body>
                    <w:p><w:r><w:t>Xin chào &amp; &lt;Zalo&gt;</w:t></w:r></w:p>
                    <w:p><w:r><w:t>Dòng 2</w:t><w:tab/><w:t>Cột B</w:t></w:r></w:p>
                </w:body>
            </w:document>"#
            .as_bytes();
        let docx_path = base.join("sample.docx");
        std::fs::write(
            &docx_path,
            build_test_zip_bytes(&[("word/document.xml", docx_xml, true)]),
        )
        .expect("write docx");
        let (docx_label, docx_text) =
            extract_office_document_preview(&docx_path).expect("parse docx");
        assert_eq!(docx_label, "Tài liệu Word (.docx)");
        assert_eq!(docx_text, "Xin chào & <Zalo>\nDòng 2\tCột B");

        let wb_xml = r#"<workbook><sheets><sheet name="Doanh thu"/><sheet name="Chi phí"/><sheet name="Tổng"/></sheets></workbook>"#.as_bytes();
        let sst_xml = r#"<sst><si><t>Tên</t></si><si><r><t>Doanh </t></r><r><t>số</t></r></si></sst>"#.as_bytes();
        let s1_xml = r#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="C1" t="s"><v>1</v></c></row></sheetData></worksheet>"#.as_bytes();
        let s2_xml = r#"<worksheet><sheetData><row r="1"><c r="A1"><v>500</v></c></row></sheetData></worksheet>"#.as_bytes();
        let s10_xml = r#"<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Cuối</t></is></c></row></sheetData></worksheet>"#.as_bytes();
        let xlsx_path = base.join("report.xlsx");
        std::fs::write(
            &xlsx_path,
            build_test_zip_bytes(&[
                ("xl/workbook.xml", wb_xml, false),
                ("xl/sharedStrings.xml", sst_xml, false),
                ("xl/worksheets/sheet10.xml", s10_xml, false),
                ("xl/worksheets/sheet2.xml", s2_xml, false),
                ("xl/worksheets/sheet1.xml", s1_xml, false),
            ]),
        )
        .expect("write xlsx");
        let (xlsx_label, xlsx_text) =
            extract_office_document_preview(&xlsx_path).expect("parse xlsx");
        assert_eq!(xlsx_label, "Bảng tính Excel (.xlsx)");
        assert_eq!(
            xlsx_text,
            "[Doanh thu]\nTên\t\tDoanh số\n\n[Chi phí]\n500\n\n[Tổng]\nCuối"
        );

        let slide1 = r#"<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>Mở đầu</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#.as_bytes();
        let slide10 = r#"<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>Kết thúc</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#.as_bytes();
        let pptx_path = base.join("deck.pptx");
        std::fs::write(
            &pptx_path,
            build_test_zip_bytes(&[
                ("ppt/slides/slide10.xml", slide10, false),
                ("ppt/slides/slide1.xml", slide1, false),
            ]),
        )
        .expect("write pptx");
        let (pptx_label, pptx_text) =
            extract_office_document_preview(&pptx_path).expect("parse pptx");
        assert_eq!(pptx_label, "Bản trình chiếu (.pptx)");
        assert_eq!(pptx_text, "[Trang 1]\nMở đầu\n\n[Trang 10]\nKết thúc");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn parse_cf_html_tracks_styles_newlines_and_utf16_offsets() {
        let html_body = "😀 <b>Đậm</b> <i>Nghiêng</i> <span style=\"text-decoration: underline line-through; font-weight: 700\">Gạch</span><br><p>Dòng 2</p><div>Dòng 3</div><ul><li>Mục 1</li></ul>";
        let prefix = "Version:0.9\r\nStartHTML:0000000105\r\nEndHTML:0000000400\r\nStartFragment:";
        let frag_marker = "<!--StartFragment-->";
        let suffix_html = "<!--EndFragment--></body></html>";
        let header_template = format!(
            "{prefix}0000000000\r\nEndFragment:0000000000\r\n<html><body>{frag_marker}"
        );
        let start_frag = header_template.len();
        let end_frag = start_frag + html_body.len();
        let end_html = end_frag + suffix_html.len();
        let raw = format!(
            "Version:0.9\r\nStartHTML:0000000105\r\nEndHTML:{end_html:010}\r\nStartFragment:{start_frag:010}\r\nEndFragment:{end_frag:010}\r\n<html><body>{frag_marker}{html_body}{suffix_html}"
        );

        let (text, styles) = parse_cf_html_to_rich_text(&raw).expect("valid CF_HTML");
        assert_eq!(text, "😀 Đậm Nghiêng Gạch\nDòng 2\nDòng 3\nMục 1");
        assert!(styles.contains(&OutgoingStyle {
            start: 3,
            len: 3,
            style: TextStyle::Bold,
        }));
        assert!(styles.contains(&OutgoingStyle {
            start: 7,
            len: 7,
            style: TextStyle::Italic,
        }));
        assert!(styles.contains(&OutgoingStyle {
            start: 15,
            len: 4,
            style: TextStyle::Bold,
        }));
        assert!(styles.contains(&OutgoingStyle {
            start: 15,
            len: 4,
            style: TextStyle::Underline,
        }));
        assert!(styles.contains(&OutgoingStyle {
            start: 15,
            len: 4,
            style: TextStyle::StrikeThrough,
        }));

        let marker_only = "<!--StartFragment--><del>Xóa</del> &amp; <u>Gạch</u><!--EndFragment-->";
        let (t2, s2) = parse_cf_html_to_rich_text(marker_only).expect("marker fallback");
        assert_eq!(t2, "Xóa & Gạch");
        assert_eq!(
            s2,
            vec![
                OutgoingStyle {
                    start: 0,
                    len: 3,
                    style: TextStyle::StrikeThrough,
                },
                OutgoingStyle {
                    start: 6,
                    len: 4,
                    style: TextStyle::Underline,
                },
            ]
        );
    }

    #[test]
    fn toast_and_launch_action_arg_parsers_handle_all_commands() {
        assert_eq!(
            parse_toast_activation_args("thread=0:12345", None),
            Some(ToastAction::FocusThread {
                thread_id: "12345".into(),
                thread_type: 0,
            })
        );
        assert_eq!(
            parse_toast_activation_args("reply=1:999", Some("  OK nhé  ")),
            Some(ToastAction::QuickReply {
                thread_id: "999".into(),
                thread_type: 1,
                text: "OK nhé".into(),
            })
        );
        assert_eq!(
            parse_toast_activation_args("reply=1:999", Some("   ")),
            Some(ToastAction::FocusThread {
                thread_id: "999".into(),
                thread_type: 1,
            })
        );
        assert_eq!(
            parse_toast_activation_args("mark_read=0:u_42", None),
            Some(ToastAction::MarkRead {
                thread_id: "u_42".into(),
                thread_type: 0,
            })
        );
        assert_eq!(
            parse_toast_activation_args("mark_read=1:g_9", None),
            Some(ToastAction::MarkRead {
                thread_id: "g_9".into(),
                thread_type: 1,
            })
        );
        assert_eq!(parse_toast_activation_args("mark_read=bad", None), None);
        assert_eq!(parse_toast_activation_args("mark_read=0:", None), None);
        assert_eq!(parse_toast_activation_args("mark_read=", None), None);
        assert_eq!(parse_toast_activation_args("cloud", None), Some(ToastAction::OpenCloud));
        assert_eq!(parse_toast_activation_args("lock", None), Some(ToastAction::LockApp));
        assert_eq!(
            parse_toast_activation_args("action=open_friend_requests", None),
            Some(ToastAction::OpenFriendRequests)
        );
        assert_eq!(
            parse_toast_activation_args("open_friend_requests", None),
            Some(ToastAction::OpenFriendRequests)
        );
        assert_eq!(parse_toast_activation_args("invalid", None), None);

        let parsed = parse_launch_action_args([
            "--unrelated",
            "--action=cloud",
            "--action=lock",
            "--action=open_friend_requests",
            "--open-thread=1:group_88",
            "--open-thread=bad",
        ]);
        assert_eq!(
            parsed,
            vec![
                ToastAction::OpenCloud,
                ToastAction::LockApp,
                ToastAction::OpenFriendRequests,
                ToastAction::FocusThread {
                    thread_id: "group_88".into(),
                    thread_type: 1,
                },
            ]
        );
    }

    #[test]
    fn taskbar_badge_bgra_renders_zero_empty_and_nonzero_counts() {
        let (empty, w0, h0) = render_taskbar_badge_bgra(0);
        assert_eq!((w0, h0), (32, 32));
        assert!(empty.iter().all(|&b| b == 0));

        let (one, w1, h1) = render_taskbar_badge_bgra(5);
        assert_eq!((w1, h1), (32, 32));
        assert!(one.as_chunks::<4>().0.iter().any(|px| px[2] > 200 && px[3] == 255));
        assert!(one.as_chunks::<4>().0.iter().any(|px| px[0] == 255 && px[1] == 255 && px[2] == 255));

        let (cap, w2, h2) = render_taskbar_badge_bgra(250);
        assert_eq!((w2, h2), (32, 32));
        assert!(cap.as_chunks::<4>().0.iter().any(|px| px[2] > 200 && px[3] == 255));
        assert!(cap.as_chunks::<4>().0.iter().any(|px| px[0] == 255 && px[1] == 255 && px[2] == 255));
    }

    #[test]
    fn zalo_uri_parsing_handles_query_path_and_decoding() {
        let parsed = parse_launch_action_args([
            "zalo://conversation/?id=u_123&phone=%2B84901234567&username=nguyen%20van",
            "zalo://conversation?id=g_99",
            "zalo://conversation/777",
            "ZALO://user/u_42?username=alice",
            "zalo://group/g_555",
            "zalo://g/invite_abc",
            "https://zalo.me/g/invite_xyz",
            "https://zalo.me/nguyenvana",
            "https://zalo.me/0901234567",
            "zalo://?phone=+84909123456",
            "zalo://",
            "https://zalo.me/pc",
            "--action=cloud",
        ]);
        assert_eq!(
            parsed,
            vec![
                ToastAction::OpenZaloUri {
                    id: Some("u_123".into()),
                    phone: Some("+84901234567".into()),
                    username: Some("nguyen van".into()),
                },
                ToastAction::OpenZaloUri {
                    id: Some("g_99".into()),
                    phone: None,
                    username: None,
                },
                ToastAction::OpenZaloUri {
                    id: Some("777".into()),
                    phone: None,
                    username: None,
                },
                ToastAction::OpenZaloUri {
                    id: Some("u_42".into()),
                    phone: None,
                    username: Some("alice".into()),
                },
                ToastAction::OpenZaloUri {
                    id: Some("g_555".into()),
                    phone: None,
                    username: None,
                },
                ToastAction::OpenGroupInviteLink {
                    link: "https://zalo.me/g/invite_abc".into(),
                },
                ToastAction::OpenGroupInviteLink {
                    link: "https://zalo.me/g/invite_xyz".into(),
                },
                ToastAction::OpenZaloUri {
                    id: None,
                    phone: None,
                    username: Some("nguyenvana".into()),
                },
                ToastAction::OpenZaloUri {
                    id: None,
                    phone: Some("0901234567".into()),
                    username: None,
                },
                ToastAction::OpenZaloUri {
                    id: None,
                    phone: Some("+84909123456".into()),
                    username: None,
                },
                ToastAction::OpenCloud,
            ]
        );
    }

    #[test]
    fn normalize_group_invite_link_and_domain_prefixed_uri_parsing() {
        assert_eq!(
            normalize_group_invite_link("zalo://zalo.me/g/zmwbtfgtpdvufwqipfco"),
            Some("https://zalo.me/g/zmwbtfgtpdvufwqipfco".into())
        );
        assert_eq!(
            normalize_group_invite_link("zalo://zaloapp.com/g/abc123?utm_source=web#top"),
            Some("https://zaloapp.com/g/abc123".into())
        );
        assert_eq!(
            normalize_group_invite_link("zalo://zalo.me/g=xyz789"),
            Some("https://zalo.me/g/xyz789".into())
        );
        assert_eq!(
            normalize_group_invite_link("https://chat.zalo.me/g/xyz789"),
            Some("https://zalo.me/g/xyz789".into())
        );
        assert_eq!(
            normalize_group_invite_link("https://chat.zaloapp.com/g=xyz789"),
            Some("https://zaloapp.com/g/xyz789".into())
        );
        assert_eq!(
            normalize_group_invite_link("zalo.me/g/bare_code"),
            Some("https://zalo.me/g/bare_code".into())
        );
        assert_eq!(
            normalize_group_invite_link("https://evil.example/g/abc"),
            None
        );
        assert_eq!(normalize_group_invite_link("https://zalo.me/g/"), None);
        assert_eq!(
            normalize_group_invite_link("zalo://zalo.me/g/a/b"),
            None
        );
        assert_eq!(
            normalize_group_invite_link("zalo://zalo.me/phone/0901234567"),
            None
        );

        let parsed = parse_launch_action_args([
            "zalo://zalo.me/g/zmwbtfgtpdvufwqipfco",
            "zalo://zaloapp.com/g/abc123?utm_source=web#top",
            "zalo://zalo.me/g=xyz789",
            "https://chat.zalo.me/g/xyz789",
            "https://chat.zaloapp.com/g=xyz789",
            "zalo.me/g/bare_code",
            "zalo://zalo.me/phone/0901234567",
            "zalo://zaloapp.com/phone=+84901234567",
            "zalo://zalo.me/alias/myalias",
            "zalo://zaloapp.com/alias=myalias",
            "zalo://zalo.me/0901234567",
            "--",
            "https://evil.example/g/abc",
            "https://zalo.me/g/",
        ]);
        assert_eq!(
            parsed,
            vec![
                ToastAction::OpenGroupInviteLink {
                    link: "https://zalo.me/g/zmwbtfgtpdvufwqipfco".into(),
                },
                ToastAction::OpenGroupInviteLink {
                    link: "https://zaloapp.com/g/abc123".into(),
                },
                ToastAction::OpenGroupInviteLink {
                    link: "https://zalo.me/g/xyz789".into(),
                },
                ToastAction::OpenGroupInviteLink {
                    link: "https://zalo.me/g/xyz789".into(),
                },
                ToastAction::OpenGroupInviteLink {
                    link: "https://zaloapp.com/g/xyz789".into(),
                },
                ToastAction::OpenGroupInviteLink {
                    link: "https://zalo.me/g/bare_code".into(),
                },
                ToastAction::OpenZaloUri {
                    id: None,
                    phone: Some("0901234567".into()),
                    username: None,
                },
                ToastAction::OpenZaloUri {
                    id: None,
                    phone: Some("+84901234567".into()),
                    username: None,
                },
                ToastAction::OpenZaloUri {
                    id: None,
                    phone: None,
                    username: Some("myalias".into()),
                },
                ToastAction::OpenZaloUri {
                    id: None,
                    phone: None,
                    username: Some("myalias".into()),
                },
                ToastAction::OpenZaloUri {
                    id: None,
                    phone: Some("0901234567".into()),
                    username: None,
                },
            ]
        );
    }

    #[test]
    fn is_main_zalo_window_title_excludes_popouts() {
        assert!(is_main_zalo_window_title("Zalo"));
        assert!(is_main_zalo_window_title("Zalo (3)"));
        assert!(is_main_zalo_window_title("  Zalo (12)  "));
        assert!(!is_main_zalo_window_title("Minh - Zalo"));
        assert!(!is_main_zalo_window_title("Zalo - Chat"));
        assert!(!is_main_zalo_window_title("ZaloRustTray"));
        assert!(!is_main_zalo_window_title("Zalo ()"));
        assert!(!is_main_zalo_window_title("Zalo (abc)"));
    }

    #[test]
    fn decode_rtf_plain_text_extracts_unicode_and_breaks() {
        let rtf = r#"{\rtf1\ansi\deff0{\fonttbl{\f0 Segoe UI;}}{\colortbl;\red0\green0\blue0;}{\*\generator ZaloTest;}\uc1\pard Xin ch\u224?o \'e2\par D\u242?ng 2\line K\u7871?t}"#;
        let decoded = decode_rtf_plain_text(rtf);
        assert_eq!(decoded, "Xin chào â\nDòng 2\nKết");

        let negative_u = r#"{\rtf1\ansi\uc1 Test \u-256? end}"#;
        assert_eq!(decode_rtf_plain_text(negative_u), "Test \u{FF00} end");
    }

    #[cfg(windows)]
    #[test]
    fn dibv5_alpha_decode_produces_png() {
        // 2x2 top-down BITMAPV5HEADER (124 bytes) with BI_BITFIELDS (3) and BGRA alpha.
        let mut dib = vec![0u8; 124 + 16];
        dib[0..4].copy_from_slice(&124u32.to_le_bytes()); // bV5Size
        dib[4..8].copy_from_slice(&2i32.to_le_bytes()); // bV5Width
        dib[8..12].copy_from_slice(&(-2i32).to_le_bytes()); // bV5Height (top-down)
        dib[12..14].copy_from_slice(&1u16.to_le_bytes()); // bV5Planes
        dib[14..16].copy_from_slice(&32u16.to_le_bytes()); // bV5BitCount
        dib[16..20].copy_from_slice(&3u32.to_le_bytes()); // bV5Compression = BI_BITFIELDS
        dib[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes()); // RedMask
        dib[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes()); // GreenMask
        dib[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes()); // BlueMask
        dib[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes()); // AlphaMask

        // Pixels in BGRA little-endian:
        // (0,0): R=255, G=0, B=0, A=128
        dib[124..128].copy_from_slice(&[0, 0, 255, 128]);
        // (1,0): R=0, G=255, B=0, A=0 (transparent)
        dib[128..132].copy_from_slice(&[0, 255, 0, 0]);
        // (0,1): R=0, G=0, B=255, A=255
        dib[132..136].copy_from_slice(&[255, 0, 0, 255]);
        // (1,1): R=10, G=20, B=30, A=64
        dib[136..140].copy_from_slice(&[30, 20, 10, 64]);

        let png = windows::dib_bytes_to_png(&dib).expect("CF_DIBV5 must decode to PNG");
        let decoded = image::load_from_memory_with_format(&png, image::ImageFormat::Png)
            .expect("valid PNG")
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 2));
        assert_eq!(decoded.get_pixel(0, 0).0, [255, 0, 0, 128]);
        assert_eq!(decoded.get_pixel(1, 0).0, [0, 255, 0, 0]);
        assert_eq!(decoded.get_pixel(0, 1).0, [0, 0, 255, 255]);
        assert_eq!(decoded.get_pixel(1, 1).0, [10, 20, 30, 64]);
    }

    #[test]
    fn parse_winhttp_proxy_list_supports_bare_schemes_and_protocol_map() {
        assert_eq!(parse_winhttp_proxy_list("", true), None);
        assert_eq!(parse_winhttp_proxy_list("  ; DIRECT ; ", false), None);
        assert_eq!(
            parse_winhttp_proxy_list("127.0.0.1:8888", true),
            Some("http://127.0.0.1:8888".to_string())
        );
        assert_eq!(
            parse_winhttp_proxy_list("[::1]:8888", false),
            Some("http://[::1]:8888".to_string())
        );
        assert_eq!(
            parse_winhttp_proxy_list("http://proxy.local:8080", true),
            Some("http://proxy.local:8080".to_string())
        );
        assert_eq!(
            parse_winhttp_proxy_list("socks=127.0.0.1:1080", true),
            Some("socks5://127.0.0.1:1080".to_string())
        );
        assert_eq!(
            parse_winhttp_proxy_list("http=10.0.0.1:8080;https=10.0.0.1:8443;socks=10.0.0.1:1080", true),
            Some("http://10.0.0.1:8443".to_string())
        );
        assert_eq!(
            parse_winhttp_proxy_list("http=10.0.0.1:8080;https=10.0.0.1:8443;socks=10.0.0.1:1080", false),
            Some("http://10.0.0.1:8080".to_string())
        );
        assert_eq!(
            parse_winhttp_proxy_list("http=10.0.0.1:8080;socks=10.0.0.1:1080", true),
            Some("socks5://10.0.0.1:1080".to_string())
        );
    }

    #[test]
    fn looks_like_tabular_clipboard_text_detects_tabs_and_html_tables() {
        assert!(looks_like_tabular_clipboard_text("A\tB\n1\t2", None));
        assert!(looks_like_tabular_clipboard_text("Col1\t", None));
        assert!(!looks_like_tabular_clipboard_text("plain single line", None));
        assert!(!looks_like_tabular_clipboard_text("   \t   \n\t", None));
        assert!(looks_like_tabular_clipboard_text(
            "fallback",
            Some("<table><tr><td>Cell</td></tr></table>")
        ));
        assert!(looks_like_tabular_clipboard_text(
            "",
            Some("<TABLE><TD>X</TD></TABLE>")
        ));
        assert!(!looks_like_tabular_clipboard_text(
            "hello",
            Some("<p>not a table</p>")
        ));
    }

    #[test]
    fn rotate_log_if_oversized_rotates_and_replaces_backup() {
        let base = std::env::temp_dir().join(format!(
            "zalorust_log_rotate_{}_{}",
            std::process::id(),
            ZIP_TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&base).expect("create log test dir");
        let log_path = base.join("zalo.log");
        let rotated_path = base.join("zalo.log.1");

        // Missing file is safely ignored.
        rotate_log_if_oversized(&log_path, 16);
        assert!(!rotated_path.exists());

        // File within limit is not rotated.
        std::fs::write(&log_path, b"0123456789").expect("write small log");
        rotate_log_if_oversized(&log_path, 10);
        assert!(log_path.is_file());
        assert!(!rotated_path.exists());

        // Oversized file rotates to .log.1.
        std::fs::write(&log_path, b"0123456789ABCDEF").expect("write large log");
        rotate_log_if_oversized(&log_path, 10);
        assert!(!log_path.exists());
        assert_eq!(
            std::fs::read(&rotated_path).expect("read rotated log"),
            b"0123456789ABCDEF"
        );

        // Subsequent oversized log replaces prior .log.1 cleanly.
        std::fs::write(&log_path, b"NEW_LOG_CONTENTS_123").expect("write second large log");
        rotate_log_if_oversized(&log_path, 10);
        assert!(!log_path.exists());
        assert_eq!(
            std::fs::read(&rotated_path).expect("read replaced rotated log"),
            b"NEW_LOG_CONTENTS_123"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn prepare_named_temp_file_for_shell_preserves_extension_and_sanitizes_name() {
        let base = std::env::temp_dir().join(format!(
            "zalorust_shell_copy_src_{}_{}",
            std::process::id(),
            ZIP_TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&base).expect("create src dir");
        let cache_file = base.join("a1b2c3d4e5f6");
        std::fs::write(&cache_file, b"%PDF-1.7 sample").expect("write cache bytes");

        let named = prepare_named_temp_file_for_shell(&cache_file, "Báo/cáo:Tài liệu?.pdf")
            .expect("prepare named file");
        assert!(named.is_file());
        let fname = named.file_name().and_then(|s| s.to_str()).unwrap_or("");
        assert!(fname.ends_with(".pdf"), "expected .pdf ext, got {fname}");
        assert!(!fname.contains(':'));
        assert!(!fname.contains('?'));
        assert_eq!(std::fs::read(&named).expect("read prepared"), b"%PDF-1.7 sample");

        let _ = std::fs::remove_file(&named);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn build_cf_html_clipboard_payload_offsets_are_exact() {
        let fragment = "<b>Xin chào</b> <i>Zalo</i> 😀";
        let bytes = build_cf_html_clipboard_payload(fragment);
        let raw = String::from_utf8(bytes).expect("CF_HTML must be valid UTF-8");

        assert!(raw.starts_with("Version:0.9\r\n"));
        let mut start_html = None;
        let mut end_html = None;
        let mut start_frag = None;
        let mut end_frag = None;
        for line in raw.lines().take(5) {
            if let Some((k, v)) = line.split_once(':') {
                if k == "Version" {
                    assert_eq!(v, "0.9");
                    continue;
                }
                assert_eq!(v.len(), 10, "offset header '{k}' must be 10 digits");
                let parsed = v.parse::<usize>().expect("numeric byte offset");
                match k {
                    "StartHTML" => start_html = Some(parsed),
                    "EndHTML" => end_html = Some(parsed),
                    "StartFragment" => start_frag = Some(parsed),
                    "EndFragment" => end_frag = Some(parsed),
                    _ => {}
                }
            }
        }

        let sh = start_html.expect("StartHTML");
        let eh = end_html.expect("EndHTML");
        let sf = start_frag.expect("StartFragment");
        let ef = end_frag.expect("EndFragment");
        assert_eq!(eh, raw.len());
        assert_eq!(&raw[sh..eh], format!("<html><body><!--StartFragment-->{fragment}<!--EndFragment--></body></html>"));
        assert_eq!(&raw[sf..ef], fragment);

        let (plain, styles) = parse_cf_html_to_rich_text(&raw).expect("round-trip CF_HTML");
        assert_eq!(plain, "Xin chào Zalo 😀");
        assert!(styles.contains(&OutgoingStyle {
            start: 0,
            len: 8,
            style: TextStyle::Bold,
        }));
        assert!(styles.contains(&OutgoingStyle {
            start: 9,
            len: 4,
            style: TextStyle::Italic,
        }));
    }

    #[test]
    fn build_rtf_from_plain_text_escapes_unicode() {
        let input = "Xin chào {Zalo}\\nhé!\nDòng 2\t😀";
        let bytes = build_rtf_from_plain_text(input);
        let rtf = String::from_utf8(bytes).expect("RTF output must be ASCII/UTF-8");

        assert!(rtf.starts_with(r"{\rtf1"));
        assert!(rtf.ends_with('}'));
        assert!(rtf.contains(r"\{Zalo\}\\nh"));
        assert!(rtf.contains(r"\par "));
        assert!(rtf.contains(r"\tab "));
        assert!(rtf.contains(r"\u224?"));
        assert_eq!(decode_rtf_plain_text(&rtf), input);
    }

    #[test]
    fn rotate_rgba_handles_all_cardinal_angles() {
        // 2x3 image: pixels labeled 0..6 in row-major order.
        let src: Vec<u8> = (0u8..6).flat_map(|i| [i, 0, 0, 255]).collect();
        let px = |buf: &[u8], w: u32, x: u32, y: u32| buf[((y * w + x) * 4) as usize];

        let (w0, h0, r0) = rotate_rgba(2, 3, src.clone(), 0);
        assert_eq!((w0, h0), (2, 3));
        assert_eq!(r0, src);

        let (w90, h90, r90) = rotate_rgba(2, 3, src.clone(), 90);
        assert_eq!((w90, h90), (3, 2));
        assert_eq!(px(&r90, w90, 0, 0), 4);
        assert_eq!(px(&r90, w90, 2, 0), 0);
        assert_eq!(px(&r90, w90, 2, 1), 1);

        let (w180, h180, r180) = rotate_rgba(2, 3, src.clone(), 180);
        assert_eq!((w180, h180), (2, 3));
        assert_eq!(px(&r180, w180, 0, 0), 5);
        assert_eq!(px(&r180, w180, 1, 2), 0);

        let (w270, h270, r270) = rotate_rgba(2, 3, src, 270);
        assert_eq!((w270, h270), (3, 2));
        assert_eq!(px(&r270, w270, 0, 0), 1);
        assert_eq!(px(&r270, w270, 0, 1), 0);
        assert_eq!(px(&r270, w270, 2, 1), 4);
    }
}
